use crate::models::catalog::{EngineFamily, ModelDescriptor};
use anyhow::{Context, Result};
use once_cell::sync::Lazy;
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{info, warn};

/// Never flash a terminal window when spawning transcription helpers.
#[cfg(target_os = "windows")]
fn no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
}
#[cfg(not(target_os = "windows"))]
fn no_window(_cmd: &mut Command) {}

/// PIDs of every persistent STT/cleanup worker process, registered at spawn
/// and unregistered at drop. The UI watchdog snapshots this list to kill a
/// hung worker by PID. It must NOT go through the session mutexes: a worker
/// wedged in `read_line` holds its session lock for the whole request, so
/// the old `*_child_pid()` accessors blocked the UI on exactly the hang they
/// were meant to clear. This registry's lock is only ever held for the
/// duration of a push/remove.
static WORKER_PIDS: Lazy<Mutex<Vec<u32>>> = Lazy::new(|| Mutex::new(Vec::new()));

pub fn register_worker_pid(pid: u32) {
    if let Ok(mut v) = WORKER_PIDS.lock() {
        if !v.contains(&pid) {
            v.push(pid);
        }
    }
}

pub fn unregister_worker_pid(pid: u32) {
    if let Ok(mut v) = WORKER_PIDS.lock() {
        v.retain(|p| *p != pid);
    }
}

/// Snapshot of all live persistent-worker PIDs (STT workers + cleanup
/// worker) for the UI hung-engine watchdog.
pub fn hung_worker_pids() -> Vec<u32> {
    WORKER_PIDS.lock().map(|v| v.clone()).unwrap_or_default()
}

/// Per-word timings reported by the last engine run for a wav, keyed by
/// the wav path the transcribe thread used. Engines that print word
/// timestamps (transcribe-cli `--timestamps word`, Groq/OpenAI verbose
/// JSON, Deepgram words) populate this; orchestration drains it into the
/// history row for synced playback highlight. Worker-path turns leave it
/// empty (the UI estimates proportionally).
static WORD_TIMES: Lazy<Mutex<std::collections::HashMap<PathBuf, Vec<(String, f32, f32)>>>> =
    Lazy::new(|| Mutex::new(std::collections::HashMap::new()));

pub fn store_word_times(wav_path: &Path, times: Vec<(String, f32, f32)>) {
    if times.is_empty() {
        return;
    }
    if let Ok(mut m) = WORD_TIMES.lock() {
        m.insert(wav_path.to_path_buf(), times);
    }
}

pub fn take_word_times(wav_path: &Path) -> Vec<(String, f32, f32)> {
    WORD_TIMES
        .lock()
        .ok()
        .and_then(|mut m| m.remove(wav_path))
        .unwrap_or_default()
}

/// Parse transcribe-cli word-timestamp lines: `[   2.42 ->    2.56] word`.
fn parse_word_timestamp_lines(stdout: &str) -> Vec<(String, f32, f32)> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let t = line.trim();
        let Some(rest) = t.strip_prefix('[') else {
            continue;
        };
        let Some((range, word)) = rest.split_once(']') else {
            continue;
        };
        let Some((a, b)) = range.split_once("->") else {
            continue;
        };
        let (Ok(start), Ok(end)) = (a.trim().parse::<f32>(), b.trim().parse::<f32>()) else {
            continue;
        };
        let word = word.trim();
        if word.is_empty() {
            continue;
        }
        out.push((word.to_string(), start, end));
    }
    out
}

/// Join parsed word tokens back into a transcript (timestamp-line output
/// carries no separate `text:` line on some engine builds).
fn join_word_times(times: &[(String, f32, f32)]) -> String {
    times
        .iter()
        .map(|(w, _, _)| w.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Run a one-shot engine command with stdout/stderr captured (like
/// `Command::output`) but a hard deadline: on expiry the child is killed
/// and an error returned. `output()` alone blocks forever on a wedged
/// GPU/Vulkan process — the transcribe thread never returns, `pending_
/// transcribes` never decrements, and the pill sits in "Transcribing…"
/// until the UI watchdog fires (and even then the zombie thread could
/// deliver stale text later). Reader threads drain both pipes
/// concurrently so a chatty engine cannot deadlock on a full pipe.
fn run_bounded_output(cmd: &mut Command, timeout: Duration) -> Result<Output> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().context("Failed to spawn engine")?;
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_thread = std::thread::Builder::new()
        .name("engine-stdout".into())
        .spawn(move || {
            let mut buf = Vec::new();
            if let Some(p) = out_pipe.as_mut() {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        })
        .ok();
    let err_thread = std::thread::Builder::new()
        .name("engine-stderr".into())
        .spawn(move || {
            let mut buf = Vec::new();
            if let Some(p) = err_pipe.as_mut() {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        })
        .ok();
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    warn!(
                        "engine {:?} exceeded {:?} — killing hung process",
                        cmd.get_program(),
                        timeout
                    );
                    let _ = child.kill();
                    let _ = child.wait();
                    anyhow::bail!(
                        "engine timed out after {}s (killed)",
                        timeout.as_secs()
                    );
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                let _ = child.kill();
                return Err(e).context("engine wait failed");
            }
        }
    };
    let stdout = out_thread.and_then(|t| t.join().ok()).unwrap_or_default();
    let stderr = err_thread.and_then(|t| t.join().ok()).unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Per-utterance engine deadline scaled to the audio length (load time +
/// generous decode headroom), clamped so a wedged process always dies and
/// the turn always completes.
fn engine_timeout(wav_path: &Path) -> Duration {
    let dur_secs = hound::WavReader::open(wav_path)
        .ok()
        .map(|r| r.duration() as f64 / r.spec().sample_rate.max(1) as f64)
        .unwrap_or(30.0);
    let secs = (30.0 + 4.0 * dur_secs).clamp(60.0, 600.0);
    Duration::from_secs(secs as u64)
}

#[derive(Clone)]
pub struct SttEngineConfig {
    pub whisper_cli_path: Option<PathBuf>,
    pub sherpa_onnx_path: Option<PathBuf>,
    pub parakeet_engine_path: Option<PathBuf>,
    /// QVAC `parakeet` engine CLI (tools/qvac_parakeet) for TranscribePsy2
    /// GGUF models — one-shot per utterance.
    pub qvac_parakeet_path: Option<PathBuf>,
    pub vosk_path: Option<PathBuf>,
    pub nemotron_path: Option<PathBuf>,
    /// Cactus engine CLI for Whistle `.cact` models (one-shot per turn,
    /// or `--audio-stream` chunked decode when the user selects stream mode).
    pub whistle_path: Option<PathBuf>,
    /// Telegram TinyASR one-shot CLI (`quickstt-tinyasr`, built from the
    /// Apache-2.0 tinyasr Rust engine) for the INT4 language packs.
    pub tinyasr_path: Option<PathBuf>,
    /// llama.cpp `llama-cli` (b11960 / v0.8.0+) for LFM3-Audio-2B GGUF models.
    pub lfm3_audio_path: Option<PathBuf>,
    /// Persistent Photon worker script (tools/photon/photon_worker.py).
    pub photon_worker_path: Option<PathBuf>,
    /// Python interpreter that has `moondream` installed (probed once).
    pub photon_python: Option<PathBuf>,
    /// Persistent Canary-Qwen worker script (tools/canary/canary_worker.py).
    pub canary_worker_path: Option<PathBuf>,
    /// Extra engine binaries to try when the primary one fails. A stale
    /// build (e.g. an old system-wide whisper-cli compiled with
    /// -march=native) dies with SIGILL on other CPUs; the next candidate
    /// usually works, so one broken binary must not break all STT.
    pub whisper_cli_fallbacks: Vec<PathBuf>,
    pub nemotron_fallbacks: Vec<PathBuf>,
    pub whistle_fallbacks: Vec<PathBuf>,
    pub tinyasr_fallbacks: Vec<PathBuf>,
    pub lfm3_audio_fallbacks: Vec<PathBuf>,
}

/// Probe well-known Python launchers; returns the first that runs.
/// (Windows: `python` from the Store/python.org install, `py` launcher.)
#[cfg(target_os = "windows")]
fn probe_python() -> Option<PathBuf> {
    for name in ["python", "python3", "py"] {
        let mut cmd = Command::new(name);
        no_window(&mut cmd);
        if cmd
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            return Some(PathBuf::from(name));
        }
    }
    None
}

#[cfg(not(target_os = "windows"))]
fn probe_python() -> Option<PathBuf> {
    for name in ["python3", "python"] {
        let mut cmd = Command::new(name);
        if cmd
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            return Some(PathBuf::from(name));
        }
    }
    None
}

impl SttEngineConfig {
    pub fn detect() -> Self {        let mut exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .unwrap_or_default();

        if exe_dir.ends_with("debug") || exe_dir.ends_with("release") {
            if let Some(ws_root) = exe_dir.parent().and_then(|p| p.parent()) {
                let app_dir = ws_root.join("QuickSTT_App");
                if app_dir.exists() {
                    exe_dir = app_dir;
                }
            }
        }

        let models_root = crate::models::catalog::models_root();
        
        let exe_ext = if cfg!(target_os = "windows") { ".exe" } else { "" };
        // Engines bundled WITH the app always win over anything installed
        // system-wide. The deb/AppImage layout is <prefix>/bin/quickstt +
        // <prefix>/lib/quickstt/tools/...; the portable tree is <dir>/quickstt
        // + <dir>/tools/.... A stale copy in /usr/lib/quickstt (older release,
        // different build flags) must never shadow the app's own binaries:
        // an old whisper-cli/transcribe-cli built with -march=native dies
        // with SIGILL ("Illegal instruction") on other CPUs, and the app
        // then reports "Transcribe failed" for every single utterance even
        // though the model and the audio are fine.
        let bundled_tools = exe_dir.join("../lib/quickstt/tools");
        let whisper_candidates = [
            bundled_tools.join(format!("whisper_cpp/whisper-cli{}", exe_ext)),
            exe_dir.join(format!("tools/whisper_cpp/whisper-cli{}", exe_ext)),
            models_root.join(format!("runtimes/whisper_cpp/cpu/whisper-cli{}", exe_ext)),
            models_root.join(format!("runtimes/whisper_cpp/whisper-cli{}", exe_ext)),
            PathBuf::from(format!("/usr/lib/quickstt/tools/whisper_cpp/whisper-cli{}", exe_ext)),
            exe_dir.join(format!("whisper-cli{}", exe_ext)),
        ];
        
        let sherpa_candidates = [
            bundled_tools.join(format!("sherpa_onnx/bin/sherpa-onnx-offline{}", exe_ext)),
            models_root.join(format!("runtimes/sherpa_onnx/cpu/bin/sherpa-onnx-offline{}", exe_ext)),
            models_root.join(format!("runtimes/sherpa_onnx/sherpa-onnx-offline{}", exe_ext)),
            exe_dir.join(format!("runtimes/sherpa_onnx/cpu/bin/sherpa-onnx-offline{}", exe_ext)),
            PathBuf::from(format!("/usr/lib/quickstt/tools/sherpa_onnx/bin/sherpa-onnx-offline{}", exe_ext)),
            exe_dir.join(format!("sherpa-onnx-offline{}", exe_ext)),
        ];
        
        // Staged name carries the QuickSTT prefix so the resident worker is
        // identifiable (and its RAM attributable) in Task Manager; the old
        // upstream name remains a fallback for dev/third_party builds.
        let parakeet_candidates = [
            bundled_tools.join(format!("parakeet/quickstt-parakeet-engine{}", exe_ext)),
            exe_dir.join(format!("tools/parakeet/quickstt-parakeet-engine{}", exe_ext)),
            models_root.join(format!("runtimes/parakeet/quickstt-parakeet-engine{}", exe_ext)),
            PathBuf::from(format!("/usr/lib/quickstt/tools/parakeet/quickstt-parakeet-engine{}", exe_ext)),
            bundled_tools.join(format!("parakeet/parakeet_engine{}", exe_ext)),
            exe_dir.join(format!("tools/parakeet/parakeet_engine{}", exe_ext)),
            models_root.join(format!("runtimes/parakeet/parakeet_engine{}", exe_ext)),
            PathBuf::from(format!("/usr/lib/quickstt/tools/parakeet/parakeet_engine{}", exe_ext)),
        ];

        // QVAC parakeet engine (TranscribePsy2 GGUFs). Ships under
        // tools/qvac_parakeet next to its ggml shared libraries, staged as
        // quickstt-qvac-parakeet (Task Manager identity); plain `parakeet`
        // remains a dev-build fallback.
        let qvac_candidates = [
            bundled_tools.join(format!("qvac_parakeet/quickstt-qvac-parakeet{}", exe_ext)),
            exe_dir.join(format!("tools/qvac_parakeet/quickstt-qvac-parakeet{}", exe_ext)),
            models_root.join(format!("runtimes/qvac_parakeet/quickstt-qvac-parakeet{}", exe_ext)),
            PathBuf::from(format!("/usr/lib/quickstt/tools/qvac_parakeet/quickstt-qvac-parakeet{}", exe_ext)),
            bundled_tools.join(format!("qvac_parakeet/parakeet{}", exe_ext)),
            exe_dir.join(format!("tools/qvac_parakeet/parakeet{}", exe_ext)),
            models_root.join(format!("runtimes/qvac_parakeet/parakeet{}", exe_ext)),
            PathBuf::from(format!("/usr/lib/quickstt/tools/qvac_parakeet/parakeet{}", exe_ext)),
        ];

        // Vosk: libvosk.so is loaded by native stt_service; Rust-side helper binary (optional)
        let vosk_candidates = [
            exe_dir.join(format!("tools/vosk/vosk_transcriber{}", exe_ext)),
            models_root.join(format!("runtimes/vosk/vosk_transcriber{}", exe_ext)),
            models_root.join(format!("vosk/small_en_us_0.15{}", "")),
        ];
        // Nemotron 3.5 streaming: prefer the persistent Handy worker
        // (tools/nemotron/nemotron_engine + transcribe.dll + ggml) — it is
        // the exact Handy stack, stable on CPU/iGPU, and speaks the same
        // JSON load/transcribe protocol as parakeet_engine. The standalone
        // transcribe-cli static build crashes on this CPU family for the
        // Nemotron RNNT decoder (access violation after weight promotion),
        // so it is only a fallback when no worker is present.
        // Q4_K_M is the working CPU quant (Q8_0 decodes to all-<unk> in the
        // shipped GGUF); the worker resolves the file inside model_dir.
        let nemotron_candidates = [
            // Staged launcher name (Task Manager identity); the upstream
            // nemotron_engine name stays as a fallback below.
            bundled_tools.join(format!("nemotron/quickstt-stt-worker{}", exe_ext)),
            exe_dir.join(format!("tools/nemotron/quickstt-stt-worker{}", exe_ext)),
            exe_dir.join(format!("quickstt-stt-worker{}", exe_ext)),
            bundled_tools.join(format!("nemotron/nemotron_engine{}", exe_ext)),
            exe_dir.join(format!("tools/nemotron/nemotron_engine{}", exe_ext)),
            exe_dir.join(format!("nemotron_engine{}", exe_ext)),
            bundled_tools.join(format!("nemotron/transcribe-cli{}", exe_ext)),
            exe_dir.join(format!("tools/nemotron/transcribe{}", exe_ext)),
            models_root.join(format!("runtimes/nemotron/transcribe-cli{}", exe_ext)),
            exe_dir.join(format!("tools/nemotron/transcribe-cli{}", exe_ext)),
            exe_dir.join(format!("transcribe-cli{}", exe_ext)),
            exe_dir.join(format!("../third_party/transcribe.cpp/build/bin/Release/transcribe-cli{}", exe_ext)),
            exe_dir.join(format!("../../third_party/transcribe.cpp/build/bin/Release/transcribe-cli{}", exe_ext)),
            PathBuf::from(format!("/usr/lib/quickstt/tools/nemotron/nemotron_engine{}", exe_ext)),
            PathBuf::from("/usr/lib/quickstt/tools/nemotron/transcribe-cli"),
        ];

        // llama.cpp `llama-cli` (LFM3-Audio-2B GGUF). The shipped build is a
        // self-contained CPU binary/dispatch DLL set: the deb/AppImage keeps
        // it under /usr/lib/quickstt/tools/lfm3_audio, the portable tree and
        // Windows installer keep it next to the exe under tools/lfm3_audio.
        // LFM3-Audio requires llama.cpp b11960 (v0.8.0) or newer.
        let lfm3_audio_candidates = [
            bundled_tools.join(format!("lfm3_audio/llama-cli{}", exe_ext)),
            exe_dir.join(format!("tools/lfm3_audio/llama-cli{}", exe_ext)),
            models_root.join(format!("runtimes/lfm3_audio/llama-cli{}", exe_ext)),
            PathBuf::from(format!("/usr/lib/quickstt/tools/lfm3_audio/llama-cli{}", exe_ext)),
            // Last resort: user-installed llama.cpp on PATH (brew/winget).
            PathBuf::from("llama-cli"),
        ];

        // Photon worker script (Moondream Parakeet). Deployed layout keeps it
        // next to the exe (tools/photon/); dev runs fall back to the
        // workspace tree (target/{debug,release} -> quickstt-rust).
        let mut photon_worker_candidates = vec![
            exe_dir.join("tools/photon/photon_worker.py"),
            PathBuf::from("/usr/lib/quickstt/tools/photon/photon_worker.py"),
        ];
        if exe_dir.ends_with("debug") || exe_dir.ends_with("release") {
            if let Some(quickstt_rust) = exe_dir.parent().and_then(|p| p.parent()) {
                photon_worker_candidates.push(
                    quickstt_rust.join("tools/photon/photon_worker.py"),
                );
            }
        }
        let photon_worker_candidates = photon_worker_candidates;

        // Cactus engine binary (Whistle `.cact`). The downloader stages the
        // per-OS binary under models/runtimes/whistle; portable builds may
        // carry it next to the exe instead. `cactus` is the current staging
        // name; `needle` is kept for existing installs.
        let whistle_candidates = [
            models_root.join(format!("runtimes/whistle/cactus{}", exe_ext)),
            bundled_tools.join(format!("whistle/cactus{}", exe_ext)),
            exe_dir.join(format!("tools/whistle/cactus{}", exe_ext)),
            PathBuf::from(format!(
                "/usr/lib/quickstt/tools/whistle/cactus{}",
                exe_ext
            )),
            models_root.join(format!("runtimes/whistle/needle{}", exe_ext)),
            bundled_tools.join(format!("whistle/needle{}", exe_ext)),
            exe_dir.join(format!("tools/whistle/needle{}", exe_ext)),
            PathBuf::from(format!(
                "/usr/lib/quickstt/tools/whistle/needle{}",
                exe_ext
            )),
        ];

        // Telegram TinyASR CLI (built from dkaraush/tinyasr, Apache-2.0).
        // Ships in tools/tinyasr next to the desktop binary; portable and
        // system installs use the same layout as the other helper engines.
        let tinyasr_candidates = [
            exe_dir.join(format!("tools/tinyasr/quickstt-tinyasr{}", exe_ext)),
            bundled_tools.join(format!("tinyasr/quickstt-tinyasr{}", exe_ext)),
            models_root.join(format!("runtimes/tinyasr/quickstt-tinyasr{}", exe_ext)),
            PathBuf::from(format!(
                "/usr/lib/quickstt/tools/tinyasr/quickstt-tinyasr{}",
                exe_ext
            )),
        ];

        // Canary-Qwen worker script (NeMo SALM). Same deployed/dev layout
        // as the Photon worker.
        let mut canary_worker_candidates = vec![
            exe_dir.join("tools/canary/canary_worker.py"),
            PathBuf::from("/usr/lib/quickstt/tools/canary/canary_worker.py"),
        ];
        if exe_dir.ends_with("debug") || exe_dir.ends_with("release") {
            if let Some(quickstt_rust) = exe_dir.parent().and_then(|p| p.parent()) {
                canary_worker_candidates.push(
                    quickstt_rust.join("tools/canary/canary_worker.py"),
                );
            }
        }

        // Existing candidates, in priority order. The first one is the
        // primary engine; the rest are fallbacks used when a binary dies
        // (SIGILL/SIGSEGV from a mismatched build, missing shared library,
        // ...) so a single broken copy cannot break transcription.
        let existing = |cands: &[PathBuf]| -> Vec<PathBuf> {
            cands.iter().filter(|p| p.exists()).cloned().collect()
        };
        let whisper_existing = existing(&whisper_candidates);
        let nemotron_existing = existing(&nemotron_candidates);
        let whistle_existing = existing(&whistle_candidates);
        let tinyasr_existing = existing(&tinyasr_candidates);
        // A bare "llama-cli" resolves via PATH at spawn time even though
        // `exists()` is false for it — keep it as an intentional fallback.
        let mut lfm3_existing = existing(&lfm3_audio_candidates);
        if lfm3_existing.is_empty()
            && Command::new("llama-cli")
                .arg("--version")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        {
            lfm3_existing.push(PathBuf::from("llama-cli"));
        }

        Self {
            whisper_cli_path: whisper_existing.first().cloned(),
            sherpa_onnx_path: sherpa_candidates.iter().find(|p| p.exists()).cloned(),
            parakeet_engine_path: parakeet_candidates.iter().find(|p| p.exists()).cloned(),
            qvac_parakeet_path: qvac_candidates.iter().find(|p| p.exists()).cloned(),
            vosk_path: vosk_candidates.iter().find(|p| p.exists()).cloned(),
            nemotron_path: nemotron_existing.first().cloned(),
            whistle_path: whistle_existing.first().cloned(),
            tinyasr_path: tinyasr_existing.first().cloned(),
            lfm3_audio_path: lfm3_existing.first().cloned(),
            photon_worker_path: photon_worker_candidates
                .iter()
                .find(|p| p.exists())
                .cloned(),
            photon_python: probe_python(),
            canary_worker_path: canary_worker_candidates
                .iter()
                .find(|p| p.exists())
                .cloned(),
            whisper_cli_fallbacks: whisper_existing.into_iter().skip(1).collect(),
            nemotron_fallbacks: nemotron_existing.into_iter().skip(1).collect(),
            whistle_fallbacks: whistle_existing.into_iter().skip(1).collect(),
            tinyasr_fallbacks: tinyasr_existing.into_iter().skip(1).collect(),
            lfm3_audio_fallbacks: lfm3_existing.into_iter().skip(1).collect(),
        }
    }
}

/// Process-wide cached engine paths. Filesystem probing runs once instead
/// of on every utterance — saves latency on the PTT release flush path.
pub fn cached_config() -> SttEngineConfig {
    static CACHE: Lazy<SttEngineConfig> = Lazy::new(SttEngineConfig::detect);
    CACHE.clone()
}

/// Most recent per-model parameter overrides pushed by the orchestrator.
/// Keyed by `"<model_dir>|<param_key>"`. Engines read defaults by param name
/// when absent — the map is repopulated per transcription call, so it never
/// lags the UI.
pub static LATEST_MODEL_PARAMS: Lazy<Mutex<std::collections::HashMap<String, String>>> =
    Lazy::new(|| Mutex::new(std::collections::HashMap::new()));

fn param(desc: &ModelDescriptor, key: &str) -> String {
    LATEST_MODEL_PARAMS
        .lock()
        .ok()
        .and_then(|m| m.get(&format!("{}|{}", desc.model_dir, key)).cloned())
        .unwrap_or_else(|| {
            desc.params()
                .into_iter()
                .find(|p| p.key == key)
                .map(|p| p.default)
                .unwrap_or_else(|| "4".to_string())
        })
}

fn param_int(desc: &ModelDescriptor, key: &str) -> i32 {
    param(desc, key).parse().unwrap_or(4)
}

/// Thread count for transcribe.cpp-family engines: the user's saved Threads
/// override when one exists, else the machine's parallelism (2..=8). The
/// static default of 4 underuses modern CPUs and was the transcribe.cpp
/// models' main CPU-latency knob. Explicit choices always win.
/// True when the user has explicitly saved a value for this model param
/// (vs the descriptor default). Settings adherence: the Handy launcher
/// (`nemotron_engine.exe`) ignores argv entirely, so an explicit Threads/
/// Ctx choice only takes effect on the transcribe-cli path — the TCPP
/// dispatcher prefers the CLI whenever an override exists.
fn param_overridden(desc: &ModelDescriptor, key: &str) -> bool {
    let scoped = format!("{}|{}", desc.model_dir, key);
    LATEST_MODEL_PARAMS
        .lock()
        .map(|m| m.contains_key(&scoped))
        .unwrap_or(false)
}

fn param_threads_auto(desc: &ModelDescriptor) -> i32 {
    if param_overridden(desc, "threads") {
        param_int(desc, "threads").clamp(1, 16)
    } else {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 8) as i32
    }
}

