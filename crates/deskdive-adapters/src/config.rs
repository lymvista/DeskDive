use crate::secrets::{ResolvedSecret, SecretError, SecretResolver};
use deskdive_core::{
    DuplexRoute, ExecutionMode, NativeRoutes, NormalizedRect, SpeechRoute, Topology, TurnRoute,
    UserBoundaries, VisionCap,
};
use directories::BaseDirs;
use figment::Figment;
use figment::providers::{Env, Format, Toml};
use figment::value::Value as FigmentValue;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const CONFIG_SCHEMA_VERSION: u32 = 3;

/// Supported provider wire kinds in `deskdive.toml` (`version = 3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    #[serde(rename = "minicpm-o-realtime", alias = "map-realtime")]
    MiniCpmORealtime,
    #[serde(rename = "openai-realtime")]
    OpenAiRealtime,
    GeminiLive,
    #[serde(alias = "dashscope-realtime")]
    QwenOmniRealtime,
    LocalDuplex,
    #[serde(rename = "openai-compat")]
    OpenAiCompat,
    Anthropic,
    Gemini,
    #[serde(rename = "openai-responses")]
    OpenAiResponses,
}

/// Explicit tool grammar codec override in `[providers.<name>]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolCodecKind {
    Json,
    Xml,
}

impl ProviderKind {
    pub fn is_duplex(self) -> bool {
        matches!(
            self,
            Self::MiniCpmORealtime
                | Self::OpenAiRealtime
                | Self::GeminiLive
                | Self::QwenOmniRealtime
                | Self::LocalDuplex
        )
    }

    pub fn is_turn(self) -> bool {
        !self.is_duplex()
    }

    pub fn default_endpoint(self) -> Option<&'static str> {
        match self {
            Self::OpenAiCompat => Some("https://api.openai.com/v1"),
            Self::Anthropic => Some("https://api.anthropic.com/v1/"),
            Self::Gemini => Some("https://generativelanguage.googleapis.com/v1beta/"),
            Self::OpenAiResponses => Some("https://api.openai.com/v1/"),
            _ => None,
        }
    }
}

/// Supported session topologies in `[routing]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TopologyKind {
    FullDuplex,
    BrainOnly,
    Split,
    Hybrid,
}

/// Provider configuration entry `[providers.<name>]`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    pub kind: ProviderKind,
    #[serde(default)]
    pub endpoint: Option<String>,
    pub model: String,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub extra_body: Option<serde_json::Value>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub query_params: BTreeMap<String, String>,
    #[serde(default)]
    pub subprotocol: Option<String>,
    #[serde(default)]
    pub tool_codec: Option<ToolCodecKind>,
    #[serde(default)]
    pub audio_in_hz: Option<u32>,
    #[serde(default)]
    pub audio_out_hz: Option<u32>,
    #[serde(default)]
    pub vision_cap: Option<VisionCap>,
}

/// Reference to a named provider under `[routing]`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteTarget {
    pub provider: String,
}

/// `[routing]` configuration selecting topology and model routes.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingConfig {
    pub topology: TopologyKind,
    #[serde(default)]
    pub duplex: Option<RouteTarget>,
    #[serde(default)]
    pub brain: Option<RouteTarget>,
    #[serde(default)]
    pub actor: Option<RouteTarget>,
    #[serde(default)]
    pub decider: Option<RouteTarget>,
    #[serde(default)]
    pub speech: Option<RouteTarget>,
}

/// `[control]` configuration governing execution mode, timeouts, and context budgets.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlConfig {
    #[serde(default = "default_task_kind")]
    pub task_kind: ExecutionMode,
    #[serde(default = "default_model_timeout_secs")]
    pub model_timeout_secs: u64,
    #[serde(default = "default_context_fold_trigger")]
    pub context_fold_trigger: usize,
    #[serde(default = "default_context_retain_tail")]
    pub context_retain_tail: usize,
    #[serde(default)]
    pub image_fold_trigger: Option<usize>,
    #[serde(default = "default_image_keep_recent")]
    pub image_keep_recent: usize,
    #[serde(default = "default_decode_error_limit")]
    pub decode_error_limit: usize,
}

