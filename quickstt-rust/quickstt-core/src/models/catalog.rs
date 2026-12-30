use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelDescriptor {
    pub name: String,
    pub engine_family: EngineFamily,
    pub model_dir: String,
    pub size_mb: u32,
    pub widget_selectable: bool,
    /// 0-100 accuracy score for dashboard bars + recommendation weighting.
    #[serde(default = "default_accuracy")]
    pub accuracy: u8,
    /// 0-100 speed score (higher = faster, CPU-relative).
    #[serde(default = "default_speed")]
    pub speed: u8,
    /// One-line card blurb (dashboard).
    #[serde(default)]
    pub blurb: String,
    /// True when the model only makes sense with a discrete GPU
    /// (hidden on CPU/iGPU machines).
    #[serde(default)]
    pub gpu_only: bool,
}

impl ModelDescriptor {
    /// Model-specific params surfaced to the user on the Models screen.
    /// Empty list = user can't customise this model. Every entry must be a
    /// knob the engine actually honours — see the per-family wiring in
    /// `models::engine`. Language is intentionally absent everywhere: the
    /// existing per-model language dropdown already owns that setting.
    pub fn params(&self) -> Vec<ParamSpec> {
        use EngineFamily::*;
        match self.engine_family {
            WhisperCpp => vec![threads_param(), beam_size_param(), translate_param()],
            SherpaOnnx | NemoTransducer | NemoCTC => vec![threads_param()],
            ParakeetRust | Phonon2 | SenseVoice => vec![],
            Vosk => vec![],
            Nemotron => vec![threads_param(), ctx_param()],
            Qwen3Asr => vec![threads_param(), ctx_param()],
            Cohere => vec![threads_param(), ctx_param(), cohere_quant_param(), backend_param(), style_param()],
            ParakeetUnified | SenseVoiceGguf | WhisperGguf => {
                vec![threads_param(), ctx_param(), tcpp_quant_param(), backend_param()]
            }
            TranscribePsy2 => vec![threads_param(), psy_quant_param(), backend_param()],
            Whistle => vec![threads_param(), mode_param()],
            TinyAsr => vec![threads_param(), tinyasr_beam_param(), tinyasr_para_param()],
            Canary => vec![threads_param(), ctx_param(), translate_param()],
            Photon => vec![],
            // Canary-Qwen = NeMo SALM python worker (CUDA-only). No exposed
            // knob through the app pipeline.
            CanaryQwen => vec![],
            Lfm3Audio => vec![threads_param(), lfm3_ctx_param()],
            // Hosted APIs: no local weights / threads to tune. The only
            // user-supplied knob is the API key (entered on the Models tab
            // and persisted under this model's params).
            Groq => vec![api_key_param_for("https://console.groq.com — click 'API Keys' and create one."), word_timestamps_param()],
            OpenAi => vec![api_key_param_for("https://platform.openai.com/api-keys — create or copy a secret key."), word_timestamps_param()],
            Deepgram => vec![api_key_param_for("https://console.deepgram.com — create an API key under Settings > API Keys."), punctuate_param(), smart_format_param()],
        }
    }

    pub fn param_value(
        &self,
        model_params: &std::collections::HashMap<String, String>,
        key: &str,
    ) -> Option<String> {
        let scoped = format!("{}|{}", self.model_dir, key);
        model_params.get(&scoped).cloned().or_else(|| {
            self.params()
                .into_iter()
                .find(|p| p.key == key)
                .map(|p| p.default)
        })
    }

    /// True when the engine removes filler words itself (Cohere's native
    /// Clean style), making the extra local disfluency-cleanup model
    /// redundant — the dashboard disables it and the poll skips it for
    /// these models.
    pub fn native_cleanup(&self) -> bool {
        matches!(self.engine_family, EngineFamily::Cohere)
    }
}

fn threads_param() -> ParamSpec {
    ParamSpec {
        key: "threads".into(),
        label: "Threads".into(),
        kind: ParamKind::IntRange { lo: 1, hi: 16 },
        default: "4".into(),
        hint: "CPU threads the engine may use per utterance.".into(),
    }
}

fn ctx_param() -> ParamSpec {
    ParamSpec {
        key: "ctx".into(),
        label: "Context window".into(),
        kind: ParamKind::Choice(vec!["256".into(), "512".into(), "1024".into(), "2048".into(), "4096".into()]),
        default: "1024".into(),
        hint: "Max KV tokens — larger keeps more context, but uses more RAM.".into(),
    }
}

fn mode_param() -> ParamSpec {
    ParamSpec {
        key: "mode".into(),
        label: "Mode".into(),
        kind: ParamKind::Choice(vec!["clip".into(), "stream".into()]),
        default: "clip".into(),
        hint: "clip = decode the whole utterance at once; stream = feed the utterance to the engine chunk-by-chunk (decodes like a live pass).".into(),
    }
}

fn translate_param() -> ParamSpec {
    ParamSpec {
        key: "translate".into(),
        label: "Translate to English".into(),
        kind: ParamKind::Toggle,
        default: "false".into(),
        hint: "Emit English text even when the speaker used another supported language.".into(),
    }
}

/// Cohere Transcribe native transcript style (transcribe.cpp `--style`):
/// Clean removes filler words and repetitions inside the engine itself;
/// Verbatim keeps everything exactly as spoken. Default Clean — dictation
/// output is more useful without fillers, and it makes the extra local
/// cleanup model unnecessary for Cohere (see `native_cleanup`).
fn style_param() -> ParamSpec {
    ParamSpec {
        key: "style".into(),
        label: "Transcript style".into(),
        kind: ParamKind::Choice(vec!["clean".into(), "verbatim".into()]),
        default: "clean".into(),
        hint: "Clean = Cohere removes filler words and repetitions natively. Verbatim = exactly as spoken.".into(),
    }
}

/// Groq/OpenAI word-timestamp request toggle (verbose_json word timings,
/// used for synced recording playback highlight).
fn word_timestamps_param() -> ParamSpec {
    ParamSpec {
        key: "word_timestamps".into(),
        label: "Word timestamps".into(),
        kind: ParamKind::Toggle,
        default: "true".into(),
        hint: "Request per-word timestamps from the provider (drives the recording playback highlight).".into(),
    }
}

fn punctuate_param() -> ParamSpec {
    ParamSpec {
        key: "punctuate".into(),
        label: "Punctuation".into(),
        kind: ParamKind::Toggle,
        default: "true".into(),
        hint: "Deepgram adds punctuation and capitalization to the transcript.".into(),
    }
}

fn smart_format_param() -> ParamSpec {
    ParamSpec {
        key: "smart_format".into(),
        label: "Smart format".into(),
        kind: ParamKind::Toggle,
        default: "true".into(),
        hint: "Deepgram formatting extras (paragraphs, casing of names/places).".into(),
    }
}

/// transcribe.cpp GGUF weights (Cohere/Parakeet Unified/SenseVoice), int4..int8
/// only: Q4_K_M is the smallest and fastest (int4), Q8_0 the most accurate
/// (int8). GPU and CPU run the SAME file (the transcribe.cpp backend picks
/// the device), so the quant is the only per-model download choice.
pub const TCPP_QUANTS: [&str; 4] = ["Q4_K_M", "Q5_K_M", "Q6_K", "Q8_0"];
pub const COHERE_QUANTS: [&str; 4] = TCPP_QUANTS;

fn tcpp_quant_param() -> ParamSpec {
    ParamSpec {
        key: "quant".into(),
        label: "Weights (int4–int8)".into(),
        kind: ParamKind::Choice(TCPP_QUANTS.iter().map(|q| q.to_string()).collect()),
        default: "Q4_K_M".into(),
        hint: "Q4_K_M = int4 (smallest, fastest) … Q8_0 = int8 (most accurate). GPU and CPU both run the same file.".into(),
    }
}

fn cohere_quant_param() -> ParamSpec {
    tcpp_quant_param()
}

/// Validated quant choice — anything outside int4..int8 falls back to the
/// int4 default.
pub fn tcpp_quant(value: Option<String>) -> &'static str {
    match value.as_deref().map(str::trim) {
        Some(q) => TCPP_QUANTS.iter().copied().find(|c| *c == q).unwrap_or("Q4_K_M"),
        None => "Q4_K_M",
    }
}

pub fn cohere_quant(value: Option<String>) -> &'static str {
    tcpp_quant(value)
}

/// GGUF filename for a Cohere model dir: "cohere/cohere-transcribe-2.0-nano"
/// + "Q5_K_M" → "cohere-transcribe-2.0-nano-Q5_K_M.gguf".
pub fn cohere_gguf_name(model_dir: &str, quant: &str) -> String {
    let stem = model_dir.rsplit('/').next().unwrap_or(model_dir);
    format!("{stem}-{quant}.gguf")
}

/// GGUF filename for Parakeet Unified EN: model_dir
/// "parakeet/parakeet-unified-en-0.6b" + "Q5_K_M" →
/// "parakeet-unified-en-0.6b-Q5_K_M.gguf" (Handy's published naming).
pub fn parakeet_unified_gguf_name(model_dir: &str, quant: &str) -> String {
    let stem = model_dir.rsplit('/').next().unwrap_or(model_dir);
    format!("{stem}-{quant}.gguf")
}

/// GGUF filename for SenseVoice-Small: Handy's repo publishes the fixed stem
/// "SenseVoiceSmall" regardless of our model dir.
pub fn sensevoice_gguf_name(_model_dir: &str, quant: &str) -> String {
    format!("SenseVoiceSmall-{quant}.gguf")
}

/// GGUF filename for Whisper-Small: model_dir "whisper/whisper-small" +
/// "Q5_K_M" → "whisper-small-Q5_K_M.gguf" (Handy's published naming).
pub fn whisper_gguf_name(model_dir: &str, quant: &str) -> String {
    let stem = model_dir.rsplit('/').next().unwrap_or(model_dir);
    format!("{stem}-{quant}.gguf")
}

/// QVAC TranscribePsy2 weights: Q4_0/Q5_0 are imatrix builds, Q8_0 plain —
/// QVAC's published filenames (lowercase stem, e.g.
/// "transcribepsy2-0.6b-q4_0-imat.gguf", "transcribepsy2-250m-eu-sub-q8_0.gguf").
pub const PSY_QUANTS: [&str; 3] = ["Q4_0", "Q5_0", "Q8_0"];

fn psy_quant_param() -> ParamSpec {
    ParamSpec {
        key: "quant".into(),
        label: "Weights (int4–int8)".into(),
        kind: ParamKind::Choice(PSY_QUANTS.iter().map(|q| q.to_string()).collect()),
        default: "Q4_0".into(),
        hint: "Q4_0 = int4 (smallest, fastest) … Q8_0 = int8 (most accurate). GPU and CPU both run the same file.".into(),
    }
}

/// Validated TranscribePsy2 quant — anything else falls back to Q4_0.
pub fn psy_quant(value: Option<String>) -> &'static str {
    match value.as_deref().map(str::trim) {
        Some(q) => PSY_QUANTS.iter().copied().find(|c| *c == q).unwrap_or("Q4_0"),
        None => "Q4_0",
    }
}

pub fn transcribepsy2_gguf_name(model_dir: &str, quant: &str) -> String {
    let stem = model_dir.rsplit('/').next().unwrap_or(model_dir);
    match quant {
        "Q5_0" => format!("{stem}-q5_0-imat.gguf"),
        "Q8_0" => format!("{stem}-q8_0.gguf"),
        _ => format!("{stem}-q4_0-imat.gguf"),
    }
}

/// Runtime for engines that can run on more than the CPU. The transcribe.cpp
/// backend picks the device itself ("Auto": Vulkan GPU when the shipped
/// build has the backend and a device exists, else CPU); explicit choices
/// are passed as `--backend` and route to the one-shot CLI (the Handy
/// launcher ignores argv), while Auto keeps the fast persistent worker.
fn backend_param() -> ParamSpec {
    ParamSpec {
        key: "backend".into(),
        label: "Runtime".into(),
        kind: ParamKind::Choice(vec!["Auto".into(), "CPU".into(), "Vulkan".into()]),
        default: "Auto".into(),
        hint: "Auto = GPU (Vulkan) when available, else CPU. CPU forces processor-only. Vulkan needs a GPU build of the engine.".into(),
    }
}

/// Telegram TinyASR full-context decoding beam width (1 = greedy/fastest,
/// 4 = upstream default, 8 = accuracy-focused).
fn tinyasr_beam_param() -> ParamSpec {
    ParamSpec {
        key: "beam".into(),
        label: "Beam width".into(),
        kind: ParamKind::Choice(vec!["1".into(), "2".into(), "4".into(), "8".into()]),
        default: "4".into(),
        hint: "Full-context decoding beam — 1 is fastest, 4 is the balanced Telegram default, 8 is slowest/most accurate.".into(),
    }
}

/// Optional tinypar paragraph/line-break model bundled with Telegram TinyASR.
fn tinyasr_para_param() -> ParamSpec {
    ParamSpec {
        key: "para".into(),
        label: "Paragraph formatting".into(),
        kind: ParamKind::Toggle,
        default: "true".into(),
        hint: "Use tinypar to restore natural sentence breaks and paragraphs in long dictations.".into(),
    }
}

fn beam_size_param() -> ParamSpec {
    ParamSpec {
        key: "beam_size".into(),
        label: "Beam size".into(),
        kind: ParamKind::IntRange { lo: 1, hi: 8 },
        default: "5".into(),
        hint: "Decoding candidates kept per step — higher = slower but more accurate.".into(),
    }
}

fn lfm3_ctx_param() -> ParamSpec {
    ParamSpec {
        key: "ctx".into(),
        label: "Context window".into(),
        kind: ParamKind::Choice(vec!["512".into(), "1024".into(), "2048".into(), "4096".into(), "8192".into(), "16384".into(), "32768".into()]),
        default: "4096".into(),
        hint: "KV cache in tokens — keep this small; dictations are only seconds long.".into(),
    }
}

