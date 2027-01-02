//! Six-tool Stdio MCP server with full parity:
//! `desktop_observe`, `desktop_act`, `overlay_annotate`, `session_status`,
//! `session_resume`, and `session_stop`.
//!
//! Operational logs stay strictly on `stderr`; held input releases independently
//! of `stdout`; shutdown completes within a bounded timeout even when `stdin` stays
//! open or `stdout` stalls.

use crate::action_wire::{
    ParsedActPayload, WireDecodeError, checked_object, decode_coordinates, decode_options,
    decode_overlay_shape, decode_payload, decode_pixel_rect, node_bounds_to_point_and_rect,
};
use crate::memory::sha256_bytes;
use crate::tool_codec::encode_base64;
use crate::{Desktop, ExecStep, HoldExpiry, OwnerFlow, capture_for_owner};
use deskdive_core::{
    Action, ActionEnvelope, ActionSequence, ActiveWindowInfo, CaptureOutcome, CaptureRequest,
    CoordinateSpace, DesktopInput, DesktopPerception, EffectDisposition, InputCommand,
    InputOutcome, LogicalEffectId, MAX_BLOCK_STEPS, MAX_RENEWABLE_HOLD_MS, MAX_WORKFLOW_BYTES,
    MAX_WORKFLOW_CHECKPOINTS, MAX_WORKFLOW_CHORD_KEYS, MAX_WORKFLOW_CLICK_COUNT,
    MAX_WORKFLOW_IMAGES, MAX_WORKFLOW_JPEG_BYTES, MAX_WORKFLOW_STEPS, MAX_WORKFLOW_TEXT_SCALARS,
    MAX_WORKFLOW_WAIT_MS, NormalizedRect, Observation, ObservationRef, OverlayShape, Owner,
    OwnerCommand, OwnerEvent, OwnerReject, PixelRect, PostActionMode, ReleaseOutcome, RequestId,
    RequestScope, RequestState, SemanticsRequest, SessionClock, SessionPhase, Target,
    ViewportTransform,
};
use rmcp::handler::server::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{RequestContext, RoleServer, ServiceExt};
use rmcp::{ErrorData, transport::io::stdio_pipes};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::watch;

const MAX_WAIT_MS: u64 = 10_000;
const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);
const MCP_TOOL_NAMES: [&str; 6] = [
    "desktop_observe",
    "desktop_act",
    "overlay_annotate",
    "session_status",
    "session_resume",
    "session_stop",
];

/// Returns an MCP stdio client configuration JSON matching `deskdive mcp --print-config`.
pub fn print_mcp_config_json(executable_path: &str) -> Value {
    json!({
        "mcpServers": {
            "deskdive": {
                "command": executable_path,
                "args": ["mcp"]
            }
        }
    })
}

/// Result returned by [`OverlayCallback`] describing actual surface presentation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OverlayRenderReceipt {
    pub presented: bool,
    pub error: Option<String>,
}

/// Callback invoked when `overlay_annotate` renders or clears shapes.
pub type OverlayCallback =
    Arc<dyn Fn(ViewportTransform, Vec<OverlayShape>) -> OverlayRenderReceipt + Send + Sync>;
/// Callback invoked when `session_stop` flushes audio output.
pub type HaltAudioCallback = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Debug)]
struct SentView {
    observation: Observation,
    expired_node_ids: Vec<u64>,
    cropped: bool,
    view_correlation: Option<String>,
}

#[derive(Clone, Debug)]
struct SemanticSelection {
    view_correlation: Option<String>,
    sampled_mono_us: u64,
    observation_id: Option<u64>,
    scene_revision: Option<u64>,
    nodes: HashMap<u64, Option<PixelRect>>,
}

struct ActiveActionGuard<'a>(&'a McpRuntimeContext);

impl<'a> ActiveActionGuard<'a> {
    fn new(ctx: &'a McpRuntimeContext, owner: &Owner) -> Self {
        ctx.active_actions.fetch_add(1, Ordering::AcqRel);
        ctx.sync_takeover_armed_locked(owner);
        Self(ctx)
    }
}

impl Drop for ActiveActionGuard<'_> {
    fn drop(&mut self) {
        self.0.active_actions.fetch_sub(1, Ordering::AcqRel);
        if let Ok(owner) = self.0.owner.lock() {
            self.0.sync_takeover_armed_locked(&owner);
        }
    }
}

struct CounterGuard<'a>(&'a AtomicUsize);

impl Drop for CounterGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Shared runtime state backing the 6-tool Stdio MCP server.
pub struct McpRuntimeContext {
    pub instance_id: String,
    pub session_id: String,
    pub owner: Arc<Mutex<Owner>>,
    pub clock: SessionClock,
    pub desktop: Desktop,
    holds: Arc<HoldExpiry>,
    pub on_overlay: OverlayCallback,
    pub on_halt_audio: HaltAudioCallback,
    pub attach_only: bool,
    pub native_wayland: bool,
    last_view: Mutex<Option<SentView>>,
    semantic_selection: Mutex<Option<SemanticSelection>>,
    pending_commands: Mutex<VecDeque<Value>>,
    stop_tx: watch::Sender<bool>,
    stopped: AtomicBool,
    epoch_notify: tokio::sync::Notify,
    seq_counter: AtomicU64,
    active_actions: AtomicUsize,
    releases_in_flight: AtomicUsize,
}

