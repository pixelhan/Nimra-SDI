use std::sync::Mutex;
use std::time::Duration;

use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
    AppHandle, Emitter, Manager,
};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};

mod calls;
mod clipboard;
mod devices;
mod display;
mod firewall;
mod look;
mod nothing;
mod osd;
mod notif;
mod dropzone;
mod media;
mod perf;
mod pin;
mod push;
mod shelf;
mod shortcuts;
mod system;
mod transfer;

use display::place_at_top_center;

pub(crate) const WINDOW_LABEL: &str = "notch";

#[derive(Default)]
pub struct Latest {
    pub sys: Mutex<system::SysState>,
    pub media: Mutex<media::MediaState>,
    pub art: Mutex<Option<String>>,
    pub call: Mutex<calls::CallState>,
}

#[derive(Clone, Copy, Default)]
struct HitRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[derive(Default)]
struct AppState {
    rect: Mutex<HitRect>,
}

#[tauri::command]
fn set_hit_rect(state: tauri::State<'_, AppState>, x: f64, y: f64, w: f64, h: f64) {
    if let Ok(mut r) = state.rect.lock() {
        *r = HitRect { x, y, w, h };
    }
}

fn spawn_hover_watcher(app: AppHandle) {
    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect, IsWindowVisible};
    std::thread::spawn(move || {
        let mut last_inside: Option<bool> = None;
        let mut last_near: Option<bool> = None;
        let mut tick: u32 = 0;
        let mut hwnd: Option<HWND> = None;
        let mut slow = false;
        loop {
            std::thread::sleep(Duration::from_millis(if slow { 100 } else { 25 }));
            tick = tick.wrapping_add(if slow { 4 } else { 1 });
            let Some(win) = app.get_webview_window(WINDOW_LABEL) else {
                continue;
            };
            if hwnd.is_none() {
                hwnd = win.hwnd().ok();
            }
            let Some(h) = hwnd else { continue };
            unsafe {
                if !IsWindowVisible(h).as_bool() {
                    continue;
                }
            }
            let step = if slow { 4 } else { 1 };
            if tick % 80 < step || (tick % 12 < step && display::following(&app)) {
                place_at_top_center(&win);
            }
            let (mut cur, mut wr) = (POINT::default(), RECT::default());
            let scale = unsafe {
                if GetCursorPos(&mut cur).is_err() || GetWindowRect(h, &mut wr).is_err() {
                    continue;
                }
                match GetDpiForWindow(h) {
                    0 => 1.0,
                    d => d as f64 / 96.0,
                }
            };
            let r = app
                .state::<AppState>()
                .rect
                .lock()
                .map(|r| *r)
                .unwrap_or_default();
            push::TOP.store(wr.top, std::sync::atomic::Ordering::Relaxed);
            let mid = (wr.left + wr.right) / 2;
            let half = (140.0 * scale) as i32;
            push::ZONE_L.store(mid - half, std::sync::atomic::Ordering::Relaxed);
            push::ZONE_R.store(mid + half, std::sync::atomic::Ordering::Relaxed);
            if tick % 10 < step {
                push::update(&app, Some(h));
            }
            let lx = (cur.x - wr.left) as f64 / scale;
            let ly = (cur.y - wr.top) as f64 / scale;
            let win_w = (wr.right - wr.left) as f64 / scale;
            let inside = lx >= r.x && lx <= r.x + r.w && ly >= r.y && ly <= r.y + r.h;
            pin::CURSOR_IN_NOTCH.store(inside, std::sync::atomic::Ordering::Relaxed);
            let dragging = pin::DRAGGING.load(std::sync::atomic::Ordering::Relaxed) != 0;
            let near = dragging && ly >= -20.0 && ly < 140.0 && lx >= 0.0 && lx <= win_w;
            slow = !inside && !dragging && (ly > 250.0 + r.h || lx < -250.0 || lx > win_w + 250.0);
            if last_near != Some(near) {
                let _ = win.emit("pin-near", near);
                last_near = Some(near);
            }
            if last_inside != Some(inside) {
                let _ = win.set_ignore_cursor_events(!inside);
                let _ = win.emit("notch-hover", inside);
                last_inside = Some(inside);
            }
        }
    });
}

fn toggle_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(WINDOW_LABEL) {
        if w.is_visible().unwrap_or(false) {
            let _ = w.hide();
        } else {
            place_at_top_center(&w);
            let _ = w.show();
        }
    }
}

pub(crate) static ENGLISH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

struct TrayText {
    toggle: MenuItem<tauri::Wry>,
    autostart: CheckMenuItem<tauri::Wry>,
    quit: MenuItem<tauri::Wry>,
}

