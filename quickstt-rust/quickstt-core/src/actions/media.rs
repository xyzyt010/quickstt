//! Low-level browser detection, profile selection, window activation,
//! and YouTube / Spotify media resolution + playback.
//!
//! Browser preference ladder: Brave -> Chrome -> Firefox.
//! Profile metadata is parsed directly from Chromium `Local State` JSON
//! (`profile.info_cache`) and Firefox `profiles.ini` so the exact window &
//! user-selected profile opens immediately.

use crate::actions::{ActionOutcome, MediaCandidate};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tracing::{info, warn};

/// Supported browser identifiers in preference ladder order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BrowserKind {
    Brave,
    Chrome,
    Firefox,
}

impl BrowserKind {
    pub fn id(self) -> &'static str {
        match self {
            BrowserKind::Brave => "brave",
            BrowserKind::Chrome => "chrome",
            BrowserKind::Firefox => "firefox",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            BrowserKind::Brave => "Brave",
            BrowserKind::Chrome => "Chrome",
            BrowserKind::Firefox => "Firefox",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        let low = s.trim().to_lowercase();
        if low.contains("brave") {
            Some(BrowserKind::Brave)
        } else if low.contains("chrome") || low.contains("chromium") {
            Some(BrowserKind::Chrome)
        } else if low.contains("firefox") || low.contains("mozilla") {
            Some(BrowserKind::Firefox)
        } else {
            None
        }
    }
}

/// Discovered browser profile entry.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BrowserProfile {
    /// Directory/CLI identifier passed to the browser
    /// (e.g. `"Default"` / `"Profile 4"` for Chromium/Brave, profile Name for Firefox).
    pub id: String,
    /// Human-readable label shown in Setup & Settings UI.
    pub label: String,
    pub is_default: bool,
}

/// Detected installed browser plus its available profiles.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DetectedBrowser {
    pub kind: BrowserKind,
    pub exe_path: PathBuf,
    pub profiles: Vec<BrowserProfile>,
}

/// Browser & profile configuration passed in from `Settings`.
#[derive(Debug, Clone, Default)]
pub struct MediaPrefs {
    /// `"auto"`, `"brave"`, `"chrome"`, `"firefox"`
    pub browser_pref: String,
    pub brave_profile: String,
    pub chrome_profile: String,
    pub firefox_profile: String,
}

impl MediaPrefs {
    pub fn profile_for(&self, kind: BrowserKind) -> Option<&str> {
        let raw = match kind {
            BrowserKind::Brave => self.brave_profile.as_str(),
            BrowserKind::Chrome => self.chrome_profile.as_str(),
            BrowserKind::Firefox => self.firefox_profile.as_str(),
        };
        let t = raw.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("auto") {
            None
        } else {
            Some(t)
        }
    }
}

// ── Browser & Profile Detection ──────────────────────────────────────────────

/// Parse Chromium / Brave `Local State` JSON to list profiles.
pub fn parse_chromium_local_state(json_text: &str) -> Vec<BrowserProfile> {
    let mut out = Vec::new();
    let Ok(val) = serde_json::from_str::<serde_json::Value>(json_text) else {
        return out;
    };
    let Some(cache) = val
        .get("profile")
        .and_then(|p| p.get("info_cache"))
        .and_then(|c| c.as_object())
    else {
        return out;
    };
    for (dir_name, meta) in cache {
        let name = meta
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let gaia = meta
            .get("gaia_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let label = match (name.is_empty(), gaia.is_empty()) {
            (false, false) if !name.eq_ignore_ascii_case(gaia) => format!("{name} ({gaia})"),
            (false, _) => name.to_string(),
            (true, false) => gaia.to_string(),
            (true, true) => dir_name.clone(),
        };
        out.push(BrowserProfile {
            is_default: dir_name == "Default",
            id: dir_name.clone(),
            label,
        });
    }
    out.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
    });
    out
}

/// Parse Firefox `profiles.ini` to extract selectable user profiles.
pub fn parse_firefox_profiles_ini(ini_text: &str) -> Vec<BrowserProfile> {
    let mut out = Vec::new();
    let mut in_profile = false;
    let mut name: Option<String> = None;
    let mut is_default = false;
    let mut is_bg_task = false;

    let flush = |out: &mut Vec<BrowserProfile>, name: &mut Option<String>, def: &mut bool, bg: &mut bool| {
        if let Some(n) = name.take() {
            if !*bg && !n.trim().is_empty() {
                out.push(BrowserProfile {
                    id: n.clone(),
                    label: n,
                    is_default: *def,
                });
            }
        }
        *def = false;
        *bg = false;
    };

    for raw in ini_text.lines() {
        let line = raw.trim();
        if line.starts_with('[') && line.ends_with(']') {
            if in_profile {
                flush(&mut out, &mut name, &mut is_default, &mut is_bg_task);
            }
            let sec = &line[1..line.len() - 1];
            in_profile = sec.starts_with("Profile");
            if sec.starts_with("BackgroundTasks") {
                in_profile = false;
            }
            continue;
        }
        if !in_profile {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "Name" => name = Some(v.trim().to_string()),
                "Default" => is_default = v.trim() == "1",
                "Path" if v.contains("BackgroundTask") => is_bg_task = true,
                _ => {}
            }
        }
    }
    if in_profile {
        flush(&mut out, &mut name, &mut is_default, &mut is_bg_task);
    }
    out.sort_by(|a, b| b.is_default.cmp(&a.is_default).then(a.label.cmp(&b.label)));
    out
}