impl McpRuntimeContext {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        owner: Owner,
        clock: SessionClock,
        input: Arc<dyn DesktopInput>,
        perception: Arc<dyn DesktopPerception>,
        on_overlay: OverlayCallback,
        on_halt_audio: HaltAudioCallback,
        fixture_observation: Option<Observation>,
        attach_only: bool,
    ) -> Arc<Self> {
        let desktop = match fixture_observation {
            Some(obs) => Desktop::Imported(Arc::new(obs)),
            None => Desktop::Live { input, perception },
        };
        Self::from_desktop(
            owner,
            clock,
            desktop,
            on_overlay,
            on_halt_audio,
            attach_only,
        )
    }

    pub fn from_desktop(
        mut owner: Owner,
        clock: SessionClock,
        desktop: Desktop,
        on_overlay: OverlayCallback,
        on_halt_audio: HaltAudioCallback,
        attach_only: bool,
    ) -> Arc<Self> {
        if let Desktop::Imported(obs) = &desktop {
            capture_for_owner(&mut owner, CaptureOutcome::Ok((**obs).clone()));
        }
        let now_us = clock.now_us();
        let initial_view = owner
            .timeline
            .latest_observation
            .clone()
            .map(|obs| SentView {
                cropped: is_cropped_obs(&obs),
                view_correlation: None,
                observation: obs,
                expired_node_ids: Vec::new(),
            });
        let (stop_tx, _) = watch::channel(false);
        if let Some(input) = desktop.input() {
            input.set_takeover_armed(false);
        }
        Arc::new(Self {
            instance_id: format!("pid-{}", std::process::id()),
            session_id: format!(
                "mcp-{}-{}-{now_us}",
                std::process::id(),
                clock.origin_wall_ms()
            ),
            owner: Arc::new(Mutex::new(owner)),
            clock,
            holds: Arc::new(HoldExpiry::new(desktop.input().cloned())),
            desktop,
            on_overlay,
            on_halt_audio,
            attach_only,
            native_wayland: false,
            last_view: Mutex::new(initial_view),
            semantic_selection: Mutex::new(None),
            pending_commands: Mutex::new(VecDeque::new()),
            stop_tx,
            stopped: AtomicBool::new(false),
            epoch_notify: tokio::sync::Notify::new(),
            seq_counter: AtomicU64::new(1),
            active_actions: AtomicUsize::new(0),
            releases_in_flight: AtomicUsize::new(0),
        })
    }

    pub fn subscribe_stop(&self) -> watch::Receiver<bool> {
        self.stop_tx.subscribe()
    }

    fn lock_owner(&self) -> Result<MutexGuard<'_, Owner>, ErrorData> {
        self.owner
            .lock()
            .map_err(|_| ErrorData::internal_error("owner mutex poisoned", None))
    }

    fn lock_owner_ipc(&self) -> Result<MutexGuard<'_, Owner>, String> {
        self.owner
            .lock()
            .map_err(|_| "owner mutex poisoned".to_string())
    }

    fn lock_view(&self) -> Result<MutexGuard<'_, Option<SentView>>, ErrorData> {
        self.last_view
            .lock()
            .map_err(|_| ErrorData::internal_error("view mutex poisoned", None))
    }

    fn lock_semantic_selection(
        &self,
    ) -> Result<MutexGuard<'_, Option<SemanticSelection>>, ErrorData> {
        self.semantic_selection
            .lock()
            .map_err(|_| ErrorData::internal_error("semantic mutex poisoned", None))
    }

    fn update_view(
        &self,
        obs: &Observation,
        correlation: Option<String>,
        automatic: bool,
    ) -> Result<(), ErrorData> {
        // A post-action capture invalidates all coordinates. Keep only IDs for
        // diagnosing refused follow-ups, never for dispatch.
        let expired_node_ids = self
            .lock_semantic_selection()?
            .take()
            .filter(|_| automatic)
            .map(|s| s.nodes.into_keys().collect())
            .unwrap_or_default();
        *self.lock_view()? = Some(SentView {
            observation: obs.clone(),
            expired_node_ids,
            cropped: is_cropped_obs(obs),
            view_correlation: correlation,
        });
        Ok(())
    }

    fn is_takeover_armed_locked(&self, owner: &Owner) -> bool {
        owner
            .action_stale_reason(owner.basis.epoch, self.stopped.load(Ordering::Acquire))
            .is_none()
            && (self.active_actions.load(Ordering::Acquire) > 0
                || owner.press_edge != deskdive_core::PressEdgeState::Clear)
    }

    pub fn is_takeover_armed(&self) -> bool {
        self.owner
            .lock()
            .is_ok_and(|o| self.is_takeover_armed_locked(&o))
    }

    fn sync_takeover_armed_locked(&self, owner: &Owner) {
        if let Some(input) = self.desktop.input() {
            input.set_takeover_armed(self.is_takeover_armed_locked(owner));
        }
    }

    pub fn request_rearm_from_local_ipc(&self) -> Result<String, String> {
        let mut owner = self.lock_owner_ipc()?;
        if self.releases_in_flight.load(Ordering::Acquire) > 0 {
            return Err("fenced: emergency release still in progress".to_string());
        }
        let cmds = owner.handle(OwnerEvent::RearmAuthority);
        self.sync_takeover_armed_locked(&owner);
        for cmd in cmds {
            if let OwnerCommand::RejectProposal { reject, .. } = cmd {
                return Err(reject.to_string());
            }
        }
        Ok("session resumed".to_string())
    }

    fn finish_fence_and_release(&self, event: OwnerEvent, stop_stdio: bool) -> ReleaseOutcome {
        if stop_stdio {
            self.stopped.store(true, Ordering::Release);
        }
        self.releases_in_flight.fetch_add(1, Ordering::AcqRel);
        let _rel_guard = CounterGuard(&self.releases_in_flight);
        let plan = self.owner.lock().ok().map(|mut owner| {
            let cmds = owner.handle(event);
            self.sync_takeover_armed_locked(&owner);
            OwnerFlow::plan(cmds, owner.basis.epoch, &owner)
        });
        // Fence and close both require release even if the Owner lock was poisoned.
        let mut expected = None;
        for step in plan.into_iter().flatten() {
            match step {
                ExecStep::Release(press) => expected = press,
                ExecStep::Record(_) | ExecStep::Cancel | ExecStep::Halt => {}
                _ => tracing::error!("unexpected work after the session was fenced"),
            }
        }
        self.epoch_notify.notify_waiters();
        let release = self.holds.emergency_release();
        (self.on_halt_audio)();
        if let Ok(mut owner) = self.owner.lock() {
            owner.settle_matched_emergency_release(expected, release.clone());
            self.sync_takeover_armed_locked(&owner);
        }
        if stop_stdio {
            let _ = self.stop_tx.send(true);
        }
        let perception = self.desktop.clone();
        std::thread::Builder::new()
            .name("deskdive-cap-release".into())
            .spawn(move || perception.release_resources())
            .ok();
        release
    }

    pub fn request_pause_from_takeover(
        &self,
        mono_us: u64,
        source: deskdive_core::TakeoverSource,
    ) -> ReleaseOutcome {
        self.finish_fence_and_release(OwnerEvent::PhysicalTakeover { mono_us, source }, false)
    }

    pub fn request_stop_externally(&self) -> ReleaseOutcome {
        self.finish_fence_and_release(OwnerEvent::CloseSession, true)
    }

    pub fn queue_hud_command(&self, cmd: Value) {
        if let Ok(mut q) = self.pending_commands.lock() {
            q.push_back(cmd);
        }
    }

    fn current_owner(&self, epoch: u64) -> Result<MutexGuard<'_, Owner>, ErrorData> {
        let owner = self.lock_owner()?;
        if let Some(reason) = owner.action_stale_reason(epoch, self.stopped.load(Ordering::Acquire))
        {
            return Err(ErrorData::invalid_params(reason, None));
        }
        Ok(owner)
    }

    async fn capture(&self, req: CaptureRequest) -> CaptureOutcome {
        let desktop = self.desktop.clone();
        tokio::task::spawn_blocking(move || desktop.capture(req))
            .await
            .unwrap_or_else(|e| CaptureOutcome::Failed {
                reason: format!("capture task failed: {e}"),
            })
    }

    async fn compensate(&self, press: Option<LogicalEffectId>) -> Result<(), ErrorData> {
        self.releases_in_flight.fetch_add(1, Ordering::AcqRel);
        let _guard = CounterGuard(&self.releases_in_flight);
        if self.lock_owner()?.active_press_effect() == press {
            let holds = self.holds.clone();
            let release = tokio::task::spawn_blocking(move || holds.emergency_release())
                .await
                .unwrap_or_else(|e| ReleaseOutcome::join_failed("compensating release", e));
            let mut owner = self.lock_owner()?;
            owner.settle_matched_emergency_release(press, release);
            self.sync_takeover_armed_locked(&owner);
        }
        Ok(())
    }

    fn immediate_reply(&self, cmds: &[OwnerCommand]) -> Option<CallToolResult> {
        match cmds {
            [
                OwnerCommand::RejectProposal {
                    reject, request_id, ..
                },
            ] => {
                let status = match reject {
                    OwnerReject::IdempotencyConflict(_) => "idempotency_conflict",
                    OwnerReject::UnsupportedForegroundPin if self.native_wayland => {
                        "unsupported_wayland"
                    }
                    OwnerReject::UnsupportedForegroundPin => "unsupported_foreground_pin",
                    OwnerReject::StaleSession => "stale_session",
                    OwnerReject::BoundaryBlocked(_) => "boundary_blocked",
                    OwnerReject::PausedSession
                    | OwnerReject::ClosedSession
                    | OwnerReject::Fenced => "blocked",
                    _ => "rejected",
                };
                Some(err_json(json!({
                    "status": status,
                    "request_id": request_id.map(|r| r.0.to_string()),
                    "reason": reject.to_string(),
                    "native_wayland": self.native_wayland,
                })))
            }
            [OwnerCommand::SettleRequest { request_id, state }] => {
                let mut data = json!({
                    "request_id": request_id.0.to_string(),
                    "replayed": true,
                    "utility": 0,
                    "state": state,
                });
                if let RequestState::Settled {
                    disposition: EffectDisposition::Planned,
                    ..
                } = state
                {
                    data["status"] = json!("planned");
                }
                Some(ok_json(data))
            }
            _ => None,
        }
    }

    fn request_scope(&self) -> RequestScope {
        RequestScope {
            instance_id: self.instance_id.clone(),
            session_id: self.session_id.clone(),
            client_id: if self.attach_only {
                "mcp-attach".to_string()
            } else {
                "mcp".to_string()
            },
            // Stdio has one session scope. Takeover changes authority, never the request key.
            turn_id: 0,
        }
    }

    fn next_envelope(&self, owner: &Owner) -> Value {
        let seq = self.seq_counter.fetch_add(1, Ordering::Relaxed);
        let obs_id = owner.timeline.latest_observation.as_ref().map(|o| o.id);
        let scene_rev = owner
            .timeline
            .latest_observation
            .as_ref()
            .map_or(1, |o| o.scene_revision);
        json!({
            "session_id": self.session_id,
            "generation_id": owner.basis.observation_gen,
            "seq": seq,
            "command_id": format!("mcp-{seq}"),
            "observation_id": obs_id,
            "scene_revision": scene_rev,
        })
    }
}

/// Disposable `rmcp` server handler exposing the exact 6 DeskDive desktop tools.
#[derive(Clone)]
pub struct DeskDiveMcpServer {
    ctx: Arc<McpRuntimeContext>,
}

impl DeskDiveMcpServer {
    pub fn new(ctx: Arc<McpRuntimeContext>) -> Self {
        Self { ctx }
    }
    pub async fn dispatch_tool_call(
        &self,
        name: &str,
        args: Value,
    ) -> Result<CallToolResult, ErrorData> {
        if !MCP_TOOL_NAMES.contains(&name) {
            return Err(ErrorData::invalid_params(
                format!("unknown tool `{name}`"),
                None,
            ));
        }
        match name {
            "desktop_observe" => handle_observe(&self.ctx, args).await,
            "desktop_act" => handle_act(&self.ctx, args, false).await,
            "overlay_annotate" => handle_act(&self.ctx, args, true).await,
            "session_status" => handle_status(&self.ctx, args).await,
            "session_resume" => handle_resume(&self.ctx, args).await,
            "session_stop" => handle_stop(&self.ctx, args).await,
            _ => Err(ErrorData::invalid_params("unknown tool", None)),
        }
    }
}

impl ServerHandler for DeskDiveMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("deskdive", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "DeskDive six-tool desktop control MCP server (`desktop_observe`, `desktop_act`, `overlay_annotate`, `session_status`, `session_resume`, `session_stop`).",
            )
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> + Send + '_ {
        std::future::ready(Ok(ListToolsResult::with_all_items(build_six_tools())))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        build_six_tools().into_iter().find(|t| t.name == name)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = Value::Object(request.arguments.unwrap_or_default());
        let res = self.dispatch_tool_call(request.name.as_ref(), args).await?;
        Ok(CallToolResponse::from(res))
    }
}

/// Runs the six-tool Stdio MCP server until EOF, `session_stop`, external IPC stop,
/// or cancellation signal, releasing held desktop input independently of `stdout`
/// and enforcing a bounded close timeout (`rmcp` `P0` trap mitigation).
pub async fn serve_stdio_mcp(
    ctx: Arc<McpRuntimeContext>,
    external_cancel: tokio::sync::watch::Receiver<bool>,
) -> Result<(), String> {
    let server = DeskDiveMcpServer::new(Arc::clone(&ctx));
    let mut cancel_rx = external_cancel;
    let mut stop_rx = ctx.subscribe_stop();
    let transport = stdio_pipes();

    let running = tokio::select! {
        biased;
        _ = wait_watch_true(&mut stop_rx) => {
            return Ok(());
        }
        _ = wait_watch_true(&mut cancel_rx) => {
            let _ = ctx.request_stop_externally();
            return Ok(());
        }
        res = server.serve(transport) => {
            match res {
                Ok(svc) => svc,
                Err(err) => {
                    let _ = ctx.request_stop_externally();
                    return Err(format!("MCP stdio initialization failed: {err}"));
                }
            }
        }
    };

    let ct = running.cancellation_token();
    let (done_tx, mut done_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = running.waiting().await;
        let _ = done_tx.send(());
    });

    tokio::select! {
        biased;
        _ = wait_watch_true(&mut stop_rx) => {
            // stop_tx is published only after the matched release completes.
            tokio::time::sleep(Duration::from_millis(25)).await;
            ct.cancel();
            let _ = tokio::time::timeout(DEFAULT_SHUTDOWN_TIMEOUT, &mut done_rx).await;
        }
        _ = wait_watch_true(&mut cancel_rx) => {
            let _ = ctx.request_stop_externally();
            ct.cancel();
            let _ = tokio::time::timeout(DEFAULT_SHUTDOWN_TIMEOUT, &mut done_rx).await;
        }
        _ = &mut done_rx => {
            let _ = ctx.request_stop_externally();
        }
    }

    Ok(())
}

