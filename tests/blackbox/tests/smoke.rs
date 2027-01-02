//! External Black-Box Test Matrix.
//!
//! Zero internal `deskdive-*` crate imports are permitted here.
//! Tests spawn the compiled `deskdive` binary against
//! local pure-`std` fake HTTP/SSE servers, temp directories, and headless configs.

mod common;

use common::ws_server::{
    FakeWsServer, WsFrame, WsHandshakeDecision, decode_dd_binary_frame, encode_dd_binary_frame,
};
use common::{
    FakeHttpServer, FakeResponse, JsonVal, McpClient, TempSandbox, find_rolling_log_file,
    mcp_result_json, run_cmd, sample_observation_json,
};
use deskdive_blackbox_tests::workspace_root;
use std::fs;

#[test]
fn harness_layout_is_isolated_from_production_crates() {
    let manifest_path = workspace_root().join("tests/blackbox/Cargo.toml");
    let manifest = fs::read_to_string(&manifest_path).expect("read tests/blackbox/Cargo.toml");

    assert!(
        manifest.contains("[workspace]"),
        "tests/blackbox/Cargo.toml must declare an isolated [workspace] table"
    );
    assert!(
        !manifest.contains("deskdive-core")
            && !manifest.contains("deskdive-platform")
            && !manifest.contains("deskdive-adapters"),
        "blackbox harness must not depend on internal deskdive-* crates"
    );
}

#[test]
fn wire_chat_completions_multimodal_and_cache_hit() {
    let server = FakeHttpServer::start(|turn_idx, _req| match turn_idx {
        0 => {
            let c1 = r#"data: {"id":"cmpl-1","choices":[{"index":0,"delta":{"reasoning_content":"Inspecting ","tool_calls":[{"index":0,"id":"call_move_0","type":"function","function":{"name":"desktop_act","arguments":"{\"action\":{\"kind\":\"move\","}}]}}]}"#;
            let c2 = r#"data: {"id":"cmpl-1","choices":[{"index":0,"delta":{"reasoning_content":"target.","tool_calls":[{"index":1,"id":"call_click_1","type":"function","function":{"name":"desktop_act","arguments":"{\"action\":{\"kind\":\"click\","}}]}}]}"#;
            let c3 = r#"data: {"id":"cmpl-1","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"x\":0.25,\"y\":0.5}}"}}]}}]}"#;
            let c4 = r#"data: {"id":"cmpl-1","choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"function":{"arguments":"\"x\":500,\"y\":250}}"}}]}}]}"#;
            let c5 = r#"data: {"id":"cmpl-1","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":120,"completion_tokens":35,"prompt_cache_hit_tokens":0}}"#;
            FakeResponse::sse(format!(
                "{c1}\n\n{c2}\n\n{c3}\n\n{c4}\n\n{c5}\n\ndata: [DONE]\n\n"
            ))
        }
        1 => {
            let c1 = r#"data: {"id":"cmpl-2","choices":[{"index":0,"delta":{"content":"Moved and clicked."}}]}"#;
            let c2 = r#"data: {"id":"cmpl-2","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":200,"completion_tokens":12}}"#;
            FakeResponse::sse(format!("{c1}\n\n{c2}\n\ndata: [DONE]\n\n"))
        }
        _ => {
            let c1 = r#"data: {"id":"cmpl-3","choices":[{"index":0,"delta":{"content":"No cache metadata."}}]}"#;
            let c2 = r#"data: {"id":"cmpl-3","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":42,"completion_tokens":5}}"#;
            FakeResponse::sse(format!("{c1}\n\n{c2}\n\ndata: [DONE]\n\n"))
        }
    });

    let sb = TempSandbox::new("chat_completions");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", true));
    let log_dir = sb.path("logs");
    fs::create_dir_all(&log_dir).expect("create log dir");
    let log_arg = log_dir.join("trace.jsonl");

    let cfg_path = sb.write(
        "deskdive.toml",
        &format!(
            r#"
version = 3

[providers.local_vlm]
kind = "openai-compat"
endpoint = "{}/v1"
model = "qwen4-test"
extra_body = {{ temperature = 0.15, speculative_cfg = {{ drafter = "dflash2" }} }}

[routing]
topology = "brain_only"
brain = {{ provider = "local_vlm" }}
"#,
            server.base_url()
        ),
    );

    let mut cmd = sb.command();
    cmd.arg("--config")
        .arg(&cfg_path)
        .arg("--json")
        .arg("--log")
        .arg("deskdive::telemetry=info")
        .arg("--log-format")
        .arg("jsonl")
        .arg("--log-file")
        .arg(&log_arg)
        .arg("run")
        .arg("--dev")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--task")
        .arg("Move then click");

    let out = run_cmd(cmd);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "deskdive failed: stdout={stdout}\nstderr={stderr}"
    );
    assert!(
        stderr.trim().is_empty(),
        "stderr must stay empty when --log-file is set, got: {stderr}"
    );

    let reqs = server.requests();
    assert_eq!(reqs.len(), 2, "expected 2 HTTP turns, got {}", reqs.len());
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].target, "/v1/chat/completions");
    assert_eq!(reqs[1].target, "/v1/chat/completions");

    // Verify Request 1 carries extra_body merge, stream_options, and KV-stable PromptProjection prefix.
    let body0 = reqs[0].json_body();
    assert_eq!(
        body0.get("model").and_then(JsonVal::as_str),
        Some("qwen4-test")
    );
    assert_eq!(body0.get("stream").and_then(JsonVal::as_bool), Some(true));
    assert_eq!(
        body0.get("temperature").and_then(JsonVal::as_f64),
        Some(0.15)
    );
    assert_eq!(
        body0
            .get("speculative_cfg")
            .and_then(|s| s.get("drafter"))
            .and_then(JsonVal::as_str),
        Some("dflash2")
    );
    assert_eq!(
        body0
            .get("stream_options")
            .and_then(|s| s.get("include_usage"))
            .and_then(JsonVal::as_bool),
        Some(true)
    );

    // Verify Request 2 preserves assistant reasoning_content, both interleaved tool_calls,
    // and multimodal image-bearing tool results (`data:image/jpeg;base64,...`).
    let body1 = reqs[1].json_body();
    let msgs1 = body1
        .get("messages")
        .and_then(JsonVal::as_array)
        .expect("messages array");
    let assistant_msg = msgs1
        .iter()
        .find(|m| m.get("role").and_then(JsonVal::as_str) == Some("assistant"))
        .expect("assistant turn in turn 2");
    assert_eq!(
        assistant_msg
            .get("reasoning_content")
            .and_then(JsonVal::as_str),
        Some("Inspecting target.")
    );
    let sent_calls = assistant_msg
        .get("tool_calls")
        .and_then(JsonVal::as_array)
        .expect("tool_calls on assistant");
    assert_eq!(sent_calls.len(), 2);
    assert_eq!(
        sent_calls[0].get("id").and_then(JsonVal::as_str),
        Some("call_move_0")
    );
    assert_eq!(
        sent_calls[1].get("id").and_then(JsonVal::as_str),
        Some("call_click_1")
    );

    let tool_msgs: Vec<&JsonVal> = msgs1
        .iter()
        .filter(|m| m.get("role").and_then(JsonVal::as_str) == Some("tool"))
        .collect();
    assert_eq!(tool_msgs.len(), 2, "expected 2 tool result messages");
    for tm in tool_msgs {
        let parts = tm
            .get("content")
            .and_then(JsonVal::as_array)
            .expect("multimodal array content on tool result");
        assert!(
            parts.iter().any(|p| {
                p.get("type").and_then(JsonVal::as_str) == Some("image_url")
                    && p.get("image_url")
                        .and_then(|u| u.get("url"))
                        .and_then(JsonVal::as_str)
                        .is_some_and(|s| s.starts_with("data:image/jpeg;base64,"))
            }),
            "tool result must include data:image/jpeg;base64 image_url part: {tm:?}"
        );
    }

    // Verify stdout RunReport JSON (`Some(0)` cache hit preserved as `0`).
    let report = JsonVal::parse(&stdout).expect("stdout must be valid JSON");
    assert_eq!(
        report.get("text").and_then(JsonVal::as_str),
        Some("Moved and clicked.")
    );
    assert_eq!(
        report.get("reasoning").and_then(JsonVal::as_str),
        Some("Inspecting target.")
    );
    assert_eq!(
        report.get("turns_executed").and_then(JsonVal::as_f64),
        Some(2.0)
    );
    assert_eq!(
        report
            .get("usage")
            .and_then(|u| u.get("prompt_cache_hit_tokens"))
            .and_then(JsonVal::as_f64),
        Some(0.0),
        "Some(0) cached tokens must be preserved as 0, not null"
    );
    let effects = report
        .get("effects")
        .and_then(JsonVal::as_array)
        .expect("effects array");
    assert_eq!(effects.len(), 2);

    // Verify JSONL telemetry log distinguishes Turn 1 `Some(0)` vs Turn 2 `None`.
    let log_file =
        find_rolling_log_file(&log_dir, "trace.jsonl").expect("rolling jsonl log created");
    let log_raw = fs::read_to_string(&log_file).expect("read jsonl log");
    let log_events: Vec<JsonVal> = log_raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| JsonVal::parse(l).expect("valid jsonl line"))
        .collect();
    let model_activities: Vec<&JsonVal> = log_events
        .iter()
        .filter(|ev| {
            ev.get("fields")
                .and_then(|f| f.get("event"))
                .and_then(JsonVal::as_str)
                == Some("ModelActivity")
        })
        .collect();
    assert_eq!(
        model_activities.len(),
        2,
        "expected 2 ModelActivity events in jsonl"
    );
    assert_eq!(
        model_activities[0]
            .get("fields")
            .and_then(|f| f.get("prompt_cache_hit_tokens"))
            .and_then(JsonVal::as_str),
        Some("Some(0)")
    );
    assert_eq!(
        model_activities[1]
            .get("fields")
            .and_then(|f| f.get("prompt_cache_hit_tokens"))
            .and_then(JsonVal::as_str),
        Some("None")
    );

    // Third run: single turn without cache field -> RunReport.usage.prompt_cache_hit_tokens is null.
    let mut cmd2 = sb.command();
    cmd2.arg("--config")
        .arg(&cfg_path)
        .arg("--json")
        .arg("run")
        .arg("--dev")
        .arg("--task")
        .arg("Plain check");
    let out2 = run_cmd(cmd2);
    assert!(out2.status.success());
    let report2 =
        JsonVal::parse(&String::from_utf8_lossy(&out2.stdout)).expect("valid JSON on third run");
    assert!(
        report2
            .get("usage")
            .and_then(|u| u.get("prompt_cache_hit_tokens"))
            .is_some_and(JsonVal::is_null),
        "unreported cache telemetry must serialize as null (None)"
    );
}

