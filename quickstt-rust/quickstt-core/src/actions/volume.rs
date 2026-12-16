//! Low-level system speaker volume control for Windows and Linux.
//!
//! Windows: uses native COM (`IMMDeviceEnumerator::GetDefaultAudioEndpoint(eRender, eMultimedia)`
//! + `IAudioEndpointVolume`) in-process (<1 ms, zero child process spawns), targeting the
//! current default playback speaker.
//! Linux: uses `pactl` (PipeWire/PulseAudio) on `@DEFAULT_SINK@`, with `wpctl` and `amixer`
//! fallbacks.

use anyhow::{Context, Result};
use tracing::info;
#[cfg(not(target_os = "windows"))]
use tracing::warn;

/// Volume operation requested by the user / assistant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeOp {
    Set(u32),
    Increase(u32),
    Decrease(u32),
    Mute,
    Unmute,
}

const DEFAULT_STEP: u32 = 10;

/// Compute the clamped target volume percentage from a current level and op.
pub fn compute_target_volume(current: Option<u32>, op: VolumeOp) -> Option<u32> {
    match op {
        VolumeOp::Set(lvl) => Some(lvl.clamp(0, 100)),
        VolumeOp::Increase(delta) => {
            let step = if delta == 0 { DEFAULT_STEP } else { delta.min(100) };
            Some(current.unwrap_or(40).saturating_add(step).min(100))
        }
        VolumeOp::Decrease(delta) => {
            let step = if delta == 0 { DEFAULT_STEP } else { delta.min(100) };
            Some(current.unwrap_or(40).saturating_sub(step))
        }
        VolumeOp::Mute | VolumeOp::Unmute => None,
    }
}

/// Execute a speaker volume command and return a spoken confirmation string.
pub fn apply_volume(op: VolumeOp) -> Result<String> {
    match op {
        VolumeOp::Mute => set_mute(true),
        VolumeOp::Unmute => set_mute(false),
        other => {
            let cur = get_volume().ok();
            let target = compute_target_volume(cur, other).unwrap_or(50);
            set_volume(target)
        }
    }
}

/// Read the current default speaker volume (0–100).
pub fn get_volume() -> Result<u32> {
    #[cfg(target_os = "windows")]
    {
        with_endpoint_volume(|ep| unsafe {
            let scalar = ep.GetMasterVolumeLevelScalar()?;
            Ok((scalar * 100.0).round().clamp(0.0, 100.0) as u32)
        })
    }
    #[cfg(not(target_os = "windows"))]
    {
        get_volume_linux()
    }
}

/// Set the default speaker volume to `level` (0–100).
pub fn set_volume(level: u32) -> Result<String> {
    let level = level.clamp(0, 100);
    info!("Setting speaker volume to {}%", level);
    #[cfg(target_os = "windows")]
    {
        with_endpoint_volume(|ep| unsafe {
            let scalar = (level as f32) / 100.0;
            ep.SetMasterVolumeLevelScalar(scalar, std::ptr::null())?;
            if level > 0 {
                let _ = ep.SetMute(false, std::ptr::null());
            }
            Ok(())
        })?;
        Ok(format!("Volume set to {} percent.", level))
    }
    #[cfg(not(target_os = "windows"))]
    {
        set_volume_linux(level)
    }
}

/// Mute or unmute the default speaker.
pub fn set_mute(muted: bool) -> Result<String> {
    info!("Setting speaker mute={}", muted);
    #[cfg(target_os = "windows")]
    {
        with_endpoint_volume(|ep| unsafe {
            ep.SetMute(muted, std::ptr::null())?;
            Ok(())
        })?;
        Ok(if muted {
            "Speakers muted.".to_string()
        } else {
            "Speakers unmuted.".to_string()
        })
    }
    #[cfg(not(target_os = "windows"))]
    {
        set_mute_linux(muted)
    }
}

// ── Windows Core Audio COM (`IAudioEndpointVolume`) ──────────────────────────

#[cfg(target_os = "windows")]
fn with_endpoint_volume<F, T>(f: F) -> Result<T>
where
    F: FnOnce(&windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume) -> Result<T>,
{
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{eMultimedia, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let need_uninit = hr.is_ok();
        let res = (|| -> Result<T> {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .context("Failed to create MMDeviceEnumerator")?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eMultimedia)
                .context("No active speaker output device found")?;
            let ep: IAudioEndpointVolume = device
                .Activate(CLSCTX_ALL, None)
                .context("Speaker endpoint volume control unavailable")?;
            f(&ep)
        })();
        if need_uninit {
            CoUninitialize();
        }
        res
    }
}

// ── Linux: pactl / wpctl / amixer ────────────────────────────────────────────

