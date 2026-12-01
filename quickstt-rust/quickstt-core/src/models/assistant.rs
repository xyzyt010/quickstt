//! Cactus / Needle 3 local AI intent engine (native C FFI via `libloading`).
//!
//! Uses official `Cactus-Compute/needle3` (`needle3.cact`) and Cactus runtime
//! v4.2.2 (`libcactus.dll` / `libcactus.so`). No device-specific hardcoding:
//! detects capabilities dynamically and returns clear unreachable/conversational
//! outcomes for Eve Pocket TTS.

use crate::actions::brightness::{apply_brightness, BrightnessOp};
use crate::actions::media::{open_candidate, play_media, MediaPrefs};
use crate::actions::volume::{apply_volume, VolumeOp};
use crate::actions::{ActionOutcome, MediaCandidate};
use anyhow::{Context, Result};
use libloading::Library;
use std::ffi::{CStr, CString};
use std::io::{Read, Write};
use std::os::raw::c_char;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use tracing::{info, warn};

const NEEDLE3_URL: &str =
    "https://huggingface.co/Cactus-Compute/needle3/resolve/main/needle3.cact";

fn cactus_wheel_url() -> Result<&'static str> {
    if cfg!(target_os = "windows") && cfg!(target_arch = "x86_64") {
        Ok("https://huggingface.co/Cactus-Compute/cactus/resolve/main/releases/4.2.2/python/cactus_runtime-4.2.2-py3-none-win_amd64.whl")
    } else if cfg!(target_os = "windows") && cfg!(target_arch = "aarch64") {
        Ok("https://huggingface.co/Cactus-Compute/cactus/resolve/main/releases/4.2.2/python/cactus_runtime-4.2.2-py3-none-win_arm64.whl")
    } else if cfg!(target_os = "linux") && cfg!(target_arch = "x86_64") {
        Ok("https://huggingface.co/Cactus-Compute/cactus/resolve/main/releases/4.2.2/python/cactus_runtime-4.2.2-py3-none-manylinux2014_x86_64.whl")
    } else if cfg!(target_os = "linux") && cfg!(target_arch = "aarch64") {
        Ok("https://huggingface.co/Cactus-Compute/cactus/resolve/main/releases/4.2.2/python/cactus_runtime-4.2.2-py3-none-manylinux2014_aarch64.whl")
    } else {
        anyhow::bail!("Unsupported OS/arch for Cactus Needle 3 runtime")
    }
}

/// Directory storing `needle3.cact` and `libcactus.{dll,so}`.
pub fn assistant_dir() -> PathBuf {
    crate::models::catalog::models_root().join("assistant")
}

fn lib_filename() -> &'static str {
    if cfg!(target_os = "windows") {
        "libcactus.dll"
    } else {
        "libcactus.so"
    }
}

