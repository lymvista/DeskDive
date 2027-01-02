pub mod common;

use common::*;

fn client(sb: &TempSandbox, backend: &str) -> McpClient {
    McpClient::start(sb.command().args([
        "--log",
        "debug",
        "--session",
        backend,
        "mcp",
        "--observation-json",
        "obs.json",
    ]))
}

fn invalid(mcp: &mut McpClient, name: &str, args: &str, reason: &str) {
    let reply = mcp.call(name, args);
    assert_eq!(reply["error"]["code"], json("-32602"), "{args}");
    assert!(
        reply["error"]["message"].text().contains(reason),
        "{reply:?}"
    );
}

fn env_json(e: &Json, seq: u64, cmd: &str, obs_id: u64) -> String {
    format!(
        r#"{{"session_id":"{}","generation_id":{},"seq":{seq},"command_id":"{cmd}","scene_revision":{},"observation_id":{obs_id}}}"#,
        e["session_id"].text(),
        e["generation_id"].uint(),
        e["scene_revision"].uint()
    )
}

fn stale_observation(mcp: &mut McpClient, env: &Json, id: u64) {
    let e = env_json(env, 1, "old", id);
    invalid(
        mcp,
        "desktop_act",
        &format!(r#"{{"action":{{"wait":{{"ms":1}}}},"envelope":{e}}}"#),
        "stale_context",
    );
}

fn failure(mcp: &mut McpClient, name: &str, args: &str) -> Json {
    let reply = mcp.call(name, args);
    assert_eq!(reply["result"]["isError"], Json::Bool(true), "{reply:?}");
    json(reply["result"]["content"].array()[0]["text"].text())
}

fn planned(mcp: &mut McpClient, args: &str) -> Json {
    let reply = mcp.call("desktop_act", args);
    let result = &reply["result"];
    assert_ne!(result.get("isError"), Some(&Json::Bool(true)), "{result:?}");
    let blocks = result["content"].array();
    assert_eq!(blocks.len(), 1, "preview must not return action images");
    let meta = json(blocks[0]["text"].text());
    assert_eq!(meta["status"].text(), "planned");
    assert_eq!(meta["utility"].uint(), 0);
    meta
}

const MOVE: &str = r#"{"move":{"target":{"point":{"x":0.25,"y":0.5}}}}"#;
fn workflow(n: usize, checkpoints: &str) -> String {
    let steps = vec![MOVE; n].join(",");
    format!(
        r#"{{"request_id":"51","coordinates":"source_normalized","post_action":"automatic","return_observation":true,"workflow":{{"steps":[{steps}],"checkpoints":[{checkpoints}]}}}}"#
    )
}

#[test]
fn six_tool_stdio_schema_and_strict_action_wire_validation() {
    let sb = TempSandbox::new("schema");
    let mut mcp = client(&sb, "x11");
    let list = mcp.tools();
    let tools = list["result"]["tools"].array();
    for t in tools {
        assert_eq!(t["inputSchema"]["additionalProperties"], Json::Bool(false));
    }
    let act = &tools[1]["inputSchema"];
    let p = &act["properties"];
    let wf = &p["workflow"]["properties"];
    let blk = &p["update"]["properties"]["block"]["oneOf"].array()[0];
    assert_eq!(act["oneOf"].array().len(), 3);
    assert_eq!(p["request_id"]["pattern"].text(), "^[0-9]+$");
    assert_eq!(wf["steps"]["maxItems"].uint(), 12);
    assert_eq!(wf["checkpoints"]["maxItems"].uint(), 3);
    assert_eq!(blk["maxItems"].uint(), 3);
    const BAD: &str = r#"{"action":{"text":"hello"},"junk":1}|unknown parameter
{"request_id":1,"action":{"text":"hello"}}|decimal digit string
{"action":{"text":"x"},"update":{"ready":{"text":"x"}}}|exactly one
{"action":{"move":{},"click":{}}}|exactly one
{"post_action":"client_managed","action":{"text":"x"}}|client_managed
{"action":{"key":{"chord":[]}}}|nonempty
{"action":{"click":{"target":{"node":999999}}}}|stale_context
{"coordinates":{"view_normalized":"9"},"request_id":"9","action":{"text":"x"}}|matching latest
{"update":{"semantic_action":{"intent":"open_url","target":"a","expected_effect":"b","extra":1}}}|unknown parameter
{"request_id":"1","workflow":{"steps":[],"extra":0}}|unknown parameter
{"workflow":{"steps":[]}}|require request_id
{"return_observation":true,"action":{"wait":{"ms":0}}}|return_observation"#;
    for line in BAD.lines() {
        let (args, reason) = line.split_once('|').unwrap();
        invalid(&mut mcp, "desktop_act", args, reason);
    }
    let s = mcp.tool("session_stop", "{}");
    assert_eq!((s["status"].text(), s["held_after"].uint()), ("stopped", 0));
    mcp.finish(false);
}

#[test]
fn workflow_preview_enforces_checkpoint_and_size_limits_without_fabricating_images() {
    let sb = TempSandbox::new("workflow");
    configure_mode(&sb, "plan");
    let mut mcp = client(&sb, "x11");
    assert_eq!(mcp.tool("session_status", "{}")["mode"].text(), "plan");
    invalid(
        &mut mcp,
        "desktop_act",
        &workflow(5, "1,2,3,4"),
        "at most 3",
    );
    invalid(&mut mcp, "desktop_act", &workflow(13, "1"), "at most 12");
    let meta = planned(&mut mcp, &workflow(12, "1,2,3"));
    assert_eq!(meta["steps_settled"].uint(), 12);
    assert!(meta.get("checkpoints").is_none() && meta.get("observation").is_none());
    // Leading zeros preserve a valid decimal id while changing only the request size.
    let base = workflow(1, "").replace("\"51\"", "\"52\"");
    let exact = base.replacen(
        "\"52\"",
        &format!("\"{}52\"", "0".repeat(16384 - base.len())),
        1,
    );
    assert_eq!(exact.len(), 16384);
    let over = exact.replacen("52\"", "053\"", 1);
    invalid(&mut mcp, "desktop_act", &over, "16384");
    planned(&mut mcp, &exact);
    mcp.finish(true);
}

fn configure_mode(sb: &TempSandbox, mode: &str) {
    let cfg = config("openai-compat", "http://127.0.0.1:9", "", "brain")
        + &format!("[control]\ntask_kind = \"{mode}\"\n");
    sb.write("XDG_CONFIG_HOME/deskdive/deskdive.toml", &cfg);
}

fn semantic(intent: &str, target: &str) -> String {
    format!(
        r#"{{"update":{{"semantic_action":{{"intent":"{intent}","target":"{target}","expected_effect":"ok"}}}}}}"#
    )
}

#[test]
fn imported_run_validates_semantic_targets_without_claiming_native_effects() {
    let sb = TempSandbox::new("semantics");
    configure_mode(&sb, "run");
    let mut mcp = client(&sb, "x11");
    assert_eq!(mcp.tool("session_status", "{}")["mode"].text(), "run");
    invalid(
        &mut mcp,
        "desktop_act",
        &semantic("focus_window", ""),
        "not dispatchable",
    );
    const BAD_SEM: &str = "open_url|file:///etc/passwd\nopen_url|javascript:alert(1)\nopen_url|https:///path\nopen_url|http://bad host\nopen_url|http://[\nopen_url|http://[::1]extra\nopen_url|https://example.org:abc\nopen_url|https://example.org:0\nopen_url|http://example.org:99999\nopen_url|http://example.org:\nopen_url|http://bad-.example\nopen_url|http://user@host..org\nopen_url|https://example.com/\\u0007\nlaunch_app|x\\u0000\nfocus_window|x\\n\nclipboard_paste|x\\u0001";
    for line in BAD_SEM.lines() {
        let (intent, target) = line.split_once('|').unwrap();
        let meta = failure(&mut mcp, "desktop_act", &semantic(intent, target));
        assert_eq!(
            (meta["status"].text(), meta["utility"].uint()),
            ("failed", 0)
        );
        assert!(meta["disposition"].get("rejected").is_some());
    }
    const OK_SEM: &[(&str, &str)] = &[
        ("open_url", "https://example.com"),
        ("open_url", "https://user:pass@[::1]:65535/path?q=test"),
        ("launch_app", "example"),
        ("focus_window", "title"),
        ("clipboard_paste", r"line\n\tend"),
    ];
    for &(intent, target) in OK_SEM {
        let meta = mcp.tool("desktop_act", &semantic(intent, target));
        assert_eq!(meta["status"].text(), "applied_unverified");
        assert_eq!(meta["utility"].uint(), 0);
        let r = meta["disposition"]["applied_unverified"]["reason"].text();
        assert_eq!(
            r,
            "imported fixture cannot execute or verify native semantic action"
        );
    }
    mcp.finish(true);
}

#[test]
fn updates_allow_three_steps_timed_blocks_and_semantic_intents() {
    let sb = TempSandbox::new("updates");
    configure_mode(&sb, "plan");
    let mut mcp = client(&sb, "x11");
    let block = |n| format!(r#"{{"update":{{"block":[{}]}}}}"#, vec![MOVE; n].join(","));
    invalid(&mut mcp, "desktop_act", &block(4), "at most 3");
    assert_eq!(planned(&mut mcp, &block(3))["steps_settled"].uint(), 3);
    let timed = format!(
        r#"{{"update":{{"block":{{"steps":[{MOVE},{MOVE}],"timing":[{{"expiry_ms":2000}},{{"offset_ms":1,"expiry_ms":3000}}]}}}}}}"#
    );
    assert_eq!(planned(&mut mcp, &timed)["steps_settled"].uint(), 2);
    for intent in ["open_url", "launch_app", "focus_window", "clipboard_paste"] {
        planned(&mut mcp, &semantic(intent, "test"));
    }
    mcp.finish(true);
}

#[test]
fn cropped_views_preserve_full_source_points_but_refuse_workflows_and_out_of_bounds_actions() {
    let sb = TempSandbox::new("crop");
    let mut mcp = client(&sb, "x11");
    const BAD_OBS: &str = r#"{"roi":{"x":0,"y":0,"width":0,"height":1}}|rect.width
{"max_size":[0,5]}|max_size
{"source":{"surface_id":1}}|source crop
{"roi":{"x":0,"y":0,"width":2,"height":2,"unknown":1}}|unknown parameter"#;
    for l in BAD_OBS.lines() {
        let (a, r) = l.split_once('|').unwrap();
        invalid(&mut mcp, "desktop_observe", a, r);
    }
    let roi = r#"{"x":2,"y":2,"width":8,"height":8}"#;
    let before = mcp.tool("session_status", "{}")["observation_id"].uint();
    const SRCS: &str = r#"{"surface_id":77}|source surface_id mismatch
{"surface_id":"1"}|unsigned integer
{"surface_id":1,"extra":2}|unknown parameter"#;
    for l in SRCS.lines() {
        let (src, r) = l.split_once('|').unwrap();
        let a = format!(r#"{{"roi":{roi},"source":{src}}}"#);
        invalid(&mut mcp, "desktop_observe", &a, r);
    }
    let msg = "requested ROI lies outside observation bounds";
    let oob = r#"{"roi":{"x":16,"y":1,"width":2,"height":2}}"#;
    let bo = oob.replacen('{', r#"{"source":{"surface_id":77},"#, 1);
    invalid(
        &mut mcp,
        "desktop_observe",
        &bo,
        "source surface_id mismatch",
    );
    let st = mcp.tool("session_status", "{}");
    assert_eq!(st["observation_id"].uint(), before);
    let r8 = json(r#"{"x":0,"y":0,"width":8,"height":8}"#);
    for b in [
        oob,
        r#"{"roi":{"x":-10,"y":0,"width":10,"height":10}}"#,
        r#"{"include_image":false,"roi":{"x":16,"y":1,"width":2,"height":2}}"#,
    ] {
        let f = failure(&mut mcp, "desktop_observe", b);
        assert_eq!(f["reason"].text(), msg);
    }
    for o in [
        r#"{"roi":{"x":-8,"y":-8,"width":16,"height":16}}"#,
        r#"{"roi":{"x":-100,"y":-50,"width":108,"height":58}}"#,
        r#"{"include_image":false,"roi":{"x":-8,"y":-8,"width":16,"height":16}}"#,
    ] {
        assert_eq!(mcp.tool("desktop_observe", o)["roi"], r8);
    }
    let full_o = r#"{"roi":{"x":-8,"y":-8,"width":32,"height":32}}"#;
    let b16 = json(r#"{"x":0,"y":0,"width":16,"height":16}"#);
    assert_eq!(mcp.tool("desktop_observe", full_o)["roi"], b16);
    planned(&mut mcp, &workflow(2, "1").replace("\"51\"", "\"52\""));
    let c_arg = format!(r#"{{"roi":{roi},"source":{{"surface_id":1}}}}"#);
    let crop = mcp.tool("desktop_observe", &c_arg);
    assert_eq!(
        (&crop["roi"], crop["observation_id"].uint()),
        (&json(roi), before + 4)
    );
    assert_eq!(crop["image_withheld"], Json::Bool(true));
    assert!(crop.get("view_correlation").is_none());
    let click = r#"{"coordinates":"source_normalized","action":{"click":{"target":{"point":{"x":0.9,"y":0.9}}}}}"#;
    for bad in ["-0.1", "1001"] {
        invalid(
            &mut mcp,
            "desktop_act",
            &click.replacen("0.9", bad, 1),
            "outside",
        );
    }
    planned(&mut mcp, click);
    invalid(&mut mcp, "desktop_act", &workflow(2, "1"), "uncropped");
    let ro = format!(r#"{{"return_observation":true,"action":{MOVE}}}"#);
    invalid(&mut mcp, "desktop_act", &ro, "uncropped");
    let full = mcp.call("desktop_observe", "{}");
    let blocks = full["result"]["content"].array();
    assert_eq!(blocks[1]["mimeType"].text(), "image/jpeg");
    let env = &json(blocks[0]["text"].text())["envelope"];
    stale_observation(&mut mcp, env, crop["observation_id"].uint());
    planned(&mut mcp, &workflow(2, "1").replace("\"51\"", "\"52\""));
    mcp.finish(true);
}

#[test]
fn live_workflow_requires_a_foreground_observation_before_the_first_step() {
    let sb = TempSandbox::new("foreground");
    let mut mcp = McpClient::start(sb.command().arg("mcp"));
    let env = mcp.tool("session_status", "{}");
    assert_eq!(env["observation_id"], Json::Null);
    stale_observation(&mut mcp, &env, 999);
    invalid(
        &mut mcp,
        "desktop_act",
        &workflow(2, ""),
        "missing foreground active_window evidence",
    );
    mcp.finish(true);
}

#[test]
fn wayland_refuses_guarded_workflows_even_without_checkpoints() {
    let sb = TempSandbox::new("wayland");
    let mut mcp = client(&sb, "wayland");
    for cps in ["", "1"] {
        let result = failure(&mut mcp, "desktop_act", &workflow(2, cps));
        assert_eq!(result["status"].text(), "unsupported_wayland");
        assert_eq!(result["native_wayland"], Json::Bool(true));
    }
    mcp.finish(true);
}

#[test]
fn headless_overlay_is_unverified_and_the_same_receipt_replays_without_conflicts() {
    let sb = TempSandbox::new("overlay");
    let mut mcp = client(&sb, "x11");
    let args = r#"{"request_id":"401","shapes":[{"circle":{"center":{"x":0.5,"y":0.5},"radius_px":4}},{"box":{"bounds":{"x":1,"y":2,"width":8,"height":5}}},{"normalized_rect":{"top_left":{"x":0.1,"y":0.1},"bottom_right":{"x":0.4,"y":0.4}}},{"arrow":{"from":{"x":0.1,"y":0.2},"to":{"x":0.8,"y":0.9}}},{"label":{"at":{"x":0.3,"y":0.3},"text":"Pin"}}]}"#;
    let result = mcp.tool("overlay_annotate", args);
    assert_eq!(
        (result["status"].text(), &result["presented"]),
        ("applied_unverified", &Json::Bool(false))
    );
    assert_eq!(result["shapes"].uint(), 5);
    let receipt = mcp.tool("session_status", r#"{"get_result":"401"}"#);
    assert_eq!(
        receipt["state"]["settled"]["disposition"],
        result["disposition"]
    );
    assert!(result["disposition"].get("applied_unverified").is_some());
    let replay = mcp.tool("overlay_annotate", args);
    assert_eq!(
        (&replay["replayed"], &replay["state"]),
        (&Json::Bool(true), &receipt["state"])
    );
    let conflict = failure(&mut mcp, "overlay_annotate", &args.replace("Pin", "Other"));
    assert_eq!(conflict["status"].text(), "idempotency_conflict");
    let cl = mcp.tool("overlay_annotate", r#"{"request_id":"402","shapes":[]}"#);
    assert_eq!(
        (cl["status"].text(), &cl["presented"]),
        ("cleared", &Json::Bool(false))
    );
    mcp.finish(true);
    let pb = TempSandbox::new("priv-ann");
    let c = config("openai-compat", "http://127.0.0.1:9", "", "brain")
        + "\n[control]\ntask_kind=\"plan\"\n[boundaries]\nprivate_apps=[\"SecretVault\"]";
    pb.write("XDG_CONFIG_HOME/deskdive/deskdive.toml", &c);
    let mut pm = client(&pb, "x11");
    let ov = pm.tool("overlay_annotate", &args.replace("Pin", "P"));
    assert_ne!(ov["status"].text(), "boundary_blocked");
    assert_eq!(
        planned(&mut pm, &workflow(2, "1"))["status"].text(),
        "planned"
    );
    let ctrl = failure(&mut pm, "desktop_act", r#"{"action":{"text":"a\u0007b"}}"#);
    assert_eq!(ctrl["status"].text(), "rejected");
    pm.finish(true);
}

#[test]
fn resume_is_read_only_and_previewed_holds_do_not_reserve_live_input() {
    let sb = TempSandbox::new("resume");
    let mut mcp = client(&sb, "x11");
    let before = mcp.tool("session_status", "{}");
    assert_eq!(before["phase"].text(), "open");
    assert_eq!(before["local_resume_required"], Json::Bool(false));
    assert_eq!(mcp.tool("session_resume", "{}")["ok"], Json::Bool(true));
    for (t, a, r) in [
        ("session_resume", r#"{"force":true}"#, "takes no arguments"),
        ("session_status", r#"{"pause":true}"#, "unknown parameter"),
    ] {
        invalid(&mut mcp, t, a, r);
    }
    assert_eq!(mcp.tool("session_status", "{}"), before);
    for a in [
        r#"{"request_id":"31","action":{"hold":{"duration_ms":10000,"inputs":{"keys":{"keys":["shift"]}}}}}"#,
        r#"{"request_id":"32","action":{"release_all":{}}}"#,
    ] {
        planned(&mut mcp, a);
        assert_eq!(mcp.tool("session_resume", "{}")["ok"], Json::Bool(true));
    }
    mcp.finish(true);
}

#[test]
fn request_ids_replay_only_the_original_payload_across_all_tools() {
    let sb = TempSandbox::new("replay");
    configure_mode(&sb, "plan");
    let mut mcp = client(&sb, "x11");
    let obs = mcp.tool("desktop_observe", "{}");
    let e = env_json(
        &obs["envelope"],
        1,
        "r1",
        obs["envelope"]["observation_id"].uint(),
    );
    let act = |ev: &str, r: &str, x: &str| {
        format!(
            r#"{{"request_id":"{r}","envelope":{ev},"action":{{"move":{{"target":{{"point":{{"x":{x},"y":0.5}}}}}}}}}}"#
        )
    };
    let id = u64::MAX.to_string();
    let args = act(&e, &id, "0.25");
    let first = planned(&mut mcp, &args);
    assert_eq!(first["request_id"].text(), id);
    assert_eq!(first["state"]["settled"]["disposition"].text(), "planned");
    for obs_bump in [false, true] {
        if obs_bump {
            let _ = mcp.tool("desktop_observe", "{}");
        }
        let a = args.replace(r#"{"x":0.25,"y":0.5}"#, r#"{"y":0.5,"x":0.25}"#);
        let replay = planned(&mut mcp, if obs_bump { &a } else { &args });
        assert_eq!(replay["replayed"], Json::Bool(true));
        assert_eq!(replay["state"], first["state"]);
    }
    let inv = |m: &mut McpClient, a: &str, r: &str| invalid(m, "desktop_act", a, r);
    inv(&mut mcp, &act(&e, "999", "0.25"), "stale_context");
    let vid = mcp.tool("desktop_observe", "{}")["observation_id"].uint();
    let v_act = format!(
        r#"{{"request_id":"77","coordinates":{{"view_normalized":"{vid}"}},"action":{{"move":{{"target":{{"point":{{"x":0.5,"y":0.5}}}}}}}}}}"#
    );
    assert_eq!(planned(&mut mcp, &v_act)["request_id"].text(), "77");
    let _ = mcp.tool("desktop_observe", "{}");
    assert_eq!(planned(&mut mcp, &v_act)["replayed"], Json::Bool(true));
    let bsb = TempSandbox::new("p2");
    let bc = config("openai-compat", "http://127.0.0.1:9", "", "brain")
        + "[control]\ntask_kind=\"plan\"\n[boundaries]\nblocked_regions=[{x=0.0,y=0.0,width=0.5,height=1.0}]\n";
    bsb.write("XDG_CONFIG_HOME/deskdive/deskdive.toml", &bc);
    let mut bm = client(&bsb, "x11");
    let bobs = bm.tool("desktop_observe", "{}");
    let be = env_json(
        &bobs["envelope"],
        1,
        "p",
        bobs["envelope"]["observation_id"].uint(),
    );
    planned(&mut bm, &act(&be, "31", "0.75"));
    let _ = bm.tool("desktop_observe", "{}");
    for r in ["31", "32"] {
        let b = failure(&mut bm, "desktop_act", &act(&be, r, "0.25"));
        assert_eq!(b["status"].text(), "boundary_blocked");
        inv(&mut bm, &act(&be, r, "0.85"), "stale_context");
    }
    bm.finish(true);
    let cobs = mcp.tool("desktop_observe", "{}");
    let ce = env_json(
        &cobs["envelope"],
        2,
        "r2",
        cobs["envelope"]["observation_id"].uint(),
    );
    let take = format!(r#"{{"request_id":"{id}","take_command":true}}"#);
    for (t, p) in [
        ("desktop_act", act(&ce, &id, "0.75")),
        ("session_status", take),
    ] {
        assert_eq!(
            failure(&mut mcp, t, &p)["status"].text(),
            "idempotency_conflict"
        );
    }
    assert_eq!(
        failure(&mut mcp, "session_status", r#"{"get_result":"4"}"#)["state"].text(),
        "result_unavailable"
    );
    mcp.finish(true);
}
