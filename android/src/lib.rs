//! QuickSTT for Android — touch-first on-device speech-to-text.
//!
//! Features:
//!   * Real 16 kHz microphone capture via NDK AAudio (`src/aaudio.c`),
//!   * Three ARM64 NEON-optimized speech engines (`needle`, `whisper-cli`,
//!     `transcribe-cli`) with **Cactus Whistle 16M** (`whistle.cact`) inbuilt
//!     directly inside the APK,
//!   * Real RAM model onloading & offloading (persistent `transcribe-cli --worker`
//!     sessions + pinned model buffers + idle auto-offload),
//!   * Always-on expandable floating bubble (`Bubble.java`): a sleek rounded-corner
//!     icon that morphs on press into a circular stadium pill with a pure black
//!     background, slight purple highlights, and 60/120fps super-smooth white
//!     waveforms (no microphone icons).

mod api;
mod audio;
mod conditioner;
mod platform;
mod store;
mod stt;

slint::include_modules!();

use slint::{ComponentHandle, Model};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Result of a finished turn, handed from the worker thread to the UI thread.
struct PendingTurn {
    text: String,
    seconds: i32,
    status: String,
    ok: bool,
    /// Model/API that produced the text (for the history record).
    model_name: String,
    /// True for password/no-save fields: never persisted or copied.
    sensitive: bool,
    /// History record id (0 when history was off / nothing persisted).
    history_id: u64,
}

/// One entry of the Listen model dropdown (downloaded locals + connected API).
#[derive(Clone)]
enum ModelOption {
    Local(usize),
    Api(String, String),
}

static MODEL_OPTIONS: Mutex<Vec<ModelOption>> = Mutex::new(Vec::new());
static MEM_TURN_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Persist a finished turn (history.jsonl + retained WAV) when enabled.
/// Called on the worker thread; sensitive turns never reach here.
fn persist_history_turn(turn: &mut PendingTurn) {
    if !HISTORY_ENABLED.load(Ordering::SeqCst) {
        return;
    }
    let Some(dir) = stt::work_dir() else { return };
    let id = store::now_ms();
    // Retain this turn's WAV next to the history file.
    let audio_name = {
        let src = stt::wav_path("quickstt-turn.wav");
        let audio_dir = dir.join("history_audio");
        let name = format!("turn-{id}.wav");
        if src.exists() && std::fs::create_dir_all(&audio_dir).is_ok()
            && std::fs::copy(&src, audio_dir.join(&name)).is_ok()
        {
            Some(name)
        } else {
            None
        }
    };
    let rec = store::HistoryRecord {
        id,
        text: turn.text.clone(),
        ts_ms: id,
        seconds: turn.seconds,
        model: turn.model_name.clone(),
        audio: audio_name,
    };
    if let Ok(mut guard) = HISTORY.lock() {
        if let Some(hist) = guard.as_mut() {
            let evicted = hist.add(rec);
            for name in evicted {
                let _ = std::fs::remove_file(dir.join("history_audio").join(name));
            }
            let _ = hist.save();
            turn.history_id = id;
        }
    }
}

fn history_turn_row(rec: &store::HistoryRecord) -> Turn {
    Turn {
        id: rec.id.to_string().into(),
        text: rec.text.clone().into(),
        when: store::when_label(rec.ts_ms, store::now_ms()).into(),
        seconds: rec.seconds,
        model: rec.model.clone().into(),
    }
}

/// Rebuild the Listen model dropdown: downloaded locals + API models whose
/// provider has a stored key (desktop model-menu rule). Nothing else is
/// offered, so a pick can never land on an unusable model.
fn refresh_model_options(ui: &AppWindow) {
    let mut options: Vec<ModelOption> = Vec::new();
    let mut names: Vec<slint::SharedString> = Vec::new();
    for (idx, spec) in stt::MODELS.iter().enumerate() {
        if api::local_selectable(stt::model_installed(idx)) {
            options.push(ModelOption::Local(idx));
            names.push(spec.name.into());
        }
    }
    let settings = settings_snapshot();
    for prov in api::PROVIDERS {
        let has_key = platform::api_has_key(prov.id);
        for model_id in prov.models {
            if api::api_selectable(prov.id, model_id, has_key) {
                options.push(ModelOption::Api(prov.id.to_string(), model_id.to_string()));
                names.push(format!("{} \u{b7} {}", prov.name, model_id).into());
            }
        }
    }
    if names.is_empty() {
        names.push("No model downloaded yet".into());
    }
    let selected = if settings.using_api() {
        options.iter().position(|o| matches!(o, ModelOption::Api(pr, m) if *pr == settings.api_provider && *m == settings.api_model))
    } else {
        let current = ui.get_selected_model().max(0) as usize;
        options.iter().position(|o| matches!(o, ModelOption::Local(i) if *i == current))
    };
    if let Ok(mut guard) = MODEL_OPTIONS.lock() {
        *guard = options;
    }
    ui.set_model_names(Rc::new(slint::VecModel::from(names)).into());
    ui.set_model_selected_option(selected.unwrap_or(0) as i32);
    ui.set_using_api(settings.using_api());
    if settings.using_api() {
        if let Some(prov) = api::provider(&settings.api_provider) {
            ui.set_active_api_label(
                format!("{} \u{b7} {}", prov.name, settings.api_model).into(),
            );
        }
    } else {
        ui.set_active_api_label("".into());
    }
}

fn refresh_api_ui(ui: &AppWindow) {
    let settings = settings_snapshot();
    let items: Vec<ApiProviderItem> = api::PROVIDERS
        .iter()
        .map(|prov| {
            let connected = platform::api_has_key(prov.id);
            let selected = if settings.api_provider == prov.id {
                prov.models.iter().position(|m| *m == settings.api_model).unwrap_or(0)
            } else {
                0
            };
            ApiProviderItem {
                provider_id: prov.id.into(),
                name: prov.name.into(),
                connected,
                models: Rc::new(slint::VecModel::from(prov.models.iter().map(|m| slint::SharedString::from(*m)).collect::<Vec<_>>())).into(),
                selected_model: selected as i32,
            }
        })
        .collect();
    ui.set_api_providers(Rc::new(slint::VecModel::from(items)).into());
    refresh_model_options(ui);
}

/// Global recording & transcription state so the floating squircle widget and
/// full Gboard-like Keyboard IME work even when `NativeActivity` is in the background.
static BG_RECORDING: AtomicBool = AtomicBool::new(false);
static BG_STOP: AtomicBool = AtomicBool::new(false);
static BG_BUSY: AtomicBool = AtomicBool::new(false);
static LIVE_MODE: AtomicBool = AtomicBool::new(true);
static AUTO_OFFLOAD: AtomicBool = AtomicBool::new(true);
static OFFLOAD_IDLE_SECS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(store::DEFAULT_OFFLOAD_IDLE_SECS);
static HISTORY_ENABLED: AtomicBool = AtomicBool::new(true);
static BOOTSTRAPPED: std::sync::Once = std::sync::Once::new();
static ANY_DOWNLOADING: AtomicBool = AtomicBool::new(false);
static LAST_KB_SYNC_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Initialize durable state & bundled offline model even if `QuickSttInputMethodService`
/// is launched directly by Android before the main Activity is ever opened.
pub fn ensure_service_bootstrap() {
    BOOTSTRAPPED.call_once(|| {
        stt::ensure_bundled_models();
        if let Some(dir) = stt::work_dir() {
            let settings = store::Settings::load(&dir);
            let hist = store::HistoryStore::load(&dir);
            AUTO_OFFLOAD.store(settings.auto_offload, Ordering::SeqCst);
            OFFLOAD_IDLE_SECS.store(settings.offload_idle_secs, Ordering::SeqCst);
            LIVE_MODE.store(settings.live_mode, Ordering::SeqCst);
            HISTORY_ENABLED.store(settings.history_enabled, Ordering::SeqCst);
            if let Ok(mut slot) = SETTINGS.lock() {
                *slot = Some(settings);
            }
            if let Ok(mut slot) = HISTORY.lock() {
                *slot = Some(hist);
            }
        }
    });
}

/// Build JSON catalog consumed by the in-keyboard `ModelSheetView`.
fn build_catalog_json() -> String {
    let settings = settings_snapshot();
    let active_idx = stt::selected();
    let active_spec = stt::model(active_idx);
    let loaded = stt::loaded_model_status();
    let model_loaded = loaded.is_some();
    let loaded_short = loaded
        .map(|(i, _, _, _)| stt::model(i).short_name)
        .unwrap_or("");
    let using_api = settings.using_api() && platform::api_has_key(&settings.api_provider);
    let active_name = if using_api {
        settings.api_model.clone()
    } else {
        active_spec.name.to_string()
    };
    let active_short = if using_api {
        api::provider(&settings.api_provider)
            .map(|p| p.name.to_string())
            .unwrap_or_else(|| "API".into())
    } else {
        active_spec.short_name.to_string()
    };
    let any_downloading = ANY_DOWNLOADING.load(Ordering::SeqCst);

    let mut models_json = String::from("[");
    for (idx, spec) in stt::MODELS.iter().enumerate() {
        if idx > 0 {
            models_json.push(',');
        }
        let installed = stt::model_installed(idx);
        let (downloading, progress, dl_info) = download_state(idx);
        let is_loaded = loaded.map(|(li, _, _, _)| li == idx).unwrap_or(false);
        let dl_error = download_error(idx);
        models_json.push_str(&format!(
            "{{\"index\":{idx},\"name\":\"{}\",\"short\":\"{}\",\"size\":\"{}\",\"badge\":\"{}\",\"installed\":{installed},\"bundled\":{},\"downloading\":{downloading},\"progress\":{progress:.3},\"download_info\":\"{}\",\"error\":\"{}\",\"loaded\":{is_loaded},\"supports_style\":{},\"supports_auto_lang\":{},\"ram_hint_mb\":{}}}",
            store::escape(spec.name),
            store::escape(spec.short_name),
            store::escape(spec.size),
            store::escape(spec.badge),
            spec.bundled,
            store::escape(&dl_info),
            store::escape(&dl_error),
            spec.supports_style,
            spec.supports_auto_lang,
            spec.ram_hint_mb,
        ));
    }
    models_json.push(']');

    let mut apis_json = String::from("[");
    let mut first = true;
    for prov in api::PROVIDERS {
        if platform::api_has_key(prov.id) {
            for m in prov.models {
                if !first {
                    apis_json.push(',');
                }
                first = false;
                apis_json.push_str(&format!(
                    "{{\"provider\":\"{}\",\"provider_name\":\"{}\",\"model\":\"{}\"}}",
                    store::escape(prov.id),
                    store::escape(prov.name),
                    store::escape(m),
                ));
            }
        }
    }
    apis_json.push(']');

    format!(
        "{{\"selected_model\":{active_idx},\"using_api\":{using_api},\"api_provider\":\"{}\",\"api_model\":\"{}\",\"active_name\":\"{}\",\"active_short\":\"{}\",\"active_supports_style\":{},\"model_loaded\":{model_loaded},\"loaded_short\":\"{}\",\"language\":\"{}\",\"transcript_style\":\"{}\",\"any_downloading\":{any_downloading},\"models\":{models_json},\"apis\":{apis_json}}}",
        store::escape(&settings.api_provider),
        store::escape(&settings.api_model),
        store::escape(&active_name),
        store::escape(&active_short),
        !using_api && active_spec.supports_style,
        store::escape(loaded_short),
        store::escape(&settings.language),
        store::escape(&settings.transcript_style),
    )
}

fn throttled_sync_keyboard_catalog(force: bool) {
    let now = store::now_ms();
    let last = LAST_KB_SYNC_MS.load(Ordering::Relaxed);
    if force || now.saturating_sub(last) >= 220 {
        LAST_KB_SYNC_MS.store(now, Ordering::Relaxed);
        platform::sync_keyboard_catalog();
    }
}

