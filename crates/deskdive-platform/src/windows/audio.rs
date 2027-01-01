//! Windows `AudioDevice` using `wasapi 0.29.0` ONLY (NO `cpal` on Windows!).
//!
//! - Dedicated COM MTA threads for capture, render, and WASAPI loopback (`World`)
//! - Checks hardware/driver AEC (`is_aec_supported()`), keeping `Native` vs `Software` (`aec3`)
//!   mutually exclusive
//! - Honest `PlaybackCursor` using `IAudioClock::GetPosition` (`PositionSource::DeviceClock`)
//! - Zero allocations, locks, or logs inside WASAPI packet read/write hot loops.

use crate::audio::AudioPipelineController;
use deskdive_core::{
    AudioConfig, AudioDevice, AudioError, AudioHandles, EchoCancellation, PositionSource,
};
use ringbuf::traits::{Consumer, Producer};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use wasapi::{
    AudioClientProperties, DeviceEnumerator, Direction, SampleType, StreamCategory, StreamMode,
    StreamOption, WaveFormat,
};

pub struct WindowsAudioDevice {
    active: Mutex<Option<ActiveWasapiAudio>>,
}

struct ActiveWasapiAudio {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    controller: Arc<AudioPipelineController>,
}

impl Drop for ActiveWasapiAudio {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for h in self.threads.drain(..) {
            let _ = h.join();
        }
    }
}

impl Default for WindowsAudioDevice {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsAudioDevice {
    pub fn new() -> Self {
        Self {
            active: Mutex::new(None),
        }
    }

    pub fn controller(&self) -> Option<Arc<AudioPipelineController>> {
        self.active
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|a| Arc::clone(&a.controller)))
    }
}

#[derive(Clone, Copy)]
struct FormatInfo {
    sample_rate: u32,
    channels: usize,
    is_float: bool,
    bits_per_sample: u16,
    block_align: usize,
}

fn inspect_format(fmt: &WaveFormat) -> Result<FormatInfo, AudioError> {
    let sub = fmt
        .get_subformat()
        .map_err(|e| AudioError::StreamFailed(format!("WASAPI waveformat subformat: {e}")))?;
    let is_float = matches!(sub, SampleType::Float);
    let bits_per_sample = fmt.get_bitspersample();
    if !is_float && bits_per_sample != 16 {
        return Err(AudioError::UnsupportedConfig(format!(
            "unsupported WASAPI PCM bit depth {bits_per_sample}"
        )));
    }
    Ok(FormatInfo {
        sample_rate: fmt.get_samplespersec(),
        channels: (fmt.get_nchannels() as usize).max(1),
        is_float,
        bits_per_sample,
        block_align: (fmt.get_blockalign() as usize).max(2),
    })
}

fn decode_to_mono_f32(raw: &[u8], info: FormatInfo, out: &mut Vec<f32>) {
    out.clear();
    let ch = info.channels;
    if info.is_float && info.bits_per_sample == 32 {
        let frames = raw.len() / info.block_align;
        for f in 0..frames {
            let mut sum = 0.0f32;
            for c in 0..ch {
                let off = f * info.block_align + c * 4;
                if off + 4 <= raw.len() {
                    let v =
                        f32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]);
                    sum += v;
                }
            }
            out.push(sum / ch as f32);
        }
    } else {
        let frames = raw.len() / info.block_align;
        for f in 0..frames {
            let mut sum = 0.0f32;
            for c in 0..ch {
                let off = f * info.block_align + c * 2;
                if off + 2 <= raw.len() {
                    let s = i16::from_le_bytes([raw[off], raw[off + 1]]);
                    sum += f32::from(s) / 32768.0;
                }
            }
            out.push(sum / ch as f32);
        }
    }
}

fn encode_mono_f32_to_device(mono: &[f32], info: FormatInfo, out_bytes: &mut [u8]) {
    let frames = mono.len().min(out_bytes.len() / info.block_align);
    for (f, &sample) in mono.iter().take(frames).enumerate() {
        let clamped = sample.clamp(-1.0, 1.0);
        if info.is_float && info.bits_per_sample == 32 {
            let b = clamped.to_le_bytes();
            for c in 0..info.channels {
                let off = f * info.block_align + c * 4;
                if off + 4 <= out_bytes.len() {
                    out_bytes[off..off + 4].copy_from_slice(&b);
                }
            }
        } else {
            let s = (clamped * 32767.0).round() as i16;
            let b = s.to_le_bytes();
            for c in 0..info.channels {
                let off = f * info.block_align + c * 2;
                if off + 2 <= out_bytes.len() {
                    out_bytes[off..off + 2].copy_from_slice(&b);
                }
            }
        }
    }
}

