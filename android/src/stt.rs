// Android speech-to-text: the engines (Cactus needle, whisper.cpp,
// transcribe.cpp 0.6.0 with Cohere Transcribe 2.0 `cohere_v2` support),
// the model catalog (with Cactus Whistle 16M bundled offline + Cohere
// Transcribe 2.0 Nano 456M and 2B downloadable), real user language & style
// routing, and the on-device RAM onloading / offloading runtime manager.

use std::io::{BufReader, Write};
#[cfg(target_os = "android")]
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The engines that run on the phone.
pub const ENGINES: &[(&str, &str, &str)] = &[
    // id, display name, binary file name
    ("cactus", "Cactus needle", "needle"),
    ("whisper", "Whisper (whisper.cpp)", "whisper-cli"),
    ("transcribe", "transcribe.cpp 0.6.0", "transcribe-cli"),
];

pub fn engine_name(id: &str) -> &'static str {
    ENGINES
        .iter()
        .find(|e| e.0 == id)
        .map(|e| e.1)
        .unwrap_or("unknown engine")
}

pub fn human_size(bytes: u64) -> String {
    const GB: f64 = 1_073_741_824.0;
    const MB: f64 = 1_048_576.0;
    if bytes as f64 >= GB {
        format!("{:.2} GB", bytes as f64 / GB)
    } else if bytes as f64 >= MB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else if bytes > 0 {
        format!("{:.0} kB", bytes as f64 / 1024.0)
    } else {
        "0 MB".to_string()
    }
}

pub fn engine_info(id: &str) -> String {
    match ensure_engine(id) {
        Ok(engine) => {
            let size = std::fs::metadata(&engine.binary).map(|m| m.len()).unwrap_or(0);
            let via = if engine.launcher.is_some() {
                " (via system linker64)"
            } else {
                " (native exec)"
            };
            format!("{} · {}{via}", engine.binary.display(), human_size(size))
        }
        Err(e) => format!("not available ({e})"),
    }
}

pub fn model_info(index: usize) -> String {
    let spec = model(index);
    match model_path(index).and_then(|p| std::fs::metadata(&p).ok()) {
        Some(meta) => format!("{} · {}", meta_path(index), human_size(meta.len())),
        None => format!("{} · not downloaded", spec.file),
    }
}

fn meta_path(index: usize) -> String {
    model_path(index)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "no path".to_string())
}

pub fn transcribe_timed(wav: &Path, index: usize, language: &str, style: &str) -> Result<(String, f32), String> {
    let started = Instant::now();
    let text = transcribe_with_opts(wav, index, language, style)?;
    Ok((text, started.elapsed().as_secs_f32()))
}

fn engine_binary(id: &str) -> &'static str {
    ENGINES
        .iter()
        .find(|e| e.0 == id)
        .map(|e| e.2)
        .unwrap_or("needle")
}

fn engine_entry(id: &str) -> String {
    format!("lib{}.so", engine_binary(id))
}

pub struct Engine {
    pub binary: PathBuf,
    pub launcher: Option<PathBuf>,
}

#[allow(dead_code)]
impl Engine {
    pub fn command(&self) -> Command {
        let mut command = match &self.launcher {
            Some(launcher) => {
                let mut cmd = Command::new(launcher);
                cmd.arg(&self.binary);
                cmd
            }
            None => Command::new(&self.binary),
        };
        if let Some(dir) = work_dir() {
            command.env("TMPDIR", &dir).env("HOME", &dir);
        }
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());
        command
    }
}

/// All 14 languages supported by Cohere Transcribe 2.0 (both 2B and Nano).
pub const COHERE_2_LANGS: &[&str] = &[
    "en", "fr", "de", "it", "es", "pt", "el", "nl", "pl", "zh", "ja", "ko", "vi", "ar",
];

pub const CANARY_LANGS: &[&str] = &["en", "es", "fr", "de"];
pub const SENSEVOICE_LANGS: &[&str] = &["zh", "en", "ja", "ko", "yue"];
pub const EN_ONLY_LANGS: &[&str] = &["en"];
pub const WHISTLE_LANGS: &[&str] = &["en", "es", "fr", "de", "it", "pt", "nl"];
pub const MULTILANG_ALL: &[&str] = &[
    "en", "es", "fr", "de", "it", "pt", "nl", "pl", "el", "vi", "ar", "zh", "ja", "ko", "hi",
];

/// A speech model that runs locally on Android.
pub struct ModelSpec {
    pub name: &'static str,
    pub short_name: &'static str,
    pub engine: &'static str,
    pub file: &'static str,
    pub url: &'static str,
    pub size: &'static str,
    pub size_bytes: u64,
    pub min_bytes: u64,
    pub detail: &'static str,
    pub badge: &'static str,
    pub bundled: bool,
    pub supports_style: bool,
    pub supports_auto_lang: bool,
    pub ram_hint_mb: u32,
    pub languages: &'static [&'static str],
    pub lang_arg: Option<&'static str>,
}

