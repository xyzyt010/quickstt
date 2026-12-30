//! Background model downloader.
//!
//! Downloads and installs STT models + runtime engines into
//! `~/.local/share/QuickSTT/models/` (XDG). Progress is published through
//! `AppState::status_message` so the GUI shows it in the pill/dashboard.
//!
//! URLs verified 2026-08:
//! - Vosk small en-us 0.15: https://alphacephei.com/vosk/models/vosk-model-small-en-us-0.15.zip (~40MB)
//! - libvosk.so (vosk-api v0.3.45 linux x86_64): https://github.com/alphacep/vosk-api/releases/download/v0.3.45/vosk-linux-x86_64-0.3.45.zip
//! - Parakeet TDT 0.6B v3 INT8 ONNX (transcribe-rs/Handy layout):
//!   https://huggingface.co/KasuleTrevor/parakeet-tdt-0.6b-v3-onnx-int8/resolve/main/{encoder-model.int8.onnx,encoder-model.int8.onnx.data,decoder_joint-model.int8.onnx,decoder_joint-model.int8.onnx.data,nemo128.onnx,vocab.txt}

use crate::models::catalog::{self, EngineFamily, ModelDescriptor};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing::{info, warn};

type SharedState = Arc<Mutex<crate::orchestration::AppState>>;

/// Entry point used by the orchestrator: spawn a background thread that
/// downloads `desc` and refreshes installed flags when done.
pub fn spawn_download(desc: ModelDescriptor, state: SharedState) {
    {
        // Reset byte counters up front so the dashboard shows a live
        // "0.0 / N MB • 0 B/s" row the moment a download starts.
        if let Ok(mut s) = state.lock() {
            s.download_name = desc.name.clone();
            s.download_file_label = "Starting…".into();
            s.download_received_bytes = 0;
            s.download_total_bytes = 0;
            s.download_speed_bps = 0.0;
            s.download_speed_text = "…".into();
            s.download_bytes_text = String::new();
        }
    }
    std::thread::Builder::new()
        .name(format!("dl-{}", desc.engine_family))
        .spawn(move || {
            let name = desc.name.clone();
            set_progress(&state, 0, format!("Downloading {}…", name));
            match install_model(&desc, &state) {
                Ok(()) => {
                    info!("Model installed: {}", name);
                    set_progress(&state, 100, format!("Installed: {}", name));
                    if let Ok(mut s) = state.lock() {
                        s.is_downloading = false;
                        s.download_speed_text = String::new();
                    }
                }
                Err(e) => {
                    warn!("Download failed for {}: {}", name, e);
                    set_progress(&state, 0, format!("Download failed: {}", e));
                    if let Ok(mut s) = state.lock() {
                        s.is_downloading = false;
                        s.download_speed_text = String::new();
                    }
                }
            }
            refresh_installed_flags(&state);
        })
        .expect("spawn download thread");
}

fn set_status(state: &SharedState, msg: String) {
    if let Ok(mut s) = state.lock() {
        s.status_message = msg.clone();
        s.download_status = msg;
    }
}

fn set_progress(state: &SharedState, pct: u8, msg: String) {
    if let Ok(mut s) = state.lock() {
        s.status_message = msg.clone();
        s.download_status = msg;
        s.download_progress = pct;
        s.is_downloading = pct < 100;
    }
}

/// Byte-accurate download progress with live throughput. Called throttled
/// from `download_file` (≈5Hz + on every percent step + on completion).
fn set_dl_progress(
    state: &SharedState,
    overall_pct: u8,
    msg: String,
    received: u64,
    total: u64,
    bps: f64,
    file_label: &str,
) {
    if let Ok(mut s) = state.lock() {
        s.status_message = msg.clone();
        s.download_status = msg;
        s.download_progress = overall_pct.min(100);
        s.is_downloading = overall_pct < 100;
        s.download_file_label = file_label.to_string();
        s.download_received_bytes = received;
        s.download_total_bytes = total;
        s.download_speed_bps = bps.max(0.0);
        s.download_speed_text = fmt_speed(bps);
        s.download_bytes_text = if total > 0 {
            format!("{} / {}", fmt_mb(received), fmt_mb(total))
        } else {
            fmt_mb(received)
        };
    }
}

/// Non-network stage of an install (extracting, …): keeps byte counters.
fn set_dl_stage(state: &SharedState, overall_pct: u8, msg: String, file_label: &str) {
    if let Ok(mut s) = state.lock() {
        s.status_message = msg.clone();
        s.download_status = msg;
        s.download_progress = overall_pct.min(100);
        s.is_downloading = overall_pct < 100;
        s.download_file_label = file_label.to_string();
        s.download_speed_text = String::new();
    }
}

pub fn fmt_mb(bytes: u64) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else {
        format!("{:.1} MB", b / MB)
    }
}

pub fn fmt_speed(bps: f64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    const KB: f64 = 1024.0;
    if bps >= MB {
        format!("{:.1} MB/s", bps / MB)
    } else if bps >= KB {
        format!("{:.0} KB/s", bps / KB)
    } else if bps > 0.0 {
        format!("{:.0} B/s", bps)
    } else {
        "…".to_string()
    }
}

fn refresh_installed_flags(state: &SharedState) {
    if let Ok(mut s) = state.lock() {
        let all = catalog::all_descriptors();
        for entry in s.model_entries.iter_mut() {
            if let Some(desc) = all.iter().find(|d| d.name == entry.name) {
                entry.installed = catalog::is_model_installed(desc);
            }
        }
        crate::orchestration::refresh_recommendation(&mut s);
    }
}

fn install_model(desc: &ModelDescriptor, state: &SharedState) -> anyhow::Result<()> {
    match desc.engine_family {
        EngineFamily::WhisperCpp => install_whisper(desc, state),
        EngineFamily::SherpaOnnx => install_moonshine(desc, state),
        EngineFamily::Vosk => install_vosk(desc, state),
        EngineFamily::ParakeetRust => install_parakeet(desc, state),
        EngineFamily::Phonon2 => install_phonon2(desc, state),
        EngineFamily::SenseVoice => install_sensevoice(desc, state),
        EngineFamily::Nemotron => install_nemotron(desc, state),
        EngineFamily::Qwen3Asr => install_qwen3_asr(desc, state),
        EngineFamily::Cohere => install_cohere(desc, state),
        EngineFamily::ParakeetUnified => install_parakeet_unified(desc, state),
        EngineFamily::SenseVoiceGguf => install_sensevoice_gguf(desc, state),
        EngineFamily::WhisperGguf => install_whisper_gguf(desc, state),
        EngineFamily::TranscribePsy2 => install_transcribepsy2(desc, state),
        EngineFamily::Lfm3Audio => install_lfm3_audio(desc, state),
        EngineFamily::Whistle => install_whistle(desc, state),
        EngineFamily::TinyAsr => install_tinyasr(desc, state),
        EngineFamily::Canary => install_canary(desc, state),
        EngineFamily::Photon => install_photon(desc, state),
        // Canary-Qwen weights (~5GB) arrive via NeMo itself on first GPU
        // load (pip env + NVIDIA GPU required) — our downloader never
        // fetches them, per request. Surface setup instructions instead.
        EngineFamily::CanaryQwen => anyhow::bail!(
            "Canary-Qwen needs an NVIDIA GPU, Python 3.10+ with CUDA torch, and: pip install \"nemo_toolkit[asr]\" — then select it and weights auto-download on first run"
        ),
        // Hosted API: nothing to download. Reached only if a UI path calls
        // download explicitly; the card itself shows "Select"/"Use" (installed).
        EngineFamily::Groq | EngineFamily::OpenAi | EngineFamily::Deepgram => Ok(()),
        _ => anyhow::bail!("No download source registered for {}", desc.name),
    }
}

// ── HTTP helpers ──

fn http_get(url: &str) -> anyhow::Result<ureq::Response> {
    Ok(ureq::get(url)
        .timeout(std::time::Duration::from_secs(600))
        .call()?)
}

/// Which file of a (possibly multi-file) model install is downloading.
/// `index`/`count` drive the accurate overall percent across files.
pub struct FileDl<'a> {
    pub label: &'a str,
    pub index: usize,
    pub count: usize,
}