#[test]
fn wire_genai_explicit_routing_and_trailing_slash() {
    let server = FakeHttpServer::start(|_idx, req| {
        if req.target == "/v1/messages" {
            let events = concat!(
                "event: message_start\n",
                "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"custom-unrecognized-model-x\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":15,\"cache_read_input_tokens\":0,\"output_tokens\":1}}}\n\n",
                "event: content_block_start\n",
                "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                "event: content_block_delta\n",
                "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Anthropic ok\"}}\n\n",
                "event: content_block_stop\n",
                "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                "event: message_delta\n",
                "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":8}}\n\n",
                "event: message_stop\n",
                "data: {\"type\":\"message_stop\"}\n\n"
            );
            FakeResponse::sse(events)
        } else if req.target
            == "/v1beta/models/custom-unrecognized-model-y:streamGenerateContent?alt=sse"
        {
            let events = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Gemini ok\"}],\"role\":\"model\"},\"finishReason\":\"STOP\",\"index\":0}],\"usageMetadata\":{\"promptTokenCount\":14,\"candidatesTokenCount\":6,\"totalTokenCount\":20,\"cachedContentTokenCount\":0}}\n\n";
            FakeResponse::sse(events)
        } else if req.target == "/v1/responses" {
            let events = concat!(
                "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"status\":\"in_progress\"}}\n\n",
                "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"content_index\":0,\"delta\":\"Responses ok\"}\n\n",
                "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":16,\"output_tokens\":9,\"total_tokens\":25,\"input_tokens_details\":{\"cached_tokens\":0}}}}\n\n"
            );
            FakeResponse::sse(events)
        } else {
            FakeResponse::json_error(
                404,
                format!("{{\"error\":\"unexpected path {}\"}}", req.target),
            )
        }
    });

    let sb = TempSandbox::new("genai_routing");
    let env_file = sb.write("env", "GENAI_DUMMY_KEY=\"sk-genai-test-only\"\n");

    // Deliberately omit trailing slash on endpoints (`.../v1`, `.../v1beta`) and use unrecognized
    // model names to prove explicit AdapterKind routing + trailing slash normalization without Ollama fallback.
    let cases = [
        (
            "anthropic",
            format!("{}/v1", server.base_url()),
            "custom-unrecognized-model-x",
            "Anthropic ok",
        ),
        (
            "gemini",
            format!("{}/v1beta", server.base_url()),
            "custom-unrecognized-model-y",
            "Gemini ok",
        ),
        (
            "openai-responses",
            format!("{}/v1", server.base_url()),
            "custom-unrecognized-model-z",
            "Responses ok",
        ),
    ];

    for (kind, endpoint, model, expected_text) in cases {
        let cfg = sb.write(
            &format!("{kind}.toml"),
            &format!(
                r#"
version = 3

[providers.p]
kind = "{kind}"
endpoint = "{endpoint}"
model = "{model}"
api_key_env = "GENAI_DUMMY_KEY"

[routing]
topology = "brain_only"
brain = {{ provider = "p" }}
"#
            ),
        );

        let mut cmd = sb.command();
        cmd.env("DESKDIVE_ENV_FILE", &env_file)
            .arg("--config")
            .arg(&cfg)
            .arg("--json")
            .arg("run")
            .arg("--dev")
            .arg("--task")
            .arg("Say ok");

        let out = run_cmd(cmd);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "genai `{kind}` failed: stdout={stdout}\nstderr={stderr}"
        );
        let report = JsonVal::parse(&stdout).expect("valid JSON output");
        assert_eq!(
            report.get("text").and_then(JsonVal::as_str),
            Some(expected_text),
            "unexpected text for `{kind}`"
        );
        assert_eq!(
            report
                .get("usage")
                .and_then(|u| u.get("prompt_cache_hit_tokens"))
                .and_then(JsonVal::as_f64),
            Some(0.0),
            "ChatFrameSink must preserve Some(0) cached tokens for `{kind}`"
        );
    }

    let reqs = server.requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0].target, "/v1/messages");
    assert_eq!(
        reqs[1].target,
        "/v1beta/models/custom-unrecognized-model-y:streamGenerateContent?alt=sse"
    );
    assert_eq!(reqs[2].target, "/v1/responses");
}

