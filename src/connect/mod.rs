//! Host-specific DeskDive MCP registration.
pub mod descriptor;
#[cfg(test)]
mod tests;

use serde_json::{Map, Value, json};
use std::{fs, io, io::Write, path::Path};
use toml_edit::{Array, DocumentMut, Item, Table};

/// Codex starts MCP servers without the desktop session's variables, so its
/// entry has to name the ones DeskDive needs. Only names are stored, because
/// some values change at every login.
pub(crate) const CODEX_ENV_VARS: &[&str] = if cfg!(target_os = "linux") {
    &[
        "WAYLAND_DISPLAY",
        "DISPLAY",
        "XAUTHORITY",
        "XDG_RUNTIME_DIR",
        "XDG_SESSION_TYPE",
        "XDG_CURRENT_DESKTOP",
        "HYPRLAND_INSTANCE_SIGNATURE",
        "DBUS_SESSION_BUS_ADDRESS",
        "DESKDIVE_SESSION",
    ]
} else {
    &[]
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum HostKind {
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
    Devin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectOutcome {
    Added,
    Updated,
    AlreadyConnected,
    Removed,
    AlreadyDisconnected,
}

pub fn connect(
    host: HostKind,
    binary_path: &Path,
    config_path_override: Option<&Path>,
) -> io::Result<ConnectOutcome> {
    update(
        host,
        Some(binary_path.to_str().ok_or(io::ErrorKind::InvalidInput)?),
        config_path_override,
    )
}
pub fn disconnect(
    host: HostKind,
    config_path_override: Option<&Path>,
) -> io::Result<ConnectOutcome> {
    update(host, None, config_path_override)
}

/// How Devin can still reach DeskDive through Claude Code's user config.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaudeCodeImport {
    /// `deskdive disconnect claude-code` removes the entry.
    Removable,
    /// That command would leave the entry in place.
    Manual,
}

/// Devin imports Claude Code's user config unless its own
/// `read_config_from.claude` is false.
pub fn devin_claude_code_import() -> Option<ClaudeCodeImport> {
    let read = |path: &Path| -> Option<Value> {
        let raw = fs::read_to_string(path).ok()?;
        let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
        serde_json::from_str(&strip_json_comments(raw)).ok()
    };
    // Devin ignores CLAUDE_CONFIG_DIR and always reads the file under home.
    let claude =
        std::env::home_dir()?.join(descriptor::host_descriptor(HostKind::ClaudeCode).relative_path);
    let config = read(&claude)?;
    let entry = config
        .pointer("/mcpServers/deskdive")
        .filter(|entry| entry.is_object())?;
    let disabled = HostKind::Devin
        .default_path()
        .ok()
        .and_then(|path| read(&path.with_file_name("config.json")))
        .is_some_and(|config| config["read_config_from"]["claude"] == false);
    if disabled {
        return None;
    }
    let ours = is_managed_standard(entry)
        && HostKind::ClaudeCode
            .default_path()
            .is_ok_and(|path| path == claude);
    Some(if ours {
        ClaudeCodeImport::Removable
    } else {
        ClaudeCodeImport::Manual
    })
}

/// Devin accepts `//` and `/* */` comments. Text inside strings is kept.
fn strip_json_comments(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    let (mut in_string, mut escaped) = (false, false);
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            in_string = escaped || c != '"';
            escaped = !escaped && c == '\\';
        } else if c == '/' && chars.peek() == Some(&'/') {
            while chars.next_if(|&c| c != '\n').is_some() {}
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut previous = ' ';
            for c in chars.by_ref() {
                if previous == '*' && c == '/' {
                    break;
                }
                previous = c;
            }
            out.push(' ');
        } else {
            in_string = c == '"';
            out.push(c);
        }
    }
    out
}

fn is_link_metadata(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
        {
            return true;
        }
    }
    meta.is_symlink()
}

