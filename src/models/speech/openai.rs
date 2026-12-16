//! Transcriptions take a file, not an unbounded microphone stream. End a WAV
//! on trailing silence or at the segment limit, and flush the final partial WAV.
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use futures::StreamExt;
use uuid::Uuid;

use super::{Ctx, Input, ModelError, Output, Pcm, ProfileConfig, Speech, SpeechEvent};
use crate::models::brain::transport::{Events, Records, Transport, invalid_response, output};

const RATE: usize = 16_000;
const MAX_SAMPLES: usize = RATE * 30;
const SILENCE: usize = RATE * 2 / 5;

#[derive(Clone)]
pub(super) struct Transcriber {
    transport: Transport,
    model: String,
    streaming: Arc<AtomicBool>,
}

impl Transcriber {
    pub fn new(profile: &ProfileConfig, key: Option<&str>) -> Result<Self, ModelError> {
        let endpoint = profile.endpoint_url()?;
        let transport = Transport::new(endpoint, key, "authorization")?;
        if transport.websocket() {
            return Err(ModelError::Config(
                "Transcription requires an HTTP endpoint".into(),
            ));
        }
        let model = profile
            .model
            .clone()
            .unwrap_or_else(|| "gpt-4o-mini-transcribe".into());
        Ok(Self {
            transport,
            streaming: Arc::new(AtomicBool::new(model != "whisper-1")),
            model,
        })
    }

    async fn transcribe(
        &self,
        pcm: &[i16],
        events: &Events<SpeechEvent>,
    ) -> Result<(), ModelError> {
        let try_stream = self.streaming.load(Ordering::Relaxed);
        let send = |stream| {
            let boundary = Uuid::new_v4().simple().to_string();
            let request = self
                .transport
                .post("/audio/transcriptions")
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(multipart(&boundary, &self.model, pcm, stream));
            Records::send(request)
        };
        let (mut records, retried_without_streaming) = match send(try_stream).await {
            Ok(records) => (records, false),
            Err(ModelError::Transport(ref msg))
                if try_stream && matches!(msg.as_str(), "HTTP 400" | "HTTP 422" | "HTTP 501") =>
            {
                (send(false).await?, true)
            }
            Err(error) => return Err(error),
        };
        let mut text = String::new();
        while let Some(record) = records.next().await? {
            match record["type"].as_str() {
                Some("transcript.text.delta") => {
                    text.push_str(record["delta"].as_str().ok_or_else(invalid_response)?);
                    events.emit(SpeechEvent::Partial(text.clone())).await?;
                }
                Some("transcript.text.done") | None => {
                    let final_text = record["text"].as_str().ok_or_else(invalid_response)?;
                    if retried_without_streaming {
                        self.streaming.store(false, Ordering::Relaxed);
                    }
                    events.emit(SpeechEvent::Final(final_text.into())).await?;
                    return events.emit(SpeechEvent::SpeechEnded).await;
                }
                _ => {}
            }
        }
        Err(ModelError::Protocol(
            "Transcription ended without final text".into(),
        ))
    }
}

impl Speech for Transcriber {
    fn open(&self, ctx: Ctx, mut pcm: Input<Pcm>) -> Output<SpeechEvent> {
        let client = self.clone();
        output(ctx, move |events| async move {
            let mut samples = Vec::new();
            let mut quiet = 0;
            while let Some(frame) = pcm.next().await {
                tokio::task::consume_budget().await;
                // Keep the attack of each syllable, including quiet samples
                // before the first peak of an active 20 ms capture block.
                for block in frame.chunks(RATE / 50) {
                    let trailing = block
                        .iter()
                        .rev()
                        .take_while(|s| s.unsigned_abs() < 64)
                        .count();
                    if samples.is_empty() {
                        if trailing == block.len() {
                            continue;
                        }
                        events.emit(SpeechEvent::SpeechStarted).await?;
                    }
                    samples.extend_from_slice(block);
                    quiet = if trailing == block.len() {
                        quiet + trailing
                    } else {
                        trailing
                    };
                    if samples.len() >= MAX_SAMPLES || quiet >= SILENCE {
                        client.transcribe(&samples, &events).await?;
                        samples.clear();
                        quiet = 0;
                    }
                }
            }
            if !samples.is_empty() {
                client.transcribe(&samples, &events).await?;
            }
            Ok(())
        })
    }
}

// The frozen reqwest feature set omits multipart. Each upload has a fresh
// boundary, a model field, an optional stream field, and a little-endian PCM WAV.
fn multipart(boundary: &str, model: &str, pcm: &[i16], stream: bool) -> Vec<u8> {
    let field =
        |name: &str| format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"");
    let mut bytes = format!("{}\r\n\r\n{model}\r\n", field("model")).into_bytes();
    if stream {
        bytes.extend(format!("{}\r\n\r\ntrue\r\n", field("stream")).bytes());
    }
    bytes.extend(
        format!(
            "{}; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n",
            field("file")
        )
        .bytes(),
    );

    let size = (pcm.len() * 2) as u32;
    bytes.extend(b"RIFF");
    bytes.extend((36 + size).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16_u32.to_le_bytes());
    bytes.extend(1_u16.to_le_bytes()); // PCM
    bytes.extend(1_u16.to_le_bytes()); // mono
    bytes.extend((RATE as u32).to_le_bytes());
    bytes.extend((RATE as u32 * 2).to_le_bytes());
    bytes.extend(2_u16.to_le_bytes());
    bytes.extend(16_u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(size.to_le_bytes());
    bytes.extend(pcm.iter().flat_map(|s| s.to_le_bytes()));
    bytes.extend(format!("\r\n--{boundary}--\r\n").bytes());
    bytes
}
