//! Persistent bidirectional WebSocket [`DuplexSession`] adapters (`tokio-tungstenite 0.30.0` + `rustls`).
//!
//! Strictly protocol-only: zero external inference-engine orchestration, CLI/quant flags,
//! or model-name branching. Dispatches solely on wire protocol, [`DuplexCapabilities`], and
//! declarative [`ProviderConfig`](crate::ProviderConfig) overrides.

use crate::config::{ToolCodecKind, append_query_params};
use crate::secrets::{ResolvedSecret, redact_secrets_with_values};
use crate::tool_codec::{
    IncrementalToolDecoder, JsonToolCodec, ToolDecodeError, XmlTagCodec, decode_base64,
    encode_base64,
};
use deskdive_core::{
    Action, AudioOrigin, Cancel, DuplexCapabilities, DuplexControl, DuplexFeed, DuplexFeedItem,
    DuplexOutput, DuplexOutputEvent, DuplexSession, ModelError, MouseButton, Observation,
    ObservationRef, Target, ToolCodec, ToolDefinition, ToolResult, ViewportTransform, VisionCap,
};
use futures_core::Stream;
use futures_sink::Sink;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::future::poll_fn;
use std::pin::Pin;
use std::task::Poll;
use std::time::{Duration, Instant};
use tokio_tungstenite::connect_async_with_config;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::ClientRequestBuilder;
use tokio_tungstenite::tungstenite::http::Uri;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

const WS_WRITE_BUFFER_SIZE: usize = 64 * 1024;
const WS_MAX_WRITE_BUFFER_SIZE: usize = 2 * 1024 * 1024;
const AUDIO_QUEUE_MAX_CHUNKS: usize = 150;
const CONTROL_QUEUE_MAX_ITEMS: usize = 64;
const QWEN_MAX_JPEG_BYTES: usize = 190_000;
const QWEN_MAX_B64_BYTES: usize = 256 * 1024;
const BACKLOG_ADAPTIVE_MAX_BYTES: usize = 190_000;
const CLOSE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);

const BIN_MAGIC: u8 = 0xDD;
const BIN_HELLO: u8 = 0x01;
const BIN_AUDIO_PCM16: u8 = 0x02;
const BIN_VISION_FRAME: u8 = 0x03;
const BIN_CONTROL: u8 = 0x04;
const BIN_TOOL_RESULT: u8 = 0x05;
const BIN_SEMANTIC_DIFF: u8 = 0x06;
const BIN_AUDIO_OUT: u8 = 0x10;
const BIN_EVENT_JSON: u8 = 0x11;

/// Configuration passed into any [`DuplexSession`] WebSocket adapter.
#[derive(Clone)]
pub struct DuplexSessionConfig {
    pub endpoint: String,
    pub model: String,
    pub api_key: Option<ResolvedSecret>,
    pub extra_body: Option<Value>,
    pub headers: BTreeMap<String, String>,
    pub query_params: BTreeMap<String, String>,
    pub subprotocol: Option<String>,
    pub tool_codec: Option<ToolCodecKind>,
    pub audio_in_hz: Option<u32>,
    pub audio_out_hz: Option<u32>,
    pub vision_cap: Option<VisionCap>,
    pub timeout: Duration,
}

impl fmt::Debug for DuplexSessionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted: BTreeMap<&str, &str> = self
            .headers
            .keys()
            .map(|k| (k.as_str(), "[REDACTED]"))
            .collect();
        f.debug_struct("DuplexSessionConfig")
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("api_key", &self.api_key)
            .field("extra_body", &self.extra_body)
            .field("headers", &redacted)
            .field("query_params", &self.query_params)
            .field("subprotocol", &self.subprotocol)
            .field("tool_codec", &self.tool_codec)
            .field("audio_in_hz", &self.audio_in_hz)
            .field("audio_out_hz", &self.audio_out_hz)
            .field("vision_cap", &self.vision_cap)
            .field("timeout", &self.timeout)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DuplexProtocolKind {
    OpenAiRealtime,
    MiniCpmORealtime,
    GeminiLive,
    QwenOmniRealtime,
    LocalDuplexBinary,
}

impl DuplexProtocolKind {
    fn default_capabilities(self) -> DuplexCapabilities {
        match self {
            Self::OpenAiRealtime => DuplexCapabilities {
                audio_in_hz: 24_000,
                audio_out_hz: 24_000,
                separate_world_audio: false,
                vision_cap: VisionCap::Fps(2),
                remote_truncate: true,
                session_resumption: false,
                binary_vision_frames: false,
            },
            Self::MiniCpmORealtime => DuplexCapabilities {
                audio_in_hz: 16_000,
                audio_out_hz: 24_000,
                separate_world_audio: false,
                vision_cap: VisionCap::Fps(1),
                remote_truncate: false,
                session_resumption: false,
                binary_vision_frames: false,
            },
            Self::GeminiLive => DuplexCapabilities {
                audio_in_hz: 16_000,
                audio_out_hz: 24_000,
                separate_world_audio: false,
                vision_cap: VisionCap::Fps(1),
                remote_truncate: false,
                session_resumption: true,
                binary_vision_frames: false,
            },
            Self::QwenOmniRealtime => DuplexCapabilities {
                audio_in_hz: 16_000,
                audio_out_hz: 24_000,
                separate_world_audio: false,
                vision_cap: VisionCap::MaxBytes(QWEN_MAX_JPEG_BYTES),
                remote_truncate: false,
                session_resumption: false,
                binary_vision_frames: false,
            },
            Self::LocalDuplexBinary => DuplexCapabilities {
                audio_in_hz: 16_000,
                audio_out_hz: 24_000,
                separate_world_audio: true,
                vision_cap: VisionCap::Unlimited,
                remote_truncate: true,
                session_resumption: true,
                binary_vision_frames: true,
            },
        }
    }

    fn apply_overrides(self, cfg: &DuplexSessionConfig) -> DuplexCapabilities {
        let mut caps = self.default_capabilities();
        if let Some(hz) = cfg.audio_in_hz {
            caps.audio_in_hz = hz;
        }
        if let Some(hz) = cfg.audio_out_hz {
            caps.audio_out_hz = hz;
        }
        if let Some(vcap) = cfg.vision_cap {
            caps.vision_cap = vcap;
        }
        caps
    }

    fn default_subprotocol(self) -> Option<&'static str> {
        match self {
            Self::MiniCpmORealtime => Some("map.realtime"),
            _ => None,
        }
    }
}

macro_rules! define_duplex_adapter {
    ($name:ident, $kind:expr, $doc:literal) => {
        #[doc = $doc]
        #[derive(Clone, Debug)]
        pub struct $name {
            config: DuplexSessionConfig,
            capabilities: DuplexCapabilities,
        }

        impl $name {
            pub fn new(config: DuplexSessionConfig) -> Result<Self, ModelError> {
                validate_duplex_config(&config)?;
                let capabilities = $kind.apply_overrides(&config);
                Ok(Self {
                    config,
                    capabilities,
                })
            }

            pub fn resolved_url(&self) -> String {
                append_query_params(&self.config.endpoint, &self.config.query_params)
            }
        }

        impl DuplexSession for $name {
            fn capabilities(&self) -> DuplexCapabilities {
                self.capabilities
            }

            async fn run(
                self,
                feed: DuplexFeed,
                output: DuplexOutput,
                cancel: Cancel,
            ) -> Result<(), ModelError> {
                run_ws_session($kind, self.config, self.capabilities, feed, output, cancel).await
            }
        }
    };
}

define_duplex_adapter!(
    OpenAiRealtimeAdapter,
    DuplexProtocolKind::OpenAiRealtime,
    "OpenAI Realtime WS and OpenAI-compatible full-duplex WS adapter (e.g. `vLLM-Omni` `/v1/realtime?duplex=1`, `SGLang-Omni`)."
);
define_duplex_adapter!(
    MiniCpmORealtimeAdapter,
    DuplexProtocolKind::MiniCpmORealtime,
    "`map.realtime` subprotocol WS adapter (`session.init` -> `session.created`, `input.append`, `session.close`)."
);
define_duplex_adapter!(
    GeminiLiveAdapter,
    DuplexProtocolKind::GeminiLive,
    "Gemini Live `BidiGenerateContent` WS adapter (`1 FPS` default cap, unordered arrivals, resumption-to-digest fallback)."
);
define_duplex_adapter!(
    QwenOmniRealtimeAdapter,
    DuplexProtocolKind::QwenOmniRealtime,
    "DashScope / Qwen-Omni Realtime WS adapter (audio-before-image gate, `< 190 KB` JPEG ceiling, `remote_truncate = false`)."
);
define_duplex_adapter!(
    LocalDuplexBinaryAdapter,
    DuplexProtocolKind::LocalDuplexBinary,
    "Binary-framed local/LAN omni-duplex WS adapter sending ROI crops and `changed_tiles` with zero Base64 overhead."
);

fn validate_duplex_config(cfg: &DuplexSessionConfig) -> Result<(), ModelError> {
    if cfg.endpoint.trim().is_empty() {
        return Err(ModelError::Protocol("duplex endpoint is empty".to_string()));
    }
    if cfg.model.trim().is_empty() {
        return Err(ModelError::Protocol("duplex model is empty".to_string()));
    }
    let url = append_query_params(&cfg.endpoint, &cfg.query_params);
    let _: Uri = url
        .parse()
        .map_err(|e| ModelError::Protocol(format!("invalid duplex WS URI: {e}")))?;
    Ok(())
}

enum OutboundControl {
    Control(DuplexControl),
    ToolResult(Box<ToolResult>),
    SemanticDiff {
        app_id: Option<String>,
        summary: String,
        mono_us: u64,
    },
}

struct OutboundAudio {
    origin: AudioOrigin,
    pcm16: Vec<i16>,
    sample_rate_hz: u32,
    mono_us: u64,
}