fn linked_path_error(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn ensure_unlinked_for_edit(path: &Path) -> io::Result<Option<fs::Permissions>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if is_link_metadata(&meta) {
        return Err(linked_path_error(
            "host config path is a symbolic link; pass --host-config with the target file",
        ));
    }
    if !meta.is_file() {
        return Err(linked_path_error("host config path is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() > 1 {
            return Err(linked_path_error(
                "host config path has multiple hard links; refusing to split the shared file",
            ));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_READ_ATTRIBUTES, GetFileInformationByHandle,
        };

        let file = fs::File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `file` keeps the handle live and `info` is writable for the call.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(linked_path_error(
                "host config path is a symbolic link; pass --host-config with the target file",
            ));
        }
        if info.nNumberOfLinks > 1 {
            return Err(linked_path_error(
                "host config path has multiple hard links; refusing to split the shared file",
            ));
        }
    }
    Ok(Some(meta.permissions()))
}

fn update(host: HostKind, binary: Option<&str>, path: Option<&Path>) -> io::Result<ConnectOutcome> {
    let path = host.config_path(path)?;
    let original = match fs::read_to_string(&path) {
        Ok(s) => Some(s),
        Err(e) if e.kind() == io::ErrorKind::NotFound => match fs::symlink_metadata(&path) {
            Ok(meta) if is_link_metadata(&meta) => {
                return Err(linked_path_error(
                    "host config path is an unresolved link; pass --host-config with the target file",
                ));
            }
            Ok(_) => return Err(e),
            Err(meta_err) if meta_err.kind() == io::ErrorKind::NotFound => None,
            Err(meta_err) => return Err(meta_err),
        },
        Err(e) => {
            if e.kind() != io::ErrorKind::PermissionDenied
                && fs::symlink_metadata(&path).is_ok_and(|meta| is_link_metadata(&meta))
            {
                return Err(linked_path_error(
                    "host config path is an unresolved link; pass --host-config with the target file",
                ));
            }
            return Err(e);
        }
    };
    let next = descriptor::edit(host, original.as_deref(), binary)?;
    let Some((outcome, next)) = next else {
        return Ok(if binary.is_some() {
            ConnectOutcome::AlreadyConnected
        } else {
            ConnectOutcome::AlreadyDisconnected
        });
    };
    let existing_permissions = ensure_unlinked_for_edit(&path)?;
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(uuid::Uuid::new_v4().to_string());
    let mut opts = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.write(true).create_new(true).open(&tmp)?;
    let result = (|| {
        if let Some(permissions) = existing_permissions {
            f.set_permissions(permissions)?;
        }
        f.write_all(next.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, &path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result?;
    Ok(outcome)
}
fn our_executable(command: &str) -> bool {
    // Only the absolute command emitted by this installation is ours. A
    // wrapper can share both its basename and its arguments with DeskDive.
    let path = Path::new(command);
    path.is_absolute() && std::env::current_exe().is_ok_and(|exe| exe == path)
}

fn is_managed_standard(entry: &Value) -> bool {
    entry.as_object().is_some_and(|obj| {
        obj.len() == 2
            && obj
                .get("command")
                .and_then(Value::as_str)
                .is_some_and(our_executable)
            && obj.get("args") == Some(&json!(["mcp"]))
    })
}

fn copilot_entry(command: &str) -> Value {
    json!({"type":"local","command":command,"args":["mcp"],"tools":["*"]})
}

fn is_managed_copilot(entry: &Value) -> bool {
    entry.as_object().is_some_and(|obj| {
        obj.len() == 4
            && obj.get("type") == Some(&json!("local"))
            && obj
                .get("command")
                .and_then(Value::as_str)
                .is_some_and(our_executable)
            && obj.get("args") == Some(&json!(["mcp"]))
            && obj.get("tools") == Some(&json!(["*"]))
    })
}

/// Precedence: explicit host config, then an absolute `COPILOT_HOME`
/// (blank counts as unset), then `~/.copilot`.
fn copilot_config_path(
    host_config: Option<&Path>,
    copilot_home: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
) -> io::Result<std::path::PathBuf> {
    if let Some(p) = host_config {
        return Ok(p.to_owned());
    }
    if let Some(h) = copilot_home.filter(|h| h.to_str().is_none_or(|s| !s.trim().is_empty())) {
        let h = Path::new(h);
        return if h.is_absolute() {
            Ok(h.join("mcp-config.json"))
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "COPILOT_HOME must be an absolute path",
            ))
        };
    }
    Ok(home
        .ok_or_else(|| io::Error::other("home directory unavailable"))?
        .join(".copilot/mcp-config.json"))
}

fn opencode_pool_cwd(command: &str) -> Option<&str> {
    Path::new(command)
        .parent()
        .filter(|dir| dir.is_absolute() && !dir.as_os_str().is_empty())
        .and_then(Path::to_str)
}

fn is_managed_opencode(entry: &Value) -> bool {
    entry.as_object().is_some_and(|obj| {
        let pool = obj.get("pool");
        let cwd = obj.get("cwd");
        obj.len() == 2 + usize::from(pool.is_some()) + usize::from(cwd.is_some())
            && pool.is_none_or(|value| value == true)
            && obj.get("type") == Some(&json!("local"))
            && obj
                .get("command")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.len() == 2
                        && arr[0].as_str().is_some_and(|cmd| {
                            our_executable(cmd)
                                && cwd.is_none_or(|value| {
                                    opencode_pool_cwd(cmd).is_some_and(|dir| value == dir)
                                })
                        })
                        && arr[1] == "mcp"
                })
    })
}

