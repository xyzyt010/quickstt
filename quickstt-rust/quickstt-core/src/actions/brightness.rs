//! Low-level screen brightness control for Windows and Linux.
//!
//! Windows: tries DDC/CI physical monitor API (`dxva2.dll`) first so external
//! desktop displays work with zero process spawns, then falls back to laptop
//! ACPI/WMI (`WmiMonitorBrightnessMethods`).
//! Linux: reads `/sys/class/backlight/*/{brightness,max_brightness}` to compute
//! the exact hardware scale, invokes `org.freedesktop.login1.Session.SetBrightness`
//! via `gdbus` with `(subsystem, name, raw_uint32)`, and falls back to direct
//! sysfs write or dynamic `xrandr` output control.

use anyhow::{Context, Result};
use tracing::{info, warn};

/// Brightness operation requested by the user / assistant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrightnessOp {
    Set(u32),
    Increase(u32),
    Decrease(u32),
}

const DEFAULT_STEP: u32 = 15;

/// Compute the clamped target brightness percentage from a current level and op.
pub fn compute_target_percent(current: Option<u32>, op: BrightnessOp) -> u32 {
    match op {
        BrightnessOp::Set(lvl) => lvl.clamp(0, 100),
        BrightnessOp::Increase(delta) => {
            let step = if delta == 0 { DEFAULT_STEP } else { delta.min(100) };
            current.unwrap_or(50).saturating_add(step).min(100)
        }
        BrightnessOp::Decrease(delta) => {
            let step = if delta == 0 { DEFAULT_STEP } else { delta.min(100) };
            current.unwrap_or(50).saturating_sub(step)
        }
    }
}

/// Apply a brightness operation and return a concise spoken confirmation string.
pub fn apply_brightness(op: BrightnessOp) -> Result<String> {
    let cur = get_brightness().ok();
    let target = compute_target_percent(cur, op);
    set_brightness(target)
}

/// Read the current screen brightness percentage (0–100) if reachable.
pub fn get_brightness() -> Result<u32> {
    #[cfg(target_os = "windows")]
    {
        if let Ok(pct) = get_brightness_ddc_ci() {
            return Ok(pct);
        }
        get_brightness_wmi()
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Ok((_name, _cur_raw, max_raw, pct)) = read_sysfs_backlight() {
            let _ = max_raw;
            return Ok(pct);
        }
        anyhow::bail!("This device's brightness setting is not reachable.")
    }
}

/// Set the screen brightness to `level` (0–100).
pub fn set_brightness(level: u32) -> Result<String> {
    let level = level.clamp(0, 100);
    info!("Setting brightness to {}%", level);
    #[cfg(target_os = "windows")]
    {
        set_brightness_windows(level)
    }
    #[cfg(not(target_os = "windows"))]
    {
        set_brightness_linux(level)
    }
}

// ── Windows: native DDC/CI (dxva2.dll) + WMI laptop panel ────────────────────

#[cfg(target_os = "windows")]
#[repr(C)]
#[derive(Clone, Copy)]
struct PhysicalMonitor {
    h_monitor: isize,
    description: [u16; 128],
}

#[cfg(target_os = "windows")]
struct DdcState {
    monitors: Vec<windows::Win32::Graphics::Gdi::HMONITOR>,
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn enum_monitor_cb(
    hmon: windows::Win32::Graphics::Gdi::HMONITOR,
    _hdc: windows::Win32::Graphics::Gdi::HDC,
    _rect: *mut windows::Win32::Foundation::RECT,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::BOOL {
    let state = &mut *(lparam.0 as *mut DdcState);
    state.monitors.push(hmon);
    windows::Win32::Foundation::BOOL(1)
}

#[cfg(target_os = "windows")]
fn enumerate_hmonitors() -> Vec<windows::Win32::Graphics::Gdi::HMONITOR> {
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC};
    let mut st = DdcState {
        monitors: Vec::new(),
    };
    unsafe {
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None::<*const RECT>,
            Some(enum_monitor_cb),
            LPARAM(&mut st as *mut DdcState as isize),
        );
    }
    st.monitors
}