/// Shared background downloader used by BOTH the Slint Models tab AND the in-keyboard ModelSheet.
fn start_model_download(index: usize) {
    if ANY_DOWNLOADING.swap(true, Ordering::SeqCst) {
        set_download_error(index, "Another download is already running — wait for it or cancel it first.");
        throttled_sync_keyboard_catalog(true);
        if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
            on_ui(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_status_text("A model download is already in progress.".into());
                }
            });
        }
        return;
    }
    set_download_error(index, "");

    let spec = stt::model(index);
    if stt::model_installed(index) {
        ANY_DOWNLOADING.store(false, Ordering::SeqCst);
        let _ = stt::onload_model(index);
        throttled_sync_keyboard_catalog(true);
        return;
    }

    if let Some(dir) = stt::model_path(index).and_then(|p| p.parent().map(|x| x.to_path_buf())) {
        let free = platform::free_space_bytes(&dir);
        let needed = spec.size_bytes + 48 * 1024 * 1024;
        if free >= 0 && (free as u64) < needed {
            ANY_DOWNLOADING.store(false, Ordering::SeqCst);
            let msg = format!(
                "Not enough free space for {} ({} free, need {})",
                spec.name,
                stt::human_size(free as u64),
                stt::human_size(needed)
            );
            set_download_error(index, &msg);
            throttled_sync_keyboard_catalog(true);
            if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
                let msg_ui = msg.clone();
                on_ui(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_status_text(msg_ui.into());
                    }
                });
            }
            return;
        }
    }

    let start_info = format!("Connecting to HuggingFace · 0% of {}", spec.size);
    set_download_state(index, true, 0.0, start_info.clone());
    throttled_sync_keyboard_catalog(true);

    if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
        let info_ui = start_info.clone();
        on_ui(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_selected_model(index as i32);
                ui.set_model_downloading(true);
                ui.set_model_progress(0.0);
                ui.set_model_download_info(info_ui.into());
                ui.set_status_text(format!("Downloading {} ({})…", spec.name, spec.size).into());
                update_ui_model_lists(&ui);
            }
        });
    }

    std::thread::spawn(move || {
        let started_at = std::time::Instant::now();
        let mut last_update = std::time::Instant::now() - std::time::Duration::from_secs(1);
        let name = spec.name;
        let fallback_total = spec.size_bytes;
        let result = stt::download_model(index, move |done, total| {
            let eff_total = if total > 0 { total } else { fallback_total };
            let is_complete = eff_total > 0 && done >= eff_total;
            if !is_complete && last_update.elapsed() < std::time::Duration::from_millis(90) {
                return;
            }
            last_update = std::time::Instant::now();
            let frac = if eff_total > 0 {
                (done as f32 / eff_total as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let done_mb = done as f64 / 1_048_576.0;
            let total_mb = eff_total as f64 / 1_048_576.0;
            let elapsed_s = started_at.elapsed().as_secs_f64().max(0.1);
            let speed_mb = done_mb / elapsed_s;
            let eta_s = if speed_mb > 0.05 && total_mb > done_mb {
                ((total_mb - done_mb) / speed_mb).round() as u64
            } else {
                0
            };
            let pct = (frac * 100.0).round() as i32;
            let info = if eta_s > 0 {
                format!("{done_mb:.1} / {total_mb:.1} MB · {speed_mb:.1} MB/s · {pct}% · ~{eta_s}s left")
            } else {
                format!("{done_mb:.1} / {total_mb:.1} MB · {speed_mb:.1} MB/s · {pct}%")
            };
            set_download_state(index, true, frac, info.clone());
            throttled_sync_keyboard_catalog(is_complete);
            if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
                on_ui(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_model_progress(frac);
                        ui.set_model_downloading(true);
                        ui.set_model_download_info(info.clone().into());
                        ui.set_status_text(
                            format!("Downloading {name}… {pct}% ({done_mb:.1} MB)").into(),
                        );
                        update_ui_model_lists(&ui);
                    }
                });
            }
        });

        ANY_DOWNLOADING.store(false, Ordering::SeqCst);
        let ok = result.is_ok();
        set_download_state(index, false, if ok { 1.0 } else { 0.0 }, String::new());
        match &result {
            Ok(()) => set_download_error(index, ""),
            Err(e) if e == "cancelled" => set_download_error(index, ""),
            Err(e) => set_download_error(index, &format!("Download failed: {e}")),
        }

        let onload_outcome = if ok {
            stt::save_selected(index);
            update_settings(|st| {
                st.selected_model = index;
                st.api_provider.clear();
                st.api_model.clear();
            });
            Some(stt::onload_model(index))
        } else {
            None
        };
        throttled_sync_keyboard_catalog(true);

        let error = result.err();
        if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
            on_ui(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_model_downloading(false);
                    ui.set_model_download_info("".into());
                    match error {
                        None => {
                            ui.set_selected_model(index as i32);
                            ui.set_model_progress(1.0);
                            sync_model_ui(&ui);
                            let status_msg = match onload_outcome {
                                Some(Ok(msg)) => format!("{name} ready · {msg}"),
                                _ => format!("{name} installed and selected"),
                            };
                            ui.set_status_text(status_msg.into());
                        }
                        Some(e) => {
                            ui.set_model_progress(0.0);
                            sync_model_ui(&ui);
                            let msg = if e == "cancelled" {
                                format!("{name} download paused — tap Download to resume")
                            } else {
                                format!("Download failed: {e}")
                            };
                            ui.set_status_text(msg.into());
                        }
                    }
                }
            });
        }
    });
}

// ── JNI callbacks invoked directly by `QuickSttInputMethodService` ─────────

