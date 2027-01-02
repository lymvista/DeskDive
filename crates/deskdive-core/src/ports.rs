use crate::action::{Action, ForegroundPin, SemanticAction, Target};
use crate::boundaries::{ActiveWindowInfo, PixelRect};
use crate::errors::{AudioError, ModelError};
use crate::request_id::{EffectDisposition, LogicalEffectId};
use crate::timeline::{
    AudioOrigin, EchoCancellation, EncodedImage, Observation, ObservationRef, PromptProjection,
    ViewportTransform,
};
use crate::topology::DraftKey;
use futures_core::Stream;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt::Display;
use std::future::Future;
use std::hash::Hash;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::task::{Context, Poll, Waker};
use std::time::Instant;
use tokio::sync::{broadcast, mpsc};

/// Lightweight cooperative cancellation token without OS or runtime-scheduler dependencies.
#[derive(Clone, Debug, Default)]
pub struct Cancel {
    inner: Arc<CancelInner>,
}

#[derive(Debug, Default)]
struct CancelInner {
    cancelled: AtomicBool,
    wakers: Mutex<Vec<Waker>>,
}

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::Release);
        let wakers = match self.inner.wakers.lock() {
            Ok(mut guard) => std::mem::take(&mut *guard),
            Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
        };
        for waker in wakers {
            waker.wake();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }

    pub fn cancelled(&self) -> CancelledFuture<'_> {
        CancelledFuture { cancel: self }
    }
}

pub struct CancelledFuture<'a> {
    cancel: &'a Cancel,
}

impl Future for CancelledFuture<'_> {
    type Output = ();

    fn poll(self: std::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.cancel.is_cancelled() {
            return Poll::Ready(());
        }
        let mut guard = match self.cancel.inner.wakers.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if self.cancel.is_cancelled() {
            Poll::Ready(())
        } else {
            guard.push(cx.waker().clone());
            Poll::Pending
        }
    }
}

/// Visual rate/payload constraint declared by a [`DuplexSession`] adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisionCap {
    Unlimited,
    Fps(u32),
    MaxBytes(usize),
}

/// Vendor-agnostic capability flags published by a [`DuplexSession`] adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DuplexCapabilities {
    pub audio_in_hz: u32,
    pub audio_out_hz: u32,
    pub separate_world_audio: bool,
    pub vision_cap: VisionCap,
    pub remote_truncate: bool,
    pub session_resumption: bool,
    pub binary_vision_frames: bool,
}

/// Priority control signal sent into a [`DuplexSession`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DuplexControl {
    Interrupt { audio_end_ms: Option<u64> },
    HandoffDigest(String),
    Close,
}

/// Multimodal feed item delivered to [`DuplexSession::run`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DuplexFeedItem {
    Control(DuplexControl),
    ToolResult(ToolResult),
    Audio {
        origin: AudioOrigin,
        pcm16: Vec<i16>,
        sample_rate_hz: u32,
        mono_us: u64,
    },
    Observation(Observation),
    SemanticDiff {
        app_id: Option<String>,
        summary: String,
        mono_us: u64,
    },
}

/// Sender handle feeding a [`DuplexSession`].
#[derive(Clone, Debug)]
pub struct DuplexFeedSender {
    tx: mpsc::Sender<DuplexFeedItem>,
}

impl DuplexFeedSender {
    #[allow(clippy::result_large_err)]
    pub async fn send(
        &self,
        item: DuplexFeedItem,
    ) -> Result<(), mpsc::error::SendError<DuplexFeedItem>> {
        self.tx.send(item).await
    }
}

/// Live multimodal input stream consumed by [`DuplexSession::run`].
#[derive(Debug)]
pub struct DuplexFeed {
    rx: mpsc::Receiver<DuplexFeedItem>,
}

impl DuplexFeed {
    pub fn channel(capacity: usize) -> (DuplexFeedSender, Self) {
        let (tx, rx) = mpsc::channel(capacity);
        (DuplexFeedSender { tx }, Self { rx })
    }

    pub async fn recv(&mut self) -> Option<DuplexFeedItem> {
        self.rx.recv().await
    }
}

