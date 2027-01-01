use crate::cli::{
    AgentArgs, Cli, CodecArg, Commands, ConnectArgs, DoctorArgs, McpArgs, RecordArgs,
    SessionBackendArg,
};
use crate::hud::HudHandle;
use deskdive_adapters::{
    ChatCompletionsAdapter, ChatCompletionsConfig, ConfigError, DecodedPayload, DesktopRecorder,
    DuplexSessionConfig, EffectEvent, GeminiLiveAdapter, GenaiAdapter, GenaiConfig,
    GenaiProviderKind, HostKind, IncrementalToolDecoder, IpcCommand, JsonToolCodec,
    LocalDuplexBinaryAdapter, LogOutputFormat, McpRuntimeContext, Memory, MiniCpmORealtimeAdapter,
    ModelActivityEvent, ObservationEvent, OpenAiRealtimeAdapter, OverlayRenderReceipt,
    ProviderAuthProbe, ProviderKind, QwenOmniRealtimeAdapter, ResolvedConfig, ResolvedProvider,
    SecretResolver, SessionHeaderEvent, ToolCodec, ToolCodecKind, TurnStream, WorkerGuard,
    XmlTagCodec, connect_host, default_config_path, default_ipc_endpoint, disconnect_host,
    emit_effect, emit_model_activity, emit_observation, emit_session_header, load_config,
    overlay_receipt_to_outcome, print_mcp_config_json, probe_provider_auth, probe_system_ffmpeg,
    resolve_config, send_ipc_command, serve_stdio_mcp, start_ipc_control_listener,
    start_ipc_stop_listener,
};
use deskdive_core::{
    Action, ActionSequence, ActiveWindowInfo, AudioConfig, AudioOrigin, Cancel, CaptureOutcome,
    CaptureRequest, CaptureTimestamp, DuplexCapabilities, DuplexControl, DuplexFeed,
    DuplexFeedItem, DuplexOutput, DuplexOutputEvent, DuplexSession, EchoCancellation,
    EffectDisposition, ExecutionMode, InputOutcome, LogicalEffectId, MemoryRecord, NormalizedPoint,
    Observation, ObservationRef, OverlayShape, Owner, OwnerCommand, OwnerEvent, PlaybackFact,
    PositionSource, PromptBlock, PromptProjection, ProposalSource, SemanticAction,
    SemanticsRequest, SessionClock, TakeoverReceiver, TimeSpan, TimelineEventKind, ToolResult,
    Topology, TurnClient, TurnContent, TurnEvent, TurnMessage, TurnRequest, TurnRole, TurnRoute,
    TurnToolCall, TurnUsage, UserBoundaries, ViewportTransform,
};
use deskdive_platform::{AudioPipelineController, PlatformPorts, create_platform_ports};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::future::poll_fn;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields};
use tracing_subscriber::registry::LookupSpan;

struct JsonlEventFormat;

struct JsonlVisitor<'a> {
    fields: &'a mut Map<String, Value>,
}

impl Visit for JsonlVisitor<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.fields.insert(
            field.name().to_string(),
            Value::String(format!("{value:?}")),
        );
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.fields
            .insert(field.name().to_string(), Value::String(value.to_string()));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.fields
            .insert(field.name().to_string(), Value::Number(value.into()));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.fields
            .insert(field.name().to_string(), Value::Number(value.into()));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.fields
            .insert(field.name().to_string(), Value::Bool(value));
    }
}

impl<S, N> FormatEvent<S, N> for JsonlEventFormat
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        _ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> std::fmt::Result {
        let mut fields = Map::new();
        let mut visitor = JsonlVisitor {
            fields: &mut fields,
        };
        event.record(&mut visitor);

        let line = json!({
            "level": event.metadata().level().as_str(),
            "target": event.metadata().target(),
            "fields": fields,
        });
        writeln!(writer, "{line}")
    }
}

pub fn init_logging(cli: &Cli) -> Result<WorkerGuard, String> {
    let (writer, guard) =
        deskdive_adapters::create_log_writer(cli.log_file.as_deref()).map_err(|e| e.to_string())?;
    let filter = match &cli.log {
        Some(spec) => {
            EnvFilter::try_new(spec).map_err(|e| format!("invalid --log `{spec}`: {e}"))?
        }
        None => EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
    };

    let format: LogOutputFormat = cli.log_format.into();
    match format {
        LogOutputFormat::Text => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(writer)
                .with_ansi(false)
                .try_init();
        }
        LogOutputFormat::Jsonl => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(writer)
                .event_format(JsonlEventFormat)
                .try_init();
        }
    }

    Ok(guard)
}

#[derive(Clone, Debug, Serialize)]
struct EffectiveHud {
    enabled: bool,
    style: String,
    anchor: String,
    monitor: Option<String>,
    scale: f64,
    top_offset: i32,
    skin: String,
}

#[derive(Clone, Debug, Serialize)]
struct SettledEffectReport {
    effect_id: u64,
    source: ProposalSource,
    disposition: EffectDisposition,
    kind: String,
    action: Option<Action>,
    sequence: Option<ActionSequence>,
    semantic: Option<SemanticAction>,
}

#[derive(Clone, Debug, Serialize)]
struct RunReport {
    version: u32,
    mode: ExecutionMode,
    topology: String,
    locale: Option<String>,
    native_wayland: bool,
    hud: EffectiveHud,
    text: String,
    speech: String,
    reasoning: String,
    effects: Vec<SettledEffectReport>,
    usage: TurnUsage,
    turns_executed: usize,
}

enum TurnBackend {
    ChatCompletions(ChatCompletionsAdapter),
    Genai(GenaiAdapter),
}

impl TurnBackend {
    fn from_resolved(provider: &ResolvedProvider, timeout_secs: u64) -> Result<Self, String> {
        let timeout = Duration::from_secs(timeout_secs);
        match provider.kind {
            ProviderKind::OpenAiCompat => ChatCompletionsAdapter::new(ChatCompletionsConfig {
                endpoint: provider.endpoint.clone(),
                model: provider.model.clone(),
                api_key: provider.api_key.clone(),
                extra_body: provider.extra_body.clone(),
                headers: provider.headers.clone(),
                query_params: provider.query_params.clone(),
                timeout,
            })
            .map(Self::ChatCompletions)
            .map_err(|e| e.to_string()),
            ProviderKind::Anthropic | ProviderKind::Gemini | ProviderKind::OpenAiResponses => {
                let kind = match provider.kind {
                    ProviderKind::Anthropic => GenaiProviderKind::Anthropic,
                    ProviderKind::Gemini => GenaiProviderKind::Gemini,
                    ProviderKind::OpenAiResponses => GenaiProviderKind::OpenAiResponses,
                    _ => unreachable!(),
                };
                GenaiAdapter::new(GenaiConfig {
                    kind,
                    endpoint: provider.endpoint.clone(),
                    model: provider.model.clone(),
                    api_key: provider.api_key.clone(),
                    extra_body: provider.extra_body.clone(),
                    headers: provider.headers.clone(),
                    query_params: provider.query_params.clone(),
                    timeout,
                })
                .map(Self::Genai)
                .map_err(|e| e.to_string())
            }
            other => Err(format!(
                "provider `{}` has duplex kind `{other:?}` which cannot run as HTTP TurnClient",
                provider.name
            )),
        }
    }

    fn capabilities(&self) -> deskdive_core::TurnCapabilities {
        match self {
            Self::ChatCompletions(a) => a.capabilities(),
            Self::Genai(a) => a.capabilities(),
        }
    }
}

enum DuplexBackend {
    OpenAiRealtime(OpenAiRealtimeAdapter),
    MiniCpmORealtime(MiniCpmORealtimeAdapter),
    GeminiLive(GeminiLiveAdapter),
    QwenOmniRealtime(QwenOmniRealtimeAdapter),
    LocalDuplexBinary(LocalDuplexBinaryAdapter),
}

impl DuplexBackend {
    fn from_resolved(provider: &ResolvedProvider, timeout_secs: u64) -> Result<Self, String> {
        let cfg = DuplexSessionConfig {
            endpoint: provider.endpoint.clone(),
            model: provider.model.clone(),
            api_key: provider.api_key.clone(),
            extra_body: provider.extra_body.clone(),
            headers: provider.headers.clone(),
            query_params: provider.query_params.clone(),
            subprotocol: provider.subprotocol.clone(),
            tool_codec: provider.tool_codec,
            audio_in_hz: provider.audio_in_hz,
            audio_out_hz: provider.audio_out_hz,
            vision_cap: provider.vision_cap,
            timeout: Duration::from_secs(timeout_secs),
        };
        match provider.kind {
            ProviderKind::OpenAiRealtime => OpenAiRealtimeAdapter::new(cfg)
                .map(Self::OpenAiRealtime)
                .map_err(|e| e.to_string()),
            ProviderKind::MiniCpmORealtime => MiniCpmORealtimeAdapter::new(cfg)
                .map(Self::MiniCpmORealtime)
                .map_err(|e| e.to_string()),
            ProviderKind::GeminiLive => GeminiLiveAdapter::new(cfg)
                .map(Self::GeminiLive)
                .map_err(|e| e.to_string()),
            ProviderKind::QwenOmniRealtime => QwenOmniRealtimeAdapter::new(cfg)
                .map(Self::QwenOmniRealtime)
                .map_err(|e| e.to_string()),
            ProviderKind::LocalDuplex => LocalDuplexBinaryAdapter::new(cfg)
                .map(Self::LocalDuplexBinary)
                .map_err(|e| e.to_string()),
            other => Err(format!(
                "provider `{}` has turn kind `{other:?}` which cannot run as WebSocket DuplexSession",
                provider.name
            )),
        }
    }

    fn capabilities(&self) -> DuplexCapabilities {
        match self {
            Self::OpenAiRealtime(a) => a.capabilities(),
            Self::MiniCpmORealtime(a) => a.capabilities(),
            Self::GeminiLive(a) => a.capabilities(),
            Self::QwenOmniRealtime(a) => a.capabilities(),
            Self::LocalDuplexBinary(a) => a.capabilities(),
        }
    }

    async fn run(
        self,
        feed: DuplexFeed,
        output: DuplexOutput,
        cancel: Cancel,
    ) -> Result<(), deskdive_core::ModelError> {
        match self {
            Self::OpenAiRealtime(a) => a.run(feed, output, cancel).await,
            Self::MiniCpmORealtime(a) => a.run(feed, output, cancel).await,
            Self::GeminiLive(a) => a.run(feed, output, cancel).await,
            Self::QwenOmniRealtime(a) => a.run(feed, output, cancel).await,
            Self::LocalDuplexBinary(a) => a.run(feed, output, cancel).await,
        }
    }
}

#[derive(Clone)]
enum CodecBackend {
    Json(JsonToolCodec),
    Xml(XmlTagCodec),
}

impl CodecBackend {
    fn new(kind: CodecArg) -> Self {
        match kind {
            CodecArg::Json => Self::Json(JsonToolCodec::new()),
            CodecArg::Xml => Self::Xml(XmlTagCodec::new()),
        }
    }

    fn for_provider(cli_override: Option<CodecArg>, provider: Option<&ResolvedProvider>) -> Self {
        let cfg_kind = provider.and_then(|p| p.tool_codec).map(|k| match k {
            ToolCodecKind::Json => CodecArg::Json,
            ToolCodecKind::Xml => CodecArg::Xml,
        });
        Self::new(cli_override.or(cfg_kind).unwrap_or_default())
    }

    fn definitions(&self) -> deskdive_core::ToolDefinitions {
        match self {
            Self::Json(c) => c.definitions(),
            Self::Xml(c) => c.definitions(),
        }
    }

    fn decoder(&self, view: ObservationRef) -> IncrementalToolDecoder {
        match self {
            Self::Json(c) => c.decoder(view),
            Self::Xml(c) => c.decoder(view),
        }
    }

    fn encode_result(&self, result: &ToolResult) -> deskdive_core::EncodedResult {
        match self {
            Self::Json(c) => c.encode_result(result),
            Self::Xml(c) => c.encode_result(result),
        }
    }
}

