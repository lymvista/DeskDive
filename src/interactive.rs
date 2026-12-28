use std::io::{self, BufRead, IsTerminal, Write};

use deskdive::{
    control::{
        CommandOrigin, CommandOutcome, ControlError, ControlHandle, FailureDetail, SessionEvent,
        SessionState, TaskKind,
    },
    daemon::{DaemonIpc, IpcRequest, IpcResponse, ShellRequest},
    host::{Host, HostError, IpcHost},
    i18n::{I18nCatalog, Locale, MsgKey::*},
};
use tokio::sync::mpsc;

use super::Error;

#[derive(Clone, Default)]
pub struct Stderr {
    pub transcript: Option<transcript::Sink>,
}

impl Stderr {
    pub fn line(&self, message: impl std::fmt::Display) {
        if let Some(sink) = &self.transcript {
            sink.emit(transcript::Entry::Notice(&message.to_string()));
        } else {
            let _ = writeln!(io::stderr(), "{message}");
        }
    }
}

/// Standalone only. The caller opts in by creating a sink and forwarding
/// speech directly to it, without publishing a session event.
#[allow(
    dead_code,
    reason = "The standalone CLI binds this observer separately"
)]
pub mod transcript {
    use super::{IsTerminal, Write, io, mpsc};
    use std::{
        sync::mpsc as sync,
        thread::{self, JoinHandle},
        time::Duration,
    };