/// Stream a URL to a file with byte-accurate progress + live MB/s.
/// State writes are throttled (≈5Hz, every percent step, and completion).
/// `pub(crate)`: reused by the disfluency tagger fetch.
///
/// Large files use N parallel ranged connections — this source (the
/// HuggingFace CDN) throttles per connection (measured ~0.3 MB/s single vs
/// ~7 MB/s over four on the same link) — anything else falls back to a plain
/// single stream.
pub(crate) fn download_file(url: &str, dest: &Path, state: &SharedState, file: &FileDl) -> anyhow::Result<()> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if let Some(total) = probe_content_total(url) {
        let workers: usize = if total >= 64 * 1_048_576 {
            6
        } else if total >= 8 * 1_048_576 {
            4
        } else {
            1
        };
        if workers > 1 {
            match download_file_parallel(url, dest, state, file, total, workers) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    warn!("parallel download failed ({}), falling back to single stream", e);
                }
            }
        }
    }
    download_file_single(url, dest, state, file)
}

/// Total size when the source honors ranged requests (`Range: bytes=0-0` →
/// 206 + `Content-Range: bytes 0-0/TOTAL`). `None` → single stream only.
fn probe_content_total(url: &str) -> Option<u64> {
    let resp = ureq::get(url)
        .set("Range", "bytes=0-0")
        .timeout(std::time::Duration::from_secs(60))
        .call()
        .ok()?;
    if resp.status() != 206 {
        return None;
    }
    let total = resp
        .header("Content-Range")?
        .rsplit('/')
        .next()?
        .trim()
        .parse::<u64>()
        .ok()?;
    (total > 0).then_some(total)
}

/// One ranged-chunk fetch with retries, writing at `start` through a file
/// handle owned by the calling worker; bumps `received` per read so the
/// monitor shows live speed. (A retried chunk re-counts its partial bytes —
/// rare, and the display clamps.)
fn fetch_range(
    url: &str,
    start: u64,
    end_incl: u64,
    out: &mut std::fs::File,
    received: &std::sync::atomic::AtomicU64,
) -> anyhow::Result<()> {
    use std::io::{Seek, SeekFrom};
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    let mut last_err: Option<anyhow::Error> = None;
    for attempt in 0..3u64 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(700 * attempt));
        }
        let resp = match ureq::get(url)
            .set("Range", &format!("bytes={start}-{end_incl}"))
            .timeout(Duration::from_secs(600))
            .call()
        {
            Ok(r) => r,
            Err(e) => {
                last_err = Some(anyhow::Error::new(e).context("range request"));
                continue;
            }
        };
        if resp.status() != 206 {
            anyhow::bail!("range request rejected (HTTP {})", resp.status());
        }
        out.seek(SeekFrom::Start(start))?;
        let mut reader = resp.into_reader();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            received.fetch_add(n as u64, Ordering::Relaxed);
        }
        return Ok(());
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("range request failed")))
}

/// N work-stealing chunk workers → one preallocated file; this thread is the
/// progress monitor (aggregate MB/s + percent). The file is preallocated to
/// its final size so every worker writes straight at its offset — no
/// assembly pass, and a crash leaves an obvious oversized-but-partial file.
fn download_file_parallel(
    url: &str,
    dest: &Path,
    state: &SharedState,
    file: &FileDl,
    total: u64,
    workers: usize,
) -> anyhow::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    let model = state
        .lock()
        .map(|s| s.download_name.clone())
        .unwrap_or_default();
    {
        let f = std::fs::File::create(dest)?;
        f.set_len(total)?;
    }
    // Pre-seed totals so the dashboard shows "0.0 / N MB" immediately.
    set_dl_progress(
        state,
        ((file.index as f64 / file.count.max(1) as f64) * 100.0) as u8,
        format!("Downloading {} — {}…", model, file.label),
        0,
        total,
        0.0,
        file.label,
    );

    let received = Arc::new(AtomicU64::new(0));
    let next = Arc::new(AtomicU64::new(0));
    let fail: Arc<Mutex<Option<anyhow::Error>>> = Arc::new(Mutex::new(None));
    // ~file/4 per worker, clamped 4-24 MB: a slow connection never strands
    // the tail, a fast one amortizes request overhead.
    let chunk = ((total / (workers as u64 * 4)).clamp(4 * 1_048_576, 24 * 1_048_576)).min(total);

    let mut handles = Vec::with_capacity(workers);
    for _ in 0..workers {
        let url = url.to_string();
        let dest = dest.to_path_buf();
        let received = received.clone();
        let next = next.clone();
        let fail = fail.clone();
        handles.push(
            std::thread::Builder::new()
                .name("dl-chunk".into())
                .spawn(move || {
                    let mut out = match std::fs::OpenOptions::new().write(true).open(&dest) {
                        Ok(f) => f,
                        Err(e) => {
                            if let Ok(mut g) = fail.lock() {
                                if g.is_none() {
                                    *g = Some(anyhow::Error::new(e).context("open dest"));
                                }
                            }
                            return;
                        }
                    };
                    loop {
                        if fail.lock().map(|g| g.is_some()).unwrap_or(true) {
                            return; // Another worker failed: stop early.
                        }
                        let start = next.fetch_add(chunk, Ordering::Relaxed);
                        if start >= total {
                            return;
                        }
                        let end = (start + chunk - 1).min(total - 1);
                        if let Err(e) = fetch_range(&url, start, end, &mut out, &received) {
                            if let Ok(mut g) = fail.lock() {
                                if g.is_none() {
                                    *g = Some(e);
                                }
                            }
                            return;
                        }
                    }
                })
                .expect("spawn dl chunk"),
        );
    }

    // Progress monitor: aggregate MB/s + percent while workers run.
    let t0 = Instant::now();
    let mut last_emit = Instant::now() - Duration::from_secs(10);
    let mut last_bytes = 0u64;
    let mut last_pct = 255u8;
    let mut ema_bps = 0.0f64;
    loop {
        let done = handles.iter().all(|h| h.is_finished());
        let now = Instant::now();
        let got = received.load(Ordering::Relaxed);
        let file_frac = (got as f64 / total as f64).min(1.0);
        let overall =
            (((file.index as f64 + file_frac) / file.count.max(1) as f64) * 100.0) as u8;
        if now.duration_since(last_emit) >= Duration::from_millis(200)
            || overall != last_pct
            || done
        {
            let dt = now.duration_since(last_emit).as_secs_f64().max(1e-3);
            let inst = got.saturating_sub(last_bytes) as f64 / dt;
            ema_bps = if ema_bps <= 0.0 {
                inst
            } else {
                0.35 * inst + 0.65 * ema_bps
            };
            let avg = got as f64 / t0.elapsed().as_secs_f64().max(1e-3);
            let bps = (0.7 * ema_bps + 0.3 * avg).max(0.0);
            set_dl_progress(
                state,
                overall.min(100),
                format!(
                    "Downloading {} — {} • {} / {} • {}",
                    model,
                    file.label,
                    fmt_mb(got),
                    fmt_mb(total),
                    fmt_speed(bps)
                ),
                got,
                total,
                bps,
                file.label,
            );
            last_emit = now;
            last_bytes = got;
            last_pct = overall;
        }
        if done {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    for h in handles {
        let _ = h.join();
    }
    if let Some(e) = fail.lock().ok().and_then(|mut g| g.take()) {
        return Err(e);
    }
    let got = received.load(Ordering::Relaxed);
    if got < total {
        anyhow::bail!("incomplete download: {got} of {total} bytes");
    }
    // Final exact 100% of this file's share.
    let overall = (((file.index as f64 + 1.0) / file.count.max(1) as f64) * 100.0) as u8;
    let avg = got as f64 / t0.elapsed().as_secs_f64().max(1e-3);
    set_dl_progress(
        state,
        overall.min(100),
        format!(
            "Downloading {} — {} • {} • {}",
            model,
            file.label,
            fmt_mb(got),
            fmt_speed(avg)
        ),
        got,
        total.max(got),
        avg,
        file.label,
    );
    Ok(())
}

/// Plain single-connection stream (the pre-parallel path; also the fallback).
fn download_file_single(url: &str, dest: &Path, state: &SharedState, file: &FileDl) -> anyhow::Result<()> {
    use std::time::{Duration, Instant};
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let model = state
        .lock()
        .map(|s| s.download_name.clone())
        .unwrap_or_default();
    let resp = http_get(url)?;
    let total = resp
        .header("Content-Length")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    // Pre-seed totals so the dashboard shows "0.0 / 473.0 MB" immediately.
    set_dl_progress(
        state,
        ((file.index as f64 / file.count.max(1) as f64) * 100.0) as u8,
        format!("Downloading {} — {}…", model, file.label),
        0,
        total,
        0.0,
        file.label,
    );
    let mut reader = resp.into_reader();
    let mut out = std::fs::File::create(dest)?;
    let mut buf = [0u8; 64 * 1024];
    let mut received: u64 = 0;
    let t0 = Instant::now();
    let mut last_emit = Instant::now() - Duration::from_secs(10);
    let mut last_bytes = 0u64;
    let mut last_pct = 255u8;
    let mut ema_bps = 0.0f64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        received += n as u64;
        let file_frac = if total > 0 {
            (received as f64 / total as f64).min(1.0)
        } else {
            0.0
        };
        let overall =
            (((file.index as f64 + file_frac) / file.count.max(1) as f64) * 100.0) as u8;
        let now = Instant::now();
        let done = total > 0 && received >= total;
        if overall != last_pct || now.duration_since(last_emit) >= Duration::from_millis(200) || done {
            let dt = now.duration_since(last_emit).as_secs_f64().max(1e-3);
            let inst = (received - last_bytes) as f64 / dt;
            ema_bps = if ema_bps <= 0.0 {
                inst
            } else {
                0.35 * inst + 0.65 * ema_bps
            };
            // Blend in the whole-transfer average so the number stays honest
            // on bursty connections.
            let avg = received as f64 / t0.elapsed().as_secs_f64().max(1e-3);
            let bps = (0.7 * ema_bps + 0.3 * avg).max(0.0);
            let msg = if total > 0 {
                format!(
                    "Downloading {} — {} • {} / {} • {}",
                    model,
                    file.label,
                    fmt_mb(received),
                    fmt_mb(total),
                    fmt_speed(bps)
                )
            } else {
                format!(
                    "Downloading {} — {} • {} • {}",
                    model,
                    file.label,
                    fmt_mb(received),
                    fmt_speed(bps)
                )
            };
            set_dl_progress(state, overall.min(100), msg, received, total, bps, file.label);
            last_emit = now;
            last_bytes = received;
            last_pct = overall;
        }
    }
    // Final exact 100% of this file's share (servers sometimes under-report
    // Content-Length by a few bytes).
    let overall = (((file.index as f64 + 1.0) / file.count.max(1) as f64) * 100.0) as u8;
    let avg = received as f64 / t0.elapsed().as_secs_f64().max(1e-3);
    set_dl_progress(
        state,
        overall.min(100),
        format!(
            "Downloading {} — {} • {} • {}",
            model,
            file.label,
            fmt_mb(received),
            fmt_speed(avg)
        ),
        received,
        total.max(received),
        avg,
        file.label,
    );
    Ok(())
}

