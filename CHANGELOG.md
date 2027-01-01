# Changelog

## [2.0.0-alpha.98] — 2027-01-01

### Desktop — Fixed
- **Dictated sentences no longer paste out of order.** Each segment/flush now takes a dispatch sequence number and results are applied to the transcript buffer and history strictly in that order (early finishers wait in a holdback; engine errors complete their slot empty; aborts reset the sequence). Previously every utterance ran on its own thread and appended on completion, so a short final sentence could land — and paste — before the four sentences spoken before it.
- **DotScope silence/speech wave corrected to match OpenCode Android's measured behaviour.** Silent captures (screenshots + whistling video) show a flat centre row of dim grey dots over a faint elliptical unlit grid — no idle wave — while speaking shows a single bright dotted trace at ±4 rows with flat tapered ends and dim neighbours. The previous build inverted this: a rest-helix braid kept waving in silence, and two screen-blended mirrored traces plus a long phosphor trail and full-pitch dots merged into a glowing blob while speaking. Displacement now follows the voice envelope only (silence is exactly flat), the trace is single/carrier+sub-band with crests bounded to the second-outermost rows so it can never leave the pill, the beam is ~1 row wide with a short phosphor head, the unlit grid fades at the ends, and the grid pitch/dot size increased/capped (3.3px pitch, lit dots 0.7× pitch) so bright dots never merge into a bar.

## [2.0.0-alpha.97] — 2026-12-31

### Desktop — Fixed
- **DotScope waveform stays inside the pill.** The recording wave now renders on an 11-row dot grid with generous air inside the 54px pill (5 rows on the 34px side pill), both dual traces are tanh-bounded to the interior rows, and a rounded-capsule alpha mask plus Slint clipping guarantee no dot line can ever leave the pill. Wave amplitude/lane motion was tuned to match OpenCode Android's overlapping dual-wave loops.
- **Right-click pill menu marquee text.** Every PillMenu row and every Microphone/Model flyout row now scrolls horizontally like a TV news ticker while hovered when the label is wider than the row (long model names stay fully readable).
- **History "Delete all" button.** The trash icon is now a properly scaled 20px glyph with explicit alignment/mapping beside the label in both the normal and confirm states.
- **Agent chat typing, paste and stability.** The reply box is properly bound to the window text model, Ctrl+V / Shift+Insert go through an explicit cross-platform clipboard bridge (multi-line), text pastes at the cursor end, Enter sends and Shift+Enter inserts newlines. The box auto-grows with the text (up to a cap) and scrolls with a draggable scrollbar once long. Removed WS_EX_NOACTIVATE from the Agent chat window on Windows so it can take keyboard focus, and bounded rendered transcript/activity content to avoid Slint software-renderer coordinate overflow.

### Desktop — Agent / Harnesses
- **More agent harnesses, fully integrated:** Codex, Claude Code, Gemini and Gemini Antigravity (agy) join OpenCode, Pi agent, OpenBot and custom commands. Each has a searchable model picker with Add-model input, curated or live-fetched model lists (`opencode models`, `pi --list-models`, `codex debug models`, `agy models`), optional binary/workdir/extra-args overrides, auto-approve permissions, and model-aware status text.
- **Streaming activity + tokens.** Harness NDJSON/JSON streams are parsed live into a T3-style collapsible activity timeline: collapsed by default to elapsed time + changing status, expanding to per-row thinking blocks and tool calls (input + output), each row individually expandable. Token input/output/reasoning/cache/cost stats appear in tiny text at the bottom of the Agent chat for non-Needle backends.
- **Loop and stop safeguards.** Repeated identical tool calls (5x), excessive tool calls (>80), timeouts, and Stop/Cancel now terminate the whole harness process tree (SIGKILL group on Unix, taskkill /T /F on Windows), preventing runaway agent loops.
- **Persistent agent memory (~1000 tokens)** stored in `agent_memory.md`, seeded with the QuickSTT assistant identity + vision/computer-use guidance and injected every chat turn. The agent can update it via a hidden `<quickstt-memory>` block; users can edit it in the Agent chat Memory panel or use `/remember`, `/forget`, `/memory`, `/compact`, `/clear`, `/help` commands.
- **Computer-vision loop helper.** Vision-capable harnesses are instructed to use screenshots + simple desktop actions through a new hidden subcommand: `quickstt --cu screenshot <png> | move x y | click x y | rightclick x y | doubleclick x y | key <keys> | type <text> | wait <ms>` (Linux X11 via import/xdotool, Windows via Win32 capture/cursor/SendKeys). The harness does the planning/tool use itself — no custom harness.
- **Agentic settings search.** Search boxes for both the Agentic cleanup model dropdown and the external harness model dropdown filter long model lists directly as you type.

## [2.0.0-alpha.96] — 2026-12-30

### Desktop — Added
- **Telegram TinyASR integration.** Telegram's open-source `tinyasr` Rust engine (Apache-2.0, INT4 Zipformer2, ~30–38 MB per language pack, ~120 MB RAM, CPU-only) is now available as ten selectable language packs: EN/RU/UK, EN/ES/IT/PT, FR/DE, HI/MR/UR, AR, ZH, JA, TA/TE/KN/ML, BN and TR/AZ. A bundled `quickstt-tinyasr` one-shot CLI (built from the pinned upstream revision on Windows x64/ARM64 and Linux x64/ARM64) decompresses the pack, runs built-in Silero VAD + `tinylid` spoken-language ID (or honours an explicit language choice), applies optional `tinypar` paragraph formatting, decodes with configurable beam/threads, and exits after every turn so no model RAM stays resident. Shared VAD/LID/paragraph assets download once on demand.
- **Dual-wave DotScope.** The recording waveform now draws two distinct travelling wave lanes (mirrored traces with independent phase and slight lag) that sit apart in quiet speech and drift together/braid on louder speech, matching OpenCode Android's dual-voice look. The expanded bottom pill is modestly taller (54 px waveform stage in a 240×104 footprint, 224 px wide) with a subtle dark elevated background and thin border instead of pure black.

### Desktop — Fixed
- **One auto-startup checkmark, cross-desktop.** The System Startup card now has a single "Start automatically at logon" toggle (the "Start minimized to system tray" checkbox is gone). It writes the Windows HKCU Run key or a complete XDG autostart entry with GNOME/KDE/XFCE/Cinnamon/MATE keys, checks `Hidden` / `X-GNOME-Autostart-enabled` instead of mere file existence, and masks system-wide `/etc/xdg/autostart` entries when off so the single toggle is authoritative on every desktop.
- **AgentChat & Linux settings** (carried over from the working tree): focusable interactive AgentChat window with a black/white-outlined reply box, Clear button for transcript + LLM/harness context, deterministic Needle 3 identity and media-command handling, forced dark Slint palette, logical-scale reconciliation and unclipped settings layout, and mini pill always-on-top heartbeat.

## [2.0.0-alpha.95] — 2026-12-29

### Android — Play Protect friendly release build
- **Public APK is now the Core variant**: the optional `QuickSttAccessibilityService` (Keyboard Companion) declaration is stripped from the release manifest, just like `build-apk.ps1 -CoreOnly`. Play Protect's enhanced fraud protection auto-blocks internet-sideloaded APKs that declare `BIND_ACCESSIBILITY_SERVICE` ("App blocked to protect your device"), so the previous release could not be installed from GitHub on affected phones. The full Gboard-style keyboard IME, local STT, Cohere 2.0 Nano/2B, floating bubble and cloud APIs are unchanged.
- APK version 2.0.1 (versionCode 16777217) so it installs over 2.0.0.

## [2.0.0-alpha.94] — 2026-12-29

### Android — Full Gboard-style keyboard + Cohere Transcribe 2.0
- **QuickSTT Keyboard (IME)** replaces the compact voice bar: Gboard-style custom keyboard with QWERTY/AZERTY/QWERTZ/QWERTY-Ñ/Greek/Arabic/Devanagari layouts, 16 language entries, number row, long-press accents, glide typing, three-slot suggestions, one-handed mode, spacebar cursor scrub, backspace swipe-delete, emoji/clipboard panels, quick settings menu, 4 themes and 3 heights.
- **In-keyboard Voice panel**: pulsing mic orb driven by real RMS, live waveform, loading arcs, live partial typing (`setComposingText` → `commitText`), ✕ discard, Clean/Verbatim toggle for Cohere 2.0, language picker and model switcher.
- **Cohere Transcribe 2.0 Nano (456M, 319 MB) and 2B (1.34 GB)** added to the downloadable catalog (14 languages, auto-detect, Clean/Verbatim), run through the bundled transcribe.cpp v0.6.0 engine with a persistent `--worker` mode; in-keyboard Speech Models sheet downloads with progress, speed, ETA, cancel, free-space check and per-card errors.
- **New dashboard** (Keyboard setup, Models with Cohere badges, keyboard appearance/language/style settings, History) plus a native **Keyboard Playground** test screen.
- Build: fixed the PowerShell/CI Java source lists (all `java/ai/quickstt/app/*.java`), added Linux `android/build-apk.sh`, JDK 21/build-tools 35 note.


## [2.0.0-alpha.93] — 2026-12-17

### Desktop — Changed
- **Waveform colouring now matches OpenCode's dictation scope exactly.** The dots were painted with a crude four-step palette plus a linear opacity; OpenCode computes every dot's colour and alpha in its shader — a continuous pearl→core-pearl mix on `P²·1.1` (×freshness), a power-curve alpha over a faint unlit grid that fades toward the top/bottom rows, and dimmer, cooler afterglow trails. That per-dot maths is now ported verbatim, so the scope's colour, contrast and glow match the Android app instead of banding.
- **Scope repaints at ~60 fps instead of 20.** OpenCode rasters its scope at ~120 Hz; ours only updated on the 50 ms state poll, which made the motion look steppy beside it. A 16 ms ticker now advances the 240 Hz trace sim and publishes the dot field ~60×/s.

## [2.0.0-alpha.92] — 2026-12-17

### Desktop — Fixed
- **Ctrl+Space no longer flashes "Speak your command…" or closes the pill on quick re-use.** A fast press-and-release can land inside a single 50 ms UI poll tick, so the session was born with `ptt` already false and was mistaken for a *voice* trigger (wakeword/clap) — it showed the coaching hint and obeyed the hands-free silence rules, so the pill seemed to open and instantly shut. Sessions are now classified by their real origin: only wakeword/clap turns get the coaching hint and the silence auto-stop; Ctrl+Space (held or tapped) and the Agentic hotkey never do.

### Desktop — Changed
- **Waveform matches OpenCode's dictation scope exactly, including silence.** OpenCode's scope runs `connected` for the whole turn, so its rest-helix breathes at full amplitude even in silence (a faint braid that never goes completely still). We were decaying that "live" term to zero during speech pauses, dimming the silent braid to 40% and making silence look dead; it now eases to 1 and stays there.
- **Slightly chunkier waveform dots** (~15% bigger, 0.6→0.93× pitch instead of 0.5→0.84×) for more presence, still with a clean gap at 3px pitch.

## [2.0.0-alpha.91] — 2026-12-15

### Desktop — Fixed
- **No more bare "!" — silence alerts are "Silence!" after 15 s.** Pressing Ctrl+Space on a silent/dead mic used to flash a yellow "!" at turn end (and mid-session for saturation). Now: short silent taps show the plain waveform only; 15 s of continuous dead-quiet mid-session (level ≤ 2, any sound resets the clock) shows amber **"Silence!"** (renewing every 4 s while it lasts). Over-driven/clipped input now reads **"Clipped!"** instead of "!" both mid-session and at turn end. The bare exclamation mark never appears anywhere.

## [2.0.0-alpha.90] — 2026-12-14

### Desktop — Changed
- **DotScope subtlety pass.** Alpha.89 copied OpenCode's constants literally, but they are dp values for a ~360dp-wide, ~13-row bar; transplanted onto our 200px × 7-row grid the rest-helix loomed twice too large, the scroll ran ~2× too fast, and there was no dwell smoothing or quiet-calming — hence "too much going on". Now scaled to our geometry: 3px pitch (9 rows, 58 cols at 200px), rest-helix relative to grid half-height × per-trace `live` presence (calms down during speech pauses), delay/reach/brightness distances scaled by width/360, slope-based dwell dimming so strokes read continuous, and smoother 4-step pearl→white whitening. The wave should now sit like OpenCode's: proper subtle waves on speech, near-still faint braid in silence.

## [2.0.0-alpha.89] — 2026-12-14

### Desktop — Changed / Fixed
- **DotScope waveform is now an exact copy of OpenCode's** (anomalyco/opencode-mobile): two mirrored traces (level and 85%), their exact −48…−12 dBFS level window (room noise below −48 dBFS reads zero — that floor, not a VAD gate, is OpenCode's noise immunity), restored geometry constants (0.55 helix / 0.7 spread amplitudes, 430 pt/s scroll, 5.5 s breath), pearl→white core whitening with signal-grown dots and a faint unlit grid at rest.
- **Stop square moved to the mini island.** The separate smaller pill beside the status pill now always shows — mic icon when idle, square stop (tap = turn transcription off) while recording/transcribing, on the bottom and both side docks. The status pill no longer drops into the mic slot at the bottom dock.
- **Expanded-mini pill is back for transcribing**: the status pill shrink-wraps the "Transcribing…" label again instead of holding the 200px recording width.
- **Fixed: pill expand/collapse loop at screen edges (Mint).** The hover stay-rect shrank from a +12px trigger margin to +1px when expanded, so a cursor parked in the last pixel columns at the right/left/bottom edge fell outside the expanded rect and the pill oscillated every ~0.5 s. Hover margin is now a uniform 12 in every state (stay-rect ⊇ trigger-rect invariant on all docks).

## [2.0.0-alpha.88] — 2026-12-14

