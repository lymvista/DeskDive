//! Wayland portal grants, PipeWire capture and physical evdev takeover.
//! Read opens ScreenCast only. Input requires a separate, non-persistent consent.

use crate::keys::{Plan, char_to_keysym, evdev_button, keysym, plan};
use crate::takeover::{APPLIED, Holds, Press, Takeover, TakeoverGate, dispatch};
use crate::vision::{RawFrame, RawPixelFormat};
use ashpd::desktop::remote_desktop::{DeviceType, KeyState, RemoteDesktop, SelectDevicesOptions};
use ashpd::desktop::screencast::{
    CursorMode, IsScreencastSession, Screencast, SelectSourcesOptions, SourceType, Stream,
};
use ashpd::desktop::{PersistMode, ResponseError, Session};
use ashpd::zbus::export::futures_core::Stream as _;
use deskdive_core::{
    ActiveWindowInfo, AuthorityEvent::*, AuthorityPhase, CaptureRequest, CaptureTimestamp,
    DesktopInput, DisplayAuthority, EscapeEvent, GrantCorrelation, HOT_MAX_RAW_BYTES, InputCommand,
    InputOutcome, MouseButton, PositionSource, ReleaseOutcome, SemanticAction, SessionClock,
    TakeoverReceiver, ViewIncarnation, ViewportTransform,
};
use evdev::{
    AbsoluteAxisCode, BusType, EventSummary, InputEvent, KeyCode, RelativeAxisCode,
    SynchronizationCode, raw_stream::RawDevice,
};
use libspa_sys as spa;
use pipewire_sys as pw;
use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::mem::{size_of, zeroed};
use std::os::fd::{AsRawFd, IntoRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

type Input = Press<i32, i32>;

#[derive(Clone, Copy)]
enum WaylandOp {
    Move { x: f64, y: f64 },
    MoveBy { dx: f64, dy: f64 },
    Scroll(i32),
    Edge(Input, bool),
}

enum WaylandCmd {
    Batch {
        ops: Vec<WaylandOp>,
        mono_us: u64,
        view: ViewIncarnation,
        cancel_gen: u64,
        reply: mpsc::SyncSender<InputOutcome>,
    },
    Release(Instant, mpsc::SyncSender<ReleaseOutcome>),
}

struct GrantState {
    authority: DisplayAuthority,
    delivered: Option<(u64, ViewIncarnation)>,
}

struct Grant {
    state: Mutex<GrantState>,
    correlation: GrantCorrelation,
    devices: Arc<AtomicU64>,
    frame: Mutex<Option<RawFrame>>,
    node_id: u32,
    logical_size: Option<(u32, u32)>,
    mutter: bool,
}

impl Grant {
    fn revoke(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.authority.step(ExplicitStop);
            state.delivered = None;
        }
        if let Ok(mut frame) = self.frame.lock() {
            *frame = None;
        }
    }

    fn lock_state(&self) -> Result<MutexGuard<'_, GrantState>, &'static str> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "display authority poisoned")?;
        if state.authority.state().0 == AuthorityPhase::ActiveControl
            && self.devices.load(Ordering::Acquire) != self.correlation.device_gen
        {
            state.authority.step(DowngradePartial);
            state.delivered = None;
        }
        Ok(state)
    }

    fn live(&self, control: bool) -> bool {
        self.lock_state().is_ok_and(|mut state| {
            let view = state.authority.state().2;
            state.authority.step(if control {
                TargetAction(view)
            } else {
                DeliverCurrent(view)
            })
        })
    }

    fn frame<T>(
        &self,
        min_us: Option<u64>,
        read: impl FnOnce(&RawFrame) -> T,
    ) -> Result<T, String> {
        let deadline = Instant::now() + Duration::from_millis(2500);
        while self.live(false) {
            if let Ok(frame) = self.frame.lock()
                && let Some(frame) = frame.as_ref()
                && min_us.is_none_or(|min| frame.acquired.mono_us >= min)
            {
                return Ok(read(frame));
            }
            if Instant::now() >= deadline {
                self.revoke();
                return Err("timed out waiting for a fresh PipeWire frame".into());
            }
            thread::sleep(Duration::from_millis(8));
        }
        Err("Wayland display grant revoked".into())
    }
}

#[derive(Clone)]
struct PortalState {
    grant: Arc<Grant>,
    tx: UnboundedSender<WaylandCmd>,
}

#[derive(Clone, Default)]
struct Inputs {
    held: Arc<Holds<Input>>,
    cancel: Arc<AtomicU64>,
    devices: Arc<AtomicU64>,
    teardown_gen: Arc<AtomicU64>,
    last_activity_us: Arc<AtomicU64>,
}

pub struct WaylandBackend {
    portal: Mutex<Option<PortalState>>,
    opening: Mutex<()>,
    inputs: Inputs,
    monitor: Arc<Takeover>,
    evdev_thread: Option<JoinHandle<()>>,
}

impl WaylandBackend {
    pub fn new(clock: SessionClock) -> Self {
        let monitor = Takeover::new(clock);
        let inputs = Inputs::default();
        let evdev_thread = spawn_evdev_monitor(monitor.clone(), inputs.devices.clone());
        Self {
            portal: Mutex::default(),
            opening: Mutex::default(),
            inputs,
            monitor,
            evdev_thread,
        }
    }

    pub fn release_capture_session(&self) {
        if self.inputs.held.len() != 0 {
            return;
        }
        if let Ok(mut guard) = self.portal.lock() {
            self.inputs.teardown_gen.fetch_add(1, Ordering::AcqRel);
            if let Some(old) = guard.take() {
                old.grant.revoke();
            }
        }
    }

