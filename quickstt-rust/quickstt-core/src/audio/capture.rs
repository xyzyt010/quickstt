use crate::audio::conditioner::InputConditioner;
use crate::audio::normalize::InputNormalizer;
use anyhow::{Context, Result};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use tokio::sync::mpsc;

/// Linux only: ALSA/PipeWire enumerate every monitor source, loopback and
/// playback-only card as an "input", plus piles of pseudo-devices. A real
/// capture device must avoid the non-mic markers AND carry one of the
/// microphone hints (the OS default itself is added by the menu).
#[cfg(target_os = "linux")]
fn looks_like_mic(name: &str) -> bool {
    let n = name.to_lowercase();
    const NON_MIC: &[&str] = &[
        "monitor",
        "loopback",
        "echo-cancel",
        "echo cancel",
        "null",
        "dummy",
        "tts",
        "tts-input",
        "cable input",
        "virtual audio",
        "virtual-audio",
        "turtle",
        "play valve",
        "hdmi",
        "surround",
        "digital",
        "playback",
        "output",
        "speaker",
        "headphone",
        // No "headset": a Bluetooth headset's HFP microphone is a real
        // capture device, and "headset mic" is one of the MIC_HINT markers.
        "camera",
        "v4l2",
        "video",
        "midi",
        "bridge",
    ];
    if NON_MIC.iter().any(|p| n.contains(p)) {
        return false;
    }
    if n.trim() == "default" || n.trim() == "pulse" || n.trim() == "pipewire" {
        return false;
    }
    const MIC_HINT: &[&str] = &[
        "mic",
        "microphone",
        "analog",
        "array",
        "built-in",
        "builtin",
        "headset mic",
    ];
    MIC_HINT.iter().any(|p| n.contains(p))
}

/// Windows / macOS: WASAPI and CoreAudio enumerate real capture endpoints
/// only — there is no monitor/loopback storm and no per-(device, rate)
/// duplication. A plain "obviously not a microphone" blacklist is correct
/// here. Running the Linux allowlist on these names (the old shared
/// function) silently dropped every WASAPI device that did not literally
/// contain "mic"/"array"/"analog" — e.g. "Headset (Hands-Free AG Audio)" —
/// which is why Windows showed only "System default".
#[cfg(not(target_os = "linux"))]
fn looks_like_mic(name: &str) -> bool {
    let n = name.to_lowercase();
    const NON_MIC: &[&str] = &[
        "monitor",
        "loopback",
        "stereo mix",
        "what u hear",
        "what you hear",
        "wave out",
        "sound mapper",
        "virtual",
        "aggregate",
        "null",
        "dummy",
    ];
    !NON_MIC.iter().any(|p| n.contains(p))
}

