use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, FILETIME, RECT};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
    PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY,
    PDH_MORE_DATA,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    GetSystemTimes, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetShellWindow, GetWindowRect, GetWindowThreadProcessId,
};

#[derive(Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct Perf {
    pub cpu: f32,
    pub ram_used_gb: f32,
    pub ram_total_gb: f32,
    pub gpu: Option<f32>,
    pub fps: Option<f32>,
    pub fps_status: String,
    pub fullscreen: bool,
    pub kind: String,
    pub app: String,
    pub net_down: u64,
    pub net_up: u64,
}

const VIDEO_APPS: [&str; 18] = [
    "chrome", "msedge", "opera", "opera_gx", "firefox", "brave", "vivaldi", "yandex",
    "vlc", "mpc-hc64", "mpc-hc", "mpc-be64", "potplayermini64", "potplayer", "mpv",
    "wmplayer", "video.ui", "microsoft.media.player",
];

const OWN: &str = "\u{0}notch";
static DETAIL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[tauri::command]
pub fn set_perf_detail(on: bool) {
    DETAIL.store(on, std::sync::atomic::Ordering::Relaxed);
}

static LAST_FG: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

#[tauri::command]
pub fn refocus_previous() {
    let h = LAST_FG.load(std::sync::atomic::Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(windows::Win32::Foundation::HWND(
                h as *mut core::ffi::c_void,
            ));
        }
    }
}

fn kind_of(app: &str) -> &'static str {
    let a = app.to_ascii_lowercase();
    if VIDEO_APPS.iter().any(|v| a == *v) { "video" } else { "game" }
}

fn notch_monitor(app: &AppHandle) -> Option<HMONITOR> {
    use tauri::Manager;
    let w = app.get_webview_window("notch")?;
    let p = w.outer_position().ok()?;
    let s = w.outer_size().ok()?;
    let pt = POINT { x: p.x + s.width as i32 / 2, y: p.y + 2 };
    Some(unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) })
}

fn ft(t: FILETIME) -> u64 {
    ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64
}

struct CpuMeter {
    last: Option<(u64, u64)>,
}

impl CpuMeter {
    fn sample(&mut self) -> f32 {
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.is_err() {
            return 0.0;
        }
        let (i, t) = (ft(idle), ft(kernel) + ft(user));
        let usage = match self.last {
            Some((li, lt)) if t > lt => 1.0 - (i.saturating_sub(li)) as f32 / (t - lt) as f32,
            _ => 0.0,
        };
        self.last = Some((i, t));
        (usage * 100.0).clamp(0.0, 100.0)
    }
}

fn ram() -> (f32, f32) {
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut m) }.is_err() {
        return (0.0, 0.0);
    }
    let gb = 1024.0 * 1024.0 * 1024.0;
    ((m.ullTotalPhys - m.ullAvailPhys) as f32 / gb, m.ullTotalPhys as f32 / gb)
}

struct GpuMeter {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
}

impl GpuMeter {
    fn new() -> Option<Self> {
        unsafe {
            let mut query = PDH_HQUERY::default();
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) != 0 {
                return None;
            }
            let mut counter = PDH_HCOUNTER::default();
            if PdhAddEnglishCounterW(
                query,
                w!("\\GPU Engine(*engtype_3D)\\Utilization Percentage"),
                0,
                &mut counter,
            ) != 0
            {
                return None;
            }
            PdhCollectQueryData(query);
            Some(Self { query, counter })
        }
    }

    fn sample(&self) -> Option<f32> {
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            let (mut size, mut count) = (0u32, 0u32);
            let r = PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, None);
            if r != PDH_MORE_DATA || size == 0 {
                return Some(0.0);
            }
            let mut buf = vec![0u8; size as usize];
            let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, Some(items)) != 0 {
                return None;
            }
            let slice = std::slice::from_raw_parts(items, count as usize);
            let mut per_gpu: HashMap<String, f64> = HashMap::new();
            for it in slice.iter().filter(|it| it.FmtValue.CStatus == PDH_CSTATUS_VALID_DATA) {
                let name = it.szName.to_string().unwrap_or_default();
                let luid = name
                    .split("luid_")
                    .nth(1)
                    .and_then(|s| s.split("_phys").next())
                    .unwrap_or("")
                    .to_string();
                *per_gpu.entry(luid).or_insert(0.0) += it.FmtValue.Anonymous.doubleValue;
            }
            let top = per_gpu.values().cloned().fold(0.0, f64::max);
            Some(top.clamp(0.0, 100.0) as f32)
        }
    }
}

pub fn process_name_pub(pid: u32) -> String {
    process_name(pid)
}

fn process_name(pid: u32) -> String {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        std::path::Path::new(&path)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default()
    }
}