/// Parsed intent action produced by Needle 3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssistantAction {
    Brightness(BrightnessOp),
    Volume(VolumeOp),
    PlayMedia {
        query: String,
        platform: String,
        browser: Option<String>,
        show_options: bool,
    },
    SelectOption {
        number: usize,
    },
    Control {
        intent: ControlIntent,
    },
    Speak {
        text: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlIntent {
    Done,
    Cancel,
    Help,
}

// ── C API signatures (Cactus runtime v4.2.2) ──

type CactusLoadFn = unsafe extern "C" fn(*const u8, usize) -> i32;
type CactusInitFn =
    unsafe extern "C" fn(*const c_char, *const c_char, *const c_char) -> i32;
type CactusCompleteFn = unsafe extern "C" fn(
    *const c_char,
    *const f32,
    i32,
    i32,
    *mut c_char,
    i32,
) -> i32;
type CactusResetFn = unsafe extern "C" fn();
type CactusSetThreadsFn = unsafe extern "C" fn(i32);

struct LoadedNeedle {
    _lib: Library,
    _model_buf: Vec<u8>,
    complete: CactusCompleteFn,
    reset: CactusResetFn,
    needs_reset: bool,
}

// SAFETY: Access is serialized through `Mutex<Option<LoadedNeedle>>`.
unsafe impl Send for LoadedNeedle {}

pub struct AssistantEngine {
    inner: Mutex<Option<LoadedNeedle>>,
}

const TOOLS_JSON: &str = r#"[
  {
    "type": "function",
    "function": {
      "name": "set_brightness",
      "description": "Adjust screen brightness (set percentage, increase, or decrease)",
      "parameters": {
        "type": "object",
        "properties": {
          "action": {"type": "string", "enum": ["set", "increase", "decrease"]},
          "level": {"type": "integer", "description": "Target percentage 0-100 for set, or step delta for increase/decrease"}
        },
        "required": ["action"]
      }
    }
  },
  {
    "type": "function",
    "function": {
      "name": "set_volume",
      "description": "Control speaker volume (set percentage, increase, decrease, mute, or unmute)",
      "parameters": {
        "type": "object",
        "properties": {
          "action": {"type": "string", "enum": ["set", "increase", "decrease", "mute", "unmute"]},
          "level": {"type": "integer", "description": "Target percentage 0-100 for set, or step delta for increase/decrease"}
        },
        "required": ["action"]
      }
    }
  },
  {
    "type": "function",
    "function": {
      "name": "play_media",
      "description": "Search and play music or videos on YouTube or Spotify in a web browser",
      "parameters": {
        "type": "object",
        "properties": {
          "query": {"type": "string", "description": "Song, artist, or video search query"},
          "platform": {"type": "string", "enum": ["youtube", "spotify"]},
          "browser": {"type": "string", "enum": ["brave", "chrome", "firefox"]},
          "show_options": {"type": "boolean", "description": "True if the user asked to see options instead of playing immediately"}
        },
        "required": ["query", "platform"]
      }
    }
  },
  {
    "type": "function",
    "function": {
      "name": "select_option",
      "description": "Pick a numbered choice from previously shown media options",
      "parameters": {
        "type": "object",
        "properties": {
          "number": {"type": "integer", "description": "1-based option index"}
        },
        "required": ["number"]
      }
    }
  },
  {
    "type": "function",
    "function": {
      "name": "assistant_control",
      "description": "Handle conversation control like done, cancel, stop, or help",
      "parameters": {
        "type": "object",
        "properties": {
          "intent": {"type": "string", "enum": ["done", "cancel", "help"]}
        },
        "required": ["intent"]
      }
    }
  }
]"#;

const SYSTEM_PROMPT: &str =
    "You are QuickSTT local assistant. Match user voice commands to the right tool \
     for brightness, speaker volume, playing YouTube/Spotify media, option selection, \
     or conversation control.";

