//! Google Cloud Vertex AI authentication (Service Account RS256 JWT -> OAuth2)
//! and Gemini Live / REST endpoint builders.
use std::{
    fmt, fs,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use ring::{
    rand::SystemRandom,
    signature::{RSA_PKCS1_SHA256, RsaKeyPair},
};
use serde::Deserialize;
use serde_json::json;
use tokio::{sync::Mutex, time::Instant};
use url::Url;

use super::{
    ModelError, MotorMode, ProfileConfig, gemini_http, gemini_live, media, transport::Transport,
};
use crate::{
    config::{ProviderConfig, SecretValue},
    models::{catalog::is_local_host, exchange::interactive::Live},
};

pub(crate) const DEFAULT_LOCATION: &str = "us-central1";
const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
const OAUTH_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const JWT_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
const LIVE_API_PATH: &str =
    "/ws/google.cloud.aiplatform.v1beta1.LlmBidiService/BidiGenerateContent";
const MAX_SA_JSON_BYTES: u64 = 256 * 1024;
const TOKEN_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const JWT_LIFETIME_SECS: u64 = 3600;

pub(crate) fn valid_location(location: &str) -> bool {
    let bytes = location.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(crate) fn valid_project_id(project_id: &str) -> bool {
    let bytes = project_id.as_bytes();
    (1..=128).contains(&bytes.len())
        && !project_id.contains("..")
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b':'))
}

pub(crate) fn host_for_location(location: &str) -> Result<String, ModelError> {
    if !valid_location(location) {
        return Err(ModelError::Config(
            "Invalid Vertex AI location (expected e.g. 'us-central1' or 'global')".into(),
        ));
    }
    if location == "global" {
        Ok("aiplatform.googleapis.com".into())
    } else {
        Ok(format!("{location}-aiplatform.googleapis.com"))
    }
}

pub(crate) fn default_endpoint(
    provider: &ProviderConfig,
    live: bool,
) -> Result<String, ModelError> {
    if let Some(endpoint) = &provider.endpoint {
        return Ok(endpoint.clone());
    }
    let location = provider.location.as_deref().unwrap_or(DEFAULT_LOCATION);
    let host = host_for_location(location)?;
    let scheme = if live { "wss" } else { "https" };
    Ok(format!("{scheme}://{host}"))
}

pub(crate) fn live_endpoint(base: &str) -> Result<Url, ModelError> {
    let mut url = super::transport::parse_endpoint(base)?;
    if !matches!(url.scheme(), "ws" | "wss") {
        return Err(ModelError::Config(
            "Vertex AI Live endpoint must use ws:// or wss://".into(),
        ));
    }
    let path = url.path().trim_end_matches('/');
    let prefix = path.strip_suffix(LIVE_API_PATH).unwrap_or(path);
    url.set_path(&format!("{prefix}{LIVE_API_PATH}"));
    Ok(url)
}

pub(crate) fn location_from_endpoint(endpoint: &str) -> String {
    let Ok(url) = Url::parse(endpoint) else {
        return DEFAULT_LOCATION.to_owned();
    };
    let Some(host) = url.host_str() else {
        return DEFAULT_LOCATION.to_owned();
    };
    if host.eq_ignore_ascii_case("aiplatform.googleapis.com") {
        return "global".to_owned();
    }
    let suffix = "-aiplatform.googleapis.com";
    if host.len() > suffix.len() && host[host.len() - suffix.len()..].eq_ignore_ascii_case(suffix) {
        let loc = host[..host.len() - suffix.len()].to_ascii_lowercase();
        if valid_location(&loc) {
            return loc;
        }
    }
    DEFAULT_LOCATION.to_owned()
}

