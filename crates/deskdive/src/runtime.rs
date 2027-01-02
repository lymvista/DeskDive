use crate::cli::{Cli, CodecArg, Commands, McpArgs, SessionBackendArg};
use crate::commands::*;
use crate::fixture::{headless_observation, imported_stop_listener, load_imported};
use crate::hud::HudHandle;
use deskdive_adapters::mcp::foreground_window_matches;
use deskdive_adapters::{
    ChatCompletionsAdapter, ChatCompletionsConfig, DecodedPayload, Desktop, DuplexSessionConfig,
    EffectEvent, ExecStep, GeminiLiveAdapter, GenaiAdapter, GenaiConfig, GenaiProviderKind,
    HoldExpiry, IncrementalToolDecoder, JsonToolCodec, LocalDuplexBinaryAdapter, LogOutputFormat,
    Memory, MiniCpmORealtimeAdapter, ModelActivityEvent, ObservationEvent, OpenAiRealtimeAdapter,
    OwnerFlow, ProviderKind, QwenOmniRealtimeAdapter, ResolvedConfig, ResolvedProvider,
    SecretResolver, SessionHeaderEvent, ToolCodec, ToolCodecKind, TurnStream, WorkerGuard,
    XmlTagCodec, capture_for_owner, emit_effect, emit_model_activity, emit_observation,
    emit_session_header, load_config, overlay_receipt_to_outcome, resolve_config,
    start_ipc_stop_listener, telemetry_enabled, transcribe_pcm16_wav,
};
use deskdive_core::{
    Action, ActionSequence, ActiveWindowInfo, AudioConfig, AudioOrigin, Cancel, CaptureOutcome,
    CaptureRequest, DesktopPerception, DraftKey, DuplexCapabilities, DuplexControl, DuplexFeed,
    DuplexFeedItem, DuplexOutput, DuplexOutputEvent, DuplexSession, EchoCancellation,
    EffectDisposition, ExecutionMode, ForegroundPin, InputOutcome, LogicalEffectId, MemoryRecord,
    Observation, ObservationRef, OverlayShape, Owner, OwnerCommand, OwnerEvent, PlaybackFact,
    PositionSource, PostActionMode, PromptBlock, PromptProjection, ProposalSource, SemanticAction,
    SessionClock, TakeoverReceiver, TimeSpan, TimelineEventKind, ToolDefinitions, ToolResult,
    Topology, TurnClient, TurnContent, TurnEvent, TurnMessage, TurnRequest, TurnRole, TurnRoute,
    TurnToolCall, TurnUsage, UtteranceId,
};
use deskdive_platform::{
    AudioPipelineController, PlatformPorts, create_platform_ports, vision::with_frame_age_limit,
};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::fs;
use std::future::poll_fn;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::Event;
use tracing::field::{Field, Visit};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::format::{DefaultFields, Writer};
use tracing_subscriber::fmt::{FmtContext, FormatEvent};
use tracing_subscriber::registry::Registry;

struct JsonlEventFormat;

struct JsonlVisitor<'a>(&'a mut Map<String, Value>);

impl JsonlVisitor<'_> {
    fn insert(&mut self, field: &Field, value: impl Into<Value>) {
        self.0.insert(field.name().to_string(), value.into());
    }
}

impl Visit for JsonlVisitor<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.insert(field, format!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.insert(field, value);
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.insert(field, value);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.insert(field, value);
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.insert(field, value);
    }
}

impl FormatEvent<Registry, DefaultFields> for JsonlEventFormat {
    fn format_event(
        &self,
        _ctx: &FmtContext<'_, Registry, DefaultFields>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> std::fmt::Result {
        let mut fields = Map::new();
        event.record(&mut JsonlVisitor(&mut fields));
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

    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(writer);
    let _ = match cli.log_format.into() {
        LogOutputFormat::Text => subscriber.with_ansi(false).try_init(),
        LogOutputFormat::Jsonl => subscriber.event_format(JsonlEventFormat).try_init(),
    };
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
            ProviderKind::OpenAiRealtime => OpenAiRealtimeAdapter::new(cfg).map(Self::OpenAiRealtime),
            ProviderKind::MiniCpmORealtime => MiniCpmORealtimeAdapter::new(cfg).map(Self::MiniCpmORealtime),
            ProviderKind::GeminiLive => GeminiLiveAdapter::new(cfg).map(Self::GeminiLive),
            ProviderKind::QwenOmniRealtime => QwenOmniRealtimeAdapter::new(cfg).map(Self::QwenOmniRealtime),
            ProviderKind::LocalDuplex => LocalDuplexBinaryAdapter::new(cfg).map(Self::LocalDuplexBinary),
            other => return Err(format!("provider `{}` has turn kind `{other:?}` which cannot run as WebSocket DuplexSession", provider.name)),
        }.map_err(|e| e.to_string())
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

    fn with_resumption_handle(self, handle: Option<String>) -> Self {
        match self {
            Self::GeminiLive(a) => Self::GeminiLive(a.with_resumption_handle(handle)),
            other => other,
        }
    }

    fn supports_native_resumption(&self) -> bool {
        matches!(self, Self::GeminiLive(_))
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

type Codec = dyn ToolCodec<Decoder = IncrementalToolDecoder> + Send + Sync;

fn codec_for(cli: Option<CodecArg>, provider: &ResolvedProvider) -> &'static Codec {
    match cli
        .or(provider.tool_codec.map(|k| match k {
            ToolCodecKind::Json => CodecArg::Json,
            ToolCodecKind::Xml => CodecArg::Xml,
        }))
        .unwrap_or_default()
    {
        CodecArg::Json => &JsonToolCodec,
        CodecArg::Xml => &XmlTagCodec,
    }
}

fn message(role: TurnRole, text: String) -> TurnMessage {
    TurnMessage {
        role,
        content: vec![TurnContent::Text(text)],
        reasoning_content: None,
        tool_calls: Vec::new(),
        tool_call_id: None,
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

    let fixture = load_imported(
        task_args.observation_json.as_deref(),
        cli.hud_monitor.as_deref(),
    )?;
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
    let max_turns = task_args.max_turns.unwrap_or(4).max(1);
    let clock = SessionClock::new(current_wall_ms());
    let mut owner = Owner::new(
        resolved.routes.topology.clone(),
        effective_mode,
        resolved.boundaries.clone(),
    );
    let slot = Arc::new(Mutex::new(None::<(Cancel, Arc<HoldExpiry>)>));
    let for_stop = slot.clone();
    let stop = move || {
        let session = for_stop.lock().unwrap_or_else(|e| e.into_inner()).take();
        session.map_or(0, |(cancel, holds)| {
            cancel.cancel();
            holds.emergency_release().held_after
        })
    };
    let session_cancel = Cancel::new();
    let _ipc_guard;
    let (desktop, ports, native_wayland, holds) = {
        let mut pending = slot.lock().map_err(|_| "session mutex poisoned")?;
        _ipc_guard = if fixture.is_some() {
            imported_stop_listener(stop)
        } else {
            Some(
                start_ipc_stop_listener(None, stop)
                    .map_err(|e| format!("failed to acquire desktop control lease: {e}"))?,
            )
        };
        let (desktop, ports, wayland) =
            session_desktop(&cli, fixture, &clock, &hud_handle, &mut owner);
        let holds = Arc::new(HoldExpiry::new(desktop.input().cloned()));
        *pending = Some((session_cancel.clone(), holds.clone()));
        (desktop, ports, wayland, holds)
    };
    let takeover_rx = desktop.input().map(|input| input.subscribe_takeover());
    let mut memory = open_session_memory(dev_mode || ports.is_none(), clock.origin_wall_ms())?;

    let topology_name = match &resolved.routes.topology {
        Topology::BrainOnly { .. } => "brain_only",
        Topology::Split { .. } => "split",
        Topology::FullDuplex { .. } => "full_duplex",
        Topology::Hybrid { .. } => "hybrid",
    };

    let mut initial_req = CaptureRequest::current(hud.monitor.clone());
    if ports.is_some() {
        initial_req = with_frame_age_limit(initial_req, clock.now_us());
    }
    let captured = desktop.capture(initial_req);
    let has_observed_geometry = matches!(captured, CaptureOutcome::Ok(_));
    let initial = match captured {
        CaptureOutcome::Ok(mut obs) => {
            if let Some(monitor) = &hud.monitor {
                obs.transform.monitor_id.clone_from(monitor);
            }
            obs
        }
        CaptureOutcome::Failed { reason } if ports.is_some() && hud.monitor.is_some() => {
            return Err(format!("initial capture failed: {reason}"));
        }
        _ => headless_observation(hud.monitor.as_deref(), &clock),
    };
    if let CaptureOutcome::Ok(delivered) =
        record_capture(&mut owner, &mut memory, &clock, CaptureOutcome::Ok(initial))?
    {
        emit_frame(&delivered, 1.0, None);
    }

    let decider = resolved.routes.decider.as_ref().and_then(|route| {
        HttpRoute::new(&resolved, route, task_args.codec)
            .inspect_err(|err| tracing::warn!(target: "deskdive::decider", error = %err, "decider unavailable"))
            .ok()
    });
    let session = SessionCtx {
        resolved: &resolved,
        decider,
        cli_codec: task_args.codec,
        ports: ports.as_ref(),
        report: RunReport {
            version: resolved.version,
            mode: effective_mode,
            topology: topology_name.into(),
            locale: cli.locale.clone(),
            native_wayland,
            hud,
            text: String::new(),
            speech: String::new(),
            reasoning: String::new(),
            usage: TurnUsage::default(),
            turns_executed: 0,
            effects: vec![],
        },
        flow: FlowCtx {
            owner: &mut owner,
            memory: &mut memory,
            clock: &clock,
            desktop: &desktop,
            holds: &holds,
            takeover_rx,
            hud_handle: &hud_handle,
            session_cancel: &session_cancel,
            has_observed_geometry,
            native_wayland,
            effects_out: Vec::new(),
            source: ProposalSource::Brain,
        },
        prompt,
        max_turns,
    };
    let result = match &resolved.routes.topology {
        Topology::BrainOnly { .. } | Topology::Split { .. } => execute_http_session(session).await,
        Topology::FullDuplex { .. } | Topology::Hybrid { .. } => {
            execute_duplex_session(session).await
        }
    };
    desktop.release_resources();
    hud_handle.clear();
    let report = result?;

    emit_json_or(&cli, &report, || {
        if !report.text.trim().is_empty() {
            println!("{}", report.text.trim());
        } else if !report.speech.trim().is_empty() {
            println!("{}", report.speech.trim());
        }
        if !report.effects.is_empty() {
            println!("[effects settled: {}]", report.effects.len());
        }
    })?;

    Ok(())
}

fn xdg_root(variable: &str, fallback: &str) -> PathBuf {
    std::env::var_os(variable)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".local").join(fallback))
        })
        .unwrap_or_else(std::env::temp_dir)
        .join("deskdive")
}

