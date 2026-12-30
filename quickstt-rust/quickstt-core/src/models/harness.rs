//! External agent harnesses (OpenCode / Pi / Codex / Claude Code / Gemini /
//! Gemini Antigravity / OpenBot / custom CLI) driven from QuickSTT's
//! voice-command and Agent-chat paths instead of the built-in Needle 3
//! assistant. The harness is the USER's own installed agent (own auth, config
//! and models) — QuickSTT only detects it, spawns it (or talks to it over its
//! local HTTP API), streams its progress/tool activity for the chat UI, and
//! speaks/pastes the result. Nothing is bundled or redistributed.
//!
//! Routing: `orchestration::run_assistant_query_worker` tries the configured
//! harness before Needle 3; any pre-flight failure (not configured / not
//! found) falls back to Needle untouched. The dictation cleanup path (`llm.rs`)
//! is deliberately unaffected.

use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};
use tracing::warn;

#[derive(Debug, Clone)]
pub struct HarnessConfig {
    /// "needle" | "opencode" | "pi" | "codex" | "claude" | "gemini" |
    /// "antigravity" | "openbot" | "custom"
    pub kind: String,
    pub binary: String,
    pub workdir: String,
    pub args: String,
    pub model: String,
    pub agent: String,
    pub timeout_secs: u32,
    pub auto_approve: bool,
}

impl HarnessConfig {
    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_secs.clamp(10, 1800) as u64)
    }
    pub fn extra_args(&self) -> Vec<String> {
        split_args(&self.args)
    }
}

/// Per-turn token / cost usage reported by a harness stream.
#[derive(Debug, Clone, Default)]
pub struct HarnessUsage {
    pub input: u64,
    pub output: u64,
    pub reasoning: u64,
    pub cache_read: u64,
    pub cost_usd: Option<f64>,
}

impl HarnessUsage {
    pub fn add(&mut self, other: &HarnessUsage) {
        self.input += other.input;
        self.output += other.output;
        self.reasoning += other.reasoning;
        self.cache_read += other.cache_read;
        self.cost_usd = match (self.cost_usd, other.cost_usd) {
            (Some(a), Some(b)) => Some(a + b),
            (a, b) => a.or(b),
        };
    }
    pub fn total(&self) -> u64 {
        self.input.saturating_add(self.output)
    }
}

/// Streaming progress events emitted while a harness turn runs. The
/// orchestration layer maps these to the Agent-chat activity timeline and the
/// token counters.
#[derive(Debug, Clone)]
pub enum HarnessEvent {
    Session(String),
    Status(String),
    Thinking(String),
    ToolStart { id: String, name: String, detail: String },
    ToolEnd { id: String, name: String, detail: String, error: bool },
    Text(String),
    Usage(HarnessUsage),
    Error(String),
}

/// Options for a chat or voice-command turn.
#[derive(Debug, Clone, Default)]
pub struct HarnessRunOpts {
    /// Interactive Agent chat (full answer + memory + vision guidance) versus
    /// the short spoken voice-command path.
    pub chat_mode: bool,
    pub memory: String,
    pub transcript: String,
    pub session_id: String,
    /// Path to the running QuickSTT executable used for `--cu` desktop helper
    /// commands in the vision/computer-use guidance.
    pub cu_exe: String,
}

#[derive(Debug, Clone, Default)]
pub struct HarnessOutcome {
    pub text: String,
    pub session_id: Option<String>,
    pub usage: HarnessUsage,
}

/// Dropdown labels (index 0 = built-in Needle). Stable order — the UI
/// persists the selected index's id, not the label.
pub fn kind_labels() -> Vec<String> {
    vec![
        "Needle 3 (built-in)".into(),
        "OpenCode".into(),
        "Pi agent".into(),
        "Codex".into(),
        "Claude Code".into(),
        "Gemini".into(),
        "Gemini Antigravity".into(),
        "OpenBot".into(),
        "Custom command".into(),
    ]
}

pub fn kind_id_for_label(label: &str) -> &'static str {
    match label {
        "OpenCode" => "opencode",
        "Pi agent" => "pi",
        "Codex" => "codex",
        "Claude Code" => "claude",
        "Gemini" => "gemini",
        "Gemini Antigravity" => "antigravity",
        "OpenBot" => "openbot",
        "Custom command" => "custom",
        _ => "needle",
    }
}

pub fn kind_label_for_id(kind: &str) -> &'static str {
    match kind {
        "opencode" => "OpenCode",
        "pi" => "Pi agent",
        "codex" => "Codex",
        "claude" => "Claude Code",
        "gemini" => "Gemini",
        "antigravity" => "Gemini Antigravity",
        "openbot" => "OpenBot",
        "custom" => "Custom command",
        _ => "Needle 3",
    }
}

pub fn default_binary_for(kind: &str) -> &'static str {
    match kind {
        "opencode" => "opencode",
        "pi" => "pi",
        "codex" => "codex",
        "claude" => "claude",
        "gemini" => "gemini",
        "antigravity" => "agy",
        _ => "",
    }
}

fn split_args(s: &str) -> Vec<String> {
    s.split_whitespace().map(|a| a.to_string()).collect()
}

/// Cheap pre-flight: kind known, workdir valid where required, OpenBot's
/// local-scripts files present. Binary *detection* is `available()`.
pub fn configured(cfg: &HarnessConfig) -> bool {
    match cfg.kind.as_str() {
        "opencode" | "pi" | "codex" | "claude" | "gemini" | "antigravity" => true,
        "custom" => !cfg.binary.trim().is_empty(),
        "openbot" => automation_files().is_some(),
        _ => false,
    }
}

fn valid_workdir(w: &str) -> bool {
    let w = w.trim();
    !w.is_empty() && Path::new(w).is_dir()
}

/// Home directory as a string (the default harness workdir).
pub fn home_dir_string() -> String {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|v| v.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".to_string())
}

/// Workdir actually used for a turn: the configured directory when it
/// exists, otherwise the user's home directory — so a harness works out
/// of the box with no directory picked (the UI pre-fills this default
/// and it stays editable).
pub fn effective_workdir(cfg: &HarnessConfig) -> PathBuf {
    let w = cfg.workdir.trim();
    if valid_workdir(w) {
        return PathBuf::from(w);
    }
    let home = PathBuf::from(home_dir_string());
    if home.is_dir() {
        home
    } else {
        PathBuf::from(".")
    }
}

/// Full detection: resolves the binary (explicit path → PATH → common
/// install dirs), probes `--version`, and for OpenBot verifies the local
/// scripts API files are readable. Err carries a user-facing reason.
pub fn available(cfg: &HarnessConfig) -> std::result::Result<PathBuf, String> {
    if cfg.kind == "openbot" {
        return match automation_files() {
            Some(_) => Ok(PathBuf::from("openbot")),
            None => Err("OpenBot local scripts not enabled (OpenBot → Settings → Local scripts, per agent)".into()),
        };
    }
    let bin = resolve_binary(cfg).ok_or_else(|| {
        format!(
            "{} not found — install it and make sure it is on PATH",
            default_binary_for(&cfg.kind)
        )
    })?;
    if probe_version(&bin) {
        Ok(bin)
    } else {
        Err(format!("{} found but `--version` failed", bin.display()))
    }
}

fn resolve_binary(cfg: &HarnessConfig) -> Option<PathBuf> {
    let explicit = cfg.binary.trim();
    if !explicit.is_empty() {
        let p = PathBuf::from(explicit);
        if p.exists() {
            return Some(p);
        }
        if explicit.contains(['/', '\\']) {
            return None;
        }
    }
    let name = if explicit.is_empty() {
        default_binary_for(&cfg.kind)
    } else {
        explicit
    };
    if name.is_empty() {
        return None;
    }
    let mut names = vec![name.to_string()];
    if name == "agy" {
        names.push("antigravity".to_string());
    }
    for dir in path_dirs() {
        for n in &names {
            if let Some(p) = candidate_in(&dir, n) {
                return Some(p);
            }
        }
    }
    for dir in common_install_dirs() {
        for n in &names {
            if let Some(p) = candidate_in(&dir, n) {
                return Some(p);
            }
        }
    }
    None
}

fn candidate_in(dir: &Path, name: &str) -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let exts = [".exe", ".cmd", ".bat", ".ps1", ""];
    #[cfg(not(target_os = "windows"))]
    let exts = [""];
    for ext in exts {
        let p = dir.join(format!("{name}{ext}"));
        if p.exists() {
            return Some(p);
        }
    }
    None
}

fn path_dirs() -> Vec<PathBuf> {
    match std::env::var_os("PATH") {
        Some(val) => std::env::split_paths(&val).collect(),
        None => Vec::new(),
    }
}

fn common_install_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        let home = PathBuf::from(home);
        out.push(home.join(".opencode").join("bin"));
        out.push(home.join(".bun").join("bin"));
        out.push(home.join(".local").join("bin"));
        out.push(home.join(".claude").join("local"));
        out.push(home.join(".antigravity").join("bin"));
        out.push(home.join(".local").join("share").join("antigravity").join("bin"));
        out.push(home.join(".codex").join("bin"));
        out.push(home.join("scoop").join("shims"));
        #[cfg(target_os = "windows")]
        {
            out.push(home.join("AppData").join("Roaming").join("npm"));
            out.push(home.join(".local").join("bin"));
        }
    }
    #[cfg(target_os = "windows")]
    if let Some(pd) = std::env::var_os("ProgramData") {
        out.push(PathBuf::from(pd).join("chocolatey").join("bin"));
    }
    out
}

#[cfg(target_os = "windows")]
fn no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
}
#[cfg(not(target_os = "windows"))]
fn no_window(_cmd: &mut Command) {}

fn probe_version(bin: &Path) -> bool {
    let mut cmd = Command::new(bin);
    no_window(&mut cmd);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => return false,
        }
    }
}

/// Run one prompt through the configured harness; returns the answer text
/// (raw, unsanitized — the caller decides how to speak/paste it).
/// Slight instruction added to every harness prompt: the answer will be
/// SPOKEN, so models must keep it very short and plain. Applied at this
/// single dispatch point for all kinds.
const BRIEF_PREFIX: &str = "You are the user's voice-controlled agent. You may use your own tools to open applications, files, websites and URLs, and navigate as needed. Answer briefly for text-to-speech: at most two short plain sentences (under 40 words), no markdown, no code, no lists.\n\n";

pub fn run(cfg: &HarnessConfig, prompt: &str) -> Result<String> {
    let mut noop = |_e: HarnessEvent| {};
    Ok(run_rich(cfg, prompt, &HarnessRunOpts::default(), &|| false, &mut noop)?.text)
}