/// Owns the current entry and the older one without `env_vars`.
fn is_managed_toml(item: &Item) -> bool {
    item.as_table_like().is_some_and(|t| {
        let env_vars = t.get("env_vars");
        t.len() == 2 + usize::from(env_vars.is_some())
            && env_vars.is_none_or(is_codex_env_vars)
            && t.get("command")
                .and_then(Item::as_str)
                .is_some_and(our_executable)
            && t.get("args")
                .and_then(Item::as_value)
                .and_then(toml_edit::Value::as_array)
                .is_some_and(|arr| {
                    arr.len() == 1 && arr.get(0).and_then(|v| v.as_str()) == Some("mcp")
                })
    })
}

fn is_codex_env_vars(item: &Item) -> bool {
    !CODEX_ENV_VARS.is_empty()
        && item.as_array().is_some_and(|names| {
            names
                .iter()
                .map(toml_edit::Value::as_str)
                .eq(CODEX_ENV_VARS.iter().copied().map(Some))
        })
}

fn codex_env_vars() -> Item {
    toml_edit::value(CODEX_ENV_VARS.iter().copied().collect::<Array>())
}

fn edit_json(
    raw: &str,
    binary: Option<&str>,
    edit: fn(&mut Map<String, Value>, Option<&str>) -> io::Result<bool>,
) -> io::Result<Option<String>> {
    let without_bom = raw.strip_prefix('\u{feff}');
    let mut root: Value = serde_json::from_str(without_bom.unwrap_or(raw))?;
    let map = root.as_object_mut().ok_or(io::ErrorKind::InvalidData)?;
    if !edit(map, binary)? {
        return Ok(None);
    }
    let mut next = serde_json::to_string_pretty(&root)?;
    if without_bom.is_some() {
        next.insert(0, '\u{feff}');
    }
    next.push('\n');
    Ok(Some(next))
}

fn edit_standard_json(map: &mut Map<String, Value>, binary: Option<&str>) -> io::Result<bool> {
    edit_mcp_servers(
        map,
        binary,
        |command| json!({"command":command,"args":["mcp"]}),
        is_managed_standard,
    )
}

fn edit_copilot_json(map: &mut Map<String, Value>, binary: Option<&str>) -> io::Result<bool> {
    edit_mcp_servers(map, binary, copilot_entry, is_managed_copilot)
}

fn edit_mcp_servers(
    map: &mut Map<String, Value>,
    binary: Option<&str>,
    entry: fn(&str) -> Value,
    managed: fn(&Value) -> bool,
) -> io::Result<bool> {
    let key = "mcpServers";
    if let Some(command) = binary {
        let servers = map
            .entry(key)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or(io::ErrorKind::InvalidData)?;
        if servers.contains_key("deskdive") {
            return Ok(false);
        }
        servers.insert("deskdive".into(), entry(command));
    } else {
        let Some(servers) = map.get_mut(key).and_then(Value::as_object_mut) else {
            return Ok(false);
        };
        if !servers.get("deskdive").is_some_and(managed) {
            return Ok(false);
        }
        servers.remove("deskdive");
        if servers.is_empty() {
            map.remove(key);
        }
    }
    Ok(true)
}

