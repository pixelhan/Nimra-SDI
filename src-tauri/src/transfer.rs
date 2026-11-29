use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use flate2::write::ZlibDecoder;
use qrcode::render::svg;
use qrcode::QrCode;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

const PAGE_SRC: &str = include_str!("../assets/aktarim.html");

fn page() -> String {
    if crate::ENGLISH.load(Ordering::Relaxed) {
        PAGE_SRC.replacen("<html lang=\"tr\">", "<html lang=\"en\" data-lang=\"en\">", 1)
    } else {
        PAGE_SRC.to_string()
    }
}
pub const PORTS: [u16; 6] = [8080, 8081, 8082, 8088, 8090, 8765];
const WORKERS: usize = 24;
const BUF: usize = 1024 * 1024;
const MIN_PART: u64 = 64 * 1024;
const MAX_PART: u64 = 64 * 1024 * 1024;
const MAX_FILE: u64 = 1 << 40;
const MAX_UPLOADS: usize = 20_000;
const IDLE_STOP: Duration = Duration::from_secs(30 * 60);
const COOKIE: &str = "nimra_aktarim";
const SHELF_DIR: &str = "Raf";
const MAX_SHELF_DIR_FILES: usize = 5000;

struct Upload {
    ad: String,
    boyut: u64,
    parca: u64,
    alinan: HashSet<u64>,
}

#[derive(Serialize, Deserialize)]
struct UploadDisk {
    ad: String,
    boyut: u64,
    parca: u64,
    alinan: Vec<u64>,
}

#[derive(Serialize, Clone)]
struct Msg {
    id: u64,
    kim: String,
    metin: String,
    zaman: String,
}

struct Shared {
    app: AppHandle,
    root: PathBuf,
    tmp: PathBuf,
    token: String,
    uploads: Mutex<HashMap<String, Upload>>,
    messages: Mutex<Vec<Msg>>,
    published: Arc<Mutex<Vec<PathBuf>>>,
    last_activity: AtomicU64,
    test_data: Arc<Vec<u8>>,
    last_progress: AtomicU64,
}

struct Running {
    server: Arc<Server>,
    shared: Arc<Shared>,
    port: u16,
}

#[derive(Default)]
pub struct Transfer {
    running: Mutex<Option<Running>>,
    published: Arc<Mutex<Vec<PathBuf>>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferInfo {
    pub running: bool,
    pub url: String,
    pub address: String,
    pub qr_svg: String,
    pub folder: String,
    pub network: String,
}

fn network_name() -> String {
    windows::Networking::Connectivity::NetworkInformation::GetInternetConnectionProfile()
        .and_then(|p| p.ProfileName())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn share_root() -> PathBuf {
    PathBuf::from(std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into()))
        .join("Downloads")
        .join("Nimra SDI Aktarım")
}

fn boyut_yaz(b: u64) -> String {
    let mut v = b as f64;
    for birim in ["B", "KB", "MB", "GB"] {
        if v < 1024.0 {
            return if birim == "B" { format!("{v:.0} {birim}") } else { format!("{v:.1} {birim}") };
        }
        v /= 1024.0;
    }
    format!("{v:.1} TB")
}

const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

fn safe_name(ad: &str) -> String {
    let mut s: String = ad
        .trim()
        .chars()
        .filter(|c| !"<>:\"/\\|?*".contains(*c) && (*c as u32) >= 32)
        .collect();
    s = s.trim_end_matches(['.', ' ']).to_string();
    if s.trim_matches(['.', ' ']).is_empty() {
        return "dosya".into();
    }
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        s.insert(0, '_');
    }
    s.chars().take(200).collect()
}

fn safe_rel(rel: &str) -> Vec<String> {
    let mut parts: Vec<String> = rel
        .replace('\\', "/")
        .split('/')
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != "." && *p != "..")
        .map(safe_name)
        .collect();
    if parts.is_empty() {
        parts.push("dosya".into());
    }
    if parts[0].eq_ignore_ascii_case(".parcalar") {
        parts[0] = "parcalar".into();
    }
    let n = parts.len();
    parts.split_off(n.saturating_sub(12))
}

fn join_rel(root: &Path, parts: &[String]) -> PathBuf {
    let mut p = root.to_path_buf();
    for s in parts {
        p.push(s);
    }
    p
}

fn unique_path(p: PathBuf) -> PathBuf {
    if !p.exists() {
        return p;
    }
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let dir = p.parent().map(Path::to_path_buf).unwrap_or_default();
    (1..)
        .map(|i| dir.join(format!("{stem} ({i}){ext}")))
        .find(|c| !c.exists())
        .unwrap()
}

fn sanitize_id(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).take(40).collect()
}

fn pct_decode(s: &str) -> String {
    let hex = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn pct_encode(s: &str) -> String {
    s.bytes()
        .map(|c| match c {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (c as char).to_string(),
            _ => format!("%{c:02X}"),
        })
        .collect()
}

fn split_url(url: &str) -> (&str, &str) {
    url.split_once('?').unwrap_or((url, ""))
}

fn query_get(q: &str, key: &str) -> Option<String> {
    q.split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| pct_decode(v))
}

