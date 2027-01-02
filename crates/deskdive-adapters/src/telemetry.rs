use deskdive_core::{
    EchoCancellation, EffectDisposition, LogicalEffectId, PixelRect, PositionSource, ProposalSource,
};
use std::io;
use std::path::Path;
use tracing::Level;
use tracing_appender::non_blocking::NonBlocking;
pub use tracing_appender::non_blocking::WorkerGuard;

pub const TELEMETRY_TARGET: &str = "deskdive::telemetry";

/// Log output format selected via `--log-format`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LogOutputFormat {
    #[default]
    Text,
    Jsonl,
}

/// Returns true only when opt-in benchmark telemetry is enabled on [`TELEMETRY_TARGET`].
#[inline]
pub fn telemetry_enabled() -> bool {
    tracing::enabled!(target: TELEMETRY_TARGET, Level::INFO)
}

/// Creates a non-blocking log writer (`WorkerGuard` must be held for process lifetime).
/// Logs strictly go to `stderr` or a rolling log file — never to `stdout`.
pub fn create_log_writer(log_file: Option<&Path>) -> io::Result<(NonBlocking, WorkerGuard)> {
    match log_file {
        Some(path) => {
            let dir = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            if !dir.exists() {
                std::fs::create_dir_all(dir)?;
            }
            let prefix = path
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("deskdive.log");
            let file_appender = tracing_appender::rolling::daily(dir, prefix);
            Ok(tracing_appender::non_blocking(file_appender))
        }
        None => Ok(tracing_appender::non_blocking(io::stderr())),
    }
}

/// Payload for opt-in `SessionHeader` telemetry event.
#[derive(Clone, Debug)]
pub struct SessionHeaderEvent<'a> {
    pub build_revision: &'a str,
    pub effective_routes: &'a str,
    pub audio_devices: &'a str,
    pub echo_cancellation: EchoCancellation,
    pub transport_type: &'a str,
}

/// Payload for opt-in `ModelActivity` telemetry event.
#[derive(Clone, Debug)]
pub struct ModelActivityEvent<'a> {
    pub role: &'a str,
    pub audio_in_to_audio_out_ms: Option<u64>,
    pub barge_in_to_silence_ms: Option<u64>,
    pub position_source: PositionSource,
    pub http_ttft_ms: Option<u64>,
    pub duration_ms: Option<u64>,
    /// Preserves measured `Some(0)` vs unreported `None`.
    pub prompt_cache_hit_tokens: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub reconnects: u32,
}

/// Payload for opt-in `Observation` telemetry event.
#[derive(Clone, Debug)]
pub struct ObservationEvent {
    pub acquired_mono_us: u64,
    pub roi: Option<PixelRect>,
    pub change_ratio: f64,
    pub encode_duration_ms: u64,
    pub image_bytes: usize,
    pub audio_gaps: u32,
}

/// Payload for opt-in `Effect` telemetry event.
#[derive(Clone, Debug)]
pub struct EffectEvent<'a> {
    pub proposal_source: ProposalSource,
    pub effect_id: LogicalEffectId,
    pub frame_to_action_ms: Option<u64>,
    pub takeover_latency_ms: Option<u64>,
    pub disposition: &'a EffectDisposition,
}

/// Emits `SessionHeader` only when `tracing::enabled!` is true.
pub fn emit_session_header(ev: &SessionHeaderEvent<'_>) {
    if !tracing::enabled!(target: TELEMETRY_TARGET, Level::INFO) {
        return;
    }
    tracing::info!(
        target: TELEMETRY_TARGET,
        event = "SessionHeader",
        build_revision = ev.build_revision,
        effective_routes = ev.effective_routes,
        audio_devices = ev.audio_devices,
        echo_cancellation = ?ev.echo_cancellation,
        transport_type = ev.transport_type,
        "SessionHeader"
    );
}

/// Emits `ModelActivity` only when `tracing::enabled!` is true.
pub fn emit_model_activity(ev: &ModelActivityEvent<'_>) {
    if !tracing::enabled!(target: TELEMETRY_TARGET, Level::INFO) {
        return;
    }
    tracing::info!(
        target: TELEMETRY_TARGET,
        event = "ModelActivity",
        role = ev.role,
        audio_in_to_audio_out_ms = ?ev.audio_in_to_audio_out_ms,
        barge_in_to_silence_ms = ?ev.barge_in_to_silence_ms,
        position_source = ?ev.position_source,
        http_ttft_ms = ?ev.http_ttft_ms,
        duration_ms = ?ev.duration_ms,
        prompt_cache_hit_tokens = ?ev.prompt_cache_hit_tokens,
        input_tokens = ?ev.input_tokens,
        output_tokens = ?ev.output_tokens,
        reconnects = ev.reconnects,
        "ModelActivity"
    );
}

/// Emits `Observation` only when `tracing::enabled!` is true.
pub fn emit_observation(ev: &ObservationEvent) {
    if !tracing::enabled!(target: TELEMETRY_TARGET, Level::INFO) {
        return;
    }
    tracing::info!(
        target: TELEMETRY_TARGET,
        event = "Observation",
        acquired_mono_us = ev.acquired_mono_us,
        roi = ?ev.roi,
        change_ratio = ev.change_ratio,
        encode_duration_ms = ev.encode_duration_ms,
        image_bytes = ev.image_bytes,
        audio_gaps = ev.audio_gaps,
        "Observation"
    );
}

/// Emits `Effect` only when `tracing::enabled!` is true.
pub fn emit_effect(ev: &EffectEvent<'_>) {
    if !tracing::enabled!(target: TELEMETRY_TARGET, Level::INFO) {
        return;
    }
    tracing::info!(
        target: TELEMETRY_TARGET,
        event = "Effect",
        proposal_source = ?ev.proposal_source,
        effect_id = ev.effect_id.0,
        frame_to_action_ms = ?ev.frame_to_action_ms,
        takeover_latency_ms = ?ev.takeover_latency_ms,
        disposition = ?ev.disposition,
        "Effect"
    );
}