fn extract_zip(zip_path: &Path, out_dir: &Path, strip_first_component: bool) -> anyhow::Result<()> {
    let file = std::fs::File::open(zip_path)?;
    let mut archive = zip::ZipArchive::new(std::io::BufReader::new(file))?;
    std::fs::create_dir_all(out_dir)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let raw_name = entry.name().to_string();
        if entry.is_dir() {
            continue;
        }
        let rel: PathBuf = {
            let p = PathBuf::from(raw_name.replace('\\', "/"));
            if strip_first_component {
                p.components().skip(1).collect()
            } else {
                p
            }
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        let dest = out_dir.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::File::create(&dest)?;
        std::io::copy(&mut entry, &mut out)?;
    }
    Ok(())
}

fn tmp_zip(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("quickstt");
    let _ = std::fs::create_dir_all(&dir);
    dir.join(name)
}

// ── Per-model installers ──

fn install_vosk(desc: &ModelDescriptor, state: &SharedState) -> anyhow::Result<()> {
    let models_root = catalog::models_root();
    let model_dir = models_root.join(&desc.model_dir);

    let (url, zip_name) = match desc.model_dir.as_str() {
        "vosk/en_us_0.22_lgraph" => (
            "https://alphacephei.com/vosk/models/vosk-model-en-us-0.22-lgraph.zip",
            "vosk-model-en-us-0.22-lgraph.zip",
        ),
        "vosk/small_en_in_0.4" => (
            "https://alphacephei.com/vosk/models/vosk-model-small-en-in-0.4.zip",
            "vosk-model-small-en-in-0.4.zip",
        ),
        "vosk/small_de_0.15" => (
            "https://alphacephei.com/vosk/models/vosk-model-small-de-0.15.zip",
            "vosk-model-small-de-0.15.zip",
        ),
        _ => (
            "https://alphacephei.com/vosk/models/vosk-model-small-en-us-0.15.zip",
            "vosk-model-small-en-us-0.15.zip",
        ),
    };

    // 1. Acoustic/language model
    let zpath = tmp_zip(zip_name);
    download_file(
        url,
        &zpath,
        state,
        &FileDl {
            label: zip_name,
            index: 0,
            count: 2,
        },
    )?;
    set_dl_stage(state, 88, format!("Extracting {}…", desc.name), "Extracting…");
    let _ = std::fs::remove_dir_all(&model_dir);
    extract_zip(&zpath, &model_dir, true)?;
    let _ = std::fs::remove_file(&zpath);

    // 2. Runtime engine: platform-specific Vosk shared library + its MinGW
    // deps on Windows (libvosk.dll alone fails to load without libgcc /
    // libstdc++ / libwinpthread alongside it — the exact "no output at all"
    // failure seen on Windows).
    #[cfg(target_os = "windows")]
    {
        set_status(state, "Downloading libvosk runtime (Windows)…".into());
        let rtpath = tmp_zip("vosk-win64-0.3.42.zip");
        // Only re-download when the DLL set is incomplete.
        let rt_dir = models_root.join("runtimes/vosk");
        let need_rt = !rt_dir.join("libvosk.dll").exists()
            || !rt_dir.join("libgcc_s_seh-1.dll").exists()
            || !rt_dir.join("libstdc++-6.dll").exists()
            || !rt_dir.join("libwinpthread-1.dll").exists();
        if need_rt {
            download_file(
                "https://github.com/alphacep/vosk-api/releases/download/v0.3.42/vosk-win64-0.3.42.zip",
                &rtpath,
                state,
                &FileDl {
                    label: "vosk-win64-0.3.42.zip",
                    index: 1,
                    count: 2,
                },
            )?;
            set_dl_stage(state, 96, "Extracting libvosk.dll…".into(), "Extracting…");
            std::fs::create_dir_all(&rt_dir)?;
            extract_zip(&rtpath, &rt_dir, false)?;
            let _ = std::fs::remove_file(&rtpath);
            // The zip nests files under vosk-win64-0.3.42/ — flatten the DLLs up.
            for dll in [
                "libvosk.dll",
                "libgcc_s_seh-1.dll",
                "libstdc++-6.dll",
                "libwinpthread-1.dll",
            ] {
                if !rt_dir.join(dll).exists() {
                    if let Some(found) = find_file(&rt_dir, dll) {
                        let _ = std::fs::rename(&found, rt_dir.join(dll));
                    }
                }
            }
        }
        // Also seed from the repo-bundled copy when present (offline installs).
        seed_vosk_dlls_from_repo(&rt_dir);
    }
    #[cfg(not(target_os = "windows"))]
    {
        set_status(state, "Downloading libvosk runtime…".into());
        let rtpath = tmp_zip("vosk-linux-x86_64-0.3.45.zip");
        download_file(
            "https://github.com/alphacep/vosk-api/releases/download/v0.3.45/vosk-linux-x86_64-0.3.45.zip",
            &rtpath,
            state,
            &FileDl {
                label: "vosk-linux-x86_64-0.3.45.zip",
                index: 1,
                count: 2,
            },
        )?;
        let rt_dir = models_root.join("runtimes/vosk");
        set_dl_stage(state, 96, "Extracting libvosk.so…".into(), "Extracting…");
        extract_zip(&rtpath, &rt_dir, true)?;
        let _ = std::fs::remove_file(&rtpath);
        // The archive contains libvosk.so at its root; ensure expected location.
        if !rt_dir.join("libvosk.so").exists() {
            if let Some(found) = find_file(&rt_dir, "libvosk.so") {
                std::fs::rename(&found, rt_dir.join("libvosk.so"))?;
            }
        }
        #[cfg(unix)]
        {
            let so = rt_dir.join("libvosk.so");
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = std::fs::metadata(&so) {
                let mut perm = meta.permissions();
                perm.set_mode(perm.mode() | 0o755);
                let _ = std::fs::set_permissions(&so, perm);
            }
        }
    }
    Ok(())
}

