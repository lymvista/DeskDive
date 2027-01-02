//! Black-Box Tests: Wayland `workflow` honest refusal,
//! `--session`/`--forget-session` persistence, `--hud*` CLI flags & headless
//! GUI isolation, `update.block`/`update.semantic_action`, and headless input refusal.
//!
//! Zero internal `deskdive-*` crate imports are permitted here.

mod common;

#[path = "../../../crates/deskdive-platform/src/wayland_portal.rs"]
mod wayland_portal;

use common::{
    FakeHttpServer, FakeResponse, JsonVal, TempSandbox, find_rolling_log_file, run_cmd,
    sample_observation_json,
};
use deskdive_blackbox_tests::workspace_root;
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
    let followup_tool = server
        .requests()
        .into_iter()
        .filter_map(|req| {
            req.json_body()
                .get("messages")
                .and_then(JsonVal::as_array)
                .and_then(|msgs| {
                    msgs.iter()
                        .find(|m| m.get("role").and_then(JsonVal::as_str) == Some("tool"))
                        .and_then(|m| m.get("content"))
                        .and_then(JsonVal::as_str)
                        .map(str::to_string)
                })
        })
        .next()
        .expect("expected follow-up request with tool result");
    let parsed_tool = JsonVal::parse(&followup_tool).expect("followup tool JSON");
    assert!(
        parsed_tool
            .get("disposition")
            .and_then(|d| d.get("applied_unverified"))
            .and_then(|u| u.get("reason"))
            .and_then(JsonVal::as_str)
            .is_some_and(|r| !r.is_empty()),
        "followup tool message must carry applied_unverified.reason: {followup_tool}"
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
    assert!(
        effects[0]
            .get("disposition")
            .and_then(|d| d.get("applied_unverified"))
            .is_some(),
        "headless guide --hud must settle render_overlay as applied_unverified: {:?}",
        effects[0]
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

#[test]
fn text_and_shifted_symbol_wire_parsing() {
    // Verifies JSON wire-to-action parsing for text and shifted-symbol chords; OS keycode injection is verified in platform runs.
    let server = FakeHttpServer::start(|_idx, req| {
        let body = req.json_body();
        if body
            .get("messages")
            .and_then(JsonVal::as_array)
            .is_some_and(|ms| {
                ms.iter()
                    .any(|m| m.get("role").and_then(JsonVal::as_str) == Some("tool"))
            })
        {
            return FakeResponse::sse(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Done.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            );
        }
        FakeResponse::sse(concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[",
            "{\"index\":0,\"id\":\"t0\",\"type\":\"function\",\"function\":{\"name\":\"desktop_act\",\"arguments\":\"{\\\"action\\\":{\\\"kind\\\":\\\"text\\\",\\\"text\\\":\\\"12*34=\\\"}}\"}},",
            "{\"index\":1,\"id\":\"k0\",\"type\":\"function\",\"function\":{\"name\":\"desktop_act\",\"arguments\":\"{\\\"action\\\":{\\\"kind\\\":\\\"key\\\",\\\"chord\\\":[\\\"*\\\"]}}\"}}",
            "]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        ))
    });

    let sb = TempSandbox::new("symbol_wire");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", false));
    let cfg = write_brain_only_config(&sb, "deskdive.toml", &server.base_url());
    let mut cmd = sb.command();
    cmd.arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("run")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--max-turns")
        .arg("2")
        .arg("--task")
        .arg("Parse text and symbol");
    let out = run_cmd(cmd);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rep = JsonVal::parse(&String::from_utf8_lossy(&out.stdout)).expect("valid JSON");
    let effects = rep
        .get("effects")
        .and_then(JsonVal::as_array)
        .expect("effects");
    assert_eq!(effects.len(), 2);
    assert_eq!(
        effects[0]
            .get("action")
            .and_then(|a| a.get("text"))
            .and_then(|t| t.get("value"))
            .and_then(JsonVal::as_str),
        Some("12*34=")
    );
    let chord = effects[1]
        .get("action")
        .and_then(|a| a.get("key"))
        .and_then(|k| k.get("chord"))
        .and_then(JsonVal::as_array)
        .expect("chord");
    assert_eq!(chord.len(), 1);
    assert_eq!(chord[0].as_str(), Some("*"));
}

#[test]
fn wayland_portal_unavailable_detection_is_locale_independent_and_fail_closed() {
    use wayland_portal::{
        REMOTE_DESKTOP_INTERFACE, SCREENCAST_INTERFACE, is_dbus_interface_unavailable,
    };

    const INVALID_ARGS: &str = "org.freedesktop.DBus.Error.InvalidArgs";

    // 1. Localized GDBus Properties.GetAll InvalidArgs messages naming the probed portal interface.
    for (locale, desc) in [
        ("zh_CN", "无此接口“org.freedesktop.portal.RemoteDesktop”"),
        (
            "de_DE",
            "Keine solche Schnittstelle »org.freedesktop.portal.RemoteDesktop«",
        ),
        (
            "ja_JP",
            "インターフェース「org.freedesktop.portal.RemoteDesktop」はありません",
        ),
        (
            "fr_FR",
            "Aucune interface « org.freedesktop.portal.RemoteDesktop »",
        ),
        (
            "ru_RU",
            "Интерфейс «org.freedesktop.portal.RemoteDesktop» не существует",
        ),
        (
            "zh_CN impl",
            "无此接口“org.freedesktop.impl.portal.RemoteDesktop”",
        ),
        (
            "en_US",
            "No such interface “org.freedesktop.portal.RemoteDesktop”",
        ),
        ("en_US bare", "No such interface"),
    ] {
        assert!(
            is_dbus_interface_unavailable(Some(INVALID_ARGS), desc, REMOTE_DESKTOP_INTERFACE),
            "expected unavailable for {locale} structured InvalidArgs: {desc}"
        );
        let formatted = format!("{INVALID_ARGS}: {desc}");
        assert!(
            is_dbus_interface_unavailable(None, &formatted, REMOTE_DESKTOP_INTERFACE),
            "expected unavailable for {locale} formatted zbus Display: {formatted}"
        );
    }

    // Wrapped zbus/ashpd Display format and ScreenCast interface probing.
    assert!(is_dbus_interface_unavailable(
        None,
        "ZBus Error: org.freedesktop.DBus.Error.InvalidArgs: インターフェース「org.freedesktop.portal.RemoteDesktop」はありません",
        REMOTE_DESKTOP_INTERFACE,
    ));
    assert!(is_dbus_interface_unavailable(
        Some(INVALID_ARGS),
        "无此接口“org.freedesktop.portal.ScreenCast”",
        SCREENCAST_INTERFACE,
    ));

    // 2. Standard D-Bus missing-interface errors remain unavailable under any locale.
    for name in [
        "org.freedesktop.DBus.Error.UnknownInterface",
        "org.freedesktop.DBus.Error.UnknownMethod",
        "org.freedesktop.DBus.Error.UnknownObject",
        "org.freedesktop.DBus.Error.ServiceUnknown",
    ] {
        assert!(
            is_dbus_interface_unavailable(Some(name), "未知接口", REMOTE_DESKTOP_INTERFACE),
            "expected unavailable for {name}"
        );
        assert!(
            is_dbus_interface_unavailable(
                None,
                &format!("{name}: 未知接口"),
                REMOTE_DESKTOP_INTERFACE
            ),
            "expected unavailable for formatted {name}"
        );
    }

    // 3. Unrelated InvalidArgs errors must NOT trigger fallback (fail-closed).
    for desc in [
        "Invalid value for cursor_mode",
        "Invalid restore_token",
        "",
        "Invalid argument for org.freedesktop.portal.Settings",
        "Invalid argument for org.freedesktop.portal.RemoteDesktopExtra",
        "Invalid argument for org.freedesktop.portal.RemoteDesktop.Start",
    ] {
        assert!(
            !is_dbus_interface_unavailable(Some(INVALID_ARGS), desc, REMOTE_DESKTOP_INTERFACE),
            "unrelated InvalidArgs must stay fail-closed: {desc:?}"
        );
        let formatted = format!("{INVALID_ARGS}: {desc}");
        assert!(
            !is_dbus_interface_unavailable(None, &formatted, REMOTE_DESKTOP_INTERFACE),
            "unrelated formatted InvalidArgs must stay fail-closed: {formatted:?}"
        );
    }

    // 4. User cancellation, access denial, and portal-level errors must NOT trigger fallback.
    for (name, desc) in [
        (
            Some("org.freedesktop.portal.Error.Cancelled"),
            "user cancelled org.freedesktop.portal.RemoteDesktop",
        ),
        (
            Some("org.freedesktop.portal.Error.NotAllowed"),
            "not allowed",
        ),
        (
            Some("org.freedesktop.portal.Error.WindowDestroyed"),
            "window destroyed",
        ),
        (
            Some("org.freedesktop.portal.Error.InvalidArgument"),
            "org.freedesktop.portal.RemoteDesktop",
        ),
        (
            Some("org.freedesktop.DBus.Error.AccessDenied"),
            "denied org.freedesktop.portal.RemoteDesktop",
        ),
        (
            None,
            "org.freedesktop.portal.Error.Cancelled: 无此接口“org.freedesktop.portal.RemoteDesktop”",
        ),
        (None, "Portal request was cancelled"),
    ] {
        assert!(
            !is_dbus_interface_unavailable(name, desc, REMOTE_DESKTOP_INTERFACE),
            "cancellation/non-unavailable error must not trigger fallback: ({name:?}, {desc:?})"
        );
    }

    // 5. Verify Linux Wayland portal module delegates to this helper, preserves UserCancelled
    // precedence, and fails closed only when inputs are held on ScreenCast-only release.
    let wayland_src =
        fs::read_to_string(workspace_root().join("crates/deskdive-platform/src/linux/wayland.rs"))
            .expect("read linux/wayland.rs");
    assert!(
        wayland_src.contains("crate::wayland_portal::is_dbus_interface_unavailable(")
            && wayland_src.contains("crate::wayland_portal::REMOTE_DESKTOP_INTERFACE"),
        "wayland.rs must delegate portal D-Bus error classification to wayland_portal"
    );
    let cancel_pos = wayland_src
        .find("if is_portal_user_cancelled(&err)")
        .expect("classify_portal_error must check is_portal_user_cancelled first");
    let unavail_pos = wayland_src
        .find("else if allow_unavailable")
        .expect("classify_portal_error must check allow_unavailable after cancellation");
    assert!(
        cancel_pos < unavail_pos,
        "UserCancelled must take precedence over InterfaceUnavailable"
    );
    let release_section = wayland_src
        .split_once("WaylandCmd::Release")
        .expect("WaylandCmd::Release handler")
        .1;
    assert!(
        release_section.contains("ActivePortalSession::ScreencastOnly")
            && release_section.contains("(held > 0)")
            && release_section.contains("ScreenCast-only session cannot release input"),
        "ScreencastOnly release must allow 0 held inputs while staying fail-closed if held > 0"
    );
}