impl Default for ControlConfig {
    fn default() -> Self {
        Self {
            task_kind: default_task_kind(),
            model_timeout_secs: default_model_timeout_secs(),
            context_fold_trigger: default_context_fold_trigger(),
            context_retain_tail: default_context_retain_tail(),
            image_fold_trigger: None,
            image_keep_recent: default_image_keep_recent(),
            decode_error_limit: default_decode_error_limit(),
        }
    }
}

fn default_task_kind() -> ExecutionMode {
    ExecutionMode::Run
}

fn default_model_timeout_secs() -> u64 {
    60
}

fn default_context_fold_trigger() -> usize {
    26
}

fn default_context_retain_tail() -> usize {
    12
}

fn default_image_fold_trigger() -> usize {
    6
}

fn default_image_keep_recent() -> usize {
    2
}

fn default_decode_error_limit() -> usize {
    4
}

/// `[boundaries]` explicit user boundary table (defaults to empty).
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundariesConfig {
    #[serde(default)]
    pub private_apps: Vec<String>,
    #[serde(default)]
    pub blocked_apps: Vec<String>,
    #[serde(default)]
    pub blocked_regions: Vec<NormalizedRect>,
}

/// `[ui]` HUD preferences.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiConfig {
    #[serde(default = "default_hud_style")]
    pub hud_style: String,
    #[serde(default = "default_hud_anchor")]
    pub hud_anchor: String,
    #[serde(default = "default_hud_scale")]
    pub hud_scale: f64,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            hud_style: default_hud_style(),
            hud_anchor: default_hud_anchor(),
            hud_scale: default_hud_scale(),
        }
    }
}

fn default_hud_style() -> String {
    "pill".to_string()
}

fn default_hud_anchor() -> String {
    "top-right".to_string()
}

fn default_hud_scale() -> f64 {
    1.0
}

/// Clean `version = 3` DeskDive configuration.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeskdiveConfig {
    pub version: u32,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
    pub routing: RoutingConfig,
    #[serde(default)]
    pub control: ControlConfig,
    #[serde(default)]
    pub boundaries: BoundariesConfig,
    #[serde(default)]
    pub ui: UiConfig,
}

/// Resolved provider entry including endpoint, optional API key, and declarative protocol overrides.
#[derive(Clone)]
pub struct ResolvedProvider {
    pub name: String,
    pub kind: ProviderKind,
    pub endpoint: String,
    pub model: String,
    pub api_key: Option<ResolvedSecret>,
    pub extra_body: Option<serde_json::Value>,
    pub headers: BTreeMap<String, String>,
    pub query_params: BTreeMap<String, String>,
    pub subprotocol: Option<String>,
    pub tool_codec: Option<ToolCodecKind>,
    pub audio_in_hz: Option<u32>,
    pub audio_out_hz: Option<u32>,
    pub vision_cap: Option<VisionCap>,
}

impl fmt::Debug for ResolvedProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_headers: BTreeMap<&str, &str> = self
            .headers
            .keys()
            .map(|k| (k.as_str(), "[REDACTED]"))
            .collect();
        f.debug_struct("ResolvedProvider")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("api_key", &self.api_key)
            .field("extra_body", &self.extra_body)
            .field("headers", &redacted_headers)
            .field("query_params", &self.query_params)
            .field("subprotocol", &self.subprotocol)
            .field("tool_codec", &self.tool_codec)
            .field("audio_in_hz", &self.audio_in_hz)
            .field("audio_out_hz", &self.audio_out_hz)
            .field("vision_cap", &self.vision_cap)
            .finish()
    }
}

