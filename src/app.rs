//! Okno aplikacji (egui + wgpu), nowoczesny ciemny wygląd z kartami i gradientami.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, RichText, Sense, Stroke, TextureHandle, Vec2};

use crate::export::{ExportOptions, export_mp4};
use crate::media::{self, Audio, MediaInfo};
use crate::player::Player;
use crate::preview::{self, PreviewCallback, PreviewData, SharedPreview};
use crate::project::{self, Anim, Page, Project, Timeline, Word};
use crate::render::{CaptionRenderer, SYSTEM_FONTS};
use crate::ui::{self, ACCENT, ACCENT2, BG, BORDER, CARD, CARD_HI, DANGER, MUTED, PANEL, TEXT};
use crate::{speakers, tiny, transcribe};

const FILLERS: &[&str] = &["yyy", "yy", "eee", "ee", "eh", "ehm", "em", "emm", "mmm", "hmm", "hm", "mhm", "um", "uh", "uhm", "erm", "ah", "aaa"];
const VIDEO_EXT: &[&str] = &["mp4", "mov", "m4v", "m4a", "wav", "mp3"];

pub fn run(file: Option<PathBuf>) -> Result<()> {
    let opts = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: viewport(),
        ..Default::default()
    };
    eframe::run_native("TranscribVision", opts, Box::new(move |cc| Ok(Box::new(App::new(cc, file))))).map_err(|e| anyhow::anyhow!("{e}"))
}

fn viewport() -> egui::ViewportBuilder {
    let v = egui::ViewportBuilder::default().with_inner_size([1480.0, 920.0]).with_min_inner_size([1100.0, 680.0]).with_title("TranscribVision");
    // Przezroczysty pasek tytułu: treść sięga pod przyciski okna (tylko macOS).
    #[cfg(target_os = "macos")]
    let v = v.with_fullsize_content_view(true).with_titlebar_shown(false).with_title_shown(false);
    v
}

/// Miejsce na przyciski okna macOS w pasku aplikacji.
const TRAFFIC_LIGHTS: f32 = if cfg!(target_os = "macos") { 78.0 } else { 6.0 };

pub(crate) enum JobMsg {
    /// (postęp 0..1, etap, szczegół — pusty = bez zmiany)
    Progress(f32, String, String),
    /// (słowa, liczba mówców, opis: urządzenie i czas)
    Words(Vec<Word>, usize, String),
    Downloaded(String),
    Exported(PathBuf),
    /// Pobrany film do otwarcia.
    VideoReady(PathBuf),
    YtdlpReady,
    /// Scena fragmentu gotowa do edycji.
    SceneReady(u64, PathBuf),
    /// Poprawione napisy sceny są już w filmie.
    SceneSaved,
    Failed(String),
}

pub(crate) struct Job {
    title: String,
    progress: f32,
    stage: String,
    /// Szczegół bieżącego etapu (np. urządzenie, ostatnie rozpoznane słowa).
    detail: String,
    cancel: Arc<AtomicBool>,
    started: std::time::Instant,
    stage_started: std::time::Instant,
    /// Zaplanowane etapy (lista „krok po kroku”); puste dla zadań jednoetapowych.
    steps: Vec<&'static str>,
    /// Ukończone etapy z czasem trwania (s).
    done: Vec<(String, f64)>,
    /// Do płynnego paska: kiedy przyszedł ostatni wzrost, tempo i największy skok w etapie.
    last_rise: std::time::Instant,
    stage_p0: f32,
    rate: f32,
    max_jump: f32,
}

impl Job {
    pub(crate) fn new(title: impl Into<String>, stage: impl Into<String>, steps: Vec<&'static str>, cancel: Arc<AtomicBool>) -> Self {
        let now = std::time::Instant::now();
        Job { title: title.into(), progress: 0.0, stage: stage.into(), detail: String::new(), cancel, started: now, stage_started: now, steps, done: Vec::new(), last_rise: now, stage_p0: 0.0, rate: 0.0, max_jump: 0.0 }
    }

    fn update(&mut self, p: f32, stage: String, detail: String) {
        if stage != self.stage {
            if !self.stage.is_empty() && !self.done.iter().any(|(s, _)| *s == self.stage) {
                self.done.push((std::mem::take(&mut self.stage), self.stage_started.elapsed().as_secs_f64()));
            }
            self.stage = stage;
            self.stage_started = std::time::Instant::now();
            self.detail.clear();
            self.stage_p0 = p;
            self.rate = 0.0;
            self.max_jump = 0.0;
        }
        if !detail.is_empty() {
            self.detail = detail;
        }
        let now = std::time::Instant::now();
        if p > self.progress + 1e-4 {
            self.max_jump = self.max_jump.max(p - self.progress);
            let dt = now.duration_since(self.stage_started).as_secs_f32();
            if dt > 0.2 {
                self.rate = (p - self.stage_p0) / dt;
            }
            self.last_rise = now;
        }
        self.progress = p;
    }

    /// Postęp do narysowania: między rzadkimi skokami whispera (co 30 s nagrania)
    /// przesuwa się dalej w zmierzonym tempie, ale nie dalej niż o jeden typowy skok.
    fn shown(&self) -> f32 {
        let dt = self.last_rise.elapsed().as_secs_f32();
        let creep = (self.rate * dt).min(self.max_jump * 0.9);
        (self.progress + creep.max(0.0)).min(0.999)
    }

    /// Szacowany pozostały czas (s), gdy postęp jest już miarodajny.
    fn eta(&self) -> Option<f64> {
        let el = self.started.elapsed().as_secs_f64();
        let p = self.shown() as f64;
        (p > 0.06 && el > 2.0).then(|| el * (1.0 - p) / p)
    }
}

pub(crate) const STAGE_SPEAKERS: &str = "Rozpoznawanie mówców";

pub(crate) fn clock(t: f64) -> String {
    let t = t.max(0.0).round() as u64;
    format!("{}:{:02}", t / 60, t % 60)
}

pub(crate) struct Loaded {
    pub(crate) info: MediaInfo,
    pub(crate) audio: Option<Arc<Audio>>,
    pub(crate) audio16: Arc<Vec<f32>>,
    /// Szczyt głośności w ramkach 10 ms (do rysowania fali).
    pub(crate) peaks: Vec<f32>,
    pub(crate) project: Project,
    pub(crate) player: Player,
    pub(crate) thumbs: crate::thumbs::SharedThumbs,
    pub(crate) thumbs_alive: Arc<AtomicBool>,
}

pub struct App {
    pub(crate) grad: TextureHandle,
    pub(crate) preview: SharedPreview,
    pub(crate) loaded: Option<Loaded>,
    pub(crate) renderer: Option<CaptionRenderer>,
    pub(crate) renderer_font: Option<Option<PathBuf>>,
    pub(crate) tl: Timeline,
    pub(crate) pages: Vec<Page>,
    pub(crate) dirty: bool,
    pub(crate) overlay_key: Option<(usize, i64, u64)>,
    pub(crate) style_ver: u64,
    pub(crate) model: String,
    pub(crate) num_speakers: usize,
    pub(crate) device: transcribe::Device,
    /// Karty graficzne widoczne dla whisper.cpp (liczone raz przy starcie).
    pub(crate) gpus: Vec<String>,
    pub(crate) beam: bool,
    pub(crate) preview_cuts: bool,
    pub(crate) speed: f64,
    pub(crate) burn: bool,
    pub(crate) job: Option<Job>,
    pub(crate) tx: Sender<JobMsg>,
    pub(crate) rx: Receiver<JobMsg>,
    pub(crate) status: String,
    pub(crate) status_error: bool,
    pub(crate) editing: Option<(usize, String)>,
    pub(crate) pending_open: Option<PathBuf>,
    /// Stan osi czasu (montaż).
    pub(crate) tlv: crate::timeline::TimelineView,
    pub(crate) undo: Vec<Project>,
    pub(crate) redo: Vec<Project>,
    /// Zakładka „Montaż AI”.
    pub(crate) ai: crate::montaz::AiView,
}

