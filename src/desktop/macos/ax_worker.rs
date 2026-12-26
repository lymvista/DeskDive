//! Keep blocking AX calls off both the capture pool and the async executor.
use super::{DesktopError, protected::ProtectedEntryReason};
use crate::subprocess::{HelperKind, STATELESS_TIMEOUT};
use std::time::Duration;
use tokio::{
    sync::{Mutex, oneshot},
    time::{Instant, sleep, timeout_at},
};

// This is the escalation boundary for a supervised SemanticSnapshot / SemanticEntry
// helper if the Aqua permanent-hang test fails. No CF objects cross this boundary.
pub(crate) async fn native<T: Send + 'static>(
    slot: &'static Mutex<()>,
    kind: HelperKind,
    query: impl FnOnce() -> Result<T, DesktopError> + Send + 'static,
) -> Result<T, DesktopError> {
    let guard = slot
        .try_lock()
        .map_err(|_| DesktopError::Unavailable("AX worker busy".into()))?;
    let (reply, result) = oneshot::channel();
    std::thread::Builder::new()
        .name(format!("AX {kind:?}"))
        .spawn(move || {
            let sample = query();
            drop(guard);
            let _ = reply.send(sample);
        })
        .map_err(|e| DesktopError::Backend(e.to_string()))?;
    result
        .await
        .map_err(|_| DesktopError::Backend("AX worker stopped".into()))?
}

// A stale NSWorkspace sample may be overruled only by a timely positive
// match. A hung application retains this slot, never the capture pool.
pub(crate) async fn confirm_frontmost(
    expected: i32,
    query: impl FnOnce() -> Option<i32> + Send + 'static,
) -> bool {
    static FOCUS: Mutex<()> = Mutex::const_new(());
    let deadline = Instant::now() + Duration::from_millis(150);
    let task = native(&FOCUS, HelperKind::SemanticSnapshot, move || Ok(query()));
    matches!(timeout_at(deadline, task).await, Ok(Ok(Some(pid)))
        if pid == expected && Instant::now() < deadline)
}

// Only root acquisition can return a retryable failure. Busy slots, worker
// errors, exclusions and a completed (even partial) traversal are terminal.
pub(crate) async fn retry_snapshot<T, F>(
    budget: Duration,
    mut attempt: impl FnMut(Instant) -> F,
) -> Result<T, DesktopError>
where
    F: Future<Output = Result<Result<T, ProtectedEntryReason>, DesktopError>>,
{
    const EARLY: Duration = Duration::from_millis(80);
    const DELAY: Duration = Duration::from_millis(20);
    let start = Instant::now();
    let deadline = start + budget.min(STATELESS_TIMEOUT);
    let timed_out = || DesktopError::Unavailable("AX snapshot timed out".into());
    let sample = timeout_at(deadline, async {
        if Instant::now() >= deadline {
            return Err(timed_out());
        }
        let first = attempt(deadline).await?;
        if matches!(first, Err(ProtectedEntryReason::CannotComplete))
            && start.elapsed() <= EARLY
            && Instant::now() + DELAY < deadline
        {
            // Dropping the caller during this delay cannot launch another AX thread.
            sleep(DELAY).await;
            if Instant::now() >= deadline {
                return Err(timed_out());
            }
            attempt(deadline).await
        } else {
            Ok(first)
        }
    })
    .await
    .map_err(|_| timed_out())??;
    // Tokio may poll a simultaneously-ready result before its timer.
    if Instant::now() >= deadline {
        return Err(timed_out());
    }
    sample.map_err(|_| DesktopError::Unavailable("AX focused window unavailable".into()))
}

#[tokio::test]
async fn foreground_confirmation_is_bounded_and_does_not_replace_a_stalled_worker() {
    assert!(confirm_frontmost(42, || Some(42)).await);
    assert!(!confirm_frontmost(42, || Some(41)).await);
    assert!(!confirm_frontmost(42, || None).await);
    let (release, blocked) = std::sync::mpsc::channel();
    let (finished, done) = oneshot::channel();
    assert!(
        !confirm_frontmost(42, move || {
            let _ = blocked.recv_timeout(Duration::from_secs(2));
            let _ = finished.send(());
            Some(42)
        })
        .await
    );
    assert!(!confirm_frontmost(42, || Some(42)).await);
    release.send(()).unwrap();
    done.await.unwrap();
}
