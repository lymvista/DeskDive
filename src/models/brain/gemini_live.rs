//! Gemini Live uses one duplex socket per open stream. Capture and playback
//! are mono signed little-endian PCM at 16 kHz and 24 kHz respectively.
use std::{collections::HashMap, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use futures::{StreamExt, stream::FuturesUnordered};
use serde_json::{Value, json};
use tokio::time::Instant;
use url::Url;

use super::{
    Brain, BrainEvent, BrainInput, Ctx, Input, ModelError, Output, ProfileConfig,
    echo::EchoGate,
    media, tools,
    transport::{Events, Transport, invalid_response, output, receive, send},
};
use crate::{
    control::Update,
    models::{Pcm, Speech, SpeechEvent},
};

const API_PATH: &str =
    "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

#[derive(Clone)]
pub(in crate::models) struct Live {
    transport: Transport,
    model: String,
}

enum Destination {
    Brain(Events<BrainEvent>),
    Speech(Events<SpeechEvent>),
}

impl Live {
    pub fn new(profile: &ProfileConfig, key: Option<&str>) -> Result<Self, ModelError> {
        let base = profile.endpoint_url()?;
        let mut url =
            Url::parse(base).map_err(|_| ModelError::Config("Invalid Gemini endpoint".into()))?;
        if url.path() == "/" {
            url.set_path(API_PATH);
        }
        let transport = Transport::new(url.as_str(), key, "x-goog-api-key")?;
        if !transport.websocket() {
            return Err(ModelError::Config(
                "Gemini Live requires a WebSocket endpoint".into(),
            ));
        }
        let model = profile.model.as_deref().unwrap_or("gemini-4-live");
        Ok(Self {
            transport,
            model: format!("models/{}", model.trim_start_matches("models/")),
        })
    }

    async fn run(
        &self,
        ctx: Ctx,
        mut input: Input<BrainInput>,
        destination: Destination,
    ) -> Result<(), ModelError> {
        let mut socket = self.transport.connect_with_retry("", true).await?;
        let mut setup = json!({
            "model":self.model, "generationConfig":{"responseModalities":["AUDIO"]},
            "inputAudioTranscription":{}, "outputAudioTranscription":{}
        });
        if matches!(destination, Destination::Brain(_)) {
            setup["tools"] = json!([{"functionDeclarations":tools::declarations()}]);
        }
        send(&mut socket, json!({"setup":setup})).await?;
        let ack = receive(&mut socket).await?.ok_or_else(invalid_response)?;
        if ack.get("setupComplete").is_none() {
            return Err(ModelError::Protocol("Expected Gemini setupComplete".into()));
        }

        let mut session = Session::default();
        let mut open = true;
        let mut audio = false;
        let mut awaiting_turn = false;
        // Admit a frame before encoding. Only one encode may be in flight,
        // and neither the capture stream nor microphone waits for a timer.
        let mut encoding = FuturesUnordered::new();
        let mut next_frame = Instant::now();
        loop {
            // An audio end can trigger the model's final reply. Let an admitted
            // screenshot finish first, without blocking reads or earlier PCM.
            if !open && encoding.is_empty() {
                if audio {
                    send(
                        &mut socket,
                        json!({"realtimeInput":{"audioStreamEnd":true}}),
                    )
                    .await?;
                    audio = false;
                }
                if !awaiting_turn {
                    let _ = socket.close(None).await;
                    return Ok(());
                }
            }
            tokio::task::consume_budget().await;
            tokio::select! {
                Some((id, revision, result)) = encoding.next(), if !encoding.is_empty() => {
                    let data = result?;
                    send(&mut socket, json!({"realtimeInput":{"video":{"mimeType":"image/jpeg","data":data}}})).await?;
                    next_frame = Instant::now() + Duration::from_secs(1);
                    session.scene.observation_id = Some(id);
                    session.scene.revision = revision;
                    awaiting_turn = true;
                }
                incoming = receive(&mut socket) => {
                    let Some(value) = incoming? else { return Ok(()) };
                    session.receive(&ctx,&destination,&value).await?;
                    if value["serverContent"]["turnComplete"] == true {
                        awaiting_turn = false;
                    }
                }
                item = input.next(), if open => {
                    let value = match item {
                        Some(BrainInput::Text(text)) => json!({"realtimeInput":{"text":text}}),
                        Some(BrainInput::Audio(pcm)) => {
                            if pcm.is_empty() || !session.echo.microphone(&pcm) {continue;}
                            audio = true;
                            let bytes: Vec<_> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
                            json!({"realtimeInput":{"audio":{"mimeType":"audio/pcm;rate=16000","data":STANDARD.encode(bytes)}}})
                        }
                        Some(BrainInput::ToolResult {command_id,result}) => {
                            let (name, _) = session.pending.remove(&command_id).ok_or_else(invalid_response)?;
                            json!({"toolResponse":{"functionResponses":[{
                                "id":command_id,"name":name,"response":{"result":media::tool_result(result)}
                            }]}})
                        }
                        Some(BrainInput::Observation { observation, scene_revision }) => {
                            if encoding.is_empty() && Instant::now() >= next_frame {
                                encoding.push(async move {
                                    (observation.observation_id, scene_revision, media::jpeg(observation.frame, 1024).await)
                                });
                            }
                            continue;
                        }
                        None => {
                            open = false;
                            continue;
                        }
                    };
                    send(&mut socket,value).await?;
                    awaiting_turn = true;
                }
            }
        }
    }
}

impl Brain for Live {
    fn open(&self, ctx: Ctx, input: Input<BrainInput>) -> Output<BrainEvent> {
        let client = self.clone();
        output(ctx.clone(), move |events| async move {
            client.run(ctx, input, Destination::Brain(events)).await
        })
    }
}

impl Speech for Live {
    fn open(&self, ctx: Ctx, input: Input<Pcm>) -> Output<SpeechEvent> {
        let client = self.clone();
        output(ctx.clone(), move |events| async move {
            client
                .run(
                    ctx,
                    input.map(BrainInput::Audio).boxed(),
                    Destination::Speech(events),
                )
                .await
        })
    }
}

fn decode_audio(data: &Value) -> Result<Pcm, ModelError> {
    let mime = data["mimeType"].as_str().ok_or_else(invalid_response)?;
    if !matches!(mime, "audio/pcm;rate=24000" | "audio/pcm") {
        return Err(ModelError::Protocol("Expected 24 kHz PCM audio".into()));
    }
    let bytes = STANDARD
        .decode(data["data"].as_str().ok_or_else(invalid_response)?)
        .map_err(|_| invalid_response())?;
    if !bytes.len().is_multiple_of(2) {
        return Err(invalid_response());
    }
    Ok(bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|s| i16::from_le_bytes(*s))
        .collect())
}