impl App {
    fn new(cc: &eframe::CreationContext, file: Option<PathBuf>) -> Self {
        if let Some(rs) = cc.wgpu_render_state.as_ref() {
            preview::init(rs);
        }
        let grad = ui::install(&cc.egui_ctx);
        let (tx, rx) = channel();
        let model = transcribe::MODELS.iter().find(|m| transcribe::model_installed(m.id, "auto")).map_or(transcribe::MODELS[0].id, |m| m.id).to_string();
        App {
            grad,
            preview: Arc::new(Mutex::new(PreviewData::default())),
            loaded: None,
            renderer: None,
            renderer_font: None,
            tl: Timeline::identity(0.0),
            pages: Vec::new(),
            dirty: true,
            overlay_key: None,
            style_ver: 0,
            model,
            num_speakers: 1,
            device: transcribe::Device::Auto,
            gpus: if transcribe::GPU_BACKEND.is_empty() { Vec::new() } else { transcribe::gpus() },
            beam: false,
            preview_cuts: true,
            speed: 1.0,
            burn: true,
            job: None,
            tx,
            rx,
            status: String::new(),
            status_error: false,
            editing: None,
            pending_open: file,
            tlv: Default::default(),
            undo: Vec::new(),
            redo: Vec::new(),
            ai: Default::default(),
        }
    }

    fn set_status(&mut self, s: impl Into<String>, error: bool) {
        self.status = s.into();
        self.status_error = error;
    }

    fn open(&mut self, path: &Path, ctx: &egui::Context) {
        let res = (|| -> Result<Loaded> {
            let info = media::probe(path)?;
            let audio = media::load_audio(path).ok().map(Arc::new);
            let audio16 = Arc::new(audio.as_ref().map(|a| a.to_mono_16k()).unwrap_or_default());
            let peaks: Vec<f32> = audio16.chunks(160).map(|c| c.iter().fold(0f32, |m, s| m.max(s.abs()))).collect();
            if let Ok(mut d) = self.preview.lock() {
                *d = PreviewData::default();
            }
            let player = Player::new(&info, audio.clone(), self.preview.clone(), ctx.clone());
            let thumbs_alive = Arc::new(AtomicBool::new(true));
            let thumbs = crate::thumbs::start(&info, ctx.clone(), thumbs_alive.clone());
            let project = Project::load(path).unwrap_or_else(|| Project::new(path.into()));
            Ok(Loaded { info, audio, audio16, peaks, project, player, thumbs, thumbs_alive })
        })();
        match res {
            Ok(l) => {
                self.num_speakers = l.project.speakers.len().max(1);
                let msg = if l.project.words.is_empty() { "Wideo wczytane. Wybierz język i kliknij „Transkrybuj”.".to_string() } else { format!("Wczytano zapisany projekt: {} słów.", l.project.words.len()) };
                self.set_status(msg, false);
                if let Some(old) = self.loaded.take() {
                    old.thumbs_alive.store(false, Ordering::Relaxed);
                }
                self.loaded = Some(l);
                self.tlv = Default::default();
                self.undo.clear();
                self.redo.clear();
                self.dirty = true;
                self.overlay_key = None;
                self.editing = None;
                (self.ai.mark_in, self.ai.mark_out, self.ai.selected) = (None, None, None);
                self.mark_synced();
            }
            Err(e) => self.set_status(format!("Nie udało się otworzyć: {e}"), true),
        }
    }

    fn pick_and_open(&mut self, ctx: &egui::Context) {
        if let Some(f) = rfd::FileDialog::new().add_filter("Wideo / audio", VIDEO_EXT).pick_file() {
            self.open(&f, ctx);
        }
    }

    fn refresh(&mut self) {
        let Some(l) = self.loaded.as_mut() else { return };
        if self.dirty {
            let tl = l.project.timeline_with(l.info.duration, self.preview_cuts);
            self.pages = l.project.pages(&tl);
            l.player.set_timeline(tl.clone());
            l.player.set_shots(crate::shots::active(&l.project));
            self.tl = tl;
            self.dirty = false;
            self.style_ver += 1;
        }
        let font = l.project.style.font.clone();
        if self.renderer_font.as_ref() != Some(&font) {
            match CaptionRenderer::new(font.as_deref()) {
                Ok(r) => self.renderer = Some(r),
                Err(e) => {
                    self.status = format!("{e}");
                    self.status_error = true;
                    l.project.style.font = None;
                }
            }
            self.renderer_font = Some(font);
            self.style_ver += 1;
        }
    }

    fn update_overlay(&mut self) {
        let Some(l) = self.loaded.as_ref() else { return };
        let Some(r) = self.renderer.as_ref() else { return };
        let Some((w, h)) = self.preview.lock().ok().and_then(|d| d.frame.as_ref().map(|f| (f.w, f.h))) else { return };
        let t = l.player.shared.pos();
        let idx = self.pages.partition_point(|p| p.start <= t).checked_sub(1).filter(|&i| t < self.pages[i].end);
        let live = self.live_picture(self.tl.out_to_src(t)).is_some();
        let key = (idx.unwrap_or(usize::MAX), (t * 120.0) as i64, self.style_ver * 2 + live as u64);
        if self.overlay_key == Some(key) {
            return;
        }
        if let Some(prev) = self.overlay_key {
            if prev.0 == key.0 && prev.2 == key.2 && idx.is_none() {
                return;
            }
        }
        self.overlay_key = Some(key);
        let src = self.tl.out_to_src(t);
        // W podglądzie na żywo słowa pokazuje sama scena.
        let hidden = crate::shots::hides_captions(&l.project, src) || self.live_picture(src).is_some();
        let ov = idx.filter(|_| !hidden).and_then(|i| r.render(&l.project, &self.pages[i], t, w, h));
        if let Ok(mut d) = self.preview.lock() {
            d.set_overlay(w, h, ov.as_ref());
        }
    }

    fn start_transcription(&mut self) {
        let Some(l) = self.loaded.as_ref() else { return };
        if l.audio16.is_empty() {
            self.set_status("Plik nie ma dźwięku.", true);
            return;
        }
        let path = transcribe::model_path(&self.model);
        if !transcribe::model_installed(&self.model, &l.project.language) {
            self.set_status("Najpierw pobierz model.", true);
            return;
        }
        let audio = l.audio16.clone();
        let opts = transcribe::Options { language: l.project.language.clone(), translate: l.project.translate && self.model != tiny::ID, beam: self.beam, prompt: l.project.prompt.clone(), device: self.device, fetch: true };
        let n = self.num_speakers;
        let tx = self.tx.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.job = Some(Job::new("Transkrypcja", transcribe::STAGE_MODEL, vec![transcribe::STAGE_MODEL, transcribe::STAGE_SPEECH, transcribe::STAGE_ALIGN, STAGE_SPEAKERS], cancel.clone()));
        std::thread::spawn(move || {
            let ptx = tx.clone();
            let prog: transcribe::Report = Arc::new(move |p, stage, detail| {
                let _ = ptx.send(JobMsg::Progress(p * 0.96, stage.into(), detail.into()));
            });
            let audio_len = audio.len() as f64 / 16_000.0;
            match transcribe::transcribe(&audio, &path, &opts, prog, cancel) {
                Ok(mut t) => {
                    let _ = tx.send(JobMsg::Progress(0.97, STAGE_SPEAKERS.into(), if n > 1 { format!("{n} mówców, barwa i wysokość głosu") } else { "jeden mówca".into() }));
                    speakers::diarize(&mut t.words, &audio, n);
                    let speed = audio_len / t.seconds.max(0.01);
                    let took = if t.seconds < 10.0 { format!("{:.1} s", t.seconds) } else { clock(t.seconds) };
                    let info = format!("w {took} ({speed:.1}× szybciej niż nagranie) · {}", t.device);
                    let _ = tx.send(JobMsg::Words(t.words, n, info));
                }
                Err(e) => {
                    let _ = tx.send(JobMsg::Failed(format!("{e:#}")));
                }
            }
        });
    }