/// Like `run`, but the harness subprocess is killed as soon as `cancelled`
/// reports true (chat-window Cancel: no point letting the agent keep
/// working on a dropped query).
pub fn run_with_cancel(
    cfg: &HarnessConfig,
    prompt: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<String> {
    let mut noop = |_e: HarnessEvent| {};
    Ok(run_rich(cfg, prompt, &HarnessRunOpts::default(), cancelled, &mut noop)?.text)
}

/// Build the prompt with memory + vision/computer-use guidance for chat mode,
/// or the short spoken-command prefix for voice mode.
fn build_prompt(cfg: &HarnessConfig, user_prompt: &str, opts: &HarnessRunOpts) -> String {
    if !opts.chat_mode {
        return format!("{BRIEF_PREFIX}{user_prompt}");
    }
    let label = kind_label_for_id(&cfg.kind);
    let mut p = String::new();
    p.push_str(&format!(
        "You are QuickSTT's desktop assistant, running inside the user's {label} agent harness. \
         The user is chatting with you from QuickSTT's Agent window. Do the work with your own \
         tools and reply naturally with the final answer for the user.\n\n"
    ));
    if !opts.memory.trim().is_empty() {
        p.push_str("## Persistent memory (keep this updated, <= 1000 tokens)\n");
        p.push_str(opts.memory.trim());
        p.push_str("\n\n");
    }
    p.push_str(
        "## Memory updates\n\
         If the user asks you to remember or forget something, or you learn a durable preference \
         (favourite websites, routines, projects, people), end your reply with a hidden block \
         containing the COMPLETE updated memory (<= 1000 tokens):\n\
         <quickstt-memory>\n...updated memory...\n</quickstt-memory>\n\
         QuickSTT strips this block before showing your reply and saves it automatically. \
         Never mention the block to the user.\n\n",
    );
    p.push_str(
        "## Vision & computer-use loop\n\
         If your model supports vision/images, use your vision whenever the task involves the \
         screen. Use your own computer-use tools when you have them; otherwise you can call \
         QuickSTT's small desktop helper from your shell (Linux X11 / Windows):\n",
    );
    let exe = opts.cu_exe.trim();
    if !exe.is_empty() {
        p.push_str(&format!(
            "  \"{exe}\" --cu screenshot <png-path>   # capture the screen, then read the image\n\
             \x20 \"{exe}\" --cu move <x> <y> | click <x> <y> | rightclick <x> <y> | key <keys> | type <text> | wait <ms>\n"
        ));
    }
    p.push_str(
        "Take a screenshot, inspect it, act, wait briefly, then re-check the screen. Use short \
         pauses and simple button presses / cursor moves / typing as needed; leave the rest of \
         the planning and tool use to your harness.\n\n",
    );
    p.push_str(
        "## Commands\n\
         User messages starting with / are QuickSTT commands handled locally \
         (/compact, /memory, /remember, /forget, /clear, /help) and are not sent to you.\n\n",
    );
    if opts.session_id.trim().is_empty() && !opts.transcript.trim().is_empty() {
        p.push_str("## Conversation so far\n");
        p.push_str(opts.transcript.trim());
        p.push_str("\n\n");
    }
    p.push_str("User: ");
    p.push_str(user_prompt);
    p
}

/// Main streaming entry point. Runs one turn through the configured harness,
/// invokes `on_event` for each parsed progress/tool/usage event, and returns
/// the final answer text plus session id and token usage.
pub fn run_rich(
    cfg: &HarnessConfig,
    user_prompt: &str,
    opts: &HarnessRunOpts,
    cancelled: &dyn Fn() -> bool,
    on_event: &mut dyn FnMut(HarnessEvent),
) -> Result<HarnessOutcome> {
    let prompt = build_prompt(cfg, user_prompt, opts);
    match cfg.kind.as_str() {
        "opencode" => {
            let bin = resolve_binary(cfg).context("opencode not found")?;
            let mut cmd = Command::new(&bin);
            cmd.arg("run").arg("--format").arg("json");
            if !cfg.model.trim().is_empty() {
                cmd.arg("--model").arg(cfg.model.trim());
            }
            if !cfg.agent.trim().is_empty() {
                cmd.arg("--agent").arg(cfg.agent.trim());
            }
            if cfg.auto_approve {
                cmd.arg("--auto");
            }
            if !opts.session_id.trim().is_empty() {
                cmd.arg("--session").arg(opts.session_id.trim());
            }
            cmd.args(cfg.extra_args());
            cmd.arg(&prompt);
            cmd.current_dir(effective_workdir(cfg));
            run_stream_engine("opencode", cmd, cfg.timeout(), cancelled, on_event)
        }
        "pi" => {
            let bin = resolve_binary(cfg).context("pi not found")?;
            let mut cmd = Command::new(&bin);
            cmd.arg("--print").arg("--mode").arg("json");
            if !cfg.model.trim().is_empty() {
                cmd.arg("--model").arg(cfg.model.trim());
            }
            if cfg.auto_approve {
                cmd.arg("--no-approve");
            }
            if !opts.session_id.trim().is_empty() {
                cmd.arg("--session-id").arg(opts.session_id.trim());
            }
            cmd.args(cfg.extra_args());
            let p = if prompt.starts_with('-') {
                format!(" {prompt}")
            } else {
                prompt.clone()
            };
            cmd.arg(p);
            cmd.current_dir(effective_workdir(cfg));
            run_stream_engine("pi", cmd, cfg.timeout(), cancelled, on_event)
        }
        "codex" => {
            let bin = resolve_binary(cfg).context("codex not found")?;
            let mut cmd = Command::new(&bin);
            cmd.arg("exec");
            let resume = !opts.session_id.trim().is_empty();
            if resume {
                cmd.arg("resume");
            }
            cmd.arg("--json").arg("--skip-git-repo-check").arg("--color").arg("never");
            if !cfg.model.trim().is_empty() {
                cmd.arg("--model").arg(cfg.model.trim());
            }
            if cfg.auto_approve {
                cmd.arg("--dangerously-bypass-approvals-and-sandbox");
            }
            cmd.args(cfg.extra_args());
            if resume {
                cmd.arg(opts.session_id.trim());
            }
            cmd.arg(&prompt);
            cmd.current_dir(effective_workdir(cfg));
            run_stream_engine("codex", cmd, cfg.timeout(), cancelled, on_event)
        }
        "claude" => {
            let bin = resolve_binary(cfg).context("claude not found")?;
            let mut cmd = Command::new(&bin);
            cmd.arg("-p").arg("--output-format").arg("stream-json").arg("--verbose");
            if !cfg.model.trim().is_empty() {
                cmd.arg("--model").arg(cfg.model.trim());
            }
            if cfg.auto_approve {
                cmd.arg("--dangerously-skip-permissions");
            }
            if !opts.session_id.trim().is_empty() {
                cmd.arg("--resume").arg(opts.session_id.trim());
            }
            cmd.args(cfg.extra_args());
            cmd.arg(&prompt);
            cmd.current_dir(effective_workdir(cfg));
            run_stream_engine("claude", cmd, cfg.timeout(), cancelled, on_event)
        }
        "gemini" => {
            let bin = resolve_binary(cfg).context("gemini not found")?;
            let mut cmd = Command::new(&bin);
            cmd.arg("-p").arg(&prompt);
            cmd.arg("--output-format").arg("stream-json");
            if !cfg.model.trim().is_empty() {
                cmd.arg("--model").arg(cfg.model.trim());
            }
            if cfg.auto_approve {
                cmd.arg("--yolo");
            }
            // Gemini CLI: rely on the transcript context in the prompt (it is
            // included whenever no session id is used) instead of assuming a
            // --resume flag that varies across CLI versions.
            cmd.args(cfg.extra_args());
            cmd.current_dir(effective_workdir(cfg));
            run_stream_engine("gemini", cmd, cfg.timeout(), cancelled, on_event)
        }
        "antigravity" => {
            let bin = resolve_binary(cfg).context("agy (Gemini Antigravity CLI) not found")?;
            let mut cmd = Command::new(&bin);
            // agy requires the prompt attached to --print.
            cmd.arg(format!("--print={prompt}"));
            cmd.arg("--output-format").arg("stream-json");
            if !cfg.model.trim().is_empty() {
                cmd.arg("--model").arg(cfg.model.trim());
            }
            if cfg.auto_approve {
                cmd.arg("--dangerously-skip-permissions");
            }
            if !opts.session_id.trim().is_empty() {
                cmd.arg("--conversation").arg(opts.session_id.trim());
            }
            cmd.args(cfg.extra_args());
            cmd.current_dir(effective_workdir(cfg));
            run_stream_engine("antigravity", cmd, cfg.timeout(), cancelled, on_event)
        }
        "custom" => {
            let bin = resolve_binary(cfg).context("custom harness binary not found")?;
            let mut cmd = Command::new(&bin);
            cmd.args(cfg.extra_args());
            cmd.arg(&prompt);
            cmd.current_dir(effective_workdir(cfg));
            run_stream_engine("custom", cmd, cfg.timeout(), cancelled, on_event)
        }
        "openbot" => run_openbot(cfg, &prompt, cancelled, on_event),
        other => anyhow::bail!("unknown harness kind {other:?}"),
    }
}

/// Live model/agent listing for the harness model dropdown, straight from
/// the harness itself. Every supported harness has a searchable list; claude
/// and gemini fall back to curated ids because their CLIs do not enumerate
/// models.
pub fn list_models(cfg: &HarnessConfig) -> Result<Vec<String>> {
    match cfg.kind.as_str() {
        "opencode" => {
            let bin = resolve_binary(cfg).context("opencode not found")?;
            let mut cmd = Command::new(&bin);
            cmd.arg("models");
            let out = spawn_collect(cmd, Duration::from_secs(60))?;
            Ok(parse_opencode_models(&out.stdout))
        }
        "pi" => {
            let bin = resolve_binary(cfg).context("pi not found")?;
            let mut cmd = Command::new(&bin);
            cmd.arg("--list-models");
            let out = spawn_collect(cmd, Duration::from_secs(60))?;
            let list = parse_pi_models(&out.stdout);
            if list.is_empty() {
                Ok(pi_models_from_config())
            } else {
                Ok(list)
            }
        }
        "codex" => {
            let bin = resolve_binary(cfg).context("codex not found")?;
            let mut cmd = Command::new(&bin);
            cmd.arg("debug").arg("models");
            let out = spawn_collect(cmd, Duration::from_secs(45))?;
            let list = parse_codex_models(&out.stdout);
            if list.is_empty() {
                Ok(static_models(&["gpt-5-codex", "gpt-5", "gpt-5-mini", "o4-mini", "o3"]))
            } else {
                Ok(list)
            }
        }
        "claude" => {
            let bin = resolve_binary(cfg).context("claude not found")?;
            if !probe_version(&bin) {
                anyhow::bail!("claude found but `--version` failed");
            }
            let mut list = static_models(&[
                "sonnet",
                "opus",
                "haiku",
                "claude-sonnet-4-5",
                "claude-opus-4-5",
                "claude-haiku-4-5",
                "claude-sonnet-4-5-20250929",
                "claude-opus-4-1-20250805",
                "claude-3-5-sonnet-latest",
            ]);
            if let Some(m) = config_model_value(&home_dir_path().join(".claude").join("settings.json"), &["model"]) {
                if !list.contains(&m) {
                    list.insert(0, m);
                }
            }
            Ok(list)
        }
        "gemini" => {
            let bin = resolve_binary(cfg).context("gemini not found")?;
            if !probe_version(&bin) {
                anyhow::bail!("gemini found but `--version` failed");
            }
            let mut list = static_models(&[
                "gemini-2.5-pro",
                "gemini-2.5-flash",
                "gemini-2.5-flash-lite",
                "gemini-3-pro-preview",
                "gemini-3-flash-preview",
                "gemini-2.0-flash",
            ]);
            let settings = home_dir_path().join(".gemini").join("settings.json");
            if let Some(m) = config_model_value(&settings, &["model", "model.name", "modelName"]) {
                if !list.contains(&m) {
                    list.insert(0, m);
                }
            }
            Ok(list)
        }
        "antigravity" => list_antigravity_models(cfg),
        "openbot" => list_openbot_agents(),
        other => anyhow::bail!("model listing is not supported for harness kind {other:?}"),
    }
}

fn static_models(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

fn home_dir_path() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Read a string model name from a harness's settings file (best effort).
fn config_model_value(path: &Path, keys: &[&str]) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    for key in keys {
        let mut cur = &v;
        let mut ok = true;
        for part in key.split('.') {
            match cur.get(part) {
                Some(next) => cur = next,
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            if let Some(s) = cur.as_str() {
                let s = s.trim();
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

fn pi_models_from_config() -> Vec<String> {
    let path = home_dir_path().join(".pi").join("agent").join("models.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(providers) = v.get("providers").and_then(|p| p.as_object()) {
        for (prov, pv) in providers {
            if let Some(models) = pv.get("models").and_then(|m| m.as_array()) {
                for m in models {
                    let id = m
                        .get("id")
                        .or_else(|| m.get("name"))
                        .and_then(|s| s.as_str())
                        .unwrap_or("");
                    if !id.is_empty() {
                        out.push(format!("{prov}/{id}"));
                    }
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn list_antigravity_models(cfg: &HarnessConfig) -> Result<Vec<String>> {
    let bin = resolve_binary(cfg).context("agy (Gemini Antigravity CLI) not found")?;
    let mut cmd = Command::new(&bin);
    cmd.arg("models");
    let out = spawn_collect(cmd, Duration::from_secs(30));
    if let Ok(o) = out {
        let list = parse_antigravity_models(&o.stdout);
        if !list.is_empty() {
            return Ok(list);
        }
    }
    Ok(static_models(&[
        "gemini-3-pro-preview",
        "gemini-3-flash-preview",
        "gemini-2.5-pro",
        "gemini-2.5-flash",
        "claude-sonnet-4-5",
        "claude-opus-4-5",
        "gpt-5",
    ]))
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for n in chars.by_ref() {
                    if n.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_antigravity_models(stdout: &str) -> Vec<String> {
    let mut out = Vec::new();
    let clean = strip_ansi(stdout);
    for line in clean.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let low = line.to_lowercase();
        if low.starts_with("fetching")
            || low.starts_with("error")
            || low.starts_with("warning")
            || low.starts_with("usage")
            || low.starts_with("available")
            || low.starts_with("name ")
            || low.starts_with("model ")
            || low == "models"
            || low.starts_with("please sign in")
        {
            continue;
        }
        let token = line
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_start_matches(['*', '-', '•'])
            .trim();
        if token.is_empty() || token.eq_ignore_ascii_case("error:") {
            continue;
        }
        if !token.chars().any(|c| c.is_ascii_alphanumeric()) {
            continue;
        }
        if !out.iter().any(|m| m == token) {
            out.push(token.to_string());
        }
    }
    out
}

/// `opencode models` prints one `provider/model` per line.
fn parse_opencode_models(stdout: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in stdout.lines() {
        let line = strip_ansi(line);
        let line = line.trim();
        if line.is_empty()
            || !line.contains('/')
            || line.chars().any(|c| c.is_whitespace())
            || out.iter().any(|m| m == line)
        {
            continue;
        }
        out.push(line.to_string());
    }
    out
}

/// `pi --list-models` prints a table whose first two columns are
/// PROVIDER and MODEL (header row starts with "provider").
fn parse_pi_models(stdout: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in stdout.lines() {
        let line = strip_ansi(line);
        let mut cols = line.split_whitespace();
        let (Some(provider), Some(model)) = (cols.next(), cols.next()) else {
            continue;
        };
        if provider.eq_ignore_ascii_case("provider")
            || provider.to_lowercase().contains("warning")
            || provider.to_lowercase().contains("error")
            || model.eq_ignore_ascii_case("model")
        {
            continue;
        }
        let entry = format!("{provider}/{model}");
        if !out.contains(&entry) {
            out.push(entry);
        }
    }
    out
}

/// `codex debug models` prints JSON: `{ "models":[{"slug": "...", ...}] }`.
fn parse_codex_models(stdout: &str) -> Vec<String> {
    let start = match stdout.find('{') {
        Some(i) => i,
        None => return Vec::new(),
    };
    let Ok(v) = serde_json::from_str::<Value>(&stdout[start..]) else {
        return Vec::new();
    };
    let mut visible = Vec::new();
    let mut hidden = Vec::new();
    if let Some(list) = v.get("models").and_then(|m| m.as_array()) {
        for m in list {
            let slug = m.get("slug").and_then(|s| s.as_str()).unwrap_or("").trim();
            if slug.is_empty() {
                continue;
            }
            let is_hidden = m.get("visibility").and_then(|s| s.as_str()) == Some("hide");
            if is_hidden {
                hidden.push(slug.to_string());
            } else if !visible.iter().any(|x| x == slug) {
                visible.push(slug.to_string());
            }
        }
    }
    if !visible.is_empty() {
        return visible;
    }
    hidden.sort();
    hidden.dedup();
    hidden
}

/// OpenBot agent names (falling back to ids) from its local scripts API —
/// the OpenBot equivalent of a model list.
fn list_openbot_agents() -> Result<Vec<String>> {
    let (base, token) = automation_files().context(
        "OpenBot local scripts are not enabled (OpenBot → enable Local scripts for an agent)",
    )?;
    let agent_f = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(30))
        .build();
    let url = format!("{base}/v1/agents");
    let text = agent_f
        .get(&url)
        .set("Authorization", &format!("Bearer {token}"))
        .call()
        .with_context(|| format!("GET {url} failed"))?
        .into_string()
        .with_context(|| format!("reading {url} failed"))?;
    let v: Value = serde_json::from_str(&text).with_context(|| format!("bad JSON from {url}"))?;
    let list = v.as_array().context("OpenBot: agents response is not a list")?;
    let mut out: Vec<String> = Vec::new();
    for a in list {
        let label = a
            .get("name")
            .and_then(|x| x.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .or_else(|| a.get("id").and_then(|x| x.as_str()).map(|s| s.trim()))
            .unwrap_or("")
            .to_string();
        if !label.is_empty() && !out.contains(&label) {
            out.push(label);
        }
    }
    Ok(out)
}

struct Spawned {
    status_success: bool,
    stdout: String,
}

/// Simple collect helper for model listing/version-like commands.
fn spawn_collect(cmd: Command, timeout: Duration) -> Result<Spawned> {
    spawn_and_collect_inner(cmd, timeout, None)
}

fn spawn_and_collect_inner(
    mut cmd: Command,
    timeout: Duration,
    cancel: Option<&dyn Fn() -> bool>,
) -> Result<Spawned> {
    no_window(&mut cmd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped());
    let log_path = std::env::temp_dir().join("quickstt-harness-stderr.log");
    if let Ok(f) = std::fs::File::create(&log_path) {
        cmd.stderr(Stdio::from(f));
    } else {
        cmd.stderr(Stdio::null());
    }
    let mut child = cmd.spawn().context("failed to spawn harness")?;
    let mut pipe = child.stdout.take().expect("stdout piped");
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
        let _ = tx.send(buf);
    });
    let pid = child.id();
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                if cancel.map(|f| f()).unwrap_or(false) {
                    kill_tree(pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    anyhow::bail!("harness cancelled");
                }
                if Instant::now() >= deadline {
                    kill_tree(pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    anyhow::bail!(
                        "harness timed out after {}s (stderr log: {})",
                        timeout.as_secs(),
                        log_path.display()
                    );
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(e) => anyhow::bail!("waiting on harness failed: {e}"),
        }
    };
    let _ = reader.join();
    let bytes = rx.recv_timeout(Duration::from_secs(5)).unwrap_or_default();
    Ok(Spawned {
        status_success: status.map(|s| s.success()).unwrap_or(false),
        stdout: String::from_utf8_lossy(&bytes).to_string(),
    })
}

fn kill_tree(pid: u32) {
    #[cfg(target_os = "windows")]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(target_os = "windows"))]
    {
        // Child is its own process-group leader (process_group(0)):
        // a negative pid reaches the whole tree, grandchildren included.
        let grp = format!("-{pid}");
        let _ = Command::new("kill")
            .args(["-TERM", &grp])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        std::thread::sleep(Duration::from_millis(120));
        let _ = Command::new("kill")
            .args(["-KILL", &grp])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn stderr_tail() -> String {
    let p = std::env::temp_dir().join("quickstt-harness-stderr.log");
    match std::fs::read_to_string(p) {
        Ok(s) => {
            let tail: String = s.chars().rev().take(800).collect();
            tail.chars().rev().collect()
        }
        Err(_) => String::new(),
    }
}

fn compact_json(v: &Value, max_chars: usize) -> String {
    let s = match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let s = s.replace('\n', " ");
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn value_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(value_text)
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(o) => {
            if let Some(s) = o.get("text").and_then(|x| x.as_str()) {
                return s.to_string();
            }
            if let Some(s) = o.get("content").and_then(|x| x.as_str()) {
                return s.to_string();
            }
            if let Some(c) = o.get("content") {
                let t = value_text(c);
                if !t.trim().is_empty() {
                    return t;
                }
            }
            if let Some(s) = o.get("output").and_then(|x| x.as_str()) {
                return s.to_string();
            }
            if let Some(s) = o.get("result") {
                let t = value_text(s);
                if !t.trim().is_empty() {
                    return t;
                }
            }
            if let Some(s) = o.get("stdout").and_then(|x| x.as_str()) {
                return s.to_string();
            }
            serde_json::to_string(v).unwrap_or_default()
        }
        other => other.to_string(),
    }
}

fn opt_u64(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(|x| x.as_u64())
}

fn opt_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(|x| x.as_str())
}

/// Extract usage from generic JSON shapes (Codex/Gemini/Antigravity/etc).
fn extract_usage(v: &Value) -> HarnessUsage {
    let mut u = HarnessUsage::default();
    if let Some(obj) = v.as_object() {
        if let Some(n) = opt_u64(v, "input_tokens").or_else(|| opt_u64(v, "input")) {
            u.input = n;
        }
        if let Some(n) = opt_u64(v, "output_tokens").or_else(|| opt_u64(v, "output")) {
            u.output = n;
        }
        if let Some(n) = opt_u64(v, "reasoning_output_tokens")
            .or_else(|| opt_u64(v, "reasoning"))
            .or_else(|| opt_u64(v, "thinking_tokens"))
        {
            u.reasoning = n;
        }
        if let Some(n) = opt_u64(v, "cached_input_tokens")
            .or_else(|| opt_u64(v, "cache_read_input_tokens"))
            .or_else(|| opt_u64(v, "cache_read_tokens"))
        {
            u.cache_read = n;
        }
        if let Some(c) = v.get("cost").and_then(|x| x.as_f64()) {
            u.cost_usd = Some(c);
        }
        if let Some(c) = v.get("total_cost_usd").and_then(|x| x.as_f64()) {
            u.cost_usd = Some(c);
        }
        // Gemini nested stats.models[*].tokens
        if u.input == 0 && u.output == 0 {
            if let Some(models) = v.get("models").and_then(|m| m.as_object()) {
                for (_, mv) in models {
                    if let Some(tok) = mv.get("tokens") {
                        u.input += opt_u64(tok, "prompt").unwrap_or(0);
                        u.output += opt_u64(tok, "candidates").unwrap_or(0);
                        u.reasoning += opt_u64(tok, "thoughts").unwrap_or(0);
                        u.cache_read += opt_u64(tok, "cached").unwrap_or(0);
                    }
                }
            }
        }
        if u.input == 0 && u.output == 0 {
            if let Some(tok) = obj.get("tokens") {
                u.input += opt_u64(tok, "prompt").unwrap_or(0);
                u.output += opt_u64(tok, "candidates").unwrap_or(0);
                u.reasoning += opt_u64(tok, "thoughts").unwrap_or(0);
                u.cache_read += opt_u64(tok, "cached").unwrap_or(0);
            }
        }
    }
    u
}

// ── Streaming parser ─────────────────────────────────────────────────────────

struct Parser {
    kind: String,
    raw: String,
    /// Authoritative final text when the harness emits one (last one wins).
    final_text: Option<String>,
    /// Streamed text deltas (fallback for final text).
    stream_text: String,
    /// Text blocks seen in assistant messages (fallback).
    fragments: Vec<String>,
    session_id: Option<String>,
    usage: HarnessUsage,
    error: Option<String>,
    tool_names: HashMap<String, String>,
    seen_ids: HashMap<String, bool>,
    seen_usage_from_result: bool,
}

impl Parser {
    fn new(kind: &str) -> Self {
        Self {
            kind: kind.to_string(),
            raw: String::new(),
            final_text: None,
            stream_text: String::new(),
            fragments: Vec::new(),
            session_id: None,
            usage: HarnessUsage::default(),
            error: None,
            tool_names: HashMap::new(),
            seen_ids: HashMap::new(),
            seen_usage_from_result: false,
        }
    }

    fn push_raw(&mut self, line: &str) {
        if self.raw.len() < 400_000 {
            self.raw.push_str(line);
            self.raw.push('\n');
        }
    }

    fn feed_line(&mut self, line: &str, out: &mut Vec<HarnessEvent>) {
        self.push_raw(line);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.kind == "custom" {
            let text = strip_ansi(trimmed);
            out.push(HarnessEvent::Text(text.clone()));
            self.stream_text.push_str(&text);
            self.stream_text.push('\n');
            return;
        }
        if !trimmed.starts_with('{') {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            return;
        };
        match self.kind.as_str() {
            "opencode" => self.feed_opencode(&v, out),
            "pi" => self.feed_pi(&v, out),
            "codex" => self.feed_codex(&v, out),
            "claude" => self.feed_claude(&v, out),
            "gemini" => self.feed_gemini(&v, out),
            "antigravity" => self.feed_antigravity(&v, out),
            _ => self.feed_antigravity(&v, out),
        }
    }

    fn emit_session(&mut self, id: &str, out: &mut Vec<HarnessEvent>) {
        let id = id.trim();
        if id.is_empty() || self.session_id.as_deref() == Some(id) {
            return;
        }
        self.session_id = Some(id.to_string());
        out.push(HarnessEvent::Session(id.to_string()));
    }

    fn feed_opencode(&mut self, v: &Value, out: &mut Vec<HarnessEvent>) {
        if let Some(sid) = v.get("sessionID").and_then(|s| s.as_str()) {
            self.emit_session(sid, out);
        }
        match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
            "reasoning" => {
                if let Some(t) = v
                    .get("part")
                    .and_then(|p| p.get("text"))
                    .and_then(|s| s.as_str())
                {
                    if !t.trim().is_empty() {
                        out.push(HarnessEvent::Thinking(t.to_string()));
                    }
                }
            }
            "text" => {
                if let Some(t) = v
                    .get("part")
                    .and_then(|p| p.get("text"))
                    .and_then(|s| s.as_str())
                {
                    if !t.trim().is_empty() {
                        self.fragments.push(t.trim().to_string());
                        self.stream_text.push_str(t);
                        out.push(HarnessEvent::Text(t.to_string()));
                    }
                }
            }
            "tool_use" => {
                let part = v.get("part").cloned().unwrap_or(Value::Null);
                let name = part
                    .get("tool")
                    .and_then(|s| s.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let id = part
                    .get("callID")
                    .or_else(|| part.get("id"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .to_string();
                let state = part.get("state").cloned().unwrap_or(Value::Null);
                let status = state.get("status").and_then(|s| s.as_str()).unwrap_or("running");
                let detail = state
                    .get("title")
                    .and_then(|s| s.as_str())
                    .map(|s| s.to_string())
                    .or_else(|| state.get("input").map(|i| compact_json(i, 240)))
                    .unwrap_or_default();
                self.tool_names.insert(id.clone(), name.clone());
                if status == "running" || status == "pending" {
                    out.push(HarnessEvent::ToolStart {
                        id: id.clone(),
                        name,
                        detail,
                    });
                } else {
                    let mut full = detail;
                    if let Some(o) = state.get("output").and_then(|s| s.as_str()) {
                        if !o.trim().is_empty() {
                            if !full.is_empty() {
                                full.push('\n');
                            }
                            full.push_str(o.trim());
                        }
                    }
                    if let Some(e) = state.get("error").and_then(|s| s.as_str()) {
                        if !e.trim().is_empty() {
                            if !full.is_empty() {
                                full.push('\n');
                            }
                            full.push_str(e.trim());
                        }
                    }
                    out.push(HarnessEvent::ToolEnd {
                        id: id.clone(),
                        name,
                        detail: full,
                        error: status != "completed",
                    });
                }
            }
            "step_finish" => {
                if let Some(part) = v.get("part") {
                    let mut u = HarnessUsage::default();
                    if let Some(tok) = part.get("tokens") {
                        u.input = opt_u64(tok, "input").unwrap_or(0);
                        u.output = opt_u64(tok, "output").unwrap_or(0);
                        u.reasoning = opt_u64(tok, "reasoning").unwrap_or(0);
                        if let Some(cache) = tok.get("cache") {
                            u.cache_read = opt_u64(cache, "read").unwrap_or(0);
                        }
                    }
                    if let Some(c) = part.get("cost").and_then(|c| c.as_f64()) {
                        u.cost_usd = Some(c);
                    }
                    if u.input > 0 || u.output > 0 || u.cost_usd.is_some() {
                        self.usage.add(&u);
                        out.push(HarnessEvent::Usage(self.usage.clone()));
                    }
                }
            }
            "error" => {
                let err = v.get("error").cloned().unwrap_or(Value::Null);
                let msg = err
                    .get("data")
                    .and_then(|d| d.get("message"))
                    .and_then(|s| s.as_str())
                    .or_else(|| err.get("message").and_then(|s| s.as_str()))
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| compact_json(&err, 300));
                self.error = Some(format!("OpenCode error: {msg}"));
                out.push(HarnessEvent::Error(msg));
            }
            "retry" => {
                if let Some(err) = v.get("error") {
                    let msg = opt_str(err, "message").unwrap_or("retrying");
                    out.push(HarnessEvent::Status(format!("Retrying: {msg}")));
                }
            }
            _ => {}
        }
    }

    fn feed_pi(&mut self, v: &Value, out: &mut Vec<HarnessEvent>) {
        match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
            "session" => {
                if let Some(id) = v.get("id").and_then(|s| s.as_str()) {
                    self.emit_session(id, out);
                }
            }
            "message_update" => {
                if let Some(e) = v.get("assistantMessageEvent") {
                    let ty = e.get("type").and_then(|s| s.as_str()).unwrap_or("");
                    if let Some(d) = e.get("delta").and_then(|s| s.as_str()) {
                        if ty.contains("thinking") || ty.contains("reasoning") {
                            if !d.is_empty() {
                                out.push(HarnessEvent::Thinking(d.to_string()));
                            }
                        } else if ty.contains("text") || ty.contains("content") {
                            self.stream_text.push_str(d);
                            if !d.is_empty() {
                                out.push(HarnessEvent::Text(d.to_string()));
                            }
                        }
                    }
                }
            }
            "message_end" => {
                let Some(m) = v.get("message") else { return };
                let role = m.get("role").and_then(|s| s.as_str()).unwrap_or("");
                if role == "assistant" {
                    let mut texts = Vec::new();
                    if let Some(content) = m.get("content").and_then(|c| c.as_array()) {
                        for part in content {
                            match part.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                                "text" => {
                                    if let Some(t) = part.get("text").and_then(|s| s.as_str()) {
                                        if !t.trim().is_empty() {
                                            texts.push(t.to_string());
                                        }
                                    }
                                }
                                "thinking" => {
                                    if let Some(t) = part
                                        .get("thinking")
                                        .or_else(|| part.get("text"))
                                        .and_then(|s| s.as_str())
                                    {
                                        if !t.trim().is_empty() {
                                            out.push(HarnessEvent::Thinking(t.to_string()));
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    if !texts.is_empty() {
                        let joined = texts.join("");
                        self.final_text = Some(joined.clone());
                        self.fragments.push(joined);
                    }
                    if let Some(usage) = m.get("usage") {
                        let mut u = HarnessUsage::default();
                        u.input = opt_u64(usage, "input").unwrap_or(0);
                        u.output = opt_u64(usage, "output").unwrap_or(0);
                        u.cache_read = opt_u64(usage, "cacheRead").unwrap_or(0);
                        if let Some(cost) = usage.get("cost") {
                            u.cost_usd = cost.get("total").and_then(|x| x.as_f64());
                        }
                        if u.input > 0 || u.output > 0 {
                            self.usage.add(&u);
                            out.push(HarnessEvent::Usage(self.usage.clone()));
                        }
                    }
                    let stop = m.get("stopReason").and_then(|s| s.as_str()).unwrap_or("");
                    if stop == "error" {
                        let msg = m
                            .get("errorMessage")
                            .and_then(|s| s.as_str())
                            .unwrap_or("Pi model error");
                        self.error = Some(msg.to_string());
                        out.push(HarnessEvent::Error(msg.to_string()));
                    }
                }
            }
            "tool_execution_start" => {
                let id = opt_str(v, "toolCallId").unwrap_or("").to_string();
                let name = opt_str(v, "toolName").unwrap_or("tool").to_string();
                let detail = v
                    .get("args")
                    .map(|a| compact_json(a, 240))
                    .unwrap_or_default();
                self.tool_names.insert(id.clone(), name.clone());
                out.push(HarnessEvent::ToolStart {
                    id,
                    name,
                    detail,
                });
            }
            "tool_execution_update" => {
                if let Some(name) = opt_str(v, "toolName") {
                    out.push(HarnessEvent::Status(format!("{name} running…")));
                }
            }
            "tool_execution_end" => {
                let id = opt_str(v, "toolCallId").unwrap_or("").to_string();
                let name = opt_str(v, "toolName")
                    .map(|s| s.to_string())
                    .or_else(|| self.tool_names.get(&id).cloned())
                    .unwrap_or_else(|| "tool".to_string());
                let err = v.get("isError").and_then(|b| b.as_bool()).unwrap_or(false);
                let detail = v
                    .get("result")
                    .map(|r| value_text(r))
                    .unwrap_or_default();
                out.push(HarnessEvent::ToolEnd {
                    id,
                    name,
                    detail,
                    error: err,
                });
            }
            "turn_end" => {
                if let Some(m) = v.get("message") {
                    if self.final_text.as_deref().map(|s| s.trim().is_empty()).unwrap_or(true) {
                        if let Some(content) = m.get("content").and_then(|c| c.as_array()) {
                            let t: String = content
                                .iter()
                                .filter_map(|p| {
                                    if p.get("type").and_then(|t| t.as_str()) == Some("text") {
                                        p.get("text").and_then(|s| s.as_str())
                                    } else {
                                        None
                                    }
                                })
                                .collect::<Vec<_>>()
                                .join("");
                            if !t.trim().is_empty() {
                                self.final_text = Some(t);
                            }
                        }
                    }
                }
            }
            "agent_end" => {
                let _ = v;
            }
            _ => {}
        }
    }

    fn codex_tool_start(
        &mut self,
        item: &Value,
        out: &mut Vec<HarnessEvent>,
    ) -> (String, String) {
        let id = item
            .get("id")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string();
        let ty = item.get("type").and_then(|s| s.as_str()).unwrap_or("tool");
        let (name, detail) = match ty {
            "command_execution" => (
                "bash".to_string(),
                item.get("command")
                    .and_then(|s| s.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_default(),
            ),
            "mcp_tool_call" => (
                format!(
                    "{}/{}",
                    opt_str(item, "server").unwrap_or("mcp"),
                    opt_str(item, "tool").unwrap_or("tool")
                ),
                item.get("arguments").map(|a| compact_json(a, 240)).unwrap_or_default(),
            ),
            "file_change" => (
                "file_change".to_string(),
                item.get("changes")
                    .map(|c| compact_json(c, 200))
                    .unwrap_or_default(),
            ),
            "web_search" => (
                "web_search".to_string(),
                opt_str(item, "query").unwrap_or("").to_string(),
            ),
            other => (
                other.to_string(),
                item.get("arguments")
                    .map(|a| compact_json(a, 200))
                    .unwrap_or_default(),
            ),
        };
        self.tool_names.insert(id.clone(), name.clone());
        out.push(HarnessEvent::ToolStart {
            id: id.clone(),
            name: name.clone(),
            detail: detail.clone(),
        });
        (name, detail)
    }

    fn feed_codex(&mut self, v: &Value, out: &mut Vec<HarnessEvent>) {
        match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
            "thread.started" => {
                if let Some(id) = v.get("thread_id").and_then(|s| s.as_str()) {
                    self.emit_session(id, out);
                }
            }
            "turn.started" => {
                out.push(HarnessEvent::Status("Thinking…".into()));
            }
            "item.started" | "item.updated" | "item.completed" => {
                let event_ty = v.get("type").and_then(|s| s.as_str()).unwrap_or("");
                let Some(item) = v.get("item") else { return };
                let ty = item.get("type").and_then(|s| s.as_str()).unwrap_or("");
                let id = item
                    .get("id")
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .to_string();
                match ty {
                    "agent_message" => {
                        if event_ty == "item.completed" {
                            if let Some(t) = item.get("text").and_then(|s| s.as_str()) {
                                if !t.trim().is_empty() {
                                    self.final_text = Some(t.trim().to_string());
                                    self.stream_text.push_str(t);
                                    out.push(HarnessEvent::Text(t.to_string()));
                                }
                            }
                        }
                    }
                    "reasoning" => {
                        if event_ty == "item.completed" {
                            if let Some(t) = item.get("text").and_then(|s| s.as_str()) {
                                if !t.trim().is_empty() {
                                    out.push(HarnessEvent::Thinking(t.to_string()));
                                }
                            }
                        }
                    }
                    "error" => {
                        let msg = item
                            .get("message")
                            .and_then(|s| s.as_str())
                            .unwrap_or("Codex error");
                        self.error = Some(msg.to_string());
                        out.push(HarnessEvent::Error(msg.to_string()));
                    }
                    "command_execution" | "mcp_tool_call" | "file_change" | "web_search" => {
                        if event_ty == "item.started" {
                            self.codex_tool_start(item, out);
                        } else if event_ty == "item.completed" {
                            if !self.seen_ids.get(&id).copied().unwrap_or(false) {
                                // Some streams skip item.started; synthesize it.
                                if !self.tool_names.contains_key(&id) {
                                    self.codex_tool_start(item, out);
                                }
                            }
                            self.seen_ids.insert(id.clone(), true);
                            let name = self
                                .tool_names
                                .get(&id)
                                .cloned()
                                .unwrap_or_else(|| ty.to_string());
                            let mut detail = item
                                .get("aggregated_output")
                                .and_then(|s| s.as_str())
                                .unwrap_or("")
                                .to_string();
                            if detail.is_empty() {
                                if let Some(e) = item.get("error") {
                                    detail = value_text(e);
                                } else if let Some(r) = item.get("result") {
                                    detail = value_text(r);
                                }
                            }
                            let exit_bad = item
                                .get("exit_code")
                                .and_then(|c| c.as_i64())
                                .map(|c| c != 0)
                                .unwrap_or(false);
                            let status_bad = item
                                .get("status")
                                .and_then(|s| s.as_str())
                                .map(|s| s == "failed" || s == "error")
                                .unwrap_or(false);
                            out.push(HarnessEvent::ToolEnd {
                                id: id.clone(),
                                name,
                                detail,
                                error: exit_bad || status_bad || item.get("error").is_some(),
                            });
                        }
                    }
                    "todo_list" => {
                        if event_ty == "item.completed" {
                            out.push(HarnessEvent::Status("Planned next steps".into()));
                        }
                    }
                    _ => {}
                }
            }
            "turn.completed" => {
                if let Some(usage) = v.get("usage") {
                    let mut u = HarnessUsage::default();
                    u.input = opt_u64(usage, "input_tokens").unwrap_or(0);
                    u.output = opt_u64(usage, "output_tokens").unwrap_or(0);
                    u.reasoning = opt_u64(usage, "reasoning_output_tokens").unwrap_or(0);
                    u.cache_read = opt_u64(usage, "cached_input_tokens").unwrap_or(0);
                    self.usage = u.clone();
                    out.push(HarnessEvent::Usage(u));
                }
            }
            "turn.failed" => {
                let msg = v
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("Codex turn failed");
                self.error = Some(msg.to_string());
                out.push(HarnessEvent::Error(msg.to_string()));
            }
            "error" => {
                let msg = opt_str(v, "message").unwrap_or("Codex error");
                self.error = Some(msg.to_string());
                out.push(HarnessEvent::Error(msg.to_string()));
            }
            _ => {}
        }
    }

    fn feed_claude(&mut self, v: &Value, out: &mut Vec<HarnessEvent>) {
        match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
            "system" => {
                if let Some(id) = v.get("session_id").and_then(|s| s.as_str()) {
                    self.emit_session(id, out);
                }
            }
            "assistant" => {
                if let Some(m) = v.get("message") {
                    if let Some(content) = m.get("content").and_then(|c| c.as_array()) {
                        for part in content {
                            match part.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                                "thinking" => {
                                    if let Some(t) = part
                                        .get("thinking")
                                        .or_else(|| part.get("text"))
                                        .and_then(|s| s.as_str())
                                    {
                                        if !t.trim().is_empty() {
                                            out.push(HarnessEvent::Thinking(t.to_string()));
                                        }
                                    }
                                }
                                "text" => {
                                    if let Some(t) = part.get("text").and_then(|s| s.as_str()) {
                                        if !t.trim().is_empty() {
                                            self.fragments.push(t.to_string());
                                            self.stream_text.push_str(t);
                                            out.push(HarnessEvent::Text(t.to_string()));
                                        }
                                    }
                                }
                                "tool_use" => {
                                    let id = opt_str(part, "id").unwrap_or("").to_string();
                                    let name = opt_str(part, "name").unwrap_or("tool").to_string();
                                    let detail = part
                                        .get("input")
                                        .map(|i| compact_json(i, 240))
                                        .unwrap_or_default();
                                    self.tool_names.insert(id.clone(), name.clone());
                                    out.push(HarnessEvent::ToolStart { id, name, detail });
                                }
                                _ => {}
                            }
                        }
                    }
                    if let Some(usage) = m.get("usage") {
                        let u = extract_usage(usage);
                        if u.input > 0 || u.output > 0 {
                            self.usage.add(&u);
                            out.push(HarnessEvent::Usage(self.usage.clone()));
                        }
                    }
                }
            }
            "user" => {
                if let Some(m) = v.get("message") {
                    if let Some(content) = m.get("content").and_then(|c| c.as_array()) {
                        for part in content {
                            if part.get("type").and_then(|t| t.as_str()) == Some("tool_result") {
                                let id = opt_str(part, "tool_use_id").unwrap_or("").to_string();
                                let name = self
                                    .tool_names
                                    .get(&id)
                                    .cloned()
                                    .unwrap_or_else(|| "tool".to_string());
                                let detail = part
                                    .get("content")
                                    .map(|c| value_text(c))
                                    .unwrap_or_default();
                                let err = part
                                    .get("is_error")
                                    .and_then(|b| b.as_bool())
                                    .unwrap_or(false);
                                out.push(HarnessEvent::ToolEnd {
                                    id,
                                    name,
                                    detail,
                                    error: err,
                                });
                            }
                        }
                    }
                }
            }
            "result" => {
                if let Some(id) = v.get("session_id").and_then(|s| s.as_str()) {
                    self.emit_session(id, out);
                }
                if let Some(t) = v.get("result").and_then(|s| s.as_str()) {
                    if !t.trim().is_empty() {
                        self.final_text = Some(t.to_string());
                    }
                }
                if let Some(usage) = v.get("usage") {
                    let u = extract_usage(usage);
                    self.usage = u;
                    self.seen_usage_from_result = true;
                    out.push(HarnessEvent::Usage(self.usage.clone()));
                }
                if let Some(c) = v.get("total_cost_usd").and_then(|x| x.as_f64()) {
                    self.usage.cost_usd = Some(c);
                    out.push(HarnessEvent::Usage(self.usage.clone()));
                }
                let is_err = v.get("is_error").and_then(|b| b.as_bool()).unwrap_or(false)
                    || v.get("subtype").and_then(|s| s.as_str()) == Some("error_during_execution");
                if is_err {
                    let msg = v
                        .get("result")
                        .and_then(|s| s.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("Claude Code error");
                    self.error = Some(msg.to_string());
                    out.push(HarnessEvent::Error(msg.to_string()));
                }
            }
            "stream_event" => {
                if let Some(ev) = v.get("event") {
                    let ty = ev.get("type").and_then(|s| s.as_str()).unwrap_or("");
                    if ty == "content_block_delta" {
                        if let Some(delta) = ev.get("delta") {
                            let dty = delta.get("type").and_then(|s| s.as_str()).unwrap_or("");
                            if dty == "thinking_delta" {
                                if let Some(t) = delta.get("thinking").and_then(|s| s.as_str()) {
                                    if !t.is_empty() {
                                        out.push(HarnessEvent::Thinking(t.to_string()));
                                    }
                                }
                            } else if dty == "text_delta" {
                                if let Some(t) = delta.get("text").and_then(|s| s.as_str()) {
                                    if !t.is_empty() {
                                        self.stream_text.push_str(t);
                                        out.push(HarnessEvent::Text(t.to_string()));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            "error" => {
                let msg = opt_str(v, "message").unwrap_or("Claude Code error");
                self.error = Some(msg.to_string());
                out.push(HarnessEvent::Error(msg.to_string()));
            }
            _ => {}
        }
    }

    fn feed_gemini(&mut self, v: &Value, out: &mut Vec<HarnessEvent>) {
        match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
            "init" => {
                if let Some(id) = v.get("session_id").and_then(|s| s.as_str()) {
                    self.emit_session(id, out);
                }
            }
            "message" => {
                let role = opt_str(v, "role").unwrap_or("assistant");
                if role == "assistant" || role.is_empty() {
                    let content = opt_str(v, "content").unwrap_or("").to_string();
                    let delta = v.get("delta").and_then(|b| b.as_bool()).unwrap_or(false);
                    if !content.is_empty() {
                        if delta {
                            self.stream_text.push_str(&content);
                            out.push(HarnessEvent::Text(content.clone()));
                        } else {
                            self.fragments.push(content.clone());
                            self.final_text = Some(content.clone());
                            out.push(HarnessEvent::Text(content));
                        }
                    }
                }
            }
            "tool_use" => {
                let id = v
                    .get("tool_id")
                    .or_else(|| v.get("toolId"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .to_string();
                let name = opt_str(v, "tool_name")
                    .or_else(|| v.get("toolName").and_then(|s| s.as_str()))
                    .unwrap_or("tool")
                    .to_string();
                let detail = v
                    .get("parameters")
                    .map(|p| compact_json(p, 240))
                    .unwrap_or_default();
                self.tool_names.insert(id.clone(), name.clone());
                out.push(HarnessEvent::ToolStart { id, name, detail });
            }
            "tool_result" => {
                let id = v
                    .get("tool_id")
                    .or_else(|| v.get("toolId"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .to_string();
                let name = self
                    .tool_names
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| "tool".to_string());
                let status = opt_str(v, "status").unwrap_or("success");
                let mut detail = v.get("output").map(|o| value_text(o)).unwrap_or_default();
                if detail.is_empty() {
                    if let Some(e) = v.get("error") {
                        detail = value_text(e);
                    }
                }
                out.push(HarnessEvent::ToolEnd {
                    id,
                    name,
                    detail,
                    error: status != "success" && status != "ok",
                });
            }
            "error" => {
                let sev = opt_str(v, "severity").unwrap_or("error");
                let msg = opt_str(v, "message").unwrap_or("Gemini error");
                if sev == "warning" {
                    out.push(HarnessEvent::Status(format!("Warning: {msg}")));
                } else {
                    self.error = Some(msg.to_string());
                    out.push(HarnessEvent::Error(msg.to_string()));
                }
            }
            "result" => {
                if let Some(stats) = v.get("stats") {
                    let u = extract_usage(stats);
                    if u.input > 0 || u.output > 0 {
                        self.usage = u;
                        self.seen_usage_from_result = true;
                        out.push(HarnessEvent::Usage(self.usage.clone()));
                    }
                }
                if opt_str(v, "status") == Some("error") {
                    let msg = v
                        .get("error")
                        .map(|e| value_text(e))
                        .unwrap_or_else(|| "Gemini error".into());
                    if self.error.is_none() {
                        self.error = Some(msg.clone());
                        out.push(HarnessEvent::Error(msg));
                    }
                }
            }
            _ => {}
        }
    }

    fn feed_antigravity(&mut self, v: &Value, out: &mut Vec<HarnessEvent>) {
        // Structured result event: {"event":"result","result":{...}}
        if let Some(res) = v.get("result").filter(|r| r.is_object()) {
            if let Some(id) = res
                .get("conversation_id")
                .or_else(|| res.get("session_id"))
                .and_then(|s| s.as_str())
            {
                self.emit_session(id, out);
            }
            if let Some(u) = res.get("usage") {
                let mut usage = HarnessUsage::default();
                usage.input = opt_u64(u, "input_tokens").unwrap_or(0);
                usage.output = opt_u64(u, "output_tokens").unwrap_or(0);
                usage.reasoning = opt_u64(u, "thinking_tokens").unwrap_or(0);
                usage.cache_read = opt_u64(u, "cache_read_tokens").unwrap_or(0);
                self.usage = usage.clone();
                self.seen_usage_from_result = true;
                out.push(HarnessEvent::Usage(usage));
            }
            if let Some(resp) = res.get("response").and_then(|s| s.as_str()) {
                if !resp.trim().is_empty() {
                    self.final_text = Some(resp.to_string());
                    out.push(HarnessEvent::Text(resp.to_string()));
                }
            }
            let status = opt_str(res, "status").unwrap_or("");
            let err = opt_str(res, "error").unwrap_or("");
            if status.eq_ignore_ascii_case("error") || !err.trim().is_empty() {
                let msg = if !err.trim().is_empty() { err.to_string() } else { "Antigravity error".to_string() };
                self.error = Some(msg.clone());
                out.push(HarnessEvent::Error(msg));
            }
            return;
        }
        let ty = v
            .get("event")
            .or_else(|| v.get("type"))
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_lowercase();
        if ty.contains("session") || ty == "init" {
            if let Some(id) = v
                .get("conversation_id")
                .or_else(|| v.get("session_id"))
                .or_else(|| v.get("id"))
                .and_then(|s| s.as_str())
            {
                self.emit_session(id, out);
            }
        }
        if ty.contains("tool") {
            let id = v
                .get("tool_id")
                .or_else(|| v.get("call_id"))
                .or_else(|| v.get("id"))
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string();
            let name = v
                .get("tool_name")
                .or_else(|| v.get("name"))
                .or_else(|| v.get("tool"))
                .and_then(|s| s.as_str())
                .unwrap_or("tool")
                .to_string();
            if ty.contains("start") || ty.contains("call") || ty.contains("begin") {
                let detail = v
                    .get("arguments")
                    .or_else(|| v.get("input"))
                    .or_else(|| v.get("args"))
                    .or_else(|| v.get("parameters"))
                    .map(|a| compact_json(a, 240))
                    .unwrap_or_default();
                self.tool_names.insert(id.clone(), name.clone());
                out.push(HarnessEvent::ToolStart { id, name, detail });
            } else if ty.contains("end") || ty.contains("result") || ty.contains("complete") {
                let mut detail = v
                    .get("output")
                    .or_else(|| v.get("result"))
                    .or_else(|| v.get("content"))
                    .or_else(|| v.get("error"))
                    .map(|o| value_text(o))
                    .unwrap_or_default();
                if detail.is_empty() {
                    detail = v.get("message").map(|m| value_text(m)).unwrap_or_default();
                }
                let error = ty.contains("error") || ty.contains("fail") || v.get("is_error").and_then(|b| b.as_bool()).unwrap_or(false) || v.get("error").is_some();
                out.push(HarnessEvent::ToolEnd { id, name, detail, error });
            }
        } else if ty.contains("think") || ty.contains("reason") {
            let text = v
                .get("thinking")
                .or_else(|| v.get("reasoning"))
                .or_else(|| v.get("text"))
                .or_else(|| v.get("delta"))
                .or_else(|| v.get("content"))
                .map(|t| value_text(t))
                .unwrap_or_default();
            if !text.trim().is_empty() {
                out.push(HarnessEvent::Thinking(text));
            }
        } else if ty.contains("message") || ty.contains("text") || ty.contains("delta") || ty.contains("response") {
            let text = v
                .get("text")
                .or_else(|| v.get("delta"))
                .or_else(|| v.get("content"))
                .or_else(|| v.get("response"))
                .map(|t| value_text(t))
                .unwrap_or_default();
            if !text.trim().is_empty() {
                self.stream_text.push_str(&text);
                self.fragments.push(text.clone());
                out.push(HarnessEvent::Text(text));
            }
        }
        if v.get("usage").is_some() || ty.contains("usage") || ty.contains("token") {
            if let Some(u) = v.get("usage") {
                let usage = extract_usage(u);
                if usage.input > 0 || usage.output > 0 {
                    self.usage = usage.clone();
                    out.push(HarnessEvent::Usage(usage));
                }
            }
        }
    }

    fn finalize(self, status_success: bool, stderr_log: &str) -> Result<HarnessOutcome> {
        if let Some(err) = self.error.clone() {
            if self.final_text.as_deref().map(|s| s.trim().is_empty()).unwrap_or(true)
                && self.stream_text.trim().is_empty()
            {
                anyhow::bail!("{err}");
            }
            // A harness can emit a non-fatal warning as an "error" event and
            // still deliver a final answer; prefer the real answer then.
            warn!("harness warning/error event: {err}");
        }
        let text = if let Some(t) = self.final_text.clone() {
            t
        } else if !self.stream_text.trim().is_empty() {
            self.stream_text.clone()
        } else if !self.fragments.is_empty() {
            self.fragments.join("\n\n")
        } else {
            match self.kind.as_str() {
                "opencode" => parse_opencode_json(&self.raw).unwrap_or_default(),
                "pi" => parse_pi_json(&self.raw).unwrap_or_default(),
                "custom" => crate::models::llm::sanitize_model_output(&self.raw),
                _ => {
                    if self.raw.trim_start().starts_with('{') {
                        String::new()
                    } else {
                        crate::models::llm::sanitize_model_output(&self.raw)
                    }
                }
            }
        };
        if text.trim().is_empty() {
            anyhow::bail!(
                "harness returned no text (exit ok={status_success}). {stderr_log}"
            );
        }
        Ok(HarnessOutcome {
            text: text.trim().to_string(),
            session_id: self.session_id,
            usage: self.usage,
        })
    }
}

fn tool_signature(name: &str, detail: &str) -> String {
    let d: String = detail.chars().take(240).collect::<String>().to_lowercase();
    let norm = d.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{}|{}", name.trim().to_lowercase(), norm)
}

/// Stream stdout lines through the parser, emit events, enforce cancel /
/// timeout / loop guard, and kill the whole process tree when needed.
fn run_stream_engine(
    kind: &str,
    mut cmd: Command,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
    on_event: &mut dyn FnMut(HarnessEvent),
) -> Result<HarnessOutcome> {
    no_window(&mut cmd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped());
    let log_path = std::env::temp_dir().join("quickstt-harness-stderr.log");
    if let Ok(f) = std::fs::File::create(&log_path) {
        cmd.stderr(Stdio::from(f));
    } else {
        cmd.stderr(Stdio::null());
    }
    let mut child = cmd.spawn().context("failed to spawn harness")?;
    let pid = child.id();
    let stdout = child.stdout.take().expect("stdout piped");
    let (tx, rx): (mpsc::Sender<String>, Receiver<String>) = mpsc::channel();
    let reader = std::thread::Builder::new()
        .name("harness-stdout".into())
        .spawn(move || {
            let mut br = BufReader::new(stdout);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match br.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let s = String::from_utf8_lossy(&buf).to_string();
                        if tx.send(s).is_err() {
                            break;
                        }
                    }
                }
            }
        })
        .context("spawning harness stdout reader")?;

    let mut parser = Parser::new(kind);
    let mut evbuf: Vec<HarnessEvent> = Vec::new();
    let mut repeat_counts: HashMap<String, u32> = HashMap::new();
    let mut total_tools: u32 = 0;
    let mut status: Option<std::process::ExitStatus> = None;
    let mut loop_reason: Option<String> = None;
    let deadline = Instant::now() + timeout;

    let mut handle_lines = |parser: &mut Parser,
                            rx: &Receiver<String>,
                            evbuf: &mut Vec<HarnessEvent>,
                            repeat_counts: &mut HashMap<String, u32>,
                            total_tools: &mut u32,
                            loop_reason: &mut Option<String>|
     -> bool {
        let mut got_any = false;
        while let Ok(line) = rx.try_recv() {
            got_any = true;
            evbuf.clear();
            parser.feed_line(&line, evbuf);
            for ev in evbuf.drain(..) {
                if let HarnessEvent::ToolStart { name, detail, .. } = &ev {
                    *total_tools += 1;
                    if *total_tools > 80 {
                        *loop_reason = Some(
                            "Stopped: too many tool calls in one turn (loop guard, >80)."
                                .into(),
                        );
                    }
                    let sig = tool_signature(name, detail);
                    let count = repeat_counts.entry(sig).or_insert(0);
                    *count += 1;
                    if *count >= 5 && loop_reason.is_none() {
                        *loop_reason = Some(format!(
                            "Stopped: the agent repeated the same tool call ({name}) 5 times (loop guard)."
                        ));
                    }
                }
                on_event(ev);
            }
        }
        got_any
    };

    loop {
        handle_lines(
            &mut parser,
            &rx,
            &mut evbuf,
            &mut repeat_counts,
            &mut total_tools,
            &mut loop_reason,
        );
        if let Some(reason) = loop_reason.clone() {
            kill_tree(pid);
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            anyhow::bail!(reason);
        }
        if cancelled() {
            kill_tree(pid);
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            anyhow::bail!("harness cancelled");
        }
        match child.try_wait() {
            Ok(Some(st)) => {
                status = Some(st);
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    kill_tree(pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    anyhow::bail!(
                        "harness timed out after {}s (stopped; stderr log: {})",
                        timeout.as_secs(),
                        log_path.display()
                    );
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                kill_tree(pid);
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                anyhow::bail!("waiting on harness failed: {e}");
            }
        }
    }
    let _ = reader.join();
    handle_lines(
        &mut parser,
        &rx,
        &mut evbuf,
        &mut repeat_counts,
        &mut total_tools,
        &mut loop_reason,
    );
    if let Some(reason) = loop_reason {
        anyhow::bail!(reason);
    }
    let ok = status.map(|s| s.success()).unwrap_or(false);
    let tail = stderr_tail();
    let tail = if tail.trim().is_empty() {
        String::new()
    } else {
        format!("stderr: {}", tail.trim())
    };
    parser.finalize(ok, &tail)
}

/// NDJSON events from `opencode run --format json`: concat `part.text`
/// of every `type:"text"` event; a `type:"error"` event fails the turn.
fn parse_opencode_json(stdout: &str) -> Result<String> {
    let mut parts: Vec<String> = Vec::new();
    for line in stdout.lines() {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match v.get("type").and_then(|t| t.as_str()) {
            Some("text") => {
                if let Some(t) = v
                    .get("part")
                    .and_then(|p| p.get("text"))
                    .and_then(|s| s.as_str())
                {
                    if !t.trim().is_empty() {
                        parts.push(t.trim().to_string());
                    }
                }
            }
            Some("error") => {
                let msg = v
                    .get("error")
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "unknown OpenCode error".into());
                let msg: String = msg.chars().take(400).collect();
                anyhow::bail!("OpenCode error: {msg}");
            }
            _ => {}
        }
    }
    Ok(parts.join("\n\n"))
}

/// Pi `--mode json` events: the LAST `message_end` assistant text is
/// authoritative; accumulated `text_delta`s are the fallback.
fn parse_pi_json(stdout: &str) -> Option<String> {
    let mut last_end: Option<String> = None;
    let mut deltas = String::new();
    for line in stdout.lines() {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match v.get("type").and_then(|t| t.as_str()) {
            Some("message_end") => {
                if let Some(content) = v
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(|c| c.as_array())
                {
                    let text: String = content
                        .iter()
                        .filter_map(|p| {
                            if p.get("type").and_then(|t| t.as_str()) == Some("text") {
                                p.get("text").and_then(|s| s.as_str())
                            } else {
                                None
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("");
                    if !text.trim().is_empty() {
                        last_end = Some(text);
                    }
                }
            }
            Some("message_update") => {
                if let Some(d) = v
                    .get("assistantMessageEvent")
                    .and_then(|e| e.get("delta"))
                    .and_then(|s| s.as_str())
                {
                    deltas.push_str(d);
                }
            }
            _ => {}
        }
    }
    last_end.or_else(|| {
        if deltas.trim().is_empty() {
            None
        } else {
            Some(deltas)
        }
    })
}

// ── OpenBot (nightly-labs) local scripts API ──────────────────────────
// OpenBot drives its configured agent CLIs itself; QuickSTT only posts a
// prompt to the per-agent delivery endpoint and polls for the answer.
// The automation url/token files rotate on every OpenBot start, so they
// are re-read per turn. Never spawned, never bundled.

fn automation_dir() -> PathBuf {
    if let Ok(d) = std::env::var("OPENBOT_AUTOMATION_DIR") {
        if !d.trim().is_empty() {
            return PathBuf::from(d);
        }
    }
    #[cfg(target_os = "windows")]
    if let Some(appdata) = std::env::var_os("APPDATA") {
        return PathBuf::from(appdata).join("OpenBot").join("automation");
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(xdg).join("OpenBot").join("automation");
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        return PathBuf::from(home).join(".config").join("OpenBot").join("automation");
    }
    PathBuf::from("OpenBot/automation")
}

fn automation_files() -> Option<(String, String)> {
    let dir = automation_dir();
    let url = std::fs::read_to_string(dir.join("url")).ok()?.trim().to_string();
    let token = std::fs::read_to_string(dir.join("token")).ok()?.trim().to_string();
    if url.is_empty() || token.is_empty() {
        None
    } else {
        Some((url.trim_end_matches('/').to_string(), token))
    }
}

fn run_openbot(
    cfg: &HarnessConfig,
    prompt: &str,
    cancelled: &dyn Fn() -> bool,
    on_event: &mut dyn FnMut(HarnessEvent),
) -> Result<HarnessOutcome> {
    let (base, token) = automation_files().context(
        "OpenBot local scripts are not enabled (OpenBot → enable Local scripts for an agent)",
    )?;
    let agent_f = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(cfg.timeout())
        .build();
    let auth = format!("Bearer {token}");
    let get_json = |url: &str| -> Result<Value> {
        let text = agent_f
            .get(url)
            .set("Authorization", &auth)
            .call()
            .with_context(|| format!("GET {url} failed"))?
            .into_string()
            .with_context(|| format!("reading {url} failed"))?;
        serde_json::from_str(&text).with_context(|| format!("bad JSON from {url}"))
    };
    if cancelled() {
        anyhow::bail!("harness cancelled");
    }
    let agents: Value = get_json(&format!("{base}/v1/agents"))?;
    let list = agents.as_array().context("OpenBot: agents response is not a list")?;
    if list.is_empty() {
        anyhow::bail!("OpenBot has no agents configured");
    }
    let wanted_raw = cfg.agent.trim();
    let wanted_raw = if wanted_raw.is_empty() { cfg.model.trim() } else { wanted_raw };
    let wanted = wanted_raw.to_lowercase();
    let chosen = list
        .iter()
        .find(|a| {
            !wanted.is_empty()
                && (a.get("id").and_then(|v| v.as_str()).unwrap_or("").eq_ignore_ascii_case(&wanted)
                    || a.get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .eq_ignore_ascii_case(&wanted))
        })
        .or_else(|| list.first())
        .expect("non-empty checked above");
    let agent_id = chosen
        .get("id")
        .and_then(|v| v.as_str())
        .context("OpenBot: agent without id")?
        .to_string();
    let client_id = format!(
        "quickstt-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    );
    if cancelled() {
        anyhow::bail!("harness cancelled");
    }
    on_event(HarnessEvent::Status(format!("Posting to OpenBot agent {agent_id}…")));
    let posted_text = agent_f
        .post(&format!("{base}/v1/agents/{agent_id}/messages"))
        .set("Authorization", &auth)
        .set("Content-Type", "application/json")
        .send_string(
            &serde_json::json!({ "text": prompt, "clientMessageId": client_id }).to_string(),
        )
        .context("OpenBot: posting the prompt failed")?
        .into_string()
        .context("OpenBot: reading the post response failed")?;
    let posted: Value = serde_json::from_str(&posted_text).context("OpenBot: bad post response")?;
    let delivery_id = posted
        .get("deliveries")
        .and_then(|d| d.as_array())
        .and_then(|a| a.first())
        .and_then(|d| d.get("id"))
        .and_then(|v| v.as_str())
        .context("OpenBot: no delivery id returned")?
        .to_string();
    let deadline = Instant::now() + cfg.timeout();
    loop {
        if cancelled() {
            anyhow::bail!("harness cancelled");
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "OpenBot timed out after {}s (the agent may still finish in OpenBot)",
                cfg.timeout().as_secs()
            );
        }
        on_event(HarnessEvent::Status("OpenBot is working…".into()));
        std::thread::sleep(Duration::from_millis(1500));
        let delivery: Value =
            get_json(&format!("{base}/v1/agents/{agent_id}/deliveries/{delivery_id}"))?;
        let status = delivery.get("status").and_then(|v| v.as_str()).unwrap_or("");
        match status {
            "completed" => {
                let answer = delivery
                    .get("answer")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if answer.is_empty() {
                    anyhow::bail!("OpenBot completed with an empty answer");
                }
                if let Some(u) = delivery.get("usage") {
                    let u = extract_usage(u);
                    if u.input > 0 || u.output > 0 {
                        on_event(HarnessEvent::Usage(u.clone()));
                    }
                }
                return Ok(HarnessOutcome {
                    text: answer,
                    session_id: None,
                    usage: delivery.get("usage").map(extract_usage).unwrap_or_default(),
                });
            }
            "failed" | "interrupted" | "cancelled" => {
                let answer = delivery
                    .get("answer")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                anyhow::bail!("OpenBot delivery {status}: {answer}");
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(kind: &str) -> HarnessConfig {
        HarnessConfig {
            kind: kind.into(),
            binary: String::new(),
            workdir: String::new(),
            args: String::new(),
            model: String::new(),
            agent: String::new(),
            timeout_secs: 600,
            auto_approve: false,
        }
    }

    #[test]
    fn opencode_ndjson_concat_and_error() {
        let ok = "{\"type\":\"text\",\"part\":{\"text\":\"Hello\"}}\n\
                  {\"type\":\"tool_use\",\"part\":{}}\n\
                  {\"type\":\"text\",\"part\":{\"text\":\"world\"}}\n";
        assert_eq!(parse_opencode_json(ok).unwrap(), "Hello\n\nworld");
        let err = "{\"type\":\"error\",\"error\":{\"data\":{\"message\":\"boom\"}}}\n";
        assert!(parse_opencode_json(err).is_err());
        assert_eq!(parse_opencode_json("not json\n").unwrap(), "");
    }

    #[test]
    fn pi_message_end_wins_over_deltas() {
        let s = "{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"delta\":\"par\"}}\n\
                 {\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"final answer\"}]}}\n\
                 {\"type\":\"agent_settled\",\"aborted\":false}\n";
        assert_eq!(parse_pi_json(s).unwrap(), "final answer");
        let d = "{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"delta\":\"abc\"}}\n";
        assert_eq!(parse_pi_json(d).unwrap(), "abc");
        assert_eq!(parse_pi_json("plain\n"), None);
    }

    #[test]
    fn labels_round_trip_and_args_split() {
        for id in [
            "opencode",
            "pi",
            "codex",
            "claude",
            "gemini",
            "antigravity",
            "openbot",
            "custom",
            "needle",
        ] {
            assert!(kind_labels().iter().any(|l| kind_id_for_label(l) == id) || id == "needle");
        }
        assert_eq!(kind_id_for_label("Needle 3 (built-in)"), "needle");
        assert_eq!(kind_id_for_label("Codex"), "codex");
        assert_eq!(kind_id_for_label("Claude Code"), "claude");
        assert_eq!(kind_id_for_label("Gemini"), "gemini");
        assert_eq!(kind_id_for_label("Gemini Antigravity"), "antigravity");
        assert_eq!(split_args("--agent build  --auto"), vec!["--agent", "build", "--auto"]);
        assert!(configured(&cfg("opencode")));
        assert!(configured(&cfg("pi")));
        assert!(configured(&cfg("codex")));
        assert!(configured(&cfg("claude")));
        assert!(configured(&cfg("gemini")));
        assert!(configured(&cfg("antigravity")));
        assert!(!configured(&cfg("custom")));
        assert!(!configured(&cfg("bogus")));
    }

    #[test]
    fn opencode_models_list_parsing() {
        let s = "anthropic/claude-opus-4-8\nopenai/gpt-5\n\n  groq/llama-3.3-70b  \nnot a model line\nanthropic/claude-opus-4-8\n";
        assert_eq!(
            parse_opencode_models(s),
            vec![
                "anthropic/claude-opus-4-8".to_string(),
                "openai/gpt-5".to_string(),
                "groq/llama-3.3-70b".to_string(),
            ]
        );
    }

    #[test]
    fn pi_models_list_parsing() {
        let s = "provider      model                                               context  max-out  thinking  images\n\
                 anthropic     claude-fable-5                                      1M       128K     yes       yes\n\
                 openai        gpt-5                                               400K     128K     yes       yes\n";
        assert_eq!(
            parse_pi_models(s),
            vec![
                "anthropic/claude-fable-5".to_string(),
                "openai/gpt-5".to_string(),
            ]
        );
    }

    #[test]
    fn codex_models_parsing_prefers_visible() {
        let s = "{\"models\":[{\"slug\":\"gpt-5-codex\",\"visibility\":\"list\"},{\"slug\":\"hidden-one\",\"visibility\":\"hide\"},{\"slug\":\"gpt-5\"}]}";
        assert_eq!(parse_codex_models(s), vec!["gpt-5-codex", "gpt-5"]);
    }

    #[test]
    fn antigravity_models_parsing() {
        let s = "Fetching available models...\nError: Please sign in\n";
        assert!(parse_antigravity_models(s).is_empty());
        assert_eq!(
            parse_antigravity_models("gemini-3-pro-preview\nclaude-sonnet-4-5\n"),
            vec!["gemini-3-pro-preview", "claude-sonnet-4-5"]
        );
    }

    #[test]
    fn stream_parser_opencode_events_tools_thinking_usage() {
        let mut p = Parser::new("opencode");
        let mut out = Vec::new();
        p.feed_line(r#"{"type":"step_start","sessionID":"ses_1"}"#, &mut out);
        p.feed_line(r#"{"type":"reasoning","sessionID":"ses_1","part":{"text":"thinking"}}"#, &mut out);
        p.feed_line(r#"{"type":"tool_use","sessionID":"ses_1","part":{"tool":"bash","callID":"c1","state":{"status":"running","input":{"command":"ls"}}}}"#, &mut out);
        p.feed_line(r#"{"type":"tool_use","sessionID":"ses_1","part":{"tool":"bash","callID":"c1","state":{"status":"completed","input":{"command":"ls"},"output":"a.txt"}}}"#, &mut out);
        p.feed_line(r#"{"type":"text","sessionID":"ses_1","part":{"text":"Done"}}"#, &mut out);
        p.feed_line(r#"{"type":"step_finish","sessionID":"ses_1","part":{"cost":0.01,"tokens":{"input":100,"output":5,"reasoning":3,"cache":{"read":10}}}}"#, &mut out);
        let outcome = p.finalize(true, "").unwrap();
        assert_eq!(outcome.text, "Done");
        assert_eq!(outcome.session_id.as_deref(), Some("ses_1"));
        assert_eq!(outcome.usage.input, 100);
        assert_eq!(outcome.usage.output, 5);
        assert_eq!(outcome.usage.cache_read, 10);
        assert!(out.iter().any(|e| matches!(e, HarnessEvent::Session(s) if s == "ses_1")));
        assert!(out.iter().any(|e| matches!(e, HarnessEvent::Thinking(t) if t == "thinking")));
        assert!(out.iter().filter(|e| matches!(e, HarnessEvent::ToolStart { .. })).count() == 1);
        assert!(out.iter().filter(|e| matches!(e, HarnessEvent::ToolEnd { .. })).count() == 1);
    }

    #[test]
    fn stream_parser_codex_events() {
        let mut p = Parser::new("codex");
        let mut out = Vec::new();
        p.feed_line(r#"{"type":"thread.started","thread_id":"t-1"}"#, &mut out);
        p.feed_line(r#"{"type":"item.started","item":{"id":"i1","type":"command_execution","command":"echo hi","status":"in_progress"}}"#, &mut out);
        p.feed_line(r#"{"type":"item.completed","item":{"id":"i1","type":"command_execution","command":"echo hi","aggregated_output":"hi\n","exit_code":0,"status":"completed"}}"#, &mut out);
        p.feed_line(r#"{"type":"item.completed","item":{"id":"i2","type":"agent_message","text":"Hi!"}}"#, &mut out);
        p.feed_line(r#"{"type":"turn.completed","usage":{"input_tokens":50,"output_tokens":4,"reasoning_output_tokens":7,"cached_input_tokens":20}}"#, &mut out);
        let outcome = p.finalize(true, "").unwrap();
        assert_eq!(outcome.text, "Hi!");
        assert_eq!(outcome.session_id.as_deref(), Some("t-1"));
        assert_eq!(outcome.usage.input, 50);
        assert_eq!(outcome.usage.output, 4);
        assert_eq!(outcome.usage.reasoning, 7);
        assert!(out.iter().any(|e| matches!(e, HarnessEvent::ToolStart { name, .. } if name == "bash")));
        assert!(out.iter().any(|e| matches!(e, HarnessEvent::ToolEnd { error: false, .. })));
    }

    #[test]
    fn stream_parser_claude_events() {
        let mut p = Parser::new("claude");
        let mut out = Vec::new();
        p.feed_line(r#"{"type":"system","subtype":"init","session_id":"s-9"}"#, &mut out);
        p.feed_line(r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"hmm"},{"type":"tool_use","id":"tu1","name":"Read","input":{"file_path":"a.txt"}}]}}"#, &mut out);
        p.feed_line(r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu1","content":"file text"}]}}"#, &mut out);
        p.feed_line(r#"{"type":"result","subtype":"success","session_id":"s-9","result":"Final answer","usage":{"input_tokens":30,"output_tokens":9,"cache_read_input_tokens":4},"total_cost_usd":0.02}"#, &mut out);
        let outcome = p.finalize(true, "").unwrap();
        assert_eq!(outcome.text, "Final answer");
        assert_eq!(outcome.session_id.as_deref(), Some("s-9"));
        assert_eq!(outcome.usage.input, 30);
        assert_eq!(outcome.usage.output, 9);
        assert_eq!(outcome.usage.cache_read, 4);
        assert!(out.iter().any(|e| matches!(e, HarnessEvent::Thinking(t) if t == "hmm")));
        assert!(out.iter().any(|e| matches!(e, HarnessEvent::ToolEnd { detail, .. } if detail == "file text")));
    }

    #[test]
    fn stream_parser_gemini_events() {
        let mut p = Parser::new("gemini");
        let mut out = Vec::new();
        p.feed_line(r#"{"type":"init","session_id":"g-1","model":"gemini-2.5-pro"}"#, &mut out);
        p.feed_line(r#"{"type":"message","role":"assistant","content":"Hel","delta":true}"#, &mut out);
        p.feed_line(r#"{"type":"message","role":"assistant","content":"lo","delta":true}"#, &mut out);
        p.feed_line(r#"{"type":"tool_use","tool_name":"run_shell_command","tool_id":"g1","parameters":{"command":"ls"}}"#, &mut out);
        p.feed_line(r#"{"type":"tool_result","tool_id":"g1","status":"success","output":"ok"}"#, &mut out);
        p.feed_line(r#"{"type":"result","status":"success","stats":{"models":{"gemini-2.5-pro":{"tokens":{"prompt":40,"candidates":6,"thoughts":2,"cached":3}}}}}"#, &mut out);
        let outcome = p.finalize(true, "").unwrap();
        assert_eq!(outcome.text, "Hello");
        assert_eq!(outcome.session_id.as_deref(), Some("g-1"));
        assert_eq!(outcome.usage.input, 40);
        assert_eq!(outcome.usage.output, 6);
        assert_eq!(outcome.usage.reasoning, 2);
        assert!(out.iter().any(|e| matches!(e, HarnessEvent::ToolStart { name, .. } if name == "run_shell_command")));
    }

    #[test]
    fn effective_workdir_falls_back_to_home() {
        let mut c = cfg("opencode");
        assert!(effective_workdir(&c).is_dir());
        c.workdir = home_dir_string();
        assert_eq!(effective_workdir(&c), PathBuf::from(home_dir_string()));
        c.workdir = "/definitely/not/a/real/dir".into();
        assert!(effective_workdir(&c).is_dir());
    }

    #[test]
    #[cfg(unix)]
    fn loop_guard_stops_repeated_tool_calls() {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(
            r#"i=0; while [ $i -lt 12 ]; do echo '{"type":"tool_use","part":{"tool":"bash","callID":"c1","state":{"status":"running","input":{"command":"ls"}}}}'; i=$((i+1)); sleep 0.05; done"#,
        );
        let mut events = 0usize;
        let res = run_stream_engine(
            "opencode",
            cmd,
            Duration::from_secs(10),
            &|| false,
            &mut |_| events += 1,
        );
        let err = format!("{:#}", res.err().expect("loop guard must abort"));
        assert!(err.contains("loop guard"), "unexpected error: {err}");
        assert!(events < 12, "stopped before the whole loop ran (events={events})");
    }

    #[test]
    fn chat_prompt_includes_memory_vision_and_commands() {
        let p = build_prompt(
            &cfg("opencode"),
            "open the site",
            &HarnessRunOpts {
                chat_mode: true,
                memory: "Likes tea".into(),
                transcript: "User: hi".into(),
                session_id: String::new(),
                cu_exe: "/usr/bin/quickstt".into(),
            },
        );
        assert!(p.contains("Likes tea"));
        assert!(p.contains("--cu screenshot"));
        assert!(p.contains("<quickstt-memory>"));
        assert!(p.contains("/compact"));
        assert!(p.contains("Conversation so far"));
    }
}
