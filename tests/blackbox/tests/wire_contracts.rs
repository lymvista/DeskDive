pub mod common;

use common::{ws_server::*, *};

fn d(t: &str, k: &str, u: &str, o: &str, r: &str) -> Json {
    report(&mut TempSandbox::new(t).run(&config(k, u, o, r)), 0)
}
fn chat(deltas: &[&str]) -> String {
    let mut s = String::new();
    for d in deltas {
        s.push_str(&format!(
            "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":{d:?}}}}}]}}\n\n"
        ));
    }
    s.push_str("data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n");
    s
}

fn tool_turn_idx(k: usize, args: &str) -> String {
    format!(
        "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"index\":{k},\"id\":\"e{k}\",\"type\":\"function\",\"function\":{{\"name\":\"desktop_act\",\"arguments\":{args:?}}}}}]}}}}]}}\n\n"
    )
}

#[test]
fn chat_interleaves_two_tools_and_preserves_multimodal_history_and_zero_cache_hit() {
    let server = FakeHttpServer::start(|i, req| {
        assert_eq!(req.method, "POST");
        assert_eq!(req.target, "/v1/chat/completions");
        let body = json(&req.body);
        assert_eq!(body["stream"], Json::Bool(true));
        assert_eq!(body["stream_options"]["include_usage"], Json::Bool(true));
        assert_eq!(body["temperature"], json("0.15"));
        assert_eq!(body["speculative_cfg"]["drafter"].text(), "dflash2");
        if i == 0 {
            let events = [
                r#"data: {"id":"cmpl-1","choices":[{"index":0,"delta":{"reasoning_content":"Inspecting ","tool_calls":[{"index":0,"id":"call_move_0","type":"function","function":{"name":"desktop_act","arguments":"{\"action\":{\"kind\":\"move\","}}]}}]}"#,
                r#"data: {"id":"cmpl-1","choices":[{"index":0,"delta":{"reasoning_content":"target.","tool_calls":[{"index":1,"id":"call_click_1","type":"function","function":{"name":"desktop_act","arguments":"{\"action\":{\"kind\":\"click\","}}]}}]}"#,
                r#"data: {"id":"cmpl-1","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"x\":0.25,\"y\":0.5}}"}}]}}]}"#,
                r#"data: {"id":"cmpl-1","choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"function":{"arguments":"\"x\":500,\"y\":250}}"}}]}}]}"#,
                r#"data: {"id":"cmpl-1","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":120,"completion_tokens":35,"prompt_cache_hit_tokens":0}}"#,
                "data: [DONE]",
                "",
            ];
            return (200, events.join("\n\n"));
        }
        assert_eq!(i, 1);
        let ms = body["messages"].array();
        assert!(
            ms.last().unwrap()["content"]
                .text()
                .starts_with("Viewport:")
        );
        let a = ms.iter().find(|m| m["role"].text() == "assistant").unwrap();
        assert_eq!(a["reasoning_content"].text(), "Inspecting target.");
        let calls = a["tool_calls"].array();
        let res: Vec<_> = ms.iter().filter(|m| m["role"].text() == "tool").collect();
        assert_eq!((calls.len(), res.len()), (2, 2));
        for (idx, id) in ["call_move_0", "call_click_1"].iter().enumerate() {
            assert_eq!(calls[idx]["id"].text(), *id);
            assert_eq!(res[idx]["tool_call_id"].text(), *id);
            assert!(res[idx]["content"].array().iter().any(|p| {
                p["type"].text() == "image_url"
                    && p["image_url"]["url"]
                        .text()
                        .starts_with("data:image/jpeg;base64,/9j/")
            }));
        }
        (200, chat(&["Moved and clicked."]))
    });
    let doc = d(
        "chat",
        "openai-compat",
        &format!("{}/v1", server.url()),
        r#"extra_body={temperature=0.15,speculative_cfg={drafter="dflash2"}}"#,
        "brain",
    );
    assert_eq!(doc["text"].text(), "Moved and clicked.");
    assert_eq!(doc["reasoning"].text(), "Inspecting target.");
    assert_eq!(doc["turns_executed"].uint(), 2);
    assert_eq!(doc["usage"]["prompt_cache_hit_tokens"].uint(), 0);
    assert_eq!(doc["effects"].array().len(), 2);
}

