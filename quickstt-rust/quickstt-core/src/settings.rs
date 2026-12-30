//! Cross-platform settings management
//!
//! Windows: `HKEY_CURRENT_USER\Software\QuickSTT\Config` (legacy QSettingsCompat)
//! Linux/macOS: `~/.config/QuickSTT/config.toml` (XDG) with TOML serialization
//! Qt's QSettings writes both REG_SZ and REG_DWORD for booleans — Windows helpers handle both.

use crate::config::*;
use crate::error::QuickSttResult;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

// ── Windows Registry imports (Windows only) ──
#[cfg(target_os = "windows")]
use windows::core::PCWSTR;
#[cfg(target_os = "windows")]
use windows::Win32::System::Registry::*;

/// Application settings
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub selected_model: String,
    #[serde(default = "default_selected_language")]
    pub selected_language: String,
    /// Language forced PER MODEL: catalog name → language display name.
    /// A model the user never touched is absent here and follows
    /// `selected_language` ("Auto" by default), so every engine starts in
    /// auto mode unless the user explicitly picked a language for it.
    #[serde(default)]
    pub model_languages: HashMap<String, String>,
    pub widget_models: Vec<String>,
    pub cloud_widget_models: Vec<String>,
    pub favorite_models: Vec<String>,
    pub wake_words: Vec<String>,
    pub close_words: Vec<String>,
    pub wake_engine: String,
    pub porcupine_access_key: String,
    pub recording_dir: String,
    pub auto_offload: bool,
    pub offload_seconds: u32,
    pub auto_model_load: bool,
    pub startup_enabled: bool,
    pub startup_background: bool,
    pub special_commands: bool,
    pub haptics: bool,
    pub sound: bool,
    pub widget_flexible: bool,
    pub first_launch: bool,
    pub setup_completed: bool,
    /// First-run onboarding finished (or skipped). While false the app opens
    /// with the welcome / preferences / how-it-works slides; every pick made
    /// there is applied through the normal commands, so it behaves exactly
    /// like the dashboard. Default false = show on first launch.
    #[serde(default)]
    pub onboarding_completed: bool,
    pub pill_width: u32,
    pub pill_height: u32,
    pub pill_radius: u32,
    /// Dock station (0 = bottom-center, 1 = right-middle, 2 = left-middle).
    #[serde(default)]
    pub pill_dock: u32,
    pub active_opacity: u32,
    pub icon_size: u32,
    pub tray_icon_size: u32,
    pub txt_opacity: u32,
    pub txt_size: u32,
    pub r_color: u32,
    pub o_color: u32,
    pub show_waveform: bool,
    pub waveform_sensitivity: u32,
    pub smart_life_account_mode: String,
    pub smart_life_endpoint: String,
    pub smart_life_access_id: String,
    pub smart_life_access_key: String,
    pub smart_life_developer_uid: String,
    pub smart_life_username: String,
    pub smart_life_password: String,
    pub smart_life_country_code: String,
    pub smart_life_schema: String,
    pub ha_url: String,
    pub ha_token: String,
    pub android_tv_auto_scan: bool,
    #[serde(default = "default_always_on_pill")]
    pub always_on_pill: bool,
    #[serde(default = "default_ctrl_space_enabled")]
    pub ctrl_space_enabled: bool,
    #[serde(default = "default_ctrl_space_mode")]
    pub ctrl_space_mode: u32,
    #[serde(default = "default_ctrl_space_output")]
    pub ctrl_space_output: u32,
    #[serde(default = "default_on_command_transcription")]
    pub on_command_transcription: bool,
    #[serde(default = "default_wake_word_mode")]
    pub wake_word_mode: String,
    #[serde(default = "default_wakeword_sensitivity")]
    pub wakeword_sensitivity: u32,
    #[serde(default = "default_vad_sensitivity")]
    pub vad_sensitivity: u32,
    #[serde(default = "default_auto_stop_silence")]
    pub auto_stop_silence: bool,
    #[serde(default = "default_silence_duration")]
    pub silence_duration: u32,
    /// Strip fillers/repeats from non-streaming utterance text via the
    /// transcript cleanup models (dashboard toggle). Default ON.
    #[serde(default = "default_clean_disfluencies")]
    pub clean_disfluencies: bool,
    /// Which cleanup engine: 0 = FDT 66M tagger (fillers only, 66MB),
    /// 1 = S1-mini INT4 0.6B normalizer (fillers + self-corrections +
    /// spoken numbers, 375MB).
    #[serde(default = "default_disfluency_engine")]
    pub disfluency_engine: u32,
    /// Agentic cleanup: post-process finished transcripts with a cloud LLM
    /// (see `models::llm`). Independent of `clean_disfluencies`; when both are
    /// on the LLM runs first and the local filter is the fallback.
    #[serde(default)]
    pub agentic_enabled: bool,
    /// Selected LLM provider id ("groq", "openai", "anthropic", …, "custom").
    #[serde(default = "default_agentic_provider")]
    pub agentic_provider: String,
    /// Base-URL override ("" = the provider's default endpoint).
    #[serde(default)]
    pub agentic_base_url: String,
    /// Chosen model id at that provider.
    #[serde(default)]
    pub agentic_model: String,
    /// Per-provider API keys for the LLM section (provider id → key). Empty
    /// for a provider whose Speech-Models key is reused instead.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub agentic_api_keys: HashMap<String, String>,
    /// Model ids fetched from each provider's /models endpoint, cached so the
    /// dropdown survives a restart without a re-fetch.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub agentic_models: HashMap<String, Vec<String>>,
    /// Hand-added model ids per provider (when /models is unavailable).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub agentic_custom_models: HashMap<String, Vec<String>>,
    /// System instruction for agentic cleanup.
    #[serde(default = "default_agentic_prompt")]
    pub agentic_prompt: String,
    /// Voice-command backend: "needle" (built-in, default), "opencode",
    /// "pi", "openbot" or "custom" (user's own CLI). External backends are
    /// detected on the user's machine and never bundled — see
    /// `models::harness`. Dictation cleanup above is unaffected.
    #[serde(default = "default_agent_backend")]
    pub agent_backend: String,
    /// Explicit harness binary path ("" = resolve on PATH / common dirs).
    #[serde(default)]
    pub harness_binary: String,
    /// Working directory the harness runs in (required for opencode/pi/
    /// custom; OpenBot agents carry their own workspace). "" = invalid.
    #[serde(default)]
    pub harness_workdir: String,
    /// Extra argv for the harness, split on whitespace (no quoting).
    #[serde(default)]
    pub harness_args: String,
    /// Model passthrough ("" = the harness's own default model).
    #[serde(default)]
    pub harness_model: String,
    /// OpenCode `--agent` name, or the OpenBot agent name/id ("" = first).
    #[serde(default)]
    pub harness_agent: String,
    /// Kill deadline for one harness turn, seconds (clamped 10..=1800).
    #[serde(default = "default_harness_timeout")]
    pub harness_timeout_secs: u32,
    /// OpenCode only: pass `--auto` (auto-approve permission asks).
    #[serde(default)]
    pub harness_auto_approve: bool,
    /// Where the harness answer goes: "speak" (default), "paste" or "both".
    #[serde(default = "default_harness_output")]
    pub harness_output: String,
    /// Hand-added model ids shown in the harness model picker.
    #[serde(default)]
    pub harness_custom_models: Vec<String>,
    /// Native conversation/session id per harness kind (persisted so
    /// chat history continues across app restarts).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub harness_sessions: HashMap<String, String>,
    /// Agent spoken replies muted (speaker toggle in the chat window):
    /// answers still show/paste, TTS stays silent.
    #[serde(default)]
    pub assistant_muted: bool,
    /// Dashboard sidebar collapsed to icons (56px) instead of labels (200px).
    #[serde(default = "default_dash_sidebar_collapsed")]
    pub dash_sidebar_collapsed: bool,
    /// Dashboard sidebar width in px, clamped to 150..=280.
    #[serde(default = "default_dash_sidebar_width")]
    pub dash_sidebar_width: u32,
    /// Save every finished turn (text + audio) into the dashboard history.
    /// OFF = new turns are not recorded; existing history stays untouched.
    #[serde(default = "default_history_enabled")]
    pub history_enabled: bool,
    #[serde(default = "default_lrc_enabled")]
    pub lrc_enabled: bool,
    #[serde(default = "default_ww_phrase_enabled")]
    pub ww_hey_jarvis: bool,
    #[serde(default = "default_ww_phrase_enabled")]
    pub ww_jarvis: bool,
    #[serde(default = "default_ww_phrase_enabled")]
    pub ww_alexa: bool,
    #[serde(default = "default_ww_phrase_enabled")]
    pub ww_agent: bool,
    #[serde(default = "default_ww_phrase_enabled")]
    pub ww_hem: bool,
    #[serde(default)]
    pub clap_action: u32,
    #[serde(default = "default_snap_action")]
    pub snap_action: u32,
    /// Clap action (0 = Start Dictation, 1 = Stop Dictation,
    /// 2 = Disabled). One detector, one setting. `clap_action`/`snap_action`
    /// are kept mirrored for backward compat but no longer read
    /// (`snap_action` is a retired alias). Default is Disabled: a background
    /// listener that starts recording on a clap is opt-in, never implicit.
    #[serde(default = "default_transient_action")]
    pub transient_action: u32,
    /// One-time migration marker for the clap default. Builds up to
    /// alpha.93 wrote `transient_action = 0` (Start) for every install as
    /// the implicit default; without a marker those unsafe configs would
    /// stay armed forever. Once this is true, an explicit 0 from the
    /// dashboard is trusted and preserved across restarts.
    #[serde(default)]
    pub transient_action_v2: bool,
    /// Selected microphone (OS device name). Empty = system default input.
    #[serde(default)]
    pub selected_microphone: String,
    /// Model recommendation priority: 0 = Balanced, 1 = Fastest,
    /// 2 = Most accurate. Drives the hardware-aware recommendation weights.
    #[serde(default)]
    pub model_priority: u32,
    /// Model-specific parameter overrides.
    /// Key format: `<model_dir>|<param_key>` → stringly-typed value
    /// ("4", "true", "stream" …). Missing key means use the model's default.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub model_params: HashMap<String, String>,
    /// Widget visibility (Show/Hide). Default shown; toggles persist across
    /// restarts/updates. Hidden only hides the pill window — the app, tray,
    /// hotkeys and wakewords keep running, and any trigger re-shows it.
    #[serde(default = "default_show_widget")]
    pub show_widget: bool,
    /// Enable the local Needle 3 voice assistant (Ctrl+Alt+Space).
    #[serde(default = "default_assistant_enabled")]
    pub assistant_enabled: bool,
    /// Speak assistant replies via Kyutai Pocket TTS.
    #[serde(default = "default_tts_enabled")]
    pub tts_enabled: bool,
    /// Selected Pocket TTS speaker id (`eve`, `anna`, `mary`, ...). The voice
    /// embedding is a small separate download; the engine is shared.
    #[serde(default = "default_tts_voice")]
    pub tts_voice: String,
    /// Preferred browser for media playback ("auto", "brave", "chrome", "firefox").
    #[serde(default = "default_browser_pref")]
    pub browser_pref: String,
    /// Selected Brave browser profile id ("auto" or e.g. "Default", "Profile 1").
    #[serde(default = "default_profile_auto")]
    pub brave_profile: String,
    /// Selected Chrome browser profile id ("auto" or e.g. "Default", "Profile 4").
    #[serde(default = "default_profile_auto")]
    pub chrome_profile: String,
    /// Selected Firefox profile name ("auto" or profile name from profiles.ini).
    #[serde(default = "default_profile_auto")]
    pub firefox_profile: String,
    /// Default media platform when user does not specify one ("youtube" or "spotify").
    #[serde(default = "default_media_platform")]
    pub default_media_platform: String,
    /// Voice wakeword dedicated to Agentic (Needle 3) mode ("", "hey jarvis", "alexa").
    /// Cannot simultaneously be enabled for STT Transcription mode.
    #[serde(default)]
    pub agent_wakeword: String,
    /// Custom word or sentence that immediately stops Transcription mode and
    /// discards any output heard at or after that point.
    #[serde(default)]
    pub stt_sleepword: String,
    /// Custom word or sentence that immediately stops Agentic voice listening and
    /// discards any output heard at or after that point.
    #[serde(default)]
    pub agent_sleepword: String,
    /// extra unknown keys preserved for forward compat
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub extra: HashMap<String, String>,
}