/// Events emitted by a [`DuplexSession`] back to the runtime.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DuplexOutputEvent {
    AudioDelta {
        pcm16: Vec<i16>,
        sample_rate_hz: u32,
        response_id: Option<String>,
    },
    TextDelta {
        text: String,
        response_id: Option<String>,
    },
    ReasoningDelta {
        text: String,
        response_id: Option<String>,
    },
    Transcript {
        origin: AudioOrigin,
        text: String,
        is_final: bool,
    },
    ToolCallProposed {
        call_id: String,
        name: String,
        arguments_json: String,
        response_id: Option<String>,
    },
    ResponseCancelled {
        response_id: String,
    },
    ResponseDone {
        response_id: Option<String>,
    },
    SessionResumptionUpdate {
        handle: Option<String>,
    },
    Error(ModelError),
}

/// Output sink passed to [`DuplexSession::run`].
#[derive(Clone, Debug)]
pub struct DuplexOutput {
    tx: mpsc::Sender<DuplexOutputEvent>,
}

/// Receiver counterpart for [`DuplexOutput`].
#[derive(Debug)]
pub struct DuplexOutputReceiver {
    rx: mpsc::Receiver<DuplexOutputEvent>,
}

impl DuplexOutput {
    pub fn channel(capacity: usize) -> (Self, DuplexOutputReceiver) {
        let (tx, rx) = mpsc::channel(capacity);
        (Self { tx }, DuplexOutputReceiver { rx })
    }

    pub async fn send(
        &self,
        event: DuplexOutputEvent,
    ) -> Result<(), mpsc::error::SendError<DuplexOutputEvent>> {
        self.tx.send(event).await
    }
}

impl DuplexOutputReceiver {
    pub async fn recv(&mut self) -> Option<DuplexOutputEvent> {
        self.rx.recv().await
    }
}

/// Real seam #1: Persistent bidirectional streaming omni-modal model port.
pub trait DuplexSession: Send + Sized {
    fn capabilities(&self) -> DuplexCapabilities;
    fn run(
        self,
        feed: DuplexFeed,
        output: DuplexOutput,
        cancel: Cancel,
    ) -> impl Future<Output = Result<(), ModelError>> + Send;
}

/// Vendor-agnostic capability flags published by a [`TurnClient`] adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TurnCapabilities {
    pub multimodal_tool_results: bool,
    pub reasoning_continuation: bool,
    pub cache_telemetry: bool,
    pub extra_body: bool,
}

/// Role inside a turn-based model conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnRole {
    System,
    User,
    Assistant,
    Tool,
}

/// Multimodal content item inside a [`TurnMessage`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnContent {
    Text(String),
    Image(Arc<EncodedImage>),
}

/// Tool call emitted or echoed by a [`TurnClient`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnToolCall {
    pub index: Option<usize>,
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// Message in a [`TurnRequest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnMessage {
    pub role: TurnRole,
    pub content: Vec<TurnContent>,
    pub reasoning_content: Option<String>,
    pub tool_calls: Vec<TurnToolCall>,
    pub tool_call_id: Option<String>,
}

/// Request submitted to [`TurnClient::start`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TurnRequest {
    pub model: String,
    pub messages: Vec<TurnMessage>,
    pub projection: Option<PromptProjection>,
    pub tools: ToolDefinitions,
    pub extra_body: Option<serde_json::Value>,
    pub draft_key: Option<DraftKey>,
    pub speculative: bool,
}

/// Raw token and cache telemetry emitted by a [`TurnClient`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    /// Distinguishes measured zero (`Some(0)`) from unreported (`None`).
    pub prompt_cache_hit_tokens: Option<u64>,
}

/// Stream event yielded by [`TurnClient::start`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEvent {
    ReasoningDelta(String),
    TextDelta(String),
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        arguments_delta: String,
    },
    ToolCallReady(TurnToolCall),
    Usage(TurnUsage),
    Finished {
        finish_reason: Option<String>,
    },
}

/// Real seam #2: Request-stream turn-based reasoning/acting model port.
pub trait TurnClient: Send + Sync {
    fn capabilities(&self) -> TurnCapabilities;
    fn start(
        &self,
        request: TurnRequest,
        cancel: Cancel,
    ) -> impl Stream<Item = Result<TurnEvent, ModelError>> + Send;
}

/// Tool schema advertised to models via [`ToolCodec`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters_schema: serde_json::Value,
}

/// Collection of tool definitions for a model session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinitions(pub Vec<ToolDefinition>);

