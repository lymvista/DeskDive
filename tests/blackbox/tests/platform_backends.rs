//! Black-Box Tests: Wayland `workflow` honest refusal,
//! `--session`/`--forget-session` persistence, `--hud*` CLI flags & headless
//! GUI isolation, `update.block`/`update.semantic_action`, and headless input refusal.
//!
//! Zero internal `deskdive-*` crate imports are permitted here.

mod common;

use common::{
    FakeHttpServer, FakeResponse, JsonVal, TempSandbox, find_rolling_log_file, run_cmd,
    sample_observation_json,
};
use std::fs;

fn write_brain_only_config(sb: &TempSandbox, name: &str, base_url: &str) -> std::path::PathBuf {
    sb.write(
        name,
        &format!(
            r#"
version = 3

[providers.p]
kind = "openai-compat"
endpoint = "{base_url}/v1"
model = "platform-test"

[routing]
topology = "brain_only"
brain = {{ provider = "p" }}
"#
        ),
    )
}

#[test]
fn wayland_workflow_honest_refusal_and_x11_workflow_success() {
    let server = FakeHttpServer::start(|_idx, req| {
        let body = req.json_body();
        let msgs = body
            .get("messages")
            .and_then(JsonVal::as_array)
            .expect("messages array");
        let is_tool_followup = msgs
            .iter()
            .any(|m| m.get("role").and_then(JsonVal::as_str) == Some("tool"));
        if is_tool_followup {
            return FakeResponse::sse(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Workflow turn done.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            );
        }
        let wf_args = r#"{"coordinates":"source_normalized","workflow":{"steps":[{"kind":"move","x":0.25,"y":0.25},{"kind":"click","x":0.25,"y":0.25}],"checkpoints":[1]}}"#;
        let esc_args = wf_args.replace('"', "\\\"");
        FakeResponse::sse(format!(
            "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"wf_1\",\"type\":\"function\",\"function\":{{\"name\":\"desktop_act\",\"arguments\":\"{esc_args}\"}}}}]}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
        ))
    });

    let sb = TempSandbox::new("wayland_workflow");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", false));
    let cfg = write_brain_only_config(&sb, "deskdive.toml", &server.base_url());

    // 1. `--session wayland` -> honest refusal of guarded `workflow` (`foreground_pin = true`).
    let mut cmd_wl = sb.command();
    cmd_wl
        .arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("--session")
        .arg("wayland")
        .arg("run")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--max-turns")
        .arg("2")
        .arg("--task")
        .arg("Run guarded workflow on Wayland");
    let out_wl = run_cmd(cmd_wl);
    assert!(
        out_wl.status.success(),
        "wayland workflow run failed: {}",
        String::from_utf8_lossy(&out_wl.stderr)
    );
    let rep_wl =
        JsonVal::parse(&String::from_utf8_lossy(&out_wl.stdout)).expect("valid JSON output");
    assert_eq!(
        rep_wl.get("native_wayland").and_then(JsonVal::as_bool),
        Some(true)
    );
    let wl_effects = rep_wl
        .get("effects")
        .and_then(JsonVal::as_array)
        .expect("effects array");
    assert!(
        wl_effects.is_empty(),
        "Wayland workflow refusal must produce zero settled effects, got: {wl_effects:?}"
    );

    let reqs = server.requests();
    assert_eq!(reqs.len(), 2);
    let turn2_body = reqs[1].json_body();
    let turn2_msgs = turn2_body
        .get("messages")
        .and_then(JsonVal::as_array)
        .expect("turn 2 messages");
    let tool_msg = turn2_msgs
        .iter()
        .find(|m| m.get("role").and_then(JsonVal::as_str) == Some("tool"))
        .expect("tool result message");
    let tool_text = tool_msg
        .get("content")
        .and_then(JsonVal::as_str)
        .expect("tool result string");
    let tool_json = JsonVal::parse(tool_text).expect("tool result JSON");
    assert_eq!(tool_json.get("ok").and_then(JsonVal::as_bool), Some(false));
    let summary = tool_json
        .get("summary")
        .and_then(JsonVal::as_str)
        .unwrap_or("");
    assert!(
        summary.contains("Wayland") && summary.contains("unsupported"),
        "expected honest Wayland workflow refusal summary, got: {summary:?}"
    );

    // 2. `--session x11` -> same guarded `workflow` succeeds in fixture mode.
    let mut cmd_x11 = sb.command();
    cmd_x11
        .arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("--session")
        .arg("x11")
        .arg("run")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--max-turns")
        .arg("2")
        .arg("--task")
        .arg("Run guarded workflow on X11");
    let out_x11 = run_cmd(cmd_x11);
    assert!(
        out_x11.status.success(),
        "x11 workflow run failed: {}",
        String::from_utf8_lossy(&out_x11.stderr)
    );
    let rep_x11 =
        JsonVal::parse(&String::from_utf8_lossy(&out_x11.stdout)).expect("valid JSON output");
    assert_eq!(
        rep_x11.get("native_wayland").and_then(JsonVal::as_bool),
        Some(false)
    );
    let x11_effects = rep_x11
        .get("effects")
        .and_then(JsonVal::as_array)
        .expect("effects array");
    assert_eq!(
        x11_effects.len(),
        2,
        "expected 2 workflow steps settled on X11, got: {x11_effects:?}"
    );
    assert!(
        x11_effects
            .last()
            .and_then(|e| e.get("sequence"))
            .and_then(|s| s.get("foreground_pin"))
            .and_then(JsonVal::as_bool)
            == Some(true),
        "expected workflow sequence foreground_pin=true on settled effect: {x11_effects:?}"
    );
}