pub async fn run_cli(cli: Cli, hud_handle: HudHandle) -> Result<(), String> {
    let (mode, dev_mode, task_args) = match &cli.command {
        Some(Commands::Run(run_args)) => {
            let task_mode = run_args.task_kind.map(ExecutionMode::from);
            (task_mode, run_args.dev, run_args.task.clone())
        }
        Some(Commands::Plan(task_args)) => (Some(ExecutionMode::Plan), false, task_args.clone()),
        Some(Commands::Guide(task_args)) => (Some(ExecutionMode::Guide), false, task_args.clone()),
        Some(Commands::Agent(agent_args)) => return run_agent_cmd(&cli, agent_args).await,
        Some(Commands::Mcp(mcp_args)) => return run_mcp_cmd(&cli, mcp_args, hud_handle).await,
        Some(Commands::Connect(conn_args)) => return run_connect_cmd(&cli, conn_args, true),
        Some(Commands::Disconnect(conn_args)) => return run_connect_cmd(&cli, conn_args, false),
        Some(Commands::Stop) => return run_stop_cmd(&cli),
        Some(Commands::Resume) => return run_resume_cmd(&cli),
        Some(Commands::Doctor(doc_args)) => return run_doctor_cmd(&cli, doc_args).await,
        Some(Commands::SelfCheck) => return run_self_check_cmd(&cli),
        Some(Commands::Record(rec_args)) => return run_record_cmd(&cli, rec_args).await,
        None => {
            if !std::io::stdin().is_terminal() {
                tracing::warn!(
                    "no subcommand given on non-TTY stdin; defaulting to `deskdive mcp` (pass `mcp` explicitly in host configs)"
                );
                return run_mcp_cmd(
                    &cli,
                    &McpArgs {
                        attach_only: false,
                        print_config: false,
                        observation_json: None,
                    },
                    hud_handle,
                )
                .await;
            }
            return Err(
                "no subcommand given; run `deskdive --help` or pass one of: run, plan, guide, agent, mcp, connect, disconnect, stop, resume, doctor, self-check, record"
                    .to_string(),
            );
        }
    };

    let native_wayland = resolve_session_backend(cli.session, cli.forget_session);
    let (raw_cfg, source_path) = load_config(cli.config.as_deref()).map_err(|e| format!("{e}"))?;
    let secrets = SecretResolver::new();
    let resolved = resolve_config(&raw_cfg, source_path, &secrets).map_err(|e| format!("{e}"))?;

    let effective_mode = mode.unwrap_or(resolved.task_kind);
    let hud = EffectiveHud {
        enabled: cli.hud || dev_mode,
        style: cli
            .hud_style
            .clone()
            .unwrap_or_else(|| resolved.hud_style.clone()),
        anchor: cli
            .hud_anchor
            .clone()
            .unwrap_or_else(|| resolved.hud_anchor.clone()),
        monitor: cli.hud_monitor.clone(),
        scale: cli.hud_scale.unwrap_or(resolved.hud_scale),
        top_offset: cli.hud_top_offset.unwrap_or(0),
        skin: cli.skin.clone().unwrap_or_else(|| "default".to_string()),
    };

    let prompt = task_args
        .task
        .clone()
        .or_else(|| task_args.prompt.clone())
        .unwrap_or_else(|| "Inspect the current desktop state and report readiness.".to_string());
    let primary_provider_name = match &resolved.routes.topology {
        Topology::BrainOnly { brain } | Topology::Split { brain, .. } => brain.provider.as_str(),
        Topology::FullDuplex { duplex } | Topology::Hybrid { duplex, .. } => {
            duplex.provider.as_str()
        }
    };
    let max_turns = task_args.max_turns.unwrap_or(4).max(1);
    let is_fixture_mode = task_args.observation_json.is_some();

    let wall_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    let clock = SessionClock::new(wall_ms);

    let ports = build_session_ports(native_wayland, clock.clone(), &hud_handle);
    let mut takeover_rx = ports.input.subscribe_takeover();

    let mut owner = Owner::new(
        resolved.routes.topology.clone(),
        effective_mode,
        resolved.boundaries.clone(),
    );
    owner.set_native_wayland(native_wayland);

    let mut memory = open_session_memory(dev_mode, clock.origin_wall_ms())?;

    let topology_name = match &resolved.routes.topology {
        Topology::BrainOnly { .. } => "brain_only",
        Topology::Split { .. } => "split",
        Topology::FullDuplex { .. } => "full_duplex",
        Topology::Hybrid { .. } => "hybrid",
    };

    let (initial_obs, has_observed_geometry) = load_or_build_observation(
        task_args.observation_json.as_deref(),
        hud.monitor.as_deref(),
        &clock,
        &*ports.perception,
    )?;

    emit_observation(&ObservationEvent {
        acquired_mono_us: initial_obs.acquired.mono_us,
        roi: initial_obs.roi,
        change_ratio: 1.0,
        encode_duration_ms: 0,
        image_bytes: initial_obs
            .encoded
            .as_ref()
            .map_or(0, |img| img.bytes.len()),
        audio_gaps: 0,
    });

    let obs_cmds = owner.handle(OwnerEvent::ObservationArrived {
        observation: initial_obs,
        target_invalidated: false,
    });
    record_owner_timeline_cmds(&obs_cmds, &mut memory, &clock)?;

    let session_cancel = Cancel::new();
    let ipc_input = Arc::clone(&ports.input);
    let ipc_cancel = session_cancel.clone();
    let _ipc_guard = if !is_fixture_mode || std::env::var_os("DESKDIVE_IPC_SOCKET").is_some() {
        start_ipc_stop_listener(None, move || {
            ipc_cancel.cancel();
            ipc_input.emergency_release().held_after
        })
        .ok()
    } else {
        None
    };

    let codec = CodecBackend::for_provider(
        task_args.codec,
        resolved.providers.get(primary_provider_name),
    );
    let report = match &resolved.routes.topology {
        Topology::BrainOnly { .. } | Topology::Split { .. } => {
            execute_http_session(
                &resolved,
                &mut owner,
                &mut memory,
                &clock,
                task_args.codec,
                &codec,
                &ports,
                &mut takeover_rx,
                &hud_handle,
                &session_cancel,
                is_fixture_mode,
                has_observed_geometry,
                effective_mode,
                topology_name,
                cli.locale.clone(),
                native_wayland,
                hud,
                prompt,
                max_turns,
            )
            .await?
        }
        Topology::FullDuplex { .. } | Topology::Hybrid { .. } => {
            execute_duplex_session(
                &resolved,
                &mut owner,
                &mut memory,
                &clock,
                task_args.codec,
                &codec,
                &ports,
                &mut takeover_rx,
                &hud_handle,
                &session_cancel,
                is_fixture_mode,
                has_observed_geometry,
                effective_mode,
                topology_name,
                cli.locale.clone(),
                native_wayland,
                hud,
                prompt,
                max_turns,
            )
            .await?
        }
    };

    hud_handle.clear();

    if cli.json {
        let json_out = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
        println!("{json_out}");
    } else {
        if !report.text.trim().is_empty() {
            println!("{}", report.text.trim());
        } else if !report.speech.trim().is_empty() {
            println!("{}", report.speech.trim());
        }
        if !report.effects.is_empty() {
            println!("[effects settled: {}]", report.effects.len());
        }
    }

    Ok(())
}

fn session_pref_path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".local").join("state"))
        })
        .unwrap_or_else(std::env::temp_dir);
    base.join("deskdive").join("session_backend")
}

pub(crate) fn peek_session_backend(explicit: Option<SessionBackendArg>, forget: bool) -> bool {
    if let Some(sel) = explicit {
        return matches!(sel, SessionBackendArg::Wayland);
    }
    if !forget && let Ok(saved) = fs::read_to_string(session_pref_path()) {
        let s = saved.trim();
        if s.eq_ignore_ascii_case("wayland") {
            return true;
        }
        if s.eq_ignore_ascii_case("x11") {
            return false;
        }
    }
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

fn build_session_ports(
    native_wayland: bool,
    clock: SessionClock,
    hud: &HudHandle,
) -> PlatformPorts {
    #[cfg(target_os = "linux")]
    {
        let mut ports = create_platform_ports(native_wayland, clock);
        if hud.is_live() {
            ports.perception = Arc::new(HudExcludingPerception {
                inner: ports.perception,
                hud: hud.clone(),
            });
        }
        ports
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = hud;
        create_platform_ports(native_wayland, clock)
    }
}

#[cfg(target_os = "linux")]
struct HudExcludingPerception {
    inner: Arc<dyn deskdive_core::DesktopPerception>,
    hud: HudHandle,
}

#[cfg(target_os = "linux")]
struct CaptureHideGuard<'a> {
    hud: &'a HudHandle,
    id: u64,
}

#[cfg(target_os = "linux")]
impl Drop for CaptureHideGuard<'_> {
    fn drop(&mut self) {
        self.hud.release_capture_hide(self.id);
    }
}

#[cfg(target_os = "linux")]
impl deskdive_core::DesktopPerception for HudExcludingPerception {
    fn capture(&self, req: CaptureRequest) -> CaptureOutcome {
        let _guard = if req.include_image {
            match self.hud.acquire_capture_hide() {
                Ok(id) => Some(CaptureHideGuard { hud: &self.hud, id }),
                Err(err) => {
                    return CaptureOutcome::Failed {
                        reason: format!("HUD capture exclusion failed: {err}"),
                    };
                }
            }
        } else {
            None
        };
        self.inner.capture(req)
    }

    fn semantics(&self, req: SemanticsRequest) -> deskdive_core::SemanticsOutcome {
        self.inner.semantics(req)
    }
}

fn resolve_session_backend(explicit: Option<SessionBackendArg>, forget: bool) -> bool {
    let pref_path = session_pref_path();
    if forget {
        let _ = fs::remove_file(&pref_path);
    }
    if let Some(sel) = explicit {
        if let Some(parent) = pref_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let val = match sel {
            SessionBackendArg::Wayland => "wayland",
            SessionBackendArg::X11 => "x11",
        };
        let _ = fs::write(&pref_path, val);
    }
    peek_session_backend(explicit, forget)
}

fn open_session_memory(dev_mode: bool, origin_wall_ms: i64) -> Result<Memory, String> {
    let tmp_media = std::env::temp_dir().join("deskdive-dev-media");
    let tmp_md = std::env::temp_dir().join("deskdive-dev-memory.md");
    if dev_mode {
        return Memory::open_in_memory(&tmp_media, &tmp_md, origin_wall_ms)
            .map_err(|e| e.to_string());
    }
    let data_base = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".local").join("share"))
        })
        .unwrap_or_else(std::env::temp_dir);
    let root = data_base.join("deskdive");
    if fs::create_dir_all(&root).is_ok() {
        let md = root.join("memory.md");
        if let Ok(mem) = Memory::open(&root, &md, origin_wall_ms) {
            return Ok(mem);
        }
    }
    Memory::open_in_memory(&tmp_media, &tmp_md, origin_wall_ms).map_err(|e| e.to_string())
}

fn load_or_build_observation(
    fixture_path: Option<&Path>,
    monitor_override: Option<&str>,
    clock: &SessionClock,
    perception: &dyn deskdive_core::DesktopPerception,
) -> Result<(Observation, bool), String> {
    if let Some(path) = fixture_path {
        let raw = fs::read_to_string(path).map_err(|e| {
            format!(
                "failed to read --observation-json `{}`: {e}",
                path.display()
            )
        })?;
        let mut obs: Observation = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid --observation-json `{}`: {e}", path.display()))?;
        if let Some(m) = monitor_override {
            obs.transform.monitor_id = m.to_string();
        }
        return Ok((obs, true));
    }

    if let CaptureOutcome::Ok(mut obs) = perception.capture(CaptureRequest {
        monitor_id: monitor_override.map(str::to_string),
        roi: None,
        max_size: None,
        min_acquired_at_us: None,
        include_image: true,
    }) {
        if let Some(m) = monitor_override {
            obs.transform.monitor_id = m.to_string();
        }
        return Ok((obs, true));
    }

    Ok((
        Observation {
            id: 1,
            surface_id: 1,
            acquired: CaptureTimestamp {
                mono_us: clock.now_us(),
                bracket_end_us: None,
                source: PositionSource::Estimated,
            },
            transform: ViewportTransform {
                monitor_id: monitor_override.unwrap_or("primary").to_string(),
                virtual_x: 0,
                virtual_y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
            },
            roi: None,
            base_observation_id: None,
            changed_tiles: Vec::new(),
            dhash: 0,
            encoded: None,
            active_window: Some(ActiveWindowInfo {
                app_id: None,
                title: Some("headless".to_string()),
                surface_id: None,
                bounds: None,
            }),
            scene_revision: 1,
        },
        false,
    ))
}