/// The Android model catalog.
///
/// * Index 0 (`DEFAULT_MODEL`): **Cactus Whistle 16M** (`whistle.cact`), bundled
///   directly inside the APK so dictation works offline on first launch.
/// * Index 1: **Cohere Transcribe 2.0 Nano (456M)** (`cohere-transcribe-2.0-nano-Q4_K_M.gguf`),
///   fast edge powerhouse with 14 languages, auto-detect, clean/verbatim modes.
/// * Index 2: **Cohere Transcribe 2.0 (2B)** (`cohere-transcribe-2.0-Q4_K_M.gguf`),
///   flagship accuracy across 14 languages (needs ~3 GB free RAM).
pub const MODELS: &[ModelSpec] = &[
    ModelSpec {
        name: "Cactus Whistle 16M",
        short_name: "Whistle",
        engine: "cactus",
        file: "whistle.cact",
        url: "https://huggingface.co/Cactus-Compute/whistle/resolve/main/whistle.cact",
        size: "16.9 MB",
        size_bytes: 16_900_000,
        min_bytes: 16_000_000,
        detail: "Built-in offline · 7 languages · ARM64 NEON · instant load · Cactus needle",
        badge: "BUILT-IN",
        bundled: true,
        supports_style: false,
        supports_auto_lang: false,
        ram_hint_mb: 120,
        languages: WHISTLE_LANGS,
        lang_arg: Some("en"),
    },
    ModelSpec {
        name: "Cohere Transcribe 2.0 Nano",
        short_name: "Cohere Nano",
        engine: "transcribe",
        file: "cohere-transcribe-2.0-nano-Q4_K_M.gguf",
        url: "https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf/resolve/main/cohere-transcribe-2.0-nano-Q4_K_M.gguf",
        size: "319 MB",
        size_bytes: 334_728_224,
        min_bytes: 330_000_000,
        detail: "456M · 14 languages · auto-detect · Clean/Verbatim · 1.59% WER · recommended",
        badge: "COHERE 2.0",
        bundled: false,
        supports_style: true,
        supports_auto_lang: true,
        ram_hint_mb: 850,
        languages: COHERE_2_LANGS,
        lang_arg: None,
    },
    ModelSpec {
        name: "Cohere Transcribe 2.0 (2B)",
        short_name: "Cohere 2B",
        engine: "transcribe",
        file: "cohere-transcribe-2.0-Q4_K_M.gguf",
        url: "https://huggingface.co/handy-computer/cohere-transcribe-2.0-gguf/resolve/main/cohere-transcribe-2.0-Q4_K_M.gguf",
        size: "1.34 GB",
        size_bytes: 1_404_711_296,
        min_bytes: 1_390_000_000,
        detail: "2B flagship · 14 languages · auto-detect · Clean/Verbatim · 1.38% WER (needs ~3 GB free RAM)",
        badge: "2B FLAGSHIP",
        bundled: false,
        supports_style: true,
        supports_auto_lang: true,
        ram_hint_mb: 2800,
        languages: COHERE_2_LANGS,
        lang_arg: None,
    },
    ModelSpec {
        name: "Whisper Tiny EN",
        short_name: "Whisper EN",
        engine: "whisper",
        file: "ggml-tiny.en-q5_1.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny.en-q5_1.bin",
        size: "32 MB",
        size_bytes: 32_152_673,
        min_bytes: 30_000_000,
        detail: "English · Q5_1 quantized · whisper.cpp",
        badge: "",
        bundled: false,
        supports_style: false,
        supports_auto_lang: false,
        ram_hint_mb: 220,
        languages: EN_ONLY_LANGS,
        lang_arg: Some("en"),
    },
    ModelSpec {
        name: "Moonshine Base EN",
        short_name: "Moonshine",
        engine: "transcribe",
        file: "moonshine-base-Q8_0.gguf",
        url: "https://huggingface.co/handy-computer/moonshine-base-gguf/resolve/main/moonshine-base-Q8_0.gguf",
        size: "74 MB",
        size_bytes: 77_000_000,
        min_bytes: 70_000_000,
        detail: "English · ultra-low-latency encoder-decoder · transcribe.cpp",
        badge: "",
        bundled: false,
        supports_style: false,
        supports_auto_lang: false,
        ram_hint_mb: 320,
        languages: EN_ONLY_LANGS,
        lang_arg: None,
    },
    ModelSpec {
        name: "SenseVoice Small",
        short_name: "SenseVoice",
        engine: "transcribe",
        file: "SenseVoiceSmall-Q4_K_M.gguf",
        url: "https://huggingface.co/handy-computer/SenseVoiceSmall-gguf/resolve/main/SenseVoiceSmall-Q4_K_M.gguf",
        size: "139 MB",
        size_bytes: 145_000_000,
        min_bytes: 130_000_000,
        detail: "5 languages (ZH/EN/JA/KO/YUE) · fast non-autoregressive · transcribe.cpp",
        badge: "",
        bundled: false,
        supports_style: false,
        supports_auto_lang: true,
        ram_hint_mb: 450,
        languages: SENSEVOICE_LANGS,
        lang_arg: None,
    },
    ModelSpec {
        name: "Canary 180M Flash",
        short_name: "Canary",
        engine: "transcribe",
        file: "canary-180m-flash-Q5_K_M.gguf",
        url: "https://huggingface.co/handy-computer/canary-180m-flash-gguf/resolve/main/canary-180m-flash-Q5_K_M.gguf",
        size: "151 MB",
        size_bytes: 158_000_000,
        min_bytes: 145_000_000,
        detail: "4 languages (EN/ES/FR/DE) · punctuation & caps · transcribe.cpp",
        badge: "",
        bundled: false,
        supports_style: false,
        supports_auto_lang: false,
        ram_hint_mb: 480,
        languages: CANARY_LANGS,
        lang_arg: Some("en"),
    },
    ModelSpec {
        name: "Parakeet Unified EN 0.6B",
        short_name: "Parakeet",
        engine: "transcribe",
        file: "parakeet-unified-en-0.6b-Q4_K_M.gguf",
        url: "https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf/resolve/main/parakeet-unified-en-0.6b-Q4_K_M.gguf",
        size: "455 MB",
        size_bytes: 477_000_000,
        min_bytes: 440_000_000,
        detail: "English · FastConformer TDT 0.6B · transcribe.cpp",
        badge: "",
        bundled: false,
        supports_style: false,
        supports_auto_lang: false,
        ram_hint_mb: 1100,
        languages: EN_ONLY_LANGS,
        lang_arg: None,
    },
    ModelSpec {
        name: "Nemotron 3.5 ASR 0.6B",
        short_name: "Nemotron",
        engine: "transcribe",
        file: "nemotron-3.5-asr-streaming-0.6b-Q4_K_M.gguf",
        url: "https://huggingface.co/handy-computer/nemotron-3.5-asr-streaming-0.6b-gguf/resolve/main/nemotron-3.5-asr-streaming-0.6b-Q4_K_M.gguf",
        size: "473 MB",
        size_bytes: 496_000_000,
        min_bytes: 460_000_000,
        detail: "Multilingual · streaming RNNT · transcribe.cpp",
        badge: "",
        bundled: false,
        supports_style: false,
        supports_auto_lang: true,
        ram_hint_mb: 1150,
        languages: MULTILANG_ALL,
        lang_arg: Some("en-US"),
    },
    ModelSpec {
        name: "Qwen3-ASR 0.6B",
        short_name: "Qwen3",
        engine: "transcribe",
        file: "Qwen3-ASR-0.6B-Q4_K_M.gguf",
        url: "https://huggingface.co/handy-computer/Qwen3-ASR-0.6B-gguf/resolve/main/Qwen3-ASR-0.6B-Q4_K_M.gguf",
        size: "562 MB",
        size_bytes: 589_000_000,
        min_bytes: 540_000_000,
        detail: "30 languages · auto-detect · transcribe.cpp",
        badge: "",
        bundled: false,
        supports_style: false,
        supports_auto_lang: true,
        ram_hint_mb: 1300,
        languages: MULTILANG_ALL,
        lang_arg: None,
    },
];

