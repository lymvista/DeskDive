pub mod ws_server;

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}
pub fn str_out(b: &[u8]) -> &str {
    std::str::from_utf8(b).unwrap()
}
pub const TIMEOUT: Duration = Duration::from_secs(6);
pub struct TempSandbox(PathBuf);

impl TempSandbox {
    pub fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("dd-{tag}-{}-{id}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let sb = Self(root);
        sb.write("obs.json", &valid_jpeg_observation_json());
        sb
    }
    pub fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    pub fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }
    pub fn command(&self) -> Command {
        let bin = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "../../target/debug/deskdive{}",
            std::env::consts::EXE_SUFFIX
        ));
        let mut cmd = Command::new(bin.canonicalize().expect("build deskdive first"));
        cmd.current_dir(&self.0).env_clear();
        for key in ["PATH", "SystemRoot"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        for key in ["HOME", "USERPROFILE", "XDG_RUNTIME_DIR", "TMPDIR"] {
            cmd.env(key, &self.0);
        }
        for key in ["XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME"] {
            cmd.env(key, self.path(key));
        }
        #[cfg(windows)]
        cmd.env("USERNAME", self.0.file_name().unwrap())
            .env("APPDATA", self.path("appdata"))
            .env("LOCALAPPDATA", self.path("local"))
            .env("TMP", &self.0)
            .env("TEMP", &self.0);
        cmd.env("TOKIO_WORKER_THREADS", "2");
        cmd
    }
    pub fn with_ipc_socket(&self, name: &str) -> Command {
        let mut cmd = self.command();
        #[cfg(windows)]
        let endpoint = format!("{}-{name}", self.0.file_name().unwrap().to_string_lossy());
        #[cfg(not(windows))]
        let endpoint = self.path(name);
        cmd.env("DESKDIVE_IPC_SOCKET", endpoint);
        cmd
    }
    pub fn run(&self, config: &str) -> Command {
        self.run_for(config, "4", "Inspect screen")
    }
    pub fn run_for(&self, config: &str, turns: &str, task: &str) -> Command {
        let mut cmd = self.command();
        cmd.arg("--config")
            .arg(self.write("cfg.toml", config))
            .args(["--json", "run", "--dev", "--observation-json", "obs.json"])
            .args(["--max-turns", turns, "--task", task]);
        cmd
    }
}

impl Drop for TempSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn output(cmd: &mut Command, code: i32) -> Output {
    let out = cmd.output().unwrap();
    let args = cmd.get_args();
    assert_eq!(out.status.code(), Some(code), "{args:?}\n{out:?}");
    out
}
pub fn report(cmd: &mut Command, code: i32) -> Json {
    json(str_out(&output(cmd, code).stdout))
}

pub fn rolled_log(sb: &TempSandbox) -> String {
    let dir = fs::read_dir(sb.path("logs")).unwrap().map(Result::unwrap);
    let log: String = dir
        .filter(|e| e.file_name().to_string_lossy().starts_with("audit.jsonl"))
        .map(|e| fs::read_to_string(e.path()).unwrap())
        .collect();
    assert!(!log.is_empty());
    log
}

pub const LOG: &[&str] = &[
    "--log",
    "deskdive::telemetry=info,deskdive_adapters=debug",
    "--log-format",
    "jsonl",
    "--log-file",
    "logs/audit.jsonl",
];

pub fn config(kind: &str, url: &str, options: &str, role: &str) -> String {
    let topology = match role {
        "brain" => "brain_only",
        "duplex" => "full_duplex",
        _ => panic!("unknown role {role}"),
    };
    format!(
        "version = 3\n[providers.p]\nkind = \"{kind}\"\nendpoint = \"{url}\"\nmodel = \"test-model\"\n{options}\n[routing]\ntopology = \"{topology}\"\n{role} = {{ provider = \"p\" }}\n"
    )
}

pub fn tool_turn(i: usize, args: &str, extra: &str) -> String {
    let event = format!(
        r#"data: {{"choices":[{{"index":0,"delta":{{{extra}"tool_calls":[{{"index":0,"id":"c{i}","type":"function","function":{{"name":"desktop_act","arguments":{args:?}}}}}]}},"finish_reason":"tool_calls"}}]}}"#
    );
    format!("{event}\n\ndata: [DONE]\n\n")
}

