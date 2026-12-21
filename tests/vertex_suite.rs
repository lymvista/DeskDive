//! Integration tests for Google Cloud Vertex AI (vertex-live and vertex-http):
//! config/catalog resolution, RS256 JWT OAuth2 token exchange, Bearer auth on
//! WebSocket and REST requests, and Vertex model resource formatting.
use std::{
    fs,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use deskdive::{
    config::{AppConfig, CredentialsStore, EnvFileStore, ProviderConfig, SecretValue},
    models::{
        BrainEvent, BrainInput, CapabilityRole, Catalog, CredentialRef, Ctx, EnginePresetId,
        WireProtocol, brain, routing::authenticate_realtime,
    },
};
use futures::{SinkExt, StreamExt, channel::mpsc::unbounded};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::{Instant, timeout},
};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{ErrorResponse, Request, Response},
    },
};

fn test_pkcs8_pem() -> String {
    let der = include_bytes!("fixtures/tls/vertex-test-rsa-key.der");
    let b64 = STANDARD.encode(der);
    let mut pem = String::from("-----BEGIN PRIVATE KEY-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(chunk).unwrap());
        pem.push('\n');
    }
    pem.push_str("-----END PRIVATE KEY-----\n");
    pem
}

fn write_test_sa(dir: &std::path::Path, token_uri: &str, project_id: &str) -> std::path::PathBuf {
    let path = dir.join("service-account.json");
    let content = json!({
        "type": "service_account",
        "project_id": project_id,
        "private_key_id": "test-kid-1",
        "private_key": test_pkcs8_pem(),
        "client_email": format!("deskdive-ci@{project_id}.iam.gserviceaccount.com"),
        "token_uri": token_uri
    });
    fs::write(&path, content.to_string()).unwrap();
    path
}

fn test_ctx(session_id: &str) -> Ctx {
    Ctx {
        budget: None,
        execution_mode: Default::default(),
        command_origin: None,
        memory: Default::default(),
        session_id: session_id.into(),
        generation_id: 1,
        deadline: Instant::now() + Duration::from_secs(10),
        cancellation_token: Default::default(),
    }
}

