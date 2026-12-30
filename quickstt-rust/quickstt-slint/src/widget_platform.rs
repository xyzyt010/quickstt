#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowLongW, IsWindowVisible, SetWindowLongW, SetWindowPos, ShowWindow,
    GWL_EXSTYLE, GWL_STYLE, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SW_SHOWNOACTIVATE, WS_CAPTION, WS_EX_APPWINDOW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_MAXIMIZEBOX, WS_MINIMIZEBOX,
    WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED};
#[cfg(target_os = "windows")]
use windows::Win32::UI::HiDpi::GetDpiForWindow;
#[cfg(target_os = "windows")]
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

#[cfg(target_os = "windows")]
unsafe extern "system" fn frameless_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uidsubclass: usize,
    _refdata: usize,
) -> LRESULT {
    const WM_NCCALCSIZE: u32 = 0x0083;
    const WM_NCPAINT: u32 = 0x0085;
    const WM_NCACTIVATE: u32 = 0x0086;
    const WM_STYLECHANGING: u32 = 0x007C;

    match msg {
        WM_NCCALCSIZE => {
            // When wParam is TRUE, returning 0 tells Windows the client area
            // fills the entire window rectangle, with zero non-client area.
            LRESULT(0)
        }
        WM_NCPAINT => {
            // Suppress all non-client frame / caption painting entirely.
            LRESULT(0)
        }
        WM_NCACTIVATE => {
            // Suppress activation/deactivation title bar repaint.
            LRESULT(1)
        }
        WM_STYLECHANGING => {
            if lparam.0 != 0 {
                use windows::Win32::UI::WindowsAndMessaging::STYLESTRUCT;
                let ss = &mut *(lparam.0 as *mut STYLESTRUCT);
                const FRAME_BITS: i32 = (WS_CAPTION.0
                    | WS_THICKFRAME.0
                    | WS_MINIMIZEBOX.0
                    | WS_MAXIMIZEBOX.0
                    | WS_SYSMENU.0) as i32;
                ss.styleNew = ((ss.styleNew as i32 & !FRAME_BITS) | WS_POPUP.0 as i32) as u32;
            }
            LRESULT(0)
        }
        _ => DefSubclassProc(hwnd, msg, wparam, lparam),
    }
}

pub fn hwnd_of(window: &slint::Window) -> Option<isize> {
    let binding = window.window_handle();
    let wh = binding.window_handle().ok()?;
    if let RawWindowHandle::Win32(w) = wh.as_raw() {
        Some(w.hwnd.get() as isize)
    } else {
        None
    }
}

/// Configure tool/no-activate flags on a HIDDEN window before first show.
/// Note: winit's `with_transparent(true)` uses `DwmEnableBlurBehindWindow` +
/// `softbuffer::BitBlt` rather than `WS_EX_LAYERED`; forcing `WS_EX_LAYERED`
/// on a BitBlt window without `SetLayeredWindowAttributes` makes it invisible.
#[cfg(target_os = "windows")]
pub fn force_layered(window: &slint::Window) -> bool {
    let Some(raw) = hwnd_of(window) else {
        return false;
    };
    let hwnd = HWND(raw as _);
    unsafe {
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
        let want = (ex | WS_EX_TOOLWINDOW.0 as i32 | WS_EX_NOACTIVATE.0 as i32)
            & !(WS_EX_APPWINDOW.0 as i32);
        if want != ex {
            SetWindowLongW(hwnd, GWL_EXSTYLE, want);
        }
        true
    }
}
#[cfg(not(target_os = "windows"))]
pub fn force_layered(_window: &slint::Window) -> bool {
    false
}

/// True when the native HWND exists (false before first show). A VISIBLE
/// window without an HWND is a real anomaly (frame-strip and styling silently
/// no-op) — callers log it rate-limited.
pub fn has_hwnd(window: &slint::Window) -> bool {
    hwnd_of(window).is_some()
}

/// Borderless always-on-top tool window that never steals typing focus.
/// Must be called right after window creation, before show().
pub fn configure_widget_window(window: &slint::Window) {
    #[cfg(target_os = "windows")]
    if let Some(raw) = hwnd_of(window) {
        let hwnd = HWND(raw as _);
        unsafe {
            // Empty window title so Windows non-client painter has no text to display
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowTextW(hwnd, windows::core::w!(""));

            // Subclass to intercept WM_NCCALCSIZE, WM_NCPAINT, WM_NCACTIVATE, WM_STYLECHANGING
            let _ = SetWindowSubclass(hwnd, Some(frameless_subclass_proc), 0x51554943, 0);

            let mut style = GetWindowLongW(hwnd, GWL_STYLE);
            style &= !(WS_CAPTION.0 | WS_THICKFRAME.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0
                | WS_SYSMENU.0) as i32;
            style |= WS_POPUP.0 as i32;
            SetWindowLongW(hwnd, GWL_STYLE, style);

            let mut ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
            // TOOLWINDOW keeps it off the taskbar; the backend sets
            // APPWINDOW by default, which would force a taskbar button —
            // a proper widget must never have one. Do NOT set WS_EX_LAYERED
            // here: winit + softbuffer uses DwmEnableBlurBehindWindow + BitBlt,
            // and WS_EX_LAYERED without SetLayeredWindowAttributes hides the window.
            ex &= !(WS_EX_APPWINDOW.0 as i32 | WS_EX_LAYERED.0 as i32);
            ex |= (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) as i32;
            SetWindowLongW(hwnd, GWL_EXSTYLE, ex);

            // Disable DWM fade/slide so show/hide feels instant
            let disable: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED,
                &disable as *const _ as _,
                std::mem::size_of::<i32>() as u32,
            );

            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            )
            .ok();
        }
    }
}

/// Proper native Windows application window (WS_OVERLAPPEDWINDOW with caption,
/// sysmenu, minimize, maximize, thickframe, taskbar button WS_EX_APPWINDOW,
/// and immersive dark mode title bar via DWM).
pub fn configure_app_window(window: &slint::Window) {
    #[cfg(target_os = "windows")]
    if let Some(raw) = hwnd_of(window) {
        let hwnd = HWND(raw as _);
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{
                HWND_TOPMOST, SetForegroundWindow, SetWindowTextW,
            };

            let _ = RemoveWindowSubclass(hwnd, Some(frameless_subclass_proc), 0x51554943);
            let _ = SetWindowTextW(hwnd, windows::core::w!("QuickSTT Control Center"));

            let mut style = GetWindowLongW(hwnd, GWL_STYLE);
            style &= !(WS_POPUP.0 as i32);
            style |= (WS_CAPTION.0 | WS_THICKFRAME.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0 | WS_SYSMENU.0) as i32;
            SetWindowLongW(hwnd, GWL_STYLE, style);

            let mut ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
            ex &= !(WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_LAYERED.0) as i32;
            ex |= WS_EX_APPWINDOW.0 as i32;
            SetWindowLongW(hwnd, GWL_EXSTYLE, ex);

            // Immersive dark mode for native Windows title bar
            let dark: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(20),
                &dark as *const _ as _,
                std::mem::size_of::<i32>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(19),
                &dark as *const _ as _,
                std::mem::size_of::<i32>() as u32,
            );

            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE,
            );
            SetForegroundWindow(hwnd);
        }
    }
}

/// Drop an app window back below other windows (the inverse of
/// `configure_app_window`'s topmost promote), so a merely hidden dashboard
/// never sits above games, players or work.
pub fn demote_app_window(window: &slint::Window) {
    #[cfg(target_os = "windows")]
    if let Some(raw) = hwnd_of(window) {
        let hwnd = HWND(raw as _);
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::HWND_NOTOPMOST;
            let _ = SetWindowPos(
                hwnd,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE,
            );
        }
    }
}

/// App-window full repaint marker: set on every hide, consumed on show.
static NEEDS_FULL_REDRAW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The good placement captured at first show (physical outer rect). The
/// window is re-created by slint on re-show and comes back at the wrong
/// size / maximized-ish state; SetWindowPlacement re-imposes the captured
/// geometry deterministically on every re-show.
#[cfg(target_os = "windows")]
static FIRST_PLACEMENT: std::sync::Mutex<Option<(i32, i32, i32, i32)>> =
    std::sync::Mutex::new(None);

