//! Cross-platform local IPC: `interprocess 2.4.11` with exclusive sidecar lock on Unix,
//! and direct overlapped Win32 named pipes on Windows (pre-allocated next instance,
//! non-blocking `WaitNamedPipeW` connect wait, bounded Stop broadcast writes).

#[cfg(not(windows))]
use interprocess::local_socket::prelude::*;
#[cfg(not(windows))]
use interprocess::local_socket::{
    GenericFilePath, GenericNamespaced, ListenerNonblockingMode, ListenerOptions, Name,
    Stream as LocalStream, ToFsName, ToNsName,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io;
#[cfg(not(windows))]
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(not(windows))]
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcCommand {
    Stop,
    Resume,
    Ping,
    Attach,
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

#[cfg(not(windows))]
fn resolve_name(endpoint: &str) -> io::Result<Name<'_>> {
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

#[cfg(windows)]
mod win_pipe {
    use super::Wait;
    use std::ffi::c_void;
    use std::io;
    use std::ptr::{null, null_mut};
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    const INVALID_HANDLE: isize = -1;
    const PIPE_ACCESS_DUPLEX: u32 = 3;
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 8;
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    const PIPE_BUF_BYTES: u32 = 4096;
    const PIPE_DEFAULT_TIMEOUT_MS: u32 = 50;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const OPEN_EXISTING: u32 = 3;
    const ERROR_BROKEN_PIPE: i32 = 109;
    const ERROR_SEM_TIMEOUT: i32 = 121;
    const ERROR_PIPE_BUSY: i32 = 231;
    const ERROR_NO_DATA: i32 = 232;
    const ERROR_PIPE_NOT_CONNECTED: i32 = 233;
    const ERROR_PIPE_CONNECTED: i32 = 535;
    const ERROR_IO_PENDING: i32 = 997;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 258;
    const INFINITE: u32 = u32::MAX;

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        h_event: isize,
    }

    impl Overlapped {
        fn with_event(h_event: isize) -> Self {
            Self {
                internal: 0,
                internal_high: 0,
                offset: 0,
                offset_high: 0,
                h_event,
            }
        }
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateNamedPipeW(
            name: *const u16,
            open_mode: u32,
            pipe_mode: u32,
            max_instances: u32,
            out_buf: u32,
            in_buf: u32,
            default_timeout: u32,
            security: *mut c_void,
        ) -> isize;
        fn ConnectNamedPipe(pipe: isize, overlapped: *mut Overlapped) -> i32;
        fn DisconnectNamedPipe(pipe: isize) -> i32;
        fn WaitNamedPipeW(name: *const u16, timeout_ms: u32) -> i32;
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *mut c_void,
            disp: u32,
            flags: u32,
            template: isize,
        ) -> isize;
        fn ReadFile(h: isize, buf: *mut u8, len: u32, read: *mut u32, ov: *mut Overlapped) -> i32;
        fn WriteFile(
            h: isize,
            buf: *const u8,
            len: u32,
            written: *mut u32,
            ov: *mut Overlapped,
        ) -> i32;
        fn PeekNamedPipe(
            h: isize,
            buf: *mut u8,
            size: u32,
            read: *mut u32,
            avail: *mut u32,
            left: *mut u32,
        ) -> i32;
        fn CancelIoEx(h: isize, ov: *mut Overlapped) -> i32;
        fn GetOverlappedResult(
            h: isize,
            ov: *mut Overlapped,
            transferred: *mut u32,
            wait: i32,
        ) -> i32;
        fn CreateEventW(
            sec: *mut c_void,
            manual_reset: i32,
            initial: i32,
            name: *const u16,
        ) -> isize;
        fn SetEvent(h: isize) -> i32;
        fn ResetEvent(h: isize) -> i32;
        fn WaitForSingleObject(h: isize, ms: u32) -> u32;
        fn WaitForMultipleObjects(count: u32, handles: *const isize, wait_all: i32, ms: u32)
        -> u32;
        fn CloseHandle(h: isize) -> i32;
    }

    pub(super) struct OwnedHandle(isize);

    impl OwnedHandle {
        fn new_event() -> io::Result<Self> {
            let h = unsafe { CreateEventW(null_mut(), 1, 0, null()) };
            if h == 0 || h == INVALID_HANDLE {
                Err(io::Error::last_os_error())
            } else {
                Ok(Self(h))
            }
        }

        pub(super) fn raw(&self) -> isize {
            self.0
        }

        pub(super) fn signal(&self) {
            unsafe {
                let _ = SetEvent(self.0);
            }
        }

        fn reset(&self) {
            unsafe {
                let _ = ResetEvent(self.0);
            }
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn pipe_path_utf16(ep: &str) -> Vec<u16> {
        let full = if ep.starts_with(r"\\.\pipe\") {
            ep.to_string()
        } else {
            format!(r"\\.\pipe\{ep}")
        };
        full.encode_utf16().chain([0]).collect()
    }

    fn create_instance(path: &[u16], first: bool) -> io::Result<OwnedHandle> {
        let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first {
            open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        let h = unsafe {
            CreateNamedPipeW(
                path.as_ptr(),
                open_mode,
                PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                PIPE_BUF_BYTES,
                PIPE_BUF_BYTES,
                PIPE_DEFAULT_TIMEOUT_MS,
                null_mut(),
            )
        };
        if h == INVALID_HANDLE || h == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(OwnedHandle(h))
        }
    }

    fn cancel_and_drain(h: isize, ov: &mut Overlapped) {
        let mut transferred = 0u32;
        unsafe {
            let _ = CancelIoEx(h, ov);
            let _ = GetOverlappedResult(h, ov, &mut transferred, 1);
        }
    }

    pub(super) struct WinPipeListener {
        path: Vec<u16>,
        next: Option<OwnedHandle>,
        connect_event: OwnedHandle,
        shutdown_event: Arc<OwnedHandle>,
    }

    impl WinPipeListener {
        pub(super) fn bind(ep: &str) -> io::Result<(Self, Arc<OwnedHandle>)> {
            let path = pipe_path_utf16(ep);
            let first = create_instance(&path, true)?;
            let connect_event = OwnedHandle::new_event()?;
            let shutdown_event = Arc::new(OwnedHandle::new_event()?);
            let listener = Self {
                path,
                next: Some(first),
                connect_event,
                shutdown_event: Arc::clone(&shutdown_event),
            };
            Ok((listener, shutdown_event))
        }

        pub(super) fn accept(&mut self) -> io::Result<WinPipeStream> {
            loop {
                let handle = match self.next.take() {
                    Some(h) => h,
                    None => create_instance(&self.path, false)?,
                };
                self.connect_event.reset();
                let mut ov = Overlapped::with_event(self.connect_event.raw());
                let ok = unsafe { ConnectNamedPipe(handle.raw(), &mut ov) };
                if ok == 0 {
                    let err = io::Error::last_os_error();
                    match err.raw_os_error() {
                        Some(ERROR_PIPE_CONNECTED) => {}
                        Some(ERROR_NO_DATA) => {
                            unsafe {
                                let _ = DisconnectNamedPipe(handle.raw());
                            }
                            continue;
                        }
                        Some(ERROR_IO_PENDING) => {
                            let handles = [self.connect_event.raw(), self.shutdown_event.raw()];
                            let wait =
                                unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                            if wait != WAIT_OBJECT_0 {
                                cancel_and_drain(handle.raw(), &mut ov);
                                return Err(io::Error::from(io::ErrorKind::Interrupted));
                            }
                            let mut transferred = 0u32;
                            if unsafe {
                                GetOverlappedResult(handle.raw(), &mut ov, &mut transferred, 1)
                            } == 0
                            {
                                let res_err = io::Error::last_os_error();
                                if res_err.raw_os_error() == Some(ERROR_NO_DATA) {
                                    unsafe {
                                        let _ = DisconnectNamedPipe(handle.raw());
                                    }
                                    continue;
                                }
                                return Err(res_err);
                            }
                        }
                        _ => return Err(err),
                    }
                }
                // Pre-create the next pipe instance before returning so concurrent
                // clients do not hit ERROR_PIPE_BUSY while this connection is handled.
                if let Ok(extra) = create_instance(&self.path, false) {
                    self.next = Some(extra);
                }
                return WinPipeStream::new(handle, true);
            }
        }
    }

    pub(super) struct WinPipeStream {
        handle: OwnedHandle,
        io_event: OwnedHandle,
        is_server: bool,
        buf: Vec<u8>,
        pos: usize,
    }

    impl WinPipeStream {
        fn new(handle: OwnedHandle, is_server: bool) -> io::Result<Self> {
            Ok(Self {
                handle,
                io_event: OwnedHandle::new_event()?,
                is_server,
                buf: Vec::new(),
                pos: 0,
            })
        }

        pub(super) fn connect_bounded(ep: &str, timeout: Duration) -> io::Result<Self> {
            let path = pipe_path_utf16(ep);
            let deadline = Instant::now() + timeout;
            loop {
                let h = unsafe {
                    CreateFileW(
                        path.as_ptr(),
                        GENERIC_READ | GENERIC_WRITE,
                        0,
                        null_mut(),
                        OPEN_EXISTING,
                        FILE_FLAG_OVERLAPPED,
                        0,
                    )
                };
                if h != INVALID_HANDLE && h != 0 {
                    return Self::new(OwnedHandle(h), false);
                }
                let err = io::Error::last_os_error();
                if err.raw_os_error() != Some(ERROR_PIPE_BUSY) {
                    return Err(err);
                }
                let now = Instant::now();
                if now >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "All pipe instances are busy.",
                    ));
                }
                let remain_ms = deadline
                    .saturating_duration_since(now)
                    .as_millis()
                    .clamp(1, 50) as u32;
                if unsafe { WaitNamedPipeW(path.as_ptr(), remain_ms) } == 0 {
                    let wait_err = io::Error::last_os_error();
                    if !matches!(
                        wait_err.raw_os_error(),
                        Some(ERROR_SEM_TIMEOUT | ERROR_PIPE_BUSY)
                    ) {
                        return Err(wait_err);
                    }
                }
            }
        }

        pub(super) fn is_connected(&self) -> bool {
            let mut avail = 0u32;
            unsafe {
                PeekNamedPipe(
                    self.handle.raw(),
                    null_mut(),
                    0,
                    null_mut(),
                    &mut avail,
                    null_mut(),
                ) != 0
            }
        }

        pub(super) fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
            self.write_all_timeout(data, 1500)
        }

        pub(super) fn write_all_timeout(
            &mut self,
            mut data: &[u8],
            timeout_ms: u32,
        ) -> io::Result<()> {
            while !data.is_empty() {
                let len = data.len().min(u32::MAX as usize) as u32;
                self.io_event.reset();
                let mut ov = Overlapped::with_event(self.io_event.raw());
                let mut written = 0u32;
                let ok = unsafe {
                    WriteFile(self.handle.raw(), data.as_ptr(), len, &mut written, &mut ov)
                };
                if ok == 0 {
                    let err = io::Error::last_os_error();
                    if err.raw_os_error() != Some(ERROR_IO_PENDING) {
                        return Err(err);
                    }
                    let wait = unsafe { WaitForSingleObject(self.io_event.raw(), timeout_ms) };
                    if wait != WAIT_OBJECT_0 {
                        cancel_and_drain(self.handle.raw(), &mut ov);
                        return Err(io::Error::from(io::ErrorKind::TimedOut));
                    }
                    if unsafe { GetOverlappedResult(self.handle.raw(), &mut ov, &mut written, 1) }
                        == 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                }
                data = &data[written as usize..];
            }
            Ok(())
        }

        pub(super) fn flush(&mut self) -> io::Result<()> {
            // Never call FlushFileBuffers on a server pipe: it blocks indefinitely until the
            // peer reads buffered bytes, hanging Stop broadcasts and listener Drop::join.
            Ok(())
        }

        pub(super) fn read_line_until(&mut self, wait: Wait<'_>) -> io::Result<String> {
            let mut tmp = [0u8; 4096];
            loop {
                if let Some(rel) = self.buf[self.pos..].iter().position(|&b| b == b'\n') {
                    let end = self.pos + rel + 1;
                    let line = String::from_utf8(self.buf[self.pos..end].to_vec())
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    if end == self.buf.len() {
                        self.buf.clear();
                        self.pos = 0;
                    } else {
                        self.pos = end;
                    }
                    return Ok(line);
                }
                let wait_ms = match wait {
                    Wait::Until(deadline) => {
                        let now = Instant::now();
                        if now >= deadline {
                            return Err(io::Error::from(io::ErrorKind::TimedOut));
                        }
                        deadline
                            .saturating_duration_since(now)
                            .as_millis()
                            .clamp(1, u32::MAX as u128 - 1) as u32
                    }
                    Wait::Watch(shutdown) => {
                        if shutdown.load(Ordering::Acquire) {
                            return Err(io::Error::from(io::ErrorKind::TimedOut));
                        }
                        50
                    }
                };
                self.io_event.reset();
                let mut ov = Overlapped::with_event(self.io_event.raw());
                let mut got = 0u32;
                let ok = unsafe {
                    ReadFile(
                        self.handle.raw(),
                        tmp.as_mut_ptr(),
                        tmp.len() as u32,
                        &mut got,
                        &mut ov,
                    )
                };
                if ok == 0 {
                    let err = io::Error::last_os_error();
                    match err.raw_os_error() {
                        Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED) => {
                            return Err(io::ErrorKind::UnexpectedEof.into());
                        }
                        Some(ERROR_IO_PENDING) => {
                            let w = unsafe { WaitForSingleObject(self.io_event.raw(), wait_ms) };
                            if w == WAIT_TIMEOUT {
                                cancel_and_drain(self.handle.raw(), &mut ov);
                                if matches!(wait, Wait::Watch(_)) {
                                    continue;
                                }
                                return Err(io::Error::from(io::ErrorKind::TimedOut));
                            }
                            if w != WAIT_OBJECT_0 {
                                cancel_and_drain(self.handle.raw(), &mut ov);
                                return Err(io::Error::last_os_error());
                            }
                            if unsafe {
                                GetOverlappedResult(self.handle.raw(), &mut ov, &mut got, 1)
                            } == 0
                            {
                                let r_err = io::Error::last_os_error();
                                if matches!(
                                    r_err.raw_os_error(),
                                    Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED)
                                ) {
                                    return Err(io::ErrorKind::UnexpectedEof.into());
                                }
                                return Err(r_err);
                            }
                        }
                        _ => return Err(err),
                    }
                }
                if got == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                if self.pos > 0 {
                    self.buf.drain(..self.pos);
                    self.pos = 0;
                }
                self.buf.extend_from_slice(&tmp[..got as usize]);
            }
        }
    }

    impl Drop for WinPipeStream {
        fn drop(&mut self) {
            if self.is_server {
                unsafe {
                    let _ = DisconnectNamedPipe(self.handle.raw());
                }
            }
        }
    }
}

