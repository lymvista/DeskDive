use crate::config::append_query_params;
use crate::secrets::{ResolvedSecret, redact_secrets_with_values};
use crate::tool_codec::{accumulate_tool_call, encode_base64};
use deskdive_core::{
    Cancel, ModelError, PromptBlock, TurnCapabilities, TurnClient, TurnContent, TurnEvent,
    TurnMessage, TurnRequest, TurnRole, TurnToolCall, TurnUsage,
};
use eventsource_stream::Eventsource;
pub use futures_core::Stream as TurnStream;
use futures_core::Stream;
use genai::ModelIden;
use genai::adapter::AdapterKind;
use genai::chat::{
    ChatFrameSink, ChatMessage, ChatOptions, ChatRequest, ChatStreamEvent, ContentPart, FrameCtx,
    MessageContent, RawFrameRef, Tool as GenaiTool, ToolCall as GenaiToolCall,
    ToolResponse as GenaiToolResponse,
};
use genai::resolver::{AuthData, Endpoint};
use genai::{Client as GenaiClient, ServiceTarget};
use reqwest::StatusCode;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::mpsc;

/// Self-contained stream backed by a bounded `mpsc` channel and an inline driver future.
/// Requires no `tokio::spawn` and cancels cooperatively when dropped or signalled via [`Cancel`].
pub struct TurnEventStream<'a> {
    rx: mpsc::Receiver<Result<TurnEvent, ModelError>>,
    driver: Option<Pin<Box<dyn Future<Output = ()> + Send + 'a>>>,
}

impl<'a> TurnEventStream<'a> {
    fn new(
        rx: mpsc::Receiver<Result<TurnEvent, ModelError>>,
        driver: Pin<Box<dyn Future<Output = ()> + Send + 'a>>,
    ) -> Self {
        Self {
            rx,
            driver: Some(driver),
        }
    }
}

impl Stream for TurnEventStream<'_> {
    type Item = Result<TurnEvent, ModelError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            match self.rx.poll_recv(cx) {
                Poll::Ready(Some(item)) => return Poll::Ready(Some(item)),
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending => {}
            }
            let Some(driver) = self.driver.as_mut() else {
                return Poll::Pending;
            };
            match driver.as_mut().poll(cx) {
                Poll::Ready(()) => {
                    self.driver = None;
                }
                Poll::Pending => match self.rx.poll_recv(cx) {
                    Poll::Ready(Some(item)) => return Poll::Ready(Some(item)),
                    Poll::Ready(None) => return Poll::Ready(None),
                    Poll::Pending => return Poll::Pending,
                },
            }
        }
    }
}

/// Configuration for [`ChatCompletionsAdapter`].
#[derive(Clone)]
pub struct ChatCompletionsConfig {
    pub endpoint: String,
    pub model: String,
    pub api_key: Option<ResolvedSecret>,
    pub extra_body: Option<Value>,
    pub headers: BTreeMap<String, String>,
    pub query_params: BTreeMap<String, String>,
    pub timeout: Duration,
}

impl fmt::Debug for ChatCompletionsConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatCompletionsConfig")
            .field("model", &self.model)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// OpenAI-compatible `/v1/chat/completions` streaming SSE adapter (`reqwest 0.13.6` + `eventsource-stream 0.2.3`).
///
/// Solves all 4 `genai 0.7.7` traps:
/// 1. Multimodal image-bearing tool results (`data:<mime>;base64,...`).
/// 2. Streamed `tool_calls[i].index` correlation across interleaved deltas.
/// 3. Explicit endpoint + model + `extra_body` merge (zero Ollama fallback).
/// 4. Honest cache-hit telemetry (`Some(0)` preserved distinctly from `None`).
#[derive(Debug)]
pub struct ChatCompletionsAdapter {
    http: reqwest::Client,
    config: ChatCompletionsConfig,
    seen_reasoning: AtomicBool,
}

impl Clone for ChatCompletionsAdapter {
    fn clone(&self) -> Self {
        Self {
            http: self.http.clone(),
            config: self.config.clone(),
            seen_reasoning: AtomicBool::new(self.seen_reasoning.load(Ordering::Relaxed)),
        }
    }
}

impl ChatCompletionsAdapter {
    pub fn new(config: ChatCompletionsConfig) -> Result<Self, ModelError> {
        let http = reqwest::Client::builder()
            .timeout(config.timeout)
            .build()
            .map_err(|e| ModelError::Connection(e.to_string()))?;
        Ok(Self {
            http,
            config,
            seen_reasoning: AtomicBool::new(false),
        })
    }

    pub fn resolved_url(&self) -> String {
        append_query_params(
            &normalize_chat_completions_url(&self.config.endpoint),
            &self.config.query_params,
        )
    }
}

impl TurnClient for ChatCompletionsAdapter {
    fn capabilities(&self) -> TurnCapabilities {
        TurnCapabilities {
            multimodal_tool_results: true,
            reasoning_continuation: true,
            cache_telemetry: true,
            extra_body: true,
        }
    }

    fn start(
        &self,
        request: TurnRequest,
        cancel: Cancel,
    ) -> impl Stream<Item = Result<TurnEvent, ModelError>> + Send {
        let (tx, rx) = mpsc::channel(64);
        let driver = Box::pin(run_chat_completions_stream(self, request, cancel, tx));
        TurnEventStream::new(rx, driver)
    }
}

/// True when the base URL already names its API version, so `/v1` must not be added:
/// `/v1`, `/api/paas/v4`, `/v1beta/openai`.
fn has_api_version(base: &str) -> bool {
    let path = base.split_once("://").map_or(base, |(_, rest)| rest);
    let path = path.strip_suffix("/openai").unwrap_or(path);
    path.rsplit_once('/')
        .and_then(|(_, last)| last.strip_prefix('v'))
        .is_some_and(|version| version.starts_with(|c: char| c.is_ascii_digit()))
}

