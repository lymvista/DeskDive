use deskdive_core::{
    AudioOrigin, Blackboard, DuplexControl, DuplexFeedItem, EncodedImage, HOT_MAX_AUDIO_SECS,
    HOT_MAX_RAW_BYTES, HOT_MAX_RAW_FRAMES, HotFrameMeta, MemoryAttachment, MemoryMatch,
    MemoryRecord, MemorySearchQuery, Observation, OmniTimeline, PinnedAnchor, PlaybackFact,
    PromptBlock, PromptProjection, SessionClock, SummaryView,
};
use rusqlite::{Connection, OptionalExtension, params, types::Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use thiserror::Error;

const DEFAULT_MAX_WARM_KEYFRAMES: usize = 64;
const DEFAULT_MAX_SEMANTIC_DIFFS: usize = 64;
const DEFAULT_SEARCH_LIMIT: usize = 50;
static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Errors returned by concrete 3-tier [`Memory`] operations.
#[derive(Debug, Error)]
pub enum MemoryError {
    #[error("memory I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("memory database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("memory writer thread stopped")]
    WorkerStopped,
    #[error("invalid memory argument: {0}")]
    InvalidArgument(String),
    #[error("media sha256 mismatch: expected {expected}, actual {actual}")]
    ChecksumMismatch { expected: String, actual: String },
}

/// Computes standard FIPS 180-4 SHA-256 digest bytes.
pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// Computes lowercase hex SHA-256 string.
pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(sha256_bytes(data))
}

/// Raw frame retained in the bounded [`HotTier`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotRawFrame {
    pub meta: HotFrameMeta,
    pub pixels: Vec<u8>,
}

/// Origin-tagged audio PCM16 chunk retained in the bounded [`HotTier`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotAudioChunk {
    pub origin: AudioOrigin,
    pub sample_rate_hz: u32,
    pub start_mono_us: u64,
    pub end_mono_us: u64,
    pub samples: Vec<i16>,
}

#[derive(Clone, Debug, Default)]
struct AudioWindow {
    chunks: VecDeque<HotAudioChunk>,
    pcm_us: u64,
}

/// Bounded short-lived Hot Tier (`<= 3` raw frames, `<= 96 MiB` stride*height, `<= 3 s` PCM/source,
/// `1` latest `Observation` per duplex route).
#[derive(Clone, Debug, Default)]
pub struct HotTier {
    frames: VecDeque<HotRawFrame>,
    audio_by_origin: HashMap<AudioOrigin, AudioWindow>,
    latest_observations: HashMap<String, Observation>,
}

impl HotTier {
    pub fn new() -> Self {
        Self::default()
    }

    /// Pushes a raw frame and evicts oldest frames to enforce `<= 3` frames and `<= 96 MiB`
    /// charging at least `row_stride * height` per allocation. Returns evicted frame metadata.
    pub fn push_raw_frame(&mut self, frame: HotRawFrame) -> Vec<HotFrameMeta> {
        let mut evicted = Vec::new();
        self.frames.push_back(frame);
        while (self.frames.len() > HOT_MAX_RAW_FRAMES
            || self.total_frame_bytes() > HOT_MAX_RAW_BYTES)
            && let Some(old) = self.frames.pop_front()
        {
            evicted.push(old.meta);
        }
        evicted
    }

    /// Bound both the time span and PCM duration independently for each origin.
    pub fn push_audio(&mut self, mut chunk: HotAudioChunk) {
        if chunk.sample_rate_hz == 0
            || chunk.samples.is_empty()
            || chunk.start_mono_us > chunk.end_mono_us
        {
            return;
        }
        let max_us = HOT_MAX_AUDIO_SECS * 1_000_000;
        let max_samples =
            (HOT_MAX_AUDIO_SECS as usize).saturating_mul(chunk.sample_rate_hz as usize);
        let cutoff = chunk.end_mono_us.saturating_sub(max_us);
        if chunk.samples.len() > max_samples {
            chunk.samples = chunk.samples.split_off(chunk.samples.len() - max_samples);
            chunk.start_mono_us = cutoff;
        }
        chunk.start_mono_us = chunk.start_mono_us.max(cutoff);
        let AudioWindow { chunks, pcm_us } = self.audio_by_origin.entry(chunk.origin).or_default();
        if chunks
            .back()
            .is_some_and(|last| last.end_mono_us > chunk.end_mono_us)
        {
            return;
        }
        let duration = |c: &HotAudioChunk| {
            (c.samples.len() as u64 * 1_000_000).div_ceil(u64::from(c.sample_rate_hz))
        };
        // Keep start times ordered when a longer chunk subsumes earlier chunks.
        while let Some(old) = chunks.pop_back_if(|old| old.start_mono_us > chunk.start_mono_us) {
            *pcm_us -= duration(&old);
        }
        *pcm_us += duration(&chunk);
        chunks.push_back(chunk);
        while let Some(old) =
            chunks.pop_front_if(|old| old.start_mono_us < cutoff || *pcm_us > max_us)
        {
            *pcm_us -= duration(&old);
        }
    }

