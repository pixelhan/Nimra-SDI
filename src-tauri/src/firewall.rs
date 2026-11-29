use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

use windows::core::PCWSTR;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

const RULE: &str = "Nimra SDI Telefon Aktarimi";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn exe_path() -> String {
    std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default()
}

fn ports() -> String {
    crate::transfer::PORTS.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(",")
}

#[tauri::command]
pub fn firewall_status() -> bool {
    let out = Command::new("netsh")
        .args(["advfirewall", "firewall", "show", "rule", &format!("name={RULE}"), "verbose"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => {
            String::from_utf8_lossy(&o.stdout).to_lowercase().contains(&exe_path().to_lowercase())
        }
        _ => false,
    }
}

#[tauri::command]
pub async fn firewall_allow() -> Result<bool, String> {
    let exe = exe_path();
    let cmd = format!(
        "/c netsh advfirewall firewall delete rule name=\"{RULE}\" >nul 2>&1 & \
         netsh advfirewall firewall add rule name=\"{RULE}\" dir=in action=allow \
         program=\"{exe}\" protocol=TCP localport={} profile=any enable=yes \
         description=\"Nimra SDI: telefondan dosya aktarimi (yalnizca bu program, yalnizca bu portlar)\"",
        ports()
    );
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (verb, file, params) = (wide("runas"), wide("cmd.exe"), wide(&cmd));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).map_err(|_| "Yönetici izni verilmedi".to_string())?;
        if !info.hProcess.is_invalid() {
            WaitForSingleObject(info.hProcess, 60_000);
            let mut code = 1u32;
            let _ = GetExitCodeProcess(info.hProcess, &mut code);
            let _ = CloseHandle(info.hProcess);
            if code != 0 {
                return Err(format!("Kural eklenemedi (kod {code})"));
            }
        }
    }
    Ok(firewall_status())
}
