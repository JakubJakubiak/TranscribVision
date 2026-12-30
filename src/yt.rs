//! Pobieranie filmów przez yt-dlp (YouTube i inne strony). Program sam znajduje yt-dlp,
//! a gdy go nie ma, pobiera oficjalny plik z GitHuba i sprawdza jego sumę SHA-256.
//! Obraz i dźwięk łączy w MP4 bez ffmpeg (craft-media).

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, bail};
use craft_media::isobmff::{self, Brand, Mp4Writer, TrackConfig, TrackKind, WriteSample, WriterOptions};
use sha2::{Digest, Sha256};

const EXE: &str = if cfg!(windows) { "yt-dlp.exe" } else { "yt-dlp" };

fn asset() -> &'static str {
    if cfg!(target_os = "macos") {
        "yt-dlp_macos"
    } else if cfg!(windows) {
        "yt-dlp.exe"
    } else if cfg!(target_arch = "aarch64") {
        "yt-dlp_linux_aarch64"
    } else {
        "yt-dlp_linux"
    }
}

fn bin_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(std::env::temp_dir).join("TranscribVision").join("bin")
}

/// Znajdź program: PATH, a potem typowe katalogi (aplikacja z Findera nie dostaje PATH z terminala).
pub fn find_tool(name: &str) -> Option<PathBuf> {
    let mut dirs_: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    dirs_.push(bin_dir());
    if let Some(h) = dirs::home_dir() {
        dirs_.extend([".local/bin", ".deno/bin", ".bun/bin"].map(|d| h.join(d)));
    }
    if !cfg!(windows) {
        dirs_.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from));
    }
    let file = if cfg!(windows) && !name.ends_with(".exe") { format!("{name}.exe") } else { name.into() };
    dirs_.into_iter().map(|d| d.join(&file)).find(|p| p.is_file())
}

pub fn ytdlp() -> Option<PathBuf> {
    find_tool(EXE)
}

pub fn default_dir() -> PathBuf {
    dirs::video_dir().or_else(dirs::home_dir).unwrap_or_else(std::env::temp_dir).join("TranscribVision")
}

