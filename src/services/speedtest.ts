import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'

import type {
  SpeedTestMode,
  SpeedTestProgress,
  SpeedTestResult,
  SpeedTestWorker,
} from '@/types/speedtest'

export const SPEEDTEST_PROGRESS_EVENT = 'speedtest://progress'
export const SPEEDTEST_GROUP_PREFIX = '__clash_verge_speedtest_'

export const getSpeedtestWorkers = () =>
  invoke<SpeedTestWorker[]>('get_speedtest_workers')

export const prepareSpeedtestRun = (runId: string) =>
  invoke<void>('prepare_speedtest_run', { runId })

export const runSpeedtest = (request: {
  runId: string
  taskId: string
  nodeName: string
  workerIndex: number
  mode: SpeedTestMode
}) => invoke<SpeedTestResult>('run_speedtest', { request })

export const cancelSpeedtestRun = (runId: string) =>
  invoke<void>('cancel_speedtest_run', { runId })

export const finishSpeedtestRun = (runId: string) =>
  invoke<void>('finish_speedtest_run', { runId })

export const listenSpeedtestProgress = (
  callback: (progress: SpeedTestProgress) => void,
): Promise<UnlistenFn> =>
  listen<SpeedTestProgress>(SPEEDTEST_PROGRESS_EVENT, (event) => {
    callback(event.payload)
  })
