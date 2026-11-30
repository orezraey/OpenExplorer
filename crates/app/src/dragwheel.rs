//! The mouse wheel scrolling a pane while files are dragged over it (Windows).
//!
//! An OLE drag keeps the mouse captured by the program it started in (Explorer, or this app's
//! own drag loop), so Windows sends the wheel there and not to the window under the pointer:
//! over a pane the wheel did nothing. While a drag is over a pane, a low-level mouse hook on a
//! thread of its own takes the wheel turned over this app's windows and hands it to `poll`
//! (`Msg::DragWheel`), which scrolls the list or tree under the drag (`autoscroll::wheel`).
//! Nothing is hooked the rest of the time: the hook starts as a drag moves over a pane and
//! goes as it leaves or drops.

use std::sync::Mutex;
use std::sync::mpsc::{Sender, channel};

use windows_sys::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, GetWindowThreadProcessId, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW,
    PostThreadMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_MOUSE_LL, WM_MOUSEWHEEL, WM_QUIT, WindowFromPoint,
};

use crate::Msg;

/// The hook's thread while a drag is over a pane: its id, to tell it to stop, and its handle.
struct Running {
    thread: u32,
    join: std::thread::JoinHandle<()>,
}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);
/// Where the hook sends the wheel: the app's inbox and what wakes its window.
static TO_UI: Mutex<Option<(Sender<Msg>, rune::Waker)>> = Mutex::new(None);

/// A drag moved over a pane: the wheel is taken from now on, if it isn't already.
pub fn start(outbox: &Sender<Msg>, waker: &rune::Waker) {
    let Ok(mut running) = RUNNING.lock() else { return };
    if running.is_some() {
        return;
    }
    if let Ok(mut to_ui) = TO_UI.lock() {
        *to_ui = Some((outbox.clone(), waker.clone()));
    }
    let (said, id) = channel();
    let join = std::thread::Builder::new().name("drag-wheel".into()).spawn(move || {
        // SAFETY: plain Win32 calls on this thread: `msg` is a live, writable MSG, the hook
        // procedure is a `extern "system"` function that lives for the whole program, and the
        // hook is removed on this same thread before it ends.
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            // The thread's message queue, made before its id is handed out, so a quit posted
            // right away isn't lost.
            PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
            let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(hook), GetModuleHandleW(std::ptr::null()), 0);
            let _ = said.send(GetCurrentThreadId());
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if !hook.is_null() {
                UnhookWindowsHookEx(hook);
            }
        }
    });
    if let Ok(join) = join
        && let Ok(thread) = id.recv()
    {
        *running = Some(Running { thread, join });
    }
}

/// The drag left the pane or dropped there: the wheel goes back to whoever has it.
pub fn stop() {
    let running = RUNNING.lock().ok().and_then(|mut r| r.take());
    if let Some(Running { thread, join }) = running {
        // SAFETY: posts WM_QUIT to the hook's thread, whose queue exists (made before its id).
        unsafe { PostThreadMessageW(thread, WM_QUIT, 0, 0) };
        let _ = join.join();
    }
    if let Ok(mut to_ui) = TO_UI.lock() {
        *to_ui = None;
    }
}

/// The list or tree scrolled under a drag whose pointer may be held still: the pointer moves a
/// point, back and forth from one call to the next. Rune's drop target hears a drag again only
/// when it moves (a still one it skips), and so it finds the folder now under it, lights it and
/// names it under the drag's picture. Only while a drag is over a pane (the hook runs): never
/// outside one, as in the tests.
pub fn nudge() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, SetCursorPos};
    static BACK: AtomicBool = AtomicBool::new(false);
    if !RUNNING.lock().is_ok_and(|running| running.is_some()) {
        return;
    }
    let mut at = POINT { x: 0, y: 0 };
    // SAFETY: plain queries and moves of the pointer; `at` is a live, writable POINT.
    unsafe {
        if GetCursorPos(&mut at) != 0 {
            let dx = if BACK.fetch_xor(true, Ordering::Relaxed) { -1 } else { 1 };
            SetCursorPos(at.x + dx, at.y);
        }
    }
}

/// Whether the window under screen point `pt` is one of this app's.
fn ours(pt: POINT) -> bool {
    // SAFETY: plain queries about a point and the window there; a null window is checked.
    unsafe {
        let window = WindowFromPoint(pt);
        if window.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, &mut pid);
        pid == std::process::id()
    }
}

/// The low-level mouse hook: a wheel turn over this app's windows goes to its inbox and no
/// further, every other event on down the chain.
unsafe extern "system" fn hook(code: i32, kind: WPARAM, data: LPARAM) -> LRESULT {
    if code >= 0 && kind as u32 == WM_MOUSEWHEEL {
        // SAFETY: for `WH_MOUSE_LL` with `code >= 0`, `data` points to a valid MSLLHOOKSTRUCT.
        let info = unsafe { &*(data as *const MSLLHOOKSTRUCT) };
        let to_ui = TO_UI.lock().ok().and_then(|t| t.clone());
        if let Some((outbox, waker)) = to_ui
            && ours(info.pt)
        {
            // The turn: the high word of `mouseData`, 120 a notch, positive away from the user.
            let delta = i32::from((info.mouseData >> 16) as u16 as i16);
            if outbox.send(Msg::DragWheel { delta }).is_ok() {
                waker();
                return 1;
            }
        }
    }
    // SAFETY: hands the event on unchanged to the next hook.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, kind, data) }
}
