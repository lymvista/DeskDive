//! Ask an installed agent which models its own account offers. No prompt is sent.
use super::{ShellError, ShellFailure::*, SpawnSpec, command};
use crate::{
    config::ShellProfile,
    connect::descriptor::ShellKind,
    subprocess::{ShellEvent, ShellLimits, ShellPipes, supervise_shell},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelChoice {
    pub id: String,
    pub name: String,
}

/// The ACP session option that selects a model, if the agent advertises one.
pub(super) fn option(session: &Value) -> Option<&Value> {
    let options = session["configOptions"].as_array()?;
    options.iter().find(|o| o["category"] == "model")
}

fn choices(kind: ShellKind, reply: &Value) -> Vec<ModelChoice> {
    let (list, id, name) = match kind {
        ShellKind::Claude => (reply["models"].as_array(), "value", "displayName"),
        ShellKind::Codex => (reply["data"].as_array(), "model", "displayName"),
        _ => match option(reply) {
            Some(option) => (option["options"].as_array(), "value", "name"),
            None => (
                reply["models"]["availableModels"].as_array(),
                "modelId",
                "name",
            ),
        },
    };
    // ACP agents can group their options, for example by provider.
    let flat = list.into_iter().flatten().flat_map(|item| {
        let group = item["options"].as_array();
        group.map_or(std::slice::from_ref(item), Vec::as_slice)
    });
    flat.filter(|m| m["hidden"] != true && m[id] != "default")
        .filter_map(|m| {
            let id = m[id].as_str().filter(|id| ShellProfile::valid_model(id))?;
            let name = m[name].as_str().unwrap_or(id);
            let name = name.chars().filter(|c| !c.is_control()).take(80).collect();
            Some(ModelChoice {
                id: id.into(),
                name,
            })
        })
        .take(100)
        .collect()
}

fn ask(
    kind: ShellKind,
    spec: SpawnSpec,
    cancel: CancellationToken,
) -> Result<Vec<ModelChoice>, ShellError> {
    let rpc = |id: u8, method: &str, params: Value| json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    let (first, then) = match kind {
        ShellKind::Claude => (
            json!({"type":"control_request","request_id":"models","request":{"subtype":"initialize"}}),
            vec![],
        ),
        ShellKind::Codex => (
            rpc(
                1,
                "initialize",
                json!({"clientInfo":{"name":"deskdive","version":env!("CARGO_PKG_VERSION")}}),
            ),
            vec![
                json!({"jsonrpc":"2.0","method":"initialized"}),
                rpc(2, "model/list", json!({})),
            ],
        ),
        _ => (
            rpc(
                1,
                "initialize",
                json!({"protocolVersion":1,"clientCapabilities":{}}),
            ),
            vec![rpc(
                2,
                "session/new",
                json!({"cwd":spec.cwd,"mcpServers":[]}),
            )],
        ),
    };
    let failed = |_| ShellError(ShellExited);
    let mut pipes = ShellPipes::spawn(spec.program, spec.args, spec.env, &spec.cwd, cancel.clone())
        .map_err(failed)?;
    pipes.json = true;
    let write = |pipes: &ShellPipes, frame: Value| {
        pipes
            .write(format!("{frame}\n").into_bytes(), false)
            .map_err(failed)
    };
    write(&pipes, first)?;
    let deadline = Instant::now() + ShellLimits::SETUP;
    while !cancel.is_cancelled() && Instant::now() < deadline {
        match pipes.read().map_err(failed)? {
            ShellEvent::Record(bytes) => {
                let frame: Value =
                    serde_json::from_slice(&bytes).map_err(|_| ShellProtocolError)?;
                if frame["type"] == "control_response" {
                    return Ok(choices(kind, &frame["response"]["response"]));
                }
                // An agent's own request can reuse our ID.
                if frame.get("method").is_some() {
                    continue;
                }
                if frame.get("error").is_some() {
                    return Err(ShellProtocolError.into());
                }
                if frame["id"] == 1 {
                    for next in &then {
                        write(&pipes, next.clone())?;
                    }
                } else if frame["id"] == 2 {
                    return Ok(choices(kind, &frame["result"]));
                }
            }
            ShellEvent::Exited(_) => return Err(ShellExited.into()),
            ShellEvent::Idle { .. } => thread::sleep(Duration::from_millis(5)),
            ShellEvent::Progress => {}
        }
    }
    Err(ShellTimeout.into())
}

/// An empty list means that the agent could not be asked or offers no choice.
pub(crate) async fn list(
    profile: ShellProfile,
    cwd: &Path,
    cancel: CancellationToken,
) -> Vec<ModelChoice> {
    let cwd = cwd.to_owned();
    supervise_shell(cancel, move |cancel| {
        ask(profile.kind, command::probe(&profile, cwd)?, cancel)
    })
    .await
    .unwrap_or_else(|_| Err(ShellExited.into()))
    .unwrap_or_else(|error| {
        tracing::warn!(code = error.0.code(), "agent_model_list_failed");
        Vec::new()
    })
}

#[test]
fn every_wire_shape_yields_ids_and_names() {
    let read = |kind, reply| {
        let list = choices(kind, &reply).into_iter();
        list.map(|m| format!("{}={}", m.id, m.name))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let claude = json!({"models":[{"value":"default","displayName":"Default"},{"value":"opus","displayName":"Opus"}]});
    assert_eq!(read(ShellKind::Claude, claude), "opus=Opus");
    let codex = json!({"data":[{"model":"a","displayName":"A"},{"model":"b","hidden":true},{"model":"--yolo"}]});
    assert_eq!(read(ShellKind::Codex, codex), "a=A");
    let select = |options| json!({"configOptions":[{"id":"mode","category":"mode"},{"id":"m","category":"model","options":options}]});
    let flat = json!([{"value":"x/1","name":"One"}]);
    assert_eq!(read(ShellKind::OpenCode, select(flat.clone())), "x/1=One");
    let grouped = select(json!([{"group":"x","name":"X","options":flat}]));
    assert_eq!(read(ShellKind::Gemini, grouped), "x/1=One");
    let older = json!({"models":{"availableModels":[{"modelId":"g","name":"G"}]}});
    assert_eq!(read(ShellKind::Agy, older), "g=G");
    assert_eq!(read(ShellKind::Custom, json!({"sessionId":"s"})), "");
}
