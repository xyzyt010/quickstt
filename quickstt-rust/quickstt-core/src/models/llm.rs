//! Agentic LLM post-processing.
//!
//! When the user turns on "agentic cleanup", a finished transcript is sent to
//! a cloud chat-completions endpoint (any OpenAI-compatible provider, plus
//! Anthropic) instead of — or before — the local filter models. The job is the
//! same as the local cleanup engines: strip fillers / false starts / repeats,
//! resolve self-corrections, format numbers, and add punctuation, returning
//! ONLY the cleaned text.
//!
//! Everything here is deliberately stateless and synchronous (`ureq`); the
//! caller runs it on the existing off-UI-thread `cleanup-final` worker, so a
//! slow provider never blocks dictation (the raw text is delivered on the
//! existing grace deadline and the cleaned text refines history afterwards).
//!
//! API keys are NOT duplicated by hand: `resolve_api_key` first looks in the
//! agentic key map, then falls back to the key the user already pasted for the
//! matching Speech-Models provider (Groq/OpenAI), so one key configures both.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;

/// How the provider authenticates the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Auth {
    /// `Authorization: Bearer <key>` (OpenAI-compatible).
    Bearer,
    /// `x-api-key: <key>` + `anthropic-version` (Anthropic Messages API).
    XApiKey,
}

/// Request/response shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wire {
    /// `/chat/completions` with `choices[0].message.content`.
    OpenAi,
    /// `/messages` with `content[0].text`.
    Anthropic,
}

/// One selectable provider. `base_url` already includes the API version path
/// so `/models` and `/chat/completions` append cleanly.
pub struct LlmProvider {
    pub id: &'static str,
    pub label: &'static str,
    pub base_url: &'static str,
    pub auth: Auth,
    pub wire: Wire,
    /// Speech-Models provider whose stored API key is reused when the agentic
    /// key field is empty ("" = no reuse). Matches `EngineFamily::provider()`.
    pub stt_provider: &'static str,
    pub docs: &'static str,
    /// Models offered when the provider has no `/models` endpoint or it can't
    /// be reached, so the field is never empty.
    pub suggested: &'static [&'static str],
}