/// Copy the repo-bundled MinGW DLLs next to an existing libvosk.dll when the
/// downloader ran offline (the DLLs ship in vosk_api/vosk-win64-0.3.42/).
#[cfg(target_os = "windows")]
fn seed_vosk_dlls_from_repo(rt_dir: &std::path::Path) {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_default();
    let mut roots = vec![
        exe_dir.join("../vosk_api/vosk-win64-0.3.42"),
        exe_dir.join("../../vosk_api/vosk-win64-0.3.42"),
    ];
    // Workspace layout when running from target/{debug,release}.
    if let Some(ws) = exe_dir.parent().and_then(|p| p.parent()) {
        roots.push(ws.join("vosk_api/vosk-win64-0.3.42"));
        roots.push(ws.join("QuickSTT_App/../vosk_api/vosk-win64-0.3.42"));
    }
    for root in roots {
        for dll in [
            "libgcc_s_seh-1.dll",
            "libstdc++-6.dll",
            "libwinpthread-1.dll",
        ] {
            let dest = rt_dir.join(dll);
            if dest.exists() {
                continue;
            }
            let src = root.join(dll);
            if src.exists() {
                let _ = std::fs::copy(&src, &dest);
            }
        }
    }
}

const PARAKEET_BASE: &str =
    "https://huggingface.co/KasuleTrevor/parakeet-tdt-0.6b-v3-onnx-int8/resolve/main";
const PARAKEET_FILES: &[&str] = &[
    "encoder-model.int8.onnx",
    "encoder-model.int8.onnx.data",
    "decoder_joint-model.int8.onnx",
    "decoder_joint-model.int8.onnx.data",
    "nemo128.onnx",
    "vocab.txt",
];

fn install_parakeet(desc: &ModelDescriptor, state: &SharedState) -> anyhow::Result<()> {
    let models_root = catalog::models_root();
    let model_dir = models_root.join(&desc.model_dir);
    std::fs::create_dir_all(&model_dir)?;

    // 0. ONNX Runtime shared library (official MS release built on Ubuntu
    //    20.04 → glibc 2.31, works on Mint 21/22). parakeet_engine uses
    //    ort/load-dynamic and is pointed at it via ORT_DYLIB_PATH.
    #[cfg(target_os = "linux")]
    install_onnxruntime_linux(state)?;

    for (i, fname) in PARAKEET_FILES.iter().enumerate() {
        let url = format!("{}/{}", PARAKEET_BASE, fname);
        let dest = model_dir.join(fname);
        download_file(
            &url,
            &dest,
            state,
            &FileDl {
                label: fname,
                index: i,
                count: PARAKEET_FILES.len(),
            },
        )?;
    }
    Ok(())
}

// ── Phonon-2 0.6B (Fermion Research, CC-BY-4.0) ──
// Fermion's 164MB artifact is a custom five-value container only their
// Python/torch runtime decodes; the ONNX route (bit-verified conversion,
// byte-identical tokenizer) runs on the ONNX Runtime stack this app already
// ships for Parakeet. Files follow the onnx-asr nemo-conformer-tdt layout
// parakeet_engine/transcribe-rs consumes — identical artifacts on every OS
// (CPU engine on Windows/Linux/macOS). Attribution chain per CC-BY-4.0:
// NVIDIA Parakeet TDT 0.6B v3 → Fermion Research Phonon-2 → ONNX conversion
// by Tiyuvta; NOTICE + license text are fetched alongside the weights.
const PHONON2_ONNX_REV: &str = "12c9688bbc4fc52d23c1a66ca873fd3ac6ed4408";
const PHONON2_ONNX_BASE: &str = "https://huggingface.co/tiyuvta/Phonon-2-ONNX/resolve";
const PHONON2_UPSTREAM_REV: &str = "7e153e4054c0a10db6d47d6fff5c062d4c77c154";
const PHONON2_UPSTREAM_BASE: &str =
    "https://huggingface.co/FermionResearch/Phonon-2/resolve";
/// (remote file, local file name, "complete" floor in bytes)
const PHONON2_FILES: &[(&str, &str, u64)] = &[
    ("encoder-model.int8.onnx", "encoder-model.int8.onnx", 500_000_000),
    ("decoder_joint-model.int8.onnx", "decoder_joint-model.int8.onnx", 60_000_000),
    // Upstream names the 128-bin mel front end `preprocessor-model.onnx`;
    // the onnx-asr layout (and transcribe-rs) resolve it as `nemo128.onnx`.
    ("preprocessor-model.onnx", "nemo128.onnx", 1_000_000),
    ("vocab.txt", "vocab.txt", 80_000),
];
/// CC-BY-4.0 attribution ride-alongs (best-effort; the model is fully
/// usable without them, so a fetch hiccup must not fail the install).
const PHONON2_ATTRIBUTION: &[(&str, &str, u64)] = &[
    ("NOTICE", "NOTICE-Phonon-2.txt", 2_000),
    ("LICENSE-WEIGHTS-CC-BY-4.0.txt", "LICENSE-WEIGHTS-CC-BY-4.0.txt", 10_000),
];

fn install_phonon2(desc: &ModelDescriptor, state: &SharedState) -> anyhow::Result<()> {
    let models_root = catalog::models_root();
    let model_dir = models_root.join(&desc.model_dir);
    std::fs::create_dir_all(&model_dir)?;

    // Same ONNX Runtime provisioning as the Parakeet installer on Linux
    // (shared runtimes/parakeet/libonnxruntime.so, loaded via ORT_DYLIB_PATH).
    #[cfg(target_os = "linux")]
    install_onnxruntime_linux(state)?;

    set_status(
        state,
        "Downloading Phonon-2 0.6B INT8 (Fermion Research, ~656MB)…".into(),
    );
    let total = PHONON2_FILES.len() + PHONON2_ATTRIBUTION.len();
    for (i, &(remote, local, min_bytes)) in PHONON2_FILES.iter().enumerate() {
        let dest = model_dir.join(local);
        if dest
            .metadata()
            .map(|m| m.len() >= min_bytes)
            .unwrap_or(false)
        {
            continue; // already complete
        }
        let url = format!("{}/{}/{}", PHONON2_ONNX_BASE, PHONON2_ONNX_REV, remote);
        download_file(
            &url,
            &dest,
            state,
            &FileDl {
                label: local,
                index: i,
                count: total,
            },
        )?;
    }
    for (j, &(remote, local, min_bytes)) in PHONON2_ATTRIBUTION.iter().enumerate() {
        let dest = model_dir.join(local);
        if dest
            .metadata()
            .map(|m| m.len() >= min_bytes)
            .unwrap_or(false)
        {
            continue;
        }
        let url = format!(
            "{}/{}/{}",
            PHONON2_UPSTREAM_BASE, PHONON2_UPSTREAM_REV, remote
        );
        let _ = download_file(
            &url,
            &dest,
            state,
            &FileDl {
                label: local,
                index: PHONON2_FILES.len() + j,
                count: total,
            },
        );
    }
    Ok(())
}

// SenseVoice Small int8 ONNX — sherpa-onnx export of FunAudioLLM/SenseVoice
// (pinned revision; byte-for-byte identical to the reference install already
// used for validation: model.int8.onnx 239,233,841 B, tokens.txt 315,894 B).
const SENSEVOICE_REPO: &str =
    "csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17";
const SENSEVOICE_REV: &str = "2365baeacb507f821a0c8120fcee3d484dba7a07";
const SENSEVOICE_FILES: &[(&str, u64)] = &[
    ("model.int8.onnx", 230_000_000),
    ("tokens.txt", 300_000),
    ("LICENSE", 40),
];

