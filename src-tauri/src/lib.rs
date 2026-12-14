mod ai;
mod capture;
mod ocr;
mod dict;
mod engine;
mod hook;
mod settings;
mod types;

use std::sync::atomic::Ordering;
use std::sync::Arc;

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager};

use engine::AppState;
use types::AppSettings;

#[tauri::command]
fn get_settings(state: tauri::State<Arc<AppState>>) -> AppSettings {
    state.settings.lock().unwrap().clone()
}

#[tauri::command]
fn save_settings(
    app: AppHandle,
    state: tauri::State<Arc<AppState>>,
    settings: AppSettings,
) -> Result<(), String> {
    crate::settings::save(&app, &settings)?;
    *state.settings.lock().unwrap() = settings;
    Ok(())
}

#[tauri::command]
async fn test_connection(settings: AppSettings) -> Result<String, String> {
    ai::test_connection(&settings).await
}

#[tauri::command]
fn resize_overlay(
    app: AppHandle,
    state: tauri::State<Arc<AppState>>,
    width: f64,
    height: f64,
    scale: f64,
) {
    *state.last_size.lock().unwrap() = (width.max(80.0), height.max(48.0));
    *state.ui_scale.lock().unwrap() = scale.max(1.0);
    engine::place_overlay(&app, &state);
}

#[tauri::command]
fn set_hovering_overlay(state: tauri::State<Arc<AppState>>, hovering: bool) {
    state.hovering_overlay.store(hovering, Ordering::SeqCst);
}

#[tauri::command]
fn toggle_pin(app: AppHandle, state: tauri::State<Arc<AppState>>) {
    let next = !state.pinned.load(Ordering::SeqCst);
    state.pinned.store(next, Ordering::SeqCst);
    let mut payload = state.last_payload.lock().unwrap().clone();
    payload.pinned = next;
    hook::emit_bubble(&app, payload.clone());
    *state.last_payload.lock().unwrap() = payload;
}

#[tauri::command]
fn copy_text(text: String) -> Result<(), String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    clipboard.set_text(text).map_err(|e| e.to_string())
}

#[tauri::command]
fn hide_bubble(app: AppHandle, state: tauri::State<Arc<AppState>>) {
    engine::hide(&app, &state);
}

#[tauri::command]
fn clear_cache(app: AppHandle, state: tauri::State<Arc<AppState>>) -> Result<(), String> {
    engine::clear_saved_cache(&app, &state)
}

#[tauri::command]
fn overlay_ready(app: AppHandle, state: tauri::State<Arc<AppState>>) {
    let payload = state.last_payload.lock().unwrap().clone();
    if payload.kind != "hidden" {
        hook::emit_bubble(&app, payload);
        engine::place_overlay(&app, &state);
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let handle = app.handle().clone();
            let state = AppState::new(&handle);
            if let Some(overlay) = app.get_webview_window("overlay") {
                // Showing the card must not take the keyboard away from the
                // input the user is typing in.
                let _ = overlay.set_focusable(false);
                hook::watch_overlay(&overlay);
                overlay.on_window_event(|event| {
                    if matches!(event, tauri::WindowEvent::Focused(true)) {
                        hook::restore_previous_foreground();
                    }
                });
            }
            hook::start(handle.clone(), state.clone());
            app.manage(state);

            let pause = MenuItem::with_id(app, "pause", "暂停", true, None::<&str>)?;
            let pause_item = pause.clone();
            let show = MenuItem::with_id(app, "show", "打开设置", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&pause, &show, &quit])?;

            let mut tray = TrayIconBuilder::new()
                .menu(&menu)
                .show_menu_on_left_click(true)
                .on_menu_event(move |app, event| match event.id.as_ref() {
                    "pause" => {
                        let state = app.state::<Arc<AppState>>();
                        let next = !state.paused.load(Ordering::SeqCst);
                        state.paused.store(next, Ordering::SeqCst);
                        let _ = pause_item.set_text(if next { "恢复" } else { "暂停" });
                        if next {
                            state.pinned.store(false, Ordering::SeqCst);
                            engine::hide(app, &state);
                        }
                    }
                    "show" => {
                        if let Some(win) = app.get_webview_window("settings") {
                            let _ = win.show();
                            let _ = win.set_focus();
                        }
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .tooltip("悬浮翻译");

            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            } else if let Ok(icon) = Image::from_bytes(include_bytes!("../icons/32x32.png")) {
                tray = tray.icon(icon);
            }
            tray.build(app)?;

            let settings = crate::settings::load(&handle);
            if settings.api_key.trim().is_empty() {
                if let Some(win) = app.get_webview_window("settings") {
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_settings,
            save_settings,
            test_connection,
            resize_overlay,
            set_hovering_overlay,
            toggle_pin,
            copy_text,
            hide_bubble,
            clear_cache,
            overlay_ready
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