fn default_always_on_pill() -> bool { DEFAULT_ALWAYS_ON_PILL }
fn default_ctrl_space_enabled() -> bool { DEFAULT_CTRL_SPACE_ENABLED }
fn default_ctrl_space_mode() -> u32 { DEFAULT_CTRL_SPACE_MODE }
fn default_ctrl_space_output() -> u32 { DEFAULT_CTRL_SPACE_OUTPUT }
fn default_on_command_transcription() -> bool { DEFAULT_ON_COMMAND_TRANSCRIPTION }
fn default_wake_word_mode() -> String { DEFAULT_WAKE_WORD_MODE.to_string() }
/// Wake-word detection sensitivity. Default FULL (100): the OWW heads ship
/// their own calibrated thresholds, and a mid-scale default made the default
/// install almost deaf — "alexa" needed a loud, close, clean voice before it
/// fired. 100 = never miss a wakeword; the per-phrase threshold and the
/// engine's own noise floor still reject background chatter.
fn default_wakeword_sensitivity() -> u32 { 100 }
/// Voice-activity detection sensitivity. Default FULL (100): VAD decides both
/// what gets transcribed and whether a turn "heard anything", and a mid-scale
/// default dropped quiet talkers' syllables (partial first words, words
/// clipped at the start). 100 = keep the mic as open as it can be.
fn default_vad_sensitivity() -> u32 { 100 }
fn default_auto_stop_silence() -> bool { false }
fn default_silence_duration() -> u32 { 8 }
fn default_clean_disfluencies() -> bool { true }
fn default_disfluency_engine() -> u32 { 0 }
fn default_agentic_provider() -> String { "groq".to_string() }
fn default_agentic_prompt() -> String { crate::models::llm::DEFAULT_PROMPT.to_string() }
fn default_agent_backend() -> String { "needle".to_string() }
fn default_harness_timeout() -> u32 { 600 }
fn default_harness_output() -> String { "speak".to_string() }

/// Parse "key=value" multi-string entries into a map (last wins). Tolerates
/// values containing '=' by splitting on the FIRST '=' only.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn parse_kv_pairs(entries: Vec<String>) -> HashMap<String, String> {
    entries
        .into_iter()
        .filter_map(|e| {
            e.split_once('=')
                .map(|(k, v)| (k.trim().to_string(), v.to_string()))
        })
        .filter(|(k, _)| !k.is_empty())
        .collect()
}

/// Parse repeated "id=value" entries where one id may appear many times into
/// `id -> [values]` (order preserved, duplicates dropped).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn parse_kv_lists(entries: Vec<String>) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for entry in entries {
        let Some((k, v)) = entry.split_once('=') else {
            continue;
        };
        let k = k.trim();
        let v = v.trim();
        if k.is_empty() || v.is_empty() {
            continue;
        }
        let list = out.entry(k.to_string()).or_default();
        if !list.iter().any(|x| x == v) {
            list.push(v.to_string());
        }
    }
    out
}

/// Flatten `id -> [values]` into repeated "id=value" entries.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn flatten_kv_lists(map: &HashMap<String, Vec<String>>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (k, vs) in map {
        for v in vs {
            out.push(format!("{k}={v}"));
        }
    }
    out
}
fn default_dash_sidebar_collapsed() -> bool { false }
fn default_dash_sidebar_width() -> u32 { 225 }
fn default_history_enabled() -> bool { true }
fn default_lrc_enabled() -> bool { true }
fn default_ww_phrase_enabled() -> bool { true }
fn default_snap_action() -> u32 { 0 }
/// Shared clap action values (0 = Start, 1 = Stop, 2 = Disabled). Kept
/// local to settings so both Registry and TOML loading share one default.
const TRANSIENT_DISABLED_DEFAULT: u32 = 2;
fn default_transient_action() -> u32 { TRANSIENT_DISABLED_DEFAULT }
fn default_selected_language() -> String { "Auto".to_string() }
fn default_show_widget() -> bool { true }
fn default_assistant_enabled() -> bool { true }
fn default_tts_enabled() -> bool { true }
fn default_tts_voice() -> String { "eve".to_string() }
fn default_browser_pref() -> String { "auto".to_string() }
fn default_profile_auto() -> String { "auto".to_string() }
fn default_media_platform() -> String { "youtube".to_string() }

impl Default for Settings {
    fn default() -> Self {
        Self {
            selected_model: String::new(),
            selected_language: "Auto".to_string(),
            model_languages: HashMap::new(),
            widget_models: vec![],
            cloud_widget_models: vec![],
            favorite_models: vec![],
            wake_words: DEFAULT_WAKE_WORDS.iter().map(|s| s.to_string()).collect(),
            close_words: DEFAULT_CLOSE_WORDS.iter().map(|s| s.to_string()).collect(),
            wake_engine: DEFAULT_WAKE_ENGINE.to_string(),
            porcupine_access_key: String::new(),
            recording_dir: String::new(),
            auto_offload: DEFAULT_AUTO_OFFLOAD,
            offload_seconds: DEFAULT_OFFLOAD_DELAY_SECS,
            auto_model_load: DEFAULT_AUTO_MODEL_LOAD,
            startup_enabled: DEFAULT_STARTUP_ENABLED,
            startup_background: DEFAULT_STARTUP_BACKGROUND,
            special_commands: DEFAULT_SPECIAL_COMMANDS,
            haptics: DEFAULT_HAPTICS,
            sound: DEFAULT_SOUND,
            widget_flexible: DEFAULT_WIDGET_FLEXIBLE,
            first_launch: DEFAULT_FIRST_LAUNCH,
            setup_completed: DEFAULT_SETUP_COMPLETED,
            onboarding_completed: false,
            pill_width: DEFAULT_PILL_WIDTH,
            pill_height: DEFAULT_PILL_HEIGHT,
            pill_radius: DEFAULT_PILL_RADIUS,
            pill_dock: 0,
            active_opacity: DEFAULT_ACTIVE_OPACITY,
            icon_size: DEFAULT_ICON_SIZE,
            tray_icon_size: DEFAULT_TRAY_ICON_SIZE,
            txt_opacity: DEFAULT_TEXT_OPACITY,
            txt_size: DEFAULT_TEXT_SIZE,
            r_color: DEFAULT_R_COLOR,
            o_color: DEFAULT_O_COLOR,
            show_waveform: DEFAULT_SHOW_WAVEFORM,
            waveform_sensitivity: DEFAULT_WAVEFORM_SENSITIVITY,
            smart_life_account_mode: DEFAULT_SMART_LIFE_ACCOUNT_MODE.to_string(),
            smart_life_endpoint: DEFAULT_SMART_LIFE_ENDPOINT.to_string(),
            smart_life_access_id: String::new(),
            smart_life_access_key: String::new(),
            smart_life_developer_uid: String::new(),
            smart_life_username: String::new(),
            smart_life_password: String::new(),
            smart_life_country_code: DEFAULT_SMART_LIFE_COUNTRY_CODE.to_string(),
            smart_life_schema: DEFAULT_SMART_LIFE_SCHEMA.to_string(),
            ha_url: String::new(),
            ha_token: String::new(),
            android_tv_auto_scan: DEFAULT_ANDROID_TV_AUTO_SCAN,
            always_on_pill: DEFAULT_ALWAYS_ON_PILL,
            ctrl_space_enabled: DEFAULT_CTRL_SPACE_ENABLED,
            ctrl_space_mode: DEFAULT_CTRL_SPACE_MODE,
            ctrl_space_output: DEFAULT_CTRL_SPACE_OUTPUT,
            on_command_transcription: DEFAULT_ON_COMMAND_TRANSCRIPTION,
            wake_word_mode: DEFAULT_WAKE_WORD_MODE.to_string(),
            wakeword_sensitivity: default_wakeword_sensitivity(),
            vad_sensitivity: default_vad_sensitivity(),
            auto_stop_silence: false,
            silence_duration: 8,
            clean_disfluencies: true,
            disfluency_engine: 0,
            agentic_enabled: false,
            agentic_provider: default_agentic_provider(),
            agentic_base_url: String::new(),
            agentic_model: String::new(),
            agentic_api_keys: HashMap::new(),
            agentic_models: HashMap::new(),
            agentic_custom_models: HashMap::new(),
            agentic_prompt: default_agentic_prompt(),
            agent_backend: default_agent_backend(),
            harness_binary: String::new(),
            harness_workdir: String::new(),
            harness_args: String::new(),
            harness_model: String::new(),
            harness_agent: String::new(),
            harness_timeout_secs: default_harness_timeout(),
            harness_auto_approve: false,
            assistant_muted: false,
            harness_output: default_harness_output(),
            harness_custom_models: Vec::new(),
            harness_sessions: HashMap::new(),
            dash_sidebar_collapsed: false,
            dash_sidebar_width: 225,
            history_enabled: true,
            lrc_enabled: true,
            ww_hey_jarvis: true,
            ww_jarvis: true,
            ww_alexa: true,
            ww_agent: true,
            ww_hem: true,
            clap_action: 2,
            snap_action: 2,
            transient_action: 2,
            transient_action_v2: true,
            selected_microphone: String::new(),
            model_priority: 0,
            model_params: HashMap::new(),
            show_widget: true,
            assistant_enabled: true,
            tts_enabled: true,
            tts_voice: "eve".to_string(),
            browser_pref: "auto".to_string(),
            brave_profile: "auto".to_string(),
            chrome_profile: "auto".to_string(),
            firefox_profile: "auto".to_string(),
            default_media_platform: "youtube".to_string(),
            agent_wakeword: String::new(),
            stt_sleepword: String::new(),
            agent_sleepword: String::new(),
            extra: HashMap::new(),
        }
    }
}