fn read_chromium_profiles(user_data_dirs: &[PathBuf]) -> Vec<BrowserProfile> {
    for dir in user_data_dirs {
        let ls = dir.join("Local State");
        if ls.exists() {
            if let Ok(txt) = std::fs::read_to_string(&ls) {
                let profiles = parse_chromium_local_state(&txt);
                if !profiles.is_empty() {
                    return profiles;
                }
            }
        }
    }
    vec![BrowserProfile {
        id: "Default".into(),
        label: "Default".into(),
        is_default: true,
    }]
}

fn read_firefox_profiles(ini_paths: &[PathBuf]) -> Vec<BrowserProfile> {
    for p in ini_paths {
        if p.exists() {
            if let Ok(txt) = std::fs::read_to_string(p) {
                let profiles = parse_firefox_profiles_ini(&txt);
                if !profiles.is_empty() {
                    return profiles;
                }
            }
        }
    }
    Vec::new()
}

/// Discover installed browsers (in preference order: Brave -> Chrome -> Firefox)
/// together with their configured OS user profiles (30s in-memory cache so hot-path
/// assistant commands skip filesystem/PATH scans).
pub fn detect_browsers_cached() -> Vec<DetectedBrowser> {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<Option<(std::time::Instant, Vec<DetectedBrowser>)>>> =
        OnceLock::new();
    let lock = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(g) = lock.lock() {
        if let Some((at, list)) = g.as_ref() {
            if at.elapsed() < std::time::Duration::from_secs(30) {
                return list.clone();
            }
        }
    }
    let fresh = detect_browsers_with_profiles();
    if let Ok(mut g) = lock.lock() {
        *g = Some((std::time::Instant::now(), fresh.clone()));
    }
    fresh
}

/// Fast (<0.1ms when cached) check verifying a compatible browser is installed.
pub fn precheck_media_browser(
    spoken_browser: Option<&str>,
    prefs: &MediaPrefs,
) -> Result<BrowserKind> {
    let detected = detect_browsers_cached();
    let (browser, _) = select_browser(&detected, spoken_browser, prefs)?;
    Ok(browser.kind)
}