/// Appends or merges declarative query parameters cleanly onto an HTTP or WebSocket URL.
pub fn append_query_params(base_url: &str, params: &BTreeMap<String, String>) -> String {
    if params.is_empty() {
        return base_url.to_string();
    }
    let (without_frag, frag) = match base_url.split_once('#') {
        Some((before, f)) => (before, Some(f)),
        None => (base_url, None),
    };
    let (path_part, existing_query) = match without_frag.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (without_frag, None),
    };

    let mut pairs: Vec<(String, String)> = Vec::new();
    if let Some(q) = existing_query {
        for raw_pair in q.split('&').filter(|s| !s.is_empty()) {
            let (k, v) = raw_pair.split_once('=').unwrap_or((raw_pair, ""));
            if !params.contains_key(k) {
                pairs.push((k.to_string(), v.to_string()));
            }
        }
    }
    for (k, v) in params {
        pairs.push((percent_encode_component(k), percent_encode_component(v)));
    }

    let query_str = pairs
        .into_iter()
        .map(|(k, v)| if v.is_empty() { k } else { format!("{k}={v}") })
        .collect::<Vec<_>>()
        .join("&");

    let mut out = if query_str.is_empty() {
        path_part.to_string()
    } else {
        format!("{path_part}?{query_str}")
    };
    if let Some(f) = frag {
        out.push('#');
        out.push_str(f);
    }
    out
}

const COMPONENT_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn percent_encode_component(input: &str) -> String {
    utf8_percent_encode(input, COMPONENT_ENCODE_SET).to_string()
}

/// Resolved runtime configuration ready for `Owner`, `TurnClient`, and CLI consumers.
#[derive(Clone, Debug)]
pub struct ResolvedConfig {
    pub version: u32,
    pub routes: NativeRoutes,
    pub providers: BTreeMap<String, ResolvedProvider>,
    pub task_kind: ExecutionMode,
    pub model_timeout_secs: u64,
    pub context_fold_trigger: usize,
    pub context_retain_tail: usize,
    pub image_fold_trigger: usize,
    pub image_keep_recent: usize,
    pub decode_error_limit: usize,
    pub boundaries: UserBoundaries,
    pub hud_style: String,
    pub hud_anchor: String,
    pub hud_scale: f64,
    pub source_path: Option<PathBuf>,
}

/// Errors emitted while loading or validating `deskdive.toml`.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("configuration file not found: {0}")]
    FileNotFound(PathBuf),
    #[error("no configuration file found at `{0}` and no explicit --config given")]
    MissingDefaultConfig(PathBuf),
    #[error(
        "unsupported config `version = {found:?}`; DeskDive requires `version = 3` (migrate `[privacy]` -> `[boundaries]`, remove `[routing].verify` and `[shells.*].route = \"relay\"`)"
    )]
    UnsupportedVersion { found: Option<i128> },
    #[error("retired configuration key `{key}` is not supported in `version = 3`: {guidance}")]
    RetiredKey { key: String, guidance: String },
    #[error("configuration parse error: {0}")]
    Parse(String),
    #[error("invalid routing configuration: {0}")]
    InvalidRouting(String),
    #[error("invalid provider `{provider}`: {reason}")]
    InvalidProvider { provider: String, reason: String },
    #[error("invalid control configuration: {0}")]
    InvalidControl(String),
    #[error("invalid ui configuration: {0}")]
    InvalidUi(String),
    #[error(transparent)]
    Secret(#[from] SecretError),
}

/// Default config path `<config_dir>/deskdive/deskdive.toml`.
pub fn default_config_path() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("deskdive").join("deskdive.toml");
    }
    BaseDirs::new()
        .map(|dirs| dirs.config_dir().join("deskdive").join("deskdive.toml"))
        .unwrap_or_else(|| PathBuf::from("deskdive.toml"))
}

const IGNORED_RUNTIME_ENV_KEYS: &[&str] = &[
    "ENV_FILE",
    "IPC_SOCKET",
    "CONFIG",
    "MCP_ATTACH",
    "MCP_COMMAND",
    "MCP_ARGS",
    "SESSION",
    "VERIFY_DIR",
    "WORLD_AUDIO_SOURCE",
    // Read by `scripts/install.sh` and `scripts/install.ps1`; an exported one stays in the shell.
    "VERSION",
    "INSTALL_DIR",
    "BASE_URL",
    "NO_BUILD",
];