fn header_val<'a>(req: &'a Request, name: &str) -> Option<&'a str> {
    req.headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

fn hdr(k: &str, v: &str) -> Header {
    Header::from_bytes(k.as_bytes(), v.as_bytes()).expect("geçerli başlık")
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn local_hhmm() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:02}:{:02}", t.wHour, t.wMinute)
}

fn copy_big<R: Read + ?Sized, W: Write + ?Sized>(r: &mut R, w: &mut W) -> io::Result<u64> {
    let mut buf = vec![0u8; BUF];
    let mut total = 0u64;
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => return Ok(total),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        w.write_all(&buf[..n])?;
        total += n as u64;
    }
}

struct Limited<W: Write> {
    w: W,
    left: u64,
    written: u64,
}

impl<W: Write> Write for Limited<W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if b.len() as u64 > self.left {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "beklenenden fazla veri"));
        }
        self.w.write_all(b)?;
        self.left -= b.len() as u64;
        self.written += b.len() as u64;
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

type Resp = Response<Box<dyn Read + Send>>;

fn resp_bytes(code: u16, ctype: &str, body: Vec<u8>) -> Resp {
    let len = body.len();
    Response::new(
        StatusCode(code),
        vec![hdr("Content-Type", ctype), hdr("Cache-Control", "no-store")],
        Box::new(io::Cursor::new(body)) as Box<dyn Read + Send>,
        Some(len),
        None,
    )
}

fn resp_json(v: serde_json::Value) -> Resp {
    resp_bytes(200, "application/json; charset=utf-8", serde_json::to_vec(&v).unwrap_or_default())
}

fn resp_err(code: u16) -> Resp {
    resp_bytes(code, "text/plain; charset=utf-8", format!("{code}").into_bytes())
}

fn resp_forbidden() -> Resp {
    if crate::ENGLISH.load(Ordering::Relaxed) {
        let html = "<!DOCTYPE html><meta charset=utf-8><meta name=viewport content='width=device-width'>            <body style='font-family:system-ui;background:#0f1115;color:#eee;padding:24px'>            <h2>🔒 Access key required</h2><p>To open this page, scan the QR code on the             <b>Share with phone</b> screen of Nimra SDI on the computer.</p></body>";
        return resp_bytes(403, "text/html; charset=utf-8", html.as_bytes().to_vec());
    }
    let html = "<!DOCTYPE html><meta charset=utf-8><meta name=viewport content='width=device-width'>\
        <body style='font-family:system-ui;background:#0f1115;color:#eee;padding:24px'>\
        <h2>🔒 Erişim anahtarı gerekli</h2><p>Bu sayfayı açmak için bilgisayardaki Nimra SDI'da \
        <b>Telefonla paylaş</b> ekranındaki QR kodu okut.</p></body>";
    resp_bytes(403, "text/html; charset=utf-8", html.as_bytes().to_vec())
}