fn record_owner_timeline_cmds(
    cmds: &[OwnerCommand],
    memory: &mut Memory,
    clock: &SessionClock,
) -> Result<(), String> {
    for cmd in cmds {
        if let OwnerCommand::RecordTimeline(kind) = cmd {
            let (kind_name, text) = match kind {
                TimelineEventKind::Observation { observation_id, .. } => {
                    ("observation", format!("observation {observation_id}"))
                }
                TimelineEventKind::ActionProposed {
                    effect_id, action, ..
                } => (
                    "action_proposed",
                    format!("effect {} {action:?}", effect_id.0),
                ),
                TimelineEventKind::ActionSettled {
                    effect_id,
                    disposition,
                } => (
                    "action_settled",
                    format!("effect {} {disposition:?}", effect_id.0),
                ),
                other => ("timeline", format!("{other:?}")),
            };
            let payload_json = serde_json::to_string(kind).unwrap_or_else(|_| "{}".to_string());
            memory
                .cold
                .record_event(&MemoryRecord {
                    id: None,
                    session_id: "cli-session".to_string(),
                    mono_us: clock.now_us(),
                    wall_ms: clock.origin_wall_ms(),
                    kind: kind_name.to_string(),
                    origin: AudioOrigin::None,
                    app_id: None,
                    text,
                    payload_json,
                })
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn execute_http_session(
    resolved: &ResolvedConfig,
    owner: &mut Owner,
    memory: &mut Memory,
    clock: &SessionClock,
    cli_codec: Option<CodecArg>,
    codec: &CodecBackend,
    ports: &PlatformPorts,
    takeover_rx: &mut TakeoverReceiver,
    hud_handle: &HudHandle,
    session_cancel: &Cancel,
    is_fixture_mode: bool,
    mut has_observed_geometry: bool,
    mode: ExecutionMode,
    topology_name: &str,
    locale: Option<String>,
    native_wayland: bool,
    hud: EffectiveHud,
    prompt: String,
    max_turns: usize,
) -> Result<RunReport, String> {
    emit_session_header(&SessionHeaderEvent {
        build_revision: env!("CARGO_PKG_VERSION"),
        effective_routes: topology_name,
        audio_devices: if is_fixture_mode {
            "headless-fixture"
        } else {
            "platform-standby"
        },
        echo_cancellation: EchoCancellation::Unavailable,
        transport_type: "http-turn",
    });

    let (brain_route, actor_route) = match &resolved.routes.topology {
        Topology::BrainOnly { brain } => (brain, None),
        Topology::Split { brain, actor } => (brain, Some(actor)),
        Topology::FullDuplex { .. } | Topology::Hybrid { .. } => {
            unreachable!("duplex topologies route through execute_duplex_session")
        }
    };

    let brain_provider = resolved
        .providers
        .get(&brain_route.provider)
        .ok_or_else(|| format!("missing resolved brain provider `{}`", brain_route.provider))?;
    let brain_client = TurnBackend::from_resolved(brain_provider, resolved.model_timeout_secs)?;

    let actor_client = if let Some(ar) = actor_route {
        let actor_provider = resolved
            .providers
            .get(&ar.provider)
            .ok_or_else(|| format!("missing resolved actor provider `{}`", ar.provider))?;
        Some((
            ar,
            TurnBackend::from_resolved(actor_provider, resolved.model_timeout_secs)?,
            actor_provider.extra_body.clone(),
            CodecBackend::for_provider(cli_codec, Some(actor_provider)),
        ))
    } else {
        None
    };

    let mut sys_text =
        format!("You are DeskDive desktop control agent running in `{mode:?}` mode.");
    if let Some(loc) = &locale {
        sys_text.push_str(&format!(" Respond in operator locale `{loc}`."));
    }

    let projection = PromptProjection {
        shared_prefix: vec![PromptBlock {
            label: "system".to_string(),
            text: sys_text,
            image: None,
        }],
        route_suffix: vec![PromptBlock {
            label: "user".to_string(),
            text: format!(
                "Viewport: {}x{}, active mode={mode:?}, wayland={native_wayland}.",
                owner
                    .timeline
                    .latest_observation()
                    .map_or(1920, |o| o.transform.width),
                owner
                    .timeline
                    .latest_observation()
                    .map_or(1080, |o| o.transform.height),
            ),
            image: None,
        }],
        epoch: owner.basis.epoch,
    };

    let mut initial_parts = vec![TurnContent::Text(prompt)];
    if let Some(obs) = owner.timeline.latest_observation()
        && let Some(encoded) = &obs.encoded
    {
        initial_parts.push(TurnContent::Image(encoded.clone()));
    }
    let mut messages = vec![TurnMessage {
        role: TurnRole::User,
        content: initial_parts,
        reasoning_content: None,
        tool_calls: Vec::new(),
        tool_call_id: None,
    }];

    let mut effects_out = Vec::new();
    let holds = HoldExpiryTracker::new(Arc::clone(&ports.input), is_fixture_mode);
    let mut final_text = String::new();
    let mut final_speech = String::new();
    let mut final_reasoning = String::new();
    let mut total_usage = TurnUsage::default();
    let mut turns_executed = 0usize;
    let mut looked_again = false;
    let mut not_replaced = None;

    for turn_idx in 0..max_turns {
        if session_cancel.is_cancelled() {
            break;
        }
        turns_executed += 1;
        let obs_ref = owner
            .timeline
            .latest_observation()
            .map(Observation::as_ref)
            .ok_or_else(|| "missing observation in timeline".to_string())?;
        let shown_at = not_replaced.take().unwrap_or_else(Instant::now);

        let req = TurnRequest {
            model: brain_route.model.clone(),
            messages: messages.clone(),
            projection: Some(projection.clone()),
            tools: codec.definitions(),
            extra_body: brain_provider.extra_body.clone(),
            draft_key: None,
            speculative: false,
        };

        let mut active_source = ProposalSource::Brain;
        let mut turn_out = match run_single_turn_with_cancel(
            &brain_client,
            "brain",
            req,
            codec,
            obs_ref.clone(),
            session_cancel.clone(),
        )
        .await
        {
            Ok(out) => out,
            Err(_) if session_cancel.is_cancelled() => {
                let _ = ports.input.emergency_release();
                break;
            }
            Err(err) => return Err(err),
        };
        accumulate_usage(&mut total_usage, turn_out.usage);

        // In Split mode, if brain answered with text guidance and no tool calls, delegate to actor once.
        if turn_out.decoded.proposals.is_empty()
            && let Some((ar, ac, actor_extra, actor_codec)) = &actor_client
            && turn_idx == 0
        {
            let mut actor_msgs = messages.clone();
            if !turn_out.decoded.visible_text.trim().is_empty() {
                actor_msgs.push(TurnMessage {
                    role: TurnRole::User,
                    content: vec![TurnContent::Text(format!(
                        "Execute this plan step on the desktop if an action is needed:\n{}",
                        turn_out.decoded.visible_text
                    ))],
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                });
            }
            let actor_req = TurnRequest {
                model: ar.model.clone(),
                messages: actor_msgs,
                projection: Some(projection.clone()),
                tools: actor_codec.definitions(),
                extra_body: actor_extra.clone(),
                draft_key: None,
                speculative: false,
            };
            let actor_out = match run_single_turn_with_cancel(
                ac,
                "actor",
                actor_req,
                actor_codec,
                obs_ref.clone(),
                session_cancel.clone(),
            )
            .await
            {
                Ok(out) => out,
                Err(_) if session_cancel.is_cancelled() => {
                    let _ = ports.input.emergency_release();
                    break;
                }
                Err(err) => return Err(err),
            };
            accumulate_usage(&mut total_usage, actor_out.usage);
            if !actor_out.decoded.proposals.is_empty() {
                active_source = ProposalSource::Actor;
                turn_out = actor_out;
            }
        }

        if !turn_out.decoded.visible_text.is_empty() {
            final_text = turn_out.decoded.visible_text.clone();
        }
        if !turn_out.decoded.speech_text.is_empty() {
            final_speech = turn_out.decoded.speech_text.clone();
        }
        if !turn_out.reasoning.is_empty() {
            if !final_reasoning.is_empty() {
                final_reasoning.push('\n');
            }
            final_reasoning.push_str(&turn_out.reasoning);
        }

        if turn_out.decoded.proposals.is_empty() {
            owner.handle(OwnerEvent::ResponseAnswered {
                turn_id: turn_idx as u64,
                pure_reply: true,
            });
            break;
        }

        messages.push(TurnMessage {
            role: TurnRole::Assistant,
            content: if turn_out.decoded.visible_text.is_empty() {
                Vec::new()
            } else {
                vec![TurnContent::Text(turn_out.decoded.visible_text.clone())]
            },
            reasoning_content: if turn_out.reasoning.is_empty() {
                None
            } else {
                Some(turn_out.reasoning.clone())
            },
            tool_calls: turn_out.raw_tool_calls.clone(),
            tool_call_id: None,
        });

        let supports_mm_tool = brain_client.capabilities().multimodal_tool_results;

        // Refuse a late click once, if the tool result can show the model a current frame.
        // A model that is always this slow still gets every second try.
        let mut stale_basis = None;
        if supports_mm_tool
            && mode == ExecutionMode::Run
            && turn_out.decoded.proposals.iter().any(clicks_a_point)
        {
            if shown_at.elapsed() > CLICK_FRAME_MAX_AGE && !looked_again {
                stale_basis = Some(owner.basis);
                looked_again =
                    invalidate_shown_frame(owner, memory, clock, ports, is_fixture_mode)?;
                has_observed_geometry |= looked_again;
                // Without a current frame the next click is still a late one.
                not_replaced = (!looked_again).then_some(shown_at);
            } else {
                looked_again = false;
            }
        }

        let mut takeover_event = None;
        for proposal in turn_out.decoded.proposals {
            if session_cancel.is_cancelled()
                || takeover_event.is_some()
                || owner.phase != deskdive_core::SessionPhase::Open
            {
                break;
            }
            if !is_fixture_mode {
                loop {
                    match tokio::time::timeout(std::time::Duration::ZERO, takeover_rx.recv()).await
                    {
                        Ok(Ok(ev)) => {
                            let _ = ports.input.emergency_release();
                            let takeover_cmds = owner.handle(OwnerEvent::PhysicalTakeover {
                                mono_us: ev.mono_us,
                                source: ev.source,
                            });
                            record_owner_timeline_cmds(&takeover_cmds, memory, clock)?;
                        }
                        Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                        _ => break,
                    }
                }
                if owner.phase != deskdive_core::SessionPhase::Open {
                    break;
                }
            }
            let tool_result = apply_proposal_to_owner(
                owner,
                memory,
                clock,
                ports,
                hud_handle,
                session_cancel,
                takeover_rx,
                &mut takeover_event,
                &holds,
                is_fixture_mode,
                &mut has_observed_geometry,
                active_source,
                stale_basis,
                proposal,
                &mut effects_out,
            )
            .await?;
            let encoded = codec.encode_result(&tool_result);
            let tool_content = if supports_mm_tool {
                encoded.content
            } else {
                encoded
                    .content
                    .into_iter()
                    .filter(|c| matches!(c, TurnContent::Text(_)))
                    .collect()
            };
            messages.push(TurnMessage {
                role: TurnRole::Tool,
                content: tool_content,
                reasoning_content: None,
                tool_calls: Vec::new(),
                tool_call_id: Some(encoded.call_id),
            });
            if takeover_event.is_some() || owner.phase != deskdive_core::SessionPhase::Open {
                break;
            }
        }
        if takeover_event.is_some() || owner.phase != deskdive_core::SessionPhase::Open {
            break;
        }
    }

    Ok(RunReport {
        version: resolved.version,
        mode,
        topology: topology_name.to_string(),
        locale,
        native_wayland,
        hud,
        text: final_text,
        speech: final_speech,
        reasoning: final_reasoning,
        effects: effects_out,
        usage: total_usage,
        turns_executed,
    })
}

struct SingleTurnOutput {
    decoded: deskdive_adapters::DecodedOutput,
    reasoning: String,
    raw_tool_calls: Vec<TurnToolCall>,
    usage: TurnUsage,
}

/// A model may think for a few seconds. A click on a frame shown earlier needs a new look.
const CLICK_FRAME_MAX_AGE: Duration = Duration::from_secs(10);

fn clicks_a_point(proposal: &deskdive_adapters::DecodedProposal) -> bool {
    let is_click = |action: &Action| {
        matches!(
            action,
            Action::Click {
                target: deskdive_core::Target::Point(_),
                ..
            }
        )
    };
    match &proposal.payload {
        DecodedPayload::Action(action) => is_click(action),
        DecodedPayload::Sequence(sequence) => sequence.steps.iter().any(is_click),
        DecodedPayload::Observe(_) | DecodedPayload::Semantic(_) => false,
    }
}

/// Content can move under a point while the model is answering. Takes a current frame and
/// invalidates the basis of that answer, so `Owner` refuses its actions as `StaleBasis`.
/// Returns whether the model gets a current frame with the refusal.
fn invalidate_shown_frame(
    owner: &mut Owner,
    memory: &mut Memory,
    clock: &SessionClock,
    ports: &PlatformPorts,
    is_fixture_mode: bool,
) -> Result<bool, String> {
    let Some(shown) = owner.timeline.latest_observation().cloned() else {
        return Ok(false);
    };
    let (observation, is_current) = if is_fixture_mode {
        (shown, true)
    } else {
        match ports.perception.capture(CaptureRequest {
            monitor_id: Some(shown.transform.monitor_id.clone()),
            roi: None,
            max_size: None,
            min_acquired_at_us: None,
            include_image: true,
        }) {
            CaptureOutcome::Ok(current) => (current, true),
            _ => (shown, false),
        }
    };
    let cmds = owner.handle(OwnerEvent::ObservationArrived {
        observation,
        target_invalidated: true,
    });
    record_owner_timeline_cmds(&cmds, memory, clock)?;
    Ok(is_current)
}

struct HoldExpiryTracker {
    active_hold: Arc<std::sync::atomic::AtomicU64>,
    completed: Arc<std::sync::Mutex<Vec<(LogicalEffectId, deskdive_core::ReleaseOutcome)>>>,
    input: Arc<dyn deskdive_core::DesktopInput>,
    is_fixture_mode: bool,
}

impl HoldExpiryTracker {
    fn new(input: Arc<dyn deskdive_core::DesktopInput>, is_fixture_mode: bool) -> Self {
        Self {
            active_hold: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            completed: Arc::new(std::sync::Mutex::new(Vec::new())),
            input,
            is_fixture_mode,
        }
    }

    fn drain(&self, owner: &mut Owner) {
        if let Ok(mut queue) = self.completed.lock() {
            for (eff_id, rel) in queue.drain(..) {
                let _ = owner.settle_matched_emergency_release(Some(eff_id), rel);
            }
        }
    }

    fn clear(&self) {
        self.active_hold
            .store(0, std::sync::atomic::Ordering::Release);
    }

    fn schedule(&self, effect_id: LogicalEffectId, duration_ms: u64) {
        self.active_hold
            .store(effect_id.0, std::sync::atomic::Ordering::Release);
        let active = Arc::clone(&self.active_hold);
        let completed = Arc::clone(&self.completed);
        let input = Arc::clone(&self.input);
        let is_fixture_mode = self.is_fixture_mode;
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(duration_ms)).await;
            if active
                .compare_exchange(
                    effect_id.0,
                    0,
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Acquire,
                )
                .is_err()
            {
                return;
            }
            let rel = if is_fixture_mode {
                deskdive_core::ReleaseOutcome {
                    held_after: 0,
                    elapsed_ms: 0,
                    error: None,
                }
            } else {
                tokio::task::spawn_blocking(move || input.release_owned_holds())
                    .await
                    .unwrap_or_else(|e| deskdive_core::ReleaseOutcome {
                        held_after: 1,
                        elapsed_ms: 0,
                        error: Some(format!("hold expiry release join failed: {e}")),
                    })
            };
            if let Ok(mut queue) = completed.lock() {
                queue.push((effect_id, rel));
            }
        });
    }
}