#[cfg(target_os = "windows")]
fn get_brightness_ddc_ci() -> Result<u32> {
    let lib = unsafe { libloading::Library::new("dxva2.dll") }
        .context("dxva2.dll unavailable")?;
    type GetNumFn = unsafe extern "system" fn(isize, *mut u32) -> i32;
    type GetPhysFn = unsafe extern "system" fn(isize, u32, *mut PhysicalMonitor) -> i32;
    type GetBrightFn = unsafe extern "system" fn(isize, *mut u32, *mut u32, *mut u32) -> i32;
    type DestroyFn = unsafe extern "system" fn(u32, *const PhysicalMonitor) -> i32;

    let get_num: GetNumFn = unsafe { *lib.get(b"GetNumberOfPhysicalMonitorsFromHMONITOR\0")? };
    let get_phys: GetPhysFn = unsafe { *lib.get(b"GetPhysicalMonitorsFromHMONITOR\0")? };
    let get_br: GetBrightFn = unsafe { *lib.get(b"GetMonitorBrightness\0")? };
    let destroy: DestroyFn = unsafe { *lib.get(b"DestroyPhysicalMonitors\0")? };

    for hmon in enumerate_hmonitors() {
        let mut count = 0u32;
        if unsafe { get_num(hmon.0, &mut count) } == 0 || count == 0 {
            continue;
        }
        let mut phys = vec![
            PhysicalMonitor {
                h_monitor: 0,
                description: [0u16; 128],
            };
            count as usize
        ];
        if unsafe { get_phys(hmon.0, count, phys.as_mut_ptr()) } == 0 {
            continue;
        }
        let mut result: Option<u32> = None;
        for pm in &phys {
            let (mut min, mut cur, mut max) = (0u32, 0u32, 0u32);
            if unsafe { get_br(pm.h_monitor, &mut min, &mut cur, &mut max) } != 0 && max > min {
                let pct = ((cur.saturating_sub(min)) * 100) / (max - min);
                result = Some(pct.min(100));
                break;
            }
        }
        unsafe {
            let _ = destroy(count, phys.as_ptr());
        }
        if let Some(pct) = result {
            return Ok(pct);
        }
    }
    anyhow::bail!("No DDC/CI monitor brightness reported")
}

#[cfg(target_os = "windows")]
fn set_brightness_ddc_ci(level: u32) -> Result<usize> {
    let lib = unsafe { libloading::Library::new("dxva2.dll") }
        .context("dxva2.dll unavailable")?;
    type GetNumFn = unsafe extern "system" fn(isize, *mut u32) -> i32;
    type GetPhysFn = unsafe extern "system" fn(isize, u32, *mut PhysicalMonitor) -> i32;
    type GetBrightFn = unsafe extern "system" fn(isize, *mut u32, *mut u32, *mut u32) -> i32;
    type SetBrightFn = unsafe extern "system" fn(isize, u32) -> i32;
    type DestroyFn = unsafe extern "system" fn(u32, *const PhysicalMonitor) -> i32;

    let get_num: GetNumFn = unsafe { *lib.get(b"GetNumberOfPhysicalMonitorsFromHMONITOR\0")? };
    let get_phys: GetPhysFn = unsafe { *lib.get(b"GetPhysicalMonitorsFromHMONITOR\0")? };
    let get_br: GetBrightFn = unsafe { *lib.get(b"GetMonitorBrightness\0")? };
    let set_br: SetBrightFn = unsafe { *lib.get(b"SetMonitorBrightness\0")? };
    let destroy: DestroyFn = unsafe { *lib.get(b"DestroyPhysicalMonitors\0")? };

    let mut updated = 0usize;
    for hmon in enumerate_hmonitors() {
        let mut count = 0u32;
        if unsafe { get_num(hmon.0, &mut count) } == 0 || count == 0 {
            continue;
        }
        let mut phys = vec![
            PhysicalMonitor {
                h_monitor: 0,
                description: [0u16; 128],
            };
            count as usize
        ];
        if unsafe { get_phys(hmon.0, count, phys.as_mut_ptr()) } == 0 {
            continue;
        }
        for pm in &phys {
            let (mut min, mut cur, mut max) = (0u32, 0u32, 100u32);
            if unsafe { get_br(pm.h_monitor, &mut min, &mut cur, &mut max) } != 0 && max >= min {
                let target = min + ((max - min) * level) / 100;
                if unsafe { set_br(pm.h_monitor, target) } != 0 {
                    updated += 1;
                }
            }
        }
        unsafe {
            let _ = destroy(count, phys.as_ptr());
        }
    }
    if updated == 0 {
        anyhow::bail!("No DDC/CI monitor accepted brightness update");
    }
    Ok(updated)
}

#[cfg(target_os = "windows")]
fn get_brightness_wmi() -> Result<u32> {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "(Get-CimInstance -Namespace root/WMI -ClassName WmiMonitorBrightness | Select-Object -First 1 -ExpandProperty CurrentBrightness)",
    ]);
    cmd.creation_flags(0x08000000);
    let out = cmd.output().context("failed to query WMI brightness")?;
    if out.status.success() {
        let s = String::from_utf8_lossy(&out.stdout);
        if let Ok(v) = s.trim().parse::<u32>() {
            return Ok(v.min(100));
        }
    }
    anyhow::bail!("WMI brightness unavailable")
}

