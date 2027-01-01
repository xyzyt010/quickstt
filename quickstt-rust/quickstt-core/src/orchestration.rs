use crate::error::QuickSttResult;
use crate::models::catalog;
use crate::settings::Settings;
use crate::wakeword_loader;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tracing::{info, warn};

#[cfg(feature = "audio-capture")]
use crate::audio::capture::AudioCaptureManager;
#[cfg(feature = "audio-capture")]
use crate::audio::pipeline::{SegmenterEvent, SpeechSegmenter};

/// Mirror of `audio::conditioner::HEALTH_OK` that exists without the
/// `audio-capture` feature, so the `input_health` state field can always be
/// constructed (only the capture path ever changes it).
#[cfg(not(feature = "audio-capture"))]
const HEALTH_OK: u8 = 0;

#[derive(Clone, Debug, PartialEq)]
pub enum AppMode {
    Idle,
    WakewordListening,
    Recording,
    Transcribing,
}

#[derive(Clone, Debug)]
pub struct ModelEntry {
    pub name: String,
    pub installed: bool,
    pub size_mb: u32,
    pub engine_family: String,
    pub languages: Vec<String>,
    pub accuracy: u8,
    pub speed: u8,
    pub blurb: String,
}

/// One row in the Agent-chat activity timeline (thinking block, tool call, or
/// a status note). Mirrored into Slint as a collapsible dropdown list.
#[derive(Clone, Debug)]
pub struct AgentActivity {
    pub id: u64,
    /// 0 = thinking, 1 = tool call, 2 = status/note
    pub kind: u8,
    pub title: String,
    pub detail: String,
    /// 0 = running, 1 = done, 2 = error/stopped
    pub status: u8,
    pub elapsed_ms: u64,
}

#[derive(Clone)]
pub struct AppState {
    pub mode: AppMode,
    pub transcript_buffer: String,
    pub partial_result: String,
    pub wakeword_confidence: f32,
    pub settings: Settings,
    pub discovered_wakewords: Vec<String>,
    pub status_message: String,
    pub audio_level: u8,
    pub model_entries: Vec<ModelEntry>,
    /// Models hidden because their engine has no runtime on this OS
    /// (e.g. sherpa-onnx / Moonshine on Linux), with the reason — the
    /// dashboard shows this so the list never looks broken.
    pub platform_hidden_models: Vec<String>,
    pub selected_model: usize,
    pub selected_language: String,
    pub model_offloaded: bool,
    pub wakeword_active: bool,
    pub widget_visible: bool,
    /// True while the foreground capture stream is open (mic live).
    pub mic_open: bool,
    pub download_progress: u8,
    pub is_downloading: bool,
    pub download_status: String,
    /// Active download identity + byte-accurate progress (dashboard MB/s UI).
    pub download_name: String,
    pub download_file_label: String,
    pub download_received_bytes: u64,
    pub download_total_bytes: u64,
    pub download_speed_bps: f64,
    pub download_speed_text: String,
    pub download_bytes_text: String,
    /// Hardware-aware recommendation (entry index into model_entries).
    pub recommended_model: Option<usize>,
    pub recommend_reason: String,
    pub hardware_summary: String,
    /// A GPU that can use the on-demand Vulkan/DirectML pack was
    /// detected (Vulkan loader present or discrete adapter).
    pub gpu_detected: bool,
    /// A GPU pack asset exists for this OS/arch + app version.
    pub gpu_pack_supported: bool,
    /// Dashboard catalog UI state (search).
    pub catalog_search: String,
    /// Agentic LLM cleanup: last status line shown on the Agentic tab
    /// ("Fetched 42 models", "Fetch failed: …"). Purely presentational.
    pub agentic_status: String,
    /// True once the segmenter VAD opened at least once in the current turn
    /// (set on SpeechStarted/SpeechContinues, reset on Start/StopListening).
    /// The UI ghost-turn auto-cancel reads this: same VAD that decides what
    /// gets transcribed decides whether a trigger heard anything — a fixed
    /// 0–100 level threshold can never do that in a loud room.
    pub session_saw_speech: bool,
    /// Consecutive identical ghost-singleton turn results (loop breaker).
    pub last_ghost_text: String,
    pub ghost_run: u32,
    /// Persistent per-turn transcription history (dashboard History section,
    /// newest first) + a bump counter so the UI re-syncs only on change.
    pub history: Vec<crate::history::HistoryItem>,
    pub history_seq: u64,
    /// `created_ms` of the row created by the last successful history push
    /// (0 = no row for the current turn). The post-cleanup text swap in the
    /// UI loop only rewrites `history[0]` while it still carries this stamp —
    /// with history backup OFF nothing was pushed and the head row belongs
    /// to an older turn and must stay untouched.
    pub history_push_ms: u64,
    /// Number of in-flight `stt-transcribe` threads (segments + final flush).
    /// Non-zero keeps the turn non-settled until the last segment lands in
    /// `transcript_buffer`, so turn-end post-processing sees the whole text.
    pub pending_transcribes: u32,
    /// Generation of the in-flight transcribe jobs. Bumped by
    /// `AbortTranscribe` (UI watchdog / pill cancel): jobs spawned under an
    /// older epoch drop their result instead of delivering it late into a
    /// newer turn (stale text pasted into the wrong window).
    pub transcribe_epoch: u64,
    /// Utterance ordering: each dispatched segment/flush takes the next
    /// `utterance_seq_next`; results run on their own threads and finish
    /// in arbitrary order (a short final sentence beats four long ones),
    /// so they are APPLIED (buffer append + history) strictly in seq
    /// order via `utterance_holdback`. Without this the pasted turn read
    /// "sentence 5, sentence 1, sentence 2, ..." — the model was fine,
    /// the app appended completion-order.
    pub utterance_seq_next: u64,
    /// Next seq allowed to apply; advances as the holdback drains.
    pub utterance_seq_apply: u64,
    /// Results that finished before their predecessors, keyed by seq.
    pub utterance_holdback: std::collections::HashMap<u64, PendingUtterance>,
    /// Dashboard provider filter ("Local" / "Groq" / "OpenAI" / "DeepGram").
    /// Filters the Model dropdown. Default "Local"; follows the provider of
    /// the active model when the user picks one.
    pub active_provider: String,
    /// Last selected model name per provider (provider -> name), so picking
    /// a provider restores the user's model for it instead of always
    /// jumping to the first entry.
    pub last_by_provider: std::collections::HashMap<String, String>,
    /// model_dir whose inline API-key Connect box is open ("" = none).
    pub connect_for: String,
    /// Hardware-fit note for the cleanup engine (RAM-budgeted pick).
    pub recommend_cleanup_note: String,
    /// Retrigger guard: after an explicit StopListening, background
    /// wakeword/clap triggers are ignored for a short window so a leftover
    /// sound cannot instantly reopen the session the user just closed
    /// ("keeps trying to turn transcription back on").
    pub trigger_cooldown_until: Option<std::time::Instant>,
    /// True while the current capture/transcribe turn belongs to the AI
    /// voice assistant (`Ctrl+Alt+Space` or Agentic wakeword) rather than dictation.
    pub assistant_mode_active: bool,
    /// True while `AudioControlCommand::Close` is still flushing pending WAV audio.
    /// Prevents the UI poll timer from prematurely assuming a session is settled.
    pub closing_audio: Arc<std::sync::atomic::AtomicBool>,
    /// True once a configured sleepword was matched in the current session,
    /// discarding any trailing text chunks from the same shutting-down turn.
    pub sleepword_triggered: bool,
    /// True while Needle 3 / media search / OS action is executing.
    pub assistant_busy: bool,
    /// Last user-visible assistant reply or action status.
    pub assistant_status: String,
    /// Last spoken assistant reply text.
    pub assistant_last_reply: String,
    /// Cached media candidates for multi-turn selection ("option 2", UI click).
    pub assistant_options: Vec<crate::actions::MediaCandidate>,
    /// Bumped each time a new assistant reply lands so the UI shows a brief pill alert.
    pub assistant_reply_seq: u64,
    /// Full external-harness answer to paste verbatim (code-safe, no
    /// flattening) when `harness_output` is paste|both. Consumed by the
    /// Slint poll via `assistant_paste_seq`.
    pub assistant_paste_text: String,
    pub assistant_paste_seq: u64,
    /// Agent-chat transcript (kind, text): 0 = user, 1 = agent, 2 = system.
    /// Mirrored into the chat window by the Slint poll on `assistant_chat_seq`.
    pub assistant_chat: Vec<(u8, String)>,
    /// Bumped on every chat append.
    pub assistant_chat_seq: u64,
    /// Live activity timeline for the current/last agent turn (thinking,
    /// tool calls, status) + bump counter for the Slint mirror.
    pub assistant_activity: Vec<AgentActivity>,
    pub assistant_activity_seq: u64,
    /// Short changing line shown in the collapsed activity header.
    pub assistant_activity_summary: String,
    /// Turn start (unix ms) + last measured elapsed time.
    pub assistant_turn_started_ms: u64,
    pub assistant_elapsed_ms: u64,
    /// Token/cost usage reported by the active harness stream.
    pub assistant_usage: crate::models::harness::HarnessUsage,
    /// Bumped when memory is updated so the UI can refresh its editor.
    pub assistant_memory_seq: u64,
    /// Turn generation: bumped on every new assistant query and on
    /// CancelAssistant. Workers capture it at submit and drop their
    /// result when it no longer matches (cancelled or superseded).
    pub assistant_epoch: u64,
    /// Pocket TTS *engine* download (dashboard progress bar, 0-100).
    pub tts_engine_downloading: bool,
    pub tts_engine_progress: u8,
    /// Selected Pocket TTS *voice* download (dashboard progress bar, 0-100).
    pub tts_voice_downloading: bool,
    pub tts_voice_progress: u8,
    /// Needle 3 model + runtime download (dashboard progress bar, 0-100).
    pub assistant_downloading: bool,
    pub assistant_download_progress: u8,
    /// Session generation counter, bumped by the core on EVERY real session
    /// start (PTT press, agentic PTT, wakeword/clap trigger). The UI uses it
    /// to detect the start of a turn deterministically instead of guessing
    /// from derived display state: the old `was_live` edge detector could miss
    /// a restart when the previous turn's "Transcribing…" tail was still
    /// latched, which left the previous turn's auto-stop timers pointing at
    /// the new session. That is the bug that made "auto-close on silence"
    /// fire inside a held push-to-talk turn, and the phantom "session start"
    /// that re-expanded the pill right after the turn had finished.
    pub session_seq: u64,
    /// Live input health of the foreground capture stream (see
    /// `audio::conditioner::HEALTH_*`): a railed/over-driven mic or a dead
    /// one. The background wakeword path already refuses to trigger on it;
    /// the foreground dictation path used to transcribe the noise wall
    /// anyway (Mint: a railed mic produced a full hallucinated turn on every
    /// push-to-talk). The UI surfaces it as an alert instead.
    pub input_health: u8,
}

impl AppState {
    pub fn new(settings: Settings) -> Self {
        // Restore the persisted Pocket TTS speaker before anything can speak.
        crate::models::tts::TtsEngine::global().set_voice(&settings.tts_voice);
        Self {
            mode: AppMode::Idle,
            transcript_buffer: String::new(),
            partial_result: String::new(),
            wakeword_confidence: 0.0,
            settings,
            discovered_wakewords: Vec::new(),
            status_message: String::new(),
            audio_level: 0,
            model_entries: Vec::new(),
            selected_model: 0,
            selected_language: "Auto".to_string(),
            model_offloaded: false,
            wakeword_active: false,
            widget_visible: true,
            mic_open: false,
            download_progress: 0,
            is_downloading: false,
            download_status: String::new(),
            download_name: String::new(),
            download_file_label: String::new(),
            download_received_bytes: 0,
            download_total_bytes: 0,
            download_speed_bps: 0.0,
            download_speed_text: String::new(),
            download_bytes_text: String::new(),
            recommended_model: None,
            recommend_reason: String::new(),
            hardware_summary: String::new(),
            gpu_detected: crate::models::gpu_runtime::gpu_detected(),
            gpu_pack_supported: crate::models::gpu_runtime::pack_asset_name().is_some(),
            platform_hidden_models: Vec::new(),
            catalog_search: String::new(),
            agentic_status: String::new(),
            session_saw_speech: false,
            last_ghost_text: String::new(),
            ghost_run: 0,
            history: Vec::new(),
            history_seq: 0,
            history_push_ms: 0,
            pending_transcribes: 0,
            transcribe_epoch: 0,
            utterance_seq_next: 0,
            utterance_seq_apply: 0,
            utterance_holdback: std::collections::HashMap::new(),
            active_provider: "Local".to_string(),
            last_by_provider: std::collections::HashMap::new(),
            connect_for: String::new(),
            recommend_cleanup_note: String::new(),
            trigger_cooldown_until: None,
            assistant_mode_active: false,
            closing_audio: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            sleepword_triggered: false,
            assistant_busy: false,
            assistant_status: String::new(),
            assistant_last_reply: String::new(),
            assistant_options: Vec::new(),
            assistant_reply_seq: 0,
            assistant_paste_text: String::new(),
            assistant_paste_seq: 0,
            assistant_chat: Vec::new(),
            assistant_chat_seq: 0,
            assistant_activity: Vec::new(),
            assistant_activity_seq: 0,
            assistant_activity_summary: String::new(),
            assistant_turn_started_ms: 0,
            assistant_elapsed_ms: 0,
            assistant_usage: crate::models::harness::HarnessUsage::default(),
            assistant_memory_seq: 0,
            assistant_epoch: 0,
            tts_engine_downloading: false,
            tts_engine_progress: 0,
            tts_voice_downloading: false,
            tts_voice_progress: 0,
            assistant_downloading: false,
            assistant_download_progress: 0,
            session_seq: 0,
            input_health: {
                #[cfg(feature = "audio-capture")]
                {
                    crate::audio::conditioner::HEALTH_OK
                }
                #[cfg(not(feature = "audio-capture"))]
                {
                    HEALTH_OK
                }
            },
        }
    }
}

/// One finished transcription awaiting in-order application (see
/// `AppState::utterance_holdback`).
#[derive(Clone, Debug)]
pub struct PendingUtterance {
    pub text: String,
    pub wav_path: std::path::PathBuf,
    pub model: String,
    pub word_times: Vec<(String, f32, f32)>,
}

#[derive(Debug)]
pub enum OrchestratorCommand {
    StartListening,
    /// Start PTT/recording in Voice Assistant mode (`Ctrl+Alt+Space`).
    StartAssistantListening,
    StopListening,
    AudioChunk(Vec<i16>),
    AudioLevel(u8),
    TranscribeChunk(Vec<f32>),
    TextRecognized(String),
    /// A transcribed utterance WITH its source wav: same handling as
    /// [`OrchestratorCommand::TextRecognized`] plus dashboard-history
    /// recording (text + audio copy). Sent by the transcribe threads on
    /// success (even for ghost-filtered empty results — the handler gates
    /// on non-empty text, so nothing extra is stored). `seq` is the
    /// dispatch order; the handler applies results strictly in seq order
    /// (see `utterance_holdback`) so a turn pastes in spoken order.
    UtteranceTranscribed { seq: u64, text: String, wav_path: std::path::PathBuf, model: String, word_times: Vec<(String, f32, f32)> },
    PartialText(String),
    /// Watchdog: the transcription engine stopped responding (hung load or
    /// dead helper). Unstick the turn so the widget never sits in
    /// "Transcribing…" forever; the next turn respawns the engine session.
    AbortTranscribe,
    WakewordTriggered { phrase: String, confidence: f32 },
    /// A clap transient fired with action=Start. Carries the sound kind
    /// ("clap") for logging. Gated on `transient_action == 0`.
    TransientStart(String),
    SelectModel(usize),
    SelectLanguage(String),
    /// Re-run the hardware-aware recommendation (the priority pick, a
    /// language change, or an install changed the inputs).
    RefreshRecommendation,
    /// Select the capture microphone by OS device name ("" = system default).
    /// Applies on next mic open; restarts the live stream when capturing.
    SelectMicrophone(String),
    /// Download + install the model at this catalog index (background thread).
    DownloadModel(usize),
    /// Download + install the on-demand GPU runtime pack (Vulkan/DirectML).
    DownloadGpuRuntime,
    OffloadModel,
    ReloadModel,
    ToggleWakeword(bool),
    SetWakewordSensitivity(u32),
    ShowWidget,
    HideWidget,
    /// Enable background wakeword detection (runs when widget is hidden).
    EnableBackgroundWakeword,
    /// Disable background wakeword detection.
    DisableBackgroundWakeword,
    /// Execute a spoken voice command via Needle 3 + OS controls + Pocket TTS.
    AssistantQuery(String),
    /// Cancel the in-flight assistant turn (chat window Cancel button):
    /// workers drop the reply instead of applying/speaking/pasting it.
    CancelAssistant,
    /// Open candidate #N (1-based) from `assistant_options`.
    AssistantSelectOption(usize),
    /// Download Needle 3 + Cactus runtime assets in the background.
    DownloadAssistant,
    /// Download the Kyutai Pocket TTS engine + ONNX runtime in the background.
    DownloadTts,
    /// Select the Pocket TTS speaker (persisted) and drop a stale runtime.
    SelectTtsVoice(String),
    /// Download the selected speaker embedding in the background.
    DownloadTtsVoice,
}

pub struct AppOrchestrator {
    state: Arc<Mutex<AppState>>,
    tx_cmd: mpsc::Sender<OrchestratorCommand>,
    #[cfg(feature = "audio-capture")]
    #[allow(dead_code)]
    audio_control_tx: std::sync::mpsc::Sender<AudioControlCommand>,
    /// Sender side of the wakeword audio channel. The audio control thread
    /// receives a clone of this each time it opens the mic.
    #[cfg(feature = "audio-capture")]
    #[allow(dead_code)]
    audio_tx: mpsc::Sender<Vec<i16>>,
}

