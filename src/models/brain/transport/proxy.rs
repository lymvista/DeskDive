use hyper_util::client::proxy::matcher::{Intercept, Matcher};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tokio_tungstenite::tungstenite::http::Uri;
use url::{Host, Url};

use crate::models::ModelError;

use super::{connect_addresses, resolve_host};

const MAX_PROXY_HEADERS: usize = 16 * 1024;

fn transport(message: &str) -> ModelError {
    ModelError::Transport(message.into())
}

pub(super) fn intercept(url: &Url) -> Option<Intercept> {
    intercept_with(url, &Matcher::from_env())
}

pub(super) fn intercept_with(url: &Url, matcher: &Matcher) -> Option<Intercept> {
    let mut target = url.clone();
    match target.scheme() {
        "ws" => target.set_scheme("http").ok()?,
        "wss" => target.set_scheme("https").ok()?,
        _ => return None,
    };
    let uri: Uri = target.as_str().parse().ok()?;
    matcher.intercept(&uri)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProxyScheme {
    Http,
    Socks5,
    Socks5h,
}

pub(super) async fn connect(url: &Url, proxy: &Intercept) -> Result<TcpStream, ModelError> {
    let (scheme, proxy_host, proxy_port) = proxy_route(proxy)?;
    match scheme {
        ProxyScheme::Http => http_connect(url, proxy, &proxy_host, proxy_port).await,
        ProxyScheme::Socks5 => socks5_connect(url, proxy, false, &proxy_host, proxy_port).await,
        ProxyScheme::Socks5h => socks5_connect(url, proxy, true, &proxy_host, proxy_port).await,
    }
}

fn target_parts(url: &Url) -> Result<(String, u16), ModelError> {
    let host = match url.host() {
        Some(Host::Domain(host)) => host.to_owned(),
        Some(Host::Ipv4(ip)) => ip.to_string(),
        Some(Host::Ipv6(ip)) => ip.to_string(),
        None => return Err(transport("Invalid WebSocket endpoint")),
    };
    let port = url
        .port_or_known_default()
        .ok_or_else(|| transport("Invalid WebSocket endpoint"))?;
    Ok((host, port))
}

fn authority(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn proxy_route(proxy: &Intercept) -> Result<(ProxyScheme, String, u16), ModelError> {
    let (scheme, default_port) = match proxy.uri().scheme_str() {
        Some("http") => (ProxyScheme::Http, 80),
        Some("socks5") => (ProxyScheme::Socks5, 1080),
        Some("socks5h") => (ProxyScheme::Socks5h, 1080),
        _ => return Err(transport("Unsupported WebSocket proxy scheme")),
    };
    let (host, port) = proxy_parts(proxy, default_port)?;
    Ok((scheme, host, port))
}

fn proxy_parts(proxy: &Intercept, default_port: u16) -> Result<(String, u16), ModelError> {
    let url = Url::parse(&proxy.uri().to_string())
        .map_err(|_| transport("Invalid WebSocket proxy URL"))?;
    let host = match url.host() {
        Some(Host::Domain(host)) => host.to_owned(),
        Some(Host::Ipv4(ip)) => ip.to_string(),
        Some(Host::Ipv6(ip)) => ip.to_string(),
        None => return Err(transport("Invalid WebSocket proxy URL")),
    };
    Ok((host, url.port().unwrap_or(default_port)))
}

async fn connect_proxy_tcp(host: &str, port: u16) -> Result<TcpStream, ModelError> {
    let (preferred, other) = resolve_host(host, port)
        .await
        .map_err(|_| transport("Cannot reach WebSocket proxy"))?;
    let stream = connect_addresses(&preferred, &other)
        .await
        .map_err(|_| transport("Cannot reach WebSocket proxy"))?;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

async fn http_connect(
    url: &Url,
    proxy: &Intercept,
    proxy_host: &str,
    proxy_port: u16,
) -> Result<TcpStream, ModelError> {
    let mut stream = connect_proxy_tcp(proxy_host, proxy_port).await?;
    let (host, port) = target_parts(url)?;
    let authority = authority(&host, port);
    let mut request =
        format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nConnection: keep-alive\r\n")
            .into_bytes();
    if let Some(auth) = proxy.basic_auth() {
        request.extend_from_slice(b"Proxy-Authorization: ");
        request.extend_from_slice(auth.as_bytes());
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"\r\n");
    stream
        .write_all(&request)
        .await
        .map_err(|_| transport("WebSocket proxy handshake failed"))?;
    let response = read_proxy_headers(&mut stream).await?;
    let first = response.split(|byte| *byte == b'\n').next().unwrap_or(&[]);
    let first = std::str::from_utf8(first)
        .map_err(|_| transport("WebSocket proxy handshake failed"))?
        .trim_end_matches('\r');
    let mut parts = first.split_whitespace();
    let version = parts.next().unwrap_or_default();
    let status = parts
        .next()
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|_| version.starts_with("HTTP/"))
        .ok_or_else(|| transport("WebSocket proxy handshake failed"))?;
    if (200..300).contains(&status) {
        return Ok(stream);
    }
    Err(transport(&format!(
        "WebSocket proxy rejected CONNECT (HTTP {status})"
    )))
}

async fn read_proxy_headers(stream: &mut TcpStream) -> Result<Vec<u8>, ModelError> {
    let mut response = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while !response.ends_with(b"\r\n\r\n") {
        if response.len() >= MAX_PROXY_HEADERS {
            return Err(transport("WebSocket proxy response too large"));
        }
        stream
            .read_exact(&mut byte)
            .await
            .map_err(|_| transport("WebSocket proxy handshake failed"))?;
        response.push(byte[0]);
    }
    Ok(response)
}

async fn socks5_connect(
    url: &Url,
    proxy: &Intercept,
    remote_dns: bool,
    proxy_host: &str,
    proxy_port: u16,
) -> Result<TcpStream, ModelError> {
    let (host, port) = target_parts(url)?;
    if !remote_dns && matches!(url.host(), Some(Host::Domain(_))) {
        let (preferred, other) = resolve_host(&host, port)
            .await
            .map_err(|_| transport("DNS lookup failed for WebSocket endpoint"))?;
        let addresses: Vec<_> = preferred.into_iter().chain(other).collect();
        if addresses.is_empty() {
            return Err(transport("DNS lookup failed for WebSocket endpoint"));
        }
        return socks5_connect_addresses(url, proxy, proxy_host, proxy_port, addresses).await;
    }
    socks5_connect_address(url, proxy, proxy_host, proxy_port, None).await
}

async fn socks5_connect_addresses(
    url: &Url,
    proxy: &Intercept,
    proxy_host: &str,
    proxy_port: u16,
    addresses: Vec<std::net::SocketAddr>,
) -> Result<TcpStream, ModelError> {
    let mut last_error = None;
    for address in addresses {
        match socks5_connect_address(url, proxy, proxy_host, proxy_port, Some(address)).await {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| transport("DNS lookup failed for WebSocket endpoint")))
}

async fn socks5_connect_address(
    url: &Url,
    proxy: &Intercept,
    proxy_host: &str,
    proxy_port: u16,
    resolved: Option<std::net::SocketAddr>,
) -> Result<TcpStream, ModelError> {
    let mut stream = connect_proxy_tcp(proxy_host, proxy_port).await?;
    let auth = proxy.raw_auth();
    let methods: &[u8] = if auth.is_some() { &[0, 2] } else { &[0] };
    let mut greeting = Vec::with_capacity(2 + methods.len());
    greeting.push(5);
    greeting.push(methods.len() as u8);
    greeting.extend_from_slice(methods);
    stream
        .write_all(&greeting)
        .await
        .map_err(|_| transport("SOCKS5 proxy handshake failed"))?;
    let mut choice = [0u8; 2];
    stream
        .read_exact(&mut choice)
        .await
        .map_err(|_| transport("SOCKS5 proxy handshake failed"))?;
    if choice[0] != 5 {
        return Err(transport("SOCKS5 proxy handshake failed"));
    }
    match choice[1] {
        0 => {}
        2 => {
            let (user, password) =
                auth.ok_or_else(|| transport("SOCKS5 proxy requested authentication"))?;
            let user_len = u8::try_from(user.len())
                .ok()
                .filter(|len| *len > 0)
                .ok_or_else(|| transport("SOCKS5 proxy credentials are invalid"))?;
            let password_len = u8::try_from(password.len())
                .map_err(|_| transport("SOCKS5 proxy credentials are invalid"))?;
            let mut message = Vec::with_capacity(3 + user.len() + password.len());
            message.extend_from_slice(&[1, user_len]);
            message.extend_from_slice(user.as_bytes());
            message.push(password_len);
            message.extend_from_slice(password.as_bytes());
            stream
                .write_all(&message)
                .await
                .map_err(|_| transport("SOCKS5 proxy authentication failed"))?;
            let mut reply = [0u8; 2];
            stream
                .read_exact(&mut reply)
                .await
                .map_err(|_| transport("SOCKS5 proxy authentication failed"))?;
            if reply != [1, 0] {
                return Err(transport("SOCKS5 proxy authentication failed"));
            }
        }
        _ => return Err(transport("SOCKS5 proxy rejected authentication")),
    }

    let (host, port) = target_parts(url)?;
    let mut request = vec![5, 1, 0];
    match url.host() {
        Some(Host::Ipv4(ip)) => {
            request.push(1);
            request.extend_from_slice(&ip.octets());
        }
        Some(Host::Ipv6(ip)) => {
            request.push(4);
            request.extend_from_slice(&ip.octets());
        }
        Some(Host::Domain(_)) => {
            if let Some(address) = resolved {
                match address {
                    std::net::SocketAddr::V4(address) => {
                        request.push(1);
                        request.extend_from_slice(&address.ip().octets());
                    }
                    std::net::SocketAddr::V6(address) => {
                        request.push(4);
                        request.extend_from_slice(&address.ip().octets());
                    }
                }
            } else {
                let len = u8::try_from(host.len())
                    .ok()
                    .filter(|len| *len > 0)
                    .ok_or_else(|| transport("DNS lookup failed for WebSocket endpoint"))?;
                request.push(3);
                request.push(len);
                request.extend_from_slice(host.as_bytes());
            }
        }
        None => return Err(transport("Invalid WebSocket endpoint")),
    }
    request.extend_from_slice(&port.to_be_bytes());
    stream
        .write_all(&request)
        .await
        .map_err(|_| transport("SOCKS5 proxy connect failed"))?;
    let mut reply = [0u8; 4];
    stream
        .read_exact(&mut reply)
        .await
        .map_err(|_| transport("SOCKS5 proxy connect failed"))?;
    if reply[0] != 5 {
        return Err(transport("SOCKS5 proxy connect failed"));
    }
    if reply[1] != 0 {
        return Err(transport("SOCKS5 proxy connection failed"));
    }
    let address_len = match reply[3] {
        1 => 4,
        4 => 16,
        3 => {
            let mut len = [0u8; 1];
            stream
                .read_exact(&mut len)
                .await
                .map_err(|_| transport("SOCKS5 proxy connect failed"))?;
            usize::from(len[0])
        }
        _ => return Err(transport("SOCKS5 proxy connect failed")),
    };
    let mut ignored = vec![0u8; address_len + 2];
    stream
        .read_exact(&mut ignored)
        .await
        .map_err(|_| transport("SOCKS5 proxy connect failed"))?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use futures::{SinkExt, StreamExt};
    use std::{
        net::{Ipv4Addr, Ipv6Addr},
        sync::Arc,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        time::{Duration, timeout},
    };
    use tokio_rustls::{
        TlsAcceptor,
        rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer},
    };
    use tokio_tungstenite::tungstenite::Message;

    const CHILD: &str = "DESKDIVE_WS_PROXY_CHILD";
    const E2E_CHILD: &str = "DESKDIVE_WS_PROXY_E2E_CHILD";
    const E2E_PORT: &str = "DESKDIVE_WS_PROXY_E2E_PORT";

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    async fn read_head(socket: &mut TcpStream) -> String {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            socket.read_exact(&mut byte).await.unwrap();
            head.push(byte[0]);
        }
        String::from_utf8(head).unwrap()
    }

    async fn socks5_no_auth(socket: &mut TcpStream, expected: [u8; 4], host: &str, port: u16) {
        let mut greeting = [0u8; 2];
        socket.read_exact(&mut greeting).await.unwrap();
        assert_eq!(greeting, [5, 1]);
        let mut method = [0u8; 1];
        socket.read_exact(&mut method).await.unwrap();
        assert_eq!(method[0], 0);
        socket.write_all(&[5, 0]).await.unwrap();
        let mut request = [0u8; 4];
        socket.read_exact(&mut request).await.unwrap();
        assert_eq!(request, expected);
        let mut target_port = [0u8; 2];
        if expected[3] == 3 {
            let mut len = [0u8; 1];
            socket.read_exact(&mut len).await.unwrap();
            let mut name = vec![0u8; usize::from(len[0])];
            socket.read_exact(&mut name).await.unwrap();
            assert_eq!(name, host.as_bytes());
            socket.read_exact(&mut target_port).await.unwrap();
        } else {
            let len = if expected[3] == 4 { 16 } else { 4 };
            let mut address = vec![0u8; len];
            socket.read_exact(&mut address).await.unwrap();
            socket.read_exact(&mut target_port).await.unwrap();
        }
        assert_eq!(u16::from_be_bytes(target_port), port);
    }

    #[test]
    fn proxy_selection_matches_scheme_and_no_proxy() {
        let matcher = Matcher::builder()
            .all("socks5h://127.0.0.1:1080")
            .no("example.invalid")
            .build();
        assert!(intercept_with(&url("wss://example.invalid/v1"), &matcher).is_none());
        assert_eq!(
            intercept_with(&url("wss://api.example/v1"), &matcher)
                .unwrap()
                .uri()
                .scheme_str(),
            Some("socks5h")
        );

        let matcher = Matcher::builder()
            .http("http://127.0.0.1:8080")
            .https("socks5h://127.0.0.1:1080")
            .build();
        let ws = intercept_with(&url("ws://api.example/v1"), &matcher).unwrap();
        assert_eq!(ws.uri().scheme_str(), Some("http"));
        let wss = intercept_with(&url("wss://api.example/v1"), &matcher).unwrap();
        assert_eq!(wss.uri().scheme_str(), Some("socks5h"));
    }

    #[test]
    fn proxy_routes_default_ports_from_one_scheme_table() {
        let cases = [
            ("http://127.0.0.1", ProxyScheme::Http, 80),
            ("socks5://127.0.0.1", ProxyScheme::Socks5, 1080),
            ("socks5h://127.0.0.1", ProxyScheme::Socks5h, 1080),
        ];
        let target = url("wss://api.example/v1");
        for (proxy_url, expected_scheme, expected_port) in cases {
            let matcher = Matcher::builder().https(proxy_url).build();
            let proxy = intercept_with(&target, &matcher).unwrap();
            let (scheme, host, port) = proxy_route(&proxy).unwrap();
            assert_eq!(scheme, expected_scheme);
            assert_eq!(host, "127.0.0.1");
            assert_eq!(port, expected_port);
        }

        let matcher = Matcher::builder().https("https://127.0.0.1").build();
        let proxy = intercept_with(&target, &matcher).unwrap();
        assert!(proxy_route(&proxy).is_err());
    }

    #[tokio::test]
    async fn environment_proxy_drives_connect_websocket_entry_point() {
        if std::env::var_os(CHILD).is_some() {
            let target = url("wss://api.example/v1");
            let mut stream = timeout(
                Duration::from_secs(5),
                crate::models::brain::transport::connect_websocket(&target),
            )
            .await
            .unwrap()
            .unwrap();
            stream.write_all(b"ping").await.unwrap();
            let mut reply = [0u8; 4];
            stream.read_exact(&mut reply).await.unwrap();
            assert_eq!(&reply, b"ping");
            return;
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_head(&mut socket).await;
            assert!(
                request.starts_with("CONNECT api.example:443 HTTP/1.1\r\n"),
                "{request}"
            );
            socket
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            let mut payload = [0u8; 4];
            socket.read_exact(&mut payload).await.unwrap();
            socket.write_all(&payload).await.unwrap();
        });

        let (_, module) = module_path!().split_once("::").unwrap();
        let test_name = format!("{module}::environment_proxy_drives_connect_websocket_entry_point");
        let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
        command
            .arg("--exact")
            .arg(&test_name)
            .arg("--nocapture")
            .env_remove("ALL_PROXY")
            .env_remove("all_proxy")
            .env_remove("HTTP_PROXY")
            .env_remove("http_proxy")
            .env_remove("HTTPS_PROXY")
            .env_remove("https_proxy")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .env_remove("REQUEST_METHOD")
            // Set after env_remove: Windows environment names are case-insensitive.
            .env(CHILD, "1")
            .env("ALL_PROXY", format!("http://127.0.0.1:{port}"));
        let output = timeout(Duration::from_secs(10), command.output())
            .await
            .expect("environment proxy child timed out")
            .unwrap();
        assert!(
            output.status.success(),
            "stdout={}\nstderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn websocket_http_proxy_tunnels_with_basic_auth() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                socket.read_exact(&mut byte).await.unwrap();
                head.push(byte[0]);
            }
            let request = String::from_utf8(head).unwrap();
            assert!(
                request.starts_with("CONNECT api.example:443 HTTP/1.1\r\n"),
                "{request}"
            );
            let expected = STANDARD.encode("alice:secret");
            assert!(
                request.contains(&format!("Proxy-Authorization: Basic {expected}\r\n")),
                "{request}"
            );
            socket
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            let mut payload = [0u8; 4];
            socket.read_exact(&mut payload).await.unwrap();
            socket.write_all(&payload).await.unwrap();
        });

        let matcher = Matcher::builder()
            .https(format!("http://alice:secret@127.0.0.1:{port}"))
            .build();
        let target = url("wss://api.example/v1");
        let proxy = intercept_with(&target, &matcher).unwrap();
        let mut stream = timeout(Duration::from_secs(3), connect(&target, &proxy))
            .await
            .unwrap()
            .unwrap();
        stream.write_all(b"ping").await.unwrap();
        let mut reply = [0u8; 4];
        stream.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"ping");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn websocket_socks5h_proxy_authenticates_and_tunnels_by_domain() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 2];
            socket.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting[0], 5);
            let mut methods = vec![0u8; usize::from(greeting[1])];
            socket.read_exact(&mut methods).await.unwrap();
            assert!(methods.contains(&2));
            socket.write_all(&[5, 2]).await.unwrap();

            let mut auth = [0u8; 2];
            socket.read_exact(&mut auth).await.unwrap();
            assert_eq!(auth[0], 1);
            let mut user = vec![0u8; usize::from(auth[1])];
            socket.read_exact(&mut user).await.unwrap();
            assert_eq!(user, b"alice");
            let mut password_len = [0u8; 1];
            socket.read_exact(&mut password_len).await.unwrap();
            let mut password = vec![0u8; usize::from(password_len[0])];
            socket.read_exact(&mut password).await.unwrap();
            assert_eq!(password, b"secret");
            socket.write_all(&[1, 0]).await.unwrap();

            let mut request = [0u8; 4];
            socket.read_exact(&mut request).await.unwrap();
            assert_eq!(request, [5, 1, 0, 3]);
            let mut len = [0u8; 1];
            socket.read_exact(&mut len).await.unwrap();
            let mut host = vec![0u8; usize::from(len[0])];
            socket.read_exact(&mut host).await.unwrap();
            assert_eq!(host, b"api.example");
            let mut target_port = [0u8; 2];
            socket.read_exact(&mut target_port).await.unwrap();
            assert_eq!(u16::from_be_bytes(target_port), 443);
            socket
                .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
                .await
                .unwrap();
            let mut payload = [0u8; 4];
            socket.read_exact(&mut payload).await.unwrap();
            socket.write_all(&payload).await.unwrap();
        });

        let matcher = Matcher::builder()
            .https(format!("socks5h://alice:secret@127.0.0.1:{port}"))
            .build();
        let target = url("wss://api.example/v1");
        let proxy = intercept_with(&target, &matcher).unwrap();
        let mut stream = timeout(Duration::from_secs(3), connect(&target, &proxy))
            .await
            .unwrap()
            .unwrap();
        stream.write_all(b"ping").await.unwrap();
        let mut reply = [0u8; 4];
        stream.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"ping");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn websocket_http_proxy_rejection_is_reported() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_head(&mut socket).await;
            assert!(
                request.starts_with("CONNECT api.example:443 HTTP/1.1\r\n"),
                "{request}"
            );
            socket
                .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n")
                .await
                .unwrap();
        });
        let matcher = Matcher::builder()
            .https(format!("http://127.0.0.1:{port}"))
            .build();
        let target = url("wss://api.example/v1");
        let proxy = intercept_with(&target, &matcher).unwrap();
        let error = timeout(Duration::from_secs(3), connect(&target, &proxy))
            .await
            .unwrap()
            .unwrap_err();
        assert!(error.to_string().contains("HTTP 407"), "{error}");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn websocket_socks5h_proxy_tunnels_without_auth() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            socks5_no_auth(&mut socket, [5, 1, 0, 3], "api.example", 443).await;
            socket
                .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
                .await
                .unwrap();
            let mut payload = [0u8; 4];
            socket.read_exact(&mut payload).await.unwrap();
            socket.write_all(&payload).await.unwrap();
        });
        let matcher = Matcher::builder()
            .https(format!("socks5h://127.0.0.1:{port}"))
            .build();
        let target = url("wss://api.example/v1");
        let proxy = intercept_with(&target, &matcher).unwrap();
        let mut stream = timeout(Duration::from_secs(3), connect(&target, &proxy))
            .await
            .unwrap()
            .unwrap();
        stream.write_all(b"ping").await.unwrap();
        let mut reply = [0u8; 4];
        stream.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"ping");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn websocket_socks5_local_dns_retries_resolved_addresses() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 2];
            first.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [5, 1]);
            let mut method = [0u8; 1];
            first.read_exact(&mut method).await.unwrap();
            assert_eq!(method[0], 0);
            first.write_all(&[5, 0]).await.unwrap();
            let mut request = [0u8; 4];
            first.read_exact(&mut request).await.unwrap();
            assert_eq!(request, [5, 1, 0, 1]);
            let mut address = [0u8; 4];
            first.read_exact(&mut address).await.unwrap();
            assert_eq!(address, [192, 0, 2, 10]);
            let mut target_port = [0u8; 2];
            first.read_exact(&mut target_port).await.unwrap();
            assert_eq!(u16::from_be_bytes(target_port), 443);
            first
                .write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();

            let (mut second, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 2];
            second.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [5, 1]);
            let mut method = [0u8; 1];
            second.read_exact(&mut method).await.unwrap();
            assert_eq!(method[0], 0);
            second.write_all(&[5, 0]).await.unwrap();
            let mut request = [0u8; 4];
            second.read_exact(&mut request).await.unwrap();
            assert_eq!(request, [5, 1, 0, 1]);
            let mut address = [0u8; 4];
            second.read_exact(&mut address).await.unwrap();
            assert_eq!(address, [198, 51, 100, 20]);
            let mut target_port = [0u8; 2];
            second.read_exact(&mut target_port).await.unwrap();
            assert_eq!(u16::from_be_bytes(target_port), 443);
            second
                .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
                .await
                .unwrap();
            let mut payload = [0u8; 4];
            second.read_exact(&mut payload).await.unwrap();
            second.write_all(&payload).await.unwrap();
        });

        let matcher = Matcher::builder()
            .https(format!("socks5://127.0.0.1:{port}"))
            .build();
        let target = url("wss://api.example/v1");
        let proxy = intercept_with(&target, &matcher).unwrap();
        let (scheme, proxy_host, proxy_port) = proxy_route(&proxy).unwrap();
        assert_eq!(scheme, ProxyScheme::Socks5);
        let addresses: Vec<std::net::SocketAddr> = vec![
            "192.0.2.10:443".parse().unwrap(),
            "198.51.100.20:443".parse().unwrap(),
        ];
        let mut stream = timeout(
            Duration::from_secs(3),
            socks5_connect_addresses(&target, &proxy, &proxy_host, proxy_port, addresses),
        )
        .await
        .unwrap()
        .unwrap();
        stream.write_all(b"ping").await.unwrap();
        let mut reply = [0u8; 4];
        stream.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"ping");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn unsupported_websocket_proxy_scheme_fails() {
        let matcher = Matcher::builder().https("https://127.0.0.1:443").build();
        let target = url("wss://api.example/v1");
        let proxy = intercept_with(&target, &matcher).unwrap();
        let error = connect(&target, &proxy).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Unsupported WebSocket proxy scheme")
        );
    }

    fn tls_acceptor() -> TlsAcceptor {
        let cert = include_bytes!("../../../../tests/fixtures/tls/localhost.der").as_slice();
        let key = PrivatePkcs8KeyDer::from(
            include_bytes!("../../../../tests/fixtures/tls/localhost-test-key.der").as_slice(),
        );
        #[allow(deprecated, reason = "The transport TLS build uses ring")]
        let provider = tokio_rustls::rustls::crypto::ring::default_provider();
        let config = ServerConfig::builder_with_provider(provider.into())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.into()], key.into())
            .unwrap();
        TlsAcceptor::from(Arc::new(config))
    }

    async fn wss_echo(listener: TcpListener) {
        let (socket, _) = listener.accept().await.unwrap();
        let tls = tls_acceptor().accept(socket).await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tls).await.unwrap();
        let message = ws.next().await.unwrap().unwrap();
        ws.send(message).await.unwrap();
        let _ = ws.close(None).await;
    }

    async fn connect_any(host: &str, port: u16) -> std::io::Result<TcpStream> {
        let mut last = None;
        for address in tokio::net::lookup_host((host, port)).await? {
            match TcpStream::connect(address).await {
                Ok(stream) => return Ok(stream),
                Err(error) => last = Some(error),
            }
        }
        Err(last.unwrap_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::AddrNotAvailable, "no resolved address")
        }))
    }

    async fn http_tunnel_proxy(listener: TcpListener, authority: String) {
        let (mut client, _) = listener.accept().await.unwrap();
        let request = read_head(&mut client).await;
        assert!(
            request.starts_with(&format!("CONNECT {authority} HTTP/1.1\r\n")),
            "{request}"
        );
        let port = authority.rsplit(':').next().unwrap().parse().unwrap();
        let mut upstream = connect_any("localhost", port).await.unwrap();
        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .unwrap();
        tokio::io::copy_bidirectional(&mut client, &mut upstream)
            .await
            .unwrap();
    }

    enum SocksTarget {
        Domain(&'static str),
        Address,
    }

    async fn socks5_tunnel_proxy(listener: TcpListener, target: SocksTarget) {
        loop {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 2];
            client.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [5, 1]);
            let mut method = [0u8; 1];
            client.read_exact(&mut method).await.unwrap();
            assert_eq!(method[0], 0);
            client.write_all(&[5, 0]).await.unwrap();

            let mut request = [0u8; 4];
            client.read_exact(&mut request).await.unwrap();
            assert_eq!(&request[..3], &[5, 1, 0]);
            let host = match request[3] {
                1 => {
                    let mut raw = [0u8; 4];
                    client.read_exact(&mut raw).await.unwrap();
                    Ipv4Addr::from(raw).to_string()
                }
                3 => {
                    let mut len = [0u8; 1];
                    client.read_exact(&mut len).await.unwrap();
                    let mut raw = vec![0u8; usize::from(len[0])];
                    client.read_exact(&mut raw).await.unwrap();
                    assert!(
                        matches!(target, SocksTarget::Domain(name) if raw == name.as_bytes()),
                        "unexpected domain {}",
                        String::from_utf8_lossy(&raw)
                    );
                    String::from_utf8(raw).unwrap()
                }
                4 => {
                    let mut raw = [0u8; 16];
                    client.read_exact(&mut raw).await.unwrap();
                    Ipv6Addr::from(raw).to_string()
                }
                other => panic!("unexpected SOCKS5 address type {other}"),
            };
            if matches!(target, SocksTarget::Address) {
                assert_ne!(request[3], 3, "local DNS mode must send a resolved address");
            }
            let mut raw_port = [0u8; 2];
            client.read_exact(&mut raw_port).await.unwrap();
            let port = u16::from_be_bytes(raw_port);
            match connect_any(&host, port).await {
                Ok(mut upstream) => {
                    client
                        .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
                        .await
                        .unwrap();
                    tokio::io::copy_bidirectional(&mut client, &mut upstream)
                        .await
                        .unwrap();
                    return;
                }
                Err(_) => {
                    client
                        .write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0])
                        .await
                        .unwrap();
                }
            }
        }
    }

    async fn e2e_child() {
        let port: u16 = std::env::var(E2E_PORT).unwrap().parse().unwrap();
        let endpoint = url(&format!("wss://localhost:{port}/"));
        let transport = crate::models::brain::transport::Transport::new(
            endpoint.as_str(),
            None,
            "authorization",
        )
        .unwrap();
        let mut ws = timeout(Duration::from_secs(5), transport.connect(""))
            .await
            .expect("TLS WebSocket connect timed out")
            .unwrap();
        ws.send(Message::text("hello through proxy")).await.unwrap();
        let reply = timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("TLS WebSocket echo timed out")
            .unwrap()
            .unwrap();
        assert_eq!(reply.into_text().unwrap().as_str(), "hello through proxy");
    }

    fn e2e_command() -> tokio::process::Command {
        let (_, module) = module_path!().split_once("::").unwrap();
        let test_name = format!("{module}::websocket_tls_end_to_end_through_proxies");
        let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
        command
            .arg("--exact")
            .arg(&test_name)
            .arg("--nocapture")
            .env(
                "SSL_CERT_FILE",
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/fixtures/tls/ca.pem.fixture"
                ),
            )
            .env_remove("SSL_CERT_DIR");
        for key in [
            "ALL_PROXY",
            "all_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "NO_PROXY",
            "no_proxy",
            "REQUEST_METHOD",
        ] {
            command.env_remove(key);
        }
        command
    }

    async fn run_e2e_case(case: &'static str) {
        let tls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tls_port = tls_listener.local_addr().unwrap().port();
        let tls = tokio::spawn(wss_echo(tls_listener));
        let mut command = e2e_command();
        command
            .env(E2E_CHILD, case)
            .env(E2E_PORT, tls_port.to_string());
        let mut proxy = None;
        let mut trap = None;
        match case {
            "http" => {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let port = listener.local_addr().unwrap().port();
                command.env("ALL_PROXY", format!("http://127.0.0.1:{port}"));
                proxy = Some(tokio::spawn(http_tunnel_proxy(
                    listener,
                    format!("localhost:{tls_port}"),
                )));
            }
            "socks5h" => {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let port = listener.local_addr().unwrap().port();
                command.env("HTTPS_PROXY", format!("socks5h://127.0.0.1:{port}"));
                proxy = Some(tokio::spawn(socks5_tunnel_proxy(
                    listener,
                    SocksTarget::Domain("localhost"),
                )));
            }
            "socks5" => {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let port = listener.local_addr().unwrap().port();
                command.env("https_proxy", format!("socks5://127.0.0.1:{port}"));
                proxy = Some(tokio::spawn(socks5_tunnel_proxy(
                    listener,
                    SocksTarget::Address,
                )));
            }
            "no_proxy" => {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let port = listener.local_addr().unwrap().port();
                command
                    .env("ALL_PROXY", format!("http://127.0.0.1:{port}"))
                    .env("NO_PROXY", "localhost");
                trap = Some(listener);
            }
            "direct" => {}
            _ => unreachable!(),
        }
        let output = timeout(Duration::from_secs(10), command.output())
            .await
            .expect("TLS WebSocket proxy child timed out")
            .unwrap();
        assert!(
            output.status.success(),
            "case {case}: stdout={}\nstderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        timeout(Duration::from_secs(5), tls).await.unwrap().unwrap();
        if let Some(task) = proxy {
            timeout(Duration::from_secs(5), task)
                .await
                .unwrap()
                .unwrap();
        }
        if let Some(listener) = trap {
            assert!(
                timeout(Duration::from_millis(300), listener.accept())
                    .await
                    .is_err(),
                "NO_PROXY endpoint should connect directly"
            );
        }
    }

    #[tokio::test]
    async fn websocket_http_proxy_rejects_malformed_response() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_head(&mut socket).await;
            socket
                .write_all(b"NOT-HTTP 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
        });
        let matcher = Matcher::builder()
            .https(format!("http://127.0.0.1:{port}"))
            .build();
        let target = url("wss://api.example/v1");
        let proxy = intercept_with(&target, &matcher).unwrap();
        let error = connect(&target, &proxy).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("WebSocket proxy handshake failed"),
            "{error}"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn websocket_http_proxy_rejects_oversized_response() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_head(&mut socket).await;
            let _ = socket.write_all(&vec![b'x'; MAX_PROXY_HEADERS + 64]).await;
        });
        let matcher = Matcher::builder()
            .https(format!("http://127.0.0.1:{port}"))
            .build();
        let target = url("wss://api.example/v1");
        let proxy = intercept_with(&target, &matcher).unwrap();
        let error = connect(&target, &proxy).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("WebSocket proxy response too large"),
            "{error}"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn websocket_socks5_proxy_auth_rejection_is_reported() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 2];
            socket.read_exact(&mut greeting).await.unwrap();
            let mut methods = vec![0u8; usize::from(greeting[1])];
            socket.read_exact(&mut methods).await.unwrap();
            assert_eq!(methods, [0, 2]);
            socket.write_all(&[5, 2]).await.unwrap();
            let mut auth = [0u8; 2];
            socket.read_exact(&mut auth).await.unwrap();
            assert_eq!(auth[0], 1);
            let mut user = vec![0u8; usize::from(auth[1])];
            socket.read_exact(&mut user).await.unwrap();
            assert_eq!(user, b"alice");
            let mut len = [0u8; 1];
            socket.read_exact(&mut len).await.unwrap();
            let mut password = vec![0u8; usize::from(len[0])];
            socket.read_exact(&mut password).await.unwrap();
            assert_eq!(password, b"secret");
            socket.write_all(&[1, 1]).await.unwrap();
        });
        let matcher = Matcher::builder()
            .https(format!("socks5h://alice:secret@127.0.0.1:{port}"))
            .build();
        let target = url("wss://api.example/v1");
        let proxy = intercept_with(&target, &matcher).unwrap();
        let error = connect(&target, &proxy).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("SOCKS5 proxy authentication failed"),
            "{error}"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn websocket_http_proxy_formats_ipv6_authority() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_head(&mut socket).await;
            assert!(
                request.starts_with("CONNECT [2001:db8::1]:8443 HTTP/1.1\r\n"),
                "{request}"
            );
            socket
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
        });
        let matcher = Matcher::builder()
            .https(format!("http://127.0.0.1:{port}"))
            .build();
        let target = url("wss://[2001:db8::1]:8443/v1");
        let proxy = intercept_with(&target, &matcher).unwrap();
        timeout(Duration::from_secs(3), connect(&target, &proxy))
            .await
            .unwrap()
            .unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn websocket_tls_end_to_end_through_proxies() {
        if let Ok(case) = std::env::var(E2E_CHILD) {
            assert!(!case.is_empty());
            e2e_child().await;
            return;
        }
        for case in ["http", "socks5h", "socks5", "no_proxy", "direct"] {
            run_e2e_case(case).await;
        }
    }
}
