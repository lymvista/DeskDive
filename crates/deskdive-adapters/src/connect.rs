//! Host-specific DeskDive Stdio MCP registration (`connect` / `disconnect`).

use figment::providers::Format;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostKind {
    ClaudeCode,
    Codex,
    GeminiCli,
    OpenCode,
    Cursor,
    Antigravity,
    GithubCopilot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectOutcome {
    Added,
    Updated,
    AlreadyConnected,
    Removed,
    AlreadyDisconnected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostFormat {
    StandardJson,
    CopilotJson,
    OpenCodeJson,
    CodexToml,
}

struct HostDescriptor {
    format: HostFormat,
    relative_path: &'static str,
    env_override: Option<(&'static str, &'static [&'static str])>,
}

const CODEX_ENV_VARS: &[&str] = if cfg!(target_os = "linux") {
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

fn descriptor(host: HostKind) -> HostDescriptor {
    match host {
        HostKind::ClaudeCode => HostDescriptor {
            format: HostFormat::StandardJson,
            relative_path: ".claude.json",
            env_override: Some(("CLAUDE_CONFIG_DIR", &[".claude.json"])),
        },
        HostKind::Codex => HostDescriptor {
            format: HostFormat::CodexToml,
            relative_path: ".codex/config.toml",
            env_override: Some(("CODEX_HOME", &["config.toml"])),
        },
        HostKind::GeminiCli => HostDescriptor {
            format: HostFormat::StandardJson,
            relative_path: ".gemini/settings.json",
            env_override: None,
        },
        HostKind::OpenCode => HostDescriptor {
            format: HostFormat::OpenCodeJson,
            relative_path: ".config/opencode/opencode.json",
            env_override: Some(("XDG_CONFIG_HOME", &["opencode", "opencode.json"])),
        },
        HostKind::Cursor => HostDescriptor {
            format: HostFormat::StandardJson,
            relative_path: ".cursor/mcp.json",
            env_override: None,
        },
        HostKind::Antigravity => HostDescriptor {
            format: HostFormat::StandardJson,
            relative_path: ".gemini/config/mcp_config.json",
            env_override: None,
        },
        HostKind::GithubCopilot => HostDescriptor {
            format: HostFormat::CopilotJson,
            relative_path: ".copilot/mcp-config.json",
            env_override: Some(("COPILOT_HOME", &["mcp-config.json"])),
        },
    }
}

/// Resolves the target config file path for `host` (explicit `--host-config` wins).
pub fn resolve_host_config_path(host: HostKind, host_config: Option<&Path>) -> io::Result<PathBuf> {
    if let Some(explicit) = host_config {
        return Ok(explicit.to_path_buf());
    }
    let desc = descriptor(host);
    if let Some((var, segments)) = desc.env_override
        && let Some(dir) = std::env::var_os(var)
        && dir.to_str().is_none_or(|s| !s.trim().is_empty())
    {
        let mut p = PathBuf::from(dir);
        if !p.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{var} must be an absolute path"),
            ));
        }
        for seg in segments {
            p.push(seg);
        }
        return Ok(p);
    }
    let home = directories::BaseDirs::new()
        .map(|b| b.home_dir().to_path_buf())
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .ok_or_else(|| io::Error::other("home directory unavailable"))?;
    Ok(home.join(desc.relative_path))
}

/// Registers DeskDive as a Stdio MCP server in the specified host config.
pub fn connect_host(
    host: HostKind,
    binary_path: &Path,
    host_config: Option<&Path>,
) -> io::Result<(ConnectOutcome, PathBuf)> {
    let binary = binary_path
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "non-UTF-8 binary path"))?;
    update_host_config(host, Some(binary), host_config)
}

/// Removes DeskDive's managed Stdio MCP registration from the specified host config.
pub fn disconnect_host(
    host: HostKind,
    host_config: Option<&Path>,
) -> io::Result<(ConnectOutcome, PathBuf)> {
    update_host_config(host, None, host_config)
}

