//! A SHA256SUMS line that names the archive but not its bytes must abort
//! `scripts/install.sh` before install or a source build.

#![cfg(unix)]

use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[test]
fn mismatched_checksum_aborts_and_installs_nothing() {
    let archive = b"not a deskdive archive\n".to_vec();
    let digest = sha256_hex(&archive);
    // A 64-digit hex digest is a valid SHA256SUMS entry. Flipping one digit
    // stays on the comparison and reaches "SHA256 mismatch" rather than
    // "Missing or invalid SHA256SUMS entry".
    let forged = forge_digest(&digest);
    let asset = release_asset();
    let sums = format!("{forged}  {asset}\n");
    assert!(!sums.contains(&digest));

    let root = tempfile::tempdir().expect("temp dir");
    let install_dir = root.path().join("install");
    let home = root.path().join("home");
    fs::create_dir(&home).expect("home");
    let cargo_log = root.path().join("cargo-invoked");
    let fake_bin = root.path().join("bin");
    fs::create_dir(&fake_bin).expect("fake bin");
    // Ahead of PATH so a fallthrough into the status-44 source build records
    // a cargo invocation instead of cloning DeskDive from GitHub.
    write_executable(
        &fake_bin.join("cargo"),
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$DESKDIVE_TEST_CARGO_LOG\"\nexit 0\n",
    );

    let mut server = ReleaseServer::spawn(asset.clone(), archive, sums.into_bytes());
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/install.sh");
    let child = Command::new("sh")
        .arg(&script)
        .env(
            "DESKDIVE_BASE_URL",
            format!("http://127.0.0.1:{}", server.port),
        )
        .env("DESKDIVE_INSTALL_DIR", &install_dir)
        .env("DESKDIVE_VERSION", "v0.0.0-bad-checksum")
        .env("DESKDIVE_TEST_CARGO_LOG", &cargo_log)
        .env("HOME", &home)
        .env("PATH", prepend_path(&fake_bin))
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .env_remove("http_proxy")
        .env_remove("https_proxy")
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .env_remove("all_proxy")
        .env_remove("DESKDIVE_NO_BUILD")
        .env_remove("XDG_BIN_HOME")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn install.sh");
    let mut child = ReapChild(Some(child));
    let (status, stdout, stderr) = child_output(child.0.as_mut().expect("child"));
    let hits = server.shutdown();

    let stdout_text = String::from_utf8(stdout).expect("stdout utf-8");
    let stderr_text = String::from_utf8(stderr).expect("stderr utf-8");
    let mismatch = format!("DeskDive: SHA256 mismatch for {asset}.");
    assert_eq!(
        status.code(),
        Some(1),
        "stdout={stdout_text:?} stderr={stderr_text:?} hits={hits:?}"
    );
    assert!(
        stderr_text.contains(&mismatch),
        "stderr did not report the checksum mismatch: {stderr_text:?}"
    );
    assert!(
        !stderr_text.contains("Building DeskDive") && !stderr_text.contains("No prebuilt archive"),
        "checksum failure reached the source-build branch: {stderr_text:?}"
    );
    assert!(
        stdout_text.trim().is_empty(),
        "install.sh wrote to stdout: {stdout_text:?}"
    );
    assert!(
        !cargo_log.exists(),
        "cargo ran: {}",
        fs::read_to_string(&cargo_log).unwrap_or_default()
    );
    let entries = install_entries(&install_dir);
    assert!(
        entries.is_empty(),
        "install dir was not left empty: {entries:?}"
    );
    assert!(
        !install_dir.join("deskdive").exists(),
        "deskdive binary was installed in DESKDIVE_INSTALL_DIR"
    );
    assert!(
        !home.join(".local/bin/deskdive").exists(),
        "deskdive binary was installed under HOME"
    );
    assert_eq!(
        hits,
        vec![format!("200 /{asset}"), "200 /SHA256SUMS".to_string()],
        "archive and SHA256SUMS were not both served as 200"
    );
}

fn release_asset() -> String {
    let os = command_stdout("uname", &["-s"]);
    let machine = command_stdout("uname", &["-m"]);
    let platform = match os.as_str() {
        "Linux" => "unknown-linux-gnu",
        "Darwin" => "apple-darwin",
        other => panic!("unsupported operating system: {other}"),
    };
    let arch = match machine.as_str() {
        "x86_64" | "amd64" => "x86_64",
        "arm64" | "aarch64" => "aarch64",
        other => panic!("unsupported architecture: {other}"),
    };
    format!("deskdive-{arch}-{platform}.tar.gz")
}

fn command_stdout(program: &str, args: &[&str]) -> String {
    let output = Command::new(program).args(args).output().expect(program);
    assert!(output.status.success(), "{program} failed");
    String::from_utf8(output.stdout)
        .expect("utf-8")
        .trim()
        .to_string()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let attempts: &[(&str, &[&str])] = &[("sha256sum", &[]), ("shasum", &["-a", "256"])];
    for &(program, args) in attempts {
        let Ok(mut child) = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        {
            let mut stdin = child.stdin.take().expect("stdin");
            stdin.write_all(bytes).expect("hash stdin");
        }
        let output = child.wait_with_output().expect("hash");
        if !output.status.success() {
            continue;
        }
        let text = String::from_utf8(output.stdout).expect("hash utf-8");
        let Some(hex) = text.split_whitespace().next() else {
            continue;
        };
        let hex = hex.trim_start_matches('\\').to_ascii_lowercase();
        if hex.len() == 64 && hex.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return hex;
        }
    }
    panic!("sha256sum or shasum is required to build the mismatched digest");
}