#[cfg(target_os = "windows")]
fn set_brightness_windows(level: u32) -> Result<String> {
    use std::os::windows::process::CommandExt;

    let mut any_ok = false;

    // 1. Try built-in laptop panel via WMI/CIM first (primary display on laptops).
    let script = format!(
        "$m = Get-WmiObject -Namespace root/WMI -Class WmiMonitorBrightnessMethods -ErrorAction Stop; \
         if (-not $m) {{ throw 'No WMI monitor' }}; \
         foreach ($item in @($m)) {{ $item.WmiSetBrightness(1, {}) | Out-Null }}",
        level
    );
    let mut cmd = std::process::Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
    cmd.creation_flags(0x08000000);
    if let Ok(out) = cmd.output() {
        if out.status.success() {
            any_ok = true;
            info!("Windows WMI brightness set to {}%", level);
        }
    }

    // 2. Also update external DDC/CI displays if present.
    match set_brightness_ddc_ci(level) {
        Ok(n) => {
            info!("Windows DDC/CI updated {} monitor(s) to {}%", n, level);
            any_ok = true;
        }
        Err(e) => {
            if !any_ok {
                warn!("DDC/CI brightness unavailable: {}", e);
            }
        }
    }

    if any_ok {
        Ok(format!("Brightness set to {} percent.", level))
    } else {
        anyhow::bail!("This display's brightness setting is not reachable.")
    }
}

// ── Linux: sysfs + systemd-logind gdbus (ssu) + xrandr fallback ──────────────

#[cfg(not(target_os = "windows"))]
fn read_sysfs_backlight() -> Result<(String, u64, u64, u32)> {
    let bl = std::path::Path::new("/sys/class/backlight");
    if !bl.exists() {
        anyhow::bail!("No /sys/class/backlight device");
    }
    for entry in std::fs::read_dir(bl)?.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let max_p = entry.path().join("max_brightness");
        let cur_p = entry.path().join("brightness");
        if let (Ok(mx_s), Ok(cur_s)) = (
            std::fs::read_to_string(&max_p),
            std::fs::read_to_string(&cur_p),
        ) {
            if let (Ok(max_v), Ok(cur_v)) = (mx_s.trim().parse::<u64>(), cur_s.trim().parse::<u64>()) {
                if max_v > 0 {
                    let pct = ((cur_v * 100) / max_v).min(100) as u32;
                    return Ok((name, cur_v, max_v, pct));
                }
            }
        }
    }
    anyhow::bail!("No readable backlight entry")
}

#[cfg(not(target_os = "windows"))]
fn set_brightness_linux(level: u32) -> Result<String> {
    // 1. Read exact driver name & max_brightness (logind expects raw value, NOT percent).
    if let Ok((driver, _cur, max_val, _pct)) = read_sysfs_backlight() {
        let raw_target = ((max_val * level as u64) / 100).max(if level > 0 { 1 } else { 0 });

        // Prefer org.freedesktop.login1.Session.SetBrightness("backlight", driver, raw_target)
        let gdbus = std::process::Command::new("gdbus")
            .args([
                "call",
                "--system",
                "--dest",
                "org.freedesktop.login1",
                "--object-path",
                "/org/freedesktop/login1/session/auto",
                "--method",
                "org.freedesktop.login1.Session.SetBrightness",
                "backlight",
                &driver,
                &raw_target.to_string(),
            ])
            .output();
        if let Ok(o) = gdbus {
            if o.status.success() {
                info!("Brightness set via gdbus logind ({driver}={raw_target}/{max_val})");
                return Ok(format!("Brightness set to {} percent.", level));
            }
            warn!(
                "gdbus brightness failed: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            );
        }

        // Direct sysfs write fallback (e.g. if user is in `video` group).
        let br_path = std::path::Path::new("/sys/class/backlight")
            .join(&driver)
            .join("brightness");
        if std::fs::write(&br_path, raw_target.to_string()).is_ok() {
            info!("Brightness set via sysfs ({driver}={raw_target}/{max_val})");
            return Ok(format!("Brightness set to {} percent.", level));
        }
    }

    // 2. Dynamic xrandr connected output fallback (covers desktop monitors on X11).
    if let Ok(q) = std::process::Command::new("xrandr").arg("--query").output() {
        if q.status.success() {
            let stdout = String::from_utf8_lossy(&q.stdout);
            let frac = format!("{:.2}", (level.max(10) as f64) / 100.0);
            let mut set_any = false;
            for line in stdout.lines() {
                if let Some(output_name) = line.split_whitespace().next() {
                    if line.contains(" connected") {
                        if let Ok(res) = std::process::Command::new("xrandr")
                            .args(["--output", output_name, "--brightness", &frac])
                            .output()
                        {
                            if res.status.success() {
                                set_any = true;
                            }
                        }
                    }
                }
            }
            if set_any {
                return Ok(format!("Brightness set to {} percent.", level));
            }
        }
    }

    anyhow::bail!("This display's brightness setting is not reachable.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_percent_clamping_and_deltas() {
        assert_eq!(compute_target_percent(Some(40), BrightnessOp::Set(150)), 100);
        assert_eq!(compute_target_percent(Some(40), BrightnessOp::Set(0)), 0);
        assert_eq!(compute_target_percent(Some(40), BrightnessOp::Increase(0)), 55);
        assert_eq!(compute_target_percent(Some(92), BrightnessOp::Increase(20)), 100);
        assert_eq!(compute_target_percent(Some(10), BrightnessOp::Decrease(25)), 0);
        assert_eq!(compute_target_percent(None, BrightnessOp::Increase(10)), 60);
    }
}