/// Build the Vertex AI model resource name:
/// `projects/{project_id}/locations/{location}/publishers/google/models/{model}`.
pub(crate) fn model_resource(
    model: &str,
    project_id: Option<&str>,
    location: &str,
) -> Result<String, ModelError> {
    let model = model.trim();
    if model.is_empty()
        || model.contains("..")
        || model
            .bytes()
            .any(|b| b.is_ascii_control() || matches!(b, b'?' | b'#' | b'\\' | b' '))
    {
        return Err(ModelError::Config("Invalid Vertex AI model name".into()));
    }
    if model.starts_with("projects/") {
        return Ok(model.to_owned());
    }
    let project = project_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ModelError::Config(
                "Vertex AI requires project_id in provider config or service account JSON".into(),
            )
        })?;
    if !valid_project_id(project) {
        return Err(ModelError::Config("Invalid Vertex AI project_id".into()));
    }
    if let Some(rest) = model.strip_prefix("locations/") {
        if rest.is_empty() {
            return Err(ModelError::Config("Invalid Vertex AI model name".into()));
        }
        return Ok(format!("projects/{project}/locations/{rest}"));
    }
    if !valid_location(location) {
        return Err(ModelError::Config("Invalid Vertex AI location".into()));
    }
    let short = model.strip_prefix("models/").unwrap_or(model);
    if short.is_empty() || short.contains('/') {
        return Err(ModelError::Config("Invalid Vertex AI model name".into()));
    }
    Ok(format!(
        "projects/{project}/locations/{location}/publishers/google/models/{short}"
    ))
}

/// Project `ProviderConfig` (`project_id`, `location`, `model`) into the string
/// carried by `ProfileConfig.model` so explicit overrides survive projection even
/// when a custom proxy endpoint is configured.
pub(crate) fn profile_model(provider: &ProviderConfig) -> Option<String> {
    let model = provider
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    if model.starts_with("projects/") {
        return Some(model.to_owned());
    }
    let location = provider.location.as_deref().map(str::trim);
    if let Some(project) = provider
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let loc = location.unwrap_or(DEFAULT_LOCATION);
        return model_resource(model, Some(project), loc)
            .ok()
            .or_else(|| Some(model.to_owned()));
    }
    if let Some(loc) = location.filter(|s| !s.is_empty()) {
        if model.starts_with("locations/") {
            return Some(model.to_owned());
        }
        let short = model.strip_prefix("models/").unwrap_or(model);
        if !short.is_empty() && !short.contains('/') && valid_location(loc) {
            return Some(format!("locations/{loc}/publishers/google/models/{short}"));
        }
    }
    Some(model.to_owned())
}

/// Build the Vertex AI REST `generateContent` endpoint URL:
/// `https://{location}-aiplatform.googleapis.com/v1beta1/projects/{project}/locations/{location}/publishers/google/models/{model}:generateContent`.
pub(crate) fn http_endpoint(base: &str, model_resource: &str) -> Result<String, ModelError> {
    let parsed = super::transport::parse_endpoint(base)?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ModelError::Config(
            "Vertex AI HTTP endpoint must use http:// or https://".into(),
        ));
    }
    let base = base.trim_end_matches('/');
    if base.ends_with(":generateContent") {
        return Ok(base.to_owned());
    }
    if !model_resource.starts_with("projects/") {
        return Err(ModelError::Config(
            "Expected a fully qualified Vertex AI model resource".into(),
        ));
    }
    let version = if base.ends_with("/v1beta1") || base.ends_with("/v1") {
        ""
    } else {
        "/v1beta1"
    };
    Ok(format!("{base}{version}/{model_resource}:generateContent"))
}

#[derive(Deserialize)]
struct ServiceAccountJson {
    #[serde(rename = "type")]
    account_type: String,
    project_id: Option<String>,
    private_key_id: Option<String>,
    private_key: String,
    client_email: String,
    token_uri: Option<String>,
}

impl fmt::Debug for ServiceAccountJson {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceAccountJson")
            .field("account_type", &self.account_type)
            .field("credentials", &"[REDACTED]")
            .finish()
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: Option<u64>,
}

struct CachedToken {
    token: SecretValue,
    expires_at: Instant,
}

