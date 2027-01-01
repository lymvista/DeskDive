use directories::BaseDirs;
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Source from which a secret was resolved (for diagnostics without exposing values).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretSource {
    ProcessEnv,
    EnvFile,
    OsKeyring,
}

/// Resolved credential wrapper whose `Debug`/`Display` implementations always redact.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedSecret {
    key_name: String,
    value: String,
    source: SecretSource,
}

impl ResolvedSecret {
    pub fn key_name(&self) -> &str {
        &self.key_name
    }

    pub fn source(&self) -> SecretSource {
        self.source
    }

    /// Exposes the raw credential exclusively for outbound auth header construction.
    pub fn expose(&self) -> &str {
        &self.value
    }
}

impl fmt::Debug for ResolvedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedSecret")
            .field("key_name", &self.key_name)
            .field("source", &self.source)
            .field("value", &"[REDACTED]")
            .finish()
    }
}

impl fmt::Display for ResolvedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[REDACTED:{}]", self.key_name)
    }
}

/// Errors returned when resolving an explicit credential requirement.
#[derive(Debug, Error)]
pub enum SecretError {
    #[error("required credential `{0}` not found in process env, env file, or OS keyring")]
    Missing(String),
    #[error("failed to read env file `{path}`: {source}")]
    EnvFileRead {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Resolves credentials in exact precedence:
/// process `env` -> private env file (`$DESKDIVE_ENV_FILE` or `~/.config/deskdive/env`) -> optional OS keyring.
#[derive(Clone, Debug)]
pub struct SecretResolver {
    env_file: Option<PathBuf>,
    allow_keyring: bool,
}

impl Default for SecretResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl SecretResolver {
    pub fn new() -> Self {
        let env_file = std::env::var_os("DESKDIVE_ENV_FILE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(default_env_file_path);
        Self {
            env_file,
            allow_keyring: true,
        }
    }

    pub fn with_env_file(mut self, path: Option<PathBuf>) -> Self {
        self.env_file = path;
        self
    }

    pub fn with_keyring(mut self, allow_keyring: bool) -> Self {
        self.allow_keyring = allow_keyring;
        self
    }

    pub fn env_file_path(&self) -> Option<&Path> {
        self.env_file.as_deref()
    }

    /// Resolves `key_name` if present in any configured tier; returns `Ok(None)` if absent everywhere.
    pub fn resolve_optional(&self, key_name: &str) -> Result<Option<ResolvedSecret>, SecretError> {
        let name = key_name.trim();
        if name.is_empty() {
            return Ok(None);
        }

        // 1. Process environment
        if let Ok(val) = std::env::var(name)
            && !val.trim().is_empty()
        {
            return Ok(Some(ResolvedSecret {
                key_name: name.to_string(),
                value: val,
                source: SecretSource::ProcessEnv,
            }));
        }

        // 2. Private env file ($DESKDIVE_ENV_FILE or ~/.config/deskdive/env)
        if let Some(path) = &self.env_file
            && path.is_file()
        {
            let map = parse_env_file(path)?;
            if let Some(val) = map.get(name)
                && !val.trim().is_empty()
            {
                return Ok(Some(ResolvedSecret {
                    key_name: name.to_string(),
                    value: val.clone(),
                    source: SecretSource::EnvFile,
                }));
            }
        }

        // 3. Optional OS keyring (no cli feature; gracefully returns None when unavailable)
        if self.allow_keyring
            && let Ok(entry) = keyring::v1::Entry::new("deskdive", name)
            && let Ok(val) = entry.get_password()
            && !val.trim().is_empty()
        {
            return Ok(Some(ResolvedSecret {
                key_name: name.to_string(),
                value: val,
                source: SecretSource::OsKeyring,
            }));
        }

        Ok(None)
    }

    /// Resolves `key_name`, returning `SecretError::Missing` if not found anywhere.
    pub fn resolve_required(&self, key_name: &str) -> Result<ResolvedSecret, SecretError> {
        self.resolve_optional(key_name)?
            .ok_or_else(|| SecretError::Missing(key_name.to_string()))
    }
}

/// Scrubs any secret substrings from error/diagnostic text before emission.
pub fn redact_secrets(text: &str, secrets: &[&ResolvedSecret]) -> String {
    let mut out = text.to_string();
    for secret in secrets {
        let raw = secret.expose();
        if !raw.is_empty() {
            out = out.replace(raw, "[REDACTED]");
        }
    }
    out
}

/// Scrubs both [`ResolvedSecret`] credentials and arbitrary header secret strings from text.
pub fn redact_secrets_with_values<'a, I>(
    text: &str,
    secrets: &[&ResolvedSecret],
    extra_values: I,
) -> String
where
    I: IntoIterator<Item = &'a str>,
{
    let mut out = redact_secrets(text, secrets);
    for raw in extra_values {
        if !raw.is_empty() {
            out = out.replace(raw, "[REDACTED]");
        }
    }
    out
}

fn default_env_file_path() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("deskdive").join("env"));
    }
    BaseDirs::new().map(|dirs| dirs.config_dir().join("deskdive").join("env"))
}

fn parse_env_file(path: &Path) -> Result<HashMap<String, String>, SecretError> {
    let raw = fs::read_to_string(path).map_err(|source| SecretError::EnvFileRead {
        path: path.to_path_buf(),
        source,
    })?;
    let mut map = HashMap::new();
    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let stripped = line
            .strip_prefix("export ")
            .map(str::trim_start)
            .unwrap_or(line);
        let Some((k, v)) = stripped.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        let val = unquote_env_value(v.trim());
        map.insert(key.to_string(), val);
    }
    Ok(map)
}

fn unquote_env_value(val: &str) -> String {
    if val.len() >= 2
        && ((val.starts_with('"') && val.ends_with('"'))
            || (val.starts_with('\'') && val.ends_with('\'')))
    {
        return val[1..val.len() - 1].to_string();
    }
    // Strip trailing inline `# comment` when unquoted
    if let Some(idx) = val.find(" #") {
        return val[..idx].trim_end().to_string();
    }
    val.to_string()
}