### Desktop — Fixed
- **GPU pack extraction works on .deb installs.** The pack targeted the root-owned `/usr/lib/quickstt/tools` (exe in `/usr/bin`), which a normal user can't write — and the ancestor-walk resolver missed the deb layout entirely. Extraction now mirrors engine detection (deb `<prefix>/lib/quickstt/tools`, portable `tools/`, absolute deb path, dev ancestors), falls back to a user-writable `models/runtimes/gpu-tools` mirror when the real tools dir isn't writable, and the QVAC loader searches that mirror via `LD_LIBRARY_PATH`. Presence checks (`pack_installed`, Vulkan downgrade) honor both locations.
- **Windows GPU pack gains QVAC Vulkan.** CI now fetches the pinned LunarG Windows SDK so the QVAC engine builds with Vulkan, and stages `ggml-vulkan.dll` for the local pack merge — TranscribePsy2 can finally run on GPU on Windows too, not just CPU-fallback.

## [2.0.0-alpha.87] — 2026-12-14

### Desktop — Fixed
- **Linux GPU pack: last missing build dependency installed.** Alpha.86's SDK `glslc` got ggml through `find_package(Vulkan)`, but configure then failed on `SPIRV-Headers` (ggml-vulkan's other hard `find_package(... REQUIRED)`), so the pack still shipped empty. CI now also installs Ubuntu jammy's `spirv-headers` package, and extracts the SDK's 1.4 headers too (jammy's 1.3.204 headers lack the `VK_EXT_device_fault`/pipeline-robustness symbols this ggml expects — configure passed, compilation didn't). With SDK headers + `glslc` + SPIRV-Headers all present, the QVAC Vulkan build completes and `libggml-vulkan.so` lands in the on-demand Linux GPU pack.

## [2.0.0-alpha.86] — 2026-12-14

