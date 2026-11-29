use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager as SessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};
use windows::Storage::Streams::{DataReader, IInputStream, IRandomAccessStreamReference};
use windows_core::Interface;
use windows_future::IAsyncOperation;

use crate::system::com_init;
use crate::Latest;

#[derive(Serialize, Clone, Default, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct MediaState {
    pub has: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub app: String,
    pub playing: bool,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub track_key: String,
}

fn manager() -> windows::core::Result<SessionManager> {
    SessionManager::RequestAsync()?.join()
}

fn now_filetime() -> i64 {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    (d.as_nanos() / 100) as i64 + 116_444_736_000_000_000
}

pub(crate) fn read_art(r: &IRandomAccessStreamReference) -> Option<String> {
    let stream = r.OpenReadAsync().ok()?.join().ok()?;
    let size = stream.Size().ok()? as u32;
    if size == 0 || size > 8_000_000 {
        return None;
    }
    let mime = stream
        .ContentType()
        .map(|c| c.to_string())
        .ok()
        .filter(|m| m.starts_with("image/"))
        .unwrap_or_else(|| "image/png".into());
    let input: IInputStream = stream.cast().ok()?;
    let reader = DataReader::CreateDataReader(&input).ok()?;
    reader
        .LoadAsync(size)
        .ok()?
        .cast::<IAsyncOperation<u32>>()
        .ok()?
        .join()
        .ok()?;
    let mut buf = vec![0u8; size as usize];
    reader.ReadBytes(&mut buf).ok()?;
    Some(format!("data:{};base64,{}", mime, B64.encode(buf)))
}

fn read(mgr: &SessionManager, last_key: &mut String, art: &mut Option<String>) -> (MediaState, bool) {
    let Ok(sess) = mgr.GetCurrentSession() else {
        let changed = art.is_some();
        *art = None;
        last_key.clear();
        return (MediaState::default(), changed);
    };
    let mut m = MediaState { has: true, ..Default::default() };
    m.app = sess.SourceAppUserModelId().map(|s| s.to_string()).unwrap_or_default();

    let mut art_changed = false;
    if let Ok(props) = sess.TryGetMediaPropertiesAsync().and_then(|op| op.join()) {
        m.title = props.Title().map(|s| s.to_string()).unwrap_or_default();
        m.artist = props.Artist().map(|s| s.to_string()).unwrap_or_default();
        m.album = props.AlbumTitle().map(|s| s.to_string()).unwrap_or_default();
        let key = format!("{}|{}|{}|{}", m.app, m.title, m.artist, m.album);
        if key != *last_key {
            *last_key = key;
            *art = props.Thumbnail().ok().and_then(|t| read_art(&t));
            art_changed = true;
        }
    }
    m.track_key = last_key.clone();

    if let Ok(info) = sess.GetPlaybackInfo() {
        m.playing = info.PlaybackStatus().map(|s| s == PlaybackStatus::Playing).unwrap_or(false);
    }
    if let Ok(tl) = sess.GetTimelineProperties() {
        let end = tl.EndTime().map(|t| t.Duration).unwrap_or(0);
        let mut pos = tl.Position().map(|t| t.Duration).unwrap_or(0);
        if m.playing {
            if let Ok(lu) = tl.LastUpdatedTime() {
                let dt = now_filetime() - lu.UniversalTime;
                if dt > 0 && dt < 36_000_000_000 {
                    pos += dt;
                }
            }
        }
        if end > 0 {
            pos = pos.min(end);
        }
        m.position_ms = pos.max(0) / 10_000;
        m.duration_ms = end.max(0) / 10_000;
    }
    (m, art_changed)
}

pub fn spawn_watcher(app: AppHandle) {
    std::thread::spawn(move || {
        com_init();
        let mut mgr: Option<SessionManager> = None;
        let mut last: Option<MediaState> = None;
        let mut last_key = String::new();
        let mut art: Option<String> = None;

        loop {
            if mgr.is_none() {
                mgr = manager().ok();
            }
            if let Some(m) = mgr.as_ref() {
                let (st, art_changed) = read(m, &mut last_key, &mut art);
                if art_changed {
                    if let Ok(mut a) = app.state::<Latest>().art.lock() {
                        *a = art.clone();
                    }
                    let _ = app.emit("media-art", &art);
                }
                if last.as_ref() != Some(&st) {
                    if let Ok(mut l) = app.state::<Latest>().media.lock() {
                        *l = st.clone();
                    }
                    let _ = app.emit("media-state", &st);
                    last = Some(st);
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}

#[tauri::command]
pub fn get_media_state(latest: tauri::State<'_, Latest>) -> MediaState {
    latest.media.lock().map(|s| s.clone()).unwrap_or_default()
}

#[tauri::command]
pub fn get_media_art(latest: tauri::State<'_, Latest>) -> Option<String> {
    latest.art.lock().ok().and_then(|a| a.clone())
}

#[tauri::command]
pub async fn media_control(action: String) -> Result<(), String> {
    com_init();
    let sess = manager()
        .and_then(|m| m.GetCurrentSession())
        .map_err(|_| "Çalan medya yok".to_string())?;
    let op = match action.as_str() {
        "toggle" => sess.TryTogglePlayPauseAsync(),
        "next" => sess.TrySkipNextAsync(),
        "prev" => sess.TrySkipPreviousAsync(),
        _ => return Err(format!("Bilinmeyen komut: {action}")),
    }
    .map_err(|e| e.to_string())?;
    op.join().map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
pub async fn media_seek(ms: i64) -> Result<(), String> {
    com_init();
    let sess = manager()
        .and_then(|m| m.GetCurrentSession())
        .map_err(|_| "Çalan medya yok".to_string())?;
    sess.TryChangePlaybackPositionAsync(ms.max(0) * 10_000)
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|e| e.to_string())?;
    Ok(())
}