/// Release every persistent STT worker — including the active engine's
/// (the Nemotron report: the selected engine's worker was deliberately
/// kept resident, so the setting appeared to do nothing at all). Each
/// `*_unload` now TERMINATES its worker process (kill + reap via the
/// session `Drop` impls), so the model RAM is provably released — the
/// helper disappears from the process list instead of merely claiming
/// to have freed its context. Every engine re-arms itself lazily on the
/// next turn through its `loaded_model_dir` / `loaded_repo` guard
/// (respawn + reload), so no RAM leaks between turns.
fn unload_all_workers() {
    crate::models::engine::parakeet_unload();
    crate::models::engine::nemotron_unload();
    crate::models::engine::canary_unload();
    crate::models::engine::canary_qwen_unload();
    crate::models::engine::photon_unload();
    // The Agentic assistant (Needle 3) and Pocket TTS follow the SAME
    // onboard/offload contract as the STT workers: they load on first use and
    // release their RAM on the configured idle offload, re-arming lazily on
    // the next command/reply. `unload()` is a cheap no-op when not resident.
    crate::models::assistant::AssistantEngine::global().unload();
    crate::models::tts::TtsEngine::global().unload();
    // Local transcript-cleanup workers: release any loaded filter weights and
    // terminate the helper Python process so even its interpreter RAM is gone
    // while idle. The next turn respawns + reloads lazily.
    crate::models::disfluency::disfluency_unload();
    crate::models::disfluency::disfluency_shutdown();
}

fn model_name_matches(configured: &str, catalog_name: &str) -> bool {    let configured = configured.trim();
    let catalog_name = catalog_name.trim();
    if configured.eq_ignore_ascii_case(catalog_name) {
        return true;
    }

    let strip_suffix = |value: &str| {
        value
            .replace(" (ONNX/Rust)", "")
            .replace(" (onnx/rust)", "")
            .trim()
            .to_string()
    };

    if strip_suffix(configured).eq_ignore_ascii_case(&strip_suffix(catalog_name)) {
        return true;
    }

    // Quant migration: Nemotron Q8_0 (broken, all-<unk>) -> Q4_K_M (working).
    // Old saved selections must keep matching the renamed descriptor.
    let low_cfg = configured.to_lowercase();
    let low_cat = catalog_name.to_lowercase();
    if low_cfg.contains("nemotron") && low_cat.contains("nemotron") {
        return true;
    }
    // Moonshine family alias (v2 base vs streaming naming).
    if low_cfg.contains("moonshine") && low_cat.contains("moonshine") {
        return true;
    }
    // Canary family alias (quant renames).
    if low_cfg.contains("canary") && low_cat.contains("canary") {
        return true;
    }
    // Whisper Large Turbo alias.
    if low_cfg.contains("large") && low_cfg.contains("turbo") && low_cat.contains("large") {
        return true;
    }
    false
}

/// Recompute the smart recommendation from the live entries + fresh hardware
/// probe. Called on startup and whenever inputs change (language, model
/// selection, or an install completing).
pub(crate) fn refresh_recommendation(s: &mut AppState) {
    let hw = crate::engine::HardwareInfo::detect();
    let descs: Vec<catalog::ModelDescriptor> = s
        .model_entries
        .iter()
        .filter_map(|e| {
            catalog::all_descriptors().into_iter().find(|d| d.name == e.name)
        })
        .collect();
    let rec = catalog::recommend_model(
        &descs,
        hw.has_discrete_gpu,
        &hw.vendor,
        &hw.device_name,
        hw.vram_mb,
        hw.system_ram_gb,
        &s.selected_language,
        catalog::RecommendPriority::from_u32(s.settings.model_priority),
    );
    s.hardware_summary = hw.summary();
    // The runner-up is folded into the banner text, so the dashboard can show a
    // real alternative without another property.
    s.recommend_reason = if rec.alt_reason.is_empty() {
        rec.reason
    } else {
        format!("{} Also consider: {}", rec.reason, rec.alt_reason)
    };
    s.recommended_model = rec
        .name
        .and_then(|n| s.model_entries.iter().position(|e| e.name == n));
    // Same RAM-fit logic for the cleanup engine pick.
    let (_, cleanup_note) = catalog::recommend_cleanup_engine(hw.system_ram_gb);
    s.recommend_cleanup_note = cleanup_note;
}

/// Internal commands sent to the dedicated audio-control thread. The audio
/// capture manager, the segmenter, and the live cpal stream are not `Send`
/// (cpal handlers hold raw pointers), so we run them on their own
/// `std::thread` and post these commands over a synchronous channel.
#[cfg(feature = "audio-capture")]
pub enum AudioControlCommand {
    /// Open the wakeword mic and create a fresh [`SpeechSegmenter`].
    Open {
        audio_tx: mpsc::Sender<Vec<i16>>,
        ptt_mode: bool,
    },
    /// Close the wakeword mic and drop the segmenter.
    Close,
}

#[cfg(feature = "audio-capture")]
struct AudioControlState {
    capture: Option<AudioCaptureManager>,
    segmenter: Option<SpeechSegmenter>,
    /// Clap detector (same type as the background thread's, so every mic
    /// path shares one function and one action).
    transient: crate::audio::transient::TransientDetector,
    /// One-chunk isolation arbiter for STOP transients (see background).
    transient_arbiter: crate::audio::transient::TransientArbiter,
}

#[cfg(feature = "audio-capture")]
fn spawn_audio_control_thread(
    state: Arc<Mutex<AppState>>,
    tx_cmd: mpsc::Sender<OrchestratorCommand>,
    audio_rx: mpsc::Receiver<Vec<i16>>,
) -> std::sync::mpsc::Sender<AudioControlCommand> {
    let (tx, rx) = std::sync::mpsc::channel::<AudioControlCommand>();
    std::thread::Builder::new()
        .name("audio-control".to_string())
        .spawn(move || run_audio_control_thread(rx, state, tx_cmd, audio_rx))
        .expect("failed to spawn audio control thread");
    tx
}

#[cfg(feature = "audio-capture")]
fn run_audio_control_thread(
    cmd_rx: std::sync::mpsc::Receiver<AudioControlCommand>,
    state: Arc<Mutex<AppState>>,
    tx_cmd: mpsc::Sender<OrchestratorCommand>,
    mut audio_rx: mpsc::Receiver<Vec<i16>>,
) {
    let mut ctrl = AudioControlState {
        capture: None,
        segmenter: None,
        transient: crate::audio::transient::TransientDetector::new(),
        transient_arbiter: crate::audio::transient::TransientArbiter::new(),
    };

    loop {
        // While a stream is open, drain audio chunks and process them; when no
        // stream is open, block waiting for the next command.
        if ctrl.segmenter.is_some() {
            // We are running. Try commands first so Stop is responsive.
            match cmd_rx.try_recv() {
                Ok(AudioControlCommand::Close) => {
                    close_audio(&mut ctrl, &state, &tx_cmd);
                    continue;
                }
                Ok(AudioControlCommand::Open { .. }) => {
                    // Already running; ignore.
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    info!("Audio control channel disconnected; closing audio capture");
                    close_audio(&mut ctrl, &state, &tx_cmd);
                    return;
                }
            }
            match audio_rx.try_recv() {
                Ok(chunk) => process_audio_chunk(&chunk, &mut ctrl, &state, &tx_cmd),
                Err(mpsc::error::TryRecvError::Empty) => {
                    // Tiny sleep to avoid burning CPU.
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    info!("Audio rx closed while running");
                    close_audio(&mut ctrl, &state, &tx_cmd);
                    return;
                }
            }
        } else {
            // Idle: block waiting for commands.
            match cmd_rx.recv() {
                Ok(AudioControlCommand::Open { audio_tx, ptt_mode }) => {
                    open_audio(&mut ctrl, &state, audio_tx, ptt_mode);
                }
                Ok(AudioControlCommand::Close) => {
                    // Already idle — NOT a no-op. `StopListening` sets
                    // `closing_audio = true` before sending this, and only
                    // `close_audio()` used to clear it. When the stream had
                    // already been torn down (double stop, silence
                    // auto-close after the mic was already closed, a stop
                    // during the assistant tail) the flag stayed latched true
                    // forever, and the UI's "transcribing" includes it — so
                    // the pill sat in "Transcribing…" with a dead mic until
                    // the next real open/close cycle. That latched tail is
                    // also what hid the next turn's birth from the poll and
                    // left the previous turn's auto-stop timers pointing at
                    // it (silence auto-close firing inside a held
                    // push-to-talk turn, phantom "session start" re-expanding
                    // the pill). Settle the flags here too.
                    if let Ok(mut s) = state.lock() {
                        s.mic_open = false;
                        s.closing_audio
                            .store(false, std::sync::atomic::Ordering::Release);
                        if s.pending_transcribes == 0 && s.mode == AppMode::Transcribing {
                            s.mode = AppMode::Idle;
                            s.status_message = "Ready".into();
                        }
                    }
                }
                Err(_) => return,
            }
        }
    }
}

#[cfg(feature = "audio-capture")]
fn open_audio(
    ctrl: &mut AudioControlState,
    state: &Arc<Mutex<AppState>>,
    audio_tx: mpsc::Sender<Vec<i16>>,
    ptt_mode: bool,
) {
    // Instant second press: reuse the live cpal stream, just reset PTT state.
    if let Some(seg) = ctrl.segmenter.as_mut() {
        seg.reset();
        seg.set_ptt_mode(ptt_mode);
        return;
    }
    let preferred = state
        .lock()
        .map(|s| s.settings.selected_microphone.clone())
        .unwrap_or_default();
    let mut manager = AudioCaptureManager::new();
    if let Err(e) = manager.start_wakeword_stream(audio_tx, &preferred) {
        warn!("Failed to open wakeword audio stream: {}", e);
        return;
    }
    let cache_dir = std::env::temp_dir().join("quickstt").join("utterances");
    let mut seg = SpeechSegmenter::new(cache_dir);
    seg.set_ptt_mode(ptt_mode);
    if let Ok(s) = state.lock() {
        seg.set_vad_sensitivity(s.settings.vad_sensitivity);
    }
    // Trigger opens (wakeword/clap, ptt_mode=false) go deaf for 350ms: the
    // trigger sound itself is still in the air when the foreground stream
    // opens, and must never segment, transcribe, or arm the VAD (the
    // "Recognized: Alexa." self-transcription + ~2s turn death). 350ms
    // covers the trigger tail (was 800ms, which ate the first word of
    // one-breath "alexa testing one two three" commands — the command
    // arrived during mic-reopen + deaf and the turn auto-cancelled looking
    // dead). PTT/mic opens stay live (the user is already speaking).
    if !ptt_mode {
        seg.set_deaf_ms(350);
    }
    ctrl.capture = Some(manager);
    ctrl.segmenter = Some(seg);
    // Fresh mic → fresh transient state (open pops must not fire it).
    ctrl.transient.reset();
    ctrl.transient_arbiter.reset();
    if let Ok(mut s) = state.lock() {
        s.mic_open = true;
    }
    info!("Foreground audio capture opened (ptt_mode={ptt_mode})");
}

#[cfg(feature = "audio-capture")]
fn wav_is_silent(path: &std::path::Path) -> bool {
    // Silence gate: never send near-silence to the engine. Parakeet (like
    // most ASR) hallucinates "yeah"/"yes" on noise-only clips, which is
    // exactly the reported "say nothing -> prints yeah".
    // Trigger-blind: the first ~500ms holds the trigger onset (a clap
    // peaks 5000+ and would whitewash any whole-file measurement), so
    // peak/RMS are measured on the TAIL only. A clap-then-silence turn
    // scores silent; genuine speech continues past the onset and passes.
    let reader = match hound::WavReader::open(path) {
        Ok(r) => r,
        Err(_) => return false,
    };
    let spec = reader.spec();
    if spec.sample_rate == 0 {
        return false;
    }
    let skip = (spec.sample_rate as u64) / 2;
    let mut peak: i32 = 0;
    let mut sum_sq: f64 = 0.0;
    let mut n: u64 = 0;
    for (i, s) in reader.into_samples::<i16>().enumerate() {
        if (i as u64) < skip {
            continue;
        }
        let v = match s {
            Ok(v) => v as i32,
            Err(_) => continue,
        };
        let a = v.abs();
        if a > peak {
            peak = a;
        }
        sum_sq += (v as f64) * (v as f64);
        n += 1;
    }
    if n == 0 {
        return true;
    }
    let secs = n as f32 / spec.sample_rate as f32;
    let rms = (sum_sq / n as f64).sqrt();
    // ~0.25s min (keeps "ok"), peak floor ~600, rms floor ~50. Tuned so
    // genuine whispers pass but mic hiss / empty taps do not.
    if secs < 0.25 {
        return true;
    }
    if peak < 600 {
        return true;
    }
    if rms < 50.0 {
        return true;
    }
    false
}

/// Single-word ASR hallucinations ("you", "yeah", ...) that every engine
/// emits for silence/noise. The UI keeps its own copy for display gating;
/// this one guards accumulation so a ghost never even enters the buffer.
#[cfg(feature = "audio-capture")]
fn is_ghost_singleton(text: &str) -> bool {
    matches!(
        text.trim().to_lowercase().as_str(),
        "yeah" | "yeah." | "yes" | "yes." | "you" | "you." | "uh" | "uh." | "um"
            | "um." | "hmm" | "hmm." | "oh" | "oh." | "hey" | "hey."
            | "thank you" | "thank you." | "thanks" | "thanks." | "..." | "." | ""
    )
}

/// Peak of the utterance TAIL (trigger onset skipped, same 500ms as
/// wav_is_silent). MAX i16 on read error.
#[cfg(feature = "audio-capture")]
fn wav_tail_peak(path: &std::path::Path) -> i32 {
    let reader = match hound::WavReader::open(path) {
        Ok(r) => r,
        Err(_) => return i32::MAX,
    };
    let skip = (reader.spec().sample_rate as u64) / 2;
    let mut peak: i32 = 0;
    for (i, s) in reader.into_samples::<i16>().enumerate() {
        if (i as u64) < skip {
            continue;
        }
        if let Ok(v) = s {
            peak = peak.max(v.abs() as i32);
        }
    }
    peak
}

/// Fraction of the utterance TAIL that looks like speech (0.0..1.0).
/// Loud rooms defeat every absolute peak gate (background alone sustains
/// peaks of thousands), so this is self-normalizing: 20ms frames count as
/// speech when their peak exceeds 3x the tail's own 10th-percentile frame
/// peak (floor 300 against digital silence). Steady hiss/music/room tone
/// sits near its own floor → fraction ~0; real speech bursts well above it.
/// Trigger onset skipped (same 500ms). 1.0 on read error (fail open — a
/// decode error must never eat a real utterance).
#[cfg(feature = "audio-capture")]
fn wav_speech_fraction(path: &std::path::Path) -> f32 {
    let reader = match hound::WavReader::open(path) {
        Ok(r) => r,
        Err(_) => return 1.0,
    };
    let rate = reader.spec().sample_rate.max(1) as usize;
    let skip = rate / 2;
    let frame = rate / 50; // 20ms frames
    let mut frame_peaks: Vec<i32> = Vec::new();
    let mut cur: i32 = 0;
    let mut n = 0usize;
    for (i, s) in reader.into_samples::<i16>().enumerate() {
        if i < skip {
            continue;
        }
        if let Ok(v) = s {
            cur = cur.max(v.abs() as i32);
        }
        n += 1;
        if n % frame == 0 {
            frame_peaks.push(cur);
            cur = 0;
        }
    }
    if !frame_peaks.is_empty() && n % frame != 0 {
        frame_peaks.push(cur);
    }
    if frame_peaks.is_empty() {
        return 0.0;
    }
    // Fast path: an absolutely quiet tail has no speech, whatever its
    // shape (shares the peak helper's 400 floor).
    if wav_tail_peak(path) < 400 {
        return 0.0;
    }
    let mut sorted = frame_peaks.clone();
    sorted.sort_unstable();
    let p10 = sorted[sorted.len() / 10];
    let floor = (p10 * 3).max(300);
    let speech = frame_peaks.iter().filter(|&&p| p > floor).count();
    speech as f32 / frame_peaks.len() as f32
}