    /// Retains at most `1` latest [`Observation`] per duplex route key.
    pub fn set_latest_observation(&mut self, route_key: impl Into<String>, obs: Observation) {
        self.latest_observations.insert(route_key.into(), obs);
    }

    pub fn latest_observation(&self, route_key: &str) -> Option<&Observation> {
        self.latest_observations.get(route_key)
    }

    pub fn frames(&self) -> &VecDeque<HotRawFrame> {
        &self.frames
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn total_frame_bytes(&self) -> usize {
        self.frames.iter().fold(0usize, |total, frame| {
            total.saturating_add(frame.meta.byte_len().max(frame.pixels.capacity()))
        })
    }

    pub fn audio_chunks(&self, origin: AudioOrigin) -> Vec<HotAudioChunk> {
        self.audio_by_origin
            .get(&origin)
            .map(|q| q.chunks.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn audio_duration_us(&self, origin: AudioOrigin) -> u64 {
        let Some(AudioWindow { chunks, .. }) = self.audio_by_origin.get(&origin) else {
            return 0;
        };
        match (chunks.front(), chunks.back()) {
            (Some(first), Some(last)) => last.end_mono_us.saturating_sub(first.start_mono_us),
            _ => 0,
        }
    }

    pub fn audio_origins(&self) -> Vec<AudioOrigin> {
        self.audio_by_origin.keys().copied().collect()
    }
}

/// Deduplicated encoded keyframe retained in [`WarmTier`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WarmKeyframe {
    pub observation_id: u64,
    pub mono_us: u64,
    pub dhash: u64,
    pub image: Arc<EncodedImage>,
}

/// Recent semantic diff summary retained in [`WarmTier`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemanticDiffRecord {
    pub mono_us: u64,
    pub app_id: Option<String>,
    pub summary: String,
}

/// Active-session Warm Tier storing deduped keyframes, honest playback facts,
/// blackboard, pinned anchors, and prefix-stable committed turns.
#[derive(Clone, Debug)]
pub struct WarmTier {
    max_keyframes: usize,
    keyframes: VecDeque<WarmKeyframe>,
    shared_instructions: Vec<PromptBlock>,
    tool_definitions_block: Option<PromptBlock>,
    committed_turns: Vec<PromptBlock>,
    prompt_epoch: u64,
    pub blackboard: Blackboard,
    pub pinned_anchors: Vec<PinnedAnchor>,
    pub playback_facts: Vec<PlaybackFact>,
    semantic_diffs: VecDeque<SemanticDiffRecord>,
    handoff_digest: Option<String>,
}

impl Default for WarmTier {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_WARM_KEYFRAMES)
    }
}

impl WarmTier {
    pub fn new(max_keyframes: usize) -> Self {
        Self {
            max_keyframes: max_keyframes.max(1),
            keyframes: VecDeque::new(),
            shared_instructions: Vec::new(),
            tool_definitions_block: None,
            committed_turns: Vec::new(),
            prompt_epoch: 0,
            blackboard: Blackboard::default(),
            pinned_anchors: Vec::new(),
            playback_facts: Vec::new(),
            semantic_diffs: VecDeque::new(),
            handoff_digest: None,
        }
    }

    pub fn set_shared_instructions(&mut self, blocks: Vec<PromptBlock>) {
        self.shared_instructions = blocks;
    }

    pub fn set_tool_definitions_block(&mut self, block: Option<PromptBlock>) {
        self.tool_definitions_block = block;
    }

    /// Retains a deduplicated keyframe (`Arc<EncodedImage>` keyed by `sha256`).
    /// Returns `true` if newly inserted, `false` if duplicate.
    pub fn retain_keyframe(
        &mut self,
        observation_id: u64,
        mono_us: u64,
        dhash: u64,
        image: Arc<EncodedImage>,
    ) -> bool {
        if self
            .keyframes
            .iter()
            .any(|kf| kf.image.sha256 == image.sha256)
        {
            return false;
        }
        if self.keyframes.len() >= self.max_keyframes {
            self.keyframes.pop_front();
        }
        self.keyframes.push_back(WarmKeyframe {
            observation_id,
            mono_us,
            dhash,
            image,
        });
        true
    }

    pub fn keyframes(&self) -> &VecDeque<WarmKeyframe> {
        &self.keyframes
    }

    pub fn commit_turn(&mut self, block: PromptBlock) {
        self.committed_turns.push(block);
    }

    pub fn committed_turns(&self) -> &[PromptBlock] {
        &self.committed_turns
    }