fn param_bool(desc: &ModelDescriptor, key: &str) -> bool {
    let v = param(desc, key);
    v.eq_ignore_ascii_case("true") || v == "1"
}

/// transcribe.cpp / Handy-fork worker argv for `descriptor`: pins the
/// session-level knobs (threads, KV ctx cap, backend choice and, for Canary,
/// the translate task) at spawn time, since the worker reads them from CLI
/// args. Unknown flags are tolerated by transcribe.cpp builds.
fn transcribe_cpp_worker_args(descriptor: &ModelDescriptor) -> Vec<String> {
    let threads = param_threads_auto(descriptor);
    let ctx = param_int(descriptor, "ctx").clamp(0, 32768);
    let mut args = vec![
        "--threads".to_string(),
        threads.to_string(),
        "--n-ctx".to_string(),
        ctx.to_string(),
    ];
    // Runtime choice (Auto/CPU/Vulkan) — applies to the persistent worker
    // exactly as to the one-shot CLI. Previously only the CLI path honoured
    // it, so a CPU-pinned Cohere still ran on Vulkan through the worker.
    if descriptor.params().iter().any(|p| p.key == "backend") {
        let backend = param(descriptor, "backend").to_lowercase();
        if backend != "auto" && !backend.is_empty() {
            args.push("--backend".to_string());
            args.push(backend);
        }
    }
    // Cohere native transcript style (clean removes fillers inside the
    // engine). Forwarded so CLI-as-worker builds (Linux) honour it; the
    // Windows Handy launcher ignores argv, so Clean routes to the
    // one-shot CLI instead (see transcribe_tcpp_gguf prefer_cli).
    if descriptor.params().iter().any(|p| p.key == "style") {
        let style = param(descriptor, "style").trim().to_lowercase();
        if style == "clean" || style == "verbatim" {
            args.push("--style".to_string());
            args.push(style);
        }
    }
    if param_bool(descriptor, "translate") {
        args.push("--translate".to_string());
    }
    args
}

/// Compare the worker's stored argv so settings changes respawn the helper.
fn stale_worker(session: &ParakeetSession, exe: &Path, args: &[String]) -> bool {
    session.exe_path != *exe || session.worker_args != args
}

/// Primary engine binary plus the fallbacks, in priority order.
fn engine_candidates(primary: Option<PathBuf>, fallbacks: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(fallbacks.len() + 1);
    if let Some(p) = primary {
        out.push(p);
    }
    for f in fallbacks {
        if !out.contains(f) {
            out.push(f.clone());
        }
    }
    out
}

/// Human-readable exit reason. A signal means the binary was built for a
/// different CPU (SIGILL from -march=native) or crashed — the single most
/// common "STT does nothing" failure on Linux, so it is spelled out.
fn describe_exit(status: &std::process::ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return format!(
                "terminated by signal {sig} (the engine binary was built for a \
                 different CPU — reinstall the app's own engine build)"
            );
        }
    }
    match status.code() {
        Some(c) => format!("exit code {c}"),
        None => "terminated abnormally".to_string(),
    }
}

pub fn transcribe(
    config: &SttEngineConfig,
    descriptor: &ModelDescriptor,
    wav_path: &Path,
) -> Result<String> {
    transcribe_with_language(config, descriptor, wav_path, "Auto")
}

/// Transcribe with a UI language name ("Auto", "English", ...). Only
/// multilingual whisper.cpp checkpoints act on it; English-only engines
/// (Parakeet, Vosk, Nemotron, Moonshine) transcribe English regardless.
pub fn transcribe_with_language(
    config: &SttEngineConfig,
    descriptor: &ModelDescriptor,
    wav_path: &Path,
    language: &str,
) -> Result<String> {
    let models_root = crate::models::catalog::models_root();
    let mut model_dir = models_root.join(&descriptor.model_dir);
    if !model_dir.exists() {
        if descriptor.engine_family == EngineFamily::Nemotron {
            let alt = models_root.join("nemotron/nemotron-3.5-asr-streaming-0.6b");
            if alt.exists() {
                model_dir = alt;
            }
        } else if descriptor.engine_family == EngineFamily::Vosk {
            let alt = models_root.join("vosk-model-small-en-us-0.15");
            if alt.exists() {
                model_dir = alt;
            }
        } else if descriptor.engine_family == EngineFamily::SherpaOnnx {
            for cand in [
                "moonshine_v2/base_en",
                "moonshine_v2/tiny_en",
                "moonshine/streaming_medium_245m",
                "sherpa_onnx/moonshine",
            ] {
                let alt = models_root.join(cand);
                if alt.exists() {
                    model_dir = alt;
                    break;
                }
            }
        }
    }
    let preprocessed = maybe_preprocess_audio(descriptor, wav_path)?;
    let wav_path = preprocessed.path.as_path();

    match descriptor.engine_family {
        EngineFamily::WhisperCpp => {
            transcribe_whisper_cpp(config, &model_dir, wav_path, descriptor, language)
        }
        EngineFamily::ParakeetRust => transcribe_parakeet_rust(config, &model_dir, wav_path),
        // Phonon-2 rides the exact same ONNX transducer worker (the engine
        // reloads whenever the model dir changes, so switching is seamless).
        EngineFamily::Phonon2 => transcribe_parakeet_rust(config, &model_dir, wav_path),
        // SenseVoice rides the same ONNX worker (engine field selects loader).
        EngineFamily::SenseVoice => {
            transcribe_sense_voice(config, &model_dir, wav_path, language)
        }
        EngineFamily::Vosk => transcribe_vosk(config, &model_dir, wav_path),
        EngineFamily::Nemotron => transcribe_nemotron(config, &model_dir, wav_path, language, descriptor),
        EngineFamily::Qwen3Asr => transcribe_qwen3_asr(config, &model_dir, wav_path, descriptor),
        EngineFamily::Cohere => transcribe_cohere(config, &model_dir, wav_path, descriptor),
        EngineFamily::ParakeetUnified => {
            transcribe_parakeet_unified(config, &model_dir, wav_path, descriptor)
        }
        EngineFamily::SenseVoiceGguf => {
            transcribe_sensevoice_gguf(config, &model_dir, wav_path, descriptor)
        }
        EngineFamily::WhisperGguf => {
            transcribe_whisper_gguf(config, &model_dir, wav_path, descriptor)
        }
        EngineFamily::TranscribePsy2 => {
            transcribe_qvac_parakeet(config, &model_dir, wav_path, descriptor)
        }
        EngineFamily::Lfm3Audio => transcribe_lfm3_audio(config, &model_dir, wav_path, language, descriptor),
        EngineFamily::Whistle => transcribe_whistle(config, &model_dir, wav_path, language, descriptor),
        EngineFamily::TinyAsr => transcribe_tinyasr(config, &model_dir, wav_path, language, descriptor),
        EngineFamily::Canary => transcribe_canary(config, &model_dir, wav_path, language, descriptor),
        EngineFamily::Photon => transcribe_photon(config, descriptor, wav_path),
        EngineFamily::CanaryQwen => transcribe_canary_qwen(config, descriptor, wav_path),
        // Hosted APIs: no local model_dir is used. The API key travels in
        // the per-model params snapshot mirrored into LATEST_MODEL_PARAMS.
        EngineFamily::Groq => transcribe_groq(config, descriptor, wav_path, language),
        EngineFamily::OpenAi => transcribe_openai(config, descriptor, wav_path, language),
        EngineFamily::Deepgram => transcribe_deepgram(config, descriptor, wav_path, language),
        EngineFamily::SherpaOnnx | EngineFamily::NemoTransducer | EngineFamily::NemoCTC => {
            transcribe_sherpa_onnx(config, &model_dir, wav_path, &descriptor.engine_family, descriptor)
        }
    }
}

/// Map the dashboard's language display names to the ISO-639-1 codes the
/// Groq/OpenAI transcriptions API expects. Unknown values are omitted so the
/// model auto-detects instead of failing a 400.
fn groq_language_code(language: &str) -> Option<&'static str> {
    match language.trim() {
        "English" => Some("en"),
        "German" => Some("de"),
        "French" => Some("fr"),
        "Spanish" => Some("es"),
        "Italian" => Some("it"),
        "Portuguese" => Some("pt"),
        "Dutch" => Some("nl"),
        "Polish" => Some("pl"),
        "Russian" => Some("ru"),
        "Turkish" => Some("tr"),
        "Arabic" => Some("ar"),
        "Hindi" => Some("hi"),
        "Chinese" => Some("zh"),
        "Japanese" => Some("ja"),
        "Korean" => Some("ko"),
        _ => None,
    }
}

/// Append one text field to a multipart/form-data body.
fn push_multipart_field(body: &mut Vec<u8>, boundary: &str, name: &str, value: &str) {
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        )
        .as_bytes(),
    );
}

/// Groq-hosted Whisper Large v3 Turbo via the OpenAI-compatible transcriptions
/// endpoint. No local weights, no runtime probing, no persistent process.
/// The user's API key is stored with the model's params (Settings → Models →
/// Model parameters) and mirrored into `LATEST_MODEL_PARAMS` before each
/// transcription, so changing it in the UI takes effect on the very next
/// utterance without a restart. Shared by Groq/OpenAI (OpenAI-compatible
/// multipart) and adapted per-provider below.
fn api_model_id(descriptor: &ModelDescriptor) -> String {
    // model_dir "groq/whisper-large-v3-turbo" -> "whisper-large-v3-turbo".
    descriptor
        .model_dir
        .rsplit('/')
        .next()
        .unwrap_or(&descriptor.model_dir)
        .to_string()
}

/// Read the user's API key (empty if unset). Mirrored from settings as a
/// per-model param before each transcription call, so edits apply instantly.
fn api_key_of(descriptor: &ModelDescriptor, provider: &str) -> Result<String> {
    let api_key = param(descriptor, "api_key");
    let api_key = api_key.trim();
    if api_key.is_empty() {
        anyhow::bail!(
            "{provider} API key is empty — open Models, select {} and paste your key there",
            descriptor.name
        );
    }
    Ok(api_key.to_string())
}