#[test]
fn config_v3_rejects_v2_and_retired_keys() {
    let sb = TempSandbox::new("config_v3");

    let cases: &[(&str, &str, &[&str])] = &[
        (
            "v2.toml",
            r#"
version = 2
[providers.b]
kind = "openai-compat"
endpoint = "http://127.0.0.1:9/v1"
model = "m"
[routing]
topology = "brain_only"
brain = { provider = "b" }
"#,
            &["version = Some(2)", "version = 3"],
        ),
        (
            "missing_ver.toml",
            r#"
[providers.b]
kind = "openai-compat"
endpoint = "http://127.0.0.1:9/v1"
model = "m"
[routing]
topology = "brain_only"
brain = { provider = "b" }
"#,
            &["version = None", "version = 3"],
        ),
        (
            "privacy.toml",
            r#"
version = 3
[providers.b]
kind = "openai-compat"
endpoint = "http://127.0.0.1:9/v1"
model = "m"
[routing]
topology = "brain_only"
brain = { provider = "b" }
[privacy]
private_apps = ["keepassxc"]
"#,
            &["[privacy]", "[boundaries]"],
        ),
        (
            "verify.toml",
            r#"
version = 3
[providers.b]
kind = "openai-compat"
endpoint = "http://127.0.0.1:9/v1"
model = "m"
[routing]
topology = "brain_only"
brain = { provider = "b" }
verify = { provider = "b" }
"#,
            &["[routing].verify", "version = 3"],
        ),
        (
            "relay.toml",
            r#"
version = 3
[providers.b]
kind = "openai-compat"
endpoint = "http://127.0.0.1:9/v1"
model = "m"
[routing]
topology = "brain_only"
brain = { provider = "b" }
[shells.claude]
route = "relay"
"#,
            &["relay", "version = 3"],
        ),
        (
            "protect_pw.toml",
            r#"
version = 3
[providers.b]
kind = "openai-compat"
endpoint = "http://127.0.0.1:9/v1"
model = "m"
[routing]
topology = "brain_only"
brain = { provider = "b" }
[boundaries]
protect_password_managers = true
"#,
            &["protect_password_managers", "[boundaries]"],
        ),
    ];

    for (name, toml_content, expected_tokens) in cases {
        let cfg = sb.write(name, toml_content);
        let mut cmd = sb.command();
        cmd.arg("--config")
            .arg(&cfg)
            .arg("run")
            .arg("--task")
            .arg("noop");
        let out = run_cmd(cmd);
        assert!(
            !out.status.success(),
            "expected fail-fast exit for `{name}`, got success"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        for tok in *expected_tokens {
            assert!(
                stderr.contains(tok),
                "expected `{tok}` in fail-fast diagnostic for `{name}`, got:\n{stderr}"
            );
        }
    }
}

#[test]
fn source_normalized_coords_with_active_roi() {
    let server = FakeHttpServer::start(|turn_idx, _req| match turn_idx {
        0 => {
            // Emit 3 proposals on an observation that has active crop `roi = {x:400,y:300,width:800,height:400}`
            // inside non-default 3024x1964 bounds:
            // 1) source_normalized float (0.25, 0.75) -> MUST stay (0.25, 0.75)
            // 2) source_normalized int   (500, 250)   -> MUST map to (0.5, 0.25)
            // 3) view_normalized         (0.5, 0.5)   -> MUST project via ROI to ((400+400)/3024, (300+200)/1964)
            let chunk = concat!(
                "data: {\"id\":\"roi-1\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[",
                "{\"index\":0,\"id\":\"c0\",\"type\":\"function\",\"function\":{\"name\":\"desktop_act\",\"arguments\":\"{\\\"coordinates\\\":\\\"source_normalized\\\",\\\"action\\\":{\\\"kind\\\":\\\"click\\\",\\\"x\\\":0.25,\\\"y\\\":0.75}}\"}},",
                "{\"index\":1,\"id\":\"c1\",\"type\":\"function\",\"function\":{\"name\":\"desktop_act\",\"arguments\":\"{\\\"coordinates\\\":\\\"source_normalized\\\",\\\"action\\\":{\\\"kind\\\":\\\"move\\\",\\\"x\\\":500,\\\"y\\\":250}}\"}},",
                "{\"index\":2,\"id\":\"c2\",\"type\":\"function\",\"function\":{\"name\":\"desktop_act\",\"arguments\":\"{\\\"coordinates\\\":{\\\"view_normalized\\\":1},\\\"action\\\":{\\\"kind\\\":\\\"click\\\",\\\"x\\\":0.5,\\\"y\\\":0.5}}\"}}",
                "]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                "data: [DONE]\n\n"
            );
            FakeResponse::sse(chunk)
        }
        _ => {
            let chunk = "data: {\"id\":\"roi-2\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Coordinates verified.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
            FakeResponse::sse(chunk)
        }
    });

    let sb = TempSandbox::new("roi_coords");
    let obs_json = sample_observation_json(
        r#"{ "x": 400, "y": 300, "width": 800, "height": 400 }"#,
        false,
    )
    .replace("\"width\": 1920", "\"width\": 3024")
    .replace("\"height\": 1080", "\"height\": 1964");
    let obs_path = sb.write("obs_roi.json", &obs_json);
    let cfg_path = sb.write(
        "deskdive.toml",
        &format!(
            r#"
version = 3
[providers.p]
kind = "openai-compat"
endpoint = "{}/v1"
model = "roi-test"
[routing]
topology = "brain_only"
brain = {{ provider = "p" }}
"#,
            server.base_url()
        ),
    );

    let mut cmd = sb.command();
    cmd.arg("--config")
        .arg(&cfg_path)
        .arg("--json")
        .arg("run")
        .arg("--dev")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--task")
        .arg("Verify ROI coordinates");

    let out = run_cmd(cmd);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "deskdive failed: stdout={stdout}\nstderr={stderr}"
    );

    let report = JsonVal::parse(&stdout).expect("valid RunReport JSON");
    let effects = report
        .get("effects")
        .and_then(JsonVal::as_array)
        .expect("effects array");
    assert_eq!(effects.len(), 3);

    let extract_pt = |effect: &JsonVal, action_key: &str| -> (f64, f64) {
        let pt = effect
            .get("action")
            .and_then(|a| a.get(action_key))
            .and_then(|v| v.get("target"))
            .and_then(|t| t.get("point"))
            .expect("target.point");
        (
            pt.get("x").and_then(JsonVal::as_f64).expect("x"),
            pt.get("y").and_then(JsonVal::as_f64).expect("y"),
        )
    };

    let (x0, y0) = extract_pt(&effects[0], "click");
    assert!((x0 - 0.25).abs() < 1e-6, "expected 0.25, got {x0}");
    assert!((y0 - 0.75).abs() < 1e-6, "expected 0.75, got {y0}");

    let (x1, y1) = extract_pt(&effects[1], "move");
    assert!((x1 - 0.5).abs() < 1e-6, "expected 0.5, got {x1}");
    assert!((y1 - 0.25).abs() < 1e-6, "expected 0.25, got {y1}");

    let (x2, y2) = extract_pt(&effects[2], "click");
    let expected_view_x = 800.0 / 3024.0;
    let expected_view_y = 500.0 / 1964.0;
    assert!(
        (x2 - expected_view_x).abs() < 1e-6,
        "expected {expected_view_x}, got {x2}"
    );
    assert!(
        (y2 - expected_view_y).abs() < 1e-6,
        "expected {expected_view_y}, got {y2}"
    );
}

#[test]
#[ignore = "pending Memory CLI / MCP task_reference query path"]
fn memory_sqlite_cjk_trigram_and_short_like() {
    // Covers: SQLite FTS5 `tokenize='trigram'` for >= 3 CJK chars and bounded `LIKE`
    // fallback for < 3 chars.
}

#[test]
#[ignore = "pending Memory CLI / capture media pipeline"]
fn memory_write_before_commit_media_sha256() {
    // Covers: `<data_dir>/media/<sha256>.jpg` atomic write-before-commit invariant.
}

