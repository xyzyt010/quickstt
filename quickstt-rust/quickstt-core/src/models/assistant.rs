//! Cactus / Needle 3 local AI intent engine (native C FFI via `libloading`).
//!
//! Uses official `Cactus-Compute/needle3` (`needle3.cact`) and Cactus runtime
//! v4.2.2 (`libcactus.dll` / `libcactus.so`). No device-specific hardcoding:
//! detects capabilities dynamically and returns clear unreachable/conversational
//! outcomes for Eve Pocket TTS.

use crate::actions::brightness::{apply_brightness, BrightnessOp};
use crate::actions::media::{open_candidate, open_web_target, play_media, MediaPrefs};
use crate::actions::volume::{apply_volume, VolumeOp};
use crate::actions::{ActionOutcome, MediaCandidate};
use crate::models::fetch;
use anyhow::{Context, Result};
use libloading::Library;
use std::ffi::{CStr, CString};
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
    OpenUrl {
        url: String,
        browser: Option<String>,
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

/// In-process Cactus/Needle handle. Kept only for the worker process itself
/// (and for tests/embedders that do not enable worker-process mode).
struct LoadedNeedle {
    _lib: Library,
    _model_buf: Vec<u8>,
    complete: CactusCompleteFn,
    reset: CactusResetFn,
    needs_reset: bool,
}

// SAFETY: Access is serialized through `Mutex<...>`.
unsafe impl Send for LoadedNeedle {}

/// When true (set by the GUI entry point), Needle runs in a dedicated child
/// process (`QUICKSTT_NEEDLE_WORKER=1`) instead of this process. `libcactus`
/// spawns threads and exports no shutdown/free symbol, so dropping the library
/// in-process left ~60 MB mapped forever. Killing the worker process releases
/// everything the OS gave it (threads, stacks, mappings).
static USE_WORKER_PROCESS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Turn on the killable-child-process backend for Needle 3. Called once by
/// the GUI entry point; unit tests leave it off and use the in-process path.
pub fn enable_worker_process_mode() {
    USE_WORKER_PROCESS.store(true, std::sync::atomic::Ordering::Release);
}

/// True inside the hidden worker process spawned by the GUI.
pub fn is_worker_process_env() -> bool {
    std::env::var_os("QUICKSTT_NEEDLE_WORKER").is_some()
}

/// One resident Needle implementation: in-process (tests) or child process
/// (production, so `unload` can actually reclaim the memory).
enum ResidentNeedle {
    Native(LoadedNeedle),
    Worker(NeedleWorker),
}

struct NeedleWorker {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    stdout: std::io::BufReader<std::process::ChildStdout>,
}

impl NeedleWorker {
    fn spawn() -> Result<Self> {
        use std::process::{Command, Stdio};
        let exe = std::env::current_exe()
            .context("cannot locate the QuickSTT executable for the Needle worker")?;
        let mut cmd = Command::new(&exe);
        cmd.env("QUICKSTT_NEEDLE_WORKER", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        #[cfg(target_os = "linux")]
        unsafe {
            // If the GUI dies abruptly (crash / kill), the kernel kills the
            // worker too instead of stranding ~60 MB of Needle 3 in an orphan.
            use std::os::unix::process::CommandExt;
            extern "C" {
                fn prctl(option: i32, ...) -> i32;
            }
            const PR_SET_PDEATHSIG: i32 = 1;
            const SIGKILL: i32 = 9;
            cmd.pre_exec(|| {
                prctl(PR_SET_PDEATHSIG, SIGKILL);
                Ok(())
            });
        }
        let mut child = cmd
            .spawn()
            .context("failed to start the Needle worker process")?;
        let stdin = child.stdin.take().context("Needle worker stdin unavailable")?;
        let stdout = child.stdout.take().context("Needle worker stdout unavailable")?;
        Ok(Self {
            child,
            stdin,
            stdout: std::io::BufReader::new(stdout),
        })
    }

    fn request(&mut self, req: &serde_json::Value) -> Result<serde_json::Value> {
        use std::io::{BufRead, Write};
        let mut line = req.to_string();
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .context("Needle worker write failed")?;
        let _ = self.stdin.flush();
        let mut resp = String::new();
        let n = self
            .stdout
            .read_line(&mut resp)
            .context("Needle worker read failed")?;
        if n == 0 {
            anyhow::bail!("Needle worker closed stdout");
        }
        serde_json::from_str(resp.trim()).context("Needle worker sent invalid JSON")
    }

    fn expect_ok(resp: serde_json::Value, what: &str) -> Result<()> {
        if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) {
            Ok(())
        } else {
            let err = resp
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown worker error");
            anyhow::bail!("Needle worker {what} failed: {err}")
        }
    }

    fn warm(&mut self) -> Result<()> {
        let resp = self.request(&serde_json::json!({ "cmd": "warm" }))?;
        Self::expect_ok(resp, "load")
    }

    fn complete(&mut self, query: &str) -> Result<String> {
        let resp = self.request(&serde_json::json!({
            "cmd": "complete",
            "query": query,
        }))?;
        if resp.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            let err = resp
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown worker error");
            anyhow::bail!("Needle worker inference failed: {err}");
        }
        Ok(resp
            .get("raw")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string())
    }
}