pub fn normalize_chat_completions_url(endpoint: &str) -> String {
    let trimmed = trimmed_endpoint(endpoint);
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else if has_api_version(trimmed) {
        format!("{trimmed}/chat/completions")
    } else {
        format!("{trimmed}/v1/chat/completions")
    }
}

fn trimmed_endpoint(endpoint: &str) -> &str {
    endpoint.trim().trim_end_matches('/')
}

type TurnTx = mpsc::Sender<Result<TurnEvent, ModelError>>;

struct Redactor<'a>(&'a [&'a ResolvedSecret], &'a [&'a str]);

impl Redactor<'_> {
    fn msg(&self, text: &str) -> String {
        redact_secrets_with_values(text, self.0, self.1.iter().copied())
    }
}

async fn cancellable<T>(cancel: &Cancel, tx: &TurnTx, fut: impl Future<Output = T>) -> Option<T> {
    tokio::select! {
        _ = cancel.cancelled() => {
            let _ = tx.send(Err(ModelError::Cancelled)).await;
            None
        }
        out = fut => Some(out),
    }
}

fn map_http_status(status: StatusCode, retry_after_ms: Option<u64>, body: &str) -> ModelError {
    match status.as_u16() {
        401 | 403 => ModelError::Auth(format!("HTTP {status}: {body}")),
        429 => ModelError::RateLimited { retry_after_ms },
        _ => ModelError::Protocol(format!("HTTP {status}: {body}")),
    }
}

async fn run_chat_completions_stream(
    adapter: &ChatCompletionsAdapter,
    request: TurnRequest,
    cancel: Cancel,
    tx: mpsc::Sender<Result<TurnEvent, ModelError>>,
) {
    let cfg = &adapter.config;
    let reasoning = adapter.seen_reasoning.load(Ordering::Relaxed)
        || request
            .messages
            .iter()
            .any(|m| m.reasoning_content.is_some());
    let mut body = build_chat_completions_body(cfg, project_messages(request), reasoning);
    if let Some(obj) = body.as_object_mut() {
        obj.insert("stream".to_string(), Value::Bool(true));
        if !obj.contains_key("stream_options") {
            obj.insert(
                "stream_options".to_string(),
                json!({ "include_usage": true }),
            );
        }
    }

    let mut req_builder = adapter
        .http
        .post(adapter.resolved_url())
        .header("Accept", "text/event-stream")
        .header("Content-Type", "application/json")
        .json(&body);

    for (k, v) in &cfg.headers {
        req_builder = req_builder.header(k.as_str(), v.as_str());
    }

    if let Some(secret) = &cfg.api_key
        && !cfg
            .headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("authorization"))
    {
        req_builder = req_builder.bearer_auth(secret.expose());
    }

    let secret_refs: Vec<&ResolvedSecret> = cfg.api_key.iter().collect();
    let header_secret_vals: Vec<&str> = cfg.headers.values().map(String::as_str).collect();
    let red = Redactor(&secret_refs, &header_secret_vals);

    let Some(res) = cancellable(&cancel, &tx, req_builder.send()).await else {
        return;
    };
    let resp = match res {
        Ok(r) => r,
        Err(e) => {
            let msg = red.msg(&e.to_string());
            let _ = tx
                .send(Err(if e.is_timeout() {
                    ModelError::Timeout(msg)
                } else {
                    ModelError::Connection(msg)
                }))
                .await;
            return;
        }
    };

    let status = resp.status();
    if !status.is_success() {
        let retry_after_ms = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .map(|s| s.saturating_mul(1000));
        let err_body = resp.text().await.unwrap_or_default();
        let safe_body = red.msg(&err_body);
        let err = map_http_status(status, retry_after_ms, &safe_body);
        let _ = tx.send(Err(err)).await;
        return;
    }

    let mut sse = Box::pin(resp.bytes_stream().eventsource());
    let mut tool_accs: BTreeMap<usize, TurnToolCall> = BTreeMap::new();
    let mut finish_reason: Option<String> = None;
    let mut finished_emitted = false;

    loop {
        let next = poll_fn(|cx| sse.as_mut().poll_next(cx));
        let Some(next_ev) = cancellable(&cancel, &tx, next).await else {
            return;
        };

        match next_ev {
            Some(Ok(ev)) => {
                let data = ev.data.trim();
                if data.is_empty() {
                    continue;
                }
                if data == "[DONE]" {
                    flush_tool_calls_and_finish(&mut tool_accs, finish_reason.take(), &tx).await;
                    finished_emitted = true;
                    break;
                }
                let parsed: Value = match serde_json::from_str(data) {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = tx
                            .send(Err(ModelError::Protocol(format!(
                                "malformed SSE JSON: {e}"
                            ))))
                            .await;
                        return;
                    }
                };

                if let Some(err_obj) = parsed.get("error") {
                    let msg = red.msg(&err_obj.to_string());
                    let _ = tx.send(Err(ModelError::Protocol(msg))).await;
                    return;
                }

                if let Some(choices) = parsed.get("choices").and_then(Value::as_array) {
                    for choice in choices {
                        if let Some(fr) = choice
                            .get("finish_reason")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            finish_reason = Some(fr.to_string());
                        }
                        if let Some(delta) = choice.get("delta") {
                            if let Some(reasoning) = delta
                                .get("reasoning_content")
                                .or_else(|| delta.get("reasoning"))
                                .and_then(Value::as_str)
                                && !reasoning.is_empty()
                            {
                                adapter.seen_reasoning.store(true, Ordering::Relaxed);
                                if tx
                                    .send(Ok(TurnEvent::ReasoningDelta(reasoning.to_string())))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            }

                            if let Some(content) = delta.get("content").and_then(Value::as_str)
                                && !content.is_empty()
                                && tx
                                    .send(Ok(TurnEvent::TextDelta(content.to_string())))
                                    .await
                                    .is_err()
                            {
                                return;
                            }

                            if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
                                for (pos, tc) in tcs.iter().enumerate() {
                                    let idx = tc
                                        .get("index")
                                        .and_then(Value::as_u64)
                                        .map(|u| u as usize)
                                        .unwrap_or(pos);
                                    let id_opt = tc
                                        .get("id")
                                        .and_then(Value::as_str)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string);
                                    let func = tc.get("function");
                                    let name_opt = func
                                        .and_then(|f| f.get("name"))
                                        .and_then(Value::as_str)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string);
                                    let args_delta = func
                                        .and_then(|f| f.get("arguments"))
                                        .map(tool_argument_text)
                                        .unwrap_or_default();

                                    accumulate_tool_call(
                                        &mut tool_accs,
                                        idx,
                                        id_opt.as_deref(),
                                        name_opt.as_deref(),
                                        &args_delta,
                                    );

                                    if tx
                                        .send(Ok(TurnEvent::ToolCallDelta {
                                            index: idx,
                                            id: id_opt,
                                            name: name_opt,
                                            arguments_delta: args_delta,
                                        }))
                                        .await
                                        .is_err()
                                    {
                                        return;
                                    }
                                }
                            }
                        }
                    }
                }

                if let Some(usage) = parsed.get("usage").filter(|u| !u.is_null()) {
                    let turn_usage = extract_openai_usage(usage);
                    if tx.send(Ok(TurnEvent::Usage(turn_usage))).await.is_err() {
                        return;
                    }
                }
            }
            Some(Err(e)) => {
                let msg = red.msg(&e.to_string());
                let _ = tx.send(Err(ModelError::Connection(msg))).await;
                return;
            }
            None => break,
        }
    }

    if !finished_emitted {
        if finish_reason.is_some() {
            flush_tool_calls_and_finish(&mut tool_accs, finish_reason, &tx).await;
        } else {
            let _ = tx
                .send(Err(ModelError::Protocol(
                    "SSE stream ended before [DONE] or finish_reason".into(),
                )))
                .await;
        }
    }
}