impl Drop for HoldExpiryTracker {
    fn drop(&mut self) {
        if self
            .active_hold
            .swap(0, std::sync::atomic::Ordering::AcqRel)
            != 0
            && !self.is_fixture_mode
        {
            let _ = self.input.release_owned_holds();
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn apply_proposal_to_owner(
    owner: &mut Owner,
    memory: &mut Memory,
    clock: &SessionClock,
    ports: &PlatformPorts,
    hud_handle: &HudHandle,
    session_cancel: &Cancel,
    takeover_rx: &mut TakeoverReceiver,
    takeover_event: &mut Option<deskdive_core::TakeoverEvent>,
    holds: &HoldExpiryTracker,
    is_fixture_mode: bool,
    has_observed_geometry: &mut bool,
    source: ProposalSource,
    stale_basis: Option<deskdive_core::ProposalBasis>,
    proposal: deskdive_adapters::DecodedProposal,
    effects_out: &mut Vec<SettledEffectReport>,
) -> Result<ToolResult, String> {
    holds.drain(owner);
    let call_id = proposal.call_id;
    let basis = stale_basis.unwrap_or(owner.basis);
    let latest_obs = owner.timeline.latest_observation().cloned();
    let active_window = latest_obs.as_ref().and_then(|o| o.active_window.clone());

    match proposal.payload {
        DecodedPayload::Observe(query) => {
            if is_fixture_mode {
                return Ok(ToolResult {
                    call_id,
                    effect_id: None,
                    ok: latest_obs.is_some(),
                    summary: if latest_obs.is_some() {
                        "observation delivered".to_string()
                    } else {
                        "no observation available".to_string()
                    },
                    disposition: None,
                    observation: latest_obs,
                });
            }
            let cap_req = CaptureRequest {
                monitor_id: latest_obs.as_ref().map(|o| o.transform.monitor_id.clone()),
                roi: query.roi,
                max_size: None,
                min_acquired_at_us: None,
                include_image: true,
            };
            let obs = match ports.perception.capture(cap_req) {
                CaptureOutcome::Ok(o) => {
                    *has_observed_geometry = true;
                    let cmds = owner.handle(OwnerEvent::ObservationArrived {
                        observation: o,
                        target_invalidated: false,
                    });
                    record_owner_timeline_cmds(&cmds, memory, clock)?;
                    owner.timeline.latest_observation.clone()
                }
                CaptureOutcome::Failed { reason } => {
                    return Ok(ToolResult {
                        call_id,
                        effect_id: None,
                        ok: false,
                        summary: reason.clone(),
                        disposition: Some(EffectDisposition::Rejected { reason }),
                        observation: None,
                    });
                }
                CaptureOutcome::Unchanged { .. } => latest_obs,
            };
            Ok(ToolResult {
                call_id,
                effect_id: None,
                ok: obs.is_some(),
                summary: if obs.is_some() {
                    "observation delivered".to_string()
                } else {
                    "no observation available".to_string()
                },
                disposition: None,
                observation: obs,
            })
        }
        DecodedPayload::Action(action) => {
            let digest = format!("{action:?}");
            let cmds = owner.handle(OwnerEvent::SubmitAction {
                source,
                basis,
                request_id: None,
                scope: None,
                payload_digest: digest,
                action,
                post_action: proposal.post_action,
                return_observation: proposal.return_observation,
                active_window,
                target_rect: None,
            });
            settle_owner_commands(
                owner,
                memory,
                clock,
                ports,
                hud_handle,
                session_cancel,
                takeover_rx,
                takeover_event,
                holds,
                is_fixture_mode,
                has_observed_geometry,
                source,
                call_id,
                cmds,
                latest_obs,
                effects_out,
            )
            .await
        }
        DecodedPayload::Sequence(sequence) => {
            let digest = format!("{sequence:?}");
            let cmds = owner.handle(OwnerEvent::SubmitSequence {
                source,
                basis,
                request_id: None,
                scope: None,
                payload_digest: digest,
                sequence: sequence.clone(),
                active_window,
            });
            let mut res = settle_owner_commands(
                owner,
                memory,
                clock,
                ports,
                hud_handle,
                session_cancel,
                takeover_rx,
                takeover_event,
                holds,
                is_fixture_mode,
                has_observed_geometry,
                source,
                call_id,
                cmds,
                latest_obs,
                effects_out,
            )
            .await?;
            if let Some(last) = effects_out.last_mut()
                && last.sequence.is_none()
            {
                last.sequence = Some(sequence);
            }
            if res.ok {
                res.summary = "sequence settled".to_string();
            }
            Ok(res)
        }
        DecodedPayload::Semantic(semantic) => {
            let digest = format!("{semantic:?}");
            let cmds = owner.handle(OwnerEvent::SubmitSemantic {
                source,
                basis,
                request_id: None,
                scope: None,
                payload_digest: digest,
                semantic: semantic.clone(),
                active_window,
            });
            let res = settle_owner_commands(
                owner,
                memory,
                clock,
                ports,
                hud_handle,
                session_cancel,
                takeover_rx,
                takeover_event,
                holds,
                is_fixture_mode,
                has_observed_geometry,
                source,
                call_id,
                cmds,
                latest_obs,
                effects_out,
            )
            .await?;
            if let Some(last) = effects_out.last_mut()
                && last.semantic.is_none()
            {
                last.semantic = Some(semantic);
            }
            Ok(res)
        }
    }
}

struct SettlementCtx<'a> {
    owner: &'a mut Owner,
    memory: &'a mut Memory,
    clock: &'a SessionClock,
    ports: &'a PlatformPorts,
    holds: &'a HoldExpiryTracker,
    is_fixture_mode: bool,
    has_observed_geometry: &'a mut bool,
}

fn handle_settlement_followups(
    ctx: &mut SettlementCtx<'_>,
    effect_id: LogicalEffectId,
    settle_cmds: &[OwnerCommand],
    pending_hold: &mut Option<(LogicalEffectId, u64)>,
    latest_obs: &mut Option<Observation>,
) -> Result<bool, String> {
    record_owner_timeline_cmds(settle_cmds, ctx.memory, ctx.clock)?;
    let released = settle_cmds.contains(&OwnerCommand::EmergencyRelease);
    if released {
        ctx.holds.clear();
        *pending_hold = None;
        let rel = if ctx.is_fixture_mode {
            deskdive_core::ReleaseOutcome {
                held_after: 0,
                elapsed_ms: 0,
                error: None,
            }
        } else {
            ctx.ports.input.emergency_release()
        };
        let _ = ctx
            .owner
            .settle_matched_emergency_release(Some(effect_id), rel);
    }
    for cmd in settle_cmds {
        if let OwnerCommand::RequestCapture(cap_req) = cmd
            && !ctx.is_fixture_mode
            && let CaptureOutcome::Ok(obs) = ctx.ports.perception.capture(cap_req.clone())
        {
            *ctx.has_observed_geometry = true;
            let obs_cmds = ctx.owner.handle(OwnerEvent::ObservationArrived {
                observation: obs,
                target_invalidated: false,
            });
            record_owner_timeline_cmds(&obs_cmds, ctx.memory, ctx.clock)?;
            *latest_obs = ctx.owner.timeline.latest_observation.clone();
        }
    }
    Ok(released)
}

async fn recv_takeover_or_pending(rx: &mut TakeoverReceiver) -> deskdive_core::TakeoverEvent {
    loop {
        match rx.recv().await {
            Ok(ev) => return ev,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => std::future::pending().await,
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn settle_owner_commands(
    owner: &mut Owner,
    memory: &mut Memory,
    clock: &SessionClock,
    ports: &PlatformPorts,
    hud_handle: &HudHandle,
    session_cancel: &Cancel,
    takeover_rx: &mut TakeoverReceiver,
    takeover_event: &mut Option<deskdive_core::TakeoverEvent>,
    holds: &HoldExpiryTracker,
    is_fixture_mode: bool,
    has_observed_geometry: &mut bool,
    source: ProposalSource,
    call_id: String,
    cmds: Vec<OwnerCommand>,
    mut latest_obs: Option<Observation>,
    effects_out: &mut Vec<SettledEffectReport>,
) -> Result<ToolResult, String> {
    record_owner_timeline_cmds(&cmds, memory, clock)?;
    let mut effect_id_opt: Option<LogicalEffectId> = None;
    let mut pending_hold: Option<(LogicalEffectId, u64)> = None;
    let mut ok = true;
    let mut summary = "settled".to_string();
    let mut disposition = EffectDisposition::Applied;

    for cmd in cmds {
        match cmd {
            OwnerCommand::DispatchInput { effect_id, cmd } => {
                effect_id_opt = Some(effect_id);
                if cmd.action.is_safety_release() {
                    holds.clear();
                }
                let hold_duration_ms = match cmd.action {
                    Action::Hold { duration_ms, .. } => Some(duration_ms),
                    _ => None,
                };
                let frame_to_action_ms = latest_obs
                    .as_ref()
                    .map(|o| clock.now_us().saturating_sub(o.acquired.mono_us) / 1000);
                let outcome = if is_fixture_mode {
                    InputOutcome::Applied {
                        partial_count: None,
                    }
                } else {
                    ports.input.inject(cmd.clone())
                };
                let settle_cmds = owner.handle(OwnerEvent::InputSettled {
                    effect_id,
                    outcome: outcome.clone(),
                });
                let released = handle_settlement_followups(
                    &mut SettlementCtx {
                        owner,
                        memory,
                        clock,
                        ports,
                        holds,
                        is_fixture_mode,
                        has_observed_geometry,
                    },
                    effect_id,
                    &settle_cmds,
                    &mut pending_hold,
                    &mut latest_obs,
                )?;
                if cmd.action.is_safety_release() {
                    pending_hold = None;
                } else if !released
                    && matches!(outcome, InputOutcome::Applied { .. })
                    && let Some(ms) = hold_duration_ms
                {
                    pending_hold = Some((effect_id, ms));
                }
                let eff_disp = match &outcome {
                    InputOutcome::Applied { .. } => EffectDisposition::Applied,
                    InputOutcome::Partial {
                        submitted,
                        expected,
                        reason,
                    } => {
                        ok = false;
                        summary = reason.clone();
                        EffectDisposition::AppliedUnverified {
                            reason: format!("partial({submitted}/{expected}): {reason}"),
                        }
                    }
                    InputOutcome::Uncertain { reason } => {
                        ok = false;
                        summary = reason.clone();
                        EffectDisposition::AppliedUnverified {
                            reason: reason.clone(),
                        }
                    }
                    InputOutcome::Rejected { reason }
                    | InputOutcome::UnsupportedWayland { reason } => {
                        ok = false;
                        summary = reason.clone();
                        EffectDisposition::Rejected {
                            reason: reason.clone(),
                        }
                    }
                };
                disposition = eff_disp.clone();
                emit_effect(&EffectEvent {
                    proposal_source: source,
                    effect_id,
                    frame_to_action_ms,
                    takeover_latency_ms: None,
                    disposition: &eff_disp,
                });
                effects_out.push(SettledEffectReport {
                    effect_id: effect_id.0,
                    source,
                    disposition: eff_disp,
                    kind: "dispatch_input".to_string(),
                    action: Some(cmd.action),
                    sequence: None,
                    semantic: None,
                });
                if !matches!(outcome, InputOutcome::Applied { .. }) {
                    break;
                }
            }
            OwnerCommand::DispatchSemantic { effect_id, action } => {
                effect_id_opt = Some(effect_id);
                let outcome = if is_fixture_mode {
                    InputOutcome::Applied {
                        partial_count: None,
                    }
                } else {
                    let sem = ports.perception.semantics(SemanticsRequest {
                        task_reference: None,
                        target: None,
                        max_candidates: 48,
                        timeout_ms: 800,
                    });
                    if let Some(err) = sem.error {
                        InputOutcome::Rejected { reason: err }
                    } else {
                        InputOutcome::Applied {
                            partial_count: None,
                        }
                    }
                };
                let settle_cmds = owner.handle(OwnerEvent::InputSettled {
                    effect_id,
                    outcome: outcome.clone(),
                });
                let _ = handle_settlement_followups(
                    &mut SettlementCtx {
                        owner,
                        memory,
                        clock,
                        ports,
                        holds,
                        is_fixture_mode,
                        has_observed_geometry,
                    },
                    effect_id,
                    &settle_cmds,
                    &mut pending_hold,
                    &mut latest_obs,
                )?;
                let eff_disp = match &outcome {
                    InputOutcome::Applied { .. } => EffectDisposition::Applied,
                    InputOutcome::Partial {
                        submitted,
                        expected,
                        reason,
                    } => {
                        ok = false;
                        summary = reason.clone();
                        EffectDisposition::AppliedUnverified {
                            reason: format!("partial({submitted}/{expected}): {reason}"),
                        }
                    }
                    InputOutcome::Uncertain { reason } => {
                        ok = false;
                        summary = reason.clone();
                        EffectDisposition::AppliedUnverified {
                            reason: reason.clone(),
                        }
                    }
                    InputOutcome::Rejected { reason }
                    | InputOutcome::UnsupportedWayland { reason } => {
                        ok = false;
                        summary = reason.clone();
                        EffectDisposition::Rejected {
                            reason: reason.clone(),
                        }
                    }
                };
                disposition = eff_disp.clone();
                emit_effect(&EffectEvent {
                    proposal_source: source,
                    effect_id,
                    frame_to_action_ms: Some(0),
                    takeover_latency_ms: None,
                    disposition: &eff_disp,
                });
                effects_out.push(SettledEffectReport {
                    effect_id: effect_id.0,
                    source,
                    disposition: eff_disp,
                    kind: "dispatch_semantic".to_string(),
                    action: None,
                    sequence: None,
                    semantic: Some(action),
                });
                if !matches!(outcome, InputOutcome::Applied { .. }) {
                    break;
                }
            }
            OwnerCommand::PreviewAction { effect_id, action } => {
                effect_id_opt = Some(effect_id);
                summary = "previewed (Plan/Guide mode, zero input injected)".to_string();
                emit_effect(&EffectEvent {
                    proposal_source: source,
                    effect_id,
                    frame_to_action_ms: Some(0),
                    takeover_latency_ms: None,
                    disposition: &EffectDisposition::Applied,
                });
                effects_out.push(SettledEffectReport {
                    effect_id: effect_id.0,
                    source,
                    disposition: EffectDisposition::Applied,
                    kind: "preview_action".to_string(),
                    action: Some(action),
                    sequence: None,
                    semantic: None,
                });
            }
            OwnerCommand::RenderOverlay { effect_id, shapes } => {
                effect_id_opt = Some(effect_id);
                let shapes_empty = shapes.is_empty();
                let vt_opt = if *has_observed_geometry {
                    latest_obs.as_ref().map(|o| o.transform.clone())
                } else {
                    None
                }
                .or_else(|| {
                    shapes_empty.then(|| ViewportTransform {
                        monitor_id: String::new(),
                        virtual_x: 0,
                        virtual_y: 0,
                        width: 1,
                        height: 1,
                        scale_factor: 1.0,
                    })
                });
                let mut hit_takeover = None;
                if let Some(vt) = vt_opt {
                    let receipt = if is_fixture_mode {
                        hud_handle
                            .render_shapes_async(vt, shapes.clone(), session_cancel)
                            .await
                    } else {
                        tokio::select! {
                            biased;
                            _ = session_cancel.cancelled() => OverlayRenderReceipt {
                                presented: false,
                                error: Some("HUD present cancelled".into()),
                            },
                            ev = recv_takeover_or_pending(takeover_rx) => {
                                hit_takeover = Some(ev);
                                OverlayRenderReceipt::default()
                            }
                            r = hud_handle.render_shapes_async(vt, shapes.clone(), session_cancel) => r,
                        }
                    };
                    let mut takeover_latency_ms = None;
                    let (outcome, stop_batch) = if let Some(ev) = hit_takeover {
                        let t_start = Instant::now();
                        holds.clear();
                        pending_hold = None;
                        let release = ports.input.emergency_release();
                        let reason = format!("physical takeover via {:?}", ev.source);
                        let settled_cmds = owner.handle(OwnerEvent::InputSettled {
                            effect_id,
                            outcome: InputOutcome::Rejected {
                                reason: reason.clone(),
                            },
                        });
                        record_owner_timeline_cmds(&settled_cmds, memory, clock)?;
                        let t_cmds = owner.handle(OwnerEvent::PhysicalTakeover {
                            mono_us: ev.mono_us,
                            source: ev.source,
                        });
                        record_owner_timeline_cmds(&t_cmds, memory, clock)?;
                        let r_cmds = owner.handle(OwnerEvent::EmergencyReleaseComplete(release));
                        record_owner_timeline_cmds(&r_cmds, memory, clock)?;
                        takeover_latency_ms =
                            Some(u64::try_from(t_start.elapsed().as_millis()).unwrap_or(u64::MAX));
                        *takeover_event = Some(ev);
                        ok = false;
                        summary = reason.clone();
                        disposition = EffectDisposition::Rejected { reason };
                        (None, true)
                    } else {
                        let out = overlay_receipt_to_outcome(shapes_empty, &receipt);
                        let stop = !matches!(out, InputOutcome::Applied { .. });
                        (Some(out), stop)
                    };
                    if let Some(outcome) = outcome {
                        let settled_cmds = owner.handle(OwnerEvent::InputSettled {
                            effect_id,
                            outcome: outcome.clone(),
                        });
                        let _ = handle_settlement_followups(
                            &mut SettlementCtx {
                                owner,
                                memory,
                                clock,
                                ports,
                                holds,
                                is_fixture_mode,
                                has_observed_geometry,
                            },
                            effect_id,
                            &settled_cmds,
                            &mut pending_hold,
                            &mut latest_obs,
                        )?;
                        match outcome {
                            InputOutcome::Applied { .. } => {
                                summary =
                                    format!("rendered {} guidance overlay shapes", shapes.len());
                                disposition = EffectDisposition::Applied;
                            }
                            InputOutcome::Uncertain { reason } => {
                                ok = false;
                                summary = format!(
                                    "overlay unverified ({} shapes): {reason}",
                                    shapes.len()
                                );
                                disposition = EffectDisposition::AppliedUnverified { reason };
                            }
                            _ => {}
                        }
                    }
                    emit_effect(&EffectEvent {
                        proposal_source: source,
                        effect_id,
                        frame_to_action_ms: Some(0),
                        takeover_latency_ms,
                        disposition: &disposition,
                    });
                    effects_out.push(SettledEffectReport {
                        effect_id: effect_id.0,
                        source,
                        disposition: disposition.clone(),
                        kind: "render_overlay".to_string(),
                        action: Some(Action::Annotate { shapes }),
                        sequence: None,
                        semantic: None,
                    });
                    if stop_batch {
                        break;
                    }
                } else {
                    let reason = "no observed display geometry for overlay".to_string();
                    let settled_cmds = owner.handle(OwnerEvent::InputSettled {
                        effect_id,
                        outcome: InputOutcome::Uncertain {
                            reason: reason.clone(),
                        },
                    });
                    let _ = handle_settlement_followups(
                        &mut SettlementCtx {
                            owner,
                            memory,
                            clock,
                            ports,
                            holds,
                            is_fixture_mode,
                            has_observed_geometry,
                        },
                        effect_id,
                        &settled_cmds,
                        &mut pending_hold,
                        &mut latest_obs,
                    )?;
                    ok = false;
                    summary = format!("overlay unverified ({} shapes): {reason}", shapes.len());
                    disposition = EffectDisposition::AppliedUnverified { reason };
                    emit_effect(&EffectEvent {
                        proposal_source: source,
                        effect_id,
                        frame_to_action_ms: Some(0),
                        takeover_latency_ms: None,
                        disposition: &disposition,
                    });
                    effects_out.push(SettledEffectReport {
                        effect_id: effect_id.0,
                        source,
                        disposition: disposition.clone(),
                        kind: "render_overlay".to_string(),
                        action: Some(Action::Annotate { shapes }),
                        sequence: None,
                        semantic: None,
                    });
                    break;
                };
            }
            OwnerCommand::RequestCapture(cap_req) => {
                if !is_fixture_mode
                    && let CaptureOutcome::Ok(obs) = ports.perception.capture(cap_req)
                {
                    *has_observed_geometry = true;
                    let obs_cmds = owner.handle(OwnerEvent::ObservationArrived {
                        observation: obs,
                        target_invalidated: false,
                    });
                    record_owner_timeline_cmds(&obs_cmds, memory, clock)?;
                    latest_obs = owner.timeline.latest_observation.clone();
                }
            }
            OwnerCommand::EmergencyRelease => {
                holds.clear();
                pending_hold = None;
                if !is_fixture_mode {
                    let _ = ports.input.emergency_release();
                }
            }
            OwnerCommand::RejectProposal { reject, .. } => {
                ok = false;
                summary = reject.to_string();
                disposition = EffectDisposition::Rejected {
                    reason: summary.clone(),
                };
            }
            _ => {}
        }
    }

    if let Some((eff, ms)) = pending_hold
        && owner.press_edge == deskdive_core::PressEdgeState::Held
        && owner.active_press_effect() == Some(eff)
    {
        holds.schedule(eff, ms);
    }

    Ok(ToolResult {
        call_id,
        effect_id: effect_id_opt,
        ok,
        summary,
        disposition: Some(disposition),
        observation: latest_obs,
    })
}

fn accumulate_usage(total: &mut TurnUsage, delta: TurnUsage) {
    if let Some(i) = delta.input_tokens {
        total.input_tokens = Some(total.input_tokens.unwrap_or(0).saturating_add(i));
    }
    if let Some(o) = delta.output_tokens {
        total.output_tokens = Some(total.output_tokens.unwrap_or(0).saturating_add(o));
    }
    if let Some(c) = delta.prompt_cache_hit_tokens {
        total.prompt_cache_hit_tokens =
            Some(total.prompt_cache_hit_tokens.unwrap_or(0).saturating_add(c));
    }
}

async fn halt_duplex_on_takeover(
    audio_ctrl: Option<&Arc<AudioPipelineController>>,
    brain_cancel: &mut Option<Cancel>,
    duplex_caps: &DuplexCapabilities,
    feed_tx: &deskdive_core::DuplexFeedSender,
    duplex_cancel: &Cancel,
) {
    if let Some(ctrl) = audio_ctrl {
        ctrl.halt_playback();
    }
    if let Some(bc) = brain_cancel.take() {
        bc.cancel();
    }
    let audio_end_ms = audio_ctrl.and_then(|ctrl| {
        let cursor = ctrl.playback_cursor();
        (duplex_caps.remote_truncate && cursor.position_source != PositionSource::Unknown)
            .then_some(cursor.played_ms)
    });
    let _ = tokio::time::timeout(
        Duration::from_millis(200),
        feed_tx.send(DuplexFeedItem::Control(DuplexControl::Interrupt {
            audio_end_ms,
        })),
    )
    .await;
    let _ = tokio::time::timeout(
        Duration::from_millis(200),
        feed_tx.send(DuplexFeedItem::Control(DuplexControl::Close)),
    )
    .await;
    duplex_cancel.cancel();
}

#[allow(clippy::too_many_arguments)]
async fn execute_duplex_session(
    resolved: &ResolvedConfig,
    owner: &mut Owner,
    memory: &mut Memory,
    clock: &SessionClock,
    cli_codec: Option<CodecArg>,
    codec: &CodecBackend,
    ports: &PlatformPorts,
    takeover_rx: &mut TakeoverReceiver,
    hud_handle: &HudHandle,
    session_cancel: &Cancel,
    is_fixture_mode: bool,
    mut has_observed_geometry: bool,
    mode: ExecutionMode,
    topology_name: &str,
    locale: Option<String>,
    native_wayland: bool,
    hud: EffectiveHud,
    prompt: String,
    max_turns: usize,
) -> Result<RunReport, String> {
    let (duplex_route, brain_route) = match &resolved.routes.topology {
        Topology::FullDuplex { duplex } => (duplex, None),
        Topology::Hybrid { duplex, brain } => (duplex, Some(brain)),
        Topology::BrainOnly { .. } | Topology::Split { .. } => {
            unreachable!("HTTP topologies route through execute_http_session")
        }
    };

    let duplex_provider = resolved
        .providers
        .get(&duplex_route.provider)
        .ok_or_else(|| {
            format!(
                "missing resolved duplex provider `{}`",
                duplex_route.provider
            )
        })?;
    let brain_provider = match brain_route {
        Some(br) => Some(
            resolved
                .providers
                .get(&br.provider)
                .ok_or_else(|| format!("missing resolved brain provider `{}`", br.provider))?,
        ),
        None => None,
    };

    let initial_backend =
        DuplexBackend::from_resolved(duplex_provider, resolved.model_timeout_secs)?;
    let duplex_caps = initial_backend.capabilities();

    let (audio_handles, audio_ctrl): (
        Option<deskdive_core::AudioHandles>,
        Option<Arc<AudioPipelineController>>,
    ) = if is_fixture_mode {
        (None, None)
    } else {
        match ports.audio.open_duplex(AudioConfig {
            mic_rate_hz: duplex_caps.audio_in_hz,
            speaker_rate_hz: duplex_caps.audio_out_hz,
            channels: 1,
            enable_world_loopback: true,
        }) {
            Ok(h) => (Some(h), ports.audio_controller()),
            Err(err) => {
                tracing::warn!(
                    target: "deskdive::audio",
                    error = %err,
                    "duplex audio device unavailable; running duplex session without live audio hardware"
                );
                (None, None)
            }
        }
    };

    let echo_cancellation = audio_handles
        .map(|h| h.echo_cancellation)
        .unwrap_or_else(|| {
            if is_fixture_mode {
                EchoCancellation::Unavailable
            } else {
                ports.audio.echo_cancellation()
            }
        });
    let audio_devices_label = if is_fixture_mode {
        "headless-fixture"
    } else if audio_handles.is_some() {
        "duplex-native"
    } else {
        "audio-unavailable"
    };
    let transport_type = if brain_route.is_some() {
        "ws-hybrid"
    } else {
        "ws-duplex"
    };

    emit_session_header(&SessionHeaderEvent {
        build_revision: env!("CARGO_PKG_VERSION"),
        effective_routes: topology_name,
        audio_devices: audio_devices_label,
        echo_cancellation,
        transport_type,
    });

    let (mut feed_tx, feed_rx) = DuplexFeed::channel(128);
    let (out_tx, mut out_rx) = DuplexOutput::channel(128);
    let mut duplex_cancel = Cancel::new();
    let mut duplex_task = tokio::spawn(initial_backend.run(feed_rx, out_tx, duplex_cancel.clone()));

    let mut sys_text =
        format!("You are DeskDive desktop control agent running in `{mode:?}` mode.");
    if let Some(loc) = &locale {
        sys_text.push_str(&format!(" Respond in operator locale `{loc}`."));
    }
    if brain_route.is_some() {
        sys_text.push_str(
            " You are the fast Hybrid Duplex route; call `delegate_to_brain` when deep multi-step visual reasoning is needed.",
        );
    }

    if let Some(obs) = owner.timeline.latest_observation().cloned() {
        let _ = feed_tx.send(DuplexFeedItem::Observation(obs)).await;
    }
    let initial_app = owner
        .timeline
        .latest_observation()
        .and_then(|o| o.active_window.as_ref())
        .and_then(|w| w.app_id.clone());
    let _ = feed_tx
        .send(DuplexFeedItem::SemanticDiff {
            app_id: initial_app,
            summary: format!("{sys_text}\nTask: {prompt}"),
            mono_us: clock.now_us(),
        })
        .await;

    let mut effects_out = Vec::new();
    let holds = HoldExpiryTracker::new(Arc::clone(&ports.input), is_fixture_mode);
    let mut final_text = String::new();
    let mut final_speech = String::new();
    let mut final_reasoning = String::new();
    let mut total_usage = TurnUsage::default();
    let mut turns_executed = 0usize;
    let mut turn_had_tool_call = false;
    let mut reconnects = 0u32;
    let mut resumption_handle: Option<String> = None;

    let mut playback_item_id = 1u64;
    let mut playback_active = false;
    let mut last_operator_audio_at: Option<Instant> = None;
    let mut first_audio_out_recorded = false;

    // Hybrid single async Brain task tracking (at most 1 in flight).
    let mut next_brain_task_id = 1u64;
    let mut brain_cancel: Option<Cancel> = None;
    let mut brain_rx: Option<
        tokio::sync::oneshot::Receiver<(u64, Result<SingleTurnOutput, String>)>,
    > = None;

    let mut audio_tick = tokio::time::interval(Duration::from_millis(10));
    audio_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut capture_tick = tokio::time::interval(Duration::from_millis(500));
    capture_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Skip immediate first tick since initial_obs was already delivered.
    capture_tick.tick().await;

    let mut duplex_finished = false;
    let mut out_closed = false;
    let mut closing_sent = false;
    let mut capture_rx: Option<tokio::sync::oneshot::Receiver<CaptureOutcome>> = None;
    let mut capture_backoff_until: Option<Instant> = None;

    loop {
        if duplex_finished && brain_rx.is_none() {
            break;
        }

        tokio::select! {
            biased;
            _ = session_cancel.cancelled() => {
                let release = ports.input.emergency_release();
                if let Some(ctrl) = &audio_ctrl {
                    ctrl.halt_playback();
                }
                if let Some(bc) = brain_cancel.take() {
                    bc.cancel();
                }

                let audio_end_ms = audio_ctrl.as_ref().and_then(|ctrl| {
                    let cursor = ctrl.playback_cursor();
                    (duplex_caps.remote_truncate && cursor.position_source != PositionSource::Unknown)
                        .then_some(cursor.played_ms)
                });
                let _ = feed_tx.send(DuplexFeedItem::Control(DuplexControl::Interrupt { audio_end_ms })).await;
                let _ = feed_tx.send(DuplexFeedItem::Control(DuplexControl::Close)).await;
                duplex_cancel.cancel();

                let cmds = owner.handle(OwnerEvent::EmergencyReleaseComplete(release));
                record_owner_timeline_cmds(&cmds, memory, clock)?;
                break;
            }
            takeover_res = takeover_rx.recv(), if !is_fixture_mode => {
                if let Ok(ev) = takeover_res {
                    let t_start = Instant::now();
                    let release = ports.input.emergency_release();
                    if let Some(ctrl) = &audio_ctrl {
                        ctrl.halt_playback();
                    }
                    if let Some(bc) = brain_cancel.take() {
                        bc.cancel();
                    }

                    let audio_end_ms = audio_ctrl.as_ref().and_then(|ctrl| {
                        let cursor = ctrl.playback_cursor();
                        (duplex_caps.remote_truncate && cursor.position_source != PositionSource::Unknown)
                            .then_some(cursor.played_ms)
                    });
                    let _ = feed_tx.send(DuplexFeedItem::Control(DuplexControl::Interrupt { audio_end_ms })).await;
                    let _ = feed_tx.send(DuplexFeedItem::Control(DuplexControl::Close)).await;
                    duplex_cancel.cancel();

                    let cmds1 = owner.handle(OwnerEvent::PhysicalTakeover {
                        mono_us: ev.mono_us,
                        source: ev.source,
                    });
                    record_owner_timeline_cmds(&cmds1, memory, clock)?;
                    let cmds2 = owner.handle(OwnerEvent::EmergencyReleaseComplete(release));
                    record_owner_timeline_cmds(&cmds2, memory, clock)?;

                    let lat_ms = u64::try_from(t_start.elapsed().as_millis()).unwrap_or(u64::MAX);
                    emit_effect(&EffectEvent {
                        proposal_source: ProposalSource::Cli,
                        effect_id: LogicalEffectId(0),
                        frame_to_action_ms: None,
                        takeover_latency_ms: Some(lat_ms),
                        disposition: &EffectDisposition::Rejected {
                            reason: format!("physical takeover via {:?}", ev.source),
                        },
                    });
                    break;
                }
            }
            _ = audio_tick.tick(), if audio_ctrl.is_some() => {
                if let Some(ctrl) = &audio_ctrl {
                    while let Some(chunk) = ctrl.try_recv_processed() {
                        if chunk.origin == AudioOrigin::Operator && chunk.vad_active {
                            last_operator_audio_at = Some(Instant::now());
                            first_audio_out_recorded = false;
                            if playback_active {
                                let barge_started = Instant::now();
                                ctrl.halt_playback();
                                playback_active = false;
                                let cursor = ctrl.playback_cursor();
                                let audio_end_ms = (duplex_caps.remote_truncate
                                    && cursor.position_source != PositionSource::Unknown)
                                    .then_some(cursor.played_ms);
                                let _ = feed_tx
                                    .send(DuplexFeedItem::Control(DuplexControl::Interrupt {
                                        audio_end_ms,
                                    }))
                                    .await;
                                let silence_ms = u64::try_from(barge_started.elapsed().as_millis())
                                    .unwrap_or(u64::MAX);
                                let pb_cmds = owner.handle(OwnerEvent::PlaybackUpdated(PlaybackFact {
                                    item_id: cursor.item_id,
                                    span: TimeSpan::instant(chunk.mono_us),
                                    played_ms: cursor.played_ms,
                                    confidence: cursor.position_source,
                                    interrupted: true,
                                    aligned_text: None,
                                }));
                                record_owner_timeline_cmds(&pb_cmds, memory, clock)?;
                                emit_model_activity(&ModelActivityEvent {
                                    role: "duplex",
                                    audio_in_to_audio_out_ms: None,
                                    barge_in_to_silence_ms: Some(silence_ms),
                                    position_source: cursor.position_source,
                                    http_ttft_ms: None,
                                    prompt_cache_hit_tokens: None,
                                    input_tokens: None,
                                    output_tokens: None,
                                    reconnects,
                                });
                            }
                            let aud_cmds = owner.handle(OwnerEvent::AudioDetected {
                                origin: chunk.origin,
                                text: None,
                                mono_us: chunk.mono_us,
                            });
                            record_owner_timeline_cmds(&aud_cmds, memory, clock)?;
                        } else if chunk.origin == AudioOrigin::World {
                            let aud_cmds = owner.handle(OwnerEvent::AudioDetected {
                                origin: AudioOrigin::World,
                                text: None,
                                mono_us: chunk.mono_us,
                            });
                            record_owner_timeline_cmds(&aud_cmds, memory, clock)?;
                        }

                        if chunk.origin == AudioOrigin::Operator || duplex_caps.separate_world_audio {
                            let _ = feed_tx
                                .send(DuplexFeedItem::Audio {
                                    origin: chunk.origin,
                                    pcm16: chunk.pcm16,
                                    sample_rate_hz: chunk.sample_rate_hz,
                                    mono_us: chunk.mono_us,
                                })
                                .await;
                        }
                    }
                }
            }
            brain_done = async {
                match brain_rx.as_mut() {
                    Some(rx) => rx.await,
                    None => std::future::pending().await,
                }
            }, if brain_rx.is_some() => {
                brain_rx = None;
                brain_cancel = None;
                if let Ok((task_id, res)) = brain_done {
                    match res {
                        Ok(brain_out) => {
                            accumulate_usage(&mut total_usage, brain_out.usage);
                            if !brain_out.decoded.visible_text.is_empty() {
                                final_text = brain_out.decoded.visible_text.clone();
                            }
                            if !brain_out.reasoning.is_empty() {
                                if !final_reasoning.is_empty() {
                                    final_reasoning.push('\n');
                                }
                                final_reasoning.push_str(&brain_out.reasoning);
                            }
                            let mut takeover_event = None;
                            for prop in brain_out.decoded.proposals {
                                if session_cancel.is_cancelled() || takeover_event.is_some() {
                                    break;
                                }
                                let tool_res = apply_proposal_to_owner(
                                    owner,
                                    memory,
                                    clock,
                                    ports,
                                    hud_handle,
                                    session_cancel,
                                    takeover_rx,
                                    &mut takeover_event,
                                    &holds,
                                    is_fixture_mode,
                                    &mut has_observed_geometry,
                                    ProposalSource::Brain,
                                    None,
                                    prop,
                                    &mut effects_out,
                                )
                                .await?;
                                if takeover_event.is_some() {
                                    break;
                                }
                                let _ = feed_tx.send(DuplexFeedItem::ToolResult(tool_res)).await;
                            }
                            if takeover_event.is_some() {
                                halt_duplex_on_takeover(
                                    audio_ctrl.as_ref(),
                                    &mut brain_cancel,
                                    &duplex_caps,
                                    &feed_tx,
                                    &duplex_cancel,
                                )
                                .await;
                                break;
                            }
                            let finish_cmds = owner.handle(OwnerEvent::BrainTaskFinished { task_id });
                            record_owner_timeline_cmds(&finish_cmds, memory, clock)?;
                            let _ = feed_tx
                                .send(DuplexFeedItem::SemanticDiff {
                                    app_id: None,
                                    summary: format!(
                                        "Brain task {task_id} completed: {}",
                                        brain_out.decoded.visible_text
                                    ),
                                    mono_us: clock.now_us(),
                                })
                                .await;
                        }
                        Err(err_msg) => {
                            let finish_cmds = owner.handle(OwnerEvent::BrainTaskFinished { task_id });
                            record_owner_timeline_cmds(&finish_cmds, memory, clock)?;
                            let _ = feed_tx
                                .send(DuplexFeedItem::SemanticDiff {
                                    app_id: None,
                                    summary: format!("Brain task {task_id} failed: {err_msg}"),
                                    mono_us: clock.now_us(),
                                })
                                .await;
                        }
                    }
                }
            }
            maybe_out = out_rx.recv(), if !out_closed => {
                match maybe_out {
                    Some(DuplexOutputEvent::AudioDelta { pcm16, sample_rate_hz, .. }) => {
                        playback_active = true;
                        if let Some(ctrl) = &audio_ctrl {
                            ctrl.enqueue_playback_pcm16(playback_item_id, &pcm16, sample_rate_hz);
                            if !first_audio_out_recorded {
                                first_audio_out_recorded = true;
                                let audio_rtt = last_operator_audio_at.map(|t| {
                                    u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX)
                                });
                                let pos_src = ctrl.playback_cursor().position_source;
                                emit_model_activity(&ModelActivityEvent {
                                    role: "duplex",
                                    audio_in_to_audio_out_ms: audio_rtt,
                                    barge_in_to_silence_ms: None,
                                    position_source: pos_src,
                                    http_ttft_ms: None,
                                    prompt_cache_hit_tokens: None,
                                    input_tokens: None,
                                    output_tokens: None,
                                    reconnects,
                                });
                            }
                        }
                    }
                    Some(DuplexOutputEvent::TextDelta { text, .. }) => {
                        final_text.push_str(&text);
                    }
                    Some(DuplexOutputEvent::ReasoningDelta { text, .. }) => {
                        if !final_reasoning.is_empty() && !final_reasoning.ends_with('\n') {
                            final_reasoning.push('\n');
                        }
                        final_reasoning.push_str(&text);
                    }
                    Some(DuplexOutputEvent::Transcript { origin, text, is_final }) => {
                        let mono_us = clock.now_us();
                        let aud_cmds = owner.handle(OwnerEvent::AudioDetected {
                            origin,
                            text: Some(text.clone()),
                            mono_us,
                        });
                        record_owner_timeline_cmds(&aud_cmds, memory, clock)?;
                        if is_final {
                            let norm = text.trim().to_ascii_lowercase();
                            if norm == "stop" || norm == "\u{505c}\u{6b62}" {
                                // Owner strictly verifies `origin.has_command_authority()` so World grants zero authority.
                                let stop_cmds = owner.handle(OwnerEvent::VoiceStopRequested {
                                    origin,
                                    mono_us,
                                });
                                record_owner_timeline_cmds(&stop_cmds, memory, clock)?;
                                if origin.has_command_authority() {
                                    if let Some(ctrl) = &audio_ctrl {
                                        ctrl.halt_playback();
                                    }
                                    playback_active = false;
                                    let _ = feed_tx.send(DuplexFeedItem::Control(DuplexControl::Close)).await;
                                    closing_sent = true;
                                }
                            } else if origin == AudioOrigin::Reply {
                                final_speech.push_str(&text);
                            }
                        }
                    }
                    Some(DuplexOutputEvent::ToolCallProposed {
                        call_id,
                        name,
                        arguments_json,
                        ..
                    }) => {
                        turn_had_tool_call = true;
                        if (name == "delegate_to_brain" || name == "ask_brain")
                            && let (Some(br), Some(bp)) = (brain_route, brain_provider)
                        {
                            if brain_rx.is_some() || owner.active_brain_task.is_some() {
                                let busy_res = ToolResult {
                                    call_id,
                                    effect_id: None,
                                    ok: false,
                                    summary: "at most one async Brain task may run in Hybrid mode".to_string(),
                                    disposition: Some(EffectDisposition::Rejected {
                                        reason: "brain reservation busy".to_string(),
                                    }),
                                    observation: None,
                                };
                                let _ = feed_tx.send(DuplexFeedItem::ToolResult(busy_res)).await;
                                continue;
                            }
                            let task_id = next_brain_task_id;
                            next_brain_task_id += 1;
                            let del_cmds = owner.handle(OwnerEvent::DelegateToBrain { task_id });
                            record_owner_timeline_cmds(&del_cmds, memory, clock)?;

                            let obs_ref = owner
                                .timeline
                                .latest_observation()
                                .map(Observation::as_ref)
                                .ok_or_else(|| "missing observation for Hybrid brain task".to_string())?;
                            let brain_backend =
                                TurnBackend::from_resolved(bp, resolved.model_timeout_secs)?;
                            let mut content_parts = vec![TurnContent::Text(format!(
                                "Hybrid Duplex delegated task:\nUser goal: {prompt}\nDelegation args: {arguments_json}"
                            ))];
                            if let Some(obs) = owner.timeline.latest_observation()
                                && let Some(img) = &obs.encoded
                            {
                                content_parts.push(TurnContent::Image(img.clone()));
                            }
                            let brain_codec = CodecBackend::for_provider(cli_codec, Some(bp));
                            let brain_req = TurnRequest {
                                model: br.model.clone(),
                                messages: vec![TurnMessage {
                                    role: TurnRole::User,
                                    content: content_parts,
                                    reasoning_content: None,
                                    tool_calls: Vec::new(),
                                    tool_call_id: None,
                                }],
                                projection: None,
                                tools: brain_codec.definitions(),
                                extra_body: bp.extra_body.clone(),
                                draft_key: None,
                                speculative: false,
                            };
                            let b_cancel = Cancel::new();
                            let b_cancel_clone = b_cancel.clone();
                            let (tx_done, rx_done) = tokio::sync::oneshot::channel();
                            tokio::spawn(async move {
                                let res = run_single_turn_with_cancel(
                                    &brain_backend,
                                    "brain",
                                    brain_req,
                                    &brain_codec,
                                    obs_ref,
                                    b_cancel_clone,
                                )
                                .await;
                                let _ = tx_done.send((task_id, res));
                            });
                            brain_cancel = Some(b_cancel);
                            brain_rx = Some(rx_done);
                            let ack = ToolResult {
                                call_id,
                                effect_id: None,
                                ok: true,
                                summary: format!("delegated task {task_id} to async Brain"),
                                disposition: Some(EffectDisposition::Applied),
                                observation: None,
                            };
                            let _ = feed_tx.send(DuplexFeedItem::ToolResult(ack)).await;
                            continue;
                        }

                        let obs_ref = owner
                            .timeline
                            .latest_observation()
                            .map(Observation::as_ref)
                            .ok_or_else(|| "missing observation in timeline".to_string())?;
                        let mut decoder = codec.decoder(obs_ref);
                        decoder.push_tool_delta(0, Some(&call_id), Some(&name), &arguments_json);
                        match decoder.finish() {
                            Ok(decoded) if !decoded.proposals.is_empty() => {
                                let mut takeover_event = None;
                                for prop in decoded.proposals {
                                    if session_cancel.is_cancelled() || takeover_event.is_some() {
                                        break;
                                    }
                                    let tool_res = apply_proposal_to_owner(
                                        owner,
                                        memory,
                                        clock,
                                        ports,
                                        hud_handle,
                                        session_cancel,
                                        takeover_rx,
                                        &mut takeover_event,
                                        &holds,
                                        is_fixture_mode,
                                        &mut has_observed_geometry,
                                        ProposalSource::Duplex,
                                        None,
                                        prop,
                                        &mut effects_out,
                                    )
                                    .await?;
                                    if takeover_event.is_some() {
                                        break;
                                    }
                                    let _ = feed_tx.send(DuplexFeedItem::ToolResult(tool_res)).await;
                                }
                                if takeover_event.is_some() {
                                    halt_duplex_on_takeover(
                                        audio_ctrl.as_ref(),
                                        &mut brain_cancel,
                                        &duplex_caps,
                                        &feed_tx,
                                        &duplex_cancel,
                                    )
                                    .await;
                                    break;
                                }
                            }
                            Ok(_) => {
                                let noop = ToolResult {
                                    call_id,
                                    effect_id: None,
                                    ok: false,
                                    summary: format!("unhandled tool `{name}`"),
                                    disposition: Some(EffectDisposition::Rejected {
                                        reason: "no decoded proposal".to_string(),
                                    }),
                                    observation: None,
                                };
                                let _ = feed_tx.send(DuplexFeedItem::ToolResult(noop)).await;
                            }
                            Err(err) => {
                                let bad = ToolResult {
                                    call_id,
                                    effect_id: None,
                                    ok: false,
                                    summary: err.to_string(),
                                    disposition: Some(EffectDisposition::Rejected {
                                        reason: err.to_string(),
                                    }),
                                    observation: None,
                                };
                                let _ = feed_tx.send(DuplexFeedItem::ToolResult(bad)).await;
                            }
                        }
                    }
                    Some(DuplexOutputEvent::ResponseCancelled { .. }) => {
                        playback_active = false;
                        turn_had_tool_call = false;
                    }
                    Some(DuplexOutputEvent::ResponseDone { .. }) => {
                        playback_active = false;
                        playback_item_id += 1;
                        turns_executed += 1;
                        let ans_cmds = owner.handle(OwnerEvent::ResponseAnswered {
                            turn_id: turns_executed as u64,
                            pure_reply: !turn_had_tool_call,
                        });
                        record_owner_timeline_cmds(&ans_cmds, memory, clock)?;
                        let pos_src = audio_ctrl
                            .as_ref()
                            .map_or(PositionSource::Unknown, |c| c.playback_cursor().position_source);
                        emit_model_activity(&ModelActivityEvent {
                            role: "duplex",
                            audio_in_to_audio_out_ms: None,
                            barge_in_to_silence_ms: None,
                            position_source: pos_src,
                            http_ttft_ms: None,
                            prompt_cache_hit_tokens: None,
                            input_tokens: None,
                            output_tokens: None,
                            reconnects,
                        });
                        let should_close = !closing_sent
                            && (turns_executed >= max_turns
                                || ((is_fixture_mode || audio_ctrl.is_none())
                                    && !turn_had_tool_call
                                    && brain_rx.is_none()));
                        turn_had_tool_call = false;
                        if should_close {
                            closing_sent = true;
                            let _ = feed_tx.send(DuplexFeedItem::Control(DuplexControl::Close)).await;
                        }
                    }
                    Some(DuplexOutputEvent::SessionResumptionUpdate { handle }) => {
                        resumption_handle = handle;
                    }
                    Some(DuplexOutputEvent::Error(err)) => {
                        return Err(err.to_string());
                    }
                    None => {
                        out_closed = true;
                    }
                }
            }
            join_res = &mut duplex_task, if !duplex_finished => {
                duplex_finished = true;
                match join_res {
                    Ok(Ok(())) => {}
                    Ok(Err(deskdive_core::ModelError::Cancelled)) => {}
                    Ok(Err(deskdive_core::ModelError::Connection(msg)))
                        if !closing_sent
                            && !session_cancel.is_cancelled()
                            && turns_executed == 0
                            && reconnects == 0
                            && !is_fixture_mode =>
                    {
                        // Recoverable connection drop during live non-fixture session: reconnect once,
                        // falling back cleanly from missing resumption handle to handoff digest.
                        let _ = msg;
                        reconnects += 1;
                        let (new_feed_tx, new_feed_rx) = DuplexFeed::channel(128);
                        let (new_out_tx, new_out_rx) = DuplexOutput::channel(128);
                        feed_tx = new_feed_tx;
                        out_rx = new_out_rx;
                        duplex_cancel = Cancel::new();
                        let re_backend = DuplexBackend::from_resolved(duplex_provider, resolved.model_timeout_secs)?;
                        duplex_task = tokio::spawn(re_backend.run(new_feed_rx, new_out_tx, duplex_cancel.clone()));
                        duplex_finished = false;
                        out_closed = false;
                        if resumption_handle.is_none() {
                            let digest = build_duplex_handoff_digest(owner, &prompt);
                            let _ = feed_tx.send(DuplexFeedItem::Control(DuplexControl::HandoffDigest(digest))).await;
                        }
                    }
                    Ok(Err(err)) => return Err(err.to_string()),
                    Err(join_err) => return Err(format!("duplex task panicked: {join_err}")),
                }
            }
            cap_res = async {
                match capture_rx.as_mut() {
                    Some(rx) => rx.await,
                    None => std::future::pending().await,
                }
            }, if capture_rx.is_some() => {
                capture_rx = None;
                match cap_res {
                    Ok(CaptureOutcome::Ok(obs)) => {
                        has_observed_geometry = true;
                        capture_backoff_until = None;
                        emit_observation(&ObservationEvent {
                            acquired_mono_us: obs.acquired.mono_us,
                            roi: obs.roi,
                            change_ratio: if obs.changed_tiles.is_empty() { 0.0 } else { 1.0 },
                            encode_duration_ms: 0,
                            image_bytes: obs.encoded.as_ref().map_or(0, |img| img.bytes.len()),
                            audio_gaps: 0,
                        });
                        // Continuous streaming frames NEVER bump `observation_gen`.
                        let obs_cmds = owner.handle(OwnerEvent::ObservationArrived {
                            observation: obs.clone(),
                            target_invalidated: false,
                        });
                        record_owner_timeline_cmds(&obs_cmds, memory, clock)?;
                        let delivered = owner.timeline.latest_observation.clone().unwrap_or(obs);
                        let _ = feed_tx.send(DuplexFeedItem::Observation(delivered)).await;
                    }
                    _ => {
                        capture_backoff_until = Some(Instant::now() + Duration::from_secs(5));
                    }
                }
            }
            _ = capture_tick.tick(), if !is_fixture_mode && capture_rx.is_none() => {
                if capture_backoff_until.is_none_or(|until| Instant::now() >= until) {
                    let perception = Arc::clone(&ports.perception);
                    let cap_req = CaptureRequest {
                        monitor_id: hud.monitor.clone(),
                        roi: None,
                        max_size: None,
                        min_acquired_at_us: None,
                        include_image: true,
                    };
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    tokio::task::spawn_blocking(move || {
                        let _ = tx.send(perception.capture(cap_req));
                    });
                    capture_rx = Some(rx);
                }
            }
        }
    }

    duplex_cancel.cancel();
    if let Some(bc) = brain_cancel.take() {
        bc.cancel();
    }

    Ok(RunReport {
        version: resolved.version,
        mode,
        topology: topology_name.to_string(),
        locale,
        native_wayland,
        hud,
        text: final_text,
        speech: final_speech,
        reasoning: final_reasoning,
        effects: effects_out,
        usage: total_usage,
        turns_executed,
    })
}

fn build_duplex_handoff_digest(owner: &Owner, prompt: &str) -> String {
    let obs_id = owner.timeline.latest_observation().map_or(0, |o| o.id);
    let last_eff = owner
        .timeline
        .blackboard
        .last_effect
        .as_ref()
        .map(|d| format!("{d:?}"))
        .unwrap_or_else(|| "none".to_string());
    format!(
        "Session resumed via handoff digest (no resume handle). Task: {prompt}. Latest observation_id={obs_id}, last_effect={last_eff}."
    )
}

async fn run_single_turn_with_cancel(
    backend: &TurnBackend,
    role: &str,
    request: TurnRequest,
    codec: &CodecBackend,
    obs_ref: ObservationRef,
    cancel: Cancel,
) -> Result<SingleTurnOutput, String> {
    let started = Instant::now();
    let mut ttft_ms: Option<u64> = None;
    let mut decoder = codec.decoder(obs_ref);
    let mut reasoning = String::new();
    let mut raw_calls: BTreeMap<usize, TurnToolCall> = BTreeMap::new();
    let mut usage = TurnUsage::default();

    let mut stream: std::pin::Pin<
        Box<dyn TurnStream<Item = Result<TurnEvent, deskdive_core::ModelError>> + Send>,
    > = match backend {
        TurnBackend::ChatCompletions(adapter) => Box::pin(adapter.start(request, cancel.clone())),
        TurnBackend::Genai(adapter) => Box::pin(adapter.start(request, cancel.clone())),
    };

    while let Some(item) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
        let ev = item.map_err(|e| e.to_string())?;
        match ev {
            TurnEvent::ReasoningDelta(delta) => {
                if ttft_ms.is_none() {
                    ttft_ms =
                        Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
                }
                reasoning.push_str(&delta);
            }
            TurnEvent::TextDelta(delta) => {
                if ttft_ms.is_none() {
                    ttft_ms =
                        Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
                }
                let _ = decoder.push_text_delta(&delta);
            }
            TurnEvent::ToolCallDelta {
                index,
                id,
                name,
                arguments_delta,
            } => {
                if ttft_ms.is_none() {
                    ttft_ms =
                        Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
                }
                decoder.push_tool_delta(index, id.as_deref(), name.as_deref(), &arguments_delta);
                let acc = raw_calls.entry(index).or_insert_with(|| TurnToolCall {
                    index: Some(index),
                    id: String::new(),
                    name: String::new(),
                    arguments: String::new(),
                });
                if let Some(id) = id {
                    acc.id = id;
                }
                if let Some(name) = name {
                    acc.name = name;
                }
                acc.arguments.push_str(&arguments_delta);
            }
            TurnEvent::ToolCallReady(tc) => {
                let idx = tc.index.unwrap_or(raw_calls.len());
                raw_calls.insert(idx, tc);
            }
            TurnEvent::Usage(u) => {
                usage = u;
            }
            TurnEvent::Finished { .. } => break,
        }
    }

    let mut decoded = decoder.finish().map_err(|e| e.to_string())?;
    let (speech_acc, visible_acc, reasoning_acc) = decoder.accumulated_text();
    decoded.speech_text = speech_acc.to_string();
    decoded.visible_text = visible_acc.to_string();
    if reasoning.is_empty() && !reasoning_acc.is_empty() {
        reasoning = reasoning_acc.to_string();
    }

    emit_model_activity(&ModelActivityEvent {
        role,
        audio_in_to_audio_out_ms: None,
        barge_in_to_silence_ms: None,
        position_source: PositionSource::Unknown,
        http_ttft_ms: ttft_ms,
        prompt_cache_hit_tokens: usage.prompt_cache_hit_tokens,
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        reconnects: 0,
    });

    Ok(SingleTurnOutput {
        decoded,
        reasoning,
        raw_tool_calls: raw_calls.into_values().collect(),
        usage,
    })
}

fn load_optional_config(explicit_path: Option<&Path>) -> Result<Option<ResolvedConfig>, String> {
    match load_config(explicit_path) {
        Ok((raw_cfg, source_path)) => {
            let secrets = SecretResolver::new();
            let resolved =
                resolve_config(&raw_cfg, source_path, &secrets).map_err(|e| format!("{e}"))?;
            Ok(Some(resolved))
        }
        Err(ConfigError::MissingDefaultConfig(_)) if explicit_path.is_none() => Ok(None),
        Err(err) => Err(format!("{err}")),
    }
}

fn current_wall_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn default_mcp_owner(native_wayland: bool, resolved: Option<&ResolvedConfig>) -> Owner {
    let (topology, mode, boundaries) = match resolved {
        Some(cfg) => (
            cfg.routes.topology.clone(),
            cfg.task_kind,
            cfg.boundaries.clone(),
        ),
        None => (
            Topology::BrainOnly {
                brain: TurnRoute {
                    provider: "mcp-local".to_string(),
                    model: "mcp-stdio".to_string(),
                    endpoint: "stdio://local".to_string(),
                },
            },
            ExecutionMode::Run,
            UserBoundaries::default(),
        ),
    };
    let mut owner = Owner::new(topology, mode, boundaries);
    owner.set_native_wayland(native_wayland);
    owner
}

async fn run_mcp_cmd(cli: &Cli, mcp_args: &McpArgs, hud_handle: HudHandle) -> Result<(), String> {
    if mcp_args.print_config {
        let exe = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "deskdive".to_string());
        let cfg = print_mcp_config_json(&exe);
        let text = serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?;
        println!("{text}");
        return Ok(());
    }

    let native_wayland = resolve_session_backend(cli.session, cli.forget_session);
    let resolved = load_optional_config(cli.config.as_deref())?;
    let clock = SessionClock::new(current_wall_ms());
    let ports = build_session_ports(native_wayland, clock.clone(), &hud_handle);
    let mut takeover_rx = ports.input.subscribe_takeover();

    let mut owner = default_mcp_owner(native_wayland, resolved.as_ref());
    let fixture_obs = if let Some(obs_path) = mcp_args.observation_json.as_deref() {
        let (obs, _) = load_or_build_observation(
            Some(obs_path),
            cli.hud_monitor.as_deref(),
            &clock,
            &*ports.perception,
        )?;
        let _ = owner.handle(OwnerEvent::ObservationArrived {
            observation: obs.clone(),
            target_invalidated: false,
        });
        Some(obs)
    } else {
        None
    };

    let hud_cb_handle = hud_handle.clone();
    let on_overlay: deskdive_adapters::OverlayCallback =
        Arc::new(move |vt, shapes| hud_cb_handle.render_shapes_blocking(vt, shapes));
    let audio_ctrl = ports.audio_controller();
    let on_halt_audio: deskdive_adapters::HaltAudioCallback = Arc::new(move || {
        if let Some(ctrl) = &audio_ctrl {
            ctrl.halt_playback();
        }
    });

    let ctx = McpRuntimeContext::new(
        owner,
        clock,
        Arc::clone(&ports.input),
        Arc::clone(&ports.perception),
        on_overlay,
        on_halt_audio,
        fixture_obs,
        mcp_args.attach_only,
    );

    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let ctx_for_ipc = Arc::clone(&ctx);
    let ctx_for_resume = Arc::clone(&ctx);
    let cancel_for_ipc = cancel_tx.clone();
    let _ipc_guard = start_ipc_control_listener(
        None,
        move || {
            let rel = ctx_for_ipc.request_stop_externally();
            let _ = cancel_for_ipc.send(true);
            rel.held_after
        },
        Some(move || ctx_for_resume.request_rearm_from_local_ipc()),
    )
    .ok();

    let is_fixture_mode = mcp_args.observation_json.is_some();
    let takeover_handle = (!is_fixture_mode).then(|| {
        let ctx_for_takeover = Arc::clone(&ctx);
        let cancel_for_takeover = cancel_tx.clone();
        tokio::spawn(async move {
            loop {
                match takeover_rx.recv().await {
                    Ok(ev) if ev.source == deskdive_core::TakeoverSource::Hotkey => {
                        let _ = ctx_for_takeover.request_pause_from_takeover(ev.mono_us, ev.source);
                        let _ = ctx_for_takeover.request_stop_externally();
                        let _ = cancel_for_takeover.send(true);
                        break;
                    }
                    Ok(ev) => {
                        if ctx_for_takeover.is_takeover_armed() {
                            let _ =
                                ctx_for_takeover.request_pause_from_takeover(ev.mono_us, ev.source);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        })
    });

    let ctx_for_sig = Arc::clone(&ctx);
    let cancel_for_sig = cancel_tx;
    let sig_handle = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = ctx_for_sig.request_stop_externally();
            let _ = cancel_for_sig.send(true);
        }
    });

    let res = serve_stdio_mcp(Arc::clone(&ctx), cancel_rx).await;
    if let Some(h) = takeover_handle {
        h.abort();
    }
    sig_handle.abort();
    let _ = ctx.input.emergency_release();
    hud_handle.clear();
    res
}

async fn run_agent_cmd(cli: &Cli, agent_args: &AgentArgs) -> Result<(), String> {
    if agent_args.cli.trim().is_empty() {
        return Err("agent CLI executable cannot be empty".to_string());
    }
    let native_wayland = resolve_session_backend(cli.session, cli.forget_session);
    let _resolved = load_optional_config(cli.config.as_deref())?;
    let clock = SessionClock::new(current_wall_ms());
    let ports = create_platform_ports(native_wayland, clock);

    let input_for_ipc = Arc::clone(&ports.input);
    let stop_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_for_ipc = Arc::clone(&stop_flag);
    let ipc_ep = default_ipc_endpoint();
    let _ipc_guard = start_ipc_stop_listener(Some(&ipc_ep), move || {
        stop_for_ipc.store(true, std::sync::atomic::Ordering::Release);
        input_for_ipc.emergency_release().held_after
    })
    .ok();

    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "deskdive".to_string());

    let mut cmd = std::process::Command::new(&agent_args.cli);
    cmd.args(&agent_args.args)
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .env("DESKDIVE_MCP_ATTACH", "1")
        .env("DESKDIVE_MCP_COMMAND", &exe)
        .env("DESKDIVE_MCP_ARGS", "mcp --attach-only")
        .env("DESKDIVE_IPC_SOCKET", &ipc_ep);
    if let Some(cfg_path) = &cli.config {
        cmd.env("DESKDIVE_CONFIG", cfg_path);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch `{}`: {e}", agent_args.cli))?;

    let status = tokio::task::spawn_blocking(move || child.wait())
        .await
        .map_err(|e| format!("agent wait join error: {e}"))?
        .map_err(|e| format!("failed waiting on `{}`: {e}", agent_args.cli))?;

    let _ = ports.input.emergency_release();
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "`{}` exited with status {}",
            agent_args.cli, status
        ))
    }
}