#[cfg(feature = "audio-capture")]
fn flush_pending_utterance(
    ctrl: &mut AudioControlState,
    state: &Arc<Mutex<AppState>>,
    tx_cmd: &mpsc::Sender<OrchestratorCommand>,
) {
    let wav_path = match ctrl.segmenter.as_mut().and_then(|s| s.flush()) {
        Some(p) => p,
        None => return,
    };
    // Same backstop as the segment path: never transcribe a SATURATED
    // (railed) input. DEAD does not drop the utterance — the verdict may
    // only describe the trailing silence after the speech, and the wav
    // content check below is the real silence gate.
    if input_saturated(ctrl) {
        info!("Flush dropped — input saturated, engine not called: {:?}", wav_path);
        crate::audio::conditioner::warn_unhealthy(input_health_now(ctrl));
        let _ = tx_cmd.try_send(OrchestratorCommand::TextRecognized(String::new()));
        return;
    }
    // Silent tap (no speech buffered): complete the turn silently without
    // ever invoking the engine — no spinner flash, no "yeah".
    if wav_is_silent(&wav_path) {
        info!("Silent flush skipped (no engine call): {:?}", wav_path);
        let _ = tx_cmd.try_send(OrchestratorCommand::TextRecognized(String::new()));
        return;
    }
    let (name, language) = {
        let s = state.lock().unwrap();
        match s.model_entries.get(s.selected_model).map(|e| e.name.clone()) {
            Some(n) => (n, s.selected_language.clone()),
            None => return,
        }
    };
    let descriptor = match catalog::all_descriptors().into_iter().find(|d| d.name == name) {
        Some(d) => d,
        None => {
            let _ = tx_cmd.try_send(OrchestratorCommand::TextRecognized(String::new()));
            return;
        }
    };
    // Mark transcribing instantly so the pill swaps mic->spinner with no delay.
    // Take the next utterance seq HERE (dispatch = spoken order): the
    // result threads finish in arbitrary order and are applied by seq.
    let (transcribe_epoch, utterance_seq) = {
        let mut s = state.lock().unwrap();
        s.mode = AppMode::Transcribing;
        s.status_message = "Transcribing…".into();
        s.pending_transcribes = s.pending_transcribes.saturating_add(1);
        let seq = s.utterance_seq_next;
        s.utterance_seq_next += 1;
        (s.transcribe_epoch, seq)
    };
    let tx_clone = tx_cmd.clone();
    let state_err = Arc::clone(state);
    let model_params_snapshot = state.lock().map(|s| s.settings.model_params.clone()).unwrap_or_default();
    std::thread::Builder::new()
        .name("stt-transcribe".to_string())
        .spawn(move || {
            // Cached engine detection (no per-utterance probing).
            let config = crate::models::engine::cached_config();
            // Refresh the parameter override map every call so the engines
            // honour the latest settings without reaching into settings
            // deeper than they need to.
            if let Ok(mut m) = crate::models::engine::LATEST_MODEL_PARAMS.lock() {
                *m = model_params_snapshot.clone();
            }
            let t0 = std::time::Instant::now();
            match crate::models::engine::transcribe_with_language(
                &config,
                &descriptor,
                &wav_path,
                &language,
            ) {
                Ok(text) => {
                    info!(
                        "transcribe done (flush): model='{}' wav={:?} took={}ms chars={}",
                        descriptor.name,
                        wav_path,
                        t0.elapsed().as_millis(),
                        text.len()
                    );
                    // Same ghost post-filter as the segment path: a bare
                    // trigger tap can flush a noise-only turn that decodes
                    // to "you"/"yeah".
                    #[cfg(feature = "audio-capture")]
                    let text = if is_ghost_singleton(&text)
                        && wav_speech_fraction(&wav_path) < 0.15
                    {
                        info!(
                            "ghost singleton {:?} dropped (flush, no speech structure): {:?}",
                            text.trim(),
                            wav_path
                        );
                        String::new()
                    } else {
                        text
                    };
                    // Aborted while the engine ran (watchdog/cancel): the
                    // pending count was already zeroed and this result must
                    // not land in whatever turn is current by now.
                    let epoch_current = state_err
                        .lock()
                        .map(|s| s.transcribe_epoch == transcribe_epoch)
                        .unwrap_or(true);
                    if !epoch_current {
                        info!(
                            "transcribe result dropped (turn aborted mid-flight): {:?}",
                            wav_path
                        );
                        return;
                    }
                    let word_times =
                        crate::models::engine::take_word_times(&wav_path);
                    if tx_clone
                        .try_send(OrchestratorCommand::UtteranceTranscribed {
                            seq: utterance_seq,
                            text: text.clone(),
                            wav_path: wav_path.clone(),
                            model: descriptor.name.clone(),
                            word_times: word_times.clone(),
                        })
                        .is_err()
                    {
                        // Command loop wedged/full: apply the result HERE so
                        // the pending counter and the turn always complete.
                        warn!("UtteranceTranscribed send failed (flush) — applying directly");
                        if let Ok(mut s) = state_err.lock() {
                            apply_utterance_direct(
                                &mut s,
                                utterance_seq,
                                &text,
                                &wav_path.to_string_lossy(),
                                &descriptor.name,
                                word_times,
                            );
                        }
                    }
                }
                Err(e) => {
                    // Complete the turn even on failure (empty result): the
                    // old PartialText("") path left mode=Transcribing forever
                    // and wedged the widget on every engine error. Skipped
                    // when the turn was aborted meanwhile (epoch moved): the
                    // abort already zeroed the count, and a late completion
                    // must not stomp the new turn's mode.
                    warn!("Transcribe failed for {:?}: {}", wav_path, e);
                    let epoch_current = state_err
                        .lock()
                        .map(|s| {
                            s.transcribe_epoch == transcribe_epoch
                        })
                        .unwrap_or(true);
                    if epoch_current {
                        // Complete this seq slot with an empty result (the
                        // handler decrements pending + releases holdback):
                        // a failed segment must never wedge later sentences
                        // behind its missing seq.
                        let empty = OrchestratorCommand::UtteranceTranscribed {
                            seq: utterance_seq,
                            text: String::new(),
                            wav_path: wav_path.clone(),
                            model: descriptor.name.clone(),
                            word_times: Vec::new(),
                        };
                        if tx_clone.try_send(empty).is_err() {
                            if let Ok(mut s) = state_err.lock() {
                                apply_utterance_direct(&mut s, utterance_seq, "", "", "", Vec::new());
                            }
                        }
                    }
                }
            }
        })
        .ok();
}

#[cfg(feature = "audio-capture")]
fn close_audio(
    ctrl: &mut AudioControlState,
    state: &Arc<Mutex<AppState>>,
    tx_cmd: &mpsc::Sender<OrchestratorCommand>,
) {
    // PTT release: transcribe the buffered word FIRST, then stop the mic.
    flush_pending_utterance(ctrl, state, tx_cmd);
    if let Some(mut manager) = ctrl.capture.take() {
        manager.stop_wakeword_stream();
        manager.stop_transcription_stream();
    }
    ctrl.segmenter = None;
    if let Ok(mut s) = state.lock() {
        s.mic_open = false;
        s.closing_audio
            .store(false, std::sync::atomic::Ordering::Release);
        // The turn is over whenever the capture is down and nothing is in
        // flight — in EITHER phase. A transcript that lands while the
        // streams are still being torn down (the release and the Close are
        // two different threads, and the teardown can lag the transcript by
        // hundreds of ms) sets mode=Recording, and the old
        // `mode == Transcribing` check then skipped this fix-up entirely:
        // the app stayed stranded in Recording with the mic closed, so the
        // pill never collapsed and the turn was never delivered until the
        // user pressed Ctrl+Space again. Recording with the mic down and
        // nothing pending can never be legitimate.
        if s.pending_transcribes == 0
            && (s.mode == AppMode::Recording || s.mode == AppMode::Transcribing)
        {
            s.mode = AppMode::Idle;
            s.status_message = "Ready".into();
        }
    }
    info!("Foreground audio capture closed");
}

/// Live input health of the foreground capture stream (OK when there is no
/// stream or the feature is off).
#[cfg(feature = "audio-capture")]
fn input_health_now(ctrl: &AudioControlState) -> u8 {
    ctrl.capture
        .as_ref()
        .map(|c| c.input_health())
        .unwrap_or(crate::audio::conditioner::HEALTH_OK)
}

/// True when the input is railed/saturated garbage that must never reach
/// the engine. A merely DEAD verdict (sustained exact zeros) does NOT
/// qualify: it describes the most recent silence, not a buffered
/// utterance — APO noise suppression gates quiet rooms to exact zeros, so
/// gating on DEAD dropped real speech whenever a turn ended with a pause.
#[cfg(feature = "audio-capture")]
fn input_saturated(ctrl: &AudioControlState) -> bool {
    input_health_now(ctrl) == crate::audio::conditioner::HEALTH_SATURATED
}

/// Deliver a transcribed utterance WITHOUT the command loop. Fallback for the
/// day the command channel cannot accept the result: `try_send` on a full
/// channel silently drops the `UtteranceTranscribed` message, and with it the
/// `pending_transcribes` decrement — which strands the turn in
/// "Transcribing…" forever (the pill never collapses, the text is never
/// pasted, and only the 150 s watchdog ever clears it). Doing the bookkeeping
/// here means the turn always completes, however the send failed.
/// Insert a finished utterance into the holdback and drain everything
/// that is now unblocked, in dispatch (seq) order. A seq below
/// `utterance_seq_apply` is stale (its epoch was aborted/reset) and is
/// dropped. Callers apply the returned items in order — buffer append
/// and history both happen only here, never on arrival.
fn insert_utterance_in_order(
    s: &mut AppState,
    seq: u64,
    item: PendingUtterance,
) -> Vec<PendingUtterance> {
    if seq < s.utterance_seq_apply {
        return Vec::new();
    }
    s.utterance_holdback.insert(seq, item);
    let mut ready = Vec::new();
    while let Some(it) = s.utterance_holdback.remove(&s.utterance_seq_apply) {
        s.utterance_seq_apply += 1;
        ready.push(it);
    }
    ready
}

#[cfg(feature = "audio-capture")]
fn apply_utterance_direct(
    s: &mut AppState,
    seq: u64,
    text: &str,
    wav_path: &str,
    model: &str,
    word_times: Vec<(String, f32, f32)>,
) {
    s.pending_transcribes = s.pending_transcribes.saturating_sub(1);
    // Same in-order rule as the command-loop handler: this fallback must
    // not let a fast finisher jump the queue either.
    let ready = insert_utterance_in_order(
        s,
        seq,
        PendingUtterance {
            text: text.to_string(),
            wav_path: std::path::PathBuf::from(wav_path),
            model: model.to_string(),
            word_times,
        },
    );
    for it in ready {
        let _ = apply_recognized_text(s, it.text.clone());
        let norm = it.text.trim().to_lowercase();
        #[cfg(feature = "audio-capture")]
        let ghost = is_ghost_singleton(&norm);
        #[cfg(not(feature = "audio-capture"))]
        let ghost = false;
        if !norm.is_empty() && !ghost && s.settings.history_enabled {
            let pushed = crate::history::push_turn(
                &mut s.history,
                it.text.trim().to_string(),
                Some(&it.wav_path),
                &it.model,
                it.word_times,
            );
            if pushed {
                s.history_seq += 1;
                s.history_push_ms = s.history.first().map(|h| h.created_ms).unwrap_or(0);
            }
        }
        info!("Recognized (direct, command loop bypassed): {}", it.text.trim());
    }
}

#[cfg(feature = "audio-capture")]
fn process_audio_chunk(
    chunk: &[i16],
    ctrl: &mut AudioControlState,
    state: &Arc<Mutex<AppState>>,
    tx_cmd: &mpsc::Sender<OrchestratorCommand>,
) {
    // 0. Broken input: a railed (over-driven) or dead mic must never reach the
    // segmenter or the engine. The background wakeword/clap path already
    // refuses to trigger on it (wakeword_service), and this mirrors that for
    // the FOREGROUND path: on Mint an over-driven input handed the engine a
    // wall of noise and every push-to-talk typed a full hallucinated turn.
    // The health is published for the UI to alert on.
    let health = ctrl
        .capture
        .as_ref()
        .map(|c| c.input_health())
        .unwrap_or(crate::audio::conditioner::HEALTH_OK);
    if let Ok(mut s) = state.lock() {
        if s.input_health != health {
            s.input_health = health;
            if health != crate::audio::conditioner::HEALTH_OK {
                crate::audio::conditioner::warn_unhealthy(health);
            }
        }
    }
    if health == crate::audio::conditioner::HEALTH_SATURATED {
        // Saturated garbage: drive the level meter so the pill shows
        // *something* is arriving, then stop: no segments, no engine calls.
        // DEAD (sustained exact zeros) deliberately falls through: it only
        // describes recent silence (APO-gated quiet rooms read zero for
        // seconds), and dropping chunks on it ate speech onsets and
        // latched the turn dead.
        let level = crate::audio::vad::audio_level_0_100(chunk);
        let _ = tx_cmd.try_send(OrchestratorCommand::AudioLevel(level));
        return;
    }

    // 1. Update audio level meter.
    let level = crate::audio::vad::audio_level_0_100(chunk);
    let _ = tx_cmd.try_send(OrchestratorCommand::AudioLevel(level));

    // 1b. Foreground transient stop: the background mic is parked while a
    // session is live, so a "Stop Dictation" clap can only be heard
    // here. Only acts when recording — never interrupts idle.
    {
        let action = state
            .lock()
            .map(|s| s.settings.transient_action)
            .unwrap_or(crate::audio::transient::TRANSIENT_DISABLED);
        if action == crate::audio::transient::TRANSIENT_STOP {
            // STOP goes through the isolation arbiter too: only an isolated
            // impulse stops the session, sustained speech never does.
            let detected = ctrl.transient.process(chunk);
            let peak = crate::audio::transient::chunk_peak(chunk);
            let st = ctrl.transient.last_stats();
            let voiced =
                crate::audio::transient::is_voiced(peak, st.3, st.4);
            if let Some(kind) = ctrl
                .transient_arbiter
                .update(detected, peak, st.6, voiced)
            {
                ctrl.transient_arbiter.reset();
                let live = state
                    .lock()
                    .map(|s| s.mode == AppMode::Recording || s.mode == AppMode::Transcribing)
                    .unwrap_or(false);
                if live {
                    // Same two-chunk lag as the background fire line: the
                    // confirmation chunks are quiet, so onset numbers come
                    // from `last_onset_stats()`.
                    let (cpeak, cratio, cjump, _, _, cfloor, cwidth) =
                        ctrl.transient.last_stats();
                    if let Some((opeak, oratio, ojump, ofloor, owidth)) =
                        ctrl.transient.last_onset_stats()
                    {
                        info!(
                            "Acoustic {} → stop dictation (onset peak={:.0} ratio={:.1} jump={:.1} floor={:.0} width={} / confirm peak={:.0} width={})",
                            kind.as_str(),
                            opeak,
                            oratio,
                            ojump,
                            ofloor,
                            owidth,
                            cpeak,
                            cwidth
                        );
                    } else {
                        info!(
                            "Acoustic {} → stop dictation (peak={:.0} ratio={:.1} jump={:.1} floor={:.0} width={})",
                            kind.as_str(),
                            cpeak,
                            cratio,
                            cjump,
                            cfloor,
                            cwidth
                        );
                    }
                    let _ = tx_cmd.try_send(OrchestratorCommand::StopListening);
                    return;
                }
            }
        } else if action != crate::audio::transient::TRANSIENT_DISABLED {
            // Keep the detector's noise floor honest when armed for Start
            // (cheap), so switching actions mid-session just works.
            // Classification results are ignored here.
            let _ = ctrl.transient.process(chunk);
        }
    }

    // 2. Drive the speech segmenter.
    let event = match ctrl.segmenter.as_mut() {
        Some(seg) => seg.process_chunk(chunk),
        None => None,
    };
    if matches!(event, Some(SegmenterEvent::SpeechStarted | SegmenterEvent::SpeechContinues)) {
        if let Ok(mut s) = state.lock() {
            if s.mode != AppMode::Recording && s.mode != AppMode::Transcribing {
                s.mode = AppMode::Recording;
                s.status_message = "Listening...".into();
            }
            // The segmenter's own VAD opened: this turn contains speech by
            // the same definition that decides what gets transcribed. The
            // UI ghost-turn auto-cancel reads this flag.
            s.session_saw_speech = true;
        }
    }
    if let Some(SegmenterEvent::UtteranceComplete(wav_path)) = event {
        if let Some(seg) = ctrl.segmenter.as_mut() {
            seg.reset();
        }
        // Engine-level backstop for a saturated input: the chunk-level gate
        // above has a short warm-up, and a railed mic can produce one
        // segment inside it. Transcribing that segment is exactly the Mint
        // bug (a full hallucinated turn typed from pure noise), so the
        // engine is never called on saturated garbage. DEAD (sustained
        // silence) does not drop the segment: it describes the gaps, and
        // the wav silence gate below judges the actual content.
        if input_saturated(ctrl) {
            info!("Segment dropped — input saturated, engine not called: {:?}", wav_path);
            crate::audio::conditioner::warn_unhealthy(input_health_now(ctrl));
            let _ = tx_cmd.try_send(OrchestratorCommand::TextRecognized(String::new()));
            return;
        }
        // Silence gate (same as flush): noise-only segments never reach the
        // engine, so they can never come back as "yeah".
        if wav_is_silent(&wav_path) {
            info!("Silent segment skipped (no engine call): {:?}", wav_path);
            let _ = tx_cmd.try_send(OrchestratorCommand::TextRecognized(String::new()));
            return;
        }
        let (name, language) = {
            let s = state.lock().unwrap();
            let idx = s.selected_model;
            match s.model_entries.get(idx).map(|e| e.name.clone()) {
                Some(n) => (n, s.selected_language.clone()),
                None => {
                    warn!("Utterance complete but no model selected");
                    return;
                }
            }
        };
        let descriptor = catalog::all_descriptors()
            .into_iter()
            .find(|d| d.name == name);
        let Some(descriptor) = descriptor else {
            warn!("No descriptor matches model entry name '{}'", name);
            return;
        };

        // Transcription runs in a one-shot thread so we don't block the audio
        // loop for the multi-second inference. Take the next utterance
        // seq at dispatch (spoken order); results apply in seq order.
        let (transcribe_epoch, utterance_seq) = {
            let mut s = state.lock().unwrap();
            s.pending_transcribes = s.pending_transcribes.saturating_add(1);
            let seq = s.utterance_seq_next;
            s.utterance_seq_next += 1;
            (s.transcribe_epoch, seq)
        };
        let tx_clone = tx_cmd.clone();
        let wav_clone = wav_path.clone();
        let state_err = Arc::clone(state);
        let model_params_snapshot = state.lock().map(|s| s.settings.model_params.clone()).unwrap_or_default();
        let _ = std::thread::Builder::new()
            .name("stt-transcribe".to_string())
            .spawn(move || {
                let config = crate::models::engine::cached_config();
                if let Ok(mut m) = crate::models::engine::LATEST_MODEL_PARAMS.lock() {
                    *m = model_params_snapshot.clone();
                }
                let t0 = std::time::Instant::now();
                match crate::models::engine::transcribe_with_language(
                    &config,
                    &descriptor,
                    &wav_clone,
                    &language,
                ) {
                    Ok(text) => {
                        info!(
                            "transcribe done (segment): model='{}' wav={:?} took={}ms chars={}",
                            descriptor.name,
                            wav_clone,
                            t0.elapsed().as_millis(),
                            text.len()
                        );
                        // Ghost post-filter: a clap-triggered turn records
                        // the clap itself, so the pre-engine silence gate
                        // passes and whisper returns "you" for the silence
                        // after it. Drop ghost singletons whose TAIL (past
                        // the trigger onset) carries no speech STRUCTURE —
                        // the self-normalizing speech fraction, not an
                        // absolute peak (loud rooms sustain high peaks on
                        // pure background). Deliberate single words burst
                        // well above their own floor and pass.
                        #[cfg(feature = "audio-capture")]
                        let text = if is_ghost_singleton(&text)
                            && wav_speech_fraction(&wav_clone) < 0.15
                        {
                            info!(
                                "ghost singleton {:?} dropped (no speech structure in tail): {:?}",
                                text.trim(),
                                wav_clone
                            );
                            String::new()
                        } else {
                            text
                        };
                        #[cfg(not(feature = "audio-capture"))]
                        let text = text;
                        // Aborted while the engine ran: drop the result
                        // (see the flush path) instead of landing stale
                        // text in the current turn.
                        let epoch_current = state_err
                            .lock()
                            .map(|s| s.transcribe_epoch == transcribe_epoch)
                            .unwrap_or(true);
                        if !epoch_current {
                            info!(
                                "segment result dropped (turn aborted mid-flight): {:?}",
                                wav_clone
                            );
                            return;
                        }
                        let word_times =
                            crate::models::engine::take_word_times(&wav_clone);
                        if tx_clone
                            .try_send(OrchestratorCommand::UtteranceTranscribed {
                                seq: utterance_seq,
                                text: text.clone(),
                                wav_path: wav_clone.clone(),
                                model: descriptor.name.clone(),
                                word_times: word_times.clone(),
                            })
                            .is_err()
                        {
                            // See the flush path: never lose the decrement.
                            warn!("UtteranceTranscribed send failed (segment) — applying directly");
                            if let Ok(mut s) = state_err.lock() {
                                apply_utterance_direct(
                                    &mut s,
                                    utterance_seq,
                                    &text,
                                    &wav_clone.to_string_lossy(),
                                    &descriptor.name,
                                    word_times,
                                );
                            }
                        }
                    }
                    Err(e) => {
                        // Complete the turn even on failure (see above),
                        // unless the turn was aborted meanwhile (epoch moved).
                        warn!("Transcribe failed for {:?}: {}", wav_clone, e);
                        let epoch_current = state_err
                            .lock()
                            .map(|s| s.transcribe_epoch == transcribe_epoch)
                            .unwrap_or(true);
                        if epoch_current {
                            // Complete this seq slot empty (handler releases
                            // the holdback) so later sentences never wedge
                            // behind a failed segment's missing seq.
                            let empty = OrchestratorCommand::UtteranceTranscribed {
                                seq: utterance_seq,
                                text: String::new(),
                                wav_path: wav_clone.clone(),
                                model: descriptor.name.clone(),
                                word_times: Vec::new(),
                            };
                            if tx_clone.try_send(empty).is_err() {
                                if let Ok(mut s) = state_err.lock() {
                                    apply_utterance_direct(
                                        &mut s,
                                        utterance_seq,
                                        "",
                                        "",
                                        "",
                                        Vec::new(),
                                    );
                                }
                            }
                        }
                    }
                }
            });
    }
}