fn update_host_config(
    host: HostKind,
    binary: Option<&str>,
    host_config: Option<&Path>,
) -> io::Result<(ConnectOutcome, PathBuf)> {
    let path = resolve_host_config_path(host, host_config)?;
    let original = match fs::read_to_string(&path) {
        Ok(s) => Some(s),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if let Ok(meta) = fs::symlink_metadata(&path)
                && meta.file_type().is_symlink()
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "host config path is a symbolic link; pass --host-config with the target file",
                ));
            }
            None
        }
        Err(e) => return Err(e),
    };

    let edit_res = match descriptor(host).format {
        HostFormat::CodexToml => edit_codex_toml(original.as_deref().unwrap_or_default(), binary)?,
        HostFormat::StandardJson => edit_json_config(
            original.as_deref().unwrap_or("{}"),
            binary,
            edit_standard_json,
        )?,
        HostFormat::CopilotJson => edit_json_config(
            original.as_deref().unwrap_or("{}"),
            binary,
            edit_copilot_json,
        )?,
        HostFormat::OpenCodeJson => edit_json_config(
            original.as_deref().unwrap_or("{}"),
            binary,
            edit_opencode_json,
        )?,
    };

    let Some((outcome, next_contents)) = edit_res else {
        let outcome = if binary.is_some() {
            ConnectOutcome::AlreadyConnected
        } else {
            ConnectOutcome::AlreadyDisconnected
        };
        return Ok((outcome, path));
    };

    let existing_perms = ensure_unlinked_regular_file(&path)?;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("deskdive-connect"),
        std::process::id()
    );
    let tmp = path.with_file_name(tmp_name);
    let _ = fs::remove_file(&tmp);

    let mut opts = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.write(true).create_new(true).open(&tmp)?;
    let write_res = (|| {
        if let Some(perms) = existing_perms {
            f.set_permissions(perms)?;
        }
        f.write_all(next_contents.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, &path)
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res?;
    Ok((outcome, path))
}

fn ensure_unlinked_regular_file(path: &Path) -> io::Result<Option<fs::Permissions>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "host config path is a symbolic link; pass --host-config with the target file",
        ));
    }
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "host config path is not a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() > 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "host config path has multiple hard links; refusing to split shared file",
            ));
        }
    }
    Ok(Some(meta.permissions()))
}

fn our_executable(command: &str) -> bool {
    let path = Path::new(command);
    path.is_absolute() && std::env::current_exe().is_ok_and(|exe| exe == path)
}

fn edit_json_config(
    raw: &str,
    binary: Option<&str>,
    editor: fn(&mut Map<String, Value>, Option<&str>) -> io::Result<bool>,
) -> io::Result<Option<(ConnectOutcome, String)>> {
    let without_bom = raw.strip_prefix('\u{feff}');
    let content = without_bom.unwrap_or(raw);
    let trimmed = if content.trim().is_empty() {
        "{}"
    } else {
        content
    };
    let mut root: Value =
        serde_json::from_str(trimmed).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let map = root
        .as_object_mut()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "expected JSON object"))?;
    if !editor(map, binary)? {
        return Ok(None);
    }
    let mut out = serde_json::to_string_pretty(&root)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if without_bom.is_some() {
        out.insert(0, '\u{feff}');
    }
    out.push('\n');
    let outcome = if binary.is_some() {
        ConnectOutcome::Added
    } else {
        ConnectOutcome::Removed
    };
    Ok(Some((outcome, out)))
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

fn edit_standard_json(map: &mut Map<String, Value>, binary: Option<&str>) -> io::Result<bool> {
    edit_mcp_servers_map(
        map,
        binary,
        |cmd| json!({ "command": cmd, "args": ["mcp"] }),
        is_managed_standard,
    )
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

fn edit_copilot_json(map: &mut Map<String, Value>, binary: Option<&str>) -> io::Result<bool> {
    edit_mcp_servers_map(
        map,
        binary,
        |cmd| json!({ "type": "local", "command": cmd, "args": ["mcp"], "tools": ["*"] }),
        is_managed_copilot,
    )
}

fn edit_mcp_servers_map(
    map: &mut Map<String, Value>,
    binary: Option<&str>,
    entry_fn: fn(&str) -> Value,
    is_managed: fn(&Value) -> bool,
) -> io::Result<bool> {
    const KEY: &str = "mcpServers";
    if let Some(cmd) = binary {
        let servers = map
            .entry(KEY)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "mcpServers not an object")
            })?;
        if servers.contains_key("deskdive") {
            return Ok(false);
        }
        servers.insert("deskdive".to_string(), entry_fn(cmd));
    } else {
        let Some(servers) = map.get_mut(KEY).and_then(Value::as_object_mut) else {
            return Ok(false);
        };
        if !servers.get("deskdive").is_some_and(is_managed) {
            return Ok(false);
        }
        servers.remove("deskdive");
        if servers.is_empty() {
            map.remove(KEY);
        }
    }
    Ok(true)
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
            && pool.is_none_or(|v| v == true)
            && obj.get("type") == Some(&json!("local"))
            && obj
                .get("command")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.len() == 2
                        && arr[0].as_str().is_some_and(|cmd| {
                            our_executable(cmd)
                                && cwd.is_none_or(|v| {
                                    opencode_pool_cwd(cmd).is_some_and(|dir| v == dir)
                                })
                        })
                        && arr[1] == "mcp"
                })
    })
}