/// Canonical tool result returned to models after [`crate::Owner`] settlement.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    pub call_id: String,
    pub effect_id: Option<LogicalEffectId>,
    pub ok: bool,
    pub summary: String,
    pub disposition: Option<EffectDisposition>,
    pub observation: Option<Observation>,
}

/// Wire-encoded tool result produced by [`ToolCodec::encode_result`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EncodedResult {
    pub call_id: String,
    pub content: Vec<TurnContent>,
    pub json_payload: serde_json::Value,
}

/// Real seam #3: Shared incremental bidirectional tool grammar & coordinate adapter.
pub trait ToolCodec {
    type Decoder;
    fn definitions(&self) -> ToolDefinitions;
    fn decoder(&self, view: ObservationRef) -> Self::Decoder;
    fn encode_result(&self, result: &ToolResult) -> EncodedResult;
}

/// Tagged synthetic input command dispatched to [`DesktopInput`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InputCommand {
    pub effect_id: LogicalEffectId,
    pub action: Action,
    pub transform: Option<ViewportTransform>,
    pub observation_mono_us: Option<u64>,
    pub foreground_pin: bool,
}

/// Honest injection outcome reported by [`DesktopInput`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputOutcome {
    Applied {
        partial_count: Option<u32>,
    },
    Partial {
        submitted: u32,
        expected: u32,
        reason: String,
    },
    Uncertain {
        reason: String,
    },
    Rejected {
        reason: String,
    },
    CancelledBeforeSubmit,
    /// Independent evidence of a wrong destination overrides a negative submit report.
    WrongTarget {
        submitted: bool,
    },
    UnsupportedForegroundPin {
        reason: String,
    },
}

/// Emergency input release outcome verifying `held_after == 0`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseOutcome {
    pub held_after: u32,
    pub elapsed_ms: u64,
    pub error: Option<String>,
}

impl ReleaseOutcome {
    pub const FIXTURE_OK: Self = Self {
        held_after: 0,
        elapsed_ms: 0,
        error: None,
    };

    pub fn elapsed_since(started: Instant, held_after: u32, error: Option<String>) -> Self {
        Self {
            held_after,
            elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            error,
        }
    }

    pub fn join_failed(tag: &str, detail: impl Display) -> Self {
        Self {
            held_after: 1,
            elapsed_ms: 0,
            error: Some(format!("{tag} join failed: {detail}")),
        }
    }

    pub fn into_input_outcome(self) -> InputOutcome {
        if self.held_after == 0 && self.error.is_none() {
            InputOutcome::Applied {
                partial_count: None,
            }
        } else {
            InputOutcome::Uncertain {
                reason: self.error.unwrap_or_else(|| "release failed".to_string()),
            }
        }
    }
}

/// Synthetic holds. Transfer ownership out of the lock before native release calls.
#[derive(Debug)]
pub struct HeldSet<T>(Mutex<HashSet<T>>);

impl<T> Default for HeldSet<T> {
    fn default() -> Self {
        Self(Mutex::new(HashSet::new()))
    }
}

impl<T: Eq + Hash> HeldSet<T> {
    fn held(&self) -> std::sync::MutexGuard<'_, HashSet<T>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn insert(&self, input: T) -> bool {
        self.held().insert(input)
    }

    pub fn drain(&self) -> impl Iterator<Item = T> + use<T> {
        std::mem::take(&mut *self.held()).into_iter()
    }

    pub fn len(&self) -> u32 {
        u32::try_from(self.held().len()).unwrap_or(u32::MAX)
    }

    pub fn is_empty(&self) -> bool {
        self.held().is_empty()
    }
}

/// Physical operator takeover trigger source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TakeoverSource {
    Keyboard,
    Mouse,
    Hotkey,
}