fn run_connect_cmd(cli: &Cli, conn_args: &ConnectArgs, do_connect: bool) -> Result<(), String> {
    let host: HostKind = conn_args.host.into();
    let (outcome, path) = if do_connect {
        let exe = std::env::current_exe().map_err(|e| format!("cannot locate binary: {e}"))?;
        connect_host(host, &exe, conn_args.host_config.as_deref())
            .map_err(|e| format!("connect failed: {e}"))?
    } else {
        disconnect_host(host, conn_args.host_config.as_deref())
            .map_err(|e| format!("disconnect failed: {e}"))?
    };

    if cli.json {
        let out = json!({
            "outcome": outcome,
            "path": path.display().to_string(),
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
    } else {
        println!("{outcome:?}: {}", path.display());
    }
    Ok(())
}

fn run_resume_cmd(cli: &Cli) -> Result<(), String> {
    let reply = send_ipc_command(None, IpcCommand::Resume)
        .map_err(|err| format!("no active IPC listener ({err})"))?;
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&reply).map_err(|e| e.to_string())?
        );
    } else {
        println!("{}", reply.message);
    }
    if reply.ok { Ok(()) } else { Err(reply.message) }
}

fn run_stop_cmd(cli: &Cli) -> Result<(), String> {
    let native_wayland = resolve_session_backend(cli.session, cli.forget_session);
    match send_ipc_command(None, IpcCommand::Stop) {
        Ok(reply) => {
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&reply).map_err(|e| e.to_string())?
                );
            } else {
                println!("{} (held_after={})", reply.message, reply.held_after);
            }
            if reply.ok { Ok(()) } else { Err(reply.message) }
        }
        Err(err) => {
            let clock = SessionClock::new(current_wall_ms());
            let ports = create_platform_ports(native_wayland, clock);
            let rel = ports.input.emergency_release();
            if cli.json {
                let out = json!({
                    "ok": true,
                    "ipc_connected": false,
                    "note": err.to_string(),
                    "held_after": rel.held_after,
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "no active IPC listener ({err}); local emergency_release held_after={}",
                    rel.held_after
                );
            }
            Ok(())
        }
    }
}