fn api_key_param_for(hint: &str) -> ParamSpec {
    ParamSpec {
        key: "api_key".into(),
        label: "API key".into(),
        kind: ParamKind::Text,
        default: "".into(),
        hint: format!("Paste your key ({hint}) Stored locally in settings; audio leaves the device for transcription."),
    }
}

fn default_accuracy() -> u8 {
    70
}
fn default_speed() -> u8 {
    70
}

/// One user-tweakable parameter. Per-family params are returned by
/// [`ModelDescriptor::params`]. Values are persisted per model in
/// `settings.model_params` as strings (typed decode on use).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParamSpec {
    /// Stable key, lowercase snake_case ("threads", "mode", …).
    pub key: String,
    /// UI label ("Threads", "Mode").
    pub label: String,
    pub kind: ParamKind,
    /// Persisted default when no user value exists.
    pub default: String,
    /// One-line tooltip (wired into the UI).
    pub hint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ParamKind {
    /// Integer in [lo, hi].
    IntRange { lo: i32, hi: i32 },
    /// Boolean — UI shows a checkbox/toggle.
    Toggle,
    /// Pick exactly one entry; entries appear in this order.
    Choice(Vec<String>),
    /// Free text (secret/credential). The dashboard renders a LineEdit.
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EngineFamily {
    WhisperCpp,
    SherpaOnnx,
    NemoTransducer,
    NemoCTC,
    ParakeetRust,
    /// Fermion Research Phonon-2 0.6B (weights CC-BY-4.0; NVIDIA Parakeet
    /// TDT 0.6B v3 lineage). English-only, CPU — runs on the same ONNX
    /// transducer runtime (parakeet_engine/transcribe-rs) as ParakeetRust,
    /// fed by the community ONNX export (pinned revision) in the onnx-asr
    /// nemo-conformer-tdt layout.
    Phonon2,
    /// FunAudioLLM SenseVoice Small (INT8 CTC; zh/en/ja/ko/yue with auto
    /// language detect). Rides the same persistent `parakeet_engine` worker
    /// as Parakeet/Phonon (the load request's `engine` field picks the
    /// transcribe-rs loader) — OS-identical files: Windows/Linux today,
    /// Android when the worker ports.
    SenseVoice,
    Vosk,
    Nemotron,
    /// Alibaba Qwen3-ASR 0.6B via the same Handy transcribe.cpp worker as
    /// Nemotron (GGUF, offline). 30 languages with in-model auto language
    /// detect; this port accepts NULL (auto) only — explicit hints are
    /// rejected upstream, so the UI offers "Auto" alone.
    Qwen3Asr,
    /// Cohere Transcribe 2.0 (2B) and 2.0 Nano (450M) via the same Handy
    /// transcribe.cpp worker (GGUF, offline): 14 languages, in-model auto
    /// language detect, word timestamps. One weights file per model; the
    /// per-model "quant" param picks int4 (Q4_K_M) .. int8 (Q8_0). The
    /// transcribe.cpp backend runs the SAME file on GPU (Vulkan) or CPU.
    Cohere,
    /// NVIDIA Parakeet Unified EN 0.6B (618M, English) via the transcribe.cpp
    /// GGUF worker: one weights file, "quant" picks int4..int8, GPU (Vulkan)
    /// and CPU run the same file. Distinct from the ONNX ParakeetRust card.
    ParakeetUnified,
    /// FunAudioLLM SenseVoice-Small (234M, zh/en/ja/ko/yue) via the
    /// transcribe.cpp GGUF worker. Distinct from the ONNX `SenseVoice` card:
    /// this one runs the GGUF on GPU (Vulkan) or CPU via transcribe.cpp.
    SenseVoiceGguf,
    /// OpenAI Whisper Small (242M, 99 languages) via the transcribe.cpp GGUF
    /// worker (Handy port). Same quant/runtime story as the other GGUF cards;
    /// distinct from the whisper.cpp GGML cards (WhisperCpp family).
    WhisperGguf,
    /// QVAC TranscribePsy2 (Tether QVAC; 0.6B 25-language + 250M EU-sub):
    /// Parakeet-TDT fine-tunes whose GGUFs use QVAC's own parakeet dialect
    /// (`parakeet-ctc` arch — NOT loadable by Handy's transcribe.cpp), so
    /// they run on the one-shot QVAC `parakeet` engine CLI instead. One
    /// weights file per model; "quant" picks Q4_0..Q8_0, Runtime picks
    /// Auto/CPU/Vulkan on that engine.
    TranscribePsy2,
    /// Cactus Whistle (Apache-2.0): a single 16.9 MB `.cact` container run by
    /// the Cactus engine CLI. Offline, CPU-only, 7 languages with language
    /// detection. One-shot process per utterance (no idle RAM to release).
    Whistle,
    /// Telegram's TinyASR (dkaraush/tinyasr, Apache-2.0): compact quantized
    /// INT4 Zipformer2 transducer with built-in Silero VAD, tinylid language
    /// ID, tinypar paragraphing, punctuation and word timestamps. One
    /// language pack (~30–38 MB) per card, ~120 MB RAM, CPU-only, one-shot
    /// `quickstt-tinyasr` process per utterance.
    TinyAsr,
    /// Handy transcribe.cpp GGUF worker (same JSON protocol as Nemotron):
    /// Canary 180M Flash. CPU Q5_K_M per spec; GPU F16/Q8 via same worker.
    Canary,
    /// Moondream Photon (parakeet-redux / parakeet-ultra) via the persistent
    /// `tools/photon/photon_worker.py` helper: same JSON load/transcribe
    /// protocol as parakeet_engine. Needs Python + `pip install moondream`.
    Photon,
    /// NVIDIA Canary-Qwen 2.5B (NeMo SALM) via the persistent
    /// `tools/canary/canary_worker.py` helper: same JSON load/transcribe
    /// protocol as Photon. Needs an NVIDIA discrete GPU (8GB+ VRAM),
    /// Python 3.10+ with CUDA torch, and `pip install "nemo_toolkit[asr]"`.
    /// Weights (~5GB) auto-fetch from HuggingFace into the shared HF cache
    /// on first GPU load — never bundled, never fetched by our downloader.
    CanaryQwen,
    /// Liquid AI LFM3-Audio-2B via the llama.cpp `llama-cli` one-shot path.
    /// An any-to-any audio speech LLM (18 languages, in-model handling of
    /// the "Perform ASR in <language>." system prompt); GGUF on CPU.
    /// One-shot process per utterance — no persistent worker, so idle RAM
    /// is zero; the cost is a model load per turn (like whisper.cpp).
    Lfm3Audio,
    /// Groq-hosted Whisper Large v3 Turbo. No local weights or runtime: the
    /// WAV is POSTed to Groq's OpenAI-compatible transcriptions endpoint with
    /// the user's API key. Offline engines stay fully offline; this one is
    /// explicitly opt-in by selecting the card and entering a key.
    Groq,
    /// OpenAI-hosted Whisper Large v3 Turbo (API). Same contract as Groq:
    /// no local weights, key-required, opt-in by selection.
    OpenAi,
    /// Deepgram-hosted Nova models (API). Same contract as Groq: no local
    /// weights, key-required, opt-in by selection. The API model id is the
    /// last path component of `model_dir` (e.g. "deepgram/nova-3" → "nova-3").
    Deepgram,
}

impl EngineFamily {
    /// True when this family is a hosted API (no local weights).
    pub fn is_api(&self) -> bool {
        matches!(
            self,
            EngineFamily::Groq | EngineFamily::OpenAi | EngineFamily::Deepgram
        )
    }
    /// Provider group name for the dashboard's provider dropdown. `provider`
    /// filters are compared case-sensitively against this exact string.
    pub fn provider(&self) -> &'static str {
        match self {
            EngineFamily::Groq => "Groq",
            EngineFamily::OpenAi => "OpenAI",
            EngineFamily::Deepgram => "DeepGram",
            _ => "Local",
        }
    }
}

impl EngineFamily {
    pub fn display_name(&self) -> &'static str {
        match self {
            EngineFamily::WhisperCpp => "whisper.cpp",
            EngineFamily::SherpaOnnx => "sherpa-onnx",
            EngineFamily::NemoTransducer => "nemo-transducer",
            EngineFamily::NemoCTC => "nemo-ctc",
            EngineFamily::ParakeetRust => "parakeet-rust",
            EngineFamily::Phonon2 => "phonon2",
            EngineFamily::SenseVoice => "sensevoice",
            EngineFamily::Vosk => "vosk",
            EngineFamily::Nemotron => "nemotron",
            EngineFamily::Qwen3Asr => "qwen3-asr",
            EngineFamily::Cohere => "cohere-transcribe",
            EngineFamily::ParakeetUnified => "parakeet-unified-en",
            EngineFamily::SenseVoiceGguf => "sensevoice-gguf",
            EngineFamily::WhisperGguf => "whisper-gguf",
            EngineFamily::TranscribePsy2 => "transcribepsy2",
            EngineFamily::Whistle => "cactus-whistle",
            EngineFamily::TinyAsr => "telegram-tinyasr",
            EngineFamily::Canary => "canary",
            EngineFamily::Photon => "photon",
            EngineFamily::CanaryQwen => "canary-qwen",
            EngineFamily::Lfm3Audio => "lfm3-audio",
            EngineFamily::Groq => "groq-api",
            EngineFamily::OpenAi => "openai-api",
            EngineFamily::Deepgram => "deepgram-api",
        }
    }
}

impl std::fmt::Display for EngineFamily {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.display_name())
    }
}

/// Telegram TinyASR language-pack card. The pack id is the `.tzf.gz` filename
/// stem on HuggingFace (`TelegramMessenger/TinyASR`); one pack is loaded per
/// turn, with tinylid choosing the spoken language among that pack's languages.
fn tinyasr_card(label: &str, pack: &str, size_mb: u32, accuracy: u8, speed: u8, blurb: &str) -> ModelDescriptor {
    ModelDescriptor {
        name: format!("Telegram TinyASR — {label} (INT4)"),
        engine_family: EngineFamily::TinyAsr,
        model_dir: format!("tinyasr/{pack}"),
        size_mb,
        widget_selectable: true,
        accuracy,
        speed,
        blurb: format!("Telegram's on-device Zipformer2 ASR • {blurb}"),
        gpu_only: false,
    }
}

