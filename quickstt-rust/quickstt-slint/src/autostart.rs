//! The single auto-startup toggle for the Slint widget.
//!
//! Windows: HKCU\Software\Microsoft\Windows\CurrentVersion\Run\QuickSTT.
//! Linux/XDG: ~/.config/autostart/quickstt.desktop, written with the extra
//! desktop-environment keys GNOME, KDE/Plasma, XFCE, Cinnamon, MATE and LXQt
//! all honour (plus a `Hidden=true` user override to mask a system-wide
//! /etc/xdg/autostart entry when the toggle is off). One checkmark, one
//! effective autostart entry on every desktop.

use anyhow::Result;

const APP_NAME: &str = "QuickSTT";
const ENTRY_NAME: &str = "quickstt.desktop";

/// Quote an executable path for the Desktop Entry `Exec=` key (XDG spec).
#[cfg(not(target_os = "windows"))]
fn xdg_exec(exe: &str) -> String {
    let mut escaped = String::with_capacity(exe.len() + 2);
    escaped.push('"');
    for c in exe.chars() {
        match c {
            '\\' | '"' => {
                escaped.push('\\');
                escaped.push(c);
            }
            _ => escaped.push(c),
        }
    }
    escaped.push('"');
    escaped
}

#[cfg(not(target_os = "windows"))]
fn desktop_entry(exec: &str, enabled: bool) -> String {
    if !enabled {
        return format!(
            "[Desktop Entry]\nType=Application\nName={APP_NAME}\nExec={exec}\nHidden=true\nNoDisplay=true\nX-GNOME-Autostart-enabled=false\nX-KDE-Autostart-enabled=false\n"
        );
    }
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={APP_NAME}\n\
         GenericName=Voice Typing Widget\n\
         Comment=Floating voice typing pill\n\
         Exec={exec}\n\
         Icon=quickstt\n\
         Terminal=false\n\
         Categories=Utility;AudioVideo;Accessibility;\n\
         StartupNotify=false\n\
         StartupWMClass=quickstt\n\
         Hidden=false\n\
         NoDisplay=false\n\
         X-GNOME-Autostart-enabled=true\n\
         X-GNOME-Autostart-Delay=2\n\
         X-KDE-Autostart-enabled=true\n\
         X-MATE-Autostart-enabled=true\n\
         X-Cinnamon-Autostart-enabled=true\n"
    )
}

/// Parse the keys that decide whether an XDG autostart entry is active.
#[cfg(not(target_os = "windows"))]
fn entry_enabled(contents: &str) -> bool {
    let mut hidden = false;
    let mut gnome = true;
    let mut kde = true;
    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let k = k.trim();
            let v = v.trim();
            match k {
                "Hidden" => hidden = v.eq_ignore_ascii_case("true"),
                "X-GNOME-Autostart-enabled" => gnome = !v.eq_ignore_ascii_case("false"),
                "X-KDE-Autostart-enabled" => kde = !v.eq_ignore_ascii_case("false"),
                _ => {}
            }
        }
    }
    !hidden && gnome && kde
}

#[cfg(not(target_os = "windows"))]
fn user_entry_path() -> Option<std::path::PathBuf> {
    dirs::config_dir().map(|c| c.join("autostart").join(ENTRY_NAME))
}

