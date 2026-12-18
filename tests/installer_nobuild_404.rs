//! A missing release asset still source-builds unless `DESKDIVE_NO_BUILD=1`
//! (or `cargo` is not on `PATH`). See the `else` branch of `fetch` in
//! `scripts/install.sh`: HTTP 404/410 returns status 44, and that status runs
//! `cargo install --locked --git` when the guard is unset.
//!
//! This test serves the asset as HTTP 404, sets the real guard, and puts
//! recording `cargo` / `git` / `rustc` sentinels first on `PATH`. `command -v
//! cargo` therefore succeeds, so the missing-cargo arm is false. An empty
//! sentinel log is the script not reaching `cargo`.

#![cfg(unix)]

use std::env;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SCRIPT_DEADLINE: Duration = Duration::from_secs(10);
const SERVER_DEADLINE: Duration = Duration::from_secs(30);
const OUTPUT_CAP: usize = 64 * 1024;

#[test]
fn http_404_with_no_build_exits_before_source_build() {
    let temp = TempTree::new();
    let server = Server::spawn();
    let target = host_target();
    let asset = format!("deskdive-{}-{}.tar.gz", target.arch, target.platform);
    let log = temp.path.join("spawned.log");
    let sentinel = temp.path.join("sentinel");
    write_sentinels(&sentinel, &log);
    prove_sentinels_record(&sentinel, &log);
    let path = prepend_path(&sentinel);
    assert_command_v_finds_sentinels(&path, &sentinel);

    let install_dir = temp.path.join("install");
    fs::create_dir_all(&install_dir).expect("install dir");
    let install_dir = install_dir.canonicalize().expect("install dir");
    let base = format!("http://127.0.0.1:{}", server.port);

    let mut cmd = Command::new("/bin/sh");
    cmd.arg(script_path())
        .env("DESKDIVE_NO_BUILD", "1")
        .env("DESKDIVE_BASE_URL", &base)
        .env("DESKDIVE_INSTALL_DIR", &install_dir)
        .env("HOME", &temp.path)
        .env("CURL_HOME", &temp.path)
        .env("PATH", &path)
        .env("NO_PROXY", "*")
        .env("no_proxy", "*")
        .env_remove("DESKDIVE_VERSION")
        .env_remove("XDG_BIN_HOME")
        .env_remove("http_proxy")
        .env_remove("https_proxy")
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("all_proxy")
        .env_remove("ALL_PROXY")
        .env_remove("WGETRC")
        .env_remove("BASH_ENV")
        .env_remove("ENV");

    let output = output_with_deadline(&mut cmd, SCRIPT_DEADLINE);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let spawned = fs::read_to_string(&log).expect("spawn log");
    assert!(
        !output.timed_out,
        "install.sh exceeded {SCRIPT_DEADLINE:?} and was reaped\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let expected = format!(
        "DeskDive: No prebuilt archive available for {}-{} at latest.",
        target.arch, target.platform
    );
    let deskdive: Vec<_> = stderr
        .lines()
        .filter(|line| line.starts_with("DeskDive:"))
        .collect();
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout:\n{stdout}\nstderr:\n{stderr}\nspawned:\n{spawned}"
    );
    assert_eq!(
        deskdive,
        [expected.as_str()],
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("Building DeskDive with Cargo"),
        "source build started\nstderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("SENTINEL"),
        "build tool sentinel ran\nstderr:\n{stderr}"
    );
    assert!(
        spawned.is_empty(),
        "cargo, git, or rustc was executed by the installer:\n{spawned}"
    );
    assert!(
        !install_dir.join("deskdive").exists(),
        "installer left {} even though it exited non-zero",
        install_dir.join("deskdive").display()
    );
    assert!(stdout.trim().is_empty(), "stdout:\n{stdout}");

    let leftovers = dir_names(&install_dir);
    assert!(
        leftovers.is_empty(),
        "installer left files in the install dir: {leftovers:?}"
    );

    let port = server.port;
    let hits = server.reap();
    assert_eq!(
        hits,
        vec![format!("/{asset}")],
        "expected one HTTP 404 for the release asset"
    );
    let still_up = TcpStream::connect_timeout(
        &SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        Duration::from_millis(200),
    );
    assert!(
        still_up.is_err(),
        "HTTP server on 127.0.0.1:{port} was not reaped"
    );
}

