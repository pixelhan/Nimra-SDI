use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eCapture, eCommunications, eConsole, eRender, EDataFlow, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator,
};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

use crate::Latest;

#[derive(Serialize, Clone, Default, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SysState {
    pub volume: u8,
    pub muted: bool,
    pub mic_muted: Option<bool>,
    pub device: String,
    pub battery: Option<u8>,
    pub charging: bool,
    pub battery_secs: Option<u32>,
    pub brightness: Option<u8>,
}

pub fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn enumerator() -> windows::core::Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

fn device_id(d: &IMMDevice) -> String {
    unsafe {
        match d.GetId() {
            Ok(p) => {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as *const _));
                s
            }
            Err(_) => String::new(),
        }
    }
}

fn device_name(d: &IMMDevice) -> String {
    unsafe {
        let Ok(store) = d.OpenPropertyStore(STGM_READ) else {
            return String::new();
        };
        let Ok(mut pv) = store.GetValue(&PKEY_Device_FriendlyName) else {
            return String::new();
        };
        let name = match PropVariantToStringAlloc(&pv) {
            Ok(p) => {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as *const _));
                s
            }
            Err(_) => String::new(),
        };
        let _ = PropVariantClear(&mut pv);
        name
    }
}

fn endpoint_volume(d: &IMMDevice) -> Option<IAudioEndpointVolume> {
    unsafe { d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok() }
}

struct Endpoint {
    flow: EDataFlow,
    id: String,
    name: String,
    vol: Option<IAudioEndpointVolume>,
}

impl Endpoint {
    fn new(flow: EDataFlow) -> Self {
        Self { flow, id: String::new(), name: String::new(), vol: None }
    }

    fn refresh(&mut self, en: &IMMDeviceEnumerator) {
        match unsafe { en.GetDefaultAudioEndpoint(self.flow, eConsole) } {
            Ok(dev) => {
                let id = device_id(&dev);
                if id != self.id {
                    self.id = id;
                    self.name = device_name(&dev);
                    self.vol = endpoint_volume(&dev);
                }
            }
            Err(_) => {
                self.id.clear();
                self.name.clear();
                self.vol = None;
            }
        }
    }

    fn level(&self) -> Option<u8> {
        let v = self.vol.as_ref()?;
        let f = unsafe { v.GetMasterVolumeLevelScalar() }.ok()?;
        Some((f * 100.0).round().clamp(0.0, 100.0) as u8)
    }

    fn muted(&self) -> Option<bool> {
        let v = self.vol.as_ref()?;
        unsafe { v.GetMute() }.ok().map(|b| b.as_bool())
    }
}

fn read_power(st: &mut SysState) {
    let mut p = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut p) }.is_err() {
        return;
    }
    let no_battery = p.BatteryFlag & 128 != 0 || p.BatteryLifePercent == 255;
    st.battery = if no_battery { None } else { Some(p.BatteryLifePercent.min(100)) };
    st.charging = p.ACLineStatus == 1;
    st.battery_secs = if no_battery || p.BatteryLifeTime == u32::MAX {
        None
    } else {
        Some(p.BatteryLifeTime)
    };
}

#[derive(Deserialize)]
#[serde(rename = "WmiMonitorBrightness")]
#[serde(rename_all = "PascalCase")]
struct WmiMonitorBrightness {
    current_brightness: u8,
}

fn spawn_brightness_reader(shared: Arc<Mutex<Option<u8>>>) {
    std::thread::spawn(move || {
        let Ok(com) = wmi::COMLibrary::new() else { return };
        let Ok(con) = wmi::WMIConnection::with_namespace_path("ROOT\\WMI", com) else {
            return;
        };
        loop {
            let v = con
                .query::<WmiMonitorBrightness>()
                .ok()
                .and_then(|r| r.first().map(|b| b.current_brightness.min(100)));
            if let Ok(mut s) = shared.lock() {
                *s = v;
            }
            std::thread::sleep(if v.is_some() {
                Duration::from_millis(300)
            } else {
                Duration::from_secs(15)
            });
        }
    });
}

