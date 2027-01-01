pub mod ws_server;

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(1);

pub struct TempSandbox {
    root: PathBuf,
    #[cfg(not(windows))]
    sock_dir: PathBuf,
}

impl TempSandbox {
    pub fn new(tag: &str) -> Self {
        let id = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
        let root = env::temp_dir().join(format!(
            "deskdive_blackbox_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create blackbox temp sandbox");
        fs::create_dir_all(root.join("xdg_config")).expect("create xdg_config");
        fs::create_dir_all(root.join("xdg_data")).expect("create xdg_data");
        fs::create_dir_all(root.join("xdg_state")).expect("create xdg_state");
        #[cfg(not(windows))]
        let sock_dir = {
            let dir = PathBuf::from(format!("/tmp/dd-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create short unix ipc dir");
            dir
        };
        Self {
            root,
            #[cfg(not(windows))]
            sock_dir,
        }
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    pub fn write(&self, rel: &str, content: &str) -> PathBuf {
        let full = self.root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&full, content).expect("write sandbox file");
        full
    }

    pub fn command(&self) -> Command {
        let bin = deskdive_binary_path();
        let mut cmd = Command::new(bin);
        cmd.env("HOME", &self.root);
        cmd.env("USERPROFILE", &self.root);
        cmd.env("APPDATA", self.root.join("appdata"));
        cmd.env("LOCALAPPDATA", self.root.join("localappdata"));
        cmd.env("XDG_CONFIG_HOME", self.root.join("xdg_config"));
        cmd.env("XDG_DATA_HOME", self.root.join("xdg_data"));
        cmd.env("XDG_STATE_HOME", self.root.join("xdg_state"));
        cmd.env("DESKDIVE_IPC_SOCKET", self.ipc_endpoint("default"));
        cmd.env_remove("DISPLAY");
        cmd.env_remove("WAYLAND_DISPLAY");
        cmd.env_remove("DESKDIVE_ENV_FILE");
        cmd.env_remove("RUST_LOG");
        cmd
    }

    #[allow(dead_code)]
    pub fn ipc_endpoint(&self, name: &str) -> String {
        #[cfg(windows)]
        {
            format!(
                r"\\.\pipe\deskdive-bb-{}-{}",
                std::process::id(),
                self.root
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("sb")
                    .to_string()
                    + "-"
                    + name
            )
        }
        #[cfg(not(windows))]
        {
            self.sock_dir
                .join(format!("{name}.sock"))
                .display()
                .to_string()
        }
    }
}

#[allow(dead_code)]
pub fn wait_for_ipc_ready(endpoint: &str, timeout: Duration) {
    #[cfg(windows)]
    {
        let _ = endpoint;
        let wait = timeout.min(Duration::from_millis(400));
        std::thread::sleep(wait);
    }
    #[cfg(not(windows))]
    {
        let path = Path::new(endpoint);
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if path.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        panic!("IPC socket did not appear at {endpoint}");
    }
}

#[allow(dead_code)]
pub fn message_contains_text(msg: &JsonVal, needle: &str) -> bool {
    let Some(content) = msg.get("content") else {
        return false;
    };
    if let Some(s) = content.as_str() {
        return s.contains(needle);
    }
    content.as_array().is_some_and(|parts| {
        parts.iter().any(|p| {
            p.get("text")
                .and_then(JsonVal::as_str)
                .is_some_and(|s| s.contains(needle))
        })
    })
}

impl Drop for TempSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
        #[cfg(not(windows))]
        {
            let _ = fs::remove_dir_all(&self.sock_dir);
        }
    }
}

pub fn deskdive_binary_path() -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("tests/blackbox is two levels under workspace root");
    let bin = env::var_os("CARGO_TARGET_DIR")
        .filter(|v| !v.is_empty())
        .map(|p| workspace.join(p))
        .unwrap_or_else(|| workspace.join("target"))
        .join(format!("debug/deskdive{}", env::consts::EXE_SUFFIX));
    assert!(
        bin.is_file(),
        "compiled binary missing at {}; run `cargo build --bin deskdive` first",
        bin.display()
    );
    bin
}

pub fn run_cmd(mut cmd: Command) -> Output {
    cmd.output().expect("spawn deskdive binary")
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct CapturedRequest {
    pub method: String,
    pub target: String,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

#[allow(dead_code)]
impl CapturedRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub fn json_body(&self) -> JsonVal {
        JsonVal::parse(&self.body).expect("valid JSON request body")
    }
}

pub struct FakeResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub body: String,
}

#[allow(dead_code)]
impl FakeResponse {
    pub fn sse(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream; charset=utf-8",
            body: body.into(),
        }
    }

    pub fn json_error(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: body.into(),
        }
    }
}