/// Case-insensitive, word-boundary sleepword detection.
/// Returns `(kept_prefix, true)` when `sleepword` appears in `text`,
/// truncating everything from the start of the first sleepword occurrence onward.
pub fn apply_sleepword_truncation(text: &str, sleepword: &str) -> (String, bool) {
    let needle_words: Vec<String> = sleepword
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect();
    if needle_words.is_empty() {
        return (text.to_string(), false);
    }

    // Collect `(byte_start, lowercase_word)` tokens from `text`.
    let mut tokens: Vec<(usize, String)> = Vec::new();
    let mut cur_start: Option<usize> = None;
    for (idx, ch) in text.char_indices() {
        if ch.is_alphanumeric() {
            if cur_start.is_none() {
                cur_start = Some(idx);
            }
        } else if let Some(s) = cur_start.take() {
            tokens.push((s, text[s..idx].to_lowercase()));
        }
    }
    if let Some(s) = cur_start.take() {
        tokens.push((s, text[s..].to_lowercase()));
    }

    if tokens.len() < needle_words.len() {
        return (text.to_string(), false);
    }

    for i in 0..=tokens.len() - needle_words.len() {
        if tokens[i..i + needle_words.len()]
            .iter()
            .zip(needle_words.iter())
            .all(|((_, tw), nw)| tw == nw)
        {
            let cut_byte = tokens[i].0;
            let kept = text[..cut_byte]
                .trim_end_matches(|c: char| {
                    c.is_whitespace() || matches!(c, ',' | ';' | ':' | '-')
                })
                .trim()
                .to_string();
            return (kept, true);
        }
    }

    (text.to_string(), false)
}

/// Shared TextRecognized/UtteranceTranscribed body: sleepword truncation,
/// ghost-run loop breaker + transcript buffer + landing mode.
/// Returns `(consumed, sleepword_hit)`.
fn apply_recognized_text(s: &mut AppState, text: String) -> (bool, bool) {
    if s.sleepword_triggered {
        if s.pending_transcribes > 0 {
            s.mode = AppMode::Transcribing;
            s.status_message = "Transcribing…".into();
        } else {
            s.mode = AppMode::Idle;
            s.status_message = "Ready".into();
        }
        return (true, false);
    }

    let active_sleepword = if s.assistant_mode_active {
        s.settings.agent_sleepword.clone()
    } else {
        s.settings.stt_sleepword.clone()
    };
    let (text, sleepword_hit) = apply_sleepword_truncation(&text, &active_sleepword);
    if sleepword_hit {
        s.sleepword_triggered = true;
        info!(
            "Sleepword matched (assistant={}) -> stopping session cleanly (kept {} chars)",
            s.assistant_mode_active,
            text.len()
        );
    }

    // Ghost-run loop breaker: the same singleton ("you", "yeah", ...)
    // coming back turn after turn is the engine hallucinating on
    // background, never dictation. First occurrence still flows to the UI
    // gates below; the 3rd consecutive identical ghost is dropped here so
    // the "you you you ..." chain cannot accumulate. Any real (non-ghost)
    // text resets the run.
    #[cfg(feature = "audio-capture")]
    {
        let norm = text.trim().to_lowercase();
        if !norm.is_empty() && is_ghost_singleton(&norm) {
            if norm == s.last_ghost_text {
                s.ghost_run += 1;
            } else {
                s.last_ghost_text = norm.clone();
                s.ghost_run = 1;
            }
            if s.ghost_run >= 3 {
                info!(
                    "ghost run {:?} x{} dropped (loop breaker)",
                    norm, s.ghost_run
                );
                if s.mic_open && !sleepword_hit {
                    s.mode = AppMode::Recording;
                    s.status_message = "Listening...".into();
                } else if s.pending_transcribes > 0 {
                    s.mode = AppMode::Transcribing;
                    s.status_message = "Transcribing…".into();
                } else {
                    s.mode = AppMode::WakewordListening;
                    s.status_message = "Listening...".into();
                }
                return (true, sleepword_hit);
            }
        } else if !norm.is_empty() {
            s.last_ghost_text.clear();
            s.ghost_run = 0;
        }
    }
    if !text.trim().is_empty() {
        if !s.transcript_buffer.is_empty() {
            s.transcript_buffer.push('\n');
        }
        s.transcript_buffer.push_str(text.trim());
        s.partial_result.clear();
        info!("Recognized: {}", text.trim());
    }
    if s.mic_open && !sleepword_hit {
        s.mode = AppMode::Recording;
        s.status_message = if s.assistant_mode_active {
            "Agentic listening…".into()
        } else {
            "Listening...".into()
        };
    } else if s.pending_transcribes > 0 {
        s.mode = AppMode::Transcribing;
        s.status_message = "Transcribing…".into();
    } else {
        s.mode = AppMode::WakewordListening;
        s.status_message = "Listening...".into();
    }
    (false, sleepword_hit)
}

impl AppOrchestrator {
    pub fn new() -> QuickSttResult<(Self, mpsc::Receiver<OrchestratorCommand>)> {
        let mut settings = Settings::load()?;
        if settings.wake_word_mode.trim().is_empty() {
            settings.wake_word_mode = crate::config::DEFAULT_WAKE_WORD_MODE.to_string();
        }
        let ww_enabled_at_load = !settings.wake_word_mode.eq_ignore_ascii_case("Off");
        let mut app_state = AppState::new(settings);
        app_state.wakeword_active = ww_enabled_at_load;
        // Restore the persisted dictation history. Without this the app
        // started empty every session and the first new turn overwrote the
        // whole index with just the new row set (all previous turns lost,
        // their wavs orphaned in the history dir).
        app_state.history = crate::history::load();
        if !app_state.history.is_empty() {
            app_state.history_seq = app_state.history_seq.saturating_add(1);
        }

        let models_dir = wakeword_loader::default_models_dir();
        // Community heads only (customs quarantined — see discover_oww_heads).
        let discovered = wakeword_loader::discover_oww_heads(&models_dir);
        if discovered.is_empty() {
            info!("No wakeword heads found in {:?}", models_dir);
            app_state.status_message = format!("No wakeword heads in {:?}", models_dir);
        } else {
            let names: Vec<String> = discovered.iter().map(|(_, _, p)| p.clone()).collect();
            info!("Found {} wakeword heads: {:?}", discovered.len(), names);
            app_state.discovered_wakewords = names;
            app_state.status_message = format!("{} wakeword heads loaded", discovered.len());
        }

        let configured_widget_models = app_state
            .settings
            .widget_models
            .iter()
            .chain(app_state.settings.favorite_models.iter())
            .map(|m| m.trim())
            .filter(|m| !m.is_empty())
            .collect::<Vec<_>>();

        // Hardware-aware list: discrete GPU → the two Whisper GPU models only;
        // CPU/iGPU → every non-gpu_only model (existing five + Canary).
        // GPU-only Large Turbo stays hidden on CPU machines so nobody fetches
        // 800MB they cannot run well. New models are registered but NEVER
        // auto-downloaded — user-initiated 1-click only.
        let hw = crate::engine::HardwareInfo::detect();
        let hw_models = catalog::models_for_hardware(hw.has_discrete_gpu);
        // Respect an explicit widget_models allowlist when present, but always
        // intersect it with the hardware-appropriate set (a stale allowlist
        // naming a GPU-only model on a CPU box must not resurrect it).
        let mut selected_descriptors = if configured_widget_models.is_empty() {
            hw_models
                .iter()
                .filter(|m| m.widget_selectable)
                .collect::<Vec<_>>()
        } else {
            hw_models
                .iter()
                .filter(|m| {
                    m.widget_selectable
                        && configured_widget_models
                            .iter()
                            .any(|name| model_name_matches(name, &m.name))
                })
                .collect::<Vec<_>>()
        };

        if selected_descriptors.is_empty() {
            selected_descriptors = hw_models.iter().filter(|m| m.widget_selectable).collect();
        }

        // ── Platform filter ──
        // Models whose engine has no runtime on THIS OS never make the list.
        // Windows ships every engine binary; Linux builds parakeet / whisper /
        // transcribe.cpp and fetches libvosk + the Cactus engine on demand,
        // but sherpa-onnx (Moonshine) has no Linux runtime at all — offering it
        // would install and then silently never transcribe.
        let platform_hidden: Vec<String> = selected_descriptors
            .iter()
            .filter(|m| !catalog::supported_on_this_os(m))
            .map(|m| {
                format!(
                    "{} ({})",
                    m.name,
                    catalog::platform_block_reason(m).unwrap_or("unsupported on this OS")
                )
            })
            .collect();
        let before_platform = selected_descriptors.len();
        selected_descriptors.retain(|m| catalog::supported_on_this_os(m));
        if !platform_hidden.is_empty() {
            info!(
                "Platform filter: hid {} of {} models — {}",
                platform_hidden.len(),
                before_platform,
                platform_hidden.join("; ")
            );
        }
        app_state.platform_hidden_models = platform_hidden;

        app_state.model_entries = selected_descriptors
            .iter()
            .map(|m| ModelEntry {
                name: m.name.clone(),
                installed: catalog::is_model_installed(m),
                size_mb: m.size_mb,
                engine_family: m.engine_family.to_string(),
                languages: catalog::supported_languages(m),
                accuracy: m.accuracy,
                speed: m.speed,
                blurb: m.blurb.clone(),
            })
            .collect();

        if app_state.model_entries.is_empty() {
            app_state.model_entries.push(ModelEntry {
                name: "No models found".into(),
                installed: false,
                size_mb: 0,
                engine_family: "N/A".into(),
                languages: vec!["Auto".to_string()],
                accuracy: 0,
                speed: 0,
                blurb: String::new(),
            });
        }
        if !app_state.settings.selected_model.trim().is_empty() {
            if let Some(idx) = app_state
                .model_entries
                .iter()
                .position(|m| model_name_matches(app_state.settings.selected_model.trim(), &m.name))
            {
                app_state.selected_model = idx;
            }
        }
        // If the selected model is not installed, prefer the first installed model so transcription works immediately
        if !app_state.model_entries.is_empty() && !app_state.model_entries[app_state.selected_model].installed {
            if let Some(idx) = app_state.model_entries.iter().position(|m| m.installed) {
                info!("Selected fallback installed model: {}", app_state.model_entries[idx].name);
                app_state.selected_model = idx;
            }
        }
        // Keep the provider filter in sync with the restored selection. The
        // restore above assigns the index directly (it never goes through
        // `SelectModel`), so `active_provider` would stay at its "Local"
        // default even when a cloud model is active. The dashboard then
        // filtered the Model dropdown to local models while the per-model
        // parameters still belonged to the cloud model.
        if let Some(e) = app_state.model_entries.get(app_state.selected_model) {
            if let Some(d) = catalog::all_descriptors()
                .into_iter()
                .find(|d| d.name == e.name)
            {
                app_state.active_provider = d.engine_family.provider().to_string();
                app_state
                    .last_by_provider
                    .insert(app_state.active_provider.clone(), e.name.clone());
            }
        }
        // Restore the saved language for THIS model when the model supports it
        // (per-model memory first, then the global default), otherwise fall
        // back to that model's default (first entry). Auto is the default for
        // every engine unless the user picked a language explicitly.
        {
            let active = app_state.model_entries[app_state.selected_model].name.clone();
            let saved = app_state
                .settings
                .language_for_model(&active)
                .trim()
                .to_string();
            let langs = app_state.model_entries[app_state.selected_model]
                .languages
                .clone();
            app_state.selected_language = if langs.iter().any(|l| l == &saved) {
                saved
            } else {
                langs.into_iter().next().unwrap_or_else(|| "Auto".to_string())
            };
        }
        // Smart recommendation over the hardware-filtered entries.
        {
            let descs: Vec<catalog::ModelDescriptor> = app_state
                .model_entries
                .iter()
                .filter_map(|e| {
                    catalog::all_descriptors().into_iter().find(|d| d.name == e.name)
                })
                .collect();
            let rec = catalog::recommend_model(
                &descs,
                hw.has_discrete_gpu,
                &hw.vendor,
                &hw.device_name,
                hw.vram_mb,
                hw.system_ram_gb,
                &app_state.selected_language,
                catalog::RecommendPriority::from_u32(app_state.settings.model_priority),
            );
            app_state.hardware_summary = hw.summary();
            app_state.recommend_reason = if rec.alt_reason.is_empty() {
                rec.reason
            } else {
                format!("{} Also consider: {}", rec.reason, rec.alt_reason)
            };
            app_state.recommended_model = rec
                .name
                .and_then(|n| app_state.model_entries.iter().position(|e| e.name == n));
            if let Some(idx) = app_state.recommended_model {
                info!(
                    "Recommended model: {} ({})",
                    app_state.model_entries[idx].name, app_state.hardware_summary
                );
            }
        }

        let (want_disfluency, cleanup_engine, want_assistant) = (
            app_state.settings.clean_disfluencies,
            app_state.settings.disfluency_engine,
            app_state.settings.assistant_enabled,
        );
        let state = Arc::new(Mutex::new(app_state));
        if want_disfluency
            && !crate::models::disfluency::files_present(cleanup_engine)
        {
            crate::models::disfluency::ensure_download(Arc::clone(&state), cleanup_engine);
        }
        // Startup must stay light: NO model is preloaded here. Needle 3 and
        // Pocket TTS load on first use (their own worker/onnx sessions) and
        // are killed/unloaded by the idle offload. A placeholder window that
        // implies busy-but-idle weights 125 MB+ before the user asks for it.
        if want_assistant {
            std::thread::Builder::new()
                .name("browser-prewarm".to_string())
                .spawn(move || {
                    // Only a cached browser probe (pure filesystem, <1 ms).
                    let _ = crate::actions::media::detect_browsers_cached();
                })
                .ok();
        }
        let (tx_cmd, rx_cmd) = mpsc::channel(256);

        #[cfg(feature = "audio-capture")]
        {
            let (audio_tx, audio_rx) = mpsc::channel::<Vec<i16>>(64);
            // Spawn the dedicated thread that owns the cpal stream + segmenter
            // and runs the audio pipeline. The orchestrator just dispatches
            // Start/Stop signals to it.
            let audio_control_tx =
                spawn_audio_control_thread(state.clone(), tx_cmd.clone(), audio_rx);
            Ok((
                Self {
                    state,
                    tx_cmd,
                    audio_control_tx,
                    audio_tx,
                },
                rx_cmd,
            ))
        }

        #[cfg(not(feature = "audio-capture"))]
        {
            Ok((Self { state, tx_cmd }, rx_cmd))
        }
    }

    pub fn get_state(&self) -> Arc<Mutex<AppState>> {
        self.state.clone()
    }

    pub fn get_command_sender(&self) -> mpsc::Sender<OrchestratorCommand> {
        self.tx_cmd.clone()
    }

    /// Clone of the wakeword audio channel sender. Used by the foreground
    /// command loop when it opens a new mic.
    #[cfg(feature = "audio-capture")]
    pub fn audio_tx_clone(&self) -> mpsc::Sender<Vec<i16>> {
        self.audio_tx.clone()
    }

    /// Clone of the audio control sender used by the GUI to dispatch Open /
    /// Close commands to the audio control thread.
    #[cfg(feature = "audio-capture")]
    pub fn audio_control_tx_clone(&self) -> std::sync::mpsc::Sender<AudioControlCommand> {
        self.audio_control_tx.clone()
    }