#[tauri::command]
fn set_language(app: AppHandle, lang: String) {
    let en = lang == "en";
    ENGLISH.store(en, std::sync::atomic::Ordering::Relaxed);
    if let Some(t) = app.try_state::<TrayText>() {
        let _ = t.toggle.set_text(if en { "Hide / Show" } else { "Gizle / Göster" });
        let _ = t.autostart.set_text(if en { "Start with Windows" } else { "Windows ile başlat" });
        let _ = t.quit.set_text(if en { "Quit" } else { "Çıkış" });
    }
}

fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    let autostart_on = app.autolaunch().is_enabled().unwrap_or(false);

    let toggle = MenuItem::with_id(app, "toggle", "Gizle / Göster", true, None::<&str>)?;
    let autostart = CheckMenuItem::with_id(
        app,
        "autostart",
        "Windows ile başlat",
        true,
        autostart_on,
        None::<&str>,
    )?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "Çıkış", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&toggle, &autostart, &sep, &quit])?;

    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("Nimra SDI")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "toggle" => toggle_window(app),
            "autostart" => {
                let al = app.autolaunch();
                let _ = if al.is_enabled().unwrap_or(false) {
                    al.disable()
                } else {
                    al.enable()
                };
            }
            "quit" => app.exit(0),
            _ => {}
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    app.manage(TrayText { toggle: toggle.clone(), autostart: autostart.clone(), quit: quit.clone() });
    app.manage(display::TrayAutostart(autostart));
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(w) = app.get_webview_window(WINDOW_LABEL) {
                let _ = w.show();
            }
        }))
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, None))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, shortcut, event| {
                    if event.state() == tauri_plugin_global_shortcut::ShortcutState::Pressed {
                        shortcuts::handle(app, shortcut);
                    }
                })
                .build(),
        )
        .manage(AppState::default())
        .manage(display::DisplayPref::default())
        .manage(Latest::default())
        .manage(clipboard::ClipStore::default())
        .manage(transfer::Transfer::default())
        .manage(devices::DevicesState::default())
        .manage(shortcuts::Shortcuts::default())
        .invoke_handler(tauri::generate_handler![
            set_hit_rect,
            system::get_sys_state,
            system::set_volume,
            media::get_media_state,
            media::get_media_art,
            media::media_control,
            media::media_seek,
            shelf::file_info,
            shelf::open_path,
            shelf::reveal_path,
            shelf::start_drag_out,
            dropzone::install_drop_targets,
            system::toggle_mic,
            shortcuts::set_mic_shortcut,
            shortcuts::set_pin_shortcut,
            pin::pin_list,
            pin::pin_remove,
            pin::pin_remove_all,
            calls::get_call,
            perf::relaunch_admin,
            perf::refocus_previous,
            perf::set_perf_detail,
            clipboard::get_clips,
            clipboard::clip_copy,
            clipboard::clip_delete,
            clipboard::clip_clear,
            clipboard::set_secret_timeout,
            display::list_monitors,
            display::set_monitor,
            display::set_follow,
            display::set_anchor,
            display::get_autostart,
            display::set_autostart,
            transfer::transfer_start,
            transfer::transfer_stop,
            transfer::transfer_status,
            transfer::send_to_phone,
            transfer::open_transfer_folder,
            firewall::firewall_status,
            firewall::firewall_allow,
            devices::get_drives,
            devices::open_drive,
            devices::eject_drive,
            devices::get_bt_batteries,
            set_language,
            push::set_push_mode,
            look::set_capture_hidden,
            look::set_bg_sampling,
            look::set_memory_low,
            notif::set_notif,
            notif::open_notif_app,
            notif::open_notif_settings,
            osd::set_volume_keys,
        ])
        .setup(|app| {
            if let Some(win) = app.get_webview_window(WINDOW_LABEL) {
                place_at_top_center(&win);
                let _ = win.set_ignore_cursor_events(true);
                let _ = win.show();
            }
            build_tray(app)?;
            spawn_hover_watcher(app.handle().clone());
            system::spawn_watcher(app.handle().clone());
            media::spawn_watcher(app.handle().clone());
            clipboard::spawn_watcher(app.handle().clone());
            perf::spawn_watcher(app.handle().clone());
            calls::spawn_watcher(app.handle().clone());
            devices::spawn_watcher(app.handle().clone());
            pin::spawn_watcher(app.handle().clone());
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("Nimra SDI başlatılamadı")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                transfer::stop(app);
                pin::unpin_all();
                osd::restore_all();
            }
        });
}
