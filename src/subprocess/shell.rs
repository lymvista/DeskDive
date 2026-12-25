//! Process-per-turn stdio. The monitor never blocks on stdin or waits for
//! descendants to close stdout. Only a contained leader can supply a reply.
use super::*;
use std::{ops::Range, path::Path, process::ExitStatus, sync::mpsc::SyncSender};

pub(crate) struct ShellLimits;

impl ShellLimits {
    pub(crate) const SETUP: Duration = Duration::from_secs(30);
    pub(crate) const RECORD: usize = 256 * 1024;
    pub(crate) const STDOUT: usize = 8 * 1024 * 1024;
    pub(crate) const REPLY: usize = 32 * 1024;
    const DIAGNOSTIC: usize = 4096;
    const QUEUE: usize = 16;
}

pub(crate) async fn supervise_shell<T: Send + 'static>(
    cancel: CancellationToken,
    task: impl FnOnce(CancellationToken) -> T + Send + 'static,
) -> Result<T, HelperError> {
    let token = cancel.child_token();
    let _guard = token.clone().drop_guard();
    let (tx, rx) = oneshot::channel();
    start_supervisor(token.clone(), move || {
        let _ = tx.send(task(token));
    })?;
    rx.await.map_err(|_| HelperError::Exited)
}

pub(crate) enum ShellEvent {
    Idle {
        partial: bool,
        stderr_progress: bool,
    },
    Progress,
    Record(Vec<u8>),
    Exited(ExitStatus),
}

pub(crate) struct ShellPipes {
    input: Option<SyncSender<(Vec<u8>, bool)>>,
    process: platform::Process,
    stdout: PipeReader,
    stderr: PipeReader,
    diagnostic: Vec<u8>,
    block: [u8; 8192],
    unread: Range<usize>,
    record: Vec<u8>,
    total: usize,
}

impl ShellPipes {
    pub(crate) fn spawn(
        program: PathBuf,
        args: Vec<OsString>,
        env: Vec<(OsString, OsString)>,
        cwd: &Path,
        cancel: CancellationToken,
    ) -> Result<Self, HelperError> {
        let mut config = HelperConfig::new(
            HelperKind::AgentShell,
            program,
            ShellLimits::RECORD,
            ShellLimits::STDOUT,
        );
        config.args = args;
        let mut command = config.command();
        command.current_dir(cwd).envs(env);
        let (stdin, mut writer) = io::pipe().map_err(|_| HelperError::Io)?;
        let (stdout, out) = io::pipe().map_err(|_| HelperError::Io)?;
        let (stderr, err) = io::pipe().map_err(|_| HelperError::Io)?;
        if cancel.is_cancelled() {
            return Err(HelperError::Cancelled);
        }
        let process = platform::spawn_with_stderr(command, stdin, out, Some(err))?;
        let (tx, rx) = std::sync::mpsc::sync_channel::<(Vec<u8>, bool)>(ShellLimits::QUEUE);
        thread::Builder::new()
            .name("deskdive-agent-input".into())
            .spawn(move || {
                while let Ok((bytes, during_teardown)) = rx.recv() {
                    if (during_teardown || !cancel.is_cancelled())
                        && writer.write_all(&bytes).is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(|_| HelperError::Io)?;
        Ok(Self {
            input: Some(tx),
            process,
            stdout,
            stderr,
            diagnostic: Vec::new(),
            block: [0; 8192],
            unread: 0..0,
            record: Vec::new(),
            total: 0,
        })
    }

    pub(crate) fn write(&self, bytes: Vec<u8>, during_teardown: bool) -> Result<(), HelperError> {
        if bytes.len() > ShellLimits::RECORD + usize::from(bytes.last() == Some(&b'\n')) {
            return Err(HelperError::LimitExceeded);
        }
        self.input
            .as_ref()
            .ok_or(HelperError::Exited)?
            .try_send((bytes, during_teardown))
            .map_err(|err| match err {
                std::sync::mpsc::TrySendError::Full(_) => HelperError::LimitExceeded,
                std::sync::mpsc::TrySendError::Disconnected(_) => HelperError::Exited,
            })
    }

    // Answering final RPC requests and waiting for EOF share one budget.
    pub(crate) fn teardown_deadline(&mut self) -> Instant {
        *self
            .process
            .eof_deadline
            .get_or_insert_with(|| Instant::now() + TEARDOWN_GRACE)
    }

    pub(crate) fn close_stdin(&mut self) {
        self.input.take();
    }

    // Discard overflow while keeping a short, ephemeral, single-line diagnostic
    // for authentication classification. Raw stderr never crosses the supervisor.
    fn drain_stderr(&mut self) -> io::Result<bool> {
        let size = platform::available(&self.stderr, false)?.min(self.block.len());
        if size != 0 {
            let n = self.stderr.read(&mut self.block[..size])?;
            let n = n.min(ShellLimits::DIAGNOSTIC - self.diagnostic.len());
            self.diagnostic.extend(self.block[..n].iter().map(|byte| {
                if byte.is_ascii_graphic() {
                    byte.to_ascii_lowercase()
                } else {
                    b' '
                }
            }));
        }
        Ok(size != 0)
    }

    pub(crate) fn diagnostic(&self) -> &str {
        std::str::from_utf8(&self.diagnostic).unwrap_or_default()
    }

    pub(crate) fn stdout_exceeded(&self) -> bool {
        self.total > ShellLimits::STDOUT
    }

    pub(crate) fn read(&mut self) -> Result<ShellEvent, HelperError> {
        if self.unread.is_empty() {
            let status = self.process.exit_status().map_err(|_| HelperError::Io)?;
            // Observe exit first so the leader's final diagnostic is visible.
            let drained = self.drain_stderr().map_err(|_| HelperError::Io)?;
            let size = platform::available(&self.stdout, status.is_some())
                .map_err(|_| HelperError::Exited)?
                .min(self.block.len());
            if size == 0 {
                return Ok(match status {
                    Some(_) if !self.record.is_empty() => {
                        ShellEvent::Record(std::mem::take(&mut self.record))
                    }
                    Some(exit) => ShellEvent::Exited(exit),
                    None => ShellEvent::Idle {
                        partial: !self.record.is_empty(),
                        stderr_progress: drained,
                    },
                });
            }
            let n = self
                .stdout
                .read(&mut self.block[..size])
                .map_err(|_| HelperError::Io)?;
            self.total += n;
            if self.stdout_exceeded() {
                return Err(HelperError::LimitExceeded);
            }
            self.unread = 0..n;
        }
        let bytes = &self.block[self.unread.clone()];
        let end = bytes.iter().position(|b| *b == b'\n');
        let n = end.unwrap_or(bytes.len());
        if self.record.len() + n > ShellLimits::RECORD {
            return Err(HelperError::LimitExceeded);
        }
        // Preserve line endings for text. JSON permits trailing whitespace.
        let len = n + usize::from(end.is_some());
        self.record.extend_from_slice(&bytes[..len]);
        self.unread.start += len;
        if end.is_some() {
            Ok(ShellEvent::Record(std::mem::take(&mut self.record)))
        } else {
            Ok(ShellEvent::Progress)
        }
    }
}

impl Drop for ShellPipes {
    fn drop(&mut self) {
        self.close_stdin();
        self.teardown_deadline();
    }
}
