//! Host-specific DeskDive MCP registration.
use serde_json::{Value, json};
use std::{
    fs, io,
    io::Write,
    path::{Path, PathBuf},
};
use toml_edit::{DocumentMut, Item, Table};

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum HostKind {
    #[value(alias = "claude")]
    ClaudeCode,
    Codex,
    #[value(name = "opencode", alias = "open-code")]
    OpenCode,
    Cursor,
    #[value(alias = "agy")]
    Antigravity,
    #[value(name = "github-copilot", alias = "copilot")]
    GithubCopilot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectOutcome {
    Added,
    AlreadyConnected,
    Removed,
    AlreadyDisconnected,
}

impl HostKind {
    pub fn default_path(self) -> io::Result<PathBuf> {
        self.config_path(None)
    }

    /// Resolve the config file: an explicit override wins, else the host default.
    fn config_path(self, host_config: Option<&Path>) -> io::Result<PathBuf> {
        let home = std::env::home_dir();
        let rel = match self {
            Self::GithubCopilot => {
                return copilot_config_path(
                    host_config,
                    std::env::var_os("COPILOT_HOME").as_deref(),
                    home.as_deref(),
                );
            }
            Self::ClaudeCode => ".claude.json",
            Self::Codex => ".codex/config.toml",
            Self::OpenCode => ".config/opencode/opencode.json",
            Self::Cursor => ".cursor/mcp.json",
            Self::Antigravity => ".gemini/config/mcp_config.json",
        };
        match host_config {
            Some(p) => Ok(p.to_owned()),
            None => Ok(home
                .ok_or_else(|| io::Error::other("home directory unavailable"))?
                .join(rel)),
        }
    }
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
fn update(host: HostKind, binary: Option<&str>, path: Option<&Path>) -> io::Result<ConnectOutcome> {
    let path = host.config_path(path)?;
    let original = match fs::read_to_string(&path) {
        Ok(s) => Some(s),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let next = match host {
        HostKind::Codex => edit_toml(original.as_deref().unwrap_or(""), binary)?,
        HostKind::OpenCode => edit_opencode_json(original.as_deref().unwrap_or("{}"), binary)?,
        HostKind::ClaudeCode | HostKind::Cursor | HostKind::Antigravity => edit_json(
            original.as_deref().unwrap_or("{}"),
            "mcpServers",
            binary,
            standard_entry,
            is_managed_standard,
        )?,
        HostKind::GithubCopilot => edit_json(
            original.as_deref().unwrap_or("{}"),
            "mcpServers",
            binary,
            copilot_entry,
            is_managed_copilot,
        )?,
    };
    let Some(next) = next else {
        return Ok(if binary.is_some() {
            ConnectOutcome::AlreadyConnected
        } else {
            ConnectOutcome::AlreadyDisconnected
        });
    };
    if let Some(parent) = path.parent() {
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
        if original.is_some() {
            f.set_permissions(fs::metadata(&path)?.permissions())?;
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
    Ok(if binary.is_some() {
        ConnectOutcome::Added
    } else {
        ConnectOutcome::Removed
    })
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

fn standard_entry(command: &str) -> Value {
    json!({"command":command,"args":["mcp"]})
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
) -> io::Result<PathBuf> {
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

fn is_managed_opencode(entry: &Value) -> bool {
    entry.as_object().is_some_and(|obj| {
        obj.len() == 2
            && obj.get("type") == Some(&json!("local"))
            && obj
                .get("command")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.len() == 2 && arr[0].as_str().is_some_and(our_executable) && arr[1] == "mcp"
                })
    })
}

fn is_managed_toml(item: &Item) -> bool {
    item.as_table_like().is_some_and(|t| {
        t.len() == 2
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

fn edit_json(
    raw: &str,
    key: &str,
    binary: Option<&str>,
    entry: fn(&str) -> Value,
    managed: fn(&Value) -> bool,
) -> io::Result<Option<String>> {
    let mut root: Value = serde_json::from_str(raw)?;
    let map = root.as_object_mut().ok_or(io::ErrorKind::InvalidData)?;
    if let Some(command) = binary {
        let servers = map
            .entry(key)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or(io::ErrorKind::InvalidData)?;
        if servers.contains_key("deskdive") {
            return Ok(None);
        }
        servers.insert("deskdive".into(), entry(command));
    } else {
        let Some(servers) = map.get_mut(key).and_then(Value::as_object_mut) else {
            return Ok(None);
        };
        if !servers.get("deskdive").is_some_and(managed) {
            return Ok(None);
        }
        servers.remove("deskdive");
        if servers.is_empty() {
            map.remove(key);
        }
    }
    Ok(Some(serde_json::to_string_pretty(&root)? + "\n"))
}

fn edit_opencode_json(raw: &str, binary: Option<&str>) -> io::Result<Option<String>> {
    let mut root: Value = serde_json::from_str(raw)?;
    let map = root.as_object_mut().ok_or(io::ErrorKind::InvalidData)?;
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
            return Ok(None);
        }
        servers.insert(
            "deskdive".into(),
            json!({"type":"local","command":[command,"mcp"]}),
        );
    } else {
        let Some(mcp) = map.get_mut("mcp").and_then(Value::as_object_mut) else {
            return Ok(None);
        };
        let Some(servers) = mcp.get_mut("servers").and_then(Value::as_object_mut) else {
            return Ok(None);
        };
        if !servers.get("deskdive").is_some_and(is_managed_opencode) {
            return Ok(None);
        }
        servers.remove("deskdive");
        if servers.is_empty() {
            mcp.remove("servers");
        }
        if mcp.is_empty() {
            map.remove("mcp");
        }
    }
    Ok(Some(serde_json::to_string_pretty(&root)? + "\n"))
}

fn edit_toml(raw: &str, binary: Option<&str>) -> io::Result<Option<String>> {
    let mut doc = raw
        .parse::<DocumentMut>()
        .map_err(|_| io::ErrorKind::InvalidData)?;
    if let Some(command) = binary {
        let servers = doc
            .entry("mcp_servers")
            .or_insert(Item::Table(Table::new()))
            .as_table_like_mut()
            .ok_or(io::ErrorKind::InvalidData)?;
        if servers.contains_key("deskdive") {
            return Ok(None);
        }
        let mut entry = Table::new();
        entry["command"] = toml_edit::value(command);
        entry["args"] = toml_edit::value(["mcp"].into_iter().collect::<toml_edit::Array>());
        servers.insert("deskdive", Item::Table(entry));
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
    }
    Ok(Some(doc.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn exe() -> String {
        std::env::current_exe()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned()
    }

    fn abs(name: &str) -> PathBuf {
        std::env::temp_dir().join(name)
    }

    #[test]
    fn copilot_path_precedence_and_defaults() {
        let home = abs("h");
        let cfg = abs("x").join("c.json");
        let ch = abs("ch");
        let default = home.join(".copilot/mcp-config.json");
        let p = |c: Option<&Path>, e: Option<&OsStr>| copilot_config_path(c, e, Some(&home));
        assert_eq!(p(None, None).unwrap(), default);
        assert_eq!(
            p(None, Some(ch.as_os_str())).unwrap(),
            ch.join("mcp-config.json")
        );
        assert_eq!(p(Some(&cfg), Some(ch.as_os_str())).unwrap(), cfg);
        assert_eq!(p(Some(&cfg), Some(OsStr::new("rel"))).unwrap(), cfg);
        for blank in ["", "  \t"] {
            assert_eq!(p(None, Some(OsStr::new(blank))).unwrap(), default);
        }
    }

    #[test]
    fn copilot_host_clap_names() {
        use clap::ValueEnum;
        let v = HostKind::GithubCopilot.to_possible_value().unwrap();
        assert_eq!(v.get_name(), "github-copilot");
        assert!(v.matches("copilot", false));
    }

    #[cfg(unix)]
    #[test]
    fn copilot_non_utf8_home_is_not_unset() {
        use std::os::unix::ffi::OsStrExt;
        let home = abs("h");
        let abs_bad = OsStr::from_bytes(b"/tmp/\xff");
        assert_eq!(
            copilot_config_path(None, Some(abs_bad), Some(&home)).unwrap(),
            Path::new(abs_bad).join("mcp-config.json")
        );
        let rel_bad = OsStr::from_bytes(b"rel\xff");
        assert!(copilot_config_path(None, Some(rel_bad), Some(&home)).is_err());
    }

    #[test]
    fn copilot_path_rejects_relative_home_and_missing_home() {
        let home = abs("h");
        let err = copilot_config_path(None, Some(OsStr::new("rel/dir")), Some(&home)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(copilot_config_path(None, None, None).is_err());
    }

    #[test]
    fn copilot_entry_has_exact_four_fields_and_is_managed() {
        let e = copilot_entry(&exe());
        assert_eq!(
            e,
            json!({"type":"local","command":exe(),"args":["mcp"],"tools":["*"]})
        );
        assert!(is_managed_copilot(&e));
    }

    #[test]
    fn copilot_managed_check_is_exact() {
        let base = copilot_entry(&exe());
        let mut v = base.clone();
        v["tools"] = json!(["read"]);
        assert!(!is_managed_copilot(&v));
        let mut v = base.clone();
        v["env"] = json!({"A":"b"});
        assert!(!is_managed_copilot(&v));
        let mut v = base.clone();
        v["args"] = json!(["mcp", "--x"]);
        assert!(!is_managed_copilot(&v));
        let mut v = base.clone();
        v["type"] = json!("http");
        assert!(!is_managed_copilot(&v));
        let mut v = base.clone();
        v["command"] = json!("deskdive");
        assert!(!is_managed_copilot(&v));
        let mut v = base.clone();
        v["command"] = json!(abs("other-exe").to_str().unwrap());
        assert!(!is_managed_copilot(&v));
        let mut v = base.clone();
        let other_dir =
            abs("elsewhere").join(std::env::current_exe().unwrap().file_name().unwrap());
        v["command"] = json!(other_dir.to_str().unwrap());
        assert!(!is_managed_copilot(&v));
        let mut v = base.clone();
        v["tools"] = json!(["*", "x"]);
        assert!(!is_managed_copilot(&v));
        let mut v = base;
        v.as_object_mut().unwrap().remove("type");
        assert!(!is_managed_copilot(&v));
        // the two-field standard entry is not a Copilot entry
        assert!(!is_managed_copilot(
            &json!({"command":exe(),"args":["mcp"]})
        ));
    }
}