impl Settings {
    /// Config file path — XDG on Linux, APPDATA on Windows
    pub fn config_file_path() -> PathBuf {
        #[cfg(target_os = "windows")]
        {
            if let Ok(appdata) = std::env::var("APPDATA") {
                return PathBuf::from(appdata).join("QuickSTT").join("config.toml");
            }
            Self::data_root().join("config.toml")
        }
        #[cfg(not(target_os = "windows"))]
        {
            if let Some(dir) = dirs::config_dir() {
                return dir.join("QuickSTT").join("config.toml");
            }
            if let Ok(home) = std::env::var("HOME") {
                return PathBuf::from(home).join(".config").join("QuickSTT").join("config.toml");
            }
            PathBuf::from("config.toml")
        }
    }

    /// Load settings — Registry on Windows, TOML file on Linux/macOS
    pub fn load() -> QuickSttResult<Self> {
        #[cfg(target_os = "windows")]
        {
            Self::load_windows()
        }
        #[cfg(not(target_os = "windows"))]
        {
            Self::load_unix()
        }
    }

    #[cfg(target_os = "windows")]
    fn load_windows() -> QuickSttResult<Self> {
        let mut settings = Self::default();
        let key = match open_settings_key() {
            Ok(k) => k,
            Err(_) => {
                // Fallback: try TOML if Registry unavailable (e.g. Wine)
                if let Ok(toml_settings) = Self::load_unix() {
                    // Use TOML values only if non-default to allow migration
                    return Ok(toml_settings);
                }
                return Ok(settings);
            }
        };

        settings.selected_model = read_string(key, "selectedModel")
            .or_else(|| read_string(key, "selected_model"))
            .unwrap_or_default();
        settings.selected_language = read_string(key, "selectedLanguage")
            .or_else(|| read_string(key, "selected_language"))
            .unwrap_or_else(|| "Auto".to_string());
        // Per-model language memory: one "model=language" pair per entry.
        settings.model_languages = read_multi_string(key, "modelLanguages")
            .unwrap_or_default()
            .iter()
            .filter_map(|entry| entry.split_once('='))
            .map(|(model, lang)| (model.trim().to_string(), lang.trim().to_string()))
            .filter(|(model, lang)| !model.is_empty() && !lang.is_empty())
            .collect();
        // Per-model parameter overrides. Key = "model_dir|param_key", value =
        // string (e.g. "4", "true", "stream").
        settings.model_params = read_multi_string(key, "modelParams")
            .unwrap_or_default()
            .iter()
            .filter_map(|entry| entry.split_once('='))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .filter(|(k, _v)| !k.is_empty())
            .collect();
        settings.widget_models = read_multi_string(key, "widgetModels").unwrap_or_default();
        if settings.widget_models.len() == 1
            && settings.widget_models[0].trim().eq_ignore_ascii_case("Vosk Small En")
        {
            settings.widget_models.clear();
        }
        settings.cloud_widget_models =
            read_multi_string(key, "cloudWidgetModels").unwrap_or_default();
        settings.favorite_models = read_multi_string(key, "favoriteModels").unwrap_or_default();

        settings.wake_words = read_multi_string(key, "wakeWords")
            .unwrap_or_else(|| DEFAULT_WAKE_WORDS.iter().map(|s| s.to_string()).collect());
        settings.close_words = read_multi_string(key, "closeWords")
            .unwrap_or_else(|| DEFAULT_CLOSE_WORDS.iter().map(|s| s.to_string()).collect());
        settings.wake_engine =
            read_string(key, "wakeEngine").unwrap_or_else(|| DEFAULT_WAKE_ENGINE.to_string());
        settings.porcupine_access_key = read_string(key, "porcupineAccessKey").unwrap_or_default();

        settings.recording_dir = read_string(key, "recordingDir").unwrap_or_default();
        settings.auto_offload = read_bool(key, "autoOffload").unwrap_or(DEFAULT_AUTO_OFFLOAD);
        settings.offload_seconds = read_dword(key, "offloadSeconds")
            .or_else(|| read_dword(key, "offloadMinutes").map(|v| v * 60))
            .unwrap_or(DEFAULT_OFFLOAD_DELAY_SECS);

        settings.auto_model_load =
            read_bool(key, "autoModelLoad").unwrap_or(DEFAULT_AUTO_MODEL_LOAD);
        settings.startup_enabled =
            read_bool(key, "startupEnabled").unwrap_or(DEFAULT_STARTUP_ENABLED);
        settings.startup_background =
            read_bool(key, "startupBackground").unwrap_or(DEFAULT_STARTUP_BACKGROUND);
        settings.special_commands =
            read_bool(key, "specialCommands").unwrap_or(DEFAULT_SPECIAL_COMMANDS);
        settings.haptics = read_bool(key, "haptics").unwrap_or(DEFAULT_HAPTICS);
        settings.sound = read_bool(key, "sound").unwrap_or(DEFAULT_SOUND);
        settings.widget_flexible =
            read_bool(key, "widgetFlexible").unwrap_or(DEFAULT_WIDGET_FLEXIBLE);
        settings.first_launch = read_bool(key, "firstLaunch").unwrap_or(DEFAULT_FIRST_LAUNCH);
        settings.setup_completed =
            read_bool(key, "setupCompleted").unwrap_or(DEFAULT_SETUP_COMPLETED);
        settings.onboarding_completed =
            read_bool(key, "onboardingCompleted").unwrap_or(false);

        settings.pill_width = read_dword(key, "pillWidth").unwrap_or(DEFAULT_PILL_WIDTH);
        settings.pill_height = read_dword(key, "pillHeight").unwrap_or(DEFAULT_PILL_HEIGHT);
        settings.pill_radius = read_dword(key, "pillRadius").unwrap_or(DEFAULT_PILL_RADIUS);
        // Dock + drag position: restored at startup so updates/restarts keep
        // the pill where the user put it. Absent keys = never placed.
        settings.pill_dock = read_dword(key, "pillDock").unwrap_or(0).min(2);
        settings.active_opacity = read_dword(key, "activeOpacity")
            .or_else(|| read_dword(key, "opacity"))
            .unwrap_or(DEFAULT_ACTIVE_OPACITY);
        settings.icon_size = read_dword(key, "iconSize").unwrap_or(DEFAULT_ICON_SIZE);
        settings.tray_icon_size = read_dword(key, "trayIconSize").unwrap_or(DEFAULT_TRAY_ICON_SIZE);
        settings.txt_opacity = read_dword(key, "txtOpacity").unwrap_or(DEFAULT_TEXT_OPACITY);
        settings.txt_size = read_dword(key, "txtSize").unwrap_or(DEFAULT_TEXT_SIZE);
        settings.r_color = read_dword(key, "r").unwrap_or(DEFAULT_R_COLOR);
        settings.o_color = read_dword(key, "o").unwrap_or(DEFAULT_O_COLOR);

        settings.show_waveform = read_bool(key, "showWaveform").unwrap_or(DEFAULT_SHOW_WAVEFORM);
        settings.waveform_sensitivity =
            read_dword(key, "waveformSensitivity").unwrap_or(DEFAULT_WAVEFORM_SENSITIVITY);

        settings.smart_life_account_mode = read_string(key, "smartLifeAccountMode")
            .unwrap_or_else(|| DEFAULT_SMART_LIFE_ACCOUNT_MODE.to_string());
        settings.smart_life_endpoint = read_string(key, "smartLifeEndpoint")
            .unwrap_or_else(|| DEFAULT_SMART_LIFE_ENDPOINT.to_string());
        settings.smart_life_access_id = read_string(key, "smartLifeAccessId").unwrap_or_default();
        settings.smart_life_access_key = read_string(key, "smartLifeAccessKey").unwrap_or_default();
        settings.smart_life_developer_uid =
            read_string(key, "smartLifeDeveloperUid").unwrap_or_default();
        settings.smart_life_username = read_string(key, "smartLifeUsername").unwrap_or_default();
        settings.smart_life_password = read_string(key, "smartLifePassword").unwrap_or_default();
        settings.smart_life_country_code = read_string(key, "smartLifeCountryCode")
            .unwrap_or_else(|| DEFAULT_SMART_LIFE_COUNTRY_CODE.to_string());
        settings.smart_life_schema = read_string(key, "smartLifeSchema")
            .unwrap_or_else(|| DEFAULT_SMART_LIFE_SCHEMA.to_string());

        settings.ha_url = read_string(key, "haUrl").unwrap_or_default();
        settings.ha_token = read_string(key, "haToken").unwrap_or_default();

        settings.android_tv_auto_scan =
            read_bool(key, "androidTvAutoScan").unwrap_or(DEFAULT_ANDROID_TV_AUTO_SCAN);

        // Rust GUI parity with C++ Qt: always-on pill + Ctrl+Space
        settings.always_on_pill =
            read_bool(key, "alwaysOnPill").unwrap_or(DEFAULT_ALWAYS_ON_PILL);
        settings.ctrl_space_enabled =
            read_bool(key, "ctrlSpaceEnabled").unwrap_or(DEFAULT_CTRL_SPACE_ENABLED);
        settings.ctrl_space_mode =
            read_dword(key, "ctrlSpaceMode").unwrap_or(DEFAULT_CTRL_SPACE_MODE);
        settings.ctrl_space_output =
            read_dword(key, "ctrlSpaceOutput").unwrap_or(DEFAULT_CTRL_SPACE_OUTPUT);
        settings.on_command_transcription =
            read_bool(key, "onCommandTranscription").unwrap_or(DEFAULT_ON_COMMAND_TRANSCRIPTION);
        settings.wake_word_mode =
            read_string(key, "wakeWordMode").unwrap_or_else(|| DEFAULT_WAKE_WORD_MODE.to_string());
        settings.wakeword_sensitivity =
            read_dword(key, "wakewordSensitivity").unwrap_or(default_wakeword_sensitivity());
        settings.vad_sensitivity =
            read_dword(key, "vadSensitivity").unwrap_or(default_vad_sensitivity());
        settings.auto_stop_silence =
            read_bool(key, "autoStopSilence").unwrap_or(false);
        settings.silence_duration =
            read_dword(key, "silenceDuration").unwrap_or(8);
        settings.clean_disfluencies =
            read_bool(key, "cleanDisfluencies").unwrap_or(true);
        settings.disfluency_engine =
            read_dword(key, "disfluencyEngine").unwrap_or(0).min(3);
        // Agentic LLM cleanup. Keys/models are stored as repeated
        // "id=value" multi-string entries (same encoding as modelParams).
        settings.agentic_enabled =
            read_bool(key, "agenticEnabled").unwrap_or(false);
        settings.agentic_provider =
            read_string(key, "agenticProvider").unwrap_or_else(default_agentic_provider);
        settings.agentic_base_url = read_string(key, "agenticBaseUrl").unwrap_or_default();
        settings.agentic_model = read_string(key, "agenticModel").unwrap_or_default();
        settings.agentic_prompt =
            read_string(key, "agenticPrompt").unwrap_or_else(default_agentic_prompt);
        settings.agentic_api_keys =
            parse_kv_pairs(read_multi_string(key, "agenticApiKeys").unwrap_or_default());
        settings.agentic_models =
            parse_kv_lists(read_multi_string(key, "agenticModels").unwrap_or_default());
        settings.agentic_custom_models =
            parse_kv_lists(read_multi_string(key, "agenticCustomModels").unwrap_or_default());
        // External agent harness (voice-command backend; see models::harness).
        settings.agent_backend =
            read_string(key, "agentBackend").unwrap_or_else(default_agent_backend);
        settings.harness_binary = read_string(key, "harnessBinary").unwrap_or_default();
        settings.harness_workdir = read_string(key, "harnessWorkdir").unwrap_or_default();
        settings.harness_args = read_string(key, "harnessArgs").unwrap_or_default();
        settings.harness_model = read_string(key, "harnessModel").unwrap_or_default();
        settings.harness_agent = read_string(key, "harnessAgent").unwrap_or_default();
        settings.harness_timeout_secs = read_dword(key, "harnessTimeoutSecs")
            .unwrap_or_else(default_harness_timeout)
            .clamp(10, 1800);
        settings.harness_auto_approve =
            read_bool(key, "harnessAutoApprove").unwrap_or(false);
        settings.assistant_muted =
            read_bool(key, "assistantMuted").unwrap_or(false);
        settings.harness_output =
            read_string(key, "harnessOutput").unwrap_or_else(default_harness_output);
        settings.harness_custom_models =
            read_multi_string(key, "harnessCustomModels").unwrap_or_default();
        settings.harness_sessions =
            parse_kv_pairs(read_multi_string(key, "harnessSessions").unwrap_or_default());
        settings.dash_sidebar_collapsed =
            read_bool(key, "dashSidebarCollapsed").unwrap_or(false);
        settings.dash_sidebar_width = read_dword(key, "dashSidebarWidth")
            .unwrap_or(200)
            .clamp(150, 280);
        settings.history_enabled =
            read_bool(key, "historyEnabled").unwrap_or(true);
        // .lrc export is always on — there is no UI toggle anymore, so a
        // legacy stored "false" must not survive.
        settings.lrc_enabled = true;
        settings.ww_hey_jarvis =
            read_bool(key, "wwHeyJarvis").unwrap_or(true);
        settings.ww_jarvis =
            read_bool(key, "wwJarvis").unwrap_or(true);
        settings.ww_alexa =
            read_bool(key, "wwAlexa").unwrap_or(true);
        settings.ww_agent =
            read_bool(key, "wwAgent").unwrap_or(true);
        settings.ww_hem =
            read_bool(key, "wwHem").unwrap_or(true);
        settings.clap_action =
            read_dword(key, "clapAction").unwrap_or(0);
        settings.snap_action =
            read_dword(key, "snapAction").unwrap_or(1);
        // Unified transient action: Disabled by default. The old Rust
        // default of Start (0) was written to every install; migrate that
        // implicit value once, then trust an explicit choice.
        settings.transient_action = read_dword(key, "transientAction")
            .unwrap_or(TRANSIENT_DISABLED_DEFAULT)
            .min(2);
        settings.transient_action_v2 =
            read_bool(key, "transientActionV2").unwrap_or(false);
        let transient_migrated = !settings.transient_action_v2;
        if transient_migrated {
            if settings.transient_action == 0 {
                settings.transient_action = TRANSIENT_DISABLED_DEFAULT;
            }
            settings.transient_action_v2 = true;
        }
        settings.selected_microphone = read_string(key, "selectedMicrophone")
            .or_else(|| read_string(key, "selected_microphone"))
            .unwrap_or_default();
        settings.model_priority = read_dword(key, "modelPriority")
            .or_else(|| read_dword(key, "model_priority"))
            .unwrap_or(0)
            .min(2);
        settings.show_widget = read_bool(key, "showWidget").unwrap_or(true);
        settings.assistant_enabled = read_bool(key, "assistantEnabled").unwrap_or(true);
        settings.tts_enabled = read_bool(key, "ttsEnabled").unwrap_or(true);
        settings.tts_voice = read_string(key, "ttsVoice")
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(default_tts_voice);
        settings.browser_pref = read_string(key, "browserPref").unwrap_or_else(|| "auto".to_string());
        settings.brave_profile = read_string(key, "braveProfile").unwrap_or_else(|| "auto".to_string());
        settings.chrome_profile = read_string(key, "chromeProfile").unwrap_or_else(|| "auto".to_string());
        settings.firefox_profile = read_string(key, "firefoxProfile").unwrap_or_else(|| "auto".to_string());
        settings.default_media_platform = read_string(key, "defaultMediaPlatform").unwrap_or_else(|| "youtube".to_string());
        settings.agent_wakeword = Self::normalize_wakeword_phrase(
            &read_string(key, "agentWakeword").unwrap_or_default(),
        );
        settings.stt_sleepword = read_string(key, "sttSleepword").unwrap_or_default();
        settings.agent_sleepword = read_string(key, "agentSleepword").unwrap_or_default();
        settings.enforce_wakeword_exclusivity();

        // Migrate legacy extra keys if Registry had them as strings
        Self::migrate_extra(&mut settings);
        // Unified control: legacy mirrors always follow the shared action.
        settings.clap_action = settings.transient_action;
        settings.snap_action = settings.transient_action;

        unsafe {
            let _ = RegCloseKey(key);
        }
        if transient_migrated {
            let _ = settings.save_all();
        }
        Ok(settings)
    }

