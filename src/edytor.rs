//! Edytor gotowej sceny w przeglądarce: podgląd na żywo, poprawianie słów, czasów i kolorów,
//! a potem zapis klipu prosto do filmu. Klatki rysuje ta sama scena HTML, z której powstał
//! klip, a koduje je program, więc nie trzeba Node, Playwright ani ffmpeg.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::export::ClipEncoder;
use crate::link;
use crate::media::Frame;
use crate::project::{Shot, ShotStatus};

const PAGE: &str = include_str!("../assets/edytor.html");

struct Render {
    w: usize,
    h: usize,
    next: usize,
    total: usize,
    tx: SyncSender<Vec<u8>>,
    thread: JoinHandle<Result<()>>,
    out: PathBuf,
}

struct Session {
    video: PathBuf,
    shot: u64,
    dir: PathBuf,
    render: Mutex<Option<Render>>,
    progress: Mutex<Progress>,
    live: Mutex<LiveState>,
    live_wake: Condvar,
}

/// Podgląd na żywo: okno podaje dane i czas, niewidoczna przeglądarka oddaje klatkę.
#[derive(Default)]
struct LiveState {
    /// Numer zamówienia (dane albo czas) i numer samych danych.
    v: u64,
    dv: u64,
    t: f64,
    data: Value,
    frame: Option<LiveFrame>,
    error: Option<String>,
    ctx: Option<eframe::egui::Context>,
}

pub struct LiveFrame {
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

/// Uruchomiony podgląd; znika razem z tą wartością.
pub struct Live {
    ses: Arc<Session>,
    child: std::process::Child,
    prof: PathBuf,
}

impl Live {
    /// Zamów klatkę: nowe dane (gdy się zmieniły) i czas od początku fragmentu.
    pub fn show(&self, data: &Value, t: f64) {
        if let Ok(mut l) = self.ses.live.lock() {
            let changed = l.data != *data;
            if !changed && (l.t - t).abs() < 1e-3 && l.v > 0 {
                return;
            }
            if changed {
                l.data = data.clone();
                l.dv += 1;
            }
            l.t = t;
            l.v += 1;
            self.ses.live_wake.notify_all();
        }
    }

    pub fn take(&self) -> (Option<LiveFrame>, Option<String>) {
        self.ses.live.lock().map(|mut l| (l.frame.take(), l.error.clone())).unwrap_or_default()
    }

    pub fn alive(&mut self) -> bool {
        self.child.try_wait().ok().flatten().is_none()
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.prof);
    }
}

/// Niewidoczna przeglądarka z własnym, tymczasowym profilem.
fn headless(url: &str) -> Result<(std::process::Child, PathBuf)> {
    use std::process::{Command, Stdio};
    let browser = find_browser().context("nie ma przeglądarki Chrome, Edge, Brave ani Chromium")?;
    let prof = std::env::temp_dir().join(format!("transcribvision-{}", random_key()));
    let mut c = Command::new(&browser);
    c.args(["--headless=new", "--no-first-run", "--no-default-browser-check", "--disable-extensions", "--disable-background-timer-throttling", "--disable-renderer-backgrounding", "--window-size=1280,800"]);
    #[cfg(target_os = "linux")]
    c.arg("--no-sandbox");
    let child = c.arg(format!("--user-data-dir={}", prof.display())).arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().with_context(|| browser.display().to_string())?;
    // Gdy program zniknie bez sprzątania (np. ⌘Q albo awaria), strażnik zamknie przeglądarkę.
    #[cfg(unix)]
    {
        let w = Command::new("/bin/sh")
            .args(["-c", "while kill -0 \"$1\" 2>/dev/null && kill -0 \"$2\" 2>/dev/null; do sleep 2; done; kill \"$2\" 2>/dev/null; sleep 1; rm -rf \"$3\"", "tv"])
            .arg(std::process::id().to_string())
            .arg(child.id().to_string())
            .arg(&prof)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        if let Ok(mut w) = w {
            std::thread::spawn(move || w.wait());
        }
    }
    Ok((child, prof))
}