    fn portal(&self, control: bool, requested: Option<&str>) -> Result<PortalState, String> {
        // Do not hold the release path's lock across a consent prompt.
        let _opening = self
            .opening
            .lock()
            .map_err(|_| "portal opening lock poisoned")?;
        let device_gen = self.inputs.devices.load(Ordering::Acquire);
        if control && device_gen == 0 {
            return Err("Wayland takeover unavailable: no readable physical input device".into());
        }
        let portal = || self.portal.lock().map_err(|_| "portal state poisoned");
        let start_gen = {
            let mut guard = portal()?;
            if let Some(state) = &*guard
                && !state.tx.is_closed()
                && state.grant.live(control)
            {
                if requested.is_some_and(|id| id != state.grant.correlation.monitors[0]) {
                    return Err("Wayland monitor does not match the current grant".into());
                }
                return Ok(state.clone());
            }
            if self.inputs.held.len() != 0 {
                return Err("Wayland held input must be released before changing grants".into());
            }
            if let Some(old) = guard.take() {
                old.grant.revoke();
            }
            self.inputs.teardown_gen.load(Ordering::Acquire)
        };

        if requested.is_some_and(|id| id.trim().is_empty() || id == "portal-selection") {
            return Err("invalid Wayland monitor identifier".into());
        }
        static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);
        let req_id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
        let request = GrantCorrelation {
            req_id,
            grant_gen: 1,
            monitors: vec![requested.unwrap_or("portal-selection").to_owned()],
            device_gen,
            // A newly selected output starts a fresh target and topology incarnation.
            topology_gen: req_id,
            target_gen: req_id,
        };
        self.inputs
            .last_activity_us
            .store(self.monitor.clock.now_us(), Ordering::Release);
        let (init_tx, init_rx) = mpsc::sync_channel(0);
        let (tx, rx) = unbounded_channel();
        let inputs = self.inputs.clone();
        let clock = self.monitor.clock.clone();
        thread::Builder::new()
            .name("deskdive-wayland-portal".into())
            .spawn(move || {
                run_portal_worker(request, control, start_gen, clock, inputs, init_tx, rx)
            })
            .map_err(|e| e.to_string())?;
        let (grant, pending_save) = init_rx
            .recv_timeout(Duration::from_secs(21))
            .map_err(|e| format!("Wayland portal setup failed: {e}"))??;
        let state = PortalState { grant, tx };
        let mut guard = portal()?;
        if self.inputs.teardown_gen.load(Ordering::Acquire) != start_gen {
            state.grant.revoke();
            return Err("Wayland portal setup cancelled by session teardown".into());
        }
        if let Some((store, next)) = pending_save
            && let Err(e) = store.save(&next)
        {
            state.grant.revoke();
            return Err(e.to_string());
        }
        *guard = Some(state.clone());
        if !state.grant.live(control) {
            return Err("Wayland capture only: fresh keyboard and pointer consent required".into());
        }
        Ok(state)
    }

    pub fn capture_raw(&self, req: &CaptureRequest) -> Result<RawFrame, String> {
        let now_us = self.monitor.clock.now_us();
        self.inputs
            .last_activity_us
            .store(now_us, Ordering::Release);
        let since = now_us.max(req.min_acquired_at_us.unwrap_or(0));
        let state = self.portal(false, req.monitor_id.as_deref())?;
        let frame = state.grant.frame(Some(since), RawFrame::clone)?;
        let mono_us = frame.acquired.mono_us;
        let mut binding = state.grant.lock_state()?;
        if binding.delivered.is_some_and(|(last, _)| mono_us <= last) {
            return Err("Wayland frame superseded by another capture".into());
        }
        let bound = binding.authority.step(CaptureBindFresh);
        let view = binding.authority.state().2;
        if bound && binding.authority.step(DeliverCurrent(view)) {
            binding.delivered = Some((mono_us, view));
            Ok(frame)
        } else {
            Err("Wayland frame binding revoked".into())
        }
    }

    fn submit(&self, cmd: InputCommand) -> Result<InputOutcome, String> {
        let cancel_gen = self.inputs.cancel.load(Ordering::Acquire);
        let mono_us = cmd
            .observation_mono_us
            .ok_or("Wayland input requires an observation")?;
        let requested = cmd.transform.as_ref().map(|vt| vt.monitor_id.as_str());
        let state = self.portal(true, requested)?;
        let grant = &state.grant;
        let (_, view) = grant
            .lock_state()?
            .delivered
            .filter(|&(delivered, _)| delivered == mono_us)
            .ok_or("Wayland input requires a fresh observation from this grant")?;
        let frame = grant.frame(None, |f| f.transform.clone())?;
        if let Some(vt) = &cmd.transform
            && vt != &frame
        {
            return Err("Wayland input requires the current monitor geometry".into());
        }
        let mut vt = frame.clone();
        if let Some((w, h)) = grant.logical_size {
            vt.width = w;
            vt.height = h;
            vt.scale_factor = 1.0;
        }
        let project = |pt| {
            let (x, y) = vt.checked_project_logical_point(pt)?;
            Some(WaylandOp::Move {
                x: x - f64::from(vt.virtual_x),
                y: y - f64::from(vt.virtual_y),
            })
        };
        let mut ops = Vec::new();
        use WaylandOp::Edge;
        match plan(&cmd.action, project, |s| keysym(s).map(|k| k as i32))? {
            Plan::Move(p) => ops.push(p),
            Plan::Click(p, b, n) => {
                ops.push(p);
                let button = Press::Button(evdev_button(b));
                for _ in 0..n {
                    ops.extend([Edge(button, true), Edge(button, false)]);
                }
            }
            Plan::Drag(start, end) => {
                let b = Press::Button(evdev_button(MouseButton::Left));
                ops.extend([start, Edge(b, true), end, Edge(b, false)]);
            }
            Plan::Scroll(p, delta) => ops.extend([p, WaylandOp::Scroll(delta)]),
            Plan::Hold(b, p) => ops.extend([p, Edge(Press::Button(evdev_button(b)), true)]),
            Plan::Keys(keys, hold) => {
                ops.extend(keys.iter().map(|&k| Edge(Press::Key(k), true)));
                if !hold {
                    ops.extend(keys.into_iter().rev().map(|k| Edge(Press::Key(k), false)));
                }
            }
            Plan::Text(text) => {
                for ch in text.chars() {
                    let key = Press::Key(char_to_keysym(ch) as i32);
                    ops.extend([Edge(key, true), Edge(key, false)]);
                }
            }
        }
        if grant.mutter
            && let Some(size) = grant.logical_size
        {
            ops = ops
                .into_iter()
                .flat_map(|op| match op {
                    WaylandOp::Move { x, y } => mutter_move_ops(x, y, frame.scale_factor, size),
                    other => vec![other],
                })
                .collect();
        }
        let timeout = Duration::from_millis(2_000 + (ops.len() as u64).min(500) * 20);
        let (reply, rx) = mpsc::sync_channel(1);
        state
            .tx
            .send(WaylandCmd::Batch {
                ops,
                mono_us,
                view,
                cancel_gen,
                reply,
            })
            .map_err(|_| "Wayland portal closed")?;
        Ok(rx.recv_timeout(timeout).unwrap_or_else(|e| {
            self.inputs.cancel.fetch_add(1, Ordering::AcqRel);
            InputOutcome::Uncertain {
                reason: format!("Wayland input wait: {e}"),
            }
        }))
    }

    fn release_inputs(&self, emergency: bool) -> ReleaseOutcome {
        let started = Instant::now();
        if emergency {
            self.inputs.cancel.fetch_add(1, Ordering::AcqRel);
        }
        let state = self
            .portal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let (reply, rx) = mpsc::sync_channel(1);
        let Some(state) = state else {
            let n = self.inputs.held.len();
            return ReleaseOutcome::elapsed_since(
                started,
                n,
                (n > 0).then(|| "Wayland portal unavailable".into()),
            );
        };
        if state.tx.send(WaylandCmd::Release(started, reply)).is_ok()
            && let Ok(out) = rx.recv_timeout(Duration::from_millis(80))
        {
            return out;
        }
        ReleaseOutcome::elapsed_since(
            started,
            self.inputs.held.len().max(1),
            Some("Wayland release unconfirmed".into()),
        )
    }
}