async fn wait_watch_true(rx: &mut tokio::sync::watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

fn build_six_tools() -> Vec<Tool> {
    let id_schema = json!({"type":"string","pattern":"^[0-9]+$"});
    let text = json!({"type":"string","minLength":1});
    let num = json!({"type":"integer","minimum":0});
    let pos = json!({"type":"integer","minimum":1});
    let point = json!({"type":"object","required":["x","y"],"properties":{"x":{"type":"number","minimum":0,"maximum":1},"y":{"type":"number","minimum":0,"maximum":1}}});
    let target = json!({"type":"object","minProperties":1,"maxProperties":1,"additionalProperties":false,"properties":{"point":point,"query":text,"node":{"type":"integer","minimum":0}}});
    let rect = json!({"type":"object","required":["x","y","width","height"],"properties":{"x":{"type":"integer"},"y":{"type":"integer"},"width":pos,"height":pos}});
    let envelope = json!({"type":"object","required":["session_id","generation_id","seq","command_id","scene_revision"],"properties":{"session_id":text,"generation_id":num,"seq":num,"command_id":text,"observation_id":{"type":["integer","null"]},"scene_revision":num}});
    let source_ref = json!({"type":"object","required":["surface_id"],"additionalProperties":false,"properties":{"surface_id":num}});
    let circle = json!({"type":"object","required":["center","radius_px"],"properties":{"center":point,"radius_px":{"type":"number","exclusiveMinimum":0}}});
    let box_shape = json!({"type":"object","required":["bounds"],"properties":{"bounds":rect}});
    let arrow =
        json!({"type":"object","required":["from","to"],"properties":{"from":point,"to":point}});
    let label =
        json!({"type":"object","required":["at","text"],"properties":{"at":point,"text":text}});
    let normalized_rect = json!({"type":"object","required":["top_left","bottom_right"],"properties":{"top_left":point,"bottom_right":point},"additionalProperties":false});
    let shape = json!({"type":"object","minProperties":1,"maxProperties":1,"additionalProperties":false,
        "properties":{"circle":circle,"box":box_shape,"normalized_rect":normalized_rect,"arrow":arrow,"label":label}});
    let button = json!({"type":"string","enum":["left","right","middle"]});
    let action = json!({"type":"object","minProperties":1,"maxProperties":1,
        "properties":{"text":{"type":"string"},
            "key":{"type":"object","required":["chord"],"properties":{"chord":{"type":"array","items":text,"minItems":1}}},
            "click":{"type":"object","required":["target"],"properties":{"target":target,"button":button,"count":{"type":"integer","minimum":1,"maximum":255}}},
            "move":{"type":"object","required":["target"],"properties":{"target":target}},
            "drag":{"type":"object","required":["from","to"],"properties":{"from":target,"to":target}},
            "scroll":{"type":"object","required":["target","delta"],"properties":{"target":target,"delta":{"type":"integer"}}},
            "inspect":{"type":"object","properties":{"target":target}},
            "wait":{"type":"object","properties":{"secs":num,"nanos":num,"ms":num,"duration_ms":num}},
            "hold":{"type":"object","required":["duration_ms","inputs"],"properties":{"duration_ms":{"type":"integer","minimum":1,"maximum":MAX_RENEWABLE_HOLD_MS},"inputs":{"type":"object"}}},
            "release":{"type":"object"},"release_all":{"type":"object"},
            "circle":circle,"box":box_shape,"normalized_rect":normalized_rect,"arrow":arrow,"label":label}});
    let elementary = json!({"type":"object","minProperties":1,"maxProperties":1,
        "properties":{
            "move":{"type":"object","required":["target"],"properties":{"target":target}},
            "click":{"type":"object","required":["target"],"properties":{"target":target,"button":button,"count":{"type":"integer","minimum":1,"maximum":MAX_WORKFLOW_CLICK_COUNT}}},
            "scroll":{"type":"object","required":["target","delta"],"properties":{"target":target,"delta":{"type":"integer","minimum":-20,"maximum":20,"not":{"const":0}}}},
            "type_text":{"type":"object","required":["text"],"properties":{"text":{"type":"string","minLength":1,"maxLength":MAX_WORKFLOW_TEXT_SCALARS}}},
            "press_key":{"type":"object","required":["chord"],"properties":{"chord":{"type":"array","minItems":1,"maxItems":MAX_WORKFLOW_CHORD_KEYS,"items":{"type":"string"}}}},
            "wait":{"type":"object","required":["ms"],"properties":{"ms":{"type":"integer","minimum":0,"maximum":MAX_WORKFLOW_WAIT_MS}}}}});
    let legacy_block =
        json!({"type":"array","items":elementary,"minItems":1,"maxItems":MAX_BLOCK_STEPS});
    let block = json!({"oneOf":[legacy_block,
        {"type":"object","required":["steps","timing"],"additionalProperties":false,
            "properties":{"steps":legacy_block,
                "timing":{"type":"array","minItems":1,"maxItems":MAX_BLOCK_STEPS,
                    "items":{"type":"object","required":["expiry_ms"],"additionalProperties":false,
                        "properties":{"offset_ms":{"type":"integer","minimum":0,"default":0},"expiry_ms":{"type":"integer","minimum":1,"maximum":12000}}}}}}]});
    let workflow = json!({"type":"object","required":["steps"],"additionalProperties":false,
        "properties":{"steps":{"type":"array","minItems":1,"maxItems":MAX_WORKFLOW_STEPS,"items":elementary},
            "checkpoints":{"type":"array","items":{"type":"integer","minimum":1,"maximum":MAX_WORKFLOW_STEPS - 1},"maxItems":MAX_WORKFLOW_CHECKPOINTS,"uniqueItems":true}}});
    let update = json!({"type":"object","minProperties":1,"maxProperties":1,"additionalProperties":false,
        "properties":{"ready":action,"block":block,
            "semantic_action":{"type":"object","required":["intent","target","expected_effect"],"additionalProperties":false,
                "properties":{"intent":{"type":"string","enum":["open_url","launch_app","focus_window","clipboard_paste"]},"target":text,"expected_effect":text}}}});
    let empty = json!({"type":"object","properties":{},"additionalProperties":false});

    vec![
        tool_from_json(
            "desktop_observe",
            "Capture a HUD-free JPEG. Optional roi crops virtual desktop pixels before max_size scaling. Keep using full source bounds for normalized desktop_act points.",
            json!({"type":"object","additionalProperties":false,
                "properties":{"monitor_id":text,"include_image":{"type":"boolean","default":true},"task_reference":text,"source":source_ref,
                    "max_size":{"type":"array","items":pos,"minItems":2,"maxItems":2},"roi":rect,"since_observation_id":num}}),
        ),
        tool_from_json(
            "desktop_act",
            "Submit one action, update or guarded workflow using the latest delivered observation.",
            json!({"type":"object","additionalProperties":false,
                "oneOf":[{"required":["action"]},{"required":["update"]},{"required":["workflow"]}],
                "properties":{"envelope":envelope,"action":action,"update":update,"workflow":workflow,
                    "coordinates":{"type":["string","object"],"properties":{"view_normalized":id_schema}},
                    "view_correlation":{"type":"string"},"sampled_mono_us":id_schema,"request_id":id_schema,
                    "post_action":{"type":"string","enum":["automatic","client_managed"],"default":"automatic"},
                    "return_observation":{"type":"boolean","default":false}}}),
        ),
        tool_from_json(
            "overlay_annotate",
            "Append shapes on the captured desktop, including in Guide. An empty list clears the canvas.",
            json!({"type":"object","required":["shapes"],"additionalProperties":false,
                "properties":{"envelope":envelope,"base_revision":num,"request_id":id_schema,"shapes":{"type":"array","items":shape}}}),
        ),
        tool_from_json(
            "session_status",
            "Read session state, look up a result, or take a HUD command addressed to this client.",
            json!({"type":"object","additionalProperties":false,
                "properties":{"get_result":id_schema,"wait_ms":{"type":"integer","minimum":0,"maximum":MAX_WAIT_MS,"default":0},
                    "take_command":{"type":"boolean","const":true},"request_id":id_schema}}),
        ),
        tool_from_json(
            "session_resume",
            "Check whether local control has resumed. This read-only check cannot clear a pause, stop or edit.",
            empty.clone(),
        ),
        tool_from_json(
            "session_stop",
            "Stop automation, release held input and flush audio.",
            empty,
        ),
    ]
}

fn tool_from_json(name: &'static str, description: &'static str, schema: Value) -> Tool {
    let map = schema.as_object().cloned().unwrap_or_default();
    Tool::new(name, description, Arc::new(map))
}

fn ok_json(data: Value) -> CallToolResult {
    let mut res = CallToolResult::success(vec![ContentBlock::text(data.to_string())]);
    res.structured_content = Some(data);
    res
}

fn err_json(data: Value) -> CallToolResult {
    let mut res = CallToolResult::error(vec![ContentBlock::text(data.to_string())]);
    res.structured_content = Some(data);
    res
}

fn image_reply(meta: &Value, images_b64: Vec<String>, failed: bool) -> CallToolResult {
    let mut blocks = Vec::with_capacity(1 + images_b64.len());
    blocks.push(ContentBlock::text(meta.to_string()));
    for b64 in images_b64 {
        blocks.push(ContentBlock::image(b64, "image/jpeg"));
    }
    if failed {
        CallToolResult::error(blocks)
    } else {
        CallToolResult::success(blocks)
    }
}

impl From<WireDecodeError> for ErrorData {
    fn from(error: WireDecodeError) -> Self {
        Self::invalid_params(error.to_string(), None)
    }
}

fn opt_bool(
    obj: &Map<String, Value>,
    key: &str,
    default: bool,
    err: &'static str,
) -> Result<bool, ErrorData> {
    match obj.get(key) {
        None => Ok(default),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| ErrorData::invalid_params(err, None)),
    }
}

