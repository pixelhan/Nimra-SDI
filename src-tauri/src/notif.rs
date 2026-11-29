use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{AppHandle, Emitter};
use windows::core::Interface;
use windows::Foundation::Size;
use windows::Storage::Streams::IRandomAccessStreamReference;
use windows::UI::Notifications::Management::{
    UserNotificationListener, UserNotificationListenerAccessStatus,
};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds, UserNotification};

static ENABLED: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);
static DIRTY: AtomicBool = AtomicBool::new(false);

fn spawn_toast_hook() {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetClassNameW, GetMessageW, TranslateMessage, MSG, WINEVENT_OUTOFCONTEXT,
        WINEVENT_SKIPOWNPROCESS,
    };
    const EVENT_OBJECT_NAMECHANGE: u32 = 0x800C;
    const EVENT_OBJECT_UNCLOAKED: u32 = 0x8018;
    unsafe extern "system" fn on_event(_: HWINEVENTHOOK, _: u32, h: HWND, obj: i32, _: i32, _: u32, _: u32) {
        if obj != 0 || h.0.is_null() {
            return;
        }
        let mut buf = [0u16; 64];
        let n = unsafe { GetClassNameW(h, &mut buf) } as usize;
        if String::from_utf16_lossy(&buf[..n]) == "Windows.UI.Core.CoreWindow" {
            DIRTY.store(true, Ordering::Relaxed);
        }
    }
    std::thread::spawn(|| unsafe {
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let _a = SetWinEventHook(EVENT_OBJECT_UNCLOAKED, EVENT_OBJECT_UNCLOAKED, None, Some(on_event), 0, 0, flags);
        let _b = SetWinEventHook(EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE, None, Some(on_event), 0, 0, flags);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct WinNotif {
    id: u32,
    app: String,
    aumid: String,
    title: String,
    body: String,
    icon: Option<String>,
}

#[tauri::command]
pub fn set_notif(app: AppHandle, on: bool) -> String {
    ENABLED.store(on, Ordering::Relaxed);
    let status = access_status();
    if on && status == "allowed" && !STARTED.swap(true, Ordering::Relaxed) {
        std::thread::spawn(move || watch(app));
    }
    status
}

#[tauri::command]
pub fn open_notif_app(aumid: String) -> Result<(), String> {
    if aumid.is_empty() || aumid.contains(['"', '\0', '\n']) {
        return Err("Geçersiz uygulama".into());
    }
    std::process::Command::new("explorer.exe")
        .arg(format!("shell:AppsFolder\\{aumid}"))
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn open_notif_settings() {
    let _ = std::process::Command::new("explorer.exe")
        .arg("ms-settings:privacy-notifications")
        .spawn();
}

fn access_status() -> String {
    let Ok(l) = UserNotificationListener::Current() else { return "error".into() };
    match l.GetAccessStatus() {
        Ok(s) if s == UserNotificationListenerAccessStatus::Allowed => "allowed",
        Ok(s) if s == UserNotificationListenerAccessStatus::Denied => "denied",
        Ok(_) => "unspecified",
        Err(_) => "error",
    }
    .into()
}

fn now_filetime() -> i64 {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    (d.as_nanos() / 100) as i64 + 116_444_736_000_000_000
}

fn watch(app: AppHandle) {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_MULTITHREADED,
        );
    }
    let Ok(listener) = UserNotificationListener::Current() else { return };
    let mut seen: HashSet<u32> = HashSet::new();
    let mut first = true;
    let mut icons: HashMap<String, Option<String>> = HashMap::new();
    spawn_toast_hook();
    let mut idle_ticks = 0u32;
    let mut recheck = 0u32;
    loop {
        std::thread::sleep(Duration::from_millis(250));
        if !ENABLED.load(Ordering::Relaxed) {
            first = true;
            continue;
        }
        if !first {
            idle_ticks += 1;
            if DIRTY.swap(false, Ordering::Relaxed) {
                recheck = 3;
            } else if recheck > 0 {
                recheck -= 1;
            } else if idle_ticks < 60 {
                continue;
            }
            idle_ticks = 0;
        }
        let list = match listener
            .GetNotificationsAsync(NotificationKinds::Toast)
            .and_then(|op| op.join())
        {
            Ok(l) => l,
            Err(_) => continue,
        };
        let now = now_filetime();
        let mut current = HashSet::new();
        for n in list {
            let Ok(id) = n.Id() else { continue };
            current.insert(id);
            if first || seen.contains(&id) {
                continue;
            }
            let fresh = n
                .CreationTime()
                .map(|t| now - t.UniversalTime < 30 * 10_000_000)
                .unwrap_or(true);
            if fresh {
                if let Some(w) = describe(&n, &mut icons) {
                    let _ = app.emit("win-notif", w);
                }
            }
        }
        seen = current;
        first = false;
    }
}

fn describe(n: &UserNotification, icons: &mut HashMap<String, Option<String>>) -> Option<WinNotif> {
    let info = n.AppInfo().ok();
    let aumid = info
        .as_ref()
        .and_then(|i| i.AppUserModelId().ok())
        .map(|s| s.to_string())
        .unwrap_or_default();
    let display = info.as_ref().and_then(|i| i.DisplayInfo().ok());
    let app = display
        .as_ref()
        .and_then(|d| d.DisplayName().ok())
        .map(|s| s.to_string())
        .unwrap_or_default();
    let icon = icons
        .entry(aumid.clone())
        .or_insert_with(|| {
            let logo = display.as_ref()?.GetLogo(Size { Width: 64.0, Height: 64.0 }).ok()?;
            let r: IRandomAccessStreamReference = logo.cast().ok()?;
            crate::media::read_art(&r)
        })
        .clone();
    let binding = n
        .Notification()
        .ok()?
        .Visual()
        .ok()?
        .GetBinding(&KnownNotificationBindings::ToastGeneric().ok()?)
        .ok()?;
    let texts: Vec<String> = binding
        .GetTextElements()
        .ok()?
        .into_iter()
        .filter_map(|t| t.Text().ok().map(|s| s.to_string()))
        .filter(|s| !s.trim().is_empty())
        .collect();
    let title = texts.first().cloned().unwrap_or_else(|| app.clone());
    let body = texts.iter().skip(1).cloned().collect::<Vec<_>>().join(" · ");
    Some(WinNotif { id: n.Id().ok()?, app, aumid, title, body, icon })
}