/// Hide an app window.
///
/// Windows: SW_HIDE keeps the HWND (and its DWM redirection bitmap + Slint
/// backbuffer) alive — the re-created window came back at the wrong size
/// with the client DPI-virtualized and clipped, so destruction is not an
/// option. The cost of skipping winit's hide is that Slint's damage
/// tracker sees nothing dirty; show_app_window compensates by replaying a
/// 1-DIP grow/shrink which re-damages the whole scene.
///
/// Other platforms: plain slint hide() (X11 unmap + re-expose works fine).
pub fn hide_app_window(window: &slint::Window) {
    NEEDS_FULL_REDRAW.store(true, std::sync::atomic::Ordering::Relaxed);
    #[cfg(target_os = "windows")]
    if let Some(raw) = hwnd_of(window) {
        let hwnd = HWND(raw as _);
        unsafe {
            let _ = ShowWindow(hwnd, windows::Win32::UI::WindowsAndMessaging::SW_HIDE);
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = window.hide();
    demote_app_window(window);
}

pub fn show_app_window(window: &slint::Window) {
    if let Err(e) = window.show() {
        crate::log_line(&format!("show_app_window FAILED: {e:?}"));
    }
    configure_app_window(window);
    // First show: fit inside the monitor work area, then centre. Done here
    // (not at construction) because the scale factor is only real once the
    // HWND exists, and every show path funnels through this function.
    #[cfg(target_os = "windows")]
    {
        static FIRST_SHOW: std::sync::atomic::AtomicBool =
            std::sync::atomic::AtomicBool::new(true);
        if FIRST_SHOW.swap(false, std::sync::atomic::Ordering::Relaxed) {
            let scale = window_scale(window).max(0.5);
            let (al, at, ar, ab) = work_area();
            let max_w = (((ar - al) as f32) / scale - 40.0).max(320.0);
            let max_h = (((ab - at) as f32) / scale - 90.0).max(240.0);
            let cur = window.size();
            // Window::size() reports PHYSICAL px on this backend (the markup's
            // root.width is the DIP value), so convert before comparing.
            let (w, h) = (cur.width as f32 / scale, cur.height as f32 / scale);
            if w > max_w || h > max_h {
                let (nw, nh) = (w.min(max_w).max(520.0), h.min(max_h).max(400.0));
                crate::log_line(&format!(
                    "dashboard: fitting to work area: {w:.0}x{h:.0} -> {nw:.0}x{nh:.0} dip (scale {scale:.3})"
                ));
                window.set_size(slint::LogicalSize::new(nw, nh));
            }
            center_on_work_area(window);
            // Capture the good placement (physical outer rect) — the exact
            // state a re-shown window must return to.
            if let Some(raw) = hwnd_of(window) {
                let hwnd = HWND(raw as _);
                unsafe {
                    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
                    let mut rc = windows::Win32::Foundation::RECT::default();
                    if GetWindowRect(hwnd, &mut rc).is_ok() {
                        if let Ok(mut slot) = FIRST_PLACEMENT.lock() {
                            *slot = Some((rc.left, rc.top, rc.right, rc.bottom));
                        }
                    }
                }
            }
            // The show/hide ordering here: Slint's winit backend renders the
            // FIRST presentation into its redirect surface, but on some
            // Windows builds DWM never composites those pixels — the visible
            // symptom is a ghost window until the user cycles it. The proven
            // cure (verified in-session): a short SW_HIDE + SW_SHOW cycle,
            // which forces DWM through a fresh placement + re-present. It
            // shares the 150 ms window the user experiences as an instant.
            if let Some(raw2) = hwnd_of(window) {
                let hwnd2 = HWND(raw2 as _);
                unsafe {
                    use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOW};
                    let _ = ShowWindow(hwnd2, SW_HIDE);
                    std::thread::sleep(std::time::Duration::from_millis(150));
                    let _ = ShowWindow(hwnd2, SW_SHOW);
                }
            }
        }
    }
    #[cfg(target_os = "windows")]
    if let Some(raw) = hwnd_of(window) {
        let hwnd = HWND(raw as _);
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{
                SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
            };
            // SW_RESTORE undoes the "window minimized to -25600" state if a
            // legacy hide path left it minimized; SW_SHOW covers the SW_HIDE
            // path (cheap, idempotent either way).
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
        }
    }
    // Re-apply the captured good placement on re-show. The re-created HWND
    // comes back at the wrong size with the client DPI-virtualized; slint's
    // winit adapter cannot fix it (set_size is a silent no-op post-show), so
    // pin the exact outer rect with SetWindowPlacement.
    #[cfg(target_os = "windows")]
    if NEEDS_FULL_REDRAW.swap(false, std::sync::atomic::Ordering::Relaxed) {
        let placement = FIRST_PLACEMENT.lock().ok().and_then(|slot| *slot);
        if let (Some((l, t, r, b)), Some(raw)) = (placement, hwnd_of(window)) {
            let hwnd = HWND(raw as _);
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{
                    SetWindowPlacement, WINDOWPLACEMENT, SW_SHOWNORMAL,
                };
                let wp = WINDOWPLACEMENT {
                    length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                    flags: windows::Win32::UI::WindowsAndMessaging::WINDOWPLACEMENT_FLAGS::default(),
                    showCmd: SW_SHOWNORMAL.0 as u32,
                    rcNormalPosition: windows::Win32::Foundation::RECT {
                        left: l,
                        top: t,
                        right: r,
                        bottom: b,
                    },
                    ptMinPosition: windows::Win32::Foundation::POINT { x: 0, y: 0 },
                    ptMaxPosition: windows::Win32::Foundation::POINT { x: 0, y: 0 },
                };
                let _ = SetWindowPlacement(hwnd, &wp);
                crate::log_line(&format!(
                    "show: SetWindowPlacement -> ({l},{t})-({r},{b}) sw_shownnormal"
                ));
            }
        }
    }
    // Force a full re-present AFTER show: the re-created HWND's surface is
    // untouched until something dirties the scene, so request a redraw.
    window.request_redraw();
    // X11: the initial `set_size(LogicalSize)` can run before winit learns
    // the Xft.dpi scale factor, so the window comes up at the DIP numbers as
    // *physical* pixels (e.g. 940x700 instead of 1038x772 at 110.4%);
    // Slint's layout then only gets 940/1.104 = 851 logical px and every card
    // clips on the right. Re-apply the intended logical size once the window
    // is mapped and the real scale is known.
    #[cfg(not(target_os = "windows"))]
    reconcile_app_window_scale(window);
    // Resurrect topmost: winit resets z-order a hair after show (same race the
    // pill survives with restack_topmost). Re-assert for ~2s so the window
    // stays above whatever had focus when it was asked to appear.
    restack_topmost_borrowed(window);
}

/// Intended logical size of the primary app window (dashboard). Kept here so
/// the Linux/X11 scale reconciliation below can tell a healthy window (physical
/// = logical × scale) from the pre-map race that creates it at logical-as-
/// physical pixels (window then lays out at 940/1.104 = 851 logical px and
/// clips on the right). `Window::size()` is PHYSICAL px on Slint's backend, so
/// it cannot be used as the desired logical size.
static APP_TARGET_LOGICAL: std::sync::Mutex<Option<(f32, f32)>> =
    std::sync::Mutex::new(None);
static APP_SIZE_VERIFIED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Record the dashboard's intended logical size at startup. Re-arms the
/// one-shot scale check (called once before the first show).
pub fn set_app_window_target_size(w: f32, h: f32) {
    if let Ok(mut t) = APP_TARGET_LOGICAL.lock() {
        *t = Some((w.max(1.0), h.max(1.0)));
    }
    APP_SIZE_VERIFIED.store(false, std::sync::atomic::Ordering::Release);
}

/// Linux/X11 first-show scale reconciliation. Idempotent and one-shot: if the
/// X11 client came up smaller than desired logical × current scale (the pre-
/// map scale race), re-apply the intended logical size; once the physical
/// client matches, stop touching it so later user resizes are never fought.
/// Called from show_app_window and from the dashboard poll until verified.
pub fn reconcile_app_window_scale(window: &slint::Window) {
    #[cfg(not(target_os = "windows"))]
    {
        if APP_SIZE_VERIFIED.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let Some((dw, dh)) = APP_TARGET_LOGICAL.lock().ok().and_then(|t| *t) else {
            return;
        };
        let Some(xid) = xid_of(window) else { return };
        let Some((pw, ph)) = x11q::window_client_size(xid) else { return };
        let scale = window.scale_factor().max(0.5);
        let want_w = (dw * scale).round() as i32;
        let want_h = (dh * scale).round() as i32;
        if pw + 2 < want_w || ph + 2 < want_h {
            crate::log_line(&format!(
                "app window scale reconcile: physical={}x{} want={}x{} (logical {}x{} @ {:.3}) -> reapply logical",
                pw, ph, want_w, want_h, dw, dh, scale
            ));
            window.set_size(slint::LogicalSize::new(dw, dh));
            window.request_redraw();
            return;
        }
        APP_SIZE_VERIFIED.store(true, std::sync::atomic::Ordering::Release);
    }
    #[cfg(target_os = "windows")]
    {
        let _ = window;
    }
}

/// Prepare an interactive app window (AgentChat) before its first map on
/// Linux/X11: frameless but with WM_HINTS input=True and a NORMAL window type
/// so the WM routes keyboard focus to it. No-op on Windows (configure_app_window
/// handles that side).
pub fn configure_interactive_window(window: &slint::Window) {
    #[cfg(not(target_os = "windows"))]
    if let Some(xid) = xid_of(window) {
        x11q::strip_chrome_interactive(xid);
    }
    #[cfg(target_os = "windows")]
    {
        let _ = window;
    }
}

/// Show an interactive, focusable window (AgentChat): plain slint.show() plus
/// Linux styling that keeps keyboard input enabled. Unlike `show_widget`,
/// this does NOT set WM_HINTS input=False / override-redirect, and activates
/// the window so typing works immediately.
pub fn show_interactive_window(window: &slint::Window) {
    // Apply interactive hints BEFORE the map where the XID already exists:
    // window managers read WM_HINTS / _NET_WM_WINDOW_TYPE at manage time.
    configure_interactive_window(window);
    if let Err(e) = window.show() {
        crate::log_line(&format!("show_interactive_window FAILED: {e:?}"));
    }
    #[cfg(target_os = "windows")]
    {
        configure_app_window(window);
    }
    #[cfg(not(target_os = "windows"))]
    {
        configure_interactive_window(window);
        ensure_mapped(window);
        if let Some(xid) = xid_of(window) {
            x11q::activate_window(xid);
        }
    }
    window.request_redraw();
}