impl Drop for NeedleWorker {
    fn drop(&mut self) {
        // Killing the process is the whole point: the OS reclaims libcactus's
        // threads, mappings and weights immediately.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct AssistantEngine {
    inner: Mutex<Option<ResidentNeedle>>,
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
      "description": "Search and play music or videos on YouTube or Spotify, or movies/TV on Simplex (the user's own streaming site), in a web browser",
      "parameters": {
        "type": "object",
        "properties": {
          "query": {"type": "string", "description": "Song, artist, or video search query"},
          "platform": {"type": "string", "enum": ["youtube", "spotify", "simplex"], "description": "simplex = the user's own movies/TV site (simplex.yellod.dpdns.org)"},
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
      "name": "open_url",
      "description": "Open a website URL, or navigate the browser to a spoken site/search (e.g. 'open github', 'go to youtube.com')",
      "parameters": {
        "type": "object",
        "properties": {
          "url": {"type": "string", "description": "Full URL or site/search text to open"},
          "browser": {"type": "string", "enum": ["brave", "chrome", "firefox"]}
        },
        "required": ["url"]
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
     for brightness, speaker volume, opening URLs/browser navigation, playing \
     YouTube/Spotify media, option selection, or conversation control.";

fn load_native_needle() -> Result<LoadedNeedle> {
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

    let threads = num_cpus().clamp(4, 8) as i32;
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

    Ok(LoadedNeedle {
        _lib: lib,
        _model_buf: model_buf,
        complete: complete_fn,
        reset: reset_fn,
        needs_reset: false,
    })
}

fn complete_native_needle(needle: &mut LoadedNeedle, trimmed: &str) -> Result<String> {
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
            128,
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
    Ok(raw)
}

fn ensure_native(loaded: &mut Option<LoadedNeedle>) -> Result<()> {
    if loaded.is_none() {
        *loaded = Some(load_native_needle()?);
    }
    Ok(())
}

/// Entry point for the hidden child process (`QUICKSTT_NEEDLE_WORKER=1`).
/// Reads one JSON request per line from stdin and writes one JSON response per
/// line on stdout. Logs must never go to stdout (the GUI parses only this
/// protocol).
pub fn run_worker_stdio() {
    use std::io::{BufRead, BufReader, BufWriter, Write};
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());
    let mut loaded: Option<LoadedNeedle> = None;
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        let cmd = req.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
        let resp = match cmd {
            "shutdown" => {
                let _ = writer.write_all(b"{\"ok\":true}\n");
                let _ = writer.flush();
                break;
            }
            "warm" => match ensure_native(&mut loaded) {
                Ok(()) => serde_json::json!({ "ok": true }),
                Err(e) => serde_json::json!({ "ok": false, "error": format!("{e:#}") }),
            },
            "complete" => {
                let query = req.get("query").and_then(|v| v.as_str()).unwrap_or("");
                let result = ensure_native(&mut loaded).and_then(|_| {
                    let n = loaded.as_mut().expect("ensure_native loaded it");
                    complete_native_needle(n, query)
                });
                match result {
                    Ok(raw) => serde_json::json!({ "ok": true, "raw": raw }),
                    Err(e) => serde_json::json!({ "ok": false, "error": format!("{e:#}") }),
                }
            }
            _ => serde_json::json!({ "ok": false, "error": "unknown command" }),
        };
        let out = format!("{resp}\n");
        if writer.write_all(out.as_bytes()).is_err() || writer.flush().is_err() {
            break;
        }
    }
    // Returning exits the process, so the OS reclaims libcactus's threads and
    // mappings regardless of its missing shutdown export.
    drop(loaded);
}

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

    /// Download `needle3.cact` and extract `libcactus.{dll,so}` from the
    /// official wheel. Byte-accurate progress: the 35 MB model fills 0-80%,
    /// the runtime wheel 82-95%, then "ready".
    pub fn download_assets<F>(mut on_progress: F) -> Result<()>
    where
        F: FnMut(&str, u8),
    {
        let dir = assistant_dir();
        std::fs::create_dir_all(&dir)?;

        // 1. Model weights (35.3 MB).
        let model_dest = dir.join("needle3.cact");
        if find_model().is_none() {
            let label = "Downloading Needle 3 model (35 MB)...";
            on_progress(label, 1);
            fetch::fetch_to_file(NEEDLE3_URL, &model_dest, |received, total| {
                let pct = if total > 0 {
                    ((received as f64 / total as f64) * 80.0).clamp(1.0, 80.0) as u8
                } else {
                    40
                };
                on_progress(label, pct);
            })?;
            info!("Downloaded needle3.cact to {}", model_dest.display());
        }

        // 2. Cactus runtime shared library from the official wheel (~2 MB).
        let lib_dest = dir.join(lib_filename());
        if find_library().is_none() {
            let label = "Downloading Cactus runtime library...";
            on_progress(label, 82);
            let whl_url = cactus_wheel_url()?;
            let whl_tmp = dir.join("cactus_runtime.whl");
            fetch::fetch_to_file(whl_url, &whl_tmp, |received, total| {
                let pct = if total > 0 {
                    (80.0 + (received as f64 / total as f64) * 15.0) as u8
                } else {
                    88
                };
                on_progress(label, pct.min(95));
            })?;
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
        if USE_WORKER_PROCESS.load(std::sync::atomic::Ordering::Acquire) {
            info!("Loading Needle 3 in a killable worker process");
            let mut worker = NeedleWorker::spawn()?;
            worker.warm()?;
            *guard = Some(ResidentNeedle::Worker(worker));
        } else {
            let native = load_native_needle()?;
            *guard = Some(ResidentNeedle::Native(native));
        }
        Ok(())
    }

    /// Release resident Needle 3 weights/library/worker to reclaim RAM. In
    /// worker-process mode this kills the child so the OS frees everything;
    /// in-process mode best-effort drops the handle (the Cactus runtime keeps
    /// its threads, which is why the GUI uses the worker process).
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

        let mut retried = false;
        loop {
            self.ensure_loaded()?;
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| anyhow::anyhow!("Assistant lock poisoned"))?;
            let mut was_worker = false;
            let outcome: std::result::Result<String, (bool, anyhow::Error)> = {
                let needle = guard.as_mut().context("Needle engine missing")?;
                match needle {
                    ResidentNeedle::Native(n) => {
                        complete_native_needle(n, trimmed).map_err(|e| (false, e))
                    }
                    ResidentNeedle::Worker(w) => {
                        was_worker = true;
                        w.complete(trimmed).map_err(|e| (true, e))
                    }
                }
            };
            match outcome {
                Ok(raw) => {
                    if was_worker {
                        info!("Needle 3 complete: {}", &raw[..raw.len().min(220)]);
                    }
                    return Ok(parse_needle_response(trimmed, &raw));
                }
                Err((true, e)) if !retried => {
                    // One automatic restart: the worker may have crashed or
                    // been reaped between turns.
                    warn!("Needle worker failed ({e:#}); restarting worker");
                    *guard = None;
                    drop(guard);
                    retried = true;
                    continue;
                }
                Err((_, e)) => return Err(e),
            }
        }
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
        AssistantAction::OpenUrl { url, browser } => {
            match open_web_target(url, browser.as_deref(), prefs) {
                Ok(outcome) => outcome,
                Err(e) => {
                    warn!("OpenUrl failed: {e}");
                    ActionOutcome::unreachable(
                        "Unable to reach the browser right now.",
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
                } else if low.contains("simplex") || low.contains("simple x") {
                    platform = "simplex".to_string();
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
        "open_url" => {
            let mut url = args
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if url.is_empty() {
                url = original_query.to_string();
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
            AssistantAction::OpenUrl { url, browser }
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

/// Deterministic media-intent parser used when Needle emits no function
/// call. Returns None when the utterance is not clearly a media command.
fn parse_media_command(query: &str) -> Option<AssistantAction> {
    let orig_clean: String = query
        .chars()
        .map(|c| match c {
            ',' | '?' | '!' | '.' | ';' | ':' => ' ',
            _ => c,
        })
        .collect();
    let orig_tokens: Vec<&str> = orig_clean.split_whitespace().collect();
    if orig_tokens.is_empty() {
        return None;
    }
    let low_tokens: Vec<String> = orig_tokens.iter().map(|t| t.to_lowercase()).collect();
    let low = low_tokens.join(" ");
    let has_tok = |w: &str| low_tokens.iter().any(|t| t == w);
    let platform = if low.contains("simplex") || low.contains("simple x") || low.contains("yellod") {
        Some("simplex")
    } else if has_tok("spotify") {
        Some("spotify")
    } else if has_tok("youtube") || has_tok("yt") {
        Some("youtube")
    } else {
        None
    };
    let browser = if has_tok("brave") {
        Some("brave".to_string())
    } else if has_tok("chrome") || has_tok("chromium") {
        Some("chrome".to_string())
    } else if has_tok("firefox") || has_tok("mozilla") {
        Some("firefox".to_string())
    } else {
        None
    };
    let is_platform = |w: &str| matches!(w, "youtube" | "yt" | "spotify" | "simplex" | "yellod");
    let is_browser = |w: &str| matches!(w, "brave" | "chrome" | "chromium" | "firefox" | "mozilla");
    let fillers = [
        "hey", "hello", "hi", "ok", "okay", "please", "quickstt", "assistant",
        "can", "could", "would", "will", "you", "i", "want", "wanna", "like",
        "to", "just", "me", "for", "now", "lets", "let", "s", "go", "ahead",
        "and", "would", "d",
    ];
    let mut idx = 0usize;
    while idx < low_tokens.len() && fillers.contains(&low_tokens[idx].as_str()) {
        idx += 1;
    }
    if idx >= low_tokens.len() {
        return None;
    }
    let verb = low_tokens[idx].as_str();
    let is_play_verb = matches!(verb, "play" | "listen" | "put" | "start");
    if !is_play_verb && verb != "open" {
        return None;
    }
    if verb == "open" && platform.is_none() {
        return None;
    }
    // Consume the verb phrase.
    idx += 1;
    if idx < low_tokens.len() {
        match (verb, low_tokens[idx].as_str()) {
            ("listen", "to") | ("put", "on") | ("start", "playing") | ("play", "me") => {
                idx += 1;
            }
            _ => {}
        }
    }
    // Drop platform/browser phrases ("on brave", "in firefox", "on youtube",
    // bare platform/browser names) from the remaining query.
    let mut kept: Vec<&str> = Vec::new();
    let mut i = idx;
    while i < low_tokens.len() {
        let w = low_tokens[i].as_str();
        let next = low_tokens.get(i + 1).map(|x| x.as_str()).unwrap_or("");
        let next2 = low_tokens.get(i + 2).map(|x| x.as_str()).unwrap_or("");
        if matches!(w, "on" | "in" | "using" | "via" | "with" | "from" | "through")
            && (is_platform(next) || is_browser(next))
        {
            if next2 == "browser" || next2 == "music" {
                i += 3;
            } else {
                i += 2;
            }
            continue;
        }
        if matches!(w, "on" | "in") && next == "the" && (is_platform(next2) || is_browser(next2)) {
            i += 3;
            continue;
        }
        if is_platform(w) || is_browser(w) || (w == "browser" && !kept.is_empty()) {
            i += 1;
            continue;
        }
        kept.push(orig_tokens[i]);
        i += 1;
    }
    while let Some(last) = kept.last() {
        let l = last.to_lowercase();
        if matches!(l.as_str(), "on" | "in" | "for" | "please" | "to" | "the" | "a" | "an") {
            kept.pop();
        } else {
            break;
        }
    }
    let query_text = kept.join(" ").trim().to_string();
    if query_text.is_empty() {
        return None;
    }
    let show_options = contains_any(&low, &["show option", "show choices", "show me option", "options", "choices"]);
    Some(AssistantAction::PlayMedia {
        query: query_text,
        platform: platform.unwrap_or("").to_string(),
        browser,
        show_options,
    })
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

    // Deterministic media playback fallback when the small model emits no
    // function call (the common case for long, polite or multi-clause spoken
    // commands like "Hello, can you please open Hello by Adele on Brave on
    // YouTube?"). Understands play/listen/put on/start playing, and "open X
    // on YouTube/Spotify/Simplex" as playback.
    if let Some(action) = parse_media_command(query) {
        return action;
    }

    // Deterministic browser opening / navigation fallback when the small
    // model emits no function call. Keep the original casing for the target.
    let orig = query.trim();
    let orig_low = orig.to_lowercase();
    for prefix in ["open ", "go to ", "navigate to ", "take me to ", "visit "]
    {
        if orig_low.starts_with(prefix) {
            let target = orig[prefix.len()..].trim();
            if !target.is_empty() {
                let lower = target.to_lowercase();
                let browser = if lower.contains("brave") {
                    Some("brave".to_string())
                } else if lower.contains("chrome") || lower.contains("chromium") {
                    Some("chrome".to_string())
                } else if lower.contains("firefox") || lower.contains("mozilla") {
                    Some("firefox".to_string())
                } else {
                    None
                };
                let mut cleaned = target.to_string();
                if browser.is_some() {
                    for suffix in [" in brave", " in chrome", " in firefox"] {
                        if let Some(stripped) = cleaned.to_lowercase().strip_suffix(suffix) {
                            let n = stripped.len();
                            cleaned = cleaned[..n].trim().to_string();
                            break;
                        }
                    }
                }
                if cleaned == "new tab" {
                    cleaned = "about:blank".to_string();
                }
                return AssistantAction::OpenUrl {
                    url: cleaned,
                    browser,
                };
            }
        }
    }
    if let Some(rest) = orig_low.strip_prefix("search for ") {
        let n = rest.len();
        let q = orig[orig.len() - n..].trim();
        if !q.is_empty() {
            return AssistantAction::OpenUrl {
                url: q.to_string(),
                browser: None,
            };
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

fn extract_cactus_lib_from_wheel(whl_path: &Path, dest: &Path) -> Result<()> {
    let target = lib_filename();
    let n = fetch::extract_from_zip(whl_path, dest, |name, size| {
        name.rsplit('/').next() == Some(target) && size > 4096
    })?;
    if n == 0 {
        anyhow::bail!("{} not found inside cactus wheel", target);
    }
    Ok(())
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

    #[test]
    fn media_command_fallback_parses_polite_and_layered_requests() {
        assert_eq!(
            conversational_fallback("Hello, can you please open Hello by Adele on Brave on YouTube?"),
            AssistantAction::PlayMedia {
                query: "Hello by Adele".into(),
                platform: "youtube".into(),
                browser: Some("brave".into()),
                show_options: false,
            }
        );
        assert_eq!(
            conversational_fallback("play bohemian rhapsody on spotify in firefox"),
            AssistantAction::PlayMedia {
                query: "bohemian rhapsody".into(),
                platform: "spotify".into(),
                browser: Some("firefox".into()),
                show_options: false,
            }
        );
        assert_eq!(
            conversational_fallback("play the next episode of the mandalorian on simplex"),
            AssistantAction::PlayMedia {
                query: "the next episode of the mandalorian".into(),
                platform: "simplex".into(),
                browser: None,
                show_options: false,
            }
        );
    }

    #[test]
    fn open_navigation_fallback_and_tool_parse() {
        match conversational_fallback("open GitHub.com in chrome") {
            AssistantAction::OpenUrl { url, browser } => {
                assert_eq!(url, "GitHub.com");
                assert_eq!(browser.as_deref(), Some("chrome"));
            }
            other => panic!("expected OpenUrl, got {other:?}"),
        }
        let parsed = parse_needle_response(
            "go to example.org",
            r#"{"function_calls":[{"name":"open_url","arguments":{"url":"https://example.org","browser":"brave"}}]}"#,
        );
        assert_eq!(
            parsed,
            AssistantAction::OpenUrl {
                url: "https://example.org".into(),
                browser: Some("brave".into()),
            }
        );
    }
}