fn opt_str<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    err: &'static str,
) -> Result<Option<&'a str>, ErrorData> {
    match obj.get(key) {
        None => Ok(None),
        Some(v) => v
            .as_str()
            .map(Some)
            .ok_or_else(|| ErrorData::invalid_params(err, None)),
    }
}

fn parse_request_id(val: &Value) -> Result<RequestId, ErrorData> {
    let s = val
        .as_str()
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| {
            ErrorData::invalid_params("request_id must be a decimal digit string", None)
        })?;
    let n = s
        .parse::<u64>()
        .map_err(|_| ErrorData::invalid_params("request_id out of u64 range", None))?;
    Ok(RequestId(n))
}

fn is_cropped_obs(obs: &Observation) -> bool {
    obs.roi.is_some_and(|r| {
        r != PixelRect {
            x: obs.transform.virtual_x,
            y: obs.transform.virtual_y,
            width: obs.transform.width,
            height: obs.transform.height,
        }
    })
}

fn stable_correlation_id(seed: u64) -> String {
    let digest = sha256_bytes(&seed.to_le_bytes());
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-4{:01x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        digest[0],
        digest[1],
        digest[2],
        digest[3],
        digest[4],
        digest[5],
        digest[6] & 0x0f,
        digest[7],
        (digest[8] & 0x3f) | 0x80,
        digest[9],
        digest[10],
        digest[11],
        digest[12],
        digest[13],
        digest[14],
        digest[15]
    )
}

async fn handle_observe(
    ctx: &Arc<McpRuntimeContext>,
    args: Value,
) -> Result<CallToolResult, ErrorData> {
    let obj = checked_object(
        &args,
        &[
            "monitor_id",
            "include_image",
            "task_reference",
            "source",
            "max_size",
            "roi",
            "since_observation_id",
        ],
    )?;
    if obj.values().any(Value::is_null) {
        return Err(ErrorData::invalid_params(
            "Omit unused capture options instead of passing null",
            None,
        ));
    }

    let include_image = opt_bool(obj, "include_image", true, "include_image must be boolean")?;
    let monitor_id = match opt_str(obj, "monitor_id", "monitor_id must be string")? {
        None => None,
        Some(s) if s.trim().is_empty() => {
            return Err(ErrorData::invalid_params(
                "monitor_id cannot be empty",
                None,
            ));
        }
        Some(s) => Some(s.to_string()),
    };
    let task_reference = match opt_str(obj, "task_reference", "task_reference must be string")? {
        None => None,
        Some(s) if include_image || s.trim().is_empty() => {
            return Err(ErrorData::invalid_params(
                "A nonblank task_reference requires include_image=false",
                None,
            ));
        }
        Some(s) => Some(s.to_string()),
    };
    let roi = obj.get("roi").map(decode_pixel_rect).transpose()?;
    let max_size = match obj.get("max_size") {
        None => None,
        Some(v) => {
            let arr = v
                .as_array()
                .filter(|a| a.len() == 2)
                .ok_or_else(|| ErrorData::invalid_params("max_size must be [w, h]", None))?;
            let w = arr[0]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&w| w > 0)
                .ok_or_else(|| ErrorData::invalid_params("max_size[0] must be >= 1", None))?;
            let h = arr[1]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&h| h > 0)
                .ok_or_else(|| ErrorData::invalid_params("max_size[1] must be >= 1", None))?;
            Some([w, h])
        }
    };
    let since_observation_id = obj
        .get("since_observation_id")
        .map(|v| {
            v.as_u64().ok_or_else(|| {
                ErrorData::invalid_params("since_observation_id must be integer", None)
            })
        })
        .transpose()?;
    let source_id = obj
        .get("source")
        .map(|value| {
            checked_object(value, &["surface_id"])?
                .get("surface_id")
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    ErrorData::invalid_params("source surface_id must be an unsigned integer", None)
                })
        })
        .transpose()?;
    if source_id.is_some()
        && (!include_image
            || roi.is_none()
            || monitor_id.is_some()
            || since_observation_id.is_some())
    {
        return Err(ErrorData::invalid_params(
            "A source crop requires only roi and optional max_size",
            None,
        ));
    }

    let epoch = {
        let owner = ctx.lock_owner()?;
        if owner.phase != SessionPhase::Open {
            return Ok(err_json(json!({
                "status": "blocked",
                "phase": owner.phase,
                "reason": "session is paused or closed"
            })));
        }
        owner.basis.epoch
    };

    if !include_image {
        let clipped_obs = if roi.is_some() {
            match ctx
                .capture(CaptureRequest {
                    roi,
                    max_size,
                    include_image: false,
                    ..CaptureRequest::current(monitor_id)
                })
                .await
            {
                CaptureOutcome::Ok(obs) => Some(obs),
                CaptureOutcome::Failed { reason } => {
                    return Ok(err_json(json!({
                        "status": "capture_failed",
                        "reason": reason
                    })));
                }
                CaptureOutcome::Unchanged { .. } => None,
            }
        } else {
            None
        };
        let mut sem = query_semantics_async(
            &ctx.desktop,
            SemanticsRequest {
                task_reference: task_reference.clone(),
                target: None,
                max_candidates: if task_reference.is_some() { 12 } else { 64 },
                timeout_ms: 800,
            },
        )
        .await?;
        let privacy_masked = {
            let mut owner = ctx.current_owner(epoch)?;
            let masked = owner.boundaries.mask_semantics(&mut sem);
            if masked || sem.active_window.is_some() {
                owner.record_foreground_privacy(sem.active_window.as_ref(), masked);
            }
            masked
        };
        let mut nodes = sem.nodes;
        if let Some(ref query) = task_reference {
            let needle = query.to_ascii_lowercase();
            nodes.retain(|n| n.name.to_ascii_lowercase().contains(&needle));
            nodes.truncate(12);
        }
        let (view_corr, observation_id, scene_revision) = {
            let mut view = ctx.lock_view()?;
            let last = view.as_ref();
            let corr = last
                .filter(|v| {
                    !privacy_masked
                        && v.observation
                            .active_window
                            .as_ref()
                            .zip(sem.active_window.as_ref())
                            .is_some_and(|(a, b)| active_windows_match(a, b))
                })
                .and_then(|v| v.view_correlation.clone());
            let out_ids = (
                corr,
                last.map(|v| v.observation.id),
                last.map(|v| v.observation.scene_revision),
            );
            if (privacy_masked || sem.active_window.is_some())
                && let Some(v) = view.as_mut()
            {
                v.observation.active_window = sem.active_window.clone();
            }
            out_ids
        };
        *ctx.lock_semantic_selection()? = (!privacy_masked).then(|| SemanticSelection {
            view_correlation: view_corr.clone(),
            sampled_mono_us: sem.sampled_mono_us,
            observation_id,
            scene_revision,
            nodes: nodes.iter().map(|n| (n.node_id, n.bounds)).collect(),
        });
        let mut out = json!({
            "sampled_mono_us": sem.sampled_mono_us.to_string(),
            "active_window": sem.active_window,
            "candidates": nodes,
            "partial": sem.partial,
            "error": sem.error,
        });
        if let Some(obs) = clipped_obs {
            out["roi"] = json!(obs.roi);
            out["bounds"] = json!({
                "x": obs.transform.virtual_x,
                "y": obs.transform.virtual_y,
                "width": obs.transform.width,
                "height": obs.transform.height,
            });
        }
        if privacy_masked {
            out["privacy_masked"] = json!(true);
        }
        if let Some(corr) = view_corr {
            out["view_correlation"] = json!(corr);
        }
        return Ok(ok_json(out));
    }

    if let Some(id) = source_id
        && ctx
            .lock_view()?
            .as_ref()
            .is_none_or(|v| v.observation.surface_id != id)
    {
        return Err(ErrorData::invalid_params(
            "source surface_id mismatch",
            None,
        ));
    }
    let captured = ctx
        .capture(CaptureRequest {
            roi,
            max_size,
            ..CaptureRequest::current(monitor_id)
        })
        .await;
    if let (Some(id), CaptureOutcome::Ok(obs)) = (source_id, &captured)
        && id != obs.surface_id
    {
        return Err(ErrorData::invalid_params(
            "source surface_id mismatch",
            None,
        ));
    }
    let mut owner = ctx.current_owner(epoch)?;
    let (outcome, _) = capture_for_owner(&mut owner, captured);
    match outcome {
        CaptureOutcome::Unchanged { observation_id } => {
            let mut env = ctx.next_envelope(&owner);
            env["observation_id"] = json!(observation_id);
            let last_corr = ctx
                .last_view
                .lock()
                .ok()
                .and_then(|g| g.as_ref().and_then(|v| v.view_correlation.clone()));
            let mut meta = json!({
                "status": "unchanged",
                "observation_id": observation_id,
                "envelope": env,
            });
            if let Some(corr) = last_corr {
                meta["view_correlation"] = json!(corr);
            }
            Ok(ok_json(meta))
        }
        CaptureOutcome::Ok(delivered) => {
            let env = ctx.next_envelope(&owner);
            let corr = delivered.encoded.as_ref().map(|_| {
                stable_correlation_id(
                    delivered.id ^ (delivered.scene_revision << 16) ^ ctx.clock.now_us(),
                )
            });
            ctx.update_view(&delivered, corr.clone(), false)?;
            drop(owner);

            let mut meta = json!({
                "observation_id": delivered.id,
                "surface_id": delivered.surface_id,
                "monitor_id": delivered.transform.monitor_id,
                "bounds": {
                    "x": delivered.transform.virtual_x,
                    "y": delivered.transform.virtual_y,
                    "width": delivered.transform.width,
                    "height": delivered.transform.height,
                },
                "roi": delivered.roi,
                "max_size": max_size,
                "active_window": delivered.active_window,
                "scene_revision": delivered.scene_revision,
                "envelope": env,
            });
            if let Some(c) = corr {
                meta["view_correlation"] = json!(c);
            }
            if let Some(encoded) = &delivered.encoded {
                meta["width"] = json!(encoded.width);
                meta["height"] = json!(encoded.height);
                let b64 = encode_base64(&encoded.bytes);
                Ok(image_reply(&meta, vec![b64], false))
            } else {
                meta["image_withheld"] = json!(true);
                Ok(ok_json(meta))
            }
        }
        CaptureOutcome::Failed { reason } => Ok(err_json(json!({
            "status": "capture_failed",
            "reason": reason
        }))),
    }
}

