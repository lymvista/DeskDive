//! Cross-platform local IPC (`interprocess 2.4.11`) with `try_overwrite` disabled
//! so live listeners are never displaced or overwritten.

use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{
    GenericFilePath, GenericNamespaced, ListenerNonblockingMode, ListenerOptions, Name, Stream,
    ToFsName, ToNsName,
};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcCommand {
    Stop,
    Resume,
    Ping,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcReply {
    pub ok: bool,
    pub message: String,
    pub held_after: u32,
}

/// Resolves the default local socket path or namespaced pipe name for this user/sandbox.
pub fn default_ipc_endpoint() -> String {
    if let Ok(explicit) = std::env::var("DESKDIVE_IPC_SOCKET")
        && !explicit.trim().is_empty()
    {
        return explicit;
    }
    #[cfg(windows)]
    {
        let user = std::env::var("USERNAME")
            .ok()
            .filter(|u| !u.trim().is_empty())
            .unwrap_or_else(|| "default".to_string());
        format!("deskdive-control-{user}")
    }
    #[cfg(not(windows))]
    {
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join("deskdive")
            .join("control.sock")
            .to_string_lossy()
            .into_owned()
    }
}

fn resolve_name(endpoint: &str) -> io::Result<Name<'_>> {
    #[cfg(windows)]
    {
        if endpoint.starts_with(r"\\.\pipe\") {
            endpoint.to_fs_name::<GenericFilePath>()
        } else {
            endpoint.to_ns_name::<GenericNamespaced>()
        }
    }
    #[cfg(not(windows))]
    {
        if endpoint.contains('/') || endpoint.ends_with(".sock") {
            let p = PathBuf::from(endpoint);
            if let Some(parent) = p.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = std::fs::create_dir_all(parent);
            }
            endpoint.to_fs_name::<GenericFilePath>()
        } else {
            endpoint.to_ns_name::<GenericNamespaced>()
        }
    }
}

/// Active local IPC listener handle; stops cleanly and reclaims its endpoint on drop.
pub struct IpcStopListener {
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    socket_path: Option<PathBuf>,
}

impl Drop for IpcStopListener {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        if let Some(path) = &self.socket_path {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Binds a local IPC listener with `try_overwrite(false)` so an existing live listener
/// is never overwritten. Invokes `on_stop` on `IpcCommand::Stop` and optional `on_resume`
/// on `IpcCommand::Resume`.
pub fn start_ipc_control_listener<F, R>(
    endpoint: Option<&str>,
    on_stop: F,
    on_resume: Option<R>,
) -> io::Result<IpcStopListener>
where
    F: Fn() -> u32 + Send + Sync + 'static,
    R: Fn() -> Result<String, String> + Send + Sync + 'static,
{
    let ep = endpoint
        .map(str::to_string)
        .unwrap_or_else(default_ipc_endpoint);
    let name = resolve_name(&ep)?;
    let listener = ListenerOptions::new()
        .name(name)
        .nonblocking(ListenerNonblockingMode::Accept)
        .try_overwrite(false)
        .create_sync()?;

    #[cfg(not(windows))]
    let socket_path = (ep.contains('/') || ep.ends_with(".sock")).then(|| PathBuf::from(&ep));
    #[cfg(windows)]
    let socket_path: Option<PathBuf> = None;

    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_flag = Arc::clone(&shutdown);
    let on_stop = Arc::new(on_stop);
    let on_resume = on_resume.map(Arc::new);

    let handle = thread::Builder::new()
        .name("deskdive-ipc-listener".to_string())
        .spawn(move || {
            while !shutdown_flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok(mut stream) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_recv_timeout(Some(Duration::from_secs(2)));
                        let _ = stream.set_send_timeout(Some(Duration::from_secs(2)));
                        let mut line = String::new();
                        let read_ok = {
                            let mut reader = BufReader::new(&mut stream);
                            reader.read_line(&mut line).is_ok()
                        };
                        if !read_ok {
                            continue;
                        }
                        let reply = match serde_json::from_str::<IpcCommand>(line.trim()) {
                            Ok(IpcCommand::Stop) => {
                                let held_after = on_stop();
                                let rep = IpcReply {
                                    ok: true,
                                    message: "session stopped".to_string(),
                                    held_after,
                                };
                                let _ = write_reply(&mut stream, &rep);
                                shutdown_flag.store(true, Ordering::Release);
                                break;
                            }
                            Ok(IpcCommand::Resume) => match &on_resume {
                                Some(cb) => match cb() {
                                    Ok(message) => IpcReply {
                                        ok: true,
                                        message,
                                        held_after: 0,
                                    },
                                    Err(message) => IpcReply {
                                        ok: false,
                                        message,
                                        held_after: 0,
                                    },
                                },
                                None => IpcReply {
                                    ok: false,
                                    message: "session does not support local resume".to_string(),
                                    held_after: 0,
                                },
                            },
                            Ok(IpcCommand::Ping) => IpcReply {
                                ok: true,
                                message: "alive".to_string(),
                                held_after: 0,
                            },
                            Err(err) => IpcReply {
                                ok: false,
                                message: format!("invalid IPC command: {err}"),
                                held_after: 0,
                            },
                        };
                        let _ = write_reply(&mut stream, &reply);
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => {
                        thread::sleep(Duration::from_millis(25));
                    }
                }
            }
        })?;

    Ok(IpcStopListener {
        shutdown,
        handle: Some(handle),
        socket_path,
    })
}

/// Binds a local IPC listener supporting `Stop` and `Ping` only.
pub fn start_ipc_stop_listener<F>(endpoint: Option<&str>, on_stop: F) -> io::Result<IpcStopListener>
where
    F: Fn() -> u32 + Send + Sync + 'static,
{
    start_ipc_control_listener(endpoint, on_stop, None::<fn() -> Result<String, String>>)
}

fn write_reply(stream: &mut Stream, reply: &IpcReply) -> io::Result<()> {
    let mut bytes =
        serde_json::to_vec(reply).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    bytes.push(b'\n');
    stream.write_all(&bytes)?;
    stream.flush()
}

/// Sends an IPC command (`Stop` or `Ping`) to a live DeskDive listener.
pub fn send_ipc_command(endpoint: Option<&str>, cmd: IpcCommand) -> io::Result<IpcReply> {
    let ep = endpoint
        .map(str::to_string)
        .unwrap_or_else(default_ipc_endpoint);
    let name = resolve_name(&ep)?;
    let mut stream = Stream::connect(name)?;
    let _ = stream.set_recv_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_send_timeout(Some(Duration::from_secs(3)));

    let mut payload =
        serde_json::to_vec(&cmd).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    payload.push(b'\n');
    stream.write_all(&payload)?;
    stream.flush()?;

    let mut line = String::new();
    let mut reader = BufReader::new(&mut stream);
    reader.read_line(&mut line)?;
    serde_json::from_str::<IpcReply>(line.trim())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}
