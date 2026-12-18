//! `scripts/install.sh` must abort when `DESKDIVE_INSTALL_DIR` is a file.

#![cfg(unix)]

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const SENTINEL: &[u8] = b"deskdive-install-dir-file-sentinel-v1\n\x00\xffdo-not-replace\n";
const OUTPUT_CAP: u64 = 256 * 1024;
const EXCHANGE_BUDGET: Duration = Duration::from_secs(20);

/// The install path is an existing regular file. The real installer must exit
/// non-zero and leave that file's bytes and inode alone.
#[test]
fn install_aborts_when_install_dir_is_an_existing_file() {
    let deadline = Instant::now() + EXCHANGE_BUDGET;
    let root = tempfile::tempdir().expect("unique temp dir");
    let home = root.path().join("home");
    let tmp = root.path().join("tmp");
    let work = root.path().join("work");
    let dist = root.path().join("dist");
    for dir in [&home, &tmp, &work, &dist] {
        fs::create_dir(dir).expect("sandbox dir");
    }

    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scripts/install.sh");
    let script_text = fs::read_to_string(&script).expect("read scripts/install.sh");
    assert!(
        script_text.contains("DESKDIVE_INSTALL_DIR"),
        "refusing to run an unexpected installer at {}",
        script.display()
    );

    let asset = release_asset();
    let archive = build_archive(root.path(), &dist, &asset);
    let sums = checksum_file(&dist, &archive, &asset);
    let mut files = HashMap::new();
    files.insert(
        format!("/{asset}"),
        fs::read(&archive).expect("read archive"),
    );
    files.insert(
        "/SHA256SUMS".to_string(),
        fs::read(&sums).expect("read SHA256SUMS"),
    );
    assert!(files.values().all(|body| !body.is_empty()));

    let server = FixtureServer::spawn(files);
    let base_url = format!("http://127.0.0.1:{}", server.port);
    let remaining = deadline.saturating_duration_since(Instant::now());
    assert!(
        !remaining.is_zero(),
        "fixture server was not ready inside the deadline"
    );
    let served_archive = http_get(server.port, &format!("/{asset}"), remaining);
    let served_sums = http_get(
        server.port,
        "/SHA256SUMS",
        deadline.saturating_duration_since(Instant::now()),
    );
    assert_eq!(
        served_archive,
        fs::read(&archive).expect("re-read archive"),
        "fixture server did not return the archive bytes"
    );
    assert_eq!(
        served_sums,
        fs::read(&sums).expect("re-read SHA256SUMS"),
        "fixture server did not return the checksum bytes"
    );

    let install_file = root.path().join("not-a-directory");
    let mut created = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&install_file)
        .expect("create install path");
    created.write_all(SENTINEL).expect("write sentinel");
    created.sync_all().expect("sync sentinel");
    drop(created);
    let install_file = install_file.canonicalize().expect("canonical install path");
    let before_meta = fs::symlink_metadata(&install_file).expect("stat install path");
    assert!(
        before_meta.file_type().is_file(),
        "DESKDIVE_INSTALL_DIR must start as a regular file"
    );
    let before_bytes = fs::read(&install_file).expect("read sentinel");
    assert_eq!(before_bytes, SENTINEL);
    assert!(
        !before_bytes.is_empty(),
        "DESKDIVE_INSTALL_DIR file must be non-empty"
    );
    let before_inode = before_meta.ino();
    let before_device = before_meta.dev();
    let before_bins = paths_named(root.path(), "deskdive");
    assert_eq!(
        before_bins.len(),
        1,
        "sandbox should contain only the fixture deskdive member before install.sh"
    );
    let requests_before = server.requests.load(Ordering::SeqCst);

    let output = ScriptRun::spawn(&script, &install_file, &base_url, &home, &tmp, &work)
        .finish(deadline)
        .expect("install.sh");

    // Read whatever the script left. Nothing below writes this path again.
    let after_meta = fs::symlink_metadata(&install_file).unwrap_or_else(|err| {
        panic!(
            "scripts/install.sh removed the existing DESKDIVE_INSTALL_DIR file {}: {err}\nstdout: {}\nstderr: {}",
            install_file.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    let after_bytes = if after_meta.file_type().is_file() {
        fs::read(&install_file).unwrap_or_else(|err| {
            panic!("scripts/install.sh replaced the install path before it could be read: {err}")
        })
    } else {
        Vec::new()
    };
    let after_bins = paths_named(root.path(), "deskdive");
    let requests_after = server.requests.load(Ordering::SeqCst);
    server.reap();

    assert!(
        after_meta.file_type().is_file(),
        "scripts/install.sh replaced DESKDIVE_INSTALL_DIR with a non-file"
    );
    assert_eq!(
        after_meta.ino(),
        before_inode,
        "scripts/install.sh replaced DESKDIVE_INSTALL_DIR (inode changed)"
    );
    assert_eq!(
        after_meta.dev(),
        before_device,
        "scripts/install.sh replaced DESKDIVE_INSTALL_DIR (device changed)"
    );
    assert_eq!(
        after_bytes,
        before_bytes,
        "scripts/install.sh changed the bytes of the existing DESKDIVE_INSTALL_DIR file\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        after_bins, before_bins,
        "scripts/install.sh created or modified a deskdive binary"
    );
    assert_eq!(
        requests_after,
        requests_before,
        "scripts/install.sh fetched a release instead of aborting before download\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    match output.status.code() {
        Some(0) => panic!(
            "scripts/install.sh exited 0 when DESKDIVE_INSTALL_DIR was an existing file\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
        Some(_) => {}
        None => panic!(
            "scripts/install.sh was killed before it aborted on its own (status {:?})\nstdout: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    }
    assert!(
        !output.status.success(),
        "scripts/install.sh must abort when DESKDIVE_INSTALL_DIR is an existing file"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("Installed "),
        "scripts/install.sh reported an install: {stdout}"
    );
    assert!(
        !stderr.contains("Building DeskDive"),
        "scripts/install.sh fell through to a source build: {stderr}"
    );
}

struct ScriptOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

struct ScriptRun {
    child: Option<Child>,
    stdout: Option<JoinHandle<Vec<u8>>>,
    stderr: Option<JoinHandle<Vec<u8>>>,
}

impl ScriptRun {
    fn spawn(
        script: &Path,
        install_file: &Path,
        base_url: &str,
        home: &Path,
        tmp: &Path,
        work: &Path,
    ) -> Self {
        let mut cmd = Command::new("sh");
        cmd.arg(script)
            .current_dir(work)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("DESKDIVE_INSTALL_DIR", install_file)
            .env("DESKDIVE_BASE_URL", base_url)
            .env("DESKDIVE_VERSION", "0.0.0-dir-file-test")
            .env("DESKDIVE_NO_BUILD", "1")
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("TMPDIR", tmp)
            .env("CURL_HOME", home)
            .env("XDG_CACHE_HOME", home)
            .env("XDG_CONFIG_HOME", home)
            .env("XDG_DATA_HOME", home)
            .env("CARGO_HOME", home)
            .env("NO_PROXY", "*")
            .env("no_proxy", "*")
            .env("LC_ALL", "C")
            .env_remove("XDG_BIN_HOME")
            .env_remove("http_proxy")
            .env_remove("https_proxy")
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY")
            .env_remove("all_proxy")
            .env_remove("ENV")
            .env_remove("BASH_ENV")
            .env_remove("CDPATH")
            .process_group(0);
        let mut child = cmd.spawn().expect("spawn scripts/install.sh");
        let stdout = child.stdout.take().expect("stdout pipe");
        let stderr = child.stderr.take().expect("stderr pipe");
        let stdout = thread::Builder::new()
            .name("install-sh-stdout".into())
            .spawn(move || read_capped(stdout, OUTPUT_CAP))
            .expect("stdout reader");
        let stderr = thread::Builder::new()
            .name("install-sh-stderr".into())
            .spawn(move || read_capped(stderr, OUTPUT_CAP))
            .expect("stderr reader");
        Self {
            child: Some(child),
            stdout: Some(stdout),
            stderr: Some(stderr),
        }
    }

    fn finish(mut self, deadline: Instant) -> io::Result<ScriptOutput> {
        let status = wait_or_reap(self.child.as_mut().expect("child"), deadline)?;
        self.child = None;
        let stdout = self.stdout.take().map(join_bytes).unwrap_or_default();
        let stderr = self.stderr.take().map(join_bytes).unwrap_or_default();
        Ok(ScriptOutput {
            status,
            stdout,
            stderr,
        })
    }
}

impl Drop for ScriptRun {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = reap(&mut child);
        }
        if let Some(handle) = self.stdout.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr.take() {
            let _ = handle.join();
        }
    }
}

fn wait_or_reap(child: &mut Child, deadline: Instant) -> io::Result<ExitStatus> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            return reap(child);
        }
        thread::sleep(
            Duration::from_millis(20).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

fn reap(child: &mut Child) -> io::Result<ExitStatus> {
    let pid = child.id();
    if let Some(status) = child.try_wait()? {
        return Ok(status);
    }
    signal_group(pid, "TERM");
    let grace = Instant::now() + Duration::from_millis(400);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= grace {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    signal_group(pid, "KILL");
    let _ = child.kill();
    child.wait()
}

fn signal_group(pid: u32, signal: &str) {
    if pid <= 1 {
        return;
    }
    let _ = Command::new("kill")
        .args(["-s", signal, "--", &format!("-{pid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn paths_named(root: &Path, name: &str) -> Vec<(PathBuf, Option<Vec<u8>>)> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries =
            fs::read_dir(&dir).unwrap_or_else(|err| panic!("read {}: {err}", dir.display()));
        for entry in entries {
            let entry = entry.unwrap_or_else(|err| panic!("dir entry: {err}"));
            let path = entry.path();
            let kind = entry
                .file_type()
                .unwrap_or_else(|err| panic!("file type: {err}"));
            let named = path.file_name().and_then(|part| part.to_str()) == Some(name);
            if kind.is_symlink() {
                if named {
                    found.push((path, None));
                }
                continue;
            }
            if kind.is_dir() {
                if named {
                    found.push((path.clone(), None));
                }
                stack.push(path);
                continue;
            }
            if named {
                let bytes =
                    fs::read(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
                found.push((path, Some(bytes)));
            }
        }
    }
    found.sort_by(|left, right| left.0.cmp(&right.0));
    found
}

fn read_capped(pipe: impl Read, cap: u64) -> Vec<u8> {
    let mut buf = Vec::new();
    pipe.take(cap)
        .read_to_end(&mut buf)
        .expect("read install.sh output");
    buf
}

fn join_bytes(handle: JoinHandle<Vec<u8>>) -> Vec<u8> {
    match handle.join() {
        Ok(bytes) => bytes,
        Err(_) => panic!("install.sh output reader panicked"),
    }
}

struct FixtureServer {
    port: u16,
    stop: Arc<AtomicBool>,
    requests: Arc<AtomicUsize>,
    thread: Option<JoinHandle<()>>,
}

impl FixtureServer {
    fn spawn(files: HashMap<String, Vec<u8>>) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind 127.0.0.1:0");
        let addr = listener.local_addr().expect("fixture address");
        assert_eq!(addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_ne!(addr.port(), 0);
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let port = addr.port();
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(AtomicUsize::new(0));
        let stop_flag = Arc::clone(&stop);
        let request_count = Arc::clone(&requests);
        let files = Arc::new(files);
        let thread = thread::Builder::new()
            .name("install-fixture-http".into())
            .spawn(move || serve(listener, files, stop_flag, request_count))
            .expect("fixture server thread");
        Self {
            port,
            stop,
            requests,
            thread: Some(thread),
        }
    }

    fn reap(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn serve(
    listener: TcpListener,
    files: Arc<HashMap<String, Vec<u8>>>,
    stop: Arc<AtomicBool>,
    requests: Arc<AtomicUsize>,
) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                requests.fetch_add(1, Ordering::SeqCst);
                let _ = respond(stream, &files);
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break,
        }
    }
}

fn respond(mut stream: TcpStream, files: &HashMap<String, Vec<u8>>) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    let timeout = Some(Duration::from_secs(2));
    stream.set_read_timeout(timeout)?;
    stream.set_write_timeout(timeout)?;
    let mut buf = [0u8; 4096];
    let mut filled = 0usize;
    let mut spins = 0u32;
    loop {
        if filled == buf.len() {
            break;
        }
        match stream.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => {
                filled += n;
                spins = 0;
                if buf[..filled].windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                spins += 1;
                if spins > 400 {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(err) if err.kind() == io::ErrorKind::TimedOut => break,
            Err(err) => return Err(err),
        }
    }
    let header = String::from_utf8_lossy(&buf[..filled]);
    let request = header.lines().next().unwrap_or("");
    let path = request
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .split('?')
        .next()
        .unwrap_or("/");
    match files.get(path) {
        Some(body) => write_response(&mut stream, "200 OK", body),
        None => write_response(&mut stream, "404 Not Found", b"not found"),
    }
}

fn write_response(stream: &mut TcpStream, status: &str, body: &[u8]) -> io::Result<()> {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()?;
    Ok(())
}

fn http_get(port: u16, path: &str, timeout: Duration) -> Vec<u8> {
    assert!(!timeout.is_zero(), "no time left to fetch {path}");
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, timeout).expect("connect to fixture");
    stream
        .set_read_timeout(Some(timeout))
        .expect("read timeout");
    stream
        .set_write_timeout(Some(timeout))
        .expect("write timeout");
    let request = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).expect("send request");
    let mut buf = Vec::new();
    stream
        .take(1024 * 1024)
        .read_to_end(&mut buf)
        .expect("read fixture response");
    let split = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or_else(|| panic!("fixture response for {path} had no header"));
    let header = String::from_utf8_lossy(&buf[..split]);
    assert!(
        header.starts_with("HTTP/1.1 200 "),
        "fixture GET {path} failed: {header}"
    );
    buf[split + 4..].to_vec()
}

fn release_asset() -> String {
    let os = command_stdout("uname", &["-s"]);
    let machine = command_stdout("uname", &["-m"]);
    let platform = match os.as_str() {
        "Linux" => "unknown-linux-gnu",
        "Darwin" => "apple-darwin",
        other => panic!("unsupported OS {other}: install.sh would abort before the install path"),
    };
    let arch = match machine.as_str() {
        "x86_64" | "amd64" => "x86_64",
        "arm64" | "aarch64" => "aarch64",
        other => {
            panic!("unsupported arch {other}: install.sh would abort before the install path")
        }
    };
    format!("deskdive-{arch}-{platform}.tar.gz")
}

fn build_archive(root: &Path, dist: &Path, asset: &str) -> PathBuf {
    assert!(
        !asset.contains(' ') && !asset.contains('/') && !asset.contains('\n'),
        "asset name must stay a single checksum field"
    );
    let payload = root.join("payload");
    fs::create_dir(&payload).expect("payload dir");
    fs::write(payload.join("deskdive"), b"deskdive-fixture-binary\n").expect("fixture binary");
    let archive = dist.join(asset);
    let status = Command::new("tar")
        .args(["-czf"])
        .arg(&archive)
        .arg("-C")
        .arg(&payload)
        .arg("deskdive")
        .stdin(Stdio::null())
        .status()
        .expect("tar");
    assert!(status.success(), "tar failed to build the fixture archive");
    let listing = Command::new("tar")
        .args(["-tzf"])
        .arg(&archive)
        .stdin(Stdio::null())
        .output()
        .expect("tar -tzf");
    assert!(
        listing.status.success(),
        "tar -tzf: {}",
        String::from_utf8_lossy(&listing.stderr)
    );
    let text = String::from_utf8(listing.stdout).expect("tar listing utf8");
    let names: Vec<_> = text.lines().filter(|line| !line.is_empty()).collect();
    let hits = names
        .iter()
        .filter(|name| {
            Path::new(name).file_name().and_then(|part| part.to_str()) == Some("deskdive")
        })
        .count();
    assert_eq!(
        hits, 1,
        "fixture archive must contain exactly one deskdive member, got {names:?}"
    );
    archive
}

fn checksum_file(dist: &Path, archive: &Path, asset: &str) -> PathBuf {
    let (hash, tool) = hash_archive(archive);
    let sums = dist.join("SHA256SUMS");
    let mut file = File::create(&sums).expect("create SHA256SUMS");
    write!(file, "{hash}  {asset}\n").expect("write SHA256SUMS");
    file.sync_all().expect("sync SHA256SUMS");
    let status = match tool {
        "sha256sum" => Command::new("sha256sum")
            .arg("-c")
            .arg("SHA256SUMS")
            .current_dir(dist)
            .stdin(Stdio::null())
            .status()
            .expect("sha256sum -c"),
        "shasum" => Command::new("shasum")
            .args(["-a", "256", "-c", "SHA256SUMS"])
            .current_dir(dist)
            .stdin(Stdio::null())
            .status()
            .expect("shasum -c"),
        other => panic!("unknown checksum tool {other}"),
    };
    assert!(
        status.success(),
        "fixture SHA256SUMS did not match the archive"
    );
    sums
}

fn hash_archive(archive: &Path) -> (String, &'static str) {
    if let Ok(output) = Command::new("sha256sum")
        .arg(archive)
        .stdin(Stdio::null())
        .output()
    {
        if output.status.success() {
            return (parse_hash(&output.stdout), "sha256sum");
        }
    }
    let output = Command::new("shasum")
        .args(["-a", "256"])
        .arg(archive)
        .stdin(Stdio::null())
        .output()
        .expect("sha256sum or shasum");
    assert!(
        output.status.success(),
        "shasum: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    (parse_hash(&output.stdout), "shasum")
}

fn parse_hash(stdout: &[u8]) -> String {
    let text = String::from_utf8(stdout.to_vec()).expect("checksum output utf8");
    let hash = text
        .split_whitespace()
        .next()
        .expect("checksum hash")
        .to_ascii_lowercase();
    assert_eq!(hash.len(), 64, "checksum hash length");
    assert!(
        hash.chars().all(|c| c.is_ascii_hexdigit()),
        "checksum hash is not hex"
    );
    hash
}

fn command_stdout(program: &str, args: &[&str]) -> String {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|err| panic!("spawn {program}: {err}"));
    assert!(
        output.status.success(),
        "{program} {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap_or_else(|_| panic!("{program} output was not utf-8"))
        .trim()
        .to_string()
}
