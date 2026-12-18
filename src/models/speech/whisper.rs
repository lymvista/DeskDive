//! Local faster-whisper transcription. One utterance of 16 kHz PCM is piped
//! into a Python helper that runs faster-whisper and prints the transcript,
//! mirroring the arecord/aplay shell-out pattern of the audio backend. No API
//! key or server is required; the model is loaded from the local cache.
use std::path::PathBuf;
use std::process::Stdio;

use futures::future::BoxFuture;
use tokio::io::AsyncWriteExt;

use super::gate::{Backend, Gate};
use super::{Ctx, Input, ModelError, Output, Pcm, ProfileConfig, Speech, SpeechEvent};
use crate::models::brain::transport::Events;

#[derive(Clone)]
pub(super) struct LocalWhisper {
    gate: Gate<Whisper>,
}

#[derive(Clone)]
struct Whisper {
    script: PathBuf,
    model: String,
    language: Option<String>,
}

impl LocalWhisper {
    pub fn new(profile: &ProfileConfig) -> Result<Self, ModelError> {
        let script = profile
            .endpoint
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(default_script);
        if !script.is_file() {
            return Err(ModelError::Config(format!(
                "Local whisper script not found: {}",
                script.display()
            )));
        }
        let model = profile
            .model
            .clone()
            .unwrap_or_else(|| "small".into());
        let language = std::env::var("DESKDIVE_STT_LANGUAGE")
            .ok()
            .filter(|value| !value.trim().is_empty());
        Ok(Self {
            gate: Gate::new(Whisper {
                script,
                model,
                language,
            }),
        })
    }
}

fn default_script() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join(".config").join("deskdive").join("stt.py")
}

impl Backend for Whisper {
    fn transcribe<'a>(
        &'a self,
        pcm: &'a [i16],
        events: &'a Events<SpeechEvent>,
    ) -> BoxFuture<'a, Result<(), ModelError>> {
        Box::pin(async move {
            let mut command = tokio::process::Command::new("python3");
            command
                .arg(&self.script)
                .env("DESKDIVE_STT_MODEL", &self.model)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if let Some(language) = self.language.as_deref() {
                command.env("DESKDIVE_STT_LANGUAGE", language);
            }
            let mut child = command
                .spawn()
                .map_err(|error| ModelError::Transport(format!("STT spawn failed: {error}")))?;
            let mut stdin = child
                .stdin
                .take()
                .ok_or_else(|| ModelError::Transport("STT stdin missing".into()))?;
            let bytes: Vec<u8> = pcm.iter().flat_map(|sample| sample.to_le_bytes()).collect();
            stdin
                .write_all(&bytes)
                .await
                .map_err(|error| ModelError::Transport(format!("STT stdin: {error}")))?;
            drop(stdin);
            let out = child
                .wait_with_output()
                .await
                .map_err(|error| ModelError::Transport(format!("STT wait: {error}")))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(ModelError::Transport(format!(
                    "STT exited {status}: {detail}",
                    status = out.status,
                    detail = stderr.trim()
                )));
            }
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if text.is_empty() {
                return events.emit(SpeechEvent::SpeechEnded).await;
            }
            events.emit(SpeechEvent::Partial(text.clone())).await?;
            events.emit(SpeechEvent::Final(text)).await?;
            events.emit(SpeechEvent::SpeechEnded).await
        })
    }
}

impl Speech for LocalWhisper {
    fn open(&self, ctx: Ctx, pcm: Input<Pcm>) -> Output<SpeechEvent> {
        self.gate.clone().open(ctx, pcm)
    }
}