/// Loads layered `version = 3` configuration from TOML + `DESKDIVE_` environment variables.
pub fn load_config(
    explicit_path: Option<&Path>,
) -> Result<(DeskdiveConfig, Option<PathBuf>), ConfigError> {
    let resolved_path = match explicit_path {
        Some(p) => {
            if !p.is_file() {
                return Err(ConfigError::FileNotFound(p.to_path_buf()));
            }
            Some(p.to_path_buf())
        }
        None => {
            let def = default_config_path();
            if def.is_file() {
                Some(def)
            } else {
                return Err(ConfigError::MissingDefaultConfig(def));
            }
        }
    };

    let mut figment = Figment::new();
    if let Some(path) = &resolved_path {
        figment = figment.merge(Toml::file(path));
    }
    figment = figment.merge(
        Env::prefixed("DESKDIVE_")
            .ignore(IGNORED_RUNTIME_ENV_KEYS)
            .split("__"),
    );

    let cfg = finalize_config(figment)?;
    Ok((cfg, resolved_path))
}

/// Parses and validates an in-memory TOML string (useful for black-box callers or tests).
pub fn load_config_from_str(toml_str: &str) -> Result<DeskdiveConfig, ConfigError> {
    let figment = Figment::new().merge(Toml::string(toml_str)).merge(
        Env::prefixed("DESKDIVE_")
            .ignore(IGNORED_RUNTIME_ENV_KEYS)
            .split("__"),
    );
    finalize_config(figment)
}

fn finalize_config(figment: Figment) -> Result<DeskdiveConfig, ConfigError> {
    let raw_val: FigmentValue = figment
        .extract()
        .map_err(|e| ConfigError::Parse(e.to_string()))?;

    validate_version_and_retired_keys(&raw_val)?;

    let cfg: DeskdiveConfig = raw_val
        .deserialize()
        .map_err(|e| ConfigError::Parse(e.to_string()))?;

    if cfg.version != CONFIG_SCHEMA_VERSION {
        return Err(ConfigError::UnsupportedVersion {
            found: Some(i128::from(cfg.version)),
        });
    }
    Ok(cfg)
}

fn validate_version_and_retired_keys(raw: &FigmentValue) -> Result<(), ConfigError> {
    let Some(root) = raw.as_dict() else {
        return Err(ConfigError::Parse(
            "config root must be a TOML table".to_string(),
        ));
    };

    // Check retired keys first or version? Check version first if present and != 3,
    // AND check retired keys even if version == 3 so every retired key triggers its specific diagnostic.
    match root.get("version").and_then(|v| v.to_i128()) {
        Some(v) if v == i128::from(CONFIG_SCHEMA_VERSION) => {}
        other => return Err(ConfigError::UnsupportedVersion { found: other }),
    }

    if root.contains_key("privacy") {
        return Err(ConfigError::RetiredKey {
            key: "[privacy]".to_string(),
            guidance: "replace `[privacy]` with explicit `[boundaries]` (`private_apps`, `blocked_apps`, `blocked_regions`) in `version = 3`".to_string(),
        });
    }

    if contains_key_recursive(raw, "protect_password_managers") {
        return Err(ConfigError::RetiredKey {
            key: "protect_password_managers".to_string(),
            guidance: "automatic password-manager lockouts are retired in `version = 3`; list explicit app IDs in `[boundaries].private_apps` / `blocked_apps` if desired".to_string(),
        });
    }

    if let Some(routing) = root.get("routing").and_then(|v| v.as_dict())
        && routing.contains_key("verify")
    {
        return Err(ConfigError::RetiredKey {
            key: "[routing].verify".to_string(),
            guidance: "the fifth `Verify` model role is retired in `version = 3`; remove `[routing].verify`".to_string(),
        });
    }

    if let Some(shells) = root.get("shells").and_then(|v| v.as_dict()) {
        for (shell_name, shell_val) in shells {
            if let Some(shell_dict) = shell_val.as_dict()
                && shell_dict
                    .get("route")
                    .and_then(|v| v.as_str())
                    .is_some_and(|r| r.eq_ignore_ascii_case("relay"))
            {
                return Err(ConfigError::RetiredKey {
                    key: format!("[shells.{shell_name}].route = \"relay\""),
                    guidance: "loopback HTTP relay (`relay`) is retired in `version = 3`; launch CLIs directly via `deskdive agent <cli>` + Stdio MCP".to_string(),
                });
            }
        }
    }

    Ok(())
}