/// Built-in providers. Groq and OpenAI are shared with the Speech Models tab;
/// the rest are the usual OpenAI-compatible hosts. `custom` accepts any base
/// URL (a local server, a proxy, an unlisted host).
pub const PROVIDERS: &[LlmProvider] = &[
    LlmProvider {
        id: "groq",
        label: "Groq",
        base_url: "https://api.groq.com/openai/v1",
        auth: Auth::Bearer,
        wire: Wire::OpenAi,
        stt_provider: "Groq",
        docs: "https://console.groq.com/keys",
        suggested: &[
            "llama-3.3-70b-versatile",
            "llama-3.1-8b-instant",
            "meta-llama/llama-4-scout-17b-16e-instruct",
            "openai/gpt-oss-120b",
            "qwen/qwen3-32b",
        ],
    },
    LlmProvider {
        id: "openai",
        label: "OpenAI",
        base_url: "https://api.openai.com/v1",
        auth: Auth::Bearer,
        wire: Wire::OpenAi,
        stt_provider: "OpenAI",
        docs: "https://platform.openai.com/api-keys",
        suggested: &[
            "gpt-4o-mini",
            "gpt-4o",
            "gpt-4.1-mini",
            "gpt-4.1",
            "o4-mini",
        ],
    },
    LlmProvider {
        id: "anthropic",
        label: "Anthropic (Claude)",
        base_url: "https://api.anthropic.com/v1",
        auth: Auth::XApiKey,
        wire: Wire::Anthropic,
        stt_provider: "",
        docs: "https://console.anthropic.com/settings/keys",
        suggested: &[
            "claude-sonnet-4-5",
            "claude-haiku-4-5",
            "claude-3-5-haiku-latest",
        ],
    },
    LlmProvider {
        id: "google",
        label: "Google Gemini",
        base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
        auth: Auth::Bearer,
        wire: Wire::OpenAi,
        stt_provider: "",
        docs: "https://aistudio.google.com/apikey",
        suggested: &["gemini-2.5-flash", "gemini-2.5-flash-lite", "gemini-2.0-flash"],
    },
    LlmProvider {
        id: "deepseek",
        label: "DeepSeek",
        base_url: "https://api.deepseek.com/v1",
        auth: Auth::Bearer,
        wire: Wire::OpenAi,
        stt_provider: "",
        docs: "https://platform.deepseek.com/api_keys",
        suggested: &["deepseek-chat", "deepseek-reasoner"],
    },
    LlmProvider {
        id: "mistral",
        label: "Mistral",
        base_url: "https://api.mistral.ai/v1",
        auth: Auth::Bearer,
        wire: Wire::OpenAi,
        stt_provider: "",
        docs: "https://console.mistral.ai/api-keys",
        suggested: &["mistral-small-latest", "open-mistral-nemo", "ministral-8b-latest"],
    },
    LlmProvider {
        id: "openrouter",
        label: "OpenRouter",
        base_url: "https://openrouter.ai/api/v1",
        auth: Auth::Bearer,
        wire: Wire::OpenAi,
        stt_provider: "",
        docs: "https://openrouter.ai/keys",
        suggested: &[
            "meta-llama/llama-3.3-70b-instruct",
            "google/gemini-2.5-flash",
            "openai/gpt-4o-mini",
        ],
    },
    LlmProvider {
        id: "together",
        label: "Together AI",
        base_url: "https://api.together.xyz/v1",
        auth: Auth::Bearer,
        wire: Wire::OpenAi,
        stt_provider: "",
        docs: "https://api.together.xyz/settings/api-keys",
        suggested: &[
            "meta-llama/Llama-3.3-70B-Instruct-Turbo",
            "Qwen/Qwen2.5-7B-Instruct-Turbo",
        ],
    },
    LlmProvider {
        id: "fireworks",
        label: "Fireworks AI",
        base_url: "https://api.fireworks.ai/inference/v1",
        auth: Auth::Bearer,
        wire: Wire::OpenAi,
        stt_provider: "",
        docs: "https://fireworks.ai/account/api-keys",
        suggested: &[
            "accounts/fireworks/models/llama-v3p3-70b-instruct",
            "accounts/fireworks/models/qwen2p5-7b-instruct",
        ],
    },
    LlmProvider {
        id: "cerebras",
        label: "Cerebras",
        base_url: "https://api.cerebras.ai/v1",
        auth: Auth::Bearer,
        wire: Wire::OpenAi,
        stt_provider: "",
        docs: "https://cloud.cerebras.ai",
        suggested: &["llama-3.3-70b", "llama3.1-8b", "qwen-3-32b"],
    },
    LlmProvider {
        id: "xai",
        label: "xAI (Grok)",
        base_url: "https://api.x.ai/v1",
        auth: Auth::Bearer,
        wire: Wire::OpenAi,
        stt_provider: "",
        docs: "https://console.x.ai",
        suggested: &["grok-4", "grok-3-mini", "grok-3"],
    },
    LlmProvider {
        id: "custom",
        label: "Custom (base URL)",
        base_url: "",
        auth: Auth::Bearer,
        wire: Wire::OpenAi,
        stt_provider: "",
        docs: "",
        suggested: &[],
    },
];

/// Default cleanup instruction. Deliberately explicit about "reply with only
/// the cleaned text" so a chatty model can't turn dictation into a chat.
pub const DEFAULT_PROMPT: &str = "You are a transcript cleanup engine for \
speech-to-text dictation. Rewrite the user's transcript: remove filler words \
(um, uh, er, hm, and \"like\"/\"you know\" when used as filler), repeated words \
and false starts; when the speaker corrects themselves, keep only the final \
version; add correct punctuation and capitalization; write spoken numbers, \
times, dates and units in digits. Never answer questions, never add \
commentary, never summarize and never translate. Keep the original wording and \
meaning otherwise. Reply with ONLY the cleaned transcript text — no quotes, no \
labels, no explanation.";

/// The user-message wrapper. Delimiters keep a transcript that itself contains
/// instructions from being treated as one.
pub fn user_block(text: &str) -> String {
    format!("<<<TRANSCRIPT\n{text}\nTRANSCRIPT>>>")
}