/// Postęp zapisu dla okna programu.
#[derive(Clone, Default)]
struct Progress {
    done: usize,
    total: usize,
    result: Option<Result<(), String>>,
}

type Sessions = Arc<Mutex<HashMap<String, Arc<Session>>>>;

pub struct Server {
    port: u16,
    sessions: Sessions,
}

/// Katalog sceny fragmentu: obok podłączonego klipu albo roboczy.
pub fn scene_dir(video: &Path, s: &Shot) -> Option<PathBuf> {
    let ok = |d: &Path| ["index.html", "dane.json"].iter().all(|f| d.join(f).is_file());
    let near = s.clip.as_ref().and_then(|c| c.parent().map(Path::to_path_buf));
    near.into_iter().chain([crate::mcp::work_dir(video, s.id)]).find(|d| ok(d))
}

impl Server {
    pub fn start() -> Result<Server> {
        let l = TcpListener::bind(("127.0.0.1", 0))?;
        let port = l.local_addr()?.port();
        let sessions: Sessions = Default::default();
        let s2 = sessions.clone();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let s = s2.clone();
                std::thread::spawn(move || {
                    let _ = handle(c, &s);
                });
            }
        });
        Ok(Server { port, sessions })
    }

    /// Adres edytora dla fragmentu. Losowy klucz w adresie nie wpuszcza innych stron i programów.
    pub fn open(&self, video: &Path, shot: u64, dir: PathBuf) -> Result<String> {
        let mut m = self.sessions.lock().map_err(|_| anyhow!("edytor"))?;
        let key = match m.iter().find(|(_, s)| s.video == video && s.shot == shot && s.dir == dir) {
            Some((k, _)) => k.clone(),
            None => {
                let k = random_key();
                m.insert(k.clone(), Arc::new(Session { video: video.into(), shot, dir, render: Mutex::new(None), progress: Default::default(), live: Default::default(), live_wake: Condvar::new() }));
                k
            }
        };
        Ok(format!("http://127.0.0.1:{}/{key}/", self.port))
    }
}

impl Server {
    fn session(&self, url: &str) -> Result<Arc<Session>> {
        let key = url.trim_end_matches('/').rsplit('/').next().unwrap_or("");
        self.sessions.lock().ok().and_then(|m| m.get(key).cloned()).context("edytor")
    }

    pub fn live(&self, url: &str, ctx: eframe::egui::Context) -> Result<Live> {
        let ses = self.session(url)?;
        if let Ok(mut l) = ses.live.lock() {
            // Numery rosną dalej, żeby stara karta nie pomyliła zamówień.
            *l = LiveState { v: l.v, dv: l.dv, ctx: Some(ctx), ..Default::default() };
        }
        let (child, prof) = headless(&format!("{url}#podglad"))?;
        Ok(Live { ses, child, prof })
    }

    /// Zapisz scenę do filmu bez pokazywania przeglądarki: niewidoczny Chrome rysuje, program koduje.
    /// Zwraca gotową do uruchomienia w wątku pracę.
    pub fn save_job(&self, url: &str) -> Result<impl FnOnce(&dyn Fn(f32, &str), &std::sync::atomic::AtomicBool) -> Result<()> + Send + 'static + use<>> {
        let ses = self.session(url)?;
        find_browser().context("nie ma przeglądarki Chrome, Edge, Brave ani Chromium")?;
        let url = format!("{url}#zapisz");
        Ok(move |report: &dyn Fn(f32, &str), cancel: &std::sync::atomic::AtomicBool| {
            if let Ok(mut p) = ses.progress.lock() {
                *p = Progress::default();
            }
            let (mut child, prof) = headless(&url)?;
            report(0.0, "Wczytywanie sceny");
            let (mut last, mut moved) = (0, std::time::Instant::now());
            let r = loop {
                std::thread::sleep(std::time::Duration::from_millis(150));
                let p = ses.progress.lock().map(|p| p.clone()).unwrap_or_default();
                if let Some(r) = p.result {
                    break r.map_err(|e| anyhow!(e));
                }
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    break Err(anyhow!("przerwano, film zostaje bez zmian"));
                }
                if p.done != last {
                    (last, moved) = (p.done, std::time::Instant::now());
                    report(p.done as f32 / p.total.max(1) as f32 * 0.99, "Rysowanie i kodowanie");
                } else if moved.elapsed().as_secs() > 60 {
                    break Err(anyhow!("scena przestała odpowiadać"));
                } else if child.try_wait().ok().flatten().is_some() {
                    break Err(anyhow!("przeglądarka zamknęła się przed końcem"));
                }
            };
            let _ = child.kill();
            let _ = child.wait();
            if let Some(old) = ses.render.lock().ok().and_then(|mut r| r.take()) {
                abandon(old);
            }
            let _ = std::fs::remove_dir_all(prof);
            r
        })
    }
}

