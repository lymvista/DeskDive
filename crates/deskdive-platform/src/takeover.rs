//! Shared physical input classification and synthetic input ownership.
use deskdive_core::{
    Action, DesktopInput, EscapeClassifier, EscapeEvent, HeldSet, InputCommand, InputOutcome,
    ReleaseOutcome, SessionClock, TakeoverDeadbandFilter, TakeoverEvent, TakeoverReceiver,
    TakeoverSender, TakeoverSource,
};
use std::hash::Hash;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::Instant;

#[cfg(not(target_os = "macos"))]
#[derive(Default)]
pub(crate) struct SyntheticWindow(AtomicU64);

#[cfg(not(target_os = "macos"))]
impl SyntheticWindow {
    pub(crate) fn arm(&self, now: u64) {
        self.0
            .fetch_max(now.saturating_add(45_000), Ordering::Release);
    }
    pub(crate) fn active(&self, now: u64) -> bool {
        now < self.0.load(Ordering::Acquire)
    }
}

pub(crate) struct Takeover {
    pub(crate) clock: SessionClock,
    pub(crate) tx: TakeoverSender,
    pub(crate) stop: AtomicBool,
    #[cfg(not(target_os = "macos"))]
    pub(crate) synthetic: SyntheticWindow,
    armed: AtomicBool,
    disarms: AtomicU64,
    pub(crate) interrupts: AtomicU64,
}

impl Takeover {
    pub(crate) fn new(clock: SessionClock) -> Arc<Self> {
        Arc::new(Self {
            clock,
            tx: TakeoverReceiver::channel(64).0,
            stop: AtomicBool::new(false),
            #[cfg(not(target_os = "macos"))]
            synthetic: SyntheticWindow::default(),
            armed: AtomicBool::new(true),
            disarms: AtomicU64::new(0),
            interrupts: AtomicU64::new(0),
        })
    }

    pub(crate) fn arm(&self, armed: bool) {
        self.armed.store(armed, Ordering::Release);
        if !armed {
            self.disarms.fetch_add(1, Ordering::AcqRel);
        }
    }
}

/// Each physical device generation starts with its own displacement and Escape history.
pub(crate) struct TakeoverGate {
    monitor: Arc<Takeover>,
    filter: TakeoverDeadbandFilter,
    escape: EscapeClassifier,
    generation: u64,
    disarms: u64,
}

impl TakeoverGate {
    pub(crate) fn new(monitor: Arc<Takeover>, generation: u64) -> Self {
        Self {
            monitor,
            filter: TakeoverDeadbandFilter::new(12),
            escape: EscapeClassifier::new(generation, 0),
            generation,
            disarms: 0,
        }
    }

    fn armed(&mut self) -> bool {
        let armed = self.monitor.armed.load(Ordering::Acquire);
        let disarms = self.monitor.disarms.load(Ordering::Acquire);
        if !armed || self.disarms != disarms {
            self.disarms = disarms;
            self.filter.reset();
        }
        armed
    }

    fn emit(&self, source: TakeoverSource, mono_us: u64) {
        self.monitor.interrupts.fetch_add(1, Ordering::AcqRel);
        let _ = self.monitor.tx.send(TakeoverEvent { mono_us, source });
    }

    pub(crate) fn key(&mut self, escape: bool, edge: EscapeEvent) {
        if self.escape.is_stopped() {
            return;
        }
        let now = self.monitor.clock.now_us();
        // Stop remains reachable while ordinary takeover is disarmed.
        if escape && self.escape.step(edge, now, true, (self.generation, 0)) {
            self.emit(TakeoverSource::Hotkey, now);
        } else if edge == EscapeEvent::Down && self.armed() {
            self.emit(TakeoverSource::Keyboard, now);
        }
    }

    pub(crate) fn button(&mut self) {
        if self.armed() {
            self.emit(TakeoverSource::Mouse, self.monitor.clock.now_us());
        }
    }