impl Shared {
    fn authorized(&self, req: &Request, query: &str) -> bool {
        if let Some(k) = query_get(query, "k") {
            if ct_eq(&k, &self.token) {
                return true;
            }
        }
        header_val(req, "Cookie")
            .map(|c| {
                c.split(';').any(|kv| {
                    kv.trim()
                        .split_once('=')
                        .map(|(k, v)| k == COOKIE && ct_eq(v, &self.token))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false)
    }

    fn touch(&self) {
        self.last_activity.store(now_secs(), Ordering::Relaxed);
    }

    fn walk(&self) -> Vec<(u64, String, u64)> {
        let mut out = Vec::new();
        let mut stack = vec![self.root.clone()];
        while let Some(d) = stack.pop() {
            let Ok(rd) = fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                let Ok(md) = e.metadata() else { continue };
                if md.is_dir() {
                    if p != self.tmp {
                        stack.push(p);
                    }
                    continue;
                }
                let rel = p
                    .strip_prefix(&self.root)
                    .map(|r| r.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                let mtime = md
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                out.push((mtime, rel, md.len()));
            }
        }
        out
    }

    fn shelf_entries(&self) -> Vec<(String, PathBuf)> {
        let list = self.published.lock().unwrap().clone();
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let mut unique = |base: String| {
            let mut ad = format!("{SHELF_DIR}/{base}");
            let mut i = 1;
            while !seen.insert(ad.clone()) {
                ad = format!("{SHELF_DIR}/({i}) {base}");
                i += 1;
            }
            ad
        };
        for p in list {
            let Some(name) = p.file_name().map(|n| safe_name(&n.to_string_lossy())) else { continue };
            if p.is_file() {
                out.push((unique(name), p));
            } else if p.is_dir() {
                let top = unique(name);
                for (rel, f) in walk_tree(&p, MAX_SHELF_DIR_FILES) {
                    out.push((format!("{top}/{rel}"), f));
                }
            }
        }
        out
    }

    fn list(&self) -> Vec<serde_json::Value> {
        let mut v: Vec<serde_json::Value> = self
            .shelf_entries()
            .into_iter()
            .map(|(ad, p)| {
                let b = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                json!({"ad": ad, "bayt": b, "boyut": boyut_yaz(b)})
            })
            .collect();
        let mut files = self.walk();
        files.sort_by(|a, b| b.0.cmp(&a.0));
        v.extend(files.into_iter().map(|(_, ad, b)| json!({"ad": ad, "bayt": b, "boyut": boyut_yaz(b)})));
        v
    }

    fn resolve(&self, rel: &str) -> Option<PathBuf> {
        let rel = rel.replace('\\', "/");
        if let Some((_, p)) = self.shelf_entries().into_iter().find(|(ad, _)| *ad == rel) {
            return Some(p);
        }
        let parts = safe_rel(&rel);
        let p = join_rel(&self.root, &parts);
        (p.is_file() && !p.starts_with(&self.tmp)).then_some(p)
    }

    fn save_upload(&self, id: &str, u: &Upload) {
        let d = UploadDisk {
            ad: u.ad.clone(),
            boyut: u.boyut,
            parca: u.parca,
            alinan: {
                let mut v: Vec<u64> = u.alinan.iter().copied().collect();
                v.sort_unstable();
                v
            },
        };
        let tmp = self.tmp.join(format!("{id}.json.tmp"));
        if fs::write(&tmp, serde_json::to_vec(&d).unwrap_or_default()).is_ok() {
            let _ = fs::rename(&tmp, self.tmp.join(format!("{id}.json")));
        }
    }

    fn load_uploads(&self) {
        let Ok(rd) = fs::read_dir(&self.tmp) else { return };
        let week = 7 * 86400;
        let mut map = self.uploads.lock().unwrap();
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .map(|d| d.as_secs() > week)
                .unwrap_or(false);
            if old || name.ends_with(".tmp") {
                let _ = fs::remove_file(&p);
                continue;
            }
            if let Some(id) = name.strip_suffix(".json") {
                if !self.tmp.join(format!("{id}.part")).exists() {
                    let _ = fs::remove_file(&p);
                    continue;
                }
                if let Ok(d) = fs::read(&p).map_err(|_| ()).and_then(|b| serde_json::from_slice::<UploadDisk>(&b).map_err(|_| ())) {
                    map.insert(
                        id.to_string(),
                        Upload { ad: d.ad, boyut: d.boyut, parca: d.parca, alinan: d.alinan.into_iter().collect() },
                    );
                }
            }
        }
    }

    fn emit_progress(&self) {
        let (total, got) = {
            let map = self.uploads.lock().unwrap();
            map.values().fold((0u64, 0u64), |(t, g), u| {
                (t + u.boyut, g + (u.alinan.len() as u64 * u.parca).min(u.boyut))
            })
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        let finished = total == 0;
        if !finished && now.saturating_sub(self.last_progress.load(Ordering::Relaxed)) < 250 {
            return;
        }
        self.last_progress.store(now, Ordering::Relaxed);
        let pct = if total == 0 { 100.0 } else { got as f64 / total as f64 * 100.0 };
        let _ = self.app.emit("transfer-progress", json!({"active": !finished, "pct": pct, "done": finished}));
    }

    fn part_count(u: &Upload) -> u64 {
        u.boyut.div_ceil(u.parca).max(1)
    }

    fn handle(&self, mut req: Request) {
        let url = req.url().to_string();
        let (path, query) = split_url(&url);
        let method = req.method().clone();
        if method == Method::Get && path == "/" {
            if let Some(k) = query_get(query, "k") {
                if ct_eq(&k, &self.token) {
                    self.touch();
                    let page = page().replacen(
                        "<body>",
                        "<body><script>history.replaceState(null,'','/')</script>",
                        1,
                    );
                    let len = page.len();
                    let r = Response::new(
                        StatusCode(200),
                        vec![
                            hdr("Content-Type", "text/html; charset=utf-8"),
                            hdr(
                                "Set-Cookie",
                                &format!("{COOKIE}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age=86400", self.token),
                            ),
                            hdr("Cache-Control", "no-store"),
                            hdr("Referrer-Policy", "no-referrer"),
                        ],
                        Box::new(io::Cursor::new(page.into_bytes())) as Box<dyn Read + Send>,
                        Some(len),
                        None,
                    );
                    let _ = req.respond(r);
                    return;
                }
            }
        }
        if !self.authorized(&req, query) {
            let _ = req.respond(resp_forbidden());
            return;
        }
        self.touch();

        let resp: Resp = match (&method, path) {
            (Method::Get, "/") => resp_bytes(200, "text/html; charset=utf-8", page().into_bytes()),
            (Method::Get, "/api/dosyalar") => resp_json(serde_json::Value::Array(self.list())),
            (Method::Get, "/api/mesajlar") => {
                let son: u64 = query_get(query, "son").and_then(|s| s.parse().ok()).unwrap_or(0);
                let m: Vec<Msg> = self.messages.lock().unwrap().iter().filter(|m| m.id > son).cloned().collect();
                resp_json(json!(m))
            }
            (Method::Get, "/api/test") => {
                let mb: u64 = query_get(query, "mb").and_then(|s| s.parse().ok()).unwrap_or(64).clamp(1, 4096);
                let len = mb * 1024 * 1024;
                Response::new(
                    StatusCode(200),
                    vec![hdr("Content-Type", "application/octet-stream"), hdr("Cache-Control", "no-store")],
                    Box::new(TestReader { data: self.test_data.clone(), left: len, pos: 0 }) as Box<dyn Read + Send>,
                    Some(len as usize),
                    None,
                )
            }
            (Method::Get, "/zip") => self.zip(),
            (Method::Get, p) if p.starts_with("/indir/") => {
                let rel = pct_decode(&p["/indir/".len()..]);
                match self.resolve(&rel) {
                    Some(f) => self.download(&req, &f),
                    None => resp_err(404),
                }
            }
            (Method::Post, "/api/mesaj") => self.post_message(&mut req),
            (Method::Post, "/api/durum") => self.durum(&mut req),
            (Method::Post, "/api/pil") => {
                let v = Self::read_json(&mut req, 1000).unwrap_or(json!({}));
                if let Some(seviye) = v.get("seviye").and_then(|x| x.as_f64()).filter(|x| (0.0..=1.0).contains(x)) {
                    let sarj = v.get("sarj").and_then(|x| x.as_bool()).unwrap_or(false);
                    let _ = self.app.emit("phone-battery", json!({"level": (seviye * 100.0).round() as u8, "charging": sarj}));
                }
                resp_json(json!({"ok": true}))
            }
            (Method::Put, "/api/test") => {
                let _ = io::copy(req.as_reader(), &mut io::sink());
                resp_json(json!({"ok": true}))
            }
            (Method::Put, "/api/parca") => self.part(&mut req, query),
            _ => resp_err(404),
        };
        let _ = req.respond(resp);
    }

    fn read_json(req: &mut Request, limit: usize) -> Option<serde_json::Value> {
        let len = req.body_length().unwrap_or(0);
        if len > limit {
            return None;
        }
        let mut buf = Vec::with_capacity(len);
        req.as_reader().take(limit as u64 + 1).read_to_end(&mut buf).ok()?;
        if buf.len() > limit {
            return None;
        }
        serde_json::from_slice(&buf).ok()
    }

    fn post_message(&self, req: &mut Request) -> Resp {
        let v = Self::read_json(req, 100_000).unwrap_or(json!({}));
        let metin: String = v.get("metin").and_then(|x| x.as_str()).unwrap_or("").chars().take(5000).collect();
        let kim: String = v.get("kim").and_then(|x| x.as_str()).unwrap_or("?").chars().take(40).collect();
        if !metin.trim().is_empty() {
            let mut msgs = self.messages.lock().unwrap();
            let id = msgs.len() as u64 + 1;
            if msgs.len() >= 2000 {
                return resp_err(429);
            }
            msgs.push(Msg { id, kim: kim.clone(), metin: metin.clone(), zaman: local_hhmm() });
            drop(msgs);
            let _ = self.app.emit("phone-message", json!({"kim": kim, "metin": metin}));
        }
        resp_json(json!({"ok": true}))
    }

    fn durum(&self, req: &mut Request) -> Resp {
        let Some(serde_json::Value::Array(list)) = Self::read_json(req, 20_000_000) else {
            return resp_err(400);
        };
        let mut out = Vec::with_capacity(list.len());
        let mut map = self.uploads.lock().unwrap();
        for k in list {
            let id = sanitize_id(k.get("id").and_then(|x| x.as_str()).unwrap_or(""));
            let parca = k.get("parca").and_then(|x| x.as_u64()).unwrap_or(0);
            let boyut = k.get("boyut").and_then(|x| x.as_u64());
            let ad = k.get("ad").and_then(|x| x.as_str()).map(|s| safe_rel(s).join("/"));
            let (Some(boyut), Some(ad)) = (boyut, ad) else {
                out.push(json!({"alinan": [], "hata": true}));
                continue;
            };
            if id.is_empty() || !(MIN_PART..=MAX_PART).contains(&parca) || boyut > MAX_FILE {
                out.push(json!({"alinan": [], "hata": true}));
                continue;
            }
            let same = map.get(&id).map(|u| u.boyut == boyut && u.parca == parca).unwrap_or(false)
                && self.tmp.join(format!("{id}.part")).is_file();
            if !same {
                if map.len() >= MAX_UPLOADS {
                    out.push(json!({"alinan": [], "hata": true}));
                    continue;
                }
                let ok = File::create(self.tmp.join(format!("{id}.part"))).and_then(|f| f.set_len(boyut)).is_ok();
                if !ok {
                    out.push(json!({"alinan": [], "hata": true}));
                    continue;
                }
                let u = Upload { ad, boyut, parca, alinan: HashSet::new() };
                self.save_upload(&id, &u);
                map.insert(id.clone(), u);
            }
            let mut alinan: Vec<u64> = map[&id].alinan.iter().copied().collect();
            alinan.sort_unstable();
            out.push(json!({"alinan": alinan}));
        }
        resp_json(serde_json::Value::Array(out))
    }

    fn part(&self, req: &mut Request, query: &str) -> Resp {
        let id = sanitize_id(&query_get(query, "id").unwrap_or_default());
        let Some(i) = query_get(query, "i").and_then(|s| s.parse::<u64>().ok()) else {
            return resp_err(400);
        };
        let Some(len) = req.body_length().map(|l| l as u64) else {
            return resp_err(411);
        };
        let (parca, boyut, count) = {
            let map = self.uploads.lock().unwrap();
            let Some(u) = map.get(&id) else { return resp_err(409) };
            (u.parca, u.boyut, Self::part_count(u))
        };
        let compressed = match header_val(req, "X-Sikistirma").map(|s| s.to_ascii_lowercase()) {
            None => false,
            Some(s) if s.is_empty() => false,
            Some(s) if s == "deflate" => true,
            Some(_) => return resp_err(400),
        };
        if i >= count {
            return resp_err(400);
        }
        let ofs = i * parca;
        let expected = parca.min(boyut.saturating_sub(ofs));
        if !compressed && len != expected {
            return resp_err(400);
        }
        if len > MAX_PART + MAX_PART / 8 {
            return resp_err(413);
        }

        let part_path = self.tmp.join(format!("{id}.part"));
        let Ok(mut f) = OpenOptions::new().write(true).open(&part_path) else {
            return resp_err(409);
        };
        if f.seek(SeekFrom::Start(ofs)).is_err() {
            return resp_err(500);
        }
        let body = req.as_reader();
        let mut limited = body.take(len);
        let written = if compressed {
            let sink = Limited { w: BufWriter::with_capacity(BUF, &mut f), left: expected, written: 0 };
            let mut dec = ZlibDecoder::new(sink);
            if copy_big(&mut limited, &mut dec).is_err() {
                return resp_err(400);
            }
            match dec.finish() {
                Ok(mut s) => {
                    if s.flush().is_err() {
                        return resp_err(500);
                    }
                    s.written
                }
                Err(_) => return resp_err(400),
            }
        } else {
            let mut w = BufWriter::with_capacity(BUF, &mut f);
            match copy_big(&mut limited, &mut w).and_then(|n| w.flush().map(|_| n)) {
                Ok(n) => n,
                Err(_) => return resp_err(400),
            }
        };
        drop(f);
        if written != expected {
            return resp_err(400);
        }

        let mut done: Option<PathBuf> = None;
        {
            let mut map = self.uploads.lock().unwrap();
            let Some(u) = map.get_mut(&id) else { return resp_err(409) };
            u.alinan.insert(i);
            if u.alinan.len() as u64 >= Self::part_count(u) {
                let u = map.remove(&id).unwrap();
                let dest = unique_path(join_rel(&self.root, &safe_rel(&u.ad)));
                if let Some(dir) = dest.parent() {
                    let _ = fs::create_dir_all(dir);
                }
                if fs::rename(&part_path, &dest).is_ok() {
                    let _ = fs::remove_file(self.tmp.join(format!("{id}.json")));
                    done = Some(dest);
                }
            } else {
                self.save_upload(&id, u);
            }
        }
        if let Some(p) = done {
            let _ = self.app.emit("phone-file", p.display().to_string());
        }
        self.emit_progress();
        resp_json(json!({"ok": true}))
    }

    fn download(&self, req: &Request, path: &Path) -> Resp {
        let Ok(mut f) = File::open(path) else { return resp_err(404) };
        let size = f.metadata().map(|m| m.len()).unwrap_or(0);
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let mut headers = vec![
            hdr("Content-Type", "application/octet-stream"),
            hdr("Accept-Ranges", "bytes"),
            hdr("Content-Disposition", &format!("attachment; filename*=UTF-8''{}", pct_encode(&name))),
        ];
        let (mut start, mut end, mut partial) = (0u64, size.saturating_sub(1), false);
        if let Some(r) = header_val(req, "Range").and_then(|r| r.trim().strip_prefix("bytes=")) {
            if let Some((a, b)) = r.split_once('-') {
                if !a.is_empty() || !b.is_empty() {
                    if !a.is_empty() {
                        start = a.parse().unwrap_or(u64::MAX);
                        if !b.is_empty() {
                            end = b.parse::<u64>().unwrap_or(end).min(end);
                        }
                    } else {
                        start = size.saturating_sub(b.parse().unwrap_or(0));
                    }
                    if start > end || start >= size {
                        return Response::new(
                            StatusCode(416),
                            vec![hdr("Content-Range", &format!("bytes */{size}"))],
                            Box::new(io::empty()) as Box<dyn Read + Send>,
                            Some(0),
                            None,
                        );
                    }
                    partial = true;
                    headers.push(hdr("Content-Range", &format!("bytes {start}-{end}/{size}")));
                }
            }
        }
        let len = if size == 0 { 0 } else { end - start + 1 };
        if f.seek(SeekFrom::Start(start)).is_err() {
            return resp_err(500);
        }
        let reader = BufReader::with_capacity(BUF, f).take(len);
        Response::new(
            StatusCode(if partial { 206 } else { 200 }),
            headers,
            Box::new(reader) as Box<dyn Read + Send>,
            Some(len as usize),
            None,
        )
    }

    fn zip(&self) -> Resp {
        let mut files: Vec<(String, PathBuf)> = self.shelf_entries();
        let mut walked = self.walk();
        walked.sort_by(|a, b| b.0.cmp(&a.0));
        files.extend(walked.into_iter().map(|(_, rel, _)| {
            let p = join_rel(&self.root, &rel.split('/').map(String::from).collect::<Vec<_>>());
            (rel, p)
        }));
        let (reader, writer) = match io::pipe() {
            Ok(p) => p,
            Err(_) => return resp_err(500),
        };
        std::thread::spawn(move || {
            let _ = zip::write_stream(writer, files);
        });
        Response::new(
            StatusCode(200),
            vec![
                hdr("Content-Type", "application/zip"),
                hdr("Content-Disposition", "attachment; filename=\"nimra-aktarim.zip\""),
                hdr("Cache-Control", "no-store"),
            ],
            Box::new(BufReader::with_capacity(BUF, reader)) as Box<dyn Read + Send>,
            None,
            None,
        )
    }
}

struct TestReader {
    data: Arc<Vec<u8>>,
    left: u64,
    pos: usize,
}

impl Read for TestReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Ok(0);
        }
        let n = buf.len().min(self.data.len() - self.pos).min(self.left as usize);
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos = (self.pos + n) % self.data.len();
        self.left -= n as u64;
        Ok(n)
    }
}