/// Show a widget window, then strip OS chrome. Styling MUST run after
/// show(): before that the HWND does not exist yet and the call is a silent
/// no-op — which is how the pill ended up with an app-like title bar and
/// min/max/close buttons. Safe to call on every show (idempotent).
/// show() errors are logged (a silent failure here = invisible window that
/// Slint still reports as visible).
pub fn show_widget(window: &slint::Window) {
    configure_widget_window(window);
    if let Err(e) = window.show() {
        crate::log_line(&format!("show_widget FAILED: {e:?}"));
    }
    configure_widget_window(window);
    #[cfg(target_os = "windows")]
    if let Some(raw) = hwnd_of(window) {
        let hwnd = HWND(raw as _);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }
    // Staged style: ensure window styles and subclass are locked in when the HWND
    // already exists (pre-event-loop show() creates the HWND later on resumed()).
    if has_hwnd(window) {
        for _ in 0..20 {
            configure_widget_window(window);
            if !ensure_frameless(window, false) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    // Force the first frame now: a shown-but-unpainted window can linger as
    // a white flash on a loaded machine before the backend gets to it.
    window.request_redraw();
    // Native truth check: Slint/winit can believe the window is shown while
    // the HWND is actually hidden or sits on a disconnected monitor (the
    // "tray Show does nothing, second click works" report). Repair both.
    #[cfg(target_os = "windows")]
    native_window_repair(window);
    // X11 has no HWND styling: strip WM chrome via EWMH/Motif hints instead
    // (no title bar, no taskbar entry, always-on-top). Post-show, like the
    // Windows path above — the X window only exists once shown.
    #[cfg(not(target_os = "windows"))]
    {
        strip_chrome(window);
        // Join the true-widget layer (override-redirect) immediately so a
        // managed window created just after this one (fullscreen video,
        // browser popup, etc.) can never be stacked above the pill until
        // the next poll heartbeat.
        ensure_widget_top(window);
        // Slint/winit occasionally reports the window as visible while the
        // X11 window is still IsUnMapped (observed on Xfwm4 at 115% scale:
        // the pill had a valid 15x52 geometry but never appeared, so both
        // the widget and Ctrl+Space looked dead). Map it explicitly after
        // show(), the same way a click on the tray Show item would.
        ensure_mapped(window);
    }
}

/// Ensure the native X11 window is actually mapped. `window.is_visible()`
/// can lag behind X on some WMs, and hiding/showing widgets then leaves a
/// valid-sized but invisible window (the "pill has no UI" / "Ctrl+Space
/// does nothing" report). Idempotent and cheap — one QueryTree-free
/// GetWindowAttributes round trip.
#[cfg(not(target_os = "windows"))]
pub fn ensure_mapped(window: &slint::Window) {
    if let Some(xid) = xid_of(window) {
        x11q::ensure_mapped(xid);
    }
}
#[cfg(target_os = "windows")]
#[allow(dead_code)]
pub fn ensure_mapped(_window: &slint::Window) {}

/// Throttled variant for the 50ms poll: recovers a pill that a WM or a
/// race unmapped behind Slint's back, without opening an X connection on
/// every tick. At most once every 2 seconds while the pill should be shown.
#[cfg(not(target_os = "windows"))]
pub fn ensure_mapped_periodic(window: &slint::Window) {
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let due = LAST
        .lock()
        .map(|mut t| {
            let go = t.map(|p| p.elapsed().as_millis() >= 2000).unwrap_or(true);
            if go {
                *t = Some(std::time::Instant::now());
            }
            go
        })
        .unwrap_or(true);
    if due {
        ensure_mapped(window);
    }
}
/// Windows native-truth repair for widget windows: if the HWND is not
/// actually visible (winit/Slint desync after hide→show cycles), show it
/// NOACTIVATE and re-pin TOPMOST; if its rect intersects no monitor
/// (display reconfiguration left it on a disconnected screen), clamp it
/// into the primary work area. Without this the pill could be Slint-visible
/// yet nowhere on screen — tray Show then "hid" it (the toggle trusted
/// `is_visible()`), so the user had to click Show/Hide twice or more.
#[cfg(target_os = "windows")]
pub fn native_window_repair(window: &slint::Window) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{MonitorFromRect, MONITOR_DEFAULTTONULL};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    if let Some(raw) = hwnd_of(window) {
        let hwnd = HWND(raw as _);
        unsafe {
            let mut rc = RECT::default();
            if GetWindowRect(hwnd, &mut rc).is_ok() {
                let mon = MonitorFromRect(&rc, MONITOR_DEFAULTTONULL);
                if mon.0 == 0 {
                    let (l, t, r, b) = work_area();
                    let w = (rc.right - rc.left).max(1);
                    let h = (rc.bottom - rc.top).max(1);
                    let nx = (rc.left).clamp(l, (r - w).max(l));
                    let ny = ((t + b) / 2 - h / 2).clamp(t, (b - h).max(t));
                    crate::log_line(&format!(
                        "pill off-monitor ({},{}) -> clamped into work area ({nx},{ny})",
                        rc.left, rc.top
                    ));
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_TOPMOST,
                        nx,
                        ny,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
            if !IsWindowVisible(hwnd).as_bool() {
                crate::log_line("pill native-hidden while Slint-visible -> re-shown NOACTIVATE");
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub fn ensure_mapped_periodic(window: &slint::Window) {
    static LAST: std::sync::Mutex<Option<std::time::Instant>> =
        std::sync::Mutex::new(None);
    let due = LAST
        .lock()
        .map(|mut t| {
            let go = t.map(|p| p.elapsed().as_millis() >= 2000).unwrap_or(true);
            if go {
                *t = Some(std::time::Instant::now());
            }
            go
        })
        .unwrap_or(true);
    if due {
        native_window_repair(window);
    }
}

/// Show the docking overlay (same show-then-style ordering requirement).
pub fn show_overlay(window: &slint::Window) {
    configure_overlay_window(window);
    if let Err(e) = window.show() {
        crate::log_line(&format!("show_overlay FAILED: {e:?}"));
    }
    configure_overlay_window(window);
    // Same staged style as widgets (see show_widget): no white-framed first
    // paint, ever.
    for _ in 0..20 {
        configure_overlay_window(window);
        if has_hwnd(window) && !ensure_frameless(window, true) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    window.request_redraw();
    #[cfg(not(target_os = "windows"))]
    {
        strip_chrome(window);
        ensure_mapped(window);
    }
}
/// Click-through fullscreen docking overlay: never activates, never takes
/// focus, never intercepts mouse — it is purely visual (dark shade + outlines).
pub fn configure_overlay_window(window: &slint::Window) {
    configure_widget_window(window);
    #[cfg(target_os = "windows")]
    if let Some(raw) = hwnd_of(window) {
        let hwnd = HWND(raw as _);
        unsafe {
            let mut ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
            ex |= WS_EX_TRANSPARENT.0 as i32;
            SetWindowLongW(hwnd, GWL_EXSTYLE, ex);
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            )
            .ok();
        }
    }
}

/// Bounded resurrection: winit resets z-order styles a hair after show
/// (the same race the pill lives with), so re-assert TOPMOST for ~2s after
/// the window is shown, then stand it down to HWND_NOTOPMOST so app windows
/// spend their life as ordinary windows (clicking another app hides them
/// like any other window — they were pinned forever before). Cheap, silent,
/// and matches how the pill survives being raised behind fullscreen apps.
pub fn restack_topmost_borrowed(window: &slint::Window) {
    #[cfg(target_os = "windows")]
    if let Some(raw) = hwnd_of(window) {
        let hwnd = HWND(raw as _);
        std::thread::Builder::new()
            .name("app-window-topmost".into())
            .spawn(move || {
                for _ in 0..40 {
                    unsafe {
                        use windows::Win32::UI::WindowsAndMessaging::{HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE};
                        let _ = SetWindowPos(
                            hwnd,
                            HWND_TOPMOST,
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                // Stand down: ordinary window from here on.
                unsafe {
                    use windows::Win32::UI::WindowsAndMessaging::{HWND_NOTOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE};
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_NOTOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            })
            .ok();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = window;
    }
}
/// Keep the pill above the docking overlay while dragging. Pure Z-order
/// restack — deliberately NO SWP_FRAMECHANGED: a frame recalc forces Windows
/// to repaint the non-client frame, which flashes the OS caption ("QuickSTT"
/// tile) on press. Called on every press, so it must be paint-neutral.
pub fn restack_topmost(window: &slint::Window) {
    #[cfg(target_os = "windows")]
    if let Some(raw) = hwnd_of(window) {
        unsafe {
            SetWindowPos(
                HWND(raw as _),
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .ok();
        }
    }
    // Linux: XFCE/Mutter restack + redecorate behind our back (the same race
    // Windows needed ensure_frameless for — one-shot strip_chrome does not
    // survive it, which is how the pill ends up "like a window at the
    // bottom"). Re-assert EWMH/Motif chrome here, throttled to ~2s:
    // strip_chrome only logs on failure, so steady-state stays silent.
    #[cfg(not(target_os = "windows"))]
    {
        static LAST_RESTRIP: std::sync::Mutex<Option<std::time::Instant>> =
            std::sync::Mutex::new(None);
        let due = LAST_RESTRIP
            .lock()
            .map(|mut t| {
                let go = t.map(|p| p.elapsed().as_secs() >= 2).unwrap_or(true);
                if go {
                    *t = Some(std::time::Instant::now());
                }
                go
            })
            .unwrap_or(false);
        if due {
            strip_chrome(window);
        }
    }
}

/// Re-assert frameless widget chrome on an already-visible window.
/// The Slint/winit backend can (re)apply OS decorations asynchronously after
/// show, winning the race against one-shot styling — the pill kept its
/// CAPTION|SYSMENU bits because of exactly this. Called from the 50ms poll
/// for every visible widget window; only touches the OS when the frame bits
/// are actually present. Returns true when it changed something.
///
/// Flicker-free by construction: the re-assert NEVER passes SWP_FRAMECHANGED
/// (a frame recalc repaints the non-client area — that endless recalc was
/// the pill's visible "glitch"), and OS touches are throttled to 1 per 2s
/// per window. The first touch per window logs the exact before/after bits
/// so a backend fight shows up once in the log instead of every 5s.
#[cfg(target_os = "windows")]
pub fn ensure_frameless(window: &slint::Window, click_through: bool) -> bool {
    let Some(raw) = hwnd_of(window) else {
        return false;
    };
    // Per-window throttle + one-shot diagnosis (process-lifetime).
    static LAST_TOUCH: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<isize, std::time::Instant>>,
    > = std::sync::OnceLock::new();
    static DIAGNOSED: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashSet<isize>>,
    > = std::sync::OnceLock::new();
    let last_touch =
        LAST_TOUCH.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let diagnosed =
        DIAGNOSED.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
    let hwnd = HWND(raw as _);
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowTextW(hwnd, windows::core::w!(""));
        let _ = SetWindowSubclass(hwnd, Some(frameless_subclass_proc), 0x51554943, 0);
        let mut style_changed = false;
        let mut ex_changed = false;
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        const FRAME_BITS: i32 =
            (WS_CAPTION.0 | WS_THICKFRAME.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0 | WS_SYSMENU.0)
                as i32;
        let style_before = style;
        let mut style_after = style;
        if style & FRAME_BITS != 0 {
            style_after = (style & !FRAME_BITS) | WS_POPUP.0 as i32;
            style_changed = true;
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
        let mut want = (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) as i32;
        if click_through {
            want |= WS_EX_TRANSPARENT.0 as i32;
        }
        let ex_before = ex;
        let mut ex_after = ex;
        // APPWINDOW forces a taskbar button; WS_EX_LAYERED on a softbuffer
        // BitBlt window without SetLayeredWindowAttributes hides the surface.
        if ex & want != want || ex & ((WS_EX_APPWINDOW.0 | WS_EX_LAYERED.0) as i32) != 0 {
            ex_after = (ex | want) & !((WS_EX_APPWINDOW.0 | WS_EX_LAYERED.0) as i32);
            ex_changed = true;
        }
        if !style_changed && !ex_changed {
            return false;
        }
        let first = diagnosed
            .lock()
            .map(|mut s| s.insert(raw))
            .unwrap_or(false);
        if first {
            crate::log_line(&format!(
                "frameless fight hwnd=0x{raw:X}: style 0x{style_before:08X}->0x{style_after:08X} ex 0x{ex_before:08X}->0x{ex_after:08X}"
            ));
        }
        let due = style_changed
            || last_touch
                .lock()
                .map(|mut m| {
                    let go = m
                        .get(&raw)
                        .map(|t| t.elapsed().as_secs() >= 2)
                        .unwrap_or(true);
                    if go {
                        m.insert(raw, std::time::Instant::now());
                    }
                    go
                })
                .unwrap_or(false);
        if !due {
            return false;
        }
        if style_changed {
            SetWindowLongW(hwnd, GWL_STYLE, style_after);
        }
        if ex_changed {
            SetWindowLongW(hwnd, GWL_EXSTYLE, ex_after);
        }
        // Only pass SWP_FRAMECHANGED when non-client frame bits were actually
        // stripped (forces WM_NCCALCSIZE -> 0 once so client == window rect);
        // steady-state touches stay paint-neutral.
        let mut swp = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        if style_changed {
            swp |= SWP_FRAMECHANGED;
        }
        SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, swp).ok();
        true
    }
}

#[cfg(not(target_os = "windows"))]
pub fn ensure_frameless(_window: &slint::Window, _click_through: bool) -> bool {
    false
}

/// One-line snapshot of a Slint window's REAL OS state: Slint's belief vs
/// Win32 truth (IsWindowVisible), native rect, layered bit, raw style bits.
/// Use when a phantom window (e.g. the white tile) is on screen: it tells
/// us exactly which of our windows Win32 considers visible and where.
#[cfg(target_os = "windows")]
pub fn window_state_debug(name: &str, window: &slint::Window) -> String {
    let slint_vis = window.is_visible();
    let Some(raw) = hwnd_of(window) else {
        return format!("{name}: slint={slint_vis} hwnd=NONE");
    };
    let hwnd = HWND(raw as _);
    unsafe {
        let win_vis = IsWindowVisible(hwnd).as_bool();
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
        let layered = ex & WS_EX_LAYERED.0 as i32 != 0;
        let r = native_rect(window)
            .map(|(l, t, ri, b)| format!("{l},{t}-{ri},{b} {}x{}", ri - l, b - t))
            .unwrap_or_else(|| "rect=?".to_string());
        format!("{name}: slint={slint_vis} win32={win_vis} layered={layered} rect={r} style=0x{style:08X} ex=0x{ex:08X}")
    }
}

#[cfg(not(target_os = "windows"))]
pub fn window_state_debug(name: &str, window: &slint::Window) -> String {
    format!("{name}: slint={}", window.is_visible())
}

/// Native window rect via GetWindowRect (physical px) for drag-timeline
/// diagnostics: proves where Slint windows really are, independent of what
/// Slint reports.
pub fn native_rect(window: &slint::Window) -> Option<(i32, i32, i32, i32)> {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
        let raw = hwnd_of(window)?;
        unsafe {
            let mut rc = RECT::default();
            if GetWindowRect(HWND(raw as _), &mut rc).is_ok() {
                return Some((rc.left, rc.top, rc.right, rc.bottom));
            }
        }
        None
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = window;
        None
    }
}

/// Native CLIENT size (physical px). Slint's layout is expressed in logical
/// px and its windows are physical; when the two disagree the right/bottom of
/// every layout is clipped, so diagnostics and the DPI self-check compare
/// Slint's `Window::size()` against this value.
pub fn client_size(window: &slint::Window) -> Option<(i32, i32)> {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
        let raw = hwnd_of(window)?;
        unsafe {
            let mut rc = RECT::default();
            if GetClientRect(HWND(raw as _), &mut rc).is_ok() {
                return Some((rc.right - rc.left, rc.bottom - rc.top));
            }
        }
        None
    }
    #[cfg(not(target_os = "windows"))]
    {
        let xid = xid_of(window)?;
        x11q::window_client_size(xid)
    }
}

/// Press-time tile trap: cursor + foreground window + FULL visible-window
/// census (class/title/owner-pid/rect/style — catches tooltips, foreign
/// caption bars and drag images, not just our windows) + one fullscreen
/// screenshot. Pure Win32, so it runs on a worker thread mid-press while the
/// tile is on screen. Fixed filenames per tag (caller rotates a small ring).
pub fn press_forensics(tag: &str) {
    press_census(tag);
    #[cfg(target_os = "windows")]
    {
        let path = std::env::temp_dir().join(format!("quickstt-press-{tag}.bmp"));
        let ok = save_screen_bmp(&path);
        crate::log_line(&format!("presscap {tag} shot={ok} {}", path.display()));
    }
}

/// Census half of [`press_forensics`] (no screenshot): cheap enough to run
/// several times through one hold, so a sub-350ms popup still lands in the log.
pub fn press_census(tag: &str) {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT};
        use windows::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindowLongW,
            GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
            GWL_EXSTYLE, GWL_STYLE,
        };
        unsafe {
            let mut pt = POINT { x: 0, y: 0 };
            let _ = GetCursorPos(&mut pt);
            let fg = GetForegroundWindow();
            let mut ft = [0u16; 64];
            let fl = GetWindowTextW(fg, &mut ft) as usize;
            let mut fpid: u32 = 0;
            GetWindowThreadProcessId(fg, Some(&mut fpid as *mut u32));
            crate::log_line(&format!(
                "presscap {tag} cursor={},{} fg={} fpid={} '{}'",
                pt.x,
                pt.y,
                fg.0 as isize,
                fpid,
                String::from_utf16_lossy(&ft[..fl.min(64)])
            ));
            struct W {
                n: i32,
            }
            unsafe extern "system" fn visit(h: HWND, lp: LPARAM) -> BOOL {
                let t = &mut *(lp.0 as *mut W);
                if t.n >= 90 {
                    return true.into();
                }
                if !IsWindowVisible(h).as_bool() {
                    return true.into();
                }
                let mut rc = RECT::default();
                if GetWindowRect(h, &mut rc).is_err() {
                    return true.into();
                }
                if rc.right - rc.left <= 1 || rc.bottom - rc.top <= 1 {
                    return true.into();
                }
                let mut buf = [0u16; 64];
                let len = GetWindowTextW(h, &mut buf) as usize;
                let title = String::from_utf16_lossy(&buf[..len.min(64)]);
                let mut cls = [0u16; 64];
                let cl = GetClassNameW(h, &mut cls) as usize;
                let class = String::from_utf16_lossy(&cls[..cl.min(64)]);
                let mut pid: u32 = 0;
                GetWindowThreadProcessId(h, Some(&mut pid as *mut u32));
                let st = GetWindowLongW(h, GWL_STYLE);
                let ex = GetWindowLongW(h, GWL_EXSTYLE);
                crate::log_line(&format!(
                    "presswin pid={pid} cls='{class}' rect={},{},{},{} st={st:#x} ex={ex:#x} '{title}'",
                    rc.left, rc.top, rc.right, rc.bottom
                ));
                t.n += 1;
                true.into()
            }
            let mut w = W { n: 0 };
            let _ = EnumWindows(Some(visit), LPARAM(&mut w as *mut W as isize));
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = tag;
    }
}

/// Window census for phantom-tile hunts: every visible non-empty top-level
/// window with owner PID, rect and style bits. One write_all per line (see
/// log_line) so IPC + main threads can't garble each other.
pub fn log_winlist() {    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
        use windows::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetWindowLongW, GetWindowRect, GetWindowTextW,
            GetWindowThreadProcessId, IsWindowVisible, GWL_EXSTYLE, GWL_STYLE,
        };
        struct W {
            n: i32,
        }
        unsafe extern "system" fn visit(h: HWND, lp: LPARAM) -> BOOL {
            let t = &mut *(lp.0 as *mut W);
            if t.n >= 60 {
                return true.into();
            }
            if !IsWindowVisible(h).as_bool() {
                return true.into();
            }
            let mut rc = RECT::default();
            if GetWindowRect(h, &mut rc).is_err() {
                return true.into();
            }
            if rc.right - rc.left <= 0 || rc.bottom - rc.top <= 0 {
                return true.into();
            }
            let mut buf = [0u16; 48];
            let len = GetWindowTextW(h, &mut buf) as usize;
            let title = String::from_utf16_lossy(&buf[..len.min(48)]);
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(h, Some(&mut pid as *mut u32));
            let st = GetWindowLongW(h, GWL_STYLE);
            let ex = GetWindowLongW(h, GWL_EXSTYLE);
            crate::log_line(&format!(
                "winlist pid={pid} rect={},{},{},{} st={st:#x} ex={ex:#x} '{title}'",
                rc.left, rc.top, rc.right, rc.bottom
            ));
            t.n += 1;
            true.into()
        }
        let mut w = W { n: 0 };
        unsafe {
            let _ = EnumWindows(Some(visit), LPARAM(&mut w as *mut W as isize));
        }
        crate::log_line(&format!("winlist done n={}", w.n));
    }
    #[cfg(not(target_os = "windows"))]
    crate::log_line("winlist: windows-only");
}

/// Full-screen BMP screenshot (DWM-composed: includes our layered/topmost
/// windows, exactly what the eye sees). Worker-thread safe (pure Win32, no
/// Slint handles) — the field recorder calls this mid-drag.
pub fn save_screen_bmp(path: &std::path::Path) -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Gdi::*;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
        };
        unsafe {
            let w = GetSystemMetrics(SM_CXSCREEN);
            let h = GetSystemMetrics(SM_CYSCREEN);
            if w <= 0 || h <= 0 {
                return false;
            }
            let hdc = GetDC(HWND(0));
            if hdc.0 == 0 {
                return false;
            }
            let mem = CreateCompatibleDC(hdc);
            if mem.0 == 0 {
                ReleaseDC(HWND(0), hdc);
                return false;
            }
            let bmp = CreateCompatibleBitmap(hdc, w, h);
            if bmp.0 == 0 {
                DeleteDC(mem);
                ReleaseDC(HWND(0), hdc);
                return false;
            }
            let old: HGDIOBJ = SelectObject(mem, bmp);
            let blt_ok = BitBlt(mem, 0, 0, w, h, hdc, 0, 0, SRCCOPY).is_ok();
            SelectObject(mem, old);
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: h, // bottom-up DIB (GDI default): rows land
                    // in the file exactly as BMP expects them.
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: 0, // BI_RGB
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [RGBQUAD::default()],
            };
            let mut px = vec![0u8; (w as usize) * 4 * (h as usize)];
            let lines = GetDIBits(
                mem,
                bmp,
                0,
                h as u32,
                Some(px.as_mut_ptr() as *mut std::ffi::c_void),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            DeleteObject(bmp);
            DeleteDC(mem);
            ReleaseDC(HWND(0), hdc);
            if !blt_ok || lines == 0 {
                return false;
            }
            let mut hdr = [0u8; 54];
            hdr[0] = b'B';
            hdr[1] = b'M';
            hdr[2..6].copy_from_slice(&((54 + px.len()) as u32).to_le_bytes());
            hdr[10] = 54;
            hdr[14] = 40;
            hdr[18..22].copy_from_slice(&(w as u32).to_le_bytes());
            hdr[22..26].copy_from_slice(&(h as u32).to_le_bytes());
            hdr[26] = 1;
            hdr[28] = 32;
            match std::fs::File::create(path) {
                Ok(mut f) => {
                    use std::io::Write;
                    f.write_all(&hdr).is_ok() && f.write_all(&px).is_ok()
                }
                Err(_) => false,
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
        false
    }
}

/// Small region BMP around a point (clamped to the screen): ~1MB, fast
/// enough for a dense burst through one press-hold to catch sub-150ms
/// flashes that full-screen captures straddle. Same worker-thread rules.
pub fn save_region_bmp(path: &std::path::Path, cx: i32, cy: i32, w: i32, h: i32) -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Gdi::*;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
        };
        unsafe {
            let sw = GetSystemMetrics(SM_CXSCREEN);
            let sh = GetSystemMetrics(SM_CYSCREEN);
            if sw <= 0 || sh <= 0 {
                return false;
            }
            let x = cx.saturating_sub(w / 2).clamp(0, (sw - 1).max(0));
            let y = cy.saturating_sub(h / 2).clamp(0, (sh - 1).max(0));
            let w = w.min(sw - x).max(1);
            let h = h.min(sh - y).max(1);
            let hdc = GetDC(HWND(0));
            if hdc.0 == 0 {
                return false;
            }
            let mem = CreateCompatibleDC(hdc);
            if mem.0 == 0 {
                ReleaseDC(HWND(0), hdc);
                return false;
            }
            let bmp = CreateCompatibleBitmap(hdc, w, h);
            if bmp.0 == 0 {
                DeleteDC(mem);
                ReleaseDC(HWND(0), hdc);
                return false;
            }
            let old: HGDIOBJ = SelectObject(mem, bmp);
            let blt_ok = BitBlt(mem, 0, 0, w, h, hdc, x, y, SRCCOPY).is_ok();
            SelectObject(mem, old);
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: 0,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [RGBQUAD::default()],
            };
            let mut px = vec![0u8; (w as usize) * 4 * (h as usize)];
            let lines = GetDIBits(
                mem,
                bmp,
                0,
                h as u32,
                Some(px.as_mut_ptr() as *mut std::ffi::c_void),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            DeleteObject(bmp);
            DeleteDC(mem);
            ReleaseDC(HWND(0), hdc);
            if !blt_ok || lines == 0 {
                return false;
            }
            let mut hdr = [0u8; 54];
            hdr[0] = b'B';
            hdr[1] = b'M';
            hdr[2..6].copy_from_slice(&((54 + px.len()) as u32).to_le_bytes());
            hdr[10] = 54;
            hdr[14] = 40;
            hdr[18..22].copy_from_slice(&(w as u32).to_le_bytes());
            hdr[22..26].copy_from_slice(&(h as u32).to_le_bytes());
            hdr[26] = 1;
            hdr[28] = 32;
            match std::fs::File::create(path) {
                Ok(mut f) => {
                    use std::io::Write;
                    f.write_all(&hdr).is_ok() && f.write_all(&px).is_ok()
                }
                Err(_) => false,
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (path, cx, cy, w, h);
        false
    }
}

/// Global cursor position in physical pixels.
pub fn cursor_position() -> (i32, i32) {
    #[cfg(target_os = "windows")]
    unsafe {
        let mut pt = windows::Win32::Foundation::POINT { x: 0, y: 0 };
        if GetCursorPos(&mut pt).is_ok() {
            return (pt.x, pt.y);
        }
        (0, 0)
    }
    // Linux/X11 (and XWayland on Wayland sessions): the hover-expand math
    // polls this every 50ms — a stuck (0,0) means the pill can never
    // expand. Pure-Rust XQueryPointer, graceful (0,0) when no X is up.
    #[cfg(not(target_os = "windows"))]
    {
        x11q::cursor_pos().unwrap_or((0, 0))
    }
}

/// Cursor position + "any mouse button currently held", from ONE platform
/// query. The menu dismiss logic must never mix a fresh button state with a
/// stale position. `None` means the query itself failed (X11 connection
/// hiccup) — callers must not read that as (0,0)/"outside" or a single bad
/// X round-trip will snap the menu and flyout shut.
pub fn pointer_state() -> Option<(i32, i32, bool)> {
    #[cfg(target_os = "windows")]
    unsafe {
        let mut pt = windows::Win32::Foundation::POINT { x: 0, y: 0 };
        if GetCursorPos(&mut pt).is_err() {
            return None;
        }
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON,
        };
        let down = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000 != 0)
            || (GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16 & 0x8000 != 0);
        Some((pt.x, pt.y, down))
    }
    #[cfg(not(target_os = "windows"))]
    {
        x11q::pointer_state()
    }
}

/// Physical Ctrl+Space state for the hold-mode watchdog: the OS hotkey
/// hook can swallow a Released event (focus grabs, X grab loss), which
/// left hold-mode sessions running until the next press. The 50ms tick
/// polls this and stops the session once the keys are really up.
/// `None` = unknown (query failed) — the watchdog stays idle then.
pub fn ctrl_space_down() -> Option<bool> {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            GetAsyncKeyState, VK_CONTROL, VK_SPACE,
        };
        let ctrl = GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000 != 0;
        let space = GetAsyncKeyState(VK_SPACE.0 as i32) as u16 & 0x8000 != 0;
        Some(ctrl && space)
    }
    #[cfg(not(target_os = "windows"))]
    {
        x11q::ctrl_space_down()
    }
}

