use std::borrow::Cow;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use arboard::{Clipboard, ImageData};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use windows::core::w;
use windows::Win32::System::DataExchange::{
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, RegisterClipboardFormatW,
};

const MAX_ITEMS: usize = 30;
const MAX_IMAGES: usize = 6;
const MAX_TEXT: usize = 100_000;

enum Kind {
    Text(String),
    Image { w: usize, h: usize, rgba: Vec<u8>, thumb: String },
}

struct Item {
    id: u64,
    ts: i64,
    kind: Kind,
    secret: bool,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ClipView {
    pub id: u64,
    pub kind: &'static str,
    pub text: String,
    pub thumb: Option<String>,
    pub ts: i64,
    pub sensitive: bool,
}

#[derive(Default)]
pub struct ClipStore {
    items: Mutex<Vec<Item>>,
    next_id: Mutex<u64>,
    own_seq: Mutex<u32>,
    secret_secs: Mutex<Option<u64>>,
}

fn looks_secret(t: &str) -> bool {
    let t = t.trim();
    let n = t.chars().count();
    if !(8..=64).contains(&n) || t.chars().any(char::is_whitespace) {
        return false;
    }
    let l = t.to_lowercase();
    if l.contains("://") || l.starts_with("www.") || t.starts_with('#') || t.contains('\\')
        || t.matches('/').count() >= 2
        || (t.contains('@') && t.rsplit('@').next().map(|d| d.contains('.')).unwrap_or(false))
    {
        return false;
    }
    let classes = [
        t.chars().any(|c| c.is_lowercase()),
        t.chars().any(|c| c.is_uppercase()),
        t.chars().any(|c| c.is_ascii_digit()),
        t.chars().any(|c| !c.is_alphanumeric()),
    ];
    classes.iter().filter(|x| **x).count() >= 3
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn excluded() -> bool {
    unsafe {
        [
            RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")),
            RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
            RegisterClipboardFormatW(w!("Clipboard Viewer Ignore")),
        ]
        .into_iter()
        .any(|f| f != 0 && IsClipboardFormatAvailable(f).is_ok())
    }
}

fn thumbnail(w: usize, h: usize, rgba: &[u8]) -> Option<String> {
    if w == 0 || h == 0 || rgba.len() < w * h * 4 {
        return None;
    }
    let scale = (160.0 / w as f32).min(96.0 / h as f32).min(1.0);
    let tw = ((w as f32 * scale).round() as usize).max(1);
    let th = ((h as f32 * scale).round() as usize).max(1);
    let mut out = vec![0u8; tw * th * 4];
    for y in 0..th {
        let sy = (y * h / th).min(h - 1);
        for x in 0..tw {
            let sx = (x * w / tw).min(w - 1);
            let si = (sy * w + sx) * 4;
            let di = (y * tw + x) * 4;
            out[di..di + 4].copy_from_slice(&rgba[si..si + 4]);
        }
    }
    let mut buf = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut buf, tw as u32, th as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut wr = enc.write_header().ok()?;
        wr.write_image_data(&out).ok()?;
    }
    Some(format!("data:image/png;base64,{}", B64.encode(buf)))
}

impl ClipStore {
    fn view(&self) -> Vec<ClipView> {
        let items = self.items.lock().unwrap();
        items
            .iter()
            .map(|i| match &i.kind {
                Kind::Text(t) => ClipView {
                    id: i.id,
                    kind: "text",
                    text: if i.secret { "•".repeat(t.chars().count().min(12)) } else { t.chars().take(300).collect() },
                    thumb: None,
                    ts: i.ts,
                    sensitive: i.secret,
                },
                Kind::Image { w, h, thumb, .. } => ClipView {
                    id: i.id,
                    kind: "image",
                    text: format!("Görsel · {w}×{h}"),
                    thumb: Some(thumb.clone()),
                    ts: i.ts,
                    sensitive: false,
                },
            })
            .collect()
    }

    fn push(&self, kind: Kind, secret: bool) -> u64 {
        let mut items = self.items.lock().unwrap();
        if let Kind::Text(t) = &kind {
            if let Some(pos) = items.iter().position(|i| matches!(&i.kind, Kind::Text(x) if x == t)) {
                let mut it = items.remove(pos);
                it.ts = now_ms();
                let id = it.id;
                items.insert(0, it);
                return id;
            }
        }
        let id = {
            let mut n = self.next_id.lock().unwrap();
            *n += 1;
            *n
        };
        items.insert(0, Item { id, ts: now_ms(), kind, secret });
        let mut images = 0;
        items.retain(|i| {
            if matches!(i.kind, Kind::Image { .. }) {
                images += 1;
                images <= MAX_IMAGES
            } else {
                true
            }
        });
        items.truncate(MAX_ITEMS);
        id
    }

