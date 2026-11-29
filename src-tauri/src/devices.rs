use std::collections::HashMap;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use windows::core::{GUID, HSTRING, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_PropertyW, CM_Get_Device_ID_ListW, CM_Get_Device_ID_List_SizeW, CM_Locate_DevNodeW,
    CM_GETIDLIST_FILTER_ENUMERATOR, CM_GETIDLIST_FILTER_PRESENT, CM_LOCATE_DEVNODE_NORMAL, CR_SUCCESS,
};
use windows::Win32::Devices::Properties::{DEVPKEY_Device_FriendlyName, DEVPROPTYPE};
use windows::Win32::Foundation::{CloseHandle, DEVPROPKEY};
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    BusTypeUsb, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageDeviceProperty, IOCTL_STORAGE_QUERY_PROPERTY,
    STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;

fn net_totals() -> Option<(u64, u64)> {
    unsafe {
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table).is_err() || table.is_null() {
            return None;
        }
        let n = (*table).NumEntries as usize;
        let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), n);
        let (mut down, mut up) = (0u64, 0u64);
        for r in rows {
            let hardware = r.InterfaceAndOperStatusFlags._bitfield & 1 != 0;
            if hardware && r.OperStatus == IfOperStatusUp && r.Type != 24 {
                down += r.InOctets;
                up += r.OutOctets;
            }
        }
        FreeMibTable(table as *const _);
        Some((down, up))
    }
}

pub struct NetMeter {
    last: Option<(u64, u64, Instant)>,
}

impl NetMeter {
    pub fn new() -> Self {
        Self { last: None }
    }

    pub fn sample(&mut self) -> (u64, u64) {
        let Some((d, u)) = net_totals() else { return (0, 0) };
        let now = Instant::now();
        let rate = match self.last {
            Some((ld, lu, lt)) => {
                let s = now.duration_since(lt).as_secs_f64().max(0.001);
                ((d.saturating_sub(ld) as f64 / s) as u64, (u.saturating_sub(lu) as f64 / s) as u64)
            }
            None => (0, 0),
        };
        self.last = Some((d, u, now));
        rate
    }
}

#[derive(Serialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Drive {
    pub letter: String,
    pub label: String,
    pub total: u64,
    pub free: u64,
    pub kind: String,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn is_usb_bus(letter: char) -> bool {
    unsafe {
        let path = wide(&format!("\\\\.\\{letter}:"));
        let Ok(h) = CreateFileW(
            PCWSTR(path.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        ) else {
            return false;
        };
        let query = STORAGE_PROPERTY_QUERY {
            PropertyId: StorageDeviceProperty,
            QueryType: PropertyStandardQuery,
            ..Default::default()
        };
        let mut buf = [0u8; 1024];
        let mut ret = 0u32;
        let ok = DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&query as *const _ as *const core::ffi::c_void),
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            buf.len() as u32,
            Some(&mut ret),
            None,
        )
        .is_ok();
        let _ = CloseHandle(h);
        if !ok || (ret as usize) < std::mem::size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
            return false;
        }
        let desc = &*(buf.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR);
        desc.BusType == BusTypeUsb
    }
}

fn list_drives() -> Vec<Drive> {
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root = HSTRING::from(format!("{letter}:\\"));
        let ty = unsafe { GetDriveTypeW(&root) };
        let kind = match ty {
            DRIVE_REMOVABLE => "usb",
            DRIVE_FIXED if letter != 'C' && is_usb_bus(letter) => "external",
            _ => continue,
        };
        let (mut free, mut total) = (0u64, 0u64);
        if unsafe { GetDiskFreeSpaceExW(&root, Some(&mut free), Some(&mut total), None) }.is_err() {
            continue;
        }
        let mut name = [0u16; 128];
        let _ = unsafe { GetVolumeInformationW(&root, Some(&mut name), None, None, None, None) };
        let n = name.iter().position(|c| *c == 0).unwrap_or(name.len());
        let label = String::from_utf16_lossy(&name[..n]);
        out.push(Drive {
            letter: format!("{letter}:"),
            label: if label.is_empty() { if kind == "usb" { "USB Bellek".into() } else { "Harici Disk".into() } } else { label },
            total,
            free,
            kind: kind.into(),
        });
    }
    out
}

#[derive(Default)]
pub struct DevicesState {
    drives: std::sync::Mutex<Vec<Drive>>,
    bt: std::sync::Mutex<Vec<BtBattery>>,
}

#[tauri::command]
pub fn get_drives(app: AppHandle) -> Vec<Drive> {
    app.state::<DevicesState>().drives.lock().map(|d| d.clone()).unwrap_or_default()
}

