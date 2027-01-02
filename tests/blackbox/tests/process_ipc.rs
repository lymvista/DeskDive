pub mod common;

use common::{ws_server::FakeWsServer, *};
#[cfg(unix)]
use std::io::Write;
use std::process::Stdio;
use std::sync::mpsc;
use std::time::Duration;

const ENDPOINT: &str = "control.sock";
const MCP: &[&str] = &["mcp", "--observation-json", "obs.json"];

#[cfg(unix)]
fn ipc(sb: &TempSandbox, cmd: &str) -> std::io::BufReader<std::os::unix::net::UnixStream> {
    let mut socket = std::os::unix::net::UnixStream::connect(sb.path(ENDPOINT)).unwrap();
    socket.set_read_timeout(Some(TIMEOUT)).unwrap();
    writeln!(socket, r#"{{"cmd":"{cmd}"}}"#).unwrap();
    std::io::BufReader::new(socket)
}

#[cfg(unix)]
fn read_ipc(socket: &mut impl std::io::BufRead) -> Json {
    let mut line = String::new();
    socket.read_line(&mut line).unwrap();
    json(&line)
}

#[cfg(unix)]
fn ping(sb: &TempSandbox) {
    let reply = read_ipc(&mut ipc(sb, "ping"));
    assert_eq!(reply["ok"], Json::Bool(true));
    assert_eq!(reply["message"].text(), "alive");
}

#[cfg(unix)]
#[test]
fn stop_broadcasts_and_sums_ready_receipts_even_if_the_first_peer_stalls() {
    let sb = TempSandbox::new("broadcast");
    let owner = McpClient::start(sb.with_ipc_socket(ENDPOINT).arg("mcp"));
    let mut peers = [(); 3].map(|_| {
        let mut p = ipc(&sb, "attach");
        assert_eq!(read_ipc(&mut p)["message"].text(), "attached");
        p
    });
    let mut caller = ipc(&sb, "stop");
    for (i, peer) in peers.iter_mut().enumerate() {
        assert_eq!(read_ipc(peer)["cmd"].text(), "stop");
        if i > 0 {
            writeln!(
                peer.get_mut(),
                r#"{{"ok":true,"message":"attached stopped","held_after":{i}}}"#
            )
            .unwrap();
        }
    }
    let stop_reply = read_ipc(&mut caller);
    assert_eq!(stop_reply["ok"], Json::Bool(false));
    assert_eq!(stop_reply["held_after"].uint(), 3);
    assert!(stop_reply["message"].text().contains("1 unresponsive"));
    owner.finish(false);
}

fn stop(sb: &TempSandbox) {
    let r = report(sb.with_ipc_socket(ENDPOINT).args(["--json", "stop"]), 0);
    assert_eq!(r["ok"], Json::Bool(true));
    assert_eq!(
        (r["message"].text(), r["held_after"].uint()),
        ("session stopped", 0)
    );
    assert!(r.get("ipc_connected").is_none());
}

#[test]
fn live_mcp_requires_a_lease_or_an_existing_owner_to_attach_to() {
    let sb = TempSandbox::new("lease");
    let attach = ["--session", "wayland", "mcp", "--attach-only"];
    let out = output(sb.with_ipc_socket(ENDPOINT).args(attach), 1);
    assert!(text(&out.stderr).contains("no active DeskDive owner to attach to"));
    let owner = McpClient::start(sb.with_ipc_socket(ENDPOINT).arg("mcp"));
    sb.write(
        "cfg.toml",
        &config("openai-compat", "http://127.0.0.1:9", "", "brain"),
    );
    for args in [
        &attach[..3],
        &["--session", "wayland", "agent", "must-not-spawn"],
        &[
            "--session",
            "wayland",
            "--config",
            "cfg.toml",
            "run",
            "--dev",
        ],
    ] {
        let out = output(sb.with_ipc_socket(ENDPOINT).args(args), 1);
        assert!(text(&out.stderr).contains("failed to acquire desktop control lease"));
    }
    assert!(!sb.path("XDG_STATE_HOME/deskdive/session_backend").exists());
    let attach = || McpClient::start(sb.with_ipc_socket(ENDPOINT).args(["mcp", "--attach-only"]));
    attach().finish(true);
    let peer = attach();
    stop(&sb);
    peer.finish(false);
    owner.finish(false);

    let owner = McpClient::start(sb.with_ipc_socket(ENDPOINT).arg("mcp"));
    let peer = attach();
    owner.finish(true);
    peer.finish(false);
}

#[test]
fn competing_listener_cannot_displace_owner_and_import_does_not_bind_by_default() {
    let sb = TempSandbox::new("ipc");
    let mut isolated = McpClient::start(sb.command().args(MCP));
    let absent = report(sb.command().args(["--json", "stop"]), 1);
    assert_eq!(absent["error"].text(), "no_active_owner");
    isolated.tools();
    isolated.finish(true);

    let primary = McpClient::start(sb.with_ipc_socket(ENDPOINT).args(MCP));
    #[cfg(unix)]
    ping(&sb);
    let mut secondary = McpClient::start(sb.with_ipc_socket(ENDPOINT).args(MCP));
    let refusal = report(sb.with_ipc_socket(ENDPOINT).args(["--json", "resume"]), 1);
    assert_eq!(refusal["ok"], Json::Bool(false));
    assert!(
        refusal["message"]
            .text()
            .contains("does not support local resume")
    );
    stop(&sb);
    primary.finish(false);
    assert_eq!(
        secondary.tool("session_status", "{}")["phase"].text(),
        "open"
    );
    secondary.tool("session_stop", "{}");
    secondary.finish(false);
}

fn stop_pending(
    sb: &TempSandbox,
    cfg: &str,
    mode: &str,
    ready: mpsc::Receiver<()>,
    release: mpsc::Sender<()>,
) {
    let mut cmd = sb.with_ipc_socket(ENDPOINT);
    let child = cmd
        .arg("--config")
        .arg(sb.write("test.toml", cfg))
        .args([
            "--json",
            mode,
            "--observation-json",
            "obs.json",
            "--task",
            "Wait",
        ])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    ready.recv_timeout(TIMEOUT).unwrap();
    #[cfg(unix)]
    ping(sb);
    stop(sb);
    assert!(wait_child_exit(child, Duration::from_secs(3)).success());
    release.send(()).unwrap();
}

#[test]
fn stop_ack_terminates_http_plan_and_duplex_run_before_model_response() {
    let sb = TempSandbox::new("active");
    let (tx, ready) = mpsc::channel();
    let (release, rx) = mpsc::channel();
    let http = FakeHttpServer::pending(tx, rx);
    stop_pending(
        &sb,
        &config("openai-compat", &http.url(), "", "brain"),
        "plan",
        ready,
        release,
    );
    let (tx, ready) = mpsc::channel();
    let (release, rx) = mpsc::channel();
    let ws = FakeWsServer::start(None, move |_, _, conn| {
        assert!(conn.text().contains("session.update"));
        conn.send(&[r#"{"type":"session.created"}"#]);
        tx.send(()).unwrap();
        rx.recv_timeout(TIMEOUT).unwrap();
    });
    stop_pending(
        &sb,
        &config("openai-realtime", &ws.url("/v1/realtime"), "", "duplex"),
        "run",
        ready,
        release,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn full_stdout_pipe_and_open_stdin_cannot_delay_ipc_shutdown() {
    use std::io::{BufRead, BufReader, ErrorKind, Read};
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    let sb = TempSandbox::new("stall");
    let mut c = sb.with_ipc_socket(ENDPOINT);
    let mut child = c
        .args(MCP)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    writeln!(
        input,
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{INIT}}}"#
    )
    .unwrap();
    let mut init = String::new();
    reader.read_line(&mut init).unwrap();
    assert_eq!(
        json(&init)["result"]["serverInfo"]["name"].text(),
        "deskdive"
    );
    writeln!(input, "{READY}").unwrap();
    for id in 2..66 {
        writeln!(
            input,
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/list"}}"#
        )
        .unwrap();
    }
    let mut prefix = [0; 4096];
    reader.read_exact(&mut prefix).unwrap();
    assert!(text(&prefix).contains("desktop_observe"));
    ping(&sb);

    // Open a separate nonblocking writer on the same pipe. Prove even one
    // more byte would block, then keep both child stdio pipes open through exit.
    const O_NONBLOCK: i32 = 0o4000;
    let mut probe = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(O_NONBLOCK)
        .open(format!("/proc/self/fd/{}", reader.get_ref().as_raw_fd()))
        .unwrap();
    let mut added = 0;
    for chunk in [&[0; 4096][..], &[0]] {
        loop {
            match probe.write(chunk) {
                Ok(0) => panic!("probe write made no progress"),
                Ok(n) => added += n,
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => panic!("{e}"),
            }
        }
    }
    drop(probe);
    stop(&sb);
    assert!(wait_child_exit(child, Duration::from_secs(2)).success());
    let mut pending = vec![];
    reader.read_to_end(&mut pending).unwrap();
    assert!(pending.len() > added, "expected unread MCP output");
    drop(input);
}

#[test]
fn agent_forwards_cli_arguments_and_unmodified_stdout() {
    let sb = TempSandbox::new("agent");
    let exe = sb.command().get_program().to_owned();
    let args = ["mcp", "--print-config"];
    let direct = output(sb.command().args(args), 0);
    let wrapped = output(sb.command().arg("agent").arg(exe).args(args), 0);
    assert_eq!(direct.stdout, wrapped.stdout);
}

#[cfg(unix)]
#[test]
fn agent_exports_attachment_forwards_raw_stdio_and_reaps_before_stop_ack() {
    use std::io::{BufRead, BufReader, Read};
    let sb = TempSandbox::new("agent-env");
    let cfg = sb.write(
        "cfg.toml",
        &config("openai-compat", "http://127.0.0.1:9", "", "brain"),
    );
    let mut cmd = sb.command();
    let exe = cmd.get_program().to_string_lossy().into_owned();
    let out = output(
        cmd.arg("--config")
            .arg(&cfg)
            .args(["agent", "/usr/bin/env"]),
        0,
    );
    let txt = str_out(&out.stdout);
    let vars: std::collections::BTreeMap<_, _> =
        txt.lines().map(|l| l.split_once('=').unwrap()).collect();
    assert_eq!(vars["DESKDIVE_MCP_ATTACH"], "1");
    assert_eq!(vars["DESKDIVE_MCP_COMMAND"], exe.as_str());
    assert_eq!(vars["DESKDIVE_MCP_ARGS"], "mcp --attach-only");
    assert_eq!(vars["DESKDIVE_CONFIG"], cfg.to_str().unwrap());
    let sock = sb.path("deskdive/control.sock");
    assert_eq!(vars["DESKDIVE_IPC_SOCKET"], sock.to_str().unwrap());
    let raw = b"{\"type\":\"vendor_transcript\",\"raw\":\"<tool_call>Stop</tool_call>\"}\n\0\xff";
    let mut c = sb.with_ipc_socket(ENDPOINT);
    let mut cat = c
        .args(["agent", "/bin/sh", "-c", "echo $$; exec /bin/cat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = cat.stdin.take().unwrap();
    let mut reader = BufReader::new(cat.stdout.take().unwrap());
    let mut pid = String::new();
    reader.read_line(&mut pid).unwrap();
    let pid = pid.trim();
    input.write_all(raw).unwrap();
    let mut echoed = vec![0; raw.len()];
    reader.read_exact(&mut echoed).unwrap();
    assert_eq!(echoed, raw);
    stop(&sb);
    let alive = std::process::Command::new("kill")
        .args(["-0", pid])
        .output()
        .unwrap();
    assert!(!alive.status.success(), "child {pid} still present");
    let _ = input.write_all(b"after stop");
    assert!(wait_child_exit(cat, TIMEOUT).success());
    assert_eq!(reader.read(&mut echoed).unwrap(), 0);
}

#[cfg(unix)]
#[test]
fn sigkill_stale_socket_recovers_without_displacing_live_owner() {
    use std::os::unix::fs::PermissionsExt;
    let sb = TempSandbox::new("sigkill-ipc");
    let mut cmd = sb.command();
    output(cmd.args(["--session", "wayland", "--json", "doctor"]), 0);
    let dir = sb.path("XDG_STATE_HOME/deskdive");
    let pref = dir.join("session_backend");
    for (path, mode) in [(&dir, 0o700), (&pref, 0o600)] {
        let got = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(got, mode);
    }
    let p1 = McpClient::start(sb.with_ipc_socket(ENDPOINT).arg("mcp"));
    let busy = output(sb.with_ipc_socket(ENDPOINT).arg("mcp"), 1);
    let err = text(&busy.stderr);
    assert!(err.contains("failed to acquire desktop control lease"));
    for _ in 0..10 {
        ping(&sb);
    }
    p1.kill();
    assert!(sb.path(ENDPOINT).exists());
    let mut p2 = McpClient::start(sb.with_ipc_socket(ENDPOINT).arg("mcp"));
    p2.tools();
    stop(&sb);
    p2.finish(false);
    let (reg, sym) = (sb.write("reg.sock", "keep"), sb.path("sym.sock"));
    std::os::unix::fs::symlink(&reg, &sym).unwrap();
    for bad in ["reg.sock", "sym.sock"] {
        let out = output(sb.with_ipc_socket(bad).arg("mcp"), 1);
        assert!(!out.status.success());
        assert_eq!(std::fs::read_to_string(&reg).unwrap(), "keep");
    }
}