pub fn all_descriptors() -> Vec<ModelDescriptor> {
    vec![
        ModelDescriptor {
            name: "Whisper Tiny EN Q5_1 (GGML)".into(),
            engine_family: EngineFamily::WhisperCpp,
            model_dir: "whisper_cpp/tiny_en_q5".into(),
            size_mb: 32,
            widget_selectable: true,
            accuracy: 68,
            speed: 95,
            blurb: "Tiny and instant, runs well on any hardware".into(),
            gpu_only: false,
        },
        ModelDescriptor {
            name: "Moonshine Medium Streaming (245M)".into(),
            engine_family: EngineFamily::SherpaOnnx,
            model_dir: "moonshine_v2/base_en".into(),
            size_mb: 245,
            widget_selectable: true,
            accuracy: 78,
            speed: 85,
            blurb: "Fast and accurate streaming English".into(),
            gpu_only: false,
        },
        ModelDescriptor {
            name: "NVIDIA Parakeet TDT 0.6B v3 INT8 (ONNX/Rust)".into(),
            engine_family: EngineFamily::ParakeetRust,
            model_dir: "nemo/tdt_0_6b_v3_int8".into(),
            size_mb: 640,
            widget_selectable: true,
            accuracy: 90,
            speed: 75,
            blurb: "Fast, accurate live English transcription".into(),
            gpu_only: false,
        },
        // Phonon-2 — Fermion Research (weights CC-BY-4.0; attribution chain:
        // NVIDIA Parakeet TDT 0.6B v3 → Fermion Research Phonon-2 → community
        // ONNX conversion by Tiyuvta). 0.6B, 5.21% WER on seven public test
        // sets; the ONNX int8 export runs on the SAME parakeet_engine
        // runtime as the Parakeet card above (Windows/Linux CPU, identical
        // files on every OS). NOT downloaded by default — user-initiated.
        ModelDescriptor {
            name: "Phonon-2 0.6B INT8 (ONNX/Rust)".into(),
            engine_family: EngineFamily::Phonon2,
            model_dir: "phonon2/phonon-2-0.6b-int8".into(),
            size_mb: 688,
            widget_selectable: true,
            accuracy: 92,
            speed: 74,
            blurb: "Fermion Research Phonon-2 — 5.21% WER, CC-BY-4.0".into(),
            gpu_only: false,
        },
        // SenseVoice Small — FunAudioLLM/Xiaomi via the sherpa-onnx int8 ONNX
        // export (Apache-2.0 chain via FunASR). 5 languages with in-model
        // auto language detect; a single CTC forward pass makes it the fastest
        // multilingual option here. NOT downloaded by default — user-initiated.
        ModelDescriptor {
            name: "SenseVoice Small Multilingual INT8 (ONNX/Rust)".into(),
            engine_family: EngineFamily::SenseVoice,
            model_dir: "sensevoice/small_multilingual".into(),
            size_mb: 229,
            widget_selectable: true,
            accuracy: 84,
            speed: 90,
            blurb: "5-language CTC (zh/en/ja/ko/yue) with auto language detect".into(),
            gpu_only: false,
        },
        // Qwen3-ASR 0.6B — Alibaba (Apache-2.0), transcribe.cpp GGUF port by
        // Handy. Offline multilingual (30 languages) with in-model language
        // detection. Q4_K_M (562 MiB) is the CPU default; the port accepts
        // auto-detect only, so the UI language list is just "Auto".
        ModelDescriptor {
            name: "Qwen3-ASR 0.6B Q4_K_M (GGUF)".into(),
            engine_family: EngineFamily::Qwen3Asr,
            model_dir: "qwen3_asr/qwen3-0.6b-q4km".into(),
            size_mb: 562,
            widget_selectable: true,
            accuracy: 94,
            speed: 80,
            blurb: "30-language offline ASR with auto language detect (Qwen3-ASR)".into(),
            gpu_only: false,
        },
        // Cohere Transcribe 2.0 Nano 450M — CohereLabs (Apache-2.0), GGUF port
        // by Handy for transcribe.cpp. 14 languages with in-model language
        // detection, word timestamps, verbatim/clean styles. One weights file:
        // the "quant" param picks int4 (Q4_K_M) .. int8 (Q8_0); GPU (Vulkan)
        // and CPU run the same file.
        ModelDescriptor {
            name: "Cohere Transcribe 2.0 Nano 450M (GGUF)".into(),
            engine_family: EngineFamily::Cohere,
            model_dir: "cohere/cohere-transcribe-2.0-nano".into(),
            size_mb: 335,
            widget_selectable: true,
            accuracy: 93,
            speed: 92,
            blurb: "450M • 14 languages • int4–int8 weights, GPU or CPU".into(),
            gpu_only: false,
        },
        // Cohere Transcribe 2.0 2B — the most accurate open model on the Open
        // ASR Leaderboard at release. Same runtime and file layout; 1.4 GB at
        // the int4 default up to 2.3 GB at int8.
        ModelDescriptor {
            name: "Cohere Transcribe 2.0 2B (GGUF)".into(),
            engine_family: EngineFamily::Cohere,
            model_dir: "cohere/cohere-transcribe-2.0".into(),
            size_mb: 1405,
            widget_selectable: true,
            accuracy: 97,
            speed: 70,
            blurb: "2B • 14 languages • flagship accuracy, GPU or CPU".into(),
            gpu_only: false,
        },
        // NVIDIA Parakeet Unified EN 0.6B — GGUF port by Handy for
        // transcribe.cpp (NVIDIA Open Model License). English-only unified
        // (streaming-capable) Parakeet; one weights file, quant int4..int8,
        // GPU (Vulkan) and CPU run the same file.
        ModelDescriptor {
            name: "Parakeet Unified EN 0.6B (GGUF)".into(),
            engine_family: EngineFamily::ParakeetUnified,
            model_dir: "parakeet/parakeet-unified-en-0.6b".into(),
            size_mb: 455,
            widget_selectable: true,
            accuracy: 96,
            speed: 92,
            blurb: "618M • English • int4–int8 weights, GPU or CPU".into(),
            gpu_only: false,
        },
        // FunAudioLLM SenseVoice-Small — GGUF port by Handy for transcribe.cpp
        // (FunASR model license). 234M multilingual CTC; same quant/runtime
        // story as Parakeet Unified above.
        ModelDescriptor {
            name: "SenseVoice-Small (GGUF)".into(),
            engine_family: EngineFamily::SenseVoiceGguf,
            model_dir: "sensevoice/sensevoice-small".into(),
            size_mb: 139,
            widget_selectable: true,
            accuracy: 90,
            speed: 97,
            blurb: "234M • ZH/EN/JA/KO/Yue • int4–int8 weights, GPU or CPU".into(),
            gpu_only: false,
        },
        // OpenAI Whisper Small — GGUF port by Handy for transcribe.cpp (MIT).
        // 242M multilingual; same quant/runtime story as the cards above.
        ModelDescriptor {
            name: "Whisper Small (GGUF)".into(),
            engine_family: EngineFamily::WhisperGguf,
            model_dir: "whisper/whisper-small".into(),
            size_mb: 164,
            widget_selectable: true,
            accuracy: 88,
            speed: 95,
            blurb: "242M • 99 languages • int4–int8 weights, GPU or CPU".into(),
            gpu_only: false,
        },
        // QVAC TranscribePsy2 (Tether QVAC Psy; Apache-2.0, NVIDIA Parakeet
        // TDT lineage CC-BY-4.0). 0.6B multilingual (25 EU languages, beats
        // its Parakeet-TDT-v3 base) + 250M EU-sub distilled (8 languages).
        // QVAC-dialect GGUFs -> QVAC parakeet engine (tools/qvac_parakeet);
        // "quant" picks Q4_0..Q8_0, Runtime Auto/CPU/Vulkan on that engine.
        ModelDescriptor {
            name: "TranscribePsy2 0.6B (GGUF)".into(),
            engine_family: EngineFamily::TranscribePsy2,
            model_dir: "transcribepsy2/transcribepsy2-0.6b".into(),
            size_mb: 431,
            widget_selectable: true,
            accuracy: 92,
            speed: 88,
            blurb: "627M • 25 languages • int4–int8 weights, GPU or CPU".into(),
            gpu_only: false,
        },
        ModelDescriptor {
            name: "TranscribePsy2 250M EU (GGUF)".into(),
            engine_family: EngineFamily::TranscribePsy2,
            model_dir: "transcribepsy2/transcribepsy2-250m-eu-sub".into(),
            size_mb: 188,
            widget_selectable: true,
            accuracy: 88,
            speed: 96,
            blurb: "254M • 8 EU languages • int4–int8 weights, GPU or CPU".into(),
            gpu_only: false,
        },
        // Cactus Whistle — Cactus Compute (Apache-2.0). A single 16.9 MB
        // `.cact` container on the Cactus `needle` CPU engine; 7 languages
        // (en/de/fr/es/it/nl/pl) with detection. One-shot CLI per utterance,
        // so it never holds RAM while idle.
        ModelDescriptor {
            name: "Cactus Whistle 16M (CACT)".into(),
            engine_family: EngineFamily::Whistle,
            model_dir: "whistle/whistle-16m".into(),
            size_mb: 16,
            widget_selectable: true,
            accuracy: 82,
            speed: 88,
            blurb: "16.9 MB multilingual ASR — 7 languages, auto detect, CPU".into(),
            gpu_only: false,
        },
        // Telegram TinyASR (Apache-2.0) language packs. Each is ~30–38 MB
        // quantized INT4, CPU-only, ~120 MB RAM, with built-in Silero VAD,
        // tinylid spoken-language ID, punctuation and tinypar paragraphing.
        // The runtime binary ships with the app; only the pack + shared
        // VAD/LID/paragraph files download on demand.
        tinyasr_card("EN / RU / UK", "en-ru-uk", 32, 92, 97, "English, Russian, Ukrainian • ~32 MB, ~120 MB RAM, CPU"),
        tinyasr_card("EN / ES / IT / PT", "en-es-it-pt", 31, 93, 97, "English, Spanish, Italian, Portuguese • ~31 MB, CPU"),
        tinyasr_card("FR / DE", "fr-de", 31, 92, 97, "French, German (+ English) • ~31 MB, CPU"),
        tinyasr_card("HI / MR / UR", "hi-mr-ur", 30, 90, 97, "Hindi, Marathi, Urdu (+ English) • ~30 MB, CPU"),
        tinyasr_card("AR", "ar", 30, 94, 97, "Arabic • ~30 MB, CPU"),
        tinyasr_card("ZH", "zh", 36, 92, 96, "Chinese Simplified + Traditional • ~36 MB, CPU"),
        tinyasr_card("JA", "ja", 37, 93, 96, "Japanese • ~37 MB, CPU"),
        tinyasr_card("TA / TE / KN / ML", "ta-te-kn-ml", 37, 89, 96, "Tamil, Telugu, Kannada, Malayalam • ~37 MB, CPU"),
        tinyasr_card("BN", "bn", 34, 90, 97, "Bengali • ~34 MB, CPU"),
        tinyasr_card("TR / AZ", "tr-az", 30, 93, 97, "Turkish, Azerbaijani • ~30 MB, CPU"),
        ModelDescriptor {
            name: "Nemotron 3.5 ASR Streaming 0.6B Q4_K_M (GGUF)".into(),
            engine_family: EngineFamily::Nemotron,
            model_dir: "nemotron/nemotron-3.5-asr-streaming-0.6b".into(),
            size_mb: 473,
            widget_selectable: true,
            accuracy: 88,
            speed: 70,
            blurb: "Live multilingual transcription across 28 languages".into(),
            gpu_only: false,
        },
        // Liquid AI LFM3-Audio-2B (LFM Open License v1.0) — Liquid's any-to-any
        // audio speech LLM run via llama.cpp's `llama cli` (b11960 / v0.8.0+).
        // 18 languages via the "Perform ASR in <language>." system prompt;
        // plain "Perform ASR." lets the model detect the language. GGUF +
        // mmproj (audio encoder) both download with the model. ONE-SHOT
        // process per utterance (the CLI runs an in-process llama-server) —
        // no idle RAM, but a model load per turn like whisper-cli.
        ModelDescriptor {
            name: "LFM3-Audio 2B Q4_0 (GGUF)".into(),
            engine_family: EngineFamily::Lfm3Audio,
            model_dir: "lfm3_audio/lfm3_audio_2b_q4_0".into(),
            size_mb: 1155,
            widget_selectable: true,
            accuracy: 85,
            speed: 60,
            blurb: "LFM3-Audio-2B Q4_0 — 18-language speech LLM ASR, one-shot".into(),
            gpu_only: false,
        },
        ModelDescriptor {
            name: "LFM3-Audio 2B Q4_K_M (GGUF)".into(),
            engine_family: EngineFamily::Lfm3Audio,
            model_dir: "lfm3_audio/lfm3_audio_2b_q4_k_m".into(),
            size_mb: 1213,
            widget_selectable: true,
            accuracy: 88,
            speed: 55,
            blurb: "LFM3-Audio-2B Q4_K_M — recommended 4-bit, 18 languages".into(),
            gpu_only: false,
        },
        ModelDescriptor {
            name: "Vosk Small EN (50M)".into(),
            engine_family: EngineFamily::Vosk,
            model_dir: "vosk-model-small-en-us-0.15".into(),
            size_mb: 50,
            widget_selectable: true,
            accuracy: 60,
            speed: 98,
            blurb: "Ultra-light offline English, tiny footprint".into(),
            gpu_only: false,
        },
        // CPU-only per spec (handy_discrete_gpu_asr_integration.md):
        // Canary 180M Flash Q5_K_M, 151MB, EN/DE/FR/ES + translation.
        // NOT downloaded by default — user-initiated only.
        ModelDescriptor {
            name: "Canary 180M Flash Q5_K_M (GGUF)".into(),
            engine_family: EngineFamily::Canary,
            model_dir: "canary/canary-180m-flash".into(),
            size_mb: 151,
            widget_selectable: true,
            accuracy: 72,
            speed: 92,
            blurb: "Tiny and instant, runs well on any hardware".into(),
            gpu_only: false,
        },
        // Moondream Parakeet Ultra 0.6B (full precision, 1.26GB) via the
        // Photon Python runtime: best accuracy in the app on CPU, but slow
        // turns (~0.5x audio duration — a 10s utterance takes ~20s on this
        // chip) and a minutes-long first load per session (persistent
        // worker amortizes it). NOT downloaded by default — user-initiated
        // only. Needs Python 3.10+ with `pip install "moondream>=2.4"`.
        ModelDescriptor {
            name: "Parakeet Ultra 0.6B (Photon, 1.3GB)".into(),
            engine_family: EngineFamily::Photon,
            model_dir: "parakeet_ultra".into(),
            size_mb: 1290,
            widget_selectable: true,
            accuracy: 93,
            speed: 45,
            blurb: "Best accuracy, slow CPU turns + slow first load".into(),
            gpu_only: false,
        },
        // GPU-only per request: Whisper Large v3 Turbo Q8_0. Shown only when
        // a discrete GPU is present; recommended only when VRAM > 3GB.
        // Same whisper.cpp runtime as Tiny (best overall for Whisper, no other
        // runtime). NOT downloaded by default.
        ModelDescriptor {
            name: "Whisper Large v3 Turbo Q8_0 (GGML)".into(),
            engine_family: EngineFamily::WhisperCpp,
            model_dir: "whisper_cpp/large_v3_turbo_q8".into(),
            size_mb: 800,
            widget_selectable: true,
            accuracy: 96,
            speed: 35,
            blurb: "Highest accuracy, broadest language coverage".into(),
            gpu_only: true,
        },
        // GPU-only per request: NVIDIA Canary-Qwen 2.5B (NeMo SALM, CC-BY-4.0)
        // — SOTA English ASR at 418 RTFx on data-center GPUs. Shown only when
        // a discrete NVIDIA GPU is present. Needs Python 3.10+ with CUDA
        // torch + `pip install "nemo_toolkit[asr]"` (8GB+ VRAM recommended:
        // 2.5B BF16 weights alone are ~5GB). Weights auto-fetch from
        // HuggingFace on first load — our downloader never fetches them, and
        // NOTHING is downloaded by integrating this card.
        ModelDescriptor {
            name: "NVIDIA Canary-Qwen 2.5B (NeMo, GPU)".into(),
            engine_family: EngineFamily::CanaryQwen,
            model_dir: "canary_qwen/canary-qwen-2.5b".into(),
            size_mb: 5000,
            widget_selectable: true,
            accuracy: 95,
            speed: 70,
            blurb: "SOTA English ASR. Needs NVIDIA GPU + NeMo (see card); weights auto-fetch on first run".into(),
            gpu_only: true,
        },
        // Groq hosted Whisper Large v3 Turbo — the ONLY cloud model. No local
        // weights (size_mb = 0), nothing to download: the card is selectable
        // as soon as the user pastes a Groq API key in its Model parameters.
        // Accuracy/speed mirror the local Large v3 Turbo but reflect the
        // hosted runtime rather than a local GPU.
        ModelDescriptor {
            name: "Groq Whisper Large v3 Turbo (API)".into(),
            engine_family: EngineFamily::Groq,
            model_dir: "groq/whisper-large-v3-turbo".into(),
            size_mb: 0,
            widget_selectable: true,
            accuracy: 96,
            speed: 92,
            blurb: "Hosted Whisper Large v3 Turbo on Groq — no download, no local compute; needs a Groq API key (audio leaves the device)".into(),
            gpu_only: false,
        },
        // OpenAI's two hosted STT models. No local weights; both need an
        // OpenAI API key. gpt-4o-transcribe is comparable accuracy to
        // whisper-large-v3-turbo and faster; the 25 MB API file cap is
        // fine for dictation-length turns.
        ModelDescriptor {
            name: "OpenAI Whisper Large v3 Turbo (API)".into(),
            engine_family: EngineFamily::OpenAi,
            model_dir: "openai/whisper-large-v3-turbo".into(),
            size_mb: 0,
            widget_selectable: true,
            accuracy: 96,
            speed: 90,
            blurb: "Hosted Whisper Large v3 Turbo on OpenAI — no download, no local compute; needs an OpenAI API key (audio leaves the device)".into(),
            gpu_only: false,
        },
        ModelDescriptor {
            name: "OpenAI GPT-4o Transcribe (API)".into(),
            engine_family: EngineFamily::OpenAi,
            model_dir: "openai/gpt-4o-transcribe".into(),
            size_mb: 0,
            widget_selectable: true,
            accuracy: 97,
            speed: 92,
            blurb: "OpenAI GPT-4o Transcribe — fastest hosted STT, top-tier accuracy; needs an OpenAI API key (audio leaves the device)".into(),
            gpu_only: false,
        },
        // Deepgram's five flagship Nova models, all hosted. Model ids are the
        // last path component of model_dir (nova-3, nova-2, ...).
        ModelDescriptor {
            name: "DeepGram Nova-3 (API)".into(),
            engine_family: EngineFamily::Deepgram,
            model_dir: "deepgram/nova-3".into(),
            size_mb: 0,
            widget_selectable: true,
            accuracy: 97,
            speed: 92,
            blurb: "Deepgram Nova-3 — flagship accuracy, multilingual; needs an API key (audio leaves the device)".into(),
            gpu_only: false,
        },
        ModelDescriptor {
            name: "DeepGram Nova-3 Medical (API)".into(),
            engine_family: EngineFamily::Deepgram,
            model_dir: "deepgram/nova-3-medical".into(),
            size_mb: 0,
            widget_selectable: true,
            accuracy: 96,
            speed: 90,
            blurb: "Deepgram Nova-3 Medical — tuned for medical dictation; needs an API key (audio leaves the device)".into(),
            gpu_only: false,
        },
        ModelDescriptor {
            name: "DeepGram Nova-3 Conversational (API)".into(),
            engine_family: EngineFamily::Deepgram,
            model_dir: "deepgram/nova-3-conversational-ai".into(),
            size_mb: 0,
            widget_selectable: true,
            accuracy: 95,
            speed: 91,
            blurb: "Deepgram Nova-3 Conversational AI — best for chatty/projected voices; needs an API key (audio leaves the device)".into(),
            gpu_only: false,
        },
        ModelDescriptor {
            name: "DeepGram Nova-2 (API)".into(),
            engine_family: EngineFamily::Deepgram,
            model_dir: "deepgram/nova-2".into(),
            size_mb: 0,
            widget_selectable: true,
            accuracy: 94,
            speed: 90,
            blurb: "Deepgram Nova-2 — proven workhorse, wide language coverage; needs an API key (audio leaves the device)".into(),
            gpu_only: false,
        },
        ModelDescriptor {
            name: "DeepGram Nova-2 Medical (API)".into(),
            engine_family: EngineFamily::Deepgram,
            model_dir: "deepgram/nova-2-medical".into(),
            size_mb: 0,
            widget_selectable: true,
            accuracy: 94,
            speed: 88,
            blurb: "Deepgram Nova-2 Medical — clinical vocabulary; needs an API key (audio leaves the device)".into(),
            gpu_only: false,
        },
    ]
}