#[tauri::command]
pub fn open_drive(letter: String) -> Result<(), String> {
    let l = letter.trim_end_matches(['\\', ':']).chars().next().ok_or("Geçersiz sürücü")?;
    if !l.is_ascii_alphabetic() {
        return Err("Geçersiz sürücü".into());
    }
    crate::shelf::open_path(format!("{l}:\\"))
}

#[tauri::command]
pub async fn eject_drive(letter: String) -> Result<(), String> {
    let l = letter.trim_end_matches(['\\', ':']).chars().next().ok_or("Geçersiz sürücü")?;
    if !l.is_ascii_alphabetic() {
        return Err("Geçersiz sürücü".into());
    }
    let script = format!(
        "(New-Object -ComObject Shell.Application).Namespace(17).ParseName('{l}:').InvokeVerb('Eject')"
    );
    let _ = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let root = HSTRING::from(format!("{l}:\\"));
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(250));
        let mask = unsafe { GetLogicalDrives() };
        let present = mask & (1 << (l.to_ascii_uppercase() as u8 - b'A')) != 0
            && unsafe { GetDriveTypeW(&root) } > 1;
        if !present {
            return Ok(());
        }
    }
    Err("Çıkarılamadı: sürücüde açık bir dosya ya da pencere olabilir".into())
}

#[derive(Serialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct BtBattery {
    pub name: String,
    pub battery: u8,
    pub detail: Option<String>,
    pub charging: bool,
    pub phone: bool,
}

const BT_BATTERY_KEY: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5),
    pid: 2,
};

fn device_ids(enumerator: &str) -> Vec<String> {
    unsafe {
        let filter = HSTRING::from(enumerator);
        let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
        let mut len = 0u32;
        if CM_Get_Device_ID_List_SizeW(&mut len, &filter, flags) != CR_SUCCESS || len == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u16; len as usize];
        if CM_Get_Device_ID_ListW(&filter, &mut buf, flags) != CR_SUCCESS {
            return Vec::new();
        }
        buf.split(|c| *c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
    }
}

fn devnode(id: &str) -> Option<u32> {
    let mut dn = 0u32;
    let w = HSTRING::from(id);
    (unsafe { CM_Locate_DevNodeW(&mut dn, &w, CM_LOCATE_DEVNODE_NORMAL) } == CR_SUCCESS).then_some(dn)
}

fn prop_bytes(dn: u32, key: &DEVPROPKEY) -> Option<Vec<u8>> {
    unsafe {
        let mut ty = DEVPROPTYPE::default();
        let mut size = 0u32;
        let _ = CM_Get_DevNode_PropertyW(dn, key, &mut ty, None, &mut size, 0);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        (CM_Get_DevNode_PropertyW(dn, key, &mut ty, Some(buf.as_mut_ptr()), &mut size, 0) == CR_SUCCESS)
            .then_some(buf)
    }
}

fn prop_string(dn: u32, key: &DEVPROPKEY) -> Option<String> {
    let b = prop_bytes(dn, key)?;
    let w: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let s = String::from_utf16_lossy(&w).trim_end_matches('\0').to_string();
    (!s.is_empty()).then_some(s)
}

const BT_CONNECTED_KEY: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x83da6326_97a6_4088_9453_a1923f573b29),
    pid: 15,
};

fn connected_addresses(ids: &[String]) -> std::collections::HashSet<String> {
    ids.iter()
        .filter(|i| {
            let u = i.to_ascii_uppercase();
            u.starts_with("BTHENUM\\DEV_") || u.starts_with("BTHLE\\DEV_")
        })
        .filter(|i| {
            devnode(i)
                .and_then(|d| prop_bytes(d, &BT_CONNECTED_KEY))
                .map(|b| b.first().copied().unwrap_or(0) != 0)
                .unwrap_or(false)
        })
        .filter_map(|i| bt_address(i))
        .collect()
}

fn bt_address(id: &str) -> Option<String> {
    let up = id.to_ascii_uppercase();
    let bytes = up.as_bytes();
    (0..bytes.len().saturating_sub(11))
        .rev()
        .map(|i| &up[i..i + 12])
        .find(|s| s.chars().all(|c| c.is_ascii_hexdigit()) && *s != "000000000000")
        .map(str::to_string)
}

fn generic_name(n: &str) -> bool {
    let l = n.to_lowercase();
    n.trim().len() <= 2
        || ["hands-free", "avrcp", "transport", "a2dp", " snk", " src", "sink", "hizmet", "service", "rfcomm", "seri", "serial", "com", "öznitelik", "attribute", "gateway"]
            .iter()
            .any(|g| l.contains(g))
}

fn tidy_name(n: &str) -> String {
    n.split(" adlı kişiye ait ").last().unwrap_or(n).trim().to_string()
}

