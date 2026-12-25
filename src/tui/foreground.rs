//! The Live tab only reads the terminal reply of a turn it started.
use super::*;
use crate::{
    config::{PromptTarget, shell::ProfileId},
    control::{CommandOrigin, CommandOutcome, ControlHandle, SurfaceKind},
    daemon::{ShellRequest, ShellStatus},
    overlay::{
        AssistantReply,
        foreground::{shell_notice, target, target_key},
    },
};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct LivePrompt {
    picker: Option<usize>,
    pub(super) editor: Option<Editor>,
    pending: Option<Pending>,
    reply: Option<AssistantReply>,
}

enum Pending {
    Selecting,
    Starting(Uuid),
    Awaiting(Uuid),
    Reading(Uuid),
}

fn shell(status: &DaemonStatus) -> Option<&ShellStatus> {
    if !status.shell_v1
        || status
            .session
            .supervision
            .as_ref()
            .is_some_and(|s| s.surface != SurfaceKind::Native)
    {
        return None;
    }
    status.shell.as_ref()
}

impl LivePrompt {
    pub(super) fn modal(&self) -> bool {
        self.picker.is_some() || self.editor.is_some()
    }

    pub(super) fn sync(&mut self, old: Option<&DaemonStatus>, current: &DaemonStatus) {
        let same = old.is_some_and(|previous| {
            previous.instance == current.instance
                && previous.session.session_id == current.session.session_id
                && shell(previous).map(|s| &s.selected) == shell(current).map(|s| &s.selected)
        });
        if !same
            || shell(current).is_none()
            || matches!(
                current.session.state,
                SessionState::Paused | SessionState::Terminated
            )
        {
            *self = Self::default();
        } else if !matches!(
            current.session.state,
            SessionState::Ready | SessionState::Listening
        ) || shell(current).is_some_and(|s| s.phase != "idle")
        {
            self.editor = None;
            self.picker = None;
            self.reply = None;
        }
    }

    pub(super) fn read(&mut self) -> Option<IpcRequest> {
        let Some(Pending::Awaiting(request_id)) = self.pending else {
            return None;
        };
        self.pending = Some(Pending::Reading(request_id));
        Some(IpcRequest::Shell(ShellRequest::Read { request_id }))
    }

    pub(super) fn receive(
        &mut self,
        req: &ShellRequest,
        result: &io::Result<IpcResponse>,
    ) -> Option<K> {
        match req {
            ShellRequest::Start { request_id, .. } => {
                if !matches!(self.pending, Some(Pending::Starting(id)) if id == *request_id) {
                    return None;
                }
                // A lost acknowledgement permits only Read, never a second Start.
                if matches!(result, Ok(IpcResponse::Accepted) | Err(_)) {
                    self.pending = Some(Pending::Awaiting(*request_id));
                    return None;
                }
                self.pending = None;
            }
            ShellRequest::Read { request_id } => {
                if !matches!(self.pending, Some(Pending::Reading(id)) if id == *request_id) {
                    return None;
                }
                self.pending = None;
                match result {
                    Ok(IpcResponse::Shell {
                        outcome: None,
                        text: None,
                        error: None,
                    }) => {
                        self.pending = Some(Pending::Awaiting(*request_id));
                        return None;
                    }
                    Ok(IpcResponse::Shell {
                        outcome:
                            Some(
                                CommandOutcome::Completed
                                | CommandOutcome::Planned
                                | CommandOutcome::AppliedUnverified,
                            ),
                        text: None,
                        error: None,
                    }) => return None,
                    Ok(response @ IpcResponse::Shell { .. }) => {
                        self.reply = AssistantReply::from_response(response);
                        return self.reply.is_none().then_some(K::ActivityFailed);
                    }
                    _ => {}
                }
            }
            ShellRequest::Select { .. } => {
                if !matches!(self.pending, Some(Pending::Selecting)) {
                    return None;
                }
                if matches!(result, Ok(IpcResponse::Accepted)) {
                    // Wait for StatusCurrent before accepting another prompt.
                    self.reply = None;
                    return None;
                }
                self.pending = None;
            }
            _ => {}
        }
        Some(match result {
            Ok(IpcResponse::Busy { .. }) => K::TuiBusy,
            Ok(IpcResponse::Error { code, .. }) if code == "shell_busy" => K::TuiBusy,
            Err(e) if e.kind() == io::ErrorKind::TimedOut => K::TuiTimedOut,
            _ => K::TuiUnavailable,
        })
    }
}

#[test]
fn lost_ack_reads_only_its_own_terminal_reply_without_retrying_start() {
    let request_id = Uuid::new_v4();
    let mut live = LivePrompt {
        pending: Some(Pending::Starting(request_id)),
        ..Default::default()
    };
    let start = ShellRequest::Start {
        request_id,
        prompt: "question".into(),
    };
    assert_eq!(
        live.receive(&start, &Err(io::ErrorKind::TimedOut.into())),
        None
    );
    let read = ShellRequest::Read { request_id };
    assert_eq!(live.read(), Some(IpcRequest::Shell(read.clone())));
    assert_eq!(live.read(), None);
    live.receive(
        &read,
        &Ok(IpcResponse::Shell {
            outcome: None,
            text: None,
            error: None,
        }),
    );
    assert_eq!(live.read(), Some(IpcRequest::Shell(read.clone())));
    let response = Ok(IpcResponse::Shell {
        outcome: Some(crate::control::CommandOutcome::Completed),
        text: Some("safe\x1b\u{202e}\u{0007} reply".into()),
        error: None,
    });
    live.receive(
        &ShellRequest::Read {
            request_id: Uuid::new_v4(),
        },
        &response,
    );
    assert!(live.reply.is_none());
    live.receive(&read, &response);
    assert_eq!(live.reply.as_ref().unwrap().text(), "safe reply");
    assert_eq!(live.read(), None);
}