/// Trim wrapping the model sometimes adds despite the instruction.
pub fn sanitize_model_output(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    // Strip a leading "Cleaned transcript:"-style label.
    for prefix in ["Cleaned transcript:", "cleaned transcript:", "Output:", "output:"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim_start().to_string();
            break;
        }
    }
    // Strip a wrapping triple-backtick fence (with optional language).
    if s.starts_with("```") {
        if let Some(nl) = s.find('\n') {
            let body = &s[nl + 1..];
            s = body.trim_end().trim_end_matches("```").trim_end().to_string();
        }
    }
    // Strip the transcript delimiters if the model echoed them.
    s = s.replace("<<<TRANSCRIPT", "").replace("TRANSCRIPT>>>", "");
    // Strip one layer of matching quotes.
    let t = s.trim();
    if t.len() >= 2 {
        let bytes = t.as_bytes();
        let first = bytes[0] as char;
        let last = bytes[t.len() - 1] as char;
        if (first == '"' && last == '"') || (first == '\'' && last == '\'') {
            s = t[1..t.len() - 1].trim().to_string();
        }
    }
    s.trim().to_string()
}

/// Provider by id ("groq", "custom", …).
pub fn provider(id: &str) -> Option<&'static LlmProvider> {
    PROVIDERS.iter().find(|p| p.id == id)
}

/// Provider display labels in list order (index-stable for the dropdown).
pub fn provider_labels() -> Vec<String> {
    PROVIDERS.iter().map(|p| p.label.to_string()).collect()
}

/// `override_url` when non-empty, else the provider default.
pub fn resolve_base_url(provider_id: &str, override_url: &str) -> String {
    let o = override_url.trim();
    if !o.is_empty() {
        return o.trim_end_matches('/').to_string();
    }
    provider(provider_id)
        .map(|p| p.base_url.trim_end_matches('/').to_string())
        .unwrap_or_default()
}

