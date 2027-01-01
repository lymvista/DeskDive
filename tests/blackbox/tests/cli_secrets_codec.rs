//! Black-Box Tests: ToolCodec three-part separation,
//! SecretResolver precedence + zero-leak, and `run`/`plan`/`guide` CLI flags.

mod common;

use common::{
    FakeHttpServer, FakeResponse, JsonVal, TempSandbox, find_rolling_log_file, run_cmd,
    sample_observation_json,
};
use std::fs;

#[test]
fn tool_codec_three_part_separation_json_and_xml() {
    let server = FakeHttpServer::start(|_turn_idx, req| {
        let body = req.json_body();
        let msgs = body
            .get("messages")
            .and_then(JsonVal::as_array)
            .expect("messages array");
        let is_tool_followup = msgs
            .iter()
            .any(|m| m.get("role").and_then(JsonVal::as_str) == Some("tool"));
        let is_xml_run = msgs
            .iter()
            .any(|m| common::message_contains_text(m, "XML_CASE"));

        if is_xml_run {
            if !is_tool_followup {
                // Split XML tags mid-token across SSE chunks to test incremental buffering.
                let deltas = [
                    "<spe",
                    "ech>Tap ",
                    "target</speech><thi",
                    "nk>hidden xml thought</thi",
                    "nk><cli",
                    "ck x=\"500\" y=\"250\"/>Visible done.",
                ];
                let mut sse = String::new();
                for d in deltas {
                    let esc = d.replace('"', "\\\"");
                    sse.push_str(&format!(
                        "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{esc}\"}}}}]}}\n\n"
                    ));
                }
                sse.push_str(
                    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                );
                FakeResponse::sse(sse)
            } else {
                FakeResponse::sse(
                    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"XML finished.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                )
            }
        } else if !is_tool_followup {
            let sse = concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"<think>secret plan</think>Visible <speech>Spoken words</speech> reply <tool_call>{\\\"name\\\":\\\"desktop_act\\\",\\\"arguments\\\":{\\\"action\\\":{\\\"kind\\\":\\\"move\\\",\\\"x\\\":0.5,\\\"y\\\":0.5}}}</tool_call>\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n"
            );
            FakeResponse::sse(sse)
        } else {
            FakeResponse::sse(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"JSON finished.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            )
        }
    });

    let sb = TempSandbox::new("tool_codec");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", false));
    let cfg = sb.write(
        "deskdive.toml",
        &format!(
            r#"
version = 3
[providers.p]
kind = "openai-compat"
endpoint = "{}/v1"
model = "codec-test"
[routing]
topology = "brain_only"
brain = {{ provider = "p" }}
"#,
            server.base_url()
        ),
    );

    // 1. JSON codec three-part separation (<think>, <speech>, <tool_call>) on Turn 1 (--max-turns 1)
    let mut cmd_json = sb.command();
    cmd_json
        .arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("run")
        .arg("--dev")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--codec")
        .arg("json")
        .arg("--max-turns")
        .arg("1")
        .arg("--task")
        .arg("JSON_CASE");
    let out_json = run_cmd(cmd_json);
    assert!(
        out_json.status.success(),
        "json codec failed: {}",
        String::from_utf8_lossy(&out_json.stderr)
    );
    let rep_json =
        JsonVal::parse(&String::from_utf8_lossy(&out_json.stdout)).expect("valid JSON output");
    let vis_json = rep_json.get("text").and_then(JsonVal::as_str).unwrap_or("");
    let speech_json = rep_json
        .get("speech")
        .and_then(JsonVal::as_str)
        .unwrap_or("");
    let reason_json = rep_json
        .get("reasoning")
        .and_then(JsonVal::as_str)
        .unwrap_or("");

    for forbidden in [
        "<think>",
        "</think>",
        "<tool_call>",
        "<speech>",
        "\"desktop_act\"",
        "secret plan",
    ] {
        assert!(
            !vis_json.contains(forbidden),
            "raw tag `{forbidden}` leaked into visible text: {vis_json:?}"
        );
        assert!(
            !speech_json.contains(forbidden),
            "raw tag `{forbidden}` leaked into speech text: {speech_json:?}"
        );
    }
    assert!(
        vis_json.contains("Visible") && vis_json.contains("reply"),
        "expected Turn 1 visible text, got: {vis_json:?}"
    );
    assert!(speech_json.contains("Spoken words"));
    assert_eq!(reason_json, "secret plan");
    let effects_json = rep_json
        .get("effects")
        .and_then(JsonVal::as_array)
        .expect("effects array");
    assert!(
        !effects_json.is_empty(),
        "expected decoded JSON tool_call effect"
    );

    // 2. XML codec split across chunk boundaries (<spe + ech>, <cli + ck .../>) on Turn 1 (--max-turns 1)
    let mut cmd_xml = sb.command();
    cmd_xml
        .arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("run")
        .arg("--dev")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--codec")
        .arg("xml")
        .arg("--max-turns")
        .arg("1")
        .arg("--task")
        .arg("XML_CASE");
    let out_xml = run_cmd(cmd_xml);
    assert!(
        out_xml.status.success(),
        "xml codec failed: {}",
        String::from_utf8_lossy(&out_xml.stderr)
    );
    let rep_xml =
        JsonVal::parse(&String::from_utf8_lossy(&out_xml.stdout)).expect("valid JSON output");
    let vis_xml = rep_xml.get("text").and_then(JsonVal::as_str).unwrap_or("");
    let speech_xml = rep_xml
        .get("speech")
        .and_then(JsonVal::as_str)
        .unwrap_or("");
    let reason_xml = rep_xml
        .get("reasoning")
        .and_then(JsonVal::as_str)
        .unwrap_or("");

    for forbidden in ["<speech>", "<think>", "<click", "/>", "hidden xml thought"] {
        assert!(
            !vis_xml.contains(forbidden),
            "raw XML `{forbidden}` leaked into visible text: {vis_xml:?}"
        );
        assert!(
            !speech_xml.contains(forbidden),
            "raw XML `{forbidden}` leaked into speech text: {speech_xml:?}"
        );
    }
    assert_eq!(vis_xml, "Visible done.");
    assert!(
        speech_xml.contains("Tap target"),
        "expected Turn 1 speech text, got: {speech_xml:?}"
    );
    assert_eq!(reason_xml, "hidden xml thought");
    let effects_xml = rep_xml
        .get("effects")
        .and_then(JsonVal::as_array)
        .expect("effects array");
    assert!(!effects_xml.is_empty(), "expected decoded XML click effect");

    let reqs = server.requests();
    assert_eq!(reqs.len(), 2, "1 request for JSON + 1 request for XML");
}

#[test]
fn secret_resolver_precedence_and_zero_leak() {
    const ENV_FILE_SECRET: &str = "sk-envfile-secret-11111-keep-private";
    const PROC_ENV_SECRET: &str = "sk-procenv-winner-22222-keep-private";

    let server = FakeHttpServer::start(|idx, _req| {
        if idx == 2 {
            // Simulate an upstream 401 echoing back the bearer secret in its error payload.
            FakeResponse::json_error(
                401,
                format!("{{\"error\":\"unauthorized key {ENV_FILE_SECRET}\"}}"),
            )
        } else {
            FakeResponse::sse(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Secret ok.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            )
        }
    });

    let sb = TempSandbox::new("secrets");
    let env_file = sb.write(
        "secrets.env",
        &format!("# comment\nexport TEST_DESKDIVE_KEY=\"{ENV_FILE_SECRET}\"\n"),
    );
    let cfg = sb.write(
        "deskdive.toml",
        &format!(
            r#"
version = 3
[providers.p]
kind = "openai-compat"
endpoint = "{}/v1"
model = "secret-test"
api_key_env = "TEST_DESKDIVE_KEY"
[routing]
topology = "brain_only"
brain = {{ provider = "p" }}
"#,
            server.base_url()
        ),
    );
    let log_dir = sb.path("logs");
    fs::create_dir_all(&log_dir).expect("create logs dir");
    let log_path = log_dir.join("secret_audit.jsonl");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", false));

    // 1. Resolve from $DESKDIVE_ENV_FILE
    let mut cmd1 = sb.command();
    cmd1.env("DESKDIVE_ENV_FILE", &env_file)
        .env_remove("TEST_DESKDIVE_KEY")
        .arg("--config")
        .arg(&cfg)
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
        .arg("Check env file");
    let out1 = run_cmd(cmd1);
    assert!(out1.status.success());

    // 2. Process env overrides $DESKDIVE_ENV_FILE
    let mut cmd2 = sb.command();
    cmd2.env("DESKDIVE_ENV_FILE", &env_file)
        .env("TEST_DESKDIVE_KEY", PROC_ENV_SECRET)
        .arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("run")
        .arg("--dev")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--task")
        .arg("Check process env override");
    let out2 = run_cmd(cmd2);
    assert!(out2.status.success());

    // 3. HTTP 401 echoing secret must be scrubbed from stdout, stderr, and log file
    let mut cmd3 = sb.command();
    cmd3.env("DESKDIVE_ENV_FILE", &env_file)
        .env_remove("TEST_DESKDIVE_KEY")
        .arg("--config")
        .arg(&cfg)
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
        .arg("Trigger 401");
    let out3 = run_cmd(cmd3);
    assert!(!out3.status.success(), "HTTP 401 must fail");

    let reqs = server.requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(
        reqs[0].header("authorization"),
        Some(format!("Bearer {ENV_FILE_SECRET}").as_str())
    );
    assert_eq!(
        reqs[1].header("authorization"),
        Some(format!("Bearer {PROC_ENV_SECRET}").as_str())
    );

    for (label, text) in [
        (
            "out1.stdout",
            String::from_utf8_lossy(&out1.stdout).into_owned(),
        ),
        (
            "out1.stderr",
            String::from_utf8_lossy(&out1.stderr).into_owned(),
        ),
        (
            "out2.stdout",
            String::from_utf8_lossy(&out2.stdout).into_owned(),
        ),
        (
            "out2.stderr",
            String::from_utf8_lossy(&out2.stderr).into_owned(),
        ),
        (
            "out3.stdout",
            String::from_utf8_lossy(&out3.stdout).into_owned(),
        ),
        (
            "out3.stderr",
            String::from_utf8_lossy(&out3.stderr).into_owned(),
        ),
    ] {
        assert!(
            !text.contains(ENV_FILE_SECRET) && !text.contains(PROC_ENV_SECRET),
            "plaintext secret leaked in {label}: {text}"
        );
    }

    assert!(
        String::from_utf8_lossy(&out3.stderr).contains("[REDACTED]"),
        "expected [REDACTED] placeholder in 401 error"
    );

    if let Some(rolled) = find_rolling_log_file(&log_dir, "secret_audit.jsonl") {
        let log_raw = fs::read_to_string(rolled).expect("read log file");
        assert!(
            !log_raw.contains(ENV_FILE_SECRET) && !log_raw.contains(PROC_ENV_SECRET),
            "plaintext secret leaked in --log-file"
        );
    }
}

#[test]
fn cli_subcommands_run_plan_guide_and_global_flags() {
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
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Subcommand done.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            );
        }
        let is_guide = msgs
            .iter()
            .any(|m| common::message_contains_text(m, "Guide"));
        if is_guide {
            FakeResponse::sse(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"g1\",\"type\":\"function\",\"function\":{\"name\":\"desktop_act\",\"arguments\":\"{\\\"action\\\":{\\\"kind\\\":\\\"circle\\\",\\\"x\\\":0.5,\\\"y\\\":0.5,\\\"radius_px\\\":20}}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",
            )
        } else {
            FakeResponse::sse(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"r1\",\"type\":\"function\",\"function\":{\"name\":\"desktop_act\",\"arguments\":\"{\\\"action\\\":{\\\"kind\\\":\\\"click\\\",\\\"x\\\":0.5,\\\"y\\\":0.5}}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",
            )
        }
    });

    let sb = TempSandbox::new("cli_modes");
    let cfg = sb.write(
        "deskdive.toml",
        &format!(
            r#"
version = 3
[providers.p]
kind = "openai-compat"
endpoint = "{}/v1"
model = "cli-test"
[routing]
topology = "brain_only"
brain = {{ provider = "p" }}
[boundaries]
private_apps = []
blocked_apps = []
blocked_regions = []
[ui]
hud_style = "pill"
hud_anchor = "top-right"
hud_scale = 1.0
"#,
            server.base_url()
        ),
    );
    let log_dir = sb.path("logs");
    fs::create_dir_all(&log_dir).expect("create logs dir");
    let log_arg = log_dir.join("cli.jsonl");
    let obs_path = sb.write("obs.json", &sample_observation_json("null", false));

    // 1. `run` with global flags -> `dispatch_input`
    let mut cmd_run = sb.command();
    cmd_run
        .arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("--locale")
        .arg("zh-CN")
        .arg("--hud")
        .arg("--hud-anchor")
        .arg("bottom-left")
        .arg("--hud-style")
        .arg("compact")
        .arg("--hud-monitor")
        .arg("HDMI-1")
        .arg("--hud-scale")
        .arg("1.5")
        .arg("--hud-top-offset")
        .arg("24")
        .arg("--skin")
        .arg("obsidian")
        .arg("--session")
        .arg("x11")
        .arg("--log")
        .arg("deskdive::telemetry=info")
        .arg("--log-format")
        .arg("jsonl")
        .arg("--log-file")
        .arg(&log_arg)
        .arg("run")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--max-turns")
        .arg("2")
        .arg("Run click");
    let out_run = run_cmd(cmd_run);
    assert!(
        out_run.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&out_run.stderr)
    );
    let rep_run =
        JsonVal::parse(&String::from_utf8_lossy(&out_run.stdout)).expect("valid run JSON");
    assert_eq!(rep_run.get("mode").and_then(JsonVal::as_str), Some("run"));
    assert_eq!(
        rep_run.get("locale").and_then(JsonVal::as_str),
        Some("zh-CN")
    );
    assert_eq!(
        rep_run.get("native_wayland").and_then(JsonVal::as_bool),
        Some(false)
    );
    let hud = rep_run.get("hud").expect("hud object");
    assert_eq!(hud.get("enabled").and_then(JsonVal::as_bool), Some(true));
    assert_eq!(
        hud.get("anchor").and_then(JsonVal::as_str),
        Some("bottom-left")
    );
    assert_eq!(hud.get("style").and_then(JsonVal::as_str), Some("compact"));
    assert_eq!(hud.get("monitor").and_then(JsonVal::as_str), Some("HDMI-1"));
    assert_eq!(hud.get("scale").and_then(JsonVal::as_f64), Some(1.5));
    assert_eq!(hud.get("top_offset").and_then(JsonVal::as_f64), Some(24.0));
    assert_eq!(hud.get("skin").and_then(JsonVal::as_str), Some("obsidian"));
    assert_eq!(
        rep_run
            .get("effects")
            .and_then(JsonVal::as_array)
            .and_then(|a| a.first())
            .and_then(|e| e.get("kind"))
            .and_then(JsonVal::as_str),
        Some("dispatch_input")
    );

    // 2. `plan` -> `preview_action` (zero synthetic input)
    let mut cmd_plan = sb.command();
    cmd_plan
        .arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("--forget-session")
        .arg("plan")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--task")
        .arg("Plan click");
    let out_plan = run_cmd(cmd_plan);
    assert!(out_plan.status.success());
    let rep_plan =
        JsonVal::parse(&String::from_utf8_lossy(&out_plan.stdout)).expect("valid plan JSON");
    assert_eq!(rep_plan.get("mode").and_then(JsonVal::as_str), Some("plan"));
    assert_eq!(
        rep_plan
            .get("effects")
            .and_then(JsonVal::as_array)
            .and_then(|a| a.first())
            .and_then(|e| e.get("kind"))
            .and_then(JsonVal::as_str),
        Some("preview_action")
    );

    // 3. `guide` -> `render_overlay`
    let mut cmd_guide = sb.command();
    cmd_guide
        .arg("--config")
        .arg(&cfg)
        .arg("--json")
        .arg("guide")
        .arg("--observation-json")
        .arg(&obs_path)
        .arg("--task")
        .arg("Guide circle");
    let out_guide = run_cmd(cmd_guide);
    assert!(out_guide.status.success());
    let rep_guide =
        JsonVal::parse(&String::from_utf8_lossy(&out_guide.stdout)).expect("valid guide JSON");
    assert_eq!(
        rep_guide.get("mode").and_then(JsonVal::as_str),
        Some("guide")
    );
    assert_eq!(
        rep_guide
            .get("effects")
            .and_then(JsonVal::as_array)
            .and_then(|a| a.first())
            .and_then(|e| e.get("kind"))
            .and_then(JsonVal::as_str),
        Some("render_overlay")
    );

    // Verify all 4 opt-in tracing::enabled! telemetry events appeared in `--log-file`
    let rolled = find_rolling_log_file(&log_dir, "cli.jsonl").expect("cli.jsonl log file");
    let log_raw = fs::read_to_string(rolled).expect("read cli.jsonl");
    for ev_name in ["SessionHeader", "Observation", "ModelActivity", "Effect"] {
        assert!(
            log_raw.contains(ev_name),
            "missing `{ev_name}` telemetry event in jsonl log"
        );
    }
}
