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
            let mut tool = json!({"type": "function", "strict": false});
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
        if let Some(reasoning) = message["responses_reasoning"].as_array() {
            for item in reasoning {
                if item["type"] != "reasoning" {
                    return Err(invalid_response());
                }
                items.push(item.clone());
            }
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

fn next_key(reply: &Reply) -> u64 {
    reply.calls.keys().max().map_or(0, |k| k + 1)
}

/// Merge a function_call item into `call`, rejecting identity or final
/// argument conflicts instead of silently overwriting streamed state.
fn absorb_call(
    call: &mut super::chat::Call,
    item: &Value,
    final_item: bool,
) -> Result<(), ModelError> {
    for (field, slot) in [
        ("id", &mut call.item_id),
        ("call_id", &mut call.id),
        ("name", &mut call.name),
    ] {
        if let Some(value) = item[field].as_str() {
            if !slot.is_empty() && slot != value {
                return Err(invalid_response());
            }
            *slot = value.to_owned();
        }
    }
    if let Some(arguments) = item["arguments"].as_str() {
        if !arguments.is_empty() {
            if !call.arguments.is_empty() && call.arguments != arguments {
                return Err(invalid_response());
            }
            call.arguments = arguments.to_owned();
        }
        if final_item {
            call.arguments_done = true;
        }
    }
    Ok(())
}

/// Resolve an argument delta/done record to its call. Bindings are
/// bidirectional: an unknown item_id, an unbound output_index, or a pair
/// that disagrees is an error, never a guess at another call.
fn bound_key(reply: &Reply, record: &Value) -> Result<u64, ModelError> {
    let item_id = record["item_id"].as_str();
    let output_index = record["output_index"].as_u64();
    if item_id.is_none() && output_index.is_none() {
        return Err(invalid_response());
    }
    let by_item = item_id.map(|id| {
        reply
            .calls
            .iter()
            .find(|(_, call)| call.item_id == id)
            .map(|(key, _)| *key)
    });
    let by_index = output_index.map(|index| {
        reply
            .calls
            .iter()
            .find(|(_, call)| call.output_index == Some(index))
            .map(|(key, _)| *key)
    });
    match (by_item, by_index) {
        (Some(Some(a)), Some(Some(b))) if a == b => Ok(a),
        (Some(Some(a)), None) => Ok(a),
        (None, Some(Some(b))) => Ok(b),
        _ => Err(invalid_response()),
    }
}

fn remember_reasoning(reply: &mut Reply, item: &Value) {
    if let Some(id) = item["id"].as_str()
        && let Some(existing) = reply
            .reasoning_items
            .iter_mut()
            .find(|old| old["id"].as_str() == Some(id))
    {
        *existing = item.clone();
        return;
    }
    reply.reasoning_items.push(item.clone());
}

/// Reconcile a final text snapshot with what streamed: fill gaps, never
/// duplicate, and reject a snapshot that contradicts the deltas.
fn absorb_snapshot(reply: &mut Reply, snapshot: &str) -> Result<(), ModelError> {
    if reply.text.is_empty() {
        reply.text.push_str(snapshot);
    } else if let Some(rest) = snapshot.strip_prefix(reply.text.as_str()) {
        reply.text.push_str(rest);
    } else if !reply.text.starts_with(snapshot) {
        return Err(invalid_response());
    }
    Ok(())
}

fn error_message(record: &Value) -> String {
    let error = if record["error"].is_object() {
        &record["error"]
    } else {
        &record["response"]["error"]
    };
    // Only sanitized diagnostic codes/types are surfaced. The free-form
    // message can echo credentials or private details, so it never is.
    for key in ["code", "type"] {
        if let Some(value) = error[key].as_str().filter(|v| {
            !v.is_empty()
                && v.len() <= 64
                && v.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        }) {
            return format!("Responses request failed: {value}");
        }
    }
    "Responses request failed".into()
}

/// Absorb one SSE record; returns true once the response is complete.
pub(super) fn absorb(reply: &mut Reply, record: &Value) -> Result<bool, ModelError> {
    match record["type"].as_str() {
        Some("response.output_text.delta" | "response.refusal.delta") => {
            let delta = record["delta"].as_str().ok_or_else(invalid_response)?;
            reply.text.push_str(delta);
        }
        Some("response.output_text.done" | "response.refusal.done") => {
            let text = record["text"]
                .as_str()
                .or_else(|| record["refusal"].as_str())
                .ok_or_else(invalid_response)?;
            absorb_snapshot(reply, text)?;
        }
        Some("response.reasoning_summary_text.delta" | "response.reasoning_text.delta") => {
            let delta = record["delta"].as_str().ok_or_else(invalid_response)?;
            reply.reasoning.get_or_insert_default().push_str(delta);
        }
        Some(kind @ ("response.output_item.added" | "response.output_item.done")) => {
            let item = &record["item"];
            match item["type"].as_str() {
                Some("function_call") => {
                    let output_index = record["output_index"]
                        .as_u64()
                        .ok_or_else(invalid_response)?;
                    let item_id = item["id"].as_str().ok_or_else(invalid_response)?;
                    let key = match reply
                        .calls
                        .iter()
                        .find(|(_, call)| {
                            call.output_index == Some(output_index) || call.item_id == item_id
                        })
                        .map(|(key, call)| (*key, call.output_index, call.item_id.clone()))
                    {
                        Some((key, bound_index, bound_item)) => {
                            if bound_index != Some(output_index) || bound_item != item_id {
                                return Err(invalid_response());
                            }
                            key
                        }
                        None => {
                            let key = next_key(reply);
                            reply.calls.entry(key).or_default().output_index = Some(output_index);
                            key
                        }
                    };
                    let call = reply.calls.get_mut(&key).expect("bound call");
                    absorb_call(call, item, kind == "response.output_item.done")?;
                }
                Some("reasoning") => remember_reasoning(reply, item),
                Some("message") if kind == "response.output_item.done" => {
                    if let Some(blocks) = item["content"].as_array() {
                        for block in blocks {
                            if let Some(text) =
                                block["text"].as_str().or_else(|| block["refusal"].as_str())
                            {
                                absorb_snapshot(reply, text)?;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Some("response.function_call_arguments.delta") => {
            let delta = record["delta"].as_str().ok_or_else(invalid_response)?;
            let key = bound_key(reply, record)?;
            let call = reply.calls.get_mut(&key).expect("bound call");
            if call.arguments_done {
                return Err(invalid_response());
            }
            call.arguments.push_str(delta);
        }
        Some("response.function_call_arguments.done") => {
            let key = bound_key(reply, record)?;
            let call = reply.calls.get_mut(&key).expect("bound call");
            if let Some(arguments) = record["arguments"].as_str() {
                if !call.arguments.is_empty() && call.arguments != arguments {
                    return Err(invalid_response());
                }
                call.arguments = arguments.to_owned();
            }
            call.arguments_done = true;
        }
        Some("response.completed") => {
            // A gateway that sends no deltas still reports the full output
            // here; match calls by identity, never by array position, and
            // only fill gaps so streamed text is never duplicated.
            if let Some(output) = record["response"]["output"].as_array() {
                for item in output {
                    match item["type"].as_str() {
                        Some("function_call") => {
                            let key = reply
                                .calls
                                .iter()
                                .find(|(_, call)| {
                                    (item["id"].as_str().is_some_and(|id| call.item_id == id))
                                        || (item["call_id"]
                                            .as_str()
                                            .is_some_and(|id| !id.is_empty() && call.id == id))
                                })
                                .map(|(key, _)| *key)
                                .unwrap_or_else(|| next_key(reply));
                            let call = reply.calls.entry(key).or_default();
                            absorb_call(call, item, true)?;
                        }
                        Some("reasoning") => remember_reasoning(reply, item),
                        Some("message") => {
                            if let Some(blocks) = item["content"].as_array() {
                                for block in blocks {
                                    if let Some(text) =
                                        block["text"].as_str().or_else(|| block["refusal"].as_str())
                                    {
                                        absorb_snapshot(reply, text)?;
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