    pub enum Entry<'a> {
        Notice(&'a str),
        Partial(&'a str),
        Final(&'a str),
        Ignored { reason: &'a str, text: &'a str },
    }

    enum Message {
        Line(String),
        Drain(sync::Sender<()>),
    }

    #[derive(Clone)]
    pub struct Sink(mpsc::Sender<Message>);

    impl Sink {
        pub fn stderr() -> io::Result<Self> {
            // A blocked pipe must not hold the process-wide stderr lock.
            let stderr = io::stderr();
            #[cfg(any(unix, windows))]
            if !stderr.is_terminal() {
                #[cfg(unix)]
                let pipe = {
                    use std::os::fd::AsFd;
                    stderr.as_fd().try_clone_to_owned()
                };
                #[cfg(windows)]
                let pipe = {
                    use std::os::windows::io::AsHandle;
                    stderr.as_handle().try_clone_to_owned()
                };
                if let Ok(pipe) = pipe {
                    return Self::with_writer(std::fs::File::from(pipe)).map(|(sink, _)| sink);
                }
            }
            Self::with_writer(stderr).map(|(sink, _)| sink)
        }

        pub(crate) fn with_writer(
            mut writer: impl Write + Send + 'static,
        ) -> io::Result<(Self, JoinHandle<()>)> {
            let (tx, mut rx) = mpsc::channel(16);
            // A full pipe must never block the runtime or its shutdown.
            let worker = thread::Builder::new()
                .name("deskdive-transcript".into())
                .spawn(move || {
                    while let Some(message) = rx.blocking_recv() {
                        match message {
                            Message::Line(line) => {
                                if writer.write_all(line.as_bytes()).is_err() {
                                    break;
                                }
                            }
                            Message::Drain(done) => {
                                let _ = done.send(());
                            }
                        }
                    }
                })?;
            Ok((Self(tx), worker))
        }

        pub fn emit(&self, entry: Entry<'_>) {
            let Ok(slot) = self.0.try_reserve() else {
                return;
            };
            let (mut line, text) = match entry {
                Entry::Notice(text) => (String::new(), text),
                Entry::Partial(text) => (String::from("Draft: "), text),
                Entry::Final(text) => (String::from("Final: "), text),
                Entry::Ignored { reason, text } => {
                    let mut line = String::from("Ignored (");
                    append(&mut line, reason, 64);
                    line.push_str("): ");
                    (line, text)
                }
            };
            append(&mut line, text, 512);
            line.push('\n');
            slot.send(Message::Line(line));
        }

        // Only after runtime shutdown, give the last diagnostic a chance to
        // reach a healthy reader. Never join a worker stuck in an OS write.
        pub fn drain(&self) {
            let (done, received) = sync::channel();
            if self.0.try_send(Message::Drain(done)).is_ok() {
                let _ = received.recv_timeout(Duration::from_millis(25));
            }
        }
    }

    fn append(line: &mut String, value: &str, limit: usize) {
        for (i, c) in value.chars().enumerate() {
            if i == limit {
                line.push('…');
                break;
            }
            if c.is_control()
                || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                line.extend(c.escape_default());
            } else {
                line.push(c);
            }
        }
    }
}

// A pending Tokio stdin read can keep runtime shutdown waiting for Enter
// after Stop or double-Escape. The console reader owns no session resources.
fn console() -> io::Result<mpsc::Receiver<io::Result<String>>> {
    let (tx, rx) = mpsc::channel(8);
    std::thread::Builder::new()
        .name("deskdive-stdin".into())
        .spawn(move || {
            for line in io::stdin().lock().lines() {
                let failed = line.is_err();
                if tx.blocking_send(line).is_err() || failed {
                    break;
                }
            }
        })?;
    Ok(rx)
}

fn show(
    state: SessionState,
    cause: Option<deskdive::control::PauseCause>,
    error_pause: bool,
    locale: Locale,
    stderr: &Stderr,
) {
    let key = match state {
        SessionState::Ready => StatusReady,
        SessionState::Listening => StatusListening,
        SessionState::Running | SessionState::Reviewing => StatusRunning,
        SessionState::Paused => cause.map_or(
            if error_pause {
                StatusPausedError
            } else {
                StatusPausedShort
            },
            |cause| cause.message_key(),
        ),
        SessionState::Editing => StatusEditing,
        SessionState::Terminated => StatusStopped,
    };
    stderr.line(I18nCatalog::new(locale).text(key));
}

async fn shell_selected(control: &ControlHandle, text: &str) -> Result<bool, ControlError> {
    Ok(control.routes_to_shell(CommandOrigin::Cli, text)
        && control
            .shell_status()
            .await?
            .is_some_and(|s| s.selected.is_some()))
}

async fn submit_line(
    control: &ControlHandle,
    text: String,
) -> Result<Option<uuid::Uuid>, ControlError> {
    if shell_selected(control, &text).await? {
        let request_id = uuid::Uuid::new_v4();
        return match control
            .shell(ShellRequest::Start {
                request_id,
                prompt: text,
            })
            .await?
        {
            IpcResponse::Accepted => Ok(Some(request_id)),
            IpcResponse::Error { code, .. } => Err(ControlError::InvalidRequest(code)),
            _ => Err(ControlError::Unavailable),
        };
    }
    control.command(text).await?;
    Ok(None)
}

fn show_reply(reply: IpcResponse) -> Result<bool, Error> {
    match reply {
        IpcResponse::Shell {
            error: Some(code), ..
        }
        | IpcResponse::Error { code, .. } => Err(code.into()),
        IpcResponse::Shell {
            text,
            outcome: Some(outcome),
            ..
        } => {
            if let Some(text) = text {
                writeln!(io::stdout(), "{}", text.trim_end_matches('\n'))?;
            }
            match outcome {
                CommandOutcome::Completed => {}
                CommandOutcome::Planned => Stderr::default().line("Planned"),
                CommandOutcome::AppliedUnverified => {
                    Stderr::default().line("Applied without verification")
                }
                _ => return Err("The command did not finish.".into()),
            }
            Ok(true)
        }
        IpcResponse::Shell { .. } => Ok(false),
        _ => Err("Unexpected shell response".into()),
    }
}

pub async fn run(
    control: &ControlHandle,
    prompt: Option<String>,
    locale: Locale,
    stderr: &Stderr,
) -> Result<(), Error> {
    let mut events = control.events().await?;
    let interactive = io::stdin().is_terminal();
    let mut lines = console()?;
    let initial = control.status().await?;
    let mut eof = false;
    let mut writing = false;
    let mut failed = false;
    let mut pending = false;
    let mut request = None;
    stderr.line("Type a command, /resume or quit.");
    show(
        initial.state,
        initial.pause_cause,
        initial.error_pause,
        locale,
        stderr,
    );
    if initial.state == SessionState::Terminated {
        return Ok(());
    }
    let mut terminal = None;
    if let Some(text) = prompt {
        if !interactive && !shell_selected(control, &text).await? {
            terminal = Some(Box::pin(
                control.command_with_origin(CommandOrigin::LocalText, text),
            ));
        } else {
            request = submit_line(control, text).await?;
            pending = request.is_some()
                || matches!(
                    control.status().await?.state,
                    SessionState::Running | SessionState::Reviewing
                );
        }
    }
    // Drain a command already accepted from stdin or --prompt. Continuous
    // voice input alone must never keep a closed terminal session running.
    while !eof || pending || terminal.is_some() {
        tokio::select! {
            biased;
            event = events.recv() => match event? {
                SessionEvent::State(state) => {
                    if writing {
                        writeln!(io::stdout())?;
                        writing = false;
                    }
                    if state == SessionState::Paused {
                        let status = control.status().await?;
                        if status.state == state {
                            show(state, status.pause_cause, status.error_pause, locale, stderr);
                            let review = status.supervision.and_then(|s| s.handoff);
                            for key in deskdive::control::HandoffStatus::notices(review, control.handoff_stop_failed()) {
                                stderr.line(I18nCatalog::new(locale).text(key));
                            }
                        }
                    } else {
                        show(state, None, false, locale, stderr);
                    }
                    if state == SessionState::Terminated {
                        break;
                    }
                    if !matches!(state, SessionState::Running | SessionState::Reviewing) {
                        pending = false;
                        if let Some(request_id) = request.take() {
                            match show_reply(control.shell(ShellRequest::Read { request_id }).await?) {
                                Ok(true) => {}
                                Ok(false) => {
                                    request = Some(request_id);
                                    pending = true;
                                }
                                Err(e) if interactive => {
                                    stderr.line(e);
                                    failed = true;
                                }
                                Err(e) => return Err(e),
                            }
                        }
                    }
                }
                SessionEvent::Text(delta) => {
                    let mut stdout = io::stdout().lock();
                    stdout.write_all(delta.as_bytes())?;
                    stdout.flush()?;
                    writing = true;
                }
                SessionEvent::Error(reason) if !interactive => {
                    if let Ok(status) = control.status().await
                        && status.state == SessionState::Paused {
                        show(status.state, status.pause_cause, status.error_pause, locale, stderr);
                    }
                    return Err(reason.into());
                }
                SessionEvent::Error(reason) => {
                    stderr.line(reason);
                    failed = true;
                }
            },
            outcome = async { terminal.as_mut().unwrap().await }, if terminal.is_some() => {
                terminal = None;
                let outcome = outcome?;
                while let Ok(event) = events.try_recv() {
                    match event {
                        SessionEvent::Text(delta) => {
                            let mut stdout = io::stdout().lock();
                            stdout.write_all(delta.as_bytes())?;
                            stdout.flush()?;
                            writing = true;
                        }
                        SessionEvent::Error(reason) if !interactive => return Err(reason.into()),
                        SessionEvent::Error(reason) => {
                            stderr.line(reason);
                            failed = true;
                        }
                        _ => {}
                    }
                }
                failed |= matches!(outcome, CommandOutcome::Blocked | CommandOutcome::Failed);
            }
            line = lines.recv(), if !eof => {
                let Some(line) = line else {
                    eof = true;
                    continue;
                };
                let line = line?;
                let text = line.trim();
                if text.is_empty() {
                    continue;
                }
                if text.eq_ignore_ascii_case("quit") || matches!(text, "/quit" | "/stop") {
                    // The operator has already seen any recoverable error.
                    if interactive {
                        failed = false;
                    }
                    break;
                }
                let reconnect = text == "/reconnect";
                let resume = text == "/resume";
                let result = if reconnect {
                    control.reconnect_monitor().await
                } else if resume && interactive {
                    control.resume_local().await
                } else if resume {
                    control.resume().await
                } else {
                    submit_line(control, line).await.map(|id| request = id)
                };
                match result {
                    Ok(()) => {
                        if reconnect {
                            stderr.line("Physical input monitor reconnected. Press or move on desktop, then run /resume.");
                        } else {
                            if !resume {
                                pending = request.is_some() || matches!(control.status().await?.state, SessionState::Running | SessionState::Reviewing);
                            }
                            failed = false;
                        }
                    }
                    Err(ControlError::Blocked(_)) if interactive => {
                        failed = true;
                        stderr.line("Use /reconnect if the monitor disconnected or /resume after a pause.");
                    }
                    Err(ControlError::Model(deskdive::models::ModelError::Unavailable(reason))) if interactive => {
                        failed = true;
                        stderr.line(reason);
                    }
                    Err(ControlError::Desktop(e)) if interactive => {
                        failed = true;
                        stderr.line(format_args!("{e}. Use /reconnect after restoring physical input."));
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }
    }
    if writing {
        writeln!(io::stdout())?;
    }
    if failed {
        return Err("The command did not finish.".into());
    }
    Ok(())
}

pub fn task_name(kind: TaskKind) -> &'static str {
    match kind {
        TaskKind::Run => "run",
        TaskKind::Plan => "plan",
        TaskKind::Guide => "guide",
    }
}

async fn show_attached(host: &IpcHost, startup: bool, stderr: &Stderr) -> Result<(), Error> {
    let status = host.daemon_status().await?;
    let review = status.session.supervision.as_ref().and_then(|s| s.handoff);
    if startup {
        stderr.line(format_args!(
            "task_kind={} stop=[deskdive stop, /stop{}]",
            task_name(status.settings.mode),
            if cfg!(unix) { ", SIGUSR1" } else { "" }
        ));
    }
    let ui = I18nCatalog::new(status.settings.locale);
    if let Some(name) = status.shell.and_then(|s| s.selected) {
        stderr.line(format_args!(
            "{name} · {}",
            ui.text(deskdive::i18n::MsgKey::ShellScopeDisclosure)
        ));
    }
    for key in
        deskdive::control::HandoffStatus::notices(review, status.recording.error_code.is_some())
    {
        stderr.line(ui.text(key));
    }
    show(
        status.session.state,
        status.session.pause_cause,
        status.session.error_pause,
        status.settings.locale,
        stderr,
    );
    Ok(())
}

fn failure_message(detail: FailureDetail) -> String {
    let mut message = format!("Command failed ({:?}, {:?})", detail.stage, detail.kind);
    if let Some(code) = detail.http_status {
        message.push_str(&format!(" HTTP {code}"));
    }
    if let Some(code) = detail.rpc_code {
        message.push_str(&format!(" RPC {code}"));
    }
    if let Some(code) = detail.os_error {
        message.push_str(&format!(" OS error {code}"));
    }
    message
}

async fn attached_shell(
    host: &IpcHost,
    ipc: &dyn DaemonIpc,
    prompt: String,
    locale: Locale,
) -> Result<(), Error> {
    let request_id = uuid::Uuid::new_v4();
    // Inspect the wire acknowledgement before a host error can erase its code
    // or turn a dropped reply into a generic unavailability message.
    let start = IpcRequest::Shell(ShellRequest::Start { request_id, prompt });
    match ipc.request(start).await {
        Ok(IpcResponse::Accepted) => {}
        Ok(IpcResponse::Error { code, .. }) => {
            return Err(ControlError::InvalidRequest(code).into());
        }
        Ok(IpcResponse::Busy { owner }) => return Err(HostError::Busy(owner).into()),
        Err(error) if deskdive::cli::uncertain_ack(&error) => {
            Stderr::default().line(format_args!(
                "{} {request_id}",
                I18nCatalog::new(locale).text(PromptChecking)
            ));
        }
        Err(error) => return Err(HostError::Io(error).into()),
        Ok(_) => {
            return Err(
                HostError::ProtocolMismatch("Unexpected shell acknowledgement".into()).into(),
            );
        }
    }
    // Accepted work and a missing acknowledgement both retain the original ID.
    loop {
        let reply = host.shell(ShellRequest::Read { request_id }).await?;
        if show_reply(reply)? {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// IPC v2 returns a terminal acknowledgement per prompt. Closing the console
/// detaches without stopping the resident session.
pub async fn attached(
    host: &IpcHost,
    ipc: &dyn DaemonIpc,
    shell_peer: Option<uuid::Uuid>,
    prompt: Option<String>,
) -> Result<(), Error> {
    attached_with(
        host,
        ipc,
        shell_peer,
        prompt,
        console()?,
        &Stderr::default(),
    )
    .await
}

async fn attached_with(
    host: &IpcHost,
    ipc: &dyn DaemonIpc,
    shell_peer: Option<uuid::Uuid>,
    mut first: Option<String>,
    mut lines: mpsc::Receiver<io::Result<String>>,
    stderr: &Stderr,
) -> Result<(), Error> {
    let mut refresh_error: Option<Error> = None;
    show_attached(host, true, stderr).await?;
    loop {
        let line = match first.take() {
            Some(prompt) => prompt,
            None => match lines.recv().await {
                Some(line) => line?,
                None => return Ok(()),
            },
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "/quit" || trimmed.eq_ignore_ascii_case("quit") {
            return Ok(());
        }
        if let Some(err) = refresh_error.take() {
            return Err(err);
        }
        match trimmed {
            "/stop" => return Ok(host.stop().await?),
            "/pause" => host.pause().await?,
            "/resume" => {
                let status = host.daemon_status().await?;
                if status
                    .session
                    .supervision
                    .and_then(|s| s.handoff)
                    .is_some_and(|r| r.local_resume_required)
                {
                    stderr.line(
                        I18nCatalog::new(status.settings.locale).text(ReviewLocalResumeRequired),
                    );
                    continue;
                }
                host.resume().await?;
            }
            "/reconnect" => return Err("Reconnect the monitor at the resident desktop".into()),
            _ => {
                if let Some(nonce) = shell_peer
                    && ControlHandle::shell_prompt(CommandOrigin::Cli, &line)
                {
                    let status = host.daemon_status().await?;
                    if !status.shell_v1 || status.instance.is_none_or(|i| i.nonce != nonce) {
                        return Err(
                            HostError::ProtocolMismatch("daemon instance changed".into()).into(),
                        );
                    }
                    if status.shell.is_some_and(|s| s.selected.is_some()) {
                        attached_shell(host, ipc, line, status.settings.locale).await?;
                        continue;
                    }
                }
                let (outcome, failure, text) = host.prompt(line).await?;
                // IPC v2 projects a blocked finish as Failed without a failure detail.
                if let Some(text) = text
                    && matches!(
                        (outcome, failure),
                        (
                            Some(CommandOutcome::Completed | CommandOutcome::Failed),
                            None
                        ) | (
                            Some(CommandOutcome::AppliedUnverified | CommandOutcome::Blocked),
                            _
                        )
                    )
                {
                    writeln!(io::stdout(), "{}", text.trim_end_matches(['\r', '\n']))?;
                }
                // A later status failure must never overwrite a confirmed outcome.
                let status = show_attached(host, false, stderr).await;
                match outcome {
                    Some(
                        CommandOutcome::Failed
                        | CommandOutcome::Incomplete
                        | CommandOutcome::Blocked,
                    ) => {
                        let Some(detail) = failure else {
                            return Err("Command failed".into());
                        };
                        return Err(failure_message(detail).into());
                    }
                    Some(CommandOutcome::Cancelled | CommandOutcome::Stopped) => {
                        return Err("Command cancelled".into());
                    }
                    Some(CommandOutcome::Planned) => {
                        stderr.line("Planned");
                    }
                    Some(CommandOutcome::AppliedUnverified) => {
                        if let Some(detail) = failure {
                            return Err(format!(
                                "Applied without verification. {}",
                                failure_message(detail)
                            )
                            .into());
                        }
                        stderr.line("Applied without verification");
                    }
                    Some(CommandOutcome::Completed) | None => {}
                }
                if let Err(err) = status {
                    if outcome.is_some() && failure.is_none() {
                        stderr.line(format_args!(
                            "Warning: could not refresh daemon status after completed command: {err}"
                        ));
                        refresh_error = Some(err);
                    } else {
                        return Err(err);
                    }
                }
                continue;
            }
        }
        show_attached(host, false, stderr).await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::future::BoxFuture;
    use std::sync::{Arc, Mutex};

    struct ScriptedIpc(Mutex<Box<dyn FnMut(IpcRequest) -> io::Result<IpcResponse> + Send>>);
    impl DaemonIpc for ScriptedIpc {
        fn request(&self, req: IpcRequest) -> BoxFuture<'_, io::Result<IpcResponse>> {
            let reply = (self.0.lock().unwrap())(req);
            Box::pin(async move { reply })
        }
    }

    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn attached_post_prompt_timeout_preserves_completed_exit_at_eof_and_blocks_followup() {
        for (report, queued) in [(true, None), (true, Some("second")), (false, None)] {
            let nonce = uuid::Uuid::new_v4();
            let status = IpcResponse::Status(serde_json::from_value(serde_json::json!({
                "session":{"state":"ready","session_id":"active","generation_id":1,"scene_revision":0,"next_seq":1},
                "prompt_report": report, "instance":{"pid":1,"nonce":nonce,"protocol_version":2}
            })).unwrap());
            let prompts = Arc::new(Mutex::new(Vec::<String>::new()));
            let seen = prompts.clone();
            let mut status_calls = 0;
            let ipc = Arc::new(ScriptedIpc(Mutex::new(Box::new(move |req| match req {
                IpcRequest::StatusCurrent => {
                    status_calls += 1;
                    if status_calls == 1 {
                        Ok(status.clone())
                    } else {
                        Err(io::ErrorKind::TimedOut.into())
                    }
                }
                IpcRequest::PromptWithReport { text, .. } => {
                    seen.lock().unwrap().push(text);
                    Ok(IpcResponse::PromptReport {
                        outcome: CommandOutcome::Completed,
                        failure: None,
                        text: Some("answer".into()),
                    })
                }
                IpcRequest::Prompt { text } => {
                    seen.lock().unwrap().push(text);
                    Ok(IpcResponse::Accepted)
                }
                other => panic!("unexpected {other:?}"),
            }))));
            let host = IpcHost::new(ipc.clone());
            let (tx, rx) = mpsc::channel(2);
            if let Some(next) = queued {
                tx.send(Ok(next.into())).await.unwrap();
            }
            drop(tx);
            let err_buf = Arc::new(Mutex::new(Vec::new()));
            let (sink, worker) = transcript::Sink::with_writer(Capture(err_buf.clone())).unwrap();
            let stderr = Stderr {
                transcript: Some(sink),
            };
            let res =
                attached_with(&host, ipc.as_ref(), None, Some("hello".into()), rx, &stderr).await;
            drop(stderr);
            worker.join().unwrap();
            assert_eq!(*prompts.lock().unwrap(), ["hello"]);
            let err_text = String::from_utf8(err_buf.lock().unwrap().clone()).unwrap();
            if report && queued.is_none() {
                assert!(res.is_ok(), "{res:?}");
                assert!(err_text.contains("Warning:"), "{err_text}");
            } else {
                assert!(res.is_err(), "report={report} queued={queued:?}");
            }
        }
    }
}