impl AssistantEngine {
    pub fn global() -> &'static Self {
        static ENGINE: OnceLock<AssistantEngine> = OnceLock::new();
        ENGINE.get_or_init(|| Self {
            inner: Mutex::new(None),
        })
    }

    /// True if both `libcactus` and `needle3.cact` are discoverable locally.
    pub fn assets_present() -> bool {
        find_library().is_some() && find_model().is_some()
    }

    /// Download `needle3.cact` and extract `libcactus.{dll,so}` from the official wheel.
    pub fn download_assets<F>(mut on_progress: F) -> Result<()>
    where
        F: FnMut(&str, u8),
    {
        let dir = assistant_dir();
        std::fs::create_dir_all(&dir)?;

        // 1. Download needle3.cact if not already present (35.3 MB).
        let model_dest = dir.join("needle3.cact");
        if find_model().is_none() {
            on_progress("Downloading Needle 3 model (35 MB)…", 10);
            download_to_file(NEEDLE3_URL, &model_dest)?;
            info!("Downloaded needle3.cact to {}", model_dest.display());
        }

        // 2. Download & extract libcactus from cactus_runtime wheel (~2 MB).
        let lib_dest = dir.join(lib_filename());
        if find_library().is_none() {
            on_progress("Downloading Cactus runtime library…", 75);
            let whl_url = cactus_wheel_url()?;
            let whl_tmp = dir.join("cactus_runtime.whl.part");
            download_to_file(whl_url, &whl_tmp)?;
            extract_cactus_lib_from_wheel(&whl_tmp, &lib_dest)?;
            let _ = std::fs::remove_file(&whl_tmp);
            info!("Extracted {} to {}", lib_filename(), lib_dest.display());
        }

        on_progress("Needle 3 ready", 100);
        Ok(())
    }

    /// Load Needle 3 into memory if not already resident.
    pub fn ensure_loaded(&self) -> Result<()> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("Assistant lock poisoned"))?;
        if guard.is_some() {
            return Ok(());
        }

        let lib_path = find_library()
            .context("Cactus runtime (libcactus) is not installed yet.")?;
        let model_path = find_model()
            .context("Needle 3 model (needle3.cact) is not installed yet.")?;

        info!(
            "Loading Needle 3 native engine: lib={} model={}",
            lib_path.display(),
            model_path.display()
        );

        let lib = unsafe {
            Library::new(&lib_path)
                .with_context(|| format!("Failed to load {}", lib_path.display()))?
        };

        let load_fn: CactusLoadFn = unsafe {
            *lib.get::<CactusLoadFn>(b"cactus_load\0")
                .context("cactus_load symbol missing")?
        };
        let init_fn: CactusInitFn = unsafe {
            *lib.get::<CactusInitFn>(b"cactus_init\0")
                .context("cactus_init symbol missing")?
        };
        let complete_fn: CactusCompleteFn = unsafe {
            *lib.get::<CactusCompleteFn>(b"cactus_complete\0")
                .context("cactus_complete symbol missing")?
        };
        let reset_fn: CactusResetFn = unsafe {
            *lib.get::<CactusResetFn>(b"cactus_reset\0")
                .context("cactus_reset symbol missing")?
        };
        let set_threads_fn: CactusSetThreadsFn = unsafe {
            *lib.get::<CactusSetThreadsFn>(b"cactus_set_threads\0")
                .context("cactus_set_threads symbol missing")?
        };

        let model_buf = std::fs::read(&model_path)
            .with_context(|| format!("Failed to read {}", model_path.display()))?;

        let t0 = std::time::Instant::now();
        let rc = unsafe { load_fn(model_buf.as_ptr(), model_buf.len()) };
        if rc < 0 {
            anyhow::bail!("cactus_load failed with code {}", rc);
        }

        let threads = (num_cpus() / 2).clamp(2, 8) as i32;
        unsafe { set_threads_fn(threads) };

        let sys = CString::new(SYSTEM_PROMPT)?;
        let tools = CString::new(TOOLS_JSON)?;
        let empty = CString::new("")?;
        let init_rc = unsafe { init_fn(sys.as_ptr(), tools.as_ptr(), empty.as_ptr()) };
        if init_rc < 0 {
            anyhow::bail!("cactus_init failed with code {}", init_rc);
        }

        info!(
            "Needle 3 initialized (prompt_tokens={}, threads={}, {} ms)",
            init_rc,
            threads,
            t0.elapsed().as_millis()
        );

        *guard = Some(LoadedNeedle {
            _lib: lib,
            _model_buf: model_buf,
            complete: complete_fn,
            reset: reset_fn,
            needs_reset: false,
        });
        Ok(())
    }

    /// Release resident Needle 3 weights/library to reclaim RAM.
    pub fn unload(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            if guard.take().is_some() {
                info!("Needle 3 engine unloaded");
            }
        }
    }

    /// Run Needle 3 inference on `query` and parse the structured action.
    pub fn process_command(&self, query: &str) -> Result<AssistantAction> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(AssistantAction::Speak {
                text: "I didn't hear anything.".to_string(),
            });
        }

        self.ensure_loaded()?;
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("Assistant lock poisoned"))?;
        let needle = guard.as_mut().context("Needle engine missing")?;

        if needle.needs_reset {
            unsafe { (needle.reset)() };
        }
        needle.needs_reset = true;

        let input = CString::new(trimmed).context("Invalid command text")?;
        let mut out_buf = vec![0u8; 8192];

        let t0 = std::time::Instant::now();
        let rc = unsafe {
            (needle.complete)(
                input.as_ptr(),
                std::ptr::null(),
                0,
                256,
                out_buf.as_mut_ptr() as *mut c_char,
                out_buf.len() as i32,
            )
        };
        let elapsed = t0.elapsed().as_millis();
        if rc < 0 {
            anyhow::bail!("cactus_complete failed with code {}", rc);
        }

        let raw = unsafe {
            CStr::from_ptr(out_buf.as_ptr() as *const c_char)
                .to_string_lossy()
                .to_string()
        };
        info!(
            "Needle 3 complete ({}ms): {}",
            elapsed,
            &raw[..raw.len().min(220)]
        );

        Ok(parse_needle_response(trimmed, &raw))
    }
}