fn install_sensevoice(desc: &ModelDescriptor, state: &SharedState) -> anyhow::Result<()> {
    let models_root = catalog::models_root();
    let model_dir = models_root.join(&desc.model_dir);
    std::fs::create_dir_all(&model_dir)?;

    // Same ONNX Runtime provisioning as Parakeet/Phonon on Linux (shared
    // runtimes/parakeet/libonnxruntime.so via ORT_DYLIB_PATH). Windows and
    // Android resolve their onnxruntime without this.
    #[cfg(target_os = "linux")]
    install_onnxruntime_linux(state)?;

    set_status(
        state,
        "Downloading SenseVoice Small Multilingual INT8 (~229MB)…".into(),
    );
    for (i, &(remote, min_bytes)) in SENSEVOICE_FILES.iter().enumerate() {
        let dest = model_dir.join(remote);
        if dest
            .metadata()
            .map(|m| m.len() >= min_bytes)
            .unwrap_or(false)
        {
            continue; // already complete
        }
        let url = format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            SENSEVOICE_REPO, SENSEVOICE_REV, remote
        );
        // Weights + token table are required; the license stub is
        // attribution-only (best-effort, like Phonon's).
        let result = download_file(
            &url,
            &dest,
            state,
            &FileDl {
                label: remote,
                index: i,
                count: SENSEVOICE_FILES.len(),
            },
        );
        if remote != "LICENSE" {
            result?;
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn install_onnxruntime_linux(state: &SharedState) -> anyhow::Result<()> {
    const ORT_URL: &str =
        "https://github.com/microsoft/onnxruntime/releases/download/v1.19.2/onnxruntime-linux-x64-1.19.2.tgz";
    let rt_dir = catalog::models_root().join("runtimes/parakeet");
    let dest_so = rt_dir.join("libonnxruntime.so");
    if dest_so.exists() {
        return Ok(());
    }
    set_status(state, "Downloading ONNX Runtime…".into());
    let tgz = tmp_zip("onnxruntime-linux-x64-1.19.2.tgz");
    download_file(
        ORT_URL,
        &tgz,
        state,
        &FileDl {
            label: "onnxruntime.tgz",
            index: 0,
            count: 1,
        },
    )?;
    set_dl_stage(state, 96, "Extracting ONNX Runtime…".into(), "Extracting…");
    let unpack = tmp_zip("ort-unpack");
    let _ = std::fs::remove_dir_all(&unpack);
    std::fs::create_dir_all(&unpack)?;
    let f = std::fs::File::open(&tgz)?;
    let gz = flate2::read::GzDecoder::new(std::io::BufReader::new(f));
    let mut archive = tar::Archive::new(gz);
    archive.unpack(&unpack)?;
    // locate lib/libonnxruntime.so.1.19.2 inside the extracted tree
    let src = find_file(&unpack, "libonnxruntime.so.1.19.2")
        .or_else(|| find_file(&unpack, "libonnxruntime.so"));
    if let Some(src) = src {
        std::fs::create_dir_all(&rt_dir)?;
        std::fs::copy(&src, &dest_so)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = std::fs::metadata(&dest_so) {
                let mut perm = meta.permissions();
                perm.set_mode(perm.mode() | 0o755);
                let _ = std::fs::set_permissions(&dest_so, perm);
            }
        }
    } else {
        anyhow::bail!("onnxruntime archive did not contain libonnxruntime.so");
    }
    let _ = std::fs::remove_file(&tgz);
    let _ = std::fs::remove_dir_all(&unpack);
    Ok(())
}

/// Download + install the on-demand GPU runtime pack (Vulkan/DirectML
/// libraries) from this version's GitHub release, extracted beside the
/// engines under the tools root. The default install is CPU-only;
/// GPU machines fetch this once (Settings → Speech Models).
pub fn spawn_gpu_pack_download(state: SharedState) {
    let Some(url) = crate::models::gpu_runtime::pack_url() else {
        set_status(
            &state,
            "GPU runtime pack is not available for this platform.".into(),
        );
        return;
    };
    {
        if let Ok(mut s) = state.lock() {
            s.download_name = "GPU runtime".into();
            s.download_file_label = "Starting…".into();
            s.download_received_bytes = 0;
            s.download_total_bytes = 0;
            s.download_speed_bps = 0.0;
            s.download_speed_text = "…".into();
            s.download_bytes_text = String::new();
        }
    }
    std::thread::Builder::new()
        .name("dl-gpu-runtime".to_string())
        .spawn(move || {
            set_progress(&state, 0, "Downloading GPU runtime…".into());
            let work = || -> anyhow::Result<()> {
                use anyhow::Context as _;
                let rt_dir = catalog::models_root().join("runtimes/gpu");
                std::fs::create_dir_all(&rt_dir)?;
                let zip_path = rt_dir.join("gpu-pack.zip");
                download_file(
                    &url,
                    &zip_path,
                    &state,
                    &FileDl {
                        label: "gpu-runtime.zip",
                        index: 0,
                        count: 1,
                    },
                )?;
                set_dl_stage(&state, 96, "Installing GPU runtime…".into(), "Extracting…");
                let root = crate::models::gpu_runtime::extract_root()
                    .context("engine tools directory not found")?;
                let f = std::fs::File::open(&zip_path)?;
                let mut archive = zip::ZipArchive::new(f)?;
                for i in 0..archive.len() {
                    let mut entry = archive.by_index(i)?;
                    let Some(rel) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
                        continue;
                    };
                    if entry.is_dir() {
                        continue;
                    }
                    let dest = root.join(&rel);
                    if let Some(parent) = dest.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    let mut out = std::fs::File::create(&dest)?;
                    std::io::copy(&mut entry, &mut out)?;
                }
                let _ = std::fs::remove_file(&zip_path);
                // Honest failure: an empty/wrong-arch pack (alpha.84's Linux
                // pack shipped empty) must not report success.
                if !crate::models::gpu_runtime::pack_installed() {
                    anyhow::bail!(
                        "downloaded pack contained no GPU libraries for this platform"
                    );
                }
                Ok(())
            };
            match work() {
                Ok(()) => {
                    info!("GPU runtime pack installed");
                    set_progress(&state, 100, "GPU runtime installed".into());
                }
                Err(e) => {
                    warn!("GPU runtime download failed: {e:#}");
                    set_progress(&state, 0, format!("GPU runtime download failed: {e}"));
                }
            }
            if let Ok(mut s) = state.lock() {
                s.is_downloading = false;
                s.download_speed_text = String::new();
            }
        })
        .expect("spawn gpu download thread");
}

fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let stack = vec![dir.to_path_buf()];
    let mut queue = stack;
    while let Some(cur) = queue.pop() {
        if let Ok(entries) = std::fs::read_dir(&cur) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    queue.push(p);
                } else if p.file_name().map(|f| f == name).unwrap_or(false) {
                    return Some(p);
                }
            }
        }
    }
    None
}

// ── Nemotron 3.5 ASR Streaming 0.6B (transcribe.cpp GGUF) ──
// Q4_K_M is the working CPU quant (473MB, verified clean JFK decode;
// the shipped Q8_0 batch decodes to all-<unk> on this engine). Q4 is also
// 34% smaller and faster on CPU — the efficient native choice.

const NEMOTRON_Q4_URL: &str =
    "https://huggingface.co/handy-computer/nemotron-3.5-asr-streaming-0.6b-gguf/resolve/main/nemotron-3.5-asr-streaming-0.6b-Q4_K_M.gguf";

fn install_nemotron(desc: &ModelDescriptor, state: &SharedState) -> anyhow::Result<()> {
    let models_root = catalog::models_root();
    let model_dir = models_root.join(&desc.model_dir);
    std::fs::create_dir_all(&model_dir)?;
    set_status(state, "Downloading Nemotron 3.5 ASR Streaming Q4_K_M (473MB, CPU-optimised)…".into());
    let dest = model_dir.join("nemotron-3.5-asr-streaming-0.6b-Q4_K_M.gguf");
    if dest.exists() && std::fs::metadata(&dest).map(|m| m.len() > 400_000_000).unwrap_or(false) {
        return Ok(());
    }
    download_file(
        NEMOTRON_Q4_URL,
        &dest,
        state,
        &FileDl {
            label: "nemotron-3.5-asr-streaming-0.6b-Q4_K_M.gguf",
            index: 0,
            count: 1,
        },
    )?;
    // Remove the broken Q8_0 if it sits alongside (the worker prefers Q8 by
    // name and would keep returning <unk>). Keep it only when Q4 is missing.
    let q8 = model_dir.join("nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf");
    if q8.exists() && dest.exists() {
        let _ = std::fs::remove_file(&q8);
    }
    Ok(())
}

// ── Qwen3-ASR 0.6B (transcribe.cpp GGUF) ──
// Alibaba Qwen3-ASR-0.6B (Apache-2.0), GGUF port by Handy. Offline
// multilingual (30 languages, in-model auto detect). Q4_K_M is the CPU
// default: 589,560,480 B (562 MiB), 2.26% WER on LibriSpeech test-clean.
// Pinned revision keeps the bytes reproducible; the worker ships with the app.

