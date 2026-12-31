//! Serwer MCP (stdio, JSON-RPC po jednej wiadomości w wierszu): `transcribvision mcp`.
//! Claude, Codex, Cursor i inne AI czytają przez niego fragmenty z opisami, oglądają
//! klatki, podłączają gotowe klipy i robią zwykły montaż. Zmiany od razu widać w oknie.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use serde_json::{Value, json};

use crate::export::{ExportOptions, export_mp4, fps_ratio};
use crate::media::{self, Frame, MediaInfo, VideoReader};
use crate::project::{Anim, Clip, Project, Shot, ShotMode, ShotStatus};
use crate::{link, project, render, shots, speakers, styles, transcribe, yt};

pub const INSTRUCTIONS: &str = include_str!("../docs/MONTAZ_AI.md");
const TEMPLATE: [(&str, &str); 3] = [
    ("index.html", include_str!("../assets/szablon/index.html")),
    ("scena.js", include_str!("../assets/szablon/scena.js")),
    ("film.mjs", include_str!("../assets/szablon/film.mjs")),
];
const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

#[derive(Default)]
struct JobState {
    name: String,
    progress: f32,
    stage: String,
    result: Option<Result<String, String>>,
}

#[derive(Default)]
struct Server {
    job: Arc<Mutex<Option<JobState>>>,
    editor: Option<crate::edytor::Server>,
}

pub fn serve() -> Result<()> {
    transcribe::quiet_logs();
    let mut srv = Server::default();
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().split(b'\n') {
        let line = line?;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let reply = match serde_json::from_slice::<Value>(&line) {
            Ok(m) => srv.handle(&m),
            Err(_) => Some(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "niepoprawny JSON"}})),
        };
        if let Some(r) = reply {
            serde_json::to_writer(&mut out, &r)?;
            out.write_all(b"\n")?;
            out.flush()?;
        }
    }
    Ok(())
}

fn text(s: impl Into<String>) -> Value {
    json!({"type": "text", "text": s.into()})
}