/// Discover installed browsers (in preference order: Brave -> Chrome -> Firefox)
/// together with their configured OS user profiles.
pub fn detect_browsers_with_profiles() -> Vec<DetectedBrowser> {
    let mut found = Vec::new();

    #[cfg(target_os = "windows")]
    {
        let local = dirs::data_local_dir().unwrap_or_default();
        let roaming = dirs::config_dir().unwrap_or_default();

        let brave_exes = [
            PathBuf::from(r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe"),
            PathBuf::from(r"C:\Program Files (x86)\BraveSoftware\Brave-Browser\Application\brave.exe"),
            local.join(r"BraveSoftware\Brave-Browser\Application\brave.exe"),
        ];
        if let Some(exe) = brave_exes.into_iter().find(|p| p.exists()) {
            let profiles = read_chromium_profiles(&[local.join(r"BraveSoftware\Brave-Browser\User Data")]);
            found.push(DetectedBrowser { kind: BrowserKind::Brave, exe_path: exe, profiles });
        }

        let chrome_exes = [
            PathBuf::from(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            PathBuf::from(r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"),
            local.join(r"Google\Chrome\Application\chrome.exe"),
        ];
        if let Some(exe) = chrome_exes.into_iter().find(|p| p.exists()) {
            let profiles = read_chromium_profiles(&[local.join(r"Google\Chrome\User Data")]);
            found.push(DetectedBrowser { kind: BrowserKind::Chrome, exe_path: exe, profiles });
        }

        let ff_exes = [
            PathBuf::from(r"C:\Program Files\Mozilla Firefox\firefox.exe"),
            PathBuf::from(r"C:\Program Files (x86)\Mozilla Firefox\firefox.exe"),
        ];
        if let Some(exe) = ff_exes.into_iter().find(|p| p.exists()) {
            let profiles = read_firefox_profiles(&[roaming.join(r"Mozilla\Firefox\profiles.ini")]);
            found.push(DetectedBrowser { kind: BrowserKind::Firefox, exe_path: exe, profiles });
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let home = std::env::var("HOME").map(PathBuf::from).unwrap_or_default();
        let cfg = dirs::config_dir().unwrap_or_else(|| home.join(".config"));

        let which_any = |bins: &[&str]| -> Option<PathBuf> {
            for b in bins {
                if let Ok(o) = Command::new("which").arg(b).output() {
                    if o.status.success() {
                        let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
                        if !p.is_empty() {
                            return Some(PathBuf::from(p));
                        }
                    }
                }
            }
            None
        };

        if let Some(exe) = which_any(&["brave-browser", "brave", "com.brave.Browser"]) {
            let profiles = read_chromium_profiles(&[cfg.join("BraveSoftware/Brave-Browser")]);
            found.push(DetectedBrowser { kind: BrowserKind::Brave, exe_path: exe, profiles });
        }
        if let Some(exe) = which_any(&["google-chrome", "google-chrome-stable", "chromium-browser", "chromium"]) {
            let profiles = read_chromium_profiles(&[cfg.join("google-chrome"), cfg.join("chromium")]);
            found.push(DetectedBrowser { kind: BrowserKind::Chrome, exe_path: exe, profiles });
        }
        if let Some(exe) = which_any(&["firefox"]) {
            let profiles = read_firefox_profiles(&[
                cfg.join("mozilla/firefox/profiles.ini"),
                home.join(".mozilla/firefox/profiles.ini"),
            ]);
            found.push(DetectedBrowser { kind: BrowserKind::Firefox, exe_path: exe, profiles });
        }
    }

    found
}

/// Select the target browser and profile using:
/// 1) explicit spoken override, else
/// 2) user preference setting, else
/// 3) default preference ladder: Brave -> Chrome -> Firefox.
pub fn select_browser(
    detected: &[DetectedBrowser],
    spoken_override: Option<&str>,
    prefs: &MediaPrefs,
) -> Result<(DetectedBrowser, Option<String>)> {
    if detected.is_empty() {
        anyhow::bail!("No supported browser found (Brave, Chrome, or Firefox).");
    }

    let chosen = spoken_override
        .and_then(BrowserKind::from_str)
        .and_then(|k| detected.iter().find(|b| b.kind == k))
        .or_else(|| {
            BrowserKind::from_str(&prefs.browser_pref)
                .and_then(|k| detected.iter().find(|b| b.kind == k))
        })
        .unwrap_or(&detected[0]);

    let profile = prefs.profile_for(chosen.kind).map(|s| s.to_string());
    Ok((chosen.clone(), profile))
}

// ── YouTube & Spotify Search Resolvers ───────────────────────────────────────

/// Parse human-readable YouTube view strings like `"2,121,164,517 views"`, `"1.5M views"`, `"420K views"`.
pub fn parse_youtube_views(text: &str) -> u64 {
    let lower = text.trim().to_lowercase();
    let num_part = lower
        .split_whitespace()
        .next()
        .unwrap_or("")
        .replace(',', "");
    if let Some(v) = num_part.strip_suffix('b') {
        return (v.parse::<f64>().unwrap_or(0.0) * 1_000_000_000.0) as u64;
    }
    if let Some(v) = num_part.strip_suffix('m') {
        return (v.parse::<f64>().unwrap_or(0.0) * 1_000_000.0) as u64;
    }
    if let Some(v) = num_part.strip_suffix('k') {
        return (v.parse::<f64>().unwrap_or(0.0) * 1_000.0) as u64;
    }
    num_part.parse::<u64>().unwrap_or(0)
}

#[derive(Debug, Clone)]
struct YtHit {
    video_id: String,
    title: String,
    views_text: String,
    views: u64,
    duration: String,
}

fn collect_video_renderers(val: &serde_json::Value, out: &mut Vec<YtHit>) {
    match val {
        serde_json::Value::Object(map) => {
            if let Some(vr) = map.get("videoRenderer").and_then(|v| v.as_object()) {
                let vid = vr
                    .get("videoId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if vid.len() == 11 {
                    let title = vr
                        .get("title")
                        .and_then(|t| t.get("runs"))
                        .and_then(|r| r.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|x| x.get("text").and_then(|t| t.as_str()))
                                .collect::<String>()
                        })
                        .unwrap_or_else(|| "Video".to_string());
                    let views_text = vr
                        .get("viewCountText")
                        .and_then(|v| v.get("simpleText"))
                        .and_then(|s| s.as_str())
                        .unwrap_or("")
                        .to_string();
                    let duration = vr
                        .get("lengthText")
                        .and_then(|v| v.get("simpleText"))
                        .and_then(|s| s.as_str())
                        .unwrap_or("")
                        .to_string();
                    let views = parse_youtube_views(&views_text);
                    out.push(YtHit {
                        video_id: vid,
                        title,
                        views_text,
                        views,
                        duration,
                    });
                }
            } else {
                for v in map.values() {
                    if out.len() >= 15 {
                        break;
                    }
                    collect_video_renderers(v, out);
                }
            }
        }
        serde_json::Value::Array(arr) => {
            for v in arr {
                if out.len() >= 15 {
                    break;
                }
                collect_video_renderers(v, out);
            }
        }
        _ => {}
    }
}

/// Extract ordered `MediaCandidate` results from YouTube InnerTube JSON.
pub fn extract_youtube_candidates_from_json(json_str: &str) -> Vec<MediaCandidate> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(json_str) else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    collect_video_renderers(&val, &mut hits);
    // Keep relevance order primarily, but if the #2 or #3 top hit has massively higher
    // views (e.g. an official MV vs a reaction upload at #1), bubble the highest-view
    // video among the top 3 to the front when views are known.
    let top_n = hits.len().min(3);
    if top_n > 1 {
        let best_idx = (0..top_n)
            .max_by_key(|&i| hits[i].views)
            .unwrap_or(0);
        if best_idx > 0 && hits[best_idx].views > hits[0].views.saturating_mul(2) {
            hits.swap(0, best_idx);
        }
    }
    hits.into_iter()
        .take(5)
        .map(|h| {
            let mut sub_parts = Vec::new();
            if !h.views_text.is_empty() {
                sub_parts.push(h.views_text);
            }
            if !h.duration.is_empty() {
                sub_parts.push(h.duration);
            }
            MediaCandidate {
                title: h.title,
                url: format!("https://www.youtube.com/watch?v={}", h.video_id),
                subtitle: sub_parts.join(" • "),
                platform: "youtube".to_string(),
            }
        })
        .collect()
}

/// Search YouTube via InnerTube (`WEB` client) and return top candidates (most popular first).
pub fn search_youtube(query: &str) -> Result<Vec<MediaCandidate>> {
    let body = serde_json::json!({
        "context": {
            "client": {
                "clientName": "WEB",
                "clientVersion": "2.20241101.00.00",
                "hl": "en",
                "gl": "US"
            }
        },
        "query": query
    });

    let resp = ureq::post("https://www.youtube.com/youtubei/v1/search")
        .set("Content-Type", "application/json")
        .set(
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        )
        .timeout(std::time::Duration::from_secs(8))
        .send_string(&body.to_string())
        .context("YouTube search request failed")?;

    let text = resp.into_string().context("Failed to read YouTube response")?;
    let cands = extract_youtube_candidates_from_json(&text);
    if cands.is_empty() {
        anyhow::bail!("No YouTube videos found for '{}'", query);
    }
    info!(
        "YouTube top hit for '{}': {} ({})",
        query, cands[0].title, cands[0].url
    );
    Ok(cands)
}

/// Resolve direct Spotify track URL (`open.spotify.com/track/<id>`) without login or API keys.
fn search_spotify(query: &str) -> Vec<MediaCandidate> {
    let q = urlencoding(&format!("site:open.spotify.com/track {}", query));
    let search_url = format!("https://html.duckduckgo.com/html/?q={}", q);
    let mut out = Vec::new();
    let mut seen = Vec::new();

    if let Ok(resp) = ureq::get(&search_url)
        .set(
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        )
        .timeout(std::time::Duration::from_secs(7))
        .call()
    {
        if let Ok(html) = resp.into_string() {
            let needle = "open.spotify.com/track/";
            let mut rest = html.as_str();
            while let Some(pos) = rest.find(needle) {
                let after = &rest[pos + needle.len()..];
                let id: String = after
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric())
                    .collect();
                if id.len() == 22 && !seen.contains(&id) {
                    seen.push(id.clone());
                    let track_url = format!("https://open.spotify.com/track/{}", id);
                    // Grab nice title via Spotify oEmbed for the first hit.
                    let title = if out.is_empty() {
                        fetch_spotify_oembed_title(&track_url).unwrap_or_else(|| query.to_string())
                    } else {
                        format!("{query} (Spotify track)")
                    };
                    out.push(MediaCandidate {
                        title,
                        url: track_url,
                        subtitle: "Spotify".to_string(),
                        platform: "spotify".to_string(),
                    });
                    if out.len() >= 3 {
                        break;
                    }
                }
                rest = &rest[pos + needle.len()..];
            }
        }
    }
    out
}

