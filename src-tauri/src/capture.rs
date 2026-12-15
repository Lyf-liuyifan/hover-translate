use std::cell::RefCell;
#[cfg(debug_assertions)]
use std::fs::OpenOptions;
#[cfg(debug_assertions)]
use std::io::Write;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use enigo::{Direction, Enigo, Key, Keyboard, Settings};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use uiautomation::patterns::{UITextChildPattern, UITextPattern, UITextRange, UIValuePattern};
use uiautomation::types::{ControlType, Point, Rect, TextUnit};
use uiautomation::{UIAutomation, UIElement, UITreeWalker};

const NOISE: &[&str] = &[
    "Desktop",
    "File Explorer",
    "Items View",
    "UIItemsView",
    "Name",
    "名称",
    "Date modified",
    "修改日期",
    "Type",
    "类型",
    "Size",
    "大小",
    "Folder",
    "文件夹",
    "Shell Tab",
    "ScrollBar",
    "此电脑",
    "新加卷",
    "Navigation Pane",
    "Details Pane",
];

/// A foreign tooltip or file tip near the pointer. The bubble steps around these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PopupRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WordBounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl WordBounds {
    pub fn contains(self, x: i32, y: i32, pad: i32) -> bool {
        x >= self.left.saturating_sub(pad)
            && x <= self.right.saturating_add(pad)
            && y >= self.top.saturating_sub(pad)
            && y <= self.bottom.saturating_add(pad)
    }

    fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    pub(crate) fn usable(self) -> Option<Self> {
        let width = self.right - self.left;
        let height = self.bottom - self.top;
        if (6..=480).contains(&width) && (6..=72).contains(&height) {
            Some(self)
        } else {
            None
        }
    }
}

pub struct WordHit {
    pub word: String,
    pub bounds: Option<WordBounds>,
}

pub(crate) fn hover_log(msg: impl AsRef<str>) {
    let msg = msg.as_ref().to_string();
    static LAST: Mutex<Option<(Instant, String)>> = Mutex::new(None);
    {
        let mut last = match LAST.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some((at, prev)) = last.as_ref() {
            if prev == &msg && at.elapsed() < Duration::from_millis(800) {
                return;
            }
        }
        *last = Some((Instant::now(), msg.clone()));
    }
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let ms = START.get_or_init(Instant::now).elapsed().as_millis();
    let line = format!("[hover {ms:>7}ms] {msg}");
    eprintln!("{line}");
    #[cfg(debug_assertions)]
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open("hover-debug.log")
    {
        let _ = writeln!(file, "{line}");
    }
}

pub fn word_hit(x: i32, y: i32) -> Option<WordHit> {
    word_at_point(x, y, true)
}

/// Leave checks use this so blank space does not wait on screen OCR.
pub fn word_hit_fast(x: i32, y: i32) -> Option<WordHit> {
    word_at_point(x, y, false)
}

fn word_at_point(x: i32, y: i32, allow_ocr: bool) -> Option<WordHit> {
    let ocr = |why: String| -> Option<WordHit> {
        if !allow_ocr {
            return None;
        }
        hover_log(why);
        crate::ocr::word_at(x, y)
    };
    let Some(automation) = automation() else {
        return ocr(format!("UIA 初始化失败 ({x},{y})，改走屏幕识别"));
    };
    let element = match automation.element_from_point(Point::new(x, y)) {
        Ok(element) => element,
        Err(err) => {
            return ocr(format!("取鼠标下控件失败 ({x},{y}): {err}，改走屏幕识别"));
        }
    };
    let info = element_info(&element);
    if element.is_password().unwrap_or(false) {
        hover_log(format!("跳过密码框 ({x},{y}) {info}"));
        return None;
    }
    if element.get_process_id().ok() == Some(std::process::id()) {
        hover_log(format!("鼠标在自己的窗口上，跳过 ({x},{y}) {info}"));
        return None;
    }
    if is_overlay_surface(&automation, &element) {
        hover_log(format!("鼠标在翻译卡片上，跳过 ({x},{y})"));
        return None;
    }
    // RangeFromPoint / ExpandToEnclosingUnit on an edit control selects the
    // word or moves the caret, so the next key replaces what was just typed.
    if input_under_pointer(&automation, &element) {
        hover_log(format!("跳过输入框 ({x},{y}) {info}"));
        return None;
    }

    if let Some(hit) = text_from_tree(&automation, &element, x, y) {
        return Some(logged("文本接口", &info, hit));
    }
    if let Some(hit) = label_hit(&element, x, y) {
        return Some(logged("控件名称", &info, hit));
    }
    ocr(format!("界面树没有词 ({x},{y}) {info}，改走屏幕识别"))
}

fn is_overlay_surface(automation: &UIAutomation, element: &UIElement) -> bool {
    fn named_overlay(element: &UIElement) -> bool {
        element.get_name().ok().as_deref() == Some("overlay")
    }
    if named_overlay(element) {
        return true;
    }
    let Ok(walker) = automation.get_raw_view_walker() else {
        return false;
    };
    let mut current = element.clone();
    for _ in 0..6 {
        let Ok(parent) = walker.get_parent(&current) else {
            return false;
        };
        if named_overlay(&parent) {
            return true;
        }
        current = parent;
    }
    false
}

fn logged(path: &str, info: &str, hit: WordHit) -> WordHit {
    let bounds = if hit.bounds.is_some() { "有词框" } else { "无词框" };
    hover_log(format!("{path} {info} -> {} ({bounds})", hit.word));
    hit
}