fn foreground(own_pid: u32, notch_mon: Option<HMONITOR>) -> (bool, u32, String) {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() || hwnd == GetShellWindow() {
            return (false, 0, String::new());
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == own_pid {
            return (false, pid, OWN.to_string());
        }
        LAST_FG.store(hwnd.0 as isize, std::sync::atomic::Ordering::Relaxed);
        let mut cls = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut cls) as usize;
        let class = String::from_utf16_lossy(&cls[..n.min(cls.len())]);
        if class == "Progman" || class == "WorkerW" {
            return (false, pid, String::new());
        }
        let mut r = RECT::default();
        let _ = GetWindowRect(hwnd, &mut r);
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let same_screen = notch_mon.map(|n| n == mon).unwrap_or(true);
        let full = same_screen && GetMonitorInfoW(mon, &mut mi).as_bool() && {
            let m = mi.rcMonitor;
            r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
        };
        (full, pid, process_name(pid))
    }
}

const TRACE_NAME: &str = "Nimra SDIFpsTrace";
const DXGI: &str = "ca11c036-0102-4a2d-a6ad-f03cfed5d3c9";
const D3D9: &str = "783aca0a-790e-4d7f-8451-aa850511c6b9";

type Presents = Arc<Mutex<HashMap<u32, u32>>>;

fn start_fps_trace(presents: Presents) -> Result<ferrisetw::UserTrace, String> {
    let _ = ferrisetw::trace::stop_trace_by_name(TRACE_NAME);

    let count = |presents: Presents, wanted: u16| {
        move |rec: &ferrisetw::EventRecord, _: &ferrisetw::schema_locator::SchemaLocator| {
            if rec.event_id() == wanted {
                if let Ok(mut m) = presents.lock() {
                    *m.entry(rec.process_id()).or_insert(0) += 1;
                }
            }
        }
    };
    let dxgi = ferrisetw::provider::Provider::by_guid(DXGI)
        .add_callback(count(presents.clone(), 42))
        .build();
    let d3d9 = ferrisetw::provider::Provider::by_guid(D3D9)
        .add_callback(count(presents, 1))
        .build();
    ferrisetw::UserTrace::new()
        .named(TRACE_NAME.to_string())
        .enable(dxgi)
        .enable(d3d9)
        .start_and_process()
        .map_err(|e| format!("{e:?}"))
}

pub fn spawn_watcher(app: AppHandle) {
    std::thread::spawn(move || {
        let own_pid = std::process::id();
        let mut cpu = CpuMeter { last: None };
        let gpu = GpuMeter::new();
        let presents: Presents = Arc::new(Mutex::new(HashMap::new()));
        let (trace, fps_status) = match start_fps_trace(presents.clone()) {
            Ok(t) => (Some(t), "ok".to_string()),
            Err(e) if e.contains("code: 5,") || e.to_lowercase().contains("access") => {
                (None, "denied".to_string())
            }
            Err(_) => (None, "error".to_string()),
        };
        let _keep_trace_alive = trace;

        cpu.sample();
        let mut net = crate::devices::NetMeter::new();
        net.sample();
        let mut last_fg: (bool, u32, String) = (false, 0, String::new());
        let mut last_gpu: Option<f32> = None;
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let (used, total) = ram();
            let (mut fullscreen, mut pid, mut name) = foreground(own_pid, notch_monitor(&app));
            if name == OWN {
                (fullscreen, pid, name) = last_fg.clone();
            } else {
                last_fg = (fullscreen, pid, name.clone());
            }
            let kind = if fullscreen { kind_of(&name).to_string() } else { String::new() };
            let fps = if fps_status == "ok" {
                let mut m = presents.lock().unwrap();
                let v = m.get(&pid).copied();
                m.clear();
                v.map(|n| n as f32)
            } else {
                None
            };
            let p = Perf {
                cpu: cpu.sample(),
                ram_used_gb: used,
                ram_total_gb: total,
                gpu: {
                    if DETAIL.load(std::sync::atomic::Ordering::Relaxed) || (fullscreen && kind == "game") {
                        last_gpu = gpu.as_ref().and_then(|g| g.sample());
                    }
                    last_gpu
                },
                fps,
                fps_status: fps_status.clone(),
                fullscreen,
                kind,
                app: name,
                net_down: 0,
                net_up: 0,
            };
            let (net_down, net_up) = net.sample();
            let p = Perf { net_down, net_up, ..p };
            let _ = app.emit("perf", &p);
        }
    });
}

#[tauri::command]
pub fn relaunch_admin(app: AppHandle) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let params = format!("/c timeout /t 2 /nobreak >nul & start \"\" \"{}\"", exe.display());
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (verb, file, args) = (wide("runas"), wide("cmd.exe"), wide(&params));
    let r = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR(args.as_ptr()),
            PCWSTR::null(),
            SW_HIDE,
        )
    };
    if r.0 as isize <= 32 {
        return Err("Yönetici izni verilmedi".into());
    }
    app.exit(0);
    Ok(())
}
