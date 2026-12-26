//! Keep the in-progress movie and its final name on the same filesystem.

use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use super::{RecordingError, RecordingErrorCode};
use crate::config::RecordingSettings;

pub struct RecordingFile {
    dir: PathBuf,
    stem: String,
    temp: PathBuf,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CleanupSummary {
    pub removed_files: usize,
    pub removed_bytes: u64,
}

#[derive(Debug)]
struct ManagedRecording {
    path: PathBuf,
    file_name: String,
    utc_secs: u64,
    suffix: u32,
    size: u64,
}

fn io_error(error: io::Error) -> RecordingError {
    let code = match error.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => RecordingErrorCode::DiskFull,
        io::ErrorKind::PermissionDenied => RecordingErrorCode::PermissionDenied,
        _ => RecordingErrorCode::IoError,
    };
    RecordingError::new(code, error.to_string())
}

fn is_leap(year: u64) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

fn month_lengths(year: u64) -> [u64; 12] {
    let feb = if is_leap(year) { 29 } else { 28 };
    [31, feb, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
}

fn timestamp(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let mut days = secs / 86_400;
    let mut year = 1970;
    loop {
        let length = if is_leap(year) { 366 } else { 365 };
        if days < length {
            break;
        }
        days -= length;
        year += 1;
    }
    let mut month = 1;
    for length in month_lengths(year) {
        if days < length {
            break;
        }
        days -= length;
        month += 1;
    }
    format!(
        "{year:04}{month:02}{:02}-{:02}{:02}{:02}",
        days + 1,
        secs / 3600 % 24,
        secs / 60 % 60,
        secs % 60
    )
}

fn parse_digits(s: &str) -> Option<u64> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok())?
}

/// Parses `deskdive-YYYYMMDD-HHMMSS.mp4` or `deskdive-YYYYMMDD-HHMMSS-<N>.mp4` (`N >= 2`)
/// into `(utc_unix_seconds, collision_index)` where the base file has index `1`.
pub fn parse_managed_recording_name(name: &str) -> Option<(u64, u32)> {
    let rest = name.strip_prefix("deskdive-")?.strip_suffix(".mp4")?;
    if rest.len() < 15 || !rest.is_ascii() || rest.as_bytes()[8] != b'-' {
        return None;
    }
    let (s, tail) = rest.split_at(15);
    let y = parse_digits(&s[0..4])?;
    let m = usize::try_from(parse_digits(&s[4..6])?).ok()?;
    let d = parse_digits(&s[6..8])?;
    let (h, min, sec) = (
        parse_digits(&s[9..11])?,
        parse_digits(&s[11..13])?,
        parse_digits(&s[13..15])?,
    );
    let lengths = month_lengths(y);
    if y < 1970
        || !(1..=12).contains(&m)
        || d == 0
        || d > lengths[m - 1]
        || h > 23
        || min > 59
        || sec > 59
    {
        return None;
    }
    let suffix = if tail.is_empty() {
        1
    } else {
        let num = tail.strip_prefix('-')?;
        if num.starts_with('0') {
            return None;
        }
        u32::try_from(parse_digits(num)?).ok().filter(|&n| n >= 2)?
    };
    let yr_days = (1970..y).try_fold(0u64, |acc, yr| {
        acc.checked_add(if is_leap(yr) { 366 } else { 365 })
    })?;
    let mo_days: u64 = lengths[..m - 1].iter().sum();
    let utc = yr_days
        .checked_add(mo_days)?
        .checked_add(d - 1)?
        .checked_mul(86_400)?
        .checked_add(h * 3_600 + min * 60 + sec)?;
    Some((utc, suffix))
}

fn delete_managed(
    rec: &ManagedRecording,
    summary: &mut CleanupSummary,
    total: &mut u64,
) -> Result<(), RecordingError> {
    match fs::remove_file(&rec.path) {
        Ok(()) => {
            summary.removed_files += 1;
            summary.removed_bytes = summary.removed_bytes.saturating_add(rec.size);
            *total = total.saturating_sub(rec.size);
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_error(err)),
    }
}