fn element_info(element: &UIElement) -> String {
    let name: String = element
        .get_name()
        .unwrap_or_default()
        .chars()
        .take(48)
        .collect();
    let name = name.replace(['\n', '\r'], " ");
    let class = element.get_classname().unwrap_or_default();
    let ctrl = element
        .get_control_type()
        .map(|kind| format!("{kind:?}"))
        .unwrap_or_else(|_| "?".into());
    let pid = element
        .get_process_id()
        .map(|pid| pid.to_string())
        .unwrap_or_else(|_| "?".into());
    format!("ctrl={ctrl} class={class} name={name:?} pid={pid}")
}

fn automation() -> Option<UIAutomation> {
    thread_local! {
        static AUTO: RefCell<Option<UIAutomation>> = const { RefCell::new(None) };
    }
    AUTO.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = UIAutomation::new()
                .ok()
                .or_else(|| UIAutomation::new_direct().ok());
        }
        slot.clone()
    })
}

fn text_from_tree(automation: &UIAutomation, element: &UIElement, x: i32, y: i32) -> Option<WordHit> {
    if let Some(hit) = text_child_hit(element, x, y) {
        return Some(hit);
    }
    let walker = automation.get_raw_view_walker().ok();
    let mut current = element.clone();
    // A deep walk plus a document search can block for seconds on Electron
    // pages. The element and its closest parents are enough; otherwise OCR.
    for _ in 0..3 {
        if let Some(hit) = text_pattern_hit(&current, x, y) {
            return Some(hit);
        }
        let Some(walker) = walker.as_ref() else {
            break;
        };
        let Ok(parent) = walker.get_parent(&current) else {
            break;
        };
        current = parent;
    }
    None
}

fn text_child_hit(element: &UIElement, x: i32, y: i32) -> Option<WordHit> {
    let child = element.get_pattern::<UITextChildPattern>().ok()?;
    if let Ok(range) = child.get_text_range() {
        if let Some(hit) = hit_from_text_range(&range, x, y) {
            return Some(hit);
        }
    }
    let container = child.get_text_container().ok()?;
    text_pattern_hit(&container, x, y)
}

fn document_hit(automation: &UIAutomation, window: &UIElement, x: i32, y: i32) -> Option<WordHit> {
    let docs = automation
        .create_matcher()
        .from(window.clone())
        .control_type(ControlType::Document)
        .timeout(0)
        .depth(12)
        .find_all()
        .ok()?;
    for doc in docs {
        if let Some(hit) = text_pattern_hit(&doc, x, y) {
            return Some(hit);
        }
    }
    None
}

fn text_pattern_hit(element: &UIElement, x: i32, y: i32) -> Option<WordHit> {
    let pattern = element.get_pattern::<UITextPattern>().ok()?;
    let range = pattern.get_range_from_point(Point::new(x, y)).ok()?;
    hit_from_text_range(&range, x, y)
}

fn hit_from_text_range(range: &UITextRange, x: i32, y: i32) -> Option<WordHit> {
    let _ = range.expand_to_enclosing_unit(TextUnit::Word);
    let text = range.get_text(-1).ok().unwrap_or_default();
    let word = clean_word(&text)?;
    let Some(bounds) = range_bounds(range).and_then(|bounds| bounds_under_pointer(bounds, &word, x, y))
    else {
        hover_log(format!("词框没盖住光标，丢弃 {word}"));
        return None;
    };
    Some(WordHit {
        word,
        bounds: Some(bounds),
    })
}

fn label_hit(element: &UIElement, x: i32, y: i32) -> Option<WordHit> {
    let raw = element_text(element)?;
    let bounds = loose_bounds(element)?;
    if !bounds.contains(x, y, 1) {
        return None;
    }
    // A sentence-sized name is not a word under the pointer. Guessing a token
    // from it is what popped "clean" while the cursor sat on "Windows".
    let word = clean_word(&raw)?;
    if is_window_class_label(element, &word) {
        hover_log(format!("跳过窗口类名 {word}"));
        return None;
    }
    if bounds.usable().is_none() && !textish(bounds) {
        return None;
    }
    Some(WordHit {
        word: word.clone(),
        bounds: bounds_under_pointer(bounds, &word, x, y).or_else(|| single_word_anchor(&word, x, y)),
    })
}

fn element_text(element: &UIElement) -> Option<String> {
    let mut texts = Vec::new();
    if let Ok(name) = element.get_name() {
        let name = name.trim();
        if !name.is_empty() {
            texts.push(name.to_string());
        }
    }
    if let Ok(pattern) = element.get_pattern::<UIValuePattern>() {
        if let Ok(value) = pattern.get_value() {
            let value = value.trim();
            if !value.is_empty() {
                texts.push(value.to_string());
            }
        }
    }
    let text = texts.into_iter().max_by_key(|item| item.chars().count())?;
    if text.chars().count() > 2000 {
        return None;
    }
    Some(text)
}

fn loose_bounds(element: &UIElement) -> Option<WordBounds> {
    let rect = element.get_bounding_rectangle().ok()?;
    let bounds = WordBounds {
        left: rect.get_left(),
        top: rect.get_top(),
        right: rect.get_right(),
        bottom: rect.get_bottom(),
    };
    if bounds.right <= bounds.left || bounds.bottom <= bounds.top {
        None
    } else {
        Some(bounds)
    }
}

fn textish(bounds: WordBounds) -> bool {
    let width = bounds.right - bounds.left;
    let height = bounds.bottom - bounds.top;
    (24..=1600).contains(&width) && (10..=280).contains(&height)
}