pub fn is_streaming_model(name: &str) -> bool {
    let n = name.to_lowercase();
    // Canary-Qwen is per-utterance (paste after the window) even though its
    // name contains "canary" like the streaming Canary-180M GGUF worker.
    if n.contains("canary-qwen") || n.contains("canary_qwen") {
        return false;
    }
    n.contains("streaming") || n.contains("nemotron") || n.contains("moonshine") || n.contains("parakeet") || n.contains("canary")
}

pub fn models_root() -> PathBuf {    // Windows: %APPDATA%\QuickSTT\models ; Linux: ~/.local/share/QuickSTT/models (XDG)
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return PathBuf::from(appdata).join("QuickSTT").join("models");
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(data_dir) = dirs::data_dir() {
            let p = data_dir.join("QuickSTT").join("models");
            // Prefer XDG if it already exists or as default
            if p.exists() || std::env::var_os("XDG_DATA_HOME").is_some() {
                return p;
            }
            // Fallback: also check XDG even if not exists
            return p;
        }
    }
    // Fallback: exe-relative data/models (portable install)
    let exe = std::env::current_exe().unwrap_or_default();
    exe.parent()
        .unwrap_or(Path::new("."))
        .join("data")
        .join("models")
}

/// Shared runtime assets (Silero VAD, tinylid, tinypar) for Telegram TinyASR.
pub fn tinyasr_runtime_dir() -> PathBuf {
    models_root().join("runtimes/tinyasr")
}

/// Language-pack stem from a TinyASR `model_dir` (`tinyasr/en-ru-uk` → `en-ru-uk`).
pub fn tinyasr_pack(desc: &ModelDescriptor) -> Option<&str> {
    if !matches!(desc.engine_family, EngineFamily::TinyAsr) {
        return None;
    }
    desc.model_dir.strip_prefix("tinyasr/").filter(|s| !s.is_empty() && !s.contains('/'))
}

/// Languages exposed in the dashboard for a TinyASR card: Auto (tinylid over
/// this pack's languages) plus the pack's own language names.
pub fn tinyasr_languages(pack: &str) -> Vec<String> {
    let extra: &[&str] = match pack {
        "en-ru-uk" => &["English", "Russian", "Ukrainian"],
        "en-es-it-pt" => &["English", "Spanish", "Italian", "Portuguese"],
        "fr-de" => &["French", "German", "English"],
        "hi-mr-ur" => &["Hindi", "Marathi", "Urdu", "English"],
        "ar" => &["Arabic"],
        "zh" => &["Chinese"],
        "ja" => &["Japanese"],
        "ta-te-kn-ml" => &["Tamil", "Telugu", "Kannada", "Malayalam"],
        "bn" => &["Bengali"],
        "tr-az" => &["Turkish", "Azerbaijani"],
        _ => &["English"],
    };
    let mut out = vec!["Auto".to_string()];
    out.extend(extra.iter().map(|s| s.to_string()));
    out
}

pub fn is_model_installed(desc: &ModelDescriptor) -> bool {
    let root = models_root();
    let model_path = root.join(&desc.model_dir);
    // Require the actual weight files, not just the directory — a half-
    // downloaded or wrong-format dir (safetensors instead of .ort, broken Q8
    // without Q4) must show "[Not Installed]" so the user re-downloads.
    match desc.engine_family {
        // Hosted/cloud models have no local weights — always "installed"
        // so the card offers Select instead of Download. The API key check
        // happens at transcription time in the cloud engine.
        EngineFamily::Groq | EngineFamily::OpenAi | EngineFamily::Deepgram => true,
        EngineFamily::WhisperCpp => {
            // Any ggml bin in the descriptor dir counts.
            if model_path.is_dir() {
                if let Ok(entries) = std::fs::read_dir(&model_path) {
                    for e in entries.flatten() {
                        let n = e.file_name().to_string_lossy().to_string();
                        if n.starts_with("ggml-") && n.ends_with(".bin") {
                            return true;
                        }
                    }
                }
            }
            if root.join("whisper_cpp/tiny_en_q5/ggml-tiny.en-q5_1.bin").exists() {
                return true;
            }
            false
        }
        EngineFamily::SherpaOnnx => {
            // Moonshine v2 Base trio (INT8 ONNX). Safetensors-only dirs do NOT count.
            if model_path.join("encoder_model.ort").exists()
                && model_path.join("decoder_model_merged.ort").exists()
                && model_path.join("tokens.txt").exists()
            {
                return true;
            }
            for cand in [
                "moonshine_v2/base_en",
                "moonshine_v2/tiny_en",
            ] {
                let alt = root.join(cand);
                if alt.join("encoder_model.ort").exists()
                    && alt.join("decoder_model_merged.ort").exists()
                {
                    return true;
                }
            }
            false
        }
        EngineFamily::Nemotron => {
            // Working quant only: Q4_K_M (verified clean); Q8_0 in the shipped
            // batch decodes to all-<unk> and must NOT count as installed alone.
            for cand in [
                "nemotron/nemotron-3.5-asr-streaming-0.6b/nemotron-3.5-asr-streaming-0.6b-Q4_K_M.gguf",
                "nemotron/nemotron-3.5-asr-streaming-0.6b/nemotron-3.5-asr-streaming-0.6b-Q5_K_M.gguf",
                "nemotron/nemotron-3.5-asr-streaming-0.6b/nemotron-3.5-asr-streaming-0.6b-Q6_K.gguf",
            ] {
                if root.join(cand).exists() {
                    return true;
                }
            }
            // Descriptor dir with a working quant also counts.
            if model_path.is_dir() {
                for prefer in [
                    "nemotron-3.5-asr-streaming-0.6b-Q4_K_M.gguf",
                    "nemotron-3.5-asr-streaming-0.6b-Q5_K_M.gguf",
                    "nemotron-3.5-asr-streaming-0.6b-Q6_K.gguf",
                ] {
                    if model_path.join(prefer).exists() {
                        return true;
                    }
                }
            }
            false
        }
        EngineFamily::Qwen3Asr => {
            // Any complete Qwen3-ASR quant counts; Q4_K_M is the download
            // default. Partial downloads must show "[Not Installed]".
            let complete = |name: &str, min: u64| {
                model_path
                    .join(name)
                    .metadata()
                    .map(|m| m.len() >= min)
                    .unwrap_or(false)
            };
            complete("Qwen3-ASR-0.6B-Q4_K_M.gguf", 580_000_000)
                || complete("Qwen3-ASR-0.6B-Q5_K_M.gguf", 630_000_000)
                || complete("Qwen3-ASR-0.6B-Q6_K.gguf", 680_000_000)
                || complete("Qwen3-ASR-0.6B-Q8_0.gguf", 840_000_000)
                || complete("Qwen3-ASR-0.6B-F16.gguf", 1_560_000_000)
                || complete("Qwen3-ASR-0.6B-BF16.gguf", 1_550_000_000)
        }
        EngineFamily::Cohere => {
            // Any complete int4..int8 quant counts; Q4_K_M is the download
            // default. Floors scale with the descriptor's smallest (int4)
            // size, so partial downloads show "[Not Installed]".
            let complete = |name: &str, min: u64| {
                model_path
                    .join(name)
                    .metadata()
                    .map(|m| m.len() >= min)
                    .unwrap_or(false)
            };
            let mb = desc.size_mb as u64;
            complete(&cohere_gguf_name(&desc.model_dir, "Q4_K_M"), mb * 800_000)
                || complete(&cohere_gguf_name(&desc.model_dir, "Q5_K_M"), mb * 900_000)
                || complete(&cohere_gguf_name(&desc.model_dir, "Q6_K"), mb * 1_000_000)
                || complete(&cohere_gguf_name(&desc.model_dir, "Q8_0"), mb * 1_200_000)
        }
        EngineFamily::ParakeetUnified => {
            // Same int4..int8 completeness floors as Cohere, scaled by the
            // descriptor's int4 (Q4_K_M) size.
            let complete = |name: &str, min: u64| {
                model_path
                    .join(name)
                    .metadata()
                    .map(|m| m.len() >= min)
                    .unwrap_or(false)
            };
            let mb = desc.size_mb as u64;
            complete(&parakeet_unified_gguf_name(&desc.model_dir, "Q4_K_M"), mb * 800_000)
                || complete(&parakeet_unified_gguf_name(&desc.model_dir, "Q5_K_M"), mb * 900_000)
                || complete(&parakeet_unified_gguf_name(&desc.model_dir, "Q6_K"), mb * 1_000_000)
                || complete(&parakeet_unified_gguf_name(&desc.model_dir, "Q8_0"), mb * 1_200_000)
        }
        EngineFamily::SenseVoiceGguf => {
            let complete = |name: &str, min: u64| {
                model_path
                    .join(name)
                    .metadata()
                    .map(|m| m.len() >= min)
                    .unwrap_or(false)
            };
            let mb = desc.size_mb as u64;
            complete(&sensevoice_gguf_name(&desc.model_dir, "Q4_K_M"), mb * 800_000)
                || complete(&sensevoice_gguf_name(&desc.model_dir, "Q5_K_M"), mb * 900_000)
                || complete(&sensevoice_gguf_name(&desc.model_dir, "Q6_K"), mb * 1_000_000)
                || complete(&sensevoice_gguf_name(&desc.model_dir, "Q8_0"), mb * 1_200_000)
        }
        EngineFamily::WhisperGguf => {
            let complete = |name: &str, min: u64| {
                model_path
                    .join(name)
                    .metadata()
                    .map(|m| m.len() >= min)
                    .unwrap_or(false)
            };
            let mb = desc.size_mb as u64;
            complete(&whisper_gguf_name(&desc.model_dir, "Q4_K_M"), mb * 800_000)
                || complete(&whisper_gguf_name(&desc.model_dir, "Q5_K_M"), mb * 900_000)
                || complete(&whisper_gguf_name(&desc.model_dir, "Q6_K"), mb * 1_000_000)
                || complete(&whisper_gguf_name(&desc.model_dir, "Q8_0"), mb * 1_200_000)
        }
        EngineFamily::TranscribePsy2 => {
            // QVAC sizes (desc.size_mb = Q4_0 bytes): Q5_0 ≈ 1.18× Q4_0,
            // Q8_0 ≈ 1.62× (250M) / 1.74× (0.6B) — floors keep margin.
            let complete = |name: &str, min: u64| {
                model_path
                    .join(name)
                    .metadata()
                    .map(|m| m.len() >= min)
                    .unwrap_or(false)
            };
            let mb = desc.size_mb as u64;
            complete(&transcribepsy2_gguf_name(&desc.model_dir, "Q4_0"), mb * 900_000)
                || complete(&transcribepsy2_gguf_name(&desc.model_dir, "Q5_0"), mb * 1_100_000)
                || complete(&transcribepsy2_gguf_name(&desc.model_dir, "Q8_0"), mb * 1_500_000)
        }
        EngineFamily::Lfm3Audio => {
            // BOTH halves must be on disk: the speech LLM GGUF and an mmproj
            // (audio encoder). The mmproj may be ANY quant — Liquid ships
            // them interchangeably (F16 mmproj with a Q4_K_M body works fine
            // and is the best-conditioned audio encoder available) — so the
            // check is name-agnostic, only size floors apply.
            let model_file = if desc.name.contains("Q4_0") && !desc.name.contains("Q4_K_M") {
                ("LFM3-Audio-2B-Q4_0.gguf", 1_000_000_000u64)
            } else {
                ("LFM3-Audio-2B-Q4_K_M.gguf", 1_050_000_000)
            };
            let big_ok = model_path
                .join(model_file.0)
                .metadata()
                .map(|m| m.len() >= model_file.1)
                .unwrap_or(false);
            let mm_ok = std::fs::read_dir(&model_path)
                .map(|rd| {
                    rd.flatten().any(|e| {
                        let n = e.file_name().to_string_lossy().to_lowercase();
                        n.starts_with("mmproj-LFM3-Audio-2B")
                            && n.ends_with(".gguf")
                            && e.metadata().map(|m| m.len() >= 150_000_000).unwrap_or(false)
                    })
                })
                .unwrap_or(false);
            big_ok && mm_ok
        }
        EngineFamily::Whistle => {
            // Single-file container: 16,919,407 B for the shipped Whistle.
            // A truncation must show "[Not Installed]" so the card offers a
            // clean re-download.
            model_path
                .join("whistle.cact")
                .metadata()
                .map(|m| m.len() >= 16_000_000)
                .unwrap_or(false)
        }
        EngineFamily::TinyAsr => {
            let Some(pack) = tinyasr_pack(desc) else { return false };
            let pack_file = format!("{pack}.tzf.gz");
            let pack_ok = model_path.join(&pack_file).metadata().map(|m| m.len() >= 20_000_000).unwrap_or(false)
                || model_path.join(format!("{pack}.tzf")).metadata().map(|m| m.len() >= 20_000_000).unwrap_or(false);
            let rt = tinyasr_runtime_dir();
            let vad_ok = rt.join("silero_vad.onnx.gz").exists() || rt.join("silero_vad.onnx").exists();
            let lid_ok = rt.join("tinylid.bin.gz").exists() || rt.join("tinylid.bin").exists();
            pack_ok && vad_ok && lid_ok
        }
        EngineFamily::Vosk => {
            // Acoustic model + native runtime (Windows needs the MinGW trio
            // alongside libvosk.dll or LoadLibrary fails).
            let model_ok = model_path.join("am/final.mdl").exists()
                || model_path.join("final.mdl").exists()
                || root.join("vosk-model-small-en-us-0.15/am/final.mdl").exists();
            if !model_ok {
                return false;
            }
            #[cfg(target_os = "windows")]
            {
                let rt = root.join("runtimes/vosk");
                if rt.join("libvosk.dll").exists()
                    && rt.join("libgcc_s_seh-1.dll").exists()
                    && rt.join("libstdc++-6.dll").exists()
                {
                    return true;
                }
                // Repo-bundled fallback counts once seeded (downloader seeds it).
                return false;
            }
            #[cfg(not(target_os = "windows"))]
            {
                return true;
            }
        }
        EngineFamily::ParakeetRust => {
            if model_path.join("encoder-model.int8.onnx").exists() {
                return true;
            }
            if root.join("nemo/tdt_0_6b_v3_int8/encoder-model.int8.onnx").exists() {
                return true;
            }
            false
        }
        EngineFamily::Phonon2 => {
            // Full quartet, non-truncated: a partial download must show
            // "[Not Installed]" so the card offers a clean re-download.
            let complete = |name: &str, min: u64| {
                model_path
                    .join(name)
                    .metadata()
                    .map(|m| m.len() >= min)
                    .unwrap_or(false)
            };
            complete("encoder-model.int8.onnx", 500_000_000)
                && complete("decoder_joint-model.int8.onnx", 60_000_000)
                && complete("nemo128.onnx", 1_000_000)
                && complete("vocab.txt", 80_000)
        }
        EngineFamily::SenseVoice => {
            // The int8 export (239MB) or the fp32 fallback (937MB) plus the
            // token table — either weight file loads (resolve_model_path
            // prefers .int8.onnx), but tokens.txt is mandatory.
            let weights = model_path
                .join("model.int8.onnx")
                .metadata()
                .map(|m| m.len() >= 230_000_000)
                .unwrap_or(false)
                || model_path
                    .join("model.onnx")
                    .metadata()
                    .map(|m| m.len() >= 900_000_000)
                    .unwrap_or(false);
            weights
                && model_path
                    .join("tokens.txt")
                    .metadata()
                    .map(|m| m.len() >= 200_000)
                    .unwrap_or(false)
        }
        EngineFamily::Canary => {
            // Handy GGUF, CPU Q5_K_M default (spec). Any canary GGUF counts.
            if model_path.is_dir() {
                for prefer in [
                    "canary-180m-flash-Q5_K_M.gguf",
                    "canary-180m-flash-Q4_K_M.gguf",
                    "canary-180m-flash-Q8_0.gguf",
                    "canary-180m-flash-F16.gguf",
                ] {
                    if model_path.join(prefer).exists() {
                        return true;
                    }
                }
                if let Ok(entries) = std::fs::read_dir(&model_path) {
                    for e in entries.flatten() {
                        if e.file_name().to_string_lossy().ends_with(".gguf") {
                            return true;
                        }
                    }
                }
            }
            false
        }
        EngineFamily::Photon => {
            // Moondream Photon checkpoints: full weight set must be present
            // (Ultra: safetensors + tokenizer + config; Redux adds ternary.json
            // when its Windows kernels land — same check covers both).
            model_path.join("model.safetensors").exists()
                && model_path.join("tokenizer.json").exists()
                && model_path.join("config.json").exists()
        }
        EngineFamily::CanaryQwen => {
            // NeMo weights live in the shared HuggingFace cache (fetched by
            // NeMo itself on first GPU load, never by our downloader): a
            // populated snapshot for the repo counts as installed.
            hf_snapshot_present("nvidia--canary-qwen-2.5b")
        }
        _ => model_path.exists() && model_path.is_dir(),
    }
}