/// POST a WAV to an OpenAI-compatible transcriptions endpoint and return the
/// `text` field of the JSON response. `LATEST_MODEL_PARAMS` was already
/// mirrored by the orchestrator, so `api_key` is current.
fn cloud_multipart_transcribe(
    provider: &str,
    url: &str,
    api_key: &str,
    model_id: &str,
    wav_path: &Path,
    language: &str,
    descriptor: &ModelDescriptor,
) -> Result<String> {
    let wav = std::fs::read(wav_path)
        .with_context(|| format!("read audio file {}", wav_path.display()))?;

    // Unique per request so concurrent dictations can't share a boundary.
    let boundary = format!(
        "----QuickSTT{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );

    let mut body: Vec<u8> = Vec::with_capacity(wav.len() + 1024);
    push_multipart_field(&mut body, &boundary, "model", model_id);
    // Word timestamps (recording playback highlight): verbose_json adds a
    // top-level `words[]` array alongside `text`.
    let word_ts = param_bool(descriptor, "word_timestamps");
    if word_ts {
        push_multipart_field(&mut body, &boundary, "response_format", "verbose_json");
        push_multipart_field(&mut body, &boundary, "timestamp_granularities[]", "word");
    } else {
        push_multipart_field(&mut body, &boundary, "response_format", "json");
    }
    if let Some(code) = groq_language_code(language) {
        push_multipart_field(&mut body, &boundary, "language", code);
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(&wav);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let content_type = format!("multipart/form-data; boundary={boundary}");
    let authorization = format!("Bearer {api_key}");
    let resp = ureq::post(url)
        .set("Authorization", &authorization)
        .set("Content-Type", &content_type)
        .timeout(std::time::Duration::from_secs(120))
        .send_bytes(&body)
        .map_err(|e| anyhow::anyhow!("{provider} API request failed: {e}"))?;

    let raw = resp
        .into_string()
        .context("read cloud transcription response body")?;
    let value: serde_json::Value = serde_json::from_str(&raw)
        .with_context(|| format!("{provider} returned non-JSON: {raw}"))?;
    let text = value
        .get("text")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("{provider} response has no text field: {raw}"))?;
    if word_ts {
        if let Some(words) = value.get("words").and_then(|w| w.as_array()) {
            let times: Vec<(String, f32, f32)> = words
                .iter()
                .filter_map(|w| {
                    let word = w.get("word")?.as_str()?.trim().to_string();
                    if word.is_empty() {
                        return None;
                    }
                    Some((
                        word,
                        w.get("start")?.as_f64()? as f32,
                        w.get("end")?.as_f64()? as f32,
                    ))
                })
                .collect();
            store_word_times(wav_path, times);
        }
    }
    info!("{}: transcribed {} bytes -> {} chars", provider.to_lowercase(), wav.len(), text.len());
    Ok(text.trim().to_string())
}

fn transcribe_groq(
    _config: &SttEngineConfig,
    descriptor: &ModelDescriptor,
    wav_path: &Path,
    language: &str,
) -> Result<String> {
    let api_key = api_key_of(descriptor, "Groq")?;
    let model_id = api_model_id(descriptor);
    cloud_multipart_transcribe(
        "Groq",
        "https://api.groq.com/openai/v1/audio/transcriptions",
        &api_key,
        &model_id,
        wav_path,
        language,
        descriptor,
    )
}

fn transcribe_openai(
    _config: &SttEngineConfig,
    descriptor: &ModelDescriptor,
    wav_path: &Path,
    language: &str,
) -> Result<String> {
    let api_key = api_key_of(descriptor, "OpenAI")?;
    let model_id = api_model_id(descriptor);
    cloud_multipart_transcribe(
        "OpenAI",
        "https://api.openai.com/v1/audio/transcriptions",
        &api_key,
        &model_id,
        wav_path,
        language,
        descriptor,
    )
}

/// Deepgram speaks a different wire format than OpenAI-compatible APIs:
/// POST the raw WAV bytes to `/v1/listen` with `Authorization: Token <key>`.
fn transcribe_deepgram(
    _config: &SttEngineConfig,
    descriptor: &ModelDescriptor,
    wav_path: &Path,
    language: &str,
) -> Result<String> {
    let api_key = api_key_of(descriptor, "DeepGram")?;
    let model_id = api_model_id(descriptor);

    let wav = std::fs::read(wav_path)
        .with_context(|| format!("read audio file {}", wav_path.display()))?;

    let mut url = format!(
        "https://api.deepgram.com/v1/listen?model={}&smart_format={}&punctuate={}",
        model_id,
        param_bool(descriptor, "smart_format"),
        param_bool(descriptor, "punctuate")
    );
    if let Some(code) = groq_language_code(language) {
        url.push_str(&format!("&language={code}"));
    }
    let authorization = format!("Token {api_key}");
    let resp = ureq::post(&url)
        .set("Authorization", &authorization)
        .set("Content-Type", "audio/wav")
        .timeout(std::time::Duration::from_secs(120))
        .send_bytes(&wav)
        .map_err(|e| anyhow::anyhow!("DeepGram API request failed: {e}"))?;

    let raw = resp
        .into_string()
        .context("read DeepGram response body")?;
    let value: serde_json::Value =
        serde_json::from_str(&raw).with_context(|| format!("DeepGram returned non-JSON: {raw}"))?;
    // /v1/listen shape: results.channels[0].alternatives[0].transcript
    let text = value
        .pointer("/results/channels/0/alternatives/0/transcript")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("DeepGram response has no transcript: {raw}"))?;
    // Deepgram always returns per-word timings alongside the transcript.
    if let Some(words) = value
        .pointer("/results/channels/0/alternatives/0/words")
        .and_then(|w| w.as_array())
    {
        let times: Vec<(String, f32, f32)> = words
            .iter()
            .filter_map(|w| {
                let word = w
                    .get("punctuated_word")
                    .and_then(|x| x.as_str())
                    .or_else(|| w.get("word").and_then(|x| x.as_str()))?
                    .trim()
                    .to_string();
                if word.is_empty() {
                    return None;
                }
                Some((
                    word,
                    w.get("start")?.as_f64()? as f32,
                    w.get("end")?.as_f64()? as f32,
                ))
            })
            .collect();
        store_word_times(wav_path, times);
    }
    info!("deepgram ({}): transcribed {} bytes -> {} chars", model_id, wav.len(), text.len());
    Ok(text.trim().to_string())
}

struct PreprocessedAudio {
    path: PathBuf,
    cleanup_dir: Option<PathBuf>,
}

impl Drop for PreprocessedAudio {
    fn drop(&mut self) {
        if let Some(dir) = self.cleanup_dir.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn maybe_preprocess_audio(
    descriptor: &ModelDescriptor,
    wav_path: &Path,
) -> Result<PreprocessedAudio> {
    if !should_run_deepfilter_for_model(descriptor) {
        return Ok(PreprocessedAudio {
            path: wav_path.to_path_buf(),
            cleanup_dir: None,
        });
    }

    let Some((root, exe, model)) = locate_deepfilter_assets() else {
        return Ok(PreprocessedAudio {
            path: wav_path.to_path_buf(),
            cleanup_dir: None,
        });
    };

    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let out_dir = std::env::temp_dir()
        .join("quickstt")
        .join(format!("deepfilter_{timestamp}"));
    std::fs::create_dir_all(&out_dir)?;

    info!(
        "DeepFilter preprocessing start: exe={:?} model={:?} audio={:?}",
        exe, model, wav_path
    );

    let output = {
        let mut c = Command::new(&exe);
        no_window(&mut c);
        c.current_dir(&root)
            .arg("-m")
            .arg(&model)
            .arg("-D")
            .arg("--pf")
            .arg("-a")
            .arg("18")
            .arg("-o")
            .arg(&out_dir)
            .arg(wav_path);
        run_bounded_output(&mut c, engine_timeout(wav_path))
    };

    let output = match output {
        Ok(output) => output,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&out_dir);
            warn!("DeepFilter unavailable; using raw audio: {}", err);
            return Ok(PreprocessedAudio {
                path: wav_path.to_path_buf(),
                cleanup_dir: None,
            });
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let _ = std::fs::remove_dir_all(&out_dir);
        warn!("DeepFilter failed; using raw audio: {}", stderr);
        return Ok(PreprocessedAudio {
            path: wav_path.to_path_buf(),
            cleanup_dir: None,
        });
    }

    let Some(enhanced) = newest_wav_in_directory(&out_dir) else {
        let _ = std::fs::remove_dir_all(&out_dir);
        return Ok(PreprocessedAudio {
            path: wav_path.to_path_buf(),
            cleanup_dir: None,
        });
    };

    info!("DeepFilter ok enhanced={:?}", enhanced);
    Ok(PreprocessedAudio {
        path: enhanced,
        cleanup_dir: Some(out_dir),
    })
}

fn should_run_deepfilter_for_model(descriptor: &ModelDescriptor) -> bool {
    let override_value = std::env::var("QUICKSTT_DEEPFILTER_FRONTEND")
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if matches!(override_value.as_str(), "1" | "true" | "on" | "yes") {
        return true;
    }
    if matches!(override_value.as_str(), "0" | "false" | "off" | "no") {
        return false;
    }

    !matches!(
        descriptor.engine_family,
        EngineFamily::NemoTransducer
            | EngineFamily::NemoCTC
            | EngineFamily::Nemotron
            | EngineFamily::Qwen3Asr
            | EngineFamily::Cohere
            | EngineFamily::Whistle
            | EngineFamily::TinyAsr
            | EngineFamily::Canary
            | EngineFamily::Vosk
            | EngineFamily::Photon
            | EngineFamily::CanaryQwen
            | EngineFamily::Lfm3Audio
            // Already denoised server-side by the cloud provider; don't burn
            // CPU locally.
            | EngineFamily::Groq
            | EngineFamily::OpenAi
            | EngineFamily::Deepgram
    )
}

fn locate_deepfilter_assets() -> Option<(PathBuf, PathBuf, PathBuf)> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))?;

    let workspace_root = exe_dir
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .map(|p| p.to_path_buf());

    let mut roots = vec![
        exe_dir.join("audio_preprocess"),
        exe_dir.join("data").join("audio_preprocess"),
        exe_dir
            .join("..")
            .join("third_party")
            .join("audio_preprocess"),
    ];
    if let Some(workspace_root) = workspace_root {
        roots.push(workspace_root.join("third_party").join("audio_preprocess"));
        roots.push(workspace_root.join("QuickSTT_App").join("audio_preprocess"));
    }

    let deepfilter_exe = if cfg!(target_os = "windows") { "deep-filter.exe" } else { "deep-filter" };
    for root in roots {
        let exe = root.join("deepfilter").join(deepfilter_exe);
        let model = root.join("deepfilter").join("DeepFilterNet3.tar.gz");
        if exe.exists() && model.exists() {
            return Some((root, exe, model));
        }
    }
    None
}

fn newest_wav_in_directory(dir: &Path) -> Option<PathBuf> {
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("wav") {
            continue;
        }
        let modified = entry.metadata().ok()?.modified().ok().unwrap_or(UNIX_EPOCH);
        match &newest {
            Some((best_time, _)) if modified <= *best_time => {}
            _ => newest = Some((modified, path)),
        }
    }
    newest.map(|(_, path)| path)
}

#[allow(dead_code)]
fn parakeet_engine_candidates(exe_dir: &Path) -> Vec<PathBuf> {
    let ext = if cfg!(target_os = "windows") { ".exe" } else { "" };
    let mut out = vec![
        exe_dir.join(format!("tools/parakeet/quickstt-parakeet-engine{}", ext)),
        exe_dir.join(format!("quickstt-parakeet-engine{}", ext)),
        PathBuf::from(format!("/usr/lib/quickstt/tools/parakeet/quickstt-parakeet-engine{}", ext)),
        exe_dir.join(format!("tools/parakeet/parakeet_engine{}", ext)),
        exe_dir.join(format!("parakeet_engine{}", ext)),
        PathBuf::from(format!("/usr/lib/quickstt/tools/parakeet/parakeet_engine{}", ext)),
    ];

    if let Some(workspace) = exe_dir
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
    {
        out.push(
            workspace
                .join("QuickSTT_App")
                .join("tools")
                .join("parakeet")
                .join(format!("parakeet_engine{}", ext)),
        );
        out.push(
            workspace
                .join("parakeet_engine")
                .join("target")
                .join("release")
                .join(format!("parakeet_engine{}", ext)),
        );
    }

    out
}

struct ParakeetSession {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    loaded_model_dir: Option<PathBuf>,
    /// Exact GGUF file the worker loaded (TCPP-family sessions). The dir
    /// guard alone misses quant switches inside one model dir — the file
    /// guard makes a quant change reload instead of silently keeping the
    /// old weights resident.
    loaded_file: Option<PathBuf>,
    exe_path: PathBuf,
    /// Argv the worker was spawned with (session-level knobs like threads
    /// and ctx). Used to respawn when the user changes those settings.
    worker_args: Vec<String>,
}

/// The helper child MUST be terminated when its session is dropped.
/// Dropping a `Child` only detaches it — every respawn
/// (`*guard = Some(spawn_parakeet_session(...))`) previously orphaned the
/// previous worker with its model still in RAM. Those orphaned processes
/// are why Task Manager showed extra QuickSTT-y processes that never
/// offloaded ('Nemotron sometimes doesn't unload', 'models get slow' —
/// several hundred MB of stranded models thrashing the working set).
impl Drop for ParakeetSession {
    fn drop(&mut self) {
        unregister_worker_pid(self.child.id());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

static PARAKEET_SESSION: Lazy<Mutex<Option<ParakeetSession>>> = Lazy::new(|| Mutex::new(None));

/// PID of the live Parakeet helper (if any), for the UI watchdog: a hung
/// engine (infinite "Transcribing…") is killed by PID so the turn fails
/// gracefully instead of wedging the widget forever.
pub fn parakeet_child_pid() -> Option<u32> {
    PARAKEET_SESSION
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|s| s.child.id()))
}

/// Idle offload: release the helper's model from RAM (the process stays
/// alive for fast reload). Safe to call when idle — never yanks mid-turn
/// (callers only invoke it settled). Next transcribe reloads on demand via
/// the loaded_model_dir check in transcribe_parakeet_rust.
pub fn parakeet_unload() {
    // Offload TERMINATES the worker: a JSON "unload" only helps if the
    // helper really frees its GGUF/ONNX context, which is not observable
    // from here. Killing the child guarantees the model RAM is released
    // (the `Drop` impl reaps it); the next turn respawns + reloads lazily.
    let mut guard = match PARAKEET_SESSION.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if let Some(s) = guard.take() {
        info!("Parakeet worker terminated (idle offload, pid={})", s.child.id());
        drop(s);
    }
}

/// SenseVoice Small (FunAudioLLM; zh/en/ja/ko/yue with auto language detect,
/// CTC). Rides the exact same persistent `parakeet_engine` worker as
/// Parakeet/Phonon — the load request's `engine` field selects the
/// transcribe-rs loader — so session spawn/respawn, the hang watchdog and
/// idle unload are all shared with zero extra machinery.
fn transcribe_sense_voice(
    config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
    language: &str,
) -> Result<String> {
    parakeet_family_transcribe(
        config,
        model_dir,
        wav_path,
        "sensevoice",
        Some(sensevoice_lang_code(language)),
    )
}

/// Map a UI language name ("Auto", "English", …) to a SenseVoice language
/// token (the model's `lang_*` metadata keys). Unknown → auto-detect.
fn sensevoice_lang_code(language: &str) -> &'static str {
    match language.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => "auto",
        "english" | "en" => "en",
        "chinese" | "mandarin" | "zh" => "zh",
        "japanese" | "ja" => "ja",
        "korean" | "ko" => "ko",
        "cantonese" | "yue" => "yue",
        _ => "auto",
    }
}

fn transcribe_parakeet_rust(
    config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
) -> Result<String> {
    parakeet_family_transcribe(config, model_dir, wav_path, "parakeet", None)
}

/// Shared body for the transcribe-rs ONNX families (Parakeet, Phonon-2,
/// SenseVoice): one session, one load, one transcribe. `engine_label` picks
/// the loader inside the worker; `language` carries SenseVoice-only extras
/// (English-only loaders ignore them).
fn parakeet_family_transcribe(
    config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
    engine_label: &str,
    language: Option<&str>,
) -> Result<String> {
    let exe = config
        .parakeet_engine_path
        .as_ref()
        .context("parakeet_engine not found")?;

    if !model_dir.exists() {
        anyhow::bail!("Parakeet model directory not found: {:?}", model_dir);
    }

    let mut guard = PARAKEET_SESSION
        .lock()
        .map_err(|_| anyhow::anyhow!("Parakeet session lock poisoned"))?;

    // (Re)spawn when the binary changed OR the previous helper died (a
    // watchdog kill after a hang, a crash, ...). Without the dead check a
    // killed session would fail every future turn with "exited early".
    let dead = guard
        .as_mut()
        .map(|s| matches!(s.child.try_wait(), Ok(Some(_))))
        .unwrap_or(true);
    let needs_spawn =
        dead || guard.as_ref().map(|s| s.exe_path != *exe).unwrap_or(true);
    if needs_spawn {
        *guard = Some(spawn_parakeet_session(exe, &[])?);
    }

    let session = guard
        .as_mut()
        .context("Parakeet session was not initialised")?;

    if session.loaded_model_dir.as_deref() != Some(model_dir) {
        let response = parakeet_request(
            session,
            json!({
                "action": "load",
                "engine": engine_label,
                "model_path": model_dir.to_string_lossy(),
            }),
        )?;
        ensure_parakeet_ok(response, "load")?;
        session.loaded_model_dir = Some(model_dir.to_path_buf());
    }

    let mut request = json!({
        "action": "transcribe",
        "audio_path": wav_path.to_string_lossy(),
    });
    if let Some(lang) = language {
        // SenseVoice-only extras (harmless for Parakeet/Phonon: unknown
        // fields are simply ignored by the worker's serde struct).
        request["language"] = json!(lang);
        request["itn"] = json!(true);
    }
    let response = parakeet_request(session, request)?;
    let text = ensure_parakeet_ok(response, "transcribe")?;
    Ok(text.unwrap_or_default())
}