/// Lock-independent physical takeover notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TakeoverEvent {
    pub mono_us: u64,
    pub source: TakeoverSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EscapeEvent {
    Down,
    Repeat,
    Up,
    Tick,
    Malformed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EscapeClassifier {
    epochs: (u64, u64),
    last_trusted_us: u64,
    first: Option<u64>,
    held: bool,
    stopped: bool,
}

impl EscapeClassifier {
    pub const fn new(device_epoch: u64, clock_epoch: u64) -> Self {
        Self {
            epochs: (device_epoch, clock_epoch),
            last_trusted_us: 0,
            first: None,
            held: false,
            stopped: false,
        }
    }

    pub const fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// Returns true only on the second distinct press of a pair.
    pub fn step(&mut self, event: EscapeEvent, us: u64, trusted: bool, epochs: (u64, u64)) -> bool {
        use EscapeEvent::*;
        if !trusted
            || epochs != self.epochs
            || event == Malformed
            || us < self.last_trusted_us
            || self.stopped
        {
            return false;
        }
        self.last_trusted_us = us;
        let within = self.first.is_some_and(|start| us - start <= 600_000);
        match event {
            Down if !self.held => {
                self.held = true;
                if within {
                    self.first = None;
                    self.stopped = true;
                    return true;
                }
                self.first = Some(us);
            }
            Up => self.held = false,
            Tick if !within => self.first = None,
            Repeat | Down | Tick | Malformed => {}
        }
        false
    }
}

/// Pure deadband, touchpad contact-reset, and double-Escape detector (P6).
#[derive(Clone, Debug)]
pub struct TakeoverDeadbandFilter {
    threshold: i64,
    escape: EscapeClassifier,
    acc_x: i64,
    acc_y: i64,
    last_abs: Option<(i32, i32)>,
    contact_count: u8,
}

impl TakeoverDeadbandFilter {
    pub const fn new(threshold: i64) -> Self {
        Self {
            threshold: if threshold > 0 { threshold } else { 1 },
            escape: EscapeClassifier::new(0, 0),
            acc_x: 0,
            acc_y: 0,
            last_abs: None,
            contact_count: 0,
        }
    }

    pub fn on_rel_motion(&mut self, dx: i64, dy: i64) -> bool {
        self.acc_x = self.acc_x.saturating_add(dx);
        self.acc_y = self.acc_y.saturating_add(dy);
        if self
            .acc_x
            .saturating_abs()
            .saturating_add(self.acc_y.saturating_abs())
            >= self.threshold
        {
            self.acc_x = 0;
            self.acc_y = 0;
            true
        } else {
            false
        }
    }

    pub fn on_abs_position(&mut self, x: i32, y: i32) -> bool {
        match self.last_abs.replace((x, y)) {
            None => false,
            Some((px, py)) => {
                self.on_rel_motion(i64::from(x) - i64::from(px), i64::from(y) - i64::from(py))
            }
        }
    }

    /// Updates the absolute pointer baseline without clearing accumulated
    /// human deadband displacement (self-tagged synthetic warps, P6).
    pub fn reseed_abs_origin(&mut self, x: i32, y: i32) {
        self.last_abs = Some((x, y));
    }

    pub fn on_contact_change(&mut self, contacts: u8) {
        if contacts != self.contact_count {
            self.contact_count = contacts;
            self.reset();
        }
    }

    pub fn reset(&mut self) {
        self.acc_x = 0;
        self.acc_y = 0;
        self.last_abs = None;
    }

    /// Compatibility entry point for producers of discrete press edges.
    pub fn on_escape_press(&mut self, mono_us: u64) -> bool {
        let stop = self.escape.step(EscapeEvent::Down, mono_us, true, (0, 0));
        self.escape.step(EscapeEvent::Up, mono_us, true, (0, 0));
        stop
    }
}

/// Broadcast sender for physical takeover events.
#[derive(Clone, Debug)]
pub struct TakeoverSender {
    tx: broadcast::Sender<TakeoverEvent>,
}

impl TakeoverSender {
    pub fn send(
        &self,
        event: TakeoverEvent,
    ) -> Result<usize, broadcast::error::SendError<TakeoverEvent>> {
        self.tx.send(event)
    }

    pub fn subscribe(&self) -> TakeoverReceiver {
        TakeoverReceiver {
            rx: self.tx.subscribe(),
        }
    }
}

/// Lock-independent receiver for physical takeover events.
#[derive(Debug)]
pub struct TakeoverReceiver {
    rx: broadcast::Receiver<TakeoverEvent>,
}

impl TakeoverReceiver {
    pub fn channel(capacity: usize) -> (TakeoverSender, Self) {
        let (tx, rx) = broadcast::channel(capacity);
        let rx_clone = TakeoverReceiver { rx };
        (TakeoverSender { tx }, rx_clone)
    }

    pub async fn recv(&mut self) -> Result<TakeoverEvent, broadcast::error::RecvError> {
        self.rx.recv().await
    }
}

/// Real seam #4: Native desktop input injection + lock-independent takeover monitoring.
pub trait DesktopInput: Send + Sync {
    fn foreground_pin(&self) -> ForegroundPin {
        ForegroundPin::Supported
    }
    fn inject(&self, cmd: InputCommand) -> InputOutcome;
    fn execute_semantic(&self, _action: &SemanticAction) -> InputOutcome {
        InputOutcome::Rejected {
            reason: "semantic action unavailable on this backend".into(),
        }
    }
    fn emergency_release(&self) -> ReleaseOutcome;
    /// Releases only inputs synthetically held by DeskDive (for normal Hold expiry / Release),
    /// leaving user-preheld OS keys/buttons untouched (P1).
    fn release_owned_holds(&self) -> ReleaseOutcome {
        self.emergency_release()
    }
    fn subscribe_takeover(&self) -> TakeoverReceiver;
    /// Synchronizes whether physical takeover deadband monitoring is armed (P6).
    fn set_takeover_armed(&self, _armed: bool) {}
}

/// OS-agnostic 31-bit non-zero marker tagging synthetic DeskDive input events.
/// Fits cleanly in unsigned 32-bit fields without sign-extension to 64 bits.
pub const SYNTHETIC_INPUT_MARKER: u32 = 0x4449_5645;
const _: () = assert!(SYNTHETIC_INPUT_MARKER != 0 && SYNTHETIC_INPUT_MARKER <= i32::MAX as u32);

/// Capture parameters for [`DesktopPerception::capture`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureRequest {
    pub monitor_id: Option<String>,
    pub roi: Option<PixelRect>,
    pub max_size: Option<[u32; 2]>,
    pub min_acquired_at_us: Option<u64>,
    pub include_image: bool,
}