pub const VALID_16X16_JPEG: &[u8] = b"\xff\xd8\xff\xe0\x00\x10\x4a\x46\x49\x46\x00\x01\x02\x00\x00\x01\x00\x01\x00\x00\xff\xfe\x00\x11\x4c\x61\x76\x63\x35\x38\x2e\x31\x33\x34\x2e\x31\x30\x30\x00\xff\xdb\x00\x43\x00\x08\x04\x04\x04\x04\x04\x05\x05\x05\x05\x05\x05\x06\x06\x06\x06\x06\x06\x06\x06\x06\x06\x06\x06\x06\x07\x07\x07\x08\x08\x08\x07\x07\x07\x06\x06\x07\x07\x08\x08\x08\x08\x09\x09\x09\x08\x08\x08\x08\x09\x09\x0a\x0a\x0a\x0c\x0c\x0b\x0b\x0e\x0e\x0e\x11\x11\x14\xff\xc4\x00\x4c\x00\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x07\x01\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x05\x07\x10\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x11\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\xff\xc0\x00\x11\x08\x00\x10\x00\x10\x03\x01\x22\x00\x02\x11\x00\x03\x11\x00\xff\xda\x00\x0c\x03\x01\x00\x02\x11\x03\x11\x00\x3f\x00\x8e\x00\xbf\x8b\x7f\xff\xd9";

pub fn valid_jpeg_observation_json() -> String {
    let csv = VALID_16X16_JPEG
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"id":1,"surface_id":1,"acquired":{{"mono_us":1000,"bracket_end_us":null,"source":"estimated"}},"transform":{{"monitor_id":"primary","virtual_x":0,"virtual_y":0,"width":16,"height":16,"scale_factor":1.0}},"roi":null,"base_observation_id":null,"changed_tiles":[],"dhash":0,"encoded":{{"mime":"image/jpeg","bytes":[{csv}],"width":16,"height":16,"sha256":"5bebf5d88dea5be83a331a666953da1a02e1fd54442460a3acacb914d18c133b"}},"active_window":{{"app_id":"com.example.App","title":"Test","surface_id":"1","bounds":null}},"scene_revision":1}}"#
    )
}

// Keep the number token intact so JSON-RPC ids never round through floating point.
#[derive(Debug, PartialEq)]
pub enum Json {
    Obj(BTreeMap<String, Json>),
    Arr(Vec<Json>),
    Str(String),
    Num(String),
    Bool(bool),
    Null,
}
impl std::ops::Index<&str> for Json {
    type Output = Self;
    fn index(&self, key: &str) -> &Self {
        self.get(key)
            .unwrap_or_else(|| panic!("missing {key} in {self:?}"))
    }
}
impl Json {
    pub fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Obj(m) => m.get(key),
            _ => None,
        }
    }
    pub fn text(&self) -> &str {
        match self {
            Self::Str(s) => s,
            _ => panic!("expected str: {self:?}"),
        }
    }
    pub fn array(&self) -> &[Self] {
        match self {
            Self::Arr(a) => a,
            _ => panic!("expected arr: {self:?}"),
        }
    }
    pub fn uint(&self) -> u64 {
        match self {
            Self::Num(n) => n.parse().unwrap(),
            _ => panic!("expected num: {self:?}"),
        }
    }
}

pub fn json(mut input: &str) -> Json {
    let value = parse(&mut input);
    assert!(input.trim().is_empty(), "trailing JSON: {input}");
    value
}

fn take(s: &mut &str, prefix: &str) -> bool {
    *s = s.trim_start();
    let Some(rest) = s.strip_prefix(prefix) else {
        return false;
    };
    *s = rest;
    true
}