    pub async fn run_command_loop(
        state: Arc<Mutex<AppState>>,
        mut rx: mpsc::Receiver<OrchestratorCommand>,
        #[cfg(feature = "audio-capture")] audio_control_tx: std::sync::mpsc::Sender<
            AudioControlCommand,
        >,
        #[cfg(feature = "audio-capture")] audio_tx: mpsc::Sender<Vec<i16>>,
    ) {
        while let Some(cmd) = rx.recv().await {
            match cmd {
                OrchestratorCommand::StartListening => {
                    {
                        let mut s = state.lock().unwrap();
                        s.mode = AppMode::Recording;
                        s.status_message = "Listening...".into();
                        s.model_offloaded = false;
                        s.session_saw_speech = false;
                        // Fresh session, fresh health: a stale SATURATED/DEAD
                        // from the last turn must not fire the turn-end "!"
                        // for a session that hasn't published health yet.
                        s.input_health = {
                            #[cfg(feature = "audio-capture")]
                            {
                                crate::audio::conditioner::HEALTH_OK
                            }
                            #[cfg(not(feature = "audio-capture"))]
                            {
                                HEALTH_OK
                            }
                        };
                        s.assistant_mode_active = false;
                        s.sleepword_triggered = false;
                        s.closing_audio
                            .store(false, std::sync::atomic::Ordering::Release);
                        s.session_seq = s.session_seq.wrapping_add(1);
                        info!("Mode → Recording");
                    }
                    #[cfg(feature = "audio-capture")]
                    {
                        let _ = audio_control_tx.send(AudioControlCommand::Open {
                            audio_tx: audio_tx.clone(),
                            ptt_mode: true,
                        });
                    }
                }
                OrchestratorCommand::StartAssistantListening => {
                    {
                        let mut s = state.lock().unwrap();
                        s.mode = AppMode::Recording;
                        s.status_message = "Agentic listening…".into();
                        s.model_offloaded = false;
                        s.session_saw_speech = false;
                        s.input_health = {
                            #[cfg(feature = "audio-capture")]
                            {
                                crate::audio::conditioner::HEALTH_OK
                            }
                            #[cfg(not(feature = "audio-capture"))]
                            {
                                HEALTH_OK
                            }
                        };
                        s.assistant_mode_active = true;
                        s.sleepword_triggered = false;
                        s.closing_audio
                            .store(false, std::sync::atomic::Ordering::Release);
                        s.session_seq = s.session_seq.wrapping_add(1);
                        info!("Mode → Recording (Agentic Assistant)");
                    }
                    #[cfg(feature = "audio-capture")]
                    {
                        let _ = audio_control_tx.send(AudioControlCommand::Open {
                            audio_tx: audio_tx.clone(),
                            ptt_mode: true,
                        });
                    }
                }
                OrchestratorCommand::StopListening => {
                    #[cfg(feature = "audio-capture")]
                    {
                        if let Ok(s) = state.lock() {
                            s.closing_audio
                                .store(true, std::sync::atomic::Ordering::Release);
                        }
                        let _ = audio_control_tx.send(AudioControlCommand::Close);
                    }
                    let mut s = state.lock().unwrap();
                    // Only real in-flight work may hold the turn in
                    // "Transcribing…". The old `|| closing_audio` made this
                    // branch ALWAYS true (the flag is set two lines above),
                    // so a stop flipped the just-settled "Ready" state back to
                    // "Transcribing…" for one poll tick — the pill re-expanded
                    // with a dead spinner right after the turn had finished.
                    // `close_audio()` is the only place that knows whether the
                    // flush actually produced work; it sets Transcribing when
                    // it does and Idle when it does not.
                    if s.pending_transcribes > 0 {
                        s.mode = AppMode::Transcribing;
                        s.status_message = "Transcribing…".into();
                    } else {
                        s.mode = AppMode::Idle;
                        s.status_message = "Ready".into();
                    }
                    s.session_saw_speech = false;
                    s.trigger_cooldown_until =
                        Some(std::time::Instant::now() + std::time::Duration::from_millis(1500));
                    info!("Mode → {:?}", s.mode);
                }
                OrchestratorCommand::AudioLevel(level) => {
                    let mut s = state.lock().unwrap();
                    s.audio_level = level;
                }
                OrchestratorCommand::TextRecognized(text) => {
                    let (consumed, sleepword_hit) = {
                        let mut s = state.lock().unwrap();
                        apply_recognized_text(&mut s, text)
                    };
                    if sleepword_hit {
                        #[cfg(feature = "audio-capture")]
                        {
                            if let Ok(mut s) = state.lock() {
                                s.closing_audio
                                    .store(true, std::sync::atomic::Ordering::Release);
                                s.mic_open = false;
                                s.trigger_cooldown_until = Some(
                                    std::time::Instant::now()
                                        + std::time::Duration::from_millis(1500),
                                );
                            }
                            let _ = audio_control_tx.send(AudioControlCommand::Close);
                        }
                    }
                    if consumed {
                        continue;
                    }
                }
                OrchestratorCommand::UtteranceTranscribed { seq, text, wav_path, model, word_times } => {
                    // Disfluency cleanup now runs ONCE at the final phase in
                    // the UI loop (after the user releases Ctrl+Space or stops
                    // transcription and all STT segments have completed).
                    // Here we only ensure the 66MB ONNX files are downloaded
                    // or pre-warmed in the background.
                    let want_clean = state
                        .lock()
                        .map(|s| s.settings.clean_disfluencies)
                        .unwrap_or(false);
                    if want_clean {
                        let engine = state
                            .lock()
                            .map(|s| s.settings.disfluency_engine)
                            .unwrap_or(0);
                        if !crate::models::disfluency::files_present(engine) {
                            crate::models::disfluency::ensure_download(Arc::clone(&state), engine);
                        }
                    }
                    // Apply STRICTLY in dispatch order: this result may have
                    // finished before earlier sentences (short last segment
                    // vs long ones) — hold it in the holdback until its
                    // predecessors land, then drain in order. `pending`
                    // still decrements on arrival, so the turn only reads
                    // settled once every seq has arrived AND drained.
                    struct ReadyUtterance {
                        kept_for_hist: String,
                        wav_path: std::path::PathBuf,
                        model: String,
                        hist_word_times: Vec<(String, f32, f32)>,
                        consumed: bool,
                    }
                    let (ready_items, sleepword_hit) = {
                        let mut s = state.lock().unwrap();
                        s.pending_transcribes = s.pending_transcribes.saturating_sub(1);
                        let drained = insert_utterance_in_order(
                            &mut s,
                            seq,
                            PendingUtterance { text, wav_path, model, word_times },
                        );
                        let mut items = Vec::new();
                        let mut hit_any = false;
                        for it in drained {
                            let active_sw = if s.assistant_mode_active {
                                s.settings.agent_sleepword.clone()
                            } else {
                                s.settings.stt_sleepword.clone()
                            };
                            let (kept, _) = apply_sleepword_truncation(&it.text, &active_sw);
                            // Word timings only align when the recorded text is
                            // the untouched engine output (no sleepword cut).
                            let hist_word_times = if kept.trim() == it.text.trim() {
                                it.word_times.clone()
                            } else {
                                Vec::new()
                            };
                            let (c, hit) = apply_recognized_text(&mut s, it.text);
                            hit_any |= hit;
                            items.push(ReadyUtterance {
                                kept_for_hist: kept,
                                wav_path: it.wav_path,
                                model: it.model,
                                hist_word_times,
                                consumed: c,
                            });
                        }
                        (items, hit_any)
                    };
                    if sleepword_hit {
                        #[cfg(feature = "audio-capture")]
                        {
                            if let Ok(mut s) = state.lock() {
                                s.closing_audio
                                    .store(true, std::sync::atomic::Ordering::Release);
                                s.mic_open = false;
                                s.trigger_cooldown_until = Some(
                                    std::time::Instant::now()
                                        + std::time::Duration::from_millis(1500),
                                );
                            }
                            let _ = audio_control_tx.send(AudioControlCommand::Close);
                        }
                    }
                    for item in ready_items {
                        if item.consumed {
                            continue;
                        }
                        let norm = item.kept_for_hist.trim().to_lowercase();
                        #[cfg(feature = "audio-capture")]
                        let is_ghost = !norm.is_empty() && is_ghost_singleton(&norm);
                        #[cfg(not(feature = "audio-capture"))]
                        let is_ghost = false;
                        if !norm.is_empty() {
                            let mut s = state.lock().unwrap();
                            if !is_ghost && s.settings.history_enabled {
                                if crate::history::push_turn(
                                    &mut s.history,
                                    item.kept_for_hist.trim().to_string(),
                                    Some(&item.wav_path),
                                    &item.model,
                                    item.hist_word_times,
                                ) {
                                    s.history_seq += 1;
                                    s.history_push_ms = s
                                        .history
                                        .first()
                                        .map(|h| h.created_ms)
                                        .unwrap_or(0);
                                }
                            } else {
                                s.history_push_ms = 0;
                            }
                        }
                    }
                }
                OrchestratorCommand::PartialText(text) => {
                    let sleepword_hit = {
                        let mut s = state.lock().unwrap();
                        if s.sleepword_triggered {
                            continue;
                        }
                        let active_sw = if s.assistant_mode_active {
                            s.settings.agent_sleepword.clone()
                        } else {
                            s.settings.stt_sleepword.clone()
                        };
                        let (kept, hit) = apply_sleepword_truncation(&text, &active_sw);
                        if hit {
                            s.sleepword_triggered = true;
                            if !kept.is_empty() {
                                if !s.transcript_buffer.is_empty() {
                                    s.transcript_buffer.push('\n');
                                }
                                s.transcript_buffer.push_str(kept.trim());
                            }
                            s.partial_result.clear();
                            s.mic_open = false;
                            s.trigger_cooldown_until = Some(
                                std::time::Instant::now()
                                    + std::time::Duration::from_millis(1500),
                            );
                            if s.pending_transcribes > 0 {
                                s.mode = AppMode::Transcribing;
                                s.status_message = "Transcribing…".into();
                            } else {
                                s.mode = AppMode::Idle;
                                s.status_message = "Ready".into();
                            }
                            true
                        } else {
                            s.partial_result = text;
                            false
                        }
                    };
                    if sleepword_hit {
                        #[cfg(feature = "audio-capture")]
                        {
                            if let Ok(s) = state.lock() {
                                s.closing_audio
                                    .store(true, std::sync::atomic::Ordering::Release);
                            }
                            let _ = audio_control_tx.send(AudioControlCommand::Close);
                        }
                    }
                }
                OrchestratorCommand::AbortTranscribe => {
                    let mut s = state.lock().unwrap();
                    s.pending_transcribes = 0;
                    // Invalidate every in-flight job: when a wedged engine
                    // finally returns, its thread sees the epoch moved and
                    // drops the result rather than pasting stale text into
                    // whatever turn/window is current by then.
                    s.transcribe_epoch = s.transcribe_epoch.wrapping_add(1);
                    // Abandon the reorder holdback with the epoch: every
                    // outstanding seq is skipped so the next turn starts
                    // clean (late arrivals carry seq < apply and drop).
                    s.utterance_holdback.clear();
                    s.utterance_seq_apply = s.utterance_seq_next;
                    s.closing_audio
                        .store(false, std::sync::atomic::Ordering::Release);
                    if s.mode == AppMode::Transcribing {
                        s.mode = AppMode::Idle;
                        s.status_message = "Ready".into();
                        s.partial_result.clear();
                        warn!("Transcribe aborted by watchdog (engine hung)");
                    }
                }
                OrchestratorCommand::WakewordTriggered { phrase, confidence } => {
                    let norm_phrase = Settings::normalize_wakeword_phrase(&phrase);
                    let route_agentic = {
                        let s = state.lock().unwrap();
                        let sens = s.settings.wakeword_sensitivity.clamp(0, 100) as f32;
                        let floor = (0.40 - (sens / 100.0) * 0.25).clamp(0.15, 0.50);
                        if confidence < floor {
                            None
                        } else {
                            let agent_ww = Settings::normalize_wakeword_phrase(&s.settings.agent_wakeword);
                            if s.settings.assistant_enabled
                                && !agent_ww.is_empty()
                                && !norm_phrase.is_empty()
                                && agent_ww == norm_phrase
                            {
                                Some(true)
                            } else {
                                let stt_armed = s.wakeword_active
                                    || (!s.settings.wake_word_mode.eq_ignore_ascii_case("Off")
                                        && !s.settings.wake_word_mode.trim().is_empty());
                                let phrase_ok = norm_phrase.is_empty()
                                    || s.settings.is_stt_wakeword_enabled(&norm_phrase);
                                if stt_armed && phrase_ok {
                                    Some(false)
                                } else {
                                    None
                                }
                            }
                        }
                    };
                    let Some(is_agentic) = route_agentic else {
                        info!(
                            "Wakeword trigger ignored — phrase '{}' not armed for STT/Agentic or confidence {:.3} too low",
                            phrase, confidence
                        );
                        continue;
                    };
                    {
                        let s = state.lock().unwrap();
                        if s
                            .trigger_cooldown_until
                            .map(|t| std::time::Instant::now() < t)
                            .unwrap_or(false)
                        {
                            info!("Wakeword trigger ignored — inside post-stop cooldown (retrigger guard)");
                            continue;
                        }
                    }
                    #[cfg(feature = "audio-capture")]
                    {
                        let _ = audio_control_tx.send(AudioControlCommand::Open {
                            audio_tx: audio_tx.clone(),
                            ptt_mode: false,
                        });
                    }
                    let mut s = state.lock().unwrap();
                    s.wakeword_confidence = confidence;
                    s.assistant_mode_active = is_agentic;
                    s.sleepword_triggered = false;
                    s.closing_audio
                        .store(false, std::sync::atomic::Ordering::Release);
                    s.session_seq = s.session_seq.wrapping_add(1);
                    s.mode = AppMode::Recording;
                    s.status_message = if is_agentic {
                        "Agentic listening…".into()
                    } else {
                        "Listening...".into()
                    };
                    s.widget_visible = true;
                    info!(
                        "Wakeword '{}' triggered (confidence {:.3}, agentic={}) -> Mode::Recording",
                        phrase, confidence, is_agentic
                    );
                }
                OrchestratorCommand::TransientStart(kind) => {
                    // Clap gate: fires only when the clap action is Start.
                    // Independent of wakewords, so claps work with wakewords
                    // fully disabled. The const lives in the `audio` module
                    // (compiled out without `audio-capture`), so the
                    // no-audio build compares against its literal value
                    // (TRANSIENT_START = 0) instead of failing to compile —
                    // this arm is what bare `cargo test -p quickstt-core`
                    // builds on CI.
                    #[cfg(feature = "audio-capture")]
                    let want_start = crate::audio::transient::TRANSIENT_START;
                    #[cfg(not(feature = "audio-capture"))]
                    let want_start = 0u32;
                    let allowed = state
                        .lock()
                        .map(|s| s.settings.transient_action == want_start)
                        .unwrap_or(false);
                    if !allowed {
                        info!(
                            "Acoustic {} ignored — transient action is not Start",
                            kind
                        );
                        continue;
                    }
                    {
                        let s = state.lock().unwrap();
                        if s
                            .trigger_cooldown_until
                            .map(|t| std::time::Instant::now() < t)
                            .unwrap_or(false)
                        {
                            info!("Acoustic {} ignored — inside post-stop cooldown (retrigger guard)", kind);
                            continue;
                        }
                    }
                    #[cfg(feature = "audio-capture")]
                    {
                        let _ = audio_control_tx.send(AudioControlCommand::Open {
                            audio_tx: audio_tx.clone(),
                            ptt_mode: false,
                        });
                    }
                    let mut s = state.lock().unwrap();
                    s.wakeword_confidence = 1.0;
                    s.assistant_mode_active = false;
                    s.sleepword_triggered = false;
                    s.closing_audio
                        .store(false, std::sync::atomic::Ordering::Release);
                    s.session_seq = s.session_seq.wrapping_add(1);
                    s.mode = AppMode::Recording;
                    s.status_message = "Listening...".into();
                    s.widget_visible = true;
                    info!("Acoustic {} → start dictation (Mode::Recording)", kind);
                }
                OrchestratorCommand::SelectModel(idx) => {
                    let mut s = state.lock().unwrap();
                    if idx < s.model_entries.len() {
                        s.selected_model = idx;
                        let name = s.model_entries[idx].name.clone();
                        // Language: this model's own saved choice if the user
                        // ever made one, else the global default — but only if
                        // the model actually supports it (an English-only
                        // checkpoint ignores "German"), else its first entry.
                        let langs = s.model_entries[idx].languages.clone();
                        let wanted = s.settings.language_for_model(&name);
                        let resolved = if langs.iter().any(|l| l == &wanted) {
                            wanted
                        } else {
                            langs.into_iter().next().unwrap_or_else(|| "Auto".to_string())
                        };
                        s.selected_language = resolved;
                        // Provider tracking: the filter dropdown follows the
                        // active model, and per-provider resume remembers the
                        // user's model for each provider.
                        let prov = catalog::all_descriptors()
                            .into_iter()
                            .find(|d| d.name == name)
                            .map(|d| d.engine_family.provider().to_string())
                            .unwrap_or_else(|| "Local".to_string());
                        s.active_provider = prov.clone();
                        s.last_by_provider.insert(prov, name.clone());
                        // Remember the resolved choice FOR THIS MODEL (the
                        // same Settings value the save path persists).
                        let resolved_now = s.selected_language.clone();
                        s.settings.set_language_for_model(&name, &resolved_now);
                        s.settings.selected_model = name.clone();
                        s.settings.selected_language = resolved_now;
                        if let Err(e) = s.settings.save_all() {
                            warn!("Failed to persist model selection: {}", e);
                        }
                        s.status_message = format!("Selected: {}", name);
                        // Re-score NOW so the recommended badge/button flips
                        // without waiting for 20 Hz sync.
                        refresh_recommendation(&mut s);
                        info!("Model selected: {} ({})", name, s.selected_language.clone());
                        // Model switch strands the previous worker: the idle
                        // timer only fires after a turn ends, so without this
                        // the old model's GBs (e.g. Ultra's python worker)
                        // stay resident forever when the user just switches.
                        // Release everything async (the new model loads on
                        // demand at the next turn) + re-arm the idle timer.
                        s.model_offloaded = false;
                        std::thread::Builder::new()
                            .name("stt-model-switch-offload".to_string())
                            .spawn(|| {
                                unload_all_workers();
                                crate::models::engine::compact_working_set();
                            })
                            .ok();
                    }
                }
                OrchestratorCommand::SelectLanguage(lang) => {
                    let mut s = state.lock().unwrap();
                    let langs = s.model_entries[s.selected_model].languages.clone();
                    if langs.iter().any(|l| l == &lang) {
                        let model = s.model_entries[s.selected_model].name.clone();
                        s.selected_language = lang.clone();
                        s.settings.selected_language = lang.clone();
                        // Remember it FOR THIS MODEL — switching away and back
                        // restores the choice instead of silently reverting to
                        // Auto.
                        s.settings.set_language_for_model(&model, &lang);
                        if let Err(e) = s.settings.save_all() {
                            warn!("Failed to persist language selection: {}", e);
                        }
                        s.status_message = format!("Language: {}", lang);
                        info!("Language selected: {}", lang);
                        // Language changes CPU scoring (multilingual bonus).
                        refresh_recommendation(&mut s);
                    } else {
                        warn!("Language '{}' not supported by current model", lang);
                    }
                }
                OrchestratorCommand::RefreshRecommendation => {
                    let mut s = state.lock().unwrap();
                    // Priority pick (or an install) changed the scoring inputs.
                    s.status_message = format!(
                        "Recommendation updated ({} mode)",
                        catalog::RecommendPriority::from_u32(s.settings.model_priority).label()
                    );
                    refresh_recommendation(&mut s);
                }
                OrchestratorCommand::SelectMicrophone(name) => {
                    {
                        let mut s = state.lock().unwrap();
                        s.settings.selected_microphone = name.clone();
                        if let Err(e) = s.settings.save_all() {
                            warn!("Failed to persist microphone selection: {}", e);
                        }
                        s.status_message = if name.trim().is_empty() {
                            "Microphone: System default".into()
                        } else {
                            format!("Microphone: {}", name.trim())
                        };
                    }
                    info!("Microphone selected: {:?}", name);
                    // A live stream keeps the OLD device until reopened:
                    // bounce it so the new microphone takes over now.
                    #[cfg(feature = "audio-capture")]
                    {
                        let reopen = state.lock().map(|s| s.mic_open).unwrap_or(false);
                        if reopen {
                            let _ = audio_control_tx.send(AudioControlCommand::Close);
                            let _ = audio_control_tx.send(AudioControlCommand::Open {
                                audio_tx: audio_tx.clone(),
                                ptt_mode: true,
                            });
                        }
                    }
                }
                OrchestratorCommand::DownloadGpuRuntime => {
                    let busy = state
                        .lock()
                        .map(|s| s.is_downloading)
                        .unwrap_or(false);
                    if busy {
                        info!("DownloadGpuRuntime ignored (download in flight)");
                        continue;
                    }
                    crate::models::downloader::spawn_gpu_pack_download(Arc::clone(&state));
                }
                OrchestratorCommand::DownloadModel(idx) => {
                    // Single-flight: a second tap while a model is downloading
                    // just nudges the status line instead of interleaving two
                    // writers on the same progress fields.
                    let already: Option<String> = state
                        .lock()
                        .map(|s| {
                            if s.is_downloading {
                                Some(s.download_name.clone())
                            } else {
                                None
                            }
                        })
                        .unwrap_or(None);
                    if let Some(active) = already {
                        if let Ok(mut s) = state.lock() {
                            s.status_message =
                                format!("Already downloading {} — wait…", active);
                            s.download_status = s.status_message.clone();
                        }
                        info!("DownloadModel ignored (busy with {})", active);
                        continue;
                    }
                    let desc = {
                        let s = state.lock().unwrap();
                        s.model_entries.get(idx).and_then(|e| {
                            crate::models::catalog::all_descriptors()
                                .into_iter()
                                .find(|d| d.name == e.name)
                        })
                    };
                    match desc {
                        Some(d) => {
                            // Persist selection so the widget uses it once ready.
                            if let Ok(mut s) = state.lock() {
                                s.selected_model = idx.min(s.model_entries.len().saturating_sub(1));
                                refresh_recommendation(&mut s);
                            }
                            info!("Downloading model: {}", d.name);
                            crate::models::downloader::spawn_download(d, state.clone());
                        }
                        None => warn!("Download requested for unknown model index {}", idx),
                    }
                }
                OrchestratorCommand::OffloadModel => {
                    // Fast return: the persistent workers (Parakeet/Nemotron/
                    // Canary/Photon) free their models on a background thread
                    // so the command loop never blocks on the JSON round-trip.
                    // One-shot CLIs (whisper/sherpa/vosk) hold no persistent
                    // state — compact only. THE ACTIVE ENGINE IS RELEASED TOO:
                    // this is what the setting promises ("auto-offload STT
                    // model"), and keeping the selected worker resident is what
                    // made Nemotron look like it never offloaded. Every engine
                    // re-arms itself on the next turn, so the reload lands
                    // lazily — no RAM parked forever just to shave one load.
                    {
                        let mut s = state.lock().unwrap();
                        s.model_offloaded = true;
                        s.status_message = "Model offloaded (RAM released)".into();
                        info!(
                            "Model offloaded (async worker release: active engine included)"
                        );
                    }
                    std::thread::Builder::new()
                        .name("stt-offload".to_string())
                        .spawn(move || {
                            unload_all_workers();
                            crate::models::engine::compact_working_set();
                        })
                        .ok();
                }
                OrchestratorCommand::ReloadModel => {
                    let mut s = state.lock().unwrap();
                    s.model_offloaded = false;
                    s.status_message = "Model reloaded".into();
                    info!("Model reloaded");
                }
                OrchestratorCommand::ToggleWakeword(active) => {
                    let mut s = state.lock().unwrap();
                    s.wakeword_active = active;
                    s.settings.wake_word_mode = if active {
                        "Always On".to_string()
                    } else {
                        "Off".to_string()
                    };
                    if let Err(e) = s.settings.save_all() {
                        warn!("Failed to persist wakeword settings: {}", e);
                    }
                    info!("Wakeword active: {}, mode: {}", active, s.settings.wake_word_mode);
                }
                OrchestratorCommand::SetWakewordSensitivity(v) => {
                    let mut s = state.lock().unwrap();
                    s.settings.wakeword_sensitivity = v.clamp(0, 100);
                    if let Err(e) = s.settings.save_all() {
                        warn!("Failed to persist wakeword sensitivity: {}", e);
                    }
                    info!("Wakeword sensitivity: {}", s.settings.wakeword_sensitivity);
                }
                OrchestratorCommand::ShowWidget => {
                    let mut s = state.lock().unwrap();
                    s.widget_visible = true;
                }
                OrchestratorCommand::HideWidget => {
                    let mut s = state.lock().unwrap();
                    s.widget_visible = false;
                }
                OrchestratorCommand::EnableBackgroundWakeword
                | OrchestratorCommand::DisableBackgroundWakeword => {
                    // Background wakeword toggling is handled outside the
                    // orchestrator's main loop (it talks directly to the
                    // WakewordBackgroundService via a separate channel).
                    // The orchestrator just keeps state consistent: bumping
                    // the offload timer so we don't immediately drop the
                    // model after the wakeword fires.
                    info!("Background wakeword toggle: {:?}", cmd);
                    crate::models::engine::compact_working_set();
                }
                OrchestratorCommand::AudioChunk(_) | OrchestratorCommand::TranscribeChunk(_) => {
                    // Handled by the audio control thread, not here.
                }
                OrchestratorCommand::AssistantQuery(query_text) => {
                    let epoch = match state.lock() {
                        Ok(mut s) => {
                            s.assistant_epoch = s.assistant_epoch.wrapping_add(1);
                            begin_agent_turn(&mut s);
                            chat_push(&mut s, 0, &query_text);
                            s.assistant_epoch
                        }
                        Err(_) => 0,
                    };
                    let st = Arc::clone(&state);
                    std::thread::Builder::new()
                        .name("assistant-worker".to_string())
                        .spawn(move || {
                            run_assistant_query_worker(&st, &query_text, epoch);
                        })
                        .ok();
                }
                OrchestratorCommand::CancelAssistant => {
                    if let Ok(mut s) = state.lock() {
                        // Always bump: a cancel processed before the worker
                        // set busy must still invalidate that worker. The
                        // transcript entry only appears for a real turn.
                        let was_busy = s.assistant_busy;
                        s.assistant_epoch = s.assistant_epoch.wrapping_add(1);
                        if was_busy {
                            s.assistant_busy = false;
                            s.assistant_status = "Cancelled".into();
                            s.assistant_activity_summary = "Stopped".into();
                            for item in s.assistant_activity.iter_mut() {
                                if item.status == 0 {
                                    item.status = 2;
                                }
                            }
                            s.assistant_activity_seq = s.assistant_activity_seq.wrapping_add(1);
                            chat_push(&mut s, 2, "Query cancelled.");
                        }
                    }
                }
                OrchestratorCommand::AssistantSelectOption(choice_num) => {
                    let epoch = match state.lock() {
                        Ok(mut s) => {
                            s.assistant_epoch = s.assistant_epoch.wrapping_add(1);
                            chat_push(&mut s, 0, &format!("Option {choice_num}"));
                            s.assistant_epoch
                        }
                        Err(_) => 0,
                    };
                    let st = Arc::clone(&state);
                    std::thread::Builder::new()
                        .name("assistant-select".to_string())
                        .spawn(move || {
                            run_assistant_select_worker(&st, choice_num, epoch);
                        })
                        .ok();
                }
                OrchestratorCommand::DownloadAssistant => {
                    spawn_assistant_download(Arc::clone(&state));
                }
                OrchestratorCommand::DownloadTts => {
                    spawn_tts_download(Arc::clone(&state));
                }
                OrchestratorCommand::SelectTtsVoice(voice) => {
                    crate::models::tts::TtsEngine::global().set_voice(&voice);
                    if let Ok(mut s) = state.lock() {
                        s.settings.tts_voice = voice;
                        let _ = s.settings.save_all();
                    }
                }
                OrchestratorCommand::DownloadTtsVoice => {
                    let voice = state
                        .lock()
                        .map(|s| s.settings.tts_voice.clone())
                        .unwrap_or_else(|_| crate::models::tts::DEFAULT_TTS_VOICE.to_string());
                    spawn_tts_voice_download(Arc::clone(&state), voice);
                }
            }
        }
    }
}

