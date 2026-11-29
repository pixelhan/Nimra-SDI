use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileInfo {
    pub path: String,
    pub name: String,
    pub size: u64,
    pub is_dir: bool,
}

#[tauri::command]
pub fn file_info(paths: Vec<String>) -> Vec<FileInfo> {
    paths
        .into_iter()
        .filter_map(|p| {
            let md = std::fs::metadata(&p).ok()?;
            let name = PathBuf::from(&p).file_name()?.to_string_lossy().to_string();
            Some(FileInfo {
                size: if md.is_dir() { 0 } else { md.len() },
                is_dir: md.is_dir(),
                path: p,
                name,
            })
        })
        .collect()
}

fn existing(path: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(path);
    if p.is_absolute() && p.exists() {
        Ok(p)
    } else {
        Err("Dosya bulunamadı (taşınmış ya da silinmiş olabilir)".into())
    }
}

#[tauri::command]
pub fn open_path(path: String) -> Result<(), String> {
    let p = existing(&path)?;
    Command::new("explorer")
        .raw_arg(format!("\"{}\"", p.display()))
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn reveal_path(path: String) -> Result<(), String> {
    let p = existing(&path)?;
    Command::new("explorer")
        .raw_arg(format!("/select,\"{}\"", p.display()))
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn start_drag_out(window: tauri::WebviewWindow, paths: Vec<String>) -> Result<(), String> {
    let files: Vec<PathBuf> = paths
        .iter()
        .filter_map(|p| existing(p).ok())
        .collect();
    if files.is_empty() {
        return Err("Dosya bulunamadı".into());
    }
    let w = window.clone();
    window
        .run_on_main_thread(move || {
            let icon = include_bytes!("../icons/64x64.png").to_vec();
            let _ = drag::start_drag(
                &w,
                drag::DragItem::Files(files),
                drag::Image::Raw(icon),
                |_, _| {},
                drag::Options {
                    mode: drag::DragMode::Copy,
                    ..Default::default()
                },
            );
        })
        .map_err(|e| e.to_string())
}
