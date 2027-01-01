use clap::{Args, Parser, Subcommand, ValueEnum};
use deskdive_adapters::{HostKind, LogOutputFormat};
use deskdive_core::ExecutionMode;
use std::path::PathBuf;

/// DeskDive native real-time desktop control CLI.
#[derive(Clone, Debug, Parser)]
#[command(
    name = "deskdive",
    version,
    about = "Native Rust real-time desktop control agent"
)]
pub struct Cli {
    /// Emit machine-readable JSON on stdout instead of human-readable text.
    #[arg(long, global = true)]
    pub json: bool,

    /// Tracing filter specification (e.g. `deskdive::telemetry=info`).
    #[arg(long, global = true, value_name = "SPEC")]
    pub log: Option<String>,

    /// Structured log format written to stderr or `--log-file`.
    #[arg(long, global = true, value_enum, default_value_t = LogFormatArg::Text)]
    pub log_format: LogFormatArg,

    /// Rolling log output file path (never writes logs to stdout).
    #[arg(long, global = true, value_name = "PATH")]
    pub log_file: Option<PathBuf>,

    /// Preferred operator/UI locale tag (e.g. `en-US`, `zh-CN`).
    #[arg(long, global = true)]
    pub locale: Option<String>,

    /// Path to `deskdive.toml` (`version = 3`).
    #[arg(long, global = true, value_name = "TOML")]
    pub config: Option<PathBuf>,

    /// Enable status HUD when running in a graphical session.
    #[arg(long, global = true)]
    pub hud: bool,

    /// Override HUD screen anchor (`top-right`, `top-left`, `bottom-right`, `bottom-left`).
    #[arg(long, global = true)]
    pub hud_anchor: Option<String>,

    /// Override HUD visual style (`pill`, `compact`, `minimal`).
    #[arg(long, global = true)]
    pub hud_style: Option<String>,

    /// Override target monitor ID for HUD & initial capture.
    #[arg(long, global = true)]
    pub hud_monitor: Option<String>,

    /// Override HUD scale factor.
    #[arg(long, global = true)]
    pub hud_scale: Option<f64>,

    /// Override HUD vertical top offset in logical pixels.
    #[arg(long, global = true)]
    pub hud_top_offset: Option<i32>,

    /// Override HUD skin theme name.
    #[arg(long, global = true)]
    pub skin: Option<String>,

    /// Explicit Linux desktop display session backend (`wayland` or `x11`).
    #[arg(long, global = true, value_enum)]
    pub session: Option<SessionBackendArg>,