/// Append one entry to the agent-chat transcript (capped, seq-bumped
/// so the Slint window mirrors it). kind: 0=user, 1=agent, 2=system.
fn chat_push(s: &mut AppState, kind: u8, text: &str) {
    let cleaned: String = text.trim().chars().take(8000).collect();
    if cleaned.is_empty() && kind != 2 {
        return;
    }
    s.assistant_chat.push((kind, cleaned));
    if s.assistant_chat.len() > 40 {
        let excess = s.assistant_chat.len() - 40;
        s.assistant_chat.drain(..excess);
    }
    s.assistant_chat_seq = s.assistant_chat_seq.saturating_add(1);
}

/// Clear the agent-chat transcript/context (Clear button in AgentChat).
/// For LLM/harness backends the recent transcript is the conversation
/// context; Needle never receives context, so this also just clears the
/// visible transcript there.
pub fn clear_assistant_chat(state: &Arc<Mutex<AppState>>) {
    if let Ok(mut s) = state.lock() {
        s.assistant_chat.clear();
        s.assistant_options.clear();
        let kind = s.settings.agent_backend.trim().to_lowercase();
        if !kind.is_empty() {
            s.settings.harness_sessions.remove(&kind);
            let _ = s.settings.save_all();
        }
        s.assistant_chat_seq = s.assistant_chat_seq.wrapping_add(1);
    }
}

fn active_stt_model_name(state: &Arc<Mutex<AppState>>) -> String {
    if let Ok(s) = state.lock() {
        if let Some(e) = s.model_entries.get(s.selected_model) {
            let n = e.name.trim();
            if !n.is_empty() && n != "No models found" {
                return n.to_string();
            }
        }
    }
    String::new()
}

/// Deterministic answer to "what model / harness are you?" for BOTH the
/// local Needle 3 engine and external harnesses. Small Needle has no
/// self-knowledge and used to fall back to "didn't catch a supported
/// command" whenever asked its own name.
fn model_identity_answer(
    state: &Arc<Mutex<AppState>>,
    query: &str,
    harness_cfg: &crate::models::harness::HarnessConfig,
) -> Option<String> {
    let q = last_user_segment(query).trim().to_lowercase();
    if q.is_empty() || q.len() > 160 {
        return None;
    }
    let question_word = q.contains("what")
        || q.contains("which")
        || q.contains("your")
        || q.contains("who")
        || q.contains("name");
    let asks_model = (q.contains("model") && question_word)
        || ((q.contains("harness") || q.contains("backend") || q.contains("agent")) && question_word)
        || q.contains("who are you")
        || q.contains("what are you")
        || q.contains("which assistant")
        || q.contains("what assistant")
        || q.contains("what ai")
        || q.contains("what llm")
        || q.contains("what agent");
    if !asks_model {
        return None;
    }
    let kind = harness_cfg.kind.trim().to_lowercase();
    let stt_model = active_stt_model_name(state);
    if !kind.is_empty() && kind != "needle" {
        use crate::models::harness;
        let label = harness::kind_label_for_id(&kind);
        let model = harness_cfg.model.trim();
        let harness_answer = if model.is_empty() {
            format!(
                "I am {label}, an external agent harness, using its default model."
            )
        } else {
            format!("I am {label}, an external agent harness, using model {model}.")
        };
        if harness::configured(harness_cfg) && harness::available(harness_cfg).is_ok() {
            return Some(harness_answer);
        }
        return Some(format!(
            "{harness_answer} {label} is not available right now, so commands fall back to Needle 3."
        ));
    }
    let mut ans =
        "I am Needle 3, QuickSTT's built-in local assistant model (needle3.cact)."
            .to_string();
    if q.contains("stt")
        || q.contains("speech")
        || q.contains("transcri")
        || q.contains("dictation")
    {
        if !stt_model.is_empty() {
            ans.push_str(&format!(" The active speech-to-text model is {stt_model}."));
        }
    }
    Some(ans)
}

/// Current unix time in milliseconds (turn timing for the Agent chat UI).
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Reset per-turn activity/usage/elapsed state when a new agent turn starts.
pub fn begin_agent_turn(s: &mut AppState) {
    s.assistant_activity.clear();
    s.assistant_activity_summary = String::new();
    s.assistant_turn_started_ms = now_ms();
    s.assistant_elapsed_ms = 0;
    s.assistant_usage = crate::models::harness::HarnessUsage::default();
    s.assistant_activity_seq = s.assistant_activity_seq.wrapping_add(1);
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(max).collect();
        out.push('…');
        out
    }
}

/// One-line preview for the activity header from a tool detail.
fn activity_preview(name: &str, detail: &str) -> String {
    let first = detail.lines().next().unwrap_or("").trim();
    if first.is_empty() {
        format!("Running {name}…")
    } else {
        format!("{} {}", name, truncate_chars(first, 64))
    }
}

/// Apply one streaming harness event to the shared activity/usage state.
fn apply_harness_event(
    s: &mut AppState,
    ev: crate::models::harness::HarnessEvent,
    tool_map: &mut std::collections::HashMap<String, u64>,
    thinking_id: &mut Option<u64>,
    next_id: &mut u64,
    started: std::time::Instant,
) {
    use crate::models::harness::HarnessEvent as E;
    let elapsed = started.elapsed().as_millis() as u64;
    s.assistant_elapsed_ms = elapsed;
    match ev {
        E::Session(_) => {}
        E::Status(text) => {
            s.assistant_activity_summary = truncate_chars(text.trim(), 120);
        }
        E::Thinking(text) => {
            let t = text.trim();
            if t.is_empty() {
                return;
            }
            if let Some(id) = *thinking_id {
                if let Some(item) = s.assistant_activity.iter_mut().find(|a| a.id == id) {
                    if item.detail.chars().count() < 1700 {
                        if !item.detail.is_empty() && !item.detail.ends_with('\n') {
                            item.detail.push(' ');
                        }
                        item.detail.push_str(t);
                    }
                    item.elapsed_ms = elapsed;
                    s.assistant_activity_summary = "Thinking…".into();
                    return;
                }
            }
            *next_id += 1;
            let id = *next_id;
            *thinking_id = Some(id);
            s.assistant_activity.push(AgentActivity {
                id,
                kind: 0,
                title: "Thinking".into(),
                detail: truncate_chars(t, 2000),
                status: 0,
                elapsed_ms: elapsed,
            });
            s.assistant_activity_summary = "Thinking…".into();
        }
        E::ToolStart { id, name, detail } => {
            *thinking_id = None;
            *next_id += 1;
            let aid = *next_id;
            tool_map.insert(id, aid);
            s.assistant_activity.push(AgentActivity {
                id: aid,
                kind: 1,
                title: truncate_chars(&name, 80),
                detail: truncate_chars(&detail, 2000),
                status: 0,
                elapsed_ms: elapsed,
            });
            s.assistant_activity_summary = activity_preview(&name, &detail);
        }
        E::ToolEnd { id, name, detail, error } => {
            let aid = tool_map.get(&id).copied().or_else(|| {
                s.assistant_activity
                    .iter()
                    .rev()
                    .find(|a| a.kind == 1 && a.status == 0 && (a.title == name || name.is_empty()))
                    .map(|a| a.id)
            });
            if let Some(aid) = aid {
                if let Some(item) = s.assistant_activity.iter_mut().find(|a| a.id == aid) {
                    item.status = if error { 2 } else { 1 };
                    item.elapsed_ms = elapsed;
                    let d = detail.trim();
                    if !d.is_empty() && item.detail.chars().count() < 1800 {
                        if !item.detail.is_empty() {
                            item.detail.push_str("\n\n");
                        }
                        item.detail.push_str(&truncate_chars(d, 600));
                    }
                    s.assistant_activity_summary = format!(
                        "{} {}",
                        truncate_chars(&item.title, 48),
                        if error { "failed" } else { "done" }
                    );
                }
            } else {
                // Harnesses that report only the completed tool event still
                // get a visible (finished) tool row in the timeline.
                *next_id += 1;
                let aid = *next_id;
                tool_map.insert(id, aid);
                let name = if name.trim().is_empty() { "tool".to_string() } else { name.clone() };
                s.assistant_activity.push(AgentActivity {
                    id: aid,
                    kind: 1,
                    title: truncate_chars(&name, 80),
                    detail: truncate_chars(detail.trim(), 2000),
                    status: if error { 2 } else { 1 },
                    elapsed_ms: elapsed,
                });
                s.assistant_activity_summary = format!(
                    "{} {}",
                    truncate_chars(&name, 48),
                    if error { "failed" } else { "done" }
                );
            }
        }
        E::Text(_) => {
            if s.assistant_activity_summary.is_empty()
                || s.assistant_activity_summary.ends_with("done")
                || s.assistant_activity_summary.starts_with("Thinking")
                || s.assistant_activity_summary.starts_with("Running")
            {
                s.assistant_activity_summary = "Writing response…".into();
            }
        }
        E::Usage(u) => {
            s.assistant_usage = u;
        }
        E::Error(msg) => {
            s.assistant_activity_summary = format!("Error: {}", truncate_chars(msg.trim(), 80));
        }
    }
    if s.assistant_activity.len() > 40 {
        let excess = s.assistant_activity.len() - 40;
        s.assistant_activity.drain(..excess);
    }
    s.assistant_activity_seq = s.assistant_activity_seq.wrapping_add(1);
}