/// Execute an `AssistantAction` end-to-end against OS controls / browser.
pub fn execute_action(
    action: &AssistantAction,
    prefs: &MediaPrefs,
    default_platform: &str,
    cached_options: &[MediaCandidate],
) -> ActionOutcome {
    match action {
        AssistantAction::Brightness(op) => match apply_brightness(*op) {
            Ok(msg) => ActionOutcome::ok(msg),
            Err(e) => {
                warn!("Brightness action failed: {e}");
                ActionOutcome::unreachable("Display brightness is not reachable on this device.")
            }
        },
        AssistantAction::Volume(op) => match apply_volume(*op) {
            Ok(msg) => ActionOutcome::ok(msg),
            Err(e) => {
                warn!("Volume action failed: {e}");
                ActionOutcome::unreachable("Speaker volume control is not reachable on this device.")
            }
        },
        AssistantAction::PlayMedia {
            query,
            platform,
            browser,
            show_options,
        } => {
            let eff_platform = if platform.trim().is_empty() {
                default_platform
            } else {
                platform.as_str()
            };
            match play_media(query, eff_platform, browser.as_deref(), *show_options, prefs) {
                Ok(outcome) => outcome,
                Err(e) => {
                    warn!("PlayMedia failed: {e}");
                    ActionOutcome::unreachable(
                        "Unable to reach the browser or media service right now.",
                    )
                }
            }
        }
        AssistantAction::SelectOption { number } => {
            if cached_options.is_empty() {
                return ActionOutcome::ok("There are no active options to select from.");
            }
            let idx = number.saturating_sub(1);
            match cached_options.get(idx) {
                Some(cand) => match open_candidate(cand, None, prefs) {
                    Ok(outcome) => outcome,
                    Err(e) => {
                        warn!("Open candidate failed: {e}");
                        ActionOutcome::unreachable("Could not open the selected browser option.")
                    }
                },
                None => ActionOutcome::ok(format!(
                    "Please pick an option between 1 and {}.",
                    cached_options.len().min(5)
                )),
            }
        }
        AssistantAction::Control { intent } => match intent {
            ControlIntent::Done => ActionOutcome::ok("Done."),
            ControlIntent::Cancel => ActionOutcome::ok("Okay, cancelled."),
            ControlIntent::Help => ActionOutcome::ok(
                "You can adjust brightness, change speaker volume, or play music on YouTube or Spotify.",
            ),
        },
        AssistantAction::Speak { text } => ActionOutcome::ok(text.clone()),
    }
}

