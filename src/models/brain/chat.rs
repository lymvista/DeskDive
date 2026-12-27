//! Message, tool and image formats for Chat, Messages and Ollama.
use super::{
    ModelError, ProfileConfig, anthropic, deepseek,
    history::HttpEpoch,
    media, ollama, openai_compat, trace,
    transport::{AttemptError, Transport, disable_thinking, invalid_response},
};
use crate::models::exchange::bounded::{Assistant, Client, Codec, Settings};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(in crate::models) type Chat = Client<Protocol>;

#[derive(Clone)]
pub(in crate::models) enum Protocol {
    DeepSeek(deepseek::Mode),
    OpenAI {
        effort: Option<String>,
        disable_thinking: bool,
    },
    Anthropic {
        thinking: anthropic::Thinking,
    },
    Ollama {
        think: Option<Value>,
    },
}

#[derive(Default)]
pub(in crate::models) struct Reply {
    pub text: String,
    pub reasoning: Option<String>,
    /// Private `reasoning` deltas, counted for the watchdog and never replayed.
    pub reasoning_bytes: usize,
    pub calls: BTreeMap<u64, Call>,
    pub blocks: BTreeMap<u64, anthropic::Block>,
    pub truncated: bool,
    pub protocol_error: Option<String>,
}

#[derive(Default)]
pub(in crate::models) struct Call {
    pub id: String,
    pub name: String,
    pub arguments: String,
    pub extra_content: Option<Value>,
}

impl Call {
    pub fn tool_bytes(&self) -> usize {
        self.id.len() + self.name.len() + self.arguments.len()
    }

    pub fn args(&self) -> Result<Value, ModelError> {
        trace::json("arguments", Some(self), self.arguments.len(), || {
            serde_json::from_str(&self.arguments)
        })
        .map_err(|_| invalid_response())
    }
}

impl Chat {
    pub(in crate::models) fn new_with_motor(
        profile: &ProfileConfig,
        api_key: Option<&str>,
        motor: super::MotorMode,
        vision: media::Vision,
    ) -> Result<Self, ModelError> {
        let protocol = match profile.adapter.as_str() {
            "deepseek-chat" => Protocol::DeepSeek(deepseek::Mode::new(profile)),
            "openai-compat" | "cerebras" => {
                let effort = profile
                    .reasoning_effort
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                Protocol::OpenAI {
                    effort,
                    disable_thinking: disable_thinking(profile),
                }
            }
            "anthropic" => Protocol::Anthropic {
                thinking: anthropic::thinking(profile)?,
            },
            "ollama" => Protocol::Ollama {
                think: ollama::think(profile)?,
            },
            _ => return Err(ModelError::Config("Unknown brain adapter".into())),
        };
        let header = if matches!(protocol, Protocol::Anthropic { .. }) {
            "x-api-key"
        } else {
            "authorization"
        };
        if matches!(
            profile.adapter.as_str(),
            "cerebras" | "anthropic" | "ollama"
        ) && profile.model_id().is_none()
        {
            return Err(ModelError::Config(format!(
                "{} requires a model",
                profile.adapter
            )));
        }
        let transport = Transport::new(profile.endpoint_url()?, api_key, header)?;
        Self::create(protocol, transport, profile, motor, vision)
    }
}

impl Codec for Protocol {
    type Reply = Reply;
    const CHAT: bool = true;

    fn drain_usage(&self) -> bool {
        !matches!(self, Self::Anthropic { .. } | Self::Ollama { .. })
    }
    fn user(&self, text: &str) -> Value {
        json!({"role":"user","content":text})
    }
    fn answers(&self, items: Vec<Value>) -> Vec<Value> {
        if matches!(self, Self::Anthropic { .. }) {
            vec![json!({"role":"user","content":items})]
        } else {
            items
        }
    }
    fn answer(&self, call: &Call, result: &Value) -> Value {
        match self {
            Protocol::Anthropic { .. } => {
                json!({"type":"tool_result","tool_use_id":call.id,"content":result.to_string()})
            }
            Protocol::Ollama { .. } => {
                json!({"role":"tool","tool_name":call.name,"content":result.to_string()})
            }
            _ => json!({"role":"tool","tool_call_id":call.id,"content":result.to_string()}),
        }
    }

