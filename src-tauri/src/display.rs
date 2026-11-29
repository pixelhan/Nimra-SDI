use std::sync::Mutex;

use serde::Serialize;
use tauri::{menu::CheckMenuItem, AppHandle, Manager, PhysicalPosition, WebviewWindow, Wry};
use tauri_plugin_autostart::ManagerExt;

#[derive(Default)]
pub struct DisplayPref {
    pub index: Mutex<Option<usize>>,
    pub follow: Mutex<bool>,
    pub anchor: Mutex<String>,
}

pub struct TrayAutostart(pub CheckMenuItem<Wry>);

pub fn desired_position(win: &WebviewWindow) -> Option<PhysicalPosition<i32>> {
    let pref = win.app_handle().state::<DisplayPref>();
    let idx = pref.index.lock().ok().and_then(|i| *i);
    let follow = pref.follow.lock().map(|f| *f).unwrap_or(false);
    let anchor = pref.anchor.lock().map(|a| a.clone()).unwrap_or_default();
    let mons = win.available_monitors().unwrap_or_default();
    let under_cursor = || {
        let c = win.app_handle().cursor_position().ok()?;
        mons.iter()
            .find(|m| {
                let (p, s) = (m.position(), m.size());
                c.x >= p.x as f64
                    && c.x < (p.x + s.width as i32) as f64
                    && c.y >= p.y as f64
                    && c.y < (p.y + s.height as i32) as f64
            })
            .cloned()
    };
    let m = follow
        .then(under_cursor)
        .flatten()
        .or_else(|| idx.and_then(|i| mons.get(i).cloned()))
        .or_else(|| win.primary_monitor().ok().flatten())
        .or_else(|| mons.first().cloned())?;
    let size = win.outer_size().ok()?;
    let x = match anchor.as_str() {
        "left" => m.position().x,
        "right" => m.position().x + m.size().width as i32 - size.width as i32,
        _ => m.position().x + (m.size().width as i32 - size.width as i32) / 2,
    };
    Some(PhysicalPosition::new(x, m.position().y))
}

pub fn following(app: &AppHandle) -> bool {
    app.state::<DisplayPref>().follow.lock().map(|f| *f).unwrap_or(false)
}

#[tauri::command]
pub fn set_follow(app: AppHandle, window: WebviewWindow, follow: bool) {
    if let Ok(mut f) = app.state::<DisplayPref>().follow.lock() {
        *f = follow;
    }
    place_at_top_center(&window);
}

#[tauri::command]
pub fn set_anchor(app: AppHandle, window: WebviewWindow, anchor: String) {
    if let Ok(mut a) = app.state::<DisplayPref>().anchor.lock() {
        *a = anchor;
    }
    place_at_top_center(&window);
}

pub fn place_at_top_center(win: &WebviewWindow) {
    if let Some(p) = desired_position(win) {
        if win.outer_position().ok() != Some(p) {
            let _ = win.set_position(p);
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorView {
    pub index: usize,
    pub label: String,
    pub primary: bool,
}

#[tauri::command]
pub fn list_monitors(window: WebviewWindow) -> Vec<MonitorView> {
    let primary = window.primary_monitor().ok().flatten().map(|p| *p.position());
    window
        .available_monitors()
        .unwrap_or_default()
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let s = m.size();
            let is_primary = primary == Some(*m.position());
            MonitorView {
                index: i,
                label: format!("Ekran {} · {}×{}{}", i + 1, s.width, s.height, if is_primary { " (ana)" } else { "" }),
                primary: is_primary,
            }
        })
        .collect()
}

#[tauri::command]
pub fn set_monitor(app: AppHandle, window: WebviewWindow, index: Option<usize>) {
    if let Ok(mut i) = app.state::<DisplayPref>().index.lock() {
        *i = index;
    }
    place_at_top_center(&window);
}

#[tauri::command]
pub fn get_autostart(app: AppHandle) -> bool {
    app.autolaunch().is_enabled().unwrap_or(false)
}

#[tauri::command]
pub fn set_autostart(app: AppHandle, enabled: bool) -> Result<(), String> {
    let al = app.autolaunch();
    if enabled { al.enable() } else { al.disable() }.map_err(|e| e.to_string())?;
    if let Some(t) = app.try_state::<TrayAutostart>() {
        let _ = t.0.set_checked(enabled);
    }
    Ok(())
}