/// Physical Ctrl+Alt+Space state for the Agentic assistant hold-mode watchdog.
pub fn assistant_hotkey_down() -> Option<bool> {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            GetAsyncKeyState, VK_CONTROL, VK_MENU, VK_SPACE,
        };
        let ctrl = GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000 != 0;
        let alt = GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000 != 0;
        let space = GetAsyncKeyState(VK_SPACE.0 as i32) as u16 & 0x8000 != 0;
        Some(ctrl && alt && space)
    }
    #[cfg(not(target_os = "windows"))]
    {
        x11q::assistant_hotkey_down()
    }
}

/// Logical (DIP) scale of the monitor hosting this window.
pub fn window_scale(window: &slint::Window) -> f32 {
    #[cfg(target_os = "windows")]
    if let Some(raw) = hwnd_of(window) {
        return dpi_scale(raw);
    }
    #[cfg(not(target_os = "windows"))]
    {
        // Slint 1.9 exposes no per-screen scale; the X server's EDID-based
        // DPI (via XRandR) matches the desktop's scale on XFCE4/Cinnamon and
        // under XWayland. Cached process-wide (monitors rarely change).
        let _ = window;
        x11q::ui_scale()
    }
    #[cfg(target_os = "windows")]
    1.0
}
/// Screen size in physical pixels (primary monitor).
pub fn screen_size() -> (i32, i32) {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
        (
            GetSystemMetrics(SM_CXSCREEN),
            GetSystemMetrics(SM_CYSCREEN),
        )
    }
    // Linux: XRandR union over all CRTCs (multi-display), root geometry
    // fallback, hardcoded last resort (never reached when X is up).
    #[cfg(not(target_os = "windows"))]
    {
        x11q::screen_size().unwrap_or((1920, 1080))
    }
}