pub fn installed_models() -> Vec<ModelDescriptor> {
    all_descriptors()
        .into_iter()
        .filter(|d| d.widget_selectable && is_model_installed(d))
        .collect()
}

/// True when the shared HuggingFace cache holds a populated snapshot for a
/// repo (`models--<org>--<name>/snapshots/<rev>/` non-empty). Used for
/// runtimes (NeMo) that fetch their own weights outside our downloader.
fn hf_snapshot_present(repo_cache: &str) -> bool {
    // Candidate hub roots, first hit wins: HF_HOME override, then the
    // huggingface_hub default (~/.cache on every OS, including Windows),
    // then the platform cache dir as a last resort.
    let mut hubs = Vec::new();
    if let Some(hf_home) = std::env::var_os("HF_HOME") {
        hubs.push(PathBuf::from(hf_home));
    }
    if let Some(home) = dirs::home_dir() {
        hubs.push(home.join(".cache").join("huggingface").join("hub"));
    }
    hubs.push(dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("huggingface").join("hub"));
    hubs.into_iter().any(|hub| {
        let snaps = hub.join(format!("models--{repo_cache}")).join("snapshots");
        match std::fs::read_dir(snaps) {
            Ok(entries) => entries.flatten().any(|e| {
                e.path().is_dir()
                    && std::fs::read_dir(e.path())
                        .map(|mut it| it.next().is_some())
                        .unwrap_or(false)
            }),
            Err(_) => false,
        }
    })
}

/// HuggingFace repo id for Photon-family checkpoints (the Python runtime
/// only accepts registered ids, not local paths). None for anything else.
pub fn photon_repo_id(model_dir: &str) -> Option<&'static str> {
    if model_dir.contains("parakeet_ultra") {
        Some("moondream/parakeet-ultra")
    } else if model_dir.contains("parakeet_redux") {
        Some("moondream/parakeet-redux")
    } else {
        None
    }
}

pub fn display_name(desc: &ModelDescriptor) -> String {
    let installed = if is_model_installed(desc) {
        ""
    } else {
        " [Not Installed]"
    };
    format!("{} ({}MB){}", desc.name, desc.size_mb, installed)
}

/// The multilingual list shared by every auto-detecting engine (Nemotron
/// streaming, whisper multilingual, …). Display names; "Auto" is the first
/// entry wherever the engine can detect language from the audio itself.
pub const MULTILINGUAL_LANGUAGES: &[&str] = &[
    "Auto", "English", "German", "French", "Spanish", "Italian", "Portuguese", "Dutch",
    "Polish", "Russian", "Turkish", "Arabic", "Hindi", "Chinese", "Japanese",
];

/// LFM3-Audio-2B speech languages (GGUF metadata `language` tag, all 18).
/// Auto lets the model detect; a forced language becomes the
/// "Perform ASR in <language>." system prompt at inference time.
pub const LFM3_LANGUAGES: &[&str] = &[
    "Auto", "English", "Arabic", "Danish", "German", "Greek", "Finnish", "French",
    "Hebrew", "Italian", "Japanese", "Korean", "Dutch", "Polish", "Portuguese",
    "Spanish", "Swedish", "Turkish", "Chinese",
];

/// Languages a model can transcribe, as UI display names. The first entry
/// is the default ("Auto" wherever the engine detects language in-model).
/// English-only checkpoints expose exactly one entry — the dashboard then
/// hides the language dropdown entirely, because a one-choice picker is
/// noise. Rules:
///   * one entry            → single-language model, no dropdown
///   * "Auto" + more        → auto-detect + force any listed language
///   * more, without "Auto" → multi-language, auto NOT selectable
pub fn supported_languages(desc: &ModelDescriptor) -> Vec<String> {
    if desc.name.contains("German") {
        return vec!["German".to_string()];
    }
    // SenseVoice: exactly the model's own language tokens — Auto first so
    // the in-model detector gets a chance to pick the right one per segment.
    if matches!(
        desc.engine_family,
        EngineFamily::SenseVoice | EngineFamily::SenseVoiceGguf
    ) {
        return ["Auto", "English", "Chinese", "Japanese", "Korean", "Cantonese"]
            .iter()
            .map(|s| s.to_string())
            .collect();
    }
    // Qwen3-ASR auto-detects among 30 languages; this transcribe.cpp port
    // rejects explicit hints (TRANSCRIBE_ERR_UNSUPPORTED_LANGUAGE), so "Auto"
    // is the only valid selection.
    if matches!(
        desc.engine_family,
        EngineFamily::Qwen3Asr | EngineFamily::Cohere | EngineFamily::WhisperGguf | EngineFamily::TranscribePsy2
    ) {
        return vec!["Auto".to_string()];
    }
    // Parakeet Unified EN is English-only (bare-bcp47 "en" in the port; the
    // worker is driven with language=auto and the model emits English).
    if matches!(desc.engine_family, EngineFamily::ParakeetUnified) {
        return vec!["English".to_string()];
    }
    // LFM3-Audio-2B: 18 languages, "Perform ASR in <language>." or bare
    // "Perform ASR." when auto-detecting (the model card's guidance).
    if matches!(desc.engine_family, EngineFamily::Lfm3Audio) {
        return LFM3_LANGUAGES.iter().map(|s| s.to_string()).collect();
    }
    // Nemotron 3.5 ASR Streaming is trained on 30 languages with in-model
    // language ID — it is NOT the English-only checkpoint it was registered
    // as. Auto stays the default; forcing a language maps to a locale code.
    if matches!(desc.engine_family, EngineFamily::Nemotron) {
        return MULTILINGUAL_LANGUAGES.iter().map(|s| s.to_string()).collect();
    }
    if matches!(desc.engine_family, EngineFamily::Whistle) {
        return ["Auto", "English", "German", "French", "Spanish", "Italian", "Dutch", "Polish"]
            .iter()
            .map(|s| s.to_string())
            .collect();
    }
    if let Some(pack) = tinyasr_pack(desc) {
        return tinyasr_languages(pack);
    }
    // Canary 180M Flash: EN/DE/FR/ES (+ translation). First entry is default;
    // the GGUF worker has no in-model detector, so no "Auto" here.
    if matches!(desc.engine_family, EngineFamily::Canary) {
        return vec!["English", "German", "French", "Spanish"]
            .into_iter()
            .map(|s| s.to_string())
            .collect();
    }
    // Parakeet/Vosk/Moonshine/Photon/Canary-Qwen checkpoints ship
    // English-only weights.
    if matches!(
        desc.engine_family,
        EngineFamily::ParakeetRust
            | EngineFamily::Phonon2
            | EngineFamily::Vosk
            | EngineFamily::SherpaOnnx
            | EngineFamily::NemoCTC
            | EngineFamily::NemoTransducer
            | EngineFamily::Photon
            | EngineFamily::CanaryQwen
    ) {
        return vec!["English".to_string()];
    }
    // Whisper EN checkpoints (name carries EN).
    if desc.name.contains(" EN ") || desc.name.ends_with(" EN") {
        return vec!["English".to_string()];
    }
    // Multilingual-capable (Whisper Large, ...): auto-detect plus forcing.
    MULTILINGUAL_LANGUAGES.iter().map(|s| s.to_string()).collect()
}