    /// Explicit capacity rollover: rotates committed turns while preserving
    /// `pinned_anchors`, `blackboard`, `playback_facts`, and timeline history.
    pub fn rollover_context(&mut self) {
        self.prompt_epoch = self.prompt_epoch.saturating_add(1);
        self.committed_turns.clear();
    }

    pub fn prompt_epoch(&self) -> u64 {
        self.prompt_epoch
    }

    pub fn add_pinned_anchor(&mut self, anchor: PinnedAnchor) {
        self.pinned_anchors.push(anchor);
    }

    pub fn update_blackboard(&mut self, blackboard: Blackboard) {
        self.blackboard = blackboard;
    }

    /// Records a [`PlaybackFact`] preserving `aligned_text` honestly without proportional slicing.
    pub fn record_playback(&mut self, fact: PlaybackFact) {
        self.playback_facts.push(fact);
    }

    pub fn record_semantic_diff(&mut self, mono_us: u64, app_id: Option<String>, summary: String) {
        if self.semantic_diffs.len() >= DEFAULT_MAX_SEMANTIC_DIFFS {
            self.semantic_diffs.pop_front();
        }
        self.semantic_diffs.push_back(SemanticDiffRecord {
            mono_us,
            app_id,
            summary,
        });
    }

    pub fn set_handoff_digest(&mut self, digest: Option<String>) {
        self.handoff_digest = digest;
    }

    /// Turn Projector: places shared instructions, tool definitions, pinned anchors,
    /// and immutable committed turns before `route_suffix`.
    pub fn turn_projection(&self, route_suffix: Vec<PromptBlock>) -> PromptProjection {
        let mut shared_prefix = Vec::with_capacity(
            self.shared_instructions.len()
                + usize::from(self.tool_definitions_block.is_some())
                + usize::from(!self.pinned_anchors.is_empty())
                + self.committed_turns.len(),
        );
        shared_prefix.extend(self.shared_instructions.iter().cloned());
        if let Some(tools) = &self.tool_definitions_block {
            shared_prefix.push(tools.clone());
        }
        if !self.pinned_anchors.is_empty() {
            let text = self
                .pinned_anchors
                .iter()
                .map(|a| format!("- {}: {}", a.key, a.value))
                .collect::<Vec<_>>()
                .join("\n");
            shared_prefix.push(PromptBlock {
                label: "pinned_anchors".to_string(),
                text,
                image: None,
            });
        }
        shared_prefix.extend(self.committed_turns.iter().cloned());

        PromptProjection {
            shared_prefix,
            route_suffix,
            epoch: self.prompt_epoch,
        }
    }

    /// Duplex Feed projection delivering latest observation, semantic diffs, and handoff state
    /// without re-executing committed `LogicalEffect`s.
    pub fn duplex_feed(
        &self,
        hot: &HotTier,
        route_key: &str,
        timeline: &OmniTimeline,
    ) -> Vec<DuplexFeedItem> {
        let mut items = Vec::new();
        if let Some(digest) = &self.handoff_digest {
            items.push(DuplexFeedItem::Control(DuplexControl::HandoffDigest(
                digest.clone(),
            )));
        }
        if let Some(obs) = hot
            .latest_observation(route_key)
            .or_else(|| timeline.latest_observation())
        {
            items.push(DuplexFeedItem::Observation(obs.clone()));
        }
        for diff in &self.semantic_diffs {
            items.push(DuplexFeedItem::SemanticDiff {
                app_id: diff.app_id.clone(),
                summary: diff.summary.clone(),
                mono_us: diff.mono_us,
            });
        }
        items
    }

    /// Summary View projection for text reasoning and Stdio MCP.
    pub fn summary_view(&self, timeline: &OmniTimeline) -> SummaryView {
        let recent_events = timeline
            .entries
            .iter()
            .rev()
            .take(16)
            .rev()
            .map(|entry| format!("[seq:{}] {:?}", entry.commit_seq, entry.kind))
            .collect();
        let recent_playback = self
            .playback_facts
            .iter()
            .rev()
            .take(8)
            .rev()
            .cloned()
            .collect();
        SummaryView {
            blackboard: self.blackboard.clone(),
            pinned_anchors: self.pinned_anchors.clone(),
            recent_playback,
            recent_events,
            latest_observation_id: timeline.latest_observation().map(|o| o.id),
            latest_keyframe_sha256: self.keyframes.back().map(|k| k.image.sha256.clone()),
        }
    }
}

