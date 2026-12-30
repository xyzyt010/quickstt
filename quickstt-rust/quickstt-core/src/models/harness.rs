//! External agent harnesses (OpenCode / Pi / OpenBot / custom CLI) driven
//! from QuickSTT's voice-command path instead of the built-in Needle 3
//! assistant. The harness is the USER's own installed agent (own auth,
//! config and models) — QuickSTT only detects it, spawns it (or talks to
//! it over its local HTTP API), and speaks/pastes the result. Nothing is
//! bundled or redistributed.
//!
//! Routing: `orchestration::run_assistant_query_worker` tries the
//! configured harness before Needle 3; any pre-flight failure (not
//! configured / not found) falls back to Needle untouched. The dictation
//! cleanup path (`llm.rs`) is deliberately unaffected.

use anyhow::{Context, Result};
use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tracing::warn;

#[derive(Debug, Clone)]
pub struct HarnessConfig {
    /// "opencode" | "pi" | "openbot" | "custom"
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

/// Dropdown labels (index 0 = built-in Needle). Stable order — the UI
/// persists the selected index's id, not the label.
pub fn kind_labels() -> Vec<String> {
    vec![
        "Needle 3 (built-in)".into(),
        "OpenCode".into(),
        "Pi agent".into(),
        "OpenBot".into(),
        "Custom command".into(),
    ]
}

pub fn kind_id_for_label(label: &str) -> &'static str {
    match label {
        "OpenCode" => "opencode",
        "Pi agent" => "pi",
        "OpenBot" => "openbot",
        "Custom command" => "custom",
        _ => "needle",
    }
}

pub fn default_binary_for(kind: &str) -> &'static str {
    match kind {
        "opencode" => "opencode",
        "pi" => "pi",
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
        // Workdir always resolves (configured → home default), so only the
        // kind matters here; binary detection is `available()`'s job.
        "opencode" | "pi" => true,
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
        Err(format!("{} found but `--version` failed: {}", bin.display(), bin.display()))
    }
}