async fn run_doctor_cmd(cli: &Cli, doc_args: &DoctorArgs) -> Result<(), String> {
    let native_wayland = resolve_session_backend(cli.session, cli.forget_session);
    let config_path_checked = cli.config.clone().unwrap_or_else(default_config_path);

    let (config_ok, config_detail, resolved_opt) = match load_optional_config(cli.config.as_deref())
    {
        Ok(Some(resolved)) => (
            true,
            format!(
                "version={} providers={}",
                resolved.version,
                resolved.providers.len()
            ),
            Some(resolved),
        ),
        Ok(None) => (
            true,
            format!("no default config at `{}`", config_path_checked.display()),
            None,
        ),
        Err(err) => (false, err, None),
    };

    let mut auth_probes: Vec<ProviderAuthProbe> = Vec::new();
    let secrets_ok = if doc_args.auth {
        if let Some(cfg) = &resolved_opt {
            for provider in cfg.providers.values() {
                auth_probes.push(probe_provider_auth(provider, Duration::from_secs(5)).await);
            }
            auth_probes.iter().all(|p| p.ok)
        } else {
            config_ok
        }
    } else {
        true
    };

    let clock = SessionClock::new(current_wall_ms());
    let ports = create_platform_ports(native_wayland, clock);
    let graphical = crate::hud::has_graphical_display();
    let capture_probe = if graphical {
        matches!(
            ports.perception.capture(CaptureRequest {
                monitor_id: cli.hud_monitor.clone(),
                roi: None,
                max_size: None,
                min_acquired_at_us: None,
                include_image: false,
            }),
            CaptureOutcome::Ok(_) | CaptureOutcome::Unchanged { .. }
        )
    } else {
        false
    };
    let aec = ports.audio.echo_cancellation();
    let ffmpeg = probe_system_ffmpeg();

    let report = json!({
        "config": {
            "ok": config_ok,
            "path": config_path_checked.display().to_string(),
            "detail": config_detail,
        },
        "auth_checked": doc_args.auth,
        "credentials_ok": secrets_ok,
        "auth_probes": auth_probes,
        "display": {
            "graphical": graphical,
            "native_wayland": native_wayland,
            "capture_ready": capture_probe,
        },
        "audio": {
            "echo_cancellation": aec,
        },
        "ffmpeg": ffmpeg,
    });

    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        println!("config: ok={config_ok} ({config_detail})");
        println!(
            "credentials_ok: {secrets_ok} (auth_checked={})",
            doc_args.auth
        );
        for probe in &auth_probes {
            println!(
                "auth_probe[{}]: ok={} detail={}",
                probe.name, probe.ok, probe.detail
            );
        }
        println!(
            "display: graphical={graphical} native_wayland={native_wayland} capture_ready={capture_probe}"
        );
        println!("audio: echo_cancellation={aec:?}");
        println!(
            "ffmpeg: available={} path={}",
            ffmpeg.available, ffmpeg.path
        );
    }

    if !config_ok || (doc_args.auth && !secrets_ok) {
        return Err("doctor found failing configuration or credential checks".to_string());
    }
    Ok(())
}

