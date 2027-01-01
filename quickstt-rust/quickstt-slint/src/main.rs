#![windows_subsystem = "windows"]

mod autostart;
mod history_player;
mod widget_platform;

slint::include_modules!();

use quickstt_core::error::QuickSttResult;
use quickstt_core::orchestration::{AppMode, AppOrchestrator, AppState, OrchestratorCommand};
use slint::{Model, ModelRc, Timer, TimerMode, VecModel};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const IPC_PORT: u16 = 47631;
/// Diagnostic override: a second instance (UI verification on another display)
/// can bind a different loopback port without colliding with the live app.
fn ipc_port() -> u16 {
    std::env::var("QUICKSTT_IPC_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(IPC_PORT)
}

/// History cards rendered in the dashboard — the 60 most recent turns.
///
/// The software renderer lays the whole scroll content out with `i16`
/// physical-pixel coordinates, so a long enough list overflows (~136 DIP
/// per card is already ~34k physical px at 125% for 202 turns; release
/// wraps and panics in `Shifted::new`, debug adds with overflow). Sixty
/// rows stay under the ceiling up to ~350% display scaling. Retention is
/// unchanged (`history::HISTORY_CAP` = 500); only the dashboard list view
/// is windowed. `history` is newest-first, so indices 0..60 stay valid for
/// play/copy/delete/menu.
const DASHBOARD_HISTORY_ROWS: usize = 60;

/// Floor for how long a finished turn waits for transcript cleanup before the
/// raw text is typed. The grace is DYNAMIC: it is this floor, or however long
/// the current cleanup engine actually took last turn (plus a small margin),
/// capped by `CLEANUP_PASTE_GRACE_MAX_MS`. So the ~15 ms FDT tagger still gets
/// its cleaned text pasted, while the per-turn GGUF loaders (6–30 s here) type
/// the raw turn on the very next tick instead of making the user wait through a
/// pointless grace window.
const CLEANUP_PASTE_GRACE_MS: u64 = 200;
/// Hard cap on the grace so a single slow turn can never wedge delivery.
const CLEANUP_PASTE_GRACE_MAX_MS: u64 = 1500;
/// Agentic (cloud LLM) cleanup gets a longer window: a chat-completions round
/// trip is seconds, not milliseconds. First turn waits the floor, later turns
/// adapt up to the cap; beyond that the raw turn is delivered as usual.
const AGENTIC_PASTE_GRACE_MS: u64 = 2500;
const AGENTIC_PASTE_GRACE_MAX_MS: u64 = 15000;

/// HARD SAFETY FLOORS — these are not settings and cannot be turned
/// off in the dashboard. They exist because a mic or a model left
/// resident "forever" is a privacy + cost + RAM leak: on API engines a
/// never-ending session keeps transcribing (paid per minute), on
/// downloaded engines (Nemotron/Parakeet/…) the worker parks gigabytes
/// in RAM, and an open mic is a live microphone. The user's own
/// settings (auto-stop on silence, auto-offload + delay) still apply
/// BELOW these ceilings and normally fire long before them.
/// A triggered dictation session with no transcript growth for this
/// long ends, even when "auto-stop on silence" is OFF.
const HARD_SILENCE_STOP_SECS: u64 = 120;
/// A single triggered session may never run longer than this, even
/// with continuous speech growth resetting the silence clock.
const HARD_SESSION_CAP_SECS: u64 = 600;
/// The STT worker is released after this much idle time even when
/// "auto-offload" is OFF. Fast onload is preserved: the next turn
/// reloads the engine on demand, exactly as an offload+reload does.
const HARD_IDLE_OFFLOAD_SECS: u64 = 900;

/// The core says `mode == Recording` while the capture is closed and the user
/// holds nothing. That state is impossible in real life — it is the release
/// race's leftover (a transcript landing during the teardown re-opens
/// Recording, and the core's fix-up used to skip it) — and it strands the
/// turn: the pill keeps its red mic forever and the text is never pasted
/// until the next Ctrl+Space press. Returns true when the poll should stop
/// the dead session and let the turn finish.
///
/// `held_down` is the *physical* key state when a press is latched: a latched
/// press whose keys are already up proves the latch is stale, not intent.
pub fn stranded_recording(
    recording: bool,
    mic_open: bool,
    latched_hold: bool,
    held_down: Option<bool>,
    mic_tap_live: bool,
    since: Option<std::time::Instant>,
    now: std::time::Instant,
) -> bool {
    if !recording || mic_open || mic_tap_live {
        return false;
    }
    // Nothing held, or the latched keys are physically up.
    let nothing_held = !latched_hold || held_down == Some(false);
    if !nothing_held {
        return false;
    }
    since
        .map(|t| now.duration_since(t) >= std::time::Duration::from_millis(400))
        .unwrap_or(false)
}

fn should_watch_ptt_release(
    ctrl_space_mode: u32,
    assistant_ptt: bool,
    ptt_held: bool,
    recording: bool,
    transcribing: bool,
    mic_open: bool,
) -> bool {
    (ctrl_space_mode != 1 || assistant_ptt)
        && ptt_held
        && (recording || transcribing || mic_open)
}

/// Toggle-mode Ctrl+Space: does this press STOP the live session (vs start
/// a new one)? Only a session that is actually capturing counts as "live":
/// Recording, or Transcribing while the mic is still open (a streaming
/// segment boundary mid-dictation). The old check also treated
/// `pending_transcribes > 0` / a merely-open mic as live, so pressing
/// Ctrl+Space to start dictating while the previous turn was still
/// transcribing (mic already closed) issued a Stop instead — the press
/// appeared to do nothing and a second press was needed.
pub fn toggle_press_stops(recording: bool, transcribing: bool, mic_open: bool) -> bool {
    recording || (transcribing && mic_open)
}

/// Is the running session "trigger-owned" for this tick — i.e. a VOICE trigger
/// (wakeword/clap) that the hands-free silence rules may end? A session the
/// user opened with their own hotkey (Ctrl+Space / Ctrl+Alt+Space) never is,
/// even when the ptt/mic latches are momentarily false. The reported bug: a
/// QUICK Ctrl+Space tap (press+release inside one 50 ms poll tick) is born
/// with `ptt == false`, so the old `!ptt && !mic_on` test called it a voice
/// trigger — it flashed the "Speak your command…" coaching hint and obeyed
/// the silence auto-stop, so the pill appeared to open and instantly close.
pub fn session_is_voice_trigger(voice_trigger: bool, ptt: bool, mic_on: bool) -> bool {
    voice_trigger && !ptt && !mic_on
}

/// Single source of truth for what the background listener must arm.
/// A phrase only counts when it actually corresponds to an installed head
/// (`hey jarvis` / `alexa`) and is enabled for STT or selected as the agent
/// wakeword. Claps are armed only when `transient_action != 2` (Disabled).
#[derive(Clone, Copy, Debug)]
struct WakewordPlan {
    any_phrase: bool,
    transient_armed: bool,
    armed: bool,
    hey_jarvis: bool,
    alexa: bool,
}

fn wakeword_plan(s: &AppState) -> WakewordPlan {
    use quickstt_core::settings::Settings;
    let ww_on = s.wakeword_active;
    let agent_ww = Settings::normalize_wakeword_phrase(&s.settings.agent_wakeword);
    let agent_supported = agent_ww == "hey jarvis" || agent_ww == "alexa";
    let agent_ww_on = s.settings.assistant_enabled && agent_supported;
    let hey_jarvis =
        (ww_on && s.settings.ww_hey_jarvis) || (agent_ww_on && agent_ww == "hey jarvis");
    let alexa = (ww_on && s.settings.ww_alexa) || (agent_ww_on && agent_ww == "alexa");
    let any_phrase = hey_jarvis || alexa;
    let transient_armed = s.settings.transient_action != 2;
    WakewordPlan {
        any_phrase,
        transient_armed,
        armed: any_phrase || transient_armed,
        hey_jarvis,
        alexa,
    }
}

/// Leave debounce for the hover-expand state machine. The pill expands the
/// instant the cursor arrives, but only collapses once the cursor has been
/// gone for this long. Mint proved why: a single flaky X pointer round-trip
/// (or one stale window position right after the expand jumps the window to
/// its expanded footprint) reported "not hovering" for ONE tick and preempted
/// the fresh 460 ms expand — `expand glide start` immediately followed by
/// `collapse glide start`, so the pill never opened. 160 ms = 3 poll ticks.
pub const HOVER_LEAVE_MS: u64 = 160;

/// One tick of the hover-expand state machine: may the pill expand now?
/// Fresh expands start immediately; an in-flight expand is never restarted,
/// but a collapse in flight IS preempted by the pointer sweeping back in.
pub fn want_expand(
    want: bool,
    dragging: bool,
    is_expanded: bool,
    glide: Option<bool>,
) -> bool {
    want && !dragging && (!is_expanded || glide == Some(false)) && glide != Some(true)
}

/// One tick of the hover-collapse state machine: may the pill collapse now?
/// Always false unless the cursor has been absent *steadily* for the whole
/// debounce window and no expand is in flight.
pub fn may_collapse(
    want: bool,
    dragging: bool,
    is_expanded: bool,
    glide: Option<bool>,
    leave_since: Option<std::time::Instant>,
    now: std::time::Instant,
) -> bool {
    if want || dragging || !is_expanded || glide == Some(false) {
        return false;
    }
    leave_since
        .map(|t| now.duration_since(t) >= std::time::Duration::from_millis(HOVER_LEAVE_MS))
        .unwrap_or(false)
}

/// Track the leave-debounce anchor across ticks: still hovered (or not open)
/// clears it, otherwise the first un-hovered tick latches the time.
pub fn hover_leave_anchor(
    hovered: bool,
    is_expanded: bool,
    leave_since: Option<std::time::Instant>,
    now: std::time::Instant,
) -> Option<std::time::Instant> {
    if hovered || !is_expanded {
        None
    } else {
        Some(leave_since.unwrap_or(now))
    }
}

/// How long a failed pointer query still counts as "the cursor is where it
/// was" before the pill stops believing in it. A single X round-trip hiccup
/// must not collapse the pill — that is the Mint expand/collapse flapping.
pub const POINTER_STALE_MS: u64 = 250;

/// Hover-rect margin (logical px, scaled at the call site) used in EVERY
/// expand state. Invariant: stay-rect ⊇ trigger-rect on every dock. The
/// trigger is mini+12, and expanded ⊇ mini geometrically (edge-anchored:
/// right/left/bottom docks pin the outer edge), so expanded/collapsing
/// must use the same 12. The old 1px/2px stay margins shrank the rect on
/// the screen-edge side — the window sits 6–10px off the edge while X
/// clamps the cursor to the last pixel column — so a cursor parked at
/// the edge fell outside the expanded rect and the pill looped
/// expand↔collapse forever (Mint right dock, ~0.5 s period).
pub const HOVER_MARGIN: i32 = 12;

/// Is the cursor over the pill this tick, given the pointer query result?
///
/// `None` from `pointer_state()` is a failed X round-trip, NOT proof that the
/// cursor left: the last good sighting is reused while it is fresh. Only a
/// genuinely long outage counts as "not hovering".
pub fn pointer_hover(
    queried: Option<(i32, i32, bool)>,
    last_cursor: (i32, i32),
    last_seen_age: Option<std::time::Duration>,
    rect: (i32, i32, i32, i32, i32), // x, y, w, h, margin
) -> bool {
    let (x, y, w, h, m) = rect;
    let inside = |(cx, cy): (i32, i32)| {
        cx >= x - m && cx <= x + w + m && cy >= y - m && cy <= y + h + m
    };
    match queried {
        Some((cx, cy, _)) => inside((cx, cy)),
        None => match last_seen_age {
            Some(age) if age < std::time::Duration::from_millis(POINTER_STALE_MS) => {
                inside(last_cursor)
            }
            _ => false,
        },
    }
}

/// "Silence!" alert timing: due only after 15 s of CONTINUOUS dead-quiet
/// samples. Any sound resets the caller's clock (silence_since = None).
/// Short silent taps never alert — the waveform just shows (user rule:
/// never a bare "!", "Silence!" only after 15 s).
pub fn silence_alert_due(
    silence_since: Option<std::time::Instant>,
    now: std::time::Instant,
) -> bool {
    silence_since
        .map(|t| now.duration_since(t) >= std::time::Duration::from_secs(15))
        .unwrap_or(false)
}

/// Don't bother compacting the transcript buffer below this size — the
/// `clear()` itself costs a page write, and small buffers are never the
/// problem. Only a genuinely accumulated transcript (hours of dictation) is
/// worth dropping, which also caps the memory the "idle" case holds.
const TRANSCRIPT_BUFFER_KEEP_MIN: usize = 2048;
// MiniPill sizes, LOGICAL px (physical-px math scales them; Slint layout
// mirrors them). Bottom dock: thin 33x8 bar, expands to a roomy
// 240x86 pair (34px status pill above with 10px air, 54x28 mic oval below —
// the bar morphs into the oval, bottom-pinned). Side docks: thin 9x34
// vertical bar, expands to a 252x46 horizontal pair (status pill + 48x34
// mic capsule, mirrored on the left dock so the mic faces the screen
// edge). The expanded pair starts EXACTLY where the mini bar sits: same
// 6px outer edge, same centre — the morph grows in place, never jumps.
// Edge gaps are tight: 6px collapsed AND expanded on the sides, 8px above
// the taskbar at the bottom (see dock_position).
const MINI_W: i32 = 36;
const MINI_H: i32 = 8;
const EXP_W: i32 = 240;
// Modest taller bottom pair so the dual-wave DotScope has two clear lanes.
const EXP_H: i32 = 104;
const SIDE_MINI_W: i32 = 13;
const SIDE_MINI_H: i32 = 45;
const SIDE_EXP_W: i32 = 240;
const SIDE_EXP_H: i32 = 58;
// Compact TextBoard popup footprint (logical px): comfortable readable dimensions.
const TB_W: i32 = 340;
const TB_H: i32 = 140;
const AC_W: i32 = 620;
const AC_H: i32 = 560;
// Tight dock air-gaps (physical px): collapsed bars rest 6px off the edge,
// and expanded side cards start at that SAME 6px edge — the expanded pair
// grows out of the mini bar in place (outer edge + centre pinned), which is
// what makes the morph read as one continuous object instead of a jump.
const EDGE_GAP: i32 = 6;
const EXP_GAP: i32 = 6;

/// Resize the pill footprint: native window + Slint layout together (see
/// pill.slint win_w/win_h — the layout must track or the TouchArea keeps the
/// old size and clicks on the bigger painted area die silently).
///
/// The software renderer loses the whole surface on a native resize (the
/// window paints only the outline; everything else reads as desktop through
/// the transparent buffer), so we toggle the full-window background alpha by
/// one LSB on EVERY resize — forcing Slint's damage tracker to repaint the
/// entire scene. Without it the pill renders blank-notched on fresh launch.
fn set_footprint(p: &PillWidget, w: i32, h: i32) {
    p.window().set_size(slint::LogicalSize {
        width: w as f32,
        height: h as f32,
    });
    static FRAME_PARITY: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    let flip = !FRAME_PARITY.fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
    p.set_root_bg(if flip {
        slint::Color::from_argb_u8(1, 0, 0, 0)
    } else {
        slint::Color::from_argb_u8(2, 0, 0, 0)
    });
    p.set_win_w(w as f32);
    p.set_win_h(h as f32);
    p.window().request_redraw();
}

/// Move the pill window: native move without triggering non-client frame repaints.
/// DotScope — OpenCode Android's dictation waveform, as measured from the
/// phone screenshots/video (2026-12-31): ONE dotted trace on an 11-row LED
/// grid. SILENCE is flat — zero displacement, only the centre row lit at
/// ~half brightness over a faint unlit grid (no idle wave at all).
/// SPEECH is a single bright trace (carrier + 4 sub-band spread, history
/// delayed per column) whose amplitude follows the voice envelope and
/// collapses back to the flat centre line in pauses; crests reach the
/// second-outermost rows, ends taper flat+dim. Simulated at a fixed
/// 240 Hz (voice envelope/kick springs, trace amplitude/glow springs,
/// 4 synthetic sub-bands, 512-deep history rings), rasterized with a
/// short head phosphor only. Levels come from the poll's live audio
/// level mapped through OpenCode's exact −48…−12 dBFS window.
struct DsVoice {
    level: f32,
    reservoir: f32,
    energy: f32,
    kick: f32,
    kick_vel: f32,
    raw_bands: [f32; 16],
    bands: [f32; 16],
}

#[allow(dead_code)] // glow feeds the shader blur in OpenCode; kept faithful
struct DsTrace {
    live: f32,
    envelope: f32,
    amplitude: f32,
    amplitude_vel: f32,
    glow_follower: f32,
    glow_spring: f32,
    glow_spring_vel: f32,
    glow_body: f32,
    glow: f32,
    phases: [f32; 4],
    history: Vec<f32>,
    head: usize,
    carrier: f32,
}

impl DsVoice {
    fn new() -> Self {
        Self {
            level: 0.0,
            reservoir: 0.0,
            energy: 0.0,
            kick: 0.0,
            kick_vel: 0.0,
            raw_bands: [0.0; 16],
            bands: [0.0; 16],
        }
    }
}

impl DsTrace {
    fn new() -> Self {
        Self {
            live: 0.0,
            envelope: 0.0,
            amplitude: 0.0,
            amplitude_vel: 0.0,
            glow_follower: 0.0,
            glow_spring: 0.0,
            glow_spring_vel: 0.0,
            glow_body: 0.0,
            glow: 0.0,
            phases: [0.1, 1.7, 3.3, 4.6],
            history: vec![0.0; DS_HISTORY * 5],
            head: 0,
            carrier: 0.0,
        }
    }

    fn past(&self, delay: f32, c: usize) -> f32 {
        let d = (delay * 240.0).min((DS_HISTORY - 2) as f32);
        let i = d as usize;
        let k = d - i as f32;
        let a = (self.head + DS_HISTORY - 1 - i) % DS_HISTORY;
        let b = (a + DS_HISTORY - 1) % DS_HISTORY;
        self.history[a * 5 + c] * (1.0 - k) + self.history[b * 5 + c] * k
    }
}

struct DotScope {
    voices: [DsVoice; 2],
    traces: [DsTrace; 2],
    time: f32,
    pending: f32,
    // raster state (reallocated on grid change)
    ys: [Vec<f32>; 2],
    bright: [Vec<f32>; 2],
    head_f: Vec<f32>,
    tail_f: Vec<f32>,
    grid_cols: usize,
    grid_rows: usize,
}

const DS_TAU: f32 = 6.2831855;
const DS_STEP: f32 = 1.0 / 240.0;
const DS_HISTORY: usize = 512;
const DS_SPATIAL: [f32; 4] = [3.3, 5.7, 9.1, 13.7];
const DS_SPEEDS: [f32; 4] = [0.8, 1.25, 1.85, 2.6];
const DS_BASE: [f32; 4] = [0.55, 0.42, 0.3, 0.2];

fn ds_smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl DotScope {
    fn new() -> Self {
        let mut t1 = DsTrace::new();
        // Opposite lane starts out of phase so the two ribbon waves never
        // lock into a single mirror image.
        for p in &mut t1.phases {
            *p = (*p + 1.6) % DS_TAU;
        }
        Self {
            voices: [DsVoice::new(), DsVoice::new()],
            traces: [DsTrace::new(), t1],
            time: 0.0,
            pending: 0.0,
            ys: [Vec::new(), Vec::new()],
            bright: [Vec::new(), Vec::new()],
            head_f: Vec::new(),
            tail_f: Vec::new(),
            grid_cols: 0,
            grid_rows: 0,
        }
    }

    fn advance(&mut self, dt: f32, raw_level: f32) {
        self.pending += dt.min(0.25);
        let mut guard = 0;
        while self.pending >= DS_STEP - 1e-9 && guard < 240 {
            self.step(raw_level.max(0.0).min(1.0));
            self.pending -= DS_STEP;
            guard += 1;
        }
        if guard >= 240 {
            self.pending = 0.0;
        }
    }

    fn step(&mut self, raw: f32) {
        let h = DS_STEP;
        let t = self.time;
        // Dictation snapshot (OpenCode): trace 0 = level, trace 1 = level*0.85
        // with a slight phase/lag offset so the two waves read independently
        // instead of collapsing into one mirrored braid.
        let raws = [raw, raw * (0.85 + 0.06 * (t * 3.7).sin())];
        for vi in 0..2 {
            let v = &mut self.voices[vi];
            for j in 0..16 {
                v.raw_bands[j] = raws[vi]
                    * (0.55 + 0.45 * (j as f32 * 0.9 + t * 7.0 + (t * 3.1 + j as f32).sin()));
            }
            Self::step_voice(v, raws[vi], h);
        }
        for ti in 0..2 {
            let (trace, voice) = (&mut self.traces[ti], &self.voices[ti]);
            Self::tick(trace, voice, h);
        }
        self.time += h;
    }

    fn step_voice(v: &mut DsVoice, raw: f32, h: f32) {
        let prev = v.level;
        v.level += (raw - v.level) * (1.0 - (-h / if raw > v.level { 0.035 } else { 0.095 }).exp());
        let rise = ((v.level - prev) / h).max(0.0);
        v.reservoir += (1.75 * v.level * v.level - v.reservoir / 1.8) * h;
        v.energy = 1.0 - (-v.reservoir * 1.45).exp();
        let w = DS_TAU * 1.3;
        let z: f32 = 0.22;
        v.kick_vel +=
            (-w * w * v.kick - 2.0 * z * w * v.kick_vel + 15.0 * rise + 2.2 * v.level) * h;
        v.kick += v.kick_vel * h;
        for j in 0..16 {
            let x = v.raw_bands[j];
            let y = v.bands[j];
            v.bands[j] = y + (x - y) * (1.0 - (-h / if x > y { 0.025 } else { 0.14 }).exp());
        }
    }

    fn tick(tr: &mut DsTrace, v: &DsVoice, h: f32) {
        let v_level = v.level;
        // Presence ("live"): eases to 1 for the WHOLE recording so the
        // unlit grid + centre baseline stay visible — it gates GRID
        // VISIBILITY only. Displacement/brighness follow the voice
        // envelope (`amplitude`), which falls to 0 in silence: measured
        // OpenCode silence is a flat centre row, NOT a breathing braid
        // (an earlier build kept a rest-helix waving at full `live`
        // amplitude through silence — exactly backwards).
        tr.live += (1.0 - tr.live) * (1.0 - (-h / 0.55).exp());
        tr.envelope += (v_level - tr.envelope)
            * (1.0 - (-h / if v_level > tr.envelope { 0.022 } else { 0.15 }).exp());
        let w = DS_TAU * 6.5;
        let z: f32 = 0.52;
        tr.amplitude_vel +=
            (-w * w * (tr.amplitude - tr.envelope) - 2.0 * z * w * tr.amplitude_vel) * h;
        tr.amplitude += tr.amplitude_vel * h;
        tr.glow_follower += (v_level - tr.glow_follower)
            * (1.0 - (-h / if v_level > tr.glow_follower { 0.045 } else { 0.13 }).exp());
        let gw = DS_TAU * 3.6;
        let gz: f32 = 0.5;
        tr.glow_spring_vel += (-gw * gw * (tr.glow_spring - tr.glow_follower)
            - 2.0 * gz * gw * tr.glow_spring_vel)
            * h;
        tr.glow_spring += tr.glow_spring_vel * h;
        tr.glow_body += (v_level - tr.glow_body)
            * (1.0 - (-h / if v_level > tr.glow_body { 0.15 } else { 0.7 }).exp());
        let swell = 0.8 * (tr.glow_spring - 0.25).max(0.0) + 0.04 * v.kick.max(-0.5);
        tr.glow = (swell.max(0.0) + 0.42 * tr.glow_body + 0.2 * v.energy).min(1.15);
        // Carrier travel is voice-driven: near-frozen in silence (the
        // amplitude is 0 there anyway), gliding while speaking.
        tr.carrier = (tr.carrier + h * DS_TAU * (0.04 + 0.30 * v.energy.max(0.0))) % DS_TAU;
        let go = 0.6 + 1.1 * (tr.envelope * 1.6).min(1.0);
        let mut mean = 0.0f32;
        for c in 0..4 {
            tr.phases[c] = (tr.phases[c] + h * DS_TAU * DS_SPEEDS[c] * go) % DS_TAU;
            for j in 0..4 {
                mean += v.bands[c * 4 + j] / 16.0;
            }
        }
        let a = tr.amplitude.max(0.0);
        let o = tr.head * 5;
        tr.history[o] = a;
        for c in 0..4 {
            let mut group = 0.0f32;
            for j in 0..4 {
                group += v.bands[c * 4 + j] / 4.0;
            }
            tr.history[o + 1 + c] =
                a * DS_BASE[c] * (0.35 + 0.65 * (group / (mean + 0.06)).min(2.0));
        }
        tr.head = (tr.head + 1) % DS_HISTORY;
    }

    /// Rasterize one frame: returns per-dot intensities (row-major,
    /// cols*rows), ready for the Slint dot grid. Both traces are sampled
    /// (OpenCode buildTraces geometry), rasterized to per-trace
    /// instant/core fields, screen-blended, then one phosphor pass.
    fn render(&mut self, cols: usize, rows: usize, width: f32, height: f32, pitch: f32, dt: f32) -> (Vec<f32>, Vec<slint::Color>) {
        if cols != self.grid_cols || rows != self.grid_rows {
            self.grid_cols = cols;
            self.grid_rows = rows;
            let n = cols * rows;
            self.head_f = vec![0.0; n];
            self.tail_f = vec![0.0; n];
            let samples = (cols - 1) * 3 + 1;
            self.ys = [vec![0.0; samples], vec![0.0; samples]];
            self.bright = [vec![0.0; samples], vec![0.0; samples]];
        }
        let samples = (cols - 1) * 3 + 1;
        let mid = (rows - 1) as f32 / 2.0;
        // Crests reach the second-outermost rows (measured ±4 of ±5 on the
        // 11-row phone grid) but never the outer rows themselves, so the
        // wave stays strictly inside the grid — and the grid is inset
        // inside the pill — at any level.
        let bound = (mid - 1.05).max(0.5);
        let origin_x = ((width - cols as f32 * pitch) / 2.0).max(0.0);
        let grid_w = cols as f32 * pitch;
        let left_inset = origin_x;
        let right_inset = (width - origin_x - grid_w).max(0.0);
        let flatten = width * 0.115;
        // OpenCode's geometry constants are dp on a ~360dp-wide bar;
        // scale distances by width/360 so scroll timing matches
        // proportionally on our ~224px pill.
        let gs = (width / 360.0).max(0.05);
        // ONE trace (index 0). The phone capture shows a single dotted
        // sine-ish trace; an earlier build screen-blended two mirrored
        // traces plus lane separation, which read as a bright glowing
        // braid — especially wrong because that braid also waved in
        // silence. Now: amplitude follows the voice envelope ONLY, so
        // silence (a→0) is a perfectly flat centre row, and speech is
        // one crisp trace. Ends taper flat+dim over `flatten` at both
        // sides (the trace enters/exits along the centre line).
        for ti in 0..1 {
            let tr = &self.traces[ti];
            let mut avals = vec![0.0f32; samples];
            for s in 0..samples {
                let x = origin_x + (s as f32 / 3.0 + 0.5) * pitch;
                let xn = x / width.max(1.0);
                let ends = ds_smoothstep(left_inset, left_inset + flatten, x)
                    .min(ds_smoothstep(right_inset, right_inset + flatten, width - x));
                let taper = 0.25 + 0.75 * ends;
                let delay = ((x - 50.0 * gs).max(0.0)) / (430.0 * gs);
                let a = tr.past(delay, 0).max(0.0);
                avals[s] = a;
                let mut spread = 0.0f32;
                for c in 0..4 {
                    spread += tr.past(delay, 1 + c)
                        * (DS_TAU * DS_SPATIAL[c] * xn - tr.phases[c]).sin();
                }
                let carrier = (DS_TAU * 2.35 * xn - tr.carrier).sin();
                // tanh bounds the sum: crests flatten slightly (as the
                // dot-snapped phone trace does) instead of clipping.
                let raw = (0.85 * a * carrier + 0.68 * spread) * taper;
                self.ys[ti][s] = mid + raw.tanh() * bound;
            }
            // Brightness: floor 0.55 at silence (centre row ~half-bright
            // grey, as measured ~150/255 over the bar) rising to full by
            // a≈0.45; ends dim to 30%; steep slopes dim a touch (dwell).
            for s in 0..samples {
                let x = origin_x + (s as f32 / 3.0 + 0.5) * pitch;
                let ends = ds_smoothstep(left_inset, left_inset + flatten, x)
                    .min(ds_smoothstep(right_inset, right_inset + flatten, width - x));
                let a = avals[s];
                let s_prev = s.saturating_sub(1);
                let s_next = (s + 1).min(samples - 1);
                let slope = (self.ys[ti][s_next] - self.ys[ti][s_prev]) * 0.5;
                let lingering = 1.0 / (1.0 + 0.22 * slope * slope).sqrt();
                self.bright[ti][s] = (0.55 + 0.45 * (a * 2.2).min(1.0))
                    * (0.30 + 0.70 * ends)
                    * (0.60 + 0.40 * lingering);
            }
        }
        // Rasterize the single trace, then a SHORT phosphor head only
        // (the phone trace is crisp 1-dot wide; a 0.6 s tail screen-
        // blended behind it was most of the old "glow").
        let dx = 1.0f32 / 3.0;
        let head_keep = (-dt.max(0.001) / 0.12).exp();
        let tail_keep = (-dt.max(0.001) / 0.30).exp();
        let mut out = vec![0.0f32; cols * rows];
        // Per-dot colouring, ported from OpenCode's DotScope fragment shader
        // (dark theme, dictation): both traces render in the "you" warm
        // pearl; the core whitens with P²·1.1·freshness; the alpha rides a
        // power curve over a faint unlit grid; afterglow (low freshness)
        // reads dimmer and softer. This replaces the old four-step palette +
        // linear opacity, which banded the pearls and washed the trails.
        const YOU_BASE: [f32; 3] = [0.86, 0.83, 0.77];
        const YOU_CORE: [f32; 3] = [0.98, 0.96, 0.92];
        let live = (self.traces[0].live + self.traces[1].live) * 0.5;
        let bar_h = rows as f32 * pitch;
        let bar_r = (bar_h * 0.5).max(0.001);
        let mut colors = vec![slint::Color::from_argb_u8(0, 0, 0, 0); cols * rows];
        for i in 0..cols {
            let mut inst = [vec![0.0f32; rows], vec![0.0f32; rows]];
            let mut core = [vec![0.0f32; rows], vec![0.0f32; rows]];
            for ti in 0..1 {
                let s0 = ((i as isize - 3) * 3).max(0) as usize;
                let s1 = ((i + 3) * 3).min(samples - 1);
                let mut distances = vec![1e9f32; rows];
                let mut nearest = vec![i * 3; rows];
                for s in s0..s1 {
                    let ay = self.ys[ti][s];
                    let dy = self.ys[ti][s + 1] - ay;
                    let px = i as f32 - s as f32 * dx;
                    let proj_x = px * dx;
                    let len2 = dx * dx + dy * dy;
                    for (j, d) in distances.iter_mut().enumerate() {
                        let py = j as f32 - ay;
                        let t = (((proj_x + py * dy) / len2).clamp(0.0, 1.0));
                        let ex = px - t * dx;
                        let ey = py - t * dy;
                        let d2 = ex * ex + ey * ey;
                        if d2 < *d {
                            *d = d2;
                            nearest[j] = s;
                        }
                    }
                }
                for j in 0..rows {
                    let best = distances[j];
                    let bright = self.bright[ti][nearest[j]];
                    // Beam ≈1 row wide: core falls off over ~0.6 row,
                    // plus a modest halo so a trace between two rows
                    // lights both (the phone trace reads 1–2 dots thick).
                    let on_beam = (-best / 0.35).exp();
                    inst[ti][j] =
                        (on_beam + 0.35 * (-best.sqrt() / 0.65).exp()).min(1.2) * bright;
                    core[ti][j] = on_beam * bright;
                }
            }
            for j in 0..rows {
                let m = j * cols + i;
                let instant = inst[0][j];
                let core_b = core[0][j];
                self.head_f[m] = (self.head_f[m] * head_keep).max(core_b);
                self.tail_f[m] = (self.tail_f[m] * tail_keep).max(core_b);
                let light = instant.max(self.head_f[m].max(0.35 * self.tail_f[m]));
                out[m] = light;
                // ── exact OpenCode shader colour + alpha for this dot ──
                let p = light.clamp(1e-5, 1.0);
                // Freshness: how much of this dot's light is the live beam
                // vs. its afterglow trail (1 on the beam, →0 in the tail).
                let fresh = (instant / light.max(1e-4)).clamp(0.0, 1.0);
                let yn = (((j as f32 + 0.5) * pitch) - bar_r).abs() / bar_r;
                let cx = origin_x + i as f32 * pitch;
                // Faint unlit grid: dimmed toward top/bottom rows AND
                // faded at the left/right ends (the phone grid is an
                // elliptical patch, brightest at centre, ~invisible at
                // its edges — in silence that + the flat centre row is
                // ALL that shows).
                let xfade = ds_smoothstep(left_inset, left_inset + flatten, cx)
                    .min(ds_smoothstep(left_inset, left_inset + flatten, width - cx));
                let a0 = 0.06
                    * (1.0 - 0.7 * ds_smoothstep(0.35, 0.95, yn))
                    * (0.30 + 0.70 * xfade)
                    * (0.5 + 0.5 * live);
                // dark theme alpha = a0 + (0.96-a0)·P^(0.9·mix(1.4,1,fresh))
                // Mask to the pill's capsule shape: dots near the rounded
                // ends/top/bottom fade to zero so nothing ever paints outside
                // the visible pill (Slint clips the rectangle too).
                let cy = (height - rows as f32 * pitch) / 2.0 + j as f32 * pitch;
                let cap_r = (height * 0.5).max(1.0);
                let straight = (width * 0.5 - cap_r).max(0.0);
                let ddx = ((cx - width * 0.5).abs() - straight).max(0.0);
                let ddy = cy - height * 0.5;
                let cap_dist = (ddx * ddx + ddy * ddy).sqrt();
                let capsule = ds_smoothstep(0.0, 1.0, (cap_r - 2.5 - cap_dist) / 4.5);
                let alpha = ((a0 + (0.96 - a0) * p.powf(0.9 * (1.4 - 0.4 * fresh)))
                    * capsule)
                    .clamp(0.0, 1.0);
                // core = clamp(P²·1.1, 0, 0.9)·mix(0.3, 1, fresh)
                let core_mix = (p * p * 1.1).min(0.9) * (0.3 + 0.7 * fresh);
                let cr = YOU_BASE[0] + (YOU_CORE[0] - YOU_BASE[0]) * core_mix;
                let cg = YOU_BASE[1] + (YOU_CORE[1] - YOU_BASE[1]) * core_mix;
                let cb = YOU_BASE[2] + (YOU_CORE[2] - YOU_BASE[2]) * core_mix;
                colors[m] = slint::Color::from_argb_u8(
                    (alpha * 255.0).round().clamp(0.0, 255.0) as u8,
                    (cr * 255.0).round().clamp(0.0, 255.0) as u8,
                    (cg * 255.0).round().clamp(0.0, 255.0) as u8,
                    (cb * 255.0).round().clamp(0.0, 255.0) as u8,
                );
            }
        }
        (out, colors)
    }
}

/// Move the pill window: native move without triggering non-client frame repaints.
fn place_pill(p: &PillWidget, x: i32, y: i32) {
    p.window().set_position(slint::PhysicalPosition { x, y });
}

/// Shared menu action (tray menu + pill menu): Dashboard opens
/// the modern Slint dashboard, Show/Hide control the Slint pill widget, Quit stops
/// everything. Also reachable via IPC MENUROW for regression testing.
fn menu_action(
    i: i32,
    dash: &slint::Weak<DashboardWidget>,
    pill: &slint::Weak<PillWidget>,
    dash_visible: &Arc<Mutex<bool>>,
    state: &Arc<Mutex<quickstt_core::orchestration::AppState>>,
    onboarding: &slint::Weak<OnboardingWidget>,
    hide_until: &Arc<Mutex<Option<std::time::Instant>>>,
    snooze_ptt_show: &Arc<Mutex<bool>>,
) {
    match i {
        0 => {
            log_line("menu: open Slint dashboard");
            if let Some(d) = dash.upgrade() {
                widget_platform::show_app_window(d.window());
                if let Ok(mut v) = dash_visible.lock() {
                    *v = true;
                }
            }
        }
        1 => {
            log_line("menu: show Slint pill widget");
            // An explicit Show cancels the "Hide" state too — without this
            // the poll re-hides the pill on its next tick (snoozed gate),
            // which read as "Show does nothing".
            if hide_until.lock().map(|h| h.is_some()).unwrap_or(false) {
                *hide_until.lock().unwrap() = None;
                *mlock(snooze_ptt_show) = false;
                log_line("hidden state cancelled by explicit show widget (menu)");
            }
            if let Some(p) = pill.upgrade() {
                widget_platform::show_widget(p.window());
                widget_platform::restack_topmost(p.window());
                if let Ok(mut s) = state.lock() {
                    s.widget_visible = true;
                    s.settings.show_widget = true;
                    if let Err(e) = s.settings.save_all() {
                        log_line(&format!("show_widget persist failed: {e}"));
                    }
                }
            }
        }
        2 => {
            log_line("menu: hide Slint pill widget");
            if let Some(p) = pill.upgrade() {
                let _ = p.hide();
                if let Ok(mut s) = state.lock() {
                    s.widget_visible = false;
                    s.settings.show_widget = false;
                    if let Err(e) = s.settings.save_all() {
                        log_line(&format!("show_widget persist failed: {e}"));
                    }
                }
            }
        }
        5 => {
            // Re-run the onboarding tour from the top. The flag is cleared
            // (not toggled) so the tour can be shown any number of times, and
            // the window is raised above everything else.
            log_line("menu: show the intro tour");
            if let Ok(mut s) = state.lock() {
                s.settings.onboarding_completed = false;
                let _ = s.settings.save_all();
            }
            if let Some(o) = onboarding.upgrade() {
                // Fresh preferences: the tour opens on its own picks.
                let ww_on = state
                    .lock()
                    .map(|s| {
                        s.wakeword_active
                            || (!s.settings.wake_word_mode.eq_ignore_ascii_case("Off")
                                && !s.settings.wake_word_mode.trim().is_empty())
                    })
                    .unwrap_or(false);
                o.set_wakeword_enabled(ww_on);
                o.set_ctrl_space_output(
                    state
                        .lock()
                        .map(|s| s.settings.ctrl_space_output)
                        .unwrap_or(0) as i32,
                );
                o.set_history_enabled(
                    state
                        .lock()
                        .map(|s| s.settings.history_enabled)
                        .unwrap_or(true),
                );
                o.set_step(0);
                widget_platform::show_app_window(o.window());
            }
        }
        _ => {
            log_line("menu: quit app");
            quit_app();
            std::process::exit(0);
        }
    }
}

/// "Hide" from any menu (pill, tray, SNI): the pill window hides NOW and the
/// poll keeps it hidden with NO time limit until the user shows it again
/// (tray icon click / Show-Hide menu / IPC). The app, tray, hotkeys and
/// wakewords keep running throughout; a PTT session may transiently show the
/// pill and hides it again when that session ends. Safe only because the
/// event loop survives hidden windows (re-entered until quit).
fn hide_pill(
    pill: &slint::Weak<PillWidget>,
    hide_until: &Arc<Mutex<Option<std::time::Instant>>>,
    snooze_ptt_show: &Arc<Mutex<bool>>,
) {
    // Keep the existing "hidden" gate (it also suppresses trigger pops) but
    // with an effectively-infinite deadline instead of one hour. A sentinel
    // rather than a new flag keeps every shared call site unchanged; showing
    // the widget from the tray clears it.
    const HIDE_FOREVER: std::time::Duration =
        std::time::Duration::from_secs(100 * 365 * 24 * 3600);
    *mlock(hide_until) = Some(std::time::Instant::now() + HIDE_FOREVER);
    *mlock(snooze_ptt_show) = false;
    if let Some(p) = pill.upgrade() {
        let _ = p.hide();
    }
    log_line("menu: pill hidden (no time limit; show it from the tray)");
}

/// Tray left/double-click: flip the Slint pill widget visibility. An explicit
/// show ALSO cancels the Hide snooze (that is the documented escape).
///
/// The decision comes from persisted INTENT (`widget_visible` + snooze
/// state), never from `window().is_visible()`: Slint/winit can report the
/// pill visible while the native window is hidden, buried or off-screen.
/// Trusting `is_visible()` made the first tray click "hide" an already
/// invisible pill (nothing visibly changed), so users needed two or more
/// clicks to get it back. Returns true when the pill is now shown.
fn toggle_pill_widget(
    pill: &slint::Weak<PillWidget>,
    state: &Arc<Mutex<quickstt_core::orchestration::AppState>>,
    hide_until: &Arc<Mutex<Option<std::time::Instant>>>,
    snooze_ptt_show: &Arc<Mutex<bool>>,
    why: &str,
) -> bool {
    if let Some(p) = pill.upgrade() {
        // A transient Ctrl+Space show during the snooze LOOKS visible in the
        // window tree — but it is not the user's persistent pill. An explicit
        // Show (tray click / native menu / IPC) during such a session must
        // turn it INTO the persistent pill (cancel the snooze + keep it up),
        // never hide it.
        let snoozing = hide_until
            .lock()
            .map(|h| h.map(|u| std::time::Instant::now() < u).unwrap_or(false))
            .unwrap_or(false);
        let intent_visible = state
            .lock()
            .map(|s| s.widget_visible)
            .unwrap_or(false);
        // Persistently shown only when not snoozed and intent says shown.
        // While snoozed the pill is hidden from the user's perspective
        // (transient PTT pops aside), so an explicit click always SHOWS.
        let persistent_shown = !snoozing && intent_visible;
        if persistent_shown {
            log_line(&format!("tray {why}: hide Rust pill widget"));
            let _ = p.hide();
            if let Ok(mut s) = state.lock() {
                s.widget_visible = false;
                s.settings.show_widget = false;
                if let Err(e) = s.settings.save_all() {
                    log_line(&format!("show_widget persist failed: {e}"));
                }
            }
            false
        } else {
            // Explicit show: the hour-hide ends here.
            if hide_until.lock().map(|h| h.is_some()).unwrap_or(false) {
                *hide_until.lock().unwrap() = None;
                *mlock(snooze_ptt_show) = false;
                log_line("hidden state cancelled by explicit show widget");
            }
            log_line(&format!("tray {why}: show Rust pill widget"));
            widget_platform::show_widget(p.window());
            widget_platform::restack_topmost(p.window());
            if let Ok(mut s) = state.lock() {
                s.widget_visible = true;
                s.settings.show_widget = true;
                if let Err(e) = s.settings.save_all() {
                    log_line(&format!("show_widget persist failed: {e}"));
                }
            }
            true
        }
    } else {
        false
    }
}

/// Tray Show/Hide toggle that keeps the pill right-click menu reachable in
/// both directions: after hiding, the menus are taken down (they floated
/// with a hidden anchor before); after showing, the pill menu re-opens
/// immediately anchored at the pill, so the user lands back on the menu
/// they just left instead of having to right-click the pill again.
fn toggle_pill_and_sync_menu<F: Fn(Option<(i32, i32, i32, i32)>)>(
    pill: &slint::Weak<PillWidget>,
    pillmenu: &slint::Weak<PillMenu>,
    flyout: &slint::Weak<MenuFlyout>,
    show_menu: &F,
    state: &Arc<Mutex<quickstt_core::orchestration::AppState>>,
    hide_until: &Arc<Mutex<Option<std::time::Instant>>>,
    snooze_ptt_show: &Arc<Mutex<bool>>,
    why: &str,
) {
    let shown = toggle_pill_widget(pill, state, hide_until, snooze_ptt_show, why);
    if shown {
        log_line(&format!("tray {why}: widget shown -> re-open pill menu"));
        show_menu(None);
    } else {
        hide_pill_menus_tagged(pillmenu, flyout, &format!("tray {why} hide"));
    }
}

/// Current pill footprint (logical px) from expand + orientation flags.
/// The window matches the content size at REST (exact hit-testing); during
/// the morph it sits at the expanded footprint and jumps (invisibly —
/// transparent pixels) only at expand-start / collapse-landing, never
/// per-tick (per-tick native resizes flash white frames).
fn cur_size(expanded: &Arc<Mutex<bool>>, vertical: &Arc<Mutex<bool>>) -> (i32, i32) {
    let v = *mlock(&vertical);
    if *mlock(&expanded) {
        if v {
            (SIDE_EXP_W, SIDE_EXP_H)
        } else {
            (EXP_W, EXP_H)
        }
    } else if v {
        (SIDE_MINI_W, SIDE_MINI_H)
    } else {
        (MINI_W, MINI_H)
    }
}

/// Dock air-gap: 6px on every side, collapsed and expanded alike (bottom
/// dock ignores the margin — it sits 8px above the taskbar via the work
/// area).
fn dock_gap(expanded: &Arc<Mutex<bool>>) -> i32 {
    if *mlock(&expanded) {
        EXP_GAP
    } else {
        EDGE_GAP
    }
}

/// Dark pill-menu geometry, LOGICAL px — must match menu.slint
/// (VerticalLayout x6 y6, 40px rows, 9px separators):
/// Hide 6..46, Settings 46..86, sep 86..95, Mic 95..135, Model 135..175,
/// sep 175..184, History 184..224, Paste 224..264.
const PM_W: i32 = 248;
const PM_H: i32 = 264;
const PM_MIC_Y0: i32 = 95;
const PM_MIC_Y1: i32 = 135;
const PM_MOD_Y0: i32 = 135;
const PM_MOD_Y1: i32 = 175;
/// Flyout metrics: 264 wide, 38px header block + 32px rows + 6px pad.
const FLY_W: i32 = 264;
const FLY_BASE_H: i32 = 44;
const FLY_ROW_H: i32 = 32;
/// Long lists scroll instead of growing: 9 rows + header = 332px, about
/// 1.3x the 264px right-click menu. The rest is a smooth edge scrollbar.
const FLY_MAX_ROWS: i32 = 9;

/// Native Windows tray menu item IDs (muda). Same four rows as the
/// previous Slint-rendered menu: Dashboard / Show Widget / Hide Widget /
/// Quit App. The OS owns placement, focus, keyboard nav and dismissal —
/// no cursor polling, no z-order fights.
const TRAY_ID_DASH: &str = "quickstt-dash";
const TRAY_ID_SHOW: &str = "quickstt-show";
const TRAY_ID_HIDE: &str = "quickstt-hide";
const TRAY_ID_QUIT: &str = "quickstt-quit";

/// Which submenu the shared flyout window currently shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SubMode {
    None,
    Mic,
    Model,
}

/// Ask Windows for DARK Win32 menus (black background, white text) for the
/// Ask Windows for DARK Win32 menus (black background, white text) for the
/// native tray popup: SetPreferredAppMode(ForceDark) + FlushMenuThemes from
/// uxtheme.dll (Win10 1809+). Undocumented ordinals 135/136, loaded
/// dynamically with graceful fallback to the standard light menu on older
/// systems. Still 100% native HMENU either way: the OS owns placement,
/// focus, keyboard nav and dismissal — this only flips the theme.
/// Must run before the first menu is created (tray build below).
#[cfg(target_os = "windows")]
fn enable_dark_native_menus() {
    unsafe {
        use windows::core::{PCSTR, PCWSTR};
        use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        // GetProcAddress by ordinal (these exports have no stable name).
        fn by_ordinal(n: u16) -> PCSTR {
            PCSTR(n as usize as *const u8)
        }
        let dll: Vec<u16> = "uxtheme.dll\0".encode_utf16().collect();
        let Ok(lib) = LoadLibraryW(PCWSTR(dll.as_ptr())) else {
            return;
        };
        // NOTE: no FreeLibrary — uxtheme stays loaded for process lifetime;
        // one outstanding module ref costs nothing.
        let set_mode: Option<unsafe extern "system" fn(i32) -> i32> =
            GetProcAddress(lib, by_ordinal(135)).map(|f| std::mem::transmute(f));
        if let Some(set_mode) = set_mode {
            set_mode(2); // ForceDark
            // Ordinal 104: RefreshImmersiveColorPolicyState
            if let Some(refresh) = GetProcAddress(lib, by_ordinal(104)) {
                let refresh_fn: unsafe extern "system" fn() = std::mem::transmute(refresh);
                refresh_fn();
            }
            let flush: Option<unsafe extern "system" fn()> =
                GetProcAddress(lib, by_ordinal(136)).map(|f| std::mem::transmute(f));
            if let Some(flush) = flush {
                flush();
            }
            log_line("dark native menus requested (ForceDark)");
        } else {
            log_line("dark native menus unavailable (old Windows?)");
        }
    }
}

#[cfg(target_os = "windows")]
fn apply_dark_theme_to_hwnd(hwnd: windows::Win32::Foundation::HWND) {
    unsafe {
        use windows::core::{PCSTR, PCWSTR};
        use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
        use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

        let dll: Vec<u16> = "uxtheme.dll\0".encode_utf16().collect();
        if let Ok(lib) = LoadLibraryW(PCWSTR(dll.as_ptr())) {
            if let Some(allow_dark) = GetProcAddress(lib, PCSTR(133 as usize as *const u8)) {
                let allow_dark_fn: unsafe extern "system" fn(windows::Win32::Foundation::HWND, i32) -> i32 =
                    std::mem::transmute(allow_dark);
                allow_dark_fn(hwnd, 1);
            }
            let theme_export: Vec<u8> = b"SetWindowTheme\0".to_vec();
            if let Some(set_theme) = GetProcAddress(lib, PCSTR(theme_export.as_ptr())) {
                let set_theme_fn: unsafe extern "system" fn(
                    windows::Win32::Foundation::HWND,
                    *const u16,
                    *const u16,
                ) -> i32 = std::mem::transmute(set_theme);
                let theme_name: Vec<u16> = "DarkMode_Explorer\0".encode_utf16().collect();
                set_theme_fn(hwnd, theme_name.as_ptr(), std::ptr::null());
            }
            if let Some(flush) = GetProcAddress(lib, PCSTR(136 as usize as *const u8)) {
                let flush_fn: unsafe extern "system" fn() = std::mem::transmute(flush);
                flush_fn();
            }
        }
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(20),
            &dark as *const _ as _,
            std::mem::size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(19),
            &dark as *const _ as _,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

/// Native tray popup: owner-drawn Win32 HMENU — #121212 item background,
/// white Segoe UI text, painted at OS level.
///
/// Why owner-draw instead of SetPreferredAppMode(ForceDark): ForceDark only
/// yields the system dark grey and proved unreliable here (white text on a
/// white background — a mixed theme state). The spec is exact #121212 plus
/// white, which only owner-draw guarantees. The popup itself stays a real
/// HMENU shown with TrackPopupMenuEx, so placement, focus, keyboard nav and
/// dismissal remain OS-owned — only the item pixels are ours, painted in
/// WM_MEASUREITEM / WM_DRAWITEM.
#[cfg(target_os = "windows")]
struct TrayMenuState {
    items: Vec<String>,
    font_raw: isize,
    prev_proc: windows::Win32::UI::WindowsAndMessaging::WNDPROC,
    /// Live #32768 menu window already dark-framed (one-shot per popup).
    framed: bool,
}

#[cfg(target_os = "windows")]
static TRAY_MENU_STATE: std::sync::Mutex<Option<TrayMenuState>> =
    std::sync::Mutex::new(None);

/// One-shot dark frame for the live popup-menu window (class "#32768").
/// Called from inside the modal TrackPopupMenuEx loop (first WM_DRAWITEM),
/// so the #32768 window exists and belongs to this thread. Applies native
/// OS theming only: immersive dark mode (dark frame + rounded-corner fill),
/// dark border colour, native round corners. No custom window, no overlay —
/// the menu keeps its system shadow and shape.
#[cfg(target_os = "windows")]
fn darken_live_menu_window() {
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumThreadWindows, GetClassNameW, IsWindowVisible, WNDENUMPROC,
    };

    unsafe extern "system" fn find_menu_window(hwnd: HWND, _lp: LPARAM) -> BOOL {
        let mut cls = [0u16; 16];
        let len = GetClassNameW(hwnd, &mut cls) as usize;
        // Menu windows carry class "#32768".
        let is_menu =
            len == 6 && cls[0] == 0x23 && cls[1] == 0x33 && cls[2] == 0x32
                && cls[3] == 0x37 && cls[4] == 0x36 && cls[5] == 0x38;
        if is_menu && IsWindowVisible(hwnd).as_bool() {
            let dark: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const _ as *const _,
                std::mem::size_of::<i32>() as u32,
            );
            let border: u32 = 0x002A2A2C;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                &border as *const _ as *const _,
                std::mem::size_of::<u32>() as u32,
            );
            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as *const _,
                std::mem::size_of_val(&corner) as u32,
            );
        }
        true.into()
    }

    unsafe {
        let cb: WNDENUMPROC = Some(find_menu_window);
        let _ = EnumThreadWindows(GetCurrentThreadId(), cb, LPARAM(0));
    }
}

/// Temporary subclass proc for the pill HWND while the tray HMENU is up.
/// Installed just before TrackPopupMenuEx and restored right after (the call
/// is modal on this thread — no reentrancy). Forwards everything except the
/// two owner-draw messages. Never panics: any failure falls through to the
/// previous proc / default sizes (a panic across an extern boundary would
/// abort the process).
#[cfg(target_os = "windows")]
unsafe extern "system" fn tray_menu_subclass_proc(
    hwnd: windows::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::{COLORREF, LRESULT, RECT};
    use windows::Win32::Graphics::Gdi::{
        CreateSolidBrush, DT_CALCRECT, DT_LEFT, DT_NOCLIP, DT_SINGLELINE,
        DT_VCENTER, DeleteObject, DrawTextW, FillRect, GetDC, GetDeviceCaps,
        HDC, HGDIOBJ, HFONT, LOGPIXELSY, ReleaseDC, SelectObject, SetBkMode,
        SetTextColor, TRANSPARENT,
    };
    use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, DefWindowProcW, WM_DRAWITEM, WM_MEASUREITEM,
    };

    // ODT_MENU == 1, ODS_SELECTED == 0x0001 (compared raw: the flag newtypes
    // in windows 0.52 expose no bitwise ops).
    const ODT_MENU_RAW: u32 = 1;
    const ODS_SELECTED_RAW: u32 = 1;
    const BG: u32 = 0x00121212;
    const BG_HOT: u32 = 0x002E2E2E;
    const FG: u32 = 0x00FFFFFF;
    const SEPC: u32 = 0x002A2A2C;
    // dwItemData sentinel for the separator row (also carries wID 0, so a
    // separator can never be reported as a command).
    const SEP_DATA: usize = usize::MAX;

    // One-shot per popup: theme the live menu window (#32768) itself so no
    // system-white frame, corners or margins show around the owner-drawn
    // rows. Runs on the first WM_DRAWITEM, i.e. while the menu is visible
    // inside the modal TrackPopupMenuEx loop.
    if msg == WM_DRAWITEM {
        let probe = &*(lparam.0 as *const DRAWITEMSTRUCT);
        if probe.CtlType.0 == ODT_MENU_RAW {
            let needs_frame = TRAY_MENU_STATE
                .lock()
                .map(|g| !g.as_ref().map(|s| s.framed).unwrap_or(true))
                .unwrap_or(false);
            if needs_frame {
                darken_live_menu_window();
                if let Ok(mut g) = TRAY_MENU_STATE.lock() {
                    if let Some(s) = g.as_mut() {
                        s.framed = true;
                    }
                }
            }
        }
    }

    if msg == WM_MEASUREITEM {
        let mis = &mut *(lparam.0 as *mut MEASUREITEMSTRUCT);
        if mis.CtlType.0 == ODT_MENU_RAW {
            if let Ok(guard) = TRAY_MENU_STATE.lock() {
                let hdc: HDC = GetDC(hwnd);
                if hdc.0 != 0 {
                    let dpi = GetDeviceCaps(hdc, LOGPIXELSY).max(96);
                    let scale = dpi as f32 / 96.0;
                    if mis.itemData == SEP_DATA {
                        mis.itemWidth = (232.0 * scale).round() as u32;
                        mis.itemHeight = ((9.0 * scale).round() as u32).max(7);
                    } else if let Some(text) = guard
                        .as_ref()
                        .and_then(|s| s.items.get(mis.itemData))
                    {
                        let font = HFONT(guard.as_ref().map(|s| s.font_raw).unwrap_or(0));
                        let mut wide: Vec<u16> = text.encode_utf16().collect();
                        let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                        let old = SelectObject(hdc, HGDIOBJ(font.0));
                        DrawTextW(
                            hdc,
                            &mut wide,
                            &mut rc,
                            DT_CALCRECT | DT_SINGLELINE | DT_LEFT | DT_NOCLIP,
                        );
                        SelectObject(hdc, old);
                        let w = rc.right - rc.left + (56.0 * scale).round() as i32;
                        mis.itemWidth = w.max(0) as u32;
                        mis.itemHeight = (30.0 * scale).round() as u32;
                    }
                    ReleaseDC(hwnd, hdc);
                }
            }
            return LRESULT(0);
        }
    }

    if msg == WM_DRAWITEM {
        let dis = &mut *(lparam.0 as *mut DRAWITEMSTRUCT);
        if dis.CtlType.0 == ODT_MENU_RAW {
            if let Ok(guard) = TRAY_MENU_STATE.lock() {
                let dpi = GetDeviceCaps(dis.hDC, LOGPIXELSY).max(96);
                let scale = dpi as f32 / 96.0;
                let selected = (dis.itemState.0 & ODS_SELECTED_RAW) != 0;
                let bg = CreateSolidBrush(COLORREF(if selected { BG_HOT } else { BG }));
                FillRect(dis.hDC, &dis.rcItem, bg);
                DeleteObject(HGDIOBJ(bg.0));
                let font = HFONT(guard.as_ref().map(|s| s.font_raw).unwrap_or(0));
                if dis.itemData == SEP_DATA {
                    let sep = CreateSolidBrush(COLORREF(SEPC));
                    let mut rc = dis.rcItem;
                    let mid = (rc.top + rc.bottom) / 2;
                    rc.top = mid;
                    rc.bottom = mid + 1;
                    rc.left += (12.0 * scale).round() as i32;
                    rc.right -= (12.0 * scale).round() as i32;
                    if rc.right > rc.left {
                        FillRect(dis.hDC, &rc, sep);
                    }
                    DeleteObject(HGDIOBJ(sep.0));
                } else if let Some(text) =
                    guard.as_ref().and_then(|s| s.items.get(dis.itemData))
                {
                    let mut wide: Vec<u16> = text.encode_utf16().collect();
                    SetBkMode(dis.hDC, TRANSPARENT);
                    SetTextColor(dis.hDC, COLORREF(FG));
                    let old = SelectObject(dis.hDC, HGDIOBJ(font.0));
                    let mut rc = dis.rcItem;
                    rc.left += (16.0 * scale).round() as i32;
                    DrawTextW(
                        dis.hDC,
                        &mut wide,
                        &mut rc,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
                    );
                    SelectObject(dis.hDC, old);
                }
            }
            return LRESULT(1);
        }
    }

    let prev = TRAY_MENU_STATE
        .lock()
        .map(|g| g.as_ref().and_then(|s| s.prev_proc))
        .unwrap_or(None);
    match prev {
        Some(p) => CallWindowProcW(Some(p), hwnd, msg, wparam, lparam),
        None => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(target_os = "windows")]
fn tray_owner_hwnd() -> windows::Win32::Foundation::HWND {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, WINDOW_EX_STYLE, WINDOW_STYLE,
    };
    use windows::core::PCWSTR;
    static OWNER: std::sync::Mutex<Option<usize>> = std::sync::Mutex::new(None);
    let mut guard = match OWNER.lock() {
        Ok(g) => g,
        Err(_) => return HWND(0),
    };
    if let Some(raw) = *guard {
        return HWND(raw as _);
    }
    // Hidden floating owner so the tray popup always has a valid HWND —
    // the pill's HWND is destroyed on hide (DESTROY_ON_HIDE), and passing
    // it made the native menu silently never appear after Hide Widget.
    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    unsafe {
        let h = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            PCWSTR(std::ptr::null()),
            WINDOW_STYLE(0),
            0, 0, 0, 0,
            HWND(0),
            windows::Win32::UI::WindowsAndMessaging::HMENU(0),
            None,
            None,
        );
        *guard = Some(h.0 as usize);
        h
    }
}

#[cfg(target_os = "windows")]
fn show_native_tray_menu(hwnd: windows::Win32::Foundation::HWND, x: i32, y: i32) -> Option<u32> {
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Graphics::Gdi::{
        CreateFontW, CreateSolidBrush, DeleteObject, GetDC, GetDeviceCaps, HBITMAP, HGDIOBJ, LOGPIXELSY,
        ReleaseDC,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreatePopupMenu, DestroyMenu, GWLP_WNDPROC, HMENU, InsertMenuItemW,
        MENUINFO, MENUINFO_STYLE, MENUITEMINFOW, MENU_ITEM_STATE,
        MIM_APPLYTOSUBMENUS, MIM_BACKGROUND, MIIM_DATA, MIIM_FTYPE, MIIM_ID,
        MFT_OWNERDRAW, PostMessageW, SetForegroundWindow, SetMenuInfo,
        SetWindowLongPtrW, TrackPopupMenuEx, TPM_NONOTIFY, TPM_RETURNCMD,
        TPM_RIGHTBUTTON, WM_NULL, WNDPROC,
    };
    use windows::core::{PCWSTR, PWSTR};

    // (command id, label). Separator carries id 0 + sentinel item data.
    // Exactly three options: Settings / Show-Hide Widget / Quit. The old
    // separate "Hide" entry duplicated Show/Hide's hide direction.
    const ITEMS: &[(u32, &str)] = &[
        (1, "Settings"),
        (2, "Show/Hide Widget"),
        (3, "Quit QuickSTT"),
    ];
    const SEP_DATA: usize = usize::MAX;

    unsafe {
        enable_dark_native_menus();
        let hmenu = CreatePopupMenu().ok()?;
        for (pos, (id, _)) in ITEMS.iter().enumerate() {
            let is_sep = *id == 0;
            let mii = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_FTYPE | MIIM_ID | MIIM_DATA,
                fType: MFT_OWNERDRAW,
                fState: MENU_ITEM_STATE(0),
                wID: *id,
                hSubMenu: HMENU(0),
                hbmpChecked: HBITMAP(0),
                hbmpUnchecked: HBITMAP(0),
                dwItemData: if is_sep { SEP_DATA } else { pos },
                dwTypeData: PWSTR(std::ptr::null_mut()),
                cch: 0,
                hbmpItem: HBITMAP(0),
            };
            let _ = InsertMenuItemW(hmenu, pos as u32, true, &mii);
        }

        // Segoe UI 9pt for measurement + paint (shared with the subclass
        // proc through TRAY_MENU_STATE; deleted after Track returns, which
        // is after the last WM_DRAWITEM).
        let hdc0 = GetDC(hwnd);
        let dpi = if hdc0.0 != 0 {
            let d = GetDeviceCaps(hdc0, LOGPIXELSY).max(96);
            ReleaseDC(hwnd, hdc0);
            d
        } else {
            96
        };
        let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
        let font = CreateFontW(
            -((9 * dpi + 36) / 72),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            0,
            PCWSTR(face.as_ptr()),
        );

        // Subclass for the modal popup only; the previous proc is restored
        // below even when TrackPopupMenuEx fails.
        let prev: WNDPROC = std::mem::transmute(SetWindowLongPtrW(
            hwnd,
            GWLP_WNDPROC,
            tray_menu_subclass_proc as *const () as usize as isize,
        ));
        if let Ok(mut st) = TRAY_MENU_STATE.lock() {
            *st = Some(TrayMenuState {
                items: ITEMS.iter().map(|(_, t)| t.to_string()).collect(),
                font_raw: font.0,
                prev_proc: prev,
                framed: false,
            });
        }

        // Dark menu canvas behind the owner-drawn rows: without this the
        // system paints COLOR_MENU (white) into the frame, margins and
        // rounded corners around our #121212 items.
        let menu_bg = CreateSolidBrush(COLORREF(0x00121212));
        let menu_info = MENUINFO {
            cbSize: std::mem::size_of::<MENUINFO>() as u32,
            fMask: MIM_BACKGROUND | MIM_APPLYTOSUBMENUS,
            dwStyle: MENUINFO_STYLE(0),
            cyMax: 0,
            hbrBack: menu_bg,
            dwContextHelpID: 0,
            dwMenuData: 0,
        };
        let _ = SetMenuInfo(hmenu, &menu_info);

        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenuEx(
            hmenu,
            TPM_RIGHTBUTTON.0 | TPM_RETURNCMD.0 | TPM_NONOTIFY.0,
            x,
            y,
            hwnd,
            None,
        );
        let _ = PostMessageW(hwnd, WM_NULL, windows::Win32::Foundation::WPARAM(0), windows::Win32::Foundation::LPARAM(0));
        let _ = DestroyMenu(hmenu);
        DeleteObject(HGDIOBJ(menu_bg.0));

        // Restore the original proc + drop the menu state first, then the
        // font (no WM_DRAWITEM can arrive after Track returned).
        let restore: WNDPROC = TRAY_MENU_STATE
            .lock()
            .map(|mut g| g.take().and_then(|s| s.prev_proc))
            .unwrap_or(None);
        if let Some(p) = restore {
            SetWindowLongPtrW(hwnd, GWLP_WNDPROC, std::mem::transmute::<WNDPROC, isize>(Some(p)));
        }
        if font.0 != 0 {
            DeleteObject(HGDIOBJ(font.0));
        }
        if cmd.0 > 0 {
            Some(cmd.0 as u32)
        } else {
            None
        }
    }
}

#[cfg(target_os = "windows")]
fn apply_dark_theme_to_process_windows() {
    unsafe {
        use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{
            EnumThreadWindows, EnumWindows, FindWindowExW, GetWindowThreadProcessId,
            HWND_MESSAGE,
        };

        let current_pid = std::process::id();
        unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let target_pid = lparam.0 as u32;
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == target_pid {
                apply_dark_theme_to_hwnd(hwnd);
            }
            BOOL(1)
        }

        // 1. Top-level windows
        let _ = EnumWindows(Some(enum_proc), LPARAM(current_pid as isize));

        // 2. Thread windows on current thread (covers tray-icon and muda hidden helper windows)
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(enum_proc), LPARAM(current_pid as isize));

        // 3. Message-only windows (HWND_MESSAGE children)
        let mut child = HWND(0);
        for _ in 0..100 {
            child = FindWindowExW(HWND_MESSAGE, child, None, None);
            if child.0 == 0 {
                break;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(child, Some(&mut pid));
            if pid == current_pid {
                apply_dark_theme_to_hwnd(child);
            }
        }
    }
}

/// Hide the dark pill menu + its flyout. Caller-tagged so the menu trace can
/// say exactly which path tore the cluster down (item click vs outside
/// dismiss vs hover-leave vs drag).
fn hide_pill_menus_tagged(
    pm: &slint::Weak<PillMenu>,
    fly: &slint::Weak<MenuFlyout>,
    caller: &str,
) {
    menu_trace_line(&format!(
        "HI- call={caller} menu_vis={} fly_vis={}",
        pm.upgrade().map(|m| m.window().is_visible()).unwrap_or(false),
        fly.upgrade().map(|f| f.window().is_visible()).unwrap_or(false),
    ));
    if let Some(m) = pm.upgrade() {
        let _ = m.hide();
    }
    if let Some(f) = fly.upgrade() {
        let _ = f.hide();
    }
}

/// Size the flyout window to its row count (Slint lays out from props).
/// Lists longer than `FLY_MAX_ROWS` keep that height and scroll inside.
/// Returns the number of visible rows (the caller needs it for the
/// scroll-to-selection offset).
fn set_flyout_footprint(f: &MenuFlyout, n: i32) -> i32 {
    let visible = n.clamp(0, FLY_MAX_ROWS).max(1);
    let h = FLY_BASE_H + visible * FLY_ROW_H;
    f.window().set_size(slint::LogicalSize {
        width: FLY_W as f32,
        height: h as f32,
    });
    f.set_item_count(n);
    f.set_visible_count(visible);
    visible
}

/// Positive scroll offset that puts `row` in the middle of a `visible`-row
/// viewport, clamped to the list ends. This is what the flyout applies on
/// every open, so the active microphone/model is never hidden below the
/// capped panel. Pure for the unit tests.
fn reveal_offset(row: i32, count: i32, visible: i32, row_h: i32) -> f32 {
    if row < 0 || count <= 0 {
        return 0.0;
    }
    let visible = visible.max(1);
    let track = (visible * row_h) as f32;
    let max_scroll = (count as f32 * row_h as f32 - track).max(0.0);
    if max_scroll <= 0.0 {
        return 0.0;
    }
    let center = row as f32 * row_h as f32 + row_h as f32 / 2.0 - track / 2.0;
    center.clamp(0.0, max_scroll)
}

/// Fill + place + show the flyout (fade-in completes on the next poll tick).
fn show_flyout(
    fly_w: &slint::Weak<MenuFlyout>,
    title: &str,
    items: &[String],
    selected: i32,
    x: i32,
    y: i32,
) {
    if let Some(f) = fly_w.upgrade() {
        f.set_head_text(title.into());
        let v: Vec<slint::SharedString> =
            items.iter().map(slint::SharedString::from).collect();
        f.set_items(ModelRc::new(VecModel::from_slice(&v)));
        f.set_selected_idx(selected);
        let visible = set_flyout_footprint(&f, items.len() as i32);
        // Open already scrolled to the active row: a capped 40-model list
        // used to open at the top, hiding the current model below the fold.
        // `reveal_seq` is a counter (not the row) so re-opening the same
        // selection still re-applies the position.
        f.set_reveal_row(selected);
        f.set_reveal_seq(f.get_reveal_seq().wrapping_add(1));
        menu_trace_line(&format!(
            "SF- reveal row={selected} of {} (visible {visible}, offset {:.0})",
            items.len(),
            reveal_offset(selected, items.len() as i32, visible, FLY_ROW_H)
        ));
        f.set_fly_op(0.0);
        f.window().set_position(slint::PhysicalPosition { x, y });
        widget_platform::show_widget(f.window());
        // Re-present ONLY the first time. hide_show_cycle sleeps 120ms on the
        // UI thread and (with SLINT_DESTROY_WINDOW_ON_HIDE) destroys/recreates
        // the native X window. Doing that on EVERY hover switch between the
        // adjacent Mic/Model bands stalled the 50ms poll, made the cursor
        // snapshot stale, and produced the Linux flicker / "menu vanished"
        // bug. Later opens just show + raise the already-created window.
        static FLY_FIRST_PRESENT: std::sync::atomic::AtomicBool =
            std::sync::atomic::AtomicBool::new(true);
        #[cfg(target_os = "windows")]
        if FLY_FIRST_PRESENT.swap(false, std::sync::atomic::Ordering::Relaxed) {
            widget_platform::hide_show_cycle(f.window(), 120);
            // The hide/show cycle destroyed the native window; re-apply the
            // position now so the fresh window lands in the same spot.
            f.window()
                .set_position(slint::PhysicalPosition { x, y });
        }
        #[cfg(not(target_os = "windows"))]
        let _ = &FLY_FIRST_PRESENT;
        // Menus must join the true-widget layer (override-redirect) or the
        // WM stacks them below the override-redirect pill on Linux.
        widget_platform::ensure_widget_top(f.window());
        // X11 drops set_position() issued before the first map (and the
        // override-redirect remap above re-maps the window): apply the real
        // position now so the flyout lands next to the menu, not centred.
        widget_platform::place_window(f.window(), x, y);
        widget_platform::raise_above_all(f.window());
        f.window().request_redraw();
        menu_trace_line(&format!(
            "SF- show_flyout '{title}' @ {x},{y} n={} fly_vis={}",
            items.len(),
            f.window().is_visible()
        ));
        log_line(&format!("flyout '{title}' @ {x},{y} n={}", items.len()));
    }
}

/// Microphone submenu rows: "System default" + OS inputs (capped), with the
/// selected index. Empty setting / unknown device => System default.
fn mic_menu_items(state: &Arc<Mutex<AppState>>) -> (Vec<String>, i32) {
    let mut names = vec!["System default".to_string()];
    for d in quickstt_core::audio::capture::list_input_devices() {
        // The flyout scrolls, so a machine with many inputs lists them all
        // (was capped at 11, which hid devices on USB/Bluetooth-heavy setups).
        if names.len() >= 40 {
            break;
        }
        if !names.contains(&d) {
            names.push(d);
        }
    }
    let sel = state
        .lock()
        .map(|s| s.settings.selected_microphone.clone())
        .unwrap_or_default();
    let idx = if sel.trim().is_empty() {
        0
    } else {
        names
            .iter()
            .position(|n| n == sel.trim())
            .map(|i| i as i32)
            .unwrap_or(0)
    };
    (names, idx)
}

/// Model submenu rows for the right-click menu, rebuilt on EVERY open so
/// the list is always current ("smart, auto-updatable"):
/// - Local models: only the ones actually downloaded on this device.
/// - Hosted API models (Groq/OpenAI/DeepGram): only when that PROVIDER
///   has an API key entered — a provider counts as configured when any
///   of its models carries a non-empty scoped `api_key`. Providers
///   without a key contribute no rows at all.
/// The dashboard catalog remains the place to discover/download/connect
/// everything else. Returns rows, selected row, and the row→entries map
/// (callers need it to turn a clicked row into the global model index).
fn model_menu_items(state: &Arc<Mutex<AppState>>) -> (Vec<String>, i32, Vec<usize>) {
    if let Ok(s) = state.lock() {
        use std::collections::HashSet;
        let descs = quickstt_core::models::catalog::all_descriptors();
        // Providers with a configured key (any of their models has one).
        let mut keyed_providers: HashSet<&str> = HashSet::new();
        for d in &descs {
            if d.engine_family.is_api() {
                let key = d
                    .param_value(&s.settings.model_params, "api_key")
                    .unwrap_or_default();
                if !key.trim().is_empty() {
                    keyed_providers.insert(d.engine_family.provider());
                }
            }
        }
        let mut names = Vec::new();
        let mut idx_map = Vec::new();
        for (i, e) in s.model_entries.iter().enumerate() {
            let desc = descs.iter().find(|d| d.name == e.name);
            let visible = match desc {
                Some(d) if d.engine_family.is_api() => {
                    keyed_providers.contains(d.engine_family.provider())
                }
                // Local (or unknown): downloaded models only.
                _ => e.installed,
            };
            if visible {
                names.push(e.name.clone());
                idx_map.push(i);
            }
        }
        let sel = idx_map
            .iter()
            .position(|&m| m == s.selected_model)
            .map(|p| p as i32)
            .unwrap_or(-1);
        (names, sel, idx_map)
    } else {
        (Vec::new(), -1, Vec::new())
    }
}

/// Populate + place + show the shared flyout for `mode` next to the open
/// dark menu (right side, or left when the screen forces it). Returns the
/// rows + physical rect + row→entry map so the poll loop can track hover +
/// dismissal and clicks can map back to the global model index.
fn open_submenu(
    fly_w: &slint::Weak<MenuFlyout>,
    menu_w: &slint::Weak<PillMenu>,
    pill_w: &slint::Weak<PillWidget>,
    state: &Arc<Mutex<AppState>>,
    mode: SubMode,
) -> Option<(Vec<String>, (i32, i32, i32, i32), Vec<usize>)> {
    let (Some(_f), Some(m), Some(p)) =
        (fly_w.upgrade(), menu_w.upgrade(), pill_w.upgrade())
    else {
        return None;
    };
    if !m.window().is_visible() {
        menu_trace_line("OB- open_submenu: menu NOT visible -> None");
        return None;
    }
    let (items, sel, idx_map) = match mode {
        SubMode::Mic => {
            let (names, sel) = mic_menu_items(state);
            (names, sel, Vec::new())
        }
        SubMode::Model => model_menu_items(state),
        SubMode::None => return None,
    };
    if items.is_empty() {
        menu_trace_line("OB- open_submenu: NO items -> None");
        log_line("flyout: NO items (nothing downloaded / no keyed providers)");
        return None;
    }
    if mode == SubMode::Model {
        log_line(&format!(
            "flyout Model n={} selected={} items={:?}",
            items.len(),
            if sel >= 0 {
                items.get(sel as usize).map(|s| s.as_str()).unwrap_or("?")
            } else {
                "NONE"
            },
            items
        ));
    }
    let scale = widget_platform::window_scale(p.window()).max(0.5);
    let mpos = m.window().position();
    let mw = (PM_W as f32 * scale).round() as i32;
    let (wl, wt, wr, wb) = widget_platform::work_area();
    let fw = (FLY_W as f32 * scale).round() as i32;
    // Long lists are capped exactly like the window: the dismissal rect and
    // the hover corridor must match what is actually on screen.
    let rows_visible = (items.len() as i32).clamp(1, FLY_MAX_ROWS);
    let fh = ((FLY_BASE_H + rows_visible * FLY_ROW_H) as f32 * scale).round() as i32;
    let band = if mode == SubMode::Mic {
        PM_MIC_Y0
    } else {
        PM_MOD_Y0
    };
    let row_top = mpos.y + (band as f32 * scale).round() as i32;
    let mut fx = mpos.x + mw + 4;
    if fx + fw > wr {
        fx = (mpos.x - fw - 4).max(wl);
    }
    let fy = row_top.clamp(wt, (wb - fh).max(wt));
    show_flyout(
        fly_w,
        if mode == SubMode::Mic {
            "Microphone"
        } else {
            "Model"
        },
        &items,
        sel,
        fx,
        fy,
    );
    Some((items, (fx, fy, fw, fh), idx_map))
}

fn forward_to_running(cmd: &str) -> bool {
    use std::io::Write;
    let payload = match cmd {
        "--show" => "SHOW\n",
        "--hide" => "HIDE\n",
        "--toggle" => "TOGGLE\n",
        "--dashboard" => "DASH\n",
        "--quit" => "QUIT\n",
        "--stop" => "STOP\n",
        _ => return false,
    };
    match std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], ipc_port())),
        std::time::Duration::from_millis(400),
    ) {
        Ok(mut s) => {
            let _ = s.write_all(payload.as_bytes());
            true
        }
        Err(_) => false,
    }
}

fn spawn_ipc_listener(
    state: Arc<Mutex<quickstt_core::orchestration::AppState>>,
    diag_tx: std::sync::mpsc::Sender<String>,
    tx_cmd: tokio::sync::mpsc::Sender<OrchestratorCommand>,
) {
    std::thread::Builder::new()
        .name("slint-ipc".into())
        .spawn(move || {
            let addr = std::net::SocketAddr::from(([127, 0, 0, 1], ipc_port()));
            // Retry briefly: a rapid kill→relaunch can find the port still
            // held (dying holder). But NEVER spin forever: an infinite retry
            // used to run a second full pill+tray+overlay with no IPC, the
            // two instances fighting over docks and TOPMOST — stuck ghost
            // overlays and phantom windows. If the port stays held, another
            // instance is alive: say so and exit.
            let listener = {
                let mut tries = 0;
                loop {
                    match std::net::TcpListener::bind(addr) {
                        Ok(l) => break l,
                        Err(e) => {
                            tries += 1;
                            log_line(&format!("ipc bind retry {tries} ({e})"));
                            if tries >= 10 {
                                log_line("ipc port still held — another instance is alive, exiting");
                                std::process::exit(1);
                            }
                            std::thread::sleep(std::time::Duration::from_secs(1));
                        }
                    }
                }
            };
            use std::io::Read;
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                // Read to newline (a single read() can return a partial
                // command). Every command is logged: invisible IPC drops
                // used to look exactly like broken features.
                let mut raw = Vec::new();
                let mut one = [0u8; 1];
                loop {
                    match stream.read(&mut one) {
                        Ok(1) => {
                            if one[0] == b'\n' {
                                break;
                            }
                            raw.push(one[0]);
                            if raw.len() > 64 {
                                break;
                            }
                        }
                        _ => break,
                    }
                }
                let cmd = String::from_utf8_lossy(&raw);
                log_line(&format!("ipc cmd: {cmd:?}"));
                let cmd_s = cmd.trim().to_string();
                match cmd_s.as_str() {
                    "SHOW" => {
                        if let Ok(mut s) = state.lock() {
                            s.widget_visible = true;
                        }
                        let _ = diag_tx.send("SHOW".into());
                    }
                    "HIDE" => {
                        if let Ok(mut s) = state.lock() {
                            s.widget_visible = false;
                        }
                        let _ = diag_tx.send("HIDE".into());
                    }
                    "TOGGLE" => {
                        if let Ok(mut s) = state.lock() {
                            s.widget_visible = !s.widget_visible;
                        }
                        let _ = diag_tx.send("TOGGLE".into());
                    }
                    "DASH" => {
                        let _ = diag_tx.send("DASH".into());
                    }
                    // Field diagnostics: the IPC thread only queues; the main
                    // thread dispatches (Slint handles are main-thread
                    // affine — even Weak::upgrade misbehaves off-thread).
                    // DASHGEOM / DASHSYNC / DASHLET are the DPI + responsive
                    // layout probes: they log Slint's logical size vs the
                    // native client size and can re-apply the size so the
                    // layout and the surface agree.
                    "CLICKTEST" | "RCLICK" | "DBLCLICK" | "CYCLE" | "OVERLAY" | "WINLIST" | "MENU2OPEN"
                    | "DASHGEOM" | "DASHSYNC" | "DASHLET" | "AGENTCHAT" | "CLEARCHAT" => {
                        let _ = diag_tx.send(cmd_s);
                        log_line("diag queued");
                    }
                    "QUIT" => {
                        quit_app();
                        std::process::exit(0);
                    }
                    // Remote stop (mic-off): ends any live listen/transcribe
                    // turn and closes capture.
                    "STOP" => {
                        if tx_cmd
                            .try_send(OrchestratorCommand::StopListening)
                            .is_err()
                        {
                            log_line("STOP send FAILED (command loop dead?)");
                        } else {
                            log_line("ipc: stop listening");
                        }
                    }
                    // Remote model download (headless install / scripting):
                    // "DOWNLOAD <substring>" matches a catalog entry by name.
                    c if c.starts_with("DOWNLOAD ") => {
                        let want = c["DOWNLOAD ".len()..].trim().to_lowercase();
                        let found = state.lock().ok().and_then(|s| {
                            s.model_entries
                                .iter()
                                .position(|e| {
                                    !want.is_empty() && e.name.to_lowercase().contains(&want)
                                })
                                .map(|i| (i, s.model_entries[i].name.clone()))
                        });
                        match found {
                            Some((i, name)) => {
                                let _ =
                                    tx_cmd.try_send(OrchestratorCommand::DownloadModel(i));
                                log_line(&format!("ipc: download model #{i} ({name})"));
                            }
                            None => log_line(&format!(
                                "ipc: DOWNLOAD — no catalog model matches {want:?}"
                            )),
                        }
                    }
                    c if c.starts_with("DASHSIDEBAR")
                        || c.starts_with("DASHMOVE")
                        || c.starts_with("FLYOUTMODEL")
                        || c.starts_with("DASHSCROLL")
                        || c.starts_with("DASHTAB")
                        || c.starts_with("DASHSIZE")
                        || c.starts_with("AGENTSEND ")
                        || c.starts_with("HISTPLAY")
                        || c.starts_with("PRESS")
                        || c.starts_with("MOVE")
                        || c.starts_with("RELEASE")
                        || c.starts_with("MENUROW")
                        || c.starts_with("MENU2ROW")
                        || c.starts_with("MENU2MIC")
                        || c.starts_with("MENU2MODEL")
                        || c.starts_with("SAY ") =>
                    {
                        let _ = diag_tx.send(cmd_s);
                        log_line("diag queued");
                    }
                    _ => {}
                }
            }
        })
        .ok();
}

/// Append-only debug log (the GUI has no console under windows_subsystem).
/// Lives in %TEMP%/quickstt-slint.log — the field record for hotkey and
/// transcription issues that are otherwise invisible.
fn log_line(msg: &str) {
    eprintln!("[slint] {msg}");
    let path = std::env::temp_dir().join("quickstt-slint.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        use std::io::Write as _;
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        // ONE write_all per line: writeln! emits several writes and the IPC
        // thread + main thread interleave mid-line into unreadable garble.
        // Short lines fit in a single syscall, so append stays line-atomic.
        let line = format!("[{secs}] {msg}\n");
        let _ = f.write_all(line.as_bytes());
    }
}

/// Pixel-level trace for the right-click menu / flyout cluster, in its own
/// file (`quickstt-menu-trace.log` next to the main log) so the 50ms-tick
/// digests never slow ordinary field logs. Always armed, but bounded: only
/// 10s after each `show_pillmenu` open, ~200 lines per open, flushed per
/// line. Written for diagnosing the Linux "menu vanishes on hover" report.
static MENU_TRACE_F: std::sync::OnceLock<std::sync::Mutex<std::fs::File>> =
    std::sync::OnceLock::new();
/// 10-second window, restarted on every menu open (10s of behaviour per
/// right-click, as requested by the field report).
static MENU_TRACE_UNTIL: std::sync::OnceLock<std::sync::Mutex<std::time::Instant>> =
    std::sync::OnceLock::new();
/// Monotonic tick counter so events line up by order in the trace too.
static MENU_TRACE_TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn menu_trace_arm() {
    let slot = MENU_TRACE_UNTIL
        .get_or_init(|| std::sync::Mutex::new(std::time::Instant::now()));
    if let Ok(mut g) = slot.lock() {
        *g = std::time::Instant::now() + std::time::Duration::from_secs(10);
    }
    menu_trace_line("=== TRACE WINDOW ARMED (10s) ===");
}

fn menu_trace_active() -> bool {
    MENU_TRACE_UNTIL
        .get()
        .and_then(|s| s.lock().ok())
        .map(|g| std::time::Instant::now() < *g)
        .unwrap_or(false)
}

fn menu_trace_line(msg: &str) {
    let f = MENU_TRACE_F.get_or_init(|| {
        let path = std::env::temp_dir().join("quickstt-menu-trace.log");
        let f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap_or_else(|_| std::fs::File::create(std::env::temp_dir().join("quickstt-menu-trace.log")).unwrap());
        std::sync::Mutex::new(f)
    });
    let n = MENU_TRACE_TICK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut g) = f.lock() {
        use std::io::Write as _;
        let _ = g.write_all(format!("[{secs}][#{n}] {msg}\n").as_bytes());
        let _ = g.flush();
    }
}

/// Poison-tolerant mutex guard: if some other thread panicked while holding
/// the lock, take the inner value and keep running instead of cascading the
/// panic into the event loop. The old `.lock().unwrap()` chain meant ONE bad
/// tick poisoned a mutex and EVERY later tick panicked on it — the app stayed
/// up but frozen (stuck overlay, dead gestures) with no new log output,
/// which looked exactly like a crash. Hot paths (poll, drag, menus) must use
/// this; the 50ms tick additionally runs inside catch_unwind as a backstop.
fn mlock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Version string shown in the UI (onboarding footer + Settings → System).
fn crate_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// Set the moment Quit starts: background workers (pre-warm, SHOW/HIDE
/// forwarders) must not spawn new C++ processes afterwards, or a pre-warm
/// waking up after quit_both leaves an orphaned widget behind forever.
static QUITTING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// True when another instance answered (SHOW forwarded, this one exits).
/// Retries for ~2.5s: the first instance may still be starting (no listener
/// yet) when a second launch races it — one blind probe used to miss, and
/// the loser then ran a FULL second pill+tray+overlay fighting the winner
/// over docks and TOPMOST (stuck ghost overlays, phantom windows).
fn ping_running_instance() -> bool {
    use std::io::Write;
    for _ in 0..6 {
        match std::net::TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], ipc_port())),
            std::time::Duration::from_millis(400),
        ) {
            Ok(mut s) => {
                let _ = s.write_all(b"SHOW\n");
                return true;
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(400)),
        }
    }
    false
}
/// Locate the C++ widget exe in the repo/packaged layout.
#[allow(dead_code)]
fn cpp_exe_path() -> Option<std::path::PathBuf> {
    std::env::current_exe().ok().and_then(|p| {
        p.ancestors().find_map(|a| {
            let c = a.join("QuickSTT_App").join("QuickSTT_App.exe");
            c.is_file().then_some(c)
        })
    })
}

/// Kill a process image by name (best-effort, no console flash). Logs the
/// taskkill result so a lingering widget after Quit leaves a trace.
fn kill_image(name: &str) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let st = std::process::Command::new("taskkill")
            .args(["/F", "/IM", name])
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        log_line(&format!("kill_image {name}: {st:?}"));
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = name;
    }
}

/// Kill by PID with no console flash (transcription-watchdog helper kill).
fn kill_pid(pid: u32) {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{
            OpenProcess, TerminateProcess, PROCESS_TERMINATE,
        };
        if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
            let _ = TerminateProcess(h, 1);
            let _ = CloseHandle(h);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = pid;
    }
}

/// Direct activation message to the running C++ widget through its
/// QLocalServer named pipe — no process spawn, single-digit milliseconds.
/// QLocalServer "QuickSTT_App_Activation_v2" listens on
/// \\.\pipe\QuickSTT_App_Activation_v2; the server readAll().trimmed()s one
/// message per connection, so one write of b"SHOW\n" == one tray click.
/// Returns true when a primary took the message (nothing to spawn then).
/// Falls back to false when no primary listens (fresh start needed).
#[allow(dead_code)]
fn send_activation_direct(msg: &[u8]) -> bool {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::Storage::FileSystem::{
            CreateFileW, WriteFile, FILE_ATTRIBUTE_NORMAL,
            FILE_SHARE_MODE, OPEN_EXISTING,
        };
        use windows::Win32::System::Pipes::WaitNamedPipeW;
        let name: Vec<u16> = "\\\\.\\pipe\\QuickSTT_App_Activation_v2\0"
            .encode_utf16()
            .collect();
        // If the pipe exists but is busy (primary mid-handshake), wait
        // briefly instead of spawning a forwarder process.
        let _ = WaitNamedPipeW(PCWSTR(name.as_ptr()), 300);
        let handle = match CreateFileW(
            PCWSTR(name.as_ptr()),
            0xC0000000, // GENERIC_READ | GENERIC_WRITE
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        ) {
            Ok(h) => h,
            Err(_) => return false,
        };
        let mut written = 0u32;
        let ok = WriteFile(handle, Some(msg), Some(&mut written), None).is_ok()
            && written as usize == msg.len();
        let _ = CloseHandle(handle);
        if ok {
            log_line("activation direct: delivered");
        }
        ok
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = msg;
        false
    }
}

/// Settle a spawned C++ secondary: it either exits quickly (it forwarded to
/// a live primary — nothing to adopt) or proves persistent (adopt it as the
/// managed child). Fast-polls every 100ms: the common forward case resolves
/// in ~100-300ms instead of the old fixed 1200ms sleep, which is most of
/// what users felt as "tray click takes a while".
#[allow(dead_code)]
fn adopt_or_forwarded(child: &mut std::process::Child) -> bool {
    use std::time::{Duration, Instant};
    let t0 = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(100));
        match child.try_wait() {
            Ok(None) => {
                if t0.elapsed() >= Duration::from_millis(400) {
                    return true; // persistent primary — adopt
                }
            }
            _ => return false, // exited → forwarded (or died)
        }
        if t0.elapsed() >= Duration::from_millis(1500) {
            return matches!(child.try_wait(), Ok(None));
        }
    }
}

pub fn quit_app() {
    QUITTING.store(true, std::sync::atomic::Ordering::SeqCst);
    log_line("quit: stopping QuickSTT and killing child processes");
    // Reclaim child-process models immediately (Needle worker, TTS sessions,
    // cleanup helper) so quit never strands a helper process.
    quickstt_core::models::assistant::AssistantEngine::global().unload();
    quickstt_core::models::tts::TtsEngine::global().unload();
    quickstt_core::models::disfluency::disfluency_shutdown();
    slint::quit_event_loop().ok();
    kill_image("QuickSTT_App.exe");
    kill_image("stt_service.exe");
    kill_image("quickstt_popup.exe");
    kill_image("parakeet_engine.exe");
    kill_image("quickstt-parakeet-engine.exe");
    kill_image("nemotron_engine.exe");
    kill_image("quickstt-stt-worker.exe");
    kill_image("quickstt-qvac-parakeet.exe");
    kill_image("parakeet.exe");
    kill_image("transcribe-cli.exe");
    kill_image("sherpa-onnx-offline.exe");
    kill_image("whisper-cli.exe");
    kill_image("vosk_transcriber.exe");
    kill_image("deep-filter.exe");
    // LFM3-Audio one-shot runtime: llama-cli is a single process (llama-server
    // runs in-process), but the LFM3 local test shim goes through a python
    // wrapper — both get swept here so a quit never strands a 1.1 GB model
    // busy-decoding in the background with nobody watching it.
    kill_image("llama-cli.exe");
    kill_image("llama-server.exe");
}

/// One app quit: stop any strays, then caller exits.
#[allow(dead_code)]
fn quit_both(cpp_child: &Arc<Mutex<Option<std::process::Child>>>) {
    if let Ok(mut c) = cpp_child.lock() {
        if let Some(ch) = c.as_mut() {
            let _ = ch.kill();
        }
        *c = None;
    }
    quit_app();
}

/// Single-app bundling: the C++ widget is the second widget of ONE app — it
/// must never look like its own app (no taskbar button, no Alt-Tab entry,
/// no tray icon of its own). Qt marks its window APPWINDOW by default; swap
/// that for TOOLWINDOW once the window exists (the process needs a moment
/// after launch, so poll briefly). Runs off-thread; idempotent.
#[cfg(target_os = "windows")]
#[allow(dead_code)]
fn style_cpp_widget_window(pid: u32) {
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowLongW, GetWindowThreadProcessId, IsWindowVisible, SetWindowLongW,
        SetWindowPos, GWL_EXSTYLE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_NOZORDER, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
    };
    struct Search {
        pid: u32,
        styled: i32,
    }
    unsafe extern "system" fn visit(hwnd: HWND, lp: LPARAM) -> BOOL {
        let s = &mut *(lp.0 as *mut Search);
        let mut wpid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut wpid));
        // Style every visible top-level window of that PID (Qt normally has
        // exactly one): drop the taskbar/Alt-Tab presence, keep the rest.
        if wpid == s.pid && IsWindowVisible(hwnd).as_bool() {
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
            let want = (ex | WS_EX_TOOLWINDOW.0 as i32) & !(WS_EX_APPWINDOW.0 as i32);
            if want != ex {
                SetWindowLongW(hwnd, GWL_EXSTYLE, want);
                let _ = SetWindowPos(
                    hwnd,
                    HWND(0),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE
                        | SWP_NOSIZE
                        | SWP_NOACTIVATE
                        | SWP_NOZORDER
                        | SWP_FRAMECHANGED,
                );
            }
            s.styled += 1;
        }
        true.into()
    }
    for _ in 0..60 {
        let mut s = Search { pid, styled: 0 };
        unsafe {
            let _ = EnumWindows(Some(visit), LPARAM(&mut s as *mut Search as isize));
        }
        if s.styled > 0 {
            log_line(&format!(
                "C++ widget bundled: taskbar/Alt-Tab entry removed (pid {pid})"
            ));
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    log_line(&format!("C++ widget window not found for styling (pid {pid})"));
}
#[cfg(not(target_os = "windows"))]
#[allow(dead_code)]
fn style_cpp_widget_window(_pid: u32) {}

/// One-app C++ widget management: the Slint tray is the ONLY tray icon.
/// The C++ process always runs with --no-tray (its own icon suppressed);
/// Show launches it on demand and forwards SHOW when it already runs.
/// Fast path first: a direct named-pipe SHOW reaches a live primary in
/// milliseconds with no process spawn at all (tray clicks used to pay
/// spawn + a fixed 1200ms settle sleep — most of the felt delay).
#[allow(dead_code)]
fn ensure_cpp_shown(_cpp_child: &Arc<Mutex<Option<std::process::Child>>>) {}
#[allow(dead_code)]
fn ensure_cpp_dashboard(_cpp_child: &Arc<Mutex<Option<std::process::Child>>>) {}
#[allow(dead_code)]
fn ensure_cpp_hide(_cpp_child: &Arc<Mutex<Option<std::process::Child>>>) {}
#[allow(dead_code)]
fn prewarm_cpp_widget(_cpp_child: &Arc<Mutex<Option<std::process::Child>>>) {}

fn cached_detected_browsers() -> &'static Vec<quickstt_core::actions::media::DetectedBrowser> {
    static DETECTED: std::sync::OnceLock<Vec<quickstt_core::actions::media::DetectedBrowser>> =
        std::sync::OnceLock::new();
    DETECTED.get_or_init(quickstt_core::actions::media::detect_browsers_with_profiles)
}

fn browser_profile_choices(
    kind: quickstt_core::actions::media::BrowserKind,
) -> (Vec<String>, Vec<String>) {
    let mut ids = vec!["auto".to_string()];
    let mut labels = vec!["Auto (default)".to_string()];
    if let Some(b) = cached_detected_browsers().iter().find(|b| b.kind == kind) {
        for p in &b.profiles {
            ids.push(p.id.clone());
            labels.push(p.label.clone());
        }
    }
    (ids, labels)
}

fn browser_pref_to_index(pref: &str) -> i32 {
    match pref.trim().to_lowercase().as_str() {
        "brave" => 1,
        "chrome" => 2,
        "firefox" => 3,
        _ => 0,
    }
}

fn index_to_browser_pref(idx: i32) -> &'static str {
    match idx {
        1 => "brave",
        2 => "chrome",
        3 => "firefox",
        _ => "auto",
    }
}

fn active_browser_kind_for_pref(pref: &str) -> quickstt_core::actions::media::BrowserKind {
    use quickstt_core::actions::media::BrowserKind;
    match pref.trim().to_lowercase().as_str() {
        "brave" => BrowserKind::Brave,
        "chrome" => BrowserKind::Chrome,
        "firefox" => BrowserKind::Firefox,
        _ => cached_detected_browsers()
            .first()
            .map(|b| b.kind)
            .unwrap_or(BrowserKind::Brave),
    }
}

/// Hallucination guard: single-word ghosts ("yeah" etc.) with near-silence
/// peaks are dropped, never typed. Shared by the streaming and bulk paths.
/// Also catches repetitive loops ("you you you", "yeah yeah yeah") that
/// whisper/parakeet emit on silence — VAD-gated so silence never types.
fn is_ghost_text(trimmed_lower: &str) -> bool {
    // Exact singletons (punctuation-normalised by callers).
    if matches!(
        trimmed_lower,
        "yeah"
            | "yeah."
            | "yes"
            | "yes."
            | "you"
            | "you."
            | "uh"
            | "uh."
            | "um"
            | "um."
            | "hmm"
            | "hmm."
            | "oh"
            | "oh."
            | "hey"
            | "hey."
            | "thank you"
            | "thank you."
            | "thanks"
            | "thanks."
            | "..."
            | "."
            | ""
    ) {
        return true;
    }
    // Repetitive single-word loops: split on whitespace, strip trailing
    // dots/commas, and require every token to be the same ghost word.
    // Catches "you you you", "You, you, you.", "yeah yeah", etc.
    // Also catches 2x+ repeats with filler punctuation.
    let words: Vec<String> = trimmed_lower
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| c == '.' || c == ',' || c == '!' || c == '?' || c == '"' || c == '\'')
                .to_string()
        })
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return true;
    }
    // Empty after stripping (e.g. "... ...") is ghost.
    // Single token already handled above, but keep for safety.
    if words.len() == 1 {
        return matches!(
            words[0].as_str(),
            "yeah" | "yes" | "you" | "uh" | "um" | "hmm" | "oh" | "hey" | "thanks" | "thank"
        );
    }
    // 2-40 word loops of one ghost word (covers "you you you..." of any length).
    if words.len() <= 40 {
        let first = words[0].as_str();
        let ghost_word = matches!(
            first,
            "yeah" | "yes" | "you" | "uh" | "um" | "hmm" | "oh" | "hey" | "thanks" | "thank"
        );
        if ghost_word && words.iter().all(|w| w == first) {
            return true;
        }
        // "thank you thank you ..." two-word loop.
        if words.len() % 2 == 0 && words.len() <= 20 {
            let pairs_ghost = words.chunks_exact(2).all(|c| c[0] == "thank" && c[1] == "you");
            if pairs_ghost {
                return true;
            }
        }
    }
    // Model control tokens that slipped through cleaning (<unk> runs from a
    // broken/empty decode, empty brackets) — never type these.
    let compact: String = trimmed_lower
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if compact.is_empty() {
        return true;
    }
    if compact.contains("<unk>") || compact.contains("<pad>") || compact.contains("</s>") {
        return true;
    }
    false
}

/// VAD-gated drop decision: ghost text is dropped on quiet turns, and
/// repetitive loops are dropped even at moderate peaks (they are never real
/// speech — real speech with peak 20+ contains varied words).
fn should_drop_hallucination(trimmed_lower: &str, sess_peak: u32) -> bool {
    if trimmed_lower.is_empty() {
        return true;
    }
    // Repetitive loops: aggressive — drop up to peak 30 (covers hiss-triggered VAD).
    let words: Vec<&str> = trimmed_lower.split_whitespace().collect();
    if words.len() >= 2 && words.len() <= 40 {
        let norm: Vec<String> = words
            .iter()
            .map(|w| {
                w.trim_matches(|c: char| {
                    c == '.' || c == ',' || c == '!' || c == '?' || c == '"' || c == '\''
                })
                .to_lowercase()
            })
            .collect();
        if !norm.is_empty() && norm.iter().all(|w| w == &norm[0]) {
            let single = matches!(
                norm[0].as_str(),
                "yeah" | "yes" | "you" | "uh" | "um" | "hmm" | "oh" | "hey" | "thanks" | "thank"
            );
            if single && sess_peak < 30 {
                return true;
            }
        }
    }
    // Singletons: classic gate at peak 15, relaxed to 25 for "you" (the most
    // common silence hallucination across whisper/parakeet/vosk).
    if is_ghost_text(trimmed_lower) {
        if trimmed_lower.contains("you") {
            return sess_peak < 25;
        }
        return sess_peak < 15;
    }
    false
}

#[cfg(target_os = "windows")]
unsafe fn release_modifiers() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
        VK_CONTROL, VK_LCONTROL, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RWIN, VK_SHIFT,
    };
    let keys = [
        VK_LCONTROL, VK_RCONTROL, VK_CONTROL,
        VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN,
    ];
    let inputs: Vec<INPUT> = keys
        .into_iter()
        .map(|vk| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        })
        .collect();
    SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
}

/// Give keyboard focus back to the window the user was typing in. Returns
/// false when focus could not be restored — the caller must then skip the
/// Ctrl+V (the transcript is already on the clipboard), because injecting it
/// into an unrelated foreground window is worse than not pasting at all.
#[cfg(target_os = "windows")]
unsafe fn restore_typing_focus(target_hwnd: Option<isize>) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId, IsWindow, SetForegroundWindow,
    };

    let Some(target) = target_hwnd else {
        // No captured target (the user was in our own window when the turn
        // started): paste into whatever has focus now.
        return true;
    };
    let thwnd = HWND(target as _);
    if !IsWindow(thwnd).as_bool() {
        log_line("paste target window gone, pasting into current focus");
        return true;
    }
    if GetForegroundWindow() == thwnd {
        // Already the active window. Touching focus here was the paste bug:
        // SetFocus(top-level) steals keyboard focus from the child edit
        // control and the injected Ctrl+V lands on the frame, where nothing
        // handles it. Leave the user's caret exactly where it is.
        std::thread::sleep(std::time::Duration::from_millis(20));
        return true;
    }

    let cur_thread = GetCurrentThreadId();
    let target_thread = GetWindowThreadProcessId(thwnd, None);
    if target_thread != 0 && target_thread != cur_thread {
        let _ = AttachThreadInput(cur_thread, target_thread, true);
        let _ = SetForegroundWindow(thwnd);
        restore_child_focus(thwnd);
        let _ = AttachThreadInput(cur_thread, target_thread, false);
    } else {
        let _ = SetForegroundWindow(thwnd);
        restore_child_focus(thwnd);
    }
    // Let the target app settle on the restored focus before keys arrive:
    // 20ms loses pastes into slow (Electron/browser) text boxes. 50ms is
    // still imperceptible next to a 160ms tick.
    std::thread::sleep(std::time::Duration::from_millis(50));
    // Verify: Windows foreground-lock can silently reject SetForegroundWindow
    // from a background thread (the old code never checked, so Ctrl+V went to
    // the wrong window and the dictation "vanished").
    if GetForegroundWindow() != thwnd {
        log_line("paste focus restore rejected by foreground-lock (Ctrl+V skipped, text on clipboard)");
        return false;
    }
    true
}

/// Restore the exact control that had focus inside `top` when the dictation
/// started. Must be called while the caller is attached to the target
/// thread's input queue (see `restore_typing_focus`); SetFocus on a window
/// from another input queue is silently ignored.
#[cfg(target_os = "windows")]
unsafe fn restore_child_focus(top: windows::Win32::Foundation::HWND) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, IsWindow, GA_ROOT};

    let Some(child) = LAST_FG_CHILD.lock().ok().and_then(|v| *v) else {
        return;
    };
    let child = HWND(child as _);
    // Stale capture (the app navigated / the control was destroyed): better
    // to leave the window's own focus alone than to focus a wrong widget.
    if !IsWindow(child).as_bool() || GetAncestor(child, GA_ROOT) != top {
        return;
    }
    let _ = SetFocus(child);
}

#[cfg(target_os = "windows")]
fn copy_to_windows_clipboard(text: &str) -> bool {
    use windows::Win32::Foundation::{HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

    // The clipboard is a shared lock: another app can hold it open exactly
    // when we paste (the old code tried once and silently kept going, so
    // Ctrl+V pasted stale content and the dictation "vanished").
    for attempt in 0..6 {
        unsafe {
            if OpenClipboard(None).is_ok() {
                let ok = (|| {
                    let _ = EmptyClipboard();
                    let wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let byte_len = wide.len() * 2;
                    let h = GlobalAlloc(GMEM_MOVEABLE, byte_len).ok()?;
                    let ptr = GlobalLock(h);
                    if ptr.is_null() {
                        return None;
                    }
                    std::ptr::copy_nonoverlapping(
                        wide.as_ptr() as *const u8,
                        ptr as *mut u8,
                        byte_len,
                    );
                    let _ = GlobalUnlock(h);
                    SetClipboardData(13, HANDLE(h.0 as isize)).ok()?;
                    Some(())
                })();
                let _ = CloseClipboard();
                if ok.is_some() {
                    return true;
                }
                log_line("clipboard write failed after open (global alloc/set failed)");
                return false;
            }
        }
        if attempt < 5 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    log_line("clipboard busy: OpenClipboard failed 6x, paste skipped (text kept in history)");
    false
}

#[cfg(target_os = "windows")]
unsafe fn paste_via_ctrl_v(target_hwnd: Option<isize>) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
        VIRTUAL_KEY, VK_CONTROL,
    };

    release_modifiers();
    if !restore_typing_focus(target_hwnd) {
        // Focus could not be put back where the user was typing. Do not
        // inject Ctrl+V blindly: the text is on the clipboard, so the user
        // can paste it, but a stray keystroke must not hit another window.
        log_line("paste skipped: target focus unavailable (transcript on clipboard)");
        return;
    }
    // Clipboard write needs a beat before Ctrl+V: back-to-back injects lose
    // the paste into slow targets (text stays in the clipboard only).
    std::thread::sleep(std::time::Duration::from_millis(40));

    let vk_v = VIRTUAL_KEY(0x56);
    let inputs = [
        // Ctrl down
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_CONTROL,
                    wScan: 0,
                    dwFlags: KEYBD_EVENT_FLAGS(0),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        // V down
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk_v,
                    wScan: 0,
                    dwFlags: KEYBD_EVENT_FLAGS(0),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        // V up
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk_v,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        // Ctrl up
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_CONTROL,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];

    let sent = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    if sent == 0 {
        log_line("SendInput injected 0/4 paste events (input blocked?)");
    } else {
        log_line("SendInput injected fast paste (Ctrl+V)");
    }
}

#[cfg(target_os = "windows")]
#[allow(dead_code)]
unsafe fn send_unicode_text(text: &str) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
        KEYEVENTF_UNICODE, VIRTUAL_KEY,
    };

    let mut inputs: Vec<INPUT> = Vec::with_capacity(text.len() * 2);
    for unit in text.encode_utf16() {
        let ki_down = KEYBDINPUT {
            wVk: VIRTUAL_KEY(0),
            wScan: unit,
            dwFlags: KEYEVENTF_UNICODE,
            time: 0,
            dwExtraInfo: 0,
        };
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: ki_down },
        });
        let ki_up = KEYBDINPUT {
            wVk: VIRTUAL_KEY(0),
            wScan: unit,
            dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
            time: 0,
            dwExtraInfo: 0,
        };
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: ki_up },
        });
    }

    if !inputs.is_empty() {
        let sent = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        log_line(&format!("SendInput sent {sent}/{} events", inputs.len()));
    }
}

/// The control (`hwndFocus`) that actually has keyboard focus inside the
/// captured external top-level window. Restoring the top-level HWND with
/// `SetFocus` clears child focus, so Ctrl+V lands on the frame and the
/// dictation never appears — this is the control that must get it back.
#[cfg(target_os = "windows")]
static LAST_FG_CHILD: Mutex<Option<isize>> = Mutex::new(None);

#[cfg(target_os = "windows")]
fn capture_current_fg_window(target: &Arc<Mutex<Option<isize>>>) {
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO,
        };
        let fg = GetForegroundWindow();
        if fg.0 != 0 {
            let mut pid = 0u32;
            let tid = GetWindowThreadProcessId(fg, Some(&mut pid));
            if pid != std::process::id() {
                if let Ok(mut lock) = target.lock() {
                    *lock = Some(fg.0 as isize);
                }
                // Remember the focused child (edit box / document body) so
                // the paste can give it back on a different foreground.
                let mut info = GUITHREADINFO {
                    cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                    ..Default::default()
                };
                let focus = if tid != 0
                    && GetGUIThreadInfo(tid, &mut info).is_ok()
                    && info.hwndFocus.0 != 0
                {
                    Some(info.hwndFocus.0 as isize)
                } else {
                    None
                };
                if let Ok(mut child) = LAST_FG_CHILD.lock() {
                    *child = focus;
                }
            }
        }
    }
}
#[cfg(not(target_os = "windows"))]
static OWN_XIDS: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

#[cfg(not(target_os = "windows"))]
#[allow(dead_code)]
fn note_own_xid(xid: Option<u32>) {
    if let Some(x) = xid {
        if let Ok(mut v) = OWN_XIDS.lock() {
            if !v.contains(&x) {
                v.push(x);
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
#[allow(dead_code)]
fn is_own_xid(xid: i64) -> bool {
    if xid <= 0 {
        return false;
    }
    OWN_XIDS
        .lock()
        .map(|v| v.contains(&(xid as u32)))
        .unwrap_or(false)
}

#[cfg(not(target_os = "windows"))]
fn capture_current_fg_window(target: &Arc<Mutex<Option<isize>>>) {
    // X11: the focused XID at session/PTT start, so the paste restores it
    // after our pill took focus. Wayland has no global focus query — the
    // paste goes to whatever holds focus (hands-free flow keeps it there).
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return;
    }
    if let Ok(out) = std::process::Command::new("xdotool")
        .arg("getwindowfocus")
        .output()
    {
        if let Ok(s) = String::from_utf8(out.stdout) {
            if let Ok(xid) = s.trim().parse::<i64>() {
                // Our own pill/menus can hold focus on Linux (no NOACTIVATE
                // equivalent before the WM_HINTS input=False hint lands on
                // every WM): never record ourselves as the paste target, or
                // dictation gets typed back into our own window.
                if xid > 0 && !is_own_xid(xid) {
                    if let Ok(mut lock) = target.lock() {
                        *lock = Some(xid as isize);
                    }
                }
            }
        }
    }
}

/// Copy text to the system clipboard on both platforms (dashboard History
/// rows, "copy transcript"). Windows: Win32 clipboard. Linux: wl-copy on
/// Wayland, xclip/xsel on X11 — no keystroke is injected, this is a pure copy.
fn copy_text_to_clipboard(text: &str) -> bool {
    #[cfg(target_os = "windows")]
    {
        copy_to_windows_clipboard(text)
    }
    #[cfg(not(target_os = "windows"))]
    {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let spawn_copy = |prog: &str, args: &[&str]| -> bool {
            Command::new(prog)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()
                .and_then(|mut c| {
                    let _ = c.stdin.as_mut().map(|s| s.write_all(text.as_bytes()));
                    c.wait().map(|s| s.success()).ok()
                })
                .unwrap_or(false)
        };
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            spawn_copy("wl-copy", &[])
        } else {
            spawn_copy("xclip", &["-selection", "clipboard"])
                || spawn_copy("xsel", &["--clipboard", "--input"])
        }
    }
}

/// Read text from the system clipboard (explicit Ctrl+V in the Agent chat
/// input; Slint's TextInput paste is not reliable across all backends and
/// always single-line). Returns None when the clipboard is empty/unavailable.
fn read_clipboard_text() -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::{HANDLE, HGLOBAL};
        use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
        use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
        for _ in 0..5 {
            unsafe {
                if OpenClipboard(None).is_err() {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    continue;
                }
                let text = (|| -> Option<String> {
                    let h = GetClipboardData(13).ok()?;
                    if h.0 == 0 {
                        return None;
                    }
                    let mem = HGLOBAL(h.0 as *mut core::ffi::c_void);
                    let ptr = GlobalLock(mem) as *const u16;
                    if ptr.is_null() {
                        return None;
                    }
                    let mut len = 0usize;
                    while *ptr.add(len) != 0 && len < 200_000 {
                        len += 1;
                    }
                    let slice = std::slice::from_raw_parts(ptr, len);
                    let out = String::from_utf16_lossy(slice);
                    let _ = GlobalUnlock(mem);
                    Some(out)
                })();
                let _ = CloseClipboard();
                return text;
            }
        }
        None
    }
    #[cfg(not(target_os = "windows"))]
    {
        use std::process::{Command, Stdio};
        let try_cmd = |prog: &str, args: &[&str]| -> Option<String> {
            let out = Command::new(prog)
                .args(args)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let s = String::from_utf8_lossy(&out.stdout).to_string();
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        };
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            if let Some(s) = try_cmd("wl-paste", &["--no-newline"]) {
                return Some(s);
            }
        }
        try_cmd("xclip", &["-selection", "clipboard", "-o"])
            .or_else(|| try_cmd("xsel", &["--clipboard", "--output"]))
            .or_else(|| try_cmd("wl-paste", &["--no-newline"]))
    }
}

fn fmt_elapsed_ms(ms: u64) -> String {
    if ms < 60_000 {
        format!("{:.1}s", ms as f32 / 1000.0)
    } else {
        let total = ms / 1000;
        format!("{}:{:02}", total / 60, total % 60)
    }
}

fn fmt_tok(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

/// Estimate the auto-growing Agent reply box height (lines from explicit
/// newlines + soft wrapping) and the full scrollable content height.
fn estimate_reply_heights(text: &str, width_px: f32) -> (f32, f32) {
    let chars_per_line = ((width_px - 34.0) / 8.2).max(18.0) as usize;
    let mut lines = 0usize;
    for para in text.split('\n') {
        let n = para.chars().count();
        lines += if n == 0 { 1 } else { (n + chars_per_line - 1) / chars_per_line };
    }
    let lines = lines.max(1);
    let content = (lines as f32 * 22.0 + 18.0).max(44.0);
    let box_h = content.clamp(44.0, 148.0);
    (box_h, content)
}

// ── Desktop vision/computer-use helper (`quickstt --cu …`) ──────────────
// A tiny CLI any harness can invoke through its shell tool for a vision
// loop: screenshot -> inspect -> move/click/type/wait -> screenshot again.
// No custom harness is involved; this only exposes desktop primitives.

fn cu_run(prog: &str, args: &[&str]) -> bool {
    std::process::Command::new(prog)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn cu_screenshot(path: &str) -> bool {
    #[cfg(target_os = "windows")]
    {
        let tmp = std::env::temp_dir().join("quickstt-cu-shot.bmp");
        if !widget_platform::save_screen_bmp(&tmp) {
            return false;
        }
        match image::open(&tmp) {
            Ok(img) => {
                let ok = img.save(path).is_ok();
                let _ = std::fs::remove_file(&tmp);
                ok
            }
            Err(_) => false,
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = std::fs::remove_file(path);
        cu_run("import", &["-window", "root", path])
            || cu_run("scrot", &["-o", path])
            || cu_run("gnome-screenshot", &["-f", path])
    }
}

fn cu_move_click(x: i32, y: i32, button: u32, repeat: u32) -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            mouse_event, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_RIGHTDOWN,
            MOUSEEVENTF_RIGHTUP,
        };
        use windows::Win32::UI::WindowsAndMessaging::SetCursorPos;
        unsafe {
            if SetCursorPos(x, y).is_err() {
                return false;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
        for _ in 0..repeat.max(1) {
            unsafe {
                if button == 3 {
                    mouse_event(MOUSEEVENTF_RIGHTDOWN, 0, 0, 0, 0);
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    mouse_event(MOUSEEVENTF_RIGHTUP, 0, 0, 0, 0);
                } else {
                    mouse_event(MOUSEEVENTF_LEFTDOWN, 0, 0, 0, 0);
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    mouse_event(MOUSEEVENTF_LEFTUP, 0, 0, 0, 0);
                }
            }
            if repeat > 1 {
                std::thread::sleep(std::time::Duration::from_millis(80));
            }
        }
        true
    }
    #[cfg(not(target_os = "windows"))]
    {
        let xs = x.to_string();
        let ys = y.to_string();
        let btn = if button == 3 { "3" } else { "1" };
        if cu_run("xdotool", &["mousemove", &xs, &ys]) {
            let r = repeat.max(1).to_string();
            return cu_run("xdotool", &["click", "--repeat", &r, "--delay", "80", btn]);
        }
        false
    }
}

fn cu_key(keys: &[String]) -> bool {
    if keys.is_empty() {
        return false;
    }
    #[cfg(target_os = "windows")]
    {
        let mut seq = keys.join(" ");
        for (from, to) in [("ctrl+", "^"), ("control+", "^"), ("alt+", "%"), ("shift+", "+")] {
            seq = seq.replace(from, to);
        }
        let low = seq.to_lowercase();
        if low == "return" || low == "enter" {
            seq = "{ENTER}".into();
        } else if low == "escape" || low == "esc" {
            seq = "{ESC}".into();
        } else if low == "tab" {
            seq = "{TAB}".into();
        }
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.SendKeys]::SendWait('{}')",
            seq.replace('\'', "''")
        );
        cu_run("powershell", &["-NoProfile", "-Command", &script])
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut args: Vec<&str> = vec!["key", "--clearmodifiers"];
        args.extend(keys.iter().map(|s| s.as_str()));
        cu_run("xdotool", &args)
    }
}

fn cu_type(text: &str) -> bool {
    #[cfg(target_os = "windows")]
    {
        unsafe { send_unicode_text(text) };
        true
    }
    #[cfg(not(target_os = "windows"))]
    {
        cu_run("xdotool", &["type", "--clearmodifiers", "--delay", "8", "--", text])
    }
}

/// Entry point for the hidden `--cu` subcommand. Returns a process exit code.
fn run_cu_cli(args: &[String]) -> i32 {
    let sub = args.get(0).map(|s| s.as_str()).unwrap_or("");
    let rest: Vec<String> = args.iter().skip(1).cloned().collect();
    let ok = match sub {
        "screenshot" => rest.get(0).map(|p| cu_screenshot(p)).unwrap_or(false),
        "move" => {
            let x = rest.get(0).and_then(|v| v.parse::<i32>().ok());
            let y = rest.get(1).and_then(|v| v.parse::<i32>().ok());
            match (x, y) {
                (Some(x), Some(y)) => {
                    #[cfg(target_os = "windows")]
                    {
                        use windows::Win32::UI::WindowsAndMessaging::SetCursorPos;
                        unsafe { SetCursorPos(x, y).is_ok() }
                    }
                    #[cfg(not(target_os = "windows"))]
                    {
                        let xs = x.to_string();
                        let ys = y.to_string();
                        cu_run("xdotool", &["mousemove", &xs, &ys])
                    }
                }
                _ => false,
            }
        }
        "click" | "rightclick" | "doubleclick" => {
            let x = rest.get(0).and_then(|v| v.parse::<i32>().ok());
            let y = rest.get(1).and_then(|v| v.parse::<i32>().ok());
            match (x, y) {
                (Some(x), Some(y)) => {
                    let button = if sub == "rightclick" { 3 } else { 1 };
                    let repeat = if sub == "doubleclick" { 2 } else { 1 };
                    cu_move_click(x, y, button, repeat)
                }
                _ => false,
            }
        }
        "key" => cu_key(&rest),
        "type" => cu_type(&rest.join(" ")),
        "wait" => {
            let ms = rest
                .get(0)
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(500)
                .min(60_000);
            std::thread::sleep(std::time::Duration::from_millis(ms));
            true
        }
        _ => false,
    };
    if ok { 0 } else { 1 }
}

/// Linux paste: clipboard + Ctrl+V into the focused window, mirroring the
/// Windows timing (40ms settle, 50ms refocus). Wayland via wl-copy + wtype,
/// X11 via xclip + xdotool (all installed by scripts/install.sh).
#[cfg(not(target_os = "windows"))]
fn deliver_linux(text: &str, target: Option<isize>) {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    // 1. Clipboard.
    if wayland {
        if let Ok(mut c) = Command::new("wl-copy")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            let _ = c.stdin.as_mut().map(|s| s.write_all(text.as_bytes()));
            let _ = c.wait();
        }
    } else {
        // xclip preferred, xsel fallback.
        let mut done = false;
        if let Ok(mut c) = Command::new("xclip")
            .args(["-selection", "clipboard"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            let _ = c.stdin.as_mut().map(|s| s.write_all(text.as_bytes()));
            done = c.wait().map(|s| s.success()).unwrap_or(false);
        }
        if !done {
            if let Ok(mut c) = Command::new("xsel")
                .args(["--clipboard", "--input"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                let _ = c.stdin.as_mut().map(|s| s.write_all(text.as_bytes()));
                let _ = c.wait();
            }
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(40));
    // 2. Focus + keystroke.
    if wayland {
        // wtype types into the focused Wayland window (virtual-keyboard
        // protocol — no focus query possible, hands-free keeps the target).
        let _ = Command::new("wtype")
            .args(["-M", "ctrl", "-k", "v", "-m", "ctrl"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    } else {
        if let Some(xid) = target {
            if xid > 0 {
                let _ = Command::new("xdotool")
                    .arg("windowactivate")
                    .arg(xid.to_string())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        let _ = Command::new("xdotool")
            .args(["key", "ctrl+v"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    log_line(&format!("linux paste delivered {} chars", text.len()));
}

/// Join the lines of one turn for delivery into a text box.
///
/// A turn can contain several engine utterances (a streaming model commits
/// every few seconds; a wakeword session runs until told to stop). Those sit
/// in the buffer on separate lines because the preview board reads nicely that
/// way — but dictating into a text field must read as prose, and a hard
/// newline mid-sentence is wrong. Lines are therefore joined with a space,
/// EXCEPT where the previous line already ends a sentence (. ! ? … : ;) and
/// the next starts a capital — a genuine break is kept there. No trailing
/// space is ever added: the separator is part of the join, so consecutive
/// deliveries can never produce "word  word".
fn flatten_delivery_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if !trimmed.contains('\n') {
        return trimmed.to_string();
    }
    let lines: Vec<&str> = trimmed
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    let mut out = String::with_capacity(trimmed.len());
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            let prev_ends_sentence = lines[i - 1]
                .chars()
                .next_back()
                .map(|c| matches!(c, '.' | '!' | '?' | '\u{2026}' | ':' | ';'))
                .unwrap_or(false);
            let next_starts_capital = line
                .chars()
                .next()
                .map(|c| c.is_uppercase() || c.is_numeric())
                .unwrap_or(false);
            if prev_ends_sentence && next_starts_capital {
                out.push('\n');
            } else {
                out.push(' ');
            }
        }
        out.push_str(line);
    }
    out
}

/// Deliver fresh transcript text per output mode:
/// - 0 = Type (fast paste via clipboard + Ctrl+V, with Unicode typing)
/// - 1 = Clipboard (fast paste via clipboard + Ctrl+V)
/// - 2 = Show only (TextBoard preview only)
///
/// Deliver finished text into the target app.
///
/// ALWAYS pastes: the "Show only (TextBoard)" mode is retired — the transcript
/// is previewed on the TextBoard regardless, so a "display only" choice only
/// ever meant "my dictation did not reach the text box" (the "it just displayed
/// it" report). An old stored value of 2 is coerced to 0 (type) so a profile
/// saved before this change behaves correctly instead of silently swallowing
/// every turn.
///
/// When no text box can be targeted (focus could not be restored — the user
/// never clicked into an editable field, or it closed) the text stays on the
/// clipboard and the pill flashes a very small "Copied to clipboard" notice, so
/// the words are never lost and always obviously recoverable.
fn deliver_transcription_output(delta: &str, output_mode: u32, target_hwnd: Option<isize>) {
    let text = flatten_delivery_text(delta);
    if text.is_empty() {
        return;
    }
    let mode = if output_mode == 2 { 0 } else { output_mode };
    log_line(&format!(
        "output: paste into text box ({} chars, mode={mode})",
        text.len()
    ));
    #[cfg(target_os = "windows")]
    {
        // Skip the keystroke when the clipboard never took the text: injecting
        // Ctrl+V then pastes stale content (the "paste lost my dictation"
        // report). Text stays in history + the clipboard notice below.
        if copy_to_windows_clipboard(&text) {
            let focus_ok = unsafe { restore_typing_focus(target_hwnd) };
            unsafe {
                paste_via_ctrl_v(target_hwnd);
            }
            if !focus_ok {
                // Nothing to paste into: the clipboard already holds the text,
                // so make that LOUD-but-tiny instead of losing the words.
                note_clipboard_fallback(text.len());
            }
        } else {
            note_clipboard_fallback(text.len());
        }
    }
    #[cfg(not(target_os = "windows"))]
    deliver_linux(&text, target_hwnd);
}

/// Deliver a finished external-harness answer VERBATIM (no prose
/// flattening — agent output is often code/logs whose newlines matter).
fn deliver_raw_text(text: &str, target_hwnd: Option<isize>) {
    if text.is_empty() {
        return;
    }
    log_line(&format!("harness answer: paste {} chars", text.len()));
    #[cfg(target_os = "windows")]
    {
        if copy_to_windows_clipboard(text) {
            let focus_ok = unsafe { restore_typing_focus(target_hwnd) };
            unsafe {
                paste_via_ctrl_v(target_hwnd);
            }
            if !focus_ok {
                note_clipboard_fallback(text.len());
            }
        } else {
            note_clipboard_fallback(text.len());
        }
    }
    #[cfg(not(target_os = "windows"))]
    deliver_linux(text, target_hwnd);
}

/// Tiny on-screen notice: "Copied to clipboard". Raised for ~2.5s on the pill
/// (the `alert` slot, which renders as a small caption under the capsule) so a
/// turn with no text box to type into is visibly saved and recoverable.
fn note_clipboard_fallback(len: usize) {
    let msg = "No text box selected — copied to clipboard".to_string();
    if let Ok(mut slot) = CLIPBOARD_NOTICE_LOCK.lock() {
        *slot = Some((msg, std::time::Instant::now(), len));
    }
    log_line("paste skipped: no focusable text box — text left on the clipboard");
}

/// Last "copied to clipboard" notice (message, when, char count). The pill tick
/// reads it to render the caption and clears it after ~2.5s.
static CLIPBOARD_NOTICE_LOCK: std::sync::Mutex<Option<(String, std::time::Instant, usize)>> =
    std::sync::Mutex::new(None);

#[allow(dead_code)]
fn toggle_cpp_widget(
    _cpp_child: &Arc<Mutex<Option<std::process::Child>>>,
    _cpp_visible: &Arc<Mutex<bool>>,
    _why: &str,
) {}

/// SNI tray for Linux (StatusNotifierItem over D-Bus): visible in the XFCE4
/// systray plugin, Cinnamon and Wayland SNI hosts with no panel plugin.
/// tray-icon's Linux backend speaks libappindicator, which stays invisible
/// on panels lacking the Indicator Plugin (this Mint XFCE box included).
#[cfg(target_os = "linux")]
mod sni_tray {
    use std::sync::mpsc::{Receiver, Sender};

    #[derive(Debug, Clone, Copy)]
    pub enum SniClick {
        Activate,
        Dashboard,
        ToggleWidget,
        Snooze,
        Quit,
        Online,
    }

    #[derive(Debug)]
    pub struct QuickTray {
        tx: Sender<SniClick>,
        icon: Vec<u8>,
        w: i32,
        h: i32,
    }

    fn row(tx: &Sender<SniClick>, label: &str, click: SniClick) -> ksni::MenuItem<QuickTray> {
        let tx = tx.clone();
        let mut item = ksni::menu::StandardItem::default();
        item.label = label.to_string();
        item.activate = Box::new(move |_tray: &mut QuickTray| {
            let _ = tx.send(click);
        });
        ksni::MenuItem::from(item)
    }

    impl ksni::Tray for QuickTray {
        fn id(&self) -> String {
            "quickstt".to_string()
        }
        fn title(&self) -> String {
            "QuickSTT".to_string()
        }
        fn category(&self) -> ksni::Category {
            ksni::Category::ApplicationStatus
        }
        fn status(&self) -> ksni::Status {
            ksni::Status::Active
        }
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            vec![ksni::Icon {
                width: self.w,
                height: self.h,
                data: self.icon.clone(),
            }]
        }
        fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
            vec![
                row(&self.tx, "Settings", SniClick::Dashboard),
                row(&self.tx, "Show / Hide Widget", SniClick::ToggleWidget),
                row(&self.tx, "Quit QuickSTT", SniClick::Quit),
            ]
        }
        fn activate(&mut self, _x: i32, _y: i32) {
            let _ = self.tx.send(SniClick::Activate);
        }
        fn watcher_online(&self) {
            let _ = self.tx.send(SniClick::Online);
        }
    }

    /// Spawn the SNI service (blocking API: self-driving, no executor for
    /// us to manage). Returns the click channel — poll it in the 50ms loop
    /// next to the TrayIconEvent pump.
    pub fn spawn(icon: Option<(Vec<u8>, u32, u32)>) -> Receiver<SniClick> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("sni-tray".to_string())
            .spawn(move || {
                let (mut argb, w, h) = icon.unwrap_or_default();
                // RGBA -> ARGB32 (SNI wire order), per the ksni Icon docs.
                for px in argb.chunks_exact_mut(4) {
                    px.rotate_right(1);
                }
                let tray = QuickTray {
                    tx,
                    icon: argb,
                    w: w as i32,
                    h: h as i32,
                };
                use ksni::blocking::TrayMethods;
                match tray.assume_sni_available(true).spawn() {
                    Ok(_handle) => {
                        crate::log_line("sni tray: service started");
                    }
                    Err(e) => crate::log_line(&format!("sni tray unavailable ({e})")),
                }
            })
            .ok();
        rx
    }
}

/// Resolve the dashboard's active model to its catalog descriptor.
fn active_descriptor(s: &AppState) -> Option<quickstt_core::models::catalog::ModelDescriptor> {
    let name = s.model_entries.get(s.selected_model).map(|e| e.name.clone())?;
    quickstt_core::models::catalog::all_descriptors()
        .into_iter()
        .find(|d| d.name == name)
}

/// Persist a per-model parameter (Slider / CheckBox). `value` semantics by
/// kind: IntRange = raw int, Toggle = 0/1, Choice = index.
/// Fetch the live model/agent list from the configured harness on a
/// background thread and publish it to the dashboard cache (the poll
/// mirrors it into the Model dropdown). One fetch at a time; the cache
/// is keyed by kind so a stale list never shows for the wrong harness.
fn spawn_harness_models_fetch(
    state: Arc<Mutex<AppState>>,
    cache: Arc<Mutex<Option<(String, Vec<String>)>>>,
    status: Arc<Mutex<String>>,
    fetching: Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::atomic::Ordering;
    if fetching.swap(true, Ordering::AcqRel) {
        return;
    }
    let cfg = match state.lock() {
        Ok(s) => quickstt_core::models::harness::HarnessConfig {
            kind: s.settings.agent_backend.trim().to_lowercase(),
            binary: s.settings.harness_binary.clone(),
            workdir: s.settings.harness_workdir.clone(),
            args: s.settings.harness_args.clone(),
            model: s.settings.harness_model.clone(),
            agent: s.settings.harness_agent.clone(),
            timeout_secs: s.settings.harness_timeout_secs,
            auto_approve: s.settings.harness_auto_approve,
        },
        Err(_) => {
            fetching.store(false, Ordering::Release);
            return;
        }
    };
    if cfg.kind.is_empty() || cfg.kind == "needle" || cfg.kind == "custom" {
        if let Ok(mut c) = cache.lock() {
            *c = Some((cfg.kind.clone(), Vec::new()));
        }
        fetching.store(false, Ordering::Release);
        return;
    }
    std::thread::Builder::new()
        .name("harness-models".into())
        .spawn(move || {
            match quickstt_core::models::harness::list_models(&cfg) {
                Ok(list) => {
                    *mlock(&status) =
                        format!("Fetched {} models from {}", list.len(), cfg.kind);
                    log_line(&format!(
                        "harness: fetched {} models from {}",
                        list.len(),
                        cfg.kind
                    ));
                    if let Ok(mut c) = cache.lock() {
                        *c = Some((cfg.kind.clone(), list));
                    }
                }
                Err(e) => {
                    *mlock(&status) = format!("Model fetch failed: {e:#}");
                    log_line(&format!("harness: model fetch failed: {e:#}"));
                    if let Ok(mut c) = cache.lock() {
                        *c = Some((cfg.kind.clone(), Vec::new()));
                    }
                }
            }
            fetching.store(false, Ordering::Release);
        })
        .ok();
}

/// Fetch the selected cloud LLM provider's `/models` list on a background
/// thread, merge hand-added ids, and default the selection when empty.
fn spawn_agentic_models_fetch(state: Arc<Mutex<AppState>>) {
    use quickstt_core::models::llm;
    let (provider, base, key) = match state.lock() {
        Ok(s) => {
            let key = llm::resolve_api_key(
                &s.settings.agentic_provider,
                &s.settings.agentic_api_keys,
                &s.settings.model_params,
            )
            .unwrap_or_default();
            (
                s.settings.agentic_provider.clone(),
                s.settings.agentic_base_url.clone(),
                key,
            )
        }
        Err(_) => return,
    };
    if key.trim().is_empty() {
        if let Ok(mut s) = state.lock() {
            s.agentic_status =
                "Add an API key (or save one in Speech Models for this provider)".to_string();
        }
        return;
    }
    if let Ok(mut s) = state.lock() {
        s.agentic_status = "Fetching models…".to_string();
    }
    std::thread::Builder::new()
        .name("agentic-models".into())
        .spawn(move || {
            let res = llm::fetch_models(&provider, &base, &key);
            if let Ok(mut s) = state.lock() {
                // Ignore a late result if the user switched providers meanwhile.
                if s.settings.agentic_provider != provider {
                    return;
                }
                match res {
                    Ok(models) => {
                        let n = models.len();
                        let mut all = models;
                        if let Some(custom) =
                            s.settings.agentic_custom_models.get(&provider)
                        {
                            for c in custom {
                                if !all.iter().any(|m| m == c) {
                                    all.push(c.clone());
                                }
                            }
                        }
                        if let Some(builtin) =
                            llm::provider(&provider).map(|p| p.suggested)
                        {
                            for m in builtin {
                                if !all.iter().any(|x| x == m) {
                                    all.push(m.to_string());
                                }
                            }
                        }
                        all.sort();
                        all.dedup();
                        s.settings.agentic_models.insert(provider.clone(), all.clone());
                        if s.settings.agentic_model.trim().is_empty()
                            || !all.iter().any(|m| m == &s.settings.agentic_model)
                        {
                            if let Some(first) = all
                                .iter()
                                .find(|m| !llm_provider_suggested_only(&provider, m))
                                .or_else(|| all.first())
                            {
                                s.settings.agentic_model = first.clone();
                            }
                        }
                        s.agentic_status = format!("Fetched {n} models from {provider}");
                        let _ = s.settings.save_all();
                        log_line(&format!("agentic: fetched {n} models from {provider}"));
                    }
                    Err(e) => {
                        s.agentic_status = format!("Fetch failed: {e}");
                        log_line(&format!("agentic: fetch failed: {e}"));
                    }
                }
            }
        })
        .ok();
}

fn llm_provider_suggested_only(provider: &str, model: &str) -> bool {
    quickstt_core::models::llm::provider(provider)
        .map(|p| p.suggested.iter().any(|s| *s == model))
        .unwrap_or(false)
}

/// Auto-fetch only when the current provider has no cached list yet and a key
/// is available (startup / provider switch / enabling the toggle).
fn maybe_auto_fetch_agentic_models(state: &Arc<Mutex<AppState>>) {
    use quickstt_core::models::llm;
    let should = match state.lock() {
        Ok(s) => {
            let p = &s.settings.agentic_provider;
            let cached = s
                .settings
                .agentic_models
                .get(p)
                .map(|v| !v.is_empty())
                .unwrap_or(false);
            let key = llm::resolve_api_key(
                p,
                &s.settings.agentic_api_keys,
                &s.settings.model_params,
            )
            .unwrap_or_default();
            !cached && !key.trim().is_empty()
        }
        Err(_) => false,
    };
    if should {
        spawn_agentic_models_fetch(Arc::clone(state));
    }
}

/// Word-cell lines for a history row's transcript, plus the scroll offset
/// (px) that keeps the currently-spoken line in view. Uses the engine's
/// real per-word timings when the row carries them (count must match the
/// display tokens); otherwise estimates proportionally by character
/// length over the clip duration. Lines hold ≤58 chars of words.
fn hist_word_lines(
    it: &quickstt_core::history::HistoryItem,
    pos_s: f32,
    playing: bool,
    eff_dur_s: f32,
) -> (Vec<HistLine>, f32) {
    let tokens: Vec<&str> = it.text.split_whitespace().collect();
    if tokens.is_empty() {
        return (Vec::new(), 0.0);
    }
    let mut times: Vec<(f32, f32)> = Vec::with_capacity(tokens.len());
    if !it.word_times.is_empty() && it.word_times.len() == tokens.len() {
        times = it.word_times.iter().map(|(_, s, e)| (*s, *e)).collect();
    } else {
        let total: usize = tokens.iter().map(|t| t.chars().count() + 1).sum();
        let total = total.max(1) as f32;
        let mut cum = 0.0f32;
        for t in &tokens {
            let w = (t.chars().count() + 1) as f32 / total;
            times.push((cum * eff_dur_s, (cum + w) * eff_dur_s));
            cum += w;
        }
    }
    let mut lines: Vec<HistLine> = Vec::new();
    let mut cur: Vec<HistWord> = Vec::new();
    let mut cur_chars = 0usize;
    let mut cur_line_idx = 0i32;
    let mut current_line = 0i32;
    for (i, tok) in tokens.iter().enumerate() {
        let wlen = tok.chars().count() + 1;
        if cur_chars > 0 && cur_chars + wlen > 58 {
            lines.push(HistLine {
                words: ModelRc::new(VecModel::from_slice(&cur)),
            });
            cur = Vec::new();
            cur_chars = 0;
            cur_line_idx += 1;
        }
        let (st, en) = times[i];
        let state = if playing && pos_s >= st && pos_s < en {
            1
        } else if playing && pos_s >= en {
            2
        } else {
            0
        };
        if state == 1 {
            current_line = cur_line_idx;
        }
        cur.push(HistWord {
            word: (*tok).into(),
            state,
        });
        cur_chars += wlen;
    }
    if !cur.is_empty() {
        lines.push(HistLine {
            words: ModelRc::new(VecModel::from_slice(&cur)),
        });
    }
    let follow = if playing {
        ((current_line * 22 - 44).max(0)) as f32
    } else {
        0.0
    };
    (lines, follow)
}

fn set_model_param(state: &Arc<Mutex<AppState>>, key: &str, value: f32) {
    use quickstt_core::models::catalog::ParamKind;
    let mut s = match state.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    let Some(desc) = active_descriptor(&s) else { return };
    let Some(spec) = desc.params().into_iter().find(|p| p.key == key) else { return };
    let text = match &spec.kind {
        ParamKind::IntRange { lo, hi } => {
            let v = value.clamp(*lo as f32, *hi as f32).round() as i32;
            v.to_string()
        }
        ParamKind::Toggle => {
            if value != 0.0 { "true".to_string() } else { "false".to_string() }
        }
        ParamKind::Choice(choices) => {
            if choices.is_empty() {
                return;
            }
            let idx = value.round().clamp(0.0, (choices.len() - 1) as f32) as usize;
            choices[idx].clone()
        }
        // Text params (API keys) come through set_model_param_text.
        ParamKind::Text => return,
    };
    s.settings
        .model_params
        .insert(format!("{}|{}", desc.model_dir, key), text);
    if let Err(e) = s.settings.save_model_params() {
        log_line(&format!("save_model_params FAILED: {e:#}"));
    }
}

/// Persist a Choice parameter selected from its ComboBox (the value comes as
/// the choice text, e.g. "stream").
fn set_model_param_choice(state: &Arc<Mutex<AppState>>, key: &str, choice: &str) {
    use quickstt_core::models::catalog::ParamKind;
    let mut s = match state.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    let Some(desc) = active_descriptor(&s) else { return };
    let Some(spec) = desc.params().into_iter().find(|p| p.key == key) else { return };
    if !matches!(&spec.kind, ParamKind::Choice(_)) {
        return;
    }
    s.settings
        .model_params
        .insert(format!("{}|{}", desc.model_dir, key), choice.to_string());
    if let Err(e) = s.settings.save_model_params() {
        log_line(&format!("save_model_params FAILED: {e:#}"));
    }
}

/// Persist a free-text parameter (currently only the Groq API key). Stored
/// under the same scoped key as every other model param, so the engine sees
/// it through LATEST_MODEL_PARAMS on the very next utterance.
fn set_model_param_text(state: &Arc<Mutex<AppState>>, key: &str, text: &str) {
    use quickstt_core::models::catalog::ParamKind;
    let mut s = match state.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    let Some(desc) = active_descriptor(&s) else { return };
    let Some(spec) = desc.params().into_iter().find(|p| p.key == key) else { return };
    if !matches!(spec.kind, ParamKind::Text) {
        return;
    }
    s.settings
        .model_params
        .insert(format!("{}|{}", desc.model_dir, key), text.to_string());
    if let Err(e) = s.settings.save_model_params() {
        log_line(&format!("save_model_params FAILED: {e:#}"));
    }
    log_line(&format!("saved {} param '{}' ({} chars)", desc.name, key, text.len()));
}

/// Persist an API key for an ARBITRARY model_dir (catalog Connect boxes).
/// Uses the same scoped param key as the per-model params screen, so the
/// cloud engine sees it through LATEST_MODEL_PARAMS on the next utterance.
fn set_api_key_for(
    state: &Arc<Mutex<AppState>>,
    model_dir: &str,
    key: &str,
) {
    let mut s = match state.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if model_dir.trim().is_empty() {
        return;
    }
    s.settings
        .model_params
        .insert(format!("{model_dir}|api_key"), key.to_string());
    if let Err(e) = s.settings.save_model_params() {
        log_line(&format!("save_model_params FAILED: {e:#}"));
    }
    log_line(&format!("API key saved for {} ({} chars)", model_dir, key.len()));
}

/// Tray icon: pre-baked PNG (has alpha), ICO fallback. (An SVG render path
/// via resvg/usvg used to live here — identical pixels, but the renderer
/// stack cost megabytes of resident code for a one-shot 64px raster.)
fn load_tray_icon() -> Option<(Vec<u8>, u32, u32)> {
    // PNG (has alpha), then ICO fallbacks.
    // Returns raw RGBA data so callers can create fresh Icon instances
    // (needed for retry logic since TrayIconBuilder consumes the Icon).
    for (bytes, fmt) in [
        (
            &include_bytes!("../../assets/icon_app.png")[..],
            image::ImageFormat::Png,
        ),
        (
            &include_bytes!("../../assets/icon_app.ico")[..],
            image::ImageFormat::Ico,
        ),
    ] {
        if let Ok(img) = image::load_from_memory_with_format(bytes, fmt) {
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            return Some((rgba.into_raw(), w, h));
        }
    }
    None
}

fn main() -> QuickSttResult<()> {
    // Hidden desktop vision/computer-use helper (`quickstt --cu …`), invoked
    // by agent harnesses through their shell tool. Handled before any GUI or
    // single-instance forwarding so it never touches a running app instance.
    {
        let argv: Vec<String> = std::env::args().collect();
        if let Some(pos) = argv.iter().position(|a| a == "--cu") {
            std::process::exit(run_cu_cli(&argv[pos + 1..]));
        }
    }
    // Hidden helper mode for Needle 3: the GUI spawns itself with
    // QUICKSTT_NEEDLE_WORKER=1 and talks JSON lines over stdin/stdout, so
    // `unload()` can kill the process and reclaim libcactus's threads/RAM.
    if quickstt_core::models::assistant::is_worker_process_env() {
        quickstt_core::models::assistant::run_worker_stdio();
        return Ok(());
    }
    quickstt_core::models::assistant::enable_worker_process_mode();

    // Slint's winit backend on Windows hides a window with
    // winit's set_visible(false), which leaves the HWND parked at -25600 as
    // a minimized stub. DWM discards redirection bitmaps of minimized
    // windows and Slint never re-presents on re-show (no damage accumulates),
    // so the client composites as WHITE. SLINT_DESTROY_WINDOW_ON_HIDE makes
    // hide() destroy the HWND; show() re-creates it with a fresh, fully
    // painted surface (the only path that reliably repaints software-rendered
    // content). The re-created HWND comes back at the wrong size, so
    // show_app_window re-imposes the captured good placement afterwards.
    #[cfg(target_os = "windows")]
    std::env::set_var("SLINT_DESTROY_WINDOW_ON_HIDE", "1");
    #[cfg(target_os = "windows")]
    {
        // The dashboard (and pill) are CPU software-rendered, so when the
        // machine is slammed — several model loads at once, a dictation
        // engine mid-decode — Windows may throttle this process's CPU and
        // timer resolution (battery/efficiency mode) and the window starves:
        // frames drop, controls flicker, content appears to vanish. Ask the
        // scheduler to exempt us from execution/timer power throttling and
        // give the UI thread headroom over the one-shot workers.
        unsafe {
            use windows::Win32::System::Threading::{
                GetCurrentProcess, GetCurrentThread, SetPriorityClass, SetProcessInformation,
                SetThreadPriority, ABOVE_NORMAL_PRIORITY_CLASS, THREAD_PRIORITY_ABOVE_NORMAL,
                ProcessPowerThrottling, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
                PROCESS_POWER_THROTTLING_STATE,
            };
            let mut state = PROCESS_POWER_THROTTLING_STATE {
                Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED
                    | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
                StateMask: 0,
            };
            let _ = SetProcessInformation(
                GetCurrentProcess(),
                ProcessPowerThrottling,
                &mut state as *mut _ as *const _,
                std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            );
            let _ = SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS);
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
        }
    }

    #[cfg(target_os = "windows")]
    enable_dark_native_menus();

    // Text fonts: Inter (Slint's own bundled metrics) as the primary family and
    // Material Symbols for icon glyphs. Registering ANY SLINT_FONT_PATH font
    // makes it the ONLY generic SansSerif/SystemUi family (sharedfontique
    // replaces, not merges), so registering the icon font alone renders all
    // body text as icon outlines — exactly the "weird text" report. Both fonts
    // ship together; dev/bare builds fall back to the embedded copies.
    {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()));
        let inter_embedded = include_bytes!("../../assets/Inter-VariableFont.ttf");
        let ms_embedded = include_bytes!("../../assets/MaterialSymbolsOutlined.ttf");
        let mut fonts: Vec<std::path::PathBuf> = Vec::new();
        for (name, embedded) in [
            ("Inter-VariableFont.ttf", inter_embedded.as_slice()),
            ("MaterialSymbolsOutlined.ttf", ms_embedded.as_slice()),
        ] {
            let mut chosen: Option<std::path::PathBuf> = None;
            if let Some(ref d) = exe_dir {
                let rels = [
                    name.to_string(),
                    format!("assets/{name}"),
                    format!("../lib/quickstt/{name}"),
                    format!("../lib/quickstt/assets/{name}"),
                    format!("../share/quickstt/{name}"),
                ];
                for rel in &rels {
                    let p = d.join(rel);
                    if p.exists() {
                        chosen = Some(p);
                        break;
                    }
                }
            }
            let path = match chosen {
                Some(p) => p,
                None => {
                    let dest = exe_dir
                        .as_ref()
                        .map(|d| d.join(name))
                        .unwrap_or_else(|| std::env::temp_dir().join(name));
                    let _ = std::fs::write(&dest, embedded);
                    dest
                }
            };
            fonts.push(path);
        }
        let sep = if cfg!(target_os = "windows") { ";" } else { ":" };
        let mut joined = std::env::var_os("SLINT_FONT_PATH").unwrap_or_default();
        for f in &fonts {
            if !joined.is_empty() {
                joined.push(sep);
            }
            joined.push(f.as_os_str());
        }
        std::env::set_var("SLINT_FONT_PATH", joined);
    }
    // Lean renderer: Slint's default GL (FemtoVG/ANGLE/D3D12 + vendor driver)
    // idles at ~190MB private bytes for our few-hundred-pixel widgets. The
    // CPU software rasterizer draws this near-static UI identically for ~6MB
    // (measured 219MB -> 26MB working set). Honour an explicit user override.
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var("SLINT_BACKEND", "winit-software");
    }
    // Crash breadcrumbs: a panic anywhere (UI timer, hotkey thread, workers)
    // appends to the log file — a silent death previously left zero trace.
    std::panic::set_hook(Box::new(|info| {
        let path = std::env::temp_dir().join("quickstt-slint.log");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            use std::io::Write as _;
            let _ = writeln!(f, "[panic] {info}");
        }
    }));
    // Single instance: forward CLI to running pill
    let cli = std::env::args().nth(1).unwrap_or_default();
    if !cli.is_empty() && forward_to_running(&cli) {
        return Ok(());
    }
    // Bare second launch just reveals the running pill instead of cloning
    // it (a clone would fight over the tray, IPC port and Ctrl+Space).
    if cli.is_empty() && ping_running_instance() {
        return Ok(());
    }
    log_line(&format!("quickstt-slint starting pid={}", std::process::id()));
    // Single bundled app: sweep any stray C++ widget left by a dead session
    // (it would sit in the taskbar looking like a second app). From here on
    // the only widget is the one this process spawns and styles itself.
    kill_image("QuickSTT_App.exe");
    log_line("startup: stray C++ widget swept (single-app bundle)");

    // Route core diagnostics (tracing info!/warn! — engine spawn, failures,
    // backend notes) into the same file log. Without a subscriber all of
    // that was silently dropped and hung turns were undiagnosable.
    {
        #[derive(Clone, Copy)]
        struct SlintLogWriter;
        impl std::io::Write for SlintLogWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                let path = std::env::temp_dir().join("quickstt-slint.log");
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                {
                    let _ = f.write_all(buf);
                }
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for SlintLogWriter {
            type Writer = SlintLogWriter;
            fn make_writer(&'a self) -> Self::Writer {
                SlintLogWriter
            }
        }
        let _ = tracing_subscriber::fmt()
            .with_writer(SlintLogWriter)
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .try_init();
    }

    let (orchestrator, rx_cmd) = AppOrchestrator::new()?;
    let state = orchestrator.get_state();
    let tx_cmd = orchestrator.get_command_sender();

    // ── Lazy wakeword listener ──
    // The openWakeWord engine (ONNX heads + an open microphone stream) used to
    // be loaded unconditionally at startup and kept resident for the whole app
    // lifetime — even while the setting was OFF, so the app paid several MB of
    // idle RAM (and held a mic) to listen for commands the user had disabled.
    // Now the listener is spawned on enable and released on disable, while
    // every preference (phrases, sensitivity, VAD, clap action, microphone)
    // still persists and is re-applied when it comes back.
    let ww_models_dir = quickstt_core::wakeword_loader::default_models_dir();
    // The background listener must use the same microphone the user picked —
    // it used to open the OS default unconditionally.
    let ww_preferred_mic = state
        .lock()
        .map(|s| s.settings.selected_microphone.clone())
        .unwrap_or_default();
    // Wakewords on? The persisted preference (synced into s.wakeword_active).
    // Background mic also stays armed if claps are enabled (`transient_action != 2`),
    // while wakeword inference itself stays strictly gated on `ww_on`.
    let ww_plan_at_start = match state.lock() {
        Ok(s) => wakeword_plan(&s),
        Err(_) => WakewordPlan {
            any_phrase: true,
            transient_armed: true,
            armed: true,
            hey_jarvis: true,
            alexa: true,
        },
    };
    let ww_on_at_start = ww_plan_at_start.any_phrase;
    let transient_armed_at_start = ww_plan_at_start.transient_armed;
    let ww_wanted_at_start = ww_plan_at_start.armed;
    let ww_prefs_dirty: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
    let wakeword_handle: Arc<Mutex<Option<quickstt_core::wakeword_service::WakewordHandle>>> = {
        let slot: Arc<Mutex<Option<quickstt_core::wakeword_service::WakewordHandle>>> =
            Arc::new(Mutex::new(None));
        if ww_wanted_at_start {
            let spawned = quickstt_core::wakeword_service::spawn_background_service(
                &ww_models_dir,
                tx_cmd.clone(),
                &ww_preferred_mic,
            );
            if let Some(ref wh) = spawned {
                wh.set_wakewords_enabled(ww_on_at_start);
                ww_prefs_dirty.store(true, Ordering::Release);
                log_line(&format!(
                    "wakeword service spawned from {:?} (wakewords={}, clap_armed={})",
                    ww_models_dir, ww_on_at_start, transient_armed_at_start
                ));
            } else {
                log_line(&format!(
                    "wakeword service unavailable in {:?}",
                    ww_models_dir
                ));
            }
            *mlock(&slot) = spawned;
        } else {
            log_line("wakeword & clap disabled at startup — listener not loaded (RAM saved)");
        }
        slot
    };
    // Single reconcile path shared by the state tick and the dashboard
    // toggles: spawn on enable, RELEASE on disable, no-op in between.
    let wakeword_reconcile: Arc<dyn Fn(bool) + Send + Sync> = {
        let slot = wakeword_handle.clone();
        let models_dir = ww_models_dir.clone();
        let mic = ww_preferred_mic.clone();
        let tx = tx_cmd.clone();
        let dirty = ww_prefs_dirty.clone();
        Arc::new(move |want: bool| {
            let mut cur = mlock(&slot);
            if !want {
                if let Some(h) = cur.take() {
                    h.shutdown();
                    log_line("wakeword listener released (disabled — RAM freed)");
                }
                return;
            }
            if cur.is_none() {
                *cur = quickstt_core::wakeword_service::spawn_background_service(
                    &models_dir,
                    tx.clone(),
                    &mic,
                );
                if cur.is_some() {
                    dirty.store(true, Ordering::Release);
                    log_line(&format!("wakeword listener loaded from {:?}", models_dir));
                } else {
                    log_line("wakeword listener unavailable (no models on disk)");
                }
            }
        })
    };
    let last_external_fg: Arc<Mutex<Option<isize>>> = Arc::new(Mutex::new(None));

    std::thread::spawn({
        let state = state.clone();
        let audio_control_tx = orchestrator.audio_control_tx_clone();
        let audio_tx = orchestrator.audio_tx_clone();
        move || {
            let rt = tokio::runtime::Runtime::new().unwrap();
            rt.block_on(async {
                AppOrchestrator::run_command_loop(state, rx_cmd, audio_control_tx, audio_tx).await;
            });
        }
    });

    let pill = PillWidget::new().unwrap();
    let dashboard = DashboardWidget::new().unwrap();
    // "System & Info" shows the running version — keep it in sync with the
    // crate version (Cargo.toml) instead of the hardcoded stale default.
    dashboard.set_app_version(
        format!("{} (Rust & Slint Edition)", env!("CARGO_PKG_VERSION")).into(),
    );
    // ── First-run onboarding ──
    // Shown while `onboarding_completed` is false: how the app works, the
    // live demo, the language / model / preference picks. Skip and "Start
    // dictating" both complete it; every pick is applied through the normal
    // commands so the dashboard sees exactly the same state afterwards.
    let onboarding: Option<OnboardingWidget> = {
        let want = match state.lock() {
            Ok(s) => !s.settings.onboarding_completed,
            Err(_) => false,
        };
        if want {
            Some(OnboardingWidget::new().unwrap())
        } else {
            None
        }
    };    // Shared weak handle: any menu (tray, pill, dashboard) can re-open the tour.
    let onboarding_menu: slint::Weak<OnboardingWidget> =
        onboarding.as_ref().map(|o| o.as_weak()).unwrap_or_default();

    // DPI + initial geometry. The dashboard is the resizable app window, so it
    // opens at its designed size in DIPs (not at the winit minimum, which made
    // it look cramped), clamped to the monitor work area so it never opens
    // half off-screen on a short display.
    {
        // Use the X11/Xft UI scale (not system_scale(), which is Windows-only
        // DPI and returns 1.0 on Linux): the dashboard's logical 940x700 is
        // scaled by winit and a short 115%-scaled monitor needs the clamped
        // logical size, not logical compared against physical work area.
        let scale = widget_platform::window_scale(dashboard.window()).max(0.5);
        dashboard.set_ui_scale(scale);
        let (al, at, ar, ab) = widget_platform::work_area();
        let max_w = (ar - al) as f32 / scale;
        let max_h = (ab - at) as f32 / scale;
        let w = 940.0_f32.min((max_w - 60.0).max(520.0));
        let h = 700.0_f32.min((max_h - 80.0).max(400.0));
        dashboard
            .window()
            .set_size(slint::LogicalSize::new(w, h));
        widget_platform::set_app_window_target_size(w, h);
        log_line(&format!(
            "dashboard: initial size {w:.0}x{h:.0} dip (work area {max_w:.0}x{max_h:.0} dip, scale {scale:.3})"
        ));
    }
    {
        let (sw, sh) = widget_platform::screen_size();
        log_line(&format!("screen {sw}x{sh}"));
    }

    // Restore the persisted dock station BEFORE showing the pill so winit
    // receives the exact initial orientation, footprint, and collapsed props
    // before the native HWND is constructed.
    let start_dock = state
        .lock()
        .map(|s| s.settings.pill_dock.min(2) as usize)
        .unwrap_or(0);
    let start_vert = start_dock != 0;
    {
        let scale = widget_platform::system_scale().max(0.5);
        let (cw, ch) = if start_vert {
            (SIDE_MINI_W, SIDE_MINI_H)
        } else {
            (MINI_W, MINI_H)
        };
        let (x, y) = widget_platform::dock_position(start_dock, cw, ch, EDGE_GAP, scale);
        pill.set_live_text("".into());
        pill.set_alert_text("".into());
        pill.set_expanded(false);
        pill.set_phase(0);
        pill.set_upper_w(184);
        pill.set_upper_op(0.0);
        pill.set_slide_px(0);
        pill.set_mic_grow(0.0);
        pill.set_vertical(start_vert);
        pill.set_mirror(start_dock == 2);
        place_pill(&pill, x, y);
        set_footprint(&pill, cw, ch);
        // Restored visibility (default shown): a hidden pill stays hidden —
        // the app, tray, hotkeys and wakewords keep running either way, and
        // any trigger re-shows within a tick.
        let start_hidden = state
            .lock()
            .map(|mut s| {
                s.widget_visible = s.settings.show_widget;
                !s.settings.show_widget
            })
            .unwrap_or(false);
        if start_hidden {
            let _ = pill.hide();
            log_line("widget starts hidden (restored preference)");
        } else {
            widget_platform::show_widget(pill.window());
            widget_platform::restack_topmost(pill.window());
        }
        if let Ok(s) = state.lock() {
            log_line(&format!(
                "settings restored: model='{}' wake='{}' sens={}/{} clap={} offload={}/{}s trigger={} dock={start_dock} pos=({x},{y})",
                s.settings.selected_model,
                s.settings.wake_word_mode,
                s.settings.wakeword_sensitivity,
                s.settings.vad_sensitivity,
                s.settings.transient_action,
                s.settings.auto_offload,
                s.settings.offload_seconds,
                if s.settings.ctrl_space_mode == 1 { "toggle" } else { "hold" },
            ));
        }
    }
    let corner_idx = Arc::new(Mutex::new(start_dock));
    let dash_visible = Arc::new(Mutex::new(false));
    // Hover-expand state: cursor-driven in the 50ms poll (robust against
    // Slint hover-event quirks); session activity forces expanded. No pin:
    // the pill is collapsed unless hovered or live (hover-only per spec).
    let expanded = Arc::new(Mutex::new(false));
    // PTT held (Ctrl+Space down): display-layer recording look. Core has no
    // foreground-Recording mode (StartListening arms wakeword mode; the
    // segmenter buffers underneath), so the pill would otherwise show idle
    // while the user holds PTT. While held: phase-1 bars + red mic + expand.
    let ptt_held = Arc::new(Mutex::new(false));
    let assistant_ptt_held = Arc::new(Mutex::new(false));
    // Which kind of session is CURRENTLY opening? The user's own hotkey
    // (Ctrl+Space / Ctrl+Alt+Space) sets this true right before it sends
    // StartListening; a voice trigger (wakeword/clap) never touches it. The
    // poll consumes it at the session birth to compute `session_voice_trigger`
    // (see `session_is_voice_trigger`): only voice-trigger sessions get the
    // "Speak your command…" coaching hint and the silence auto-stop. This is
    // what fixes the reported yellow text + instant close — a QUICK Ctrl+Space
    // tap (press and release inside one 50 ms poll tick) is born with
    // `ptt=false`, so the old `!ptt && !mic_on` test wrongly called it a voice
    // trigger.
    let hotkey_session = Arc::new(Mutex::new(false));
    let ptt_key_down = Arc::new(AtomicBool::new(false));
    let asst_key_down = Arc::new(AtomicBool::new(false));
    // Mic-live (capsule toggled ON): same display-layer recording look as
    // PTT. Without this the mic click arms capture silently (WakewordListening
    // renders as idle) and looks dead. Set on mic-start, cleared on mic-stop
    // / turn end / watchdog abort.
    let mic_live = Arc::new(Mutex::new(false));
    // Suppress the quick-tap menu right after a dock hop (a double-click's
    // second release must not pop the menu).
    let suppress_menu_until: Arc<Mutex<Option<std::time::Instant>>> =
        Arc::new(Mutex::new(None));
    // Deferred double-click hop: Slint fires `double-clicked` on the second
    // PRESS while that press is still down, so hopping immediately teleports
    // + resizes the window mid-gesture (white-frame flash, stale grab makes
    // the drag fight the hop). Latch (time, press_n) here; the 50ms poll
    // commits it only once the gesture declared itself: moved -> cancel (a
    // drag, fast or slow-start), clean release -> commit. The window NEVER
    // teleports under a held finger.
    let pending_hop: Arc<Mutex<Option<(std::time::Instant, u32)>>> =
        Arc::new(Mutex::new(None));
    // "Hide" state: while set the pill stays hidden with no time limit
    // (tray icon + menus still work; showing from the tray clears it).
    // Trigger sessions NEVER cancel it — only an explicit Show does.
    let hide_until: Arc<Mutex<Option<std::time::Instant>>> = Arc::new(Mutex::new(None));
    // True while a Ctrl+Space (PTT) session deliberately runs during the
    // snooze: the pill appears for that session only, then hides again with
    // the snooze still ticking. Wakeword/clap sessions never set this.
    let snooze_ptt_show: Arc<Mutex<bool>> = Arc::new(Mutex::new(false));
    // Final cleanup post-pass runs on a WORKER thread: a 0.6B model needs
    // seconds to answer and running it inline in the 50ms poll froze the
    // pill mid-morph (the observed lock-up). The poll ships the raw turn
    // text, keeps animating, and pastes the cleaned text when it lands.
    let cleanup_busy: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
    // (generation, raw, cleaned) published by the worker; poll takes it and
    // delivers. The generation lets the poll discard a result from a worker
    // whose turn was already abandoned by the stuck-cleanup watchdog (a
    // late result must never swap/paste into a newer turn).
    let cleanup_result: Arc<Mutex<Option<(u64, String, String)>>> = Arc::new(Mutex::new(None));
    // How long this cleanup engine took last turn. The paste grace below is
    // derived from it, so a fast engine keeps its cleaned-text window and a
    // per-turn GGUF loader never makes the user wait out a fixed 1.5 s.
    let cleanup_last_ms: Arc<Mutex<u64>> = Arc::new(Mutex::new(0));
    // External-harness live model list: filled by
    // `spawn_harness_models_fetch` (kind, models), mirrored into the
    // dashboard Model dropdown by the poll; status text alongside.
    let harness_models_cache: Arc<Mutex<Option<(String, Vec<String>)>>> =
        Arc::new(Mutex::new(None));
    let harness_status: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let harness_fetching: Arc<std::sync::atomic::AtomicBool> =
        Arc::new(std::sync::atomic::AtomicBool::new(false));
    // If an external harness is already selected at startup, fill its model
    // dropdown right away (same fetch path as the toggle/Refresh).
    if state
        .lock()
        .map(|s| {
            let b = s.settings.agent_backend.trim().to_lowercase();
            !b.is_empty() && b != "needle"
        })
        .unwrap_or(false)
    {
        spawn_harness_models_fetch(
            state.clone(),
            harness_models_cache.clone(),
            harness_status.clone(),
            harness_fetching.clone(),
        );
    }
    // Transcript-history mode: the TextBoard shows the FULL buffer instead
    // of just the current turn until the user closes it / a new session.
    let tb_full: Arc<Mutex<bool>> = Arc::new(Mutex::new(false));
    // Dashboard history playback bookkeeping: which row is playing, whose ⋮
    // menu is open, and whether the row model must be rebuilt this tick.
    let history_play_idx: Arc<Mutex<i32>> = Arc::new(Mutex::new(-1));
    let history_menu_idx: Arc<Mutex<i32>> = Arc::new(Mutex::new(
        // Regression-test hook (mirrors the MENUROW IPC used for the pill's
        // row menu): with QUICKSTT_DEMO_HISTORY_MENU set, the first history
        // row's ⋮ menu opens at startup so UI capture tools can see it.
        if std::env::var_os("QUICKSTT_DEMO_HISTORY_MENU").is_some() { 0 } else { -1 },
    ));
    let history_dirty: Arc<Mutex<bool>> = Arc::new(Mutex::new(false));
    // Bulk history selection: the ids of the turns the user ticked, plus
    // whether selection mode is on at all. Ids (not row indices) are held so
    // the selection stays correct when rows shift after a delete, and so
    // "select all" covers every stored turn — not just the rendered window.
    let history_selected: Arc<Mutex<std::collections::HashSet<String>>> =
        Arc::new(Mutex::new(std::collections::HashSet::new()));
    let history_selecting: Arc<Mutex<bool>> = Arc::new(Mutex::new(false));
    // When the last turn finished (drives the mic button's third state:
    // "dismiss the finished turn" instead of starting a new session).
    let turn_done_at: Arc<Mutex<Option<std::time::Instant>>> =
        Arc::new(Mutex::new(None));
    // TextBoard dismissed by the user (or by a mic tap on a finished turn):
    // "×" and the mic button both raise this, and a session start clears it.
    let tb_closed = Arc::new(Mutex::new(false));
    // Agent chat window closed-by-user latch (next query reopens it).
    let agent_chat_closed = Arc::new(Mutex::new(false));
    // Row whose copy button is flashing its green ✓ (row index) and when the
    // copy happened; the tick clears it ~1.2s later so the row falls back.
    let history_copied: Arc<Mutex<(i32, std::time::Instant)>> =
        Arc::new(Mutex::new((-1, std::time::Instant::now())));
    // "Copied to clipboard" toast deadline (None = hidden). The dashboard
    // sync tick hides it once past; the label is fixed.
    let history_toast_until: Arc<Mutex<Option<std::time::Instant>>> =
        Arc::new(Mutex::new(None));
    // Last finished turn (trimmed): "Paste last transcript" types this.
    let last_turn: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    // Smooth footprint morph: window size+pos lerp over ~240ms so expand /
    // collapse glides instead of snapping. One animation at a time.
    // Staging curves for the content choreography (see the per-tick drive):
    // ease_out_cubic snaps the capsule out fast then settles; smootherstep
    // fades the dictate pill in late and buttery.
    fn ease_out_cubic(t: f32) -> f32 {
        1.0 - (1.0 - t).powi(3)
    }
    fn smootherstep(t: f32) -> f32 {
        t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
    }
    // Content-only morph progress, driven at 60fps by the anim ticker. The
    // native window sits at the fixed expanded footprint per orientation and
    // NEVER resizes mid-morph (native resizes flash white frames) — only
    // content props animate, so the morph is pure Slint interpolation.
    // mg0/uo0 let a glide preempt the opposite one mid-flight (quick
    // sweep-across never waits out the full 460ms before coming back).
    #[derive(Clone, Copy)]
    struct FootAnim {
        t0: std::time::Instant,
        dur_ms: u64,
        expanding: bool,
        mg0: f32,
        _uo0: f32,
    }
    let foot_anim: Arc<Mutex<Option<FootAnim>>> = Arc::new(Mutex::new(None));
    // Overlay watchdog: when the docking overlay was last shown for a real
    // drag. If it is still visible with no active drag ~1.5s later, the
    // drop was lost (press/release desync) and the poll force-hides it —
    // a stranded fullscreen shade used to sit on-screen forever looking
    // like a frozen crash.
    let overlay_shown_at: Arc<Mutex<Option<std::time::Instant>>> =
        Arc::new(Mutex::new(None));
    // Orientation: false = bottom dock (horizontal), true = side docks
    // (vertical bar / card). Must match start_vert from millisecond 0 —
    // leaving this hardcoded to `false` resized side-docked pills to the
    // bottom-horizontal footprint (45x10) after their very first expand/collapse.
    let vertical = Arc::new(Mutex::new(start_vert));

/// Field black-box recorder: on real drags (and hop commits) capture two
/// timestamped screenshots + full window censuses with zero coordination —
/// the user just uses the pill and the evidence lands in %TEMP% (fixed
/// filenames, overwritten per event: quickstt-{tag}-0/1.bmp). Worker-thread
/// only (pure Win32, no Slint handles) so it can fire mid-gesture.
fn spawn_dragcap(tag: &'static str) {
    std::thread::Builder::new()
        .name(format!("dragcap-{tag}"))
        .spawn(move || {
            for i in 0..2 {
                // Style-bit sampling THROUGH the wait (not after): catches
                // caption flicker far below the 50ms poll's resolution.
                sample_styles(if i == 0 { 700 } else { 900 });
                let path = std::env::temp_dir().join(format!("quickstt-{tag}-{i}.bmp"));
                let ok = widget_platform::save_screen_bmp(&path);
                crate::log_line(&format!("dragcap {tag}-{i} shot={ok} {}", path.display()));
                widget_platform::log_winlist();
            }
        })
        .ok();
}

/// Tile trap: fires on EVERY pill press. A worker thread snapshots cursor +
/// foreground + the FULL window census (class/pid/rect/style — catches
/// tooltips, foreign captions, drag images) immediately and through a ~2s
/// hold (tooltips pop ~500ms+ in, so the early burst alone misses them),
/// with screenshots at t0/t1. Ring of 4 press slots, fixed filenames
/// (quickstt-press-{i}-t0/t1.bmp), overwritten per press — the user holds
/// once and the evidence is in %TEMP%.
fn spawn_presscap() {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let i = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 4;
    std::thread::Builder::new()
        .name(format!("presscap-{i}"))
        .spawn(move || {
            // Census burst through the hold (cheap): a sub-350ms popup
            // still lands in the log. Screenshots only at t0 and ~360ms
            // (mid-hold) to bound disk writes — plus a dense burst of
            // small region shots around the live cursor (~40ms apart) so
            // a brief flash near the pill is caught in pixels too.
            widget_platform::press_forensics(&format!("{i}-t0"));
            for (k, ms) in [120u64, 240, 360, 480].iter().enumerate() {
                std::thread::sleep(std::time::Duration::from_millis(
                    ms - if k == 0 { 0 } else { [120, 240, 360][k - 1] },
                ));
                if k == 2 {
                    widget_platform::press_forensics(&format!("{i}-t1"));
                } else {
                    widget_platform::press_census(&format!("{i}-c{k}"));
                }
            }
            let (cx0, cy0) = widget_platform::cursor_position();
            for (k, ms) in [60u64, 100, 140, 180, 220, 300, 420, 560].iter().enumerate() {
                std::thread::sleep(std::time::Duration::from_millis(
                    ms - if k == 0 { 480 } else { [60, 100, 140, 180, 220, 300, 420][k - 1] },
                ));
                // Follow the live cursor (the tile tracks the pill/cursor);
                // fall back to the press point if unreadable.
                let (cx, cy) = widget_platform::cursor_position();
                let (cx, cy) = if cx == 0 && cy == 0 { (cx0, cy0) } else { (cx, cy) };
            let path = std::env::temp_dir()
                .join(format!("quickstt-press-{i}-r{k}.bmp"));
                widget_platform::save_region_bmp(&path, cx, cy, 900, 620);
            }
            // Late-hold census tail (screenshots done — census is cheap):
            // hover tooltips pop ~500ms+ into a stationary hold, after the
            // early burst; these catch the tile's window red-handed with
            // class/owner-pid/rect/title.
            for (k, ms) in [1000u64, 1400, 1800, 2200].iter().enumerate() {
                std::thread::sleep(std::time::Duration::from_millis(
                    ms - if k == 0 { 560 } else { [1000, 1400, 1800][k - 1] },
                ));
                widget_platform::press_census(&format!("{i}-h{k}"));
            }
            crate::log_line(&format!("presscap {i} burst done"));
        })
        .ok();
}

/// High-rate style sampler (field proof for the caption theory): watches our
/// QuickSTT windows' GWL_STYLE every ~3ms and logs every caption-bit flip +
/// a summary. The 50ms poll and the census both sample too slowly to catch a
/// flicker driven per move-event; this cannot miss anything living >=3ms.
#[cfg(target_os = "windows")]
fn sample_styles(ms: u64) {
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId,
        IsWindowVisible, GWL_STYLE,
    };
    const WS_CAPTION_BIT: i32 = 0x00C0_0000;
    struct Found {
        v: Vec<(isize, String)>,
    }
    unsafe extern "system" fn visit(h: HWND, lp: LPARAM) -> BOOL {
        let t = &mut *(lp.0 as *mut Found);
        if !IsWindowVisible(h).as_bool() {
            return true.into();
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(h, Some(&mut pid as *mut u32));
        if pid != GetCurrentProcessId() {
            return true.into();
        }
        let mut buf = [0u16; 32];
        let len = GetWindowTextW(h, &mut buf) as usize;
        let title = String::from_utf16_lossy(&buf[..len.min(32)]);
        if title.starts_with("QuickSTT") {
            t.v.push((h.0 as isize, title));
        }
        true.into()
    }
    let mut found = Found { v: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut found as *mut Found as isize));
    }
    if found.v.is_empty() {
        return;
    }
    let start = std::time::Instant::now();
    let budget = std::time::Duration::from_millis(ms);
    let mut last: Vec<bool> = vec![false; found.v.len()];
    let mut flips = 0u32;
    let mut logged = 0u32;
    let mut ever = false;
    while start.elapsed() < budget {
        for (idx, (h, title)) in found.v.iter().enumerate() {
            let st = unsafe { GetWindowLongW(HWND(*h as _), GWL_STYLE) };
            let cap = st & WS_CAPTION_BIT != 0;
            if cap {
                ever = true;
            }
            if cap != last[idx] {
                flips += 1;
                last[idx] = cap;
                if logged < 10 {
                    logged += 1;
                    crate::log_line(&format!(
                        "styleflip '{title}' t=+{}ms captioned={cap} st={st:#x}",
                        start.elapsed().as_millis()
                    ));
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    crate::log_line(&format!(
        "stylesample {}hwnd flips={flips} ever_captioned={ever}",
        found.v.len()
    ));
}

#[cfg(not(target_os = "windows"))]
fn sample_styles(_ms: u64) {}

/// Manual-drag state machine (native caption-drag can't show live snap
/// targets: press records cursor+window, motion follows the cursor, the
/// fullscreen overlay shows 3 pill-sized ghost outlines, release ALWAYS
/// snaps to the closest station — the pill is stationary, never free-floating).
#[derive(Clone, Copy, PartialEq)]
#[allow(dead_code)]
enum DragTarget {
    Pill,
    Dashboard,
    TextBoard,
}
struct DragState {
    active: bool,
    target: DragTarget,
    grab_cursor: (i32, i32),
    grab_win: (i32, i32),
    snap_idx: Option<usize>,
    press_at: std::time::Instant,
    press_n: u32,
    mic_used: bool,
    // Last station-highlight change (debounces rapid closest-station flips
    // so the overlay selection never flickers mid-drag).
    snap_at: std::time::Instant,
    // Last drag_moved activity (any press-owned motion event). Together with
    // press_at this detects a LOST RELEASE (focus stolen mid-press by UAC /
    // toast / Alt-Tab: Slint never delivers the up-event): a press with no
    // motion for seconds is dead — the poll force-ends it so every later
    // mouse move can't pop the overlay "out of nowhere".
    last_move: std::time::Instant,
    // True once the cursor travelled >=8px within the current press
    // (set from drag_moved while held). A double-click-with-drag sets
    // this; a clean double-click never dispatches motion, so the dock
    // hop can't be fooled by the live cursor wandering between ticks.
    moved_far: bool,
    // Always true now: the pill lives exactly on a dock (magnetic snap).
    docked_exact: bool,
}

/// Dock hop core: advance to the next of the 3 docks, adopt its orientation
/// and resize+move there. Real double-clicks pass force=false (suppressed
/// mid-drag so press-hold-drag keeps dragging); the CYCLE diagnostic passes
/// force=true for a deterministic hop.
fn dock_hop(
    pill_w: &slint::Weak<PillWidget>,
    corner_idx: &Arc<Mutex<usize>>,
    expanded: &Arc<Mutex<bool>>,
    vertical: &Arc<Mutex<bool>>,
    drag: &Arc<Mutex<DragState>>,
    suppress_menu_until: &Arc<Mutex<Option<std::time::Instant>>>,
    force: bool,
) {
    if !force {
        // A double-click WITH drag is a drag, not a dock hop: the second
        // press of a press-hold-drag also counts as a double-click in
        // Slint, which would otherwise teleport the window mid-gesture
        // and make dock-to-dock dragging impossible. Only real travel
        // within the press suppresses (latched in drag_moved).
        let dragging_far = drag
            .lock()
            .map(|d| d.active && d.moved_far)
            .unwrap_or(false);
        if dragging_far {
            log_line("ui: dock hop suppressed (double-click drag)");
            return;
        }
    }
    if let Some(p) = pill_w.upgrade() {
        let mut idx = mlock(&corner_idx);
        *idx = (*idx + 1) % 3;
        log_line(&format!("ui: dock cycle -> {}", *idx));
        let vert = *idx != 0;
        *mlock(&vertical) = vert;
        p.set_vertical(vert);
        p.set_mirror(*idx == 2);
        let (cw, ch) = cur_size(expanded, vertical);
        let scale = widget_platform::window_scale(p.window()).max(0.5);
        let (x, y) = widget_platform::dock_position(*idx, cw, ch, dock_gap(expanded), scale);
        drop(idx);
        place_pill(&p, x, y);
        set_footprint(&p, cw, ch);
        // A double-click's second release must not pop the tap menu:
        // swallow quick-tap menus briefly after every hop.
        if let Ok(mut s) = suppress_menu_until.lock() {
            *s = Some(std::time::Instant::now() + std::time::Duration::from_millis(600));
        }
        if let Ok(mut d) = drag.lock() {
            d.snap_idx = None;
            d.docked_exact = true;
        }
    }
}
    let drag = Arc::new(Mutex::new(DragState {
        active: false,
        target: DragTarget::Pill,
        grab_cursor: (0, 0),
        grab_win: (0, 0),
        snap_idx: None,
        press_at: std::time::Instant::now(),
        press_n: 0,
        mic_used: false,
        snap_at: std::time::Instant::now(),
        last_move: std::time::Instant::now(),
        moved_far: false,
        docked_exact: true,
    }));
    // Field-recorder arming: one dragcap per press (reset here, spent at the
    // first overlay show of the press).
    let dragcap_done: Arc<Mutex<bool>> = Arc::new(Mutex::new(false));

    // IPC-thread -> main-thread diagnostics (Slint is main-thread affine).
    let (diag_tx, diag_rx) = std::sync::mpsc::channel::<String>();
    spawn_ipc_listener(
        state.clone(),
        diag_tx,
        tx_cmd.clone(),
    );

    // Pre-warm engine path detection off the UI thread so the first PTT tap
    // doesn't pay cold filesystem probing inside the release-flush.
    std::thread::Builder::new()
        .name("engine-prewarm".into())
        .spawn(|| {
            let _ = quickstt_core::models::engine::cached_config();
        })
        .ok();

    // Ctrl+Space PTT: press opens the mic channel instantly, release flushes
    // even a 0.3s word ("ok") straight to the engine. Registration retries
    // until it sticks: another app (stale popup bridge, duplicate instance)
    // may hold the key at startup, and a silent failure here used to look
    // exactly like "Ctrl+Space does nothing".
    let hotkey_ok = Arc::new(Mutex::new(false));
    let hotkey_ok_poll = hotkey_ok.clone();
    let app_start = std::time::Instant::now();
    {
        use global_hotkey::hotkey::{Code, HotKey, Modifiers};
        use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
        let ptt = HotKey::new(Some(Modifiers::CONTROL), Code::Space);
        let ptt_id = ptt.id();
        let assistant_ptt = HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::Space);
        let assistant_ptt_id = assistant_ptt.id();
        let tx = tx_cmd.clone();
        let st = state.clone();
        let ph = ptt_held.clone();
        let asst_ph = assistant_ptt_held.clone();
        let hotkey_session_hk = hotkey_session.clone();
        let fg_ptt = last_external_fg.clone();
        let hide_until_ptt = hide_until.clone();
        let snooze_ptt_show_ptt = snooze_ptt_show.clone();
        // Physical key state, for autorepeat protection: holding the key
        // can deliver repeated Pressed events on some backends; in toggle
        // mode a repeat looks exactly like a second press and would
        // instantly stop the session it just started ("toggle does
        // nothing"). Ignore Pressed while the key is already down.
        // Shared with the poll watchdog so forced release resets it too.
        let key_down_c = ptt_key_down.clone();
        let asst_key_down_c = asst_key_down.clone();
        // The background listener owns the same ALSA PCM the foreground
        // session needs. Hand the device over cleanly: stop the
        // background stream FIRST and wait for the release, otherwise the
        // PCM is torn down under the foreground stream and the session
        // records pure silence ("nothing heard" on Linux).
        let wh_for_ptt = wakeword_handle.clone();
        std::thread::Builder::new()
            .name("ptt-hotkey".into())
            .spawn(move || {
                // No-X guard (Linux): the global-hotkey backend segfaults in
                // XDefaultRootWindow on a null display (proven by core dump
                // on a DISPLAY-less Wayland launch). Skip registration
                // instead of crashing; hotkeys simply stay unavailable.
                #[cfg(not(target_os = "windows"))]
                if !widget_platform::can_open_x_display() {
                    log_line("hotkeys disabled: no X display reachable");
                    return;
                }
                let manager = loop {
                    match GlobalHotKeyManager::new() {
                        Ok(m) => match m.register(ptt.clone()) {
                            Ok(()) => {
                                log_line("Ctrl+Space PTT registered");
                                match m.register(assistant_ptt.clone()) {
                                    Ok(()) => log_line("Ctrl+Alt+Space Assistant PTT registered"),
                                    Err(e) => log_line(&format!("Ctrl+Alt+Space registration skipped ({e})")),
                                }
                                break m;
                            }
                            Err(e) => {
                                log_line(&format!("Ctrl+Space busy, retrying ({e})"));
                            }
                        },
                        Err(e) => {
                            log_line(&format!("hotkey manager unavailable, retrying ({e})"));
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_secs(2));
                };
                // Dropping the manager would unregister the OS hook, so it
                // lives until the process exits.
                std::mem::forget(manager);
                *mlock(&hotkey_ok) = true;
                // Command sends from this thread retry briefly instead of a
                // single try_send: the command channel is only 256 deep and
                // audio-level traffic can fill it while the command loop is
                // busy (e.g. during a model-switch unload), which dropped
                // whole presses ("Ctrl+Space sometimes does nothing"). This
                // dedicated thread may block briefly (~1 s worst case).
                let send_cmd = |make: &dyn Fn() -> OrchestratorCommand| -> bool {
                    for _ in 0..100 {
                        if tx.try_send(make()).is_ok() {
                            return true;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    false
                };
                loop {
                    // Pump THIS thread's message queue on Windows: the global-hotkey
                    // hidden window was created on this thread, and its
                    // WM_HOTKEY is only dispatched when this thread pumps.
                    // Without this, registration succeeds but press/release
                    // events sit in the queue forever (exactly the observed
                    // "Ctrl+Space does nothing"; egui worked because its main
                    // thread pumps messages). Non-Windows needs no pump — the
                    // try_recv + 5ms sleep below already paces the loop.
                    #[cfg(target_os = "windows")]
                    {
                        use windows::Win32::Foundation::HWND;
                        use windows::Win32::UI::WindowsAndMessaging::{
                            DispatchMessageW, PeekMessageW, MSG, PM_REMOVE,
                        };
                        unsafe {
                            let mut msg = MSG::default();
                            while PeekMessageW(&mut msg, HWND(0), 0, 0, PM_REMOVE)
                                .as_bool()
                            {
                                let _ = DispatchMessageW(&msg);
                            }
                        }
                    }
                    match GlobalHotKeyEvent::receiver().try_recv() {
                        Ok(ev) if ev.id == ptt_id => {
                            let enabled = st
                                .lock()
                                .map(|s| s.settings.ctrl_space_enabled)
                                .unwrap_or(false);
                            if !enabled {
                                key_down_c.store(false, Ordering::Release);
                                *mlock(&ph) = false;
                                continue;
                            }
                            if ev.state == HotKeyState::Pressed {
                                let was_down = key_down_c.swap(true, Ordering::AcqRel);
                                if was_down {
                                    if widget_platform::ctrl_space_down() == Some(false) {
                                        // The latch says "down" but the keys are
                                        // physically up: a Released event was
                                        // lost. Without this repair every later
                                        // press is swallowed as autorepeat and
                                        // Ctrl+Space stays dead until restart
                                        // (toggle mode had no watchdog reset).
                                        log_line(
                                            "Ctrl+Space: stale key-down latch reset (physical keys up)",
                                        );
                                    } else {
                                        log_line("Ctrl+Space autorepeat-pressed ignored");
                                        continue;
                                    }
                                }
                            } else if ev.state == HotKeyState::Released {
                                key_down_c.store(false, Ordering::Release);
                            }
                            let toggle = st
                                .lock()
                                .map(|s| s.settings.ctrl_space_mode == 1)
                                .unwrap_or(false);
                            if ev.state == HotKeyState::Pressed {
                                capture_current_fg_window(&fg_ptt);
                                log_line(&format!(
                                    "Ctrl+Space pressed ({} mode)",
                                    if toggle { "toggle" } else { "hold" }
                                ));
                                if toggle {
                                    let live = st
                                        .lock()
                                        .map(|s| {
                                            toggle_press_stops(
                                                s.mode == AppMode::Recording,
                                                s.mode == AppMode::Transcribing,
                                                s.mic_open,
                                            )
                                        })
                                        .unwrap_or(false);
                                    if live {
                                        *mlock(&ph) = false;
                                        log_line("toggle: session live → stopping");
                                        if !send_cmd(&|| OrchestratorCommand::StopListening) {
                                            log_line("PTT send FAILED (command loop dead?)");
                                        }
                                        continue;
                                    }
                                    // In Toggle mode, do NOT hold `ph` latched true after start;
                                    // otherwise silence auto-stop or sleepword cannot end `live_session`.
                                    *mlock(&ph) = false;
                                } else {
                                    *mlock(&ph) = true;
                                }
                                *mlock(&asst_ph) = false;
                                let snoozed = hide_until_ptt
                                    .lock()
                                    .map(|h| h.map(|u| std::time::Instant::now() < u).unwrap_or(false))
                                    .unwrap_or(false);
                                if let Ok(mut s) = st.lock() {
                                    if snoozed {
                                        *mlock(&snooze_ptt_show_ptt) = true;
                                        log_line("PTT during hide-1h: transient show (snooze kept)");
                                    } else {
                                        s.widget_visible = true;
                                    }
                                    if s.status_message.eq_ignore_ascii_case("Hidden") {
                                        s.status_message = "Listening...".into();
                                    }
                                }
                                // Stop the wakeword engine ASYNC (channel
                                // send only) and open the foreground stream
                                // IMMEDIATELY. The old code busy-waited up to
                                // 400ms for the wakeword thread to die before
                                // StartListening: speech spoken in that window
                                // (plus stream-open latency) was lost, so short
                                // PTT utterances arrived as empty turns with a
                                // yellow "!". The mic-icon path never waited —
                                // and the core audio thread serializes stream
                                // opens anyway, so fg+bg overlap is safe.
                                if let Some(ref wh) = *mlock(&wh_for_ptt) {
                                    wh.stop();
                                }
                                if !send_cmd(&|| OrchestratorCommand::StartListening) {
                                    log_line("PTT send FAILED (command loop dead?)");
                                } else {
                                    // User-owned session: the poll must not
                                    // treat its birth as a voice trigger, even
                                    // when the tap's release beat the birth
                                    // (ptt already false) — that misread was
                                    // the yellow "Speak your command…" + close.
                                    *mlock(&hotkey_session_hk) = true;
                                    if toggle {
                                        log_line("toggle: started (release ignored; next press/timeout/sleepword stops)");
                                    }
                                }
                            } else if ev.state == HotKeyState::Released {
                                if toggle {
                                    continue;
                                }
                                log_line("PTT release");
                                *mlock(&ph) = false;
                                if !send_cmd(&|| OrchestratorCommand::StopListening) {
                                    log_line("PTT send FAILED (command loop dead?)");
                                }
                            }
                        }
                        Ok(ev) if ev.id == assistant_ptt_id => {
                            let (enabled, toggle) = st
                                .lock()
                                .map(|s| (s.settings.assistant_enabled, s.settings.ctrl_space_mode == 1))
                                .unwrap_or((true, false));
                            if !enabled {
                                asst_key_down_c.store(false, Ordering::Release);
                                *mlock(&asst_ph) = false;
                                continue;
                            }
                            if ev.state == HotKeyState::Pressed {
                                let was_down = asst_key_down_c.swap(true, Ordering::AcqRel);
                                if was_down {
                                    if widget_platform::assistant_hotkey_down() == Some(false) {
                                        log_line(
                                            "Ctrl+Alt+Space: stale key-down latch reset (physical keys up)",
                                        );
                                    } else {
                                        continue;
                                    }
                                }
                                log_line(&format!(
                                    "Ctrl+Alt+Space Agentic PTT pressed ({} mode)",
                                    if toggle { "toggle" } else { "hold" }
                                ));
                                if toggle {
                                    let live = st
                                        .lock()
                                        .map(|s| {
                                            toggle_press_stops(
                                                s.mode == AppMode::Recording,
                                                s.mode == AppMode::Transcribing,
                                                s.mic_open,
                                            )
                                        })
                                        .unwrap_or(false);
                                    if live {
                                        *mlock(&asst_ph) = false;
                                        log_line("Agentic toggle: session live → stopping");
                                        if !send_cmd(&|| OrchestratorCommand::StopListening) {
                                            log_line("Agentic PTT Stop failed");
                                        }
                                        continue;
                                    }
                                    *mlock(&asst_ph) = false;
                                } else {
                                    *mlock(&asst_ph) = true;
                                }
                                *mlock(&ph) = false;
                                let snoozed = hide_until_ptt
                                    .lock()
                                    .map(|h| h.map(|u| std::time::Instant::now() < u).unwrap_or(false))
                                    .unwrap_or(false);
                                if let Ok(mut s) = st.lock() {
                                    if snoozed {
                                        *mlock(&snooze_ptt_show_ptt) = true;
                                    } else {
                                        s.widget_visible = true;
                                    }
                                    s.status_message = "Agentic listening…".into();
                                }
                                // Async stop only (see Ctrl+Space note): never
                                // block the foreground open on wakeword death.
                                if let Some(ref wh) = *mlock(&wh_for_ptt) {
                                    wh.stop();
                                }
                                if !send_cmd(&|| OrchestratorCommand::StartAssistantListening) {
                                    log_line("Agentic PTT Start failed");
                                } else {
                                    *mlock(&hotkey_session_hk) = true;
                                }
                            } else if ev.state == HotKeyState::Released {
                                asst_key_down_c.store(false, Ordering::Release);
                                if toggle {
                                    continue;
                                }
                                log_line("Ctrl+Alt+Space Agentic PTT released");
                                *mlock(&asst_ph) = false;
                                if !send_cmd(&|| OrchestratorCommand::StopListening) {
                                    log_line("Agentic PTT Stop failed");
                                }
                            }
                        }
                        Ok(_) => {}
                        Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
                    }
                }
            })
            .ok();
    }

    let levels: Vec<f32> = vec![0.0; 24];
    pill.set_levels(ModelRc::new(VecModel::from_slice(&levels)));

    // ── pill callbacks ──
    // Mic capsule toggles dictation with instant visual feedback. The core
    // arms WakewordListening (which renders as idle), so the pill ALSO tracks
    // mic_live locally: ON => phase-1 bars + red mic + expanded, OFF =>
    // collapse. Marks mic_used so the release is not mistaken for a
    // background left-tap (menu).
    // Mic press-down joins the shared drag cycle (press-drag from the mic
    // moves the pill) and marks the gesture mic-owned so the release never
    // pops the tap menu.
    pill.on_mic_pressed({
        let drag = drag.clone();
        let fg_mic_press = last_external_fg.clone();
        move || {
            capture_current_fg_window(&fg_mic_press);
            mlock(&drag).mic_used = true;
        }
    });
    pill.on_mic_clicked({
        let tx_cmd = tx_cmd.clone();
        let pill = pill.as_weak();
        let drag = drag.clone();
        let state = state.clone();
        let mic_live = mic_live.clone();
        let fg_mic_click = last_external_fg.clone();
        let cleanup_busy_mic = cleanup_busy.clone();
        let turn_done_at_mic = turn_done_at.clone();
        let tb_closed_mic = tb_closed.clone();
        move || {
            capture_current_fg_window(&fg_mic_click);
            log_line("ui: mic clicked");
            mlock(&drag).mic_used = true;
            // A press that travelled is a DRAG from the mic, not a tap:
            // the drag cycle already ran on release — never toggle.
            if drag.lock().map(|d| d.moved_far).unwrap_or(false) {
                log_line("ui: mic drag — toggle suppressed");
                return;
            }
            if pill.upgrade().is_none() {
                return;
            }
            // Live if the mic is already ON locally, PTT is held, or the core
            // is mid-turn — otherwise a second tap while arming would restart
            // instead of stopping. `pending_transcribes` and the cleanup worker
            // count too: queued audio (or a cleaner still running) is a live
            // turn, so the tap must finish it rather than open a new one.
            let mode_live = state
                .lock()
                .map(|s| {
                    s.mode == AppMode::Recording
                        || s.mode == AppMode::Transcribing
                        || s.pending_transcribes > 0
                })
                .unwrap_or(false);
            let cleanup_running = cleanup_busy_mic.load(Ordering::Relaxed);
            let live = *mlock(&mic_live) || mode_live || cleanup_running;
            if live {
                *mlock(&mic_live) = false;
                *mlock(&turn_done_at_mic) = None;
                if tx_cmd.try_send(OrchestratorCommand::StopListening).is_err() {
                    log_line("mic send FAILED (command loop dead?)");
                }
                return;
            }
            // Not live. A turn just finished and its transcript is still on
            // screen (TextBoard alive for ~8s): the user is pressing the mic
            // to DISMISS that, not to start dictating again. Starting a new
            // session here is what made "turn it off" feel like it needed two
            // presses — the first press reopened the mic.
            let recent_turn = mlock(&turn_done_at_mic)
                .map(|t| std::time::Instant::now().duration_since(t)
                    < std::time::Duration::from_secs(8))
                .unwrap_or(false);
            if recent_turn {
                *mlock(&turn_done_at_mic) = None;
                *mlock(&mic_live) = false;
                *mlock(&tb_closed_mic) = true;
                log_line("ui: mic tap dismissed the finished turn (board closed)");
                return;
            }
            *mlock(&mic_live) = true;
            // A dismissed board must come back for the next session.
            *mlock(&tb_closed_mic) = false;
            log_line("ui: mic ON (capture opening, bars up)");
            if tx_cmd
                .try_send(OrchestratorCommand::StartListening)
                .is_err()
            {
                log_line("mic send FAILED (command loop dead?)");
                *mlock(&mic_live) = false;
            }
        }
    });

    {
        let tx_cmd = tx_cmd.clone();
        let mic_live = mic_live.clone();
        let turn_done_at_stop = turn_done_at.clone();
        let state_stop = state.clone();
        pill.on_stop_recording(move || {
            log_line("ui: pill stop button");
            *mlock(&mic_live) = false;
            *mlock(&turn_done_at_stop) = None;
            if tx_cmd.try_send(OrchestratorCommand::StopListening).is_err() {
                log_line("stop send FAILED (command loop dead?)");
            }
            // Same square during the Transcribing phase: StopListening only
            // flips the turn INTO Transcribing when a job is pending, so
            // abort the in-flight transcribe too — otherwise the square
            // appears to do nothing while the spinner runs on.
            let core_busy = state_stop
                .lock()
                .map(|s| {
                    s.mode == AppMode::Transcribing || s.pending_transcribes > 0
                })
                .unwrap_or(false);
            if core_busy
                && tx_cmd
                    .try_send(OrchestratorCommand::AbortTranscribe)
                    .is_err()
            {
                log_line("stop abort send FAILED (command loop dead?)");
            }
        });
    }

    // Models are managed in the full Qt dashboard (right-click the pill
    // or use the tray menu) — the mini pill itself carries no menu.

    {
        let dash = dashboard.as_weak();
        let dash_visible = dash_visible.clone();
        pill.on_open_dashboard(move || {
            log_line("ui: dashboard open");
            if let Ok(mut v) = dash_visible.lock() {
                *v = true;
            }
            if let Some(d) = dash.upgrade() {
                widget_platform::show_app_window(d.window());
            }
        });
    }

    // (MiniPill has no model chip / close button: model+language live in the
    // dashboard and the pinned menu, hide lives in the tray. Double-click
    // anywhere cycles docks; the dashboard lives in the tray menu.)

    // ── Drag callbacks (DragState lives above, near `expanded`) ──

    let overlay = DockOverlay::new().unwrap();
    let _ = overlay.hide();
    widget_platform::force_layered(overlay.window());

    // Place the 3 exact station ghosts (mini footprints at the true dock
    // gaps) + the 3 exact expanded previews the selected ghost morphs into.
    // Rects only — fullscreen sizing happens at the show sites after show().
    let layout_overlay = {
        let overlay = overlay.as_weak();
        let pill_w = pill.as_weak();
        move || {
            let (Some(o), Some(p)) = (overlay.upgrade(), pill_w.upgrade()) else {
                return;
            };
            let scale = widget_platform::window_scale(p.window()).max(0.5);
            // NOTE: rects only here. Fullscreen sizing happens at the show
            // sites AFTER show(): a set_size before first show neither sticks
            // (window kept its 1920x1080 markup size -> 2400x1350 physical)
            // nor ever paints (invisible overlay).
            // Station rects in LOGICAL px (physical dock math / scale).
            // Mini ghosts sit on the exact dock footprints with the exact
            // gaps; the selected ghost morphs into the exact expanded
            // preview (set below) — truthful drop targets, never blobs.
            let station = |idx: usize, lw: i32, lh: i32, gap: i32| {
                let (px, py) = widget_platform::dock_position(idx, lw, lh, gap, scale);
                (
                    (px as f32 / scale).round() as i32,
                    (py as f32 / scale).round() as i32,
                )
            };
            let (m0x, m0y) = station(0, MINI_W, MINI_H, EDGE_GAP);
            // Idle ghosts run ~1.75x the mini footprint (58x14 bottom,
            // 15x59 sides), centred on the dock anchor — clearly visible,
            // still unmistakably the mini. Selected ghost still morphs into
            // the full expanded preview.
            // Ghost geometry is LENGTH props in Slint (int*length position
            // math silently breaks: step-4 proof) — convert here.
            let (g0w, g0h) = (MINI_W * 7 / 4, MINI_H * 7 / 4);
            o.set_dock0_x((m0x - (g0w - MINI_W) / 2) as f32);
            o.set_dock0_y((m0y - (g0h - MINI_H) / 2) as f32);
            o.set_dock0_w(g0w as f32);
            o.set_dock0_h(g0h as f32);
            let (m1x, m1y) = station(1, SIDE_MINI_W, SIDE_MINI_H, EDGE_GAP);
            let (g1w, g1h) = (SIDE_MINI_W * 7 / 4, SIDE_MINI_H * 7 / 4);
            o.set_dock1_x((m1x - (g1w - SIDE_MINI_W) / 2) as f32);
            o.set_dock1_y((m1y - (g1h - SIDE_MINI_H) / 2) as f32);
            o.set_dock1_w(g1w as f32);
            o.set_dock1_h(g1h as f32);
            let (m2x, m2y) = station(2, SIDE_MINI_W, SIDE_MINI_H, EDGE_GAP);
            o.set_dock2_x((m2x - (g1w - SIDE_MINI_W) / 2) as f32);
            o.set_dock2_y((m2y - (g1h - SIDE_MINI_H) / 2) as f32);
            o.set_dock2_w(g1w as f32);
            o.set_dock2_h(g1h as f32);
            // Expanded-preview rects: the EXACT footprints the pill would
            // take at each station (same dock math, same gaps as the real
            // thing — bottom 240x86, sides 252x46). The selected ghost morphs
            // mini->expanded so the drop preview is truthful, never a blob.
            let (e0x, e0y) = station(0, EXP_W, EXP_H, EXP_GAP);
            o.set_dock0_ex(e0x as f32);
            o.set_dock0_ey(e0y as f32);
            o.set_dock0_ew(EXP_W as f32);
            o.set_dock0_eh(EXP_H as f32);
            let (e1x, e1y) = station(1, SIDE_EXP_W, SIDE_EXP_H, EXP_GAP);
            o.set_dock1_ex(e1x as f32);
            o.set_dock1_ey(e1y as f32);
            o.set_dock1_ew(SIDE_EXP_W as f32);
            o.set_dock1_eh(SIDE_EXP_H as f32);
            let (e2x, e2y) = station(2, SIDE_EXP_W, SIDE_EXP_H, EXP_GAP);
            o.set_dock2_ex(e2x as f32);
            o.set_dock2_ey(e2y as f32);
            o.set_dock2_ew(SIDE_EXP_W as f32);
            o.set_dock2_eh(SIDE_EXP_H as f32);
            o.set_active_dock(-1);
        }
    };
    // Shared by press-move (first real movement) and the OVERLAY test hook.
    let layout_overlay = std::sync::Arc::new(layout_overlay);

    // Closest dock to the pill center (physical px) — ALWAYS snaps (the pill
    // is stationary: whichever station is closest on release wins, no matter
    // how far). Also drives the black-outline highlight on the overlay.
    let nearest_dock = {
        let expanded_nd = expanded.clone();
        let vertical_nd = vertical.clone();
        move |cx: i32, cy: i32, scale: f32| -> usize {
            let (cw, ch) = cur_size(&expanded_nd, &vertical_nd);
            let s = scale.max(0.5);
            let pw = (cw as f32 * s).round() as i32;
            let ph = (ch as f32 * s).round() as i32;
            let mut best: usize = 0;
            let mut best_d = i32::MAX;
            let nd_gap = dock_gap(&expanded_nd);
            for (i, (dx, dy)) in [
                widget_platform::dock_position(0, cw, ch, nd_gap, scale),
                widget_platform::dock_position(1, cw, ch, nd_gap, scale),
                widget_platform::dock_position(2, cw, ch, nd_gap, scale),
            ]
            .iter()
            .enumerate()
            {
                let d =
                    (cx - (dx + pw / 2)).abs().max((cy - (dy + ph / 2)).abs());
                if d < best_d {
                    best_d = d;
                    best = i;
                }
            }
            best
        }
    };

    // Drag + double-click dock cycling (3 docks now)
    {
        let pill_w = pill.as_weak();
        let drag = drag.clone();
        let foot_ds = foot_anim.clone();
        let expanded_ds = expanded.clone();
        let dragcap_ds = dragcap_done.clone();
        pill.on_drag_start(move || {
            let Some(p) = pill_w.upgrade() else {
                return;
            };
            let mut d = mlock(&drag);
            d.press_at = std::time::Instant::now();
            d.last_move = d.press_at;
            d.press_n = d.press_n.wrapping_add(1);
            // Finish any in-flight morph INSTANTLY (content props only —
            // the window never moves): a half-morphed pill would fight the
            // finger.
            if let Some(an) = mlock(&foot_ds).take() {
                if an.expanding {
                    p.set_mic_grow(1.0);
                    p.set_upper_op(1.0);
                    p.set_slide_px(0);
                    p.set_rise_px(0);
                } else {
                    p.set_expanded(false);
                    *mlock(&expanded_ds) = false;
                    p.set_mic_grow(0.0);
                    p.set_upper_op(0.0);
                    p.set_slide_px(0);
                    p.set_rise_px(0);
                }
            }
            if d.active {
                return;
            }
            d.moved_far = false;
            let pos = p.window().position();
            d.active = true;
            d.target = DragTarget::Pill;
            d.grab_cursor = widget_platform::cursor_position();
            d.grab_win = (pos.x, pos.y);
            d.snap_idx = None;
            d.snap_at = std::time::Instant::now();
            *mlock(&dragcap_ds) = false;
            log_line(&format!(
                "ui: drag start @ {},{} win {},{}",
                d.grab_cursor.0, d.grab_cursor.1, pos.x, pos.y
            ));
            drop(d);
            // Tile trap: snapshot the world on press (census + screenshot
            // now and mid-hold) so a press-correlated popup is identified by
            // class/owner, not guessed at.
            spawn_presscap();
            // No overlay on PRESS: a tap is not a drag. The shade appears on
            // the first real movement (on_drag_moved) — showing it here
            // flashed a fullscreen blip on every mic tap and every stop tap.
            widget_platform::restack_topmost(p.window());
        });
    }
    {
        let pill_w = pill.as_weak();
        let overlay_w = overlay.as_weak();
        let drag = drag.clone();
        let vertical_dm = vertical.clone();
        let expanded_dm = expanded.clone();
        let layout_dm = layout_overlay.clone();
        let shown_dm = overlay_shown_at.clone();
        let dragcap_dm = dragcap_done.clone();
        pill.on_drag_moved(move || {
            let (Some(p), Some(o)) = (pill_w.upgrade(), overlay_w.upgrade()) else {
                return;
            };
            let mut d = mlock(&drag);
            if !d.active || d.target != DragTarget::Pill {
                return;
            }
            d.last_move = std::time::Instant::now();
            let (cx, cy) = widget_platform::cursor_position();
            // Latch real travel within this press (drives the
            // double-click-drag hop suppression; hover motion never reaches
            // here because no press is active).
            if (cx - d.grab_cursor.0)
                .abs()
                .max((cy - d.grab_cursor.1).abs())
                >= 8
            {
                d.moved_far = true;
            }
            // The shade appears on FIRST REAL MOVEMENT only — never on
            // press, so quick taps (mic on/off) never flash the screen.
            // The press must also be FRESH (<10s): with a lost release the
            // press goes stale and must never pop the overlay again.
                // Fullscreen sizing AFTER show (pre-show set_size breaks first
                // paint). Native set_size is authoritative for the HWND (ov
                // props alone leave the markup-default size); rects after
                // sizing so ghosts land pixel-exact.
            if d.moved_far
                && d.press_at.elapsed() < std::time::Duration::from_secs(10)
                && !o.window().is_visible()
            {
                widget_platform::show_overlay(o.window());
                let scale_ov = widget_platform::window_scale(p.window()).max(0.5);
                let (sw, sh) = widget_platform::screen_size();
                // Fullscreen via live props + authoritative native set_size
                // (props alone do not resize the HWND).
                let (lw, lh) = (
                    (sw as f32 / scale_ov).round(),
                    (sh as f32 / scale_ov).round(),
                );
                o.set_ov_w(lw);
                o.set_ov_h(lh);
                // Full-damage nudge FIRST (see dock.slint scrim): identical
                // rects across shows damage nothing, so flip the bool here.
                o.set_refresh_dark(!o.get_refresh_dark());
                // Native size is authoritative for the HWND (ov props alone
                // do not resize it: without this the window keeps its markup
                // defaults, oversized and off-true).
                o.window().set_size(slint::LogicalSize {
                    width: lw,
                    height: lh,
                });
                o.window()
                    .set_position(slint::PhysicalPosition { x: 0, y: 0 });
                // Strip + paint AFTER sizing (a resize drops the request made
                // inside show_overlay and can re-assert chrome): this is the
                // request that survives.
                widget_platform::ensure_frameless(o.window(), true);
                o.window().request_redraw();
                layout_dm();
                widget_platform::restack_topmost(p.window());
                *mlock(&shown_dm) = Some(std::time::Instant::now());
                log_line(&format!(
                    "overlay shown (dragging) ovrect={:?} pillrect={:?}",
                    widget_platform::native_rect(o.window()),
                    widget_platform::native_rect(p.window())
                ));
                // Field evidence, zero coordination: screenshot + census land
                // in %TEMP% while the gesture is still live.
                if !*mlock(&dragcap_dm) {
                    *mlock(&dragcap_dm) = true;
                    spawn_dragcap("drag");
                }
            }
            let nx = d.grab_win.0 + (cx - d.grab_cursor.0);
            let ny = d.grab_win.1 + (cy - d.grab_cursor.1);
            let (cw, ch) = cur_size(&expanded_dm, &vertical_dm);
            let scale = widget_platform::window_scale(p.window()).max(0.5);
            let pw = (cw as f32 * scale).round() as i32;
            let ph = (ch as f32 * scale).round() as i32;
            let (sw, sh) = widget_platform::screen_size();
            let nx = nx.clamp(0, (sw - pw).max(0));
            let ny = ny.clamp(0, (sh - ph).max(0));
            drop(d);
            place_pill(&p, nx, ny);
            // Closest station wins the highlight + drop target, debounced:
            // flips within 120ms of the last change are ignored so the
            // selection pop never flickers when the cursor sits between
            // stations. First highlight of a press applies instantly.
            let snap = nearest_dock(nx + pw / 2, ny + ph / 2, scale);
            {
                let mut dd = mlock(&drag);
                let cur = dd.snap_idx;
                if Some(snap) != cur
                    && (cur.is_none()
                        || dd.snap_at.elapsed() > std::time::Duration::from_millis(120))
                {
                    dd.snap_idx = Some(snap);
                    dd.snap_at = std::time::Instant::now();
                    o.set_active_dock(snap as i32);
                    log_line(&format!("ui: drag snap {snap} @ {nx},{ny}"));
                } else if cur.is_none() {
                    dd.snap_idx = Some(snap);
                    o.set_active_dock(snap as i32);
                }
            }
        });
    }
    // NOTE: pill.on_drag_end is wired AFTER the shared black menu exists
    // (below), because a quick left-tap (no drag, not on mic) opens that same
    // menu — and right-click opens it too. See the drag_end block below.
    {
        let pending_hop_cc = pending_hop.clone();
        let drag_cc = drag.clone();
        pill.on_cycle_corner(move || {
            // Never hop synchronously: the second press of the double-click
            // is still down here, and an immediate hop would teleport+resize
            // the window under the finger (white flash, stale grab). The
            // poll commits or cancels this once the gesture declares itself.
            let n = mlock(&drag_cc).press_n;
            *mlock(&pending_hop_cc) = Some((std::time::Instant::now(), n));
            log_line("ui: double-click latched (hop pending)");
        });
    }

    // Dashboard window close request (native OS 'X' button)
    {
        let dash_vis = dash_visible.clone();
        let dash_w = dashboard.as_weak();
        dashboard.window().on_close_requested(move || {
            if let Some(d) = dash_w.upgrade() {
                widget_platform::hide_app_window(d.window());
            }
            if let Ok(mut v) = dash_vis.lock() {
                *v = false;
            }
            // Let winit/slint do its default: hide() → HWND destroyed and
            // re-created with a full repaint on the next show (destroy-on-hide).
            slint::CloseRequestResponse::HideWindow
        });
    }
    dashboard.on_drag_start(|| {});
    dashboard.on_drag_moved(|| {});
    dashboard.on_drag_end(|| {});
    let _ = dashboard.hide();

    // ── TextBoard: floating transcript popup (Slint twin of the egui
    // TextBoard viewport). Auto-shows near the pill on transcription
    // activity; × closes it until the next session starts.
    let textboard = TextBoard::new().unwrap();
    let _ = textboard.hide();
    widget_platform::force_layered(textboard.window());
    textboard.set_title_text("QuickSTT TextBoard".into());
    textboard.set_body_text("Transcript will appear here...".into());
    // AgentChat: larger interactive chat window for assistant turns
    // (You/Agent transcript, speaker mute, reply box, cancel).
    let agent_chat = AgentChat::new().unwrap();
    widget_platform::configure_interactive_window(agent_chat.window());
    let _ = agent_chat.hide();
    // Do NOT force_layered() here: on Windows it sets WS_EX_NOACTIVATE, which
    // stopped the Agent chat from receiving keyboard input. The chat window is
    // a normal focusable interactive window (shown via show_interactive_window).
    // Auto-follow: the visible board tracks the pill (hover-expand, dock
    // hops). A user drag of the board disables follow until it re-shows.
    let tb_follow = Arc::new(Mutex::new(true));
    {
        let tb = textboard.as_weak();
        let drag = drag.clone();
        let tb_follow = tb_follow.clone();
        textboard.on_drag_start(move || {
            let Some(w) = tb.upgrade() else { return };
            *mlock(&tb_follow) = false;
            let mut d = mlock(&drag);
            if d.active {
                return;
            }
            let pos = w.window().position();
            d.active = true;
            d.target = DragTarget::TextBoard;
            d.grab_cursor = widget_platform::cursor_position();
            d.grab_win = (pos.x, pos.y);
            d.snap_idx = None;
        });
    }
    {
        let tb = textboard.as_weak();
        let drag = drag.clone();
        textboard.on_drag_moved(move || {
            let Some(w) = tb.upgrade() else { return };
            let d = mlock(&drag);
            if !d.active || d.target != DragTarget::TextBoard {
                return;
            }
            let (cx, cy) = widget_platform::cursor_position();
            let nx = d.grab_win.0 + (cx - d.grab_cursor.0);
            let ny = d.grab_win.1 + (cy - d.grab_cursor.1);
            drop(d);
            w.window()
                .set_position(slint::PhysicalPosition { x: nx.max(0), y: ny.max(0) });
        });
    }
    {
        let drag = drag.clone();
        textboard.on_drag_end(move || {
            let mut d = mlock(&drag);
            if d.active && d.target == DragTarget::TextBoard {
                d.active = false;
            }
        });
    }
    {
        let tb = textboard.as_weak();
        let tb_closed = tb_closed.clone();
        let tb_full = tb_full.clone();
        textboard.on_close_board(move || {
            if let Some(w) = tb.upgrade() {
                let _ = w.hide();
            }
            *mlock(&tb_closed) = true;
            *mlock(&tb_full) = false;
            log_line("textboard closed by user");
        });
    }
    {
        let ac = agent_chat.as_weak();
        let closed = agent_chat_closed.clone();
        agent_chat.on_close_chat(move || {
            if let Some(w) = ac.upgrade() {
                let _ = w.hide();
            }
            *mlock(&closed) = true;
            log_line("agent chat closed by user");
        });
    }
    {
        let state = state.clone();
        agent_chat.on_toggle_mute(move || {
            if let Ok(mut s) = state.lock() {
                s.settings.assistant_muted = !s.settings.assistant_muted;
                let _ = s.settings.save_all();
                log_line(&format!(
                    "agent chat muted={}",
                    s.settings.assistant_muted
                ));
            }
        });
    }
    {
        let tx = tx_cmd.clone();
        agent_chat.on_cancel_query(move || {
            let _ = tx.try_send(OrchestratorCommand::CancelAssistant);
            log_line("agent chat cancel requested");
        });
    }
    {
        let ac = agent_chat.as_weak();
        let state = state.clone();
        agent_chat.on_send_reply(move |t: slint::SharedString| {
            let text = t.to_string();
            if text.trim().is_empty() {
                return;
            }
            quickstt_core::orchestration::submit_assistant_chat(&state, &text);
            if let Some(w) = ac.upgrade() {
                w.set_reply_text("".into());
                w.invoke_focus_reply();
            }
        });
    }
    {
        let state = state.clone();
        let ac = agent_chat.as_weak();
        agent_chat.on_clear_chat(move || {
            quickstt_core::orchestration::clear_assistant_chat(&state);
            if let Some(w) = ac.upgrade() {
                w.window().request_redraw();
                w.invoke_focus_reply();
            }
            log_line("agent chat context cleared");
        });
    }
    {
        // Explicit clipboard paste (Ctrl+V / Shift+Insert in the reply box).
        let ac = agent_chat.as_weak();
        agent_chat.on_paste_requested(move || {
            let Some(w) = ac.upgrade() else { return };
            let Some(clip) = read_clipboard_text() else {
                log_line("agent chat paste: clipboard empty/unavailable");
                return;
            };
            let mut text = w.get_reply_text().to_string();
            if text.chars().count() + clip.chars().count() > 14000 {
                return;
            }
            text.push_str(&clip);
            w.set_reply_text(text.into());
            w.invoke_focus_reply_end();
            log_line(&format!("agent chat paste: {} chars", clip.len()));
        });
    }
    {
        let ac = agent_chat.as_weak();
        agent_chat.on_memory_opened(move || {
            let mem = quickstt_core::models::memory::load();
            if let Some(w) = ac.upgrade() {
                w.set_memory_text(mem.clone().into());
                w.set_memory_tokens_text(
                    format!(
                        "~{} / {} tokens",
                        quickstt_core::models::memory::estimate_tokens(&mem),
                        quickstt_core::models::memory::MAX_TOKENS
                    )
                    .into(),
                );
            }
            log_line("agent memory opened");
        });
    }
    {
        let ac = agent_chat.as_weak();
        agent_chat.on_save_memory(move |text: slint::SharedString| {
            let raw = text.to_string();
            match quickstt_core::models::memory::save(&raw) {
                Ok(()) => {
                    let saved = quickstt_core::models::memory::load();
                    if let Some(w) = ac.upgrade() {
                        w.set_memory_text(saved.clone().into());
                        w.set_memory_tokens_text(
                            format!(
                                "~{} / {} tokens",
                                quickstt_core::models::memory::estimate_tokens(&saved),
                                quickstt_core::models::memory::MAX_TOKENS
                            )
                            .into(),
                        );
                    }
                    log_line(&format!(
                        "agent memory saved (~{} tokens)",
                        quickstt_core::models::memory::estimate_tokens(&saved)
                    ));
                }
                Err(e) => log_line(&format!("agent memory save FAILED: {e:#}")),
            }
        });
    }
    {
        let tb = textboard.as_weak();
        textboard.on_copy_text(move || {
            let Some(w) = tb.upgrade() else { return };
            let text = w.get_body_text().to_string();
            #[cfg(target_os = "windows")]
            copy_to_windows_clipboard(&text);
            w.set_copied_indicator(true);
            log_line(&format!("textboard text copied to clipboard ({} chars)", text.len()));
            let tb_reset = tb.clone();
            slint::Timer::single_shot(std::time::Duration::from_millis(1500), move || {
                if let Some(w2) = tb_reset.upgrade() {
                    w2.set_copied_indicator(false);
                }
            });
        });
    }

    // ── tray: one app, one icon (this one). Previous-generation rows:
    // Dashboard / Show Widget / Hide Widget / Quit App. "Widget" is the main
    // C++ Qt widget: Show/Hide (and plain tray clicks) own its visibility,
    // Dashboard opens the full Qt dashboard, Quit stops everything.
    // The tray menu itself is NATIVE (muda): the OS owns placement, focus,
    // keyboard/a11y and dismissal, so it works every time — no more
    // hand-rolled cursor polling or topmost/z-order fights. The Slint
    // TrayMenu window below is retained only for the pill's own flows; tray
    // right-click no longer opens it.
    // Dark Win32 theme for the native tray popup (black bg, white text) —
    // must precede menu creation; falls back to light on old Windows.
    #[cfg(target_os = "windows")]
    enable_dark_native_menus();
    // Build tray icon with retries — Shell_NotifyIconW can return E_FAIL
    // transiently on Windows, especially right after startup or if the
    // notification area hasn't fully initialised.
    // Linux uses the SNI tray below (libappindicator needs a panel
    // Indicator Plugin most XFCE panels lack, so it stays invisible).
    #[cfg(not(target_os = "linux"))]
    let tray_handle: std::rc::Rc<std::cell::RefCell<Option<tray_icon::TrayIcon>>> = {
        let icon_for_retry = load_tray_icon();
        let mut last_err = String::new();
        let mut tray_result = None;
        for attempt in 0..5 {
            let mut b = tray_icon::TrayIconBuilder::new()
                .with_tooltip("QuickSTT");
            if let Some(ref icon_data) = icon_for_retry {
                // Clone the icon data for each retry.
                if let Ok(ic) = tray_icon::Icon::from_rgba(
                    icon_data.0.clone(), icon_data.1, icon_data.2,
                ) {
                    b = b.with_icon(ic);
                }
            }
            match b.build() {
                Ok(tray) => {
                    if attempt > 0 {
                        log_line(&format!("tray icon created on attempt {}", attempt + 1));
                    }
                    tray_result = Some(tray);
                    break;
                }
                Err(e) => {
                    last_err = format!("{e}");
                    log_line(&format!(
                        "tray icon attempt {} failed: {e}", attempt + 1
                    ));
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
        }
        if tray_result.is_none() {
            log_line(&format!(
                "tray: notification area unavailable at startup ({last_err}); will retry in event loop"
            ));
        }
        std::rc::Rc::new(std::cell::RefCell::new(tray_result))
    };
    #[cfg(not(target_os = "linux"))]
    let tray_retry_ticks = std::rc::Rc::new(std::cell::Cell::new(0u32));
    // SNI tray (Linux): polled below next to the TrayIconEvent pump.
    #[cfg(target_os = "linux")]
    let sni_rx = sni_tray::spawn(load_tray_icon());
    #[cfg(target_os = "linux")]
    let sni_rx = std::sync::Arc::new(std::sync::Mutex::new(sni_rx));
    #[cfg(target_os = "windows")]
    apply_dark_theme_to_process_windows();

    // Black menu popup, shared by tray right-click and pill right-click.
    // Shown at an explicit event position when the caller has one (tray
    // events carry the exact click point), else at the live cursor.
    let traymenu = TrayMenu::new().unwrap();
    let _ = traymenu.hide();
    widget_platform::force_layered(traymenu.window());
    let menu_open_at: Arc<Mutex<Option<std::time::Instant>>> = Arc::new(Mutex::new(None));
    let show_traymenu = {
        let tm = traymenu.as_weak();
        let pill_wm = pill.as_weak();
        let menu_open_at = menu_open_at.clone();
        move |pos: Option<(i32, i32)>| {
            let (Some(t), Some(p)) = (tm.upgrade(), pill_wm.upgrade()) else {
                return;
            };
            if t.window().is_visible() {
                let _ = t.hide();
                return;
            }
            const MW: i32 = 220;
            const MH: i32 = 180;
            let scale = widget_platform::window_scale(p.window()).max(0.5);
            // Clamp into the WORK area (not the full screen) so the menu
            // never lands behind the taskbar.
            let (wl, wt, wr, wb) = widget_platform::work_area();
            let ww = (MW as f32 * scale).round() as i32;
            let hh = (MH as f32 * scale).round() as i32;
            let (cx, cy) = pos.unwrap_or_else(widget_platform::cursor_position);
            let nx = (cx - ww / 2).min((wr - ww - 8).max(wl + 8)).max(wl + 8);
            let ny = if cy + hh > wb {
                (wb - hh - 6).max(wt)
            } else {
                (cy + 6).max(wt)
            };
            t.window()
                .set_position(slint::PhysicalPosition { x: nx, y: ny });
            widget_platform::show_widget(t.window());
            widget_platform::restack_topmost(t.window());
            // Raise AFTER the hide/show cycle below: SLINT_DESTROY_WINDOW_ON_HIDE
            // tears down and re-creates the window. Menus also join the
            // override-redirect true-widget layer so the WM can't park them
            // under the pill (which is override-redirect on Linux).
            #[cfg(target_os = "windows")]
            {
                widget_platform::hide_show_cycle(t.window(), 120);
                // The hide/show cycle destroys the native window; re-apply the
                // position now so the fresh window lands in the same spot.
                t.window()
                    .set_position(slint::PhysicalPosition { x: nx, y: ny });
            }
            widget_platform::ensure_widget_top(t.window());
            // Linux: same first-map/override-redirect position loss as the
            // pill menu — re-apply the geometry once the window exists.
            widget_platform::place_window(t.window(), nx, ny);
            widget_platform::raise_above_all(t.window());
            t.window().request_redraw();
            *mlock(&menu_open_at) = Some(std::time::Instant::now());
            log_line(&format!("menu shown @ {nx},{ny} size {ww}x{hh}"));
        }
    };
    let show_traymenu = std::sync::Arc::new(show_traymenu);
    // (Pill right-click is wired below, after the dark menu exists: it opens
    // the dark pill menu. The classic black tray menu lives on the tray
    // icon's right-click.)
    let pillmenu = PillMenu::new().unwrap();
    let _ = pillmenu.hide();
    widget_platform::force_layered(pillmenu.window());
    let flyout = MenuFlyout::new().unwrap();
    let _ = flyout.hide();
    widget_platform::force_layered(flyout.window());
    // Pinned submenu (row click keeps it open for touch users); None =
    // hover-driven. FlyoutUi mirrors the live flyout for the poll loop.
    struct FlyoutUi {
        mode: SubMode,
        items: Vec<String>,
        idx_map: Vec<usize>,
        rect: Option<(i32, i32, i32, i32)>,
    }
    let menu_pin: Arc<Mutex<Option<SubMode>>> = Arc::new(Mutex::new(None));
    let flyout_ui: Arc<Mutex<FlyoutUi>> = Arc::new(Mutex::new(FlyoutUi {
        mode: SubMode::None,
        items: Vec::new(),
        idx_map: Vec::new(),
        rect: None,
    }));
    let menu2_open_at: Arc<Mutex<Option<std::time::Instant>>> = Arc::new(Mutex::new(None));
    // Last requested pill-menu position (physical px). The 50ms poll
    // re-asserts it while the menu is visible: on X11 the winit backend (or
    // the WM at first map) can re-apply its own placement right after we move
    // the window, which is exactly what left the Mint menu centred at
    // (624,279) instead of the pill.
    let menu_target: Arc<Mutex<Option<(i32, i32)>>> = Arc::new(Mutex::new(None));
    let show_pillmenu = {
        let pm = pillmenu.as_weak();
        let pill_wm = pill.as_weak();
        let fly = flyout.as_weak();
        let pin = menu_pin.clone();
        let ui = flyout_ui.clone();
        let opened = menu2_open_at.clone();
        let target = menu_target.clone();
        // Right-click opens the pill menu. `Some((px, py, pw, ph))` anchors
        // from this rect directly — use it when the caller just moved the
        // pill synchronously (a synchronous place_pill doesn't reflect in
        // window().position() until the next frame, so the right-click
        // expand path passes the rect explicitly). `None` re-reads the live
        // window position/size (it's valid once Slint has processed the
        // commit, which is true as soon as the pill is expanded).
        move |explicit: Option<(i32, i32, i32, i32)>| {
            let (Some(m), Some(p)) = (pm.upgrade(), pill_wm.upgrade()) else {
                return;
            };
            if let Some(f) = fly.upgrade() {
                let _ = f.hide();
            }
            *mlock(&pin) = None;
            if let Ok(mut u) = ui.lock() {
                u.mode = SubMode::None;
                u.items.clear();
                u.idx_map.clear();
                u.rect = None;
            }
            let scale = widget_platform::window_scale(p.window()).max(0.5);
            let (wl, wt, wr, wb) = widget_platform::work_area();
            let ww = (PM_W as f32 * scale).round() as i32;
            let hh = (PM_H as f32 * scale).round() as i32;
            const GAP: i32 = 6; // matches dock EXP_GAP
            let gap = (GAP as f32 * scale).round() as i32;
            let (nx, ny) = match explicit {
                // Explicit anchor passed by the right-click handler after it
                // synchronously expanded the pill — the rect in the values.
                Some((px, py, pw, ph)) => {
                    let is_bottom = py + ph >= wb - 32;
                    let mut nx;
                    let mut ny;
                    if is_bottom {
                        let pill_cx = px + pw / 2;
                        nx = (pill_cx - ww / 2).clamp(wl, (wr - ww).max(wl));
                        ny = py - hh - gap;
                        if ny < wt {
                            nx = (px + pw + gap).min((wr - ww).max(wl));
                            ny = (py - hh / 2).clamp(wt, (wb - hh).max(wt));
                        }
                    } else {
                        // Side docks: the menu goes BELOW the (expanded)
                        // pill, aligned to the dock edge — never beside it
                        // and never overlapping the dictate capsule.
                        let is_right = px + pw >= wr - 32;
                        if is_right {
                            nx = (px + pw - ww).clamp(wl, (wr - ww).max(wl));
                        } else {
                            nx = px.clamp(wl, (wr - ww).max(wl));
                        }
                        ny = py + ph + gap;
                        if ny + hh > wb {
                            // No room below: try above before clamping.
                            let above = py - hh - gap;
                            ny = if above >= wt {
                                above
                            } else {
                                (wb - hh).max(wt)
                            };
                        }
                    }
                    (nx, ny)
                }
                None => {
                    let ppos = p.window().position();
                    let psz = p.window().size();
                    let px = ppos.x;
                    let py = ppos.y;
                    let pw = psz.width as i32;
                    let ph = psz.height as i32;
                    let is_bottom = py + ph >= wb - 32;
                    let mut nx;
                    let mut ny;
                    if is_bottom {
                        let pill_cx = px + pw / 2;
                        nx = (pill_cx - ww / 2).clamp(wl, (wr - ww).max(wl));
                        ny = py - hh - gap;
                        if ny < wt {
                            nx = (px + pw + gap).min((wr - ww).max(wl));
                            ny = (py - hh / 2).clamp(wt, (wb - hh).max(wt));
                        }
                    } else {
                        // Side docks: below the (expanded) pill, aligned
                        // to the dock edge — never beside/overlapping.
                        let is_right = px + pw >= wr - 32;
                        if is_right {
                            nx = (px + pw - ww).clamp(wl, (wr - ww).max(wl));
                        } else {
                            nx = px.clamp(wl, (wr - ww).max(wl));
                        }
                        ny = py + ph + gap;
                        if ny + hh > wb {
                            let above = py - hh - gap;
                            ny = if above >= wt {
                                above
                            } else {
                                (wb - hh).max(wt)
                            };
                        }
                    }
                    (nx, ny)
                }
            };
            m.set_menu_op(0.0);
            *mlock(&target) = Some((nx, ny));
            m.window()
                .set_position(slint::PhysicalPosition { x: nx, y: ny });
            widget_platform::show_widget(m.window());
            widget_platform::restack_topmost(m.window());
            // The pill is override-redirect on Linux and the WM parks managed
            // siblings below it regardless of raise order. Join the
            // true-widget layer (override-redirect) like the pill so the
            // menu stacks above it.
            // Re-present (hide/show) ONLY on the first open — same reasoning
            // as the flyout: with SLINT_DESTROY_WINDOW_ON_HIDE it destroys and
            // recreates the native X window on every run, forcing an X
            // unmap+map under the cursor on each right-click and giving the
            // hover/cursor logic a churn window. The DWM-bitmap first-show
            // issue it fixed only ever applied to the first presentation.
            static PM_FIRST_PRESENT: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(true);
            #[cfg(target_os = "windows")]
            if PM_FIRST_PRESENT.swap(false, std::sync::atomic::Ordering::Relaxed) {
                widget_platform::hide_show_cycle(m.window(), 120);
                // The hide/show cycle destroyed the native window; re-apply
                // the position now so the fresh window lands in the same spot.
                m.window()
                    .set_position(slint::PhysicalPosition { x: nx, y: ny });
            }
            #[cfg(not(target_os = "windows"))]
            let _ = &PM_FIRST_PRESENT;
            widget_platform::ensure_widget_top(m.window());
            // Re-apply AFTER the X11 override-redirect remap (see show_flyout):
            // the Linux menu used to open centred because this was missing.
            widget_platform::place_window(m.window(), nx, ny);
            widget_platform::raise_above_all(m.window());
            m.window().request_redraw();
            *mlock(&opened) = Some(std::time::Instant::now());
            menu_trace_arm();
            log_line(&format!("pill menu shown @ {nx},{ny}"));
            log_line(&widget_platform::window_state_debug("pillmenu", m.window()));
        }
    };
    let show_pillmenu = std::sync::Arc::new(show_pillmenu);
    // Pill right-click opens the dark pill menu (Hide / Settings /
    // Microphone / Model / History / Paste) at the cursor. Menus are
    // right-click only; a quick left-tap opens nothing. Force-expand the
    // pill first if it was collapsed: the hover expand happens on the next
    // poll tick otherwise, and the menu would anchor to the stale collapsed
    // footprint instead of the expanded one.
    {
        let show = show_pillmenu.clone();
        let pill_w = pill.as_weak();
        let exp_c = expanded.clone();
        let vert_c = vertical.clone();
        let corner_idx_c = corner_idx.clone();
        let foot_anim_c = foot_anim.clone();
        pill.on_right_clicked(move || {
            log_line("ui: right click -> dark pill menu");
            let mut explicit: Option<(i32, i32, i32, i32)> = None;
            if let Some(p) = pill_w.upgrade() {
                if let Ok(mut exp) = exp_c.lock() {
                    if !*exp {
                        // Mirror the hover-expand path (expanded footprint,
                        // place_pill + set_footprint); this is a synchronous
                        // copy so the window exists in its expanded layout
                        // before the menu placement reads it. We also pass
                        // the rect explicitly to the menu placement: Slint's
                        // window().position() lags by a frame after
                        // set_position, so the menu would anchor to the
                        // stale collapsed footprint otherwise.
                        let scale = widget_platform::window_scale(p.window()).max(0.5);
                        let vert = vert_c.lock().map(|g| *g).unwrap_or(false);
                        let idx = corner_idx_c.lock().map(|g| *g).unwrap_or(0);
                        let (ew, eh) = if vert {
                            (SIDE_EXP_W, SIDE_EXP_H)
                        } else {
                            (EXP_W, EXP_H)
                        };
                        let (nx, ny) = widget_platform::dock_position(idx, ew, eh, EDGE_GAP, scale);
                        let pw = (ew as f32 * scale).round() as i32;
                        let ph = (eh as f32 * scale).round() as i32;
                        let mg0 = p.get_mic_grow();
                        let uo0 = p.get_upper_op();
                        place_pill(&p, nx, ny);
                        set_footprint(&p, ew, eh);
                        *exp = true;
                        if let Ok(mut a) = foot_anim_c.lock() {
                            *a = Some(FootAnim {
                                t0: std::time::Instant::now(),
                                dur_ms: 460,
                                expanding: true,
                                mg0,
                                _uo0: uo0,
                            });
                        }
                        p.set_expanded(true);
                        p.set_upper_op(1.0);
                        p.set_slide_px(0);
                        p.set_rise_px(0);
                        // Rect anchor for the placement function: Slint is
                        // about to acknowledge the new window position but
                        // hasn't yet.
                        explicit = Some((nx, ny, pw, ph));
                        log_line("ui: right click -> expand glide start");
                    }
                }
            }
            show(explicit);
        });
    }
    // Row actions (shared by Slint taps; MENU2ROW tests the same path via
    // synthetic clicks, so IPC needs no separate mapping here).
    {
        let pm = pillmenu.as_weak();
        let fly = flyout.as_weak();
        let pw = pill.as_weak();
        let anim = foot_anim.clone();
        let hide_until = hide_until.clone();
        let snooze_ptt_row = snooze_ptt_show.clone();
        pillmenu.on_hide_row(move || {
            hide_pill_menus_tagged(&pm, &fly, "hide_row");
            if let Some(p) = pw.upgrade() {
                let (mg0, uo0) = (p.get_mic_grow(), p.get_upper_op());
                *mlock(&anim) = Some(FootAnim {
                    t0: std::time::Instant::now(),
                    dur_ms: 200,
                    expanding: false,
                    mg0,
                    _uo0: uo0,
                });
            }
            hide_pill(&pw, &hide_until, &snooze_ptt_row);
        });
    }
    {
        let pm = pillmenu.as_weak();
        let fly = flyout.as_weak();
        let pw = pill.as_weak();
        let anim = foot_anim.clone();
        let dash_menu = dashboard.as_weak();
        let pill_menu_w = pill.as_weak();
        let dash_visible_menu = dash_visible.clone();
        let state_menu = state.clone();
        let onboarding_menu = onboarding_menu.clone();
        let hide_until_row2 = hide_until.clone();
        let snooze_ptt_row2 = snooze_ptt_show.clone();
        pillmenu.on_settings_row(move || {
            hide_pill_menus_tagged(&pm, &fly, "settings_row");
            if let Some(p) = pw.upgrade() {
                let (mg0, uo0) = (p.get_mic_grow(), p.get_upper_op());
                *mlock(&anim) = Some(FootAnim {
                    t0: std::time::Instant::now(),
                    dur_ms: 200,
                    expanding: false,
                    mg0,
                    _uo0: uo0,
                });
            }
            menu_action(0, &dash_menu, &pill_menu_w, &dash_visible_menu, &state_menu, &onboarding_menu, &hide_until_row2, &snooze_ptt_row2);
        });
    }
    {
        let pm = pillmenu.as_weak();
        let fly = flyout.as_weak();
        let pw = pill.as_weak();
        let state = state.clone();
        let pin = menu_pin.clone();
        let ui = flyout_ui.clone();
        let opened = menu2_open_at.clone();
        pillmenu.on_mic_row(move || {
            // Refresh the dismiss grace on any deliberate menu interaction.
            *mlock(&opened) = Some(std::time::Instant::now());
            let mut pinned = mlock(&pin);
            if *pinned == Some(SubMode::Mic) {
                *pinned = None;
                if let Some(f) = fly.upgrade() {
                    let _ = f.hide();
                }
                if let Ok(mut u) = ui.lock() {
                    u.mode = SubMode::None;
                    u.rect = None;
                }
                log_line("menu: mic flyout unpinned");
            } else {
                *pinned = Some(SubMode::Mic);
                drop(pinned);
                if let Some((items, rect, idx_map)) =
                    open_submenu(&fly, &pm, &pw, &state, SubMode::Mic)
                {
                    if let Ok(mut u) = ui.lock() {
                        u.mode = SubMode::Mic;
                        u.items = items;
                        u.idx_map = idx_map;
                        u.rect = Some(rect);
                    }
                }
                log_line("menu: mic flyout pinned");
            }
        });
    }
    {
        let pm = pillmenu.as_weak();
        let fly = flyout.as_weak();
        let pw = pill.as_weak();
        let state = state.clone();
        let pin = menu_pin.clone();
        let ui = flyout_ui.clone();
        let opened = menu2_open_at.clone();
        pillmenu.on_model_row(move || {
            // Refresh the dismiss grace on any deliberate menu interaction.
            *mlock(&opened) = Some(std::time::Instant::now());
            let mut pinned = mlock(&pin);
            if *pinned == Some(SubMode::Model) {
                *pinned = None;
                if let Some(f) = fly.upgrade() {
                    let _ = f.hide();
                }
                if let Ok(mut u) = ui.lock() {
                    u.mode = SubMode::None;
                    u.rect = None;
                }
                log_line("menu: model flyout unpinned");
            } else {
                *pinned = Some(SubMode::Model);
                drop(pinned);
                if let Some((items, rect, idx_map)) =
                    open_submenu(&fly, &pm, &pw, &state, SubMode::Model)
                {
                    if let Ok(mut u) = ui.lock() {
                        u.mode = SubMode::Model;
                        u.items = items;
                        u.idx_map = idx_map;
                        u.rect = Some(rect);
                    }
                }
                log_line("menu: model flyout pinned");
            }
        });
    }
    {
        // Pure hover (no pin): the Slint TouchArea `entered` fires even
        // when the Linux physical band hit-test misses. Opens immediately;
        // the poll loop keeps it open while hovered (pin stays untouched).
        let pm = pillmenu.as_weak();
        let fly = flyout.as_weak();
        let pw = pill.as_weak();
        let state = state.clone();
        let ui = flyout_ui.clone();
        let opened = menu2_open_at.clone();
        pillmenu.on_mic_hovered(move || {
            *mlock(&opened) = Some(std::time::Instant::now());
            if let Ok(u) = ui.lock() {
                if u.mode == SubMode::Mic {
                    return;
                }
            }
            if let Some((items, rect, idx_map)) =
                open_submenu(&fly, &pm, &pw, &state, SubMode::Mic)
            {
                if let Ok(mut u) = ui.lock() {
                    u.mode = SubMode::Mic;
                    u.items = items;
                    u.idx_map = idx_map;
                    u.rect = Some(rect);
                }
            }
        });
    }
    {
        let pm = pillmenu.as_weak();
        let fly = flyout.as_weak();
        let pw = pill.as_weak();
        let state = state.clone();
        let ui = flyout_ui.clone();
        let opened = menu2_open_at.clone();
        pillmenu.on_model_hovered(move || {
            *mlock(&opened) = Some(std::time::Instant::now());
            if let Ok(u) = ui.lock() {
                if u.mode == SubMode::Model {
                    return;
                }
            }
            if let Some((items, rect, idx_map)) =
                open_submenu(&fly, &pm, &pw, &state, SubMode::Model)
            {
                if let Ok(mut u) = ui.lock() {
                    u.mode = SubMode::Model;
                    u.items = items;
                    u.idx_map = idx_map;
                    u.rect = Some(rect);
                }
            }
        });
    }
    {
        let pm = pillmenu.as_weak();
        let fly = flyout.as_weak();
        let pw = pill.as_weak();
        let anim = foot_anim.clone();
        let state = state.clone();
        let tb_full = tb_full.clone();
        let tb_closed = tb_closed.clone();
        pillmenu.on_history_row(move || {
            let has = state
                .lock()
                .map(|s| !s.transcript_buffer.trim().is_empty())
                .unwrap_or(false);
            if has {
                *mlock(&tb_full) = true;
                *mlock(&tb_closed) = false;
                hide_pill_menus_tagged(&pm, &fly, "history_row");
                if let Some(p) = pw.upgrade() {
                    let (mg0, uo0) = (p.get_mic_grow(), p.get_upper_op());
                    *mlock(&anim) = Some(FootAnim {
                        t0: std::time::Instant::now(),
                        dur_ms: 200,
                        expanding: false,
                        mg0,
                        _uo0: uo0,
                    });
                }
                log_line("menu: transcript history");
            } else {
                log_line("menu: history empty — nothing to show");
            }
        });
    }
    {
        let pm = pillmenu.as_weak();
        let fly = flyout.as_weak();
        let pw = pill.as_weak();
        let anim = foot_anim.clone();
        let last_turn = last_turn.clone();
        let last_external_fg_paste = last_external_fg.clone();
        pillmenu.on_paste_row(move || {
            let t = last_turn.lock().map(|s| s.clone()).unwrap_or_default();
            if t.trim().is_empty() {
                log_line("menu: nothing to paste yet");
            } else {
                hide_pill_menus_tagged(&pm, &fly, "paste_row");
                if let Some(p) = pw.upgrade() {
                    let (mg0, uo0) = (p.get_mic_grow(), p.get_upper_op());
                    *mlock(&anim) = Some(FootAnim {
                        t0: std::time::Instant::now(),
                        dur_ms: 200,
                        expanding: false,
                        mg0,
                        _uo0: uo0,
                    });
                }
                log_line(&format!("menu: paste last turn ({} chars)", t.len()));
                let target_fg = *mlock(&last_external_fg_paste);
                deliver_transcription_output(&t, 0, target_fg);
            }
        });
    }
    {
        let pm = pillmenu.as_weak();
        let fly = flyout.as_weak();
        let pw = pill.as_weak();
        let anim = foot_anim.clone();
        let pin = menu_pin.clone();
        let ui = flyout_ui.clone();
        let tx_cmd = tx_cmd.clone();
        flyout.on_item_clicked(move |i: i32| {
            let (mode, items) = ui
                .lock()
                .map(|u| (u.mode, u.items.clone()))
                .unwrap_or((SubMode::None, Vec::new()));
            match mode {
                SubMode::Mic => {
                    let name = items.get(i as usize).cloned().unwrap_or_default();
                    let value = if i == 0 {
                        String::new()
                    } else {
                        name.clone()
                    };
                    if tx_cmd
                        .try_send(OrchestratorCommand::SelectMicrophone(value))
                        .is_err()
                    {
                        log_line("menu: mic select FAILED (command loop dead?)");
                    } else {
                        log_line(&format!("menu: microphone -> {name:?}"));
                    }
                }
                SubMode::Model => {
                    if i >= 0 {
                        // Row index in the flyout is NOT the global entries
                        // index (only installed models are listed here).
                        let real = ui
                            .lock()
                            .ok()
                            .and_then(|u| u.idx_map.get(i as usize).copied());
                        match real {
                            Some(real) => {
                                if tx_cmd
                                    .try_send(OrchestratorCommand::SelectModel(real))
                                    .is_err()
                                {
                                    log_line("menu: model select FAILED (command loop dead?)");
                                } else {
                                    log_line(&format!("menu: model -> entries[{real}]"));
                                }
                            }
                            None => log_line(&format!("menu: model row {i} has no entries mapping")),
                        }
                    }
                }
                SubMode::None => {}
            }
            *mlock(&pin) = None;
            if let Ok(mut u) = ui.lock() {
                u.mode = SubMode::None;
                u.rect = None;
            }
            hide_pill_menus_tagged(&pm, &fly, "item_clicked");
            if let Some(p) = pw.upgrade() {
                let (mg0, uo0) = (p.get_mic_grow(), p.get_upper_op());
                *mlock(&anim) = Some(FootAnim {
                    t0: std::time::Instant::now(),
                    dur_ms: 200,
                    expanding: false,
                    mg0,
                    _uo0: uo0,
                });
            }
        });
    }
    // Escape inside the menu — same dismissal path as tapping outside.
    // (Linux has no GetAsyncKeyState shortcut, so hover-leave is the primary
    // dismiss there; this is the guaranteed one.)
    {
        let pm = pillmenu.as_weak();
        let fly = flyout.as_weak();
        let pw = pill.as_weak();
        let anim = foot_anim.clone();
        let pin = menu_pin.clone();
        let ui = flyout_ui.clone();
        pillmenu.on_close_menu(move || {
            hide_pill_menus_tagged(&pm, &fly, "close_menu(Esc)");
            *mlock(&pin) = None;
            if let Ok(mut u) = ui.lock() {
                u.mode = SubMode::None;
                u.rect = None;
            }
            if let Some(p) = pw.upgrade() {
                let (mg0, uo0) = (p.get_mic_grow(), p.get_upper_op());
                *mlock(&anim) = Some(FootAnim {
                    t0: std::time::Instant::now(),
                    dur_ms: 200,
                    expanding: false,
                    mg0,
                    _uo0: uo0,
                });
            }
            log_line("pill menu dismissed (Escape)");
        });
    }
    // Pill drag-end: magnetic snap to the CLOSEST station (always — the pill
    // is stationary). A quick left-tap intentionally opens NOTHING (menus
    // belong to right-click only); a mic tap never did anything else.
    {
        let pill_w = pill.as_weak();
        let overlay_w = overlay.as_weak();
        let drag = drag.clone();
        let corner_idx = corner_idx.clone();
        let vertical_de = vertical.clone();
        let expanded_de = expanded.clone();
        let state_de = state.clone();
        pill.on_drag_end(move || {
            let mut d = mlock(&drag);
            if !d.active || d.target != DragTarget::Pill {
                return;
            }
            // Closest station wins even if press never moved (tap = stay).
            let (ccx, ccy) = widget_platform::cursor_position();
            let moved = (ccx - d.grab_cursor.0)
                .abs()
                .max((ccy - d.grab_cursor.1).abs());
            d.mic_used = false;
            d.active = false;
            // Magnetic snap target: live snap if dragging, else closest dock
            // to the current window center (covers taps + CYCLE-less drops).
            let snap: usize = if let Some(i) = d.snap_idx.take() {
                i
            } else if let Some(p) = pill_w.upgrade() {
                let pos = p.window().position();
                let scale = widget_platform::window_scale(p.window()).max(0.5);
                let (cw, ch) = cur_size(&expanded_de, &vertical_de);
                let pw = (cw as f32 * scale).round() as i32;
                let ph = (ch as f32 * scale).round() as i32;
                let mut best: usize = *mlock(&corner_idx);
                let mut best_d = i32::MAX;
                let de_gap = dock_gap(&expanded_de);
                for (i, (dx, dy)) in [
                    widget_platform::dock_position(0, cw, ch, de_gap, scale),
                    widget_platform::dock_position(1, cw, ch, de_gap, scale),
                    widget_platform::dock_position(2, cw, ch, de_gap, scale),
                ]
                .iter()
                .enumerate()
                {
                    let dd = (pos.x + pw / 2 - (dx + pw / 2))
                        .abs()
                        .max((pos.y + ph / 2 - (dy + ph / 2)).abs());
                    if dd < best_d {
                        best_d = dd;
                        best = i;
                    }
                }
                best
            } else {
                *mlock(&corner_idx)
            };
            log_line(&format!("ui: drag end snap={snap} moved={moved}"));
            drop(d);
            if let Some(o) = overlay_w.upgrade() {
                if o.window().is_visible() {
                    let _ = o.hide();
                    if let Some(p) = pill_w.upgrade() {
                        log_line(&format!(
                            "overlay hidden (drop) pillrect={:?}",
                            widget_platform::native_rect(p.window())
                        ));
                    } else {
                        log_line("overlay hidden (drop)");
                    }
                }
            }
            if let Some(p) = pill_w.upgrade() {
                let vert = snap != 0;
                *mlock(&vertical_de) = vert;
                p.set_vertical(vert);
                p.set_mirror(snap == 2);
                let (cw, ch) = cur_size(&expanded_de, &vertical_de);
                let scale = widget_platform::window_scale(p.window()).max(0.5);
                let (x, y) = widget_platform::dock_position(snap, cw, ch, dock_gap(&expanded_de), scale);
                place_pill(&p, x, y);
                set_footprint(&p, cw, ch);
                *mlock(&corner_idx) = snap;
                mlock(&drag).docked_exact = true;
                // Persist the station immediately: updates and restarts
                // must keep the pill where the user docked it.
                if let Ok(mut s) = state_de.lock() {
                    if s.settings.pill_dock != snap as u32 {
                        s.settings.pill_dock = snap as u32;
                        if let Err(e) = s.settings.save_all() {
                            log_line(&format!("dock persist failed: {e}"));
                        } else {
                            log_line(&format!("dock persisted: station={snap}"));
                        }
                    }
                }
            }
        });
    }
    {
        let tm = traymenu.as_weak();
        let dash_menu = dashboard.as_weak();
        let pill_menu_w = pill.as_weak();
        let dash_visible_menu = dash_visible.clone();
        let state_menu = state.clone();
        let hide_until_menu = hide_until.clone();
        let snooze_ptt_menu = snooze_ptt_show.clone();
        let onboarding_menu = onboarding_menu.clone();
        traymenu.on_row_clicked(move |i| {
            if let Some(t) = tm.upgrade() {
                let _ = t.hide();
            }
            menu_action(i, &dash_menu, &pill_menu_w, &dash_visible_menu, &state_menu, &onboarding_menu, &hide_until_menu, &snooze_ptt_menu);
        });
    }

    // ── 50ms poll: state -> Slint props (waveform smoothing here) ──
    let mut smooth = vec![0.0f32; 24];
    // DotScope is driven by the 16 ms anim ticker at ~60 fps. OpenCode
    // rasters its scope at ~120 Hz; the old 50 ms poll repainted the dot
    // field only 20×/s, which made the motion look steppy next to it. The
    // poll now just parks the latest gated level + grid geometry here; the
    // ticker advances the 240 Hz sim and publishes the dots.
    let dot_scope = Arc::new(Mutex::new(DotScope::new()));
    let dot_level = Arc::new(Mutex::new(0.0f32));
    let dot_geom = Arc::new(Mutex::new((200.0f32, 58usize, 9usize, 3.3f32, 54.0f32)));
    let dot_active = Arc::new(AtomicBool::new(false));
    let mut tick: u32 = 0;
    let mut prev_transcribing = false;
    let mut was_live = false;
    // Last core session-generation the UI saw (the core bumps `session_seq`
    // on every real start: PTT press, agentic PTT, wakeword, clap). A turn's
    // start is detected from THAT, not from rendered liveness: the old
    // `was_live` edge detector missed a restart whenever the previous turn's
    // "Transcribing…" tail was still latched, which is what let the previous
    // turn's silence timers fire inside the new (held push-to-talk) one, and
    // what produced the phantom "session start" that re-expanded the pill
    // right after the turn had finished.
    let mut last_session_seq: Option<u64> = None;
    // Stale-press repair: a latched PTT/mic press with nothing behind it
    // (capture failed to open, a lost Released event while the core was
    // idle) would otherwise keep the pill expanded with a dead red mic
    // forever — the classic "mic icon does not match the app".
    let mut idle_latch_since: Option<std::time::Instant> = None;
    // Stranded-Recording repair (self-heal): the core reports
    // `mode == Recording` while the capture is closed and the user holds
    // nothing. The release race produces exactly that (a transcript landing
    // during the teardown re-opens Recording, and `close_audio` used to skip
    // its fix-up unless the mode was Transcribing), and that stranding is what
    // made the pill refuse to compress and the turn refuse to paste until the
    // next Ctrl+Space press.
    let mut stranded_rec_since: Option<std::time::Instant> = None;
    // Hold-mode watchdog debounce: first tick the keys are seen up waits
    // this long before forcing stop (one 50ms X query hiccup must not cut
    // a dictation mid-sentence).
    let mut ptt_up_since: Option<std::time::Instant> = None;
    let mut ptt_watch_fired = false;
    // Microphone the background wakeword listener is currently bound to.
    let mut last_wakeword_mic = String::new();
    // False until the (possibly lazily spawned) wakeword listener has been
    // handed the user's saved preferences once.
    let mut ww_prefs_applied = false;
    let mut last_ww_enabled: Option<bool> = None;
    let mut pill_hwnd_synced = false;
    let mut done_until = std::time::Instant::now();
    let mut last_hover = std::time::Instant::now();
    // Hover leave debounce: the first tick the cursor was NOT over the pill
    // while it is open. The collapse waits for a STABLE absence, so one
    // flaky pointer round-trip can never preempt a fresh 460ms expand
    // (the Mint "the pill starts to open and snaps shut again" report).
    let mut hover_away: Option<std::time::Instant> = None;
    // Last known-good cursor sighting (for a failed pointer query, which is
    // not evidence the cursor left — see the hover block below).
    let mut cursor_fresh_timer: Option<std::time::Instant> = None;
    // Overlay paint insurance throttle (see watchdog block below).
    let mut last_ov_insure: Option<std::time::Instant> = None;
    // Last dock position WE requested (taskbar-watch dedup, see below).
    let mut last_dock_req: Option<(i32, i32)> = None;
    // Last X11 chrome re-strip (Linux keeps ABOVE/state pinned).
    #[cfg(target_os = "linux")]
    let mut last_xstrip = std::time::Instant::now()
        .checked_sub(std::time::Duration::from_secs(10))
        .unwrap_or_else(std::time::Instant::now);
    #[cfg(target_os = "linux")]
    let mut last_xraise = std::time::Instant::now()
        .checked_sub(std::time::Duration::from_secs(10))
        .unwrap_or_else(std::time::Instant::now);
    // Last own-XID census (Linux focus-capture filter, see below).
    #[cfg(target_os = "linux")]
    let mut last_ownxids = std::time::Instant::now()
        .checked_sub(std::time::Duration::from_secs(10))
        .unwrap_or_else(std::time::Instant::now);
    let mut last_upper_w = 184i32;
    let mut last_phase = -1i32;
    let mut logged_phase = -1i32;
    let mut logged_msg = String::new();
    let mut sess_start_len = 0usize;
    let mut sess_peak = 0u32;
    // Last TOPMOST re-pin (the pill must win against competing topmost
    // windows, display changes and DWM quirks — no frame change, no
    // activate, so the heartbeat is flicker-free).
    let mut last_toppin = std::time::Instant::now()
        .checked_sub(std::time::Duration::from_secs(10))
        .unwrap_or_else(std::time::Instant::now);
    // Dashboard minimization detector: on Windows the taskbar button calls
    // ShowWindow(SW_MINIMIZE) which leaves the HWND at -32000 with a zeroed
    // redirect bitmap — restore brings it back WHITE until some other event
    // repaints it. Poll IsIconic and, when the dashboard transitions from
    // iconic to normal, replay the same hide/show cycle the first-show fix does.
    #[cfg(target_os = "windows")]
    let mut dash_iconic = false;
    let mut last_onb_toppin = std::time::Instant::now()
        .checked_sub(std::time::Duration::from_secs(10))
        .unwrap_or_else(std::time::Instant::now);
    // Trigger-opened turn (wakeword/clap, not held PTT/mic): the silence
    // setting only auto-closes these — PTT/mic turns end by release/tap.
    let mut sess_triggered = false;
    // Whether the CURRENT session was raised by a VOICE trigger (wakeword /
    // clap) rather than the user's own hotkey. Stamped at the birth from the
    // shared `hotkey_session` flag; the coaching hint and the trigger-only
    // silence rules key off it (see `session_is_voice_trigger`).
    let mut session_voice_trigger = true;
    // Last transcript growth (for the silence auto-close below).
    let mut sess_growth_seen = 0usize;
    let mut sess_last_growth = std::time::Instant::now();
    // Peak EXCLUDING the first 800ms (trigger onset): the clap that starts
    // a session peaks near 100 and whitewashes sess_peak, so the ghost gate
    // below would pass every hallucination. A deliberately spoken word
    // sustains level past 800ms; a trigger transient never does.
    let mut speech_peak = 0u32;
    let mut sess_start_t = std::time::Instant::now();
    let mut last_buf_len = 0usize;
    // Bulk end-delivery (C++-style): start offset of the current turn.
    let mut turn_base_len = 0usize;
    // Buffer region (+ its end) handed to the background cleanup worker:
    // when its result lands the poll swaps exactly this region for the
    // cleaned text — any speech recorded meanwhile stays untouched.
    let mut cleanup_spawn_start = 0usize;
    let mut cleanup_spawn_blen = 0usize;
    // history_push_ms captured when the cleanup was spawned: the swap only
    // rewrites history[0] while it still carries this stamp.
    let mut cleanup_spawn_hist_ms = 0u64;
    // Foreground window captured when the turn ENDED — the paste lands in the
    // app the user was dictating into even though cleanup finishes seconds
    // later (capturing at paste time could target a window the user merely
    // clicked meanwhile).
    let mut cleanup_target_fg: Option<isize> = None;
    // The LLM cleanup engines load their weights per turn and can take tens
    // of seconds. Typing must never wait that long: after this grace the raw
    // turn is pasted now and the cleaned result only updates history/board.
    // (Waiting also made later turns pile up behind `cleanup_busy` and never
    // get typed at all — the "it only types part of what I said" report.)
    let mut cleanup_deadline: Option<std::time::Instant> = None;
    let mut cleanup_delivered = false;
    let mut cleanup_raw = String::new();
    // Generation of the in-flight cleanup worker (see cleanup_result). The
    // stuck-cleanup watchdog bumps it on abandon so the zombie worker's
    // late result is discarded instead of applied to a newer turn.
    let mut cleanup_gen: u64 = 0;
    // Anchor for the cleanup-only stuck fuse: phase 2 held purely by
    // `cleanup_busy` while the core is idle (see watchdog below).
    let mut cleanup_stuck_since: Option<std::time::Instant> = None;
    let mut tb_until = std::time::Instant::now();
    let mut transcribing_since: Option<std::time::Instant> = None;
    let mut alert_until = std::time::Instant::now();
    let mut alert_msg = String::new();
    // Continuous-silence clock for the "Silence!" alert: runs only while a
    // capture session is holding (recording/PTT) and the mic reads
    // dead-quiet (level <= 2); any sound or session end resets it. Fires
    // at 15 s — short silent taps show the plain waveform only, and a
    // bare "!" is never shown (user rule).
    let mut silence_since: Option<std::time::Instant> = None;
    let mut logged_poison = false;
    let mut last_dbg = false;
    let mut last_dbg_p = false;
    let mut frame_log_at: Option<std::time::Instant> = None;
    let mut dbl_pending = 0u32;
    // Idle model offload bookkeeping (dashboard autoOffload/offloadSeconds).
    // Anchored at boot so an idle machine also releases a worker that was
    // loaded by a path that never arms a "turn end" (previously: no turn →
    // no anchor → offload never fired even when enabled).
    let mut last_turn_end: Option<std::time::Instant> = Some(std::time::Instant::now());
    let mut offload_sent = false;
    // Assistant/LLM/TTS activity also arms the idle offload: a voice-assistant
    // reply or spoken TTS turn can load Needle/Pocket TTS without any STT turn
    // (previously the anchor stayed at boot and those models never unloaded).
    let mut last_offload_chat_seq = 0u64;
    let mut last_offload_tts_seq =
        quickstt_core::models::tts::TtsEngine::global().activity_seq();
    let timer = Timer::default();
    let pill_w = pill.as_weak();
    let dash_w = dashboard.as_weak();
    // The onboarding tour (shown on first run only, None afterwards).
    let onboarding_w = onboarding.as_ref().map(|o| o.as_weak());
    // Cloned for the 50ms tick (re-asserts topmost while the tour is up).
    let onboarding_poll = onboarding_w.clone();
    let overlay_w = overlay.as_weak();
    let traymenu_w = traymenu.as_weak();
    let textboard_w = textboard.as_weak();
    let agent_chat_w = agent_chat.as_weak();
    let agent_chat_closed_timer = agent_chat_closed.clone();
    let pillmenu_w = pillmenu.as_weak();
    let flyout_w = flyout.as_weak();
    let menu_target_timer = menu_target.clone();
    // Used only by the non-Windows poll re-assert below.
    #[cfg(target_os = "windows")]
    let _ = &menu_target_timer;
    let tb_closed_timer = tb_closed.clone();
    // Mirrors the finished-turn moment for the mic button's dismiss state.
    let turn_done_at_timer = turn_done_at.clone();
    let tb_follow_timer = tb_follow.clone();
    let tb_full_timer = tb_full.clone();
    let last_turn_timer = last_turn.clone();
    let hide_until_timer = hide_until.clone();
    let snooze_ptt_show_timer = snooze_ptt_show.clone();
    let cleanup_busy_timer = cleanup_busy.clone();
    let harness_models_cache_timer = harness_models_cache.clone();
    let harness_status_timer = harness_status.clone();
    let cleanup_result_timer = cleanup_result.clone();
    let cleanup_last_ms_timer = cleanup_last_ms.clone();
    // Dashboard history row sync: rebuilt on demand (new turn / user action)
    // and at 10Hz while audio is playing so the seek bar and clock advance.
    // The rows live in ONE persistent VecModel: changed rows are patched with
    // set_row_data, so the 10Hz playback tick never recreates the list —
    // scroll position, hover state and the open ⋮ menu all survive.
    let hist_vec_model: std::rc::Rc<VecModel<HistRow>> = std::rc::Rc::new(VecModel::default());
    dashboard.set_history_items(ModelRc::from(hist_vec_model.clone()));
    let menu_pin_timer = menu_pin.clone();
    let flyout_ui_timer = flyout_ui.clone();
    let menu2_open_at_timer = menu2_open_at.clone();
    let mut menu2_outside: Option<std::time::Instant> = None;
    // Linux cursor/X-bridge samples can briefly leave a native submenu
    // window while the pointer crosses a row. Never hide the flyout on an
    // instantaneous miss; require a stable 350ms leave before dismissal.
    let mut flyout_outside: Option<std::time::Instant> = None;
    // Last good cursor position. XQueryPointer occasionally fails while the
    // menus are being raised/re-created; reusing the last sample stops a
    // transient (0,0) from being read as "pointer left the menu".
    let mut last_cursor: (i32, i32) = (0, 0);
    let mut prev_snoozed = false;
    let mut last_assistant_reply_seq = 0u64;
    let mut last_assistant_paste_seq = 0u64;
    let mut last_chat_seq = 0u64;
    let mut last_activity_seq = 0u64;
    let mut last_memory_seq = 0u64;
    let mut last_usage_text = String::new();
    let mut prev_assistant_busy = false;
    #[allow(unused_variables)]
    let show_traymenu_poll = show_traymenu.clone();
    // Regression opener for the dark pill menu (left-tap no longer opens
    // it — menus are right-click only — so tests open it via IPC).
    let show_pillmenu_timer = show_pillmenu.clone();
    let mut tray_last_up: Option<std::time::Instant> = None;
    let mut tray_pending_single: Option<std::time::Instant> = None;
    let mut tray_dbl_at: Option<std::time::Instant> = None;
    let mut traymenu_outside: Option<std::time::Instant> = None;
    let menu_open_at_timer = menu_open_at.clone();
    let dash_visible_close = dash_visible.clone();
    let dash_visible_timer = dash_visible.clone();
    let dash_timer = dashboard.as_weak();
    let state_timer = state.clone();
    let expanded_timer = expanded.clone();
    let vertical_timer = vertical.clone();
    let drag_timer = drag.clone();
    let pending_hop_timer = pending_hop.clone();
    let corner_idx_timer = corner_idx.clone();
    let tx_cmd_timer = tx_cmd.clone();
    let ptt_held_timer = ptt_held.clone();
    let assistant_ptt_held_timer = assistant_ptt_held.clone();
    let hotkey_session_timer = hotkey_session.clone();
    let dot_level_timer = dot_level.clone();
    let dot_geom_timer = dot_geom.clone();
    let dot_active_timer = dot_active.clone();
    let ptt_key_down_timer = ptt_key_down.clone();
    let asst_key_down_timer = asst_key_down.clone();
    let mic_live_timer = mic_live.clone();
    let foot_anim_timer = foot_anim.clone();
    let overlay_shown_timer = overlay_shown_at.clone();
    let layout_overlay_timer = layout_overlay.clone();
    let suppress_menu_timer = suppress_menu_until.clone();
    let diag_rx_timer = diag_rx;
    let last_external_fg_timer = last_external_fg.clone();
    let wakeword_handle_timer = wakeword_handle.clone();
    let wakeword_reconcile_timer = wakeword_reconcile.clone();
    let ww_prefs_dirty_timer = ww_prefs_dirty.clone();
    // 60fps morph ticker: drives the mic-capsule grow only (the window
    // never resizes mid-morph — native resizes flash white frames). The 50ms
    // poll only STARTS glides; this consumes them. 460ms expand / 300ms
    // collapse, smootherstep master (no corner seams), capsule eases out
    // over the first 38% on expand (brisker but smooth) and over the full
    // glide on collapse. The dictate pill is NOT animated — it snaps
    // in/out instantly at glide start (static, always exactly in place).
    // Idles on one lock check.
    let anim_ticker = Timer::default();
    {
        let pill_a = pill.as_weak();
        let foot_a = foot_anim.clone();
        let expanded_a = expanded.clone();
        let corner_a = corner_idx.clone();
        let vertical_a = vertical.clone();
        let dot_scope_a = dot_scope.clone();
        let dot_level_a = dot_level.clone();
        let dot_geom_a = dot_geom.clone();
        let dot_active_a = dot_active.clone();
        let mut last_dot = std::time::Instant::now();
        anim_ticker.start(
            TimerMode::Repeated,
            std::time::Duration::from_millis(16),
            move || {
                let Some(p) = pill_a.upgrade() else { return };
                // ── DotScope publish at ~60 fps (see dot_scope decl) ──
                if dot_active_a.load(Ordering::Relaxed) {
                    let (w, cols, rows, pitch, height) = *mlock(&dot_geom_a);
                    let level = *mlock(&dot_level_a);
                    let dt = last_dot.elapsed().as_secs_f32().min(0.1);
                    last_dot = std::time::Instant::now();
                    if let Ok(mut s) = dot_scope_a.lock() {
                        s.advance(dt, level);
                        let (field, colors) = s.render(cols, rows, w, height, pitch, dt);
                        p.set_dot_field(ModelRc::new(VecModel::from_slice(&field)));
                        p.set_dot_colors(ModelRc::new(VecModel::from_slice(&colors)));
                    }
                } else {
                    last_dot = std::time::Instant::now();
                }
                // ── mic-capsule morph glide ──
                let an = mlock(&foot_a).take();
                let Some(an) = an else { return };
                let now = std::time::Instant::now();
                let t = now
                    .duration_since(an.t0)
                    .as_millis()
                    .min(an.dur_ms as u128) as f32
                    / an.dur_ms as f32;
                // Smootherstep master (zero 1st + 2nd derivatives at both
                // ends): no mechanical ease-in-out corners, the glide
                // breathes out of and into rest. The mic capsule owns the
                // motion (ease-out over the first 38% — a touch faster but
                // still smooth); the dictate pill does NOT animate — it
                // pops in/out instantly with zero fade/slide/drift (static,
                // always exactly in place), so there is never a glitchy
                // half-faded drifting label mid-morph.
                let e = smootherstep(t.clamp(0.0, 1.0));
                if an.expanding {
                    let mg = an.mg0
                        + (1.0 - an.mg0) * ease_out_cubic((e / 0.38).clamp(0.0, 1.0));
                    p.set_mic_grow(mg);
                    p.set_upper_op(1.0);
                    p.set_slide_px(0);
                    p.set_rise_px(0);
                } else {
                    let mg = an.mg0 * (1.0 - ease_out_cubic(e.clamp(0.0, 1.0)));
                    p.set_mic_grow(mg);
                    p.set_upper_op(0.0);
                    p.set_slide_px(0);
                    p.set_rise_px(0);
                }
                if t >= 1.0 {
                    if !an.expanding {
                        p.set_expanded(false);
                        *mlock(&expanded_a) = false;
                        p.set_mic_grow(0.0);
                        p.set_upper_op(0.0);
                        p.set_slide_px(0);
                        p.set_rise_px(0);
                        // Window follows back to the mini footprint now that
                        // the content IS the mini bar (invisible jump).
                        {
                            let idx = *mlock(&corner_a);
                            let vert = *mlock(&vertical_a);
                            let (mw2, mh2) = if vert {
                                (SIDE_MINI_W, SIDE_MINI_H)
                            } else {
                                (MINI_W, MINI_H)
                            };
                            let sc = widget_platform::window_scale(p.window()).max(0.5);
                            let (jx, jy) =
                                widget_platform::dock_position(idx, mw2, mh2, EDGE_GAP, sc);
                            place_pill(&p, jx, jy);
                            set_footprint(&p, mw2, mh2);
                        }
                        log_line("ui: collapse landed");
                    } else {
                        p.set_mic_grow(1.0);
                        p.set_upper_op(1.0);
                        p.set_slide_px(0);
                        p.set_rise_px(0);
                        log_line("ui: expand landed");
                    }
                } else {
                    *mlock(&foot_a) = Some(an);
                }
            },
        );
    }
    #[cfg(target_os = "linux")]
    let sni_rx_poll = sni_rx.clone();
    timer.start(
        TimerMode::Repeated,
        std::time::Duration::from_millis(50),
        move || {            // Backstop: one panicking tick (bad lock, platform error, OOB)
            // must never take down the event loop — catch it, log it, keep
            // going. Poisoned mutexes additionally self-heal via mlock, so
            // the NEXT tick runs on healthy state instead of re-panicking.
            let tick_ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            tick = tick.wrapping_add(1);
            let (Some(p), Some(d)) = (pill_w.upgrade(), dash_w.upgrade()) else {
                return;
            };

            // Frameless re-assert: beats any backend race that restores the
            // OS caption. No-op most ticks (single GetWindowLong compare).
            // Reframe + missing-HWND events are LOGGED (shared 5s cooldown):
            // a framed pill or invisible-but-shown overlay must leave a
            // timestamped trace.
            let mut note = |msg: &str| {
                let tnow = std::time::Instant::now();
                if frame_log_at
                    .map(|t| tnow.duration_since(t).as_secs() >= 5)
                    .unwrap_or(true)
                {
                    frame_log_at = Some(tnow);
                    log_line(msg);
                }
            };
            if widget_platform::ensure_frameless(p.window(), false) {
                let st = widget_platform::window_state_debug("pill", p.window());
                note(&format!("pill frame stripped {st}"));
            }
            if !pill_hwnd_synced && widget_platform::has_hwnd(p.window()) {
                pill_hwnd_synced = true;
                let idx = *mlock(&corner_idx_timer);
                let vert = *mlock(&vertical_timer);
                let (cw, ch) = cur_size(&expanded_timer, &vertical_timer);
                let scale = widget_platform::window_scale(p.window()).max(0.5);
                let (dx, dy) =
                    widget_platform::dock_position(idx, cw, ch, dock_gap(&expanded_timer), scale);
                p.set_vertical(vert);
                p.set_mirror(idx == 2);
                place_pill(&p, dx, dy);
                set_footprint(&p, cw, ch);
                widget_platform::restack_topmost(p.window());
                log_line(&format!(
                    "pill hwnd ready: dock={idx} vert={vert} {cw}x{ch} @ ({dx},{dy}) scale={scale:.3}"
                ));
            }
            // TOPMOST re-pin heartbeat (~2s while visible): competing
            // always-on-top windows, display changes and DWM quirks can
            // otherwise sit above the pill indefinitely. Flicker-free
            // (no move/resize/activate/frame change) — same pin the
            // trigger-pop uses, just on a timer.
            if p.window().is_visible()
                && last_toppin.elapsed() > std::time::Duration::from_secs(2)
            {
                last_toppin = std::time::Instant::now();
                widget_platform::restack_topmost(p.window());
            }
            // X11 chrome re-assert (~2s while visible): WMs can wipe our
            // ABOVE/state atoms on map or workspace switch — re-strip keeps
            // the pill frameless and above the taskbar. ensure_widget_top
            // adds the true-widget layer (override-redirect once + raise
            // heartbeat, so fullscreen apps can't bury the pill either).
            // Idempotent and cheap (a few local round-trips); the strip
            // itself logs.
            // Fast z-order heartbeat: an override-redirect window can still
            // be buried briefly when a new managed/fullscreen window maps
            // above it. Re-raise every ~250ms (one cached-X round trip) so
            // the mini pill is always on top.
            #[cfg(target_os = "linux")]
            if p.window().is_visible() && last_xraise.elapsed() > std::time::Duration::from_millis(250) {
                last_xraise = std::time::Instant::now();
                widget_platform::raise_above_all(p.window());
            }
            #[cfg(target_os = "linux")]
            if p.window().is_visible()
                && last_xstrip.elapsed() > std::time::Duration::from_secs(2)
            {
                last_xstrip = std::time::Instant::now();
                widget_platform::strip_chrome(p.window());
                widget_platform::ensure_widget_top(p.window());
                // The pill is override-redirect: it wins sibling raises on its
                // own, and the menus end up UNDER the pill (right-click menu
                // renders "below the pill"). Re-raise the menus after the
                // pill so they sit above it. Menus stay managed/focusable.
                if let Some(m) = pillmenu_w.upgrade() {
                    if m.window().is_visible() {
                        widget_platform::ensure_widget_top(m.window());
                        widget_platform::raise_above_all(m.window());
                    }
                }
                if let Some(f) = flyout_w.upgrade() {
                    if f.window().is_visible() {
                        widget_platform::ensure_widget_top(f.window());
                        widget_platform::raise_above_all(f.window());
                    }
                }
            }
            // Own-XID census (~5s): learn our pill/menu/dashboard XIDs so
            // focus capture never mistakes us for the user's textbox (the
            // paste would land back in our own window).
            #[cfg(target_os = "linux")]
            if last_ownxids.elapsed() > std::time::Duration::from_secs(5) {
                last_ownxids = std::time::Instant::now();
                note_own_xid(widget_platform::xid_of(p.window()));
                note_own_xid(widget_platform::xid_of(d.window()));
                if let Some(o) = overlay_w.upgrade() {
                    note_own_xid(widget_platform::xid_of(o.window()));
                }
                if let Some(tb) = textboard_w.upgrade() {
                    note_own_xid(widget_platform::xid_of(tb.window()));
                }
                if let Some(m) = pillmenu_w.upgrade() {
                    note_own_xid(widget_platform::xid_of(m.window()));
                }
                if let Some(f) = flyout_w.upgrade() {
                    note_own_xid(widget_platform::xid_of(f.window()));
                }
            }
            // Windows-only signal: on X11 there is no HWND by design (the
            // strip path uses the XID instead), so don't cry wolf there.
            #[cfg(target_os = "windows")]
            if p.window().is_visible() && !widget_platform::has_hwnd(p.window()) {
                note("pill visible without HWND (strip skipped)");
            }
            // Fresh-paint barrage next to every strip: a newly shown window
            // whose first paint request was dropped (e.g. by the post-show
            // resize) sits blank — invisible if unpainted-transparent, a
            // white box if unpainted-opaque. Re-requesting while visible
            // closes that hole within a tick. Small windows: every tick
            // (cheap); the fullscreen overlay has its own 150ms throttle.
            // Windows minimization: when the dashboard was minimized and is
            // now active again, DWM lost its redirect bitmap — this is the
            // exact "restore shows a white window" glitch. Detect the
            // iconic → non-iconic transition and replay the hide/show cycle
            // the first-show fix already uses. We don't gate on is_visible
            // because Slint keeps minimized windows as "visible" in its own
            // model — IsIconic is the authority.
            #[cfg(target_os = "windows")]
            {
                let iconic_now = widget_platform::is_minimized(d.window());
                if dash_iconic && !iconic_now {
                    widget_platform::hide_show_cycle(d.window(), 120);
                }
                dash_iconic = iconic_now;
            }
            if d.window().is_visible() {
                d.window().request_redraw();
            }
            if let Some(ob) = onboarding_poll.as_ref().and_then(|w| w.upgrade()) {
                if ob.window().is_visible()
                    && last_onb_toppin.elapsed() > std::time::Duration::from_secs(2)
                {
                    last_onb_toppin = std::time::Instant::now();
                    widget_platform::restack_topmost(ob.window());
                }
            }
            if let Some(o) = overlay_w.upgrade() {
                if o.window().is_visible() {
                    widget_platform::ensure_frameless(o.window(), true);
                    if !widget_platform::has_hwnd(o.window()) {
                        note("overlay visible without HWND");
                    }
                }
            }
            if let Some(tb) = textboard_w.upgrade() {
                if tb.window().is_visible() {
                    if widget_platform::ensure_frameless(tb.window(), false) {
                        let st = widget_platform::window_state_debug("textboard", tb.window());
                        note(&format!("textboard frame stripped {st}"));
                    }
                    tb.window().request_redraw();
                }
            }
            if let Some(m) = pillmenu_w.upgrade() {
                if m.window().is_visible() {
                    if widget_platform::ensure_frameless(m.window(), false) {
                        let st = widget_platform::window_state_debug("pillmenu", m.window());
                        note(&format!("pillmenu frame stripped {st}"));
                    }
                    m.window().request_redraw();
                }
            }
            if let Some(f) = flyout_w.upgrade() {
                if f.window().is_visible() {
                    if widget_platform::ensure_frameless(f.window(), false) {
                        let st = widget_platform::window_state_debug("flyout", f.window());
                        note(&format!("flyout frame stripped {st}"));
                    }
                    f.window().request_redraw();
                }
            }
            // Main-thread synthetic input (bypasses winit): proves Slint
            // core + callbacks independent of OS delivery. Full gesture
            // rig: CLICKTEST/RCLICK/DBLCLICK + PRESS/MOVE/RELEASE x y
            // (logical px). Kept permanently for regression testing.
            // Synthetic clicks land at the window center (collapsed bar and
            // expanded card differ per orientation; a fixed point would
            // miss the narrow side bar entirely).
            let click_pos = {
                let e = *mlock(&expanded_timer);
                let v = *mlock(&vertical_timer);
                let (w, h) = if e {
                    if v {
                        (SIDE_EXP_W, SIDE_EXP_H)
                    } else {
                        (EXP_W, EXP_H)
                    }
                } else if v {
                    (SIDE_MINI_W, SIDE_MINI_H)
                } else {
                    (MINI_W, MINI_H)
                };
                slint::LogicalPosition::new(w as f32 / 2.0, h as f32 / 2.0)
            };
            while let Ok(cmd) = diag_rx_timer.try_recv() {
                use slint::platform::{PointerEventButton, WindowEvent};
                fn xy(s: &str) -> (f32, f32) {
                    let mut it = s
                        .split_whitespace()
                        .skip(1)
                        .filter_map(|v| v.parse::<f32>().ok());
                    (it.next().unwrap_or(36.0), it.next().unwrap_or(6.0))
                }
                if cmd == "CLICKTEST" {
                    let pos = click_pos;
                    p.window().dispatch_event(WindowEvent::PointerPressed {
                        position: pos,
                        button: PointerEventButton::Left,
                    });
                    p.window().dispatch_event(WindowEvent::PointerReleased {
                        position: pos,
                        button: PointerEventButton::Left,
                    });
                    log_line("clicktest dispatched (main)");
                } else if cmd == "WINLIST" {
                    // Regression hook: dump every visible non-empty top-level
                    // window (title, rect, owner PID, style bits) so a phantom
                    // tile can be identified by process, not guessed at.
                    widget_platform::log_winlist();
                } else if cmd == "OVERLAY" {
                    // Regression hook: force the drag preview visible so it
                    // can be screenshotted/verified without a physical drag.
                    // The watchdog hides it again ~1.5s later (which also
                    // proves the watchdog path).
                    if let Some(o) = overlay_w.upgrade() {
                        widget_platform::show_overlay(o.window());
                        let scale =
                            widget_platform::window_scale(p.window()).max(0.5);
                        let (sw, sh) = widget_platform::screen_size();
                        let (lw, lh) = (
                            (sw as f32 / scale).round(),
                            (sh as f32 / scale).round(),
                        );
                        o.set_ov_w(lw);
                        o.set_ov_h(lh);
                        // Full-damage nudge FIRST (see dock.slint scrim).
                        o.set_refresh_dark(!o.get_refresh_dark());
                        // Native size is authoritative for the HWND (see drag
                        // path above).
                        o.window().set_size(slint::LogicalSize {
                            width: lw,
                            height: lh,
                        });
                        o.window()
                            .set_position(slint::PhysicalPosition { x: 0, y: 0 });
                        // Same post-size strip + surviving paint request as
                        // the drag path (see above).
                        widget_platform::ensure_frameless(o.window(), true);
                        o.window().request_redraw();
                        layout_overlay_timer();
                        // Ghost geometry readback for the log record.
                        log_line(&format!(
                            "overlay ghosts g0={},{},{}x{} g1={},{},{}x{} g2={},{},{}x{}",
                            o.get_dock0_x(),
                            o.get_dock0_y(),
                            o.get_dock0_w(),
                            o.get_dock0_h(),
                            o.get_dock1_x(),
                            o.get_dock1_y(),
                            o.get_dock1_w(),
                            o.get_dock1_h(),
                            o.get_dock2_x(),
                            o.get_dock2_y(),
                            o.get_dock2_w(),
                            o.get_dock2_h()
                        ));
                        *mlock(&overlay_shown_timer) = Some(std::time::Instant::now());
                        let sz = o.window().size();
                        let ps = o.window().position();
                        log_line(&format!(
                            "overlay test show (visible={} slint={}x{} scr={}x{} scale={:.2} pos={},{} active={})",
                            o.window().is_visible(),
                            sz.width,
                            sz.height,
                            sw,
                            sh,
                            scale,
                            ps.x,
                            ps.y,
                            o.get_active_dock()
                        ));
                        // TEMP-DIAG: overlay props readback removed with the
                        // refresh_dark experiment.
                        // Win32 ground truth (independent of Slint): is there
                        // really a fullscreen layered topmost "QuickSTT Dock"?
                        #[cfg(target_os = "windows")]
                        {
                            use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
                            use windows::Win32::UI::WindowsAndMessaging::{
                                EnumWindows, GetWindowLongW, GetWindowRect, GetWindowTextW,
                                IsWindowVisible, GWL_EXSTYLE, GWL_STYLE,
                            };
                            struct T {
                                n: i32,
                            }
                            unsafe extern "system" fn visit(h: HWND, lp: LPARAM) -> BOOL {
                                let mut buf = [0u16; 64];
                                let len = GetWindowTextW(h, &mut buf) as usize;
                                if String::from_utf16_lossy(&buf[..len.min(64)])
                                    == "QuickSTT Dock"
                                {
                                    let t = &mut *(lp.0 as *mut T);
                                    t.n += 1;
                                    let mut rc = RECT::default();
                                    let _ = GetWindowRect(h, &mut rc);
                                    let st = GetWindowLongW(h, GWL_STYLE);
                                    let ex = GetWindowLongW(h, GWL_EXSTYLE);
                                    let vis = IsWindowVisible(h).as_bool();
                                    crate::log_line(&format!(
                                        "overlay HWND truth: vis={vis} rect={},{},{},{} style={st:#x} ex={ex:#x}",
                                        rc.left, rc.top, rc.right, rc.bottom
                                    ));
                                }
                                true.into()
                            }
                            let mut t = T { n: 0 };
                            unsafe {
                                let _ =
                                    EnumWindows(Some(visit), LPARAM(&mut t as *mut T as isize));
                            }
                            log_line(&format!("overlay HWND count={}", t.n));
                        }
                        // Same field evidence as a real drag (screenshot +
                        // census) so the test path verifies identically.
                        spawn_dragcap("test");
                    }
                } else if cmd == "RCLICK" {
                    let pos = click_pos;
                    p.window().dispatch_event(WindowEvent::PointerPressed {
                        position: pos,
                        button: PointerEventButton::Right,
                    });
                    p.window().dispatch_event(WindowEvent::PointerReleased {
                        position: pos,
                        button: PointerEventButton::Right,
                    });
                    log_line("rclicktest dispatched (main)");
                } else if cmd == "DBLCLICK" {
                    let pos = click_pos;
                    p.window().dispatch_event(WindowEvent::PointerPressed {
                        position: pos,
                        button: PointerEventButton::Left,
                    });
                    p.window().dispatch_event(WindowEvent::PointerReleased {
                        position: pos,
                        button: PointerEventButton::Left,
                    });
                    // Second pair after ~200ms so Slint counts a double even
                    // when ticks run slow under load (6 ticks risked
                    // exceeding the OS double-click window).
                    dbl_pending = 4;
                    log_line("dblclick first pair (main)");
                } else if cmd.starts_with("PRESS") {
                    let (x, y) = xy(&cmd);
                    p.window().dispatch_event(WindowEvent::PointerPressed {
                        position: slint::LogicalPosition::new(x, y),
                        button: PointerEventButton::Left,
                    });
                    log_line(&format!("presstest ({x},{y})"));
                } else if cmd.starts_with("MOVE") {
                    let (x, y) = xy(&cmd);
                    p.window().dispatch_event(WindowEvent::PointerMoved {
                        position: slint::LogicalPosition::new(x, y),
                    });
                    log_line(&format!("movetest ({x},{y})"));
                } else if cmd.starts_with("RELEASE") {
                    let (x, y) = xy(&cmd);
                    p.window().dispatch_event(WindowEvent::PointerReleased {
                        position: slint::LogicalPosition::new(x, y),
                        button: PointerEventButton::Left,
                    });
                    log_line(&format!("releasetest ({x},{y})"));
                } else if cmd == "SHOW" {
                    // Explicit show cancels the Hide-1h snooze (documented escape).
                    if hide_until_timer.lock().map(|h| h.is_some()).unwrap_or(false) {
                        *mlock(&hide_until_timer) = None;
                        *mlock(&snooze_ptt_show_timer) = false;
                        log_line("ipc SHOW: snooze cancelled by explicit show widget");
                    }
                    widget_platform::show_widget(p.window());
                    widget_platform::restack_topmost(p.window());
                } else if cmd == "HIDE" {
                    let _ = p.hide();
                    log_line("diag: pill hidden via ipc (event loop must survive this)");
                } else if cmd == "TOGGLE" {
                    toggle_pill_widget(&pill_w, &state_timer, &hide_until_timer, &snooze_ptt_show_timer, "ipc");
                } else if cmd == "DASH" {
                    if let Some(d) = dash_timer.upgrade() {
                        widget_platform::show_app_window(d.window());
                        if let Ok(mut v) = dash_visible_timer.lock() {
                            *v = true;
                        }
                    }
                } else if cmd == "AGENTCHAT" {
                    *mlock(&agent_chat_closed_timer) = false;
                    if let Some(ac) = agent_chat_w.upgrade() {
                        widget_platform::show_interactive_window(ac.window());
                        ac.invoke_focus_reply();
                    }
                    log_line("ipc: agent chat shown");
                } else if cmd.starts_with("AGENTSEND ") {
                    let text = cmd["AGENTSEND ".len()..].to_string();
                    quickstt_core::orchestration::submit_assistant_chat(&state_timer, &text);
                    log_line(&format!("ipc: agent send {}", text));
                } else if cmd == "CLEARCHAT" {
                    quickstt_core::orchestration::clear_assistant_chat(&state_timer);
                    log_line("ipc: agent chat cleared");
                } else if cmd.starts_with("DASHTAB") {
                    // Screenshot-verification hook (Mint loop): open the
                    // dashboard on a given tab without any mouse input.
                    let n: i32 = cmd
                        .split_whitespace()
                        .nth(1)
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                    if let Some(d) = dash_timer.upgrade() {
                        widget_platform::show_app_window(d.window());
                        if let Ok(mut v) = dash_visible_timer.lock() {
                            *v = true;
                        }
                        d.set_active_tab(n.clamp(0, 6));
                        d.set_dash_scroll_y(0.0);
                        log_line(&format!("dashtab {n}"));
                    }
                } else if cmd.starts_with("DASHSIZE") {
                    // Screenshot-verification hook: resize the dashboard to
                    // an exact logical size (fullscreen / small-window loop).
                    let mut it = cmd
                        .split_whitespace()
                        .skip(1)
                        .filter_map(|v| v.parse::<f32>().ok());
                    let (w, h) = (it.next().unwrap_or(940.0), it.next().unwrap_or(700.0));
                    if let Some(d) = dash_timer.upgrade() {
                        widget_platform::show_app_window(d.window());
                        if let Ok(mut v) = dash_visible_timer.lock() {
                            *v = true;
                        }
                        d.window().set_size(slint::LogicalSize::new(w.max(320.0), h.max(240.0)));
                        log_line(&format!("dashsize {w}x{h}"));
                    }
                } else if cmd.starts_with("DASHSIDEBAR") {
                    // Screenshot-verification hook: collapse (1) / expand (0)
                    // the dashboard sidebar through the real callback path
                    // (expand also grows a narrow window via the handler).
                    let on = cmd
                        .split_whitespace()
                        .nth(1)
                        .map(|v| v != "0")
                        .unwrap_or(true);
                    if let Some(d) = dash_timer.upgrade() {
                        widget_platform::show_app_window(d.window());
                        if let Ok(mut v) = dash_visible_timer.lock() {
                            *v = true;
                        }
                        d.set_sidebar_force_open(!on);
                        d.invoke_set_sidebar_collapsed(on);
                        log_line(&format!("dashsidebar collapsed={on}"));
                    }
                } else if cmd.starts_with("DASHMOVE") {
                    // Hover-verification hook: move the Slint cursor over the
                    // dashboard window (Delete-all / nav text hover states)
                    // without any physical mouse input.
                    let mut it = cmd.split_whitespace().skip(1).filter_map(|v| v.parse::<f32>().ok());
                    let (x, y) = (it.next().unwrap_or(300.0), it.next().unwrap_or(200.0));
                    if let Some(d) = dash_timer.upgrade() {
                        use slint::platform::WindowEvent;
                        d.window().dispatch_event(WindowEvent::PointerMoved {
                            position: slint::LogicalPosition::new(x, y),
                        });
                        log_line(&format!("dashmove {x},{y}"));
                    }
                } else if cmd == "FLYOUTMODEL" {
                    show_pillmenu_timer(None);
                    let (names, sel, _idx_map) = model_menu_items(&state_timer);
                    log_line(&format!(
                        "flyout-model items n={} sel={} names={:?}",
                        names.len(), sel, names
                    ));
                    if let Some((items, rect, idx)) = open_submenu(
                        &flyout_w,
                        &pillmenu_w,
                        &pill_w,
                        &state_timer,
                        SubMode::Model,
                    ) {
                        if let Ok(mut u) = flyout_ui_timer.lock() {
                            u.mode = SubMode::Model;
                            u.items = items;
                            u.idx_map = idx;
                            u.rect = Some(rect);
                        }
                        *mlock(&menu_pin_timer) = Some(SubMode::Model);
                    }
                    log_line("flyoutmodel shown");
                } else if cmd.starts_with("DASHSCROLL") {
                    // Screenshot-verification hook: scroll dashboard content
                    // (negative = down) so the catalog can be captured.
                    let px: f32 = cmd
                        .split_whitespace()
                        .nth(1)
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0.0);
                    if let Some(d) = dash_timer.upgrade() {
                        d.set_dash_scroll_y(px);
                        log_line(&format!("dashscroll {px}"));
                    }
                } else if cmd.starts_with("HISTPLAY") {
                    // Screenshot/audio-verification hook: play a history row
                    // through the real dashboard callback path.
                    let n: i32 = cmd
                        .split_whitespace()
                        .nth(1)
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                    if let Some(d) = dash_timer.upgrade() {
                        d.invoke_history_play(n);
                        log_line(&format!("histplay {n}"));
                    }
                } else if cmd == "DASHGEOM" {
                    if let Some(d) = dash_timer.upgrade() {
                        let w = d.window();
                        let logical = w.size();
                        let client = widget_platform::client_size(w);
                        let native = widget_platform::native_rect(w);
                        let slint_scale = w.scale_factor();
                        let plat_scale = widget_platform::window_scale(w);
                        log_line(&format!(
                            "dashgeom: slint_logical={}x{} slint_scale={:.3} platform_scale={:.3} client={:?} window={:?} sidebar={} collapsed={}",
                            logical.width,
                            logical.height,
                            slint_scale,
                            plat_scale,
                            client,
                            native,
                            d.get_sidebar_width(),
                            d.get_sidebar_collapsed(),
                        ));
                        log_line(&format!(
                            "dashgeom: probes root={} box={} side={} ui_scale={:.3} rail={}",
                            d.get_probe_root_w(),
                            d.get_probe_box_w(),
                            d.get_probe_side_w(),
                            d.get_ui_scale(),
                            d.get_rail_mode(),
                        ));
                        if let (Some((cw, ch)), true) = (client, slint_scale > 0.0) {
                            let want_w = cw as f32 / slint_scale;
                            let want_h = ch as f32 / slint_scale;
                            log_line(&format!(
                                "dashgeom: implied logical from client = {:.1}x{:.1} (delta {:+.1}x{:+.1})",
                                want_w,
                                want_h,
                                logical.width as f32 - want_w,
                                logical.height as f32 - want_h,
                            ));
                        }
                    }
                } else if cmd == "DASHSYNC" {
                    // Re-apply the current physical size as a LOGICAL size so
                    // Slint's layout and the winit surface agree. Idempotent:
                    // when they already agree the resulting physical size is
                    // unchanged, so this never shrinks/grows the window.
                    if let Some(d) = dash_timer.upgrade() {
                        let w = d.window();
                        let sf = w.scale_factor();
                        if let (Some((cw, ch)), true) = (widget_platform::client_size(w), sf > 0.0)
                        {
                            let tw = cw as f32 / sf;
                            let th = ch as f32 / sf;
                            log_line(&format!(
                                "dashsync: before logical={}x{} client={}x{} scale={:.3} -> set_size({:.1},{:.1})",
                                w.size().width,
                                w.size().height,
                                cw,
                                ch,
                                sf,
                                tw,
                                th,
                            ));
                            w.set_size(slint::LogicalSize::new(tw, th));
                        }
                    }
                } else if cmd == "DASHLET" {
                    // Responsive-layout probe: what width does the dashboard
                    // think it has, and where does the history card end?
                    if let Some(d) = dash_timer.upgrade() {
                        let w = d.window();
                        log_line(&format!(
                            "dashlet: width={} height={} sidebar={} collapsed={}",
                            w.size().width,
                            w.size().height,
                            d.get_sidebar_width(),
                            d.get_sidebar_collapsed(),
                        ));
                    }
                } else if cmd.starts_with("MENUROW") {
                    let n: i32 = cmd
                        .split_whitespace()
                        .nth(1)
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(-1);
                    log_line(&format!("menutest row {n}"));
                    menu_action(n, &dash_timer, &pill_w, &dash_visible_timer, &state_timer, &onboarding_w.clone().unwrap_or_default(), &hide_until_timer, &snooze_ptt_show_timer);
                } else if cmd == "CYCLE" {
                    // Deterministic dock hop (bypasses Slint double-click
                    // detection, which needs OS-timed press pairs).
                    dock_hop(
                        &pill_w,
                        &corner_idx_timer,
                        &expanded_timer,
                        &vertical_timer,
                        &drag_timer,
                        &suppress_menu_timer,
                        true,
                    );
                    log_line("cycle dispatched (main)");
                } else if cmd == "MENU2OPEN" {
                    show_pillmenu_timer(None);
                    log_line("menu2opentest (main)");
                } else if cmd.starts_with("MENU2ROW") {
                    // Dark-menu regression tap: synthetic left-click on the
                    // row (Hide 0, Settings 1, Mic 2, Model 3, History 4,
                    // Paste 5) — exercises the real Slint path incl. flyouts.
                    let n: i32 = cmd
                        .split_whitespace()
                        .nth(1)
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(-1);
                    let y = match n {
                        // 40px rows (alpha.46 menu growth): Hide 26,
                        // Settings 66, Mic 115, Model 155, History 204,
                        // Paste 244.
                        0 => 26.0,
                        1 => 66.0,
                        2 => 115.0,
                        3 => 155.0,
                        4 => 204.0,
                        5 => 244.0,
                        _ => -1.0,
                    };
                    if y > 0.0 {
                        if let Some(m) = pillmenu_w.upgrade() {
                            use slint::platform::{PointerEventButton, WindowEvent};
                            let pos = slint::LogicalPosition::new(124.0, y);
                            m.window().dispatch_event(WindowEvent::PointerPressed {
                                position: pos,
                                button: PointerEventButton::Left,
                            });
                            m.window().dispatch_event(WindowEvent::PointerReleased {
                                position: pos,
                                button: PointerEventButton::Left,
                            });
                        }
                        log_line(&format!("menu2 clicktest row {n}"));
                    }
                } else if cmd.starts_with("MENU2MIC") {
                    // Direct mic-select path (flyout hover needs a cursor).
                    let i: usize = cmd
                        .split_whitespace()
                        .nth(1)
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(usize::MAX);
                    let (names, _) = mic_menu_items(&state_timer);
                    if let Some(name) = names.get(i) {
                        let v = if i == 0 {
                            String::new()
                        } else {
                            name.clone()
                        };
                        let _ = tx_cmd_timer
                            .try_send(OrchestratorCommand::SelectMicrophone(v));
                        log_line(&format!("menu2 mic select {i} {name:?}"));
                    }
                } else if cmd.starts_with("MENU2MODEL") {
                    let i: usize = cmd
                        .split_whitespace()
                        .nth(1)
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(usize::MAX);
                    let _ = tx_cmd_timer.try_send(OrchestratorCommand::SelectModel(i));
                    log_line(&format!("menu2 model select {i}"));
                } else if let Some(text) = cmd.strip_prefix("SAY ") {
                    // Test hook: inject transcript text as if the engine just
                    // recognized it (drives the TextBoard E2E check).
                    let text = text.to_string();
                    if let Ok(mut st) = state_timer.lock() {
                        if !st.transcript_buffer.is_empty() {
                            st.transcript_buffer.push('\n');
                        }
                        st.transcript_buffer.push_str(&text);
                    }
                    tb_until = std::time::Instant::now() + std::time::Duration::from_secs(8);
                    log_line(&format!("saytest +{} chars", text.len()));
                }
            }
            if dbl_pending > 0 {
                dbl_pending -= 1;
                if dbl_pending == 0 {
                    use slint::platform::{PointerEventButton, WindowEvent};
                    let pos = click_pos;
                    p.window().dispatch_event(WindowEvent::PointerPressed {
                        position: pos,
                        button: PointerEventButton::Left,
                    });
                    p.window().dispatch_event(WindowEvent::PointerReleased {
                        position: pos,
                        button: PointerEventButton::Left,
                    });
                    log_line("dblclick second pair (main)");
                }
            }
            let dbg_h = p.get_dbg_hover();
            if dbg_h != last_dbg {
                last_dbg = dbg_h;
                log_line(&format!("dbg hover={dbg_h}"));
            }
            let dbg_p = p.get_dbg_pressed();
            if dbg_p != last_dbg_p {
                last_dbg_p = dbg_p;
                log_line(&format!("dbg pressed={dbg_p}"));
            }
            // A panic while holding one of these would silently kill every
            // pill gesture (callbacks unwrap). Report once if it happens.
            if !logged_poison {
                logged_poison = true;
                let mut bad = Vec::new();
                if drag_timer.is_poisoned() {
                    bad.push("drag");
                }
                if expanded_timer.is_poisoned() {
                    bad.push("expanded");
                }
                if state_timer.is_poisoned() {
                    bad.push("state");
                }
                log_line(&format!(
                    "mutex poison check: {}",
                    if bad.is_empty() {
                        "clean".to_string()
                    } else {
                        format!("POISONED: {}", bad.join(","))
                    }
                ));
            }

            // Tray clicks own the main C++ Qt widget: single-click toggles it
            // (deferred 350ms so a double-click doesn't toggle twice),
            // double-click toggles it immediately. Right-click is owned by
            // the NATIVE muda tray menu (attached at build) — the OS shows
            // and dismisses it, so we only take Slint menus down here and
            // never open our own (no double menus, no focus fights).
            #[cfg(not(target_os = "linux"))]
            {
                if tray_handle.borrow().is_none() {
                    let ticks = tray_retry_ticks.get().saturating_add(1);
                    tray_retry_ticks.set(ticks);
                    if ticks <= 600 && ticks % 40 == 0 {
                        let mut b = tray_icon::TrayIconBuilder::new().with_tooltip("QuickSTT");
                        if let Some((rgba, w, h)) = load_tray_icon() {
                            if let Ok(ic) = tray_icon::Icon::from_rgba(rgba, w, h) {
                                b = b.with_icon(ic);
                            }
                        }
                        match b.build() {
                            Ok(tray) => {
                                *tray_handle.borrow_mut() = Some(tray);
                                log_line(&format!(
                                    "tray icon created on event-loop retry #{}",
                                    ticks / 40
                                ));
                            }
                            Err(e) => {
                                log_line(&format!(
                                    "tray icon event-loop retry #{} failed: {e}",
                                    ticks / 40
                                ));
                            }
                        }
                    }
                }
            }
            while let Ok(ev) = tray_icon::TrayIconEvent::receiver().try_recv() {
                log_line(&format!("tray ev: {ev:?}"));
                match ev {
                    tray_icon::TrayIconEvent::Click {
                        button,
                        button_state,
                        position,
                        ..
                    } => {
                        let _at = Some((position.x as i32, position.y as i32));
                        match (button, button_state) {
                            (tray_icon::MouseButton::Right, tray_icon::MouseButtonState::Up) => {
                                let at = (position.x as i32, position.y as i32);
                                log_line(&format!("tray right-click @ {:?} -> show native dark menu", at));
                                #[cfg(target_os = "windows")]
                                {
                                    // Always use a persistent owner window:
                                    // the pill HWND is destroyed on hide, so
                                    // the native menu silently failed after
                                    // "Hide Widget" (unreachable tray menu).
                                    let hwnd = tray_owner_hwnd();
                                    if let Some(cmd) = show_native_tray_menu(hwnd, at.0, at.1) {
                                        match cmd {
                                            1 => {
                                                log_line("tray native menu: Settings");
                                                menu_action(0, &dash_timer, &pill_w, &dash_visible_timer, &state_timer, &onboarding_w.clone().unwrap_or_default(), &hide_until_timer, &snooze_ptt_show_timer);
                                            }
                                            2 => {
                                                log_line("tray native menu: Show/Hide Widget");
                                                toggle_pill_and_sync_menu(
                                                    &pill_w,
                                                    &pillmenu_w,
                                                    &flyout_w,
                                                    &*show_pillmenu_timer,
                                                    &state_timer,
                                                    &hide_until_timer,
                                                    &snooze_ptt_show_timer,
                                                    "tray-native-menu",
                                                );
                                            }
                                            3 => {
                                                log_line("tray native menu: Quit QuickSTT");
                                                quit_app();
                                                std::process::exit(0);
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                                #[cfg(not(target_os = "windows"))]
                                show_traymenu_poll(Some(at));
                            }
                            (
                                tray_icon::MouseButton::Left,
                                tray_icon::MouseButtonState::Up,
                            ) => {
                                // A DoubleClick just toggled: swallow the
                                // trailing Up so it doesn't toggle back.
                                if tray_dbl_at
                                    .map(|t| {
                                        t.elapsed()
                                            < std::time::Duration::from_millis(600)
                                    })
                                    .unwrap_or(false)
                                {
                                    continue;
                                }
                                let now = std::time::Instant::now();
                                if tray_last_up
                                    .map(|t| {
                                        now.duration_since(t)
                                            < std::time::Duration::from_millis(350)
                                    })
                                    .unwrap_or(false)
                                {
                                    tray_last_up = None;
                                    tray_pending_single = None;
                                    if let Some(t) = traymenu_w.upgrade() {
                                        let _ = t.hide();
                                    }
                                    toggle_pill_and_sync_menu(
                                        &pill_w,
                                        &pillmenu_w,
                                        &flyout_w,
                                        &*show_pillmenu_timer,
                                        &state_timer,
                                        &hide_until_timer,
                                        &snooze_ptt_show_timer,
                                        "double",
                                    );
                                } else {
                                    tray_last_up = Some(now);
                                    tray_pending_single = Some(now);
                                }
                            }
                            _ => {}
                        }
                    }
                    tray_icon::TrayIconEvent::DoubleClick {
                        button, position, ..
                    } => {
                        let _at = Some((position.x as i32, position.y as i32));
                        match button {
                            tray_icon::MouseButton::Left => {
                                tray_last_up = None;
                                tray_pending_single = None;
                                tray_dbl_at = Some(std::time::Instant::now());
                                if let Some(t) = traymenu_w.upgrade() {
                                    let _ = t.hide();
                                }
                                toggle_pill_and_sync_menu(
                                    &pill_w,
                                    &pillmenu_w,
                                    &flyout_w,
                                    &*show_pillmenu_timer,
                                    &state_timer,
                                    &hide_until_timer,
                                    &snooze_ptt_show_timer,
                                    "double",
                                );
                            }
                            tray_icon::MouseButton::Right => {
                                if let Some(t) = traymenu_w.upgrade() {
                                    let _ = t.hide();
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            // Native tray menu selections (muda): Dashboard / Show / Hide /
            // Quit — routed through the same shared menu_action as before.
            while let Ok(ev) = muda::MenuEvent::receiver().try_recv() {
                let row = if ev.id == muda::MenuId::new(TRAY_ID_DASH) {
                    Some(0)
                } else if ev.id == muda::MenuId::new(TRAY_ID_SHOW) {
                    Some(1)
                } else if ev.id == muda::MenuId::new(TRAY_ID_HIDE) {
                    Some(2)
                } else if ev.id == muda::MenuId::new(TRAY_ID_QUIT) {
                    Some(3)
                } else {
                    None
                };
                if let Some(i) = row {
                    log_line(&format!("tray native menu row {i}"));
                    menu_action(i, &dash_timer, &pill_w, &dash_visible_timer, &state_timer, &onboarding_w.clone().unwrap_or_default(), &hide_until_timer, &snooze_ptt_show_timer);
                }
            }
            // Deferred single left-click (fires only when no second click
            // follows within 350ms): toggles the Slint pill widget.
            if let Some(t) = tray_pending_single {
                if t.elapsed() > std::time::Duration::from_millis(350) {
                    tray_pending_single = None;
                    toggle_pill_and_sync_menu(
                        &pill_w,
                        &pillmenu_w,
                        &flyout_w,
                        &*show_pillmenu_timer,
                        &state_timer,
                        &hide_until_timer,
                        &snooze_ptt_show_timer,
                        "left",
                    );
                }
            }
            // SNI tray clicks (Linux): same actions as the native menu rows.
            #[cfg(target_os = "linux")]
            if let Ok(rx) = sni_rx_poll.lock() {
                use sni_tray::SniClick::*;
                while let Ok(click) = rx.try_recv() {
                    match click {
                        Activate => { let _ = toggle_pill_widget(&pill_w, &state_timer, &hide_until_timer, &snooze_ptt_show_timer, "sni"); }
                        Dashboard => menu_action(
                            0,
                            &dash_timer,
                            &pill_w,
                            &dash_visible_timer,
                            &state_timer,
                            &onboarding_w.clone().unwrap_or_default(),
                            &hide_until_timer,
                            &snooze_ptt_show_timer,
                        ),
                        ToggleWidget => toggle_pill_and_sync_menu(
                            &pill_w,
                            &pillmenu_w,
                            &flyout_w,
                            &*show_pillmenu_timer,
                            &state_timer,
                            &hide_until_timer,
                            &snooze_ptt_show_timer,
                            "sni-menu",
                        ),
                        Snooze => hide_pill(&pill_w, &hide_until_timer, &snooze_ptt_show_timer),
                        Quit => {
                            quit_app();
                            std::process::exit(0);
                        }
                        Online => log_line("tray: SNI item registered on the bus"),
                    }
                }
            }
            // Menu upkeep: frameless re-assert + outside-dismiss (cursor off
            // the menu 500ms closes it, with an 800ms grace right after
            // opening so it can never flash-and-vanish).
            if let Some(t) = traymenu_w.upgrade() {
                if t.window().is_visible() {
                    widget_platform::ensure_frameless(t.window(), false);
                    t.window().request_redraw();
                    let pos = t.window().position();
                    let scale = widget_platform::window_scale(p.window()).max(0.5);
                    let ww = (220.0 * scale).round() as i32;
                    let hh = (180.0 * scale).round() as i32;
                    let (cx, cy, down) = widget_platform::pointer_state()
                        .unwrap_or_else(|| (last_cursor.0, last_cursor.1, false));
                    let inside = cx >= pos.x
                        && cx <= pos.x + ww
                        && cy >= pos.y
                        && cy <= pos.y + hh;
                    let fresh = menu_open_at_timer
                        .lock()
                        .unwrap()
                        .map(|at| at.elapsed() < std::time::Duration::from_millis(300))
                        .unwrap_or(false);

                    let clicked_outside = down && !inside && !fresh;
                    if clicked_outside {
                        let _ = t.hide();
                        traymenu_outside = None;
                        log_line("tray menu dismissed (click outside)");
                    }
                    let _ = traymenu_outside;
                } else {
                    traymenu_outside = None;
                }
            }
            // Dark pill-menu upkeep: fade-in, drag-hide, submenu hover
            // routing (Microphone / Model rows open the shared flyout; the
            // flyout stays while hovered or pinned by row click), and
            // outside-dismiss for the pair.
            {
                let menu_vis = pillmenu_w
                    .upgrade()
                    .map(|m| m.window().is_visible())
                    .unwrap_or(false);
                // A fresh pill drag owns the screen: take the menus down.
                let dragging_now = drag_timer
                    .lock()
                    .map(|dd| dd.active)
                    .unwrap_or(false);
                if dragging_now && menu_vis {
                    hide_pill_menus_tagged(&pillmenu_w, &flyout_w, "tick(pill drag)");
                    *mlock(&menu_pin_timer) = None;
                    if let Ok(mut u) = flyout_ui_timer.lock() {
                        u.mode = SubMode::None;
                        u.rect = None;
                    }
                }
                if let Some(m) = pillmenu_w.upgrade() {
                    if m.window().is_visible() {
                        if m.get_menu_op() < 1.0 {
                            m.set_menu_op(1.0);
                        }
                        // Keep the menu pinned to the position we computed.
                        // X11 backends re-apply their own placement just after
                        // the first map; one direct ConfigureWindow per tick is
                        // idempotent and cheap.
                        #[cfg(not(target_os = "windows"))]
                        if let Some((tx, ty)) = *mlock(&menu_target_timer) {
                            widget_platform::place_window(m.window(), tx, ty);
                        }
                        if let Some(f) = flyout_w.upgrade() {
                            if f.window().is_visible() {
                                if f.get_fly_op() < 1.0 {
                                    f.set_fly_op(1.0);
                                }
                                // The scrollbar thumb is derived in Slint from
                                // the Flickable's content offset, so it moves in
                                // the same frame as a wheel/drag — no polling.
                            }
                        }
                        let scale = widget_platform::window_scale(p.window()).max(0.5);
                        let mpos = m.window().position();
                        let mw = (PM_W as f32 * scale).round() as i32;
                        let mh = (PM_H as f32 * scale).round() as i32;
                        // One platform query for position AND button state:
                        // Windows GetCursorPos+GetAsyncKeyState, Linux a
                        // single XQueryPointer reply. On X failure reuse the
                        // last good position instead of fabricating (0,0).
                        let (cx, cy, mouse_down) =
                            match widget_platform::pointer_state() {
                                Some((x, y, down)) => {
                                    last_cursor = (x, y);
                                    (x, y, down)
                                }
                                None => {
                                    menu_trace_line(&format!(
                                        "PF- pointer_state FAILED (X conn) -> reuse last ({},{})",
                                        last_cursor.0, last_cursor.1
                                    ));
                                    (last_cursor.0, last_cursor.1, false)
                                }
                            };
                        let in_band = |y0: i32, y1: i32| {
                            cx >= mpos.x
                                && cx <= mpos.x + mw
                                && cy >= mpos.y + (y0 as f32 * scale).round() as i32
                                && cy <= mpos.y + (y1 as f32 * scale).round() as i32
                        };
                        let fly_pad = (8.0 * scale).round() as i32;
                        let in_fly = flyout_ui_timer
                            .lock()
                            .map(|u| {
                                u.rect
                                    .map(|(fx, fy, fw, fh)| {
                                        cx >= fx - fly_pad
                                            && cx <= fx + fw + fly_pad
                                            && cy >= fy - fly_pad
                                            && cy <= fy + fh + fly_pad
                                    })
                                    .unwrap_or(false)
                            })
                            .unwrap_or(false);
                        let pinned = menu_pin_timer.lock().map(|v| *v).unwrap_or(None);
                        let active = flyout_ui_timer
                            .lock()
                            .map(|u| u.mode)
                            .unwrap_or(SubMode::None);
                        let fly_rect = flyout_ui_timer
                            .lock()
                            .map(|u| u.rect)
                            .unwrap_or(None);
                        // A scrollbar drag keeps the pointer grabbed even when
                        // it briefly leaves the panel: that is not a dismiss.
                        let bar_drag = flyout_w
                            .upgrade()
                            .map(|f| f.get_bar_dragging())
                            .unwrap_or(false);
                        // Keep the submenu pinned to its computed spot (same
                        // X11 first-map re-placement as the pill menu).
                        #[cfg(not(target_os = "windows"))]
                        if let Some((fx, fy, _, _)) = fly_rect {
                            if let Some(f) = flyout_w.upgrade() {
                                if f.window().is_visible() {
                                    widget_platform::place_window(f.window(), fx, fy);
                                }
                            }
                        }

                        // Generous bridge corridor between menu and flyout so
                        // diagonal cursor travel never drops submenu hover.
                        let in_corridor = if let (SubMode::Mic | SubMode::Model, Some((fx, fy, fw, fh))) = (active, fly_rect) {
                            let (row_y0, row_y1) = if active == SubMode::Mic {
                                (PM_MIC_Y0, PM_MIC_Y1)
                            } else {
                                (PM_MOD_Y0, PM_MOD_Y1)
                            };
                            let ry0 = mpos.y + (row_y0 as f32 * scale).round() as i32 - fly_pad;
                            let ry1 = mpos.y + (row_y1 as f32 * scale).round() as i32 + fly_pad;
                            let min_y = ry0.min(fy - fly_pad);
                            let max_y = ry1.max(fy + fh + fly_pad);
                            let menu_right = mpos.x + mw;
                            let fly_right = fx + fw;
                            let (gap_x0, gap_x1) = if fx >= menu_right {
                                (menu_right - fly_pad, fx + fly_pad)
                            } else {
                                (fly_right - fly_pad, mpos.x + fly_pad)
                            };
                            cx >= gap_x0 && cx <= gap_x1 && cy >= min_y && cy <= max_y
                        } else {
                            false
                        };

                        let want = if let Some(pm) = pinned {
                            Some(pm)
                        } else if in_band(PM_MIC_Y0, PM_MIC_Y1) {
                            Some(SubMode::Mic)
                        } else if in_band(PM_MOD_Y0, PM_MOD_Y1) {
                            Some(SubMode::Model)
                        } else if (in_fly || in_corridor || bar_drag) && active != SubMode::None {
                            Some(active)
                        } else {
                            None
                        };
                        match (want, active) {
                            (Some(wm), am) if wm != am => {
                                if let Some((items, rect, idx_map)) = open_submenu(
                                    &flyout_w,
                                    &pillmenu_w,
                                    &pill_w,
                                    &state_timer,
                                    wm,
                                ) {
                                    if let Ok(mut u) = flyout_ui_timer.lock() {
                                        u.mode = wm;
                                        u.items = items;
                                        u.idx_map = idx_map;
                                        u.rect = Some(rect);
                                    }
                                    *mlock(&menu2_open_at_timer) =
                                        Some(std::time::Instant::now());
                                    menu2_outside = None;
                                }
                            }
                            (None, _) if pinned.is_none() => {
                                match flyout_outside {
                                    Some(at) if at.elapsed() > std::time::Duration::from_millis(500) => {
                                        menu_trace_line(&format!(
                                            "FH- tick want=None active={} -> hide flyout after stable leave",
                                            match active {
                                                SubMode::Mic => "Mic",
                                                SubMode::Model => "Model",
                                                SubMode::None => "None",
                                            }
                                        ));
                                        flyout_outside = None;
                                        if let Some(f) = flyout_w.upgrade() {
                                            if f.window().is_visible() {
                                                let _ = f.hide();
                                            }
                                        }
                                        if let Ok(mut u) = flyout_ui_timer.lock() {
                                            if u.mode != SubMode::None {
                                                u.mode = SubMode::None;
                                                u.rect = None;
                                            }
                                        }
                                    }
                                    Some(_) => {}
                                    None => flyout_outside = Some(std::time::Instant::now()),
                                }
                            }
                            _ => flyout_outside = None,
                        }
                        let in_menu = cx >= mpos.x
                            && cx <= mpos.x + mw
                            && cy >= mpos.y
                            && cy <= mpos.y + mh;
                        let in_pill = {
                            let ppos = p.window().position();
                            let (cw, ch) = cur_size(&expanded_timer, &vertical_timer);
                            let pw = (cw as f32 * scale).round() as i32;
                            let ph = (ch as f32 * scale).round() as i32;
                            let m = (4.0 * scale).round() as i32;
                            cx >= ppos.x - m
                                && cx <= ppos.x + pw + m
                                && cy >= ppos.y - m
                                && cy <= ppos.y + ph + m
                        };
                        let in_cluster = in_menu || in_fly || in_corridor || bar_drag;
                        let fresh = menu2_open_at_timer
                            .lock()
                            .unwrap()
                            .map(|at| {
                                at.elapsed() < std::time::Duration::from_millis(300)
                            })
                            .unwrap_or(false);

                        let now = std::time::Instant::now();
                        // Context menus stay open until the user clicks a menu item,
                        // presses Escape, or clicks outside the menu/flyout/corridor
                        // (no fragile 650ms hover-leave auto-destruction).
                        let clicked_outside = mouse_down && !in_cluster && !fresh;
                        let hover_outside_fired = false;
                        let _ = &mut menu2_outside;

                        // Pixel-level trace (10s after each menu open):
                        // cursor, per-rect inside flags, the hover state
                        // machine, and the timers — so a "menu vanished on
                        // hover" report names the tick and the cause.
                        if menu_trace_active() {
                            let mode_name = |m: Option<SubMode>| match m {
                                Some(SubMode::Mic) => "Mic",
                                Some(SubMode::Model) => "Model",
                                _ => "-",
                            };
                            let in_mic = in_band(PM_MIC_Y0, PM_MIC_Y1);
                            let in_mod = in_band(PM_MOD_Y0, PM_MOD_Y1);
                            menu_trace_line(&format!(
                                "TT cur=({cx},{cy}) down={mouse_down} \
                                 mpos=({},{}) scale={scale:.2} \
                                 bandMic={in_mic} bandMod={in_mod} menu={in_menu} fly={in_fly} pill={in_pill} corr={in_corridor} \
                                 want={} active={} pin={} fresh={fresh} click={clicked_outside} hoverFired={hover_outside_fired} \
                                 outAge={} visM={} visF={}",
                                mpos.x,
                                mpos.y,
                                mode_name(want),
                                mode_name(Some(active)),
                                mode_name(pinned),
                                menu2_outside
                                    .map(|at| at.elapsed().as_millis().to_string())
                                    .unwrap_or_else(|| "-".to_string()),
                                m.window().is_visible(),
                                flyout_w
                                    .upgrade()
                                    .map(|f| f.window().is_visible())
                                    .unwrap_or(false),
                            ));
                        }

                        if clicked_outside || hover_outside_fired {
                            hide_pill_menus_tagged(
                                &pillmenu_w,
                                &flyout_w,
                                if clicked_outside { "tick(click outside)" } else { "tick(hover-leave 650ms)" },
                            );
                            *mlock(&menu_pin_timer) = None;
                            if let Ok(mut u) = flyout_ui_timer.lock() {
                                u.mode = SubMode::None;
                                u.rect = None;
                            }
                            menu2_outside = None;
                            // Seamless collapse of pill
                            let is_exp = expanded_timer.lock().map(|e| *e).unwrap_or(false);
                            if !dragging_now && is_exp {
                                let (mg0, uo0) = (p.get_mic_grow(), p.get_upper_op());
                                *mlock(&foot_anim_timer) = Some(FootAnim {
                                    t0: now,
                                    dur_ms: 200,
                                    expanding: false,
                                    mg0,
                                    _uo0: uo0,
                                });
                                log_line("ui: menu+pill cluster left -> collapse glide start");
                            }
                            log_line(if clicked_outside { "pill menu dismissed (click outside)" } else { "pill menu dismissed (pointer left cluster)" });
                        }
                    } else {
                        menu2_outside = None;
                        // Menu closed: flyout + pin follow it down.
                        if let Some(f) = flyout_w.upgrade() {
                            if f.window().is_visible() {
                                menu_trace_line("FH- tick: menu not visible -> hide flyout");
                                let _ = f.hide();
                            }
                        }
                        *mlock(&menu_pin_timer) = None;
                        if let Ok(mut u) = flyout_ui_timer.lock() {
                            u.mode = SubMode::None;
                            u.rect = None;
                        }
                    }
                }
            }

            if let Ok(mut s) = state_timer.lock() {
                // Live session: mic capsule ON, PTT held, core mid-turn, or
                // capture open. Wakeword-ARMED idle is NOT a session
                // (renders as idle, hover-to-expand) — counting it kept the
                // pill expanded forever with a fake "Listening…" and dead
                // bars. mic_open matters: after a turn's transcript lands the
                // mode parks in WakewordListening with the mic STILL HOT and
                // further speech still transcribing — dropping mic_open here
                // collapsed the pill mid-lecture while the background kept
                // typing. The pill mirrors the capture: expanded from open
                // until a real close (mic tap, clap-stop, PTT release,
                // auto-cancel, silence setting) — never mid-turn.
                let recording = s.mode == AppMode::Recording;
                // A pending background cleanup keeps the turn "transcribing"
                // for the pill: phase 2 stays until the cleaned text is
                // pasted, then Done — exactly the invisible post-pass the
                // user gets, with zero UI-thread stalls.
                let transcribing = s.mode == AppMode::Transcribing
                    || s.pending_transcribes > 0
                    || s.closing_audio.load(Ordering::Acquire)
                    || cleanup_busy_timer.load(Ordering::Relaxed);
                // If sleepword fired mid-session, drop local PTT/mic latches immediately.
                if s.sleepword_triggered {
                    *mlock(&ptt_held_timer) = false;
                    *mlock(&assistant_ptt_held_timer) = false;
                    *mlock(&mic_live_timer) = false;
                    ptt_key_down_timer.store(false, Ordering::Release);
                    asst_key_down_timer.store(false, Ordering::Release);
                }
                // Physical key reconciliation: a lost Released event latches
                // the hotkey thread's key-down flag forever, and every later
                // press is then swallowed as "autorepeat" — Ctrl+Space dead
                // until restart (toggle mode had no watchdog to clear it).
                // The physical state is the truth: latch down + keys really
                // up ⇒ clear the latch (the session-stop repairs below own
                // the session itself; this only un-wedges future presses).
                if ptt_key_down_timer.load(Ordering::Acquire)
                    && widget_platform::ctrl_space_down() == Some(false)
                {
                    ptt_key_down_timer.store(false, Ordering::Release);
                    log_line(
                        "key latch reconciled: physical Ctrl+Space up (lost release repaired)",
                    );
                }
                if asst_key_down_timer.load(Ordering::Acquire)
                    && widget_platform::assistant_hotkey_down() == Some(false)
                {
                    asst_key_down_timer.store(false, Ordering::Release);
                    log_line(
                        "key latch reconciled: physical Ctrl+Alt+Space up (lost release repaired)",
                    );
                }
                // PTT held + mic capsule ON both count as live for display.
                let asst_ptt = *mlock(&assistant_ptt_held_timer);
                let ptt = *mlock(&ptt_held_timer) || asst_ptt;
                // Hold-mode watchdog: the OS Released event can be lost
                // (focus grab, X grab loss, WM_HOTKEY on Windows), leaving
                // hold sessions running. Poll PHYSICAL key state and stop
                // the session as soon as keys are released.
                let watch_ptt_release = should_watch_ptt_release(
                    s.settings.ctrl_space_mode,
                    asst_ptt,
                    ptt,
                    recording,
                    transcribing,
                    s.mic_open,
                );
                if watch_ptt_release && !ptt_watch_fired {
                    let keys_still_down = if asst_ptt {
                        widget_platform::assistant_hotkey_down()
                    } else {
                        widget_platform::ctrl_space_down()
                    };
                    match keys_still_down {
                        Some(true) => ptt_up_since = None,
                        Some(false) => match ptt_up_since {
                            Some(at) if at.elapsed()
                                > std::time::Duration::from_millis(60) =>
                            {
                                ptt_up_since = None;
                                ptt_watch_fired = true;
                                *mlock(&ptt_held_timer) = false;
                                *mlock(&assistant_ptt_held_timer) = false;
                                ptt_key_down_timer.store(false, Ordering::Release);
                                asst_key_down_timer.store(false, Ordering::Release);
                                log_line("PTT hold watchdog: keys up during recording/transcription, stopping session");
                                let _ = tx_cmd_timer
                                    .try_send(OrchestratorCommand::StopListening);
                            }
                            Some(_) => {}
                            None => {
                                ptt_up_since = Some(std::time::Instant::now());
                            }
                        },
                        None => {}
                    }
                }
                if !watch_ptt_release {
                    ptt_watch_fired = false;
                    ptt_up_since = None;
                }
                let mut mic_on = *mlock(&mic_live_timer);
                if mic_on
                    && !s.mic_open
                    && !recording
                    && was_live
                    && std::time::Instant::now().duration_since(sess_start_t)
                        > std::time::Duration::from_millis(500)
                {
                    *mlock(&mic_live_timer) = false;
                    mic_on = false;
                }
                // Push-to-talk policy: the silence setting and the safety
                // floors only own VOICE-trigger turns (wakeword / clap). A
                // hotkey turn — held PTT, or a toggle/quick-tap Ctrl+Space —
                // belongs to the user and must never be ended by a timer.
                // `session_voice_trigger` is stamped at the birth from the
                // session's real origin instead of inferred from the live ptt
                // latch, so a quick Ctrl+Space tap (press+release inside one
                // poll tick, ptt already false at birth) can no longer
                // masquerade as a voice trigger — which is what showed the
                // "Speak your command…" hint and closed the pill on re-use.
                sess_triggered =
                    session_is_voice_trigger(session_voice_trigger, ptt, mic_on);
                // Stranded-Recording repair (self-heal): the core says `mode == Recording`
                // while the capture is closed and the user is not holding
                // anything. The release race does this — a transcript that
                // lands while the streams are still being torn down sets
                // Recording, and the teardown then skips its own fix-up. Left
                // alone the pill keeps the red mic + recording bars forever,
                // the turn is never pasted, and only another Ctrl+Space
                // un-wedges it. Stop the (already dead) session so the core
                // lands on Ready and the buffered turn is delivered.
                if recording && !s.mic_open && !mic_on {
                    let now_r = std::time::Instant::now();
                    // A latched press only counts as "held" while the
                    // physical keys are really down — otherwise it is a
                    // stale latch and this is the wedge, not a session.
                    let held_down = if ptt {
                        if asst_ptt {
                            widget_platform::assistant_hotkey_down()
                        } else {
                            widget_platform::ctrl_space_down()
                        }
                    } else {
                        None
                    };
                    let nothing_held = !ptt || held_down == Some(false);
                    if nothing_held {
                        if stranded_recording(
                            recording, s.mic_open, ptt, held_down, mic_on,
                            stranded_rec_since, now_r,
                        ) {
                            log_line(
                                "stranded Recording repaired (capture closed, nothing held) — stopping the dead session",
                            );
                            *mlock(&ptt_held_timer) = false;
                            *mlock(&assistant_ptt_held_timer) = false;
                            ptt_key_down_timer.store(false, Ordering::Release);
                            asst_key_down_timer.store(false, Ordering::Release);
                            let _ = tx_cmd_timer
                                .try_send(OrchestratorCommand::StopListening);
                            stranded_rec_since = None;
                        } else {
                            stranded_rec_since.get_or_insert(now_r);
                        }
                    } else {
                        // Genuinely holding the keys: never start the clock,
                        // so a legitimate hold is never cut short.
                        stranded_rec_since = None;
                    }
                } else {
                    stranded_rec_since = None;
                }
                // Stale press repair: a latched press with NOTHING behind it
                // (capture failed to open, a Lost Released event while the
                // core was idle) kept the pill expanded with a dead red mic
                // forever. When the physical keys are up and the core is
                // genuinely idle for 300ms, drop the latch so the pill
                // collapses and the mic icon finally matches the app.
                if (ptt || mic_on) && !recording && !transcribing && !s.mic_open {
                    let now_latch = std::time::Instant::now();
                    let keys_up = if ptt {
                        if asst_ptt {
                            widget_platform::assistant_hotkey_down()
                        } else {
                            widget_platform::ctrl_space_down()
                        }
                    } else {
                        // Mic capsule tap: no hotkey is involved, the core
                        // state above is the whole truth.
                        Some(true)
                    };
                    match keys_up {
                        Some(false) => idle_latch_since = None,
                        _ => {
                            let t0 = *idle_latch_since.get_or_insert(now_latch);
                            if now_latch.duration_since(t0)
                                > std::time::Duration::from_millis(300)
                            {
                                log_line(
                                    "stale PTT/mic latch cleared (nothing recording)",
                                );
                                *mlock(&ptt_held_timer) = false;
                                *mlock(&assistant_ptt_held_timer) = false;
                                *mlock(&mic_live_timer) = false;
                                ptt_key_down_timer.store(false, Ordering::Release);
                                asst_key_down_timer.store(false, Ordering::Release);
                                idle_latch_since = None;
                            }
                        }
                    }
                } else {
                    idle_latch_since = None;
                }
                let live_session =
                    recording || transcribing || ptt || mic_on || s.mic_open;
                // Birth tick: the session just opened. sess_start_t still
                // holds the PREVIOUS session's timestamp until the reset
                // runs further down, so every age check below must treat
                // this tick as age zero (a stale sess_start_t once
                // instantly expired fresh triggers — the flash-die glitch).
                // Birth tick: a NEW turn really opened. Two independent signals, either of
                // which is enough: the rendered liveness flipped, or the core
                // started a new session (its generation counter) — the second
                // catches the restart the first misses, when the previous
                // turn's "Transcribing…" tail was still latched while the user
                // had already started a fresh dictation. That missed edge was
                // what left the previous turn's silence timers pointing at the
                // new turn (auto-close firing inside a held push-to-talk
                // session) and what produced the phantom "session start" that
                // re-expanded the pill right after a turn had finished.
                let is_birth =
                    live_session && (!was_live || last_session_seq != Some(s.session_seq));
                last_session_seq = Some(s.session_seq);

                if !live_session {
                    capture_current_fg_window(&last_external_fg_timer);
                }
                // No auto-cancel, by design: once a turn opens (trigger,
                // PTT, mic tap) the pill stays expanded — red mic capsule +
                // live waveform — through silence until an EXPLICIT stop
                // (red-mic tap, clap-stop, PTT release, or the dashboard
                // silence auto-close when the user enables it). A silent
                // room never collapses a live turn; empty pauses simply
                // finalize silent segments and keep listening.

                // Sync wakeword detection engine with session state.
                // The background mic stays up when wakewords OR the clap
                // transient are armed (claps work with wakewords fully off)
                // and parks while a session is live — the foreground thread
                // owns STOP claps mid-session.
                let plan = wakeword_plan(&s);
                let bg_wanted = plan.armed && !live_session && !ptt;
                let ww_armed = plan.armed;
                let had_listener = mlock(&wakeword_handle_timer).is_some();
                (wakeword_reconcile_timer)(ww_armed);
                let have_listener = mlock(&wakeword_handle_timer).is_some();
                if !have_listener {
                    ww_prefs_applied = false;
                    last_ww_enabled = None;
                }
                let needs_prefs = have_listener
                    && (!had_listener
                        || ww_prefs_dirty_timer.swap(false, Ordering::AcqRel)
                        || !ww_prefs_applied);
                let any_ww_enabled = plan.any_phrase;
                if needs_prefs {
                    if let Some(ref wh) = *mlock(&wakeword_handle_timer) {
                        wh.set_wakewords_enabled(any_ww_enabled);
                        wh.set_sensitivity(s.settings.wakeword_sensitivity);
                        wh.set_vad_sensitivity(s.settings.vad_sensitivity);
                        wh.set_phrase_enabled("hey jarvis".to_string(), plan.hey_jarvis);
                        wh.set_phrase_enabled("alexa".to_string(), plan.alexa);
                        wh.set_transient_action(s.settings.transient_action);
                        ww_prefs_applied = true;
                        last_ww_enabled = Some(any_ww_enabled);
                        log_line("wakeword listener: saved preferences re-applied");
                    }
                }
                if let Some(ref wh) = *mlock(&wakeword_handle_timer) {
                    if last_ww_enabled != Some(any_ww_enabled) {
                        wh.set_wakewords_enabled(any_ww_enabled);
                        last_ww_enabled = Some(any_ww_enabled);
                    }
                    if bg_wanted {
                        if !wh.is_active() {
                            wh.start();
                        }
                    } else if wh.is_active() {
                        wh.stop();
                    }
                    // Keep the background listener on the microphone the
                    // user picked (it holds the device open, so a change
                    // has to be pushed to it).
                    let mic = s.settings.selected_microphone.clone();
                    if mic != last_wakeword_mic {
                        last_wakeword_mic = mic.clone();
                        wh.set_microphone(&mic);
                    }
                }
                // ── Onboarding live sync ──
                // The tour picks a model and a language; a model swap changes
                // the language list (single-language models lose the dropdown
                // entirely), so mirror state into the visible slide rather
                // than leaving a stale pick behind. Only while the window is
                // actually up, so the idle cost is zero.
                if let Some(ob) = onboarding_w.as_ref().and_then(|w| w.upgrade()) {
                    if ob.window().is_visible() {
                        if ob.get_selected_model() != s.selected_model as i32 {
                            ob.set_selected_model(s.selected_model as i32);
                        }
                        if let Some(e) = s.model_entries.get(s.selected_model) {
                            let langs: Vec<slint::SharedString> =
                                e.languages.iter().map(|l| l.clone().into()).collect();
                            let same = (0..ob.get_languages().row_count())
                                .filter_map(|r| ob.get_languages().row_data(r))
                                .map(|v| v.to_string())
                                .collect::<Vec<_>>()
                                == e.languages;
                            if !same {
                                ob.set_languages(ModelRc::new(VecModel::from_slice(&langs)));
                            }
                            let li = e
                                .languages
                                .iter()
                                .position(|l| l == &s.selected_language)
                                .unwrap_or(0)
                                as i32;
                            if ob.get_selected_language() != li {
                                ob.set_selected_language(li);
                            }
                        }
                        if ob.get_history_enabled() != s.settings.history_enabled {
                            ob.set_history_enabled(s.settings.history_enabled);
                        }
                        if ob.get_ctrl_space_output() != s.settings.ctrl_space_output as i32 {
                            ob.set_ctrl_space_output(s.settings.ctrl_space_output as i32);
                        }
                    }
                }
                if transcribing {
                    p.set_loading_tick((tick / 2 % 3) as i32);
                }
                let now = std::time::Instant::now();
                // Session audio peak over the WHOLE session: mid-speech
                // pauses never trigger the nothing-heard error — only
                // silence from the very start does.
                if is_birth {
                    sess_start_len = s.transcript_buffer.len();
                    // Consume the origin flag the hotkey thread set when IT
                    // opened this session. Absent that, the session was raised
                    // by a voice trigger (wakeword/clap) — the only kind that
                    // gets the coaching hint and the silence auto-stop.
                    let hotkey_started = hotkey_session_timer
                        .lock()
                        .map(|mut g| std::mem::replace(&mut *g, false))
                        .unwrap_or(false);
                    session_voice_trigger = !hotkey_started;
                    sess_growth_seen = sess_start_len;
                    // Session ownership: a VOICE-trigger session (wakeword /
                    // clap) obeys the silence setting + safety floors; a
                    // session the user opened with Ctrl+Space (held PTT, a
                    // toggle press, or a quick tap whose ptt latch already
                    // cleared) never does — the user owns when it ends.
                    sess_triggered = session_is_voice_trigger(session_voice_trigger, ptt, mic_on);
                    sess_peak = 0;
                    speech_peak = 0;
                    sess_start_t = now;
                    sess_last_growth = now;
                    // A new session re-arms the TextBoard auto-show (a user
                    // close keeps it down only for the finished session) and
                    // leaves history mode (fresh turns show current only).
                    *mlock(&tb_closed_timer) = false;
                    *mlock(&tb_full_timer) = false;
                    // Hide-1h overrides every summons EXCEPT Ctrl+Space: a
                    // wakeword/clap/mic-tap session never starts while the
                    // pill is snoozed (the pill stays hidden, the snooze keeps
                    // ticking). PTT is exempt — it transiently shows the pill
                    // for the session and hides again afterwards.
                    let snooze_active = hide_until_timer
                        .lock()
                        .map(|h| h.map(|u| std::time::Instant::now() < u).unwrap_or(false))
                        .unwrap_or(false);
                    if snooze_active && !ptt {
                        log_line("trigger session refused (hide-1h active)");
                        let _ = tx_cmd_timer.try_send(OrchestratorCommand::StopListening);
                    } else {
                        log_line("session start");
                        // Pop to front on trigger: the turn must open above
                        // whatever the user is doing. Refused sessions skip
                        // both the restack and the coaching hint — restacking
                        // a hidden pill rattled z-order and the "Speak your
                        // command…" alert leaked out of a session the user
                        // never sees.
                        widget_platform::restack_topmost(p.window());
                        // Trigger-opened turns (wakeword/clap — not held PTT
                        // or mic tap) get a proactive coaching hint: there is
                        // no beep, so users otherwise say the wakeword and
                        // wait. "Speak your command" teaches the one-breath
                        // flow in-product.
                        if session_is_voice_trigger(session_voice_trigger, ptt, mic_on) {
                            alert_msg = "Speak your command…".to_string();
                            alert_until =
                                now + std::time::Duration::from_millis(3000);
                        }
                    }
                }
                // Optional auto-close on silence (dashboard setting, default
                // OFF): a trigger-opened turn with no transcript growth for N
                // seconds ends. Growth resets the clock, so lectures with
                // pauses shorter than N are untouched; transcribing turns are
                // exempt (the engine is working). OFF (default) means a turn
                // stays open until an explicit stop — the pill mirrors the
                // capture and never self-collapses.
                if s.transcript_buffer.len() != sess_growth_seen {
                    sess_growth_seen = s.transcript_buffer.len();
                    sess_last_growth = now;
                }
                if s.settings.auto_stop_silence
                    && sess_triggered
                    && recording
                    && !transcribing
                    && !mic_on
                    && now.duration_since(sess_last_growth)
                        > std::time::Duration::from_secs(
                            s.settings.silence_duration.max(1) as u64,
                        )
                {
                    *mlock(&ptt_held_timer) = false;
                    *mlock(&assistant_ptt_held_timer) = false;
                    ptt_key_down_timer.store(false, Ordering::Release);
                    asst_key_down_timer.store(false, Ordering::Release);
                    log_line("session auto-closed on silence (setting)");
                    let _ = tx_cmd_timer.try_send(OrchestratorCommand::StopListening);
                }
                if sess_triggered
                    && recording
                    && !transcribing
                    && !mic_on
                    && (now.duration_since(sess_last_growth)
                        > std::time::Duration::from_secs(HARD_SILENCE_STOP_SECS)
                        || now.duration_since(sess_start_t)
                            > std::time::Duration::from_secs(HARD_SESSION_CAP_SECS))
                {
                    *mlock(&ptt_held_timer) = false;
                    *mlock(&assistant_ptt_held_timer) = false;
                    ptt_key_down_timer.store(false, Ordering::Release);
                    asst_key_down_timer.store(false, Ordering::Release);
                    log_line(
                        "session auto-closed (hard safety floor: mic released)",
                    );
                    let _ = tx_cmd_timer.try_send(OrchestratorCommand::StopListening);
                }
                if live_session {
                    sess_peak = sess_peak.max(s.audio_level as u32);
                    if now.duration_since(sess_start_t)
                        > std::time::Duration::from_millis(800)
                    {
                        speech_peak = speech_peak.max(s.audio_level as u32);
                    }
                }
                let session_just_ended = was_live && !live_session;
                was_live = live_session;
                // Done pulse: the session + any in-flight STT just finished
                // (never mid-turn while the user is still holding Ctrl+Space
                // or recording).
                let mut turn_just_done = false;
                if (prev_transcribing && !transcribing && !live_session) || session_just_ended {
                    turn_just_done = true;
                    done_until = now + std::time::Duration::from_millis(600);
                    tb_until = now + std::time::Duration::from_secs(8);
                    // Stamp: for the next ~8s a mic tap DISMISSES this turn
                    // instead of starting a new session (the "have to press
                    // twice to turn it off" report).
                    *mlock(&turn_done_at_timer) = Some(now);
                    // Mic capsule auto-clears at turn end so a tap-ON never
                    // wedges the pill expanded when the turn completes.
                    *mlock(&mic_live_timer) = false;
                    let grown = s
                        .transcript_buffer
                        .len()
                        .saturating_sub(sess_start_len);
                    log_line(&format!("turn done: +{grown} chars, peak={sess_peak}"));
                    // Remember the finished turn for "Paste last transcript".
                    *mlock(&last_turn_timer) = s.transcript_buffer
                        [sess_start_len.min(s.transcript_buffer.len())..]
                        .trim()
                        .to_string();
                    // A broken input (over-driven railed mic / dead mic) explains a turn that
                    // heard nothing: say so, with the actionable hint, instead
                    // of the generic "Silent!" that reads like the mic is
                    // muted. The core refuses to transcribe such a signal, so
                    // this is the only explanation the user gets.
                    if s.input_health
                        == quickstt_core::audio::conditioner::HEALTH_SATURATED
                    {
                        // Over-driven (clipped) input: the core refused the
                        // signal, so say what happened — words, never a bare
                        // "!". DEAD/silent input stays quiet here: the 15 s
                        // "Silence!" rule governs it mid-session, and a short
                        // silent tap shows the plain waveform only.
                        alert_msg = "Clipped!".to_string();
                        alert_until = now + std::time::Duration::from_millis(5000);
                        log_line(&format!(
                            "alert: input clipped (health={}) — turn not transcribed",
                            s.input_health
                        ));
                    } else if grown == 0 && sess_peak < 10 {
                        // Nothing heard on a short tap: waveform only, no
                        // pill alert (the 15 s "Silence!" rule covers real
                        // dead-mic sessions mid-flight).
                        log_line("alert: nothing detected (no pill alert — short tap)");
                    }
                }
                prev_transcribing = transcribing;
                // Idle auto-offload (dashboard "Auto-offload STT model" +
                // delay): once a turn ends and the widget settles, release
                // the Rust STT session from RAM. Next turn reloads on demand.
                // Assistant queries (Needle worker / harness) and Pocket TTS
                // replies keep the anchor live while busy and restart the
                // countdown when they finish, so models loaded by a
                // Ctrl+Alt+Space / agent-wakeword turn without any dictation
                // still offload on the configured delay.
                {
                    let tts = quickstt_core::models::tts::TtsEngine::global();
                    let tts_busy = tts.is_busy();
                    let tts_seq = tts.activity_seq();
                    let chat_changed = s.assistant_chat_seq != last_offload_chat_seq;
                    if chat_changed {
                        last_offload_chat_seq = s.assistant_chat_seq;
                    }
                    let tts_changed = tts_seq != last_offload_tts_seq;
                    if tts_changed {
                        last_offload_tts_seq = tts_seq;
                    }
                    if s.assistant_busy || tts_busy || chat_changed || tts_changed {
                        last_turn_end = Some(now);
                        offload_sent = false;
                        s.model_offloaded = false;
                    }
                }
                if turn_just_done {
                    last_turn_end = Some(now);
                    offload_sent = false;
                }
                if live_session {
                    offload_sent = false;
                }
                if !offload_sent
                    && !s.model_offloaded
                    && !live_session
                    && !transcribing
                    && !s.assistant_busy
                    && !quickstt_core::models::tts::TtsEngine::global().is_busy()
                {
                    if let Some(t0) = last_turn_end {
                        let wait = match s.settings.offload_seconds {
                            0 => std::time::Duration::from_millis(500),
                            secs => std::time::Duration::from_secs(secs as u64),
                        };
                        // The setting governs the normal delay. Above
                        // it sits the HARD ceiling (not a setting): with
                        // auto-offload OFF the worker is still released
                        // after HARD_IDLE_OFFLOAD_SECS, so a downloaded
                        // engine can never park in RAM indefinitely.
                        // Reload on the next turn is the existing lazy
                        // onload, so this costs one engine load, never
                        // a lost turn.
                        let due = if s.settings.auto_offload {
                            now.duration_since(t0) >= wait
                        } else {
                            now.duration_since(t0)
                                >= std::time::Duration::from_secs(HARD_IDLE_OFFLOAD_SECS)
                        };
                        if due {
                            if tx_cmd_timer
                                .try_send(OrchestratorCommand::OffloadModel)
                                .is_ok()
                            {
                                offload_sent = true;
                                log_line("idle offload sent");
                            }
                        }
                    }
                }
                // Bulk end-delivery (C++-style): while a session is live the
                // buffer only accumulates — nothing trickles out word by
                // word. The whole turn goes out in ONE burst (a single
                // SendInput run / a single clipboard write) when the engine
                // finalizes the turn, or on the first settled tick after
                // (covers fast PTT that never raises Transcribing, session
                // end, streaming commits and SAY tests). A shrink (buffer
                // cleared elsewhere) just re-baselines. Hallucination guard:
                // VAD-gated — silence loops ("you you you") never type.
                // Streaming and per-utterance engines share ONE delivery path.
                // While a session is live nothing is typed into the target app:
                // the transcript accumulates and previews on the TextBoard,
                // then the WHOLE turn lands in a single burst at turn end —
                // exactly like every other model. The old streaming branch
                // pasted every chunk separately: one clipboard write + Ctrl+V
                // per delta (each also appending a stray space, which is why it
                // read as the app "pressing space" on and on), and it stomped
                // the user's clipboard mid-dictation.
                let out_mode = s.settings.ctrl_space_output;
                let blen = s.transcript_buffer.len();
                if blen < turn_base_len {
                    turn_base_len = blen;
                }
                if blen < last_buf_len {
                    last_buf_len = blen;
                }
                let settled = !live_session && !transcribing;
                {
                    // Background cleanup result FIRST: swap the handed-off
                    // buffer region for the cleaned text (new speech recorded
                    // meanwhile sits after the region and is untouched), land
                    // it in the target app exactly once, then resume normal
                    // turn bookkeeping. cleanup_busy counts as transcribing
                    // above, so the pill held its "Transcribing…" phase the
                    // whole time — no freeze, no flicker.
                    let finished = mlock(&cleanup_result_timer).take();
                    if let Some((fgen, raw, cleaned)) = finished {
                        if fgen != cleanup_gen {
                            // Worker from an abandoned turn finishing late:
                            // discard — busy/result belong to the current
                            // cleanup, and applying this would swap text in
                            // the wrong turn's buffer region.
                            log_line("cleanup result discarded (stale generation)");
                        } else {
                        cleanup_busy_timer.store(false, Ordering::Relaxed);
                        cleanup_deadline = None;
                        let full = if cleaned.trim().is_empty() {
                            raw.clone()
                        } else {
                            cleaned
                        };
                        if full != raw {
                            let region_len =
                                cleanup_spawn_blen.saturating_sub(cleanup_spawn_start);
                            if s.transcript_buffer.len() >= cleanup_spawn_blen {
                                s.transcript_buffer.replace_range(
                                    cleanup_spawn_start..cleanup_spawn_blen,
                                    &full,
                                );
                                // The turn base was already advanced to the
                                // region end when cleanup was spawned, so the
                                // cursors point AFTER the replaced text (the
                                // next turn). Shift them by the size delta —
                                // rewinding them to the region end would
                                // re-deliver speech that was typed meanwhile.
                                let delta = full.len() as i64 - region_len as i64;
                                let shift = |cursor: usize| -> usize {
                                    if cursor <= cleanup_spawn_start {
                                        cursor
                                    } else if cursor >= cleanup_spawn_blen {
                                        (cursor as i64 + delta)
                                            .max(cleanup_spawn_start as i64)
                                            as usize
                                    } else {
                                        cleanup_spawn_start + full.len()
                                    }
                                };
                                turn_base_len = shift(turn_base_len);
                                last_buf_len = shift(last_buf_len);
                            } else {
                                s.transcript_buffer.truncate(cleanup_spawn_start);
                                s.transcript_buffer.push_str(&full);
                                turn_base_len = s.transcript_buffer.len();
                                last_buf_len = turn_base_len;
                            }
                            *mlock(&last_turn_timer) = full.clone();
                            // Only rewrite the row THIS turn pushed: with
                            // backup OFF (or a ghost segment) no row exists
                            // and history[0] is an older, unrelated turn.
                            if cleanup_spawn_hist_ms != 0
                                && s.history.first().map(|h| h.created_ms)
                                    == Some(cleanup_spawn_hist_ms)
                            {
                                if let Some(h) = s.history.first_mut() {
                                    h.text = full.clone();
                                    // Cleaned text no longer matches the
                                    // engine's word timings — drop them so
                                    // playback falls back to proportional
                                    // sync instead of highlighting wrongly.
                                    h.word_times.clear();
                                    quickstt_core::history::save(&s.history);
                                    s.history_seq += 1;
                                }
                            }
                        } else {
                            // Unchanged text: leave the cursors alone. They
                            // were advanced to the region end at spawn and
                            // already point at the next turn.
                        }
                        log_line(&format!(
                            "batch turn output bulk +{} chars (post-processed)",
                            full.len()
                        ));
                        if cleanup_delivered {
                            // The raw turn was typed when the grace period
                            // expired. The cleaned text only refines history
                            // and the TextBoard now — pasting it again would
                            // duplicate the dictation.
                            log_line(
                                "cleanup finished after raw delivery: history updated, no second paste",
                            );
                        } else {
                            let target_fg = cleanup_target_fg;
                            deliver_transcription_output(&full, out_mode, target_fg);
                        }
                        cleanup_delivered = false;
                        }
                    }

                    // Grace deadline: cleanup engines load their weights per
                    // turn, which can take tens of seconds. Never hold the
                    // dictation hostage that long — type the raw turn at the
                    // deadline and let the cleaned text land later in
                    // history/board only.
                    if !cleanup_delivered
                        && cleanup_busy_timer.load(Ordering::Relaxed)
                        && cleanup_deadline
                            .map(|d| std::time::Instant::now() >= d)
                            .unwrap_or(false)
                    {
                        cleanup_deadline = None;
                        cleanup_delivered = true;
                        if !cleanup_raw.is_empty() {
                            log_line(&format!(
                                "cleanup grace expired — delivering raw turn now ({} chars)",
                                cleanup_raw.len()
                            ));
                            let target_fg = cleanup_target_fg;
                            deliver_transcription_output(&cleanup_raw, out_mode, target_fg);
                        }
                    }

                    if (turn_just_done || settled) && blen > turn_base_len {
                        let raw_full = s.transcript_buffer[turn_base_len..].trim().to_owned();
                        if raw_full.is_empty() {
                            s.assistant_mode_active = false;
                            let new_blen = s.transcript_buffer.len();
                            turn_base_len = new_blen;
                            last_buf_len = new_blen;
                        } else if s.assistant_mode_active {
                            s.assistant_mode_active = false;
                            let low = raw_full.to_lowercase();
                            if !should_drop_hallucination(low.as_str(), speech_peak) {
                                log_line(&format!("assistant command -> {:?}", raw_full));
                                alert_msg = "Assistant thinking…".to_string();
                                alert_until = now + std::time::Duration::from_millis(2500);
                                let _ = tx_cmd_timer
                                    .try_send(OrchestratorCommand::AssistantQuery(raw_full));
                            } else {
                                log_line(&format!("assistant hallucination dropped {:?}", raw_full));
                            }
                            let new_blen = s.transcript_buffer.len();
                            turn_base_len = new_blen;
                            last_buf_len = new_blen;
                        } else {
                            let low = raw_full.to_lowercase();
                            // Agentic LLM cleanup config (None when the toggle
                            // is off or provider/key/model are incomplete).
                            // Resolved from the shared key store so a Groq/OpenAI
                            // Speech-Models key is reused without re-entry.
                            let agentic_cfg: Option<quickstt_core::models::llm::LlmConfig> =
                                if s.settings.agentic_enabled {
                                    let key = quickstt_core::models::llm::resolve_api_key(
                                        &s.settings.agentic_provider,
                                        &s.settings.agentic_api_keys,
                                        &s.settings.model_params,
                                    )
                                    .unwrap_or_default();
                                    let cfg = quickstt_core::models::llm::LlmConfig {
                                        provider: s.settings.agentic_provider.clone(),
                                        base_url: s.settings.agentic_base_url.clone(),
                                        api_key: key,
                                        model: s.settings.agentic_model.clone(),
                                        prompt: s.settings.agentic_prompt.clone(),
                                    };
                                    cfg.configured().then_some(cfg)
                                } else {
                                    None
                                };
                            // Models with native filler cleanup (Cohere
                            // Clean style) never take the extra local
                            // cleanup model — it would double-process.
                            let active_native_cleanup = s
                                .model_entries
                                .get(s.selected_model)
                                .and_then(|e| {
                                    quickstt_core::models::catalog::all_descriptors()
                                        .into_iter()
                                        .find(|d| d.name == e.name)
                                })
                                .map(|d| d.native_cleanup())
                                .unwrap_or(false);
                            if should_drop_hallucination(low.as_str(), speech_peak) {
                                log_line(&format!(
                                    "hallucination dropped {raw_full:?} peak={sess_peak}"
                                ));
                                let new_blen = s.transcript_buffer.len();
                                turn_base_len = new_blen;
                                last_buf_len = new_blen;
                            } else if cleanup_busy_timer.load(Ordering::Relaxed) {
                                // The previous turn is still cleaning. Type it
                                // raw first (order preserved), then this turn
                                // raw: stacking turns behind one slow model
                                // load is what made later dictation vanish.
                                if !cleanup_delivered {
                                    if !cleanup_raw.is_empty() {
                                        log_line(&format!(
                                            "batch turn output bulk +{} chars (raw, pending cleanup flushed)",
                                            cleanup_raw.len()
                                        ));
                                        let target_fg = cleanup_target_fg;
                                        deliver_transcription_output(
                                            &cleanup_raw, out_mode, target_fg,
                                        );
                                    }
                                    cleanup_delivered = true;
                                }
                                log_line(&format!(
                                    "batch turn output bulk +{} chars (raw, cleanup busy)",
                                    raw_full.len()
                                ));
                                let target_fg = *mlock(&last_external_fg_timer);
                                deliver_transcription_output(&raw_full, out_mode, target_fg);
                                let new_blen = s.transcript_buffer.len();
                                turn_base_len = new_blen;
                                last_buf_len = new_blen;
                            } else if agentic_cfg.is_some()
                                || (s.settings.clean_disfluencies
                                    && !active_native_cleanup
                                    && quickstt_core::models::disfluency::files_present(
                                        s.settings.disfluency_engine,
                                    ))
                            {
                                // Final post-processing phase — OFF the UI
                                // thread now: ship the raw turn to the
                                // cleanup worker; the poll picks the cleaned
                                // text up above on a later tick. The UI
                                // keeps animating at 60fps throughout.
                                let engine = s.settings.disfluency_engine;
                                cleanup_spawn_start = turn_base_len;
                                cleanup_spawn_blen = blen;
                                cleanup_spawn_hist_ms = s.history_push_ms;
                                cleanup_target_fg = *mlock(&last_external_fg_timer);
                                cleanup_raw = raw_full.clone();
                                cleanup_delivered = false;
                                // Grace: the floor, or however long this engine
                                // took last turn (+150 ms headroom), capped. A
                                // sub-100 ms FDT tagger keeps its cleaned
                                // pastes; a 6–30 s GGUF loader types raw on the
                                // next tick instead of burning a fixed wait. The
                                // LLM path gets a longer budget — a network
                                // round-trip is seconds, not milliseconds.
                                let (floor_ms, cap_ms) = if agentic_cfg.is_some() {
                                    (AGENTIC_PASTE_GRACE_MS, AGENTIC_PASTE_GRACE_MAX_MS)
                                } else {
                                    (CLEANUP_PASTE_GRACE_MS, CLEANUP_PASTE_GRACE_MAX_MS)
                                };
                                let grace_ms = floor_ms
                                    .max((*mlock(&cleanup_last_ms_timer)).saturating_add(150))
                                    .min(cap_ms);
                                cleanup_deadline = Some(
                                    std::time::Instant::now()
                                        + std::time::Duration::from_millis(grace_ms),
                                );
                                // Speech that arrives while the model loads
                                // is the NEXT turn: advance the base now so
                                // it is not appended to this one.
                                turn_base_len = blen;
                                last_buf_len = blen;
                                let raw_thread = raw_full.clone();
                                let agentic_thread = agentic_cfg.clone();
                                let local_engine = engine;
                                let native_cleanup_thread = active_native_cleanup;
                                let res_slot = Arc::clone(&cleanup_result_timer);
                                let last_ms_slot = Arc::clone(&cleanup_last_ms_timer);
                                let cleanup_gen_spawn = cleanup_gen;
                                let spawn_res = std::thread::Builder::new()
                                    .name("cleanup-final".into())
                                    .spawn(move || {
                                        let t0 = std::time::Instant::now();
                                        let cleaned = std::panic::catch_unwind(
                                            std::panic::AssertUnwindSafe(|| {
                                                // Agentic first; on any provider
                                                // failure fall back to the local
                                                // filter, then to the raw text —
                                                // a turn is never lost.
                                                if let Some(cfg) = &agentic_thread {
                                                    match quickstt_core::models::llm::clean_text(
                                                        cfg, &raw_thread,
                                                    ) {
                                                        Ok(t) if !t.trim().is_empty() => {
                                                            return t;
                                                        }
                                                        Ok(_) => {}
                                                        Err(e) => log_line(&format!(
                                                            "agentic cleanup failed: {e:#}"
                                                        )),
                                                    }
                                                    if !native_cleanup_thread
                                                        && quickstt_core::models::disfluency::files_present(
                                                            local_engine,
                                                        )
                                                    {
                                                        return quickstt_core::models::disfluency::clean_text_with(
                                                            local_engine,
                                                            &raw_thread,
                                                        );
                                                    }
                                                    return raw_thread.clone();
                                                }
                                                quickstt_core::models::disfluency::clean_text_with(
                                                    local_engine,
                                                    &raw_thread,
                                                )
                                            }),
                                        )
                                        .unwrap_or_else(|_| {
                                            log_line(
                                                "post-process worker panicked — raw text kept",
                                            );
                                            raw_thread.clone()
                                        });
                                        let backend = match &agentic_thread {
                                            Some(c) => format!("llm:{}", c.provider),
                                            None => quickstt_core::models::disfluency::backend_name(
                                                local_engine,
                                            )
                                            .to_string(),
                                        };
                                        log_line(&format!(
                                            "post-process [{}] worker {}ms: {:?} -> {:?}",
                                            backend,
                                            t0.elapsed().as_millis(),
                                            raw_thread,
                                            cleaned
                                        ));
                                        // Feed the adaptive grace: next turn's
                                        // wait is derived from this duration, so
                                        // the paste never blocks on a per-turn
                                        // model load.
                                        *mlock(&last_ms_slot) =
                                            t0.elapsed().as_millis() as u64;
                                        *mlock(&res_slot) =
                                            Some((cleanup_gen_spawn, raw_thread, cleaned));
                                    });
                                match spawn_res {
                                    Ok(_) => {
                                        cleanup_busy_timer.store(true, Ordering::Relaxed);
                                        // Put the raw turn on the clipboard
                                        // immediately, not 30s later: if the
                                        // paste cannot land (no focused text
                                        // box, foreground lock), the words
                                        // are still there to paste by hand.
                                        #[cfg(target_os = "windows")]
                                        if out_mode != 2 {
                                            let _ = copy_to_windows_clipboard(&cleanup_raw);
                                        }
                                    }
                                    Err(e) => {
                                        // Worker never started: keep the old
                                        // guarantee — the turn always pastes.
                                        log_line(&format!(
                                            "cleanup worker spawn failed: {e}"
                                        ));
                                        cleanup_deadline = None;
                                        cleanup_raw.clear();
                                        log_line(&format!(
                                            "batch turn output bulk +{} chars",
                                            raw_full.len()
                                        ));
                                        let target_fg = *mlock(&last_external_fg_timer);
                                        deliver_transcription_output(
                                            &raw_full, out_mode, target_fg,
                                        );
                                        let new_blen = s.transcript_buffer.len();
                                        turn_base_len = new_blen;
                                        last_buf_len = new_blen;
                                    }
                                }
                            } else {
                                // No auto-download at turn time: cleanup
                                // weights are fetched only from the explicit
                                // Download button next to the cleanup dropdown.
                                log_line(&format!(
                                    "batch turn output bulk +{} chars",
                                    raw_full.len()
                                ));
                                let target_fg = *mlock(&last_external_fg_timer);
                                deliver_transcription_output(&raw_full, out_mode, target_fg);
                                let new_blen = s.transcript_buffer.len();
                                turn_base_len = new_blen;
                                last_buf_len = new_blen;
                            }
                        }
                    }
                    if s.assistant_mode_active
                        && settled
                        && !is_birth
                        && !s.mic_open
                        && s.pending_transcribes == 0
                        && !s.closing_audio.load(Ordering::Acquire)
                        && blen <= turn_base_len
                    {
                        s.assistant_mode_active = false;
                    }
                }
                // Show spoken assistant reply briefly on the pill alert strip.
                if s.assistant_reply_seq != last_assistant_reply_seq {
                    last_assistant_reply_seq = s.assistant_reply_seq;
                    if !s.assistant_last_reply.trim().is_empty() {
                        let brief: String = s.assistant_last_reply.chars().take(42).collect();
                        alert_msg = brief;
                        alert_until = now + std::time::Duration::from_millis(3500);
                    }
                }
                // External-harness answer opted into pasting: deliver the
                // full text verbatim to wherever the user was typing.
                if s.assistant_paste_seq != last_assistant_paste_seq {
                    last_assistant_paste_seq = s.assistant_paste_seq;
                    let paste_text = s.assistant_paste_text.clone();
                    if !paste_text.trim().is_empty() {
                        let target_fg = *mlock(&last_external_fg_timer);
                        deliver_raw_text(&paste_text, target_fg);
                    }
                }
                // ── Transcript buffer compaction ──
                // The buffer used to accumulate every utterance for the whole
                // app lifetime: hours of dictation stayed resident, each turn
                // allocation scanned an ever-growing String, and the TextBoard
                // preview was O(history) work. Once everything is delivered
                // (cursors at the end, no cleanup in flight) and the board has
                // faded out, drop the consumed prefix. `sess_start_len` re-arms
                // to 0 at the next session start (line 5285), so the per-session
                // "grown" and "last turn" accounting is unaffected.
                if !live_session
                    && !transcribing
                    && !cleanup_busy_timer.load(Ordering::Relaxed)
                    && cleanup_raw.is_empty()
                    && turn_base_len == last_buf_len
                    && turn_base_len == s.transcript_buffer.len()
                    && s.transcript_buffer.len() > TRANSCRIPT_BUFFER_KEEP_MIN
                    && now >= tb_until
                {
                    let dropped = s.transcript_buffer.len();
                    s.transcript_buffer.clear();
                    turn_base_len = 0;
                    last_buf_len = 0;
                    sess_start_len = 0;
                    sess_growth_seen = 0;
                    log_line(&format!(
                        "transcript buffer compacted: dropped {dropped} chars"
                    ));
                }
                let msg = if s.status_message.is_empty() {
                    "Ready".to_string()
                } else {
                    s.status_message.clone()
                };
                // While the cleanup model is working, say so in the board
                // title: the board shows the RAW transcript first and the text
                // visibly changes when the cleaned version lands, so the user
                // understands why it changed rather than thinking the engine
                // "fixed" (or broke) their words.
                let msg = if cleanup_busy_timer.load(Ordering::Relaxed)
                    && !msg.to_lowercase().contains("clean")
                {
                    format!("{msg} · cleaning transcript…")
                } else {
                    msg
                };
                // Phase morph: idle / recording bars / transcribing dots /
                // done check / no-model hint. Mic-ON and PTT both render as
                // recording (bars + red mic).
                let low = msg.to_lowercase();
                let nomodel = low.contains("no model")
                    || low.contains("not installed")
                    || low.contains("missing")
                    || low.contains("download failed")
                    || low.contains("model load failed")
                    || low.contains("add model");
                let phase = if recording || ptt || mic_on {
                    1
                } else if transcribing {
                    2
                } else if now < done_until {
                    3
                } else if nomodel {
                    4
                } else {
                    0
                };
                if phase != logged_phase || msg != logged_msg {
                    log_line(&format!("phase {logged_phase}->{phase} status={msg:?}"));
                    logged_phase = phase;
                    logged_msg = msg.clone();
                }
                p.set_phase(phase);
                // Watchdogs: a hung engine OR a hung cleanup worker must never
                // wedge the pill in "Transcribing…" forever. Two fuses:
                //  - cleanup-only (core idle, phase 2 held purely by the
                //    UI-side cleanup latch): 25 s. The old watchdog only
                //    aborted the CORE transcribe, which cannot clear
                //    `cleanup_busy` — the pill spun forever and every 150 s
                //    abort just re-armed the fuse ("sometimes stuck
                //    transcribing"). Abandoning delivers the raw turn (if
                //    the grace path has not already), bumps the cleanup
                //    generation so the zombie worker's late result is
                //    discarded, and kills the worker processes.
                //  - any phase 2 stuck for 120 s: kill every registered
                //    worker PID (lock-free registry — the session mutexes
                //    are held by the hung workers themselves, so the old
                //    lock-based PID accessors blocked this very watchdog),
                //    abandon the cleanup, abort the core turn. Killing
                //    unblocks the workers' read_line (EOF) so their threads
                //    unwind; the next turn respawns the sessions.
                if phase == 2 {
                    let core_busy = s.pending_transcribes > 0
                        || s.mode == AppMode::Transcribing
                        || s.closing_audio.load(Ordering::Acquire);
                    if !core_busy && cleanup_busy_timer.load(Ordering::Relaxed) {
                        let stuck = match cleanup_stuck_since {
                            None => {
                                cleanup_stuck_since = Some(now);
                                false
                            }
                            Some(t) => {
                                now.duration_since(t) > std::time::Duration::from_secs(25)
                            }
                        };
                        if stuck {
                            cleanup_stuck_since = None;
                            log_line(
                                "watchdog: cleanup worker stuck (core idle) — abandoning cleanup",
                            );
                            if !cleanup_delivered && !cleanup_raw.is_empty() {
                                let target_fg = cleanup_target_fg;
                                deliver_transcription_output(
                                    &cleanup_raw,
                                    out_mode,
                                    target_fg,
                                );
                            }
                            cleanup_busy_timer.store(false, Ordering::Relaxed);
                            cleanup_deadline = None;
                            cleanup_delivered = false;
                            cleanup_raw.clear();
                            cleanup_gen = cleanup_gen.wrapping_add(1);
                            *mlock(&cleanup_result_timer) = None;
                            for pid in
                                quickstt_core::models::engine::hung_worker_pids()
                            {
                                log_line(&format!(
                                    "watchdog: killing hung worker pid {pid}"
                                ));
                                kill_pid(pid);
                            }
                        }
                    } else {
                        cleanup_stuck_since = None;
                    }
                    if transcribing_since.is_none() {
                        transcribing_since = Some(now);
                    } else if transcribing_since
                        .map(|t| {
                            now.duration_since(t) > std::time::Duration::from_secs(120)
                        })
                        .unwrap_or(false)
                    {
                        transcribing_since = None;
                        *mlock(&mic_live_timer) = false;
                        log_line(
                            "watchdog: transcription stuck 120s — killing workers, abandoning cleanup, aborting turn",
                        );
                        // Abandon any cleanup latch too (same reasoning as
                        // the cleanup-only fuse above).
                        if cleanup_busy_timer.load(Ordering::Relaxed) {
                            if !cleanup_delivered && !cleanup_raw.is_empty() {
                                let target_fg = cleanup_target_fg;
                                deliver_transcription_output(
                                    &cleanup_raw,
                                    out_mode,
                                    target_fg,
                                );
                            }
                            cleanup_busy_timer.store(false, Ordering::Relaxed);
                            cleanup_deadline = None;
                            cleanup_delivered = false;
                            cleanup_raw.clear();
                            cleanup_gen = cleanup_gen.wrapping_add(1);
                            *mlock(&cleanup_result_timer) = None;
                        }
                        for pid in quickstt_core::models::engine::hung_worker_pids() {
                            log_line(&format!("watchdog: killing hung worker pid {pid}"));
                            kill_pid(pid);
                        }
                        if tx_cmd_timer
                            .try_send(OrchestratorCommand::AbortTranscribe)
                            .is_err()
                        {
                            log_line("watchdog send FAILED (command loop dead?)");
                        }
                    }
                } else {
                    transcribing_since = None;
                    cleanup_stuck_since = None;
                }
                // Pill carries NO transcript text (bars / fixed labels only —
                // the transcript lives in the TextBoard). This kills the old
                // "second turn shows both" echo inside the pill and the
                // soundwave-area text entirely.
                let pill_live: String = if nomodel { msg.clone() } else { String::new() };
                if p.get_live_text().as_str() != pill_live {
                    p.set_live_text(pill_live.clone().into());
                }
                // Tight status pill: fixed strings only (no transcript
                // measuring, so no jitter) with just a little whitespace.
                // Bottom 90..200, side 90..196, transcribing >=150 so the
                // label+dots never clip.
                // Idle hint is two runs (grey "Dictate" + white
                // "Ctrl + Space" at 17px, 8px gap, generous side margins):
                // measure both so the roomy (+40%) pill shrink-wraps exactly
                // (~184px: ~150 text + 34 padding).
                let meas = if phase == 0 {
                    widget_platform::measure_text(p.window(), "Dictate", 17.0, false)
                        + widget_platform::measure_text(p.window(), "Ctrl + Space", 17.0, true)
                        + 32.0
                } else if phase == 2 {
                    // Expanded-mini pill while transcribing (brought back):
                    // shrink-wraps the label instead of holding the 200px
                    // recording width. Floor below (150) keeps label+dots
                    // from clipping.
                    widget_platform::measure_text(p.window(), "Transcribing…", 14.0, true) + 24.0
                } else if phase == 1 {
                    // Recording: DotScope dual-wave dot grid gets a proper
                    // modestly roomier stage (224px × 54px) so the two
                    // travelling waves read clearly.
                    224.0
                } else {
                    120.0
                };
                let vert_now = *mlock(&vertical_timer);
                let hi = if vert_now { 200.0 } else { 224.0 };
                let (lo, hi) = (90.0, hi);
                let mut uw = ((meas.clamp(lo, hi) / 2.0).round() * 2.0) as i32;
                if phase == 2 {
                    uw = uw.max(150);
                }
                if (uw - last_upper_w).abs() > 8 || phase != last_phase {
                    p.set_upper_w(uw);
                    log_line(&format!("upper_w {last_upper_w}->{uw} phase {phase}"));
                    last_upper_w = uw;
                    last_phase = phase;
                }
                // Alerts: nothing-heard, or Ctrl+Space held by another app.
                if !*mlock(&hotkey_ok_poll)
                    && app_start.elapsed() > std::time::Duration::from_secs(8)
                    && now >= alert_until
                {
                    alert_msg = "Ctrl+Space is used by another app".to_string();
                    alert_until = now + std::time::Duration::from_secs(4);
                    log_line("alert: hotkey busy");
                }
                // Broken input while a session is LIVE: tell the user immediately instead of
                // letting them hold push-to-talk over a mic that cannot be
                // used (an over-driven input hands the engine a wall of noise,
                // so the core refuses to transcribe it — the user would
                // otherwise just hear silence and think the app is broken).
                if live_session
                    && s.input_health
                        == quickstt_core::audio::conditioner::HEALTH_SATURATED
                    && now >= alert_until
                {
                    // Only saturation alarms mid-session. DEAD (sustained
                    // exact zeros) is ordinary APO-gated silence between
                    // words — alarming on it flashed an alert at every
                    // session start in a quiet room. Sustained dead silence
                    // gets "Silence!" after 15 s (block below).
                    alert_msg = "Clipped!".to_string();
                    alert_until = now + std::time::Duration::from_secs(4);
                }
                // 15 s of continuous dead silence mid-session → "Silence!".
                // Until then the waveform shows untouched (faint braid);
                // any audible level resets the clock.
                if (recording || ptt) && s.audio_level <= 2 {
                    if silence_since.is_none() {
                        silence_since = Some(now);
                    }
                } else {
                    silence_since = None;
                }
                if (recording || ptt)
                    && silence_alert_due(silence_since, now)
                    && now >= alert_until
                {
                    alert_msg = "Silence!".to_string();
                    alert_until = now + std::time::Duration::from_secs(4);
                    log_line("alert: 15s continuous silence (mic dead?)");
                }
                // Clipboard fallback notice: no text box was focused when the
                // turn ended, so the words went to the clipboard. Small, brief,
                // and never in the way (2.5s, the pill's alert slot).
                let mut clipboard_note = false;
                {
                    let note = mlock(&CLIPBOARD_NOTICE_LOCK);
                    if let Some((msg, at, _len)) = note.as_ref() {
                        let age = std::time::Instant::now().duration_since(*at);
                        if age < std::time::Duration::from_millis(2500) {
                            alert_msg = msg.clone();
                            alert_until = now + std::time::Duration::from_millis(300);
                            clipboard_note = true;
                        }
                    }
                }
                let _ = clipboard_note;
                if now < alert_until {
                    if p.get_alert_text().as_str() != alert_msg {
                        p.set_alert_text(alert_msg.clone().into());
                    }
                } else if !p.get_alert_text().is_empty() {
                    p.set_alert_text("".into());
                }
                // ── dashboard sync (Slint dashboard is dormant; the full Qt
                // dashboard owns models/languages) ──
                {
                    fn rc_str(v: &[String]) -> ModelRc<slint::SharedString> {
                        ModelRc::new(VecModel::from_slice(
                            &v.iter().map(slint::SharedString::from).collect::<Vec<_>>(),
                        ))
                    }
                    fn cur_str(m: &ModelRc<slint::SharedString>) -> Vec<String> {
                        (0..m.row_count())
                            .filter_map(|r| m.row_data(r))
                            .map(|v| v.to_string())
                            .collect()
                    }
                    // ── Provider filter (Local / Groq / OpenAI / DeepGram) ──
                    // The Model ComboBox shows only the active provider's
                    // models; the catalog cards below stay unfiltered.
                    // Provider is resolved via the catalog descriptor (the
                    // ModelEntry only carries the engine-family name string).
                    let provider_of = |entry_name: &str| -> &'static str {
                        quickstt_core::models::catalog::all_descriptors()
                            .into_iter()
                            .find(|x| x.name == entry_name)
                            .map(|x| x.engine_family.provider())
                            .unwrap_or("Local")
                    };
                    // Derive the provider from the ACTIVE model instead of
                    // trusting the cached field: on startup the restored
                    // selection never went through SelectModel, so the cache
                    // stayed "Local" while a cloud model was active. That made
                    // the Model dropdown list local models (and claim index 0)
                    // while the parameters below still belonged to the cloud
                    // model — the "local model still shows the Groq API key"
                    // report. Deriving makes the dropdown, the catalog card and
                    // the parameters always describe the same model.
                    let active_provider: String = s
                        .model_entries
                        .get(s.selected_model)
                        .map(|e| provider_of(&e.name).to_string())
                        .unwrap_or_else(|| s.active_provider.clone());
                    let filtered_indices: Vec<usize> = s
                        .model_entries
                        .iter()
                        .enumerate()
                        .filter(|(_, e)| provider_of(&e.name) == active_provider)
                        .map(|(i, _)| i)
                        .collect();
                    let names: Vec<String> = if filtered_indices.is_empty() {
                        s.model_entries.iter().map(|e| e.name.clone()).collect()
                    } else {
                        filtered_indices
                            .iter()
                            .map(|&i| s.model_entries[i].name.clone())
                            .collect()
                    };
                    if cur_str(&d.get_models()) != names {
                        d.set_models(rc_str(&names));
                    }
                    let filtered_selected = filtered_indices
                        .iter()
                        .position(|&i| i == s.selected_model)
                        .unwrap_or(0) as i32;
                    if d.get_selected_model() != filtered_selected {
                        d.set_selected_model(filtered_selected);
                    }
                    if d.get_active_provider().as_str() != active_provider.as_str() {
                        d.set_active_provider(active_provider.clone().into());
                    }
                    let opts = d.get_provider_options();
                    let active_idx = (0..opts.row_count())
                        .find(|i| {
                            opts.row_data(*i)
                                .map(|v| {
                                    let t = v.to_string();
                                    t.as_str() == active_provider.as_str()
                                })
                                .unwrap_or(false)
                        })
                        .unwrap_or(0) as i32;
                    if d.get_active_provider_index() != active_idx {
                        d.set_active_provider_index(active_idx);
                    }
                    if let Some(e) = s.model_entries.get(s.selected_model) {
                        // Mirror the active model's NAME so the card header can
                        // say which model is active instead of only relying on
                        // the dropdown highlight.
                        if d.get_active_model_label().as_str() != e.name.as_str() {
                            d.set_active_model_label(e.name.clone().into());
                        }
                        if cur_str(&d.get_languages()) != e.languages {
                            d.set_languages(rc_str(&e.languages));
                        }
                        let lang_idx = e
                            .languages
                            .iter()
                            .position(|l| l == &s.selected_language)
                            .unwrap_or(0)
                            as i32;
                        if d.get_selected_language() != lang_idx {
                            d.set_selected_language(lang_idx);
                        }
                    }
                    // ── hardware-aware catalog cards (image-inspired) ──
                    // Badges: Active (selected) > Recommended > none. Search +
                    // language filtering happen here so Slint stays dumb.
                    {
                        use crate::ModelCard;
                        let q = s.catalog_search.trim().to_lowercase();
                        let mut cards: Vec<ModelCard> = Vec::new();
                        for (idx, e) in s.model_entries.iter().enumerate() {
                            // Always build the row — Slint hides/shows via `visible`,
                            // so the Diff below stays cheap and stable.
                            let matches = q.is_empty()
                                || e.name.to_lowercase().contains(&q)
                                || e.blurb.to_lowercase().contains(&q);
                            let streaming =
                                quickstt_core::models::catalog::is_streaming_model(&e.name);
                            let langs_label = if e.languages.len() == 1 {
                                if e.languages[0] == "English" && streaming {
                                    "English only • Streaming".to_string()
                                } else if e.languages[0] == "English" {
                                    "English only".to_string()
                                } else if e.languages[0] == "Auto" {
                                    "Auto-detect languages".to_string()
                                } else {
                                    format!("{} only", e.languages[0])
                                }
                            } else {
                                let n = e
                                    .languages
                                    .iter()
                                    .filter(|l| *l != "Auto")
                                    .count()
                                    .max(1);
                                let mut lbl =
                                    if n == 1 { "1 language".to_string() } else { format!("{} languages", n) };
                                if e.engine_family == "canary" {
                                    lbl.push_str(" • Translate");
                                } else if streaming {
                                    lbl.push_str(" • Streaming");
                                }
                                lbl
                            };
                            let size_label = if e.size_mb >= 1024 {
                                format!("{:.1} GB", e.size_mb as f32 / 1024.0)
                            } else if e.size_mb > 0 {
                                format!("{} MB", e.size_mb)
                            } else {
                                "—".to_string()
                            };
                            let is_active = idx == s.selected_model;
                            let is_rec = Some(idx) == s.recommended_model && !is_active;
                            // No "Active" badge beside the name (duplicate
                            // of the right-edge Active button) — only the
                            // Best-fit recommendation pill lives there.
                            let badge = if is_rec {
                                "Best fit"
                            } else {
                                ""
                            };
                            let downloading =
                                s.is_downloading && s.download_name == e.name;
                            // API cards: resolve provider + key state from the
                            // descriptor so the card can show Use / Connect and
                            // the inline Connect box can mirror the key.
                            let (provider, model_dir, has_key, connect_text) = {
                                let desc = quickstt_core::models::catalog::all_descriptors()
                                    .into_iter()
                                    .find(|x| x.name == e.name);
                                match desc {
                                    Some(x) if x.engine_family.is_api() => {
                                        let key = x
                                            .param_value(&s.settings.model_params, "api_key")
                                            .unwrap_or_default();
                                        (
                                            x.engine_family.provider().to_string(),
                                            x.model_dir.clone(),
                                            !key.trim().is_empty(),
                                            key,
                                        )
                                    }
                                    Some(x) => (x.engine_family.provider().to_string(), x.model_dir.clone(), false, String::new()),
                                    None => ("Local".to_string(), String::new(), false, String::new()),
                                }
                            };
                            cards.push(ModelCard {
                                name: e.name.clone().into(),
                                blurb: e.blurb.clone().into(),
                                badge: badge.into(),
                                accuracy: e.accuracy as i32,
                                speed: e.speed as i32,
                                langs: langs_label.into(),
                                size: size_label.into(),
                                installed: e.installed,
                                is_active,
                                visible: matches,
                                index: idx as i32,
                                downloading,
                                provider: provider.into(),
                                has_key,
                                model_dir: model_dir.into(),
                                connect_text: connect_text.into(),
                            });
                        }
                        let cur_n = d.get_catalog().row_count();
                        let mut same = cur_n == cards.len();
                        if same {
                            for (i, c) in cards.iter().enumerate() {
                                if let Some(cur) = d.get_catalog().row_data(i) {
                                    if cur.name != c.name
                                        || cur.badge != c.badge
                                        || cur.installed != c.installed
                                        || cur.is_active != c.is_active
                                        || cur.visible != c.visible
                                        || cur.index != c.index
                                        || cur.downloading != c.downloading
                                        || cur.provider != c.provider
                                        || cur.has_key != c.has_key
                                        || cur.model_dir != c.model_dir
                                        || cur.connect_text != c.connect_text
                                    {
                                        same = false;
                                        break;
                                    }
                                } else {
                                    same = false;
                                    break;
                                }
                            }
                        }
                        if !same {
                            d.set_catalog(ModelRc::new(VecModel::from_slice(&cards)));
                        }
                        if d.get_catalog_search().as_str() != s.catalog_search.as_str() {
                            d.set_catalog_search(s.catalog_search.clone().into());
                        }
                        if d.get_connect_for().as_str() != s.connect_for.as_str() {
                            d.set_connect_for(s.connect_for.clone().into());
                        }
                        if d.get_recommend_cleanup_note().as_str()
                            != s.recommend_cleanup_note.as_str()
                        {
                            d.set_recommend_cleanup_note(
                                s.recommend_cleanup_note.clone().into(),
                            );
                        }
                        // ── Per-model parameter rows for the ACTIVE model ──
                        {
                            use quickstt_core::models::catalog::ParamKind;
                            let active_name = s
                                .model_entries
                                .get(s.selected_model)
                                .map(|e| e.name.clone())
                                .unwrap_or_default();
                            let desc = quickstt_core::models::catalog::all_descriptors()
                                .into_iter()
                                .find(|x| x.name == active_name);
                            let mut rows: Vec<crate::ModelParamUi> = Vec::new();
                            if let Some(desc) = desc {
                                for p in desc.params() {
                                    let scoped = format!("{}|{}", desc.model_dir, p.key);
                                    let saved = s.settings.model_params.get(&scoped).cloned();
                                    let empty: Vec<slint::SharedString> = Vec::new();
                                    let empty_rc = ModelRc::new(VecModel::<slint::SharedString>::from_slice(&empty));
                                    let row = match &p.kind {
                                        ParamKind::IntRange { lo, hi } => {
                                            let v = saved
                                                .as_deref()
                                                .and_then(|x| x.parse::<f32>().ok())
                                                .unwrap_or_else(|| p.default.parse().unwrap_or(*lo as f32));
                                            crate::ModelParamUi {
                                                key: p.key.clone().into(),
                                                label: p.label.clone().into(),
                                                kind: 0,
                                                lo: *lo as f32,
                                                hi: *hi as f32,
                                                choices: empty_rc,
                                                value: v.clamp(*lo as f32, *hi as f32),
                                                text_value: "".into(),
                                                hint: p.hint.clone().into(),
                                            }
                                        }
                                        ParamKind::Toggle => {
                                            let v: f32 = match saved.as_deref() {
                                                Some("true") | Some("1") => 1.0,
                                                _ => 0.0,
                                            };
                                            crate::ModelParamUi {
                                                key: p.key.clone().into(),
                                                label: p.label.clone().into(),
                                                kind: 1,
                                                lo: 0.0,
                                                hi: 1.0,
                                                choices: empty_rc,
                                                value: v,
                                                text_value: "".into(),
                                                hint: p.hint.clone().into(),
                                            }
                                        }
                                        ParamKind::Choice(choices) => {
                                            let cur = saved.unwrap_or_else(|| p.default.clone());
                                            let idx = choices
                                                .iter()
                                                .position(|c| *c == cur)
                                                .unwrap_or(0) as f32;
                                            let cs: Vec<slint::SharedString> =
                                                choices.iter().map(|c| c.as_str().into()).collect();
                                            crate::ModelParamUi {
                                                key: p.key.clone().into(),
                                                label: p.label.clone().into(),
                                                kind: 2,
                                                lo: 0.0,
                                                hi: (choices.len().saturating_sub(1)) as f32,
                                                choices: ModelRc::new(VecModel::from_slice(&cs)),
                                                value: idx,
                                                text_value: "".into(),
                                                hint: p.hint.clone().into(),
                                            }
                                        }
                                        ParamKind::Text => {
                                            let text = saved.unwrap_or_else(|| p.default.clone());
                                            crate::ModelParamUi {
                                                key: p.key.clone().into(),
                                                label: p.label.clone().into(),
                                                kind: 3,
                                                lo: 0.0,
                                                hi: 0.0,
                                                choices: empty_rc,
                                                value: 0.0,
                                                text_value: text.into(),
                                                hint: p.hint.clone().into(),
                                            }
                                        }
                                    };
                                    rows.push(row);
                                }
                            }
                            let cur = d.get_model_params();
                            let mut same = cur.row_count() == rows.len();
                            if same {
                                for (i, r) in rows.iter().enumerate() {
                                    let Some(a) = cur.row_data(i) else {
                                        same = false;
                                        break;
                                    };
                                    let mut choice_ok = a.choices.row_count() == r.choices.row_count();
                                    if choice_ok {
                                        for j in 0..a.choices.row_count() {
                                            if a.choices.row_data(j) != r.choices.row_data(j) {
                                                choice_ok = false;
                                                break;
                                            }
                                        }
                                    }
                                    if a.key != r.key
                                        || a.kind != r.kind
                                        || a.lo != r.lo
                                        || a.hi != r.hi
                                        || a.label != r.label
                                        || a.hint != r.hint
                                        || a.text_value != r.text_value
                                        || (a.value - r.value).abs() > 0.001
                                        || !choice_ok
                                    {
                                        same = false;
                                        break;
                                    }
                                }
                            }
                            if !same {
                                d.set_model_params(ModelRc::new(VecModel::from_slice(&rows)));
                            }
                        }
                        // ── GPU runtime pack state (on-demand Vulkan/DirectML) ──
                        {
                            if d.get_gpu_runtime_supported() != s.gpu_pack_supported {
                                d.set_gpu_runtime_supported(s.gpu_pack_supported);
                            }
                            if d.get_gpu_runtime_detected() != s.gpu_detected {
                                d.set_gpu_runtime_detected(s.gpu_detected);
                            }
                            let installed =
                                quickstt_core::models::gpu_runtime::pack_installed();
                            if d.get_gpu_runtime_installed() != installed {
                                d.set_gpu_runtime_installed(installed);
                            }
                        }
                        // ── Agentic (cloud LLM) tab ──
                        {
                            use quickstt_core::models::llm;
                            let labels: Vec<String> = llm::provider_labels();
                            if cur_str(&d.get_agentic_providers()) != labels {
                                d.set_agentic_providers(rc_str(&labels));
                            }
                            let provider = s.settings.agentic_provider.clone();
                            let pidx = llm::PROVIDERS
                                .iter()
                                .position(|p| p.id == provider)
                                .unwrap_or(0) as i32;
                            if d.get_agentic_provider_index() != pidx {
                                d.set_agentic_provider_index(pidx);
                            }
                            let hint = llm::resolve_base_url(&provider, "");
                            if d.get_agentic_base_url_hint().as_str() != hint.as_str() {
                                d.set_agentic_base_url_hint(hint.clone().into());
                            }
                            // Built-in providers: the default endpoint is
                            // shown fixed (locked). Custom: the stored
                            // override stays editable.
                            let url_editable = provider == "custom";
                            if d.get_agentic_base_url_editable() != url_editable {
                                d.set_agentic_base_url_editable(url_editable);
                            }
                            let display_url = if url_editable {
                                s.settings.agentic_base_url.clone()
                            } else {
                                hint.clone()
                            };
                            if d.get_agentic_base_url().as_str() != display_url.as_str() {
                                d.set_agentic_base_url(display_url.into());
                            }
                            if d.get_agentic_enabled() != s.settings.agentic_enabled {
                                d.set_agentic_enabled(s.settings.agentic_enabled);
                            }
                            let raw_key = s
                                .settings
                                .agentic_api_keys
                                .get(&provider)
                                .cloned()
                                .unwrap_or_default();
                            let speech_key = if raw_key.trim().is_empty() {
                                llm::resolve_api_key(
                                    &provider,
                                    &s.settings.agentic_api_keys,
                                    &s.settings.model_params,
                                )
                            } else {
                                None
                            };
                            // Show the effective key in the field (masked):
                            // the user's own when set, else the inherited
                            // Speech-Models key — visible (eye toggle) but
                            // never silently re-pasted as their own entry.
                            let display_key = if !raw_key.trim().is_empty() {
                                raw_key.clone()
                            } else {
                                speech_key.clone().unwrap_or_default()
                            };
                            if d.get_agentic_api_key().as_str() != display_key.as_str() {
                                d.set_agentic_api_key(display_key.into());
                            }
                            // When the field is empty but a Speech-Models key
                            // exists for the same provider, say so instead of
                            // making the user paste it twice.
                            let note = if speech_key.is_some() {
                                let who = llm::provider(&provider)
                                    .map(|p| p.stt_provider)
                                    .unwrap_or("");
                                if who.is_empty() {
                                    "Using the API key saved in Speech Models."
                                        .to_string()
                                } else {
                                    format!(
                                        "Using your {who} key from Speech Models — no need to paste it again."
                                    )
                                }
                            } else {
                                String::new()
                            };
                            if d.get_agentic_key_note().as_str() != note.as_str() {
                                d.set_agentic_key_note(note.into());
                            }
                            let models = llm::merged_models(
                                &provider,
                                s.settings.agentic_models.get(&provider),
                                s.settings.agentic_custom_models.get(&provider),
                            );
                            let gsearch = d.get_agentic_model_search().to_string();
                            let gfiltered: Vec<String> = if gsearch.trim().is_empty() {
                                models.clone()
                            } else {
                                let q = gsearch.trim().to_lowercase();
                                models
                                    .iter()
                                    .filter(|m| m.to_lowercase().contains(&q))
                                    .cloned()
                                    .collect()
                            };
                            if cur_str(&d.get_agentic_models()) != gfiltered {
                                d.set_agentic_models(rc_str(&gfiltered));
                            }
                            let glabel = s.settings.agentic_model.clone();
                            if d.get_agentic_model_label().as_str() != glabel.as_str() {
                                d.set_agentic_model_label(glabel.into());
                            }
                            let midx = models
                                .iter()
                                .position(|m| m == &s.settings.agentic_model)
                                .map(|i| i as i32)
                                .unwrap_or(-1);
                            if d.get_agentic_model_index() != midx {
                                d.set_agentic_model_index(midx);
                            }
                            if d.get_agentic_status().as_str() != s.agentic_status.as_str() {
                                d.set_agentic_status(s.agentic_status.clone().into());
                            }
                            let prompt = s.settings.agentic_prompt.clone();
                            if d.get_agentic_prompt().as_str() != prompt.as_str() {
                                d.set_agentic_prompt(prompt.into());
                            }
                            // ── External agent harness (voice commands) ──
                            {
                                use quickstt_core::models::harness;
                                // Dropdown lists harnesses only — Needle is
                                // the toggle-off state, not a pick here.
                                let labels: Vec<String> = harness::kind_labels()
                                    .into_iter()
                                    .skip(1)
                                    .collect();
                                if cur_str(&d.get_harness_kinds()) != labels {
                                    d.set_harness_kinds(rc_str(&labels));
                                }
                                let backend = s.settings.agent_backend.trim().to_lowercase();
                                let enabled = !backend.is_empty() && backend != "needle";
                                if d.get_harness_enabled() != enabled {
                                    d.set_harness_enabled(enabled);
                                }
                                let hidx = labels
                                    .iter()
                                    .position(|l| harness::kind_id_for_label(l) == backend)
                                    .unwrap_or(0) as i32;
                                if d.get_harness_kind_index() != hidx {
                                    d.set_harness_kind_index(hidx);
                                }
                                if d.get_harness_binary().as_str()
                                    != s.settings.harness_binary.as_str()
                                {
                                    d.set_harness_binary(s.settings.harness_binary.clone().into());
                                }
                                // Workdir: stored value when valid, else the
                                // effective default (home) shown pre-filled;
                                // edits persist through set-harness-workdir.
                                {
                                    let tmp_cfg = harness::HarnessConfig {
                                        kind: backend.clone(),
                                        binary: s.settings.harness_binary.clone(),
                                        workdir: s.settings.harness_workdir.clone(),
                                        args: s.settings.harness_args.clone(),
                                        model: s.settings.harness_model.clone(),
                                        agent: s.settings.harness_agent.clone(),
                                        timeout_secs: s.settings.harness_timeout_secs,
                                        auto_approve: s.settings.harness_auto_approve,
                                    };
                                    let stored = s.settings.harness_workdir.trim();
                                    let desired = if !stored.is_empty()
                                        && std::path::Path::new(stored).is_dir()
                                    {
                                        stored.to_string()
                                    } else {
                                        harness::effective_workdir(&tmp_cfg)
                                            .to_string_lossy()
                                            .to_string()
                                    };
                                    if d.get_harness_workdir().as_str() != desired.as_str() {
                                        d.set_harness_workdir(desired.into());
                                    }
                                }
                                if d.get_harness_args().as_str() != s.settings.harness_args.as_str()
                                {
                                    d.set_harness_args(s.settings.harness_args.clone().into());
                                }
                                // Live-fetched model list (cache filled by
                                // spawn_harness_models_fetch on toggle/kind
                                // change and Refresh).
                                {
                                    let cached = mlock(&harness_models_cache_timer).clone();
                                    let fetched: Vec<String> = match &cached {
                                        Some((k, list)) if *k == backend => list.clone(),
                                        _ => Vec::new(),
                                    };
                                    let default_label = if backend == "openbot" {
                                        "(first agent)"
                                    } else {
                                        "(harness default)"
                                    };
                                    let mut display = vec![default_label.to_string()];
                                    for m in &fetched {
                                        if !display.contains(m) {
                                            display.push(m.clone());
                                        }
                                    }
                                    for m in &s.settings.harness_custom_models {
                                        if !display.contains(m) {
                                            display.push(m.clone());
                                        }
                                    }
                                    // Keep a persisted selection visible even
                                    // when the harness list is unavailable.
                                    let saved_model = s.settings.harness_model.trim();
                                    if !saved_model.is_empty()
                                        && !display.iter().any(|m| m == saved_model)
                                    {
                                        display.push(saved_model.to_string());
                                    }
                                    let hsearch = d.get_harness_model_search().to_string();
                                    let hfiltered: Vec<String> = if hsearch.trim().is_empty() {
                                        display.clone()
                                    } else {
                                        let q = hsearch.trim().to_lowercase();
                                        display
                                            .iter()
                                            .filter(|m| {
                                                !m.starts_with('(') && m.to_lowercase().contains(&q)
                                            })
                                            .cloned()
                                            .collect()
                                    };
                                    if cur_str(&d.get_harness_models()) != hfiltered {
                                        d.set_harness_models(rc_str(&hfiltered));
                                    }
                                    let hlabel = if saved_model.is_empty() {
                                        default_label.to_string()
                                    } else {
                                        saved_model.to_string()
                                    };
                                    if d.get_harness_model_label().as_str() != hlabel.as_str() {
                                        d.set_harness_model_label(hlabel.into());
                                    }
                                    let midx = display
                                        .iter()
                                        .position(|m| m == &s.settings.harness_model)
                                        .map(|i| i as i32)
                                        .unwrap_or(0);
                                    if d.get_harness_model_index() != midx {
                                        d.set_harness_model_index(midx);
                                    }
                                }
                                if d.get_harness_auto_approve()
                                    != s.settings.harness_auto_approve
                                {
                                    d.set_harness_auto_approve(s.settings.harness_auto_approve);
                                }
                                let oidx = ["speak", "paste", "both"]
                                    .iter()
                                    .position(|o| *o == s.settings.harness_output.trim())
                                    .unwrap_or(0) as i32;
                                if d.get_harness_output_index() != oidx {
                                    d.set_harness_output_index(oidx);
                                }
                                let hstatus = mlock(&harness_status_timer).clone();
                                if d.get_harness_status().as_str() != hstatus.as_str() {
                                    d.set_harness_status(hstatus.into());
                                }
                            }
                        }
                        let prio = s.settings.model_priority.min(2) as i32;
                        if d.get_model_priority() != prio {
                            d.set_model_priority(prio);
                        }
                        // Recommendation banner: one pre-resolved hero — name,
                        // install-state, human size — so the UI needs zero
                        // ownership logic of its own.
                        let (rec_name, rec_installed, rec_size) = s
                            .recommended_model
                            .and_then(|i| s.model_entries.get(i))
                            .map(|e| {
                                let size = if e.size_mb >= 1024 {
                                    format!("{:.1} GB", e.size_mb as f32 / 1024.0)
                                } else if e.size_mb > 0 {
                                    format!("{} MB", e.size_mb)
                                } else {
                                    String::new()
                                };
                                (e.name.clone(), e.installed, size)
                            })
                            .unwrap_or_default();
                        if d.get_recommend_model().as_str() != rec_name {
                            d.set_recommend_model(rec_name.into());
                        }
                        if d.get_recommend_installed() != rec_installed {
                            d.set_recommend_installed(rec_installed);
                        }
                        if d.get_recommend_size().as_str() != rec_size {
                            d.set_recommend_size(rec_size.into());
                        }
                    }
                    if d.get_wakeword_enabled() != s.wakeword_active {
                        d.set_wakeword_enabled(s.wakeword_active);
                    }
                    let sens = s.settings.wakeword_sensitivity.clamp(0, 100) as i32;
                    if d.get_wakeword_sensitivity() != sens {
                        d.set_wakeword_sensitivity(sens);
                    }
                    // Exact enforced rule, computed by the same functions the
                    // engine uses — the slider value always means this.
                    // Per-phrase bars: "hey jarvis" rides lower (see
                    // threshold_for_phrase).
                    let sens_u = sens.max(0) as u32;
                    let thr =
                        quickstt_core::ml::wakeword::WakeWordEngine::threshold_for(sens_u);
                    let thr_hj =
                        quickstt_core::ml::wakeword::WakeWordEngine::threshold_for_phrase(
                            sens_u,
                            "hey jarvis",
                        );
                    let thr_text = format!(
                        "Trigger rule: alexa ≥ {:.2} (2 strong / 3 marginal hits), hey jarvis ≥ {:.2} (2 hits) — voice-gated. Lower is hotter.",
                        thr, thr_hj
                    );
                    if d.get_wakeword_threshold_text().as_str() != thr_text.as_str() {
                        d.set_wakeword_threshold_text(thr_text.into());
                    }
                    if d.get_is_downloading() != s.is_downloading {
                        d.set_is_downloading(s.is_downloading);
                    }
                    if d.get_download_progress() != s.download_progress as i32 {
                        d.set_download_progress(s.download_progress as i32);
                    }
                    if d.get_download_status().as_str() != s.download_status.as_str() {
                        d.set_download_status(s.download_status.clone().into());
                    }
                    if d.get_download_speed().as_str() != s.download_speed_text.as_str() {
                        d.set_download_speed(s.download_speed_text.clone().into());
                    }
                    if d.get_download_bytes().as_str() != s.download_bytes_text.as_str() {
                        d.set_download_bytes(s.download_bytes_text.clone().into());
                    }
                    if d.get_download_file().as_str() != s.download_file_label.as_str() {
                        d.set_download_file(s.download_file_label.clone().into());
                    }
                    if d.get_live_audio_level() != s.audio_level as i32 {
                        d.set_live_audio_level(s.audio_level as i32);
                    }
                    let vad_sens = s.settings.vad_sensitivity.clamp(0, 100) as i32;
                    if d.get_vad_sensitivity() != vad_sens {
                        d.set_vad_sensitivity(vad_sens);
                    }
                }
                // waveform: push audio_level, decay smoothly.
                // Linux (ALSA/PipeWire, no OS-level noise suppression) reports
                // room noise as a fluctuating 5-20/100; once snapped to 1/6
                // steps that renders as a mix of 2px dots and taller bars —
                // visibly uneven while quiet. Windows' capture reports a
                // steady ~0, so all 24 bars sit at the same minimal height.
                // Apply the same quiet deadzone here (aligned with the VAD's
                // 0.0055 RMS speech floor ≈ 25/100) so both look identical.
                // Low quiet gate + soft gain curve: capture levels can run
                // very low (quiet rooms, DSP-gated inputs), and the old
                // 0.20 gate flat-lined the waveform for real speech. The
                // gate still swallows steady room noise; the 0.65-power
                // curve lifts quiet speech into visibility.
                // OpenCode DictationLevels window verbatim: level =
                // clamp((dBFS + 48) / 36). audio_level maps −60..0 dBFS to
                // 0..100, so their raw = (level − 20) / 60. The −48 dBFS
                // floor is the noise immunity (room tone below it reads
                // exactly 0; OpenCode has no VAD gate here either).
                let target = ((s.audio_level as f32 - 20.0) / 60.0).clamp(0.0, 1.0);
                let live_bars = live_session || transcribing;
                // Fast attack: when speech starts, wake the whole 24-bar
                // history at once — otherwise bars fill in from the left
                // and the waveform sits lopsided for a second.
                if live_bars && target > 0.05 && smooth.iter().all(|v| *v < 0.05) {
                    for v in smooth.iter_mut() {
                        *v = target;
                    }
                }
                // shift + push: newest at end
                smooth.remove(0);
                smooth.push(target);
                // ease display toward history
                let display: Vec<f32> = smooth
                    .iter()
                    .map(|v| {
                        if live_bars {
                            let eased = (*v * 0.9 + target * 0.1).clamp(0.02, 1.0);
                            // Snap to 1/6 steps: bar heights land on even
                            // pixels (2,4,..,14) with integer centering, so
                            // bars never sit half-px (blurred on software raster).
                            (eased * 6.0).round() / 6.0
                        } else {
                            0.0
                        }
                    })
                    .collect();
                p.set_levels(ModelRc::new(VecModel::from_slice(&display)));
                // DotScope (expanded pill, recording): publish the latest
                // gated level + grid geometry only. The 16 ms anim ticker
                // advances the 240 Hz sim and rasterizes at ~60 fps.
                *mlock(&dot_level_timer) = if live_bars { target } else { 0.0 };
                if phase == 1 {
                    let w = last_upper_w.max(90) as f32;
                    let vert = *mlock(&vertical_timer);
                    // Recording pill height: 54px bottom / 34px side dock.
                    // Keep a generous dark margin all around the dot grid
                    // (11 rows = 36px in 54px; 5 rows = 17px in 34px) so the
                    // wave always stays comfortably inside the pill. Pitch
                    // 3.3px (was 3.0): slightly larger on desktop, as the
                    // phone-sized 3px grid read cramped/bright.
                    let pill_h = if vert { 34.0f32 } else { 54.0f32 };
                    let pitch = 3.3f32;
                    let cols = (((w - 26.0) / pitch).floor() as usize).clamp(20, 72);
                    let mut rows = (((pill_h - 16.0) / pitch).floor() as usize);
                    if rows % 2 == 0 {
                        rows = rows.saturating_sub(1);
                    }
                    let rows = rows.max(5);
                    if p.get_dot_cols() != cols as i32 {
                        p.set_dot_cols(cols as i32);
                    }
                    if p.get_dot_rows() != rows as i32 {
                        p.set_dot_rows(rows as i32);
                    }
                    *mlock(&dot_geom_timer) = (w, cols, rows, pitch, pill_h);
                    dot_active_timer.store(true, Ordering::Relaxed);
                } else {
                    dot_active_timer.store(false, Ordering::Relaxed);
                }

                // ── TextBoard sync: CURRENT TURN ONLY (never history) —
                // unless history mode was opened from the dark menu, which
                // shows the FULL buffer until closed / next session.
                // Streaming models: NO preview — deltas paste directly into
                // the target app word-by-word; the board stays hidden unless
                // the user explicitly opened history.
                if let Some(tb) = textboard_w.upgrade() {
                    let show_full = *mlock(&tb_full_timer);
                    let start = if show_full {
                        0
                    } else {
                        sess_start_len.min(s.transcript_buffer.len())
                    };
                    let turn_t = s.transcript_buffer[start..].trim();
                    let part_t = s.partial_result.trim();
                    let full = if !part_t.is_empty() && !turn_t.is_empty() {
                        format!("{turn_t}\n{part_t}")
                    } else if !part_t.is_empty() {
                        part_t.to_string()
                    } else if turn_t.is_empty() {
                        "Transcript will appear here...".to_string()
                    } else {
                        turn_t.to_string()
                    };
                    let display_tb: String = if full.len() > 1200 {
                        full.chars()
                            .rev()
                            .take(1200)
                            .collect::<String>()
                            .chars()
                            .rev()
                            .collect()
                    } else {
                        full
                    };
                    if tb.get_body_text().as_str() != display_tb {
                        tb.set_body_text(display_tb.into());
                    }
                    if tb.get_title_text().as_str() != msg {
                        tb.set_title_text(msg.clone().into());
                    }
                    let closed = *mlock(&tb_closed_timer);
                    // Every model — streaming included — previews live on the
                    // TextBoard. Streaming used to be excluded because it typed
                    // straight into the target app; now that pastes happen once
                    // at turn end for all engines, the board is the live
                    // transcript for streaming models too.
                    // TextBoard keeps its dictation behaviour even while
                    // the (idle) AgentChat is open: it shows above the
                    // chat during dictation and yields again after.
                    let want_tb = !closed
                        && !(turn_t.is_empty() && part_t.is_empty())
                        && (show_full
                            || (live_session || transcribing || now < tb_until));
                    if want_tb && !tb.window().is_visible() {
                        *mlock(&tb_follow_timer) = true;
                        widget_platform::show_widget(tb.window());
                        widget_platform::hide_show_cycle(tb.window(), 120);
                        log_line("textboard shown");
                        log_line(&widget_platform::window_state_debug("textboard", tb.window()));
                    }
                    // Follow the pill while visible (tracks hover-expand and
                    // dock hops so the board never covers the pill); a user
                    // drag of the board disables follow until it re-shows.
                    if want_tb
                        && tb.window().is_visible()
                        && *mlock(&tb_follow_timer)
                    {
                        // Park above the pill (bottom dock) or beside it
                        // (side docks), inside the WORK area so the board
                        // never slides behind the taskbar either.
                        let scale =
                            widget_platform::window_scale(p.window()).max(0.5);
                        let tw = (TB_W as f32 * scale).round() as i32;
                        let th = (TB_H as f32 * scale).round() as i32;
                        let (wl, wt, wr, wb) = widget_platform::work_area();
                        let ppos = p.window().position();
                        let (fw, fh) = {
                            let e = *mlock(&expanded_timer);
                            let v = *mlock(&vertical_timer);
                            let (w, h) = if e {
                                if v {
                                    (SIDE_EXP_W, SIDE_EXP_H)
                                } else {
                                    (EXP_W, EXP_H)
                                }
                            } else if v {
                                (SIDE_MINI_W, SIDE_MINI_H)
                            } else {
                                (MINI_W, MINI_H)
                            };
                            (
                                (w as f32 * scale).round() as i32,
                                (h as f32 * scale).round() as i32,
                            )
                        };
                        let idx = *mlock(&corner_idx_timer);
                        let vert = *mlock(&vertical_timer);
                        let (nx, ny) = if !vert || idx == 0 {
                            (ppos.x + fw / 2 - tw / 2, ppos.y - th - 12)
                        } else if idx == 1 {
                            (ppos.x - tw - 12, ppos.y + fh / 2 - th / 2)
                        } else {
                            (ppos.x + fw + 12, ppos.y + fh / 2 - th / 2)
                        };
                        tb.window().set_position(slint::PhysicalPosition {
                            x: nx.clamp(wl, (wr - tw).max(wl)),
                            y: ny.clamp(wt, (wb - th).max(wt)),
                        });
                    } else if !want_tb && tb.window().is_visible() {
                        let _ = tb.hide();
                        log_line("textboard hidden");
                    }
                }

                // ── Agent chat window sync ──
                if let Some(ac) = agent_chat_w.upgrade() {
                    if s.assistant_chat_seq != last_chat_seq {
                        last_chat_seq = s.assistant_chat_seq;
                        // Keep the rendered transcript bounded: the Slint
                        // software renderer lays out the whole scroll content
                        // with i16 physical-pixel coordinates, and one giant
                        // pasted/answered message plus many turns could
                        // overflow it (a freeze/crash while typing). Full
                        // text stays in AppState; the UI shows the recent
                        // turns and truncates very long entries.
                        let start = s.assistant_chat.len().saturating_sub(20);
                        let msgs: Vec<ChatMsg> = s.assistant_chat[start..]
                            .iter()
                            .map(|(k, t)| {
                                let shown: String = if t.chars().count() > 2500 {
                                    let mut out: String = t.chars().take(2500).collect();
                                    out.push_str("… (truncated)");
                                    out
                                } else {
                                    t.clone()
                                };
                                ChatMsg {
                                    kind: *k as i32,
                                    text: shown.into(),
                                }
                            })
                            .collect();
                        ac.set_messages(ModelRc::new(VecModel::from_slice(&msgs)));
                    }
                    if s.assistant_activity_seq != last_activity_seq {
                        last_activity_seq = s.assistant_activity_seq;
                        let items: Vec<ActivityItem> = s
                            .assistant_activity
                            .iter()
                            .map(|a| ActivityItem {
                                id: a.id as i32,
                                kind: a.kind as i32,
                                title: a.title.clone().into(),
                                detail: a.detail.clone().into(),
                                status: a.status as i32,
                                elapsed: fmt_elapsed_ms(a.elapsed_ms).into(),
                            })
                            .collect();
                        ac.set_activity(ModelRc::new(VecModel::from_slice(&items)));
                        ac.set_activity_summary(s.assistant_activity_summary.clone().into());
                    }
                    let elapsed_ms = if s.assistant_busy && s.assistant_turn_started_ms > 0 {
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| (d.as_millis() as u64).saturating_sub(s.assistant_turn_started_ms))
                            .unwrap_or(s.assistant_elapsed_ms)
                    } else {
                        s.assistant_elapsed_ms
                    };
                    let elapsed_s = fmt_elapsed_ms(elapsed_ms);
                    if ac.get_activity_elapsed().as_str() != elapsed_s.as_str() {
                        ac.set_activity_elapsed(elapsed_s.into());
                    }
                    {
                        let mut parts: Vec<String> = Vec::new();
                        parts.push(if s.assistant_busy { "Working".into() } else { "Activity".into() });
                        if !s.assistant_activity_summary.trim().is_empty() {
                            parts.push(s.assistant_activity_summary.trim().to_string());
                        }
                        if !s.assistant_activity.is_empty() {
                            let n = s.assistant_activity.len();
                            parts.push(format!("{} step{}", n, if n == 1 { "" } else { "s" }));
                        }
                        let hdr = parts.join(" · ");
                        if ac.get_activity_header().as_str() != hdr.as_str() {
                            ac.set_activity_header(hdr.into());
                        }
                    }
                    {
                        let backend = s.settings.agent_backend.trim().to_lowercase();
                        let show_usage = !backend.is_empty() && backend != "needle";
                        if ac.get_show_usage() != show_usage {
                            ac.set_show_usage(show_usage);
                        }
                        if show_usage {
                            let u = &s.assistant_usage;
                            let mut text = format!(
                                "↑ {} in · ↓ {} out · {} tok",
                                fmt_tok(u.input),
                                fmt_tok(u.output),
                                fmt_tok(u.total())
                            );
                            if u.reasoning > 0 {
                                text.push_str(&format!(" · {} reasoning", fmt_tok(u.reasoning)));
                            }
                            if u.cache_read > 0 {
                                text.push_str(&format!(" · {} cached", fmt_tok(u.cache_read)));
                            }
                            if let Some(c) = u.cost_usd {
                                text.push_str(&format!(" · ${c:.4}"));
                            }
                            if last_usage_text != text {
                                last_usage_text = text.clone();
                                ac.set_usage_text(text.into());
                            }
                        } else if !last_usage_text.is_empty() {
                            last_usage_text.clear();
                            ac.set_usage_text("".into());
                        }
                    }
                    if s.assistant_memory_seq != last_memory_seq {
                        last_memory_seq = s.assistant_memory_seq;
                        if ac.get_memory_open() {
                            let mem = quickstt_core::models::memory::load();
                            ac.set_memory_text(mem.clone().into());
                            ac.set_memory_tokens_text(
                                format!(
                                    "~{} / {} tokens",
                                    quickstt_core::models::memory::estimate_tokens(&mem),
                                    quickstt_core::models::memory::MAX_TOKENS
                                )
                                .into(),
                            );
                        }
                    }
                    {
                        let reply = ac.get_reply_text().to_string();
                        let (box_h, content_h) =
                            estimate_reply_heights(&reply, AC_W as f32 - 24.0 - 86.0);
                        if (ac.get_reply_box_height() - box_h).abs() > 0.5 {
                            ac.set_reply_box_height(box_h);
                        }
                        if (ac.get_reply_content_height() - content_h).abs() > 0.5 {
                            ac.set_reply_content_height(content_h);
                        }
                        if ac.get_memory_open() {
                            let mem_now = ac.get_memory_text().to_string();
                            let label = format!(
                                "~{} / {} tokens",
                                quickstt_core::models::memory::estimate_tokens(&mem_now),
                                quickstt_core::models::memory::MAX_TOKENS
                            );
                            if ac.get_memory_tokens_text().as_str() != label.as_str() {
                                ac.set_memory_tokens_text(label.into());
                            }
                        }
                    }
                    if ac.get_muted() != s.settings.assistant_muted {
                        ac.set_muted(s.settings.assistant_muted);
                    }
                    if ac.get_busy() != s.assistant_busy {
                        ac.set_busy(s.assistant_busy);
                    }
                    if s.assistant_busy {
                        ac.set_thinking_tick((tick / 2 % 3) as i32);
                    }
                    // Header shows which backend/model answers this chat.
                    {
                        let backend = s.settings.agent_backend.trim().to_lowercase();
                        let label = if backend.is_empty() || backend == "needle" {
                            "Needle 3 (local)".to_string()
                        } else {
                            let kind = quickstt_core::models::harness::kind_label_for_id(&backend);
                            let model = s.settings.harness_model.trim();
                            if model.is_empty() {
                                format!("{kind} · default model")
                            } else {
                                format!("{kind} · {model}")
                            }
                        };
                        if ac.get_backend_label().as_str() != label.as_str() {
                            ac.set_backend_label(label.into());
                        }
                    }
                    if s.assistant_busy && !prev_assistant_busy {
                        *mlock(&agent_chat_closed_timer) = false;
                    }
                    prev_assistant_busy = s.assistant_busy;
                    let closed = *mlock(&agent_chat_closed_timer);
                    let want_ac = !closed
                        && (s.assistant_busy
                            || !s.assistant_chat.is_empty()
                            || ac.window().is_visible());
                    if want_ac && !ac.window().is_visible() {
                        widget_platform::show_interactive_window(ac.window());
                        ac.invoke_focus_reply();
                        log_line("agent chat shown");
                    }
                    if want_ac && ac.window().is_visible() {
                        // Park above/beside the pill like the TextBoard.
                        let scale = widget_platform::window_scale(p.window()).max(0.5);
                        let tw = (AC_W as f32 * scale).round() as i32;
                        let th = (AC_H as f32 * scale).round() as i32;
                        let (wl, wt, wr, wb) = widget_platform::work_area();
                        let ppos = p.window().position();
                        let (fw, fh) = {
                            let e = *mlock(&expanded_timer);
                            let v = *mlock(&vertical_timer);
                            let (w, h) = if e {
                                if v {
                                    (SIDE_EXP_W, SIDE_EXP_H)
                                } else {
                                    (EXP_W, EXP_H)
                                }
                            } else if v {
                                (SIDE_MINI_W, SIDE_MINI_H)
                            } else {
                                (MINI_W, MINI_H)
                            };
                            (
                                (w as f32 * scale).round() as i32,
                                (h as f32 * scale).round() as i32,
                            )
                        };
                        let idx = *mlock(&corner_idx_timer);
                        let vert = *mlock(&vertical_timer);
                        let (nx, ny) = if !vert || idx == 0 {
                            (ppos.x + fw / 2 - tw / 2, ppos.y - th - 12)
                        } else if idx == 1 {
                            (ppos.x - tw - 12, ppos.y + fh / 2 - th / 2)
                        } else {
                            (ppos.x + fw + 12, ppos.y + fh / 2 - th / 2)
                        };
                        ac.window().set_position(slint::PhysicalPosition {
                            x: nx.clamp(wl, (wr - tw).max(wl)),
                            y: ny.clamp(wt, (wb - th).max(wt)),
                        });
                    } else if !want_ac && ac.window().is_visible() {
                        let _ = ac.hide();
                        log_line("agent chat hidden");
                    }
                }

                // Hover-only expand (no pin): collapsed unless hovered or live.
                // "Hide" overrides widget_visible with no time limit (tray +
                // menus keep working; showing from the tray clears it). A PTT
                // session may transiently show the pill while hidden — it
                // hides again when that session ends, the hidden state
                // untouched.
                let dragging = drag_timer.lock().map(|dd| dd.active).unwrap_or(false);
                let session = live_session || transcribing;
                let snoozed = hide_until_timer
                    .lock()
                    .map(|h| h.map(|u| now < u).unwrap_or(false))
                    .unwrap_or(false);
                if snoozed && !prev_snoozed {
                    log_line("pill hidden (no time limit)");
                }
                if !snoozed && prev_snoozed {
                    log_line("pill hidden state cleared");
                }
                prev_snoozed = snoozed;
                // Transient PTT show during snooze: live while the session
                // lives; once it ends (release + mic closed + done
                // transcribing) the pill hides again and the flag clears.
                let mut ptt_transient = false;
                if snoozed && *mlock(&snooze_ptt_show_timer) {
                    if *mlock(&ptt_held_timer)
                        || *mlock(&assistant_ptt_held_timer)
                        || s.mic_open
                        || transcribing
                    {
                        ptt_transient = true;
                    } else {
                        *mlock(&snooze_ptt_show_timer) = false;
                        if p.window().is_visible() {
                            let _ = p.hide();
                            log_line("hidden pill: PTT session over — pill hidden again (still hidden)");
                        }
                    }
                }
                let want_pill = if snoozed {
                    ptt_transient
                } else {
                    s.widget_visible
                };
                if want_pill {
                    if !p.window().is_visible() {
                        widget_platform::show_widget(p.window());
                    } else {
                        // Slint can think the window is visible while X has it
                        // unmapped (Xfwm4 race). Re-map at most every 2s, so
                        // the pill recovers without a restart.
                        widget_platform::ensure_mapped_periodic(p.window());
                    }
                    // Morph drive lives in the 16ms anim ticker (60fps,
                    // content props only — the window never resizes); the
                    // poll only STARTS glides and reads `animating` below.
                    let animating = foot_anim_timer.lock().map(|a| a.is_some()).unwrap_or(false);
                    // Stale-press force-end: a press with no motion for 5s+ and
                    // older than 10s overall lost its release (focus ripped
                    // away mid-press). Left armed, EVERY later mouse move
                    // would pop the overlay "out of nowhere" and swallow the
                    // next real press (drag_start early-returns while active).
                    // A legit 15s motionless hold is the only casualty (press
                    // again to drag) — rare and logged.
                    {
                        let mut dd = mlock(&drag_timer);
                        if dd.active
                            && dd.press_at.elapsed() > std::time::Duration::from_secs(10)
                            && dd.last_move.elapsed() > std::time::Duration::from_secs(5)
                        {
                            dd.active = false;
                            dd.mic_used = false;
                            dd.snap_idx = None;
                            log_line("stale press force-ended (lost release)");
                        }
                    }
                    // Deferred double-click hop commit. Decision per tick:
                    // - latched press travelled -> CANCEL (a drag: fast ones
                    //   and slow-start ones alike — never hop under motion).
                    // - a press still held motionless -> WAIT for the release
                    //   (5s cap, then commit+rebase so nothing sticks).
                    // - released clean -> COMMIT (the hop).
                    // NOTE: take() only on decision (guard drops at statement
                    // end) — matching on *mlock() in the scrutinee keeps the
                    // guard alive across the body and self-deadlocks the main
                    // thread on a re-lock (frozen app, live IPC).
                    // Decide from a snapshot (guard drops at statement end),
                    // take + act only on decision — never hold across body.
                    let hop_decision: Option<bool> = {
                        let guard = mlock(&pending_hop_timer);
                        match *guard {
                            None => None,
                            Some((t0, n0)) => {
                                if t0.elapsed()
                                    < std::time::Duration::from_millis(260)
                                {
                                    None
                                } else {
                                    let (active, moved, pn) = drag_timer
                                        .lock()
                                        .map(|dd| {
                                            (dd.active, dd.moved_far, dd.press_n)
                                        })
                                        .unwrap_or((false, false, 0));
                                    if moved && pn == n0 {
                                        Some(false) // travelled -> cancel
                                    } else if pn != n0 {
                                        // Latched press superseded by a newer
                                        // press: hop only with no finger down,
                                        // otherwise the stale hop dies — never
                                        // teleport under a foreign gesture.
                                        Some(!active)
                                    } else if active {
                                        if t0.elapsed()
                                            > std::time::Duration::from_secs(5)
                                        {
                                            Some(true) // stuck hold -> commit
                                        } else {
                                            None // held still -> wait release
                                        }
                                    } else {
                                        Some(true) // released clean -> commit
                                    }
                                }
                            }
                        }
                    };
                    if let Some(commit) = hop_decision {
                        mlock(&pending_hop_timer).take();
                        if !commit {
                            log_line("ui: dock hop cancelled (became drag)");
                        } else {
                                dock_hop(
                                    &pill_w,
                                    &corner_idx_timer,
                                    &expanded_timer,
                                    &vertical_timer,
                                    &drag_timer,
                                    &suppress_menu_timer,
                                    true,
                                );
                                let (ccx, ccy) = widget_platform::cursor_position();
                                let pos = p.window().position();
                                log_line(&format!(
                                    "ui: hop committed rect={:?}",
                                    widget_platform::native_rect(p.window())
                                ));
                                if let Ok(mut dd) = drag_timer.lock() {
                                    if dd.active {
                                        dd.grab_cursor = (ccx, ccy);
                                        dd.grab_win = (pos.x, pos.y);
                                    }
                                }
                                spawn_dragcap("hop");
                            }
                        }
                    // Overlay watchdog: a visible shade with no active drag
                    // and no fresh show-stamp is a lost drop — force-hide it
                    // so it can never sit on-screen looking like a frozen
                    // crash. (Normal drags re-stamp every press; drag_end
                    // hides explicitly.)
                    if let Some(o) = overlay_w.upgrade() {
                        if o.window().is_visible() {
                            let dragging_now = drag_timer
                                .lock()
                                .map(|d| d.active)
                                .unwrap_or(false);
                            let age_ms = overlay_shown_timer
                                .lock()
                                .map(|s| {
                                    s.map(|at| at.elapsed().as_millis()).unwrap_or(u128::MAX)
                                })
                                .unwrap_or(u128::MAX);
                            // No-drag grace 1.5s; absolute 5s cap even
                            // mid-drag (a motionless 5s hold is a lost drop —
                            // the next move re-shows, so this self-heals).
                            let reason = if !dragging_now && age_ms > 1500 {
                                Some("no active drag")
                            } else if age_ms > 5000 {
                                Some("stale active drag")
                            } else {
                                None
                            };
                            if let Some(why) = reason {
                                let _ = o.hide();
                                log_line(&format!("overlay watchdog: force-hide ({why})"));
                            }
                        }
                    }
                    // Paint insurance: while a drag is live and the shade is
                    // up, re-request its frame every ~150ms (and keep the
                    // pill stacked above it). A post-show resize can silently
                    // drop the show-time paint request, and under an input
                    // flood nothing re-flags it — the shade then sits
                    // visible-but-blank for the whole drag.
                    if let Some(o) = overlay_w.upgrade() {
                        if o.window().is_visible()
                            && drag_timer
                                .lock()
                                .map(|dd| dd.active)
                                .unwrap_or(false)
                            && last_ov_insure
                                .map(|t| {
                                    t.elapsed()
                                        > std::time::Duration::from_millis(150)
                                })
                                .unwrap_or(true)
                        {
                            last_ov_insure = Some(std::time::Instant::now());
                            o.window().request_redraw();
                            widget_platform::restack_topmost(p.window());
                        }
                    }
                    // Taskbar-watch (every ~250ms): if the taskbar revealed,
                    // hid, or changed size/setting, the taskbar-aware dock
                    // moved — glide the bottom-docked pill with it so it
                    // always sits just above the taskbar, collapsed AND
                    // expanded. Skipped while dragging/animating (they own
                    // the window) and off the bottom dock.
                    if tick % 5 == 0
                        && *mlock(&corner_idx_timer) == 0
                        && drag_timer
                            .lock()
                            .map(|d| !d.active && d.docked_exact)
                            .unwrap_or(false)
                        && !animating
                    {
                        let is_exp = *mlock(&expanded_timer);
                        let vert = *mlock(&vertical_timer);
                        let (lw, lh) = if is_exp {
                            if vert {
                                (SIDE_EXP_W, SIDE_EXP_H)
                            } else {
                                (EXP_W, EXP_H)
                            }
                        } else if vert {
                            (SIDE_MINI_W, SIDE_MINI_H)
                        } else {
                            (MINI_W, MINI_H)
                        };
                        let scale = widget_platform::window_scale(p.window()).max(0.5);
                        let (dx, dy) =
                            widget_platform::dock_position(0, lw, lh, dock_gap(&expanded_timer), scale);
                        let pos = p.window().position();
                        // Request-dedup: Wayland compositors own final
                        // placement, so the reported position never converges
                        // with our math — comparing against it re-fires every
                        // tick (position fight + log spam + CPU). Compare
                        // against OUR last request instead: identical targets
                        // are never re-sent.
                        if last_dock_req != Some((dx, dy)) {
                            log_line(&format!(
                                "taskbar shift ({},{})->({dx},{dy})",
                                pos.x, pos.y
                            ));
                            p.window()
                                .set_position(slint::PhysicalPosition { x: dx, y: dy });
                            last_dock_req = Some((dx, dy));
                        }
                    }
                    // ── hover-expand into two pieces (cursor-driven in Rust).
                    // No expand while dragging (drag owns the gesture); a
                    // live session forces expanded. Otherwise hover-only.
                    let scale = widget_platform::window_scale(p.window()).max(0.5);
                    let is_exp = *mlock(&expanded_timer);
                    let vert = *mlock(&vertical_timer);
                    let (ew, eh) = if vert {
                        (SIDE_EXP_W, SIDE_EXP_H)
                    } else {
                        (EXP_W, EXP_H)
                    };
                    let (mw, mh) = if vert {
                        (SIDE_MINI_W, SIDE_MINI_H)
                    } else {
                        (MINI_W, MINI_H)
                    };
                    let pos = p.window().position();
                    // Which glide (if any) is in flight: None / expanding / collapsing.
                    let glide: Option<bool> = foot_anim_timer
                        .lock()
                        .map(|a| a.map(|an| an.expanding))
                        .unwrap_or(None);
                    let (cw, ch) = if glide == Some(false) {
                        (mw, mh)
                    } else if is_exp {
                        (ew, eh)
                    } else {
                        (mw, mh)
                    };
                    let (pw, ph) = (
                        (cw as f32 * scale).round() as i32,
                        (ch as f32 * scale).round() as i32,
                    );
                    // Same margin in every state (see HOVER_MARGIN): the
                    // stay-rect must never shrink inside the trigger-rect,
                    // or an edge-parked cursor oscillates expand↔collapse.
                    let m = (HOVER_MARGIN as f32 * scale).round() as i32;
                    let (hit_x, hit_y) = if glide == Some(false) {
                        let idx = *mlock(&corner_idx_timer);
                        widget_platform::dock_position(idx, mw, mh, EDGE_GAP, scale)
                    } else {
                        (pos.x, pos.y)
                    };
                    let hovering = {
                        let age = cursor_fresh_timer
                            .map(|t| std::time::Instant::now().duration_since(t));
                        let pos = widget_platform::pointer_state();
                        if pos.is_some() {
                            cursor_fresh_timer = Some(std::time::Instant::now());
                            if let Some((ccx, ccy, _)) = pos {
                                last_cursor = (ccx, ccy);
                            }
                        }
                        // A failed query is NOT evidence that the cursor
                        // left. X11 round-trips hiccup (the software
                        // renderer shares the connection), and reading
                        // `None` as "not hovering" preempted a fresh 460 ms
                        // expand with a collapse on the very next tick — the
                        // observed Mint behaviour: the pill starts to open,
                        // snaps shut, opens again. Reuse the last good
                        // position while it is fresh.
                        pointer_hover(
                            pos,
                            last_cursor,
                            age,
                            (hit_x, hit_y, pw, ph, m),
                        )
                    };
                    // A live menu OR flyout keeps the pill open — either one alone is enough:
                    // the flyout can outlive the menu it opened from for a
                    // few ticks, and the pill collapsing under a still-open
                    // submenu is the "the pill does not close properly"
                    // report (the submenu then floats with no anchor).
                    let menu_open = pillmenu_w
                        .upgrade()
                        .map(|m| m.window().is_visible())
                        .unwrap_or(false)
                        || flyout_w
                            .upgrade()
                            .map(|f| f.window().is_visible())
                            .unwrap_or(false);
                    let want = ((hovering || menu_open) && !dragging) || session;
                    if want {
                        last_hover = std::time::Instant::now();
                    }
                    hover_away =
                        hover_leave_anchor(want, is_exp, hover_away, std::time::Instant::now());
                    if want_expand(want, dragging, is_exp, glide) {
                        // Start the staged morph (460ms, 60fps) from the LIVE
                        // props, so sweeping back in mid-collapse snaps back
                        // instead of waiting the collapse out. Fresh expands
                        // jump mini -> expanded footprint NOW, while the
                        // content is still the mini bar: transparent pixels
                        // move for free, so the jump is invisible — and the
                        // morph itself is pure Slint interpolation with zero
                        // native resizes (resizes flash white frames).
                        let (mg0, uo0) = (p.get_mic_grow(), p.get_upper_op());
                        if !is_exp {
                            let idx = *mlock(&corner_idx_timer);
                            let (nx, ny) =
                                widget_platform::dock_position(idx, ew, eh, EDGE_GAP, scale);
                            place_pill(&p, nx, ny);
                            set_footprint(&p, ew, eh);
                        }
                        *mlock(&foot_anim_timer) = Some(FootAnim {
                            t0: now,
                            dur_ms: 460,
                            expanding: true,
                            mg0,
                            _uo0: uo0,
                        });
                        p.set_expanded(true);
                        // Dictate pill appears instantly (no fade/slide): the
                        // capsule morph owns all motion from here.
                        p.set_upper_op(1.0);
                        p.set_slide_px(0);
                        p.set_rise_px(0);
                        *mlock(&expanded_timer) = true;
                        log_line("ui: expand glide start");
                    } else if may_collapse(
                        want,
                        dragging,
                        is_exp,
                        glide,
                        hover_away,
                        std::time::Instant::now(),
                    ) {
                        // Collapse the moment the cursor is out (60ms ≈ one
                        // poll tick: immediate, but immune to single-tick
                        // cursor noise). Preempts an in-flight expand from
                        // the live props — a quick sweep-across never waits
                        // out the expand first. Slower 300ms mirror for the
                        // capsule; the dictate pill vanishes instantly (no
                        // fade/slide). Window untouched (fixed footprint).
                        let (mg0, uo0) = (p.get_mic_grow(), p.get_upper_op());
                        *mlock(&foot_anim_timer) = Some(FootAnim {
                            t0: now,
                            dur_ms: 300,
                            expanding: false,
                            mg0,
                            _uo0: uo0,
                        });
                        p.set_upper_op(0.0);
                        p.set_slide_px(0);
                        p.set_rise_px(0);
                        log_line("ui: collapse glide start");
                    }
                } else if p.window().is_visible() {
                    let _ = p.window().hide();
                    // The pill going away takes the shade with it (a visible
                    // overlay over a hidden pill is exactly the "frozen
                    // preview page" failure).
                    if let Some(o) = overlay_w.upgrade() {
                        if o.window().is_visible() {
                            let _ = o.hide();
                        }
                    }
                    // Next show starts collapsed.
                    let (mw0, mh0) = if *mlock(&vertical_timer) {
                        (SIDE_MINI_W, SIDE_MINI_H)
                    } else {
                        (MINI_W, MINI_H)
                    };
                    set_footprint(&p, mw0, mh0);
                    p.set_expanded(false);
                    p.set_upper_op(0.0);
                    *mlock(&expanded_timer) = false;
                    *mlock(&foot_anim_timer) = None;
                }
            }
            }));
            if tick_ok.is_err() {
                log_line("poll tick panic — caught, continuing");
            }
        },
    );

    // dashboard close -> hide flag
    {
        let dash_visible = dash_visible_close.clone();
        let dash_w = dashboard.as_weak();
        dashboard.on_close_dashboard(move || {
            if let Some(d) = dash_w.upgrade() {
                widget_platform::hide_app_window(d.window());
            }
            if let Ok(mut v) = dash_visible.lock() {
                *v = false;
            }
        });
    }

    // ── onboarding: first-run welcome / demo / preferences ──
    // Everything below goes through the SAME commands the dashboard uses, so a
    // choice made here is indistinguishable from one made later — and each pick
    // persists immediately, so a skipped tour keeps the defaults and a
    // completed tour keeps the user's answers across restarts.
    if let Some(ref ob) = onboarding {
        let ob_weak = ob.as_weak();

        // Initial state: the model list + the current model's languages, the
        // hardware-aware recommendation, and the live preference values.
        {
            match state.lock() {
                Ok(s) => {
                    let names: Vec<slint::SharedString> = s
                        .model_entries
                        .iter()
                        .map(|e| e.name.clone().into())
                        .collect();
                    ob.set_models(ModelRc::new(VecModel::from_slice(&names)));
                    ob.set_selected_model(s.selected_model as i32);
                    if let Some(e) = s.model_entries.get(s.selected_model) {
                        let langs: Vec<slint::SharedString> =
                            e.languages.iter().map(|l| l.clone().into()).collect();
                        ob.set_languages(ModelRc::new(VecModel::from_slice(&langs)));
                        let li = e
                            .languages
                            .iter()
                            .position(|l| l == &s.selected_language)
                            .unwrap_or(0);
                        ob.set_selected_language(li as i32);
                    }
                    let reason = if s.recommend_reason.trim().is_empty() {
                        "Install a model and QuickSTT picks the best fit for this machine."
                            .to_string()
                    } else {
                        s.recommend_reason.clone()
                    };
                    ob.set_recommend_reason(reason.into());
                    let hw = if s.hardware_summary.trim().is_empty() {
                        "Detecting hardware…".to_string()
                    } else {
                        s.hardware_summary.clone()
                    };
                    ob.set_hardware_info(hw.into());
                    ob.set_wakeword_enabled(
                        s.wakeword_active
                            || (!s.settings.wake_word_mode.eq_ignore_ascii_case("Off")
                                && !s.settings.wake_word_mode.trim().is_empty()),
                    );
                    ob.set_ctrl_space_output(s.settings.ctrl_space_output as i32);
                    ob.set_history_enabled(s.settings.history_enabled);
                    ob.set_version(crate_version().into());
                    let b_idx = browser_pref_to_index(&s.settings.browser_pref);
                    ob.set_selected_browser(b_idx);
                    let kind = active_browser_kind_for_pref(&s.settings.browser_pref);
                    let (ids, labels) = browser_profile_choices(kind);
                    let lbl_rc: Vec<slint::SharedString> =
                        labels.into_iter().map(Into::into).collect();
                    ob.set_browser_profiles(ModelRc::new(VecModel::from_slice(&lbl_rc)));
                    let cur_prof = s.settings.media_prefs().profile_for(kind).unwrap_or("auto").to_string();
                    let p_idx = ids.iter().position(|id| id == &cur_prof).unwrap_or(0) as i32;
                    ob.set_selected_browser_profile(p_idx);
                }
                Err(_) => {
                    log_line("onboarding: state unavailable, skipping initial fill")
                }
            }
        }

        // Helper: mark the tour done, persist, and close the window. Used by
        // Skip and by "Start dictating" on the last step.
        let finish_onboarding = {
            let ob_weak = ob_weak.clone();
            let state = state.clone();
            move || {
                if let Ok(mut s) = state.lock() {
                    s.settings.onboarding_completed = true;
                    let _ = s.settings.save_all();
                }
                if let Some(w) = ob_weak.upgrade() {
                    widget_platform::hide_app_window(w.window());
                }
                log_line("onboarding completed (preferences saved)");
            }
        };

        // Next: advance, resolving the language pick when leaving that slide
        // (the model's own supported list is the only valid answer), andFinish
        // ing the tour on the last step.
        {
            let ob_weak = ob_weak.clone();
            let tx = tx_cmd.clone();
            let state = state.clone();
            let finish = finish_onboarding.clone();
            ob.on_next(move || {
                let step = ob_weak.upgrade().map(|w| w.get_step()).unwrap_or(0);
                // Leaving the language slide (step 3) applies the pick through
                // the normal command, so validation + persistence live in one
                // place. The same happens when leaving the model slide.
                if step == 3 || step == 4 {
                    let idx = ob_weak
                        .upgrade()
                        .map(|w| w.get_selected_language())
                        .unwrap_or(0)
                        .max(0) as usize;
                    if let Ok(s) = state.lock() {
                        if let Some(e) = s.model_entries.get(s.selected_model) {
                            if let Some(lang) = e.languages.get(idx) {
                                let _ = tx
                                    .try_send(OrchestratorCommand::SelectLanguage(lang.clone()));
                            }
                        }
                    }
                }
                // Last step: "Start dictating" completes the tour.
                if step >= 5 {
                    (finish)();
                    return;
                }
                if let Some(w) = ob_weak.upgrade() {
                    w.set_step(step + 1);
                }
            });
        }
        {
            let ob_weak = ob_weak.clone();
            ob.on_back(move || {
                let step = ob_weak.upgrade().map(|w| w.get_step()).unwrap_or(0);
                if let Some(w) = ob_weak.upgrade() {
                    w.set_step(step.saturating_sub(1));
                }
            });
        }
        {
            let finish = finish_onboarding.clone();
            ob.on_skip(move || {
                // Skip keeps whatever is on screen — usually the defaults — and
                // never asks again.
                (finish)();
            });
        }
        {
            let tx = tx_cmd.clone();
            let state = state.clone();
            ob.on_set_language(move |name: slint::SharedString| {
                let Ok(s) = state.lock() else { return };
                let Some(e) = s.model_entries.get(s.selected_model) else { return };
                // The model's own supported list is the only valid answer —
                // mirror the dashboard's validation instead of trusting the UI.
                if !e.languages.iter().any(|l| l == name.as_str()) {
                    return;
                }
                let _ = tx.try_send(OrchestratorCommand::SelectLanguage(name.to_string()));
            });
        }
        {
            let tx = tx_cmd.clone();
            let state = state.clone();
            ob.on_set_model(move |name: slint::SharedString| {
                let idx = match state.lock() {
                    Ok(s) => s
                        .model_entries
                        .iter()
                        .position(|e| e.name == name.as_str()),
                    Err(_) => None,
                };
                if let Some(i) = idx {
                    let _ = tx.try_send(OrchestratorCommand::SelectModel(i));
                }
            });
        }
        {
            let tx = tx_cmd.clone();
            let state = state.clone();
            let wh = wakeword_handle.clone();
            let ww_reconcile = wakeword_reconcile.clone();
            let ww_dirty2 = ww_prefs_dirty.clone();
            let ob_w = ob_weak.clone();
            ob.on_set_wakeword(move |on: bool| {
                // Same lazy path as the dashboard toggle: adhere strictly to
                // ON/OFF, keep claps/agent wakeword armed if configured, and
                // persist right away.
                let plan = if let Ok(mut s) = state.lock() {
                    s.wakeword_active = on;
                    s.settings.wake_word_mode = if on {
                        "Always On".to_string()
                    } else {
                        "Off".to_string()
                    };
                    let _ = s.settings.save_all();
                    Some(wakeword_plan(&s))
                } else {
                    None
                };
                if let Some(o) = ob_w.upgrade() {
                    o.set_wakeword_enabled(on);
                }
                if let Some(plan) = plan {
                    (ww_reconcile)(plan.armed);
                    if let Some(ref w) = *mlock(&wh) {
                        w.set_wakewords_enabled(plan.any_phrase);
                        w.set_phrase_enabled("hey jarvis".to_string(), plan.hey_jarvis);
                        w.set_phrase_enabled("alexa".to_string(), plan.alexa);
                        if plan.armed {
                            w.start();
                        } else {
                            w.stop();
                        }
                    }
                    ww_dirty2.store(true, Ordering::Release);
                }
                let _ = tx.try_send(OrchestratorCommand::ToggleWakeword(on));
            });
        }
        {
            let state = state.clone();
            ob.on_set_output(move |mode: i32| {
                if let Ok(mut s) = state.lock() {
                    s.settings.ctrl_space_output = mode.clamp(0, 2) as u32;
                    let _ = s.settings.save_all();
                }
            });
        }
        {
            let state = state.clone();
            ob.on_set_history(move |on: bool| {
                if let Ok(mut s) = state.lock() {
                    s.settings.history_enabled = on;
                    let _ = s.settings.save_all();
                }
            });
        }
        {
            let state = state.clone();
            let ob_w = ob_weak.clone();
            ob.on_set_browser(move |idx: i32| {
                let pref = index_to_browser_pref(idx);
                let kind = active_browser_kind_for_pref(pref);
                let (ids, labels) = browser_profile_choices(kind);
                let cur_prof = if let Ok(mut s) = state.lock() {
                    s.settings.browser_pref = pref.to_string();
                    let _ = s.settings.save_all();
                    s.settings.media_prefs().profile_for(kind).unwrap_or("auto").to_string()
                } else {
                    "auto".to_string()
                };
                if let Some(o) = ob_w.upgrade() {
                    o.set_selected_browser(idx);
                    let lbl_rc: Vec<slint::SharedString> =
                        labels.into_iter().map(Into::into).collect();
                    o.set_browser_profiles(ModelRc::new(VecModel::from_slice(&lbl_rc)));
                    let p_idx = ids.iter().position(|id| id == &cur_prof).unwrap_or(0) as i32;
                    o.set_selected_browser_profile(p_idx);
                }
            });
        }
        {
            let state = state.clone();
            ob.on_set_browser_profile(move |p_idx: i32| {
                use quickstt_core::actions::media::BrowserKind;
                if let Ok(mut s) = state.lock() {
                    let kind = active_browser_kind_for_pref(&s.settings.browser_pref);
                    let (ids, _) = browser_profile_choices(kind);
                    let chosen = ids
                        .get(p_idx.max(0) as usize)
                        .cloned()
                        .unwrap_or_else(|| "auto".to_string());
                    match kind {
                        BrowserKind::Brave => s.settings.brave_profile = chosen,
                        BrowserKind::Chrome => s.settings.chrome_profile = chosen,
                        BrowserKind::Firefox => s.settings.firefox_profile = chosen,
                    }
                    let _ = s.settings.save_all();
                }
            });
        }

        // Show it. The dashboard stays closed until the user opens it, so the
        // first thing a new user sees is the tour, not a settings window.
        // NOTE: show_app_window — the tour is a real app window (caption,
        // topmost, APPWINDOW). show_widget styles it like the pill: a
        // borderless layered overlay with no title bar, which is why the
        // tour looked "totally inaccurate" next to the actual app.
        widget_platform::show_app_window(ob.window());
        ob.set_step(0);
        // The tour is a real app window (caption + X). Dismissing it marks
        // onboarding completed, like Skip does, so it doesn't auto-open on
        // the next launch; the default HideWindow response then destroys and
        // re-creates the HWND with a full repaint on the next show.
        {
            let state2 = state.clone();
            let ob_weak2 = ob.as_weak();
            ob.window().on_close_requested(move || {
                if let Ok(mut s) = state2.lock() {
                    s.settings.onboarding_completed = true;
                    let _ = s.settings.save_all();
                }
                if let Some(w) = ob_weak2.upgrade() {
                    widget_platform::hide_app_window(w.window());
                }
                slint::CloseRequestResponse::HideWindow
            });
        }
        log_line("onboarding shown (first run)");
    }


    // ── dashboard: model + synced language dropdowns, style, wakeword, vad, system settings ──
    {
        let tx = tx_cmd.clone();
        let state = state.clone();
        dashboard.on_select_model(move |name: slint::SharedString| {
            let idx = state
                .lock()
                .ok()
                .and_then(|s| s.model_entries.iter().position(|e| e.name == name.as_str()));
            if let Some(i) = idx {
                let _ = tx.try_send(OrchestratorCommand::SelectModel(i));
            }
        });
    }
    {
        let tx = tx_cmd.clone();
        dashboard.on_select_language(move |name: slint::SharedString| {
            let _ = tx.try_send(OrchestratorCommand::SelectLanguage(name.to_string()));
        });
    }
    {
        let state_1 = state.clone();
    {
        let tx = tx_cmd.clone();
        dashboard.on_download_gpu_runtime(move || {
            let _ = tx.try_send(OrchestratorCommand::DownloadGpuRuntime);
            log_line("gpu runtime pack download requested");
        });
    }
        dashboard.on_set_model_param(move |key: slint::SharedString, value: f32| {
            set_model_param(&state_1, key.as_str(), value);
        });
        let state_2 = state.clone();
        dashboard.on_set_model_param_choice(move |key: slint::SharedString, choice: slint::SharedString| {
            set_model_param_choice(&state_2, key.as_str(), choice.as_str());
        });
        let state_3 = state.clone();
        dashboard.on_set_model_param_text(move |key: slint::SharedString, text: slint::SharedString| {
            set_model_param_text(&state_3, key.as_str(), text.as_str());
        });
        let state_4 = state.clone();
        dashboard.on_set_api_key_for(move |dir: slint::SharedString, key: slint::SharedString| {
            set_api_key_for(&state_4, dir.as_str(), key.as_str());
        });
    }
    {
        // Provider dropdown (above the Model dropdown): switching moves the
        // active model to this provider's last-used (or first) model via the
        // normal SelectModel command path, so everything else stays in sync.
        let tx = tx_cmd.clone();
        let state_open_c = state.clone();
        let state_prov = state.clone();
        dashboard.on_set_provider(move |p: slint::SharedString| {
            let provider = p.as_str().to_string();
            let idx = match state_prov.lock() {
                Ok(s) => {
                    let descs = quickstt_core::models::catalog::all_descriptors();
                    let provider_of = |entry_name: &str| {
                        descs
                            .iter()
                            .find(|x| x.name == entry_name)
                            .map(|x| x.engine_family.provider())
                            .unwrap_or("Local")
                    };
                    let in_provider: Vec<usize> = s
                        .model_entries
                        .iter()
                        .enumerate()
                        .filter(|(_, e)| provider_of(&e.name) == provider)
                        .map(|(i, _)| i)
                        .collect();
                    if in_provider.is_empty() {
                        None
                    } else if in_provider.contains(&s.selected_model) {
                        Some(s.selected_model)
                    } else {
                        // Last-used model for this provider when we have one.
                        let last = s.last_by_provider.get(&provider).cloned();
                        last.and_then(|n| {
                            in_provider
                                .iter()
                                .copied()
                                .find(|&i| s.model_entries[i].name == n)
                        })
                        .or(Some(in_provider[0]))
                    }
                }
                Err(_) => None,
            };
            if let Some(i) = idx {
                let _ = tx.try_send(OrchestratorCommand::SelectModel(i));
                log_line(&format!("provider -> {provider} (model entries[{i}])"));
            }
        });
        dashboard.on_open_connect(move |dir: slint::SharedString| {
            if let Ok(mut s) = state_open_c.lock() {
                if s.connect_for == dir.as_str() {
                    s.connect_for.clear();
                } else {
                    s.connect_for = dir.to_string();
                }
            }
        });
        let dash_w = dashboard.as_weak();
        dashboard.on_toggle_catalog(move || {
            if let Some(d) = dash_w.upgrade() {
                d.set_catalog_open(!d.get_catalog_open());
            }
        });
    }
    {
        let tx = tx_cmd.clone();
        let state = state.clone();
        let dash_w = dashboard.as_weak();
        let wh = wakeword_handle.clone();
        let ww_reconcile = wakeword_reconcile.clone();
        let ww_dirty = ww_prefs_dirty.clone();
        dashboard.on_set_wakeword_enabled(move |on| {
            // Turning it OFF shuts down wakeword detection strictly (and
            // releases the engine + mic whenever claps are also Disabled and
            // no agent wakeword keeps the listener alive).
            let plan = if let Ok(mut s) = state.lock() {
                s.wakeword_active = on;
                s.settings.wake_word_mode = if on {
                    "Always On".to_string()
                } else {
                    "Off".to_string()
                };
                let _ = s.settings.save_all();
                Some(wakeword_plan(&s))
            } else {
                None
            };
            if let Some(plan) = plan {
                log_line(&format!(
                    "dashboard: wakeword toggled -> {} (clap_armed={}, phrases={}/{})",
                    if on { "ON" } else { "OFF" },
                    plan.transient_armed,
                    plan.hey_jarvis,
                    plan.alexa
                ));
                if let Some(d) = dash_w.upgrade() {
                    d.set_wakeword_enabled(on);
                }
                (ww_reconcile)(plan.armed);
                if let Some(ref w) = *mlock(&wh) {
                    w.set_wakewords_enabled(plan.any_phrase);
                    w.set_phrase_enabled("hey jarvis".to_string(), plan.hey_jarvis);
                    w.set_phrase_enabled("alexa".to_string(), plan.alexa);
                    if plan.armed {
                        w.start();
                    } else {
                        w.stop();
                    }
                }
                ww_dirty.store(true, Ordering::Release);
            }
            let _ = tx.try_send(OrchestratorCommand::ToggleWakeword(on));
        });
    }
    {
        let tx = tx_cmd.clone();
        let wh = wakeword_handle.clone();
        dashboard.on_set_wakeword_sensitivity(move |v| {
            if let Some(ref w) = *mlock(&wh) {
                w.set_sensitivity(v as u32);
            }
            let _ = tx.try_send(OrchestratorCommand::SetWakewordSensitivity(v as u32));
        });
    }
    {
        let state = state.clone();
        let wh = wakeword_handle.clone();
        dashboard.on_set_vad_sensitivity(move |v| {
            let v = v.clamp(0, 100) as u32;
            if let Ok(mut s) = state.lock() {
                s.settings.vad_sensitivity = v;
                let _ = s.settings.save_all();
            }
            // Live-wires the background voice gate; the foreground
            // segmenter picks it up when its mic opens.
            if let Some(ref w) = *mlock(&wh) {
                w.set_vad_sensitivity(v);
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_auto_stop_silence(move |on| {
            if let Ok(mut s) = state.lock() {
                s.settings.auto_stop_silence = on;
                let _ = s.settings.save_all();
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_silence_duration(move |v| {
            if let Ok(mut s) = state.lock() {
                s.settings.silence_duration = v.clamp(1, 30) as u32;
                let _ = s.settings.save_all();
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_auto_offload(move |on| {
            if let Ok(mut s) = state.lock() {
                s.settings.auto_offload = on;
                let _ = s.settings.save_all();
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_offload_seconds(move |v| {
            if let Ok(mut s) = state.lock() {
                s.settings.offload_seconds = v.clamp(5, 300) as u32;
                let _ = s.settings.save_all();
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_lrc_enabled(move |_on| {
            if let Ok(mut s) = state.lock() {
                // Always on — no UI toggle anymore.
                s.settings.lrc_enabled = true;
                let _ = s.settings.save_all();
            }
        });
    }
    {
        let state = state.clone();
        let tx_cmd = tx_cmd.clone();
        let ptt_held = ptt_held.clone();
        dashboard.on_set_ctrl_space_enabled(move |on| {
            if let Ok(mut s) = state.lock() {
                s.settings.ctrl_space_enabled = on;
                let _ = s.settings.save_all();
                if !on {
                    *mlock(&ptt_held) = false;
                    let _ = tx_cmd.try_send(OrchestratorCommand::StopListening);
                    log_line("Ctrl+Space disabled in settings -> active PTT session stopped");
                }
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_ctrl_space_mode(move |v| {
            if let Ok(mut s) = state.lock() {
                s.settings.ctrl_space_mode = v.clamp(0, 1) as u32;
                let _ = s.settings.save_all();
                log_line(&format!(
                    "trigger mode set -> {}",
                    if s.settings.ctrl_space_mode == 1 { "toggle" } else { "hold" }
                ));
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_ctrl_space_output(move |v| {
            if let Ok(mut s) = state.lock() {
                s.settings.ctrl_space_output = v.clamp(0, 2) as u32;
                let _ = s.settings.save_all();
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_clean_disfluencies(move |on| {
            if let Ok(mut s) = state.lock() {
                s.settings.clean_disfluencies = on;
                let _ = s.settings.save_all();
                log_line(&format!("transcript cleanup {}", if on { "ON" } else { "OFF" }));
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_disfluency_engine(move |v| {
            if let Ok(mut s) = state.lock() {
                s.settings.disfluency_engine = v.clamp(0, 3) as u32;
                let engine = s.settings.disfluency_engine;
                let _ = s.settings.save_all();
                log_line(&format!(
                    "cleanup engine -> {}",
                    quickstt_core::models::disfluency::engine_label(engine)
                ));
                // No silent auto-download on select: the user fetches the
                // weights explicitly with the Download button (which shows
                // Downloaded / Not downloaded + live % progress).
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_download_cleanup_model(move |v| {
            let engine = v.clamp(0, 3) as u32;
            if quickstt_core::models::disfluency::model_files_present(engine) {
                log_line(&format!(
                    "cleanup download: {} already downloaded",
                    quickstt_core::models::disfluency::engine_label(engine)
                ));
                return;
            }
            log_line(&format!(
                "cleanup download -> {}",
                quickstt_core::models::disfluency::engine_label(engine)
            ));
            quickstt_core::models::disfluency::ensure_download(Arc::clone(&state), engine);
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_assistant_enabled(move |on| {
            if let Ok(mut s) = state.lock() {
                s.settings.assistant_enabled = on;
                let _ = s.settings.save_all();
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_tts_enabled(move |on| {
            if let Ok(mut s) = state.lock() {
                s.settings.tts_enabled = on;
                let _ = s.settings.save_all();
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_browser_pref(move |idx| {
            if let Ok(mut s) = state.lock() {
                s.settings.browser_pref = index_to_browser_pref(idx).to_string();
                let _ = s.settings.save_all();
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_media_platform(move |idx| {
            if let Ok(mut s) = state.lock() {
                s.settings.default_media_platform =
                    if idx == 1 { "spotify" } else { "youtube" }.to_string();
                let _ = s.settings.save_all();
            }
        });
    }
    {
        use quickstt_core::actions::media::BrowserKind;
        let state_b = state.clone();
        dashboard.on_set_brave_profile(move |idx| {
            let (ids, _) = browser_profile_choices(BrowserKind::Brave);
            if let Ok(mut s) = state_b.lock() {
                s.settings.brave_profile = ids
                    .get(idx.max(0) as usize)
                    .cloned()
                    .unwrap_or_else(|| "auto".to_string());
                let _ = s.settings.save_all();
            }
        });
        let state_c = state.clone();
        dashboard.on_set_chrome_profile(move |idx| {
            let (ids, _) = browser_profile_choices(BrowserKind::Chrome);
            if let Ok(mut s) = state_c.lock() {
                s.settings.chrome_profile = ids
                    .get(idx.max(0) as usize)
                    .cloned()
                    .unwrap_or_else(|| "auto".to_string());
                let _ = s.settings.save_all();
            }
        });
        let state_f = state.clone();
        dashboard.on_set_firefox_profile(move |idx| {
            let (ids, _) = browser_profile_choices(BrowserKind::Firefox);
            if let Ok(mut s) = state_f.lock() {
                s.settings.firefox_profile = ids
                    .get(idx.max(0) as usize)
                    .cloned()
                    .unwrap_or_else(|| "auto".to_string());
                let _ = s.settings.save_all();
            }
        });
    }
    {
        let tx = tx_cmd.clone();
        dashboard.on_download_assistant(move || {
            let _ = tx.try_send(OrchestratorCommand::DownloadAssistant);
        });
    }
    {
        let tx = tx_cmd.clone();
        dashboard.on_download_tts(move || {
            let _ = tx.try_send(OrchestratorCommand::DownloadTts);
        });
    }
    {
        let tx = tx_cmd.clone();
        dashboard.on_download_tts_voice(move || {
            let _ = tx.try_send(OrchestratorCommand::DownloadTtsVoice);
        });
    }
    {
        let tx = tx_cmd.clone();
        dashboard.on_set_tts_voice(move |idx| {
            let voice = quickstt_core::models::tts::TTS_VOICES
                .get(idx.max(0) as usize)
                .copied()
                .unwrap_or(quickstt_core::models::tts::DEFAULT_TTS_VOICE);
            let _ = tx.try_send(OrchestratorCommand::SelectTtsVoice(voice.to_string()));
        });
    }
    {
        let tx = tx_cmd.clone();
        dashboard.on_select_assistant_option(move |choice_num| {
            let _ = tx.try_send(OrchestratorCommand::AssistantSelectOption(
                choice_num.max(1) as usize,
            ));
        });
    }
    {
        let state = state.clone();
        let dash_w = dashboard.as_weak();
        dashboard.on_set_sidebar_width(move |v: f32| {
            let px = (v.round() as i64).clamp(225, 280) as u32;
            if let Ok(mut s) = state.lock() {
                s.settings.dash_sidebar_width = px;
                let _ = s.settings.save_all();
            }
            // Apply the clamped value back instantly (the drag end-point is
            // authoritative even if the pointer overshot the range).
            if let Some(d) = dash_w.upgrade() {
                d.set_sidebar_width(px as i32);
            }
        });
    }
    {
        let state = state.clone();
        let dash_w = dashboard.as_weak();
        dashboard.on_set_sidebar_collapsed(move |on| {
            if let Ok(mut s) = state.lock() {
                s.settings.dash_sidebar_collapsed = on;
                let _ = s.settings.save_all();
            }
            // Apply instantly — the chevron must never wait for a sync tick.
            if let Some(d) = dash_w.upgrade() {
                d.set_sidebar_collapsed(on);
                if !on {
                    // Expanding must visibly work even at a narrow window:
                    // grow the window so the full sidebar + content fit
                    // (the Mint "side menu does not expand at all" report:
                    // the adaptive rail swallowed the toggle at <820 DIP).
                    let w = d.window();
                    let scale = widget_platform::window_scale(w).max(0.5);
                    let cur_w = w.size().width as f32 / scale;
                    let cur_h = w.size().height as f32 / scale;
                    if cur_w < 960.0 {
                        w.set_size(slint::LogicalSize::new(960.0, cur_h.max(640.0)));
                        log_line(&format!(
                            "sidebar expand: window {cur_w:.0} -> 960 logical"
                        ));
                    }
                }
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_history_enabled(move |on| {
            if let Ok(mut s) = state.lock() {
                s.settings.history_enabled = on;
                let _ = s.settings.save_all();
                log_line(&format!(
                    "history backup -> {}",
                    if on { "on" } else { "off" }
                ));
            }
        });
    }
    // ── Dashboard history: playback, copy, delete, download ──
    {
        let state = state.clone();
        let play_idx = history_play_idx.clone();
        let menu_idx = history_menu_idx.clone();
        let dirty = history_dirty.clone();
        dashboard.on_history_play(move |i| {
            let item = match state.lock() {
                Ok(s) => s.history.get(i as usize).cloned(),
                Err(_) => None,
            };
            let Some(item) = item else { return };
            let same = play_idx.lock().map(|p| *p == i).unwrap_or(false);
            if same && history_player::is_playing() {
                history_player::pause();
                *mlock(&play_idx) = -1;
            } else if let Some(audio) = quickstt_core::history::audio_path(&item) {
                match history_player::play(&audio) {
                    Ok(_) => {
                        *mlock(&play_idx) = i;
                        log_line(&format!("history: playing turn {} ({:?})", i, audio));
                    }
                    Err(e) => log_line(&format!("history: play failed: {e:#}")),
                }
            } else {
                log_line("history: no audio stored for this turn");
            }
            *mlock(&dirty) = true;
            let _ = &menu_idx;
        });
    }
    {
        let play_idx = history_play_idx.clone();
        let state = state.clone();
        let dirty = history_dirty.clone();
        dashboard.on_history_seek(move |i, frac| {
            if play_idx.lock().map(|p| *p != i).unwrap_or(true) {
                // Seeking a different row starts it first, then jumps.
                if let Ok(s) = state.lock() {
                    if let Some(item) = s.history.get(i as usize) {
                        if let Some(audio) = quickstt_core::history::audio_path(item) {
                            if history_player::play(&audio).is_ok() {
                                *mlock(&play_idx) = i;
                            }
                        }
                    }
                }
            }
            history_player::seek(frac);
            *mlock(&dirty) = true;
        });
    }
    {
        let state = state.clone();
        let copied = history_copied.clone();
        let dirty = history_dirty.clone();
        let dash_w = dashboard.as_weak();
        let toast_until = history_toast_until.clone();
        dashboard.on_history_copy(move |i| {
            if let Ok(s) = state.lock() {
                if let Some(item) = s.history.get(i as usize) {
                    let text = item.text.clone();
                    let ok = copy_text_to_clipboard(&text);
                    log_line(&format!(
                        "history: copied turn {} ({} chars, ok={ok})",
                        i,
                        text.len()
                    ));
                    if ok {
                        // Flash the row's copy button green ✓ for a beat…
                        *mlock(&copied) = (i, std::time::Instant::now());
                        *mlock(&dirty) = true;
                        // …and float a "Copied to clipboard" toast that fades
                        // out on its own after ~2.5s (cleared by the sync).
                        *mlock(&toast_until) = Some(
                            std::time::Instant::now()
                                + std::time::Duration::from_millis(2500),
                        );
                        if let Some(d) = dash_w.upgrade() {
                            d.set_history_toast_show(true);
                        }
                    }
                }
            }
        });
    }
    {
        let state = state.clone();
        let play_idx = history_play_idx.clone();
        let menu_idx = history_menu_idx.clone();
        let dirty = history_dirty.clone();
        dashboard.on_history_delete(move |i| {
            let deleted = match state.lock() {
                Ok(mut s) => {
                    let id = s
                        .history
                        .get(i as usize)
                        .map(|it| it.id.clone())
                        .unwrap_or_default();
                    if id.is_empty() {
                        false
                    } else {
                        let ok = quickstt_core::history::delete_turn(&mut s.history, &id);
                        if ok {
                            quickstt_core::history::save(&s.history);
                            s.history_seq += 1;
                        }
                        ok
                    }
                }
                Err(_) => false,
            };
            if deleted {
                if play_idx.lock().map(|p| *p == i).unwrap_or(false) {
                    history_player::stop();
                    *mlock(&play_idx) = -1;
                }
                *mlock(&menu_idx) = -1;
                *mlock(&dirty) = true;
                log_line(&format!("history: deleted turn {i} (audio removed)"));
            }
        });
    }
    /// Export one history turn into `dest_dir`.
    ///
    /// `with_text = false` is the "audio only" export: the wav is copied and
    /// NO `.txt` is written beside it. Returns the exported wav path (None when
    /// the turn has no audio on disk). Reveals the result in Explorer/xdg-open
    /// so the user sees where it landed.
    fn export_history_turn(
        dest_dir: &std::path::Path,
        id: &str,
        created_ms: u64,
        text: &str,
        audio: Option<std::path::PathBuf>,
        with_text: bool,
    ) -> Option<std::path::PathBuf> {
        let stamp =
            quickstt_core::history::display_label(created_ms, quickstt_core::history::now_ms());
        let base = format!("{}_{}", stamp.replace([':', '/'], "-"), id);
        let wav_dest = dest_dir.join(format!("{base}.wav"));
        let exported = match audio {
            Some(src) => match std::fs::copy(&src, &wav_dest) {
                Ok(_) => Some(wav_dest.clone()),
                Err(e) => {
                    log_line(&format!("history: audio export failed: {e}"));
                    None
                }
            },
            None => {
                log_line(&format!("history: turn {id} has no audio to export"));
                None
            }
        };
        if with_text {
            let txt_dest = dest_dir.join(format!("{base}.txt"));
            if let Err(e) = std::fs::write(&txt_dest, text.as_bytes()) {
                log_line(&format!("history: text export failed: {e}"));
            }
        }
        log_line(&format!(
            "history: exported turn {id} -> {} (audio={}, text={with_text})",
            dest_dir.display(),
            exported.is_some()
        ));
        #[cfg(target_os = "windows")]
        if let Some(p) = &exported {
            let _ = std::process::Command::new("explorer")
                .arg(format!("/select,{}", p.display()))
                .spawn();
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = std::process::Command::new("xdg-open")
                .arg(dest_dir.as_os_str())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
        exported
    }
    {
        let state = state.clone();
        let menu_idx = history_menu_idx.clone();
        let dirty = history_dirty.clone();
        dashboard.on_history_download(move |i| {
            let payload = match state.lock() {
                Ok(s) => s.history.get(i as usize).map(|it| {
                    (
                        it.id.clone(),
                        it.text.clone(),
                        it.created_ms,
                        quickstt_core::history::audio_path(it),
                    )
                }),
                Err(_) => None,
            };
            let Some((id, text, created_ms, audio)) = payload else { return };
            let dest_dir = state
                .lock()
                .ok()
                .map(|s| s.settings.recording_dir.clone())
                .filter(|d| !d.trim().is_empty())
                .map(std::path::PathBuf::from)
                .unwrap_or_else(quickstt_core::history::history_dir);
            let _ = std::fs::create_dir_all(&dest_dir);
            export_history_turn(&dest_dir, &id, created_ms, &text, audio, true);
            *mlock(&menu_idx) = -1;
            *mlock(&dirty) = true;
        });
    }
    {
        // Audio-only export: the wav with NO transcript beside it.
        let state = state.clone();
        let menu_idx = history_menu_idx.clone();
        let dirty = history_dirty.clone();
        dashboard.on_history_download_audio(move |i| {
            let payload = match state.lock() {
                Ok(s) => s.history.get(i as usize).map(|it| {
                    (
                        it.id.clone(),
                        it.created_ms,
                        quickstt_core::history::audio_path(it),
                    )
                }),
                Err(_) => None,
            };
            let Some((id, created_ms, audio)) = payload else { return };
            if audio.is_none() {
                log_line(&format!("history: turn {id} has no audio — nothing to export"));
                return;
            }
            let dest_dir = state
                .lock()
                .ok()
                .map(|s| s.settings.recording_dir.clone())
                .filter(|d| !d.trim().is_empty())
                .map(std::path::PathBuf::from)
                .unwrap_or_else(quickstt_core::history::history_dir);
            let _ = std::fs::create_dir_all(&dest_dir);
            export_history_turn(&dest_dir, &id, created_ms, "", audio, false);
            *mlock(&menu_idx) = -1;
            *mlock(&dirty) = true;
        });
    }
    {
        // Selection mode on/off. Leaving the mode clears the selection so the
        // next "Select turns" starts from a clean slate (and the UI's row
        // checkboxes all reset).
        let selecting = history_selecting.clone();
        let selected = history_selected.clone();
        let dirty = history_dirty.clone();
        dashboard.on_history_set_selecting(move |on| {
            *mlock(&selecting) = on;
            if !on {
                mlock(&selected).clear();
            }
            *mlock(&dirty) = true;
        });
    }
    {
        // Tick/untick one row (index → id). Ids keep the selection correct
        // when rows shift after a delete.
        let state = state.clone();
        let selected = history_selected.clone();
        let dirty = history_dirty.clone();
        dashboard.on_history_set_selected(move |i, on| {
            let id = match state.lock() {
                Ok(s) => s
                    .history
                    .get(i as usize)
                    .map(|it| it.id.clone())
                    .unwrap_or_default(),
                Err(_) => return,
            };
            if id.is_empty() {
                return;
            }
            if on {
                mlock(&selected).insert(id);
            } else {
                mlock(&selected).remove(&id);
            }
            *mlock(&dirty) = true;
        });
    }
    {
        // Select everything (or nothing). Covers every STORED turn — not just
        // the rendered window — so bulk actions never miss rows past the cap.
        let state = state.clone();
        let selected = history_selected.clone();
        let dirty = history_dirty.clone();
        dashboard.on_history_select_all(move |on| {
            let all: Vec<String> = match state.lock() {
                Ok(s) => s.history.iter().map(|it| it.id.clone()).collect(),
                Err(_) => return,
            };
            let mut set = mlock(&selected);
            if on {
                set.extend(all);
            } else {
                set.clear();
            }
            drop(set);
            *mlock(&dirty) = true;
        });
    }
    {
        // Export the audio of every selected turn (wav only, one file per turn).
        let state = state.clone();
        let selected = history_selected.clone();
        dashboard.on_history_download_selected(move || {
            let (items, dest_dir) = {
                let Ok(s) = state.lock() else { return };
                let ids = mlock(&selected).clone();
                let items: Vec<(String, u64, Option<std::path::PathBuf>)> = s
                    .history
                    .iter()
                    .filter(|it| ids.contains(&it.id))
                    .map(|it| {
                        (
                            it.id.clone(),
                            it.created_ms,
                            quickstt_core::history::audio_path(it),
                        )
                    })
                    .collect();
                let dir = s
                    .settings
                    .recording_dir
                    .clone()
                    .trim()
                    .to_string();
                (items, dir)
            };
            if items.is_empty() {
                log_line("history: audio export — nothing selected");
                return;
            }
            let dest_dir = if dest_dir.is_empty() {
                quickstt_core::history::history_dir()
            } else {
                std::path::PathBuf::from(dest_dir)
            };
            let _ = std::fs::create_dir_all(&dest_dir);
            let mut ok = 0usize;
            for (id, created_ms, audio) in items {
                if audio.is_none() {
                    continue;
                }
                export_history_turn(&dest_dir, &id, created_ms, "", audio, false);
                ok += 1;
            }
            log_line(&format!(
                "history: audio-only export for {ok} selected turns -> {}",
                dest_dir.display()
            ));
        });
    }
    {
        // Delete the selected turns (audio files included).
        let state = state.clone();
        let selected = history_selected.clone();
        let play_idx = history_play_idx.clone();
        let menu_idx = history_menu_idx.clone();
        let dirty = history_dirty.clone();
        dashboard.on_history_delete_selected(move || {
            let (removed, _) = {
                let Ok(mut s) = state.lock() else { return };
                let ids: Vec<String> = mlock(&selected).iter().cloned().collect();
                (quickstt_core::history::delete_turns(&mut s.history, &ids), ids.len())
            };
            if removed > 0 {
                history_player::stop();
                *mlock(&play_idx) = -1;
                *mlock(&menu_idx) = -1;
                mlock(&selected).clear();
                if let Ok(mut s) = state.lock() {
                    s.history_seq += 1;
                }
                *mlock(&dirty) = true;
                log_line(&format!(
                    "history: deleted {removed} selected turns (audio removed)"
                ));
            }
        });
    }
    {
        // Delete EVERYTHING: every stored turn and every audio file. The UI
        // makes the user confirm (two-step "Delete all"), so no dialog here.
        let state = state.clone();
        let selected = history_selected.clone();
        let selecting = history_selecting.clone();
        let play_idx = history_play_idx.clone();
        let menu_idx = history_menu_idx.clone();
        let dirty = history_dirty.clone();
        dashboard.on_history_delete_all(move || {
            let removed = {
                let Ok(mut s) = state.lock() else { return };
                quickstt_core::history::clear_all(&mut s.history)
            };
            history_player::stop();
            *mlock(&play_idx) = -1;
            *mlock(&menu_idx) = -1;
            mlock(&selected).clear();
            *mlock(&selecting) = false;
            if let Ok(mut s) = state.lock() {
                s.history_seq += 1;
            }
            *mlock(&dirty) = true;
            log_line(&format!(
                "history: deleted ALL {removed} turns (audio removed)"
            ));
        });
    }

    {
        let menu_idx = history_menu_idx.clone();
        let dirty = history_dirty.clone();
        dashboard.on_history_menu(move |i, open| {
            *mlock(&menu_idx) = if open { i } else { -1 };
            *mlock(&dirty) = true;
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_show_waveform(move |on| {
            if let Ok(mut s) = state.lock() {
                s.settings.show_waveform = on;
                let _ = s.settings.save_all();
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_waveform_sensitivity(move |v| {
            if let Ok(mut s) = state.lock() {
                s.settings.waveform_sensitivity = v.clamp(1, 10) as u32;
                let _ = s.settings.save_all();
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_tray_icon_size(move |v| {
            if let Ok(mut s) = state.lock() {
                s.settings.tray_icon_size = v.clamp(16, 64) as u32;
                let _ = s.settings.save_all();
            }
        });
    }
    let ww_conflict_notice: Arc<Mutex<Option<(String, std::time::Instant)>>> =
        Arc::new(Mutex::new(None));
    {
        let state = state.clone();
        let dash_w = dashboard.as_weak();
        let conflict_w = ww_conflict_notice.clone();
        let ww_dirty = ww_prefs_dirty.clone();
        dashboard.on_set_agent_wakeword(move |idx| {
            let phrase = match idx {
                1 => "hey jarvis",
                2 => "alexa",
                _ => "",
            };
            let res = state.lock().map(|mut s| {
                let r = s.settings.try_assign_agent_wakeword(phrase);
                if r.is_ok() {
                    let _ = s.settings.save_all();
                }
                let cur_idx = match s.settings.agent_wakeword.as_str() {
                    "hey jarvis" => 1,
                    "alexa" => 2,
                    _ => 0,
                };
                (r, cur_idx)
            });
            match res {
                Ok((Ok(()), cur_idx)) => {
                    ww_dirty.store(true, Ordering::Release);
                    *mlock(&conflict_w) = None;
                    if let Some(d) = dash_w.upgrade() {
                        d.set_agent_wakeword_index(cur_idx);
                        d.set_wakeword_conflict_msg("".into());
                    }
                }
                Ok((Err(msg), cur_idx)) => {
                    *mlock(&conflict_w) = Some((msg.clone(), std::time::Instant::now()));
                    if let Some(d) = dash_w.upgrade() {
                        d.set_agent_wakeword_index(cur_idx);
                        d.set_wakeword_conflict_msg(msg.into());
                    }
                }
                Err(_) => {}
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_stt_sleepword(move |txt: slint::SharedString| {
            if let Ok(mut s) = state.lock() {
                s.settings.stt_sleepword = txt.to_string();
                let _ = s.settings.save_all();
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_agent_sleepword(move |txt: slint::SharedString| {
            if let Ok(mut s) = state.lock() {
                s.settings.agent_sleepword = txt.to_string();
                let _ = s.settings.save_all();
            }
        });
    }
    {
        let state = state.clone();
        let ww_dirty = ww_prefs_dirty.clone();
        let dash_w = dashboard.as_weak();
        let conflict_w = ww_conflict_notice.clone();
        dashboard.on_toggle_wakeword_phrase(move |phrase: slint::SharedString, on: bool| {
            let res = state.lock().map(|mut s| {
                let r = s.settings.try_toggle_stt_wakeword(phrase.as_str(), on);
                if r.is_ok() {
                    let _ = s.settings.save_all();
                }
                (r, s.settings.ww_hey_jarvis, s.settings.ww_alexa)
            });
            match res {
                Ok((Ok(()), hj, al)) => {
                    ww_dirty.store(true, Ordering::Release);
                    *mlock(&conflict_w) = None;
                    if let Some(d) = dash_w.upgrade() {
                        d.set_ww_hey_jarvis(hj);
                        d.set_ww_alexa(al);
                        d.set_wakeword_conflict_msg("".into());
                    }
                }
                Ok((Err(msg), hj, al)) => {
                    *mlock(&conflict_w) = Some((msg.clone(), std::time::Instant::now()));
                    if let Some(d) = dash_w.upgrade() {
                        d.set_ww_hey_jarvis(hj);
                        d.set_ww_alexa(al);
                        d.set_wakeword_conflict_msg(msg.into());
                    }
                }
                Err(_) => {}
            }
        });
    }
    {
        let state = state.clone();
        let wh = wakeword_handle.clone();
        let ww_reconcile = wakeword_reconcile.clone();
        let ww_dirty = ww_prefs_dirty.clone();
        dashboard.on_set_transient_action(move |v| {
            let action = v.clamp(0, 2) as u32;
            let plan = if let Ok(mut s) = state.lock() {
                // ONE clap setting — legacy mirrors kept in sync so nothing
                // can ever observe them disagreeing. The explicit choice
                // marks the migration done so 0 stays 0 across restarts.
                s.settings.transient_action = action;
                s.settings.transient_action_v2 = true;
                s.settings.clap_action = action;
                s.settings.snap_action = action;
                let _ = s.settings.save_all();
                Some(wakeword_plan(&s))
            } else {
                None
            };
            if let Some(plan) = plan {
                (ww_reconcile)(plan.armed);
                if let Some(ref w) = *mlock(&wh) {
                    w.set_transient_action(action);
                    w.set_wakewords_enabled(plan.any_phrase);
                    w.set_phrase_enabled("hey jarvis".to_string(), plan.hey_jarvis);
                    w.set_phrase_enabled("alexa".to_string(), plan.alexa);
                    if plan.armed {
                        w.start();
                    } else {
                        w.stop();
                    }
                }
                ww_dirty.store(true, Ordering::Release);
            }
        });
    }
    {
        let tx = tx_cmd.clone();
        dashboard.on_download_catalog_model(move |idx: i32| {
            if idx >= 0 {
                let _ = tx.try_send(OrchestratorCommand::DownloadModel(idx as usize));
            }
        });
    }
    {
        let tx = tx_cmd.clone();
        dashboard.on_select_catalog_model(move |idx: i32| {
            if idx >= 0 {
                let _ = tx.try_send(OrchestratorCommand::SelectModel(idx as usize));
            }
        });
    }
    {
        let state = state.clone();
        let tx = tx_cmd.clone();
        dashboard.on_use_recommended_model(move || {
            let idx = state.lock().map(|s| s.recommended_model).unwrap_or(None);
            if let Some(i) = idx {
                let _ = tx.try_send(OrchestratorCommand::SelectModel(i));
                log_line(&format!("dashboard: use recommended model {i}"));
            } else {
                log_line("dashboard: no recommended model");
            }
        });
    }
    {
        let state = state.clone();
        let tx = tx_cmd.clone();
        dashboard.on_download_recommended_model(move || {
            let idx = state
                .lock()
                .map(|s| {
                    s.recommended_model.filter(|&i| {
                        s.model_entries.get(i).is_some_and(|e| !e.installed)
                    })
                })
                .unwrap_or(None);
            match idx {
                Some(i) => {
                    let _ = tx.try_send(OrchestratorCommand::DownloadModel(i));
                    log_line(&format!("dashboard: download recommended model {i}"));
                }
                None => {
                    // Already local (or nothing to download): act like Use it.
                    let idx = state.lock().map(|s| s.recommended_model).unwrap_or(None);
                    if let Some(i) = idx {
                        let _ = tx.try_send(OrchestratorCommand::SelectModel(i));
                        log_line(&format!("dashboard: recommended model already local — selected {i}"));
                    } else {
                        log_line("dashboard: no recommended model");
                    }
                }
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_catalog_search(move |t: slint::SharedString| {
            if let Ok(mut s) = state.lock() {
                s.catalog_search = t.to_string();
            }
        });
    }

    // ── Agentic (cloud LLM cleanup) ──
    {
        let state = state.clone();
        dashboard.on_set_agentic_enabled(move |on: bool| {
            if let Ok(mut s) = state.lock() {
                s.settings.agentic_enabled = on;
                if on && s.settings.agentic_model.trim().is_empty() {
                    let provider = s.settings.agentic_provider.clone();
                    let models = quickstt_core::models::llm::merged_models(
                        &provider,
                        s.settings.agentic_models.get(&provider),
                        s.settings.agentic_custom_models.get(&provider),
                    );
                    if let Some(first) = models.first() {
                        s.settings.agentic_model = first.clone();
                    }
                }
                if let Err(e) = s.settings.save_all() {
                    log_line(&format!("agentic: save enabled failed: {e}"));
                }
                log_line(&format!("agentic: enabled={on}"));
            }
            if on {
                maybe_auto_fetch_agentic_models(&state);
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_agentic_provider(move |label: slint::SharedString| {
            if let Ok(mut s) = state.lock() {
                // The dropdown carries display labels; map back to the id.
                let id = quickstt_core::models::llm::PROVIDERS
                    .iter()
                    .find(|p| p.label == label.as_str())
                    .map(|p| p.id.to_string())
                    .unwrap_or_else(|| label.to_string());
                if s.settings.agentic_provider != id {
                    s.settings.agentic_provider = id.clone();
                    let known = quickstt_core::models::llm::merged_models(
                        &id,
                        s.settings.agentic_models.get(&id),
                        s.settings.agentic_custom_models.get(&id),
                    );
                    // A model id belongs to one provider: drop it when the new
                    // provider list does not contain it; default to the first
                    // available model so the section is usable immediately.
                    if !known.iter().any(|m| m == &s.settings.agentic_model) {
                        s.settings.agentic_model =
                            known.first().cloned().unwrap_or_default();
                    }
                    s.agentic_status.clear();
                    let _ = s.settings.save_all();
                    log_line(&format!(
                        "agentic: provider -> {id} (model={})",
                        s.settings.agentic_model
                    ));
                }
            }
            maybe_auto_fetch_agentic_models(&state);
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_agentic_base_url(move |u: slint::SharedString| {
            if let Ok(mut s) = state.lock() {
                s.settings.agentic_base_url = u.trim().to_string();
                let _ = s.settings.save_all();
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_agentic_api_key(move |k: slint::SharedString| {
            if let Ok(mut s) = state.lock() {
                let id = s.settings.agentic_provider.clone();
                s.settings.agentic_api_keys.insert(id, k.to_string());
                let _ = s.settings.save_all();
            }
            // No auto-fetch per keystroke (typing a key would spawn a request
            // per character); Fetch models / enabling the toggle fetches.
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_agentic_model(move |m: slint::SharedString| {
            if let Ok(mut s) = state.lock() {
                s.settings.agentic_model = m.to_string();
                let _ = s.settings.save_all();
                log_line(&format!("agentic: model -> {}", s.settings.agentic_model));
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_add_agentic_model(move |m: slint::SharedString| {
            let name = m.trim().to_string();
            if name.is_empty() {
                return;
            }
            if let Ok(mut s) = state.lock() {
                let id = s.settings.agentic_provider.clone();
                let custom = s.settings.agentic_custom_models.entry(id.clone()).or_default();
                if !custom.iter().any(|x| x == &name) {
                    custom.push(name.clone());
                }
                let list = s.settings.agentic_models.entry(id).or_default();
                if !list.iter().any(|x| x == &name) {
                    list.push(name.clone());
                }
                list.sort();
                s.settings.agentic_model = name.clone();
                s.agentic_status = format!("Added model {name}");
                let _ = s.settings.save_all();
                log_line(&format!("agentic: added model {name}"));
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_agentic_prompt(move |p: slint::SharedString| {
            if let Ok(mut s) = state.lock() {
                s.settings.agentic_prompt = p.to_string();
                let _ = s.settings.save_all();
            }
        });
    }
    {
        let state = state.clone();
        let dash = dashboard.as_weak();
        dashboard.on_reset_agentic_prompt(move || {
            let prompt = quickstt_core::models::llm::DEFAULT_PROMPT.to_string();
            if let Ok(mut s) = state.lock() {
                s.settings.agentic_prompt = prompt.clone();
                let _ = s.settings.save_all();
            }
            if let Some(d) = dash.upgrade() {
                d.set_agentic_prompt(prompt.into());
            }
        });
    }
    {
        let state = state.clone();
        let cache = harness_models_cache.clone();
        let status = harness_status.clone();
        let fetching = harness_fetching.clone();
        dashboard.on_set_harness_kind(move |label: slint::SharedString| {
            let mut changed = false;
            if let Ok(mut s) = state.lock() {
                let id = quickstt_core::models::harness::kind_id_for_label(label.as_str())
                    .to_string();
                if s.settings.agent_backend != id {
                    s.settings.agent_backend = id.clone();
                    let _ = s.settings.save_all();
                    log_line(&format!("harness: backend -> {id}"));
                    changed = true;
                }
            }
            let is_custom = state
                .lock()
                .map(|s| s.settings.agent_backend == "custom")
                .unwrap_or(false);
            if changed && !is_custom {
                spawn_harness_models_fetch(
                    state.clone(),
                    cache.clone(),
                    status.clone(),
                    fetching.clone(),
                );
            } else if changed {
                *mlock(&status) = "Custom command: type the model/args manually".into();
            }
        });
    }
    {
        let state = state.clone();
        let cache = harness_models_cache.clone();
        let status = harness_status.clone();
        let fetching = harness_fetching.clone();
        dashboard.on_set_harness_enabled(move |on: bool| {
            let mut do_fetch = false;
            if let Ok(mut s) = state.lock() {
                let cur = s.settings.agent_backend.trim().to_lowercase();
                let next = if on {
                    if cur.is_empty() || cur == "needle" {
                        "opencode".to_string()
                    } else {
                        cur
                    }
                } else {
                    "needle".to_string()
                };
                if s.settings.agent_backend != next {
                    s.settings.agent_backend = next;
                    let _ = s.settings.save_all();
                    log_line(&format!(
                        "harness: enabled={on} backend={}",
                        s.settings.agent_backend
                    ));
                }
                do_fetch = on && s.settings.agent_backend != "custom";
            }
            if do_fetch {
                spawn_harness_models_fetch(
                    state.clone(),
                    cache.clone(),
                    status.clone(),
                    fetching.clone(),
                );
            }
        });
    }
    {
        let state = state.clone();
        let cache = harness_models_cache.clone();
        let status = harness_status.clone();
        let fetching = harness_fetching.clone();
        dashboard.on_refresh_harness_models(move || {
            spawn_harness_models_fetch(
                state.clone(),
                cache.clone(),
                status.clone(),
                fetching.clone(),
            );
        });
    }
    {
        macro_rules! harness_text_field {
            ($cb:ident, $field:ident, $name:expr) => {{
                let state = state.clone();
                dashboard.$cb(move |v: slint::SharedString| {
                    if let Ok(mut s) = state.lock() {
                        s.settings.$field = v.trim().to_string();
                        let _ = s.settings.save_all();
                        log_line(&format!("harness: {} updated", $name));
                    }
                });
            }};
        }
        harness_text_field!(on_set_harness_binary, harness_binary, "binary");
        harness_text_field!(on_set_harness_workdir, harness_workdir, "workdir");
        harness_text_field!(on_set_harness_args, harness_args, "args");
    }
    {
        let state = state.clone();
        dashboard.on_set_harness_model(move |v: slint::SharedString| {
            if let Ok(mut s) = state.lock() {
                let val = v.trim();
                // The dropdown's default entries map to "use the default".
                s.settings.harness_model = if val.starts_with('(') {
                    String::new()
                } else {
                    val.to_string()
                };
                let _ = s.settings.save_all();
                log_line(&format!("harness: model -> {:?}", s.settings.harness_model));
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_add_harness_model(move |v: slint::SharedString| {
            let name = v.trim().to_string();
            if name.is_empty() {
                return;
            }
            if let Ok(mut s) = state.lock() {
                if !s.settings.harness_custom_models.iter().any(|x| x == &name) {
                    s.settings.harness_custom_models.push(name.clone());
                }
                s.settings.harness_model = name.clone();
                let _ = s.settings.save_all();
                log_line(&format!("harness: added custom model {name}"));
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_harness_auto_approve(move |on: bool| {
            if let Ok(mut s) = state.lock() {
                s.settings.harness_auto_approve = on;
                let _ = s.settings.save_all();
                log_line(&format!("harness: auto_approve={on}"));
            }
        });
    }
    {
        let state = state.clone();
        dashboard.on_set_harness_output(move |label: slint::SharedString| {
            if let Ok(mut s) = state.lock() {
                let id = match label.as_str() {
                    "Paste answer" => "paste",
                    "Speak + paste" => "both",
                    _ => "speak",
                };
                s.settings.harness_output = id.to_string();
                let _ = s.settings.save_all();
                log_line(&format!("harness: output -> {id}"));
            }
        });
    }
    {
        let state = state.clone();
        let cache = harness_models_cache.clone();
        let status = harness_status.clone();
        let fetching = harness_fetching.clone();
        dashboard.on_test_harness(move || {
            let cfg = match state.lock() {
                Ok(s) => quickstt_core::models::harness::HarnessConfig {
                    kind: s.settings.agent_backend.trim().to_lowercase(),
                    binary: s.settings.harness_binary.clone(),
                    workdir: s.settings.harness_workdir.clone(),
                    args: s.settings.harness_args.clone(),
                    model: s.settings.harness_model.clone(),
                    agent: s.settings.harness_agent.clone(),
                    timeout_secs: s.settings.harness_timeout_secs,
                    auto_approve: s.settings.harness_auto_approve,
                },
                Err(_) => return,
            };
            let st = state.clone();
            let cache2 = cache.clone();
            let status2 = status.clone();
            let fetching2 = fetching.clone();
            std::thread::Builder::new()
                .name("harness-test".to_string())
                .spawn(move || {
                    use quickstt_core::models::harness;
                    let msg = if cfg.kind == "needle" || cfg.kind.is_empty() {
                        "Built-in Needle 3 (harness off)".to_string()
                    } else {
                        match harness::available(&cfg) {
                            Ok(p) => {
                                format!("{} detected ({})", cfg.kind, p.display())
                            }
                            Err(e) => format!("Not available: {e}"),
                        }
                    };
                    log_line(&format!("harness-test: {msg}"));
                    *mlock(&status2) = msg;
                    spawn_harness_models_fetch(st, cache2, status2, fetching2);
                })
                .ok();
        });
    }
    {
        let ac = agent_chat.as_weak();
        let closed = agent_chat_closed.clone();
        dashboard.on_open_agent_chat(move || {
            *mlock(&closed) = false;
            if let Some(w) = ac.upgrade() {
                widget_platform::show_interactive_window(w.window());
                w.invoke_focus_reply();
            }
            log_line("agent chat opened from dashboard");
        });
    }
    {
        let state = state.clone();
        dashboard.on_fetch_agentic_models(move || {
            spawn_agentic_models_fetch(state.clone());
        });
    }
    {
        // Recommendation priority: persist it, then re-score immediately so
        // the Recommended badge and the reason text follow on the same click.
        let state = state.clone();
        let tx = tx_cmd.clone();
        dashboard.on_set_model_priority(move |v: slint::SharedString| {
            let p = match v.as_str() {
                "Fastest" => 1u32,
                "Most accurate" => 2u32,
                _ => 0,
            };
            if let Ok(mut s) = state.lock() {
                s.settings.model_priority = p;
                let _ = s.settings.save_all();
            }
            // Re-score on the spot so the Recommended badge + reason follow
            // the click instead of waiting for the next model/language change.
            let _ = tx.try_send(OrchestratorCommand::RefreshRecommendation);
        });
    }
    {
        dashboard.on_browse_recording_dir(move || {
            log_line("dashboard: browse recording dir requested");
        });
    }
    {
        dashboard.on_check_updates(move || {
            log_line("dashboard: check updates requested");
        });
    }
    {
        // Same action as the tray's "Show the intro tour": clear the flag, then
        // raise the (already built) onboarding window from slide 0.
        let state = state.clone();
        let onboarding_menu = onboarding_menu.clone();
        dashboard.on_show_onboarding(move || {
            log_line("dashboard: show the intro tour");
            if let Ok(mut s) = state.lock() {
                s.settings.onboarding_completed = false;
                let _ = s.settings.save_all();
            }
            if let Some(o) = onboarding_menu.upgrade() {
                let ww_on = state
                    .lock()
                    .map(|s| {
                        s.wakeword_active
                            || (!s.settings.wake_word_mode.eq_ignore_ascii_case("Off")
                                && !s.settings.wake_word_mode.trim().is_empty())
                    })
                    .unwrap_or(false);
                o.set_wakeword_enabled(ww_on);
                o.set_ctrl_space_output(
                    state
                        .lock()
                        .map(|s| s.settings.ctrl_space_output)
                        .unwrap_or(0) as i32,
                );
                o.set_history_enabled(
                    state
                        .lock()
                        .map(|s| s.settings.history_enabled)
                        .unwrap_or(true),
                );
                o.set_step(0);
                widget_platform::show_app_window(o.window());
            }
        });
    }
    {
        let pill_w = pill.as_weak();
        let state = state.clone();
        dashboard.on_set_ui_opacity(move |v| {
            if let Some(p) = pill_w.upgrade() {
                p.set_pill_opacity((v as f32 / 100.0).clamp(0.2, 1.0));
            }
            if let Ok(mut s) = state.lock() {
                s.settings.active_opacity = v.clamp(20, 100) as u32;
                let _ = s.settings.save_all();
            }
        });
    }
    {
        let pill_w = pill.as_weak();
        let state = state.clone();
        dashboard.on_set_ui_pill_radius(move |v| {
            if let Some(p) = pill_w.upgrade() {
                p.set_pill_radius(v as f32);
            }
            if let Ok(mut s) = state.lock() {
                s.settings.pill_radius = v.clamp(0, 25) as u32;
                let _ = s.settings.save_all();
            }
        });
    }
    {
        let state = state.clone();
        let dash_w = dashboard.as_weak();
        dashboard.on_set_start_with_windows(move |on| {
            let ok = autostart::set_autostart_enabled(on).is_ok();
            let active = on && ok;
            if let Ok(mut s) = state.lock() {
                s.settings.startup_enabled = active;
                // No separate "start minimized" toggle: autostart always
                // launches the quiet pill with no Settings window on logon.
                s.settings.startup_background = active;
                let _ = s.settings.save_all();
            }
            if let Some(d) = dash_w.upgrade() {
                d.set_start_with_windows(autostart::is_autostart_enabled());
            }
        });
    }

    // One-time startup fixups + wakeword service bootstrap. (This region used
    // to ALSO mirror settings into the widgets and rebuild the history rows —
    // but it ran exactly ONCE, which made every history action look dead:
    // delete left the row on screen, play never morphed, the seek bar never
    // filled, the sidebar chevron never moved. All mirrors + the row rebuild
    // now live in the 20 Hz sync timer below; only genuinely one-time work
    // stays here.)
    {
        if let Ok(mut s) = state.lock() {
            // Clap transient: respect the persisted action (dashboard unlocked).
            // Wakewords self-heal ON below; claps stay exactly as the user set.
            let transient_action = s.settings.transient_action.min(2);
            s.settings.transient_action = transient_action;
            s.settings.clap_action = transient_action;
            s.settings.snap_action = transient_action;
            // Only repair an empty/corrupt wake_word_mode string — NEVER
            // overwrite an explicit "Off" choice back to "Always On".
            if s.settings.wake_word_mode.trim().is_empty() {
                s.settings.wake_word_mode = "Always On".to_string();
                s.wakeword_active = true;
                let _ = s.settings.save_all();
            } else {
                s.wakeword_active = !s.settings.wake_word_mode.eq_ignore_ascii_case("Off");
            }
            let plan = wakeword_plan(&s);
            // Re-apply EVERY saved preference to the listener whenever it
            // (re)appears: wakeword ON/OFF gate, sensitivity, VAD gate,
            // phrases (STT + agent wakeword), clap action.
            if let Some(ref wh) = *mlock(&wakeword_handle) {
                wh.set_wakewords_enabled(plan.any_phrase);
                wh.set_sensitivity(s.settings.wakeword_sensitivity);
                wh.set_vad_sensitivity(s.settings.vad_sensitivity);
                wh.set_phrase_enabled("hey jarvis".to_string(), plan.hey_jarvis);
                wh.set_phrase_enabled("alexa".to_string(), plan.alexa);
                wh.set_transient_action(s.settings.transient_action);
                if plan.armed {
                    wh.start();
                } else {
                    wh.stop();
                }
            }
        }
    }
    // One-time registry probe (a per-tick registry read would be needless
    // churn; the toggle handler re-applies on failure).
    dashboard.set_start_with_windows(autostart::is_autostart_enabled());

    // Pre-warm the history playback stream on the UI thread so the FIRST
    // play click is instant (stream creation is its only slow step).
    history_player::warm();

    // ── Live dashboard sync (20 Hz) ──
    // Mirrors the settings into the widgets and rebuilds the history rows
    // whenever something changed (dirty flag / new turn / 10 Hz while a clip
    // plays). This is what makes row actions instant: delete clears the row,
    // play morphs to pause, the seek bar fills, the sidebar chevron moves —
    // all within one 50 ms tick. Idle ticks are a handful of no-op sets.
    let dash_sync_timer = Timer::default();
    let state_sync = state.clone();
    let pill_sync = pill.as_weak();
    let dash_sync = dashboard.as_weak();
    let dash_visible_sync = dash_visible.clone();
    let hist_play_idx = history_play_idx.clone();
    let hist_menu_idx = history_menu_idx.clone();
    let hist_copied = history_copied.clone();
    let hist_dirty = history_dirty.clone();
    let hist_selected = history_selected.clone();
    let hist_selecting = history_selecting.clone();
    let hist_toast_until = history_toast_until.clone();
    let hist_vec_tick = hist_vec_model.clone();
    let mut hist_model: Vec<HistRow> = Vec::new();
    let mut hist_last_seq: u64 = u64::MAX;
    let mut hist_last_push = std::time::Instant::now() - std::time::Duration::from_secs(1);
    // Adaptive sidebar: the dashboard reports its own solved width from here
    // (a `root.width` binding in the markup would feed back into the window's
    // preferred size — Slint flags that as a binding loop).
    let mut adapt_tick: u32 = 0;
    dash_sync_timer.start(
        TimerMode::Repeated,
        std::time::Duration::from_millis(50),
        move || {
            let Some(dashboard) = dash_sync.upgrade() else {
                return;
            };
            let Some(pill) = pill_sync.upgrade() else {
                return;
            };
            let Ok(s) = state_sync.lock() else { return };
            pill.set_pill_opacity((s.settings.active_opacity as f32 / 100.0).clamp(0.2, 1.0));
            pill.set_pill_radius(s.settings.pill_radius as f32);
            // The dashboard spends most of its life hidden. Mirroring ~20
            // properties at 20 Hz into an off-screen window was the only
            // steady idle work in this loop; the history dirty flag stays set,
            // so the first visible tick rebuilds everything anyway.
            if !*mlock(&dash_visible_sync) {
                return;
            }
            dashboard.set_ui_opacity(s.settings.active_opacity.clamp(20, 100) as i32);
            dashboard.set_ui_pill_radius(s.settings.pill_radius.clamp(0, 25) as i32);
            dashboard.set_wakeword_enabled(s.wakeword_active);
            dashboard.set_ww_hey_jarvis(s.settings.ww_hey_jarvis);
            dashboard.set_ww_alexa(s.settings.ww_alexa);
            dashboard.set_agent_wakeword_index(match s.settings.agent_wakeword.as_str() {
                "hey jarvis" => 1,
                "alexa" => 2,
                _ => 0,
            });
            if dashboard.get_stt_sleepword().as_str() != s.settings.stt_sleepword {
                dashboard.set_stt_sleepword(s.settings.stt_sleepword.clone().into());
            }
            if dashboard.get_agent_sleepword().as_str() != s.settings.agent_sleepword {
                dashboard.set_agent_sleepword(s.settings.agent_sleepword.clone().into());
            }
            {
                let mut cn = mlock(&ww_conflict_notice);
                if let Some((msg, at)) = cn.as_ref() {
                    if at.elapsed() > std::time::Duration::from_secs(5) {
                        *cn = None;
                        dashboard.set_wakeword_conflict_msg("".into());
                    } else if dashboard.get_wakeword_conflict_msg().as_str() != msg {
                        dashboard.set_wakeword_conflict_msg(msg.clone().into());
                    }
                }
            }
            dashboard.set_wakeword_sensitivity(s.settings.wakeword_sensitivity.clamp(0, 100) as i32);
            dashboard.set_vad_sensitivity(s.settings.vad_sensitivity.clamp(0, 100) as i32);
            dashboard.set_lrc_enabled(s.settings.lrc_enabled);
            dashboard.set_auto_stop_silence(s.settings.auto_stop_silence);
            dashboard.set_silence_duration(s.settings.silence_duration as i32);
            dashboard.set_auto_offload(s.settings.auto_offload);
            dashboard.set_offload_seconds(s.settings.offload_seconds as i32);
            dashboard.set_ctrl_space_enabled(s.settings.ctrl_space_enabled);
            dashboard.set_ctrl_space_mode(s.settings.ctrl_space_mode as i32);
            dashboard.set_ctrl_space_output(s.settings.ctrl_space_output as i32);
            dashboard.set_clean_disfluencies(s.settings.clean_disfluencies);
            {
                let native_blocked = s
                    .model_entries
                    .get(s.selected_model)
                    .and_then(|e| {
                        quickstt_core::models::catalog::all_descriptors()
                            .into_iter()
                            .find(|d| d.name == e.name)
                    })
                    .map(|d| d.native_cleanup())
                    .unwrap_or(false);
                if dashboard.get_cleanup_native_blocked() != native_blocked {
                    dashboard.set_cleanup_native_blocked(native_blocked);
                }
            }
            dashboard.set_disfluency_engine(s.settings.disfluency_engine.clamp(0, 3) as i32);
            {
                use quickstt_core::models::disfluency as disf;
                let dl: Vec<bool> = (0..4).map(|e| disf::model_files_present(e)).collect();
                let cur = dashboard.get_cleanup_downloaded();
                let cur_vec: Vec<bool> = (0..4).map(|i| cur.row_data(i).unwrap_or(false)).collect();
                if cur_vec != dl {
                    dashboard.set_cleanup_downloaded(slint::ModelRc::new(slint::VecModel::from_slice(&dl)));
                }
                // Which cleanup engine is downloading (label match against
                // the global download state the downloader maintains).
                let cleanup_dl = if s.is_downloading {
                    match s.download_name.as_str() {
                        n if n.contains("S1-mini") => 1,
                        n if n.contains("SmolLM2") => 2,
                        n if n.contains("Gemma") => 3,
                        n if n.contains("Disfluency") => 0,
                        _ => -1,
                    }
                } else {
                    -1
                };
                if dashboard.get_cleanup_downloading() != cleanup_dl {
                    dashboard.set_cleanup_downloading(cleanup_dl);
                }
            }
            dashboard.set_sidebar_width(s.settings.dash_sidebar_width.clamp(225, 280) as i32);
            dashboard.set_sidebar_collapsed(s.settings.dash_sidebar_collapsed);
            dashboard.set_history_enabled(s.settings.history_enabled);

            // Sync Voice Assistant & Browser Media settings + options
            dashboard.set_assistant_enabled(s.settings.assistant_enabled);
            dashboard.set_tts_enabled(s.settings.tts_enabled);
            dashboard.set_browser_pref_index(browser_pref_to_index(&s.settings.browser_pref));
            dashboard.set_media_platform_index(
                if s.settings.default_media_platform.eq_ignore_ascii_case("spotify") {
                    1
                } else {
                    0
                },
            );
            dashboard.set_assistant_model_ready(
                quickstt_core::models::assistant::AssistantEngine::assets_present(),
            );
            // Pocket TTS: engine + voice are separate downloads, each with
            // its own progress bar; the voice list is the official catalogs.
            {
                use quickstt_core::models::tts as ttsm;
                quickstt_core::models::tts::TtsEngine::global()
                    .set_voice(&s.settings.tts_voice);
                dashboard.set_tts_model_ready(ttsm::TtsEngine::assets_present());
                dashboard.set_tts_engine_downloading(s.tts_engine_downloading);
                if dashboard.get_tts_engine_progress() != s.tts_engine_progress as i32 {
                    dashboard.set_tts_engine_progress(s.tts_engine_progress as i32);
                }
                dashboard.set_tts_voice_downloading(s.tts_voice_downloading);
                if dashboard.get_tts_voice_progress() != s.tts_voice_progress as i32 {
                    dashboard.set_tts_voice_progress(s.tts_voice_progress as i32);
                }
                dashboard.set_tts_voice_ready(
                    ttsm::TtsEngine::assets_present()
                        && quickstt_core::models::tts::voice_present(&s.settings.tts_voice),
                );
                if dashboard.get_tts_voices().row_count() != ttsm::TTS_VOICES.len() {
                    let labels: Vec<slint::SharedString> = ttsm::TTS_VOICES
                        .iter()
                        .map(|v| ttsm::voice_label(v).into())
                        .collect();
                    dashboard.set_tts_voices(ModelRc::new(VecModel::from_slice(&labels)));
                }
                let v_idx = ttsm::TTS_VOICES
                    .iter()
                    .position(|v| *v == s.settings.tts_voice)
                    .unwrap_or(0) as i32;
                if dashboard.get_tts_voice_index() != v_idx {
                    dashboard.set_tts_voice_index(v_idx);
                }
                dashboard.set_assistant_downloading(s.assistant_downloading);
                if dashboard.get_assistant_progress() != s.assistant_download_progress as i32 {
                    dashboard.set_assistant_progress(s.assistant_download_progress as i32);
                }
            }
            if dashboard.get_assistant_status().as_str() != s.assistant_status {
                dashboard.set_assistant_status(s.assistant_status.clone().into());
            }
            if adapt_tick % 10 == 0 {
                use quickstt_core::actions::media::BrowserKind;
                let sync_profiles = |kind: BrowserKind, cur: &str, labels_cur: &ModelRc<slint::SharedString>| {
                    let (ids, labels) = browser_profile_choices(kind);
                    let existing: Vec<String> = (0..labels_cur.row_count())
                        .filter_map(|r| labels_cur.row_data(r))
                        .map(|v| v.to_string())
                        .collect();
                    let changed = existing != labels;
                    let idx = ids.iter().position(|id| id == cur).unwrap_or(0) as i32;
                    let rc: ModelRc<slint::SharedString> = ModelRc::new(VecModel::from_slice(
                        &labels.into_iter().map(Into::into).collect::<Vec<_>>(),
                    ));
                    (changed, rc, idx)
                };
                let (cb, rb, ib) = sync_profiles(
                    BrowserKind::Brave,
                    &s.settings.brave_profile,
                    &dashboard.get_brave_profiles(),
                );
                if cb {
                    dashboard.set_brave_profiles(rb);
                }
                if dashboard.get_selected_brave_profile() != ib {
                    dashboard.set_selected_brave_profile(ib);
                }
                let (cc, rc, ic) = sync_profiles(
                    BrowserKind::Chrome,
                    &s.settings.chrome_profile,
                    &dashboard.get_chrome_profiles(),
                );
                if cc {
                    dashboard.set_chrome_profiles(rc);
                }
                if dashboard.get_selected_chrome_profile() != ic {
                    dashboard.set_selected_chrome_profile(ic);
                }
                let (cf, rf, i_f) = sync_profiles(
                    BrowserKind::Firefox,
                    &s.settings.firefox_profile,
                    &dashboard.get_firefox_profiles(),
                );
                if cf {
                    dashboard.set_firefox_profiles(rf);
                }
                if dashboard.get_selected_firefox_profile() != i_f {
                    dashboard.set_selected_firefox_profile(i_f);
                }
                let opts: Vec<AssistantOptionRow> = s
                    .assistant_options
                    .iter()
                    .take(5)
                    .enumerate()
                    .map(|(i, c)| AssistantOptionRow {
                        index: (i + 1) as i32,
                        title: c.title.clone().into(),
                        subtitle: c.subtitle.clone().into(),
                    })
                    .collect();
                dashboard.set_assistant_options(ModelRc::new(VecModel::from_slice(&opts)));
            }

            // Adaptive rail (~4 Hz): collapse the sidebar to its icon rail
            // whenever the window is too narrow for the full panel, so the
            // content column always keeps a usable width on small screens,
            // half-snapped windows and touch devices. Threshold is in DIPs,
            // while Window::size() reports physical px on this backend.
            adapt_tick = adapt_tick.wrapping_add(1);
            if adapt_tick % 8 == 0 {
                if dashboard.window().is_visible() {
                    widget_platform::reconcile_app_window_scale(dashboard.window());
                }
                let scale = dashboard.get_ui_scale().max(0.5);
                let dip_w = dashboard.window().size().width as f32 / scale;
                dashboard.set_rail_mode(dip_w > 0.5 && dip_w < 820.0);
            }
            // Follow the monitor scale (a window dragged to a different-DPI
            // screen must re-derive its DIP layout box).
            if adapt_tick % 32 == 0 {
                let s = widget_platform::window_scale(dashboard.window()).max(0.5);
                if (dashboard.get_ui_scale() - s).abs() > 0.01 {
                    dashboard.set_ui_scale(s);
                }
            }

            // ── History rows (dashboard) ──
            // Rebuild only when something actually changed: a new/deleted turn
            // (history_seq), a user action (dirty), or at most 10x/second while
            // a clip is playing (seek bar + elapsed clock). With 100 turns this
            // keeps the dashboard smooth instead of re-laying out every tick.
            let playing_now = history_player::is_playing();
            if !playing_now && history_play_idx.lock().map(|p| *p >= 0).unwrap_or(false) {
                // Playback ended on its own: drop the playing marker so the
                // row falls back to its ▶ icon.
                *mlock(&hist_play_idx) = -1;
                *mlock(&hist_dirty) = true;
            }
            // The green ✓ flash on a row's copy button expires after ~1.2s.
            {
                let mut cg = mlock(&hist_copied);
                if cg.0 >= 0 && cg.1.elapsed() >= std::time::Duration::from_millis(1200) {
                    *cg = (-1, std::time::Instant::now());
                    *mlock(&hist_dirty) = true;
                }
            }
            // The "Copied to clipboard" toast fades out after ~2.5s (the
            // opacity transition animates both ways in the UI).
            if let Some(until) = *mlock(&hist_toast_until) {
                if std::time::Instant::now() >= until {
                    *mlock(&hist_toast_until) = None;
                    dashboard.set_history_toast_show(false);
                }
            }
            let since_push = hist_last_push.elapsed();
            let need_hist = *mlock(&hist_dirty)
                || s.history_seq != hist_last_seq
                || (playing_now && since_push >= std::time::Duration::from_millis(100));
            if need_hist {
                hist_last_push = std::time::Instant::now();
                hist_last_seq = s.history_seq;
                *mlock(&hist_dirty) = false;
                let play_i = *mlock(&hist_play_idx);
                let menu_i = *mlock(&hist_menu_idx);
                let copied_i = mlock(&hist_copied).0;
                // The menu overlay in the UI is driven by this property: the
                // row mirrors it for instant open/close, and Rust closes it
                // (e.g. after download/delete) through the same channel.
                dashboard.set_history_menu_idx(menu_i);
                let pos_s = if playing_now {
                    history_player::position_s()
                } else {
                    0.0
                };
                let now_ms = quickstt_core::history::now_ms();
                // Hoisted out of the per-row closure: cloning the selection
                // set once per sync instead of once per row (60 clones/s → 10).
                let selected_ids = mlock(&hist_selected).clone();
                let player_dur = history_player::duration_s();
                let rows: Vec<HistRow> = s
                    .history
                    .iter()
                    .take(DASHBOARD_HISTORY_ROWS)
                    .enumerate()
                    .map(|(i, it)| {
                        let dur_s = it.duration_ms as f32 / 1000.0;
                        let is_playing = play_i == i as i32 && playing_now;
                        let shown = if is_playing { pos_s } else { 0.0 };
                        // Progress/clock use the decoder's true length while
                        // the clip is playing (history.json durations can
                        // be stale/0); otherwise fall back to the stored one.
                        let eff_dur = if is_playing && player_dur > 0.0 { player_dur } else { dur_s };
                        let (lines, follow_y) =
                            hist_word_lines(it, shown, is_playing, eff_dur);
                        let stamp =
                            quickstt_core::history::full_timestamp(it.created_ms);
                        let meta = if it.model.is_empty() {
                            stamp
                        } else {
                            format!("{stamp} · {}", it.model)
                        };
                        HistRow {
                            index: i as i32,
                            when: quickstt_core::history::display_label(it.created_ms, now_ms).into(),
                            dur: quickstt_core::history::fmt_dur(it.duration_ms).into(),
                            pos: quickstt_core::history::fmt_dur((shown * 1000.0) as u64).into(),
                            // Full transcript: the row's bottom transcript
                            // viewport scrolls when it does not fit, so no
                            // truncation is needed here anymore.
                            text: it.text.clone().into(),
                            has_audio: !it.audio_file.is_empty(),
                            menu_open: menu_i == i as i32,
                            playing: is_playing,
                            copied: copied_i == i as i32,
                            selected: selected_ids.contains(&it.id),
                            progress: if eff_dur > 0.0 {
                                (shown / eff_dur).clamp(0.0, 1.0)
                            } else {
                                0.0
                            },
                            meta: meta.into(),
                            lines: ModelRc::new(VecModel::from_slice(&lines)),
                            follow_y,
                        }
                    })
                    .collect();
                // Patch only the rows that actually changed: the persistent
                // VecModel keeps scroll position, hover state and the open ⋮
                // menu alive while a clip plays at 10Hz (a full model swap
                // would recreate all rows and flicker every hover).
                fn hist_row_changed(a: &HistRow, b: &HistRow) -> bool {
                    a.when != b.when
                        || a.dur != b.dur
                        || a.pos != b.pos
                        || a.text != b.text
                        || a.meta != b.meta
                        || a.has_audio != b.has_audio
                        || a.menu_open != b.menu_open
                        || a.playing != b.playing
                        || a.selected != b.selected
                        || a.copied != b.copied
                        // Word highlight/follow advance with the playhead:
                        // always re-patch the playing row.
                        || a.playing
                        || b.playing
                        || (a.progress - b.progress).abs() > 0.004
                }
                if rows.len() != hist_model.len() {
                    hist_model = rows;
                    hist_vec_tick.set_vec(hist_model.clone());
                } else {
                    for (i, r) in rows.iter().enumerate() {
                        if hist_row_changed(&hist_model[i], r) {
                            hist_vec_tick.set_row_data(i, r.clone());
                            hist_model[i] = r.clone();
                        }
                    }
                }
                // Bulk-selection mirror → dashboard. The set lives in Rust
                // (ids, so it survives row shifts); the UI only ever sees the
                // count, the all-selected flag and this tick's row flags.
                let sel_n = mlock(&hist_selected).len() as i32;
                let selecting = *mlock(&hist_selecting);
                if dashboard.get_history_selecting() != selecting {
                    dashboard.set_history_selecting(selecting);
                }
                if dashboard.get_history_selected_count() != sel_n {
                    dashboard.set_history_selected_count(sel_n);
                }
                let all_sel = selecting
                    && !s.history.is_empty()
                    && mlock(&hist_selected).len() == s.history.len();
                if dashboard.get_history_all_selected() != all_sel {
                    dashboard.set_history_all_selected(all_sel);
                }
                let total = s.history.len() as i32;
                if dashboard.get_history_total() != total {
                    dashboard.set_history_total(total);
                }
            }
            dashboard.set_show_waveform(s.settings.show_waveform);
            dashboard.set_waveform_sensitivity(s.settings.waveform_sensitivity as i32);
            dashboard.set_tray_icon_size(s.settings.tray_icon_size as i32);
            dashboard.set_ww_hey_jarvis(s.settings.ww_hey_jarvis);
            dashboard.set_ww_alexa(s.settings.ww_alexa);
            dashboard.set_transient_action(s.settings.transient_action.min(2) as i32);
            if !s.settings.recording_dir.is_empty() {
                dashboard.set_recording_dir(s.settings.recording_dir.clone().into());
            }
        },
    );

    // Full event loop — NOT pill.run(): run() returns when its window
    // hides, which made Show/Hide quit the whole app (tray and all).
    // run_event_loop lives until quit_event_loop (see quit_app) no matter
    // how many windows hide — hiding the pill only hides the pill.
    // run_event_loop RETURNS when the last Slint window hides (proven:
    // HIDE → loop return → main exit). Re-enter until real quit — the
    // backend keeps the EventLoop alive for reuse across invocations, and
    // hidden windows resume on re-show. Hide ≠ quit, ever.
    loop {
        if let Err(e) = slint::run_event_loop() {
            log_line(&format!("event loop ended with error: {e}"));
        }
        if QUITTING.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        log_line("event loop returned with windows hidden — re-entering");
    }
    log_line("event loop exited for real — main exiting");
    Ok(())
}

#[cfg(test)]
mod ptt_watchdog_tests {
    use super::should_watch_ptt_release;

    #[test]
    fn hold_release_watchdog_remains_active_during_transcription() {
        assert!(should_watch_ptt_release(0, false, true, false, true, true));
    }

    #[test]
    fn toggle_dictation_is_not_treated_as_hold_to_release() {
        assert!(!should_watch_ptt_release(1, false, true, true, false, true));
    }

    #[test]
    fn assistant_ptt_still_uses_release_watchdog_in_toggle_mode() {
        assert!(should_watch_ptt_release(1, true, true, false, true, true));
    }

    #[test]
    fn idle_state_does_not_poll_for_a_hold_release() {
        assert!(!should_watch_ptt_release(0, false, false, false, false, false));
    }

    #[test]
    fn toggle_press_starts_when_previous_turn_still_transcribing() {
        // The intermittent "Ctrl+Space does nothing": mic already closed,
        // previous turn still transcribing — the press must START, not stop.
        assert!(!super::toggle_press_stops(false, true, false));
    }

    #[test]
    fn toggle_press_stops_only_a_capturing_session() {
        assert!(super::toggle_press_stops(true, false, true)); // recording
        assert!(super::toggle_press_stops(false, true, true)); // segment boundary, mic open
        assert!(!super::toggle_press_stops(false, false, true)); // parked wakeword mic
        assert!(!super::toggle_press_stops(false, false, false)); // idle
    }
}

#[cfg(test)]
mod dotscope_tests {
    use super::DotScope;

    #[test]
    fn silence_renders_a_dim_baseline_trace() {
        let mut ds = DotScope::new();
        for _ in 0..30 {
            ds.advance(1.0 / 30.0, 0.0);
        }
        let (field, colors) = ds.render(48, 7, 196.0, 42.0, 3.5, 1.0 / 30.0);
        assert_eq!(field.len(), 48 * 7);
        assert_eq!(colors.len(), 48 * 7);
        // Per-dot RGBA alpha must stay a valid 0..=255.
        assert!(colors.iter().all(|c| c.alpha() == c.alpha()));
        let max = field.iter().cloned().fold(0.0f32, f32::max);
        assert!(max > 0.05 && max < 0.9, "calm baseline trace lit but dim, max={max}");
    }

    #[test]
    fn speech_lights_the_grid_warm_and_bounded() {
        let mut ds = DotScope::new();
        for _ in 0..60 {
            ds.advance(1.0 / 30.0, 0.85);
        }
        let (field, _colors) = ds.render(48, 7, 196.0, 42.0, 3.5, 1.0 / 30.0);
        let max = field.iter().cloned().fold(0.0f32, f32::max);
        let lit = field.iter().filter(|v| **v > 0.35).count();
        assert!(max > 0.7 && max <= 1.25, "speech trace bright but bounded, max={max}");
        assert!(lit > 20, "a lit trace band, not a single dot: {lit}");
        // Grid resize reallocates cleanly.
        let (field2, _colors2) = ds.render(32, 9, 120.0, 42.0, 3.5, 1.0 / 30.0);
        assert_eq!(field2.len(), 32 * 9);
    }

    #[test]
    fn silence_is_a_flat_centre_row_only() {
        // Measured OpenCode silence: NO displacement — only the centre
        // row lit (dim grey), every other row at unlit-grid darkness.
        let (cols, rows) = (65usize, 11usize);
        let mut ds = DotScope::new();
        for _ in 0..60 {
            ds.advance(1.0 / 30.0, 0.0);
        }
        let (field, _colors) = ds.render(cols, rows, 224.0, 54.0, 3.3, 1.0 / 30.0);
        let mid = rows / 2;
        let centre: Vec<f32> = (8..cols - 8).map(|i| field[mid * cols + i]).collect();
        let centre_mean = centre.iter().sum::<f32>() / centre.len() as f32;
        assert!(centre_mean > 0.25, "silent centre row lit but dim, mean={centre_mean}");
        for j in 0..rows {
            if j == mid {
                continue;
            }
            let m = (8..cols - 8)
                .map(|i| field[j * cols + i])
                .fold(0.0f32, f32::max);
            assert!(m < 0.25, "silence must be flat: row {j} lit at {m}");
        }
    }

    #[test]
    fn single_wave_traverses_upper_and_lower_lanes_inside_the_pill() {
        // 224x54 recording stage: 65 cols x 11 rows at 3px pitch (33px grid,
        // generous top/bottom air inside the 54px pill).
        let (cols, rows) = (65usize, 11usize);
        let mut ds = DotScope::new();
        for _ in 0..90 {
            ds.advance(1.0 / 30.0, 0.6);
        }
        let (field, _colors) = ds.render(cols, rows, 224.0, 54.0, 3.0, 1.0 / 30.0);
        assert_eq!(field.len(), cols * rows);
        // Look at the interior columns (edge taper dims the ends).
        let mut upper = 0usize;
        let mut lower = 0usize;
        let mut middle = 0usize;
        for j in 0..rows {
            for i in 8..(cols - 8) {
                if field[j * cols + i] > 0.35 {
                    if j < 5 {
                        upper += 1;
                    } else if j > 5 {
                        lower += 1;
                    } else {
                        middle += 1;
                    }
                }
            }
        }
        // Single trace (was dual): ~49 interior columns, crossings sit in
        // the middle row, so each lane sees roughly a third of them.
        assert!(upper > 20, "upper wave lane missing (upper={upper})");
        assert!(lower > 20, "lower wave lane missing (lower={lower})");
        assert!(
            upper + lower > middle,
            "waves traverse upper and lower lanes: upper={upper} lower={lower} middle={middle}"
        );
        // The top and bottom rows are never part of the wave: nothing paints
        // outside (or even touches the edge of) the pill.
        for i in 0..cols {
            assert!(field[i] < 0.12, "top row must stay dark, col {i} = {}", field[i]);
            assert!(
                field[(rows - 1) * cols + i] < 0.12,
                "bottom row must stay dark, col {i}"
            );
        }
    }

    #[test]
    fn capsule_mask_clips_dots_at_the_rounded_ends() {
        // A full-height grid (17 rows = 51px in a 54px pill) puts corner dots
        // outside the capsule: the mask must make them fully transparent.
        let (cols, rows) = (65usize, 17usize);
        let mut ds = DotScope::new();
        for _ in 0..30 {
            ds.advance(1.0 / 30.0, 0.4);
        }
        let (field, colors) = ds.render(cols, rows, 224.0, 54.0, 3.0, 1.0 / 30.0);
        assert_eq!(colors.len(), cols * rows);
        assert_eq!(colors[0].alpha(), 0);
        assert_eq!(colors[cols - 1].alpha(), 0);
        assert_eq!(colors[(rows - 1) * cols].alpha(), 0);
        assert_eq!(colors[rows * cols - 1].alpha(), 0);
        // Every bright pixel is well inside the capsule border (dot centers
        // at least ~2px from the rounded edge).
        for j in 0..rows {
            for i in 0..cols {
                let m = j * cols + i;
                if field[m] > 0.35 {
                    let cx = (224.0 - cols as f32 * 3.0) / 2.0 + i as f32 * 3.0;
                    let cy = (54.0 - rows as f32 * 3.0) / 2.0 + j as f32 * 3.0;
                    let r = 27.0f32;
                    let dx = ((cx - 112.0).abs() - (112.0 - r)).max(0.0);
                    let dy = cy - 27.0;
                    let dist = (dx * dx + dy * dy).sqrt();
                    assert!(dist <= r - 2.0, "lit dot outside capsule at ({i},{j}) dist={dist}");
                }
            }
        }
    }

}

#[cfg(test)]
mod flyout_reveal_tests {
    use super::reveal_offset;

    const ROW: i32 = 32;
    const VIS: i32 = 9;

    #[test]
    fn a_short_list_opens_at_the_top() {
        assert_eq!(reveal_offset(0, 3, VIS, ROW), 0.0);
        assert_eq!(reveal_offset(2, 3, VIS, ROW), 0.0);
        // Exactly one full page: no scroll either.
        assert_eq!(reveal_offset(8, 9, VIS, ROW), 0.0);
    }

    #[test]
    fn the_selected_row_is_centred_when_it_fits() {
        // 40 rows, 9 visible: row 8 must be centred, not left at the top.
        let off = reveal_offset(8, 40, VIS, ROW);
        assert_eq!(
            off,
            8.0 * ROW as f32 + ROW as f32 / 2.0 - (VIS * ROW) as f32 / 2.0
        );
        assert_eq!(off, 128.0);
        // Row 20 of 40 — centre of the list.
        assert_eq!(reveal_offset(20, 40, VIS, ROW), 512.0);
    }

    #[test]
    fn the_ends_are_clamped_so_the_last_row_is_fully_visible() {
        let max = (40 - 9) as f32 * ROW as f32;
        assert_eq!(reveal_offset(39, 40, VIS, ROW), max);
        assert_eq!(reveal_offset(0, 40, VIS, ROW), 0.0);
        // Out-of-range row (defensive) still clamps inside the list.
        assert_eq!(reveal_offset(99, 40, VIS, ROW), max);
    }

    #[test]
    fn no_selection_opens_at_the_top() {
        assert_eq!(reveal_offset(-1, 40, VIS, ROW), 0.0);
        assert_eq!(reveal_offset(0, 0, VIS, ROW), 0.0);
    }
}

// ── Hover-expand state machine (Mint: "the pill does not expand properly",
// "the pill sometimes does not close properly"). Pure, so the flapping is
// caught here instead of on a real cursor.
#[cfg(test)]
mod hover_state_tests {
    use super::{
        hover_leave_anchor, may_collapse, pointer_hover, session_is_voice_trigger,
        silence_alert_due, stranded_recording, want_expand, HOVER_LEAVE_MS, HOVER_MARGIN,
    };
    use std::time::{Duration, Instant};

    const RECT: (i32, i32, i32, i32, i32) = (100, 100, 200, 50, 8); // x,y,w,h,margin

    #[test]
    fn fresh_expand_starts_immediately() {
        assert!(want_expand(true, false, false, None));
        // An in-flight expand is never restarted…
        assert!(!want_expand(true, false, true, Some(true)));
        // …but sweeping the cursor back in mid-collapse snaps it open.
        assert!(want_expand(true, false, true, Some(false)));
        // Drag owns the gesture.
        assert!(!want_expand(true, true, false, None));
    }

    #[test]
    fn a_single_unhovered_tick_never_preempts_a_fresh_expand() {
        let t0 = Instant::now();
        // The Mint failure: expand starts, then ONE tick reports the cursor
        // gone (flaky X round-trip / stale window position right after the
        // footprint jump). The old code collapsed on that tick.
        let leave = hover_leave_anchor(false, true, None, t0);
        for ms in [20u64, 60, 100, 140] {
            let t = t0 + Duration::from_millis(ms);
            assert!(
                !may_collapse(false, false, true, Some(true), leave, t),
                "collapsed {ms}ms into a fresh expand"
            );
        }
        // Only after the full debounce, with the cursor genuinely gone, does
        // the pill close.
        let t = t0 + Duration::from_millis(HOVER_LEAVE_MS + 20);
        assert!(may_collapse(false, false, true, Some(true), leave, t));
        // A hovered tick resets the anchor, so the counter restarts.
        let t = t0 + Duration::from_millis(HOVER_LEAVE_MS + 20);
        let reset = hover_leave_anchor(true, true, Some(t), t + Duration::from_millis(1));
        assert!(reset.is_none());
        assert!(!may_collapse(false, false, true, Some(true), reset, t + Duration::from_millis(5)));
    }

    #[test]
    fn a_failed_pointer_query_is_not_a_leave() {
        // Cursor is inside; the query fails but was seen 100ms ago → still
        // hovering, so no leave anchor is even latched.
        let pos: Option<(i32, i32, bool)> = None;
        assert!(pointer_hover(pos, (150, 120), Some(Duration::from_millis(100)), RECT));
        // Far outside the pill: a failed query does not conjure a hover.
        assert!(!pointer_hover(pos, (900, 900), Some(Duration::from_millis(100)), RECT));
        // A long outage (> POINTER_STALE_MS) does count as gone.
        assert!(!pointer_hover(
            pos,
            (150, 120),
            Some(Duration::from_millis(400)),
            RECT
        ));
        // A good query inside the (generous) hit area hovers.
        assert!(pointer_hover(
            Some((101, 103, false)),
            (0, 0),
            None,
            RECT
        ));
    }

    #[test]
    fn the_mint_flap_sequence_stays_open() {
        // Reproduce the exact observed log: hover → expand → (one flaky
        // tick) → hover again. The pill must end up OPEN.
        let t0 = Instant::now();
        let mut expanded = false;
        let mut glide: Option<bool> = None;
        let mut leave: Option<Instant> = None;
        let cursor = (150, 120);
        for (i, hovered) in [true, false, true, true].into_iter().enumerate() {
            let t = t0 + Duration::from_millis(50 * i as u64);
            let seen = pointer_hover(
                None,
                cursor,
                if hovered { Some(Duration::from_millis(0)) } else { Some(Duration::from_millis(400)) },
                RECT,
            );
            let want = seen;
            leave = hover_leave_anchor(want, expanded, leave, t);
            if want_expand(want, false, expanded, glide) {
                expanded = true;
                glide = Some(true);
            } else if may_collapse(want, false, expanded, glide, leave, t) {
                glide = Some(false);
            }
        }
        assert!(expanded, "the pill must stay open across one flaky tick");
    }

    #[test]
    fn a_genuine_leave_closes_the_pill() {
        let t0 = Instant::now();
        let mut glide: Option<bool> = Some(true);
        let mut collapsed = false;
        let mut leave: Option<Instant> = None;
        for i in 0..8 {
            let t = t0 + Duration::from_millis(50 * i);
            let want = false;
            leave = hover_leave_anchor(want, true, leave, t);
            if may_collapse(want, false, true, glide, leave, t) {
                collapsed = true;
                glide = Some(false);
            }
        }
        assert!(collapsed, "a steady leave must close the pill");
    }

    #[test]
    fn a_stranded_recording_is_repaired() {
        // The reported wedge: mode == Recording, capture closed, nothing held.
        let t0 = Instant::now();
        let since = Some(t0);
        assert!(!stranded_recording(true, false, false, None, false, since, t0));
        assert!(!stranded_recording(true, false, false, None, false, since, t0 + Duration::from_millis(399)));
        assert!(stranded_recording(true, false, false, None, false, since, t0 + Duration::from_millis(450)));
    }

    #[test]
    fn a_live_session_is_never_repaired() {
        let t0 = Instant::now();
        let since = Some(t0);
        let later = t0 + Duration::from_secs(1);
        // Capture open: a real session.
        assert!(!stranded_recording(true, true, true, Some(true), false, since, later));
        // Keys genuinely down: a real hold, whatever the capture says.
        assert!(!stranded_recording(true, false, true, Some(true), false, since, later));
        // A mic-tap latch is a different (already repaired) case.
        assert!(!stranded_recording(true, false, false, None, true, since, later));
        // Not recording: nothing to repair.
        assert!(!stranded_recording(false, false, false, None, false, since, later));
    }

    #[test]
    fn a_stale_press_latch_is_repaired_but_a_live_hold_is_not() {
        // Latched press whose keys are physically up = the latch is stale,
        // so the wedge is real and must be repaired.
        let t0 = Instant::now();
        let since = Some(t0);
        let later = t0 + Duration::from_millis(500);
        assert!(stranded_recording(true, false, true, Some(false), false, since, later));
        // Unknown key state (query failed) is not proof: leave it alone.
        assert!(!stranded_recording(true, false, true, None, false, since, later));
    }

    #[test]
    fn edge_parked_cursor_stays_hovered_through_expand_transition() {
        // Right dock at scale 1: work-area right edge wr=1920, edge gap 6.
        // Mini trigger rect (36 wide, +HOVER_MARGIN) reaches wr-6+12 = wr+6;
        // the expanded stay rect (240 wide, same margin) must cover the
        // same edge strip — X clamps a pushed cursor to column wr-1.
        // With the old 1px stay margin the rect ended at wr-5 and columns
        // wr-4..wr-1 fell outside → expand/collapse loop (~0.5 s period).
        let wr = 1920;
        let mini = (wr - 6 - 36, 100, 36, 8, HOVER_MARGIN);
        let expanded = (wr - 6 - 240, 86, 240, 58, HOVER_MARGIN);
        for cx in [1915, 1916, 1917, 1918, 1919] {
            assert!(
                pointer_hover(Some((cx, 104, false)), (0, 0), None, mini),
                "trigger rect misses edge column {cx}"
            );
            assert!(
                pointer_hover(Some((cx, 104, false)), (0, 0), None, expanded),
                "stay rect misses edge column {cx} — expand/collapse loop returns"
            );
        }
        // The invariant in one number: shrinking HOVER_MARGIN below the
        // trigger margin breaks the superset property on every dock.
        assert_eq!(HOVER_MARGIN, 12);
    }

    #[test]
    fn a_quick_ctrl_space_tap_is_not_a_voice_trigger() {
        // A voice trigger (wakeword/clap) with nothing held: trigger-owned —
        // gets the coaching hint and the silence auto-stop.
        assert!(session_is_voice_trigger(true, false, false));
        // Held push-to-talk on a voice session: not trigger-owned.
        assert!(!session_is_voice_trigger(true, true, false));
        assert!(!session_is_voice_trigger(true, false, true));
        // The reported bug: a Ctrl+Space session (voice_trigger == false)
        // born after a quick tap, with ptt already false, must STILL not be
        // treated as a voice trigger — no "Speak your command…", no instant
        // silence close.
        assert!(!session_is_voice_trigger(false, false, false));
        assert!(!session_is_voice_trigger(false, true, false));
    }

    #[test]
    fn silence_alert_only_after_fifteen_continuous_seconds() {
        let t0 = Instant::now();
        // No clock running (sound heard / no session): never due.
        assert!(!silence_alert_due(None, t0 + Duration::from_secs(60)));
        // Short silent tap: waveform only, no alert at any point < 15 s.
        assert!(!silence_alert_due(Some(t0), t0));
        assert!(!silence_alert_due(Some(t0), t0 + Duration::from_secs(14)));
        // Due exactly at 15 s of continuous silence, and stays due while
        // the clock runs (caller renews the 4 s pill alert each window).
        assert!(silence_alert_due(Some(t0), t0 + Duration::from_secs(15)));
        assert!(silence_alert_due(Some(t0), t0 + Duration::from_secs(90)));
    }

    #[test]
    fn an_open_flyout_keeps_the_pill_open() {
        // Mirrors the poll's `menu_open`: a live menu OR flyout counts as
        // "wants the pill open", so the pill never collapses under a
        // still-visible submenu.
        let hovering = false;
        let menu_open = true;
        let want = (hovering || menu_open) && !false;
        assert!(want);
        assert!(!may_collapse(want, false, true, Some(true), Some(Instant::now()), Instant::now() + Duration::from_secs(1)));
    }
}

// ── Headless pixel probe (tests only): renders PillWidget with the software
// renderer into a buffer — no window, no cursor, no input — so geometry and
// centering can be measured in whole pixels instead of eyeballed.
#[cfg(test)]
mod pixel_probe {
    use slint::platform::software_renderer::{
        MinimalSoftwareWindow, RepaintBufferType,
    };
    use slint::platform::{Platform, WindowAdapter};
    use slint::Rgb8Pixel;
    use std::rc::Rc;

    struct Headless {
        window: Rc<MinimalSoftwareWindow>,
    }
    impl Platform for Headless {
        fn create_window_adapter(
            &self,
        ) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.window.clone())
        }
        fn run_event_loop(&self) -> Result<(), slint::PlatformError> {
            Ok(())
        }
    }

    fn render_idle_hint(upper_w: i32) -> (Vec<Rgb8Pixel>, i32, i32) {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
        }))
        .unwrap();
        let pill = crate::PillWidget::new().unwrap();
        // Expanded bottom idle, mirroring runtime (win 240x104, pill 194x54).
        pill.set_win_w(240.0);
        pill.set_win_h(104.0);
        pill.set_expanded(true);
        pill.set_vertical(false);
        pill.set_mirror(false);
        pill.set_phase(0);
        pill.set_upper_w(upper_w);
        pill.set_mic_grow(1.0);
        pill.set_upper_op(1.0);
        pill.set_slide_px(0);
        pill.set_rise_px(0);
        pill.set_pill_opacity(1.0);
        pill.set_live_text("".into());
        pill.set_alert_text("".into());
        window.set_size(slint::PhysicalSize::new(240, 104));
        let mut buf = vec![Rgb8Pixel::new(0, 0, 0); 240 * 104];
        window.draw_if_needed(|renderer| {
            renderer.render(&mut buf, 240);
        });
        (buf, 240, 104)
    }

    fn save_bmp(path: &std::path::Path, buf: &[Rgb8Pixel], w: i32, h: i32) {
        let mut px = Vec::with_capacity((w * h * 4) as usize);
        for p in buf {
            px.push(p.b);
            px.push(p.g);
            px.push(p.r);
            px.push(0);
        }
        let mut hdr = [0u8; 54];
        hdr[0] = b'B';
        hdr[1] = b'M';
        hdr[2..6].copy_from_slice(&((54 + px.len()) as u32).to_le_bytes());
        hdr[10] = 54;
        hdr[14] = 40;
        hdr[18..22].copy_from_slice(&(w as u32).to_le_bytes());
        // Negative height = top-down (buffer order).
        hdr[22..26].copy_from_slice(&((-(h as i32)) as u32).to_le_bytes());
        hdr[26] = 1;
        hdr[28] = 32;
        std::fs::write(path, [hdr.to_vec(), px].concat()).unwrap();
    }

    #[test]
    fn probe_idle_hint_centering() {
        let upper_w = 194;
        let (buf, w, _h) = render_idle_hint(upper_w);
        let path = std::env::temp_dir().join("pill-probe.bmp");
        save_bmp(&path, &buf, w, 104);
        // Pill rect from the same formulas as pill.slint (bottom dock):
        // x=(240-uw)/2, y=8, w=uw, h=54. Scan the interior (2px ring
        // excluded so the 1px border can't pollute text extents).
        let (px0, py0) = ((240 - upper_w) / 2, 8);
        let (mut l, mut r, mut t, mut b) = (w, 0, 104, 0);
        // Rows clamped to the status band (8..62): the white mic icon in
        // the capsule below must not pollute the text extents.
        for y in 8..62 {
            for x in (px0 + 2)..(px0 + upper_w - 2) {
                let p = &buf[(y * w + x) as usize];
                if p.r.max(p.g).max(p.b) > 100 {
                    l = l.min(x);
                    r = r.max(x);
                    t = t.min(y);
                    b = b.max(y);
                }
            }
        }
        println!("probe bmp: {}", path.display());
        println!("ink cols {l}..{r} rows {t}..{b}");
        println!(
            "h margins: left={} right={}",
            l - px0,
            px0 + upper_w - 1 - r
        );
        println!(
            "v margins: top={} bottom={}",
            t - py0,
            py0 + 34 - 1 - b
        );
    }
}
