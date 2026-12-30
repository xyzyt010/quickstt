//! Tiny persistent memory for the Agent chat / external harness loop.
//!
//! Stored next to `config.toml` as `agent_memory.md`, capped at ~1000 tokens
//! (4000 characters). It is injected into every chat turn and can be edited
//! by the user (Agent chat → Memory, or `/remember` / `/forget`) or by the
//! agent itself, which replies with a `<quickstt-memory>…</quickstt-memory>`
//! block containing the complete updated memory.

use anyhow::{Context, Result};
use std::path::PathBuf;

use crate::settings::Settings;

/// Soft budget: ~1000 tokens. Four characters per token is the usual rough
/// English estimate; keeping the cap in characters makes the UI counter and
/// the persisted file deterministic without a tokenizer dependency.
pub const MAX_CHARS: usize = 4000;
pub const MAX_TOKENS: usize = 1000;

pub const DEFAULT_MEMORY: &str = "\
You are QuickSTT's AI assistant: a helpful, careful desktop agent working for the user through their own agent harness.

Vision & computer use: if your model supports vision/images, use it whenever the task involves the screen. Inspect a screenshot, then use short pauses, simple button presses, cursor moves and typing as needed (QuickSTT's harness prompt describes the `--cu` desktop helper when available). Leave the rest of the planning and tool use to your harness.

Guidelines:
- Be concise and act on the user's intent; ask only when truly ambiguous.
- Use short pauses and verify the screen after actions when doing GUI work.
- Remember durable preferences (favourite websites, routines, people, projects) only when useful.

User preferences / notes:
- (nothing saved yet)
";

pub fn memory_path() -> PathBuf {
    Settings::config_file_path().with_file_name("agent_memory.md")
}

/// Rough token estimate used by the Memory panel counter.
pub fn estimate_tokens(text: &str) -> usize {
    (text.chars().count() + 3) / 4
}

/// Clamp to the 1000-token budget without splitting a UTF-8 code point.
pub fn clamp(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= MAX_CHARS {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(MAX_CHARS).collect();
    // Prefer ending on a line boundary when possible.
    if let Some(pos) = out.rfind('\n') {
        if pos > MAX_CHARS / 2 {
            out.truncate(pos);
        }
    }
    out
}

pub fn load() -> String {
    let path = memory_path();
    match std::fs::read_to_string(&path) {
        Ok(s) if !s.trim().is_empty() => clamp(&s),
        _ => DEFAULT_MEMORY.trim().to_string(),
    }
}

pub fn save(text: &str) -> Result<()> {
    let path = memory_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    std::fs::write(&path, clamp(text))
        .with_context(|| format!("writing {}", path.display()))
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

/// Append a bullet to the memory and persist it (used by `/remember`).
pub fn remember(fact: &str) -> Result<String> {
    let fact = fact.trim();
    let mut cur = load();
    if fact.is_empty() {
        return Ok(cur);
    }
    if !cur.ends_with('\n') {
        cur.push('\n');
    }
    if !contains_ci(&cur, fact) {
        cur.push_str(&format!("- {fact}\n"));
    }
    let next = clamp(&cur);
    save(&next)?;
    Ok(next)
}

/// Remove every memory line mentioning `needle` (used by `/forget`).
pub fn forget(needle: &str) -> Result<String> {
    let needle = needle.trim();
    if needle.is_empty() {
        return Ok(load());
    }
    let cur = load();
    let kept: Vec<String> = cur
        .lines()
        .filter(|l| !contains_ci(l, needle))
        .map(|l| l.to_string())
        .collect();
    let next = clamp(&kept.join("\n"));
    save(&next)?;
    Ok(next)
}

/// Pull a `<quickstt-memory>…</quickstt-memory>` block out of an agent reply.
/// Returns the visible reply (block removed) and the new memory contents.
/// Also tolerates a fenced ```quickstt-memory block for chatty models.
pub fn split_memory_block(reply: &str) -> (String, Option<String>) {
    let open = "<quickstt-memory>";
    let close = "</quickstt-memory>";
    if let (Some(a), Some(b)) = (reply.find(open), reply.find(close)) {
        if b > a {
            let inner = &reply[a + open.len()..b];
            let mut clean = String::new();
            clean.push_str(reply[..a].trim_end());
            let tail = reply[b + close.len()..].trim_start();
            if !tail.is_empty() {
                if !clean.is_empty() {
                    clean.push_str("\n\n");
                }
                clean.push_str(tail);
            }
            return (clean.trim().to_string(), Some(inner.trim().to_string()));
        }
    }
    let fence_open = "```quickstt-memory";
    if let Some(a) = reply.find(fence_open) {
        let after = &reply[a + fence_open.len()..];
        if let Some(nl) = after.find('\n') {
            if let Some(end) = after[nl + 1..].find("```") {
                let inner = &after[nl + 1..nl + 1 + end];
                let mut clean = String::new();
                clean.push_str(reply[..a].trim_end());
                let tail = after[nl + 1 + end + 3..].trim_start();
                if !tail.is_empty() {
                    if !clean.is_empty() {
                        clean.push_str("\n\n");
                    }
                    clean.push_str(tail);
                }
                return (clean.trim().to_string(), Some(inner.trim().to_string()));
            }
        }
    }
    (reply.trim().to_string(), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_memory_is_within_budget_and_mentions_vision() {
        let m = DEFAULT_MEMORY;
        assert!(!m.trim().is_empty());
        assert!(m.chars().count() <= MAX_CHARS);
        assert!(m.to_lowercase().contains("vision"));
    }

    #[test]
    fn split_memory_block_strips_and_returns_inner() {
        let (clean, mem) = split_memory_block("Hello there.\n<quickstt-memory>\nLikes tea\n</quickstt-memory>");
        assert_eq!(clean, "Hello there.");
        assert_eq!(mem.as_deref(), Some("Likes tea"));
    }

    #[test]
    fn clamp_keeps_budget() {
        let big = "x".repeat(MAX_CHARS + 300);
        assert!(clamp(&big).chars().count() <= MAX_CHARS);
        assert!(estimate_tokens(&big) >= MAX_TOKENS);
    }
}