pub(crate) struct VertexAuth {
    project_id: Option<String>,
    client_email: String,
    private_key_id: Option<String>,
    token_uri: Url,
    key_pair: RsaKeyPair,
    client: reqwest::Client,
    cache: Mutex<Option<CachedToken>>,
}

impl fmt::Debug for VertexAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VertexAuth")
            .field("token_uri", &self.token_uri.as_str())
            .field("credentials", &"[REDACTED]")
            .finish()
    }
}

fn read_sa_file(path: &Path) -> Result<String, ModelError> {
    let meta = fs::metadata(path).map_err(|e| {
        ModelError::Config(format!(
            "Cannot read Vertex AI service account file ({})",
            e.kind()
        ))
    })?;
    if !meta.is_file() || meta.len() > MAX_SA_JSON_BYTES {
        return Err(ModelError::Config(
            "Invalid Vertex AI service account file".into(),
        ));
    }
    fs::read_to_string(path).map_err(|e| {
        ModelError::Config(format!(
            "Cannot read Vertex AI service account file ({})",
            e.kind()
        ))
    })
}

fn extract_pem_der(pem: &str, begin: &str, end: &str) -> Option<Vec<u8>> {
    let start = pem.find(begin)? + begin.len();
    let rest = &pem[start..];
    let stop = rest.find(end)?;
    let b64: String = rest[..stop]
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    STANDARD.decode(b64).ok()
}

fn decode_rsa_key(pem: &str) -> Result<RsaKeyPair, ModelError> {
    if let Some(der) = extract_pem_der(
        pem,
        "-----BEGIN PRIVATE KEY-----",
        "-----END PRIVATE KEY-----",
    ) {
        return RsaKeyPair::from_pkcs8(&der).map_err(|_| {
            ModelError::Config("Invalid PKCS#8 private key in Vertex AI service account".into())
        });
    }
    if let Some(der) = extract_pem_der(
        pem,
        "-----BEGIN RSA PRIVATE KEY-----",
        "-----END RSA PRIVATE KEY-----",
    ) {
        return RsaKeyPair::from_der(&der).map_err(|_| {
            ModelError::Config("Invalid PKCS#1 private key in Vertex AI service account".into())
        });
    }
    Err(ModelError::Config(
        "Vertex AI service account JSON is missing a valid PEM private_key".into(),
    ))
}

fn parse_token_uri(raw: Option<&str>) -> Result<Url, ModelError> {
    let uri = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TOKEN_URI);
    let url = Url::parse(uri)
        .map_err(|_| ModelError::Config("Invalid Vertex AI service account token_uri".into()))?;
    let allowed_scheme = url.scheme() == "https" || (url.scheme() == "http" && is_local_host(&url));
    if !allowed_scheme
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(ModelError::Config(
            "Vertex AI token_uri must use https:// (or loopback http://)".into(),
        ));
    }
    Ok(url)
}