fn resolve_binary(cfg: &HarnessConfig) -> Option<PathBuf> {
    let explicit = cfg.binary.trim();
    if !explicit.is_empty() {
        let p = PathBuf::from(explicit);
        if p.exists() {
            return Some(p);
        }
        // A bare name given explicitly still resolves via PATH below.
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
    for dir in path_dirs() {
        if let Some(p) = candidate_in(&dir, name) {
            return Some(p);
        }
    }
    for dir in common_install_dirs() {
        if let Some(p) = candidate_in(&dir, name) {
            return Some(p);
        }
    }
    // Last resort: bare name (the OS loader may still find it).
    Some(PathBuf::from(name))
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
        out.push(home.join("scoop").join("shims"));
        #[cfg(target_os = "windows")]
        out.push(home.join("AppData").join("Roaming").join("npm"));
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
    let deadline = Instant::now() + Duration::from_secs(5);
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
    run_inner(cfg, prompt, &|| false)
}

/// Like `run`, but the harness subprocess is killed as soon as `cancelled`
/// reports true (chat-window Cancel: no point letting the agent keep
/// working on a dropped query).
pub fn run_with_cancel(
    cfg: &HarnessConfig,
    prompt: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<String> {
    run_inner(cfg, prompt, cancelled)
}

fn run_inner(cfg: &HarnessConfig, prompt: &str, cancelled: &dyn Fn() -> bool) -> Result<String> {
    let prompt = format!("{BRIEF_PREFIX}{prompt}");
    let prompt = prompt.as_str();
    match cfg.kind.as_str() {
        "opencode" => run_opencode(cfg, prompt, cancelled),
        "pi" => run_pi(cfg, prompt, cancelled),
        "custom" => run_custom(cfg, prompt, cancelled),
        "openbot" => run_openbot(cfg, prompt, cancelled),
        other => anyhow::bail!("unknown harness kind {other:?}"),
    }
}

/// Live model/agent listing for the harness model dropdown, straight from
/// the harness itself: `opencode models`, `pi --list-models`, or OpenBot's
/// `/v1/agents`. Custom commands have no listing (free-text entry).
pub fn list_models(cfg: &HarnessConfig) -> Result<Vec<String>> {
    match cfg.kind.as_str() {
        "opencode" => {
            let bin = resolve_binary(cfg).context("opencode not found")?;
            let mut cmd = Command::new(&bin);
            cmd.arg("models");
            let out = spawn_and_collect(cmd, Duration::from_secs(60))?;
            Ok(parse_opencode_models(&out.stdout))
        }
        "pi" => {
            let bin = resolve_binary(cfg).context("pi not found")?;
            let mut cmd = Command::new(&bin);
            cmd.arg("--list-models");
            let out = spawn_and_collect(cmd, Duration::from_secs(60))?;
            Ok(parse_pi_models(&out.stdout))
        }
        "openbot" => list_openbot_agents(),
        other => anyhow::bail!(
            "model listing is not supported for harness kind {other:?}"
        ),
    }
}

/// `opencode models` prints one `provider/model` per line.
fn parse_opencode_models(stdout: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in stdout.lines() {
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
        let mut cols = line.split_whitespace();
        let (Some(provider), Some(model)) = (cols.next(), cols.next()) else {
            continue;
        };
        if provider.eq_ignore_ascii_case("provider") {
            continue;
        }
        let entry = format!("{provider}/{model}");
        if !out.contains(&entry) {
            out.push(entry);
        }
    }
    out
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

fn spawn_and_collect(cmd: Command, timeout: Duration) -> Result<Spawned> {
    spawn_and_collect_inner(cmd, timeout, None)
}

fn spawn_and_collect_inner(
    mut cmd: Command,
    timeout: Duration,
    cancel: Option<&dyn Fn() -> bool>,
) -> Result<Spawned> {
    no_window(&mut cmd);
    // Own process group on Unix so kill_tree can signal the whole tree
    // (harness CLIs spawn grandchildren that would hold the stdout pipe).
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped());
    // stderr → log file (never null: a silent failure is undebuggable).
    let log_path = std::env::temp_dir().join("quickstt-harness-stderr.log");
    if let Ok(f) = std::fs::File::create(&log_path) {
        cmd.stderr(Stdio::from(f));
    } else {
        cmd.stderr(Stdio::piped());
    }
    let mut child = cmd.spawn().context("failed to spawn harness")?;
    let mut pipe = child.stdout.take().expect("stdout piped");
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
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
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => anyhow::bail!("waiting on harness failed: {e}"),
        }
    };
    let _ = reader.join();
    let bytes = rx.recv_timeout(Duration::from_secs(5)).unwrap_or_default();
    let _ = status;
    Ok(Spawned {
        status_success: child
            .try_wait()
            .ok()
            .flatten()
            .map(|s| s.success())
            .unwrap_or(false),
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
        let _ = Command::new("kill")
            .arg(pid.to_string())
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
            let tail: String = s.chars().rev().take(600).collect();
            tail.chars().rev().collect()
        }
        Err(_) => String::new(),
    }
}

fn run_opencode(cfg: &HarnessConfig, prompt: &str, cancelled: &dyn Fn() -> bool) -> Result<String> {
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
    cmd.args(cfg.extra_args());
    cmd.arg(prompt);
    // cwd is the harness's workspace — never pass OpenCode's --dir
    // (V1-only flag; V2 dropped it). Falls back to the home default.
    cmd.current_dir(effective_workdir(cfg));
    let out = spawn_and_collect_inner(cmd, cfg.timeout(), Some(cancelled))?;
    let text = parse_opencode_json(&out.stdout)?;
    if text.trim().is_empty() {
        let fallback = crate::models::llm::sanitize_model_output(&out.stdout);
        if !fallback.trim().is_empty() && !out.stdout.trim().starts_with('{') {
            return Ok(fallback);
        }
        anyhow::bail!(
            "OpenCode returned no text (exit ok={}). {}",
            out.status_success,
            stderr_tail()
        );
    }
    Ok(text)
}

/// NDJSON events from `opencode run --format json`: concat `part.text`
/// of every `type:"text"` event; an `type:"error"` event fails the turn.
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