impl AudioDevice for WindowsAudioDevice {
    fn open_duplex(&self, cfg: AudioConfig) -> Result<AudioHandles, AudioError> {
        let mut active_guard = self.active.lock().map_err(|_| {
            AudioError::StreamFailed("WindowsAudioDevice lock poisoned".to_string())
        })?;
        *active_guard = None;

        // Probe mix formats and native AEC capability on a short-lived COM MTA thread.
        let probe_res = thread::Builder::new()
            .name("deskdive-wasapi-probe".to_string())
            .spawn(
                move || -> Result<(FormatInfo, FormatInfo, bool), AudioError> {
                    #[allow(deprecated)]
                    let _ = wasapi::initialize_mta();
                    let enumerator = DeviceEnumerator::new().map_err(|e| {
                        AudioError::DeviceUnavailable(format!("WASAPI enumerator: {e}"))
                    })?;
                    let cap_dev =
                        enumerator
                            .get_default_device(Direction::Capture)
                            .map_err(|e| {
                                AudioError::DeviceUnavailable(format!("WASAPI capture device: {e}"))
                            })?;
                    let ren_dev =
                        enumerator
                            .get_default_device(Direction::Render)
                            .map_err(|e| {
                                AudioError::DeviceUnavailable(format!("WASAPI render device: {e}"))
                            })?;

                    let mut cap_client = cap_dev
                        .get_iaudioclient()
                        .map_err(|e| AudioError::StreamFailed(format!("WASAPI cap client: {e}")))?;
                    let props = AudioClientProperties::new()
                        .set_category(StreamCategory::Communications)
                        .set_option(StreamOption::Raw);
                    let _ = cap_client.set_properties(props);
                    let native_aec = cap_client.is_aec_supported().unwrap_or(false);
                    let cap_fmt = cap_client.get_mixformat().map_err(|e| {
                        AudioError::StreamFailed(format!("WASAPI cap mixformat: {e}"))
                    })?;

                    let ren_client = ren_dev.get_iaudioclient().map_err(|e| {
                        AudioError::StreamFailed(format!("WASAPI render client: {e}"))
                    })?;
                    let ren_fmt = ren_client.get_mixformat().map_err(|e| {
                        AudioError::StreamFailed(format!("WASAPI render mixformat: {e}"))
                    })?;

                    Ok((
                        inspect_format(&cap_fmt)?,
                        inspect_format(&ren_fmt)?,
                        native_aec,
                    ))
                },
            )
            .map_err(|e| AudioError::StreamFailed(format!("spawn wasapi probe: {e}")))?
            .join()
            .map_err(|_| AudioError::StreamFailed("wasapi probe thread panicked".to_string()))??;

        let (cap_info, ren_info, native_aec) = probe_res;
        let echo_cancellation = if native_aec {
            EchoCancellation::Native
        } else {
            EchoCancellation::Software
        };

        let (controller, rt) = AudioPipelineController::spawn(
            cap_info.sample_rate,
            ren_info.sample_rate,
            ren_info.sample_rate,
            echo_cancellation,
            PositionSource::DeviceClock,
        )?;
        let controller = Arc::new(controller);
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();

        // 1) Microphone capture thread (COM MTA)
        let mut mic_prod = rt.mic_prod;
        let mic_drops = Arc::clone(&rt.ring_drops);
        let mic_stop = Arc::clone(&stop);
        let mic_thread = thread::Builder::new()
            .name("deskdive-wasapi-mic".to_string())
            .spawn(move || {
                #[allow(deprecated)]
                let _ = wasapi::initialize_mta();
                let Ok(enumerator) = DeviceEnumerator::new() else {
                    return;
                };
                let Ok(dev) = enumerator.get_default_device(Direction::Capture) else {
                    return;
                };
                let Ok(mut client) = dev.get_iaudioclient() else {
                    return;
                };
                let props = if native_aec {
                    AudioClientProperties::new().set_category(StreamCategory::Communications)
                } else {
                    AudioClientProperties::new()
                        .set_category(StreamCategory::Communications)
                        .set_option(StreamOption::Raw)
                };
                let _ = client.set_properties(props);
                let Ok(fmt) = client.get_mixformat() else {
                    return;
                };
                let Ok(info) = inspect_format(&fmt) else {
                    return;
                };
                let (_, min_period) = client.get_device_period().unwrap_or((100_000, 100_000));
                if client
                    .initialize_client(
                        &fmt,
                        Direction::Capture,
                        StreamMode::EventsShared {
                            autoconvert: true,
                            buffer_duration_hns: (min_period * 4).max(400_000),
                        },
                        None,
                    )
                    .is_err()
                {
                    return;
                }
                let Ok(ev) = client.set_get_eventhandle() else {
                    return;
                };
                let Ok(cap_client) = client.get_audiocaptureclient() else {
                    return;
                };
                if client.start_stream().is_err() {
                    return;
                }
                let buf_frames = client.get_buffer_size().unwrap_or(4096) as usize;
                let mut raw_buf = vec![0u8; buf_frames * info.block_align];
                let mut mono_buf = Vec::with_capacity(buf_frames);

                while !mic_stop.load(Ordering::Acquire) {
                    let _ = ev.wait_for_event(50);
                    while let Ok(Some(pkt_frames)) = cap_client.get_next_packet_size() {
                        if pkt_frames == 0 {
                            break;
                        }
                        let needed = (pkt_frames as usize) * info.block_align;
                        if raw_buf.len() < needed {
                            raw_buf.resize(needed, 0);
                        }
                        if let Ok((read_frames, _)) =
                            cap_client.read_from_device(&mut raw_buf[..needed])
                        {
                            if read_frames > 0 {
                                let used = (read_frames as usize) * info.block_align;
                                decode_to_mono_f32(&raw_buf[..used], info, &mut mono_buf);
                                let pushed = mic_prod.push_slice(&mono_buf);
                                if pushed < mono_buf.len() {
                                    mic_drops.fetch_add(
                                        (mono_buf.len() - pushed) as u64,
                                        Ordering::Relaxed,
                                    );
                                }
                            }
                        } else {
                            break;
                        }
                    }
                }
                let _ = client.stop_stream();
            })
            .map_err(|e| AudioError::StreamFailed(format!("spawn wasapi mic thread: {e}")))?;
        threads.push(mic_thread);

        // 2) Render thread (COM MTA, DeviceClock from IAudioClock, underrun-zeroed reference tap)
        let mut playback_cons = rt.playback_cons;
        let mut render_ref_prod = rt.render_ref_prod;
        let clock_state = Arc::clone(&rt.clock_state);
        let underruns = Arc::clone(&rt.callback_underruns);
        let ren_stop = Arc::clone(&stop);
        let ren_thread = thread::Builder::new()
            .name("deskdive-wasapi-render".to_string())
            .spawn(move || {
                #[allow(deprecated)]
                let _ = wasapi::initialize_mta();
                let Ok(enumerator) = DeviceEnumerator::new() else {
                    return;
                };
                let Ok(dev) = enumerator.get_default_device(Direction::Render) else {
                    return;
                };
                let Ok(mut client) = dev.get_iaudioclient() else {
                    return;
                };
                let Ok(fmt) = client.get_mixformat() else {
                    return;
                };
                let Ok(info) = inspect_format(&fmt) else {
                    return;
                };
                let (_, min_period) = client.get_device_period().unwrap_or((100_000, 100_000));
                if client
                    .initialize_client(
                        &fmt,
                        Direction::Render,
                        StreamMode::EventsShared {
                            autoconvert: true,
                            buffer_duration_hns: (min_period * 4).max(400_000),
                        },
                        None,
                    )
                    .is_err()
                {
                    return;
                }
                let Ok(ev) = client.set_get_eventhandle() else {
                    return;
                };
                let Ok(ren_client) = client.get_audiorenderclient() else {
                    return;
                };
                let audio_clock = client.get_audioclock().ok();
                let clock_freq = audio_clock
                    .as_ref()
                    .and_then(|c| c.get_frequency().ok())
                    .filter(|&f| f > 0);
                if client.start_stream().is_err() {
                    return;
                }
                let buf_frames = client.get_buffer_size().unwrap_or(1024) as usize;
                let mut mono_buf = vec![0.0f32; buf_frames];
                let mut out_bytes = vec![0u8; buf_frames * info.block_align];

                while !ren_stop.load(Ordering::Acquire) {
                    if ev.wait_for_event(50).is_err() {
                        continue;
                    }
                    let padding = client.get_current_padding().unwrap_or(0) as usize;
                    let avail = buf_frames.saturating_sub(padding);
                    if avail == 0 {
                        continue;
                    }
                    let slice = &mut mono_buf[..avail];
                    let halted = clock_state.halted.load(Ordering::Acquire);
                    let gen_id = clock_state.generation.load(Ordering::Acquire);
                    let played = if halted {
                        slice.fill(0.0);
                        playback_cons.clear();
                        0usize
                    } else {
                        let popped = playback_cons.pop_slice(slice);
                        if popped < avail {
                            slice[popped..].fill(0.0);
                            if popped > 0 {
                                underruns.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        popped
                    };
                    let byte_len = avail * info.block_align;
                    encode_mono_f32_to_device(slice, info, &mut out_bytes[..byte_len]);
                    if ren_client
                        .write_to_device(&out_bytes[..byte_len], None)
                        .is_ok()
                    {
                        let _ = render_ref_prod.push_slice(slice);
                        if played > 0 && clock_state.generation.load(Ordering::Acquire) == gen_id {
                            clock_state
                                .played_device_samples
                                .fetch_add(played as u64, Ordering::Release);
                        }
                        if let (Some(ac), Some(freq)) = (audio_clock.as_ref(), clock_freq)
                            && let Ok((pos, _qpc)) = ac.get_position()
                        {
                            let frames = ((pos as u128).saturating_mul(info.sample_rate as u128)
                                / (freq as u128)) as u64;
                            clock_state
                                .device_clock_frames_played
                                .store(frames, Ordering::Release);
                            clock_state.has_device_clock.store(true, Ordering::Release);
                        }
                    }
                }
                let _ = client.stop_stream();
            })
            .map_err(|e| AudioError::StreamFailed(format!("spawn wasapi render thread: {e}")))?;
        threads.push(ren_thread);

        // 3) Loopback World capture thread (`Direction::Render` opened as `Direction::Capture`)
        let mut world_prod = rt.world_prod;
        let world_stop = Arc::clone(&stop);
        let mut has_world_loopback = false;
        if cfg.enable_world_loopback
            && let Ok(world_thread) = thread::Builder::new()
                .name("deskdive-wasapi-world".to_string())
                .spawn(move || {
                    #[allow(deprecated)]
                    let _ = wasapi::initialize_mta();
                    let Ok(enumerator) = DeviceEnumerator::new() else {
                        return;
                    };
                    let Ok(dev) = enumerator.get_default_device(Direction::Render) else {
                        return;
                    };
                    let Ok(mut client) = dev.get_iaudioclient() else {
                        return;
                    };
                    let Ok(fmt) = client.get_mixformat() else {
                        return;
                    };
                    let Ok(info) = inspect_format(&fmt) else {
                        return;
                    };
                    if client
                        .initialize_client(
                            &fmt,
                            Direction::Capture,
                            StreamMode::PollingShared {
                                autoconvert: true,
                                buffer_duration_hns: 400_000,
                            },
                            None,
                        )
                        .is_err()
                    {
                        return;
                    }
                    let Ok(cap_client) = client.get_audiocaptureclient() else {
                        return;
                    };
                    if client.start_stream().is_err() {
                        return;
                    }
                    let buf_frames = client.get_buffer_size().unwrap_or(4096) as usize;
                    let mut raw_buf = vec![0u8; buf_frames * info.block_align];
                    let mut mono_buf = Vec::with_capacity(buf_frames);
                    while !world_stop.load(Ordering::Acquire) {
                        thread::sleep(Duration::from_millis(10));
                        while let Ok(Some(pkt)) = cap_client.get_next_packet_size() {
                            if pkt == 0 {
                                break;
                            }
                            let needed = (pkt as usize) * info.block_align;
                            if raw_buf.len() < needed {
                                raw_buf.resize(needed, 0);
                            }
                            if let Ok((read_frames, _)) =
                                cap_client.read_from_device(&mut raw_buf[..needed])
                            {
                                if read_frames > 0 {
                                    let used = (read_frames as usize) * info.block_align;
                                    decode_to_mono_f32(&raw_buf[..used], info, &mut mono_buf);
                                    let _ = world_prod.push_slice(&mono_buf);
                                }
                            } else {
                                break;
                            }
                        }
                    }
                    let _ = client.stop_stream();
                })
        {
            has_world_loopback = true;
            threads.push(world_thread);
        }

        *active_guard = Some(ActiveWasapiAudio {
            stop,
            threads,
            controller,
        });
        Ok(AudioHandles {
            echo_cancellation,
            mic_rate_hz: cap_info.sample_rate,
            speaker_rate_hz: ren_info.sample_rate,
            has_world_loopback,
        })
    }

    fn echo_cancellation(&self) -> EchoCancellation {
        self.active
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|a| a.controller.echo_cancellation))
            .unwrap_or(EchoCancellation::Software)
    }
}