fn canonical_json_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::with_capacity(map.len());
            for key in keys {
                out.insert(key.clone(), canonical_json_value(&map[key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_json_value).collect()),
        other => other.clone(),
    }
}

async fn handle_act(
    ctx: &Arc<McpRuntimeContext>,
    args: Value,
    annotate: bool,
) -> Result<CallToolResult, ErrorData> {
    let obj = checked_object(
        &args,
        if annotate {
            &["envelope", "base_revision", "request_id", "shapes"]
        } else {
            &[
                "envelope",
                "action",
                "update",
                "workflow",
                "coordinates",
                "view_correlation",
                "sampled_mono_us",
                "request_id",
                "post_action",
                "return_observation",
            ]
        },
    )?;

    let request_id = obj.get("request_id").map(parse_request_id).transpose()?;
    let envelope = obj
        .get("envelope")
        .cloned()
        .map(serde_json::from_value::<ActionEnvelope>)
        .transpose()
        .map_err(|e| ErrorData::invalid_params(format!("invalid envelope: {e}"), None))?;
    let view_correlation =
        opt_str(obj, "view_correlation", "view_correlation must be string")?.map(str::to_string);
    let sampled_mono_us = obj
        .get("sampled_mono_us")
        .map(|v| {
            v.as_str()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or_else(|| {
                    ErrorData::invalid_params("sampled_mono_us must be decimal string", None)
                })
        })
        .transpose()?;
    let (post_action, return_observation) = decode_options(&args)?;
    let coordinates = decode_coordinates(obj.get("coordinates"))?;

    let (mut basis, observed_view, is_cropped, mut current_active_window, current_scene_rev) = {
        let owner = ctx.lock_owner()?;
        let view = ctx.lock_view()?;
        let last = view.as_ref();
        let obs = last
            .map(|v| &v.observation)
            .or(owner.timeline.latest_observation.as_ref());
        (
            owner.basis,
            obs.map(Observation::as_ref),
            last.is_some_and(|v| v.cropped),
            obs.and_then(|o| o.active_window.clone()),
            obs.map_or(1, |o| o.scene_revision),
        )
    };
    let scope = ctx.request_scope();
    let view_ref = observed_view.clone().unwrap_or_else(default_obs_ref);
    if let Some(ref env) = envelope
        && env.session_id != ctx.session_id
    {
        return Err(ErrorData::invalid_params("stale_context", None));
    }
    let is_workflow = obj.contains_key("workflow");
    if is_workflow {
        let raw_bytes = serde_json::to_vec(&args)
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        if raw_bytes.len() > MAX_WORKFLOW_BYTES {
            return Err(ErrorData::invalid_params(
                format!(
                    "workflow exceeds {MAX_WORKFLOW_BYTES} byte canonical request limit ({} bytes)",
                    raw_bytes.len()
                ),
                None,
            ));
        }
        if request_id.is_none()
            || coordinates != CoordinateSpace::SourceNormalized
            || post_action != PostActionMode::Automatic
        {
            return Err(ErrorData::invalid_params(
                "Workflows require request_id, source_normalized coordinates and automatic post_action",
                None,
            ));
        }
    }

    // Structural decode and current Owner/boundary checks run before any idempotency replay (P2).
    let mut canonical_obj = obj.clone();
    if !annotate {
        canonical_obj.remove("envelope");
    }
    let canonical = canonical_json_value(&Value::Object(canonical_obj));
    let digest = format!(
        "{:02x?}",
        sha256_bytes(&serde_json::to_vec(&canonical).unwrap_or_default())
    );
    let mut payload = if annotate {
        let shapes = obj
            .get("shapes")
            .and_then(Value::as_array)
            .ok_or_else(|| ErrorData::invalid_params("`shapes` array is required", None))?
            .iter()
            .map(|item| decode_overlay_shape(&view_ref, item))
            .collect::<Result<Vec<_>, _>>()?;
        ParsedActPayload::Action(Action::Annotate { shapes })
    } else {
        decode_payload(&view_ref, coordinates, &args)?
    };
    validate_post_action_and_return_obs(&payload, post_action, return_observation)?;
    let node_ids = referenced_nodes(&payload);
    if node_ids.is_empty() && (view_correlation.is_some() || sampled_mono_us.is_some()) {
        return Err(ErrorData::invalid_params(
            "Unexpected semantic reference for non-node target",
            None,
        ));
    }

    let mut target_rect = None;
    let mut nodes_resolved = false;
    let live_sel = if node_ids.is_empty() {
        None
    } else {
        ctx.lock_semantic_selection()?.clone()
    };
    if let Some(sel) = live_sel
        && view_correlation
            .as_ref()
            .is_none_or(|vc| sel.view_correlation.as_ref() == Some(vc))
        && sampled_mono_us.is_none_or(|ts| sel.sampled_mono_us == ts)
        && node_ids.iter().all(|id| sel.nodes.contains_key(id))
    {
        let (rect, window) = resolve_node_targets_and_rect(ctx, &mut payload, &sel).await?;
        target_rect = rect;
        current_active_window = window.or(current_active_window);
        nodes_resolved = true;
    }

    {
        let mut owner = ctx.lock_owner()?;
        ctx.holds.drain(&mut owner);
        if let Some(reason) =
            owner.action_stale_reason(basis.epoch, ctx.stopped.load(Ordering::Acquire))
        {
            return Ok(err_json(json!({
                "status": "blocked",
                "phase": owner.phase,
                "reason": reason
            })));
        }
        let ev = match &payload {
            ParsedActPayload::Action(action) => OwnerEvent::SubmitAction {
                source: deskdive_core::ProposalSource::Mcp,
                basis,
                request_id,
                scope: Some(scope.clone()),
                payload_digest: digest.clone(),
                action: action.clone(),
                post_action,
                return_observation,
                active_window: current_active_window.clone(),
                target_rect,
            },
            ParsedActPayload::Sequence(seq) => OwnerEvent::SubmitSequence {
                source: deskdive_core::ProposalSource::Mcp,
                basis,
                request_id,
                scope: Some(scope.clone()),
                payload_digest: digest.clone(),
                sequence: seq.clone(),
                active_window: current_active_window.clone(),
            },
            ParsedActPayload::Semantic(sem) => OwnerEvent::SubmitSemantic {
                source: deskdive_core::ProposalSource::Mcp,
                basis,
                request_id,
                scope: Some(scope.clone()),
                payload_digest: digest.clone(),
                semantic: sem.clone(),
                active_window: current_active_window.clone(),
            },
        };
        if let Some(cmds) = owner.preflight_exact_replay(&ev)
            && let Some(reply) = ctx.immediate_reply(&cmds)
        {
            return Ok(reply);
        }
    }

    if let Some(env) = envelope {
        let view_stale = env.scene_revision != current_scene_rev
            || env.observation_id != observed_view.as_ref().map(|v| v.observation_id);
        if view_stale {
            return Err(ErrorData::invalid_params("stale_context", None));
        }
        basis.observation_gen = env.generation_id;
    }
    if let CoordinateSpace::ViewNormalized { view_id } = coordinates
        && (request_id.is_none() || view_id != view_ref.observation_id)
    {
        return Err(ErrorData::invalid_params(
            "view_normalized coordinates require request_id and matching latest observation_id",
            None,
        ));
    }
    if (is_workflow || return_observation) && is_cropped {
        return Err(ErrorData::invalid_params(
            "Full uncropped observation required before workflow or return_observation",
            None,
        ));
    }
    if !node_ids.is_empty() && !nodes_resolved {
        let selection = ctx.lock_semantic_selection()?.clone();
        let Some(sel) = selection else {
            if view_correlation.is_some() || sampled_mono_us.is_some() {
                return Err(ErrorData::invalid_params("stale_context", None));
            }
            return reject_expired_nodes(ctx, basis.epoch, &node_ids, request_id).await;
        };
        if view_correlation.is_some_and(|vc| sel.view_correlation.as_ref() != Some(&vc))
            || sampled_mono_us.is_some_and(|ts| sel.sampled_mono_us != ts)
            || !node_ids.iter().all(|id| sel.nodes.contains_key(id))
        {
            return Err(ErrorData::invalid_params("stale_context", None));
        }
        let (rect, window) = resolve_node_targets_and_rect(ctx, &mut payload, &sel).await?;
        target_rect = rect;
        current_active_window = window.or(current_active_window);
    }
    if is_workflow && ctx.desktop.input().is_some() && current_active_window.is_none() {
        return Err(ErrorData::invalid_params(
            "missing foreground active_window evidence for guarded workflow",
            None,
        ));
    }

    let (mut flow, guard) = {
        let mut owner = ctx.lock_owner()?;
        ctx.holds.drain(&mut owner);
        let cmds = match &payload {
            ParsedActPayload::Action(action) => owner.handle(OwnerEvent::SubmitAction {
                source: deskdive_core::ProposalSource::Mcp,
                basis,
                request_id,
                scope: Some(scope.clone()),
                payload_digest: digest,
                action: action.clone(),
                post_action,
                return_observation,
                active_window: current_active_window.clone(),
                target_rect,
            }),
            ParsedActPayload::Sequence(seq) => owner.handle(OwnerEvent::SubmitSequence {
                source: deskdive_core::ProposalSource::Mcp,
                basis,
                request_id,
                scope: Some(scope.clone()),
                payload_digest: digest,
                sequence: seq.clone(),
                active_window: current_active_window.clone(),
            }),
            ParsedActPayload::Semantic(sem) => owner.handle(OwnerEvent::SubmitSemantic {
                source: deskdive_core::ProposalSource::Mcp,
                basis,
                request_id,
                scope: Some(scope.clone()),
                payload_digest: digest,
                semantic: sem.clone(),
                active_window: current_active_window.clone(),
            }),
        };
        if let Some(reply) = ctx.immediate_reply(&cmds) {
            return Ok(reply);
        }
        let has_dispatch = cmds.iter().any(|cmd| {
            matches!(
                cmd,
                OwnerCommand::DispatchInput { .. } | OwnerCommand::DispatchSemantic { .. }
            )
        });
        (
            OwnerFlow::plan(cmds, basis.epoch, &owner),
            has_dispatch.then(|| ActiveActionGuard::new(ctx, &owner)),
        )
    };

    let sequence = match &payload {
        ParsedActPayload::Sequence(seq) => Some(seq),
        _ => None,
    };
    let started = Instant::now();
    let mut settled_count = 0usize;
    let mut checkpoint_images = Vec::new();
    let mut post_view = None;
    let mut receipt = OverlayRenderReceipt::default();
    while let Some(step) = flow.next() {
        let step_no = settled_count + 1;
        let mut submitted = true;
        let outcome = match step {
            // MCP reports the Owner's in-memory timeline and request table directly.
            ExecStep::Record(_) => continue,
            ExecStep::Release(press) => {
                ctx.compensate(press).await?;
                continue;
            }
            ExecStep::Capture(req) => {
                if ctx.current_owner(flow.epoch).is_err() {
                    continue;
                }
                let captured = ctx.capture(req).await;
                let mut owner = ctx.lock_owner()?;
                if !flow.stale(&owner, ctx.stopped.load(Ordering::Acquire))
                    && let (CaptureOutcome::Ok(obs), _) = capture_for_owner(&mut owner, captured)
                {
                    ctx.update_view(&obs, None, true)?;
                    post_view = Some(obs);
                }
                continue;
            }
            ExecStep::Cancel => {
                ctx.epoch_notify.notify_waiters();
                continue;
            }
            ExecStep::Halt => {
                (ctx.on_halt_audio)();
                continue;
            }
            ExecStep::Reject(_) => continue,
            ExecStep::Preview(_) => {
                settled_count += 1;
                continue;
            }
            _ if ctx.current_owner(flow.epoch).is_err() => InputOutcome::CancelledBeforeSubmit,
            ExecStep::Overlay(ref shapes) => {
                receipt = run_overlay_async(ctx, observed_view.clone(), shapes.clone()).await;
                overlay_receipt_to_outcome(shapes.is_empty(), &receipt)
            }
            ExecStep::Semantic(ref action) => {
                let desktop = ctx.desktop.clone();
                let action = action.clone();
                tokio::task::spawn_blocking(move || OwnerFlow::semantic_outcome(&desktop, &action))
                    .await
                    .unwrap_or_else(|e| InputOutcome::Rejected {
                        reason: format!("semantics task failed: {e}"),
                    })
            }
            ExecStep::Inject(ref cmd) => {
                if let Some(refused) = preflight_step(
                    ctx,
                    sequence,
                    step_no,
                    started,
                    current_active_window.as_ref(),
                )
                .await
                {
                    submitted = false;
                    refused
                } else {
                    inject_step(ctx, flow.epoch, cmd).await
                }
            }
        };
        if submitted && !matches!(outcome, InputOutcome::CancelledBeforeSubmit) {
            settled_count += 1;
        }
        {
            let mut owner = ctx.lock_owner()?;
            flow.settle(
                &mut owner,
                &step,
                outcome,
                ctx.stopped.load(Ordering::Acquire),
            );
            ctx.holds.drain(&mut owner);
            ctx.sync_takeover_armed_locked(&owner);
        }
        if flow.disposition == EffectDisposition::Applied
            && let Ok(cp) = u8::try_from(step_no)
            && sequence.is_some_and(|seq| seq.foreground_pin && seq.checkpoints.contains(&cp))
            && checkpoint_images.len() < MAX_WORKFLOW_IMAGES - 1
            && let CaptureOutcome::Ok(mut obs) = ctx.capture(CaptureRequest::current(None)).await
        {
            ctx.lock_owner()?.boundaries.mask_observation(&mut obs);
            if ctx.current_owner(flow.epoch).is_ok()
                && let Some((meta, b64)) = workflow_image(&obs, false)
            {
                checkpoint_images.push((cp, b64, meta));
            }
        }
    }
    drop(guard);

    if annotate {
        let count = obj["shapes"].as_array().map_or(0, Vec::len);
        return Ok(annotation_reply(request_id, count, flow, receipt));
    }

    let session_open = ctx.current_owner(flow.epoch).is_ok();
    let last_disposition = flow.disposition;
    let (status_str, failed) = match &last_disposition {
        EffectDisposition::Planned => ("planned", false),
        EffectDisposition::Refused { .. } => ("refused", true),
        EffectDisposition::Applied => ("executed", false),
        EffectDisposition::AppliedUnverified { safety_failure, .. } => {
            ("applied_unverified", safety_failure.is_some())
        }
        EffectDisposition::Blocked { .. } => ("blocked", true),
        EffectDisposition::Rejected { .. } => ("failed", true),
        EffectDisposition::Interrupted | EffectDisposition::Cancelled => ("interrupted", true),
    };

    let mut data = json!({
        "status": status_str,
        "steps_settled": settled_count,
        "disposition": last_disposition,
        "retryable": last_disposition.retryable(),
        "utility": last_disposition.utility(),
    });
    if let Some(reason) = flow.reason {
        data["reason"] = json!(reason);
    }
    if let Some(rid) = request_id {
        data["request_id"] = json!(rid.0.to_string());
        if let Ok(owner) = ctx.owner.lock()
            && let Some(state) = owner.idempotency.get(&scope, rid)
        {
            data["state"] = json!(state);
        }
    }

    let mut images_out = Vec::new();
    if !checkpoint_images.is_empty() {
        let mut cp_meta = Vec::new();
        for (step, b64, meta) in checkpoint_images {
            let mut m = meta;
            m["step"] = json!(step);
            cp_meta.push(m);
            images_out.push(b64);
        }
        data["checkpoints"] = Value::Array(cp_meta);
    }

    if return_observation && !failed && session_open && images_out.len() < MAX_WORKFLOW_IMAGES {
        if let Some(obs) = post_view
            && let Some((obs_meta, b64)) = workflow_image(&obs, true)
        {
            data["observation"] = obs_meta;
            images_out.push(b64);
        } else {
            data["observation_error"] = json!(
                "Post-action observation unavailable. Call desktop_observe again without repeating the action."
            );
        }
    }

    if images_out.is_empty() {
        if failed {
            Ok(err_json(data))
        } else {
            Ok(ok_json(data))
        }
    } else {
        Ok(image_reply(&data, images_out, failed))
    }
}