fn forge_digest(real: &str) -> String {
    assert_eq!(real.len(), 64, "sha256 hex length");
    assert!(real.chars().all(|ch| ch.is_ascii_hexdigit()));
    let mut forged = real.to_string();
    let flipped = if forged.as_bytes()[0] == b'0' {
        "1"
    } else {
        "0"
    };
    forged.replace_range(0..1, flipped);
    assert_ne!(forged, real);
    forged
}

fn prepend_path(dir: &Path) -> OsString {
    let mut path = OsString::from(dir);
    if let Some(current) = std::env::var_os("PATH") {
        path.push(":");
        path.push(current);
    }
    path
}

fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).expect("write executable");
    let mut permissions = fs::metadata(path).expect("metadata").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).expect("chmod");
}

fn install_entries(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    if !dir.exists() {
        return found;
    }
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        for entry in fs::read_dir(&current).expect("read dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                pending.push(path.clone());
            }
            found.push(path.display().to_string());
        }
    }
    found
}

fn child_output(child: &mut Child) -> (ExitStatus, Vec<u8>, Vec<u8>) {
    let started = Instant::now();
    let limit = Duration::from_secs(15);
    let status = loop {
        match child.try_wait().expect("wait install.sh") {
            Some(status) => break status,
            None if started.elapsed() > limit => {
                let _ = child.kill();
                let _ = child.wait();
                let (stdout, stderr) = read_pipes(child);
                panic!(
                    "install.sh did not exit within {limit:?}\nstdout={}\nstderr={}",
                    String::from_utf8_lossy(&stdout),
                    String::from_utf8_lossy(&stderr)
                );
            }
            None => thread::sleep(Duration::from_millis(10)),
        }
    };
    let (stdout, stderr) = read_pipes(child);
    (status, stdout, stderr)
}

fn read_pipes(child: &mut Child) -> (Vec<u8>, Vec<u8>) {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    if let Some(mut pipe) = child.stdout.take() {
        pipe.read_to_end(&mut stdout).expect("stdout");
    }
    if let Some(mut pipe) = child.stderr.take() {
        pipe.read_to_end(&mut stderr).expect("stderr");
    }
    (stdout, stderr)
}

struct ReapChild(Option<Child>);

impl Drop for ReapChild {
    fn drop(&mut self) {
        let Some(child) = self.0.as_mut() else {
            return;
        };
        match child.try_wait() {
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

struct ReleaseServer {
    port: u16,
    thread: Option<thread::JoinHandle<()>>,
    hits: Arc<Mutex<Vec<String>>>,
}

impl ReleaseServer {
    fn spawn(asset: String, archive: Vec<u8>, sums: Vec<u8>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0");
        let addr = listener.local_addr().expect("local addr");
        assert_eq!(addr.ip().to_string(), "127.0.0.1");
        let hits = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&hits);
        let thread = thread::spawn(move || serve(listener, asset, archive, sums, recorded));
        Self {
            port: addr.port(),
            thread: Some(thread),
            hits,
        }
    }

    fn shutdown(&mut self) -> Vec<String> {
        if let Some(thread) = self.thread.take() {
            let addr = SocketAddr::from(([127, 0, 0, 1], self.port));
            if let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                let _ = stream.write_all(
                    b"GET /__shutdown HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
                );
                let _ = stream.flush();
                let _ = thread.join();
            } else {
                let _ = thread.join();
            }
        }
        self.hits.lock().expect("hits").clone()
    }
}

impl Drop for ReleaseServer {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn serve(
    listener: TcpListener,
    asset: String,
    archive: Vec<u8>,
    sums: Vec<u8>,
    hits: Arc<Mutex<Vec<String>>>,
) {
    let asset_path = format!("/{asset}");
    for connection in listener.incoming() {
        let Ok(mut stream) = connection else {
            break;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let request = read_request(&mut stream);
        let path = request_path(&request);
        if path == "/__shutdown" {
            let _ = write_response(&mut stream, 200, b"bye");
            break;
        }
        let (status, body): (u16, &[u8]) = if path == asset_path {
            (200, &archive)
        } else if path == "/SHA256SUMS" {
            (200, &sums)
        } else {
            (404, b"not found")
        };
        if let Ok(mut record) = hits.lock() {
            record.push(format!("{status} {path}"));
        }
        let _ = write_response(&mut stream, status, body);
    }
}

fn read_request(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 512];
    while buf.windows(4).all(|window| window != b"\r\n\r\n") && buf.len() < 8192 {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn request_path(request: &str) -> String {
    let raw = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("");
    let raw = raw.split('?').next().unwrap_or(raw);
    if let Some(rest) = raw
        .strip_prefix("http://")
        .or_else(|| raw.strip_prefix("https://"))
    {
        rest.find('/')
            .map(|index| rest[index..].to_string())
            .unwrap_or_else(|| "/".to_string())
    } else if raw.is_empty() {
        String::new()
    } else {
        raw.to_string()
    }
}

fn write_response(stream: &mut TcpStream, status: u16, body: &[u8]) -> std::io::Result<()> {
    let reason = if status == 200 { "OK" } else { "Not Found" };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}
