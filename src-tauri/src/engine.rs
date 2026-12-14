use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tauri::{AppHandle, Manager, PhysicalPosition};

use crate::ai;
use crate::capture::PopupRect;
use crate::hook::CursorPos;
use crate::settings;
use crate::types::{AppSettings, BubblePayload, DictResult};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

pub struct AppState {
    pub settings: Mutex<AppSettings>,
    pub cache: Mutex<HashMap<String, CacheValue>>,
    pub pinned: AtomicBool,
    /// Runtime pause from the tray. Saved hover and selection switches stay as they are.
    pub paused: AtomicBool,
    pub hovering_overlay: AtomicBool,
    pub last_cursor: CursorPos,
    pub generation: AtomicU64,
    pub last_size: Mutex<(f64, f64)>,
    /// Webview devicePixelRatio. Window size is applied in physical pixels with this scale.
    pub ui_scale: Mutex<f64>,
    pub last_payload: Mutex<BubblePayload>,
    pub overlay_rect: Mutex<Option<OverlayRect>>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum CacheValue {
    Dict(DictResult),
    Text(String),
}

impl AppState {
    pub fn new(app: &AppHandle) -> Arc<Self> {
        let settings = settings::load(app);
        let cache = load_cache(app);
        Arc::new(Self {
            settings: Mutex::new(settings),
            cache: Mutex::new(cache),
            pinned: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            hovering_overlay: AtomicBool::new(false),
            last_cursor: CursorPos::new(),
            generation: AtomicU64::new(0),
            last_size: Mutex::new((320.0, 180.0)),
            ui_scale: Mutex::new(0.0),
            last_payload: Mutex::new(BubblePayload::hidden()),
            overlay_rect: Mutex::new(None),
        })
    }
}

pub fn show_hover(app: &AppHandle, state: &Arc<AppState>, word: String, x: i32, y: i32) {
    if state.paused.load(Ordering::SeqCst) {
        return;
    }
    crate::capture::hover_log(format!("显示悬浮卡 {word} @ {x},{y}"));
    state.last_cursor.store_xy(x, y);
    let gen = state.generation.fetch_add(1, Ordering::SeqCst) + 1;
    let settings = state.settings.lock().unwrap().clone();
    let theme = settings.theme.clone();
    let payload = BubblePayload {
        kind: "hover".into(),
        status: "loading".into(),
        source: word.clone(),
        dict: None,
        translation: None,
        error: None,
        pinned: state.pinned.load(Ordering::SeqCst),
        theme: theme.clone(),
        minimal: minimal_mode(state),
    };
    if let Some(dict) = crate::dict::lookup(&word) {
        emit_ready_dict(app, state, word, dict, &theme);
        return;
    }

    let key = ai_cache_key("dict", &word.to_lowercase(), &settings);
    if let Some(CacheValue::Dict(dict)) = state.cache.lock().unwrap().get(&key).cloned() {
        emit_ready_dict(app, state, word, dict, &theme);
        return;
    }

    if settings.api_key.trim().is_empty() {
        let mut unconfigured = payload;
        unconfigured.status = "unconfigured".into();
        emit_and_show(app, state, unconfigured, x, y);
        return;
    }

    emit_and_show(app, state, payload, x, y);

    let app2 = app.clone();
    let state2 = state.clone();
    tauri::async_runtime::spawn(async move {
        let result = ai::lookup_word(&settings, &word).await;
        if state2.generation.load(Ordering::SeqCst) != gen {
            return;
        }
        match result {
            Ok(dict) => {
                state2
                    .cache
                    .lock()
                    .unwrap()
                    .insert(key.clone(), CacheValue::Dict(dict.clone()));
                save_cache(&app2, &state2, &key);
                emit_ready_dict(&app2, &state2, word, dict, &theme);
            }
            Err(err) => emit_error(&app2, &state2, "hover", &word, err, &theme),
        }
    });
}

pub fn show_selection(
    app: &AppHandle,
    state: &Arc<AppState>,
    text: String,
    x: i32,
    y: i32,
) -> Option<String> {
    if state.paused.load(Ordering::SeqCst) {
        return None;
    }
    state.last_cursor.store_xy(x, y);
    state.pinned.store(false, Ordering::SeqCst);
    let gen = state.generation.fetch_add(1, Ordering::SeqCst) + 1;
    let settings = state.settings.lock().unwrap().clone();
    let theme = settings.theme.clone();
    let payload = BubblePayload {
        kind: "selection".into(),
        status: "loading".into(),
        source: text.clone(),
        dict: None,
        translation: None,
        error: None,
        pinned: false,
        theme: theme.clone(),
        minimal: minimal_mode(state),
    };
    if let Some(word) = single_word(&text) {
        show_hover(app, state, word.clone(), x, y);
        return Some(word);
    }

    let key = ai_cache_key("tr", &normalize_cache_text(&text), &settings);
    if let Some(CacheValue::Text(translation)) = state.cache.lock().unwrap().get(&key).cloned() {
        emit_ready_text(app, state, text, translation, &theme);
        return None;
    }

    if settings.api_key.trim().is_empty() {
        let mut unconfigured = payload;
        unconfigured.status = "unconfigured".into();
        emit_and_show(app, state, unconfigured, x, y);
        return None;
    }

    emit_and_show(app, state, payload, x, y);

    let app2 = app.clone();
    let state2 = state.clone();
    tauri::async_runtime::spawn(async move {
        let result = ai::stream_translation(&settings, &text, |partial| {
            if state2.generation.load(Ordering::SeqCst) != gen {
                return;
            }
            emit_ready_text(&app2, &state2, text.clone(), partial.to_string(), &theme);
        })
        .await;
        if state2.generation.load(Ordering::SeqCst) != gen {
            return;
        }
        match result {
            Ok(translation) => {
                state2
                    .cache
                    .lock()
                    .unwrap()
                    .insert(key.clone(), CacheValue::Text(translation.clone()));
                save_cache(&app2, &state2, &key);
                emit_ready_text(&app2, &state2, text, translation, &theme);
            }
            Err(err) => emit_error(&app2, &state2, "selection", &text, err, &theme),
        }
    });
    None
}

pub fn hide(app: &AppHandle, state: &AppState) {
    if state.pinned.load(Ordering::SeqCst) {
        crate::capture::hover_log("已钉住，不隐藏");
        return;
    }
    crate::capture::hover_log("隐藏悬浮卡");
    state.hovering_overlay.store(false, Ordering::SeqCst);
    state.generation.fetch_add(1, Ordering::SeqCst);
    let payload = BubblePayload::hidden();
    crate::hook::emit_bubble(app, payload.clone());
    *state.last_payload.lock().unwrap() = payload;
    *state.overlay_rect.lock().unwrap() = None;
    crate::hook::hide_overlay_window(app);
}

pub fn place_overlay(app: &AppHandle, state: &AppState) {
    let Some(win) = app.get_webview_window("overlay") else {
        return;
    };
    let (x, y) = state.last_cursor.get();
    let (w, h) = *state.last_size.lock().unwrap();
    let ui_scale = *state.ui_scale.lock().unwrap();
    let scale = if ui_scale > 0.0 {
        ui_scale
    } else {
        win.scale_factor().unwrap_or(1.0)
    };
    let logical_w = w.max(80.0);
    let logical_h = h.max(48.0);
    let width_px = (logical_w * scale).round().max(1.0) as i32;
    let height_px = (logical_h * scale).round().max(1.0) as i32;
    let area = monitor_work_area(&win, x, y);
    let popups = crate::capture::nearby_popups(x, y);
    let (px, py) = match area {
        Some((left, top, right, bottom)) => {
            place_origin(x, y, width_px, height_px, left, top, right, bottom, &popups)
        }
        None => (x + 16, y + 20),
    };
    let next = OverlayRect {
        left: px,
        top: py,
        right: px + width_px,
        bottom: py + height_px,
    };
    let prev = *state.overlay_rect.lock().unwrap();
    if prev == Some(next) {
        return;
    }
    let slipped = area.is_some_and(|(left, top, right, bottom)| {
        let free = place_origin_free(x, y, width_px, height_px, left, top, right, bottom);
        (px, py) != free
    });
    if slipped && prev.map(|rect| rect.left != px || rect.top != py).unwrap_or(true) {
        crate::capture::hover_log("避开旁边的提示框");
    }
    *state.overlay_rect.lock().unwrap() = Some(next);
    let _ = win.set_size(tauri::PhysicalSize::new(width_px as u32, height_px as u32));
    let _ = win.set_position(PhysicalPosition::new(px, py));
    let _ = win.set_always_on_top(true);
    let _ = win.unminimize();
    crate::hook::show_overlay_window(&win);
}

/// File tips often appear after the card. Nudge once they overlap it.
pub fn shift_away_from_popups(app: &AppHandle, state: &AppState) {
    let Some(current) = *state.overlay_rect.lock().unwrap() else {
        return;
    };
    let (x, y) = state.last_cursor.get();
    let popups = crate::capture::nearby_popups(x, y);
    if popups.is_empty() {
        return;
    }
    let width = current.right - current.left;
    let height = current.bottom - current.top;
    if overlap_area(current.left, current.top, width, height, &popups) == 0 {
        return;
    }
    place_overlay(app, state);
}

fn monitor_work_area(win: &tauri::WebviewWindow, x: i32, y: i32) -> Option<(i32, i32, i32, i32)> {
    let monitors = win.available_monitors().ok()?;
    let monitor = monitors.into_iter().find(|m| {
        let pos = m.position();
        let size = m.size();
        x >= pos.x
            && y >= pos.y
            && x < pos.x + size.width as i32
            && y < pos.y + size.height as i32
    });
    let monitor = monitor.or_else(|| win.primary_monitor().ok().flatten())?;
    let area = monitor.work_area();
    let left = area.position.x;
    let top = area.position.y;
    Some((
        left,
        top,
        left + area.size.width as i32,
        top + area.size.height as i32,
    ))
}

/// Keep the bubble on the work area. Prefer below the cursor, then above, then
/// beside a tooltip that already occupies that spot.
fn place_origin(
    cursor_x: i32,
    cursor_y: i32,
    width_px: i32,
    height_px: i32,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    popups: &[PopupRect],
) -> (i32, i32) {
    let free = place_origin_free(
        cursor_x, cursor_y, width_px, height_px, left, top, right, bottom,
    );
    if overlap_area(free.0, free.1, width_px, height_px, popups) == 0 {
        return free;
    }
    let mut slots = vec![
        (cursor_x + 16, cursor_y - height_px - 12),
        (cursor_x - width_px - 12, cursor_y - height_px - 12),
        (cursor_x - width_px - 12, cursor_y + 20),
    ];
    for popup in popups {
        slots.push((popup.right + 12, cursor_y + 16));
        slots.push((popup.left - width_px - 12, cursor_y + 16));
        slots.push((cursor_x + 16, popup.bottom + 12));
        slots.push((cursor_x + 16, popup.top - height_px - 12));
    }
    let mut clear_on_pointer: Option<(i32, i32)> = None;
    let mut least: Option<(i64, i32, i32)> = None;
    for (sx, sy) in slots {
        let (px, py) = clamp_origin(sx, sy, width_px, height_px, left, top, right, bottom);
        let area = overlap_area(px, py, width_px, height_px, popups);
        let covers = covers_pointer(px, py, width_px, height_px, cursor_x, cursor_y);
        if area == 0 && !covers {
            return (px, py);
        }
        if area == 0 && covers && clear_on_pointer.is_none() {
            clear_on_pointer = Some((px, py));
        }
        if least.as_ref().is_none_or(|(best, _, _)| area < *best) {
            least = Some((area, px, py));
        }
    }
    clear_on_pointer
        .or_else(|| least.map(|(_, x, y)| (x, y)))
        .unwrap_or(free)
}

fn place_origin_free(
    cursor_x: i32,
    cursor_y: i32,
    width_px: i32,
    height_px: i32,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
) -> (i32, i32) {
    let mut px = cursor_x + 16;
    let mut py = cursor_y + 20;
    if px + width_px > right - 8 {
        px = cursor_x - width_px - 12;
    }
    if py + height_px > bottom - 8 {
        py = cursor_y - height_px - 12;
    }
    clamp_origin(px, py, width_px, height_px, left, top, right, bottom)
}

fn clamp_origin(
    mut px: i32,
    mut py: i32,
    width_px: i32,
    height_px: i32,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
) -> (i32, i32) {
    if px < left + 8 {
        px = left + 8;
    }
    if py < top + 8 {
        py = top + 8;
    }
    if px + width_px > right - 8 {
        px = (right - 8 - width_px).max(left + 8);
    }
    if py + height_px > bottom - 8 {
        py = (bottom - 8 - height_px).max(top + 8);
    }
    (px, py)
}

const POPUP_GAP: i32 = 8;

fn overlap_area(px: i32, py: i32, width: i32, height: i32, popups: &[PopupRect]) -> i64 {
    let a_left = px - POPUP_GAP;
    let a_top = py - POPUP_GAP;
    let a_right = px + width + POPUP_GAP;
    let a_bottom = py + height + POPUP_GAP;
    popups
        .iter()
        .map(|popup| {
            let left = a_left.max(popup.left);
            let top = a_top.max(popup.top);
            let right = a_right.min(popup.right);
            let bottom = a_bottom.min(popup.bottom);
            if right > left && bottom > top {
                (right - left) as i64 * (bottom - top) as i64
            } else {
                0
            }
        })
        .sum()
}

fn covers_pointer(px: i32, py: i32, width: i32, height: i32, x: i32, y: i32) -> bool {
    x >= px && x < px + width && y >= py && y < py + height
}

fn minimal_mode(state: &AppState) -> bool {
    state.settings.lock().unwrap().minimal_mode
}

fn emit_and_show(app: &AppHandle, state: &AppState, payload: BubblePayload, x: i32, y: i32) {
    state.last_cursor.store_xy(x, y);
    crate::hook::emit_bubble(app, payload.clone());
    *state.last_payload.lock().unwrap() = payload;
    place_overlay(app, state);
}

fn emit_ready_dict(
    app: &AppHandle,
    state: &AppState,
    word: String,
    dict: DictResult,
    theme: &str,
) {
    let payload = BubblePayload {
        kind: "hover".into(),
        status: "ready".into(),
        source: word,
        dict: Some(dict),
        translation: None,
        error: None,
        pinned: state.pinned.load(Ordering::SeqCst),
        theme: theme.into(),
        minimal: minimal_mode(state),
    };
    crate::hook::emit_bubble(app, payload.clone());
    *state.last_payload.lock().unwrap() = payload;
    place_overlay(app, state);
}

fn emit_ready_text(app: &AppHandle, state: &AppState, source: String, translation: String, theme: &str) {
    let payload = BubblePayload {
        kind: "selection".into(),
        status: "ready".into(),
        source,
        dict: None,
        translation: Some(translation),
        error: None,
        pinned: state.pinned.load(Ordering::SeqCst),
        theme: theme.into(),
        minimal: minimal_mode(state),
    };
    crate::hook::emit_bubble(app, payload.clone());
    *state.last_payload.lock().unwrap() = payload;
    place_overlay(app, state);
}

fn emit_error(app: &AppHandle, state: &AppState, kind: &str, source: &str, error: String, theme: &str) {
    let status = if error == "unconfigured" {
        "unconfigured"
    } else {
        "error"
    };
    let payload = BubblePayload {
        kind: kind.into(),
        status: status.into(),
        source: source.into(),
        dict: None,
        translation: None,
        error: Some(error),
        pinned: state.pinned.load(Ordering::SeqCst),
        theme: theme.into(),
        minimal: minimal_mode(state),
    };
    crate::hook::emit_bubble(app, payload.clone());
    *state.last_payload.lock().unwrap() = payload;
    place_overlay(app, state);
}

fn load_cache(app: &AppHandle) -> HashMap<String, CacheValue> {
    settings::cache_path(app)
        .ok()
        .and_then(|p| fs::read_to_string(p).ok())
        .map(|s| parse_cache(&s))
        .unwrap_or_default()
}

fn parse_cache(raw: &str) -> HashMap<String, CacheValue> {
    if let Ok(map) = serde_json::from_str::<HashMap<String, CacheValue>>(raw) {
        return map;
    }
    let Ok(legacy) = serde_json::from_str::<HashMap<String, serde_json::Value>>(raw) else {
        return HashMap::new();
    };
    let mut map = HashMap::new();
    for (key, value) in legacy {
        if value.get("t").and_then(|tag| tag.as_str()) == Some("Dict") {
            if let Ok(dict) = serde_json::from_value::<DictResult>(value) {
                map.insert(key, CacheValue::Dict(dict));
            }
        }
    }
    map
}

fn save_cache(app: &AppHandle, state: &AppState, keep: &str) {
    let Ok(path) = settings::cache_path(app) else {
        return;
    };
    let mut cache = state.cache.lock().unwrap();
    const MAX: usize = 8000;
    if cache.len() > MAX {
        let overflow = cache.len() - 6000;
        let victims: Vec<String> = cache
            .keys()
            .filter(|key| key.as_str() != keep)
            .take(overflow)
            .cloned()
            .collect();
        for key in victims {
            cache.remove(&key);
        }
    }
    let Ok(json) = serde_json::to_string(&*cache) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if fs::write(&tmp, json).is_ok() {
        let _ = fs::remove_file(&path);
        if fs::rename(&tmp, &path).is_err() {
            let _ = fs::remove_file(&tmp);
        }
    }
}

fn normalize_cache_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// AI results are stored per endpoint and model. Local dictionary hits are not cached here.
fn ai_cache_key(kind: &str, content: &str, settings: &AppSettings) -> String {
    let base = settings
        .api_base_url
        .trim()
        .trim_end_matches('/')
        .to_ascii_lowercase();
    let model = settings.model.trim();
    format!("{kind}\u{1f}{base}\u{1f}{model}\u{1f}{content}")
}

pub fn clear_saved_cache(app: &AppHandle, state: &AppState) -> Result<(), String> {
    state.cache.lock().unwrap().clear();
    let path = settings::cache_path(app)?;
    if path.exists() {
        fs::remove_file(&path).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    if tmp.exists() {
        let _ = fs::remove_file(tmp);
    }
    Ok(())
}

fn single_word(text: &str) -> Option<String> {
    let core = text.trim().trim_matches(|c: char| {
        matches!(
            c,
            '.' | ',' | '!' | '?' | ';' | ':' | '"' | '\'' | '(' | ')' | '[' | ']' | '“' | '”'
                | '‘' | '’' | '…' | '—' | '–'
        )
    });
    if core.len() < 2 || core.len() > 40 {
        return None;
    }
    let mut letters = 0;
    for c in core.chars() {
        if c.is_ascii_alphabetic() {
            letters += 1;
        } else if c != '\'' && c != '-' {
            return None;
        }
    }
    if letters < 2 {
        return None;
    }
    Some(core.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_cache_roundtrip() {
        let mut map: HashMap<String, CacheValue> = HashMap::new();
        map.insert("tr:hello world".into(), CacheValue::Text("你好，世界".into()));
        let raw = serde_json::to_string(&map).unwrap();
        match parse_cache(&raw).get("tr:hello world") {
            Some(CacheValue::Text(text)) => assert_eq!(text, "你好，世界"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn legacy_dict_cache_still_loads() {
        let raw = r#"{"dict:run":{"t":"Dict","word":"run","senses":["跑"]}}"#;
        match parse_cache(raw).get("dict:run") {
            Some(CacheValue::Dict(dict)) => assert_eq!(dict.senses, vec!["跑"]),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn single_word_ignores_surrounding_punctuation() {
        assert_eq!(single_word("  running. ").as_deref(), Some("running"));
        assert!(single_word("the quick fox").is_none());
    }

    #[test]
    fn popup_flips_above_when_it_would_leave_the_work_area() {
        let (x, y) = place_origin(400, 980, 320, 220, 0, 0, 1920, 1040, &[]);
        assert!(y + 220 <= 1040 - 8);
        assert!(y < 980);
        assert_eq!(x, 416);
    }

    #[test]
    fn popup_stays_below_when_there_is_room() {
        let (x, y) = place_origin(100, 200, 320, 180, 0, 0, 1920, 1080, &[]);
        assert_eq!((x, y), (116, 220));
    }

    #[test]
    fn popup_moves_above_a_tooltip_under_the_cursor() {
        let tip = PopupRect {
            left: 400,
            top: 410,
            right: 760,
            bottom: 560,
        };
        let (x, y) = place_origin(400, 400, 300, 160, 0, 0, 1920, 1080, &[tip]);
        assert_eq!((x, y), (416, 228));
        assert!(y + 160 <= tip.top);
    }

    #[test]
    fn popup_steps_aside_when_above_and_below_are_taken() {
        let above = PopupRect {
            left: 380,
            top: 300,
            right: 720,
            bottom: 510,
        };
        let below = PopupRect {
            left: 380,
            top: 510,
            right: 720,
            bottom: 780,
        };
        let (x, y) = place_origin(400, 500, 240, 140, 0, 0, 1920, 1080, &[above, below]);
        assert_eq!(overlap_area(x, y, 240, 140, &[above, below]), 0);
        assert!(!covers_pointer(x, y, 240, 140, 400, 500));
    }

    #[test]
    fn distant_popup_keeps_the_default_spot() {
        let tip = PopupRect {
            left: 1600,
            top: 800,
            right: 1800,
            bottom: 900,
        };
        let (x, y) = place_origin(100, 200, 320, 180, 0, 0, 1920, 1080, &[tip]);
        assert_eq!((x, y), (116, 220));
    }

    #[test]
    fn ai_cache_key_follows_endpoint_and_model() {
        let mut settings = AppSettings::default();
        settings.api_base_url = "https://api.deepseek.com/".into();
        settings.model = "deepseek-chat".into();
        let dict_key = ai_cache_key("dict", "run", &settings);
        let sentence_key = ai_cache_key("tr", "hello world", &settings);
        assert!(dict_key.contains("api.deepseek.com"));
        assert!(dict_key.contains("deepseek-chat"));
        assert!(dict_key.contains("run"));
        assert_ne!(dict_key, sentence_key);

        settings.model = "deepseek-reasoner".into();
        assert_ne!(dict_key, ai_cache_key("dict", "run", &settings));

        settings.model = "deepseek-chat".into();
        settings.api_base_url = "https://api.openai.com/v1".into();
        let other = ai_cache_key("dict", "run", &settings);
        assert_ne!(dict_key, other);
        settings.api_base_url = "https://API.OpenAI.com/v1/".into();
        assert_eq!(other, ai_cache_key("dict", "run", &settings));
    }
}