/// Locate a bundled onnxruntime shared library for ort/load-dynamic.
fn locate_onnxruntime_dylib(engine_dir: &Path) -> Option<PathBuf> {
    let models_root = crate::models::catalog::models_root();
    let names: &[&str] = if cfg!(target_os = "windows") {
        &["onnxruntime.dll"]
    } else {
        &["libonnxruntime.so", "libonnxruntime.so.1.19.2"]
    };
    let mut dirs = vec![
        engine_dir.to_path_buf(),
        engine_dir.join("../lib"),
        PathBuf::from("/usr/lib/quickstt/tools/parakeet"),
        models_root.join("runtimes/parakeet"),
    ];
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
    {
        dirs.push(exe_dir.join("tools/parakeet"));
        dirs.push(exe_dir);
    }
    for dir in dirs {
        for name in names {
            let p = dir.join(name);
            if p.exists() {
                return Some(p);
            }
        }
    }
    None
}

/// Spawn a transcribe.cpp-family worker (the `transcribe-cli` stdin/stdout
/// JSON protocol or a Handy fork of it). `worker_args` are forwarded verbatim
/// to the process — the session-level knobs (threads, KV ctx) are set at
/// spawn time because the protocol's `load` action reads CLI args, not the
/// JSON line. All calls pass engine-compatible argv; unsupported flags are
/// inert in transcribe.cpp builds.
fn spawn_parakeet_session(exe: &Path, worker_args: &[String]) -> Result<ParakeetSession> {
    let workdir = exe.parent().unwrap_or(Path::new("."));
    info!("Starting transcribe.cpp worker: {:?} args={:?}", exe, worker_args);
    let mut cmd = Command::new(exe);
    cmd.args(worker_args);
    // Never flash a terminal when starting transcription (Windows console).
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    // ort/load-dynamic: point the engine at our bundled onnxruntime when present.
    if let Some(dylib) = locate_onnxruntime_dylib(workdir) {
        info!("ORT_DYLIB_PATH={:?}", dylib);
        cmd.env("ORT_DYLIB_PATH", &dylib);
    }
    // Engine stderr goes to a log file (never null): a hung/failed helper
    // used to be completely silent, which wedged turns with no diagnosis.
    let err_log = std::env::temp_dir()
        .join("quickstt-parakeet-stderr.log");
    let err_log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&err_log)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());
    let mut child = cmd
        .current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(err_log)
        .spawn()
        .context("Failed to start parakeet_engine")?;
    register_worker_pid(child.id());

    let stdin = child.stdin.take().context("Parakeet stdin unavailable")?;
    let stdout = child.stdout.take().context("Parakeet stdout unavailable")?;

    Ok(ParakeetSession {
        child,
        stdin,
        stdout: BufReader::new(stdout),
        loaded_model_dir: None,
        loaded_file: None,
        exe_path: exe.to_path_buf(),
        worker_args: worker_args.to_vec(),
    })
}

fn parakeet_request(
    session: &mut ParakeetSession,
    request: serde_json::Value,
) -> Result<serde_json::Value> {
    if let Ok(Some(status)) = session.child.try_wait() {
        anyhow::bail!("Parakeet engine exited early: {}", status);
    }

    let line = serde_json::to_string(&request)?;
    session.stdin.write_all(line.as_bytes())?;
    session.stdin.write_all(b"\n")?;
    session.stdin.flush()?;

    let mut response = String::new();
    let read = session.stdout.read_line(&mut response)?;
    if read == 0 {
        anyhow::bail!("Parakeet engine closed stdout");
    }
    serde_json::from_str(response.trim()).context("Invalid Parakeet JSON response")
}

fn ensure_parakeet_ok(response: serde_json::Value, action: &str) -> Result<Option<String>> {
    let status = response
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("error");
    if status == "ok" {
        return Ok(response
            .get("text")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string()));
    }

    let error = response
        .get("error")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown Parakeet error");
    anyhow::bail!("Parakeet {} failed: {}", action, error)
}

// ── Moondream Photon (parakeet-redux / parakeet-ultra) ──
// Persistent `photon_worker.py` helper: same JSON load/transcribe protocol
// as parakeet_engine (load carries the HF repo id + optional ternary ISA;
// Photon only accepts registered ids, never local paths). The worker keeps
// one Photon context open, so Ultra's minutes-long first load is paid once
// per model, not per utterance. Needs Python 3.10+ with moondream>=2.4.

struct PhotonSession {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    loaded_repo: Option<String>,
    worker_path: PathBuf,
    python: PathBuf,
}

static PHOTON_SESSION: Lazy<Mutex<Option<PhotonSession>>> = Lazy::new(|| Mutex::new(None));

/// Same rule as `ParakeetSession`: dropping must terminate the helper,
/// never detach it with its model resident.
impl Drop for PhotonSession {
    fn drop(&mut self) {
        unregister_worker_pid(self.child.id());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn transcribe_photon(
    config: &SttEngineConfig,
    descriptor: &ModelDescriptor,
    wav_path: &Path,
) -> Result<String> {
    let worker = config
        .photon_worker_path
        .as_ref()
        .context("photon_worker.py not found (expected next to the exe under tools/photon)")?;
    let python = config.photon_python.as_ref().context(
        "no Python with `moondream` found (install Python 3.10+ and run: pip install \"moondream>=2.4\")",
    )?;
    let repo_id = crate::models::catalog::photon_repo_id(&descriptor.model_dir)
        .context(format!("No Photon repo registered for {}", descriptor.name))?;

    let mut guard = PHOTON_SESSION
        .lock()
        .map_err(|_| anyhow::anyhow!("Photon session lock poisoned"))?;

    // (Re)spawn when the helper changed OR the previous worker died. Without
    // the dead check a killed session would fail every future turn.
    let dead = guard
        .as_mut()
        .map(|s| matches!(s.child.try_wait(), Ok(Some(_))))
        .unwrap_or(true);
    let changed = guard
        .as_ref()
        .map(|s| s.worker_path != *worker || s.python != *python)
        .unwrap_or(true);
    if dead || changed {
        *guard = Some(spawn_photon_session(python, worker)?);
    }

    let session = guard
        .as_mut()
        .context("Photon session was not initialised")?;

    if session.loaded_repo.as_deref() != Some(repo_id) {
        // Ternary checkpoints (Redux) need the ISA override on Windows, where
        // kestrel's CPU auto-detection reports scalar. Ultra is full precision
        // and ignores it.
        let isa = if repo_id.contains("redux") {
            Some("avxvnni")
        } else {
            None
        };
        let mut load = serde_json::Map::new();
        load.insert("action".into(), json!("load"));
        load.insert("repo_id".into(), json!(repo_id));
        if let Some(isa) = isa {
            load.insert("isa".into(), json!(isa));
        }
        let response = photon_request(session, serde_json::Value::Object(load))?;
        ensure_photon_ok(response, "load")?;
        session.loaded_repo = Some(repo_id.to_string());
    }

    let response = photon_request(
        session,
        json!({
            "action": "transcribe",
            "audio_path": wav_path.to_string_lossy(),
        }),
    )?;
    let text = ensure_photon_ok(response, "transcribe")?;
    Ok(text.unwrap_or_default())
}

fn spawn_photon_session(python: &Path, worker: &Path) -> Result<PhotonSession> {
    let workdir = worker.parent().unwrap_or(Path::new("."));
    info!("Starting Photon worker: {:?} {:?}", python, worker);
    let mut cmd = Command::new(python);
    no_window(&mut cmd);
    // Worker stderr goes to a log file (never null): a hung/failed helper
    // used to be completely silent, which wedged turns with no diagnosis.
    let err_log = std::env::temp_dir().join("quickstt-photon-stderr.log");
    let err_log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&err_log)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());
    let mut child = cmd
        .arg(worker)
        .current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(err_log)
        .spawn()
        .context("Failed to start photon_worker.py")?;
    register_worker_pid(child.id());

    let stdin = child.stdin.take().context("Photon stdin unavailable")?;
    let stdout = child.stdout.take().context("Photon stdout unavailable")?;

    Ok(PhotonSession {
        child,
        stdin,
        stdout: BufReader::new(stdout),
        loaded_repo: None,
        worker_path: worker.to_path_buf(),
        python: python.to_path_buf(),
    })
}

fn photon_request(
    session: &mut PhotonSession,
    request: serde_json::Value,
) -> Result<serde_json::Value> {
    if let Ok(Some(status)) = session.child.try_wait() {
        anyhow::bail!("Photon worker exited early: {}", status);
    }

    let line = serde_json::to_string(&request)?;
    session.stdin.write_all(line.as_bytes())?;
    session.stdin.write_all(b"\n")?;
    session.stdin.flush()?;

    let mut response = String::new();
    let read = session.stdout.read_line(&mut response)?;
    if read == 0 {
        anyhow::bail!("Photon worker closed stdout");
    }
    serde_json::from_str(response.trim()).context("Invalid Photon JSON response")
}

fn ensure_photon_ok(response: serde_json::Value, action: &str) -> Result<Option<String>> {
    let status = response
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("error");
    if status == "ok" {
        return Ok(response
            .get("text")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string()));
    }

    let error = response
        .get("error")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown Photon error");
    anyhow::bail!("Photon {} failed: {}", action, error)
}

/// PID of the live Photon helper (if any), for the UI watchdog: a hung
/// engine (infinite "Transcribing…") is killed by PID so the turn fails
/// gracefully instead of wedging the widget forever.
pub fn photon_child_pid() -> Option<u32> {
    PHOTON_SESSION
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|s| s.child.id()))
}

/// Idle offload: release the helper's model from RAM (the process stays
/// alive for fast reload). Safe to call when idle — never yanks mid-turn
/// (callers only invoke it settled). Next transcribe reloads on demand via
/// the loaded_repo check in transcribe_photon.
pub fn photon_unload() {
    let mut guard = match PHOTON_SESSION.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if let Some(s) = guard.take() {
        info!("Photon worker terminated (idle offload, pid={})", s.child.id());
        drop(s);
    }
}

// ── NVIDIA Canary-Qwen 2.5B (NeMo SALM) ──
// Persistent `canary_worker.py` helper: same JSON load/transcribe protocol
// as Photon (load carries the HF repo id; NeMo only accepts registered ids,
// never local paths). Needs an NVIDIA discrete GPU + Python 3.10+ with CUDA
// torch + `pip install "nemo_toolkit[asr]"`. Weights (~5GB) auto-fetch from
// HuggingFace into the shared HF cache on first load — never bundled, never
// fetched by our downloader (per request: integrate, do NOT download).

struct CanaryQwenSession {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    loaded_repo: Option<String>,
    worker_path: PathBuf,
    python: PathBuf,
}

static CANARY_QWEN_SESSION: Lazy<Mutex<Option<CanaryQwenSession>>> = Lazy::new(|| Mutex::new(None));

/// Same rule as `ParakeetSession`: dropping must terminate the helper,
/// never detach it with its model resident.
impl Drop for CanaryQwenSession {
    fn drop(&mut self) {
        unregister_worker_pid(self.child.id());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// HF repo for Canary-Qwen checkpoints. Only the stock repo today.
pub fn canary_repo_id(model_dir: &str) -> Option<&'static str> {
    if model_dir.contains("canary_qwen") || model_dir.contains("canary-qwen") {
        Some("nvidia/canary-qwen-2.5b")
    } else {
        None
    }
}

/// Cached Python-with-NeMo resolution: None = unprobed, Some(None) = probed
/// and missing (fail fast without re-spawning `python -c import nemo`
/// every turn — torch import alone takes seconds).
static NEMO_PYTHON: Lazy<Mutex<Option<Option<PathBuf>>>> = Lazy::new(|| Mutex::new(None));

fn nemo_python() -> Option<PathBuf> {
    if let Ok(guard) = NEMO_PYTHON.lock() {
        if let Some(cached) = guard.clone() {
            return cached;
        }
    }
    let found = ["python", "python3", "py"].into_iter().find_map(|name| {
        let mut cmd = Command::new(name);
        no_window(&mut cmd);
        let ok = cmd
            .arg("-c")
            .arg("import nemo.collections.speechlm2, torch; raise SystemExit(0 if torch.cuda.is_available() else 3)")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        ok.then(|| PathBuf::from(name))
    });
    if found.is_none() {
        warn!("No Python with NeMo SALM + CUDA torch found (Canary-Qwen needs an NVIDIA GPU and: pip install \"nemo_toolkit[asr]\")");
    }
    if let Ok(mut guard) = NEMO_PYTHON.lock() {
        *guard = Some(found.clone());
    }
    found
}

fn transcribe_canary_qwen(
    config: &SttEngineConfig,
    descriptor: &ModelDescriptor,
    wav_path: &Path,
) -> Result<String> {
    let worker = config
        .canary_worker_path
        .as_ref()
        .context("canary_worker.py not found (expected next to the exe under tools/canary)")?;
    let python = nemo_python().context(
        "no Python with NeMo SALM + CUDA found (install Python 3.10+, CUDA torch, and run: pip install \"nemo_toolkit[asr]\")",
    )?;
    let repo_id = canary_repo_id(&descriptor.model_dir)
        .context(format!("No Canary repo registered for {}", descriptor.name))?;

    let mut guard = CANARY_QWEN_SESSION
        .lock()
        .map_err(|_| anyhow::anyhow!("Canary session lock poisoned"))?;

    let dead = guard
        .as_mut()
        .map(|s| matches!(s.child.try_wait(), Ok(Some(_))))
        .unwrap_or(true);
    let changed = guard
        .as_ref()
        .map(|s| s.worker_path != *worker || s.python != python)
        .unwrap_or(true);
    if dead || changed {
        *guard = Some(spawn_canary_session(&python, worker)?);
    }

    let session = guard
        .as_mut()
        .context("Canary session was not initialised")?;

    if session.loaded_repo.as_deref() != Some(repo_id) {
        let response = canary_request(
            session,
            json!({
                "action": "load",
                "repo_id": repo_id,
            }),
        )?;
        ensure_canary_ok(response, "load")?;
        session.loaded_repo = Some(repo_id.to_string());
    }

    let response = canary_request(
        session,
        json!({
            "action": "transcribe",
            "audio_path": wav_path.to_string_lossy(),
        }),
    )?;
    let text = ensure_canary_ok(response, "transcribe")?;
    Ok(text.unwrap_or_default())
}

fn spawn_canary_session(python: &Path, worker: &Path) -> Result<CanaryQwenSession> {
    let workdir = worker.parent().unwrap_or(Path::new("."));
    info!("Starting Canary worker: {:?} {:?}", python, worker);
    let err_log = std::env::temp_dir().join("quickstt-canary-stderr.log");
    let err_log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&err_log)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());
    let mut cmd = Command::new(python);
    no_window(&mut cmd);
    let mut child = cmd
        .arg(worker)
        .current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(err_log)
        .spawn()
        .context("Failed to start canary_worker.py")?;
    register_worker_pid(child.id());

    let stdin = child.stdin.take().context("Canary stdin unavailable")?;
    let stdout = child.stdout.take().context("Canary stdout unavailable")?;

    Ok(CanaryQwenSession {
        child,
        stdin,
        stdout: BufReader::new(stdout),
        loaded_repo: None,
        worker_path: worker.to_path_buf(),
        python: python.to_path_buf(),
    })
}

fn canary_request(
    session: &mut CanaryQwenSession,
    request: serde_json::Value,
) -> Result<serde_json::Value> {
    if let Ok(Some(status)) = session.child.try_wait() {
        anyhow::bail!("Canary worker exited early: {}", status);
    }

    let line = serde_json::to_string(&request)?;
    session.stdin.write_all(line.as_bytes())?;
    session.stdin.write_all(b"\n")?;
    session.stdin.flush()?;

    let mut response = String::new();
    let read = session.stdout.read_line(&mut response)?;
    if read == 0 {
        anyhow::bail!("Canary worker closed stdout");
    }
    serde_json::from_str(response.trim()).context("Invalid Canary JSON response")
}

fn ensure_canary_ok(response: serde_json::Value, action: &str) -> Result<Option<String>> {
    let status = response
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("error");
    if status == "ok" {
        return Ok(response
            .get("text")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string()));
    }

    let error = response
        .get("error")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown Canary error");
    anyhow::bail!("Canary {} failed: {}", action, error)
}