#[cfg(not(target_os = "windows"))]
fn system_entry_paths() -> Vec<std::path::PathBuf> {
    let mut out = vec![std::path::PathBuf::from("/etc/xdg/autostart").join(ENTRY_NAME)];
    if let Some(dirs) = std::env::var_os("XDG_CONFIG_DIRS") {
        for dir in std::env::split_paths(&dirs) {
            let p = dir.join("autostart").join(ENTRY_NAME);
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

pub fn set_autostart_enabled(enabled: bool) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        use windows::core::PCWSTR;
        use windows::Win32::System::Registry::*;
        let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Run"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let mut hkey = HKEY::default();
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                0,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut hkey,
                None,
            )?;
            let name: Vec<u16> = APP_NAME.encode_utf16().chain(std::iter::once(0)).collect();
            if enabled {
                let exe = std::env::current_exe()?.to_string_lossy().to_string();
                let wide_val: Vec<u16> = format!("\"{exe}\"")
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let data =
                    std::slice::from_raw_parts(wide_val.as_ptr() as *const u8, wide_val.len() * 2);
                RegSetValueExW(hkey, PCWSTR(name.as_ptr()), 0, REG_SZ, Some(data))?;
            } else {
                let _ = RegDeleteValueW(hkey, PCWSTR(name.as_ptr()));
            }
            let _ = RegCloseKey(hkey);
        }
        return Ok(());
    }
    #[cfg(not(target_os = "windows"))]
    {
        let path = user_entry_path().ok_or_else(|| anyhow::anyhow!("no config dir"))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if enabled {
            let exe = std::env::current_exe()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| "/usr/bin/quickstt".to_string());
            std::fs::write(&path, desktop_entry(&xdg_exec(&exe), true))?;
        } else if system_entry_paths().iter().any(|p| p.exists()) {
            // Shadow a distro/system-wide autostart entry so the single
            // toggle is authoritative on every desktop environment.
            std::fs::write(&path, desktop_entry("true", false))?;
        } else if path.exists() {
            std::fs::remove_file(&path)?;
        }
        Ok(())
    }
}

pub fn is_autostart_enabled() -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows::core::PCWSTR;
        use windows::Win32::System::Registry::*;
        let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Run"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                0,
                KEY_READ,
                &mut hkey,
            )
            .is_err()
            {
                return false;
            }
            let name: Vec<u16> = APP_NAME.encode_utf16().chain(std::iter::once(0)).collect();
            let mut ty = REG_VALUE_TYPE::default();
            let mut sz = 0u32;
            let ok = RegQueryValueExW(
                hkey,
                PCWSTR(name.as_ptr()),
                None,
                Some(&mut ty),
                None,
                Some(&mut sz),
            )
            .is_ok();
            let _ = RegCloseKey(hkey);
            return ok && sz > 0;
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(p) = user_entry_path() {
            if let Ok(s) = std::fs::read_to_string(&p) {
                return entry_enabled(&s);
            }
        }
        system_entry_paths().iter().find_map(|p| {
            std::fs::read_to_string(p).ok().map(|s| entry_enabled(&s))
        }).unwrap_or(false)
    }
}

#[cfg(all(test, not(target_os = "windows")))]
mod tests {
    use super::*;

    #[test]
    fn xdg_exec_quotes_and_escapes_paths() {
        assert_eq!(xdg_exec("/usr/bin/quickstt"), "\"/usr/bin/quickstt\"");
        assert_eq!(
            xdg_exec("/home/a b/quick\"stt"),
            "\"/home/a b/quick\\\"stt\""
        );
    }

    #[test]
    fn enabled_entry_is_active_and_has_de_keys() {
        let s = desktop_entry(&xdg_exec("/home/ys01/.local/bin/quickstt"), true);
        assert!(entry_enabled(&s));
        assert!(s.contains("Exec=\"/home/ys01/.local/bin/quickstt\""));
        assert!(s.contains("X-GNOME-Autostart-enabled=true"));
        assert!(s.contains("X-KDE-Autostart-enabled=true"));
        assert!(s.contains("Hidden=false"));
    }

    #[test]
    fn hidden_override_disables_autostart() {
        assert!(!entry_enabled(&desktop_entry("true", false)));
        assert!(!entry_enabled(
            "[Desktop Entry]\nType=Application\nX-GNOME-Autostart-enabled=false\n"
        ));
        assert!(!entry_enabled("[Desktop Entry]\nType=Application\nHidden=true\n"));
        assert!(entry_enabled("[Desktop Entry]\nType=Application\nExec=quickstt\n"));
    }
}
