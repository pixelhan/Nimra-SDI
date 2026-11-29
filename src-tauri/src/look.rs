use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};

static SAMPLING: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);

#[tauri::command]
pub fn set_capture_hidden(window: WebviewWindow, hidden: bool) -> Result<(), String> {
    window.set_content_protected(hidden).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn set_bg_sampling(app: AppHandle, on: bool) {
    SAMPLING.store(on, Ordering::Relaxed);
    if on && !STARTED.swap(true, Ordering::Relaxed) {
        std::thread::spawn(move || sampler(app));
    }
}

fn sampler(app: AppHandle) {
    let mut last: Option<[u8; 3]> = None;
    let mut avg: Option<[f32; 3]> = None;
    loop {
        std::thread::sleep(Duration::from_millis(1000));
        if !SAMPLING.load(Ordering::Relaxed) {
            last = None;
            avg = None;
            continue;
        }
        let Some(win) = app.get_webview_window(crate::WINDOW_LABEL) else { continue };
        let (Ok(pos), Ok(size)) = (win.outer_position(), win.outer_size()) else { continue };
        let (x, y, w) = (pos.x, pos.y, size.width as i32);
        const SIDE: i32 = 90;
        const ROWS: i32 = 3;
        let mut acc = [0u64; 4];
        for (sx, sw) in [(x - SIDE, SIDE), (x + w, SIDE)] {
            if let Some(a) = sum_region(sx, y, sw, ROWS) {
                for i in 0..4 {
                    acc[i] += a[i];
                }
            }
        }
        if acc[3] == 0 {
            continue;
        }
        let now = [
            (acc[0] / acc[3]) as f32,
            (acc[1] / acc[3]) as f32,
            (acc[2] / acc[3]) as f32,
        ];
        let mut a = now;
        if let Some(p) = avg {
            for i in 0..3 {
                a[i] = p[i] * 0.6 + now[i] * 0.4;
            }
        }
        avg = Some(a);
        let c = [a[0].round() as u8, a[1].round() as u8, a[2].round() as u8];
        let changed = match last {
            None => true,
            Some(l) => (0..3).map(|i| (l[i] as i32 - c[i] as i32).abs()).sum::<i32>() > 36,
        };
        if changed {
            last = Some(c);
            let _ = app.emit("bg-color", c);
        }
    }
}

fn sum_region(x: i32, y: i32, w: i32, h: i32) -> Option<[u64; 4]> {
    if w <= 0 || h <= 0 {
        return None;
    }
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return None;
        }
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp.into());
        let ok = BitBlt(mem, 0, 0, w, h, Some(screen), x, y, SRCCOPY).is_ok();
        let mut out = None;
        if ok {
            let mut bi = BITMAPINFO::default();
            bi.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            };
            let mut buf = vec![0u8; (w * h * 4) as usize];
            SelectObject(mem, old);
            let lines = GetDIBits(mem, bmp, 0, h as u32, Some(buf.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
            if lines > 0 {
                let mut a = [0u64; 4];
                for px in buf.chunks_exact(4) {
                    a[0] += px[2] as u64;
                    a[1] += px[1] as u64;
                    a[2] += px[0] as u64;
                    a[3] += 1;
                }
                out = Some(a);
            }
        } else {
            SelectObject(mem, old);
        }
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        out
    }
}

#[tauri::command]
pub fn set_memory_low(window: WebviewWindow, low: bool) {
    let _ = window.with_webview(move |wv| unsafe {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
        };
        use windows::core::Interface;
        if let Ok(core) = wv.controller().CoreWebView2() {
            if let Ok(c) = core.cast::<ICoreWebView2_19>() {
                let level = if low {
                    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
                } else {
                    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
                };
                let _ = c.SetMemoryUsageTargetLevel(level);
            }
        }
    });
}