/// Parse Needle 3 JSON output and apply small-model disambiguation guards.
pub fn parse_needle_response(original_query: &str, json_str: &str) -> AssistantAction {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json_str) else {
        return conversational_fallback(original_query);
    };

    let calls = value.get("function_calls").and_then(|v| v.as_array());
    let Some(calls) = calls else {
        return conversational_fallback(original_query);
    };
    if calls.is_empty() {
        return conversational_fallback(original_query);
    }

    let call = &calls[0];
    let name = call.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let args = call
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));

    let low = original_query.to_lowercase();

    match name {
        "set_brightness" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("set");
            let lvl_opt = args.get("level").and_then(|v| v.as_u64()).map(|v| v as u32);

            // Disambiguate when model says action="set" with no explicit level
            // (e.g., "dim the screen" / "turn brightness up").
            let op = match (act, lvl_opt) {
                ("increase", l) => BrightnessOp::Increase(l.unwrap_or(0)),
                ("decrease", l) => BrightnessOp::Decrease(l.unwrap_or(0)),
                ("set", Some(l)) => BrightnessOp::Set(l.min(100)),
                ("set", None) => {
                    if contains_any(&low, &["down", "dim", "lower", "decrease", "darker", "less"]) {
                        BrightnessOp::Decrease(0)
                    } else if contains_any(&low, &["up", "raise", "increase", "brighter", "more"]) {
                        BrightnessOp::Increase(0)
                    } else if low.contains("max") || low.contains("full") {
                        BrightnessOp::Set(100)
                    } else if low.contains("min") || low.contains("zero") {
                        BrightnessOp::Set(0)
                    } else {
                        BrightnessOp::Increase(0)
                    }
                }
                _ => BrightnessOp::Set(50),
            };
            AssistantAction::Brightness(op)
        }
        "set_volume" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("set");
            let lvl_opt = args.get("level").and_then(|v| v.as_u64()).map(|v| v as u32);

            let op = match (act, lvl_opt) {
                ("mute", _) => VolumeOp::Mute,
                ("unmute", _) => VolumeOp::Unmute,
                ("increase", l) => VolumeOp::Increase(l.unwrap_or(0)),
                ("decrease", l) => VolumeOp::Decrease(l.unwrap_or(0)),
                ("set", Some(l)) => VolumeOp::Set(l.min(100)),
                ("set", None) => {
                    if low.contains("unmute") {
                        VolumeOp::Unmute
                    } else if low.contains("mute") {
                        VolumeOp::Mute
                    } else if contains_any(&low, &["down", "lower", "quieter", "softer", "decrease", "less"]) {
                        VolumeOp::Decrease(0)
                    } else if contains_any(&low, &["up", "raise", "louder", "increase", "more"]) {
                        VolumeOp::Increase(0)
                    } else if low.contains("max") || low.contains("full") {
                        VolumeOp::Set(100)
                    } else {
                        VolumeOp::Increase(0)
                    }
                }
                _ => VolumeOp::Set(50),
            };
            AssistantAction::Volume(op)
        }
        "play_media" => {
            let query = args
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let mut platform = args
                .get("platform")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_lowercase();
            if platform.is_empty() {
                if low.contains("spotify") {
                    platform = "spotify".to_string();
                } else if low.contains("youtube") {
                    platform = "youtube".to_string();
                }
            }
            let browser = args
                .get("browser")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    if low.contains("brave") {
                        Some("brave".to_string())
                    } else if low.contains("chrome") || low.contains("chromium") {
                        Some("chrome".to_string())
                    } else if low.contains("firefox") || low.contains("mozilla") {
                        Some("firefox".to_string())
                    } else {
                        None
                    }
                });
            let show_options = args
                .get("show_options")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
                || contains_any(&low, &["show option", "options", "choices", "list"]);

            AssistantAction::PlayMedia {
                query: if query.is_empty() {
                    original_query.to_string()
                } else {
                    query
                },
                platform,
                browser,
                show_options,
            }
        }
        "select_option" => {
            let n = args
                .get("number")
                .and_then(|v| v.as_u64())
                .unwrap_or(1)
                .max(1) as usize;
            AssistantAction::SelectOption { number: n }
        }
        "assistant_control" => {
            let intent = match args.get("intent").and_then(|v| v.as_str()).unwrap_or("done") {
                "cancel" => ControlIntent::Cancel,
                "help" => ControlIntent::Help,
                _ => ControlIntent::Done,
            };
            AssistantAction::Control { intent }
        }
        _ => conversational_fallback(original_query),
    }
}