#[cfg(target_os = "linux")]
fn pactl_input_sources() -> Vec<(String, String, bool)> {
    // Returns Vec<(pactl_name, human_description, is_default)> for non-monitor sources.
    let default_name = std::process::Command::new("pactl")
        .args(["get-default-source"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();

    let out = match std::process::Command::new("pactl")
        .args(["list", "sources"])
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return Vec::new(),
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut sources: Vec<(String, String, bool)> = Vec::new();
    let mut cur_name: Option<String> = None;
    let mut cur_desc: Option<String> = None;
    let mut cur_monitor = false;

    let flush = |name: &mut Option<String>,
                 desc: &mut Option<String>,
                 monitor: &mut bool,
                 sources: &mut Vec<(String, String, bool)>| {
        if let Some(n) = name.take() {
            let d = desc.take().unwrap_or_else(|| n.clone());
            if !*monitor && !n.ends_with(".monitor") {
                let is_def = !default_name.is_empty() && n == default_name;
                sources.push((n, d, is_def));
            }
        }
        *desc = None;
        *monitor = false;
    };

    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with("Source #") {
            flush(&mut cur_name, &mut cur_desc, &mut cur_monitor, &mut sources);
        } else if let Some(rest) = line.strip_prefix("Name:") {
            cur_name = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("Description:") {
            cur_desc = Some(rest.trim().to_string());
        } else if line.starts_with("Monitor of Sink:") {
            let v = line.strip_prefix("Monitor of Sink:").unwrap_or("").trim();
            if !v.is_empty() && !v.eq_ignore_ascii_case("n/a") {
                cur_monitor = true;
            }
        }
    }
    flush(&mut cur_name, &mut cur_desc, &mut cur_monitor, &mut sources);

    // Put OS default first.
    if let Some(idx) = sources.iter().position(|(_, _, is_def)| *is_def) {
        let def = sources.remove(idx);
        sources.insert(0, def);
    }
    sources
}

/// List OS input (microphone) device names in enumeration order.
pub fn list_input_devices() -> Vec<String> {
    #[cfg(target_os = "linux")]
    {
        let pactl_sources = pactl_input_sources();
        if !pactl_sources.is_empty() {
            return pactl_sources.into_iter().map(|(_, desc, _)| desc).collect();
        }
    }

    let host = cpal::default_host();
    let mut names = Vec::new();
    if let Ok(devices) = host.input_devices() {
        for d in devices {
            if let Ok(n) = d.name() {
                let n = n.trim().to_string();
                if n.is_empty() || !looks_like_mic(&n) {
                    continue;
                }
                #[cfg(target_os = "linux")]
                {
                    // ALSA enumerates the same card once per (device, sample
                    // format, rate) — e.g. "HDA Intel PCH: ALC236 Analog
                    // (hw:0,0)" and "... (hw:0,1)" are the one mic seen
                    // twice. Dedupe on the name stripped of its "(hw...)"
                    // suffix so the menu shows the mic once.
                    let key: String = n
                        .split('(')
                        .next()
                        .unwrap_or(&n)
                        .trim()
                        .to_lowercase();
                    if names.iter().any(|e: &String| {
                        e.split('(')
                            .next()
                            .unwrap_or(e)
                            .trim()
                            .to_lowercase()
                            == key
                    }) {
                        continue;
                    }
                }
                #[cfg(not(target_os = "linux"))]
                {
                    // WASAPI endpoints are unique; only collapse a genuinely
                    // identical repeat, never "Microphone (Realtek)" vs
                    // "Microphone (USB Audio)".
                    if names.iter().any(|e: &String| e.eq_ignore_ascii_case(&n)) {
                        continue;
                    }
                }
                names.push(n);
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        // One physical analog mic seen under several ALSA names ("... Analog
        // (hw...)" + "Built-in Audio Analog Stereo") is still one mic: keep a
        // single analog entry so the menu does not list it twice.
        if let Some(first_entry) = names.iter().find(|n| n.to_lowercase().contains("analog")) {
            let keep = first_entry.clone();
            names.retain(|n| n == &keep || !n.to_lowercase().contains("analog"));
        }
    }
        // OS default first (when present) so "System default" ~= names[0].
    if let Some(def) = host.default_input_device() {
        if let Ok(dn) = def.name() {
            if let Some(i) = names.iter().position(|n| n == &dn) {
                names.remove(i);
                names.insert(0, dn);
            }
        }
    }
    names
}

/// Resolve a preferred microphone: "" / "System default" (or unknown names)
/// fall back to the OS default input.
pub fn resolve_input_device(host: &cpal::Host, preferred: &str) -> Option<cpal::Device> {
    let preferred = preferred.trim();
    #[cfg(target_os = "linux")]
    if !preferred.is_empty() && !preferred.eq_ignore_ascii_case("System default") {
        let pactl_sources = pactl_input_sources();
        if let Some((name, _, _)) = pactl_sources
            .into_iter()
            .find(|(n, d, _)| d == preferred || n == preferred)
        {
            let _ = std::process::Command::new("pactl")
                .args(["set-default-source", &name])
                .status();
            return host.default_input_device();
        }
    }
    if !preferred.is_empty() && !preferred.eq_ignore_ascii_case("System default") {
        if let Ok(devices) = host.input_devices() {
            for d in devices {
                if d.name().map(|n| n == preferred).unwrap_or(false) {
                    return Some(d);
                }
            }
        }
        tracing::warn!(
            "Preferred microphone {:?} not found — falling back to system default",
            preferred
        );
    }
    host.default_input_device()
}
/// Rolling diagnostic for the foreground capture: how many chunks arrived
/// and how loud they were. A session that records nothing shows up here
/// as "0 chunks" instead of a silent mystery.
#[derive(Default)]
struct CaptureDiag {
    chunks: u64,
    peak: i16,
}

impl CaptureDiag {
    fn note(&mut self, chunk: &[i16]) {
        self.chunks += 1;
        for s in chunk {
            let a = s.abs();
            if a > self.peak {
                self.peak = a;
            }
        }
        if self.chunks % 50 == 0 {
            tracing::info!(
                "Foreground capture: {} chunks, peak={}",
                self.chunks,
                self.peak
            );
            self.peak = 0;
        }
    }
}

pub struct AudioCaptureManager {
    wakeword_stream: Option<Stream>,
    transcription_stream: Option<Stream>,
    host: cpal::Host,
    /// Input health of the live stream (railed / dead / ok), published by
    /// the capture callback. Without this the foreground dictation path
    /// happily transcribed a wall of noise from an over-driven mic.
    input_health: Arc<AtomicU8>,
}

impl AudioCaptureManager {
    pub fn new() -> Self {
        let host = cpal::default_host();
        Self {
            wakeword_stream: None,
            transcription_stream: None,
            host,
            input_health: Arc::new(AtomicU8::new(crate::audio::conditioner::HEALTH_OK)),
        }
    }

    /// Input health of the live capture stream (see `conditioner::HEALTH_*`).
    pub fn input_health(&self) -> u8 {
        self.input_health.load(Ordering::Relaxed)
    }

    /// Starts a lightweight microphone stream and normalizes it to 16 kHz mono i16.
    /// `preferred` is an OS device name ("" = system default).
    pub fn start_wakeword_stream(
        &mut self,
        wakeword_tx: mpsc::Sender<Vec<i16>>,
        preferred: &str,
    ) -> Result<()> {
        let device = resolve_input_device(&self.host, preferred)
            .context("No input device available")?;
        tracing::info!(
            "Capture device: {:?}",
            device.name().unwrap_or_else(|_| "<unnamed>".into())
        );

        let supported = device
            .default_input_config()
            .context("No default input config available")?;
        let sample_format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        let channels = config.channels;
        let sample_rate = config.sample_rate.0;

        let err_fn = |err| tracing::error!("Wakeword audio stream error: {}", err);
        // Input health of the foreground stream: a railed or dead mic must
        // be reported instead of silently producing an empty transcript.
        let health = Arc::clone(&self.input_health);
        health.store(crate::audio::conditioner::HEALTH_OK, Ordering::Relaxed);
        let stream = match sample_format {
            SampleFormat::F32 => {
                let mut normalizer = InputNormalizer::new(channels, sample_rate);
                let h = Arc::clone(&health);
                let mut diag = CaptureDiag::default();
                device.build_input_stream(
                    &config,
                    move |data: &[f32], _: &_| {
                        normalizer.process_f32(data, |chunk| {
                            diag.note(&chunk);
                            let _ = wakeword_tx.try_send(chunk);
                        });
                        let state = normalizer.health();
                        if state != h.load(Ordering::Relaxed) {
                            h.store(state, Ordering::Relaxed);
                            crate::audio::conditioner::warn_unhealthy(state);
                        }
                    },
                    err_fn,
                    None,
                )?
            }
            SampleFormat::I16 => {
                let mut normalizer = InputNormalizer::new(channels, sample_rate);
                let h = Arc::clone(&health);
                let mut diag = CaptureDiag::default();
                device.build_input_stream(
                    &config,
                    move |data: &[i16], _: &_| {
                        normalizer.process_i16(data, |chunk| {
                            diag.note(&chunk);
                            let _ = wakeword_tx.try_send(chunk);
                        });
                        let state = normalizer.health();
                        if state != h.load(Ordering::Relaxed) {
                            h.store(state, Ordering::Relaxed);
                            crate::audio::conditioner::warn_unhealthy(state);
                        }
                    },
                    err_fn,
                    None,
                )?
            }
            SampleFormat::U16 => {
                let mut normalizer = InputNormalizer::new(channels, sample_rate);
                let h = Arc::clone(&health);
                let mut diag = CaptureDiag::default();
                device.build_input_stream(
                    &config,
                    move |data: &[u16], _: &_| {
                        normalizer.process_u16(data, |chunk| {
                            diag.note(&chunk);
                            let _ = wakeword_tx.try_send(chunk);
                        });
                        let state = normalizer.health();
                        if state != h.load(Ordering::Relaxed) {
                            h.store(state, Ordering::Relaxed);
                            crate::audio::conditioner::warn_unhealthy(state);
                        }
                    },
                    err_fn,
                    None,
                )?
            }
            SampleFormat::I32 => {
                let mut normalizer = InputNormalizer::new(channels, sample_rate);
                let h = Arc::clone(&health);
                let mut diag = CaptureDiag::default();
                device.build_input_stream(
                    &config,
                    move |data: &[i32], _: &_| {
                        normalizer.process_i32(data, |chunk| {
                            diag.note(&chunk);
                            let _ = wakeword_tx.try_send(chunk);
                        });
                        let state = normalizer.health();
                        if state != h.load(Ordering::Relaxed) {
                            h.store(state, Ordering::Relaxed);
                            crate::audio::conditioner::warn_unhealthy(state);
                        }
                    },
                    err_fn,
                    None,
                )?
            }
            other => anyhow::bail!("Unsupported input sample format: {}", other),
        };

        stream.play()?;
        self.wakeword_stream = Some(stream);
        tracing::info!(
            "Input stream started: {:?}, {} channel(s), {} Hz -> 16 kHz mono",
            sample_format,
            channels,
            sample_rate
        );
        Ok(())
    }

    /// Stops the wakeword stream. Used to free resources when transcription takes over.
    pub fn stop_wakeword_stream(&mut self) {
        if let Some(stream) = self.wakeword_stream.take() {
            let _ = stream.pause();
        }
        // No stream, no verdict: a stale "over-driven" must not follow the
        // next session that never opened a mic.
        self.input_health
            .store(crate::audio::conditioner::HEALTH_OK, Ordering::Relaxed);
        tracing::info!("Wakeword audio stream stopped.");
    }

    /// Starts the full quality stream for whisper-rs transcription.
    /// This is strictly lazy-loaded ONLY after a wakeword fires.
    pub fn start_transcription_stream(
        &mut self,
        transcription_tx: mpsc::Sender<Vec<f32>>,
        preferred: &str,
    ) -> Result<()> {
        // Honor the microphone the user picked in the dashboard — the
        // whisper path used to open the OS default regardless, so the
        // selection only half-worked (the foreground stream used it, the
        // engine stream did not).
        let device = resolve_input_device(&self.host, preferred)
            .context("No input device available")?;
        tracing::info!(
            "Transcription capture device: {:?}",
            device.name().unwrap_or_else(|_| "<unnamed>".into())
        );

        let config = StreamConfig {
            channels: 1,
            sample_rate: cpal::SampleRate(16000), // whisper.cpp standard
            buffer_size: cpal::BufferSize::Default,
        };

        // Here dasp ring buffers accumulate exactly 2-4 seconds of audio to prevent RAM ballooning.
        // The samples are conditioned first (DC removal + soft limiting): a
        // railed mic otherwise hands whisper a wall of ±32767 and the
        // transcript is noise.
        //
        // Some devices refuse 16 kHz mono (a USB headset locked at 48 kHz
        // stereo, for example) — then fall back to the device's native
        // format and resample on the way in.
        let mut cond = InputConditioner::new(16_000);
        let tx = transcription_tx.clone();
        let stream = match device.build_input_stream(
            &config,
            move |data: &[f32], _: &_| {
                let conditioned: Vec<f32> = data
                    .iter()
                    .map(|s| cond.condition(s * i16::MAX as f32) / i16::MAX as f32)
                    .collect();
                cond.end_chunk(data.len());
                // Send chunks to transcription task
                let _ = tx.try_send(conditioned);
            },
            |err| tracing::error!("Transcription audio stream error: {}", err),
            None,
        ) {
            Ok(stream) => stream,
            Err(first_err) => {
                tracing::warn!(
                    "16 kHz mono capture refused by the device ({first_err}) — using its native format"
                );
                let native = device
                    .default_input_config()
                    .context("No default input config available")?;
                let sample_format = native.sample_format();
                let config: cpal::StreamConfig = native.into();
                let channels = config.channels;
                let rate = config.sample_rate.0;
                let mut normalizer = InputNormalizer::new(channels, rate);
                let mut cond = InputConditioner::new(16_000);
                let tx = transcription_tx.clone();
                match sample_format {
                    SampleFormat::F32 => device.build_input_stream(
                        &config,
                        move |data: &[f32], _: &_| {
                            let mut out: Vec<f32> = Vec::new();
                            normalizer.process_f32(data, |chunk| {
                                for s in chunk {
                                    out.push(s as f32 / i16::MAX as f32);
                                }
                            });
                            cond.end_chunk(out.len());
                            let _ = tx.try_send(out);
                        },
                        |err| tracing::error!("Transcription audio stream error: {}", err),
                        None,
                    )?,
                    SampleFormat::I16 => device.build_input_stream(
                        &config,
                        move |data: &[i16], _: &_| {
                            let mut out: Vec<f32> = Vec::new();
                            normalizer.process_i16(data, |chunk| {
                                for s in chunk {
                                    out.push(s as f32 / i16::MAX as f32);
                                }
                            });
                            cond.end_chunk(out.len());
                            let _ = tx.try_send(out);
                        },
                        |err| tracing::error!("Transcription audio stream error: {}", err),
                        None,
                    )?,
                    other => anyhow::bail!("Unsupported input sample format: {other}"),
                }
            }
        };

        stream.play()?;
        self.transcription_stream = Some(stream);
        tracing::info!("High-quality transcription audio stream started.");
        Ok(())
    }

    /// Stops transcription and drops the stream to return to idle RAM usage.
    pub fn stop_transcription_stream(&mut self) {
        if let Some(stream) = self.transcription_stream.take() {
            let _ = stream.pause();
        }
        self.input_health
            .store(crate::audio::conditioner::HEALTH_OK, Ordering::Relaxed);
        tracing::info!("Transcription audio stream stopped.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_mics_pass_allowlist() {
        for name in [
            "Built-in Audio Analog Stereo",
            "HDA Intel PCH: ALC236 Analog (hw:0,0)",
            "Microphone Array (Intel Smart Sound Technology)",
            "USB Microphone",
            "Rode NT-USB Microphone",
        ] {
            assert!(looks_like_mic(name), "real mic must pass: {name}");
        }
    }

    // Linux: ALSA/PipeWire enumerate a storm of pseudo/monitor devices;
    // none may pass the allowlist (real mics are in real_mics_pass_allowlist).
    #[cfg(target_os = "linux")]
    #[test]
    fn pseudo_and_monitor_devices_fail() {
        for name in [
            "PipeWire Stream",
            "PulseAudio Volume",
            "default:CARD",
            "Monitor of Built-in Analog Stereo",
            "alsa_output.pci-0000_00_1f.3.hdmi-surround71.monitor",
            "bluez_output.84_9D_4B_8E_BE_75.1.monitor",
            "Dummy Output",
            "JACK Audio",
            "default",
            "pulse",
        ] {
            assert!(!looks_like_mic(name), "pseudo device must fail: {name}");
        }
    }

    // Windows/macOS: endpoints are real, so the classifier is a permissive
    // blacklist by design — assert exactly its markers instead of the
    // Linux pseudo-device list (which does not exist there).
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn pseudo_and_monitor_devices_fail() {
        for name in [
            "Stereo Mix",
            "What U Hear",
            "What You Hear",
            "Microsoft Sound Mapper",
            "Wave Out",
            "VB-Audio Virtual Cable",
            "Aggregate Device",
            "Null Device",
            "Dummy Render",
            "Monitor of Speakers",
        ] {
            assert!(!looks_like_mic(name), "pseudo device must fail: {name}");
        }
    }
}