#[derive(Default)]
struct Session {
    scene: tools::Scene,
    seq: u64,
    pending: HashMap<String, (String, tools::Scene)>,
    echo: EchoGate,
    speaking: bool,
    transcript: String,
}

impl Session {
    // A reply can start playing well before turnComplete. Commit the previous
    // utterance before playback so a genuine interruption starts a fresh one.
    async fn finish_utterance(&mut self, events: &Events<SpeechEvent>) -> Result<(), ModelError> {
        if self.speaking {
            if !self.transcript.is_empty() {
                events
                    .emit(SpeechEvent::Final(std::mem::take(&mut self.transcript)))
                    .await?;
            }
            self.speaking = false;
            events.emit(SpeechEvent::SpeechEnded).await?;
        }
        Ok(())
    }

    async fn receive(
        &mut self,
        ctx: &Ctx,
        destination: &Destination,
        value: &Value,
    ) -> Result<(), ModelError> {
        let content = &value["serverContent"];
        if let Some(parts) = content["modelTurn"]["parts"].as_array() {
            for part in parts {
                if let Some(data) = part.get("inlineData") {
                    let pcm = decode_audio(data)?;
                    self.echo.speaker(&pcm);
                    match destination {
                        Destination::Brain(events) => events.emit(BrainEvent::Audio(pcm)).await?,
                        Destination::Speech(events) => {
                            self.finish_utterance(events).await?;
                            events.emit(SpeechEvent::Audio(pcm)).await?;
                        }
                    }
                }
                if let Some(text) = part["text"].as_str()
                    && let Destination::Brain(events) = destination
                {
                    events.emit(BrainEvent::TextDelta(text.into())).await?;
                }
            }
        }
        if self.echo.allows_activity() {
            let interrupted = content["interrupted"] == true;
            if interrupted {
                self.echo.interrupted();
                if let Destination::Brain(events) = destination {
                    events.emit(BrainEvent::Interrupted).await?;
                }
            }
            if let Destination::Speech(events) = destination {
                let text = content["inputTranscription"]["text"]
                    .as_str()
                    .unwrap_or_default();
                if !self.speaking && (interrupted || !text.trim().is_empty()) {
                    self.speaking = true;
                    events.emit(SpeechEvent::BargeIn).await?;
                }
                if self.speaking && !text.is_empty() {
                    self.transcript.push_str(text);
                    events
                        .emit(SpeechEvent::Partial(self.transcript.clone()))
                        .await?;
                }
            }
        }
        if let Destination::Speech(events) = destination
            && content["turnComplete"] == true
        {
            self.finish_utterance(events).await?;
        }
        if let Destination::Brain(events) = destination {
            if let Some(text) = content["outputTranscription"]["text"].as_str() {
                events.emit(BrainEvent::TextDelta(text.into())).await?;
            }
            if let Some(calls) = value["toolCall"]["functionCalls"].as_array() {
                let mut updates = Vec::new();
                for call in calls {
                    let id = call["id"].as_str().ok_or_else(invalid_response)?;
                    let name = call["name"].as_str().ok_or_else(invalid_response)?;
                    if id.is_empty()
                        || self
                            .pending
                            .insert(id.into(), (name.into(), self.scene))
                            .is_some()
                    {
                        return Err(invalid_response());
                    }
                    let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
                    updates.push((id.to_owned(), tools::update(name, args)?));
                }
                for (id, update) in updates {
                    events
                        .emit(self.scene.event(ctx, &mut self.seq, id, update))
                        .await?;
                }
            }
            if let Some(ids) = value["toolCallCancellation"]["ids"].as_array() {
                for id in ids {
                    let id = id.as_str().ok_or_else(invalid_response)?;
                    if let Some((_, original)) = self.pending.remove(id) {
                        let update = Update::Cancelled("Tool call cancelled".into());
                        events
                            .emit(original.event(ctx, &mut self.seq, id.into(), update))
                            .await?;
                    }
                }
            }
            if content["turnComplete"] == true {
                events.emit(BrainEvent::Finished).await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(mime: &str, bytes: &[u8]) -> Value {
        json!({ "mimeType": mime, "data": STANDARD.encode(bytes) })
    }

    #[test]
    fn audio_is_little_endian_16_bit_samples_in_order() {
        let bytes = [0x01, 0x00, 0xff, 0xff, 0x00, 0x80, 0xff, 0x7f];
        for mime in ["audio/pcm;rate=24000", "audio/pcm"] {
            let samples = decode_audio(&pcm(mime, &bytes)).unwrap();
            assert_eq!(samples, [1, -1, i16::MIN, i16::MAX]);
        }
        assert!(decode_audio(&pcm("audio/pcm", &[])).unwrap().is_empty());
    }

    #[test]
    fn a_half_sample_is_rejected_instead_of_silently_dropped() {
        for len in [1, 3, 101] {
            assert!(
                decode_audio(&pcm("audio/pcm", &vec![0; len])).is_err(),
                "{len}"
            );
        }
    }

    #[test]
    fn other_formats_and_malformed_events_are_protocol_errors() {
        let bad = [
            pcm("audio/pcm;rate=16000", &[0, 0]),
            json!({ "data": "AAA=" }),
            json!({ "mimeType": "audio/pcm" }),
            json!({ "mimeType": "audio/pcm", "data": "not base64!" }),
        ];
        for data in bad {
            assert!(
                matches!(decode_audio(&data), Err(ModelError::Protocol(_))),
                "{data}"
            );
        }
    }
}
