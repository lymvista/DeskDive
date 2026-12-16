//! One request per user turn or completed group of tool results. A new client
//! owns its own history, so switching provider or thinking mode cannot mix turns.
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use futures::{FutureExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::{
    Brain, BrainEvent, BrainInput, Ctx, Input, ModelError, Output, ProfileConfig, anthropic,
    deepseek, media, ollama, openai_compat, responses, tools,
    transport::{Events, Records, Transport, invalid_response, output},
};
use crate::control::Update;

#[derive(Clone)]
enum Protocol {
    DeepSeek(deepseek::Mode),
    OpenAI,
    Responses,
    Anthropic,
    Ollama,
}

impl Protocol {
    fn attach_image(&self, turn: &mut Vec<Value>, data: String) -> Result<(), ModelError> {
        let last = turn.last_mut().ok_or_else(invalid_response)?;
        let part = match self {
            Self::Ollama => {
                last["images"] = json!([data]);
                return Ok(());
            }
            Self::Anthropic => json!({"type":"image","source":{
                "type":"base64","media_type":"image/jpeg","data":data
            }}),
            _ => json!({"type":"image_url","image_url":{
                "url":format!("data:image/jpeg;base64,{data}"),"detail":"low"
            }}),
        };
        // Chat Completions only permits text on tools, while DeepSeek
        // supports an image part directly alongside the tool result.
        if matches!(self, Self::OpenAI | Self::Responses) && last["role"] == "tool" {
            turn.push(json!({"role":"user","content":[part]}));
        } else if let Some(blocks) = last["content"].as_array_mut() {
            blocks.push(part);
        } else {
            let text = last["content"].take();
            last["content"] = json!([{"type":"text","text":text},part]);
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct Chat {
    protocol: Protocol,
    transport: Transport,
    model: String,
    reasoning_effort: Option<String>,
    transcripts: Arc<TranscriptStore>,
}

#[derive(Default)]
struct TranscriptStore {
    sessions: Mutex<HashMap<String, Arc<Mutex<Transcript>>>>,
}

#[derive(Default)]
struct Transcript {
    messages: Vec<Value>,
    pending: Vec<Call>,
    results: Vec<Value>,
    scene: tools::Scene,
    seq: u64,
    generation: Option<u64>,
    completed: usize,
}

#[derive(Default)]
pub(super) struct Reply {
    pub text: String,
    pub reasoning: Option<String>,
    /// Opaque Responses reasoning items, replayed verbatim next turn.
    pub reasoning_items: Vec<Value>,
    pub calls: BTreeMap<u64, Call>,
}

#[derive(Default)]
pub(super) struct Call {
    pub id: String,
    /// Responses item ID, used only to match argument deltas to a call.
    pub item_id: String,
    /// Responses output index this call was bound to, if streamed.
    pub output_index: Option<u64>,
    /// Final arguments received; late deltas after this are an error.
    pub arguments_done: bool,
    pub name: String,
    pub arguments: String,
}

impl Call {
    pub fn args(&self) -> Result<Value, ModelError> {
        serde_json::from_str(&self.arguments).map_err(|_| invalid_response())
    }
}

impl Transcript {
    fn enter(&mut self, generation: u64) -> Result<(), ModelError> {
        if self
            .generation
            .is_some_and(|previous| previous > generation)
        {
            return Err(ModelError::Cancelled);
        }
        if self.generation != Some(generation) {
            // A takeover invalidates unanswered tools. Never replay half a tool exchange.
            self.messages.truncate(self.completed);
            self.pending.clear();
            self.results.clear();
            self.generation = Some(generation);
            self.scene.observation_id = None;
            self.scene.revision = 0;
        }
        Ok(())
    }

    fn tool_results(
        &mut self,
        protocol: &Protocol,
        id: String,
        result: Value,
    ) -> Result<Option<Vec<Value>>, ModelError> {
        let next = self
            .pending
            .get(self.results.len())
            .filter(|call| call.id == id)
            .ok_or_else(|| ModelError::Protocol("Unexpected tool result".into()))?;
        let answer = match protocol {
            Protocol::Anthropic => {
                json!({"type":"tool_result","tool_use_id":next.id,"content":result.to_string()})
            }
            Protocol::Ollama => {
                json!({"role":"tool","tool_name":next.name,"content":result.to_string()})
            }
            _ => json!({"role":"tool","tool_call_id":next.id,"content":result.to_string()}),
        };
        if self.results.len() + 1 < self.pending.len() {
            self.results.push(answer);
            return Ok(None);
        }
        let mut answers = self.results.clone();
        answers.push(answer);
        if matches!(protocol, Protocol::Anthropic) {
            answers = vec![json!({"role":"user","content":answers})];
        }
        Ok(Some(answers))
    }
}

impl Chat {
    pub(super) fn new(profile: &ProfileConfig, api_key: Option<&str>) -> Result<Self, ModelError> {
        let (protocol, model) = match profile.adapter.as_str() {
            "deepseek-chat" => (
                Protocol::DeepSeek(deepseek::Mode::new(profile)),
                "deepseek-flash",
            ),
            "openai-compat" => (Protocol::OpenAI, "gpt-4o-mini"),
            "openai-responses" => (Protocol::Responses, "gpt-4o-mini"),
            "cerebras" => (Protocol::OpenAI, "gpt-oss-120b"),
            "anthropic" => (Protocol::Anthropic, "claude-sonnet-4-5"),
            "ollama" => (Protocol::Ollama, "llama3.2"),
            _ => return Err(ModelError::Config("Unknown brain adapter".into())),
        };
        let header = if matches!(protocol, Protocol::Anthropic) {
            "x-api-key"
        } else {
            "authorization"
        };
        let transport = Transport::new(profile.endpoint_url()?, api_key, header)?;
        if transport.websocket() {
            return Err(ModelError::Config(
                "Chat completion requires an HTTP endpoint".into(),
            ));
        }
        Ok(Self {
            protocol,
            transport,
            model: profile.model.as_deref().unwrap_or(model).to_owned(),
            reasoning_effort: profile.reasoning_effort.clone(),
            transcripts: Arc::default(),
        })
    }

    async fn complete(
        &self,
        messages: &[Value],
        turn: &[Value],
        events: &Events<BrainEvent>,
    ) -> Result<Reply, ModelError> {
        let mut payload = json!({
            "model":self.model, "stream":true,
            "messages":messages.iter().chain(turn).collect::<Vec<_>>(),
        });
        if let Protocol::DeepSeek(mode) = &self.protocol {
            mode.configure(&mut payload);
        }
        let request = match self.protocol {
            Protocol::Anthropic => anthropic::request(&self.transport, payload),
            Protocol::Responses => {
                let history: Vec<Value> = messages.iter().chain(turn).cloned().collect();
                let mut payload = json!({
                    "model": self.model, "stream": true,
                    "input": responses::input(&history)?,
                    "tools": responses::declarations(),
                });
                if let Some(effort) = &self.reasoning_effort {
                    payload["reasoning"] = json!({"effort": effort});
                }
                self.transport.post("/responses").json(&payload)
            }
            _ => {
                payload["tools"] = Value::Array(
                    tools::declarations()
                        .into_iter()
                        .map(|f| json!({"type":"function","function":f}))
                        .collect(),
                );
                let path = if matches!(self.protocol, Protocol::Ollama) {
                    "/api/chat"
                } else {
                    "/chat/completions"
                };
                self.transport.post(path).json(&payload)
            }
        };
        let mut records = Records::send(request).await?;
        let mut reply = Reply::default();
        while let Some(record) = records.next().await? {
            let offset = reply.text.len();
            let complete = match self.protocol {
                Protocol::Anthropic => anthropic::absorb(&mut reply, &record)?,
                Protocol::Ollama => ollama::absorb(&mut reply, &record)?,
                Protocol::Responses => responses::absorb(&mut reply, &record)?,
                _ => openai_compat::absorb(&mut reply, &record)?,
            };
            if reply.text.len() > offset {
                events
                    .emit(BrainEvent::TextDelta(reply.text[offset..].to_owned()))
                    .await?;
            }
            if complete {
                return Ok(reply);
            }
        }
        // Responses actions are released only by response.completed; a
        // bare [DONE] after a truncated stream must not commit them.
        if records.done
            && !matches!(self.protocol, Protocol::Responses)
            && (!reply.text.is_empty() || !reply.calls.is_empty())
        {
            return Ok(reply);
        }
        Err(ModelError::Protocol(
            "Chat stream ended before completion".into(),
        ))
    }

    async fn respond(
        &self,
        ctx: &Ctx,
        history: &mut Transcript,
        turn: Vec<Value>,
        scene: tools::Scene,
        events: &Events<BrainEvent>,
    ) -> Result<(), ModelError> {
        let reply = self.complete(&history.messages, &turn, events).await?;
        let mut assistant = match self.protocol {
            Protocol::Anthropic => anthropic::assistant(&reply)?,
            Protocol::Ollama => ollama::assistant(&reply)?,
            _ => openai_compat::assistant(&reply),
        };
        if let Protocol::DeepSeek(mode) = &self.protocol {
            mode.remember(&mut assistant, reply.reasoning)?;
        }
        if matches!(self.protocol, Protocol::Responses) && !reply.reasoning_items.is_empty() {
            // Reasoning models require their opaque reasoning items replayed
            // alongside the function calls they produced.
            assistant["responses_reasoning"] = Value::Array(reply.reasoning_items.clone());
        }
        // Validate the whole batch before publishing any action. Indices, not
        // network fragment order, define the serialized command order.
        let calls: Vec<Call> = reply.calls.into_values().collect();
        let mut updates = Vec::<Update>::new();
        for (index, call) in calls.iter().enumerate() {
            if call.id.is_empty() || calls[..index].iter().any(|prior| prior.id == call.id) {
                return Err(invalid_response());
            }
            updates.push(tools::update(&call.name, call.args()?)?);
        }
        history.scene = scene;
        history.messages.extend(turn);
        history.messages.push(assistant);
        history.pending = calls;
        history.results.clear();
        if history.pending.is_empty() {
            history.completed = history.messages.len();
            events.emit(BrainEvent::Finished).await?;
        } else {
            for (call, update) in history.pending.iter().zip(updates) {
                events
                    .emit(
                        history
                            .scene
                            .event(ctx, &mut history.seq, call.id.clone(), update),
                    )
                    .await?;
            }
        }
        Ok(())
    }
}

impl Brain for Chat {
    fn open(&self, ctx: Ctx, input: Input<BrainInput>) -> Output<BrainEvent> {
        let client = self.clone();
        output(ctx.clone(), move |events| async move {
            let session = client
                .transcripts
                .sessions
                .lock()
                .await
                .entry(ctx.session_id.clone())
                .or_default()
                .clone();
            let mut input = Box::pin(input.peekable());
            let mut screen = None;
            while let Some(item) = input.next().await {
                let mut history = session.lock().await;
                history.enter(ctx.generation_id)?;
                let mut turn = match item {
                    BrainInput::Observation {
                        observation,
                        scene_revision,
                    } => {
                        screen = Some((observation, scene_revision));
                        continue;
                    }
                    BrainInput::Text(text) => {
                        if !history.pending.is_empty() {
                            return Err(ModelError::Protocol("Missing tool results".into()));
                        }
                        vec![json!({"role":"user","content":text})]
                    }
                    BrainInput::ToolResult { command_id, result } => {
                        let Some(answers) = history.tool_results(
                            &client.protocol,
                            command_id,
                            media::tool_result(result),
                        )?
                        else {
                            continue;
                        };
                        answers
                    }
                    BrainInput::Audio(_) => {
                        return Err(ModelError::Config(
                            "Transcribe audio before sending it to a chat model".into(),
                        ));
                    }
                };
                // A ready observation may follow its prompt. Prefer the last
                // preceding one and never wait on the next capture.
                if screen.is_none()
                    && let Some(Some(BrainInput::Observation { .. })) =
                        input.as_mut().peek().now_or_never()
                    && let Some(BrainInput::Observation {
                        observation,
                        scene_revision,
                    }) = input.next().await
                {
                    screen = Some((observation, scene_revision));
                }
                let mut scene = history.scene;
                if let Some((o, revision)) = screen.take() {
                    scene.observation_id = Some(o.observation_id);
                    scene.revision = revision;
                    client
                        .protocol
                        .attach_image(&mut turn, media::jpeg(o.frame, 512).await?)?;
                }
                client
                    .respond(&ctx, &mut history, turn, scene, &events)
                    .await?;
            }
            Ok(())
        })
    }
}
