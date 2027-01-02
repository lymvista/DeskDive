//! Six-tool Stdio MCP server with full parity:
//! `desktop_observe`, `desktop_act`, `overlay_annotate`, `session_status`,
//! `session_resume`, and `session_stop`.
//!
//! Operational logs stay strictly on `stderr`; held input releases independently
//! of `stdout`; shutdown completes within a bounded timeout even when `stdin` stays
//! open or `stdout` stalls.

use crate::memory::sha256_bytes;
use crate::tool_codec::{CoordinateUnit, encode_base64, normalize_point};
use deskdive_core::{
    Action, ActionEnvelope, ActionSequence, ActiveWindowInfo, CaptureOutcome, CaptureRequest,
    CoordinateSpace, DesktopInput, DesktopPerception, EffectDisposition, ExecutionMode, HoldInputs,
    InputOutcome, MAX_BLOCK_STEPS, MAX_RENEWABLE_HOLD_MS, MAX_WORKFLOW_BYTES,
    MAX_WORKFLOW_CHECKPOINTS, MAX_WORKFLOW_CHORD_KEYS, MAX_WORKFLOW_CLICK_COUNT,
    MAX_WORKFLOW_IMAGES, MAX_WORKFLOW_JPEG_BYTES, MAX_WORKFLOW_STEPS, MAX_WORKFLOW_TEXT_SCALARS,
    MAX_WORKFLOW_WAIT_MS, MouseButton, NormalizedPoint, NormalizedRect, Observation,
    ObservationRef, OverlayShape, Owner, OwnerCommand, OwnerEvent, OwnerReject, PixelRect,
    PostActionMode, ReleaseOutcome, RequestId, RequestScope, RequestState, SemanticAction,
    SemanticIntent, SemanticsRequest, SessionClock, SessionPhase, StepTiming, Target,
    ViewportTransform, WORKFLOW_DEADLINE_SECS,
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
use std::sync::{Arc, Mutex};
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
    fn new(ctx: &'a McpRuntimeContext) -> Self {
        if let Ok(owner) = ctx.owner.lock() {
            ctx.active_actions.fetch_add(1, Ordering::AcqRel);
            ctx.sync_takeover_armed_locked(&owner);
        } else {
            ctx.active_actions.fetch_add(1, Ordering::AcqRel);
        }
        Self(ctx)
    }
}

