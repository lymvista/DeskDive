use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct WsHandshake {
    pub connection_idx: usize,
    pub method: String,
    pub target: String,
    pub headers: BTreeMap<String, String>,
    pub subprotocols: Vec<String>,
}

#[allow(dead_code)]
impl WsHandshake {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub enum WsHandshakeDecision {
    Accept { subprotocol: Option<String> },
    Reject { status: u16, body: String },
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WsFrame {
    Text(String),
    Binary(Vec<u8>),
    Close,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct WsSessionRecord {
    pub handshake: WsHandshake,
    pub received: Vec<WsFrame>,
}

#[allow(dead_code)]
pub struct WsConn {
    stream: TcpStream,
    records: Arc<Mutex<Vec<WsSessionRecord>>>,
    session_idx: usize,
}

#[allow(dead_code)]
impl WsConn {
    pub fn recv_frame(&mut self) -> Option<WsFrame> {
        let mut frag_opcode: Option<u8> = None;
        let mut frag_buf: Vec<u8> = Vec::new();

        loop {
            let mut hdr = [0u8; 2];
            if self.stream.read_exact(&mut hdr).is_err() {
                return None;
            }
            let fin = (hdr[0] & 0x80) != 0;
            let opcode = hdr[0] & 0x0f;
            let masked = (hdr[1] & 0x80) != 0;
            let len7 = hdr[1] & 0x7f;

            let payload_len: usize = match len7 {
                126 => {
                    let mut ext = [0u8; 2];
                    self.stream.read_exact(&mut ext).ok()?;
                    u16::from_be_bytes(ext) as usize
                }
                127 => {
                    let mut ext = [0u8; 8];
                    self.stream.read_exact(&mut ext).ok()?;
                    usize::try_from(u64::from_be_bytes(ext)).ok()?
                }
                n => n as usize,
            };

            let mask_key = if masked {
                let mut m = [0u8; 4];
                self.stream.read_exact(&mut m).ok()?;
                Some(m)
            } else {
                None
            };

            let mut payload = vec![0u8; payload_len];
            if payload_len > 0 {
                self.stream.read_exact(&mut payload).ok()?;
            }
            if let Some(m) = mask_key {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i % 4];
                }
            }

            match opcode {
                0x8 => {
                    // Close frame: echo close back cleanly if not already closed
                    let _ = self.write_raw_frame(0x8, &payload[..payload.len().min(2)]);
                    self.push_record(WsFrame::Close);
                    return Some(WsFrame::Close);
                }
                0x9 => {
                    // Ping -> Pong
                    let _ = self.write_raw_frame(0xA, &payload);
                    continue;
                }
                0xA => continue, // Pong
                0x0 => {
                    frag_buf.extend_from_slice(&payload);
                    if fin {
                        let op = frag_opcode.take().unwrap_or(0x1);
                        let data = std::mem::take(&mut frag_buf);
                        return Some(self.finish_data_frame(op, data));
                    }
                }
                0x1 | 0x2 => {
                    if fin {
                        return Some(self.finish_data_frame(opcode, payload));
                    }
                    frag_opcode = Some(opcode);
                    frag_buf.extend_from_slice(&payload);
                }
                _ => continue,
            }
        }
    }

    fn finish_data_frame(&self, opcode: u8, payload: Vec<u8>) -> WsFrame {
        let frame = if opcode == 0x1 {
            WsFrame::Text(String::from_utf8_lossy(&payload).into_owned())
        } else {
            WsFrame::Binary(payload)
        };
        self.push_record(frame.clone());
        frame
    }

    fn push_record(&self, frame: WsFrame) {
        if let Ok(mut recs) = self.records.lock()
            && let Some(rec) = recs.get_mut(self.session_idx)
        {
            rec.received.push(frame);
        }
    }

    pub fn send_text(&mut self, text: &str) -> std::io::Result<()> {
        self.write_raw_frame(0x1, text.as_bytes())
    }

    pub fn send_binary(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.write_raw_frame(0x2, data)
    }

    pub fn send_close(&mut self, code: u16, reason: &str) -> std::io::Result<()> {
        let mut payload = Vec::with_capacity(2 + reason.len());
        payload.extend_from_slice(&code.to_be_bytes());
        payload.extend_from_slice(reason.as_bytes());
        self.write_raw_frame(0x8, &payload)
    }