pub(crate) fn clean_word(raw: &str) -> Option<String> {
    let text = raw.trim().trim_matches(|c: char| !is_token_char(c));
    if text.is_empty() || text.chars().any(|c| !is_token_char(c)) {
        return None;
    }
    let letters = text.chars().filter(|c| c.is_ascii_alphabetic()).count();
    if (2..=40).contains(&letters) && text.chars().count() <= 40 {
        Some(text.to_string())
    } else {
        None
    }
}

/// Keep a word only when its own rectangle actually covers the pointer and is
/// about as wide as that word. A line-sized box, or a box sitting on a different
/// word, must not be pinned to the cursor.
fn bounds_under_pointer(bounds: WordBounds, word: &str, x: i32, y: i32) -> Option<WordBounds> {
    let ok = bounds.usable()?;
    if !ok.contains(x, y, 4) {
        return None;
    }
    let width = ok.right - ok.left;
    // A box much wider than the word also covers the next word, so the card
    // stays up after the pointer has already moved on.
    let expected = (word.chars().count() as i32 * 14 + 12).clamp(24, 360);
    if width > expected {
        None
    } else {
        Some(ok)
    }
}

fn single_word_anchor(word: &str, x: i32, y: i32) -> Option<WordBounds> {
    let width = (word.chars().count() as i32 * 12).clamp(28, 240);
    let height = 22;
    let left = x - width / 2;
    WordBounds {
        left,
        top: y - height / 2,
        right: left + width,
        bottom: y - height / 2 + height,
    }
    .usable()
}

pub(crate) fn token_at_point(
    text: &str,
    bounds: WordBounds,
    x: i32,
    y: i32,
) -> Option<(String, WordBounds)> {
    let lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    let height = (bounds.bottom - bounds.top).max(1);
    let rel_y = (y - bounds.top).clamp(0, height - 1);
    let mut line_index = ((rel_y as i64) * (lines.len() as i64) / (height as i64)) as usize;
    if line_index >= lines.len() {
        line_index = lines.len() - 1;
    }
    let line = lines[line_index];
    let line_height = (height / lines.len() as i32).max(1);
    let line_bounds = WordBounds {
        left: bounds.left,
        top: bounds.top + line_index as i32 * line_height,
        right: bounds.right,
        bottom: (bounds.top + (line_index as i32 + 1) * line_height).min(bounds.bottom),
    };
    let (word, start, end) = token_on_line(line, x_index(line, line_bounds, x))?;
    Some((
        word,
        slice_bounds(line_bounds, line.chars().count(), start, end),
    ))
}

fn x_index(line: &str, bounds: WordBounds, x: i32) -> usize {
    let count = line.chars().count().max(1);
    let width = (bounds.right - bounds.left).max(1);
    let rel = (x - bounds.left).clamp(0, width - 1);
    let index = ((rel as i64) * (count as i64) / (width as i64)) as usize;
    index.min(count - 1)
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '\'' || c == '-'
}

fn token_on_line(line: &str, index: usize) -> Option<(String, usize, usize)> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let index = index.min(chars.len() - 1);
    let mut best: Option<(usize, usize, usize)> = None;
    let mut cursor = 0;
    while cursor < chars.len() {
        if !is_token_char(chars[cursor]) {
            cursor += 1;
            continue;
        }
        let start = cursor;
        while cursor < chars.len() && is_token_char(chars[cursor]) {
            cursor += 1;
        }
        let end = cursor;
        let letters = chars[start..end]
            .iter()
            .filter(|c| c.is_ascii_alphabetic())
            .count();
        if letters < 2 {
            continue;
        }
        let distance = if index < start {
            start - index
        } else if index >= end {
            index - (end - 1)
        } else {
            0
        };
        let closer = best.is_none_or(|(_, _, previous)| distance < previous);
        if closer {
            best = Some((start, end, distance));
        }
    }
    let (start, end, _) = best?;
    Some((chars[start..end].iter().collect(), start, end))
}

fn slice_bounds(line: WordBounds, len: usize, start: usize, end: usize) -> WordBounds {
    let len = len.max(1) as i32;
    let width = (line.right - line.left).max(1);
    let left = line.left + width * start as i32 / len;
    let right = (line.left + width * end as i32 / len).max(left + 8);
    WordBounds {
        left,
        top: line.top,
        right,
        bottom: line.bottom.max(line.top + 8),
    }
}

fn range_bounds(range: &UITextRange) -> Option<WordBounds> {
    use windows::Win32::System::Com::SAFEARRAY;
    use windows::Win32::System::Ole::{
        SafeArrayDestroy, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound,
    };

    let raw = unsafe { range.as_ref().GetBoundingRectangles() }.ok()?;
    if raw.is_null() {
        return None;
    }
    let array = raw as usize as *const SAFEARRAY;
    let parsed = (|| {
        let lower = unsafe { SafeArrayGetLBound(array, 1) }.ok()?;
        let upper = unsafe { SafeArrayGetUBound(array, 1) }.ok()?;
        if upper < lower {
            return None;
        }
        let mut values = Vec::with_capacity((upper - lower + 1) as usize);
        for index in lower..=upper {
            let mut value = 0f64;
            unsafe {
                SafeArrayGetElement(array, &index, &mut value as *mut f64 as *mut _).ok()?;
            }
            values.push(value);
        }
        union_word_bounds(&values)
    })();
    unsafe {
        let _ = SafeArrayDestroy(array);
    }
    parsed
}

