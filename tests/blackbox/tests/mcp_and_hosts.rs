//! Black-Box Tests: Six-tool Stdio MCP parity,
//! `connect`/`disconnect` across host formats, `doctor`/`self-check`/`stop`/`record`,
//! `GeminiLiveAdapter` `thought: true` separation,
//! and per-role `tool_codec` in `Hybrid` & `Split`.
//!
//! Zero internal `deskdive-*` crate imports are permitted here.

mod common;

use common::ws_server::{FakeWsServer, WsFrame, WsHandshakeDecision};
use common::{
    FakeHttpServer, FakeResponse, JsonVal, McpClient, TempSandbox, mcp_result_json, run_cmd,
    sample_observation_json,
};
use std::fs;
use std::process::Command;

const VALID_16X16_JPEG: &[u8] = &[
    255, 216, 255, 224, 0, 16, 74, 70, 73, 70, 0, 1, 2, 0, 0, 1, 0, 1, 0, 0, 255, 254, 0, 17, 76,
    97, 118, 99, 53, 56, 46, 49, 51, 52, 46, 49, 48, 48, 0, 255, 219, 0, 67, 0, 8, 4, 4, 4, 4, 4,
    5, 5, 5, 5, 5, 5, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 7, 7, 7, 8, 8, 8, 7, 7, 7, 6, 6, 7, 7,
    8, 8, 8, 8, 9, 9, 9, 8, 8, 8, 8, 9, 9, 10, 10, 10, 12, 12, 11, 11, 14, 14, 14, 17, 17, 20, 255,
    196, 0, 76, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7, 1, 1, 1, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 5, 7, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 17, 1, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 192, 0, 17, 8, 0, 16, 0, 16, 3, 1, 34, 0, 2,
    17, 0, 3, 17, 0, 255, 218, 0, 12, 3, 1, 0, 2, 17, 3, 17, 0, 63, 0, 142, 0, 191, 139, 127, 255,
    217,
];

fn valid_jpeg_observation_json() -> String {
    let bytes_csv = VALID_16X16_JPEG
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{
  "id": 1,
  "surface_id": 1,
  "acquired": {{ "mono_us": 1000, "bracket_end_us": null, "source": "estimated" }},
  "transform": {{
    "monitor_id": "primary",
    "virtual_x": 0,
    "virtual_y": 0,
    "width": 16,
    "height": 16,
    "scale_factor": 1.0
  }},
  "roi": null,
  "base_observation_id": null,
  "changed_tiles": [],
  "dhash": 0,
  "encoded": {{
    "mime": "image/jpeg",
    "bytes": [{bytes_csv}],
    "width": 16,
    "height": 16,
    "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
  }},
  "active_window": {{ "app_id": "com.example.App", "title": "Test", "surface_id": "1", "bounds": null }},
  "scene_revision": 1
}}"#
    )
}