impl DesktopInput for WaylandBackend {
    fn foreground_pin(&self) -> deskdive_core::ForegroundPin {
        deskdive_core::ForegroundPin::Unsupported
    }

    fn execute_semantic(&self, action: &SemanticAction) -> InputOutcome {
        crate::semantic(
            self,
            &self.monitor,
            action,
            |_| {
                Ok(InputOutcome::Uncertain {
                    reason: "Wayland cannot verify foreground activation".into(),
                })
            },
            |text| {
                // Use the last delivered view. Normal injection rechecks grant and freshness.
                let state = self.portal(true, None)?;
                let (mono_us, _) = state
                    .grant
                    .lock_state()?
                    .delivered
                    .ok_or("Wayland paste requires a fresh observation")?;
                crate::copy_verified(text, ("wl-copy", &[]), ("wl-paste", &["--no-newline"]))?;
                Ok(Some(mono_us))
            },
        )
    }

    fn inject(&self, cmd: InputCommand) -> InputOutcome {
        if cmd.foreground_pin {
            return InputOutcome::UnsupportedForegroundPin {
                reason: "native Wayland cannot guarantee foreground window pinning for workflow"
                    .into(),
            };
        }
        dispatch(self, cmd, |cmd| self.submit(cmd))
    }
    fn emergency_release(&self) -> ReleaseOutcome {
        self.monitor.interrupts.fetch_add(1, Ordering::AcqRel);
        self.release_inputs(true)
    }
    fn release_owned_holds(&self) -> ReleaseOutcome {
        self.release_inputs(false)
    }
    fn subscribe_takeover(&self) -> TakeoverReceiver {
        self.monitor.tx.subscribe()
    }
    fn set_takeover_armed(&self, armed: bool) {
        self.monitor.arm(armed);
    }
}

impl Drop for WaylandBackend {
    fn drop(&mut self) {
        self.monitor.stop.store(true, Ordering::Release);
        if let Ok(portal) = self.portal.get_mut()
            && let Some(state) = portal.take()
        {
            state.grant.revoke();
        }
        if let Some(h) = self.evdev_thread.take() {
            let _ = h.join();
        }
    }
}

// Linux open(2) flags differ between the supported x86 and Arm ABIs.
const O_NONBLOCK: i32 = 0x800;
const O_NOFOLLOW: i32 = if cfg!(any(target_arch = "aarch64", target_arch = "arm")) {
    0x8000
} else {
    0x20000
};
const TOKEN_LIMIT: u64 = 4096;
unsafe extern "C" {
    fn geteuid() -> u32;
}

fn valid_token(token: &str) -> io::Result<()> {
    if token.trim().is_empty()
        || token.len() as u64 > TOKEN_LIMIT
        || token.chars().any(char::is_control)
    {
        return Err(io::Error::other("invalid ScreenCast continuation"));
    }
    Ok(())
}

/// Pin and exclusively lock the verified directory across retirement and renewal.
/// The legacy mixed-authority token is never imported.
struct ReadStore {
    dir: File,
    path: PathBuf,
    uid: u32,
}

