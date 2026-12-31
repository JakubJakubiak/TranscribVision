// Na Windows bez okna konsoli przy starcie aplikacji (tryb `cli` podpina się do konsoli rodzica).
#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod cutlist;
mod edytor;
mod export;
mod link;
mod mcp;
mod media;
mod montaz;
mod player;
mod preview;
mod project;
mod render;
mod shots;
mod speakers;
mod styles;
mod transcribe;
mod thumbs;
mod timeline;
mod tiny;
mod ui;
mod yt;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use anyhow::{Context, Result, bail};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("cli") {
        #[cfg(windows)]
        attach_console();
        return cli(&args[1..]);
    }
    // Serwer dla Claude i innych AI. Bez podpinania konsoli: stdin i stdout to protokół.
    if args.first().map(String::as_str) == Some("mcp") {
        return mcp::serve();
    }
    // `transcribvision edytor <film> <numer fragmentu>`: edytor sceny bez okna programu.
    if args.first().map(String::as_str) == Some("edytor") {
        #[cfg(windows)]
        attach_console();
        let video = PathBuf::from(args.get(1).context("podaj film")?).canonicalize()?;
        let id: u64 = args.get(2).context("podaj numer fragmentu")?.parse()?;
        let p = link::read(&video)?;
        let s = p.shots.iter().find(|s| s.id == id).context("nie ma takiego fragmentu")?;
        let dir = edytor::scene_dir(&video, s).context("ten fragment nie ma jeszcze sceny")?;
        let srv = edytor::Server::start()?;
        println!("{}", srv.open(&video, id, dir)?);
        loop {
            std::thread::park();
        }
    }
    // `transcribvision pobierz <adres> [katalog]`
    if args.first().map(String::as_str) == Some("pobierz") {
        #[cfg(windows)]
        attach_console();
        let dir = args.get(2).map(PathBuf::from).unwrap_or_else(yt::default_dir);
        let p = yt::download(args.get(1).context("podaj adres filmu")?, &dir, 1080, &|p, s| eprint!("\r\x1b[2K{:3.0}%  {s}", p * 100.0), &AtomicBool::new(false))?;
        eprintln!();
        println!("{}", p.display());
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("gpus") {
        #[cfg(windows)]
        attach_console();
        let g = transcribe::gpus();
        println!("Obsługa GPU: {}", if transcribe::GPU_BACKEND.is_empty() { "brak (wersja CPU)" } else { transcribe::GPU_BACKEND });
        for (i, n) in g.iter().enumerate() {
            println!("  {i}: {n}");
        }
        return Ok(());
    }
    app::run(args.first().map(PathBuf::from))
}