fn prune_recordings(
    dir: &Path,
    settings: &RecordingSettings,
    now: SystemTime,
    protected: Option<&Path>,
) -> Result<CleanupSummary, RecordingError> {
    if !settings.auto_cleanup {
        return Ok(CleanupSummary::default());
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(CleanupSummary::default()),
        Err(err) => return Err(io_error(err)),
    };
    let (mut total, mut managed) = (0u64, Vec::new());
    for entry in entries {
        let entry = entry.map_err(io_error)?;
        let path = entry.path();
        let sym = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(io_error(err)),
        };
        if sym.file_type().is_file() {
            total = total.saturating_add(sym.len());
            if let Some(name) = entry.file_name().to_str()
                && let Some((utc_secs, suffix)) = parse_managed_recording_name(name)
            {
                managed.push(ManagedRecording {
                    path,
                    file_name: name.to_owned(),
                    utc_secs,
                    suffix,
                    size: sym.len(),
                });
            }
        } else if let Ok(meta) = entry.metadata()
            && meta.is_file()
        {
            total = total.saturating_add(meta.len());
        }
    }
    managed.sort_by(|a, b| {
        (a.utc_secs, a.suffix, &a.file_name).cmp(&(b.utc_secs, b.suffix, &b.file_name))
    });

    let now_secs = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let max_age = settings.max_age_hours.map(|h| h.saturating_mul(3_600));
    let cap = settings
        .max_disk_mb
        .map(|mb| mb.saturating_mul(1024 * 1024));
    let is_protected = |p: &Path| settings.max_files != Some(0) && protected == Some(p);
    let mut summary = CleanupSummary::default();

    let mut kept = Vec::with_capacity(managed.len());
    for rec in managed {
        if !is_protected(&rec.path)
            && max_age.is_some_and(|lim| rec.utc_secs <= now_secs && now_secs - rec.utc_secs >= lim)
        {
            delete_managed(&rec, &mut summary, &mut total)?;
        } else {
            kept.push(rec);
        }
    }
    let mut drop_n = settings
        .max_files
        .map_or(0, |k| kept.len().saturating_sub(k as usize));
    for rec in kept {
        let over_cap = cap.is_some_and(|lim| total >= lim);
        if (drop_n > 0 || over_cap) && !is_protected(&rec.path) {
            delete_managed(&rec, &mut summary, &mut total)?;
            drop_n = drop_n.saturating_sub(1);
        }
    }
    Ok(summary)
}

/// Runs opt-in automatic cleanup on completed DeskDive-managed recordings in `dir`.
pub fn cleanup_recordings(
    dir: &Path,
    settings: &RecordingSettings,
    now: SystemTime,
) -> Result<CleanupSummary, RecordingError> {
    prune_recordings(dir, settings, now, None)
}

impl RecordingFile {
    pub fn prepare(settings: &RecordingSettings, time: SystemTime) -> Result<Self, RecordingError> {
        let dir = settings.resolved_dir().ok_or_else(|| {
            RecordingError::new(
                RecordingErrorCode::IoError,
                "No recording directory configured",
            )
        })?;
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(&dir).map_err(io_error)?;
        let stem = format!("deskdive-{}", timestamp(time));
        let temp = dir.join(format!(".{stem}-{}.part.mp4", std::process::id()));
        let file = Self { dir, stem, temp };
        if settings.auto_cleanup {
            prune_recordings(&file.dir, settings, time, None)?;
        }
        file.check_limit(settings.max_disk_mb)?;
        // Probe write access without leaving an existing destination for native writers.
        File::create_new(&file.temp).map_err(io_error)?;
        fs::remove_file(&file.temp).map_err(io_error)?;
        Ok(file)
    }

    pub fn temp_path(&self) -> &Path {
        &self.temp
    }

    /// Prunes older completed DeskDive-managed recordings without touching this active session.
    pub fn cleanup(
        &self,
        settings: &RecordingSettings,
        now: SystemTime,
    ) -> Result<CleanupSummary, RecordingError> {
        prune_recordings(&self.dir, settings, now, None)
    }

    /// The part file and native sidecars are regular files in this same directory.
    pub fn check_limit(&self, max_disk_mb: Option<u64>) -> Result<(), RecordingError> {
        let Some(mb) = max_disk_mb else { return Ok(()) };
        let mut total = 0u64;
        for entry in fs::read_dir(&self.dir).map_err(io_error)? {
            let metadata = entry.and_then(|e| e.metadata()).map_err(io_error)?;
            if metadata.is_file() {
                total = total.saturating_add(metadata.len());
            }
        }
        if total >= mb.saturating_mul(1024 * 1024) {
            return Err(RecordingError::new(
                RecordingErrorCode::DiskFull,
                "Recording directory has reached its disk limit",
            ));
        }
        Ok(())
    }

    pub fn finalize(self) -> Result<PathBuf, RecordingError> {
        File::options()
            .write(true)
            .open(&self.temp)
            .and_then(|file| file.sync_all())
            .map_err(io_error)?;
        let mut path = self.dir.join(format!("{}.mp4", self.stem));
        let mut suffix = 2;
        while path.try_exists().map_err(io_error)? {
            path = self.dir.join(format!("{}-{suffix}.mp4", self.stem));
            suffix += 1;
        }
        fs::rename(&self.temp, &path).map_err(io_error)?;
        #[cfg(unix)]
        let _ = File::open(&self.dir).and_then(|dir| dir.sync_all());
        Ok(path)
    }

    /// Atomically publishes the recording and applies opt-in retention cleanup.
    /// Returns `Ok(None)` when `auto_cleanup` with `max_files = Some(0)` discards it immediately.
    pub fn finalize_with_cleanup(
        self,
        settings: &RecordingSettings,
        now: SystemTime,
    ) -> Result<Option<PathBuf>, RecordingError> {
        let dir = self.dir.clone();
        let path = self.finalize()?;
        if !settings.auto_cleanup {
            return Ok(Some(path));
        }
        if settings.max_files == Some(0) {
            prune_recordings(&dir, settings, now, None)?;
            return Ok(None);
        }
        prune_recordings(&dir, settings, now, Some(&path))?;
        Ok(Some(path))
    }
}