#[allow(dead_code)]
pub struct FakeHttpServer {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<CapturedRequest>>>,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

#[allow(dead_code)]
impl FakeHttpServer {
    pub fn start<F>(handler: F) -> Self
    where
        F: Fn(usize, &CapturedRequest) -> FakeResponse + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake HTTP server");
        listener
            .set_nonblocking(false)
            .expect("blocking listener mode");
        let addr = listener.local_addr().expect("listener local_addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let handler = Arc::new(handler);

        let reqs_bg = Arc::clone(&requests);
        let shut_bg = Arc::clone(&shutdown);
        let handle = thread::spawn(move || {
            while !shut_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        if shut_bg.load(Ordering::Acquire) {
                            break;
                        }
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        if let Some(req) = read_http_request(&mut stream) {
                            let idx = {
                                let mut guard = reqs_bg.lock().expect("lock captured requests");
                                let idx = guard.len();
                                guard.push(req.clone());
                                idx
                            };
                            let resp = handler(idx, &req);
                            write_http_response(&mut stream, &resp);
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            requests,
            shutdown,
            handle: Some(handle),
        }
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn requests(&self) -> Vec<CapturedRequest> {
        self.requests.lock().expect("lock requests").clone()
    }
}

impl Drop for FakeHttpServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn read_http_request(stream: &mut TcpStream) -> Option<CapturedRequest> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).ok()? == 0 {
        return None;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();

    let mut headers = BTreeMap::new();
    let mut content_length: usize = 0;
    let mut is_chunked = false;

    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if key == "content-length" {
                content_length = val.parse::<usize>().unwrap_or(0);
            } else if key == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked") {
                is_chunked = true;
            }
            headers.insert(key, val);
        }
    }

    let body = if is_chunked {
        read_chunked_body(&mut reader).unwrap_or_default()
    } else if content_length > 0 {
        let mut buf = vec![0u8; content_length];
        reader.read_exact(&mut buf).ok()?;
        String::from_utf8_lossy(&buf).into_owned()
    } else {
        String::new()
    };

    Some(CapturedRequest {
        method,
        target,
        headers,
        body,
    })
}

fn read_chunked_body(reader: &mut BufReader<&mut TcpStream>) -> Option<String> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        if reader.read_line(&mut size_line).ok()? == 0 {
            break;
        }
        let size_hex = size_line.trim().split(';').next().unwrap_or("0");
        let size = usize::from_str_radix(size_hex, 16).unwrap_or(0);
        if size == 0 {
            let mut trailer = String::new();
            let _ = reader.read_line(&mut trailer);
            break;
        }
        let mut chunk = vec![0u8; size];
        reader.read_exact(&mut chunk).ok()?;
        out.extend_from_slice(&chunk);
        let mut crlf = [0u8; 2];
        let _ = reader.read_exact(&mut crlf);
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

fn write_http_response(stream: &mut TcpStream, resp: &FakeResponse) {
    let reason = match resp.status {
        200 => "OK",
        401 => "Unauthorized",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Status",
    };
    let header = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        resp.status,
        resp.content_type,
        resp.body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(resp.body.as_bytes());
    let _ = stream.flush();
}

/// Minimal dependency-free JSON value parser for pure-`std` blackbox assertions.
#[derive(Clone, Debug, PartialEq)]
pub enum JsonVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(BTreeMap<String, JsonVal>),
}

#[allow(dead_code)]
impl JsonVal {
    pub fn parse(input: &str) -> Result<Self, String> {
        let mut p = JsonParser {
            bytes: input.as_bytes(),
            pos: 0,
        };
        let val = p.parse_value()?;
        p.skip_ws();
        if p.pos != p.bytes.len() {
            return Err(format!("trailing bytes at {}", p.pos));
        }
        Ok(val)
    }

