use std::cell::Cell;
use std::sync::Mutex;

use tauri::{AppHandle, Emitter, WebviewWindow};
use windows::core::{implement, Ref, BOOL};
use windows::Win32::Foundation::{HWND, LPARAM, POINTL};
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, CF_HDROP,
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::EnumChildWindows;

#[implement(IDropTarget)]
struct ShelfTarget {
    app: AppHandle,
    valid: Cell<bool>,
}

fn paths_from(obj: &IDataObject) -> Vec<String> {
    let fmt = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let mut out = Vec::new();
    unsafe {
        let Ok(mut medium) = obj.GetData(&fmt) else {
            return out;
        };
        let hdrop = HDROP(medium.u.hGlobal.0);
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            DragQueryFileW(hdrop, i, Some(&mut buf));
            out.push(String::from_utf16_lossy(&buf[..len]));
        }
        ReleaseStgMedium(&mut medium);
    }
    out
}

fn effect(valid: bool) -> DROPEFFECT {
    if valid {
        DROPEFFECT_COPY
    } else {
        DROPEFFECT_NONE
    }
}

impl IDropTarget_Impl for ShelfTarget_Impl {
    fn DragEnter(
        &self,
        pdataobj: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let valid = pdataobj.ok().map(|o| !paths_from(o).is_empty()).unwrap_or(false);
        self.valid.set(valid);
        unsafe { *pdweffect = effect(valid) };
        if valid {
            let _ = self.app.emit("shelf-drag", "enter");
        }
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        unsafe { *pdweffect = effect(self.valid.get()) };
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        if self.valid.replace(false) {
            let _ = self.app.emit("shelf-drag", "leave");
        }
        Ok(())
    }

    fn Drop(
        &self,
        pdataobj: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let paths = pdataobj.ok().map(paths_from).unwrap_or_default();
        self.valid.set(false);
        unsafe { *pdweffect = effect(!paths.is_empty()) };
        let _ = self.app.emit("shelf-drag", "leave");
        if !paths.is_empty() {
            let _ = self.app.emit("shelf-drop", paths);
        }
        Ok(())
    }
}

fn child_windows(parent: HWND) -> Vec<HWND> {
    unsafe extern "system" fn collect(h: HWND, l: LPARAM) -> BOOL {
        let list = unsafe { &mut *(l.0 as *mut Vec<HWND>) };
        list.push(h);
        BOOL(1)
    }
    let mut list: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumChildWindows(Some(parent), Some(collect), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

static REGISTERED: Mutex<Vec<isize>> = Mutex::new(Vec::new());

#[tauri::command]
pub fn install_drop_targets(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    let raw = window.hwnd().map_err(|e| e.to_string())?.0 as isize;
    window
        .run_on_main_thread(move || {
            let top = HWND(raw as *mut core::ffi::c_void);
            let Ok(mut done) = REGISTERED.lock() else { return };
            let fresh: Vec<HWND> = std::iter::once(top)
                .chain(child_windows(top))
                .filter(|h| !done.contains(&(h.0 as isize)))
                .collect();
            if fresh.is_empty() {
                return;
            }
            let target: IDropTarget = ShelfTarget { app, valid: Cell::new(false) }.into();
            for h in fresh {
                unsafe {
                    let _ = RevokeDragDrop(h);
                    if RegisterDragDrop(h, &target).is_ok() {
                        done.push(h.0 as isize);
                    }
                }
            }
        })
        .map_err(|e| e.to_string())
}
