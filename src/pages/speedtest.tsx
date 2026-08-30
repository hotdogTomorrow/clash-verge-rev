import {
  BoltRounded,
  CheckCircleRounded,
  CloudQueueRounded,
  DataUsageRounded,
  DeselectRounded,
  PlayArrowRounded,
  QueueRounded,
  SearchRounded,
  SelectAllRounded,
  SpeedRounded,
  StopRounded,
  TuneRounded,
} from '@mui/icons-material'
import {
  Button,
  Chip,
  IconButton,
  InputAdornment,
  LinearProgress,
  TextField,
  ToggleButton,
  ToggleButtonGroup,
  Tooltip,
  Typography,
} from '@mui/material'
import { useTheme } from '@mui/material/styles'
import { useMemo, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { BasePage } from '@/components/base'
import { useSpeedtest } from '@/hooks/use-speedtest'
import { useProxiesData } from '@/providers/app-data-context'
import { SPEEDTEST_GROUP_PREFIX } from '@/services/speedtest'
import type {
  SpeedTestConfidence,
  SpeedTestMode,
  SpeedTestTaskState,
} from '@/types/speedtest'

const UNTESTABLE_PROXY_TYPES = new Set([
  'direct',
  'reject',
  'reject-drop',
  'pass',
  'compatible',
  'unknown',
])

const MODE_TRAFFIC_CAPS: Record<SpeedTestMode, string> = {
  quick: '8 MiB',
  balanced: '32 MiB',
  extreme: '128 MiB',
}

interface TestableNode {
  name: string
  type: string
  provider?: string
  groups: string[]
  current: boolean
}

const isTestableProxy = (proxy: IProxyItem) =>
  proxy.name !== 'DIRECT' &&
  proxy.name !== 'REJECT' &&
  !proxy.all?.length &&
  !UNTESTABLE_PROXY_TYPES.has(proxy.type.toLowerCase())

const formatRate = (bps: number) => {
  if (!Number.isFinite(bps) || bps <= 0) return '—'
  const units = ['bps', 'Kbps', 'Mbps', 'Gbps']
  let value = bps
  let unit = 0
  while (value >= 1000 && unit < units.length - 1) {
    value /= 1000
    unit += 1
  }
  return `${value >= 100 ? value.toFixed(0) : value.toFixed(1)} ${units[unit]}`
}

const formatMeasuredRate = (bps: number, confidence?: SpeedTestConfidence) => {
  const prefix =
    confidence === 'lowerBound' ? '≥ ' : confidence === 'estimated' ? '≈ ' : ''
  return `${prefix}${formatRate(bps)}`
}

const formatBytes = (bytes: number) => {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 MiB'
  return `${(bytes / 1024 / 1024).toFixed(bytes < 10 * 1024 * 1024 ? 1 : 0)} MiB`
}

const formatLatency = (latency: number | null) =>
  latency === null ? '—' : `${latency.toFixed(latency < 100 ? 1 : 0)} ms`

const SpeedSparkline = ({
  values,
  label,
}: {
  values: number[]
  label: string
}) => {
  if (values.length < 2) {
    return <div className="speedtest-sparkline speedtest-sparkline--empty" />
  }
  const width = 240
  const height = 58
  const max = Math.max(...values, 1)
  const points = values
    .map((value, index) => {
      const x = (index / (values.length - 1)) * width
      const y = height - 5 - (value / max) * (height - 12)
      return `${x.toFixed(1)},${y.toFixed(1)}`
    })
    .join(' ')

  return (
    <svg
      className="speedtest-sparkline"
      viewBox={`0 0 ${width} ${height}`}
      preserveAspectRatio="none"
      role="img"
      aria-label={label}
    >
      <polygon
        points={`0,${height} ${points} ${width},${height}`}
        className="speedtest-sparkline__area"
      />
      <polyline points={points} className="speedtest-sparkline__line" />
    </svg>
  )
}

const ResultCard = ({
  node,
  task,
  selected,
  disabled,
  onToggle,
}: {
  node: TestableNode
  task?: SpeedTestTaskState
  selected: boolean
  disabled: boolean
  onToggle: () => void
}) => {
  const { t } = useTranslation()
  const status = task?.status ?? 'idle'
  const displayRate = task?.result?.sustainedBps ?? task?.liveBps ?? 0
  const progress = Math.round((task?.progress ?? 0) * 100)
  const statusLabel =
    status === 'running' && task?.phase && task.phase !== 'complete'
      ? t(`speedtest.phases.${task.phase}`)
      : t(`speedtest.status.${status}`)

  return (
    <button
      type="button"
      className={`speedtest-node-card ${selected ? 'is-selected' : ''} is-${status}`}
      onClick={onToggle}
      disabled={disabled}
      aria-pressed={selected}
    >
      <div className="speedtest-node-card__highlight" />
      <div className="speedtest-node-card__header">
        <span className="speedtest-node-card__check" aria-hidden="true">
          {selected && <CheckCircleRounded />}
        </span>
        <div className="speedtest-node-card__identity">
          <Typography className="speedtest-node-card__name" title={node.name}>
            {node.name}
          </Typography>
          <div className="speedtest-node-card__meta">
            <span>{node.type}</span>
            {node.provider && <span>{node.provider}</span>}
            {node.current && (
              <span className="is-current">
                {t('speedtest.labels.current')}
              </span>
            )}
          </div>
        </div>
        <span className={`speedtest-status speedtest-status--${status}`}>
          {statusLabel}
        </span>
      </div>

      <div className="speedtest-node-card__metric-row">
        <div>
          <span className="speedtest-node-card__eyebrow">
            {t('speedtest.metrics.sustained')}
          </span>
          <strong>
            {formatMeasuredRate(displayRate, task?.result?.confidence)}
          </strong>
        </div>
        <div className="speedtest-node-card__latency">
          <span>{t('speedtest.metrics.latency')}</span>
          <strong>
            {formatLatency(
              task?.result?.medianLatencyMs ?? task?.latencyMs ?? null,
            )}
          </strong>
        </div>
      </div>

      <SpeedSparkline
        values={task?.speedHistory ?? []}
        label={t('speedtest.metrics.sustained')}
      />

      {(status === 'running' || status === 'queued') && (
        <LinearProgress
          variant={status === 'queued' ? 'indeterminate' : 'determinate'}
          value={progress}
          className="speedtest-node-card__progress"
        />
      )}

      {task?.result && (
        <div className="speedtest-node-card__details">
          <span
            className={`speedtest-confidence speedtest-confidence--${task.result.confidence}`}
            title={t(
              `speedtest.confidence.${task.result.confidence}.description`,
            )}
          >
            {t(`speedtest.confidence.${task.result.confidence}.label`)}
          </span>
          <span>
            {t('speedtest.metrics.startup')}{' '}
            {formatRate(task.result.startupBps)}
          </span>
          <span>
            {t('speedtest.metrics.peak')} {formatRate(task.result.peakBps)}
          </span>
          <span>
            {t('speedtest.metrics.traffic')}{' '}
            {formatBytes(task.result.totalBytes)}
          </span>
          <span>
            {t('speedtest.metrics.jitter')} {task.result.jitterMs.toFixed(1)} ms
          </span>
        </div>
      )}

      {task?.error && (
        <Typography className="speedtest-node-card__error" title={task.error}>
          {task.error}
        </Typography>
      )}
    </button>
  )
}

const SpeedTestPage = () => {
  const { t } = useTranslation()
  const theme = useTheme()
  const { proxies, isProxiesPending } = useProxiesData()
  const { tasks, running, start, stop } = useSpeedtest()
  const [mode, setMode] = useState<SpeedTestMode>('balanced')
  const [activeGroup, setActiveGroup] = useState('all')
  const [search, setSearch] = useState('')
  const [selectedNames, setSelectedNames] = useState<Set<string>>(
    () => new Set(),
  )

  const groups = useMemo<IProxyGroupItem[]>(
    () =>
      (proxies?.groups ?? []).filter(
        (group: IProxyGroupItem) =>
          !group.name.startsWith(SPEEDTEST_GROUP_PREFIX),
      ),
    [proxies],
  )

  const nodes = useMemo<TestableNode[]>(() => {
    const nodeMap = new Map<string, TestableNode>()
    groups.forEach((group) => {
      group.all.filter(isTestableProxy).forEach((proxy) => {
        const current = proxy.name === group.now
        const existing = nodeMap.get(proxy.name)
        if (existing) {
          existing.groups.push(group.name)
          existing.current ||= current
        } else {
          nodeMap.set(proxy.name, {
            name: proxy.name,
            type: proxy.type,
            provider: proxy.provider,
            groups: [group.name],
            current,
          })
        }
      })
    })
    return [...nodeMap.values()]
  }, [groups])

  const visibleNodes = useMemo(() => {
    const query = search.trim().toLocaleLowerCase()
    return nodes.filter(
      (node) =>
        (activeGroup === 'all' || node.groups.includes(activeGroup)) &&
        (!query ||
          node.name.toLocaleLowerCase().includes(query) ||
          node.type.toLocaleLowerCase().includes(query) ||
          node.provider?.toLocaleLowerCase().includes(query)),
    )
  }, [activeGroup, nodes, search])

  const completedTasks = Object.values(tasks).filter(
    (task) => task.status === 'completed' && task.result,
  )
  const fastestBps = completedTasks.reduce(
    (max, task) => Math.max(max, task.result?.sustainedBps ?? 0),
    0,
  )
  const totalTraffic = completedTasks.reduce(
    (total, task) => total + (task.result?.totalBytes ?? 0),
    0,
  )

  const toggleNode = (name: string) => {
    setSelectedNames((current) => {
      const next = new Set(current)
      if (next.has(name)) next.delete(name)
      else next.add(name)
      return next
    })
  }

  const selectVisible = () =>
    setSelectedNames((current) => {
      const next = new Set(current)
      visibleNodes.forEach((node) => next.add(node.name))
      return next
    })

  const handleStart = () => {
    const orderedSelection = nodes
      .filter((node) => selectedNames.has(node.name))
      .map((node) => node.name)
    void start(orderedSelection, mode)
  }

  return (
    <BasePage
      full
      title={t('speedtest.page.title')}
      contentStyle={{ height: '100%' }}
      header={
        <Chip
          size="small"
          icon={<CloudQueueRounded />}
          label="Cloudflare Edge · Single stream"
          className="speedtest-endpoint-chip"
        />
      }
    >
      <main
        className={`speedtest-page ${theme.palette.mode === 'dark' ? 'is-dark' : ''}`}
      >
        <div className="speedtest-aurora speedtest-aurora--one" />
        <div className="speedtest-aurora speedtest-aurora--two" />

        <section className="speedtest-hero liquid-glass-panel">
          <div className="speedtest-hero__copy">
            <div className="speedtest-kicker">
              <BoltRounded fontSize="small" />
              {t('speedtest.page.kicker')}
            </div>
            <Typography component="h1">
              {t('speedtest.page.headline')}
            </Typography>
            <Typography component="p">
              {t('speedtest.page.description')}
            </Typography>
          </div>

          <div
            className="speedtest-orb"
            aria-label={t('speedtest.metrics.fastest')}
          >
            <div className="speedtest-orb__specular" />
            <SpeedRounded />
            <strong>{formatRate(fastestBps)}</strong>
            <span>{t('speedtest.metrics.fastest')}</span>
          </div>

          <div className="speedtest-hero__stats">
            <div>
              <CheckCircleRounded />
              <span>{t('speedtest.summary.completed')}</span>
              <strong>
                {completedTasks.length}/
                {Object.keys(tasks).length || selectedNames.size}
              </strong>
            </div>
            <div>
              <DataUsageRounded />
              <span>{t('speedtest.metrics.traffic')}</span>
              <strong>{formatBytes(totalTraffic)}</strong>
            </div>
          </div>
        </section>

        <section className="speedtest-control-grid">
          <div className="liquid-glass-panel speedtest-config-panel">
            <div className="speedtest-section-title">
              <TuneRounded />
              <div>
                <Typography component="h2">
                  {t('speedtest.controls.profile')}
                </Typography>
                <span>{t('speedtest.controls.profileHint')}</span>
              </div>
            </div>

            <ToggleButtonGroup
              exclusive
              fullWidth
              value={mode}
              disabled={running}
              onChange={(_, value: SpeedTestMode | null) =>
                value && setMode(value)
              }
              className="speedtest-mode-switch"
            >
              {(['quick', 'balanced', 'extreme'] as SpeedTestMode[]).map(
                (item) => (
                  <ToggleButton key={item} value={item}>
                    <span>{t(`speedtest.modes.${item}.label`)}</span>
                    <small>{MODE_TRAFFIC_CAPS[item]}</small>
                  </ToggleButton>
                ),
              )}
            </ToggleButtonGroup>

            <div className="speedtest-execution">
              <div>
                <Typography>{t('speedtest.controls.execution')}</Typography>
                <span>{t('speedtest.controls.executionHint')}</span>
              </div>
              <Chip
                size="small"
                icon={<QueueRounded />}
                label={t('speedtest.controls.sequential')}
                color="primary"
                variant="outlined"
              />
            </div>
          </div>

          <div className="liquid-glass-panel speedtest-selection-panel">
            <div className="speedtest-section-title">
              <SelectAllRounded />
              <div>
                <Typography component="h2">
                  {t('speedtest.controls.nodes')}
                </Typography>
                <span>
                  {t('speedtest.controls.selected', {
                    count: selectedNames.size,
                  })}
                </span>
              </div>
            </div>

            <div className="speedtest-group-strip">
              <Chip
                clickable
                size="small"
                label={t('speedtest.groups.all', { count: nodes.length })}
                color={activeGroup === 'all' ? 'primary' : 'default'}
                onClick={() => setActiveGroup('all')}
              />
              {groups.map((group) => (
                <Chip
                  clickable
                  size="small"
                  key={group.name}
                  label={`${group.name} · ${group.all.filter(isTestableProxy).length}`}
                  color={activeGroup === group.name ? 'primary' : 'default'}
                  onClick={() => setActiveGroup(group.name)}
                />
              ))}
            </div>

            <div className="speedtest-selection-actions">
              <TextField
                size="small"
                value={search}
                disabled={running}
                placeholder={t('speedtest.controls.search')}
                onChange={(event) => setSearch(event.target.value)}
                slotProps={{
                  input: {
                    startAdornment: (
                      <InputAdornment position="start">
                        <SearchRounded fontSize="small" />
                      </InputAdornment>
                    ),
                  },
                }}
              />
              <Tooltip title={t('speedtest.actions.selectVisible')}>
                <span>
                  <IconButton
                    disabled={running || !visibleNodes.length}
                    onClick={selectVisible}
                  >
                    <SelectAllRounded />
                  </IconButton>
                </span>
              </Tooltip>
              <Tooltip title={t('speedtest.actions.clear')}>
                <span>
                  <IconButton
                    disabled={running || !selectedNames.size}
                    onClick={() => setSelectedNames(new Set())}
                  >
                    <DeselectRounded />
                  </IconButton>
                </span>
              </Tooltip>
            </div>
          </div>
        </section>

        <section className="speedtest-command-bar liquid-glass-panel">
          <div>
            <strong>{t(`speedtest.modes.${mode}.label`)}</strong>
            <span>{t(`speedtest.modes.${mode}.description`)}</span>
          </div>
          {running ? (
            <Button
              variant="contained"
              color="error"
              startIcon={<StopRounded />}
              onClick={() => void stop()}
            >
              {t('speedtest.actions.stop')}
            </Button>
          ) : (
            <Button
              variant="contained"
              startIcon={<PlayArrowRounded />}
              disabled={!selectedNames.size || isProxiesPending}
              onClick={handleStart}
            >
              {t('speedtest.actions.start', { count: selectedNames.size })}
            </Button>
          )}
        </section>

        <section className="speedtest-results" aria-live="polite">
          {visibleNodes.length ? (
            visibleNodes.map((node) => (
              <ResultCard
                key={node.name}
                node={node}
                task={tasks[node.name]}
                selected={selectedNames.has(node.name)}
                disabled={running}
                onToggle={() => toggleNode(node.name)}
              />
            ))
          ) : (
            <div className="speedtest-empty liquid-glass-panel">
              <CloudQueueRounded />
              <Typography component="h2">
                {isProxiesPending
                  ? t('speedtest.empty.loading')
                  : t('speedtest.empty.noNodes')}
              </Typography>
              <span>{t('speedtest.empty.hint')}</span>
            </div>
          )}
        </section>
      </main>
    </BasePage>
  )
}

export default SpeedTestPage