/// Primary work area in physical pixels (left, top, right, bottom): the
/// screen minus the taskbar/appbars. Bottom-dock math MUST use this, not
/// screen_size(), or the pill hides behind the taskbar in both collapsed
/// and expanded states. Tracks the taskbar setting automatically: an
/// always-on taskbar shrinks the work area, an auto-hidden one spans the
/// full screen.
#[cfg(target_os = "windows")]
pub fn work_area() -> (i32, i32, i32, i32) {
    unsafe {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::{
            SystemParametersInfoW, SPI_GETWORKAREA,
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
        };
        let mut rc = RECT::default();
        let pv = &mut rc as *mut RECT as *mut std::ffi::c_void;
        if SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(pv),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
        {
            return (rc.left, rc.top, rc.right, rc.bottom);
        }
    }
    let (sw, sh) = screen_size();
    (0, 0, sw, sh)
}

#[cfg(not(target_os = "windows"))]
pub fn work_area() -> (i32, i32, i32, i32) {
    // Panel-aware via _NET_WORKAREA (set by XFCE4, Cinnamon, MATE panels and
    // visible under XWayland too): the bottom dock sits above the panel
    // instead of hiding behind it. Falls back to the full screen.
    let (sw, sh) = screen_size();
    if let Some(wa) = x11q::work_area() {
        return wa;
    }
    (0, 0, sw, sh)
}

/// True when the taskbar is set to auto-hide (ABM_GETSTATE & ABS_AUTOHIDE).
#[cfg(target_os = "windows")]
fn taskbar_autohide() -> bool {
    unsafe {
        use windows::Win32::Foundation::{HWND, LPARAM, RECT};
        use windows::Win32::UI::Shell::{
            ABM_GETSTATE, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage,
        };
        let mut abd = APPBARDATA {
            cbSize: std::mem::size_of::<APPBARDATA>() as u32,
            hWnd: HWND(0),
            uCallbackMessage: 0,
            uEdge: 0,
            rc: RECT::default(),
            lParam: LPARAM(0),
        };
        (SHAppBarMessage(ABM_GETSTATE, &mut abd) as u32 & ABS_AUTOHIDE) != 0
    }
}

/// Current taskbar ("Shell_TrayWnd") rect in physical pixels, when it is
/// actually drawn on-screen. An auto-hidden taskbar reports None while
/// tucked away and Some(...) while revealed (user hovering the edge).
#[cfg(target_os = "windows")]
fn tray_rect() -> Option<(i32, i32, i32, i32)> {
    unsafe {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::{
            FindWindowW, GetWindowRect, IsWindowVisible,
        };
        use windows::core::{w, PCWSTR};
        let hwnd = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null());
        if hwnd.0 == 0 || !IsWindowVisible(hwnd).as_bool() {
            return None;
        }
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_ok() {
            // A tucked-away auto-hide bar is a 2px sliver (or off-screen);
            // only a genuinely revealed bar counts.
            if rc.bottom - rc.top <= 2 || rc.right - rc.left <= 2 {
                return None;
            }
            Some((rc.left, rc.top, rc.right, rc.bottom))
        } else {
            None
        }
    }
}

/// Bottom-dock Y (physical px) for a footprint `ph` tall: just above the
/// taskbar in every mode. Always-on taskbar -> work-area bottom minus gap.
/// Auto-hide -> screen edge while tucked, taskbar-top minus gap while the
/// user has it revealed (hovering the edge). `gap` is physical px.
#[cfg(target_os = "windows")]
fn bottom_dock_y(ph: i32, gap: i32) -> i32 {
    let (sw, sh) = screen_size();
    let (_, _, _, wb) = work_area();
    if !taskbar_autohide() {
        return wb - ph - gap;
    }
    if let Some((l, t, r, b)) = tray_rect() {
        let h = b - t;
        let w = r - l;
        // Revealed bottom taskbar: a wide strip sitting on the screen bottom.
        if h > 8 && h < 300 && b >= sh - 2 && w > sw / 2 {
            return t - ph - gap;
        }
    }
    sh - ph - 8
}