fn string(s: &mut &str) -> String {
    assert!(take(s, "\""));
    let mut text = String::new();
    loop {
        let (literal, tail) = s.split_at(s.find(['"', '\\']).expect("unterminated string"));
        assert!(!literal.bytes().any(|b| b < 32));
        text.push_str(literal);
        *s = &tail[1..];
        if tail.starts_with('"') {
            return text;
        }
        let escape = s.as_bytes()[0];
        *s = &s[1..];
        text.push(match escape {
            b'"' | b'/' | b'\\' => escape as char,
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'b' => '\x08',
            b'f' => '\x0c',
            b'u' => {
                let mut u = Vec::new();
                loop {
                    u.push(u16::from_str_radix(&s[..4], 16).unwrap());
                    *s = &s[4..];
                    match s.strip_prefix("\\u") {
                        Some(r) => *s = r,
                        None => break,
                    }
                }
                text.push_str(&String::from_utf16(&u).unwrap());
                continue;
            }
            _ => panic!("bad escape"),
        });
    }
}

fn parse_seq(s: &mut &str, end: &str, mut f: impl FnMut(&mut &str)) {
    if !take(s, end) {
        loop {
            f(s);
            if take(s, end) {
                break;
            }
            assert!(take(s, ","));
        }
    }
}

fn parse(s: &mut &str) -> Json {
    if take(s, "{") {
        let mut fields = BTreeMap::new();
        parse_seq(s, "}", |s| {
            let key = string(s);
            assert!(take(s, ":"));
            assert!(fields.insert(key, parse(s)).is_none());
        });
        return Json::Obj(fields);
    }
    if take(s, "[") {
        let mut items = vec![];
        parse_seq(s, "]", |s| items.push(parse(s)));
        return Json::Arr(items);
    }
    if s.starts_with('"') {
        return Json::Str(string(s));
    }
    let idx = s
        .find([',', ']', '}', ' ', '\t', '\r', '\n'])
        .unwrap_or(s.len());
    let (token, rest) = s.split_at(idx);
    *s = rest;
    match token {
        "true" => Json::Bool(true),
        "false" => Json::Bool(false),
        "null" => Json::Null,
        n => {
            assert!(
                n.parse::<u64>().is_ok()
                    || n.parse::<i64>().is_ok()
                    || (n.contains(['.', 'e', 'E']) && n.parse::<f64>().is_ok_and(f64::is_finite)),
                "invalid JSON: {n}"
            );
            Json::Num(n.to_owned())
        }
    }
}

pub fn wait_child_exit(mut child: Child, timeout: Duration) -> ExitStatus {
    let (tx, rx) = mpsc::channel();
    let pid = child.id();
    let waiter = thread::spawn(move || {
        let _ = tx.send(child.wait());
    });
    let result = rx.recv_timeout(timeout).unwrap_or_else(|e| {
        #[cfg(unix)]
        let _ = Command::new("kill")
            .arg("-KILL")
            .arg(pid.to_string())
            .status();
        panic!("child {pid} failed to exit in {timeout:?}: {e}");
    });
    waiter.join().unwrap();
    result.unwrap()
}

pub const INIT: &str = r#"{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"blackbox","version":"1"}}"#;
pub const READY: &str = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;

pub struct McpClient {
    child: Child,
    stdin: ChildStdin,
    replies: mpsc::Receiver<String>,
    reader: JoinHandle<()>,
    next: u64,
}