#[test]
fn session_backend_persistence_and_forget_session() {
    let server = FakeHttpServer::start(|_idx, _req| {
        FakeResponse::sse(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Ok.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
        )
    });

    let sb = TempSandbox::new("session_pref");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", false));
    let cfg = write_brain_only_config(&sb, "deskdive.toml", &server.base_url());
    let pref_file = sb.path("xdg_state/deskdive/session_backend");

    // 1. `--session wayland` persists preference file.
    let mut cmd1 = sb.command();
    cmd1.arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("--session")
        .arg("wayland")
        .arg("plan")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--task")
        .arg("Persist wayland");
    let out1 = run_cmd(cmd1);
    assert!(out1.status.success());
    let rep1 = JsonVal::parse(&String::from_utf8_lossy(&out1.stdout)).expect("json1");
    assert_eq!(
        rep1.get("native_wayland").and_then(JsonVal::as_bool),
        Some(true)
    );
    assert_eq!(
        fs::read_to_string(&pref_file).ok().as_deref(),
        Some("wayland")
    );

    // 2. Subsequent invocation without `--session` honors persisted `wayland`.
    let mut cmd2 = sb.command();
    cmd2.arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("plan")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--task")
        .arg("Read persisted wayland");
    let out2 = run_cmd(cmd2);
    assert!(out2.status.success());
    let rep2 = JsonVal::parse(&String::from_utf8_lossy(&out2.stdout)).expect("json2");
    assert_eq!(
        rep2.get("native_wayland").and_then(JsonVal::as_bool),
        Some(true)
    );

    // 3. `--forget-session` removes file and falls back to env (`WAYLAND_DISPLAY` removed -> false).
    let mut cmd3 = sb.command();
    cmd3.arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("--forget-session")
        .arg("plan")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--task")
        .arg("Forget persisted session");
    let out3 = run_cmd(cmd3);
    assert!(out3.status.success());
    let rep3 = JsonVal::parse(&String::from_utf8_lossy(&out3.stdout)).expect("json3");
    assert_eq!(
        rep3.get("native_wayland").and_then(JsonVal::as_bool),
        Some(false)
    );
    assert!(
        !pref_file.exists(),
        "--forget-session must delete session_backend file"
    );
}