/// Snap positions for the 3 docking stations.
/// 0=bottom-center (default), 1=right-middle, 2=left-middle.
/// Window size is LOGICAL px (Slint units); the screen is physical, so the
/// footprint is scaled here. Taskbar-aware: the bottom station sits just
/// above the taskbar (always-on -> work-area bottom; auto-hide -> screen
/// edge while tucked, taskbar-top while revealed), in BOTH collapsed and
/// expanded footprints. Sides centre in the work area and hug its edges,
/// so a side taskbar never covers them either. Gaps stay tight (8px bottom,
/// `margin`/6px sides) — docked, never floating mid-air.
pub fn dock_position(
    index: usize,
    logical_w: i32,
    logical_h: i32,
    margin: i32,
    scale: f32,
) -> (i32, i32) {
    let s = scale.max(0.5);
    let w = (logical_w as f32 * s).round() as i32;
    let h = (logical_h as f32 * s).round() as i32;
    #[cfg(target_os = "windows")]
    {
        let (sw, _) = screen_size();
        let (wl, wt, wr, wb) = work_area();
        match index % 3 {
            0 => ((sw - w) / 2, bottom_dock_y(h, 8)),
            1 => (wr - w - margin, wt + (wb - wt - h) / 2),
            _ => (wl + margin, wt + (wb - wt - h) / 2),
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let (wl, wt, wr, wb) = work_area();
        match index % 3 {
            0 => (wl + ((wr - wl - w) / 2).max(0), (wb - h - 10).max(wt)),
            1 => (wr - w - margin, wt + ((wb - wt - h) / 2).max(0)),
            _ => (wl + margin, wt + ((wb - wt - h) / 2).max(0)),
        }
    }
}

#[cfg(target_os = "windows")]
pub fn dpi_scale(hwnd_raw: isize) -> f32 {
    unsafe {
        let dpi = GetDpiForWindow(HWND(hwnd_raw as _));
        dpi as f32 / 96.0
    }
}

/// Monitor scale of the primary display, usable BEFORE any window exists
/// (app startup, initial dashboard sizing). `window_scale` needs an HWND.
#[cfg(target_os = "windows")]
pub fn system_scale() -> f32 {
    use windows::Win32::UI::HiDpi::GetDpiForSystem;
    unsafe { GetDpiForSystem() as f32 / 96.0 }
}

#[cfg(not(target_os = "windows"))]
pub fn system_scale() -> f32 {
    // X11/Slint report logical pixels 1:1 on the platforms we ship; the pill
    // and dashboard are laid out in DIPs there.
    1.0
}

/// Centre an app window in the primary work area (physical px). Used on the
/// dashboard's first show so a large default size never opens half off-screen
/// on a short display (e.g. 1536x960 at 125%).
pub fn center_on_work_area(window: &slint::Window) {
    #[cfg(target_os = "windows")]
    if let (Some((wl, wt, wr, wb)), Some(raw)) = (native_rect(window), hwnd_of(window)) {
        let (al, at, ar, ab) = work_area();
        let (w, h) = (wr - wl, wb - wt);
        let x = al + ((ar - al) - w).max(0) / 2;
        let y = at + ((ab - at) - h).max(0) / 2;
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, HWND_TOP};
            let _ = SetWindowPos(
                HWND(raw as _),
                HWND_TOP,
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = window;
    }
}

/// Measure single-line text width in LOGICAL px with GDI using the same
/// family/weight Slint renders (Segoe UI). Used to shrink-wrap the upper
/// text pill tightly around its content. Falls back to a char estimate.
pub fn measure_text(window: &slint::Window, text: &str, logical_px: f32, semibold: bool) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::{HWND, RECT};
        use windows::Win32::Graphics::Gdi::{
            CreateFontW, DeleteObject, DrawTextW, GetDC, ReleaseDC, SelectObject,
            HGDIOBJ, DT_CALCRECT, DT_NOPREFIX, DT_SINGLELINE,
        };
        use windows::core::PCWSTR;
        let scale = window_scale(window).max(0.5);
        unsafe {
            let hdc = GetDC(HWND(0));
            if hdc.0 == 0 {
                return estimate(text, logical_px);
            }
            let phys_h = -((logical_px * scale).round() as i32).max(1);
            let weight: i32 = if semibold { 600 } else { 400 };
            let face: Vec<u16> = "Segoe UI".encode_utf16().chain(std::iter::once(0)).collect();
            let hfont = CreateFontW(
                phys_h, 0, 0, 0, weight, 0, 0, 0, 0, 0, 0, 0, 0,
                PCWSTR(face.as_ptr()),
            );
            let mut w = estimate(text, logical_px) * scale;
            if hfont.0 != 0 {
                let hgdi = HGDIOBJ(hfont.0);
                let old: HGDIOBJ = SelectObject(hdc, hgdi);
                let mut wide: Vec<u16> = text.encode_utf16().collect();
                let mut rc = RECT::default();
                if DrawTextW(hdc, &mut wide, &mut rc, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX) > 0
                {
                    w = (rc.right - rc.left) as f32;
                }
                SelectObject(hdc, old);
                let _ = DeleteObject(hgdi);
            }
            let _ = ReleaseDC(HWND(0), hdc);
            w / scale
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = window;
        let _ = semibold;
        // No GDI equivalent without a font stack: Slint falls back to
        // fontconfig sans (DejaVu Sans on Mint — wider than Segoe UI), so
        // the Windows 0.55 average would under-measure and the pill would
        // jump widths on expand. 0.60 matches DejaVu Sans Latin average.
        estimate(text, logical_px) * 1.09
    }
}

#[allow(dead_code)]
fn estimate(text: &str, logical_px: f32) -> f32 {
    text.chars().count() as f32 * logical_px * 0.55
}

/// True when an X display can be opened (Linux hotkey-thread guard: the
/// global-hotkey backend segfaults in XDefaultRootWindow on a null display,
/// so the app skips hotkey registration entirely instead of crashing).
/// (Linux-only caller today; kept cross-platform for the next caller.)
#[allow(dead_code)]
pub fn can_open_x_display() -> bool {
    #[cfg(target_os = "windows")]
    {
        true
    }
    #[cfg(not(target_os = "windows"))]
    {
        x11q::can_connect()
    }
}

/// Native X window id of a Slint window (connectionless — read straight
/// off the winit handle). Used for chrome work and for telling our own
/// windows apart from the user's textbox in focus capture.
#[cfg(not(target_os = "windows"))]
pub fn xid_of(window: &slint::Window) -> Option<u32> {
    let binding = window.window_handle();
    let wh = binding.window_handle().ok()?;
    match wh.as_raw() {
        RawWindowHandle::Xlib(h) => Some(h.window as u32),
        RawWindowHandle::Xcb(h) => Some(h.window.into()),
        _ => None,
    }
}

/// Linux true-widget layering for one Slint window: EWMH atoms/hints plus
/// override-redirect (once) and a stacking raise. No-op without an X id.
#[cfg(not(target_os = "windows"))]
pub fn ensure_widget_top(window: &slint::Window) {
    if let Some(xid) = xid_of(window) {
        x11q::ensure_widget_top(xid);
    }
}
#[cfg(target_os = "windows")]
pub fn ensure_widget_top(_window: &slint::Window) {}

/// True when the OS has minimized this window (taskbar button / minimize
/// button). Slint's winit backend collapses the window to a placeholder
/// `-32000,-32000` and drops the redirect bitmap, so re-activating it can
/// paint nothing (the user's "taskbar restore shows a white window" glitch).
#[cfg(target_os = "windows")]
pub fn is_minimized(window: &slint::Window) -> bool {
    let Some(raw) = hwnd_of(window) else {
        return false;
    };
    use windows::Win32::UI::WindowsAndMessaging::IsIconic;
    unsafe { IsIconic(windows::Win32::Foundation::HWND(raw as _)).as_bool() }
}
#[cfg(not(target_os = "windows"))]
pub fn is_minimized(_window: &slint::Window) -> bool {
    false
}

/// Strip window-manager chrome on X11 (XFCE/xfwm4, Cinnamon-X11, XWayland):
/// no title bar, no taskbar/pager entry, always-on-top, sticky. Without
/// this the pill carries an OS caption, its reported position includes the
/// frame offset, and every anchor computation (menu, flyout, dock) drifts —
/// the "nothing like Windows" gap. No-op when no X window exists yet.
/// Hide and immediately re-show the window, forcing DWM through a full
/// hide/show cycle with a fresh placement + re-present. A persistent bug on
/// some Windows builds never composites a Slint window that was created
/// hidden once but shown unchanged — the visible effect is an invisible-or-
/// stale window until some other event forces the paint. The manual cycle
/// (verified to cure the symptom) replays as three proven steps. Use ONLY
/// for windows that are re-shown after creation when a visible flicker can
/// be absorbed (menus, flyouts, textboard) — never on windows that stay
/// mapped all the time (the pill), so their old (smooth) 50 ms timings hold.
/// Re-show via SLINT API (not Win32 ShowWindow), because SLINT_DESTROY_WINDOW_ON_HIDE=1
/// makes hide() destroy the HWND and show() re-create it with a fresh,
/// fully-painted surface — exactly what an invalidate-DWM-redirect happens to need.
/// Win32 SW_HIDE/SW_SHOW preserves the broken HWND, so the first show fixes
/// nothing for this glitch (we verified the window stayed white).
pub fn hide_show_cycle(window: &slint::Window, hold_ms: u64) {
    if let Err(e) = window.hide() {
        crate::log_line(&format!("hide_show_cycle: hide() FAILED: {e:?}"));
        return;
    }
    std::thread::sleep(std::time::Duration::from_millis(hold_ms));
    if let Err(e) = window.show() {
        crate::log_line(&format!("hide_show_cycle: show() FAILED: {e:?}"));
        return;
    }
    configure_app_window(window);
    window.request_redraw();
}

/// Place a widget at an explicit physical position, AFTER it is mapped.
///
/// Slint's `Window::set_position()` before the native window exists is a
/// no-op on the X11 backend: the window is created on first `show()` and the
/// window manager places it (centred). Windows masked this with the
/// hide/show re-present cycle; Linux did not, so the right-click menu opened
/// in the middle of the screen on Mint. On X11 this applies the geometry
/// directly to the native window via ConfigureWindow, which always sticks.
pub fn place_window(window: &slint::Window, x: i32, y: i32) {
    window.set_position(slint::PhysicalPosition { x, y });
    #[cfg(not(target_os = "windows"))]
    if let Some(xid) = xid_of(window) {
        // Log only when the target changes (this is re-asserted every poll
        // tick while a menu is open, so per-call logging would flood).
        use std::sync::{Mutex as StdMutex, OnceLock as StdOnceLock};
        static LAST: StdOnceLock<StdMutex<Option<(u32, i32, i32)>>> = StdOnceLock::new();
        let changed = LAST
            .get_or_init(|| StdMutex::new(None))
            .lock()
            .map(|mut l| {
                let c = *l != Some((xid, x, y));
                *l = Some((xid, x, y));
                c
            })
            .unwrap_or(false);
        if changed {
            crate::log_line(&format!("place_window xid={xid} -> {x},{y}"));
        }
        x11q::move_to(xid, x, y);
    }
}

/// Raise the window above managed X11 siblings. Override-redirect (the pill)
/// siblings always win on their own — menus must therefore be raised ABOVE
/// after the pill's raise to sit above it (last raise wins). Leaves
/// override-redirect untouched so menus stay managed and focusable.
/// No-op outside Linux (Windows uses the winit TOPMOST order directly).
pub fn raise_above_all(window: &slint::Window) {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = window;
    }
    #[cfg(target_os = "linux")]
    {
        let Some(xid) = xid_of(window) else {
            return;
        };
        x11q::raise_above_all(xid);
    }
}

#[cfg(not(target_os = "windows"))]
pub fn strip_chrome(window: &slint::Window) {
    let Some(xid) = xid_of(window) else {
        return;
    };
    x11q::strip_chrome(xid);
}

/// Pure-Rust X11 queries backing the Linux widget math (cursor, screens,
/// work area, DPI). One shared connection per thread (reconnecting once on
/// failure) — callers never block on repeated X11 handshakes and never
/// panic; failures degrade to None so callers fall back to safe constants.
#[cfg(not(target_os = "windows"))]
mod x11q {
    use x11rb::connection::Connection;
    use x11rb::protocol::randr::ConnectionExt as _;
    use x11rb::protocol::xproto::{AtomEnum, ConfigureWindowAux, ConnectionExt as _, MapState, StackMode};
    use x11rb::rust_connection::RustConnection;
    // change_property32 et al live on the wrapper trait, not the protocol
    // traits above.
    use x11rb::wrapper::ConnectionExt as _;