enum DbCommand {
    RecordEvent {
        record: MemoryRecord,
        reply: mpsc::Sender<Result<i64, MemoryError>>,
    },
    RecordEventWithAttachment {
        record: MemoryRecord,
        attachment: MemoryAttachment,
        reply: mpsc::Sender<Result<(i64, MemoryAttachment), MemoryError>>,
    },
    Search {
        query: MemorySearchQuery,
        reply: mpsc::Sender<Result<Vec<MemoryMatch>, MemoryError>>,
    },
    SearchByDhash {
        target_dhash: [u8; 8],
        max_hamming: u32,
        limit: usize,
        reply: mpsc::Sender<Result<Vec<MemoryMatch>, MemoryError>>,
    },
    UserVersion {
        reply: mpsc::Sender<Result<u32, MemoryError>>,
    },
    TableNames {
        reply: mpsc::Sender<Result<Vec<String>, MemoryError>>,
    },
    Shutdown,
}

/// Durable Cold Tier backed by a single writer thread on bundled SQLite (`rusqlite 0.44.0`)
/// with FTS5 `trigram` + `< 3`-char `LIKE` fallback and content-addressed `media/<sha256>.jpg`.
pub struct ColdTier {
    media_dir: PathBuf,
    tx: mpsc::Sender<DbCommand>,
    write_failed: AtomicBool,
    worker: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ColdTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ColdTier")
            .field("media_dir", &self.media_dir)
            .finish()
    }
}

impl Drop for ColdTier {
    fn drop(&mut self) {
        let _ = self.tx.send(DbCommand::Shutdown);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl ColdTier {
    /// Opens a durable file-backed Cold Tier under `data_dir` (`memory.db` + `media/`).
    pub fn open(data_dir: impl AsRef<Path>) -> Result<Self, MemoryError> {
        let data_dir = data_dir.as_ref();
        fs::create_dir_all(data_dir)?;
        let media_dir = data_dir.join("media");
        fs::create_dir_all(&media_dir)?;
        let db_path = data_dir.join("memory.db");
        Self::spawn_worker(Some(db_path), media_dir)
    }

    /// Opens an in-memory SQLite Cold Tier paired with `media_dir` for content-addressed images.
    pub fn open_in_memory(media_dir: impl AsRef<Path>) -> Result<Self, MemoryError> {
        let media_dir = media_dir.as_ref().to_path_buf();
        fs::create_dir_all(&media_dir)?;
        Self::spawn_worker(None, media_dir)
    }

    fn spawn_worker(db_path: Option<PathBuf>, media_dir: PathBuf) -> Result<Self, MemoryError> {
        let (tx, rx) = mpsc::channel::<DbCommand>();
        let (init_tx, init_rx) = mpsc::channel::<Result<(), MemoryError>>();

        let worker = thread::Builder::new()
            .name("deskdive-memory-writer".to_string())
            .spawn(move || {
                let conn_res = match &db_path {
                    Some(path) => Connection::open(path),
                    None => Connection::open_in_memory(),
                };
                let mut conn = match conn_res {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = init_tx.send(Err(MemoryError::Sqlite(e)));
                        return;
                    }
                };
                if let Err(e) = init_schema(&conn, db_path.is_some()) {
                    let _ = init_tx.send(Err(e));
                    return;
                }
                let _ = init_tx.send(Ok(()));

                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        DbCommand::RecordEvent { record, reply } => {
                            let _ = reply.send(insert_event(&mut conn, &record));
                        }
                        DbCommand::RecordEventWithAttachment {
                            record,
                            attachment,
                            reply,
                        } => {
                            let _ = reply.send(insert_event_with_attachment(
                                &mut conn,
                                &record,
                                &attachment,
                            ));
                        }
                        DbCommand::Search { query, reply } => {
                            let _ = reply.send(query_events(&conn, &query));
                        }
                        DbCommand::SearchByDhash {
                            target_dhash,
                            max_hamming,
                            limit,
                            reply,
                        } => {
                            let _ =
                                reply.send(query_by_dhash(&conn, target_dhash, max_hamming, limit));
                        }
                        DbCommand::UserVersion { reply } => {
                            let res = conn
                                .query_row("PRAGMA user_version;", [], |row| row.get::<_, u32>(0))
                                .map_err(MemoryError::Sqlite);
                            let _ = reply.send(res);
                        }
                        DbCommand::TableNames { reply } => {
                            let res = query_table_names(&conn);
                            let _ = reply.send(res);
                        }
                        DbCommand::Shutdown => break,
                    }
                }
            })?;

        init_rx.recv().map_err(|_| MemoryError::WorkerStopped)??;

