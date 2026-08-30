export type SpeedTestMode = 'quick' | 'balanced' | 'extreme'

export interface SpeedTestWorker {
  index: number
  groupName: string
  port: number
}

export type SpeedTestPointPhase = 'startup' | 'probe' | 'capacity'
export type SpeedTestConfidence = 'stable' | 'estimated' | 'lowerBound'
export type SpeedTestProgressPhase =
  | 'latency'
  | SpeedTestPointPhase
  | 'complete'

export interface SpeedTestWindow {
  offsetMs: number
  durationMs: number
  transferredBytes: number
  bps: number
}

export interface SpeedTestPoint {
  phase: SpeedTestPointPhase
  sizeBytes: number
  transferredBytes: number
  durationMs: number
  bodyDurationMs: number
  ttfbMs: number
  serverTimeMs: number
  bps: number
  completed: boolean
  windows: SpeedTestWindow[]
}

export interface SpeedTestResult {
  runId: string
  taskId: string
  nodeName: string
  mode: SpeedTestMode
  medianLatencyMs: number
  jitterMs: number
  startupBps: number
  sustainedBps: number
  peakBps: number
  confidence: SpeedTestConfidence
  capacityBytes: number
  capacityDurationMs: number
  totalBytes: number
  totalDurationMs: number
  points: SpeedTestPoint[]
}

export interface SpeedTestProgress {
  runId: string
  taskId: string
  nodeName: string
  phase: SpeedTestProgressPhase
  stageIndex: number
  transferredBytes: number
  stageBytes: number
  instantBps: number
  elapsedMs: number
  latencyMs: number | null
  point: SpeedTestPoint | null
}

export type SpeedTestTaskStatus =
  | 'queued'
  | 'running'
  | 'completed'
  | 'failed'
  | 'cancelled'

export interface SpeedTestTaskState {
  nodeName: string
  status: SpeedTestTaskStatus
  progress: number
  liveBps: number
  latencyMs: number | null
  phase: SpeedTestProgressPhase | null
  speedHistory: number[]
  result: SpeedTestResult | null
  error: string | null
}