fn run_self_check_cmd(cli: &Cli) -> Result<(), String> {
    let native_wayland = resolve_session_backend(cli.session, cli.forget_session);
    let clock = SessionClock::new(current_wall_ms());
    let ports = create_platform_ports(native_wayland, clock);

    let capture_ok = matches!(
        ports.perception.capture(CaptureRequest {
            monitor_id: cli.hud_monitor.clone(),
            roi: None,
            max_size: None,
            min_acquired_at_us: None,
            include_image: true,
        }),
        CaptureOutcome::Ok(_)
    );
    let overlay_rgba = crate::hud::rasterize_hud_overlay(
        320,
        180,
        0,
        0,
        &[OverlayShape::Circle {
            center: NormalizedPoint { x: 0.5, y: 0.5 },
            radius_px: 18.0,
        }],
    );
    let tray_rgba = deskdive_platform::overlay::compile_time_tray_icon_rgba();
    let release = ports.input.emergency_release();
    let overlay_ok = overlay_rgba.is_some() && !tray_rgba.is_empty();
    let release_ok = release.held_after == 0 && release.error.is_none();

    let report = json!({
        "capture_ok": capture_ok,
        "overlay_ok": overlay_ok,
        "release_ok": release_ok,
        "held_after": release.held_after,
        "native_wayland": native_wayland,
    });
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "self-check: capture_ok={capture_ok} overlay_ok={overlay_ok} release_ok={release_ok} held_after={}",
            release.held_after
        );
    }
    if !overlay_ok || !release_ok {
        return Err("self-check failed overlay or emergency_release verification".to_string());
    }
    Ok(())
}

