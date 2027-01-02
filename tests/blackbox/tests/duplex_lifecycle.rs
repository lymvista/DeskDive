pub mod common;

use common::{ws_server::*, *};
use std::net::TcpListener;
use std::sync::mpsc;

fn duplex_config(url: &str, brain: &str, topology: &str) -> String {
    let mut cfg = format!(
        "version = 3\nproviders.d = {{kind=\"openai-realtime\", endpoint=\"{url}\", model=\"duplex\", tool_codec=\"json\"}}\nproviders.b = {{kind=\"openai-compat\", endpoint=\"{brain}/v1\", model=\"brain\", tool_codec=\"xml\"}}\n[routing]\ntopology = \"{topology}\"\nduplex = {{provider = \"d\"}}\n"
    );
    if topology == "hybrid" {
        cfg.push_str("brain = {provider = \"b\"}\n");
    }
    cfg
}

fn start_turn(conn: &mut Ws) -> String {
    assert_eq!(json(&conn.text())["type"].text(), "session.update");
    let frames = [conn.text(), conn.text(), conn.text()].join("\n");
    for expected in ["input_image", "input_text", "response.create"] {
        assert!(frames.contains(expected), "{frames}");
    }
    conn.send(&[r#"{"type":"session.created"}"#]);
    frames
}

fn complete(conn: &mut Ws) {
    conn.send(&[
        r#"{"type":"response.created","response":{"id":"last"}}"#,
        r#"{"type":"response.output_text.delta","response_id":"last","delta":"Completed"}"#,
        r#"{"type":"response.done","response":{"id":"last","status":"completed"}}"#,
    ]);
    assert!(!conn.finish().iter().any(|l| l.contains("cancelled_call")));
}

#[test]
fn initial_advice_reaches_both_duplex_topologies() {
    for topology in ["full_duplex", "hybrid"] {
        let http = FakeHttpServer::start(|i, req| {
            assert_eq!(i, 0);
            assert!(json(&req.body).get("tools").is_none());
            (200, "data: {\"choices\":[{\"delta\":{\"content\":\"Read the title\"}}]}\n\ndata: [DONE]\n\n".into())
        });
        let ws = FakeWsServer::start(None, |_, _, conn| {
            assert!(start_turn(conn).contains("obs_id=1 epoch=0] Read the title"));
            complete(conn);
        });
        let cfg = duplex_config(&ws.url("/v1/realtime"), &http.url(), topology);
        let sb = TempSandbox::new("advice");
        let doc = report(&mut sb.run(&(cfg + "decider = {provider = \"b\"}")), 0);
        assert!(doc["effects"].array().is_empty());
        assert_eq!(doc["text"].text(), "Completed");
    }
}

#[test]
fn hybrid_refuses_second_task_while_first_brain_request_is_held() {
    let (entered, started) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let http = FakeHttpServer::start(move |i, req| {
        assert_eq!(i, 0, "only one brain request may reach HTTP");
        assert!(req.body.contains("data:image/jpeg;base64,"));
        assert!(req.body.contains("first target"));
        entered.send(()).unwrap();
        gate.recv_timeout(TIMEOUT).unwrap();
        let event = r#"data: {"choices":[{"index":0,"delta":{"content":"<think>brain</think><click x=\"250\" y=\"750\"/>Acted."},"finish_reason":"stop"}]}"#;
        (200, format!("{event}\n\ndata: [DONE]\n\n"))
    });
    let ws = FakeWsServer::start(None, move |i, _, conn| {
        assert_eq!(i, 0);
        start_turn(conn);
        conn.send(&[
            r#"{"type":"response.created","response":{"id":"h1"}}"#,
            r#"{"type":"response.output_item.done","response_id":"h1","item":{"type":"function_call","call_id":"del_1","name":"delegate_to_brain","arguments":{"goal":"first target"}}}"#,
        ]);
        started.recv_timeout(TIMEOUT).unwrap();
        let ack = conn.until("del_1");
        assert!(ack.contains("delegated task 1 to async Brain"));
        conn.send(&[
            r#"{"type":"response.output_item.done","response_id":"h1","item":{"type":"function_call","call_id":"del_2","name":"delegate_to_brain","arguments":{"goal":"second target"}}}"#,
            r#"{"type":"response.done","response":{"id":"h1","status":"completed"}}"#,
        ]);
        let refusal = conn.until("del_2");
        assert!(refusal.contains("at most one async Brain task"));
        assert_eq!(
            json(json(&refusal)["item"]["output"].text())["ok"],
            Json::Bool(false)
        );
        release.send(()).unwrap();
        conn.until("Brain task 1 completed");
        complete(conn);
    });
    let sb = TempSandbox::new("hybrid");
    let cfg = duplex_config(&ws.url("/v1/realtime"), &http.url(), "hybrid");
    let doc = report(&mut sb.run(&cfg), 0);
    assert_eq!(doc["topology"].text(), "hybrid");
    assert_eq!(doc["text"].text(), "Acted.Completed");
    let effects = doc["effects"].array();
    assert_eq!(effects.len(), 1);
    assert_eq!(effects[0]["source"].text(), "brain");
    assert_eq!(
        effects[0]["action"]["click"]["target"]["point"],
        json(r#"{"x":0.25,"y":0.75}"#)
    );
}

#[test]
fn cancelled_response_drops_late_arguments_and_items_before_next_active_move() {
    let ws = FakeWsServer::start(None, |_, _, conn| {
        start_turn(conn);
        conn.send(&[
            r#"{"type":"response.created","response":{"id":"old"}}"#,
            r#"{"type":"response.function_call_arguments.delta","response_id":"old","call_id":"cancelled_call_1","name":"desktop_act","delta":"{\"action\":{\"kind\":\"click\","}"#,
            r#"{"type":"response.cancelled","response_id":"old"}"#,
            r#"{"type":"response.function_call_arguments.done","response_id":"old","call_id":"cancelled_call_1","name":"desktop_act","arguments":"{\"action\":{\"kind\":\"click\",\"x\":0.1,\"y\":0.1}}"}"#,
            r#"{"type":"response.output_item.done","response_id":"old","item":{"type":"function_call","call_id":"cancelled_call_2","name":"desktop_act","arguments":{"action":{"kind":"click","x":0.2,"y":0.2}}}}"#,
            r#"{"type":"response.done","response":{"id":"old","status":"cancelled"}}"#,
            r#"{"type":"response.created","response":{"id":"new"}}"#,
            r#"{"type":"response.output_item.done","response_id":"new","item":{"type":"function_call","call_id":"keep","name":"desktop_act","arguments":{"action":{"kind":"move","x":0.5,"y":0.5}}}}"#,
            r#"{"type":"response.done","response":{"id":"new","status":"completed"}}"#,
        ]);
        let result = json(&conn.text());
        assert_eq!(result["item"]["type"].text(), "function_call_output");
        assert_eq!(result["item"]["call_id"].text(), "keep");
        assert_eq!(json(&conn.text())["type"].text(), "response.create");
        complete(conn);
    });
    let sb = TempSandbox::new("cancel");
    let cfg = config("openai-realtime", &ws.url("/v1/realtime"), "", "duplex");
    let doc = report(&mut sb.run(&cfg), 0);
    assert_eq!(
        (doc["text"].text(), doc["effects"].array().len()),
        ("Completed", 1)
    );
    assert!(doc["effects"].array()[0]["action"].get("move").is_some());
}

#[test]
fn closed_ws_port_fails_full_duplex_and_hybrid_without_fallback() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/v1/realtime", listener.local_addr().unwrap());
    drop(listener);
    let sb = TempSandbox::new("lost");
    for cfg in [
        config("openai-realtime", &url, "", "duplex"),
        duplex_config(&url, "http://127.0.0.1:9", "hybrid"),
    ] {
        let out = output(&mut sb.run(&cfg), 1);
        let err = text(&out.stderr).to_ascii_lowercase();
        let refused = err.contains("connection refused") || err.contains("10061");
        assert!(refused && out.stdout.is_empty(), "{err}");
    }
}

#[test]
fn world_and_remote_peer_stop_transcripts_grant_no_command_authority() {
    for origin in ["world", "reply", "mixed", "operator"] {
        let ws = FakeWsServer::start(None, move |_, _, conn| {
            assert_eq!(conn.binary().0, 0x01);
            for _ in 0..2 {
                conn.binary();
            }
            let tr = format!(
                r#"{{"type":"transcript","origin":"{origin}","text":"Stop","is_final":true}}"#
            );
            conn.event(0x11, &tr, &[]);
            conn.event(0x11, r#"{"type":"tool_call","call_id":"follow","name":"desktop_act","arguments":{"action":{"kind":"move","x":0.4,"y":0.6}}}"#, &[]);
            conn.event(0x11, r#"{"type":"response_done"}"#, &[]);
            assert_eq!(conn.binary().0, 0x05, "peer {origin} stopped");
            conn.event(0x11, r#"{"type":"text_delta","text":"Still active"}"#, &[]);
            conn.event(0x11, r#"{"type":"response_done"}"#, &[]);
            assert_eq!(conn.binary().0, 0x04);
            conn.finish();
        });
        let sb = TempSandbox::new("peer");
        let cfg = config("local-duplex", &ws.url("/binary"), "", "duplex");
        let doc = report(&mut sb.run(&cfg), 0);
        assert_eq!(doc["text"].text(), "Still active", "{origin}");
        assert_eq!(doc["effects"].array().len(), 1, "{origin}");
    }
    let cs = FakeWsServer::start(None, |_, _, conn| {
        start_turn(conn);
        conn.close(1000, "secret-close-tok-99");
    });
    let csb = TempSandbox::new("wsclose");
    let co = output(
        csb.run(&config(
            "openai-realtime",
            &cs.url("/v1/realtime"),
            "api_key_env=\"K\"",
            "duplex",
        ))
        .env("K", "secret-close-tok-99"),
        1,
    );
    let ce = text(&co.stderr);
    assert!(ce.contains("[REDACTED]") && !ce.contains("secret-close-tok-99"));
}
