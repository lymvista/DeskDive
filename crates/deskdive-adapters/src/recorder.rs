//! System `ffmpeg` recorder via `ffmpeg-sidecar 2.7.1`.
//!
//! Strictly invokes an already-installed system `ffmpeg` binary — NEVER downloads
//! third-party binaries at runtime.

use ffmpeg_sidecar::command::FfmpegCommand;
use ffmpeg_sidecar::paths::ffmpeg_path;
use serde::Serialize;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};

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
    child: Child,
    stdin: Option<ChildStdin>,
    output_path: PathBuf,
    ffmpeg_bin: String,
    frames_written: u64,
}

impl DesktopRecorder {
    /// Spawns system `ffmpeg` expecting concatenated JPEG frames on stdin (`image2pipe`).
    pub fn start(output_path: PathBuf, fps: u32) -> io::Result<Self> {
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

        let fps_str = fps.max(1).to_string();
        let mut ff = FfmpegCommand::new();
        ff.hide_banner()
            .overwrite()
            .args([
                "-f",
                "image2pipe",
                "-vcodec",
                "mjpeg",
                "-framerate",
                &fps_str,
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
                "+faststart",
            ])
            .output(&output_path);

        let cmd = ff.as_inner_mut();
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take();

        Ok(Self {
            child,
            stdin,
            output_path,
            ffmpeg_bin: probe.path,
            frames_written: 0,
        })
    }

    pub fn write_jpeg_frame(&mut self, jpeg_bytes: &[u8]) -> io::Result<()> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "recorder stdin already closed",
            ));
        };
        stdin.write_all(jpeg_bytes)?;
        self.frames_written += 1;
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<RecordResult> {
        drop(self.stdin.take());
        let output = self.child.wait_with_output()?;
        if !output.status.success() {
            let err_tail = String::from_utf8_lossy(&output.stderr);
            return Err(io::Error::other(format!(
                "ffmpeg exited with {}: {}",
                output.status,
                err_tail.trim()
            )));
        }
        let meta = fs::metadata(&self.output_path)?;
        if meta.len() == 0 {
            return Err(io::Error::other("recorded MP4 file is empty"));
        }
        Ok(RecordResult {
            output_path: self.output_path.display().to_string(),
            frames_written: self.frames_written,
            file_bytes: meta.len(),
            ffmpeg_path: self.ffmpeg_bin,
        })
    }
}

pub fn output_file_nonempty(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}