    pub fn get(&self, key: &str) -> Option<&JsonVal> {
        match self {
            Self::Obj(map) => map.get(key),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[JsonVal]> {
        match self {
            Self::Arr(a) => Some(a.as_slice()),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'n') => self.parse_lit("null", JsonVal::Null),
            Some(b't') => self.parse_lit("true", JsonVal::Bool(true)),
            Some(b'f') => self.parse_lit("false", JsonVal::Bool(false)),
            Some(b'"') => self.parse_string().map(JsonVal::Str),
            Some(b'[') => self.parse_array(),
            Some(b'{') => self.parse_object(),
            Some(b'-') | Some(b'0'..=b'9') => self.parse_number(),
            other => Err(format!("unexpected byte {other:?} at {}", self.pos)),
        }
    }

    fn parse_lit(&mut self, lit: &str, out: JsonVal) -> Result<JsonVal, String> {
        if self.bytes[self.pos..].starts_with(lit.as_bytes()) {
            self.pos += lit.len();
            Ok(out)
        } else {
            Err(format!("expected `{lit}` at {}", self.pos))
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err("expected '\"'".to_string());
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = *self
                        .bytes
                        .get(self.pos)
                        .ok_or_else(|| "unterminated escape".to_string())?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = std::str::from_utf8(
                                self.bytes
                                    .get(self.pos..self.pos + 4)
                                    .ok_or_else(|| "short unicode escape".to_string())?,
                            )
                            .map_err(|e| e.to_string())?;
                            let cp = u32::from_str_radix(hex, 16).map_err(|e| e.to_string())?;
                            self.pos += 4;
                            if (0xD800..=0xDBFF).contains(&cp)
                                && self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u")
                            {
                                let hex2 = std::str::from_utf8(
                                    self.bytes
                                        .get(self.pos + 2..self.pos + 6)
                                        .ok_or_else(|| "short surrogate escape".to_string())?,
                                )
                                .map_err(|e| e.to_string())?;
                                let cp2 =
                                    u32::from_str_radix(hex2, 16).map_err(|e| e.to_string())?;
                                self.pos += 6;
                                let combined = 0x10000 + (((cp - 0xD800) << 10) | (cp2 - 0xDC00));
                                out.push(char::from_u32(combined).unwrap_or('\u{FFFD}'));
                            } else {
                                out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                            }
                        }
                        other => return Err(format!("invalid escape \\{other}")),
                    }
                }
                _ => {
                    self.pos -= 1;
                    let s =
                        std::str::from_utf8(&self.bytes[self.pos..]).map_err(|e| e.to_string())?;
                    let ch = s.chars().next().ok_or_else(|| "eof".to_string())?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
        Err("unterminated JSON string".to_string())
    }

    fn parse_number(&mut self) -> Result<JsonVal, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while let Some(b'0'..=b'9') = self.peek() {
            self.pos += 1;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            while let Some(b'0'..=b'9') = self.peek() {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while let Some(b'0'..=b'9') = self.peek() {
                self.pos += 1;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|e| e.to_string())?;
        let num = s.parse::<f64>().map_err(|e| e.to_string())?;
        Ok(JsonVal::Num(num))
    }

    fn parse_array(&mut self) -> Result<JsonVal, String> {
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Arr(items));
                }
                other => return Err(format!("expected ',' or ']' in array, got {other:?}")),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonVal, String> {
        self.pos += 1;
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonVal::Obj(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' at {}", self.pos));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Obj(map));
                }
                other => return Err(format!("expected ',' or '}}' in object, got {other:?}")),
            }
        }
    }
}

#[allow(dead_code)]
pub fn sample_observation_json(roi_json: &str, with_encoded_jpeg: bool) -> String {
    let encoded = if with_encoded_jpeg {
        r#"{
    "mime": "image/jpeg",
    "bytes": [255, 216, 255, 224, 0, 16, 74, 70, 73, 70, 0, 1, 255, 217],
    "width": 1920,
    "height": 1080,
    "sha256": "deadbeef0123456789abcdef0123456789abcdef0123456789abcdef01234567"
  }"#
    } else {
        "null"
    };
    format!(
        r#"{{
  "id": 1,
  "surface_id": 1,
  "acquired": {{ "mono_us": 1000, "bracket_end_us": null, "source": "estimated" }},
  "transform": {{
    "monitor_id": "primary",
    "virtual_x": 0,
    "virtual_y": 0,
    "width": 1920,
    "height": 1080,
    "scale_factor": 1.0
  }},
  "roi": {roi_json},
  "base_observation_id": null,
  "changed_tiles": [],
  "dhash": 0,
  "encoded": {encoded},
  "active_window": {{ "app_id": "com.example.App", "title": "Test", "surface_id": "1", "bounds": null }},
  "scene_revision": 1
}}"#
    )
}

#[allow(dead_code)]
pub fn find_rolling_log_file(dir: &Path, prefix: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.filter_map(Result::ok) {
        let p = entry.path();
        if let Some(name) = p.file_name().and_then(|n| n.to_str())
            && name.starts_with(prefix)
            && p.is_file()
        {
            return Some(p);
        }
    }
    None
}

#[allow(dead_code)]
pub struct McpClient {
    pub child: std::process::Child,
    pub stdin: Option<std::process::ChildStdin>,
    stdout_rx: std::sync::mpsc::Receiver<String>,
    raw_stdout_lines: Arc<Mutex<Vec<String>>>,
    stderr_lines: Arc<Mutex<Vec<String>>>,
    pending: BTreeMap<u64, JsonVal>,
    next_id: u64,
}