fn fetch_spotify_oembed_title(track_url: &str) -> Option<String> {
    let url = format!("https://open.spotify.com/oembed?url={}", urlencoding(track_url));
    let resp = ureq::get(&url)
        .set("User-Agent", "Mozilla/5.0")
        .timeout(std::time::Duration::from_secs(4))
        .call()
        .ok()?;
    let json: serde_json::Value = serde_json::from_str(&resp.into_string().ok()?).ok()?;
    json.get("title").and_then(|v| v.as_str()).map(|s| s.to_string())
}

// ── OS-Level Browser Launch + Window Focus ───────────────────────────────────

/// Launch a URL in the selected browser + profile and focus the browser window at OS level.
pub fn open_url_in_browser(
    browser: &DetectedBrowser,
    profile: Option<&str>,
    url: &str,
) -> Result<()> {
    info!(
        "Launching {} (profile={:?}) -> {}",
        browser.kind.display_name(),
        profile,
        url
    );

    let mut cmd = Command::new(&browser.exe_path);
    match browser.kind {
        BrowserKind::Brave | BrowserKind::Chrome => {
            if let Some(prof) = profile {
                cmd.arg(format!("--profile-directory={}", prof));
            }
            cmd.arg(url);
        }
        BrowserKind::Firefox => {
            if let Some(prof) = profile {
                cmd.args(["-P", prof]);
            }
            cmd.args(["--new-tab", url]);
        }
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| {
            format!(
                "Failed to launch {} ({})",
                browser.kind.display_name(),
                browser.exe_path.display()
            )
        })?;

    // Ensure the target browser window is shown and brought to the foreground.
    focus_browser_window(browser.kind, &browser.exe_path);
    Ok(())
}

