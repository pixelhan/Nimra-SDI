use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::Serialize;
use tauri::{AppHandle, Emitter};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetAncestor, GetClassNameW, GetForegroundWindow, GetMessageW, GetWindowPlacement,
    GetWindowTextW, GetWindowThreadProcessId, IsWindow, SetWindowPlacement, SetWindowPos, TranslateMessage,
    EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART, GA_ROOT, HWND_NOTOPMOST, HWND_TOPMOST, MSG,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WINDOWPLACEMENT, WINEVENT_OUTOFCONTEXT,
};

static APP: OnceLock<AppHandle> = OnceLock::new();
static PINNED: Mutex<Vec<isize>> = Mutex::new(Vec::new());
static DRAG_START: Mutex<Option<(isize, [u8; std::mem::size_of::<WINDOWPLACEMENT>()])>> = Mutex::new(None);
pub static DRAGGING: AtomicIsize = AtomicIsize::new(0);
pub static CURSOR_IN_NOTCH: AtomicBool = AtomicBool::new(false);

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PinnedWindow {
    pub id: isize,
    pub title: String,
    pub app: String,
}

fn hwnd(id: isize) -> HWND {
    HWND(id as *mut core::ffi::c_void)
}

fn title(h: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(h, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

fn class(h: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

fn pinnable(h: HWND) -> bool {
    if h.0.is_null() || !unsafe { IsWindow(Some(h)) }.as_bool() {
        return false;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    if pid == std::process::id() {
        return false;
    }
    !matches!(class(h).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

fn list() -> Vec<PinnedWindow> {
    let mut v = PINNED.lock().unwrap();
    v.retain(|&id| unsafe { IsWindow(Some(hwnd(id))) }.as_bool());
    v.iter()
        .map(|&id| {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd(id), Some(&mut pid)) };
            PinnedWindow { id, title: title(hwnd(id)), app: crate::perf::process_name_pub(pid) }
        })
        .collect()
}

fn emit_list() {
    if let Some(app) = APP.get() {
        let _ = app.emit("pinned", list());
    }
}

fn set_topmost(h: HWND, on: bool) -> bool {
    let after = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
    unsafe { SetWindowPos(h, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) }.is_ok()
}

pub fn pin(id: isize) -> bool {
    let h = hwnd(id);
    if !pinnable(h) || !set_topmost(h, true) {
        return false;
    }
    let mut v = PINNED.lock().unwrap();
    if !v.contains(&id) {
        v.push(id);
    }
    drop(v);
    emit_list();
    true
}

pub fn unpin(id: isize) {
    set_topmost(hwnd(id), false);
    PINNED.lock().unwrap().retain(|&x| x != id);
    emit_list();
}

pub fn toggle_foreground() {
    let h = unsafe { GetForegroundWindow() };
    let id = h.0 as isize;
    if PINNED.lock().unwrap().contains(&id) {
        unpin(id);
        notify("Sabitleme kaldırıldı", &title(h));
    } else if pin(id) {
        notify("Pencere sabitlendi", &title(h));
    }
}

fn notify(t: &str, x: &str) {
    if let Some(app) = APP.get() {
        let _ = app.emit("pin-notice", serde_json::json!({"t": t, "x": x}));
    }
}

pub fn unpin_all() {
    let ids: Vec<isize> = PINNED.lock().unwrap().drain(..).collect();
    for id in ids {
        set_topmost(hwnd(id), false);
    }
    emit_list();
}

unsafe extern "system" fn on_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    h: HWND,
    id_object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != 0 {
        return;
    }
    let root = unsafe { GetAncestor(h, GA_ROOT) };
    let h = if root.0.is_null() { h } else { root };
    if !pinnable(h) {
        return;
    }
    let Some(app) = APP.get() else { return };
    match event {
        EVENT_SYSTEM_MOVESIZESTART => {
            let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            if unsafe { GetWindowPlacement(h, &mut wp) }.is_ok() {
                let bytes: [u8; std::mem::size_of::<WINDOWPLACEMENT>()] = unsafe { std::mem::transmute(wp) };
                *DRAG_START.lock().unwrap() = Some((h.0 as isize, bytes));
            }
            DRAGGING.store(h.0 as isize, Ordering::Relaxed);
            let _ = app.emit("pin-drag", true);
        }
        EVENT_SYSTEM_MOVESIZEEND => {
            DRAGGING.store(0, Ordering::Relaxed);
            let over = CURSOR_IN_NOTCH.load(Ordering::Relaxed);
            let _ = app.emit("pin-drag", false);
            if over {
                if let Some((id, bytes)) = DRAG_START.lock().unwrap().take() {
                    if id == h.0 as isize {
                        let wp: WINDOWPLACEMENT = unsafe { std::mem::transmute(bytes) };
                        let _ = unsafe { SetWindowPlacement(h, &wp) };
                    }
                }
                if pin(h.0 as isize) {
                    notify("Pencere sabitlendi", &title(h));
                }
            }
        }
        _ => {}
    }
}

pub fn spawn_watcher(app: AppHandle) {
    let _ = APP.set(app);
    std::thread::spawn(|| unsafe {
        let _hook = SetWinEventHook(
            EVENT_SYSTEM_MOVESIZESTART,
            EVENT_SYSTEM_MOVESIZEEND,
            None,
            Some(on_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}

#[tauri::command]
pub fn pin_list() -> Vec<PinnedWindow> {
    list()
}

#[tauri::command]
pub fn pin_remove(id: isize) {
    unpin(id);
}

#[tauri::command]
pub fn pin_remove_all() {
    unpin_all();
}