    fn start_download(&mut self) {
        let id = self.model.clone();
        let lang = self.loaded.as_ref().map_or("auto".to_string(), |l| l.project.language.clone());
        let tx = self.tx.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.job = Some(Job::new(format!("Pobieranie {id}"), "huggingface.co", Vec::new(), cancel.clone()));
        std::thread::spawn(move || {
            let ptx = tx.clone();
            let r = transcribe::download_model(&id, &lang, &move |p| {
                let _ = ptx.send(JobMsg::Progress(p, "Pobieranie".into(), String::new()));
            }, &cancel);
            let _ = tx.send(match r {
                Ok(()) => JobMsg::Downloaded(id),
                Err(e) => JobMsg::Failed(format!("{e:#}")),
            });
        });
    }

    fn start_export(&mut self) {
        let Some(l) = self.loaded.as_ref() else { return };
        let default = l.info.path.with_extension("").file_name().map(|n| format!("{}_napisy.mp4", n.to_string_lossy())).unwrap_or_else(|| "wynik.mp4".into());
        let Some(out) = rfd::FileDialog::new().set_file_name(&default).add_filter("MP4", &["mp4"]).save_file() else { return };
        let (proj, info, audio) = (l.project.clone(), l.info.clone(), l.audio.clone());
        let opts = ExportOptions { burn_captions: self.burn, cut_pauses: true, crf: 20.0 };
        let tx = self.tx.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.job = Some(Job::new("Eksport wideo", "", Vec::new(), cancel.clone()));
        std::thread::spawn(move || {
            let ptx = tx.clone();
            let r = export_mp4(&proj, &info, audio.as_deref(), &out, &opts, &move |p, s| {
                let _ = ptx.send(JobMsg::Progress(p, s.into(), String::new()));
            }, &cancel);
            let _ = tx.send(match r {
                Ok(()) => JobMsg::Exported(out),
                Err(e) => JobMsg::Failed(format!("{e:#}")),
            });
        });
    }

    fn export_srt(&mut self) {
        let Some(l) = self.loaded.as_ref() else { return };
        let full = l.project.timeline(l.info.duration);
        let pages = l.project.pages(&full);
        let base = l.info.path.with_extension("");
        let a = base.with_extension("srt");
        let b = PathBuf::from(format!("{}_kolor.srt", base.display()));
        let r = std::fs::write(&a, project::to_srt(&l.project, &pages, false)).and_then(|_| std::fs::write(&b, project::to_srt(&l.project, &pages, true)));
        match r {
            Ok(()) => self.set_status(format!("Zapisano {} i {}", file_name(&a), file_name(&b)), false),
            Err(e) => self.set_status(format!("Błąd zapisu SRT: {e}"), true),
        }
    }

    /// Lista cięć (montaż + wycięte pauzy) dla innych programów montażowych.
    fn cutlist_source(&self) -> Option<(crate::cutlist::Source<'_>, project::Timeline)> {
        let l = self.loaded.as_ref()?;
        let (ch, rate) = l.audio.as_ref().map_or((0, 48_000), |a| (a.channels.len(), a.rate));
        Some((crate::cutlist::Source { info: &l.info, audio_channels: ch, audio_rate: rate }, l.project.timeline(l.info.duration)))
    }

    fn export_cuts(&mut self, formats: &[crate::cutlist::Format]) {
        let Some((src, tl)) = self.cutlist_source() else { return };
        let n = crate::cutlist::cuts(&tl, src.info.fps).len();
        match crate::cutlist::write_all(formats, &src, &tl) {
            Ok(paths) => {
                let names: Vec<String> = paths.iter().map(|p| file_name(p)).collect();
                self.set_status(format!("Zapisano {n} fragmentów: {} (obok filmu). Wczytaj w programie montażowym: Plik → Importuj.", names.join(", ")), false);
            }
            Err(e) => self.set_status(format!("Błąd zapisu listy cięć: {e}"), true),
        }
    }

    fn copy_cuts(&mut self, ctx: &egui::Context, format: crate::cutlist::Format) {
        let Some((src, tl)) = self.cutlist_source() else { return };
        ctx.copy_text(crate::cutlist::render(format, &src, &tl));
        self.set_status("Skopiowano listę cięć do schowka — wklej ją do pliku albo programu montażowego.", false);
    }

    fn save(&mut self) {
        let Some(l) = self.loaded.as_ref() else { return };
        let r = crate::link::locked(|| l.project.save());
        if r.is_ok() {
            self.mark_synced();
        }
        match r {
            Ok(p) => self.set_status(format!("Zapisano projekt {}", file_name(&p)), false),
            Err(e) => self.set_status(format!("Błąd zapisu: {e}"), true),
        }
    }

