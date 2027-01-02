//! System `ffmpeg` recorder via `ffmpeg-sidecar 2.7.1`.
//!
//! Strictly invokes an already-installed system `ffmpeg` binary — NEVER downloads
//! third-party binaries at runtime.

use ffmpeg_sidecar::command::FfmpegCommand;
use ffmpeg_sidecar::paths::ffmpeg_path;
use serde::Serialize;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, JoinHandle};

#[derive(Clone, Debug, Serialize)]
pub struct FfmpegProbe {
    pub available: bool,
    pub path: String,
    pub version_line: Option<String>,
}

/// Probes system `ffmpeg` availability without downloading anything.
pub fn probe_system_ffmpeg() -> FfmpegProbe {
    let bin = ffmpeg_path();
    let bin_str = bin.display().to_string();
    let mut cmd = std::process::Command::new(&bin);
    cmd.arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    match cmd.output() {
        Ok(out) if out.status.success() => {
            let line = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .map(|s| s.trim().to_string());
            FfmpegProbe {
                available: true,
                path: bin_str,
                version_line: line,
            }
        }
        _ => FfmpegProbe {
            available: false,
            path: bin_str,
            version_line: None,
        },
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct RecordResult {
    pub output_path: String,
    pub frames_written: u64,
    pub file_bytes: u64,
    pub ffmpeg_path: String,
}

/// Streaming MJPEG-pipe -> H.264 MP4 recorder backed by system `ffmpeg`.
pub struct DesktopRecorder {
    stdin: ChildStdin,
    stderr: JoinHandle<io::Result<Vec<u8>>>,
    pending: Option<PendingRecording>,
    output_path: PathBuf,
    ffmpeg_bin: String,
    frames_written: u64,
}

struct PendingRecording {
    path: PathBuf,
    child: Option<Child>,
}

impl Drop for PendingRecording {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Err(e) = fs::remove_file(&self.path) {
            tracing::warn!(kind = ?e.kind(), "could not clean up temporary recording");
        }
    }
}

fn drain_stderr(mut pipe: impl Read) -> io::Result<Vec<u8>> {
    let mut buf = [0; 4096];
    let mut tail = Vec::with_capacity(buf.len());
    loop {
        let n = match pipe.read(&mut buf) {
            Ok(0) => return Ok(tail),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        tail.drain(..(tail.len() + n).saturating_sub(buf.len()));
        tail.extend_from_slice(&buf[..n]);
    }
}

fn pid_is_dead(pid: u32) -> bool {
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        !Path::new("/proc").join(pid.to_string()).exists()
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        let Ok(pid_i32) = i32::try_from(pid) else {
            return false;
        };
        unsafe { kill(pid_i32, 0) == -1 && io::Error::last_os_error().raw_os_error() == Some(3) }
    }
    #[cfg(windows)]
    {
        unsafe extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
            fn GetExitCodeProcess(handle: isize, exit_code: *mut u32) -> i32;
            fn CloseHandle(handle: isize) -> i32;
        }
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle == 0 {
            // ERROR_INVALID_PARAMETER (87) means no process with that PID exists.
            return io::Error::last_os_error().raw_os_error() == Some(87);
        }
        let mut code = STILL_ACTIVE;
        let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
        unsafe {
            let _ = CloseHandle(handle);
        }
        ok != 0 && code != STILL_ACTIVE
    }
}

fn is_owned_temp_recording(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    if meta.len() == 0 {
        return true;
    }
    let mut header = [0u8; 8];
    fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut header))
        .is_ok()
        && &header[4..8] == b"ftyp"
}