/// Idle offload: release the SALM weights from VRAM/RAM (the process stays
/// alive for fast reload). Safe to call when idle — never yanks mid-turn
/// (callers only invoke it settled). Next transcribe reloads on demand via
/// the loaded_repo check in transcribe_canary_qwen.
pub fn canary_qwen_unload() {
    let mut guard = match CANARY_QWEN_SESSION.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if let Some(s) = guard.take() {
        info!("Canary-Qwen worker terminated (idle offload, pid={})", s.child.id());
        drop(s);
    }
}

fn transcribe_whisper_cpp(
    config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
    descriptor: &ModelDescriptor,
    language: &str,
) -> Result<String> {
    let candidates = engine_candidates(
        config.whisper_cli_path.clone(),
        &config.whisper_cli_fallbacks,
    );
    if candidates.is_empty() {
        anyhow::bail!(
            "whisper-cli not found — install the Whisper GGML model from \
             Settings → Models (the engine ships with the app)"
        );
    }
    let mut last: Option<anyhow::Error> = None;
    for cli in &candidates {
        match transcribe_whisper_cpp_with(
            config,
            model_dir,
            wav_path,
            descriptor,
            language,
            cli,
        ) {
            Ok(text) => return Ok(text),
            Err(e) => {
                warn!("whisper-cli {:?} failed: {:#}", cli, e);
                last = Some(e);
            }
        }
    }
    Err(last.expect("candidate list is not empty"))
}

fn transcribe_whisper_cpp_with(
    _config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
    descriptor: &ModelDescriptor,
    language: &str,
    cli: &Path,
) -> Result<String> {
    let model_file = find_ggml_file(model_dir)?;

    // Resolve the -l flag: Auto omits it (whisper auto-detects); EN-only
    // checkpoints always use "en" since their weights lack other languages.
    let english_only = descriptor.name.contains(" EN ") || descriptor.name.ends_with(" EN");
    let lang_code: Option<&str> = if english_only || language.eq_ignore_ascii_case("English") {
        Some("en")
    } else {
        crate::models::catalog::whisper_code(language)
    };
    if !english_only && !language.eq_ignore_ascii_case("Auto") && lang_code.is_none() {
        warn!("Language '{}' has no whisper code — auto-detecting", language);
    }

    info!(
        "Whisper CLI: {:?} model: {:?} wav: {:?} lang: {:?}",
        cli, model_file, wav_path, lang_code,
    );
    let thread_n = param_int(descriptor, "threads").clamp(1, 16);
    let beam_n = param_int(descriptor, "beam_size").clamp(1, 8);
    let translate = param_bool(descriptor, "translate");
    info!("Whisper: user-tuned threads={} beam-size={} translate={}", thread_n, beam_n, translate);

    let mut cmd = Command::new(cli);
    no_window(&mut cmd);
    cmd.arg("-m")
        .arg(&model_file)
        .arg("-f")
        .arg(wav_path);
    if let Some(code) = lang_code {
        cmd.arg("-l").arg(code);
    }
    // -tr keeps the engine's built-in AST path; omit it otherwise so
    // non-English speakers keep their own language.
    if translate {
        cmd.arg("-tr");
    }
    cmd.arg("--no-timestamps")
        .arg("--suppress-nst")
        // Anti-hallucination: the default 0.60 no-speech threshold lets
        // room-noise clips decode as "you"/"yeah" (measured on 1s noise
        // clips: RMS 123, ZCR 0.13). At 0.85 those return empty while real
        // speech (low no-speech probability) decodes untouched.
        .arg("-nth")
        .arg("0.85")
        .arg("-t")
        .arg(thread_n.to_string())
        .arg("-bs")
        .arg(beam_n.to_string());
    let output = run_bounded_output(&mut cmd, engine_timeout(wav_path))
        .context("Failed to run whisper-cli")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        warn!("whisper-cli error: {}", stderr);
        anyhow::bail!(
            "whisper-cli failed ({}): {}",
            describe_exit(&output.status),
            stderr
        );
    }

    let text = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|l| l.trim())
        .filter(|l| {
            if l.is_empty() {
                return false;
            }
            let low = l.to_lowercase();
            if low == "[blank audio]" || low == "[blank_audio]" || low == "[blank]" {
                return false;
            }
            if low.starts_with('[') && low.ends_with(']') {
                return false;
            }
            if low.starts_with('(') && low.ends_with(')') {
                return false;
            }
            true
        })
        .collect::<Vec<_>>()
        .join(" ");

    let trimmed = text.trim();
    let low = trimmed.to_lowercase();
    if low == "[blank audio]" || low == "[blank_audio]" || low == "[blank]" {
        return Ok(String::new());
    }

    Ok(trimmed.to_string())
}

fn transcribe_sherpa_onnx(
    config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
    family: &EngineFamily,
    descriptor: &ModelDescriptor,
) -> Result<String> {
    let cli = config
        .sherpa_onnx_path
        .as_ref()
        .context("sherpa-onnx-offline not found")?;

    // sherpa-onnx uses `--opt=value` syntax (space-separated `--opt value`
    // is rejected as "Invalid option"). CPU-optimised: user-tunable threads
    // (default 4), cpu provider, explicit model-type so the model loads once.
    let num_threads = param_int(descriptor, "threads").clamp(1, 16) as u32;

    let mut cmd = Command::new(cli);
    no_window(&mut cmd);

    match family {
        EngineFamily::NemoTransducer => {
            let encoder = model_dir.join("encoder.int8.onnx");
            let decoder = model_dir.join("decoder.int8.onnx");
            let joiner = model_dir.join("joiner.int8.onnx");
            let tokens = model_dir.join("tokens.txt");
            cmd.arg(format!("--transducer-encoder={}", encoder.display()))
                .arg(format!("--transducer-decoder={}", decoder.display()))
                .arg(format!("--transducer-joiner={}", joiner.display()))
                .arg(format!("--tokens={}", tokens.display()));
        }
        EngineFamily::NemoCTC => {
            let model = model_dir.join("model.int8.onnx");
            let tokens = model_dir.join("tokens.txt");
            cmd.arg(format!("--nemo-ctc-model={}", model.display()))
                .arg(format!("--tokens={}", tokens.display()));
        }
        EngineFamily::SherpaOnnx => {
            let encoder = model_dir.join("encoder_model.ort");
            let decoder_merged = model_dir.join("decoder_model_merged.ort");
            let decoder_cached = model_dir.join("cached_decoder_model.ort");
            let decoder_uncached = model_dir.join("uncached_decoder_model.ort");
            let tokens = model_dir.join("tokens.txt");
            let preprocessor = model_dir.join("preprocess.ort");

            if decoder_merged.exists() {
                cmd.arg(format!("--moonshine-encoder={}", encoder.display()))
                    .arg(format!(
                        "--moonshine-merged-decoder={}",
                        decoder_merged.display()
                    ))
                    .arg(format!("--tokens={}", tokens.display()));
                if preprocessor.exists() {
                    cmd.arg(format!(
                        "--moonshine-preprocessor={}",
                        preprocessor.display()
                    ));
                }
            } else {
                if preprocessor.exists() {
                    cmd.arg(format!(
                        "--moonshine-preprocessor={}",
                        preprocessor.display()
                    ));
                }
                cmd.arg(format!("--moonshine-encoder={}", encoder.display()))
                    .arg(format!(
                        "--moonshine-uncached-decoder={}",
                        decoder_uncached.display()
                    ))
                    .arg(format!(
                        "--moonshine-cached-decoder={}",
                        decoder_cached.display()
                    ))
                    .arg(format!("--tokens={}", tokens.display()));
            }
        }
        _ => {}
    }

    cmd.arg(format!("--num-threads={num_threads}"))
        .arg("--provider=cpu");
    // Explicit model-type avoids loading the model twice (sherpa optimisation).
    // Moonshine has no dedicated type — omit it (unknown values just double-load).
    if matches!(family, EngineFamily::NemoTransducer) {
        cmd.arg("--model-type=transducer");
    } else if matches!(family, EngineFamily::NemoCTC) {
        cmd.arg("--model-type=nemo_ctc");
    }

    cmd.arg(wav_path);

    info!("Sherpa ONNX: {:?}", cmd);

    let output = run_bounded_output(&mut cmd, engine_timeout(wav_path))
        .context("Failed to run sherpa-onnx-offline")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        warn!("sherpa-onnx error: {}", stderr);
        anyhow::bail!("sherpa-onnx failed: {}", stderr);
    }

    let stdout_str = String::from_utf8_lossy(&output.stdout);
    let clean_moonshine_str = |raw: &str| -> String {
        let mut s = raw.trim();
        if let Some(idx) = s.find(". ") {
            let prefix = s[..idx].trim();
            if !prefix.is_empty() && prefix.chars().all(|c| c.is_ascii_digit()) {
                s = &s[idx + 2..];
            }
        } else if let Some(idx) = s.find(": ") {
            let prefix = s[..idx].trim();
            if !prefix.is_empty() && prefix.chars().all(|c| c.is_ascii_digit()) {
                s = &s[idx + 2..];
            }
        }
        s.trim().to_string()
    };

    for line in stdout_str.lines().rev() {
        let tr = line.trim();
        if tr.starts_with('{') && tr.ends_with('}') {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(tr) {
                if let Some(t) = v.get("text").and_then(|s| s.as_str()) {
                    let cleaned = clean_moonshine_str(t);
                    return Ok(cleaned);
                }
            }
        }
    }

    let text = stdout_str
        .lines()
        .filter(|l| {
            let tr = l.trim();
            !tr.is_empty()
                && !tr.starts_with("Duration")
                && !tr.starts_with("OfflineRecognizerConfig")
                && !tr.starts_with("Creating ")
                && !tr.starts_with("Started at")
                && !tr.starts_with("Done!")
                && !tr.starts_with("Elapsed")
                && !tr.starts_with("Audio duration")
                && !tr.starts_with("Real-time factor")
        })
        .map(|l| clean_moonshine_str(l))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");

    Ok(text)
}

fn transcribe_vosk(
    config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
) -> Result<String> {
    // 1. Optional helper binary (Windows layout)
    if let Some(cli) = &config.vosk_path {
        if cli.is_file() {
            info!("Vosk CLI: {:?} model: {:?} wav: {:?}", cli, model_dir, wav_path);
            let mut vc = Command::new(cli);
            no_window(&mut vc);
            vc.arg("-m").arg(model_dir).arg("-i").arg(wav_path);
            let output = run_bounded_output(&mut vc, engine_timeout(wav_path))
                .context("Failed to run vosk_transcriber")?;
            if output.status.success() {
                let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if !text.is_empty() { return Ok(text); }
            } else {
                warn!("vosk_transcriber failed: {}", String::from_utf8_lossy(&output.stderr));
            }
        }
    }
    // 2. Native libvosk FFI (Linux primary path; libvosk.so downloaded by
    //    Settings → Models into runtimes/vosk/ or shipped in tools/vosk/).
    transcribe_vosk_native(model_dir, wav_path)
}

#[cfg(target_os = "linux")]
fn vosk_library_candidates() -> Vec<PathBuf> {
    let models_root = crate::models::catalog::models_root();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_default();
    vec![
        models_root.join("runtimes/vosk/libvosk.so"),
        exe_dir.join("tools/vosk/libvosk.so"),
        PathBuf::from("/usr/lib/quickstt/tools/vosk/libvosk.so"),
        exe_dir.join("libvosk.so"),
        PathBuf::from("libvosk.so"),
    ]
}

#[cfg(target_os = "windows")]
fn vosk_library_candidates() -> Vec<PathBuf> {
    let models_root = crate::models::catalog::models_root();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_default();
    vec![
        models_root.join("runtimes/vosk/libvosk.dll"),
        models_root.join("runtimes/vosk/vosk.dll"),
        exe_dir.join("tools/vosk/libvosk.dll"),
        exe_dir.join("tools/vosk/vosk.dll"),
        exe_dir.join("libvosk.dll"),
        exe_dir.join("vosk.dll"),
        PathBuf::from("libvosk.dll"),
        PathBuf::from("vosk.dll"),
        exe_dir.join("../vosk_api/vosk-win64-0.3.42/libvosk.dll"),
        exe_dir.join("../../vosk_api/vosk-win64-0.3.42/libvosk.dll"),
    ]
}