#[cfg(target_os = "android")]
fn jni_out_string<'a>(env: jni::JNIEnv<'a>, s: &str) -> jni::sys::jstring {
    env.new_string(s)
        .map(|j| j.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_ai_quickstt_app_QuickSttInputMethodService_nativeGetCatalogJson(
    env: jni::JNIEnv,
    _class: jni::objects::JClass,
) -> jni::sys::jstring {
    ensure_service_bootstrap();
    let json = build_catalog_json();
    jni_out_string(env, &json)
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_ai_quickstt_app_QuickSttInputMethodService_nativeGetSettingsJson(
    env: jni::JNIEnv,
    _class: jni::objects::JClass,
) -> jni::sys::jstring {
    ensure_service_bootstrap();
    let json = settings_snapshot().to_keyboard_json();
    jni_out_string(env, &json)
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_ai_quickstt_app_QuickSttInputMethodService_nativeSelectModel(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
    index: i32,
) {
    ensure_service_bootstrap();
    let idx = index.max(0) as usize;
    if idx >= stt::MODELS.len() || !stt::model_installed(idx) {
        return;
    }
    stt::save_selected(idx);
    update_settings(|st| {
        st.selected_model = idx;
        st.api_provider.clear();
        st.api_model.clear();
    });
    std::thread::spawn(move || {
        let name = stt::model(idx).name;
        platform::sync_keyboard_voice(&format!("Onloading {name}…"), false, true, 0.0, None, false);
        let res = stt::onload_model(idx);
        throttled_sync_keyboard_catalog(true);
        match res {
            Ok(_) => platform::sync_keyboard_voice("Ready", false, false, 0.0, Some(""), false),
            Err(e) => platform::sync_keyboard_voice("Load failed", false, false, 0.0, Some(&e), true),
        }
        if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
            on_ui(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_selected_model(idx as i32);
                    refresh_api_ui(&ui);
                    sync_model_ui(&ui);
                }
            });
        }
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_ai_quickstt_app_QuickSttInputMethodService_nativeSelectApiModel(
    mut env: jni::JNIEnv,
    _class: jni::objects::JClass,
    provider: jni::objects::JString,
    model_id: jni::objects::JString,
) {
    ensure_service_bootstrap();
    let prov: String = env.get_string(&provider).map(|s| s.into()).unwrap_or_default();
    let mid: String = env.get_string(&model_id).map(|s| s.into()).unwrap_or_default();
    if platform::api_has_key(&prov) && api::api_selectable(&prov, &mid, true) {
        update_settings(|st| {
            st.api_provider = prov;
            st.api_model = mid;
        });
        throttled_sync_keyboard_catalog(true);
        if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
            on_ui(move || {
                if let Some(ui) = weak.upgrade() {
                    refresh_api_ui(&ui);
                    sync_model_ui(&ui);
                }
            });
        }
    }
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_ai_quickstt_app_QuickSttInputMethodService_nativeSetLanguage(
    mut env: jni::JNIEnv,
    _class: jni::objects::JClass,
    code: jni::objects::JString,
) {
    ensure_service_bootstrap();
    let lang: String = env.get_string(&code).map(|s| s.into()).unwrap_or_default();
    if !lang.is_empty() {
        update_settings(|st| st.language = lang.clone());
        if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
            on_ui(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_language_index(api::language_index(&lang) as i32);
                }
            });
        }
    }
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_ai_quickstt_app_QuickSttInputMethodService_nativeSetStyle(
    mut env: jni::JNIEnv,
    _class: jni::objects::JClass,
    style: jni::objects::JString,
) {
    ensure_service_bootstrap();
    let st_val: String = env.get_string(&style).map(|s| s.into()).unwrap_or_default();
    if st_val == "clean" || st_val == "verbatim" {
        update_settings(|st| st.transcript_style = st_val.clone());
        if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
            on_ui(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_style_index(api::transcript_style_index(&st_val) as i32);
                }
            });
        }
    }
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_ai_quickstt_app_QuickSttInputMethodService_nativeDownloadModel(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
    index: i32,
) {
    ensure_service_bootstrap();
    let idx = index.max(0) as usize;
    if idx < stt::MODELS.len() {
        start_model_download(idx);
    }
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_ai_quickstt_app_QuickSttInputMethodService_nativeCancelDownload(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
) {
    platform::cancel_download();
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_ai_quickstt_app_QuickSttInputMethodService_nativeUnloadModel(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
) {
    std::thread::spawn(|| {
        let _ = stt::offload_model();
        throttled_sync_keyboard_catalog(true);
        if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
            on_ui(move || {
                if let Some(ui) = weak.upgrade() {
                    sync_model_ui(&ui);
                }
            });
        }
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_ai_quickstt_app_QuickSttInputMethodService_nativeSaveSetting(
    mut env: jni::JNIEnv,
    _class: jni::objects::JClass,
    key: jni::objects::JString,
    value: jni::objects::JString,
) {
    ensure_service_bootstrap();
    let k: String = env.get_string(&key).map(|s| s.into()).unwrap_or_default();
    let v: String = env.get_string(&value).map(|s| s.into()).unwrap_or_default();
    let as_bool = v == "1" || v.eq_ignore_ascii_case("true");
    update_settings(|st| match k.as_str() {
        "kb_theme" => st.kb_theme = v.clone(),
        "kb_height" if v == "compact" || v == "normal" || v == "tall" => st.kb_height = v.clone(),
        "kb_number_row" => st.kb_number_row = as_bool,
        "kb_haptics" => st.kb_haptics = as_bool,
        "kb_sound" => st.kb_sound = as_bool,
        "kb_auto_caps" => st.kb_auto_caps = as_bool,
        "kb_double_space_period" => st.kb_double_space_period = as_bool,
        "kb_glide_typing" => st.kb_glide_typing = as_bool,
        "kb_suggestions" => st.kb_suggestions = as_bool,
        "kb_one_handed" if v == "off" || v == "left" || v == "right" => st.kb_one_handed = v.clone(),
        _ => {}
    });
    if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
        on_ui(move || {
            if let Some(ui) = weak.upgrade() {
                sync_keyboard_settings_ui(&ui);
            }
        });
    }
}

/// Persisted settings + history, initialised in `build_ui` from filesDir.
static SETTINGS: Mutex<Option<store::Settings>> = Mutex::new(None);
static HISTORY: Mutex<Option<store::HistoryStore>> = Mutex::new(None);

fn settings_snapshot() -> store::Settings {
    SETTINGS
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_default()
}

/// Mutate + persist settings atomically (settings.json in filesDir).
fn update_settings<F: FnOnce(&mut store::Settings)>(f: F) {
    let snapshot = {
        let Ok(mut guard) = SETTINGS.lock() else { return };
        let settings = guard.get_or_insert_with(store::Settings::default);
        f(settings);
        settings.clone()
    };
    if let Some(dir) = stt::work_dir() {
        let _ = snapshot.save(&dir);
    }
    AUTO_OFFLOAD.store(snapshot.auto_offload, Ordering::SeqCst);
    OFFLOAD_IDLE_SECS.store(snapshot.offload_idle_secs, Ordering::SeqCst);
    LIVE_MODE.store(snapshot.live_mode, Ordering::SeqCst);
    HISTORY_ENABLED.store(snapshot.history_enabled, Ordering::SeqCst);
}

fn using_api() -> Option<(String, String)> {
    let s = settings_snapshot();
    if s.using_api() && platform::api_has_key(&s.api_provider) {
        Some((s.api_provider, s.api_model))
    } else {
        None
    }
}

fn offload_idle_secs() -> u64 {
    OFFLOAD_IDLE_SECS.load(Ordering::SeqCst)
}
static SERVICE_STARTED: AtomicBool = AtomicBool::new(false);
static SHARED_PENDING: Mutex<Vec<PendingTurn>> = Mutex::new(Vec::new());
static SHARED_LAST_TEXT: Mutex<String> = Mutex::new(String::new());

/// Recording state owned by the capture thread.
struct Session {
    recorder: audio::Recorder,
    samples: Vec<f32>,
    spoke: bool,
    last_voice: std::time::Instant,
    started: std::time::Instant,
}

impl Session {
    fn new() -> Self {
        Self {
            recorder: audio::Recorder::new(),
            samples: Vec::new(),
            spoke: false,
            last_voice: std::time::Instant::now(),
            started: std::time::Instant::now(),
        }
    }
}

/// Android entry point.
#[cfg(target_os = "android")]
#[no_mangle]
pub fn android_main(app: slint::android::AndroidApp) {
    platform::init(app.clone());
    if let Err(e) = slint::android::init_with_event_listener(app, |event| {
        platform::log(&format!("android event: {event:?}"));
    }) {
        eprintln!("QuickSTT: Slint Android backend failed to start: {e}");
        return;
    }
    run();
}

/// The UI handle used by JNI callbacks from the Java overlay bubble.
static BUBBLE_UI: Mutex<Option<slint::Weak<AppWindow>>> = Mutex::new(None);

/// Set when the user taps the ✕ button in the floating pill: stop and throw
/// the audio away instead of transcribing it.
static DISCARD_RECORDING: AtomicBool = AtomicBool::new(false);

/// Set when the user taps the ✕ button while the model is busy (onloading,
/// transcribing or offloading) — a pending result must not be published.
static DISCARD_TURN: AtomicBool = AtomicBool::new(false);

/// Called by the Java bubble when the user taps one of its interactive zones.
///
/// * 1 = start/stop recording
/// * 2 = type the last transcript into the focused app
/// * 3 = hide the bubble
/// * 4 = close the pill immediately; stop recording and discard the audio
///   (no text output, model offloads in the background)
#[no_mangle]
pub extern "C" fn Java_ai_quickstt_app_Bubble_nativeBubbleAction(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    action: i32,
) {
    bubble_action(action);
}

fn bubble_action(action: i32) {
    match action {
        1 => {
            trigger_record_toggle();
        }
        2 => {
            let text = SHARED_LAST_TEXT
                .lock()
                .ok()
                .map(|t| t.clone())
                .unwrap_or_default();
            if !text.trim().is_empty() {
                if platform::inject_text(&text).is_err() {
                    platform::copy_to_clipboard(&text);
                }
            }
        }
        3 => platform::hide_overlay(),
        4 => {
            // ✕ — close the pill immediately and drop any pending output.
            if BG_RECORDING.load(Ordering::SeqCst) {
                DISCARD_RECORDING.store(true, Ordering::SeqCst);
                DISCARD_TURN.store(true, Ordering::SeqCst);
                BG_STOP.store(true, Ordering::SeqCst);
            } else if BG_BUSY.load(Ordering::SeqCst) {
                DISCARD_TURN.store(true, Ordering::SeqCst);
            }
            let _ = platform::cancel_typing_turn();
            platform::hide_overlay();
            let _ = std::thread::spawn(|| {
                let _ = stt::offload_model();
            });
            if let Some(ui) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
                on_ui(move || {
                    if let Some(ui) = ui.upgrade() {
                        ui.set_recording(false);
                        ui.set_busy(false);
                        ui.set_overlay_enabled(platform::pill_on_focus());
                        ui.set_status_text("Pill closed".into());
                    }
                });
            }
        }
        _ => {}
    }
}

/// Start or stop dictation from either the floating squircle pill, the IME bar,
/// or the in-app Dictate button. Works even when `NativeActivity` is in the background.
fn trigger_record_toggle() {
    if BG_RECORDING.load(Ordering::SeqCst) {
        BG_STOP.store(true, Ordering::SeqCst);
        platform::update_overlay_level(0.0, false, true);
        platform::sync_keyboard_voice("Transcribing…", false, true, 0.0, None, false);
        if platform::pill_on_focus() {
            let _ = platform::show_overlay("Transcribing…", "");
        }
        if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
            on_ui(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_recording(false);
                    ui.set_busy(true);
                    ui.set_loading_label("Transcribing…".into());
                    ui.set_status_text("Transcribing…".into());
                }
            });
        }
        return;
    }

    if BG_BUSY.load(Ordering::SeqCst) {
        return;
    }

    if !platform::has_mic_permission() {
        platform::sync_keyboard_voice(
            "Microphone permission needed",
            false,
            false,
            0.0,
            Some("Allow the microphone in QuickSTT, then tap the mic again"),
            true,
        );
        platform::request_mic_permission();
        if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
            on_ui(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_status_text("Allow microphone permission to start dictating".into());
                    ui.set_tab(0);
                }
            });
        }
        return;
    }

    let api_mode = using_api();
    let mut model_index = stt::selected();
    if api_mode.is_none() && !stt::model_installed(model_index) {
        stt::ensure_bundled_models();
        if !stt::model_installed(model_index) {
            if stt::model_installed(0) {
                model_index = 0;
                stt::save_selected(0);
            } else {
                platform::sync_keyboard_voice(
                    "No speech model installed",
                    false,
                    false,
                    0.0,
                    Some("Tap the model chip in the toolbar to download one"),
                    true,
                );
                if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
                    on_ui(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.set_status_text("Download or select an installed model first".into());
                            ui.set_tab(2);
                        }
                    });
                }
                return;
            }
        }
    }

    platform::begin_typing_turn();

    let mut session = Session::new();
    if let Err(e) = session.recorder.start() {
        let err_msg = format!("Microphone error: {e}");
        platform::log(&err_msg);
        if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
            on_ui(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_status_text(err_msg.into());
                }
            });
        }
        return;
    }

    let live_mode = LIVE_MODE.load(Ordering::SeqCst) && api_mode.is_none();
    let needs_onload = api_mode.is_none() && stt::loaded_model_index() != Some(model_index);
    let onload_pending = Arc::new(AtomicBool::new(needs_onload));

    DISCARD_RECORDING.store(false, Ordering::SeqCst);
    DISCARD_TURN.store(false, Ordering::SeqCst);
    BG_STOP.store(false, Ordering::SeqCst);
    BG_RECORDING.store(true, Ordering::SeqCst);

    platform::set_overlay_expanded(true);
    platform::update_overlay_level(0.15, false, true);
    platform::sync_keyboard_voice(
        if needs_onload { "Onloading model…" } else { "Listening…" },
        true,
        needs_onload,
        0.05,
        Some(""),
        false,
    );
    if platform::pill_on_focus() {
        let _ = platform::show_overlay("Onloading…", "");
    }

    if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
        on_ui(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_selected_model(model_index as i32);
                ui.set_recording(true);
                ui.set_bubble_expanded(true);
                ui.set_busy(false);
                ui.set_model_loading(true);
                ui.set_loading_label("Onloading…".into());
                ui.set_live_text("Listening… speak now.".into());
                ui.set_status_text(
                    format!("Onloading {} & listening…", stt::model(model_index).name).into(),
                );
            }
        });
    }

    // Spawn automatic onload on background thread with visible round loading spinner
    {
        let onload_done = onload_pending.clone();
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            if needs_onload {
                let _ = stt::onload_model(model_index);
            }
            let elapsed = started.elapsed();
            if elapsed < std::time::Duration::from_millis(260) {
                std::thread::sleep(std::time::Duration::from_millis(260) - elapsed);
            }
            onload_done.store(false, Ordering::SeqCst);
            throttled_sync_keyboard_catalog(true);
            if BG_RECORDING.load(Ordering::SeqCst) {
                platform::sync_keyboard_voice("Listening…", true, false, 0.05, None, false);
                if platform::pill_on_focus() {
                    let _ = platform::show_overlay("Listening…", "");
                }
            }
            if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
                on_ui(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_model_loading(false);
                        ui.set_loading_label("".into());
                        sync_model_ui(&ui);
                        if ui.get_recording() {
                            ui.set_status_text(
                                format!("Listening ({})…", stt::model(model_index).name).into(),
                            );
                        }
                    }
                });
            }
        });
    }

    let onload_pending = onload_pending.clone();
    std::thread::spawn(move || {
        let mut session = session;
        let mut chunk = vec![0f32; 800];
        let mut last_health: u8 = conditioner::HEALTH_OK;
        let mut health_since = std::time::Instant::now();
        let mut last_live_decode = std::time::Instant::now();
        let live_in_flight = Arc::new(AtomicBool::new(false));
        let live_partial_seen = Arc::new(AtomicBool::new(false));

        loop {
            let n = session.recorder.read(&mut chunk);
            if n == 0 {
                std::thread::sleep(std::time::Duration::from_millis(15));
                if BG_STOP.load(Ordering::SeqCst) {
                    break;
                }
                continue;
            }
            session.samples.extend_from_slice(&chunk[..n]);
            let rms = session.recorder.rms;
            let peak = session.recorder.peak;
            if rms > 0.0055 {
                session.spoke = true;
                session.last_voice = std::time::Instant::now();
            }

            let visual_level = (rms * 4.2 + peak * 0.35).clamp(0.0, 1.0);
            if session.started.elapsed() >= std::time::Duration::from_millis(260) {
                let loading = onload_pending.load(Ordering::SeqCst);
                platform::update_overlay_level(visual_level, true, loading);
                platform::sync_keyboard_voice(
                    if loading { "Onloading model…" } else { "Listening…" },
                    true,
                    loading,
                    visual_level,
                    None,
                    false,
                );
            }

            // Live real-time partial transcription & typing into focused text box
            if live_mode
                && session.spoke
                && session.samples.len() >= 14_400
                && last_live_decode.elapsed() >= std::time::Duration::from_millis(1200)
                && !live_in_flight.swap(true, Ordering::SeqCst)
            {
                last_live_decode = std::time::Instant::now();
                let snap = session.samples.clone();
                let flag = live_in_flight.clone();
                let seen_flag = live_partial_seen.clone();
                let cur_lang = settings_snapshot().language;
                let cur_style = settings_snapshot().transcript_style;
                std::thread::spawn(move || {
                    let wav = stt::wav_path("quickstt-live.wav");
                    if audio::write_wav(&wav, &snap, audio::SAMPLE_RATE as u32).is_ok() {
                        if let Ok(partial) = stt::transcribe_with_opts(&wav, model_index, &cur_lang, &cur_style) {
                            let trimmed = partial.trim().to_string();
                            if !trimmed.is_empty() && !BG_STOP.load(Ordering::SeqCst) {
                                seen_flag.store(true, Ordering::SeqCst);
                                if platform::has_focused_text_box() {
                                    let _ = platform::type_live_partial(&trimmed);
                                }
                                platform::sync_keyboard_voice("Listening…", true, false, 0.25, Some(&trimmed), false);
                                if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
                                    on_ui(move || {
                                        if let Some(ui) = weak.upgrade() {
                                            if ui.get_recording() {
                                                ui.set_live_text(trimmed.into());
                                            }
                                        }
                                    });
                                }
                            }
                        }
                    }
                    flag.store(false, Ordering::SeqCst);
                });
            }

            let health = session.recorder.health();
            if health != last_health
                && health_since.elapsed() > std::time::Duration::from_secs(2)
            {
                last_health = health;
                health_since = std::time::Instant::now();
                let (msg, card_msg) = match health {
                    conditioner::HEALTH_SATURATED => (
                        "Mic input clipped — lower gain",
                        "Input clipped",
                    ),
                    conditioner::HEALTH_DEAD => (
                        "No audio arriving from microphone",
                        "No mic signal",
                    ),
                    _ => ("Listening…", ""),
                };
                if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
                    let card = card_msg.to_string();
                    on_ui(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.set_status_text(msg.into());
                            ui.set_mic_health(card.into());
                        }
                    });
                }
            }

            let quiet = session.last_voice.elapsed() > std::time::Duration::from_millis(1600);
            let too_long = session.started.elapsed() > std::time::Duration::from_secs(60);
            let secs_elapsed = session.started.elapsed().as_secs_f32();
            let has_partial = live_partial_seen.load(Ordering::SeqCst);
            if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
                on_ui(move || {
                    if let Some(ui) = weak.upgrade() {
                        if ui.get_recording() {
                            ui.set_audio_level(visual_level);
                            if !has_partial {
                                ui.set_live_text(format!("Listening ({secs_elapsed:.1}s)…").into());
                            }
                        }
                    }
                });
            }
            if (quiet && session.spoke) || too_long {
                break;
            }
            if BG_STOP.load(Ordering::SeqCst) {
                break;
            }
        }

        session.recorder.stop();
        BG_RECORDING.store(false, Ordering::SeqCst);

        if DISCARD_RECORDING.swap(false, Ordering::SeqCst) {
            DISCARD_TURN.store(false, Ordering::SeqCst);
            let _ = platform::cancel_typing_turn();
            platform::update_overlay_level(0.0, false, false);
            let _ = std::thread::spawn(|| {
                let _ = stt::offload_model();
            });
            if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
                on_ui(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_recording(false);
                        ui.set_busy(false);
                        ui.set_audio_level(0.0);
                        ui.set_loading_label("".into());
                        ui.set_live_text("Discarded.".into());
                        ui.set_has_text(false);
                        ui.set_mic_health("".into());
                        ui.set_status_text("Discarded — no text was output".into());
                    }
                });
            }
            return;
        }

        BG_BUSY.store(true, Ordering::SeqCst);
        platform::update_overlay_level(0.0, false, true);
        platform::sync_keyboard_voice("Transcribing…", false, true, 0.0, None, false);
        if platform::pill_on_focus() {
            let _ = platform::show_overlay("Transcribing…", "");
        }
        let samples = std::mem::take(&mut session.samples);
        let health = session.recorder.health();
        if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
            on_ui(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_recording(false);
                    ui.set_audio_level(0.0);
                    ui.set_busy(true);
                    ui.set_loading_label("Transcribing…".into());
                    ui.set_status_text("Transcribing…".into());
                }
            });
        }

        let mut turn = transcribe_samples(samples, health, model_index);
        BG_BUSY.store(false, Ordering::SeqCst);

        if DISCARD_TURN.swap(false, Ordering::SeqCst) {
            let _ = platform::cancel_typing_turn();
            platform::update_overlay_level(0.0, false, false);
            let _ = std::thread::spawn(|| {
                let _ = stt::offload_model();
            });
            if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
                on_ui(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_recording(false);
                        ui.set_busy(false);
                        ui.set_audio_level(0.0);
                        ui.set_loading_label("".into());
                        ui.set_has_text(false);
                        ui.set_live_text("Discarded.".into());
                        ui.set_status_text("Discarded — no text was output".into());
                        sync_model_ui(&ui);
                    }
                });
            }
            return;
        }

        // Deliver output immediately on the worker thread so cross-app typing works
        // even when `NativeActivity` is in the background!
        if turn.ok {
            // Password / no-save editor: commit through the IME only.
            // Never history, never clipboard, never last-text, never logs.
            turn.sensitive = platform::focused_field_sensitive();
            if turn.sensitive {
                let typed = platform::commit_final_text(&turn.text);
                turn.status = if typed {
                    "Typed into private field (not saved)".to_string()
                } else {
                    "Private field — could not type (keyboard not active)".to_string()
                };
            } else {
                if let Ok(mut slot) = SHARED_LAST_TEXT.lock() {
                    *slot = turn.text.clone();
                }
                let typed_in_box = if platform::has_focused_text_box() {
                    platform::commit_final_text(&turn.text)
                } else if !platform::has_window_focus() {
                    platform::inject_text(&turn.text).is_ok()
                } else {
                    false
                };
                platform::copy_to_clipboard(&turn.text);
                turn.status = if typed_in_box {
                    "Typed into text box — tap field and paste if nothing appeared".to_string()
                } else {
                    "Copied to clipboard — tap the field and paste".to_string()
                };
                persist_history_turn(&mut turn);
            }
        }

        if !turn.ok {
            // Only a live partial can still be in the text box (as composing
            // text) when the turn produced nothing — remove it so stale words
            // are never left behind.
            let _ = platform::cancel_typing_turn();
        }

        platform::update_overlay_level(0.0, false, false);
        platform::set_overlay_expanded(false);
        if turn.ok {
            platform::sync_keyboard_voice("Inserted ✓", false, false, 0.0, Some(&turn.text), false);
        } else {
            platform::sync_keyboard_voice("Tap mic to retry", false, false, 0.0, Some(&turn.status), true);
        }
        if platform::pill_on_focus() {
            let _ = platform::show_overlay("Ready", &turn.text);
        }

        if let Ok(mut list) = SHARED_PENDING.lock() {
            list.push(turn);
        }

        // Background idle auto-offload watchdog so RAM is freed after the
        // configured idle seconds even if the app window is in the background.
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(offload_idle_secs() + 1));
            if AUTO_OFFLOAD.load(Ordering::SeqCst)
                && !BG_RECORDING.load(Ordering::SeqCst)
                && !BG_BUSY.load(Ordering::SeqCst)
            {
                if let Some(offload_msg) = stt::check_idle_offload(offload_idle_secs()) {
                    if let Some(weak) = BUBBLE_UI.lock().ok().and_then(|g| g.clone()) {
                        on_ui(move || {
                            if let Some(ui) = weak.upgrade() {
                                sync_model_ui(&ui);
                                ui.set_status_text(offload_msg.into());
                            }
                        });
                    }
                }
            }
        });
    });
}