mod zip {
    use super::*;

    struct Counter<W: Write> {
        w: W,
        n: u64,
    }
    impl<W: Write> Write for Counter<W> {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            let n = self.w.write(b)?;
            self.n += n as u64;
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.w.flush()
        }
    }

    struct Entry {
        name: Vec<u8>,
        crc: u32,
        size: u64,
        offset: u64,
        time: u16,
        date: u16,
        zip64: bool,
    }

    fn dos_time(secs: u64) -> (u16, u16) {
        let days = (secs / 86400) as i64;
        let rem = secs % 86400;
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = if m <= 2 { y + 1 } else { y };
        if y < 1980 {
            return (0, (1 << 5) | 1);
        }
        let time = ((rem / 3600) << 11 | ((rem % 3600) / 60) << 5 | (rem % 60) / 2) as u16;
        let date = (((y - 1980) as u16) << 9) | ((m as u16) << 5) | d as u16;
        (time, date)
    }

    pub fn write_stream<W: Write>(out: W, files: Vec<(String, PathBuf)>) -> io::Result<()> {
        let mut w = Counter { w: BufWriter::with_capacity(BUF, out), n: 0 };
        let mut entries = Vec::new();
        let mut buf = vec![0u8; BUF];
        const FLAGS: u16 = 0x0808;
        for (name, path) in files {
            let Ok(mut f) = File::open(&path) else { continue };
            let md = f.metadata()?;
            let mtime = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let (time, date) = dos_time(mtime);
            let zip64 = md.len() >= 0xFFFF_FFFF;
            let offset = w.n;
            let nb = name.into_bytes();
            w.write_all(&0x0403_4b50u32.to_le_bytes())?;
            w.write_all(&45u16.to_le_bytes())?;
            w.write_all(&FLAGS.to_le_bytes())?;
            w.write_all(&0u16.to_le_bytes())?;
            w.write_all(&time.to_le_bytes())?;
            w.write_all(&date.to_le_bytes())?;
            w.write_all(&0u32.to_le_bytes())?;
            let unknown: u32 = if zip64 { 0xFFFF_FFFF } else { 0 };
            w.write_all(&unknown.to_le_bytes())?;
            w.write_all(&unknown.to_le_bytes())?;
            w.write_all(&(nb.len() as u16).to_le_bytes())?;
            w.write_all(&(if zip64 { 20u16 } else { 0 }).to_le_bytes())?;
            w.write_all(&nb)?;
            if zip64 {
                w.write_all(&1u16.to_le_bytes())?;
                w.write_all(&16u16.to_le_bytes())?;
                w.write_all(&0u64.to_le_bytes())?;
                w.write_all(&0u64.to_le_bytes())?;
            }
            let mut h = crc32fast::Hasher::new();
            let mut size = 0u64;
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
                w.write_all(&buf[..n])?;
                size += n as u64;
            }
            let crc = h.finalize();
            w.write_all(&0x0807_4b50u32.to_le_bytes())?;
            w.write_all(&crc.to_le_bytes())?;
            if zip64 {
                w.write_all(&size.to_le_bytes())?;
                w.write_all(&size.to_le_bytes())?;
            } else {
                w.write_all(&(size as u32).to_le_bytes())?;
                w.write_all(&(size as u32).to_le_bytes())?;
            }
            entries.push(Entry { name: nb, crc, size, offset, time, date, zip64: zip64 || offset >= 0xFFFF_FFFF });
        }
        let cd_start = w.n;
        for e in &entries {
            let big_size = e.size >= 0xFFFF_FFFF || e.zip64;
            let big_off = e.offset >= 0xFFFF_FFFF;
            let mut extra = Vec::new();
            if big_size {
                extra.extend_from_slice(&e.size.to_le_bytes());
                extra.extend_from_slice(&e.size.to_le_bytes());
            }
            if big_off {
                extra.extend_from_slice(&e.offset.to_le_bytes());
            }
            w.write_all(&0x0201_4b50u32.to_le_bytes())?;
            w.write_all(&45u16.to_le_bytes())?;
            w.write_all(&45u16.to_le_bytes())?;
            w.write_all(&FLAGS.to_le_bytes())?;
            w.write_all(&0u16.to_le_bytes())?;
            w.write_all(&e.time.to_le_bytes())?;
            w.write_all(&e.date.to_le_bytes())?;
            w.write_all(&e.crc.to_le_bytes())?;
            let s32: u32 = if big_size { 0xFFFF_FFFF } else { e.size as u32 };
            w.write_all(&s32.to_le_bytes())?;
            w.write_all(&s32.to_le_bytes())?;
            w.write_all(&(e.name.len() as u16).to_le_bytes())?;
            let extra_len = if extra.is_empty() { 0 } else { extra.len() + 4 };
            w.write_all(&(extra_len as u16).to_le_bytes())?;
            w.write_all(&0u16.to_le_bytes())?;
            w.write_all(&0u16.to_le_bytes())?;
            w.write_all(&0u16.to_le_bytes())?;
            w.write_all(&0u32.to_le_bytes())?;
            let o32: u32 = if big_off { 0xFFFF_FFFF } else { e.offset as u32 };
            w.write_all(&o32.to_le_bytes())?;
            w.write_all(&e.name)?;
            if !extra.is_empty() {
                w.write_all(&1u16.to_le_bytes())?;
                w.write_all(&(extra.len() as u16).to_le_bytes())?;
                w.write_all(&extra)?;
            }
        }
        let cd_size = w.n - cd_start;
        let count = entries.len() as u64;
        let need64 = count >= 0xFFFF || cd_start >= 0xFFFF_FFFF || cd_size >= 0xFFFF_FFFF
            || entries.iter().any(|e| e.zip64);
        if need64 {
            let z64_start = w.n;
            w.write_all(&0x0606_4b50u32.to_le_bytes())?;
            w.write_all(&44u64.to_le_bytes())?;
            w.write_all(&45u16.to_le_bytes())?;
            w.write_all(&45u16.to_le_bytes())?;
            w.write_all(&0u32.to_le_bytes())?;
            w.write_all(&0u32.to_le_bytes())?;
            w.write_all(&count.to_le_bytes())?;
            w.write_all(&count.to_le_bytes())?;
            w.write_all(&cd_size.to_le_bytes())?;
            w.write_all(&cd_start.to_le_bytes())?;
            w.write_all(&0x0706_4b50u32.to_le_bytes())?;
            w.write_all(&0u32.to_le_bytes())?;
            w.write_all(&z64_start.to_le_bytes())?;
            w.write_all(&1u32.to_le_bytes())?;
        }
        w.write_all(&0x0605_4b50u32.to_le_bytes())?;
        w.write_all(&0u16.to_le_bytes())?;
        w.write_all(&0u16.to_le_bytes())?;
        let c16 = count.min(0xFFFF) as u16;
        w.write_all(&c16.to_le_bytes())?;
        w.write_all(&c16.to_le_bytes())?;
        w.write_all(&(cd_size.min(0xFFFF_FFFF) as u32).to_le_bytes())?;
        w.write_all(&(cd_start.min(0xFFFF_FFFF) as u32).to_le_bytes())?;
        w.write_all(&0u16.to_le_bytes())?;
        w.flush()
    }
}