/// True when the engine detects the spoken language from the audio itself
/// (i.e. "Auto" is a real choice, not just a label for the single language).
pub fn supports_auto_detect(desc: &ModelDescriptor) -> bool {
    supported_languages(desc)
        .first()
        .map(|l| l == "Auto")
        .unwrap_or(false)
}

/// True when the model has exactly one language — the UI hides the selector.
pub fn is_single_language(desc: &ModelDescriptor) -> bool {
    supported_languages(desc).len() <= 1
}

/// Hardware-aware model list: discrete-GPU machines see the two Whisper GPU
/// models (Tiny + Large Turbo) plus Canary-Qwen 2.5B (NeMo, NVIDIA-only)
/// and Phonon-2 (CPU engine, but still selectable on GPU boxes); CPU/iGPU
/// machines see every non-gpu_only model. GPU-only models are hidden on CPU
/// machines so nobody downloads gigabytes they cannot run.
pub fn models_for_hardware(
    has_discrete_gpu: bool,
) -> Vec<ModelDescriptor> {
    all_descriptors()
        .into_iter()
        .filter(|d| {
            if has_discrete_gpu {
                // GPU path: Whisper Tiny + Large Turbo + Canary-Qwen, plus
                // Phonon-2 (CPU engine; most accurate compact English model
                // and stays selectable on GPU boxes), Qwen3-ASR (CPU
                // offline multilingual), Cohere Transcribe, Parakeet Unified
                // and SenseVoice-Small GGUF (all run on the GPU via the
                // transcribe.cpp Vulkan backend when present, CPU otherwise).
                d.name.contains("Whisper Tiny EN Q5_1")
                    || d.name.contains("Whisper Large v3 Turbo")
                    || d.name.contains("Canary-Qwen")
                    || d.name.contains("Phonon-2")
                    || d.name.contains("Qwen3-ASR")
                    || d.name.contains("Cohere Transcribe")
                    || d.name.contains("Parakeet Unified")
                    || d.name.contains("SenseVoice-Small (GGUF)")
                    || d.name.contains("Whisper Small (GGUF)")
                    || d.name.contains("TranscribePsy2")
                    || d.name.contains("Whistle")
                    || d.name.contains("Telegram TinyASR")
                    || d.name.contains("LFM3-Audio")
                    // Cloud models run identically on GPU and CPU machines.
                    || d.engine_family.is_api()
            } else {
                !d.gpu_only
            }
        })
        .collect()
}

/// What the user wants to optimise for. Previously the recommendation had one
/// fixed weighting, so a user who asked for "fastest possible" got the same
/// answer as one who asked for "most accurate". The axis is explicit now, and
/// it is a persisted preference (dashboard + onboarding).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecommendPriority {
    /// Accuracy first, but not at the cost of usability.
    Balanced,
    /// Latency first: smallest, quickest, already-installed models win.
    Fastest,
    /// Accuracy first: bigger models acceptable when RAM/VRAM allow.
    MostAccurate,
}

impl RecommendPriority {
    /// From the persisted setting (0/1/2). Unknown → Balanced.
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => RecommendPriority::Fastest,
            2 => RecommendPriority::MostAccurate,
            _ => RecommendPriority::Balanced,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            RecommendPriority::Balanced => "Balanced",
            RecommendPriority::Fastest => "Fastest",
            RecommendPriority::MostAccurate => "Most accurate",
        }
    }

    /// (accuracy, speed, size) weights — they always sum to 1.
    ///
    /// The size weight shrinks as accuracy matters more: a 1.5 GB checkpoint
    /// is a fine answer to "most accurate" on a 32 GB machine, and a terrible
    /// answer to "fastest". RAM guards (below) are what actually keep a model
    /// affordable — the size term only breaks ties between viable models.
    fn weights(&self) -> (f32, f32, f32) {
        match self {
            RecommendPriority::Balanced => (0.50, 0.30, 0.20),
            RecommendPriority::Fastest => (0.15, 0.60, 0.25),
            RecommendPriority::MostAccurate => (0.85, 0.10, 0.05),
        }
    }
}

/// A recommendation plus the runner-up, so the UI can show a real alternative
/// ("or X — smallest and already installed") instead of a single opaque pick.
#[derive(Debug, Clone)]
pub struct Recommendation {
    pub name: Option<String>,
    pub reason: String,
    /// Second choice with a different trade-off (usually the smallest or the
    /// already-installed option). Never the same model as `name`.
    pub alt_name: Option<String>,
    pub alt_reason: String,
}

/// Hardware- and preference-aware model recommendation.
///
/// How it decides (this replaces the old fixed 50/30/20 score):
///
/// 1. **Language is a filter, not a bonus.** If the user needs a language, only
///    models that can actually produce it compete — a model that cannot serve
///    the request is not "recommended at a lower score", it is not recommended
///    at all. (The old ±12/±25 bonus still let English-only weights win.)
/// 2. **RAM class guards.** ≤4 GB machines never get a multi-hundred-MB model
///    (it would thrash); ≤8 GB machines get a hard penalty above ~400 MB.
/// 3. **Priority shifts the weights.** "Fastest" weights speed 0.60 and size
///    0.20; "Most accurate" weights accuracy 0.70.
/// 4. **Installed models win ties decisively** (+8): a model that works this
///    second beats one that needs a download first.
/// 5. **GPU machines still consider CPU models** when they score better under
///    the chosen priority (Whisper Tiny is often the wrong answer for someone
///    who asked for the smallest multilingual model); VRAM is respected by
///    preferring models that fit.
/// The runner-up is the best model that makes a DIFFERENT trade-off, so the
/// reason strings can name the deciding factor instead of a score.
pub fn recommend_model(
    candidates: &[ModelDescriptor],
    has_discrete_gpu: bool,
    gpu_vendor: &str,
    gpu_name: &str,
    vram_mb: u64,
    system_ram_gb: u64,
    selected_language: &str,
    priority: RecommendPriority,
) -> Recommendation {
    if candidates.is_empty() {
        return Recommendation {
            name: None,
            reason: "No models available for this hardware.".to_string(),
            alt_name: None,
            alt_reason: String::new(),
        };
    }
    // Hosted API models are never the "Best fit" for this machine: they
    // have no local footprint (size 0 scores a perfect footprint) and
    // top-tier paper accuracy, so they outscored every local model and
    // the banner recommended e.g. DeepGram on a machine asking what to
    // DOWNLOAD and run locally. The recommendation is a hardware-fit
    // pick over local engines only.
    let local: Vec<ModelDescriptor> = candidates
        .iter()
        .filter(|d| !d.engine_family.is_api())
        .cloned()
        .collect();
    let candidates = if local.is_empty() { candidates } else { &local[..] };
    let lang_wanted = !selected_language.trim().is_empty()
        && !selected_language.eq_ignore_ascii_case("English")
        && !selected_language.eq_ignore_ascii_case("Auto");
    let lang_is_auto = selected_language.eq_ignore_ascii_case("Auto")
        || selected_language.trim().is_empty();

    // ── 1. Hard language filter ──
    let pool: Vec<&ModelDescriptor> = if lang_wanted {
        let speak: Vec<&ModelDescriptor> = candidates
            .iter()
            .filter(|d| supported_languages(d).iter().any(|l| l == selected_language))
            .collect();
        if !speak.is_empty() {
            speak
        } else {
            // No installed/candidate model speaks it: fall back to everything
            // and say so, rather than recommending nothing.
            let biling: Vec<&ModelDescriptor> = candidates
                .iter()
                .filter(|d| supported_languages(d).len() > 1)
                .collect();
            if biling.is_empty() {
                candidates.iter().collect()
            } else {
                biling
            }
        }
    } else {
        candidates.iter().collect()
    };

    // ── 2. RAM class guards (hard) ──
    let ram_fit: Vec<&ModelDescriptor> = pool
        .iter()
        .copied()
        .filter(|d| !(system_ram_gb <= 4 && d.size_mb > 600))
        .collect();
    let pool2 = if ram_fit.is_empty() { pool.clone() } else { ram_fit };

    // ── 3. Score ──
    let (w_acc, w_spd, w_size) = priority.weights();
    let mut scored: Vec<(&ModelDescriptor, f32)> = Vec::new();
    for d in &pool2 {
        let footprint = (100.0 - ((d.size_mb as f32 - 32.0) / (800.0 - 32.0) * 100.0)).clamp(0.0, 100.0);
        let mut score = d.accuracy as f32 * w_acc + d.speed as f32 * w_spd + footprint * w_size;
        // ≤8 GB: a big model is a bad experience even when it scores.
        if system_ram_gb <= 8 && d.size_mb > 400 {
            score -= 20.0;
        }
        // Already on disk: usable right now, no download wait.
        if is_model_installed(d) {
            score += 8.0;
        }
        // Language coverage among the pool: multilingual models keep a graded
        // edge when the user asked for nothing specific (Auto), because the
        // first "wrong-language" dictation otherwise costs a trip to settings.
        // Graded by coverage (not a flat bonus) so a 7-language model does not
        // outrank a 30-language one on accuracy.
        if lang_is_auto {
            let n = supported_languages(d).len() as f32;
            score += (n * 0.8).min(12.0);
        }
        // A discrete GPU with room is a reason to prefer the GPU-accelerated
        // checkpoint over an equivalent CPU one — but only when it fits.
        if has_discrete_gpu && vram_mb > 0 && vram_mb >= d.size_mb as u64 {
            score += 4.0;
        }
        // GPU-checkpoint fit: a big weights file on a small-VRAM card swaps
        // every turn; when VRAM comfortably fits the model, prefer it.
        if d.gpu_only {
            if has_discrete_gpu && vram_mb >= 4096 {
                score += 6.0;
            } else if !(has_discrete_gpu && vram_mb > 0) {
                score -= 30.0;
            }
        }
        // RAM-thrash guard: weights beyond half the system RAM fight the OS
        // and the page cache even when they technically fit.
        if (d.size_mb as u64) > ((system_ram_gb * 1024) / 2) {
            score -= 25.0;
        }
        scored.push((d, score));
    }
    // Stable order: score desc, then smallest, then name (deterministic output).
    scored.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.0.size_mb.cmp(&b.0.size_mb))
            .then(a.0.name.cmp(&b.0.name))
    });

    let (best, best_score) = scored[0];
    let hw_bits = if has_discrete_gpu && vram_mb > 0 {
        format!("discrete {} {} with {} MB VRAM", gpu_vendor, gpu_name, vram_mb)
    } else if has_discrete_gpu {
        format!("discrete {} {} (VRAM unknown)", gpu_vendor, gpu_name)
    } else {
        format!("{} GB system RAM", system_ram_gb)
    };
    let lang_bits = if lang_wanted {
        format!(", must speak {}", selected_language)
    } else if lang_is_auto {
        ", auto language".to_string()
    } else {
        String::new()
    };
    let reason = format!(
        "{} ({}) · {} priority{} — {} MB, accuracy {} / speed {}{}{}.",
        hw_bits,
        if has_discrete_gpu { "GPU path" } else { "CPU path" },
        priority.label(),
        lang_bits,
        best.size_mb,
        best.accuracy,
        best.speed,
        if is_model_installed(best) {
            ", already installed"
        } else {
            ", 1-click download"
        },
        if lang_wanted && !supported_languages(best).iter().any(|l| l == selected_language) {
            " · no model speaks this language yet — closest match"
        } else {
            ""
        },
    );
    let _ = best_score;

    // ── 4. Runner-up with a DIFFERENT trade-off ──
    // "Different" = a materially different footprint or install state, so the
    // suggestion is a genuine alternative, not model #2 of the same kind.
    let alt = scored
        .iter()
        .skip(1)
        .find(|(d, _)| (d.size_mb as i64 - best.size_mb as i64).abs() > 80 || is_model_installed(d) != is_model_installed(best))
        .map(|(d, _)| {
            let why = if is_model_installed(d) && !is_model_installed(best) {
                "already on disk — starts instantly".to_string()
            } else if !is_model_installed(d) && is_model_installed(best) {
                "needs a download first".to_string()
            } else if d.size_mb < best.size_mb {
                format!("{} MB lighter, near-equal quality", best.size_mb - d.size_mb)
            } else {
                format!("heavier ({} MB) for more accuracy", d.size_mb - best.size_mb)
            };
            (
                d.name.clone(),
                format!(
                    "{} — {}{}.",
                    d.name,
                    why,
                    if lang_wanted && !supported_languages(d).iter().any(|l| l == selected_language) {
                        " (does not cover this language)"
                    } else {
                        ""
                    }
                ),
            )
        });
    match alt {
        Some((n, why)) => Recommendation {
            name: Some(best.name.clone()),
            reason,
            alt_name: Some(n),
            alt_reason: why,
        },
        None => Recommendation {
            name: Some(best.name.clone()),
            reason,
            alt_name: None,
            alt_reason: String::new(),
        },
    }
}

/// Best-fit transcript-cleanup engine for the hardware (same fit philosophy
/// as the STT recommendation: RAM-budgeted, accuracy-first within the budget).
/// Indices match the dashboard ComboBox order:
/// 0 = FDT 66M, 1 = S1-mini INT4, 2 = SmolLM2 360M, 3 = Gemma 3 270M.
pub fn recommend_cleanup_engine(system_ram_gb: u64) -> (u32, String) {
    // FDT (66 MB) always fits and is instant — it only wins by default.
    // SmolLM2 (271 MB, fast) is the sweet spot on ordinary machines.
    // S1-mini (375 MB, slowest but most accurate) needs room to breathe.
    if system_ram_gb >= 8 {
        (
            1,
            format!(
                "Recommended for your {} GB RAM: S1-mini — best quality (self-corrections + numbers), slower but fits comfortably.",
                system_ram_gb
            ),
        )
    } else if system_ram_gb >= 3 {
        (
            2,
            format!(
                "Recommended for your {} GB RAM: SmolLM2 360M — fast, good self-correction quality, small footprint.",
                system_ram_gb
            ),
        )
    } else {
        (
            0,
            format!(
                "Recommended for your {} GB RAM: FDT 66M — instant, tiny; the bigger cleanup engines need more RAM.",
                system_ram_gb
            ),
        )
    }
}