impl ReadStore {
    fn open() -> io::Result<Self> {
        let base = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                    .map(|p| p.join(".local/state"))
            })
            .ok_or_else(|| io::Error::other("no absolute state directory"))?;
        let parent = base.join("deskdive");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&parent)?;
        let uid = unsafe { geteuid() };
        let before = fs::symlink_metadata(&parent)?;
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW | O_NONBLOCK)
            .open(&parent)?;
        let meta = dir.metadata()?;
        if !before.is_dir()
            || !meta.is_dir()
            || meta.mode() & 0o7777 != 0o700
            || meta.uid() != uid
            || (before.dev(), before.ino()) != (meta.dev(), meta.ino())
        {
            return Err(io::Error::other(
                "ScreenCast state requires a private owned directory (0700)",
            ));
        }
        dir.try_lock().map_err(io::Error::other)?;
        let path = PathBuf::from(format!(
            "/proc/self/fd/{}/wayland-read-restore-token",
            dir.as_raw_fd()
        ));
        Ok(Self { dir, path, uid })
    }

    fn check(&self, meta: &fs::Metadata) -> io::Result<()> {
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.uid() != self.uid
            || meta.mode() & 0o7777 != 0o600
            || meta.len() > TOKEN_LIMIT
        {
            return Err(io::Error::other("unsafe ScreenCast continuation file"));
        }
        Ok(())
    }

    fn consume(
        &self,
        a: &mut DisplayAuthority,
        request: &GrantCorrelation,
    ) -> io::Result<Option<String>> {
        let before = match fs::symlink_metadata(&self.path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        self.check(&before)?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW | O_NONBLOCK)
            .open(&self.path)?;
        let meta = file.metadata()?;
        self.check(&meta)?;
        if (meta.dev(), meta.ino()) != (before.dev(), before.ino()) {
            return Err(io::Error::other("ScreenCast continuation replaced"));
        }
        let mut token = String::new();
        (&file).take(TOKEN_LIMIT + 1).read_to_string(&mut token)?;
        valid_token(&token)?;
        if !a.step(LoadReadContinuation(request.clone()))
            || a.continuation() != Some(request)
            || !a.step(BeginRetire)
        {
            return Err(io::Error::other("ScreenCast continuation denied"));
        }
        if let Err(e) = fs::remove_file(&self.path).and_then(|()| self.dir.sync_all()) {
            a.step(RetireFail);
            return Err(e);
        }
        if file.metadata()?.nlink() != 0 || !a.step(RetireAck(request.clone())) {
            a.step(RetireFail);
            return Err(io::Error::other("ScreenCast retirement unconfirmed"));
        }
        Ok(Some(token))
    }

    fn save(&self, token: &str) -> io::Result<()> {
        valid_token(token)?;
        let tmp = self
            .path
            .with_extension(format!("tmp.{}", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let result = (|| {
            self.check(&file.metadata()?)?;
            file.write_all(token.as_bytes())?;
            file.sync_all()?;
            // The directory lock serializes renewal. Never overwrite an unexpected entry.
            match fs::symlink_metadata(&self.path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => fs::rename(&tmp, &self.path),
                _ => Err(io::Error::other("continuation already exists")),
            }
        })();
        if let Err(e) = result {
            fs::remove_file(tmp)?;
            return Err(e);
        }
        self.check(&file.metadata()?)?;
        self.dir.sync_all()
    }
}

enum ActivePortalSession {
    Control(RemoteDesktop, Arc<Session<RemoteDesktop>>),
    Read(Arc<Session<Screencast>>),
}

impl ActivePortalSession {
    async fn close(&self) {
        let _ = tokio::time::timeout(Duration::from_millis(500), async {
            match self {
                Self::Control(_, s) => s.close().await,
                Self::Read(s) => s.close().await,
            }
        })
        .await;
    }

    async fn select(
        &self,
        sc: &Screencast,
        token: Option<&str>,
    ) -> Result<Selection, ashpd::Error> {
        let opts = SelectSourcesOptions::default()
            .set_cursor_mode(CursorMode::HIDDEN)
            .set_sources(SourceType::MONITOR)
            .set_multiple(false);
        match self {
            Self::Control(rd, session) => {
                rd.select_devices(
                    session,
                    SelectDevicesOptions::default()
                        .set_devices(DeviceType::KEYBOARD | DeviceType::POINTER),
                )
                .await?
                .response()?;
                sc.select_sources(session, opts).await?.response()?;
                let selected = rd
                    .start(session, None, Default::default())
                    .await?
                    .response()?;
                Selection::new(selected.streams(), Some(selected.devices()), None)
            }
            Self::Read(session) => {
                let opts = opts
                    .set_persist_mode(PersistMode::ExplicitlyRevoked)
                    .set_restore_token(token);
                sc.select_sources(session, opts).await?.response()?;
                let selected = sc
                    .start(session, None, Default::default())
                    .await?
                    .response()?;
                Selection::new(selected.streams(), None, selected.restore_token())
            }
        }
    }
}

struct Selection {
    id: String,
    node_id: u32,
    size: Option<(u32, u32)>,
    devices: Option<DeviceType>,
    token: Option<String>,
}

impl Selection {
    fn new(
        streams: &[Stream],
        devices: Option<DeviceType>,
        token: Option<&str>,
    ) -> Result<Self, ashpd::Error> {
        let [stream] = streams else {
            return Err(ashpd::Error::ParseError(
                "expected exactly one monitor stream",
            ));
        };
        let node_id = stream.pipe_wire_node_id();
        if stream.source_type() != Some(SourceType::MONITOR) || matches!(node_id, 0 | u32::MAX) {
            return Err(ashpd::Error::ParseError("unverified portal monitor"));
        }
        let size = match stream.size() {
            Some((w, h)) if w > 0 && h > 0 => Some((w as u32, h as u32)),
            Some(_) => return Err(ashpd::Error::ParseError("invalid portal monitor geometry")),
            None => None,
        };
        let id = stream
            .mapping_id()
            .filter(|s| !s.trim().is_empty())
            .map_or_else(|| format!("pipewire-{node_id}"), str::to_owned);
        Ok(Self {
            id,
            node_id,
            size,
            devices,
            token: token.map(str::to_owned),
        })
    }
}

async fn open_stream<T: IsScreencastSession + Send + Sync + 'static>(
    sc: &Screencast,
    session: Arc<Session<T>>,
    grant: Arc<Grant>,
) -> Result<OwnedFd, ashpd::Error> {
    let (ready, watching) = tokio::sync::oneshot::channel();
    let watch_session = session.clone();
    let watch_grant = grant.clone();
    tokio::spawn(async move {
        if let Ok(closed) = watch_session.receive_closed().await {
            let _ = ready.send(());
            let mut closed = std::pin::pin!(closed);
            std::future::poll_fn(|cx| closed.as_mut().poll_next(cx)).await;
        }
        watch_grant.revoke();
    });
    watching.await.map_err(|_| ashpd::Error::NoResponse)?;
    let fd = sc
        .open_pipe_wire_remote(&session, Default::default())
        .await?;
    if !grant.live(false) {
        return Err(ashpd::Error::NoResponse);
    }
    Ok(fd)
}