fn union_word_bounds(values: &[f64]) -> Option<WordBounds> {
    let mut acc: Option<WordBounds> = None;
    for chunk in values.chunks_exact(4) {
        let width = chunk[2].round() as i32;
        let height = chunk[3].round() as i32;
        if width <= 0 || height <= 0 {
            continue;
        }
        let rect = WordBounds {
            left: chunk[0].round() as i32,
            top: chunk[1].round() as i32,
            right: chunk[0].round() as i32 + width,
            bottom: chunk[1].round() as i32 + height,
        };
        acc = Some(match acc {
            Some(prev) => prev.union(rect),
            None => rect,
        });
    }
    acc
}

fn descendant_label_hit(element: &UIElement, x: i32, y: i32) -> Option<WordHit> {
    let bounds = loose_bounds(element)?;
    if bounds.usable().is_none() && !textish(bounds) {
        return None;
    }
    let raw = label_from_element(element)?;
    let word = clean_word(&raw)?;
    if !bounds.contains(x, y, 1) {
        return None;
    }
    Some(WordHit {
        word: word.clone(),
        bounds: bounds_under_pointer(bounds, &word, x, y).or_else(|| single_word_anchor(&word, x, y)),
    })
}

fn label_from_element(element: &UIElement) -> Option<String> {
    if let Ok(name) = element.get_name() {
        if let Some(label) = accepted_control_label(element, &name) {
            return Some(label);
        }
    }
    if let Ok(pattern) = element.get_pattern::<UIValuePattern>() {
        if let Ok(value) = pattern.get_value() {
            if let Some(label) = accepted_control_label(element, &value) {
                return Some(label);
            }
        }
    }
    None
}

fn accepted_control_label(element: &UIElement, raw: &str) -> Option<String> {
    let label = useful_label(raw)?;
    if is_window_class_label(element, &label) {
        hover_log(format!("跳过窗口类名 {label}"));
        return None;
    }
    Some(label)
}

fn named_descendant_at(
    walker: &UITreeWalker,
    element: &UIElement,
    x: i32,
    y: i32,
    depth: u8,
) -> Option<WordHit> {
    if depth > 4 {
        return None;
    }
    let children = walker.get_children(element)?;
    let mut best: Option<(i64, WordHit)> = None;
    for child in children.into_iter().take(80) {
        let Ok(rect) = child.get_bounding_rectangle() else {
            continue;
        };
        if !rect_contains(&rect, x, y) {
            continue;
        }
        let area = rect_area(&rect);
        if let Some(hit) = descendant_label_hit(&child, x, y) {
            if best.as_ref().is_none_or(|(a, _)| area < *a) {
                best = Some((area, hit));
            }
        }
        if let Some(inner) = named_descendant_at(walker, &child, x, y, depth + 1) {
            return Some(inner);
        }
    }
    best.map(|(_, hit)| hit)
}

fn rect_contains(rect: &Rect, x: i32, y: i32) -> bool {
    x >= rect.get_left() && x <= rect.get_right() && y >= rect.get_top() && y <= rect.get_bottom()
}

fn rect_area(rect: &Rect) -> i64 {
    let w = (rect.get_right() - rect.get_left()).max(0) as i64;
    let h = (rect.get_bottom() - rect.get_top()).max(0) as i64;
    w.saturating_mul(h)
}

fn tooltip_label(automation: &UIAutomation) -> Option<String> {
    let tip = automation
        .create_matcher()
        .control_type(ControlType::ToolTip)
        .timeout(0)
        .depth(12)
        .find_first()
        .ok()?;
    label_from_element(&tip)
}

fn nearby_popup_label(automation: &UIAutomation, x: i32, y: i32) -> Option<String> {
    for hwnd in small_windows_near(x, y) {
        let handle = uiautomation::types::Handle::from(hwnd.0 as isize);
        let Ok(el) = automation.element_from_handle(handle) else {
            continue;
        };
        if el.get_process_id().ok() == Some(std::process::id()) {
            continue;
        }
        if let Some(label) = label_from_element(&el) {
            return Some(label);
        }
        if let Ok(walker) = automation.get_control_view_walker() {
            if let Some(children) = walker.get_children(&el) {
                for child in children.into_iter().take(30) {
                    if let Some(label) = label_from_element(&child) {
                        return Some(label);
                    }
                }
            }
        }
    }
    None
}

struct NearSearch {
    x: i32,
    y: i32,
    hwnds: Vec<windows::Win32::Foundation::HWND>,
}

fn small_windows_near(x: i32, y: i32) -> Vec<windows::Win32::Foundation::HWND> {
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::UI::WindowsAndMessaging::EnumWindows;

    let mut search = NearSearch {
        x,
        y,
        hwnds: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_small_windows),
            LPARAM(&mut search as *mut NearSearch as isize),
        );
    }
    search.hwnds
}

unsafe extern "system" fn enum_small_windows(
    hwnd: windows::Win32::Foundation::HWND,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::core::BOOL {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindowVisible};

    let search = unsafe { &mut *(lparam.0 as *mut NearSearch) };
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return true.into();
    }
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rc) }.is_err() {
        return true.into();
    }
    let width = rc.right - rc.left;
    let height = rc.bottom - rc.top;
    if width < 48 || height < 18 || width > 920 || height > 260 {
        return true.into();
    }
    let near = search.x >= rc.left - 48
        && search.x <= rc.right + 48
        && search.y >= rc.top - 96
        && search.y <= rc.bottom + 48;
    if near {
        search.hwnds.push(hwnd);
    }
    true.into()
}