    fn poll_jobs(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                JobMsg::Progress(p, s, d) => {
                    if let Some(j) = self.job.as_mut() {
                        j.update(p, s, d);
                    }
                }
                JobMsg::Words(words, n, info) => {
                    self.job = None;
                    if let Some(l) = self.loaded.as_mut() {
                        let nw = words.len();
                        l.project.words = words;
                        let old = std::mem::take(&mut l.project.speakers);
                        let mut sp = project::default_speakers(n);
                        for (i, s) in old.into_iter().enumerate().take(n) {
                            sp[i] = s;
                        }
                        l.project.speakers = sp;
                        if !self.ai.link {
                            let _ = l.project.save();
                        }
                        self.dirty = true;
                        self.set_status(format!("Gotowe: {nw} słów {info}. Kliknij słowo, aby przejść; prawy przycisk — opcje."), false);
                    }
                }
                JobMsg::Downloaded(id) => {
                    self.job = None;
                    self.set_status(format!("Model {id} pobrany."), false);
                }
                JobMsg::Exported(p) => {
                    self.job = None;
                    self.set_status(format!("Zapisano {}", p.display()), false);
                }
                JobMsg::VideoReady(p) => {
                    self.job = None;
                    self.pending_open = Some(p);
                }
                JobMsg::SceneReady(id, dir) => {
                    self.job = None;
                    self.show_editor(ctx, id, dir);
                }
                JobMsg::SceneSaved => {
                    self.job = None;
                    self.set_status("Napisy zapisane w filmie. Plik MP4 zrobisz przez „Eksportuj wideo”.", false);
                }
                JobMsg::YtdlpReady => {
                    self.job = None;
                    self.ytdlp_ready();
                    self.set_status("yt-dlp pobrany. Możesz pobierać filmy.", false);
                }
                JobMsg::Failed(e) => {
                    self.job = None;
                    self.set_status(format!("Błąd: {e}"), true);
                }
            }
        }
    }

    pub(crate) fn seek_src(&self, src: f64) {
        if let Some(l) = self.loaded.as_ref() {
            l.player.shared.set_pos(self.tl.src_to_out_nearest(src));
        }
    }

    // ───────────── Pasek górny ─────────────

    fn top_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let bar = ui.max_rect();
        // Przeciąganie okna za pusty obszar paska.
        let drag = ui.interact(bar, ui.scope_id().with("drag"), Sense::click_and_drag());
        if drag.drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        if drag.double_clicked() {
            let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
        }
        ui.horizontal_centered(|ui| {
            ui.add_space(TRAFFIC_LIGHTS);
            let (r, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
            ui::gradient_rect(ui, r, 7.0, &self.grad, 1.0);
            ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, "T", egui::FontId::proportional(13.0), Color32::WHITE);
            ui.label(RichText::new("TranscribVision").size(15.0).strong());
            ui.add_space(10.0);
            if let Some(l) = self.loaded.as_ref() {
                let name = file_name(&l.info.path);
                let info = if l.info.has_video { format!("{name}  ·  {}×{}  ·  {}", l.info.width, l.info.height, fmt_time(l.info.duration)) } else { format!("{name}  ·  {}", fmt_time(l.info.duration)) };
                ui::pill(ui, &info, CARD_HI, MUTED);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(14.0);
                let has = self.loaded.as_ref().is_some_and(|l| !l.project.words.is_empty());
                let busy = self.job.is_some();
                // Eksport nie wymaga transkrypcji: film może mieć tylko cięcia albo klipy AI.
                let video = self.loaded.as_ref().is_some_and(|l| l.info.has_video);
                if ui::primary_button(ui, &self.grad, "Eksportuj wideo", video && !busy, Vec2::new(150.0, 34.0)).clicked() {
                    self.start_export();
                }
                if ui::ghost_button(ui, "SRT", has).on_hover_text("Zapisz napisy SRT (zwykłe i z kolorowym słowem)").clicked() {
                    self.export_srt();
                }
                // Lista cięć dla Premiere / DaVinci / Final Cut: te same fragmenty co w eksporcie wideo.
                let loaded = self.loaded.is_some();
                ui.add_enabled_ui(loaded, |ui| {
                    ui.menu_button(RichText::new("Cięcia ▾").size(14.0), |ui| {
                        ui.set_min_width(290.0);
                        ui.label(RichText::new("Wycięte pauzy i montaż do innego programu").color(MUTED).size(11.5));
                        ui.separator();
                        for f in crate::cutlist::Format::ALL {
                            if ui.button(format!("Zapisz {}", f.label())).clicked() {
                                self.export_cuts(&[f]);
                                ui.close();
                            }
                        }
                        if ui.button("Zapisz wszystkie trzy").clicked() {
                            self.export_cuts(&crate::cutlist::Format::ALL);
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Kopiuj EDL do schowka").clicked() {
                            self.copy_cuts(ui.ctx(), crate::cutlist::Format::Edl);
                            ui.close();
                        }
                    })
                    .response
                    .on_hover_text("Lista cięć (EDL / FCPXML / XML) do Premiere, DaVinci Resolve, Final Cut");
                });
                if ui::ghost_button(ui, "Zapisz", self.loaded.is_some()).on_hover_text("⌘S").clicked() {
                    self.save();
                }
                if ui::ghost_button(ui, "Otwórz…", true).on_hover_text("⌘O").clicked() {
                    self.pick_and_open(ctx);
                }
                ui.add_space(6.0);
                ui::toggle(ui, &mut self.burn).on_hover_text("Wypal napisy w obrazie przy eksporcie");
                ui.label(RichText::new("Wypal napisy").color(MUTED));
            });
        });
    }

    // ───────────── Lewy panel: kroki ─────────────

    fn left_panel(&mut self, ui: &mut egui::Ui) {
        self.tabs(ui);
        if self.ai.tab == crate::montaz::Tab::Ai {
            return self.ai_panel(ui);
        }
        let busy = self.job.is_some();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(4.0);
            // ── 1. Transkrypcja
            let mut go = false;
            let mut download = false;
            ui::card(ui, |ui| {
                ui::card_header(ui, &self.grad, "1", "Transkrypcja", "Whisper lub tinyasr, czasy każdego słowa");
                let project_lang = self.loaded.as_ref().map_or("auto".to_string(), |l| l.project.language.clone());
                ui.label(RichText::new("Model").color(MUTED).size(12.5));
                let cur = transcribe::MODELS.iter().find(|m| m.id == self.model).map_or(self.model.clone(), |m| m.label.to_string());
                egui::ComboBox::from_id_salt("model").width(ui.available_width()).selected_text(cur).show_ui(ui, |ui| {
                    for m in transcribe::MODELS {
                        let ok = transcribe::model_installed(m.id, &project_lang);
                        let txt = RichText::new(format!("{}  {}  ·  {} MB", if ok { "✔" } else { "  " }, m.label, m.mb)).color(if ok { TEXT } else { MUTED });
                        ui.selectable_value(&mut self.model, m.id.to_string(), txt);
                    }
                });
                let is_tiny = self.model == tiny::ID;
                let installed = transcribe::model_installed(&self.model, &project_lang);
                if !installed {
                    let mb = transcribe::download_mb(&self.model, &project_lang);
                    download = ui::ghost_button(ui, &format!("↓  Pobierz model  ·  {mb} MB"), !busy).clicked();
                }
                ui.add_space(2.0);
                ui.label(RichText::new("Liczy na").color(MUTED).size(12.5));
                let dev_name = |d: transcribe::Device, gpus: &[String]| match d {
                    transcribe::Device::Auto if gpus.is_empty() => "Procesor (CPU)".to_string(),
                    transcribe::Device::Auto => format!("Auto · {}", gpus[0]),
                    transcribe::Device::Gpu(i) => format!("GPU · {}", gpus.get(i).map_or("?", String::as_str)),
                    transcribe::Device::Cpu => format!("Procesor (CPU) · {} wątków", transcribe::threads(false)),
                };
                if is_tiny {
                    ui.label(RichText::new("Procesor (CPU). tinyasr nie potrzebuje karty graficznej.").color(MUTED).size(11.5));
                } else {
                    egui::ComboBox::from_id_salt("device").width(ui.available_width()).selected_text(dev_name(self.device, &self.gpus)).show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.device, transcribe::Device::Auto, "Auto (karta graficzna, gdy jest)");
                        for i in 0..self.gpus.len() {
                            ui.selectable_value(&mut self.device, transcribe::Device::Gpu(i), format!("GPU {i} · {} ({})", self.gpus[i], transcribe::GPU_BACKEND));
                        }
                        ui.selectable_value(&mut self.device, transcribe::Device::Cpu, format!("Procesor (CPU) · {} wątków", transcribe::threads(false)));
                    });
                    if self.gpus.is_empty() {
                        let why = if transcribe::GPU_BACKEND.is_empty() { "Ta wersja liczy tylko na procesorze. Pobierz wersję „gpu”, aby użyć karty graficznej." } else { "Nie znaleziono karty graficznej — liczy procesor." };
                        ui.label(RichText::new(why).color(MUTED).size(11.5));
                    }
                }
                let Some(l) = self.loaded.as_mut() else {
                    ui.label(RichText::new("Najpierw otwórz wideo.").color(MUTED));
                    return;
                };
                ui.add_space(2.0);
                ui.label(RichText::new("Język").color(MUTED).size(12.5));
                let langs: Vec<(&str, &str)> = if is_tiny { tiny::languages().collect() } else { transcribe::LANGUAGES.to_vec() };
                // Po powrocie z tinyasr do Whispera język spoza jego listy zamień na wykrywanie.
                if !is_tiny && tiny::languages().any(|x| x.0 == l.project.language) && !langs.iter().any(|x| x.0 == l.project.language) {
                    l.project.language = "auto".into();
                }
                let lang = langs.iter().find(|x| x.0 == l.project.language).map_or(l.project.language.clone(), |x| x.1.to_string());
                egui::ComboBox::from_id_salt("lang").width(ui.available_width()).selected_text(lang).show_ui(ui, |ui| {
                    for (c, n) in langs {
                        ui.selectable_value(&mut l.project.language, c.to_string(), n);
                    }
                });
                if is_tiny && l.project.language == "auto" {
                    ui.label(RichText::new("Model wykrytego języka (30–40 MB) pobierze się sam przy pierwszym użyciu.").color(MUTED).size(11.5));
                }
                ui.add_space(2.0);
                ui.label(RichText::new("Słownik (nazwy, trudne słowa)").color(MUTED).size(12.5));
                ui.add(egui::TextEdit::singleline(&mut l.project.prompt).hint_text("np. TranscribVision, Kowalski, FFmpeg").desired_width(ui.available_width()).margin(egui::Margin::symmetric(8, 6)));
                if is_tiny {
                    ui.label(RichText::new("Tłumaczenie na angielski działa tylko z modelami Whisper.").color(MUTED).size(11.5));
                } else {
                    ui::toggle_row(ui, "Tłumacz na angielski", &mut l.project.translate);
                }
                ui::toggle_row(ui, "Dokładniej (wolniej)", &mut self.beam);
                ui.horizontal(|ui| {
                    ui.label("Liczba mówców");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui::icon_button(ui, "+", 26.0).clicked() {
                            self.num_speakers = (self.num_speakers + 1).min(6);
                        }
                        ui.label(RichText::new(self.num_speakers.to_string()).size(15.0).strong());
                        if ui::icon_button(ui, "−", 26.0).clicked() {
                            self.num_speakers = self.num_speakers.saturating_sub(1).max(1);
                        }
                    });
                });
                ui.add_space(6.0);
                let w = ui.available_width();
                go = ui::primary_button(ui, &self.grad, if l.project.words.is_empty() { "Transkrybuj" } else { "Transkrybuj ponownie" }, !busy && installed, Vec2::new(w, 40.0)).clicked();
                if let Some(j) = self.job.as_ref().filter(|j| !j.steps.is_empty()) {
                    ui.add_space(4.0);
                    job_steps(ui, j, &self.grad);
                }
                if self.num_speakers > 1 && !l.project.words.is_empty() && ui::ghost_button(ui, "Wykryj mówców ponownie", !busy).clicked() {
                    speakers::diarize(&mut l.project.words, &l.audio16, self.num_speakers);
                    while l.project.speakers.len() < self.num_speakers {
                        let i = l.project.speakers.len();
                        l.project.speakers.push(project::default_speakers(i + 1).pop().expect("mówca"));
                    }
                    self.dirty = true;
                }
            });
            if download {
                self.start_download();
            }
            if go {
                self.start_transcription();
            }
            let Some(l) = self.loaded.as_mut() else { return };

            ui.add_space(10.0);
            // ── 2. Pauzy
            ui::card(ui, |ui| {
                ui::card_header(ui, &self.grad, "2", "Pauzy", "Wycinanie ciszy i wtrąceń");
                let before = l.project.clone();
                let mut ch = ui::toggle_row(ui, "Wycinaj pauzy", &mut l.project.cuts.enabled);
                ch |= ui::slider_row(ui, "Dłuższe niż", &mut l.project.cuts.min_pause, 0.15..=2.0, |v| format!("{v:.2} s"));
                ch |= ui::slider_row(ui, "Zostaw ciszy", &mut l.project.cuts.padding, 0.0..=0.5, |v| format!("{v:.2} s"));
                if ui::ghost_button(ui, "Wytnij „yyy”, „eee”…", !l.project.words.is_empty()).clicked() {
                    let mut n = 0;
                    for w in &mut l.project.words {
                        let norm: String = w.text.to_lowercase().chars().filter(|c| c.is_alphabetic()).collect();
                        if FILLERS.contains(&norm.as_str()) && !w.cut {
                            w.cut = true;
                            n += 1;
                        }
                    }
                    self.status = format!("Wycięto {n} wtrąceń.");
                    self.status_error = false;
                    ch = true;
                }
                if ch {
                    self.dirty = true;
                    push_undo(&mut self.undo, &mut self.redo, before);
                }
                // Statystyka: przed → po.
                let full = l.project.timeline(l.info.duration);
                ui.add_space(4.0);
                egui::Frame::new().fill(CARD_HI).corner_radius(10).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        stat(ui, "Przed", &fmt_time(l.info.duration), TEXT);
                        ui.label(RichText::new("→").color(MUTED).size(16.0));
                        stat(ui, "Po", &fmt_time(full.total), Color32::WHITE);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui::pill(ui, &format!("−{:.1} s", full.removed(l.info.duration)), ACCENT2.gamma_multiply(0.25), Color32::from_rgb(255, 170, 210));
                        });
                    });
                });
            });

            ui.add_space(10.0);
            // ── 3. Napisy
            ui::card(ui, |ui| {
                ui::card_header(ui, &self.grad, "3", "Napisy", "Animacja, czcionka i kolory");
                let st = &mut l.project.style;
                let mut sc = false;
                ui.label(RichText::new("Animacja").color(MUTED).size(12.5));
                let tw = (ui.available_width() - 8.0) / 2.0;
                let subs = |a: Anim| match a {
                    Anim::Pop => "słowo wyskakuje",
                    Anim::Karaoke => "wypełnia się kolorem",
                    Anim::Box => "kolorowe tło słowa",
                    Anim::Bounce => "słowo po słowie",
                    Anim::Color => "tylko kolor",
                };
                let names = |a: Anim| match a {
                    Anim::Pop => "Pop",
                    Anim::Karaoke => "Karaoke",
                    Anim::Box => "Ramka",
                    Anim::Bounce => "Odbicie",
                    Anim::Color => "Kolor",
                };
                for row in Anim::ALL.chunks(2) {
                    ui.horizontal(|ui| {
                        for &a in row {
                            if ui::tile(ui, &self.grad, names(a), subs(a), st.anim == a, Vec2::new(tw, 46.0)).clicked() {
                                st.anim = a;
                                sc = true;
                            }
                        }
                    });
                }
                ui.add_space(4.0);
                ui.label(RichText::new("Czcionka").color(MUTED).size(12.5));
                let cur = match &st.font {
                    None => "Arial Black".to_string(),
                    Some(p) => SYSTEM_FONTS.iter().find(|(_, fp)| Path::new(fp) == p).map_or_else(|| file_name(p), |(n, _)| n.to_string()),
                };
                egui::ComboBox::from_id_salt("font").width(ui.available_width()).selected_text(cur).show_ui(ui, |ui| {
                    for (n, p) in SYSTEM_FONTS {
                        if Path::new(p).exists() && ui.selectable_label(st.font.as_deref() == Some(Path::new(p)), *n).clicked() {
                            st.font = Some(PathBuf::from(p));
                        }
                    }
                    if ui.button("Z pliku…").clicked() {
                        if let Some(f) = rfd::FileDialog::new().add_filter("Czcionka", &["ttf", "otf"]).pick_file() {
                            st.font = Some(f);
                        }
                    }
                });
                sc |= ui::slider_row(ui, "Rozmiar", &mut st.size, 0.03..=0.16, |v| format!("{:.0}%", v * 100.0));
                sc |= ui::slider_row(ui, "Pozycja", &mut st.pos_y, 0.08..=0.95, |v| format!("{:.0}%", v * 100.0));
                sc |= ui::slider_row(ui, "Obrys", &mut st.outline, 0.0..=0.3, |v| format!("{:.0}%", v * 100.0));
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Słów na planszy").color(MUTED).size(12.5));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        sc |= ui.add(egui::DragValue::new(&mut st.max_words).range(1..=12)).changed();
                    });
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Znaków na planszy").color(MUTED).size(12.5));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        sc |= ui.add(egui::DragValue::new(&mut st.max_chars).range(4..=80)).changed();
                    });
                });
                sc |= ui::toggle_row(ui, "WIELKIE LITERY", &mut st.uppercase);
                sc |= ui::toggle_row(ui, "Cień", &mut st.shadow);
                sc |= ui::toggle_row(ui, "Kolor według mówcy", &mut st.color_by_speaker);
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    sc |= swatch(ui, "Tekst", &mut st.text_color);
                    sc |= swatch(ui, "Obrys", &mut st.outline_color);
                    if !st.color_by_speaker {
                        sc |= swatch(ui, "Podświetlenie", &mut st.highlight);
                    }
                });
                if st.color_by_speaker {
                    ui.add_space(4.0);
                    ui.label(RichText::new("Mówcy").color(MUTED).size(12.5));
                    for sp in &mut l.project.speakers {
                        ui.horizontal(|ui| {
                            sc |= ui.color_edit_button_srgba_unmultiplied(&mut sp.color).changed();
                            sc |= ui.add(egui::TextEdit::singleline(&mut sp.name).desired_width(ui.available_width()).margin(egui::Margin::symmetric(8, 5))).changed();
                        });
                    }
                }
                if sc {
                    self.dirty = true;
                }
            });
            ui.add_space(12.0);
        });
    }

    // ───────────── Prawy panel: transkrypcja ─────────────

    fn transcript_panel(&mut self, ui: &mut egui::Ui) {
        if self.scene_panel(ui) {
            return;
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Transkrypcja").size(17.0).strong());
            if let Some(l) = self.loaded.as_ref() {
                if !l.project.words.is_empty() {
                    ui::pill(ui, &format!("{} słów", l.project.words.len()), CARD_HI, MUTED);
                }
            }
        });
        ui.label(RichText::new("Klik — przejdź  ·  2× klik — edytuj  ·  prawy — wytnij, mówca").size(11.5).color(MUTED));
        ui.add_space(6.0);
        let Some(l) = self.loaded.as_mut() else { return };
        if l.project.words.is_empty() {
            empty_hint(ui, "Tu pojawi się tekst", "Po transkrypcji każde słowo można kliknąć, wyciąć albo przypisać innemu mówcy.");
            return;
        }
        let t_src = self.tl.out_to_src(l.player.shared.pos());
        let mut seek: Option<f64> = None;
        let mut changed = false;
        let mut action: Option<(usize, WordAction)> = None;
        let nsp = l.project.speakers.len();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let mut i = 0;
            let words = &l.project.words;
            while i < words.len() {
                // Wypowiedź jednego mówcy jako osobna karta.
                let spk = words[i].speaker;
                let mut j = i + 1;
                while j < words.len() && (words[j].speaker == spk || nsp <= 1) && !(nsp <= 1 && words[j - 1].text.ends_with(['.', '?', '!']) && j - i > 25) {
                    j += 1;
                }
                let color = l.project.speakers.get(spk).map_or(ACCENT, |s| ui::rgb(s.color));
                egui::Frame::new().fill(CARD).corner_radius(12).inner_margin(egui::Margin::same(12)).stroke(Stroke::new(1.0, BORDER)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                        ui.painter().circle_filled(r.center(), 5.0, color);
                        let name = l.project.speakers.get(spk).map_or("?", |s| s.name.as_str());
                        if nsp > 1 {
                            ui.label(RichText::new(name).strong().color(color));
                        }
                        ui.label(RichText::new(fmt_time(words[i].start)).size(11.5).color(MUTED).monospace());
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(1.0, 3.0);
                        ui.spacing_mut().button_padding = Vec2::new(5.0, 2.0);
                        for k in i..j {
                            let w = &words[k];
                            if let Some((ei, buf)) = self.editing.as_mut() {
                                if *ei == k {
                                    let r = ui.add(egui::TextEdit::singleline(buf).desired_width(110.0));
                                    r.request_focus();
                                    if r.lost_focus() {
                                        action = Some((k, WordAction::SetText(buf.trim().to_string())));
                                    }
                                    continue;
                                }
                            }
                            let active = t_src >= w.start && t_src < w.end;
                            let mut text = RichText::new(&w.text).size(14.5);
                            let mut fill = Color32::TRANSPARENT;
                            if w.cut {
                                text = text.strikethrough().color(DANGER.gamma_multiply(0.85));
                            } else if active {
                                text = text.color(Color32::BLACK);
                                fill = color;
                            } else if w.prob < 0.4 {
                                text = text.color(MUTED);
                            } else {
                                text = text.color(TEXT);
                            }
                            let b = egui::Button::new(text).fill(fill).stroke(Stroke::NONE).corner_radius(6).min_size(Vec2::new(0.0, 24.0));
                            let r = ui.add(b);
                            if r.clicked() {
                                seek = Some(w.start);
                            }
                            if r.double_clicked() {
                                action = Some((k, WordAction::Edit));
                            }
                            let r = r.on_hover_text(format!("{:.2}–{:.2} s", w.start, w.end));
                            r.context_menu(|ui| {
                                if ui.button(if w.cut { "Przywróć słowo" } else { "Wytnij słowo" }).clicked() {
                                    action = Some((k, WordAction::ToggleCut));
                                    ui.close();
                                }
                                if ui.button("Edytuj tekst").clicked() {
                                    action = Some((k, WordAction::Edit));
                                    ui.close();
                                }
                                if ui.button("Połącz z następnym").clicked() {
                                    action = Some((k, WordAction::Merge));
                                    ui.close();
                                }
                                if nsp > 1 {
                                    ui.separator();
                                    for s in 0..nsp {
                                        if ui.button(format!("● {} — od tego słowa", l.project.speakers[s].name)).clicked() {
                                            action = Some((k, WordAction::Speaker(s)));
                                            ui.close();
                                        }
                                    }
                                }
                            });
                        }
                    });
                });
                ui.add_space(6.0);
                i = j;
            }
        });
        if let Some((i, a)) = action {
            if !matches!(a, WordAction::Edit) {
                push_undo(&mut self.undo, &mut self.redo, l.project.clone());
            }
            let words = &mut l.project.words;
            match a {
                WordAction::ToggleCut => words[i].cut = !words[i].cut,
                WordAction::Edit => self.editing = Some((i, words[i].text.clone())),
                WordAction::SetText(t) => {
                    if !t.is_empty() {
                        words[i].text = t;
                    }
                    self.editing = None;
                }
                WordAction::Merge => {
                    if i + 1 < words.len() {
                        let n = words.remove(i + 1);
                        words[i].text = format!("{} {}", words[i].text, n.text);
                        words[i].end = n.end;
                    }
                }
                WordAction::Speaker(s) => {
                    let old = words[i].speaker;
                    for w in words[i..].iter_mut() {
                        if w.speaker != old {
                            break;
                        }
                        w.speaker = s;
                    }
                }
            }
            changed = true;
        }
        if changed {
            self.dirty = true;
        }
        if let Some(s) = seek {
            self.seek_src(s);
        }
    }

    // ───────────── Środek: podgląd ─────────────

    fn center(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let full = ui.available_rect_before_wrap();
        let Some(l) = self.loaded.as_ref() else {
            // Ekran powitalny: strefa upuszczania.
            let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
            let zone = Rect::from_center_size(full.center(), Vec2::new(full.width().min(560.0), 340.0));
            ui.painter().rect_filled(zone, 22.0, if hovering { Color32::from_rgb(30, 24, 46) } else { CARD });
            ui::dashed_rect(ui, zone.shrink(1.0), 22.0, if hovering { ACCENT } else { BORDER });
            let c = zone.center();
            let icon = Rect::from_center_size(c - Vec2::new(0.0, 80.0), Vec2::splat(64.0));
            ui::gradient_rect(ui, icon, 20.0, &self.grad, 1.0);
            ui.painter().text(icon.center(), egui::Align2::CENTER_CENTER, "↑", egui::FontId::proportional(30.0), Color32::WHITE);
            ui.painter().text(c - Vec2::new(0.0, 14.0), egui::Align2::CENTER_CENTER, "Przeciągnij tutaj wideo", egui::FontId::proportional(22.0), TEXT);
            ui.painter().text(c + Vec2::new(0.0, 16.0), egui::Align2::CENTER_CENTER, "MP4 · MOV · M4A · WAV · MP3 — wszystko liczy się lokalnie", egui::FontId::proportional(13.0), MUTED);
            let btn = Rect::from_center_size(c + Vec2::new(0.0, 70.0), Vec2::new(190.0, 42.0));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(btn));
            if ui::primary_button(&mut child, &self.grad, "Wybierz plik", true, btn.size()).clicked() {
                self.pick_and_open(ctx);
            }
            return;
        };
        // Miejsce na pływający pasek odtwarzania.
        let area = Rect::from_min_max(full.min, Pos2::new(full.max.x, full.max.y - 64.0)).shrink(10.0);
        let (vw, vh) = (l.info.width.max(1) as f32, l.info.height.max(1) as f32);
        let scale = (area.width() / vw).min(area.height() / vh);
        let rect = Rect::from_center_size(area.center(), Vec2::new(vw * scale, vh * scale));
        // Cień pod kadrem.
        let shadow = egui::epaint::Shadow { offset: [0, 14], blur: 40, spread: 0, color: Color32::from_black_alpha(160) };
        ui.painter().add(shadow.as_shape(rect, CornerRadius::same(16)));
        let resp = ui.allocate_rect(rect, Sense::click());
        if l.info.has_video {
            ui.painter().add(egui_wgpu::Callback::new_paint_callback(rect, PreviewCallback { data: self.preview.clone() }));
            // Zmienione, jeszcze niezapisane napisy sceny: podgląd na żywo zamiast starego obrazu.
            if let Some(tex) = self.live_picture(self.tl.out_to_src(l.player.shared.pos())) {
                ui.painter().image(tex, rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                let r = Rect::from_min_size(rect.left_top() + Vec2::new(12.0, 12.0), Vec2::new(190.0, 26.0));
                ui.painter().rect_filled(r, 13.0, Color32::from_black_alpha(190));
                ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, "Podgląd, niezapisane w filmie", egui::FontId::proportional(12.0), Color32::from_rgb(251, 191, 36));
            }
            // Zaokrąglone rogi: maska w kolorze tła.
            ui.painter().rect_stroke(rect.expand(8.0), 24.0, Stroke::new(16.0, BG), egui::StrokeKind::Middle);
        } else {
            ui.painter().rect_filled(rect, 16.0, Color32::BLACK);
        }
        ui::stroke_rect(ui, rect, 16.0, Stroke::new(1.0, Color32::from_white_alpha(18)));
        if resp.clicked() {
            l.player.toggle();
        }
        // Skrót na obrazie, gdy w tym miejscu filmu jest gotowa scena.
        let src = self.tl.out_to_src(l.player.shared.pos());
        let scene = self.scene_shot().filter(|s| src >= s.src0 && src < s.src1).map(|s| s.id);
        let mut edit = None;
        if let Some(id) = scene {
            let size = Vec2::new(150.0, 32.0);
            let r = Rect::from_min_size(rect.right_top() + Vec2::new(-size.x - 12.0, 12.0), size);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r));
            if ui::primary_button(&mut child, &self.grad, "Edytuj napisy", self.job.is_none(), size).on_hover_text("Popraw słowa tej sceny w przeglądarce").clicked() {
                edit = Some(id);
            }
        }

        // Pływający pasek odtwarzania.
        let sh = l.player.shared.clone();
        let playing = sh.playing.load(Ordering::Relaxed);
        let bar = Rect::from_center_size(Pos2::new(full.center().x, full.max.y - 34.0), Vec2::new(430.0f32.min(full.width() - 20.0), 48.0));
        let bshadow = egui::epaint::Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha(150) };
        ui.painter().add(bshadow.as_shape(bar, CornerRadius::same(24)));
        ui.painter().rect_filled(bar, 24.0, CARD_HI);
        ui::stroke_rect(ui, bar, 24.0, Stroke::new(1.0, BORDER));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(bar.shrink2(Vec2::new(8.0, 6.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
        let ui = &mut child;
        if ui::icon_button(ui, "|◀", 32.0).on_hover_text("Na początek").clicked() {
            sh.set_pos(0.0);
        }
        let (pr, presp) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::click());
        ui::gradient_rect(ui, pr, 18.0, &self.grad, 1.0);
        ui.painter().text(pr.center() + Vec2::new(if playing { 0.0 } else { 1.5 }, 0.0), egui::Align2::CENTER_CENTER, if playing { "❚❚" } else { "▶" }, egui::FontId::proportional(15.0), Color32::WHITE);
        if presp.on_hover_text("Spacja").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            l.player.toggle();
        }
        ui.add_space(4.0);
        ui.label(RichText::new(format!("{}", fmt_time(sh.pos()))).monospace().size(14.0).color(TEXT));
        ui.label(RichText::new(format!("/ {}", fmt_time(self.tl.total))).monospace().size(12.5).color(MUTED));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(4.0);
            for s in [2.0, 1.5, 1.0] {
                let sel = (self.speed - s).abs() < 1e-3;
                let b = egui::Button::new(RichText::new(format!("{s}×")).size(12.5).color(if sel { Color32::WHITE } else { MUTED })).fill(if sel { ACCENT.gamma_multiply(0.6) } else { Color32::TRANSPARENT }).stroke(Stroke::NONE).corner_radius(14).min_size(Vec2::new(38.0, 26.0));
                if ui.add(b).clicked() {
                    self.speed = s;
                    sh.set_speed(s);
                }
            }
        });
        if let Some(id) = edit {
            self.open_editor(ctx, id);
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            ui.add_space(6.0);
            if let Some(j) = self.job.as_ref() {
                ui.label(RichText::new(&j.title).strong());
                // Pasek postępu z gradientem.
                let (r, _) = ui.allocate_exact_size(Vec2::new(240.0, 8.0), Sense::hover());
                ui.painter().rect_filled(r, 4.0, CARD_HI);
                let fill = Rect::from_min_size(r.min, Vec2::new(r.width() * j.shown().clamp(0.0, 1.0), r.height()));
                if fill.width() > 1.0 {
                    ui::gradient_rect(ui, fill, 4.0, &self.grad, 1.0);
                }
                let mut txt = format!("{:.0}%  ·  {}", j.shown() * 100.0, j.stage);
                txt += &format!("  ·  {}", clock(j.started.elapsed().as_secs_f64()));
                if let Some(e) = j.eta() {
                    txt += &format!(", zostało ~{}", clock(e));
                }
                ui.label(RichText::new(txt).color(MUTED).size(12.5));
                if ui::ghost_button(ui, "Przerwij", true).clicked() {
                    j.cancel.store(true, Ordering::Relaxed);
                }
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            } else if !self.status.is_empty() {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 4.0, if self.status_error { DANGER } else { ui::GOOD });
                ui.label(RichText::new(&self.status).size(12.5).color(if self.status_error { Color32::from_rgb(255, 150, 150) } else { MUTED }));
            }
        });
    }
}