fn session_pref_path() -> PathBuf {
    xdg_root("XDG_STATE_HOME", "state").join("session_backend")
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

    fn semantics(&self, req: deskdive_core::SemanticsRequest) -> deskdive_core::SemanticsOutcome {
        self.inner.semantics(req)
    }

    fn release_resources(&self) {
        self.inner.release_resources();
    }
}

pub(crate) fn resolve_session_backend(explicit: Option<SessionBackendArg>, forget: bool) -> bool {
    let pref_path = session_pref_path();
    if forget {
        let _ = fs::remove_file(&pref_path);
    }
    if let Some(sel) = explicit {
        if let Some(parent) = pref_path.parent() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
                if let Some(root) = parent.parent() {
                    let _ = fs::create_dir_all(root);
                }
                let _ = fs::DirBuilder::new().mode(0o700).create(parent);
                if fs::symlink_metadata(parent).is_ok_and(|m| !m.file_type().is_symlink()) {
                    let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
                }
            }
            #[cfg(not(unix))]
            let _ = fs::create_dir_all(parent);
        }
        let val = match sel {
            SessionBackendArg::Wayland => "wayland",
            SessionBackendArg::X11 => "x11",
        };
        #[cfg(unix)]
        if !fs::symlink_metadata(&pref_path).is_ok_and(|m| m.file_type().is_symlink()) {
            use std::io::Write;
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            if let Ok(mut f) = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&pref_path)
            {
                let _ = f.write_all(val.as_bytes());
                let _ = fs::set_permissions(&pref_path, fs::Permissions::from_mode(0o600));
            }
        }
        #[cfg(not(unix))]
        let _ = fs::write(&pref_path, val);
    }
    peek_session_backend(explicit, forget)
}

fn open_session_memory(dev_mode: bool, origin_wall_ms: i64) -> Result<Memory, String> {
    if !dev_mode {
        let root = xdg_root("XDG_DATA_HOME", "share");
        if let Ok(mem) = Memory::open(&root, root.join("memory.md"), origin_wall_ms) {
            return Ok(mem);
        }
        tracing::warn!(target: "deskdive::memory", "durable memory unavailable, using in-memory storage");
    }
    let tmp = std::env::temp_dir();
    Memory::open_in_memory(
        tmp.join("deskdive-dev-media"),
        tmp.join("deskdive-dev-memory.md"),
        origin_wall_ms,
    )
    .map_err(|e| e.to_string())
}

pub(crate) fn session_desktop(
    cli: &Cli,
    fixture: Option<Observation>,
    clock: &SessionClock,
    hud: &HudHandle,
    owner: &mut Owner,
) -> (Desktop, Option<PlatformPorts>, bool) {
    if let Some(obs) = fixture {
        let wayland = peek_session_backend(cli.session, cli.forget_session);
        if wayland {
            owner.set_foreground_pin(ForegroundPin::Unsupported);
        }
        return (Desktop::Imported(Arc::new(obs)), None, wayland);
    }
    let wayland = resolve_session_backend(cli.session, cli.forget_session);
    let ports = build_session_ports(wayland, clock.clone(), hud);
    owner.set_foreground_pin(ports.input.foreground_pin());
    let desktop = Desktop::Live {
        input: ports.input.clone(),
        perception: ports.perception.clone(),
    };
    (desktop, Some(ports), wayland)
}

fn record_capture(
    owner: &mut Owner,
    memory: &mut Memory,
    clock: &SessionClock,
    outcome: CaptureOutcome,
) -> Result<CaptureOutcome, String> {
    let (result, cmds) = capture_for_owner(owner, outcome);
    record_owner_timeline_cmds(&cmds, memory, clock)?;
    Ok(result)
}

fn emit_frame(obs: &Observation, change_ratio: f64, audio: Option<&AudioPipelineController>) {
    emit_observation(&ObservationEvent {
        acquired_mono_us: obs.acquired.mono_us,
        roi: obs.roi,
        change_ratio,
        encode_duration_ms: 0,
        image_bytes: obs.encoded.as_ref().map_or(0, |img| img.bytes.len()),
        audio_gaps: audio.map_or(0, |ctrl| {
            let gaps = ctrl
                .callback_underruns
                .load(Ordering::Relaxed)
                .saturating_add(ctrl.ring_drops.load(Ordering::Relaxed));
            u32::try_from(gaps).unwrap_or(u32::MAX)
        }),
    });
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
                .map_err(|e| {
                    tracing::warn!(target: "deskdive::memory", write_failed = memory.cold.is_write_failed(), "timeline persistence failed");
                    e.to_string()
                })?;
        }
    }
    Ok(())
}

struct SessionCtx<'a> {
    resolved: &'a ResolvedConfig,
    decider: Option<HttpRoute>,
    flow: FlowCtx<'a>,
    cli_codec: Option<CodecArg>,
    ports: Option<&'a PlatformPorts>,
    report: RunReport,
    prompt: String,
    max_turns: usize,
}

struct FlowCtx<'a> {
    owner: &'a mut Owner,
    memory: &'a mut Memory,
    clock: &'a SessionClock,
    desktop: &'a Desktop,
    hud_handle: &'a HudHandle,
    session_cancel: &'a Cancel,
    takeover_rx: Option<TakeoverReceiver>,
    native_wayland: bool,
    holds: &'a HoldExpiry,
    has_observed_geometry: bool,
    effects_out: Vec<SettledEffectReport>,
    source: ProposalSource,
}