#[cfg(target_os = "windows")]
fn focus_browser_window(kind: BrowserKind, exe_path: &Path) {
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, EnumWindows, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible, SetForegroundWindow, ShowWindow, ASFW_ANY, SW_RESTORE, SW_SHOW,
    };

    let exe_name = exe_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(match kind {
            BrowserKind::Brave => "brave.exe",
            BrowserKind::Chrome => "chrome.exe",
            BrowserKind::Firefox => "firefox.exe",
        })
        .to_lowercase();

    struct SearchCtx {
        target_exe: String,
        found: Option<HWND>,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut SearchCtx);
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return BOOL(1);
        }
        if let Ok(proc_h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            let mut buf = [0u16; 260];
            let mut len = buf.len() as u32;
            if QueryFullProcessImageNameW(
                proc_h,
                PROCESS_NAME_WIN32,
                windows::core::PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
            .is_ok()
            {
                let full = String::from_utf16_lossy(&buf[..len as usize]).to_lowercase();
                if full.ends_with(&ctx.target_exe) {
                    ctx.found = Some(hwnd);
                    let _ = windows::Win32::Foundation::CloseHandle(proc_h);
                    return BOOL(0);
                }
            }
            let _ = windows::Win32::Foundation::CloseHandle(proc_h);
        }
        BOOL(1)
    }

    // Give newly-created tabs/windows a moment to register before focusing.
    for _ in 0..8 {
        std::thread::sleep(std::time::Duration::from_millis(90));
        let mut ctx = SearchCtx {
            target_exe: exe_name.clone(),
            found: None,
        };
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = EnumWindows(Some(enum_cb), LPARAM(&mut ctx as *mut SearchCtx as isize));
            if let Some(hwnd) = ctx.found {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                } else {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                }
                let _ = SetForegroundWindow(hwnd);
                return;
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn focus_browser_window(kind: BrowserKind, _exe_path: &Path) {
    let classes: &[&str] = match kind {
        BrowserKind::Brave => &["brave-browser", "Brave-browser"],
        BrowserKind::Chrome => &["google-chrome", "Google-chrome"],
        BrowserKind::Firefox => &["firefox", "Navigator"],
    };
    std::thread::sleep(std::time::Duration::from_millis(350));
    for cls in classes {
        if let Ok(out) = Command::new("xdotool")
            .args(["search", "--onlyvisible", "--class", cls])
            .output()
        {
            if out.status.success() {
                if let Some(wid) = String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .last()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    let _ = Command::new("xdotool")
                        .args(["windowactivate", &wid])
                        .output();
                    return;
                }
            }
        }
    }
    for cls in classes {
        if let Ok(st) = Command::new("wmctrl").args(["-xa", cls]).status() {
            if st.success() {
                return;
            }
        }
    }
}

/// Open a URL, a bare domain, or a web search in the selected browser/profile.
/// Covers spoken "open <site>" / "go to <site>" / "search for <text>".
pub fn open_web_target(
    target: &str,
    spoken_browser: Option<&str>,
    prefs: &MediaPrefs,
) -> Result<ActionOutcome> {
    let detected = detect_browsers_cached();
    let (browser, profile) = select_browser(&detected, spoken_browser, prefs)?;
    let raw = target.trim();
    if raw.is_empty() {
        anyhow::bail!("empty URL");
    }
    let lower = raw.to_lowercase();
    let url = if lower.starts_with("http://") || lower.starts_with("https://") {
        raw.to_string()
    } else if lower.starts_with("www.") || (!raw.contains(char::is_whitespace) && raw.contains('.')) {
        format!("https://{raw}")
    } else {
        format!("https://www.google.com/search?q={}", urlencoding(raw))
    };
    open_url_in_browser(&browser, profile.as_deref(), &url)?;
    Ok(ActionOutcome::ok(format!(
        "Opening {} in {}.",
        raw,
        browser.kind.display_name()
    )))
}

/// Play media on YouTube, Spotify or Simplex according to browser preference ladder & profile prefs.
pub fn play_media(
    query: &str,
    platform: &str,
    spoken_browser: Option<&str>,
    show_options: bool,
    prefs: &MediaPrefs,
) -> Result<ActionOutcome> {
    let detected = detect_browsers_cached();
    let (browser, profile) = select_browser(&detected, spoken_browser, prefs)?;
    let platform_lower = normalize_platform(platform);

    match platform_lower.as_str() {
        "youtube" => match search_youtube(query) {
            Ok(cands) => {
                if show_options && cands.len() > 1 {
                    let top_titles: Vec<String> = cands
                        .iter()
                        .take(3)
                        .enumerate()
                        .map(|(i, c)| format!("{}: {}", i + 1, c.title))
                        .collect();
                    let msg = format!(
                        "I found these on YouTube. {} Say option 1, 2, or 3 to play.",
                        top_titles.join(". ")
                    );
                    return Ok(ActionOutcome::with_options(msg, cands));
                }
                let pick = &cands[0];
                open_url_in_browser(&browser, profile.as_deref(), &pick.url)?;
                Ok(ActionOutcome::with_options(
                    format!(
                        "Playing {} on YouTube in {}.",
                        pick.title,
                        browser.kind.display_name()
                    ),
                    cands,
                ))
            }
            Err(e) => {
                warn!("YouTube InnerTube lookup failed ({e}), opening search page");
                let search_url = format!(
                    "https://www.youtube.com/results?search_query={}",
                    urlencoding(query)
                );
                open_url_in_browser(&browser, profile.as_deref(), &search_url)?;
                Ok(ActionOutcome::ok(format!(
                    "Searching {} on YouTube in {}.",
                    query,
                    browser.kind.display_name()
                )))
            }
        },
        "spotify" => {
            let cands = search_spotify(query);
            if show_options && cands.len() > 1 {
                let top_titles: Vec<String> = cands
                    .iter()
                    .take(3)
                    .enumerate()
                    .map(|(i, c)| format!("{}: {}", i + 1, c.title))
                    .collect();
                let msg = format!(
                    "I found these on Spotify. {} Say option 1, 2, or 3 to play.",
                    top_titles.join(". ")
                );
                return Ok(ActionOutcome::with_options(msg, cands));
            }
            if let Some(pick) = cands.first() {
                open_url_in_browser(&browser, profile.as_deref(), &pick.url)?;
                Ok(ActionOutcome::with_options(
                    format!(
                        "Playing {} on Spotify in {}.",
                        pick.title,
                        browser.kind.display_name()
                    ),
                    cands,
                ))
            } else {
                let search_url = format!("https://open.spotify.com/search/{}", urlencoding(query));
                open_url_in_browser(&browser, profile.as_deref(), &search_url)?;
                Ok(ActionOutcome::ok(format!(
                    "Searching {} on Spotify in {}.",
                    query,
                    browser.kind.display_name()
                )))
            }
        }
        "simplex" => {
            // The user's own streaming site (HTTPS). Search its public TMDB
            // proxy, rank the hits against what was asked, and open the
            // site's own /watch page so playback happens in its official
            // player (it resolves the torrent itself) instead of us handling
            // magnets.
            match search_simplex(query) {
                Ok(cands) => {
                    if show_options && cands.len() > 1 {
                        let top_titles: Vec<String> = cands
                            .iter()
                            .take(3)
                            .enumerate()
                            .map(|(i, c)| format!("{}: {}", i + 1, c.title))
                            .collect();
                        let msg = format!(
                            "I found these on Simplex. {} Say option 1, 2, or 3 to play.",
                            top_titles.join(". ")
                        );
                        return Ok(ActionOutcome::with_options(msg, cands));
                    }
                    let pick = &cands[0];
                    open_url_in_browser(&browser, profile.as_deref(), &pick.url)?;
                    Ok(ActionOutcome::with_options(
                        format!(
                            "Playing {} on Simplex in {}.",
                            pick.title,
                            browser.kind.display_name()
                        ),
                        cands,
                    ))
                }
                Err(e) => {
                    warn!("Simplex lookup failed ({e}), opening its search page");
                    let search_url = format!("{SIMPLEX_BASE}/search?q={}", urlencoding(query));
                    open_url_in_browser(&browser, profile.as_deref(), &search_url)?;
                    Ok(ActionOutcome::ok(format!(
                        "Searching {} on Simplex in {}.",
                        query,
                        browser.kind.display_name()
                    )))
                }
            }
        }
        other => anyhow::bail!("Unsupported media platform: {other}"),
    }
}

