//! Linux Wayland backend (`ashpd 0.14.3` + `pipewire-sys 0.10.1` + `libspa-sys 0.10.1` + `evdev 0.13.2`):
//! - Combined `RemoteDesktop` + `Screencast` portal session.
//! - Direct `pipewire-sys`/`libspa-sys` video stream (compiles cleanly on Ubuntu 22.04 PipeWire `0.3.48`).
//! - Copies pixel buffer BEFORE calling `pw_stream_queue_buffer`; preserves missing `MetaHeader.pts`
//!   as `PositionSource::Unknown`.
//! - `evdev` physical takeover monitor (non-blocking `poll` across `/dev/input/event*`).
//! - Honest refusal (`InputOutcome::UnsupportedWayland`) for `foreground_pin` (`workflow`).

use crate::TakeoverMonitorStatus;
use crate::vision::{RawFrame, RawPixelFormat};
use ashpd::desktop::remote_desktop::{DeviceType, KeyState, RemoteDesktop};
use ashpd::desktop::screencast::{CursorMode, Screencast, SourceType};
use ashpd::desktop::{PersistMode, ResponseError, Session};
use deskdive_core::{
    Action, ActiveWindowInfo, CaptureRequest, CaptureTimestamp, HoldInputs, InputCommand,
    InputOutcome, MouseButton, NormalizedPoint, PositionSource, ReleaseOutcome, SessionClock,
    TakeoverDeadbandFilter, TakeoverEvent, TakeoverReceiver, TakeoverSender, TakeoverSource,
    Target, ViewportTransform,
};
use evdev::{
    AbsoluteAxisCode, BusType, Device as EvdevDevice, EventSummary, InputEvent, KeyCode,
    RelativeAxisCode, SynchronizationCode,
};
use libspa_sys as spa;
use pipewire_sys as pw;
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_void};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::mem::{size_of, zeroed};
use std::os::fd::IntoRawFd;
use std::os::unix::fs::{DirEntryExt, OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
enum WaylandOp {
    Move { x: f64, y: f64 },
    MoveBy { dx: f64, dy: f64 },
    Button { button: i32, pressed: bool },
    Scroll { steps: i32 },
    KeySym { keysym: i32, pressed: bool },
}

#[derive(Clone, Debug)]
enum WaylandCmd {
    Batch {
        ops: Vec<WaylandOp>,
        cancel_gen: u64,
        reply: std::sync::mpsc::SyncSender<Result<(), (bool, String)>>,
    },
    Release {
        reply: std::sync::mpsc::SyncSender<Option<String>>,
    },
    Shutdown,
}

struct PortalState {
    latest_frame: Arc<Mutex<Option<RawFrame>>>,
    cmd_tx: std::sync::mpsc::Sender<WaylandCmd>,
    caps: PortalCaps,
}

#[derive(Clone, Copy)]
struct PortalCaps {
    input_granted: bool,
    logical_size: Option<(u32, u32)>,
    /// Monitor stream served by Mutter, see [`mutter_move_ops`].
    mutter_monitor: bool,
}

type PortalInitResult = Result<PortalCaps, String>;

enum PortalConn {
    Ready(PortalState),
    Failed(String),
}

struct PortalStreamInfo {
    node_id: u32,
    caps: PortalCaps,
    fd: std::os::fd::OwnedFd,
    restore_token: Option<String>,
}

/// Combined Wayland ScreenCast + RemoteDesktop portal + PipeWire capture + evdev monitor.
pub struct WaylandBackend {
    portal: Mutex<Option<PortalConn>>,
    held_buttons: Arc<Mutex<HashSet<i32>>>,
    held_keysyms: Arc<Mutex<HashSet<i32>>>,
    batch_cancel_gen: Arc<AtomicU64>,
    synthetic_until_us: Arc<AtomicU64>,
    armed: Arc<AtomicBool>,
    disarm_gen: Arc<AtomicU64>,
    takeover_tx: TakeoverSender,
    stop: Arc<AtomicBool>,
    evdev_thread: Option<JoinHandle<()>>,
    evdev_status: Arc<Mutex<TakeoverMonitorStatus>>,
    clock: SessionClock,
}

impl WaylandBackend {
    pub fn new(clock: SessionClock) -> Self {
        let (takeover_tx, _) = TakeoverReceiver::channel(64);
        let synthetic_until_us = Arc::new(AtomicU64::new(0));
        let armed = Arc::new(AtomicBool::new(true));
        let disarm_gen = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let evdev_status = Arc::new(Mutex::new(TakeoverMonitorStatus::default()));
        let evdev_thread = spawn_evdev_monitor(
            clock.clone(),
            Arc::clone(&synthetic_until_us),
            Arc::clone(&armed),
            Arc::clone(&disarm_gen),
            takeover_tx.clone(),
            Arc::clone(&stop),
            Arc::clone(&evdev_status),
        );
        Self {
            portal: Mutex::new(None),
            held_buttons: Arc::new(Mutex::new(HashSet::new())),
            held_keysyms: Arc::new(Mutex::new(HashSet::new())),
            batch_cancel_gen: Arc::new(AtomicU64::new(0)),
            synthetic_until_us,
            armed,
            disarm_gen,
            takeover_tx,
            stop,
            evdev_thread,
            evdev_status,
            clock,
        }
    }

    pub fn takeover_monitor_status(&self) -> TakeoverMonitorStatus {
        if self.evdev_thread.is_none() {
            return TakeoverMonitorStatus::default();
        }
        self.evdev_status.lock().map(|s| *s).unwrap_or_default()
    }

    pub fn set_takeover_armed(&self, armed: bool) {
        self.armed.store(armed, Ordering::Release);
        if !armed {
            self.disarm_gen.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn ensure_portal_connected(&self) -> Result<(), String> {
        let mut guard = self
            .portal
            .lock()
            .map_err(|_| "Wayland portal state lock poisoned".to_string())?;
        if let Some(conn) = guard.as_ref() {
            return match conn {
                PortalConn::Ready(_) => Ok(()),
                PortalConn::Failed(err) => Err(err.clone()),
            };
        }

        let latest_frame = Arc::new(Mutex::new(None));
        // Zero-capacity rendezvous ensures the worker only persists tokens / starts PipeWire
        // if the caller actually received `Ok(...)` before timing out.
        let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<PortalInitResult>(0);
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<WaylandCmd>();
        let frame_sink = Arc::clone(&latest_frame);
        let clock = self.clock.clone();
        let synthetic_until_us = Arc::clone(&self.synthetic_until_us);
        let held_buttons = Arc::clone(&self.held_buttons);
        let held_keysyms = Arc::clone(&self.held_keysyms);
        let batch_cancel_gen = Arc::clone(&self.batch_cancel_gen);

        thread::Builder::new()
            .name("deskdive-wayland-portal".to_string())
            .spawn(move || {
                run_portal_worker(PortalWorkerCtx {
                    cmd_rx,
                    init_tx,
                    frame_sink,
                    clock,
                    synthetic_until_us,
                    held_buttons,
                    held_keysyms,
                    batch_cancel_gen,
                });
            })
            .map_err(|e| format!("spawn wayland portal thread: {e}"))?;

        let result = match init_rx.recv_timeout(Duration::from_secs(21)) {
            Ok(Ok(caps)) => {
                *guard = Some(PortalConn::Ready(PortalState {
                    latest_frame,
                    cmd_tx,
                    caps,
                }));
                return Ok(());
            }
            Ok(Err(err)) => err,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                "Wayland portal ScreenCast/RemoteDesktop session timed out after 20s waiting for portal consent prompt".to_string()
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                "Wayland portal worker exited before completing ScreenCast/RemoteDesktop session setup".to_string()
            }
        };
        drop(cmd_tx);
        drop(init_rx);
        *guard = Some(PortalConn::Failed(result.clone()));
        Err(result)
    }

    pub fn capture_raw(&self, req: &CaptureRequest) -> Result<RawFrame, String> {
        self.ensure_portal_connected()?;
        self.wait_for_frame(req.min_acquired_at_us, RawFrame::clone)
    }

    fn wait_for_frame<T>(
        &self,
        min_acquired_at_us: Option<u64>,
        read: impl Fn(&RawFrame) -> T,
    ) -> Result<T, String> {
        let latest_arc = {
            let guard = self
                .portal
                .lock()
                .map_err(|_| "Wayland portal state lock poisoned".to_string())?;
            let Some(PortalConn::Ready(st)) = guard.as_ref() else {
                return Err("Wayland portal not initialized".to_string());
            };
            Arc::clone(&st.latest_frame)
        };

        let deadline = Instant::now() + Duration::from_millis(2500);
        loop {
            if let Ok(guard) = latest_arc.lock()
                && let Some(frame) = guard.as_ref()
            {
                let fresh =
                    min_acquired_at_us.is_none_or(|min_us| frame.acquired.mono_us >= min_us);
                if fresh {
                    return Ok(read(frame));
                }
            }
            if Instant::now() >= deadline {
                return Err("timed out waiting for PipeWire frame from Wayland portal".to_string());
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn inject(&self, cmd: InputCommand) -> InputOutcome {
        if cmd.foreground_pin {
            return InputOutcome::UnsupportedWayland {
                reason: "native Wayland cannot guarantee foreground window pinning for workflow"
                    .to_string(),
            };
        }

        if let Err(reason) = self.ensure_portal_connected() {
            return InputOutcome::UnsupportedWayland { reason };
        }

        let (cmd_tx, frame_dims, caps) = {
            let guard = match self.portal.lock() {
                Ok(g) => g,
                Err(_) => {
                    return InputOutcome::Rejected {
                        reason: "Wayland portal state poisoned".to_string(),
                    };
                }
            };
            let Some(PortalConn::Ready(st)) = guard.as_ref() else {
                return InputOutcome::Rejected {
                    reason: "Wayland portal unavailable".to_string(),
                };
            };
            if !st.caps.input_granted {
                return InputOutcome::UnsupportedWayland {
                    reason: "Wayland portal session is capture-only: pointer and keyboard access were not granted in the consent dialog (or RemoteDesktop portal is unavailable)"
                        .to_string(),
                };
            }
            let dims = st
                .latest_frame
                .lock()
                .ok()
                .and_then(|f| f.as_ref().map(|r| (r.width, r.height)))
                .unwrap_or((1920, 1080));
            (st.cmd_tx.clone(), dims, st.caps)
        };

        let vt = match caps.logical_size {
            Some((lw, lh)) => ViewportTransform {
                monitor_id: "wayland-portal".to_string(),
                virtual_x: 0,
                virtual_y: 0,
                width: lw,
                height: lh,
                scale_factor: 1.0,
            },
            None => cmd.transform.unwrap_or_else(|| ViewportTransform {
                monitor_id: "wayland-portal".to_string(),
                virtual_x: 0,
                virtual_y: 0,
                width: frame_dims.0,
                height: frame_dims.1,
                scale_factor: 1.0,
            }),
        };

        let project_stream_xy = |pt: NormalizedPoint| -> (f64, f64) {
            let (lx, ly) = vt.project_logical_point(pt);
            (lx - f64::from(vt.virtual_x), ly - f64::from(vt.virtual_y))
        };

        let to_stream_xy = |target: &Target| -> Result<(f64, f64), InputOutcome> {
            match target {
                Target::Point(pt) => Ok(project_stream_xy(*pt)),
                Target::Query(_) | Target::Node(_) => Err(InputOutcome::Rejected {
                    reason: "Wayland backend requires resolved normalized point coordinates"
                        .to_string(),
                }),
            }
        };

        let mut ops: Vec<WaylandOp> = Vec::new();
        match &cmd.action {
            Action::Move { target } => {
                let (x, y) = match to_stream_xy(target) {
                    Ok(v) => v,
                    Err(e) => return e,
                };
                ops.push(WaylandOp::Move { x, y });
            }
            Action::Click {
                target,
                button,
                count,
            } => {
                let (x, y) = match to_stream_xy(target) {
                    Ok(v) => v,
                    Err(e) => return e,
                };
                let btn = evdev_button(*button);
                ops.push(WaylandOp::Move { x, y });
                for _ in 0..(*count).max(1) {
                    ops.push(WaylandOp::Button {
                        button: btn,
                        pressed: true,
                    });
                    ops.push(WaylandOp::Button {
                        button: btn,
                        pressed: false,
                    });
                }
            }
            Action::Drag { from, to } => {
                let (x0, y0) = match to_stream_xy(from) {
                    Ok(v) => v,
                    Err(e) => return e,
                };
                let (x1, y1) = match to_stream_xy(to) {
                    Ok(v) => v,
                    Err(e) => return e,
                };
                let btn = evdev_button(MouseButton::Left);
                ops.extend([
                    WaylandOp::Move { x: x0, y: y0 },
                    WaylandOp::Button {
                        button: btn,
                        pressed: true,
                    },
                    WaylandOp::Move { x: x1, y: y1 },
                    WaylandOp::Button {
                        button: btn,
                        pressed: false,
                    },
                ]);
            }
            Action::Scroll { target, delta } => {
                let (x, y) = match to_stream_xy(target) {
                    Ok(v) => v,
                    Err(e) => return e,
                };
                ops.push(WaylandOp::Move { x, y });
                ops.push(WaylandOp::Scroll { steps: *delta });
            }
            Action::Key { chord } => {
                let syms: Vec<i32> = chord.iter().filter_map(|k| key_name_to_xkb(k)).collect();
                if syms.is_empty() {
                    return InputOutcome::Rejected {
                        reason: format!("unmapped Wayland key chord: {chord:?}"),
                    };
                }
                for &sym in &syms {
                    ops.push(WaylandOp::KeySym {
                        keysym: sym,
                        pressed: true,
                    });
                }
                for &sym in syms.iter().rev() {
                    ops.push(WaylandOp::KeySym {
                        keysym: sym,
                        pressed: false,
                    });
                }
            }
            Action::Text { value } => {
                for ch in value.chars() {
                    let sym = char_to_xkb(ch);
                    ops.push(WaylandOp::KeySym {
                        keysym: sym,
                        pressed: true,
                    });
                    ops.push(WaylandOp::KeySym {
                        keysym: sym,
                        pressed: false,
                    });
                }
            }
            Action::Hold { inputs, .. } => match inputs {
                HoldInputs::Keys { keys, modifier } => {
                    let syms: Vec<i32> = modifier
                        .iter()
                        .chain(keys.iter())
                        .filter_map(|n| key_name_to_xkb(n))
                        .collect();
                    if syms.is_empty() {
                        return InputOutcome::Rejected {
                            reason: "unmapped Wayland hold keys".to_string(),
                        };
                    }
                    for sym in syms {
                        ops.push(WaylandOp::KeySym {
                            keysym: sym,
                            pressed: true,
                        });
                    }
                }
                HoldInputs::Button { button, anchor } => {
                    let (x, y) = project_stream_xy(*anchor);
                    let btn = evdev_button(*button);
                    ops.push(WaylandOp::Move { x, y });
                    ops.push(WaylandOp::Button {
                        button: btn,
                        pressed: true,
                    });
                }
            },
            Action::Release | Action::ReleaseAll => {
                let rel = if matches!(cmd.action, Action::Release) {
                    self.release_owned_holds()
                } else {
                    self.emergency_release()
                };
                return rel.into_input_outcome();
            }
            Action::Wait { duration } => {
                thread::sleep(*duration);
                return InputOutcome::Applied {
                    partial_count: None,
                };
            }
            Action::Inspect { .. } | Action::Annotate { .. } => {
                return InputOutcome::Applied {
                    partial_count: None,
                };
            }
        }

        if caps.mutter_monitor
            && let Some(logical_size) = caps.logical_size
            && ops.iter().any(|op| matches!(op, WaylandOp::Move { .. }))
        {
            let scale = match self.wait_for_frame(None, |f| f.transform.scale_factor) {
                Ok(scale) => scale,
                Err(reason) => return InputOutcome::Rejected { reason },
            };
            ops = ops
                .into_iter()
                .flat_map(|op| match op {
                    WaylandOp::Move { x, y } => mutter_move_ops(x, y, scale, logical_size),
                    op => vec![op],
                })
                .collect();
        }

        let op_count = ops.len();
        let cancel_gen = self.batch_cancel_gen.load(Ordering::Acquire);
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        if let Err(e) = cmd_tx.send(WaylandCmd::Batch {
            ops,
            cancel_gen,
            reply: reply_tx,
        }) {
            return InputOutcome::Rejected {
                reason: format!("Wayland portal send failed: {e}"),
            };
        }
        let timeout = Duration::from_millis(2_000 + (op_count as u64).min(500) * 20);
        match reply_rx.recv_timeout(timeout) {
            Ok(Ok(())) => InputOutcome::Applied {
                partial_count: None,
            },
            Ok(Err((true, reason))) => InputOutcome::Uncertain { reason },
            Ok(Err((false, reason))) => InputOutcome::Rejected { reason },
            Err(e) => {
                self.batch_cancel_gen.fetch_add(1, Ordering::AcqRel);
                InputOutcome::Uncertain {
                    reason: format!("Wayland portal inject wait failed: {e}"),
                }
            }
        }
    }

    pub fn release_owned_holds(&self) -> ReleaseOutcome {
        self.emergency_release()
    }

    pub fn emergency_release(&self) -> ReleaseOutcome {
        let started = Instant::now();
        // Preempt any running input batch (Click/Text/Drag/Key) before releasing held items.
        self.batch_cancel_gen.fetch_add(1, Ordering::AcqRel);

        let cmd_tx = self.portal.lock().ok().and_then(|g| match g.as_ref() {
            Some(PortalConn::Ready(s)) => Some(s.cmd_tx.clone()),
            _ => None,
        });
        let held_now = || {
            self.held_buttons.lock().map_or(0, |g| g.len() as u32)
                + self.held_keysyms.lock().map_or(0, |g| g.len() as u32)
        };
        let (held_after, error) = match cmd_tx {
            Some(tx) => {
                let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
                if let Err(e) = tx.send(WaylandCmd::Release { reply: reply_tx }) {
                    (
                        held_now().max(1),
                        Some(format!("Wayland release send failed: {e}")),
                    )
                } else {
                    match reply_rx.recv_timeout(Duration::from_millis(80)) {
                        Ok(err) => (held_now(), err),
                        Err(e) => (
                            held_now().max(1),
                            Some(format!("Wayland release wait failed: {e}")),
                        ),
                    }
                }
            }
            None => {
                let h = held_now();
                let err = (h > 0)
                    .then(|| "Wayland portal unavailable during emergency release".to_string());
                (h, err)
            }
        };

        ReleaseOutcome {
            held_after,
            elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            error,
        }
    }

    pub fn subscribe_takeover(&self) -> TakeoverReceiver {
        self.takeover_tx.subscribe()
    }
}

impl Drop for WaylandBackend {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(mut guard) = self.portal.lock()
            && let Some(PortalConn::Ready(st)) = guard.take()
        {
            let _ = st.cmd_tx.send(WaylandCmd::Shutdown);
        }
        if let Some(h) = self.evdev_thread.take() {
            let _ = h.join();
        }
    }
}

enum ActivePortalSession {
    Combined {
        rd: RemoteDesktop,
        session: Session<RemoteDesktop>,
    },
    ScreencastOnly {
        session: Session<Screencast>,
    },
}

async fn close_bounded<T: ashpd::desktop::screencast::IsScreencastSession>(session: &Session<T>) {
    let _ = tokio::time::timeout(Duration::from_millis(500), session.close()).await;
}

impl ActivePortalSession {
    async fn close(&self) {
        match self {
            Self::Combined { session, .. } => close_bounded(session).await,
            Self::ScreencastOnly { session } => close_bounded(session).await,
        }
    }
}

fn restore_token_path() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_STATE_HOME")
        && !xdg.is_empty()
    {
        let base = PathBuf::from(xdg);
        if base.is_absolute() {
            return Some(base.join("deskdive").join("wayland-restore-token"));
        }
    }
    let home = std::env::var_os("HOME")?;
    if home.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("deskdive")
            .join("wayland-restore-token"),
    )
}

fn load_restore_token() -> Option<String> {
    let path = restore_token_path()?;
    let contents = fs::read_to_string(path).ok()?;
    let trimmed = contents.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn save_restore_token(token: &str) {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return;
    }
    let Some(path) = restore_token_path() else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let tmp_path = parent.join(format!("wayland-restore-token.tmp.{}", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp_path)?;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
        file.write_all(trimmed.as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp_path, &path)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
}

fn clear_restore_token() {
    if let Some(path) = restore_token_path() {
        let _ = fs::remove_file(path);
    }
}

enum PortalStartError {
    InterfaceUnavailable(String),
    UserCancelled(String),
    Other(String),
}

impl PortalStartError {
    fn into_message(self) -> String {
        match self {
            Self::InterfaceUnavailable(msg) | Self::UserCancelled(msg) | Self::Other(msg) => msg,
        }
    }
}

fn is_portal_interface_unavailable(err: &ashpd::Error) -> bool {
    match err {
        ashpd::Error::PortalNotFound(_)
        | ashpd::Error::RequiresVersion(_, _)
        | ashpd::Error::Portal(ashpd::PortalError::NotFound(_)) => true,
        ashpd::Error::Portal(ashpd::PortalError::ZBus(zbus_err)) | ashpd::Error::Zbus(zbus_err) => {
            let msg = zbus_err.to_string();
            msg.contains("UnknownInterface")
                || msg.contains("UnknownMethod")
                || msg.contains("UnknownObject")
                || msg.contains("ServiceUnknown")
                || msg.contains("No such interface")
        }
        _ => false,
    }
}

fn is_portal_user_cancelled(err: &ashpd::Error) -> bool {
    matches!(
        err,
        ashpd::Error::Response(ResponseError::Cancelled)
            | ashpd::Error::Portal(
                ashpd::PortalError::Cancelled(_)
                    | ashpd::PortalError::NotAllowed(_)
                    | ashpd::PortalError::WindowDestroyed(_)
            )
    )
}

fn classify_portal_error(
    context: &str,
    err: ashpd::Error,
    allow_unavailable: bool,
) -> PortalStartError {
    let msg = format!("{context}: {err}");
    if allow_unavailable && is_portal_interface_unavailable(&err) {
        PortalStartError::InterfaceUnavailable(msg)
    } else if is_portal_user_cancelled(&err) {
        PortalStartError::UserCancelled(msg)
    } else {
        PortalStartError::Other(msg)
    }
}

/// Converts a logical position into what Mutter needs to land there.
///
/// The portal spec defines absolute positions in the stream's logical size, but Mutter divides
/// them by the monitor scale, so it needs stream pixels. xdg-desktop-portal in turn rejects
/// anything outside the logical size, so targets past that limit finish with a relative move,
/// which Mutter applies in logical units.
fn mutter_move_ops(x: f64, y: f64, scale: f64, (lw, lh): (u32, u32)) -> Vec<WaylandOp> {
    if !scale.is_finite() || scale <= 1.0 || lw == 0 || lh == 0 {
        return vec![WaylandOp::Move { x, y }];
    }
    let (px, py) = (x * scale, y * scale);
    let max_x = f64::from(lw.saturating_sub(1));
    let max_y = f64::from(lh.saturating_sub(1));
    let ax = px.clamp(0.0, max_x);
    let ay = py.clamp(0.0, max_y);
    let mut ops = vec![WaylandOp::Move { x: ax, y: ay }];
    if px > max_x || py > max_y {
        ops.push(WaylandOp::MoveBy {
            dx: (px - ax) / scale,
            dy: (py - ay) / scale,
        });
    }
    ops
}

async fn is_mutter(sc: &Screencast, deadline: tokio::time::Instant) -> bool {
    let call = sc.connection().call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "NameHasOwner",
        &"org.gnome.Mutter.RemoteDesktop",
    );
    tokio::time::timeout_at(deadline, call)
        .await
        .ok()
        .and_then(Result::ok)
        .is_some_and(|reply| reply.body().deserialize::<bool>().unwrap_or(false))
}

async fn open_portal_stream<T: ashpd::desktop::screencast::IsScreencastSession>(
    sc: &Screencast,
    session: &Session<T>,
    input_granted: bool,
    streams: &[ashpd::desktop::screencast::Stream],
    restore_token: Option<&str>,
    deadline: tokio::time::Instant,
) -> Result<PortalStreamInfo, PortalStartError> {
    let Some(stream) = streams.first() else {
        close_bounded(session).await;
        return Err(PortalStartError::Other(
            "portal returned no PipeWire streams".to_string(),
        ));
    };
    let node_id = stream.pipe_wire_node_id();
    let caps = PortalCaps {
        input_granted,
        logical_size: stream
            .size()
            .and_then(|(w, h)| (w > 0 && h > 0).then_some((w as u32, h as u32))),
        mutter_monitor: stream.source_type() == Some(SourceType::MONITOR)
            && is_mutter(sc, deadline).await,
    };
    let fd = match await_until(
        deadline,
        sc.open_pipe_wire_remote(session, Default::default()),
        "open_pipe_wire_remote failed",
        false,
    )
    .await
    {
        Ok(fd) => fd,
        Err(e) => {
            close_bounded(session).await;
            return Err(e);
        }
    };
    Ok(PortalStreamInfo {
        node_id,
        caps,
        fd,
        restore_token: restore_token.map(str::to_string),
    })
}

async fn await_until<T>(
    deadline: tokio::time::Instant,
    fut: impl std::future::Future<Output = Result<T, ashpd::Error>>,
    context: &str,
    allow_unavailable: bool,
) -> Result<T, PortalStartError> {
    tokio::time::timeout_at(deadline, fut)
        .await
        .map_err(|_| PortalStartError::Other(format!("{context} timed out after 20s")))?
        .map_err(|e| classify_portal_error(context, e, allow_unavailable))
}

async fn close_and_err<T>(
    session: &Session<impl ashpd::desktop::screencast::IsScreencastSession>,
    err: PortalStartError,
    token_used: bool,
) -> Result<T, (PortalStartError, bool)> {
    close_bounded(session).await;
    Err((err, token_used))
}

async fn exec_wayland_op(
    rd: &RemoteDesktop,
    session: &Session<RemoteDesktop>,
    node_id: u32,
    op: WaylandOp,
    held_buttons: &Mutex<HashSet<i32>>,
    held_keysyms: &Mutex<HashSet<i32>>,
) -> Result<(), ashpd::Error> {
    match op {
        WaylandOp::Move { x, y } => {
            rd.notify_pointer_motion_absolute(session, node_id, x, y, Default::default())
                .await
        }
        WaylandOp::MoveBy { dx, dy } => {
            rd.notify_pointer_motion(session, dx, dy, Default::default())
                .await
        }
        WaylandOp::Button { button, pressed } => {
            if pressed && let Ok(mut g) = held_buttons.lock() {
                g.insert(button);
            }
            let res = rd
                .notify_pointer_button(session, button, key_state(pressed), Default::default())
                .await;
            if !pressed
                && res.is_ok()
                && let Ok(mut g) = held_buttons.lock()
            {
                g.remove(&button);
            }
            res
        }
        WaylandOp::Scroll { steps } => {
            rd.notify_pointer_axis_discrete(
                session,
                ashpd::desktop::remote_desktop::Axis::Vertical,
                steps,
                Default::default(),
            )
            .await
        }
        WaylandOp::KeySym { keysym, pressed } => {
            if pressed && let Ok(mut g) = held_keysyms.lock() {
                g.insert(keysym);
            }
            let res = rd
                .notify_keyboard_keysym(session, keysym, key_state(pressed), Default::default())
                .await;
            if !pressed
                && res.is_ok()
                && let Ok(mut g) = held_keysyms.lock()
            {
                g.remove(&keysym);
            }
            res
        }
    }
}

async fn try_start_portal(
    sc: &Screencast,
    combined: bool,
    saved_token: Option<&str>,
    deadline: tokio::time::Instant,
) -> Result<(ActivePortalSession, PortalStreamInfo), (PortalStartError, bool)> {
    let sc_opts = |persist: bool| {
        let opts = ashpd::desktop::screencast::SelectSourcesOptions::default()
            .set_cursor_mode(CursorMode::HIDDEN)
            .set_sources(SourceType::MONITOR | SourceType::WINDOW)
            .set_multiple(false);
        if persist {
            opts.set_persist_mode(PersistMode::ExplicitlyRevoked)
                .set_restore_token(saved_token)
        } else {
            opts
        }
    };
    if combined {
        let rd = await_until(
            deadline,
            RemoteDesktop::new(),
            "RemoteDesktop unavailable",
            true,
        )
        .await
        .map_err(|e| (e, false))?;
        let session = await_until(
            deadline,
            rd.create_session(Default::default()),
            "RemoteDesktop create_session",
            true,
        )
        .await
        .map_err(|e| (e, false))?;
        let sel_dev = await_until(
            deadline,
            async {
                rd.select_devices(
                    &session,
                    ashpd::desktop::remote_desktop::SelectDevicesOptions::default()
                        .set_devices(DeviceType::KEYBOARD | DeviceType::POINTER)
                        .set_persist_mode(PersistMode::ExplicitlyRevoked)
                        .set_restore_token(saved_token),
                )
                .await?
                .response()
            },
            "RemoteDesktop select_devices",
            true,
        )
        .await;
        if let Err(e) = sel_dev {
            return close_and_err(&session, e, true).await;
        }
        // Combined RemoteDesktop sessions manage persist_mode/restore_token on SelectDevices only.
        let sel_src = await_until(
            deadline,
            async {
                sc.select_sources(&session, sc_opts(false))
                    .await?
                    .response()
            },
            "portal select_sources",
            false,
        )
        .await;
        if let Err(e) = sel_src {
            return close_and_err(&session, e, true).await;
        }
        let selected = match await_until(
            deadline,
            async {
                rd.start(&session, None, Default::default())
                    .await?
                    .response()
            },
            "RemoteDesktop start",
            true,
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return close_and_err(&session, e, true).await,
        };
        let granted = selected.devices();
        let full_input = granted.contains(DeviceType::KEYBOARD | DeviceType::POINTER);
        if !full_input && saved_token.is_some() {
            // Token from an earlier capture-only consent: fail so the retry drops it and asks again.
            let e = PortalStartError::Other(
                "restored portal session lacks pointer or keyboard access".to_string(),
            );
            return close_and_err(&session, e, true).await;
        }
        let info = open_portal_stream(
            sc,
            &session,
            full_input,
            selected.streams(),
            // Persisting a partial consent would skip the dialog on every later launch.
            selected.restore_token().filter(|_| full_input),
            deadline,
        )
        .await
        .map_err(|e| (e, true))?;
        Ok((ActivePortalSession::Combined { rd, session }, info))
    } else {
        let session = await_until(
            deadline,
            sc.create_session(Default::default()),
            "ScreenCast create_session",
            false,
        )
        .await
        .map_err(|e| (e, false))?;
        let sel_src = await_until(
            deadline,
            async { sc.select_sources(&session, sc_opts(true)).await?.response() },
            "ScreenCast select_sources",
            false,
        )
        .await;
        if let Err(e) = sel_src {
            return close_and_err(&session, e, true).await;
        }
        let selected = match await_until(
            deadline,
            async {
                sc.start(&session, None, Default::default())
                    .await?
                    .response()
            },
            "ScreenCast start",
            false,
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return close_and_err(&session, e, true).await,
        };
        let info = open_portal_stream(
            sc,
            &session,
            false,
            selected.streams(),
            selected.restore_token(),
            deadline,
        )
        .await
        .map_err(|e| (e, true))?;
        Ok((ActivePortalSession::ScreencastOnly { session }, info))
    }
}

async fn start_portal_with_retry(
    sc: &Screencast,
    combined: bool,
    saved_token: &mut Option<String>,
    deadline: tokio::time::Instant,
) -> Result<(ActivePortalSession, PortalStreamInfo), PortalStartError> {
    match try_start_portal(sc, combined, saved_token.as_deref(), deadline).await {
        Err((PortalStartError::Other(_), true))
            if saved_token.is_some() && tokio::time::Instant::now() < deadline =>
        {
            clear_restore_token();
            *saved_token = None;
            try_start_portal(sc, combined, None, deadline)
                .await
                .map_err(|(e, _)| e)
        }
        Ok(ok) => Ok(ok),
        Err((e, _)) => Err(e),
    }
}

fn key_state(pressed: bool) -> KeyState {
    if pressed {
        KeyState::Pressed
    } else {
        KeyState::Released
    }
}

struct PortalWorkerCtx {
    cmd_rx: std::sync::mpsc::Receiver<WaylandCmd>,
    init_tx: std::sync::mpsc::SyncSender<PortalInitResult>,
    frame_sink: Arc<Mutex<Option<RawFrame>>>,
    clock: SessionClock,
    synthetic_until_us: Arc<AtomicU64>,
    held_buttons: Arc<Mutex<HashSet<i32>>>,
    held_keysyms: Arc<Mutex<HashSet<i32>>>,
    batch_cancel_gen: Arc<AtomicU64>,
}

fn run_portal_worker(ctx: PortalWorkerCtx) {
    let PortalWorkerCtx {
        cmd_rx,
        init_tx,
        frame_sink,
        clock,
        synthetic_until_us,
        held_buttons,
        held_keysyms,
        batch_cancel_gen,
    } = ctx;
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        let _ = init_tx.send(Err("failed to create Wayland tokio runtime".to_string()));
        return;
    };

    rt.block_on(async move {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        let sc = match await_until(
            deadline,
            Screencast::new(),
            "ScreenCast portal unavailable",
            false,
        )
        .await
        {
            Ok(p) => p,
            Err(e) => {
                let _ = init_tx.send(Err(e.into_message()));
                return;
            }
        };

        let mut saved_token = load_restore_token();
        let started = match start_portal_with_retry(&sc, true, &mut saved_token, deadline).await {
            Ok(ok) => Ok(ok),
            Err(PortalStartError::InterfaceUnavailable(_)) => {
                start_portal_with_retry(&sc, false, &mut saved_token, deadline).await
            }
            Err(e) => Err(e),
        };
        let (portal_session, stream_info) = match started {
            Ok(ok) => ok,
            Err(e) => {
                let _ = init_tx.send(Err(e.into_message()));
                return;
            }
        };

        let PortalStreamInfo {
            node_id,
            caps,
            fd,
            restore_token,
        } = stream_info;

        if init_tx.send(Ok(caps)).is_err() {
            portal_session.close().await;
            return;
        }
        if let Some(token) = restore_token {
            save_restore_token(&token);
        }

        let pw_stop = Arc::new(AtomicBool::new(false));
        let pw_stop_bg = Arc::clone(&pw_stop);
        let pw_clock = clock.clone();
        let _pw_thread = thread::Builder::new()
            .name("deskdive-pw-video".to_string())
            .spawn(move || {
                run_pipewire_video_loop(
                    node_id,
                    fd.into_raw_fd(),
                    caps.logical_size,
                    frame_sink,
                    pw_clock,
                    pw_stop_bg,
                );
            });

        let refresh_synthetic = || {
            synthetic_until_us.store(clock.now_us().saturating_add(45_000), Ordering::Release);
        };

        while let Ok(cmd) = cmd_rx.recv() {
            match cmd {
                WaylandCmd::Shutdown => break,
                WaylandCmd::Batch {
                    ops,
                    cancel_gen,
                    reply,
                } => {
                    let res = match &portal_session {
                        ActivePortalSession::Combined { rd, session } => {
                            let mut err = None;
                            let mut attempted = false;
                            for op in ops {
                                if batch_cancel_gen.load(Ordering::Acquire) != cancel_gen {
                                    err = Some((
                                        attempted,
                                        "Wayland input batch interrupted".to_string(),
                                    ));
                                    break;
                                }
                                attempted = true;
                                refresh_synthetic();
                                if let Err(e) = exec_wayland_op(
                                    rd,
                                    session,
                                    node_id,
                                    op,
                                    &held_buttons,
                                    &held_keysyms,
                                )
                                .await
                                {
                                    err = Some((true, e.to_string()));
                                    break;
                                }
                                refresh_synthetic();
                            }
                            err.map_or(Ok(()), Err)
                        }
                        ActivePortalSession::ScreencastOnly { .. } => Err((
                            false,
                            "ScreenCast-only session has no RemoteDesktop input".to_string(),
                        )),
                    };
                    let _ = reply.send(res);
                }
                WaylandCmd::Release { reply } => {
                    let res = match &portal_session {
                        ActivePortalSession::Combined { rd, session } => {
                            let buttons: Vec<i32> = held_buttons
                                .lock()
                                .map(|g| g.iter().copied().collect())
                                .unwrap_or_default();
                            let keysyms: Vec<i32> = held_keysyms
                                .lock()
                                .map(|g| g.iter().copied().collect())
                                .unwrap_or_default();
                            let mut first_err = None;
                            let up_ops = buttons
                                .into_iter()
                                .map(|button| WaylandOp::Button {
                                    button,
                                    pressed: false,
                                })
                                .chain(keysyms.into_iter().map(|keysym| WaylandOp::KeySym {
                                    keysym,
                                    pressed: false,
                                }));
                            for op in up_ops {
                                refresh_synthetic();
                                if let Err(e) = exec_wayland_op(
                                    rd,
                                    session,
                                    node_id,
                                    op,
                                    &held_buttons,
                                    &held_keysyms,
                                )
                                .await
                                {
                                    first_err.get_or_insert_with(|| e.to_string());
                                }
                                refresh_synthetic();
                            }
                            first_err
                        }
                        ActivePortalSession::ScreencastOnly { .. } => {
                            Some("ScreenCast-only session cannot release input".to_string())
                        }
                    };
                    let _ = reply.send(res);
                }
            }
        }
        pw_stop.store(true, Ordering::Release);
        portal_session.close().await;
    });
}

struct PwStreamState {
    stream: *mut pw::pw_stream,
    main_loop: *mut pw::pw_main_loop,
    node_id: u32,
    width: u32,
    height: u32,
    logical_size: Option<(u32, u32)>,
    pixel_format: RawPixelFormat,
    frame_sink: Arc<Mutex<Option<RawFrame>>>,
    clock: SessionClock,
    stop: Arc<AtomicBool>,
}

unsafe fn unwrap_spa_prop_pod(pod: *const spa::spa_pod) -> *const spa::spa_pod {
    let mut n_vals = 0u32;
    let mut choice = 0u32;
    let child = unsafe { spa::spa_pod_get_values(pod, &mut n_vals, &mut choice) };
    if n_vals > 0 && !child.is_null() {
        child
    } else {
        pod
    }
}

unsafe extern "C" fn on_pw_param_changed(data: *mut c_void, id: u32, param: *const spa::spa_pod) {
    if data.is_null() || param.is_null() || id != spa::SPA_PARAM_Format {
        return;
    }
    let state = unsafe { &mut *(data as *mut PwStreamState) };
    if unsafe { !spa::spa_pod_is_object_type(param, spa::SPA_TYPE_OBJECT_Format) } {
        return;
    }
    let fmt_prop =
        unsafe { spa::spa_pod_find_prop(param, ptr::null(), spa::SPA_FORMAT_VIDEO_format) };
    if !fmt_prop.is_null() {
        let mut fmt_val = 0u32;
        if unsafe { spa::spa_pod_get_id(unwrap_spa_prop_pod(&(*fmt_prop).value), &mut fmt_val) }
            >= 0
        {
            state.pixel_format = match fmt_val {
                spa::SPA_VIDEO_FORMAT_RGBA | spa::SPA_VIDEO_FORMAT_RGBx => RawPixelFormat::Rgba8,
                _ => RawPixelFormat::Bgra8,
            };
        }
    }
    let size_prop =
        unsafe { spa::spa_pod_find_prop(param, ptr::null(), spa::SPA_FORMAT_VIDEO_size) };
    if !size_prop.is_null() {
        let mut rect = spa::spa_rectangle {
            width: 0,
            height: 0,
        };
        if unsafe {
            spa::spa_pod_get_rectangle(unwrap_spa_prop_pod(&(*size_prop).value), &mut rect)
        } >= 0
            && rect.width > 0
            && rect.height > 0
        {
            state.width = rect.width;
            state.height = rect.height;
        }
    }
}

unsafe extern "C" fn on_pw_process(data: *mut c_void) {
    if data.is_null() {
        return;
    }
    let state = unsafe { &mut *(data as *mut PwStreamState) };
    if state.stop.load(Ordering::Acquire) {
        unsafe { pw::pw_main_loop_quit(state.main_loop) };
        return;
    }

    let pw_buf = unsafe { pw::pw_stream_dequeue_buffer(state.stream) };
    if pw_buf.is_null() {
        return;
    }

    let spa_buf = unsafe { (*pw_buf).buffer };
    if !spa_buf.is_null() && unsafe { (*spa_buf).n_datas > 0 && !(*spa_buf).datas.is_null() } {
        let mut pts_source = PositionSource::Unknown;
        let mut mono_us = state.clock.now_us();

        // Inspect SPA_META_Header: preserve missing/zero pts honestly as PositionSource::Unknown.
        let n_metas = unsafe { (*spa_buf).n_metas };
        let metas = unsafe { (*spa_buf).metas };
        if !metas.is_null() {
            for i in 0..n_metas {
                let m = unsafe { &*metas.add(i as usize) };
                if m.type_ == spa::SPA_META_Header
                    && (m.size as usize) >= size_of::<spa::spa_meta_header>()
                    && !m.data.is_null()
                {
                    let hdr = unsafe { &*(m.data.cast::<spa::spa_meta_header>()) };
                    if hdr.pts > 0 {
                        pts_source = PositionSource::DeviceClock;
                        mono_us = (hdr.pts as u64) / 1000;
                    }
                    break;
                }
            }
        }

        let d0 = unsafe { &*(*spa_buf).datas };
        if !d0.data.is_null() && !d0.chunk.is_null() {
            let chunk = unsafe { &*d0.chunk };
            let offset = chunk.offset as usize;
            let size = chunk.size as usize;
            let stride = if chunk.stride > 0 {
                chunk.stride as usize
            } else {
                (state.width as usize).max(1) * 4
            };
            if size > 0
                && offset + size <= d0.maxsize as usize
                && state.width > 0
                && state.height > 0
            {
                // Copy pixel buffer BEFORE releasing/queuing the PipeWire buffer back!
                let slice =
                    unsafe { std::slice::from_raw_parts((d0.data as *const u8).add(offset), size) };
                let mut copied = slice.to_vec();
                for px in copied.as_chunks_mut::<4>().0 {
                    px[3] = 0xFF;
                }
                let raw = RawFrame {
                    width: state.width,
                    height: state.height,
                    stride_bytes: stride,
                    pixel_format: state.pixel_format,
                    data: copied,
                    acquired: CaptureTimestamp {
                        mono_us,
                        bracket_end_us: None,
                        source: pts_source,
                    },
                    transform: ViewportTransform {
                        monitor_id: format!("pipewire-{}", state.node_id),
                        virtual_x: 0,
                        virtual_y: 0,
                        width: state.width,
                        height: state.height,
                        scale_factor: state
                            .logical_size
                            .map(|(lw, _)| {
                                (f64::from(state.width) / f64::from(lw.max(1))).clamp(1.0, 4.0)
                            })
                            .unwrap_or(1.0),
                    },
                    active_window: Some(ActiveWindowInfo {
                        app_id: None,
                        title: None,
                        surface_id: Some("wayland".to_string()),
                        bounds: None,
                    }),
                };
                if let Ok(mut sink) = state.frame_sink.lock() {
                    *sink = Some(raw);
                }
            }
        }
    }

    unsafe { pw::pw_stream_queue_buffer(state.stream, pw_buf) };
}

fn run_pipewire_video_loop(
    node_id: u32,
    raw_fd: i32,
    logical_size: Option<(u32, u32)>,
    frame_sink: Arc<Mutex<Option<RawFrame>>>,
    clock: SessionClock,
    stop: Arc<AtomicBool>,
) {
    unsafe {
        pw::pw_init(ptr::null_mut(), ptr::null_mut());
        let main_loop = pw::pw_main_loop_new(ptr::null());
        if main_loop.is_null() {
            return;
        }
        let pw_loop = pw::pw_main_loop_get_loop(main_loop);
        let context = pw::pw_context_new(pw_loop, ptr::null_mut(), 0);
        if context.is_null() {
            pw::pw_main_loop_destroy(main_loop);
            return;
        }
        let core = pw::pw_context_connect_fd(context, raw_fd, ptr::null_mut(), 0);
        if core.is_null() {
            pw::pw_context_destroy(context);
            pw::pw_main_loop_destroy(main_loop);
            return;
        }

        let props = pw::pw_properties_new(
            c"media.type".as_ptr(),
            c"Video".as_ptr(),
            c"media.category".as_ptr(),
            c"Capture".as_ptr(),
            c"media.role".as_ptr(),
            c"Screen".as_ptr(),
            ptr::null::<std::ffi::c_char>(),
        );
        let stream_name = CString::new("deskdive-screencast").unwrap_or_default();
        let stream = pw::pw_stream_new(core, stream_name.as_ptr(), props);
        if stream.is_null() {
            pw::pw_core_disconnect(core);
            pw::pw_context_destroy(context);
            pw::pw_main_loop_destroy(main_loop);
            return;
        }

        let (init_w, init_h) = logical_size.unwrap_or((1280, 720));
        let mut state = Box::new(PwStreamState {
            stream,
            main_loop,
            node_id,
            width: init_w,
            height: init_h,
            logical_size,
            pixel_format: RawPixelFormat::Bgra8,
            frame_sink,
            clock,
            stop,
        });

        let mut events: pw::pw_stream_events = zeroed();
        events.version = pw::PW_VERSION_STREAM_EVENTS;
        events.param_changed = Some(on_pw_param_changed);
        events.process = Some(on_pw_process);

        let mut listener: spa::spa_hook = zeroed();
        pw::pw_stream_add_listener(
            stream,
            &mut listener,
            &events,
            (&mut *state as *mut PwStreamState).cast::<c_void>(),
        );

        let pod_bytes = build_enum_video_format_pod();
        let mut params = [pod_bytes.as_ptr().cast::<spa::spa_pod>()];
        let flags = pw::pw_stream_flags_PW_STREAM_FLAG_AUTOCONNECT
            | pw::pw_stream_flags_PW_STREAM_FLAG_MAP_BUFFERS;
        let rc = pw::pw_stream_connect(
            stream,
            spa::SPA_DIRECTION_INPUT,
            node_id,
            flags,
            params.as_mut_ptr(),
            1,
        );
        if rc >= 0 {
            pw::pw_main_loop_run(main_loop);
        }

        let _ = CStr::from_bytes_with_nul(c"deskdive".to_bytes_with_nul());
        pw::pw_stream_destroy(stream);
        pw::pw_core_disconnect(core);
        pw::pw_context_destroy(context);
        pw::pw_main_loop_destroy(main_loop);
    }
}

/// Builds a valid aligned `SPA_TYPE_OBJECT_Format` (`EnumFormat`) POD for raw video formats
/// (`BGRx`, `BGRA`, `RGBx`, `RGBA`) without relying on `libspa-rs` 0.3.50+ structs.
fn build_enum_video_format_pod() -> Vec<u8> {
    let mut props = Vec::<u8>::new();

    // Property 1: mediaType = video (Id)
    push_prop_id(
        &mut props,
        spa::SPA_FORMAT_mediaType,
        spa::SPA_MEDIA_TYPE_video,
    );
    // Property 2: mediaSubtype = raw (Id)
    push_prop_id(
        &mut props,
        spa::SPA_FORMAT_mediaSubtype,
        spa::SPA_MEDIA_SUBTYPE_raw,
    );
    // Property 3: video format choice Enum [BGRx, BGRx, BGRA, RGBx, RGBA]
    push_prop_choice_enum_ids(
        &mut props,
        spa::SPA_FORMAT_VIDEO_format,
        &[
            spa::SPA_VIDEO_FORMAT_BGRx,
            spa::SPA_VIDEO_FORMAT_BGRx,
            spa::SPA_VIDEO_FORMAT_BGRA,
            spa::SPA_VIDEO_FORMAT_RGBx,
            spa::SPA_VIDEO_FORMAT_RGBA,
        ],
    );

    let obj_body_size = 8 + props.len();
    let mut out = Vec::with_capacity(8 + obj_body_size);
    out.extend_from_slice(&(obj_body_size as u32).to_ne_bytes());
    out.extend_from_slice(&spa::SPA_TYPE_Object.to_ne_bytes());
    out.extend_from_slice(&spa::SPA_TYPE_OBJECT_Format.to_ne_bytes());
    out.extend_from_slice(&spa::SPA_PARAM_EnumFormat.to_ne_bytes());
    out.extend_from_slice(&props);
    out
}

fn push_prop_id(buf: &mut Vec<u8>, key: u32, id_val: u32) {
    buf.extend_from_slice(&key.to_ne_bytes());
    buf.extend_from_slice(&0u32.to_ne_bytes()); // flags
    buf.extend_from_slice(&4u32.to_ne_bytes()); // pod.size
    buf.extend_from_slice(&spa::SPA_TYPE_Id.to_ne_bytes());
    buf.extend_from_slice(&id_val.to_ne_bytes());
    buf.extend_from_slice(&0u32.to_ne_bytes()); // 8-byte pad
}

fn push_prop_choice_enum_ids(buf: &mut Vec<u8>, key: u32, ids: &[u32]) {
    let choice_body_size = 16 + ids.len() * 4;
    buf.extend_from_slice(&key.to_ne_bytes());
    buf.extend_from_slice(&0u32.to_ne_bytes()); // prop flags
    buf.extend_from_slice(&(choice_body_size as u32).to_ne_bytes());
    buf.extend_from_slice(&spa::SPA_TYPE_Choice.to_ne_bytes());
    buf.extend_from_slice(&spa::SPA_CHOICE_Enum.to_ne_bytes());
    buf.extend_from_slice(&0u32.to_ne_bytes()); // choice flags
    buf.extend_from_slice(&4u32.to_ne_bytes()); // child pod size
    buf.extend_from_slice(&spa::SPA_TYPE_Id.to_ne_bytes());
    for &id in ids {
        buf.extend_from_slice(&id.to_ne_bytes());
    }
    while buf.len() % 8 != 0 {
        buf.push(0);
    }
}

struct EvdevMonitorState {
    filter: TakeoverDeadbandFilter,
    pending_x: Option<i32>,
    pending_y: Option<i32>,
    abs_updated: bool,
    tool_mask: u8,
}

impl EvdevMonitorState {
    fn new() -> Self {
        Self {
            filter: TakeoverDeadbandFilter::new(12),
            pending_x: None,
            pending_y: None,
            abs_updated: false,
            tool_mask: 0,
        }
    }

    fn contacts(&self) -> u8 {
        (0..=5)
            .rev()
            .find(|&i| (self.tool_mask & (1 << i)) != 0)
            .map_or(0, |i| i.max(1))
    }

    fn handle_event(
        &mut self,
        ev: InputEvent,
        clock: &SessionClock,
        synthetic_until_us: &AtomicU64,
        armed: bool,
    ) -> Option<TakeoverEvent> {
        let now = clock.now_us();
        let is_synthetic = now <= synthetic_until_us.load(Ordering::Acquire);
        let source = match ev.destructure() {
            EventSummary::RelativeAxis(_, axis, val) => {
                if !armed {
                    self.filter.reset();
                    return None;
                }
                if is_synthetic {
                    return None;
                }
                let (dx, dy) = match axis {
                    RelativeAxisCode::REL_X => (i64::from(val), 0),
                    RelativeAxisCode::REL_Y => (0, i64::from(val)),
                    _ => return None,
                };
                self.filter
                    .on_rel_motion(dx, dy)
                    .then_some(TakeoverSource::Mouse)
            }
            EventSummary::AbsoluteAxis(
                _,
                AbsoluteAxisCode::ABS_X | AbsoluteAxisCode::ABS_MT_POSITION_X,
                val,
            ) => {
                self.pending_x = Some(val);
                self.abs_updated = true;
                None
            }
            EventSummary::AbsoluteAxis(
                _,
                AbsoluteAxisCode::ABS_Y | AbsoluteAxisCode::ABS_MT_POSITION_Y,
                val,
            ) => {
                self.pending_y = Some(val);
                self.abs_updated = true;
                None
            }
            EventSummary::Synchronization(_, SynchronizationCode::SYN_REPORT, _) => {
                if self.contacts() == 0 {
                    self.pending_x = None;
                    self.pending_y = None;
                    self.abs_updated = false;
                    return None;
                }
                if !self.abs_updated {
                    return None;
                }
                let (Some(x), Some(y)) = (self.pending_x, self.pending_y) else {
                    return None;
                };
                self.abs_updated = false;
                if !armed {
                    self.filter.reset();
                    None
                } else if is_synthetic {
                    self.filter.reseed_abs_origin(x, y);
                    None
                } else {
                    self.filter
                        .on_abs_position(x, y)
                        .then_some(TakeoverSource::Mouse)
                }
            }
            EventSummary::Key(_, code, val) => {
                let bit = match code {
                    KeyCode::BTN_TOUCH => Some(0),
                    KeyCode::BTN_TOOL_FINGER => Some(1),
                    KeyCode::BTN_TOOL_DOUBLETAP => Some(2),
                    KeyCode::BTN_TOOL_TRIPLETAP => Some(3),
                    KeyCode::BTN_TOOL_QUADTAP => Some(4),
                    KeyCode::BTN_TOOL_QUINTTAP => Some(5),
                    _ => None,
                };
                if let Some(b) = bit {
                    if val != 0 {
                        self.tool_mask |= 1 << b;
                    } else {
                        self.tool_mask &= !(1 << b);
                    }
                    self.filter.on_contact_change(self.contacts());
                    return None;
                }
                if val != 1
                    || matches!(
                        code,
                        KeyCode::BTN_TOOL_PEN
                            | KeyCode::BTN_TOOL_RUBBER
                            | KeyCode::BTN_TOOL_BRUSH
                            | KeyCode::BTN_TOOL_PENCIL
                            | KeyCode::BTN_TOOL_AIRBRUSH
                            | KeyCode::BTN_TOOL_MOUSE
                            | KeyCode::BTN_TOOL_LENS
                    )
                {
                    return None;
                }
                if code == KeyCode::KEY_ESC {
                    // Never suppress physical Escape during synthetic typing windows.
                    return if self.filter.on_escape_press(now) {
                        Some(TakeoverEvent {
                            mono_us: now,
                            source: TakeoverSource::Hotkey,
                        })
                    } else if armed {
                        Some(TakeoverEvent {
                            mono_us: now,
                            source: TakeoverSource::Keyboard,
                        })
                    } else {
                        self.filter.reset();
                        None
                    };
                }
                if !armed {
                    self.filter.reset();
                    return None;
                }
                if is_synthetic {
                    return None;
                }
                if matches!(
                    code,
                    KeyCode::BTN_LEFT
                        | KeyCode::BTN_RIGHT
                        | KeyCode::BTN_MIDDLE
                        | KeyCode::BTN_SIDE
                        | KeyCode::BTN_EXTRA
                ) {
                    Some(TakeoverSource::Mouse)
                } else {
                    Some(TakeoverSource::Keyboard)
                }
            }
            _ => None,
        };
        source.map(|source| TakeoverEvent {
            mono_us: now,
            source,
        })
    }
}

const EVDEV_RESCAN_INTERVAL: Duration = Duration::from_secs(1);

/// Devices under `/dev/input` watched for physical takeover.
#[derive(Default)]
struct EvdevDevices {
    /// Keyed by inode, because a replugged device can reuse the same `eventN` name.
    monitored: HashMap<u64, (EvdevDevice, EvdevMonitorState)>,
    ignored: HashSet<u64>,
}

impl EvdevDevices {
    /// Opens nodes that appeared since the last scan. Nodes that cannot be opened are retried on
    /// every scan, because udev sets their permissions shortly after creating them.
    fn rescan(&mut self) -> TakeoverMonitorStatus {
        let mut status = TakeoverMonitorStatus::default();
        let mut present = HashSet::new();
        for entry in fs::read_dir("/dev/input").into_iter().flatten().flatten() {
            if !entry.file_name().as_encoded_bytes().starts_with(b"event") {
                continue;
            }
            let ino = entry.ino();
            present.insert(ino);
            if self.monitored.contains_key(&ino) || self.ignored.contains(&ino) {
                continue;
            }
            match EvdevDevice::open(entry.path()) {
                Ok(dev) if is_takeover_device(&dev) && dev.set_nonblocking(true).is_ok() => {
                    self.monitored.insert(ino, (dev, EvdevMonitorState::new()));
                }
                Ok(_) => {
                    self.ignored.insert(ino);
                }
                Err(_) => status.unreadable += 1,
            }
        }
        self.monitored.retain(|ino, _| present.contains(ino));
        self.ignored.retain(|ino| present.contains(ino));
        for (dev, _) in self.monitored.values() {
            status.pointers += usize::from(is_pointer(dev));
            status.keyboards += usize::from(is_keyboard(dev));
        }
        status
    }
}

fn is_takeover_device(dev: &EvdevDevice) -> bool {
    dev.input_id().bus_type() != BusType::BUS_VIRTUAL
        && (dev.supported_keys().is_some()
            || dev.supported_relative_axes().is_some()
            || dev.supported_absolute_axes().is_some())
}

/// Mouse, touchpad or touchscreen, as opposed to gamepads and sensors.
fn is_pointer(dev: &EvdevDevice) -> bool {
    dev.supported_relative_axes()
        .is_some_and(|axes| axes.contains(RelativeAxisCode::REL_X))
        || dev
            .supported_keys()
            .is_some_and(|keys| keys.contains(KeyCode::BTN_TOUCH))
}

/// Typing keyboard, as opposed to power buttons and media keys.
fn is_keyboard(dev: &EvdevDevice) -> bool {
    dev.supported_keys()
        .is_some_and(|keys| keys.contains(KeyCode::KEY_A))
}

fn spawn_evdev_monitor(
    clock: SessionClock,
    synthetic_until_us: Arc<AtomicU64>,
    armed: Arc<AtomicBool>,
    disarm_gen: Arc<AtomicU64>,
    tx: TakeoverSender,
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<TakeoverMonitorStatus>>,
) -> Option<JoinHandle<()>> {
    let mut devices = EvdevDevices::default();
    let rescan = move |devices: &mut EvdevDevices| {
        let found = devices.rescan();
        if let Ok(mut s) = status.lock() {
            *s = found;
        }
        Instant::now() + EVDEV_RESCAN_INTERVAL
    };
    let mut next_scan = rescan(&mut devices);

    thread::Builder::new()
        .name("deskdive-wayland-evdev".to_string())
        .spawn(move || {
            let mut seen_disarm_gen = disarm_gen.load(Ordering::Acquire);
            while !stop.load(Ordering::Acquire) {
                let is_armed = armed.load(Ordering::Acquire);
                let cur_gen = disarm_gen.load(Ordering::Acquire);
                let disarmed_since_poll = cur_gen != seen_disarm_gen;
                seen_disarm_gen = cur_gen;
                let mut any_event = false;
                for (dev, state) in devices.monitored.values_mut() {
                    if !is_armed || disarmed_since_poll {
                        state.filter.reset();
                    }
                    if let Ok(events) = dev.fetch_events() {
                        for ev in events {
                            any_event = true;
                            if let Some(takeover) =
                                state.handle_event(ev, &clock, &synthetic_until_us, is_armed)
                            {
                                let _ = tx.send(takeover);
                            }
                        }
                    }
                }
                if Instant::now() >= next_scan {
                    next_scan = rescan(&mut devices);
                }
                if !any_event {
                    thread::sleep(Duration::from_millis(8));
                }
            }
        })
        .ok()
}

fn evdev_button(btn: MouseButton) -> i32 {
    match btn {
        MouseButton::Left => 0x110,
        MouseButton::Right => 0x111,
        MouseButton::Middle => 0x112,
    }
}

fn char_to_xkb(ch: char) -> i32 {
    match ch {
        '\n' | '\r' => 0xFF0D,
        '\t' => 0xFF09,
        // These have their own keysyms, and Mutter only finds a key when the keysym is exactly the
        // one in the active layout.
        ' '..='~' | '\u{A0}'..='\u{FF}' => ch as i32,
        '\u{20AC}' => 0x20AC, // EuroSign
        '\u{152}' => 0x13BC,  // OE
        '\u{153}' => 0x13BD,  // oe
        c => (0x0100_0000 | (c as u32)) as i32,
    }
}

fn key_name_to_xkb(name: &str) -> Option<i32> {
    match name.trim().to_ascii_lowercase().as_str() {
        "enter" | "return" => Some(0xFF0D),
        "tab" => Some(0xFF09),
        "esc" | "escape" => Some(0xFF1B),
        "backspace" => Some(0xFF08),
        "delete" | "del" => Some(0xFFFF),
        "space" => Some(0x0020),
        "left" => Some(0xFF51),
        "up" => Some(0xFF52),
        "right" => Some(0xFF53),
        "down" => Some(0xFF54),
        "shift" | "lshift" => Some(0xFFE1),
        "ctrl" | "control" | "lctrl" => Some(0xFFE3),
        "alt" | "lalt" => Some(0xFFE9),
        "super" | "meta" | "win" => Some(0xFFEB),
        s if s.chars().count() == 1 => s.chars().next().map(char_to_xkb),
        _ => None,
    }
}