/// Minimal Vosk C-API binding driven through `libloading` so no build-time
/// link dependency exists. Reads a 16 kHz mono WAV and returns the final
/// recognition JSON's "text" field.
fn transcribe_vosk_native(model_dir: &Path, wav_path: &Path) -> Result<String> {
    use libloading::{Library, Symbol};

    let lib_path = vosk_library_candidates()
        .into_iter()
        .find(|p| p.exists())
        .context(
            "libvosk not found — install the Vosk Small EN (50M) model from Settings → Models \
             (the runtime library is downloaded alongside it)",
        )?;
    // Windows: libvosk.dll depends on MinGW runtimes (libgcc_s_seh-1.dll,
    // libstdc++-6.dll, libwinpthread-1.dll) shipped alongside it in
    // runtimes/vosk/. The loader searches only the app dir + PATH by default,
    // so add the DLL's own dir to the search path first — otherwise LoadLibrary
    // fails with "module not found" even though libvosk.dll exists.
    #[cfg(target_os = "windows")]
    {
        if let Some(dir) = lib_path.parent() {
            use std::os::windows::ffi::OsStrExt;
            use windows::core::PCWSTR;
            use windows::Win32::System::LibraryLoader::SetDllDirectoryW;
            let wide: Vec<u16> = dir
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                let _ = SetDllDirectoryW(PCWSTR(wide.as_ptr()));
            }
            // Pre-load the MinGW deps explicitly so a PATH without them still works.
            for dep in ["libgcc_s_seh-1.dll", "libstdc++-6.dll", "libwinpthread-1.dll"] {
                let p = dir.join(dep);
                if p.exists() {
                    unsafe {
                        let _ = Library::new(&p);
                    }
                }
            }
        }
    }
    unsafe {
        let lib = Library::new(&lib_path)
            .with_context(|| format!("Failed to load {:?} (missing MinGW deps? check runtimes/vosk/ holds libgcc/libstdc++/libwinpthread alongside libvosk.dll)", lib_path))?;

        type ModelNew = unsafe extern "C" fn(*const std::ffi::c_char) -> *mut core::ffi::c_void;
        type RecNew = unsafe extern "C" fn(
            *mut core::ffi::c_void,
            f32,
        ) -> *mut core::ffi::c_void;
        type AcceptWaveform = unsafe extern "C" fn(
            *mut core::ffi::c_void,
            *const i16,
            i32,
        ) -> i32;
        type FinalResult =
            unsafe extern "C" fn(*mut core::ffi::c_void) -> *const std::ffi::c_char;
        type FreeRecognizer = unsafe extern "C" fn(*mut core::ffi::c_void);
        type FreeModel = unsafe extern "C" fn(*mut core::ffi::c_void);

        let model_new: Symbol<ModelNew> = lib.get(b"vosk_model_new")?;
        let rec_new: Symbol<RecNew> = lib.get(b"vosk_recognizer_new")?;
        let accept: Symbol<AcceptWaveform> = lib.get(b"vosk_recognizer_accept_waveform_s")?;
        let final_result: Symbol<FinalResult> = lib.get(b"vosk_recognizer_final_result")?;
        let rec_free: Symbol<FreeRecognizer> = lib.get(b"vosk_recognizer_free")?;
        let model_free: Symbol<FreeModel> = lib.get(b"vosk_model_free")?;

        let c_model = std::ffi::CString::new(model_dir.to_string_lossy().as_bytes())?;
        let model_ptr = model_new(c_model.as_ptr());
        if model_ptr.is_null() {
            anyhow::bail!("VoskModelNew failed for {:?}", model_dir);
        }
        let rec_ptr = rec_new(model_ptr, 16000.0);
        if rec_ptr.is_null() {
            model_free(model_ptr);
            anyhow::bail!("VoskRecognizerNew failed");
        }

        let mut reader = hound::WavReader::open(wav_path)
            .with_context(|| format!("Failed to open wav {:?}", wav_path))?;
        let mut chunk = Vec::with_capacity(3200);
        let result_json: String = {
            for sample in reader.samples::<i16>() {
                let s = sample.unwrap_or(0);
                chunk.push(s);
                if chunk.len() >= 3200 {
                    accept(rec_ptr, chunk.as_ptr(), chunk.len() as i32);
                    chunk.clear();
                }
            }
            if !chunk.is_empty() {
                accept(rec_ptr, chunk.as_ptr(), chunk.len() as i32);
            }
            let res = final_result(rec_ptr);
            if res.is_null() {
                String::new()
            } else {
                std::ffi::CStr::from_ptr(res).to_string_lossy().into_owned()
            }
        };

        rec_free(rec_ptr);
        model_free(model_ptr);

        let parsed: serde_json::Value = serde_json::from_str(result_json.trim())
            .unwrap_or(serde_json::json!({}));
        Ok(parsed
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn transcribe_vosk_native(_model_dir: &Path, _wav_path: &Path) -> Result<String> {
    anyhow::bail!("Native Vosk transcription unsupported on this platform")
}

static NEMOTRON_SESSION: Lazy<Mutex<Option<ParakeetSession>>> = Lazy::new(|| Mutex::new(None));

pub fn nemotron_unload() {
    // Terminate, don't politely "unload": killing the child is the only
    // release whose effect (worker gone, model RAM freed) is verifiable
    // in the process list. Next Nemotron/Qwen3 turn respawns it lazily.
    let mut guard = match NEMOTRON_SESSION.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if let Some(s) = guard.take() {
        info!("Nemotron worker terminated (idle offload, pid={})", s.child.id());
        drop(s);
    }
}

fn transcribe_nemotron(
    config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
    language: &str,
    descriptor: &ModelDescriptor,
) -> Result<String> {
    // Settings adherence (same rule as the other TCPP families): the Handy
    // launcher ignores argv, so an explicit Threads/Ctx override routes to
    // transcribe-cli first (the only binary that parses them); otherwise
    // the persistent worker stays primary. Fallback loop: a crashing CLI
    // (known on some CPUs for this RNNT) still lands on the worker.
    let mut candidates =
        engine_candidates(config.nemotron_path.clone(), &config.nemotron_fallbacks);
    if candidates.is_empty() {
        anyhow::bail!(
            "Nemotron engine not found — install the Nemotron 3.5 ASR Streaming 0.6B model \
             from Settings → Models (the transcribe.cpp CLI ships with the app)"
        );
    }
    if param_overridden(descriptor, "threads") || param_overridden(descriptor, "ctx") {
        candidates.sort_by_key(|p| {
            let stem = p.file_stem().and_then(|f| f.to_str()).unwrap_or("");
            if stem == "transcribe-cli" || stem == "transcribe" {
                0
            } else {
                1
            }
        });
    }
    let mut last: Option<anyhow::Error> = None;
    for cli in &candidates {
        match transcribe_nemotron_with(cli, model_dir, wav_path, language, descriptor) {
            Ok(t) => return Ok(t),
            Err(e) => {
                warn!("Nemotron engine {:?} failed: {:#}", cli, e);
                last = Some(e);
            }
        }
    }
    Err(last.expect("candidate list is not empty"))
}

fn transcribe_nemotron_with(
    cli: &Path,
    model_dir: &Path,
    wav_path: &Path,
    language: &str,
    descriptor: &ModelDescriptor,
) -> Result<String> {
    let stem = cli.file_stem().and_then(|f| f.to_str()).unwrap_or("");
    let is_tcpp_cli = stem == "transcribe-cli" || stem == "transcribe";

    // Nemotron 3.5 Streaming is trained on 30 languages with in-model
    // language ID. "Auto" (or an unmapped display name) maps to "auto" → the
    // worker passes NULL and the model picks per segment; a forced language
    // becomes a BCP-47 locale tag. Passing the raw display name ("German")
    // used to reach the worker verbatim, which it rejects.
    let lang_code = crate::models::catalog::nemotron_locale_code(language);

    let thread_n = param_threads_auto(descriptor);
    let ctx_n = param_int(descriptor, "ctx");
    info!("Nemotron: user-tuned threads={} ctx={}", thread_n, ctx_n);

    // Q4_K_M is the working CPU quant: Q8_0 decodes to all-<unk> in the
    // shipped GGUF (verified 2026-09: Q4 gives clean JFK transcript, Q8 gives
    // 490x <unk> on CPU and Vulkan). Q4 is also 34% smaller (473MB vs 716MB)
    // and faster on CPU — the efficient native choice.
    let prefer_q4_gguf = |dir: &Path| -> Option<PathBuf> {
        for name in [
            "nemotron-3.5-asr-streaming-0.6b-Q4_K_M.gguf",
            "nemotron-3.5-asr-streaming-0.6b-Q5_K_M.gguf",
            "nemotron-3.5-asr-streaming-0.6b-Q6_K.gguf",
            "nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf",
            "nemotron-3.5-asr-streaming-0.6b-F16.gguf",
        ] {
            let p = dir.join(name);
            if p.exists() {
                return Some(p);
            }
        }
        None
    };

    if is_tcpp_cli {
        let gguf = prefer_q4_gguf(model_dir)
            .or_else(|| find_gguf_file(model_dir).ok())
            .context("No *.gguf model file found")?;
        info!("Nemotron via transcribe-cli {:?} gguf={:?}", cli, gguf);
        let mut nc = Command::new(cli);
        no_window(&mut nc);
        // CPU-optimised: user-tuned threads (the RNNT joint is memory-bound;
        // default 4), user-tuned KV ctx cap (0 = model max), correct locale.
        nc.arg("-m").arg(&gguf)
            .arg("--language").arg(&lang_code)
            .arg("--threads").arg(thread_n.to_string())
            .arg("--n-ctx").arg(ctx_n.to_string())
            .arg("--backend").arg("cpu")
            .arg("--timestamps").arg("word")
            .arg(wav_path);
        let output = run_bounded_output(&mut nc, engine_timeout(wav_path))
            .context("Failed to run transcribe-cli")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            warn!("transcribe-cli error: {}", stderr);
            anyhow::bail!("transcribe-cli failed: {}", stderr);
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let word_times = parse_word_timestamp_lines(&text);
        store_word_times(wav_path, word_times.clone());
        let clean = if let Some(line) = text
            .lines()
            .find_map(|l| l.trim_start().strip_prefix("text:"))
        {
            line.trim().to_string()
        } else if !word_times.is_empty() {
            join_word_times(&word_times)
        } else {
            clean_nemotron_text(&text)
        };
        // CLI fallback still crashes on some CPUs for Nemotron RNNT — if it
        // returns empty/<unk>-only, surface it as empty (VAD gate drops it)
        // rather than crashing the turn.
        return Ok(clean);
    }

    // Windows helper binary: persistent JSON-RPC worker (Handy stack).
    if !model_dir.exists() {
        anyhow::bail!("Nemotron model directory not found: {:?}", model_dir);
    }

    let mut guard = NEMOTRON_SESSION
        .lock()
        .map_err(|_| anyhow::anyhow!("Nemotron session lock poisoned"))?;

    let worker_args = transcribe_cpp_worker_args(descriptor);
    let dead = guard
        .as_mut()
        .map(|s| matches!(s.child.try_wait(), Ok(Some(_))))
        .unwrap_or(true);
    let needs_spawn = dead
        || guard
            .as_ref()
            .map(|s| stale_worker(s, cli, &worker_args))
            .unwrap_or(true);
    if needs_spawn {
        *guard = Some(spawn_parakeet_session(cli, &worker_args)?);
    }

    let session = guard
        .as_mut()
        .context("Nemotron session was not initialised")?;

    // Pass the explicit Q4 file path (not the dir) so the worker's
    // resolveGgufPath picks the working quant even when a broken Q8 sits
    // alongside it. Falls back to the dir for older installs.
    let load_path: PathBuf = prefer_q4_gguf(model_dir)
        .unwrap_or_else(|| model_dir.to_path_buf());
    let load_key = load_path.clone();
    let lang_arg = lang_code.clone();
    if session.loaded_model_dir.as_deref() != Some(model_dir)
        || session.loaded_file.as_deref() != Some(load_path.as_path())
    {
        let response = parakeet_request(
            session,
            json!({
                "action": "load",
                "model_path": load_path.to_string_lossy(),
                "language": lang_arg,
            }),
        )?;
        ensure_parakeet_ok(response, "load")?;
        session.loaded_model_dir = Some(model_dir.to_path_buf());
        session.loaded_file = Some(load_path.clone());
        // Remember the resolved file for diagnostics (session key stays dir).
        let _ = load_key;
    }

    let response = parakeet_request(
        session,
        json!({
            "action": "transcribe",
            "audio_path": wav_path.to_string_lossy(),
            "language": lang_code,
        }),
    )?;
    let text = ensure_parakeet_ok(response, "transcribe")?.unwrap_or_default();
    Ok(clean_nemotron_text(&text))
}

/// Qwen3-ASR 0.6B via the Handy transcribe.cpp GGUF worker (same persistent
/// JSON protocol as Nemotron). Offline per-utterance model: no stream_* calls.
/// The port accepts auto-detect only, so the request language is "auto"
/// (the worker maps that to NULL) regardless of the UI selection.
fn transcribe_qwen3_asr(
    config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
    descriptor: &ModelDescriptor,
) -> Result<String> {
    transcribe_tcpp_gguf(config, model_dir, wav_path, descriptor, find_qwen3_gguf, "Qwen3-ASR")
}

/// Cohere Transcribe 2.0 / 2.0 Nano via the same transcribe.cpp worker.
fn transcribe_cohere(
    config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
    descriptor: &ModelDescriptor,
) -> Result<String> {
    transcribe_tcpp_gguf(
        config,
        model_dir,
        wav_path,
        descriptor,
        find_cohere_gguf,
        "Cohere Transcribe",
    )
}

/// NVIDIA Parakeet Unified EN 0.6B via the same transcribe.cpp worker.
fn transcribe_parakeet_unified(
    config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
    descriptor: &ModelDescriptor,
) -> Result<String> {
    transcribe_tcpp_gguf(
        config,
        model_dir,
        wav_path,
        descriptor,
        find_parakeet_unified_gguf,
        "Parakeet Unified EN",
    )
}

/// FunAudioLLM SenseVoice-Small (GGUF) via the same transcribe.cpp worker.
fn transcribe_sensevoice_gguf(
    config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
    descriptor: &ModelDescriptor,
) -> Result<String> {
    transcribe_tcpp_gguf(
        config,
        model_dir,
        wav_path,
        descriptor,
        find_sensevoice_gguf,
        "SenseVoice-Small",
    )
}

/// OpenAI Whisper Small (GGUF) via the same transcribe.cpp worker.
fn transcribe_whisper_gguf(
    config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
    descriptor: &ModelDescriptor,
) -> Result<String> {
    transcribe_tcpp_gguf(
        config,
        model_dir,
        wav_path,
        descriptor,
        find_whisper_gguf,
        "Whisper Small",
    )
}

/// QVAC TranscribePsy2 via the one-shot QVAC `parakeet` engine CLI
/// (tools/qvac_parakeet). Unlike the Handy TCPP models these GGUFs use
/// QVAC's own parakeet dialect, so they never touch transcribe.cpp.
/// Runtime: explicit CPU/Vulkan maps to `--backend`; Auto omits it and
/// the engine picks (GPU backend when the shipped build has one).
fn transcribe_qvac_parakeet(
    config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
    descriptor: &ModelDescriptor,
) -> Result<String> {
    let cli = config.qvac_parakeet_path.as_ref().context(
        "QVAC parakeet engine not found — it ships with the app under tools/qvac_parakeet",
    )?;
    let gguf = find_transcribepsy2_gguf(model_dir)?;
    let threads = param_threads_auto(descriptor);
    // Vulkan without the GPU pack installed hard-fails in the engine;
    // downgrade to CPU (pack arrives on demand via Settings).
    let backend = param(descriptor, "backend").trim().to_lowercase();
    let backend = if backend == "vulkan"
        && !crate::models::gpu_runtime::vulkan_lib_present(&cli)
    {
        warn!("QVAC Vulkan requested but GPU runtime not installed — CPU fallback");
        "cpu".to_string()
    } else {
        backend
    };
    info!(
        "TranscribePsy2 via QVAC parakeet {:?} gguf={:?} threads={} backend={}",
        cli, gguf, threads, backend
    );
    let mut cmd = Command::new(cli);
    no_window(&mut cmd);
    // The engine loads ggml shared libraries staged beside the binary.
    if let Some(dir) = cli.parent() {
        cmd.current_dir(dir);
        #[cfg(target_os = "linux")]
        {
            // Beside the binary first, then the user-writable runtimes
            // mirror (deb installs can't extract the GPU pack into the
            // root-owned tools dir — see gpu_runtime::extract_root).
            let mut parts = vec![dir.display().to_string()];
            let rt = crate::models::gpu_runtime::runtimes_engine_dir("qvac_parakeet");
            if rt.is_dir() {
                parts.push(rt.display().to_string());
            }
            let cur = std::env::var("LD_LIBRARY_PATH").unwrap_or_default();
            let mut joined = parts.join(":");
            if !cur.is_empty() {
                joined = format!("{joined}:{cur}");
            }
            cmd.env("LD_LIBRARY_PATH", joined);
        }
    }
    cmd.arg("--model")
        .arg(&gguf)
        .arg("--wav")
        .arg(wav_path)
        .arg("--threads")
        .arg(threads.to_string());
    if backend == "cpu" || backend == "vulkan" {
        cmd.arg("--backend").arg(&backend);
    }
    let output = run_bounded_output(&mut cmd, engine_timeout(wav_path))
        .context("Failed to run QVAC parakeet engine")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        warn!("QVAC parakeet error: {}", stderr);
        anyhow::bail!(
            "QVAC parakeet failed ({}): {}",
            describe_exit(&output.status),
            stderr
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_qvac_output(&stdout))
}

/// Extract the transcript from QVAC parakeet CLI stdout. The CLI prints
/// log chatter plus the transcript; JSON lines carrying a `text` field
/// win, then an explicit `text:`/`transcript:` line, then the remaining
/// non-log lines joined.
fn parse_qvac_output(stdout: &str) -> String {
    let mut json_text: Option<String> = None;
    for line in stdout.lines() {
        let line = line.trim();
        if line.starts_with('{') {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                if let Some(t) = v.get("text").and_then(|s| s.as_str()) {
                    json_text = Some(t.to_string());
                }
            }
        }
    }
    if let Some(t) = json_text {
        if !t.trim().is_empty() {
            return t.trim().to_string();
        }
    }
    for line in stdout.lines() {
        let t = line.trim();
        for prefix in ["text:", "transcript:", "Transcript:"] {
            if let Some(rest) = t.strip_prefix(prefix) {
                return rest.trim().to_string();
            }
        }
    }
    let is_log = |l: &str| {
        l.starts_with('[')
            || l.starts_with("ggml")
            || l.starts_with("parakeet")
            || l.to_lowercase().contains("elapsed")
            || l.to_lowercase().contains("loading model")
            || l.to_lowercase().contains("detected language")
    };
    let kept: Vec<&str> = stdout
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with('{') && !is_log(l))
        .collect();
    kept.join(" ")
}

/// Shared transcribe.cpp GGUF path (Qwen3-ASR, Cohere Transcribe, Parakeet
/// Unified, SenseVoice-Small): try every
/// available engine binary in priority order, `finder` resolving the weights.
fn transcribe_tcpp_gguf(
    config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
    descriptor: &ModelDescriptor,
    finder: fn(&Path) -> Result<PathBuf>,
    label: &str,
) -> Result<String> {
    let mut candidates = engine_candidates(config.nemotron_path.clone(), &config.nemotron_fallbacks);
    if candidates.is_empty() {
        anyhow::bail!(
            "{} engine not found — install the model from Settings → Models \
             (the transcribe.cpp worker ships with the app)",
            label
        );
    }
    // Explicit Runtime (CPU/Vulkan) — and explicit Threads/Ctx overrides —
    // route to transcribe-cli first: it is the only binary that parses
    // --backend/--threads/--n-ctx. The Handy launcher (nemotron_engine.exe)
    // ignores argv entirely and loads transcribe.dll with its own defaults,
    // so a user-saved Threads choice must not silently ride the worker.
    // Auto + no overrides keeps the fast persistent worker.
    let explicit_backend = descriptor.params().iter().any(|p| p.key == "backend")
        && {
            let b = param(descriptor, "backend").trim().to_lowercase();
            !b.is_empty() && b != "auto"
        };
    // Cohere Clean style can ONLY be honoured by transcribe-cli (the
    // Handy launcher ignores argv and always produces the engine default
    // verbatim style), so a Clean choice routes to the CLI like an
    // explicit backend. Verbatim keeps the fast persistent worker.
    let style_clean = descriptor.params().iter().any(|p| p.key == "style")
        && param(descriptor, "style").trim().eq_ignore_ascii_case("clean");
    let prefer_cli = explicit_backend
        || style_clean
        || param_overridden(descriptor, "threads")
        || param_overridden(descriptor, "ctx");
    if prefer_cli {
        candidates.sort_by_key(|p| {
            let stem = p.file_stem().and_then(|f| f.to_str()).unwrap_or("");
            if stem == "transcribe-cli" || stem == "transcribe" {
                0
            } else {
                1
            }
        });
    }
    let mut last: Option<anyhow::Error> = None;
    for cli in &candidates {
        match transcribe_tcpp_gguf_with(
            config, model_dir, wav_path, cli, descriptor, finder, label,
        ) {
            Ok(text) => return Ok(text),
            Err(e) => {
                warn!("{} engine {:?} failed: {:#}", label, cli, e);
                last = Some(e);
            }
        }
    }
    Err(last.expect("candidate list is not empty"))
}