    pub(crate) fn absolute(&mut self, x: i32, y: i32, synthetic: bool) {
        if self.armed() {
            if synthetic {
                self.filter.reseed_abs_origin(x, y);
            } else if self.filter.on_abs_position(x, y) {
                self.button();
            }
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn relative(&mut self, dx: i32, dy: i32) {
        if self.armed() && self.filter.on_rel_motion(dx.into(), dy.into()) {
            self.button();
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn contacts(&mut self, count: u8) {
        self.filter.on_contact_change(count);
    }
}

pub(crate) const APPLIED: InputOutcome = InputOutcome::Applied {
    partial_count: None,
};

pub(crate) fn dispatch(
    input: &dyn DesktopInput,
    cmd: InputCommand,
    submit: impl FnOnce(InputCommand) -> Result<InputOutcome, String>,
) -> InputOutcome {
    match cmd.action {
        Action::Release => input.release_owned_holds().into_input_outcome(),
        Action::ReleaseAll => input.emergency_release().into_input_outcome(),
        Action::Wait { duration } => {
            std::thread::sleep(duration);
            APPLIED
        }
        Action::Inspect { .. } | Action::Annotate { .. } => APPLIED,
        _ => submit(cmd).unwrap_or_else(|reason| InputOutcome::Rejected { reason }),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) enum Press<K, B = deskdive_core::MouseButton> {
    Key(K),
    Button(B),
}

/// Even generations accept downs. An odd generation is draining the previous stack.
struct PressState<T> {
    down: Vec<T>,
    pending: u32,
    generation: u64,
}

/// Native calls never hold the ledger lock. Failed compensating ups stay owned for retry.
pub(crate) struct Holds<T> {
    state: Mutex<PressState<T>>,
    failed: HeldSet<T>,
}

impl<T> Default for Holds<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(PressState {
                down: Vec::new(),
                pending: 0,
                generation: 0,
            }),
            failed: HeldSet::default(),
        }
    }
}

impl<T: Copy + Eq + Hash> Holds<T> {
    fn state(&self) -> std::sync::MutexGuard<'_, PressState<T>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn unconfirmed(&self, input: T) {
        self.failed.insert(input);
    }

    pub(crate) fn edge(
        &self,
        input: T,
        down: bool,
        mut send: impl FnMut(bool) -> Result<(), String>,
    ) -> Result<(), String> {
        if !down {
            send(false)?;
            self.state().down.retain(|&item| item != input);
            return Ok(());
        }
        let generation = {
            let mut state = self.state();
            if state.generation % 2 != 0 {
                return Err("release in progress".into());
            }
            state.pending += 1;
            state.generation
        };
        let sent = send(true);
        let mut state = self.state();
        if sent.is_ok() && state.generation != generation {
            // A release crossed this DOWN. Only compensate after the DOWN actually landed.
            drop(state);
            let up = send(false);
            if up.is_err() {
                self.failed.insert(input);
            }
            self.state().pending -= 1;
            up?;
            return Err("input interrupted during press".into());
        }
        state.pending -= 1;
        sent?;
        if !state.down.contains(&input) {
            state.down.push(input);
        }
        Ok(())
    }

    pub(crate) fn len(&self) -> u32 {
        let state = self.state();
        self.failed
            .len()
            .saturating_add(state.down.len() as u32)
            .saturating_add(state.pending)
            .max(u32::from(state.generation % 2 != 0))
    }

    pub(crate) fn release(
        &self,
        started: Instant,
        mut up: impl FnMut(T) -> Result<(), String>,
    ) -> ReleaseOutcome {
        let down = {
            let mut state = self.state();
            if state.generation % 2 != 0 {
                return ReleaseOutcome::elapsed_since(
                    started,
                    1,
                    Some("release in progress".into()),
                );
            }
            state.generation = state.generation.wrapping_add(1);
            std::mem::take(&mut state.down)
        };
        let mut error = None;
        for item in down.into_iter().rev().chain(self.failed.drain()) {
            if let Err(reason) = up(item) {
                self.failed.insert(item);
                error.get_or_insert(reason);
            }
        }
        let mut state = self.state();
        state.generation = state.generation.wrapping_add(1);
        drop(state);
        ReleaseOutcome::elapsed_since(started, self.len(), error)
    }
}