struct OutboundPriorities {
    pending_control_frames: VecDeque<Message>,
    control_q: VecDeque<OutboundControl>,
    audio_q: VecDeque<OutboundAudio>,
    pending_vision: Option<Observation>,
}

impl OutboundPriorities {
    fn new() -> Self {
        Self {
            pending_control_frames: VecDeque::with_capacity(8),
            control_q: VecDeque::with_capacity(CONTROL_QUEUE_MAX_ITEMS),
            audio_q: VecDeque::with_capacity(AUDIO_QUEUE_MAX_CHUNKS),
            pending_vision: None,
        }
    }

    fn push_feed_item(&mut self, item: DuplexFeedItem, separate_world_audio: bool) -> bool {
        match item {
            DuplexFeedItem::Control(DuplexControl::Close) => {
                self.audio_q.clear();
                self.pending_vision = None;
                self.push_control(OutboundControl::Control(DuplexControl::Close));
                return true;
            }
            DuplexFeedItem::Control(ctrl) => {
                if matches!(ctrl, DuplexControl::Interrupt { .. }) {
                    self.audio_q.clear();
                }
                self.push_control(OutboundControl::Control(ctrl));
            }
            DuplexFeedItem::ToolResult(res) => {
                self.push_control(OutboundControl::ToolResult(Box::new(res)));
            }
            DuplexFeedItem::SemanticDiff {
                app_id,
                summary,
                mono_us,
            } => {
                self.push_control(OutboundControl::SemanticDiff {
                    app_id,
                    summary,
                    mono_us,
                });
            }
            DuplexFeedItem::Audio {
                origin,
                pcm16,
                sample_rate_hz,
                mono_us,
            } => {
                if origin == AudioOrigin::World && !separate_world_audio {
                    return false;
                }
                if self.audio_q.len() >= AUDIO_QUEUE_MAX_CHUNKS {
                    let _ = self.audio_q.pop_front();
                }
                self.audio_q.push_back(OutboundAudio {
                    origin,
                    pcm16,
                    sample_rate_hz,
                    mono_us,
                });
            }
            DuplexFeedItem::Observation(obs) => {
                self.pending_vision = Some(obs);
            }
        }
        false
    }

    fn push_control(&mut self, item: OutboundControl) {
        if self.control_q.len() >= CONTROL_QUEUE_MAX_ITEMS {
            if let Some(pos) = self
                .control_q
                .iter()
                .position(|c| !matches!(c, OutboundControl::Control(DuplexControl::Close)))
            {
                self.control_q.remove(pos);
            } else {
                let _ = self.control_q.pop_front();
            }
        }
        self.control_q.push_back(item);
    }

    fn has_backlog(&self) -> bool {
        !self.pending_control_frames.is_empty()
            || !self.control_q.is_empty()
            || !self.audio_q.is_empty()
    }
}

struct ProtocolState {
    kind: DuplexProtocolKind,
    model: String,
    extra_body: Option<Value>,
    caps: DuplexCapabilities,
    codec_kind: ToolCodecKind,
    tool_defs: Vec<ToolDefinition>,
    decoder: IncrementalToolDecoder,
    session_ready: bool,
    first_audio_sent: bool,
    last_vision_sent_at: Option<Instant>,
    last_vision_mono_us: Option<u64>,
    active_response_id: Option<String>,
    last_assistant_audio_item_id: Option<String>,
    cancelled_responses: HashSet<String>,
    cancelled_call_ids: HashSet<String>,
    call_to_response: HashMap<String, String>,
    call_to_name: HashMap<String, String>,
    pending_calls: HashMap<String, (String, String)>,
    emitted_calls: HashSet<String>,
    turn_counter: u64,
    map_fc_duplex: bool,
    map_input_mode: String,
    map_input_seq: u64,
    map_event_seq: u64,
    map_audio_buf: Vec<i16>,
    map_last_vision_b64: Option<String>,
    map_saw_fc_unit: bool,
    map_unit_had_tool_call: bool,
    map_unit_turn_eos: bool,
    map_unit_saw_think_delta: bool,
    map_close_sent: bool,
}