#[test]
fn genai_sse_routes_by_provider_kind_with_or_without_a_trailing_slash() {
    let anthropic = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"custom-unrecognized-model-x\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":15,\"cache_read_input_tokens\":0,\"output_tokens\":1}}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Anthropic ok\"}}\n\nevent: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":8}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    let gemini = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Gemini ok\"}],\"role\":\"model\"},\"finishReason\":\"STOP\",\"index\":0}],\"usageMetadata\":{\"promptTokenCount\":14,\"candidatesTokenCount\":6,\"totalTokenCount\":20,\"cachedContentTokenCount\":0}}\n\n";
    let responses = "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"status\":\"in_progress\"}}\n\ndata: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"content_index\":0,\"delta\":\"Responses ok\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"model\":\"test-model\",\"output\":[],\"usage\":{\"input_tokens\":16,\"output_tokens\":9,\"total_tokens\":25,\"input_tokens_details\":{\"cached_tokens\":0}}}}\n\n";

    for (kind, base, target, sse, expected) in [
        (
            "anthropic",
            "/v1",
            "/v1/messages",
            anthropic,
            "Anthropic ok",
        ),
        (
            "gemini",
            "/v1beta",
            "/v1beta/models/test-model:streamGenerateContent?alt=sse",
            gemini,
            "Gemini ok",
        ),
        (
            "openai-responses",
            "/v1/",
            "/v1/responses",
            responses,
            "Responses ok",
        ),
    ] {
        let server = FakeHttpServer::start(move |i, req| {
            assert_eq!(req.method, "POST");
            assert_eq!(req.target, target);
            assert!(json(&req.body).get("model").is_some() || kind == "gemini");
            assert!(req.body.find("Inspect screen").unwrap() < req.body.find("Viewport:").unwrap());
            if i == 0 && kind == "openai-responses" {
                let call = r#"[{"type":"function_call","name":"desktop_observe","call_id":"bad","arguments":"[]"}]"#;
                return (200, sse.replace("[]", call));
            }
            if i == 0 && kind == "anthropic" {
                let start = r#""type":"tool_use","id":"bad","name":"desktop_observe","input":{}"#;
                let delta = r#""type":"input_json_delta","partial_json":"[]""#;
                return (
                    200,
                    sse.replace(r#""type":"text","text":"""#, start)
                        .replace(r#""type":"text_delta","text":"Anthropic ok""#, delta)
                        .replace("end_turn", "tool_use"),
                );
            }
            assert_eq!(i, usize::from(kind != "gemini"));
            if i == 1 {
                let args = if kind == "anthropic" {
                    r#""input":{}"#
                } else {
                    r#""arguments":"{}""#
                };
                assert!(req.body.contains(args) && req.body.contains("invalid_tool_arguments"));
            }
            (200, sse.into())
        });
        let sb = TempSandbox::new(kind);
        let cfg = config(
            kind,
            &format!("{}{base}", server.url()),
            r#"api_key_env = "TEST_KEY""#,
            "brain",
        );
        let doc = report(sb.run(&cfg).env("TEST_KEY", "test-secret-dummy"), 0);
        assert_eq!(
            doc["turns_executed"].uint(),
            if kind == "gemini" { 1 } else { 2 },
            "{kind}: {doc:?}"
        );
        assert_eq!(doc["text"].text(), expected);
        assert_eq!(doc["usage"]["prompt_cache_hit_tokens"].uint(), 0);
    }
}

#[test]
fn streamed_json_and_xml_keep_visible_text_speech_and_reasoning_separate() {
    let j = [
        r#"<think>private</think><speech>Spoken</speech><tool_call>{"name":"desktop_act","arguments":{"action":{"kind":"move","x":0.5,"y":0.5}}}</tool_call>Visible"#,
    ];
    let x = [
        "<spe",
        "ech>Spoken</speech><thi",
        "nk>private</thi",
        "nk><cli",
        r#"ck x="500" y="250"/>Visible"#,
    ];
    for (codec, action, deltas) in [("json", "move", &j[..]), ("xml", "click", &x[..])] {
        let sse = chat(deltas);
        let server = FakeHttpServer::start(move |i, _| {
            assert_eq!(i, 0);
            (200, sse.clone())
        });
        let sb = TempSandbox::new(codec);
        let cfg = config(
            "openai-compat",
            &server.url(),
            &format!("tool_codec = \"{codec}\""),
            "brain",
        );
        let doc = report(&mut sb.run_for(&cfg, "1", "Inspect screen"), 0);
        for (k, v) in [
            ("text", "Visible"),
            ("reasoning", "private"),
            ("speech", "SpokenVisible"),
        ] {
            assert_eq!(doc[k].text(), v);
        }
        assert_eq!(doc["effects"].array().len(), 1);
        assert!(doc["effects"].array()[0]["action"].get(action).is_some());
    }
}

#[test]
fn split_routes_brain_json_and_actor_xml_per_provider() {
    let http = FakeHttpServer::start(|i, req| {
        let body = json(&req.body);
        if matches!(i, 2 | 4 | 6) {
            let ms = body["messages"].array();
            let h = &ms[..ms.len() - 1];
            for m in ms {
                assert!(m["role"].text() != "tool" && m.get("tool_call_id").is_none());
            }
            assert!(!h.windows(2).any(|w| w[0]["role"] == w[1]["role"]));
            if matches!(i, 2 | 4) {
                assert_eq!(h[h.len() - 2]["content"].text(), "[action]");
            }
        }
        let mix = r#"<click x="600"/><click x="700" y="300"/>Actor clicked again."#;
        let (model, reply) = [
            ("brain", "Click first."),
            ("actor", "<click x=\"600\" y=\"400\"/>\n"),
            ("brain", "Retry bad."),
            ("actor", r#"<click x="600"/><click y="400"/>"#),
            ("brain", "Click second."),
            ("actor", mix),
            ("brain", ""),
        ][i];
        assert_eq!(body["model"].text(), model);
        (200, chat(&[reply]))
    });
    let u = http.url();
    let cfg = format!(
        "version = 3\nproviders.b = {{kind=\"openai-compat\", endpoint=\"{u}/v1\", model=\"brain\", tool_codec=\"json\"}}\nproviders.a = {{kind=\"openai-compat\", endpoint=\"{u}/v1\", model=\"actor\", tool_codec=\"xml\"}}\n[routing]\ntopology = \"split\"\nbrain = {{provider = \"b\"}}\nactor = {{provider = \"a\"}}"
    );
    let sb = TempSandbox::new("split");
    let doc = report(&mut sb.run_for(&cfg, "4", "Inspect screen"), 0);
    let eff = doc["effects"].array();
    let res = (doc["topology"].text(), eff.len(), doc["text"].text());
    assert_eq!(res, ("split", 2, "Actor clicked again."));
    for (idx, pt_s) in [(0, r#"{"x":0.6,"y":0.4}"#), (1, r#"{"x":0.7,"y":0.3}"#)] {
        let pt = &eff[idx]["action"]["click"]["target"]["point"];
        assert_eq!(eff[idx]["source"].text(), "actor");
        assert_eq!(*pt, json(pt_s));
    }
    // Integer edge coords stay unit-normalized; overhang ROI clips without shift.
    const DONE_TC: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n";
    let e_srv = FakeHttpServer::start(|i, req| match i {
        0 => {
            let mut b = String::new();
            for (k, p) in ["0,0", "0,1", "1,0", "1,1", "500,250"].iter().enumerate() {
                let (x, y) = p.split_once(',').unwrap();
                let a = format!(r#"{{"action":{{"kind":"move","x":{x},"y":{y}}}}}"#);
                b.push_str(&tool_turn_idx(k, &a));
            }
            let o = tool_turn_idx(5, r#"{"roi":{"x":-8,"y":-8,"width":16,"height":16}}"#)
                .replace("desktop_act", "desktop_observe");
            (200, format!("{b}{o}{DONE_TC}"))
        }
        1 => {
            let c =
                r#"{"coordinates":{"view_normalized":2},"action":{"kind":"click","x":1,"y":1}}"#;
            let o = tool_turn_idx(1, r#"{"roi":{"x":2,"y":1,"width":1,"height":1}}"#)
                .replace("desktop_act", "desktop_observe");
            (200, format!("{}{o}{DONE_TC}", tool_turn_idx(0, c)))
        }
        2 => (
            200,
            tool_turn(
                i,
                r#"{"coordinates":{"view_normalized":3},"action":{"kind":"click","x":1,"y":1}}"#,
                "",
            ),
        ),
        _ => {
            let r = r#"\"roi\":{\"x\":0,\"y\":0,\"width\":8,\"height\":8}"#;
            assert!(req.body.contains("Viewport:") && req.body.contains(r));
            (200, chat(&["ok"]))
        }
    });
    const P5: &str = "100|100|0.29|0.57|0.295|0.575\n1440|1366|0.0006944444444444445|0.0007320644216691069|0.0010416666666666667|0.0010980966325036603";
    for row in P5.lines() {
        let v: Vec<_> = row.split('|').collect();
        let (w, h, ux, uy) = (v[0], v[1], v[2], v[3]);
        let a = format!(
            r#"{{"coordinates":{{"view_normalized":1}},"action":{{"kind":"click","x":{ux},"y":{uy}}}}}"#
        );
        let ps = FakeHttpServer::start(move |i, _| {
            let b = if i == 0 {
                tool_turn(i, &a, "")
            } else {
                chat(&["ok"])
            };
            (200, b)
        });
        let sb = TempSandbox::new("p5");
        let pf = valid_jpeg_observation_json()
            .replacen("16,\"height\":16", &format!("{w},\"height\":{h}"), 1)
            .replace(
                "null,\"base",
                &format!(r#"{{"x":0,"y":0,"width":{w},"height":{h}}},"base"#),
            );
        sb.write("obs.json", &pf);
        let cfg = config("openai-compat", &ps.url(), "", "brain");
        let doc = report(&mut sb.run(&cfg), 0);
        let e0 = &doc["effects"].array()[0]["action"]["click"]["target"]["point"];
        let num = |k: &str| match &e0[k] {
            Json::Num(s) => s.parse::<f64>().unwrap(),
            _ => panic!(),
        };
        assert!((num("x") - v[4].parse::<f64>().unwrap()).abs() < 1e-12);
        assert!((num("y") - v[5].parse::<f64>().unwrap()).abs() < 1e-12);
    }
    let edoc = d("edges", "openai-compat", &e_srv.url(), "", "brain");
    let ee = edoc["effects"].array();
    const PTS: &str = "move|0.0,0.0\nmove|0.0,1.0\nmove|1.0,0.0\nmove|1.0,1.0\nmove|0.5,0.25\nclick|0.46875,0.46875\nclick|0.15625,0.09375";
    for (k, row) in PTS.lines().enumerate() {
        let (kind, pt) = row.split_once('|').unwrap();
        let (x, y) = pt.split_once(',').unwrap();
        let exp = json(&format!(r#"{{"x":{x},"y":{y}}}"#));
        assert_eq!(ee[k]["action"][kind]["target"]["point"], exp);
    }
}

#[test]
fn echoed_secret_headers_are_redacted_on_http_and_ws_refusal() {
    const SECRET: &str = "header-secret-77777";
    const H: &str = "openai-compat|brain|http|{\"error\":\"认证失败：无效密钥 S\"}\ndashscope-realtime|duplex|ws|{\"error\":\"bad header S\"}";
    for l in H.lines() {
        let p: Vec<_> = l.split('|').collect();
        let (kind, role, scheme) = (p[0], p[1], p[2]);
        let b2 = p[3].replace('S', SECRET);
        let server = FakeHttpServer::start(move |i, req| {
            assert_eq!((i, req.headers["x-custom-auth"].as_str()), (0, SECRET));
            let ok = req.target.contains("mode=fast");
            assert!(ok && (scheme != "ws" || req.headers["upgrade"] == "websocket"));
            (401, b2.clone())
        });
        let sb = TempSandbox::new("headers");
        let ep = format!("{}/v1", server.url().replacen("http", scheme, 1));
        let opt =
            format!("headers={{\"X-Custom-Auth\"=\"{SECRET}\"}}\nquery_params={{mode=\"fast\"}}");
        let out = output(sb.run(&config(kind, &ep, &opt, role)).args(LOG), 1);
        let stderr = text(&out.stderr);
        let clean = !rolled_log(&sb).contains(SECRET) && !stderr.contains(SECRET);
        assert!(clean && !text(&out.stdout).contains(SECRET));
        let want = if scheme == "http" {
            "[REDACTED]"
        } else {
            "401"
        };
        assert!(stderr.contains(want), "{stderr}");
    }
    const EOF_CASES: &str = "openai-compat|data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"half\"}}]}
openai-compat|data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"half\"},\"finish_reason\":\"\"}]}
openai-compat|data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"t0\",\"type\":\"function\",\"function\":{\"name\":\"desktop_act\",\"arguments\":\"{}\"}}]}}]}
anthropic|event: content_block_delta\\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"half\"}}
gemini|data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"half\"}]}}]}
gemini|data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"half\"}]},\"finishReason\":\"\"}]}
gemini|data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"half\"}]},\"finishReason\":\"   \"}]}
openai-responses|data: {\"type\":\"response.output_text.delta\",\"delta\":\"half\"}";
    for l in EOF_CASES.lines() {
        let (kind, sse) = l.split_once('|').unwrap();
        let body = format!("{}\n\n", sse.replace("\\n", "\n"));
        let s = FakeHttpServer::start(move |_, _| (200, body.clone()));
        let sb = TempSandbox::new("eof");
        let cfg = config(
            kind,
            &format!("{}/v1", s.url()),
            "api_key_env=\"TEST_KEY\"",
            "brain",
        );
        let out = output(sb.run(&cfg).env("TEST_KEY", "dummy"), 1);
        assert!(text(&out.stderr).contains("ended before"));
    }
}

fn realtime_done(conn: &mut Ws) {
    conn.send(&[
        r#"{"type":"response.created","response":{"id":"final"}}"#,
        r#"{"type":"response.output_text.delta","response_id":"final","delta":"Done."}"#,
        r#"{"type":"response.done","response":{"id":"final","status":"completed"}}"#,
    ]);
}

#[test]
fn openai_realtime_and_vllm_omni_accept_delta_and_item_tool_calls() {
    for (path, call) in [
        (
            "/v1/realtime",
            r#"{"type":"response.function_call_arguments.done","response_id":"r1","call_id":"move_1","name":"desktop_act","arguments":"{\"action\":{\"kind\":\"move\",\"x\":0.5,\"y\":0.25}}"}"#,
        ),
        (
            "/v1/realtime?duplex=1",
            r#"{"type":"response.output_item.done","response_id":"r1","item":{"type":"function_call","call_id":"move_1","name":"desktop_act","arguments":{"action":{"kind":"move","x":0.5,"y":0.25}}}}"#,
        ),
    ] {
        let ws = FakeWsServer::start(None, move |_, req, conn| {
            assert_eq!(req.target, path);
            let init = json(&conn.text());
            assert_eq!(init["type"].text(), "session.update");
            assert_eq!(init["session"]["input_audio_format"].text(), "pcm16");
            assert_eq!(init["session"]["tool_choice"].text(), "auto");
            let first = [conn.text(), conn.text(), conn.text()].join("\n");
            for token in ["response.create", "input_text", "image/jpeg;base64,/9j/"] {
                assert!(first.contains(token));
            }
            conn.send(&[
                r#"{"type":"session.created"}"#,
                r#"{"type":"input_audio_buffer.processed","transcript":"Stop"}"#,
                r#"{"type":"response.created","response":{"id":"r1"}}"#,
                call,
                r#"{"type":"response.done","response":{"id":"r1","status":"completed"}}"#,
            ]);
            let result = json(&conn.text());
            assert_eq!(result["item"]["type"].text(), "function_call_output");
            assert_eq!(result["item"]["call_id"].text(), "move_1");
            assert_eq!(json(&conn.text())["type"].text(), "response.create");
            realtime_done(conn);
            assert!(conn.finish().is_empty());
        });
        let doc = d("rt", "openai-realtime", &ws.url(path), "", "duplex");
        assert_eq!(doc["text"].text(), "Done.");
        assert_eq!(doc["effects"].array().len(), 1);
        let p = &doc["effects"].array()[0]["action"]["move"]["target"]["point"];
        assert_eq!(*p, json(r#"{"x":0.5,"y":0.25}"#));
    }
}

#[test]
fn minicpm_o_negotiates_map_realtime_and_returns_tool_results() {
    let ws = FakeWsServer::start(Some("map.realtime"), |_, _, conn| {
        let init = json(&conn.text());
        assert_eq!(init["type"].text(), "session.init");
        assert_eq!(init["payload"]["fc_duplex"], Json::Bool(true));
        assert!(!init["payload"]["system"]["tools"].array().is_empty());
        conn.send(&[r#"{"type":"session.created","session_id":"s1"}"#]);
        let messages = [json(&conn.text()), json(&conn.text())];
        assert!(
            messages
                .iter()
                .any(|m| m["type"].text() == "input.standalone_event")
        );
        let append = messages
            .iter()
            .find(|m| m["type"].text() == "input.append")
            .unwrap();
        assert!(!append["input"]["audio"].text().is_empty());
        let v0 = append["input"]["video_frames"].array()[0].text();
        assert!(v0.starts_with("/9j/"));
        conn.send(&[
            r#"{"type":"response.unit.started","unit_index":0}"#,
            r#"{"type":"response.think.begin"}"#,
            r#"{"type":"response.think.delta","steps":[{"kind":"text","text":"Checking screen."}]}"#,
            r#"{"type":"response.think.end","full_text":"Checking screen."}"#,
            r#"{"type":"response.tool_call.begin","tool_call_id":"mc_1","call":{"name":"desktop_act"}}"#,
            r#"{"type":"response.tool_call.done","tool_call_id":"mc_1","call":{"name":"desktop_act","arguments":{"action":{"kind":"click","x":0.25,"y":0.75}}}}"#,
            r#"{"type":"response.unit.committed","unit_index":0}"#,
        ]);
        let result = json(&conn.until("input.tool_result"));
        assert_eq!(result["tool_call_id"].text(), "mc_1");
        conn.send(&[
            r#"{"type":"response.unit.started","unit_index":1}"#,
            r#"{"type":"response.spoken.delta","steps":[{"kind":"text","text":"MiniCPM done."}]}"#,
            r#"{"type":"response.spoken.end","reason":"turn_eos"}"#,
            r#"{"type":"response.unit.committed","unit_index":1}"#,
        ]);
        conn.until("session.close");
        conn.finish();
    });
    let doc = d(
        "minicpm",
        "minicpm-o-realtime",
        &ws.url("/v1/realtime?mode=omni"),
        "",
        "duplex",
    );
    assert_eq!(doc["text"].text(), "MiniCPM done.");
    assert_eq!(doc["reasoning"].text(), "Checking screen.");
    assert_eq!(doc["effects"].array().len(), 1);
}

#[test]
fn qwen_waits_for_audio_and_vision_cap_is_inclusive_for_real_jpeg() {
    let bytes = VALID_16X16_JPEG.len();
    for (kind, cap, expect_image) in [
        ("qwen-omni-realtime", bytes, false),
        ("openai-realtime", bytes - 1, false),
        ("openai-realtime", bytes, true),
    ] {
        let ws = FakeWsServer::start(None, move |_, _, conn| {
            let init = json(&conn.text());
            assert_eq!(init["type"].text(), "session.update");
            let mut frames = vec![conn.text(), conn.text()];
            assert!(frames.iter().any(|line| line.contains("response.create")));
            conn.send(&[r#"{"type":"session.created"}"#]);
            realtime_done(conn);
            frames.extend(conn.finish());
            let sent = frames.join("\n");
            assert_eq!(sent.contains("input_image"), expect_image, "{kind} {cap}");
            assert!(!sent.contains("input_audio_buffer.append"));
            assert!(!sent.contains("conversation.item.truncate"));
        });
        let doc = d(
            "gates",
            kind,
            &ws.url("/v1/realtime"),
            &format!("vision_cap={{max_bytes={cap}}}"),
            "duplex",
        );
        assert_eq!(doc["text"].text(), "Done.");
    }
}

#[test]
fn binary_roi_sends_exact_tile_metadata_and_raw_jpeg_then_maps_view_point() {
    let roi = r#"{"x":2,"y":4,"width":8,"height":8}"#;
    let tiles = r#"[{"x":1,"y":1,"width":2,"height":2}]"#;
    let sb = TempSandbox::new("binary");
    let fixture = valid_jpeg_observation_json()
        .replace("\"roi\":null", &format!("\"roi\":{roi}"))
        .replace(
            "\"changed_tiles\":[]",
            &format!("\"changed_tiles\":{tiles}"),
        );
    sb.write("obs.json", &fixture);
    let ws = FakeWsServer::start(None, move |_, _, conn| {
        assert_eq!(conn.binary().0, 0x01);
        let hello = r#"{"capabilities":{"audio_in_hz":16000,"audio_out_hz":24000,
            "separate_world_audio":true,"vision_cap":"unlimited","remote_truncate":true,
            "session_resumption":true,"binary_vision_frames":true}}"#;
        conn.event(0x01, hello, &[]);
        let initial = [conn.binary(), conn.binary()];
        assert!(initial.iter().any(|(kind, _, _)| *kind == 0x06));
        let (_, header, image) = initial.iter().find(|(kind, _, _)| *kind == 0x03).unwrap();
        assert_eq!(header["roi"], json(roi));
        assert_eq!(header["changed_tiles"], json(tiles));
        assert_eq!(image, VALID_16X16_JPEG);
        let call = r#"{"type":"tool_call","call_id":"bin1","name":"desktop_act",
            "arguments":{"coordinates":{"view_normalized":1},"action":{"kind":"click","x":0.5,"y":0.5}}}"#;
        conn.event(0x11, call, &[]);
        conn.event(0x11, r#"{"type":"response_done"}"#, &[]);
        assert_eq!(conn.binary().0, 0x05);
        conn.event(
            0x11,
            r#"{"type":"text_delta","text":"Binary ROI ok."}"#,
            &[],
        );
        conn.event(0x11, r#"{"type":"response_done"}"#, &[]);
        let (kind, control, _) = conn.binary();
        assert_eq!(kind, 0x04);
        assert_eq!(control["type"].text(), "close");
        conn.finish();
    });
    let cfg = config("local-duplex", &ws.url("/binary"), "", "duplex");
    let doc = report(&mut sb.run(&cfg), 0);
    assert_eq!(doc["text"].text(), "Binary ROI ok.");
    let effects = doc["effects"].array();
    assert_eq!(effects.len(), 1);
    let p = &effects[0]["action"]["click"]["target"]["point"];
    assert_eq!(*p, json(r#"{"x":0.40625,"y":0.53125}"#));
}

#[test]
fn gemini_live_unordered_turns_keep_thought_out_of_speech_and_visible_text() {
    let sb = TempSandbox::new("thought");
    let ws = FakeWsServer::start(None, |idx, req, conn| {
        assert_eq!(idx, 0);
        assert_eq!(req.headers["x-goog-api-key"], "gemini-local-test-key");
        assert!(
            json(&conn.text())["setup"]
                .get("sessionResumption")
                .is_some()
        );
        conn.send(&[r#"{"setupComplete":{}}"#]);
        let init = format!("{}\n{}", conn.text(), conn.text());
        assert!(init.contains("realtimeInput") && init.contains("clientContent"));
        conn.send(&[
            r#"{"serverContent":{"modelTurn":{"parts":[{"text":"Think only","thought":true}]}}}"#,
            r#"{"toolCall":{"functionCalls":[{"id":"g1","name":"desktop_act","args":{"action":{"kind":"move","x":0.6,"y":0.4}}}]}}"#,
            r#"{"serverContent":{"modelTurn":{"parts":[{"text":"Visible."}]},"turnComplete":true}}"#,
        ]);
        let r = json(&conn.until("toolResponse"));
        assert_eq!(
            r["toolResponse"]["functionResponses"].array()[0]["id"].text(),
            "g1"
        );
        conn.send(&[
            r#"{"serverContent":{"modelTurn":{"parts":[{"text":"Done."}]},"turnComplete":true}}"#,
        ]);
        conn.finish();
    });
    let cfg = config(
        "gemini-live",
        &ws.url("/ws/bidi"),
        r#"api_key_env="GEMINI_KEY""#,
        "duplex",
    );
    let doc = report(sb.run(&cfg).env("GEMINI_KEY", "gemini-local-test-key"), 0);
    assert_eq!(
        (doc["reasoning"].text(), doc["text"].text()),
        ("Think only", "Visible.Done.")
    );
    assert!(!doc["speech"].text().contains("Think only"));
    assert_eq!(doc["effects"].array().len(), 1);
}

#[test]
fn gemini_live_reconnects_once_with_handoff_digest_when_handle_is_missing() {
    for h in [None, Some("gm-h1")] {
        let ws = FakeWsServer::start(None, move |i, req, conn| {
            assert_eq!(req.headers["x-goog-api-key"], "gemini-resume-key");
            let setup = conn.text();
            if i == 0 {
                assert!(setup.contains(r#""sessionResumption":{}"#));
                conn.send(&[r#"{"setupComplete":{}}"#]);
                assert!(conn.until("clientContent").contains("Resume this task"));
                let u = h.map_or_else(
                    || r#"{"sessionResumptionUpdate":{}}"#.into(),
                    |s| format!(r#"{{"sessionResumptionUpdate":{{"newHandle":"{s}"}}}}"#),
                );
                conn.send(&[&u]);
                return;
            }
            if let Some(s) = h {
                assert!(setup.contains(&format!(r#""handle":"{s}""#)), "{setup}");
            }
            conn.send(&[r#"{"setupComplete":{}}"#]);
            if h.is_none() {
                assert!(conn.until("handoff digest").contains("Resume this task"));
            }
            conn.send(&[r#"{"toolCall":{"functionCalls":[{"id":"resumed","name":"desktop_act","args":{"action":{"kind":"wait","ms":0}}}]}}"#, r#"{"serverContent":{"modelTurn":{"parts":[{"text":"Resumed."}]},"turnComplete":true}}"#]);
            assert!(conn.until("toolResponse").contains("resumed"));
            conn.send(&[r#"{"serverContent":{"modelTurn":{"parts":[{"text":"Done."}]},"turnComplete":true}}"#]);
            conn.finish();
        });
        let sb = TempSandbox::new("resume");
        let cfg = config(
            "gemini-live",
            &ws.url("/ws/bidi"),
            r#"api_key_env="GEMINI_KEY""#,
            "duplex",
        );
        let mut cmd = sb.command();
        let cfg = sb.write("cfg.toml", &cfg);
        cmd.env("GEMINI_KEY", "gemini-resume-key")
            .arg("--config")
            .arg(cfg);
        let args = "--json run --dev --max-turns 2 --task".split(' ');
        let out = output(cmd.args(args).arg("Resume this task"), 0);
        assert!(!text(&out.stdout).contains("gemini-resume-key"));
        assert!(!text(&out.stderr).contains("gemini-resume-key"));
        let doc = json(str_out(&out.stdout));
        assert_eq!(doc["text"].text(), "Resumed.Done.");
        assert_eq!(doc["turns_executed"].uint(), 2);
    }
}