fn conversational_fallback(query: &str) -> AssistantAction {
    let low = query.trim().to_lowercase();

    // Ordinal option selection ("play the second option", "option 2", "number two").
    if contains_any(&low, &["option", "choice", "number", "first", "second", "third", "fourth", "fifth"]) {
        if low.contains("first") || low.contains(" 1") || low.ends_with('1') || low.contains("one") {
            return AssistantAction::SelectOption { number: 1 };
        }
        if low.contains("second") || low.contains(" 2") || low.ends_with('2') || low.contains("two") {
            return AssistantAction::SelectOption { number: 2 };
        }
        if low.contains("third") || low.contains(" 3") || low.ends_with('3') || low.contains("three") {
            return AssistantAction::SelectOption { number: 3 };
        }
        if low.contains("fourth") || low.contains(" 4") || low.ends_with('4') || low.contains("four") {
            return AssistantAction::SelectOption { number: 4 };
        }
        if low.contains("fifth") || low.contains(" 5") || low.ends_with('5') || low.contains("five") {
            return AssistantAction::SelectOption { number: 5 };
        }
    }

    if contains_any(&low, &["cancel", "never mind", "nevermind", "abort"]) {
        return AssistantAction::Control {
            intent: ControlIntent::Cancel,
        };
    }
    if contains_any(&low, &["done", "thank", "that's all", "thats all", "all good", "finish"]) {
        return AssistantAction::Control {
            intent: ControlIntent::Done,
        };
    }
    if contains_any(&low, &["help", "what can you do", "commands"]) {
        return AssistantAction::Control {
            intent: ControlIntent::Help,
        };
    }

    AssistantAction::Speak {
        text: "Sorry, I didn't catch a supported command.".to_string(),
    }
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

// ── File discovery & download helpers ────────────────────────────────────────

pub fn find_library() -> Option<PathBuf> {
    let name = lib_filename();
    let mut candidates = vec![
        assistant_dir().join(name),
        crate::models::catalog::models_root()
            .join("runtimes/whistle")
            .join(name),
    ];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(name));
            candidates.push(dir.join("tools/assistant").join(name));
        }
    }
    #[cfg(not(target_os = "windows"))]
    candidates.push(PathBuf::from(format!("/usr/lib/quickstt/tools/assistant/{}", name)));

    let tmp_dev = std::env::temp_dir().join("needle_verify").join(name);
    candidates.push(tmp_dev);

    candidates.into_iter().find(|p| p.exists())
}

pub fn find_model() -> Option<PathBuf> {
    let mut candidates = vec![
        assistant_dir().join("needle3.cact"),
        crate::models::catalog::models_root().join("runtimes/whistle/needle3.cact"),
    ];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("needle3.cact"));
        }
    }
    #[cfg(not(target_os = "windows"))]
    candidates.push(PathBuf::from("/usr/lib/quickstt/models/assistant/needle3.cact"));

    candidates.push(std::env::temp_dir().join("needle_verify/needle3.cact"));

    candidates
        .into_iter()
        .find(|p| p.exists() && std::fs::metadata(p).map(|m| m.len() > 1_000_000).unwrap_or(false))
}

fn download_to_file(url: &str, dest: &Path) -> Result<()> {
    let resp = ureq::get(url)
        .set("User-Agent", "QuickSTT/1.0")
        .timeout(std::time::Duration::from_secs(300))
        .call()
        .with_context(|| format!("GET {} failed", url))?;
    let part = dest.with_extension("part");
    if let Some(parent) = part.parent() {
        std::fs::create_dir_all(parent)?;
    }
    {
        let mut reader = resp.into_reader();
        let mut out = std::fs::File::create(&part)?;
        let mut buf = [0u8; 65536];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
        }
        out.flush()?;
    }
    if dest.exists() {
        let _ = std::fs::remove_file(dest);
    }
    std::fs::rename(&part, dest)?;
    Ok(())
}

