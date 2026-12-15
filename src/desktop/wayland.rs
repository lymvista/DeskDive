//! Optional, capture-only Wayland path for compositors offering screencopy
//! via grim. No global input capabilities are assumed in a Wayland session.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::*;

#[derive(Clone)]
pub struct WaylandDesktop {
    core: Arc<DesktopCore>,
    bounds: Arc<Mutex<Rect>>,
}

pub fn connect() -> Result<Arc<dyn DesktopBackend>, DesktopError> {
    Ok(Arc::new(WaylandDesktop::new()?))
}

/// A healthy capture takes well under a second. Anything this slow means a
/// wedged compositor, and waiting longer would hang `doctor` and the session.
const GRIM_TIMEOUT: Duration = Duration::from_secs(10);

/// Runs `command` to completion, but never longer than `timeout`. On timeout
/// the child is killed and reaped, so nothing is left running or defunct.
fn output_within(
    command: &mut std::process::Command,
    timeout: Duration,
) -> std::io::Result<std::process::Output> {
    use std::io::Read;
    use std::process::Stdio;

    // Drain both pipes on their own threads. A PNG is megabytes, and a full
    // pipe would block the child forever.
    fn drain(mut pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            bytes
        })
    }

    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = drain(child.stdout.take().expect("stdout is piped"));
    let stderr = drain(child.stderr.take().expect("stderr is piped"));

    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    Ok(std::process::Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

fn frame() -> Result<RgbaImage, DesktopError> {
    let output = output_within(
        std::process::Command::new("grim").args(["-t", "png", "-"]),
        GRIM_TIMEOUT,
    )
    .map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => DesktopError::Unavailable(
            "screen capture on Wayland needs `grim`. Install it with your package manager \
             (pacman -S grim, apt install grim, dnf install grim)"
                .into(),
        ),
        std::io::ErrorKind::TimedOut => DesktopError::Unavailable(format!(
            "grim did not answer within {}s. The compositor may be unresponsive",
            GRIM_TIMEOUT.as_secs()
        )),
        _ => DesktopError::Unavailable(format!("grim: {e}")),
    })?;
    if !output.status.success() {
        return Err(DesktopError::Unavailable(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    image::load_from_memory_with_format(&output.stdout, image::ImageFormat::Png)
        .map(|img| img.into_rgba8())
        .map_err(|e| DesktopError::Backend(e.to_string()))
}

fn extent(frame: &RgbaImage) -> Rect {
    Rect {
        x: 0,
        y: 0,
        width: frame.width(),
        height: frame.height(),
    }
}

fn unavailable() -> DesktopError {
    DesktopError::Unavailable("Wayland input".into())
}

impl WaylandDesktop {
    pub fn new() -> Result<Self, DesktopError> {
        Ok(Self {
            core: Arc::default(),
            bounds: Arc::new(Mutex::new(extent(&frame()?))),
        })
    }
}

impl Driver for WaylandDesktop {
    fn core(&self) -> &DesktopCore {
        &self.core
    }

    fn monitors(&self) -> Result<Vec<MonitorInfo>, DesktopError> {
        Ok(vec![MonitorInfo {
            id: "wayland".into(),
            bounds: *self.bounds.lock().unwrap(),
            scale_factor: 1.0,
            primary: true,
        }])
    }
    fn capture(&self, _: Rect) -> Result<RgbaImage, DesktopError> {
        let image = frame()?;
        *self.bounds.lock().unwrap() = extent(&image);
        Ok(image)
    }
    fn active_window(&self) -> Result<Option<WindowInfo>, DesktopError> {
        Ok(None)
    }
    fn pointer(&self) -> Result<Option<(i32, i32, bool, bool)>, DesktopError> {
        Ok(None)
    }
    fn move_to(&self, _: i32, _: i32) -> Result<(), DesktopError> {
        Err(unavailable())
    }
    fn button(&self, _: MouseButton, _: bool) -> Result<(), DesktopError> {
        Err(unavailable())
    }
    fn wheel(&self, _: i32) -> Result<(), DesktopError> {
        Err(unavailable())
    }
    fn key(&self, _: &str, _: bool) -> Result<(), DesktopError> {
        Err(unavailable())
    }
    async fn type_text(&self, _: &str) -> Result<(), DesktopError> {
        Err(unavailable())
    }
    fn input_events(&self) -> BoxStream<'static, Result<InputEvent, DesktopError>> {
        // No physical input monitoring is claimed, so there is nothing to report.
        // An error here would end the whole session, including observation.
        Box::pin(futures::stream::pending())
    }
    fn caps(&self) -> Capabilities {
        Capabilities {
            capture: true,
            ..Capabilities::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use futures::{FutureExt, StreamExt};

    use super::*;

    /// Built directly, so no `grim` or compositor is needed.
    fn desktop() -> WaylandDesktop {
        WaylandDesktop {
            core: Arc::default(),
            bounds: Arc::new(Mutex::new(Rect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            })),
        }
    }

    #[test]
    fn an_observation_only_session_reports_no_input_events_instead_of_failing() {
        // The control owner ends the session on any error from this stream.
        assert!(desktop().input_events().next().now_or_never().is_none());
    }

    #[test]
    fn a_command_that_never_answers_is_stopped_instead_of_waited_out() {
        let mut command = std::process::Command::new("sleep");
        command.arg("60");
        let started = Instant::now();
        let error = output_within(&mut command, Duration::from_millis(200)).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// Children of this process that are dead but not yet waited for.
    fn zombie_children() -> usize {
        let me = std::process::id().to_string();
        std::fs::read_dir("/proc")
            .unwrap()
            .flatten()
            .filter_map(|entry| std::fs::read_to_string(entry.path().join("stat")).ok())
            .filter(|stat| {
                // Format: "pid (name) state ppid ...". The name may contain
                // spaces, so split after its closing parenthesis.
                let mut rest = stat.rsplit_once(')').unwrap().1.split_whitespace();
                let (state, ppid) = (rest.next(), rest.next());
                state == Some("Z") && ppid == Some(me.as_str())
            })
            .count()
    }

    #[test]
    fn a_timed_out_child_is_killed_and_reaped() {
        let mut command = std::process::Command::new("sleep");
        command.arg("61.375");
        let _ = output_within(&mut command, Duration::from_millis(200));
        // Other tests briefly leave zombies before they reap them. Only one
        // that never goes away is a leak.
        let deadline = Instant::now() + Duration::from_secs(3);
        while zombie_children() > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(zombie_children(), 0, "the timed-out child must be reaped");
    }

    #[test]
    fn a_finished_command_returns_all_of_its_output() {
        // Larger than a pipe buffer (64 KiB), so undrained pipes would deadlock.
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "head -c 300000 /dev/zero; echo oops >&2; exit 3"]);
        let output = output_within(&mut command, Duration::from_secs(10)).unwrap();
        assert_eq!(output.stdout.len(), 300_000);
        assert_eq!(output.stderr, b"oops\n");
        assert_eq!(output.status.code(), Some(3));
    }

    #[test]
    fn a_missing_command_is_reported_as_not_found() {
        let mut command = std::process::Command::new("deskdive-no-such-tool");
        let error = output_within(&mut command, Duration::from_secs(1)).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn only_capture_is_claimed() {
        let caps = desktop().caps();
        assert!(caps.capture);
        assert!(!caps.input_injection && !caps.physical_input_monitoring);
        assert!(!caps.capture_exclusion);
    }
}