    fn write_raw_frame(&mut self, opcode: u8, payload: &[u8]) -> std::io::Result<()> {
        let mut out = Vec::with_capacity(10 + payload.len());
        out.push(0x80 | (opcode & 0x0f));
        let len = payload.len();
        if len < 126 {
            out.push(len as u8);
        } else if len <= u16::MAX as usize {
            out.push(126);
            out.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            out.push(127);
            out.extend_from_slice(&(len as u64).to_be_bytes());
        }
        out.extend_from_slice(payload);
        self.stream.write_all(&out)?;
        self.stream.flush()
    }
}

pub struct FakeWsServer {
    addr: SocketAddr,
    records: Arc<Mutex<Vec<WsSessionRecord>>>,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

#[allow(dead_code)]
impl FakeWsServer {
    pub fn start<H, F>(handshake_fn: H, session_fn: F) -> Self
    where
        H: Fn(&WsHandshake) -> WsHandshakeDecision + Send + Sync + 'static,
        F: Fn(WsHandshake, WsConn) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake WS server");
        listener
            .set_nonblocking(false)
            .expect("blocking listener mode");
        let addr = listener.local_addr().expect("listener local_addr");
        let records = Arc::new(Mutex::new(Vec::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let handshake_fn = Arc::new(handshake_fn);
        let session_fn = Arc::new(session_fn);

        let recs_bg = Arc::clone(&records);
        let shut_bg = Arc::clone(&shutdown);
        let handle = thread::spawn(move || {
            let mut conn_counter = 0usize;
            while !shut_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if shut_bg.load(Ordering::Acquire) {
                            break;
                        }
                        let conn_idx = conn_counter;
                        conn_counter += 1;
                        let recs_c = Arc::clone(&recs_bg);
                        let h_fn = Arc::clone(&handshake_fn);
                        let s_fn = Arc::clone(&session_fn);
                        thread::spawn(move || {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
                            handle_ws_client(stream, conn_idx, recs_c, &*h_fn, &*s_fn);
                        });
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            records,
            shutdown,
            handle: Some(handle),
        }
    }

    pub fn ws_url(&self, path_and_query: &str) -> String {
        format!("ws://{}{}", self.addr, path_and_query)
    }

    pub fn sessions(&self) -> Vec<WsSessionRecord> {
        self.records.lock().expect("lock WS records").clone()
    }
}

impl Drop for FakeWsServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_ws_client<H, F>(
    mut stream: TcpStream,
    conn_idx: usize,
    records: Arc<Mutex<Vec<WsSessionRecord>>>,
    handshake_fn: &H,
    session_fn: &F,
) where
    H: Fn(&WsHandshake) -> WsHandshakeDecision,
    F: Fn(WsHandshake, WsConn),
{
    let Some((hs, ws_key)) = read_ws_handshake(&mut stream, conn_idx) else {
        return;
    };

    let session_idx = {
        let mut guard = records.lock().expect("lock WS records");
        let idx = guard.len();
        guard.push(WsSessionRecord {
            handshake: hs.clone(),
            received: Vec::new(),
        });
        idx
    };

    match handshake_fn(&hs) {
        WsHandshakeDecision::Reject { status, body } => {
            let reason = match status {
                401 => "Unauthorized",
                403 => "Forbidden",
                _ => "Bad Request",
            };
            let resp = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
        WsHandshakeDecision::Accept { subprotocol } => {
            let accept = compute_ws_accept(&ws_key);
            let mut resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n"
            );
            if let Some(sub) = subprotocol {
                resp.push_str(&format!("Sec-WebSocket-Protocol: {sub}\r\n"));
            }
            resp.push_str("\r\n");
            if stream.write_all(resp.as_bytes()).is_err() || stream.flush().is_err() {
                return;
            }
            let conn = WsConn {
                stream,
                records,
                session_idx,
            };
            session_fn(hs, conn);
        }
    }
}

fn read_ws_handshake(stream: &mut TcpStream, conn_idx: usize) -> Option<(WsHandshake, String)> {
    let mut reader = BufReader::new(stream);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).ok()? == 0 {
        return None;
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();

    let mut headers = BTreeMap::new();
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
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let ws_key = headers.get("sec-websocket-key")?.clone();
    let subprotocols = headers
        .get("sec-websocket-protocol")
        .map(|s| {
            s.split(',')
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect()
        })
        .unwrap_or_default();

    Some((
        WsHandshake {
            connection_idx: conn_idx,
            method,
            target,
            headers,
            subprotocols,
        },
        ws_key,
    ))
}

fn compute_ws_accept(ws_key: &str) -> String {
    const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
    let mut data = Vec::with_capacity(ws_key.len() + GUID.len());
    data.extend_from_slice(ws_key.trim().as_bytes());
    data.extend_from_slice(GUID.as_bytes());
    let digest = sha1_digest(&data);
    b64_encode(&digest)
}

fn sha1_digest(msg: &[u8]) -> [u8; 20] {
    let bit_len = (msg.len() as u64) * 8;
    let mut buf = msg.to_vec();
    buf.push(0x80);
    while (buf.len() % 64) != 56 {
        buf.push(0);
    }
    buf.extend_from_slice(&bit_len.to_be_bytes());

    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];

    for chunk in buf.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, slot) in w.iter_mut().enumerate().take(16) {
            let off = i * 4;
            *slot =
                u32::from_be_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[allow(dead_code)]
pub fn b64_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[allow(dead_code)]
pub fn encode_dd_binary_frame(frame_type: u8, header_json: &str, payload: &[u8]) -> Vec<u8> {
    let hb = header_json.as_bytes();
    let hlen = u32::try_from(hb.len()).expect("header fits u32");
    let mut out = Vec::with_capacity(8 + hb.len() + payload.len());
    out.extend_from_slice(&[0xDD, frame_type, 0, 0]);
    out.extend_from_slice(&hlen.to_be_bytes());
    out.extend_from_slice(hb);
    out.extend_from_slice(payload);
    out
}

#[allow(dead_code)]
pub fn decode_dd_binary_frame(data: &[u8]) -> Option<(u8, String, Vec<u8>)> {
    if data.len() < 8 || data[0] != 0xDD {
        return None;
    }
    let hlen = u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let end = 8usize.checked_add(hlen)?;
    if end > data.len() {
        return None;
    }
    let header = String::from_utf8_lossy(&data[8..end]).into_owned();
    Some((data[1], header, data[end..].to_vec()))
}