fn local_ip() -> Option<String> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("10.255.255.255:1").ok()?;
    let ip = s.local_addr().ok()?.ip().to_string();
    (!ip.starts_with("127.") && ip != "0.0.0.0").then_some(ip)
}

fn qr_svg(url: &str) -> String {
    QrCode::new(url.as_bytes())
        .map(|c| {
            c.render::<svg::Color>()
                .min_dimensions(150, 150)
                .dark_color(svg::Color("#111"))
                .light_color(svg::Color("#fff"))
                .quiet_zone(true)
                .build()
        })
        .unwrap_or_default()
}

fn info_of(r: Option<&Running>) -> TransferInfo {
    let folder = share_root().display().to_string();
    match r {
        None => TransferInfo {
            running: false,
            url: String::new(),
            address: String::new(),
            qr_svg: String::new(),
            folder,
            network: network_name(),
        },
        Some(r) => {
            let host = local_ip().unwrap_or_else(|| "localhost".into());
            let address = format!("http://{host}:{}", r.port);
            let url = format!("{address}/?k={}", r.shared.token);
            TransferInfo { running: true, qr_svg: qr_svg(&url), url, address, folder, network: network_name() }
        }
    }
}

fn fast_listener(port: u16) -> Option<std::net::TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).ok()?;
    let _ = s.set_recv_buffer_size(8 << 20);
    let _ = s.set_send_buffer_size(8 << 20);
    let _ = s.set_tcp_nodelay(true);
    let addr: std::net::SocketAddr = ([0, 0, 0, 0], port).into();
    s.bind(&addr.into()).ok()?;
    s.listen(256).ok()?;
    Some(s.into())
}

