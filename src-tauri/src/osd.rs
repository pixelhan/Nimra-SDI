use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::channel;

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS};
use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, PostThreadMessageW, MSG, WM_APP, WM_HOTKEY};

const KEYS: [u32; 3] = [0xAF, 0xAE, 0xAD];
const MSG_ON: u32 = WM_APP + 1;
const MSG_OFF: u32 = WM_APP + 2;

static STARTED: AtomicBool = AtomicBool::new(false);
static THREAD: AtomicU32 = AtomicU32::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);

static HIDE: AtomicBool = AtomicBool::new(false);
static HIDER_STARTED: AtomicBool = AtomicBool::new(false);

static REGIONED: std::sync::Mutex<Vec<isize>> = std::sync::Mutex::new(Vec::new());

use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::Graphics::Gdi::{
    CreateRectRgn, GetMonitorInfoW, MonitorFromWindow, SetWindowRgn, HRGN, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetClassNameW, GetParent, GetWindowRect, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindow,
    ShowWindow, TranslateMessage, SW_HIDE, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};

fn memo_path() -> std::path::PathBuf {
    std::env::temp_dir().join("nimra-osd-pencere.txt")
}

unsafe fn apply(h: HWND) {
    unsafe {
        let mut list = REGIONED.lock().unwrap();
        if list.contains(&(h.0 as isize)) {
            return;
        }
        let empty = CreateRectRgn(0, 0, 0, 0);
        if SetWindowRgn(h, Some(empty), true) != 0 {
            list.push(h.0 as isize);
            let _ = std::fs::write(memo_path(), (h.0 as isize).to_string());
        }
    }
}

pub fn restore_all() {
    let list: Vec<isize> = std::mem::take(&mut *REGIONED.lock().unwrap());
    for h in list {
        let h = HWND(h as *mut _);
        unsafe {
            if IsWindow(Some(h)).as_bool() {
                let _ = SetWindowRgn(h, Option::<HRGN>::None, true);
            }
        }
    }
}

fn start_hider() {
    const EVENT_OBJECT_SHOW: u32 = 0x8002;
    const EVENT_OBJECT_UNCLOAKED: u32 = 0x8018;

    unsafe extern "system" fn on_event(_: HWINEVENTHOOK, _: u32, h: HWND, obj: i32, _: i32, _: u32, _: u32) {
        if obj != 0 || h.0.is_null() || !HIDE.load(Ordering::Relaxed) {
            return;
        }
        unsafe {
            if is_osd(h) {
                apply(h);
                let _ = ShowWindow(h, SW_HIDE);
            }
        }
    }
    std::thread::spawn(|| unsafe {
        if let Some(h) = std::fs::read_to_string(memo_path()).ok().and_then(|s| s.trim().parse::<isize>().ok()) {
            let h = HWND(h as *mut _);
            if IsWindow(Some(h)).as_bool() && is_osd(h) {
                apply(h);
            }
        }
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let _a = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_event), 0, 0, flags);
        let _b = SetWinEventHook(EVENT_OBJECT_UNCLOAKED, EVENT_OBJECT_UNCLOAKED, None, Some(on_event), 0, 0, flags);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}

unsafe fn is_osd(h: HWND) -> bool {
        unsafe {
            let mut buf = [0u16; 64];
            let n = GetClassNameW(h, &mut buf) as usize;
            if String::from_utf16_lossy(&buf[..n]) != "XamlExplorerHostIslandWindow" || GetWindowTextLengthW(h) != 0 {
                return false;
            }
            if GetParent(h).map(|p| !p.0.is_null()).unwrap_or(false) {
                return false;
            }
            let mut r = Default::default();
            if GetWindowRect(h, &mut r).is_err() {
                return false;
            }
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
                return false;
            }
            let m = mi.rcMonitor;
            let (mw, mh) = ((m.right - m.left) as f64, (m.bottom - m.top) as f64);
            let cx = (r.left + r.right) as f64 / 2.0 - m.left as f64;
            let ok_geo = (cx - mw / 2.0).abs() < mw * 0.1
                && (r.bottom - m.top) as f64 > mh * 0.8
                && ((r.right - r.left) as f64) < mw * 0.4
                && ((r.bottom - r.top) as f64) < mh * 0.15;
            if !ok_geo {
                return false;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let Ok(ph) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
            let mut name = [0u16; 260];
            let mut len = name.len() as u32;
            let ok = QueryFullProcessImageNameW(ph, PROCESS_NAME_WIN32, windows::core::PWSTR(name.as_mut_ptr()), &mut len).is_ok();
            let _ = CloseHandle(ph);
            ok && String::from_utf16_lossy(&name[..len as usize]).to_lowercase().ends_with("\\explorer.exe")
        }
    }

#[tauri::command]
pub fn set_volume_keys(on: bool) -> bool {
    HIDE.store(on, Ordering::Relaxed);
    if on && !HIDER_STARTED.swap(true, Ordering::Relaxed) {
        start_hider();
    }
    if !on {
        restore_all();
    } else if HIDER_STARTED.load(Ordering::Relaxed) {
        if let Some(h) = std::fs::read_to_string(memo_path()).ok().and_then(|s| s.trim().parse::<isize>().ok()) {
            let h = HWND(h as *mut _);
            unsafe {
                if IsWindow(Some(h)).as_bool() && is_osd(h) {
                    apply(h);
                }
            }
        }
    }
    if !STARTED.swap(true, Ordering::Relaxed) {
        start();
    }
    for _ in 0..50 {
        if THREAD.load(Ordering::Relaxed) != 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let t = THREAD.load(Ordering::Relaxed);
    unsafe {
        let _ = PostThreadMessageW(t, if on { MSG_ON } else { MSG_OFF }, WPARAM(0), LPARAM(0));
    }
    std::thread::sleep(std::time::Duration::from_millis(60));
    ACTIVE.load(Ordering::Relaxed) == on
}

fn start() {
    let (tx, rx) = channel::<u32>();
    std::thread::spawn(move || {
        crate::system::com_init();
        for vk in rx {
            let _ = crate::system::volume_key(match vk {
                0xAF => 1,
                0xAE => -1,
                _ => 0,
            });
        }
    });
    std::thread::spawn(move || unsafe {
        let mut msg = MSG::default();
        let _ = windows::Win32::UI::WindowsAndMessaging::PeekMessageW(
            &mut msg,
            None,
            0,
            0,
            windows::Win32::UI::WindowsAndMessaging::PM_NOREMOVE,
        );
        THREAD.store(GetCurrentThreadId(), Ordering::Relaxed);
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            match msg.message {
                MSG_ON if !ACTIVE.load(Ordering::Relaxed) => {
                    let ok = KEYS
                        .iter()
                        .enumerate()
                        .filter(|(i, vk)| RegisterHotKey(None, 0x4E00 + *i as i32, HOT_KEY_MODIFIERS(0), **vk).is_ok())
                        .count();
                    ACTIVE.store(ok > 0, Ordering::Relaxed);
                }
                MSG_OFF => {
                    for i in 0..KEYS.len() {
                        let _ = UnregisterHotKey(None, 0x4E00 + i as i32);
                    }
                    ACTIVE.store(false, Ordering::Relaxed);
                }
                WM_HOTKEY => {
                    let id = msg.wParam.0 as i32 - 0x4E00;
                    if let Some(vk) = KEYS.get(id as usize) {
                        let _ = tx.send(*vk);
                    }
                }
                _ => {}
            }
        }
    });
}