fn is_zbus_unsupported(err: &ashpd::zbus::Error) -> bool {
    matches!(
        err,
        ashpd::zbus::Error::MethodError(name, ..)
            if matches!(
                name.as_str(),
                "org.freedesktop.DBus.Error.UnknownInterface"
                    | "org.freedesktop.DBus.Error.UnknownMethod"
                    | "org.freedesktop.DBus.Error.UnknownObject"
                    | "org.freedesktop.DBus.Error.ServiceUnknown"
                    | "org.freedesktop.DBus.Error.NotSupported"
                    | "org.freedesktop.portal.Error.NotAllowed"
            )
    )
}

fn is_remote_desktop_unsupported(err: &ashpd::Error) -> bool {
    match err {
        ashpd::Error::RequiresVersion(..)
        | ashpd::Error::PortalNotFound(..)
        | ashpd::Error::Portal(ashpd::PortalError::NotAllowed(_)) => true,
        ashpd::Error::Portal(ashpd::PortalError::ZBus(z)) | ashpd::Error::Zbus(z) => {
            is_zbus_unsupported(z)
        }
        _ => false,
    }
}

async fn start_portal(
    mut request: GrantCorrelation,
    control: bool,
    devices: Arc<AtomicU64>,
    teardown_gen: &AtomicU64,
    start_gen: u64,
    active: &mut Option<ActivePortalSession>,
) -> Result<(Arc<Grant>, OwnedFd, Option<(ReadStore, String)>), String> {
    let mut authority = DisplayAuthority::default();
    let store = if control {
        None
    } else {
        Some(ReadStore::open().map_err(|e| e.to_string())?)
    };
    let mut token = match &store {
        Some(store) => store
            .consume(&mut authority, &request)
            .map_err(|e| e.to_string())?,
        None => None,
    };
    let sc = Screencast::new().await.map_err(|e| e.to_string())?;
    let mut degraded_to_screencast = false;
    let (session, selected) = loop {
        // Keep the session outside the timed future so cancellation still closes it.
        let use_control = control && !degraded_to_screencast;
        let session = if use_control {
            match RemoteDesktop::new().await {
                Ok(rd) => match rd.create_session(Default::default()).await {
                    Ok(session) => {
                        active.insert(ActivePortalSession::Control(rd, Arc::new(session)))
                    }
                    Err(e) if is_remote_desktop_unsupported(&e) => {
                        degraded_to_screencast = true;
                        continue;
                    }
                    Err(e) => return Err(e.to_string()),
                },
                Err(e) if is_remote_desktop_unsupported(&e) => {
                    degraded_to_screencast = true;
                    continue;
                }
                Err(e) => return Err(e.to_string()),
            }
        } else {
            active.insert(ActivePortalSession::Read(Arc::new(
                sc.create_session(Default::default())
                    .await
                    .map_err(|e| e.to_string())?,
            )))
        };
        match session.select(&sc, token.as_deref()).await {
            Ok(mut s) => {
                if degraded_to_screencast {
                    s.devices = Some(DeviceType::empty());
                }
                break (session, s);
            }
            Err(e) => {
                if use_control && is_remote_desktop_unsupported(&e) {
                    session.close().await;
                    *active = None;
                    degraded_to_screencast = true;
                    continue;
                }
                if !matches!(e, ashpd::Error::Response(ResponseError::Other))
                    || token.take().is_none()
                {
                    return Err(e.to_string());
                }
                session.close().await;
                authority = DisplayAuthority::default();
                request.grant_gen += 1;
            }
        }
    };
    // The portal chooses an unspecified monitor. Explicit targets must match exactly.
    if request.monitors[0] == "portal-selection" {
        request.monitors[0].clone_from(&selected.id);
    }
    let open = if control {
        OpenControl(request.clone())
    } else if token.is_some() {
        RestoreRead(request.clone())
    } else {
        OpenRead(request.clone())
    };
    if !authority.step(open) {
        return Err("display authority refused opening".to_string());
    }
    let mut observed = request;
    observed.monitors = vec![selected.id];
    if control {
        observed.device_gen = devices.load(Ordering::Acquire);
    }
    let event = match selected.devices {
        None => GrantRead(observed.clone()),
        Some(mask) if mask.contains(DeviceType::KEYBOARD | DeviceType::POINTER) => {
            GrantControl(observed.clone())
        }
        Some(mask) if mask.is_empty() => GrantScreencastOnly(observed.clone()),
        Some(_) => GrantPartialInput(observed.clone()),
    };
    if !authority.step(event) {
        return Err("portal grant does not match request, monitor or device generation".into());
    }
    let grant = Arc::new(Grant {
        state: Mutex::new(GrantState {
            authority,
            delivered: None,
        }),
        correlation: observed,
        devices,
        frame: Mutex::default(),
        node_id: selected.node_id,
        logical_size: selected.size,
        mutter: control
            && is_mutter(&sc, tokio::time::Instant::now() + Duration::from_secs(1)).await,
    });
    let fd = match session {
        ActivePortalSession::Control(_, s) => open_stream(&sc, s.clone(), grant.clone()).await,
        ActivePortalSession::Read(s) => open_stream(&sc, s.clone(), grant.clone()).await,
    }
    .map_err(|e| e.to_string())?;
    if teardown_gen.load(Ordering::Acquire) != start_gen {
        return Err("Wayland portal setup cancelled by session teardown".into());
    }
    let pending_save = if let (Some(store), Some(next)) = (store, selected.token) {
        if token.as_deref() == Some(&next) {
            return Err("portal returned a retired continuation".into());
        }
        Some((store, next))
    } else {
        None
    };
    Ok((grant, fd, pending_save))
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

async fn exec_wayland_op(
    portal: &ActivePortalSession,
    node: u32,
    op: WaylandOp,
) -> Result<(), String> {
    let ActivePortalSession::Control(rd, session) = portal else {
        return Err("ScreenCast cannot send input".into());
    };
    let state = |down| {
        if down {
            KeyState::Pressed
        } else {
            KeyState::Released
        }
    };
    match op {
        WaylandOp::Move { x, y } => {
            rd.notify_pointer_motion_absolute(session, node, x, y, Default::default())
                .await
        }
        WaylandOp::MoveBy { dx, dy } => {
            rd.notify_pointer_motion(session, dx, dy, Default::default())
                .await
        }
        WaylandOp::Scroll(steps) => {
            rd.notify_pointer_axis_discrete(
                session,
                ashpd::desktop::remote_desktop::Axis::Vertical,
                steps,
                Default::default(),
            )
            .await
        }
        WaylandOp::Edge(Press::Button(button), down) => {
            rd.notify_pointer_button(session, button, state(down), Default::default())
                .await
        }
        WaylandOp::Edge(Press::Key(key), down) => {
            rd.notify_keyboard_keysym(session, key, state(down), Default::default())
                .await
        }
    }
    .map_err(|e| e.to_string())
}

type PendingReadToken = (ReadStore, String);
type PortalInitResult = Result<(Arc<Grant>, Option<PendingReadToken>), String>;

fn run_portal_worker(
    request: GrantCorrelation,
    control: bool,
    start_gen: u64,
    clock: SessionClock,
    inputs: Inputs,
    init: mpsc::SyncSender<PortalInitResult>,
    mut rx: UnboundedReceiver<WaylandCmd>,
) {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        let _ = init.send(Err("Wayland runtime unavailable".into()));
        return;
    };
    let mut active = None;
    let started = rt.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(20),
            start_portal(
                request,
                control,
                inputs.devices.clone(),
                &inputs.teardown_gen,
                start_gen,
                &mut active,
            ),
        )
        .await
        .unwrap_or_else(|_| Err("Wayland portal consent timed out".into()))
    });
    let (grant, fd, pending_save) = match started {
        Ok(ready) => ready,
        Err(e) => {
            let _ = init.send(Err(e));
            if let Some(session) = active {
                rt.block_on(session.close());
            }
            return;
        }
    };
    let Some(session) = active else {
        return;
    };
    let pw = grant.clone();
    let pw_clock = clock.clone();
    let spawned = thread::Builder::new()
        .name("deskdive-pw-video".into())
        .spawn(move || {
            run_pipewire_video_loop(fd, pw.clone(), pw_clock);
            pw.revoke();
        });
    if let Err(e) = spawned {
        let _ = init.send(Err(e.to_string()));
    } else if init.send(Ok((grant.clone(), pending_save))).is_ok() {
        let send = |op| {
            rt.block_on(async {
                tokio::time::timeout(
                    Duration::from_millis(75),
                    exec_wayland_op(&session, grant.node_id, op),
                )
                .await
                .map_err(|_| "Wayland input timed out")?
            })
        };
        inputs
            .last_activity_us
            .store(clock.now_us(), Ordering::Release);
        const IDLE_TIMEOUT_US: u64 = 5_000_000;
        loop {
            let idle_us = clock
                .now_us()
                .saturating_sub(inputs.last_activity_us.load(Ordering::Acquire));
            let has_held = inputs.held.len() != 0;
            if !has_held && idle_us >= IDLE_TIMEOUT_US {
                break;
            }
            let wait_us = if has_held {
                1_000_000
            } else {
                IDLE_TIMEOUT_US.saturating_sub(idle_us).max(1)
            };
            let cmd = match rt.block_on(async {
                tokio::time::timeout(Duration::from_micros(wait_us), rx.recv()).await
            }) {
                Ok(Some(cmd)) => {
                    inputs
                        .last_activity_us
                        .store(clock.now_us(), Ordering::Release);
                    cmd
                }
                Ok(None) => break,
                Err(_) => continue,
            };
            match cmd {
                WaylandCmd::Release(started, reply) => {
                    let result = inputs
                        .held
                        .release(started, |input| send(WaylandOp::Edge(input, false)));
                    let _ = reply.send(result);
                }
                WaylandCmd::Batch {
                    ops,
                    mono_us,
                    view,
                    cancel_gen,
                    reply,
                } => {
                    let mut outcome = APPLIED;
                    for (index, op) in ops.into_iter().enumerate() {
                        if inputs.cancel.load(Ordering::Acquire) != cancel_gen
                            || !grant.lock_state().is_ok_and(|mut state| {
                                // V1/V2 can cycle while a batch is queued.
                                state.delivered == Some((mono_us, view))
                                    && state.authority.step(TargetAction(view))
                            })
                        {
                            let reason = "Wayland input interrupted or grant revoked".into();
                            outcome = if index == 0 {
                                InputOutcome::Rejected { reason }
                            } else {
                                InputOutcome::Uncertain { reason }
                            };
                            break;
                        }
                        let result = match op {
                            WaylandOp::Edge(input, down) => {
                                inputs.held.edge(input, down, |press| {
                                    let result = send(WaylandOp::Edge(input, press));
                                    // A timed-out D-Bus call may already have reached the compositor.
                                    if press && result.is_err() {
                                        inputs.held.unconfirmed(input);
                                    }
                                    result
                                })
                            }
                            _ => send(op),
                        };
                        if let Err(reason) = result {
                            grant.revoke();
                            outcome = InputOutcome::Uncertain { reason };
                            break;
                        }
                    }
                    let _ = reply.send(outcome);
                }
            }
        }
    }
    grant.revoke();
    rt.block_on(session.close());
}