#[cfg(windows)]
type Stream = win_pipe::WinPipeStream;
#[cfg(not(windows))]
type Stream = LocalStream;

/// Dropping the handle closes the listener (including all attached streams).
/// Interprocess reclaims its own socket path when the listener exits.
pub struct IpcStopListener {
    shutdown: Arc<AtomicBool>,
    #[cfg(windows)]
    wake_event: Option<Arc<win_pipe::OwnedHandle>>,
    handle: Option<JoinHandle<()>>,
    #[cfg(unix)]
    _lock_file: Option<std::fs::File>,
}

impl IpcStopListener {
    fn spawn(
        name: &str,
        #[cfg(windows)] wake_event: Option<Arc<win_pipe::OwnedHandle>>,
        #[cfg(unix)] lock_file: Option<std::fs::File>,
        run: impl FnOnce(Arc<AtomicBool>) + Send + 'static,
    ) -> io::Result<Self> {
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = shutdown.clone();
        let handle = thread::Builder::new().name(name.into()).spawn(move || {
            run(flag);
        })?;
        Ok(Self {
            shutdown,
            #[cfg(windows)]
            wake_event,
            handle: Some(handle),
            #[cfg(unix)]
            _lock_file: lock_file,
        })
    }
}

impl Drop for IpcStopListener {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        #[cfg(windows)]
        if let Some(ev) = &self.wake_event {
            ev.signal();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(unix)]
fn acquire_unix_endpoint_lock(ep: &str) -> io::Result<Option<std::fs::File>> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    if !(ep.contains('/') || ep.ends_with(".sock")) {
        return Ok(None);
    }
    let path = std::path::Path::new(ep);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let lock_path = format!("{ep}.lock");
    if let Ok(meta) = std::fs::symlink_metadata(&lock_path)
        && meta.file_type().is_symlink()
    {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "refusing symlink endpoint lock",
        ));
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)?;
    let opened = file.metadata()?;
    let current = std::fs::symlink_metadata(&lock_path)?;
    if current.file_type().is_symlink()
        || !opened.file_type().is_file()
        || opened.dev() != current.dev()
        || opened.ino() != current.ino()
    {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "refusing replaced or symlink endpoint lock",
        ));
    }
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "active listener holds endpoint lock",
            ));
        }
        Err(std::fs::TryLockError::Error(e)) => return Err(e),
    }
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || !meta.file_type().is_socket() {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "refusing to overwrite non-socket path",
            ));
        }
        match std::os::unix::net::UnixStream::connect(path) {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "live listener active",
                ));
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                ) =>
            {
                std::fs::remove_file(path)?;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(Some(file))
}

