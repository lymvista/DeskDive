//! A matching SHA256SUMS entry must make `scripts/install.sh` install the binary.
//! The script is unchanged: `DESKDIVE_BASE_URL` replaces the GitHub release host,
//! the asset name comes from `uname`, and the archive must contain one `deskdive` member.

#![cfg(unix)]

use std::collections::HashMap;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

#[test]
fn good_checksum_installs_the_binary() {
    let asset = release_asset();
    let root = tempfile::tempdir().expect("temp dir");
    let payload = b"deskdive-good-checksum\n\0\xff".to_vec();
    let archive = pack_archive(root.path(), &payload);
    let archive_bytes = fs::read(&archive).expect("read archive");
    let sums = format!("{}  {asset}\n", sha256_hex(&archive));

    let mut routes = HashMap::new();
    routes.insert(format!("/{asset}"), archive_bytes);
    routes.insert("/SHA256SUMS".to_string(), sums.into_bytes());
    let server = Server::bind(routes);

    let install_dir = root.path().join("install");
    fs::create_dir(&install_dir).expect("install dir");
    let install_dir = install_dir
        .canonicalize()
        .expect("canonicalize install dir");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/install.sh");
    assert!(script.is_file(), "missing {}", script.display());

    let base = format!("http://127.0.0.1:{}", server.port);
    let output = run_install(&script, &base, &install_dir);
    drop(server);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "install.sh failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains(&format!("SHA256 verified: {asset}")),
        "checksum path did not verify {asset}\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let installed = install_dir.join("deskdive");
    assert!(
        installed.is_file(),
        "missing {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        installed.display()
    );
    let bytes = fs::read(&installed).expect("read installed binary");
    assert!(
        !bytes.is_empty(),
        "installed binary at {} is empty",
        installed.display()
    );
    assert_eq!(
        bytes,
        payload,
        "installed bytes differ from the served deskdive member at {}",
        installed.display()
    );
    let mode = fs::metadata(&installed)
        .expect("metadata")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755, "installed mode is {mode:o}");
}

/// Asset name from the same `uname` cases as `scripts/install.sh`.
fn release_asset() -> String {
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
    format!("deskdive-{arch}-{platform}.tar.gz")
}

fn uname(flag: &str) -> String {
    let output = Command::new("uname").arg(flag).output().expect("uname");
    assert!(output.status.success(), "uname {flag} failed");
    String::from_utf8(output.stdout)
        .expect("uname utf-8")
        .trim()
        .to_string()
}

fn pack_archive(root: &Path, payload: &[u8]) -> PathBuf {
    let dir = root.join("archive");
    fs::create_dir(&dir).expect("archive dir");
    fs::write(dir.join("deskdive"), payload).expect("write member");
    let archive = dir.join("payload.tar.gz");
    let status = Command::new("tar")
        .arg("-C")
        .arg(&dir)
        .arg("-czf")
        .arg(&archive)
        .arg("deskdive")
        .status()
        .expect("tar");
    assert!(status.success(), "tar exited {status}");
    let listing = Command::new("tar")
        .arg("-tzf")
        .arg(&archive)
        .output()
        .expect("tar -tzf");
    assert!(listing.status.success(), "tar -tzf failed");
    let names = String::from_utf8(listing.stdout).expect("tar listing");
    let members = names
        .lines()
        .filter(|line| member_is_deskdive(line))
        .count();
    assert_eq!(
        members, 1,
        "fixture must contain one deskdive member, listing:\n{names}"
    );
    archive
}

fn member_is_deskdive(line: &str) -> bool {
    Path::new(line.trim())
        .file_name()
        .and_then(|name| name.to_str())
        == Some("deskdive")
}

fn sha256_hex(path: &Path) -> String {
    match Command::new("sha256sum").arg(path).output() {
        Ok(output) => parse_digest(output, "sha256sum"),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let output = Command::new("shasum")
                .args(["-a", "256"])
                .arg(path)
                .output()
                .expect("install.sh requires sha256sum or shasum");
            parse_digest(output, "shasum")
        }
        Err(error) => panic!("sha256sum: {error}"),
    }
}

fn parse_digest(output: Output, tool: &str) -> String {
    assert!(
        output.status.success(),
        "{tool} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).expect("digest utf-8");
    let hash = text
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    assert_eq!(hash.len(), 64, "{tool} digest {text:?}");
    assert!(
        hash.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{tool} digest {hash}"
    );
    hash
}

fn run_install(script: &Path, base: &str, install_dir: &Path) -> Output {
    let mut child = Command::new("/bin/sh")
        .arg(script)
        .env("DESKDIVE_BASE_URL", base)
        .env("DESKDIVE_VERSION", "0.1.0")
        .env("DESKDIVE_INSTALL_DIR", install_dir)
        // A 404 must not fall through to `cargo install --git` (GitHub).
        .env("DESKDIVE_NO_BUILD", "1")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .env_remove("http_proxy")
        .env_remove("HTTP_PROXY")
        .env_remove("https_proxy")
        .env_remove("HTTPS_PROXY")
        .env_remove("all_proxy")
        .env_remove("ALL_PROXY")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn install.sh");
    let mut stdout_pipe = child.stdout.take().expect("stdout");
    let mut stderr_pipe = child.stderr.take().expect("stderr");
    let mut reap = ReapChild(Some(child));
    let deadline = Instant::now() + Duration::from_secs(20);
    let finished = loop {
        let status = reap.0.as_mut().expect("child").try_wait().expect("wait");
        if let Some(status) = status {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        thread::sleep(Duration::from_millis(20));
    };
    let mut child = reap.0.take().expect("child");
    let status = match finished {
        Some(status) => status,
        None => {
            let _ = child.kill();
            let status = child.wait().expect("reap install.sh");
            let stdout = read_capped(&mut stdout_pipe);
            let stderr = read_capped(&mut stderr_pipe);
            drop(child);
            panic!(
                "install.sh exceeded 20s: {status}\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr)
            );
        }
    };
    drop(child);
    Output {
        status,
        stdout: read_capped(&mut stdout_pipe),
        stderr: read_capped(&mut stderr_pipe),
    }
}

fn read_capped(reader: &mut dyn Read) -> Vec<u8> {
    let mut buf = Vec::new();
    reader
        .take(64 * 1024)
        .read_to_end(&mut buf)
        .expect("read pipe");
    buf
}

struct ReapChild(Option<Child>);

impl Drop for ReapChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct Server {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn bind(routes: HashMap<String, Vec<u8>>) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind 127.0.0.1:0");
        let port = listener.local_addr().expect("local addr").port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let routes = Arc::new(routes);
        let thread = thread::spawn(move || serve(listener, routes, stop_thread));
        Self {
            port,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve(listener: TcpListener, routes: Arc<HashMap<String, Vec<u8>>>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                respond(stream, &routes);
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

fn respond(mut stream: TcpStream, routes: &HashMap<String, Vec<u8>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 1024];
    loop {
        if buf.windows(4).any(|window| window == b"\r\n\r\n") || buf.len() >= 8192 {
            break;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(size) => buf.extend_from_slice(&chunk[..size]),
            Err(_) => return,
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let path = text
        .split(['\r', '\n'])
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/");
    let path = path.split('?').next().unwrap_or(path);
    let (status, body) = match routes.get(path) {
        Some(body) => ("200 OK", body.as_slice()),
        None => ("404 Not Found", &b""[..]),
    };
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    if stream.write_all(header.as_bytes()).is_err() || stream.write_all(body).is_err() {
        return;
    }
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
}
