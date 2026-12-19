#![cfg(unix)]

// The real installer keeps a SHA256SUMS line only when the normalized second
// field is exactly the release asset and that line occurs once. Zero matches
// and two matches both exit 1 before tar and before any Cargo source build.

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;

const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;

fn release_asset() -> String {
    let kernel = command_stdout("uname", &["-s"]);
    let machine = command_stdout("uname", &["-m"]);
    let platform = match kernel.as_str() {
        "Linux" => "unknown-linux-gnu",
        "Darwin" => "apple-darwin",
        other => panic!("install.sh rejects operating system {other}"),
    };
    let arch = match machine.as_str() {
        "x86_64" | "amd64" => "x86_64",
        "arm64" | "aarch64" => "aarch64",
        other => panic!("install.sh rejects architecture {other}"),
    };
    format!("deskdive-{arch}-{platform}.tar.gz")
}

fn command_stdout(program: &str, args: &[&str]) -> String {
    let output = Command::new(program).args(args).output().unwrap();
    assert!(output.status.success(), "{program} {args:?} failed");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn checksum_line(byte: char, name: &str) -> String {
    format!("{}  {name}\n", byte.to_string().repeat(64))
}

/// Mirrors the field rule in `scripts/install.sh`: two fields, then a leading
/// `*` or `./` stripped from the name. Used only to check the fixture.
fn counted_entries(sums: &str, asset: &str) -> usize {
    sums.lines()
        .filter(|line| {
            let mut fields = line.trim_end_matches('\r').split_whitespace();
            let (Some(_hash), Some(raw_name)) = (fields.next(), fields.next()) else {
                return false;
            };
            if fields.next().is_some() {
                return false;
            }
            let name = raw_name.strip_prefix('*').unwrap_or(raw_name);
            let name = name.strip_prefix("./").unwrap_or(name);
            name == asset
        })
        .count()
}

#[test]
fn sha256sums_without_the_asset_line_aborts_and_installs_nothing() {
    let asset = release_asset();
    let sums = format!(
        "{}{}",
        checksum_line('a', "other-asset.tar.gz"),
        checksum_line('b', &format!("{asset}.sig"))
    );
    assert_eq!(counted_entries(&sums, &asset), 0);
    assert_rejects_checksum_entries("missing-line", &asset, &sums);
}

#[test]
fn sha256sums_with_two_asset_lines_aborts_and_installs_nothing() {
    let asset = release_asset();
    // Two exact field-2 matches. install.sh counts both and rejects n != 1;
    // it does not keep the last line and continue.
    let sums = format!(
        "{}{}",
        checksum_line('a', &asset),
        checksum_line('b', &asset)
    );
    assert_eq!(counted_entries(&sums, &asset), 2);
    assert_rejects_checksum_entries("duplicate-line", &asset, &sums);
}

fn assert_rejects_checksum_entries(label: &str, asset: &str, sums: &str) {
    let case = CaseDir::new(label);
    let install = case.path.join("install");
    let sentinel = case.path.join("cargo-invoked");
    let stub = case.path.join("stub");
    install_cargo_stub(&stub);
    let home = case.path.join("home");
    let tmp = case.path.join("tmp");
    let path = format!(
        "{}:{}",
        stub.display(),
        std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into())
    );
    let server = Server::spawn(vec![
        (format!("/{asset}"), b"not-a-release-archive\n".to_vec()),
        ("/SHA256SUMS".to_string(), sums.as_bytes().to_vec()),
    ]);
    let base = format!("http://{}:{}", server.addr.ip(), server.addr.port());
    let home_ref = home.to_str().unwrap();
    let tmp_ref = tmp.to_str().unwrap();
    let install_ref = install.to_str().unwrap();
    let sentinel_ref = sentinel.to_str().unwrap();
    let env = [
        ("PATH", path.as_str()),
        ("HOME", home_ref),
        ("TMPDIR", tmp_ref),
        ("DESKDIVE_BASE_URL", base.as_str()),
        ("DESKDIVE_INSTALL_DIR", install_ref),
        ("CARGO_SENTINEL", sentinel_ref),
    ];
    assert!(env.iter().all(|(key, _)| *key != "DESKDIVE_NO_BUILD"));
    let captured = run_install(&case.path, &env);
    let hits = server.hits();
    drop(server);

    let stdout = String::from_utf8_lossy(&captured.stdout);
    let stderr = String::from_utf8_lossy(&captured.stderr);
    assert_eq!(
        captured.status.code(),
        Some(1),
        "stdout={stdout:?} stderr={stderr:?}"
    );
    assert_eq!(stdout, "");
    assert_eq!(
        stderr,
        format!("DeskDive: Missing or invalid SHA256SUMS entry for {asset}.\n")
    );
    assert!(
        !sentinel.exists(),
        "source build ran: {}",
        fs::read_to_string(&sentinel).unwrap_or_default()
    );
    assert_eq!(
        hits,
        vec![format!("200 /{asset}"), "200 /SHA256SUMS".to_string()]
    );
    assert!(install.is_dir(), "install directory was not created");
    assert!(
        fs::read_dir(&install).unwrap().next().is_none(),
        "install directory was not left empty"
    );
    assert_no_deskdive(&case.path);
}