struct PwStreamState {
    stream: *mut pw::pw_stream,
    main_loop: *mut pw::pw_main_loop,
    grant: Arc<Grant>,
    width: u32,
    height: u32,
    logical_size: Option<(u32, u32)>,
    pixel_format: RawPixelFormat,
    clock: SessionClock,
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

unsafe extern "C" fn on_pw_state_changed(
    data: *mut c_void,
    old: pw::pw_stream_state,
    new: pw::pw_stream_state,
    _: *const std::ffi::c_char,
) {
    if new <= pw::pw_stream_state_PW_STREAM_STATE_UNCONNECTED
        || (old == pw::pw_stream_state_PW_STREAM_STATE_STREAMING && new != old)
    {
        let state = unsafe { &*(data as *const PwStreamState) };
        state.grant.revoke();
        unsafe { pw::pw_main_loop_quit(state.main_loop) };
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
            if state.width != 0 && (state.width, state.height) != (rect.width, rect.height) {
                state.grant.revoke();
                unsafe { pw::pw_main_loop_quit(state.main_loop) };
                return;
            }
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
    if !state.grant.live(false) {
        unsafe { pw::pw_main_loop_quit(state.main_loop) };
        return;
    }

    let pw_buf = unsafe { pw::pw_stream_dequeue_buffer(state.stream) };
    if pw_buf.is_null() {
        return;
    }

    let spa_buf = unsafe { (*pw_buf).buffer };
    if !spa_buf.is_null() && unsafe { (*spa_buf).n_datas > 0 && !(*spa_buf).datas.is_null() } {
        // Receipt time shares the session epoch. Never compare an uncalibrated PTS
        // to a SessionClock barrier or infer hardware timing from a missing header.
        let mono_us = state.clock.now_us();
        let mut source = PositionSource::Unknown;
        let metas = unsafe { (*spa_buf).metas };
        if !metas.is_null() {
            for i in 0..unsafe { (*spa_buf).n_metas } {
                let meta = unsafe { &*metas.add(i as usize) };
                if meta.type_ == spa::SPA_META_Header
                    && !meta.data.is_null()
                    && meta.size as usize >= size_of::<spa::spa_meta_header>()
                    && unsafe { (*meta.data.cast::<spa::spa_meta_header>()).pts } > 0
                {
                    source = PositionSource::Estimated;
                    break;
                }
            }
        }
        let d0 = unsafe { &*(*spa_buf).datas };
        if !d0.data.is_null() && !d0.chunk.is_null() {
            let chunk = unsafe { &*d0.chunk };
            let offset = chunk.offset as usize;
            let size = chunk.size as usize;
            let min_stride = (state.width as usize).saturating_mul(4);
            let stride = if chunk.stride > 0 {
                chunk.stride as usize
            } else {
                min_stride
            };
            if size > 0
                && size <= HOT_MAX_RAW_BYTES
                && offset
                    .checked_add(size)
                    .is_some_and(|end| end <= d0.maxsize as usize)
                && chunk.stride >= 0
                && stride >= min_stride
                && stride
                    .checked_mul(state.height as usize)
                    .is_some_and(|n| n <= size && n <= HOT_MAX_RAW_BYTES)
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
                        source,
                    },
                    transform: ViewportTransform {
                        monitor_id: state.grant.correlation.monitors[0].clone(),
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
                if let Ok(mut sink) = state.grant.frame.lock() {
                    *sink = Some(raw);
                }
            }
        }
    }

    unsafe { pw::pw_stream_queue_buffer(state.stream, pw_buf) };
}

fn run_pipewire_video_loop(fd: OwnedFd, grant: Arc<Grant>, clock: SessionClock) {
    let node_id = grant.node_id;
    let logical_size = grant.logical_size;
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
        let core = pw::pw_context_connect_fd(context, fd.into_raw_fd(), ptr::null_mut(), 0);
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
        let stream = pw::pw_stream_new(core, c"deskdive-screencast".as_ptr(), props);
        if stream.is_null() {
            pw::pw_core_disconnect(core);
            pw::pw_context_destroy(context);
            pw::pw_main_loop_destroy(main_loop);
            return;
        }

        let mut state = Box::new(PwStreamState {
            stream,
            main_loop,
            grant,
            width: 0,
            height: 0,
            logical_size,
            pixel_format: RawPixelFormat::Bgra8,
            clock,
        });

        let mut events: pw::pw_stream_events = zeroed();
        events.version = pw::PW_VERSION_STREAM_EVENTS;
        events.param_changed = Some(on_pw_param_changed);
        events.process = Some(on_pw_process);
        events.state_changed = Some(on_pw_state_changed);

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
    gate: TakeoverGate,
    x: Option<i32>,
    y: Option<i32>,
    tools: u8,
}

impl EvdevMonitorState {
    fn handle(&mut self, ev: InputEvent) -> bool {
        use KeyCode as K;
        match ev.destructure() {
            // Discard this descriptor and its entire history after lost synchronization.
            EventSummary::Synchronization(_, SynchronizationCode::SYN_DROPPED, _) => return false,
            EventSummary::RelativeAxis(_, RelativeAxisCode::REL_X, x) => self.gate.relative(x, 0),
            EventSummary::RelativeAxis(_, RelativeAxisCode::REL_Y, y) => self.gate.relative(0, y),
            EventSummary::AbsoluteAxis(
                _,
                AbsoluteAxisCode::ABS_X | AbsoluteAxisCode::ABS_MT_POSITION_X,
                v,
            ) => self.x = Some(v),
            EventSummary::AbsoluteAxis(
                _,
                AbsoluteAxisCode::ABS_Y | AbsoluteAxisCode::ABS_MT_POSITION_Y,
                v,
            ) => self.y = Some(v),
            EventSummary::Synchronization(_, SynchronizationCode::SYN_REPORT, _) => {
                if self.tools == 0 {
                    self.x = None;
                    self.y = None;
                } else if let (Some(x), Some(y)) = (self.x, self.y) {
                    self.gate.absolute(x, y, false);
                }
            }
            EventSummary::Key(_, code, v) => {
                let tools = [
                    K::BTN_TOUCH,
                    K::BTN_TOOL_FINGER,
                    K::BTN_TOOL_DOUBLETAP,
                    K::BTN_TOOL_TRIPLETAP,
                    K::BTN_TOOL_QUADTAP,
                    K::BTN_TOOL_QUINTTAP,
                ];
                if let Some(bit) = tools.iter().position(|&k| k == code) {
                    if v == 0 {
                        self.tools &= !(1 << bit);
                    } else {
                        self.tools |= 1 << bit;
                    }
                    let count = if self.tools == 0 {
                        0
                    } else {
                        (7 - self.tools.leading_zeros() as u8).max(1)
                    };
                    self.gate.contacts(count);
                } else if matches!(
                    code,
                    K::BTN_LEFT | K::BTN_RIGHT | K::BTN_MIDDLE | K::BTN_SIDE | K::BTN_EXTRA
                ) {
                    if v == 1 {
                        self.gate.button();
                    }
                } else if code.0 < K::BTN_0.0 {
                    let edge = match v {
                        0 => EscapeEvent::Up,
                        1 => EscapeEvent::Down,
                        2 => EscapeEvent::Repeat,
                        _ => EscapeEvent::Malformed,
                    };
                    self.gate.key(code == K::KEY_ESC, edge);
                }
            }
            _ => (),
        }
        true
    }
}

fn spawn_evdev_monitor(monitor: Arc<Takeover>, devices: Arc<AtomicU64>) -> Option<JoinHandle<()>> {
    thread::Builder::new()
        .name("deskdive-wayland-evdev".into())
        .spawn(move || run_evdev_monitor(monitor, devices))
        .map_err(|e| eprintln!("Wayland takeover not armed: {e}"))
        .ok()
}

fn run_evdev_monitor(monitor: Arc<Takeover>, devices: Arc<AtomicU64>) {
    let mut active: HashMap<PathBuf, (u64, RawDevice, EvdevMonitorState)> = HashMap::new();
    let mut next_scan = Instant::now();
    let mut generation = 0;
    let mut warned = false;
    while !monitor.stop.load(Ordering::Acquire) {
        if Instant::now() >= next_scan {
            next_scan = Instant::now() + Duration::from_millis(500);
            let mut seen = HashMap::new();
            for entry in fs::read_dir("/dev/input").into_iter().flatten().flatten() {
                if !entry.file_name().as_encoded_bytes().starts_with(b"event") {
                    continue;
                }
                let path = entry.path();
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                seen.insert(path.clone(), meta.ino());
                if active
                    .get(&path)
                    .is_some_and(|(ino, ..)| *ino == meta.ino())
                {
                    continue;
                }
                let Ok(file) = OpenOptions::new()
                    .read(true)
                    .custom_flags(O_NONBLOCK | O_NOFOLLOW)
                    .open(&path)
                else {
                    continue;
                };
                if !file.metadata().is_ok_and(|f| f.ino() == meta.ino()) {
                    continue;
                }
                let Ok(dev) = RawDevice::from_fd(file.into()) else {
                    continue;
                };
                if dev.input_id().bus_type() == BusType::BUS_VIRTUAL {
                    continue;
                }
                let keys = dev.supported_keys().is_some_and(|keys| {
                    keys.contains(KeyCode::KEY_ESC)
                        || keys.contains(KeyCode::KEY_A)
                        || keys.contains(KeyCode::BTN_LEFT)
                });
                if !keys
                    && dev.supported_relative_axes().is_none()
                    && dev.supported_absolute_axes().is_none()
                {
                    continue;
                }
                generation += 1;
                let state = EvdevMonitorState {
                    gate: TakeoverGate::new(monitor.clone(), generation),
                    x: None,
                    y: None,
                    tools: 0,
                };
                active.insert(path, (meta.ino(), dev, state));
            }
            let old = active.len();
            active.retain(|path, (ino, ..)| seen.get(path) == Some(ino));
            if old != active.len() {
                generation += 1;
            }
        }
        let old = active.len();
        active.retain(|_, (_, device, state)| match device.fetch_events() {
            Ok(mut events) => events.all(|ev| state.handle(ev)),
            Err(e) => matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ),
        });
        if old != active.len() {
            generation += 1;
        }
        devices.store(
            if active.is_empty() { 0 } else { generation },
            Ordering::Release,
        );
        if active.is_empty() && !warned {
            eprintln!(
                "Wayland takeover not armed: no readable physical /dev/input/event* device; retrying"
            );
        }
        warned = active.is_empty();
        thread::sleep(Duration::from_millis(8));
    }
    devices.store(0, Ordering::Release);
}