fn transcribe_tcpp_gguf_with(
    _config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
    cli: &Path,
    descriptor: &ModelDescriptor,
    finder: fn(&Path) -> Result<PathBuf>,
    label: &str,
) -> Result<String> {
    let gguf = finder(model_dir)?;
    let stem = cli.file_stem().and_then(|f| f.to_str()).unwrap_or("");
    let is_tcpp_cli = stem == "transcribe-cli" || stem == "transcribe";

    if is_tcpp_cli {
        let thread_n = param_threads_auto(descriptor);
        let ctx_n = param_int(descriptor, "ctx").clamp(0, 32768);
        info!(
            "{} via transcribe-cli {:?} gguf={:?} threads={} ctx={}",
            label, cli, gguf, thread_n, ctx_n
        );
        // Runtime choice: only descriptors that declare a "backend" param
        // (Cohere) can deviate; everything else keeps the historical CPU pin.
        // "Auto" omits the flag so the engine picks a GPU backend itself.
        let backend = if descriptor.params().iter().any(|p| p.key == "backend") {
            param(descriptor, "backend").to_lowercase()
        } else {
            "cpu".to_string()
        };
        // Vulkan without the GPU pack hard-fails this CLI (and when it's
        // the only candidate the error reaches the user): run CPU instead.
        let backend = if backend == "vulkan"
            && !crate::models::gpu_runtime::vulkan_lib_present(cli)
        {
            warn!("transcribe-cli Vulkan requested but GPU runtime not installed — CPU fallback");
            "cpu".to_string()
        } else {
            backend
        };
        let mut nc = Command::new(cli);
        no_window(&mut nc);
        // No --language: this port only supports auto-detect.
        nc.arg("-m").arg(&gguf).arg("--threads").arg(thread_n.to_string());
        nc.arg("--n-ctx").arg(ctx_n.to_string());
        if backend != "auto" {
            nc.arg("--backend").arg(&backend);
        }
        // Cohere native style (declared only by Cohere descriptors).
        if descriptor.params().iter().any(|p| p.key == "style") {
            let style = param(descriptor, "style").trim().to_lowercase();
            if style == "clean" || style == "verbatim" {
                nc.arg("--style").arg(style);
            }
        }
        // Word timestamps for recording playback highlight (parsed into
        // the sidecar below; the transcript text itself is unchanged).
        nc.arg("--timestamps").arg("word");
        nc.arg(wav_path);
        let output = run_bounded_output(&mut nc, engine_timeout(wav_path))
            .context("Failed to run transcribe-cli")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            warn!("transcribe-cli ({}) error: {}", label, stderr);
            anyhow::bail!(
                "transcribe-cli failed ({}): {}",
                describe_exit(&output.status),
                stderr
            );
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let word_times = parse_word_timestamp_lines(&text);
        store_word_times(wav_path, word_times.clone());
        // transcribe-cli prints a metadata block then `text: <transcript>`
        // and `detected-language: xx`; prefer the explicit transcript line.
        if let Some(line) = text
            .lines()
            .find_map(|l| l.trim_start().strip_prefix("text:"))
        {
            return Ok(line.trim().to_string());
        }
        if !word_times.is_empty() {
            return Ok(join_word_times(&word_times));
        }
        return Ok(clean_nemotron_text(&text));
    }

    if !model_dir.exists() {
        anyhow::bail!("{} model directory not found: {:?}", label, model_dir);
    }

    let mut guard = NEMOTRON_SESSION
        .lock()
        .map_err(|_| anyhow::anyhow!("{} session lock poisoned", label))?;

    let worker_args = transcribe_cpp_worker_args(descriptor);
    let dead = guard
        .as_mut()
        .map(|s| matches!(s.child.try_wait(), Ok(Some(_))))
        .unwrap_or(true);
    let needs_spawn = dead
        || guard
            .as_ref()
            .map(|s| stale_worker(s, cli, &worker_args))
            .unwrap_or(true);
    if needs_spawn {
        *guard = Some(spawn_parakeet_session(cli, &worker_args)?);
    }
    info!(
        "{} via transcribe.cpp worker {:?} gguf={:?} args={:?}",
        label, cli, gguf, worker_args
    );

    let session = guard
        .as_mut()
        .with_context(|| format!("{} session was not initialised", label))?;

    if session.loaded_model_dir.as_deref() != Some(model_dir)
        || session.loaded_file.as_deref() != Some(gguf.as_path())
    {
        let response = parakeet_request(
            session,
            json!({
                "action": "load",
                "model_path": gguf.to_string_lossy(),
                "language": "auto",
            }),
        )?;
        ensure_parakeet_ok(response, "load")?;
        session.loaded_model_dir = Some(model_dir.to_path_buf());
        session.loaded_file = Some(gguf.clone());
    }

    let response = parakeet_request(
        session,
        json!({
            "action": "transcribe",
            "audio_path": wav_path.to_string_lossy(),
        }),
    )?;
    let text = ensure_parakeet_ok(response, "transcribe")?.unwrap_or_default();
    Ok(clean_nemotron_text(&text))
}

/// Pick the best available Qwen3-ASR GGUF (Q4_K_M default, then higher
/// quants; any Qwen3 gguf as a last resort).
fn find_qwen3_gguf(model_dir: &Path) -> Result<PathBuf> {
    for name in [
        "Qwen3-ASR-0.6B-Q4_K_M.gguf",
        "Qwen3-ASR-0.6B-Q5_K_M.gguf",
        "Qwen3-ASR-0.6B-Q6_K.gguf",
        "Qwen3-ASR-0.6B-Q8_0.gguf",
        "Qwen3-ASR-0.6B-F16.gguf",
        "Qwen3-ASR-0.6B-BF16.gguf",
    ] {
        let p = model_dir.join(name);
        if p.exists() {
            return Ok(p);
        }
    }
    if let Ok(entries) = std::fs::read_dir(model_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("Qwen3-ASR") && name.ends_with(".gguf") {
                return Ok(entry.path());
            }
        }
    }
    anyhow::bail!("No Qwen3-ASR *.gguf model file found in {:?}", model_dir)
}

/// Pick the best Cohere Transcribe GGUF: int4 default first, then higher
/// quants (int8 last); any Cohere gguf as a final fallback.
fn find_cohere_gguf(model_dir: &Path) -> Result<PathBuf> {
    let entries: Vec<PathBuf> = std::fs::read_dir(model_dir)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    for quant in crate::models::catalog::COHERE_QUANTS {
        let suffix = format!("-{}.gguf", quant);
        if let Some(p) = entries.iter().find(|p| {
            p.file_name()
                .map(|n| {
                    let n = n.to_string_lossy();
                    n.starts_with("cohere-transcribe") && n.ends_with(&suffix)
                })
                .unwrap_or(false)
        }) {
            return Ok(p.clone());
        }
    }
    if let Some(p) = entries.iter().find(|p| {
        p.file_name()
            .map(|n| {
                let n = n.to_string_lossy();
                n.starts_with("cohere-transcribe") && n.ends_with(".gguf")
            })
            .unwrap_or(false)
    }) {
        return Ok(p.clone());
    }
    anyhow::bail!("No Cohere Transcribe *.gguf model file found in {:?}", model_dir)
}

/// Generic transcribe.cpp GGUF finder: int4 default first, then higher quants
/// (int8 last); any file with the published prefix as a final fallback.
fn find_tcpp_gguf_by_prefix(model_dir: &Path, prefix: &str, label: &str) -> Result<PathBuf> {
    let entries: Vec<PathBuf> = std::fs::read_dir(model_dir)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    let has_prefix = |p: &PathBuf, suffix: &str| {
        p.file_name()
            .map(|n| {
                let n = n.to_string_lossy();
                n.starts_with(prefix) && n.ends_with(suffix)
            })
            .unwrap_or(false)
    };
    for quant in crate::models::catalog::TCPP_QUANTS {
        let suffix = format!("-{}.gguf", quant);
        if let Some(p) = entries.iter().find(|p| has_prefix(p, &suffix)) {
            return Ok(p.clone());
        }
    }
    if let Some(p) = entries.iter().find(|p| has_prefix(p, ".gguf")) {
        return Ok(p.clone());
    }
    anyhow::bail!("No {} *.gguf model file found in {:?}", label, model_dir)
}

fn find_parakeet_unified_gguf(model_dir: &Path) -> Result<PathBuf> {
    find_tcpp_gguf_by_prefix(model_dir, "parakeet-unified-en-0.6b-", "Parakeet Unified EN")
}

fn find_sensevoice_gguf(model_dir: &Path) -> Result<PathBuf> {
    find_tcpp_gguf_by_prefix(model_dir, "SenseVoiceSmall-", "SenseVoice-Small")
}

fn find_whisper_gguf(model_dir: &Path) -> Result<PathBuf> {
    find_tcpp_gguf_by_prefix(model_dir, "whisper-small-", "Whisper Small")
}

fn find_transcribepsy2_gguf(model_dir: &Path) -> Result<PathBuf> {
    find_tcpp_gguf_by_prefix(model_dir, "transcribepsy2-", "TranscribePsy2")
}

/// Liquid AI LFM3-Audio-2B via llama.cpp's `llama cli` (one-shot, offline).
/// `llama cli` runs an in-process llama-server and exits after one turn
/// (`-st`), so no RAM stays resident between turns; the price is a model
/// load per turn (like whisper-cli). The ASR contract is the system prompt
/// ("Perform ASR in <language>." / "Perform ASR."); the GGUF stores greedy
/// sampling. Requires llama.cpp b11960 (v0.8.0) or newer.
/// Serializes LFM3-Audio turns. Each segment is a one-shot llama-cli run
/// holding a ~1.1 GB model resident; per-segment stt-transcribe threads used
/// to overlap them into memory exhaustion (four concurrent loads = the
/// machine ground to a halt the moment the user spoke). One at a time: the
/// queue drains oldest-first, RAM stays bounded, and the turn lands when
/// the last segment does.
static LFM3_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn transcribe_lfm3_audio(
    config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
    language: &str,
    descriptor: &ModelDescriptor,
) -> Result<String> {
    let _serial = LFM3_SERIAL
        .lock()
        .map_err(|_| anyhow::anyhow!("LFM3-Audio engine lock poisoned"))?;
    let candidates =
        engine_candidates(config.lfm3_audio_path.clone(), &config.lfm3_audio_fallbacks);
    if candidates.is_empty() {
        anyhow::bail!(
            "LFM3-Audio engine not found — llama-cli (b11960 / v0.8.0+) ships with the \
             app under tools/lfm3_audio; the Linux deb/AppImage carries it under \
             /usr/lib/quickstt/tools/lfm3_audio"
        );
    }

    // Two halves are required and each dir holds exactly one quant pair, so
    // pick them by role: the speech LLM GGUF and its mmproj (audio encoder).
    let mut model_gguf: Option<PathBuf> = None;
    let mut mmproj_gguf: Option<PathBuf> = None;
    if let Ok(entries) = std::fs::read_dir(model_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.to_lowercase().ends_with(".gguf") {
                continue;
            }
            if name.to_lowercase().starts_with("mmproj") {
                mmproj_gguf = Some(entry.path());
            } else if name.starts_with("LFM3-Audio-2B") {
                model_gguf = Some(entry.path());
            }
        }
    }
    let model_file = model_gguf
        .with_context(|| format!("No LFM3-Audio-2B *.gguf model file found in {:?}", model_dir))?;
    let mmproj_file = mmproj_gguf
        .with_context(|| format!("No mmproj-*.gguf projector file found in {:?}", model_dir))?;

    // The ASR contract: "Perform ASR in <language>." forces a language;
    // plain "Perform ASR." lets the model detect it. The GGUF chat template
    // picks this up via the system prompt — never bake it into -p.
    let trimmed = language.trim();
    let sys_prompt = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("Auto") {
        "Perform ASR.".to_string()
    } else {
        format!("Perform ASR in {}.", trimmed)
    };

    // `llama-cli` runs an in-process llama-server and (with -st) exits after
    // one turn. Its stdout is a banner + echo, so instead capture the
    // deterministic "User:/Assistant:" artifact via -o: the transcript is the
    // text after the LAST "Assistant:" marker, minus any reasoning block.
    let out_path = std::env::temp_dir().join(format!(
        "quickstt_lfm3_asr_{}_{}.txt",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));

    let mut last: Option<anyhow::Error> = None;
    for cli in &candidates {
        let result = transcribe_lfm3_audio_with(
            cli,
            &model_file,
            &mmproj_file,
            wav_path,
            &sys_prompt,
            &out_path,
            descriptor,
        );
        let _ = std::fs::remove_file(&out_path);
        match result {
            Ok(text) => return Ok(text),
            Err(e) => {
                warn!("LFM3-Audio engine {:?} failed: {:#}", cli, e);
                last = Some(e);
            }
        }
    }
    Err(last.expect("candidate list is not empty"))
}

fn transcribe_lfm3_audio_with(
    cli: &Path,
    model_file: &Path,
    mmproj_file: &Path,
    wav_path: &Path,
    sys_prompt: &str,
    out_path: &Path,
    descriptor: &ModelDescriptor,
) -> Result<String> {
    let thread_n = param_int(descriptor, "threads").clamp(1, 16);
    let ctx_n = param_int(descriptor, "ctx").clamp(512, 32768);
    info!(
        "LFM3-Audio via llama-cli {:?} model: {:?} wav: {:?} sys: {:?} threads={} ctx={}",
        cli, model_file, wav_path, sys_prompt, thread_n, ctx_n,
    );

    let mut cmd = Command::new(cli);
    no_window(&mut cmd);
    cmd.arg("--simple-io")
        .arg("--log-disable")
        .arg("--no-display-prompt")
        .arg("--no-show-timings")
        .arg("--no-warmup")
        .arg("-st")
        // Keep the per-turn context small: utterances are seconds long and
        // the model supports 32K, but a 32K KV cache for every dictation
        // turn is wasteful. 4096 tokens covers minutes of audio (default).
        .arg("-c")
        .arg(ctx_n.to_string())
        .arg("-t")
        .arg(thread_n.to_string())
        .arg("-p")
        .arg("<__media__>")
        .arg("-sys")
        .arg(sys_prompt)
        .arg("--audio")
        .arg(wav_path)
        .arg("-m")
        .arg(model_file)
        .arg("-mm")
        .arg(mmproj_file)
        // The GGUF stores greedy sampling; pin it explicitly.
        .arg("--temp")
        .arg("0")
        .arg("-o")
        .arg(out_path);
    // stdout is the banner/echo; the artifact file is the source of
    // truth. stderr carries any llama.cpp/ggml diagnostics for the log.
    let output = run_bounded_output(&mut cmd, engine_timeout(wav_path))
        .context("Failed to run llama-cli")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        warn!("llama-cli error: {}", stderr);
        anyhow::bail!(
            "llama-cli failed ({}): {}",
            describe_exit(&output.status),
            stderr.trim()
        );
    }

    let artifact = std::fs::read_to_string(out_path)
        .with_context(|| format!("llama-cli produced no output file {:?}", out_path))?;
    let text = parse_lfm3_asr_artifact(&artifact);
    Ok(text)
}

/// Parse the `llama-cli -o` artifact produced for an ASR turn. Layout:
///   User:\n<__media__>\n\nAssistant:\n[Start thinking]\n...\n[End thinking]\n\n<text>\n\n
/// (the reasoning block only appears if the model decides to think — ASR with
/// greedy sampling does not, but stripping it defensively costs nothing).
fn parse_lfm3_asr_artifact(artifact: &str) -> String {
    // The transcript is whatever follows the LAST "Assistant:" marker.
    let marker = "Assistant:";
    let Some(idx) = artifact.rfind(marker) else {
        warn!("LFM3-Audio output file had no 'Assistant:' marker; returning whole artifact");
        return artifact.trim().to_string();
    };
    let mut body = artifact[idx + marker.len()..].trim();

    // Drop a reasoning wrapper if present.
    if let Some(end) = body.find("[End thinking]") {
        body = body[end + "[End thinking]".len()..].trim();
    }

    // A stray "[Start thinking]" without its end marker would be a truncated
    // turn — keep the raw body rather than emit a prompt fragment.
    let cleaned = body
        .lines()
        .map(|l| l.trim_end())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    cleaned
}

/// Cactus Whistle via the `cactus` engine CLI (one-shot, offline; or chunked
/// `--audio-stream` decode in live mode). The engine returns one JSON object
/// per turn: {"text":..,"language":..,"ttft_ms":..,"decode_tps":..} (pieces in
/// stream mode). Language is auto-detected unless the UI selects one of the
/// seven supported languages. The process exits after the turn, so no RAM
/// stays resident.
fn transcribe_whistle(
    config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
    language: &str,
    descriptor: &ModelDescriptor,
) -> Result<String> {
    let candidates = engine_candidates(config.whistle_path.clone(), &config.whistle_fallbacks);
    if candidates.is_empty() {
        anyhow::bail!(
            "Cactus Whistle runtime not found — install the Whistle model from \
             Settings → Models (the Cactus `cactus` engine is fetched with it)"
        );
    }
    let mut last: Option<anyhow::Error> = None;
    for cli in &candidates {
        match transcribe_whistle_with(model_dir, wav_path, language, cli, descriptor) {
            Ok(text) => return Ok(text),
            Err(e) => {
                warn!("Whistle engine {:?} failed: {:#}", cli, e);
                last = Some(e);
            }
        }
    }
    Err(last.expect("candidate list is not empty"))
}