    #[cfg(not(target_os = "windows"))]
    fn load_unix() -> QuickSttResult<Self> {
        Self::load_from_toml()
    }

    #[cfg(target_os = "windows")]
    fn load_unix() -> QuickSttResult<Self> {
        Self::load_from_toml()
    }

    fn load_from_toml() -> QuickSttResult<Self> {
        let path = Self::config_file_path();
        if !path.exists() {
            return Ok(Self::default());
        }
        let content = std::fs::read_to_string(&path)
            .map_err(|e| crate::error::QuickSttError::SettingsError(e.to_string()))?;
        let mut settings: Self = toml::from_str(&content)
            .map_err(|e| crate::error::QuickSttError::SettingsError(e.to_string()))?;
        // .lrc export is always on (no UI toggle).
        settings.lrc_enabled = true;
        Self::migrate_extra(&mut settings);
        // Clap defaults to Disabled. Migrate the old implicit Start (0)
        // written by every pre-alpha.94 config once; after the marker is
        // saved, an explicit Start chosen in the dashboard is preserved.
        let mut transient_migrated = false;
        if !content.contains("transient_action") || !content.contains("transient_action_v2") {
            if settings.transient_action == 0 {
                settings.transient_action = TRANSIENT_DISABLED_DEFAULT;
            }
            settings.transient_action_v2 = true;
            transient_migrated = true;
        }
        settings.transient_action = settings.transient_action.min(2);
        // Keep the legacy mirrors in sync going forward.
        settings.clap_action = settings.transient_action;
        settings.snap_action = settings.transient_action;
        settings.agent_wakeword = Self::normalize_wakeword_phrase(&settings.agent_wakeword);
        settings.enforce_wakeword_exclusivity();
        if transient_migrated {
            let _ = settings.save_to_toml();
        }
        Ok(settings)
    }