/// Default model is 0 (Cactus Whistle 16M, inbuilt in the APK for offline first run).
pub const DEFAULT_MODEL: usize = 0;

pub fn model(index: usize) -> &'static ModelSpec {
    MODELS.get(index).unwrap_or(&MODELS[DEFAULT_MODEL])
}

/// Resolve the language argument to pass to a given model for a user choice.
/// Returns `None` when the engine should auto-detect or use its default.
pub fn resolve_language_for_model(spec: &ModelSpec, user_lang: &str) -> Option<&'static str> {
    let clean = user_lang.trim().to_lowercase();
    if clean.is_empty() || clean == "auto" {
        if spec.supports_auto_lang {
            return None; // omit -l / send "auto" -> Cohere 2.0 auto-detects!
        }
        return spec.lang_arg;
    }
    if let Some(found) = spec.languages.iter().copied().find(|l| *l == clean) {
        if spec.file.starts_with("nemotron-") && found == "en" {
            return Some("en-US");
        }
        return Some(found);
    }
    if spec.supports_auto_lang {
        None
    } else {
        spec.lang_arg
    }
}

/// Resolve the Cohere 2.0 transcript style (`"clean"` or `"verbatim"`).
pub fn resolve_style_for_model(spec: &ModelSpec, user_style: &str) -> Option<&'static str> {
    if !spec.supports_style {
        return None;
    }
    if user_style.eq_ignore_ascii_case("verbatim") {
        Some("verbatim")
    } else {
        Some("clean")
    }
}

pub fn work_dir() -> Option<PathBuf> {
    let base = crate::platform::files_dir()?;
    let dir = base.join("quickstt");
    let _ = std::fs::create_dir_all(&dir);
    Some(dir)
}

pub fn wav_path(file_name: &str) -> PathBuf {
    if let Some(dir) = work_dir() {
        return dir.join(file_name);
    }
    std::env::temp_dir().join(file_name)
}

pub fn ensure_bundled_models() {
    for (idx, spec) in MODELS.iter().enumerate() {
        if spec.bundled && !model_installed(idx) {
            let _ = crate::platform::extract_bundled_model(spec.file, spec.min_bytes);
        }
    }
}

pub fn ensure_engine(id: &str) -> Result<Engine, String> {
    #[cfg(target_os = "android")]
    {
        let entry = engine_entry(id);
        if let Some(dir) = crate::platform::native_lib_dir() {
            let path = dir.join(&entry);
            if path.exists() {
                return Ok(Engine {
                    binary: path,
                    launcher: None,
                });
            }
        }
        if let Some(path) = crate::platform::stage_from_apk(&entry) {
            let in_native = crate::platform::native_lib_dir()
                .map(|nd| path.starts_with(&nd))
                .unwrap_or(false);
            if in_native {
                return Ok(Engine {
                    binary: path,
                    launcher: None,
                });
            }
            return Ok(Engine {
                binary: path,
                launcher: crate::platform::linker64(),
            });
        }
        Err(format!("the {id} engine is missing from the app"))
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = id;
        Err("the Android engines are only available on Android".into())
    }
}

pub fn model_path(index: usize) -> Option<PathBuf> {
    work_dir().map(|d| d.join("models").join(model(index).file))
}

pub fn model_installed(index: usize) -> bool {
    let spec = model(index);
    if let Some(path) = model_path(index) {
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.len() >= spec.min_bytes {
                return true;
            }
        }
    }
    false
}

pub fn model_disk_bytes(index: usize) -> u64 {
    model_path(index)
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .unwrap_or(0)
}

pub fn uninstall_model(index: usize) -> Result<(), String> {
    if loaded_model_index() == Some(index) {
        let _ = offload_model();
    }
    if let Some(path) = model_path(index) {
        let part = PathBuf::from(format!("{}.part", path.display()));
        let _ = std::fs::remove_file(&part);
        if path.exists() {
            std::fs::remove_file(&path).map_err(|e| format!("could not remove model file: {e}"))?;
            return Ok(());
        }
    }
    Err("model is not installed on disk".into())
}

pub fn save_selected(index: usize) {
    if let Some(dir) = work_dir() {
        let _ = std::fs::write(dir.join("selected_model"), index.to_string());
    }
}

pub fn selected() -> usize {
    let saved = work_dir()
        .and_then(|d| std::fs::read_to_string(d.join("selected_model")).ok())
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|i| *i < MODELS.len());
    if let Some(idx) = saved {
        if model_installed(idx) {
            return idx;
        }
    }
    for i in 0..MODELS.len() {
        if model_installed(i) {
            return i;
        }
    }
    DEFAULT_MODEL
}

