use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};
use std::time::Instant;

use tauri::{AppHandle, Emitter, Manager};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RIDEV_INPUTSINK, RID_INPUT, RIM_TYPEMOUSE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetCursorPos, GetForegroundWindow, GetMessageW,
    IsZoomed, RegisterClassW, SetTimer, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_INPUT, WM_TIMER,
    WNDCLASSW,
};

static MODE: AtomicU8 = AtomicU8::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);
pub static TOP: AtomicI32 = AtomicI32::new(0);
pub static ZONE_L: AtomicI32 = AtomicI32::new(0);
pub static ZONE_R: AtomicI32 = AtomicI32::new(0);
static APP: std::sync::OnceLock<AppHandle> = std::sync::OnceLock::new();

const THRESHOLD: i32 = 250;

#[tauri::command]
pub fn set_push_mode(app: AppHandle, mode: String) {
    MODE.store(
        match mode.as_str() {
            "always" => 2,
            "max" => 1,
            _ => 0,
        },
        Ordering::Relaxed,
    );
    if !STARTED.swap(true, Ordering::Relaxed) {
        let _ = APP.set(app.clone());
        std::thread::spawn(listen);
    }
    update(&app, None);
}

pub fn update(app: &AppHandle, own: Option<HWND>) {
    let active = match MODE.load(Ordering::Relaxed) {
        2 => true,
        1 => unsafe {
            let fg = GetForegroundWindow();
            if own.is_some_and(|o| o == fg) {
                return;
            }
            let same_monitor = own.map_or(true, |o| {
                MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST) == MonitorFromWindow(o, MONITOR_DEFAULTTONEAREST)
            });
            !fg.0.is_null() && IsZoomed(fg).as_bool() && same_monitor
        },
        _ => false,
    };
    if ACTIVE.swap(active, Ordering::Relaxed) != active {
        if let Some(w) = app.get_webview_window(crate::WINDOW_LABEL) {
            let _ = w.emit("push-active", active);
        }
    }
}

struct Push {
    sum: i32,
    last: Instant,
    cooldown: Instant,
}

static STATE: std::sync::Mutex<Option<Push>> = std::sync::Mutex::new(None);

fn on_move(dy: i32) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let mut p = POINT::default();
    if unsafe { GetCursorPos(&mut p) }.is_err() {
        return;
    }
    let at_edge = p.y <= TOP.load(Ordering::Relaxed) + 1
        && p.x >= ZONE_L.load(Ordering::Relaxed)
        && p.x <= ZONE_R.load(Ordering::Relaxed);
    let mut g = STATE.lock().unwrap();
    let now = Instant::now();
    let s = g.get_or_insert(Push { sum: 0, last: now, cooldown: now });
    if !at_edge || dy > 0 || now.duration_since(s.last).as_millis() > 400 {
        s.sum = 0;
    }
    s.last = now;
    if at_edge && dy < 0 {
        s.sum -= dy;
        if s.sum >= THRESHOLD && now >= s.cooldown {
            s.sum = 0;
            s.cooldown = now + std::time::Duration::from_millis(800);
            if let Some(w) = APP.get().and_then(|a| a.get_webview_window(crate::WINDOW_LABEL)) {
                let _ = w.emit("notch-push", ());
            }
        }
    }
}

fn register(h: HWND) -> bool {
    let dev = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 2, dwFlags: RIDEV_INPUTSINK, hwndTarget: h };
    unsafe { RegisterRawInputDevices(&[dev], std::mem::size_of::<RAWINPUTDEVICE>() as u32) }.is_ok()
}

unsafe extern "system" fn wnd_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_TIMER {
        register(h);
    }
    if msg == WM_INPUT {
        let mut raw = RAWINPUT::default();
        let mut size = std::mem::size_of::<RAWINPUT>() as u32;
        let n = unsafe {
            GetRawInputData(
                HRAWINPUT(lp.0 as _),
                RID_INPUT,
                Some(&mut raw as *mut _ as *mut _),
                &mut size,
                std::mem::size_of::<RAWINPUTHEADER>() as u32,
            )
        };
        if n != u32::MAX && raw.header.dwType == RIM_TYPEMOUSE.0 {
            let m = unsafe { raw.data.mouse };
            if m.usFlags.0 & 1 == 0 && m.lLastY != 0 {
                on_move(m.lLastY);
            }
        }
    }
    unsafe { DefWindowProcW(h, msg, wp, lp) }
}

fn listen() {
    unsafe {
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let class = w!("NimraPushListener");
        let wc = WNDCLASSW { lpfnWndProc: Some(wnd_proc), hInstance: inst.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let Ok(h) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(inst.into()),
            None,
        ) else {
            return;
        };
        if !register(h) {
            return;
        }
        SetTimer(Some(h), 1, 1000, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    }
}