    /// Clear any persisted `--session` backend preference before starting.
    #[arg(long, global = true)]
    pub forget_session: bool,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum LogFormatArg {
    Text,
    Jsonl,
}

impl From<LogFormatArg> for LogOutputFormat {
    fn from(value: LogFormatArg) -> Self {
        match value {
            LogFormatArg::Text => Self::Text,
            LogFormatArg::Jsonl => Self::Jsonl,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SessionBackendArg {
    Wayland,
    X11,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum TaskKindArg {
    Run,
    Plan,
    Guide,
}

impl From<TaskKindArg> for ExecutionMode {
    fn from(value: TaskKindArg) -> Self {
        match value {
            TaskKindArg::Run => Self::Run,
            TaskKindArg::Plan => Self::Plan,
            TaskKindArg::Guide => Self::Guide,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum CodecArg {
    #[default]
    Json,
    Xml,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum HostArg {
    #[value(alias = "claude")]
    ClaudeCode,
    Codex,
    GeminiCli,
    #[value(name = "opencode", alias = "open-code")]
    OpenCode,
    Cursor,
    #[value(alias = "agy")]
    Antigravity,
    #[value(name = "github-copilot", alias = "copilot")]
    GithubCopilot,
}

impl From<HostArg> for HostKind {
    fn from(value: HostArg) -> Self {
        match value {
            HostArg::ClaudeCode => Self::ClaudeCode,
            HostArg::Codex => Self::Codex,
            HostArg::GeminiCli => Self::GeminiCli,
            HostArg::OpenCode => Self::OpenCode,
            HostArg::Cursor => Self::Cursor,
            HostArg::Antigravity => Self::Antigravity,
            HostArg::GithubCopilot => Self::GithubCopilot,
        }
    }
}

#[derive(Clone, Debug, Subcommand)]
pub enum Commands {
    /// Run a desktop control task against configured model routes.
    Run(RunArgs),
    /// Plan a desktop task without injecting synthetic input.
    Plan(TaskArgs),
    /// Render guidance overlays without injecting synthetic input.
    Guide(TaskArgs),
    /// Launch an installed coding CLI directly with inherited stdio and Stdio MCP attachment.
    Agent(AgentArgs),
    /// Serve the six DeskDive desktop tools over Stdio MCP (`rmcp`).
    Mcp(McpArgs),
    /// Register DeskDive Stdio MCP with a coding agent host.
    Connect(ConnectArgs),
    /// Remove DeskDive Stdio MCP registration from a coding agent host.
    Disconnect(ConnectArgs),
    /// Stop an active DeskDive session over local IPC and release held inputs.
    Stop,
    /// Locally rearm a paused DeskDive session over local IPC.
    Resume,
    /// Check configuration, credentials, display, audio, accessibility, and system ffmpeg.
    Doctor(DoctorArgs),
    /// Run a local capture, overlay, and input-release self-check.
    SelfCheck,
    /// Record desktop frames to MP4 using system `ffmpeg` (`ffmpeg-sidecar`).
    Record(RecordArgs),
}

#[derive(Clone, Debug, Args)]
pub struct AgentArgs {
    /// Installed coding agent CLI executable name or path.
    pub cli: String,

    /// Verbatim arguments forwarded to the launched CLI.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<String>,
}

#[derive(Clone, Debug, Args)]
pub struct McpArgs {
    /// Attach only to an active foreground Agent Shell / local Owner session.
    #[arg(long, conflicts_with = "print_config")]
    pub attach_only: bool,

    /// Print ready-to-paste Stdio MCP JSON configuration and exit.
    #[arg(long)]
    pub print_config: bool,

    /// Optional JSON file supplying an initial `Observation` fixture for headless MCP sessions.
    #[arg(long, value_name = "JSON_PATH")]
    pub observation_json: Option<PathBuf>,
}

#[derive(Clone, Debug, Args)]
pub struct ConnectArgs {
    /// Target host (`claude-code`, `codex`, `gemini-cli`, `opencode`, `cursor`, `antigravity`, `github-copilot`).
    #[arg(value_enum)]
    pub host: HostArg,

    /// Override the host's default MCP configuration file path.
    #[arg(long, value_name = "PATH")]
    pub host_config: Option<PathBuf>,
}

#[derive(Clone, Debug, Args)]
pub struct DoctorArgs {
    /// Probe configured provider endpoints & credentials (never prints secret values).
    #[arg(long)]
    pub auth: bool,
}

#[derive(Clone, Debug, Args)]
pub struct RecordArgs {
    /// Output MP4 file path (defaults to `./deskdive-recording-<timestamp>.mp4`).
    #[arg(long, short = 'o', value_name = "MP4_PATH")]
    pub output: Option<PathBuf>,

    /// Recording duration in seconds before clean finalization.
    #[arg(long, default_value_t = 3)]
    pub duration_secs: u64,

    /// Target capture frame rate.
    #[arg(long, default_value_t = 15)]
    pub fps: u32,

    /// Optional JSON file supplying an `Observation` fixture for headless recording verification.
    #[arg(long, value_name = "JSON_PATH")]
    pub observation_json: Option<PathBuf>,
}

#[derive(Clone, Debug, Args)]
pub struct RunArgs {
    /// Override execution mode (`run`, `plan`, or `guide`).
    #[arg(long, value_enum)]
    pub task_kind: Option<TaskKindArg>,

    /// Enable developer diagnostics and local dev session defaults.
    #[arg(long)]
    pub dev: bool,

    #[command(flatten)]
    pub task: TaskArgs,
}

#[derive(Clone, Debug, Args)]
pub struct TaskArgs {
    /// Task instruction / prompt text.
    #[arg(long, short = 't')]
    pub task: Option<String>,

    /// Positional task instruction / prompt text.
    #[arg(value_name = "PROMPT")]
    pub prompt: Option<String>,

    /// Tool grammar codec (`json` or `xml`).
    #[arg(long, value_enum)]
    pub codec: Option<CodecArg>,

    /// Maximum HTTP turn iterations before stopping.
    #[arg(long)]
    pub max_turns: Option<usize>,

    /// Optional JSON file supplying an initial `Observation` fixture (for headless / ROI runs).
    #[arg(long, value_name = "JSON_PATH")]
    pub observation_json: Option<PathBuf>,
}