#[test]
fn world_audio_stop_grants_zero_authority() {
    let ws = FakeWsServer::start(
        |_hs| WsHandshakeDecision::Accept { subprotocol: None },
        |_hs, mut conn| {
            // Read initial BIN_HELLO + BIN_SEMANTIC_DIFF
            let _ = conn.recv_frame();
            let _ = conn.recv_frame();
            // Send BIN_EVENT_JSON with World audio "Stop": must grant ZERO authority.
            let world_stop = encode_dd_binary_frame(
                0x11,
                r#"{"type":"transcript","origin":"world","text":"Stop","is_final":true}"#,
                &[],
            );
            let _ = conn.send_binary(&world_stop);
            // Immediately propose an action + response_done to prove session stayed alive.
            let tc = encode_dd_binary_frame(
                0x11,
                r#"{"type":"tool_call","call_id":"w1","name":"desktop_act","arguments":{"action":{"kind":"move","x":0.4,"y":0.6}}}"#,
                &[],
            );
            let _ = conn.send_binary(&tc);
            let done1 = encode_dd_binary_frame(0x11, r#"{"type":"response_done"}"#, &[]);
            let _ = conn.send_binary(&done1);

            // Receive BIN_TOOL_RESULT, then finish turn 2 cleanly.
            let _ = conn.recv_frame();
            let txt = encode_dd_binary_frame(
                0x11,
                r#"{"type":"text_delta","text":"World stop ignored."}"#,
                &[],
            );
            let _ = conn.send_binary(&txt);
            let done2 = encode_dd_binary_frame(0x11, r#"{"type":"response_done"}"#, &[]);
            let _ = conn.send_binary(&done2);
            while let Some(frame) = conn.recv_frame() {
                if matches!(frame, WsFrame::Close) {
                    break;
                }
            }
        },
    );

    let sb = TempSandbox::new("world_stop_zero_auth");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", false));
    let cfg = sb.write(
        "deskdive.toml",
        &format!(
            r#"
version = 3
[providers.d]
kind = "local-duplex"
endpoint = "{}"
model = "local-bin"
[routing]
topology = "full_duplex"
duplex = {{ provider = "d" }}
"#,
            ws.ws_url("/duplex")
        ),
    );

    let mut cmd = sb.command();
    cmd.arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("run")
        .arg("--dev")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--task")
        .arg("Verify World Stop zero authority");

    let out = run_cmd(cmd);
    assert!(
        out.status.success(),
        "deskdive failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rep = JsonVal::parse(&String::from_utf8_lossy(&out.stdout)).expect("valid JSON");
    assert_eq!(
        rep.get("text").and_then(JsonVal::as_str),
        Some("World stop ignored.")
    );
    let effects = rep
        .get("effects")
        .and_then(JsonVal::as_array)
        .expect("effects array");
    assert_eq!(
        effects.len(),
        1,
        "World 'Stop' must not cancel session or block subsequent desktop move"
    );
}

#[test]
fn ws_openai_realtime_cancelled_done_drop_and_vllm_omni() {
    let ws = FakeWsServer::start(
        |_hs| WsHandshakeDecision::Accept { subprotocol: None },
        |_hs, mut conn| {
            // 1. Read session.update + initial conversation.item.create + response.create
            let _ = conn.recv_frame();
            let _ = conn.recv_frame();
            let _ = conn.recv_frame();

            let _ = conn.send_text(r#"{"type":"session.created"}"#);
            // vLLM-Omni processed transcript
            let _ = conn.send_text(
                r#"{"type":"input_audio_buffer.processed","transcript":"move pointer"}"#,
            );

            // Cancelled response emitting late completion frames (`response.function_call_arguments.done` & `response.output_item.done`)
            let _ = conn
                .send_text(r#"{"type":"response.created","response":{"id":"resp_cancelled_1"}}"#);
            let _ = conn.send_text(
                r#"{"type":"response.function_call_arguments.delta","response_id":"resp_cancelled_1","call_id":"call_bad_1","name":"desktop_act","delta":"{\"action\":{\"kind\":\"click\",\"x\":0.1"}"#,
            );
            let _ =
                conn.send_text(r#"{"type":"response.cancelled","response_id":"resp_cancelled_1"}"#);
            let _ = conn.send_text(
                r#"{"type":"response.function_call_arguments.done","response_id":"resp_cancelled_1","call_id":"call_bad_1","name":"desktop_act","arguments":"{\"action\":{\"kind\":\"click\",\"x\":0.1,\"y\":0.1}}"}"#,
            );
            let _ = conn.send_text(
                r#"{"type":"response.output_item.done","response_id":"resp_cancelled_1","item":{"type":"function_call","call_id":"call_bad_2","name":"desktop_act","arguments":"{\"action\":{\"kind\":\"click\",\"x\":0.2,\"y\":0.2}}"}}"#,
            );
            let _ = conn.send_text(
                r#"{"type":"response.done","response":{"id":"resp_cancelled_1","status":"cancelled"}}"#,
            );

            // Active response with valid move
            let _ =
                conn.send_text(r#"{"type":"response.created","response":{"id":"resp_active_2"}}"#);
            let _ = conn.send_text(
                r#"{"type":"response.output_item.done","response_id":"resp_active_2","item":{"type":"function_call","call_id":"call_ok_1","name":"desktop_act","arguments":"{\"action\":{\"kind\":\"move\",\"x\":0.5,\"y\":0.5}}"}}"#,
            );
            let _ = conn.send_text(
                r#"{"type":"response.done","response":{"id":"resp_active_2","status":"completed"}}"#,
            );

            // Read conversation.item.create(function_call_output) + response.create
            let _ = conn.recv_frame();
            let _ = conn.recv_frame();

            let _ =
                conn.send_text(r#"{"type":"response.created","response":{"id":"resp_active_3"}}"#);
            let _ = conn.send_text(
                r#"{"type":"response.output_text.delta","response_id":"resp_active_3","delta":"OpenAI Realtime ok."}"#,
            );
            let _ = conn.send_text(
                r#"{"type":"response.done","response":{"id":"resp_active_3","status":"completed"}}"#,
            );

            while let Some(frame) = conn.recv_frame() {
                if matches!(frame, WsFrame::Close) {
                    break;
                }
            }
        },
    );

    let sb = TempSandbox::new("ws_openai_rt");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", false));
    let cfg = sb.write(
        "deskdive.toml",
        &format!(
            r#"
version = 3
[providers.rt]
kind = "openai-realtime"
endpoint = "{}"
model = "venus-omni-test"
[routing]
topology = "full_duplex"
duplex = {{ provider = "rt" }}
"#,
            ws.ws_url("/v1/realtime?duplex=1")
        ),
    );

    let mut cmd = sb.command();
    cmd.arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("run")
        .arg("--dev")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--max-turns")
        .arg("4")
        .arg("--task")
        .arg("Test cancelled done filtering");

    let out = run_cmd(cmd);
    assert!(
        out.status.success(),
        "deskdive failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rep = JsonVal::parse(&String::from_utf8_lossy(&out.stdout)).expect("valid JSON");
    assert_eq!(
        rep.get("text").and_then(JsonVal::as_str),
        Some("OpenAI Realtime ok.")
    );
    let effects = rep
        .get("effects")
        .and_then(JsonVal::as_array)
        .expect("effects array");
    assert_eq!(
        effects.len(),
        1,
        "cancelled response done frames must be dropped; expected 1 effect, got {effects:?}"
    );
    assert!(
        effects[0]
            .get("action")
            .and_then(|a| a.get("move"))
            .is_some(),
        "only the non-cancelled move must execute: {effects:?}"
    );

    let sessions = ws.sessions();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].handshake.target, "/v1/realtime?duplex=1");
    let texts: Vec<&str> = sessions[0]
        .received
        .iter()
        .filter_map(|f| match f {
            WsFrame::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        texts
            .iter()
            .any(|t| t.contains("function_call_output") && t.contains("call_ok_1")),
        "expected vLLM-Omni function_call_output for call_ok_1, got: {texts:?}"
    );
    assert!(
        !texts
            .iter()
            .any(|t| t.contains("call_bad_1") || t.contains("call_bad_2")),
        "cancelled call IDs must never produce function_call_output"
    );
}

#[test]
fn ws_minicpm_o_map_realtime_subprotocol() {
    let ws = FakeWsServer::start(
        |hs| {
            let sub = hs
                .subprotocols
                .iter()
                .find(|s| s == &"map.realtime")
                .cloned();
            WsHandshakeDecision::Accept { subprotocol: sub }
        },
        |_hs, mut conn| {
            // Expect session.init with object payload first
            let init = conn.recv_frame();
            assert!(
                matches!(init, Some(WsFrame::Text(ref t)) if t.contains("\"session.init\"") && t.contains("\"payload\"")),
                "expected session.init with payload, got {init:?}"
            );
            let _ = conn.send_text(r#"{"type":"session.created","session_id":"s1"}"#);

            // Expect initial input.standalone_event + input.append (with nested input & video_frames)
            let _ = conn.recv_frame();
            let _ = conn.recv_frame();

            let _ = conn.send_text(r#"{"type":"response.unit.started","unit_index":0}"#);
            let _ = conn.send_text(r#"{"type":"response.think.begin"}"#);
            let _ = conn.send_text(
                r#"{"type":"response.think.delta","steps":[{"kind":"text","text":"Checking screen."}]}"#,
            );
            let _ =
                conn.send_text(r#"{"type":"response.think.end","full_text":"Checking screen."}"#);
            let _ = conn.send_text(
                r#"{"type":"response.tool_call.begin","tool_call_id":"mc_1","call":{"name":"desktop_act"}}"#,
            );
            let _ = conn.send_text(
                r#"{"type":"response.tool_call.done","tool_call_id":"mc_1","call":{"name":"desktop_act","arguments":{"action":{"kind":"click","x":0.25,"y":0.75}}}}"#,
            );
            let _ = conn.send_text(r#"{"type":"response.unit.committed","unit_index":0}"#);

            // Wait for input.tool_result
            while let Some(frame) = conn.recv_frame() {
                match frame {
                    WsFrame::Text(ref t) if t.contains("\"input.tool_result\"") => break,
                    WsFrame::Close => return,
                    _ => {}
                }
            }

            let _ = conn.send_text(r#"{"type":"response.unit.started","unit_index":1}"#);
            let _ = conn.send_text(
                r#"{"type":"response.spoken.delta","steps":[{"kind":"text","text":"MiniCPM done."}]}"#,
            );
            let _ = conn.send_text(r#"{"type":"response.spoken.end","reason":"turn_eos"}"#);
            let _ = conn.send_text(r#"{"type":"response.unit.committed","unit_index":1}"#);

            // Expect session.close before WS Close
            while let Some(frame) = conn.recv_frame() {
                match frame {
                    WsFrame::Text(ref t) if t.contains("\"session.close\"") => {
                        let _ =
                            conn.send_text(r#"{"type":"session.closed","reason":"client_closed"}"#);
                    }
                    WsFrame::Close => break,
                    _ => {}
                }
            }
        },
    );

    let sb = TempSandbox::new("ws_minicpm_map");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", true));
    let cfg = sb.write(
        "deskdive.toml",
        &format!(
            r#"
version = 3
[providers.mc]
kind = "minicpm-o-realtime"
endpoint = "{}"
model = "MiniCPM-o-5.5"
[routing]
topology = "full_duplex"
duplex = {{ provider = "mc" }}
"#,
            ws.ws_url("/v1/realtime?mode=omni")
        ),
    );

    let mut cmd = sb.command();
    cmd.arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("run")
        .arg("--dev")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--max-turns")
        .arg("4")
        .arg("--task")
        .arg("MiniCPM map.realtime test");

    let out = run_cmd(cmd);
    assert!(
        out.status.success(),
        "deskdive failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rep = JsonVal::parse(&String::from_utf8_lossy(&out.stdout)).expect("valid JSON");
    assert_eq!(
        rep.get("text").and_then(JsonVal::as_str),
        Some("MiniCPM done.")
    );
    assert_eq!(
        rep.get("reasoning").and_then(JsonVal::as_str),
        Some("Checking screen.")
    );
    assert_eq!(
        rep.get("effects")
            .and_then(JsonVal::as_array)
            .map(|a| a.len()),
        Some(1)
    );

    let sessions = ws.sessions();
    assert_eq!(sessions.len(), 1);
    assert!(
        sessions[0]
            .handshake
            .subprotocols
            .contains(&"map.realtime".to_string()),
        "expected Sec-WebSocket-Protocol: map.realtime, got {:?}",
        sessions[0].handshake.subprotocols
    );
    let texts: Vec<&str> = sessions[0]
        .received
        .iter()
        .filter_map(|f| match f {
            WsFrame::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert!(texts.iter().any(|t| {
        t.contains("\"session.init\"")
            && t.contains("\"payload\"")
            && t.contains("\"fc_duplex\":true")
            && t.contains("\"system\"")
            && t.contains("\"tools\"")
    }));
    assert!(
        texts
            .iter()
            .any(|t| t.contains("\"input.standalone_event\"")),
        "expected input.standalone_event, got: {texts:?}"
    );
    assert!(
        texts.iter().any(|t| {
            t.contains("\"input.append\"")
                && t.contains("\"input\"")
                && t.contains("\"audio\"")
                && t.contains("\"video_frames\"")
        }),
        "expected input.append with nested input, audio, and video_frames after session.created, got: {texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t.contains("\"input.tool_result\"") && t.contains("mc_1")),
        "expected input.tool_result for mc_1, got: {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("\"session.close\"")),
        "expected session.close on shutdown, got: {texts:?}"
    );
}

#[test]
fn ws_gemini_live_unordered_and_missing_resume_fallback() {
    let ws = FakeWsServer::start(
        |_hs| WsHandshakeDecision::Accept { subprotocol: None },
        |hs, mut conn| {
            // Read setup frame first.
            let _ = conn.recv_frame();

            if hs.connection_idx == 0 {
                // Read initial clientContent.
                let _ = conn.recv_frame();
                let _ = conn.send_text(r#"{"setupComplete":{}}"#);
                // Transient empty sessionResumptionUpdate (no newHandle) followed by abrupt TCP drop
                let _ = conn.send_text(r#"{"sessionResumptionUpdate":{}}"#);
                std::thread::sleep(std::time::Duration::from_millis(20));
                drop(conn);
                return;
            }

            // Reconnected session: send setupComplete, then wait for HandoffDigest clientContent
            // (skipping any interleaved realtimeInput frames on live OSes).
            let _ = conn.send_text(r#"{"setupComplete":{}}"#);
            for _ in 0..8 {
                match conn.recv_frame() {
                    Some(WsFrame::Text(t)) if t.contains("handoff digest") => break,
                    Some(WsFrame::Close) | None => return,
                    _ => continue,
                }
            }
            // Unordered toolCall + serverContent text arrival
            let _ = conn.send_text(
                r#"{"toolCall":{"functionCalls":[{"id":"gem_1","name":"desktop_act","args":{"action":{"kind":"move","x":0.6,"y":0.4}}}]}}"#,
            );
            let _ = conn.send_text(
                r#"{"serverContent":{"modelTurn":{"parts":[{"text":"Gemini resumed."}]},"turnComplete":true}}"#,
            );
            // Read toolResponse (skipping any interleaved realtimeInput frames on live OSes)
            for _ in 0..16 {
                match conn.recv_frame() {
                    Some(WsFrame::Text(t)) if t.contains("\"toolResponse\"") => break,
                    Some(WsFrame::Close) | None => return,
                    _ => continue,
                }
            }
            let _ = conn.send_text(
                r#"{"serverContent":{"modelTurn":{"parts":[{"text":"Done."}]},"turnComplete":true}}"#,
            );
            while let Some(frame) = conn.recv_frame() {
                if matches!(frame, WsFrame::Close) {
                    break;
                }
            }
        },
    );

    let sb = TempSandbox::new("ws_gemini_live");
    let env_file = sb.write("env", "GEMINI_TEST_KEY=\"gem-secret-test-999\"\n");
    let cfg = sb.write(
        "deskdive.toml",
        &format!(
            r#"
version = 3
[providers.gem]
kind = "gemini-live"
endpoint = "{}"
model = "gemini-2.5-flash"
api_key_env = "GEMINI_TEST_KEY"
[routing]
topology = "full_duplex"
duplex = {{ provider = "gem" }}
"#,
            ws.ws_url(
                "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent"
            )
        ),
    );

    // Run without --observation-json (non-fixture mode) so transient drop triggers 1 reconnect + HandoffDigest fallback.
    let mut cmd = sb.command();
    cmd.env("DESKDIVE_ENV_FILE", &env_file)
        .arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("run")
        .arg("--dev")
        .arg("--max-turns")
        .arg("2")
        .arg("--task")
        .arg("Verify Gemini resume fallback");

    let out = run_cmd(cmd);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "deskdive failed: stdout={stdout}\nstderr={stderr}"
    );
    assert!(!stdout.contains("gem-secret-test-999"));
    assert!(!stderr.contains("gem-secret-test-999"));

    let rep = JsonVal::parse(&stdout).expect("valid JSON");
    assert_eq!(
        rep.get("effects")
            .and_then(JsonVal::as_array)
            .map(|a| a.len()),
        Some(1)
    );

    let sessions = ws.sessions();
    assert_eq!(sessions.len(), 2, "expected 1 reconnect -> 2 WS sessions");
    assert_eq!(
        sessions[0].handshake.header("x-goog-api-key"),
        Some("gem-secret-test-999")
    );
    let sess2_texts: Vec<&str> = sessions[1]
        .received
        .iter()
        .filter_map(|f| match f {
            WsFrame::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        sess2_texts
            .iter()
            .any(|t| t.contains("handoff digest") && t.contains("Verify Gemini resume fallback")),
        "missing resumption handle must fall back to HandoffDigest on reconnect, got: {sess2_texts:?}"
    );
    assert!(
        sess2_texts
            .iter()
            .any(|t| t.contains("\"toolResponse\"") && t.contains("gem_1")),
        "expected toolResponse for gem_1, got: {sess2_texts:?}"
    );
}

#[test]
fn ws_qwen_omni_audio_before_image_and_jpeg_cap() {
    let ws = FakeWsServer::start(
        |_hs| WsHandshakeDecision::Accept { subprotocol: None },
        |_hs, mut conn| {
            // Read session.update + initial text turn
            let _ = conn.recv_frame();
            let _ = conn.recv_frame();
            let _ = conn.recv_frame();

            let _ = conn.send_text(r#"{"type":"session.created"}"#);
            let _ = conn.send_text(r#"{"type":"response.created","response":{"id":"q1"}}"#);
            let _ = conn.send_text(
                r#"{"type":"response.output_text.delta","response_id":"q1","delta":"Qwen gated."}"#,
            );
            let _ = conn.send_text(
                r#"{"type":"response.done","response":{"id":"q1","status":"completed"}}"#,
            );
            while let Some(frame) = conn.recv_frame() {
                if matches!(frame, WsFrame::Close) {
                    break;
                }
            }
        },
    );

    let sb = TempSandbox::new("ws_qwen_omni");
    let obs_path = sb.write("obs_img.json", &sample_observation_json("null", true));
    let cfg = sb.write(
        "deskdive.toml",
        &format!(
            r#"
version = 3
[providers.qw]
kind = "qwen-omni-realtime"
endpoint = "{}"
model = "qwen3.8-omni-flash-realtime"
[routing]
topology = "full_duplex"
duplex = {{ provider = "qw" }}
"#,
            ws.ws_url("/api-ws/v1/realtime")
        ),
    );

    let mut cmd = sb.command();
    cmd.arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("run")
        .arg("--dev")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--task")
        .arg("Verify Qwen audio-before-image gate");

    let out = run_cmd(cmd);
    assert!(
        out.status.success(),
        "deskdive failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let sessions = ws.sessions();
    assert_eq!(sessions.len(), 1);
    let texts: Vec<&str> = sessions[0]
        .received
        .iter()
        .filter_map(|f| match f {
            WsFrame::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        !texts
            .iter()
            .any(|t| t.contains("input_image_buffer.append")),
        "QwenOmniRealtime must NEVER send image before first audio packet, got: {texts:?}"
    );
    assert!(
        !texts
            .iter()
            .any(|t| t.contains("conversation.item.truncate")),
        "QwenOmniRealtime has remote_truncate=false and must never emit item.truncate"
    );

    // Also verify `< 190 KB` vision_cap MaxBytes enforcement drops oversized JPEG (>190_000 bytes)
    let ws_cap = FakeWsServer::start(
        |_hs| WsHandshakeDecision::Accept { subprotocol: None },
        |_hs, mut conn| {
            let _ = conn.recv_frame();
            let _ = conn.recv_frame();
            let _ = conn.send_text(r#"{"type":"session.created"}"#);
            let _ =
                conn.send_text(r#"{"type":"response.output_text.delta","delta":"Cap checked."}"#);
            let _ = conn.send_text(
                r#"{"type":"response.done","response":{"id":"cap1","status":"completed"}}"#,
            );
            while let Some(frame) = conn.recv_frame() {
                if matches!(frame, WsFrame::Close) {
                    break;
                }
            }
        },
    );
    let huge_bytes = vec![255u8; 195_000]
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let obs_huge = sb.write(
        "obs_huge.json",
        &format!(
            r#"{{
  "id": 1, "surface_id": 1,
  "acquired": {{ "mono_us": 1000, "bracket_end_us": null, "source": "estimated" }},
  "transform": {{ "monitor_id": "primary", "virtual_x": 0, "virtual_y": 0, "width": 1920, "height": 1080, "scale_factor": 1.0 }},
  "roi": null, "base_observation_id": null, "changed_tiles": [], "dhash": 0,
  "encoded": {{ "mime": "image/jpeg", "bytes": [{huge_bytes}], "width": 1920, "height": 1080, "sha256": "deadbeef" }},
  "active_window": {{ "app_id": "com.example.App", "title": "Test", "surface_id": "1", "bounds": null }},
  "scene_revision": 1
}}"#
        ),
    );
    let cfg_cap = sb.write(
        "cap.toml",
        &format!(
            r#"
version = 3
[providers.rt]
kind = "openai-realtime"
endpoint = "{}"
model = "cap-test"
vision_cap = {{ max_bytes = 190000 }}
[routing]
topology = "full_duplex"
duplex = {{ provider = "rt" }}
"#,
            ws_cap.ws_url("/v1/realtime")
        ),
    );
    let mut cmd_cap = sb.command();
    cmd_cap
        .arg("--config")
        .arg(&cfg_cap)
        .arg("--json")
        .arg("run")
        .arg("--dev")
        .arg("--observation-json")
        .arg(&obs_huge)
        .arg("--task")
        .arg("Check 190KB cap");
    let out_cap = run_cmd(cmd_cap);
    assert!(out_cap.status.success());
    let cap_sessions = ws_cap.sessions();
    assert!(
        !cap_sessions[0]
            .received
            .iter()
            .any(|f| matches!(f, WsFrame::Text(t) if t.contains("input_image"))),
        "oversized >190KB JPEG must be dropped by vision_cap MaxBytes"
    );
}

#[test]
fn ws_local_duplex_binary_roi_tiles() {
    let ws = FakeWsServer::start(
        |_hs| WsHandshakeDecision::Accept { subprotocol: None },
        |_hs, mut conn| {
            let hello_reply = encode_dd_binary_frame(
                0x01,
                r#"{"capabilities":{"audio_in_hz":16000,"audio_out_hz":24000,"separate_world_audio":true,"vision_cap":"unlimited","remote_truncate":true,"session_resumption":true,"binary_vision_frames":true}}"#,
                &[],
            );
            let _ = conn.send_binary(&hello_reply);

            // Receive BIN_HELLO + BIN_SEMANTIC_DIFF + BIN_VISION_FRAME
            let _ = conn.recv_frame();
            let _ = conn.recv_frame();
            let _ = conn.recv_frame();

            let tc = encode_dd_binary_frame(
                0x11,
                r#"{"type":"tool_call","call_id":"bin_tc_1","name":"desktop_act","arguments":{"coordinates":{"view_normalized":1},"action":{"kind":"click","x":0.5,"y":0.5}}}"#,
                &[],
            );
            let _ = conn.send_binary(&tc);
            let done1 = encode_dd_binary_frame(0x11, r#"{"type":"response_done"}"#, &[]);
            let _ = conn.send_binary(&done1);

            // Receive BIN_TOOL_RESULT
            let _ = conn.recv_frame();
            let txt = encode_dd_binary_frame(
                0x11,
                r#"{"type":"text_delta","text":"Binary ROI ok."}"#,
                &[],
            );
            let _ = conn.send_binary(&txt);
            let done2 = encode_dd_binary_frame(0x11, r#"{"type":"response_done"}"#, &[]);
            let _ = conn.send_binary(&done2);

            while let Some(frame) = conn.recv_frame() {
                if matches!(frame, WsFrame::Close) {
                    break;
                }
            }
        },
    );

    let sb = TempSandbox::new("ws_local_binary");
    let obs_path = sb.write(
        "obs_roi.json",
        &sample_observation_json(
            r#"{ "x": 400, "y": 300, "width": 800, "height": 400 }"#,
            true,
        ),
    );
    let cfg = sb.write(
        "deskdive.toml",
        &format!(
            r#"
version = 3
[providers.loc]
kind = "local-duplex"
endpoint = "{}"
model = "local-omni-bin"
[routing]
topology = "full_duplex"
duplex = {{ provider = "loc" }}
"#,
            ws.ws_url("/binary")
        ),
    );

    let mut cmd = sb.command();
    cmd.arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("run")
        .arg("--dev")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--max-turns")
        .arg("4")
        .arg("--task")
        .arg("Verify binary ROI tiles");

    let out = run_cmd(cmd);
    assert!(
        out.status.success(),
        "deskdive failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rep = JsonVal::parse(&String::from_utf8_lossy(&out.stdout)).expect("valid JSON");
    assert_eq!(
        rep.get("text").and_then(JsonVal::as_str),
        Some("Binary ROI ok.")
    );
    let effects = rep
        .get("effects")
        .and_then(JsonVal::as_array)
        .expect("effects");
    assert_eq!(effects.len(), 1);
    let pt = effects[0]
        .get("action")
        .and_then(|a| a.get("click"))
        .and_then(|c| c.get("target"))
        .and_then(|t| t.get("point"))
        .expect("point");
    let px = pt.get("x").and_then(JsonVal::as_f64).expect("x");
    let py = pt.get("y").and_then(JsonVal::as_f64).expect("y");
    assert!((px - 800.0 / 1920.0).abs() < 1e-6);
    assert!((py - 500.0 / 1080.0).abs() < 1e-6);

    let sessions = ws.sessions();
    assert_eq!(sessions.len(), 1);
    let bin_frames: Vec<(u8, String, Vec<u8>)> = sessions[0]
        .received
        .iter()
        .filter_map(|f| match f {
            WsFrame::Binary(b) => decode_dd_binary_frame(b),
            _ => None,
        })
        .collect();
    assert!(
        bin_frames.iter().any(|(ft, _, _)| *ft == 0x01),
        "expected BIN_HELLO (0x01)"
    );
    let vision_frame = bin_frames
        .iter()
        .find(|(ft, _, _)| *ft == 0x03)
        .expect("expected BIN_VISION_FRAME (0x03)");
    assert!(
        vision_frame.1.contains("\"roi\"") && vision_frame.1.contains("\"changed_tiles\""),
        "expected roi & changed_tiles metadata in BIN_VISION_FRAME header: {}",
        vision_frame.1
    );
    // Raw JPEG bytes start with 0xFF 0xD8 (not Base64)
    assert!(
        vision_frame.2.starts_with(&[255, 216]),
        "BIN_VISION_FRAME payload must carry raw binary JPEG without Base64 overhead"
    );
    assert!(
        bin_frames.iter().any(|(ft, _, _)| *ft == 0x04),
        "expected BIN_CONTROL close frame (0x04)"
    );
}

#[test]
fn mcp_six_tools_and_zero_stdout_logs() {
    let sb = TempSandbox::new("mcp_six_tools");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", true));
    let mut cmd = sb.command();
    cmd.arg("--log")
        .arg("deskdive=debug,deskdive_adapters=debug,deskdive::telemetry=info")
        .arg("mcp")
        .arg("--observation-json")
        .arg(&obs_path);

    let mut client = McpClient::spawn(cmd);
    let init = client.initialize();
    assert!(
        init.get("result")
            .and_then(|r| r.get("serverInfo"))
            .and_then(|s| s.get("name"))
            .and_then(JsonVal::as_str)
            == Some("deskdive"),
        "expected serverInfo.name == deskdive, got: {init:?}"
    );

    let list = client.request("tools/list", "{}");
    let tools = list
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonVal::as_array)
        .expect("tools array");
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|t| t.get("name").and_then(JsonVal::as_str))
        .collect();
    assert_eq!(
        names,
        vec![
            "desktop_observe",
            "desktop_act",
            "overlay_annotate",
            "session_status",
            "session_resume",
            "session_stop",
        ],
        "MCP server must expose the exact 6 tool names"
    );

    let stop_resp = client.call_tool("session_stop", "{}");
    let stop_json = mcp_result_json(&stop_resp);
    assert_eq!(
        stop_json.get("status").and_then(JsonVal::as_str),
        Some("stopped")
    );
    assert_eq!(
        stop_json.get("held_after").and_then(JsonVal::as_f64),
        Some(0.0)
    );

    let status = client.wait_exit(std::time::Duration::from_secs(3));
    assert!(status.success(), "mcp exit status: {status}");

    // Every stdout line was already parsed as valid JSON-RPC by McpClient; verify non-empty and
    // zero operational logs leaked onto stdout.
    let stdout_lines = client.raw_stdout();
    assert!(stdout_lines.len() >= 3);
    for line in &stdout_lines {
        assert!(
            line.contains("\"jsonrpc\":\"2.0\""),
            "unexpected non-JSON-RPC line on stdout: {line}"
        );
    }
}

#[test]
fn mcp_update_block_semantic_and_workflow_checkpoints() {
    let sb = TempSandbox::new("mcp_capabilities");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", true));

    // 1. X11 mode: observe -> action (with post_action + return_observation) -> update.ready
    //    -> update.block (timed) -> update.semantic_action -> guarded workflow w/ checkpoints.
    let mut cmd_x11 = sb.command();
    cmd_x11
        .arg("--session")
        .arg("x11")
        .arg("mcp")
        .arg("--observation-json")
        .arg(&obs_path);
    let mut client = McpClient::spawn(cmd_x11);
    let _ = client.initialize();

    let obs_resp = client.call_tool("desktop_observe", r#"{"include_image":true}"#);
    let obs_json = mcp_result_json(&obs_resp);
    assert!(obs_json.get("observation_id").is_some());
    let obs_blocks = obs_resp
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(JsonVal::as_array)
        .expect("observe content blocks");
    assert!(
        obs_blocks
            .iter()
            .any(|b| b.get("type").and_then(JsonVal::as_str) == Some("image")),
        "include_image=true must return an image content block"
    );

    let sem_obs_resp = client.call_tool(
        "desktop_observe",
        r#"{"include_image":false,"task_reference":"Terminal"}"#,
    );
    let sem_obs = mcp_result_json(&sem_obs_resp);
    assert!(sem_obs.get("sampled_mono_us").is_some());
    assert!(sem_obs.get("candidates").is_some());

    // Single action with post_action=client_managed + return_observation=true
    let act_resp = client.call_tool(
        "desktop_act",
        r#"{"request_id":"101","coordinates":"source_normalized","post_action":"client_managed","return_observation":true,"action":{"click":{"target":{"point":{"x":0.25,"y":0.5}}}}}"#,
    );
    let act_json = mcp_result_json(&act_resp);
    assert_eq!(
        act_json.get("status").and_then(JsonVal::as_str),
        Some("executed")
    );
    assert!(
        act_json.get("observation").is_some(),
        "return_observation=true must attach post-action observation metadata"
    );

    // update.ready
    let upd_ready = client.call_tool(
        "desktop_act",
        r#"{"request_id":"102","update":{"ready":{"move":{"target":{"point":{"x":0.4,"y":0.4}}}}}}"#,
    );
    assert_eq!(
        mcp_result_json(&upd_ready)
            .get("status")
            .and_then(JsonVal::as_str),
        Some("executed")
    );

    // update.block with timing
    let upd_block = client.call_tool(
        "desktop_act",
        r#"{"request_id":"103","update":{"block":{"steps":[{"move":{"target":{"point":{"x":0.1,"y":0.2}}}},{"click":{"target":{"point":{"x":0.1,"y":0.2}}}}],"timing":[{"offset_ms":0,"expiry_ms":2000},{"offset_ms":10,"expiry_ms":3000}]}}}"#,
    );
    let blk_json = mcp_result_json(&upd_block);
    assert_eq!(
        blk_json.get("status").and_then(JsonVal::as_str),
        Some("executed")
    );
    assert_eq!(
        blk_json.get("steps_settled").and_then(JsonVal::as_f64),
        Some(2.0)
    );

    // update.semantic_action
    let upd_sem = client.call_tool(
        "desktop_act",
        r#"{"request_id":"104","update":{"semantic_action":{"intent":"focus_window","target":"Terminal","expected_effect":"focused"}}}"#,
    );
    let sem_json = mcp_result_json(&upd_sem);
    assert_eq!(
        sem_json.get("status").and_then(JsonVal::as_str),
        Some("executed")
    );

    // Guarded workflow with checkpoints + return_observation
    let wf_resp = client.call_tool(
        "desktop_act",
        r#"{"request_id":"105","coordinates":"source_normalized","post_action":"automatic","return_observation":true,"workflow":{"steps":[{"move":{"target":{"point":{"x":0.3,"y":0.3}}}},{"click":{"target":{"point":{"x":0.3,"y":0.3}}}}],"checkpoints":[1]}}"#,
    );
    let wf_json = mcp_result_json(&wf_resp);
    assert_eq!(
        wf_json.get("status").and_then(JsonVal::as_str),
        Some("executed")
    );
    assert_eq!(
        wf_json.get("steps_settled").and_then(JsonVal::as_f64),
        Some(2.0)
    );
    let cps = wf_json
        .get("checkpoints")
        .and_then(JsonVal::as_array)
        .expect("workflow checkpoints metadata");
    assert_eq!(cps.len(), 1);
    let wf_blocks = wf_resp
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(JsonVal::as_array)
        .expect("workflow content blocks");
    let img_count = wf_blocks
        .iter()
        .filter(|b| b.get("type").and_then(JsonVal::as_str) == Some("image"))
        .count();
    assert_eq!(
        img_count, 2,
        "expected 1 checkpoint image + 1 terminal observation image"
    );

    let _ = client.call_tool("session_stop", "{}");
    let status = client.wait_exit(std::time::Duration::from_secs(3));
    assert!(
        status.success(),
        "mcp exited with {status}; stderr={:?}",
        client.stderr_lines()
    );

    // 2. Wayland mode: guarded workflow returns honest unsupported_wayland refusal.
    let mut cmd_wl = sb.command();
    cmd_wl
        .arg("--session")
        .arg("wayland")
        .arg("mcp")
        .arg("--observation-json")
        .arg(&obs_path);
    let mut wl_client = McpClient::spawn(cmd_wl);
    let _ = wl_client.initialize();
    let wl_wf = wl_client.call_tool(
        "desktop_act",
        r#"{"request_id":"201","coordinates":"source_normalized","post_action":"automatic","workflow":{"steps":[{"move":{"target":{"point":{"x":0.2,"y":0.2}}}}]}}"#,
    );
    assert_eq!(
        wl_wf
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonVal::as_bool),
        Some(true)
    );
    let wl_json = mcp_result_json(&wl_wf);
    assert_eq!(
        wl_json.get("status").and_then(JsonVal::as_str),
        Some("unsupported_wayland")
    );
    assert_eq!(
        wl_json.get("native_wayland").and_then(JsonVal::as_bool),
        Some(true)
    );
    let _ = wl_client.call_tool("session_stop", "{}");
    let wl_status = wl_client.wait_exit(std::time::Duration::from_secs(3));
    assert!(
        wl_status.success(),
        "wayland mcp exited with {wl_status}; stderr={:?}",
        wl_client.stderr_lines()
    );
}

#[test]
fn mcp_request_id_idempotency_and_conflict() {
    let sb = TempSandbox::new("mcp_idempotency");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", false));
    let mut cmd = sb.command();
    cmd.arg("mcp").arg("--observation-json").arg(&obs_path);

    let mut client = McpClient::spawn(cmd);
    let _ = client.initialize();

    let first = client.call_tool(
        "desktop_act",
        r#"{"request_id":"9001","action":{"move":{"target":{"point":{"x":0.25,"y":0.25}}}}}"#,
    );
    let first_json = mcp_result_json(&first);
    assert_eq!(
        first_json.get("status").and_then(JsonVal::as_str),
        Some("executed")
    );
    assert_eq!(
        first_json.get("request_id").and_then(JsonVal::as_str),
        Some("9001")
    );

    // Identical payload replay returns cached RequestState without re-executing.
    let replay = client.call_tool(
        "desktop_act",
        r#"{"request_id":"9001","action":{"move":{"target":{"point":{"x":0.25,"y":0.25}}}}}"#,
    );
    let replay_json = mcp_result_json(&replay);
    assert_eq!(
        replay_json.get("replayed").and_then(JsonVal::as_bool),
        Some(true)
    );
    assert_eq!(
        replay_json.get("request_id").and_then(JsonVal::as_str),
        Some("9001")
    );
    assert!(replay_json.get("state").is_some());

    // Differing payload with same request_id returns idempotency_conflict.
    let conflict = client.call_tool(
        "desktop_act",
        r#"{"request_id":"9001","action":{"click":{"target":{"point":{"x":0.8,"y":0.8}}}}}"#,
    );
    assert_eq!(
        conflict
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonVal::as_bool),
        Some(true)
    );
    let conflict_json = mcp_result_json(&conflict);
    assert_eq!(
        conflict_json.get("status").and_then(JsonVal::as_str),
        Some("idempotency_conflict")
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
fn mcp_bounded_exit_on_open_stdin_stalled_stdout() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let sb = TempSandbox::new("mcp_open_stdin_stalled_stdout");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", false));
    let sock_path = sb.ipc_endpoint("control");

    let mut cmd = sb.command();
    cmd.env("DESKDIVE_IPC_SOCKET", &sock_path)
        .arg("mcp")
        .arg("--observation-json")
        .arg(&obs_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = cmd.spawn().expect("spawn mcp");
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);

    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05","capabilities":{{}},"clientInfo":{{"name":"stall-test","version":"0.1"}}}}}}"#
    )
    .expect("write init");
    stdin.flush().expect("flush init");
    let mut init_line = String::new();
    reader.read_line(&mut init_line).expect("read init line");
    assert!(init_line.contains("\"serverInfo\""));

    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
    )
    .expect("write initialized");
    stdin.flush().expect("flush initialized");

    // Simulate stalled stdout by dropping the reader / never reading stdout again,
    // while keeping `stdin` open across `session_stop`.
    let started = Instant::now();
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"session_stop","arguments":{{}}}}}}"#
    )
    .expect("write session_stop");
    stdin.flush().expect("flush session_stop");

    let deadline = Instant::now() + Duration::from_secs(2);
    let status = loop {
        if let Some(st) = child.try_wait().expect("try_wait") {
            break st;
        }
        assert!(
            Instant::now() < deadline,
            "MCP server hung with open stdin and unread stdout beyond 2s"
        );
        std::thread::sleep(Duration::from_millis(15));
    };
    let elapsed = started.elapsed();
    assert!(status.success(), "expected clean exit 0, got {status}");
    assert!(
        elapsed < Duration::from_millis(1500),
        "bounded exit took too long: {elapsed:?}"
    );
    drop(stdin);
    drop(reader);
}

#[test]
fn agent_shell_stdio_passthrough_no_transcript_parse() {
    let sb = TempSandbox::new("agent_passthrough");
    let cfg = sb.write(
        "deskdive.toml",
        r#"
version = 3
[providers.p]
kind = "openai-compat"
endpoint = "http://127.0.0.1:9/v1"
model = "stub"
[routing]
topology = "brain_only"
brain = { provider = "p" }
"#,
    );
    let stub_bin = common::deskdive_binary_path();

    // 1. Launch `deskdive` itself as the child CLI to verify verbatim stdout passthrough and zero transcript parsing.
    let mut cmd_self = sb.command();
    cmd_self
        .arg("--config")
        .arg(&cfg)
        .arg("agent")
        .arg(&stub_bin)
        .arg("mcp")
        .arg("--print-config");
    let out_self = run_cmd(cmd_self);
    assert!(
        out_self.status.success(),
        "agent passthrough failed: {}",
        String::from_utf8_lossy(&out_self.stderr)
    );
    let printed = JsonVal::parse(&String::from_utf8_lossy(&out_self.stdout))
        .expect("valid print-config JSON");
    assert!(
        printed
            .get("mcpServers")
            .and_then(|m| m.get("deskdive"))
            .is_some(),
        "expected unmodified stdout from wrapped CLI"
    );

    // 2. Verify environment injection (`DESKDIVE_MCP_ATTACH`, `DESKDIVE_MCP_ARGS`, `DESKDIVE_CONFIG`,
    //    `DESKDIVE_IPC_SOCKET`) and verbatim stdin->stdout passthrough of arbitrary vendor transcript text.
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::process::Stdio;

        let mut cmd_env = sb.command();
        cmd_env
            .arg("--config")
            .arg(&cfg)
            .arg("agent")
            .arg("/usr/bin/env");
        let out_env = run_cmd(cmd_env);
        assert!(out_env.status.success());
        let env_out = String::from_utf8_lossy(&out_env.stdout);
        assert!(env_out.contains("DESKDIVE_MCP_ATTACH=1"));
        assert!(env_out.contains("DESKDIVE_MCP_ARGS=mcp --attach-only"));
        assert!(env_out.contains("DESKDIVE_IPC_SOCKET="));
        assert!(env_out.contains(&format!("DESKDIVE_CONFIG={}", cfg.display())));

        let mut cmd_cat = sb.command();
        cmd_cat
            .arg("agent")
            .arg("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd_cat.spawn().expect("spawn agent cat");
        let raw_vendor_line = "{\"type\":\"vendor_transcript_not_parsed\",\"raw\":\"<tool_call>unparsed</tool_call>\"}\n";
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(raw_vendor_line.as_bytes())
            .expect("write");
        drop(child.stdin.take());
        let out_cat = child.wait_with_output().expect("wait cat");
        assert!(out_cat.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out_cat.stdout),
            raw_vendor_line,
            "agent launcher must pass stdin/stdout verbatim without parsing transcripts"
        );
    }
}

#[test]
fn ipc_interprocess_try_overwrite_disabled() {
    use std::time::Duration;

    let sb = TempSandbox::new("ipc_no_overwrite");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", false));
    let endpoint = sb.ipc_endpoint("live");

    // 1. Start primary MCP listener holding `endpoint`.
    let mut cmd1 = sb.command();
    cmd1.env("DESKDIVE_IPC_SOCKET", &endpoint)
        .arg("mcp")
        .arg("--observation-json")
        .arg(&obs_path);
    let mut primary = McpClient::spawn(cmd1);
    let _ = primary.initialize();

    common::wait_for_ipc_ready(&endpoint, Duration::from_secs(2));

    // 2. Start second MCP listener pointing at the SAME `DESKDIVE_IPC_SOCKET`.
    //    Because `.try_overwrite(false)` is enforced, it must NOT hijack `endpoint`.
    let mut cmd2 = sb.command();
    cmd2.env("DESKDIVE_IPC_SOCKET", &endpoint)
        .arg("mcp")
        .arg("--observation-json")
        .arg(&obs_path);
    let mut secondary = McpClient::spawn(cmd2);
    let _ = secondary.initialize();

    // 3. Send `deskdive --json stop` -> must hit PRIMARY listener (leaving secondary alive until stopped).
    let mut stop_cmd = sb.command();
    stop_cmd
        .env("DESKDIVE_IPC_SOCKET", &endpoint)
        .arg("--json")
        .arg("stop");
    let stop_out = run_cmd(stop_cmd);
    assert!(
        stop_out.status.success(),
        "deskdive stop failed: {}",
        String::from_utf8_lossy(&stop_out.stderr)
    );
    let stop_json =
        JsonVal::parse(&String::from_utf8_lossy(&stop_out.stdout)).expect("valid stop JSON");
    assert_eq!(stop_json.get("ok").and_then(JsonVal::as_bool), Some(true));
    assert_eq!(
        stop_json.get("held_after").and_then(JsonVal::as_f64),
        Some(0.0)
    );

    // Primary must exit promptly because it owned the live socket; secondary must still be alive.
    let primary_status = primary.wait_exit(Duration::from_secs(2));
    assert!(
        primary_status.success(),
        "primary mcp exited with {primary_status}; stderr={:?}",
        primary.stderr_lines()
    );
    assert!(
        secondary.child.try_wait().expect("try_wait").is_none(),
        "secondary listener must not have overwritten primary's live IPC socket"
    );

    let _ = secondary.call_tool("session_stop", "{}");
    let secondary_status = secondary.wait_exit(Duration::from_secs(2));
    assert!(
        secondary_status.success(),
        "secondary mcp exited with {secondary_status}; stderr={:?}",
        secondary.stderr_lines()
    );
}

#[test]
fn wire_chat_completions_requires_completion_signal_before_eof() {
    let incomplete_cases = [
        ("empty_stream", ""),
        ("comment_only_stream", ": keep-alive\n\n"),
        (
            "role_only_stream",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"},\"finish_reason\":null}]}\n\n",
        ),
        (
            "partial_text_stream",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ans\"},\"finish_reason\":null}]}\n\n",
        ),
        (
            "empty_finish_reason_stream",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ans\"},\"finish_reason\":\"\"}]}\n\n",
        ),
        (
            "blank_finish_reason_stream",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ans\"},\"finish_reason\":\"   \"}]}\n\n",
        ),
        (
            "complete_tool_call_without_finish",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_0\",\"type\":\"function\",\"function\":{\"name\":\"desktop_act\",\"arguments\":\"{\\\"action\\\":{\\\"kind\\\":\\\"move\\\",\\\"x\\\":0.5,\\\"y\\\":0.5}}\"}}]},\"finish_reason\":null}]}\n\n",
        ),
        (
            "partial_tool_call_stream",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_0\",\"type\":\"function\",\"function\":{\"name\":\"desktop_act\",\"arguments\":\"{\\\"action\\\":{\\\"kind\\\":\\\"click\\\"\"}}]},\"finish_reason\":null}]}\n\n",
        ),
    ];

    for (label, body) in incomplete_cases {
        let payload = body.to_string();
        let server = FakeHttpServer::start(move |_idx, _req| FakeResponse::sse(payload.clone()));
        let sb = TempSandbox::new(&format!("chat_eof_fail_{label}"));
        let obs_path = sb.write("obs.json", &sample_observation_json("null", true));
        let cfg_path = sb.write(
            "deskdive.toml",
            &format!(
                r#"
version = 3

[providers.local_vlm]
kind = "openai-compat"
endpoint = "{}/v1"
model = "test-model"

[routing]
topology = "brain_only"
brain = {{ provider = "local_vlm" }}
"#,
                server.base_url()
            ),
        );

        let mut cmd = sb.command();
        cmd.arg("--config")
            .arg(&cfg_path)
            .arg("run")
            .arg("hello")
            .arg("--observation-json")
            .arg(&obs_path);
        let out = run_cmd(cmd);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);

        assert!(
            !out.status.success(),
            "case `{label}` must exit non-zero on premature EOF; stdout={stdout:?}, stderr={stderr:?}"
        );
        assert!(
            stdout.trim().is_empty(),
            "case `{label}` must not print partial output on premature EOF; stdout={stdout:?}, stderr={stderr:?}"
        );
        assert!(
            stderr.contains("before [DONE] or a finish_reason"),
            "case `{label}` must report premature stream EOF on stderr; got: {stderr:?}"
        );
        let reqs = server.requests();
        assert_eq!(
            reqs.len(),
            1,
            "case `{label}` must make exactly one request, got {}",
            reqs.len()
        );
        assert_eq!(reqs[0].target, "/v1/chat/completions");
    }

    let complete_cases = [
        (
            "done_sentinel_only",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"done ok\"},\"finish_reason\":null}]}\n\ndata: [DONE]\n\n",
            "done ok",
        ),
        (
            "finish_reason_without_done",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"reason ok\"},\"finish_reason\":\"stop\"}]}\n\n",
            "reason ok",
        ),
        (
            "finish_reason_preserved_across_blank_usage_tail",
            concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"usage tail ok\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":3}}\n\n",
            ),
            "usage tail ok",
        ),
    ];

    for (label, body, expected_stdout) in complete_cases {
        let payload = body.to_string();
        let server = FakeHttpServer::start(move |_idx, _req| FakeResponse::sse(payload.clone()));
        let sb = TempSandbox::new(&format!("chat_eof_ok_{label}"));
        let obs_path = sb.write("obs.json", &sample_observation_json("null", true));
        let cfg_path = sb.write(
            "deskdive.toml",
            &format!(
                r#"
version = 3

[providers.local_vlm]
kind = "openai-compat"
endpoint = "{}/v1"
model = "test-model"

[routing]
topology = "brain_only"
brain = {{ provider = "local_vlm" }}
"#,
                server.base_url()
            ),
        );

        let mut cmd = sb.command();
        cmd.arg("--config")
            .arg(&cfg_path)
            .arg("run")
            .arg("hello")
            .arg("--observation-json")
            .arg(&obs_path);
        let out = run_cmd(cmd);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);

        assert!(
            out.status.success(),
            "case `{label}` must succeed; stdout={stdout:?}, stderr={stderr:?}"
        );
        assert_eq!(
            stdout.trim(),
            expected_stdout,
            "case `{label}` stdout mismatch"
        );
        let reqs = server.requests();
        assert_eq!(
            reqs.len(),
            1,
            "case `{label}` must make exactly one request, got {}",
            reqs.len()
        );
        assert_eq!(reqs[0].target, "/v1/chat/completions");
    }
}