/// Map spoken / model-provided platform names onto the three real backends.
/// "simple x", "simplex.tv" or a URL all mean Simplex.
pub fn normalize_platform(platform: &str) -> String {
    let p = platform.trim().to_lowercase();
    if p.contains("simplex") || p == "simple x" || p == "simple-x" || p.contains("yellod") {
        "simplex".to_string()
    } else if p.contains("spotify") {
        "spotify".to_string()
    } else if p.contains("youtube") || p == "yt" {
        "youtube".to_string()
    } else {
        p
    }
}

// ── Simplex (self-hosted streaming site) ──
/// Base URL of the Simplex deployment. HTTPS only: its read API is public
/// over TLS and playback stays inside the site's own player.
pub const SIMPLEX_BASE: &str = "https://simplex.yellod.dpdns.org";

/// One catalog hit from Simplex's `/api/media/search` (a TMDB result).
#[derive(Debug, Clone, PartialEq)]
pub struct SimplexHit {
    pub tmdb_id: u64,
    pub title: String,
    pub year: u32,
    /// "movie" or "tv" (people are filtered out).
    pub media_type: String,
    pub popularity: f64,
    pub vote_average: f64,
    pub vote_count: u64,
}

impl SimplexHit {
    /// The site's own watch page; its player resolves and streams the media.
    pub fn watch_url(&self) -> String {
        if self.media_type == "tv" {
            format!("{}/watch/{}?type=tv&s=1&e=1", SIMPLEX_BASE, self.tmdb_id)
        } else {
            format!("{}/watch/{}?type=movie", SIMPLEX_BASE, self.tmdb_id)
        }
    }

    pub fn display(&self) -> String {
        if self.year > 0 {
            format!("{} ({})", self.title, self.year)
        } else {
            self.title.clone()
        }
    }
}

/// Parse the `{ "results": [ … ] }` payload. Missing fields are tolerated
/// (TMDB rows differ between movies and shows); persons are dropped.
pub fn parse_simplex_results(json: &str) -> Vec<SimplexHit> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let Some(arr) = v.get("results").and_then(|r| r.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let media_type = item
            .get("media_type")
            .and_then(|m| m.as_str())
            .unwrap_or("movie");
        if media_type == "person" {
            continue;
        }
        let Some(id) = item.get("id").and_then(|i| i.as_u64()) else {
            continue;
        };
        let title = item
            .get("title")
            .or_else(|| item.get("name"))
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if title.is_empty() {
            continue;
        }
        let date = item
            .get("release_date")
            .or_else(|| item.get("first_air_date"))
            .and_then(|d| d.as_str())
            .unwrap_or("");
        let year = date
            .get(0..4)
            .and_then(|y| y.parse::<u32>().ok())
            .unwrap_or(0);
        out.push(SimplexHit {
            tmdb_id: id,
            title,
            year,
            media_type: if media_type == "tv" { "tv" } else { "movie" }.to_string(),
            popularity: item.get("popularity").and_then(|p| p.as_f64()).unwrap_or(0.0),
            vote_average: item
                .get("vote_average")
                .and_then(|p| p.as_f64())
                .unwrap_or(0.0),
            vote_count: item
                .get("vote_count")
                .and_then(|p| p.as_u64())
                .unwrap_or(0),
        });
    }
    out
}