/// Engines whose runtime does not exist on Linux.
///
/// Windows ships every engine binary. On Linux the release pipeline builds
/// parakeet_engine, whisper-cli and transcribe.cpp (Nemotron/Canary/Qwen3),
/// libvosk.so is fetched on demand, and the Cactus engine CLI has per-OS
/// releases — but **sherpa-onnx has no Linux runtime at all** (nothing builds
/// or downloads `sherpa-onnx-offline` for Linux), so Moonshine cannot run
/// there. Offering it would be a guaranteed "installs, then never transcribes".
pub fn unsupported_on_linux(desc: &ModelDescriptor) -> bool {
    matches!(desc.engine_family, EngineFamily::SherpaOnnx)
}

/// Why the model is unavailable on Linux (dashboard / reason text).
pub fn platform_block_reason(desc: &ModelDescriptor) -> Option<&'static str> {
    if unsupported_on_linux(desc) {
        Some("the sherpa-onnx runtime has no Linux build — Windows only")
    } else {
        None
    }
}

/// True when this model's engine exists for the OS we are running on.
pub fn supported_on_this_os(desc: &ModelDescriptor) -> bool {
    if cfg!(target_os = "windows") {
        true
    } else {
        !unsupported_on_linux(desc)
    }
}

/// Map a UI language name to a whisper.cpp `-l` code. "Auto" and unknown
/// names return None (caller omits `-l` for auto-detect).
pub fn whisper_code(display: &str) -> Option<&'static str> {
    Some(match display {
        "English" => "en",
        "German" => "de",
        "French" => "fr",
        "Spanish" => "es",
        "Italian" => "it",
        "Portuguese" => "pt",
        "Dutch" => "nl",
        "Polish" => "pl",
        "Russian" => "ru",
        "Turkish" => "tr",
        "Arabic" => "ar",
        "Hindi" => "hi",
        "Chinese" => "zh",
        "Japanese" => "ja",
        _ => return None,
    })
}