fn edit_opencode_json(map: &mut Map<String, Value>, binary: Option<&str>) -> io::Result<bool> {
    if let Some(command) = binary {
        let mcp = map
            .entry("mcp")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or(io::ErrorKind::InvalidData)?;
        let servers = mcp
            .entry("servers")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or(io::ErrorKind::InvalidData)?;
        if servers.contains_key("deskdive") {
            return Ok(false);
        }
        let mut entry = json!({"type":"local","command":[command,"mcp"],"pool":true});
        if let Some(dir) = opencode_pool_cwd(command) {
            entry["cwd"] = json!(dir);
        }
        servers.insert("deskdive".into(), entry);
    } else {
        let Some(mcp) = map.get_mut("mcp").and_then(Value::as_object_mut) else {
            return Ok(false);
        };
        let Some(servers) = mcp.get_mut("servers").and_then(Value::as_object_mut) else {
            return Ok(false);
        };
        if !servers.get("deskdive").is_some_and(is_managed_opencode) {
            return Ok(false);
        }
        servers.remove("deskdive");
        if servers.is_empty() {
            mcp.remove("servers");
        }
        if mcp.is_empty() {
            map.remove("mcp");
        }
    }
    Ok(true)
}

fn edit_toml(raw: &str, binary: Option<&str>) -> io::Result<Option<(ConnectOutcome, String)>> {
    let mut doc = raw
        .parse::<DocumentMut>()
        .map_err(|_| io::ErrorKind::InvalidData)?;
    let outcome = if let Some(command) = binary {
        let servers = doc
            .entry("mcp_servers")
            .or_insert(Item::Table(Table::new()))
            .as_table_like_mut()
            .ok_or(io::ErrorKind::InvalidData)?;
        if let Some(entry) = servers.get_mut("deskdive") {
            if CODEX_ENV_VARS.is_empty() || !is_managed_toml(entry) {
                return Ok(None);
            }
            let entry = entry
                .as_table_like_mut()
                .ok_or(io::ErrorKind::InvalidData)?;
            if entry.contains_key("env_vars") {
                return Ok(None);
            }
            entry.insert("env_vars", codex_env_vars());
            ConnectOutcome::Updated
        } else {
            let mut entry = Table::new();
            entry["command"] = toml_edit::value(command);
            entry["args"] = toml_edit::value(["mcp"].into_iter().collect::<Array>());
            if !CODEX_ENV_VARS.is_empty() {
                entry["env_vars"] = codex_env_vars();
            }
            servers.insert("deskdive", Item::Table(entry));
            ConnectOutcome::Added
        }
    } else {
        let Some(servers) = doc.get_mut("mcp_servers").and_then(Item::as_table_like_mut) else {
            return Ok(None);
        };
        if !servers.get("deskdive").is_some_and(is_managed_toml) {
            return Ok(None);
        }
        servers.remove("deskdive");
        if servers.is_empty() {
            doc.remove("mcp_servers");
        }
        ConnectOutcome::Removed
    };
    Ok(Some((outcome, doc.to_string())))
}

/// Invocation-local MCP registration. Only the Owner publishes a bound client.
#[derive(Clone, Copy)]
pub(crate) enum McpState {
    Pending,
    Bound(crate::host::ClientId),
    Finished,
    Retired,
}

pub(crate) struct ShellPermission {
    pub changes_desktop: bool,
    pub run: uuid::Uuid,
    pub origin: crate::control::ProposalOrigin,
    pub client: crate::host::ClientId,
    pub reply: tokio::sync::oneshot::Sender<bool>,
}

/// Kept with the committed handle, including across a failed continuation.
pub(crate) struct ShellHome(pub std::path::PathBuf);

impl Drop for ShellHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) struct ShellLink {
    pub relay: Option<(
        crate::models::exchange::relay::Dispatch,
        std::sync::Arc<ShellHome>,
    )>,
    pub bound: tokio::sync::watch::Receiver<McpState>,
    pub permissions: tokio::sync::mpsc::Sender<ShellPermission>,
    pub completion: std::sync::Arc<crate::shell::ShellCompletion>,
    pub progress: tokio::sync::mpsc::Sender<crate::shell::ShellPhase>,
    pub revoked: tokio::sync::watch::Sender<Option<crate::shell::ShellFailure>>,
}