impl CaptureRequest {
    pub fn full(monitor_id: Option<String>, include_image: bool) -> Self {
        Self {
            monitor_id,
            roi: None,
            max_size: None,
            min_acquired_at_us: None,
            include_image,
        }
    }

    pub fn current(monitor_id: Option<String>) -> Self {
        Self::full(monitor_id, true)
    }
}

/// Result of a capture request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum CaptureOutcome {
    Ok(Observation),
    Unchanged { observation_id: u64 },
    Failed { reason: String },
}

/// Accessible UI element summary returned by [`DesktopPerception::semantics`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticsNode {
    pub node_id: u64,
    pub name: String,
    pub role: String,
    pub bounds: Option<PixelRect>,
}

/// Accessibility query parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SemanticsRequest {
    pub task_reference: Option<String>,
    pub target: Option<Target>,
    pub max_candidates: usize,
    pub timeout_ms: u64,
}

/// Bounded accessibility query outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticsOutcome {
    pub sampled_mono_us: u64,
    pub active_window: Option<ActiveWindowInfo>,
    pub nodes: Vec<SemanticsNode>,
    pub partial: bool,
    pub error: Option<String>,
}

/// Real seam #5: Native continuous capture and bounded accessibility semantics.
pub trait DesktopPerception: Send + Sync {
    fn capture(&self, req: CaptureRequest) -> CaptureOutcome;
    fn semantics(&self, req: SemanticsRequest) -> SemanticsOutcome;
    /// Releases active capture resources on pause, stop, or session close.
    fn release_resources(&self) {}
}

/// Configuration for opening a full-duplex native audio device session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AudioConfig {
    pub mic_rate_hz: u32,
    pub speaker_rate_hz: u32,
    pub channels: u16,
    pub enable_world_loopback: bool,
}

/// Negotiated audio device capabilities returned by [`AudioDevice::open_duplex`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AudioHandles {
    pub echo_cancellation: EchoCancellation,
    pub mic_rate_hz: u32,
    pub speaker_rate_hz: u32,
    pub has_world_loopback: bool,
}

/// Real seam #6: Platform-native full-duplex audio device port.
pub trait AudioDevice: Send + Sync {
    fn open_duplex(&self, cfg: AudioConfig) -> Result<AudioHandles, AudioError>;
    fn echo_cancellation(&self) -> EchoCancellation;
}