### Desktop — Fixed
- **Linux GPU pack now contains a real `libggml-vulkan.so`.** The alpha.85 attempt (apt `glslc`) failed because Ubuntu 22.04 has no such package; CI now fetches the pinned LunarG Vulkan SDK 1.4.328.1 and puts its `glslc` on PATH (preferred over glslangValidator as ggml's shader gen tool), so the QVAC Vulkan configure succeeds instead of silently falling back to CPU. Psy2 models on Linux x86_64 with a GPU can now actually use Vulkan via the on-demand pack.

## [2.0.0-alpha.85] — 2026-12-13

### Desktop — Fixed
- **Linux GPU pack actually contains the Vulkan library.** Alpha.84's CI silently fell back to a CPU ggml build (`find_package(Vulkan)` needs `glslc`, which the runner lacked), so `quickstt-desktop-v2.0.0-alpha.84-gpu-linux-x86_64.zip` published empty. CI now installs `glslc` before the QVAC build, and the app verifies the extracted libraries exist before reporting success — a bad pack now shows an honest error instead of "installed".

## [2.0.0-alpha.84] — 2026-12-13

### Desktop — Changed
- **GPU libraries are no longer bundled.** The Vulkan (ggml) and DirectML DLLs (~59 MB) were removed from the setup/portable/Linux payloads — along with a duplicate 21.8 MB parakeet engine and a stray onnxruntime.dll that rode a wildcard — so installs are ~72 MB smaller and CPU-only machines carry nothing they can't use. When a GPU with a Vulkan loader is detected, Settings → Speech Models → Model parameters offers the version-matched GPU runtime pack for one-click download beside the engines; until then (or if declined) engines run on CPU. The Parakeet engine now retries on CPU when DirectML is absent instead of failing to load, and QVAC/transcribe-cli downgrade a Vulkan request to CPU when the pack isn't installed instead of erroring. Linux QVAC's `libggml-vulkan.so` moved into the same on-demand pack (it was leaking into the .deb/AppImage).

## [2.0.0-alpha.83] — 2026-12-13

### Desktop — Added
- **Interactive agent chat window.** Voice commands (Ctrl+Alt+Space / agent wakeword) now open a larger chat panel by the pill showing "You said" and the agent's filtered reply, with a thinking state while it works. The header carries a speaker toggle (slashed speaker icon while muted — answers still show/paste, TTS stays silent) and a proper close button. A reply box at the bottom continues the conversation (harness backends receive the recent transcript as context), and Cancel stops the in-flight query — the harness subprocess is killed, late replies are dropped by turn generation, and no stale text is pasted/spoken. The panel also opens from the Agentic tab ("Agent chat" button).
- **Linux ARM64 tarball now built on the maintainer ARM64 VM** instead of the GitHub ARM runner (whose artifact upload hung 80 minutes on alpha.82); GitHub keeps the Windows ARM64 portable, Linux x86_64, and Windows x86_64 jobs.

## [2.0.0-alpha.82] — 2026-12-12

### Desktop — Added
- **Per-model parameter dropdown for every local and API model.** The Model parameters card is now a proper collapsible dropdown for the selected model (with an honest "no tunable parameters" row for fixed engines). API models gained real knobs beyond the key: Groq/OpenAI word-timestamps toggle, Deepgram punctuate + smart-format toggles — all defaulted to the most advantageous setting. **Cohere Transcribe models gained their native Transcript style toggle (Clean/Verbatim)**, defaulting to Clean, wired to the engine's `--style` flag.
- **Timestamp-based recording metadata + synced word highlight.** History rows now store the producing model and per-word timings (from transcribe-cli word timestamps, Groq/OpenAI verbose JSON, or Deepgram words). Each recording shows its full timestamp and model; during playback the current word is underlined, sung words brighten, upcoming words dim, and the transcript auto-follows the playhead (proportional estimate when an engine reports no timings). The transcript pane is capped at five lines with a discreet thin scrollbar that only appears when the text actually overflows.
- **External harness: toggle + live model selection.** Agentic tab gains a master "Use external harness" toggle; the model dropdown is now filled live from the harness itself (`opencode models`, `pi --list-models`, OpenBot agents) with a Refresh button. The workdir is pre-filled with a sensible default (your home folder) and stays editable. The unnecessary Agent and Binary fields are gone for built-in harnesses (binary only remains for Custom commands). Harnesses are instructed to answer very briefly for speech, and spoken replies are cut to super-short length.
- **Agentic credential polish.** When a Groq/OpenAI key is inherited from Speech Models, it is now pre-filled (masked) into the Agentic key field alongside its source note, and the provider's base URL is shown filled in — fixed and locked for built-in providers, editable only for Custom. Every API-key field (Agentic, Speech Models parameters, catalog Connect) gains a proper eye show/hide toggle.

### Desktop — Fixed / Improved
- **Native-cleanup models skip the extra filler model.** Cohere (Clean style removes fillers inside the engine) now disables the local disfluency-cleanup controls and bypasses that post-pass entirely.
- **Smoother scrolling everywhere.** Scroll positions now ease over 170 ms instead of teleporting per wheel notch (thumb dragging stays 1:1), and scrollbars are thinner, dimmer at rest, and hidden entirely when the content fits.
- **Waveform animation.** The DotScope trace is flatter and flows more like a traveling wave (reduced vertical excursion, faster carrier/flow), while keeping the brighter dots.
- **Recordings toolbar icons.** Trash icons (delete-all, delete-selected, per-row, menu) are now font glyphs — perfectly centered and consistently scaled at any size.

## [2.0.0-alpha.81] — 2026-12-12

### Desktop — Fixed
- **Stuck "Transcribing…" resolved.** Three separate latches could wedge the pill on the spinner forever: (1) a hung background cleanup worker held the pill in phase 2 while the old watchdog only aborted the core transcribe — it could never clear the cleanup latch; a dedicated 25 s cleanup-only fuse now abandons the cleanup (raw text is delivered), discards the zombie worker's late result via a generation guard, and kills the worker. (2) The watchdog's PID lookups locked the very session mutexes a hung worker holds, so the watchdog blocked on the hang it was meant to clear — worker PIDs are now kept in a lock-free registry, and the general fuse (120 s) kills every registered worker. (3) One-shot engines (whisper-cli, transcribe-cli, QVAC, sherpa, LFM3, Whistle, Vosk, DeepFilter) ran with `Command::output()` and no deadline; they now run bounded by audio length and are killed on expiry, and an epoch guard drops results from aborted turns instead of pasting stale text later.
- **Intermittent Ctrl+Space fixed.** In toggle mode a press while the previous turn was still transcribing (mic already closed) was misread as "stop", so the press did nothing and a second press was needed — a toggle press now stops only a session that is actually capturing. A lost key-release event latched the hotkey's key-down flag forever (every later press swallowed as autorepeat until restart); the latch is now reconciled against the physical key state. Hotkey command sends also retry briefly instead of being dropped when the command channel is momentarily full.

### Desktop — Improved
- **DotScope waveform is much more visible**: larger dots (2.7 px on a 4 px pitch, up from 1.9 px on 3.5 px), brighter rendering, a full-width (200 px) recording pill, and a lower quiet gate with a gain curve so quiet speech no longer flat-lines the trace.
- **Pill during dictation**: the red mic capsule is gone while recording/transcribing — the square stop button in the status pill is now the only stop control (it also aborts an in-flight transcription), and the pill no longer shrinks to a smaller size while transcribing.

## [2.0.0-alpha.80] — 2026-12-11

### Desktop — Added
- **DotScope waveform in the expanded pill** — the recording view is now a faithful port of OpenCode Android's LED dot-matrix dictation scope (`DotScopeSimulation`): a helical voice trace simulated at 240 Hz in Rust (envelope/amplitude springs, glow, synthetic sub-bands, history ring) and rasterized onto a 3.5 px dot grid with head/tail decay trails and edge fade, plus the mobile bar's stop button (dark circle + white square). The recording pill widens to ~196 px to give it a proper stage.
- **External agent harness for voice commands** (Agentic tab → "External agent"): route Ctrl+Alt+Space / agent-wakeword commands to your own **OpenCode** (`opencode run`), **Pi agent** (`pi --mode json`), **OpenBot** (nightly-labs local scripts API) or any custom CLI instead of building everything in-app. The binary is auto-detected on PATH/common install dirs (or set explicitly), with workdir / model / agent / extra-args fields and a Test button. Answers are spoken via Pocket TTS and can optionally be pasted verbatim ("Speak + paste"). Built-in Needle 3 stays the fallback when the harness is missing; dictation cleanup is unchanged. Harnesses are detected, never bundled — your installs, your auth, your models.
- **QVAC TranscribePsy2 speech models** (Tether QVAC): **TranscribePsy2 0.6B** (627M, 25 European languages) and **TranscribePsy2 250M EU-sub** (254M, 8 languages), as downloadable GGUF cards with int4–int8 weights (Q4_0 default … Q8_0) and the Runtime dropdown (Auto/CPU/Vulkan). These use QVAC's own parakeet GGUF dialect, so they run on the bundled QVAC `parakeet` engine (`tools/qvac_parakeet`, built in CI for the Linux/Windows releases; the Windows setup engine is the CPU build). Verified end-to-end on a reference clip.

### Desktop — Fixed
- **Settings adherence, made uniform across models**: explicit Threads/Ctx overrides now route to transcribe-cli on every transcribe.cpp family (**Cohere Nano/2B, Nemotron, Canary**, Qwen3, Parakeet Unified, SenseVoice-GGUF, Whisper-GGUF) — the Handy launcher ignores argv, so saved thread choices previously had no effect in Auto mode there. Switching a model's Weights quant now reloads the resident worker instead of silently keeping the old file loaded. Idle auto-offload already terminated the shared worker (Cohere included); it still does. One-shot CLI families (Whisper, LFM3, Whistle, Sherpa, QVAC) already honoured their knobs per turn.
- **Identifiable worker processes**: resident STT workers now ship as `quickstt-stt-worker.exe` (ex-`nemotron_engine`), `quickstt-parakeet-engine` and `quickstt-qvac-parakeet`, so their RAM in Task Manager is clearly QuickSTT's (old names still probed as fallbacks; quit-cleanup sweeps both).
- **Ctrl+Space yellow "!" on empty turns**: the hotkey handler busy-waited up to 400 ms for the wakeword engine to stop *before* opening the microphone, swallowing speech onsets (the mic-icon path never waited, so it never showed this). Start now fires immediately (wakeword stop is async), and session start resets the mic-health state so a stale verdict from the previous turn can't fire the turn-end alert.
- **Stale autostart on Windows**: a legacy autostart entry pointed QuickSTT at an old alpha.18 binary left in the repo root, so login relaunched that ancient build. The entry now points at the installed app and the stray binary is gone.

## [2.0.0-alpha.79] — 2026-12-11

### Desktop — Added
- **Whisper Small (GGUF, 242M)** — the other ~250M-class model, now alongside SenseVoice-Small in the catalog: OpenAI Whisper Small via the transcribe.cpp v0.6.0 engine (Handy GGUF port), 99 languages with in-model detection. Same proven wiring as the other GGUF cards: int4–int8 weights (Q4_K_M 164 MB default … Q8_0 257 MB) and the Runtime dropdown (Auto/CPU/Vulkan) — one file runs on GPU or CPU.

## [2.0.0-alpha.78] — 2026-12-11

### Desktop — Added
- **Parakeet Unified EN 0.6B (GGUF)** and **SenseVoice-Small (GGUF, 234M)** — two new local downloadable models on the transcribe.cpp v0.6.0 engine, each with int4–int8 weights (Q4_K_M default: 455 MB / 139 MB) and the Runtime dropdown (Auto/CPU/Vulkan): one file runs on GPU or CPU. Parakeet Unified is English-only and very fast; SenseVoice-Small covers ZH/EN/JA/KO/Yue with in-model language detection.

### Desktop — Fixed / Improved
- **Cohere Transcribe runtime clarified and honoured.** `nemotron_engine.exe` is only Handy's launcher name: it loads `transcribe.dll` (transcribe.cpp v0.6.0), which dispatches by GGUF architecture — Cohere runs its own `cohere_v2` handler inside that engine; there is no separate Cohere binary upstream. Logs now say "transcribe.cpp worker" with the exact binary and GGUF used. Two real issues fixed: (1) the Runtime dropdown was ignored by the persistent worker (the launcher ignores argv entirely) — an explicit CPU/Vulkan choice now routes to the one-shot CLI that parses `--backend`, while Auto keeps the fast persistent worker; (2) transcribe.cpp models used a static 4 threads by default — they now use machine parallelism (2–8) unless you set Threads yourself. Warm Cohere turns measured 0.4–1.7 s; the first turn includes model load.
- **Download progress bars animate smoothly.** The white fill now tweens (280 ms ease-out) between percentage updates instead of jumping in steps, on every download bar (model, cleanup engine, assistant, TTS engine/voice).

## [2.0.0-alpha.77] — 2026-12-10

### Desktop — Fixed
- **The pill reliably appears on Show and stays on top.** Tray Show/Hide used to decide from Slint's `is_visible()`, which can disagree with the real window (native-hidden, buried under other windows, or left on a disconnected monitor after a display change) — so the first click often "hid" an already-invisible pill and it took two or more clicks to get it back. The toggle now decides from persisted intent (`widget_visible` + Hide state); on show, the native window is verified (actually visible, intersecting a monitor, TOPMOST) and repaired when winit left it hidden or off-screen; a periodic Windows repair — previously a no-op — keeps it mapped and on a real display. The menu's **Show Widget** also cancels the Hide state now (previously the visibility poll re-hid the pill within a tick).
- **Tray menus have exactly three options** — Settings / Show-Hide Widget / Quit (Windows native menu, Linux SNI menu, Slint tray menu). The separate **Hide** entry was removed; Show/Hide already covers both directions.
- **Quiet-room microphones no longer read as dead.** Intel SST-style DSP noise suppression gates silence to exact digital zeros, which tripped the dead-mic verdict (1.3 s window) constantly: wakewords paused, foreground chunks were dropped, the pill flashed "!" at every session, and a buffered utterance could be discarded because trailing silence made the input look dead at flush time. Dead now requires ~4 s of sustained exact zeros; transcription gates apply only to saturated (railed) garbage — a dead verdict from trailing silence never discards captured speech — and the live "!" alarm fires only for saturation (a truly silent turn still gets "!" when it ends).

## [2.0.0-alpha.76] — 2026-12-09

### Desktop — Added
- **"Play <title> on Simplex" in Agentic mode.** Simplex (simplex.yellod.dpdns.org) is now a media platform next to YouTube and Spotify. The assistant searches the site's catalog over HTTPS, ranks the hits against what you asked (exact title first, then prefix, then popularity), and opens the site's own `/watch` page so playback runs in its official player. With "show options" you get the top three to pick from; if nothing matches (or the site is unreachable) it opens the search page instead. Spoken aliases like "simple x" are understood, and `simplex` was added to the local intent schema.

## [2.0.0-alpha.75] — 2026-12-09

### Desktop — Fixed
- **Cohere Transcribe 2.0 (2B) and 2.0 Nano actually work now.** The engine the app shipped was an older transcribe.cpp build that only knew the original Cohere architecture (`cohere_asr`); the Handy Cohere **2.0** weights declare `general.architecture = "cohere_v2"`, so every load failed with *"unsupported architecture"* and the model silently produced nothing (it looked "downloaded and done" but never transcribed). The bundled engine is now **transcribe.cpp v0.6.0**, which adds `cohere_v2`. Verified end-to-end locally: Cohere 2.0 Nano loads and returns *"Ask not what your country can do for you…"*. CI pins the same v0.6.0 tag for the Linux/ARM64 builds.
- **You can type in the Models search box (and every other text field in Settings) again.** The alpha.72 scroller wrapped the page in a `Flickable` with `interactive: true`, and Slint's `Flickable` intercepts pointer events *before any child* — so a `LineEdit` never received the click, never took keyboard focus and could not be typed into (buttons kept working, which is why only text fields broke). The scroller now sets `interactive: false`, exactly like Slint's own `ScrollView`. Wheel scrolling and the draggable scrollbar are unchanged.
- **The Speech Models section tells the truth about the active model.** After a restart the provider filter was not restored from the saved selection, so the Model dropdown listed *local* models (and claimed index 0) while the parameters and the active card still belonged to a cloud model — the "a local model still shows the Groq API key" report. The provider is now derived from the actually-selected model, and the "Active model" card shows the active model's name.
- **The pill no longer shows amber prose when the mic is silent.** "No audio from the mic" / "Silent!" / "Mic input is over-driven…" are gone; any silent or unusable input now shows a bare **!**. The actionable detail stays in the log.

### Desktop — Added
- **Agentic cleanup (new Settings tab).** Finished transcripts can be post-processed by a cloud LLM — fillers, false starts, repeats, self-corrections and punctuation — the same job the local filter models do, done by a much larger model. Nothing is downloaded.
  - **Providers:** Groq, OpenAI, Anthropic (Claude), Google Gemini, DeepSeek, Mistral, OpenRouter, Together, Fireworks, Cerebras, xAI (Grok) and a Custom base URL. **Groq/OpenAI API keys are reused automatically** from Speech Models — paste the key once.
  - **Models are fetched** from the provider's `/models` endpoint (Fetch models); when a provider has none you can **add a model id manually**.
  - The system **instruction** is editable (with a sensible default) and always asks the model to reply with the cleaned text only.
  - Filtering runs entirely off the UI thread; if the provider fails or is slow, the local filter (when downloaded) is used, else the raw text — a turn is never lost.

## [2.0.0-alpha.74] — 2026-12-08

### Desktop — Fixed
- **The settings sections stopped scrolling (regression from alpha.72).** The new scroller wrapped the page in an event overlay whose height collapsed to the viewport, so the Flickable saw no overflowing content and never scrolled. The content is directly under the Flickable again (automatic viewport height), and the real always-visible scrollbar is kept: draggable thumb, track-click jump, wheel over the strip. Wheel scrolling is native again — Slint intercepts wheel events inside a Flickable before any child, so an app-side speed multiplier cannot work on this Slint version.
- **"Hide for 1 hour" is now "Hide", with no time limit**, in every menu (pill right-click, Slint tray menu, Linux SNI, native Windows tray menu). The pill stays hidden until you show it again: clicking the tray icon toggles it (Windows single-click after the double-click debounce; Linux SNI Activate), as does Show/Hide Widget in the tray menu. A push-to-talk session may still pop the pill transiently and hides it again afterwards.

## [2.0.0-alpha.73] — 2026-12-08

### Desktop — Added
- **Cohere Transcribe 2.0 (2B) and Cohere Transcribe 2.0 Nano (450M)** on the transcribe.cpp worker: 14 languages with in-model language detection, word timestamps, verbatim/clean transcript styles (Apache-2.0, GGUF port by Handy). Each model is one card with two dropdowns:
  - **Weights (int4–int8)** — Q4_K_M (int4, default) / Q5_K_M / Q6_K / Q8_0 (int8). The choice picks the downloaded GGUF; GPU and CPU run the SAME weights file, so there is no separate GPU download.
  - **Runtime** — Auto (engine picks GPU when its build has the backend, else CPU) / CPU / Vulkan (passed as `--backend` where the engine CLI accepts it).
- Runtime availability is a build property, not a model property: **Vulkan GPU** ships in the Windows x64 installer (`ggml-vulkan.dll`); the Windows portable zip, Windows ARM64, and Linux x64/ARM64 builds are CPU-only. CUDA, ROCm and Metal backends are not built by this project at all.

## [2.0.0-alpha.72] — 2026-12-07

### Desktop — Fixed
- **Wakewords on Linux (Mint) — root cause found and hardened.** The wakeword pipeline itself is sound: a simulated live Linux path (44.1 kHz stereo → conditioner/decimation → heads) scores 0.998 and triggers, now locked in as a regression test. The real Mint failure was gain staging destroying the waveform before it reached the heads — recorded utterances measured RMS 0.40 FS with crest factor 2.1 (square-wave speech, which scores 0.000 at any threshold) — while the digital source-volume reduction hid the clipping from the rail detector, so wakewords silently never fired. The conditioner now detects flattened waveforms by window crest factor, reports the input saturated, and names the exact fix (lower the *hardware* capture gain too; digital volume cannot undo ADC clipping). CI now runs the wakeword-feature test suite — it previously ran with default features, so none of those tests (including the conditioner and capture-classifier tests, two of which had silently rotted) ever executed; both are fixed.
- **Scrolling is fast and smooth everywhere.** New shared `FastScroller` (settings page, history transcripts, dropdown lists, text board) replaces the 60px-per-notch wheel crawl with multiplied wheel steps glided by an exponential timer, hand drag-pan with release glide, and a real always-visible scrollbar — thumb sized to the visible fraction (min 24px so it stays grabbable on huge pages), auto-compressing (thin at rest, widening on hover/drag), draggable with track-click jump. The microphone/model flyout wheel step over its scrollbar strip is multiplied too.
- **Collapsed pill outline is smooth at 1x.** The mini bar's single stark 1px border at fractional offsets (the stair-stepped white edge on small screens) is replaced by two layered, pixel-snapped outlines — a soft outer capsule plus a bordered black core — giving two gentle antialiasing steps instead of one harsh one, at exactly the same footprint.

## [2.0.0-alpha.71] — 2026-12-07

### Desktop — Fixed
- **The submenu scrollbar was decoration, not a scrollbar.** The thumb was placed from `scroll_pos / max_scroll`, but the Flickable's offset is stored *negative* (`-scroll_pos`), so the fraction was always clamped to 0 and the thumb never left the top — while the list could already be scrolled. The thumb is now derived directly from the Flickable's live offset, so it shows the true position; it can be **dragged**, the track jumps to the clicked spot and keeps dragging, and the wheel works over the strip.
- **Microphone/Model lists now open at the selected item.** Long lists (30 mics, 40 models) were capped at 9 rows and always opened at the top, hiding the active entry below the fold. Opening now centres the active row (clamped at both ends, so the last row is fully visible) on every open, including reopening the same menu.
- **Dragging the scrollbar no longer dismisses the submenu.** While the thumb is held the pointer grab counts as inside the menu cluster, so an overshoot past the panel edge is not a "leave".

### Desktop — Changed
- **Linux Mint "mic over-driven" fixed at the source**: two boosts were stacked on the capture chain — the PulseAudio source at 103 %, and worse, QuickSTT's own capture **stream at 153 % (+11 dB)**, which WirePlumber re-applied every time capture reopened. That is why lowering the device volume only helped until the next stream open. The source is now 50 % (net −18 dB), the app stream is 100 %, and WirePlumber's saved state records the new value. Live level went from a railed RMS ≈ 0.4 / peak ≈ 26 k to RMS ≈ 0.09 / peak ≈ 10 k, and the app is restarted cleanly against it.

## [2.0.0-alpha.70] — 2026-12-06

### Desktop — Fixed
- **After a push-to-talk release the pill sometimes never compressed back, and the text only appeared after pressing Ctrl+Space again.** Root cause found in the log: the release and the capture teardown are two different threads, and the teardown can lag the transcript by hundreds of ms. When the transcript landed while the stream was still open, apply_recognized_text set the mode back to **Recording** ("Listening..."), and close_audio's fix-up only ran if mode == Transcribing — so the app was left **stranded in Recording with the mic closed**: the pill kept its red mic and recording bars forever, the turn was never delivered (settled requires a non-live session), and only the next Ctrl+Space press un-wedged it. It was intermittent because it needs that one specific interleaving, and persistent once it hit because nothing could clear it.
  - The core now settles the turn whenever the capture is down and nothing is pending — Recording *or* Transcribing, since neither can be legitimate with the mic closed.
  - The UI self-heals the same state (400 ms of mode == Recording with the capture closed and nothing held — or the physical keys up), so any other path that strands it recovers without user intervention.
- **pending_transcribes could wedge permanently**: both transcribe threads report their result with try_send, and a full command channel (a slow handler stalling the loop) silently dropped the message — and with it the decrement. The turn then stayed "Transcribing…" forever. The result is now applied directly in the worker when the send fails, so the counter and the turn always complete.

## [2.0.0-alpha.69] — 2026-12-05

### Desktop — Fixed
- **Railed/dead mic gate backstopped at the engine call**: the chunk-level gate has a ~160 ms warm-up (the conditioner needs a couple of 80 ms frames before its verdict is meaningful), and one segment could slip out inside that window and be transcribed into a hallucinated turn. Both engine-call sites (the segmenter's UtteranceComplete and the release flush) now refuse the engine outright while the input is railed or dead, so the noise wall can no longer reach transcription from any timing.
- Saturation warm-up halved (4 chunks → 2), so the verdict lands sooner.

## [2.0.0-alpha.68] — 2026-12-05

### Desktop — Fixed
- **A broken mic can no longer type garbage (Mint over-driven input)**: that machine capture level sits at the digital rail (RMS ~0.4, peak ~25k, VAD reporting speech every frame). The wakeword/clap path already refused to trigger on such a signal; the foreground dictation path did not, so every push-to-talk handed the engine a **wall of noise** and typed a full hallucinated turn (observed: "This is his place. I'm going to miss you. I'm going to miss you." twice, from pure noise). AudioCaptureManager now publishes the live input health and process_audio_chunk refuses to segment or transcribe while it is railed or dead, so the engine is never fed a noise wall.
- **The pill says why instead of typing nothing**: a session on an unusable input now alerts *"Mic over-driven — lower the input gain"* (Linux: pactl set-source-volume <source> 50% / amixer -c 0 set Capture 20%; Windows: Settings → Sound → Input) or *"No audio from the mic"*, live and at turn end, instead of the generic "Silent!".

## [2.0.0-alpha.67] — 2026-12-05

### Desktop — Fixed (Linux Mint pill)
- **The pill did not expand properly** (it started to open and snapped shut again). The Mint log showed the exact sequence: `dbg hover=true` → `ui: expand glide start` → `dbg hover=false` → `ui: collapse glide start` — one tick of "not hovering" preempted a fresh 460 ms morph, so the pill flickered instead of opening. Two design flaws caused it: a **failed X pointer round-trip was read as the cursor having left** (`None => false`), and the leave check only waited 60 ms. Now a failed query reuses the last good cursor position for 250 ms, and the collapse requires a *stable* absence of 160 ms (3 poll ticks). The expand side is untouched — it still opens instantly.
- **The pill sometimes did not close properly**: a still-visible flyout (submenu) no longer lets the pill collapse out from under it — a live menu OR flyout counts as "keep the pill open", so a submenu can never float over a collapsed pill.
- The hover state machine is now three pure functions (`want_expand` / `may_collapse` / `hover_leave_anchor` / `pointer_hover`), so the flapping is covered by unit tests instead of only by a real cursor: the exact observed Mint sequence must leave the pill open, and a genuine steady leave must close it.

## [2.0.0-alpha.66] — 2026-12-05

### Desktop — Fixed
- **Push-to-talk did not obey the setting (transcription "didn't close", behaved like toggle)** — one root cause, three symptoms. `AudioControlCommand::Close` was treated as a **no-op when the mic was already down**, but `StopListening` sets `closing_audio = true` *before* sending it — and only `close_audio()` ever cleared that flag. So after a stop raced an already-closed stream (a double stop, a silence auto-close, a stop in the assistant tail) `closing_audio` stayed latched **true forever**, and the UI's "transcribing" state includes it. That latched tail is what kept the pill wide open with a red mic and a dead "Transcribing…" long after the release — exactly the "it keeps listening after I let go" report. It is also what masked the next turn's start from the poll, so the previous turn's auto-stop timers stayed pointed at the new one. The idle `Close` branch now settles the flags (`mic_open`, `closing_audio`, and `Transcribing…` → `Ready` when nothing is in flight).
- **`StopListening` flipped a settled turn back to "Transcribing…"**: the old `if pending > 0 || closing_audio` branch was *always* true (the flag is set two lines above), so a stop re-armed a spinner the UI could catch and re-expand the pill with. Only genuinely in-flight work may hold the turn now; `close_audio()` — the only place that knows whether the flush produced real work — sets the final state.
- **Missed session start (stale auto-stop timers, phantom "session start")**: a turn's start was detected from the rendered `was_live` edge. When the previous turn's "Transcribing…" tail was still latched, the flip never happened, so the new turn inherited the old one's silence clock — and "auto-close on silence" fired *inside a held push-to-talk session*, cutting the user off mid-hold. The core now carries a `session_seq` generation counter bumped on every real start (PTT, Agentic PTT, wakeword, clap) and the UI triggers the turn's birth from that or the liveness flip.
- **Auto-close rules no longer latch at birth**: `sess_triggered` is recomputed every tick as `!ptt && !mic_on`, so a held push-to-talk session can never be treated as a triggered (auto-closing) turn again.
- **Stale press repair**: a latched PTT/mic press with nothing behind it (capture failed to open, a lost Released event while the core was idle) kept the pill expanded with a dead red mic forever. When the physical keys are up and the core is idle for 300 ms the latch is dropped, so the pill collapses and the mic icon matches the app.

### Desktop — Changed
- **Wakeword + VAD sensitivity now default to 100%** (were 50). The OWW heads ship calibrated thresholds and a 100 default never misses a wakeword; VAD at 100 keeps quiet talkers' syllables. Stored settings are untouched — only the default for a fresh profile.
- **Sub-menu scrollbar is always visible**: a faint edge track plus a readable thumb at the live scroll position, both widening and brightening when the pointer reaches the right edge. A long list can no longer look like a complete one.

## [2.0.0-alpha.65] — 2026-12-03

### Desktop — Fixed
- **Silent exit a few seconds after launch (auto-offload crash)**: `PocketTtsRuntime` declared the ONNX Runtime bindings **first**, and Rust drops struct fields in declaration order — so every unload (idle auto-offload, or switching speaker) released the ORT **environment and memory-info before the four sessions**. Calling `ReleaseSession` against a destroyed environment is an access violation, so the process vanished with no dialog ~5 s after start (the first idle offload), even with the UI untouched. The runtime bindings are now dropped **last**; Pocket TTS/Needle 3 offload cleanly and reload on the next command.
- Also confirms the alpha.64 download/voice work on Windows: logs show `Pocket TTS loaded cleanly (voice=eve)` and `Needle 3 initialized` before the crash, so only the unload path was at fault.

## [2.0.0-alpha.64] — 2026-12-03

### Desktop — Fixed
- **Pocket TTS / Needle 3 runtime downloads on every OS**: the shared downloader no longer deletes its own `.part` file. `dest.with_extension("part")` returned the SAME path when the destination already ended in `.part` (`cactus_runtime.whl.part`, `ort.zip.part`), so the code deleted the fresh download and then failed the rename — the 125 MB TTS weights landed on Linux Mint but `libcactus.so` / `libonnxruntime.so` never did. Downloads now stream to `<dest>.part`, rename atomically and have no whole-file timeout.
- **Dead ONNX Runtime URLs replaced**: `microsoft/onnxruntime` release assets return HTTP 404 on every platform (the repo is gone). Pocket TTS now fetches the official shared library from `csukuangfj/onnxruntime-libs` — **glibc 2.17** builds for Linux x64/ARM64 (works on any distro) and the official DLL archives for Windows x64/ARM64 — with a `.zip`/`.tar.bz2` fallback list.
- **Windows microphone list**: the Linux-only ALSA/PipeWire allowlist no longer runs on WASAPI. It silently dropped every endpoint whose name lacked "mic"/"array"/"analog" (e.g. "Headset (Hands-Free AG Audio)"), which is why Windows showed only "System default". Windows/macOS now enumerate all real capture devices with a plain non-mic blacklist; Linux keeps its monitor/loopback filtering.
- **Linux Mint right-click menu position**: the pill menu, submenu flyout and tray menu re-apply their geometry after the X11 override-redirect remap. `set_position()` before the first map is a no-op on X11, so the menu opened centred on Mint; it now opens anchored to the pill/cursor exactly like Windows.

### Desktop — Added & Improved
- **Pocket TTS split into engine + voice**: "Download Pocket TTS" fetches the ~125 MB ONNX engine with a real 0-100% progress bar; a speaker dropdown lists all 27 official voices and "Download Voice" fetches only the selected speaker embedding (~4-8 MB), also with a 0-100% bar. Eve stays the default. Selection persists (`ttsVoice`).
- **Needle 3 download progress**: explicit 0-100% progress bar in the Agentic section (model 0-80%, Cactus runtime 82-95%).
- **Long menu lists scroll**: Microphone/Model submenus are capped at 9 rows (~1.3x the 264px menu), scroll with the wheel/drag, and show a thin edge scrollbar — a 2px faint position line when idle that grows into a 5px thumb while the pointer is over the edge.
- **"Active" marker fixed**: the submenu marker is now the full word "Active" in subtle grey (no longer clipped to "activ").
- **One onboard/offload contract**: Needle 3 and Pocket TTS release their RAM on the same idle auto-offload as the STT engines and reload on the next command/reply.

## [2.0.0-alpha.63] — 2026-12-02

### Desktop — Fixed
- **Linux `whisper-cli` portability**: added `-DGGML_NATIVE=OFF` to the Linux x86_64 `whisper.cpp` CMake build in `release-desktop.yml` so release binaries no longer emit AVX-512 `%zmm` instructions (`SIGILL` / `Illegal instruction` on non-AVX-512 CPUs such as Intel 8th-gen i5-8250U).
- **Empty-flush Transcribing hang (`close_audio`)**: reset `AppMode::Transcribing` back to `AppMode::Idle` when `flush_pending_utterance` produces no utterance and `pending_transcribes == 0`, preventing a 150s hang until watchdog timeout.
- **Automatic Pocket TTS (Eve) download**: trigger `spawn_tts_download` automatically in the background when Agentic Mode runs with TTS enabled and Eve weights are not yet present on disk.

## [2.0.0-alpha.62] — 2026-12-02

### Desktop — Fixed
- **Windows Tray Icon**: Retry `TrayIconBuilder::build()` inside the running Win32 event loop when `Shell_NotifyIconW` fails before the message pump starts (`os error -2147467259`).
- **Linux Microphone Enumeration**: Query `pactl list sources` / `pactl get-default-source` on Linux so the microphone list matches the OS PipeWire/PulseAudio input devices (excluding monitor sources) and `resolve_input_device` sets the selected PipeWire/PulseAudio source cleanly.

## [2.0.0-alpha.61] — 2026-12-02

### Desktop — Fixed
- **Agentic (`Ctrl+Alt+Space`) & PTT / Toggle reliability**: eliminated the audio-close race that dropped `assistant_mode_active` back to plain transcription, synchronized physical hotkey release latches (`key_down` / `assistant_hotkey_down()` with 60ms hold watchdog), prevented Toggle mode from pinning `ptt_held` so `auto_stop_silence` cleanly ends sessions after speech, and aligned `Ctrl+Alt+Space` with Push-to-Talk vs Toggle settings.
- **Linux Mint right-click menu, flyout submenu, and mini-pill stability**: restricted `SLINT_DESTROY_WINDOW_ON_HIDE` to Windows only so X11 popups/pills stop unmapping/recreating XIDs, switched Linux `dock_position` to use `_NET_WORKAREA` above the panel, fixed `TrayMenu` bounding height (`216px`), removed the 650ms hover-leave auto-dismiss that closed menus before clicking Settings/Hide, widened flyout hover bridge corridors, and stabilized pill collapse hysteresis so the mini pill collapses reliably when unhovered.

### Desktop — Added & Improved
- **Voice wakewords for Agentic Mode + conflict prevention**: assign `Hey Jarvis` or `Alexa` directly to Agentic Mode in Wakewords or General settings with strict mutual exclusion so the same wakeword can never trigger both Transcription and Agentic modes simultaneously.
- **Custom Sleepwords (Transcription & Agentic)**: configure any word or sentence per mode (`stt_sleepword`, `agent_sleepword`) to immediately stop listening when heard and discard the sleepword plus everything spoken after it.
- **Super-fast parallel Agentic TTS & browser media execution**: pre-warms Needle 3, Pocket TTS (Eve), and cached browser detection; removes per-step ONNX tensor heap cloning in Pocket TTS; and when Brave/Chrome/Firefox is installed, speaks the `"Playing <song> on <platform>."` announcement via Eve TTS immediately in parallel with YouTube/Spotify lookup and browser tab launch.

## [2.0.0-alpha.60] — 2026-12-02

### Desktop — Fixed
- **Ctrl+Space setting parity**: the hotkey now obeys Enable Ctrl+Space immediately, including stopping an active session when the setting is turned off.
- **Hold vs toggle behavior**: hold mode stops on physical key release (including Linux), while toggle mode stays on until a second press or the configured silence timeout closes it.
- **Silence timeout**: toggle-mode Ctrl+Space sessions now use Auto-close on silence and the configured duration, instead of remaining open indefinitely.
- **Linux pill and submenu stability**: the mini pill is remapped/restacked more reliably and submenu flyouts ignore brief X11 cursor misses, preventing hover over Microphone/Model rows from making the whole menu disappear.

## [2.0.0-alpha.59] — 2026-12-01

Local AI voice assistant (`Ctrl+Alt+Space`) with Kyutai Pocket TTS (Eve) and native OS + browser controls.

### Desktop — Added
- **Local Needle 3 AI voice assistant (`Ctrl+Alt+Space`)**: holds/releases microphone like `Ctrl+Space` and routes transcripts through Cactus Compute **Needle 3** (`needle3.cact` + `libcactus` via native C FFI) instead of typing into active apps.
- **Screen brightness & speaker volume**: native Win32 COM (`IAudioEndpointVolume`) volume, DDC/CI (`dxva2.dll`) + WMI brightness on Windows; `pactl`/`wpctl`/`amixer` and `gdbus`/sysfs/`xrandr` on Linux, with clear spoken unreachable messages when unsupported.
- **YouTube & Spotify browser playback**: InnerTube search picking top-viewed results directly and DuckDuckGo + oEmbed track lookup for Spotify. Browser preference ladder (`Brave -> Chrome -> Firefox`, or spoken browser override), profile auto-detection (Chromium `Local State` + Firefox `profiles.ini`), and OS-level window focus (`SetForegroundWindow` / `xdotool`).
- **Kyutai Pocket TTS (Eve voice)**: isolated raw ONNX Runtime C API synthesis + Unigram tokenizer + safetensors Eve voice conditioning (`cpal` speaker playback, OS TTS fallback before weights are downloaded).
- **Dashboard & Onboarding controls**: browser priority & per-browser profile selection in onboarding Step 5 and General tab, media option selection UI + voice (`"option 2"`), conversational controls (`done`, `cancel`, `help`), and explicit Needle 3 / Pocket TTS downloads.

## [1.0.0] — 2026-11-28

First final release. Supersedes the 2.0.0-alpha line (kept: alpha.58/alpha.57
desktop, alpha.28 Android; all older releases deleted).

- **Desktop**: offline voice-typing pill (wakewords, clap gate, tray),
  right-click menus with keyed/downloaded-only model flyouts, minimal
  monochrome Settings with rotating-chevron dropdowns, explicit cleanup-model
  downloads, 5s model auto-offload, durable History.
- **Android**: desktop-matched minimal UI, IME voice keyboard (appears only
  on real text fields), optional sideload Keyboard Companion (accessibility,
  any keyboard), drag-to-remove pill, durable history, cloud providers with
  Keystore keys.
- **Install**: one command everywhere — `install.sh` (Debian/Fedora/Arch/
  Gentoo/openSUSE, x86_64 + aarch64, X11/Xfce/Wayland/Hyprland) and
  `install.ps1` (interactive setup wizard; Windows ARM64 via x64 emulation).
  Native package recipes in `packaging/` (PKGBUILD, RPM spec, Gentoo ebuild).

## [2.0.0-alpha.58] — 2026-11-28

Minimal settings polish + Android perfection pass.

### Desktop — fixed / removed
- **No duplicate Active indicator in the model catalog.** The pill beside the model name is gone (only "Best fit" may sit there); the active state is shown only by the right-edge Active/Select button.
- **All dropdowns get a rotating chevron.** New `ChevronDropdown` (Provider / Model / Language / cleanup / Ctrl+Space / clap / per-model choices, onboarding, and the Catalog header): collapsed = chevron down, expanded = chevron up, smooth 160ms rotation, inline expansion so nothing clips in scroll views.
- **Model offloading shrunk and unified.** Grey hint paragraphs removed from both offloading cards (vertical size reduced), old checkbox brackets removed, checkbox now reads "Auto-offload speech model when idle (API-based models: always automatic)", and General's card is an exact duplicate of Speech Models → Model offloading (same controls). Default offload delay is now **5 seconds**.
- **Guiding/hint texts removed**: General subtitle, Transcription History hints, cleanup explanation, Widget/WakeWords/System subtitles, sensitivity/clap explanations.
- **".lrc export" toggle removed** from the shortened **System Startup** section — synchronized .lrc export is always on (forced in settings load/save).
- **Cleanup models are explicit downloads.** Selecting a cleanup engine no longer silently downloads: the dropdown row shows Downloaded / Not downloaded, a Download button with size, and a live % progress bar. Failed downloads can be retried.

### Android — perfected (see android/ANDROID_PERFECTION_REPORT.md)
- Desktop monochrome theme (no blue), `ChevronDropdown`, ≥48dp targets, no duplicate Active marker, status/download lines actually rendered.
- **Typing only via the sanctioned IME path**: voice bar appears only for a real editable `EditorInfo` while QuickSTT is the selected keyboard; live `setComposingText`, final `commitText`; password/no-save fields commit-only (never history/clipboard/logs). Accessibility/`INJECT_EVENTS` rejected and proven absent from the APK.
- Durable versioned history store, persisted configurable auto-offload, Groq/OpenAI/Deepgram with Keystore-encrypted keys and the keyed-only/downloaded-only catalog rule, validated resumable downloads. Signed APK builds; `cargo test` 18+1 pass.

## [2.0.0-alpha.57] — 2026-11-27

Side-dock menu below the pill; hover submenus reliable; anywhere-click closes; Mint mic list cleaned.

### Fixed
- **Side-dock menu opens below the pill.** Menu now sits under the expanded dictate pill, edge-aligned to the dock, on both sides (above only when there is no room below). Background wakewords/claps stay armed while it is open.
- **Model/Mic hover always opens the flyout.** Slint hover signals open the submenus without pinning, even where the physical band hit-test misses.
- **Click anywhere outside menu/flyout closes.** The cluster is menu + flyout + the narrow gap between them; the pill no longer counts as inside, the old 12px oversized corridor is gone, and the post-open grace is 200ms. One press outside closes.
- **Mint mic list is real mics only.** Pseudo-devices (PipeWire Stream, PulseAudio, JACK, default:CARD…) are filtered by an allowlist ("mic"/"analog"/"array"/"built-in"), plus monitor/HDMI/etc. remain blocked. Plus two `looks_like_mic` unit tests.

## [2.0.0-alpha.56] — 2026-11-26

Clap-Start speech-context gate; detector thresholds tightened.

### Fixed
- **Clap no longer starts on media speech.** Background clap Start now
  requires quiet: if the energy VAD has seen speech in the last 8s (or on
  this chunk), the candidate is suppressed with a log line instead of
  popping the widget. A deliberate hand clap in a quiet room still fires.
- **Raw detector bars tightened.** Absolute onset peak 3000→4500 (bang
  hatch 4000→6000), so sub-4500 speech plosives never become candidates.

## [2.0.0-alpha.55] — 2026-11-25

Tray reachable hidden, mic/toggle single-press, "Silent!" pill, retrigger guard.

### Fixed
- **Tray right-click menu works after hiding the widget.** The native
  menu used the pill's HWND as owner — destroyed on hide — so TrackPopup
  silently never appeared. It now uses a persistent hidden owner window.
  The Show/Hide toggle from the tray restores/hides the widget as expected.
- **Mic tap and toggle-Press stop/start on ONE press.** Idle-armed
  `WakewordListening` (the post-turn state) was counted as "live", so taps
  sent no-op `StopListening` and the dismiss-tap path never ran. It now
  counts as idle: one tap dismisses a finished turn or starts a new one.
- **Silent room shows exactly "Silent!" once.** The old long message
  ("Nothing detected — speak up") was elided in the narrow pill.
- **No instant retrigger after stop.** Wakeword/clap triggers are ignored
  for 1.5s after any `StopListening`, so a leftover sound cannot reopen a
  session the user just closed.

## [2.0.0-alpha.54] — 2026-11-25

Selected-model identification, keyed-provider visibility, hold watchdog.

### Fixed
- **Right-click Model shows who is active.** The selected row is now
  bold + bright background + an "ACTIVE" pill (the old tick was easy to
  miss), and every Model open logs the exact rows + selected name.
- **Keyed providers show on every machine where the key lives.** Groq's
  key is stored per-machine (Windows registry / Linux TOML): it appears
  on the machine where you entered it, on the next menu open. Mint has
  no key saved yet — enter it once in Settings → Models → Connect there
  and Groq appears.
- **Hold (Push-to-Talk) now stops on release, permanently.** A physical
  Ctrl+Space watchdog in the 50ms tick stops the session 250ms after
  the keys are really up, even if the OS Released event is lost. Toggle
  mode is unaffected. (Windows logs already showed Released arriving, so
  this covers the cases where it does not, e.g. focus grabs on Linux.)

## [2.0.0-alpha.53] — 2026-11-25

Mint menu hover geometry, mic dedupe, no-red deletes (user interactive test next).

### Fixed
- **Delete all is no longer red** (from alpha.52 round, sharing this binary).
  Neutral grey/white pill + label, armed state white/black; Delete-selected
  and ⋮ delete neutral too; trash icon truly centred via fill layouts.
- **Mic list drops playback-only devices + duplicates** (alpha.52 denylist
  plus): HDMI/surround/digital/output/camera/V4L2/MIDI and bare
  default/pulse duplicates filtered; "(hw…)" duplicates and the double
  "Analog" naming collapse to one real mic row.

### Fixed
- **Right-click Microphone/Model hover bands match the real 40px menu.**
  The Rust hover bands were still the old 34px numbers (Mic 83–117,
  Model 117–151) while menu.slint rows are 40px (Mic 95–135, Model
  135–175, menu height 264). Hover over Model fell outside the band,
  so the flyout spawned then immediately lost its "want" and the main
  menu appeared to vanish — the "menu within menu, main disappears"
  glitch. Bands + menu height now match the actual layout exactly,
  so submenus open and track hover like on Windows.
- **Mic list deduped further.** ALSA shows one card once per "(hw…)"
  suffix and once per naming scheme; entries sharing a stripped name
  collapse to one, and the single analog mic keeps one row. Mint goes
  from 11 fake rows to the real input only (+ System default).

## [2.0.0-alpha.52] — 2026-11-25

No-red deletes + centred icons, tighter mic list (background audit loop).

### Fixed
- **Delete all is no longer red.** The pill and its label are neutral
  grey/white (armed state inverts to white + black text with a black trash
  icon); Delete-selected and the ⋮-menu delete row went neutral too — no
  red anywhere in the delete UI. The trash glyph that rode the top edge
  is now truly centred: the icon+label layouts fill the pill and centre
  both axes (the old `y = (parent − self)/2` math left them top-aligned).
- **Mic list drops playback-only devices.** HDMI/surround/digital/output/
  camera/V4L2/MIDI names (which ALSA enumerates as inputs) and bare
  default/pulse/pipewire duplicates are filtered, so Mint lists only real
  microphone inputs.

## [2.0.0-alpha.51] — 2026-11-25

Sidebar minimum corrected (audit loop caught a truncation).

### Fixed
- **Sidebar minimum 205 → 225px.** At 205px the longest nav label,
  "Wake Words & VAD", ellipsised to "Wake Words & …" in the Mint
  screenshot. 225px fits it fully with margin — still slimmer than the
  original 240px. Nav hover boxes stay 48px.

## [2.0.0-alpha.50] — 2026-11-25

Verification hooks, slimmer sidebar, tour row centre (from the Mint audit loop).

### Fixed
- **"Show the intro tour again" row is truly centred** — its layout now
  fills the 40px pill height so the text sits dead-centre (it rode high).
- **Sidebar slimmed back down.** The 240px minimum overcompensated for the
  +2px text: it is 205px everywhere (default, drag and persisted clamps
  205–280), and nav hover boxes are 48px (was 54px), chevron 36px. The
  largest label ("Wake Words & VAD") still fits with margin, and the
  expanded sidebar no longer dominates smaller windows. The 56px rail and
  the 820-DIP adaptive threshold are unchanged, so narrow windows still
  collapse to the minimal rail instead of breaking.

### Added
- `FLYOUTMODEL` / `DASHMOVE` Mint verification IPC: deterministic Model
  flyout photo (logs the exact row list) and cursor-free hover proof for
  Delete-all / sidebar text without any physical mouse input.

## [2.0.0-alpha.49] — 2026-11-25

Right-click Model menu filtering, sidebar expand, button alignment audit.

### Fixed
- **Right-click → Model menu now lists only usable models.** Rebuilt on
  every open from live state: Local models appear only when actually
  downloaded; hosted API models (Groq/OpenAI/DeepGram) appear only when
  that provider has an API key entered (any of its models carrying a
  non-empty key counts the provider as configured). Providers without a
  key contribute no rows. Entering a key or finishing a download updates
  the menu on its next open — no restart. The dashboard catalog remains
  the place to discover, download and connect everything else.
- **Sidebar expands again at narrow windows (Mint report).** The adaptive
  rail (`rail-mode` below 820 DIP) swallowed the expand toggle: it flipped
  `sidebar-collapsed` but the rail stayed. An explicit expand now wins
  over the adaptive rail (`sidebar-force-open`), the toggle glyph follows
  the actual rail state, and expanding at a narrow window grows the
  window to 960 DIP so sidebar + content both fit.
- **Delete all was oversized and top-aligned.** It is now a slim 138×40
  pill (196px armed) matching the neighbouring toggles' height, with its
  icon + label vertically centred; Export/Delete-selected pills got the
  same centring.
- **Sidebar nav text ("Wake Words & VAD" etc.) is pixel-centred** in its
  button: icon and label are absolutely centred vertically instead of
  layout-placed, identical at rest and on hover (all six nav items;
  `ToggleRow` got the same treatment).
- **History rows redesigned to minimal chrome.** No permanent grey plates:
  the copy/trash/⋮ actions are bare 16px icons (30px targets) with a soft
  highlight only on hover/active; the trash artwork is now white. The
  play/pause control moved into the timeline row, left of the slider
  (using the previously empty width), and morphs play→pause with a
  crossfade — again no permanent circle, just a hover/playing highlight.
  The transcript now sits at the bottom of the block, in full (the
  240-char truncation is gone), scrolling inside an 86px-capped viewport
  when it does not fit.

## [2.0.0-alpha.48] — 2026-11-25

Screenshot-loop fixes from Mint verification of alpha.47.

### Fixed
- **History rows: the left-side empty space is gone.** The selection
  checkbox and play circle (and the copy/⋮ buttons) were swapped with
  `visible:` — an invisible element still reserves its layout slot, so
  the play button sat 53px in from the row's left edge while the right
  side was flush. They are now conditional (`if`) elements that occupy
  no space when absent; play, transcript and timeline share one left
  edge. Verified in Mint screenshots at small and large sizes.
- **"Best fit" no longer recommends a hosted API model.** API entries
  (size 0, top paper accuracy) outscored every local model, so the
  banner recommended DeepGram Nova-3 as the hardware fit. The
  recommendation now scores local engines only (regression test
  `api_models_are_never_the_best_fit`; 34 core tests pass).

### Added
- `DASHSCROLL px` Mint verification IPC (programmatic dashboard scroll)
  so the model catalog can be screenshot-verified without a mouse;
  `DASHTAB` resets the scroll.

## [2.0.0-alpha.47] — 2026-11-25

Catalog/sidebar/history alignment, discoverable offload, terminating offload.

### Fixed
- **Catalog cards are now deterministically middle-aligned.** The card row
  is a fixed 64px zone: the model name + languages/size sit on the LEFT,
  vertically centred, and the Active/Select/Use/Connect/Download button sits
  on the RIGHT, vertically centred (`y = (64 − 34) / 2`) — absolute centring
  instead of layout cross-axis defaults, so it holds at every window size.
- **Sidebar highlight can no longer be smaller than its label.** With the
  +2px text, "Wake Words & VAD" could reach past the nav highlight at the
  old 150–280px sidebar range. The sidebar minimum is now 240px (default
  240, drag clamp 240–320, persisted values re-clamped on sync) and nav
  labels elide inside the highlight instead of overflowing it.
- **History header no longer overflows small windows.** Title/count and the
  Select/Delete-all/Backup controls are stacked in two rows, transcript and
  timeline are flush-left (the 53px gutter made the left side emptier than
  the right), the ⋮ menu grew to fit its 48px items, and the copy toast is
  wide enough for its text.
- **Offload now TERMINATES the worker process.** A polite JSON "unload"
  only helps if the helper truly frees its model context — unverifiable.
  `parakeet/nemotron/canary/photon/canary-qwen_unload()` now kill + reap
  the child (via new `Drop` impls for Photon/Canary-Qwen, which previously
  could be orphaned like Parakeet was), so after the configured idle the
  helper (e.g. `nemotron_engine`) is gone from the process list and its
  RAM is provably released. The next turn respawns + reloads lazily.
  Your setting was already ON at 5s (verified in the startup log:
  `offload=true/5s`) — the release mechanism itself is what changed.

### Added
- **Model offloading controls on the Models tab** (same Auto-offload toggle
  + delay slider as General → Memory Management, with a plain-language
  status line), because that is where users look for it. General keeps its
  card too, now with the same status line.
- Mint screenshot-verification IPC: `DASHTAB n`, `DASHSIZE w h`,
  `HISTPLAY n` (open dashboard on a tab / at an exact size / play a history
  row) so GUI verification runs over SSH with `scrot`, no mouse input.

## [2.0.0-alpha.46] — 2026-11-25

Settings rename, +2 text everywhere, History rebuild (icons, playback, scroll).

### Fixed
- **Tray menu is now "Settings" everywhere.** The Windows native tray menu
  (the owner-drawn overlay), the Linux SNI menu and the legacy reference GUI
  all said "Dashboard"; they now say "Settings". The Slint window title is
  "QuickSTT Settings" too.
- **History playback now actually sounds right.** The output stream was
  written as mono F32 regardless of device format/rate: on Windows (stereo
  I16 WASAPI defaults) it built a stream whose clock was the *device* rate
  while the playhead advanced per interleaved sample — effectively 2x fast
  and chipmunk-pitched, i.e. unrecognisable. The player now prefers an F32
  config (falling back to I16/U16 conversion), duplicates mono to every
  channel per-frame, and linearly resamples 16 kHz recordings to the device
  rate so position, duration, pitch and progress all track real time.
- **History progress bar fills strictly left → right.** The played fill is
  explicitly anchored at `x: 0` and the track itself is `x: 0` (previously
  left implicit), with track-height blinking removed so the bar cannot
  shimmer. The elapsed/total clock uses the decoder's true length while
  playing, so the time now advances in step with the bar.
- **History rows no longer block scrolling.** Each history card carried a
  full-area `TouchArea` (for hover feedback) that swallowed drag-pan —
  the "laggy scrollbar". It is removed; the row selection set is cloned
  once per sync instead of once per row (60 → 1 clones per tick).
- **All button icons are centred.** Copy/delete/more glyphs were parked at
  `6,6` in a 44 px target (top-left), the play/pause triangle at `8,8` in
  the 44 px circle, history-menu icons at `8,8` in 48 px rows, and the toast
  tick at `10,6`. They are now centred with `(parent - self) / 2` on both
  axes — across History, the pill menus and the tray overlay.

### Changed
- **All UI text is exactly +2 px throughout.** Every `font-size` in every
  Slint screen (dashboard, pill, menus, textboard, onboarding, dock, shared
  components) grew by exactly 2 px (e.g. 12 → 14, 13 → 15, 11.5 → 13.5),
  with row/menu/card heights enlarged in step so nothing clips. The pill
  shrink-wrap measurement matches the new sizes (17/14 px).
- **History actions are icon-first.** Delete uses your supplied trash
  artwork (`delete_red.svg`, recoloured red) for the row delete button,
  the ⋮ menu "Delete turn", and both bulk deletes ("Delete all",
  "Delete selected"); "Export audio" gains a download glyph. Bulk controls
  are now centred icon + label pills instead of bare text.
- The "Best fit" banner is always visible (previously hidden when no
  recommendation resolved), so the Models tab never looks empty; catalog
  cards and action pills grew to fit the +2 text without clipping.

## [2.0.0-alpha.45] — 2026-11-25

Worker orphan leak fixed; offload always eventually fires; UI text hierarchy.

### Fixed
- **Worker processes were orphaned and leaked memory.** `ParakeetSession`
  held a raw `Child` with no `Drop` impl; every worker respawn (model
  switch, params change) dropped the old session and detached the old
  `nemotron_engine.exe` / `parakeet_engine.exe` / python worker — it kept
  running with its model in RAM forever. That's the source of the stray
  processes in Task Manager and the "Nemotron never offloads" / "local
  models get slow" reports. The child is now terminated + reaped on drop
  (root fix, covers every worker family). Your machine also has a leftover
  `python3 (ppid=1)` orphan from an older build — safe to kill.
- **Auto-offload now always eventually fires.** It previously anchored only
  on turn ends, so a worker loaded by a path that never armed a turn end
  (or a fresh boot) never unloaded even with the setting on. The anchor is
  now boot-based as well, and re-sends are gated on `model_offloaded`.
- **Custom phrases note removed** from Wakewords (the retired-phrases text
  is gone; the Hey Jarvis / Alexa toggles remain).

### Changed
- Grey helper/hint text scaled up one step (10–11.5px → 11–12px) across the
  dashboard — more readable while staying visually subordinate to 12.5–13px
  body text. Stale "cloud engines removed" comment corrected in engine.rs.
- **OpenAI catalog now has 2 STT models**: Whisper Large v3 Turbo and
  GPT-4o Transcribe.
- Bump version to 2.0.0-alpha.45.

## [2.0.0-alpha.44] — 2026-11-24

Settings overhaul: API providers, hardware-fit recommendation, mic list fix,
menu show/hide symmetry.

### Fixed
- **Microphone list on Linux no longer lists unrelated sources.** Monitor
  sources, loopback cables, virtual/placeholder devices (PipeWire/ALSA
  enumerate them as inputs) are filtered out; only real microphones remain,
  with the OS default first.
- **Tray Show/Hide vs pill menu symmetry.** Hiding the widget now also takes
  the pill menu + flyout down; showing it (tray click, tray Show/Hide,
  double-click, SNI) immediately re-opens the right-click menu anchored at
  the pill — you land back on the menu you left instead of needing a second
  right-click.
- **Startup log trigger slot corrected** (`offload=false/300s trigger=hold|toggle`)
  — shipped here from alpha.43's fix.

### Added
- **Providers: Groq / OpenAI / DeepGram.** A Provider dropdown (Local by
  default) sits above the Model dropdown and filters the model list;
  switching a provider activates its last-used model. API models: Groq
  Whisper Large v3 Turbo, OpenAI Whisper Large v3 Turbo, and five DeepGram
  Nova models (nova-3, nova-3-medical, nova-3-conversational-ai, nova-2,
  nova-2-medical). The UI lists them in the catalog after the offline
  models; with a key set they show **Use**, without one they show **Connect**
  which expands an inline, themed API-key box with where to get the key.
- **Catalog collapse.** The catalog header now has a chevron that rotates
  (▼ open → ▲ closed); collapsed it shows just the rounded header. Missing
  local models render their names in muted grey. Download / Select / Use /
  Connect buttons are middle-aligned in their cards.
- **Hardware-fit "Best fit" recommendation.** The old top banner is now a
  RAM/VRAM/GPU-aware best-fit pick (same scoring as before, strengthened:
  GPU-checkpoint fit vs VRAM, half-RAM thrash guard), with a long-form reason
  naming the measured hardware. The same fit logic recommends the cleanup
  engine (FDT / S1-mini / SmolLM2) by RAM with a green note under the
  Cleanup model dropdown.
- **System tray dropdown entry renamed Dashboard → Settings.**

### Changed
- Helper/hint text stepped up one size (10–10.5px → 11px) for readability
  while staying visually subordinate to 12–13px body text; dead duplicate
  text trimmed.
- Bump version to 2.0.0-alpha.44.

## [2.0.0-alpha.43] — 2026-11-24

Startup log line fix.

### Fixed
- **Startup "settings restored" line printed the trigger mode in the wrong
  slot** (`offload=false/holds trigger=300` — `trigger=` showed the offload
  delay, not the mode). Argument order corrected; the line now ends with
  `offload=false/300s trigger=hold|toggle`.

### Changed
- Bump version to 2.0.0-alpha.43.

## [2.0.0-alpha.42] — 2026-11-24

Menu trace scaffold + menu re-creation churn removed; Trigger Mode hardening.

### Fixed
- **Linux: menu vanishing on hover — second round of root-cause removal.**
  The pill menu itself was still calling the 120 ms `hide_show_cycle` (native
  X window destroy + recreate) on *every* right-click open; it is now
  first-presentation-only, same as the flyout. Every menu tear-down is now
  caller-tagged in the new trace.
- **Pixel-level menu trace (`quickstt-menu-trace.log`).** Every right-click
  arms a 10-second trace that logs, per 50 ms tick: cursor `cur=(x,y)`,
  held-button state, pointer-query failures, menu position/scale, all five
  inside-rect flags (`in_menu`, `in_fly`, `in_pill`, `in_corridor`, both row
  bands), `want`/`active`/`pin` hover state, both grace timers, both dismiss
  decisions, and window-visibility — plus call-tagged hide/show/open events.
  Reproduce once on Mint, then share the trace file; it names the exact tick
  and cause.
- **Trigger Mode (hold vs toggle): autorepeat guard + observability.** Repeat
  `Pressed` events while the key is held are now ignored (in toggle mode a
  repeat previously looked like a second press and instantly stopped the
  session it had just started). The trigger mode is now printed in the
  startup "settings restored" line and whenever the dashboard changes it, and
  toggle starts are logged. Windows logs of the full hold-mode cycle were
  reviewed — press/hold/release/transcribe/paste is intact.

### Changed
- Bump version to 2.0.0-alpha.42.

## [2.0.0-alpha.41] — 2026-11-24

Menu hover/dismissal parity, outside-click on Linux, Groq cloud Whisper.

### Fixed
- **Right-click menu / flyout hover glitches on Linux.** The shared
  Microphone/Model flyout used to re-create its native X window (and sleep
  120 ms on the UI thread) on *every* hover switch between the adjacent rows,
  leaving a stale cursor snapshot that closed the flyout, hid the whole menu,
  or collapsed the pill. The re-present now happens once on first open only.
  A failed X cursor query reuses the last good position instead of a bogus
  (0,0) that looked like "pointer left the cluster". Opening/switching the
  flyout restarts the dismiss grace window, and the grace is now applied to
  the hover-leave timer (it was computed but ignored on Linux).
- **Pressing outside the menu now dismisses it on Linux too.** Previously
  `clicked_outside` was hardcoded `false` on non-Windows, so only a 650 ms
  hover timer could close the menu. Both platforms now use the same pointer
  query (position + held buttons) and the same dismissal rule.

### Added
- **Groq cloud transcription model.** Settings → Models now lists
  *Groq Whisper Large v3 Turbo (API)*. Select it, paste your Groq API key in
  its "Model parameters" field, and dictation is transcribed through
  `whisper-large-v3-turbo` on Groq's OpenAI-compatible endpoint. No local
  weights or download; the key persists per-model on Windows and Linux and
  takes effect on the next utterance. Other engines remain fully offline.
  Language names from the UI are mapped to ISO-639-1 codes; unknown values
  fall back to auto-detect. Added a catalog regression test.

### Changed
- Bump version to 2.0.0-alpha.41.

## [2.0.0-alpha.40] — 2026-11-23

Revert menu heading sizing; uniform quiet waveform on Linux.

### Fixed
- **Right-click menu "Model" heading is back to its original size.** The
  alpha.39 2× enlargement (13px → 26px) and the flyout header enlargement
  (11px → 22px) are reverted — both render exactly as the other menu rows
  again. The red mic icon / black active pill from alpha.39 is kept.
- **Linux: waveform is uniform while quiet, matching Windows.** Linux's
  ALSA/PipeWire capture reports low-level room noise as a fluctuating
  5–20/100, which snapped to 1/6 steps and rendered as a mix of 2px dots and
  taller bars. A quiet deadzone (0.20, aligned with the VAD's ~25/100 speech
  floor) now collapses that noise to the same minimal height on every bar,
  so the idle waveform is a clean, even row — as on Windows.

### Changed
- Bump version to 2.0.0-alpha.40.

## [2.0.0-alpha.39] — 2026-11-23

UI polish: menu heading and active-pill colours.

### Fixed
- **Right-click menu "Model" heading looked loosely spaced / had a visible
  gap, and was too small.** Both places that render the "Model" heading were
  tightened up and doubled in size:
  - the `PillMenu` "Model" row now has explicit geometry (x/y/width) instead
    of relying on Slint's auto-sized Text (which shifted oddly under
    DirectWrite on Windows), and its font goes 13px → 26px;
  - the `MenuFlyout` submenu header (shown when you open the Model or
    Microphone submenu) goes 11px → 22px and now uses a bright white colour
    instead of dim gray, so it reads as a heading instead of a label floating
    in a 32px box with ~10px of dead space above and below.
  - Both headings pin `letter-spacing: 0px` for deterministic spacing.
- **Active/transcribing mini pill colours inverted.** The mic capsule used to
  turn red (`#FF334B`) with a white icon while recording. Now the capsule
  stays pitch black (`#000000`) and the mic icon itself turns red, on all
  three docks (bottom / right edge / left edge). Added a red mic SVG asset
  (`mic_inactive_red.svg`); Slint embeds it into the binary at compile time.

### Changed
- Bump version to 2.0.0-alpha.39.

## [2.0.0-alpha.38] — 2026-11-17

Linux packaging refinement.

### Changed
- The `.deb` no longer hard-depends on `libgtk-3-0` and
  `libayatana-appindicator3-1`. The shipping Slint app links no GTK at all
  (software renderer for icons/cards) and the Linux tray is SNI over
  D-Bus — pulling GTK into every fresh install bought nothing.
  Verified live: the app starts and paints the pill + dashboard correctly
  on the Mint without these packages resolved by this release.

### Changed
- Bump version to 2.0.0-alpha.38.

## [2.0.0-alpha.37] — 2026-11-17

Release-engineering + Linux menu placement.

### Fixed
- **Linux: first right-click on the pill menu lands at the wrong position.**
  The hide/show re-creation destroys the native window; the previously set
  position was lost with it. The menu position is now also re-applied after
  `hide_show_cycle`, so the first click opens the menu flush against the
  pill just like the second and later ones.
- **Linux: menu z-order keeps the menu above the expanded pill.** Menus are
  override-redirect (same true-widget layer as the pill), raised after the
  hide/show cycle — verified with xwininfo stacking output.
- **Right-click menu opens flush to the expanded pill's edges on all three
  docks** (bottom: above, right-to-left, left-to-right). Verified
  placements from a real run for all three docks.

### Changed / packaging
- **Dropped the legacy Qt/C++ build from the Linux release entirely.** The
  Rust/Slint app is the only one exec'd; the Qt `quickstt-app` and C++
  `stt_service` build steps, the CMake dependency in the Linux release, the
  bundled deb `Recommends: libqt6*`, and the tarball payload entries are all
  removed. Removes ~5 MB of dead weight from the Linux package and removes
  the Qt toolchain from the Linux CI for good.
- Bump version to 2.0.0-alpha.37.

## [2.0.0-alpha.36] — 2026-11-16

Right-click menu dock-station placement.

### Changed
- **The mini-pill right-click menu now opens flush against the expanded pill's
  edge — never below it.** Placement follows the pill's dock station: bottom
  dock → menu directly above (bottom edge touching the pill), right dock →
  menu to the pill's left (right edge touching), left dock → menu to the
  pill's right (left edge touching). All three candidates clamp inside the
  work area; if the above-pill slot can't fit the menu height it drops to
  the pill's side instead of half-off-screen. Explicit positions passed by
  callers (tests / synthetic clicks) keep the old cursor-adjacent behaviour.

### Changed
- Bump version to 2.0.0-alpha.36.

## [2.0.0-alpha.35] — 2026-11-16

Linux pill-menu stacking + shape fix.

### Fixed
- **Linux (Xfce/Mutter/XWayland): the mini-pill's right-click menu could not
  escape the pill.** On this machine the pill is an override-redirect
  (true-widget) window; managed siblings can't raise above an
  override-redirect sibling under xfwm4 no matter the `StackMode::ABOVE`
  raise ordering, so the menu (a managed window) was always parked below
  the pill. The frameless menu windows now join the same override-redirect
  layer on first show — exactly what the pill itself does — so they stack
  above the expanded pill at all times. Keyboard focus/dismissal paths are
  unchanged (Winit/XSetInputFocus handles it).
- **Menus now raise ABOVE the pill after the hide/show re-creation,
  not before.** `SLINT_DESTROY_WINDOW_ON_HIDE=1` tears down and
  re-creates the window on every hide/show on Windows (and avoids a freshly
  re-created Linux window seating itself below the pill); the z-order raise
  is the last step now, matching the 2-second z-order heartbeat which always
  raised the pill first and the menus after.
- **The right-click menu had an opaque dark square frame.** The frameless
  frameless menu windows now use `background: transparent` (like the pill and
  the dock overlay) so the rounded card composites cleanly — the 14/12/10px
  radius shows through as intended on the Linux desktop, matching Windows.
- Tray menu (`TrayMenu`), pill menu (`PillMenu`) and submenu flyout
  (`MenuFlyout`) all fixed.

### Changed
- Bump version to 2.0.0-alpha.35.

## [2.0.0-alpha.34] — 2026-11-15

The release that makes models configurable. Every catalog model now surfaces
the parameters its engine actually honours — one panel on the Speech Models
tab, beside the existing per-model language dropdown — plus two long-standing
fixes carried over from the alpha.33 bring-up.

### Added
- **Model parameters panel (all catalogued engines).** A new "Model
  parameters" card sits under the per-model language dropdown on the Speech
  Models tab (Tab 1) and adapts its rows to the active model:
  - **Whisper.cpp**: Threads (slider 1–16, default 4), Beam size (slider
    1–8, default 5), Translate to English (toggle, `-tr`).
  - **Sherpa-ONNX / NeMo Transducer / NeMo CTC (Moonshine family)**: Threads
    (`--num-threads=N`).
  - **Nemotron 3.5 Streaming / Qwen3-ASR / Canary Flash**: Threads
    (`--threads N` at worker spawn — verified accepted by the shipped
    transcribe.cpp Handy worker and by the TCPP fallback CLI), Context window
    (`--n-ctx N`, Choice 0–4096; 0 = model maximum), Canary additionally
    exposes Translate to English (`--translate`).
  - **Cactus Whistle**: Threads (`--threads N`), Mode (Choice, `clip` default
    / `stream` — stream feeds the utterance through `--audio-stream
    --audio-chunk 1` so it decodes like a live pass; output pieces join with
    spaces).
  - **LFM3-Audio 2B**: Threads (`llama-cli -t N`), Context window (`-c N`,
    default 4096; the whole dictation KV cache).
  - Parakeet TDT / Phonon-2 / SenseVoice / Vosk / Photon / Canary-Qwen expose
    **no** knobs through this layer (Handy ONNX/Python workers carry no
    session-level CLI surface we can honestly drive); the panel stays hidden
    for them.
  - Values persist per model in settings (`model_params` — registry
    `modelParams` on Windows, TOML on Linux/macOS), are refreshed per
    transcription turn, and the persistent transcribe.cpp workers respawn
    automatically when the user changes Threads/Context/Translate
    (spawn-args comparison, no stale sessions).

### Fixed
- **Taskbar minimize → restore left the dashboard blank/white** on this
  Windows build even after the alpha.33 SW_HIDE/SW_SHOW cycle on `IsIconic`
  transition. The cycle now uses Slint's `window.hide()`/`window.show()`
  instead of raw Win32 calls (with `SLINT_DESTROY_WINDOW_ON_HIDE=1` set, hide
  destroys and show() re-creates the HWND, which re-seats the DWM redirect
  bitmap), followed by `configure_app_window` + `request_redraw()`.
  Verified across repeated minimize/restore cycles.
- **Sidebar collapse toggle direction** (alpha.33 showed the X on the rail).
  Final layout: expanded sidebar shows the **X (close)** glyph on top (click
  to collapse), collapsed rail shows the **hamburger (menu)** glyph on top
  (click to expand). Rail icons remain pixel-centered.
- **Cactus Whistle runtime could never be downloaded**: the staging URL
  pointed at `Cactus-Compute/needle3`, which only ships model weights
  (404 on the expected path). The runtime now comes from the pinned
  `Cactus-Compute/cactus` release (`releases/4.1.1`), per-OS binary
  (linux-x86_64 / linux-arm64 / windows-x86_64 / windows-arm64), staged as
  `cactus(.exe)`. Legacy `needle` names are still accepted by engine
  detection so existing installs keep working.

### Changed
- Bump version to 2.0.0-alpha.34.

## [2.0.0-alpha.33] — 2026-11-15

Bug fix release for wakeword-off dictation, the side-bar collapse toggle,
and minimize→restore rendering.

### Fixed
- **When wakewords are Off, the background mic is fully muted for triggers.**
  The background listener still ran for clap detection (and level metering),
  and the clap arbiter would start dictation on many non-speech sounds
  (coughs, doors, keyboard thumps, music onsets) — even with wake = Off.
  With wakewords off the entire acoustic auto-start path is now silenced:
  no wakewords, no claps, no applause. Dictation only ever starts from an
  explicit user action (Ctrl+Space / mic tap).
- **Sidebar collapsed-state toggle was missing/mis-rendered**: the brand row
  with the logo + "QuickSTT" wordmark hid the collapse button in rail mode and
  the collapsed-mode X glyph was briefly drawn as the literal text "E5C".
  - The rail now shows one morphing toggle: hamburger (menu icon) in expanded
    sidebar → X (close icon) in the collapsed rail, matching the Material
    baseline.
  - The toggle sits at the left edge of the sidebar in both modes (12px padding
    in expanded, centered in rail).
  - Glyph-escaping fixed before the Slint compile (the previous double-
    backslash stored the literal characters `\u{E5CD}` / `\u{E5D2}` in the
    string), so the hamburger/X are real font glyphs on Windows.
- **Taskbar minimize → restore left the dashboard white / invisible** on this
  Windows build. The 50ms poll now also detects the `IsIconic` transition
  (minimized → restored) and re-runs the same SW_HIDE/SW_SHOW sequence used
  on first show. No manual show/hide ever needed.

## [2.0.0-alpha.32] — 2026-11-15

Rendering + polish fixes for the dashboard and floating overlays.

### Fixed
- **First-show ghost on the dashboard/overlay windows** (Settings, menu, pill,
  textboard): Slint's winit backend never composites a first-shown window on
  this Windows build class — the visible bug is a fully transparent window that
  passes clicks through and shows nothing until some unrelated interaction.
  Workaround: a short SW_HIDE→SW_SHOW cycle inside `show_app_window`/`show_widget`
  right after show re-seats the redirect bitmap (verified in-session — the
  dashboard now renders perfectly on its first show).
- **Menu windows with `background: transparent` rendered as ghost rectangles on
  this Windows build** (menu rows, toast arrows, outline shapes can be invisible
  against black backgrounds). All menu/toast/textboard root backgrounds now use
  an opaque near-black instead — the rows, outlines and caret all render, and
  the pill menu paints fully every time.
- **Dashboard no longer stays pinned above everything forever.** The topmost
  hint is disarmed ~2s after show; clicking another app puts QuickSTT behind it
  like any normal window.
- **Frequent forced redraw during visible dashboard** reinstated (dropped the
  500ms throttle introduced in alpha.31 after investigation clarified the issue
  is interception-related, not repaint-related).
- **Menus hidden on creation never cleanly re-appeared** (`hide_show_cycle`)
  — flyout/tray/pill/textboard re-present on show.

### Changed
- Bump version to 2.0.0-alpha.32 (which includes alpha.32's installer checksum bump).

## [2.0.0-alpha.31] — 2026-11-15

UI/windowing fixes for the pill, the menus and the dashboard.

### Fixed
- **Compressed sidebar icons are pixel-centered in the collapsed rail** — all
  six section glyphs and the brand logo now place by direct pixel offsets,
  both axes, on every platform (Slint's layout-centering was 5–16 px off for
  several glyphs and the brand image).
- **Linux pill right-click menu opened UNDER the pill.** The pill is
  override-redirect on X11 (it wins sibling raises on its own), so the managed
  context menu rendered beneath it. The menus are now raised ABOVE the pill —
  at show time and on the ~2s re-raise heartbeat.
- **Linux pill context menu never dismissed.** `clicked_outside` was hardcoded
  to `false` for non-Windows, so the menu lingered (occluding the pill and
  reading as "frozen"). It now dismisses automatically when the pointer leaves
  the pill/menu/flyout cluster for ~650 ms, **Escape** inside the menu also
  closes it, and the pill glides back to its collapsed footprint seamlessly —
  matching Windows.
- **Dashboard never lost focus to other windows** — it was re-pinned TOPMOST
  every 2 seconds forever. The topmost hint now stands down ~2 s after show,
  clicking another app sends QuickSTT behind like any normal window, and the
  forced per-tick full redraw was throttled to 2 Hz (the DWM ghosting/window
  rendering as "transparent until hovered" went with it).

## [2.0.0-alpha.30] — 2026-11-15

Release pipeline: the GitHub Release now actually ships a working Windows
portable alongside the Linux builds, and both deliverables bundle the full
STT engine set (Whisper, Parakeet, Nemotron, LFM3-Audio).

### Fixed
- **Windows portable job was a no-op for years**: the job built the Qt widget app
  (which silently failed, `continue-on-error`), produced no QuickSTT
  distribution, and uploaded an empty `windows-dist` artifact while the
  release notes pointed at a non-existent `QuickSTT_Portable.exe`. The job now
  stages a **real, self-contained portable payload** from the Slint build:
  app exe, fonts, icons, LICENSE, wakeword models, Parakeet engine, Nemotron
  transcribe-cli (the x64 binary tracked in-tree), whisper.cpp built from
  source on the runner, LFM3-Audio pinned to llama.cpp b11960, and the
  Photon/Canary/disfluency Python workers — then zips it as
  `quickstt-desktop-v<TAG>-win64-portable.zip`.
- Engine resolution on fresh machines finds everything next to the exe on both
  deliverables.
- The Windows installer now also ships `whisper-cli.exe` (same engine, previously
  missing — Whisper models could not transcribe on a fresh install).
- Release notes and artifact collection reference the real portable asset name;
  Windows Qt build steps are gone (they nothing to the release).
- Repo hygiene: local CI-staged scratch (`QuickSTT-Portable/`, portable zips,
  `tools/whisper_cpp/`) is git-ignored.

## [2.0.0-alpha.29] — 2026-11-15

UI pass: Compact side rail icons are properly centered, Speech Models page is
drastically simplified and unified, and releases now bundle every engine
runtime (Linux whisper-cli / transcribe-cli / llama-cli — previously-only-
built-on-Linux engines are now part of the Windows production too, via the
release workflow).

### Fixed
- **Compressed Speech Models nav icons + rail expand button** are now exactly
  centered in every section (General, Speech Models, Widget Style, Wake Words,
  System, History): every icon gets explicit vertical centering inside its
  48px row, and rail mode has its own centered expand glyph in the 44px brand
  box (the expanded-wordmark collapse button is hidden in rail mode).
- **Speech Models page is drastically simpler and unified:**
  - One recommendation banner with a single action that flips Download
    <size> → % → Use it (replaces "Recommended" pill, "Use it" button, and
    packaging of a separate already-downloaded "Use it" / "Downloading").
  - One "Model" dropdown + one "Language" dropdown side by side. The language
    dropdown always shows exactly what the selected model supports — a single
    English entry when the model is English-only, or Auto + every language
    otherwise — never a different note or hidden picker.
  - One unified catalog card per model: tap-to-select (installed) or
    Download (missing). One action, one place, no duplicate sections,
    no "Downloaded" vs "Available" duplication, no card pasting of the
    progress bar.
- Recommendation state is refreshed on model selection, on switching the
  recommended priority, and when a download completes — the "Recommended"
  badge and banner are now always honest against the current install state.
- "Optimise for" combo and the models-info/hardware-info prose were removed
  (redundant with the unified banner and the catalog tags).

## [2.0.0-alpha.28] — 2026-11-14

Fixes the side-dock startup expand/collapse GUI glitch, eliminates the startup
style fight that hid the pill briefly on Windows launch, fixes wakewords so
they actually fire across all microphone levels, and strictly honors the
Wakeword ON/OFF setting.

### Fixed
- **Pill startup GUI glitch on side docks (and startup invisibility).**
  At startup, `main.rs` restored `pill_dock` to the Slint UI (`vertical=true`,
  `mirror=true`) but left Rust's `vertical` mutex hardcoded to `false`. The
  pill looked normal on first launch, expanded with the wrong bottom-dock
  footprint, and on its very first collapse (`anim_ticker`), Rust resized the
  window to the horizontal `36x8` (`45x10` px) mini footprint while Slint
  still rendered a `9x41` vertical pill — slicing it into a tiny deformed
  stub until dragged to another edge. Additionally, `ensure_frameless` kept
  re-applying `WS_EX_LAYERED` on a `DwmEnableBlurBehindWindow` + `softbuffer`
  window every 2s (hiding the surface for several seconds on launch), and
  `mic_grow`/`upper_op` started at `1.0` instead of `0.0`. All of these are
  now synchronized before showing the widget and on the first HWND tick, and
  `pill.slint` hides the side status pill immediately on collapse start.
- **Wakewords never fired on real speech (0.000 despite community heads).**
  Three stacked pipeline defects killed detection even after loading the
  community heads: (1) `WakeWordEngine` skipped `push_audio` on 3 out of 4
  quiet chunks (`quiet_ticks % 4`), starving and time-warping the mel cache;
  (2) the energy/VAD gate snapped shut on the very first quiet chunk after
  saying the wakeword — wiping hit counts before openWakeWord's causal
  76-frame/16-embedding peak (~200–700ms post-speech) ever scored; and
  (3) `apply_input_gain` multiplied by `3x` and hard-clipped to `i16` before
  attenuating loud inputs, square-waving normal/Mint speech. `push_audio` now
  runs losslessly on every chunk, a 960ms post-speech hangover keeps scoring
  across the causal peak, and `apply_input_gain` scales cleanly in `f32`.
- **Wakeword ON/OFF setting now strictly honored.**
  Removed the startup hack that forcibly overwrote `"Off"` back to `"Always On"`;
  synced `AppState::wakeword_active` with `wake_word_mode` on startup and
  toggle (fixing 20Hz UI toggle oscillation); added `SetWakewordsEnabled` so
  turning wakewords OFF shuts down all wakeword inference and triggers even
  when clap detection keeps the background mic alive; re-applies all saved
  preferences on every OFF → ON respawn; and persists `showWidget` on Windows.

## [2.0.0-alpha.27] — 2026-11-14

Two shipped fixes: the blank pill on fresh launch, and the dead wakeword.

### Fixed
- **Windows: the mini pill rendered as a see-through outline on every fresh
  launch.** The pill spawns expanded, then collapses via a native resize; the
  software renderer rebuilt the window surface blank and Slint's damage
  tracker marked only the changed item (the collapsed bar) dirty — everything
  else stayed invisible and whatever was behind (browser, editor, Obsidian's
  Vault/Graph menu) showed straight through it. Dragging the pill forced a
  repaint, which is why "move it in any direction" normalized it. The pill's
  root rectangle now re-emits a full-scene damage on every footprint change,
  painting the entire window each resize. Verified on a fresh launch: opaque
  capsule on a dark background.
- **The wakeword was dead on every inference — 511,000+ identical failures,
  zero wake detections.** Two defects combined: the model-dir resolver
  preferred the legacy custom heads (`[batch, 40, time]` LSTM) over the
  community openWakeWord heads the app is built to run, feeding the wrong
  tensor contract into tract; and `OwwHead::load` never checked the input
  shape, so the mismatch failed silently forever. The resolver now prefers
  the repo-root community layout (the installed Windows layout was
  always correct); heads with a non-[1, 16, 96] input shape are refused at
  load with one clear error. Verified: live scores flow from the community
  heads on both Windows and Linux.

## [2.0.0-alpha.26] — 2026-11-14

Desktop pass on top of alpha.25 (Windows + Linux), plus the first release
where text is grid-fitted by the rasterizer itself.

### Fixed
- **Linux + Windows: native app windows could paint before their final
  geometry applied** (windows re-shown after hide are parked at −25600 and
  re-shown via SW_RESTORE), leaving an unpainted strip at the left edge with
  wallpaper showing through an opaque APPWINDOW surface. A full-frame repaint
  is now queued before the window is shown, in addition to the existing
  post-restore redraw.
- **Dashboard tabs were clipped at the right window edge.** The content
  column sized to its longest single-line child instead of the window;
  `horizontal-stretch: 1` fills the row properly.
- **"System & Info" showed a hard-coded stale version** ("2.0.0-alpha.18").
  It now reports `CARGO_PKG_VERSION` at runtime — it cannot drift again.
- **Linux: release-stage dist artifacts accidentally tracked in git**
  (installers at 40+ MB) — removed and git-ignored.

### Added
- **Native-level text crispness via TrueType stem hinting.** The software
  rasterizer shipped by Slint (`i-slint-renderer-software` 1.17.0) draws
  un-hinted outlines: stems thin and AA darkens at UI text sizes — the
  "soft" look versus Windows ClearType. The crate is now vendored under
  `tools/slint-software` identical except `swash`'s `hint(true)`, and
  `[patch.crates-io]` binds the build to it. Inter already ships TrueType
  hinting, so stems now snap to the pixel grid. (LCD sub-pixel rendering
  remains future work — see `docs/` notes.)

### Changed
- Nothing user-visible beyond the fixes above; the pill/widget and Android
  behavior are unchanged.

## [2.0.0-alpha.18] — 2026-10-20

### Fixed
- **Linux: dictation started by itself and the wake word never fired.**
  Both were the same fault — the microphone input was *clipped*. With the
  capture gain cranked up (+30 dB internal boost **+** +30 dB ADC gain) the
  ADC delivered a rail-to-rail square wave instead of speech: the VAD read
  it as continuous speech, the wake word head scored 0.000 and the transient
  detector saw random onsets, so the app started dictating on nothing. The
  input path now conditions every sample (20 Hz DC-blocking high-pass +
  soft limiter), watches the raw rail fraction, reports a broken input
  ("Microphone input is CLIPPED (saturated)" / "No audio is arriving from
  the microphone") and **never triggers a wake word or a clap on it**.
- **Any platform: a noisy room recorded your voice and produced
  "+0 chars, nothing heard".** The segmenter's start gate was inverted: it
  armed on a *non-speech* chunk and opened the utterance on the next speech
  chunk, so a continuously loud signal never opened an utterance at all. The
  gate now does what it always claimed to do — the first qualifying chunk
  arms, the second consecutive one starts the turn.
- **The dashboard's microphone selection was ignored by two of the three
  capture paths.** Only the foreground stream used it; the background wake
  word listener and the engine stream always opened the OS default. All
  three now follow the selection, and changing it re-opens the background
  stream immediately.
- **PTT and the background listener fought over the microphone** (Linux
  shares one ALSA PCM): the foreground session could end up with pure
  silence. The background listener is now stopped — and waited for — before
  the foreground stream opens.
- **The engine stream could not open a 48 kHz USB headset.** It now falls
  back to the device's native format and resamples on the way in.
- **Android: a silent take was sent to whisper**, which hallucinates
  short words ("you", "yeah") on noise-only audio. Silent takes are now
  rejected before the engine runs.

### Added
- **Android: the same input protection as the desktop.** The AAudio capture
  is conditioned (DC removal + soft limiting), the setup card shows the live
  input health ("clipped" / "no signal"), a new **"Test mic"** button
  verifies the microphone without recording, and the app says what is wrong
  instead of pretending to listen to silence.
- **The foreground capture logs its level**, so a silent session is
  diagnosable instead of mysterious.
- **Linux: the README now documents the clipped-microphone fix** with the
  exact `amixer` / `pactl` commands.

## [2.0.0-alpha.17] — 2026-10-20

### Fixed
- **Linux: every transcription failed ("Transcribe failed", 0 characters).**
  The engine resolver never looked in the app's *own* `lib/quickstt/tools`
  directory, so it always fell through to the system-wide copy in
  `/usr/lib/quickstt` — an older release whose `whisper-cli` and
  `transcribe-cli` were compiled with `-march=native` and die with **SIGILL
  ("Illegal instruction")** on other CPUs. The model was never loaded at all:
  `whisper_model_load` stopped right after `n_langs = 99`. The app now
  prefers its own bundled engines, falls back to the next candidate when one
  dies, and states the real reason ("terminated by signal 4 — the engine
  binary was built for a different CPU").
- **Linux: the mini pill never appeared at all.** Slint reported the widget
  window as visible while the X11 window stayed `IsUnMapped` (Xfwm4 race), so
  nothing was on screen and Ctrl+Space looked completely dead. The window is
  now mapped explicitly after `show()` and re-mapped (at most every 2 s) if
  the WM unmaps it behind Slint's back.
- **Pill visibility (Windows + Linux).** The collapsed widget is a hairline
  bar that can disappear over dark videos; the window is now mapped
  explicitly and re-mapped when the window manager unmaps it, so the pill is
  always on screen. The pill's look is unchanged.
- **CI: Linux engines are built for the portable x86-64 baseline**
  (`GGML_NATIVE=OFF`, `-march=x86-64 -mtune=generic`) for whisper.cpp,
  transcribe.cpp and the native backend, so a release can no longer ship a
  binary that crashes with SIGILL on a user's CPU.

### Added
- **Android: real on-device dictation.** The touch app now captures the
  microphone for real (NDK AAudio through a small C shim — cpal has no
  Android backend), transcribes it on-device (whisper.cpp cross-compiled for
  arm64-v8a with the NDK, shipped inside the APK and unpacked on first run),
  copies the finished text to the clipboard and lists it in History. The
  model (Whisper Tiny EN, 32 MB) is downloaded in-app, never bundled.
- **Android: setup steps + floating bubble.** The Listen tab now walks
  through the three setup steps (microphone permission → model download →
  overlay permission) and explains how to use the app. A floating bubble is
  drawn above other apps (WindowManager overlay) showing the mic state and
  the latest transcript.
- **Qwen3-ASR 0.6B (Q4_K_M)** and **Cactus Whistle 16M** are now real,
  selectable catalog models on Windows and Linux (auto-detect language).

## [2.0.0-alpha.16] — 2026-10-20

### Fixed
- **Dashboard clipped on high-DPI / small windows.** The window minimum was
  applied in *physical* pixels while the Slint layout works in DIPs, so at 125%
  the smallest allowed window was 20% narrower than the layout minimum and the
  right edge (copy / delete / ⋮) was drawn outside the surface. The dashboard
  now opens at its designed 940×700 DIP, is clamped to the monitor work area,
  is centred on first show, and can no longer be resized below the layout
  minimum.
- **‹/› chevron replaced by a hamburger.** Same collapse/expand action, drawn
  three-bar icon, 44×40 touch target, no rotation, nav items never shift.
- Instant sidebar toggle, delete, copy ("Copied" toast) and play/pause.

### Added
- **Touch-first desktop GUI (Windows + Linux).** Scroll views pan by dragging
  (`mouse-drag-pan-enabled`), history rows are 44 DIP, play 44, copy/delete/⋮
  40 with 34 DIP plates, nav items 48, checkboxes/combos 40, sliders 34, seek
  bar 34 with a 14 DIP handle.
- **Adaptive sidebar.** Below 820 DIP the sidebar collapses to the 56 DIP icon
  rail automatically; the persisted user toggle still wins.
- **SenseVoice Small Multilingual** (229 MB, zh/en/ja/ko/yue with auto language
  detect) downloadable in-app on Windows and Linux. CPU execution provider on
  every OS.
- **Android app scaffold** (`android/`) — a new touch-first GUI (bottom
  navigation, record orb, 48 DIP targets), `cargo apk` build, plus a desktop
  preview binary for reviewing the scene without an emulator. Runtime wiring
  and the floating overlay pill are the next milestone.

### Changed
- `parakeet_engine` links ONNX Runtime statically with the DirectML provider on
  Windows; SenseVoice is pinned to the CPU provider there (DirectML
  access-violates on the sense_voice graph).

## [Unreleased] — Widget Polish & Migration Fixes

### Fixed
- **Mic icon state inversion** — The mic icon was showing the wrong SVG based on listening state in the Rust port. Now matches the C++ semantic: idle → simple filled mic; listening → mic with a red crossed-out slash, both with a colored (blue) interior.
- **Tray context menu looked unprofessional** — Rebuilt as a rounded, elevated panel with row-style menu items (icon + label), proper hover state, divider line, and graceful close-on-outside-click / Escape behaviour.
- **Model dropdown was a raw list** — Now styled as a proper popup with rounded corners, drop shadow, hover/active states, scrollable area for long catalogs, grouped section (installed first, then not-installed), status indicators (●/○), and a footer hint.
- **Widget did not look like a widget** — Added drop shadow + subtle top highlight to the pill so it feels like an actual floating overlay rather than an app surface.

### Added
- **Adjustable widget size** — Mirrors C++ `widgetFlexible`. Toggled from the Style tab ("Allow manual resizing of Pill Widget"). When on, hovering the pill edges/corners changes the cursor, and dragging resizes the widget, with width/height persisted to the registry.
- **State-aware model label** — The pill's model label now shows an installation status glyph plus the model size (e.g. `● Whisper Small EN Q5 • 190MB`), with dim color for not-installed models.
- **Dashboard Models tab overhaul** — Installed/available counts, selected-model callout, larger catalog list with status badges, distinct Download/Uninstall buttons, and a "Widget Dropdown Models" section with color-coded chips (local / cloud / favorite) drawn from the persisted `widgetModels` / `cloudWidgetModels` / `favoriteModels` settings.

### Technical
- `widget_flexible`, `pill_width`, `pill_height` settings from `Settings` are now honored at startup; explicit persistent storage hooks were added so resize gestures survive restarts.
- `QuickSttApp` gained resize state (`widget_flexible`, `is_resizing`, `resize_edge`, anchor pos/size/topleft) and a smoothed window-size update path.

## [2.0.0] - Architecture Overhaul
### Changed
- **Massive Architecture Migration:** The entire application has been rewritten from C++ and Qt to pure Rust.
- **Memory Footprint:** Adopted aggressive memory management, utilizing `eframe` softbuffer suspension and `tokio` to achieve sub-5MB idle RAM consumption.
- **GUI Framework:** Shifted from Qt/QML to immediate-mode `egui` and `tray-icon`.
- **Audio Capture:** Shifted from QtAudio to `cpal` WASAPI dual-stream architecture to eliminate continuous overhead.
- **Local STT Engine:** Integrated `whisper-rs` natively instead of relying on FFI subprocesses.
- **Wakeword Engine:** Integrated `livekit-wakeword` (ONNX) natively to replace the old implementations.
- **Environmental Triggers:** Added `tract-onnx` inference for YAMNet-256 to detect snaps, claps, and non-verbal cues.

### Removed
- **Cloud STT Integrations:** Removed OpenAI, Google, ElevenLabs, AssemblyAI, and Sarvam integrations to focus on a 100% local, privacy-first transcription pipeline.
- **Smart Home / Android TV Integration:** Ripped out the Tuya and Android TV remote logic from the core binary.
- **CMake Build Systems:** Eliminated all C++ FFI bindings, reducing the build pipeline to pure Cargo commands.

## 1.5.1

- Restored the native application and server packaging flow
- Added portable bootstrap distribution outputs
- Added LAN UDP discovery with HTTP/TCP package transfer
- Added direct-download fallback packaging
- Added cloud model/provider management groundwork
- Added GPU-aware model catalog scaffolding
- Added Smart Life / Tuya integration groundwork