fn edit_opencode_json(map: &mut Map<String, Value>, binary: Option<&str>) -> io::Result<bool> {
    if let Some(cmd) = binary {
        let mcp = map
            .entry("mcp")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "mcp not an object"))?;
        let servers = mcp
            .entry("servers")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "mcp.servers not object"))?;
        if servers.contains_key("deskdive") {
            return Ok(false);
        }
        let mut entry = json!({
            "type": "local",
            "command": [cmd, "mcp"],
            "pool": true
        });
        if let Some(dir) = opencode_pool_cwd(cmd) {
            entry["cwd"] = json!(dir);
        }
        servers.insert("deskdive".to_string(), entry);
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

fn edit_codex_toml(
    raw: &str,
    binary: Option<&str>,
) -> io::Result<Option<(ConnectOutcome, String)>> {
    // Validate existing TOML syntax via figment::providers::Toml if non-empty.
    if !raw.trim().is_empty() {
        let _: figment::value::Value = figment::Figment::new()
            .merge(figment::providers::Toml::string(raw))
            .extract()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    }

    let header = "[mcp_servers.deskdive]";
    let lines: Vec<&str> = raw.lines().collect();
    let existing_start = lines.iter().position(|l| l.trim() == header);

    if let Some(command) = binary {
        if let Some(start) = existing_start {
            let end = find_toml_section_end(&lines, start);
            let section = &lines[start + 1..end];
            let has_env = section
                .iter()
                .any(|l| l.trim_start().starts_with("env_vars"));
            let managed = section.iter().any(|l| {
                l.trim_start()
                    .strip_prefix("command")
                    .and_then(|rest| rest.trim_start().strip_prefix('='))
                    .map(|v| v.trim().trim_matches('"'))
                    .is_some_and(our_executable)
            });
            if !managed || has_env || CODEX_ENV_VARS.is_empty() {
                return Ok(None);
            }
            let mut updated = Vec::with_capacity(lines.len() + 1);
            updated.extend_from_slice(&lines[..end]);
            let env_line = format!(
                "env_vars = [{}]",
                CODEX_ENV_VARS
                    .iter()
                    .map(|v| format!("\"{v}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            updated.push(&env_line);
            updated.extend_from_slice(&lines[end..]);
            let mut out = updated.join("\n");
            out.push('\n');
            return Ok(Some((ConnectOutcome::Updated, out)));
        }

        let mut block = String::new();
        if !raw.trim().is_empty() {
            block.push_str(raw.trim_end());
            block.push_str("\n\n");
        }
        let escaped_cmd = command.replace('\\', "\\\\").replace('"', "\\\"");
        block.push_str(header);
        block.push('\n');
        block.push_str(&format!("command = \"{escaped_cmd}\"\n"));
        block.push_str("args = [\"mcp\"]\n");
        if !CODEX_ENV_VARS.is_empty() {
            let vars = CODEX_ENV_VARS
                .iter()
                .map(|v| format!("\"{v}\""))
                .collect::<Vec<_>>()
                .join(", ");
            block.push_str(&format!("env_vars = [{vars}]\n"));
        }
        Ok(Some((ConnectOutcome::Added, block)))
    } else {
        let Some(start) = existing_start else {
            return Ok(None);
        };
        let end = find_toml_section_end(&lines, start);
        let section = &lines[start + 1..end];
        let managed = section.iter().any(|l| {
            l.trim_start()
                .strip_prefix("command")
                .and_then(|rest| rest.trim_start().strip_prefix('='))
                .map(|v| v.trim().trim_matches('"'))
                .is_some_and(our_executable)
        });
        if !managed {
            return Ok(None);
        }
        // The tables under ours go too: `[mcp_servers.deskdive.env]` without a `command` is a
        // server that Codex refuses, and then it does not start at all.
        let mut kept: Vec<&str> = Vec::with_capacity(lines.len());
        let mut idx = 0;
        while idx < lines.len() {
            if idx == start || lines[idx].trim().starts_with("[mcp_servers.deskdive.") {
                idx = find_toml_section_end(&lines, idx);
                while lines.get(idx).is_some_and(|l| l.trim().is_empty()) {
                    idx += 1;
                }
            } else {
                kept.push(lines[idx]);
                idx += 1;
            }
        }
        let trimmed_out = kept.join("\n").trim().to_string();
        let out = if trimmed_out.is_empty() {
            String::new()
        } else {
            format!("{trimmed_out}\n")
        };
        Ok(Some((ConnectOutcome::Removed, out)))
    }
}

/// The line after the last key of the table at `start`. Any next header ends it, `[[array]]`
/// included; blank lines and comments above that header belong to the next table.
fn find_toml_section_end(lines: &[&str], start: usize) -> usize {
    let mut end = start + 1;
    for (idx, line) in lines.iter().enumerate().skip(start + 1) {
        let t = line.trim();
        if t.starts_with('[') {
            break;
        }
        if !t.is_empty() && !t.starts_with('#') {
            end = idx + 1;
        }
    }
    end
}