    fn migrate_extra(settings: &mut Self) {
        // Pull legacy keys that were previously stored in `extra` (old Rust builds)
        // into their new typed fields so TOML round-trips correctly.
        let mut migrated = false;
        if let Some(v) = settings.extra.remove("alwaysOnPill") {
            settings.always_on_pill = v.eq_ignore_ascii_case("true") || v == "1";
            migrated = true;
        }
        if let Some(v) = settings.extra.remove("ctrlSpaceEnabled") {
            settings.ctrl_space_enabled = v.eq_ignore_ascii_case("true") || v == "1";
            migrated = true;
        }
        if let Some(v) = settings.extra.remove("ctrlSpaceMode") {
            if let Ok(n) = v.parse::<u32>() {
                settings.ctrl_space_mode = n;
                migrated = true;
            }
        }
        if let Some(v) = settings.extra.remove("ctrlSpaceOutput") {
            if let Ok(n) = v.parse::<u32>() {
                settings.ctrl_space_output = n;
                migrated = true;
            }
        }
        if let Some(v) = settings.extra.remove("onCommandTranscription") {
            settings.on_command_transcription = v.eq_ignore_ascii_case("true") || v == "1";
            migrated = true;
        }
        if let Some(v) = settings.extra.remove("wakeWordMode") {
            settings.wake_word_mode = v.clone();
            migrated = true;
        }
        // Also handle snake_case variants written by some helpers
        for (k, target) in [
            ("always_on_pill", "alwaysOnPill"),
            ("ctrl_space_enabled", "ctrlSpaceEnabled"),
            ("on_command_transcription", "onCommandTranscription"),
        ] {
            if let Some(v) = settings.extra.remove(k) {
                let _ = target; // satisfy unused
                migrated = true;
                match k {
                    "always_on_pill" => settings.always_on_pill = v.eq_ignore_ascii_case("true") || v == "1",
                    "ctrl_space_enabled" => settings.ctrl_space_enabled = v.eq_ignore_ascii_case("true") || v == "1",
                    "on_command_transcription" => settings.on_command_transcription = v.eq_ignore_ascii_case("true") || v == "1",
                    _ => {}
                }
            }
        }
        if migrated {
            let _ = settings.save_to_toml();
        }
    }