async fn query_semantics_async(
    desktop: &Desktop,
    req: SemanticsRequest,
) -> Result<deskdive_core::SemanticsOutcome, ErrorData> {
    let desktop = desktop.clone();
    tokio::task::spawn_blocking(move || desktop.semantics(req))
        .await
        .map_err(|e| ErrorData::internal_error(format!("semantics task failed: {e}"), None))
}

async fn preflight_step(
    ctx: &Arc<McpRuntimeContext>,
    seq: Option<&ActionSequence>,
    step: usize,
    started: Instant,
    window: Option<&ActiveWindowInfo>,
) -> Option<InputOutcome> {
    let seq = seq?;
    if let Some(t) = seq.timing.as_ref().and_then(|t| t.get(step - 1)) {
        if let Some(delay) = Duration::from_millis(t.offset_ms).checked_sub(started.elapsed()) {
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = ctx.epoch_notify.notified() => return Some(InputOutcome::CancelledBeforeSubmit),
            }
        }
        if started.elapsed() > Duration::from_millis(t.expiry_ms) {
            return Some(InputOutcome::Rejected {
                reason: format!("block step {step} expired at {} ms", t.expiry_ms),
            });
        }
    }
    if seq.foreground_pin {
        if started.elapsed() >= seq.deadline {
            return Some(InputOutcome::Rejected {
                reason: "workflow 12s deadline exceeded".into(),
            });
        }
        if !foreground_window_matches(&ctx.desktop, window).await {
            return Some(InputOutcome::Rejected {
                reason: "foreground window pin lost".into(),
            });
        }
    }
    None
}