#[allow(dead_code)]
impl McpClient {
    pub fn spawn(mut cmd: Command) -> Self {
        use std::process::Stdio;
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn deskdive mcp");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("mcp stdout");
        let stderr = child.stderr.take().expect("mcp stderr");

        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let raw_stdout_lines = Arc::new(Mutex::new(Vec::new()));
        let raw_out_bg = Arc::clone(&raw_stdout_lines);
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                if let Ok(mut g) = raw_out_bg.lock() {
                    g.push(line.clone());
                }
                if tx.send(line).is_err() {
                    break;
                }
            }
        });

        let stderr_lines = Arc::new(Mutex::new(Vec::new()));
        let err_bg = Arc::clone(&stderr_lines);
        thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                if let Ok(mut g) = err_bg.lock() {
                    g.push(line);
                }
            }
        });

        Self {
            child,
            stdin,
            stdout_rx: rx,
            raw_stdout_lines,
            stderr_lines,
            pending: BTreeMap::new(),
            next_id: 1,
        }
    }

    pub fn send_raw(&mut self, json_line: &str) {
        let stdin = self.stdin.as_mut().expect("mcp stdin still open");
        writeln!(stdin, "{json_line}").expect("write mcp stdin");
        stdin.flush().expect("flush mcp stdin");
    }

    pub fn initialize(&mut self) -> JsonVal {
        let id = self.next_id;
        self.next_id += 1;
        let msg = format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"initialize","params":{{"protocolVersion":"2024-11-05","capabilities":{{}},"clientInfo":{{"name":"blackbox-qa","version":"0.1.0"}}}}}}"#
        );
        self.send_raw(&msg);
        let resp = self.recv_by_id(id, Duration::from_secs(5));
        self.send_raw(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        resp
    }

    pub fn request(&mut self, method: &str, params_json: &str) -> JsonVal {
        let id = self.next_id;
        self.next_id += 1;
        let msg =
            format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params_json}}}"#);
        self.send_raw(&msg);
        self.recv_by_id(id, Duration::from_secs(5))
    }

    pub fn call_tool(&mut self, name: &str, args_json: &str) -> JsonVal {
        let params = format!(r#"{{"name":"{name}","arguments":{args_json}}}"#);
        self.request("tools/call", &params)
    }

    pub fn recv_by_id(&mut self, id: u64, timeout: Duration) -> JsonVal {
        if let Some(found) = self.pending.remove(&id) {
            return found;
        }
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let rem = deadline
                .checked_duration_since(std::time::Instant::now())
                .unwrap_or(Duration::ZERO);
            let line = self
                .stdout_rx
                .recv_timeout(rem)
                .unwrap_or_else(|e| panic!("timed out waiting for MCP id={id}: {e}"));
            if line.trim().is_empty() {
                continue;
            }
            let val = JsonVal::parse(&line).unwrap_or_else(|e| {
                panic!("non-JSON-RPC line leaked onto MCP stdout ({e}): {line:?}")
            });
            if let Some(msg_id) = val.get("id").and_then(JsonVal::as_f64)
                && (msg_id - id as f64).abs() < 1e-9
            {
                return val;
            }
            if let Some(other_id) = val.get("id").and_then(JsonVal::as_f64) {
                self.pending.insert(other_id as u64, val);
            }
        }
    }

    pub fn close_stdin(&mut self) {
        self.stdin.take();
    }

    #[allow(dead_code)]
    pub fn stderr_lines(&self) -> Vec<String> {
        self.stderr_lines
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn wait_exit(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait mcp child") {
                return status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "MCP child did not exit within {:?}",
                timeout
            );
            thread::sleep(Duration::from_millis(15));
        }
    }

    pub fn raw_stdout(&self) -> Vec<String> {
        self.raw_stdout_lines.lock().expect("lock stdout").clone()
    }

    pub fn stderr_text(&self) -> String {
        self.stderr_lines.lock().expect("lock stderr").join("\n")
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[allow(dead_code)]
pub fn mcp_result_json(resp: &JsonVal) -> JsonVal {
    assert!(
        resp.get("error").is_none(),
        "unexpected JSON-RPC error: {resp:?}"
    );
    let result = resp.get("result").expect("JSON-RPC result");
    if let Some(sc) = result.get("structuredContent") {
        return sc.clone();
    }
    let text = result
        .get("content")
        .and_then(JsonVal::as_array)
        .and_then(|arr| arr.first())
        .and_then(|b| b.get("text"))
        .and_then(JsonVal::as_str)
        .expect("result.content[0].text");
    JsonVal::parse(text).expect("valid tool result JSON")
}