    fn save_to_toml(&self) -> QuickSttResult<()> {
        let path = Self::config_file_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| crate::error::QuickSttError::SettingsError(e.to_string()))?;
        }
        let content = toml::to_string_pretty(self)
            .map_err(|e| crate::error::QuickSttError::SettingsError(e.to_string()))?;
        std::fs::write(&path, content)
            .map_err(|e| crate::error::QuickSttError::SettingsError(e.to_string()))?;
        Ok(())
    }

    /// Save a single string setting
    pub fn save_string(key_name: &str, value: &str) -> QuickSttResult<()> {
        #[cfg(target_os = "windows")]
        {
            // Try Registry first; fallback to TOML
            if Self::save_string_windows(key_name, value).is_ok() {
                return Ok(());
            }
        }
        let mut s = Self::load_from_toml().unwrap_or_default();
        s.set_string_field(key_name, value);
        s.save_to_toml()
    }

    #[cfg(target_os = "windows")]
    fn save_string_windows(key_name: &str, value: &str) -> QuickSttResult<()> {
        let key = open_settings_key_writable()?;
        let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
        let name = to_wide(key_name);
        unsafe {
            let data = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            RegSetValueExW(key, PCWSTR(name.as_ptr()), 0, REG_SZ, Some(data))?;
            let _ = RegCloseKey(key);
        }
        Ok(())
    }

    /// Save a single DWORD setting
    pub fn save_dword(key_name: &str, value: u32) -> QuickSttResult<()> {
        #[cfg(target_os = "windows")]
        {
            if Self::save_dword_windows(key_name, value).is_ok() {
                return Ok(());
            }
        }
        let mut s = Self::load_from_toml().unwrap_or_default();
        s.set_dword_field(key_name, value);
        s.save_to_toml()
    }

    #[cfg(target_os = "windows")]
    fn save_dword_windows(key_name: &str, value: u32) -> QuickSttResult<()> {
        let key = open_settings_key_writable()?;
        let name = to_wide(key_name);
        unsafe {
            let data = std::slice::from_raw_parts(&value as *const u32 as *const u8, 4);
            RegSetValueExW(key, PCWSTR(name.as_ptr()), 0, REG_DWORD, Some(data))?;
            let _ = RegCloseKey(key);
        }
        Ok(())
    }

    /// Save a boolean setting (as string "true"/"false" for compat)
    pub fn save_bool(key_name: &str, value: bool) -> QuickSttResult<()> {
        Self::save_string(key_name, if value { "true" } else { "false" })
    }

    /// Save a multi-string setting
    pub fn save_multi_string(key_name: &str, values: &[String]) -> QuickSttResult<()> {
        #[cfg(target_os = "windows")]
        {
            if Self::save_multi_string_windows(key_name, values).is_ok() {
                return Ok(());
            }
        }
        let mut s = Self::load_from_toml().unwrap_or_default();
        s.set_multi_string_field(key_name, values);
        s.save_to_toml()
    }

    #[cfg(target_os = "windows")]
    fn save_multi_string_windows(key_name: &str, values: &[String]) -> QuickSttResult<()> {
        let key = open_settings_key_writable()?;
        let name = to_wide(key_name);
        let mut data: Vec<u16> = Vec::new();
        for v in values {
            data.extend(v.encode_utf16());
            data.push(0);
        }
        data.push(0);
        unsafe {
            let bytes = std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2);
            RegSetValueExW(key, PCWSTR(name.as_ptr()), 0, REG_MULTI_SZ, Some(bytes))?;
            let _ = RegCloseKey(key);
        }
        Ok(())
    }

    // ── TOML helpers: map Qt/Registry key names to struct fields ──
    fn set_string_field(&mut self, key: &str, value: &str) {
        match key {
            "selectedModel" | "selected_model" => self.selected_model = value.to_string(),
            "selectedLanguage" | "selected_language" => self.selected_language = value.to_string(),
            "wakeEngine" => self.wake_engine = value.to_string(),
            "porcupineAccessKey" => self.porcupine_access_key = value.to_string(),
            "recordingDir" => self.recording_dir = value.to_string(),
            "smartLifeAccountMode" => self.smart_life_account_mode = value.to_string(),
            "smartLifeEndpoint" => self.smart_life_endpoint = value.to_string(),
            "smartLifeAccessId" => self.smart_life_access_id = value.to_string(),
            "smartLifeAccessKey" => self.smart_life_access_key = value.to_string(),
            "smartLifeDeveloperUid" => self.smart_life_developer_uid = value.to_string(),
            "smartLifeUsername" => self.smart_life_username = value.to_string(),
            "smartLifePassword" => self.smart_life_password = value.to_string(),
            "smartLifeCountryCode" => self.smart_life_country_code = value.to_string(),
            "smartLifeSchema" => self.smart_life_schema = value.to_string(),
            "haUrl" => self.ha_url = value.to_string(),
            "haToken" => self.ha_token = value.to_string(),
            "alwaysOnPill" | "always_on_pill" => self.always_on_pill = value.eq_ignore_ascii_case("true") || value == "1",
            "ctrlSpaceEnabled" | "ctrl_space_enabled" => self.ctrl_space_enabled = value.eq_ignore_ascii_case("true") || value == "1",
            "onCommandTranscription" | "on_command_transcription" => self.on_command_transcription = value.eq_ignore_ascii_case("true") || value == "1",
            "wakeWordMode" | "wake_word_mode" => self.wake_word_mode = value.to_string(),
            "onboardingCompleted" | "onboarding_completed" => {
                self.onboarding_completed = value.eq_ignore_ascii_case("true") || value == "1"
            }
            "selectedMicrophone" | "selected_microphone" => self.selected_microphone = value.to_string(),
            "modelPriority" | "model_priority" => {
                self.model_priority = value.parse::<u32>().unwrap_or(0).min(2)
            }
            "showWidget" | "show_widget" => {
                self.show_widget = value.eq_ignore_ascii_case("true") || value == "1"
            }
            "assistantEnabled" | "assistant_enabled" => {
                self.assistant_enabled = value.eq_ignore_ascii_case("true") || value == "1"
            }
            "ttsEnabled" | "tts_enabled" => {
                self.tts_enabled = value.eq_ignore_ascii_case("true") || value == "1"
            }
            "ttsVoice" | "tts_voice" => {
                if !value.trim().is_empty() {
                    self.tts_voice = value.to_string();
                }
            }
            "browserPref" | "browser_pref" => self.browser_pref = value.to_string(),
            "braveProfile" | "brave_profile" => self.brave_profile = value.to_string(),
            "chromeProfile" | "chrome_profile" => self.chrome_profile = value.to_string(),
            "firefoxProfile" | "firefox_profile" => self.firefox_profile = value.to_string(),
            "defaultMediaPlatform" | "default_media_platform" => self.default_media_platform = value.to_string(),
            "agentBackend" | "agent_backend" => self.agent_backend = value.to_string(),
            "harnessBinary" | "harness_binary" => self.harness_binary = value.to_string(),
            "harnessWorkdir" | "harness_workdir" => self.harness_workdir = value.to_string(),
            "harnessArgs" | "harness_args" => self.harness_args = value.to_string(),
            "harnessModel" | "harness_model" => self.harness_model = value.to_string(),
            "harnessAgent" | "harness_agent" => self.harness_agent = value.to_string(),
            "harnessTimeoutSecs" | "harness_timeout_secs" => {
                self.harness_timeout_secs = value.parse::<u32>().unwrap_or(600).clamp(10, 1800)
            }
            "assistantMuted" | "assistant_muted" => {
                self.assistant_muted = value.eq_ignore_ascii_case("true") || value == "1";
            }
            "harnessAutoApprove" | "harness_auto_approve" => {
                self.harness_auto_approve = value.eq_ignore_ascii_case("true") || value == "1"
            }
            "harnessOutput" | "harness_output" => self.harness_output = value.to_string(),
            _ => { self.extra.insert(key.to_string(), value.to_string()); }
        }
    }

    fn set_dword_field(&mut self, key: &str, value: u32) {
        match key {
            "pillWidth" => self.pill_width = value,
            "pillHeight" => self.pill_height = value,
            "pillRadius" => self.pill_radius = value,
            "activeOpacity" | "opacity" => self.active_opacity = value,
            "iconSize" => self.icon_size = value,
            "trayIconSize" => self.tray_icon_size = value,
            "txtOpacity" => self.txt_opacity = value,
            "txtSize" => self.txt_size = value,
            "r" => self.r_color = value,
            "o" => self.o_color = value,
            "offloadSeconds" => self.offload_seconds = value,
            "transientActionV2" => self.transient_action_v2 = value != 0,
            "offloadMinutes" => self.offload_seconds = value * 60,
            "waveformSensitivity" => self.waveform_sensitivity = value,
            "ctrlSpaceMode" | "ctrl_space_mode" => self.ctrl_space_mode = value,
            "ctrlSpaceOutput" | "ctrl_space_output" => self.ctrl_space_output = value,
            "wakewordSensitivity" | "wakeword_sensitivity" => {
                self.wakeword_sensitivity = value.clamp(0, 100)
            }
            _ => { self.extra.insert(key.to_string(), value.to_string()); }
        }
    }

    fn set_multi_string_field(&mut self, key: &str, values: &[String]) {
        match key {
            "widgetModels" => self.widget_models = values.to_vec(),
            "cloudWidgetModels" => self.cloud_widget_models = values.to_vec(),
            "favoriteModels" => self.favorite_models = values.to_vec(),
            "wakeWords" => self.wake_words = values.to_vec(),
            "closeWords" => self.close_words = values.to_vec(),
            "modelLanguages" => {
                self.model_languages = values
                    .iter()
                    .filter_map(|entry| entry.split_once('='))
                    .map(|(model, lang)| (model.trim().to_string(), lang.trim().to_string()))
                    .filter(|(model, lang)| !model.is_empty() && !lang.is_empty())
                    .collect();
            }
            "modelParams" => {
                self.model_params = values
                    .iter()
                    .filter_map(|entry| {
                        entry.split_once('=').and_then(|(k, v)| {
                            let k = k.trim().to_string();
                            let v = v.trim().to_string();
                            if k.is_empty() { None } else { Some((k, v)) }
                        })
                    })
                    .collect();
            }
            _ => {
                // Store as comma-joined fallback
                self.extra.insert(key.to_string(), values.join(","));
            }
        }
    }

    // ── Per-model language memory ──

    /// The language that applies to `model`: the user's explicit choice for
    /// that model, else the global default (itself defaulting to "Auto").
    pub fn language_for_model(&self, model: &str) -> String {
        self.model_languages
            .get(model)
            .cloned()
            .unwrap_or_else(|| {
                let global = self.selected_language.trim();
                if global.is_empty() {
                    "Auto".to_string()
                } else {
                    global.to_string()
                }
            })
    }

    /// Remember `lang` for `model`. Passing "" removes the entry so the model
    /// falls back to the global default again.
    pub fn set_language_for_model(&mut self, model: &str, lang: &str) {
        let model = model.trim();
        if model.is_empty() {
            return;
        }
        if lang.trim().is_empty() {
            self.model_languages.remove(model);
        } else {
            self.model_languages
                .insert(model.to_string(), lang.trim().to_string());
        }
    }

    /// Persist just the per-model language map (dashboard dropdown writes).
    pub fn save_model_languages(&self) -> QuickSttResult<()> {
        let pairs: Vec<String> = self
            .model_languages
            .iter()
            .map(|(model, lang)| format!("{model}={lang}"))
            .collect();
        #[cfg(target_os = "windows")]
        {
            Self::save_multi_string_windows("modelLanguages", &pairs)
        }
        #[cfg(not(target_os = "windows"))]
        {
            self.save_to_toml()
        }
    }

    /// Persist per-model parameter overrides ("model_dir|key=value").
    pub fn save_model_params(&self) -> QuickSttResult<()> {
        let pairs: Vec<String> = self
            .model_params
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        #[cfg(target_os = "windows")]
        {
            Self::save_multi_string_windows("modelParams", &pairs)
        }
        #[cfg(not(target_os = "windows"))]
        {
            self.save_to_toml()
        }
    }

    /// Persist entire settings object — used by Settings UI
    pub fn save_all(&self) -> QuickSttResult<()> {
        #[cfg(target_os = "windows")]
        {
            // Field-by-field Registry write + TOML mirror for migration
            let key = open_settings_key_writable()?;
            let write_str = |name: &str, val: &str| -> QuickSttResult<()> {
                let wide: Vec<u16> = val.encode_utf16().chain(std::iter::once(0)).collect();
                let wname = to_wide(name);
                unsafe {
                    let data = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
                    RegSetValueExW(key, PCWSTR(wname.as_ptr()), 0, REG_SZ, Some(data))?;
                }
                Ok(())
            };
            let write_dword = |name: &str, val: u32| -> QuickSttResult<()> {
                let wname = to_wide(name);
                unsafe {
                    let data = std::slice::from_raw_parts(&val as *const u32 as *const u8, 4);
                    RegSetValueExW(key, PCWSTR(wname.as_ptr()), 0, REG_DWORD, Some(data))?;
                }
                Ok(())
            };
            let write_multi = |name: &str, vals: &[String]| -> QuickSttResult<()> {
                let wname = to_wide(name);
                let mut data: Vec<u16> = Vec::new();
                for v in vals { data.extend(v.encode_utf16()); data.push(0); }
                data.push(0);
                unsafe {
                    let bytes = std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len()*2);
                    RegSetValueExW(key, PCWSTR(wname.as_ptr()), 0, REG_MULTI_SZ, Some(bytes))?;
                }
                Ok(())
            };
            let _ = write_str("selectedModel", &self.selected_model);
            let _ = write_str("selectedLanguage", &self.selected_language);
            let _ = write_multi("widgetModels", &self.widget_models);
            let _ = write_multi("cloudWidgetModels", &self.cloud_widget_models);
            let _ = write_multi("favoriteModels", &self.favorite_models);
            let _ = write_multi("wakeWords", &self.wake_words);
            let _ = write_multi("closeWords", &self.close_words);
            // Per-model language memory ("model=language" pairs).
            let model_lang_pairs: Vec<String> = self
                .model_languages
                .iter()
                .map(|(model, lang)| format!("{model}={lang}"))
                .collect();
            let _ = write_multi("modelLanguages", &model_lang_pairs);
            // Per-model parameter overrides ("model_dir|key=value").
            let param_pairs: Vec<String> = self
                .model_params
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            let _ = write_multi("modelParams", &param_pairs);
            let _ = write_str("wakeEngine", &self.wake_engine);
            let _ = write_str("porcupineAccessKey", &self.porcupine_access_key);
            let _ = write_str("recordingDir", &self.recording_dir);
            let _ = write_str("autoOffload", if self.auto_offload { "true" } else { "false" });
            let _ = write_dword("offloadSeconds", self.offload_seconds);
            let _ = write_str("autoModelLoad", if self.auto_model_load { "true" } else { "false" });
            let _ = write_str("startupEnabled", if self.startup_enabled { "true" } else { "false" });
            let _ = write_str("startupBackground", if self.startup_background { "true" } else { "false" });
            let _ = write_str("specialCommands", if self.special_commands { "true" } else { "false" });
            let _ = write_str("haptics", if self.haptics { "true" } else { "false" });
            let _ = write_str("sound", if self.sound { "true" } else { "false" });
            let _ = write_str("widgetFlexible", if self.widget_flexible { "true" } else { "false" });
            let _ = write_str("firstLaunch", if self.first_launch { "true" } else { "false" });
            let _ = write_str("setupCompleted", if self.setup_completed { "true" } else { "false" });
            let _ = write_str("onboardingCompleted", if self.onboarding_completed { "true" } else { "false" });
            let _ = write_dword("pillWidth", self.pill_width);
            let _ = write_dword("pillHeight", self.pill_height);
            let _ = write_dword("pillRadius", self.pill_radius);
            let _ = write_dword("pillDock", self.pill_dock);
            let _ = write_dword("activeOpacity", self.active_opacity);
            let _ = write_dword("iconSize", self.icon_size);
            let _ = write_dword("trayIconSize", self.tray_icon_size);
            let _ = write_dword("txtOpacity", self.txt_opacity);
            let _ = write_dword("txtSize", self.txt_size);
            let _ = write_dword("r", self.r_color);
            let _ = write_dword("o", self.o_color);
            let _ = write_str("showWaveform", if self.show_waveform { "true" } else { "false" });
            let _ = write_dword("waveformSensitivity", self.waveform_sensitivity);
            let _ = write_str("smartLifeAccountMode", &self.smart_life_account_mode);
            let _ = write_str("smartLifeEndpoint", &self.smart_life_endpoint);
            let _ = write_str("smartLifeAccessId", &self.smart_life_access_id);
            let _ = write_str("smartLifeAccessKey", &self.smart_life_access_key);
            let _ = write_str("smartLifeDeveloperUid", &self.smart_life_developer_uid);
            let _ = write_str("smartLifeUsername", &self.smart_life_username);
            let _ = write_str("smartLifePassword", &self.smart_life_password);
            let _ = write_str("smartLifeCountryCode", &self.smart_life_country_code);
            let _ = write_str("smartLifeSchema", &self.smart_life_schema);
            let _ = write_str("haUrl", &self.ha_url);
            let _ = write_str("haToken", &self.ha_token);
            let _ = write_str("androidTvAutoScan", if self.android_tv_auto_scan { "true" } else { "false" });
            let _ = write_str("alwaysOnPill", if self.always_on_pill { "true" } else { "false" });
            let _ = write_str("ctrlSpaceEnabled", if self.ctrl_space_enabled { "true" } else { "false" });
            let _ = write_dword("ctrlSpaceMode", self.ctrl_space_mode);
            let _ = write_dword("ctrlSpaceOutput", self.ctrl_space_output);
            let _ = write_str("onCommandTranscription", if self.on_command_transcription { "true" } else { "false" });
            let _ = write_str("wakeWordMode", &self.wake_word_mode);
            let _ = write_dword("wakewordSensitivity", self.wakeword_sensitivity);
            let _ = write_dword("vadSensitivity", self.vad_sensitivity);
            let _ = write_str("autoStopSilence", if self.auto_stop_silence { "true" } else { "false" });
            let _ = write_dword("silenceDuration", self.silence_duration);
            let _ = write_str("cleanDisfluencies", if self.clean_disfluencies { "true" } else { "false" });
            let _ = write_dword("disfluencyEngine", self.disfluency_engine.min(3));
            let _ = write_str("agenticEnabled", if self.agentic_enabled { "true" } else { "false" });
            let _ = write_str("agenticProvider", &self.agentic_provider);
            let _ = write_str("agenticBaseUrl", &self.agentic_base_url);
            let _ = write_str("agenticModel", &self.agentic_model);
            let _ = write_str("agenticPrompt", &self.agentic_prompt);
            let _ = write_multi(
                "agenticApiKeys",
                &self
                    .agentic_api_keys
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>(),
            );
            let _ = write_multi("agenticModels", &flatten_kv_lists(&self.agentic_models));
            let _ = write_multi(
                "agenticCustomModels",
                &flatten_kv_lists(&self.agentic_custom_models),
            );
            let _ = write_str("agentBackend", &self.agent_backend);
            let _ = write_str("harnessBinary", &self.harness_binary);
            let _ = write_str("harnessWorkdir", &self.harness_workdir);
            let _ = write_str("harnessArgs", &self.harness_args);
            let _ = write_str("harnessModel", &self.harness_model);
            let _ = write_str("harnessAgent", &self.harness_agent);
            let _ = write_dword("harnessTimeoutSecs", self.harness_timeout_secs.clamp(10, 1800));
            let _ = write_str("harnessAutoApprove", if self.harness_auto_approve { "true" } else { "false" });
            let _ = write_str("assistantMuted", if self.assistant_muted { "true" } else { "false" });
            let _ = write_str("harnessOutput", &self.harness_output);
            let _ = write_multi("harnessCustomModels", &self.harness_custom_models);
            let _ = write_multi(
                "harnessSessions",
                &self
                    .harness_sessions
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>(),
            );
            let _ = write_str("dashSidebarCollapsed", if self.dash_sidebar_collapsed { "true" } else { "false" });
            let _ = write_dword("dashSidebarWidth", self.dash_sidebar_width.clamp(225, 280));
            let _ = write_str("historyEnabled", if self.history_enabled { "true" } else { "false" });
            let _ = write_str("lrcEnabled", if self.lrc_enabled { "true" } else { "false" });
            let _ = write_str("wwHeyJarvis", if self.ww_hey_jarvis { "true" } else { "false" });
            let _ = write_str("wwJarvis", if self.ww_jarvis { "true" } else { "false" });
            let _ = write_str("wwAlexa", if self.ww_alexa { "true" } else { "false" });
            let _ = write_str("wwAgent", if self.ww_agent { "true" } else { "false" });
            let _ = write_str("wwHem", if self.ww_hem { "true" } else { "false" });
            let _ = write_dword("clapAction", self.clap_action);
            let _ = write_dword("snapAction", self.snap_action);
            let _ = write_dword("transientAction", self.transient_action);
            let _ = write_dword("transientActionV2", if self.transient_action_v2 { 1 } else { 0 });
            let _ = write_str("selectedMicrophone", &self.selected_microphone);
            let _ = write_str("modelPriority", &self.model_priority.to_string());
            let _ = write_str("showWidget", if self.show_widget { "true" } else { "false" });
            let _ = write_str("assistantEnabled", if self.assistant_enabled { "true" } else { "false" });
            let _ = write_str("ttsEnabled", if self.tts_enabled { "true" } else { "false" });
            let _ = write_str("ttsVoice", &self.tts_voice);
            let _ = write_str("browserPref", &self.browser_pref);
            let _ = write_str("braveProfile", &self.brave_profile);
            let _ = write_str("chromeProfile", &self.chrome_profile);
            let _ = write_str("firefoxProfile", &self.firefox_profile);
            let _ = write_str("defaultMediaPlatform", &self.default_media_platform);
            let _ = write_str("agentWakeword", &self.agent_wakeword);
            let _ = write_str("sttSleepword", &self.stt_sleepword);
            let _ = write_str("agentSleepword", &self.agent_sleepword);
            unsafe { let _ = RegCloseKey(key); }
            let _ = self.save_to_toml();
            return Ok(());
        }
        #[cfg(not(target_os = "windows"))]
        {
            return self.save_to_toml();
        }
    }

    /// Build `MediaPrefs` from current browser/profile settings.
    pub fn media_prefs(&self) -> crate::actions::media::MediaPrefs {
        crate::actions::media::MediaPrefs {
            browser_pref: self.browser_pref.clone(),
            brave_profile: self.brave_profile.clone(),
            chrome_profile: self.chrome_profile.clone(),
            firefox_profile: self.firefox_profile.clone(),
        }
    }

    /// Normalize a wakeword phrase (`hey_jarvis` / `hey jarvis` / `alexa` / `alex`).
    pub fn normalize_wakeword_phrase(raw: &str) -> String {
        let norm = raw.trim().to_lowercase().replace('_', " ");
        match norm.as_str() {
            "" | "off" | "none" => String::new(),
            "hey jarvis" | "jarvis" => "hey jarvis".to_string(),
            "alexa" | "alex" => "alexa".to_string(),
            _ => norm,
        }
    }

    /// Returns whether `phrase` is currently enabled as a voice wakeword for STT transcription.
    pub fn is_stt_wakeword_enabled(&self, phrase: &str) -> bool {
        match Self::normalize_wakeword_phrase(phrase).as_str() {
            "hey jarvis" => self.ww_hey_jarvis,
            "alexa" => self.ww_alexa,
            _ => false,
        }
    }

    /// Assign the Agentic wakeword (`""`, `"hey jarvis"`, or `"alexa"`).
    /// Rejects conflicting assignment if that wakeword is already active for STT transcription.
    pub fn try_assign_agent_wakeword(&mut self, phrase: &str) -> Result<(), String> {
        let norm = Self::normalize_wakeword_phrase(phrase);
        if !norm.is_empty() && self.is_stt_wakeword_enabled(&norm) {
            return Err(format!(
                "\"{}\" is already active for Transcription. Disable it for Transcription first.",
                norm
            ));
        }
        self.agent_wakeword = norm;
        Ok(())
    }

    /// Enable or disable an STT transcription wakeword, rejecting a wakeword
    /// currently dedicated to Agentic mode.
    pub fn try_toggle_stt_wakeword(&mut self, phrase: &str, on: bool) -> Result<(), String> {
        let norm = Self::normalize_wakeword_phrase(phrase);
        if on && !norm.is_empty() && Self::normalize_wakeword_phrase(&self.agent_wakeword) == norm {
            return Err(format!(
                "\"{}\" is already assigned to Agentic mode. A wakeword cannot trigger both modes.",
                norm
            ));
        }
        match norm.as_str() {
            "hey jarvis" => self.ww_hey_jarvis = on,
            "alexa" => self.ww_alexa = on,
            _ => {}
        }
        Ok(())
    }

    /// Ensure loaded settings can never have the same wakeword active for both modes.
    pub fn enforce_wakeword_exclusivity(&mut self) {
        let agent = Self::normalize_wakeword_phrase(&self.agent_wakeword);
        self.agent_wakeword = agent.clone();
        if agent == "hey jarvis" {
            self.ww_hey_jarvis = false;
        } else if agent == "alexa" {
            self.ww_alexa = false;
        }
    }

    /// Get the data root directory
    pub fn data_root() -> PathBuf {
        if let Ok(exe_path) = std::env::current_exe() {
            if let Some(exe_dir) = exe_path.parent() {
                // Prefer side-by-side data dir if it exists (portable)
                let candidate = exe_dir.join("data");
                if candidate.exists() {
                    return exe_dir.to_path_buf();
                }
                // Also check exe_dir itself has models
                if exe_dir.join("models").exists() {
                    return exe_dir.to_path_buf();
                }
            }
        }
        #[cfg(target_os = "windows")]
        {
            if let Ok(appdata) = std::env::var("APPDATA") {
                return PathBuf::from(appdata).join("QuickSTT");
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            if let Some(data_dir) = dirs::data_dir() {
                return data_dir.join("QuickSTT");
            }
            if let Ok(home) = std::env::var("HOME") {
                return PathBuf::from(home).join(".local").join("share").join("QuickSTT");
            }
        }
        PathBuf::from(".")
    }

    /// Get the models root directory
    pub fn models_root() -> PathBuf {
        Self::data_root().join(DEFAULT_MODELS_DIR)
    }

    /// Get the recording directory
    pub fn recording_dir(&self) -> PathBuf {
        if self.recording_dir.is_empty() {
            Self::data_root().join(DEFAULT_REC_DIR)
        } else {
            PathBuf::from(&self.recording_dir)
        }
    }
}