async fn flush_tool_calls_and_finish(
    tool_accs: &mut BTreeMap<usize, TurnToolCall>,
    finish_reason: Option<String>,
    tx: &mpsc::Sender<Result<TurnEvent, ModelError>>,
) {
    for call in std::mem::take(tool_accs).into_values() {
        if tx.send(Ok(TurnEvent::ToolCallReady(call))).await.is_err() {
            return;
        }
    }
    let _ = tx.send(Ok(TurnEvent::Finished { finish_reason })).await;
}

fn extract_openai_usage(usage: &Value) -> TurnUsage {
    let input_tokens = usage
        .get("prompt_tokens")
        .or_else(|| usage.get("input_tokens"))
        .and_then(Value::as_u64);
    let output_tokens = usage
        .get("completion_tokens")
        .or_else(|| usage.get("output_tokens"))
        .and_then(Value::as_u64);
    // Preserve `Some(0)` distinctly from `None`!
    let prompt_cache_hit_tokens = usage
        .get("prompt_cache_hit_tokens")
        .and_then(Value::as_u64)
        .or_else(|| {
            usage
                .get("prompt_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .and_then(Value::as_u64)
        })
        .or_else(|| {
            usage
                .get("input_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .and_then(Value::as_u64)
        });

    TurnUsage {
        input_tokens,
        output_tokens,
        prompt_cache_hit_tokens,
    }
}

// Keep the committed history in the shared prefix on every provider. Route hints
// are user context, even on providers that lift system messages out of history.
fn project_messages(mut request: TurnRequest) -> TurnRequest {
    if let Some(proj) = request.projection.take() {
        let message = |block: PromptBlock, prefix: bool| {
            let role = if prefix && block.label.eq_ignore_ascii_case("system") {
                TurnRole::System
            } else {
                TurnRole::User
            };
            let mut content = Vec::new();
            if !block.text.is_empty() {
                content.push(TurnContent::Text(block.text));
            }
            content.extend(block.image.map(TurnContent::Image));
            TurnMessage {
                role,
                content,
                reasoning_content: None,
                tool_calls: Vec::new(),
                tool_call_id: None,
            }
        };
        request.messages.splice(
            ..0,
            proj.shared_prefix.into_iter().map(|b| message(b, true)),
        );
        request
            .messages
            .extend(proj.route_suffix.into_iter().map(|b| message(b, false)));
    }
    request
}

fn build_chat_completions_body(
    cfg: &ChatCompletionsConfig,
    request: TurnRequest,
    reasoning: bool,
) -> Value {
    let model = if request.model.trim().is_empty() {
        cfg.model.clone()
    } else {
        request.model
    };
    let messages_json = request
        .messages
        .iter()
        .map(|m| turn_message_to_openai_json(m, reasoning))
        .collect();

    let mut root = Map::new();
    root.insert("model".to_string(), Value::String(model));
    root.insert("messages".to_string(), Value::Array(messages_json));

    if !request.tools.0.is_empty() {
        let tools_json: Vec<Value> = request
            .tools
            .0
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters_schema,
                    }
                })
            })
            .collect();
        root.insert("tools".to_string(), Value::Array(tools_json));
    }

    if let Some(extra) = &cfg.extra_body {
        merge_json_objects(&mut root, extra);
    }
    if let Some(extra) = &request.extra_body {
        merge_json_objects(&mut root, extra);
    }
    if request.tools.0.is_empty() {
        remove_tool_options(&mut root);
    }

    Value::Object(root)
}

// A provider shared with the advisor may supply tool settings in extra_body.
fn remove_tool_options(body: &mut Map<String, Value>) {
    for key in [
        "tools",
        "tool_choice",
        "functions",
        "function_call",
        "toolConfig",
    ] {
        body.remove(key);
    }
}

