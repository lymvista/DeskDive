//! Shared speech-gate machinery: voice-activity detection, block buffering,
//! and the streaming `Speech::open` driver. Concrete backends (OpenAI
//! transcription, local faster-whisper) plug in through [`Backend`].
use std::collections::VecDeque;

use futures::{StreamExt, future::BoxFuture};

use super::{Ctx, Input, ModelError, Output, Pcm, SpeechEvent};
use crate::models::brain::transport::{Events, output};

pub(super) const RATE: usize = 16_000;
pub(super) const BLOCK: usize = RATE / 50;
pub(super) const PRE_ROLL: usize = 4 * BLOCK; // 80 ms, including the first loud block
pub(super) const MIN_FLOOR: f32 = 160.0;
pub(super) const MAX_FLOOR: f32 = 512.0;
pub(super) const MAX_SAMPLES: usize = RATE * 30;
pub(super) const SILENCE: usize = RATE * 2 / 5;

// Zero padding can share a block with a short clip. Keep it in the WAV
// and count the trailing samples toward the pause without diluting the RMS.
pub(super) fn block_level(block: &[i16]) -> (f32, usize) {
    let Some(last) = block.iter().rposition(|&s| s != 0) else {
        return (0.0, block.len());
    };
    let first = block.iter().take_while(|&&s| s == 0).count();
    let signal = &block[first..=last];
    let energy: i64 = signal.iter().map(|&s| i64::from(s).pow(2)).sum();
    let rms = (energy as f32 / signal.len() as f32).sqrt();
    (rms, block.len() - last - 1)
}

pub(super) struct VoiceGate {
    floor: f32,
    pre_roll: VecDeque<i16>,
    pending_samples: usize,
    in_speech: bool,
    quiet: usize,
    samples: Vec<i16>,
}

impl VoiceGate {
    fn new() -> Self {
        Self {
            floor: MIN_FLOOR,
            pre_roll: VecDeque::with_capacity(PRE_ROLL),
            pending_samples: 0,
            in_speech: false,
            quiet: 0,
            samples: Vec::new(),
        }
    }

    // A clip consisting of just one loud block can also be confirmed by
    // digital silence or EOF. A lone spike amid mic noise doesn't qualify.
    fn isolated_burst(&self) -> bool {
        self.pending_samples != 0 && self.pending_samples == self.pre_roll.len()
    }

    fn starts(&mut self, block: &[i16], level: f32) -> bool {
        let loud = level >= 3.0 * self.floor;
        if (loud && self.pending_samples != 0) || (level == 0.0 && self.isolated_burst()) {
            self.pending_samples = 0;
            return true;
        }

        self.pending_samples = if loud { block.len() } else { 0 };
        // At startup the onset threshold can be below MAX_FLOOR. Let even
        // an unconfirmed peak in the ambient range inform the next block.
        if !loud || level <= MAX_FLOOR {
            // Adapt upward quickly within the ambient cap so a short warm-up noise
            // raises the noise floor before speech starts, while decaying slowly.
            let alpha = if level > self.floor { 0.40 } else { 0.05 };
            self.floor = (self.floor + alpha * (level - self.floor)).clamp(MIN_FLOOR, MAX_FLOOR);
        }
        if level == 0.0 {
            self.pre_roll.clear();
        } else {
            let excess = (self.pre_roll.len() + block.len()).saturating_sub(PRE_ROLL);
            self.pre_roll.drain(..excess);
            self.pre_roll.extend(block);
        }
        false
    }

    // Digital silence can complete a pause partway through a block. Finish
    // at that exact sample even if the microphone sends nothing more.
    fn completes_pause(&self, block: &[i16]) -> bool {
        self.in_speech
            && self.quiet + block.len() == SILENCE
            && block.iter().all(|&s| s == 0)
    }
}

/// A transcription backend: turns one utterance of PCM into speech events.
pub(super) trait Backend: Send + Sync {
    fn transcribe<'a>(
        &'a self,
        pcm: &'a [i16],
        events: &'a Events<SpeechEvent>,
    ) -> BoxFuture<'a, Result<(), ModelError>>;
}

#[derive(Clone)]
pub(super) struct Gate<B> {
    backend: B,
}

impl<B: Backend + Send + 'static> Gate<B> {
    pub fn new(backend: B) -> Self {
        Self { backend }
    }

    async fn process_block(
        &self,
        gate: &mut VoiceGate,
        block: &[i16],
        events: &Events<SpeechEvent>,
    ) -> Result<(), ModelError> {
        let (level, padding) = block_level(block);
        if !gate.in_speech {
            if !gate.starts(block, level) {
                gate.quiet = padding;
                return Ok(());
            }
            gate.samples.extend(gate.pre_roll.drain(..));
            events.emit(SpeechEvent::SpeechStarted).await?;
        }
        gate.samples.extend_from_slice(block);
        // Lower release threshold keeps quieter syllables in the same turn.
        gate.quiet = if level < 2.0 * gate.floor {
            gate.quiet + block.len()
        } else {
            padding
        };
        // A full WAV leaves the gate and any partial pause intact.
        gate.in_speech = gate.quiet < SILENCE;
        if !gate.in_speech || gate.samples.len() == MAX_SAMPLES {
            self.flush(gate, events).await?;
        }
        Ok(())
    }

    async fn flush(
        &self,
        gate: &mut VoiceGate,
        events: &Events<SpeechEvent>,
    ) -> Result<(), ModelError> {
        // A pause can straddle the WAV limit. Its remainder alone isn't speech.
        if gate.samples.len() > gate.quiet {
            self.backend.transcribe(&gate.samples, events).await?;
        }
        gate.samples.clear();
        Ok(())
    }

    pub fn open(self, ctx: Ctx, mut pcm: Input<Pcm>) -> Output<SpeechEvent> {
        output(ctx, move |events| async move {
            let mut gate = VoiceGate::new();
            let mut block = Vec::with_capacity(BLOCK);
            while let Some(frame) = pcm.next().await {
                tokio::task::consume_budget().await;
                for sample in frame {
                    block.push(sample);
                    if block.len() == BLOCK || gate.completes_pause(&block) {
                        self.process_block(&mut gate, &block, &events).await?;
                        block.clear();
                    }
                }
            }
            if !block.is_empty() {
                self.process_block(&mut gate, &block, &events).await?;
            }
            if gate.isolated_burst() {
                gate.samples.extend(gate.pre_roll.drain(..));
                events.emit(SpeechEvent::SpeechStarted).await?;
            }
            self.flush(&mut gate, &events).await
        })
    }
}