impl Server {
    fn handle(&mut self, m: &Value) -> Option<Value> {
        // Powiadomienia (bez id) nie dostają odpowiedzi.
        let id = m.get("id").filter(|i| !i.is_null())?.clone();
        let p = &m["params"];
        let r: Result<Value, (i32, String)> = match m["method"].as_str().unwrap_or("") {
            "initialize" => {
                let v = p["protocolVersion"].as_str().filter(|v| VERSIONS.contains(v)).unwrap_or(VERSIONS[0]);
                Ok(json!({
                    "protocolVersion": v,
                    "capabilities": {"tools": {}, "prompts": {}},
                    "serverInfo": {"name": "transcribvision", "title": "TranscribVision", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": "Montaż wideo w TranscribVision. Zacznij od get_project, a przed pracą nad fragmentem przeczytaj get_instructions. Przerabiaj tylko fragmenty zaznaczone przez użytkownika."
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": tools()})),
            "tools/call" => {
                let name = p["name"].as_str().unwrap_or("");
                Ok(match self.call(name, &p["arguments"]) {
                    Ok(c) => json!({"content": c}),
                    Err(e) => json!({"content": [text(format!("Błąd: {e:#}"))], "isError": true}),
                })
            }
            "prompts/list" => Ok(json!({"prompts": [{"name": "montaz", "title": "Zrób fragmenty", "description": "Przerób fragmenty zaznaczone w TranscribVision"}]})),
            "prompts/get" if p["name"] == "montaz" => Ok(json!({"messages": [{"role": "user", "content": text(PROMPT)}]})),
            other => Err((-32601, format!("nieznana metoda {other}"))),
        };
        Some(match r {
            Ok(v) => json!({"jsonrpc": "2.0", "id": id, "result": v}),
            Err((code, message)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
        })
    }

    fn call(&mut self, name: &str, a: &Value) -> Result<Vec<Value>> {
        let ok = |v: Value| Ok(vec![text(serde_json::to_string_pretty(&v)?)]);
        match name {
            "get_instructions" => return Ok(vec![text(INSTRUCTIONS)]),
            "job_status" => return ok(self.job_status()),
            "download_video" => {
                let url = yt::check_url(a["url"].as_str().context("podaj url")?)?.to_string();
                if yt::ytdlp().is_none() {
                    bail!("nie ma yt-dlp. Poproś użytkownika, żeby kliknął „Pobierz yt-dlp” w zakładce Montaż AI.");
                }
                let h = a["max_height"].as_u64().unwrap_or(1080).clamp(144, 4320) as u32;
                return self.start("download_video", move |rep| {
                    let p = yt::download(&url, &yt::default_dir(), h, &|p, s| rep(p, s), &AtomicBool::new(false))?;
                    link::request_open(&p)?;
                    Ok(p.display().to_string())
                });
            }
            "open_in_app" => {
                let p = PathBuf::from(a["video"].as_str().context("podaj video")?);
                media::probe(&p)?;
                link::request_open(&p)?;
                return Ok(vec![text("Okno programu otworzy ten film, jeśli jest uruchomione i ma włączone połączenie z AI.")]);
            }
            _ => {}
        }

        let active = link::active();
        let video = match a["video"].as_str() {
            Some(v) => PathBuf::from(v),
            None => active.as_ref().map(|x| x.video.clone()).context("w programie nie jest otwarty żaden film; podaj `video` albo poproś użytkownika o otwarcie filmu")?,
        };
        let info = media::probe(&video).with_context(|| video.display().to_string())?;
        let dur = info.duration;
        let range = |k0: &str, k1: &str| -> Result<(f64, f64)> {
            let (x, y) = (a[k0].as_f64().with_context(|| format!("podaj {k0} (sekundy)"))?, a[k1].as_f64().with_context(|| format!("podaj {k1} (sekundy)"))?);
            if !(x < y && x >= 0.0 && x < dur) {
                bail!("zły zakres {x}–{y}; film trwa {dur:.2} s");
            }
            Ok((x, y.min(dur)))
        };
        let id = || a["id"].as_u64().context("podaj id fragmentu");
        match name {
            "get_project" => {
                let p = link::read(&video)?;
                let tl = p.timeline(dur);
                let act = active.filter(|x| x.video == video);
                ok(json!({
                    "video": video, "width": info.width, "height": info.height, "fps": info.fps, "duration": r2(dur),
                    "duration_after_cuts": r2(tl.total), "words": p.words.len(), "language": p.language,
                    "playhead": act.as_ref().map(|x| r2(x.playhead)), "selected_fragment": act.and_then(|x| x.shot),
                    "style": style_json(&p.ai_style),
                    "fragments": p.shots.iter().map(shot_json).collect::<Vec<_>>(),
                    "clips": p.clips_or_full(dur).iter().map(|c| json!({"from": r2(c.src0), "to": r2(c.src1)})).collect::<Vec<_>>(),
                    "captions": {"anim": p.style.anim, "size": p.style.size, "pos_y": p.style.pos_y, "uppercase": p.style.uppercase, "max_words": p.style.max_words, "font": p.style.font},
                    "cut_pauses": p.cuts.enabled,
                }))
            }
            "get_transcript" => {
                let p = link::read(&video)?;
                let (x, y) = (a["from"].as_f64().unwrap_or(0.0), a["to"].as_f64().unwrap_or(dur));
                let mut s = String::from("nr | od | do | mówca | słowo\n");
                for (i, w) in p.words.iter().enumerate().filter(|(_, w)| w.end > x && w.start < y) {
                    s += &format!("{i} | {:.2} | {:.2} | {} | {}{}\n", w.start, w.end, w.speaker + 1, w.text, if w.cut { "  [wycięte]" } else { "" });
                }
                Ok(vec![text(s)])
            }
            "set_style" => {
                let st = link::edit(&video, |p| {
                    if let Some(s) = a["style"].as_str() {
                        p.ai_style = styles::AiStyle { custom: p.ai_style.custom.clone(), ..styles::AiStyle::of(style_id(s)?) };
                    }
                    if let Some(c) = a["colors"].as_array() {
                        if c.len() != 4 {
                            bail!("colors to 4 kolory: tło, główny, jasny, dodatek");
                        }
                        for (dst, v) in p.ai_style.colors.iter_mut().zip(c) {
                            *dst = parse_hex(v.as_str().unwrap_or(""))?;
                        }
                    }
                    if let Some(c) = a["custom"].as_str() {
                        p.ai_style.custom = c.into();
                    }
                    Ok(p.ai_style.clone())
                })?;
                ok(style_json(&st))
            }
            "add_fragment" => {
                let (x, y) = range("from", "to")?;
                let style = a["style"].as_str().map(style_id).transpose()?;
                let s = link::edit(&video, |p| {
                    let id = p.add_shot(dur, x, y, a["description"].as_str().unwrap_or(""))?;
                    let s = find(p, id)?;
                    s.style = style.map(String::from);
                    Ok(shot_json(s))
                })?;
                ok(s)
            }
            "update_fragment" => {
                let id = id()?;
                let s = link::edit(&video, |p| {
                    let s = find(p, id)?;
                    let (x, y) = (a["from"].as_f64().unwrap_or(s.src0), a["to"].as_f64().unwrap_or(s.src1));
                    if !(x >= 0.0 && y <= dur + 0.01 && y - x >= 0.2) {
                        bail!("zły zakres {x}–{y}; film trwa {dur:.2} s");
                    }
                    (s.src0, s.src1) = (x, y.min(dur));
                    if let Some(d) = a["description"].as_str() {
                        s.desc = d.into();
                    }
                    if let Some(n) = a["note"].as_str() {
                        s.note = n.into();
                    }
                    if let Some(e) = a["enabled"].as_bool() {
                        s.on = e;
                    }
                    if let Some(h) = a["hide_captions"].as_bool() {
                        s.hide_captions = h;
                    }
                    if !a["status"].is_null() {
                        s.status = serde_json::from_value(a["status"].clone()).context("status: todo, in_progress, ready, needs_fix")?;
                    }
                    if !a["mode"].is_null() {
                        s.mode = mode(&a["mode"])?;
                    }
                    if let Some(st) = a["style"].as_str() {
                        s.style = Some(style_id(st)?.into());
                    }
                    Ok(shot_json(s))
                })?;
                ok(s)
            }
            "remove_fragment" => {
                let id = id()?;
                link::edit(&video, |p| {
                    find(p, id)?;
                    p.shots.retain(|s| s.id != id);
                    Ok(())
                })?;
                Ok(vec![text(format!("Usunięto fragment {id}. Pliki klipu zostały na dysku."))])
            }
            "get_task" => {
                let p = link::read(&video)?;
                let s = p.shots.iter().find(|s| Some(s.id) == a["id"].as_u64()).context("nie ma takiego fragmentu")?;
                ok(task(&p, s, &info))
            }
            "prepare_fragment" => {
                let id = id()?;
                let p = link::read(&video)?;
                let s = p.shots.iter().find(|s| s.id == id).context("nie ma takiego fragmentu")?.clone();
                let dir = prepare(&p, &s, &info)?;
                link::edit(&video, |p| {
                    let s = find(p, id)?;
                    s.status = ShotStatus::InProgress;
                    Ok(())
                })?;
                Ok(vec![text(format!(
                    "Katalog fragmentu: {0}\nPliki: oryginal.mp4 (wycinek z dźwiękiem), dane.json, scena.js, film.mjs, index.html, grafiki/\n\nZmień scena.js według opisu, a potem w tym katalogu:\n  node film.mjs arkusz podglad.jpg\n  node film.mjs wideo klip.mp4\ni podłącz wynik: attach_clip {{\"id\": {id}, \"path\": \"{0}/klip.mp4\"}}",
                    dir.display()
                ))])
            }
            "edit_clip_text" => {
                let id = id()?;
                let p = link::read(&video)?;
                let s = p.shots.iter().find(|s| s.id == id).context("nie ma takiego fragmentu")?;
                let dir = crate::edytor::scene_dir(&video, s).context("ten fragment nie ma sceny; użyj prepare_fragment")?;
                let mut d = crate::edytor::read_data(&dir)?;
                for (key, req) in [("words", "slowa"), ("texts", "teksty")] {
                    for c in a[key].as_array().into_iter().flatten() {
                        let i = c["index"].as_u64().context("podaj index")? as usize;
                        let w = d[req].get_mut(i).with_context(|| format!("{key}: nie ma pozycji {i}"))?;
                        for (from, to) in [("text", "t"), ("from", "a"), ("to", "b")] {
                            if !c[from].is_null() {
                                w[to] = c[from].clone();
                            }
                        }
                    }
                }
                if !a["words"].is_null() || !a["texts"].is_null() {
                    crate::edytor::save_data(&dir, d)?;
                    d = crate::edytor::read_data(&dir)?;
                }
                let list = |k: &str| d[k].as_array().map(|v| v.iter().enumerate().map(|(i, w)| json!({"index": i, "text": w["t"], "from": w["a"], "to": w["b"]})).collect::<Vec<_>>()).unwrap_or_default();
                ok(json!({"dir": dir, "words": list("slowa"), "texts": list("teksty"), "next": "Po zmianie wyrenderuj scenę (node film.mjs wideo NOWA_NAZWA.mp4 w katalogu dir) i podłącz ją przez attach_clip albo poproś użytkownika o „Zapisz do filmu” w edytorze."}))
            }
            "open_editor" => {
                let id = id()?;
                let p = link::read(&video)?;
                let s = p.shots.iter().find(|s| s.id == id).context("nie ma takiego fragmentu")?;
                let dir = crate::edytor::scene_dir(&video, s).context("ten fragment nie ma sceny; użyj prepare_fragment")?;
                let srv = match self.editor.take() {
                    Some(e) => e,
                    None => crate::edytor::Server::start()?,
                };
                let url = srv.open(&video, id, dir)?;
                self.editor = Some(srv);
                Ok(vec![text(format!("Edytor działa do końca tej sesji AI: {url}\nPodaj ten adres użytkownikowi."))])
            }
            "attach_clip" => {
                let id = id()?;
                let path = PathBuf::from(a["path"].as_str().context("podaj path do klipu")?);
                if !path.is_absolute() {
                    bail!("podaj pełną ścieżkę do klipu");
                }
                let ci = media::probe(&path).with_context(|| path.display().to_string())?;
                if !ci.has_video || VideoReader::open(&path)?.next_frame()?.is_none() {
                    bail!("klip nie ma obrazu, który program umie odczytać (H.264 lub HEVC w MP4/MOV)");
                }
                let s = link::edit(&video, |p| {
                    let s = find(p, id)?;
                    s.clip = Some(path.clone());
                    if !a["mode"].is_null() {
                        s.mode = mode(&a["mode"])?;
                    }
                    if let Some(h) = a["hide_captions"].as_bool() {
                        s.hide_captions = h;
                    }
                    s.status = ShotStatus::Ready;
                    s.on = true;
                    if let Some(n) = a["note"].as_str() {
                        s.note = n.into();
                    }
                    Ok(s.clone())
                })?;
                if let Some(d) = path.parent().filter(|d| d.join("dane.json").is_file()) {
                    let _ = crate::edytor::mark_rendered(d);
                }
                let mut msg = format!("Klip podłączony do fragmentu {id}. Sprawdź wynik: get_frames {{\"id\": {id}, \"source\": \"result\"}}.");
                let want = s.src1 - s.src0;
                if (ci.duration - want).abs() > 0.1 {
                    msg += &format!("\nUwaga: klip trwa {:.2} s, a fragment {want:.2} s.", ci.duration);
                }
                if (ci.width * info.height).abs_diff(ci.height * info.width) * 50 > ci.width * info.height {
                    msg += &format!("\nUwaga: klip {}×{} ma inne proporcje niż film {}×{} i zostanie przycięty.", ci.width, ci.height, info.width, info.height);
                }
                Ok(vec![text(msg)])
            }
            "get_frames" => {
                let p = link::read(&video)?;
                let shot = match a["id"].as_u64() {
                    Some(i) => Some(p.shots.iter().find(|s| s.id == i).context("nie ma takiego fragmentu")?),
                    None => None,
                };
                let times: Vec<f64> = match a["times"].as_array() {
                    Some(t) => t.iter().filter_map(Value::as_f64).map(|t| t + shot.map_or(0.0, |s| s.src0)).collect(),
                    None => {
                        let (x, y) = match shot {
                            Some(s) => (s.src0, s.src1),
                            None => range("from", "to").context("podaj id fragmentu, times albo from i to")?,
                        };
                        let n = a["count"].as_u64().unwrap_or(6).clamp(1, 12);
                        (0..n).map(|i| x + (y - x) * (i as f64 + 0.5) / n as f64).collect()
                    }
                };
                if times.is_empty() || times.len() > 12 || times.iter().any(|t| !(0.0..=dur).contains(t)) {
                    bail!("od 1 do 12 chwil w granicach filmu (0–{dur:.2} s)");
                }
                let result = a["source"] == "result";
                let png = sheet(&p, &info, &times, result)?;
                let list: Vec<String> = times.iter().map(|t| format!("{t:.2}")).collect();
                Ok(vec![
                    text(format!("{} klatki od lewej do prawej, wierszami; czas w filmie (s): {}", if result { "Gotowe" } else { "Oryginalne" }, list.join(", "))),
                    json!({"type": "image", "data": base64::engine::general_purpose::STANDARD.encode(png), "mimeType": "image/png"}),
                ])
            }
            "cut_range" => {
                let (x, y) = range("from", "to")?;
                let total = link::edit(&video, |p| {
                    p.cut_range(dur, x, y)?;
                    Ok(p.timeline(dur).total)
                })?;
                Ok(vec![text(format!("Wycięto {x:.2}–{y:.2} s. Film trwa teraz {total:.2} s."))])
            }
            "set_clips" => {
                let list = a["clips"].as_array().context("podaj clips: [{from, to}, …]")?;
                let mut clips = Vec::new();
                for (i, c) in list.iter().enumerate() {
                    let (x, y) = (c["from"].as_f64().context("from")?, c["to"].as_f64().context("to")?);
                    if !(x >= 0.0 && y <= dur + 0.01 && y - x >= 0.1) {
                        bail!("klip {}: zły zakres {x}–{y}; film trwa {dur:.2} s", i + 1);
                    }
                    clips.push(Clip { id: i as u64 + 1, src0: x, src1: y.min(dur) });
                }
                if clips.is_empty() {
                    bail!("lista klipów jest pusta");
                }
                let total = link::edit(&video, |p| {
                    p.clips = clips;
                    Ok(p.timeline(dur).total)
                })?;
                Ok(vec![text(format!("Ustawiono {} klipów. Film trwa teraz {total:.2} s.", list.len()))])
            }
            "cut_words" => {
                let idx: Vec<usize> = a["indices"].as_array().context("podaj indices (numery z get_transcript)")?.iter().filter_map(|v| v.as_u64().map(|v| v as usize)).collect();
                let cut = a["cut"].as_bool().unwrap_or(true);
                let words = link::edit(&video, |p| {
                    idx.iter()
                        .map(|&i| {
                            let w = p.words.get_mut(i).with_context(|| format!("nie ma słowa nr {i}"))?;
                            w.cut = cut;
                            Ok(w.text.clone())
                        })
                        .collect::<Result<Vec<_>>>()
                })?;
                Ok(vec![text(format!("{}: {}", if cut { "Wycięto" } else { "Przywrócono" }, words.join(" ")))])
            }
            "set_captions" => {
                link::edit(&video, |p| {
                    let s = &mut p.style;
                    if let Some(v) = a["anim"].as_str() {
                        s.anim = match v {
                            "pop" => Anim::Pop,
                            "karaoke" => Anim::Karaoke,
                            "box" => Anim::Box,
                            "bounce" => Anim::Bounce,
                            "color" => Anim::Color,
                            _ => bail!("anim: pop, karaoke, box, bounce, color"),
                        };
                    }
                    if let Some(v) = a["size"].as_f64() {
                        s.size = v.clamp(0.03, 0.16) as f32;
                    }
                    if let Some(v) = a["pos_y"].as_f64() {
                        s.pos_y = v.clamp(0.08, 0.95) as f32;
                    }
                    if let Some(v) = a["max_words"].as_u64() {
                        s.max_words = v.clamp(1, 12) as usize;
                    }
                    if let Some(v) = a["uppercase"].as_bool() {
                        s.uppercase = v;
                    }
                    if let Some(v) = a["text_color"].as_str() {
                        s.text_color = parse_hex(v)?;
                    }
                    if let Some(v) = a["highlight"].as_str() {
                        s.highlight = parse_hex(v)?;
                        s.color_by_speaker = false;
                    }
                    if let Some(v) = a["cut_pauses"].as_bool() {
                        p.cuts.enabled = v;
                    }
                    Ok(())
                })?;
                Ok(vec![text("Zmieniono wygląd napisów.")])
            }
            "transcribe" => {
                let language = a["language"].as_str().map(String::from).unwrap_or(link::read(&video)?.language);
                let model = match a["model"].as_str() {
                    Some(m) => transcribe::MODELS.iter().find(|x| x.id == m).map(|x| x.id).context("nieznany model")?,
                    None => transcribe::MODELS.iter().find(|m| transcribe::model_installed(m.id, &language)).map(|m| m.id).context("nie ma pobranego modelu; poproś użytkownika o pobranie go w zakładce Napisy")?,
                };
                if !transcribe::model_installed(model, &language) {
                    bail!("model {model} nie jest pobrany (język: {language})");
                }
                let n = a["speakers"].as_u64().unwrap_or(1).clamp(1, 6) as usize;
                self.start("transcribe", move |rep| {
                    let p = link::read(&video)?;
                    let a16 = media::load_audio(&video)?.to_mono_16k();
                    let opts = transcribe::Options { language: language.clone(), translate: false, beam: false, prompt: p.prompt, device: transcribe::Device::Auto, fetch: false };
                    let mut t = transcribe::transcribe(&a16, &transcribe::model_path(model), &opts, Arc::new(move |p, s, _| rep(p, s)), Arc::new(AtomicBool::new(false)))?;
                    speakers::diarize(&mut t.words, &a16, n);
                    let count = t.words.len();
                    link::edit(&video, |p| {
                        p.words = t.words;
                        p.language = language;
                        if p.speakers.len() != n {
                            p.speakers = project::default_speakers(n);
                        }
                        Ok(())
                    })?;
                    Ok(format!("{count} słów"))
                })
            }
            "export_video" => {
                let out = a["path"].as_str().map(PathBuf::from).unwrap_or_else(|| {
                    let stem = video.file_stem().unwrap_or_default().to_string_lossy();
                    video.with_file_name(format!("{stem}_montaz.mp4"))
                });
                if out == video || out.extension().is_none_or(|e| !e.eq_ignore_ascii_case("mp4")) {
                    bail!("wynik musi być osobnym plikiem .mp4");
                }
                if out.exists() && a["overwrite"] != true {
                    bail!("{} już istnieje; podaj inną nazwę albo overwrite: true", out.display());
                }
                let burn = a["captions"].as_bool().unwrap_or(true);
                self.start("export_video", move |rep| {
                    let p = link::read(&video)?;
                    let audio = media::load_audio(&video).ok();
                    let opts = ExportOptions { burn_captions: burn && !p.words.is_empty(), cut_pauses: true, crf: 20.0 };
                    export_mp4(&p, &info, audio.as_ref(), &out, &opts, &|p, s| rep(p, s), &AtomicBool::new(false))?;
                    Ok(out.display().to_string())
                })
            }
            _ => Err(anyhow!("nieznane narzędzie {name}")),
        }
    }

    fn job_status(&self) -> Value {
        match self.job.lock().ok().as_deref() {
            Some(Some(j)) => match &j.result {
                None => json!({"job": j.name, "state": "running", "progress": (j.progress * 100.0).round(), "stage": j.stage}),
                Some(Ok(r)) => json!({"job": j.name, "state": "done", "result": r}),
                Some(Err(e)) => json!({"job": j.name, "state": "failed", "error": e}),
            },
            _ => json!({"state": "idle"}),
        }
    }

    /// Długie zadanie w tle (klient MCP przerwałby zbyt długie wywołanie).
    fn start(&mut self, name: &str, f: impl FnOnce(Arc<dyn Fn(f32, &str) + Send + Sync>) -> Result<String> + Send + 'static) -> Result<Vec<Value>> {
        let mut j = self.job.lock().map_err(|_| anyhow!("zadanie"))?;
        if j.as_ref().is_some_and(|j| j.result.is_none()) {
            bail!("trwa już inne zadanie; sprawdź job_status");
        }
        *j = Some(JobState { name: name.into(), ..Default::default() });
        drop(j);
        let job = self.job.clone();
        std::thread::spawn(move || {
            let jr = job.clone();
            let rep: Arc<dyn Fn(f32, &str) + Send + Sync> = Arc::new(move |p, s: &str| {
                if let Ok(mut j) = jr.lock() {
                    if let Some(j) = j.as_mut() {
                        j.progress = p;
                        j.stage = s.into();
                    }
                }
            });
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(rep))).unwrap_or_else(|_| Err(anyhow!("zadanie przerwane przez błąd programu")));
            if let Ok(mut j) = job.lock() {
                if let Some(j) = j.as_mut() {
                    j.result = Some(r.map_err(|e| format!("{e:#}")));
                }
            }
        });
        Ok(vec![text(format!("Zadanie {name} działa w tle. Sprawdzaj postęp przez job_status."))])
    }
}

pub const PROMPT: &str = "Otwarty jest film w TranscribVision. Użyj serwera MCP „transcribvision”: przeczytaj get_instructions i get_project, a potem przerób po kolei fragmenty ze statusem todo i needs_fix według ich opisów i wybranego stylu. Każdy gotowy klip podłącz przez attach_clip i obejrzyj wynik przez get_frames z source \"result\".";

/// Polecenie do wklejenia w rozmowie z AI dla jednego fragmentu.
pub fn shot_prompt(video: &Path, s: &Shot, st: &styles::AiStyle) -> String {
    let style = styles::preset(&st.id).name;
    format!(
        "Przerób fragment {} filmu „{}” ({:.2}–{:.2} s) w TranscribVision.\nOpis sceny: {}\nStyl: {style}, kolory {}.\n\nUżyj serwera MCP „transcribvision”: get_instructions, get_task {{\"id\": {}}}, prepare_fragment, a gotowy klip podłącz przez attach_clip. Resztę filmu zostaw bez zmian.",
        s.id,
        video.display(),
        s.src0,
        s.src1,
        if s.desc.trim().is_empty() { "(brak — zaproponuj coś pasującego do słów)" } else { s.desc.trim() },
        st.hex().join(" "),
        s.id
    )
}

fn r2(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn find(p: &mut Project, id: u64) -> Result<&mut Shot> {
    p.shots.iter_mut().find(|s| s.id == id).with_context(|| format!("nie ma fragmentu {id}"))
}

fn style_id(s: &str) -> Result<&'static str> {
    styles::PRESETS.iter().find(|p| p.id == s).map(|p| p.id).with_context(|| format!("style: {}", styles::PRESETS.iter().map(|p| p.id).collect::<Vec<_>>().join(", ")))
}

fn mode(v: &Value) -> Result<ShotMode> {
    serde_json::from_value(v.clone()).context("mode: replace albo overlay")
}

fn parse_hex(s: &str) -> Result<[u8; 4]> {
    let h = s.trim_start_matches('#');
    let v = u32::from_str_radix(h, 16).ok().filter(|_| h.len() == 6).with_context(|| format!("zły kolor „{s}”, oczekiwano #rrggbb"))?;
    Ok([(v >> 16) as u8, (v >> 8) as u8, v as u8, 255])
}

fn style_json(s: &styles::AiStyle) -> Value {
    let [bg, main, light, extra] = s.hex();
    json!({"id": s.id, "name": styles::preset(&s.id).name, "background": bg, "main": main, "light": light, "accent": extra, "rules": s.rules()})
}

fn shot_json(s: &Shot) -> Value {
    json!({"id": s.id, "from": r2(s.src0), "to": r2(s.src1), "description": s.desc, "status": s.status, "note": s.note, "clip": s.clip, "mode": s.mode, "enabled": s.on, "hide_captions": s.hide_captions, "style": s.style})
}

/// Słowa wewnątrz fragmentu, czas od jego początku.
fn words_in(p: &Project, s: &Shot) -> Vec<Value> {
    p.words
        .iter()
        .filter(|w| !w.cut && (w.start + w.end) / 2.0 >= s.src0 && (w.start + w.end) / 2.0 < s.src1)
        .map(|w| json!({"t": w.text, "a": r2((w.start - s.src0).max(0.0)), "b": r2((w.end - s.src0).min(s.src1 - s.src0))}))
        .collect()
}

pub fn work_dir(video: &Path, id: u64) -> PathBuf {
    let stem = video.file_stem().unwrap_or_default().to_string_lossy();
    video.with_file_name(format!("{stem}.montaz")).join(format!("fragment-{id}"))
}

fn task(p: &Project, s: &Shot, info: &MediaInfo) -> Value {
    let (n, d) = fps_ratio(info.fps);
    json!({
        "fragment": shot_json(s),
        "style": style_json(&p.ai_style.for_shot(s.style.as_deref())),
        "words": words_in(p, s),
        "words_note": "czas w sekundach od początku fragmentu",
        "graphics": s.refs,
        "clip_spec": {"width": info.width & !1, "height": info.height & !1, "fps": format!("{n}/{d}"), "duration": r2(s.src1 - s.src0), "codec": "H.264, bt709, bez dźwięku", "background": if s.mode == ShotMode::Overlay { "#00FF00 (nakładka)" } else { "dowolne" }},
        "work_dir": work_dir(&info.path, s.id),
    })
}

/// Katalog roboczy fragmentu. Pliki sceny, które już są, zostają (AI mogła je zmienić).
pub fn prepare(p: &Project, s: &Shot, info: &MediaInfo) -> Result<PathBuf> {
    if !info.has_video {
        bail!("plik nie ma obrazu");
    }
    let dir = work_dir(&info.path, s.id);
    std::fs::create_dir_all(dir.join("grafiki"))?;
    for (n, c) in TEMPLATE {
        if !dir.join(n).exists() {
            std::fs::write(dir.join(n), c)?;
        }
    }
    let mut graf = Vec::new();
    for r in &s.refs {
        let name = r.file_name().context("grafika bez nazwy")?;
        std::fs::copy(r, dir.join("grafiki").join(name)).with_context(|| r.display().to_string())?;
        graf.push(format!("grafiki/{}", name.to_string_lossy()));
    }
    let st = p.ai_style.for_shot(s.style.as_deref());
    let (n, d) = fps_ratio(info.fps);
    let mut dane = json!({
        "szer": info.width & !1, "wys": info.height & !1, "fps": [n, d], "czas": r2(s.src1 - s.src0), "tryb": s.mode,
        "opis": s.desc, "styl": {"id": st.id, "kolory": st.hex(), "zasady": st.rules()}, "slowa": words_in(p, s), "grafiki": graf,
    });
    // Poprawki z edytora zostają, dopóki fragment ma tę samą długość.
    if let Some(old) = crate::edytor::read_data(&dir).ok().filter(|o| o["edytowane"] == true && o["czas"] == dane["czas"]) {
        for k in ["slowa", "teksty", "stala_liczba", "stale_kolory", "edytowane"] {
            if let Some(v) = old.get(k) {
                dane[k] = v.clone();
            }
        }
        if old["styl"]["id"] == dane["styl"]["id"] {
            dane["styl"]["kolory"] = old["styl"]["kolory"].clone();
        }
    }
    std::fs::write(dir.join("dane.json"), serde_json::to_vec_pretty(&dane)?)?;
    // Sam wycinek oryginału, bez napisów i bez wcześniejszych klipów AI.
    let mut only = Project::new(info.path.clone());
    only.cuts.enabled = false;
    only.clips = vec![Clip { id: 1, src0: s.src0, src1: s.src1 }];
    let audio = media::load_audio(&info.path).ok();
    let opts = ExportOptions { burn_captions: false, cut_pauses: false, crf: 18.0 };
    export_mp4(&only, info, audio.as_ref(), &dir.join("oryginal.mp4"), &opts, &|_, _| {}, &AtomicBool::new(false))?;
    Ok(dir)
}

/// Arkusz klatek (PNG). `result` = z klipami AI i napisami.
fn sheet(p: &Project, info: &MediaInfo, times: &[f64], result: bool) -> Result<Vec<u8>> {
    if !info.has_video {
        bail!("plik nie ma obrazu");
    }
    let cols = times.len().min(if info.width >= info.height { 3 } else { 4 });
    let tw = if info.width >= info.height { 512 } else { 300 }.min(info.width);
    let th = tw * info.height / info.width;
    let rows = times.len().div_ceil(cols);
    let (w, h) = (cols * tw + (cols - 1) * 4, rows * th + (rows - 1) * 4);
    let mut img = vec![0u8; w * h * 3];
    let mut r = VideoReader::open(&info.path)?;
    let mut comp = shots::Compositor::new(if result { shots::active(p) } else { Vec::new() });
    let mut last = None;
    let tl = p.timeline_with(info.duration, false);
    let pages = p.pages(&tl);
    let cap = if result && !p.words.is_empty() { render::CaptionRenderer::new(p.style.font.as_deref()).ok() } else { None };
    for (k, &t) in times.iter().enumerate() {
        let mut f = r.frame_at(t, &mut last, info.fps)?.with_context(|| format!("brak klatki w {t:.2} s"))?;
        if result {
            f = comp.apply(f, t);
            let out = tl.src_to_out_nearest(t);
            if let (Some(c), Some(pg)) = (&cap, project::page_at(&pages, out).filter(|_| !shots::hides_captions(p, t))) {
                if let Some(ov) = c.render(p, pg, out, f.w, f.h) {
                    render::composite_yuv(&mut f, &ov);
                }
            }
        }
        blit(&f, &mut img, w, (k % cols) * (tw + 4), (k / cols) * (th + 4), tw, th);
    }
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, w as u32, h as u32);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    e.write_header()?.write_image_data(&img)?;
    Ok(out)
}

/// Pomniejsz klatkę (średnia z pola) i zamień YUV bt709 na RGB.
fn blit(f: &Frame, img: &mut [u8], stride: usize, x0: usize, y0: usize, tw: usize, th: usize) {
    let avg = |p: &[u8], w: usize, h: usize, x: usize, y: usize| -> f32 {
        let (a, b) = (x * w / tw, ((x + 1) * w / tw).max(x * w / tw + 1).min(w));
        let (c, d) = (y * h / th, ((y + 1) * h / th).max(y * h / th + 1).min(h));
        let s: u32 = (c..d).map(|r| p[r * w + a..r * w + b].iter().map(|&v| v as u32).sum::<u32>()).sum();
        s as f32 / ((b - a) * (d - c)) as f32
    };
    for y in 0..th {
        for x in 0..tw {
            let yy = (avg(&f.y, f.w, f.h, x, y) - 16.0) * 1.164383;
            let u = avg(&f.u, f.cw(), f.ch(), x, y) - 128.0;
            let v = avg(&f.v, f.cw(), f.ch(), x, y) - 128.0;
            let i = ((y0 + y) * stride + x0 + x) * 3;
            for (k, c) in [yy + 1.792741 * v, yy - 0.213249 * u - 0.532909 * v, yy + 2.112402 * u].into_iter().enumerate() {
                img[i + k] = c.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

fn tools() -> Value {
    let vid = json!({"type": "string", "description": "Pełna ścieżka filmu. Domyślnie film otwarty w oknie programu."});
    let num = |d: &str| json!({"type": "number", "description": d});
    let int = |d: &str| json!({"type": "integer", "description": d});
    let st = |d: &str| json!({"type": "string", "description": d});
    let en = |v: &[&str], d: &str| json!({"type": "string", "enum": v, "description": d});
    let boo = |d: &str| json!({"type": "boolean", "description": d});
    let ids: Vec<&str> = styles::PRESETS.iter().map(|p| p.id).collect();
    let modes = ["replace", "overlay"];
    let tool = |name: &str, desc: &str, props: Value, req: &[&str], read_only: bool| {
        let mut props = props;
        if !matches!(name, "get_instructions" | "job_status" | "download_video" | "open_in_app") {
            props["video"] = vid.clone();
        }
        json!({"name": name, "description": desc, "inputSchema": {"type": "object", "properties": props, "required": req}, "annotations": {"readOnlyHint": read_only, "openWorldHint": name == "download_video"}})
    };
    json!([
        tool("get_instructions", "Instrukcja montażu AI: przebieg pracy, wymagania klipu, zasady stylu, pułapki. Przeczytaj przed pierwszym fragmentem.", json!({}), &[], true),
        tool("get_project", "Otwarty film, styl montażu, fragmenty do przerobienia z opisami i stanem, układ klipów.", json!({}), &[], true),
        tool("get_transcript", "Słowa z numerami i czasami (s, w pliku źródłowym).", json!({"from": num("od (s)"), "to": num("do (s)")}), &[], true),
        tool("get_task", "Pełne zadanie dla fragmentu: opis sceny, zasady stylu, kolory, słowa z czasami, grafiki, wymiary klipu.", json!({"id": int("numer fragmentu")}), &["id"], true),
        tool("get_frames", "Obejrzyj klatki jako jeden obraz. source: original albo result (z klipami AI i napisami).", json!({"id": int("numer fragmentu"), "from": num("od (s)"), "to": num("do (s)"), "count": int("ile klatek, 1–12"), "times": {"type": "array", "items": {"type": "number"}, "description": "konkretne chwile (s); przy podanym id liczone od początku fragmentu"}, "source": en(&["original", "result"], "co pokazać")}), &[], true),
        tool("prepare_fragment", "Utwórz obok filmu katalog fragmentu: wycinek oryginału, dane i działający szablon sceny do zmiany.", json!({"id": int("numer fragmentu")}), &["id"], false),
        tool("edit_clip_text", "Pokaż i popraw napisy w gotowej scenie fragmentu (słowa z czasami i inne teksty). Bez words i texts tylko je pokazuje.", json!({"id": int("numer fragmentu"), "words": {"type": "array", "description": "zmiany słów; czasy od początku fragmentu", "items": {"type": "object", "properties": {"index": {"type": "integer"}, "text": {"type": "string"}, "from": {"type": "number"}, "to": {"type": "number"}}, "required": ["index"]}}, "texts": {"type": "array", "description": "zmiany innych napisów", "items": {"type": "object", "properties": {"index": {"type": "integer"}, "text": {"type": "string"}}, "required": ["index"]}}}), &["id"], false),
        tool("open_editor", "Uruchom edytor sceny w przeglądarce i zwróć jego adres: użytkownik sam poprawi napisy i zapisze klip do filmu.", json!({"id": int("numer fragmentu")}), &["id"], false),
        tool("attach_clip", "Podłącz gotowy klip do fragmentu. Obraz zmieni się tylko w tym zakresie; dźwięk zostaje.", json!({"id": int("numer fragmentu"), "path": st("pełna ścieżka MP4/MOV"), "mode": en(&modes, "replace: podmień obraz, overlay: nałóż z zielonego tła"), "hide_captions": boo("true, gdy klip sam pokazuje słowa: napisy programu znikną w tym fragmencie"), "note": st("krótko: co zrobiono")}), &["id", "path"], false),
        tool("add_fragment", "Dodaj fragment do przerobienia.", json!({"from": num("od (s)"), "to": num("do (s)"), "description": st("opis sceny"), "style": en(&ids, "styl tylko dla fragmentu")}), &["from", "to", "description"], false),
        tool("update_fragment", "Zmień opis, zakres, stan, notatkę, styl lub włączenie fragmentu.", json!({"id": int("numer fragmentu"), "from": num("od (s)"), "to": num("do (s)"), "description": st("opis sceny"), "status": en(&["todo", "in_progress", "ready", "needs_fix"], "stan"), "note": st("wiadomość dla użytkownika"), "enabled": boo("czy pokazywać klip"), "hide_captions": boo("ukryj napisy programu w tym fragmencie"), "mode": en(&modes, "sposób użycia klipu"), "style": en(&ids, "styl fragmentu")}), &["id"], false),
        tool("remove_fragment", "Usuń fragment z listy (pliki zostają na dysku).", json!({"id": int("numer fragmentu")}), &["id"], false),
        tool("set_style", "Zmień styl montażu AI, jego kolory albo własne zasady.", json!({"style": en(&ids, "styl"), "colors": {"type": "array", "items": {"type": "string"}, "description": "4 kolory #rrggbb: tło, główny, jasny, dodatek"}, "custom": st("dodatkowe zasady")}), &[], false),
        tool("cut_range", "Wytnij z filmu zakres (czas źródła).", json!({"from": num("od (s)"), "to": num("do (s)")}), &["from", "to"], false),
        tool("set_clips", "Ustaw układ filmu: fragmenty źródła w kolejności wyniku. Zastępuje obecny układ.", json!({"clips": {"type": "array", "items": {"type": "object", "properties": {"from": {"type": "number"}, "to": {"type": "number"}}, "required": ["from", "to"]}}}), &["clips"], false),
        tool("cut_words", "Wytnij lub przywróć słowa o podanych numerach.", json!({"indices": {"type": "array", "items": {"type": "integer"}}, "cut": boo("false = przywróć")}), &["indices"], false),
        tool("set_captions", "Zmień wygląd napisów i wycinanie pauz.", json!({"anim": en(&["pop", "karaoke", "box", "bounce", "color"], "animacja"), "size": num("0.03–0.16 krótszego boku"), "pos_y": num("0.08 góra – 0.95 dół"), "max_words": int("słów na planszy"), "uppercase": boo("wielkie litery"), "text_color": st("#rrggbb"), "highlight": st("#rrggbb"), "cut_pauses": boo("wycinaj pauzy")}), &[], false),
        tool("download_video", "Pobierz film z YouTube lub innej strony (tylko taki, do którego użytkownik ma prawa) i otwórz go w programie. Działa w tle.", json!({"url": st("adres filmu"), "max_height": int("najwyższa rozdzielczość, domyślnie 1080")}), &["url"], false),
        tool("transcribe", "Rozpoznaj słowa (Whisper lub tinyasr, na komputerze użytkownika). Zastępuje obecną transkrypcję. Działa w tle.", json!({"language": st("np. pl, en, auto"), "speakers": int("liczba mówców"), "model": st("id modelu, np. large-v3-turbo-q5_0 albo tinyasr (najszybszy); domyślnie pierwszy pobrany")}), &[], false),
        tool("export_video", "Zapisz gotowy film MP4 z klipami AI i napisami. Działa w tle.", json!({"path": st("ścieżka .mp4; domyślnie obok filmu"), "captions": boo("wypal napisy"), "overwrite": boo("nadpisz istniejący plik")}), &[], false),
        tool("job_status", "Postęp zadania w tle.", json!({}), &[], true),
        tool("open_in_app", "Otwórz film w oknie programu.", json!({"video": st("pełna ścieżka")}), &["video"], false),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_basics() {
        let mut s = Server::default();
        let r = s.handle(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}})).unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
        assert!(s.handle(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).is_none());
        let r = s.handle(&json!({"jsonrpc": "2.0", "id": 2, "method": "nie/ma"})).unwrap();
        assert_eq!(r["error"]["code"], -32601);
        let r = s.handle(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"})).unwrap();
        // Każde narzędzie z listy jest obsługiwane i ma poprawny schemat.
        for t in r["result"]["tools"].as_array().unwrap() {
            assert_eq!(t["inputSchema"]["type"], "object");
            for q in t["inputSchema"]["required"].as_array().unwrap() {
                assert!(t["inputSchema"]["properties"][q.as_str().unwrap()].is_object(), "{t}");
            }
            assert!(include_str!("mcp.rs").matches(&format!("\"{}\" =>", t["name"].as_str().unwrap())).count() == 1, "{}", t["name"]);
        }
    }

    #[test]
    fn colors() {
        assert_eq!(parse_hex("#f4512c").unwrap(), [244, 81, 44, 255]);
        assert!(parse_hex("#fff").is_err() && parse_hex("żółty").is_err());
    }
}