fn openai_content(content: &[TurnContent], has_calls: bool) -> Value {
    if content.iter().any(|p| matches!(p, TurnContent::Image(_))) {
        return content
            .iter()
            .map(|p| match p {
                TurnContent::Text(t) => json!({ "type": "text", "text": t }),
                TurnContent::Image(img) => {
                    let url = format!("data:{};base64,{}", img.mime, encode_base64(&img.bytes));
                    json!({ "type": "image_url", "image_url": { "url": url } })
                }
            })
            .collect();
    }
    let text = joined_text(content);
    if has_calls && text.is_empty() {
        Value::Null
    } else {
        Value::String(text)
    }
}

fn joined_text(content: &[TurnContent]) -> String {
    content
        .iter()
        .filter_map(|p| match p {
            TurnContent::Text(t) => Some(t.as_str()),
            TurnContent::Image(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// Preserve non-string wire values for validation. Only normalize when replaying history.
fn tool_argument_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn normalize_tool_arguments(raw: &str) -> &str {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(_)) => raw,
        _ => "{}",
    }
}

fn turn_message_to_openai_json(msg: &TurnMessage, reasoning: bool) -> Value {
    let mut obj = json!({"role":msg.role});
    obj["content"] = openai_content(&msg.content, !msg.tool_calls.is_empty());
    if msg.reasoning_content.is_some()
        || (reasoning && msg.role == TurnRole::Assistant && !msg.tool_calls.is_empty())
    {
        obj["reasoning_content"] = json!(msg.reasoning_content.as_deref().unwrap_or(""));
    }
    if !msg.tool_calls.is_empty() {
        let calls: Vec<Value> = msg
            .tool_calls
            .iter()
            .map(|tc| {
                json!({
                    "id": tc.id,
                    "type": "function",
                    "function": {
                        "name": tc.name,
                        "arguments": normalize_tool_arguments(&tc.arguments),
                    }
                })
            })
            .collect();
        obj["tool_calls"] = Value::Array(calls);
    }
    if let Some(id) = &msg.tool_call_id {
        obj["tool_call_id"] = json!(id);
    }
    obj
}

fn merge_json_objects(target: &mut Map<String, Value>, patch: &Value) {
    let Some(patch_obj) = patch.as_object() else {
        return;
    };
    for (k, v) in patch_obj {
        match (target.get_mut(k), v) {
            (Some(Value::Object(existing)), Value::Object(_)) => {
                merge_json_objects(existing, v);
            }
            _ => {
                target.insert(k.clone(), v.clone());
            }
        }
    }
}

/// Supported native provider kinds routed through [`GenaiAdapter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GenaiProviderKind {
    Anthropic,
    Gemini,
    OpenAiResponses,
}

impl GenaiProviderKind {
    fn to_adapter_kind(self) -> AdapterKind {
        match self {
            Self::Anthropic => AdapterKind::Anthropic,
            Self::Gemini => AdapterKind::Gemini,
            Self::OpenAiResponses => AdapterKind::OpenAIResp,
        }
    }
}

/// Configuration for [`GenaiAdapter`].
#[derive(Clone)]
pub struct GenaiConfig {
    pub kind: GenaiProviderKind,
    pub endpoint: String,
    pub model: String,
    pub api_key: Option<ResolvedSecret>,
    pub extra_body: Option<Value>,
    pub headers: BTreeMap<String, String>,
    pub query_params: BTreeMap<String, String>,
    pub timeout: Duration,
}

impl fmt::Debug for GenaiConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GenaiConfig")
            .field("model", &self.model)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// `genai 0.7.7` adapter for `anthropic`, `gemini`, and `openai-responses` with:
/// - Explicit `AdapterKind` + `ServiceTarget` (prevents silent Ollama fallback)
/// - Trailing slash endpoint normalization
/// - `ChatFrameSink` raw wire extraction preserving `Some(0)` cached tokens
#[derive(Clone)]
pub struct GenaiAdapter {
    client: GenaiClient,
    kind: GenaiProviderKind,
    normalized_endpoint: String,
    model: String,
    api_key: Option<ResolvedSecret>,
    extra_body: Option<Value>,
    header_secret_values: Vec<String>,
}

impl fmt::Debug for GenaiAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GenaiAdapter")
            .field("kind", &self.kind)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

impl GenaiAdapter {
    pub fn new(config: GenaiConfig) -> Result<Self, ModelError> {
        let mut default_headers = reqwest::header::HeaderMap::new();
        let mut header_secret_values = Vec::with_capacity(config.headers.len());
        for (k, v) in &config.headers {
            let name = reqwest::header::HeaderName::from_bytes(k.as_bytes())
                .map_err(|e| ModelError::Protocol(format!("invalid header name `{k}`: {e}")))?;
            let val = reqwest::header::HeaderValue::from_str(v)
                .map_err(|_| ModelError::Protocol(format!("invalid header value for `{k}`")))?;
            default_headers.insert(name, val);
            header_secret_values.push(v.clone());
        }

        let http = reqwest::Client::builder()
            .timeout(config.timeout)
            .default_headers(default_headers)
            .build()
            .map_err(|e| ModelError::Connection(e.to_string()))?;

        let base_endpoint = normalize_trailing_slash(&config.endpoint);
        let normalized_endpoint = if config.query_params.is_empty() {
            base_endpoint
        } else {
            match config.kind {
                GenaiProviderKind::OpenAiResponses => {
                    append_query_params(&base_endpoint, &config.query_params)
                }
                GenaiProviderKind::Anthropic | GenaiProviderKind::Gemini => {
                    return Err(ModelError::Unsupported(
                        "query_params is unsupported for genai anthropic/gemini adapters; use openai-compat or openai-responses when endpoint query_params are required".to_string(),
                    ));
                }
            }
        };

        let adapter_kind = config.kind.to_adapter_kind();
        let client = GenaiClient::builder()
            .with_adapter_kind(adapter_kind)
            .with_reqwest(http)
            .build()
            .map_err(|e| ModelError::Connection(e.to_string()))?;

        Ok(Self {
            client,
            kind: config.kind,
            normalized_endpoint,
            model: config.model,
            api_key: config.api_key,
            extra_body: config.extra_body,
            header_secret_values,
        })
    }

    pub fn normalized_endpoint(&self) -> &str {
        &self.normalized_endpoint
    }
}

pub fn normalize_trailing_slash(endpoint: &str) -> String {
    let trimmed = endpoint.trim();
    if trimmed.ends_with('/') {
        trimmed.to_string()
    } else {
        format!("{trimmed}/")
    }
}

impl TurnClient for GenaiAdapter {
    fn capabilities(&self) -> TurnCapabilities {
        TurnCapabilities {
            multimodal_tool_results: false,
            reasoning_continuation: true,
            cache_telemetry: true,
            extra_body: true,
        }
    }

    fn start(
        &self,
        request: TurnRequest,
        cancel: Cancel,
    ) -> impl Stream<Item = Result<TurnEvent, ModelError>> + Send {
        let (tx, rx) = mpsc::channel(64);
        let client = self.client.clone();
        let adapter_kind = self.kind.to_adapter_kind();
        let endpoint = self.normalized_endpoint.clone();
        let default_model = self.model.clone();
        let api_key = self.api_key.clone();
        let default_extra_body = self.extra_body.clone();
        let header_secret_values = self.header_secret_values.clone();

        let driver = Box::pin(async move {
            run_genai_stream(
                client,
                adapter_kind,
                endpoint,
                default_model,
                api_key,
                default_extra_body,
                header_secret_values,
                request,
                cancel,
                tx,
            )
            .await;
        });

        TurnEventStream::new(rx, driver)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct RawUsageSnapshot {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    prompt_cache_hit_tokens: Option<u64>,
    saw_terminal: bool,
}

#[derive(Debug, Default)]
struct RawUsageFrameSink {
    snapshot: Mutex<RawUsageSnapshot>,
}

impl RawUsageFrameSink {
    fn snapshot(&self) -> RawUsageSnapshot {
        self.snapshot.lock().map(|g| *g).unwrap_or_default()
    }
}

impl ChatFrameSink for RawUsageFrameSink {
    fn on_frame(&self, _ctx: &FrameCtx, frame: RawFrameRef<'_>) {
        let Some(json) = frame.json() else {
            return;
        };
        let Ok(mut snap) = self.snapshot.lock() else {
            return;
        };

        // Anthropic: message.usage or usage -> cache_read_input_tokens
        for usage_obj in [
            json.get("usage"),
            json.get("message").and_then(|m| m.get("usage")),
            json.get("response").and_then(|r| r.get("usage")),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(v) = usage_obj
                .get("input_tokens")
                .or_else(|| usage_obj.get("prompt_tokens"))
                .and_then(Value::as_u64)
            {
                snap.input_tokens = Some(v);
            }
            if let Some(v) = usage_obj
                .get("output_tokens")
                .or_else(|| usage_obj.get("completion_tokens"))
                .and_then(Value::as_u64)
            {
                snap.output_tokens = Some(v);
            }
            if let Some(v) = usage_obj
                .get("cache_read_input_tokens")
                .and_then(Value::as_u64)
                .or_else(|| {
                    usage_obj
                        .get("input_tokens_details")
                        .and_then(|d| d.get("cached_tokens"))
                        .and_then(Value::as_u64)
                })
                .or_else(|| {
                    usage_obj
                        .get("prompt_tokens_details")
                        .and_then(|d| d.get("cached_tokens"))
                        .and_then(Value::as_u64)
                })
            {
                snap.prompt_cache_hit_tokens = Some(v);
            }
        }

        // Track explicit terminal wire frames so genai-synthesized End on premature EOF is rejected.
        if matches!(
            json.get("type").and_then(Value::as_str),
            Some(
                "message_stop"
                    | "response.completed"
                    | "response.incomplete"
                    | "response.failed"
                    | "response.done"
            )
        ) || json
            .get("candidates")
            .and_then(Value::as_array)
            .is_some_and(|cands| {
                cands.iter().any(|c| {
                    c.get("finishReason")
                        .and_then(Value::as_str)
                        .is_some_and(|r| !r.trim().is_empty())
                })
            })
        {
            snap.saw_terminal = true;
        }

        // Gemini: usageMetadata -> cachedContentTokenCount
        if let Some(meta) = json.get("usageMetadata") {
            if let Some(v) = meta.get("promptTokenCount").and_then(Value::as_u64) {
                snap.input_tokens = Some(v);
            }
            if let Some(v) = meta.get("candidatesTokenCount").and_then(Value::as_u64) {
                snap.output_tokens = Some(v);
            }
            if let Some(v) = meta.get("cachedContentTokenCount").and_then(Value::as_u64) {
                snap.prompt_cache_hit_tokens = Some(v);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_genai_stream(
    client: GenaiClient,
    adapter_kind: AdapterKind,
    endpoint: String,
    default_model: String,
    api_key: Option<ResolvedSecret>,
    default_extra_body: Option<Value>,
    header_secret_values: Vec<String>,
    request: TurnRequest,
    cancel: Cancel,
    tx: mpsc::Sender<Result<TurnEvent, ModelError>>,
) {
    let model_name = if request.model.trim().is_empty() {
        default_model
    } else {
        request.model.clone()
    };

    let auth = match &api_key {
        Some(secret) => AuthData::from_single(secret.expose()),
        None => AuthData::None,
    };
    let secret_refs: Vec<&ResolvedSecret> = api_key.iter().collect();
    let extra_secret_strs: Vec<&str> = header_secret_values.iter().map(String::as_str).collect();
    let red = Redactor(&secret_refs, &extra_secret_strs);

    let service_target = ServiceTarget {
        endpoint: Endpoint::from_owned(endpoint),
        auth,
        model: ModelIden::new(adapter_kind, model_name),
    };

    let request = project_messages(request);
    let chat_req = build_genai_request(&request);
    let sink = Arc::new(RawUsageFrameSink::default());

    let mut options = ChatOptions::default()
        .with_capture_usage(true)
        .with_capture_tool_calls(true)
        .with_capture_reasoning_content(true)
        .with_raw_frame_sink_arc(sink.clone());

    if let Some(mut extra) = request.extra_body.or(default_extra_body) {
        if request.tools.0.is_empty()
            && let Some(body) = extra.as_object_mut()
        {
            remove_tool_options(body);
        }
        options = options.with_extra_body(extra);
    }

    let exec = client.exec_chat_stream(service_target, chat_req, Some(&options));
    let Some(stream_res) = cancellable(&cancel, &tx, exec).await else {
        return;
    };

    let mut chat_stream = match stream_res {
        Ok(res) => Box::pin(res.stream),
        Err(e) => {
            let msg = red.msg(&e.to_string());
            let _ = tx.send(Err(ModelError::Connection(msg))).await;
            return;
        }
    };

    let mut call_id_to_index: HashMap<String, usize> = HashMap::new();
    let mut next_tool_index = 0usize;

    loop {
        let next = poll_fn(|cx| chat_stream.as_mut().poll_next(cx));
        let Some(next_ev) = cancellable(&cancel, &tx, next).await else {
            return;
        };

        match next_ev {
            Some(Ok(ChatStreamEvent::Start)) | Some(Ok(ChatStreamEvent::Heartbeat)) => {}
            Some(Ok(ChatStreamEvent::Chunk(chunk))) => {
                if !chunk.content.is_empty()
                    && tx
                        .send(Ok(TurnEvent::TextDelta(chunk.content)))
                        .await
                        .is_err()
                {
                    return;
                }
            }
            Some(Ok(ChatStreamEvent::ReasoningChunk(chunk)))
            | Some(Ok(ChatStreamEvent::ThoughtSignatureChunk(chunk))) => {
                if !chunk.content.is_empty()
                    && tx
                        .send(Ok(TurnEvent::ReasoningDelta(chunk.content)))
                        .await
                        .is_err()
                {
                    return;
                }
            }
            Some(Ok(ChatStreamEvent::ToolCallChunk(chunk))) => {
                let tc = chunk.tool_call;
                let idx = *call_id_to_index
                    .entry(tc.call_id.clone())
                    .or_insert_with(|| {
                        let i = next_tool_index;
                        next_tool_index += 1;
                        i
                    });
                if tx
                    .send(Ok(TurnEvent::ToolCallDelta {
                        index: idx,
                        id: Some(tc.call_id),
                        name: Some(tc.fn_name),
                        arguments_delta: tool_argument_text(&tc.fn_arguments),
                    }))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            Some(Ok(ChatStreamEvent::End(end))) => {
                let raw_snap = sink.snapshot();
                let has_stop_reason = end
                    .captured_stop_reason
                    .as_ref()
                    .is_some_and(|r| !r.raw().trim().is_empty());
                if !has_stop_reason && !raw_snap.saw_terminal {
                    let _ = tx
                        .send(Err(ModelError::Protocol(
                            "model stream ended before completion event".into(),
                        )))
                        .await;
                    return;
                }
                if let Some(calls) = end.captured_tool_calls() {
                    for (pos, tc) in calls.into_iter().enumerate() {
                        let idx = call_id_to_index.get(&tc.call_id).copied().unwrap_or(pos);
                        if tx
                            .send(Ok(TurnEvent::ToolCallReady(TurnToolCall {
                                index: Some(idx),
                                id: tc.call_id.clone(),
                                name: tc.fn_name.clone(),
                                arguments: tool_argument_text(&tc.fn_arguments),
                            })))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                }

                let genai_usage = end.captured_usage.as_ref();
                let input_tokens = raw_snap.input_tokens.or_else(|| {
                    genai_usage
                        .and_then(|u| u.prompt_tokens)
                        .and_then(|v| u64::try_from(v).ok())
                });
                let output_tokens = raw_snap.output_tokens.or_else(|| {
                    genai_usage
                        .and_then(|u| u.completion_tokens)
                        .and_then(|v| u64::try_from(v).ok())
                });
                let prompt_cache_hit_tokens = raw_snap.prompt_cache_hit_tokens.or_else(|| {
                    genai_usage
                        .and_then(|u| u.prompt_tokens_details.as_ref())
                        .and_then(|d| d.cached_tokens)
                        .and_then(|v| u64::try_from(v).ok())
                });

                if tx
                    .send(Ok(TurnEvent::Usage(TurnUsage {
                        input_tokens,
                        output_tokens,
                        prompt_cache_hit_tokens,
                    })))
                    .await
                    .is_err()
                {
                    return;
                }

                let finish_reason = end.captured_stop_reason.map(|r| r.raw().to_string());
                let _ = tx.send(Ok(TurnEvent::Finished { finish_reason })).await;
                return;
            }
            Some(Err(e)) => {
                let msg = red.msg(&e.to_string());
                let _ = tx.send(Err(ModelError::Protocol(msg))).await;
                return;
            }
            None => {
                let _ = tx
                    .send(Err(ModelError::Protocol(
                        "model stream ended before completion event".into(),
                    )))
                    .await;
                return;
            }
        }
    }
}

fn build_genai_request(request: &TurnRequest) -> ChatRequest {
    let mut system_parts = Vec::new();
    let mut chat_messages = Vec::new();
    let mut call_id_to_name: HashMap<String, String> = HashMap::new();

    for msg in &request.messages {
        for tc in &msg.tool_calls {
            call_id_to_name.insert(tc.id.clone(), tc.name.clone());
        }
        match msg.role {
            TurnRole::System => {
                for part in &msg.content {
                    if let TurnContent::Text(t) = part {
                        system_parts.push(t.clone());
                    }
                }
            }
            TurnRole::User => {
                let parts: Vec<ContentPart> = msg
                    .content
                    .iter()
                    .map(|p| match p {
                        TurnContent::Text(t) => ContentPart::from_text(t.clone()),
                        TurnContent::Image(img) => ContentPart::from_binary_base64(
                            img.mime.clone(),
                            encode_base64(&img.bytes),
                            None,
                        ),
                    })
                    .collect();
                chat_messages.push(ChatMessage::user(MessageContent::from_parts(parts)));
            }
            TurnRole::Assistant => {
                let mut parts: Vec<ContentPart> = msg
                    .content
                    .iter()
                    .filter_map(|p| match p {
                        TurnContent::Text(t) if !t.is_empty() => {
                            Some(ContentPart::from_text(t.clone()))
                        }
                        _ => None,
                    })
                    .collect();
                for tc in &msg.tool_calls {
                    let fn_arguments =
                        serde_json::from_str(normalize_tool_arguments(&tc.arguments))
                            .expect("normalized tool arguments are a JSON object");
                    parts.push(ContentPart::ToolCall(GenaiToolCall {
                        call_id: tc.id.clone(),
                        fn_name: tc.name.clone(),
                        fn_arguments,
                        thought_signatures: None,
                    }));
                }
                let assistant = ChatMessage::assistant(MessageContent::from_parts(parts))
                    .with_reasoning_content(msg.reasoning_content.clone());
                chat_messages.push(assistant);
            }
            TurnRole::Tool => {
                let call_id = msg.tool_call_id.clone().unwrap_or_default();
                let text = joined_text(&msg.content);
                let mut resp = GenaiToolResponse::new(call_id.clone(), text);
                if let Some(fn_name) = call_id_to_name.get(&call_id) {
                    resp = resp.with_fn_name(fn_name.clone());
                }
                chat_messages.push(ChatMessage::from(resp));
            }
        }
    }

    let mut req = ChatRequest::from_messages(chat_messages);
    if !system_parts.is_empty() {
        req = req.with_system(system_parts.join("\n\n"));
    }
    if !request.tools.0.is_empty() {
        let tools: Vec<GenaiTool> = request
            .tools
            .0
            .iter()
            .map(|t| {
                GenaiTool::new(t.name.clone())
                    .with_description(t.description.clone())
                    .with_schema(t.parameters_schema.clone())
            })
            .collect();
        req = req.with_tools(tools);
    }
    req
}

/// Bounded authentication/connectivity probe result for `deskdive doctor --auth`.
#[derive(Clone, Debug, serde::Serialize)]
pub struct ProviderAuthProbe {
    pub name: String,
    pub kind: String,
    pub ok: bool,
    pub status_code: Option<u16>,
    pub detail: String,
}

fn provider_kind_label(kind: crate::config::ProviderKind) -> &'static str {
    use crate::config::ProviderKind as K;
    match kind {
        K::MiniCpmORealtime => "minicpm-o-realtime",
        K::OpenAiRealtime => "openai-realtime",
        K::GeminiLive => "gemini-live",
        K::QwenOmniRealtime => "qwen-omni-realtime",
        K::LocalDuplex => "local-duplex",
        K::OpenAiCompat => "openai-compat",
        K::Anthropic => "anthropic",
        K::Gemini => "gemini",
        K::OpenAiResponses => "openai-responses",
    }
}

fn build_http_probe_url(provider: &crate::config::ResolvedProvider) -> String {
    use crate::config::ProviderKind as K;
    let trimmed = trimmed_endpoint(&provider.endpoint);
    let base = match provider.kind {
        K::OpenAiCompat | K::OpenAiResponses | K::Anthropic => {
            let suffixes: &[&str] = if provider.kind == K::Anthropic {
                &["/messages"]
            } else {
                &["/chat/completions", "/responses"]
            };
            let root = suffixes
                .iter()
                .find_map(|end| trimmed.strip_suffix(end))
                .unwrap_or(trimmed);
            let version = if has_api_version(root) { "" } else { "/v1" };
            format!("{root}{version}/models")
        }
        K::Gemini if !trimmed.ends_with("/models") => format!("{trimmed}/models"),
        _ => trimmed.to_string(),
    };
    append_query_params(&base, &provider.query_params)
}

/// Probes a configured provider endpoint with a bounded timeout without billing tokens.
pub async fn probe_provider_auth(
    provider: &crate::config::ResolvedProvider,
    timeout: Duration,
) -> ProviderAuthProbe {
    let kind_label = provider_kind_label(provider.kind).to_string();
    let make_res = |ok: bool, status_code: Option<u16>, detail: String| ProviderAuthProbe {
        name: provider.name.clone(),
        kind: kind_label.clone(),
        ok,
        status_code,
        detail,
    };
    if provider
        .api_key
        .as_ref()
        .is_some_and(|s| s.expose().trim().is_empty())
    {
        return make_res(false, None, "configured api_key is empty".to_string());
    }
    let secret_refs: Vec<&ResolvedSecret> = provider.api_key.iter().collect();
    let header_vals: Vec<&str> = provider.headers.values().map(String::as_str).collect();
    let red = Redactor(&secret_refs, &header_vals);
    let has_hdr = |name: &str| {
        provider
            .headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case(name))
    };

    if provider.kind.is_duplex() {
        let url = append_query_params(&provider.endpoint, &provider.query_params);
        let uri: tokio_tungstenite::tungstenite::http::Uri = match url.parse() {
            Ok(u) => u,
            Err(e) => return make_res(false, None, format!("invalid WS URI: {e}")),
        };
        let mut req = tokio_tungstenite::tungstenite::client::ClientRequestBuilder::new(uri);
        for (k, v) in &provider.headers {
            req = req.with_header(k.as_str(), v.as_str());
        }
        if let Some(secret) = &provider.api_key {
            let (hdr_name, hdr_val) =
                if matches!(provider.kind, crate::config::ProviderKind::GeminiLive) {
                    ("x-goog-api-key", secret.expose().to_string())
                } else {
                    ("Authorization", format!("Bearer {}", secret.expose()))
                };
            if !has_hdr(hdr_name) {
                req = req.with_header(hdr_name, hdr_val);
            }
        }
        if let Some(sub) = provider.subprotocol.as_deref() {
            req = req.with_sub_protocol(sub);
        }
        return match tokio::time::timeout(timeout, tokio_tungstenite::connect_async(req)).await {
            Ok(Ok((mut ws, resp))) => {
                let _ = tokio::time::timeout(Duration::from_millis(500), ws.close(None)).await;
                let code = resp.status().as_u16();
                make_res(true, Some(code), format!("WS HTTP {code}"))
            }
            Ok(Err(tokio_tungstenite::tungstenite::Error::Http(resp))) => {
                let code = resp.status().as_u16();
                make_res(false, Some(code), format!("WS HTTP {code} rejected"))
            }
            Ok(Err(err)) => {
                let msg = red.msg(&err.to_string());
                make_res(false, None, msg)
            }
            Err(_) => make_res(false, None, "WS probe timed out".to_string()),
        };
    }

    let url = build_http_probe_url(provider);
    let client = match reqwest::Client::builder().timeout(timeout).build() {
        Ok(c) => c,
        Err(err) => return make_res(false, None, format!("HTTP client init failed: {err}")),
    };
    let mut req = client.get(&url);
    for (k, v) in &provider.headers {
        req = req.header(k.as_str(), v.as_str());
    }
    if let Some(secret) = &provider.api_key {
        match provider.kind {
            crate::config::ProviderKind::OpenAiCompat
            | crate::config::ProviderKind::OpenAiResponses => {
                if !has_hdr("authorization") {
                    req = req.bearer_auth(secret.expose());
                }
            }
            crate::config::ProviderKind::Anthropic => {
                if !has_hdr("x-api-key") {
                    req = req.header("x-api-key", secret.expose());
                }
                if !has_hdr("anthropic-version") {
                    req = req.header("anthropic-version", "2023-06-01");
                }
            }
            crate::config::ProviderKind::Gemini if !has_hdr("x-goog-api-key") => {
                req = req.header("x-goog-api-key", secret.expose());
            }
            _ => {}
        }
    }
    match req.send().await {
        Ok(resp) => {
            let status = resp.status();
            let code = status.as_u16();
            if status.is_success() {
                make_res(true, Some(code), format!("HTTP {code}"))
            } else if matches!(code, 401 | 403) {
                make_res(
                    false,
                    Some(code),
                    format!("HTTP {code} authentication rejected"),
                )
            } else {
                make_res(false, Some(code), format!("HTTP {code}"))
            }
        }
        Err(err) => {
            let msg = red.msg(&err.to_string());
            make_res(false, None, msg)
        }
    }
}

/// Posts mono 16-bit PCM wrapped as WAV to an OpenAI-compatible or whisper.cpp STT endpoint.
pub async fn transcribe_pcm16_wav(
    endpoint: &str,
    model: &str,
    api_key: Option<&ResolvedSecret>,
    headers: &BTreeMap<String, String>,
    pcm16: &[i16],
    sample_rate_hz: u32,
    timeout: Duration,
) -> Result<String, ModelError> {
    let data_bytes = u32::try_from(pcm16.len().saturating_mul(2))
        .map_err(|_| ModelError::Protocol("audio buffer exceeds WAV size limit".into()))?;
    const B: &str = "deskdive-wav-boundary";
    let mut body = Vec::with_capacity(300 + data_bytes as usize);
    if !model.trim().is_empty() {
        body.extend_from_slice(
            format!("--{B}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n")
                .as_bytes(),
        );
    }
    body.extend_from_slice(format!("--{B}\r\nContent-Disposition: form-data; name=\"response_format\"\r\n\r\njson\r\n--{B}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"world.wav\"\r\nContent-Type: audio/wav\r\n\r\n").as_bytes());
    body.extend_from_slice(b"RIFF");
    body.extend_from_slice(&(36u32.saturating_add(data_bytes)).to_le_bytes());
    body.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00");
    body.extend_from_slice(&sample_rate_hz.to_le_bytes());
    body.extend_from_slice(&sample_rate_hz.saturating_mul(2).to_le_bytes());
    body.extend_from_slice(b"\x02\x00\x10\x00data");
    body.extend_from_slice(&data_bytes.to_le_bytes());
    pcm16
        .iter()
        .for_each(|s| body.extend_from_slice(&s.to_le_bytes()));
    body.extend_from_slice(format!("\r\n--{B}--\r\n").as_bytes());
    let base = trimmed_endpoint(endpoint);
    let url = if base.ends_with("/inference") || base.ends_with("/audio/transcriptions") {
        base.to_string()
    } else if base.ends_with("/v1") {
        format!("{base}/audio/transcriptions")
    } else {
        format!("{base}/v1/audio/transcriptions")
    };
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|e| ModelError::Connection(e.to_string()))?;
    let mut req = client
        .post(&url)
        .header("Content-Type", format!("multipart/form-data; boundary={B}"))
        .body(body);
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    if let Some(s) = api_key
        && !headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("authorization"))
    {
        req = req.bearer_auth(s.expose());
    }
    let refs: Vec<&ResolvedSecret> = api_key.into_iter().collect();
    let vals: Vec<&str> = headers.values().map(String::as_str).collect();
    let red = Redactor(&refs, &vals);
    let resp = req
        .send()
        .await
        .map_err(|e| ModelError::Connection(red.msg(&e.to_string())))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(map_http_status(status, None, &red.msg(&text)));
    }
    Ok(serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| v.get("text").and_then(Value::as_str).map(str::to_string))
        .unwrap_or(text)
        .trim()
        .to_string())
}