        Ok(Self {
            media_dir,
            tx,
            worker: Some(worker),
            write_failed: AtomicBool::new(false),
        })
    }

    pub fn media_dir(&self) -> &Path {
        &self.media_dir
    }

    pub fn media_path(&self, sha256: &str) -> PathBuf {
        self.media_dir.join(format!("{sha256}.jpg"))
    }

    /// Stays set after a storage failure, even if a later write succeeds.
    pub fn is_write_failed(&self) -> bool {
        self.write_failed.load(Ordering::Relaxed)
    }

    fn track_write<T>(&self, result: Result<T, MemoryError>) -> Result<T, MemoryError> {
        result.inspect_err(|_| self.write_failed.store(true, Ordering::Relaxed))
    }

    fn request<T>(
        &self,
        build: impl FnOnce(mpsc::Sender<Result<T, MemoryError>>) -> DbCommand,
    ) -> Result<T, MemoryError> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(build(reply))
            .map_err(|_| MemoryError::WorkerStopped)?;
        rx.recv().map_err(|_| MemoryError::WorkerStopped)?
    }

    pub fn record_event(&self, record: &MemoryRecord) -> Result<i64, MemoryError> {
        self.track_write(self.request(|reply| DbCommand::RecordEvent {
            record: record.clone(),
            reply,
        }))
    }

    /// Persists `image.bytes` atomically to `media/<sha256>.jpg` BEFORE committing the SQLite
    /// `events` + `attachments` transaction. If writing the media file fails, no DB row is committed.
    pub fn record_event_with_media(
        &self,
        record: &MemoryRecord,
        image: &EncodedImage,
        dhash: [u8; 8],
    ) -> Result<(i64, MemoryAttachment), MemoryError> {
        if image.bytes.is_empty() {
            return Err(MemoryError::InvalidArgument(
                "cannot persist empty encoded image".to_string(),
            ));
        }
        let actual_sha = sha256_hex(&image.bytes);
        if !image.sha256.is_empty() && image.sha256 != actual_sha {
            return Err(MemoryError::ChecksumMismatch {
                expected: image.sha256.clone(),
                actual: actual_sha,
            });
        }

        // Write-before-commit: flush media file atomically before SQLite transaction starts.
        let target_path = self.media_path(&actual_sha);
        if !target_path.is_file() {
            self.track_write(write_file_atomic(&target_path, &image.bytes))?;
        }

        let attachment = MemoryAttachment {
            id: None,
            event_id: 0,
            sha256: actual_sha,
            mime: image.mime.clone(),
            width: image.width,
            height: image.height,
            dhash,
        };
        self.track_write(self.request(|reply| DbCommand::RecordEventWithAttachment {
            record: record.clone(),
            attachment,
            reply,
        }))
    }

    pub fn search(&self, query: &MemorySearchQuery) -> Result<Vec<MemoryMatch>, MemoryError> {
        self.request(|reply| DbCommand::Search {
            query: query.clone(),
            reply,
        })
    }

    pub fn search_by_dhash(
        &self,
        target_dhash: [u8; 8],
        max_hamming: u32,
        limit: usize,
    ) -> Result<Vec<MemoryMatch>, MemoryError> {
        self.request(|reply| DbCommand::SearchByDhash {
            target_dhash,
            max_hamming,
            limit,
            reply,
        })
    }

    pub fn schema_user_version(&self) -> Result<u32, MemoryError> {
        self.request(|reply| DbCommand::UserVersion { reply })
    }

    pub fn table_names(&self) -> Result<Vec<String>, MemoryError> {
        self.request(|reply| DbCommand::TableNames { reply })
    }
}

fn write_file_atomic(target: &Path, bytes: &[u8]) -> Result<(), MemoryError> {
    let parent = target.parent().ok_or_else(|| {
        MemoryError::InvalidArgument("target path has no parent directory".to_string())
    })?;
    fs::create_dir_all(parent)?;
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("blob");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
    let mut f = File::create_new(&tmp_path)?;
    let write_res = f.write_all(bytes).and_then(|()| f.sync_all());
    drop(f);
    if let Err(err) = write_res.and_then(|()| fs::rename(&tmp_path, target)) {
        let _ = fs::remove_file(&tmp_path);
        return Err(MemoryError::Io(err));
    }
    Ok(())
}