/// Tryb bez okna:
/// `transcribvision cli <wideo> [--model ID|ŚCIEŻKA|tinyasr] [--lang pl] [--translate] [--prompt "nazwy"] [--speakers N]
///  [--words plik.json] [--out wynik.mp4] [--no-cut] [--anim pop|karaoke|box|bounce|color] [--frame SEK plik.ppm]
///  [--cpu | --gpu NR] [--beam] [--cutlist]   (--cutlist: EDL, FCPXML i XML Premiere obok filmu)`
fn cli(args: &[String]) -> Result<()> {
    let video = PathBuf::from(args.first().context("podaj plik wideo")?);
    let get = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let has = |k: &str| args.iter().any(|a| a == k);
    let info = media::probe(&video)?;
    eprintln!("{}x{} {:.2} kl/s, {:.2} s", info.width, info.height, info.fps, info.duration);
    let audio = media::load_audio(&video).ok();
    let mut proj = project::Project::load(&video).unwrap_or_else(|| project::Project::new(video.clone()));
    if let Some(l) = get("--lang") {
        proj.language = l;
    }
    proj.translate = has("--translate");
    if let Some(p) = get("--prompt") {
        proj.prompt = p;
    }
    if let Some(a) = get("--anim") {
        proj.style.anim = match a.as_str() {
            "karaoke" => project::Anim::Karaoke,
            "box" => project::Anim::Box,
            "bounce" => project::Anim::Bounce,
            "color" => project::Anim::Color,
            _ => project::Anim::Pop,
        };
    }
    if let Some(wf) = get("--words") {
        proj.words = serde_json::from_slice(&std::fs::read(wf)?)?;
    }
    if let Some(m) = get("--model") {
        let path = if m.ends_with(".bin") { PathBuf::from(&m) } else { transcribe::model_path(&m) };
        // tinyasr sam pobiera brakujące pliki (~36 MB).
        if m != tiny::ID && !path.exists() {
            bail!("brak modelu {}", path.display());
        }
        let a16 = audio.as_ref().context("brak audio")?.to_mono_16k();
        let t0 = std::time::Instant::now();
        let device = if has("--cpu") { transcribe::Device::Cpu } else { get("--gpu").and_then(|g| g.parse().ok()).map_or(transcribe::Device::Auto, transcribe::Device::Gpu) };
        let opts = transcribe::Options { language: proj.language.clone(), translate: proj.translate, beam: has("--beam"), prompt: proj.prompt.clone(), device, fetch: true };
        let prog: transcribe::Report = Arc::new(|p, stage, detail| eprint!("\r\x1b[2K{:3.0}%  {stage}  {detail}", p * 100.0));
        let t = transcribe::transcribe(&a16, &path, &opts, prog, Arc::new(AtomicBool::new(false)))?;
        proj.words = t.words;
        let dur = a16.len() as f64 / 16_000.0;
        eprintln!("\n{} słów w {:.1} s ({:.1}× szybciej niż nagranie) · {}", proj.words.len(), t0.elapsed().as_secs_f64(), dur / t.seconds.max(0.01), t.device);
        let n: usize = get("--speakers").and_then(|s| s.parse().ok()).unwrap_or(1);
        speakers::diarize(&mut proj.words, &a16, n);
        proj.speakers = project::default_speakers(n);
    }
    let tl = proj.timeline(info.duration);
    let pages = proj.pages(&tl);
    eprintln!("Wycięto {:.2} s pauz ({} fragmentów), {} plansz napisów", tl.removed(info.duration), tl.segs.len(), pages.len());
    if has("--cutlist") {
        let (ch, rate) = audio.as_ref().map_or((0, 48_000), |a| (a.channels.len(), a.rate));
        let src = cutlist::Source { info: &info, audio_channels: ch, audio_rate: rate };
        for p in cutlist::write_all(&cutlist::Format::ALL, &src, &tl)? {
            eprintln!("Lista cięć: {}", p.display());
        }
    }
    for w in &proj.words {
        eprintln!("  {:6.2}-{:6.2} [{}] {}", w.start, w.end, w.speaker, w.text);
    }
    std::fs::write(video.with_extension("srt"), project::to_srt(&proj, &pages, false))?;
    std::fs::write(video.with_extension("kolor.srt"), project::to_srt(&proj, &pages, true))?;

    if let Some(i) = args.iter().position(|a| a == "--frame") {
        let t: f64 = args.get(i + 1).context("czas")?.parse()?;
        let out = args.get(i + 2).context("plik")?;
        let mut r = media::VideoReader::open(&video)?;
        let mut last = None;
        let mut f = r.frame_at(tl.out_to_src(t), &mut last, info.fps)?.context("brak klatki")?;
        let rend = render::CaptionRenderer::new(proj.style.font.as_deref())?;
        if let Some(pg) = project::page_at(&pages, t) {
            if let Some(ov) = rend.render(&proj, pg, t, f.w, f.h) {
                render::composite_yuv(&mut f, &ov);
            }
        }
        preview::write_ppm(&f, std::path::Path::new(out))?;
        eprintln!("Zapisano klatkę {out}");
    }
    if let Some(out) = get("--out") {
        let t0 = std::time::Instant::now();
        let opts = export::ExportOptions { burn_captions: true, cut_pauses: !has("--no-cut"), crf: 21.0 };
        export::export_mp4(&proj, &info, audio.as_ref(), std::path::Path::new(&out), &opts, &|p, s| eprint!("\r{s} {:3.0}%   ", p * 100.0), &AtomicBool::new(false))?;
        eprintln!("\nZapisano {out} w {:.1} s", t0.elapsed().as_secs_f64());
    }
    proj.save()?;
    Ok(())
}

/// Windows: podłącz wyjście do konsoli, z której uruchomiono program (dla trybu `cli`).
#[cfg(windows)]
fn attach_console() {
    unsafe extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
    }
    // SAFETY: wywołanie WinAPI bez wskaźników; ATTACH_PARENT_PROCESS = u32::MAX.
    unsafe {
        AttachConsole(u32::MAX);
    }
}