pub fn spawn_watcher(app: AppHandle) {
    let brightness = Arc::new(Mutex::new(None));
    spawn_brightness_reader(brightness.clone());

    std::thread::spawn(move || {
        com_init();
        let mut en = enumerator().ok();
        let mut out = Endpoint::new(eRender);
        let mut mic = Endpoint::new(eCapture);
        let mut power = SysState::default();
        let mut last: Option<SysState> = None;
        let mut tick: u32 = 0;

        loop {
            if en.is_none() {
                en = enumerator().ok();
            }
            let mut st = SysState::default();
            if let Some(e) = en.as_ref() {
                out.refresh(e);
                if tick % 3 == 0 {
                    mic.refresh(e);
                }
            }
            st.device = out.name.clone();
            st.volume = out.level().unwrap_or(0);
            st.muted = out.muted().unwrap_or(false);
            st.mic_muted = mic.muted();

            if tick % 10 == 0 {
                read_power(&mut power);
            }
            st.battery = power.battery;
            st.charging = power.charging;
            st.battery_secs = power.battery_secs;
            st.brightness = brightness.lock().ok().and_then(|b| *b);

            if last.as_ref() != Some(&st) {
                if let Ok(mut l) = app.state::<Latest>().sys.lock() {
                    *l = st.clone();
                }
                let _ = app.emit("sys-state", &st);
                last = Some(st);
            }

            tick = tick.wrapping_add(1);
            std::thread::sleep(Duration::from_millis(150));
        }
    });
}

#[tauri::command]
pub fn get_sys_state(latest: tauri::State<'_, Latest>) -> SysState {
    latest.sys.lock().map(|s| s.clone()).unwrap_or_default()
}

#[tauri::command]
pub async fn set_volume(volume: u8) -> Result<(), String> {
    com_init();
    let en = enumerator().map_err(|e| e.to_string())?;
    let dev = unsafe { en.GetDefaultAudioEndpoint(eRender, eConsole) }.map_err(|e| e.to_string())?;
    let v = endpoint_volume(&dev).ok_or("Ses cihazı bulunamadı")?;
    unsafe {
        v.SetMasterVolumeLevelScalar(volume.min(100) as f32 / 100.0, std::ptr::null())
            .map_err(|e| e.to_string())?;
        if volume > 0 {
            let _ = v.SetMute(false, std::ptr::null());
        }
    }
    Ok(())
}

pub fn volume_key(dir: i32) -> Result<(), String> {
    let en = enumerator().map_err(|e| e.to_string())?;
    let dev = unsafe { en.GetDefaultAudioEndpoint(eRender, eConsole) }.map_err(|e| e.to_string())?;
    let v = endpoint_volume(&dev).ok_or("Ses cihazı bulunamadı")?;
    unsafe {
        match dir {
            1 | -1 => {
                let cur = v.GetMasterVolumeLevelScalar().map_err(|e| e.to_string())?;
                let pct = ((cur * 100.0).round() as i32 + dir * 2).clamp(0, 100);
                if dir > 0 {
                    let _ = v.SetMute(false, std::ptr::null());
                }
                v.SetMasterVolumeLevelScalar(pct as f32 / 100.0, std::ptr::null()).map_err(|e| e.to_string())?;
            }
            _ => {
                let m = v.GetMute().map(|b| b.as_bool()).unwrap_or(false);
                v.SetMute(!m, std::ptr::null()).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

pub fn toggle_mic_inner() -> Result<bool, String> {
    com_init();
    let en = enumerator().map_err(|e| e.to_string())?;
    let mut devices: Vec<IMMDevice> = Vec::new();
    let mut ids: Vec<String> = Vec::new();
    for role in [eConsole, eCommunications] {
        if let Ok(d) = unsafe { en.GetDefaultAudioEndpoint(eCapture, role) } {
            let id = device_id(&d);
            if !ids.contains(&id) {
                ids.push(id);
                devices.push(d);
            }
        }
    }
    let first = devices.first().and_then(endpoint_volume).ok_or("Mikrofon bulunamadı")?;
    let muted = unsafe { first.GetMute() }.map(|b| b.as_bool()).unwrap_or(false);
    let target = !muted;
    for d in &devices {
        if let Some(v) = endpoint_volume(d) {
            unsafe {
                let _ = v.SetMute(target, std::ptr::null());
            }
        }
    }
    Ok(target)
}

#[tauri::command]
pub async fn toggle_mic() -> Result<bool, String> {
    toggle_mic_inner()
}