const QWEN3_ASR_REPO: &str = "handy-computer/Qwen3-ASR-0.6B-gguf";
const QWEN3_ASR_REV: &str = "7e7c69a577fa2725dfedbe34b5e999336e30a19b";
const QWEN3_ASR_Q4: &str = "Qwen3-ASR-0.6B-Q4_K_M.gguf";

fn install_qwen3_asr(desc: &ModelDescriptor, state: &SharedState) -> anyhow::Result<()> {
    let models_root = catalog::models_root();
    let model_dir = models_root.join(&desc.model_dir);
    std::fs::create_dir_all(&model_dir)?;
    let dest = model_dir.join(QWEN3_ASR_Q4);
    if dest
        .metadata()
        .map(|m| m.len() >= 580_000_000)
        .unwrap_or(false)
    {
        return Ok(());
    }
    set_status(
        state,
        "Downloading Qwen3-ASR 0.6B Q4_K_M (562MB, 30-language offline)…".into(),
    );
    let url = format!(
        "https://huggingface.co/{}/resolve/{}/{}",
        QWEN3_ASR_REPO, QWEN3_ASR_REV, QWEN3_ASR_Q4
    );
    download_file(
        &url,
        &dest,
        state,
        &FileDl {
            label: QWEN3_ASR_Q4,
            index: 0,
            count: 1,
        },
    )?;
    Ok(())
}

// ── transcribe.cpp GGUF models (Cohere / Parakeet Unified / SenseVoice-Small) ──
// Handy GGUF ports for transcribe.cpp. One weights file per model; the
// per-model "quant" param selects int4 (Q4_K_M, default) .. int8 (Q8_0).
// GPU (Vulkan) and CPU run the SAME file on the transcribe.cpp worker, so
// there is no separate GPU download.

const COHERE_REPO_NANO: &str = "handy-computer/cohere-transcribe-2.0-nano-gguf";
const COHERE_REPO_2B: &str = "handy-computer/cohere-transcribe-2.0-gguf";
const PARAKEET_UNIFIED_REPO: &str = "handy-computer/parakeet-unified-en-0.6b-gguf";
const SENSEVOICE_GGUF_REPO: &str = "handy-computer/SenseVoiceSmall-gguf";
const WHISPER_GGUF_REPO: &str = "handy-computer/whisper-small-gguf";
const TRANSCRIBEPSY2_REPO_06B: &str = "qvac/TranscribePsy2-0.6B-ggufs";
const TRANSCRIBEPSY2_REPO_250M: &str = "qvac/TranscribePsy2-250M-EU-sub-ggufs";

/// Read the user's int4..int8 choice now (the lock is released before any
/// download work so the UI thread never blocks on us).
fn tcpp_quant_of(
    desc: &ModelDescriptor,
    state: &SharedState,
) -> anyhow::Result<&'static str> {
    let st = state
        .lock()
        .map_err(|_| anyhow::anyhow!("app state lock poisoned"))?;
    Ok(catalog::tcpp_quant(
        desc.param_value(&st.settings.model_params, "quant"),
    ))
}

fn install_tcpp_gguf(
    desc: &ModelDescriptor,
    state: &SharedState,
    repo: &str,
    file: &str,
    cleanup_prefix: &str,
    label: &str,
) -> anyhow::Result<()> {
    let models_root = catalog::models_root();
    let model_dir = models_root.join(&desc.model_dir);
    std::fs::create_dir_all(&model_dir)?;
    let dest = model_dir.join(file);
    // Q4 is the smallest file; 80% of the descriptor's int4 size is a safe
    // completeness floor for every quant (partial downloads re-download).
    let min_bytes = desc.size_mb as u64 * 800_000;
    if dest.metadata().map(|m| m.len() >= min_bytes).unwrap_or(false) {
        return Ok(());
    }
    set_status(
        state,
        format!("Downloading {label} ({} MB, int4–int8)…", desc.size_mb),
    );
    let url = format!("https://huggingface.co/{repo}/resolve/main/{file}");
    download_file(
        &url,
        &dest,
        state,
        &FileDl {
            label: file,
            index: 0,
            count: 1,
        },
    )?;

    // One weights file per model: drop other quants so the engine's
    // int4-first preference can never pick an older download over this one.
    if let Ok(rd) = std::fs::read_dir(&model_dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with(cleanup_prefix) && n.ends_with(".gguf") && n != file {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    Ok(())
}

fn install_cohere(desc: &ModelDescriptor, state: &SharedState) -> anyhow::Result<()> {
    let quant = tcpp_quant_of(desc, state)?;
    let file = catalog::cohere_gguf_name(&desc.model_dir, quant);
    let (repo, label) = if desc.model_dir.contains("nano") {
        (COHERE_REPO_NANO, "Cohere Transcribe 2.0 Nano 450M")
    } else {
        (COHERE_REPO_2B, "Cohere Transcribe 2.0 2B")
    };
    install_tcpp_gguf(desc, state, repo, &file, "cohere-transcribe", label)
}

fn install_parakeet_unified(
    desc: &ModelDescriptor,
    state: &SharedState,
) -> anyhow::Result<()> {
    let quant = tcpp_quant_of(desc, state)?;
    let file = catalog::parakeet_unified_gguf_name(&desc.model_dir, quant);
    install_tcpp_gguf(
        desc,
        state,
        PARAKEET_UNIFIED_REPO,
        &file,
        "parakeet-unified-en-0.6b-",
        "Parakeet Unified EN 0.6B",
    )
}

fn install_sensevoice_gguf(
    desc: &ModelDescriptor,
    state: &SharedState,
) -> anyhow::Result<()> {
    let quant = tcpp_quant_of(desc, state)?;
    let file = catalog::sensevoice_gguf_name(&desc.model_dir, quant);
    install_tcpp_gguf(
        desc,
        state,
        SENSEVOICE_GGUF_REPO,
        &file,
        "SenseVoiceSmall-",
        "SenseVoice-Small",
    )
}

fn install_whisper_gguf(desc: &ModelDescriptor, state: &SharedState) -> anyhow::Result<()> {
    let quant = tcpp_quant_of(desc, state)?;
    let file = catalog::whisper_gguf_name(&desc.model_dir, quant);
    install_tcpp_gguf(
        desc,
        state,
        WHISPER_GGUF_REPO,
        &file,
        "whisper-small-",
        "Whisper Small",
    )
}

fn install_transcribepsy2(desc: &ModelDescriptor, state: &SharedState) -> anyhow::Result<()> {
    let quant = {
        let st = state
            .lock()
            .map_err(|_| anyhow::anyhow!("app state lock poisoned"))?;
        catalog::psy_quant(desc.param_value(&st.settings.model_params, "quant"))
    };
    let file = catalog::transcribepsy2_gguf_name(&desc.model_dir, quant);
    let (repo, label) = if desc.model_dir.contains("250m") {
        (TRANSCRIBEPSY2_REPO_250M, "TranscribePsy2 250M EU")
    } else {
        (TRANSCRIBEPSY2_REPO_06B, "TranscribePsy2 0.6B")
    };
    install_tcpp_gguf(desc, state, repo, &file, "transcribepsy2-", label)
}

// ── Liquid AI LFM3-Audio-2B (llama.cpp GGUF, b11960 / v0.8.0+) ──
// LFM Open License v1.0. Two files ship per quant pair, both required:
// the speech LLM GGUF (Q4_0 or Q4_K_M) and the matching mmproj (audio
// encoder, quant-matched by Liquid so the whole package stays 4-bit).
// Pinned revision keeps the bytes reproducible; integrity is enforced by
// byte-size floors on both files (GGUF sha256s are published on the
// model card — add them here if the downloader grows checksum support).

const LFM3_AUDIO_REPO: &str = "LiquidAI/LFM3-Audio-2B-GGUF";
const LFM3_AUDIO_REV: &str = "39670cb5c42e9c4bfe046519ba7ffbe47f9552ad";

fn install_lfm3_audio(desc: &ModelDescriptor, state: &SharedState) -> anyhow::Result<()> {
    let models_root = catalog::models_root();
    let model_dir = models_root.join(&desc.model_dir);
    std::fs::create_dir_all(&model_dir)?;

    // Quant is pinned by the descriptor's model_dir; never guess from order.
    let (model_file, model_floor, mmproj_file, mmproj_floor) =
        if desc.model_dir.ends_with("q4_0") {
            (
                "LFM3-Audio-2B-Q4_0.gguf",
                1_000_000_000u64,
                "mmproj-LFM3-Audio-2B-Q4_0.gguf",
                150_000_000u64,
            )
        } else {
            (
                "LFM3-Audio-2B-Q4_K_M.gguf",
                1_050_000_000,
                "mmproj-LFM3-Audio-2B-Q4_K_M.gguf",
                160_000_000,
            )
        };

    let model_dest = model_dir.join(model_file);
    let mmproj_dest = model_dir.join(mmproj_file);
    let model_ok = model_dest
        .metadata()
        .map(|m| m.len() >= model_floor)
        .unwrap_or(false);
    // Any mmproj present counts: Liquid ships quant-matched mmprojs but the
    // F16 mmproj with a Q4 body is a valid, common pairing.
    let mmproj_ok = std::fs::read_dir(&model_dir)
        .map(|rd| {
            rd.flatten().any(|e| {
                let n = e.file_name().to_string_lossy().to_lowercase();
                n.starts_with("mmproj-LFM3-Audio-2B")
                    && n.ends_with(".gguf")
                    && e.metadata().map(|m| m.len() >= 150_000_000).unwrap_or(false)
            })
        })
        .unwrap_or(false);
    if model_ok && mmproj_ok {
        return Ok(());
    }

    // Q4_0 pair: 1,049,613,856 + 161,393,408 B; Q4_K_M pair: 1,099,626,016 + 172,418,048 B.
    let total_mb = if desc.model_dir.ends_with("q4_0") {
        1155
    } else {
        1213
    };
    set_status(
        state,
        format!(
            "Downloading LFM3-Audio-2B (~{} MB: speech LLM + audio encoder)…",
            total_mb
        ),
    );

    let mut files = vec![(model_file, &model_dest, model_floor)];
    if !mmproj_ok {
        files.push((mmproj_file, &mmproj_dest, mmproj_floor));
    }
    for (i, (name, dest, floor)) in files.iter().enumerate() {
        let already = dest
            .metadata()
            .map(|m| m.len() >= *floor)
            .unwrap_or(false);
        if already {
            continue;
        }
        let url = format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            LFM3_AUDIO_REPO, LFM3_AUDIO_REV, name
        );
        download_file(
            &url,
            dest.as_path(),
            state,
            &FileDl {
                label: name,
                index: i,
                count: files.len(),
            },
        )?;
    }

    // Ship the license with the weights (LFM Open License v1.0). Failure to
    // fetch it must never fail the model install — the weights are the point.
    let license_dest = model_dir.join("LFM-LICENSE.txt");
    if !license_dest.exists() {
        let url = format!(
            "https://huggingface.co/{}/resolve/{}/LICENSE",
            LFM3_AUDIO_REPO, LFM3_AUDIO_REV
        );
        match download_file(
            &url,
            &license_dest,
            state,
            &FileDl {
                label: "LICENSE",
                index: 2,
                count: 3,
            },
        ) {
            Ok(()) => {}
            Err(e) => warn!("LFM3-Audio LICENSE fetch failed (non-fatal): {e:#}"),
        }
    }
    Ok(())
}

// ── Cactus Whistle (`.cact` + Cactus engine) ──
// Apache-2.0, 16.9 MB single container, 7 languages, CPU-only. The runtime is
// the per-OS Cactus engine binary (~1.6 MB) — the CLI built from the same
// engine as the Python `cactus` package; it is fetched from the pinned
// `Cactus-Compute/cactus` release and staged in models/runtimes/whistle so
// engine detection finds it even for portable installs. (Earlier builds
// fetched a `needle` path from the needle3 repo, which only carries model
// weights and 404s.)

const WHISTLE_REPO: &str = "Cactus-Compute/whistle";
const WHISTLE_REV: &str = "main";
const CACTUS_REPO: &str = "Cactus-Compute/cactus";
const CACTUS_RELEASE: &str = "releases/4.1.1"; // pinned engine release train

fn install_whistle(desc: &ModelDescriptor, state: &SharedState) -> anyhow::Result<()> {
    let models_root = catalog::models_root();
    let model_dir = models_root.join(&desc.model_dir);
    std::fs::create_dir_all(&model_dir)?;

    set_status(state, "Downloading Cactus Whistle 16M (17MB, 7 languages)…".into());

    // 1. Model container.
    let cact = model_dir.join("whistle.cact");
    if !cact
        .metadata()
        .map(|m| m.len() >= 16_000_000)
        .unwrap_or(false)
    {
        let url = format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            WHISTLE_REPO, WHISTLE_REV, "whistle.cact"
        );
        download_file(
            &url,
            &cact,
            state,
            &FileDl {
                label: "whistle.cact",
                index: 0,
                count: 2,
            },
        )?;
    }

    // 2. Model config (tiny, attribution/metadata; best-effort).
    let cfg = model_dir.join("config.json");
    if !cfg.exists() {
        let url = format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            WHISTLE_REPO, WHISTLE_REV, "config.json"
        );
        let _ = download_file(
            &url,
            &cfg,
            state,
            &FileDl {
                label: "config.json",
                index: 1,
                count: 2,
            },
        );
    }

    // 3. Runtime binary for this OS.
    install_needle_runtime(state)?;
    Ok(())
}