impl ProtocolState {
    fn new(kind: DuplexProtocolKind, cfg: &DuplexSessionConfig, caps: DuplexCapabilities) -> Self {
        let codec_kind = cfg.tool_codec.unwrap_or(ToolCodecKind::Json);
        let (tool_defs, decoder) = build_codec_parts(codec_kind);
        let session_ready = matches!(
            kind,
            DuplexProtocolKind::OpenAiRealtime
                | DuplexProtocolKind::QwenOmniRealtime
                | DuplexProtocolKind::LocalDuplexBinary
        );
        let map_fc_duplex = cfg
            .extra_body
            .as_ref()
            .and_then(|v| v.get("fc_duplex"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let map_input_mode = detect_map_input_mode(cfg);
        Self {
            kind,
            model: cfg.model.clone(),
            extra_body: cfg.extra_body.clone(),
            caps,
            codec_kind,
            tool_defs: tool_defs.0,
            decoder,
            session_ready,
            first_audio_sent: false,
            last_vision_sent_at: None,
            last_vision_mono_us: None,
            active_response_id: None,
            last_assistant_audio_item_id: None,
            cancelled_responses: HashSet::new(),
            cancelled_call_ids: HashSet::new(),
            call_to_response: HashMap::new(),
            call_to_name: HashMap::new(),
            pending_calls: HashMap::new(),
            emitted_calls: HashSet::new(),
            turn_counter: 0,
            map_fc_duplex,
            map_input_mode,
            map_input_seq: 0,
            map_event_seq: 0,
            map_audio_buf: Vec::new(),
            map_last_vision_b64: None,
            map_saw_fc_unit: false,
            map_unit_had_tool_call: false,
            map_unit_turn_eos: false,
            map_unit_saw_think_delta: false,
            map_close_sent: false,
        }
    }

    fn reset_decoder(&mut self) {
        let (_, dec) = build_codec_parts(self.codec_kind);
        self.decoder = dec;
    }

    fn encode_tool_result(&self, res: &ToolResult) -> deskdive_core::EncodedResult {
        match self.codec_kind {
            ToolCodecKind::Json => JsonToolCodec::new().encode_result(res),
            ToolCodecKind::Xml => XmlTagCodec::new().encode_result(res),
        }
    }

    fn initial_handshake_message(&self) -> Message {
        let fn_tools: Vec<Value> = self
            .tool_defs
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters_schema,
                })
            })
            .collect();

        match self.kind {
            DuplexProtocolKind::OpenAiRealtime | DuplexProtocolKind::QwenOmniRealtime => {
                let fmt = if self.kind == DuplexProtocolKind::OpenAiRealtime {
                    "pcm16"
                } else {
                    "pcm"
                };
                let mut session = Map::new();
                session.insert("modalities".into(), json!(["text", "audio"]));
                session.insert("input_audio_format".into(), json!(fmt));
                session.insert("output_audio_format".into(), json!(fmt));
                session.insert("tools".into(), Value::Array(fn_tools));
                if self.kind == DuplexProtocolKind::OpenAiRealtime {
                    session.insert("tool_choice".into(), json!("auto"));
                }
                merge_extra_obj(&mut session, &self.extra_body);
                Message::text(json!({ "type": "session.update", "session": session }).to_string())
            }
            DuplexProtocolKind::MiniCpmORealtime => {
                let mut payload = Map::new();
                payload.insert("mode".into(), json!("full_duplex"));
                payload.insert("use_tts".into(), json!(true));
                payload.insert("sample_rate".into(), json!(self.caps.audio_in_hz));
                if self.map_fc_duplex {
                    let fc_tools: Vec<Value> = self
                        .tool_defs
                        .iter()
                        .map(|t| {
                            json!({
                                "type": "function",
                                "function": {
                                    "name": t.name,
                                    "description": t.description,
                                    "parameters": t.parameters_schema,
                                }
                            })
                        })
                        .collect();
                    let mut system = Map::new();
                    system.insert(
                        "segments".into(),
                        json!([{ "kind": "text", "text": "You are DeskDive desktop control agent." }]),
                    );
                    if !fc_tools.is_empty() {
                        system.insert("tools".into(), Value::Array(fc_tools));
                    }
                    payload.insert("fc_duplex".into(), json!(true));
                    payload.insert("input_mode".into(), json!(self.map_input_mode));
                    payload.insert("generate_audio".into(), json!(true));
                    payload.insert("system".into(), Value::Object(system));
                } else {
                    let has_custom_prompt = self.extra_body.as_ref().is_some_and(|v| {
                        v.get("system_prompt").is_some() || v.get("instructions").is_some()
                    });
                    if !has_custom_prompt {
                        payload.insert(
                            "system_prompt".into(),
                            json!("You are DeskDive desktop control agent."),
                        );
                    }
                }
                merge_extra_obj(&mut payload, &self.extra_body);
                Message::text(json!({ "type": "session.init", "payload": payload }).to_string())
            }
            DuplexProtocolKind::GeminiLive => {
                let decls: Vec<Value> = self
                    .tool_defs
                    .iter()
                    .map(|t| json!({ "name": t.name, "description": t.description, "parameters": t.parameters_schema }))
                    .collect();
                let mut setup = Map::new();
                setup.insert("model".into(), json!(self.model));
                setup.insert(
                    "generationConfig".into(),
                    json!({ "responseModalities": ["AUDIO"] }),
                );
                setup.insert("tools".into(), json!([{ "functionDeclarations": decls }]));
                setup.insert("sessionResumption".into(), json!({}));
                merge_extra_obj(&mut setup, &self.extra_body);
                Message::text(json!({ "setup": setup }).to_string())
            }
            DuplexProtocolKind::LocalDuplexBinary => encode_binary_frame(
                BIN_HELLO,
                &json!({
                    "model": self.model,
                    "capabilities": self.caps,
                    "tools": self.tool_defs,
                    "extra_body": self.extra_body,
                }),
                &[],
            ),
        }
    }

    fn can_send_vision(&self, obs: &Observation, backlog: bool) -> bool {
        if !self.session_ready
            || (self.kind == DuplexProtocolKind::QwenOmniRealtime && !self.first_audio_sent)
        {
            return false;
        }
        match self.caps.vision_cap {
            VisionCap::Unlimited => true,
            VisionCap::Fps(fps) => {
                let min_us = 1_000_000u64 / u64::from(fps.max(1));
                if let Some(prev) = self.last_vision_mono_us
                    && obs.acquired.mono_us >= prev
                {
                    return obs.acquired.mono_us - prev >= min_us;
                }
                self.last_vision_sent_at
                    .is_none_or(|t| t.elapsed() >= Duration::from_micros(min_us))
            }
            VisionCap::MaxBytes(_) => !backlog || self.last_vision_sent_at.is_none(),
        }
    }

    fn vision_cooldown_sleep(&self, has_pending: bool) -> Option<Duration> {
        if !has_pending
            || !self.session_ready
            || (self.kind == DuplexProtocolKind::QwenOmniRealtime && !self.first_audio_sent)
        {
            return None;
        }
        if let VisionCap::Fps(fps) = self.caps.vision_cap
            && let Some(prev_at) = self.last_vision_sent_at
        {
            let interval = Duration::from_micros(1_000_000u64 / u64::from(fps.max(1)));
            let elapsed = prev_at.elapsed();
            if elapsed < interval {
                return Some(interval - elapsed);
            }
        }
        None
    }

    fn encode_control_item(&mut self, item: OutboundControl) -> Vec<Message> {
        match item {
            OutboundControl::Control(DuplexControl::Interrupt { audio_end_ms }) => {
                if let Some(rid) = self.active_response_id.take() {
                    self.cancelled_responses.insert(rid.clone());
                    let dropped: Vec<String> = self
                        .call_to_response
                        .iter()
                        .filter(|&(_, r)| *r == rid)
                        .map(|(cid, _)| cid.clone())
                        .collect();
                    for cid in dropped {
                        self.cancelled_call_ids.insert(cid.clone());
                        self.pending_calls.remove(&cid);
                    }
                }
                let mut msgs = Vec::new();
                match self.kind {
                    DuplexProtocolKind::OpenAiRealtime => {
                        msgs.push(Message::text(
                            json!({ "type": "response.cancel" }).to_string(),
                        ));
                        if self.caps.remote_truncate
                            && let Some(end_ms) = audio_end_ms
                            && let Some(item_id) = &self.last_assistant_audio_item_id
                        {
                            msgs.push(Message::text(
                                json!({
                                    "type": "conversation.item.truncate",
                                    "item_id": item_id,
                                    "content_index": 0,
                                    "audio_end_ms": end_ms,
                                })
                                .to_string(),
                            ));
                        }
                    }
                    DuplexProtocolKind::QwenOmniRealtime => {
                        msgs.push(Message::text(
                            json!({ "type": "response.cancel" }).to_string(),
                        ));
                    }
                    DuplexProtocolKind::MiniCpmORealtime => {
                        self.map_audio_buf.clear();
                    }
                    DuplexProtocolKind::GeminiLive => {}
                    DuplexProtocolKind::LocalDuplexBinary => {
                        msgs.push(encode_binary_frame(
                            BIN_CONTROL,
                            &json!({ "type": "interrupt", "audio_end_ms": audio_end_ms }),
                            &[],
                        ));
                    }
                }
                msgs
            }
            OutboundControl::Control(DuplexControl::HandoffDigest(d)) => {
                self.encode_text_turn_and_respond(&d)
            }
            OutboundControl::Control(DuplexControl::Close) => match self.kind {
                DuplexProtocolKind::MiniCpmORealtime => {
                    self.map_close_sent = true;
                    vec![Message::text(
                        json!({ "type": "session.close" }).to_string(),
                    )]
                }
                DuplexProtocolKind::LocalDuplexBinary => {
                    vec![encode_binary_frame(
                        BIN_CONTROL,
                        &json!({ "type": "close" }),
                        &[],
                    )]
                }
                _ => Vec::new(),
            },
            OutboundControl::SemanticDiff {
                app_id,
                summary,
                mono_us,
            } => match self.kind {
                DuplexProtocolKind::LocalDuplexBinary => vec![encode_binary_frame(
                    BIN_SEMANTIC_DIFF,
                    &json!({ "app_id": app_id, "summary": summary, "mono_us": mono_us }),
                    &[],
                )],
                _ => {
                    let txt = app_id.map_or(summary.clone(), |a| format!("[{a}] {summary}"));
                    self.encode_text_turn_and_respond(&txt)
                }
            },
            OutboundControl::ToolResult(res) => {
                let enc = self.encode_tool_result(&res);
                match self.kind {
                    DuplexProtocolKind::OpenAiRealtime | DuplexProtocolKind::QwenOmniRealtime => {
                        vec![
                            Message::text(
                                json!({
                                    "type": "conversation.item.create",
                                    "item": {
                                        "type": "function_call_output",
                                        "call_id": enc.call_id,
                                        "output": enc.json_payload.to_string(),
                                    }
                                })
                                .to_string(),
                            ),
                            Message::text(json!({ "type": "response.create" }).to_string()),
                        ]
                    }
                    DuplexProtocolKind::MiniCpmORealtime => {
                        if !self.map_fc_duplex {
                            if !self.first_audio_sent && self.map_input_mode != "audio" {
                                vec![self.build_map_silent_unit_msg()]
                            } else {
                                Vec::new()
                            }
                        } else {
                            let mut msgs = vec![Message::text(
                                json!({
                                    "type": "input.tool_result",
                                    "tool_call_id": enc.call_id,
                                    "content": enc.json_payload,
                                })
                                .to_string(),
                            )];
                            if !self.first_audio_sent && self.map_saw_fc_unit {
                                msgs.push(self.build_map_silent_unit_msg());
                            }
                            msgs
                        }
                    }
                    DuplexProtocolKind::GeminiLive => {
                        let name = self
                            .call_to_name
                            .remove(&enc.call_id)
                            .unwrap_or_else(|| "desktop_act".to_string());
                        vec![Message::text(
                            json!({
                                "toolResponse": {
                                    "functionResponses": [{
                                        "id": enc.call_id,
                                        "name": name,
                                        "response": enc.json_payload,
                                    }]
                                }
                            })
                            .to_string(),
                        )]
                    }
                    DuplexProtocolKind::LocalDuplexBinary => {
                        let img = res
                            .observation
                            .as_ref()
                            .and_then(|o| o.encoded.as_ref())
                            .map(|e| e.bytes.as_slice())
                            .unwrap_or(&[]);
                        vec![encode_binary_frame(BIN_TOOL_RESULT, &enc.json_payload, img)]
                    }
                }
            }
        }
    }

    fn encode_text_turn_and_respond(&mut self, text: &str) -> Vec<Message> {
        match self.kind {
            DuplexProtocolKind::OpenAiRealtime | DuplexProtocolKind::QwenOmniRealtime => vec![
                Message::text(
                    json!({
                        "type": "conversation.item.create",
                        "item": {
                            "type": "message",
                            "role": "user",
                            "content": [{ "type": "input_text", "text": text }],
                        }
                    })
                    .to_string(),
                ),
                Message::text(json!({ "type": "response.create" }).to_string()),
            ],
            DuplexProtocolKind::MiniCpmORealtime => {
                if self.map_fc_duplex {
                    self.map_event_seq += 1;
                    let event_id = format!("ev_{:06}", self.map_event_seq);
                    vec![Message::text(
                        json!({
                            "type": "input.standalone_event",
                            "content": text,
                            "event_id": event_id,
                        })
                        .to_string(),
                    )]
                } else {
                    let _ = text;
                    // Non-FC full_duplex (`fc=0`) has no text input channel on `input.append`
                    // and rejects audio-less frames with `missing_audio`; system instructions
                    // live in `session.init.payload.system_prompt` and turns are driven by
                    // audio+vision `input.append` units.
                    Vec::new()
                }
            }
            DuplexProtocolKind::GeminiLive => vec![Message::text(
                json!({
                    "clientContent": {
                        "turns": [{ "role": "user", "parts": [{ "text": text }] }],
                        "turnComplete": true,
                    }
                })
                .to_string(),
            )],
            DuplexProtocolKind::LocalDuplexBinary => {
                vec![encode_binary_frame(
                    BIN_SEMANTIC_DIFF,
                    &json!({ "summary": text }),
                    &[],
                )]
            }
        }
    }

    fn build_map_input_append_msg(&mut self, audio_b64: String, sample_rate: u32) -> Message {
        self.map_input_seq += 1;
        let input_id = format!("input_{:06}", self.map_input_seq);
        let mut input = Map::new();
        input.insert("audio".into(), json!(audio_b64));
        input.insert("sample_rate".into(), json!(sample_rate));
        input.insert("input_id".into(), json!(input_id));
        if self.map_input_mode != "audio"
            && let Some(ref frame_b64) = self.map_last_vision_b64
        {
            input.insert("video_frames".into(), json!([frame_b64]));
        }
        Message::text(json!({ "type": "input.append", "input": input }).to_string())
    }

    fn build_map_silent_unit_msg(&mut self) -> Message {
        let unit_samples = usize::try_from(self.caps.audio_in_hz.max(1600)).unwrap_or(16_000);
        let silent = vec![0u8; unit_samples * 4];
        self.build_map_input_append_msg(encode_base64(&silent), self.caps.audio_in_hz)
    }

    fn encode_audio(&mut self, audio: OutboundAudio) -> Option<Message> {
        self.first_audio_sent = true;
        if self.kind == DuplexProtocolKind::MiniCpmORealtime {
            self.map_audio_buf.extend_from_slice(&audio.pcm16);
            let unit_samples = usize::try_from(self.caps.audio_in_hz.max(1600)).unwrap_or(16_000);
            if self.map_audio_buf.len() < unit_samples {
                return None;
            }
            let chunk: Vec<i16> = self.map_audio_buf.drain(..unit_samples).collect();
            let f32_le = i16_to_f32_le_bytes(&chunk);
            return Some(
                self.build_map_input_append_msg(encode_base64(&f32_le), audio.sample_rate_hz),
            );
        }
        let mut raw_le = Vec::with_capacity(audio.pcm16.len() * 2);
        for s in &audio.pcm16 {
            raw_le.extend_from_slice(&s.to_le_bytes());
        }
        let msg = match self.kind {
            DuplexProtocolKind::OpenAiRealtime | DuplexProtocolKind::QwenOmniRealtime => {
                Message::text(
                    json!({ "type": "input_audio_buffer.append", "audio": encode_base64(&raw_le) })
                        .to_string(),
                )
            }
            DuplexProtocolKind::MiniCpmORealtime => unreachable!(),
            DuplexProtocolKind::GeminiLive => Message::text(
                json!({
                    "realtimeInput": {
                        "mediaChunks": [{
                            "mimeType": format!("audio/pcm;rate={}", audio.sample_rate_hz),
                            "data": encode_base64(&raw_le),
                        }]
                    }
                })
                .to_string(),
            ),
            DuplexProtocolKind::LocalDuplexBinary => encode_binary_frame(
                BIN_AUDIO_PCM16,
                &json!({
                    "origin": audio.origin,
                    "sample_rate_hz": audio.sample_rate_hz,
                    "mono_us": audio.mono_us,
                }),
                &raw_le,
            ),
        };
        Some(msg)
    }

    fn encode_vision(&mut self, obs: Observation, backlog: bool) -> Option<Message> {
        let img = obs.encoded.as_ref()?;
        let max_bytes = match self.caps.vision_cap {
            VisionCap::MaxBytes(limit) => Some(limit),
            _ if backlog => Some(BACKLOG_ADAPTIVE_MAX_BYTES),
            _ => None,
        };
        if let Some(limit) = max_bytes
            && img.bytes.len() > limit
        {
            tracing::warn!(target: "deskdive::duplex", bytes = img.bytes.len(), limit, "dropping oversized vision frame");
            return None;
        }
        if self.kind == DuplexProtocolKind::QwenOmniRealtime {
            let b64 = encode_base64(&img.bytes);
            if img.bytes.len() > QWEN_MAX_JPEG_BYTES || b64.len() > QWEN_MAX_B64_BYTES {
                tracing::warn!(target: "deskdive::duplex", bytes = img.bytes.len(), b64_bytes = b64.len(), "dropping Qwen frame >190KB/256KB");
                return None;
            }
            self.mark_vision_sent(&obs);
            return Some(Message::text(
                json!({ "type": "input_image_buffer.append", "image": b64 }).to_string(),
            ));
        }
        if self.kind == DuplexProtocolKind::MiniCpmORealtime {
            let b64 = encode_base64(&img.bytes);
            self.mark_vision_sent(&obs);
            self.map_last_vision_b64 = Some(b64);
            if self.map_input_mode == "audio" || self.first_audio_sent {
                return None;
            }
            return Some(self.build_map_silent_unit_msg());
        }

        let msg = match self.kind {
            DuplexProtocolKind::OpenAiRealtime => Message::text(
                json!({
                    "type": "conversation.item.create",
                    "item": {
                        "type": "message",
                        "role": "user",
                        "content": [{
                            "type": "input_image",
                            "image_url": format!("data:{};base64,{}", img.mime, encode_base64(&img.bytes)),
                        }]
                    }
                })
                .to_string(),
            ),
            DuplexProtocolKind::GeminiLive => Message::text(
                json!({
                    "realtimeInput": {
                        "mediaChunks": [{ "mimeType": img.mime, "data": encode_base64(&img.bytes) }]
                    }
                })
                .to_string(),
            ),
            DuplexProtocolKind::LocalDuplexBinary => encode_binary_frame(
                BIN_VISION_FRAME,
                &json!({
                    "observation_id": obs.id,
                    "surface_id": obs.surface_id,
                    "width": img.width,
                    "height": img.height,
                    "roi": obs.roi,
                    "changed_tiles": obs.changed_tiles,
                    "mime": img.mime,
                    "dhash": obs.dhash,
                }),
                &img.bytes,
            ),
            DuplexProtocolKind::MiniCpmORealtime | DuplexProtocolKind::QwenOmniRealtime => {
                unreachable!()
            }
        };
        self.mark_vision_sent(&obs);
        Some(msg)
    }

    fn mark_vision_sent(&mut self, obs: &Observation) {
        self.last_vision_sent_at = Some(Instant::now());
        self.last_vision_mono_us = Some(obs.acquired.mono_us);
    }

    fn handle_inbound_message(
        &mut self,
        msg: Message,
        secrets: &[&ResolvedSecret],
        header_vals: &[&str],
    ) -> Vec<DuplexOutputEvent> {
        match msg {
            Message::Text(txt) => self.handle_json_str(txt.as_str(), secrets, header_vals),
            Message::Binary(bin) => self.handle_binary(&bin, secrets, header_vals),
            Message::Ping(_) | Message::Pong(_) | Message::Close(_) | Message::Frame(_) => {
                Vec::new()
            }
        }
    }

    fn handle_binary(
        &mut self,
        data: &[u8],
        secrets: &[&ResolvedSecret],
        header_vals: &[&str],
    ) -> Vec<DuplexOutputEvent> {
        if self.kind != DuplexProtocolKind::LocalDuplexBinary {
            return std::str::from_utf8(data)
                .map(|s| self.handle_json_str(s, secrets, header_vals))
                .unwrap_or_default();
        }
        let Some((ftype, header, payload)) = decode_binary_frame(data) else {
            return vec![DuplexOutputEvent::Error(ModelError::Protocol(
                "malformed local-duplex binary frame".to_string(),
            ))];
        };
        match ftype {
            BIN_HELLO => {
                if let Some(caps_val) = header.get("capabilities")
                    && let Ok(neg) = serde_json::from_value::<DuplexCapabilities>(caps_val.clone())
                {
                    self.caps = neg;
                }
                self.session_ready = true;
                Vec::new()
            }
            BIN_AUDIO_OUT => {
                let hz = header
                    .get("sample_rate_hz")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(self.caps.audio_out_hz);
                let rid = header
                    .get("response_id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if rid
                    .as_ref()
                    .is_some_and(|r| self.cancelled_responses.contains(r))
                {
                    return Vec::new();
                }
                let pcm16 = bytes_le_to_i16(payload);
                if pcm16.is_empty() {
                    Vec::new()
                } else {
                    vec![DuplexOutputEvent::AudioDelta {
                        pcm16,
                        sample_rate_hz: hz,
                        response_id: rid,
                    }]
                }
            }
            BIN_EVENT_JSON => self.handle_json_val(&header, secrets, header_vals),
            _ => Vec::new(),
        }
    }

    fn handle_json_str(
        &mut self,
        raw: &str,
        secrets: &[&ResolvedSecret],
        header_vals: &[&str],
    ) -> Vec<DuplexOutputEvent> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        match serde_json::from_str::<Value>(trimmed) {
            Ok(v) => self.handle_json_val(&v, secrets, header_vals),
            Err(e) => vec![DuplexOutputEvent::Error(ModelError::Protocol(format!(
                "malformed WS JSON frame: {e}"
            )))],
        }
    }

    fn handle_json_val(
        &mut self,
        val: &Value,
        secrets: &[&ResolvedSecret],
        header_vals: &[&str],
    ) -> Vec<DuplexOutputEvent> {
        match self.kind {
            DuplexProtocolKind::GeminiLive => self.handle_gemini_json(val, secrets, header_vals),
            DuplexProtocolKind::MiniCpmORealtime => {
                self.handle_minicpm_json(val, secrets, header_vals)
            }
            DuplexProtocolKind::OpenAiRealtime | DuplexProtocolKind::QwenOmniRealtime => {
                self.handle_openai_json(val, secrets, header_vals)
            }
            DuplexProtocolKind::LocalDuplexBinary => {
                self.handle_local_json(val, secrets, header_vals)
            }
        }
    }

    fn is_cancelled_response(&self, rid: Option<&str>) -> bool {
        rid.is_some_and(|r| self.cancelled_responses.contains(r))
    }

    fn push_audio_b64(&self, b64: &str, rid: Option<String>, out: &mut Vec<DuplexOutputEvent>) {
        if self.is_cancelled_response(rid.as_deref()) {
            return;
        }
        if let Ok(bytes) = decode_base64(b64) {
            let pcm16 = bytes_le_to_i16(&bytes);
            if !pcm16.is_empty() {
                out.push(DuplexOutputEvent::AudioDelta {
                    pcm16,
                    sample_rate_hz: self.caps.audio_out_hz,
                    response_id: rid,
                });
            }
        }
    }

    fn push_text_delta(
        &mut self,
        delta: &str,
        rid: Option<String>,
        out: &mut Vec<DuplexOutputEvent>,
    ) {
        if delta.is_empty() || self.is_cancelled_response(rid.as_deref()) {
            return;
        }
        let decoded = self.decoder.push_text_delta(delta);
        if !decoded.reasoning_text.is_empty() {
            out.push(DuplexOutputEvent::ReasoningDelta {
                text: decoded.reasoning_text,
                response_id: rid.clone(),
            });
        }
        if !decoded.visible_text.is_empty() {
            out.push(DuplexOutputEvent::TextDelta {
                text: decoded.visible_text,
                response_id: rid,
            });
        }
    }

    fn flush_codec_proposals(&mut self, rid: Option<String>, out: &mut Vec<DuplexOutputEvent>) {
        if let Ok(finished) = self.decoder.finish() {
            if !finished.reasoning_text.is_empty() {
                out.push(DuplexOutputEvent::ReasoningDelta {
                    text: finished.reasoning_text,
                    response_id: rid.clone(),
                });
            }
            if !finished.visible_text.is_empty() {
                out.push(DuplexOutputEvent::TextDelta {
                    text: finished.visible_text,
                    response_id: rid.clone(),
                });
            }
            for prop in finished.proposals {
                if let Some(args_json) = decoded_proposal_to_json(&prop) {
                    out.push(DuplexOutputEvent::ToolCallProposed {
                        call_id: prop.call_id,
                        name: prop.raw_name,
                        arguments_json: args_json,
                        response_id: rid.clone(),
                    });
                }
            }
        }
        self.reset_decoder();
    }

    fn emit_tool_call_if_active(
        &mut self,
        call_id: String,
        name: String,
        arguments_json: String,
        rid: Option<String>,
        out: &mut Vec<DuplexOutputEvent>,
    ) {
        if self.is_cancelled_response(rid.as_deref()) || self.cancelled_call_ids.contains(&call_id)
        {
            self.pending_calls.remove(&call_id);
            return;
        }
        if !call_id.is_empty() && !name.is_empty() && self.emitted_calls.insert(call_id.clone()) {
            out.push(DuplexOutputEvent::ToolCallProposed {
                call_id,
                name,
                arguments_json,
                response_id: rid,
            });
        }
    }

    fn handle_openai_json(
        &mut self,
        val: &Value,
        secrets: &[&ResolvedSecret],
        header_vals: &[&str],
    ) -> Vec<DuplexOutputEvent> {
        let mut out = Vec::new();
        let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        let resp_id = extract_response_id(val).or_else(|| self.active_response_id.clone());

        match ev_type {
            "session.created" | "session.updated" => {
                self.session_ready = true;
                if let Some(h) = val
                    .get("session")
                    .and_then(|s| s.get("resumption_handle"))
                    .and_then(Value::as_str)
                {
                    out.push(DuplexOutputEvent::SessionResumptionUpdate {
                        handle: Some(h.to_string()),
                    });
                }
            }
            "response.created" => {
                if let Some(rid) = extract_response_id(val) {
                    self.active_response_id = Some(rid);
                }
            }
            "response.cancelled" | "response.interrupted" => {
                if let Some(rid) = resp_id {
                    self.cancelled_responses.insert(rid.clone());
                    if self.active_response_id.as_deref() == Some(&rid) {
                        self.active_response_id = None;
                    }
                    self.reset_decoder();
                    out.push(DuplexOutputEvent::ResponseCancelled { response_id: rid });
                }
            }
            "response.audio.delta" | "response.output_audio.delta" => {
                if let Some(id) = val.get("item_id").and_then(Value::as_str) {
                    self.last_assistant_audio_item_id = Some(id.to_string());
                }
                if let Some(b64) = val
                    .get("delta")
                    .or_else(|| val.get("audio"))
                    .and_then(Value::as_str)
                {
                    self.push_audio_b64(b64, resp_id, &mut out);
                }
            }
            "response.text.delta"
            | "response.output_text.delta"
            | "response.audio_transcript.delta" => {
                if let Some(d) = val.get("delta").and_then(Value::as_str) {
                    self.push_text_delta(d, resp_id, &mut out);
                }
            }
            "conversation.item.input_audio_transcription.completed"
            | "input_audio_buffer.processed" => {
                if let Some(t) = val.get("transcript").and_then(Value::as_str)
                    && !t.trim().is_empty()
                {
                    out.push(DuplexOutputEvent::Transcript {
                        origin: AudioOrigin::Operator,
                        text: t.to_string(),
                        is_final: true,
                    });
                }
            }
            "response.function_call_arguments.delta"
                if !self.is_cancelled_response(resp_id.as_deref()) =>
            {
                if let Some(cid) = val
                    .get("call_id")
                    .or_else(|| val.get("item_id"))
                    .and_then(Value::as_str)
                {
                    if let Some(rid) = &resp_id {
                        self.call_to_response.insert(cid.to_string(), rid.clone());
                    }
                    let entry = self.pending_calls.entry(cid.to_string()).or_default();
                    if let Some(n) = val.get("name").and_then(Value::as_str) {
                        entry.0 = n.to_string();
                    }
                    if let Some(d) = val.get("delta").and_then(Value::as_str) {
                        entry.1.push_str(d);
                    }
                }
            }
            "response.function_call_arguments.done" => {
                let cid = val
                    .get("call_id")
                    .or_else(|| val.get("item_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let rid = extract_response_id(val)
                    .or_else(|| self.call_to_response.get(&cid).cloned())
                    .or(resp_id);
                let (acc_n, acc_a) = self.pending_calls.remove(&cid).unwrap_or_default();
                let name = val
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map_or(acc_n, str::to_string);
                let args = val
                    .get("arguments")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map_or(acc_a, str::to_string);
                self.emit_tool_call_if_active(cid, name, args, rid, &mut out);
            }
            "response.output_item.done" | "function_call" => {
                let item = val.get("item").unwrap_or(val);
                if ev_type == "function_call"
                    || item.get("type").and_then(Value::as_str) == Some("function_call")
                {
                    let cid = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let rid = extract_response_id(val)
                        .or_else(|| self.call_to_response.get(&cid).cloned())
                        .or(resp_id);
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let args = json_args_string(item.get("arguments"));
                    self.emit_tool_call_if_active(cid, name, args, rid, &mut out);
                }
            }
            "response.done" => {
                let done_rid = extract_response_id(val).or(resp_id);
                let status = val
                    .get("response")
                    .and_then(|r| r.get("status"))
                    .and_then(Value::as_str)
                    .unwrap_or("completed");
                if self.active_response_id == done_rid {
                    self.active_response_id = None;
                }
                if status == "cancelled" || self.is_cancelled_response(done_rid.as_deref()) {
                    if let Some(rid) = done_rid
                        && self.cancelled_responses.insert(rid.clone())
                    {
                        out.push(DuplexOutputEvent::ResponseCancelled { response_id: rid });
                    }
                    self.reset_decoder();
                    return out;
                }
                self.flush_codec_proposals(done_rid.clone(), &mut out);
                out.push(DuplexOutputEvent::ResponseDone {
                    response_id: done_rid,
                });
            }
            "error" => out.push(DuplexOutputEvent::Error(ModelError::Protocol(
                redact_val_err(val, secrets, header_vals),
            ))),
            _ => {}
        }
        out
    }

    fn push_minicpm_audio_b64(
        &self,
        b64: &str,
        sample_rate_hz: u32,
        rid: Option<String>,
        out: &mut Vec<DuplexOutputEvent>,
    ) {
        if self.is_cancelled_response(rid.as_deref()) {
            return;
        }
        if let Ok(bytes) = decode_base64(b64) {
            let pcm16 = f32_le_bytes_to_i16(&bytes);
            if !pcm16.is_empty() {
                out.push(DuplexOutputEvent::AudioDelta {
                    pcm16,
                    sample_rate_hz,
                    response_id: rid,
                });
            }
        }
    }

    fn handle_minicpm_json(
        &mut self,
        val: &Value,
        secrets: &[&ResolvedSecret],
        header_vals: &[&str],
    ) -> Vec<DuplexOutputEvent> {
        let mut out = Vec::new();
        let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        let resp_id = extract_response_id(val).or_else(|| self.active_response_id.clone());
        let event_sample_rate = val
            .get("sample_rate")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&hz| hz > 0)
            .unwrap_or(self.caps.audio_out_hz);

        match ev_type {
            "session.created" | "initialized" => self.session_ready = true,
            "session.queued"
            | "session.queue_update"
            | "session.queue_done"
            | "queued"
            | "queue_update"
            | "queue_done" => {}
            "response.created" => {
                if let Some(rid) = extract_response_id(val) {
                    self.active_response_id = Some(rid);
                }
            }
            "response.unit.started" => {
                self.map_saw_fc_unit = true;
                self.map_unit_had_tool_call = false;
                self.map_unit_turn_eos = false;
                self.map_unit_saw_think_delta = false;
                self.active_response_id = extract_response_id(val).or_else(|| {
                    val.get("unit_index")
                        .and_then(Value::as_i64)
                        .map(|u| format!("minicpm_unit_{u}"))
                });
            }
            "response.think.begin" => {
                self.map_unit_saw_think_delta = false;
            }
            "response.think.delta" => {
                let text = extract_steps_text(val)
                    .or_else(|| {
                        val.get("delta")
                            .or_else(|| val.get("text"))
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .unwrap_or_default();
                if !text.is_empty() && !self.is_cancelled_response(resp_id.as_deref()) {
                    self.map_unit_saw_think_delta = true;
                    out.push(DuplexOutputEvent::ReasoningDelta {
                        text,
                        response_id: resp_id,
                    });
                }
            }
            "response.think.end" => {
                if !self.map_unit_saw_think_delta
                    && let Some(full) = val.get("full_text").and_then(Value::as_str)
                    && !full.is_empty()
                    && !self.is_cancelled_response(resp_id.as_deref())
                {
                    out.push(DuplexOutputEvent::ReasoningDelta {
                        text: full.to_string(),
                        response_id: resp_id,
                    });
                }
            }
            "response.spoken.delta" | "response.spoken.delta.audio" => {
                if let Some(b64) = val
                    .get("audio")
                    .or_else(|| val.get("audio_base64"))
                    .or_else(|| {
                        (ev_type == "response.spoken.delta.audio")
                            .then(|| val.get("delta"))
                            .flatten()
                    })
                    .and_then(Value::as_str)
                    && !b64.is_empty()
                {
                    self.push_minicpm_audio_b64(b64, event_sample_rate, resp_id.clone(), &mut out);
                }
                if let Some(text) = extract_steps_text(val).or_else(|| {
                    (val.get("audio").is_none() && val.get("audio_base64").is_none())
                        .then(|| {
                            val.get("text")
                                .or_else(|| val.get("delta"))
                                .and_then(Value::as_str)
                        })
                        .flatten()
                        .map(str::to_string)
                }) {
                    self.push_text_delta(&text, resp_id, &mut out);
                }
            }
            "response.spoken.end" => {
                if val.get("reason").and_then(Value::as_str) == Some("turn_eos") {
                    self.map_unit_turn_eos = true;
                }
            }
            "response.output.delta" => {
                let kind = val.get("kind").and_then(Value::as_str).unwrap_or("");
                if kind == "audio" {
                    if let Some(b64) = val
                        .get("audio")
                        .or_else(|| val.get("audio_base64"))
                        .and_then(Value::as_str)
                        && !b64.is_empty()
                    {
                        self.push_minicpm_audio_b64(b64, event_sample_rate, resp_id, &mut out);
                    }
                } else if kind == "text" {
                    if let Some(t) = val
                        .get("text")
                        .or_else(|| val.get("delta"))
                        .and_then(Value::as_str)
                    {
                        self.push_text_delta(t, resp_id, &mut out);
                    }
                } else if kind == "listen" {
                    let done_rid = extract_response_id(val).or(resp_id);
                    if self.active_response_id == done_rid {
                        self.active_response_id = None;
                    }
                    self.turn_counter += 1;
                    self.flush_codec_proposals(done_rid.clone(), &mut out);
                    out.push(DuplexOutputEvent::ResponseDone {
                        response_id: done_rid,
                    });
                }
            }
            "response.output_audio.delta"
            | "audio.delta"
            | "response.audio.delta"
            | "output.audio" => {
                if let Some(b64) = val
                    .get("audio_base64")
                    .or_else(|| val.get("audio"))
                    .or_else(|| val.get("delta"))
                    .and_then(Value::as_str)
                    && !b64.is_empty()
                {
                    self.push_minicpm_audio_b64(b64, event_sample_rate, resp_id.clone(), &mut out);
                }
                if ev_type == "response.output_audio.delta"
                    && let Some(t) = val.get("text").and_then(Value::as_str)
                {
                    self.push_text_delta(t, resp_id, &mut out);
                }
            }
            "text.delta" | "response.text.delta" | "response.output_text.delta" | "output.text" => {
                if let Some(t) = val
                    .get("delta")
                    .or_else(|| val.get("text"))
                    .and_then(Value::as_str)
                {
                    self.push_text_delta(t, resp_id, &mut out);
                }
            }
            "transcript" | "input.transcript" => {
                if let Some(t) = val.get("text").and_then(Value::as_str) {
                    out.push(DuplexOutputEvent::Transcript {
                        origin: AudioOrigin::Operator,
                        text: t.to_string(),
                        is_final: val.get("is_final").and_then(Value::as_bool).unwrap_or(true),
                    });
                }
            }
            "response.tool_call.begin" => {
                if let Some(cid) = val
                    .get("tool_call_id")
                    .or_else(|| val.get("call_id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let entry = self.pending_calls.entry(cid.to_string()).or_default();
                    if let Some(n) = val
                        .get("call")
                        .and_then(|c| c.get("name"))
                        .and_then(Value::as_str)
                    {
                        entry.0 = n.to_string();
                    }
                }
            }
            "response.tool_call.delta" => {
                if let Some(cid) = val
                    .get("tool_call_id")
                    .or_else(|| val.get("call_id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let entry = self.pending_calls.entry(cid.to_string()).or_default();
                    if let Some(d) = extract_steps_text(val)
                        .or_else(|| val.get("delta").and_then(Value::as_str).map(str::to_string))
                    {
                        entry.1.push_str(&d);
                    }
                }
            }
            "response.tool_call.done" => {
                if val
                    .get("error")
                    .and_then(Value::as_str)
                    .is_some_and(|e| !e.is_empty())
                {
                    if let Some(cid) = val.get("tool_call_id").and_then(Value::as_str) {
                        self.pending_calls.remove(cid);
                    }
                    return out;
                }
                let call = val.get("call").unwrap_or(val);
                let cid = val
                    .get("tool_call_id")
                    .or_else(|| call.get("tool_call_id"))
                    .or_else(|| call.get("id"))
                    .or_else(|| val.get("call_id"))
                    .or_else(|| val.get("id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map_or_else(
                        || format!("fc_{}", self.emitted_calls.len()),
                        str::to_string,
                    );
                let (acc_n, _) = self.pending_calls.remove(&cid).unwrap_or_default();
                let name = call
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map_or(acc_n, str::to_string);
                let args = json_args_string(call.get("arguments").or_else(|| call.get("args")));
                if !name.is_empty() {
                    self.map_unit_had_tool_call = true;
                    self.emit_tool_call_if_active(cid, name, args, resp_id, &mut out);
                }
            }
            "tool_call"
            | "function_call"
            | "response.function_call_arguments.done"
            | "response.output_item.done" => {
                let item = val.get("item").unwrap_or(val);
                let cid = item
                    .get("call_id")
                    .or_else(|| item.get("tool_call_id"))
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("fc_0")
                    .to_string();
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let args = json_args_string(item.get("arguments").or_else(|| item.get("args")));
                if !name.is_empty() {
                    self.map_unit_had_tool_call = true;
                }
                self.emit_tool_call_if_active(cid, name, args, resp_id, &mut out);
            }
            "response.unit.committed" => {
                if self.map_unit_had_tool_call || self.map_unit_turn_eos || !self.first_audio_sent {
                    let done_rid = extract_response_id(val).or(resp_id);
                    self.active_response_id = None;
                    self.turn_counter += 1;
                    self.flush_codec_proposals(done_rid.clone(), &mut out);
                    out.push(DuplexOutputEvent::ResponseDone {
                        response_id: done_rid,
                    });
                }
            }
            "response.done" | "turn.done" => {
                let done_rid = extract_response_id(val).or(resp_id);
                self.active_response_id = None;
                self.turn_counter += 1;
                self.flush_codec_proposals(done_rid.clone(), &mut out);
                out.push(DuplexOutputEvent::ResponseDone {
                    response_id: done_rid,
                });
            }
            "response.cancelled" | "session.interrupted" => {
                let rid = resp_id.unwrap_or_else(|| format!("minicpm_turn_{}", self.turn_counter));
                self.cancelled_responses.insert(rid.clone());
                self.active_response_id = None;
                self.reset_decoder();
                out.push(DuplexOutputEvent::ResponseCancelled { response_id: rid });
            }
            "session.closed" => {
                let reason = val.get("reason").and_then(Value::as_str).unwrap_or("");
                if !self.map_close_sent
                    && !reason.is_empty()
                    && reason != "client_closed"
                    && reason != "bridge_closed"
                {
                    let msg = redact_secrets_with_values(
                        &val.to_string(),
                        secrets,
                        header_vals.iter().copied(),
                    );
                    out.push(DuplexOutputEvent::Error(ModelError::Protocol(msg)));
                }
            }
            "error" => out.push(DuplexOutputEvent::Error(ModelError::Protocol(
                redact_val_err(val, secrets, header_vals),
            ))),
            _ => {}
        }
        out
    }

    fn handle_gemini_json(
        &mut self,
        val: &Value,
        secrets: &[&ResolvedSecret],
        header_vals: &[&str],
    ) -> Vec<DuplexOutputEvent> {
        let mut out = Vec::new();
        if val.get("setupComplete").is_some() {
            self.session_ready = true;
        }
        if let Some(resump) = val.get("sessionResumptionUpdate") {
            let handle = resump
                .get("newHandle")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            out.push(DuplexOutputEvent::SessionResumptionUpdate { handle });
        }
        if let Some(ids) = val
            .get("toolCallCancellation")
            .and_then(|c| c.get("ids"))
            .and_then(Value::as_array)
        {
            for id in ids.iter().filter_map(Value::as_str) {
                self.cancelled_call_ids.insert(id.to_string());
                out.push(DuplexOutputEvent::ResponseCancelled {
                    response_id: id.to_string(),
                });
            }
        }
        let turn_rid = format!("gemini_turn_{}", self.turn_counter);
        if let Some(calls) = val
            .get("toolCall")
            .and_then(|t| t.get("functionCalls"))
            .and_then(Value::as_array)
        {
            for fc in calls {
                self.push_gemini_fc(fc, &turn_rid, &mut out);
            }
        }
        if let Some(sc) = val.get("serverContent") {
            let interrupted = sc
                .get("interrupted")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if interrupted {
                self.cancelled_responses.insert(turn_rid.clone());
                self.reset_decoder();
                out.push(DuplexOutputEvent::ResponseCancelled {
                    response_id: turn_rid.clone(),
                });
            }
            if let Some(in_tr) = sc.get("inputTranscription")
                && let Some(text) = in_tr.get("text").and_then(Value::as_str)
                && !text.is_empty()
            {
                out.push(DuplexOutputEvent::Transcript {
                    origin: AudioOrigin::Operator,
                    text: text.to_string(),
                    is_final: in_tr
                        .get("finished")
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                });
            }
            if !interrupted
                && let Some(parts) = sc
                    .get("modelTurn")
                    .and_then(|m| m.get("parts"))
                    .and_then(Value::as_array)
            {
                for part in parts {
                    if let Some(inline) = part.get("inlineData")
                        && inline
                            .get("mimeType")
                            .and_then(Value::as_str)
                            .is_some_and(|m| m.starts_with("audio/"))
                        && let Some(b64) = inline.get("data").and_then(Value::as_str)
                    {
                        self.push_audio_b64(b64, Some(turn_rid.clone()), &mut out);
                    }
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        if part.get("thought").and_then(Value::as_bool) == Some(true) {
                            if !text.is_empty() && !self.is_cancelled_response(Some(&turn_rid)) {
                                out.push(DuplexOutputEvent::ReasoningDelta {
                                    text: text.to_string(),
                                    response_id: Some(turn_rid.clone()),
                                });
                            }
                        } else {
                            self.push_text_delta(text, Some(turn_rid.clone()), &mut out);
                        }
                    }
                    if let Some(fc) = part.get("functionCall") {
                        self.push_gemini_fc(fc, &turn_rid, &mut out);
                    }
                }
            }
            if sc
                .get("turnComplete")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                self.turn_counter += 1;
                if !interrupted {
                    self.flush_codec_proposals(Some(turn_rid.clone()), &mut out);
                    out.push(DuplexOutputEvent::ResponseDone {
                        response_id: Some(turn_rid),
                    });
                }
            }
        }
        if val.get("error").is_some() {
            out.push(DuplexOutputEvent::Error(ModelError::Protocol(
                redact_val_err(val, secrets, header_vals),
            )));
        }
        out
    }

    fn push_gemini_fc(&mut self, fc: &Value, turn_rid: &str, out: &mut Vec<DuplexOutputEvent>) {
        let name = fc
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if name.is_empty() {
            return;
        }
        let cid = fc
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || format!("gemini_call_{}", self.emitted_calls.len() + 1),
                str::to_string,
            );
        self.call_to_name.insert(cid.clone(), name.clone());
        let args = fc
            .get("args")
            .cloned()
            .unwrap_or_else(|| json!({}))
            .to_string();
        self.emit_tool_call_if_active(cid, name, args, Some(turn_rid.to_string()), out);
    }

    fn handle_local_json(
        &mut self,
        val: &Value,
        secrets: &[&ResolvedSecret],
        header_vals: &[&str],
    ) -> Vec<DuplexOutputEvent> {
        let mut out = Vec::new();
        let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        let rid = extract_response_id(val);
        match ev_type {
            "hello" | "ready" => self.session_ready = true,
            "text_delta" => {
                if let Some(t) = val.get("text").and_then(Value::as_str) {
                    self.push_text_delta(t, rid, &mut out);
                }
            }
            "transcript" => {
                if let Some(t) = val.get("text").and_then(Value::as_str) {
                    let origin = match val.get("origin").and_then(Value::as_str) {
                        Some("world") => AudioOrigin::World,
                        Some("reply") => AudioOrigin::Reply,
                        _ => AudioOrigin::Operator,
                    };
                    out.push(DuplexOutputEvent::Transcript {
                        origin,
                        text: t.to_string(),
                        is_final: val.get("is_final").and_then(Value::as_bool).unwrap_or(true),
                    });
                }
            }
            "tool_call" => {
                let cid = val
                    .get("call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("local_0")
                    .to_string();
                let name = val
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let args = json_args_string(val.get("arguments"));
                self.emit_tool_call_if_active(cid, name, args, rid, &mut out);
            }
            "response_cancelled" => {
                if let Some(r) = rid {
                    self.cancelled_responses.insert(r.clone());
                    self.reset_decoder();
                    out.push(DuplexOutputEvent::ResponseCancelled { response_id: r });
                }
            }
            "response_done" => {
                self.flush_codec_proposals(rid.clone(), &mut out);
                out.push(DuplexOutputEvent::ResponseDone { response_id: rid });
            }
            "session_resumption" => out.push(DuplexOutputEvent::SessionResumptionUpdate {
                handle: val
                    .get("handle")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            }),
            "error" => out.push(DuplexOutputEvent::Error(ModelError::Protocol(
                redact_val_err(val, secrets, header_vals),
            ))),
            _ => {}
        }
        out
    }
}

async fn run_ws_session(
    kind: DuplexProtocolKind,
    cfg: DuplexSessionConfig,
    caps: DuplexCapabilities,
    mut feed: DuplexFeed,
    output: DuplexOutput,
    cancel: Cancel,
) -> Result<(), ModelError> {
    let url = append_query_params(&cfg.endpoint, &cfg.query_params);
    let uri: Uri = url
        .parse()
        .map_err(|e| ModelError::Protocol(format!("invalid duplex WS URI: {e}")))?;

    let mut req_builder = ClientRequestBuilder::new(uri);
    for (k, v) in &cfg.headers {
        req_builder = req_builder.with_header(k.as_str(), v.as_str());
    }
    if let Some(secret) = &cfg.api_key {
        let (hdr_name, hdr_val) = match kind {
            DuplexProtocolKind::GeminiLive => ("x-goog-api-key", secret.expose().to_string()),
            _ => ("Authorization", format!("Bearer {}", secret.expose())),
        };
        if !cfg.headers.keys().any(|k| k.eq_ignore_ascii_case(hdr_name)) {
            req_builder = req_builder.with_header(hdr_name, hdr_val);
        }
    }
    if let Some(sub) = cfg
        .subprotocol
        .as_deref()
        .or_else(|| kind.default_subprotocol())
    {
        req_builder = req_builder.with_sub_protocol(sub);
    }

    let ws_cfg = WebSocketConfig::default()
        .read_buffer_size(128 * 1024)
        .write_buffer_size(WS_WRITE_BUFFER_SIZE)
        .max_write_buffer_size(WS_MAX_WRITE_BUFFER_SIZE);

    let secret_refs: Vec<&ResolvedSecret> = cfg.api_key.iter().collect();
    let header_vals: Vec<&str> = cfg.headers.values().map(String::as_str).collect();

    let (mut ws, _resp) = tokio::select! {
        _ = cancel.cancelled() => return Err(ModelError::Cancelled),
        res = tokio::time::timeout(cfg.timeout, connect_async_with_config(req_builder, Some(ws_cfg), true)) => {
            match res {
                Ok(Ok(pair)) => pair,
                Ok(Err(e)) => {
                    let msg = redact_secrets_with_values(&e.to_string(), &secret_refs, header_vals.iter().copied());
                    return Err(map_ws_error(&msg, false));
                }
                Err(_) => return Err(ModelError::Timeout("WS connect handshake timed out".to_string())),
            }
        }
    };

    let mut state = ProtocolState::new(kind, &cfg, caps);
    let mut outbound = OutboundPriorities::new();
    let init_msg = state.initial_handshake_message();
    send_ws_message_cancellable(&mut ws, init_msg, &cancel, &secret_refs, &header_vals).await?;

    let mut feed_closed = false;
    let mut closing_requested = false;

    loop {
        if !feed_closed {
            while let Ok(item) = tokio::time::timeout(Duration::ZERO, feed.recv()).await {
                match item {
                    Some(it) => {
                        closing_requested |= outbound.push_feed_item(it, caps.separate_world_audio)
                    }
                    None => {
                        feed_closed = true;
                        break;
                    }
                }
            }
        }

        if let Some(msg) = pop_next_priority_message(&mut state, &mut outbound) {
            send_ws_message_cancellable(&mut ws, msg, &cancel, &secret_refs, &header_vals).await?;
            continue;
        }
        if closing_requested {
            break;
        }
        if cancel.is_cancelled() {
            close_ws_gracefully(&mut ws).await;
            return Err(ModelError::Cancelled);
        }

        let vision_wait = state.vision_cooldown_sleep(outbound.pending_vision.is_some());
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                outbound.pending_control_frames.clear();
                close_ws_gracefully(&mut ws).await;
                return Err(ModelError::Cancelled);
            }
            _ = async {
                if let Some(d) = vision_wait {
                    tokio::time::sleep(d).await;
                }
            }, if vision_wait.is_some() => {}
            maybe_feed = feed.recv(), if !feed_closed => {
                match maybe_feed {
                    Some(item) => closing_requested |= outbound.push_feed_item(item, caps.separate_world_audio),
                    None => feed_closed = true,
                }
            }
            ws_item = poll_fn(|cx| Pin::new(&mut ws).poll_next(cx)) => {
                match ws_item {
                    Some(Ok(Message::Close(_))) | None => return Ok(()),
                    Some(Ok(msg)) => {
                        for ev in state.handle_inbound_message(msg, &secret_refs, &header_vals) {
                            if output.send(ev).await.is_err() {
                                close_ws_gracefully(&mut ws).await;
                                return Ok(());
                            }
                        }
                    }
                    Some(Err(e)) => {
                        let msg = redact_secrets_with_values(&e.to_string(), &secret_refs, header_vals.iter().copied());
                        return Err(map_ws_error(&msg, true));
                    }
                }
            }
        }
    }

    while let Some(msg) = outbound.pending_control_frames.pop_front() {
        let _ =
            send_ws_message_cancellable(&mut ws, msg, &cancel, &secret_refs, &header_vals).await;
    }
    while let Some(ctrl) = outbound.control_q.pop_front() {
        for msg in state.encode_control_item(ctrl) {
            let _ = send_ws_message_cancellable(&mut ws, msg, &cancel, &secret_refs, &header_vals)
                .await;
        }
    }
    close_ws_gracefully(&mut ws).await;
    Ok(())
}

fn pop_next_priority_message(
    state: &mut ProtocolState,
    outbound: &mut OutboundPriorities,
) -> Option<Message> {
    if let Some(msg) = outbound.pending_control_frames.pop_front() {
        return Some(msg);
    }
    if state.kind != DuplexProtocolKind::MiniCpmORealtime || state.session_ready {
        while let Some(ctrl) = outbound.control_q.pop_front() {
            let mut encoded = state.encode_control_item(ctrl);
            if !encoded.is_empty() {
                let first = encoded.remove(0);
                outbound.pending_control_frames.extend(encoded);
                return Some(first);
            }
        }
    } else if let Some(pos) = outbound
        .control_q
        .iter()
        .position(|c| matches!(c, OutboundControl::Control(DuplexControl::Close)))
        && let Some(ctrl) = outbound.control_q.remove(pos)
    {
        let mut encoded = state.encode_control_item(ctrl);
        if !encoded.is_empty() {
            let first = encoded.remove(0);
            outbound.pending_control_frames.extend(encoded);
            return Some(first);
        }
    }
    while state.session_ready
        && let Some(audio) = outbound.audio_q.pop_front()
    {
        if let Some(msg) = state.encode_audio(audio) {
            return Some(msg);
        }
    }
    let backlog = outbound.has_backlog();
    if let Some(obs) = outbound.pending_vision.take() {
        if state.can_send_vision(&obs, backlog) {
            if let Some(msg) = state.encode_vision(obs, backlog) {
                return Some(msg);
            }
        } else {
            outbound.pending_vision = Some(obs);
        }
    }
    None
}

async fn send_ws_message_cancellable<S>(
    ws: &mut tokio_tungstenite::WebSocketStream<S>,
    msg: Message,
    cancel: &Cancel,
    secret_refs: &[&ResolvedSecret],
    header_vals: &[&str],
) -> Result<(), ModelError>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(ModelError::Cancelled),
        res = async {
            poll_fn(|cx| Pin::new(&mut *ws).poll_ready(cx)).await?;
            Pin::new(&mut *ws).start_send(msg)?;
            poll_fn(|cx| Pin::new(&mut *ws).poll_flush(cx)).await
        } => res.map_err(|e| {
            let msg = redact_secrets_with_values(&e.to_string(), secret_refs, header_vals.iter().copied());
            map_ws_error(&msg, true)
        }),
    }
}