impl McpClient {
    pub fn start(cmd: &mut Command) -> Self {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, replies) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if tx.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut client = Self {
            child,
            stdin,
            replies,
            reader,
            next: 9_007_199_254_740_993,
        };
        let init = client.request("initialize", INIT);
        assert_eq!(init["result"]["serverInfo"]["name"].text(), "deskdive");
        writeln!(client.stdin, "{READY}").unwrap();
        client
    }
    fn request(&mut self, method: &str, params: &str) -> Json {
        let id = self.next;
        self.next += 1;
        writeln!(
            self.stdin,
            r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params}}}"#
        )
        .unwrap();
        let line = self.replies.recv_timeout(TIMEOUT).unwrap();
        let response = json(&line);
        assert_eq!(response["jsonrpc"].text(), "2.0");
        assert_eq!(response["id"].uint(), id);
        response
    }
    pub fn tools(&mut self) -> Json {
        let list = self.request("tools/list", "{}");
        let names = list["result"]["tools"]
            .array()
            .iter()
            .map(|t| t["name"].text())
            .collect::<Vec<_>>();
        let want: Vec<_> = "desktop_observe desktop_act overlay_annotate session_status session_resume session_stop".split(' ').collect();
        assert_eq!(names, want);
        list
    }
    pub fn call(&mut self, name: &str, args: &str) -> Json {
        self.request(
            "tools/call",
            &format!(r#"{{"name":"{name}","arguments":{args}}}"#),
        )
    }
    pub fn tool(&mut self, name: &str, args: &str) -> Json {
        let response = self.call(name, args);
        let result = &response["result"];
        assert_ne!(result.get("isError"), Some(&Json::Bool(true)), "{result:?}");
        json(result["content"].array()[0]["text"].text())
    }
    pub fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        self.reader.join().unwrap();
    }
    pub fn finish(self, eof: bool) {
        if eof {
            drop(self.stdin)
        }
        assert!(wait_child_exit(self.child, TIMEOUT).success());
        self.reader.join().unwrap();
        assert_eq!(self.replies.into_iter().next(), None);
    }
}

pub struct Request {
    pub method: String,
    pub target: String,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}
fn read_request(stream: &mut TcpStream) -> Request {
    let mut r = BufReader::new(stream);
    let mut line = String::new();
    r.read_line(&mut line).unwrap();
    let mut p = line.split_whitespace();
    let (method, target) = (p.next().unwrap().into(), p.next().unwrap().into());
    let mut headers = BTreeMap::new();
    for row in r.by_ref().lines().map(Result::unwrap) {
        if row.is_empty() {
            break;
        }
        let (k, v) = row.split_once(':').unwrap();
        headers.insert(k.to_ascii_lowercase(), v.trim().to_owned());
    }
    let size = headers
        .get("content-length")
        .map_or(0, |n| n.parse().unwrap());
    let mut body = vec![0; size];
    r.read_exact(&mut body).unwrap();
    Request {
        method,
        target,
        headers,
        body: String::from_utf8(body).unwrap(),
    }
}

// HTTP and WebSocket fixtures share the listener and its checked shutdown.
struct Listener {
    addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}
impl Listener {
    fn start(mut serve: impl FnMut(usize, Request, TcpStream) + Send + 'static) -> Self {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = socket.local_addr().unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stopped = shutdown.clone();
        let handle = thread::spawn(move || {
            for (idx, stream) in socket.incoming().enumerate() {
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                let mut stream = stream.unwrap();
                stream.set_read_timeout(Some(TIMEOUT)).unwrap();
                stream.set_write_timeout(Some(TIMEOUT)).unwrap();
                serve(idx, read_request(&mut stream), stream);
            }
        });
        Self {
            addr,
            shutdown,
            handle: Some(handle),
        }
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let handle = self.handle.take().unwrap();
        // Wake blocking accept. Shutdown is checked before parsing any request.
        let _ = TcpStream::connect_timeout(&self.addr, TIMEOUT);
        if let Err(err) = handle.join()
            && !thread::panicking()
        {
            std::panic::resume_unwind(err);
        }
    }
}
pub struct FakeHttpServer(Listener);
impl FakeHttpServer {
    pub fn pending(ready: mpsc::Sender<()>, release: mpsc::Receiver<()>) -> Self {
        Self(Listener::start(move |_, req, _stream| {
            assert_eq!(req.method, "POST");
            ready.send(()).unwrap();
            release.recv_timeout(TIMEOUT).unwrap();
        }))
    }

    pub fn start(mut reply: impl FnMut(usize, Request) -> (u16, String) + Send + 'static) -> Self {
        Self(Listener::start(move |idx, req, mut stream| {
            let (code, body) = reply(idx, req);
            let mime = if body.starts_with('{') {
                "application/json"
            } else {
                "text/event-stream"
            };
            write!(stream,"HTTP/1.1 {code} Mock\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }))
    }
    pub fn url(&self) -> String {
        format!("http://{}", self.0.addr)
    }
}
