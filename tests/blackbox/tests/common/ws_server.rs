use super::{Json, Listener, Request, json};
use std::io::{Read, Write};
use std::net::TcpStream;

pub struct FakeWsServer(Listener);

impl FakeWsServer {
    pub fn start(
        protocol: Option<&'static str>,
        mut session: impl FnMut(usize, Request, &mut Ws) + Send + 'static,
    ) -> Self {
        Self(Listener::start(move |idx, req, mut stream| {
            assert_eq!(req.method, "GET");
            let accept = compute_ws_accept(&req.headers["sec-websocket-key"]);
            let mut reply = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n"
            );
            if let Some(p) = protocol {
                assert!(
                    req.headers["sec-websocket-protocol"]
                        .split(',')
                        .any(|s| s.trim() == p)
                );
                reply.push_str(&format!("Sec-WebSocket-Protocol: {p}\r\n"));
            }
            write!(stream, "{reply}\r\n").unwrap();
            session(idx, req, &mut Ws(stream));
        }))
    }
    pub fn url(&self, path: &str) -> String {
        format!("ws://{}{path}", self.0.addr)
    }
}

pub struct Ws(TcpStream);
impl Ws {
    // Fixtures use complete, masked client frames and small unmasked server replies.
    fn read<const N: usize>(&mut self) -> [u8; N] {
        let mut buf = [0; N];
        self.0.read_exact(&mut buf).unwrap();
        buf
    }
    fn frame(&mut self, kind: u8) -> Vec<u8> {
        let [op, len] = self.read();
        assert_eq!(op, 0x80 | kind);
        assert_ne!(len & 0x80, 0);
        let size = match len & 127 {
            126 => u16::from_be_bytes(self.read()) as usize,
            127 => usize::try_from(u64::from_be_bytes(self.read())).unwrap(),
            n => n as usize,
        };
        assert!(size < 16 * 1024 * 1024);
        let mask = self.read::<4>();
        let mut bytes = vec![0; size];
        self.0.read_exact(&mut bytes).unwrap();
        for (i, b) in bytes.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
        bytes
    }
    fn write(&mut self, kind: u8, body: &[u8]) {
        let mut frame = vec![0x80 | kind];
        if body.len() < 126 {
            frame.push(body.len() as u8);
        } else {
            frame.extend([126]);
            frame.extend((body.len() as u16).to_be_bytes());
        }
        frame.extend(body);
        self.0.write_all(&frame).unwrap();
    }
    pub fn text(&mut self) -> String {
        String::from_utf8(self.frame(1)).unwrap()
    }
    pub fn finish(&mut self) -> Vec<String> {
        let mut rest = Vec::new();
        loop {
            let mut op = [0];
            assert_eq!(self.0.peek(&mut op).unwrap(), 1);
            if op[0] == 0x88 {
                let close = self.frame(8);
                self.write(8, &close);
                return rest;
            }
            rest.push(self.text());
        }
    }
    pub fn until(&mut self, needle: &str) -> String {
        (0..16)
            .map(|_| self.text())
            .find(|t| t.contains(needle))
            .unwrap_or_else(|| panic!("missing frame {needle}"))
    }
    pub fn close(&mut self, code: u16, reason: &str) {
        self.write(8, &[&code.to_be_bytes(), reason.as_bytes()].concat());
    }
    pub fn send(&mut self, lines: &[&str]) {
        lines.iter().for_each(|l| self.write(1, l.as_bytes()));
    }
    pub fn event(&mut self, kind: u8, header: &str, payload: &[u8]) {
        let hlen = (header.len() as u32).to_be_bytes();
        self.write(
            2,
            &[&[0xdd, kind, 0, 0], &hlen[..], header.as_bytes(), payload].concat(),
        );
    }
    pub fn binary(&mut self) -> (u8, Json, Vec<u8>) {
        let b = self.frame(2);
        assert_eq!(b[0], 0xdd);
        let end = 8 + u32::from_be_bytes(b[4..8].try_into().unwrap()) as usize;
        (b[1], json(super::str_out(&b[8..end])), b[end..].to_vec())
    }
}

fn compute_ws_accept(ws_key: &str) -> String {
    b64_encode(&sha1_digest(
        format!("{ws_key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
    ))
}

fn sha1_digest(msg: &[u8]) -> Vec<u8> {
    let mut buf = [msg, &[0x80]].concat();
    buf.resize((buf.len() + 8).next_multiple_of(64) - 8, 0);
    buf.extend_from_slice(&((msg.len() as u64) * 8).to_be_bytes());
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    for c in buf.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(c[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut cc, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & cc) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ cc ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & cc) | (b & d) | (cc & d), 0x8F1BBCDCu32),
                _ => (b ^ cc ^ d, 0xCA62C1D6u32),
            };
            let t = [a.rotate_left(5), f, e, k, wi]
                .into_iter()
                .fold(0u32, u32::wrapping_add);
            (e, d, cc, b, a) = (d, cc, b.rotate_left(30), a, t);
        }
        for (s, v) in h.iter_mut().zip([a, b, cc, d, e]) {
            *s = s.wrapping_add(v);
        }
    }
    h.iter().flat_map(|w| w.to_be_bytes()).collect()
}

fn b64_encode(input: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for c in input.chunks(3) {
        let b = |i| u32::from(*c.get(i).unwrap_or(&0));
        let n = (b(0) << 16) | (b(1) << 8) | b(2);
        for j in 0..4 {
            out.push(if j <= c.len() {
                A[((n >> (18 - 6 * j)) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}