    thread_local! {
        /// One X11 connection per process, reused for every query.
        ///
        /// Opening a fresh connection per call (an MIT-MAGIC-COOKIE
        /// handshake + protocol setup) used to happen for EVERY probe —
        /// cursor position is polled every 50 ms, and a right-click does
        /// half a dozen of these in a row. When the X server stalled (fd
        /// table full, or just slow) connect() blocked the whole UI thread
        /// and the app froze. One cached connection (reconnecting once on
        /// failure) keeps the event loop responsive and is cheaper for the
        /// server too.
        static CONN: std::cell::RefCell<Option<(RustConnection, u32)>> =
            const { std::cell::RefCell::new(None) };
    }

    fn make_connection() -> Option<(RustConnection, u32)> {
        let (conn, screen) = RustConnection::connect(None).ok()?;
        let root = conn.setup().roots.get(screen)?.root;
        Some((conn, root))
    }

    /// Run `f` on the shared connection; on failure drop it and retry once
    /// with a freshly opened one. All callers live on the UI thread, which
    /// is what makes the thread_local correct. `f: Fn` (not FnOnce) because
    /// the retry invokes it up to two times.
    fn with_conn<F: Fn(&RustConnection, u32) -> Option<R>, R>(f: F) -> Option<R> {
        CONN.with(|cell| {
            for attempt in 0..2 {
                let mut slot = cell.borrow_mut();
                if slot.is_none() {
                    *slot = make_connection();
                }
                let Some((conn, root)) = slot.as_ref() else {
                    return None;
                };
                if let Some(r) = f(conn, *root) {
                    return Some(r);
                }
                // Query failed — the server may have dropped us; reconnect once.
                if attempt == 0 {
                    *slot = None;
                }
            }
            None
        })
    }

    pub fn can_connect() -> bool {
        with_conn(|_conn, _root| Some(())).is_some()
    }