async fn close_ws_gracefully<S>(ws: &mut tokio_tungstenite::WebSocketStream<S>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let _ = tokio::time::timeout(CLOSE_HANDSHAKE_TIMEOUT, async {
        let mut write_done = false;
        let mut read_done = false;
        poll_fn(|cx| {
            if !write_done {
                match Pin::new(&mut *ws).poll_close(cx) {
                    Poll::Ready(Ok(())) => write_done = true,
                    Poll::Ready(Err(_)) => {
                        write_done = true;
                        read_done = true;
                    }
                    Poll::Pending => {}
                }
            }
            while !read_done {
                match Pin::new(&mut *ws).poll_next(cx) {
                    Poll::Ready(Some(Ok(Message::Close(_))))
                    | Poll::Ready(None)
                    | Poll::Ready(Some(Err(_))) => read_done = true,
                    Poll::Ready(Some(Ok(_))) => continue,
                    Poll::Pending => break,
                }
            }
            if write_done && read_done {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    })
    .await;
}

fn map_ws_error(msg: &str, connected: bool) -> ModelError {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("401") || lower.contains("403") || lower.contains("unauthorized") {
        ModelError::Auth(msg.to_string())
    } else if lower.contains("429") || lower.contains("rate limit") {
        ModelError::RateLimited {
            retry_after_ms: None,
        }
    } else if lower.contains("timed out") || lower.contains("timeout") {
        ModelError::Timeout(msg.to_string())
    } else if !connected || lower.contains("connection") || lower.contains("io error") {
        ModelError::Connection(msg.to_string())
    } else {
        ModelError::Protocol(msg.to_string())
    }
}

fn merge_extra_obj(target: &mut Map<String, Value>, extra: &Option<Value>) {
    if let Some(obj) = extra.as_ref().and_then(Value::as_object) {
        for (k, v) in obj {
            target.insert(k.clone(), v.clone());
        }
    }
}

fn redact_val_err(val: &Value, secrets: &[&ResolvedSecret], header_vals: &[&str]) -> String {
    redact_secrets_with_values(
        &val.get("error").unwrap_or(val).to_string(),
        secrets,
        header_vals.iter().copied(),
    )
}

fn json_args_string(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => "{}".to_string(),
    }
}

fn encode_binary_frame(frame_type: u8, header: &Value, payload: &[u8]) -> Message {
    let header_bytes = serde_json::to_vec(header).unwrap_or_else(|_| b"{}".to_vec());
    let header_len = u32::try_from(header_bytes.len()).unwrap_or(u32::MAX);
    let mut buf = Vec::with_capacity(8 + header_bytes.len() + payload.len());
    buf.extend_from_slice(&[BIN_MAGIC, frame_type, 0, 0]);
    buf.extend_from_slice(&header_len.to_be_bytes());
    buf.extend_from_slice(&header_bytes[..header_len as usize]);
    buf.extend_from_slice(payload);
    Message::binary(buf)
}

fn decode_binary_frame(data: &[u8]) -> Option<(u8, Value, &[u8])> {
    if data.len() < 8 || data[0] != BIN_MAGIC {
        return None;
    }
    let header_len = u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let end = 8usize.checked_add(header_len)?;
    if end > data.len() {
        return None;
    }
    let header = serde_json::from_slice(&data[8..end]).ok()?;
    Some((data[1], header, &data[end..]))
}

fn bytes_le_to_i16(bytes: &[u8]) -> Vec<i16> {
    let (chunks, _) = bytes.as_chunks::<2>();
    chunks.iter().map(|p| i16::from_le_bytes(*p)).collect()
}

fn i16_to_f32_le_bytes(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 4);
    for &s in samples {
        let f = f32::from(s) / 32768.0;
        out.extend_from_slice(&f.to_le_bytes());
    }
    out
}

fn f32_le_bytes_to_i16(bytes: &[u8]) -> Vec<i16> {
    let (chunks, _) = bytes.as_chunks::<4>();
    chunks
        .iter()
        .map(|b| {
            let v = f32::from_le_bytes(*b);
            if !v.is_finite() {
                0
            } else {
                (v.clamp(-1.0, 1.0) * 32767.0).round() as i16
            }
        })
        .collect()
}

fn extract_steps_text(val: &Value) -> Option<String> {
    let steps = val.get("steps")?.as_array()?;
    let mut buf = String::new();
    for step in steps {
        let kind = step.get("kind").and_then(Value::as_str).unwrap_or("text");
        if kind == "text"
            && let Some(t) = step.get("text").and_then(Value::as_str)
        {
            buf.push_str(t);
        }
    }
    (!buf.is_empty()).then_some(buf)
}

fn detect_map_input_mode(cfg: &DuplexSessionConfig) -> String {
    if let Some(explicit) = cfg
        .extra_body
        .as_ref()
        .and_then(|v| v.get("input_mode"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        && (explicit == "audio" || explicit == "omni")
    {
        return explicit;
    }
    for key in ["source_mode", "mode"] {
        if let Some(val) = cfg.query_params.get(key) {
            let lower = val.trim().to_ascii_lowercase();
            if lower == "audio" {
                return "audio".to_string();
            }
            if lower == "omni" || lower == "video" {
                return "omni".to_string();
            }
        }
    }
    if let Some((_, query)) = cfg.endpoint.split_once('?') {
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && (k == "source_mode" || k == "mode")
            {
                let lower = v.trim().to_ascii_lowercase();
                if lower == "audio" {
                    return "audio".to_string();
                }
                if lower == "omni" || lower == "video" {
                    return "omni".to_string();
                }
            }
        }
    }
    "omni".to_string()
}

fn extract_response_id(val: &Value) -> Option<String> {
    val.get("response_id")
        .and_then(Value::as_str)
        .or_else(|| {
            val.get("response")
                .and_then(|r| r.get("id"))
                .and_then(Value::as_str)
        })
        .map(str::to_string)
}

fn build_codec_parts(
    kind: ToolCodecKind,
) -> (deskdive_core::ToolDefinitions, IncrementalToolDecoder) {
    let default_ref = ObservationRef {
        surface_id: 1,
        observation_id: 1,
        transform: ViewportTransform {
            monitor_id: "primary".to_string(),
            virtual_x: 0,
            virtual_y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
        },
        roi: None,
    };
    match kind {
        ToolCodecKind::Json => {
            let c = JsonToolCodec::new();
            (c.definitions(), c.decoder(default_ref))
        }
        ToolCodecKind::Xml => {
            let c = XmlTagCodec::new();
            (c.definitions(), c.decoder(default_ref))
        }
    }
}

fn decoded_proposal_to_json(prop: &crate::tool_codec::DecodedProposal) -> Option<String> {
    let _ = ToolDecodeError::InvalidJson(String::new());
    let val = match &prop.payload {
        crate::tool_codec::DecodedPayload::Action(a) => json!({ "action": action_to_tool_json(a) }),
        crate::tool_codec::DecodedPayload::Sequence(s) => {
            let steps: Vec<Value> = s.steps.iter().map(action_to_tool_json).collect();
            if s.foreground_pin {
                json!({ "workflow": { "steps": steps, "checkpoints": s.checkpoints } })
            } else {
                json!({ "update": { "block": { "steps": steps, "timing": s.timing } } })
            }
        }
        crate::tool_codec::DecodedPayload::Semantic(s) => {
            json!({ "update": { "semantic_action": s } })
        }
        crate::tool_codec::DecodedPayload::Observe(q) => json!({
            "monitor_id": q.monitor_id,
            "include_image": q.include_image,
            "task_reference": q.task_reference,
            "roi": q.roi,
            "max_size": q.max_size,
        }),
    };
    Some(val.to_string())
}

fn target_to_tool_json(t: &Target) -> Value {
    match t {
        Target::Point(p) => json!([p.x, p.y]),
        Target::Node(n) => json!({ "node_id": n }),
        Target::Query(q) => json!({ "query": q }),
    }
}

fn action_to_tool_json(action: &Action) -> Value {
    match action {
        Action::Move { target } => json!({ "kind": "move", "target": target_to_tool_json(target) }),
        Action::Click {
            target,
            button,
            count,
        } => {
            let btn = match button {
                MouseButton::Left => "left",
                MouseButton::Right => "right",
                MouseButton::Middle => "middle",
            };
            json!({ "kind": "click", "target": target_to_tool_json(target), "button": btn, "count": count })
        }
        Action::Drag { from, to } => {
            json!({ "kind": "drag", "from": target_to_tool_json(from), "to": target_to_tool_json(to) })
        }
        Action::Scroll { target, delta } => {
            json!({ "kind": "scroll", "target": target_to_tool_json(target), "delta": delta })
        }
        Action::Text { value } => json!({ "kind": "text", "value": value }),
        Action::Key { chord } => json!({ "kind": "key", "chord": chord }),
        Action::Release => json!({ "kind": "release" }),
        Action::ReleaseAll => json!({ "kind": "release_all" }),
        Action::Wait { duration } => {
            json!({ "kind": "wait", "duration_ms": duration.as_millis() as u64 })
        }
        Action::Inspect { target } => {
            json!({ "kind": "inspect", "target": target.as_ref().map(target_to_tool_json) })
        }
        other => serde_json::to_value(other).unwrap_or_else(|_| json!({})),
    }
}