fn new_token() -> String {
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        b.copy_from_slice(&t.to_le_bytes());
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn start(app: &AppHandle) -> Result<(), String> {
    let t = app.state::<Transfer>();
    let mut guard = t.running.lock().unwrap();
    if guard.is_some() {
        return Ok(());
    }
    let root = share_root();
    let tmp = root.join(".parcalar");
    fs::create_dir_all(&tmp).map_err(|e| format!("Aktarım klasörü oluşturulamadı: {e}"))?;

    let mut bound = None;
    for port in PORTS {
        if let Some(s) = fast_listener(port).and_then(|l| Server::from_listener(l, None).ok()) {
            bound = Some((Arc::new(s), port));
            break;
        }
    }
    let (server, port) = bound.ok_or("Aktarım için boş port bulunamadı")?;

    let mut test = vec![0u8; 4 * 1024 * 1024];
    let _ = getrandom::fill(&mut test);
    let shared = Arc::new(Shared {
        app: app.clone(),
        root,
        tmp,
        token: new_token(),
        uploads: Mutex::new(HashMap::new()),
        messages: Mutex::new(Vec::new()),
        published: t.published.clone(),
        last_activity: AtomicU64::new(now_secs()),
        test_data: Arc::new(test),
        last_progress: AtomicU64::new(0),
    });
    shared.load_uploads();

    for _ in 0..WORKERS {
        let (s, sh) = (server.clone(), shared.clone());
        std::thread::spawn(move || {
            while let Ok(req) = s.recv() {
                sh.handle(req);
            }
        });
    }
    {
        let (app, sh, s) = (app.clone(), Arc::downgrade(&shared), Arc::downgrade(&server));
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(60));
            let (Some(s), Some(sh)) = (s.upgrade(), sh.upgrade()) else { return };
            let still = app
                .state::<Transfer>()
                .running
                .lock()
                .map(|r| r.as_ref().map(|r| Arc::ptr_eq(&r.server, &s)).unwrap_or(false))
                .unwrap_or(false);
            if !still {
                return;
            }
            let idle = now_secs().saturating_sub(sh.last_activity.load(Ordering::Relaxed));
            let uploading = !sh.uploads.lock().unwrap().is_empty();
            if idle >= IDLE_STOP.as_secs() && !uploading {
                stop(&app);
                let _ = app.emit("transfer-stopped", "idle");
                return;
            }
        });
    }
    *guard = Some(Running { server, shared, port });
    Ok(())
}