impl FlowCtx<'_> {
    fn record_effect(
        &mut self,
        effect_id: LogicalEffectId,
        disposition: EffectDisposition,
        timings: (Option<u64>, Option<u64>),
        step: ExecStep,
    ) {
        let (kind, action, semantic) = match step {
            ExecStep::Inject(cmd) => ("dispatch_input", Some(cmd.action), None),
            ExecStep::Semantic(sem) => ("dispatch_semantic", None, Some(sem)),
            ExecStep::Preview(action) => ("preview_action", Some(action), None),
            ExecStep::Overlay(shapes) => {
                ("render_overlay", Some(Action::Annotate { shapes }), None)
            }
            _ => return,
        };
        emit_effect(&EffectEvent {
            proposal_source: self.source,
            effect_id,
            frame_to_action_ms: timings.0,
            takeover_latency_ms: timings.1,
            disposition: &disposition,
        });
        self.effects_out.push(SettledEffectReport {
            effect_id: effect_id.0,
            source: self.source,
            disposition,
            kind: kind.to_string(),
            action,
            sequence: None,
            semantic,
        });
    }
}

fn system_prompt(mode: ExecutionMode, locale: Option<&str>) -> String {
    let mut sys_text =
        format!("You are DeskDive desktop control agent running in `{mode:?}` mode.");
    if let Some(loc) = locale {
        sys_text.push_str(&format!(" Respond in operator locale `{loc}`."));
    }
    if mode == ExecutionMode::Run {
        sys_text.push_str(
            " Use desktop_act with physical input actions (click/move/drag/scroll/text/key/wait) to complete the user's goal directly; do not emit overlay shapes unless guiding visually, and stop without tool calls only once the goal is complete or blocked.",
        );
    }
    sys_text
}