struct PopupSearch {
    x: i32,
    y: i32,
    pid: u32,
    hits: Vec<PopupRect>,
}

/// Tooltips and Explorer file tips are top-level (or owned) popups, often shown
/// a beat after our card, in the same spot under the pointer.
pub(crate) fn nearby_popups(x: i32, y: i32) -> Vec<PopupRect> {
    use windows::Win32::Foundation::{LPARAM, POINT};
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetParent, WindowFromPoint};

    // Resize during a translation calls this many times. A fresh tooltip still
    // shows up on the next dodge, which waits about the same interval.
    static CACHE: Mutex<Option<(Instant, i32, i32, Vec<PopupRect>)>> = Mutex::new(None);
    if let Ok(guard) = CACHE.lock() {
        if let Some((at, cx, cy, hits)) = guard.as_ref() {
            if at.elapsed() < Duration::from_millis(80)
                && (x - cx).abs() <= 24
                && (y - cy).abs() <= 24
            {
                return hits.clone();
            }
        }
    }

    let mut search = PopupSearch {
        x,
        y,
        pid: std::process::id(),
        hits: Vec::new(),
    };
    // A file tip can sit in a child of a generic host. Sampling around the
    // pointer catches that; EnumWindows catches a top-level tip our card covers.
    const OFFSETS: [(i32, i32); 10] = [
        (0, 0),
        (28, 22),
        (72, 18),
        (140, 28),
        (36, 64),
        (24, 110),
        (-64, 24),
        (32, -40),
        (180, 70),
        (90, -28),
    ];
    for (dx, dy) in OFFSETS {
        let mut current = unsafe { WindowFromPoint(POINT { x: x + dx, y: y + dy }) };
        for _ in 0..5 {
            if current.0.is_null() {
                break;
            }
            note_popup(&mut search, current);
            let Ok(parent) = (unsafe { GetParent(current) }) else {
                break;
            };
            if parent.0.is_null() || parent.0 == current.0 {
                break;
            }
            current = parent;
        }
    }
    unsafe {
        let _ = EnumWindows(
            Some(enum_nearby_popups),
            LPARAM(&mut search as *mut PopupSearch as isize),
        );
    }
    if let Some(flyout) = flyout_under_pointer(x, y) {
        search.hits.push(flyout);
    }
    search.hits.sort_by_key(|rect| {
        let cx = (rect.left + rect.right) / 2;
        let cy = (rect.top + rect.bottom) / 2;
        (cx - x).abs() + (cy - y).abs()
    });
    search.hits.dedup();
    search.hits.truncate(6);
    if let Ok(mut guard) = CACHE.lock() {
        *guard = Some((Instant::now(), x, y, search.hits.clone()));
    }
    search.hits
}

unsafe extern "system" fn enum_nearby_popups(
    hwnd: windows::Win32::Foundation::HWND,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::core::BOOL {
    let search = unsafe { &mut *(lparam.0 as *mut PopupSearch) };
    note_popup(search, hwnd);
    true.into()
}

fn note_popup(search: &mut PopupSearch, hwnd: windows::Win32::Foundation::HWND) {
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
        GWL_EXSTYLE,
    };

    if hwnd.0.is_null() || !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 || pid == search.pid {
        return;
    }
    let mut rc = windows::Win32::Foundation::RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rc) }.is_err() {
        return;
    }
    let rect = PopupRect {
        left: rc.left,
        top: rc.top,
        right: rc.right,
        bottom: rc.bottom,
    };
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    let near = search.x >= rect.left.saturating_sub(280)
        && search.x <= rect.right.saturating_add(280)
        && search.y >= rect.top.saturating_sub(200)
        && search.y <= rect.bottom.saturating_add(200);
    if !near {
        return;
    }
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    let class = if len > 0 {
        String::from_utf16_lossy(&buf[..len as usize])
    } else {
        String::new()
    };
    let exstyle = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    if !popup_shape(&class, exstyle, width, height) {
        return;
    }
    let mut flag = 0u32;
    let cloaked = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut flag as *mut u32 as *mut core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        )
    };
    if cloaked.is_ok() && flag != 0 {
        return;
    }
    search.hits.push(rect);
}

fn flyout_under_pointer(x: i32, y: i32) -> Option<PopupRect> {
    let automation = automation()?;
    let element = automation.element_from_point(Point::new(x, y)).ok()?;
    let walker = automation.get_raw_view_walker().ok()?;
    let mut current = element;
    let mut found = None;
    for _ in 0..10 {
        if is_flyout_control(current.get_control_type().ok()) {
            if let Some(bounds) = loose_bounds(&current) {
                let width = bounds.right - bounds.left;
                let height = bounds.bottom - bounds.top;
                if flyout_shape(width, height) {
                    found = Some(PopupRect {
                        left: bounds.left,
                        top: bounds.top,
                        right: bounds.right,
                        bottom: bounds.bottom,
                    });
                }
            }
        }
        match walker.get_parent(&current) {
            Ok(parent) => current = parent,
            Err(_) => break,
        }
    }
    found
}

fn is_flyout_control(kind: Option<ControlType>) -> bool {
    matches!(
        kind,
        Some(
            ControlType::Menu
                | ControlType::MenuBar
                | ControlType::MenuItem
                | ControlType::List
                | ControlType::ListItem
                | ControlType::ComboBox
                | ControlType::Tree
                | ControlType::TreeItem
                | ControlType::ToolBar
        )
    )
}