    fn attach_image(
        &self,
        turn: &mut Vec<Value>,
        data: &str,
        detail: &str,
    ) -> Result<(), ModelError> {
        let last = turn.last_mut().ok_or_else(invalid_response)?;
        let part = match self {
            Self::Ollama { .. } => {
                last["images"] = json!([data]);
                return Ok(());
            }
            Self::Anthropic { .. } => json!({"type":"image","source":{
                "type":"base64","media_type":"image/jpeg","data":data
            }}),
            Self::DeepSeek(_) | Self::OpenAI { .. } => json!({"type":"image_url","image_url":{
                "url":format!("data:image/jpeg;base64,{data}"),"detail":detail
            }}),
        };
        // Chat Completions only permits text on tools, while DeepSeek
        // supports an image part directly alongside the tool result.
        if matches!(self, Self::OpenAI { .. }) && last["role"] == "tool" {
            turn.push(json!({"role":"user","content":[part]}));
        } else if let Some(blocks) = last["content"].as_array_mut() {
            blocks.push(part);
        } else {
            let text = last["content"].take();
            last["content"] = json!([{"type":"text","text":text},part]);
        }
        Ok(())
    }

    fn request(
        &self,
        cfg: &Settings,
        declarations: Vec<Value>,
        epoch: &HttpEpoch,
        messages: Vec<Value>,
    ) -> Result<reqwest::RequestBuilder, ModelError> {
        let mut payload = json!({"stream":true});
        payload["messages"] = Value::Array(messages);
        if let Some(model) = &cfg.model {
            payload["model"] = json!(model);
        }
        if !epoch.prefix.is_empty() {
            payload["messages"]
                .as_array_mut()
                .unwrap()
                .insert(0, json!({"role":"user","content":epoch.prefix}));
        }
        let path = match self {
            Self::Anthropic { thinking } => {
                return Ok(anthropic::request(
                    &cfg.transport,
                    payload,
                    declarations,
                    *thinking,
                    cfg.cache.anthropic_breakpoint == Some(true),
                ));
            }
            Self::Ollama { think } => {
                if let Some(keep) = &cfg.cache.keep_alive {
                    payload["keep_alive"] = json!(keep);
                }
                if let Some(think) = think {
                    payload["think"] = think.clone();
                }
                "/api/chat"
            }
            Self::OpenAI {
                disable_thinking,
                effort,
            } => {
                if *disable_thinking {
                    payload["chat_template_kwargs"] = json!({"enable_thinking":false});
                }
                if let Some(effort) = effort {
                    payload["reasoning_effort"] = json!(effort);
                }
                openai_compat::cache(&mut payload, &cfg.cache);
                payload["stream_options"] = json!({"include_usage":true});
                "/chat/completions"
            }
            Self::DeepSeek(mode) => {
                mode.configure(&mut payload);
                "/chat/completions"
            }
        };
        payload["tools"] = declarations
            .into_iter()
            .map(|f| json!({"type":"function","function":f}))
            .collect();
        Ok(cfg.transport.post(path).json(&payload))
    }

    fn absorb(&self, reply: &mut Reply, record: Value) -> Result<bool, AttemptError> {
        let offset = reply.text.len();
        let done = match self {
            Self::Anthropic { .. } => anthropic::absorb(reply, &record)?,
            Self::Ollama { .. } => ollama::absorb(reply, &record)?,
            _ => openai_compat::absorb(reply, &record)?,
        };
        if reply.truncated {
            reply.text.truncate(offset);
        }
        Ok(done)
    }