    fn secret_timeout(&self) -> u64 {
        self.secret_secs.lock().unwrap().unwrap_or(30)
    }
}

fn schedule_secret_wipe(app: &AppHandle, id: u64) {
    let secs = app.state::<ClipStore>().secret_timeout();
    if secs == 0 {
        return;
    }
    let seq = unsafe { GetClipboardSequenceNumber() };
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(secs));
        let store = app.state::<ClipStore>();
        if unsafe { GetClipboardSequenceNumber() } == seq {
            if let Ok(mut cb) = Clipboard::new() {
                let _ = cb.clear();
                *store.own_seq.lock().unwrap() = unsafe { GetClipboardSequenceNumber() };
            }
        }
        store.items.lock().unwrap().retain(|i| i.id != id);
        emit(&app);
        let _ = app.emit("clip-wiped", secs);
    });
}

#[tauri::command]
pub fn set_secret_timeout(app: AppHandle, secs: u64) {
    *app.state::<ClipStore>().secret_secs.lock().unwrap() = Some(secs);
}

fn emit(app: &AppHandle) {
    let list = app.state::<ClipStore>().view();
    let _ = app.emit("clips", list);
}

pub fn spawn_watcher(app: AppHandle) {
    std::thread::spawn(move || {
        let mut last = unsafe { GetClipboardSequenceNumber() };
        loop {
            std::thread::sleep(Duration::from_millis(300));
            let seq = unsafe { GetClipboardSequenceNumber() };
            if seq == last {
                continue;
            }
            let store = app.state::<ClipStore>();
            if seq == *store.own_seq.lock().unwrap() || excluded() {
                last = seq;
                continue;
            }
            let Ok(mut cb) = Clipboard::new() else { continue };
            let kind = match cb.get_text() {
                Ok(t) if !t.trim().is_empty() && t.len() <= MAX_TEXT => Some(Kind::Text(t)),
                Ok(_) => None,
                Err(arboard::Error::ClipboardOccupied) => continue,
                Err(_) => match cb.get_image() {
                    Ok(img) if img.width * img.height <= 6000 * 6000 => {
                        let rgba = img.bytes.into_owned();
                        thumbnail(img.width, img.height, &rgba).map(|thumb| Kind::Image {
                            w: img.width,
                            h: img.height,
                            rgba,
                            thumb,
                        })
                    }
                    Err(arboard::Error::ClipboardOccupied) => continue,
                    _ => None,
                },
            };
            last = seq;
            if let Some(k) = kind {
                let secret = store.secret_timeout() > 0 && matches!(&k, Kind::Text(t) if looks_secret(t));
                let id = store.push(k, secret);
                emit(&app);
                if secret {
                    schedule_secret_wipe(&app, id);
                }
            }
        }
    });
}

#[tauri::command]
pub fn get_clips(store: tauri::State<'_, ClipStore>) -> Vec<ClipView> {
    store.view()
}

#[tauri::command]
pub fn clip_copy(app: AppHandle, id: u64) -> Result<(), String> {
    let store = app.state::<ClipStore>();
    {
        let mut items = store.items.lock().unwrap();
        let pos = items.iter().position(|i| i.id == id).ok_or("Öğe bulunamadı")?;
        let mut cb = Clipboard::new().map_err(|e| e.to_string())?;
        match &items[pos].kind {
            Kind::Text(t) => cb.set_text(t.clone()).map_err(|e| e.to_string())?,
            Kind::Image { w, h, rgba, .. } => cb
                .set_image(ImageData { width: *w, height: *h, bytes: Cow::Borrowed(rgba) })
                .map_err(|e| e.to_string())?,
        }
        *store.own_seq.lock().unwrap() = unsafe { GetClipboardSequenceNumber() };
        let mut it = items.remove(pos);
        it.ts = now_ms();
        let secret = it.secret;
        items.insert(0, it);
        drop(items);
        if secret {
            schedule_secret_wipe(&app, id);
        }
    }
    emit(&app);
    Ok(())
}

#[tauri::command]
pub fn clip_delete(app: AppHandle, id: u64) {
    app.state::<ClipStore>().items.lock().unwrap().retain(|i| i.id != id);
    emit(&app);
}

#[tauri::command]
pub fn clip_clear(app: AppHandle) {
    app.state::<ClipStore>().items.lock().unwrap().clear();
    emit(&app);
}
