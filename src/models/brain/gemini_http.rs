//! Gemini generateContent uses ordered Parts. Replay the model's original
//! parts, including any thought signatures, when returning function results.
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    ModelError, MotorMode, ProfileConfig,
    chat::Call,
    history::HttpEpoch,
    media::Vision,
    tools::strip_additional_properties,
    transport::{AttemptError, Transport, invalid_response},
};
use crate::models::exchange::bounded::{Assistant, Client, Codec, Settings};

pub(crate) const OPERATIONAL: bool = true;

pub(in crate::models) type GeminiHttp = Client<Gemini>;
#[derive(Clone)]
pub(in crate::models) struct Gemini {
    generation: Value,
}

/// Live supplies its media defaults. An empty HTTP config is omitted entirely.
pub(in crate::models) fn generation_config(
    profile: &ProfileConfig,
    live: Option<Vision>,
) -> Result<Value, ModelError> {
    let mut config = if let Some(vision) = live {
        super::gemini_live::generation_config(vision)?
    } else {
        if profile.voice.is_some() {
            return Err(ModelError::Config("Gemini voice requires Live".into()));
        }
        json!({})
    };
    if let Some(voice) = &profile.voice {
        if voice.trim().is_empty() || voice.chars().any(char::is_control) {
            return Err(ModelError::Config("Invalid Gemini voice".into()));
        }
        config["speechConfig"] =
            json!({"voiceConfig":{"prebuiltVoiceConfig":{"voiceName":voice.trim()}}});
    }
    for (name, value, max) in [
        ("temperature", profile.temperature, 2.),
        ("topP", profile.top_p, 1.),
    ] {
        if let Some(value) = value {
            if !(0.0..=max).contains(&value) {
                return Err(ModelError::Config(format!("Invalid Gemini {name}")));
            }
            config[name] = json!(value);
        }
    }
    let level = profile
        .reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase);
    if profile.thinking_budget.is_some() && level.is_some() {
        return Err(ModelError::Config(
            "Cannot combine thinking_budget with reasoning_effort".into(),
        ));
    }
    if let Some(level) = level {
        if level == "NONE" {
            if profile.thinking == Some(true) {
                return Err(ModelError::Config("Invalid Gemini reasoning_effort".into()));
            }
            config["thinkingConfig"] = json!({"thinkingBudget":0});
        } else {
            if (profile.thinking == Some(false) && level != "MINIMAL")
                || !matches!(
                    level.as_str(),
                    "MINIMAL" | "LOW" | "MEDIUM" | "HIGH" | "XHIGH"
                )
            {
                return Err(ModelError::Config("Invalid Gemini reasoning_effort".into()));
            }
            config["thinkingConfig"] = json!({"thinkingLevel":level});
        }
    } else if let Some(budget) = profile
        .thinking_budget
        .or_else(|| profile.thinking.map(|on| if on { -1 } else { 0 }))
    {
        if budget < -1
            || profile
                .thinking
                .is_some_and(|enabled| enabled != (budget != 0))
        {
            return Err(ModelError::Config("Invalid Gemini thinking_budget".into()));
        }
        config["thinkingConfig"] = json!({"thinkingBudget":budget});
    }
    Ok(config)
}

pub(in crate::models) fn endpoint(base: &str, model: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with(":generateContent") {
        return base.to_owned();
    }
    let model = model.strip_prefix("models/").unwrap_or(model);
    let version = if base.ends_with("/v1beta") || base.ends_with("/v1") {
        ""
    } else {
        "/v1beta"
    };
    format!("{base}{version}/models/{model}:generateContent")
}

impl GeminiHttp {
    pub(in crate::models) fn new(
        profile: &ProfileConfig,
        key: Option<&str>,
        motor: MotorMode,
        vision: Vision,
    ) -> Result<Self, ModelError> {
        let (codec, transport) = Self::wire(profile, key)?;
        Self::create(codec, transport, profile, motor, vision)
    }

    pub(in crate::models) fn wire(
        profile: &ProfileConfig,
        key: Option<&str>,
    ) -> Result<(Gemini, Transport), ModelError> {
        let model = profile
            .model_id()
            .ok_or_else(|| ModelError::Config("Gemini HTTP requires a model".into()))?;
        let url = endpoint(profile.endpoint_url()?, &model);
        let transport = Transport::new(&url, key, "x-goog-api-key")?;
        Ok((
            Gemini {
                generation: generation_config(profile, None)?,
            },
            transport,
        ))
    }
}

#[derive(Default)]
pub(in crate::models) struct Reply {
    text: String,
    calls: Vec<Call>,
    parts: Vec<Value>,
}

impl Codec for Gemini {
    type Reply = Reply;

    fn user(&self, text: &str) -> Value {
        json!({"role":"user","parts":[{"text":text}]})
    }
    fn attach_image(&self, turn: &mut Vec<Value>, data: &str, _: &str) -> Result<(), ModelError> {
        let last = turn.last_mut().ok_or_else(invalid_response)?;
        last["parts"]
            .as_array_mut()
            .ok_or_else(invalid_response)?
            .push(json!({"inlineData":{"mimeType":"image/jpeg","data":data}}));
        Ok(())
    }

    fn answer(&self, call: &Call, result: &Value) -> Value {
        let mut response = json!({"name":call.name,"response":{"result":result}});
        if let Some(id) = &call.extra_content {
            response["id"] = id.clone();
        }
        json!({"functionResponse":response})
    }
    fn answers(&self, parts: Vec<Value>) -> Vec<Value> {
        vec![json!({"role":"user","parts":parts})]
    }