fn reply(ok: bool, message: impl Into<String>, held_after: u32) -> IpcReply {
    IpcReply {
        ok,
        message: message.into(),
        held_after,
    }
}

#[cfg(windows)]
fn drain_reply_delivery(stream: &mut Stream) {
    // Wait briefly for the client to read the reply and close (ERROR_BROKEN_PIPE), avoiding
    // DisconnectNamedPipe discarding unread bytes while staying strictly bounded (zero FlushFileBuffers).
    let _ = stream.read_line_until(Wait::Until(Instant::now() + Duration::from_millis(200)));
}

fn write_message(stream: &mut Stream, message: &impl Serialize) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(message)?;
    bytes.push(b'\n');
    stream.write_all(&bytes)?;
    stream.flush()
}

#[cfg(windows)]
fn write_message_bounded(
    stream: &mut Stream,
    message: &impl Serialize,
    timeout_ms: u32,
) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(message)?;
    bytes.push(b'\n');
    stream.write_all_timeout(&bytes, timeout_ms)
}

#[cfg(not(windows))]
fn pending(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

enum Wait<'a> {
    Until(Instant),
    Watch(&'a AtomicBool),
}

#[cfg(windows)]
fn receive<T: DeserializeOwned>(stream: &mut Stream, wait: Wait<'_>) -> io::Result<T> {
    let line = stream.read_line_until(wait)?;
    serde_json::from_str(&line).map_err(Into::into)
}

#[cfg(not(windows))]
fn receive<T: DeserializeOwned>(reader: &mut BufReader<Stream>, wait: Wait<'_>) -> io::Result<T> {
    let stream = reader.get_ref();
    let poll = matches!(wait, Wait::Until(_));
    stream.set_nonblocking(poll)?;
    if !poll {
        stream.set_recv_timeout(Some(Duration::from_millis(50)))?;
    }
    let mut line = String::new();
    loop {
        match reader.read_line(&mut line) {
            Err(e) if pending(&e) => {
                let done = match wait {
                    Wait::Until(end) => Instant::now() >= end,
                    Wait::Watch(shutdown) => shutdown.load(Ordering::Acquire),
                };
                if done {
                    return Err(e);
                }
                if poll {
                    thread::sleep(Duration::from_millis(2));
                }
            }
            Err(e) => return Err(e),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(_) => return serde_json::from_str(&line).map_err(Into::into),
        }
    }
}

fn stop_attached(attached: &mut Vec<Stream>) -> (u32, u32) {
    // Broadcast first. All replies share the same deadline, even if one peer stalls.
    let (mut held, mut unresolved) = (0u32, 0u32);
    attached.retain_mut(|peer| {
        #[cfg(windows)]
        let sent = write_message_bounded(peer, &IpcCommand::Stop, 200);
        #[cfg(not(windows))]
        let sent = write_message(peer, &IpcCommand::Stop);
        if sent.is_ok() {
            true
        } else {
            unresolved = unresolved.saturating_add(1);
            false
        }
    });
    let end = Instant::now() + Duration::from_secs(2);
    for peer in attached.drain(..) {
        #[cfg(windows)]
        let got = {
            let mut peer = peer;
            receive::<IpcReply>(&mut peer, Wait::Until(end))
        };
        #[cfg(not(windows))]
        let got = receive::<IpcReply>(&mut BufReader::new(peer), Wait::Until(end));
        match got {
            Ok(ack) => {
                held = held.saturating_add(ack.held_after);
                if !ack.ok {
                    unresolved = unresolved.saturating_add(1);
                }
            }
            Err(_) => unresolved = unresolved.saturating_add(1),
        }
    }
    (held, unresolved)
}

/// Binds an exclusive control endpoint. Attached sessions release before the owner stops.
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
    #[cfg(unix)]
    let lock_file = acquire_unix_endpoint_lock(&ep)?;
    #[cfg(windows)]
    let (mut listener, wake_event) = win_pipe::WinPipeListener::bind(&ep)?;
    #[cfg(not(windows))]
    let listener = ListenerOptions::new()
        .name(resolve_name(&ep)?)
        .nonblocking(ListenerNonblockingMode::Accept)
        .try_overwrite(false)
        .create_sync()?;

    IpcStopListener::spawn(
        "deskdive-ipc-listener",
        #[cfg(windows)]
        Some(wake_event),
        #[cfg(unix)]
        lock_file,
        move |shutdown| {
            let mut attached = Vec::<Stream>::new();
            while !shutdown.load(Ordering::Acquire) {
                #[cfg(windows)]
                attached.retain(win_pipe::WinPipeStream::is_connected);
                #[cfg(not(windows))]
                attached.retain_mut(|peer| matches!(peer.read(&mut [0]), Err(e) if pending(&e)));
                let stream = match listener.accept() {
                    Ok(stream) => stream,
                    Err(_) if shutdown.load(Ordering::Acquire) => break,
                    Err(_) => {
                        thread::sleep(Duration::from_millis(20));
                        continue;
                    }
                };
                if shutdown.load(Ordering::Acquire) {
                    break;
                }
                let deadline = Instant::now() + Duration::from_secs(2);
                #[cfg(windows)]
                let (command, mut stream) = {
                    let mut stream = stream;
                    (receive(&mut stream, Wait::Until(deadline)), stream)
                };
                #[cfg(not(windows))]
                let (command, mut stream) = {
                    let mut reader = BufReader::new(stream);
                    (
                        receive(&mut reader, Wait::Until(deadline)),
                        reader.into_inner(),
                    )
                };
                let response = match command {
                    Ok(IpcCommand::Attach) => {
                        if write_message(&mut stream, &reply(true, "attached", 0)).is_ok() {
                            attached.push(stream);
                        }
                        continue;
                    }
                    Ok(IpcCommand::Stop) => {
                        let (attached_held, unresolved) = stop_attached(&mut attached);
                        let held = attached_held.saturating_add(on_stop());
                        let response = if unresolved > 0 {
                            reply(
                                false,
                                format!(
                                    "session stopped with {unresolved} unresponsive attached client(s); held input unverified"
                                ),
                                held.max(unresolved),
                            )
                        } else if held > 0 {
                            reply(
                                false,
                                format!("session stopped with held_after={held}"),
                                held,
                            )
                        } else {
                            reply(true, "session stopped", 0)
                        };
                        let _ = write_message(&mut stream, &response);
                        #[cfg(windows)]
                        drain_reply_delivery(&mut stream);
                        break;
                    }
                    Ok(IpcCommand::Resume) => match &on_resume {
                        Some(cb) => match cb() {
                            Ok(message) => reply(true, message, 0),
                            Err(message) => reply(false, message, 0),
                        },
                        None => reply(false, "session does not support local resume", 0),
                    },
                    Ok(IpcCommand::Ping) => reply(true, "alive", 0),
                    Err(e) => reply(false, format!("invalid IPC command: {e}"), 0),
                };
                let _ = write_message(&mut stream, &response);
                #[cfg(windows)]
                drain_reply_delivery(&mut stream);
            }
        },
    )
}