async fn run_record_cmd(cli: &Cli, rec_args: &RecordArgs) -> Result<(), String> {
    let native_wayland = resolve_session_backend(cli.session, cli.forget_session);
    let clock = SessionClock::new(current_wall_ms());
    let ports = create_platform_ports(native_wayland, clock.clone());

    let output_path = rec_args
        .output
        .clone()
        .unwrap_or_else(|| PathBuf::from(format!("deskdive-recording-{}.mp4", current_wall_ms())));
    let fps = rec_args.fps.max(1);
    let duration_secs = rec_args.duration_secs.max(1);

    let fixture_obs = if let Some(path) = rec_args.observation_json.as_deref() {
        Some(
            load_or_build_observation(
                Some(path),
                cli.hud_monitor.as_deref(),
                &clock,
                &*ports.perception,
            )?
            .0,
        )
    } else {
        None
    };

    let mut recorder = DesktopRecorder::start(output_path, fps)
        .map_err(|e| format!("failed to start system ffmpeg recorder: {e}"))?;

    let stop_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_for_ipc = Arc::clone(&stop_flag);
    let _ipc_guard = start_ipc_stop_listener(None, move || {
        stop_for_ipc.store(true, std::sync::atomic::Ordering::Release);
        0
    })
    .ok();

    let total_frames = u64::from(fps).saturating_mul(duration_secs);
    let interval = Duration::from_millis((1000 / u64::from(fps)).max(10));
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut last_jpeg: Option<Arc<deskdive_core::EncodedImage>> =
        fixture_obs.as_ref().and_then(|o| o.encoded.clone());

    for _ in 0..total_frames {
        if stop_flag.load(std::sync::atomic::Ordering::Acquire) {
            break;
        }
        ticker.tick().await;
        if fixture_obs.is_none()
            && let CaptureOutcome::Ok(obs) = ports.perception.capture(CaptureRequest {
                monitor_id: cli.hud_monitor.clone(),
                roi: None,
                max_size: None,
                min_acquired_at_us: None,
                include_image: true,
            })
            && let Some(encoded) = obs.encoded
        {
            last_jpeg = Some(encoded);
        }
        if let Some(encoded) = last_jpeg.as_ref() {
            recorder
                .write_jpeg_frame(&encoded.bytes)
                .map_err(|e| format!("recorder write failed: {e}"))?;
        }
    }

    let result = tokio::task::spawn_blocking(move || recorder.finish())
        .await
        .map_err(|e| format!("recorder join failed: {e}"))?
        .map_err(|e| format!("recorder finalization failed: {e}"))?;

    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&result).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "recorded {} ({} frames, {} bytes) via {}",
            result.output_path, result.frames_written, result.file_bytes, result.ffmpeg_path
        );
    }
    Ok(())
}