/// Called by the Java overlay helper when the Activity resumes.
#[no_mangle]
pub extern "C" fn Java_ai_quickstt_app_Overlay_nativeActivityResumed(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
) {
    let ui = BUBBLE_UI.lock().ok().and_then(|g| g.clone());
    let Some(ui) = ui else { return };
    let _ = slint::invoke_from_event_loop(move || {
        let Some(ui) = ui.upgrade() else { return };
        refresh_overlay_state(&ui);
    });
}

/// Per-model download state: `(downloading, progress, info_text)`.
static DOWNLOADS: Mutex<Vec<(bool, f32, String)>> = Mutex::new(Vec::new());

fn set_download_state(index: usize, downloading: bool, progress: f32, info: String) {
    let Ok(mut list) = DOWNLOADS.lock() else { return };
    if list.len() < stt::MODELS.len() {
        list.resize(stt::MODELS.len(), (false, 0.0, String::new()));
    }
    if let Some(slot) = list.get_mut(index) {
        *slot = (downloading, progress, info);
    }
}

fn download_state(index: usize) -> (bool, f32, String) {
    let Ok(list) = DOWNLOADS.lock() else {
        return (false, 0.0, String::new());
    };
    list.get(index)
        .cloned()
        .unwrap_or((false, 0.0, String::new()))
}

/// Last download error for a model, shown on its card in the keyboard's
/// Model sheet (free-space refusal, HTTP failure, ...). Empty = no error.
static DOWNLOAD_ERRORS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn set_download_error(index: usize, message: &str) {
    let Ok(mut list) = DOWNLOAD_ERRORS.lock() else { return };
    if list.len() < stt::MODELS.len() {
        list.resize(stt::MODELS.len(), String::new());
    }
    if let Some(slot) = list.get_mut(index) {
        *slot = message.to_string();
    }
}

fn download_error(index: usize) -> String {
    DOWNLOAD_ERRORS
        .lock()
        .ok()
        .and_then(|list| list.get(index).cloned())
        .unwrap_or_default()
}

/// Build the Slint model catalog with live installation, download, and RAM onload states.
fn model_catalog() -> Vec<ModelItem> {
    let loaded_info = stt::loaded_model_status();
    stt::MODELS
        .iter()
        .enumerate()
        .map(|(index, spec)| {
            let (downloading, progress, dl_info) = download_state(index);
            let installed = stt::model_installed(index);
            let is_loaded = loaded_info.map(|(li, _, _, _)| li == index).unwrap_or(false);
            let ram_status = if let Some((li, ram_bytes, load_ms, idle_s)) = loaded_info {
                if li == index {
                    format!(
                        "Onloaded in RAM · {} · {} ms (idle {}s)",
                        stt::human_size(ram_bytes),
                        load_ms,
                        idle_s
                    )
                } else if installed {
                    format!(
                        "Offloaded (on disk · {})",
                        stt::human_size(stt::model_disk_bytes(index))
                    )
                } else {
                    format!("Not downloaded · {}", spec.size)
                }
            } else if installed {
                if spec.bundled {
                    format!(
                        "Installed (inbuilt · {}) — ready to onload",
                        stt::human_size(stt::model_disk_bytes(index).max(spec.min_bytes))
                    )
                } else {
                    format!(
                        "Installed on disk ({}) — tap Onload for RAM",
                        stt::human_size(stt::model_disk_bytes(index))
                    )
                }
            } else if spec.bundled {
                "Bundled in APK — tap Restore Inbuilt".to_string()
            } else {
                format!("Not downloaded · requires {}", spec.size)
            };

            ModelItem {
                catalog_index: index as i32,
                name: spec.name.into(),
                detail: spec.detail.into(),
                size: spec.size.into(),
                installed,
                bundled: spec.bundled,
                downloading,
                progress,
                download_info: dl_info.into(),
                loaded: is_loaded,
                ram_status: ram_status.into(),
                engine: stt::engine_name(spec.engine).into(),
                badge: spec.badge.into(),
                supports_style: spec.supports_style,
                ram_hint: if spec.ram_hint_mb >= 1000 {
                    format!("~{:.1} GB RAM", spec.ram_hint_mb as f32 / 1000.0).into()
                } else {
                    format!("~{} MB RAM", spec.ram_hint_mb).into()
                },
            }
        })
        .collect()
}

fn update_ui_model_lists(ui: &AppWindow) {
    refresh_model_options(ui);
    let catalog = model_catalog();
    let installed_only: Vec<ModelItem> = catalog
        .iter()
        .filter(|m| m.installed)
        .cloned()
        .collect();
    ui.set_installed_models(Rc::new(slint::VecModel::from(installed_only)).into());
    ui.set_models(Rc::new(slint::VecModel::from(catalog)).into());
}

/// Sync the top-level UI properties with the current model selection and RAM state.
fn sync_model_ui(ui: &AppWindow) {
    let index = ui.get_selected_model().max(0) as usize;
    let installed = stt::model_installed(index);
    ui.set_model_installed(installed);

    if let Some((loaded_idx, ram_bytes, load_ms, _idle_s)) = stt::loaded_model_status() {
        let loaded_spec = stt::model(loaded_idx);
        ui.set_model_loaded(true);
        ui.set_model_ram_status(
            format!(
                "Onloaded in RAM: {} ({} · {} ms)",
                loaded_spec.name,
                stt::human_size(ram_bytes),
                load_ms
            )
            .into(),
        );
    } else {
        ui.set_model_loaded(false);
        let spec = stt::model(index);
        if installed {
            ui.set_model_ram_status(
                format!("Offloaded (RAM free) · {} ready on disk", spec.name).into(),
            );
        } else {
            ui.set_model_ram_status(
                format!("{} not downloaded yet ({})", spec.name, spec.size).into(),
            );
        }
    }
    update_ui_model_lists(ui);
}

fn on_ui<F: FnOnce() + Send + 'static>(f: F) {
    let _ = slint::invoke_from_event_loop(f);
}

fn note(ui: &slint::Weak<AppWindow>, log: &Arc<Mutex<Vec<String>>>, message: &str) {
    platform::log(message);
    let text = {
        let Ok(mut lines) = log.lock() else { return };
        lines.push(message.to_string());
        while lines.len() > 6 {
            lines.remove(0);
        }
        lines.join("\n")
    };
    if let Some(ui) = ui.upgrade() {
        ui.set_log_text(text.into());
    }
}

fn bubble(
    state: &str,
    transcript: &str,
    ui: &slint::Weak<AppWindow>,
    log: &Arc<Mutex<Vec<String>>>,
) {
    if let Err(e) = platform::show_overlay(state, transcript) {
        note(ui, log, &format!("The bubble could not be shown: {e}"));
    }
}

fn refresh_overlay_state(ui: &AppWindow) {
    ui.set_ime_enabled(platform::ime_enabled());
    ui.set_auto_type_ok(platform::ime_ready());
    ui.set_accessibility_ok(platform::accessibility_enabled());
    ui.set_companion_in_build(platform::has_accessibility_service());
    let granted = platform::can_draw_overlays();
    ui.set_overlay_ok(granted);
    let want_pill = platform::pill_on_focus();
    ui.set_overlay_enabled(want_pill);

    if granted && want_pill {
        if !SERVICE_STARTED.swap(true, Ordering::SeqCst) {
            let _ = platform::start_service();
        }
        platform::ensure_overlay_watcher();
        ui.set_background_ok(true);
    }
}

static LAST_TEST: Mutex<String> = Mutex::new(String::new());

fn set_last_test(report: &str) {
    if let Ok(mut slot) = LAST_TEST.lock() {
        *slot = report.to_string();
    }
}

fn last_test() -> String {
    LAST_TEST.lock().ok().map(|s| s.clone()).unwrap_or_default()
}