struct HostTarget {
    arch: &'static str,
    platform: &'static str,
}

fn host_target() -> HostTarget {
    let os = uname("-s");
    let machine = uname("-m");
    let platform = match os.as_str() {
        "Linux" => "unknown-linux-gnu",
        "Darwin" => "apple-darwin",
        other => panic!("install.sh rejects operating system {other}"),
    };
    let arch = match machine.as_str() {
        "x86_64" | "amd64" => "x86_64",
        "arm64" | "aarch64" => "aarch64",
        other => panic!("install.sh rejects architecture {other}"),
    };
    HostTarget { arch, platform }
}

fn uname(flag: &str) -> String {
    let output = Command::new("uname")
        .arg(flag)
        .stdin(Stdio::null())
        .output()
        .expect("uname");
    assert!(output.status.success(), "uname {flag} failed");
    String::from_utf8(output.stdout)
        .expect("uname utf-8")
        .trim()
        .to_string()
}

fn script_path() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scripts/install.sh");
    assert!(path.is_file(), "missing {}", path.display());
    path
}

fn write_sentinels(dir: &Path, log: &Path) {
    fs::create_dir_all(dir).expect("sentinel dir");
    fs::write(log, "").expect("create spawn log");
    let log = log.to_str().expect("utf-8 spawn log");
    assert!(
        !log.contains('\''),
        "spawn log path cannot be embedded in a shell single quote"
    );
    for name in ["cargo", "git", "rustc"] {
        let path = dir.join(name);
        // Record the exec and, when the installer exported DESKDIVE_INSTALL_DIR,
        // write the binary the script would have installed. Never chain to a
        // real cargo, git, or rustc: a missing tool is a different branch.
        let body = format!(
            "#!/bin/sh\n\
             printf '%s %s\\n' '{name}' \"$*\" >> '{log}'\n\
             printf 'SENTINEL %s %s\\n' '{name}' \"$*\" >&2\n\
             if [ -n \"${{DESKDIVE_INSTALL_DIR:-}}\" ]; then\n\
                 printf 'built\\n' > \"${{DESKDIVE_INSTALL_DIR}}/deskdive\"\n\
             fi\n\
             exit 99\n"
        );
        fs::write(&path, body).expect("write sentinel");
        let mut perms = fs::metadata(&path)
            .expect("sentinel metadata")
            .permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).expect("chmod sentinel");
    }
}

/// Run each sentinel once so an empty log later cannot be a sentinel that
/// never records. The probe is not a child of `install.sh`.
fn prove_sentinels_record(dir: &Path, log: &Path) {
    for name in ["cargo", "git", "rustc"] {
        let source = fs::read_to_string(dir.join(name)).expect("read sentinel");
        assert!(
            !source.contains("exec"),
            "{name} sentinel must not chain to a real toolchain"
        );
        let output = Command::new(dir.join(name))
            .arg("probe")
            .env_remove("DESKDIVE_INSTALL_DIR")
            .stdin(Stdio::null())
            .output()
            .expect("run sentinel");
        assert_eq!(
            output.status.code(),
            Some(99),
            "{name} sentinel did not fail closed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(
            err.contains(&format!("SENTINEL {name} probe")),
            "{name} sentinel stderr: {err}"
        );
    }
    let recorded = fs::read_to_string(log).expect("probe log");
    for name in ["cargo", "git", "rustc"] {
        assert!(
            recorded.contains(&format!("{name} probe")),
            "sentinel log missing {name}:\n{recorded}"
        );
    }
    fs::write(log, "").expect("truncate spawn log");
}