/// Lowercase, drop punctuation, collapse spaces: "The Matrix!" == "the matrix".
fn norm_title(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_space = true;
    for c in s.chars() {
        if c.is_alphanumeric() {
            for lc in c.to_lowercase() {
                out.push(lc);
            }
            last_space = false;
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    out.trim().to_string()
}

/// Relevance first (exact title, then prefix, then contained), popularity
/// breaking ties inside a tier. A weak match never outranks an exact one just
/// because TMDB likes it more.
pub fn rank_simplex(query: &str, hits: Vec<SimplexHit>) -> Vec<SimplexHit> {
    let q = norm_title(query);
    let tier = |h: &SimplexHit| -> u8 {
        let t = norm_title(&h.title);
        if q.is_empty() {
            return 0;
        }
        if t == q {
            3
        } else if t.starts_with(&q) {
            2
        } else if t.contains(&q) || q.contains(&t) {
            1
        } else {
            0
        }
    };
    let mut hits = hits;
    hits.sort_by(|a, b| {
        let ta = tier(a);
        let tb = tier(b);
        tb.cmp(&ta)
            .then_with(|| b.popularity.partial_cmp(&a.popularity).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| b.vote_count.cmp(&a.vote_count))
    });
    hits
}

/// Query the Simplex catalog and return best-match-first candidates.
pub fn search_simplex(query: &str) -> Result<Vec<MediaCandidate>> {
    let url = format!("{SIMPLEX_BASE}/api/media/search?q={}", urlencoding(query));
    let resp = ureq::get(&url)
        .set(
            "User-Agent",
            "QuickSTT/2.0 (+https://github.com/xyzyt010/quickstt)",
        )
        .timeout(std::time::Duration::from_secs(8))
        .call()
        .context("Simplex search request failed")?;
    let text = resp.into_string().context("Failed to read Simplex response")?;
    let ranked = rank_simplex(query, parse_simplex_results(&text));
    if ranked.is_empty() {
        anyhow::bail!("No Simplex results for '{}'", query);
    }
    info!(
        "Simplex top hit for '{}': {} ({})",
        query,
        ranked[0].display(),
        ranked[0].watch_url()
    );
    Ok(ranked
        .into_iter()
        .take(5)
        .map(|h| MediaCandidate {
            title: h.display(),
            url: h.watch_url(),
            subtitle: format!(
                "{} • {:.1}★",
                if h.media_type == "tv" { "TV" } else { "Movie" },
                h.vote_average
            ),
            platform: "simplex".to_string(),
        })
        .collect())
}

/// Open a specific candidate from a previously returned options list.
pub fn open_candidate(
    candidate: &MediaCandidate,
    spoken_browser: Option<&str>,
    prefs: &MediaPrefs,
) -> Result<ActionOutcome> {
    let detected = detect_browsers_cached();
    let (browser, profile) = select_browser(&detected, spoken_browser, prefs)?;
    open_url_in_browser(&browser, profile.as_deref(), &candidate.url)?;
    Ok(ActionOutcome::ok(format!(
        "Playing {} in {}.",
        candidate.title,
        browser.kind.display_name()
    )))
}

/// Percent-encode a query string cleanly.
pub fn urlencoding(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => {
                out.push('%');
                out.push(char::from(b"0123456789ABCDEF"[(b >> 4) as usize]));
                out.push(char::from(b"0123456789ABCDEF"[(b & 0x0F) as usize]));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simplex_results_are_parsed_and_people_dropped() {
        let json = r#"{"results":[
            {"id":603,"title":"The Matrix","media_type":"movie","popularity":40.6,
             "release_date":"1999-03-31","vote_average":8.26,"vote_count":29351},
            {"id":711,"name":"Threat Matrix","media_type":"tv","popularity":12.3,
             "first_air_date":"2003-09-18","vote_average":6.2,"vote_count":6},
            {"id":4381244,"name":"Aurora Matrix","media_type":"person","popularity":0.1}
        ]}"#;
        let hits = parse_simplex_results(json);
        assert_eq!(hits.len(), 2, "person rows must be dropped");
        assert_eq!(hits[0].title, "The Matrix");
        assert_eq!(hits[0].year, 1999);
        assert_eq!(hits[0].media_type, "movie");
        assert_eq!(hits[1].media_type, "tv");
        assert_eq!(hits[1].year, 2003);
        assert!(hits[1].watch_url().contains("type=tv&s=1&e=1"));
        assert!(!hits[0].watch_url().contains("type=tv"));
        assert!(parse_simplex_results("not json").is_empty());
        assert!(parse_simplex_results(r#"{"results":[]}"#).is_empty());
    }

    #[test]
    fn simplex_ranking_prefers_exact_title_over_popularity() {
        let hits = vec![
            SimplexHit { tmdb_id: 1, title: "Matrix".into(), year: 1993, media_type: "tv".into(), popularity: 99.0, vote_average: 6.0, vote_count: 10 },
            SimplexHit { tmdb_id: 2, title: "The Matrix".into(), year: 1999, media_type: "movie".into(), popularity: 40.0, vote_average: 8.0, vote_count: 100 },
            SimplexHit { tmdb_id: 3, title: "The Matrix Reloaded".into(), year: 2003, media_type: "movie".into(), popularity: 16.0, vote_average: 7.0, vote_count: 50 },
        ];
        let ranked = rank_simplex("The Matrix", hits.clone());
        assert_eq!(ranked[0].tmdb_id, 2, "exact match must win");
        assert_eq!(ranked[1].tmdb_id, 3, "prefix match beats unrelated title");
        // Without an exact hit the most popular of a tier leads.
        let ranked2 = rank_simplex("matrix", hits);
        assert_eq!(ranked2[0].tmdb_id, 1, "all prefix/contains → popularity decides");
    }

    #[test]
    fn simplex_platform_aliases_normalize() {
        for s in ["simplex", "Simplex", "simple x", "on simplex.tv", "yellod"] {
            assert_eq!(normalize_platform(s), "simplex", "{s}");
        }
        assert_eq!(normalize_platform("YouTube"), "youtube");
        assert_eq!(normalize_platform("spotify"), "spotify");
        assert_eq!(normalize_platform("yt"), "youtube");
    }

    #[test]
    fn title_normalization_ignores_case_and_punctuation() {
        assert_eq!(norm_title("The Matrix!"), "the matrix");
        assert_eq!(norm_title("  Spider-Man: No Way Home "), "spider man no way home");
        assert_eq!(norm_title(""), "");
    }

    #[test]
    fn chromium_local_state_parsing() {
        let sample = r#"{
            "profile": {
                "info_cache": {
                    "Profile 4": {"name": "010", "gaia_name": "010 Xyz"},
                    "Default": {"name": "Work", "gaia_name": ""}
                }
            }
        }"#;
        let profs = parse_chromium_local_state(sample);
        assert_eq!(profs.len(), 2);
        assert_eq!(profs[0].id, "Default");
        assert!(profs[0].is_default);
        assert_eq!(profs[1].id, "Profile 4");
        assert_eq!(profs[1].label, "010 (010 Xyz)");
    }

    #[test]
    fn firefox_profiles_ini_parsing() {
        let ini = "\
[Profile1]\nName=default\nIsRelative=1\nPath=Profiles/aaa.default\nDefault=1\n\
[Profile0]\nName=default-release\nIsRelative=1\nPath=Profiles/bbb.default-release\n\
[BackgroundTasksProfiles]\nName=bg\nPath=bbb.BackgroundTask\n";
        let profs = parse_firefox_profiles_ini(ini);
        assert_eq!(profs.len(), 2);
        assert_eq!(profs[0].id, "default");
        assert!(profs[0].is_default);
        assert_eq!(profs[1].id, "default-release");
    }

    #[test]
    fn browser_preference_ladder_and_override() {
        let detected = vec![
            DetectedBrowser {
                kind: BrowserKind::Brave,
                exe_path: PathBuf::from("brave"),
                profiles: vec![],
            },
            DetectedBrowser {
                kind: BrowserKind::Chrome,
                exe_path: PathBuf::from("chrome"),
                profiles: vec![],
            },
            DetectedBrowser {
                kind: BrowserKind::Firefox,
                exe_path: PathBuf::from("firefox"),
                profiles: vec![],
            },
        ];
        let prefs = MediaPrefs {
            browser_pref: "auto".into(),
            brave_profile: "Default".into(),
            chrome_profile: "Profile 4".into(),
            firefox_profile: "default-release".into(),
        };
        let (b, p) = select_browser(&detected, None, &prefs).unwrap();
        assert_eq!(b.kind, BrowserKind::Brave);
        assert_eq!(p.as_deref(), Some("Default"));

        let (b2, p2) = select_browser(&detected, Some("chrome"), &prefs).unwrap();
        assert_eq!(b2.kind, BrowserKind::Chrome);
        assert_eq!(p2.as_deref(), Some("Profile 4"));
    }

    #[test]
    fn youtube_renderer_extraction_prefers_popular() {
        let json = r#"{
            "contents": [
                {"videoRenderer": {"videoId": "aaaaaaaaaaa", "title": {"runs": [{"text": "Cover"}]}, "viewCountText": {"simpleText": "5,000 views"}, "lengthText": {"simpleText": "3:10"}}},
                {"videoRenderer": {"videoId": "fJ9rUzIMcZQ", "title": {"runs": [{"text": "Queen - Bohemian Rhapsody"}]}, "viewCountText": {"simpleText": "2,121,164,517 views"}, "lengthText": {"simpleText": "6:00"}}}
            ]
        }"#;
        let cands = extract_youtube_candidates_from_json(json);
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0].url, "https://www.youtube.com/watch?v=fJ9rUzIMcZQ");
    }

    #[test]
    #[ignore]
    fn e2e_network_media_and_browsers_live() {
        let detected = detect_browsers_with_profiles();
        assert!(!detected.is_empty(), "expected at least one desktop browser");
        for b in &detected {
            eprintln!("Browser {:?}: {} ({} profiles)", b.kind, b.exe_path.display(), b.profiles.len());
        }
        let yt = search_youtube("bohemian rhapsody").expect("YouTube InnerTube search");
        assert!(!yt.is_empty());
        eprintln!("YouTube top hit: {} -> {}", yt[0].title, yt[0].url);
        let sp = search_spotify("blinding lights");
        eprintln!("Spotify hits: {}", sp.len());
        if let Some(first) = sp.first() {
            eprintln!("Spotify top hit: {} -> {}", first.title, first.url);
        }
    }

    #[test]
    #[ignore]
    fn e2e_simplex_search_live() {
        let hits = search_simplex("the matrix").expect("Simplex /api/media/search");
        assert!(!hits.is_empty());
        eprintln!("Simplex top hit: {} -> {}", hits[0].title, hits[0].url);
        assert!(hits[0].url.starts_with("https://simplex.yellod.dpdns.org/watch/"));
    }
}