async fn execute_http_session(ctx: SessionCtx<'_>) -> Result<RunReport, String> {
    let SessionCtx {
        resolved,
        decider,
        mut flow,
        cli_codec,
        ports,
        mut report,
        prompt,
        max_turns,
    } = ctx;
    let mode = report.mode;
    let session_cancel = flow.session_cancel;
    let native_wayland = flow.native_wayland;
    let is_fixture_mode = ports.is_none();
    emit_session_header(&SessionHeaderEvent {
        build_revision: env!("CARGO_PKG_VERSION"),
        effective_routes: &report.topology,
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

    let route = |route: &TurnRoute| HttpRoute::new(resolved, route, cli_codec);
    let brain = route(brain_route)?;
    let actor = actor_route.map(route).transpose()?;

    let obs = flow
        .owner
        .timeline
        .latest_observation()
        .ok_or("missing initial observation")?;
    let projection = PromptProjection {
        shared_prefix: vec![PromptBlock {
            label: "system".to_string(),
            text: system_prompt(mode, report.locale.as_deref()),
            image: None,
        }],
        route_suffix: vec![PromptBlock {
            label: "user".to_string(),
            text: format!(
                "Viewport: {}x{}, active mode={mode:?}, wayland={native_wayland}.",
                obs.transform.width, obs.transform.height,
            ),
            image: None,
        }],
        epoch: flow.owner.basis.epoch,
    };

    let mut messages = vec![user_message(prompt.clone(), obs)];
    let speech = resolved.routes.speech.as_ref().zip(ports);
    let speech_ctrl = match speech {
        Some((_, p)) => open_audio(p, 16_000, 16_000)?,
        None => None,
    };
    let mut world_pcm = Vec::<i16>::new();
    let mut decode_errors = 0usize;
    let mut draft_revision = 0u64;
    let mut last_sent_obs_id = obs.encoded.as_ref().map(|_| obs.id);

    let stale = |owner: &Owner| {
        owner
            .action_stale_reason(projection.epoch, session_cancel.is_cancelled())
            .is_some()
    };
    for turn_idx in 0..max_turns {
        if stale(flow.owner) {
            break;
        }
        report.turns_executed += 1;
        if let (Some(ctrl), Some((route, _))) = (&speech_ctrl, speech) {
            let provider = resolved
                .providers
                .get(&route.provider)
                .ok_or("missing speech provider")?;
            poll_world_transcript(
                ctrl,
                &mut world_pcm,
                provider,
                &route.model,
                &mut flow,
                &mut messages,
            )
            .await?;
        }
        let turn = HttpTurn {
            projection: Some(&projection),
            view: flow
                .owner
                .timeline
                .latest_observation()
                .ok_or("missing observation in timeline")?
                .as_ref(),
            cancel: session_cancel,
            draft_key: None,
            speculative: false,
        };
        let result: Result<_, String> = async {
            let mut history = messages.clone();
            if let Some(advice) =
                request_advisory_decider(decider.as_ref(), &flow, &prompt, &mut report.usage).await
            {
                history.push(message(TurnRole::User, advice));
            }
            let out = brain.ask("brain", history, &turn).await?;
            accumulate_usage(&mut report.usage, out.usage);
            // Split delegates non-empty text-only brain plans across turns using a monotonic DraftKey.
            if out.decoded.proposals.is_empty()
                && out.decoded.decode_errors.is_empty()
                && !out.decoded.visible_text.trim().is_empty()
                && let Some(actor) = &actor
            {
                let mut history = messages.clone();
                let plan = format!(
                    "Execute this plan step on the desktop if an action is needed:\n{}",
                    out.decoded.visible_text
                );
                history.push(message(TurnRole::User, plan));
                draft_revision += 1;
                let draft_key = DraftKey {
                    epoch: projection.epoch,
                    utterance: UtteranceId(turn_idx as u64 + 1),
                    revision: draft_revision,
                };
                let actor_turn = HttpTurn {
                    draft_key: Some(draft_key),
                    speculative: true,
                    ..HttpTurn {
                        projection: turn.projection,
                        view: turn.view.clone(),
                        cancel: turn.cancel,
                        draft_key: None,
                        speculative: false,
                    }
                };
                let action = actor.ask("actor", history, &actor_turn).await?;
                accumulate_usage(&mut report.usage, action.usage);
                if !action.decoded.proposals.is_empty() {
                    return Ok((ProposalSource::Actor, action, Some(draft_key)));
                }
                if !action.decoded.decode_errors.is_empty() {
                    return Ok((ProposalSource::Actor, action, None));
                }
            }
            Ok((ProposalSource::Brain, out, None))
        }
        .await;
        let (active_source, turn_out, mut pending_draft_key) = match result {
            Err(_) if session_cancel.is_cancelled() => {
                flow.holds.emergency_release();
                break;
            }
            other => other?,
        };

        if !turn_out.decoded.visible_text.is_empty() {
            report.text.clone_from(&turn_out.decoded.visible_text);
        }
        if !turn_out.decoded.speech_text.is_empty() {
            report.speech = turn_out.decoded.speech_text;
        }
        if !turn_out.reasoning.is_empty() {
            if !report.reasoning.is_empty() {
                report.reasoning.push('\n');
            }
            report.reasoning.push_str(&turn_out.reasoning);
        }

        if !turn_out.decoded.proposals.is_empty() {
            decode_errors = 0;
        } else if let Some((_, detail)) = turn_out.decoded.decode_errors.first() {
            let decode_limit = resolved.decode_error_limit;
            decode_errors += 1;
            if decode_errors >= decode_limit {
                return Err(format!(
                    "aborted after {decode_limit} consecutive invalid tool calls: {detail}"
                ));
            }
        } else {
            flow.owner.handle(OwnerEvent::ResponseAnswered {
                turn_id: turn_idx as u64,
                pure_reply: true,
            });
            break;
        }

        let has_visible = !turn_out.decoded.visible_text.trim().is_empty();
        if !turn_out.raw_tool_calls.is_empty()
            || has_visible
            || !turn_out.reasoning.is_empty()
            || !turn_out.decoded.proposals.is_empty()
            || !turn_out.decoded.decode_errors.is_empty()
        {
            let content = if has_visible {
                vec![TurnContent::Text(turn_out.decoded.visible_text)]
            } else if turn_out.raw_tool_calls.is_empty() {
                vec![TurnContent::Text("[action]".to_string())]
            } else {
                Vec::new()
            };
            messages.push(TurnMessage {
                role: TurnRole::Assistant,
                content,
                reasoning_content: (!turn_out.reasoning.is_empty()).then_some(turn_out.reasoning),
                tool_calls: turn_out.raw_tool_calls.clone(),
                tool_call_id: None,
            });
        }

        for (call_id, detail) in turn_out.decoded.decode_errors {
            let err_payload = json!({
                "ok": false,
                "error": "invalid_tool_arguments",
                "detail": detail,
                "hint": "Fix the arguments to match the tool schema and retry.",
            })
            .to_string();
            push_turn_feedback(
                &mut messages,
                &turn_out.raw_tool_calls,
                call_id,
                vec![TurnContent::Text(err_payload)],
            );
        }

        let supports_mm_tool = brain.backend.capabilities().multimodal_tool_results;
        flow.source = active_source;
        for proposal in turn_out.decoded.proposals {
            if stale(flow.owner) {
                break;
            }
            if flow.takeover_rx.is_some()
                && let Ok(ev) = tokio::time::timeout(
                    Duration::ZERO,
                    recv_takeover_or_pending(&mut flow.takeover_rx),
                )
                .await
            {
                flow.takeover(ev)?;
                break;
            }
            let item_draft_key = if active_source == ProposalSource::Actor
                && matches!(&proposal.payload, DecodedPayload::Action(_))
                && proposal.post_action == PostActionMode::Automatic
                && !proposal.return_observation
            {
                pending_draft_key.take()
            } else {
                None
            };
            let result = apply_proposal_to_owner(&mut flow, proposal, item_draft_key).await?;
            let mut encoded = brain.codec.encode_result(&result);
            let image_id = result
                .observation
                .as_ref()
                .filter(|o| o.encoded.is_some())
                .map(|o| o.id);
            if supports_mm_tool && image_id.is_some() && image_id != last_sent_obs_id {
                last_sent_obs_id = image_id;
            } else {
                encoded
                    .content
                    .retain(|c| matches!(c, TurnContent::Text(_)));
            }
            push_turn_feedback(
                &mut messages,
                &turn_out.raw_tool_calls,
                encoded.call_id,
                encoded.content,
            );
            if stale(flow.owner) {
                break;
            }
        }
        fold_http_messages(
            &mut messages,
            flow.owner,
            flow.memory,
            resolved,
            &prompt,
            &flow.effects_out,
        );
        if stale(flow.owner) {
            break;
        }
    }

    report.effects = flow.effects_out;
    Ok(report)
}

fn push_turn_feedback(
    messages: &mut Vec<TurnMessage>,
    raw_tool_calls: &[TurnToolCall],
    call_id: String,
    content: Vec<TurnContent>,
) {
    let matched = raw_tool_calls.iter().any(|tc| tc.id == call_id);
    if !matched
        && let Some(last) = messages
            .last_mut()
            .filter(|m| m.role == TurnRole::User && m.tool_call_id.is_none())
    {
        last.content.extend(content);
    } else {
        messages.push(TurnMessage {
            role: if matched {
                TurnRole::Tool
            } else {
                TurnRole::User
            },
            content,
            reasoning_content: None,
            tool_calls: Vec::new(),
            tool_call_id: matched.then_some(call_id),
        });
    }
}

fn user_message(text: String, obs: &Observation) -> TurnMessage {
    let mut msg = message(TurnRole::User, text);
    if let Some(image) = &obs.encoded {
        msg.content.push(TurnContent::Image(image.clone()));
    }
    msg
}

// Only bounded text for this observation may cross into a request. The advisor
// has no tools, cannot commit history and cannot return an executable proposal.
async fn request_advisory_decider(
    decider: Option<&HttpRoute>,
    flow: &FlowCtx<'_>,
    prompt: &str,
    usage: &mut TurnUsage,
) -> Option<String> {
    let decider = decider?;
    let obs = flow.owner.timeline.latest_observation()?;
    let (obs_id, epoch) = (obs.id, flow.owner.basis.epoch);
    let revision = format!("obs_id={obs_id} epoch={epoch}");
    let turn = HttpTurn {
        projection: None,
        view: obs.as_ref(),
        cancel: flow.session_cancel,
        draft_key: None,
        speculative: false,
    };
    let messages = vec![
        message(
            TurnRole::System,
            format!("Give brief text advice only for {revision}. Do not call tools."),
        ),
        user_message(prompt.to_owned(), obs),
    ];
    let request = decider.request("decider", messages, &turn, ToolDefinitions::default());
    // Drop a slow stream within one capture interval, independent of the model timeout.
    let out = tokio::time::timeout(Duration::from_millis(500), request)
        .await
        .unwrap_or_else(|_| Err("advisory deadline exceeded".into()))
        .inspect_err(
            |e| tracing::warn!(target: "deskdive::decider", error = %e, "advice unavailable"),
        )
        .ok()?;
    accumulate_usage(usage, out.usage);
    let text = out.decoded.visible_text.trim();
    if text.is_empty() || !out.decoded.decode_errors.is_empty() || !out.decoded.proposals.is_empty()
    {
        tracing::warn!(target: "deskdive::decider", "discarding empty or non-text advice");
        return None;
    }
    if flow
        .owner
        .action_stale_reason(epoch, turn.cancel.is_cancelled())
        .is_some()
        || flow.owner.timeline.latest_observation()?.id != obs_id
    {
        return None;
    }
    let hint: String = text.chars().take(256).collect();
    Some(format!("[Non-authoritative advice for {revision}] {hint}"))
}

struct HttpTurn<'a> {
    projection: Option<&'a PromptProjection>,
    view: ObservationRef,
    cancel: &'a Cancel,
    draft_key: Option<DraftKey>,
    speculative: bool,
}

struct HttpRoute {
    backend: TurnBackend,
    codec: &'static Codec,
    model: String,
}

impl HttpRoute {
    fn new(cfg: &ResolvedConfig, route: &TurnRoute, cli: Option<CodecArg>) -> Result<Self, String> {
        let provider = cfg
            .providers
            .get(&route.provider)
            .ok_or_else(|| format!("missing resolved provider `{}`", route.provider))?;
        Ok(Self {
            backend: TurnBackend::from_resolved(provider, cfg.model_timeout_secs)?,
            codec: codec_for(cli, provider),
            model: route.model.clone(),
        })
    }

    async fn ask(
        &self,
        role: &str,
        messages: Vec<TurnMessage>,
        turn: &HttpTurn<'_>,
    ) -> Result<SingleTurnOutput, String> {
        self.request(role, messages, turn, self.codec.definitions())
            .await
    }

    async fn request(
        &self,
        role: &str,
        messages: Vec<TurnMessage>,
        turn: &HttpTurn<'_>,
        tools: ToolDefinitions,
    ) -> Result<SingleTurnOutput, String> {
        if turn.cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let request = TurnRequest {
            model: self.model.clone(),
            messages,
            projection: turn.projection.cloned(),
            tools,
            extra_body: None,
            draft_key: turn.draft_key,
            speculative: turn.speculative,
        };
        let started = Instant::now();
        let mut ttft_ms = None;
        let mut decoder = self.codec.decoder(turn.view.clone());
        let mut reasoning = String::new();
        let mut usage = TurnUsage::default();

        let mut stream: std::pin::Pin<
            Box<dyn TurnStream<Item = Result<TurnEvent, deskdive_core::ModelError>> + Send>,
        > = match &self.backend {
            TurnBackend::ChatCompletions(adapter) => {
                Box::pin(adapter.start(request, turn.cancel.clone()))
            }
            TurnBackend::Genai(adapter) => Box::pin(adapter.start(request, turn.cancel.clone())),
        };

        while let Some(item) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            let ev = item.map_err(|e| e.to_string())?;
            if ttft_ms.is_none() && !matches!(ev, TurnEvent::Usage(_) | TurnEvent::Finished { .. })
            {
                ttft_ms = Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
            }
            match ev {
                TurnEvent::ReasoningDelta(delta) => reasoning.push_str(&delta),
                TurnEvent::TextDelta(delta) => {
                    decoder.push_text_delta(&delta);
                }
                TurnEvent::ToolCallDelta {
                    index,
                    id,
                    name,
                    arguments_delta,
                } => {
                    decoder.push_tool_delta(
                        index,
                        id.as_deref(),
                        name.as_deref(),
                        &arguments_delta,
                    );
                }
                TurnEvent::ToolCallReady(tc) => decoder.confirm_tool_call(tc),
                TurnEvent::Usage(u) => usage = u,
                TurnEvent::Finished { .. } => break,
            }
        }

        let (decoded, raw_tool_calls) = decoder.finish_turn();
        if reasoning.is_empty() {
            reasoning.clone_from(&decoded.reasoning_text);
        }
        let duration_ms = Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));

        emit_model_activity(&ModelActivityEvent {
            role,
            audio_in_to_audio_out_ms: None,
            barge_in_to_silence_ms: None,
            position_source: PositionSource::Unknown,
            http_ttft_ms: ttft_ms,
            duration_ms,
            prompt_cache_hit_tokens: usage.prompt_cache_hit_tokens,
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            reconnects: 0,
        });

        Ok(SingleTurnOutput {
            decoded,
            reasoning,
            raw_tool_calls,
            usage,
        })
    }
}