enum WordAction {
    ToggleCut,
    Edit,
    SetText(String),
    Merge,
    Speaker(usize),
}

/// Lista etapów zadania: ukończone (z czasem), bieżący (z paskiem i szczegółem), oczekujące.
fn job_steps(ui: &mut egui::Ui, j: &Job, grad: &TextureHandle) {
    let cur = j.steps.iter().position(|s| *s == j.stage).unwrap_or(0);
    egui::Frame::new().fill(CARD_HI).corner_radius(10.0).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 5.0;
        for (i, step) in j.steps.iter().enumerate() {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                let p = ui.painter();
                if i < cur {
                    p.circle_filled(r.center(), 7.0, ui::GOOD);
                    p.text(r.center(), egui::Align2::CENTER_CENTER, "✔", egui::FontId::proportional(9.0), BG);
                } else if i == cur {
                    // Pulsujący znacznik bieżącego etapu.
                    let t = ui.ctx().input(|i| i.time) as f32;
                    p.circle_filled(r.center(), 7.0, ACCENT.gamma_multiply(0.35 + 0.25 * (t * 4.0).sin().abs()));
                    p.circle_filled(r.center(), 3.5, ACCENT);
                } else {
                    p.circle_stroke(r.center(), 6.5, egui::Stroke::new(1.2, BORDER));
                }
                let col = if i == cur { TEXT } else if i < cur { MUTED } else { MUTED.gamma_multiply(0.6) };
                ui.label(RichText::new(*step).color(col).size(12.5).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let right = if let Some((_, d)) = j.done.iter().find(|(s, _)| s == step) {
                        format!("{d:.1} s")
                    } else if i == cur {
                        format!("{:.1} s", j.stage_started.elapsed().as_secs_f64())
                    } else {
                        String::new()
                    };
                    ui.label(RichText::new(right).color(MUTED).size(11.5).monospace());
                });
            });
            if i == cur {
                ui.horizontal(|ui| {
                    ui.add_space(22.0);
                    ui.vertical(|ui| {
                        if !j.detail.is_empty() {
                            ui.add(egui::Label::new(RichText::new(&j.detail).color(MUTED).size(11.5)).truncate());
                        }
                        let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 6.0), Sense::hover());
                        ui.painter().rect_filled(r, 3.0, BG);
                        let fill = Rect::from_min_size(r.min, Vec2::new(r.width() * j.shown().clamp(0.0, 1.0), r.height()));
                        if fill.width() > 1.0 {
                            ui::gradient_rect(ui, fill, 3.0, grad, 1.0);
                        }
                    });
                });
            }
        }
        ui.add_space(2.0);
        let mut txt = format!("{:.0}%  ·  upłynęło {}", j.shown() * 100.0, clock(j.started.elapsed().as_secs_f64()));
        if let Some(e) = j.eta() {
            txt += &format!("  ·  zostało ~{}", clock(e));
        }
        ui.label(RichText::new(txt).color(MUTED).size(11.5));
    });
}