/// Binds a control listener without local resume.
pub fn start_ipc_stop_listener<F>(endpoint: Option<&str>, on_stop: F) -> io::Result<IpcStopListener>
where
    F: Fn() -> u32 + Send + Sync + 'static,
{
    start_ipc_control_listener(endpoint, on_stop, None::<fn() -> Result<String, String>>)
}

#[cfg(windows)]
fn request(endpoint: Option<&str>, cmd: IpcCommand) -> io::Result<(Stream, IpcReply)> {
    let ep = endpoint
        .map(str::to_string)
        .unwrap_or_else(default_ipc_endpoint);
    let mut stream = win_pipe::WinPipeStream::connect_bounded(&ep, Duration::from_millis(1500))?;
    write_message(&mut stream, &cmd)?;
    let reply = receive(
        &mut stream,
        Wait::Until(Instant::now() + Duration::from_secs(3)),
    )?;
    Ok((stream, reply))
}

#[cfg(not(windows))]
fn request(endpoint: Option<&str>, cmd: IpcCommand) -> io::Result<(BufReader<Stream>, IpcReply)> {
    let ep = endpoint
        .map(str::to_string)
        .unwrap_or_else(default_ipc_endpoint);
    let mut stream = Stream::connect(resolve_name(&ep)?)?;
    let timeout = Duration::from_secs(3);
    let _ = stream.set_send_timeout(Some(timeout));
    write_message(&mut stream, &cmd)?;
    let mut reader = BufReader::new(stream);
    let reply = receive(&mut reader, Wait::Until(Instant::now() + timeout))?;
    Ok((reader, reply))
}

