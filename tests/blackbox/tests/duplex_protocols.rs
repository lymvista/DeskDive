//! Black-Box Tests: `Hybrid` topology (Duplex + async Brain +
//! single-task limit), protocol aliases (`map-realtime`, `dashscope-realtime`),
//! declarative `ProviderConfig` overrides (`headers`, `query_params`, `subprotocol`,
//! `tool_codec`, `audio_in_hz`, `audio_out_hz`, `vision_cap`), header secret redaction,
//! and adversarial WS cancellation/error cases.
//!
//! Zero internal `deskdive-*` crate imports are permitted here.

mod common;

use common::ws_server::{FakeWsServer, WsFrame, WsHandshakeDecision, encode_dd_binary_frame};
use common::{
    FakeHttpServer, FakeResponse, JsonVal, TempSandbox, find_rolling_log_file, run_cmd,
    sample_observation_json,
};
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

#[test]
fn hybrid_duplex_delegates_to_brain_and_enforces_single_brain_limit() {
    let brain_calls = Arc::new(AtomicUsize::new(0));
    let brain_calls_srv = Arc::clone(&brain_calls);

    let http = FakeHttpServer::start(move |_idx, req| {
        let count = brain_calls_srv.fetch_add(1, Ordering::AcqRel);
        if count == 0 {
            // Hold Brain task briefly so the second concurrent `delegate_to_brain` hits the single-task limit.
            std::thread::sleep(Duration::from_millis(200));
        }
        let body = req.json_body();
        let msgs = body
            .get("messages")
            .and_then(JsonVal::as_array)
            .expect("messages");
        // Verify multimodal observation image reached Brain
        let has_img = msgs.iter().any(|m| {
            m.get("content")
                .and_then(JsonVal::as_array)
                .is_some_and(|parts| {
                    parts
                        .iter()
                        .any(|p| p.get("type").and_then(JsonVal::as_str) == Some("image_url"))
                })
        });
        assert!(
            has_img,
            "Hybrid Brain turn must receive latest observation image"
        );

        FakeResponse::sse(
            "data: {\"id\":\"br-1\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"br_click_1\",\"type\":\"function\",\"function\":{\"name\":\"desktop_act\",\"arguments\":\"{\\\"action\\\":{\\\"kind\\\":\\\"click\\\",\\\"x\\\":0.75,\\\"y\\\":0.25}}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",
        )
    });

    let ws = FakeWsServer::start(
        |_hs| WsHandshakeDecision::Accept { subprotocol: None },
        |_hs, mut conn| {
            // Read session.update + initial observation + initial SemanticDiff
            let _ = conn.recv_frame();
            let _ = conn.recv_frame();
            let _ = conn.recv_frame();
            let _ = conn.send_text(r#"{"type":"session.created"}"#);

            // Issue TWO delegate_to_brain calls back-to-back in the same turn:
            // #1 must succeed; #2 must be rejected because max 1 async Brain task may run.
            let _ = conn.send_text(r#"{"type":"response.created","response":{"id":"hyb_1"}}"#);
            let _ = conn.send_text(
                r#"{"type":"response.output_item.done","response_id":"hyb_1","item":{"type":"function_call","call_id":"del_1","name":"delegate_to_brain","arguments":{"goal":"click upper right"}}}"#,
            );
            let _ = conn.send_text(
                r#"{"type":"response.output_item.done","response_id":"hyb_1","item":{"type":"function_call","call_id":"del_2","name":"delegate_to_brain","arguments":{"goal":"second concurrent task"}}}"#,
            );
            let _ = conn.send_text(
                r#"{"type":"response.done","response":{"id":"hyb_1","status":"completed"}}"#,
            );

            // Wait until Duplex receives Brain completion SemanticDiff (plus del_1/del_2 tool outputs & Brain tool result).
            let mut saw_brain_completed = false;
            for _ in 0..16 {
                let Some(frame) = conn.recv_frame() else {
                    break;
                };
                if let WsFrame::Text(txt) = frame
                    && txt.contains("Brain task 1 completed")
                {
                    saw_brain_completed = true;
                    break;
                }
            }
            assert!(
                saw_brain_completed,
                "Duplex must receive SemanticDiff after async Brain task completes"
            );

            let _ = conn.send_text(r#"{"type":"response.created","response":{"id":"hyb_2"}}"#);
            let _ = conn.send_text(
                r#"{"type":"response.output_text.delta","response_id":"hyb_2","delta":"Hybrid complete."}"#,
            );
            let _ = conn.send_text(
                r#"{"type":"response.done","response":{"id":"hyb_2","status":"completed"}}"#,
            );

            while let Some(frame) = conn.recv_frame() {
                if matches!(frame, WsFrame::Close) {
                    break;
                }
            }
        },
    );

    let sb = TempSandbox::new("hybrid_duplex_brain");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", true));
    let cfg = sb.write(
        "deskdive.toml",
        &format!(
            r#"
version = 3
[providers.duplex_rt]
kind = "openai-realtime"
endpoint = "{}"
model = "duplex-front"

[providers.brain_http]
kind = "openai-compat"
endpoint = "{}/v1"
model = "brain-vlm"

[routing]
topology = "hybrid"
duplex = {{ provider = "duplex_rt" }}
brain = {{ provider = "brain_http" }}
"#,
            ws.ws_url("/v1/realtime?duplex=1"),
            http.base_url()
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
        .arg("Test Hybrid Brain delegation");

    let out = run_cmd(cmd);
    assert!(
        out.status.success(),
        "Hybrid run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rep = JsonVal::parse(&String::from_utf8_lossy(&out.stdout)).expect("valid JSON");
    assert_eq!(
        rep.get("topology").and_then(JsonVal::as_str),
        Some("hybrid")
    );
    assert_eq!(
        rep.get("text").and_then(JsonVal::as_str),
        Some("Hybrid complete.")
    );
    let effects = rep
        .get("effects")
        .and_then(JsonVal::as_array)
        .expect("effects");
    assert_eq!(effects.len(), 1);
    assert_eq!(
        effects[0].get("source").and_then(JsonVal::as_str),
        Some("brain")
    );
    assert_eq!(
        brain_calls.load(Ordering::Acquire),
        1,
        "only 1 Brain HTTP turn may execute despite 2 delegate_to_brain calls"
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
        texts
            .iter()
            .any(|t| t.contains("del_1") && t.contains("delegated task 1 to async Brain")),
        "del_1 must be acknowledged to Duplex: {texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t.contains("del_2") && t.contains("at most one async Brain task")),
        "del_2 must be rejected with single-Brain-task limit: {texts:?}"
    );
}

#[test]
fn protocol_aliases_overrides_and_secret_header_redaction() {
    const WS_SECRET_HDR: &str = "ws-hdr-secret-alpha-77777";
    const HTTP_SECRET_HDR: &str = "http-hdr-secret-beta-88888";

    // 1. Test `kind = "map-realtime"` alias + custom `subprotocol`, `query_params`,
    //    `headers`, `audio_in_hz`, `audio_out_hz`, and `vision_cap`.
    let ws = FakeWsServer::start(
        |hs| {
            let sub = hs
                .subprotocols
                .iter()
                .find(|s| s == &"custom.map.v2")
                .cloned();
            WsHandshakeDecision::Accept { subprotocol: sub }
        },
        |_hs, mut conn| {
            let init = conn.recv_frame();
            assert!(
                matches!(init, Some(WsFrame::Text(ref t)) if t.contains("\"session.init\"") && t.contains("\"sample_rate\":24000")),
                "expected session.init with audio_in_hz=24000 override, got {init:?}"
            );
            let _ = conn.send_text(r#"{"type":"session.created"}"#);
            let _ = conn.recv_frame();
            let _ = conn.send_text(r#"{"type":"output.text","text":"alias ok."}"#);
            let _ = conn.send_text(r#"{"type":"turn.done","response_id":"proto_1"}"#);
            while let Some(frame) = conn.recv_frame() {
                if matches!(frame, WsFrame::Close) {
                    break;
                }
            }
        },
    );

    let sb = TempSandbox::new("proto_overrides");
    // Sample JPEG has 14 bytes; vision_cap = { max_bytes = 10 } must drop it!
    let obs_path = sb.write("obs_14b.json", &sample_observation_json("null", true));
    let log_dir = sb.path("logs");
    fs::create_dir_all(&log_dir).expect("create logs dir");
    let log_path = log_dir.join("proto_trace.jsonl");

    let cfg_ws = sb.write(
        "proto_ws.toml",
        &format!(
            r#"
version = 3
[providers.map_p]
kind = "map-realtime"
endpoint = "{}"
model = "custom-omni-model"
subprotocol = "custom.map.v2"
query_params = {{ mode = "omni", duplex = "1" }}
headers = {{ "X-Ws-Secret" = "{WS_SECRET_HDR}", "X-Client" = "deskdive-proto" }}
audio_in_hz = 24000
audio_out_hz = 48000
vision_cap = {{ max_bytes = 10 }}

[routing]
topology = "full_duplex"
duplex = {{ provider = "map_p" }}
"#,
            ws.ws_url("/v1/realtime?existing=yes")
        ),
    );

    let mut cmd_ws = sb.command();
    cmd_ws
        .arg("--config")
        .arg(&cfg_ws)
        .arg("--json")
        .arg("--log")
        .arg("deskdive::telemetry=info,deskdive_adapters=debug")
        .arg("--log-format")
        .arg("jsonl")
        .arg("--log-file")
        .arg(&log_path)
        .arg("run")
        .arg("--dev")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--task")
        .arg("WS overrides");
    let out_ws = run_cmd(cmd_ws);
    let stdout_ws = String::from_utf8_lossy(&out_ws.stdout);
    let stderr_ws = String::from_utf8_lossy(&out_ws.stderr);
    assert!(
        out_ws.status.success(),
        "WS overrides run failed: stdout={stdout_ws}\nstderr={stderr_ws}"
    );
    assert!(!stdout_ws.contains(WS_SECRET_HDR));
    assert!(!stderr_ws.contains(WS_SECRET_HDR));

    let sessions = ws.sessions();
    assert_eq!(sessions.len(), 1);
    let hs = &sessions[0].handshake;
    assert!(
        hs.target.starts_with("/v1/realtime?")
            && hs.target.contains("existing=yes")
            && hs.target.contains("mode=omni")
            && hs.target.contains("duplex=1"),
        "expected merged query_params in WS target, got: {}",
        hs.target
    );
    assert_eq!(hs.header("x-ws-secret"), Some(WS_SECRET_HDR));
    assert_eq!(hs.header("x-client"), Some("deskdive-proto"));
    assert_eq!(hs.subprotocols, vec!["custom.map.v2".to_string()]);
    assert!(
        !sessions[0]
            .received
            .iter()
            .any(|f| matches!(f, WsFrame::Text(t) if t.contains("video_frames"))),
        "vision_cap max_bytes=10 must drop 14-byte JPEG"
    );

    if let Some(rolled) = find_rolling_log_file(&log_dir, "proto_trace.jsonl") {
        let log_raw = fs::read_to_string(rolled).expect("read log");
        assert!(
            !log_raw.contains(WS_SECRET_HDR),
            "WS header secret leaked to JSONL telemetry log!"
        );
    }

    // 2. Test `kind = "dashscope-realtime"` alias + WS 401 secret header redaction
    let ws_err = FakeWsServer::start(
        |_hs| WsHandshakeDecision::Reject {
            status: 401,
            body: format!("{{\"error\":\"rejected secret {WS_SECRET_HDR}\"}}"),
        },
        |_hs, _conn| {},
    );
    let cfg_ds = sb.write(
        "dashscope_err.toml",
        &format!(
            r#"
version = 3
[providers.ds]
kind = "dashscope-realtime"
endpoint = "{}"
model = "dashscope-test"
headers = {{ "Authorization" = "Bearer {WS_SECRET_HDR}" }}
[routing]
topology = "full_duplex"
duplex = {{ provider = "ds" }}
"#,
            ws_err.ws_url("/api-ws/v1/realtime")
        ),
    );
    let mut cmd_ds = sb.command();
    cmd_ds
        .arg("--config")
        .arg(&cfg_ds)
        .arg("run")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--task")
        .arg("Trigger WS 401 redaction");
    let out_ds = run_cmd(cmd_ds);
    assert!(!out_ds.status.success());
    let ds_err = String::from_utf8_lossy(&out_ds.stderr);
    assert!(
        !ds_err.contains(WS_SECRET_HDR),
        "WS header secret leaked in error output: {ds_err}"
    );
    let ds_sessions = ws_err.sessions();
    assert_eq!(ds_sessions.len(), 1);
    assert_eq!(
        ds_sessions[0].handshake.header("authorization"),
        Some(format!("Bearer {WS_SECRET_HDR}").as_str())
    );

    // 3. Test HTTP `ChatCompletionsAdapter` `headers`, `query_params`, `tool_codec = "xml"`,
    //    and HTTP 401 secret header redaction.
    let http = FakeHttpServer::start(|idx, _req| {
        if idx == 0 {
            FakeResponse::sse(
                "data: {\"id\":\"h1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"<think>xml reason</think><speech>Clicking now</speech><click x=\\\"500\\\" y=\\\"250\\\"/>XML override done.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            )
        } else {
            FakeResponse::json_error(
                401,
                format!("{{\"error\":\"bad header {HTTP_SECRET_HDR}\"}}"),
            )
        }
    });

    let cfg_http = sb.write(
        "http_override.toml",
        &format!(
            r#"
version = 3
[providers.h]
kind = "openai-compat"
endpoint = "{}/v1"
model = "http-override"
headers = {{ "X-Custom-Auth" = "{HTTP_SECRET_HDR}" }}
query_params = {{ api_version = "2027-01", mode = "fast" }}
tool_codec = "xml"
[routing]
topology = "brain_only"
brain = {{ provider = "h" }}
"#,
            http.base_url()
        ),
    );

    let mut cmd_h1 = sb.command();
    cmd_h1
        .arg("--config")
        .arg(&cfg_http)
        .arg("--json")
        .arg("run")
        .arg("--dev")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--max-turns")
        .arg("1")
        .arg("--task")
        .arg("Check HTTP XML override");
    let out_h1 = run_cmd(cmd_h1);
    assert!(
        out_h1.status.success(),
        "HTTP XML override failed: {}",
        String::from_utf8_lossy(&out_h1.stderr)
    );
    let rep_h1 = JsonVal::parse(&String::from_utf8_lossy(&out_h1.stdout)).expect("valid JSON");
    assert_eq!(
        rep_h1.get("text").and_then(JsonVal::as_str),
        Some("XML override done.")
    );
    let speech_h1 = rep_h1.get("speech").and_then(JsonVal::as_str).unwrap_or("");
    assert!(
        speech_h1.contains("Clicking now") && !speech_h1.contains("xml reason"),
        "expected speech to contain 'Clicking now' without reasoning, got: {speech_h1:?}"
    );
    assert_eq!(
        rep_h1.get("reasoning").and_then(JsonVal::as_str),
        Some("xml reason")
    );
    assert_eq!(
        rep_h1
            .get("effects")
            .and_then(JsonVal::as_array)
            .map(|a| a.len()),
        Some(1)
    );

    // Second HTTP run hits 401 and must scrub HTTP_SECRET_HDR -> [REDACTED]
    let mut cmd_h2 = sb.command();
    cmd_h2
        .arg("--config")
        .arg(&cfg_http)
        .arg("run")
        .arg("--dev")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--task")
        .arg("Trigger HTTP 401 redaction");
    let out_h2 = run_cmd(cmd_h2);
    assert!(!out_h2.status.success());
    let h2_err = String::from_utf8_lossy(&out_h2.stderr);
    assert!(
        !h2_err.contains(HTTP_SECRET_HDR),
        "HTTP header secret leaked in stderr: {h2_err}"
    );
    assert!(
        h2_err.contains("[REDACTED]"),
        "expected [REDACTED] in 401 stderr, got: {h2_err}"
    );

    let reqs = http.requests();
    assert_eq!(reqs.len(), 2);
    assert!(
        reqs[0].target.starts_with("/v1/chat/completions?")
            && reqs[0].target.contains("api_version=2027-01")
            && reqs[0].target.contains("mode=fast"),
        "expected query_params appended to HTTP URL, got: {}",
        reqs[0].target
    );
    assert_eq!(reqs[0].header("x-custom-auth"), Some(HTTP_SECRET_HDR));
}

#[test]
fn ws_xml_tool_codec_and_invalid_override_rejection() {
    // Verify `tool_codec = "xml"` in `[providers.<name>]` switches WS adapter's incremental decoder.
    let ws = FakeWsServer::start(
        |_hs| WsHandshakeDecision::Accept { subprotocol: None },
        |_hs, mut conn| {
            let _ = conn.recv_frame();
            let _ = conn.recv_frame();
            let _ = conn.send_text(r#"{"type":"session.created"}"#);
            let _ = conn.send_text(r#"{"type":"response.created","response":{"id":"xml_ws_1"}}"#);
            let _ = conn.send_text(
                r#"{"type":"response.output_text.delta","response_id":"xml_ws_1","delta":"<click x=\"250\" y=\"750\"/>"}"#,
            );
            let _ = conn.send_text(
                r#"{"type":"response.output_text.delta","response_id":"xml_ws_1","delta":"WS XML ok."}"#,
            );
            let _ = conn.send_text(
                r#"{"type":"response.done","response":{"id":"xml_ws_1","status":"completed"}}"#,
            );
            // Expect function_call_output + response.create
            let _ = conn.recv_frame();
            let _ = conn.recv_frame();
            let _ = conn.send_text(r#"{"type":"response.created","response":{"id":"xml_ws_2"}}"#);
            let _ = conn.send_text(
                r#"{"type":"response.done","response":{"id":"xml_ws_2","status":"completed"}}"#,
            );
            while let Some(frame) = conn.recv_frame() {
                if matches!(frame, WsFrame::Close) {
                    break;
                }
            }
        },
    );

    let sb = TempSandbox::new("proto_ws_xml");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", false));
    let cfg = sb.write(
        "xml_ws.toml",
        &format!(
            r#"
version = 3
[providers.rt]
kind = "openai-realtime"
endpoint = "{}"
model = "xml-ws"
tool_codec = "xml"
[routing]
topology = "full_duplex"
duplex = {{ provider = "rt" }}
"#,
            ws.ws_url("/v1/realtime")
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
        .arg("WS XML tool_codec test");
    let out = run_cmd(cmd);
    assert!(
        out.status.success(),
        "WS XML failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rep = JsonVal::parse(&String::from_utf8_lossy(&out.stdout)).expect("valid JSON");
    assert_eq!(
        rep.get("text").and_then(JsonVal::as_str),
        Some("WS XML ok.")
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
    assert!((pt.get("x").and_then(JsonVal::as_f64).unwrap() - 0.25).abs() < 1e-6);
    assert!((pt.get("y").and_then(JsonVal::as_f64).unwrap() - 0.75).abs() < 1e-6);

    // Invalid provider override config values must fail-fast with clear diagnostics
    for (name, field_line, expected) in [
        ("bad_in_hz.toml", "audio_in_hz = 0", "audio_in_hz"),
        ("bad_out_hz.toml", "audio_out_hz = 0", "audio_out_hz"),
        ("bad_fps.toml", "vision_cap = { fps = 0 }", "vision_cap"),
        ("bad_sub.toml", "subprotocol = \"   \"", "subprotocol"),
    ] {
        let bad_cfg = sb.write(
            name,
            &format!(
                r#"
version = 3
[providers.rt]
kind = "openai-realtime"
endpoint = "ws://127.0.0.1:9/v1/realtime"
model = "m"
{field_line}
[routing]
topology = "full_duplex"
duplex = {{ provider = "rt" }}
"#
            ),
        );
        let mut c = sb.command();
        c.arg("--config")
            .arg(&bad_cfg)
            .arg("run")
            .arg("--observation-json")
            .arg(&obs_path)
            .arg("--task")
            .arg("Check bad override");
        let o = run_cmd(c);
        assert!(!o.status.success(), "expected fail-fast for `{name}`");
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(
            err.contains(expected),
            "expected `{expected}` in fail-fast diagnostic for `{name}`, got: {err}"
        );
    }
}

#[test]
fn ws_operator_stop_vs_local_binary_cancelled_audio() {
    // Verify `AudioOrigin::Operator` "Stop" halts and closes session cleanly,
    // AND cancelled `BIN_AUDIO_OUT` + `response_done` in LocalDuplexBinaryAdapter drops cancelled items.
    let ws = FakeWsServer::start(
        |_hs| WsHandshakeDecision::Accept { subprotocol: None },
        |_hs, mut conn| {
            let _ = conn.recv_frame();
            let _ = conn.recv_frame();
            let cancel_ev = encode_dd_binary_frame(
                0x11,
                r#"{"type":"response_cancelled","response_id":"r_canc"}"#,
                &[],
            );
            let _ = conn.send_binary(&cancel_ev);
            // Cancelled audio chunk (must be dropped cleanly)
            let cancelled_audio = encode_dd_binary_frame(
                0x10,
                r#"{"sample_rate_hz":24000,"response_id":"r_canc"}"#,
                &[0u8, 0, 1, 0],
            );
            let _ = conn.send_binary(&cancelled_audio);
            // Operator "Stop" grants command authority -> client sends BIN_CONTROL close and exits
            let op_stop = encode_dd_binary_frame(
                0x11,
                r#"{"type":"transcript","origin":"operator","text":"Stop","is_final":true}"#,
                &[],
            );
            let _ = conn.send_binary(&op_stop);

            while let Some(frame) = conn.recv_frame() {
                if matches!(frame, WsFrame::Close) {
                    break;
                }
            }
        },
    );

    let sb = TempSandbox::new("op_stop_binary");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", false));
    let cfg = sb.write(
        "deskdive.toml",
        &format!(
            r#"
version = 3
[providers.loc]
kind = "local-duplex"
endpoint = "{}"
model = "local-bin"
[routing]
topology = "full_duplex"
duplex = {{ provider = "loc" }}
"#,
            ws.ws_url("/bin")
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
        .arg("Operator Stop closes session");
    let out = run_cmd(cmd);
    assert!(
        out.status.success(),
        "Operator Stop run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rep = JsonVal::parse(&String::from_utf8_lossy(&out.stdout)).expect("valid JSON");
    assert_eq!(
        rep.get("effects")
            .and_then(JsonVal::as_array)
            .map(|a| a.len()),
        Some(0)
    );
    let sessions = ws.sessions();
    assert_eq!(sessions.len(), 1);
    assert!(
        sessions[0].received.iter().any(
            |f| matches!(f, WsFrame::Binary(b) if b.len() >= 2 && b[0] == 0xDD && b[1] == 0x04)
        ),
        "Operator 'Stop' must emit BIN_CONTROL close frame (0x04)"
    );
}