fn stat(ui: &mut egui::Ui, label: &str, value: &str, color: Color32) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.label(RichText::new(label).size(11.0).color(MUTED));
        ui.label(RichText::new(value).size(16.0).strong().color(color).monospace());
    });
}

fn swatch(ui: &mut egui::Ui, label: &str, c: &mut [u8; 4]) -> bool {
    let mut ch = false;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ch = ui.color_edit_button_srgba_unmultiplied(c).changed();
        ui.label(RichText::new(label).size(11.0).color(MUTED));
    });
    ch
}

fn empty_hint(ui: &mut egui::Ui, title: &str, text: &str) {
    egui::Frame::new().fill(CARD).corner_radius(12).inner_margin(egui::Margin::same(16)).stroke(Stroke::new(1.0, BORDER)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(title).strong());
        ui.label(RichText::new(text).color(MUTED).size(12.5));
    });
}

pub(crate) fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

pub(crate) fn fmt_time(t: f64) -> String {
    let t = t.max(0.0);
    format!("{:02}:{:05.2}", (t / 60.0) as u32, t % 60.0)
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if let Some(p) = self.pending_open.take() {
            self.open(&p, &ctx);
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        if let Some(p) = dropped.into_iter().next() {
            self.open(&p, &ctx);
        }
        self.poll_jobs(&ctx);
        self.sync_link(&ctx);
        self.refresh();

        let (space, cmd_o, cmd_s) = ctx.input_mut(|i| (i.key_pressed(egui::Key::Space), i.consume_key(egui::Modifiers::COMMAND, egui::Key::O), i.consume_key(egui::Modifiers::COMMAND, egui::Key::S)));
        if !ctx.egui_wants_keyboard_input() {
            self.timeline_keys(&ctx);
        }
        if space && !ctx.egui_wants_keyboard_input() {
            if let Some(l) = self.loaded.as_ref() {
                l.player.toggle();
            }
        }
        if cmd_o {
            self.pick_and_open(&ctx);
        }
        if cmd_s {
            self.save();
        }

        let frame = |fill: Color32, m: egui::Margin| egui::Frame::new().fill(fill).inner_margin(m);
        egui::Panel::top("top").exact_size(52.0).frame(frame(BG, egui::Margin::symmetric(8, 0))).show(ui, |ui| self.top_bar(ui, &ctx));
        egui::Panel::bottom("status").exact_size(34.0).frame(frame(BG, egui::Margin::symmetric(10, 0))).show(ui, |ui| self.status_bar(ui));
        if self.loaded.is_some() {
            egui::Panel::bottom("timeline").resizable(true).default_size(250.0).min_size(190.0).frame(frame(BG, egui::Margin::symmetric(14, 4))).show(ui, |ui| self.timeline_panel(ui));
        }
        egui::Panel::left("left").resizable(true).default_size(340.0).min_size(300.0).frame(frame(BG, egui::Margin { left: 14, right: 14, top: 4, bottom: 4 })).show(ui, |ui| self.left_panel(ui));
        egui::Panel::right("words").resizable(true).default_size(380.0).min_size(280.0).frame(frame(BG, egui::Margin { left: 12, right: 14, top: 4, bottom: 4 })).show(ui, |ui| self.transcript_panel(ui));
        egui::CentralPanel::default().frame(frame(BG, egui::Margin::same(6))).show(ui, |ui| self.center(ui, &ctx));

        self.update_overlay();
        if self.loaded.as_ref().is_some_and(|l| l.player.shared.playing.load(Ordering::Relaxed)) {
            ctx.request_repaint();
        }
        let _ = PANEL;
    }
}

/// Zapamiętaj stan przed zmianą (cofanie ⌘Z), czyści ponawianie.
pub(crate) fn push_undo(undo: &mut Vec<Project>, redo: &mut Vec<Project>, before: Project) {
    undo.push(before);
    if undo.len() > 200 {
        undo.remove(0);
    }
    redo.clear();
}