    fn request(
        &self,
        cfg: &Settings,
        mut tools: Vec<Value>,
        epoch: &HttpEpoch,
        messages: Vec<Value>,
    ) -> Result<reqwest::RequestBuilder, ModelError> {
        for tool in &mut tools {
            strip_additional_properties(tool);
        }
        let mut body = json!({});
        if self.generation.as_object().is_some_and(|c| !c.is_empty()) {
            body["generationConfig"] = self.generation.clone();
        }
        if !tools.is_empty() {
            body["tools"] = json!([{"functionDeclarations":tools}]);
        }
        body["contents"] = Value::Array(messages);
        if cfg.cached_prefix {
            let base =
                super::base_instructions(cfg.motor, epoch.mode(), body.get("tools").is_some());
            body["systemInstruction"] = json!({"parts":[{"text":base}]});
        } else if !epoch.prefix.is_empty() {
            body["systemInstruction"] = json!({"parts":[{"text":epoch.prefix}]});
        }
        Ok(cfg.transport.post("").json(&body))
    }

    fn absorb(&self, reply: &mut Reply, mut record: Value) -> Result<bool, AttemptError> {
        let candidate = record
            .pointer_mut("/candidates/0")
            .ok_or_else(invalid_response)?;
        if let Some(reason) = candidate["finishReason"].as_str()
            && reason != "STOP"
        {
            return Err(ModelError::Protocol("Incomplete Gemini response".into()).into());
        }
        let parts = candidate["content"]["parts"]
            .as_array_mut()
            .ok_or_else(invalid_response)?;
        for part in parts.drain(..) {
            if let Some(function) = part.get("functionCall") {
                let id = function.get("id").and_then(Value::as_str);
                reply.calls.push(Call {
                    id: id
                        .map(str::to_owned)
                        .unwrap_or_else(|| Uuid::new_v4().to_string()),
                    name: function["name"]
                        .as_str()
                        .ok_or_else(invalid_response)?
                        .into(),
                    arguments: function
                        .get("args")
                        .map_or_else(|| "{}".into(), Value::to_string),
                    extra_content: id.map(|s| json!(s)),
                });
            } else if part["thought"] != true
                && let Some(text) = part["text"].as_str()
            {
                reply.text.push_str(text);
            }
            reply.parts.push(part);
        }
        Ok(true)
    }

    fn text(reply: &Reply) -> &str {
        &reply.text
    }
    fn finish(&self, reply: Reply, completed: bool, _: bool) -> Result<Assistant, ModelError> {
        if !completed || (reply.text.is_empty() && reply.calls.is_empty()) {
            return Err(invalid_response());
        }
        Ok(Assistant {
            text: reply.text,
            calls: reply.calls,
            items: vec![json!({"role":"model","parts":reply.parts})],
        })
    }
}

#[tokio::test]
async fn replay_keeps_signed_parts_in_order_and_one_inline_image() {
    let parts = json!([{"thought":true,"thoughtSignature":"opaque"},{"text":"ok"}]);
    let body = crate::models::exchange::bounded::tests::two_frames(
        "gemini-http",
        &[json!({"candidates":[{"finishReason":"STOP","content":{"parts":parts}}]})],
    )
    .await;
    let contents = &body["contents"];
    assert_eq!(contents[0]["parts"], json!([{"text":"first"}]));
    assert_eq!(contents[1]["parts"], parts);
    assert!(contents[2]["parts"][1]["inlineData"]["data"].is_string());
}

#[test]
fn generation_defaults_and_live_only_voice_are_validated_before_transport() {
    let mut profile = ProfileConfig::default();
    assert_eq!(generation_config(&profile, None).unwrap(), json!({}));
    assert_eq!(
        generation_config(&profile, Some(Vision::default())).unwrap(),
        json!({"responseModalities":["AUDIO"],"mediaResolution":"MEDIA_RESOLUTION_HIGH"})
    );
    profile.thinking = Some(false);
    assert_eq!(
        generation_config(&profile, None).unwrap()["thinkingConfig"],
        json!({"thinkingBudget":0})
    );
    profile.voice = Some("Puck".into());
    assert!(generation_config(&profile, None).is_err());
    profile.voice = Some(" ".into());
    assert!(generation_config(&profile, Some(Vision::default())).is_err());
    profile.voice = None;
    profile.thinking = None;
    profile.reasoning_effort = Some("low".into());
    profile.thinking_budget = Some(512);
    assert!(generation_config(&profile, Some(Vision::default())).is_err());
    profile.thinking_budget = None;
    profile.temperature = Some(f32::NAN);
    assert!(generation_config(&profile, None).is_err());

    // reasoning_effort = "none" maps to thinkingBudget = 0 and composes with thinking = false.
    let mut none_profile = ProfileConfig::default();
    none_profile.reasoning_effort = Some("none".into());
    assert_eq!(
        generation_config(&none_profile, None).unwrap()["thinkingConfig"],
        json!({"thinkingBudget":0})
    );
    none_profile.thinking = Some(false);
    assert_eq!(
        generation_config(&none_profile, None).unwrap()["thinkingConfig"],
        json!({"thinkingBudget":0})
    );
    none_profile.thinking = Some(true);
    assert!(generation_config(&none_profile, None).is_err());

    // thinking = false + reasoning_effort = "minimal" is valid for Gemini models that
    // reject thinkingBudget = 0 and require thinkingLevel = "MINIMAL".
    let mut minimal_profile = ProfileConfig::default();
    minimal_profile.thinking = Some(false);
    minimal_profile.reasoning_effort = Some("minimal".into());
    assert_eq!(
        generation_config(&minimal_profile, None).unwrap()["thinkingConfig"],
        json!({"thinkingLevel":"MINIMAL"})
    );
    minimal_profile.reasoning_effort = Some("low".into());
    assert!(generation_config(&minimal_profile, None).is_err());
}