// ══════════════════════════════════════════════════════════════════════════════
//  MODEL ONLOADING & OFFLOADING RUNTIME MANAGER
// ══════════════════════════════════════════════════════════════════════════════

struct WorkerHandle {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        let _ = writeln!(self.stdin, "{{\"action\":\"quit\"}}");
        let _ = self.stdin.flush();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct ResidentModel {
    index: usize,
    ram_bytes: u64,
    load_ms: u32,
    last_used: Instant,
    worker: Option<Arc<Mutex<WorkerHandle>>>,
    pinned_weights: Option<Vec<u8>>,
}

static RESIDENT: Mutex<Option<ResidentModel>> = Mutex::new(None);

pub fn loaded_model_index() -> Option<usize> {
    RESIDENT.lock().ok().and_then(|g| g.as_ref().map(|r| r.index))
}

pub fn loaded_model_status() -> Option<(usize, u64, u32, u64)> {
    let guard = RESIDENT.lock().ok()?;
    let res = guard.as_ref()?;
    Some((
        res.index,
        res.ram_bytes,
        res.load_ms,
        res.last_used.elapsed().as_secs(),
    ))
}

pub fn onload_model(index: usize) -> Result<String, String> {
    let spec = model(index);
    if !model_installed(index) {
        if spec.bundled && crate::platform::extract_bundled_model(spec.file, spec.min_bytes) {
            // Extracted bundled model on the fly
        } else {
            return Err(format!("{} is not downloaded yet", spec.name));
        }
    }

    if let Ok(mut guard) = RESIDENT.lock() {
        if let Some(existing) = guard.as_mut() {
            if existing.index == index {
                let alive = existing
                    .worker
                    .as_mut()
                    .map(|w| match w.lock() {
                        Ok(mut w) => matches!(w.child.try_wait(), Ok(None)),
                        Err(_) => false,
                    })
                    .unwrap_or(true);
                if alive {
                    existing.last_used = Instant::now();
                    return Ok(format!(
                        "{} is onloaded in RAM ({} · {} ms)",
                        spec.name,
                        human_size(existing.ram_bytes),
                        existing.load_ms
                    ));
                }
            }
        }
    }

    let _ = offload_model();

    let model_file = model_path(index).ok_or("no model path available")?;
    let disk_bytes = std::fs::metadata(&model_file)
        .map(|m| m.len())
        .unwrap_or(spec.min_bytes);
    let started = Instant::now();

    #[cfg(target_os = "android")]
    {
        let engine = ensure_engine(spec.engine)?;
        if spec.engine == "transcribe" {
            match spawn_transcribe_worker(&engine, &model_file) {
                Ok((worker, load_ms)) => {
                    let elapsed_ms = if load_ms > 0 {
                        load_ms
                    } else {
                        started.elapsed().as_millis() as u32
                    };
                    if let Ok(mut guard) = RESIDENT.lock() {
                        *guard = Some(ResidentModel {
                            index,
                            ram_bytes: disk_bytes,
                            load_ms: elapsed_ms,
                            last_used: Instant::now(),
                            worker: Some(Arc::new(Mutex::new(worker))),
                            pinned_weights: None,
                        });
                    }
                    return Ok(format!(
                        "Onloaded {} into RAM ({} · {} ms)",
                        spec.name,
                        human_size(disk_bytes),
                        elapsed_ms
                    ));
                }
                Err(e) => {
                    crate::platform::log(&format!(
                        "worker preload failed for {}: {e}",
                        spec.name
                    ));
                    return Err(format!(
                        "{} could not be kept in RAM ({e}); one-shot transcription still works",
                        spec.name
                    ));
                }
            }
        }

        // Small models (Cactus Whistle 16M, Whisper Tiny 32M): pin bytes in page cache
        let weights = std::fs::read(&model_file)
            .map_err(|e| format!("could not read {} into RAM: {e}", spec.name))?;
        let ram_bytes = weights.len() as u64;
        let elapsed_ms = started.elapsed().as_millis().max(1) as u32;
        if let Ok(mut guard) = RESIDENT.lock() {
            *guard = Some(ResidentModel {
                index,
                ram_bytes,
                load_ms: elapsed_ms,
                last_used: Instant::now(),
                worker: None,
                pinned_weights: Some(weights),
            });
        }
        Ok(format!(
            "Onloaded {} into RAM ({} · {} ms)",
            spec.name,
            human_size(ram_bytes),
            elapsed_ms
        ))
    }

    #[cfg(not(target_os = "android"))]
    {
        let elapsed_ms = started.elapsed().as_millis().max(1) as u32;
        if let Ok(mut guard) = RESIDENT.lock() {
            *guard = Some(ResidentModel {
                index,
                ram_bytes: disk_bytes,
                load_ms: elapsed_ms,
                last_used: Instant::now(),
                worker: None,
                pinned_weights: None,
            });
        }
        Ok(format!(
            "Onloaded {} into RAM ({})",
            spec.name,
            human_size(disk_bytes)
        ))
    }
}

pub fn offload_model() -> Result<String, String> {
    let mut guard = RESIDENT.lock().map_err(|_| "lock poisoned".to_string())?;
    let Some(mut resident) = guard.take() else {
        return Ok("No model was loaded in RAM".to_string());
    };
    let name = model(resident.index).name;
    let freed = resident.ram_bytes;
    if let Some(worker) = resident.worker.take() {
        if let Ok(mut worker) = worker.try_lock() {
            let _ = writeln!(worker.stdin, "{{\"action\":\"quit\"}}");
            let _ = worker.stdin.flush();
        }
        drop(worker);
    }
    drop(resident.pinned_weights.take());
    Ok(format!(
        "Offloaded {name} — freed {} of RAM",
        human_size(freed)
    ))
}

pub fn check_idle_offload(max_idle_secs: u64) -> Option<String> {
    let should_offload = {
        let guard = RESIDENT.lock().ok()?;
        let res = guard.as_ref()?;
        res.last_used.elapsed() >= Duration::from_secs(max_idle_secs)
    };
    if should_offload {
        offload_model().ok()
    } else {
        None
    }
}

#[cfg(target_os = "android")]
fn read_json_line(reader: &mut BufReader<ChildStdout>) -> Result<String, String> {
    // Skip any stray non-JSON diagnostic lines emitted on stdout before JSON object.
    let mut line = String::new();
    for _ in 0..32 {
        line.clear();
        let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("worker closed pipe".into());
        }
        let trimmed = line.trim();
        if trimmed.starts_with('{') && trimmed.ends_with('}') {
            return Ok(trimmed.to_string());
        }
    }
    Err("worker did not return a JSON response".into())
}