fn flyout_shape(width: i32, height: i32) -> bool {
    (16..=720).contains(&width) && (12..=520).contains(&height)
}

fn popup_shape(class: &str, exstyle: isize, width: i32, height: i32) -> bool {
    if width < 16 || height < 12 || width > 960 || height > 520 {
        return false;
    }
    let class = class.to_ascii_lowercase();
    let named = class.contains("tooltip")
        || class.contains("popupwindowsitebridge")
        || class.contains("xamlexplorerhost")
        || class.contains("desktopwindowcontentbridge")
        || class == "sysshadow";
    if named {
        return true;
    }
    // Classic tips are topmost tool windows. WinUI flyouts add NOACTIVATE.
    const TOPMOST: isize = 0x0000_0008;
    const TOOL: isize = 0x0000_0080;
    const NOACTIVATE: isize = 0x0800_0000;
    let top = exstyle & TOPMOST != 0;
    let tool = exstyle & TOOL != 0;
    let quiet = exstyle & NOACTIVATE != 0;
    (top && (tool || quiet)) && width <= 720 && height <= 360
}

fn prefer_hover_token(raw: &str) -> String {
    let text = raw.trim().trim_matches('"');
    if text.contains('\\') || text.contains('/') {
        if let Some(name) = text.rsplit(['\\', '/']).next() {
            if name.chars().count() >= 2 {
                return name.to_string();
            }
        }
    }
    text.to_string()
}

fn is_window_class_label(element: &UIElement, word: &str) -> bool {
    if looks_like_window_class(word) {
        return true;
    }
    element.get_classname().ok().is_some_and(|class| {
        !class.is_empty() && class.eq_ignore_ascii_case(word)
    })
}

fn looks_like_window_class(text: &str) -> bool {
    let text = text.trim();
    if text.chars().count() < 8
        || text
            .chars()
            .any(|c| !c.is_ascii_alphanumeric() && c != '_')
    {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    lower.contains("window")
        || lower.contains("widget")
        || lower.contains("mmui")
        || lower.contains("qwindow")
}

fn useful_label(name: &str) -> Option<String> {
    let mut text = name.trim().replace('\u{200b}', "");
    if let Some((first, _)) = text.split_once('\n') {
        text = first.trim().to_string();
    }
    for suffix in [" 文件夹", " Folder", " 文件"] {
        if let Some(stripped) = text.strip_suffix(suffix) {
            text = stripped.trim().to_string();
        }
    }
    let count = text.chars().count();
    if count < 2 || count > 64 {
        return None;
    }
    if NOISE.iter().any(|n| text.eq_ignore_ascii_case(n)) {
        return None;
    }
    if !text.chars().any(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    Some(prefer_hover_token(&text))
}

enum SelectionProbe {
    Hit(String),
    /// The focused control can report a selection, and nothing is selected.
    /// Injecting Ctrl+C here cancels IME composition and eats the next key.
    Empty,
    /// No text pattern, so a copy keystroke is the remaining way to read a drag.
    Missing,
}

pub fn selected_text() -> Option<String> {
    match probe_selection() {
        SelectionProbe::Hit(text) => Some(text),
        SelectionProbe::Empty => None,
        SelectionProbe::Missing => clipboard_selection(),
    }
}

fn probe_selection() -> SelectionProbe {
    let Some(automation) = UIAutomation::new().ok() else {
        return SelectionProbe::Missing;
    };
    let Ok(element) = automation.get_focused_element() else {
        return SelectionProbe::Missing;
    };
    if element.is_password().unwrap_or(false) {
        return SelectionProbe::Empty;
    }
    let entry = control_is_text_entry(element.get_control_type().ok());
    let Ok(pattern) = element.get_pattern::<UITextPattern>() else {
        return if entry {
            SelectionProbe::Empty
        } else {
            SelectionProbe::Missing
        };
    };
    let Ok(ranges) = pattern.get_selection() else {
        return SelectionProbe::Empty;
    };
    let mut acc = String::new();
    for range in ranges {
        if let Ok(text) = range.get_text(-1) {
            acc.push_str(&text);
        }
    }
    match normalize_selection(&acc) {
        Some(text) => SelectionProbe::Hit(text),
        None => SelectionProbe::Empty,
    }
}

fn control_is_text_entry(kind: Option<ControlType>) -> bool {
    matches!(
        kind,
        Some(ControlType::Edit | ControlType::ComboBox | ControlType::Spinner)
    )
}

fn input_under_pointer(automation: &UIAutomation, element: &UIElement) -> bool {
    if control_is_text_entry(element.get_control_type().ok()) {
        return true;
    }
    let Ok(walker) = automation.get_raw_view_walker() else {
        return false;
    };
    let mut current = element.clone();
    for _ in 0..4 {
        let Ok(parent) = walker.get_parent(&current) else {
            return false;
        };
        if control_is_text_entry(parent.get_control_type().ok()) {
            return true;
        }
        current = parent;
    }
    false
}

const CF_UNICODETEXT: u32 = 13;
const MAX_CLIP_BYTES: usize = 32 * 1024 * 1024;

struct ClipSnapshot {
    formats: Vec<(u32, Vec<u8>)>,
    text: Option<String>,
}

struct ClipGuard;

impl ClipGuard {
    fn open() -> Option<Self> {
        for _ in 0..8 {
            if unsafe { OpenClipboard(None).is_ok() } {
                return Some(Self);
            }
            thread::sleep(Duration::from_millis(10));
        }
        None
    }
}

impl Drop for ClipGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// Standard clipboard formats stored in global memory. Bitmap, palette, and metafile
/// handles are not copied; a DIB beside a bitmap still round-trips the picture.
fn is_memory_format(format: u32) -> bool {
    matches!(
        format,
        1 | 4 | 5 | 6 | 7 | 8 | 10 | 11 | 12 | 13 | 15 | 16 | 17
    ) || format >= 0xC000
}

fn decode_utf16_z(data: &[u8]) -> String {
    let units: Vec<u16> = data
        .chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .collect();
    let end = units.iter().position(|unit| *unit == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

fn read_memory_format(format: u32) -> Result<Vec<u8>, ()> {
    let handle = unsafe { GetClipboardData(format) }.map_err(|_| ())?;
    if handle.is_invalid() {
        return Err(());
    }
    let hmem = HGLOBAL(handle.0);
    unsafe {
        let size = GlobalSize(hmem);
        if size == 0 || size > MAX_CLIP_BYTES {
            return Err(());
        }
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            return Err(());
        }
        let bytes = std::slice::from_raw_parts(ptr as *const u8, size).to_vec();
        let _ = GlobalUnlock(hmem);
        Ok(bytes)
    }
}

fn snapshot_clipboard() -> Option<ClipSnapshot> {
    let _guard = ClipGuard::open()?;
    let mut format = 0u32;
    let mut formats = Vec::new();
    let mut skipped = false;
    loop {
        format = unsafe { EnumClipboardFormats(format) };
        if format == 0 {
            break;
        }
        if !is_memory_format(format) {
            skipped = true;
            continue;
        }
        formats.push((format, read_memory_format(format).ok()?));
    }
    if formats.is_empty() && skipped {
        return None;
    }
    let text = if let Some((_, data)) = formats.iter().find(|(fmt, _)| *fmt == CF_UNICODETEXT) {
        let text = decode_utf16_z(data);
        if text.is_empty() { None } else { Some(text) }
    } else {
        read_memory_format(CF_UNICODETEXT).ok().and_then(|data| {
            let text = decode_utf16_z(&data);
            if text.is_empty() { None } else { Some(text) }
        })
    };
    Some(ClipSnapshot { formats, text })
}

fn alloc_global(data: &[u8]) -> Option<HGLOBAL> {
    if data.is_empty() {
        return None;
    }
    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, data.len()).ok()?;
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            let _ = GlobalFree(Some(hmem));
            return None;
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, data.len());
        let _ = GlobalUnlock(hmem);
        Some(hmem)
    }
}