fn read_bt_batteries() -> Vec<BtBattery> {
    let mut ids = device_ids("BTHENUM");
    ids.extend(device_ids("BTHLE"));
    ids.extend(device_ids("BTHHFENUM"));
    let mut names: HashMap<String, String> = HashMap::new();
    for id in &ids {
        let (Some(addr), Some(dn)) = (bt_address(id), devnode(id)) else { continue };
        let Some(n) = prop_string(dn, &DEVPKEY_Device_FriendlyName) else { continue };
        if generic_name(&n) {
            continue;
        }
        let better = names.get(&addr).map(|cur| n.len() > cur.len()).unwrap_or(true);
        if better {
            names.insert(addr, tidy_name(&n));
        }
    }
    let connected = connected_addresses(&ids);
    let mut out: Vec<BtBattery> = Vec::new();
    let mut with_battery = std::collections::HashSet::new();
    for id in &ids {
        if !bt_address(id).map(|a| connected.contains(&a)).unwrap_or(false) {
            continue;
        }
        let Some(dn) = devnode(id) else { continue };
        let Some(b) = prop_bytes(dn, &BT_BATTERY_KEY) else { continue };
        let Some(&level) = b.first() else { continue };
        if level > 100 {
            continue;
        }
        let fallback = prop_string(dn, &DEVPKEY_Device_FriendlyName).unwrap_or_else(|| "Bluetooth cihaz".into());
        let dev_node_name = bt_address(id).and_then(|a| {
            ids.iter()
                .find(|i| i.to_ascii_uppercase().starts_with(&format!("BTHENUM\\DEV_{a}")))
                .and_then(|i| devnode(i))
                .and_then(|d| prop_string(d, &DEVPKEY_Device_FriendlyName))
        });
        let name = bt_address(id)
            .and_then(|a| names.get(&a).cloned())
            .or(dev_node_name.map(|n| tidy_name(&n)))
            .unwrap_or_else(|| tidy_name(&fallback.replace(" Hands-Free HF", "").replace(" Hands-Free AG", "")));
        if let Some(a) = bt_address(id) {
            with_battery.insert(a);
        }
        if !out.iter().any(|x| x.name == name) {
            let phone = id.to_ascii_uppercase().contains("0000111F-");
            out.push(BtBattery { name, battery: level, detail: None, charging: false, phone });
        }
    }
    for addr in &connected {
        if with_battery.contains(addr) {
            continue;
        }
        let Some(name) = names.get(addr) else { continue };
        let l = name.to_lowercase();
        if !(l.contains("cmf") || l.contains("nothing") || l.starts_with("ear (")) {
            continue;
        }
        let Some(parts) = crate::nothing::battery(addr) else { continue };
        let label = |id: u8| match id {
            2 => "Sol",
            3 => "Sağ",
            4 => "Kutu",
            _ => "Pil",
        };
        let buds: Vec<&crate::nothing::Part> = parts.iter().filter(|p| p.id != 4).collect();
        let main = buds.iter().map(|p| p.level).min().or_else(|| parts.first().map(|p| p.level));
        let Some(main) = main else { continue };
        let detail = parts
            .iter()
            .map(|p| format!("{} %{}{}", label(p.id), p.level, if p.charging { " ⚡" } else { "" }))
            .collect::<Vec<_>>()
            .join(" · ");
        out.push(BtBattery {
            name: name.clone(),
            battery: main,
            detail: Some(detail),
            charging: buds.iter().any(|p| p.charging),
            phone: false,
        });
    }
    out
}

#[tauri::command]
pub fn get_bt_batteries(app: AppHandle) -> Vec<BtBattery> {
    app.state::<DevicesState>().bt.lock().map(|d| d.clone()).unwrap_or_default()
}

pub fn spawn_watcher(app: AppHandle) {
    std::thread::spawn(move || {
        let mut tick: u32 = 0;
        let mut last_drives: Option<Vec<Drive>> = None;
        let mut last_bt: Option<Vec<BtBattery>> = None;
        loop {
            let drives = list_drives();
            if last_drives.as_ref() != Some(&drives) {
                if let Ok(mut d) = app.state::<DevicesState>().drives.lock() {
                    *d = drives.clone();
                }
                let _ = app.emit("drives", &drives);
                last_drives = Some(drives);
            }
            if tick % 15 == 0 {
                let bt = read_bt_batteries();
                if last_bt.as_ref() != Some(&bt) {
                    if let Ok(mut b) = app.state::<DevicesState>().bt.lock() {
                        *b = bt.clone();
                    }
                    let _ = app.emit("bt-batteries", &bt);
                    last_bt = Some(bt);
                }
            }
            tick = tick.wrapping_add(1);
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}