#[cfg(target_os = "android")]
fn spawn_transcribe_worker(engine: &Engine, model_file: &Path) -> Result<(WorkerHandle, u32), String> {
    let args: Vec<std::ffi::OsString> = vec![
        "--worker".into(),
        "-q".into(),
        "--threads".into(),
        "4".into(),
        "--backend".into(),
        "cpu".into(),
    ];
    let mut child = spawn_engine_process(engine, &args, true)?;
    let mut stdin = child.stdin.take().ok_or("worker stdin unavailable")?;
    let stdout = child.stdout.take().ok_or("worker stdout unavailable")?;
    let mut reader = BufReader::new(stdout);

    let escaped_path = model_file.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    writeln!(stdin, "{{\"action\":\"load\",\"model_path\":\"{escaped_path}\",\"n_threads\":4}}")
        .map_err(|e| format!("failed to send load command: {e}"))?;
    stdin
        .flush()
        .map_err(|e| format!("failed to flush load command: {e}"))?;

    let line = read_json_line(&mut reader)
        .map_err(|e| format!("worker did not respond to load: {e}"))?;
    if !line.contains("\"status\":\"ok\"") {
        let _ = child.kill();
        let _ = child.wait();
        let err = json_field(&line, "error").unwrap_or_else(|| line.trim().to_string());
        return Err(err);
    }
    let load_ms = json_number(&line, "load_ms").unwrap_or(0.0) as u32;
    Ok((
        WorkerHandle {
            child,
            stdin,
            stdout: reader,
        },
        load_ms,
    ))
}

#[cfg(target_os = "android")]
fn spawn_engine_process(
    engine: &Engine,
    args: &[std::ffi::OsString],
    piped_stdin: bool,
) -> Result<Child, String> {
    let start = |launcher: Option<&Path>| -> std::io::Result<Child> {
        let mut command = match launcher {
            Some(launcher) => {
                let mut cmd = Command::new(launcher);
                cmd.arg(&engine.binary);
                cmd
            }
            None => Command::new(&engine.binary),
        };
        command.args(args);
        if let Some(dir) = work_dir() {
            command.env("TMPDIR", &dir).env("HOME", &dir);
        }
        if piped_stdin {
            command.stdin(Stdio::piped());
            // The persistent worker never drains its stderr pipe. A full
            // pipe (64 KB) would block the engine mid-transcription, so the
            // worker's diagnostics are discarded: the JSON protocol on
            // stdout carries every error that matters.
            command.stderr(Stdio::null());
        } else {
            command.stderr(Stdio::piped());
        }
        command.stdout(Stdio::piped());
        command.spawn()
    };

    match start(engine.launcher.as_deref()) {
        Ok(child) => Ok(child),
        Err(first) => {
            if engine.launcher.is_none() {
                if let Some(linker) = crate::platform::linker64() {
                    if let Ok(child) = start(Some(&linker)) {
                        return Ok(child);
                    }
                }
            } else if let Ok(child) = start(None) {
                return Ok(child);
            }
            Err(format!("could not start engine {}: {first}", engine.binary.display()))
        }
    }
}

pub fn header_is_model(head: &[u8]) -> bool {
    if head.is_empty() || head[0] == b'<' {
        return false;
    }
    head.starts_with(b"GGUF")
        || head.starts_with(b"ggml")
        || head.starts_with(b"lmgg")
        || head.starts_with(&[0x84, 0x2a, 0xe1, 0x05])
        || !head.iter().take(64).all(|b| b.is_ascii_graphic() || b.is_ascii_whitespace())
}

pub fn validate_downloaded_model(index: usize) -> Result<(), String> {
    let spec = model(index);
    let Some(path) = model_path(index) else {
        return Err("no model path available".into());
    };
    let head = {
        use std::io::Read as _;
        let mut f = std::fs::File::open(&path)
            .map_err(|e| format!("downloaded file cannot be read: {e}"))?;
        let mut buf = [0u8; 64];
        let n = f.read(&mut buf).unwrap_or(0);
        buf[..n].to_vec()
    };
    if !header_is_model(&head) || !model_installed(index) {
        let _ = std::fs::remove_file(&path);
        return Err(format!(
            "{} download did not deliver a model file (bad header or too small) — removed",
            spec.name
        ));
    }
    Ok(())
}

#[cfg(target_os = "android")]
pub fn download_model<F: FnMut(u64, u64) + 'static>(
    index: usize,
    mut progress: F,
) -> Result<(), String> {
    let spec = model(index);
    if spec.bundled && crate::platform::extract_bundled_model(spec.file, spec.min_bytes) {
        progress(spec.size_bytes, spec.size_bytes);
        return Ok(());
    }
    let path = model_path(index).ok_or("no writable app directory")?;
    crate::platform::download_file_with_progress(spec.url, &path, spec.min_bytes, progress)?;
    validate_downloaded_model(index)
}

#[cfg(not(target_os = "android"))]
pub fn download_model<F: FnMut(u64, u64)>(_index: usize, _progress: F) -> Result<(), String> {
    Err("model downloads are only available on Android".into())
}