// ── Windows Registry helpers (Windows only) ──
#[cfg(target_os = "windows")]
fn open_settings_key() -> QuickSttResult<HKEY> {
    let subkey = to_wide(REGISTRY_KEY);
    let mut hkey = HKEY::default();
    unsafe {
        RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(subkey.as_ptr()), 0, KEY_READ, &mut hkey)?;
    }
    Ok(hkey)
}

#[cfg(target_os = "windows")]
fn open_settings_key_writable() -> QuickSttResult<HKEY> {
    let subkey = to_wide(REGISTRY_KEY);
    let mut hkey = HKEY::default();
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER, PCWSTR(subkey.as_ptr()), 0, None,
            REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut hkey, None,
        )?;
    }
    Ok(hkey)
}

#[cfg(target_os = "windows")]
fn read_string(key: HKEY, name: &str) -> Option<String> {
    let wide_name = to_wide(name);
    let mut data_type = REG_VALUE_TYPE::default();
    let mut size = 0u32;
    unsafe {
        let status = RegQueryValueExW(key, PCWSTR(wide_name.as_ptr()), None, Some(&mut data_type), None, Some(&mut size));
        if status.is_err() || size == 0 { return None; }
        let mut buf = vec![0u8; size as usize];
        let status = RegQueryValueExW(key, PCWSTR(wide_name.as_ptr()), None, Some(&mut data_type), Some(buf.as_mut_ptr()), Some(&mut size));
        if status.is_err() { return None; }
        let wide_slice = std::slice::from_raw_parts(buf.as_ptr() as *const u16, (size / 2) as usize);
        let trimmed = if wide_slice.last() == Some(&0) { &wide_slice[..wide_slice.len()-1] } else { wide_slice };
        String::from_utf16(trimmed).ok()
    }
}