struct SingleTurnOutput {
    decoded: deskdive_adapters::DecodedOutput,
    reasoning: String,
    raw_tool_calls: Vec<TurnToolCall>,
    usage: TurnUsage,
}

async fn apply_proposal_to_owner(
    ctx: &mut FlowCtx<'_>,
    proposal: deskdive_adapters::DecodedProposal,
    draft_key: Option<DraftKey>,
) -> Result<ToolResult, String> {
    ctx.holds.drain(ctx.owner);
    let call_id = proposal.call_id;
    let basis = ctx.owner.basis;
    let latest = ctx.owner.timeline.latest_observation();
    let active_window = latest.and_then(|o| o.active_window.clone());
    let expected_window = if matches!(&proposal.payload, DecodedPayload::Sequence(seq) if seq.foreground_pin)
        && ctx.desktop.input().is_some()
    {
        let Some(window) = active_window.clone() else {
            let reason =
                "missing foreground active_window evidence for guarded workflow".to_string();
            return Ok(ToolResult {
                call_id,
                effect_id: None,
                ok: false,
                summary: reason.clone(),
                disposition: Some(EffectDisposition::Rejected { reason }),
                observation: None,
            });
        };
        Some(window)
    } else {
        None
    };
    if let (Some(key), DecodedPayload::Action(action)) = (draft_key, &proposal.payload) {
        let stage_cmds = ctx.owner.handle(OwnerEvent::SpeculativeDraft {
            source: ctx.source,
            draft_key: key,
            action: action.clone(),
        });
        if !stage_cmds.is_empty() {
            return settle_owner_commands(ctx, call_id, stage_cmds, None).await;
        }
        if ctx
            .owner
            .action_stale_reason(key.epoch, ctx.session_cancel.is_cancelled())
            .is_some()
        {
            let reason = "speculative draft invalidated before promotion".to_string();
            return Ok(ToolResult {
                call_id,
                effect_id: None,
                ok: false,
                summary: reason.clone(),
                disposition: Some(EffectDisposition::Rejected { reason }),
                observation: None,
            });
        }
        let cmds = ctx.owner.handle(OwnerEvent::PromoteDraft {
            source: ctx.source,
            draft_key: key,
        });
        return settle_owner_commands(ctx, call_id, cmds, None).await;
    }
    let event = match &proposal.payload {
        DecodedPayload::Observe(query) => {
            let req = CaptureRequest {
                roi: query.roi,
                max_size: query.max_size,
                ..CaptureRequest::full(
                    query
                        .monitor_id
                        .clone()
                        .or_else(|| latest.map(|o| o.transform.monitor_id.clone())),
                    query.include_image,
                )
            };
            let (observation, disposition, summary) = match ctx.capture(req)? {
                CaptureOutcome::Ok(obs) => (Some(obs), None, "observation delivered".into()),
                CaptureOutcome::Unchanged { .. } => (
                    ctx.owner.timeline.latest_observation().cloned(),
                    None,
                    "observation unchanged".into(),
                ),
                CaptureOutcome::Failed { reason } => (
                    None,
                    Some(EffectDisposition::Rejected {
                        reason: reason.clone(),
                    }),
                    reason,
                ),
            };
            return Ok(ToolResult {
                call_id,
                effect_id: None,
                ok: observation.is_some(),
                summary,
                disposition,
                observation,
            });
        }
        DecodedPayload::Action(action) => OwnerEvent::SubmitAction {
            source: ctx.source,
            basis,
            request_id: None,
            scope: None,
            payload_digest: format!("{action:?}"),
            action: action.clone(),
            post_action: proposal.post_action,
            return_observation: proposal.return_observation,
            active_window,
            target_rect: None,
        },
        DecodedPayload::Sequence(sequence) => OwnerEvent::SubmitSequence {
            source: ctx.source,
            basis,
            request_id: None,
            scope: None,
            payload_digest: format!("{sequence:?}"),
            sequence: sequence.clone(),
            active_window,
        },
        DecodedPayload::Semantic(semantic) => OwnerEvent::SubmitSemantic {
            source: ctx.source,
            basis,
            request_id: None,
            scope: None,
            payload_digest: format!("{semantic:?}"),
            semantic: semantic.clone(),
            active_window,
        },
    };
    let cmds = ctx.owner.handle(event);
    let start = ctx.effects_out.len();
    let mut result = settle_owner_commands(ctx, call_id, cmds, expected_window.as_ref()).await?;
    if let Some(last) = ctx.effects_out[start..].last_mut() {
        match proposal.payload {
            DecodedPayload::Sequence(sequence) => {
                last.sequence = Some(sequence);
                if result.ok {
                    result.summary = "sequence settled".into();
                }
            }
            DecodedPayload::Semantic(semantic) => last.semantic = Some(semantic),
            _ => {}
        }
    }
    Ok(result)
}