/// Backward-compatible wrapper (uses English / clean defaults).
#[allow(dead_code)]
pub fn transcribe(wav: &Path, index: usize) -> Result<String, String> {
    transcribe_with_opts(wav, index, "en", "clean")
}

/// Transcribe a 16 kHz mono WAV using the user's selected language & style.
pub fn transcribe_with_opts(
    wav: &Path,
    index: usize,
    language: &str,
    style: &str,
) -> Result<String, String> {
    let spec = model(index);
    if !model_installed(index) {
        if spec.bundled && crate::platform::extract_bundled_model(spec.file, spec.min_bytes) {
            // Extracted bundled model
        } else {
            return Err(format!("{} is not downloaded yet", spec.name));
        }
    }

    let resolved_lang = resolve_language_for_model(spec, language);
    let resolved_style = resolve_style_for_model(spec, style);

    #[cfg(target_os = "android")]
    if spec.engine == "transcribe" {
        if loaded_model_index() != Some(index) {
            let _ = onload_model(index);
        }
        let worker = {
            let mut guard = RESIDENT.lock().ok();
            if let Some(Some(res)) = guard.as_deref_mut() {
                if res.index == index {
                    res.last_used = Instant::now();
                    res.worker.as_ref().cloned()
                } else {
                    None
                }
            } else {
                None
            }
        };
        let worker_attempt = worker.and_then(|worker| {
            worker
                .lock()
                .ok()
                .map(|mut worker| transcribe_via_worker(&mut *worker, wav, resolved_lang, resolved_style))
        });
        match worker_attempt {
            Some(Ok(text)) => return Ok(text),
            Some(Err(e)) => {
                // The worker died or fell out of sync: drop it so this call
                // (and the next ones) use the one-shot engine cleanly. The
                // resident model entry stays so the UI still shows it loaded.
                crate::platform::log(&format!(
                    "worker transcription failed ({e}); retrying with a one-shot engine run"
                ));
                if let Ok(mut guard) = RESIDENT.lock() {
                    if let Some(res) = guard.as_mut() {
                        if res.index == index {
                            res.worker = None;
                        }
                    }
                }
            }
            None => {}
        }
    }

    if loaded_model_index() != Some(index) {
        let _ = onload_model(index);
    } else if let Ok(mut guard) = RESIDENT.lock() {
        if let Some(res) = guard.as_mut() {
            res.last_used = Instant::now();
        }
    }

    let engine = ensure_engine(spec.engine)?;
    let model_file = model_path(index).ok_or("no model downloaded")?;

    let mut args: Vec<std::ffi::OsString> = Vec::new();
    match spec.engine {
        "cactus" => {
            args.push("--model".into());
            args.push(model_file.into_os_string());
            args.push("--audio".into());
            args.push(wav.as_os_str().to_owned());
            if let Some(lang) = resolved_lang {
                args.push("--audio-language".into());
                args.push(lang.into());
            }
            args.push("--threads".into());
            args.push("4".into());
        }
        "transcribe" => {
            args.push("-m".into());
            args.push(model_file.into_os_string());
            if let Some(lang) = resolved_lang {
                args.push("--language".into());
                args.push(lang.into());
            }
            if let Some(st) = resolved_style {
                args.push("--style".into());
                args.push(st.into());
            }
            args.push("--threads".into());
            args.push("4".into());
            args.push("--backend".into());
            args.push("cpu".into());
            args.push("--timestamps".into());
            args.push("none".into());
            args.push("-q".into());
            args.push(wav.as_os_str().to_owned());
        }
        _ => {
            args.push("-m".into());
            args.push(model_file.into_os_string());
            args.push("-f".into());
            args.push(wav.as_os_str().to_owned());
            args.push("-l".into());
            args.push(resolved_lang.unwrap_or("en").into());
            args.push("--no-timestamps".into());
            args.push("--suppress-nst".into());
            args.push("-nth".into());
            args.push("0.85".into());
            args.push("-t".into());
            args.push("4".into());
        }
    }

    #[cfg(target_os = "android")]
    let mut child = spawn_engine_process(&engine, &args, false)?;

    #[cfg(not(target_os = "android"))]
    let mut child = engine
        .command()
        .args(&args)
        .spawn()
        .map_err(|e| format!("could not run the engine: {e}"))?;

    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        let mut buf = String::new();
        if let Some(mut s) = stdout.take() {
            use std::io::Read as _;
            let _ = s.read_to_string(&mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = String::new();
        if let Some(mut s) = stderr.take() {
            use std::io::Read as _;
            let _ = s.read_to_string(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + Duration::from_secs(120);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            Err(e) => return Err(format!("the engine could not be waited for: {e}")),
        }
    };
    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();

    let Some(status) = status else {
        return Err("the engine timed out after 120s".into());
    };
    if !status.success() {
        let err = stderr.trim();
        return Err(if err.is_empty() {
            format!("the engine exited with {status}")
        } else {
            format!("the engine failed: {err}")
        });
    }
    if spec.engine == "cactus" {
        for line in stdout.lines().rev() {
            let line = line.trim();
            if line.starts_with('{') && line.contains("\"text\"") {
                if let Some(text) = json_text(line) {
                    return Ok(clean_transcript(&text));
                }
            }
        }
        return Ok(clean_transcript(&stdout));
    }
    if spec.engine == "transcribe" {
        return Ok(clean_transcript_output(&stdout));
    }
    Ok(clean_transcript(&stdout))
}

#[cfg(target_os = "android")]
fn transcribe_via_worker(
    worker: &mut WorkerHandle,
    wav: &Path,
    lang: Option<&str>,
    style: Option<&str>,
) -> Result<String, String> {
    let wav_str = wav.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let lang_str = lang.unwrap_or("auto");
    let style_part = match style {
        Some(s) => format!(",\"style\":\"{s}\""),
        None => String::new(),
    };
    writeln!(
        worker.stdin,
        "{{\"action\":\"transcribe\",\"audio_path\":\"{wav_str}\",\"language\":\"{lang_str}\"{style_part}}}"
    )
    .map_err(|e| e.to_string())?;
    worker.stdin.flush().map_err(|e| e.to_string())?;

    let line = read_json_line(&mut worker.stdout)?;
    if !line.contains("\"status\":\"ok\"") {
        let err = json_field(&line, "error").unwrap_or_else(|| line.trim().to_string());
        return Err(err);
    }
    let raw = json_text(&line).unwrap_or_default();
    Ok(clean_transcript_output(&raw))
}

pub fn clean_transcript_output(raw: &str) -> String {
    let mut explicit_text: Vec<String> = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        let low = trimmed.to_lowercase();
        if low.starts_with("text:") {
            let val = trimmed[5..].trim();
            if !val.is_empty() && !val.eq_ignore_ascii_case("(empty)") {
                explicit_text.push(val.to_string());
            }
        }
    }
    let joined = if !explicit_text.is_empty() {
        explicit_text.join(" ")
    } else {
        let mut lines: Vec<String> = Vec::new();
        for line in raw.lines() {
            let line = line.trim();
            if line.is_empty() || line.eq_ignore_ascii_case("(empty)") {
                continue;
            }
            let low = line.to_lowercase();
            if low.starts_with("audio:")
                || low.starts_with("text:")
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
                || low.starts_with("detected-language:")
                || low.starts_with("segments:")
                || low.starts_with("words:")
                || low.starts_with("tokens:")
                || low.starts_with("realtime:")
                || low.starts_with("load:")
                || low.starts_with("mel:")
                || low.starts_with("encode:")
                || low.starts_with("decode:")
                || low.starts_with("note:")
                || low.starts_with("cohere_v2:")
                || low.starts_with("cohere_v2@")
                || low.starts_with("[info]")
                || low.starts_with("[warn]")
                || low.starts_with("[error]")
                || low.starts_with("[debug]")
                || (low.starts_with('[') && low.contains("->"))
                || low.starts_with('{')
            {
                continue;
            }
            lines.push(line.to_string());
        }
        lines.join(" ")
    };

    let cleaned = joined
        .replace("<unk>", "")
        .replace("<pad>", "")
        .replace("<s>", "")
        .replace("</s>", "")
        .replace("<|endoftext|>", "")
        .replace("<lang-en-US>", "")
        .replace("<en-US>", "");
    clean_transcript(&cleaned)
}

#[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
fn json_field(line: &str, field: &str) -> Option<String> {
    let key = format!("\"{field}\"");
    let start = line.find(&key)? + key.len();
    let rest = &line[start..];
    let colon = rest.find(':')? + 1;
    let rest = rest[colon..].trim_start();
    if !rest.starts_with('"') {
        return None;
    }
    let mut out = String::new();
    let mut chars = rest[1..].chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('u') => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if let Ok(code) = u32::from_str_radix(&hex, 16) {
                        if let Some(c) = char::from_u32(code) {
                            out.push(c);
                        }
                    }
                }
                Some(other) => out.push(other),
                None => break,
            },
            _ => out.push(c),
        }
    }
    None
}

