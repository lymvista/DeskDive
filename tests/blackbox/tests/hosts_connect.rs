pub mod common;

use common::*;
use std::{fs, path::Path};

#[test]
fn seven_hosts_preserve_existing_config_and_repeat_cleanly() {
    let sb = TempSandbox::new("hosts");
    let printed = report(sb.command().args(["mcp", "--print-config"]), 0);
    let standard = &printed["mcpServers"]["deskdive"];
    assert_eq!(standard["args"], json(r#"["mcp"]"#));
    assert!(Path::new(standard["command"].text()).is_absolute());
    let toml = "model = \"existing\"\n# keep\n[profiles.fast]\n";
    for (host, file) in [
        ("claude-code", ".claude.json"),
        ("cursor", ".cursor/mcp.json"),
        ("antigravity", ".gemini/config/mcp_config.json"),
        ("gemini-cli", ".gemini/settings.json"),
        ("github-copilot", ".copilot/mcp-config.json"),
        ("opencode", "XDG_CONFIG_HOME/opencode/opencode.json"),
        ("codex", ".codex/config.toml"),
    ] {
        let seed = if host == "codex" {
            toml
        } else {
            "\u{feff}{\"existing\":true}\n"
        };
        let path = sb.write(file, seed);
        let mut previous = String::new();
        for (action, expected) in [
            ("connect", "added"),
            ("connect", "already_connected"),
            ("disconnect", "removed"),
            ("disconnect", "already_disconnected"),
        ] {
            let result = report(sb.command().args(["--json", action, host]), 0);
            assert_eq!(Path::new(result["path"].text()), path);
            assert_eq!(result["outcome"].text(), expected);
            let text = fs::read_to_string(&path).unwrap();
            if expected.starts_with("already_") {
                assert_eq!(text, previous)
            }
            let connected = action == "connect";
            if host == "codex" {
                assert!(text.starts_with(toml));
                assert_eq!(text.contains("[mcp_servers.deskdive]"), connected);
                assert_eq!(text.contains("args = [\"mcp\"]"), connected);
            } else {
                let doc = json(text.strip_prefix('\u{feff}').expect("preserve BOM"));
                assert_eq!(doc["existing"], Json::Bool(true));
                if !connected {
                    assert_eq!(doc, json(r#"{"existing":true}"#))
                } else if host == "opencode" {
                    let entry = &doc["mcp"]["servers"]["deskdive"];
                    assert_eq!(entry["pool"], Json::Bool(true));
                    assert_eq!(entry["type"].text(), "local");
                    assert_eq!(entry["command"].array()[0], standard["command"]);
                    assert_eq!(entry["command"].array()[1].text(), "mcp");
                } else {
                    let entry = &doc["mcpServers"]["deskdive"];
                    assert_eq!(entry["command"], standard["command"]);
                    assert_eq!(entry["args"], standard["args"]);
                    if host == "github-copilot" {
                        assert_eq!(entry["type"].text(), "local");
                        assert_eq!(entry["tools"], json(r#"["*"]"#));
                    }
                }
            }
            previous = text;
        }
    }
    assert!(!sb.path(".config/opencode/opencode.json").exists());
    let bad = output(
        sb.command()
            .env("XDG_CONFIG_HOME", "relative")
            .args(["connect", "opencode"]),
        1,
    );
    assert!(text(&bad.stderr).contains("XDG_CONFIG_HOME"));
}

#[test]
fn invalid_or_unmanaged_config_is_never_overwritten() {
    let sb = TempSandbox::new("bad-host");
    for (host, original) in [("codex", "not = [valid\n"), ("cursor", "{bad json")] {
        let path = sb.write("broken", original);
        output(
            sb.command()
                .args(["connect", host, "--host-config"])
                .arg(&path),
            1,
        );
        assert_eq!(fs::read_to_string(path).unwrap(), original);
    }
    let custom = r#"{"mcpServers":{"deskdive":{"command":"custom","args":["keep"]}}}"#;
    let path = sb.write("user.json", custom);
    for action in ["connect", "disconnect"] {
        output(
            sb.command()
                .args([action, "cursor", "--host-config"])
                .arg(&path),
            0,
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), custom);
    }
}

#[cfg(unix)]
#[test]
fn refuse_symbolic_and_hard_links() {
    let sb = TempSandbox::new("links");
    let managed = output(sb.command().args(["mcp", "--print-config"]), 0).stdout;
    let target = sb.write("target.json", "{}");
    std::os::unix::fs::symlink(&target, sb.path("sym")).unwrap();
    fs::hard_link(&target, sb.path("hard")).unwrap();
    for (file, reason) in [("sym", "symbolic link"), ("hard", "hard link")] {
        for action in ["connect", "disconnect"] {
            let before = if action == "connect" {
                b"{}".as_slice()
            } else {
                &managed
            };
            fs::write(&target, before).unwrap();
            let out = output(
                sb.command()
                    .args([action, "cursor", "--host-config"])
                    .arg(sb.path(file)),
                1,
            );
            assert!(text(&out.stderr).contains(reason), "{out:?}");
            assert_eq!(fs::read(&target).unwrap(), before);
        }
    }
}

#[test]
fn opencode_rejects_whitespace_xdg_and_preserves_valid_fallbacks() {
    let sb = TempSandbox::new("opencode-xdg");
    let default_path = sb.path(".config/opencode/opencode.json");

    // Whitespace-only XDG_CONFIG_HOME fails closed without creating the default profile.
    for value in ["  ", "\t"] {
        let out = output(
            sb.command()
                .env("XDG_CONFIG_HOME", value)
                .args(["connect", "opencode", "--json"]),
            1,
        );
        let stderr = text(&out.stderr);
        assert!(stderr.contains("XDG_CONFIG_HOME"), "{stderr}");
        assert!(stderr.contains("absolute path"), "{stderr}");
        assert!(out.stdout.is_empty(), "{out:?}");
        assert!(!default_path.exists());
    }

    // Unset XDG_CONFIG_HOME connects to the default profile.
    let added = report(
        sb.command()
            .env_remove("XDG_CONFIG_HOME")
            .args(["connect", "opencode", "--json"]),
        0,
    );
    assert_eq!(Path::new(added["path"].text()), default_path);
    assert_eq!(added["outcome"].text(), "added");
    let default_bytes = fs::read(&default_path).unwrap();

    // Whitespace-only XDG_CONFIG_HOME fails closed on both connect and disconnect,
    // leaving an existing default profile byte-for-byte unchanged.
    for value in ["  ", "\t"] {
        for action in ["connect", "disconnect"] {
            let out = output(
                sb.command()
                    .env("XDG_CONFIG_HOME", value)
                    .args([action, "opencode", "--json"]),
                1,
            );
            let stderr = text(&out.stderr);
            assert!(stderr.contains("XDG_CONFIG_HOME"), "{stderr}");
            assert!(stderr.contains("absolute path"), "{stderr}");
            assert!(out.stdout.is_empty(), "{out:?}");
            assert_eq!(fs::read(&default_path).unwrap(), default_bytes);
        }
    }

    // Explicit --host-config overrides a whitespace-only XDG_CONFIG_HOME cleanly.
    let explicit = sb.path("explicit/opencode.json");
    for (action, expected) in [("connect", "added"), ("disconnect", "removed")] {
        let res = report(
            sb.command()
                .env("XDG_CONFIG_HOME", "  ")
                .args([action, "opencode", "--json", "--host-config"])
                .arg(&explicit),
            0,
        );
        assert_eq!(Path::new(res["path"].text()), explicit);
        assert_eq!(res["outcome"].text(), expected);
        assert_eq!(fs::read(&default_path).unwrap(), default_bytes);
    }

    // Valid absolute XDG_CONFIG_HOME with spaces and Unicode works without touching default.
    let xdg_unicode = sb.path("xdg 中文 dir");
    let unicode_target = xdg_unicode.join("opencode").join("opencode.json");
    for (action, expected) in [("connect", "added"), ("disconnect", "removed")] {
        let res = report(
            sb.command()
                .env("XDG_CONFIG_HOME", &xdg_unicode)
                .args([action, "opencode", "--json"]),
            0,
        );
        assert_eq!(Path::new(res["path"].text()), unicode_target);
        assert_eq!(res["outcome"].text(), expected);
        assert_eq!(fs::read(&default_path).unwrap(), default_bytes);
    }

    // Strictly empty XDG_CONFIG_HOME="" and unset XDG_CONFIG_HOME both use the default profile.
    let removed_empty = report(
        sb.command()
            .env("XDG_CONFIG_HOME", "")
            .args(["disconnect", "opencode", "--json"]),
        0,
    );
    assert_eq!(Path::new(removed_empty["path"].text()), default_path);
    assert_eq!(removed_empty["outcome"].text(), "removed");

    let added_empty = report(
        sb.command()
            .env("XDG_CONFIG_HOME", "")
            .args(["connect", "opencode", "--json"]),
        0,
    );
    assert_eq!(Path::new(added_empty["path"].text()), default_path);
    assert_eq!(added_empty["outcome"].text(), "added");

    let removed_unset = report(
        sb.command()
            .env_remove("XDG_CONFIG_HOME")
            .args(["disconnect", "opencode", "--json"]),
        0,
    );
    assert_eq!(Path::new(removed_unset["path"].text()), default_path);
    assert_eq!(removed_unset["outcome"].text(), "removed");

    // Sibling host env overrides share the same strict non-empty absolute-path check.
    for (host, var, default_rel) in [
        ("claude-code", "CLAUDE_CONFIG_DIR", ".claude.json"),
        ("codex", "CODEX_HOME", ".codex/config.toml"),
        ("github-copilot", "COPILOT_HOME", ".copilot/mcp-config.json"),
    ] {
        for action in ["connect", "disconnect"] {
            let out = output(
                sb.command().env(var, "  ").args([action, host, "--json"]),
                1,
            );
            let stderr = text(&out.stderr);
            assert!(stderr.contains(var), "{stderr}");
            assert!(stderr.contains("absolute path"), "{stderr}");
            assert!(!sb.path(default_rel).exists());
        }
    }
}