fn transcribe_whistle_with(
    model_dir: &Path,
    wav_path: &Path,
    language: &str,
    cli: &Path,
    descriptor: &ModelDescriptor,
) -> Result<String> {
    let cact = model_dir.join("whistle.cact");
    if !cact.exists() {
        anyhow::bail!("Whistle model file not found: {:?}", cact);
    }
    let thread_n = param_int(descriptor, "threads").clamp(1, 16);
    let mode = param(descriptor, "mode");
    let stream = mode.eq_ignore_ascii_case("stream");
    info!("Whistle: user-tuned threads={} mode={}", thread_n, if stream { "stream" } else { "clip" });

    let mut cmd = Command::new(cli);
    no_window(&mut cmd);
    cmd.arg("--model").arg(&cact).arg("--audio").arg(wav_path);
    if let Some(code) = crate::models::catalog::whisper_code(language) {
        // Whistle supports en/de/fr/es/it/nl/pl; whisper_code covers all of
        // them. Unknown languages fall through to auto-detect.
        if matches!(code, "en" | "de" | "fr" | "es" | "it" | "nl" | "pl") {
            cmd.arg("--audio-language").arg(code);
        }
    }
    cmd.arg("--threads").arg(thread_n.to_string());
    if stream {
        // Chunked decode: the clip is fed to the engine a chunk at a time
        // (default 1 s per --audio-chunk) and the engine prints every piece
        // as it is committed.
        cmd.arg("--audio-stream").arg("--audio-chunk").arg("1");
    }
    let output = run_bounded_output(&mut cmd, engine_timeout(wav_path))
        .context("Failed to run Cactus cactus engine")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        warn!("cactus (Whistle) error: {}", stderr);
        anyhow::bail!(
            "cactus failed ({}): {}",
            describe_exit(&output.status),
            stderr
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    // Clip mode: the last JSON object on stdout is the transcript (banners, if
    // any, precede it). Stream mode: the engine prints every committed piece
    // as it is decoded — join every `text` line with a single space to
    // reconstruct the utterance (matches the clip result).
    let mut pieces: Vec<String> = Vec::new();
    for line in stdout.lines() {
        let line = line.trim();
        if !(line.starts_with('{') && line.contains("\"text\"")) {
            continue;
        }
        match serde_json::from_str::<serde_json::Value>(line) {
            Ok(v) => {
                let t = v.get("text").and_then(|t| t.as_str()).unwrap_or("").trim();
                if !t.is_empty() {
                    pieces.push(t.to_string());
                }
            }
            Err(_) => {}
        }
    }
    if !pieces.is_empty() {
        return Ok(pieces.join(" "));
    }
    // Fallback for older binaries that print bare text.
    Ok(stdout.trim().to_string())
}

/// Telegram TinyASR via the one-shot `quickstt-tinyasr` CLI. The pack's
/// `.tzf.gz`, shared Silero VAD, tinylid and tinypar files are downloaded on
/// demand; the CLI decompresses them in memory, auto-detects the spoken
/// language among the pack's languages (or honours the dashboard's explicit
/// language), transcribes in full-context second-pass mode, and prints plain
/// UTF-8 text. No model RAM stays resident between turns.
fn transcribe_tinyasr(
    config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
    language: &str,
    descriptor: &ModelDescriptor,
) -> Result<String> {
    let candidates = engine_candidates(config.tinyasr_path.clone(), &config.tinyasr_fallbacks);
    if candidates.is_empty() {
        anyhow::bail!(
            "Telegram TinyASR runtime not found — the bundled `quickstt-tinyasr` engine is missing from tools/tinyasr"
        );
    }
    let Some(pack) = crate::models::catalog::tinyasr_pack(descriptor) else {
        anyhow::bail!("Invalid Telegram TinyASR pack: {}", descriptor.model_dir);
    };
    let rt = crate::models::catalog::tinyasr_runtime_dir();
    let model = model_dir.join(format!("{pack}.tzf.gz"));
    if !model.exists() {
        anyhow::bail!("TinyASR pack missing: {}", model.display());
    }
    let vad = rt.join("silero_vad.onnx.gz");
    if !vad.exists() {
        anyhow::bail!("TinyASR Silero VAD missing: {}", vad.display());
    }
    let lid = rt.join("tinylid.bin.gz");
    let para = rt.join("tinypar.tpar.gz");
    let threads = param_int(descriptor, "threads").clamp(1, 16);
    let beam = param(descriptor, "beam").parse::<u32>().unwrap_or(4).clamp(1, 8);
    let para_on = param_bool(descriptor, "para");

    let mut last: Option<anyhow::Error> = None;
    for cli in &candidates {
        let mut cmd = Command::new(cli);
        no_window(&mut cmd);
        cmd.arg("--model").arg(&model)
            .arg("--vad").arg(&vad)
            .arg("--wav").arg(wav_path)
            .arg("--threads").arg(threads.to_string())
            .arg("--beam").arg(beam.to_string());
        if lid.exists() {
            cmd.arg("--lid").arg(&lid);
        }
        if para_on && para.exists() {
            cmd.arg("--para").arg(&para);
        }
        // Map English/other display names to the pack's ISO code where we
        // know it; "Auto" is omitted so tinylid picks the language.
        if let Some(code) = tinyasr_lang_code(language) {
            cmd.arg("--lang").arg(code);
        }
        match run_bounded_output(&mut cmd, engine_timeout(wav_path)) {
            Ok(output) if output.status.success() => {
                let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
                return Ok(text);
            }
            Ok(output) => {
                let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
                warn!("TinyASR engine {:?} failed: {}", cli, err);
                last = Some(anyhow::anyhow!("quickstt-tinyasr failed: {err}"));
            }
            Err(e) => {
                warn!("TinyASR engine {:?} spawn failed: {:#}", cli, e);
                last = Some(e);
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("no TinyASR runtime found")))
}

/// Map a dashboard language display name to the ISO-639-1 code TinyASR uses.
/// `Auto` (or unknown) returns None so tinylid detects within the pack.
fn tinyasr_lang_code(language: &str) -> Option<&'static str> {
    match language.trim() {
        "English" => Some("en"),
        "Russian" => Some("ru"),
        "Ukrainian" => Some("uk"),
        "Spanish" => Some("es"),
        "Italian" => Some("it"),
        "Portuguese" => Some("pt"),
        "French" => Some("fr"),
        "German" => Some("de"),
        "Hindi" => Some("hi"),
        "Marathi" => Some("mr"),
        "Urdu" => Some("ur"),
        "Arabic" => Some("ar"),
        "Chinese" => Some("zh"),
        "Japanese" => Some("ja"),
        "Tamil" => Some("ta"),
        "Telugu" => Some("te"),
        "Kannada" => Some("kn"),
        "Malayalam" => Some("ml"),
        "Bengali" => Some("bn"),
        "Turkish" => Some("tr"),
        "Azerbaijani" => Some("az"),
        _ => None,
    }
}

static CANARY_SESSION: Lazy<Mutex<Option<ParakeetSession>>> = Lazy::new(|| Mutex::new(None));

/// Idle offload for Canary (same async pattern as Parakeet/Nemotron).
pub fn canary_unload() {
    let mut guard = match CANARY_SESSION.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if let Some(s) = guard.take() {
        info!("Canary worker terminated (idle offload, pid={})", s.child.id());
        drop(s);
    }
}

/// Canary 180M Flash via the Handy transcribe.cpp worker (same JSON protocol
/// as Nemotron): GGUF + language + CPU threads. CPU default Q5_K_M per spec;
/// Q4_K_M low-memory fallback. Language maps to canary locales (en/de/fr/es);
/// anything else falls back to en.
fn transcribe_canary(
    config: &SttEngineConfig,
    model_dir: &Path,
    wav_path: &Path,
    language: &str,
    descriptor: &ModelDescriptor,
) -> Result<String> {
    let cli = config.nemotron_path.as_ref().context(
        "Canary engine not found — the Handy transcribe worker ships with the app \
         (tools/nemotron/nemotron_engine)",
    )?;
    let stem = cli.file_stem().and_then(|f| f.to_str()).unwrap_or("");
    // The worker binary handles every GGUF family; a bare transcribe-cli would
    // need per-family flags — route CLI-named binaries through the same worker
    // spawn (they speak the same protocol when built from tools/nemotron).
    let _ = stem;
    let lang_code = if language.eq_ignore_ascii_case("German") {
        "de"
    } else if language.eq_ignore_ascii_case("French") {
        "fr"
    } else if language.eq_ignore_ascii_case("Spanish") {
        "es"
    } else {
        "en"
    };
    if !model_dir.exists() {
        anyhow::bail!("Canary model directory not found: {:?}", model_dir);
    }
    let load_path: PathBuf =
        find_canary_gguf(model_dir).unwrap_or_else(|_| model_dir.to_path_buf());
    // Settings adherence (same rule as Nemotron/Cohere): explicit Threads/
    // Ctx/Translate overrides route to transcribe-cli, the only binary that
    // parses them — the Handy launcher ignores argv. No override → worker.
    if param_overridden(descriptor, "threads")
        || param_overridden(descriptor, "ctx")
        || param_overridden(descriptor, "translate")
    {
        let mut cands = engine_candidates(config.nemotron_path.clone(), &config.nemotron_fallbacks);
        cands.retain(|p| {
            let s = p.file_stem().and_then(|f| f.to_str()).unwrap_or("");
            s == "transcribe-cli" || s == "transcribe"
        });
        if let Some(cli_bin) = cands.first() {
            let gguf = find_canary_gguf(model_dir)?;
            info!(
                "Canary via transcribe-cli {:?} gguf={:?} lang={}",
                cli_bin, gguf, lang_code
            );
            let mut nc = Command::new(cli_bin);
            no_window(&mut nc);
            nc.arg("-m")
                .arg(&gguf)
                .arg("--threads")
                .arg(param_threads_auto(descriptor).to_string())
                .arg("--n-ctx")
                .arg(param_int(descriptor, "ctx").to_string())
                .arg("--language")
                .arg(lang_code);
            if param_bool(descriptor, "translate") {
                nc.arg("--translate");
            }
            nc.arg("--timestamps").arg("word");
            nc.arg(wav_path);
            let output = run_bounded_output(&mut nc, engine_timeout(wav_path))
                .context("Failed to run transcribe-cli (Canary)")?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                warn!("transcribe-cli (Canary) error: {}", stderr);
                anyhow::bail!("transcribe-cli failed (Canary): {}", stderr);
            }
            let text = String::from_utf8_lossy(&output.stdout);
            let word_times = parse_word_timestamp_lines(&text);
            store_word_times(wav_path, word_times.clone());
            if let Some(line) = text
                .lines()
                .find_map(|l| l.trim_start().strip_prefix("text:"))
            {
                return Ok(line.trim().to_string());
            }
            if !word_times.is_empty() {
                return Ok(join_word_times(&word_times));
            }
            return Ok(clean_nemotron_text(&text));
        }
    }
    let mut guard = CANARY_SESSION
        .lock()
        .map_err(|_| anyhow::anyhow!("Canary session lock poisoned"))?;
    let worker_args = transcribe_cpp_worker_args(descriptor);
    let dead = guard
        .as_mut()
        .map(|s| matches!(s.child.try_wait(), Ok(Some(_))))
        .unwrap_or(true);
    let needs_spawn = dead
        || guard
            .as_ref()
            .map(|s| stale_worker(s, cli, &worker_args))
            .unwrap_or(true);
    if needs_spawn {
        *guard = Some(spawn_parakeet_session(cli, &worker_args)?);
    }
    let session = guard
        .as_mut()
        .context("Canary session was not initialised")?;
    if session.loaded_model_dir.as_deref() != Some(model_dir)
        || session.loaded_file.as_deref() != Some(load_path.as_path())
    {
        let response = parakeet_request(
            session,
            json!({
                "action": "load",
                "model_path": load_path.to_string_lossy(),
                "language": lang_code,
            }),
        )?;
        ensure_parakeet_ok(response, "load")?;
        session.loaded_model_dir = Some(model_dir.to_path_buf());
        session.loaded_file = Some(load_path.clone());
    }
    let response = parakeet_request(
        session,
        json!({
            "action": "transcribe",
            "audio_path": wav_path.to_string_lossy(),
            "language": lang_code,
        }),
    )?;
    let text = ensure_parakeet_ok(response, "transcribe")?.unwrap_or_default();
    Ok(clean_nemotron_text(&text))
}

fn find_canary_gguf(model_dir: &Path) -> Result<PathBuf> {
    for prefer in [
        "canary-180m-flash-Q5_K_M.gguf",
        "canary-180m-flash-Q4_K_M.gguf",
        "canary-180m-flash-Q8_0.gguf",
        "canary-180m-flash-F16.gguf",
    ] {
        let p = model_dir.join(prefer);
        if p.exists() {
            return Ok(p);
        }
    }
    if let Ok(entries) = std::fs::read_dir(model_dir) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().ends_with(".gguf") {
                return Ok(entry.path());
            }
        }
    }
    anyhow::bail!("No canary *.gguf found in {:?}", model_dir)
}

fn find_gguf_file(model_dir: &Path) -> Result<PathBuf> {
    // Prefer the working CPU quant first (Q4_K_M verified clean; Q8_0 in the
    // shipped batch decodes to all-<unk>), then any .gguf.
    for prefer in [
        "nemotron-3.5-asr-streaming-0.6b-Q4_K_M.gguf",
        "nemotron-3.5-asr-streaming-0.6b-Q5_K_M.gguf",
        "nemotron-3.5-asr-streaming-0.6b-Q6_K.gguf",
        "nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf",
    ] {
        let p = model_dir.join(prefer);
        if p.exists() {
            return Ok(p);
        }
    }
    if let Ok(entries) = std::fs::read_dir(model_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".gguf") {
                return Ok(entry.path());
            }
        }
    }
    anyhow::bail!("No *.gguf model file found in {:?}", model_dir)
}

/// Strip Handy control tokens; an all-<unk> decode (broken quant) becomes
/// empty so the VAD/hallucination gate drops it instead of pasting garbage.
fn clean_nemotron_text(raw: &str) -> String {    let without_tokens = raw
        .replace("<unk>", "")
        .replace("<pad>", "")
        .replace("<s>", "")
        .replace("</s>", "")
        .replace("<|endoftext|>", "")
        .replace("<lang-en-US>", "")
        .replace("<en-US>", "");
    without_tokens
        .lines()
        .map(|l| l.trim())
        .filter(|l| {
            if l.is_empty() {
                return false;
            }
            let low = l.to_lowercase();
            // transcribe-cli echoes run metadata — never part of the transcript.
            if low.starts_with("audio:")
                || low.starts_with("model:")
                || low.starts_with("run:")
                || low.starts_with("backend:")
                || low.starts_with("timings:")
                || low.starts_with("samples:")
                || low.starts_with("duration:")
                || low.starts_with("sample rate")
                || low.starts_with("name:")
                || low.starts_with("license:")
                || low.starts_with("max audio:")
                || low.starts_with("[info]")
                || low.starts_with("[warn]")
                // Word-timestamp lines `[ 2.42 -> 2.56] word` are timing
                // metadata, never transcript text (callers that want the
                // words join the parsed tokens instead).
                || (low.starts_with('[') && low.contains("->"))
            {
                return false;
            }
            true
        })
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

fn find_ggml_file(model_dir: &Path) -> Result<PathBuf> {
    if let Ok(entries) = std::fs::read_dir(model_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("ggml-") && name.ends_with(".bin") {
                return Ok(entry.path());
            }
        }
    }
    anyhow::bail!("No ggml-*.bin model file found in {:?}", model_dir)
}

pub fn compact_working_set() {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
        unsafe {
            let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    }
    #[cfg(target_os = "linux")]
    {
        // Hint kernel to reclaim — malloc_trim + madvise via libc
        unsafe { libc_madvise_hint(); }
    }
}

#[cfg(target_os = "linux")]
unsafe fn libc_madvise_hint() {
    // Best-effort: call malloc_trim(0) via libc if available
    extern "C" { fn malloc_trim(pad: usize) -> i32; }
    let _ = malloc_trim(0);
}



#[cfg(test)]
mod lfm3_asr_artifact_tests {
    use super::parse_lfm3_asr_artifact;

    #[test]
    fn plain_artifact_returns_transcript() {
        let artifact = "User:\n<__media__>\n\nAssistant:\nThe quick brown fox jumps over the lazy dog.\n\n";
        assert_eq!(
            parse_lfm3_asr_artifact(artifact),
            "The quick brown fox jumps over the lazy dog."
        );
    }

    #[test]
    fn reasoning_block_is_stripped() {
        let artifact = "User:\n<__media__>\n\nAssistant:\n[Start thinking]\nI should transcribe this clip.\n[End thinking]\n\nActual transcript text.\n\n";
        assert_eq!(parse_lfm3_asr_artifact(artifact), "Actual transcript text.");
    }

    #[test]
    fn missing_marker_returns_trimmed_whole() {
        let artifact = "some unexpected llama output\n";
        assert_eq!(parse_lfm3_asr_artifact(artifact), "some unexpected llama output");
    }

    #[test]
    fn empty_assistant_body_is_empty() {
        // silence / un-decodable audio — the caller treats this as "nothing heard"
        let artifact = "User:\n<__media__>\n\nAssistant:\n\n";
        assert_eq!(parse_lfm3_asr_artifact(artifact), "");
    }

    #[test]
    fn multiline_transcript_is_preserved_with_trimmed_lines() {
        let artifact = "User:\n<__media__>\n\nAssistant:\nFirst line.  \nSecond line.\n\n\n";
        assert_eq!(
            parse_lfm3_asr_artifact(artifact),
            "First line.\nSecond line."
        );
    }

    #[test]
    fn last_marker_wins_over_prompt_echo() {
        // Defensive: even if the banner/echo leaks into the file with an
        // "Assistant:"-looking fragment, the final one is the model's turn.
        let artifact = "User:\nAssistant: fake\n\nAssistant:\nReal answer.\n";
        assert_eq!(parse_lfm3_asr_artifact(artifact), "Real answer.");
    }
}