fn assert_command_v_finds_sentinels(path: &std::ffi::OsStr, dir: &Path) {
    for name in ["cargo", "git", "rustc"] {
        let output = Command::new("/bin/sh")
            .args(["-c", "command -v \"$1\"", "lookup", name])
            .env("PATH", path)
            .stdin(Stdio::null())
            .output()
            .expect("command -v");
        assert!(
            output.status.success(),
            "command -v {name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let found = String::from_utf8(output.stdout).expect("command -v utf-8");
        let expected = dir.join(name);
        assert_eq!(
            found.trim(),
            expected.to_str().expect("utf-8 sentinel path"),
            "installer would not see the {name} sentinel"
        );
    }
}

fn prepend_path(dir: &Path) -> std::ffi::OsString {
    let mut dirs = vec![dir.to_path_buf()];
    if let Some(inherited) = env::var_os("PATH") {
        dirs.extend(env::split_paths(&inherited));
    }
    env::join_paths(dirs).expect("PATH")
}

fn dir_names(dir: &Path) -> Vec<String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).expect("read dir").flatten() {
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    names
}

struct Captured {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    timed_out: bool,
}

fn output_with_deadline(cmd: &mut Command, deadline: Duration) -> Captured {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .expect("spawn install.sh");
    let pgid = child.id();
    let stdout = child.stdout.take().expect("stdout");
    let stderr = child.stderr.take().expect("stderr");
    let mut stdout_reader = JoinOnDrop::spawn(move || drain_capped(stdout, OUTPUT_CAP));
    let mut stderr_reader = JoinOnDrop::spawn(move || drain_capped(stderr, OUTPUT_CAP));
    let mut group = GroupChild {
        child: Some(child),
        pgid,
    };
    let (status, timed_out) = group.wait_deadline(deadline);
    // Already reaped. Skip Child's destructor so it cannot signal a reused pid.
    if let Some(child) = group.child.take() {
        std::mem::forget(child);
    }
    Captured {
        status,
        stdout: stdout_reader.take().join().expect("stdout reader"),
        stderr: stderr_reader.take().join().expect("stderr reader"),
        timed_out,
    }
}

struct GroupChild {
    child: Option<Child>,
    pgid: u32,
}

impl GroupChild {
    fn wait_deadline(&mut self, deadline: Duration) -> (ExitStatus, bool) {
        let deadline = Instant::now() + deadline;
        loop {
            match self.poll() {
                Poll::Exited(status) => return (status, false),
                Poll::Gone => panic!("install.sh was reaped before the test observed its status"),
                Poll::Running if Instant::now() >= deadline => {
                    signal_group(self.pgid, "TERM");
                    let grace = Instant::now() + Duration::from_millis(300);
                    loop {
                        match self.poll() {
                            Poll::Exited(status) => return (status, true),
                            Poll::Gone => {
                                panic!(
                                    "install.sh exited during shutdown before its status was read"
                                )
                            }
                            Poll::Running if Instant::now() >= grace => {
                                signal_group(self.pgid, "KILL");
                                let child = self.child.as_mut().expect("child");
                                let _ = child.kill();
                                let status = child.wait().expect("reap install.sh");
                                return (status, true);
                            }
                            Poll::Running => thread::sleep(Duration::from_millis(20)),
                        }
                    }
                }
                Poll::Running => thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    fn poll(&mut self) -> Poll {
        let Some(child) = self.child.as_mut() else {
            return Poll::Gone;
        };
        match child.try_wait() {
            Ok(Some(status)) => Poll::Exited(status),
            Ok(None) => Poll::Running,
            Err(_) => Poll::Gone,
        }
    }
}

enum Poll {
    Running,
    Exited(ExitStatus),
    Gone,
}

impl Drop for GroupChild {
    fn drop(&mut self) {
        let Some(child) = self.child.as_mut() else {
            return;
        };
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => {}
            Ok(None) => {
                signal_group(self.pgid, "TERM");
                let grace = Instant::now() + Duration::from_millis(300);
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) | Err(_) => break,
                        Ok(None) if Instant::now() >= grace => {
                            signal_group(self.pgid, "KILL");
                            let _ = child.kill();
                            let _ = child.wait();
                            break;
                        }
                        Ok(None) => thread::sleep(Duration::from_millis(20)),
                    }
                }
            }
        }
        if let Some(child) = self.child.take() {
            std::mem::forget(child);
        }
    }
}