#[cfg(not(target_os = "windows"))]
fn parse_pactl_percent(stdout: &str) -> Option<u32> {
    // Format: "Volume: front-left: 32768 /  50% / -18.06 dB, ..."
    for token in stdout.split_whitespace() {
        if let Some(num) = token.strip_suffix('%') {
            if let Ok(v) = num.parse::<u32>() {
                return Some(v.min(100));
            }
        }
    }
    None
}

#[cfg(not(target_os = "windows"))]
fn get_volume_linux() -> Result<u32> {
    if let Ok(o) = std::process::Command::new("pactl")
        .args(["get-sink-volume", "@DEFAULT_SINK@"])
        .output()
    {
        if o.status.success() {
            if let Some(pct) = parse_pactl_percent(&String::from_utf8_lossy(&o.stdout)) {
                return Ok(pct);
            }
        }
    }
    if let Ok(o) = std::process::Command::new("wpctl")
        .args(["get-volume", "@DEFAULT_AUDIO_SINK@"])
        .output()
    {
        if o.status.success() {
            // Output: "Volume: 0.50"
            let s = String::from_utf8_lossy(&o.stdout);
            for tok in s.split_whitespace() {
                if let Ok(f) = tok.parse::<f32>() {
                    return Ok((f * 100.0).round().clamp(0.0, 100.0) as u32);
                }
            }
        }
    }
    anyhow::bail!("The speaker audio device is not reachable.")
}

#[cfg(not(target_os = "windows"))]
fn set_volume_linux(level: u32) -> Result<String> {
    if let Ok(o) = std::process::Command::new("pactl")
        .args(["set-sink-volume", "@DEFAULT_SINK@", &format!("{}%", level)])
        .output()
    {
        if o.status.success() {
            if level > 0 {
                let _ = std::process::Command::new("pactl")
                    .args(["set-sink-mute", "@DEFAULT_SINK@", "0"])
                    .output();
            }
            info!("Volume set via pactl");
            return Ok(format!("Volume set to {} percent.", level));
        }
        warn!("pactl failed: {}", String::from_utf8_lossy(&o.stderr));
    }

    let frac = format!("{:.2}", level as f64 / 100.0);
    if let Ok(o) = std::process::Command::new("wpctl")
        .args(["set-volume", "@DEFAULT_AUDIO_SINK@", &frac])
        .output()
    {
        if o.status.success() {
            if level > 0 {
                let _ = std::process::Command::new("wpctl")
                    .args(["set-mute", "@DEFAULT_AUDIO_SINK@", "0"])
                    .output();
            }
            info!("Volume set via wpctl");
            return Ok(format!("Volume set to {} percent.", level));
        }
        warn!("wpctl failed: {}", String::from_utf8_lossy(&o.stderr));
    }

    if let Ok(o) = std::process::Command::new("amixer")
        .args(["set", "Master", &format!("{}%", level)])
        .output()
    {
        if o.status.success() {
            info!("Volume set via amixer");
            return Ok(format!("Volume set to {} percent.", level));
        }
    }

    anyhow::bail!("The speaker audio device is not reachable.")
}

#[cfg(not(target_os = "windows"))]
fn set_mute_linux(muted: bool) -> Result<String> {
    let flag = if muted { "1" } else { "0" };
    if let Ok(o) = std::process::Command::new("pactl")
        .args(["set-sink-mute", "@DEFAULT_SINK@", flag])
        .output()
    {
        if o.status.success() {
            return Ok(if muted {
                "Speakers muted.".to_string()
            } else {
                "Speakers unmuted.".to_string()
            });
        }
    }
    if let Ok(o) = std::process::Command::new("wpctl")
        .args(["set-mute", "@DEFAULT_AUDIO_SINK@", flag])
        .output()
    {
        if o.status.success() {
            return Ok(if muted {
                "Speakers muted.".to_string()
            } else {
                "Speakers unmuted.".to_string()
            });
        }
    }
    anyhow::bail!("The speaker audio device is not reachable.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_math_clamped() {
        assert_eq!(compute_target_volume(Some(30), VolumeOp::Set(120)), Some(100));
        assert_eq!(compute_target_volume(Some(30), VolumeOp::Increase(0)), Some(40));
        assert_eq!(compute_target_volume(Some(5), VolumeOp::Decrease(20)), Some(0));
        assert_eq!(compute_target_volume(Some(50), VolumeOp::Mute), None);
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn pactl_percent_parser() {
        let s = "Volume: front-left: 41943 /  64% / -11.63 dB,   front-right: 41943 /  64% / -11.63 dB";
        assert_eq!(parse_pactl_percent(s), Some(64));
    }
}
