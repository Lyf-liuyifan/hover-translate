use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU64, Ordering};
use std::thread;
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use once_cell::sync::OnceCell;
use tauri::{AppHandle, Emitter, Manager};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_CAPITAL, VK_CONTROL, VK_LMENU, VK_LCONTROL, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL,
    VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CallWindowProcW, DefWindowProcW, DispatchMessageW, EnumChildWindows,
    GetAncestor, GetMessageW, GetWindowLongPtrW, IsChild, SetWindowLongPtrW, SetWindowPos,
    SetWindowsHookExW, ShowWindow, TranslateMessage, UnhookWindowsHookEx, GA_ROOT, GWL_EXSTYLE,
    GWLP_WNDPROC, HCBT_ACTIVATE, HCBT_SETFOCUS, HWND_TOPMOST, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
    MA_NOACTIVATE, MSLLHOOKSTRUCT, SW_HIDE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    WH_CBT, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE,
    WM_MOUSEMOVE, WM_SYSKEYDOWN, WS_EX_NOACTIVATE, MSG,
};

use crate::capture;
use crate::engine::{self, AppState};

static SENDER: OnceCell<std::sync::mpsc::Sender<MouseEvt>> = OnceCell::new();
static HOOK: AtomicI32 = AtomicI32::new(0);
static SEEN_MOVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static CURSOR_X: AtomicI32 = AtomicI32::new(0);
static CURSOR_Y: AtomicI32 = AtomicI32::new(0);
static CURSOR_READY: AtomicBool = AtomicBool::new(false);
static CAPTURE_BUSY: AtomicBool = AtomicBool::new(false);
static LAST_KEY_MS: AtomicU64 = AtomicU64::new(0);
static OVERLAY_HWND: AtomicIsize = AtomicIsize::new(0);
static OVERLAY_WNDPROC: AtomicIsize = AtomicIsize::new(0);
static CBT_HOOK: AtomicIsize = AtomicIsize::new(0);
const TYPE_QUIET_MS: u64 = 800;

struct Inflight {
    gen: u64,
    origin: (i32, i32),
    rx: mpsc::Receiver<Option<capture::WordHit>>,
}

#[derive(Clone, Copy)]
enum MouseKind {
    Move,
    Down,
    Up,
}

#[derive(Clone, Copy)]
struct MouseEvt {
    kind: MouseKind,
    x: i32,
    y: i32,
}

pub fn start(app: AppHandle, state: Arc<AppState>) {
    let (tx, rx) = mpsc::channel::<MouseEvt>();
    let _ = SENDER.set(tx);

    std::thread::Builder::new()
        .name("mouse-hook".into())
        .spawn(|| unsafe { run_hook_loop() })
        .expect("mouse hook thread");

    std::thread::Builder::new()
        .name("capture-loop".into())
        .spawn(move || run_capture_loop(app, state, rx))
        .expect("capture loop thread");
}

unsafe fn run_hook_loop() {
    let keyboard = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_proc), None, 0) {
        Ok(hook) => {
            capture::hover_log("键盘钩子安装成功");
            Some(hook)
        }
        Err(err) => {
            capture::hover_log(format!("键盘钩子安装失败: {err}"));
            None
        }
    };
    match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0) {
        Ok(h) => {
            capture::hover_log("鼠标钩子安装成功");
            HOOK.store(h.0 as i32, Ordering::SeqCst);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).into() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = UnhookWindowsHookEx(h);
        }
        Err(err) => capture::hover_log(format!("鼠标钩子安装失败: {err}")),
    }
    if let Some(keyboard) = keyboard {
        let _ = UnhookWindowsHookEx(keyboard);
    }
}