const SCHEMA_SQL: &str = "
    BEGIN;
    CREATE TABLE IF NOT EXISTS events (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, mono_us INTEGER NOT NULL, wall_ms INTEGER NOT NULL, kind TEXT NOT NULL, origin TEXT NOT NULL, app_id TEXT, text TEXT NOT NULL, payload_json TEXT NOT NULL);
    CREATE INDEX IF NOT EXISTS idx_events_mono ON events(mono_us); CREATE INDEX IF NOT EXISTS idx_events_origin ON events(origin); CREATE INDEX IF NOT EXISTS idx_events_app_id ON events(app_id);
    CREATE VIRTUAL TABLE IF NOT EXISTS events_fts USING fts5(text, content='events', content_rowid='id', tokenize='trigram');
    CREATE TRIGGER IF NOT EXISTS events_ai AFTER INSERT ON events BEGIN
        INSERT INTO events_fts(rowid, text) VALUES (new.id, new.text);
    END;
    CREATE TRIGGER IF NOT EXISTS events_ad AFTER DELETE ON events BEGIN
        INSERT INTO events_fts(events_fts, rowid, text) VALUES ('delete', old.id, old.text);
    END;
    CREATE TRIGGER IF NOT EXISTS events_au AFTER UPDATE ON events BEGIN
        INSERT INTO events_fts(events_fts, rowid, text) VALUES ('delete', old.id, old.text);
        INSERT INTO events_fts(rowid, text) VALUES (new.id, new.text);
    END;
    CREATE TABLE IF NOT EXISTS attachments (id INTEGER PRIMARY KEY AUTOINCREMENT, event_id INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE, sha256 TEXT NOT NULL, mime TEXT NOT NULL, width INTEGER NOT NULL, height INTEGER NOT NULL, dhash BLOB NOT NULL);
    CREATE INDEX IF NOT EXISTS idx_attachments_event ON attachments(event_id); CREATE INDEX IF NOT EXISTS idx_attachments_sha256 ON attachments(sha256);
    PRAGMA user_version = 1; COMMIT;
";

fn init_schema(conn: &Connection, file_backed: bool) -> Result<(), MemoryError> {
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    if file_backed {
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL;")?;
    }
    let user_version: u32 = conn.query_row("PRAGMA user_version;", [], |row| row.get(0))?;
    if user_version == 0 {
        conn.execute_batch(SCHEMA_SQL)?;
    }
    Ok(())
}

fn origin_to_str(origin: AudioOrigin) -> &'static str {
    match origin {
        AudioOrigin::None => "none",
        AudioOrigin::Operator => "operator",
        AudioOrigin::World => "world",
        AudioOrigin::Reply => "reply",
        AudioOrigin::Mixed => "mixed",
    }
}

fn str_to_origin(raw: &str) -> AudioOrigin {
    match raw {
        "operator" => AudioOrigin::Operator,
        "world" => AudioOrigin::World,
        "reply" => AudioOrigin::Reply,
        "mixed" => AudioOrigin::Mixed,
        _ => AudioOrigin::None,
    }
}

fn insert_event(conn: &mut Connection, record: &MemoryRecord) -> Result<i64, MemoryError> {
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO events (session_id, mono_us, wall_ms, kind, origin, app_id, text, payload_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            record.session_id,
            i64::try_from(record.mono_us).unwrap_or(i64::MAX),
            record.wall_ms,
            record.kind,
            origin_to_str(record.origin),
            record.app_id,
            record.text,
            record.payload_json,
        ],
    )?;
    let event_id = tx.last_insert_rowid();
    tx.commit()?;
    Ok(event_id)
}

fn insert_event_with_attachment(
    conn: &mut Connection,
    record: &MemoryRecord,
    attachment: &MemoryAttachment,
) -> Result<(i64, MemoryAttachment), MemoryError> {
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO events (session_id, mono_us, wall_ms, kind, origin, app_id, text, payload_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            record.session_id,
            i64::try_from(record.mono_us).unwrap_or(i64::MAX),
            record.wall_ms,
            record.kind,
            origin_to_str(record.origin),
            record.app_id,
            record.text,
            record.payload_json,
        ],
    )?;
    let event_id = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO attachments (event_id, sha256, mime, width, height, dhash)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            event_id,
            attachment.sha256,
            attachment.mime,
            i64::from(attachment.width),
            i64::from(attachment.height),
            attachment.dhash.as_slice(),
        ],
    )?;
    let att_id = tx.last_insert_rowid();
    tx.commit()?;
    let mut stored = attachment.clone();
    stored.id = Some(att_id);
    stored.event_id = event_id;
    Ok((event_id, stored))
}