#[test]
fn hud_flags_and_headless_overlay_isolation() {
    let server = FakeHttpServer::start(|_idx, req| {
        let body = req.json_body();
        let msgs = body
            .get("messages")
            .and_then(JsonVal::as_array)
            .expect("messages");
        let is_tool_followup = msgs
            .iter()
            .any(|m| m.get("role").and_then(JsonVal::as_str) == Some("tool"));
        if is_tool_followup {
            return FakeResponse::sse(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Overlay done.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            );
        }
        let ann = r#"{"action":{"kind":"annotate","shapes":[{"kind":"circle","x":0.5,"y":0.5,"radius_px":18},{"kind":"arrow","from":[0.1,0.2],"to":[0.8,0.9]},{"kind":"label","x":0.3,"y":0.4,"text":"Target"},{"kind":"box","x":10,"y":20,"width":100,"height":50}]}}"#;
        let esc = ann.replace('"', "\\\"");
        FakeResponse::sse(format!(
            "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"ov_1\",\"type\":\"function\",\"function\":{{\"name\":\"desktop_act\",\"arguments\":\"{esc}\"}}}}]}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
        ))
    });

    let sb = TempSandbox::new("hud_headless");
    let cfg = write_brain_only_config(&sb, "deskdive.toml", &server.base_url());
    let log_dir = sb.path("logs");
    fs::create_dir_all(&log_dir).expect("create logs dir");
    let log_arg = log_dir.join("hud_headless.jsonl");

    // Do NOT pass `--observation-json`: with DISPLAY and WAYLAND_DISPLAY removed by TempSandbox,
    // `guide --hud` must cleanly skip `winit` initialization and complete without crashing.
    let mut cmd = sb.command();
    cmd.arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("--hud")
        .arg("--hud-anchor")
        .arg("top-left")
        .arg("--hud-style")
        .arg("minimal")
        .arg("--hud-monitor")
        .arg("DP-1")
        .arg("--hud-scale")
        .arg("1.25")
        .arg("--hud-top-offset")
        .arg("12")
        .arg("--skin")
        .arg("frost")
        .arg("--log")
        .arg("deskdive::telemetry=info")
        .arg("--log-format")
        .arg("jsonl")
        .arg("--log-file")
        .arg(&log_arg)
        .arg("guide")
        .arg("--max-turns")
        .arg("2")
        .arg("--task")
        .arg("Annotate target");
    #[cfg(not(target_os = "linux"))]
    {
        let obs_path = sb.write("obs.json", &sample_observation_json("null", false));
        cmd.arg("--observation-json").arg(&obs_path);
    }

    let out = run_cmd(cmd);
    assert!(
        out.status.success(),
        "headless guide --hud failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rep = JsonVal::parse(&String::from_utf8_lossy(&out.stdout)).expect("valid JSON output");
    assert_eq!(rep.get("mode").and_then(JsonVal::as_str), Some("guide"));
    let hud = rep.get("hud").expect("hud object");
    assert_eq!(hud.get("enabled").and_then(JsonVal::as_bool), Some(true));
    assert_eq!(
        hud.get("anchor").and_then(JsonVal::as_str),
        Some("top-left")
    );
    assert_eq!(hud.get("style").and_then(JsonVal::as_str), Some("minimal"));
    assert_eq!(hud.get("monitor").and_then(JsonVal::as_str), Some("DP-1"));
    assert_eq!(hud.get("scale").and_then(JsonVal::as_f64), Some(1.25));
    assert_eq!(hud.get("top_offset").and_then(JsonVal::as_f64), Some(12.0));
    assert_eq!(hud.get("skin").and_then(JsonVal::as_str), Some("frost"));

    let effects = rep
        .get("effects")
        .and_then(JsonVal::as_array)
        .expect("effects");
    assert_eq!(effects.len(), 1);
    assert_eq!(
        effects[0].get("kind").and_then(JsonVal::as_str),
        Some("render_overlay")
    );

    let rolled = find_rolling_log_file(&log_dir, "hud_headless.jsonl").expect("telemetry log");
    let raw = fs::read_to_string(rolled).expect("read telemetry log");
    assert!(raw.contains("SessionHeader"));
    assert!(raw.contains("Unavailable"));
}

#[test]
fn update_block_semantic_action_and_headless_input_refusal() {
    let server = FakeHttpServer::start(|_idx, req| {
        let body = req.json_body();
        let msgs = body
            .get("messages")
            .and_then(JsonVal::as_array)
            .expect("messages");
        let is_tool_followup = msgs
            .iter()
            .any(|m| m.get("role").and_then(JsonVal::as_str) == Some("tool"));
        if is_tool_followup {
            return FakeResponse::sse(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Settled.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            );
        }
        let is_headless_click = msgs
            .iter()
            .any(|m| common::message_contains_text(m, "HEADLESS_CLICK"));
        if is_headless_click {
            let click_args = r#"{"action":{"kind":"click","x":0.5,"y":0.5}}"#.replace('"', "\\\"");
            return FakeResponse::sse(format!(
                "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"hc_1\",\"type\":\"function\",\"function\":{{\"name\":\"desktop_act\",\"arguments\":\"{click_args}\"}}}}]}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
            ));
        }

        let blk = r#"{"update":{"block":{"steps":[{"kind":"move","x":0.2,"y":0.2},{"kind":"click","x":0.2,"y":0.2}],"timing":[{"offset_ms":0,"expiry_ms":1000},{"offset_ms":50,"expiry_ms":2000}]}}}"#
            .replace('"', "\\\"");
        let sem = r#"{"update":{"semantic_action":{"intent":"focus_window","target":"Terminal","expected_effect":"focused"}}}"#
            .replace('"', "\\\"");
        FakeResponse::sse(format!(
            "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"b1\",\"type\":\"function\",\"function\":{{\"name\":\"desktop_act\",\"arguments\":\"{blk}\"}}}},{{\"index\":1,\"id\":\"s1\",\"type\":\"function\",\"function\":{{\"name\":\"desktop_act\",\"arguments\":\"{sem}\"}}}}]}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
        ))
    });

    let sb = TempSandbox::new("block_semantic");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", false));
    let cfg = write_brain_only_config(&sb, "deskdive.toml", &server.base_url());

    // 1. `update.block` + `update.semantic_action` in fixture mode.
    let mut cmd_fx = sb.command();
    cmd_fx
        .arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("run")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--max-turns")
        .arg("2")
        .arg("--task")
        .arg("Block and semantic");
    let out_fx = run_cmd(cmd_fx);
    assert!(
        out_fx.status.success(),
        "block/semantic failed: {}",
        String::from_utf8_lossy(&out_fx.stderr)
    );
    let rep_fx = JsonVal::parse(&String::from_utf8_lossy(&out_fx.stdout)).expect("valid JSON");
    let effects_fx = rep_fx
        .get("effects")
        .and_then(JsonVal::as_array)
        .expect("effects");
    assert_eq!(
        effects_fx.len(),
        3,
        "expected 2 block steps + 1 semantic effect"
    );
    assert_eq!(
        effects_fx[1]
            .get("sequence")
            .and_then(|s| s.get("foreground_pin"))
            .and_then(JsonVal::as_bool),
        Some(false)
    );
    assert_eq!(
        effects_fx[2].get("kind").and_then(JsonVal::as_str),
        Some("dispatch_semantic")
    );
    assert_eq!(
        effects_fx[2]
            .get("semantic")
            .and_then(|s| s.get("target"))
            .and_then(JsonVal::as_str),
        Some("Terminal")
    );

    // 2. Non-fixture headless mode (no display server) honestly rejects synthetic `click`.
    #[cfg(target_os = "linux")]
    {
        let mut cmd_hl = sb.command();
        cmd_hl
            .arg("--config")
            .arg(&cfg)
            .arg("--json")
            .arg("run")
            .arg("--max-turns")
            .arg("2")
            .arg("--task")
            .arg("HEADLESS_CLICK");
        let out_hl = run_cmd(cmd_hl);
        assert!(
            out_hl.status.success(),
            "headless click run failed: {}",
            String::from_utf8_lossy(&out_hl.stderr)
        );
        let rep_hl = JsonVal::parse(&String::from_utf8_lossy(&out_hl.stdout)).expect("valid JSON");
        let effects_hl = rep_hl
            .get("effects")
            .and_then(JsonVal::as_array)
            .expect("effects");
        assert_eq!(effects_hl.len(), 1);
        let rejected_reason = effects_hl[0]
            .get("disposition")
            .and_then(|d| d.get("rejected"))
            .and_then(|r| r.get("reason"))
            .and_then(JsonVal::as_str)
            .unwrap_or("");
        assert!(
            rejected_reason.contains("display server"),
            "expected honest headless display server rejection, got: {rejected_reason:?}"
        );
    }
}

#[test]
fn non_http_topologies_fail_honestly_on_closed_ws_port() {
    let sb = TempSandbox::new("duplex_closed_port");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", false));

    let closed_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        listener.local_addr().expect("local_addr").port()
    };

    for (name, toml_body) in [
        (
            "hybrid.toml",
            format!(
                r#"
version = 3
[providers.d]
kind = "minicpm-o-realtime"
endpoint = "ws://127.0.0.1:{closed_port}/v1/realtime?mode=omni"
model = "MiniCPM-o-5.5"
[providers.b]
kind = "openai-compat"
endpoint = "http://127.0.0.1:9/v1"
model = "qwen4"
[routing]
topology = "hybrid"
duplex = {{ provider = "d" }}
brain = {{ provider = "b" }}
"#
            ),
        ),
        (
            "full_duplex.toml",
            format!(
                r#"
version = 3
[providers.d]
kind = "openai-realtime"
endpoint = "ws://127.0.0.1:{closed_port}/v1/realtime?duplex=1"
model = "venus-omni"
[routing]
topology = "full_duplex"
duplex = {{ provider = "d" }}
"#
            ),
        ),
    ] {
        let cfg = sb.write(name, &toml_body);
        let mut cmd = sb.command();
        cmd.arg("--config")
            .arg(&cfg)
            .arg("run")
            .arg("--observation-json")
            .arg(&obs_path)
            .arg("--task")
            .arg("Check topology error");
        let out = run_cmd(cmd);
        assert!(
            !out.status.success(),
            "expected honest WS connection failure for `{name}`"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stderr_lower = stderr.to_ascii_lowercase();
        assert!(
            stderr_lower.contains("connection refused")
                || stderr_lower.contains("actively refused")
                || stderr_lower.contains("10061"),
            "expected genuine WS connection refused diagnostic for `{name}`, got: {stderr}"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_text_action_plans_hardware_keycodes_and_unicode_fallback() {
    const SHIFT_VK: u64 = 0x38;
    const SHIFT_FLAG: u64 = 0x0002_0000;
    let esc_json = |s: &str| {
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
            .replace('\t', "\\t")
    };
    let all_ascii: String = (0x20u8..=0x7Eu8).map(char::from).collect();
    let all_ascii_srv = all_ascii.clone();
    let server = FakeHttpServer::start(move |_idx, req| {
        let body = req.json_body();
        let msgs = body.get("messages").and_then(JsonVal::as_array).unwrap();
        let has = |t: &str| msgs.iter().any(|m| common::message_contains_text(m, t));
        let text = match () {
            _ if has("REPRO") => "12*34=",
            _ if has("ASCII") => &all_ascii_srv,
            _ if has("WS") => "\t\n\r\n\r ",
            _ => "Hi caf\u{00e9} \u{1f980}",
        };
        let esc = esc_json(&format!(
            "{{\"action\":{{\"kind\":\"text\",\"value\":\"{}\"}}}}",
            esc_json(text)
        ));
        FakeResponse::sse(format!(
            "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"t1\",\"type\":\"function\",\"function\":{{\"name\":\"desktop_act\",\"arguments\":\"{esc}\"}}}}]}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
        ))
    });

    let sb = TempSandbox::new("macos_text_keycodes");
    let obs = sb.write("obs.json", &sample_observation_json("null", false));
    let cfg = write_brain_only_config(&sb, "deskdive.toml", &server.base_url());
    let capture = |tag: &str| -> Vec<(String, u64, u64, String)> {
        let log_dir = sb.path(&format!("logs_{tag}"));
        fs::create_dir_all(&log_dir).unwrap();
        let mut cmd = sb.command();
        cmd.args(["--config", cfg.to_str().unwrap(), "--json"])
            .args(["--log", "deskdive::macos_input=debug"])
            .args(["--log-format", "jsonl"])
            .args(["--log-file", log_dir.join("trace.jsonl").to_str().unwrap()])
            .args(["plan", "--observation-json", obs.to_str().unwrap()])
            .args(["--max-turns", "1", "--task", tag]);
        let out = run_cmd(cmd);
        assert!(
            out.status.success(),
            "{tag}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        fs::read_to_string(find_rolling_log_file(&log_dir, "trace.jsonl").unwrap())
            .unwrap()
            .lines()
            .filter_map(|l| {
                let f = JsonVal::parse(l).ok()?.get("fields")?.clone();
                (f.get("event")?.as_str()? == "MacOsTextCgEvent").then(|| {
                    (
                        f.get("kind").unwrap().as_str().unwrap().into(),
                        f.get("virtual_key").unwrap().as_f64().unwrap() as u64,
                        f.get("flags").unwrap().as_f64().unwrap() as u64,
                        f.get("unicode").unwrap().as_str().unwrap().into(),
                    )
                })
            })
            .collect()
    };

    let ev = |k: &str, vk: u64, fl: u64, u: &str| (k.to_string(), vk, fl, u.to_string());
    let key = |vk: u64| [ev("key_down", vk, 0, ""), ev("key_up", vk, 0, "")];
    let skey = |vk: u64| {
        [
            ev("flags_changed", SHIFT_VK, SHIFT_FLAG, ""),
            ev("key_down", vk, SHIFT_FLAG, ""),
            ev("key_up", vk, SHIFT_FLAG, ""),
            ev("flags_changed", SHIFT_VK, 0, ""),
        ]
    };
    let uni = |h: &str| [ev("unicode_down", 0, 0, h), ev("unicode_up", 0, 0, h)];

    // 1. Exact #440 Calculator repro: "12*34=" -> hardware keycodes + balanced Shift around '*'.
    let mut exp_repro: Vec<_> = [0x12, 0x13].into_iter().flat_map(key).collect();
    exp_repro.extend(
        skey(0x1C)
            .into_iter()
            .chain([0x14, 0x15, 0x18].into_iter().flat_map(key)),
    );
    assert_eq!(capture("REPRO"), exp_repro);

    // 2. Full printable ASCII (0x20..=0x7E): zero Unicode fallback, only 'A'/'a' use keycode 0.
    let ascii = capture("ASCII");
    assert!(!ascii.iter().any(|(k, ..)| k.starts_with("unicode")));
    let (mut idx, mut zero_vks, mut vks) = (0usize, Vec::new(), std::collections::BTreeMap::new());
    for ch in all_ascii.chars() {
        let shifted = ch.is_ascii_uppercase() || "!@#$%^&*()_+{}|:\"<>?~".contains(ch);
        let vk = ascii[idx + usize::from(shifted)].1;
        let want: Vec<_> = if shifted {
            skey(vk).into()
        } else {
            key(vk).into()
        };
        assert_eq!(ascii[idx..idx + want.len()], want, "char `{ch}`");
        vks.insert(ch, vk);
        if vk == 0 {
            zero_vks.push(ch);
        }
        idx += want.len();
    }
    assert_eq!((idx, zero_vks), (ascii.len(), vec!['A', 'a']));
    let sym_vks: [u64; 28] = [
        0x31, 0x1B, 0x1B, 0x18, 0x18, 0x21, 0x21, 0x1E, 0x1E, 0x2A, 0x2A, 0x29, 0x29, 0x27, 0x27,
        0x2B, 0x2B, 0x2F, 0x2F, 0x2C, 0x2C, 0x32, 0x32, 0x17, 0x16, 0x0B, 0x10, 0x11,
    ];
    for (&b, vk) in b" -_=+[{]}\\|;:'\",<.>/?`~56byt".iter().zip(sym_vks) {
        assert_eq!(
            vks.get(&char::from(b)),
            Some(&vk),
            "keycode `{}`",
            char::from(b)
        );
    }

    // 3. Whitespace / newlines: Tab, \n, CRLF (single Return), standalone \r, Space.
    let exp_ws: Vec<_> = [0x30, 0x24, 0x24, 0x24, 0x31]
        .into_iter()
        .flat_map(key)
        .collect();
    assert_eq!(capture("WS"), exp_ws);

    // 4. Mixed ASCII + non-ASCII ("Hi café 🦀"): hardware keycodes + UTF-16 surrogate fallback.
    let mut exp_mixed: Vec<_> = skey(0x04).into_iter().collect();
    exp_mixed.extend([0x22, 0x31, 0x08, 0x00, 0x03].into_iter().flat_map(key));
    exp_mixed.extend(
        uni("00e9")
            .into_iter()
            .chain(key(0x31))
            .chain(uni("d83e,dd80")),
    );
    assert_eq!(capture("MIXED"), exp_mixed);
}
