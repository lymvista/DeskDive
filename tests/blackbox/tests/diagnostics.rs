pub mod common;

use common::*;
use std::fs;

#[test]
fn zero_providers_distinguish_plain_doctor_from_an_auth_check() {
    let sb = TempSandbox::new("no-auth");
    let caveat = "no providers configured; zero credential probes executed";
    for auth in [false, true] {
        let mut cmd = sb.command();
        cmd.args(["--json", "doctor"]);
        if auth {
            cmd.arg("--auth");
        }
        let doc = report(&mut cmd, i32::from(auth));
        assert_eq!(doc["config"]["ok"], Json::Bool(true));
        assert_eq!(doc["configured_providers"].uint(), 0);
        assert_eq!(doc["auth_checked"], Json::Bool(auth));
        assert_eq!(doc["credentials_ok"], Json::Bool(!auth));
        assert_eq!(doc["auth_probes"], json("[]"));
        assert_eq!(
            doc.get("auth_caveat").map(Json::text),
            auth.then_some(caveat)
        );
    }
    let out = output(sb.command().args(["doctor", "--auth"]), 1);
    assert!(text(&out.stdout).contains(&format!("auth_caveat: {caveat}")));
}

#[test]
fn auth_checks_send_provider_headers_and_report_actual_http_status() {
    const KEY: &str = "probe-credential-0123";
    for (kind, header, target) in [
        ("openai-compat", "authorization", "/v1/models"),
        ("openai-responses", "authorization", "/v1/models"),
        ("anthropic", "x-api-key", "/v1/models"),
        ("gemini", "x-goog-api-key", "/models"),
    ] {
        let server = FakeHttpServer::start(move |i, req| {
            assert_eq!(req.method, "GET");
            assert_eq!(req.target, target);
            let expected = if header == "authorization" {
                format!("Bearer {KEY}")
            } else {
                KEY.into()
            };
            assert_eq!(req.headers[header], expected);
            ([401, 200][i], r#"{"data":[]}"#.into())
        });
        let sb = TempSandbox::new("probe");
        let cfg = sb.write(
            "cfg.toml",
            &config(kind, &server.url(), "api_key_env = \"TEST_KEY\"", "brain"),
        );
        for (ok, status) in [(false, 401), (true, 200)] {
            let out = output(
                sb.command()
                    .env("TEST_KEY", KEY)
                    .arg("--config")
                    .arg(&cfg)
                    .args(["--json", "doctor", "--auth"]),
                i32::from(!ok),
            );
            for bytes in [&out.stdout, &out.stderr] {
                assert!(!text(bytes).contains(KEY));
            }
            let doc = json(str_out(&out.stdout));
            assert_eq!(doc["configured_providers"].uint(), 1);
            assert!(doc.get("auth_caveat").is_none());
            assert_eq!(doc["auth_checked"], Json::Bool(true));
            assert_eq!(doc["credentials_ok"], Json::Bool(ok));
            let probes = doc["auth_probes"].array();
            assert_eq!(probes.len(), 1);
            assert_eq!(probes[0]["name"].text(), "p");
            assert_eq!(probes[0]["ok"], Json::Bool(ok));
            assert_eq!(probes[0]["status_code"].uint(), status);
        }
        let missing = report(
            sb.command()
                .arg("--config")
                .arg(cfg)
                .args(["--json", "doctor", "--auth"]),
            1,
        );
        assert_eq!(missing["config"]["ok"], Json::Bool(false));
        assert_eq!(missing["credentials_ok"], Json::Bool(false));
    }
}

#[test]
fn headless_self_check_fails_capture_even_after_release() {
    let sb = TempSandbox::new("check");
    let out = output(
        sb.command().args([
            "--json",
            "--hud-monitor",
            "__deskdive_missing_monitor__",
            "self-check",
        ]),
        1,
    );
    let doc = json(str_out(&out.stdout));
    assert_eq!(doc["capture_ok"], Json::Bool(false));
    assert_eq!(doc["overlay_ok"], Json::Bool(true));
    assert_eq!(doc["release_ok"], Json::Bool(true));
    assert_eq!(doc["held_after"].uint(), 0);
    assert!(
        text(&out.stderr)
            .contains("self-check failed capture, overlay, or emergency_release verification")
    );
}

#[test]
fn stop_without_an_ipc_owner_reports_failure() {
    let sb = TempSandbox::new("no-ipc");
    for sub in ["stop", "resume"] {
        let out = output(sb.command().args(["--json", sub]), 1);
        assert!(out.stderr.is_empty(), "{sub}: {:?}", out.stderr);
        let txt = str_out(&out.stdout);
        assert!(!txt.contains("error: no active IPC listener"), "{txt}");
        let doc = json(txt);
        assert_eq!(doc["ok"], Json::Bool(false));
        assert_eq!(doc["ipc_connected"], Json::Bool(false));
        assert_eq!(doc["error"].text(), "no_active_owner");
        assert!(!doc["detail"].text().is_empty());
        assert!(doc.get("held_after").is_none());
    }
    let out = output(sb.command().arg("stop"), 1);
    assert!(text(&out.stdout).starts_with("no active IPC listener ("));
}

#[test]
fn record_requires_system_ffmpeg_and_encodes_the_imported_jpeg() {
    let sb = TempSandbox::new("record");
    let args: Vec<_> =
        "--json record --observation-json obs.json --duration-secs 1 --fps 2 -o out.mp4"
            .split(' ')
            .collect();
    let missing = output(
        sb.command().env("PATH", sb.path("empty-bin")).args(&args),
        1,
    );
    assert!(text(&missing.stderr).contains("ffmpeg"));
    let file = sb.path("out.mp4");
    let stale = sb.path("out.deskdive-rec.999999.0.tmp");
    fs::write(&stale, b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00").unwrap();
    let keep = sb.write("out.deskdive-rec.999999.1.tmp", "user-data");
    assert!(!file.exists());
    let result = report(sb.command().args(&args), 0);
    assert!(!stale.exists() && keep.exists());
    assert_eq!(result["frames_written"].uint(), 2);
    let bytes = fs::read(file).unwrap();
    assert_eq!(result["file_bytes"].uint(), bytes.len() as u64);
    assert_eq!(&bytes[4..8], b"ftyp");
    assert!(bytes.windows(4).any(|w| w == b"avc1"));
}

#[test]
fn doctor_skips_probes_until_requested_and_reports_every_provider_after_a_failure() {
    let sb = TempSandbox::new("many-providers");
    let server = FakeHttpServer::start(|index, req| {
        let (target, code) = [("/v1/models", 401), ("/models", 200)][index];
        assert_eq!(req.target, target);
        (code, r#"{"data":[]}"#.into())
    });
    let mut cfg = config("openai-compat", &server.url(), "", "brain");
    cfg.push_str(&format!(
        "\n[providers.second]\nkind=\"gemini\"\nendpoint=\"{}\"\nmodel=\"m\"\n",
        server.url()
    ));
    let mut cmd = sb.command();
    cmd.arg("--config")
        .arg(sb.write("many.toml", &cfg))
        .args(["--json", "doctor"]);
    let plain = report(&mut cmd, 0);
    assert_eq!(plain["configured_providers"].uint(), 2);
    assert_eq!(plain["auth_probes"], json("[]"));
    let auth = report(cmd.arg("--auth"), 1);
    assert_eq!(auth["configured_providers"].uint(), 2);
    assert_eq!(auth["credentials_ok"], Json::Bool(false));
    assert!(auth.get("auth_caveat").is_none());
    assert_eq!(auth["auth_probes"].array().len(), 2);
    let probes = auth["auth_probes"].array();
    assert_eq!(probes[0]["ok"], Json::Bool(false));
    assert_eq!(probes[1]["ok"], Json::Bool(true));
}

#[test]
fn auth_failures_remove_both_secrets_but_preserve_diagnostics_and_timing() {
    const KEY: &str = "sk-canary-secret-99887766";
    const HEADER: &str = "tok-canary-hdr-55443322";
    const ID: &str = "550e8400-e29b-41d4-a716-446655440000";
    let server = FakeHttpServer::start(|i, req| {
        assert_eq!(req.headers["authorization"], format!("Bearer {KEY}"));
        assert_eq!(req.headers["x-custom-auth"], HEADER);
        assert_eq!(
            req.target,
            ["/v1/models", "/v1/chat/completions", "/v1/chat/completions"][i]
        );
        if i == 1 {
            return (
                200,
                tool_turn(0, r#"{"action":{"kind":"click","x":0.3,"y":0.2}}"#, ""),
            );
        }
        (
            401,
            format!(
                r#"{{"error":"denied on {} {KEY} {HEADER}","request_id":"{ID}"}}"#,
                req.target
            ),
        )
    });
    let sb = TempSandbox::new("canary");
    let opt =
        format!("api_key_env = \"TEST_KEY\"\nheaders = {{ \"X-Custom-Auth\" = \"{HEADER}\" }}");
    let cfg = config("openai-compat", &server.url(), &opt, "brain");
    let mut run = sb.run(&cfg);
    let probe = output(
        sb.command()
            .env("TEST_KEY", KEY)
            .args(["--config", "cfg.toml", "--json", "doctor", "--auth"]),
        1,
    );
    let out = output(run.env("TEST_KEY", KEY).args(LOG), 1);
    let log = rolled_log(&sb);
    for bytes in [
        &probe.stdout[..],
        &probe.stderr,
        &out.stdout,
        &out.stderr,
        log.as_bytes(),
    ] {
        let s = str_out(bytes);
        assert!(!s.contains(KEY) && !s.contains(HEADER));
    }
    let p = json(str_out(&probe.stdout));
    assert_eq!(p["auth_probes"].array()[0]["status_code"].uint(), 401);
    let err = str_out(&out.stderr);
    for field in ["401", ID, r#""error":"#, "denied on /v1/chat/completions"] {
        assert!(err.contains(field), "{err}");
    }
    assert_eq!(err.matches("[REDACTED]").count(), 2);
    assert!(log.lines().map(json).any(|e| {
        e["fields"]
            .get("duration_ms")
            .and_then(|d| d.text().strip_prefix("Some("))
            .and_then(|s| s.strip_suffix(')'))
            .and_then(|s| s.parse::<u64>().ok())
            .is_some()
    }));
}

#[test]
fn versioned_base_url_gets_no_second_version() {
    for (base, root) in [
        // Already versioned: Z.ai, Volcengine Ark, Gemini and DeepInfra in OpenAI mode.
        ("/api/paas/v4", "/api/paas/v4"),
        ("/api/v3/", "/api/v3"),
        ("/v1beta/openai/", "/v1beta/openai"),
        ("/v1/openai", "/v1/openai"),
        ("/api/paas/v4/chat/completions", "/api/paas/v4"),
        ("/openai/v1", "/openai/v1"),
        // No version: `/v1` is still added.
        ("", "/v1"),
        ("/openai", "/openai/v1"),
        ("/proxy/vllm", "/proxy/vllm/v1"),
    ] {
        let server = FakeHttpServer::start(move |i, req| {
            let (path, reply) = [
                ("/models", r#"{"data":[]}"#),
                (
                    "/chat/completions",
                    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                ),
            ][i];
            assert_eq!(req.target, format!("{root}{path}"), "endpoint {base:?}");
            (200, reply.into())
        });
        let sb = TempSandbox::new("versioned");
        let endpoint = format!("{}{base}", server.url());
        let mut run = sb.run(&config("openai-compat", &endpoint, "", "brain"));
        let args = ["--config", "cfg.toml", "--json", "doctor", "--auth"];
        output(sb.command().args(args), 0);
        output(&mut run, 0);
    }
}
