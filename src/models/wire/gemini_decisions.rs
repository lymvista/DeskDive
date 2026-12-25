//! Gemini Decisions API evaluates typed questions over shared multimodal input
//! at `POST /v1beta/decisions` using `x-goog-api-key` authentication.
use crate::models::{
    ModelError,
    decider::{Criteria, MATCH_LEVELS, candidate_id, questions},
    motor::vision::Http,
};
use serde_json::{Value, json};

fn image_block(url: String) -> Result<Value, ModelError> {
    let rest = url
        .strip_prefix("data:")
        .ok_or_else(|| ModelError::Config("Expected inline data URL for decision image".into()))?;
    let (meta, data) = rest
        .split_once(',')
        .ok_or_else(|| ModelError::Config("Invalid inline data URL for decision image".into()))?;
    let mime_type = meta
        .strip_suffix(";base64")
        .filter(|m| !m.is_empty())
        .ok_or_else(|| ModelError::Config("Expected base64 data URL for decision image".into()))?;
    Ok(json!({
        "type": "image",
        "data": data,
        "mime_type": mime_type,
    }))
}

pub(in crate::models) fn input(text: String, images: Vec<String>) -> Result<Value, ModelError> {
    let mut content = vec![json!({"type": "text", "text": text})];
    for url in images {
        content.push(image_block(url)?);
    }
    Ok(Value::Array(content))
}

pub(in crate::models) async fn send(
    http: &Http,
    mut state: Value,
    images: Vec<String>,
) -> Result<Value, ModelError> {
    let mut named = json!({});
    for question in questions(&mut state)? {
        let mut item = json!({"instructions": question.instructions});
        match question.criteria {
            Criteria::Predicate => item["type"] = json!("noul"),
            Criteria::Choice(options) => {
                item["type"] = json!("choice");
                let mut criteria = json!({});
                for (i, label) in options.iter().enumerate() {
                    criteria[candidate_id(i)] = label.clone().into();
                }
                item["criteria"] = criteria;
            }
            Criteria::Score => {
                item["type"] = json!("score");
                item["criteria"] = json!(MATCH_LEVELS);
            }
        }
        named[question.name] = item;
    }
    let body = json!({
        "model": http.model,
        "input": input(state.to_string(), images)?,
        "questions": named,
    });
    http.post("/v1beta/decisions", body).await
}