fn find_browser() -> Option<PathBuf> {
    let mut c: Vec<PathBuf> = Vec::new();
    if cfg!(target_os = "macos") {
        for n in ["Google Chrome", "Chromium", "Microsoft Edge", "Brave Browser"] {
            for root in [Some(PathBuf::from("/Applications")), dirs::home_dir().map(|h| h.join("Applications"))].into_iter().flatten() {
                c.push(root.join(format!("{n}.app/Contents/MacOS/{n}")));
            }
        }
    } else if cfg!(windows) {
        for v in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(r) = std::env::var_os(v).map(PathBuf::from) {
                c.push(r.join("Google/Chrome/Application/chrome.exe"));
                c.push(r.join("Microsoft/Edge/Application/msedge.exe"));
                c.push(r.join("BraveSoftware/Brave-Browser/Application/brave.exe"));
            }
        }
    } else {
        c.extend(["google-chrome", "chromium", "chromium-browser", "microsoft-edge", "brave-browser"].iter().filter_map(|n| crate::yt::find_tool(n)));
    }
    c.into_iter().find(|p| p.is_file())
}

/// Otwórz adres w domyślnej przeglądarce (eframe bez cechy `links` tego nie robi i nie zgłasza błędu).
pub fn open_browser(url: &str) -> Result<()> {
    use std::process::{Command, Stdio};
    let mut c = if cfg!(target_os = "macos") {
        Command::new("/usr/bin/open")
    } else if cfg!(windows) {
        let mut c = Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    } else {
        Command::new("xdg-open")
    };
    let mut child = c.arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// 128 bitów z losowych ziaren, które std bierze od systemu.
fn random_key() -> String {
    use std::hash::{BuildHasher, RandomState};
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for i in 0..8u64 {
        h.update(RandomState::new().hash_one((i, std::time::SystemTime::now())).to_le_bytes());
    }
    h.finalize().iter().take(16).map(|b| format!("{b:02x}")).collect()
}

struct Request {
    method: String,
    path: String,
    query: String,
    range: Option<String>,
    body: Vec<u8>,
}

fn read_request(c: &TcpStream) -> Result<Request> {
    const MAX_BODY: usize = 8192 * 4320 * 4;
    let mut r = BufReader::with_capacity(1 << 16, c);
    let mut line = String::new();
    let mut head = r.by_ref().take(1 << 16);
    head.read_line(&mut line)?;
    let mut it = line.split_whitespace();
    let (method, target) = (it.next().context("żądanie")?.to_string(), it.next().context("żądanie")?.to_string());
    let (mut len, mut range) = (0usize, None);
    loop {
        let mut h = String::new();
        if head.read_line(&mut h)? == 0 || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            match k.to_ascii_lowercase().as_str() {
                "content-length" => len = v.trim().parse()?,
                "range" => range = Some(v.trim().to_string()),
                _ => {}
            }
        }
    }
    if len > MAX_BODY {
        bail!("za duże żądanie");
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    Ok(Request { method, path: decode(path), query: query.into(), range, body })
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten().and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn send(mut c: &TcpStream, status: &str, mime: &str, extra: &str, body: &[u8]) -> Result<()> {
    write!(c, "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n{extra}Connection: close\r\n\r\n", body.len())?;
    c.write_all(body)?;
    Ok(())
}

fn handle(c: TcpStream, sessions: &Sessions) -> Result<()> {
    c.set_nodelay(true)?;
    let rq = read_request(&c)?;
    let mut parts = rq.path.trim_start_matches('/').splitn(2, '/');
    let (key, rest) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let ses = sessions.lock().ok().and_then(|m| m.get(key).cloned());
    let Some(ses) = ses else { return send(&c, "404 Not Found", "text/plain", "", b"404") };
    let js = "application/json";
    match (rq.method.as_str(), rest) {
        ("GET", "") => send(&c, "200 OK", "text/html; charset=utf-8", "", PAGE.as_bytes()),
        ("GET", "info") => {
            let v = json!({"film": ses.video.file_name().map(|n| n.to_string_lossy()), "fragment": ses.shot, "dzwiek": ses.dir.join("oryginal.mp4").is_file()});
            send(&c, "200 OK", js, "", &serde_json::to_vec(&v)?)
        }
        ("GET", f) if f.starts_with("p/") => file(&c, &ses.dir, &f[2..], rq.range.as_deref()),
        ("POST", action) => match post(&ses, action, &rq) {
            Ok(v) => send(&c, "200 OK", js, "", &serde_json::to_vec(&v)?),
            Err(e) => send(&c, "400 Bad Request", js, "", &serde_json::to_vec(&json!({"blad": format!("{e:#}")}))?),
        },
        _ => send(&c, "404 Not Found", "text/plain", "", b"404"),
    }
}

/// Plik ze sceny; nic spoza jej katalogu. Zakresy bajtów są potrzebne do przewijania dźwięku.
fn file(c: &TcpStream, dir: &Path, rel: &str, range: Option<&str>) -> Result<()> {
    let p = match (dir.join(rel).canonicalize(), dir.canonicalize()) {
        (Ok(p), Ok(d)) if p.starts_with(&d) && p.is_file() => p,
        _ => return send(c, "404 Not Found", "text/plain", "", b"404"),
    };
    let mime = match p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "css" => "text/css",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "mp4" | "m4a" => "video/mp4",
        _ => "application/octet-stream",
    };
    let mut f = std::fs::File::open(&p)?;
    let len = f.metadata()?.len();
    let r = range.and_then(|r| r.strip_prefix("bytes=")).and_then(|r| r.split_once('-')).and_then(|(a, b)| Some((a.parse::<u64>().ok()?, b.parse::<u64>().unwrap_or(len.saturating_sub(1)).min(len.saturating_sub(1)))));
    match r {
        Some((a, b)) if a <= b => {
            let b = b.min(a + (4 << 20) - 1);
            f.seek(SeekFrom::Start(a))?;
            let mut buf = vec![0; (b - a + 1) as usize];
            f.read_exact(&mut buf)?;
            send(c, "206 Partial Content", mime, &format!("Accept-Ranges: bytes\r\nContent-Range: bytes {a}-{b}/{len}\r\n"), &buf)
        }
        _ => {
            let mut buf = Vec::new();
            f.read_to_end(&mut buf)?;
            send(c, "200 OK", mime, "Accept-Ranges: bytes\r\n", &buf)
        }
    }
}

fn post(ses: &Session, action: &str, rq: &Request) -> Result<Value> {
    // Podgląd nie może czekać na zapis, więc obsługa jest przed blokadą renderu.
    match action {
        "live/czekaj" => {
            let q: Value = serde_json::from_slice(&rq.body)?;
            let l = ses.live.lock().map_err(|_| anyhow!("podgląd"))?;
            let (l, _) = ses.live_wake.wait_timeout_while(l, std::time::Duration::from_secs(10), |l| q["v"] == l.v).map_err(|_| anyhow!("podgląd"))?;
            let data = if q["dv"] == l.dv { Value::Null } else { l.data.clone() };
            return Ok(json!({"v": l.v, "dv": l.dv, "t": l.t, "dane": data}));
        }
        "live/klatka" => {
            let n: Vec<usize> = rq.query.split(',').filter_map(|x| x.parse().ok()).collect();
            let [w, h] = n[..] else { bail!("wymiary") };
            if w == 0 || h == 0 || rq.body.len() != w * h * 4 {
                bail!("wymiary");
            }
            let mut l = ses.live.lock().map_err(|_| anyhow!("podgląd"))?;
            l.frame = Some(LiveFrame { w, h, rgba: rq.body.clone() });
            l.error = None;
            if let Some(c) = &l.ctx {
                c.request_repaint();
            }
            return Ok(json!({}));
        }
        "live/blad" => {
            let mut l = ses.live.lock().map_err(|_| anyhow!("podgląd"))?;
            l.error = Some(String::from_utf8_lossy(&rq.body).chars().take(300).collect());
            if let Some(c) = &l.ctx {
                c.request_repaint();
            }
            return Ok(json!({}));
        }
        _ => {}
    }
    let mut cur = ses.render.lock().map_err(|_| anyhow!("render"))?;
    match action {
        "dane" => {
            let v: Value = serde_json::from_slice(&rq.body)?;
            save_data(&ses.dir, v)?;
            Ok(json!({}))
        }
        "render/start" => {
            if let Some(old) = cur.take() {
                abandon(old);
            }
            let d = read_data(&ses.dir)?;
            let g = |k: &str| d[k].as_u64().filter(|v| (16..=8192).contains(v)).with_context(|| format!("dane.json: {k}"));
            let (w, h) = (g("szer")? as usize & !1, g("wys")? as usize & !1);
            let (num, den) = (d["fps"][0].as_u64().context("fps")? as u32, d["fps"][1].as_u64().context("fps")? as u32);
            let total = (d["czas"].as_f64().context("czas")? * num as f64 / den.max(1) as f64).round().max(1.0) as usize;
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
            let out = ses.dir.join(format!("klip-edytor-{stamp}.mp4"));
            let mut enc = ClipEncoder::new(&out.with_extension("part"), w, h, num, den, 17.0)?;
            // Kodowanie obok rysowania; krótka kolejka hamuje przeglądarkę, gdy koder nie nadąża.
            let (tx, rx) = sync_channel::<Vec<u8>>(3);
            let (o2, part) = (out.clone(), out.with_extension("part"));
            let thread = std::thread::spawn(move || {
                let mut n = 0;
                for px in rx {
                    enc.push(&rgba_frame(&px, w, h))?;
                    n += 1;
                }
                if n < total {
                    drop(enc);
                    let _ = std::fs::remove_file(&part);
                    bail!("przerwano po {n} z {total} klatek");
                }
                enc.finish()?;
                std::fs::rename(&part, &o2)?;
                Ok(())
            });
            if let Ok(mut p) = ses.progress.lock() {
                *p = Progress { done: 0, total, result: None };
            }
            *cur = Some(Render { w, h, next: 0, total, tx, thread, out });
            Ok(json!({"klatki": total, "szer": w, "wys": h}))
        }
        "render/klatka" => {
            let r = cur.as_mut().context("render nie jest uruchomiony")?;
            let n: usize = rq.query.strip_prefix("n=").and_then(|n| n.parse().ok()).context("numer klatki")?;
            if n != r.next || rq.body.len() != r.w * r.h * 4 || n >= r.total {
                bail!("zła klatka {n}");
            }
            r.next += 1;
            if let Ok(mut p) = ses.progress.lock() {
                p.done = r.next;
            }
            if r.tx.send(rq.body.clone()).is_err() {
                let r = cur.take().context("render")?;
                drop(r.tx);
                r.thread.join().map_err(|_| anyhow!("błąd kodera"))??;
            }
            Ok(json!({}))
        }
        "render/koniec" => {
            let r = cur.take().context("render nie jest uruchomiony")?;
            drop(r.tx);
            r.thread.join().map_err(|_| anyhow!("błąd kodera"))??;
            link::edit(&ses.video, |p| {
                let s = p.shots.iter_mut().find(|s| s.id == ses.shot).context("tego fragmentu nie ma już w projekcie")?;
                // Pierwszy klip ze sceny ze słowami: napisy programu by się dublowały.
                if s.clip.is_none() && read_data(&ses.dir)?["slowa"].as_array().is_some_and(|w| !w.is_empty()) {
                    s.hide_captions = true;
                }
                s.clip = Some(r.out.clone());
                s.on = true;
                s.status = ShotStatus::Ready;
                Ok(())
            })?;
            mark_rendered(&ses.dir)?;
            if let Ok(mut p) = ses.progress.lock() {
                p.result = Some(Ok(()));
            }
            Ok(json!({"plik": r.out}))
        }
        // Strona zgłasza, że zapis się nie udał.
        "blad" => {
            if let Ok(mut p) = ses.progress.lock() {
                p.result = Some(Err(String::from_utf8_lossy(&rq.body).chars().take(300).collect()));
            }
            Ok(json!({}))
        }
        "render/stop" => {
            if let Some(r) = cur.take() {
                abandon(r);
            }
            Ok(json!({}))
        }
        _ => bail!("nieznana czynność"),
    }
}

fn abandon(r: Render) {
    drop(r.tx);
    let _ = r.thread.join();
}

pub fn read_data(dir: &Path) -> Result<Value> {
    let p = dir.join("dane.json");
    serde_json::from_slice(&std::fs::read(&p).with_context(|| p.display().to_string())?).with_context(|| p.display().to_string())
}

/// Zapisz poprawione dane sceny. Znacznik `edytowane` chroni je przed nadpisaniem transkrypcją.
pub fn save_data(dir: &Path, mut v: Value) -> Result<()> {
    let old = read_data(dir)?;
    let dur = old["czas"].as_f64().unwrap_or(0.0);
    for w in v["slowa"].as_array().context("brak listy slowa")? {
        let (a, b) = (w["a"].as_f64().context("czas słowa")?, w["b"].as_f64().context("czas słowa")?);
        if !w["t"].is_string() || !(a >= 0.0 && b > a && b <= dur + 0.05) {
            bail!("słowo „{}”: zły czas {a:.2}–{b:.2} s (fragment trwa {dur:.2} s)", w["t"].as_str().unwrap_or(""));
        }
    }
    if old["stala_liczba"] == true && v["slowa"].as_array().map(Vec::len) != old["slowa"].as_array().map(Vec::len) {
        bail!("w tej scenie można zmieniać słowa, ale nie ich liczbę");
    }
    // Wymiary i długość wynikają z filmu, edytor ich nie zmienia.
    for k in ["szer", "wys", "fps", "czas", "tryb", "stala_liczba"] {
        match old.get(k) {
            Some(x) => v[k] = x.clone(),
            None => {
                v.as_object_mut().map(|o| o.remove(k));
            }
        }
    }
    v["edytowane"] = json!(true);
    // Scena różni się od klipu w filmie, dopóki nie zostanie zapisana do filmu.
    if v != old {
        v["do_zapisu"] = json!(true);
    }
    write_data(dir, &v)
}

pub fn mark_rendered(dir: &Path) -> Result<()> {
    let mut v = read_data(dir)?;
    v["do_zapisu"] = json!(false);
    write_data(dir, &v)
}

fn write_data(dir: &Path, v: &Value) -> Result<()> {
    let tmp = dir.join("dane.json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(v)?)?;
    std::fs::rename(tmp, dir.join("dane.json"))?;
    Ok(())
}

/// RGBA z canvasa → YUV 4:2:0 (BT.709, zakres ograniczony).
fn rgba_frame(px: &[u8], w: usize, h: usize) -> Frame {
    let mut y = Vec::with_capacity(w * h);
    for p in px.chunks_exact(4) {
        let (r, g, b) = (p[0] as f32, p[1] as f32, p[2] as f32);
        y.push((16.0 + 0.182586 * r + 0.614231 * g + 0.062007 * b).round() as u8);
    }
    let (cw, ch) = (w / 2, h / 2);
    let (mut u, mut v) = (Vec::with_capacity(cw * ch), Vec::with_capacity(cw * ch));
    for cy in 0..ch {
        for cx in 0..cw {
            let mut s = [0f32; 3];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let i = ((cy * 2 + dy) * w + cx * 2 + dx) * 4;
                for k in 0..3 {
                    s[k] += px[i + k] as f32 / 4.0;
                }
            }
            u.push((128.0 - 0.100644 * s[0] - 0.338572 * s[1] + 0.439216 * s[2]).round() as u8);
            v.push((128.0 + 0.439216 * s[0] - 0.398942 * s[1] - 0.040274 * s[2]).round() as u8);
        }
    }
    Frame { w, h, y, u, v, t: 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene() -> PathBuf {
        let d = std::env::temp_dir().join(format!("tv-edytor-{}", random_key()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("dane.json"), r#"{"szer":64,"wys":36,"fps":[30,1],"czas":2.0,"stala_liczba":true,"slowa":[{"t":"a","a":0,"b":1}]}"#).unwrap();
        std::fs::write(d.join("index.html"), "ok").unwrap();
        d
    }

    fn get(url: &str, range: Option<&str>) -> String {
        let (host, path) = url.trim_start_matches("http://").split_once('/').unwrap();
        let mut c = TcpStream::connect(host).unwrap();
        write!(c, "GET /{path} HTTP/1.1\r\n{}\r\n", range.map_or(String::new(), |r| format!("Range: {r}\r\n"))).unwrap();
        let mut s = Vec::new();
        c.read_to_end(&mut s).unwrap();
        String::from_utf8_lossy(&s).into_owned()
    }

    #[test]
    fn serves_only_scene_files_with_key() {
        let d = scene();
        let srv = Server::start().unwrap();
        let url = srv.open(Path::new("/x/film.mp4"), 1, d.clone()).unwrap();
        assert!(get(&format!("{url}p/index.html"), None).ends_with("ok"));
        assert!(get(&format!("{url}p/index.html"), Some("bytes=1-")).contains("bytes 1-1/2"));
        assert!(get(&format!("{url}p/../../../etc/passwd"), None).starts_with("HTTP/1.1 404"));
        assert!(get(&format!("{url}p/%2e%2e/%2e%2e/etc/passwd"), None).starts_with("HTTP/1.1 404"));
        assert!(get(&format!("http://127.0.0.1:{}/zly/p/index.html", srv.port), None).starts_with("HTTP/1.1 404"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn edits_are_checked_and_marked() {
        let d = scene();
        assert!(save_data(&d, json!({"slowa": [{"t": "x", "a": 1.0, "b": 0.5}]})).is_err());
        assert!(save_data(&d, json!({"slowa": []})).is_err());
        save_data(&d, json!({"szer": 9999, "slowa": [{"t": "nowe", "a": 0.2, "b": 0.9}]})).unwrap();
        let v = read_data(&d).unwrap();
        assert_eq!((v["szer"].as_u64(), v["slowa"][0]["t"].as_str(), v["edytowane"].as_bool()), (Some(64), Some("nowe"), Some(true)));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn colors_match_bt709() {
        let f = |c: [u8; 4]| {
            let f = rgba_frame(&c.repeat(4), 2, 2);
            [f.y[0], f.u[0], f.v[0]]
        };
        assert_eq!(f([255, 255, 255, 255]), [235, 128, 128]);
        assert_eq!(f([0, 0, 0, 255]), [16, 128, 128]);
        assert_eq!(f([0, 255, 0, 255]), [173, 42, 26]); // klucz zielonego tła w shots.rs
    }
}