fn install_needle_runtime(state: &SharedState) -> anyhow::Result<()> {
    let rt_dir = catalog::models_root().join("runtimes/whistle");
    std::fs::create_dir_all(&rt_dir)?;

    // Per-OS Cactus engine binary from the pinned release. The old staging
    // name `needle(.exe)` is still accepted by engine detection so existing
    // installs keep working; new installs stage `cactus(.exe)`.
    let (dest_name, remote) = if cfg!(target_os = "windows") && cfg!(target_arch = "x86_64") {
        ("cactus.exe", "windows-x86_64/cactus.exe")
    } else if cfg!(target_os = "windows") {
        ("cactus.exe", "windows-arm64/cactus.exe")
    } else if cfg!(target_os = "linux") && cfg!(target_arch = "x86_64") {
        ("cactus", "linux-x86_64/cactus")
    } else if cfg!(target_os = "linux") && cfg!(target_arch = "aarch64") {
        ("cactus", "linux-arm64/cactus")
    } else {
        // No runnable CLI target on this platform; the model still installs
        // and engine detection reports the missing runtime.
        return Ok(());
    };

    let dest = rt_dir.join(dest_name);
    if dest
        .metadata()
        .map(|m| m.len() >= 1_000_000)
        .unwrap_or(false)
    {
        return Ok(());
    }
    set_status(state, "Downloading Cactus engine runtime…".into());
    let url = format!(
        "https://huggingface.co/{}/resolve/main/{}/{}",
        CACTUS_REPO, CACTUS_RELEASE, remote
    );
    download_file(
        &url,
        &dest,
        state,
        &FileDl {
            label: dest_name,
            index: 0,
            count: 1,
        },
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(&dest) {
            let mut perm = meta.permissions();
            perm.set_mode(perm.mode() | 0o755);
            let _ = std::fs::set_permissions(&dest, perm);
        }
    }
    Ok(())
}

// ── Whisper.cpp GGML (Tiny EN Q5_1 + Large v3 Turbo Q8_0) ──
// Same whisper.cpp CPU runtime for both (best overall for Whisper, no other
// runtime): the CLI auto-handles any ggml-*.bin. URLs match the C++ registry.

const WHISPER_TINY_Q5_URL: &str =
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny.en-q5_1.bin";
const WHISPER_LARGE_TURBO_Q8_URL: &str =
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q8_0.bin";

fn install_whisper(desc: &ModelDescriptor, state: &SharedState) -> anyhow::Result<()> {
    let models_root = catalog::models_root();
    let model_dir = models_root.join(&desc.model_dir);
    std::fs::create_dir_all(&model_dir)?;
    let (url, file, min_size, label) = if desc.model_dir.contains("large_v3_turbo") {
        (
            WHISPER_LARGE_TURBO_Q8_URL,
            "ggml-large-v3-turbo-q8_0.bin",
            700_000_000u64,
            "Whisper Large v3 Turbo Q8_0 (~800MB)",
        )
    } else {
        (
            WHISPER_TINY_Q5_URL,
            "ggml-tiny.en-q5_1.bin",
            30_000_000u64,
            "Whisper Tiny EN Q5_1 (32MB)",
        )
    };
    set_status(state, format!("Downloading {}…", label));
    let dest = model_dir.join(file);
    if dest.exists() && std::fs::metadata(&dest).map(|m| m.len() > min_size).unwrap_or(false) {
        return Ok(());
    }
    download_file(url, &dest, state, &FileDl { label: file, index: 0, count: 1 })?;
    Ok(())
}

