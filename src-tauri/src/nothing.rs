use std::collections::HashMap;
use std::sync::Mutex;

use windows::Win32::Devices::Bluetooth::{AF_BTH, BTHPROTO_RFCOMM, SOCKADDR_BTH};
use windows::Win32::Networking::WinSock::{
    closesocket, connect, recv, send, setsockopt, socket, WSAStartup, SEND_RECV_FLAGS, SOCKADDR, SOCKET,
    SOCK_STREAM, SOL_SOCKET, SO_RCVTIMEO, SO_SNDTIMEO, WSADATA,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Part {
    pub id: u8,
    pub level: u8,
    pub charging: bool,
}

static CHANNEL: Mutex<Option<HashMap<u64, u32>>> = Mutex::new(None);

fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in data {
        crc ^= b as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xA001 } else { crc >> 1 };
        }
    }
    crc
}

fn packet(cmd: u8) -> Vec<u8> {
    let mut p = vec![0x55, 0x60, 0x01, cmd, 0xC0, 0x00, 0x00, 0x01];
    let c = crc16(&p);
    p.extend_from_slice(&c.to_le_bytes());
    p
}

fn frames(buf: &[u8]) -> Vec<(u16, Vec<u8>)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 8 <= buf.len() {
        if buf[i] != 0x55 {
            i += 1;
            continue;
        }
        let ctrl = u16::from_le_bytes([buf[i + 1], buf[i + 2]]);
        let cmd = u16::from_le_bytes([buf[i + 3], buf[i + 4]]);
        let len = u16::from_le_bytes([buf[i + 5], buf[i + 6]]) as usize;
        let end = i + 8 + len + if ctrl & 0x20 != 0 { 2 } else { 0 };
        if end > buf.len() {
            break;
        }
        out.push((cmd, buf[i + 8..i + 8 + len].to_vec()));
        i = end;
    }
    out
}

struct Sock(SOCKET);
impl Drop for Sock {
    fn drop(&mut self) {
        unsafe {
            closesocket(self.0);
        }
    }
}

fn open(addr: u64, port: u32) -> Result<Sock, bool> {
    unsafe {
        let s = socket(AF_BTH as i32, SOCK_STREAM, BTHPROTO_RFCOMM as i32).map_err(|_| false)?;
        let s = Sock(s);
        let sa = SOCKADDR_BTH { addressFamily: AF_BTH, btAddr: addr, serviceClassId: Default::default(), port };
        let r = connect(s.0, &sa as *const _ as *const SOCKADDR, std::mem::size_of::<SOCKADDR_BTH>() as i32);
        if r != 0 {
            let refused = windows::Win32::Networking::WinSock::WSAGetLastError().0 == 10061;
            return Err(refused);
        }
        let t: u32 = 1600;
        let tb = t.to_le_bytes();
        let _ = setsockopt(s.0, SOL_SOCKET, SO_RCVTIMEO, Some(&tb));
        let _ = setsockopt(s.0, SOL_SOCKET, SO_SNDTIMEO, Some(&tb));
        Ok(s)
    }
}

fn ask(s: &Sock, cmd: u8) -> Option<Vec<u8>> {
    unsafe {
        let p = packet(cmd);
        if send(s.0, &p, SEND_RECV_FLAGS(0)) <= 0 {
            return None;
        }
        let mut buf = Vec::new();
        let mut chunk = [0u8; 512];
        for _ in 0..4 {
            let n = recv(s.0, &mut chunk, SEND_RECV_FLAGS(0));
            if n <= 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n as usize]);
            if let Some((_, pl)) = frames(&buf).into_iter().find(|(c, _)| c & 0xFF == cmd as u16 && c >> 8 == 0x40) {
                return Some(pl);
            }
        }
        None
    }
}

pub fn battery(addr_hex: &str) -> Option<Vec<Part>> {
    let addr = u64::from_str_radix(addr_hex, 16).ok()?;
    unsafe {
        let mut d = WSADATA::default();
        let _ = WSAStartup(0x0202, &mut d);
    }
    let known = CHANNEL.lock().ok()?.as_ref().and_then(|m| m.get(&addr).copied());
    let order: Vec<u32> = match known {
        Some(c) => vec![c],
        None => vec![16, 15, 28],
    };
    for port in order {
        let s = match open(addr, port) {
            Ok(s) => s,
            Err(true) => continue,
            Err(false) => return None,
        };
        let _ = ask(&s, 0x06);
        let pl = ask(&s, 0x07)?;
        if let Ok(mut m) = CHANNEL.lock() {
            m.get_or_insert_with(HashMap::new).insert(addr, port);
        }
        let count = *pl.first()? as usize;
        let parts = (0..count)
            .filter_map(|k| {
                let id = *pl.get(1 + 2 * k)?;
                let raw = *pl.get(2 + 2 * k)?;
                let level = raw & 0x7F;
                (level <= 100).then_some(Part { id, level, charging: raw & 0x80 != 0 })
            })
            .collect::<Vec<_>>();
        return (!parts.is_empty()).then_some(parts);
    }
    None
}
