pub mod common;

use common::*;
use std::{fs, process::Stdio};

const STOP: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Finished\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

#[test]
fn bare_non_tty_speaks_only_mcp_and_distinguishes_eof_from_usage_errors() {
    let sb = TempSandbox::new("par01");
    let mut mcp = McpClient::start(&mut sb.command());
    mcp.tools();
    mcp.finish(true);
    let out = output(sb.command().stdin(Stdio::piped()), 1);
    assert!(out.stdout.is_empty());
    assert!(text(&out.stderr).contains("MCP stdio initialization failed"));
    for args in [&["--invalid"][..], &["unknown"], &["mcp", "--bad-option"]] {
        let out = output(sb.command().args(args), 2);
        assert!(out.stdout.is_empty());
        assert!(text(&out.stderr).contains("Usage:"));
    }
}

#[test]
fn run_plan_guide_dispatch_distinct_effects_and_emit_telemetry() {
    for (mode, kind) in [
        ("run", "dispatch_input"),
        ("plan", "preview_action"),
        ("guide", "render_overlay"),
    ] {
        let server = FakeHttpServer::start(move |i, req| {
            if i == 1 {
                assert!(req.body.contains(r#""role":"tool""#));
                return (200, STOP.into());
            }
            assert_eq!(i, 0);
            let action = if mode == "guide" {
                r#"{"circle":{"center":{"x":0.5,"y":0.5},"radius_px":4}}"#
            } else {
                r#"{"kind":"click","x":0.5,"y":0.5}"#
            };
            let args = format!(r#"{{"action":{action}}}"#);
            (200, tool_turn(i, &args, ""))
        });
        let sb = TempSandbox::new(mode);
        let cfg = sb.write(
            "cfg.toml",
            &config("openai-compat", &server.url(), "", "brain"),
        );
        let args = format!(
            "--json --locale zh-CN --hud --hud-monitor HDMI-1 --hud-style compact --session x11 {mode} --observation-json obs.json --max-turns 2 Inspect"
        );
        let doc = report(
            sb.command()
                .arg("--config")
                .arg(cfg)
                .args(LOG)
                .args(args.split(' ')),
            0,
        );
        assert_eq!(doc["mode"].text(), mode);
        assert_eq!(doc["locale"].text(), "zh-CN");
        assert_eq!(doc["hud"]["monitor"].text(), "HDMI-1");
        assert_eq!(doc["hud"]["style"].text(), "compact");
        let eff = doc["effects"].array();
        assert_eq!((eff.len(), eff[0]["kind"].text()), (1, kind));
        let log = rolled_log(&sb);
        for event in ["SessionHeader", "Observation", "ModelActivity", "Effect"] {
            assert!(log.contains(event), "missing {event}");
        }
    }
}

#[test]
fn configuration_requires_v3_and_rejects_retired_keys() {
    let sb = TempSandbox::new("config");
    let cfg = config("openai-compat", "http://127.0.0.1:9", "", "brain");
    let body = cfg.strip_prefix("version = 3\n").unwrap();
    const CFG_CASES: &str = "version = 2||version = Some(2)\n||version = None\nversion = 3|[privacy]\\nprivate_apps = []|[privacy]\nversion = 3|verify = { provider = \"p\" }|[routing].verify\nversion = 3|[shells.claude]\\nroute = \"relay\"|relay\nversion = 3|[boundaries]\\nprotect_password_managers = true|protect_password_managers";
    for row in CFG_CASES.lines() {
        let p: Vec<_> = row.split('|').collect();
        let (ver, extra, exp) = (p[0], p[1].replace("\\n", "\n"), p[2]);
        let err = text(&output(&mut sb.run(&format!("{ver}\n{body}{extra}")), 1).stderr);
        assert!(err.contains(exp), "{err}");
    }
}

#[test]
fn installer_variables_do_not_break_the_configuration() {
    let server = FakeHttpServer::start(|_, _| (200, STOP.into()));
    let sb = TempSandbox::new("installer-env");
    let cfg = config("openai-compat", &server.url(), "", "brain");
    for (key, value) in [
        ("DESKDIVE_VERSION", "v0.6.0-rc4"),
        ("DESKDIVE_INSTALL_DIR", "/opt/deskdive/bin"),
        ("DESKDIVE_BASE_URL", "https://mirror.example/deskdive"),
        ("DESKDIVE_NO_BUILD", "1"),
    ] {
        // The documented override still works next to it.
        let mut cmd = sb.run(&cfg);
        cmd.env(key, value)
            .env("DESKDIVE_CONTROL__TASK_KIND", "plan");
        assert_eq!(report(&mut cmd, 0)["mode"].text(), "plan", "{key}");
    }
    // A misspelled override is still reported and not dropped.
    let mut cmd = sb.run(&cfg);
    cmd.env("DESKDIVE_CONTROLS__TASK_KIND", "plan");
    assert!(text(&output(&mut cmd, 1).stderr).contains("controls"));
}

#[test]
fn process_secret_beats_env_file_and_echoed_credentials_never_reach_output_or_logs() {
    const FILE: &str = "sk-file-test-secret-11111";
    const PROCESS: &str = "sk-process-test-secret-22222";
    let sb = TempSandbox::new("secret");
    let env = sb.write("test.env", &format!("export TEST_KEY=\"{FILE}\"\n"));
    let server = FakeHttpServer::start(|i, req| {
        let key = [FILE, PROCESS, FILE][i];
        assert_eq!(req.headers["authorization"], format!("Bearer {key}"));
        if i == 2 {
            (401, format!(r#"{{"error":"denied {key}"}}"#))
        } else {
            (200, STOP.into())
        }
    });
    let cfg = config(
        "openai-compat",
        &server.url(),
        "api_key_env = \"TEST_KEY\"",
        "brain",
    );
    for (override_env, code) in [(false, 0), (true, 0), (false, 1)] {
        let mut cmd = sb.run(&cfg);
        cmd.env("DESKDIVE_ENV_FILE", &env).args(LOG);
        if override_env {
            cmd.env("TEST_KEY", PROCESS);
        }
        let out = output(&mut cmd, code);
        let stderr = text(&out.stderr);
        if code == 1 {
            assert!(stderr.contains("[REDACTED]"), "{stderr}");
        }
        for text in [text(&out.stdout), stderr, rolled_log(&sb)] {
            assert!(!text.contains(FILE) && !text.contains(PROCESS));
        }
    }
}

#[test]
fn session_backend_is_read_only_on_import_and_persisted_only_for_live_sessions() {
    let sb = TempSandbox::new("backend");
    let server = FakeHttpServer::start(|_, _| (200, STOP.into()));
    let cfg = config("openai-compat", &server.url(), "", "brain");
    let pref = sb.path("XDG_STATE_HOME/deskdive/session_backend");
    let imported = report(sb.run(&cfg).args(["--session", "wayland"]), 0);
    assert_eq!(imported["native_wayland"], Json::Bool(true));
    assert!(!pref.exists());
    for (args, wayland) in [
        (&["--session", "wayland"][..], true),
        (&[][..], true),
        (&["--forget-session"][..], false),
    ] {
        let doc = report(sb.command().args(args).args(["--json", "doctor"]), 0);
        assert_eq!(doc["display"]["native_wayland"], Json::Bool(wayland));
        if wayland {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let dir = fs::metadata(pref.parent().unwrap()).unwrap();
                assert_eq!(dir.permissions().mode() & 0o777, 0o700);
            }
            let forgotten = report(sb.run(&cfg).arg("--forget-session"), 0);
            assert_eq!(forgotten["native_wayland"], Json::Bool(false));
            assert_eq!(fs::read_to_string(&pref).unwrap(), "wayland");
        } else {
            assert!(!pref.exists());
        }
    }
}

fn rejected(sb: &TempSandbox, fixture: &str, reason: &str) {
    let file = sb.write("invalid.json", fixture);
    let out = output(
        sb.command().args(["mcp", "--observation-json"]).arg(file),
        1,
    );
    let err = text(&out.stderr);
    assert!(
        err.contains("invalid --observation-json") && err.contains(reason),
        "{err}"
    );
    assert!(out.stdout.is_empty());
}

#[test]
fn fd01_rejects_unknown_authority_and_invalid_geometry_before_mcp_startup() {
    let sb = TempSandbox::new("fd01");
    let good = valid_jpeg_observation_json();
    rejected(&sb, "[]", "expected an object");
    for key in ["unexpected", "live_authority", "semantics"] {
        rejected(
            &sb,
            &good.replacen('{', &format!(r#"{{"{key}":true,"#), 1),
            key,
        );
    }
    const CASES: &str = "\"id\":1|\"id\":1,\"id\":98|duplicate field\n\"roi\":null|\"roi\":[0,0,1,1]|expected an object\n\"mono_us\":1000|\"mono_us\":1,\"extra\":2|unknown field\n\"width\":16|\"width\":16,\"width\":8|duplicate field\n\"width\":16|\"width\":0|transform\n\"height\":16|\"height\":0|transform\n1.0|0.0|scale factor\n\"roi\":null|\"roi\":{\"x\":15,\"y\":0,\"width\":2,\"height\":1}|ROI\n\"roi\":null|\"roi\":{\"x\":0,\"y\":0,\"width\":0,\"height\":1}|ROI\n],\"width\":16|],\"width\":0|encoded dimensions\n],\"width\":16|],\"width\":8|JPEG\n],\"width\":16,\"height\":16|],\"width\":16,\"height\":0|encoded dimensions";
    for row in CASES.lines() {
        let p: Vec<_> = row.split('|').collect();
        rejected(&sb, &good.replacen(p[0], p[1], 1), p[2]);
    }
    let (before, rest) = good.split_once("\"bytes\":[").unwrap();
    let (_, after) = rest.split_once(']').unwrap();
    // Corrupt DQT, DHT, SOF precision/sampling/table index and baseline SOS individually.
    const BAD_BYTES: &str = "43:16 112:32 113:255 190:0 197:5 198:1 198:4 211:68 217:62";
    for pair in BAD_BYTES.split(' ') {
        let (idx, val) = pair.split_once(':').unwrap();
        let (index, value): (usize, u8) = (idx.parse().unwrap(), val.parse().unwrap());
        let mut jpeg = VALID_16X16_JPEG.to_vec();
        jpeg[index] = value;
        rejected(&sb, &format!("{before}\"bytes\":{jpeg:?}{after}"), "JPEG");
    }
    for (data, reason) in [
        ("", "encoded bytes"),
        ("0", "JPEG"),
        ("255,216,255,224,0,1,255,217", "JPEG"),
    ] {
        rejected(&sb, &format!("{before}\"bytes\":[{data}]{after}"), reason);
    }
    rejected(&sb, &good.replace(",255,217]", "]"), "JPEG");
    let o = good.replace("0,\"virtual_y\":0", "-32,\"virtual_y\":12");
    let r = |x: &str| o.replace("null,\"base", &format!("{x},\"base"));
    rejected(&sb, &r(r#"{"x":0,"y":0,"width":4,"height":4}"#), "ROI");
    let f = sb.write("o.json", &r(r#"{"x":-31,"y":13,"width":2,"height":2}"#));
    McpClient::start(sb.command().args(["mcp", "--observation-json"]).arg(f)).finish(true);
}

#[test]
fn fd01_rejects_more_than_eight_mib_of_encoded_data() {
    // Add complete JPEG comment segments after the start-of-image marker.
    let sb = TempSandbox::new("size");
    let comment = format!("255,254,255,255,{}", "0,".repeat(65533));
    let huge = valid_jpeg_observation_json().replacen(
        "255,216,",
        &format!("255,216,{}", comment.repeat(128)),
        1,
    );
    rejected(&sb, &huge, "8 MiB");
}

#[test]
fn invalid_tool_arguments_return_recoverable_error_and_emit_duration_ms() {
    let server = FakeHttpServer::start(|i, req| {
        if i == 2 {
            return (200, STOP.into());
        }
        if i == 1 {
            assert!(req.body.contains("invalid_tool_arguments"));
            assert!(req.body.contains(r#""role":"tool""#));
        }
        let action = if i == 0 {
            r#"{"kind":"click"}"#
        } else {
            r#"{"kind":"click","x":0.5,"y":0.5}"#
        };
        let args = format!(r#"{{"action":{action}}}"#);
        (200, tool_turn(i, &args, ""))
    });
    let sb = TempSandbox::new("recover");
    let cfg = config("openai-compat", &server.url(), "", "brain");
    let doc = report(sb.run(&cfg).args(LOG), 0);
    assert_eq!(doc["turns_executed"].uint(), 3);
    assert_eq!(doc["effects"].array().len(), 1);
    assert!(rolled_log(&sb).contains("duration_ms"));
}

const CLICK: &str = r#"{"action":{"kind":"click","x":0.5,"y":0.5}}"#;

#[test]
fn consecutive_brain_decode_errors_reset_on_a_valid_proposal() {
    let (tx, rx) = std::sync::mpsc::channel();
    let server = FakeHttpServer::start(move |i, _| {
        tx.send(i).unwrap();
        let turn = match i {
            3 => tool_turn(i, CLICK, ""),
            0 | 4 => tool_turn(i, "[]", "")
                .replace("desktop_act", "desktop_observe")
                .replace(r#""[]""#, "[]"),
            1 | 5 => tool_turn(i, CLICK, "").replace("desktop_act", "unknown_tool"),
            _ => tool_turn(i, "{", ""),
        };
        (200, turn)
    });
    let sb = TempSandbox::new("decode");
    let cfg = config("openai-compat", &server.url(), "", "brain");
    let out = output(&mut sb.run_for(&cfg, "9", "Inspect"), 1);
    assert_eq!(rx.try_iter().count(), 8);
    assert!(text(&out.stderr).contains("4 consecutive invalid tool calls"));
}

#[test]
fn http_session_sanitizes_bad_args_dedups_images_and_folds_history() {
    let server = FakeHttpServer::start(|i, req| {
        let body = json(&req.body);
        let history = body["messages"].array();
        let calls: Vec<_> = history
            .iter()
            .filter(|m| m.get("tool_calls").is_some())
            .collect();
        if i == 1 || i == 2 {
            assert_eq!(calls.len(), i);
            for msg in &calls {
                assert_eq!(
                    msg["tool_calls"].array()[0]["function"]["arguments"].text(),
                    "{}"
                );
                assert!(msg.get("reasoning_content").is_none());
            }
            assert!(req.body.contains("invalid_tool_arguments"));
        }
        if i == 3 {
            assert_eq!(req.body.matches("data:image/").count(), 2);
            assert_eq!(calls[2]["reasoning_content"].text(), "early-think-marker");
            // Reasoning became active after two tool turns without it.
            assert_eq!(calls[0]["reasoning_content"].text(), "");
        }
        if i == 8 || i == 13 {
            assert_eq!(req.body.matches("data:image/").count(), 3);
            assert!(!calls.is_empty());
            for msg in calls {
                let call = &msg["tool_calls"].array()[0];
                let expected = if call["id"].text() == "c2" {
                    "early-think-marker"
                } else {
                    ""
                };
                assert_eq!(msg["reasoning_content"].text(), expected);
                if !matches!(call["id"].text(), "c0" | "c1") {
                    assert_eq!(call["function"]["arguments"].text(), CLICK);
                }
            }
        }
        if i == 13 {
            assert!(req.body.contains("Fold and sanitize"));
            assert!(!req.body.contains("early-think-marker"));
            let digest = history
                .iter()
                .position(|m| {
                    m.get("content").is_some_and(
                        |c| matches!(c, Json::Str(t) if t.starts_with("[Context digest:")),
                    )
                })
                .unwrap();
            let roles: Vec<_> = history[digest - 1..]
                .iter()
                .map(|m| m["role"].text())
                .collect();
            assert_eq!(&roles[..4], ["user", "assistant", "user", "assistant"]);
            for pair in roles.windows(2) {
                if pair[1] == "tool" {
                    assert!(matches!(pair[0], "assistant" | "tool"));
                } else {
                    assert_ne!(pair[0], pair[1]);
                }
            }
            return (200, STOP.into());
        }
        let args = match i {
            0 => "{bad",
            1 => "[]",
            _ => CLICK,
        };
        let think = if i == 2 {
            r#""reasoning_content":"early-think-marker","#
        } else {
            ""
        };
        (200, tool_turn(i, args, think))
    });
    let sb = TempSandbox::new("fold");
    let cfg = config("openai-compat", &server.url(), "", "brain");
    let doc = report(&mut sb.run_for(&cfg, "20", "Fold and sanitize"), 0);
    assert_eq!(doc["turns_executed"].uint(), 14);
    assert_eq!(doc["effects"].array().len(), 11);
}

#[test]
fn advisory_decider_falls_back_on_transport_empty_and_decode_errors() {
    for topology in ["brain_only", "split"] {
        let server = FakeHttpServer::start(move |i, req| {
            let body = json(&req.body);
            if topology == "split" && i == 10 {
                assert_eq!(body["model"].text(), "actor");
                return (200, STOP.into());
            }
            assert_eq!(body["model"].text(), ["decider", "brain"][i % 2]);
            assert_eq!(body.get("tools").is_none(), i % 2 == 0);
            if i % 2 == 0 {
                assert!(body.get("tool_choice").is_none());
                assert!(req.body.contains(&format!("obs_id={} epoch=0", i / 2 + 1)));
            }
            assert_eq!(req.body.contains("Check the title"), i == 1);
            assert_eq!(req.body.contains("Non-authoritative advice"), i == 1);
            assert!(!req.body.contains("discard me"));
            assert!(!req.body.contains("invalid_tool_arguments"));
            match i {
                0 => (200, STOP.replace("Finished", "Check the title")),
                2 => (500, r#"{"error":"unavailable"}"#.into()),
                4 => (200, STOP.replace("Finished", " ")),
                6 => (200, tool_turn(i, "{", r#""content":"discard me","#)),
                8 => (200, tool_turn(i, CLICK, r#""content":"discard me","#)),
                1 | 3 | 5 | 7 => (200, tool_turn(i, CLICK, "")),
                9 => (200, STOP.into()),
                _ => panic!("unexpected request {i}"),
            }
        });
        let sb = TempSandbox::new("decider");
        let url = server.url();
        let mut cfg = format!(
            "version = 3\nproviders.b={{kind=\"openai-compat\", endpoint=\"{url}\", model=\"brain\"}}\nproviders.d={{kind=\"openai-compat\", endpoint=\"{url}\", model=\"decider\", extra_body={{tools=[],tool_choice=\"auto\"}}}}\nproviders.a={{kind=\"openai-compat\", endpoint=\"{url}\", model=\"actor\"}}\n[routing]\ntopology=\"{topology}\"\nbrain={{provider=\"b\"}}\ndecider={{provider=\"d\"}}\n"
        );
        if topology == "split" {
            cfg.push_str("actor={provider=\"a\"}\n");
        }
        let out = output(&mut sb.run_for(&cfg, "5", "Inspect"), 0);
        let doc = json(str_out(&out.stdout));
        assert_eq!(doc["effects"].array().len(), 4);
        assert_eq!(doc["turns_executed"].uint(), 5);
        assert_eq!(doc["text"].text(), "Finished");
        let n = text(&out.stderr)
            .lines()
            .filter(|s| s.contains("WARN") && s.contains("deskdive::decider"))
            .count();
        assert_eq!(n, 4);
    }
}

#[test]
fn control_budget_knobs_validate_and_cap_decode_errors() {
    let sb = TempSandbox::new("budgets");
    for (t, k) in [(8, 8), (4, 1)] {
        let opt = format!("[control]\ncontext_fold_trigger={t}\ncontext_retain_tail={k}\n");
        let bad = config("openai-compat", "http://127.0.0.1:9", &opt, "brain");
        let err = output(&mut sb.run_for(&bad, "1", "bad"), 1);
        assert!(text(&err.stderr).contains("context_retain_tail"));
    }
    let srv = FakeHttpServer::start(|i, _| (200, tool_turn(i, "{bad", "")));
    let opt = "[control]\ncontext_fold_trigger=10\ncontext_retain_tail=4\nimage_keep_recent=1\ndecode_error_limit=2\n";
    let cfg = config("openai-compat", &srv.url(), opt, "brain");
    let err = output(&mut sb.run_for(&cfg, "5", "cap"), 1);
    assert!(text(&err.stderr).contains("aborted after 2 consecutive"));
}