/// Pobierz oficjalny yt-dlp do katalogu programu.
pub fn install(progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<PathBuf> {
    let base = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
    let sums = ureq::get(format!("{base}/SHA2-256SUMS")).call().context("lista sum kontrolnych yt-dlp")?.into_body().read_to_string()?;
    let want = sums.lines().filter_map(|l| l.split_once(char::is_whitespace)).find(|(_, n)| n.trim() == asset()).map(|(h, _)| h.to_lowercase()).context("brak sumy kontrolnej yt-dlp")?;
    let resp = ureq::get(format!("{base}/{}", asset())).call().context("pobieranie yt-dlp")?;
    let total: u64 = resp.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut body = resp.into_body();
    let mut r = body.as_reader();
    let (mut data, mut buf) = (Vec::new(), vec![0u8; 1 << 16]);
    loop {
        if cancel.load(Ordering::Relaxed) {
            bail!("przerwano");
        }
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        if total > 0 {
            progress(data.len() as f32 / total as f32);
        }
    }
    let got: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
    if got != want {
        bail!("suma kontrolna yt-dlp się nie zgadza, plik odrzucony");
    }
    std::fs::create_dir_all(bin_dir())?;
    let dest = bin_dir().join(EXE);
    let tmp = dest.with_extension("part");
    std::fs::write(&tmp, &data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&tmp, &dest)?;
    Ok(dest)
}

pub fn check_url(url: &str) -> Result<&str> {
    let u = url.trim();
    if !(u.starts_with("https://") || u.starts_with("http://")) || u.contains(char::is_whitespace) {
        bail!("wklej pełny adres filmu (https://…)");
    }
    Ok(u)
}

/// Pobierz film do `dir` jako MP4 (H.264 + AAC), który program umie otworzyć.
pub fn download(url: &str, dir: &Path, max_height: u32, progress: &dyn Fn(f32, &str), cancel: &AtomicBool) -> Result<PathBuf> {
    let url = check_url(url)?;
    let tool = ytdlp().context("nie ma yt-dlp — kliknij „Pobierz yt-dlp” w zakładce Montaż AI")?;
    std::fs::create_dir_all(dir)?;
    // Najpierw osobno obraz i dźwięk (pełna jakość), a gdy strona ma tylko gotowe pliki — jeden plik.
    let split = format!("bv*[vcodec^=avc1][ext=mp4][height<={max_height}],ba[acodec^=mp4a][ext=m4a]");
    let files = match run(&tool, url, dir, &split, progress, cancel) {
        Ok(f) if !f.is_empty() => f,
        Err(e) if cancel.load(Ordering::Relaxed) => return Err(e),
        Err(e) if !e.to_string().contains("format is not available") => return Err(e),
        _ => run(&tool, url, dir, "b[ext=mp4][vcodec^=avc1]/b[ext=mp4]/ba[ext=m4a]/b", progress, cancel)?,
    };
    let video = files.first().cloned().context("yt-dlp nie podał pliku")?;
    let out = clean_name(&video);
    match files.get(1) {
        Some(audio) => {
            progress(0.97, "Łączenie obrazu z dźwiękiem");
            remux(&video, audio, &out).context("łączenie obrazu z dźwiękiem")?;
            let _ = std::fs::remove_file(audio);
            let _ = std::fs::remove_file(&video);
        }
        None => std::fs::rename(&video, &out)?,
    }
    progress(1.0, "Gotowe");
    Ok(out)
}

/// `Tytuł [id].f137.mp4` → `Tytuł [id].mp4`
fn clean_name(p: &Path) -> PathBuf {
    let stem = p.file_stem().unwrap_or_default().to_string_lossy();
    let base = stem.rfind(".f").map_or(stem.as_ref(), |i| &stem[..i]);
    p.with_file_name(format!("{base}.{}", p.extension().map_or("mp4".into(), |e| e.to_string_lossy())))
}

fn run(tool: &Path, url: &str, dir: &Path, format: &str, progress: &dyn Fn(f32, &str), cancel: &AtomicBool) -> Result<Vec<PathBuf>> {
    let mut c = Command::new(tool);
    c.args(["--ignore-config", "--no-playlist", "--newline", "--progress", "--no-simulate", "--encoding", "utf-8", "--color", "never", "--fixup", "never", "--windows-filenames"])
        .args(["-f", format, "-o", "%(title).80B [%(id)s].f%(format_id)s.%(ext)s"])
        .args(["--progress-template", "download:TVPOSTEP|%(progress.downloaded_bytes)s|%(progress.total_bytes,progress.total_bytes_estimate)s|%(info.vcodec)s"])
        .args(["--print", "after_move:TVPLIK|%(filepath)s"])
        .arg("-P")
        .arg(dir);
    // YouTube wymaga silnika JavaScript; deno jest domyślny, resztę trzeba wskazać.
    for js in ["deno", "node", "bun"] {
        if let Some(p) = find_tool(js) {
            c.arg("--js-runtimes").arg(format!("{js}:{}", p.display()));
        }
    }
    c.arg("--").arg(url).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // bez okna konsoli
    }
    let mut child = c.spawn().with_context(|| format!("uruchamianie {}", tool.display()))?;
    let err = Arc::new(Mutex::new(String::new()));
    let (e2, mut se) = (err.clone(), child.stderr.take().context("stderr")?);
    let et = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = se.read_to_end(&mut s);
        if let Ok(mut e) = e2.lock() {
            *e = String::from_utf8_lossy(&s).into_owned();
        }
    });
    let (tx, rx) = std::sync::mpsc::channel();
    let so = child.stdout.take().context("stdout")?;
    std::thread::spawn(move || {
        for l in BufReader::new(so).split(b'\n').map_while(Result::ok) {
            if tx.send(String::from_utf8_lossy(&l).trim().to_string()).is_err() {
                break;
            }
        }
    });
    progress(0.01, "Szukanie filmu");
    let mut files = Vec::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("przerwano");
        }
        match rx.recv_timeout(std::time::Duration::from_millis(150)) {
            Ok(l) => {
                if let Some(p) = l.strip_prefix("TVPLIK|") {
                    files.push(PathBuf::from(p));
                } else if let Some(r) = l.strip_prefix("TVPOSTEP|") {
                    let v: Vec<&str> = r.split('|').collect();
                    let n = |i: usize| v.get(i).and_then(|x| x.parse::<f32>().ok());
                    let (audio, frac) = (v.get(2) == Some(&"none"), n(0).zip(n(1)).map_or(0.0, |(a, b)| (a / b.max(1.0)).min(1.0)));
                    if audio { progress(0.85 + 0.11 * frac, "Pobieranie dźwięku") } else { progress(0.02 + 0.83 * frac, "Pobieranie obrazu") }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
    }
    let st = child.wait()?;
    let _ = et.join();
    if !st.success() {
        let e = err.lock().map(|e| e.clone()).unwrap_or_default();
        let msg = e.lines().rev().find(|l| l.starts_with("ERROR:")).unwrap_or(e.lines().last().unwrap_or("nieznany błąd")).to_string();
        let old = if msg.contains("403") || msg.contains("no such option") || msg.contains("Sign in") { " (często pomaga nowsza wersja yt-dlp)" } else { "" };
        bail!("yt-dlp: {}{old}", msg.trim_start_matches("ERROR:").trim());
    }
    Ok(files)
}

/// Złóż ścieżkę obrazu i ścieżkę dźwięku w jeden MP4 bez ponownego kodowania.
pub fn remux(video: &Path, audio: &Path, out: &Path) -> Result<()> {
    let e = |e: isobmff::Error| anyhow!("MP4: {e}");
    let tmp = out.with_extension("part");
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&tmp)?;
    let mut mux = Mp4Writer::new(file, WriterOptions::new(Brand::Mp4)).map_err(e)?;
    let mut src = Vec::new();
    for (path, kind) in [(video, TrackKind::Video), (audio, TrackKind::Audio)] {
        let f = std::fs::File::open(path)?;
        let mp4 = isobmff::open(std::fs::File::open(path)?).map_err(e)?;
        let ti = mp4.track_of_kind(kind).with_context(|| format!("brak ścieżki w {}", path.display()))?;
        let t = &mp4.tracks[ti];
        let entry = t.entries.first().cloned().context("brak opisu kodeka")?;
        let mut tc = TrackConfig::new(entry, t.timescale);
        // Przesunięcie początku (klatki B, rozbieg AAC) musi zostać, inaczej dźwięk się rozjedzie.
        tc.media_start = (t.edit_offset < 0).then_some(-t.edit_offset);
        let id = mux.add_track(tc).map_err(e)?;
        src.push((f, mp4, ti, id, 0usize));
    }
    // Próbki na przemian według czasu, żeby plik dobrze się przewijał.
    loop {
        let next = src
            .iter()
            .enumerate()
            .filter_map(|(k, (_, m, ti, _, i))| m.tracks[*ti].samples.get(*i).map(|s| (k, s.dts as f64 / m.tracks[*ti].timescale as f64)))
            .min_by(|a, b| a.1.total_cmp(&b.1));
        let Some((k, _)) = next else { break };
        let (f, m, ti, id, i) = &mut src[k];
        let s = m.tracks[*ti].samples[*i];
        let data = m.read_sample(&*f, *ti, *i).map_err(e)?;
        mux.write_sample(*id, WriteSample { data: &data, duration: s.duration, composition_offset: (s.pts - s.dts) as i32, is_sync: s.is_sync }).map_err(e)?;
        *i += 1;
    }
    mux.finish_faststart().map_err(e)?;
    std::fs::rename(&tmp, out)?;
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_urls() {
        assert_eq!(clean_name(Path::new("/a/Mój film. 1 [x.fy].f137.mp4")), PathBuf::from("/a/Mój film. 1 [x.fy].mp4"));
        assert!(check_url(" https://youtu.be/abc ").is_ok());
        assert!(check_url("--exec rm").is_err());
        assert!(check_url("file:///etc/passwd").is_err());
    }

    /// Wymaga plików z ffmpeg: `TV_REMUX=katalog cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn remux_fragmented_streams() {
        let d = PathBuf::from(std::env::var("TV_REMUX").unwrap());
        remux(&d.join("v.mp4"), &d.join("a.m4a"), &d.join("razem.mp4")).unwrap();
        let i = crate::media::probe(&d.join("razem.mp4")).unwrap();
        assert!(i.has_video && crate::media::load_audio(&d.join("razem.mp4")).is_ok());
    }
}