fn sweep_stale_temp_recordings(output_path: &Path) {
    let parent = output_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let Some(stem) = output_path.file_stem().and_then(|n| n.to_str()) else {
        return;
    };
    let prefix = format!("{stem}.deskdive-rec.");
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(rest) = name_str
            .strip_prefix(&prefix)
            .and_then(|s| s.strip_suffix(".tmp"))
        else {
            continue;
        };
        let Some((pid_str, seq_str)) = rest.split_once('.') else {
            continue;
        };
        if seq_str.is_empty() || !seq_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if !pid_is_dead(pid) {
            continue;
        }
        let path = entry.path();
        if is_owned_temp_recording(&path) {
            let _ = fs::remove_file(&path);
        }
    }
}

impl DesktopRecorder {
    /// Spawns system `ffmpeg` expecting concatenated JPEG frames on stdin (`image2pipe`).
    pub fn start(output_path: PathBuf, fps: u32) -> io::Result<Self> {
        if output_path.symlink_metadata().is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "recording target already exists",
            ));
        }
        let probe = probe_system_ffmpeg();
        if !probe.available {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "system `ffmpeg` binary not found (`{}`); install ffmpeg on PATH before recording",
                    probe.path
                ),
            ));
        }

        if let Some(parent) = output_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        sweep_stale_temp_recordings(&output_path);

        static SEQ: AtomicU64 = AtomicU64::new(0);
        let stem = output_path
            .file_stem()
            .and_then(|n| n.to_str())
            .unwrap_or("recording");
        let parent_dir = output_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let (path, file) = loop {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = parent_dir.join(format!(
                "{stem}.deskdive-rec.{}.{seq}.tmp",
                std::process::id()
            ));
            match fs::File::create_new(&path) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                result => break (path, result?),
            }
        };
        let mut pending = PendingRecording { path, child: None };

        // Keep the exclusively created file open. Fragmented MP4 needs no output seek.
        let mut ff = FfmpegCommand::new();
        ff.hide_banner()
            .no_overwrite()
            .args([
                "-f",
                "image2pipe",
                "-vcodec",
                "mjpeg",
                "-framerate",
                &fps.max(1).to_string(),
            ])
            .input("-")
            .args([
                "-vf",
                "scale=trunc(iw/2)*2:trunc(ih/2)*2",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-pix_fmt",
                "yuv420p",
                "-movflags",
                "+frag_keyframe+delay_moov",
                "-f",
                "mp4",
            ])
            .output("pipe:1");
        let child = pending
            .child
            .insert(ff.as_inner_mut().stdout(file).spawn()?);
        let stdin = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
        let pipe = child.stderr.take().ok_or(io::ErrorKind::BrokenPipe)?;
        Ok(Self {
            stdin,
            stderr: thread::Builder::new().spawn(move || drain_stderr(pipe))?,
            pending: Some(pending),
            output_path,
            ffmpeg_bin: probe.path,
            frames_written: 0,
        })
    }

    pub fn write_jpeg_frame(&mut self, jpeg_bytes: &[u8]) -> io::Result<()> {
        self.stdin.write_all(jpeg_bytes).inspect_err(|_| {
            self.pending = None;
        })?;
        self.frames_written += 1;
        Ok(())
    }

    pub fn finish(self) -> io::Result<RecordResult> {
        drop(self.stdin);
        let mut pending = self.pending.ok_or(io::ErrorKind::BrokenPipe)?;
        let status = pending
            .child
            .as_mut()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .wait()?;
        pending.child = None;
        let tail = self
            .stderr
            .join()
            .map_err(|_| io::Error::other("ffmpeg stderr reader panicked"))??;
        if !status.success() {
            return Err(io::Error::other(format!(
                "ffmpeg exited with {status}: {}",
                String::from_utf8_lossy(&tail).trim()
            )));
        }
        let meta = fs::metadata(&pending.path)?;
        if meta.len() == 0 {
            return Err(io::Error::other("recorded MP4 file is empty"));
        }
        fs::hard_link(&pending.path, &self.output_path)?;
        Ok(RecordResult {
            output_path: self.output_path.display().to_string(),
            frames_written: self.frames_written,
            file_bytes: meta.len(),
            ffmpeg_path: self.ffmpeg_bin,
        })
    }
}