#[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
fn json_text(line: &str) -> Option<String> {
    json_field(line, "text")
}

#[cfg(target_os = "android")]
fn json_number(line: &str, field: &str) -> Option<f64> {
    let key = format!("\"{field}\"");
    let start = line.find(&key)? + key.len();
    let rest = &line[start..];
    let colon = rest.find(':')? + 1;
    let rest = rest[colon..].trim_start();
    let num_str: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
        .collect();
    num_str.parse().ok()
}

fn clean_transcript(raw: &str) -> String {
    raw.lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.eq_ignore_ascii_case("(empty)"))
        .filter(|l| {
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
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_drops_the_noise_markers() {
        let raw = "\n[BLANK_AUDIO]\n  hello there  \n(inaudible)\nhow are you\n";
        assert_eq!(clean_transcript(raw), "hello there how are you");
    }

    #[test]
    fn transcribe_cli_output_extracts_only_text() {
        let sample = "audio: test.wav\n  samples: 32000\ncohere_v2: using cpu backend (strict)\nmodel: m.gguf -> ok\nrun: ok\ntext: Hello world.\ndetected-language: en\nsegments: 1\n  [   0.00 ->    2.00] Hello world.\n  realtime: 15x\n";
        assert_eq!(clean_transcript_output(sample), "Hello world.");
        let empty = "run: ok\ntext: (empty)\n";
        assert_eq!(clean_transcript_output(empty), "");
    }

    #[test]
    fn cohere_2_language_and_style_resolution() {
        let nano = MODELS
            .iter()
            .find(|m| m.file == "cohere-transcribe-2.0-nano-Q4_K_M.gguf")
            .expect("Cohere 2.0 Nano must be in catalog");
        let full = MODELS
            .iter()
            .find(|m| m.file == "cohere-transcribe-2.0-Q4_K_M.gguf")
            .expect("Cohere 2.0 2B must be in catalog");
        assert!(nano.supports_style && full.supports_style);
        assert!(nano.supports_auto_lang && full.supports_auto_lang);
        assert_eq!(resolve_language_for_model(nano, "auto"), None);
        assert_eq!(resolve_language_for_model(nano, "es"), Some("es"));
        assert_eq!(resolve_language_for_model(full, "ar"), Some("ar"));
        assert_eq!(resolve_language_for_model(nano, "hi"), None);
        assert_eq!(resolve_style_for_model(nano, "verbatim"), Some("verbatim"));
        assert_eq!(resolve_style_for_model(full, "clean"), Some("clean"));
        // Whistle is English-focused (no style flag)
        assert_eq!(resolve_style_for_model(&MODELS[0], "clean"), None);
    }

    #[test]
    fn downloaded_header_rejects_html_error_pages() {
        assert!(!header_is_model(b"<html>404</html>"));
        assert!(!header_is_model(b""));
        assert!(header_is_model(b"GGUF...."));
        assert!(header_is_model(b"ggml...."));
        assert!(header_is_model(&[0x84, 0x2a, 0xe1, 0x05, 1, 2]));
    }

    #[test]
    fn json_text_is_extracted() {
        assert_eq!(
            json_text("{\"text\": \"hello there\"}"),
            Some("hello there".to_string())
        );
        assert_eq!(
            json_text("{\"text\":\"line\\nbreak\"}"),
            Some("line\nbreak".to_string())
        );
        assert_eq!(json_text("{\"other\": 1}"), None);
    }

    #[test]
    fn model_catalog_is_real_and_needle_is_default_inbuilt() {
        assert!(!MODELS.is_empty());
        assert_eq!(MODELS[DEFAULT_MODEL].engine, "cactus");
        assert_eq!(MODELS[DEFAULT_MODEL].file, "whistle.cact");
        assert!(MODELS[DEFAULT_MODEL].bundled);
        assert!(MODELS.iter().any(|m| m.file == "cohere-transcribe-2.0-nano-Q4_K_M.gguf"));
        assert!(MODELS.iter().any(|m| m.file == "cohere-transcribe-2.0-Q4_K_M.gguf"));

        let mut files: Vec<&str> = Vec::new();
        for spec in MODELS {
            assert!(
                spec.file.ends_with(".bin")
                    || spec.file.ends_with(".cact")
                    || spec.file.ends_with(".gguf"),
                "{} is not a model file",
                spec.name
            );
            assert!(
                spec.url.ends_with(spec.file),
                "{} is downloaded from a different file",
                spec.name
            );
            assert!(spec.min_bytes > 0, "{} has no size check", spec.name);
            assert!(spec.size_bytes >= spec.min_bytes, "{} size_bytes < min_bytes", spec.name);
            assert!(!spec.size.is_empty(), "{} has no size label", spec.name);
            assert!(!spec.short_name.is_empty(), "{} has no short_name", spec.name);
            assert!(
                ENGINES.iter().any(|e| e.0 == spec.engine),
                "{} has no engine",
                spec.name
            );
            assert!(!files.contains(&spec.file), "{} is listed twice", spec.name);
            files.push(spec.file);
        }
        assert!(MODELS.get(DEFAULT_MODEL).is_some());
        assert_eq!(model(999).file, MODELS[DEFAULT_MODEL].file);
    }

    #[test]
    #[ignore = "needs the network"]
    fn every_model_url_is_downloadable() {
        for spec in MODELS {
            let response = ureq::get(spec.url)
                .call()
                .unwrap_or_else(|e| panic!("{}: {e}", spec.name));
            assert_eq!(response.status(), 200, "{} is not reachable", spec.name);
            let total: u64 = response
                .header("Content-Length")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            assert!(
                total > spec.min_bytes,
                "{} is smaller than expected ({total} bytes)",
                spec.name
            );
            let mut reader = response.into_reader();
            let mut head = [0u8; 4];
            let n = std::io::Read::read(&mut reader, &mut head).unwrap_or(0);
            assert!(n > 0, "{} delivered no data", spec.name);
            let magic = &head[..n];
            let known = magic == b"ggml"
                || magic == b"lmgg"
                || magic == b"GGUF"
                || magic == b"\x84\x2a\xe1\x05";
            assert!(
                known,
                "{} does not start with a model header ({:?})",
                spec.name,
                String::from_utf8_lossy(magic)
            );
        }
    }

    #[test]
    fn the_shipped_engines_know_our_options() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("prebuilt");
        let cases: &[(&str, &[&str])] = &[
            (
                "whisper-cli-arm64-v8a",
                &[
                    "--model",
                    "--file",
                    "--language",
                    "--no-timestamps",
                    "--suppress-nst",
                    "--no-speech-thold",
                    "--threads",
                ],
            ),
            (
                "needle-arm64-v8a",
                &["--model", "--audio", "--audio-", "language", "--threads"],
            ),
            (
                "transcribe-cli-arm64-v8a",
                &[
                    "--model",
                    "--language",
                    "--style",
                    "--threads",
                    "--backend",
                    "--timestamps",
                    "cohere_v2",
                ],
            ),
        ];
        for (file, options) in cases {
            let path = dir.join(file);
            let bytes = std::fs::read(&path)
                .unwrap_or_else(|e| panic!("{} cannot be read: {e}", path.display()));
            for option in *options {
                let needle = option.as_bytes();
                let found = bytes.windows(needle.len()).any(|w| w == needle);
                assert!(
                    found,
                    "{} does not know the option/marker {option} — the transcription would fail",
                    file
                );
            }
        }

        let worker = std::fs::read(dir.join("transcribe-cli-arm64-v8a"))
            .expect("transcribe-cli cannot be read");
        for marker in ["missing model_path", "unknown action", "supports_style"] {
            assert!(
                worker.windows(marker.len()).any(|w| w == marker.as_bytes()),
                "transcribe-cli-arm64-v8a missing worker marker {marker}"
            );
        }
    }

    #[test]
    fn the_shipped_engines_are_android_binaries() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("prebuilt");
        for file in ["whisper-cli-arm64-v8a", "needle-arm64-v8a", "transcribe-cli-arm64-v8a"] {
            let path = dir.join(file);
            let bytes = std::fs::read(&path)
                .unwrap_or_else(|e| panic!("{} cannot be read: {e}", path.display()));
            assert_eq!(&bytes[0..4], b"\x7fELF", "{} is not an ELF file", file);
            assert_eq!(bytes[4], 2, "{} is not 64-bit", file);
            assert_eq!(bytes[18], 0xB7, "{} is not an ARM64 program", file);
            let text = String::from_utf8_lossy(&bytes);
            assert!(
                text.contains("/system/bin/linker64"),
                "{} does not use the Android linker",
                file
            );
        }
    }
}
