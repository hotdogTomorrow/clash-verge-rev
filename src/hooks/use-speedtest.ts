import { useCallback, useEffect, useRef, useState } from 'react'

import {
  cancelSpeedtestRun,
  finishSpeedtestRun,
  getSpeedtestWorkers,
  listenSpeedtestProgress,
  prepareSpeedtestRun,
  runSpeedtest,
} from '@/services/speedtest'
import type { SpeedTestMode, SpeedTestTaskState } from '@/types/speedtest'

const createTaskState = (nodeName: string): SpeedTestTaskState => ({
  nodeName,
  status: 'queued',
  progress: 0,
  liveBps: 0,
  latencyMs: null,
  phase: null,
  speedHistory: [],
  result: null,
  error: null,
})

const errorMessage = (error: unknown) =>
  error instanceof Error ? error.message : String(error)

export const useSpeedtest = () => {
  const [tasks, setTasks] = useState<Record<string, SpeedTestTaskState>>({})
  const [running, setRunning] = useState(false)
  const activeRunRef = useRef<string | null>(null)
  const cancelledRef = useRef(false)

  useEffect(() => {
    let disposed = false
    let unlisten: (() => void) | undefined

    void listenSpeedtestProgress((progress) => {
      if (disposed || progress.runId !== activeRunRef.current) return

      setTasks((current) => {
        const task = current[progress.nodeName]
        if (!task || task.status === 'cancelled') return current

        const ratio = progress.stageBytes
          ? Math.min(progress.transferredBytes / progress.stageBytes, 1)
          : task.progress
        const nextHistory =
          progress.phase === 'capacity' && progress.instantBps
            ? [
                ...(task.phase === 'capacity' ? task.speedHistory : []),
                progress.instantBps,
              ].slice(-60)
            : task.speedHistory

        return {
          ...current,
          [progress.nodeName]: {
            ...task,
            status: progress.phase === 'complete' ? task.status : 'running',
            progress: progress.phase === 'complete' ? 1 : ratio,
            liveBps: progress.instantBps || task.liveBps,
            latencyMs: progress.latencyMs ?? task.latencyMs,
            phase: progress.phase,
            speedHistory: nextHistory,
          },
        }
      })
    }).then((dispose) => {
      if (disposed) dispose()
      else unlisten = dispose
    })

    return () => {
      disposed = true
      unlisten?.()
      cancelledRef.current = true
      const runId = activeRunRef.current
      if (runId) void cancelSpeedtestRun(runId).catch(() => {})
    }
  }, [])

  const stop = useCallback(async () => {
    const runId = activeRunRef.current
    if (!runId) return
    cancelledRef.current = true
    await cancelSpeedtestRun(runId).catch(() => {})
    setTasks((current) =>
      Object.fromEntries(
        Object.entries(current).map(([name, task]) => [
          name,
          task.status === 'queued' || task.status === 'running'
            ? { ...task, status: 'cancelled' as const, liveBps: 0 }
            : task,
        ]),
      ),
    )
  }, [])

  const start = useCallback(
    async (nodeNames: string[], mode: SpeedTestMode) => {
      if (running || nodeNames.length === 0) return

      const runId = crypto.randomUUID()
      activeRunRef.current = runId
      cancelledRef.current = false
      setRunning(true)
      setTasks(
        Object.fromEntries(
          nodeNames.map((name) => [name, createTaskState(name)]),
        ),
      )

      try {
        const worker = (await getSpeedtestWorkers())[0]
        if (!worker) throw new Error('No speed test worker is available')
        await prepareSpeedtestRun(runId)
        if (cancelledRef.current) {
          await cancelSpeedtestRun(runId).catch(() => {})
          return
        }

        for (const [nodeIndex, nodeName] of nodeNames.entries()) {
          if (cancelledRef.current) break

          const taskId = `${runId}-${nodeIndex}`
          setTasks((current) => ({
            ...current,
            [nodeName]: { ...current[nodeName], status: 'running' },
          }))

          try {
            const result = await runSpeedtest({
              runId,
              taskId,
              nodeName,
              workerIndex: worker.index,
              mode,
            })
            if (cancelledRef.current) break

            setTasks((current) => ({
              ...current,
              [nodeName]: {
                ...current[nodeName],
                status: 'completed',
                progress: 1,
                liveBps: result.sustainedBps,
                latencyMs: result.medianLatencyMs,
                phase: 'complete',
                speedHistory: result.points
                  .find((point) => point.phase === 'capacity')
                  ?.windows.map((window) => window.bps)
                  .slice(-60) ?? [result.sustainedBps],
                result,
                error: null,
              },
            }))
          } catch (error) {
            if (cancelledRef.current) break
            setTasks((current) => ({
              ...current,
              [nodeName]: {
                ...current[nodeName],
                status: 'failed',
                liveBps: 0,
                error: errorMessage(error),
              },
            }))
          }
        }
      } catch (error) {
        if (!cancelledRef.current) {
          setTasks((current) =>
            Object.fromEntries(
              Object.entries(current).map(([name, task]) => [
                name,
                task.status === 'queued'
                  ? {
                      ...task,
                      status: 'failed' as const,
                      error: errorMessage(error),
                    }
                  : task,
              ]),
            ),
          )
        }
      } finally {
        await finishSpeedtestRun(runId).catch(() => {})
        if (activeRunRef.current === runId) {
          activeRunRef.current = null
          setRunning(false)
        }
      }
    },
    [running],
  )

  return { tasks, running, start, stop }
}