impl Console {
    pub(super) fn foreground_key(&mut self, key: KeyCode, page: usize) -> Option<Action> {
        let status = self.status.as_ref()?;
        let view = shell(status)?;
        let live = &mut self.prompt;
        if let Some(i) = &mut live.picker {
            let profiles = &self.models.cfg.shells;
            match key {
                Esc => live.picker = None,
                Enter => {
                    let profile = i
                        .checked_sub(1)
                        .and_then(|n| profiles.keys().nth(n))
                        .cloned();
                    live.picker = None;
                    if profile != view.selected {
                        // An empty profile returns to the local Brain.
                        let profile = profile.unwrap_or_default();
                        live.pending = Some(Pending::Selecting);
                        return Some(Action::Request(IpcRequest::Shell(ShellRequest::Select {
                            profile,
                        })));
                    }
                }
                _ => {
                    navigate(key, i, profiles.len() + 1, page);
                }
            }
            return Some(Action::None);
        }
        if let Some(editor) = &mut live.editor {
            match key {
                Esc => live.editor = None,
                Enter if !editor.value.trim().is_empty() => {
                    let text = live.editor.take().unwrap().value;
                    live.reply = None;
                    let request = if target(view) == PromptTarget::AgentShell
                        && ControlHandle::shell_prompt(CommandOrigin::Tui, &text)
                    {
                        let request_id = Uuid::new_v4();
                        live.pending = Some(Pending::Starting(request_id));
                        IpcRequest::Shell(ShellRequest::Start {
                            request_id,
                            prompt: text,
                        })
                    } else if let Some(instance) = &status.instance
                        && status.prompt_report
                    {
                        IpcRequest::PromptWithReport {
                            text,
                            nonce: instance.nonce,
                        }
                    } else {
                        IpcRequest::Prompt { text }
                    };
                    return Some(Action::Request(request));
                }
                _ => editor.key(key),
            }
            return Some(Action::None);
        }
        if !matches!(key, Char('t' | 'e')) {
            return None;
        }
        if !matches!(
            status.session.state,
            SessionState::Ready | SessionState::Listening
        ) || view.phase != "idle"
            || live.pending.is_some()
        {
            self.notice = Some(K::TuiBusy);
        } else if key == Char('t') {
            live.picker = Some(
                self.models
                    .cfg
                    .shells
                    .keys()
                    .position(|name| Some(name) == view.selected.as_ref())
                    .map_or(0, |i| i + 1),
            );
        } else {
            live.editor = Some(Editor::default());
        }
        Some(Action::None)
    }

    pub(super) fn foreground_view(&self, page: &mut Page, status: &DaemonStatus) {
        let Some(view) = shell(status) else { return };
        let ui = page.ui;
        let body = &mut page.body;
        let dest = ui.text(target_key(target(view)));
        if let Some(i) = self.prompt.picker {
            body.heading(ui.text(K::ShellDestination));
            body.item(i == 0, ui.text(target_key(PromptTarget::LocalBrain)));
            for (n, name) in self.models.cfg.shells.keys().enumerate() {
                body.item(
                    i == n + 1,
                    format!("{} / {name}", ui.text(target_key(PromptTarget::AgentShell))),
                );
            }
            body.push(ui.text(K::ShellScopeDisclosure));
            page.hints.extend([SELECT, BACK]);
            return;
        }
        let profile = view
            .selected
            .as_deref()
            .and_then(|name| name.parse::<ProfileId>().ok());
        let name =
            profile.map_or_else(|| dest.to_owned(), |id| format!("{dest} / {}", id.as_str()));
        body.push(format!("[t] {}    {name}", ui.text(K::ShellDestination)));
        if view.selected.is_some() {
            body.push(ui.text(shell_notice(view)));
            body.push(ui.text(K::ShellScopeDisclosure));
        }
        if let Some(editor) = &self.prompt.editor {
            body.field(
                true,
                ui.text(K::PlaceholderInput),
                "",
                Some(editor),
                false,
                ui,
            );
            page.hints.extend(EDIT_KEYS);
        } else if self.prompt.pending.is_some() {
            body.push(ui.text(K::StatusRunning));
        } else if matches!(
            status.session.state,
            SessionState::Ready | SessionState::Listening
        ) {
            body.push(format!("[e] {}", ui.text(K::PlaceholderInput)));
        }
        if let Some(reply) = &self.prompt.reply {
            body.heading(ui.text(K::ShellAssistant));
            for line in reply.text().lines() {
                body.push(ui.safe(line));
            }
        }
    }
}
