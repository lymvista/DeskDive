use deskdive_core::{
    Action, DesktopInput, InputCommand, InputOutcome, LogicalEffectId, Owner, PressEdgeState,
    ReleaseOutcome,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::time::{Duration, Instant};

/// A deadline belongs to the successful DOWN, independent of the batch or HUD.
/// Native release never waits for the Owner lock.
pub struct HoldExpiry {
    input: Option<Arc<dyn DesktopInput>>,
    active: Arc<AtomicU64>,
    completed: Arc<Mutex<Vec<(LogicalEffectId, ReleaseOutcome)>>>,
}

impl HoldExpiry {
    pub fn new(input: Option<Arc<dyn DesktopInput>>) -> Self {
        Self {
            input,
            active: Arc::default(),
            completed: Arc::default(),
        }
    }

    pub fn inject(
        &self,
        cmd: InputCommand,
        notify: impl FnOnce() + Send + 'static,
    ) -> InputOutcome {
        let id = cmd.effect_id;
        let release = cmd.action.is_safety_release();
        let duration = match cmd.action {
            Action::Hold { duration_ms, .. } => Some(Duration::from_millis(duration_ms)),
            _ => None,
        };
        let result = match &self.input {
            Some(input) => input.inject(cmd),
            None => InputOutcome::Uncertain {
                reason: "imported session has no live input port".into(),
            },
        };
        if matches!(result, InputOutcome::Applied { .. }) {
            if release {
                self.active.store(0, Ordering::Release);
            } else if let Some(duration) = duration {
                self.arm(id, Instant::now() + duration, notify);
            }
        }
        result
    }

    fn arm(&self, id: LogicalEffectId, deadline: Instant, notify: impl FnOnce() + Send + 'static) {
        self.active.store(id.0, Ordering::Release);
        let active = self.active.clone();
        let completed = self.completed.clone();
        let input = self.input.clone();
        tokio::spawn(async move {
            tokio::time::sleep_until(deadline).await;
            let result = tokio::task::spawn_blocking(move || {
                active
                    .compare_exchange(id.0, 0, Ordering::AcqRel, Ordering::Acquire)
                    .ok()?;
                Some(input.map_or(ReleaseOutcome::FIXTURE_OK, |port| {
                    port.release_owned_holds()
                }))
            })
            .await
            .unwrap_or_else(|e| Some(ReleaseOutcome::join_failed("hold expiry release", e)));
            if let Some(outcome) = result {
                completed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((id, outcome));
                notify();
            }
        });
    }

    pub fn drain(&self, owner: &mut Owner) {
        let mut receipts = self.completed.lock().unwrap_or_else(|e| e.into_inner());
        for (id, outcome) in receipts.drain(..) {
            if owner.active_press_effect() == Some(id)
                && owner.press_edge == PressEdgeState::Sending
            {
                owner.handle(deskdive_core::OwnerEvent::DownLanded { effect_id: id });
            }
            owner.expire_hold(id);
            owner.settle_matched_emergency_release(Some(id), outcome);
        }
    }

    pub fn emergency_release(&self) -> ReleaseOutcome {
        self.active.store(0, Ordering::Release);
        self.input
            .as_ref()
            .map_or(ReleaseOutcome::FIXTURE_OK, |input| {
                input.emergency_release()
            })
    }
}

impl Drop for HoldExpiry {
    fn drop(&mut self) {
        if self.active.swap(0, Ordering::AcqRel) != 0
            && let Some(input) = &self.input
        {
            input.release_owned_holds();
        }
    }
}