async fn inject_step(ctx: &Arc<McpRuntimeContext>, epoch: u64, cmd: &InputCommand) -> InputOutcome {
    if let Action::Wait { duration } = cmd.action {
        let interrupted = ctx.epoch_notify.notified();
        if ctx.current_owner(epoch).is_err() {
            return InputOutcome::CancelledBeforeSubmit;
        }
        return tokio::select! {
            _ = tokio::time::sleep(duration) => InputOutcome::Applied { partial_count: None },
            _ = interrupted => InputOutcome::CancelledBeforeSubmit,
        };
    }
    let ctx = ctx.clone();
    let cmd = cmd.clone();
    tokio::task::spawn_blocking(move || {
        if ctx.current_owner(epoch).is_err() {
            return InputOutcome::CancelledBeforeSubmit;
        }
        let callback = Arc::downgrade(&ctx);
        ctx.holds.inject(cmd, move || {
            if let Some(ctx) = callback.upgrade()
                && let Ok(mut owner) = ctx.owner.lock()
            {
                ctx.holds.drain(&mut owner);
                ctx.sync_takeover_armed_locked(&owner);
            }
        })
    })
    .await
    .unwrap_or_else(|e| InputOutcome::Uncertain {
        reason: format!("input inject task failed: {e}"),
    })
}

/// Recheck a guarded workflow against fresh desktop evidence at each dispatch.
pub async fn foreground_window_matches(
    desktop: &Desktop,
    expected: Option<&ActiveWindowInfo>,
) -> bool {
    let Some(exp) = expected else {
        return false;
    };
    let Ok(sem) = query_semantics_async(
        desktop,
        SemanticsRequest {
            task_reference: None,
            target: None,
            max_candidates: 1,
            timeout_ms: 200,
        },
    )
    .await
    else {
        return false;
    };
    match sem.active_window {
        Some(cur) => {
            cur.app_id == exp.app_id && cur.surface_id == exp.surface_id && cur.bounds == exp.bounds
        }
        None => false,
    }
}

fn workflow_image(delivered: &Observation, record_view: bool) -> Option<(Value, String)> {
    let encoded = delivered.encoded.as_ref()?;
    if !record_view && encoded.bytes.len() > MAX_WORKFLOW_JPEG_BYTES {
        return None;
    }
    let mut meta = json!({
        "observation_id": delivered.id,
        "width": encoded.width,
        "height": encoded.height,
    });
    if record_view {
        meta["active_window"] = json!(delivered.active_window);
    } else {
        meta["bytes"] = json!(encoded.bytes.len());
    }
    Some((meta, encode_base64(&encoded.bytes)))
}

async fn run_overlay_async(
    ctx: &Arc<McpRuntimeContext>,
    observed_view: Option<ObservationRef>,
    shapes: Vec<OverlayShape>,
) -> OverlayRenderReceipt {
    if observed_view.is_none() && !shapes.is_empty() {
        return OverlayRenderReceipt {
            presented: false,
            error: Some("no observed display geometry; call desktop_observe first".into()),
        };
    }
    let vt = observed_view.map_or_else(|| default_obs_ref().transform, |v| v.transform);
    let cb = Arc::clone(&ctx.on_overlay);
    tokio::task::spawn_blocking(move || cb(vt, shapes))
        .await
        .unwrap_or_else(|e| OverlayRenderReceipt {
            presented: false,
            error: Some(format!("overlay task failed: {e}")),
        })
}

pub fn overlay_receipt_to_outcome(
    shapes_empty: bool,
    receipt: &OverlayRenderReceipt,
) -> InputOutcome {
    if receipt.presented || (shapes_empty && receipt.error.is_none()) {
        InputOutcome::Applied {
            partial_count: None,
        }
    } else {
        InputOutcome::Uncertain {
            reason: receipt
                .error
                .clone()
                .unwrap_or_else(|| "overlay not presented on a graphical surface".into()),
        }
    }
}

fn annotation_reply(
    request_id: Option<RequestId>,
    shapes: usize,
    flow: OwnerFlow,
    receipt: OverlayRenderReceipt,
) -> CallToolResult {
    let request_id = request_id.map(|r| r.0.to_string());
    let disp = flow.disposition;
    let status = match (&disp, shapes, flow.interrupted) {
        (EffectDisposition::Planned, _, _) => "planned",
        (EffectDisposition::Applied, n, false) if n > 0 && receipt.presented => "annotated",
        (_, 1.., false) => "applied_unverified",
        (EffectDisposition::Refused { .. }, _, _) => "refused",
        (EffectDisposition::Applied, 0, _) => "cleared",
        (_, 0, _) => "applied_unverified",
        (_, _, true) => "interrupted",
    };
    if matches!(disp, EffectDisposition::Refused { .. }) {
        return err_json(json!({
            "status": status, "reason": flow.reason, "disposition": disp, "request_id": request_id,
        }));
    }
    let mut out = json!({
        "status": status, "shapes": shapes, "presented": receipt.presented, "request_id": request_id,
    });
    if disp != EffectDisposition::Planned {
        out["disposition"] = json!(disp);
    }
    if let Some(err) = receipt.error.or(flow.reason) {
        out["presentation_error"] = json!(err);
    }
    ok_json(out)
}