#[cfg(target_os = "windows")]
fn read_dword(key: HKEY, name: &str) -> Option<u32> {
    let wide_name = to_wide(name);
    let mut data_type = REG_VALUE_TYPE::default();
    let mut value = 0u32;
    let mut size = 4u32;
    unsafe {
        let status = RegQueryValueExW(key, PCWSTR(wide_name.as_ptr()), None, Some(&mut data_type), Some(&mut value as *mut u32 as *mut u8), Some(&mut size));
        if status.is_err() { return None; }
    }
    Some(value)
}

#[cfg(target_os = "windows")]
fn read_bool(key: HKEY, name: &str) -> Option<bool> {
    if let Some(s) = read_string(key, name) { return Some(s.eq_ignore_ascii_case("true") || s == "1"); }
    read_dword(key, name).map(|v| v != 0)
}

#[cfg(target_os = "windows")]
fn read_multi_string(key: HKEY, name: &str) -> Option<Vec<String>> {
    let wide_name = to_wide(name);
    let mut data_type = REG_VALUE_TYPE::default();
    let mut size = 0u32;
    unsafe {
        let status = RegQueryValueExW(key, PCWSTR(wide_name.as_ptr()), None, Some(&mut data_type), None, Some(&mut size));
        if status.is_err() || size == 0 { return None; }
        let mut buf = vec![0u8; size as usize];
        let status = RegQueryValueExW(key, PCWSTR(wide_name.as_ptr()), None, Some(&mut data_type), Some(buf.as_mut_ptr()), Some(&mut size));
        if status.is_err() { return None; }
        let wide_slice = std::slice::from_raw_parts(buf.as_ptr() as *const u16, (size / 2) as usize);
        let mut result = Vec::new();
        let mut current = Vec::new();
        for &ch in wide_slice {
            if ch == 0 {
                if current.is_empty() { break; }
                if let Ok(s) = String::from_utf16(&current) { result.push(s); }
                current.clear();
            } else { current.push(ch); }
        }
        if result.is_empty() { None } else { Some(result) }
    }
}

#[cfg(target_os = "windows")]
fn to_wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() }

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn test_settings_default() {
        let settings = Settings::default();
        assert_eq!(settings.wake_engine, DEFAULT_WAKE_ENGINE);
        assert_eq!(settings.wake_words, vec!["hey jarvis"]);
        assert_eq!(settings.pill_width, DEFAULT_PILL_WIDTH);
        assert_eq!(settings.pill_height, DEFAULT_PILL_HEIGHT);
        assert!(settings.first_launch);
        assert!(!settings.setup_completed);
        // Clap-Start is opt-in: the implicit default must stay Disabled.
        assert_eq!(settings.transient_action, 2);
        assert_eq!(default_transient_action(), 2);
        let without_key = toml::to_string(&settings)
            .unwrap()
            .lines()
            .filter(|l| !l.starts_with("transient_action"))
            .collect::<Vec<_>>()
            .join("\n");
        let back: Settings = toml::from_str(&without_key).unwrap();
        assert_eq!(back.transient_action, 2);
    }
    /// Wakeword + VAD sensitivity must default FULL (100): a mid-scale
    /// default made the default install almost deaf (wakewords needed a
    /// loud, close voice; quiet talkers lost syllables).
    #[test]
    fn test_sensitivity_defaults_full() {
        let settings = Settings::default();
        assert_eq!(settings.wakeword_sensitivity, 100);
        assert_eq!(settings.vad_sensitivity, 100);
        assert_eq!(default_wakeword_sensitivity(), 100);
        assert_eq!(default_vad_sensitivity(), 100);
        // Serialization round-trips through the serde defaults too, so a
        // fresh config that omits both keys lands on 100 as well.
        let toml = toml::to_string(&settings).unwrap();
        let raw = toml.replace("wakeword_sensitivity = 100", "");
        let raw = raw.replace("vad_sensitivity = 100", "");
        let back: Settings = toml::from_str(&raw).unwrap();
        assert_eq!(back.wakeword_sensitivity, 100);
        assert_eq!(back.vad_sensitivity, 100);
    }
    #[test] fn test_data_root() {
        let root = Settings::data_root();
        assert!(root.is_absolute() || root == PathBuf::from("."));
    }
    #[test] fn test_models_root() {
        let models = Settings::models_root();
        assert!(models.ends_with("models"));
    }
    #[test] fn test_recording_dir_default() {
        let settings = Settings::default();
        let dir = settings.recording_dir();
        assert!(dir.ends_with("Recordings"));
    }
    #[test] fn test_recording_dir_custom() {
        let mut settings = Settings::default();
        settings.recording_dir = "/tmp/custom".to_string();
        let dir = settings.recording_dir();
        assert_eq!(dir, PathBuf::from("/tmp/custom"));
    }
    #[test] fn test_config_file_path() {
        let p = Settings::config_file_path();
        assert!(p.to_string_lossy().contains("QuickSTT"));
    }
    #[test] fn test_toml_roundtrip() {
        let mut s = Settings::default();
        s.selected_model = "Vosk Small En".into();
        s.pill_width = 400;
        s.assistant_enabled = false;
        s.browser_pref = "chrome".into();
        s.chrome_profile = "Profile 2".into();
        s.default_media_platform = "spotify".into();
        s.stt_sleepword = "that is all".into();
        s.agent_sleepword = "over".into();
        s.ww_alexa = false;
        assert!(s.try_assign_agent_wakeword("alexa").is_ok());
        // Conflict: Alexa cannot also be assigned to STT while assigned to Agentic.
        assert!(s.try_toggle_stt_wakeword("alexa", true).is_err());
        let toml_str = toml::to_string(&s).unwrap();
        let back: Settings = toml::from_str(&toml_str).unwrap();
        assert_eq!(back.selected_model, "Vosk Small En");
        assert_eq!(back.pill_width, 400);
        assert!(!back.assistant_enabled);
        assert_eq!(back.browser_pref, "chrome");
        assert_eq!(back.chrome_profile, "Profile 2");
        assert_eq!(back.default_media_platform, "spotify");
        assert_eq!(back.agent_wakeword, "alexa");
        assert_eq!(back.stt_sleepword, "that is all");
        assert_eq!(back.agent_sleepword, "over");
        assert!(!back.ww_alexa);
        let mp = back.media_prefs();
        assert_eq!(mp.profile_for(crate::actions::media::BrowserKind::Chrome), Some("Profile 2"));
        assert_eq!(mp.profile_for(crate::actions::media::BrowserKind::Brave), None);
    }
}