impl VertexAuth {
    /// Load a Google Cloud Service Account JSON from either an inline JSON
    /// document or a filesystem path (such as `GOOGLE_APPLICATION_CREDENTIALS`).
    pub(crate) fn from_credential(raw: &str) -> Result<Self, ModelError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ModelError::Config(
                "Vertex AI service account credential is empty".into(),
            ));
        }
        let json_text = if trimmed.starts_with('{') {
            trimmed.to_owned()
        } else {
            read_sa_file(Path::new(trimmed))?
        };
        Self::from_json(&json_text)
    }

    pub(crate) fn from_json(json_text: &str) -> Result<Self, ModelError> {
        let sa: ServiceAccountJson = serde_json::from_str(json_text)
            .map_err(|_| ModelError::Config("Invalid Vertex AI service account JSON".into()))?;
        if sa.account_type != "service_account" {
            return Err(ModelError::Config(
                "Vertex AI requires a Google Cloud service account JSON key (type = \"service_account\")"
                    .into(),
            ));
        }
        let client_email = sa.client_email.trim().to_owned();
        if client_email.is_empty() || !client_email.contains('@') {
            return Err(ModelError::Config(
                "Vertex AI service account JSON is missing client_email".into(),
            ));
        }
        let project_id = sa
            .project_id
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty());
        if let Some(ref project) = project_id
            && !valid_project_id(project)
        {
            return Err(ModelError::Config(
                "Invalid project_id in Vertex AI service account JSON".into(),
            ));
        }
        let token_uri = parse_token_uri(sa.token_uri.as_deref())?;
        let key_pair = decode_rsa_key(&sa.private_key)?;
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(TOKEN_REQUEST_TIMEOUT);
        if is_local_host(&token_uri) {
            builder = builder.no_proxy();
        }
        let client = builder
            .build()
            .map_err(|_| ModelError::Transport("Cannot initialize Vertex AI auth client".into()))?;
        Ok(Self {
            project_id,
            client_email,
            private_key_id: sa
                .private_key_id
                .map(|id| id.trim().to_owned())
                .filter(|id| !id.is_empty()),
            token_uri,
            key_pair,
            client,
            cache: Mutex::new(None),
        })
    }

    pub(crate) fn project_id(&self) -> Option<&str> {
        self.project_id.as_deref()
    }

    pub(crate) fn sign_jwt(&self, now_secs: u64) -> Result<String, ModelError> {
        let mut header = json!({
            "alg": "RS256",
            "typ": "JWT",
        });
        if let Some(kid) = &self.private_key_id {
            header["kid"] = json!(kid);
        }
        let claims = json!({
            "iss": self.client_email,
            "sub": self.client_email,
            "scope": OAUTH_SCOPE,
            "aud": self.token_uri.as_str(),
            "iat": now_secs,
            "exp": now_secs.saturating_add(JWT_LIFETIME_SECS),
        });
        let header_bytes = serde_json::to_vec(&header)
            .map_err(|_| ModelError::Config("Cannot encode JWT header".into()))?;
        let claims_bytes = serde_json::to_vec(&claims)
            .map_err(|_| ModelError::Config("Cannot encode JWT claims".into()))?;
        let signing_input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header_bytes),
            URL_SAFE_NO_PAD.encode(claims_bytes)
        );
        let rng = SystemRandom::new();
        let mut signature = vec![0u8; self.key_pair.public().modulus_len()];
        self.key_pair
            .sign(
                &RSA_PKCS1_SHA256,
                &rng,
                signing_input.as_bytes(),
                &mut signature,
            )
            .map_err(|_| ModelError::Config("Failed to sign Vertex AI OAuth2 JWT".into()))?;
        Ok(format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(signature)
        ))
    }

    pub(crate) async fn access_token(&self) -> Result<SecretValue, ModelError> {
        let mut guard = self.cache.lock().await;
        if let Some(entry) = guard.as_ref()
            && Instant::now() < entry.expires_at
        {
            return Ok(SecretValue::new(entry.token.expose()));
        }
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ModelError::Unavailable("System clock before UNIX epoch".into()))?
            .as_secs();
        let assertion = self.sign_jwt(now_secs)?;
        let response = self
            .client
            .post(self.token_uri.clone())
            .form(&[
                ("grant_type", JWT_GRANT_TYPE),
                ("assertion", assertion.as_str()),
            ])
            .send()
            .await
            .map_err(|_| ModelError::Transport("Vertex AI OAuth2 token request failed".into()))?;
        let status = response.status();
        if !status.is_success() {
            return Err(ModelError::Transport(format!(
                "Vertex AI OAuth2 token exchange failed (HTTP {})",
                status.as_u16()
            )));
        }
        let parsed: TokenResponse = response.json().await.map_err(|_| {
            ModelError::Protocol("Malformed Vertex AI OAuth2 token response".into())
        })?;
        let token = parsed.access_token.trim();
        if token.is_empty() {
            return Err(ModelError::Protocol(
                "Empty access_token in Vertex AI OAuth2 response".into(),
            ));
        }
        let raw_ttl = parsed.expires_in.unwrap_or(JWT_LIFETIME_SECS);
        let refresh_margin = (raw_ttl / 10).clamp(1, 120);
        let effective_ttl = raw_ttl.saturating_sub(refresh_margin);
        let secret = SecretValue::new(token);
        *guard = Some(CachedToken {
            token: SecretValue::new(token),
            expires_at: Instant::now() + Duration::from_secs(effective_ttl),
        });
        Ok(secret)
    }
}