async fn handle_status(
    ctx: &Arc<McpRuntimeContext>,
    args: Value,
) -> Result<CallToolResult, ErrorData> {
    let obj = checked_object(
        &args,
        &["get_result", "wait_ms", "take_command", "request_id"],
    )?;

    if let Some(get_val) = obj.get("get_result") {
        if obj.contains_key("take_command") {
            return Err(ErrorData::invalid_params(
                "get_result and take_command cannot be combined",
                None,
            ));
        }
        let req_id = parse_request_id(get_val)?;
        let wait_ms = match obj.get("wait_ms") {
            None => 0,
            Some(v) => v
                .as_u64()
                .filter(|&ms| ms <= MAX_WAIT_MS)
                .ok_or_else(|| ErrorData::invalid_params("wait_ms must be 0..=10000", None))?,
        };
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        loop {
            let found = {
                let owner = ctx.lock_owner()?;
                let scope = ctx.request_scope();
                owner.idempotency.get(&scope, req_id).cloned()
            };
            match found {
                Some(state) if !matches!(state, RequestState::Pending { .. }) || wait_ms == 0 => {
                    return Ok(ok_json(json!({
                        "request_id": req_id.0.to_string(),
                        "state": state,
                    })));
                }
                Some(state) => {
                    if Instant::now() >= deadline {
                        return Ok(ok_json(json!({
                            "request_id": req_id.0.to_string(),
                            "state": state,
                            "timed_out": true,
                        })));
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                None => {
                    if wait_ms == 0 || Instant::now() >= deadline {
                        return Ok(err_json(json!({
                            "request_id": req_id.0.to_string(),
                            "state": "result_unavailable",
                        })));
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }
        }
    }

    if obj.contains_key("wait_ms") {
        return Err(ErrorData::invalid_params(
            "wait_ms requires get_result",
            None,
        ));
    }

    if let Some(take_val) = obj.get("take_command") {
        if take_val.as_bool() != Some(true) {
            return Err(ErrorData::invalid_params(
                "Expected take_command=true",
                None,
            ));
        }
        let req_id_val = obj
            .get("request_id")
            .ok_or_else(|| ErrorData::invalid_params("take_command requires request_id", None))?;
        let req_id = parse_request_id(req_id_val)?;

        let (replay, conflict) = {
            let mut owner = ctx.lock_owner()?;
            if let Some(reason) =
                owner.action_stale_reason(owner.basis.epoch, ctx.stopped.load(Ordering::Acquire))
            {
                return Ok(err_json(json!({"status":"blocked", "reason": reason})));
            }
            let scope = ctx.request_scope();
            match owner.idempotency.lookup(&scope, req_id, "take_command") {
                deskdive_core::RequestLookup::Fresh => {
                    let cmd = ctx
                        .pending_commands
                        .lock()
                        .ok()
                        .and_then(|mut q| q.pop_front());
                    let state = RequestState::PureReply {
                        payload_digest: "take_command".to_string(),
                    };
                    owner.idempotency.insert(scope, req_id, state);
                    return Ok(ok_json(json!({
                        "request_id": req_id.0.to_string(),
                        "command": cmd,
                    })));
                }
                deskdive_core::RequestLookup::Replay(state) => (Some(state), None),
                deskdive_core::RequestLookup::Conflict {
                    expected_digest,
                    actual_digest,
                } => (None, Some((expected_digest, actual_digest))),
            }
        };
        if let Some(state) = replay {
            return Ok(ok_json(json!({
                "request_id": req_id.0.to_string(),
                "replayed": true,
                "utility": 0,
                "state": state,
            })));
        }
        if let Some((exp, act)) = conflict {
            return Ok(err_json(json!({
                "request_id": req_id.0.to_string(),
                "status": "idempotency_conflict",
                "reason": format!("expected {exp}, got {act}"),
            })));
        }
    }

    if !obj.is_empty() {
        return Err(ErrorData::invalid_params(
            "session_status without get_result or take_command takes no arguments",
            None,
        ));
    }

    let owner = ctx.lock_owner()?;
    let obs_id = owner.timeline.latest_observation.as_ref().map(|o| o.id);
    let scene_rev = owner
        .timeline
        .latest_observation
        .as_ref()
        .map_or(1, |o| o.scene_revision);
    let local_resume_required =
        owner.phase != SessionPhase::Open || owner.gate != deskdive_core::InputGate::Live;
    Ok(ok_json(json!({
        "session_id": ctx.session_id,
        "phase": owner.phase,
        "mode": owner.mode,
        "gate": owner.gate,
        "active_route": owner.active_route,
        "native_wayland": ctx.native_wayland,
        "observation_id": obs_id,
        "scene_revision": scene_rev,
        "generation_id": owner.basis.observation_gen,
        "handoff_ready": if local_resume_required { Value::Bool(true) } else { Value::Null },
        "local_resume_required": local_resume_required,
    })))
}

async fn handle_resume(
    ctx: &Arc<McpRuntimeContext>,
    args: Value,
) -> Result<CallToolResult, ErrorData> {
    if args != json!({}) {
        return Err(ErrorData::invalid_params(
            "session_resume takes no arguments",
            None,
        ));
    }
    let mut owner = ctx.lock_owner()?;
    // Strictly read-only local control check (never clears pause/stop/fence).
    let cmds = owner.handle(OwnerEvent::SessionResumeCheck);
    for cmd in cmds {
        if let OwnerCommand::ResumeBlocked { reason } = cmd {
            return Ok(err_json(json!({
                "ok": false,
                "phase": owner.phase,
                "gate": owner.gate,
                "reason": reason,
            })));
        }
    }
    Ok(ok_json(json!({
        "ok": true,
        "phase": owner.phase,
        "gate": owner.gate,
    })))
}

async fn handle_stop(
    ctx: &Arc<McpRuntimeContext>,
    args: Value,
) -> Result<CallToolResult, ErrorData> {
    if args != json!({}) {
        return Err(ErrorData::invalid_params(
            "session_stop takes no arguments",
            None,
        ));
    }
    // Release held desktop input and flush audio BEFORE replying or touching stdout.
    let release = ctx.request_stop_externally();
    Ok(ok_json(json!({
        "status": "stopped",
        "held_after": release.held_after,
        "elapsed_ms": release.elapsed_ms,
    })))
}

fn default_obs_ref() -> ObservationRef {
    ObservationRef {
        surface_id: 1,
        observation_id: 1,
        transform: deskdive_core::ViewportTransform {
            monitor_id: "primary".to_string(),
            virtual_x: 0,
            virtual_y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
        },
        roi: None,
    }
}

fn validate_post_action_and_return_obs(
    payload: &ParsedActPayload,
    post_action: PostActionMode,
    return_observation: bool,
) -> Result<(), ErrorData> {
    if post_action == PostActionMode::ClientManaged {
        let allowed = matches!(
            payload,
            ParsedActPayload::Action(
                Action::Move {
                    target: Target::Point(_)
                } | Action::Click {
                    target: Target::Point(_),
                    ..
                } | Action::Scroll {
                    target: Target::Point(_),
                    ..
                }
            )
        );
        if !allowed {
            return Err(ErrorData::invalid_params(
                "post_action=client_managed is valid only for point move, click, and scroll",
                None,
            ));
        }
    }
    if return_observation {
        let disallowed = match payload {
            ParsedActPayload::Semantic(_) => true,
            ParsedActPayload::Action(a) => matches!(
                a,
                Action::Wait { .. }
                    | Action::Inspect { .. }
                    | Action::Annotate { .. }
                    | Action::Hold { .. }
                    | Action::Release
                    | Action::ReleaseAll
            ),
            ParsedActPayload::Sequence(seq) => {
                seq.steps.iter().all(|s| matches!(s, Action::Wait { .. }))
            }
        };
        if disallowed {
            return Err(ErrorData::invalid_params(
                "return_observation is not supported for wait-only, inspect, annotate, hold, release, or semantic_action",
                None,
            ));
        }
    }
    Ok(())
}

fn active_windows_match(a: &ActiveWindowInfo, b: &ActiveWindowInfo) -> bool {
    match (
        a.app_id.as_deref().filter(|s| !s.trim().is_empty()),
        b.app_id.as_deref().filter(|s| !s.trim().is_empty()),
    ) {
        (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
        _ => match (
            a.title.as_deref().filter(|s| !s.trim().is_empty()),
            b.title.as_deref().filter(|s| !s.trim().is_empty()),
        ) {
            (Some(x), Some(y)) => x == y,
            _ => a.surface_id.is_some() && a.surface_id == b.surface_id,
        },
    }
}

fn rewrite_target_node(
    target: &mut Target,
    sel: &SemanticSelection,
    vt: &deskdive_core::ViewportTransform,
) -> Result<Option<NormalizedRect>, ErrorData> {
    let Target::Node(id) = *target else {
        return Ok(None);
    };
    let Some(&bounds) = sel.nodes.get(&id) else {
        return Err(ErrorData::invalid_params("stale_context", None));
    };
    let (pt, rect) = node_bounds_to_point_and_rect(bounds, vt)?;
    *target = Target::Point(pt);
    Ok(Some(rect))
}

fn rewrite_action_nodes(
    action: &mut Action,
    sel: &SemanticSelection,
    vt: &deskdive_core::ViewportTransform,
) -> Result<Option<NormalizedRect>, ErrorData> {
    match action {
        Action::Move { target }
        | Action::Click { target, .. }
        | Action::Scroll { target, .. }
        | Action::Inspect {
            target: Some(target),
        } => rewrite_target_node(target, sel, vt),
        Action::Drag { from, to } => {
            let r1 = rewrite_target_node(from, sel, vt)?;
            let r2 = rewrite_target_node(to, sel, vt)?;
            Ok(r1.or(r2))
        }
        _ => Ok(None),
    }
}

fn referenced_nodes(payload: &ParsedActPayload) -> Vec<u64> {
    let mut node_ids = Vec::new();
    match payload {
        ParsedActPayload::Action(a) => collect_action_nodes(a, &mut node_ids),
        ParsedActPayload::Sequence(seq) => {
            for s in &seq.steps {
                collect_action_nodes(s, &mut node_ids);
            }
        }
        ParsedActPayload::Semantic(_) => {}
    }
    node_ids
}

// A bare node from the previous selection can still have a more precise refusal.
// Use fresh, privacy-checked semantics for diagnostics only. Never return a target.
async fn reject_expired_nodes(
    ctx: &McpRuntimeContext,
    epoch: u64,
    ids: &[u64],
    request_id: Option<RequestId>,
) -> Result<CallToolResult, ErrorData> {
    let stale = || ErrorData::invalid_params("stale_context", None);
    let view = ctx
        .lock_view()?
        .clone()
        .filter(|v| ids.iter().all(|id| v.expired_node_ids.contains(id)))
        .ok_or_else(stale)?;
    drop(ctx.current_owner(epoch)?);
    let mut sem = query_semantics_async(
        &ctx.desktop,
        SemanticsRequest {
            task_reference: None,
            target: None,
            max_candidates: 64,
            timeout_ms: 200,
        },
    )
    .await
    .map_err(|_| stale())?;
    let owner = ctx.current_owner(epoch)?;
    if sem.error.is_some()
        || owner.timeline.latest_observation().map(|o| o.id) != Some(view.observation.id)
        || owner.boundaries.mask_semantics(&mut sem)
        || sem.active_window.is_none()
        || sem.active_window != view.observation.active_window
    {
        return Err(stale());
    }
    for id in ids {
        let node = sem
            .nodes
            .iter()
            .find(|n| n.node_id == *id)
            .ok_or_else(stale)?;
        let (point, _) = node_bounds_to_point_and_rect(node.bounds, &view.observation.transform)?;
        if owner.boundaries.is_blocked_point(point) {
            return Ok(err_json(json!({
                "status": "boundary_blocked",
                "request_id": request_id.map(|r| r.0.to_string()),
                "reason": "point lies in blocked_region",
                "native_wayland": ctx.native_wayland,
            })));
        }
    }
    Err(stale())
}

async fn resolve_node_targets_and_rect(
    ctx: &Arc<McpRuntimeContext>,
    payload: &mut ParsedActPayload,
    sel: &SemanticSelection,
) -> Result<(Option<NormalizedRect>, Option<ActiveWindowInfo>), ErrorData> {
    let existing_view = ctx.lock_view()?.clone();
    if let (Some(obs_id), Some(rev)) = (sel.observation_id, sel.scene_revision) {
        let Some(lv) = existing_view.as_ref() else {
            return Err(ErrorData::invalid_params("stale_context", None));
        };
        if obs_id != lv.observation.id || rev != lv.observation.scene_revision {
            return Err(ErrorData::invalid_params("stale_context", None));
        }
    }
    let (vt, refreshed_win) = if let Some(lv) = existing_view {
        (lv.observation.transform, None)
    } else {
        let capture = ctx.capture(CaptureRequest::full(None, false)).await;
        let mut owner = ctx.lock_owner()?;
        if ctx.lock_view()?.is_some() {
            return Err(ErrorData::invalid_params("stale_context", None));
        }
        let (outcome, _) = capture_for_owner(&mut owner, capture);
        let CaptureOutcome::Ok(delivered) = outcome else {
            return Err(ErrorData::invalid_params("stale_context", None));
        };
        let win = delivered.active_window.clone();
        let vt = delivered.transform.clone();
        *ctx.lock_view()? = Some(SentView {
            observation: delivered,
            expired_node_ids: Vec::new(),
            cropped: false,
            view_correlation: None,
        });
        (vt, win)
    };

    let target_rect = match payload {
        ParsedActPayload::Action(a) => rewrite_action_nodes(a, sel, &vt)?,
        ParsedActPayload::Sequence(seq) => {
            let mut first_rect = None;
            for s in &mut seq.steps {
                if let Some(r) = rewrite_action_nodes(s, sel, &vt)?
                    && first_rect.is_none()
                {
                    first_rect = Some(r);
                }
            }
            first_rect
        }
        ParsedActPayload::Semantic(_) => None,
    };
    Ok((target_rect, refreshed_win))
}

fn collect_action_nodes(action: &Action, out: &mut Vec<u64>) {
    match action {
        Action::Move { target }
        | Action::Click { target, .. }
        | Action::Scroll { target, .. }
        | Action::Inspect {
            target: Some(target),
        } => {
            if let Target::Node(n) = target {
                out.push(*n);
            }
        }
        Action::Drag { from, to } => {
            if let Target::Node(n) = from {
                out.push(*n);
            }
            if let Target::Node(n) = to {
                out.push(*n);
            }
        }
        _ => {}
    }
}