fn contains_key_recursive(val: &FigmentValue, target: &str) -> bool {
    match val {
        FigmentValue::Dict(_, dict) => {
            if dict.contains_key(target) {
                return true;
            }
            dict.values().any(|v| contains_key_recursive(v, target))
        }
        FigmentValue::Array(_, arr) => arr.iter().any(|v| contains_key_recursive(v, target)),
        _ => false,
    }
}

/// Validates topology rules, resolves provider endpoints & credentials, and returns [`ResolvedConfig`].
pub fn resolve_config(
    cfg: &DeskdiveConfig,
    source_path: Option<PathBuf>,
    secrets: &SecretResolver,
) -> Result<ResolvedConfig, ConfigError> {
    if cfg.version != CONFIG_SCHEMA_VERSION {
        return Err(ConfigError::UnsupportedVersion {
            found: Some(i128::from(cfg.version)),
        });
    }
    if cfg.control.model_timeout_secs == 0 {
        return Err(ConfigError::InvalidControl(
            "control.model_timeout_secs must be > 0".to_string(),
        ));
    }
    if cfg.control.context_fold_trigger < 3 {
        return Err(ConfigError::InvalidControl(
            "control.context_fold_trigger must be >= 3".to_string(),
        ));
    }
    if cfg.control.context_retain_tail < 2
        || cfg.control.context_retain_tail >= cfg.control.context_fold_trigger
    {
        return Err(ConfigError::InvalidControl(
            "control.context_retain_tail must be >= 2 and < context_fold_trigger".to_string(),
        ));
    }
    if cfg.control.image_keep_recent == 0 {
        return Err(ConfigError::InvalidControl(
            "control.image_keep_recent must be >= 1".to_string(),
        ));
    }
    let image_fold_trigger = cfg
        .control
        .image_fold_trigger
        .unwrap_or_else(|| default_image_fold_trigger().max(cfg.control.image_keep_recent));
    if image_fold_trigger < cfg.control.image_keep_recent {
        return Err(ConfigError::InvalidControl(
            "control.image_fold_trigger must be >= image_keep_recent".to_string(),
        ));
    }
    if cfg.control.decode_error_limit == 0 {
        return Err(ConfigError::InvalidControl(
            "control.decode_error_limit must be >= 1".to_string(),
        ));
    }
    if !cfg.ui.hud_scale.is_finite() || cfg.ui.hud_scale <= 0.0 {
        return Err(ConfigError::InvalidUi(
            "ui.hud_scale must be finite and > 0".to_string(),
        ));
    }

    let mut resolved_providers = BTreeMap::new();
    for (name, p) in &cfg.providers {
        if p.model.trim().is_empty() {
            return Err(ConfigError::InvalidProvider {
                provider: name.clone(),
                reason: "model cannot be empty".to_string(),
            });
        }
        let endpoint = p
            .endpoint
            .clone()
            .or_else(|| p.kind.default_endpoint().map(str::to_string))
            .ok_or_else(|| ConfigError::InvalidProvider {
                provider: name.clone(),
                reason: "endpoint is required for this provider kind".to_string(),
            })?;
        let api_key = match &p.api_key_env {
            Some(env_name) => Some(secrets.resolve_required(env_name)?),
            None => None,
        };
        if p.audio_in_hz == Some(0) {
            return Err(ConfigError::InvalidProvider {
                provider: name.clone(),
                reason: "audio_in_hz must be > 0".to_string(),
            });
        }
        if p.audio_out_hz == Some(0) {
            return Err(ConfigError::InvalidProvider {
                provider: name.clone(),
                reason: "audio_out_hz must be > 0".to_string(),
            });
        }
        if matches!(
            p.vision_cap,
            Some(VisionCap::Fps(0)) | Some(VisionCap::MaxBytes(0))
        ) {
            return Err(ConfigError::InvalidProvider {
                provider: name.clone(),
                reason: "vision_cap fps/max_bytes must be > 0".to_string(),
            });
        }
        if p.subprotocol
            .as_deref()
            .is_some_and(|s| s.trim().is_empty())
        {
            return Err(ConfigError::InvalidProvider {
                provider: name.clone(),
                reason: "subprotocol cannot be empty when specified".to_string(),
            });
        }
        resolved_providers.insert(
            name.clone(),
            ResolvedProvider {
                name: name.clone(),
                kind: p.kind,
                endpoint,
                model: p.model.clone(),
                api_key,
                extra_body: p.extra_body.clone(),
                headers: p.headers.clone(),
                query_params: p.query_params.clone(),
                subprotocol: p.subprotocol.clone(),
                tool_codec: p.tool_codec,
                audio_in_hz: p.audio_in_hz,
                audio_out_hz: p.audio_out_hz,
                vision_cap: p.vision_cap,
            },
        );
    }

    let lookup_turn = |target: &RouteTarget, role: &str| -> Result<TurnRoute, ConfigError> {
        let p = resolved_providers.get(&target.provider).ok_or_else(|| {
            ConfigError::InvalidRouting(format!(
                "unknown provider `{}` for `{role}`",
                target.provider
            ))
        })?;
        if !p.kind.is_turn() {
            return Err(ConfigError::InvalidRouting(format!(
                "provider `{}` for `{role}` must be a turn-based HTTP provider, not duplex",
                target.provider
            )));
        }
        Ok(TurnRoute {
            provider: p.name.clone(),
            model: p.model.clone(),
            endpoint: p.endpoint.clone(),
        })
    };

    let lookup_duplex = |target: &RouteTarget, role: &str| -> Result<DuplexRoute, ConfigError> {
        let p = resolved_providers.get(&target.provider).ok_or_else(|| {
            ConfigError::InvalidRouting(format!(
                "unknown provider `{}` for `{role}`",
                target.provider
            ))
        })?;
        if !p.kind.is_duplex() {
            return Err(ConfigError::InvalidRouting(format!(
                "provider `{}` for `{role}` must be a native full-duplex WS provider",
                target.provider
            )));
        }
        Ok(DuplexRoute {
            provider: p.name.clone(),
            model: p.model.clone(),
            endpoint: p.endpoint.clone(),
        })
    };

    let topology = match cfg.routing.topology {
        TopologyKind::FullDuplex => {
            if cfg.routing.speech.is_some() {
                return Err(ConfigError::InvalidRouting(
                    "`routing.speech` is disallowed in `full_duplex` topology".to_string(),
                ));
            }
            if cfg.routing.brain.is_some() || cfg.routing.actor.is_some() {
                return Err(ConfigError::InvalidRouting(
                    "`routing.brain` and `routing.actor` are disallowed in `full_duplex` topology"
                        .to_string(),
                ));
            }
            let duplex_ref = cfg.routing.duplex.as_ref().ok_or_else(|| {
                ConfigError::InvalidRouting(
                    "`routing.duplex` is required for `full_duplex` topology".to_string(),
                )
            })?;
            Topology::FullDuplex {
                duplex: lookup_duplex(duplex_ref, "duplex")?,
            }
        }
        TopologyKind::BrainOnly => {
            if cfg.routing.duplex.is_some() || cfg.routing.actor.is_some() {
                return Err(ConfigError::InvalidRouting(
                    "`routing.duplex` and `routing.actor` are disallowed in `brain_only` topology"
                        .to_string(),
                ));
            }
            let brain_ref = cfg.routing.brain.as_ref().ok_or_else(|| {
                ConfigError::InvalidRouting(
                    "`routing.brain` is required for `brain_only` topology".to_string(),
                )
            })?;
            Topology::BrainOnly {
                brain: lookup_turn(brain_ref, "brain")?,
            }
        }
        TopologyKind::Split => {
            if cfg.routing.duplex.is_some() {
                return Err(ConfigError::InvalidRouting(
                    "`routing.duplex` is disallowed in `split` topology".to_string(),
                ));
            }
            let brain_ref = cfg.routing.brain.as_ref().ok_or_else(|| {
                ConfigError::InvalidRouting(
                    "`routing.brain` is required for `split` topology".to_string(),
                )
            })?;
            let actor_ref = cfg.routing.actor.as_ref().ok_or_else(|| {
                ConfigError::InvalidRouting(
                    "`routing.actor` is required for `split` topology".to_string(),
                )
            })?;
            Topology::Split {
                brain: lookup_turn(brain_ref, "brain")?,
                actor: lookup_turn(actor_ref, "actor")?,
            }
        }
        TopologyKind::Hybrid => {
            if cfg.routing.speech.is_some() {
                return Err(ConfigError::InvalidRouting(
                    "`routing.speech` is disallowed in `hybrid` topology".to_string(),
                ));
            }
            if cfg.routing.actor.is_some() {
                return Err(ConfigError::InvalidRouting(
                    "`routing.actor` is disallowed in `hybrid` topology".to_string(),
                ));
            }
            let duplex_ref = cfg.routing.duplex.as_ref().ok_or_else(|| {
                ConfigError::InvalidRouting(
                    "`routing.duplex` is required for `hybrid` topology".to_string(),
                )
            })?;
            let brain_ref = cfg.routing.brain.as_ref().ok_or_else(|| {
                ConfigError::InvalidRouting(
                    "`routing.brain` is required for `hybrid` topology".to_string(),
                )
            })?;
            Topology::Hybrid {
                duplex: lookup_duplex(duplex_ref, "duplex")?,
                brain: lookup_turn(brain_ref, "brain")?,
            }
        }
    };

    let decider = cfg
        .routing
        .decider
        .as_ref()
        .map(|d| lookup_turn(d, "decider"))
        .transpose()?;

    let speech = match &cfg.routing.speech {
        Some(s) => {
            let t = lookup_turn(s, "speech")?;
            Some(SpeechRoute {
                provider: t.provider,
                model: t.model,
                endpoint: t.endpoint,
            })
        }
        None => None,
    };

    let routes = NativeRoutes {
        topology,
        decider,
        speech,
    };
    routes
        .validate()
        .map_err(|msg| ConfigError::InvalidRouting(msg.to_string()))?;

    let boundaries = UserBoundaries {
        private_apps: cfg.boundaries.private_apps.clone(),
        blocked_apps: cfg.boundaries.blocked_apps.clone(),
        blocked_regions: cfg.boundaries.blocked_regions.clone(),
    };

    Ok(ResolvedConfig {
        version: cfg.version,
        routes,
        providers: resolved_providers,
        task_kind: cfg.control.task_kind,
        model_timeout_secs: cfg.control.model_timeout_secs,
        context_fold_trigger: cfg.control.context_fold_trigger,
        context_retain_tail: cfg.control.context_retain_tail,
        image_fold_trigger,
        image_keep_recent: cfg.control.image_keep_recent,
        decode_error_limit: cfg.control.decode_error_limit,
        boundaries,
        hud_style: cfg.ui.hud_style.clone(),
        hud_anchor: cfg.ui.hud_anchor.clone(),
        hud_scale: cfg.ui.hud_scale,
        source_path,
    })
}