/// Test a model end to end: four seconds of speech through the engine.
fn run_model_test(index: usize, weak: slint::Weak<AppWindow>, log: Arc<Mutex<Vec<String>>>) {
    let spec = stt::model(index);
    let name = spec.name.to_string();
    let engine_name = stt::engine_name(spec.engine).to_string();
    std::thread::spawn(move || {
        let mut lines = vec![
            format!("{name} · {engine_name}"),
            format!("Engine: {}", stt::engine_info(spec.engine)),
            format!("Model: {}", stt::model_info(index)),
        ];
        if !stt::model_installed(index) {
            if spec.bundled {
                let _ = platform::extract_bundled_model(spec.file, spec.min_bytes);
            }
            if !stt::model_installed(index) {
                lines.push("Result: the model file is not downloaded yet".to_string());
                finish_test(lines.join("\n"), weak, log);
                return;
            }
        }

        // Onload model first and record onload time
        match stt::onload_model(index) {
            Ok(msg) => lines.push(format!("RAM State: {msg}")),
            Err(e) => lines.push(format!("RAM State: {e}")),
        }

        let mut recorder = audio::Recorder::new();
        if let Err(e) = recorder.start() {
            lines.push(format!("Result: the microphone could not be opened — {e}"));
            finish_test(lines.join("\n"), weak, log);
            return;
        }
        let mut samples: Vec<f32> = Vec::new();
        let mut chunk = vec![0f32; 1600];
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        while std::time::Instant::now() < deadline {
            let n = recorder.read(&mut chunk);
            if n > 0 {
                samples.extend_from_slice(&chunk[..n]);
                let lvl = recorder.rms.min(1.0);
                platform::update_overlay_level(lvl, true, false);
                let w = weak.clone();
                on_ui(move || {
                    if let Some(ui) = w.upgrade() {
                        ui.set_audio_level(lvl);
                    }
                });
            } else {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        recorder.stop();
        platform::update_overlay_level(0.0, false, true);
        let seconds = (samples.len() as f32 / audio::SAMPLE_RATE as f32).ceil() as i32;
        lines.push(format!("Recorded: {seconds} s (16 kHz mono PCM)"));

        let wav = stt::wav_path("quickstt-test.wav");
        let cur_settings = settings_snapshot();
        let result = audio::write_wav(&wav, &samples, audio::SAMPLE_RATE as u32)
            .map_err(|e| format!("failed to write WAV ({}): {e}", wav.display()))
            .and_then(|_| {
                stt::transcribe_timed(
                    &wav,
                    index,
                    &cur_settings.language,
                    &cur_settings.transcript_style,
                )
            });
        platform::update_overlay_level(0.0, false, false);
        match result {
            Ok((text, took)) => {
                let text = text.trim();
                if text.is_empty() {
                    lines.push(
                        "Result: engine ran cleanly (no speech detected in the 4s clip)".to_string(),
                    );
                } else {
                    lines.push(format!("Transcript: “{text}”"));
                }
                lines.push(format!("Inference Latency: {:.2} s", took));
            }
            Err(e) => lines.push(format!("Result: FAILED — {e}")),
        }
        finish_test(lines.join("\n"), weak, log);
    });
}

fn finish_test(report: String, weak: slint::Weak<AppWindow>, log: Arc<Mutex<Vec<String>>>) {
    set_last_test(&report);
    platform::log(&report);
    let ui_weak = weak.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = ui_weak.upgrade() {
            ui.set_test_result(report.clone().into());
            ui.set_test_running(false);
            ui.set_audio_level(0.0);
            sync_model_ui(&ui);
        }
    });
    note(
        &weak,
        &log,
        "Model benchmark finished — see Benchmark card.",
    );
}

fn diagnostics_report(index: usize) -> String {
    let mut lines = vec![
        format!(
            "QuickSTT {} · ai.quickstt.app (ARM64 NEON)",
            env!("CARGO_PKG_VERSION")
        ),
        format!(
            "Microphone: {}",
            if platform::has_mic_permission() {
                "granted"
            } else {
                "missing"
            }
        ),
        format!(
            "Overlay permission: {}",
            if platform::can_draw_overlays() {
                "granted"
            } else {
                "missing"
            }
        ),
        format!(
            "Background keep-alive: {}",
            if platform::ignoring_battery_optimizations() {
                "unrestricted"
            } else {
                "battery restricted"
            }
        ),
        format!(
            "Keyboard (IME): {}",
            if platform::ime_enabled() {
                if platform::ime_ready() { "enabled + selected" } else { "enabled (not selected)" }
            } else {
                "not enabled"
            }
        ),
        format!(
            "Keyboard Companion: {}",
            if platform::has_accessibility_service() {
                if platform::accessibility_enabled() { "enabled" } else { "installed, off" }
            } else {
                "not in this build (Core) — use QuickSTT Keyboard instead"
            }
        ),
        format!(
            "Notifications: {}",
            if platform::can_post_notifications() {
                "allowed"
            } else {
                "not allowed"
            }
        ),
    ];
    if let Some((li, ram, ms, idle)) = stt::loaded_model_status() {
        lines.push(format!(
            "RAM Onload: {} ({} · loaded in {} ms · idle {}s)",
            stt::model(li).name,
            stt::human_size(ram),
            ms,
            idle
        ));
    } else {
        lines.push("RAM Onload: no model currently resident in RAM".to_string());
    }
    for (id, name, _) in stt::ENGINES {
        lines.push(format!("Engine {name}: {}", stt::engine_info(id)));
    }
    for (idx, spec) in stt::MODELS.iter().enumerate() {
        let marker = if idx == index { "*" } else { " " };
        lines.push(format!(
            "[{marker}] {}: {}",
            spec.name,
            stt::model_info(idx)
        ));
    }
    let test = last_test();
    if test.is_empty() {
        lines.push("Last benchmark: not run yet".to_string());
    } else {
        lines.push(format!("Last benchmark:\n{test}"));
    }
    lines.join("\n")
}

fn sync_keyboard_settings_ui(ui: &AppWindow) {
    let s = settings_snapshot();
    ui.set_language_index(api::language_index(&s.language) as i32);
    ui.set_style_index(api::transcript_style_index(&s.transcript_style) as i32);
    ui.set_kb_theme_index(api::kb_theme_index(&s.kb_theme) as i32);
    ui.set_kb_height_index(api::kb_height_index(&s.kb_height) as i32);
    ui.set_kb_number_row(s.kb_number_row);
    ui.set_kb_haptics(s.kb_haptics);
    ui.set_kb_sound(s.kb_sound);
    ui.set_kb_auto_caps(s.kb_auto_caps);
    ui.set_kb_double_space(s.kb_double_space_period);
    ui.set_kb_glide(s.kb_glide_typing);
    ui.set_kb_suggestions(s.kb_suggestions);
}

