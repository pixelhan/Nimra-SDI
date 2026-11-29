use std::sync::Mutex;

use tauri::{AppHandle, Manager};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut};

#[derive(Default)]
pub struct Shortcuts {
    mic: Mutex<Option<Shortcut>>,
    pin: Mutex<Option<Shortcut>>,
}

fn set(app: &AppHandle, slot: &Mutex<Option<Shortcut>>, spec: &str) -> Result<(), String> {
    let gs = app.global_shortcut();
    if let Some(old) = slot.lock().unwrap().take() {
        let _ = gs.unregister(old);
    }
    if spec.trim().is_empty() {
        return Ok(());
    }
    let sc: Shortcut = spec.parse().map_err(|e| format!("Geçersiz kısayol ({e:?})"))?;
    gs.register(sc)
        .map_err(|e| format!("Kısayol alınamadı, başka bir uygulama kullanıyor olabilir ({e})"))?;
    *slot.lock().unwrap() = Some(sc);
    Ok(())
}

#[tauri::command]
pub fn set_mic_shortcut(app: AppHandle, shortcut: String) -> Result<(), String> {
    let st = app.state::<Shortcuts>();
    set(&app, &st.mic, &shortcut)
}

#[tauri::command]
pub fn set_pin_shortcut(app: AppHandle, shortcut: String) -> Result<(), String> {
    let st = app.state::<Shortcuts>();
    set(&app, &st.pin, &shortcut)
}

pub fn handle(app: &AppHandle, sc: &Shortcut) {
    let st = app.state::<Shortcuts>();
    if st.mic.lock().unwrap().as_ref() == Some(sc) {
        std::thread::spawn(|| {
            let _ = crate::system::toggle_mic_inner();
        });
    } else if st.pin.lock().unwrap().as_ref() == Some(sc) {
        std::thread::spawn(crate::pin::toggle_foreground);
    }
}
