use super::CmdResult;
use crate::core::handle;
use crate::feat::{SpeedTestWorker, speedtest_workers};
use anyhow::{Context as _, Result, bail};
use clash_verge_logging::{Type, logging};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use reqwest::{Client, Proxy, Response, StatusCode, header};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::HashMap,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter as _};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

const CLOUDFLARE_DOWNLOAD_URL: &str = "https://speed.cloudflare.com/__down";
const LATENCY_SAMPLE_COUNT: usize = 3;
const STARTUP_STAGE_BYTES: u64 = 100 * 1024;
const PROBE_STAGE_BYTES: u64 = 1024 * 1024;
const MINIMUM_STAGE_BYTES: u64 = 64 * 1024;
const MINIMUM_WINDOW_DURATION: Duration = Duration::from_millis(100);
const STABILITY_WINDOW_COUNT: usize = 3;
const STABILITY_SPREAD_RATIO: f64 = 0.15;
const STABILITY_TREND_RATIO: f64 = 0.10;
const RISING_TREND_RATIO: f64 = 0.15;
const SEND_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);
const SEND_RETRY_DELAYS: [Duration; 2] = [Duration::from_millis(150), Duration::from_millis(400)];
const PROGRESS_EVENT: &str = "speedtest://progress";
const MAX_NODE_NAME_BYTES: usize = 512;
const MAX_RUN_ID_BYTES: usize = 80;
const MAX_ACTIVE_RUNS: usize = 8;