    /// Map an already-created X11 window if the server says it is not
    /// viewable, then raise it. Used after show(): winit can report success
    /// while the window stays IsUnMapped on Xfwm4, which makes the pill
    /// invisible even though Slint's `is_visible()` is true.
    pub fn ensure_mapped(xid: u32) {
        with_conn(|conn, _root| {
            let viewable = conn
                .get_window_attributes(xid)
                .ok()?
                .reply()
                .ok()
                .map(|a| a.map_state == MapState::VIEWABLE)
                .unwrap_or(false);
            if viewable {
                return Some(());
            }
            conn.map_window(xid).ok()?.check().ok()?;
            let _ = conn
                .configure_window(xid, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))
                .ok()
                .and_then(|c| c.check().ok());
            let _ = conn.flush();
            Some(())
        });
    }

    /// Single XQueryPointer reply: root coords + held mouse buttons.
    /// Button1/2/3 mask bits are 1<<8 / 1<<9 / 1<<10. `None` on any X error —
    /// never fabricate (0,0), which would look like "pointer left the menu".
    pub fn pointer_state() -> Option<(i32, i32, bool)> {
        with_conn(|conn, root| {
            let r = conn.query_pointer(root).ok()?.reply().ok()?;
            let mask = u16::from(r.mask);
            let buttons = u16::from(x11rb::protocol::xproto::KeyButMask::BUTTON1)
                | u16::from(x11rb::protocol::xproto::KeyButMask::BUTTON2)
                | u16::from(x11rb::protocol::xproto::KeyButMask::BUTTON3);
            Some((r.root_x as i32, r.root_y as i32, mask & buttons != 0))
        })
    }

    pub fn cursor_pos() -> Option<(i32, i32)> {
        pointer_state().map(|(x, y, _)| (x, y))
    }

    /// Physical Ctrl+Space via the X keymap bitmask: keycode 105 = Right
    /// Ctrl, 37 = Left Ctrl, 65 = Space. One XQueryKeymap reply.
    pub fn ctrl_space_down() -> Option<bool> {
        with_conn(|conn, _root| {
            let km = conn.query_keymap().ok()?.reply().ok()?;
            let bits: Vec<u8> = km.keys.to_vec();
            let bit = |code: u32| -> bool {
                bits.get((code / 8) as usize)
                    .map(|b| (b >> (code % 8)) & 1 != 0)
                    .unwrap_or(false)
            };
            Some((bit(37) || bit(105)) && bit(65))
        })
    }

    /// Physical Ctrl+Alt+Space via X keymap bitmask: 64 = Left Alt, 108 = Right Alt.
    pub fn assistant_hotkey_down() -> Option<bool> {
        with_conn(|conn, _root| {
            let km = conn.query_keymap().ok()?.reply().ok()?;
            let bits: Vec<u8> = km.keys.to_vec();
            let bit = |code: u32| -> bool {
                bits.get((code / 8) as usize)
                    .map(|b| (b >> (code % 8)) & 1 != 0)
                    .unwrap_or(false)
            };
            Some((bit(37) || bit(105)) && (bit(64) || bit(108)) && bit(65))
        })
    }

    /// Union of all enabled CRTCs (multi-display); root geometry fallback.
    pub fn screen_size() -> Option<(i32, i32)> {
        with_conn(|conn, root| {
            if let Ok(res) = randr_get_resources(conn, root) {
                let (mut x1, mut y1) = (i32::MAX, i32::MAX);
                let (mut x2, mut y2) = (i32::MIN, i32::MIN);
                let mut any = false;
                for info in res {
                    any = true;
                    x1 = x1.min(info.0);
                    y1 = y1.min(info.1);
                    x2 = x2.max(info.0 + info.2);
                    y2 = y2.max(info.1 + info.3);
                }
                if any {
                    return Some((x2 - x1, y2 - y1));
                }
            }
            let g = conn.get_geometry(root).ok()?.reply().ok()?;
            Some((g.width as i32, g.height as i32))
        })
    }

    /// Enabled CRTC rects as (x, y, w, h).
    fn randr_get_resources(
        conn: &RustConnection,
        root: u32,
    ) -> Result<Vec<(i32, i32, i32, i32)>, ()> {
        let res = conn
            .randr_get_screen_resources_current(root)
            .map_err(|_| ())?
            .reply()
            .map_err(|_| ())?;
        let mut out = Vec::new();
        for crtc in &res.crtcs {
            let info = conn
                .randr_get_crtc_info(*crtc, res.config_timestamp)
                .map_err(|_| ())?
                .reply()
                .map_err(|_| ())?;
            if info.mode != 0 && info.width > 0 && info.height > 0 {
                out.push((
                    info.x as i32,
                    info.y as i32,
                    info.width as i32,
                    info.height as i32,
                ));
            }
        }
        Ok(out)
    }

    /// First _NET_WORKAREA rect as (left, top, right, bottom).
    /// Property format is [x, y, width, height] CARDINALs per desktop.
    pub fn work_area() -> Option<(i32, i32, i32, i32)> {
        with_conn(|conn, root| {
            let atom = conn.intern_atom(false, b"_NET_WORKAREA").ok()?.reply().ok()?.atom;
            let prop = conn
                .get_property(false, root, atom, AtomEnum::CARDINAL, 0, 4)
                .ok()?
                .reply()
                .ok()?;
            if prop.format != 32 || prop.value.len() < 16 {
                return None;
            }
            let mut v = [0u32; 4];
            for (i, chunk) in prop.value.chunks_exact(4).take(4).enumerate() {
                v[i] = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            }
            let (x, y, w, h) = (v[0] as i32, v[1] as i32, v[2] as i32, v[3] as i32);
            if w <= 0 || h <= 0 {
                return None;
            }
            Some((x, y, x + w, y + h))
        })
    }

    /// Desktop UI scale: Xft.dpi first (what winit honors on X11/XFCE —
    /// the Mint box declares 111dpi → 1.156, while the EDID math sees only
    /// the downscaled X screen and wrongly returns 1.0), EDID fallback.
    pub fn ui_scale() -> f32 {
        static SCALE: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
        *SCALE.get_or_init(|| xft_scale().or_else(edid_scale).unwrap_or(1.0))
    }

    /// Xft.dpi from the RESOURCE_MANAGER root property (set by
    /// xfce4-settings / cinnamon-settings-daemons from the UI scale).
    fn xft_scale() -> Option<f32> {
        with_conn(|conn, root| {
            let rm = conn.intern_atom(false, b"RESOURCE_MANAGER").ok()?.reply().ok()?.atom;
            let prop = conn
                .get_property(
                    false,
                    root,
                    rm,
                    x11rb::protocol::xproto::AtomEnum::STRING,
                    0,
                    8192,
                )
                .ok()?
                .reply()
                .ok()?;
            if prop.format != 8 {
                return None;
            }
            let s = std::str::from_utf8(&prop.value).ok()?;
            for line in s.lines() {
                if let Some(rest) = line.trim_start().strip_prefix("Xft.dpi:") {
                    if let Ok(dpi) = rest.trim().parse::<f32>() {
                        if (48.0..=576.0).contains(&dpi) {
                            return Some((dpi / 96.0).clamp(1.0, 3.0));
                        }
                    }
                }
            }
            None
        })
    }

    fn edid_scale() -> Option<f32> {
        with_conn(|conn, root| {
            let res = conn.randr_get_screen_resources_current(root).ok()?.reply().ok()?;
            for output in &res.outputs {
                let info = conn
                    .randr_get_output_info(*output, res.config_timestamp)
                    .ok()?
                    .reply()
                    .ok()?;
                // Lit CRTC + known physical size => trustworthy DPI.
                if info.crtc != 0 && info.mm_width > 0 {
                    let crtc = conn
                        .randr_get_crtc_info(info.crtc, res.config_timestamp)
                        .ok()?
                        .reply()
                        .ok()?;
                    if crtc.width == 0 {
                        continue;
                    }
                    let dpi = crtc.width as f32 * 25.4 / info.mm_width as f32;
                    let s = ((dpi / 96.0) * 4.0).round() / 4.0;
                    return Some(s.clamp(1.0, 3.0));
                }
            }
            None
        })
    }

    /// True-widget layering via override-redirect + raise. EWMH ABOVE keeps
    /// the pill above normal windows, but xfwm4 (correctly per EWMH) stacks
    /// FULLSCREEN windows above ABOVE — a fullscreen video buries the pill.
    /// Override-redirect bypasses the WM entirely (the conky/dock technique):
    /// no decorations, no taskbar entry, never restacked below managed
    /// windows. The remap dance runs ONCE per window (override-redirect only
    /// takes effect on map — one flicker at startup); every later call just
    /// re-raises, so even fullscreen apps can't cover the pill for more than
    /// ~2s (the poll heartbeat). Best-effort: failures are silent, atoms
    /// from strip_chrome remain as fallback.
    pub fn raise_above_all(xid: u32) {
        let _ = with_conn(|conn, _root| {
            let aux = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
            let _ = conn
                .configure_window(xid, &aux)
                .ok()
                .and_then(|c| c.check().ok());
            Some(())
        });
    }

    /// Move an already-mapped X11 window. Position requests sent before the
    /// first map are dropped by the WM, so menus re-apply theirs here.
    pub fn move_to(xid: u32, x: i32, y: i32) {
        let _ = with_conn(|conn, _root| {
            let aux = ConfigureWindowAux::new().x(x).y(y);
            let _ = conn
                .configure_window(xid, &aux)
                .ok()
                .and_then(|c| c.check().ok());
            let _ = conn.flush();
            Some(())
        });
    }

    pub fn ensure_widget_top(xid: u32) {
        use x11rb::protocol::xproto::{
            ChangeWindowAttributesAux, ConfigureWindowAux, StackMode,
        };
        use std::collections::HashSet;
        use std::sync::{Mutex, OnceLock};
        static OR_APPLIED: OnceLock<Mutex<HashSet<u32>>> = OnceLock::new();
        let or_applied = OR_APPLIED.get_or_init(|| Mutex::new(HashSet::new()));
        let first = or_applied
            .lock()
            .map(|mut s| s.insert(xid))
            .unwrap_or(false);
        let ok_raise = with_conn(|conn, _root| {
            if first {
                let aux = ChangeWindowAttributesAux::new().override_redirect(1);
                let ok = conn
                    .change_window_attributes(xid, &aux)
                    .ok()
                    .and_then(|c| c.check().ok())
                    .is_some();
                // Remap: the redirect only takes effect on map.
                let remapped = ok
                    && conn
                        .unmap_window(xid)
                        .ok()
                        .and_then(|c| c.check().ok())
                        .is_some()
                    && conn
                        .map_window(xid)
                        .ok()
                        .and_then(|c| c.check().ok())
                        .is_some();
                if remapped {
                    crate::log_line(&format!(
                        "x11 override-redirect applied xid={xid} (true-widget layer)"
                    ));
                } else if let Ok(mut s) = or_applied.lock() {
                    s.remove(&xid);
                }
            }
            // Heartbeat raise: stacking above everything, including fullscreen
            // managed windows (the WM never touches us, so nothing re-lowers).
            let aux = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
            let _ = conn
                .configure_window(xid, &aux)
                .ok()
                .and_then(|c| c.check().ok());
            Some(())
        });
        let _ = ok_raise;
    }

    /// Frameless widget chrome via EWMH/Motif hints. Best-effort one-shot:
    /// any failure returns silently (the window still works, just decorated).
    /// Logs what stuck (read back from the server) so a silent no-op shows
    /// in the log instead of on the screen.
    pub fn strip_chrome(xid: u32) {
        with_conn(|conn, _root| {
            use x11rb::protocol::xproto::{AtomEnum, PropMode};
            let intern = |name: &[u8]| -> Option<u32> {
                conn.intern_atom(false, name)
                    .ok()?
                    .reply()
                    .ok()
                    .map(|r| r.atom)
            };
        let motif = intern(b"_MOTIF_WM_HINTS");
        let wt = intern(b"_NET_WM_WINDOW_TYPE");
        let wt_util = intern(b"_NET_WM_WINDOW_TYPE_UTILITY");
        let ws = intern(b"_NET_WM_STATE");
        let wm_hints = intern(b"WM_HINTS");
        let mut applied: Vec<&str> = Vec::new();
        // _MOTIF_WM_HINTS = [flags, functions, decorations, input_mode,
        // status]; flags=2 (DECORATIONS valid), decorations=0 (none).
        if let Some(m) = motif {
            let hints: [u32; 5] = [2, 0, 0, 0, 0];
            if conn
                .change_property32(PropMode::REPLACE, xid, m, m, &hints)
                .ok()
                .and_then(|c| c.check().ok())
                .is_some()
            {
                applied.push("motif-nodecor");
            }
        }
        // WM_HINTS input=False: the widget never wants keyboard focus
        // (Linux parity for Windows WS_EX_NOACTIVATE — showing the pill
        // must not steal the textbox caret, or the next paste lands in us).
        // Format [flags, input, initial_state, ...]; flags bit0 = InputHint.
        if let Some(h) = wm_hints {
            let hints: [u32; 9] = [1, 0, 0, 0, 0, 0, 0, 0, 0];
            if conn
                .change_property32(PropMode::REPLACE, xid, h, h, &hints)
                .ok()
                .and_then(|c| c.check().ok())
                .is_some()
            {
                applied.push("hints-noinput");
            }
        }
        // UTILITY type: palette/toolbar semantics — floats above, no
        // taskbar/pager entry, no focus grab. (DIALOG was activist: some
        // WMs activate it on map, which read as "a window at the bottom".)
        if let (Some(t), Some(u)) = (wt, wt_util) {
            if conn
                .change_property32(PropMode::REPLACE, xid, t, AtomEnum::ATOM, &[u])
                .ok()
                .and_then(|c| c.check().ok())
                .is_some()
            {
                applied.push("type-utility");
            }
        }
        // ABOVE + SKIP_TASKBAR + SKIP_PAGER + STICKY (all desktops).
        if let Some(s) = ws {
            let mut states = Vec::new();
            for name in [
                b"_NET_WM_STATE_ABOVE".as_slice(),
                b"_NET_WM_STATE_SKIP_TASKBAR",
                b"_NET_WM_STATE_SKIP_PAGER",
                b"_NET_WM_STATE_STICKY",
            ] {
                if let Some(a) = intern(name) {
                    states.push(a);
                }
            }
            if !states.is_empty()
                && conn
                    .change_property32(PropMode::REPLACE, xid, s, AtomEnum::ATOM, &states)
                    .ok()
                    .and_then(|c| c.check().ok())
                    .is_some()
            {
                applied.push("state-above/taskbar/pager/sticky");
            }
        }
        // Read back: a WM that strips or ignores our state shows up here
        // (applied 4 atoms but 0 read back = the WM wiped them).
        let mut readback = String::new();
        if ws.is_some() {
            // Re-intern (cheap) to keep the borrow simple.
            if let Some(s2) = intern(b"_NET_WM_STATE") {
                if let Ok(cookie) =
                    conn.get_property(false, xid, s2, AtomEnum::ATOM, 0, 8)
                {
                    if let Ok(r) = cookie.reply() {
                        let n = if r.format == 32 { r.value.len() / 4 } else { 0 };
                        readback = format!(" (state atoms on window now: {n})");
                    }
                }
            }
        }
        // Log only failure signals (the re-strip runs every 2s while
        // visible — success stays silent like the Windows path).
        let zero_back = readback.contains("now: 0)");
        if applied.is_empty() || zero_back {
            crate::log_line(&format!(
                "x11 strip xid={xid}: applied=[{}]{readback}",
                applied.join(",")
            ));
        }
            Some(())
        });
    }

    /// Physical client geometry of an X11 window (ConfigureWindow/GetGeometry).
    pub fn window_client_size(xid: u32) -> Option<(i32, i32)> {
        with_conn(|conn, _root| {
            let g = conn.get_geometry(xid).ok()?.reply().ok()?;
            Some((g.width as i32, g.height as i32))
        })
    }

    /// Frameless but INPUT-CAPABLE window chrome for AgentChat: unlike the
    /// no-input pill/menu path, WM_HINTS input=True and a NORMAL window type
    /// so the WM gives it real keyboard focus. Kept above normal windows.
    pub fn strip_chrome_interactive(xid: u32) {
        with_conn(|conn, _root| {
            use x11rb::protocol::xproto::{AtomEnum, PropMode};
            let intern = |name: &[u8]| -> Option<u32> {
                conn.intern_atom(false, name)
                    .ok()?
                    .reply()
                    .ok()
                    .map(|r| r.atom)
            };
            let motif = intern(b"_MOTIF_WM_HINTS");
            let wt = intern(b"_NET_WM_WINDOW_TYPE");
            let wt_normal = intern(b"_NET_WM_WINDOW_TYPE_NORMAL");
            let ws = intern(b"_NET_WM_STATE");
            let wm_hints = intern(b"WM_HINTS");
            if let Some(m) = motif {
                let hints: [u32; 5] = [2, 0, 0, 0, 0];
                let _ = conn
                    .change_property32(PropMode::REPLACE, xid, m, m, &hints)
                    .ok()
                    .and_then(|c| c.check().ok());
            }
            // InputHint + input=True (bit 0 flag, input=1).
            if let Some(h) = wm_hints {
                let hints: [u32; 9] = [1, 1, 0, 0, 0, 0, 0, 0, 0];
                let _ = conn
                    .change_property32(PropMode::REPLACE, xid, h, h, &hints)
                    .ok()
                    .and_then(|c| c.check().ok());
            }
            if let (Some(t), Some(n)) = (wt, wt_normal) {
                let _ = conn
                    .change_property32(PropMode::REPLACE, xid, t, AtomEnum::ATOM, &[n])
                    .ok()
                    .and_then(|c| c.check().ok());
            }
            if let Some(st) = ws {
                let mut states = Vec::new();
                for name in [
                    b"_NET_WM_STATE_ABOVE".as_slice(),
                    b"_NET_WM_STATE_SKIP_PAGER",
                ] {
                    if let Some(a) = intern(name) {
                        states.push(a);
                    }
                }
                if !states.is_empty() {
                    let _ = conn
                        .change_property32(PropMode::REPLACE, xid, st, AtomEnum::ATOM, &states)
                        .ok()
                        .and_then(|c| c.check().ok());
                }
            }
            let _ = conn.flush();
            Some(())
        });
    }

    /// Ask the EWMH window manager to activate + focus a window, and set the
    /// X input focus directly as a fallback (some Xfwm4 setups ignore the
    /// ClientMessage if it arrives before the map settles).
    pub fn activate_window(xid: u32) {
        with_conn(|conn, root| {
            use x11rb::protocol::xproto::{
                ClientMessageEvent, EventMask, InputFocus, Time,
            };
            let intern = |name: &[u8]| -> Option<u32> {
                conn.intern_atom(false, name)
                    .ok()?
                    .reply()
                    .ok()
                    .map(|r| r.atom)
            };
            if let Some(active) = intern(b"_NET_ACTIVE_WINDOW") {
                let ev = ClientMessageEvent::new(32, xid, active, [2u32, 0, 0, 0, 0]);
                let _ = conn
                    .send_event(
                        false,
                        root,
                        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                        ev,
                    )
                    .ok()
                    .and_then(|c| c.check().ok());
            }
            let _ = conn
                .set_input_focus(InputFocus::PARENT, xid, Time::CURRENT_TIME)
                .ok()
                .and_then(|c| c.check().ok());
            // Give the WM a bounded moment to map/configure before focusing.
            for _ in 0..8 {
                std::thread::sleep(std::time::Duration::from_millis(15));
                let viewable = conn
                    .get_window_attributes(xid)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|a| a.map_state == MapState::VIEWABLE)
                    .unwrap_or(false);
                if viewable {
                    let _ = conn
                        .set_input_focus(InputFocus::PARENT, xid, Time::CURRENT_TIME)
                        .ok()
                        .and_then(|c| c.check().ok());
                    break;
                }
            }
            let _ = conn.flush();
            Some(())
        });
    }
}
