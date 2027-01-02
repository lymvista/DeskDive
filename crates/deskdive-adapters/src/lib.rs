//! External model protocols, `ToolCodec`, concrete `Memory`, Stdio MCP,
//! IPC, layered `version = 3` configuration, secret resolution, and recording.

mod action_wire;
pub mod config;
pub mod connect;
pub mod duplex_session;
mod hold;
pub mod ipc;
pub mod mcp;
pub mod memory;
mod observation;
mod owner_flow;
pub mod recorder;
pub mod secrets;
pub mod telemetry;
pub mod tool_codec;
pub mod turn_client;

pub use config::{
    BoundariesConfig, CONFIG_SCHEMA_VERSION, ConfigError, ControlConfig, DeskdiveConfig,
    ProviderConfig, ProviderKind, ResolvedConfig, ResolvedProvider, RouteTarget, RoutingConfig,
    ToolCodecKind, TopologyKind, UiConfig, append_query_params, default_config_path, load_config,
    load_config_from_str, resolve_config,
};
pub use connect::{
    ConnectOutcome, HostKind, connect_host, disconnect_host, resolve_host_config_path,
};
pub use deskdive_core::{DuplexSession, ToolCodec, TurnClient};
pub use duplex_session::{
    DuplexSessionConfig, GeminiLiveAdapter, LocalDuplexBinaryAdapter, MiniCpmORealtimeAdapter,
    OpenAiRealtimeAdapter, QwenOmniRealtimeAdapter,
};
pub use hold::HoldExpiry;
pub use ipc::{
    IpcCommand, IpcReply, IpcStopListener, default_ipc_endpoint, send_ipc_command,
    start_ipc_control_listener, start_ipc_stop_listener,
};
pub use mcp::{
    DeskDiveMcpServer, HaltAudioCallback, McpRuntimeContext, OverlayCallback, OverlayRenderReceipt,
    overlay_receipt_to_outcome, print_mcp_config_json, serve_stdio_mcp,
};
pub use memory::{
    ColdTier, HotAudioChunk, HotRawFrame, HotTier, Memory, MemoryError, SemanticDiffRecord,
    WarmKeyframe, WarmTier, append_durable_memory, load_durable_memory, save_durable_memory,
    sha256_bytes, sha256_hex,
};
pub use observation::{Desktop, capture_for_owner};
pub use owner_flow::{ExecStep, OwnerFlow};
pub use recorder::{DesktopRecorder, FfmpegProbe, RecordResult, probe_system_ffmpeg};
pub use secrets::{ResolvedSecret, SecretError, SecretResolver, SecretSource, redact_secrets};
pub use telemetry::{
    EffectEvent, LogOutputFormat, ModelActivityEvent, ObservationEvent, SessionHeaderEvent,
    TELEMETRY_TARGET, WorkerGuard, create_log_writer, emit_effect, emit_model_activity,
    emit_observation, emit_session_header, telemetry_enabled,
};
pub use tool_codec::{
    CodecGrammar, CoordinateUnit, DecodedOutput, DecodedPayload, DecodedProposal,
    IncrementalToolDecoder, JsonToolCodec, ObserveQuery, ToolDecodeError, XmlTagCodec,
    encode_base64, normalize_point, to_virtual_pixels,
};
pub use turn_client::{
    ChatCompletionsAdapter, ChatCompletionsConfig, GenaiAdapter, GenaiConfig, GenaiProviderKind,
    ProviderAuthProbe, TurnEventStream, TurnStream, normalize_chat_completions_url,
    normalize_trailing_slash, probe_provider_auth, transcribe_pcm16_wav,
};
