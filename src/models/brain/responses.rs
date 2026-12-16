//! OpenAI Responses API framing (`POST /responses`, SSE) for gateways that
//! reject Chat Completions. History stays in its Chat Completions shape and
//! is converted per request, so transcripts never mix wire formats.
use serde_json::{Value, json};

use super::{ModelError, chat::Reply, tools, transport::invalid_response};

/// Flattened function declarations: Responses tools carry `name`,
/// `description` and `parameters` at the top level, not nested.
pub(super) fn declarations() -> Vec<Value> {
    tools::declarations()
        .into_iter()
        .map(|function| {
            let mut tool = json!({"type": "function"});
            for key in ["name", "description", "parameters"] {
                if let Some(value) = function.get(key) {
                    tool[key] = value.clone();
                }
            }
            tool
        })
        .collect()
}

fn text_part(role: &str, text: &str) -> Value {
    if role == "assistant" {
        json!({"type": "output_text", "text": text})
    } else {
        json!({"type": "input_text", "text": text})
    }
}

/// Convert Chat Completions-shaped history into Responses `input` items.
pub(super) fn input(messages: &[Value]) -> Result<Vec<Value>, ModelError> {
    let mut items = Vec::new();
    for message in messages {
        let role = message["role"].as_str().ok_or_else(invalid_response)?;
        if role == "tool" {
            let call_id = message["tool_call_id"]
                .as_str()
                .ok_or_else(invalid_response)?;
            let output = message["content"].as_str().unwrap_or_default();
            items.push(json!({
                "type": "function_call_output",
                "call_id": call_id,
                "output": output,
            }));
            continue;
        }
        let mut parts = Vec::new();
        match &message["content"] {
            Value::String(text) if !text.is_empty() => parts.push(text_part(role, text)),
            Value::Array(blocks) => {
                for block in blocks {
                    match block["type"].as_str() {
                        Some("text" | "input_text" | "output_text") => {
                            let text = block["text"].as_str().ok_or_else(invalid_response)?;
                            parts.push(text_part(role, text));
                        }
                        Some("image_url") => {
                            let url = block["image_url"]["url"]
                                .as_str()
                                .ok_or_else(invalid_response)?;
                            parts.push(json!({"type": "input_image", "image_url": url}));
                        }
                        Some("input_image") => parts.push(block.clone()),
                        _ => return Err(invalid_response()),
                    }
                }
            }
            Value::String(_) | Value::Null => {}
            _ => return Err(invalid_response()),
        }
        if !parts.is_empty() {
            items.push(json!({"role": role, "content": parts}));
        }
        if let Some(calls) = message["tool_calls"].as_array() {
            for call in calls {
                let function = &call["function"];
                items.push(json!({
                    "type": "function_call",
                    "call_id": call["id"].as_str().ok_or_else(invalid_response)?,
                    "name": function["name"].as_str().ok_or_else(invalid_response)?,
                    "arguments": function["arguments"].as_str().unwrap_or("{}"),
                }));
            }
        }
    }
    Ok(items)
}

fn absorb_call(reply: &mut Reply, index: u64, item: &Value) {
    let call = reply.calls.entry(index).or_default();
    if let Some(id) = item["id"].as_str() {
        call.item_id = id.to_owned();
    }
    if let Some(call_id) = item["call_id"].as_str() {
        call.id = call_id.to_owned();
    }
    if let Some(name) = item["name"].as_str() {
        call.name = name.to_owned();
    }
    if let Some(arguments) = item["arguments"].as_str()
        && !arguments.is_empty()
    {
        call.arguments = arguments.to_owned();
    }
}

fn call_index(reply: &Reply, record: &Value) -> Option<u64> {
    if let Some(item_id) = record["item_id"].as_str()
        && let Some((index, _)) = reply.calls.iter().find(|(_, call)| call.item_id == item_id)
    {
        return Some(*index);
    }
    record["output_index"].as_u64()
}

fn error_message(record: &Value) -> String {
    let error = if record["error"].is_object() {
        &record["error"]
    } else {
        &record["response"]["error"]
    };
    for key in ["code", "type", "message"] {
        if let Some(value) = error[key].as_str().filter(|v| !v.is_empty()) {
            return format!("Responses request failed: {value}");
        }
    }
    "Responses request failed".into()
}

/// Absorb one SSE record; returns true once the response is complete.
pub(super) fn absorb(reply: &mut Reply, record: &Value) -> Result<bool, ModelError> {
    match record["type"].as_str() {
        Some("response.output_text.delta") => {
            let delta = record["delta"].as_str().ok_or_else(invalid_response)?;
            reply.text.push_str(delta);
        }
        Some("response.reasoning_summary_text.delta" | "response.reasoning_text.delta") => {
            let delta = record["delta"].as_str().ok_or_else(invalid_response)?;
            reply.reasoning.get_or_insert_default().push_str(delta);
        }
        Some("response.output_item.added" | "response.output_item.done") => {
            let item = &record["item"];
            if item["type"] == "function_call" {
                let index = record["output_index"]
                    .as_u64()
                    .unwrap_or(reply.calls.len() as u64);
                absorb_call(reply, index, item);
            }
        }
        Some("response.function_call_arguments.delta") => {
            let delta = record["delta"].as_str().ok_or_else(invalid_response)?;
            let index = call_index(reply, record).unwrap_or(reply.calls.len() as u64);
            reply
                .calls
                .entry(index)
                .or_default()
                .arguments
                .push_str(delta);
        }
        Some("response.function_call_arguments.done") => {
            if let Some(arguments) = record["arguments"].as_str()
                && let Some(index) = call_index(reply, record)
            {
                reply.calls.entry(index).or_default().arguments = arguments.to_owned();
            }
        }
        Some("response.completed") => {
            // A gateway that sends no deltas still reports the full output
            // here; only fill gaps so streamed text is never duplicated.
            if let Some(output) = record["response"]["output"].as_array() {
                for (position, item) in output.iter().enumerate() {
                    match item["type"].as_str() {
                        Some("function_call") => {
                            let index = position as u64;
                            if reply.calls.get(&index).is_none_or(|c| c.id.is_empty()) {
                                absorb_call(reply, index, item);
                            }
                        }
                        Some("message") if reply.text.is_empty() => {
                            if let Some(blocks) = item["content"].as_array() {
                                for block in blocks {
                                    if let Some(text) = block["text"].as_str() {
                                        reply.text.push_str(text);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            return Ok(true);
        }
        Some("response.failed" | "response.incomplete" | "error") => {
            return Err(ModelError::Protocol(error_message(record)));
        }
        // Lifecycle and part-boundary records carry no reply content.
        _ => {}
    }
    Ok(false)
}
