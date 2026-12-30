//! One-shot CLI around Telegram's `tinyasr` Rust engine (Apache-2.0).
//!
//! QuickSTT feeds a 16 kHz mono WAV plus the downloaded TZF7 language pack,
//! Silero VAD, optional tinylid + tinypar models, and prints the transcript
//! as plain UTF-8 text on stdout. The engine process exits after every turn,
//! so no model RAM stays resident while idle.
//!
//! Usage:
//!   quickstt-tinyasr --model <pack.tzf.gz> --vad <silero_vad.onnx.gz>
//!                    [--lid <tinylid.bin.gz>] [--para <tinypar.tpar.gz>]
//!                    --wav <clip.wav> [--lang <code|auto>]
//!                    [--threads N] [--beam N]

use std::io::Read;
use std::path::{Path, PathBuf};

fn arg(args: &[String], key: &str) -> Option<String> {
    args.windows(2)
        .find(|w| w[0] == key)
        .map(|w| w[1].clone())
}

/// TinyASR expects uncompressed `.tzf` / `.onnx` / `.bin` / `.tpar`; the
/// HuggingFace packs ship gzipped. Decompress transparently by magic bytes.
fn read_model_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let mut raw = Vec::new();
    std::fs::File::open(path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?
        .read_to_end(&mut raw)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if raw.len() >= 2 && raw[0] == 0x1f && raw[1] == 0x8b {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(&raw[..])
            .read_to_end(&mut out)
            .map_err(|e| format!("cannot decompress {}: {e}", path.display()))?;
        Ok(out)
    } else {
        Ok(raw)
    }
}

/// Read any PCM WAV (int8/16/24/32 or float32, mono/stereo) into mono f32
/// samples in [-1, 1] at tinyasr's 16 kHz sample rate.
fn read_wav_16k_mono(path: &Path) -> Result<Vec<f32>, String> {
    let mut reader = hound::WavReader::open(path)
        .map_err(|e| format!("cannot open wav {}: {e}", path.display()))?;
    let spec = reader.spec();
    let channels = spec.channels.max(1) as usize;
    let src_rate = spec.sample_rate.max(1) as f64;
    let mut frames: Vec<f32> = Vec::new();
    match spec.sample_format {
        hound::SampleFormat::Int => {
            let max = (1i64 << (spec.bits_per_sample.saturating_sub(1)).min(31)) as f64;
            let max = if max <= 0.0 { 1.0 } else { max };
            let mut values = Vec::new();
            for s in reader.samples::<i32>() {
                let v = s.map_err(|e| format!("bad wav sample: {e}"))? as f64;
                values.push((v / max).clamp(-1.0, 1.0) as f32);
            }
            for chunk in values.chunks(channels) {
                frames.push(chunk.iter().sum::<f32>() / channels as f32);
            }
        }
        hound::SampleFormat::Float => {
            let mut values = Vec::new();
            for s in reader.samples::<f32>() {
                values.push(s.map_err(|e| format!("bad wav sample: {e}"))?.clamp(-1.0, 1.0));
            }
            for chunk in values.chunks(channels) {
                frames.push(chunk.iter().sum::<f32>() / channels as f32);
            }
        }
    }
    if (src_rate - tinyasr::SAMPLE_RATE as f64).abs() < 1e-6 {
        return Ok(frames);
    }
    // Linear resample (dictation WAVs already arrive at 16 kHz; this only
    // handles external/history clips at 44.1/48 kHz).
    let ratio = src_rate / tinyasr::SAMPLE_RATE as f64;
    let out_len = ((frames.len() as f64 / ratio).round() as usize).max(1);
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let lo = pos.floor() as usize;
        let hi = (lo + 1).min(frames.len().saturating_sub(1));
        let frac = (pos - lo as f64) as f32;
        let a = frames.get(lo).copied().unwrap_or(0.0);
        let b = frames.get(hi).copied().unwrap_or(a);
        out.push(a + (b - a) * frac);
    }
    Ok(out)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let model = match arg(&args, "--model") {
        Some(v) => PathBuf::from(v),
        None => {
            eprintln!("tinyasr-cli: --model <pack.tzf.gz> is required");
            std::process::exit(2);
        }
    };
    let vad = match arg(&args, "--vad") {
        Some(v) => PathBuf::from(v),
        None => {
            eprintln!("tinyasr-cli: --vad <silero_vad.onnx.gz> is required");
            std::process::exit(2);
        }
    };
    let wav = match arg(&args, "--wav") {
        Some(v) => PathBuf::from(v),
        None => {
            eprintln!("tinyasr-cli: --wav <clip.wav> is required");
            std::process::exit(2);
        }
    };
    let threads = arg(&args, "--threads")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(4)
        .clamp(1, 16);
    let beam = arg(&args, "--beam")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(tinyasr::DEFAULT_BEAM)
        .clamp(1, 8);

    if let Err(e) = run(&model, &vad, &wav, arg(&args, "--lid").map(PathBuf::from),
                       arg(&args, "--para").map(PathBuf::from),
                       arg(&args, "--lang"), threads, beam) {
        eprintln!("tinyasr-cli: {e}");
        std::process::exit(1);
    }
}

#[allow(clippy::too_many_arguments)]
fn run(
    model: &Path,
    vad: &Path,
    wav: &Path,
    lid: Option<PathBuf>,
    para: Option<PathBuf>,
    lang: Option<String>,
    threads: usize,
    beam: usize,
) -> Result<(), String> {
    let asr_bytes = read_model_bytes(model)?;
    let vad_bytes = read_model_bytes(vad)?;
    let mut models = tinyasr::Models::load(tinyasr::Files { asr: &asr_bytes, vad: &vad_bytes })
        .map_err(|e| format!("failed to load model: {e}"))?;
    models.set_threads(threads);
    if let Some(p) = para.as_deref() {
        let pbytes = read_model_bytes(p)?;
        models.set_para(Some(&pbytes)).map_err(|e| format!("tinypar: {e}"))?;
    }
    let pcm = read_wav_16k_mono(wav)?;
    let langs = models.langs();
    if langs.is_empty() {
        return Err("model lists no languages".into());
    }

    // Pick the single recognition language: explicit `--lang`, else tinylid
    // restricted to this pack's languages, else the pack's first language.
    let chosen = match lang.as_deref().map(str::trim).filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto")) {
        Some(l) => l.to_string(),
        None => {
            let detected = lid.as_deref()
                .map(read_model_bytes)
                .transpose()?
                .and_then(|bytes| tinyasr::lid::Model::from_bytes(&bytes).ok())
                .and_then(|mut m| {
                    m.set_vad(&vad_bytes).ok()?;
                    m.detect(&pcm, &langs).map(|(code, _)| code)
                });
            detected.unwrap_or_else(|| langs[0].to_string())
        }
    };

    let mut tr = tinyasr::Transcription::new(&models, &chosen, beam)
        .map_err(|e| format!("cannot start transcription: {e}"))?;
    for chunk in pcm.chunks(tinyasr::SAMPLE_RATE as usize * 2) {
        tr.push(chunk);
    }
    tr.finish();

    let mut out = String::new();
    for words in tr {
        for w in words {
            if !w.join && !out.is_empty() && !out.ends_with([' ', '\n']) {
                out.push(' ');
            }
            out.push_str(&w.text);
        }
    }
    println!("{}", out.trim());
    Ok(())
}