pub fn stop(app: &AppHandle) -> bool {
    let t = app.state::<Transfer>();
    let r = t.running.lock().unwrap().take();
    match r {
        Some(r) => {
            for _ in 0..WORKERS {
                r.server.unblock();
            }
            true
        }
        None => false,
    }
}

#[tauri::command]
pub async fn transfer_start(app: AppHandle) -> Result<TransferInfo, String> {
    start(&app)?;
    let t = app.state::<Transfer>();
    let g = t.running.lock().unwrap();
    Ok(info_of(g.as_ref()))
}

#[tauri::command]
pub fn transfer_stop(app: AppHandle) -> bool {
    stop(&app)
}

#[tauri::command]
pub fn transfer_status(app: AppHandle) -> TransferInfo {
    let t = app.state::<Transfer>();
    let g = t.running.lock().unwrap();
    info_of(g.as_ref())
}

#[tauri::command]
pub fn send_to_phone(app: AppHandle, paths: Vec<String>) -> usize {
    let t = app.state::<Transfer>();
    let mut list = t.published.lock().unwrap();
    let mut n = 0;
    for p in paths {
        let p = PathBuf::from(p);
        if !(p.is_file() || p.is_dir()) {
            continue;
        }
        n += if p.is_dir() { walk_tree(&p, MAX_SHELF_DIR_FILES).len() } else { 1 };
        if !list.contains(&p) {
            list.push(p);
        }
    }
    n
}

fn walk_tree(root: &Path, limit: usize) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let p = e.path();
            if ft.is_dir() {
                stack.push(p);
            } else if ft.is_file() {
                let rel = p
                    .strip_prefix(root)
                    .map(|r| r.components().map(|c| safe_name(&c.as_os_str().to_string_lossy())).collect::<Vec<_>>().join("/"))
                    .unwrap_or_default();
                out.push((rel, p));
                if out.len() >= limit {
                    return out;
                }
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[tauri::command]
pub fn open_transfer_folder() -> Result<(), String> {
    let root = share_root();
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    crate::shelf::open_path(root.display().to_string())
}