/// Handle `/slash` commands locally (handled before any harness/Needle call).
fn handle_agent_command(s: &mut AppState, text: &str) -> bool {
    let t = text.trim();
    let (cmd, arg) = match t.split_once(char::is_whitespace) {
        Some((c, a)) => (c.to_lowercase(), a.trim()),
        None => (t.to_lowercase(), ""),
    };
    match cmd.as_str() {
        "/compact" => {
            if s.assistant_chat.len() > 2 {
                let keep = s.assistant_chat.len() - 2;
                s.assistant_chat.drain(..keep);
            }
            let kind = s.settings.agent_backend.trim().to_lowercase();
            if !kind.is_empty() {
                s.settings.harness_sessions.remove(&kind);
                let _ = s.settings.save_all();
            }
            let mem = crate::models::memory::load();
            let msg = format!(
                "Context compacted — memory preserved (~{} tokens). The next message starts a fresh harness session.",
                crate::models::memory::estimate_tokens(&mem)
            );
            chat_push(s, 2, &msg);
            true
        }
        "/memory" => {
            let mem = crate::models::memory::load();
            let msg = format!(
                "Persistent memory (~{} / {} tokens):\n\n{}",
                crate::models::memory::estimate_tokens(&mem),
                crate::models::memory::MAX_TOKENS,
                mem
            );
            chat_push(s, 2, &msg);
            s.assistant_memory_seq = s.assistant_memory_seq.wrapping_add(1);
            true
        }
        "/remember" => {
            if arg.is_empty() {
                chat_push(s, 2, "Usage: /remember <fact to save in memory>");
            } else {
                match crate::models::memory::remember(arg) {
                    Ok(mem) => {
                        let msg = format!(
                            "Saved to memory (~{} tokens).\n\n{}",
                            crate::models::memory::estimate_tokens(&mem),
                            mem
                        );
                        chat_push(s, 2, &msg);
                        s.assistant_memory_seq = s.assistant_memory_seq.wrapping_add(1);
                    }
                    Err(e) => chat_push(s, 2, &format!("Could not save memory: {e}")),
                }
            }
            true
        }
        "/forget" => {
            if arg.is_empty() {
                chat_push(s, 2, "Usage: /forget <text to remove from memory>");
            } else {
                match crate::models::memory::forget(arg) {
                    Ok(mem) => {
                        let msg = format!(
                            "Removed matching memory lines (~{} tokens).",
                            crate::models::memory::estimate_tokens(&mem)
                        );
                        chat_push(s, 2, &msg);
                        s.assistant_memory_seq = s.assistant_memory_seq.wrapping_add(1);
                    }
                    Err(e) => chat_push(s, 2, &format!("Could not update memory: {e}")),
                }
            }
            true
        }
        "/clear" => {
            s.assistant_chat.clear();
            s.assistant_options.clear();
            let kind = s.settings.agent_backend.trim().to_lowercase();
            if !kind.is_empty() {
                s.settings.harness_sessions.remove(&kind);
                let _ = s.settings.save_all();
            }
            s.assistant_chat_seq = s.assistant_chat_seq.wrapping_add(1);
            true
        }
        "/help" | "/commands" => {
            let help = "QuickSTT commands:\n/compact — summarise/trim context and start a fresh harness session (memory kept)\n/memory — show persistent memory\n/remember <fact> — append a fact to memory\n/forget <text> — remove memory lines containing text\n/clear — clear the transcript and harness session\n/help — show this list";
            chat_push(s, 2, help);
            true
        }
        _ => false,
    }
}

/// Submit a typed chat reply: record it, then run the turn. External harnesses
/// get the rich chat prompt (memory + vision/computer-use guidance) and a
/// native resumable session when they support one; Needle gets the raw text.
pub fn submit_assistant_chat(state: &Arc<Mutex<AppState>>, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let (epoch, handled) = {
        let mut s = match state.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if handle_agent_command(&mut s, text) {
            return;
        }
        s.assistant_epoch = s.assistant_epoch.wrapping_add(1);
        let epoch = s.assistant_epoch;
        begin_agent_turn(&mut s);
        chat_push(&mut s, 0, text);
        (epoch, false)
    };
    let _ = handled;
    let st = Arc::clone(state);
    let text = text.to_string();
    std::thread::Builder::new()
        .name("assistant-chat".to_string())
        .spawn(move || {
            run_assistant_chat_worker(&st, &text, epoch);
        })
        .ok();
}

/// Chat-turn worker: runs the external harness with streaming activity and
/// token usage, or falls back to Needle 3 (via `run_assistant_query_worker`)
/// when no usable harness is configured.
fn run_assistant_chat_worker(state: &Arc<Mutex<AppState>>, user_text: &str, epoch: u64) {
    if assistant_epoch_stale(state, epoch) {
        return;
    }
    use crate::models::harness::{self, HarnessEvent, HarnessRunOpts};
    use crate::models::tts::TtsEngine;

    let (cfg, kind, label, session, tts_enabled, muted, harness_output) = {
        let s = match state.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        let kind = s.settings.agent_backend.trim().to_lowercase();
        let cfg = harness::HarnessConfig {
            kind: kind.clone(),
            binary: s.settings.harness_binary.clone(),
            workdir: s.settings.harness_workdir.clone(),
            args: s.settings.harness_args.clone(),
            model: s.settings.harness_model.clone(),
            agent: s.settings.harness_agent.clone(),
            timeout_secs: s.settings.harness_timeout_secs,
            auto_approve: s.settings.harness_auto_approve,
        };
        let supports_session = matches!(
            kind.as_str(),
            "opencode" | "pi" | "codex" | "claude" | "antigravity"
        );
        let session = if supports_session {
            s.settings.harness_sessions.get(&kind).cloned().unwrap_or_default()
        } else {
            String::new()
        };
        (
            cfg,
            kind.clone(),
            harness::kind_label_for_id(&kind).to_string(),
            session,
            s.settings.tts_enabled,
            s.settings.assistant_muted,
            s.settings.harness_output.trim().to_lowercase(),
        )
    };
    let use_harness = !kind.is_empty()
        && kind != "needle"
        && harness::configured(&cfg)
        && harness::available(&cfg).is_ok();
    if !use_harness {
        run_assistant_query_worker(state, user_text, epoch);
        return;
    }

    if let Some(answer) = model_identity_answer(state, user_text, &cfg) {
        if assistant_epoch_stale(state, epoch) {
            return;
        }
        {
            let mut s = state.lock().unwrap();
            if epoch != s.assistant_epoch {
                return;
            }
            s.assistant_busy = false;
            s.assistant_status = answer.clone();
            s.assistant_last_reply = answer.clone();
            chat_push(&mut s, 1, &answer);
            s.assistant_reply_seq = s.assistant_reply_seq.saturating_add(1);
        }
        info!("Assistant identity reply: {}", answer);
        if tts_enabled && !muted && !assistant_epoch_stale(state, epoch) {
            TtsEngine::global().speak(&answer);
        }
        return;
    }

    let memory = crate::models::memory::load();
    let transcript = if session.is_empty() {
        let s = match state.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        let mut tr = String::new();
        for (k, entry) in s.assistant_chat.iter().rev().take(15).rev() {
            match k {
                0 => tr.push_str(&format!("User: {entry}\n")),
                1 => tr.push_str(&format!("Agent: {entry}\n")),
                _ => {}
            }
        }
        tr
    } else {
        String::new()
    };
    {
        if let Ok(mut s) = state.lock() {
            if epoch != s.assistant_epoch {
                return;
            }
            s.assistant_busy = true;
            s.assistant_status = format!("Running: {}", last_user_segment(user_text));
            if s.assistant_activity_summary.is_empty() {
                s.assistant_activity_summary = format!("{label} is working…");
            }
        }
    }
    let cu_exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let opts = HarnessRunOpts {
        chat_mode: true,
        memory: memory.clone(),
        transcript,
        session_id: session.clone(),
        cu_exe,
    };
    let started = std::time::Instant::now();
    let mut tool_map: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    let mut thinking_id: Option<u64> = None;
    let mut next_id: u64 = 0;
    let mut last_session: Option<String> = None;
    let mut on_event = |ev: HarnessEvent| {
        if let HarnessEvent::Session(ref sid) = ev {
            last_session = Some(sid.clone());
        }
        let Ok(mut s) = state.lock() else { return };
        if epoch != s.assistant_epoch {
            return;
        }
        apply_harness_event(
            &mut s,
            ev,
            &mut tool_map,
            &mut thinking_id,
            &mut next_id,
            started,
        );
    };
    let result = harness::run_rich(
        &cfg,
        user_text,
        &opts,
        &|| assistant_epoch_stale(state, epoch),
        &mut on_event,
    );
    if assistant_epoch_stale(state, epoch) {
        return;
    }
    let spoken_of = |text: &str| -> String {
        const MAX_SPOKEN: usize = 240;
        let mut out: String = text.chars().take(MAX_SPOKEN).collect();
        if text.chars().count() > MAX_SPOKEN {
            out.push_str("…");
        }
        out
    };
    match result {
        Ok(outcome) => {
            let (clean, mem_update) = crate::models::memory::split_memory_block(&outcome.text);
            let clean = if clean.trim().is_empty() {
                outcome.text.trim().to_string()
            } else {
                clean
            };
            let mut memory_saved = false;
            if let Some(mem) = mem_update {
                if !mem.trim().is_empty() {
                    if let Err(e) = crate::models::memory::save(&mem) {
                        warn!("Agent memory update failed: {e:#}");
                    } else {
                        memory_saved = true;
                        info!("Agent memory updated (~{} tokens)", crate::models::memory::estimate_tokens(&mem));
                    }
                }
            }
            let session_id = outcome.session_id.clone().or(last_session);
            let elapsed = started.elapsed().as_millis() as u64;
            let spoken = spoken_of(&clean);
            {
                let mut s = state.lock().unwrap();
                if epoch != s.assistant_epoch {
                    return;
                }
                s.assistant_busy = false;
                s.assistant_activity_summary = format!("{label} done");
                s.assistant_elapsed_ms = elapsed;
                s.assistant_usage = outcome.usage.clone();
                for item in s.assistant_activity.iter_mut() {
                    if item.status == 0 {
                        item.status = 1;
                    }
                }
                if let Some(sid) = session_id {
                    if matches!(
                        kind.as_str(),
                        "opencode" | "pi" | "codex" | "claude" | "antigravity"
                    ) {
                        s.settings.harness_sessions.insert(kind.clone(), sid);
                        let _ = s.settings.save_all();
                    }
                }
                if memory_saved {
                    s.assistant_memory_seq = s.assistant_memory_seq.wrapping_add(1);
                }
                s.assistant_status = format!("{label} done");
                s.assistant_last_reply = clean.clone();
                chat_push(&mut s, 1, &clean);
                s.assistant_reply_seq = s.assistant_reply_seq.saturating_add(1);
                s.assistant_activity_seq = s.assistant_activity_seq.wrapping_add(1);
                if harness_output == "paste" || harness_output == "both" {
                    s.assistant_paste_text = clean.clone();
                    s.assistant_paste_seq = s.assistant_paste_seq.saturating_add(1);
                }
            }
            info!("Harness [{label}] reply: {}", spoken);
            if tts_enabled && !muted && !assistant_epoch_stale(state, epoch) {
                TtsEngine::global().speak(&spoken);
            }
        }
        Err(e) => {
            if assistant_epoch_stale(state, epoch) {
                return;
            }
            let elapsed = started.elapsed().as_millis() as u64;
            let msg = format!("Agent error: {e:#}");
            let spoken = spoken_of(&msg);
            {
                let mut s = state.lock().unwrap();
                if epoch != s.assistant_epoch {
                    return;
                }
                s.assistant_busy = false;
                s.assistant_elapsed_ms = elapsed;
                s.assistant_activity_summary = format!("Stopped: {}", truncate_chars(&format!("{e:#}"), 90));
                for item in s.assistant_activity.iter_mut() {
                    if item.status == 0 {
                        item.status = 2;
                    }
                }
                s.assistant_activity_seq = s.assistant_activity_seq.wrapping_add(1);
                s.assistant_status = spoken.clone();
                s.assistant_last_reply = spoken.clone();
                chat_push(&mut s, 2, &spoken);
                s.assistant_reply_seq = s.assistant_reply_seq.saturating_add(1);
            }
            warn!("Harness [{label}] failed: {e:#}");
            if tts_enabled && !muted && !assistant_epoch_stale(state, epoch) {
                TtsEngine::global().speak(&spoken);
            }
        }
    }
}

/// True when the captured turn generation no longer matches — the turn
/// was cancelled or superseded by a newer query.
fn assistant_epoch_stale(state: &Arc<Mutex<AppState>>, epoch: u64) -> bool {
    state
        .lock()
        .map(|s| s.assistant_epoch != epoch)
        .unwrap_or(false)
}

/// The last "User: …" segment of a (possibly context-wrapped) prompt —
/// what status lines and the Needle fallback should show/parse.
fn last_user_segment(prompt: &str) -> String {
    prompt
        .rsplit("\nUser: ")
        .next()
        .unwrap_or(prompt)
        .trim()
        .to_string()
}