fn free_globals(handles: Vec<HGLOBAL>) {
    for hmem in handles {
        unsafe {
            let _ = GlobalFree(Some(hmem));
        }
    }
}

/// Put the snapshotted formats back. On failure the clipboard is left as-is when it
/// has not been emptied yet, and is never cleared as a fallback.
fn restore_clipboard(formats: &[(u32, Vec<u8>)]) -> bool {
    let Some(_guard) = ClipGuard::open() else {
        return false;
    };
    let mut owned = Vec::with_capacity(formats.len());
    for (format, data) in formats {
        match alloc_global(data) {
            Some(hmem) => owned.push((*format, hmem)),
            None => {
                free_globals(owned.into_iter().map(|(_, hmem)| hmem).collect());
                return false;
            }
        }
    }
    if unsafe { EmptyClipboard().is_err() } {
        free_globals(owned.into_iter().map(|(_, hmem)| hmem).collect());
        return false;
    }
    let mut ok = true;
    for (format, hmem) in owned {
        if unsafe { SetClipboardData(format, Some(HANDLE(hmem.0))) }.is_err() {
            unsafe {
                let _ = GlobalFree(Some(hmem));
            }
            ok = false;
        }
    }
    ok
}

fn read_unicode_text() -> Option<String> {
    let _guard = ClipGuard::open()?;
    let data = read_memory_format(CF_UNICODETEXT).ok()?;
    let text = decode_utf16_z(&data);
    if text.is_empty() { None } else { Some(text) }
}

fn clipboard_selection() -> Option<String> {
    let snapshot = snapshot_clipboard()?;
    if send_copy().is_err() {
        let _ = restore_clipboard(&snapshot.formats);
        return None;
    }
    thread::sleep(Duration::from_millis(80));
    let copied = read_unicode_text();
    let _ = restore_clipboard(&snapshot.formats);
    if copied.as_ref() == snapshot.text.as_ref() {
        return None;
    }
    copied.as_deref().and_then(normalize_selection)
}