pub(in crate::models) fn live_route(
    profile: &ProfileConfig,
    project_id: Option<&str>,
) -> Result<(Url, String), ModelError> {
    let raw_endpoint = profile.endpoint_url()?;
    let url = live_endpoint(raw_endpoint)?;
    let model = profile
        .model_id()
        .ok_or_else(|| ModelError::Config("Vertex AI Live requires a model".into()))?;
    let location = location_from_endpoint(raw_endpoint);
    let resource = model_resource(&model, project_id, &location)?;
    Ok((url, resource))
}

pub(in crate::models) fn live_route_key(
    profile: &ProfileConfig,
) -> Result<(Url, Option<&str>), ModelError> {
    let url = live_endpoint(profile.endpoint_url()?)?;
    Ok((url, profile.model.as_deref()))
}

pub(in crate::models) fn live_client(
    profile: &ProfileConfig,
    key: Option<&str>,
    motor: MotorMode,
    vision: media::Vision,
) -> Result<Live, ModelError> {
    let raw = key.ok_or_else(|| {
        ModelError::Config("Vertex AI requires a service account JSON credential".into())
    })?;
    let auth = Arc::new(VertexAuth::from_credential(raw)?);
    let (url, resource) = live_route(profile, auth.project_id())?;
    let transport = Transport::with_vertex_auth(url.as_str(), auth)?;
    Ok(gemini_live::Live::from_transport(
        transport, resource, profile, motor, vision,
    ))
}

pub(in crate::models) fn http_route(
    profile: &ProfileConfig,
    project_id: Option<&str>,
) -> Result<String, ModelError> {
    let raw_endpoint = profile.endpoint_url()?;
    let model = profile
        .model_id()
        .ok_or_else(|| ModelError::Config("Vertex AI HTTP requires a model".into()))?;
    let location = location_from_endpoint(raw_endpoint);
    let resource = model_resource(&model, project_id, &location)?;
    http_endpoint(raw_endpoint, &resource)
}

pub(in crate::models) fn http_wire(
    profile: &ProfileConfig,
    key: Option<&str>,
) -> Result<(gemini_http::Gemini, Transport), ModelError> {
    let raw = key.ok_or_else(|| {
        ModelError::Config("Vertex AI requires a service account JSON credential".into())
    })?;
    let auth = Arc::new(VertexAuth::from_credential(raw)?);
    let url = http_route(profile, auth.project_id())?;
    let transport = Transport::with_vertex_auth(&url, auth)?;
    Ok((gemini_http::Gemini, transport))
}