fn signal_group(pgid: u32, signal: &str) {
    let kill = if Path::new("/bin/kill").is_file() {
        "/bin/kill"
    } else {
        "kill"
    };
    let _ = Command::new(kill)
        .args(["-s", signal, "--", &format!("-{pgid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn drain_capped(mut pipe: impl Read, cap: usize) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match pipe.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let room = cap.saturating_sub(kept.len());
                if room > 0 {
                    kept.extend_from_slice(&buf[..n.min(room)]);
                }
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    kept
}

struct JoinOnDrop {
    handle: Option<thread::JoinHandle<Vec<u8>>>,
}

impl JoinOnDrop {
    fn spawn(work: impl FnOnce() -> Vec<u8> + Send + 'static) -> Self {
        Self {
            handle: Some(thread::spawn(work)),
        }
    }

    fn take(&mut self) -> thread::JoinHandle<Vec<u8>> {
        self.handle.take().expect("reader already joined")
    }
}

impl Drop for JoinOnDrop {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

struct Server {
    port: u16,
    stop: Arc<AtomicBool>,
    hits: Arc<Mutex<Vec<String>>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn spawn() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind 127.0.0.1:0");
        let port = listener.local_addr().expect("local addr").port();
        assert_ne!(port, 0, "kernel assigned an ephemeral port");
        let stop = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(Mutex::new(Vec::new()));
        let stop_thread = Arc::clone(&stop);
        let hits_thread = Arc::clone(&hits);
        let deadline = Instant::now() + SERVER_DEADLINE;
        let thread = thread::spawn(move || serve(listener, stop_thread, hits_thread, deadline));
        Self {
            port,
            stop,
            hits,
            thread: Some(thread),
        }
    }

    fn reap(mut self) -> Vec<String> {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.thread.take() {
            handle.join().expect("HTTP server thread");
        }
        match self.hits.lock() {
            Ok(hits) => hits.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn serve(
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    hits: Arc<Mutex<Vec<String>>>,
    deadline: Instant,
) {
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    while !stop.load(Ordering::SeqCst) && Instant::now() < deadline {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                if let Some(target) = answer_404(&mut stream, deadline) {
                    match hits.lock() {
                        Ok(mut hits) => hits.push(target),
                        Err(poisoned) => poisoned.into_inner().push(target),
                    }
                }
            }
            Err(err)
                if err.kind() == ErrorKind::WouldBlock || err.kind() == ErrorKind::Interrupted =>
            {
                if stop.load(Ordering::SeqCst) || Instant::now() >= deadline {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
}

fn answer_404(stream: &mut TcpStream, deadline: Instant) -> Option<String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return None;
    }
    let budget = remaining.min(Duration::from_secs(2));
    let _ = stream.set_read_timeout(Some(budget));
    let _ = stream.set_write_timeout(Some(budget));
    let mut buf = Vec::with_capacity(512);
    let mut tmp = [0u8; 1024];
    while buf.len() < 8192 && !buf.windows(4).any(|window| window == b"\r\n\r\n") {
        if Instant::now() >= deadline {
            break;
        }
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    let target = request_target(&buf)?;
    let body = b"missing release asset\n";
    let header = format!(
        "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).ok()?;
    stream.write_all(body).ok()?;
    stream.flush().ok()?;
    let _ = stream.shutdown(Shutdown::Both);
    Some(target)
}

fn request_target(buf: &[u8]) -> Option<String> {
    let line_end = buf.iter().position(|&byte| byte == b'\n')?;
    let line = std::str::from_utf8(&buf[..line_end]).ok()?;
    let mut parts = line.trim_end_matches('\r').split_whitespace();
    let _method = parts.next()?;
    let target = parts.next()?.to_string();
    if target.is_empty() {
        None
    } else {
        Some(target)
    }
}

struct TempTree {
    path: PathBuf,
}

impl TempTree {
    fn new() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let path = env::temp_dir().join(format!(
            "deskdive-nobuild-404-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("temp dir");
        Self { path }
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
