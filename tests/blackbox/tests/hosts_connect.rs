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

#[test]
fn codex_edits_stay_inside_the_deskdive_tables() {
    const TAIL: &str = "# My skills\n[[skills.config]]\npath = \"/a/SKILL.md\"\nenabled = false\n\n[profiles.fast]\nmodel = \"gpt-5\"\n";
    let sb = TempSandbox::new("codex-tables");
    let path = sb.write("codex.toml", "model = \"gpt-5\"\n");
    let edit = |action: &str| {
        let mut cmd = sb.command();
        cmd.args(["--json", action, "codex", "--host-config"])
            .arg(&path);
        let outcome = report(&mut cmd, 0)["outcome"].text().to_owned();
        (outcome, fs::read_to_string(&path).unwrap())
    };
    let own = edit("connect").1;

    // An entry of an older version has no `env_vars`: the line goes back into our own table.
    if let Some(env) = own.lines().find(|l| l.starts_with("env_vars")) {
        let current = format!("{own}\n{TAIL}");
        fs::write(&path, current.replace(&format!("{env}\n"), "")).unwrap();
        assert_eq!(edit("connect"), ("updated".into(), current));
    }

    // The table under ours goes with it, the tables of the user stay.
    let env = "[mcp_servers.deskdive.env]\nRUST_LOG = \"warn\"\n";
    fs::write(&path, format!("{own}\n{env}\n{TAIL}")).unwrap();
    let left = format!("model = \"gpt-5\"\n\n{TAIL}");
    assert_eq!(edit("disconnect"), ("removed".into(), left));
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