pub(in crate::models) fn http_client(
    profile: &ProfileConfig,
    key: Option<&str>,
    motor: MotorMode,
    vision: media::Vision,
) -> Result<gemini_http::GeminiHttp, ModelError> {
    let (codec, transport) = http_wire(profile, key)?;
    gemini_http::GeminiHttp::create(codec, transport, profile, motor, vision)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{KeyPair, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Test-only 2048-bit RSA PKCS#8 private key generated strictly for unit tests.
    fn test_pkcs8_pem() -> String {
        // Disposable 2048-bit RSA PKCS#8 test fixture stored as DER alongside existing TLS test fixtures.
        let der = include_bytes!("../../../tests/fixtures/tls/vertex-test-rsa-key.der");
        let b64 = STANDARD.encode(der);
        let mut pem = String::from("-----BEGIN PRIVATE KEY-----\n");
        for chunk in b64.as_bytes().chunks(64) {
            pem.push_str(std::str::from_utf8(chunk).unwrap());
            pem.push('\n');
        }
        pem.push_str("-----END PRIVATE KEY-----\n");
        pem
    }

    fn test_sa_json(token_uri: &str) -> String {
        json!({
            "type": "service_account",
            "project_id": "demo-project-123",
            "private_key_id": "test-key-id-01",
            "private_key": test_pkcs8_pem(),
            "client_email": "deskdive-test@demo-project-123.iam.gserviceaccount.com",
            "token_uri": token_uri
        })
        .to_string()
    }

    #[test]
    fn live_endpoint_appends_vertex_bidi_path_once() {
        let expected = "wss://us-central1-aiplatform.googleapis.com/ws/google.cloud.aiplatform.v1beta1.LlmBidiService/BidiGenerateContent";
        assert_eq!(
            live_endpoint("wss://us-central1-aiplatform.googleapis.com")
                .unwrap()
                .as_str(),
            expected
        );
        assert_eq!(live_endpoint(expected).unwrap().as_str(), expected);
        assert_eq!(
            live_endpoint("ws://127.0.0.1:9000/proxy").unwrap().as_str(),
            "ws://127.0.0.1:9000/proxy/ws/google.cloud.aiplatform.v1beta1.LlmBidiService/BidiGenerateContent"
        );
        assert!(live_endpoint("https://us-central1-aiplatform.googleapis.com").is_err());
    }

    #[test]
    fn model_resource_handles_short_location_and_full_paths() {
        assert_eq!(
            model_resource(
                "gemini-live-2.5-flash-native-audio",
                Some("my-proj"),
                "us-central1"
            )
            .unwrap(),
            "projects/my-proj/locations/us-central1/publishers/google/models/gemini-live-2.5-flash-native-audio"
        );
        assert_eq!(
            model_resource("models/gemini-2.5-flash", Some("my-proj"), "europe-west4").unwrap(),
            "projects/my-proj/locations/europe-west4/publishers/google/models/gemini-2.5-flash"
        );
        assert_eq!(
            model_resource(
                "locations/asia-northeast1/publishers/google/models/gemini-2.5-flash",
                Some("my-proj"),
                "us-central1"
            )
            .unwrap(),
            "projects/my-proj/locations/asia-northeast1/publishers/google/models/gemini-2.5-flash"
        );
        let full =
            "projects/explicit-proj/locations/global/publishers/google/models/gemini-2.5-pro";
        assert_eq!(model_resource(full, None, "us-central1").unwrap(), full);
        assert!(model_resource("gemini-2.5-flash", None, "us-central1").is_err());
        assert!(model_resource("../secret", Some("my-proj"), "us-central1").is_err());
    }

    #[test]
    fn http_endpoint_formats_vertex_generate_content_url() {
        let resource = "projects/demo-project-123/locations/us-central1/publishers/google/models/gemini-2.5-flash";
        assert_eq!(
            http_endpoint("https://us-central1-aiplatform.googleapis.com", resource).unwrap(),
            "https://us-central1-aiplatform.googleapis.com/v1beta1/projects/demo-project-123/locations/us-central1/publishers/google/models/gemini-2.5-flash:generateContent"
        );
        assert_eq!(
            http_endpoint("https://us-central1-aiplatform.googleapis.com/v1", resource).unwrap(),
            "https://us-central1-aiplatform.googleapis.com/v1/projects/demo-project-123/locations/us-central1/publishers/google/models/gemini-2.5-flash:generateContent"
        );
        let explicit = "https://us-central1-aiplatform.googleapis.com/v1/projects/p/locations/us-central1/publishers/google/models/m:generateContent";
        assert_eq!(http_endpoint(explicit, resource).unwrap(), explicit);
        assert!(http_endpoint("wss://us-central1-aiplatform.googleapis.com", resource).is_err());
    }

    #[test]
    fn host_and_location_inference_handle_regional_and_global() {
        assert_eq!(
            host_for_location("us-central1").unwrap(),
            "us-central1-aiplatform.googleapis.com"
        );
        assert_eq!(
            host_for_location("global").unwrap(),
            "aiplatform.googleapis.com"
        );
        assert!(host_for_location("US_CENTRAL").is_err());
        assert_eq!(
            location_from_endpoint("wss://europe-west4-aiplatform.googleapis.com"),
            "europe-west4"
        );
        assert_eq!(
            location_from_endpoint("https://aiplatform.googleapis.com"),
            "global"
        );
        assert_eq!(location_from_endpoint("ws://127.0.0.1:8080"), "us-central1");
    }

    #[test]
    fn sa_json_parsing_and_rs256_jwt_signing_verify_and_redact() {
        let sa_json = test_sa_json("https://oauth2.googleapis.com/token");
        let auth = VertexAuth::from_json(&sa_json).unwrap();
        assert_eq!(auth.project_id(), Some("demo-project-123"));

        // Debug output must never leak private key or email.
        let debug = format!("{auth:?}");
        assert!(!debug.contains("BEGIN PRIVATE KEY"));
        assert!(!debug.contains("deskdive-test@"));

        let jwt = auth.sign_jwt(1_700_000_000).unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);

        let header: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
        assert_eq!(header["alg"], "RS256");
        assert_eq!(header["typ"], "JWT");
        assert_eq!(header["kid"], "test-key-id-01");

        let claims: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(
            claims["iss"],
            "deskdive-test@demo-project-123.iam.gserviceaccount.com"
        );
        assert_eq!(claims["scope"], OAUTH_SCOPE);
        assert_eq!(claims["aud"], "https://oauth2.googleapis.com/token");
        assert_eq!(claims["iat"], 1_700_000_000);
        assert_eq!(claims["exp"], 1_700_003_600);

        let signing_input = format!("{}.{}", parts[0], parts[1]);
        let signature = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        let public_key = UnparsedPublicKey::new(
            &RSA_PKCS1_2048_8192_SHA256,
            auth.key_pair.public_key().as_ref(),
        );
        public_key
            .verify(signing_input.as_bytes(), &signature)
            .expect("RS256 JWT signature must verify against SA public key");
    }

    #[test]
    fn sa_json_rejects_non_service_account_and_insecure_token_uri() {
        let authorized_user = json!({
            "type": "authorized_user",
            "private_key": test_pkcs8_pem(),
            "client_email": "user@example.com"
        })
        .to_string();
        assert!(VertexAuth::from_json(&authorized_user).is_err());

        let insecure_uri = test_sa_json("http://oauth2.example.com/token");
        assert!(VertexAuth::from_json(&insecure_uri).is_err());
    }

    #[tokio::test]
    async fn oauth2_token_exchange_caches_and_refreshes_on_expiry() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);

        let server = tokio::spawn(async move {
            for (token, expires_in) in [("tok-cached-1", 3600), ("tok-refreshed-2", 3600)] {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                hits_clone.fetch_add(1, Ordering::SeqCst);
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                assert!(req.contains("POST /token HTTP/1.1"));
                assert!(
                    req.contains(
                        "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer"
                    )
                );
                assert!(req.contains("assertion="));
                let body = json!({
                    "access_token": token,
                    "expires_in": expires_in,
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

        let dir = tempfile::tempdir().unwrap();
        let sa_path = dir.path().join("sa.json");
        fs::write(&sa_path, test_sa_json(&format!("http://{addr}/token"))).unwrap();

        let auth = VertexAuth::from_credential(sa_path.to_str().unwrap()).unwrap();
        let t1 = auth.access_token().await.unwrap();
        assert_eq!(t1.expose(), "tok-cached-1");
        // Second call hits cache without another HTTP request.
        let t2 = auth.access_token().await.unwrap();
        assert_eq!(t2.expose(), "tok-cached-1");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Expire the cached token and verify refresh fetches a new token.
        {
            let mut guard = auth.cache.lock().await;
            guard.as_mut().unwrap().expires_at = Instant::now() - Duration::from_secs(1);
        }
        let t3 = auth.access_token().await.unwrap();
        assert_eq!(t3.expose(), "tok-refreshed-2");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        server.await.unwrap();
    }
}