    fn text(reply: &Reply) -> &str {
        &reply.text
    }
    fn tool_bytes(reply: &Reply) -> usize {
        reply.calls.values().map(Call::tool_bytes).sum()
    }
    fn reasoning_bytes(reply: &Reply) -> usize {
        reply.reasoning_bytes
            + reply.reasoning.as_deref().map_or(0, str::len)
            + reply
                .blocks
                .values()
                .map(|block| match block {
                    anthropic::Block::Thinking { thinking, .. } => thinking.len(),
                    _ => 0,
                })
                .sum::<usize>()
    }
    fn finish(&self, reply: Reply, completed: bool, done: bool) -> Result<Assistant, ModelError> {
        if reply.truncated {
            return Err(ModelError::Protocol("Incomplete chat completion".into()));
        }
        if let Some(error) = &reply.protocol_error {
            return Err(ModelError::Protocol(error.clone()));
        }
        if !(completed || (done && (!reply.text.is_empty() || !reply.calls.is_empty()))) {
            return Err(ModelError::Protocol(
                "Chat stream ended before completion".into(),
            ));
        }
        let mut assistant = match self {
            Self::Anthropic { .. } => anthropic::assistant(&reply)?,
            Self::Ollama { .. } => ollama::assistant(&reply)?,
            _ => openai_compat::assistant(&reply),
        };
        if let Self::DeepSeek(mode) = self {
            mode.remember(&mut assistant, reply.reasoning)?;
        }
        Ok(Assistant {
            text: reply.text,
            calls: reply.calls.into_values().collect(),
            items: vec![assistant],
        })
    }
}

#[test]
fn ollama_and_anthropic_thinking_advance_only_private_progress() {
    let mut local = Reply::default();
    let mut signed = Reply::default();
    for (chunk, bytes) in [("a", 1), ("", 1), ("β", 3)] {
        ollama::absorb(
            &mut local,
            &json!({"message":{"thinking":chunk},"done":false}),
        )
        .unwrap();
        anthropic::absorb(
            &mut signed,
            &json!({"type":"content_block_delta","index":0,
            "delta":{"type":"thinking_delta","thinking":chunk}}),
        )
        .unwrap();
        for reply in [&local, &signed] {
            assert_eq!(Protocol::reasoning_bytes(reply), bytes);
            assert!(Protocol::text(reply).is_empty());
        }
    }
}

#[test]
fn compatible_reasoning_advances_only_private_progress() {
    let mut reply = Reply::default();
    for (delta, bytes) in [
        (json!({"reasoning":"a"}), 1),
        (json!({"reasoning":""}), 1),
        (json!({"reasoning":null}), 1),
        (json!({"reasoning_content":null,"reasoning":"β"}), 3),
        (json!({"reasoning_content":"","reasoning":"c"}), 4),
    ] {
        openai_compat::absorb(&mut reply, &json!({"choices":[{"delta":delta}]})).unwrap();
        assert_eq!(Protocol::reasoning_bytes(&reply), bytes);
        assert!(Protocol::text(&reply).is_empty());
    }
}

#[test]
fn deepseek_replays_only_its_own_reasoning_field() {
    let codec = Protocol::DeepSeek(deepseek::Mode::Reasoning {
        effort: "low".into(),
    });
    let finish = |delta: Value| {
        let mut reply = Reply::default();
        let record = json!({"choices":[{"finish_reason":"stop","delta":delta}]});
        openai_compat::absorb(&mut reply, &record).unwrap();
        codec.finish(reply, true, true)
    };
    let both = finish(json!({"content":"ok","reasoning_content":"own","reasoning":"other"}));
    assert_eq!(
        both.unwrap().items,
        [json!({"role":"assistant","content":"ok","reasoning_content":"own"})]
    );
    assert!(matches!(
        finish(json!({"content":"ok","reasoning":"other"})),
        Err(ModelError::Protocol(message)) if message == "Missing DeepSeek reasoning_content"
    ));
}