fn send_copy() -> Result<(), String> {
    let mut enigo = Enigo::new(&Settings::default()).map_err(|e| e.to_string())?;
    enigo
        .key(Key::Control, Direction::Press)
        .map_err(|e| e.to_string())?;
    enigo
        .key(Key::Unicode('c'), Direction::Click)
        .map_err(|e| e.to_string())?;
    enigo
        .key(Key::Control, Direction::Release)
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn normalize_selection(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.len() < 2 || text.len() > 5000 {
        return None;
    }
    Some(text.to_string())
}

#[cfg(test)]
mod tests {
    use super::WordBounds;

    #[test]
    fn dropdown_sized_lists_count_as_flyouts() {
        use uiautomation::types::ControlType;
        assert!(super::flyout_shape(280, 180));
        assert!(!super::flyout_shape(900, 80));
        assert!(!super::flyout_shape(8, 40));
        assert!(super::is_flyout_control(Some(ControlType::List)));
        assert!(super::is_flyout_control(Some(ControlType::Menu)));
        assert!(!super::is_flyout_control(Some(ControlType::Document)));
        assert!(!super::is_flyout_control(Some(ControlType::Edit)));
    }

    #[test]
    fn tooltip_class_counts_as_a_popup() {
        assert!(super::popup_shape("tooltips_class32", 0, 280, 90));
        assert!(super::popup_shape("Microsoft.UI.Content.PopupWindowSiteBridge", 0, 320, 120));
        assert!(!super::popup_shape("tooltips_class32", 0, 2000, 80));
    }

    #[test]
    fn ordinary_window_is_not_a_popup() {
        assert!(!super::popup_shape("CabinetWClass", 0, 400, 200));
        let topmost_tool = 0x0000_0008 | 0x0000_0080;
        assert!(super::popup_shape("XamlPopup", topmost_tool, 260, 80));
        assert!(!super::popup_shape("XamlPopup", topmost_tool, 900, 200));
    }

    #[test]
    fn rejects_paragraph_sized_bounds() {
        let paragraph = WordBounds {
            left: 0,
            top: 0,
            right: 800,
            bottom: 40,
        };
        assert!(paragraph.usable().is_none());
        let word = WordBounds {
            left: 10,
            top: 10,
            right: 70,
            bottom: 28,
        };
        assert!(word.usable().is_some());
    }

    #[test]
    fn picks_const_on_the_second_code_line() {
        let text = "void f(T&);\nvoid f(const T&);";
        let bounds = WordBounds {
            left: 100,
            top: 100,
            right: 500,
            bottom: 140,
        };
        let (word, _) = super::token_at_point(text, bounds, 320, 128).expect("token");
        assert_eq!(word, "const");
    }

    #[test]
    fn picks_void_when_the_pointer_is_on_the_first_word() {
        let bounds = WordBounds {
            left: 0,
            top: 0,
            right: 340,
            bottom: 20,
        };
        let (word, _) = super::token_at_point("void f(const T&);", bounds, 16, 10).expect("token");
        assert_eq!(word, "void");
    }

    #[test]
    fn rejects_wechat_render_window_class() {
        assert!(super::looks_like_window_class("MMUIRenderSubWindow"));
        assert!(super::looks_like_window_class("Qt51514QWindowIcon"));
        assert!(!super::looks_like_window_class("DeepSeek"));
        assert!(!super::looks_like_window_class("WeChat"));
        assert!(!super::looks_like_window_class("const"));
    }

    #[test]
    fn huge_window_is_not_a_word_label() {
        let window = WordBounds {
            left: 0,
            top: 0,
            right: 1400,
            bottom: 900,
        };
        assert!(window.usable().is_none());
        assert!(!super::textish(window));
        let word = WordBounds {
            left: 10,
            top: 10,
            right: 80,
            bottom: 28,
        };
        assert!(word.usable().is_some() || super::textish(word));
    }

    #[test]
    fn clean_word_keeps_a_hyphenated_word_and_drops_code_fragments() {
        assert_eq!(
            super::clean_word(" danger-full-access ").as_deref(),
            Some("danger-full-access")
        );
        assert!(super::clean_word("T(T&&").is_none());
        assert!(super::clean_word("The user wants clean").is_none());
    }

    #[test]
    fn a_word_box_on_another_word_is_not_under_the_pointer() {
        let clean = WordBounds {
            left: 100,
            top: 40,
            right: 148,
            bottom: 58,
        };
        assert!(super::bounds_under_pointer(clean, "clean", 124, 48).is_some());
        assert!(super::bounds_under_pointer(clean, "clean", 400, 48).is_none());
        let line = WordBounds {
            left: 80,
            top: 40,
            right: 500,
            bottom: 58,
        };
        assert!(super::bounds_under_pointer(line, "clean", 400, 48).is_none());
    }

    #[test]
    fn contains_uses_padding() {
        let word = WordBounds {
            left: 10,
            top: 10,
            right: 40,
            bottom: 24,
        };
        assert!(word.contains(40, 12, 0));
        assert!(!word.contains(44, 12, 0));
        assert!(word.contains(44, 12, 4));
    }

    #[test]
    fn memory_formats_cover_text_dib_and_files_not_bitmaps() {
        assert!(super::is_memory_format(1));
        assert!(super::is_memory_format(8));
        assert!(super::is_memory_format(13));
        assert!(super::is_memory_format(15));
        assert!(super::is_memory_format(0xC000));
        assert!(!super::is_memory_format(2));
        assert!(!super::is_memory_format(3));
        assert!(!super::is_memory_format(9));
        assert!(!super::is_memory_format(14));
    }

    #[test]
    fn unicode_clipboard_text_drops_the_terminator() {
        let mut bytes = Vec::new();
        for unit in "你好".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes.extend_from_slice(&0u16.to_le_bytes());
        assert_eq!(super::decode_utf16_z(&bytes), "你好");
    }

    #[test]
    fn text_entries_are_skipped_and_plain_text_is_not() {
        use uiautomation::types::ControlType;
        assert!(super::control_is_text_entry(Some(ControlType::Edit)));
        assert!(super::control_is_text_entry(Some(ControlType::ComboBox)));
        assert!(super::control_is_text_entry(Some(ControlType::Spinner)));
        assert!(!super::control_is_text_entry(Some(ControlType::Text)));
        assert!(!super::control_is_text_entry(Some(ControlType::Document)));
        assert!(!super::control_is_text_entry(None));
    }
}