fn load_attachments(
    conn: &Connection,
    event_id: i64,
) -> Result<Vec<MemoryAttachment>, MemoryError> {
    let mut stmt = conn.prepare(
        "SELECT id, event_id, sha256, mime, width, height, dhash
         FROM attachments
         WHERE event_id = ?1
         ORDER BY id ASC",
    )?;
    let rows = stmt.query_map([event_id], |row| {
        let blob: Vec<u8> = row.get(6)?;
        let mut dhash = [0u8; 8];
        if blob.len() == 8 {
            dhash.copy_from_slice(&blob);
        }
        Ok(MemoryAttachment {
            id: Some(row.get(0)?),
            event_id: row.get(1)?,
            sha256: row.get(2)?,
            mime: row.get(3)?,
            width: row_u32(row, 4)?,
            height: row_u32(row, 5)?,
            dhash,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn row_u32(row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<u32> {
    Ok(u32::try_from(row.get::<_, i64>(idx)?).unwrap_or(0))
}

fn row_u64(row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<u64> {
    Ok(u64::try_from(row.get::<_, i64>(idx)?).unwrap_or(0))
}

fn read_event_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryRecord> {
    let origin_str: String = row.get(5)?;
    Ok(MemoryRecord {
        id: Some(row.get(0)?),
        session_id: row.get(1)?,
        mono_us: row_u64(row, 2)?,
        wall_ms: row.get(3)?,
        kind: row.get(4)?,
        origin: str_to_origin(&origin_str),
        app_id: row.get(6)?,
        text: row.get(7)?,
        payload_json: row.get(8)?,
    })
}

fn query_events(
    conn: &Connection,
    query: &MemorySearchQuery,
) -> Result<Vec<MemoryMatch>, MemoryError> {
    let mut sql = String::from(
        "SELECT e.id, e.session_id, e.mono_us, e.wall_ms, e.kind, e.origin, e.app_id, e.text, e.payload_json
         FROM events e ",
    );
    let mut conditions: Vec<String> = Vec::new();
    let mut bind_values: Vec<Value> = Vec::new();

    if let Some(raw_text) = query.text.as_deref() {
        let trimmed = raw_text.trim();
        if !trimmed.is_empty() {
            let char_count = trimmed.chars().count();
            if char_count >= 3 {
                sql.push_str("JOIN events_fts f ON f.rowid = e.id ");
                let escaped_phrase = format!("\"{}\"", trimmed.replace('"', "\"\""));
                bind_values.push(Value::Text(escaped_phrase));
                conditions.push(format!("f.text MATCH ?{}", bind_values.len()));
            } else {
                let escaped_like = trimmed
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_");
                bind_values.push(Value::Text(format!("%{escaped_like}%")));
                conditions.push(format!("e.text LIKE ?{} ESCAPE '\\'", bind_values.len()));
            }
        }
    }

    if let Some(origin) = query.origin {
        bind_values.push(Value::Text(origin_to_str(origin).to_string()));
        conditions.push(format!("e.origin = ?{}", bind_values.len()));
    }
    if let Some(app_id) = &query.app_id {
        bind_values.push(Value::Text(app_id.clone()));
        conditions.push(format!("e.app_id = ?{}", bind_values.len()));
    }
    if let Some(since) = query.since_mono_us {
        bind_values.push(Value::Integer(i64::try_from(since).unwrap_or(i64::MAX)));
        conditions.push(format!("e.mono_us >= ?{}", bind_values.len()));
    }
    if let Some(until) = query.until_mono_us {
        bind_values.push(Value::Integer(i64::try_from(until).unwrap_or(i64::MAX)));
        conditions.push(format!("e.mono_us <= ?{}", bind_values.len()));
    }
    if let Some(has_att) = query.has_attachment {
        if has_att {
            conditions
                .push("EXISTS (SELECT 1 FROM attachments a WHERE a.event_id = e.id)".to_string());
        } else {
            conditions.push(
                "NOT EXISTS (SELECT 1 FROM attachments a WHERE a.event_id = e.id)".to_string(),
            );
        }
    }

    if !conditions.is_empty() {
        sql.push_str("WHERE ");
        sql.push_str(&conditions.join(" AND "));
        sql.push(' ');
    }

    let limit = if query.limit == 0 {
        DEFAULT_SEARCH_LIMIT
    } else {
        query.limit
    };
    bind_values.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
    sql.push_str(&format!(
        "ORDER BY e.mono_us DESC, e.id DESC LIMIT ?{}",
        bind_values.len()
    ));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(bind_values), read_event_row)?;
    let mut matches = Vec::new();
    for row in rows {
        let record = row?;
        let event_id = record.id.unwrap_or_default();
        let attachments = load_attachments(conn, event_id)?;
        matches.push(MemoryMatch {
            record,
            attachments,
        });
    }
    Ok(matches)
}

fn query_by_dhash(
    conn: &Connection,
    target_dhash: [u8; 8],
    max_hamming: u32,
    limit: usize,
) -> Result<Vec<MemoryMatch>, MemoryError> {
    let target_u64 = u64::from_be_bytes(target_dhash);
    let mut stmt = conn.prepare(
        "SELECT a.event_id, a.dhash, e.mono_us
         FROM attachments a
         JOIN events e ON e.id = a.event_id
         ORDER BY e.mono_us DESC, e.id DESC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, Vec<u8>>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })?;

    let mut best_by_event: HashMap<i64, (u32, i64)> = HashMap::new();
    for row in rows {
        let (event_id, blob, mono_us) = row?;
        if blob.len() != 8 {
            continue;
        }
        let mut arr = [0u8; 8];
        arr.copy_from_slice(&blob);
        let dist = (u64::from_be_bytes(arr) ^ target_u64).count_ones();
        if dist <= max_hamming {
            best_by_event
                .entry(event_id)
                .and_modify(|entry| {
                    if dist < entry.0 {
                        entry.0 = dist;
                    }
                })
                .or_insert((dist, mono_us));
        }
    }

    let mut ranked: Vec<(i64, u32, i64)> = best_by_event
        .into_iter()
        .map(|(eid, (dist, mono))| (eid, dist, mono))
        .collect();
    ranked.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| b.2.cmp(&a.2)));
    let cap = if limit == 0 {
        DEFAULT_SEARCH_LIMIT
    } else {
        limit
    };
    ranked.truncate(cap);

    let mut out = Vec::with_capacity(ranked.len());
    let mut event_stmt = conn.prepare(
        "SELECT id, session_id, mono_us, wall_ms, kind, origin, app_id, text, payload_json
         FROM events WHERE id = ?1",
    )?;
    for (event_id, _, _) in ranked {
        if let Some(record) = event_stmt
            .query_row([event_id], read_event_row)
            .optional()?
        {
            let attachments = load_attachments(conn, event_id)?;
            out.push(MemoryMatch {
                record,
                attachments,
            });
        }
    }
    Ok(out)
}

fn query_table_names(conn: &Connection) -> Result<Vec<String>, MemoryError> {
    let mut stmt = conn.prepare(
        "SELECT name FROM sqlite_master WHERE type IN ('table', 'view') ORDER BY name ASC",
    )?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut names = Vec::new();
    for row in rows {
        names.push(row?);
    }
    Ok(names)
}

/// Loads human-editable `<config_dir>/memory.md`, returning empty string if absent.
pub fn load_durable_memory(path: &Path) -> Result<String, MemoryError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(MemoryError::Io(err)),
    }
}

/// Atomically saves human-editable `<config_dir>/memory.md`.
pub fn save_durable_memory(path: &Path, content: &str) -> Result<(), MemoryError> {
    write_file_atomic(path, content.as_bytes())
}

/// Appends a note line atomically to `<config_dir>/memory.md`.
pub fn append_durable_memory(path: &Path, note: &str) -> Result<(), MemoryError> {
    let mut existing = load_durable_memory(path)?;
    if !existing.is_empty() && !existing.ends_with('\n') {
        existing.push('\n');
    }
    existing.push_str(note);
    if !existing.ends_with('\n') {
        existing.push('\n');
    }
    save_durable_memory(path, &existing)
}

/// Concrete deep module unifying [`SessionClock`], [`HotTier`], [`WarmTier`],
/// [`ColdTier`], and human-editable `memory.md`.
#[derive(Debug)]
pub struct Memory {
    pub clock: SessionClock,
    pub hot: HotTier,
    pub warm: WarmTier,
    pub cold: ColdTier,
    pub durable_path: PathBuf,
}

impl Memory {
    pub fn open(
        data_dir: impl AsRef<Path>,
        durable_path: impl AsRef<Path>,
        origin_wall_ms: i64,
    ) -> Result<Self, MemoryError> {
        Ok(Self {
            clock: SessionClock::new(origin_wall_ms),
            hot: HotTier::new(),
            warm: WarmTier::default(),
            cold: ColdTier::open(data_dir)?,
            durable_path: durable_path.as_ref().to_path_buf(),
        })
    }

    pub fn open_in_memory(
        media_dir: impl AsRef<Path>,
        durable_path: impl AsRef<Path>,
        origin_wall_ms: i64,
    ) -> Result<Self, MemoryError> {
        Ok(Self {
            clock: SessionClock::new(origin_wall_ms),
            hot: HotTier::new(),
            warm: WarmTier::default(),
            cold: ColdTier::open_in_memory(media_dir)?,
            durable_path: durable_path.as_ref().to_path_buf(),
        })
    }

    pub fn load_durable(&self) -> Result<String, MemoryError> {
        load_durable_memory(&self.durable_path)
    }

    pub fn save_durable(&self, content: &str) -> Result<(), MemoryError> {
        self.cold
            .track_write(save_durable_memory(&self.durable_path, content))
    }

    pub fn append_durable(&self, note: &str) -> Result<(), MemoryError> {
        self.cold
            .track_write(append_durable_memory(&self.durable_path, note))
    }

    pub fn turn_projection(&self, route_suffix: Vec<PromptBlock>) -> PromptProjection {
        self.warm.turn_projection(route_suffix)
    }

    pub fn duplex_feed(&self, route_key: &str, timeline: &OmniTimeline) -> Vec<DuplexFeedItem> {
        self.warm.duplex_feed(&self.hot, route_key, timeline)
    }

    pub fn summary_view(&self, timeline: &OmniTimeline) -> SummaryView {
        self.warm.summary_view(timeline)
    }
}