/// Build the window and wire every callback.
pub fn build_ui() -> AppWindow {
    let ui = AppWindow::new().expect("could not create the QuickSTT window");

    // 1. Extract the inbuilt Cactus Whistle 16M (`whistle.cact`) model & load
    //    persisted settings/history once (shared with the IME service!).
    ensure_service_bootstrap();
    stt::ensure_bundled_models();

    #[cfg(not(target_os = "android"))]
    {
        ui.window()
            .set_size(slint::LogicalSize::new(412.0, 760.0));
        if let Ok(tab) = std::env::var("QS_TAB") {
            if let Ok(tab) = tab.parse::<i32>() {
                ui.set_tab(tab.clamp(0, 3));
            }
        }
    }

    let saved = {
        let g = SETTINGS.lock().ok();
        g.and_then(|s| s.clone())
    };
    if let Some(settings) = &saved {
        ui.set_auto_offload(settings.auto_offload);
        ui.set_live_mode(settings.live_mode);
        ui.set_history_enabled(settings.history_enabled);
        sync_keyboard_settings_ui(&ui);
    }
    ui.set_kb_theme_names(
        Rc::new(slint::VecModel::from(
            api::KB_THEMES.iter().map(|(_, n)| slint::SharedString::from(*n)).collect::<Vec<_>>(),
        ))
        .into(),
    );
    ui.set_kb_height_names(
        Rc::new(slint::VecModel::from(
            api::KB_HEIGHTS.iter().map(|(_, n)| slint::SharedString::from(*n)).collect::<Vec<_>>(),
        ))
        .into(),
    );
    ui.set_style_names(
        Rc::new(slint::VecModel::from(
            api::TRANSCRIPT_STYLES.iter().map(|(_, n)| slint::SharedString::from(*n)).collect::<Vec<_>>(),
        ))
        .into(),
    );
    if let Some((total_mb, avail_mb, low)) = platform::device_ram_info() {
        ui.set_device_ram_label(
            format!(
                "Device RAM: {:.1} GB free / {:.1} GB total{}",
                avail_mb as f32 / 1024.0,
                total_mb as f32 / 1024.0,
                if low { " (low memory)" } else { "" }
            )
            .into(),
        );
    } else {
        ui.set_device_ram_label("On-device ARM64 NEON · Cohere 2.0 ready".into());
    }
    ui.set_language_names(
        Rc::new(slint::VecModel::from(
            api::LANGUAGES.iter().map(|(_, n)| slint::SharedString::from(*n)).collect::<Vec<_>>(),
        ))
        .into(),
    );
    ui.set_offload_options(
        Rc::new(slint::VecModel::from(
            api::OFFLOAD_CHOICES
                .iter()
                .map(|secs| slint::SharedString::from(format!("Free RAM after {secs}s idle")))
                .collect::<Vec<_>>(),
        ))
        .into(),
    );
    ui.set_offload_index(
        saved.as_ref().map(|st| api::offload_index(st.offload_idle_secs)).unwrap_or(1) as i32,
    );
    refresh_api_ui(&ui);

    let initial_turns: Vec<Turn> = HISTORY
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|h| h.records.iter().map(history_turn_row).collect()))
        .unwrap_or_default();
    let turns = Rc::new(slint::VecModel::from(initial_turns));
    ui.set_turns(turns.clone().into());

    let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    if let Ok(mut slot) = BUBBLE_UI.lock() {
        *slot = Some(ui.as_weak());
    }

    let perm_wait: Arc<Mutex<Option<std::time::Instant>>> = Arc::new(Mutex::new(None));

    // ── Permissions & Model Download / Uninstall / Onload / Offload ────────
    {
        let weak = ui.as_weak();
        let log = log.clone();
        let perm_wait = perm_wait.clone();
        ui.on_grant_mic(move || {
            note(&weak, &log, "Requesting microphone permission…");
            if let Ok(mut wait) = perm_wait.lock() {
                *wait = Some(std::time::Instant::now());
            }
            platform::request_mic_permission();
            if let Some(ui) = weak.upgrade() {
                ui.set_status_text("Waiting for microphone permission dialog…".into());
            }
        });
    }
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_download_model(move || {
            let Some(ui) = weak.upgrade() else { return };
            let index = ui.get_selected_model().max(0) as usize;
            let spec = stt::model(index);
            if stt::model_installed(index) {
                sync_model_ui(&ui);
                note(&weak, &log, "Model is already installed — onloading to RAM.");
                ui.invoke_onload_model(index as i32);
                return;
            }
            note(&weak, &log, &format!("Downloading {} ({})…", spec.name, spec.size));
            start_model_download(index);
        });
    }
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_cancel_download(move || {
            platform::cancel_download();
            note(&weak, &log, "Pausing model download (resumable)…");
            if let Some(ui) = weak.upgrade() {
                ui.set_status_text("Pausing download — tap Download anytime to resume".into());
            }
        });
    }
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_open_playground(move || {
            match platform::open_playground() {
                Ok(()) => note(&weak, &log, "Opened keyboard test playground."),
                Err(e) => {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_status_text(e.clone().into());
                    }
                    note(&weak, &log, &e);
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pick_kb_theme(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let (id, name) = api::KB_THEMES.get(idx.max(0) as usize).copied().unwrap_or(api::KB_THEMES[0]);
            ui.set_kb_theme_index(idx.max(0));
            update_settings(|st| st.kb_theme = id.to_string());
            platform::sync_keyboard_settings();
            ui.set_status_text(format!("Keyboard theme: {name}").into());
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pick_kb_height(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let (id, name) = api::KB_HEIGHTS.get(idx.max(0) as usize).copied().unwrap_or(api::KB_HEIGHTS[1]);
            ui.set_kb_height_index(idx.max(0));
            update_settings(|st| st.kb_height = id.to_string());
            platform::sync_keyboard_settings();
            ui.set_status_text(format!("Keyboard height: {name}").into());
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pick_style(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let (id, name) = api::TRANSCRIPT_STYLES.get(idx.max(0) as usize).copied().unwrap_or(api::TRANSCRIPT_STYLES[0]);
            ui.set_style_index(idx.max(0));
            update_settings(|st| st.transcript_style = id.to_string());
            platform::sync_keyboard_settings();
            throttled_sync_keyboard_catalog(true);
            ui.set_status_text(format!("Cohere 2.0 style: {name}").into());
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_toggle_kb_number_row(move || {
            let Some(ui) = weak.upgrade() else { return };
            let next = !ui.get_kb_number_row();
            ui.set_kb_number_row(next);
            update_settings(|st| st.kb_number_row = next);
            platform::sync_keyboard_settings();
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_toggle_kb_haptics(move || {
            let Some(ui) = weak.upgrade() else { return };
            let next = !ui.get_kb_haptics();
            ui.set_kb_haptics(next);
            update_settings(|st| st.kb_haptics = next);
            platform::sync_keyboard_settings();
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_toggle_kb_sound(move || {
            let Some(ui) = weak.upgrade() else { return };
            let next = !ui.get_kb_sound();
            ui.set_kb_sound(next);
            update_settings(|st| st.kb_sound = next);
            platform::sync_keyboard_settings();
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_toggle_kb_auto_caps(move || {
            let Some(ui) = weak.upgrade() else { return };
            let next = !ui.get_kb_auto_caps();
            ui.set_kb_auto_caps(next);
            update_settings(|st| st.kb_auto_caps = next);
            platform::sync_keyboard_settings();
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_toggle_kb_double_space(move || {
            let Some(ui) = weak.upgrade() else { return };
            let next = !ui.get_kb_double_space();
            ui.set_kb_double_space(next);
            update_settings(|st| st.kb_double_space_period = next);
            platform::sync_keyboard_settings();
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_toggle_kb_glide(move || {
            let Some(ui) = weak.upgrade() else { return };
            let next = !ui.get_kb_glide();
            ui.set_kb_glide(next);
            update_settings(|st| st.kb_glide_typing = next);
            platform::sync_keyboard_settings();
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_toggle_kb_suggestions(move || {
            let Some(ui) = weak.upgrade() else { return };
            let next = !ui.get_kb_suggestions();
            ui.set_kb_suggestions(next);
            update_settings(|st| st.kb_suggestions = next);
            platform::sync_keyboard_settings();
        });
    }
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_uninstall_model(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let index = idx.max(0) as usize;
            let spec = stt::model(index);
            match stt::uninstall_model(index) {
                Ok(()) => {
                    note(&weak, &log, &format!("{} removed from disk.", spec.name));
                    ui.set_status_text(format!("{} deleted from storage", spec.name).into());
                    if ui.get_selected_model().max(0) as usize == index {
                        // Fall back to the inbuilt Cactus Whistle model (index 0)
                        ui.set_selected_model(0);
                        stt::save_selected(0);
                        let _ = stt::onload_model(0);
                    }
                    sync_model_ui(&ui);
                }
                Err(e) => {
                    note(
                        &weak,
                        &log,
                        &format!("Could not delete {}: {e}", spec.name),
                    );
                    ui.set_status_text(format!("Could not delete: {e}").into());
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_onload_model(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let index = idx.max(0) as usize;
            let spec = stt::model(index);
            ui.set_selected_model(index as i32);
            stt::save_selected(index);
            ui.set_model_loading(true);
            ui.set_loading_label("Onloading…".into());
            ui.set_status_text(format!("Onloading {}…", spec.name).into());
            ui.set_model_ram_status(format!("Onloading {} into RAM…", spec.name).into());
            platform::update_overlay_level(0.0, false, true);
            if ui.get_overlay_enabled() {
                bubble("Onloading…", "", &weak, &log);
            }
            note(&weak, &log, &format!("Onloading {} into RAM…", spec.name));

            let weak = weak.clone();
            let log = log.clone();
            std::thread::spawn(move || {
                let started = std::time::Instant::now();
                let res = stt::onload_model(index);
                let elapsed = started.elapsed();
                if elapsed < std::time::Duration::from_millis(150) {
                    std::thread::sleep(std::time::Duration::from_millis(150) - elapsed);
                }
                platform::update_overlay_level(0.0, false, false);
                on_ui(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_model_loading(false);
                        ui.set_loading_label("".into());
                        sync_model_ui(&ui);
                        if ui.get_overlay_enabled() {
                            bubble("Ready", "", &weak, &log);
                        }
                        match res {
                            Ok(msg) => {
                                ui.set_status_text(msg.clone().into());
                                note(&weak, &log, &msg);
                            }
                            Err(e) => {
                                ui.set_status_text(format!("Onload failed: {e}").into());
                                note(&weak, &log, &format!("Onload failed: {e}"));
                            }
                        }
                    }
                });
            });
        });
    }
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_offload_model(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_model_loading(true);
            ui.set_loading_label("Offloading…".into());
            ui.set_status_text("Offloading model from RAM…".into());
            platform::update_overlay_level(0.0, false, true);
            if ui.get_overlay_enabled() {
                bubble("Offloading…", "", &weak, &log);
            }
            let weak = weak.clone();
            let log = log.clone();
            std::thread::spawn(move || {
                let started = std::time::Instant::now();
                let res = stt::offload_model();
                let elapsed = started.elapsed();
                if elapsed < std::time::Duration::from_millis(150) {
                    std::thread::sleep(std::time::Duration::from_millis(150) - elapsed);
                }
                platform::update_overlay_level(0.0, false, false);
                on_ui(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_model_loading(false);
                        ui.set_loading_label("".into());
                        sync_model_ui(&ui);
                        if ui.get_overlay_enabled() {
                            bubble("Ready", "", &weak, &log);
                        }
                        match res {
                            Ok(msg) => {
                                ui.set_status_text(msg.clone().into());
                                note(&weak, &log, &msg);
                            }
                            Err(e) => {
                                ui.set_status_text(format!("Offload failed: {e}").into());
                                note(&weak, &log, &format!("Offload failed: {e}"));
                            }
                        }
                    }
                });
            });
        });
    }
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_toggle_auto_offload(move || {
            let Some(ui) = weak.upgrade() else { return };
            let next = !ui.get_auto_offload();
            ui.set_auto_offload(next);
            update_settings(|st| st.auto_offload = next);
            let msg = if next {
                "Auto onload/offload enabled"
            } else {
                "Model stays pinned in RAM after stop"
            };
            ui.set_status_text(msg.into());
            note(&weak, &log, msg);
        });
    }
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_toggle_live_mode(move || {
            let Some(ui) = weak.upgrade() else { return };
            let next = !ui.get_live_mode();
            ui.set_live_mode(next);
            update_settings(|st| st.live_mode = next);
            let msg = if next {
                "Live mode on — types into focused text box as you speak"
            } else {
                "On-stop mode — types or copies once when stopped"
            };
            ui.set_status_text(msg.into());
            note(&weak, &log, msg);
        });
    }
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_open_auto_type_settings(move || {
            let Some(ui) = weak.upgrade() else { return };
            let ime_en = platform::ime_enabled();
            match platform::open_ime_settings() {
                Ok(()) => {
                    ui.set_ime_enabled(ime_en);
                    ui.set_auto_type_ok(platform::ime_ready());
                    if ime_en {
                        ui.set_status_text(
                            "Select “QuickSTT Keyboard” in the keyboard picker".into(),
                        );
                        note(
                            &weak,
                            &log,
                            "Opened keyboard picker for QuickSTT Keyboard.",
                        );
                    } else {
                        ui.set_status_text(
                            "Enable “QuickSTT Keyboard” in On-screen keyboards".into(),
                        );
                        note(
                            &weak,
                            &log,
                            "Opened keyboard settings for QuickSTT Keyboard.",
                        );
                    }
                }
                Err(e) => {
                    ui.set_status_text(format!("Could not open keyboard settings: {e}").into());
                    note(&weak, &log, &format!("Keyboard settings error: {e}"));
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_open_accessibility_settings(move || {
            let Some(ui) = weak.upgrade() else { return };
            let already = platform::accessibility_enabled();
            ui.set_accessibility_ok(already);
            if already {
                ui.set_status_text("Keyboard Companion is on — the pill follows any keyboard".into());
                note(&weak, &log, "Keyboard Companion already enabled.");
                return;
            }
            match platform::open_accessibility_settings() {
                Ok(()) => {
                    ui.set_status_text(
                        "Enable “QuickSTT Keyboard Companion” (sideload: App info → ⋮ → Allow restricted settings first if greyed out)".into(),
                    );
                    note(&weak, &log, "Opened Accessibility settings for Keyboard Companion.");
                }
                Err(e) => {
                    ui.set_status_text(format!("Could not open Accessibility settings: {e}").into());
                    note(&weak, &log, &format!("Accessibility settings error: {e}"));
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_test_keyboard(move || {
            let Some(ui) = weak.upgrade() else { return };
            platform::focus_in_app_text_box();
            let line = "QuickSTT ✓ — typing works.";
            if platform::commit_final_text(line) {
                ui.set_status_text("Typed into the focused text box".into());
                note(&weak, &log, "Test line typed into the focused text box.");
            } else {
                platform::copy_to_clipboard(line);
                ui.set_status_text("Test line copied to clipboard & widget shown".into());
                note(&weak, &log, "Test line copied to clipboard & widget shown.");
            }
        });
    }
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_focus_transcript_box(move || {
            platform::focus_in_app_text_box();
            if platform::can_draw_overlays() && platform::pill_on_focus() {
                let _ = platform::show_overlay("Ready", "");
            } else if !platform::can_draw_overlays() {
                if let Some(ui) = weak.upgrade() {
                    ui.set_status_text("Allow “Display over other apps” for floating squircle".into());
                }
                note(&weak, &log, "Overlay permission required for floating squircle.");
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_onboarding_finish(move || {
            let Some(ui) = weak.upgrade() else { return };
            platform::save_onboarding_done();
            update_settings(|st| {
                st.onboarding_done = true;
                st.pill_on_focus = true;
            });
            platform::save_pill_on_focus(true);
            ui.set_overlay_enabled(true);
            if platform::can_draw_overlays() {
                let _ = platform::start_service();
                platform::ensure_overlay_watcher();
            }
            ui.set_show_onboarding(false);
            ui.set_status_text("All set — dictate anywhere".into());
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_restart_onboarding(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_onboarding_page(0);
            ui.set_show_onboarding(true);
        });
    }

    // ── Floating Bubble & Overlay Settings ─────────────────────────────────
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_open_overlay_settings(move || {
            note(&weak, &log, "Opening system overlay permission settings…");
            let Some(ui) = weak.upgrade() else { return };
            platform::save_pill_on_focus(true);
            ui.set_overlay_enabled(true);
            match platform::open_overlay_settings() {
                Ok(()) => {
                    ui.set_status_text(
                        "Allow “Display over other apps”, then return — the squircle widget activates automatically"
                            .into(),
                    );
                }
                Err(e) => {
                    note(&weak, &log, &format!("Settings could not be opened: {e}"));
                    ui.set_status_text(format!("Settings could not be opened: {e}").into());
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_toggle_bubble_expand(move || {
            let Some(ui) = weak.upgrade() else { return };
            let next = !ui.get_bubble_expanded();
            ui.set_bubble_expanded(next);
            platform::set_overlay_expanded(next);
            let msg = if next {
                "Expanded bubble into circular waveform pill"
            } else {
                "Collapsed bubble into rounded-corner icon"
            };
            ui.set_status_text(msg.into());
            note(&weak, &log, msg);
        });
    }
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_toggle_overlay(move || {
            let Some(ui) = weak.upgrade() else { return };
            let wanted = !ui.get_overlay_enabled();
            platform::save_pill_on_focus(wanted);
            ui.set_overlay_enabled(wanted);
            if !wanted {
                platform::hide_overlay();
                platform::stop_service();
                SERVICE_STARTED.store(false, Ordering::SeqCst);
                note(&weak, &log, "Pill won't pop up over text boxes.");
                ui.set_status_text("Pill won't pop up over text boxes".into());
                return;
            }
            if !platform::can_draw_overlays() {
                ui.set_status_text("Allow “Display over other apps”, then come back".into());
                if let Err(e) = platform::open_overlay_settings() {
                    ui.set_status_text(format!("Could not open settings: {e}").into());
                }
                return;
            }
            if let Err(e) = platform::start_service() {
                note(
                    &weak,
                    &log,
                    &format!("Background service: {e}"),
                );
            }
            platform::ensure_overlay_watcher();
            let _ = platform::show_overlay("Ready", "");
            ui.set_background_ok(true);
            ui.set_status_text("Squircle widget active on text fields".into());
            note(
                &weak,
                &log,
                "Squircle widget will pop up whenever a text field is focused.",
            );
        });
    }

    // ── History / settings / API callbacks ────────────────────────────────
    {
        let weak = ui.as_weak();
        let turns_del = turns.clone();
        ui.on_delete_turn(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let id_text = id.to_string();
            // Remove the row from the screen model.
            for i in 0..turns_del.row_count() {
                if let Some(row) = turns_del.row_data(i) {
                    if row.id.to_string() == id_text {
                        turns_del.remove(i);
                        break;
                    }
                }
            }
            // Remove the persisted record + its retained audio.
            if let Ok(parsed) = id_text.parse::<u64>() {
                if let Ok(mut guard) = HISTORY.lock() {
                    if let Some(hist) = guard.as_mut() {
                        if let Some(audio) = hist.delete(parsed) {
                            if let Some(dir) = stt::work_dir() {
                                let _ = std::fs::remove_file(dir.join("history_audio").join(audio));
                            }
                        }
                        let _ = hist.save();
                    }
                }
            }
            ui.set_status_text("Deleted one history entry".into());
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_toggle_history(move || {
            let Some(ui) = weak.upgrade() else { return };
            let next = !ui.get_history_enabled();
            ui.set_history_enabled(next);
            update_settings(|st| st.history_enabled = next);
            ui.set_status_text(
                if next { "History on — turns are saved on this device" } else { "History off — turns are not saved" }.into(),
            );
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pick_offload(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let secs = api::OFFLOAD_CHOICES
                .get(idx.max(0) as usize)
                .copied()
                .unwrap_or(store::DEFAULT_OFFLOAD_IDLE_SECS);
            ui.set_offload_index(idx.max(0));
            update_settings(|st| st.offload_idle_secs = secs);
            ui.set_status_text(format!("Model RAM freed after {secs}s idle").into());
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pick_language(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let (code, name) = api::LANGUAGES
                .get(idx.max(0) as usize)
                .copied()
                .unwrap_or(api::LANGUAGES[1]);
            ui.set_language_index(idx.max(0));
            update_settings(|st| st.language = code.to_string());
            platform::sync_keyboard_settings();
            throttled_sync_keyboard_catalog(true);
            ui.set_status_text(format!("Language: {name}").into());
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_save_api_key(move |provider| {
            let Some(ui) = weak.upgrade() else { return };
            let provider = provider.to_string();
            let key = ui.get_api_key_input().to_string();
            if key.trim().is_empty() {
                ui.set_status_text("Paste an API key first".into());
                return;
            }
            if platform::api_set_key(&provider, &key) {
                ui.set_api_key_input("".into());
                // Selecting a provider auto-selects its first model.
                if let Some(prov) = api::provider(&provider) {
                    let first = prov.models.first().copied().unwrap_or("");
                    update_settings(|st| {
                        st.api_provider = provider.clone();
                        st.api_model = first.to_string();
                    });
                }
                refresh_api_ui(&ui);
                ui.set_status_text(format!("{} connected — API model active", provider).into());
            } else {
                ui.set_status_text("Key could not be stored securely on this device".into());
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_clear_api_key(move |provider| {
            let Some(ui) = weak.upgrade() else { return };
            let provider = provider.to_string();
            platform::api_clear_key(&provider);
            if settings_snapshot().api_provider == provider {
                update_settings(|st| {
                    st.api_provider.clear();
                    st.api_model.clear();
                });
            }
            refresh_api_ui(&ui);
            ui.set_status_text(format!("{provider} disconnected — key deleted").into());
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pick_api_model(move |provider, idx| {
            let Some(ui) = weak.upgrade() else { return };
            let provider = provider.to_string();
            if !platform::api_has_key(&provider) {
                ui.set_status_text(api::unselectable_reason(true, false, false).into());
                return;
            }
            let Some(prov) = api::provider(&provider) else { return };
            let Some(model_id) = prov.models.get(idx.max(0) as usize) else { return };
            update_settings(|st| {
                st.api_provider = provider.clone();
                st.api_model = model_id.to_string();
            });
            refresh_api_ui(&ui);
            ui.set_status_text(format!("Using {} \u{b7} {}", prov.name, model_id).into());
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_use_local_models(move || {
            let Some(ui) = weak.upgrade() else { return };
            update_settings(|st| {
                st.api_provider.clear();
                st.api_model.clear();
            });
            refresh_api_ui(&ui);
            ui.set_status_text("On-device model active".into());
        });
    }
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_pick_model_option(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let option = MODEL_OPTIONS
                .lock()
                .ok()
                .and_then(|opts| opts.get(idx.max(0) as usize).cloned());
            match option {
                Some(ModelOption::Local(local)) => {
                    ui.invoke_pick_model(local as i32);
                }
                Some(ModelOption::Api(provider, model_id)) => {
                    if !platform::api_has_key(&provider) {
                        ui.set_status_text(api::unselectable_reason(true, false, false).into());
                        return;
                    }
                    update_settings(|st| {
                        st.api_provider = provider.clone();
                        st.api_model = model_id.clone();
                    });
                    refresh_api_ui(&ui);
                    ui.set_status_text(format!("Using {provider} \u{b7} {model_id}").into());
                    note(&weak, &log, "API model selected from Listen picker.");
                }
                None => {
                    ui.set_status_text("Download a model in Models first".into());
                    ui.set_tab(2);
                }
            }
        });
    }

    // ── Record Toggle (16 kHz AAudio + Live Waveform + Auto-VAD) ───────────
    {
        let perm_wait = perm_wait.clone();
        ui.on_toggle_record(move || {
            if !platform::has_mic_permission() {
                if let Ok(mut wait) = perm_wait.lock() {
                    *wait = Some(std::time::Instant::now());
                }
            }
            trigger_record_toggle();
        });
    }

    // Bottom navigation.
    {
        let weak = ui.as_weak();
        ui.on_nav(move |tab| {
            if let Some(ui) = weak.upgrade() {
                ui.set_tab(tab.clamp(0, 3));
                sync_model_ui(&ui);
            }
        });
    }

    // Touch probe.
    {
        let weak = ui.as_weak();
        ui.on_report_tap(move |x, y| {
            let (w, h, scale) = match weak.upgrade() {
                Some(ui) => {
                    let size = ui.window().size();
                    (size.width, size.height, ui.window().scale_factor())
                }
                None => (0, 0, 0.0),
            };
            let text = format!(
                "Tap at {x:.0}, {y:.0} px · window {w:.0}x{h:.0} · scale {scale:.2}"
            );
            platform::log(&format!("touch probe: {text}"));
            if let Some(ui) = weak.upgrade() {
                ui.set_touch_probe(text.into());
            }
        });
    }

    // Microphone self-test.
    {
        let weak = ui.as_weak();
        let log = log.clone();
        let perm_wait = perm_wait.clone();
        ui.on_test_mic(move || {
            let Some(ui) = weak.upgrade() else { return };
            if !platform::has_mic_permission() {
                note(&weak, &log, "Microphone permission missing.");
                platform::request_mic_permission();
                if let Ok(mut wait) = perm_wait.lock() {
                    *wait = Some(std::time::Instant::now());
                }
                ui.set_status_text("Microphone permission needed".into());
                return;
            }
            ui.set_status_text("Testing microphone (1.2s)…".into());
            note(&weak, &log, "Testing microphone…");
            let weak = weak.clone();
            let log = log.clone();
            std::thread::spawn(move || {
                let mut rec = audio::Recorder::new();
                let result = match rec.start() {
                    Ok(()) => {
                        let mut buf = vec![0f32; 1600];
                        let mut peak = 0.0f32;
                        let mut sum = 0f32;
                        let mut count = 0usize;
                        let deadline = std::time::Instant::now()
                            + std::time::Duration::from_millis(1200);
                        while std::time::Instant::now() < deadline {
                            let n = rec.read(&mut buf);
                            if n > 0 {
                                for v in &buf[..n] {
                                    let a = v.abs();
                                    if a > peak {
                                        peak = a;
                                    }
                                    sum += v * v;
                                }
                                count += n;
                            } else {
                                std::thread::sleep(std::time::Duration::from_millis(20));
                            }
                        }
                        let rms = if count > 0 {
                            (sum / count as f32).sqrt()
                        } else {
                            0.0
                        };
                        rec.stop();
                        Some((peak, rms, rec.health()))
                    }
                    Err(e) => {
                        rec.stop();
                        platform::log(&format!("microphone could not be opened: {e}"));
                        None
                    }
                };
                on_ui(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    match result {
                        None => {
                            ui.set_status_text("Could not open the microphone".into());
                            ui.set_mic_health("Could not open the microphone".into());
                        }
                        Some((peak, rms, health)) => {
                            let (status, card) = match health {
                                conditioner::HEALTH_SATURATED => (
                                    "Microphone input is clipped — lower input gain".to_string(),
                                    "Input clipped — lower mic gain".to_string(),
                                ),
                                conditioner::HEALTH_DEAD => (
                                    "No audio arriving from microphone".to_string(),
                                    "No signal from microphone".to_string(),
                                ),
                                _ => (
                                    format!(
                                        "Microphone OK — RMS {:.0}%, peak {:.0}%",
                                        rms * 100.0,
                                        peak * 100.0
                                    ),
                                    String::new(),
                                ),
                            };
                            ui.set_status_text(status.clone().into());
                            ui.set_mic_health(card.into());
                            note(&weak, &log, &status);
                        }
                    }
                });
            });
        });
    }

    // Model picker: selects model and onloads it if installed.
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_pick_model(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let index = idx.max(0) as usize;
            let spec = stt::model(index);
            ui.set_selected_model(index as i32);
            stt::save_selected(index);
            update_settings(|st| {
                st.selected_model = index;
                st.api_provider.clear();
                st.api_model.clear();
            });
            refresh_api_ui(&ui);
            sync_model_ui(&ui);
            note(&weak, &log, &format!("Selected model: {}", spec.name));
            if stt::model_installed(index) {
                ui.invoke_onload_model(index as i32);
            } else {
                ui.set_status_text(
                    format!("{} is not downloaded yet — tap Download", spec.name).into(),
                );
            }
        });
    }

    // 4-second live model benchmark.
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_test_model(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_test_running() {
                note(&weak, &log, "A benchmark test is already running.");
                return;
            }
            let index = idx.max(0) as usize;
            ui.set_selected_model(index as i32);
            stt::save_selected(index);
            sync_model_ui(&ui);
            if !platform::has_mic_permission() {
                note(&weak, &log, "Microphone permission is required for the benchmark.");
                platform::request_mic_permission();
                ui.set_status_text("Allow microphone permission first".into());
                return;
            }
            ui.set_test_running(true);
            ui.set_test_result("Recording 4 seconds — speak a short phrase now…".into());
            ui.set_status_text(
                format!("Benchmarking {} (4s)…", stt::model(index).name).into(),
            );
            note(&weak, &log, "Benchmarking model — speak now…");
            run_model_test(index, weak.clone(), log.clone());
        });
    }

    // Diagnostics & self-test.
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_run_diagnostics(move || {
            let Some(ui) = weak.upgrade() else { return };
            let index = ui.get_selected_model().max(0) as usize;
            let report = diagnostics_report(index);
            platform::log(&report);
            ui.set_diagnostics(report.into());
            ui.set_status_text("Self-test complete — see Diagnostics report".into());
            note(&weak, &log, "Self-test completed.");
        });
    }
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_copy_diagnostics(move || {
            let Some(ui) = weak.upgrade() else { return };
            let index = ui.get_selected_model().max(0) as usize;
            let report = if ui.get_diagnostics().is_empty() {
                diagnostics_report(index)
            } else {
                ui.get_diagnostics().to_string()
            };
            platform::copy_to_clipboard(&report);
            ui.set_status_text("Diagnostics report copied to clipboard".into());
            note(&weak, &log, "Diagnostics report copied to clipboard.");
        });
    }

    // Battery exemption.
    {
        let weak = ui.as_weak();
        let log = log.clone();
        ui.on_request_battery_exemption(move || {
            let Some(ui) = weak.upgrade() else { return };
            match platform::request_battery_exemption() {
                Ok(()) => {
                    note(
                        &weak,
                        &log,
                        "Opening battery settings — allow QuickSTT unrestricted background usage.",
                    );
                    ui.set_status_text(
                        "Allow unrestricted background usage, then return".into(),
                    );
                }
                Err(e) => {
                    note(&weak, &log, &format!("Battery settings failed: {e}"));
                    ui.set_status_text(format!("Battery settings failed: {e}").into());
                }
            }
        });
    }

    // Output actions: Type into app, Copy turn, Share, Clear history.
    {
        let weak_a = ui.as_weak();
        let log_a = log.clone();
        ui.on_type_into_app(move || {
            let Some(ui) = weak_a.upgrade() else { return };
            let text = SHARED_LAST_TEXT
                .lock()
                .ok()
                .map(|t| t.clone())
                .unwrap_or_default();
            if text.trim().is_empty() {
                note(&weak_a, &log_a, "Nothing to type yet — record a phrase first.");
                ui.set_status_text("Record something first".into());
                return;
            }
            match platform::inject_text(&text) {
                Ok(()) => {
                    note(&weak_a, &log_a, "Typed directly into focused app.");
                    ui.set_status_text("Typed into the focused app".into());
                    if ui.get_overlay_enabled() {
                        bubble("Typed", &text, &weak_a, &log_a);
                    }
                }
                Err(e) => {
                    note(&weak_a, &log_a, &format!("Typing unavailable: {e}"));
                    platform::copy_to_clipboard(&text);
                    ui.set_status_text("Copied to clipboard — ready to paste".into());
                    if ui.get_overlay_enabled() {
                        bubble("Copied", &text, &weak_a, &log_a);
                    }
                }
            }
        });

        let weak_b = ui.as_weak();
        let log_b = log.clone();
        ui.on_share_text(move || {
            let Some(ui) = weak_b.upgrade() else { return };
            let text = SHARED_LAST_TEXT
                .lock()
                .ok()
                .map(|t| t.clone())
                .unwrap_or_default();
            if text.trim().is_empty() {
                ui.set_status_text("Record something first".into());
                return;
            }
            if platform::share_text(&text) {
                note(&weak_b, &log_b, "Opened Android share sheet.");
            }
        });

        let weak_c = ui.as_weak();
        let log_c = log.clone();
        ui.on_copy_turn(move |text| {
            let Some(ui) = weak_c.upgrade() else { return };
            let s = text.to_string();
            if !s.trim().is_empty() {
                platform::copy_to_clipboard(&s);
                ui.set_status_text("Copied transcript to clipboard".into());
                note(&weak_c, &log_c, "Copied transcript to clipboard.");
            }
        });

        let weak_d = ui.as_weak();
        let log_d = log.clone();
        let turns_clear = turns.clone();
        ui.on_clear_history(move || {
            let Some(ui) = weak_d.upgrade() else { return };
            while turns_clear.row_count() > 0 {
                turns_clear.remove(0);
            }
            if let Ok(mut guard) = HISTORY.lock() {
                if let Some(hist) = guard.as_mut() {
                    let audio = hist.clear();
                    let _ = hist.save();
                    if let Some(dir) = stt::work_dir() {
                        for name in audio {
                            let _ = std::fs::remove_file(dir.join("history_audio").join(name));
                        }
                    }
                }
            }
            ui.set_status_text("Cleared dictation history".into());
            note(&weak_d, &log_d, "Cleared dictation history.");
        });
    }

    // ── Smooth Waveform Animation & Background Event Loop (~25 fps) ────────
    {
        let weak = ui.as_weak();
        let turns = turns.clone();
        let log = log.clone();
        let perm_wait = perm_wait.clone();
        let mut phase: f32 = 0.0;
        let mut ticks: u32 = 0;
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(40),
            move || {
                let Some(ui) = weak.upgrade() else { return };
                if ui.get_busy() || ui.get_model_loading() || ui.get_show_onboarding() {
                    phase = (phase + 0.16) % std::f32::consts::TAU;
                    ui.set_wave_phase(phase / std::f32::consts::TAU);
                }

                // Watch for microphone permission grant
                let waiting = perm_wait.lock().ok().and_then(|w| *w);
                if let Some(since) = waiting {
                    if platform::has_mic_permission() {
                        if let Ok(mut w) = perm_wait.lock() {
                            *w = None;
                        }
                        ui.set_mic_ok(true);
                        ui.set_status_text("Microphone ready — tap Start to dictate".into());
                        note(&weak, &log, "Microphone permission granted.");
                    } else if since.elapsed() > std::time::Duration::from_secs(90) {
                        if let Ok(mut w) = perm_wait.lock() {
                            *w = None;
                        }
                        ui.set_status_text("Microphone permission was not granted".into());
                        note(&weak, &log, "Microphone permission was not granted.");
                    }
                }

                if let Some(message) = platform::take_overlay_error() {
                    note(&weak, &log, &message);
                    ui.set_status_text(message.into());
                }

                ticks += 1;
                #[cfg(not(target_os = "android"))]
                if ticks == 2 {
                    ui.window()
                        .set_size(slint::LogicalSize::new(412.0, 760.0));
                }

                // Once per second: refresh permissions, battery, and idle auto-offload
                if ticks % 25 == 0 {
                    refresh_overlay_state(&ui);
                    ui.set_battery_ok(platform::ignoring_battery_optimizations());
                    if ui.get_auto_offload()
                        && !BG_RECORDING.load(Ordering::SeqCst)
                        && !BG_BUSY.load(Ordering::SeqCst)
                        && !ui.get_model_loading()
                    {
                        if let Some(offload_msg) = stt::check_idle_offload(offload_idle_secs()) {
                            sync_model_ui(&ui);
                            ui.set_status_text(offload_msg.clone().into());
                            note(&weak, &log, &offload_msg);
                        }
                    }
                    if !ui.get_model_downloading() && !ui.get_model_loading() {
                        sync_model_ui(&ui);
                    }
                }

                // Pick up finished transcriptions delivered by the worker thread
                let drained: Vec<PendingTurn> = SHARED_PENDING
                    .lock()
                    .map(|mut list| std::mem::take(&mut *list))
                    .unwrap_or_default();

                for turn in drained {
                    ui.set_recording(BG_RECORDING.load(Ordering::SeqCst));
                    ui.set_busy(BG_BUSY.load(Ordering::SeqCst));
                    ui.set_audio_level(0.0);
                    ui.set_loading_label("".into());
                    sync_model_ui(&ui);

                    if turn.ok {
                        ui.set_live_text(turn.text.clone().into());
                        ui.set_has_text(true);
                        let row_id = if turn.history_id > 0 {
                            turn.history_id.to_string()
                        } else {
                            format!(
                                "mem-{}",
                                MEM_TURN_SEQ.fetch_add(1, Ordering::SeqCst)
                            )
                        };
                        turns.insert(
                            0,
                            Turn {
                                id: row_id.into(),
                                text: turn.text.clone().into(),
                                when: "just now".into(),
                                seconds: turn.seconds,
                                model: turn.model_name.clone().into(),
                            },
                        );
                        ui.set_status_text(turn.status.clone().into());
                        note(&weak, &log, &turn.status);
                    } else {
                        ui.set_status_text(turn.status.clone().into());
                        note(&weak, &log, &turn.status);
                    }
                }
            },
        );
        std::mem::forget(timer);
    }

    // ── Initial Startup State: Inbuilt Needle Model + Auto-Onload ──────────
    {
        let weak = ui.as_weak();
        let log = log.clone();
        let mic_ok = platform::has_mic_permission();
        let index = stt::selected();
        ui.set_selected_model(index as i32);
        ui.set_ime_enabled(platform::ime_enabled());
        ui.set_auto_type_ok(platform::ime_ready());
        ui.set_accessibility_ok(platform::accessibility_enabled());
        ui.set_companion_in_build(platform::has_accessibility_service());

        let initial_onload = stt::model_installed(index);
        if initial_onload {
            ui.set_model_loading(true);
            ui.set_loading_label("Onloading…".into());
            let weak = ui.as_weak();
            let log = log.clone();
            std::thread::spawn(move || {
                let res = stt::onload_model(index);
                on_ui(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_model_loading(false);
                        ui.set_loading_label("".into());
                        sync_model_ui(&ui);
                        if let Ok(msg) = res {
                            ui.set_status_text(msg.clone().into());
                            note(&weak, &log, &msg);
                        }
                    }
                });
            });
        }
        sync_model_ui(&ui);

        let model_ok = stt::model_installed(index);
        let overlay_ok = platform::can_draw_overlays();
        ui.set_mic_ok(mic_ok);
        ui.set_overlay_ok(overlay_ok);
        ui.set_status_text(if initial_onload {
            format!("Onloading {} into RAM…", stt::model(index).name).into()
        } else if model_ok {
            format!("{} is ready", stt::model(index).name).into()
        } else {
            format!("{} is not downloaded", stt::model(index).name).into()
        });
        note(
            &weak,
            &log,
            &format!(
                "QuickSTT ready · {} ({})",
                stt::model(index).name,
                if model_ok { "installed" } else { "pending" }
            ),
        );

        {
            let size = ui.window().size();
            let scale = ui.window().scale_factor();
            platform::log(&format!(
                "window: {:.0}x{:.0} logical, scale {scale:.2}",
                size.width, size.height
            ));
            let text = format!(
                "Window {:.0}x{:.0} · scale {scale:.2} — tap card to test touch",
                size.width, size.height
            );
            ui.set_touch_probe(text.into());
        }

        let want_pill = platform::pill_on_focus();
        ui.set_overlay_enabled(want_pill);
        ui.set_battery_ok(platform::ignoring_battery_optimizations());
        platform::watch_overlay_permission();
        if overlay_ok && want_pill {
            let _ = platform::start_service();
            SERVICE_STARTED.store(true, Ordering::SeqCst);
            platform::ensure_overlay_watcher();
            ui.set_background_ok(true);
        }

        // First-run onboarding pages (desktop black theme, interactive).
        let done = settings_snapshot().onboarding_done || platform::onboarding_done();
        ui.set_show_onboarding(!done);
        ui.set_onboarding_page(0);
    }

    ui
}

pub fn run() {
    build_ui().run().expect("Slint event loop failed");
}

fn is_silent(samples: &[f32]) -> bool {
    if samples.is_empty() {
        return true;
    }
    let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    let sum: f32 = samples.iter().map(|s| s * s).sum();
    let rms = (sum / samples.len() as f32).sqrt();
    let secs = samples.len() as f32 / audio::SAMPLE_RATE as f32;
    secs < 0.25 || peak < 600.0 / 32768.0 || rms < 50.0 / 32768.0
}

fn transcribe_samples(samples: Vec<f32>, health: u8, model: usize) -> PendingTurn {
    let seconds = (samples.len() as f32 / audio::SAMPLE_RATE as f32).ceil() as i32;
    let fail = |status: String| PendingTurn {
        text: String::new(),
        seconds: 0,
        status,
        ok: false,
        model_name: stt::model(model).name.to_string(),
        sensitive: false,
        history_id: 0,
    };
    if samples.is_empty() {
        return fail("Nothing was recorded".into());
    }
    if health == conditioner::HEALTH_SATURATED {
        return fail("Microphone input is clipped — lower the input gain".into());
    }
    if health == conditioner::HEALTH_DEAD {
        return fail("No audio is arriving from the microphone".into());
    }
    if is_silent(&samples) {
        return fail("No speech detected".into());
    }
    let wav = stt::wav_path("quickstt-turn.wav");
    if let Err(e) = audio::write_wav(&wav, &samples, audio::SAMPLE_RATE as u32) {
        return fail(format!("WAV write error ({}): {e}", wav.display()));
    }
    // Cloud path: a connected API model replaces the local engine entirely.
    if let Some((provider, model_id)) = using_api() {
        let language = settings_snapshot().language;
        return match platform::api_transcribe(&provider, &model_id, &wav, &language) {
            Ok(text) if !text.trim().is_empty() => PendingTurn {
                text: text.trim().to_string(),
                seconds,
                status: "Transcribed via API".into(),
                ok: true,
                model_name: model_id,
                sensitive: false,
                history_id: 0,
            },
            Ok(_) => fail("No speech detected".into()),
            Err(e) => fail(format!("API transcription failed: {e}")),
        };
    }
    let cur_settings = settings_snapshot();
    match stt::transcribe_with_opts(&wav, model, &cur_settings.language, &cur_settings.transcript_style) {
        Ok(text) if !text.trim().is_empty() => PendingTurn {
            text: text.trim().to_string(),
            seconds,
            status: "Transcribed & copied to clipboard".into(),
            ok: true,
            model_name: stt::model(model).name.to_string(),
            sensitive: false,
            history_id: 0,
        },
        Ok(_) => fail("No speech detected".into()),
        Err(e) => fail(format!("Transcription failed: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_gate_rejects_noise_only_audio() {
        assert!(is_silent(&[]));
        assert!(is_silent(&vec![0.2; 100]));
        let noise: Vec<f32> = (0..16_000)
            .map(|i| ((i as f32) * 0.01).sin() * 0.001)
            .collect();
        assert!(is_silent(&noise));
    }

    #[test]
    fn silence_gate_lets_speech_through() {
        let speech: Vec<f32> = (0..16_000)
            .map(|i| ((i as f32) * 0.05).sin() * 0.2)
            .collect();
        assert!(!is_silent(&speech));
    }
}