async fn spawn_mock_oauth(token: &'static str, expected_hits: usize) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);

    tokio::spawn(async move {
        for _ in 0..expected_hits {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let mut buf = vec![0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(
                req.contains("POST /token HTTP/1.1"),
                "unexpected req: {req}"
            );
            assert!(
                req.contains("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer"),
                "missing jwt-bearer grant_type"
            );
            assert!(req.contains("assertion="), "missing JWT assertion");
            let body = json!({
                "access_token": token,
                "expires_in": 3600,
                "token_type": "Bearer"
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
        }
    });

    (format!("http://{addr}/token"), hits)
}

#[test]
fn config_and_catalog_resolve_vertex_live_and_http() {
    let toml = r#"
version = 1

[routing]
speech = "passthrough"
brain = "v_live"
motor = "direct"
verify = "v_http"

[providers.v_live]
kind = "vertex-live"
location = "europe-west4"
project_id = "demo-proj-1"
model = "gemini-live-2.5-flash-native-audio"

[providers.v_http]
kind = "vertex-http"
location = "global"
model = "gemini-2.5-flash"
"#;

    let app = AppConfig::from_toml_str(toml).expect("valid Vertex v1 config");
    app.validate().expect("Vertex config passes validation");

    let catalog = Catalog::builtin();

    let live_provider = &app.providers["v_live"];
    let live_route = catalog
        .resolve_provider("v_live", live_provider, CapabilityRole::Brain)
        .unwrap();
    assert_eq!(live_route.engine, EnginePresetId::Vertex);
    assert_eq!(live_route.protocol, WireProtocol::VertexLive);
    assert_eq!(
        live_route.endpoint.0,
        "wss://europe-west4-aiplatform.googleapis.com"
    );
    assert_eq!(
        live_route.credential,
        CredentialRef::EnvVar("GOOGLE_APPLICATION_CREDENTIALS".into())
    );
    assert!(live_route.capabilities.speech_input);
    assert!(live_route.capabilities.duplex_audio);
    assert!(catalog.supports_role(live_provider, CapabilityRole::Speech));
    assert!(!catalog.supports_role(live_provider, CapabilityRole::Verify));

    let live_profile = live_provider.profile();
    assert_eq!(live_profile.adapter, "vertex-live");
    assert_eq!(
        live_profile.model.as_deref(),
        Some(
            "projects/demo-proj-1/locations/europe-west4/publishers/google/models/gemini-live-2.5-flash-native-audio"
        )
    );
    assert_eq!(
        live_profile.probe_url().unwrap().as_str(),
        "wss://europe-west4-aiplatform.googleapis.com/ws/google.cloud.aiplatform.v1beta1.LlmBidiService/BidiGenerateContent"
    );

    let http_provider = &app.providers["v_http"];
    let http_route = catalog
        .resolve_provider("v_http", http_provider, CapabilityRole::Verify)
        .unwrap();
    assert_eq!(http_route.engine, EnginePresetId::Vertex);
    assert_eq!(http_route.protocol, WireProtocol::VertexHttp);
    assert_eq!(http_route.endpoint.0, "https://aiplatform.googleapis.com");
    assert_eq!(
        http_route.credential,
        CredentialRef::EnvVar("GOOGLE_APPLICATION_CREDENTIALS".into())
    );
    assert!(http_route.capabilities.decision_vision);
    assert!(!catalog.supports_role(http_provider, CapabilityRole::Speech));

    // Reject missing model.
    let mut missing_model = live_provider.clone();
    missing_model.model = None;
    assert!(
        catalog
            .resolve_provider("v_live", &missing_model, CapabilityRole::Brain)
            .is_err()
    );

    // Reject invalid location and invalid project_id via AppConfig::validate.
    let mut bad_loc_app = app.clone();
    bad_loc_app.providers.get_mut("v_live").unwrap().location = Some("INVALID_LOC!".into());
    assert!(bad_loc_app.validate().is_err());

    let mut bad_proj_app = app.clone();
    bad_proj_app.providers.get_mut("v_live").unwrap().project_id = Some("../escape".into());
    assert!(bad_proj_app.validate().is_err());
}

#[tokio::test]
async fn vertex_live_end_to_end_oauth2_bearer_and_setup_complete() {
    let dir = tempfile::tempdir().unwrap();
    let (token_uri, oauth_hits) = spawn_mock_oauth("vertex-live-tok", 2).await;
    let sa_path = write_test_sa(dir.path(), &token_uri, "demo-project-123");

    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_addr = ws_listener.local_addr().unwrap();

    type CapturedAuth = (String, Option<String>, Option<String>);
    let captured_auth: Arc<Mutex<Vec<CapturedAuth>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_models: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let auth_log = Arc::clone(&captured_auth);
    let model_log = Arc::clone(&captured_models);

    let ws_server = tokio::spawn(async move {
        // Connection 1: authenticate_realtime handshake; Connection 2: Brain live session.
        for conn_idx in 0..2 {
            let (stream, _) = timeout(Duration::from_secs(5), ws_listener.accept())
                .await
                .unwrap()
                .unwrap();
            let auth_log_conn = Arc::clone(&auth_log);
            let mut socket = accept_hdr_async(
                stream,
                move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
                    let path = req.uri().path().to_owned();
                    let auth = req
                        .headers()
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    let goog_key = req
                        .headers()
                        .get("x-goog-api-key")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    auth_log_conn.lock().unwrap().push((path, auth, goog_key));
                    Ok(resp)
                },
            )
            .await
            .unwrap();

            let msg = timeout(Duration::from_secs(5), socket.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let setup: Value = serde_json::from_slice(&msg.into_data()).unwrap();
            let model = setup["setup"]["model"].as_str().unwrap().to_owned();
            model_log.lock().unwrap().push(model);

            socket
                .send(Message::text(json!({"setupComplete":{}}).to_string()))
                .await
                .unwrap();

            if conn_idx == 1 {
                // Wait for user turn and answer with text + turnComplete.
                let turn = timeout(Duration::from_secs(5), socket.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                let turn_val: Value = serde_json::from_slice(&turn.into_data()).unwrap();
                assert_eq!(turn_val["realtimeInput"]["text"], "ping");
                socket
                    .send(Message::text(
                        json!({
                            "serverContent": {
                                "modelTurn": {
                                    "parts": [{"text": "vertex ok"}]
                                },
                                "turnComplete": true
                            }
                        })
                        .to_string(),
                    ))
                    .await
                    .unwrap();
            }
        }
    });

    // Store SA JSON path in an isolated EnvFileStore (no global env mutation).
    let env_store = EnvFileStore::new(dir.path().join("env"));
    let provider = ProviderConfig {
        kind: "vertex-live".into(),
        location: Some("europe-west4".into()),
        endpoint: Some(format!("ws://{ws_addr}")),
        model: Some("gemini-live-2.5-flash-native-audio".into()),
        credential_name: Some("VERTEX_TEST_SA".into()),
        ..ProviderConfig::default()
    };
    env_store
        .store(
            "VERTEX_TEST_SA",
            &SecretValue::new(sa_path.to_str().unwrap()),
        )
        .unwrap();

    // 1) authenticate_realtime verifies OAuth2 + Vertex WS upgrade + setupComplete.
    assert!(authenticate_realtime(&provider, &env_store).await);

    // 2) Full Brain session through brain::build("vertex-live").
    let profile = provider.profile();
    let live_brain = brain::build(&profile, Some(sa_path.to_str().unwrap())).unwrap();
    let (input_tx, input_rx) = unbounded();
    let mut events = live_brain.open(test_ctx("vertex-live-test"), input_rx.boxed());
    input_tx
        .unbounded_send(BrainInput::Text("ping".into()))
        .unwrap();

    let mut received_text = String::new();
    while let Some(ev) = timeout(Duration::from_secs(5), events.next())
        .await
        .unwrap()
    {
        match ev.unwrap() {
            BrainEvent::TextDelta(t) => received_text.push_str(&t),
            BrainEvent::Finished => break,
            _ => {}
        }
    }
    drop(input_tx);
    assert_eq!(received_text, "vertex ok");

    ws_server.await.unwrap();
    assert_eq!(oauth_hits.load(Ordering::SeqCst), 2);

    let auths = captured_auth.lock().unwrap();
    assert_eq!(auths.len(), 2);
    for (path, auth, goog_key) in auths.iter() {
        assert_eq!(
            path,
            "/ws/google.cloud.aiplatform.v1beta1.LlmBidiService/BidiGenerateContent"
        );
        assert_eq!(auth.as_deref(), Some("Bearer vertex-live-tok"));
        assert!(goog_key.is_none(), "Vertex must not send x-goog-api-key");
    }

    let models = captured_models.lock().unwrap();
    assert_eq!(models.len(), 2);
    for m in models.iter() {
        assert_eq!(
            m,
            "projects/demo-project-123/locations/europe-west4/publishers/google/models/gemini-live-2.5-flash-native-audio"
        );
    }
}

#[tokio::test]
async fn vertex_http_end_to_end_oauth2_bearer_and_generate_content() {
    let dir = tempfile::tempdir().unwrap();
    let (token_uri, oauth_hits) = spawn_mock_oauth("vertex-http-tok", 1).await;
    let sa_path = write_test_sa(dir.path(), &token_uri, "demo-project-123");

    let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = http_listener.local_addr().unwrap();

    let http_server = tokio::spawn(async move {
        let (mut stream, _) = timeout(Duration::from_secs(5), http_listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let header_end = loop {
            let n = stream.read(&mut buf).await.unwrap();
            assert!(n > 0, "unexpected EOF reading HTTP headers");
            raw.extend_from_slice(&buf[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let headers_str = String::from_utf8_lossy(&raw[..header_end]).into_owned();
        let content_len = headers_str
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while raw.len() < header_end + content_len {
            let n = stream.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
        }
        let req = headers_str;
        assert!(
            req.starts_with(
                "POST /v1beta1/projects/demo-project-123/locations/us-central1/publishers/google/models/gemini-2.5-flash:generateContent HTTP/1.1"
            ),
            "unexpected HTTP request line: {req}"
        );
        let lower = req.to_ascii_lowercase();
        assert!(
            lower.contains("authorization: bearer vertex-http-tok\r\n"),
            "missing Bearer auth header: {req}"
        );
        assert!(
            !lower.contains("x-goog-api-key:"),
            "Vertex HTTP must not send x-goog-api-key"
        );

        let body = json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{"text": "vertex http ok"}]
                },
                "finishReason": "STOP"
            }]
        })
        .to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(resp.as_bytes()).await.unwrap();
        stream.shutdown().await.unwrap();
    });

    let provider = ProviderConfig {
        kind: "vertex-http".into(),
        location: Some("us-central1".into()),
        endpoint: Some(format!("http://{http_addr}")),
        model: Some("gemini-2.5-flash".into()),
        ..ProviderConfig::default()
    };
    let profile = provider.profile();
    let http_brain = brain::build(&profile, Some(sa_path.to_str().unwrap())).unwrap();

    let (input_tx, input_rx) = unbounded();
    let mut events = http_brain.open(test_ctx("vertex-http-test"), input_rx.boxed());
    input_tx
        .unbounded_send(BrainInput::Text("hello".into()))
        .unwrap();

    let mut received = String::new();
    while let Some(ev) = timeout(Duration::from_secs(5), events.next())
        .await
        .unwrap()
    {
        match ev.unwrap() {
            BrainEvent::TextDelta(t) => received.push_str(&t),
            BrainEvent::Finished => break,
            _ => {}
        }
    }
    drop(input_tx);
    assert_eq!(received, "vertex http ok");
    http_server.await.unwrap();
    assert_eq!(oauth_hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
#[ignore = "requires live GOOGLE_APPLICATION_CREDENTIALS for Google Cloud Vertex AI"]
async fn live_vertex_smoke() {
    let sa_path = std::env::var("GOOGLE_APPLICATION_CREDENTIALS")
        .expect("set GOOGLE_APPLICATION_CREDENTIALS to a service account JSON path");
    let location =
        std::env::var("VERTEX_LIVE_SMOKE_LOCATION").unwrap_or_else(|_| "us-central1".into());
    let model = std::env::var("VERTEX_LIVE_SMOKE_MODEL")
        .unwrap_or_else(|_| "gemini-live-2.5-flash-native-audio".into());

    let dir = tempfile::tempdir().unwrap();
    let env_store = EnvFileStore::new(dir.path().join("env"));
    env_store
        .store("VERTEX_SMOKE_SA", &SecretValue::new(&sa_path))
        .unwrap();

    let provider = ProviderConfig {
        kind: "vertex-live".into(),
        location: Some(location),
        model: Some(model),
        credential_name: Some("VERTEX_SMOKE_SA".into()),
        ..ProviderConfig::default()
    };
    assert!(
        authenticate_realtime(&provider, &env_store).await,
        "Vertex AI Live OAuth2 + WebSocket setupComplete handshake failed"
    );

    // Also verify full DeskDive Live Brain setup (system instruction, tools, transcription) + 1 turn.
    let profile = provider.profile();
    let live_brain = brain::build(&profile, Some(&sa_path)).unwrap();
    let (input_tx, input_rx) = unbounded();
    let mut events = live_brain.open(
        Ctx {
            deadline: Instant::now() + Duration::from_secs(20),
            ..test_ctx("vertex-live-smoke")
        },
        input_rx.boxed(),
    );
    input_tx
        .unbounded_send(BrainInput::Text("Reply with the single word OK.".into()))
        .unwrap();

    let mut saw_output = false;
    let mut saw_finished = false;
    while let Some(ev) = timeout(Duration::from_secs(20), events.next())
        .await
        .expect("timed out waiting for Vertex AI Live response")
    {
        match ev.expect("Vertex AI Live session returned error") {
            BrainEvent::TextDelta(t) if !t.is_empty() => saw_output = true,
            BrainEvent::Audio(pcm) if !pcm.is_empty() => saw_output = true,
            BrainEvent::Finished => {
                saw_finished = true;
                break;
            }
            _ => {}
        }
    }
    drop(input_tx);
    assert!(
        saw_output,
        "expected audio or text response from Vertex AI Live"
    );
    assert!(saw_finished, "expected Finished event from Vertex AI Live");
}