/// Map a UI language name to a locale tag for the Nemotron/transcribe.cpp
/// worker (`--language` flag and the `load` request's `language` field).
/// "Auto" — or a language with no tag — returns "auto", which the worker
/// maps to NULL: the model's own language ID decides per segment. English
/// is pinned to en-US (the model's default locale) so forcing it is a no-op
/// instead of a rejected value.
pub fn nemotron_locale_code(display: &str) -> String {
    match display.trim() {
        "" | "Auto" => "auto".to_string(),
        "English" => "en-US".to_string(),
        other => whisper_code(other)
            .map(|code| match code {
                // BCP-47 region tags Nemotron was trained with.
                "en" => "en-US",
                "de" => "de-DE",
                "fr" => "fr-FR",
                "es" => "es-ES",
                "it" => "it-IT",
                "pt" => "pt-PT",
                "nl" => "nl-NL",
                "pl" => "pl-PL",
                "ru" => "ru-RU",
                "tr" => "tr-TR",
                "ar" => "ar-EG",
                "hi" => "hi-IN",
                "zh" => "zh-CN",
                "ja" => "ja-JP",
                _ => "auto",
            })
            .unwrap_or("auto")
            .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canary_qwen_is_non_streaming_gpu_only() {
        // The name contains "canary" like the streaming Canary-180M GGUF
        // worker — the explicit override must win (paste after the window).
        assert!(!is_streaming_model("NVIDIA Canary-Qwen 2.5B (NeMo, GPU)"));
        assert!(is_streaming_model("Canary 180M Flash Q5_K_M (GGUF)"));
        let qwen = all_descriptors()
            .into_iter()
            .find(|d| matches!(d.engine_family, EngineFamily::CanaryQwen))
            .expect("CanaryQwen descriptor registered");
        assert!(qwen.gpu_only);
        assert_eq!(supported_languages(&qwen), vec!["English".to_string()]);
    }

    #[test]
    fn canary_qwen_visible_only_on_discrete_gpu() {
        let gpu: Vec<String> = models_for_hardware(true)
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert!(gpu.iter().any(|n| n.contains("Canary-Qwen")));
        assert!(gpu.iter().any(|n| n.contains("Whisper Large v3 Turbo")));
        let cpu: Vec<String> = models_for_hardware(false)
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert!(!cpu.iter().any(|n| n.contains("Canary-Qwen")));
        // The LOCAL Large v3 Turbo (GGML) is GPU-only; the hosted API names
        // that also contain "Large v3 Turbo" are visible everywhere by design.
        assert!(!cpu.iter().any(|n| n == "Whisper Large v3 Turbo Q8_0 (GGML)"));
    }

    #[test]
    fn phonon2_registered_and_visible_everywhere() {
        let p = all_descriptors()
            .into_iter()
            .find(|d| matches!(d.engine_family, EngineFamily::Phonon2))
            .expect("Phonon2 descriptor registered");
        assert!(!p.gpu_only, "Phonon-2 runs on CPU");
        assert_eq!(supported_languages(&p), vec!["English".to_string()]);
        assert_eq!(p.engine_family.display_name(), "phonon2");
        // Selectable on CPU boxes AND on discrete-GPU boxes (the machine
        // class this model was primarily added for).
        assert!(models_for_hardware(false).iter().any(|d| d.name == p.name));
        assert!(models_for_hardware(true).iter().any(|d| d.name == p.name));
    }

    #[test]
    fn qwen3_asr_registered_offline_and_auto_only() {
        let q = all_descriptors()
            .into_iter()
            .find(|d| matches!(d.engine_family, EngineFamily::Qwen3Asr))
            .expect("Qwen3Asr descriptor registered");
        assert!(!q.gpu_only, "Qwen3-ASR runs on CPU");
        assert_eq!(q.engine_family.display_name(), "qwen3-asr");
        // The transcribe.cpp port rejects explicit language hints, so the UI
        // must expose Auto only (no unsupported-language failures).
        assert_eq!(supported_languages(&q), vec!["Auto".to_string()]);
        // Offline per-utterance model, never the streaming/paste-after path.
        assert!(!is_streaming_model(&q.name));
        assert!(models_for_hardware(false).iter().any(|d| d.name == q.name));
        assert!(models_for_hardware(true).iter().any(|d| d.name == q.name));
    }

    #[test]
    fn cohere_models_registered_int4_to_int8() {
        let all: Vec<_> = all_descriptors()
            .into_iter()
            .filter(|d| matches!(d.engine_family, EngineFamily::Cohere))
            .collect();
        assert_eq!(all.len(), 2, "Cohere 2B + Nano must both be registered");
        for d in &all {
            assert!(!d.gpu_only, "runs on CPU as well as GPU");
            assert_eq!(d.engine_family.display_name(), "cohere-transcribe");
            // Driven with language=auto (in-model detect) like the Qwen port.
            assert_eq!(supported_languages(d), vec!["Auto".to_string()]);
            assert!(!is_streaming_model(&d.name));
            assert!(models_for_hardware(false).iter().any(|x| x.name == d.name));
            assert!(models_for_hardware(true).iter().any(|x| x.name == d.name));
            // int4..int8 only, exposed as the quant dropdown.
            let quant = d
                .params()
                .into_iter()
                .find(|p| p.key == "quant")
                .expect("Cohere exposes a quant param");
            match quant.kind {
                ParamKind::Choice(choices) => {
                    assert_eq!(choices.first().map(String::as_str), Some("Q4_K_M"));
                    assert_eq!(choices.last().map(String::as_str), Some("Q8_0"));
                    assert!(choices.len() <= 4, "int4..int8 only: {:?}", choices);
                }
                other => panic!("quant must be a Choice, got {:?}", other),
            }
        }
        // Nano is the small member.
        let nano = all.iter().find(|d| d.name.contains("Nano")).unwrap();
        let big = all.iter().find(|d| d.name.contains("2B")).unwrap();
        assert!(nano.size_mb < big.size_mb);
    }

    #[test]
    fn cohere_quant_selection_is_validated() {
        assert_eq!(cohere_quant(None), "Q4_K_M");
        assert_eq!(cohere_quant(Some("Q8_0".into())), "Q8_0");
        // Below int4 / unknown values are not offered.
        assert_eq!(cohere_quant(Some("Q2_K".into())), "Q4_K_M");
        assert_eq!(cohere_quant(Some("".into())), "Q4_K_M");
        assert_eq!(
            cohere_gguf_name("cohere/cohere-transcribe-2.0-nano", "Q5_K_M"),
            "cohere-transcribe-2.0-nano-Q5_K_M.gguf"
        );
    }

    #[test]
    fn tcpp_gguf_models_registered_int4_to_int8() {
        let cases: Vec<(EngineFamily, &str, &str)> = vec![
            (
                EngineFamily::ParakeetUnified,
                "parakeet-unified-en",
                "parakeet-unified-en-0.6b-Q5_K_M.gguf",
            ),
            (
                EngineFamily::SenseVoiceGguf,
                "sensevoice-gguf",
                "SenseVoiceSmall-Q5_K_M.gguf",
            ),
            (
                EngineFamily::WhisperGguf,
                "whisper-gguf",
                "whisper-small-Q5_K_M.gguf",
            ),
        ];
        for (family, display, expected_file) in cases {
            let d = all_descriptors()
                .into_iter()
                .find(|x| x.engine_family == family)
                .expect("tcpp GGUF descriptor registered");
            assert!(!d.gpu_only, "runs on CPU as well as GPU");
            assert_eq!(d.engine_family.display_name(), display);
            assert!(models_for_hardware(false).iter().any(|x| x.name == d.name));
            assert!(models_for_hardware(true).iter().any(|x| x.name == d.name));
            let quant = d
                .params()
                .into_iter()
                .find(|p| p.key == "quant")
                .expect("tcpp GGUF exposes a quant param");
            match quant.kind {
                ParamKind::Choice(choices) => {
                    assert_eq!(choices.first().map(String::as_str), Some("Q4_K_M"));
                    assert_eq!(choices.last().map(String::as_str), Some("Q8_0"));
                }
                other => panic!("quant must be a Choice, got {:?}", other),
            }
            assert!(
                d.params().iter().any(|p| p.key == "backend"),
                "tcpp GGUF exposes the Runtime (backend) dropdown"
            );
            let file = match family {
                EngineFamily::ParakeetUnified => {
                    parakeet_unified_gguf_name(&d.model_dir, "Q5_K_M")
                }
                EngineFamily::WhisperGguf => whisper_gguf_name(&d.model_dir, "Q5_K_M"),
                _ => sensevoice_gguf_name(&d.model_dir, "Q5_K_M"),
            };
            assert_eq!(file, expected_file);
        }
        // Shared quant validation (Cohere path delegates to it).
        assert_eq!(tcpp_quant(Some("Q6_K".into())), "Q6_K");
        assert_eq!(tcpp_quant(Some("F16".into())), "Q4_K_M");
        // Languages: Parakeet Unified is English-only; SenseVoice auto-detects.
        let pu = all_descriptors()
            .into_iter()
            .find(|x| x.engine_family == EngineFamily::ParakeetUnified)
            .unwrap();
        assert_eq!(supported_languages(&pu), vec!["English".to_string()]);
        let sv = all_descriptors()
            .into_iter()
            .find(|x| x.engine_family == EngineFamily::SenseVoiceGguf)
            .unwrap();
        assert_eq!(supported_languages(&sv)[0], "Auto");
        let wg = all_descriptors()
            .into_iter()
            .find(|x| x.engine_family == EngineFamily::WhisperGguf)
            .unwrap();
        assert_eq!(supported_languages(&wg), vec!["Auto".to_string()]);
    }

    #[test]
    fn transcribepsy2_registered_qvac_gguf() {
        let psy: Vec<ModelDescriptor> = all_descriptors()
            .into_iter()
            .filter(|x| x.engine_family == EngineFamily::TranscribePsy2)
            .collect();
        assert_eq!(psy.len(), 2, "0.6B + 250M EU-sub cards");
        for d in &psy {
            assert_eq!(supported_languages(d), vec!["Auto".to_string()]);
            let params = d.params();
            let keys: Vec<&str> = params.iter().map(|p| p.key.as_str()).collect();
            assert!(keys.contains(&"quant"), "quant param on {}", d.name);
            assert!(keys.contains(&"backend"), "runtime param on {}", d.name);
            assert!(keys.contains(&"threads"), "threads param on {}", d.name);
            // QVAC published filenames (verified against the HF repos).
            let q4 = transcribepsy2_gguf_name(&d.model_dir, "Q4_0");
            assert!(q4.ends_with("-q4_0-imat.gguf"), "{}", q4);
            assert!(transcribepsy2_gguf_name(&d.model_dir, "Q5_0").ends_with("-q5_0-imat.gguf"));
            assert!(transcribepsy2_gguf_name(&d.model_dir, "Q8_0").ends_with("-q8_0.gguf"));
        }
        assert_eq!(psy_quant(Some("Q8_0".into())), "Q8_0");
        assert_eq!(psy_quant(Some("Q4_K_M".into())), "Q4_0");
        assert_eq!(psy_quant(None), "Q4_0");
        // Visible on GPU machines too (Runtime dropdown reaches Vulkan).
        assert!(models_for_hardware(true).iter().any(|d| d.name.contains("TranscribePsy2")));
    }

    #[test]
    #[test]
    fn telegram_tinyasr_packs_registered_with_params_and_languages() {
        let packs: Vec<_> = all_descriptors()
            .into_iter()
            .filter(|d| matches!(d.engine_family, EngineFamily::TinyAsr))
            .collect();
        assert!(packs.len() >= 8, "Telegram TinyASR language packs registered");
        assert_eq!(packs[0].engine_family.display_name(), "telegram-tinyasr");
        assert!(!packs[0].gpu_only, "TinyASR runs on CPU");
        assert_eq!(tinyasr_pack(&packs[0]), Some("en-ru-uk"));
        assert_eq!(tinyasr_languages("en-ru-uk")[0], "Auto");
        assert_eq!(supported_languages(&packs[0]), tinyasr_languages("en-ru-uk"));
        let keys: Vec<_> = packs[0].params().iter().map(|p| p.key.clone()).collect();
        assert!(keys.contains(&"threads".to_string()));
        assert!(keys.contains(&"beam".to_string()));
        assert!(keys.contains(&"para".to_string()));
    }

    fn whistle_registered_multilingual_and_cpu_visible() {
        let w = all_descriptors()
            .into_iter()
            .find(|d| matches!(d.engine_family, EngineFamily::Whistle))
            .expect("Whistle descriptor registered");
        assert!(!w.gpu_only, "Whistle runs on CPU");
        assert_eq!(w.engine_family.display_name(), "cactus-whistle");
        assert_eq!(
            supported_languages(&w),
            vec![
                "Auto".to_string(),
                "English".to_string(),
                "German".to_string(),
                "French".to_string(),
                "Spanish".to_string(),
                "Italian".to_string(),
                "Dutch".to_string(),
                "Polish".to_string(),
            ]
        );
        assert!(!is_streaming_model(&w.name));
        assert!(models_for_hardware(false).iter().any(|d| d.name == w.name));
        assert!(models_for_hardware(true).iter().any(|d| d.name == w.name));
    }

    #[test]
    fn sensevoice_registered_multilingual_and_cpu_visible() {
        let s = all_descriptors()
            .into_iter()
            .find(|d| matches!(d.engine_family, EngineFamily::SenseVoice))
            .expect("SenseVoice descriptor registered");
        assert!(!s.gpu_only, "SenseVoice runs on CPU");
        assert_eq!(s.engine_family.display_name(), "sensevoice");
        // Its own language tokens (Auto first), not the English-only list.
        assert_eq!(
            supported_languages(&s),
            vec![
                "Auto".to_string(),
                "English".to_string(),
                "Chinese".to_string(),
                "Japanese".to_string(),
                "Korean".to_string(),
                "Cantonese".to_string(),
            ]
        );
        // Listed on CPU/iGPU boxes like every other CPU engine (Parakeet,
        // Moonshine, Nemotron…). Discrete-GPU boxes use the curated
        // allow-list in models_for_hardware(true); this model joins it only
        // if explicitly requested there — never by accident.
        assert!(models_for_hardware(false).iter().any(|d| d.name == s.name));
        // Per-utterance CTC — never treated as a streaming/paste-after model.
        assert!(!is_streaming_model(&s.name));
    }

    #[test]
    fn nemotron_is_multilingual_with_auto_not_english_only() {
        let n = all_descriptors()
            .into_iter()
            .find(|d| matches!(d.engine_family, EngineFamily::Nemotron))
            .expect("Nemotron descriptor registered");
        // Nemotron 3.5 ASR Streaming is trained on 30 languages with in-model
        // language ID: Auto default plus forcing, never the English-only list
        // it used to be registered with (that hid the language selector).
        let langs = supported_languages(&n);
        assert_eq!(langs.first().map(String::as_str), Some("Auto"));
        assert!(langs.iter().any(|l| l == "German"), "German forceable");
        assert!(supports_auto_detect(&n));
        assert!(!is_single_language(&n));
        assert!(is_streaming_model(&n.name), "streaming family");
    }

    #[test]
    fn language_table_rules_per_engine() {
        let find = |f: &dyn Fn(&ModelDescriptor) -> bool| {
            all_descriptors()
                .into_iter()
                .find(|d| f(d))
                .expect("descriptor present")
        };
        let is = |fam: EngineFamily| move |d: &ModelDescriptor| d.engine_family == fam;

        // Single-language models: the dropdown must be hidden.
        let english_only = find(&is(EngineFamily::Vosk));
        assert_eq!(supported_languages(&english_only), vec!["English"]);
        assert!(is_single_language(&english_only));
        assert!(!supports_auto_detect(&english_only));

        // Multi-language WITHOUT a detector: no "Auto" entry at all.
        let canary = find(&is(EngineFamily::Canary));
        assert_eq!(
            supported_languages(&canary),
            vec!["English", "German", "French", "Spanish"]
        );
        assert!(!supports_auto_detect(&canary));
        assert!(!is_single_language(&canary));

        // Auto-only model (port rejects explicit hints).
        let qwen = find(&is(EngineFamily::Qwen3Asr));
        assert!(supports_auto_detect(&qwen));
        assert!(is_single_language(&qwen), "one entry = no dropdown");
    }

    #[test]
    fn nemotron_locale_codes() {
        assert_eq!(nemotron_locale_code("Auto"), "auto");
        assert_eq!(nemotron_locale_code(""), "auto");
        assert_eq!(nemotron_locale_code("English"), "en-US");
        assert_eq!(nemotron_locale_code("German"), "de-DE");
        assert_eq!(nemotron_locale_code("Japanese"), "ja-JP");
        // Unknown/unsupported falls back to in-model detection.
        assert_eq!(nemotron_locale_code("Klingon"), "auto");
    }

    #[test]
    fn api_models_are_never_the_best_fit() {
        // A hosted API entry (size 0, accuracy 97) must not outscore a
        // local model in the hardware recommendation.
        let api = all_descriptors()
            .into_iter()
            .find(|d| d.engine_family.is_api())
            .expect("an API descriptor is registered");
        let whistle = all_descriptors()
            .into_iter()
            .find(|d| matches!(d.engine_family, EngineFamily::Whistle))
            .unwrap();
        let pool = [api, whistle];
        let rec = recommend_model(
            &pool, false, "", "", 0, 32, "Auto", RecommendPriority::Balanced,
        );
        assert_eq!(rec.name.as_deref(), Some("Cactus Whistle 16M (CACT)"));
    }

    #[test]
    fn priority_changes_the_pick() {
        // Whistle (tiny, fast, multilingual) vs Whisper Large (huge, accurate):
        // "Fastest" must take the tiny one, "Most accurate" the big one.
        let whistle = all_descriptors()
            .into_iter()
            .find(|d| matches!(d.engine_family, EngineFamily::Whistle))
            .unwrap();
        let large = all_descriptors()
            .into_iter()
            .find(|d| d.name == "Whisper Large v3 Turbo Q8_0 (GGML)")
            .unwrap();
        let pool = [whistle.clone(), large.clone()];
        // Large is a GPU-only checkpoint: on a CPU-only box it is correctly
        // never recommended (it is not even in the hardware pool), so the
        // priority comparison runs on a discrete-GPU machine where both
        // candidates are genuinely eligible.
        let fast =
            recommend_model(&pool, true, "NVIDIA", "Test GPU", 8192, 32, "Auto", RecommendPriority::Fastest);
        let accurate = recommend_model(
            &pool,
            true,
            "NVIDIA",
            "Test GPU",
            8192,
            32,
            "Auto",
            RecommendPriority::MostAccurate,
        );
        let whistle_name = "Cactus Whistle 16M (CACT)";
        let large_name = "Whisper Large v3 Turbo Q8_0 (GGML)";
        assert_eq!(fast.name.as_deref(), Some(whistle_name));
        assert_eq!(accurate.name.as_deref(), Some(large_name));
        assert!(fast.reason.contains("Fastest"));
        assert!(accurate.reason.contains("Most accurate"));
        // Runner-up is a real alternative with its own explanation.
        assert!(fast.alt_name.is_some());
        assert!(!fast.alt_reason.is_empty());
    }

    #[test]
    fn language_is_a_filter_not_a_bonus() {
        // German request: an English-only model must never be recommended,
        // even when it scores better than a multilingual one.
        let vosk = all_descriptors()
            .into_iter()
            .find(|d| matches!(d.engine_family, EngineFamily::Vosk))
            .unwrap();
        let whistle = all_descriptors()
            .into_iter()
            .find(|d| matches!(d.engine_family, EngineFamily::Whistle))
            .unwrap();
        let pool = [vosk, whistle];
        let rec = recommend_model(
            &pool,
            false,
            "",
            "",
            0,
            32,
            "German",
            RecommendPriority::Balanced,
        );
        assert_eq!(rec.name.as_deref(), Some("Cactus Whistle 16M (CACT)"));
        assert!(rec.reason.contains("must speak German"));
    }

    #[test]
    fn low_ram_never_recommends_a_huge_model() {
        // 3 GB machine: the multi-hundred-MB Parakeet is filtered out even
        // though it has the highest accuracy in the pool.
        let parakeet = all_descriptors()
            .into_iter()
            .find(|d| matches!(d.engine_family, EngineFamily::ParakeetRust))
            .unwrap();
        let vosk = all_descriptors()
            .into_iter()
            .find(|d| matches!(d.engine_family, EngineFamily::Vosk))
            .unwrap();
        let pool = [parakeet, vosk];
        let rec = recommend_model(
            &pool,
            false,
            "",
            "",
            0,
            3,
            "Auto",
            RecommendPriority::MostAccurate,
        );
        assert_eq!(rec.name.as_deref(), Some("Vosk Small EN (50M)"));
        assert!(rec.reason.contains("3 GB system RAM"));
    }

    #[test]
    fn priority_from_u32_clamps() {
        assert_eq!(RecommendPriority::from_u32(0), RecommendPriority::Balanced);
        assert_eq!(RecommendPriority::from_u32(1), RecommendPriority::Fastest);
        assert_eq!(RecommendPriority::from_u32(2), RecommendPriority::MostAccurate);
        assert_eq!(RecommendPriority::from_u32(99), RecommendPriority::Balanced);
    }

    #[test]
    fn groq_turbo_is_registered_on_cpu_and_gpu() {
        let d = all_descriptors()
            .into_iter()
            .find(|d| d.engine_family == EngineFamily::Groq)
            .expect("Groq descriptor must exist");
        assert_eq!(d.name, "Groq Whisper Large v3 Turbo (API)");
        assert_eq!(d.model_dir, "groq/whisper-large-v3-turbo");
        assert_eq!(d.size_mb, 0);
        assert!(!d.gpu_only);
        // Hosted model: no local weights, always "installed" so the card
        // offers Select rather than Download.
        assert!(is_model_installed(&d));
        // Knobs: free-text API key + word-timestamps toggle.
        let params = d.params();
        assert_eq!(params.len(), 2);
        assert_eq!(params[0].key, "api_key");
        assert!(matches!(params[0].kind, ParamKind::Text));
        assert_eq!(params[1].key, "word_timestamps");
        assert!(matches!(params[1].kind, ParamKind::Toggle));
        // Visible on both hardware paths (cloud runs identically on both).
        for gpu in [false, true] {
            assert!(models_for_hardware(gpu)
                .iter()
                .any(|x| x.engine_family == EngineFamily::Groq));
        }
    }

    #[test]
    fn api_providers_registered_on_all_hardware() {
        let all = all_descriptors();
        for fam in [
            EngineFamily::OpenAi,
            EngineFamily::Deepgram,
        ] {
            let ds: Vec<_> = all
                .iter()
                .filter(|d| d.engine_family == fam)
                .collect();
            assert!(!ds.is_empty(), "{fam:?} must have catalog entries");
            for d in &ds {
                assert!(d.engine_family.is_api());
                assert!(is_model_installed(d), "{} must read installed", d.name);
                assert!(!d.gpu_only);
                assert_eq!(d.size_mb, 0);
                let p = d.params();
                let want: &[&str] = match fam {
                    EngineFamily::OpenAi => &["api_key", "word_timestamps"],
                    _ => &["api_key", "punctuate", "smart_format"],
                };
                assert_eq!(p.len(), want.len(), "{} params", d.name);
                for (got, w) in p.iter().zip(want.iter()) {
                    assert_eq!(got.key, *w, "{} param key", d.name);
                }
                assert!(matches!(p[0].kind, ParamKind::Text));
            }
        }
        // Two OpenAI entries (whisper-large-v3-turbo, gpt-4o-transcribe)
        // and five DeepGram.
        assert_eq!(
            all.iter().filter(|d| d.engine_family == EngineFamily::OpenAi).count(),
            2
        );
        assert_eq!(
            all.iter().filter(|d| d.engine_family == EngineFamily::Deepgram).count(),
            5
        );
        let openai = all.iter().find(|d| d.engine_family == EngineFamily::OpenAi).unwrap();
        assert_eq!(openai.model_dir, "openai/whisper-large-v3-turbo");
        // Visible on both hardware paths.
        for gpu in [false, true] {
            let list = models_for_hardware(gpu);
            assert!(list.iter().any(|x| x.engine_family == EngineFamily::OpenAi));
            assert!(list.iter().any(|x| x.engine_family == EngineFamily::Deepgram));
            assert!(list.iter().any(|x| x.engine_family == EngineFamily::Groq));
        }
        // Provider names are stable strings used by the dropdown filter.
        assert_eq!(EngineFamily::OpenAi.provider(), "OpenAI");
        assert_eq!(EngineFamily::Deepgram.provider(), "DeepGram");
        assert_eq!(EngineFamily::Groq.provider(), "Groq");
        assert_eq!(EngineFamily::WhisperCpp.provider(), "Local");
    }

    #[test]
    fn cleanup_engine_fit_by_ram() {
        assert_eq!(recommend_cleanup_engine(2).0, 0); // tiny RAM -> FDT
        assert_eq!(recommend_cleanup_engine(4).0, 2); // ordinary -> SmolLM2
        assert_eq!(recommend_cleanup_engine(8).0, 1); // roomy -> S1-mini
        assert_eq!(recommend_cleanup_engine(16).0, 1);
        assert!(!recommend_cleanup_engine(4).1.is_empty());
    }
}