async fn recv_takeover_or_pending(
    rx: &mut Option<TakeoverReceiver>,
) -> deskdive_core::TakeoverEvent {
    if let Some(rx) = rx {
        loop {
            match rx.recv().await {
                Ok(ev) => return ev,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    }
    std::future::pending().await
}

impl FlowCtx<'_> {
    fn takeover(&mut self, ev: deskdive_core::TakeoverEvent) -> Result<(), String> {
        self.session_cancel.cancel();
        let res = self.event(OwnerEvent::PhysicalTakeover {
            mono_us: ev.mono_us,
            source: ev.source,
        });
        self.hud_handle.clear();
        let desktop = self.desktop.clone();
        std::thread::Builder::new()
            .name("deskdive-cap-release".into())
            .spawn(move || desktop.release_resources())
            .ok();
        res
    }

    fn event(&mut self, event: OwnerEvent) -> Result<(), String> {
        let cmds = self.owner.handle(event);
        if cmds.contains(&OwnerCommand::EmergencyRelease) {
            let press = self.owner.active_press_effect();
            self.owner
                .settle_matched_emergency_release(press, self.holds.emergency_release());
        }
        record_owner_timeline_cmds(&cmds, self.memory, self.clock)
    }

    async fn send_proposals(
        &mut self,
        source: ProposalSource,
        proposals: Vec<deskdive_adapters::DecodedProposal>,
        feed: &deskdive_core::DuplexFeedSender,
    ) -> Result<(), String> {
        self.source = source;
        for proposal in proposals {
            if self.session_cancel.is_cancelled() {
                break;
            }
            let result = apply_proposal_to_owner(self, proposal, None).await?;
            if self.session_cancel.is_cancelled() {
                break;
            }
            let _ = feed.send(DuplexFeedItem::ToolResult(result)).await;
        }
        Ok(())
    }

    fn capture(&mut self, req: CaptureRequest) -> Result<CaptureOutcome, String> {
        let req = match self.desktop {
            Desktop::Live { .. } => with_frame_age_limit(req, self.clock.now_us()),
            Desktop::Imported(_) => req,
        };
        let outcome = record_capture(
            self.owner,
            self.memory,
            self.clock,
            self.desktop.capture(req),
        )?;
        if let CaptureOutcome::Ok(obs) = &outcome {
            self.has_observed_geometry = true;
            if self.desktop.input().is_some() {
                emit_frame(obs, f64::from(!obs.changed_tiles.is_empty()), None);
            }
        }
        Ok(outcome)
    }

    async fn render(
        &mut self,
        shapes: &[OverlayShape],
    ) -> Result<(InputOutcome, Option<u64>), String> {
        let view = self
            .owner
            .timeline
            .latest_observation()
            .filter(|_| self.has_observed_geometry || shapes.is_empty());
        let Some(obs) = view else {
            return Ok((
                InputOutcome::Uncertain {
                    reason: "no observed display geometry for overlay".into(),
                },
                None,
            ));
        };
        let receipt = tokio::select! {
            biased;
            ev = recv_takeover_or_pending(&mut self.takeover_rx) => {
                let start = Instant::now();
                self.takeover(ev)?;
                let elapsed = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
                return Ok((InputOutcome::CancelledBeforeSubmit, Some(elapsed)));
            }
            r = self.hud_handle.render_shapes_async(obs.transform.clone(), shapes.to_vec(), self.session_cancel) => r,
        };
        Ok((
            overlay_receipt_to_outcome(shapes.is_empty(), &receipt),
            None,
        ))
    }
}

async fn settle_owner_commands(
    ctx: &mut FlowCtx<'_>,
    call_id: String,
    cmds: Vec<OwnerCommand>,
    expected_window: Option<&ActiveWindowInfo>,
) -> Result<ToolResult, String> {
    let mut flow = OwnerFlow::plan(cmds, ctx.owner.basis.epoch, ctx.owner);
    let mut summary = "settled".to_string();
    while let Some(step) = flow.next() {
        let mut timings = (Some(0), None);
        let outcome = match step {
            ExecStep::Record(kind) => {
                record_owner_timeline_cmds(
                    &[OwnerCommand::RecordTimeline(kind)],
                    ctx.memory,
                    ctx.clock,
                )?;
                continue;
            }
            ExecStep::Capture(req) => {
                ctx.capture(req)?;
                continue;
            }
            ExecStep::Release(expected) => {
                ctx.owner
                    .settle_matched_emergency_release(expected, ctx.holds.emergency_release());
                continue;
            }
            ExecStep::Cancel | ExecStep::Halt => {
                ctx.session_cancel.cancel();
                ctx.desktop.release_resources();
                ctx.hud_handle.clear();
                continue;
            }
            ExecStep::Reject(reject) => {
                let reason = if ctx.native_wayland
                    && reject == deskdive_core::OwnerReject::UnsupportedForegroundPin
                {
                    "workflow foreground pinning is unsupported on native Wayland".into()
                } else {
                    reject.to_string()
                };
                summary.clone_from(&reason);
                flow.disposition = EffectDisposition::Rejected { reason };
                continue;
            }
            ExecStep::Preview(_) => {
                summary = "previewed (Plan/Guide mode, zero input injected)".into();
                None
            }
            _ if flow.stale(ctx.owner, ctx.session_cancel.is_cancelled()) => {
                Some(InputOutcome::CancelledBeforeSubmit)
            }
            ExecStep::Inject(ref cmd) => {
                timings.0 = ctx
                    .owner
                    .timeline
                    .latest_observation()
                    .map(|o| ctx.clock.now_us().saturating_sub(o.acquired.mono_us) / 1000);
                Some(if !ctx.has_observed_geometry {
                    InputOutcome::Rejected {
                        reason: "no observed display geometry; capture unavailable".into(),
                    }
                } else if cmd.foreground_pin
                    && ctx.desktop.input().is_some()
                    && !foreground_window_matches(ctx.desktop, expected_window).await
                {
                    InputOutcome::Rejected {
                        reason: "foreground window pin lost".into(),
                    }
                } else if ctx.session_cancel.is_cancelled() {
                    InputOutcome::CancelledBeforeSubmit
                } else {
                    ctx.holds.inject(cmd.clone(), || {})
                })
            }
            ExecStep::Semantic(ref action) => Some(tokio::task::block_in_place(|| {
                OwnerFlow::semantic_outcome(ctx.desktop, action)
            })),
            ExecStep::Overlay(ref shapes) => {
                let (result, latency) = ctx.render(shapes).await?;
                timings.1 = latency;
                Some(result)
            }
        };
        if let Some(outcome) = outcome {
            flow.settle(ctx.owner, &step, outcome, ctx.session_cancel.is_cancelled());
            ctx.holds.drain(ctx.owner);
        }
        if let ExecStep::Overlay(shapes) = &step {
            summary = match &flow.reason {
                Some(reason) => format!("overlay unverified ({} shapes): {reason}", shapes.len()),
                None => format!("rendered {} guidance overlay shapes", shapes.len()),
            };
        } else if let Some(reason) = &flow.reason {
            summary.clone_from(reason);
        }
        if let Some(id) = flow.effect_id {
            ctx.record_effect(id, flow.disposition.clone(), timings, step);
        }
    }
    Ok(ToolResult {
        call_id,
        effect_id: flow.effect_id,
        ok: flow.reason.is_none(),
        summary,
        disposition: Some(flow.disposition),
        observation: ctx.owner.timeline.latest_observation().cloned(),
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

async fn interrupt_duplex(
    audio: Option<&AudioPipelineController>,
    remote_truncate: bool,
    feed: &deskdive_core::DuplexFeedSender,
    shutdown: Option<(Option<Cancel>, &Cancel)>,
) -> Option<deskdive_core::PlaybackCursor> {
    let cursor = audio.map(|ctrl| {
        ctrl.halt_playback();
        ctrl.playback_cursor()
    });
    let audio_end_ms = cursor
        .filter(|p| remote_truncate && p.position_source != PositionSource::Unknown)
        .map(|p| p.played_ms);
    let send = |control| {
        tokio::time::timeout(
            Duration::from_millis(200),
            feed.send(DuplexFeedItem::Control(control)),
        )
    };
    if let Some((Some(cancel), _)) = &shutdown {
        cancel.cancel();
    }
    let _ = send(DuplexControl::Interrupt { audio_end_ms }).await;
    if let Some((_, duplex)) = shutdown {
        let _ = send(DuplexControl::Close).await;
        duplex.cancel();
    }
    cursor
}

async fn execute_duplex_session(ctx: SessionCtx<'_>) -> Result<RunReport, String> {
    let SessionCtx {
        resolved,
        decider,
        mut flow,
        cli_codec,
        ports,
        mut report,
        prompt,
        max_turns,
    } = ctx;
    let clock = flow.clock;
    let session_cancel = flow.session_cancel;
    let is_fixture_mode = ports.is_none();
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
    let codec = codec_for(cli_codec, duplex_provider);
    let initial_backend =
        DuplexBackend::from_resolved(duplex_provider, resolved.model_timeout_secs)?;
    let duplex_caps = initial_backend.capabilities();

    let audio_ctrl = ports
        .map(|p| open_audio(p, duplex_caps.audio_in_hz, duplex_caps.audio_out_hz))
        .transpose()?
        .flatten();
    let echo_cancellation = ports.map_or(EchoCancellation::Unavailable, |p| {
        p.audio.echo_cancellation()
    });
    let audio_devices_label = if is_fixture_mode {
        "headless-fixture"
    } else if audio_ctrl.is_some() {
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
        effective_routes: &report.topology,
        audio_devices: audio_devices_label,
        echo_cancellation,
        transport_type,
    });

    let (mut feed_tx, feed_rx) = DuplexFeed::channel(128);
    let (out_tx, mut out_rx) = DuplexOutput::channel(128);
    let mut duplex_cancel = Cancel::new();
    let mut duplex_task = tokio::spawn(initial_backend.run(feed_rx, out_tx, duplex_cancel.clone()));

    let mut sys_text = system_prompt(report.mode, report.locale.as_deref());
    if brain_route.is_some() {
        sys_text.push_str(
            " You are the fast Hybrid Duplex route; call `delegate_to_brain` when deep multi-step visual reasoning is needed.",
        );
    }

    let mut summary = format!("{sys_text}\nTask: {prompt}");
    if let Some(advice) =
        request_advisory_decider(decider.as_ref(), &flow, &prompt, &mut report.usage).await
    {
        summary.push('\n');
        summary.push_str(&advice);
    }
    if let Some(obs) = flow.owner.timeline.latest_observation().cloned() {
        let _ = feed_tx.send(DuplexFeedItem::Observation(obs)).await;
    }
    let initial_app = flow
        .owner
        .timeline
        .latest_observation()
        .and_then(|o| o.active_window.as_ref())
        .and_then(|w| w.app_id.clone());
    let _ = feed_tx
        .send(DuplexFeedItem::SemanticDiff {
            app_id: initial_app,
            summary,
            mono_us: clock.now_us(),
        })
        .await;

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
    let mut voice_stops = deskdive_core::VoiceStopLedger::default();
    let mut capture_rx: Option<tokio::sync::oneshot::Receiver<CaptureOutcome>> = None;
    let mut capture_backoff_until: Option<Instant> = None;

    loop {
        if duplex_finished && brain_rx.is_none() {
            break;
        }

        tokio::select! {
            biased;
            _ = session_cancel.cancelled() => {
                let press = flow.owner.active_press_effect();
                flow.owner.settle_matched_emergency_release(press, flow.holds.emergency_release());
                break;
            }
            ev = recv_takeover_or_pending(&mut flow.takeover_rx) => {
                let start = Instant::now();
                let source = ev.source;
                flow.takeover(ev)?;
                if telemetry_enabled() {
                    emit_effect(&EffectEvent {
                        proposal_source: ProposalSource::Cli,
                        effect_id: LogicalEffectId(0),
                        frame_to_action_ms: None,
                        takeover_latency_ms: Some(
                            u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
                        ),
                        disposition: &EffectDisposition::Rejected {
                            reason: format!("physical takeover via {source:?}"),
                        },
                    });
                }
                break;
            }
            _ = audio_tick.tick(), if audio_ctrl.is_some() => {
                if let Some(ctrl) = &audio_ctrl {
                    while let Some(chunk) = ctrl.try_recv_processed() {
                        if chunk.origin == AudioOrigin::Operator && chunk.vad_active {
                            last_operator_audio_at = Some(Instant::now());
                            first_audio_out_recorded = false;
                            if playback_active {
                                let barge_started = Instant::now();
                                playback_active = false;
                                let cursor = interrupt_duplex(Some(ctrl), duplex_caps.remote_truncate, &feed_tx, None)
                                    .await.expect("active playback has a cursor");
                                let silence_ms = u64::try_from(barge_started.elapsed().as_millis())
                                    .unwrap_or(u64::MAX);
                                flow.event(OwnerEvent::PlaybackUpdated(PlaybackFact {
                                    item_id: cursor.item_id,
                                    span: TimeSpan::instant(chunk.mono_us),
                                    played_ms: cursor.played_ms,
                                    confidence: cursor.position_source,
                                    interrupted: true,
                                    aligned_text: None,
                                }))?;
                                emit_model_activity(&ModelActivityEvent {
                                    role: "duplex",
                                    audio_in_to_audio_out_ms: None,
                                    barge_in_to_silence_ms: Some(silence_ms),
                                    position_source: cursor.position_source,
                                    http_ttft_ms: None,
                                    duration_ms: None,
                                    prompt_cache_hit_tokens: None,
                                    input_tokens: None,
                                    output_tokens: None,
                                    reconnects,
                                });
                            }
                            flow.event(OwnerEvent::AudioDetected {
                                origin: chunk.origin,
                                text: None,
                                mono_us: chunk.mono_us,
                            })?;
                        } else if chunk.origin == AudioOrigin::World {
                            flow.event(OwnerEvent::AudioDetected {
                                origin: AudioOrigin::World,
                                text: None,
                                mono_us: chunk.mono_us,
                            })?;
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
                            accumulate_usage(&mut report.usage, brain_out.usage);
                            if !brain_out.decoded.visible_text.is_empty() {
                                report.text = brain_out.decoded.visible_text.clone();
                            }
                            if !brain_out.reasoning.is_empty() {
                                if !report.reasoning.is_empty() {
                                    report.reasoning.push('\n');
                                }
                                report.reasoning.push_str(&brain_out.reasoning);
                            }
                            flow.send_proposals(ProposalSource::Brain, brain_out.decoded.proposals, &feed_tx).await?;
                            if session_cancel.is_cancelled() {
                                break;
                            }
                            flow.event(OwnerEvent::BrainTaskFinished { task_id })?;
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
                            flow.event(OwnerEvent::BrainTaskFinished { task_id })?;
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
                                    duration_ms: None,
                                    prompt_cache_hit_tokens: None,
                                    input_tokens: None,
                                    output_tokens: None,
                                    reconnects,
                                });
                            }
                        }
                    }
                    Some(DuplexOutputEvent::TextDelta { text, .. }) => {
                        report.text.push_str(&text);
                    }
                    Some(DuplexOutputEvent::ReasoningDelta { text, .. }) => {
                        if !report.reasoning.is_empty() && !report.reasoning.ends_with('\n') {
                            report.reasoning.push('\n');
                        }
                        report.reasoning.push_str(&text);
                    }
                    Some(DuplexOutputEvent::Transcript { origin, text, is_final }) => {
                        let mono_us = clock.now_us();
                        flow.event(OwnerEvent::AudioDetected {
                            origin,
                            text: Some(text.clone()),
                            mono_us,
                        })?;
                        if is_final {
                            if deskdive_core::is_voice_stop(&text) {
                                // A remote transcript cannot attest to a local operator audio span.
                                if voice_stops.consume(
                                    origin, false, (0, mono_us, mono_us.saturating_add(1)), &text,
                                ) {
                                    flow.event(OwnerEvent::VoiceStopRequested { origin, mono_us })?;
                                    if let Some(ctrl) = &audio_ctrl {
                                        ctrl.halt_playback();
                                    }
                                    if let Some(cancel) = brain_cancel.take() {
                                        cancel.cancel();
                                    }
                                    playback_active = false;
                                    let _ = feed_tx.send(DuplexFeedItem::Control(DuplexControl::Close)).await;
                                    closing_sent = true;
                                }
                            } else if origin == AudioOrigin::Reply {
                                report.speech.push_str(&text);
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
                            && let Some(br) = brain_route
                        {
                            if brain_rx.is_some() || flow.owner.active_brain_task.is_some() {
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
                            flow.event(OwnerEvent::DelegateToBrain { task_id })?;

                            let obs = flow.owner.timeline.latest_observation().ok_or("missing observation for Hybrid brain task")?;
                            let task = format!("Hybrid Duplex delegated task:\nUser goal: {prompt}\nDelegation args: {arguments_json}");
                            let history = vec![user_message(task, obs)];
                            let view = obs.as_ref();
                            let brain = HttpRoute::new(resolved, br, cli_codec)?;
                            let b_cancel = Cancel::new();
                            let cancel = b_cancel.clone();
                            let (tx_done, rx_done) = tokio::sync::oneshot::channel();
                            tokio::spawn(async move {
                                let turn = HttpTurn { projection: None, view, cancel: &cancel, draft_key: None, speculative: false };
                                let res = brain.ask("brain", history, &turn).await;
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

                        let obs_ref = flow.owner
                            .timeline
                            .latest_observation()
                            .map(Observation::as_ref)
                            .ok_or_else(|| "missing observation in timeline".to_string())?;
                        let mut decoder = codec.decoder(obs_ref);
                        decoder.push_tool_delta(0, Some(&call_id), Some(&name), &arguments_json);
                        match decoder.finish() {
                            Ok(decoded) if !decoded.proposals.is_empty() => {
                                flow.send_proposals(ProposalSource::Duplex, decoded.proposals, &feed_tx).await?;
                                if session_cancel.is_cancelled() {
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
                        report.turns_executed += 1;
                        flow.event(OwnerEvent::ResponseAnswered {
                            turn_id: report.turns_executed as u64,
                            pure_reply: !turn_had_tool_call,
                        })?;
                        let pos_src = audio_ctrl
                            .as_ref()
                            .map_or(PositionSource::Unknown, |c| c.playback_cursor().position_source);
                        emit_model_activity(&ModelActivityEvent {
                            role: "duplex",
                            audio_in_to_audio_out_ms: None,
                            barge_in_to_silence_ms: None,
                            position_source: pos_src,
                            http_ttft_ms: None,
                            duration_ms: None,
                            prompt_cache_hit_tokens: None,
                            input_tokens: None,
                            output_tokens: None,
                            reconnects,
                        });
                        let should_close = !closing_sent
                            && (report.turns_executed >= max_turns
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
                            && report.turns_executed == 0
                            && reconnects == 0
                            && !is_fixture_mode =>
                    {
                        // Recoverable connection drop during live non-fixture session: reconnect once,
                        // falling back cleanly from missing resumption handle to handoff digest.
                        let _ = msg;
                        // Drain queued resumption updates before reconnecting so a fast drop keeps the latest handle.
                        while let Ok(Some(ev)) =
                            tokio::time::timeout(Duration::ZERO, out_rx.recv()).await
                        {
                            if let DuplexOutputEvent::SessionResumptionUpdate { handle } = ev {
                                resumption_handle = handle;
                            }
                        }
                        reconnects += 1;
                        let (new_feed_tx, new_feed_rx) = DuplexFeed::channel(128);
                        let (new_out_tx, new_out_rx) = DuplexOutput::channel(128);
                        feed_tx = new_feed_tx;
                        out_rx = new_out_rx;
                        duplex_cancel = Cancel::new();
                        let re_backend =
                            DuplexBackend::from_resolved(duplex_provider, resolved.model_timeout_secs)?
                                .with_resumption_handle(resumption_handle.clone());
                        let use_digest =
                            resumption_handle.is_none() || !re_backend.supports_native_resumption();
                        duplex_task = tokio::spawn(re_backend.run(new_feed_rx, new_out_tx, duplex_cancel.clone()));
                        duplex_finished = false;
                        out_closed = false;
                        if use_digest {
                            let digest = build_duplex_handoff_digest(flow.owner, flow.memory, &prompt);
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
                        flow.has_observed_geometry = true;
                        capture_backoff_until = None;
                        // Continuous streaming frames never bump observation_gen.
                        if let CaptureOutcome::Ok(delivered) = record_capture(flow.owner, flow.memory, clock, CaptureOutcome::Ok(obs))? {
                            emit_frame(&delivered, if delivered.changed_tiles.is_empty() { 0.0 } else { 1.0 }, audio_ctrl.as_deref());
                            let _ = feed_tx.send(DuplexFeedItem::Observation(delivered)).await;
                        }
                    }
                    _ => {
                        capture_backoff_until = Some(Instant::now() + Duration::from_secs(5));
                    }
                }
            }
            _ = capture_tick.tick(), if !is_fixture_mode && capture_rx.is_none() => {
                if capture_backoff_until.is_none_or(|until| Instant::now() >= until) {
                    let perception = flow.desktop.clone();
                    let cap_req = with_frame_age_limit(CaptureRequest::current(report.hud.monitor.clone()), clock.now_us());
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    tokio::task::spawn_blocking(move || {
                        let _ = tx.send(perception.capture(cap_req));
                    });
                    capture_rx = Some(rx);
                }
            }
        }
    }

    if session_cancel.is_cancelled() {
        interrupt_duplex(
            audio_ctrl.as_deref(),
            duplex_caps.remote_truncate,
            &feed_tx,
            Some((brain_cancel.take(), &duplex_cancel)),
        )
        .await;
    } else {
        duplex_cancel.cancel();
        if let Some(bc) = brain_cancel {
            bc.cancel();
        }
    }

    report.effects = flow.effects_out;
    Ok(report)
}

fn open_audio(
    ports: &PlatformPorts,
    mic_rate_hz: u32,
    speaker_rate_hz: u32,
) -> Result<Option<Arc<AudioPipelineController>>, String> {
    match ports.audio.open_duplex(AudioConfig {
        mic_rate_hz,
        speaker_rate_hz,
        channels: 1,
        enable_world_loopback: true,
    }) {
        Ok(_) => Ok(ports.audio_controller()),
        Err(e)
            if cfg!(target_os = "linux")
                && std::env::var_os("DESKDIVE_WORLD_AUDIO_SOURCE").is_some() =>
        {
            Err(e.to_string())
        }
        Err(e) => {
            tracing::warn!(target:"deskdive::audio", error = %e, "live audio unavailable");
            Ok(None)
        }
    }
}

async fn poll_world_transcript(
    ctrl: &AudioPipelineController,
    buf: &mut Vec<i16>,
    sp: &ResolvedProvider,
    model: &str,
    flow: &mut FlowCtx<'_>,
    messages: &mut [TurnMessage],
) -> Result<(), String> {
    while let Some(c) = ctrl.try_recv_processed() {
        if c.origin == AudioOrigin::World {
            buf.extend_from_slice(&c.pcm16);
        }
    }
    if buf.len() > 48_000 {
        buf.drain(..buf.len() - 48_000);
    }
    if buf.len() < 6_400 {
        return Ok(());
    }
    let rms = (buf
        .iter()
        .map(|&s| (f64::from(s) / 32768.0).powi(2))
        .sum::<f64>()
        / buf.len() as f64)
        .sqrt();
    if rms < 0.003 {
        buf.clear();
        return Ok(());
    }
    let pcm = std::mem::take(buf);
    match transcribe_pcm16_wav(
        &sp.endpoint,
        model,
        sp.api_key.as_ref(),
        &sp.headers,
        &pcm,
        16_000,
        Duration::from_secs(5),
    )
    .await
    {
        Ok(text) if !text.is_empty() => {
            flow.event(OwnerEvent::AudioDetected {
                origin: AudioOrigin::World,
                text: Some(text.clone()),
                mono_us: flow.clock.now_us(),
            })?;
            if messages.len() > 1
                && let Some(last) = messages.last_mut()
                && matches!(last.role, TurnRole::Tool | TurnRole::User)
            {
                last.content.push(TurnContent::Text(format!(
                    "[World audio transcript]: {text}"
                )));
            }
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(target: "deskdive::audio", error = %e, "world audio STT failed"),
    }
    Ok(())
}

fn fold_http_messages(
    messages: &mut Vec<TurnMessage>,
    owner: &Owner,
    memory: &mut Memory,
    resolved: &ResolvedConfig,
    prompt: &str,
    effects: &[SettledEffectReport],
) {
    let long_history = messages.len() > resolved.context_fold_trigger;
    let images: Vec<_> = messages
        .iter_mut()
        .skip(1)
        .filter(|m| m.content.iter().any(|c| matches!(c, TurnContent::Image(_))))
        .collect();
    if images.len() >= resolved.image_fold_trigger || long_history {
        for msg in images.into_iter().rev().skip(resolved.image_keep_recent) {
            msg.content.retain(|c| !matches!(c, TurnContent::Image(_)));
            if msg.content.is_empty() {
                msg.content
                    .push(TurnContent::Text("[earlier screenshot omitted]".into()));
            }
        }
    }
    let roles: Vec<_> = messages.iter().map(|m| m.role).collect();
    if let Some(split) = deskdive_core::fold_split_index(
        &roles,
        resolved.context_fold_trigger,
        resolved.context_retain_tail,
    ) {
        let obs_id = owner.timeline.latest_observation().map_or(0, |o| o.id);
        let recent = effects
            .iter()
            .rev()
            .take(5)
            .rev()
            .map(|e| format!("#{} {} {:?}", e.effect_id, e.kind, e.disposition))
            .collect::<Vec<_>>()
            .join("; ");
        let digest = format!(
            "[Context digest: task=\"{prompt}\"; latest_observation_id={obs_id}; settled_effects={}; recent={recent}]",
            effects.len()
        );
        memory.warm.set_handoff_digest(Some(digest.clone()));
        let roles = deskdive_core::fold_splice_roles(messages[0].role, messages[split].role);
        let replacement = roles
            .iter()
            .zip([digest, "Continue from the latest observation.".into()])
            .map(|(&role, text)| message(role, text));
        messages.splice(1..split, replacement);
    }
}

fn build_duplex_handoff_digest(owner: &Owner, memory: &mut Memory, prompt: &str) -> String {
    let obs_id = owner.timeline.latest_observation().map_or(0, |o| o.id);
    let last_eff = owner
        .timeline
        .blackboard
        .last_effect
        .as_ref()
        .map(|d| format!("{d:?}"))
        .unwrap_or_else(|| "none".to_string());
    let digest = format!(
        "Session resumed via handoff digest (no resume handle). Task: {prompt}. Latest observation_id={obs_id}, last_effect={last_eff}."
    );
    memory.warm.set_handoff_digest(Some(digest.clone()));
    digest
}

pub(crate) fn current_wall_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