impl Drop for ActiveActionGuard<'_> {
    fn drop(&mut self) {
        if let Ok(owner) = self.0.owner.lock() {
            self.0.active_actions.fetch_sub(1, Ordering::AcqRel);
            self.0.sync_takeover_armed_locked(&owner);
        } else {
            self.0.active_actions.fetch_sub(1, Ordering::AcqRel);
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
    pub input: Arc<dyn DesktopInput>,
    pub perception: Arc<dyn DesktopPerception>,
    pub on_overlay: OverlayCallback,
    pub on_halt_audio: HaltAudioCallback,
    pub fixture_observation: Option<Observation>,
    pub attach_only: bool,
    last_view: Mutex<Option<SentView>>,
    semantic_selection: Mutex<Option<SemanticSelection>>,
    pending_commands: Mutex<VecDeque<Value>>,
    stop_tx: watch::Sender<bool>,
    stopped: Arc<AtomicBool>,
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
        let now_us = clock.now_us();
        let initial_view = owner
            .timeline
            .latest_observation
            .clone()
            .map(|obs| SentView {
                cropped: obs.roi.is_some(),
                view_correlation: None,
                observation: obs,
            });
        let (stop_tx, _) = watch::channel(false);
        input.set_takeover_armed(false);
        Arc::new(Self {
            instance_id: format!("pid-{}", std::process::id()),
            session_id: format!("mcp-{now_us}"),
            owner: Arc::new(Mutex::new(owner)),
            clock,
            input,
            perception,
            on_overlay,
            on_halt_audio,
            fixture_observation,
            attach_only,
            last_view: Mutex::new(initial_view),
            semantic_selection: Mutex::new(None),
            pending_commands: Mutex::new(VecDeque::new()),
            stop_tx,
            stopped: Arc::new(AtomicBool::new(false)),
            epoch_notify: tokio::sync::Notify::new(),
            seq_counter: AtomicU64::new(1),
            active_actions: AtomicUsize::new(0),
            releases_in_flight: AtomicUsize::new(0),
        })
    }

    pub fn subscribe_stop(&self) -> watch::Receiver<bool> {
        self.stop_tx.subscribe()
    }

    fn is_takeover_armed_locked(&self, owner: &Owner) -> bool {
        owner.phase == SessionPhase::Open
            && owner.gate == deskdive_core::InputGate::Live
            && !self.stopped.load(Ordering::Acquire)
            && (self.active_actions.load(Ordering::Acquire) > 0
                || owner.press_edge != deskdive_core::PressEdgeState::Clear)
    }

    pub fn is_takeover_armed(&self) -> bool {
        self.owner
            .lock()
            .is_ok_and(|o| self.is_takeover_armed_locked(&o))
    }

    fn sync_takeover_armed_locked(&self, owner: &Owner) {
        self.input
            .set_takeover_armed(self.is_takeover_armed_locked(owner));
    }

    pub fn request_rearm_from_local_ipc(&self) -> Result<String, String> {
        let mut owner = self
            .owner
            .lock()
            .map_err(|_| "owner mutex poisoned".to_string())?;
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
        let expected_press = if let Ok(mut owner) = self.owner.lock() {
            let expected = owner.active_press_effect();
            let _ = owner.handle(event);
            self.sync_takeover_armed_locked(&owner);
            expected
        } else {
            None
        };
        self.epoch_notify.notify_waiters();
        (self.on_halt_audio)();
        let release = self.input.emergency_release();
        if let Ok(mut owner) = self.owner.lock() {
            let _ = owner.settle_matched_emergency_release(expected_press, release.clone());
            self.sync_takeover_armed_locked(&owner);
        }
        if stop_stdio {
            let _ = self.stop_tx.send(true);
        }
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
        self.finish_fence_and_release(OwnerEvent::SessionStop, true)
    }

    pub fn queue_hud_command(&self, cmd: Value) {
        if let Ok(mut q) = self.pending_commands.lock() {
            q.push_back(cmd);
        }
    }

    fn request_scope(&self, epoch: u64) -> RequestScope {
        RequestScope {
            instance_id: self.instance_id.clone(),
            session_id: self.session_id.clone(),
            client_id: if self.attach_only {
                "mcp-attach".to_string()
            } else {
                "mcp".to_string()
            },
            turn_id: epoch,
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

    fn current_view_ref(&self) -> Option<ObservationRef> {
        if let Ok(guard) = self.last_view.lock()
            && let Some(v) = guard.as_ref()
        {
            return Some(v.observation.as_ref());
        }
        self.owner.lock().ok().and_then(|o| {
            o.timeline
                .latest_observation
                .as_ref()
                .map(Observation::as_ref)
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
            "desktop_act" => handle_act(&self.ctx, args).await,
            "overlay_annotate" => handle_annotate(&self.ctx, args).await,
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
            let _ = ctx.request_stop_externally();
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
            // Ensure held input is already released before touching stdout/shutdown.
            let _ = ctx.input.emergency_release();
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
    let point = json!({
        "type":"object","required":["x","y"],
        "properties":{"x":{"type":"number","minimum":0,"maximum":1},"y":{"type":"number","minimum":0,"maximum":1}}
    });
    let target = json!({
        "type":"object","minProperties":1,"maxProperties":1,"additionalProperties":false,
        "properties":{"point":point,"query":text,"node":{"type":"integer","minimum":0}}
    });
    let rect = json!({
        "type":"object","required":["x","y","width","height"],
        "properties":{"x":{"type":"integer"},"y":{"type":"integer"},"width":pos,"height":pos}
    });
    let envelope = json!({
        "type":"object","required":["session_id","generation_id","seq","command_id","scene_revision"],
        "properties":{
            "session_id":text,"generation_id":num,"seq":num,"command_id":text,
            "observation_id":{"type":["integer","null"]},"scene_revision":num
        }
    });
    let source_ref = json!({
        "type":"object",
        "properties":{"surface_id":num,"observation_id":num}
    });
    let circle = json!({"type":"object","required":["center","radius_px"],"properties":{"center":point,"radius_px":{"type":"number","exclusiveMinimum":0}}});
    let box_shape = json!({"type":"object","required":["bounds"],"properties":{"bounds":rect}});
    let arrow =
        json!({"type":"object","required":["from","to"],"properties":{"from":point,"to":point}});
    let label =
        json!({"type":"object","required":["at","text"],"properties":{"at":point,"text":text}});
    let shape = json!({
        "type":"object","minProperties":1,"maxProperties":1,"additionalProperties":false,
        "properties":{
            "circle":circle,
            "box":box_shape,
            "normalized_rect":{"type":"object","required":["top_left","bottom_right"],"properties":{"top_left":point,"bottom_right":point},"additionalProperties":false},
            "arrow":arrow,
            "label":label
        }
    });
    let action = json!({
        "type":"object","minProperties":1,"maxProperties":1,
        "properties":{
            "text":{"type":"string"},
            "key":{"type":"object","required":["chord"],"properties":{"chord":{"type":"array","items":text,"minItems":1}}},
            "click":{"type":"object","required":["target"],"properties":{"target":target,"button":{"type":"string","enum":["left","right","middle"]},"count":{"type":"integer","minimum":1,"maximum":255}}},
            "move":{"type":"object","required":["target"],"properties":{"target":target}},
            "drag":{"type":"object","required":["from","to"],"properties":{"from":target,"to":target}},
            "scroll":{"type":"object","required":["target","delta"],"properties":{"target":target,"delta":{"type":"integer"}}},
            "inspect":{"type":"object","properties":{"target":target}},
            "wait":{"type":"object","properties":{"secs":num,"nanos":num,"ms":num,"duration_ms":num}},
            "hold":{"type":"object","required":["duration_ms","inputs"],"properties":{
                "duration_ms":{"type":"integer","minimum":1,"maximum":MAX_RENEWABLE_HOLD_MS},
                "inputs":{"type":"object"}
            }},
            "release":{"type":"object"},
            "release_all":{"type":"object"},
            "circle":circle,"box":box_shape,"arrow":arrow,"label":label
        }
    });
    let elementary = json!({
        "type":"object","minProperties":1,"maxProperties":1,
        "properties":{
            "move":{"type":"object","required":["target"],"properties":{"target":target}},
            "click":{"type":"object","required":["target"],"properties":{"target":target,"button":{"type":"string","enum":["left","right","middle"]},"count":{"type":"integer","minimum":1,"maximum":MAX_WORKFLOW_CLICK_COUNT}}},
            "scroll":{"type":"object","required":["target","delta"],"properties":{"target":target,"delta":{"type":"integer","minimum":-20,"maximum":20,"not":{"const":0}}}},
            "type_text":{"type":"object","required":["text"],"properties":{"text":{"type":"string","minLength":1,"maxLength":MAX_WORKFLOW_TEXT_SCALARS}}},
            "press_key":{"type":"object","required":["chord"],"properties":{"chord":{"type":"array","minItems":1,"maxItems":MAX_WORKFLOW_CHORD_KEYS,"items":{"type":"string"}}}},
            "wait":{"type":"object","required":["ms"],"properties":{"ms":{"type":"integer","minimum":0,"maximum":MAX_WORKFLOW_WAIT_MS}}}
        }
    });
    let legacy_block =
        json!({"type":"array","items":elementary,"minItems":1,"maxItems":MAX_BLOCK_STEPS});
    let block = json!({
        "oneOf":[
            legacy_block,
            {
                "type":"object","required":["steps","timing"],"additionalProperties":false,
                "properties":{
                    "steps":legacy_block,
                    "timing":{
                        "type":"array","minItems":1,"maxItems":MAX_BLOCK_STEPS,
                        "items":{
                            "type":"object","required":["expiry_ms"],"additionalProperties":false,
                            "properties":{
                                "offset_ms":{"type":"integer","minimum":0,"default":0},
                                "expiry_ms":{"type":"integer","minimum":1,"maximum":12000}
                            }
                        }
                    }
                }
            }
        ]
    });
    let workflow = json!({
        "type":"object","required":["steps"],"additionalProperties":false,
        "properties":{
            "steps":{"type":"array","minItems":1,"maxItems":MAX_WORKFLOW_STEPS,"items":elementary},
            "checkpoints":{"type":"array","items":{"type":"integer","minimum":1,"maximum":MAX_WORKFLOW_STEPS - 1},"maxItems":MAX_WORKFLOW_CHECKPOINTS,"uniqueItems":true}
        }
    });
    let update = json!({
        "type":"object","minProperties":1,"maxProperties":1,"additionalProperties":false,
        "properties":{
            "ready":action,
            "block":block,
            "semantic_action":{
                "type":"object","required":["intent","target","expected_effect"],"additionalProperties":false,
                "properties":{
                    "intent":{"type":"string","enum":["open_url","launch_app","focus_window","clipboard_paste"]},
                    "target":text,
                    "expected_effect":text
                }
            }
        }
    });
    let empty = json!({"type":"object","properties":{},"additionalProperties":false});

    vec![
        tool_from_json(
            "desktop_observe",
            "Capture a HUD-free JPEG. Optional roi crops virtual desktop pixels before max_size scaling. Keep using full source bounds for normalized desktop_act points.",
            json!({
                "type":"object","additionalProperties":false,
                "properties":{
                    "monitor_id":text,
                    "include_image":{"type":"boolean","default":true},
                    "task_reference":text,
                    "source":source_ref,
                    "max_size":{"type":"array","items":pos,"minItems":2,"maxItems":2},
                    "roi":rect,
                    "since_observation_id":num
                }
            }),
        ),
        tool_from_json(
            "desktop_act",
            "Submit one action, update or guarded workflow using the latest delivered observation.",
            json!({
                "type":"object","additionalProperties":false,
                "oneOf":[{"required":["action"]},{"required":["update"]},{"required":["workflow"]}],
                "properties":{
                    "envelope":envelope,
                    "action":action,
                    "update":update,
                    "workflow":workflow,
                    "coordinates":{"type":["string","object"],"properties":{"view_normalized":id_schema}},
                    "view_correlation":{"type":"string"},
                    "sampled_mono_us":id_schema,
                    "request_id":id_schema,
                    "post_action":{"type":"string","enum":["automatic","client_managed"],"default":"automatic"},
                    "return_observation":{"type":"boolean","default":false}
                }
            }),
        ),
        tool_from_json(
            "overlay_annotate",
            "Append shapes on the captured desktop, including in Guide. An empty list clears the canvas.",
            json!({
                "type":"object","required":["shapes"],"additionalProperties":false,
                "properties":{"envelope":envelope,"base_revision":num,"request_id":id_schema,"shapes":{"type":"array","items":shape}}
            }),
        ),
        tool_from_json(
            "session_status",
            "Read session state, look up a result, or take a HUD command addressed to this client.",
            json!({
                "type":"object","additionalProperties":false,
                "properties":{
                    "get_result":id_schema,
                    "wait_ms":{"type":"integer","minimum":0,"maximum":MAX_WAIT_MS,"default":0},
                    "take_command":{"type":"boolean","const":true},
                    "request_id":id_schema
                }
            }),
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

fn reject_unknown_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), ErrorData> {
    for k in obj.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(ErrorData::invalid_params(
                format!("unknown parameter `{k}`"),
                None,
            ));
        }
    }
    Ok(())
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

fn parse_optional_envelope(v: Option<&Value>) -> Result<Option<ActionEnvelope>, ErrorData> {
    let Some(val) = v else {
        return Ok(None);
    };
    let env: ActionEnvelope = serde_json::from_value(val.clone())
        .map_err(|e| ErrorData::invalid_params(format!("invalid envelope: {e}"), None))?;
    Ok(Some(env))
}

fn parse_pixel_rect(v: &Value) -> Result<PixelRect, ErrorData> {
    let obj = v
        .as_object()
        .ok_or_else(|| ErrorData::invalid_params("rect must be an object", None))?;
    reject_unknown_keys(obj, &["x", "y", "width", "height"])?;
    let x = obj
        .get("x")
        .and_then(Value::as_i64)
        .and_then(|n| i32::try_from(n).ok())
        .ok_or_else(|| ErrorData::invalid_params("invalid rect.x", None))?;
    let y = obj
        .get("y")
        .and_then(Value::as_i64)
        .and_then(|n| i32::try_from(n).ok())
        .ok_or_else(|| ErrorData::invalid_params("invalid rect.y", None))?;
    let width = obj
        .get("width")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&w| w > 0)
        .ok_or_else(|| ErrorData::invalid_params("rect.width must be >= 1", None))?;
    let height = obj
        .get("height")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&h| h > 0)
        .ok_or_else(|| ErrorData::invalid_params("rect.height must be >= 1", None))?;
    Ok(PixelRect {
        x,
        y,
        width,
        height,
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
    let obj = args
        .as_object()
        .ok_or_else(|| ErrorData::invalid_params("Expected an arguments object", None))?;
    reject_unknown_keys(
        obj,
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

    let include_image = match obj.get("include_image") {
        None => true,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| ErrorData::invalid_params("include_image must be boolean", None))?,
    };
    let monitor_id = match obj.get("monitor_id") {
        None => None,
        Some(v) => {
            let s = v
                .as_str()
                .ok_or_else(|| ErrorData::invalid_params("monitor_id must be string", None))?;
            if s.trim().is_empty() {
                return Err(ErrorData::invalid_params(
                    "monitor_id cannot be empty",
                    None,
                ));
            }
            Some(s.to_string())
        }
    };
    let task_reference = match obj.get("task_reference") {
        None => None,
        Some(v) => {
            let s = v
                .as_str()
                .ok_or_else(|| ErrorData::invalid_params("task_reference must be string", None))?;
            if include_image || s.trim().is_empty() {
                return Err(ErrorData::invalid_params(
                    "A nonblank task_reference requires include_image=false",
                    None,
                ));
            }
            Some(s.to_string())
        }
    };
    let roi = obj.get("roi").map(parse_pixel_rect).transpose()?;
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
    if obj.contains_key("source")
        && (roi.is_none() || monitor_id.is_some() || since_observation_id.is_some())
    {
        return Err(ErrorData::invalid_params(
            "A source crop requires only roi and optional max_size",
            None,
        ));
    }

    {
        let owner = ctx
            .owner
            .lock()
            .map_err(|_| ErrorData::internal_error("owner mutex poisoned", None))?;
        if owner.phase != SessionPhase::Open {
            return Ok(err_json(json!({
                "status": "blocked",
                "phase": owner.phase,
                "reason": "session is paused or closed"
            })));
        }
    }

    if !include_image {
        let mut sem = query_semantics_async(
            ctx,
            SemanticsRequest {
                task_reference: task_reference.clone(),
                target: None,
                max_candidates: if task_reference.is_some() { 12 } else { 64 },
                timeout_ms: 800,
            },
        )
        .await?;
        let mut nodes = sem.nodes;
        let privacy_masked = ctx
            .owner
            .lock()
            .is_ok_and(|o| o.boundaries.is_window_private(sem.active_window.as_ref()));
        if privacy_masked {
            nodes.clear();
            if let Some(ref mut w) = sem.active_window {
                w.title = None;
            }
            if let Ok(mut sel) = ctx.semantic_selection.lock() {
                *sel = None;
            }
        } else if let Some(ref query) = task_reference {
            let needle = query.to_ascii_lowercase();
            nodes.retain(|n| n.name.to_ascii_lowercase().contains(&needle));
            if nodes.len() > 12 {
                nodes.truncate(12);
            }
        }
        let (has_last_view, last_obs_id, scene_rev, last_win, last_corr) = {
            let lv = ctx
                .last_view
                .lock()
                .map_err(|_| ErrorData::internal_error("view mutex poisoned", None))?;
            lv.as_ref().map_or((false, 0, 1, None, None), |v| {
                (
                    true,
                    v.observation.id,
                    v.observation.scene_revision,
                    v.observation.active_window.clone(),
                    v.view_correlation.clone(),
                )
            })
        };
        let win_matches = match (&last_win, &sem.active_window) {
            (Some(a), Some(b)) => active_windows_match(a, b),
            _ => false,
        };
        let view_corr = if win_matches && !privacy_masked {
            last_corr
        } else {
            None
        };
        if !privacy_masked && let Ok(mut sel) = ctx.semantic_selection.lock() {
            *sel = Some(SemanticSelection {
                view_correlation: view_corr.clone(),
                sampled_mono_us: sem.sampled_mono_us,
                observation_id: has_last_view.then_some(last_obs_id),
                scene_revision: has_last_view.then_some(scene_rev),
                nodes: nodes.iter().map(|n| (n.node_id, n.bounds)).collect(),
            });
        }
        let mut out = json!({
            "sampled_mono_us": sem.sampled_mono_us.to_string(),
            "active_window": sem.active_window,
            "candidates": nodes,
            "partial": sem.partial,
            "error": sem.error,
        });
        if privacy_masked {
            out["privacy_masked"] = json!(true);
        }
        if let Some(corr) = view_corr {
            out["view_correlation"] = json!(corr);
        }
        return Ok(ok_json(out));
    }

    let cap_req = CaptureRequest {
        monitor_id: monitor_id.clone(),
        roi,
        max_size,
        min_acquired_at_us: None,
        include_image: true,
    };

    let perception = Arc::clone(&ctx.perception);
    let cap_outcome = tokio::task::spawn_blocking(move || perception.capture(cap_req))
        .await
        .map_err(|e| ErrorData::internal_error(format!("capture task failed: {e}"), None))?;
    let outcome = match cap_outcome {
        CaptureOutcome::Ok(obs) => CaptureOutcome::Ok(obs),
        CaptureOutcome::Unchanged { observation_id } => {
            CaptureOutcome::Unchanged { observation_id }
        }
        CaptureOutcome::Failed { reason } => {
            if let Some(mut fx) = ctx.fixture_observation.clone() {
                if let Some(m) = monitor_id.clone() {
                    fx.transform.monitor_id = m;
                }
                if let Some(r) = roi {
                    fx.roi = Some(r);
                }
                CaptureOutcome::Ok(fx)
            } else {
                return Ok(err_json(json!({
                    "status": "capture_failed",
                    "reason": reason
                })));
            }
        }
    };

    match outcome {
        CaptureOutcome::Unchanged { observation_id } => {
            let mut owner = ctx
                .owner
                .lock()
                .map_err(|_| ErrorData::internal_error("owner mutex poisoned", None))?;
            let mut env = ctx.next_envelope(&owner);
            env["observation_id"] = json!(observation_id);
            let last_corr = ctx
                .last_view
                .lock()
                .ok()
                .and_then(|g| g.as_ref().and_then(|v| v.view_correlation.clone()));
            let _ = &mut *owner;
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
        CaptureOutcome::Ok(obs) => {
            let mut owner = ctx
                .owner
                .lock()
                .map_err(|_| ErrorData::internal_error("owner mutex poisoned", None))?;
            let delivered = record_masked_obs(&mut owner, obs);
            let env = ctx.next_envelope(&owner);
            let corr = delivered.encoded.as_ref().map(|_| {
                stable_correlation_id(
                    delivered.id ^ (delivered.scene_revision << 16) ^ ctx.clock.now_us(),
                )
            });
            if let Ok(mut sel) = ctx.semantic_selection.lock() {
                *sel = None;
            }
            let cropped = roi.is_some();
            if let Ok(mut lv) = ctx.last_view.lock() {
                *lv = Some(SentView {
                    observation: delivered.clone(),
                    cropped,
                    view_correlation: corr.clone(),
                });
            }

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

enum ParsedActPayload {
    Action(Action),
    Sequence(ActionSequence),
    Semantic(SemanticAction),
}

async fn handle_act(
    ctx: &Arc<McpRuntimeContext>,
    args: Value,
) -> Result<CallToolResult, ErrorData> {
    let obj = args
        .as_object()
        .ok_or_else(|| ErrorData::invalid_params("Expected an arguments object", None))?;
    reject_unknown_keys(
        obj,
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
        ],
    )?;

    let variant_count = ["action", "update", "workflow"]
        .iter()
        .filter(|&&k| obj.contains_key(k))
        .count();
    if variant_count != 1 {
        return Err(ErrorData::invalid_params(
            "Expected exactly one of `action`, `update`, or `workflow`",
            None,
        ));
    }

    let request_id = obj.get("request_id").map(parse_request_id).transpose()?;
    let envelope = parse_optional_envelope(obj.get("envelope"))?;
    let view_correlation = obj
        .get("view_correlation")
        .map(|v| {
            v.as_str()
                .map(str::to_string)
                .ok_or_else(|| ErrorData::invalid_params("view_correlation must be string", None))
        })
        .transpose()?;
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
    let post_action = match obj.get("post_action") {
        None => PostActionMode::Automatic,
        Some(v) => match v.as_str() {
            Some("automatic") => PostActionMode::Automatic,
            Some("client_managed") => PostActionMode::ClientManaged,
            _ => {
                return Err(ErrorData::invalid_params(
                    "post_action must be `automatic` or `client_managed`",
                    None,
                ));
            }
        },
    };
    let return_observation = match obj.get("return_observation") {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| ErrorData::invalid_params("return_observation must be boolean", None))?,
    };
    let coordinates = parse_mcp_coordinates(obj.get("coordinates"))?;

    let observed_view = ctx.current_view_ref();
    let view_ref = observed_view.clone().unwrap_or_else(default_obs_ref);
    if let CoordinateSpace::ViewNormalized { view_id } = coordinates
        && (request_id.is_none() || view_id != view_ref.observation_id)
    {
        return Err(ErrorData::invalid_params(
            "view_normalized coordinates require request_id and matching latest observation_id",
            None,
        ));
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

    let (is_cropped, mut current_active_window, current_scene_rev) = {
        let lv = ctx
            .last_view
            .lock()
            .map_err(|_| ErrorData::internal_error("view mutex poisoned", None))?;
        match lv.as_ref() {
            Some(v) => (
                v.cropped,
                v.observation.active_window.clone(),
                v.observation.scene_revision,
            ),
            None => (false, None, 1),
        }
    };
    if let Some(env) = &envelope
        && (env.session_id != ctx.session_id || env.scene_revision != current_scene_rev)
    {
        return Err(ErrorData::invalid_params("stale_context", None));
    }
    if (is_workflow || return_observation) && is_cropped {
        return Err(ErrorData::invalid_params(
            "Full uncropped observation required before workflow or return_observation",
            None,
        ));
    }

    let payload = if let Some(act_val) = obj.get("action") {
        ParsedActPayload::Action(parse_mcp_action(&view_ref, coordinates, act_val)?)
    } else if let Some(upd_val) = obj.get("update") {
        parse_mcp_update(&view_ref, coordinates, upd_val)?
    } else if let Some(wf_val) = obj.get("workflow") {
        ParsedActPayload::Sequence(parse_mcp_workflow(&view_ref, coordinates, wf_val)?)
    } else {
        unreachable!()
    };

    validate_post_action_and_return_obs(&payload, post_action, return_observation)?;
    let (payload, target_rect, refreshed_win) =
        resolve_node_targets_and_rect(ctx, payload, view_correlation.as_deref(), sampled_mono_us)
            .await?;
    if refreshed_win.is_some() {
        current_active_window = refreshed_win;
    }

    let mut canonical_obj = obj.clone();
    canonical_obj.remove("envelope");
    let digest = format!(
        "{:02x?}",
        sha256_bytes(&serde_json::to_vec(&Value::Object(canonical_obj)).unwrap_or_default())
    );

    let (cmds, scope, native_wayland, exec_mode, action_epoch) = {
        let mut owner = ctx
            .owner
            .lock()
            .map_err(|_| ErrorData::internal_error("owner mutex poisoned", None))?;
        let scope = ctx.request_scope(owner.basis.epoch);
        let basis = owner.basis;
        let cmds = match &payload {
            ParsedActPayload::Action(action) => owner.handle(OwnerEvent::SubmitAction {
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
            }),
            ParsedActPayload::Sequence(seq) => owner.handle(OwnerEvent::SubmitSequence {
                source: deskdive_core::ProposalSource::Mcp,
                basis,
                request_id,
                scope: Some(scope.clone()),
                payload_digest: digest.clone(),
                sequence: seq.clone(),
                active_window: current_active_window.clone(),
            }),
            ParsedActPayload::Semantic(sem) => owner.handle(OwnerEvent::SubmitSemantic {
                source: deskdive_core::ProposalSource::Mcp,
                basis,
                request_id,
                scope: Some(scope.clone()),
                payload_digest: digest.clone(),
                semantic: sem.clone(),
                active_window: current_active_window.clone(),
            }),
        };
        let nw = owner.native_wayland();
        let mode = owner.mode;
        let ep = owner.basis.epoch;
        (cmds, scope, nw, mode, ep)
    };

    // Check immediate replay / conflict / rejection before executing anything.
    for cmd in &cmds {
        if let OwnerCommand::RejectProposal { reject, .. } = cmd {
            let status_label = match reject {
                OwnerReject::IdempotencyConflict(_) => "idempotency_conflict",
                OwnerReject::UnsupportedWaylandWorkflow => "unsupported_wayland",
                OwnerReject::BoundaryBlocked(_) => "boundary_blocked",
                OwnerReject::PausedSession | OwnerReject::Fenced => "blocked",
                _ => "rejected",
            };
            return Ok(err_json(json!({
                "status": status_label,
                "request_id": request_id.map(|r| r.0.to_string()),
                "reason": reject.to_string(),
                "native_wayland": native_wayland,
            })));
        }
        if let OwnerCommand::SettleRequest {
            request_id: rid,
            state,
        } = cmd
            && !cmds.iter().any(|c| {
                matches!(
                    c,
                    OwnerCommand::DispatchInput { .. }
                        | OwnerCommand::DispatchSemantic { .. }
                        | OwnerCommand::PreviewAction { .. }
                        | OwnerCommand::RenderOverlay { .. }
                )
            })
        {
            return Ok(ok_json(json!({
                "request_id": rid.0.to_string(),
                "replayed": true,
                "state": state,
            })));
        }
    }

    if exec_mode == ExecutionMode::Plan {
        return Ok(ok_json(json!({
            "status": "planned",
            "executed": false,
            "request_id": request_id.map(|r| r.0.to_string()),
            "steps": cmds.len(),
        })));
    }

    // Execute dispatched commands (supports timed `update.block`, guarded `workflow` w/ checkpoints & foreground pin, and single actions).
    let (timing, checkpoints, foreground_pin, deadline) = match &payload {
        ParsedActPayload::Sequence(seq) => (
            seq.timing.clone(),
            seq.checkpoints.clone(),
            seq.foreground_pin,
            seq.deadline,
        ),
        _ => (
            None,
            Vec::new(),
            false,
            Duration::from_secs(WORKFLOW_DEADLINE_SECS),
        ),
    };

    let started = Instant::now();
    let mut settled_count = 0usize;
    let mut last_disposition = EffectDisposition::Applied;
    let mut last_reason: Option<String> = None;
    let mut checkpoint_images: Vec<(u8, String, Value)> = Vec::new();
    let mut dispatch_idx = 0usize;

    let has_dispatch = cmds.iter().any(|c| {
        matches!(
            c,
            OwnerCommand::DispatchInput { .. } | OwnerCommand::DispatchSemantic { .. }
        )
    });
    let _active_guard = has_dispatch.then(|| ActiveActionGuard::new(ctx));
    let mut pending_hold: Option<(deskdive_core::LogicalEffectId, u64)> = None;

    for cmd in cmds {
        match cmd {
            OwnerCommand::RenderOverlay { effect_id, shapes } => {
                if let Some(reason) = ctx
                    .owner
                    .lock()
                    .ok()
                    .and_then(|o| stale_action_reason(ctx, &o, action_epoch, false))
                {
                    last_disposition = settle_input_and_compensate(
                        ctx,
                        effect_id,
                        InputOutcome::Rejected {
                            reason: reason.to_string(),
                        },
                        &mut last_reason,
                    )
                    .await;
                    break;
                }
                let shapes_empty = shapes.is_empty();
                let receipt = run_overlay_async(ctx, observed_view.clone(), shapes).await;
                let (disp, interrupted) = settle_overlay_for_epoch(
                    ctx,
                    effect_id,
                    action_epoch,
                    shapes_empty,
                    &receipt,
                    &mut last_reason,
                );
                last_disposition = disp;
                settled_count += 1;
                if interrupted || !matches!(last_disposition, EffectDisposition::Applied) {
                    break;
                }
            }
            OwnerCommand::PreviewAction { .. } => {
                settled_count += 1;
            }
            OwnerCommand::DispatchSemantic { effect_id, action } => {
                if let Some(reason) = ctx
                    .owner
                    .lock()
                    .ok()
                    .and_then(|o| stale_action_reason(ctx, &o, action_epoch, false))
                {
                    last_disposition = settle_input_and_compensate(
                        ctx,
                        effect_id,
                        InputOutcome::Rejected {
                            reason: reason.to_string(),
                        },
                        &mut last_reason,
                    )
                    .await;
                    break;
                }
                let mut outcome = if ctx.fixture_observation.is_some() {
                    InputOutcome::Applied {
                        partial_count: None,
                    }
                } else {
                    let sem = query_semantics_async(
                        ctx,
                        SemanticsRequest {
                            task_reference: Some(action.target.clone()),
                            target: None,
                            max_candidates: 12,
                            timeout_ms: 800,
                        },
                    )
                    .await?;
                    if let Some(err) = sem.error {
                        InputOutcome::Rejected { reason: err }
                    } else {
                        InputOutcome::Applied {
                            partial_count: None,
                        }
                    }
                };
                if matches!(outcome, InputOutcome::Applied { .. })
                    && let Some(reason) = ctx
                        .owner
                        .lock()
                        .ok()
                        .and_then(|o| stale_action_reason(ctx, &o, action_epoch, false))
                {
                    outcome = InputOutcome::Rejected {
                        reason: reason.to_string(),
                    };
                }
                last_disposition =
                    settle_input_and_compensate(ctx, effect_id, outcome, &mut last_reason).await;
                settled_count += 1;
            }
            OwnerCommand::DispatchInput { effect_id, cmd } => {
                let step_no = dispatch_idx + 1;
                dispatch_idx += 1;

                let mut reject_reason: Option<String> = None;
                if let Some(ref timings) = timing
                    && let Some(t) = timings.get(step_no - 1)
                {
                    let target_offset = Duration::from_millis(t.offset_ms);
                    let elapsed = started.elapsed();
                    if elapsed < target_offset {
                        tokio::select! {
                            _ = tokio::time::sleep(target_offset - elapsed) => {}
                            _ = ctx.epoch_notify.notified() => {}
                        }
                    }
                    if started.elapsed() > Duration::from_millis(t.expiry_ms) {
                        reject_reason = Some(format!(
                            "block step {step_no} expired at {} ms",
                            t.expiry_ms
                        ));
                    }
                }
                if reject_reason.is_none() && foreground_pin && started.elapsed() >= deadline {
                    reject_reason = Some("workflow 12s deadline exceeded".to_string());
                }
                if reject_reason.is_none()
                    && foreground_pin
                    && step_no > 1
                    && ctx.fixture_observation.is_none()
                    && !foreground_window_matches(ctx, current_active_window.as_ref()).await
                {
                    reject_reason = Some("foreground window pin lost".to_string());
                }
                if reject_reason.is_none()
                    && let Some(reason) = ctx.owner.lock().ok().and_then(|o| {
                        stale_action_reason(ctx, &o, action_epoch, cmd.action.is_safety_release())
                    })
                {
                    reject_reason = Some(reason.to_string());
                }

                if let Some(reason) = reject_reason {
                    last_disposition = settle_input_and_compensate(
                        ctx,
                        effect_id,
                        InputOutcome::Rejected { reason },
                        &mut last_reason,
                    )
                    .await;
                    break;
                }

                let is_safety_release = cmd.action.is_safety_release();
                let hold_duration_ms = match cmd.action {
                    Action::Hold { duration_ms, .. } => Some(duration_ms),
                    _ => None,
                };
                let mut outcome = if let Action::Wait { duration } = cmd.action {
                    tokio::select! {
                        _ = tokio::time::sleep(duration) => {}
                        _ = ctx.epoch_notify.notified() => {}
                    }
                    if let Some(reason) = ctx
                        .owner
                        .lock()
                        .ok()
                        .and_then(|o| stale_action_reason(ctx, &o, action_epoch, false))
                    {
                        InputOutcome::Rejected {
                            reason: reason.to_string(),
                        }
                    } else {
                        InputOutcome::Applied {
                            partial_count: None,
                        }
                    }
                } else if ctx.fixture_observation.is_some() {
                    InputOutcome::Applied {
                        partial_count: None,
                    }
                } else {
                    let input = Arc::clone(&ctx.input);
                    tokio::task::spawn_blocking(move || input.inject(cmd))
                        .await
                        .map_err(|e| {
                            ErrorData::internal_error(
                                format!("input inject task failed: {e}"),
                                None,
                            )
                        })?
                };

                if !is_safety_release
                    && matches!(outcome, InputOutcome::Applied { .. })
                    && ctx.owner.lock().is_ok_and(|o| {
                        o.basis.epoch != action_epoch || ctx.stopped.load(Ordering::Acquire)
                    })
                {
                    outcome = InputOutcome::Uncertain {
                        reason: "interrupted by takeover or stop".to_string(),
                    };
                }
                let applied = matches!(outcome, InputOutcome::Applied { .. });
                if is_safety_release {
                    pending_hold = None;
                } else if applied && let Some(ms) = hold_duration_ms {
                    pending_hold = Some((effect_id, ms));
                }
                last_disposition =
                    settle_input_and_compensate(ctx, effect_id, outcome, &mut last_reason).await;
                settled_count += 1;

                let is_err = !matches!(last_disposition, EffectDisposition::Applied);
                if is_err {
                    break;
                }

                if foreground_pin
                    && let Ok(cp) = u8::try_from(step_no)
                    && checkpoints.contains(&cp)
                    && checkpoint_images.len() < MAX_WORKFLOW_IMAGES - 1
                    && let Some((meta, b64)) =
                        capture_workflow_image(ctx, false, Some(MAX_WORKFLOW_JPEG_BYTES)).await
                {
                    checkpoint_images.push((cp, b64, meta));
                }
            }
            _ => {}
        }
    }
    if let Some((hold_eff, ms)) = pending_hold
        && ctx.owner.lock().is_ok_and(|o| {
            o.press_edge == deskdive_core::PressEdgeState::Held
                && o.active_press_effect() == Some(hold_eff)
        })
    {
        let ctx_exp = Arc::clone(ctx);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            let should_release = ctx_exp
                .owner
                .lock()
                .is_ok_and(|mut o| o.expire_hold(hold_eff));
            if should_release {
                release_and_settle_matched(&ctx_exp, Some(hold_eff), true).await;
            }
        });
    }
    drop(_active_guard);

    let (status_str, failed) = match &last_disposition {
        EffectDisposition::Applied => ("executed", false),
        EffectDisposition::AppliedUnverified { .. } => ("applied_unverified", false),
        EffectDisposition::Blocked { .. } => ("blocked", true),
        EffectDisposition::Rejected { .. } => ("failed", true),
        EffectDisposition::Interrupted | EffectDisposition::Cancelled => ("interrupted", true),
    };

    let mut data = json!({
        "status": status_str,
        "steps_settled": settled_count,
        "disposition": last_disposition,
        "retryable": false,
    });
    if let Some(reason) = last_reason {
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

    let session_open = ctx
        .owner
        .lock()
        .is_ok_and(|o| o.phase == SessionPhase::Open && !ctx.stopped.load(Ordering::Acquire));
    if return_observation && !failed && session_open && images_out.len() < MAX_WORKFLOW_IMAGES {
        if let Some((obs_meta, b64)) = capture_workflow_image(ctx, true, None).await {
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

fn outcome_to_disposition(
    outcome: &InputOutcome,
    reason_out: &mut Option<String>,
) -> EffectDisposition {
    match outcome {
        InputOutcome::Applied { .. } => EffectDisposition::Applied,
        InputOutcome::Partial {
            submitted,
            expected,
            reason,
        } => {
            let msg = format!("partial({submitted}/{expected}): {reason}");
            *reason_out = Some(msg.clone());
            EffectDisposition::AppliedUnverified { reason: msg }
        }
        InputOutcome::Uncertain { reason } => {
            *reason_out = Some(reason.clone());
            EffectDisposition::AppliedUnverified {
                reason: reason.clone(),
            }
        }
        InputOutcome::Rejected { reason } | InputOutcome::UnsupportedWayland { reason } => {
            *reason_out = Some(reason.clone());
            EffectDisposition::Rejected {
                reason: reason.clone(),
            }
        }
    }
}

async fn query_semantics_async(
    ctx: &Arc<McpRuntimeContext>,
    req: SemanticsRequest,
) -> Result<deskdive_core::SemanticsOutcome, ErrorData> {
    let perception = Arc::clone(&ctx.perception);
    tokio::task::spawn_blocking(move || perception.semantics(req))
        .await
        .map_err(|e| ErrorData::internal_error(format!("semantics task failed: {e}"), None))
}

fn stale_action_reason(
    ctx: &McpRuntimeContext,
    owner: &Owner,
    action_epoch: u64,
    is_safety_release: bool,
) -> Option<&'static str> {
    if is_safety_release {
        return (owner.phase == SessionPhase::Closed).then_some("session closed");
    }
    if ctx.stopped.load(Ordering::Acquire) || owner.phase == SessionPhase::Closed {
        Some("session stopped")
    } else if owner.basis.epoch != action_epoch {
        Some("action superseded by takeover or stop")
    } else if owner.phase != SessionPhase::Open || owner.gate != deskdive_core::InputGate::Live {
        Some("session paused or fenced by physical takeover")
    } else {
        None
    }
}

fn record_masked_obs(owner: &mut Owner, mut obs: Observation) -> Observation {
    if let Some(prev) = owner.timeline.latest_observation.as_ref()
        && obs.id <= prev.id
    {
        obs.id = prev.id.saturating_add(1);
    }
    let _ = owner.handle(OwnerEvent::ObservationArrived {
        observation: obs.clone(),
        target_invalidated: false,
    });
    owner.timeline.latest_observation.clone().unwrap_or(obs)
}

async fn foreground_window_matches(
    ctx: &Arc<McpRuntimeContext>,
    expected: Option<&ActiveWindowInfo>,
) -> bool {
    let Some(exp) = expected else {
        return true;
    };
    let Ok(sem) = query_semantics_async(
        ctx,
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
        None => true,
    }
}

async fn release_and_settle_matched(
    ctx: &Arc<McpRuntimeContext>,
    expected_press: Option<deskdive_core::LogicalEffectId>,
    owned_only: bool,
) {
    let should_release = ctx
        .owner
        .lock()
        .is_ok_and(|o| o.active_press_effect() == expected_press);
    if !should_release {
        return;
    }
    ctx.releases_in_flight.fetch_add(1, Ordering::AcqRel);
    let _rel_guard = CounterGuard(&ctx.releases_in_flight);
    let rel = if ctx.fixture_observation.is_some() {
        ReleaseOutcome {
            held_after: 0,
            elapsed_ms: 0,
            error: None,
        }
    } else {
        let input = Arc::clone(&ctx.input);
        tokio::task::spawn_blocking(move || {
            if owned_only {
                input.release_owned_holds()
            } else {
                input.emergency_release()
            }
        })
        .await
        .unwrap_or_else(|e| ReleaseOutcome {
            held_after: 1,
            elapsed_ms: 0,
            error: Some(format!("compensating release join failed: {e}")),
        })
    };
    if let Ok(mut owner) = ctx.owner.lock() {
        let _ = owner.settle_matched_emergency_release(expected_press, rel);
        ctx.sync_takeover_armed_locked(&owner);
    }
}

async fn settle_input_and_compensate(
    ctx: &Arc<McpRuntimeContext>,
    effect_id: deskdive_core::LogicalEffectId,
    outcome: InputOutcome,
    reason_out: &mut Option<String>,
) -> EffectDisposition {
    let (need_release, expected_press) = if let Ok(mut owner) = ctx.owner.lock() {
        let expected = owner.active_press_effect();
        let cmds = owner.handle(OwnerEvent::InputSettled {
            effect_id,
            outcome: outcome.clone(),
        });
        ctx.sync_takeover_armed_locked(&owner);
        (cmds.contains(&OwnerCommand::EmergencyRelease), expected)
    } else {
        (false, None)
    };
    if need_release {
        release_and_settle_matched(ctx, expected_press, false).await;
    }
    outcome_to_disposition(&outcome, reason_out)
}

async fn capture_workflow_image(
    ctx: &Arc<McpRuntimeContext>,
    record_view: bool,
    max_bytes: Option<usize>,
) -> Option<(Value, String)> {
    let perception = Arc::clone(&ctx.perception);
    let cap_req = CaptureRequest {
        monitor_id: None,
        roi: None,
        max_size: None,
        min_acquired_at_us: None,
        include_image: true,
    };
    let mut obs = match tokio::task::spawn_blocking(move || perception.capture(cap_req))
        .await
        .ok()
    {
        Some(CaptureOutcome::Ok(o)) => o,
        _ => ctx.fixture_observation.clone()?,
    };
    let delivered = if let Ok(mut owner) = ctx.owner.lock() {
        if record_view {
            record_masked_obs(&mut owner, obs)
        } else {
            if owner
                .boundaries
                .is_window_private(obs.active_window.as_ref())
            {
                obs.encoded = None;
                if let Some(ref mut win) = obs.active_window {
                    win.title = None;
                }
            }
            obs
        }
    } else {
        return None;
    };
    if record_view && let Ok(mut lv) = ctx.last_view.lock() {
        *lv = Some(SentView {
            observation: delivered.clone(),
            cropped: false,
            view_correlation: None,
        });
    }
    let encoded = delivered.encoded.as_ref()?;
    if max_bytes.is_some_and(|lim| encoded.bytes.len() > lim) {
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

fn settle_overlay_for_epoch(
    ctx: &McpRuntimeContext,
    effect_id: deskdive_core::LogicalEffectId,
    action_epoch: u64,
    shapes_empty: bool,
    receipt: &OverlayRenderReceipt,
    reason_out: &mut Option<String>,
) -> (EffectDisposition, bool) {
    let mut outcome = overlay_receipt_to_outcome(shapes_empty, receipt);
    let mut interrupted = false;
    if let Ok(mut owner) = ctx.owner.lock() {
        interrupted = owner.basis.epoch != action_epoch
            || owner.phase != SessionPhase::Open
            || ctx.stopped.load(Ordering::Acquire);
        if interrupted && matches!(outcome, InputOutcome::Applied { .. }) {
            outcome = InputOutcome::Uncertain {
                reason: "interrupted by takeover or stop".into(),
            };
        }
        let _ = owner.handle(OwnerEvent::InputSettled {
            effect_id,
            outcome: outcome.clone(),
        });
        ctx.sync_takeover_armed_locked(&owner);
    }
    (outcome_to_disposition(&outcome, reason_out), interrupted)
}

async fn handle_annotate(
    ctx: &Arc<McpRuntimeContext>,
    args: Value,
) -> Result<CallToolResult, ErrorData> {
    let obj = args
        .as_object()
        .ok_or_else(|| ErrorData::invalid_params("Expected an arguments object", None))?;
    reject_unknown_keys(obj, &["envelope", "base_revision", "request_id", "shapes"])?;
    let _envelope = parse_optional_envelope(obj.get("envelope"))?;
    let _base_revision = obj.get("base_revision").and_then(Value::as_u64);
    let request_id = obj.get("request_id").map(parse_request_id).transpose()?;
    let shapes_arr = obj
        .get("shapes")
        .and_then(Value::as_array)
        .ok_or_else(|| ErrorData::invalid_params("`shapes` array is required", None))?;

    let observed_view = ctx.current_view_ref();
    let view_ref = observed_view.clone().unwrap_or_else(default_obs_ref);
    let mut shapes = Vec::with_capacity(shapes_arr.len());
    for item in shapes_arr {
        shapes.push(parse_overlay_shape(&view_ref, item)?);
    }
    let shape_count = shapes.len();

    let digest = format!(
        "{:02x?}",
        sha256_bytes(&serde_json::to_vec(&args).unwrap_or_default())
    );
    let last_view_window = {
        let lv = ctx
            .last_view
            .lock()
            .map_err(|_| ErrorData::internal_error("view mutex poisoned", None))?;
        lv.as_ref().map(|v| v.observation.active_window.clone())
    };
    let (cmds, action_epoch) = {
        let mut owner = ctx
            .owner
            .lock()
            .map_err(|_| ErrorData::internal_error("owner mutex poisoned", None))?;
        let active_window = match last_view_window {
            Some(win) => win,
            None => owner
                .timeline
                .latest_observation
                .as_ref()
                .and_then(|o| o.active_window.clone()),
        };
        let scope = ctx.request_scope(owner.basis.epoch);
        let basis = owner.basis;
        let cmds = owner.handle(OwnerEvent::SubmitAction {
            source: deskdive_core::ProposalSource::Mcp,
            basis,
            request_id,
            scope: Some(scope),
            payload_digest: digest,
            action: Action::Annotate { shapes },
            post_action: PostActionMode::Automatic,
            return_observation: false,
            active_window,
            target_rect: None,
        });
        (cmds, basis.epoch)
    };

    for cmd in &cmds {
        if let OwnerCommand::RejectProposal { reject, .. } = cmd {
            return Ok(err_json(json!({
                "status": if matches!(reject, OwnerReject::IdempotencyConflict(_)) {
                    "idempotency_conflict"
                } else {
                    "rejected"
                },
                "reason": reject.to_string(),
            })));
        }
        if let OwnerCommand::SettleRequest {
            request_id: rid,
            state,
        } = cmd
            && !cmds.iter().any(|c| {
                matches!(
                    c,
                    OwnerCommand::RenderOverlay { .. } | OwnerCommand::PreviewAction { .. }
                )
            })
        {
            return Ok(ok_json(json!({
                "request_id": rid.0.to_string(),
                "replayed": true,
                "state": state,
            })));
        }
    }

    let Some((effect_id, render_shapes)) = cmds.into_iter().find_map(|c| match c {
        OwnerCommand::RenderOverlay { effect_id, shapes } => Some((effect_id, shapes)),
        _ => None,
    }) else {
        return Ok(ok_json(json!({
            "status": "planned",
            "shapes": shape_count,
            "presented": false,
            "request_id": request_id.map(|r| r.0.to_string()),
        })));
    };
    if let Some(reason) = ctx
        .owner
        .lock()
        .ok()
        .and_then(|o| stale_action_reason(ctx, &o, action_epoch, false))
    {
        let mut reason_out = None;
        let _ = settle_input_and_compensate(
            ctx,
            effect_id,
            InputOutcome::Rejected {
                reason: reason.to_string(),
            },
            &mut reason_out,
        )
        .await;
        return Ok(err_json(json!({
            "status": "rejected",
            "reason": reason,
            "request_id": request_id.map(|r| r.0.to_string()),
        })));
    }
    let shapes_empty = render_shapes.is_empty();
    let receipt = run_overlay_async(ctx, observed_view, render_shapes).await;
    let mut reason_out = None;
    let (disp, interrupted) = settle_overlay_for_epoch(
        ctx,
        effect_id,
        action_epoch,
        shapes_empty,
        &receipt,
        &mut reason_out,
    );
    let status = if shapes_empty {
        if matches!(disp, EffectDisposition::Applied) {
            "cleared"
        } else {
            "applied_unverified"
        }
    } else if interrupted {
        "interrupted"
    } else {
        "annotated"
    };
    let mut out = json!({
        "status": status,
        "shapes": shape_count,
        "presented": receipt.presented,
        "disposition": disp,
        "request_id": request_id.map(|r| r.0.to_string()),
    });
    if let Some(err) = receipt.error.or(reason_out) {
        out["presentation_error"] = json!(err);
    }
    Ok(ok_json(out))
}

async fn handle_status(
    ctx: &Arc<McpRuntimeContext>,
    args: Value,
) -> Result<CallToolResult, ErrorData> {
    let obj = args
        .as_object()
        .ok_or_else(|| ErrorData::invalid_params("Expected an arguments object", None))?;
    reject_unknown_keys(
        obj,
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
                let owner = ctx
                    .owner
                    .lock()
                    .map_err(|_| ErrorData::internal_error("owner mutex poisoned", None))?;
                let scope = ctx.request_scope(owner.basis.epoch);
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
            let mut owner = ctx
                .owner
                .lock()
                .map_err(|_| ErrorData::internal_error("owner mutex poisoned", None))?;
            let scope = ctx.request_scope(owner.basis.epoch);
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

    let owner = ctx
        .owner
        .lock()
        .map_err(|_| ErrorData::internal_error("owner mutex poisoned", None))?;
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
        "native_wayland": owner.native_wayland(),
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
    let mut owner = ctx
        .owner
        .lock()
        .map_err(|_| ErrorData::internal_error("owner mutex poisoned", None))?;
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

fn parse_mcp_coordinates(val: Option<&Value>) -> Result<CoordinateSpace, ErrorData> {
    let Some(v) = val else {
        return Ok(CoordinateSpace::SourceNormalized);
    };
    if let Some(s) = v.as_str() {
        return match s {
            "source_normalized" => Ok(CoordinateSpace::SourceNormalized),
            _ => Err(ErrorData::invalid_params(
                format!("unsupported coordinate space `{s}`"),
                None,
            )),
        };
    }
    if let Some(view_id) = v.get("view_normalized").and_then(|x| {
        x.as_u64()
            .or_else(|| x.as_str().and_then(|s| s.parse::<u64>().ok()))
    }) {
        return Ok(CoordinateSpace::ViewNormalized { view_id });
    }
    Err(ErrorData::invalid_params("invalid coordinates value", None))
}

fn parse_point_obj(
    view: &ObservationRef,
    space: CoordinateSpace,
    v: &Value,
) -> Result<NormalizedPoint, ErrorData> {
    let obj = v
        .as_object()
        .ok_or_else(|| ErrorData::invalid_params("point must be {x, y}", None))?;
    let xv = obj
        .get("x")
        .ok_or_else(|| ErrorData::invalid_params("missing point.x", None))?;
    let yv = obj
        .get("y")
        .ok_or_else(|| ErrorData::invalid_params("missing point.y", None))?;
    let x = xv
        .as_f64()
        .ok_or_else(|| ErrorData::invalid_params("point.x must be number", None))?;
    let y = yv
        .as_f64()
        .ok_or_else(|| ErrorData::invalid_params("point.y must be number", None))?;
    let is_int = (xv.is_i64() || xv.is_u64()) && (yv.is_i64() || yv.is_u64());
    normalize_point(view, space, CoordinateUnit::Auto, x, y, is_int)
        .map_err(|e| ErrorData::invalid_params(e.to_string(), None))
}

fn parse_mcp_target(
    view: &ObservationRef,
    space: CoordinateSpace,
    v: &Value,
) -> Result<Target, ErrorData> {
    if let Some(s) = v.as_str() {
        return Ok(Target::Query(s.to_string()));
    }
    if let Some(n) = v.as_u64() {
        return Ok(Target::Node(n));
    }
    let obj = v
        .as_object()
        .ok_or_else(|| ErrorData::invalid_params("target must be object", None))?;
    if let Some(pt) = obj.get("point") {
        return Ok(Target::Point(parse_point_obj(view, space, pt)?));
    }
    if let Some(q) = obj.get("query").and_then(Value::as_str) {
        return Ok(Target::Query(q.to_string()));
    }
    if let Some(n) = obj
        .get("node")
        .or_else(|| obj.get("node_id"))
        .and_then(Value::as_u64)
    {
        return Ok(Target::Node(n));
    }
    if obj.contains_key("x") && obj.contains_key("y") {
        return Ok(Target::Point(parse_point_obj(view, space, v)?));
    }
    Err(ErrorData::invalid_params("invalid target object", None))
}

fn parse_button(v: Option<&Value>) -> Result<MouseButton, ErrorData> {
    match v.and_then(Value::as_str) {
        None | Some("left") => Ok(MouseButton::Left),
        Some("right") => Ok(MouseButton::Right),
        Some("middle") => Ok(MouseButton::Middle),
        Some(other) => Err(ErrorData::invalid_params(
            format!("invalid mouse button `{other}`"),
            None,
        )),
    }
}

fn parse_mcp_action(
    view: &ObservationRef,
    space: CoordinateSpace,
    val: &Value,
) -> Result<Action, ErrorData> {
    let obj = val
        .as_object()
        .ok_or_else(|| ErrorData::invalid_params("action must be an object", None))?;
    if let Some(kind) = obj.get("kind").and_then(Value::as_str) {
        return parse_action_variant(view, space, kind, val);
    }
    if obj.len() != 1 {
        return Err(ErrorData::invalid_params(
            "action object must contain exactly one action key",
            None,
        ));
    }
    let (key, inner) = obj.iter().next().expect("checked len == 1");
    parse_action_variant(view, space, key, inner)
}

fn parse_action_variant(
    view: &ObservationRef,
    space: CoordinateSpace,
    kind: &str,
    inner: &Value,
) -> Result<Action, ErrorData> {
    match kind {
        "move" => {
            let t = inner.get("target").unwrap_or(inner);
            Ok(Action::Move {
                target: parse_mcp_target(view, space, t)?,
            })
        }
        "click" => {
            let t = inner.get("target").unwrap_or(inner);
            let button = parse_button(inner.get("button"))?;
            let count = inner
                .get("count")
                .and_then(Value::as_u64)
                .map(|c| u8::try_from(c).unwrap_or(u8::MAX))
                .unwrap_or(1);
            Ok(Action::Click {
                target: parse_mcp_target(view, space, t)?,
                button,
                count,
            })
        }
        "drag" => {
            let from = inner
                .get("from")
                .ok_or_else(|| ErrorData::invalid_params("drag requires `from`", None))?;
            let to = inner
                .get("to")
                .ok_or_else(|| ErrorData::invalid_params("drag requires `to`", None))?;
            Ok(Action::Drag {
                from: parse_mcp_target(view, space, from)?,
                to: parse_mcp_target(view, space, to)?,
            })
        }
        "scroll" => {
            let t = inner.get("target").unwrap_or(inner);
            let delta = inner
                .get("delta")
                .and_then(Value::as_i64)
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(|| ErrorData::invalid_params("scroll requires integer delta", None))?;
            Ok(Action::Scroll {
                target: parse_mcp_target(view, space, t)?,
                delta,
            })
        }
        "text" | "type_text" => {
            let s = inner
                .as_str()
                .or_else(|| inner.get("text").and_then(Value::as_str))
                .or_else(|| inner.get("value").and_then(Value::as_str))
                .ok_or_else(|| ErrorData::invalid_params("text action requires string", None))?;
            Ok(Action::Text {
                value: s.to_string(),
            })
        }
        "key" | "press_key" => {
            let chord_arr = inner
                .get("chord")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    ErrorData::invalid_params("key action requires `chord` array", None)
                })?;
            let chord: Vec<String> = chord_arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            if chord.is_empty() {
                return Err(ErrorData::invalid_params("key chord cannot be empty", None));
            }
            Ok(Action::Key { chord })
        }
        "hold" => {
            let duration_ms = inner
                .get("duration_ms")
                .and_then(Value::as_u64)
                .ok_or_else(|| ErrorData::invalid_params("hold requires duration_ms", None))?;
            let inputs_val = inner
                .get("inputs")
                .ok_or_else(|| ErrorData::invalid_params("hold requires inputs", None))?;
            let inputs = if let Some(keys_obj) = inputs_val.get("keys") {
                let keys: Vec<String> = keys_obj
                    .get("keys")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                if keys.is_empty() {
                    return Err(ErrorData::invalid_params("hold.inputs.keys empty", None));
                }
                HoldInputs::Keys {
                    keys,
                    modifier: keys_obj
                        .get("modifier")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                }
            } else if let Some(btn_obj) = inputs_val.get("button") {
                let button = parse_button(btn_obj.get("button"))?;
                let anchor_val = btn_obj.get("anchor").ok_or_else(|| {
                    ErrorData::invalid_params("hold button requires anchor", None)
                })?;
                HoldInputs::Button {
                    button,
                    anchor: parse_point_obj(view, space, anchor_val)?,
                }
            } else {
                return Err(ErrorData::invalid_params("invalid hold inputs", None));
            };
            Ok(Action::Hold {
                inputs,
                duration_ms,
            })
        }
        "release" => Ok(Action::Release),
        "release_all" => Ok(Action::ReleaseAll),
        "wait" => {
            let ms = if let Some(ms) = inner
                .get("ms")
                .or_else(|| inner.get("duration_ms"))
                .and_then(Value::as_u64)
            {
                ms
            } else {
                let secs = inner.get("secs").and_then(Value::as_u64).unwrap_or(0);
                let nanos = inner.get("nanos").and_then(Value::as_u64).unwrap_or(0);
                secs.saturating_mul(1000).saturating_add(nanos / 1_000_000)
            };
            Ok(Action::Wait {
                duration: Duration::from_millis(ms),
            })
        }
        "inspect" => {
            let target = inner
                .get("target")
                .map(|t| parse_mcp_target(view, space, t))
                .transpose()?;
            Ok(Action::Inspect { target })
        }
        "circle" | "box" | "arrow" | "label" => {
            let wrapped = json!({ kind: inner });
            Ok(Action::Annotate {
                shapes: vec![parse_overlay_shape(view, &wrapped)?],
            })
        }
        other => Err(ErrorData::invalid_params(
            format!("unsupported action `{other}`"),
            None,
        )),
    }
}

fn parse_overlay_shape(view: &ObservationRef, val: &Value) -> Result<OverlayShape, ErrorData> {
    let obj = val
        .as_object()
        .ok_or_else(|| ErrorData::invalid_params("shape must be object", None))?;
    if obj.len() != 1 {
        return Err(ErrorData::invalid_params(
            "shape must have exactly one shape key",
            None,
        ));
    }
    let (key, inner) = obj.iter().next().expect("checked len == 1");
    match key.as_str() {
        "circle" => {
            let c = inner
                .get("center")
                .ok_or_else(|| ErrorData::invalid_params("circle requires center", None))?;
            let radius_px = inner
                .get("radius_px")
                .and_then(Value::as_f64)
                .filter(|&r| r > 0.0)
                .ok_or_else(|| ErrorData::invalid_params("circle requires radius_px > 0", None))?;
            Ok(OverlayShape::Circle {
                center: parse_point_obj(view, CoordinateSpace::SourceNormalized, c)?,
                radius_px,
            })
        }
        "box" => {
            let b = inner
                .get("bounds")
                .ok_or_else(|| ErrorData::invalid_params("box requires bounds", None))?;
            Ok(OverlayShape::Box {
                bounds: parse_pixel_rect(b)?,
            })
        }
        "normalized_rect" => {
            let tl = inner.get("top_left").ok_or_else(|| {
                ErrorData::invalid_params("normalized_rect requires top_left", None)
            })?;
            let br = inner.get("bottom_right").ok_or_else(|| {
                ErrorData::invalid_params("normalized_rect requires bottom_right", None)
            })?;
            Ok(OverlayShape::NormalizedRect {
                top_left: parse_point_obj(view, CoordinateSpace::SourceNormalized, tl)?,
                bottom_right: parse_point_obj(view, CoordinateSpace::SourceNormalized, br)?,
            })
        }
        "arrow" => {
            let f = inner
                .get("from")
                .ok_or_else(|| ErrorData::invalid_params("arrow requires from", None))?;
            let t = inner
                .get("to")
                .ok_or_else(|| ErrorData::invalid_params("arrow requires to", None))?;
            Ok(OverlayShape::Arrow {
                from: parse_point_obj(view, CoordinateSpace::SourceNormalized, f)?,
                to: parse_point_obj(view, CoordinateSpace::SourceNormalized, t)?,
            })
        }
        "label" => {
            let at = inner
                .get("at")
                .ok_or_else(|| ErrorData::invalid_params("label requires at", None))?;
            let text = inner
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ErrorData::invalid_params("label requires non-empty text", None))?;
            Ok(OverlayShape::Label {
                at: parse_point_obj(view, CoordinateSpace::SourceNormalized, at)?,
                text: text.to_string(),
            })
        }
        other => Err(ErrorData::invalid_params(
            format!("unknown overlay shape `{other}`"),
            None,
        )),
    }
}

fn parse_mcp_update(
    view: &ObservationRef,
    space: CoordinateSpace,
    val: &Value,
) -> Result<ParsedActPayload, ErrorData> {
    let obj = val
        .as_object()
        .ok_or_else(|| ErrorData::invalid_params("update must be object", None))?;
    if obj.len() != 1 {
        return Err(ErrorData::invalid_params(
            "update must contain exactly one of ready, block, semantic_action",
            None,
        ));
    }
    if let Some(ready) = obj.get("ready") {
        return Ok(ParsedActPayload::Action(parse_mcp_action(
            view, space, ready,
        )?));
    }
    if let Some(sem) = obj.get("semantic_action") {
        let sem_obj = sem
            .as_object()
            .ok_or_else(|| ErrorData::invalid_params("semantic_action must be object", None))?;
        reject_unknown_keys(sem_obj, &["intent", "target", "expected_effect"])?;
        let intent_str = sem_obj
            .get("intent")
            .and_then(Value::as_str)
            .ok_or_else(|| ErrorData::invalid_params("missing semantic_action.intent", None))?;
        let intent = match intent_str {
            "open_url" => SemanticIntent::OpenUrl,
            "launch_app" => SemanticIntent::LaunchApp,
            "focus_window" => SemanticIntent::FocusWindow,
            "clipboard_paste" => SemanticIntent::ClipboardPaste,
            other => {
                return Err(ErrorData::invalid_params(
                    format!("unsupported semantic intent `{other}`"),
                    None,
                ));
            }
        };
        let target = sem_obj
            .get("target")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| ErrorData::invalid_params("missing semantic_action.target", None))?
            .to_string();
        let expected_effect = sem_obj
            .get("expected_effect")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                ErrorData::invalid_params("missing semantic_action.expected_effect", None)
            })?
            .to_string();
        return Ok(ParsedActPayload::Semantic(SemanticAction {
            intent,
            target,
            expected_effect,
        }));
    }
    if let Some(block) = obj.get("block") {
        let (steps_val, timing_val) = if block.is_array() {
            (block, None)
        } else {
            let bo = block
                .as_object()
                .ok_or_else(|| ErrorData::invalid_params("block must be array or object", None))?;
            reject_unknown_keys(bo, &["steps", "timing"])?;
            let steps = bo
                .get("steps")
                .ok_or_else(|| ErrorData::invalid_params("block requires steps", None))?;
            let timing = bo
                .get("timing")
                .ok_or_else(|| ErrorData::invalid_params("block object requires timing", None))?;
            (steps, Some(timing))
        };
        let steps_arr = steps_val
            .as_array()
            .filter(|a| !a.is_empty() && a.len() <= MAX_BLOCK_STEPS)
            .ok_or_else(|| {
                ErrorData::invalid_params("block steps must contain 1..=3 steps", None)
            })?;
        let mut steps = Vec::with_capacity(steps_arr.len());
        for s in steps_arr {
            steps.push(parse_elementary_step(view, space, s)?);
        }
        let timing = if let Some(tv) = timing_val {
            let t_arr = tv
                .as_array()
                .filter(|a| a.len() == steps.len())
                .ok_or_else(|| {
                    ErrorData::invalid_params("block timing length must match steps length", None)
                })?;
            let mut list = Vec::with_capacity(t_arr.len());
            let mut prev_offset = 0u64;
            for t in t_arr {
                let to = t.as_object().ok_or_else(|| {
                    ErrorData::invalid_params("timing entry must be object", None)
                })?;
                reject_unknown_keys(to, &["offset_ms", "expiry_ms"])?;
                let offset_ms = to.get("offset_ms").and_then(Value::as_u64).unwrap_or(0);
                let expiry_ms = to
                    .get("expiry_ms")
                    .and_then(Value::as_u64)
                    .filter(|&e| (1..=12_000).contains(&e))
                    .ok_or_else(|| {
                        ErrorData::invalid_params("timing.expiry_ms must be 1..=12000", None)
                    })?;
                if offset_ms < prev_offset {
                    return Err(ErrorData::invalid_params(
                        "timing.offset_ms must be monotonic non-decreasing",
                        None,
                    ));
                }
                prev_offset = offset_ms;
                list.push(StepTiming {
                    offset_ms,
                    expiry_ms,
                });
            }
            Some(list)
        } else {
            None
        };
        return Ok(ParsedActPayload::Sequence(ActionSequence {
            steps,
            timing,
            checkpoints: Vec::new(),
            foreground_pin: false,
            deadline: Duration::from_secs(WORKFLOW_DEADLINE_SECS),
        }));
    }
    Err(ErrorData::invalid_params("invalid update payload", None))
}

fn parse_mcp_workflow(
    view: &ObservationRef,
    space: CoordinateSpace,
    val: &Value,
) -> Result<ActionSequence, ErrorData> {
    let wf = val
        .as_object()
        .ok_or_else(|| ErrorData::invalid_params("workflow must be object", None))?;
    reject_unknown_keys(wf, &["steps", "checkpoints"])?;
    let steps_arr = wf
        .get("steps")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty() && a.len() <= MAX_WORKFLOW_STEPS)
        .ok_or_else(|| {
            ErrorData::invalid_params("workflow.steps must contain 1..=12 steps", None)
        })?;
    let mut steps = Vec::with_capacity(steps_arr.len());
    for s in steps_arr {
        steps.push(parse_elementary_step(view, space, s)?);
    }
    let checkpoints = if let Some(cp_val) = wf.get("checkpoints") {
        let arr = cp_val
            .as_array()
            .filter(|a| a.len() <= MAX_WORKFLOW_CHECKPOINTS)
            .ok_or_else(|| ErrorData::invalid_params("checkpoints max 3 entries", None))?;
        let mut cps = Vec::with_capacity(arr.len());
        let mut prev = 0u8;
        for c in arr {
            let n = c
                .as_u64()
                .and_then(|v| u8::try_from(v).ok())
                .filter(|&v| v > prev && usize::from(v) < steps.len())
                .ok_or_else(|| {
                    ErrorData::invalid_params(
                        "checkpoints must be strictly increasing 1-based step numbers before last step",
                        None,
                    )
                })?;
            prev = n;
            cps.push(n);
        }
        cps
    } else {
        Vec::new()
    };

    let seq = ActionSequence {
        steps,
        timing: None,
        checkpoints,
        foreground_pin: true,
        deadline: Duration::from_secs(WORKFLOW_DEADLINE_SECS),
    };
    seq.validate(false)
        .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
    Ok(seq)
}

fn parse_elementary_step(
    view: &ObservationRef,
    space: CoordinateSpace,
    val: &Value,
) -> Result<Action, ErrorData> {
    let obj = val
        .as_object()
        .ok_or_else(|| ErrorData::invalid_params("step must be object", None))?;
    if obj.len() != 1 {
        return Err(ErrorData::invalid_params(
            "elementary step must have exactly one key",
            None,
        ));
    }
    let (k, inner) = obj.iter().next().expect("checked len == 1");
    if !matches!(
        k.as_str(),
        "move" | "click" | "scroll" | "type_text" | "press_key" | "wait"
    ) {
        return Err(ErrorData::invalid_params(
            format!("unsupported elementary step `{k}`"),
            None,
        ));
    }
    parse_action_variant(view, space, k, inner)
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

fn node_bounds_to_point_and_rect(
    bounds: Option<PixelRect>,
    vt: &deskdive_core::ViewportTransform,
) -> Result<(NormalizedPoint, NormalizedRect), ErrorData> {
    let Some(b) = bounds.filter(|r| r.width > 0 && r.height > 0) else {
        return Err(ErrorData::invalid_params(
            "node_bounds_unavailable: selected node has no clickable bounding box",
            None,
        ));
    };
    let (lw, lh) = vt.logical_size();
    let vx = vt.virtual_x;
    let vy = vt.virtual_y;
    let v_right = vx.saturating_add(lw as i32);
    let v_bottom = vy.saturating_add(lh as i32);
    if b.x >= v_right
        || b.x.saturating_add(b.width as i32) <= vx
        || b.y >= v_bottom
        || b.y.saturating_add(b.height as i32) <= vy
    {
        return Err(ErrorData::invalid_params(
            "node_outside_viewport: selected node bounds do not intersect active display",
            None,
        ));
    }
    let fx = f64::from(vx);
    let fy = f64::from(vy);
    let fw = f64::from(lw);
    let fh = f64::from(lh);
    let cx = f64::from(b.x) + f64::from(b.width) * 0.5;
    let cy = f64::from(b.y) + f64::from(b.height) * 0.5;
    let pt = NormalizedPoint {
        x: ((cx - fx) / fw).clamp(0.0, 1.0),
        y: ((cy - fy) / fh).clamp(0.0, 1.0),
    };
    let x0 = ((f64::from(b.x) - fx) / fw).clamp(0.0, 1.0);
    let y0 = ((f64::from(b.y) - fy) / fh).clamp(0.0, 1.0);
    let x1 = ((f64::from(b.x) + f64::from(b.width) - fx) / fw).clamp(0.0, 1.0);
    let y1 = ((f64::from(b.y) + f64::from(b.height) - fy) / fh).clamp(0.0, 1.0);
    Ok((
        pt,
        NormalizedRect {
            x: x0,
            y: y0,
            width: (x1 - x0).max(0.0),
            height: (y1 - y0).max(0.0),
        },
    ))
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

async fn resolve_node_targets_and_rect(
    ctx: &Arc<McpRuntimeContext>,
    mut payload: ParsedActPayload,
    view_correlation: Option<&str>,
    sampled_mono_us: Option<u64>,
) -> Result<
    (
        ParsedActPayload,
        Option<NormalizedRect>,
        Option<ActiveWindowInfo>,
    ),
    ErrorData,
> {
    let mut node_ids = Vec::new();
    match &payload {
        ParsedActPayload::Action(a) => collect_action_nodes(a, &mut node_ids),
        ParsedActPayload::Sequence(seq) => {
            for s in &seq.steps {
                collect_action_nodes(s, &mut node_ids);
            }
        }
        ParsedActPayload::Semantic(_) => {}
    }
    if node_ids.is_empty() {
        if view_correlation.is_some() || sampled_mono_us.is_some() {
            return Err(ErrorData::invalid_params(
                "Unexpected semantic reference for non-node target",
                None,
            ));
        }
        return Ok((payload, None, None));
    }
    let sel = ctx
        .semantic_selection
        .lock()
        .map_err(|_| ErrorData::internal_error("semantic mutex poisoned", None))?
        .clone()
        .ok_or_else(|| ErrorData::invalid_params("stale_context", None))?;
    let existing_view = ctx
        .last_view
        .lock()
        .map_err(|_| ErrorData::internal_error("view mutex poisoned", None))?
        .clone();
    if let (Some(obs_id), Some(rev)) = (sel.observation_id, sel.scene_revision) {
        let Some(lv) = existing_view.as_ref() else {
            return Err(ErrorData::invalid_params("stale_context", None));
        };
        if obs_id != lv.observation.id || rev != lv.observation.scene_revision {
            return Err(ErrorData::invalid_params("stale_context", None));
        }
    }
    if let Some(vc) = view_correlation
        && sel.view_correlation.as_deref() != Some(vc)
    {
        return Err(ErrorData::invalid_params("stale_context", None));
    }
    if let Some(ts) = sampled_mono_us
        && sel.sampled_mono_us != ts
    {
        return Err(ErrorData::invalid_params("stale_context", None));
    }
    if !node_ids.iter().all(|id| sel.nodes.contains_key(id)) {
        return Err(ErrorData::invalid_params("stale_context", None));
    }

    let (vt, refreshed_win) = if let Some(lv) = existing_view {
        (lv.observation.transform, None)
    } else {
        let perception = Arc::clone(&ctx.perception);
        let cap_req = CaptureRequest {
            monitor_id: None,
            roi: None,
            max_size: None,
            min_acquired_at_us: None,
            include_image: false,
        };
        let cap_out = tokio::task::spawn_blocking(move || perception.capture(cap_req))
            .await
            .map_err(|e| ErrorData::internal_error(format!("capture task failed: {e}"), None))?;
        match cap_out {
            CaptureOutcome::Ok(obs) => {
                let mut owner = ctx
                    .owner
                    .lock()
                    .map_err(|_| ErrorData::internal_error("owner mutex poisoned", None))?;
                let delivered = record_masked_obs(&mut owner, obs);
                let win = delivered.active_window.clone();
                let vt = delivered.transform.clone();
                if let Ok(mut lv) = ctx.last_view.lock()
                    && lv.is_none()
                {
                    *lv = Some(SentView {
                        observation: delivered,
                        cropped: false,
                        view_correlation: None,
                    });
                }
                (vt, win)
            }
            _ => {
                let vt = ctx
                    .fixture_observation
                    .as_ref()
                    .map_or_else(|| default_obs_ref().transform, |fx| fx.transform.clone());
                (vt, None)
            }
        }
    };

    let target_rect = match &mut payload {
        ParsedActPayload::Action(a) => rewrite_action_nodes(a, &sel, &vt)?,
        ParsedActPayload::Sequence(seq) => {
            let mut first_rect = None;
            for s in &mut seq.steps {
                if let Some(r) = rewrite_action_nodes(s, &sel, &vt)?
                    && first_rect.is_none()
                {
                    first_rect = Some(r);
                }
            }
            first_rect
        }
        ParsedActPayload::Semantic(_) => None,
    };
    Ok((payload, target_rect, refreshed_win))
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