fn run_pi(cfg: &HarnessConfig, prompt: &str, cancelled: &dyn Fn() -> bool) -> Result<String> {
    let bin = resolve_binary(cfg).context("pi not found")?;
    let mut cmd = Command::new(&bin);
    // `--print` (-p) is Pi's non-interactive "process the prompt and exit"
    // switch. Without it `pi --mode json <prompt>` starts the interactive
    // TUI and hangs until the harness timeout.
    cmd.arg("--print");
    cmd.arg("--mode").arg("json");
    if !cfg.model.trim().is_empty() {
        cmd.arg("--model").arg(cfg.model.trim());
    }
    if cfg.auto_approve {
        cmd.arg("--no-approve");
    }
    cmd.args(cfg.extra_args());
    // Pi has no `--` separator; a leading space keeps a dash-led prompt
    // from being parsed as a flag.
    let prompt = if prompt.starts_with('-') {
        format!(" {prompt}")
    } else {
        prompt.to_string()
    };
    cmd.arg(prompt);
    cmd.current_dir(effective_workdir(cfg));
    let out = spawn_and_collect_inner(cmd, cfg.timeout(), Some(cancelled))?;
    if let Some(text) = parse_pi_json(&out.stdout) {
        if !text.trim().is_empty() {
            return Ok(text);
        }
    }
    let plain = crate::models::llm::sanitize_model_output(&out.stdout);
    if !plain.trim().is_empty() && !out.stdout.trim().starts_with('{') {
        return Ok(plain);
    }
    anyhow::bail!(
        "Pi returned no text (exit ok={}). {}",
        out.status_success,
        stderr_tail()
    );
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

fn run_custom(cfg: &HarnessConfig, prompt: &str, cancelled: &dyn Fn() -> bool) -> Result<String> {
    let bin = resolve_binary(cfg).context("custom harness binary not found")?;
    let mut cmd = Command::new(&bin);
    cmd.args(cfg.extra_args());
    cmd.arg(prompt);
    cmd.current_dir(effective_workdir(cfg));
    let out = spawn_and_collect_inner(cmd, cfg.timeout(), Some(cancelled))?;
    let text = crate::models::llm::sanitize_model_output(&out.stdout);
    if text.trim().is_empty() {
        anyhow::bail!(
            "custom harness returned no text (exit ok={}). {}",
            out.status_success,
            stderr_tail()
        );
    }
    if !out.status_success {
        warn!("harness {} exited nonzero but produced text; using it", bin.display());
    }
    Ok(text)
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

fn run_openbot(cfg: &HarnessConfig, prompt: &str, cancelled: &dyn Fn() -> bool) -> Result<String> {
    let (base, token) = automation_files().context(
        "OpenBot local scripts are not enabled (OpenBot → enable Local scripts for an agent)",
    )?;
    let agent_f = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(cfg.timeout())
        .build();
    let auth = format!("Bearer {token}");
    // ureq is built without its `json` feature — string bodies + manual
    // serde_json parsing, same pattern as llm.rs.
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
    // Pick the agent: configured name/id wins, else the first agent.
    let agents: Value = get_json(&format!("{base}/v1/agents"))?;
    let list = agents.as_array().context("OpenBot: agents response is not a list")?;
    if list.is_empty() {
        anyhow::bail!("OpenBot has no agents configured");
    }
    // Pick the agent: the UI's model dropdown stores the choice in
    // `model` (the legacy `agent` field still wins when set), else first.
    let wanted_raw = cfg.agent.trim();
    let wanted_raw = if wanted_raw.is_empty() {
        cfg.model.trim()
    } else {
        wanted_raw
    };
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
    // Last chance before dispatching: a cancelled turn must not start
    // work in OpenBot (the poll loop checks at its top, but the POST
    // itself is one blocking call).
    if cancelled() {
        anyhow::bail!("harness cancelled");
    }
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
    let posted: Value =
        serde_json::from_str(&posted_text).context("OpenBot: bad post response")?;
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
                return Ok(answer);
            }
            "failed" | "interrupted" | "cancelled" => {
                let answer = delivery
                    .get("answer")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                anyhow::bail!("OpenBot delivery {status}: {answer}");
            }
            _ => {} // queued|starting|running|pending approvals — keep polling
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
        for id in ["opencode", "pi", "openbot", "custom", "needle"] {
            assert!(kind_labels().iter().any(|l| kind_id_for_label(l) == id) || id == "needle");
        }
        assert_eq!(kind_id_for_label("Needle 3 (built-in)"), "needle");
        assert_eq!(split_args("--agent build  --auto"), vec!["--agent", "build", "--auto"]);
        // Empty workdir defaults to home, so opencode/pi are configured
        // out of the box; custom still needs a binary.
        assert!(configured(&cfg("opencode")));
        assert!(configured(&cfg("pi")));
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
    fn effective_workdir_falls_back_to_home() {
        let mut c = cfg("opencode");
        assert!(effective_workdir(&c).is_dir());
        c.workdir = home_dir_string();
        assert_eq!(effective_workdir(&c), PathBuf::from(home_dir_string()));
        c.workdir = "/definitely/not/a/real/dir".into();
        assert!(effective_workdir(&c).is_dir());
    }
}