// ── Canary 180M Flash (Handy GGUF, CPU Q5_K_M 151MB) ──
// Registered for 1-click download only — never fetched automatically.
// Runtime is the Handy transcribe worker (same as Nemotron); see engine.rs.

const CANARY_Q5_URL: &str =
    "https://huggingface.co/handy-computer/canary-180m-flash-gguf/resolve/main/canary-180m-flash-Q5_K_M.gguf";

fn install_canary(desc: &ModelDescriptor, state: &SharedState) -> anyhow::Result<()> {
    let models_root = catalog::models_root();
    let model_dir = models_root.join(&desc.model_dir);
    std::fs::create_dir_all(&model_dir)?;
    set_status(state, "Downloading Canary 180M Flash Q5_K_M (151MB, CPU)…".into());
    let dest = model_dir.join("canary-180m-flash-Q5_K_M.gguf");
    if dest.exists() && std::fs::metadata(&dest).map(|m| m.len() > 140_000_000).unwrap_or(false) {
        return Ok(());
    }
    download_file(
        CANARY_Q5_URL,
        &dest,
        state,
        &FileDl {
            label: "canary-180m-flash-Q5_K_M.gguf",
            index: 0,
            count: 1,
        },
    )?;
    Ok(())
}

// ── Moondream Photon checkpoints (Ultra 1.26GB / Redux 178MB) ──
// Plain HuggingFace files (safetensors + tokenizer + config); the Photon
// Python runtime reads them from its own HF cache at worker start, so this
// local copy is the offline record + what the installed-flag checks.
// Registered for 1-click download only — never fetched automatically.

fn photon_repo_id(desc: &ModelDescriptor) -> Option<&'static str> {
    crate::models::catalog::photon_repo_id(&desc.model_dir)
}

fn install_photon(desc: &ModelDescriptor, state: &SharedState) -> anyhow::Result<()> {
    let repo = photon_repo_id(desc)
        .ok_or_else(|| anyhow::anyhow!("No Photon repo registered for {}", desc.name))?;
    // Ultra ships 3 files; Redux adds ternary.json (same loop covers both).
    let files: &[(&str, u64)] = if desc.model_dir.contains("parakeet_redux") {
        &[
            ("model.safetensors", 170_000_000),
            ("config.json", 1_000),
            ("ternary.json", 1_000),
            ("tokenizer.json", 100_000),
        ]
    } else {
        &[
            ("model.safetensors", 1_200_000_000),
            ("config.json", 500),
            ("tokenizer.json", 100_000),
        ]
    };
    let models_root = catalog::models_root();
    let model_dir = models_root.join(&desc.model_dir);
    std::fs::create_dir_all(&model_dir)?;
    set_status(
        state,
        format!("Downloading {} ({} files, Photon)…", desc.name, files.len()),
    );
    for (i, (file, min_size)) in files.iter().enumerate() {
        let dest = model_dir.join(file);
        if dest.exists()
            && std::fs::metadata(&dest).map(|m| m.len() > *min_size).unwrap_or(false)
        {
            continue;
        }
        let url = format!("https://huggingface.co/{}/resolve/main/{}", repo, file);
        download_file(
            &url,
            &dest,
            state,
            &FileDl {
                label: file,
                index: i,
                count: files.len(),
            },
        )?;
    }
    Ok(())
}

// ── Moonshine v2 Base En (sherpa-onnx, 135M INT8) ──
// Native runtime: sherpa-onnx-offline (CPU, 4 threads) with the official
// quantized ONNX bundle — the same tarball the C++ app ships. The old
// downloader fetched HuggingFace safetensors (PyTorch, unusable by the ONNX
// CLI) into the same dir, which is exactly why Moonshine "never output text".

const MOONSHINE_BASE_TAR_URL: &str =
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-moonshine-base-en-quantized-2026-02-27.tar.bz2";

fn install_moonshine(desc: &ModelDescriptor, state: &SharedState) -> anyhow::Result<()> {
    let models_root = catalog::models_root();
    let model_dir = models_root.join(&desc.model_dir);
    std::fs::create_dir_all(&model_dir)?;
    // Already installed when the ONNX trio is present — never clobber a good
    // install with a re-download (and never drop safetensors here).
    if model_dir.join("encoder_model.ort").exists()
        && model_dir.join("decoder_model_merged.ort").exists()
        && model_dir.join("tokens.txt").exists()
    {
        return Ok(());
    }
    set_status(state, "Downloading Moonshine v2 Base En (135M INT8, CPU)…".into());
    let tbz = tmp_zip("sherpa-onnx-moonshine-base-en-quantized.tar.bz2");
    download_file(
        MOONSHINE_BASE_TAR_URL,
        &tbz,
        state,
        &FileDl {
            label: "moonshine-base-en.tar.bz2",
            index: 0,
            count: 1,
        },
    )?;
    set_dl_stage(state, 96, "Extracting Moonshine…".into(), "Extracting…");
    extract_tar_bz2(&tbz, &model_dir)?;
    let _ = std::fs::remove_file(&tbz);
    // The tarball may nest files one level deep — flatten the trio up.
    for f in ["encoder_model.ort", "decoder_model_merged.ort", "tokens.txt"] {
        if !model_dir.join(f).exists() {
            if let Some(found) = find_file(&model_dir, f) {
                let _ = std::fs::rename(&found, model_dir.join(f));
            }
        }
    }
    if !model_dir.join("encoder_model.ort").exists() {
        anyhow::bail!("Moonshine archive did not contain encoder_model.ort");
    }
    Ok(())
}

fn extract_tar_bz2(archive: &std::path::Path, out_dir: &std::path::Path) -> anyhow::Result<()> {
    let f = std::fs::File::open(archive)?;
    let bz = bzip2::read::BzDecoder::new(std::io::BufReader::new(f));
    let mut tar = tar::Archive::new(bz);
    tar.unpack(out_dir)?;
    Ok(())
}

// ── Telegram TinyASR (INT4 Zipformer2 packs) ──
// Apache-2.0, ~30–38 MB gzipped per language pack, hosted on HuggingFace at
// TelegramMessenger/TinyASR. Shared Silero VAD, tinylid (78-language ID)
// and tinypar (paragraph formatting) are staged once under
// models/runtimes/tinyasr; the `quickstt-tinyasr` CLI ships inside the app's
// tools/tinyasr directory (built alongside the desktop binary on every OS).
const TINYASR_REPO: &str = "TelegramMessenger/TinyASR";
const TINYASR_REV: &str = "main";

fn install_tinyasr(desc: &ModelDescriptor, state: &SharedState) -> anyhow::Result<()> {
    let Some(pack) = catalog::tinyasr_pack(desc) else {
        anyhow::bail!("Invalid TinyASR language pack: {}", desc.model_dir);
    };
    let model_dir = catalog::models_root().join(&desc.model_dir);
    let rt_dir = catalog::tinyasr_runtime_dir();
    std::fs::create_dir_all(&model_dir)?;
    std::fs::create_dir_all(&rt_dir)?;

    let files = [
        (format!("{pack}.tzf.gz"), model_dir.join(format!("{pack}.tzf.gz")), 20_000_000u64),
        ("silero_vad.onnx.gz".to_string(), rt_dir.join("silero_vad.onnx.gz"), 1_000_000),
        ("tinylid.bin.gz".to_string(), rt_dir.join("tinylid.bin.gz"), 2_000_000),
        ("tinypar.tpar.gz".to_string(), rt_dir.join("tinypar.tpar.gz"), 100_000),
    ];
    let total = files.len();
    set_status(state, format!("Downloading Telegram TinyASR ({pack}, ~{} MB)…", desc.size_mb));

    for (idx, (remote, dest, min_size)) in files.iter().enumerate() {
        if dest.metadata().map(|m| m.len() >= *min_size).unwrap_or(false) {
            continue;
        }
        let url = format!(
            "https://huggingface.co/{TINYASR_REPO}/resolve/{TINYASR_REV}/models/{remote}"
        );
        download_file(
            &url,
            dest,
            state,
            &FileDl {
                label: remote,
                index: idx,
                count: total,
            },
        )?;
        if dest.metadata().map(|m| m.len() < *min_size).unwrap_or(true) {
            let _ = std::fs::remove_file(dest);
            anyhow::bail!("{remote} download was truncated; please retry");
        }
    }
    Ok(())
}

