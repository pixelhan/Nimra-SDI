use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use winreg::{enums::HKEY_CURRENT_USER, RegKey};

use crate::Latest;

const BASE: &str =
    r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";

#[derive(Serialize, Clone, Default, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CallState {
    pub active: bool,
    pub app: String,
    pub since_ms: i64,
}

fn in_use_since(key: &RegKey) -> Option<i64> {
    let stop: u64 = key.get_value("LastUsedTimeStop").ok()?;
    let start: u64 = key.get_value("LastUsedTimeStart").ok()?;
    (stop == 0 && start > 0).then(|| (start / 10_000) as i64 - 11_644_473_600_000)
}

fn nice_name(raw: &str) -> String {
    let n = raw.to_lowercase();
    for (k, v) in [
        ("discord", "Discord"),
        ("teams", "Teams"),
        ("whatsapp", "WhatsApp"),
        ("telegram", "Telegram"),
        ("zoom", "Zoom"),
        ("skype", "Skype"),
        ("opera", "Opera GX"),
        ("chrome", "Chrome"),
        ("msedge", "Edge"),
        ("firefox", "Firefox"),
        ("steam", "Steam"),
        ("soundrecorder", "Ses Kaydedici"),
    ] {
        if n.contains(k) {
            return v.to_string();
        }
    }
    raw.to_string()
}

fn scan() -> CallState {
    let Ok(root) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(BASE) else {
        return CallState::default();
    };
    let mut best: Option<(i64, String)> = None;
    let mut consider = |since: i64, name: String| {
        if name.is_empty() || name.to_lowercase().contains("nimra") {
            return;
        }
        if best.as_ref().map_or(true, |(s, _)| since < *s) {
            best = Some((since, name));
        }
    };

    for name in root.enum_keys().flatten() {
        if name == "NonPackaged" {
            let Ok(np) = root.open_subkey(&name) else { continue };
            for sub in np.enum_keys().flatten() {
                let Ok(k) = np.open_subkey(&sub) else { continue };
                if let Some(since) = in_use_since(&k) {
                    let path = sub.replace('#', "\\");
                    let stem = Path::new(&path)
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();
                    consider(since, nice_name(&stem));
                }
            }
        } else if let Ok(k) = root.open_subkey(&name) {
            if let Some(since) = in_use_since(&k) {
                let pkg = name.split('_').next().unwrap_or(&name);
                let short = pkg.rsplit('.').next().unwrap_or(pkg);
                consider(since, nice_name(short));
            }
        }
    }
    match best {
        Some((since, app)) => CallState { active: true, app, since_ms: since },
        None => CallState::default(),
    }
}

pub fn spawn_watcher(app: AppHandle) {
    std::thread::spawn(move || {
        let mut last = CallState::default();
        loop {
            let st = scan();
            if st != last {
                if let Ok(mut l) = app.state::<Latest>().call.lock() {
                    *l = st.clone();
                }
                let _ = app.emit("call", &st);
                last = st;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

#[tauri::command]
pub fn get_call(latest: tauri::State<'_, Latest>) -> CallState {
    latest.call.lock().map(|c| c.clone()).unwrap_or_default()
}