fn extract_cactus_lib_from_wheel(whl_path: &Path, dest: &Path) -> Result<()> {
    let f = std::fs::File::open(whl_path)?;
    let mut archive = zip::ZipArchive::new(f)?;
    let target_name = lib_filename();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.name().ends_with(target_name) {
            let mut out = std::fs::File::create(dest)?;
            std::io::copy(&mut entry, &mut out)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(m) = std::fs::metadata(dest) {
                    let mut p = m.permissions();
                    p.set_mode(p.mode() | 0o755);
                    let _ = std::fs::set_permissions(dest, p);
                }
            }
            return Ok(());
        }
    }
    anyhow::bail!("{} not found inside cactus wheel", target_name)
}

fn num_cpus() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_brightness_and_volume_disambiguation() {
        let a1 = parse_needle_response(
            "turn down volume a bit",
            r#"{"function_calls":[{"name":"set_volume","arguments":{"action":"set"}}]}"#,
        );
        assert_eq!(a1, AssistantAction::Volume(VolumeOp::Decrease(0)));

        let a2 = parse_needle_response(
            "set brightness to 75",
            r#"{"function_calls":[{"name":"set_brightness","arguments":{"action":"set","level":75}}]}"#,
        );
        assert_eq!(a2, AssistantAction::Brightness(BrightnessOp::Set(75)));

        let a3 = parse_needle_response(
            "dim the screen",
            r#"{"function_calls":[{"name":"set_brightness","arguments":{"action":"set"}}]}"#,
        );
        assert_eq!(a3, AssistantAction::Brightness(BrightnessOp::Decrease(0)));
    }

    #[test]
    fn parses_media_options_and_conversational_controls() {
        let m = parse_needle_response(
            "search bohemian rhapsody on youtube and show options",
            r#"{"function_calls":[{"name":"play_media","arguments":{"query":"bohemian rhapsody","platform":"youtube"}}]}"#,
        );
        assert_eq!(
            m,
            AssistantAction::PlayMedia {
                query: "bohemian rhapsody".into(),
                platform: "youtube".into(),
                browser: None,
                show_options: true,
            }
        );

        let ord = parse_needle_response("play the second option", r#"{"function_calls":[]}"#);
        assert_eq!(ord, AssistantAction::SelectOption { number: 2 });

        let done = parse_needle_response("okay i am done thank you", r#"{"function_calls":[]}"#);
        assert_eq!(
            done,
            AssistantAction::Control {
                intent: ControlIntent::Done
            }
        );
    }

    #[test]
    fn needle3_live_inference_if_present() {
        if !AssistantEngine::assets_present() {
            return;
        }
        let eng = AssistantEngine::global();
        let a1 = eng.process_command("set brightness to 40 percent").unwrap();
        assert_eq!(a1, AssistantAction::Brightness(BrightnessOp::Set(40)));

        let a2 = eng.process_command("set speaker volume to 70").unwrap();
        assert_eq!(a2, AssistantAction::Volume(VolumeOp::Set(70)));

        let a3 = eng.process_command("play bohemian rhapsody on youtube").unwrap();
        match a3 {
            AssistantAction::PlayMedia { query, platform, .. } => {
                assert!(query.to_lowercase().contains("bohemian rhapsody"));
                assert_eq!(platform, "youtube");
            }
            other => panic!("unexpected action: {:?}", other),
        }

        let a4 = eng
            .process_command("play blinding lights on spotify using chrome")
            .unwrap();
        match a4 {
            AssistantAction::PlayMedia { query, platform, browser, .. } => {
                assert!(query.to_lowercase().contains("blinding lights"));
                assert_eq!(platform, "spotify");
                assert_eq!(browser.as_deref(), Some("chrome"));
            }
            other => panic!("unexpected action: {:?}", other),
        }

        // Verify conversational control outcomes and empty selection handling without UI side-effects.
        let prefs = MediaPrefs::default();
        let done = eng.process_command("done").unwrap();
        let out_done = execute_action(&done, &prefs, "youtube", &[]);
        assert_eq!(out_done.spoken_reply, "Done.");

        let sel_empty = execute_action(&AssistantAction::SelectOption { number: 2 }, &prefs, "youtube", &[]);
        assert!(sel_empty.spoken_reply.contains("no active options"));
    }
}