/// Sends a single command to a live DeskDive listener.
pub fn send_ipc_command(endpoint: Option<&str>, cmd: IpcCommand) -> io::Result<IpcReply> {
    request(endpoint, cmd).map(|(_, reply)| reply)
}

/// Keeps the owner connection open until this attached session exits.
pub struct IpcAttachGuard {
    _watcher: IpcStopListener,
}

pub fn attach_ipc_owner(
    endpoint: Option<&str>,
    on_stop: impl FnOnce() -> u32 + Send + 'static,
) -> io::Result<IpcAttachGuard> {
    let (mut reader, ack) = request(endpoint, IpcCommand::Attach)?;
    if !ack.ok {
        return Err(io::Error::other(ack.message));
    }
    let watcher = IpcStopListener::spawn(
        "deskdive-ipc-attach",
        #[cfg(windows)]
        None,
        #[cfg(unix)]
        None,
        move |shutdown| {
            // Keep the handshake reader: Stop can arrive in the same read as the ACK.
            let stop = matches!(
                receive(&mut reader, Wait::Watch(&shutdown)),
                Ok(IpcCommand::Stop)
            );
            if stop || !shutdown.load(Ordering::Acquire) {
                let held = on_stop();
                if stop {
                    #[cfg(windows)]
                    let out = &mut reader;
                    #[cfg(not(windows))]
                    let out = reader.get_mut();
                    let _ = write_message(out, &reply(true, "attached stopped", held));
                }
            }
        },
    )?;
    Ok(IpcAttachGuard { _watcher: watcher })
}