fn install_cargo_stub(dir: &Path) {
    let path = dir.join("cargo");
    fs::write(
        &path,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" > \"$CARGO_SENTINEL\"\nexit 1\n",
    )
    .unwrap();
    let mut permissions = fs::metadata(&path).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&path, permissions).unwrap();
}

fn assert_no_deskdive(root: &Path) {
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            assert_ne!(
                entry.file_name(),
                "deskdive",
                "installed {}",
                entry.path().display()
            );
            if entry.file_type().unwrap().is_dir() {
                pending.push(entry.path());
            }
        }
    }
}

struct CaseDir {
    path: PathBuf,
}

impl CaseDir {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "deskdive-sums-entries-{label}-{}-{n}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(path.join("home")).unwrap();
        fs::create_dir_all(path.join("tmp")).unwrap();
        fs::create_dir_all(path.join("stub")).unwrap();
        Self { path }
    }
}

impl Drop for CaseDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct Server {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    hits: Arc<Mutex<Vec<String>>>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    fn spawn(files: Vec<(String, Vec<u8>)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(Mutex::new(Vec::new()));
        let stop_thread = Arc::clone(&stop);
        let hits_thread = Arc::clone(&hits);
        let thread = thread::Builder::new()
            .name(format!("sums-http-{}", addr.port()))
            .spawn(move || serve(listener, files, stop_thread, hits_thread))
            .unwrap();
        Self {
            addr,
            stop,
            hits,
            thread: Some(thread),
        }
    }

    fn hits(&self) -> Vec<String> {
        self.hits.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve(
    listener: TcpListener,
    files: Vec<(String, Vec<u8>)>,
    stop: Arc<AtomicBool>,
    hits: Arc<Mutex<Vec<String>>>,
) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let _ = respond(stream, &files, &hits);
            }
            Err(err)
                if err.kind() == ErrorKind::WouldBlock || err.kind() == ErrorKind::Interrupted =>
            {
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break,
        }
    }
}

fn respond(
    mut stream: TcpStream,
    files: &[(String, Vec<u8>)],
    hits: &Mutex<Vec<String>>,
) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 512];
    while !buf.windows(4).any(|window| window == b"\r\n\r\n") && buf.len() < 8192 {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    let Ok(text) = String::from_utf8(buf) else {
        return write_response(&mut stream, "400 Bad Request", &[]);
    };
    let path = text
        .lines()
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("");
    let body = files
        .iter()
        .find(|(name, _)| name == path)
        .map(|(_, body)| body.as_slice());
    let (status, body) = match body {
        Some(body) => ("200 OK", body),
        None => ("404 Not Found", &[][..]),
    };
    hits.lock()
        .unwrap()
        .push(format!("{} {path}", &status[..3]));
    write_response(&mut stream, status, body)
}

fn write_response(stream: &mut TcpStream, status: &str, body: &[u8]) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    stream.flush()
}

struct Captured {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn run_install(cwd: &Path, env: &[(&str, &str)]) -> Captured {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scripts/install.sh");
    assert!(script.is_file(), "missing {}", script.display());
    let mut command = Command::new("sh");
    command
        .arg(&script)
        .current_dir(cwd)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let stdout_thread = thread::spawn(move || read_capped(stdout));
    let stderr_thread = thread::spawn(move || read_capped(stderr));
    let mut reaped = ReapedChild { child: Some(child) };
    let status = reaped.wait_bounded(Duration::from_secs(5));
    Captured {
        status,
        stdout: stdout_thread.join().unwrap(),
        stderr: stderr_thread.join().unwrap(),
    }
}

fn read_capped(mut reader: impl Read) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        if buf.len() >= 65_536 {
            break;
        }
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let room = 65_536 - buf.len();
                buf.extend_from_slice(&chunk[..n.min(room)]);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    buf
}

struct ReapedChild {
    child: Option<Child>,
}

impl ReapedChild {
    fn wait_bounded(&mut self, limit: Duration) -> ExitStatus {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(status) = self.child.as_mut().unwrap().try_wait().unwrap() {
                self.child.take();
                return status;
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let pid = self.child.as_ref().unwrap().id();
        signal_group(pid, SIGTERM);
        let kill_at = Instant::now() + Duration::from_millis(300);
        loop {
            if let Some(status) = self.child.as_mut().unwrap().try_wait().unwrap() {
                self.child.take();
                return status;
            }
            if Instant::now() >= kill_at {
                signal_group(pid, SIGKILL);
                let status = self.child.as_mut().unwrap().wait().unwrap();
                self.child.take();
                return status;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for ReapedChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            signal_group(child.id(), SIGKILL);
            let _ = child.wait();
        }
    }
}

fn signal_group(pid: u32, signal: i32) {
    let name = if signal == SIGTERM { "TERM" } else { "KILL" };
    let group = format!("-{pid}");
    let killed = Command::new("kill")
        .args(["-s", name, "--", &group])
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if !killed {
        let _ = Command::new("kill").args(["-s", name, &group]).status();
    }
}
