//! Gemini Decisions API (`POST /v1beta/decisions`) evaluates typed `noul`,
//! `choice`, and `score` questions over shared multimodal input blocks.
use crate::models::{
    ModelError,
    decider::{Criteria, MATCH_LEVELS, candidate_id, questions},
    motor::vision::Http,
};
use serde_json::{Value, json};

pub(in crate::models) fn endpoint(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with("/decisions") {
        return base.to_owned();
    }
    if base.ends_with("/v1beta") {
        format!("{base}/decisions")
    } else {
        format!("{base}/v1beta/decisions")
    }
}

pub(in crate::models) fn input(text: String, images: Vec<String>) -> Value {
    let mut content = Vec::with_capacity(1 + images.len());
    content.push(json!({"type": "text", "text": text}));
    content.extend(images.into_iter().map(|image| {
        let data = image
            .strip_prefix("data:image/png;base64,")
            .unwrap_or(&image);
        json!({
            "type": "image",
            "data": data,
            "mime_type": "image/png"
        })
    }));
    Value::Array(content)
}

pub(in crate::models) async fn send(
    http: &Http,
    mut state: Value,
    images: Vec<String>,
) -> Result<Value, ModelError> {
    let mut named = serde_json::Map::new();
    for question in questions(&mut state)? {
        let mut item = json!({"instructions": question.instructions});
        match question.criteria {
            Criteria::Predicate => item["type"] = json!("noul"),
            Criteria::Choice(options) => {
                item["type"] = json!("choice");
                let mut criteria = serde_json::Map::new();
                for (i, label) in options.iter().enumerate() {
                    criteria.insert(candidate_id(i), label.clone());
                }
                item["criteria"] = Value::Object(criteria);
            }
            Criteria::Score => {
                item["type"] = json!("score");
                item["criteria"] = json!(MATCH_LEVELS);
            }
        }
        named.insert(question.name.to_owned(), item);
    }
    let body = json!({
        "model": http.model,
        "input": input(state.to_string(), images),
        "questions": Value::Object(named),
    });
    let response = http.post("", body).await?;
    if response
        .pointer("/prompt_feedback/block_reason")
        .is_some_and(|reason| !reason.is_null())
    {
        return Err(ModelError::Protocol(
            "Decision request blocked by input policy".into(),
        ));
    }
    if response.get("answers").and_then(Value::as_object).is_none() {
        return Err(ModelError::Protocol(
            "Expected decision answers object".into(),
        ));
    }
    Ok(response)
}