/// Effective API key: agentic map first, else the Speech-Models key already
/// stored for the shared provider (Groq / OpenAI). This is the "paste it once"
/// behaviour — the LLM section needs no second copy of the key.
pub fn resolve_api_key(
    provider_id: &str,
    agentic_keys: &HashMap<String, String>,
    model_params: &HashMap<String, String>,
) -> Option<String> {
    if let Some(k) = agentic_keys.get(provider_id) {
        let k = k.trim();
        if !k.is_empty() {
            return Some(k.to_string());
        }
    }
    let stt = provider(provider_id).map(|p| p.stt_provider).unwrap_or("");
    if stt.is_empty() {
        return None;
    }
    // Any Speech-Models descriptor of this provider with a saved api_key.
    for d in crate::models::catalog::all_descriptors() {
        if d.engine_family.provider() == stt {
            if let Some(v) = d.param_value(model_params, "api_key") {
                let v = v.trim();
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

/// Effective model list shown in the dropdown: fetched `/models` cache, the
/// user's hand-added ids, and the provider's built-in suggested models. All
/// three are merged/deduped so the list is never empty just because `/models`
/// was not fetched (or was unavailable).
pub fn merged_models(
    provider_id: &str,
    cached: Option<&Vec<String>>,
    custom: Option<&Vec<String>>,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |m: &str| {
        let m = m.trim();
        if !m.is_empty() && !out.iter().any(|x| x == m) {
            out.push(m.to_string());
        }
    };
    if let Some(list) = cached {
        for m in list {
            push(m);
        }
    }
    if let Some(list) = custom {
        for m in list {
            push(m);
        }
    }
    if let Some(p) = provider(provider_id) {
        for m in p.suggested {
            push(m);
        }
    }
    out.sort();
    out
}

/// True when a key, a model and a base URL are all present.
pub fn is_configured(provider_id: &str, override_url: &str, key: &str, model: &str) -> bool {
    !key.trim().is_empty()
        && !model.trim().is_empty()
        && !resolve_base_url(provider_id, override_url).is_empty()
}

fn agent(read_timeout_secs: u64) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(15))
        .timeout_read(std::time::Duration::from_secs(read_timeout_secs))
        .user_agent("QuickSTT/2.0 (+https://github.com/xyzyt010/quickstt)")
        .build()
}

fn auth_request<'a>(
    req: ureq::Request,
    p: &LlmProvider,
    key: &str,
) -> ureq::Request {
    match p.auth {
        Auth::Bearer => req.set("Authorization", &format!("Bearer {key}")),
        Auth::XApiKey => req
            .set("x-api-key", key)
            .set("anthropic-version", "2023-06-01"),
    }
}

/// Parse an OpenAI/Anthropic `/models` response: `{ "data": [ { "id": ... } ] }`.
pub fn parse_models(body: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
            for item in arr {
                if let Some(id) = item.get("id").and_then(|i| i.as_str()) {
                    let id = id.trim();
                    if !id.is_empty() {
                        out.push(id.to_string());
                    }
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Fetch the provider's model list. Errors (bad key, no network, no /models)
/// are surfaced so the UI can offer manual entry instead.
pub fn fetch_models(provider_id: &str, base_url: &str, key: &str) -> Result<Vec<String>> {
    let p = provider(provider_id)
        .with_context(|| format!("unknown LLM provider '{provider_id}'"))?;
    let base = resolve_base_url(provider_id, base_url);
    if base.is_empty() {
        bail!("no base URL for provider '{provider_id}'");
    }
    if key.trim().is_empty() {
        bail!("no API key for provider '{provider_id}'");
    }
    let url = format!("{base}/models");
    let req = agent(30)
        .get(&url)
        .set("Accept", "application/json");
    let resp = auth_request(req, p, key.trim())
        .call()
        .with_context(|| format!("GET {url} failed"))?;
    let status = resp.status();
    let body = resp
        .into_string()
        .with_context(|| format!("reading {url} response"))?;
    if !(200..300).contains(&status) {
        bail!("GET {url} returned HTTP {status}: {}", truncate(&body, 200));
    }
    let models = parse_models(&body);
    if models.is_empty() {
        bail!("{url} returned no models");
    }
    Ok(models)
}

/// Parse a chat response for the provider's wire format.
pub fn parse_chat(provider_id: &str, body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    let p = provider(provider_id);
    let wire = p.map(|p| p.wire).unwrap_or(Wire::OpenAi);
    let text = match wire {
        Wire::OpenAi => v
            .pointer("/choices/0/message/content")
            .and_then(|c| c.as_str())
            .map(|s| s.to_string()),
        Wire::Anthropic => v
            .pointer("/content/0/text")
            .and_then(|c| c.as_str())
            .map(|s| s.to_string()),
    };
    text.map(|t| sanitize_model_output(&t))
}

/// Full config snapshot handed to the cleanup worker (settings are cloned so
/// the worker never touches the live lock).
#[derive(Debug, Clone)]
pub struct LlmConfig {
    pub provider: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub prompt: String,
}

impl LlmConfig {
    pub fn configured(&self) -> bool {
        is_configured(&self.provider, &self.base_url, &self.api_key, &self.model)
    }
}

/// Send one transcript through the provider and return the cleaned text.
pub fn clean_text(cfg: &LlmConfig, text: &str) -> Result<String> {
    let p = provider(&cfg.provider)
        .with_context(|| format!("unknown LLM provider '{}'", cfg.provider))?;
    let base = resolve_base_url(&cfg.provider, &cfg.base_url);
    if base.is_empty() {
        bail!("no base URL configured for the LLM");
    }
    if cfg.api_key.trim().is_empty() {
        bail!("no API key configured for the LLM");
    }
    if cfg.model.trim().is_empty() {
        bail!("no model selected for the LLM");
    }
    let prompt = if cfg.prompt.trim().is_empty() {
        DEFAULT_PROMPT
    } else {
        cfg.prompt.trim()
    };
    let (path, body) = match p.wire {
        Wire::OpenAi => (
            "/chat/completions",
            json!({
                "model": cfg.model.trim(),
                "temperature": 0,
                "max_tokens": 4096,
                "stream": false,
                "messages": [
                    { "role": "system", "content": prompt },
                    { "role": "user", "content": user_block(text) },
                ],
            }),
        ),
        Wire::Anthropic => (
            "/messages",
            json!({
                "model": cfg.model.trim(),
                "temperature": 0,
                "max_tokens": 4096,
                "system": prompt,
                "messages": [
                    { "role": "user", "content": user_block(text) },
                ],
            }),
        ),
    };
    let url = format!("{base}{path}");
    let req = agent(60)
        .post(&url)
        .set("Content-Type", "application/json");
    let resp = auth_request(req, p, cfg.api_key.trim())
        .send_string(&body.to_string())
        .with_context(|| format!("POST {url} failed"))?;
    let status = resp.status();
    let body_str = resp
        .into_string()
        .with_context(|| format!("reading {url} response"))?;
    if !(200..300).contains(&status) {
        bail!(
            "POST {url} returned HTTP {status}: {}",
            truncate(&body_str, 200)
        );
    }
    let cleaned = parse_chat(&cfg.provider, &body_str)
        .with_context(|| format!("no text in {url} response: {}", truncate(&body_str, 200)))?;
    if cleaned.is_empty() {
        bail!("LLM returned empty text");
    }
    Ok(cleaned)
}

fn truncate(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_ids_are_unique_and_resolvable() {
        let mut ids: Vec<&str> = PROVIDERS.iter().map(|p| p.id).collect();
        let n = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), n, "duplicate provider id");
        for p in PROVIDERS {
            assert!(provider(p.id).is_some());
        }
        assert_eq!(provider("groq").unwrap().stt_provider, "Groq");
        assert_eq!(provider("openai").unwrap().stt_provider, "OpenAI");
    }

    #[test]
    fn base_url_override_wins() {
        assert_eq!(
            resolve_base_url("groq", "  https://proxy.local/v1/  "),
            "https://proxy.local/v1"
        );
        assert_eq!(
            resolve_base_url("groq", ""),
            "https://api.groq.com/openai/v1"
        );
        assert_eq!(resolve_base_url("custom", ""), "");
    }

    #[test]
    fn key_falls_back_to_speech_models_key() {
        let mut llm = HashMap::new();
        let mut params = HashMap::new();
        // No agentic key, but a Groq STT key exists → reused.
        params.insert(
            "groq/whisper-large-v3-turbo|api_key".to_string(),
            "gsk_shared".to_string(),
        );
        assert_eq!(
            resolve_api_key("groq", &llm, &params).as_deref(),
            Some("gsk_shared")
        );
        // An explicit agentic key wins over the shared one.
        llm.insert("groq".to_string(), "gsk_own".to_string());
        assert_eq!(
            resolve_api_key("groq", &llm, &params).as_deref(),
            Some("gsk_own")
        );
        // A provider without a shared STT counterpart stays empty.
        assert_eq!(resolve_api_key("deepseek", &llm, &params), None);
    }

    #[test]
    fn models_json_is_parsed_and_sorted() {
        let body = r#"{"data":[{"id":"b-model"},{"id":"a-model"},{"id":"a-model"},{"object":"x"}]}"#;
        assert_eq!(parse_models(body), vec!["a-model", "b-model"]);
        assert!(parse_models("not json").is_empty());
        assert!(parse_models(r#"{"data":[]}"#).is_empty());
    }

    #[test]
    fn chat_json_is_parsed_for_both_wires() {
        let openai = r#"{"choices":[{"message":{"role":"assistant","content":"Hello there."}}]}"#;
        assert_eq!(parse_chat("groq", openai).as_deref(), Some("Hello there."));
        let anthropic =
            r#"{"content":[{"type":"text","text":"Hi, 3 pm."}],"stop_reason":"end_turn"}"#;
        assert_eq!(parse_chat("anthropic", anthropic).as_deref(), Some("Hi, 3 pm."));
        assert!(parse_chat("groq", "{}").is_none());
    }

    #[test]
    fn model_output_is_sanitized() {
        assert_eq!(sanitize_model_output("\"Hello.\""), "Hello.");
        assert_eq!(sanitize_model_output("Cleaned transcript: Hello."), "Hello.");
        assert_eq!(
            sanitize_model_output("```\nHello there.\n```"),
            "Hello there."
        );
        assert_eq!(
            sanitize_model_output("<<<TRANSCRIPT\nHi\nTRANSCRIPT>>>"),
            "Hi"
        );
        assert_eq!(sanitize_model_output("  Hi  "), "Hi");
    }

    #[test]
    fn configured_requires_key_model_and_url() {
        assert!(is_configured("groq", "", "k", "m"));
        assert!(!is_configured("groq", "", "", "m"));
        assert!(!is_configured("groq", "", "k", ""));
        assert!(!is_configured("custom", "", "k", "m"));
    }

    #[test]
    fn default_prompt_is_non_empty() {
        assert!(DEFAULT_PROMPT.len() > 40);
    }

    #[test]
    fn merged_models_never_empty_for_known_provider() {
        let m = merged_models("groq", None, None);
        assert!(m.iter().any(|x| x == "llama-3.3-70b-versatile"));
        let custom = vec!["my-custom-model".to_string()];
        let m = merged_models("groq", Some(&vec!["fetched-model".to_string()]), Some(&custom));
        assert!(m.iter().any(|x| x == "fetched-model"));
        assert!(m.iter().any(|x| x == "my-custom-model"));
        assert!(m.iter().any(|x| x == "llama-3.3-70b-versatile"));
        // Custom provider has no suggestions; custom list still shows.
        let m = merged_models("custom", None, Some(&custom));
        assert_eq!(m, vec!["my-custom-model".to_string()]);
    }
}