unsafe extern "system" fn key_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let down = wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN;
        if down && !info.flags.contains(LLKHF_INJECTED) && !is_modifier(info.vkCode) {
            LAST_KEY_MS.store(mono_ms(), Ordering::Relaxed);
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

fn is_modifier(vk: u32) -> bool {
    matches!(
        VIRTUAL_KEY(vk as u16),
        VK_SHIFT
            | VK_CONTROL
            | VK_MENU
            | VK_LWIN
            | VK_RWIN
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_LMENU
            | VK_RMENU
            | VK_CAPITAL
    )
}

fn mono_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn within_typing_quiet(last_ms: u64, now_ms: u64) -> bool {
    last_ms != 0 && now_ms.saturating_sub(last_ms) < TYPE_QUIET_MS
}

fn typing_recently() -> bool {
    within_typing_quiet(LAST_KEY_MS.load(Ordering::Relaxed), mono_ms())
}

fn native_hwnd(win: &tauri::WebviewWindow) -> Option<HWND> {
    let foreign = win.hwnd().ok()?;
    Some(HWND(foreign.0))
}

pub fn watch_overlay(win: &tauri::WebviewWindow) {
    if let Some(hwnd) = native_hwnd(win) {
        OVERLAY_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
        quiet_overlay(hwnd);
        install_cbt_hook();
    }
}

/// Showing the card with SW_SHOW, or giving it back the previous window with
/// SetForegroundWindow, both look like a click-outside to open menus.
pub fn show_overlay_window(win: &tauri::WebviewWindow) {
    let Some(hwnd) = native_hwnd(win) else {
        let _ = win.show();
        return;
    };
    OVERLAY_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

fn quiet_overlay(hwnd: HWND) {
    apply_noactivate(hwnd);
    unsafe {
        let _ = EnumChildWindows(Some(hwnd), Some(child_noactivate), LPARAM(0));
    }
    if OVERLAY_WNDPROC.load(Ordering::Relaxed) != 0 {
        return;
    }
    unsafe {
        let prev = SetWindowLongPtrW(
            hwnd,
            GWLP_WNDPROC,
            overlay_wndproc as *const () as isize,
        );
        if prev != 0 {
            OVERLAY_WNDPROC.store(prev, Ordering::Relaxed);
        }
    }
}

unsafe extern "system" fn child_noactivate(hwnd: HWND, _: LPARAM) -> windows::core::BOOL {
    apply_noactivate(hwnd);
    true.into()
}

fn apply_noactivate(hwnd: HWND) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let next = ex | WS_EX_NOACTIVATE.0 as isize;
        if next != ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
        }
    }
}

unsafe extern "system" fn overlay_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    let orig = OVERLAY_WNDPROC.load(Ordering::Relaxed);
    if orig == 0 {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let prev: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
        std::mem::transmute(orig);
    CallWindowProcW(Some(prev), hwnd, msg, wparam, lparam)
}

fn install_cbt_hook() {
    if CBT_HOOK.load(Ordering::Relaxed) != 0 {
        return;
    }
    unsafe {
        match SetWindowsHookExW(WH_CBT, Some(cbt_proc), None, GetCurrentThreadId()) {
            Ok(hook) => CBT_HOOK.store(hook.0 as isize, Ordering::Relaxed),
            Err(err) => capture::hover_log(format!("焦点钩子安装失败: {err}")),
        }
    }
}