#[test]
fn mcp_workflow_cap_roi_overlay_status_and_resume() {
    let sb = TempSandbox::new("mcp_edge");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", true));
    let mut cmd = sb.command();
    cmd.arg("--session")
        .arg("x11")
        .arg("mcp")
        .arg("--attach-only")
        .arg("--observation-json")
        .arg(&obs_path);

    let mut client = McpClient::spawn(cmd);
    let _ = client.initialize();

    // 1. All 4 semantic_action intents
    for (idx, intent) in ["open_url", "launch_app", "focus_window", "clipboard_paste"]
        .iter()
        .enumerate()
    {
        let rid = 300 + idx;
        let args = format!(
            r#"{{"request_id":"{rid}","update":{{"semantic_action":{{"intent":"{intent}","target":"target-{idx}","expected_effect":"effect-{idx}"}}}}}}"#
        );
        let resp = client.call_tool("desktop_act", &args);
        let res = mcp_result_json(&resp);
        assert_eq!(
            res.get("status").and_then(JsonVal::as_str),
            Some("executed"),
            "semantic_action intent `{intent}` must succeed"
        );
    }

    // 2. overlay_annotate all 5 shape types, then empty shapes: [] clears
    let shapes_payload = r#"{"request_id":"401","shapes":[{"circle":{"center":{"x":0.5,"y":0.5},"radius_px":20}},{"box":{"bounds":{"x":10,"y":20,"width":100,"height":50}}},{"normalized_rect":{"top_left":{"x":0.1,"y":0.1},"bottom_right":{"x":0.4,"y":0.4}}},{"arrow":{"from":{"x":0.1,"y":0.2},"to":{"x":0.8,"y":0.9}}},{"label":{"at":{"x":0.3,"y":0.3},"text":"Pin"}}]}"#;
    let ann_resp = client.call_tool("overlay_annotate", shapes_payload);
    let ann_json = mcp_result_json(&ann_resp);
    assert_eq!(
        ann_json.get("status").and_then(JsonVal::as_str),
        Some("annotated")
    );
    assert_eq!(ann_json.get("shapes").and_then(JsonVal::as_f64), Some(5.0));
    assert_eq!(
        ann_json.get("presented").and_then(JsonVal::as_bool),
        Some(false)
    );
    let st401 = mcp_result_json(&client.call_tool("session_status", r#"{"get_result":"401"}"#));
    assert!(
        st401
            .get("state")
            .and_then(|s| s.get("settled"))
            .and_then(|s| s.get("disposition"))
            .and_then(|d| d.get("applied_unverified"))
            .is_some(),
        "401 must settle as applied_unverified headless: {st401:?}"
    );
    let rep401 = mcp_result_json(&client.call_tool("overlay_annotate", shapes_payload));
    assert_eq!(
        rep401.get("replayed").and_then(JsonVal::as_bool),
        Some(true)
    );
    assert_eq!(
        rep401.get("state"),
        st401.get("state"),
        "replayed 401 state must match settled state"
    );
    let act_ann = mcp_result_json(&client.call_tool(
        "desktop_act",
        r#"{"request_id":"403","action":{"circle":{"center":{"x":0.5,"y":0.5},"radius_px":12}}}"#,
    ));
    assert_eq!(
        act_ann.get("status").and_then(JsonVal::as_str),
        Some("applied_unverified")
    );
    let st403 = mcp_result_json(&client.call_tool("session_status", r#"{"get_result":"403"}"#));
    assert!(
        st403
            .get("state")
            .and_then(|s| s.get("settled"))
            .and_then(|s| s.get("disposition"))
            .and_then(|d| d.get("applied_unverified"))
            .is_some(),
        "403 must settle as applied_unverified headless: {st403:?}"
    );

    let clear_resp = client.call_tool("overlay_annotate", r#"{"request_id":"402","shapes":[]}"#);
    let clear_json = mcp_result_json(&clear_resp);
    assert_eq!(
        clear_json.get("status").and_then(JsonVal::as_str),
        Some("cleared")
    );
    assert_eq!(
        clear_json.get("shapes").and_then(JsonVal::as_f64),
        Some(0.0)
    );
    assert_eq!(
        clear_json.get("presented").and_then(JsonVal::as_bool),
        Some(false)
    );
    let st402 = mcp_result_json(&client.call_tool("session_status", r#"{"get_result":"402"}"#));
    assert_eq!(
        st402
            .get("state")
            .and_then(|s| s.get("settled"))
            .and_then(|s| s.get("disposition"))
            .and_then(JsonVal::as_str),
        Some("applied"),
        "402 clear must settle as applied: {st402:?}"
    );

    // 3. session_status: base status, get_result hit & miss, take_command idempotency & conflict
    let st = mcp_result_json(&client.call_tool("session_status", "{}"));
    assert_eq!(st.get("phase").and_then(JsonVal::as_str), Some("open"));
    assert_eq!(
        st.get("native_wayland").and_then(JsonVal::as_bool),
        Some(false)
    );

    let hit = mcp_result_json(&client.call_tool("session_status", r#"{"get_result":"300"}"#));
    assert_eq!(hit.get("request_id").and_then(JsonVal::as_str), Some("300"));
    assert!(hit.get("state").is_some());

    let miss = client.call_tool("session_status", r#"{"get_result":"999999"}"#);
    assert_eq!(
        miss.get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonVal::as_bool),
        Some(true)
    );
    assert_eq!(
        mcp_result_json(&miss)
            .get("state")
            .and_then(JsonVal::as_str),
        Some("result_unavailable")
    );

    let take1 = mcp_result_json(&client.call_tool(
        "session_status",
        r#"{"take_command":true,"request_id":"501"}"#,
    ));
    assert_eq!(
        take1.get("request_id").and_then(JsonVal::as_str),
        Some("501")
    );
    let take_replay = mcp_result_json(&client.call_tool(
        "session_status",
        r#"{"take_command":true,"request_id":"501"}"#,
    ));
    assert_eq!(
        take_replay.get("replayed").and_then(JsonVal::as_bool),
        Some(true)
    );

    // Reusing request_id "501" on desktop_act must fail as idempotency_conflict
    let conflict = client.call_tool(
        "desktop_act",
        r#"{"request_id":"501","action":{"move":{"target":{"point":{"x":0.5,"y":0.5}}}}}"#,
    );
    assert_eq!(
        mcp_result_json(&conflict)
            .get("status")
            .and_then(JsonVal::as_str),
        Some("idempotency_conflict")
    );

    // 4. session_resume read-only check & argument rejection
    let resume_ok = mcp_result_json(&client.call_tool("session_resume", "{}"));
    assert_eq!(resume_ok.get("ok").and_then(JsonVal::as_bool), Some(true));
    let resume_bad = client.call_tool("session_resume", r#"{"extra":1}"#);
    assert!(resume_bad.get("error").is_some());

    // 5. Validation checks: workflow > 16,384 B cap, client_managed on text, unexpected view_correlation
    let huge_text = "a".repeat(16_400);
    let wf_huge = client.call_tool(
        "desktop_act",
        &format!(
            r#"{{"request_id":"601","coordinates":"source_normalized","post_action":"automatic","workflow":{{"steps":[{{"type_text":{{"text":"{huge_text}"}}}}]}}}}"#
        ),
    );
    let huge_err = wf_huge
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(JsonVal::as_str)
        .unwrap_or("");
    assert!(
        huge_err.contains("16384"),
        "expected 16,384 byte cap error, got: {wf_huge:?}"
    );

    let bad_cm = client.call_tool(
        "desktop_act",
        r#"{"post_action":"client_managed","action":{"text":{"value":"hello"}}}"#,
    );
    assert!(
        bad_cm.get("error").is_some(),
        "client_managed must reject non-point actions"
    );

    let bad_corr = client.call_tool(
        "desktop_act",
        r#"{"view_correlation":"fake-uuid","action":{"move":{"target":{"point":{"x":0.5,"y":0.5}}}}}"#,
    );
    assert!(
        bad_corr.get("error").is_some(),
        "view_correlation on point target must be rejected"
    );

    let bad_node = client.call_tool(
        "desktop_act",
        r#"{"action":{"click":{"target":{"node":999999}}}}"#,
    );
    let bad_node_msg = bad_node
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(JsonVal::as_str)
        .unwrap_or("");
    assert!(
        bad_node_msg.contains("stale_context"),
        "unobserved node target must return stale_context, got: {bad_node:?}"
    );

    // 6. Source-normalized coordinates with active ROI in desktop_observe:
    //    - source_normalized coords outside ROI (0.9, 0.9) remain valid against full source bounds
    //    - workflow & return_observation are rejected until a full uncropped observation is taken
    let roi_obs = mcp_result_json(&client.call_tool(
        "desktop_observe",
        r#"{"include_image":true,"roi":{"x":400,"y":300,"width":800,"height":400},"max_size":[640,360],"source":{"surface_id":1}}"#,
    ));
    assert!(roi_obs.get("roi").is_some());

    let act_outside_roi = mcp_result_json(&client.call_tool(
        "desktop_act",
        r#"{"request_id":"701","coordinates":"source_normalized","action":{"click":{"target":{"point":{"x":0.9,"y":0.9}}}}}"#,
    ));
    assert_eq!(
        act_outside_roi.get("status").and_then(JsonVal::as_str),
        Some("executed")
    );

    let wf_cropped = client.call_tool(
        "desktop_act",
        r#"{"request_id":"702","coordinates":"source_normalized","post_action":"automatic","workflow":{"steps":[{"move":{"target":{"point":{"x":0.5,"y":0.5}}}}]}}"#,
    );
    assert!(
        wf_cropped.get("error").is_some(),
        "workflow must be refused when latest observation is cropped"
    );

    let _ = client.call_tool("session_stop", "{}");
    let status = client.wait_exit(std::time::Duration::from_secs(3));
    assert!(
        status.success(),
        "mcp exited with {status}; stderr={:?}",
        client.stderr_lines()
    );
}

#[test]
fn cli_connect_disconnect_hosts_safety_and_bom_toml() {
    let sb = TempSandbox::new("connect_hosts");

    // 1. mcp --print-config
    let mut print_cmd = sb.command();
    print_cmd.arg("mcp").arg("--print-config");
    let print_out = run_cmd(print_cmd);
    assert!(print_out.status.success());
    let print_json =
        JsonVal::parse(&String::from_utf8_lossy(&print_out.stdout)).expect("print-config JSON");
    assert_eq!(
        print_json
            .get("mcpServers")
            .and_then(|m| m.get("deskdive"))
            .and_then(|d| d.get("args"))
            .and_then(JsonVal::as_array)
            .and_then(|a| a.first())
            .and_then(JsonVal::as_str),
        Some("mcp")
    );

    // 2. Standard JSON + UTF-8 BOM preservation (`claude-code`, `cursor`, `antigravity`, `gemini-cli`),
    //    Copilot JSON (`github-copilot`), and OpenCode JSON (`opencode`).
    let bom_path = sb.path("claude_bom.json");
    fs::write(&bom_path, "\u{feff}{\"existing\": true}\n").expect("write BOM json");
    let copilot_path = sb.path("copilot.json");
    let opencode_path = sb.path("opencode.json");

    for (host, cfg_path) in [
        ("claude-code", &bom_path),
        ("github-copilot", &copilot_path),
        ("opencode", &opencode_path),
    ] {
        let mut c_add = sb.command();
        c_add
            .arg("--json")
            .arg("connect")
            .arg(host)
            .arg("--host-config")
            .arg(cfg_path);
        let o_add = run_cmd(c_add);
        assert!(
            o_add.status.success(),
            "connect {host} failed: {}",
            String::from_utf8_lossy(&o_add.stderr)
        );
        let j_add = JsonVal::parse(&String::from_utf8_lossy(&o_add.stdout)).expect("connect JSON");
        assert_eq!(
            j_add.get("outcome").and_then(JsonVal::as_str),
            Some("added")
        );

        let mut c_again = sb.command();
        c_again
            .arg("--json")
            .arg("connect")
            .arg(host)
            .arg("--host-config")
            .arg(cfg_path);
        let o_again = run_cmd(c_again);
        assert!(o_again.status.success());
        let j_again =
            JsonVal::parse(&String::from_utf8_lossy(&o_again.stdout)).expect("again JSON");
        assert_eq!(
            j_again.get("outcome").and_then(JsonVal::as_str),
            Some("already_connected")
        );
    }

    let bom_raw = fs::read_to_string(&bom_path).expect("read BOM json");
    assert!(
        bom_raw.starts_with('\u{feff}'),
        "UTF-8 BOM must be preserved on connect"
    );
    assert!(bom_raw.contains("\"existing\": true"));
    assert!(bom_raw.contains("\"deskdive\""));

    let opencode_raw = fs::read_to_string(&opencode_path).expect("read opencode json");
    assert!(opencode_raw.contains("\"servers\"") && opencode_raw.contains("\"pool\": true"));

    let copilot_raw = fs::read_to_string(&copilot_path).expect("read copilot json");
    assert!(copilot_raw.contains("\"tools\"") && copilot_raw.contains("\"local\""));

    for (host, cfg_path) in [
        ("claude-code", &bom_path),
        ("github-copilot", &copilot_path),
        ("opencode", &opencode_path),
    ] {
        let mut c_rm = sb.command();
        c_rm.arg("--json")
            .arg("disconnect")
            .arg(host)
            .arg("--host-config")
            .arg(cfg_path);
        let o_rm = run_cmd(c_rm);
        assert!(o_rm.status.success());
        let j_rm = JsonVal::parse(&String::from_utf8_lossy(&o_rm.stdout)).expect("rm JSON");
        assert_eq!(
            j_rm.get("outcome").and_then(JsonVal::as_str),
            Some("removed")
        );

        let mut c_rm2 = sb.command();
        c_rm2
            .arg("--json")
            .arg("disconnect")
            .arg(host)
            .arg("--host-config")
            .arg(cfg_path);
        let o_rm2 = run_cmd(c_rm2);
        assert!(o_rm2.status.success());
        let j_rm2 = JsonVal::parse(&String::from_utf8_lossy(&o_rm2.stdout)).expect("rm2 JSON");
        assert_eq!(
            j_rm2.get("outcome").and_then(JsonVal::as_str),
            Some("already_disconnected")
        );
    }
    assert!(
        fs::read_to_string(&bom_path)
            .expect("read BOM after disconnect")
            .starts_with('\u{feff}'),
        "UTF-8 BOM must remain preserved after disconnect"
    );

    // 3. Codex TOML round-trip + invalid TOML refusal
    let codex_path = sb.write("codex.toml", "model = \"gpt-5\"\n[profiles.fast]\n");
    let mut c_cx = sb.command();
    c_cx.arg("--json")
        .arg("connect")
        .arg("codex")
        .arg("--host-config")
        .arg(&codex_path);
    let o_cx = run_cmd(c_cx);
    assert!(o_cx.status.success());
    let cx_raw = fs::read_to_string(&codex_path).expect("read codex.toml");
    assert!(cx_raw.contains("model = \"gpt-5\""));
    assert!(cx_raw.contains("[mcp_servers.deskdive]"));

    let mut d_cx = sb.command();
    d_cx.arg("--json")
        .arg("disconnect")
        .arg("codex")
        .arg("--host-config")
        .arg(&codex_path);
    assert!(run_cmd(d_cx).status.success());
    let cx_after = fs::read_to_string(&codex_path).expect("read codex.toml after disconnect");
    assert!(cx_after.contains("model = \"gpt-5\""));
    assert!(!cx_after.contains("[mcp_servers.deskdive]"));

    let bad_toml = sb.write("bad_codex.toml", "not = [valid\n");
    let mut bad_cx = sb.command();
    bad_cx
        .arg("connect")
        .arg("codex")
        .arg("--host-config")
        .arg(&bad_toml);
    assert!(
        !run_cmd(bad_cx).status.success(),
        "invalid TOML must fail safely without overwriting"
    );

    // 4. Symlink & hardlink refusal on Unix
    #[cfg(unix)]
    {
        let target = sb.write("real_target.json", "{}");
        let sym = sb.path("sym.json");
        std::os::unix::fs::symlink(&target, &sym).expect("create symlink");
        let mut sym_cmd = sb.command();
        sym_cmd
            .arg("connect")
            .arg("cursor")
            .arg("--host-config")
            .arg(&sym);
        let sym_out = run_cmd(sym_cmd);
        assert!(
            !sym_out.status.success(),
            "symlink host config must be refused"
        );
        assert!(
            String::from_utf8_lossy(&sym_out.stderr).contains("symbolic link"),
            "expected symlink diagnostic: {}",
            String::from_utf8_lossy(&sym_out.stderr)
        );

        let hard = sb.path("hard.json");
        fs::hard_link(&target, &hard).expect("create hardlink");
        let mut hard_cmd = sb.command();
        hard_cmd
            .arg("connect")
            .arg("antigravity")
            .arg("--host-config")
            .arg(&hard);
        let hard_out = run_cmd(hard_cmd);
        assert!(
            !hard_out.status.success(),
            "hardlinked host config must be refused"
        );
        assert!(
            String::from_utf8_lossy(&hard_out.stderr).contains("hard link"),
            "expected hardlink diagnostic: {}",
            String::from_utf8_lossy(&hard_out.stderr)
        );
    }
}

#[test]
fn cli_connect_opencode_respects_xdg_config_home() {
    let sb = TempSandbox::new("connect_opencode_xdg");
    let xdg_dir = sb.path("custom_xdg");
    let fake_home = sb.path("fake_home");
    fs::create_dir_all(&xdg_dir).expect("create xdg dir");
    fs::create_dir_all(&fake_home).expect("create fake home");

    let mut c_add = sb.command();
    c_add
        .env("XDG_CONFIG_HOME", &xdg_dir)
        .env("HOME", &fake_home)
        .env("USERPROFILE", &fake_home)
        .arg("--json")
        .arg("connect")
        .arg("opencode");
    let o_add = run_cmd(c_add);
    assert!(
        o_add.status.success(),
        "connect opencode with XDG_CONFIG_HOME failed: {}",
        String::from_utf8_lossy(&o_add.stderr)
    );
    let j_add = JsonVal::parse(&String::from_utf8_lossy(&o_add.stdout)).expect("connect JSON");
    assert_eq!(
        j_add.get("outcome").and_then(JsonVal::as_str),
        Some("added")
    );

    let expected_cfg = xdg_dir.join("opencode").join("opencode.json");
    assert!(
        expected_cfg.is_file(),
        "expected OpenCode config at {}",
        expected_cfg.display()
    );
    assert!(
        !fake_home.join(".config/opencode/opencode.json").exists(),
        "default ~/.config/opencode/opencode.json must not be touched when XDG_CONFIG_HOME is set"
    );

    let mut c_rm = sb.command();
    c_rm.env("XDG_CONFIG_HOME", &xdg_dir)
        .env("HOME", &fake_home)
        .env("USERPROFILE", &fake_home)
        .arg("--json")
        .arg("disconnect")
        .arg("opencode");
    let o_rm = run_cmd(c_rm);
    assert!(
        o_rm.status.success(),
        "disconnect opencode with XDG_CONFIG_HOME failed: {}",
        String::from_utf8_lossy(&o_rm.stderr)
    );
    let j_rm = JsonVal::parse(&String::from_utf8_lossy(&o_rm.stdout)).expect("disconnect JSON");
    assert_eq!(
        j_rm.get("outcome").and_then(JsonVal::as_str),
        Some("removed")
    );

    let mut c_rel = sb.command();
    c_rel
        .env("XDG_CONFIG_HOME", "relative/xdg")
        .arg("connect")
        .arg("opencode");
    let o_rel = run_cmd(c_rel);
    assert!(
        !o_rel.status.success(),
        "relative XDG_CONFIG_HOME must be rejected"
    );
    assert!(
        String::from_utf8_lossy(&o_rel.stderr).contains("XDG_CONFIG_HOME"),
        "expected XDG_CONFIG_HOME diagnostic, got: {}",
        String::from_utf8_lossy(&o_rel.stderr)
    );
}

#[test]
fn cli_doctor_self_check_stop_and_record() {
    let sb = TempSandbox::new("cli_diag_record");

    // 1. doctor --json
    let mut doc_cmd = sb.command();
    doc_cmd.arg("--json").arg("doctor").arg("--auth");
    let doc_out = run_cmd(doc_cmd);
    assert!(
        doc_out.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&doc_out.stderr)
    );
    let doc = JsonVal::parse(&String::from_utf8_lossy(&doc_out.stdout)).expect("doctor JSON");
    assert_eq!(
        doc.get("config")
            .and_then(|c| c.get("ok"))
            .and_then(JsonVal::as_bool),
        Some(true)
    );
    assert_eq!(
        doc.get("credentials_ok").and_then(JsonVal::as_bool),
        Some(true)
    );
    assert!(doc.get("ffmpeg").is_some());

    // doctor --auth fails honestly if a configured key env var is missing
    let bad_cfg = sb.write(
        "bad_auth.toml",
        r#"
version = 3
[providers.ds]
kind = "openai-compat"
endpoint = "http://127.0.0.1:9/v1"
model = "m"
api_key_env = "UNSET_TEST_KEY"
[routing]
topology = "brain_only"
brain = { provider = "ds" }
"#,
    );
    let mut doc_bad = sb.command();
    doc_bad
        .arg("--config")
        .arg(&bad_cfg)
        .arg("--json")
        .arg("doctor")
        .arg("--auth");
    assert!(
        !run_cmd(doc_bad).status.success(),
        "doctor --auth must fail when configured api_key_env is unresolved"
    );

    // 2. self-check --json
    let mut sc_cmd = sb.command();
    sc_cmd.arg("--json").arg("self-check");
    let sc_out = run_cmd(sc_cmd);
    assert!(
        sc_out.status.success(),
        "self-check failed: {}",
        String::from_utf8_lossy(&sc_out.stderr)
    );
    let sc = JsonVal::parse(&String::from_utf8_lossy(&sc_out.stdout)).expect("self-check JSON");
    assert_eq!(sc.get("overlay_ok").and_then(JsonVal::as_bool), Some(true));
    assert_eq!(sc.get("release_ok").and_then(JsonVal::as_bool), Some(true));
    assert_eq!(sc.get("held_after").and_then(JsonVal::as_f64), Some(0.0));

    // 3. stop --json without live IPC listener falls back to emergency_release
    let sock_unused = sb.ipc_endpoint("unused");
    let mut stop_cmd = sb.command();
    stop_cmd
        .env("DESKDIVE_IPC_SOCKET", &sock_unused)
        .arg("--json")
        .arg("stop");
    let stop_out = run_cmd(stop_cmd);
    assert!(stop_out.status.success());
    let stop_json = JsonVal::parse(&String::from_utf8_lossy(&stop_out.stdout)).expect("stop JSON");
    assert_eq!(stop_json.get("ok").and_then(JsonVal::as_bool), Some(true));
    assert_eq!(
        stop_json.get("ipc_connected").and_then(JsonVal::as_bool),
        Some(false)
    );
    assert_eq!(
        stop_json.get("held_after").and_then(JsonVal::as_f64),
        Some(0.0)
    );

    // 4. record: honest failure when PATH lacks ffmpeg (never auto-downloads),
    //    and real MP4 finalization when system ffmpeg is available.
    let obs_path = sb.write("obs_jpeg.json", &valid_jpeg_observation_json());
    let mp4_path = sb.path("out.mp4");

    let mut rec_no_path = sb.command();
    rec_no_path
        .env("PATH", sb.path("empty_bin"))
        .arg("record")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--duration-secs")
        .arg("1")
        .arg("--fps")
        .arg("5")
        .arg("-o")
        .arg(&mp4_path);
    let rec_miss = run_cmd(rec_no_path);
    assert!(
        !rec_miss.status.success(),
        "record without ffmpeg on PATH must fail honestly"
    );
    assert!(
        String::from_utf8_lossy(&rec_miss.stderr).contains("ffmpeg"),
        "expected missing ffmpeg diagnostic: {}",
        String::from_utf8_lossy(&rec_miss.stderr)
    );

    let ffmpeg_avail = doc
        .get("ffmpeg")
        .and_then(|f| f.get("available"))
        .and_then(JsonVal::as_bool)
        .unwrap_or(false);
    if ffmpeg_avail {
        let mut rec_cmd = sb.command();
        rec_cmd
            .arg("--json")
            .arg("record")
            .arg("--observation-json")
            .arg(&obs_path)
            .arg("--duration-secs")
            .arg("1")
            .arg("--fps")
            .arg("5")
            .arg("-o")
            .arg(&mp4_path);
        let rec_out = run_cmd(rec_cmd);
        assert!(
            rec_out.status.success(),
            "record failed with system ffmpeg: {}",
            String::from_utf8_lossy(&rec_out.stderr)
        );
        let rec_json =
            JsonVal::parse(&String::from_utf8_lossy(&rec_out.stdout)).expect("record JSON");
        assert!(
            rec_json
                .get("frames_written")
                .and_then(JsonVal::as_f64)
                .is_some_and(|n| n >= 4.0),
            "expected frames_written >= 4, got {rec_json:?}"
        );
        let bytes = rec_json
            .get("file_bytes")
            .and_then(JsonVal::as_f64)
            .unwrap_or(0.0);
        assert!(bytes > 0.0, "expected non-empty mp4 file");
        assert!(
            fs::metadata(&mp4_path).expect("mp4 metadata").len() > 0,
            "mp4 file must exist on disk"
        );

        // Verify ffprobe recognizes a valid h264 video stream if ffprobe is present.
        if let Ok(probe) = Command::new("ffprobe")
            .args(["-v", "error", "-show_streams", "-of", "json"])
            .arg(&mp4_path)
            .output()
            && probe.status.success()
        {
            let probe_txt = String::from_utf8_lossy(&probe.stdout);
            assert!(
                probe_txt.contains("h264"),
                "expected h264 video stream in finalized mp4: {probe_txt}"
            );
        }
    }
}

#[test]
fn gemini_live_thought_routing() {
    let ws = FakeWsServer::start(
        |_hs| WsHandshakeDecision::Accept { subprotocol: None },
        |_hs, mut conn| {
            let _ = conn.recv_frame();
            let _ = conn.recv_frame();
            let _ = conn.send_text(r#"{"setupComplete":{}}"#);
            let _ = conn.send_text(
                r#"{"serverContent":{"modelTurn":{"parts":[{"text":"Internal reasoning step that must not leak.","thought":true},{"text":"Final visible Gemini reply."}]},"turnComplete":true}}"#,
            );
            while let Some(frame) = conn.recv_frame() {
                if matches!(frame, WsFrame::Close) {
                    break;
                }
            }
        },
    );

    let sb = TempSandbox::new("gemini_thought_sep");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", false));
    let env_file = sb.write("env", "GEMINI_ADV1_KEY=\"gem-adv1-dummy\"\n");
    let cfg = sb.write(
        "deskdive.toml",
        &format!(
            r#"
version = 3
[providers.gem]
kind = "gemini-live"
endpoint = "{}"
model = "gemini-2.5-flash"
api_key_env = "GEMINI_ADV1_KEY"
[routing]
topology = "full_duplex"
duplex = {{ provider = "gem" }}
"#,
            ws.ws_url("/ws/bidi")
        ),
    );

    let mut cmd = sb.command();
    cmd.env("DESKDIVE_ENV_FILE", &env_file)
        .arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("run")
        .arg("--dev")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--task")
        .arg("Check Gemini thought separation");
    let out = run_cmd(cmd);
    assert!(
        out.status.success(),
        "Gemini thought run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rep = JsonVal::parse(&String::from_utf8_lossy(&out.stdout)).expect("valid JSON");
    assert_eq!(
        rep.get("text").and_then(JsonVal::as_str),
        Some("Final visible Gemini reply."),
        "thought: true part must NEVER leak into RunReport.text"
    );
    let speech = rep.get("speech").and_then(JsonVal::as_str).unwrap_or("");
    assert!(!speech.contains("Internal reasoning step"));
    let reasoning = rep.get("reasoning").and_then(JsonVal::as_str).unwrap_or("");
    assert!(
        reasoning.contains("Internal reasoning step that must not leak."),
        "thought: true part must route into RunReport.reasoning, got: {reasoning:?}"
    );
}

#[test]
fn per_role_tool_codec_hybrid_and_split() {
    // 1. Hybrid mode: Duplex uses JSON while Brain overrides `tool_codec = "xml"` (no `--codec` flag).
    let http_hybrid = FakeHttpServer::start(|_idx, _req| {
        FakeResponse::sse(
            "data: {\"id\":\"hbr\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"<think>hybrid xml brain</think><click x=\\\"250\\\" y=\\\"750\\\"/>Hybrid XML acted.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
        )
    });
    let ws_hybrid = FakeWsServer::start(
        |_hs| WsHandshakeDecision::Accept { subprotocol: None },
        |_hs, mut conn| {
            let _ = conn.recv_frame();
            let _ = conn.recv_frame();
            let _ = conn.send_text(r#"{"type":"session.created"}"#);
            let _ = conn.send_text(r#"{"type":"response.created","response":{"id":"h1"}}"#);
            let _ = conn.send_text(
                r#"{"type":"response.output_item.done","response_id":"h1","item":{"type":"function_call","call_id":"del_xml","name":"delegate_to_brain","arguments":{"goal":"click xml target"}}}"#,
            );
            let _ = conn.send_text(
                r#"{"type":"response.done","response":{"id":"h1","status":"completed"}}"#,
            );
            let mut saw_brain_done = false;
            for _ in 0..16 {
                let Some(frame) = conn.recv_frame() else {
                    break;
                };
                if let WsFrame::Text(t) = frame
                    && t.contains("Brain task 1 completed")
                {
                    saw_brain_done = true;
                    break;
                }
            }
            assert!(saw_brain_done);
            let _ = conn.send_text(r#"{"type":"response.created","response":{"id":"h2"}}"#);
            let _ = conn.send_text(
                r#"{"type":"response.output_text.delta","response_id":"h2","delta":"Hybrid done."}"#,
            );
            let _ = conn.send_text(
                r#"{"type":"response.done","response":{"id":"h2","status":"completed"}}"#,
            );
            while let Some(frame) = conn.recv_frame() {
                if matches!(frame, WsFrame::Close) {
                    break;
                }
            }
        },
    );

    let sb = TempSandbox::new("per_role_codec");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", false));
    let cfg_hybrid = sb.write(
        "hybrid_role_codec.toml",
        &format!(
            r#"
version = 3
[providers.duplex_json]
kind = "openai-realtime"
endpoint = "{}"
model = "duplex-json"
tool_codec = "json"

[providers.brain_xml]
kind = "openai-compat"
endpoint = "{}/v1"
model = "brain-xml"
tool_codec = "xml"

[routing]
topology = "hybrid"
duplex = {{ provider = "duplex_json" }}
brain = {{ provider = "brain_xml" }}
"#,
            ws_hybrid.ws_url("/v1/realtime"),
            http_hybrid.base_url()
        ),
    );

    let mut cmd_hyb = sb.command();
    cmd_hyb
        .arg("--config")
        .arg(&cfg_hybrid)
        .arg("--json")
        .arg("run")
        .arg("--dev")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--max-turns")
        .arg("4")
        .arg("--task")
        .arg("Verify Hybrid per-role brain XML codec");
    let out_hyb = run_cmd(cmd_hyb);
    assert!(
        out_hyb.status.success(),
        "Hybrid per-role codec failed: {}",
        String::from_utf8_lossy(&out_hyb.stderr)
    );
    let rep_hyb = JsonVal::parse(&String::from_utf8_lossy(&out_hyb.stdout)).expect("hybrid JSON");
    let hyb_effects = rep_hyb
        .get("effects")
        .and_then(JsonVal::as_array)
        .expect("hybrid effects");
    assert_eq!(hyb_effects.len(), 1);
    assert_eq!(
        hyb_effects[0].get("source").and_then(JsonVal::as_str),
        Some("brain")
    );
    let h_pt = hyb_effects[0]
        .get("action")
        .and_then(|a| a.get("click"))
        .and_then(|c| c.get("target"))
        .and_then(|t| t.get("point"))
        .expect("hybrid click point");
    assert!((h_pt.get("x").and_then(JsonVal::as_f64).unwrap() - 0.25).abs() < 1e-6);
    assert!((h_pt.get("y").and_then(JsonVal::as_f64).unwrap() - 0.75).abs() < 1e-6);

    // 2. Split mode: Brain uses JSON (returns text plan) while Actor overrides `tool_codec = "xml"`.
    let http_split = FakeHttpServer::start(|idx, req| {
        let body = req.json_body();
        let model = body.get("model").and_then(JsonVal::as_str).unwrap_or("");
        if idx == 0 && model == "split-brain-json" {
            FakeResponse::sse(
                "data: {\"id\":\"sb1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Click the center button.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            )
        } else if model == "split-actor-xml" {
            FakeResponse::sse(
                "data: {\"id\":\"sa1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"<click x=\\\"600\\\" y=\\\"400\\\"/>Actor XML clicked.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            )
        } else {
            FakeResponse::sse(
                "data: {\"id\":\"sb2\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Split done.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            )
        }
    });

    let cfg_split = sb.write(
        "split_role_codec.toml",
        &format!(
            r#"
version = 3
[providers.brain_p]
kind = "openai-compat"
endpoint = "{}/v1"
model = "split-brain-json"
tool_codec = "json"

[providers.actor_p]
kind = "openai-compat"
endpoint = "{}/v1"
model = "split-actor-xml"
tool_codec = "xml"

[routing]
topology = "split"
brain = {{ provider = "brain_p" }}
actor = {{ provider = "actor_p" }}
"#,
            http_split.base_url(),
            http_split.base_url()
        ),
    );

    let mut cmd_split = sb.command();
    cmd_split
        .arg("--config")
        .arg(&cfg_split)
        .arg("--json")
        .arg("run")
        .arg("--dev")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--max-turns")
        .arg("2")
        .arg("--task")
        .arg("Verify Split per-role actor XML codec");
    let out_split = run_cmd(cmd_split);
    assert!(
        out_split.status.success(),
        "Split per-role codec failed: {}",
        String::from_utf8_lossy(&out_split.stderr)
    );
    let rep_split =
        JsonVal::parse(&String::from_utf8_lossy(&out_split.stdout)).expect("split JSON");
    assert_eq!(
        rep_split.get("topology").and_then(JsonVal::as_str),
        Some("split")
    );
    let split_effects = rep_split
        .get("effects")
        .and_then(JsonVal::as_array)
        .expect("split effects");
    assert_eq!(split_effects.len(), 1);
    assert_eq!(
        split_effects[0].get("source").and_then(JsonVal::as_str),
        Some("actor")
    );
    let s_pt = split_effects[0]
        .get("action")
        .and_then(|a| a.get("click"))
        .and_then(|c| c.get("target"))
        .and_then(|t| t.get("point"))
        .expect("split click point");
    assert!((s_pt.get("x").and_then(JsonVal::as_f64).unwrap() - 0.6).abs() < 1e-6);
    assert!((s_pt.get("y").and_then(JsonVal::as_f64).unwrap() - 0.4).abs() < 1e-6);
}

#[test]
fn cli_stop_terminates_active_http_and_duplex_sessions() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    struct ReleaseOnDrop(Arc<AtomicBool>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    fn wait_child_exit(
        child: &mut std::process::Child,
        timeout: Duration,
    ) -> std::process::ExitStatus {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait().expect("poll child status") {
                return status;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
        panic!("child did not exit within {timeout:?} after `deskdive stop`");
    }

    fn wait_ready(rx: &std::sync::mpsc::Receiver<()>, label: &str, timeout: Duration) {
        rx.recv_timeout(timeout)
            .unwrap_or_else(|e| panic!("timed out waiting for {label} within {timeout:?}: {e}"));
    }

    fn stop_session_via_ipc_and_wait(
        sb: &TempSandbox,
        sock: &str,
        child: &mut std::process::Child,
        label: &str,
    ) {
        common::wait_for_ipc_ready(sock, Duration::from_secs(2));
        let mut stop_cmd = sb.command();
        stop_cmd
            .env("DESKDIVE_IPC_SOCKET", sock)
            .arg("--json")
            .arg("stop");
        let stop_out = run_cmd(stop_cmd);
        assert!(
            stop_out.status.success(),
            "{label} stop failed: {}",
            String::from_utf8_lossy(&stop_out.stderr)
        );
        let stop_json =
            JsonVal::parse(&String::from_utf8_lossy(&stop_out.stdout)).expect("stop JSON");
        assert_eq!(stop_json.get("ok").and_then(JsonVal::as_bool), Some(true));
        assert_eq!(
            stop_json.get("held_after").and_then(JsonVal::as_f64),
            Some(0.0)
        );
        assert!(
            stop_json.get("ipc_connected").is_none(),
            "expected live IPC listener response, got: {stop_json:?}"
        );
        let status = wait_child_exit(child, Duration::from_secs(3));
        assert!(
            status.success(),
            "{label} session must exit cleanly after IPC stop, got: {status}"
        );
    }

    let sb = TempSandbox::new("ipc_stop_sessions");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", false));

    // Subtest A: active HTTP `plan` session blocked waiting for model response.
    let (http_tx, http_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let http_release = Arc::new(AtomicBool::new(false));
    let _http_guard = ReleaseOnDrop(Arc::clone(&http_release));
    let http_release_srv = Arc::clone(&http_release);
    let http_srv = FakeHttpServer::start(move |_idx, _req| {
        let _ = http_tx.try_send(());
        let deadline = Instant::now() + Duration::from_secs(6);
        while !http_release_srv.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        FakeResponse::sse(
            "data: {\"id\":\"late\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"too late\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
        )
    });
    let http_cfg = sb.write(
        "http_stop.toml",
        &format!(
            r#"
version = 3
[providers.slow_http]
kind = "openai-compat"
endpoint = "{}/v1"
model = "slow-model"
[routing]
topology = "brain_only"
brain = {{ provider = "slow_http" }}
"#,
            http_srv.base_url()
        ),
    );
    let http_sock = sb.ipc_endpoint("http_stop");
    let mut http_cmd = sb.command();
    http_cmd
        .env("DESKDIVE_IPC_SOCKET", &http_sock)
        .arg("--config")
        .arg(&http_cfg)
        .arg("--json")
        .arg("plan")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--task")
        .arg("Wait for IPC stop in HTTP plan");
    let mut http_child = http_cmd.spawn().expect("spawn HTTP plan");
    wait_ready(&http_rx, "HTTP request arrival", Duration::from_secs(5));
    stop_session_via_ipc_and_wait(&sb, &http_sock, &mut http_child, "HTTP plan");
    http_release.store(true, Ordering::Release);

    // Subtest B: active Full-Duplex `run` session connected to WS server.
    let (ws_tx, ws_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let ws_srv = FakeWsServer::start(
        |_hs| WsHandshakeDecision::Accept { subprotocol: None },
        move |_hs, mut conn| {
            let _ = ws_tx.try_send(());
            let _ = conn.send_text(r#"{"type":"session.created"}"#);
            while let Some(frame) = conn.recv_frame() {
                if matches!(frame, WsFrame::Close) {
                    break;
                }
            }
        },
    );
    let duplex_cfg = sb.write(
        "duplex_stop.toml",
        &format!(
            r#"
version = 3
[providers.open_duplex]
kind = "openai-realtime"
endpoint = "{}"
model = "open-duplex"
[routing]
topology = "full_duplex"
duplex = {{ provider = "open_duplex" }}
"#,
            ws_srv.ws_url("/v1/realtime")
        ),
    );
    let duplex_sock = sb.ipc_endpoint("duplex_stop");
    let mut duplex_cmd = sb.command();
    duplex_cmd
        .env("DESKDIVE_IPC_SOCKET", &duplex_sock)
        .arg("--config")
        .arg(&duplex_cfg)
        .arg("--json")
        .arg("run")
        .arg("--dev")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--task")
        .arg("Wait for IPC stop in Duplex run");
    let mut duplex_child = duplex_cmd.spawn().expect("spawn Duplex run");
    wait_ready(&ws_rx, "WS session entry", Duration::from_secs(5));
    stop_session_via_ipc_and_wait(&sb, &duplex_sock, &mut duplex_child, "Duplex run");
}

#[test]
fn cli_doctor_auth_probes_configured_endpoints() {
    let sb = TempSandbox::new("doctor_auth_probe");
    let secret = "dd-secret-probe-token";
    let status = std::sync::Arc::new(std::sync::atomic::AtomicU16::new(401));
    let status_bg = std::sync::Arc::clone(&status);
    let srv = FakeHttpServer::start(move |_idx, _req| {
        let code = status_bg.load(std::sync::atomic::Ordering::Acquire);
        if code == 200 {
            FakeResponse::json_error(200, r#"{"data":[]}"#)
        } else {
            FakeResponse::json_error(401, r#"{"error":"unauthorized"}"#)
        }
    });
    let cfg = sb.write(
        "probe.toml",
        &format!(
            r#"
version = 3
[providers.ds]
kind = "openai-compat"
endpoint = "{}"
model = "m"
api_key_env = "TEST_AUTH_KEY"
[routing]
topology = "brain_only"
brain = {{ provider = "ds" }}
"#,
            srv.base_url()
        ),
    );
    for (code, expect_ok, prev_reqs) in [(401u16, false, 0usize), (200u16, true, 1usize)] {
        status.store(code, std::sync::atomic::Ordering::Release);
        let mut cmd = sb.command();
        cmd.env("TEST_AUTH_KEY", secret)
            .arg("--config")
            .arg(&cfg)
            .arg("--json")
            .arg("doctor")
            .arg("--auth");
        let out = run_cmd(cmd);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.success(),
            expect_ok,
            "stdout={stdout} stderr={stderr}"
        );
        assert!(!stdout.contains(secret) && !stderr.contains(secret));
        let reqs = srv.requests();
        assert_eq!(reqs.len(), prev_reqs + 1);
        let last = reqs.last().expect("captured probe request");
        assert_eq!(last.method, "GET");
        assert_eq!(last.target, "/v1/models");
        assert_eq!(
            last.headers.get("authorization").map(String::as_str),
            Some("Bearer dd-secret-probe-token")
        );
        let doc = JsonVal::parse(&stdout).expect("doctor JSON");
        assert_eq!(
            doc.get("auth_checked").and_then(JsonVal::as_bool),
            Some(true)
        );
        assert_eq!(
            doc.get("credentials_ok").and_then(JsonVal::as_bool),
            Some(expect_ok)
        );
        let probe = doc
            .get("auth_probes")
            .and_then(JsonVal::as_array)
            .and_then(|a| a.first())
            .expect("auth_probes[0]");
        assert_eq!(probe.get("ok").and_then(JsonVal::as_bool), Some(expect_ok));
        assert_eq!(
            probe.get("status_code").and_then(JsonVal::as_f64),
            Some(f64::from(code))
        );
    }
}

#[test]
fn bare_invocation_on_piped_stdin_serves_mcp_stdio() {
    let sb = TempSandbox::new("bare_mcp_stdio");
    let mut client = McpClient::spawn(sb.command());
    let init = client.initialize();
    assert!(
        init.get("result").is_some(),
        "expected initialize result, got: {init:?}"
    );
    let list = client.request("tools/list", "{}");
    let tools = list
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonVal::as_array)
        .expect("tools/list array");
    let mut names: Vec<&str> = tools
        .iter()
        .filter_map(|t| t.get("name").and_then(JsonVal::as_str))
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        vec![
            "desktop_act",
            "desktop_observe",
            "overlay_annotate",
            "session_resume",
            "session_status",
            "session_stop",
        ]
    );
    client.close_stdin();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(status) = client.child.try_wait().expect("try_wait bare mcp") {
            assert!(status.success(), "bare mcp exited with {status}");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "bare mcp did not exit cleanly after EOF"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn mcp_overlay_annotate_respects_private_apps_and_reports_unverified_identity() {
    let sb = TempSandbox::new("mcp_private_apps");
    let circle =
        r#"{"request_id":"101","shapes":[{"circle":{"center":{"x":0.5,"y":0.5},"radius_px":20}}]}"#;
    let clear = r#"{"request_id":"102","shapes":[]}"#;
    let mv = r#"{"request_id":"103","action":{"move":{"target":{"point":{"x":0.5,"y":0.5}}}}}"#;
    let priv_msg = "blocked by user boundaries: active window is restricted by private_apps";
    let term =
        r#"{"app_id":"WindowsTerminal.exe","title":"PowerShell","surface_id":"wgc","bounds":null}"#;
    let priv_cfg = r#"private_apps = ["1Password"]"#;

    let run = |tag: &str, b_toml: &str, win: Option<&str>, calls: &[(&str, &str)]| {
        let cfg = sb.write(
            &format!("{tag}.toml"),
            &format!(
                "version = 3\n[providers.p]\nkind = \"openai-compat\"\nendpoint = \"http://127.0.0.1:9/v1\"\nmodel = \"m\"\n[routing]\ntopology = \"brain_only\"\nbrain = {{ provider = \"p\" }}\n[boundaries]\n{b_toml}\n"
            ),
        );
        let mut cmd = sb.command();
        cmd.args([
            "--config",
            cfg.to_str().unwrap(),
            "--session",
            "x11",
            "mcp",
            "--attach-only",
        ]);
        if let Some(w) = win {
            let obs = sb.write(
                &format!("{tag}.json"),
                &sample_observation_json("null", true).replace(
                    r#""active_window": { "app_id": "com.example.App", "title": "Test", "surface_id": "1", "bounds": null }"#,
                    &format!(r#""active_window": {w}"#),
                ),
            );
            cmd.arg("--observation-json").arg(obs);
        }
        let mut c = McpClient::spawn(cmd);
        let _ = c.initialize();
        calls
            .iter()
            .map(|(t, a)| {
                let j = mcp_result_json(&c.call_tool(t, a));
                let s = j.get("status").and_then(JsonVal::as_str).unwrap_or("");
                let r = j.get("reason").and_then(JsonVal::as_str).unwrap_or("");
                (s.to_string(), r.to_string())
            })
            .collect::<Vec<_>>()
    };

    // 1. Non-private Windows WGC window (`bounds: null`) with `private_apps = ["1Password"]` succeeds.
    let ann_clr = [("overlay_annotate", circle), ("overlay_annotate", clear)];
    let r = run("term", priv_cfg, Some(term), &ann_clr);
    assert_eq!((r[0].0.as_str(), r[1].0.as_str()), ("annotated", "cleared"));

    // 2. Listed private app (`1Password.exe`, unrelated title) rejects annotate & act as restricted.
    let ann_mv = [("overlay_annotate", circle), ("desktop_act", mv)];
    let op = r#"{"app_id":"1Password.exe","title":"Unlock","surface_id":"wgc","bounds":null}"#;
    let r = run("1p", priv_cfg, Some(op), &ann_mv);
    assert_eq!((r[0].0.as_str(), r[0].1.as_str()), ("rejected", priv_msg));
    assert_eq!(
        (r[1].0.as_str(), r[1].1.as_str()),
        ("boundary_blocked", priv_msg)
    );

    // 3. Private title in another app (redacted on observation arrival) still rejects as restricted.
    let chr =
        r#"{"app_id":"chrome.exe","title":"1Password - Vault","surface_id":"wgc","bounds":null}"#;
    let r = run("chr", priv_cfg, Some(chr), &[("overlay_annotate", circle)]);
    assert_eq!((r[0].0.as_str(), r[0].1.as_str()), ("rejected", priv_msg));

    // 4. Unverified window (`app_id: null` or no observation) fails closed with unverified reason.
    let unv = r#"{"app_id":null,"title":"Unknown","surface_id":"wgc","bounds":null}"#;
    for (tag, win) in [("unv_app", Some(unv)), ("no_obs", None)] {
        let r = run(tag, priv_cfg, win, &ann_mv);
        assert_eq!(
            (r[0].0.as_str(), r[1].0.as_str()),
            ("rejected", "boundary_blocked")
        );
        for (_, reason) in &r {
            assert!(
                reason.contains("could not be verified") && reason.contains("private_apps"),
                "{reason}"
            );
            assert!(
                !reason.contains("active window is restricted by private_apps"),
                "{reason}"
            );
        }
    }

    // 5. Empty `private_apps = []` allows `overlay_annotate` cleanly.
    let r = run(
        "empty",
        "private_apps = []",
        Some(term),
        &[("overlay_annotate", circle)],
    );
    assert_eq!(r[0].0.as_str(), "annotated");

    // 6. `blocked_apps` is also enforced on `overlay_annotate` (including `.exe` basenames).
    let set = r#"{"app_id":"Settings.exe","title":"System","surface_id":"wgc","bounds":null}"#;
    let r = run(
        "blk",
        r#"blocked_apps = ["Settings"]"#,
        Some(set),
        &[("overlay_annotate", circle)],
    );
    assert_eq!(r[0].0.as_str(), "rejected");
    assert!(r[0].1.contains("Settings.exe") && r[0].1.contains("restricted by boundaries"));
}