static SPEEDTEST_RUNS: Lazy<Mutex<HashMap<String, CancellationToken>>> = Lazy::new(|| Mutex::new(HashMap::new()));
// This process-wide permit is a defense in depth boundary: even if multiple
// callers invoke the command directly, only one node can consume bandwidth.
static SPEEDTEST_LIMIT: Semaphore = Semaphore::const_new(1);

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SpeedTestMode {
    Quick,
    Balanced,
    Extreme,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeedTestRequest {
    pub run_id: String,
    pub task_id: String,
    pub node_name: String,
    pub worker_index: u8,
    pub mode: SpeedTestMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SpeedTestPointPhase {
    Startup,
    Probe,
    Capacity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SpeedTestConfidence {
    Stable,
    Estimated,
    LowerBound,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeedTestWindow {
    pub offset_ms: f64,
    pub duration_ms: f64,
    pub transferred_bytes: u64,
    pub bps: f64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeedTestPoint {
    pub phase: SpeedTestPointPhase,
    pub size_bytes: u64,
    pub transferred_bytes: u64,
    pub duration_ms: f64,
    pub body_duration_ms: f64,
    pub ttfb_ms: f64,
    pub server_time_ms: f64,
    pub bps: f64,
    pub completed: bool,
    pub windows: Vec<SpeedTestWindow>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeedTestResult {
    pub run_id: String,
    pub task_id: String,
    pub node_name: String,
    pub mode: SpeedTestMode,
    pub median_latency_ms: f64,
    pub jitter_ms: f64,
    pub startup_bps: f64,
    pub sustained_bps: f64,
    pub peak_bps: f64,
    pub confidence: SpeedTestConfidence,
    pub capacity_bytes: u64,
    pub capacity_duration_ms: f64,
    pub total_bytes: u64,
    pub total_duration_ms: f64,
    pub points: Vec<SpeedTestPoint>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SpeedTestProgress {
    run_id: String,
    task_id: String,
    node_name: String,
    phase: &'static str,
    stage_index: usize,
    transferred_bytes: u64,
    stage_bytes: u64,
    instant_bps: f64,
    elapsed_ms: f64,
    latency_ms: Option<f64>,
    point: Option<SpeedTestPoint>,
}

#[derive(Clone, Copy)]
struct ModeConfig {
    max_total_bytes: u64,
    startup_samples: usize,
    probe_bytes: u64,
    probe_max_duration: Duration,
    capacity_min_duration: Duration,
    capacity_max_duration: Duration,
    capacity_window: Duration,
    request_timeout: Duration,
}

#[derive(Clone, Copy)]
struct DownloadPlan {
    phase: SpeedTestPointPhase,
    stage_index: usize,
    requested_bytes: u64,
    request_timeout: Duration,
    body_time_limit: Option<Duration>,
    stable_after: Option<Duration>,
    window_duration: Duration,
}

impl SpeedTestMode {
    const fn config(self) -> ModeConfig {
        const MIB: u64 = 1024 * 1024;
        match self {
            Self::Quick => ModeConfig {
                max_total_bytes: 8 * MIB,
                startup_samples: 1,
                probe_bytes: 0,
                probe_max_duration: Duration::ZERO,
                capacity_min_duration: Duration::from_secs(1),
                capacity_max_duration: Duration::from_secs(2),
                capacity_window: Duration::from_millis(350),
                request_timeout: Duration::from_secs(8),
            },
            Self::Balanced => ModeConfig {
                max_total_bytes: 32 * MIB,
                startup_samples: 2,
                probe_bytes: PROBE_STAGE_BYTES,
                probe_max_duration: Duration::from_secs(2),
                capacity_min_duration: Duration::from_secs(2),
                capacity_max_duration: Duration::from_secs(4),
                capacity_window: Duration::from_millis(400),
                request_timeout: Duration::from_secs(12),
            },
            Self::Extreme => ModeConfig {
                max_total_bytes: 128 * MIB,
                startup_samples: 2,
                probe_bytes: PROBE_STAGE_BYTES,
                probe_max_duration: Duration::from_secs(2),
                capacity_min_duration: Duration::from_secs(3),
                capacity_max_duration: Duration::from_secs(6),
                capacity_window: Duration::from_millis(500),
                request_timeout: Duration::from_secs(20),
            },
        }
    }
}

#[tauri::command]
pub fn get_speedtest_workers() -> CmdResult<Vec<SpeedTestWorker>> {
    speedtest_workers()
        .map(<[SpeedTestWorker]>::to_vec)
        .map_err(|error| error.to_string().into())
}

#[tauri::command]
pub fn prepare_speedtest_run(run_id: String) -> CmdResult {
    validate_run_id(&run_id).map_err(|error| error.to_string())?;
    let mut runs = SPEEDTEST_RUNS.lock();
    if !runs.contains_key(&run_id) && runs.len() >= MAX_ACTIVE_RUNS {
        return Err("too many active speed test runs".into());
    }
    if let Some(previous) = runs.insert(run_id, CancellationToken::new()) {
        previous.cancel();
    }
    drop(runs);
    Ok(())
}

#[tauri::command]
pub fn cancel_speedtest_run(run_id: String) -> CmdResult {
    validate_run_id(&run_id).map_err(|error| error.to_string())?;
    if let Some(token) = SPEEDTEST_RUNS.lock().get(&run_id) {
        token.cancel();
    }
    Ok(())
}

#[tauri::command]
pub fn finish_speedtest_run(run_id: String) -> CmdResult {
    validate_run_id(&run_id).map_err(|error| error.to_string())?;
    SPEEDTEST_RUNS.lock().remove(&run_id);
    Ok(())
}

#[tauri::command]
pub async fn run_speedtest(app: AppHandle, request: SpeedTestRequest) -> CmdResult<SpeedTestResult> {
    run_speedtest_inner(&app, request)
        .await
        .map_err(|error| error.to_string().into())
}

async fn run_speedtest_inner(app: &AppHandle, request: SpeedTestRequest) -> Result<SpeedTestResult> {
    validate_request(&request)?;
    let worker = speedtest_workers()?
        .iter()
        .find(|worker| worker.index == request.worker_index)
        .context("unknown speed test worker")?;
    let token = token_for_run(&request.run_id)?;

    let _permit = tokio::select! {
        permit = SPEEDTEST_LIMIT.acquire() => permit.context("speed test limiter was closed")?,
        () = token.cancelled() => bail!("speed test cancelled"),
    };

    ensure_not_cancelled(&token)?;
    select_worker_node(worker, &request.node_name, &token).await?;
    let client = build_client(worker.port)?;
    let started_at = Instant::now();
    let mut latency_samples = Vec::with_capacity(LATENCY_SAMPLE_COUNT);

    for sample_index in 0..LATENCY_SAMPLE_COUNT {
        let latency = measure_latency(app, &client, &request, &token, sample_index).await?;
        latency_samples.push(latency);
    }

    let mode_config = request.mode.config();
    let median_latency_ms = percentile(&latency_samples, 0.5);
    let jitter_ms = mean_jitter(&latency_samples);
    let stable_after = adaptive_capacity_min_duration(mode_config, median_latency_ms);
    let mut points = Vec::with_capacity(mode_config.startup_samples + 2);
    let mut total_bytes = 0_u64;
    let mut stage_index = 0;

    // Short-object responsiveness includes TTFB. These samples never decide
    // whether the independent capacity phase is allowed to run.
    for _ in 0..mode_config.startup_samples {
        ensure_not_cancelled(&token)?;
        let remaining = mode_config.max_total_bytes.saturating_sub(total_bytes);
        if remaining < MINIMUM_STAGE_BYTES {
            break;
        }
        let point = measure_download_stage(
            app,
            &client,
            &request,
            &token,
            DownloadPlan {
                phase: SpeedTestPointPhase::Startup,
                stage_index,
                requested_bytes: STARTUP_STAGE_BYTES.min(remaining),
                request_timeout: mode_config.request_timeout,
                body_time_limit: None,
                stable_after: None,
                window_duration: mode_config.capacity_window,
            },
        )
        .await?;
        total_bytes = total_bytes.saturating_add(point.transferred_bytes);
        emit_point(app, &request, stage_index, &point);
        points.push(point);
        stage_index += 1;
    }

    // The medium probe is time-bounded. Even a truncated probe cannot suppress
    // the mandatory final capacity request.
    if mode_config.probe_bytes > 0 {
        ensure_not_cancelled(&token)?;
        let remaining = mode_config.max_total_bytes.saturating_sub(total_bytes);
        if remaining >= MINIMUM_STAGE_BYTES {
            let point = measure_download_stage(
                app,
                &client,
                &request,
                &token,
                DownloadPlan {
                    phase: SpeedTestPointPhase::Probe,
                    stage_index,
                    requested_bytes: mode_config.probe_bytes.min(remaining),
                    request_timeout: mode_config.request_timeout,
                    body_time_limit: Some(mode_config.probe_max_duration),
                    stable_after: None,
                    window_duration: mode_config.capacity_window,
                },
            )
            .await?;
            total_bytes = total_bytes.saturating_add(point.transferred_bytes);
            emit_point(app, &request, stage_index, &point);
            points.push(point);
            stage_index += 1;
        }
    }

    ensure_not_cancelled(&token)?;
    let remaining = mode_config.max_total_bytes.saturating_sub(total_bytes);
    if remaining < MINIMUM_STAGE_BYTES {
        bail!("speed test traffic budget was exhausted before the capacity phase");
    }
    let capacity_point = measure_download_stage(
        app,
        &client,
        &request,
        &token,
        DownloadPlan {
            phase: SpeedTestPointPhase::Capacity,
            stage_index,
            requested_bytes: remaining,
            request_timeout: mode_config.request_timeout,
            body_time_limit: Some(mode_config.capacity_max_duration),
            stable_after: Some(stable_after),
            window_duration: mode_config.capacity_window,
        },
    )
    .await?;
    total_bytes = total_bytes.saturating_add(capacity_point.transferred_bytes);
    emit_point(app, &request, stage_index, &capacity_point);

    let startup_samples = points
        .iter()
        .filter(|point| point.phase == SpeedTestPointPhase::Startup)
        .map(|point| point.bps)
        .collect::<Vec<_>>();
    if startup_samples.is_empty() {
        bail!("speed test did not receive a startup sample");
    }
    let capacity_metrics = analyze_capacity(&capacity_point, stable_after);
    let capacity_bytes = capacity_point.transferred_bytes;
    let capacity_duration_ms = capacity_point.body_duration_ms;
    points.push(capacity_point);

    let result = SpeedTestResult {
        run_id: request.run_id.clone(),
        task_id: request.task_id.clone(),
        node_name: request.node_name.clone(),
        mode: request.mode,
        median_latency_ms,
        jitter_ms,
        startup_bps: percentile(&startup_samples, 0.5),
        sustained_bps: capacity_metrics.sustained_bps,
        peak_bps: capacity_metrics.peak_bps,
        confidence: capacity_metrics.confidence,
        capacity_bytes,
        capacity_duration_ms,
        total_bytes,
        total_duration_ms: started_at.elapsed().as_secs_f64() * 1000.0,
        points,
    };

    emit_progress(
        app,
        &request,
        "complete",
        result.points.len(),
        result.total_bytes,
        result.total_bytes,
        result.sustained_bps,
        result.total_duration_ms,
        Some(result.median_latency_ms),
        None,
    );

    Ok(result)
}

fn emit_point(app: &AppHandle, request: &SpeedTestRequest, stage_index: usize, point: &SpeedTestPoint) {
    emit_progress(
        app,
        request,
        point.phase.as_str(),
        stage_index,
        point.transferred_bytes,
        point.size_bytes,
        point.bps,
        point.duration_ms,
        None,
        Some(point.clone()),
    );
}

impl SpeedTestPointPhase {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::Probe => "probe",
            Self::Capacity => "capacity",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct CapacityMetrics {
    sustained_bps: f64,
    peak_bps: f64,
    confidence: SpeedTestConfidence,
}

fn analyze_capacity(point: &SpeedTestPoint, stable_after: Duration) -> CapacityMetrics {
    let rates = point
        .windows
        .iter()
        .filter(|window| window.duration_ms >= MINIMUM_WINDOW_DURATION.as_secs_f64() * 1000.0)
        .map(|window| window.bps)
        .filter(|bps| bps.is_finite() && *bps > 0.0)
        .collect::<Vec<_>>();
    let fallback = point.bps.max(0.0);
    let peak_bps = if rates.is_empty() {
        fallback
    } else {
        rates.iter().copied().fold(0.0, f64::max)
    };
    let below_minimum = point.body_duration_ms + 1.0 < stable_after.as_secs_f64() * 1000.0;
    let stable = !below_minimum && has_stable_tail(&rates);
    let confidence = if stable {
        SpeedTestConfidence::Stable
    } else if below_minimum || has_rising_tail(&rates) {
        SpeedTestConfidence::LowerBound
    } else {
        SpeedTestConfidence::Estimated
    };
    let sample_count = rates.len().min(if stable { 4 } else { STABILITY_WINDOW_COUNT });
    let sustained_bps = if sample_count == 0 {
        fallback
    } else {
        percentile(&rates[rates.len() - sample_count..], 0.9)
    };

    CapacityMetrics {
        sustained_bps,
        peak_bps,
        confidence,
    }
}

fn adaptive_capacity_min_duration(config: ModeConfig, median_latency_ms: f64) -> Duration {
    let latency_budget = Duration::from_secs_f64(median_latency_ms.max(0.0) * 6.0 / 1000.0);
    config
        .capacity_min_duration
        .max(latency_budget)
        .min(config.capacity_max_duration)
}

fn has_stable_tail(rates: &[f64]) -> bool {
    if rates.len() < STABILITY_WINDOW_COUNT {
        return false;
    }
    let tail = &rates[rates.len() - STABILITY_WINDOW_COUNT..];
    let center = percentile(tail, 0.5);
    if !center.is_finite() || center <= 0.0 {
        return false;
    }
    let minimum = tail.iter().copied().fold(f64::INFINITY, f64::min);
    let maximum = tail.iter().copied().fold(0.0, f64::max);
    let spread = (maximum - minimum) / center;
    let trend = (tail[tail.len() - 1] - tail[0]).abs() / center;
    spread <= STABILITY_SPREAD_RATIO && trend <= STABILITY_TREND_RATIO
}

fn has_rising_tail(rates: &[f64]) -> bool {
    if rates.len() < STABILITY_WINDOW_COUNT {
        return false;
    }
    let tail = &rates[rates.len() - STABILITY_WINDOW_COUNT..];
    let first = tail[0];
    let last = tail[tail.len() - 1];
    first > 0.0 && last > first * (1.0 + RISING_TREND_RATIO) && last >= tail[tail.len() - 2] * 0.95
}

async fn select_worker_node(worker: &SpeedTestWorker, node_name: &str, token: &CancellationToken) -> Result<()> {
    let selection = async {
        handle::Handle::mihomo()
            .await
            .select_node_for_group(&worker.group_name, node_name)
            .await
    };

    tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(5), selection) => {
            result.context("timed out while preparing the speed test worker")?
                .context("failed to route the speed test worker through the selected node")?;
        },
        () = token.cancelled() => bail!("speed test cancelled"),
    }
    Ok(())
}

fn build_client(port: u16) -> Result<Client> {
    let proxy = Proxy::all(format!("http://127.0.0.1:{port}"))?;
    Client::builder()
        .tls_backend_rustls()
        .proxy(proxy)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .tcp_keepalive(Duration::from_secs(20))
        .tcp_nodelay(true)
        .pool_max_idle_per_host(1)
        .user_agent("clash-verge-rev/single-stream-speedtest")
        .build()
        .context("failed to build the speed test HTTP client")
}

async fn measure_latency(
    app: &AppHandle,
    client: &Client,
    request: &SpeedTestRequest,
    token: &CancellationToken,
    sample_index: usize,
) -> Result<f64> {
    let started_at = Instant::now();
    let response = send_request(client, token, "latency", 0, sample_index, Duration::from_secs(6)).await?;
    let server_time_ms = parse_cloudflare_server_time(response.headers());
    let ttfb_ms = started_at.elapsed().as_secs_f64() * 1000.0;
    drain_response(response, token, started_at, Duration::from_secs(6)).await?;
    let latency_ms = (ttfb_ms - server_time_ms).max(0.0);

    emit_progress(
        app,
        request,
        "latency",
        sample_index,
        0,
        0,
        0.0,
        started_at.elapsed().as_secs_f64() * 1000.0,
        Some(latency_ms),
        None,
    );
    Ok(latency_ms)
}

async fn measure_download_stage(
    app: &AppHandle,
    client: &Client,
    request: &SpeedTestRequest,
    token: &CancellationToken,
    plan: DownloadPlan,
) -> Result<SpeedTestPoint> {
    let started_at = Instant::now();
    let mut response = send_request(
        client,
        token,
        plan.phase.as_str(),
        plan.requested_bytes,
        plan.stage_index,
        plan.request_timeout,
    )
    .await?;
    let server_time_ms = parse_cloudflare_server_time(response.headers());
    let ttfb_ms = started_at.elapsed().as_secs_f64() * 1000.0;
    // reqwest resolves `send` after the response headers arrive, which closely
    // matches responseStart and gives capacity measurements a TTFB-free origin.
    let body_started_at = Instant::now();
    let body_deadline = plan.body_time_limit.map(|limit| body_started_at + limit);
    let request_deadline = started_at + plan.request_timeout;
    let mut window_started_at = body_started_at;
    let mut window_bytes = 0_u64;
    let mut windows = Vec::new();
    let mut transferred_bytes = 0_u64;
    let mut last_emit = Instant::now();
    let mut completed = false;

    loop {
        let deadline = body_deadline.unwrap_or(request_deadline);
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            if plan.body_time_limit.is_some() && transferred_bytes > 0 {
                break;
            }
            bail!(
                "download sample timed out after {} seconds",
                plan.request_timeout.as_secs()
            );
        }

        let chunk = tokio::select! {
            result = tokio::time::timeout(remaining, response.chunk()) => {
                match result {
                    Ok(chunk) => chunk.context("failed to read speed test response")?,
                    Err(_) if plan.body_time_limit.is_some() && transferred_bytes > 0 => break,
                    Err(error) => return Err(error).context("download sample timed out"),
                }
            },
            () = token.cancelled() => bail!("speed test cancelled"),
        };

        let Some(chunk) = chunk else {
            completed = true;
            break;
        };
        transferred_bytes = transferred_bytes.saturating_add(chunk.len() as u64);
        window_bytes = window_bytes.saturating_add(chunk.len() as u64);
        let now = Instant::now();
        let completed_window =
            if plan.phase == SpeedTestPointPhase::Capacity && window_started_at.elapsed() >= plan.window_duration {
                push_window(&mut windows, body_started_at, window_started_at, now, window_bytes);
                window_started_at = now;
                window_bytes = 0;
                true
            } else {
                false
            };

        let body_elapsed = body_started_at.elapsed();
        if plan.phase == SpeedTestPointPhase::Capacity
            && completed_window
            && plan.stable_after.is_some_and(|minimum| body_elapsed >= minimum)
            && has_stable_tail(&windows.iter().map(|window| window.bps).collect::<Vec<_>>())
        {
            break;
        }

        if last_emit.elapsed() >= Duration::from_millis(120) {
            let elapsed_ms = started_at.elapsed().as_secs_f64() * 1000.0;
            let duration_ms = (elapsed_ms - server_time_ms).max(0.1);
            let body_duration_ms = body_elapsed.as_secs_f64() * 1000.0;
            let instant_bps = if plan.phase == SpeedTestPointPhase::Startup {
                bits_per_second(transferred_bytes, duration_ms)
            } else {
                windows.last().map_or_else(
                    || bits_per_second(transferred_bytes, body_duration_ms),
                    |window| window.bps,
                )
            };
            emit_progress(
                app,
                request,
                plan.phase.as_str(),
                plan.stage_index,
                transferred_bytes,
                plan.requested_bytes,
                instant_bps,
                elapsed_ms,
                None,
                None,
            );
            last_emit = Instant::now();
        }
    }

    if transferred_bytes == 0 {
        bail!("download sample returned an empty response");
    }

    let finished_at = Instant::now();
    let final_window_duration = finished_at.saturating_duration_since(window_started_at);
    if plan.phase == SpeedTestPointPhase::Capacity
        && window_bytes > 0
        && (windows.is_empty() || final_window_duration >= MINIMUM_WINDOW_DURATION)
    {
        push_window(
            &mut windows,
            body_started_at,
            window_started_at,
            finished_at,
            window_bytes,
        );
    }

    let elapsed_ms = started_at.elapsed().as_secs_f64() * 1000.0;
    let duration_ms = (elapsed_ms - server_time_ms).max(0.1);
    let body_duration_ms = body_started_at.elapsed().as_secs_f64() * 1000.0;
    let bps = if plan.phase == SpeedTestPointPhase::Startup {
        bits_per_second(transferred_bytes, duration_ms)
    } else {
        bits_per_second(transferred_bytes, body_duration_ms)
    };
    Ok(SpeedTestPoint {
        phase: plan.phase,
        size_bytes: plan.requested_bytes,
        transferred_bytes,
        duration_ms,
        body_duration_ms,
        ttfb_ms,
        server_time_ms,
        bps,
        completed,
        windows,
    })
}

fn push_window(
    windows: &mut Vec<SpeedTestWindow>,
    body_started_at: Instant,
    window_started_at: Instant,
    window_finished_at: Instant,
    transferred_bytes: u64,
) {
    let duration_ms = window_finished_at
        .saturating_duration_since(window_started_at)
        .as_secs_f64()
        * 1000.0;
    if duration_ms <= 0.0 {
        return;
    }
    windows.push(SpeedTestWindow {
        offset_ms: window_finished_at
            .saturating_duration_since(body_started_at)
            .as_secs_f64()
            * 1000.0,
        duration_ms,
        transferred_bytes,
        bps: bits_per_second(transferred_bytes, duration_ms),
    });
}

fn bits_per_second(bytes: u64, duration_ms: f64) -> f64 {
    if !duration_ms.is_finite() || duration_ms <= 0.0 {
        return 0.0;
    }
    bytes as f64 * 8.0 * 1000.0 / duration_ms
}

async fn send_request(
    client: &Client,
    token: &CancellationToken,
    phase: &'static str,
    bytes: u64,
    sequence: usize,
    timeout: Duration,
) -> Result<Response> {
    let deadline = Instant::now() + timeout;
    let max_attempts = SEND_RETRY_DELAYS.len() + 1;
    let mut last_error = String::from("request did not start");

    for (attempt, retry_delay) in SEND_RETRY_DELAYS
        .iter()
        .copied()
        .map(Some)
        .chain(std::iter::once(None))
        .enumerate()
    {
        ensure_not_cancelled(token)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let attempt_timeout = remaining.min(SEND_ATTEMPT_TIMEOUT);
        // Only transfer the byte count and non-identifying request counters.
        // Run IDs, task IDs and proxy names must remain inside the application.
        let url = format!("{CLOUDFLARE_DOWNLOAD_URL}?bytes={bytes}&cvSeq={sequence}&cvTry={attempt}");
        let send = client
            .get(url)
            .header(header::ACCEPT_ENCODING, "identity")
            .header(header::CACHE_CONTROL, "no-store")
            .send();

        let response = tokio::select! {
            result = tokio::time::timeout(attempt_timeout, send) => result,
            () = token.cancelled() => bail!("speed test cancelled"),
        };

        let retryable = match response {
            Ok(Ok(response)) if response.status().is_success() => return Ok(response),
            Ok(Ok(response)) => {
                let status = response.status();
                last_error = format!("Cloudflare returned HTTP {status}");
                is_retryable_status(status)
            }
            Ok(Err(error)) => {
                last_error = format!("{error:#}");
                is_retryable_send_error(&error)
            }
            Err(_) => {
                last_error = format!(
                    "request attempt timed out after {:.1} seconds",
                    attempt_timeout.as_secs_f64()
                );
                true
            }
        };

        let attempt_number = attempt + 1;
        logging!(
            warn,
            Type::Network,
            "Speed test {phase} request attempt {attempt_number}/{max_attempts} failed: {last_error}"
        );
        if !retryable {
            break;
        }

        let Some(retry_delay) = retry_delay else {
            break;
        };
        if deadline.saturating_duration_since(Instant::now()) <= retry_delay {
            break;
        }
        tokio::select! {
            () = tokio::time::sleep(retry_delay) => {},
            () = token.cancelled() => bail!("speed test cancelled"),
        }
    }

    bail!("Cloudflare {phase} request failed after retries: {last_error}")
}

fn is_retryable_status(status: StatusCode) -> bool {
    status.is_server_error() || matches!(status, StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS)
}

fn is_retryable_send_error(error: &reqwest::Error) -> bool {
    error.is_connect() || error.is_timeout() || error.is_request() || error.is_body()
}

async fn drain_response(
    mut response: Response,
    token: &CancellationToken,
    started_at: Instant,
    timeout: Duration,
) -> Result<()> {
    let deadline = started_at + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!("latency sample timed out");
        }
        let chunk = tokio::select! {
            result = tokio::time::timeout(remaining, response.chunk()) => result.context("latency sample timed out")??,
            () = token.cancelled() => bail!("speed test cancelled"),
        };
        if chunk.is_none() {
            return Ok(());
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_progress(
    app: &AppHandle,
    request: &SpeedTestRequest,
    phase: &'static str,
    stage_index: usize,
    transferred_bytes: u64,
    stage_bytes: u64,
    instant_bps: f64,
    elapsed_ms: f64,
    latency_ms: Option<f64>,
    point: Option<SpeedTestPoint>,
) {
    let _ = app.emit(
        PROGRESS_EVENT,
        SpeedTestProgress {
            run_id: request.run_id.clone(),
            task_id: request.task_id.clone(),
            node_name: request.node_name.clone(),
            phase,
            stage_index,
            transferred_bytes,
            stage_bytes,
            instant_bps,
            elapsed_ms,
            latency_ms,
            point,
        },
    );
}

fn token_for_run(run_id: &str) -> Result<CancellationToken> {
    SPEEDTEST_RUNS
        .lock()
        .get(run_id)
        .cloned()
        .context("speed test run was not prepared")
}

fn ensure_not_cancelled(token: &CancellationToken) -> Result<()> {
    if token.is_cancelled() {
        bail!("speed test cancelled");
    }
    Ok(())
}

fn validate_request(request: &SpeedTestRequest) -> Result<()> {
    validate_run_id(&request.run_id)?;
    if request.task_id.is_empty() || request.task_id.len() > MAX_RUN_ID_BYTES * 2 {
        bail!("invalid speed test task id");
    }
    if request.node_name.is_empty() || request.node_name.len() > MAX_NODE_NAME_BYTES {
        bail!("invalid proxy node name");
    }
    Ok(())
}

fn validate_run_id(run_id: &str) -> Result<()> {
    if run_id.is_empty()
        || run_id.len() > MAX_RUN_ID_BYTES
        || !run_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        bail!("invalid speed test run id");
    }
    Ok(())
}

fn parse_cloudflare_server_time(headers: &header::HeaderMap) -> f64 {
    let Some(value) = headers.get("server-timing").and_then(|value| value.to_str().ok()) else {
        return 0.0;
    };

    let mut fallback_sum = 0.0;
    for metric in value.split(',') {
        let mut parts = metric.trim().split(';');
        let name = parts.next().unwrap_or_default().trim().to_ascii_lowercase();
        let duration = parts.find_map(|part| {
            part.trim()
                .strip_prefix("dur=")
                .and_then(|duration| duration.parse::<f64>().ok())
        });
        let Some(duration) = duration.filter(|duration| *duration > 0.01) else {
            continue;
        };

        if matches!(
            name.as_str(),
            "cfreqdur" | "cfrequestdur" | "cfreqduration" | "cfrequestduration"
        ) {
            return duration;
        }
        if name.starts_with("cfspeed") {
            fallback_sum += duration;
        }
    }
    fallback_sum
}

fn percentile(values: &[f64], percentile: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|left, right| left.partial_cmp(right).unwrap_or(Ordering::Equal));
    let rank = percentile.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lower = rank.floor() as usize;
    let upper = rank.ceil() as usize;
    if lower == upper {
        sorted[lower]
    } else {
        sorted[lower] + (sorted[upper] - sorted[lower]) * (rank - lower as f64)
    }
}

fn mean_jitter(values: &[f64]) -> f64 {
    if values.len() < 2 {
        return 0.0;
    }
    values.windows(2).map(|pair| (pair[1] - pair[0]).abs()).sum::<f64>() / (values.len() - 1) as f64
}

#[cfg(test)]
mod tests {
    use super::{
        SpeedTestConfidence, SpeedTestMode, SpeedTestPoint, SpeedTestPointPhase, SpeedTestWindow,
        adaptive_capacity_min_duration, analyze_capacity, has_rising_tail, has_stable_tail, is_retryable_status,
        mean_jitter, parse_cloudflare_server_time, percentile,
    };
    use reqwest::{
        StatusCode,
        header::{HeaderMap, HeaderValue},
    };
    use std::time::Duration;

    #[test]
    fn percentile_uses_linear_interpolation() {
        assert_eq!(percentile(&[], 0.9), 0.0);
        assert_eq!(percentile(&[30.0, 10.0, 20.0], 0.5), 20.0);
        assert_eq!(percentile(&[10.0, 20.0], 0.9), 19.0);
    }

    #[test]
    fn jitter_uses_consecutive_absolute_deltas() {
        assert_eq!(mean_jitter(&[10.0]), 0.0);
        assert_eq!(mean_jitter(&[10.0, 14.0, 12.0]), 3.0);
    }

    #[test]
    fn capacity_stability_distinguishes_plateau_from_ramp() {
        assert!(has_stable_tail(&[100.0, 106.0, 103.0]));
        assert!(!has_stable_tail(&[100.0, 130.0, 165.0]));
        assert!(has_rising_tail(&[100.0, 130.0, 165.0]));
        assert!(!has_rising_tail(&[100.0, 106.0, 103.0]));
    }

    #[test]
    fn high_latency_extends_capacity_measurement_without_exceeding_mode_cap() {
        let balanced = SpeedTestMode::Balanced.config();
        assert_eq!(adaptive_capacity_min_duration(balanced, 50.0), Duration::from_secs(2));
        assert_eq!(adaptive_capacity_min_duration(balanced, 500.0), Duration::from_secs(3));
        assert_eq!(
            adaptive_capacity_min_duration(balanced, 2_000.0),
            Duration::from_secs(4)
        );
    }

    #[test]
    fn short_capacity_sample_is_reported_as_a_lower_bound() {
        let point = SpeedTestPoint {
            phase: SpeedTestPointPhase::Capacity,
            size_bytes: 8 * 1024 * 1024,
            transferred_bytes: 8 * 1024 * 1024,
            duration_ms: 500.0,
            body_duration_ms: 450.0,
            ttfb_ms: 50.0,
            server_time_ms: 0.0,
            bps: 149_130_808.0,
            completed: true,
            windows: vec![SpeedTestWindow {
                offset_ms: 450.0,
                duration_ms: 450.0,
                transferred_bytes: 8 * 1024 * 1024,
                bps: 149_130_808.0,
            }],
        };
        let metrics = analyze_capacity(&point, Duration::from_secs(2));
        assert_eq!(metrics.confidence, SpeedTestConfidence::LowerBound);
    }

    #[test]
    fn converged_capacity_uses_only_rolling_window_rates() {
        let rates = [100_000_000.0, 106_000_000.0, 103_000_000.0];
        let point = SpeedTestPoint {
            phase: SpeedTestPointPhase::Capacity,
            size_bytes: 32 * 1024 * 1024,
            transferred_bytes: 30 * 1024 * 1024,
            duration_ms: 2_200.0,
            body_duration_ms: 2_100.0,
            ttfb_ms: 100.0,
            server_time_ms: 0.0,
            // Deliberately larger than every rolling window: it must not leak
            // into the peak calculation when window data is available.
            bps: 200_000_000.0,
            completed: false,
            windows: rates
                .into_iter()
                .enumerate()
                .map(|(index, bps)| SpeedTestWindow {
                    offset_ms: (index + 1) as f64 * 500.0,
                    duration_ms: 500.0,
                    transferred_bytes: (bps / 16.0) as u64,
                    bps,
                })
                .collect(),
        };
        let metrics = analyze_capacity(&point, Duration::from_secs(2));
        assert_eq!(metrics.confidence, SpeedTestConfidence::Stable);
        assert_eq!(metrics.peak_bps, 106_000_000.0);
        assert!(metrics.sustained_bps <= metrics.peak_bps);
    }

    #[test]
    fn rising_capacity_after_minimum_is_still_a_lower_bound() {
        let mut point = SpeedTestPoint {
            phase: SpeedTestPointPhase::Capacity,
            size_bytes: 32 * 1024 * 1024,
            transferred_bytes: 24 * 1024 * 1024,
            duration_ms: 4_100.0,
            body_duration_ms: 4_000.0,
            ttfb_ms: 100.0,
            server_time_ms: 0.0,
            bps: 140_000_000.0,
            completed: false,
            windows: Vec::new(),
        };
        point.windows = [100_000_000.0, 130_000_000.0, 165_000_000.0]
            .into_iter()
            .enumerate()
            .map(|(index, bps)| SpeedTestWindow {
                offset_ms: (index + 1) as f64 * 500.0,
                duration_ms: 500.0,
                transferred_bytes: (bps / 16.0) as u64,
                bps,
            })
            .collect();
        let metrics = analyze_capacity(&point, Duration::from_secs(2));
        assert_eq!(metrics.confidence, SpeedTestConfidence::LowerBound);
    }

    #[test]
    fn retries_only_transient_http_statuses() {
        assert!(is_retryable_status(StatusCode::REQUEST_TIMEOUT));
        assert!(is_retryable_status(StatusCode::TOO_MANY_REQUESTS));
        assert!(is_retryable_status(StatusCode::BAD_GATEWAY));
        assert!(!is_retryable_status(StatusCode::BAD_REQUEST));
        assert!(!is_retryable_status(StatusCode::UNAUTHORIZED));
    }

    #[test]
    fn cloudflare_server_timing_prefers_request_duration() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "server-timing",
            HeaderValue::from_static("cfSpeedDownload;dur=1.25, cfRequestDuration;dur=3.5"),
        );
        assert_eq!(parse_cloudflare_server_time(&headers), 3.5);
    }
}