fn run_assistant_query_worker(state: &Arc<Mutex<AppState>>, query_text: &str, epoch: u64) {
    if assistant_epoch_stale(state, epoch) {
        return; // cancelled/superseded before the worker even started
    }
    use crate::models::assistant::{execute_action, AssistantAction, AssistantEngine, ControlIntent};
    use crate::models::tts::TtsEngine;

    let (prefs, default_platform, tts_enabled, muted, cached_options, harness_cfg, harness_output) = {
        let mut s = state.lock().unwrap();
        if epoch != s.assistant_epoch {
            return; // cancelled/superseded between spawn and start
        }
        s.assistant_busy = true;
        s.assistant_status = format!("Running: {}", last_user_segment(query_text));
        (
            s.settings.media_prefs(),
            s.settings.default_media_platform.clone(),
            s.settings.tts_enabled,
            s.settings.assistant_muted,
            s.assistant_options.clone(),
            crate::models::harness::HarnessConfig {
                kind: s.settings.agent_backend.trim().to_lowercase(),
                binary: s.settings.harness_binary.clone(),
                workdir: s.settings.harness_workdir.clone(),
                args: s.settings.harness_args.clone(),
                model: s.settings.harness_model.clone(),
                agent: s.settings.harness_agent.clone(),
                timeout_secs: s.settings.harness_timeout_secs,
                auto_approve: s.settings.harness_auto_approve,
            },
            s.settings.harness_output.trim().to_lowercase(),
        )
    };

    // Deterministic identity answers ("what model are you", "which
    // harness") work for BOTH Needle 3 and external harnesses before any
    // model/harness turn is dispatched.
    if let Some(answer) = model_identity_answer(state, query_text, &harness_cfg) {
        if assistant_epoch_stale(state, epoch) {
            return;
        }
        {
            let mut s = state.lock().unwrap();
            if epoch != s.assistant_epoch {
                return;
            }
            s.assistant_busy = false;
            s.assistant_status = answer.clone();
            s.assistant_last_reply = answer.clone();
            chat_push(&mut s, 1, &answer);
            s.assistant_reply_seq = s.assistant_reply_seq.saturating_add(1);
        }
        info!("Assistant identity reply: {}", answer);
        if tts_enabled && !muted && !assistant_epoch_stale(state, epoch) {
            TtsEngine::global().speak(&answer);
        }
        return;
    }

    // External harness backend (OpenCode / Pi / OpenBot / custom CLI):
    // the user's own agent runs the spoken command; QuickSTT speaks (and
    // optionally pastes) the answer. Pre-flight failures (not configured,
    // binary not found) fall through to the built-in Needle path below;
    // a failure AFTER the harness accepted the prompt is reported, never
    // silently re-run through Needle (side effects may already exist).
    if !harness_cfg.kind.is_empty() && harness_cfg.kind != "needle" {
        use crate::models::harness;
        if harness::configured(&harness_cfg) {
            match harness::available(&harness_cfg) {
                Ok(_bin) => {
                    let label = harness::kind_label_for_id(&harness_cfg.kind);
                    if assistant_epoch_stale(state, epoch) {
                        return; // cancelled during availability probe
                    }
                    if let Ok(mut s) = state.lock() {
                        s.assistant_status = format!("{label} is working…");
                    }
                    // Super-short spoken replies: the harness is instructed
                    // to answer in ≤2 sentences (harness::run prefix); this
                    // is only the safety cut for verbose models.
                    let spoken_of = |text: &str| -> String {
                        const MAX_SPOKEN: usize = 200;
                        let mut out: String = text.chars().take(MAX_SPOKEN).collect();
                        if text.chars().count() > MAX_SPOKEN {
                            out.push_str("…");
                        }
                        out
                    };
                    match harness::run_rich(
                        &harness_cfg,
                        query_text,
                        &harness::HarnessRunOpts::default(),
                        &|| assistant_epoch_stale(state, epoch),
                        &mut |_ev| {},
                    ) {
                        Ok(outcome) => {
                            let answer = outcome.text;
                            if assistant_epoch_stale(state, epoch) {
                                return; // CancelAssistant already finalized the UI
                            }
                            let spoken = spoken_of(&answer);
                            {
                                let mut s = state.lock().unwrap();
                                if epoch != s.assistant_epoch {
                                    return; // cancelled between check and lock
                                }
                                s.assistant_busy = false;
                                s.assistant_status = format!("{label} done");
                                s.assistant_last_reply = answer.clone();
                                chat_push(&mut s, 1, &answer);
                                s.assistant_reply_seq = s.assistant_reply_seq.saturating_add(1);
                                if harness_output == "paste" || harness_output == "both" {
                                    s.assistant_paste_text = answer.clone();
                                    s.assistant_paste_seq = s.assistant_paste_seq.saturating_add(1);
                                }
                            }
                            info!("Harness [{label}] reply: {}", spoken);
                            if tts_enabled && !muted && !assistant_epoch_stale(state, epoch) {
                                TtsEngine::global().speak(&spoken);
                            }
                            return;
                        }
                        Err(e) => {
                            if assistant_epoch_stale(state, epoch) {
                                return; // CancelAssistant already finalized the UI
                            }
                            let spoken = spoken_of(&format!("Agent failed: {e:#}"));
                            {
                                let mut s = state.lock().unwrap();
                                if epoch != s.assistant_epoch {
                                    return;
                                }
                                s.assistant_busy = false;
                                s.assistant_status = spoken.clone();
                                s.assistant_last_reply = spoken.clone();
                                chat_push(&mut s, 2, &spoken);
                                s.assistant_reply_seq = s.assistant_reply_seq.saturating_add(1);
                            }
                            warn!("Harness [{label}] failed: {e:#}");
                            if tts_enabled && !muted && !assistant_epoch_stale(state, epoch) {
                                TtsEngine::global().speak(&spoken);
                            }
                            return;
                        }
                    }
                }
                Err(reason) => {
                    warn!("Harness unavailable ({reason}); falling back to Needle 3");
                }
            }
        }
    }

    if !AssistantEngine::assets_present() {
        if assistant_epoch_stale(state, epoch) {
            return;
        }
        if let Ok(mut s) = state.lock() {
            if epoch != s.assistant_epoch {
                return;
            }
            s.assistant_downloading = true;
            s.assistant_download_progress = 0;
            s.assistant_status = "Downloading Needle 3 model...".into();
        }
        let st_cb = Arc::clone(state);
        let res = AssistantEngine::download_assets(move |msg, pct| {
            if assistant_epoch_stale(&st_cb, epoch) {
                return;
            }
            if let Ok(mut s) = st_cb.lock() {
                s.assistant_download_progress = pct;
                s.assistant_status = format!("{} ({}%)", msg, pct);
            }
        });
        if let Ok(mut s) = state.lock() {
            // Clear the flag even when stale (no fresh download starts
            // without setting it), but don't resurrect stale status.
            s.assistant_downloading = false;
            if epoch == s.assistant_epoch && res.is_ok() {
                s.assistant_download_progress = 100;
            }
        }
        if assistant_epoch_stale(state, epoch) {
            return; // cancelled during download; handler finalized the UI
        }
        if let Err(e) = res {
            warn!("Needle 3 auto-download failed: {}", e);
        }
    }

    if tts_enabled && !muted && !assistant_epoch_stale(state, epoch) {
        if !TtsEngine::assets_present() {
            spawn_tts_download(Arc::clone(state));
        } else if !TtsEngine::global().voice_ready() {
            let voice = TtsEngine::global().selected_voice();
            spawn_tts_voice_download(Arc::clone(state), voice);
        }
    }

    // Needle fallthrough (harness unavailable) must parse the bare user
    // command, not a context-wrapped chat prompt.
    let needle_owned;
    let needle_query: &str = if query_text.starts_with("Conversation so far:\n") {
        needle_owned = last_user_segment(query_text);
        &needle_owned
    } else {
        query_text
    };
    let action = match AssistantEngine::global().process_command(needle_query) {
        Ok(a) => a,
        Err(e) => {
            warn!("Needle 3 inference error ({e}), using deterministic fallback");
            crate::models::assistant::parse_needle_response(needle_query, r#"{"function_calls":[]}"#)
        }
    };

    // Fast parallel path: as soon as Needle 3 identifies PlayMedia (without explicit
    // "show options"), check cached browser availability (<0.1ms). If installed (e.g.
    // Brave/Chrome/Firefox), announce playback immediately via Eve TTS in parallel
    // while searching YouTube/Spotify and launching the browser tab.
    let mut pre_spoke = false;
    if let AssistantAction::PlayMedia {
        query,
        platform,
        browser,
        show_options: false,
    } = &action
    {
        if crate::actions::media::precheck_media_browser(browser.as_deref(), &prefs).is_ok() {
            let eff_plat = if platform.trim().is_empty() {
                default_platform.as_str()
            } else {
                platform.as_str()
            };
            let plat_label = if eff_plat.eq_ignore_ascii_case("spotify") {
                "Spotify"
            } else {
                "YouTube"
            };
            let q_clean = query.trim();
            if !q_clean.is_empty() {
                if assistant_epoch_stale(state, epoch) {
                    return; // cancelled while Needle was thinking
                }
                let pre_reply = format!("Playing {} on {}.", q_clean, plat_label);
                {
                    let mut s = state.lock().unwrap();
                    s.assistant_status = pre_reply.clone();
                    s.assistant_last_reply = pre_reply.clone();
                    s.assistant_reply_seq = s.assistant_reply_seq.saturating_add(1);
                }
                if tts_enabled && !muted && !assistant_epoch_stale(state, epoch) {
                    TtsEngine::global().speak(&pre_reply);
                    pre_spoke = true;
                }
            }
        }
    }

    if assistant_epoch_stale(state, epoch) {
        return; // cancelled while Needle was thinking; handler finalized the UI
    }
    let outcome = execute_action(&action, &prefs, &default_platform, &cached_options);
    let clear_options = matches!(
        action,
        AssistantAction::SelectOption { .. }
            | AssistantAction::Control {
                intent: ControlIntent::Done | ControlIntent::Cancel
            }
    );

    if assistant_epoch_stale(state, epoch) {
        return; // cancelled during execution; handler finalized the UI
    }
    {
        let mut s = state.lock().unwrap();
        if epoch != s.assistant_epoch {
            return; // cancelled between check and lock
        }
        s.assistant_busy = false;
        s.assistant_status = outcome.status_text.clone();
        if !pre_spoke || outcome.device_unreachable {
            s.assistant_last_reply = outcome.spoken_reply.clone();
            s.assistant_reply_seq = s.assistant_reply_seq.saturating_add(1);
        }
        if clear_options {
            s.assistant_options.clear();
        } else if !outcome.options.is_empty() {
            s.assistant_options = outcome.options.clone();
        }
        let chat_text = s.assistant_last_reply.clone();
        chat_push(&mut s, 1, &chat_text);
    }

    info!("Assistant reply: {}", outcome.spoken_reply);
    if tts_enabled && !muted && !assistant_epoch_stale(state, epoch)
        && (!pre_spoke || outcome.device_unreachable)
        && !outcome.spoken_reply.trim().is_empty()
    {
        TtsEngine::global().speak(&outcome.spoken_reply);
    }
}

fn run_assistant_select_worker(state: &Arc<Mutex<AppState>>, choice_num: usize, epoch: u64) {
    if assistant_epoch_stale(state, epoch) {
        return;
    }
    use crate::models::assistant::{execute_action, AssistantAction};
    use crate::models::tts::TtsEngine;

    let (prefs, default_platform, tts_enabled, muted, cached_options) = {
        let mut s = state.lock().unwrap();
        if epoch != s.assistant_epoch {
            return;
        }
        s.assistant_busy = true;
        (
            s.settings.media_prefs(),
            s.settings.default_media_platform.clone(),
            s.settings.tts_enabled,
            s.settings.assistant_muted,
            s.assistant_options.clone(),
        )
    };

    let action = AssistantAction::SelectOption {
        number: choice_num.max(1),
    };
    if assistant_epoch_stale(state, epoch) {
        return; // cancelled before the action ran
    }
    let outcome = execute_action(&action, &prefs, &default_platform, &cached_options);

    if assistant_epoch_stale(state, epoch) {
        return;
    }
    {
        let mut s = state.lock().unwrap();
        if epoch != s.assistant_epoch {
            return; // cancelled between check and lock
        }
        s.assistant_busy = false;
        s.assistant_status = outcome.status_text.clone();
        s.assistant_last_reply = outcome.spoken_reply.clone();
        let chat_text = s.assistant_last_reply.clone();
        chat_push(&mut s, 1, &chat_text);
        s.assistant_reply_seq = s.assistant_reply_seq.saturating_add(1);
        if !outcome.device_unreachable {
            s.assistant_options.clear();
        }
    }

    if tts_enabled && !muted && !assistant_epoch_stale(state, epoch) && !outcome.spoken_reply.trim().is_empty() {
        TtsEngine::global().speak(&outcome.spoken_reply);
    }
}

fn spawn_assistant_download(state: Arc<Mutex<AppState>>) {
    use crate::models::assistant::AssistantEngine;
    if AssistantEngine::assets_present() {
        if let Ok(mut s) = state.lock() {
            s.assistant_status = "Needle 3 AI ready".into();
        }
        return;
    }
    let busy = state
        .lock()
        .map(|s| s.assistant_downloading || s.is_downloading)
        .unwrap_or(false);
    if busy {
        return;
    }
    std::thread::Builder::new()
        .name("dl-needle3".to_string())
        .spawn(move || {
            if let Ok(mut s) = state.lock() {
                s.assistant_downloading = true;
                s.assistant_download_progress = 0;
                s.download_name = "Needle 3 AI".into();
                s.download_status = "Starting Needle 3 download...".into();
                s.assistant_status = s.download_status.clone();
            }
            let st_cb = Arc::clone(&state);
            let res = AssistantEngine::download_assets(move |msg, pct| {
                if let Ok(mut s) = st_cb.lock() {
                    s.assistant_download_progress = pct;
                    s.download_status = msg.to_string();
                    s.assistant_status = msg.to_string();
                }
            });
            if let Ok(mut s) = state.lock() {
                s.assistant_downloading = false;
                match res {
                    Ok(()) => {
                        s.assistant_download_progress = 100;
                        s.download_status = "Needle 3 AI ready".into();
                        s.assistant_status = "Needle 3 AI ready".into();
                    }
                    Err(e) => {
                        s.assistant_download_progress = 0;
                        s.download_status = format!("Needle 3 download failed: {e}");
                        s.assistant_status = s.download_status.clone();
                    }
                }
            }
        })
        .ok();
}

/// Download the Pocket TTS engine (ONNX graph + ONNX Runtime).
fn spawn_tts_download(state: Arc<Mutex<AppState>>) {
    use crate::models::tts::TtsEngine;
    if TtsEngine::assets_present() {
        if let Ok(mut s) = state.lock() {
            s.assistant_status = "Pocket TTS engine ready".into();
        }
        return;
    }
    let busy = state
        .lock()
        .map(|s| s.tts_engine_downloading || s.tts_voice_downloading || s.is_downloading)
        .unwrap_or(false);
    if busy || TtsEngine::global().is_downloading() {
        return;
    }
    TtsEngine::global().set_downloading(true);
    std::thread::Builder::new()
        .name("dl-pocket-tts".to_string())
        .spawn(move || {
            if let Ok(mut s) = state.lock() {
                s.tts_engine_downloading = true;
                s.tts_engine_progress = 0;
                s.download_name = "Pocket TTS".into();
                s.download_status = "Starting Pocket TTS download...".into();
                s.assistant_status = s.download_status.clone();
            }
            let st_cb = Arc::clone(&state);
            let res = TtsEngine::download_assets(move |msg, pct| {
                if let Ok(mut s) = st_cb.lock() {
                    s.tts_engine_progress = pct;
                    s.download_status = msg.to_string();
                    s.assistant_status = msg.to_string();
                }
            });
            if let Ok(mut s) = state.lock() {
                s.tts_engine_downloading = false;
                match res {
                    Ok(()) => {
                        s.tts_engine_progress = 100;
                        s.download_status = "Pocket TTS engine ready".into();
                        s.assistant_status = "Pocket TTS engine ready — download a voice".into();
                    }
                    Err(e) => {
                        s.tts_engine_progress = 0;
                        s.download_status = format!("Pocket TTS download failed: {e}");
                        s.assistant_status = s.download_status.clone();
                    }
                }
            }
            TtsEngine::global().set_downloading(false);
        })
        .ok();
}

/// Download the selected speaker embedding (a few MB) for Pocket TTS.
fn spawn_tts_voice_download(state: Arc<Mutex<AppState>>, voice: String) {
    use crate::models::tts::TtsEngine;
    if !TtsEngine::assets_present() {
        if let Ok(mut s) = state.lock() {
            s.assistant_status = "Download the Pocket TTS engine first".into();
        }
        return;
    }
    if crate::models::tts::voice_present(&voice) {
        if let Ok(mut s) = state.lock() {
            s.tts_voice_progress = 100;
            s.assistant_status = format!(
                "{} voice ready",
                crate::models::tts::voice_label(&voice)
            );
        }
        return;
    }
    let busy = state
        .lock()
        .map(|s| s.tts_voice_downloading || s.tts_engine_downloading || s.is_downloading)
        .unwrap_or(false);
    if busy {
        return;
    }
    std::thread::Builder::new()
        .name("dl-tts-voice".to_string())
        .spawn(move || {
            if let Ok(mut s) = state.lock() {
                s.tts_voice_downloading = true;
                s.tts_voice_progress = 0;
                s.download_name = format!("Pocket TTS voice: {}", crate::models::tts::voice_label(&voice));
                s.download_status = "Starting voice download...".into();
                s.assistant_status = s.download_status.clone();
            }
            let st_cb = Arc::clone(&state);
            let res = TtsEngine::download_voice(&voice, move |msg, pct| {
                if let Ok(mut s) = st_cb.lock() {
                    s.tts_voice_progress = pct;
                    s.download_status = msg.to_string();
                    s.assistant_status = msg.to_string();
                }
            });
            if let Ok(mut s) = state.lock() {
                s.tts_voice_downloading = false;
                match res {
                    Ok(()) => {
                        s.tts_voice_progress = 100;
                        s.download_status = format!(
                            "{} voice ready",
                            crate::models::tts::voice_label(&voice)
                        );
                        s.assistant_status = s.download_status.clone();
                    }
                    Err(e) => {
                        s.tts_voice_progress = 0;
                        s.download_status = format!("Voice download failed: {e}");
                        s.assistant_status = s.download_status.clone();
                    }
                }
            }
        })
        .ok();
}

#[cfg(all(test, feature = "audio-capture"))]
mod ghost_tests {
    use super::*;

    fn write_wav(path: &std::path::Path, samples: &[i16]) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(path, spec).expect("wav writable");
        for &s in samples {
            w.write_sample(s).expect("sample writable");
        }
        w.finalize().expect("wav finalizable");
    }

    fn wav_path(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "quickstt-ghosttest-{}-{}.wav",
            tag,
            std::process::id()
        ))
    }

    #[test]
    fn clap_then_silence_is_silent() {
        // Trigger-blindness: a loud 300ms onset (the clap) followed by 2s
        // of room silence must score SILENT — the old whole-file peak
        // measurement passed this straight to the engine ("you").
        let mut pcm = vec![0i16; 16000 * 2 + 4800];
        for (i, s) in pcm.iter_mut().enumerate().take(4800) {
            *s = if i % 2 == 0 { 6000 } else { -6000 };
        }
        let p = wav_path("clap-silence");
        write_wav(&p, &pcm);
        assert!(wav_is_silent(&p), "clap-then-silence must be silent");
        // ...and its tail peak is room-level.
        assert!(wav_tail_peak(&p) < 400, "tail must be quiet");
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn speech_after_onset_is_not_silent() {
        // Same onset, then conversational-level speech: must NOT be gated.
        let mut pcm = vec![0i16; 16000 * 2 + 4800];
        for (i, s) in pcm.iter_mut().enumerate().take(4800) {
            *s = if i % 2 == 0 { 6000 } else { -6000 };
        }
        for (i, s) in pcm.iter_mut().enumerate().skip(8000).take(16000) {
            // Syllable-like bursts: 100ms on / 100ms near-off (real speech
            // modulates; a steady tone would read as background).
            let gate = if (i / 1600) % 2 == 0 { 1.0 } else { 0.05 };
            let ph = (i as f32 * 220.0 * 2.0 * std::f32::consts::PI / 16000.0).sin();
            *s = (ph * 3000.0 * gate) as i16;
        }
        let p = wav_path("clap-speech");
        write_wav(&p, &pcm);
        assert!(!wav_is_silent(&p), "speech tail must pass the gate");
        assert!(wav_tail_peak(&p) >= 400, "speech tail peak must be real");
        assert!(
            wav_speech_fraction(&p) >= 0.15,
            "speech tail must carry speech structure"
        );
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn steady_noise_has_no_speech_structure() {
        // The loud-room case that defeats peak gates: sustained 2000-peak
        // background (well above every absolute floor) with no bursts.
        // Self-normalizing fraction must still read ~0.
        let mut pcm = vec![0i16; 16000 * 2];
        for (i, s) in pcm.iter_mut().enumerate() {
            let ph = (i as f32 * 440.0 * 2.0 * std::f32::consts::PI / 16000.0).sin();
            *s = (ph * 2000.0) as i16;
        }
        let p = wav_path("steady-noise");
        write_wav(&p, &pcm);
        assert!(
            wav_speech_fraction(&p) < 0.15,
            "steady background must not count as speech"
        );
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn ghost_singletons_recognized() {
        for g in ["you", "You.", "  yeah  ", "THANK YOU", "...", ""] {
            assert!(is_ghost_singleton(g), "{g:?} must be a ghost");
        }
        for real in ["you are here", "hello world", "yes please go", "ok"] {
            assert!(!is_ghost_singleton(real), "{real:?} must NOT be a ghost");
        }
    }
}

#[cfg(test)]
mod sleepword_tests {
    use super::apply_sleepword_truncation;
    use super::{insert_utterance_in_order, AppState, PendingUtterance};
    use crate::settings::Settings;

    #[test]
    fn sleepword_single_word_cuts_and_discards_rest() {
        let (kept, hit) = apply_sleepword_truncation(
            "Play Hello by Adele, over. Ignore everything after this",
            "over",
        );
        assert!(hit);
        assert_eq!(kept, "Play Hello by Adele");
    }

    #[test]
    fn sleepword_respects_word_boundaries() {
        let (kept, hit) = apply_sleepword_truncation("Discover new songs on youtube", "over");
        assert!(!hit);
        assert_eq!(kept, "Discover new songs on youtube");
    }

    #[test]
    fn sleepword_sentence_matches_case_and_punctuation_insensitively() {
        let (kept, hit) = apply_sleepword_truncation(
            "Meet me at 5 pm, STOP LISTENING please discard the rest",
            "stop listening",
        );
        assert!(hit);
        assert_eq!(kept, "Meet me at 5 pm");
    }

    #[test]
    fn sleepword_at_start_produces_empty_output() {
        let (kept, hit) = apply_sleepword_truncation("over and out", "over");
        assert!(hit);
        assert!(kept.is_empty());
    }

    fn pending(text: &str) -> PendingUtterance {
        PendingUtterance {
            text: text.to_string(),
            wav_path: std::path::PathBuf::new(),
            model: String::new(),
            word_times: Vec::new(),
        }
    }

    #[test]
    fn utterances_apply_in_dispatch_order_not_completion_order() {
        // The reported bug: sentence 5 (short) finishes FIRST and used to
        // be appended/pasted before sentences 1–4. Results must apply in
        // seq order regardless of arrival order.
        let mut s = AppState::new(Settings::default());
        // seqs 4,2 arrive before their predecessors: nothing applies yet.
        assert!(insert_utterance_in_order(&mut s, 4, pending("sentence five")).is_empty());
        assert!(insert_utterance_in_order(&mut s, 2, pending("sentence three")).is_empty());
        // seq 0 unblocks only itself.
        let ready = insert_utterance_in_order(&mut s, 0, pending("sentence one"));
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].text, "sentence one");
        // seq 1 unblocks 1 then the held 2.
        let ready = insert_utterance_in_order(&mut s, 1, pending("sentence two"));
        let texts: Vec<&str> = ready.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["sentence two", "sentence three"]);
        // seq 3 unblocks 3 then the held 4.
        assert!(insert_utterance_in_order(&mut s, 3, pending("sentence four"))
            .iter()
            .map(|r| r.text.as_str())
            .collect::<Vec<_>>()
            == ["sentence four", "sentence five"]);
        assert_eq!(s.utterance_seq_apply, 5);
        assert!(s.utterance_holdback.is_empty());
    }

    #[test]
    fn stale_seq_after_abort_reset_is_dropped() {
        let mut s = AppState::new(Settings::default());
        assert!(insert_utterance_in_order(&mut s, 1, pending("held")).is_empty());
        // AbortTranscribe reset: skip every outstanding seq (0 and 1 were
        // dispatched, so next is already 2 when the reset runs).
        s.utterance_seq_next = 2;
        s.utterance_holdback.clear();
        s.utterance_seq_apply = s.utterance_seq_next;
        // A late arrival from the aborted epoch (seq 1) must not apply.
        assert!(insert_utterance_in_order(&mut s, 1, pending("late")).is_empty());
        // The next turn's first utterance applies immediately.
        let ready = insert_utterance_in_order(&mut s, 2, pending("new turn"));
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].text, "new turn");
    }
}