unsafe extern "system" fn cbt_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if cbt_blocks_overlay_focus(code) {
        let hwnd = HWND(wparam.0 as *mut core::ffi::c_void);
        if is_overlay_tree(hwnd) {
            return LRESULT(1);
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

fn cbt_blocks_overlay_focus(code: i32) -> bool {
    code == HCBT_ACTIVATE as i32 || code == HCBT_SETFOCUS as i32
}

fn is_overlay_tree(hwnd: HWND) -> bool {
    let raw = OVERLAY_HWND.load(Ordering::Relaxed);
    if raw == 0 || hwnd.0.is_null() {
        return false;
    }
    let overlay = HWND(raw as *mut core::ffi::c_void);
    if hwnd == overlay {
        return true;
    }
    unsafe { IsChild(overlay, hwnd).as_bool() || GetAncestor(hwnd, GA_ROOT) == overlay }
}

fn hide_overlay_quiet(win: &tauri::WebviewWindow) {
    if let Some(hwnd) = native_hwnd(win) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
    let _ = win.hide();
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        if let Some(tx) = SENDER.get() {
            let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
            CURSOR_X.store(info.pt.x, Ordering::Relaxed);
            CURSOR_Y.store(info.pt.y, Ordering::Relaxed);
            CURSOR_READY.store(true, Ordering::Relaxed);
            let kind = match wparam.0 as u32 {
                WM_MOUSEMOVE => Some(MouseKind::Move),
                WM_LBUTTONDOWN => Some(MouseKind::Down),
                WM_LBUTTONUP => Some(MouseKind::Up),
                _ => None,
            };
            if let Some(kind) = kind {
                let _ = tx.send(MouseEvt {
                    kind,
                    x: info.pt.x,
                    y: info.pt.y,
                });
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

const BRIDGE_MS: u64 = 80;
const CARD_PAD: i32 = 36;
const WORD_PAD: i32 = 4;
const MOVE_PX: i32 = 5;

/// True once the pointer has left `from` by more than the jitter allowance.
/// Compare against the last settled point, not the previous mouse event:
/// a slow slide is a stream of 1px moves, and the live cursor is copied in
/// before those events, so per-event deltas stay under the allowance and a
/// dwell that already gave up (a number, CJK) never starts again.
fn shifted(from: (i32, i32), to: (i32, i32)) -> bool {
    (to.0 - from.0).abs() > MOVE_PX || (to.1 - from.1).abs() > MOVE_PX
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeaveDecision {
    Stay,
    Hide,
    CheckWord,
    Bridge,
}

fn decide_leave(
    bounds: Option<capture::WordBounds>,
    anchor: (i32, i32),
    pos: (i32, i32),
    near_card: bool,
) -> LeaveDecision {
    if let Some(bounds) = bounds {
        if bounds.contains(pos.0, pos.1, WORD_PAD) {
            return LeaveDecision::Stay;
        }
        // Still on this text line means the pointer moved to another word.
        // Hide now. Bridging is only for the short move down onto the card.
        let on_line = pos.1 >= bounds.top.saturating_sub(WORD_PAD)
            && pos.1 <= bounds.bottom.saturating_add(WORD_PAD);
        if on_line || !near_card {
            return LeaveDecision::Hide;
        }
        return LeaveDecision::Bridge;
    }
    let dx = (pos.0 - anchor.0).abs();
    let dy = (pos.1 - anchor.1).abs();
    if dx <= 4 && dy <= 4 {
        return LeaveDecision::Stay;
    }
    if near_card {
        return LeaveDecision::Bridge;
    }
    if dy >= 18 {
        return LeaveDecision::Hide;
    }
    LeaveDecision::CheckWord
}

#[cfg(test)]
const FOLLOW_X: i32 = 220;
#[cfg(test)]
const FOLLOW_Y: i32 = 96;

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HitKind {
    None,
    SameOnWord,
    OtherOnWord,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeaveAction {
    Stay,
    Hide,
    Wait,
}

/// The card stays only while the pointer is on this word, on the card, or for the
/// short crossing onto the card. Sliding onto another word closes it; that word
/// has to dwell on its own. Empty space closes it now, without waiting on screen OCR.
#[cfg(test)]
fn follow_or_hide(
    decision: LeaveDecision,
    _near_word: bool,
    hit: HitKind,
    bridge_expired: bool,
    empty_expired: bool,
) -> LeaveAction {
    match decision {
        LeaveDecision::Stay => LeaveAction::Stay,
        LeaveDecision::Hide => LeaveAction::Hide,
        LeaveDecision::Bridge if !bridge_expired => LeaveAction::Wait,
        LeaveDecision::Bridge => match hit {
            HitKind::SameOnWord => LeaveAction::Stay,
            _ => LeaveAction::Hide,
        },
        LeaveDecision::CheckWord => match hit {
            HitKind::SameOnWord => LeaveAction::Stay,
            HitKind::None if !empty_expired => LeaveAction::Wait,
            _ => LeaveAction::Hide,
        },
    }
}

#[cfg(test)]
fn within_follow_range(dx: i32, dy: i32) -> bool {
    dx <= FOLLOW_X && dy <= FOLLOW_Y
}

#[cfg(test)]
fn distance_outside_word(bounds: Option<capture::WordBounds>, anchor: (i32, i32), pos: (i32, i32)) -> (i32, i32) {
    if let Some(bounds) = bounds {
        let dx = if pos.0 < bounds.left {
            bounds.left - pos.0
        } else if pos.0 > bounds.right {
            pos.0 - bounds.right
        } else {
            0
        };
        let dy = if pos.1 < bounds.top {
            bounds.top - pos.1
        } else if pos.1 > bounds.bottom {
            pos.1 - bounds.bottom
        } else {
            0
        };
        return (dx, dy);
    }
    ((pos.0 - anchor.0).abs(), (pos.1 - anchor.1).abs())
}

fn covering_bounds(bounds: Option<capture::WordBounds>, pos: (i32, i32)) -> Option<capture::WordBounds> {
    if let Some(bounds) = bounds {
        if bounds.contains(pos.0, pos.1, WORD_PAD) {
            return Some(bounds);
        }
    }
    capture::WordBounds {
        left: pos.0 - 14,
        top: pos.1 - 10,
        right: pos.0 + 14,
        bottom: pos.1 + 10,
    }
    .usable()
}

fn live_cursor() -> Option<(i32, i32)> {
    if !CURSOR_READY.load(Ordering::Relaxed) {
        return None;
    }
    Some((
        CURSOR_X.load(Ordering::Relaxed),
        CURSOR_Y.load(Ordering::Relaxed),
    ))
}

struct HoverTrack {
    pos: (i32, i32),
    /// Where the pointer last counted as still. Movement is measured from here.
    settled: (i32, i32),
    down_pos: Option<(i32, i32)>,
    hover_due: Option<Instant>,
    last_word: String,
    anchor: Option<(i32, i32)>,
    bounds: Option<capture::WordBounds>,
    miss_retries: u8,
    bridge_until: Option<Instant>,
    capture_gen: u64,
    inflight: Option<Inflight>,
    popup_check: Option<Instant>,
}

impl HoverTrack {
    fn clear_word(&mut self) {
        self.last_word.clear();
        self.anchor = None;
        self.bounds = None;
        self.bridge_until = None;
    }

    fn cancel_capture(&mut self) {
        self.capture_gen = self.capture_gen.wrapping_add(1);
        self.inflight = None;
    }

    fn dismiss(&mut self, app: &AppHandle, state: &AppState) {
        if state.pinned.load(Ordering::SeqCst) {
            return;
        }
        engine::hide(app, state);
        self.cancel_capture();
        self.clear_word();
        // The dwell timer may already be due from sitting on the card.
        // Arm a fresh one so leaving does not immediately OCR the empty spot.
        let pending = self.hover_due.is_some_and(|due| Instant::now() < due);
        if !pending {
            let delay = state.settings.lock().unwrap().hover_delay_ms;
            self.hover_due = Some(Instant::now() + Duration::from_millis(delay));
        }
    }

    fn apply_event(&mut self, app: &AppHandle, state: &Arc<AppState>, evt: MouseEvt) {
        state.last_cursor.store_xy(evt.x, evt.y);
        match evt.kind {
            MouseKind::Move => {
                if !SEEN_MOVE.swap(true, Ordering::Relaxed) {
                    capture::hover_log(format!("收到鼠标移动 ({},{})", evt.x, evt.y));
                }
                self.pos = (evt.x, evt.y);
            }
            MouseKind::Down => {
                self.down_pos = Some((evt.x, evt.y));
                self.pos = (evt.x, evt.y);
                self.hover_due = None;
            }
            MouseKind::Up => {
                self.pos = (evt.x, evt.y);
                let dragged = self
                    .down_pos
                    .map(|(x, y)| (evt.x - x).abs() > 12 || (evt.y - y).abs() > 12)
                    .unwrap_or(false);
                self.down_pos = None;
                self.hover_due = None;
                // A mouse-up while keys are still landing is a caret move.
                // Reading it with Ctrl+C cancels IME composition.
                if dragged {
                    if !typing_recently() {
                        let selection_on = state.settings.lock().unwrap().selection_enabled
                            && !state.paused.load(Ordering::SeqCst);
                        if selection_on {
                            if let Some(text) = capture::selected_text() {
                                self.clear_word();
                                if let Some(word) =
                                    engine::show_selection(app, state, text, evt.x, evt.y)
                                {
                                    self.last_word = word;
                                    self.anchor = Some((evt.x, evt.y));
                                }
                            }
                        }
                    }
                } else if !pointer_on_overlay(state, evt.x, evt.y)
                    && !state.pinned.load(Ordering::SeqCst)
                {
                    self.dismiss(app, state);
                }
            }
        }
    }

    fn sync_live_pos(&mut self) {
        if let Some(pos) = live_cursor() {
            self.pos = pos;
        }
    }

    fn note_motion(&mut self, state: &AppState) {
        if !SEEN_MOVE.load(Ordering::Relaxed) {
            return;
        }
        if self.down_pos.is_some() {
            self.settled = self.pos;
            return;
        }
        if !shifted(self.settled, self.pos) {
            return;
        }
        let delay = state.settings.lock().unwrap().hover_delay_ms;
        self.hover_due = Some(Instant::now() + Duration::from_millis(delay));
        self.miss_retries = 0;
        self.settled = self.pos;
    }

    fn bridge_due(&self) -> bool {
        self.bridge_until
            .is_some_and(|until| Instant::now() >= until)
    }

    fn dismiss_if_left(&mut self, app: &AppHandle, state: &Arc<AppState>) {
        self.sync_live_pos();
        if self.last_word.is_empty() || pointer_on_overlay(state, self.pos.0, self.pos.1) {
            if pointer_on_overlay(state, self.pos.0, self.pos.1) {
                self.bridge_until = None;
            }
            return;
        }
        let Some(anchor) = self.anchor else {
            return;
        };
        let near = near_overlay(state, self.pos.0, self.pos.1);
        match decide_leave(self.bounds, anchor, self.pos, near) {
            LeaveDecision::Stay => {
                self.bridge_until = None;
            }
            LeaveDecision::Bridge => {
                if self.bridge_until.is_none() {
                    self.bridge_until = Some(Instant::now() + Duration::from_millis(BRIDGE_MS));
                }
                if self.bridge_due() {
                    capture::hover_log(format!("离开词区 ({},{})", self.pos.0, self.pos.1));
                    self.dismiss(app, state);
                }
            }
            LeaveDecision::Hide | LeaveDecision::CheckWord => {
                capture::hover_log(format!("离开词区 ({},{})", self.pos.0, self.pos.1));
                self.dismiss(app, state);
            }
        }
    }

    fn adopt_word(
        &mut self,
        app: &AppHandle,
        state: &Arc<AppState>,
        hit: capture::WordHit,
        announce: Option<&str>,
    ) {
        self.anchor = Some(self.pos);
        self.bounds = covering_bounds(hit.bounds, self.pos);
        self.miss_retries = 0;
        self.bridge_until = None;
        self.settled = self.pos;
        self.hover_due = None;
        let Some(label) = announce else {
            return;
        };
        capture::hover_log(format!("{label} {}", hit.word));
        self.last_word = hit.word.clone();
        engine::show_hover(app, state, hit.word, self.pos.0, self.pos.1);
    }

    fn dodge_popups(&mut self, app: &AppHandle, state: &AppState) {
        let now = Instant::now();
        if self
            .popup_check
            .is_some_and(|at| now.duration_since(at) < Duration::from_millis(120))
        {
            return;
        }
        self.popup_check = Some(now);
        if state.overlay_rect.lock().unwrap().is_none() {
            return;
        }
        engine::shift_away_from_popups(app, state);
    }

    fn show_if_due(&mut self, _app: &AppHandle, state: &Arc<AppState>) {
        if self.inflight.is_some() {
            return;
        }
        if !self.last_word.is_empty()
            && self
                .bounds
                .is_some_and(|bounds| bounds.contains(self.pos.0, self.pos.1, WORD_PAD))
        {
            self.hover_due = None;
            return;
        }
        let Some(due) = self.hover_due else {
            return;
        };
        if Instant::now() < due {
            return;
        }
        if state.paused.load(Ordering::SeqCst) {
            self.hover_due = None;
            return;
        }
        let settings = state.settings.lock().unwrap().clone();
        if !settings.hover_enabled {
            capture::hover_log("悬浮翻译已关闭");
            self.hover_due = None;
            return;
        }
        // A resting cursor must not pop a card while keys are still landing.
        if typing_recently() {
            return;
        }
        self.sync_live_pos();
        let (x, y) = self.pos;
        if self.spawn_capture(x, y) {
            self.hover_due = None;
        }
    }

    fn spawn_capture(&mut self, x: i32, y: i32) -> bool {
        if CAPTURE_BUSY.swap(true, Ordering::SeqCst) {
            return false;
        }
        let (tx, rx) = mpsc::channel();
        let gen = self.capture_gen;
        self.inflight = Some(Inflight {
            gen,
            origin: (x, y),
            rx,
        });
        capture::hover_log(format!("停留到期，开始取词 ({x},{y})"));
        thread::spawn(move || {
            let started = Instant::now();
            let hit = capture_word(x, y);
            capture::hover_log(format!(
                "取词结束 {}ms ({x},{y})",
                started.elapsed().as_millis()
            ));
            let _ = tx.send(hit);
            CAPTURE_BUSY.store(false, Ordering::SeqCst);
        });
        true
    }

    fn poll_capture(&mut self, app: &AppHandle, state: &Arc<AppState>) {
        let Some(job) = self.inflight.as_ref() else {
            return;
        };
        let hit = match job.rx.try_recv() {
            Ok(hit) => hit,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => None,
        };
        let Inflight { gen, origin, .. } = self.inflight.take().unwrap();
        if gen != self.capture_gen || state.paused.load(Ordering::SeqCst) {
            return;
        }
        let delay = state.settings.lock().unwrap().hover_delay_ms;
        if typing_recently() {
            capture::hover_log("正在输入，先不弹出");
            self.hover_due = Some(Instant::now() + Duration::from_millis(delay));
            return;
        }
        self.sync_live_pos();
        match hit {
            Some(hit) => {
                if !hit_under_pointer(&hit, origin, self.pos) {
                    capture::hover_log(format!("光标不在 {} 上，不弹出", hit.word));
                    self.hover_due = Some(Instant::now() + Duration::from_millis(delay));
                    return;
                }
                let announce = if hit.word.eq_ignore_ascii_case(&self.last_word) {
                    capture::hover_log(format!("仍是 {}，不重复弹出", hit.word));
                    None
                } else {
                    Some("弹出")
                };
                self.adopt_word(app, state, hit, announce);
            }
            None if self.miss_retries < 3 => {
                self.miss_retries += 1;
                capture::hover_log(format!("没取到词，第 {} 次再试", self.miss_retries));
                self.hover_due = Some(Instant::now() + Duration::from_millis(80));
            }
            None => {
                capture::hover_log(format!(
                    "没取到词，停止重试 ({},{})",
                    origin.0, origin.1
                ));
                // Anchor here, not at the live cursor. If the pointer already
                // slid off this spot, note_motion starts a new dwell.
                self.settled = origin;
                self.hover_due = None;
            }
        }
    }
}

fn capture_word(x: i32, y: i32) -> Option<capture::WordHit> {
    capture_word_mode(x, y, true)
}

fn capture_word_mode(x: i32, y: i32, allow_ocr: bool) -> Option<capture::WordHit> {
    let read: fn(i32, i32) -> Option<capture::WordHit> = if allow_ocr {
        capture::word_hit
    } else {
        capture::word_hit_fast
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read(x, y))) {
        Ok(hit) => hit,
        Err(payload) => {
            capture::hover_log(format!("取词崩溃 ({x},{y}): {}", panic_message(&payload)));
            None
        }
    }
}

fn hit_under_pointer(hit: &capture::WordHit, origin: (i32, i32), pointer: (i32, i32)) -> bool {
    let Some(bounds) = hit.bounds else {
        return false;
    };
    if bounds.contains(pointer.0, pointer.1, WORD_PAD) {
        return true;
    }
    bounds.contains(origin.0, origin.1, WORD_PAD)
        && (pointer.0 - origin.0).abs() <= 16
        && (pointer.1 - origin.1).abs() <= 16
}

fn panic_message(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(msg) = payload.downcast_ref::<&str>() {
        return (*msg).to_string();
    }
    if let Some(msg) = payload.downcast_ref::<String>() {
        return msg.clone();
    }
    "未知错误".into()
}

fn pointer_on_overlay(state: &AppState, x: i32, y: i32) -> bool {
    let rect = state.overlay_rect.lock().unwrap();
    let Some(rect) = *rect else {
        return false;
    };
    x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom
}

fn near_overlay(state: &AppState, x: i32, y: i32) -> bool {
    let rect = state.overlay_rect.lock().unwrap();
    let Some(rect) = *rect else {
        return false;
    };
    x >= rect.left - CARD_PAD
        && x <= rect.right + CARD_PAD
        && y >= rect.top - CARD_PAD
        && y <= rect.bottom + CARD_PAD
}

fn run_capture_loop(app: AppHandle, state: Arc<AppState>, rx: mpsc::Receiver<MouseEvt>) {
    let mut track = HoverTrack {
        pos: (0, 0),
        settled: (0, 0),
        down_pos: None,
        hover_due: None,
        last_word: String::new(),
        anchor: None,
        bounds: None,
        miss_retries: 0,
        bridge_until: None,
        capture_gen: 0,
        inflight: None,
        popup_check: None,
    };

    loop {
        match rx.recv_timeout(Duration::from_millis(16)) {
            Ok(first) => {
                track.apply_event(&app, &state, first);
                loop {
                    match rx.try_recv() {
                        Ok(evt) => track.apply_event(&app, &state, evt),
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => return,
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        track.sync_live_pos();
        track.poll_capture(&app, &state);
        track.note_motion(&state);
        let on_card = pointer_on_overlay(&state, track.pos.0, track.pos.1);
        if !state.pinned.load(Ordering::SeqCst) {
            track.dismiss_if_left(&app, &state);
        }
        // A system tip often shows after the card, in the same corner. Don't
        // yank the card once the pointer is already on it, or the card hides.
        if !on_card {
            track.dodge_popups(&app, &state);
        }
        if state.pinned.load(Ordering::SeqCst) || on_card {
            if track.hover_due.is_some() {
                capture::hover_log(format!(
                    "先不取词 pinned={} card_hover={}",
                    state.pinned.load(Ordering::SeqCst),
                    on_card
                ));
            }
            continue;
        }
        track.show_if_due(&app, &state);
    }
}

pub struct CursorPos {
    inner: Mutex<(i32, i32)>,
}

impl CursorPos {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new((0, 0)),
        }
    }

    pub fn store_xy(&self, x: i32, y: i32) {
        *self.inner.lock().unwrap() = (x, y);
    }

    pub fn get(&self) -> (i32, i32) {
        *self.inner.lock().unwrap()
    }
}

pub fn hide_overlay_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("overlay") {
        hide_overlay_quiet(&win);
    }
}

pub fn emit_bubble(app: &AppHandle, payload: crate::types::BubblePayload) {
    let _ = app.emit("bubble", payload);
}

#[cfg(test)]
mod tests {
    use super::{
        cbt_blocks_overlay_focus, decide_leave, distance_outside_word, follow_or_hide,
        hit_under_pointer, is_modifier, shifted, within_follow_range, within_typing_quiet, HitKind,
        LeaveAction, LeaveDecision,
    };
    use windows::Win32::UI::WindowsAndMessaging::{HCBT_ACTIVATE, HCBT_CREATEWND, HCBT_SETFOCUS};
    use crate::capture::WordBounds;

    fn word_box() -> WordBounds {
        WordBounds {
            left: 100,
            top: 100,
            right: 160,
            bottom: 118,
        }
    }

    #[test]
    fn overlay_focus_hook_only_blocks_activate_and_setfocus() {
        assert!(cbt_blocks_overlay_focus(HCBT_ACTIVATE as i32));
        assert!(cbt_blocks_overlay_focus(HCBT_SETFOCUS as i32));
        assert!(!cbt_blocks_overlay_focus(HCBT_CREATEWND as i32));
    }

    #[test]
    fn typing_quiet_holds_until_keys_have_settled() {
        assert!(!within_typing_quiet(0, 1_000));
        assert!(within_typing_quiet(1_000, 1_200));
        assert!(within_typing_quiet(1_000, 1_700));
        assert!(!within_typing_quiet(1_000, 1_800));
        assert!(is_modifier(0x10));
        assert!(is_modifier(0x11));
        assert!(!is_modifier(0x41));
    }

    #[test]
    fn jitter_on_the_same_glyph_does_not_count_as_a_move() {
        let on_number = (1214, 1018);
        assert!(!shifted(on_number, (1216, 1020)));
        assert!(!shifted(on_number, (1209, 1018)));
        assert!(shifted(on_number, (1208, 1018)));
    }

    #[test]
    fn slow_slide_off_a_number_still_reaches_the_next_word() {
        let mut settled = (1214, 1018);
        let mut armed = false;
        let mut x = settled.0;
        while x > 1050 {
            x -= 1;
            if shifted(settled, (x, 1018)) {
                armed = true;
                settled = (x, 1018);
            }
        }
        assert!(armed);
        assert!(settled.0 < 1100);
    }

    #[test]
    fn hides_as_soon_as_pointer_leaves_word_box() {
        let bounds = word_box();
        assert_eq!(
            decide_leave(Some(bounds), (120, 108), (120, 108), false),
            LeaveDecision::Stay
        );
        assert_eq!(
            decide_leave(Some(bounds), (120, 108), (180, 108), false),
            LeaveDecision::Hide
        );
        assert_eq!(
            decide_leave(Some(bounds), (120, 108), (180, 108), true),
            LeaveDecision::Hide
        );
    }

    #[test]
    fn keeps_a_short_path_onto_the_card() {
        assert_eq!(
            decide_leave(Some(word_box()), (120, 108), (180, 130), true),
            LeaveDecision::Bridge
        );
    }

    #[test]
    fn leaves_the_line_without_a_word_box() {
        assert_eq!(
            decide_leave(None, (50, 50), (52, 51), false),
            LeaveDecision::Stay
        );
        assert_eq!(
            decide_leave(None, (50, 50), (50, 70), false),
            LeaveDecision::Hide
        );
        assert_eq!(
            decide_leave(None, (50, 50), (80, 50), false),
            LeaveDecision::CheckWord
        );
    }

    #[test]
    fn another_word_closes_the_card_instead_of_following_it() {
        assert_eq!(
            follow_or_hide(
                LeaveDecision::Hide,
                true,
                HitKind::OtherOnWord,
                false,
                false
            ),
            LeaveAction::Hide
        );
        assert_eq!(
            follow_or_hide(
                LeaveDecision::CheckWord,
                true,
                HitKind::OtherOnWord,
                true,
                true
            ),
            LeaveAction::Hide
        );
        assert_eq!(
            follow_or_hide(LeaveDecision::CheckWord, true, HitKind::SameOnWord, true, true),
            LeaveAction::Stay
        );
    }

    #[test]
    fn empty_space_hides_even_while_still_near_the_word() {
        assert_eq!(
            follow_or_hide(LeaveDecision::Hide, true, HitKind::None, false, false),
            LeaveAction::Hide
        );
        assert_eq!(
            follow_or_hide(LeaveDecision::Hide, false, HitKind::OtherOnWord, false, false),
            LeaveAction::Hide
        );
    }

    #[test]
    fn crossing_onto_the_card_waits_then_hides() {
        assert_eq!(
            follow_or_hide(LeaveDecision::Bridge, true, HitKind::None, false, false),
            LeaveAction::Wait
        );
        assert_eq!(
            follow_or_hide(LeaveDecision::Bridge, true, HitKind::None, true, true),
            LeaveAction::Hide
        );
        assert_eq!(
            follow_or_hide(LeaveDecision::CheckWord, true, HitKind::None, false, false),
            LeaveAction::Wait
        );
        assert_eq!(
            follow_or_hide(LeaveDecision::CheckWord, true, HitKind::None, false, true),
            LeaveAction::Hide
        );
    }

    #[test]
    fn follow_range_reaches_the_next_word_but_not_another_window() {
        assert!(within_follow_range(80, 12));
        assert!(within_follow_range(40, 70));
        assert!(!within_follow_range(400, 300));
        let bounds = word_box();
        assert_eq!(distance_outside_word(Some(bounds), (120, 108), (130, 108)), (0, 0));
        assert_eq!(distance_outside_word(Some(bounds), (120, 108), (200, 108)), (40, 0));
    }

    #[test]
    fn pointer_that_already_left_does_not_count_as_still_on_the_word() {
        let bounds = word_box();
        let on_word = crate::capture::WordHit {
            word: "run".into(),
            bounds: Some(bounds),
        };
        assert!(hit_under_pointer(&on_word, (120, 108), (130, 108)));
        assert!(hit_under_pointer(&on_word, (110, 108), (150, 108)));
        assert!(!hit_under_pointer(&on_word, (120, 108), (240, 108)));
        let unplaced = crate::capture::WordHit {
            word: "run".into(),
            bounds: None,
        };
        assert!(!hit_under_pointer(&unplaced, (50, 50), (60, 54)));
    }
}
