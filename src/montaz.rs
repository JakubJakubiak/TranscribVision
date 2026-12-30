//! Zakładka „Montaż AI”: pobieranie filmu, wybór stylu, fragmenty z opisem sceny
//! i połączenie z AI przez MCP.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, Vec2};

use crate::app::{App, Job, JobMsg, fmt_time, push_undo};
use crate::project::{Project, ShotMode, ShotStatus};
use crate::ui::{self, ACCENT2, CARD_HI, DANGER, GOOD, MUTED, TEXT};
use crate::{link, mcp, media, shots, styles, yt};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Captions,
    Ai,
}

pub struct AiView {
    pub tab: Tab,
    url: String,
    height: u32,
    dir: PathBuf,
    has_ytdlp: bool,
    /// Zaznaczany zakres w czasie źródła.
    pub mark_in: Option<f64>,
    pub mark_out: Option<f64>,
    desc: String,
    pub selected: Option<u64>,
    /// Wspólny plik projektu z AI: automatyczny zapis i wczytywanie zmian.
    pub link: bool,
    /// Ostatni stan zgodny z plikiem i czas zmiany pliku.
    synced: Vec<u8>,
    mtime: Option<std::time::SystemTime>,
    active: link::Active,
    checked: Instant,
    editor: Option<crate::edytor::Server>,
    scene: Option<SceneEdit>,
    /// Pokaż wszystkie słowa sceny, nie tylko z zaznaczonego kawałka.
    all_words: bool,
    live: Option<LiveView>,
    /// Podglądu nie da się uruchomić (np. brak Chrome): nie próbuj w kółko.
    live_off: bool,
}

/// Podgląd zmienionych napisów w oknie, zanim trafią do filmu.
struct LiveView {
    dir: PathBuf,
    src: crate::edytor::Live,
    tex: Option<egui::TextureHandle>,
    overlay: bool,
    /// Zakres fragmentu w filmie.
    range: (f64, f64),
    show: bool,
    used: Instant,
}

/// Napisy gotowej sceny w prawym panelu (plik `dane.json`).
struct SceneEdit {
    dir: PathBuf,
    mtime: Option<std::time::SystemTime>,
    data: serde_json::Value,
    /// Poprzednie wersje do cofania.
    undo: Vec<serde_json::Value>,
    active: Option<usize>,
    /// Zmiany w trakcie pisania, jeszcze nie na dysku.
    typing: bool,
}

/// Szerokości kolumn listy napisów: czas i pola początku i końca.
const TIME_W: f32 = 64.0;
const NUM_W: f32 = 54.0;

/// Klatka podglądu. W nakładce zielone tło zamienia się w przezroczystość.
fn live_image(f: &crate::edytor::LiveFrame, overlay: bool) -> egui::ColorImage {
    let px = f
        .rgba
        .chunks_exact(4)
        .map(|p| {
            if !overlay {
                return Color32::from_rgb(p[0], p[1], p[2]);
            }
            let key = p[1].saturating_sub(p[0].max(p[2]));
            Color32::from_rgba_premultiplied(p[0], p[1] - key, p[2], 255 - key)
        })
        .collect();
    egui::ColorImage::new([f.w, f.h], px)
}

fn data_mtime(dir: &std::path::Path) -> Option<std::time::SystemTime> {
    dir.join("dane.json").metadata().ok()?.modified().ok()
}

impl Default for AiView {
    fn default() -> Self {
        AiView {
            tab: Tab::Captions,
            url: String::new(),
            height: 1080,
            dir: yt::default_dir(),
            has_ytdlp: yt::ytdlp().is_some(),
            mark_in: None,
            mark_out: None,
            desc: String::new(),
            selected: None,
            link: true,
            synced: Vec::new(),
            mtime: None,
            active: link::Active::default(),
            checked: Instant::now(),
            editor: None,
            scene: None,
            all_words: false,
            live: None,
            live_off: false,
        }
    }
}

pub fn status_look(s: ShotStatus) -> (&'static str, Color32) {
    match s {
        ShotStatus::Todo => ("do zrobienia", MUTED),
        ShotStatus::InProgress => ("AI pracuje", Color32::from_rgb(251, 191, 36)),
        ShotStatus::Ready => ("gotowe", GOOD),
        ShotStatus::NeedsFix => ("do poprawy", DANGER),
    }
}

fn modified(p: &Project) -> Option<std::time::SystemTime> {
    Project::sidecar(&p.video).metadata().ok()?.modified().ok()
}

/// Połącz zmiany z okna i od AI. Gdy obie strony coś zmieniły, każde pole bierze wersję
/// tej strony, która je ruszyła; przy zmianie z obu stron wygrywa okno, a fragmenty — AI.
fn merge(base: &[u8], mine: &Project, theirs: &Project) -> Option<Project> {
    let b: serde_json::Value = serde_json::from_slice(base).ok()?;
    let mut m = serde_json::to_value(mine).ok()?;
    let t = serde_json::to_value(theirs).ok()?;
    for (k, tv) in t.as_object()? {
        let changed_by_them = b.get(k) != Some(tv);
        let changed_by_me = b.get(k) != m.get(k);
        if changed_by_them && (!changed_by_me || k == "shots") {
            m[k] = tv.clone();
        }
    }
    serde_json::from_value(m).ok()
}

impl App {
    /// Po otwarciu albo ręcznym zapisie: stan w pamięci = stan pliku.
    pub(crate) fn mark_synced(&mut self) {
        if let Some(l) = self.loaded.as_ref() {
            self.ai.synced = link::snapshot(&l.project);
            self.ai.mtime = modified(&l.project);
        }
    }

    /// Wymiana zmian z serwerem MCP przez plik projektu (najwyżej co 0,5 s).
    pub(crate) fn sync_link(&mut self, ctx: &egui::Context) {
        if !self.ai.link {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(600));
        if self.ai.checked.elapsed() < Duration::from_millis(500) {
            return;
        }
        self.ai.checked = Instant::now();
        if self.job.is_none() {
            if let Some(p) = link::take_open_request() {
                self.pending_open = Some(p);
                return;
            }
        }
        let Some(l) = self.loaded.as_mut() else { return };
        let act = link::Active { video: l.info.path.clone(), playhead: (self.tl.out_to_src(l.player.shared.pos()) * 100.0).round() / 100.0, shot: self.ai.selected };
        if act != self.ai.active && link::set_active(&act).is_ok() {
            self.ai.active = act;
        }
        // Podmieniony na dysku klip odświeża podgląd.
        l.player.set_shots(shots::active(&l.project));

        let cur = link::snapshot(&l.project);
        let disk = modified(&l.project);
        let (mine, theirs) = (cur != self.ai.synced, disk.is_some() && disk != self.ai.mtime);
        if !mine && !theirs {
            return;
        }
        let base = std::mem::take(&mut self.ai.synced);
        let r = link::locked(|| {
            let mut external = None;
            if modified(&l.project) != self.ai.mtime {
                let d = link::read(&l.info.path)?;
                if link::snapshot(&d) != base {
                    external = Some(d);
                }
            }
            let changed = external.is_some();
            if let Some(d) = external {
                let new = if mine { merge(&base, &l.project, &d).unwrap_or(d) } else { d };
                push_undo(&mut self.undo, &mut self.redo, std::mem::replace(&mut l.project, new));
            }
            if mine {
                l.project.save()?;
            }
            Ok(changed)
        });
        let changed = match r {
            Ok(c) => c,
            Err(e) => {
                // Ponów dopiero po następnej zmianie, żeby nie zasypywać błędem.
                self.ai.synced = cur;
                self.ai.mtime = disk;
                self.status = format!("Połączenie z AI: {e:#}");
                self.status_error = true;
                return;
            }
        };
        self.ai.synced = link::snapshot(&l.project);
        self.ai.mtime = modified(&l.project);
        if changed {
            self.num_speakers = l.project.speakers.len().max(1);
            self.editing = None;
            self.dirty = true;
            // Własny zapis napisów też przychodzi tą drogą; jego komunikat zostaje.
            if !self.status.starts_with("Napisy zapisane") {
                self.status = "AI zmieniło projekt (⌘Z cofa).".into();
                self.status_error = false;
            }
        }
    }

    pub(crate) fn mark(&mut self, end: bool) {
        let Some(l) = self.loaded.as_ref() else { return };
        let t = self.tl.out_to_src(l.player.shared.pos());
        if end { self.ai.mark_out = Some(t) } else { self.ai.mark_in = Some(t) }
        self.ai.tab = Tab::Ai;
    }

    /// Zaznaczony zakres (początek < koniec).
    pub(crate) fn marked(&self) -> Option<(f64, f64)> {
        let (a, b) = (self.ai.mark_in?, self.ai.mark_out?);
        Some((a.min(b), a.max(b)))
    }

    fn start_video_download(&mut self) {
        let url = match yt::check_url(&self.ai.url) {
            Ok(u) => u.to_string(),
            Err(e) => {
                self.status = e.to_string();
                self.status_error = true;
                return;
            }
        };
        let (dir, h, tx) = (self.ai.dir.clone(), self.ai.height, self.tx.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        self.job = Some(Job::new("Pobieranie filmu", "Szukanie filmu", Vec::new(), cancel.clone()));
        std::thread::spawn(move || {
            let ptx = tx.clone();
            let r = yt::download(&url, &dir, h, &move |p, s| {
                let _ = ptx.send(JobMsg::Progress(p, s.into(), String::new()));
            }, &cancel);
            let _ = tx.send(match r {
                Ok(p) => JobMsg::VideoReady(p),
                Err(e) => JobMsg::Failed(format!("{e:#}")),
            });
        });
    }

    fn start_ytdlp_install(&mut self) {
        let tx = self.tx.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.job = Some(Job::new("Pobieranie yt-dlp", "github.com", Vec::new(), cancel.clone()));
        std::thread::spawn(move || {
            let ptx = tx.clone();
            let r = yt::install(&move |p| {
                let _ = ptx.send(JobMsg::Progress(p, "Pobieranie".into(), String::new()));
            }, &cancel);
            let _ = tx.send(match r {
                Ok(_) => JobMsg::YtdlpReady,
                Err(e) => JobMsg::Failed(format!("{e:#}")),
            });
        });
    }

    /// Otwórz scenę fragmentu w edytorze; gdy jej nie ma, najpierw zrób ją z szablonu.
    pub(crate) fn open_editor(&mut self, ctx: &egui::Context, id: u64) {
        let Some(l) = self.loaded.as_ref() else { return };
        let Some(s) = l.project.shots.iter().find(|s| s.id == id).cloned() else { return };
        // Edytor zapisuje klip do pliku projektu, więc okno musi go śledzić.
        if !self.ai.link {
            self.ai.link = true;
            self.ai.mtime = None;
        }
        if !self.start_editor() {
            return;
        }
        let Some(l) = self.loaded.as_ref() else { return };
        match crate::edytor::scene_dir(&l.info.path, &s) {
            Some(dir) => self.show_editor(ctx, id, dir),
            None => {
                let (p, info, tx) = (l.project.clone(), l.info.clone(), self.tx.clone());
                self.job = Some(Job::new("Przygotowanie sceny", "Wycinanie fragmentu", Vec::new(), Arc::new(AtomicBool::new(false))));
                std::thread::spawn(move || {
                    let _ = tx.send(match mcp::prepare(&p, &s, &info) {
                        Ok(dir) => JobMsg::SceneReady(id, dir),
                        Err(e) => JobMsg::Failed(format!("{e:#}")),
                    });
                });
            }
        }
    }

    fn start_editor(&mut self) -> bool {
        if self.ai.editor.is_none() {
            match crate::edytor::Server::start() {
                Ok(e) => self.ai.editor = Some(e),
                Err(e) => {
                    self.status = format!("Edytor: {e:#}");
                    self.status_error = true;
                    return false;
                }
            }
        }
        true
    }

    /// Fragment z gotową sceną, którego dotyczy praca: wybrany, a bez wyboru ten pod zaznaczeniem albo głowicą.
    pub(crate) fn scene_shot(&self) -> Option<&crate::project::Shot> {
        let l = self.loaded.as_ref()?;
        let has = |s: &&crate::project::Shot| crate::edytor::scene_dir(&l.info.path, s).is_some();
        let t = self.ai.mark_in.unwrap_or_else(|| self.tl.out_to_src(l.player.shared.pos()));
        let sh = &l.project.shots;
        sh.iter().find(|s| Some(s.id) == self.ai.selected).filter(has).or_else(|| sh.iter().find(|s| t >= s.src0 && t < s.src1 && has(s)))
    }

    /// Prawy panel: napisy gotowej sceny do poprawienia na miejscu. Zwraca false, gdy nie ma czego pokazać.
    pub(crate) fn scene_panel(&mut self, ui: &mut egui::Ui) -> bool {
        let words = self.loaded.as_ref().is_some_and(|l| !l.project.words.is_empty());
        if self.ai.tab == Tab::Captions && words {
            return false;
        }
        if let Some(v) = self.ai.live.as_mut() {
            v.show = false;
        }
        let Some((id, src0, src1, dir)) = self.scene_shot().and_then(|s| Some((s.id, s.src0, s.src1, crate::edytor::scene_dir(&self.loaded.as_ref()?.info.path, s)?))) else { return false };
        // Wczytaj od nowa, gdy plik zmienił edytor w przeglądarce albo AI.
        let mt = data_mtime(&dir);
        if self.ai.scene.as_ref().is_none_or(|e| e.dir != dir || e.mtime != mt) {
            let undo = self.ai.scene.take().filter(|e| e.dir == dir).map(|e| e.undo).unwrap_or_default();
            match crate::edytor::read_data(&dir) {
                Ok(data) => self.ai.scene = Some(SceneEdit { dir: dir.clone(), mtime: mt, data, undo, active: None, typing: false }),
                Err(_) => return false,
            }
        }
        let busy = self.job.is_some();
        let range = self.marked().filter(|(a, b)| *a < src1 && *b > src0);
        let Some(l) = self.loaded.as_ref() else { return false };
        let now = self.tl.out_to_src(l.player.shared.pos()) - src0;
        let playing = l.player.shared.playing.load(std::sync::atomic::Ordering::Relaxed);
        let Some(e) = self.ai.scene.as_mut() else { return false };
        let (mut commit, mut save, mut open, mut undo, mut seek) = (false, false, false, false, None::<f64>);
        let mut focus = false;

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Napisy na filmie").size(17.0).strong());
            ui::pill(ui, &format!("fragment {id}"), CARD_HI, MUTED);
        });
        ui.label(RichText::new("Popraw słowo i naciśnij Enter. Liczby to początek i koniec (s).").size(11.5).color(MUTED));
        ui.add_space(4.0);
        let pending = e.data["do_zapisu"] == true;
        ui.horizontal_wrapped(|ui| {
            save = ui::primary_button(ui, &self.grad, "Zapisz do filmu", pending && !busy, Vec2::new(140.0, 32.0)).on_hover_text("Rysuje scenę z nowymi napisami i wstawia ją do filmu").clicked();
            undo = ui::ghost_button(ui, "Cofnij", !e.undo.is_empty() && !busy).clicked();
            open = ui::ghost_button(ui, "Na obrazie…", !busy).on_hover_text("Podgląd na żywo i klikanie słów w przeglądarce").clicked();
        });
        if pending {
            ui.label(RichText::new("Masz zmiany, których nie ma jeszcze w filmie.").size(12.0).color(Color32::from_rgb(251, 191, 36)));
        }
        if let Some((a, b)) = range {
            ui.horizontal(|ui| {
                let t = if self.ai.all_words { "Pokaż tylko zaznaczone".to_string() } else { format!("Zaznaczone {} – {} · pokaż wszystkie", fmt_time(a), fmt_time(b)) };
                if ui.link(RichText::new(t).size(12.0)).clicked() {
                    self.ai.all_words = !self.ai.all_words;
                }
            });
        }
        ui.add_space(4.0);
        let range = range.filter(|_| !self.ai.all_words);
        let dur = src1 - src0;
        ui.add_enabled_ui(!busy, |ui| {
            egui::ScrollArea::vertical().id_salt("scena").auto_shrink([false, false]).show(ui, |ui| {
                // Szerokość liczona raz, z miejscem na pasek przewijania.
                let row_w = (ui.available_width() - 10.0).max(200.0);
                let mut active = None;
                for (i, w) in e.data["slowa"].as_array_mut().into_iter().flatten().enumerate() {
                    let (Some(mut a), Some(mut b)) = (w["a"].as_f64(), w["b"].as_f64()) else { continue };
                    if range.is_some_and(|(r0, r1)| src0 + b <= r0 || src0 + a >= r1) {
                        continue;
                    }
                    let on = now >= a && now < b;
                    let mut t = w["t"].as_str().unwrap_or("").to_string();
                    // Wiersz ma stałą szerokość, a kontrolki stałe miejsca: szersze liczby lub czcionka
                    // nie mogą rozepchnąć listy (panel rósłby wtedy z klatki na klatkę).
                    let (row, resp) = ui.allocate_exact_size(Vec2::new(row_w, 30.0), egui::Sense::hover());
                    let cell = |x0: f32, x1: f32| egui::Rect::from_min_max(egui::pos2(row.left() + x0, row.top() + 1.0), egui::pos2(row.left() + x1, row.bottom() - 1.0));
                    let put = |ui: &mut egui::Ui, k: &str, rect: egui::Rect, w: &mut dyn FnMut(&mut egui::Ui) -> egui::Response| {
                        let mut c = ui.new_child(egui::UiBuilder::new().id_salt(("slowo", i, k)).max_rect(rect).layout(egui::Layout::centered_and_justified(egui::Direction::LeftToRight)));
                        c.shrink_clip_rect(rect.expand(2.0));
                        c.spacing_mut().button_padding = Vec2::new(2.0, 2.0);
                        w(&mut c)
                    };
                    let c = if on { ACCENT2 } else { MUTED };
                    let tb = put(ui, "czas", cell(0.0, TIME_W), &mut |ui| ui.add(egui::Button::new(RichText::new(fmt_time(src0 + a)).monospace().size(11.0).color(c)).fill(Color32::TRANSPARENT).stroke(egui::Stroke::NONE)));
                    if tb.on_hover_text("Pokaż w filmie").clicked() {
                        seek = Some(src0 + (a + b) / 2.0);
                    }
                    let text_end = row_w - 2.0 * (NUM_W + 4.0);
                    let f = put(ui, "tekst", cell(TIME_W + 4.0, text_end), &mut |ui| ui.add(egui::TextEdit::singleline(&mut t).margin(egui::Margin::symmetric(8, 5))));
                    focus |= f.gained_focus();
                    if f.gained_focus() && !(now >= a && now < b) {
                        seek = Some(src0 + (a + b) / 2.0);
                    }
                    if f.changed() {
                        w["t"] = t.clone().into();
                        e.typing = true;
                    }
                    commit |= f.lost_focus();
                    let (a0, b0) = (a, b);
                    for (n, (v, k, lo, hi)) in [(&mut a, "a", 0.0, b0 - 0.05), (&mut b, "b", a0 + 0.05, dur)].into_iter().enumerate() {
                        let x = text_end + 4.0 + n as f32 * (NUM_W + 4.0);
                        let d = put(ui, k, cell(x, x + NUM_W), &mut |ui| ui.add(egui::DragValue::new(&mut *v).speed(0.02).fixed_decimals(2).range(lo..=hi.max(lo))));
                        if d.changed() {
                            w[k] = ((*v * 1000.0).round() / 1000.0).into();
                            e.typing = true;
                        }
                        commit |= d.drag_stopped() || d.lost_focus();
                    }
                    if on {
                        active = Some(i);
                        if playing && e.active != Some(i) {
                            resp.scroll_to_me(Some(egui::Align::Center));
                        }
                    }
                }
                e.active = active;
                let rest = e.data["teksty"].as_array_mut().into_iter().flatten().enumerate().filter(|(_, x)| range.is_none_or(|(a, b)| x["czas"].as_f64().is_some_and(|c| src0 + c >= a && src0 + c < b)));
                for (n, (i, x)) in rest.enumerate() {
                    if n == 0 {
                        ui.add_space(8.0);
                        ui.label(RichText::new("Inne napisy").strong());
                    }
                    ui.push_id(("tekst", i), |ui| {
                        ui.label(RichText::new(x["opis"].as_str().unwrap_or("")).size(11.5).color(MUTED));
                        let mut t = x["t"].as_str().unwrap_or("").to_string();
                        let f = ui.add(egui::TextEdit::singleline(&mut t).desired_width(row_w - 16.0).margin(egui::Margin::symmetric(8, 5)));
                        if let Some(c) = x["czas"].as_f64().filter(|_| f.gained_focus()) {
                            seek = Some(src0 + c);
                        }
                        if f.changed() {
                            x["t"] = t.into();
                            e.typing = true;
                        }
                        commit |= f.lost_focus();
                    });
                }
                ui.add_space(12.0);
            });
        });
        let mut err = None;
        if undo {
            if let Some(old) = e.undo.pop() {
                e.data = old;
                err = crate::edytor::save_data(&e.dir, e.data.clone()).err();
                e.mtime = None;
            }
        } else if commit || save || open {
            // Zapis na dysk dopiero po skończonej poprawce; wersja z dysku trafia do cofania.
            if let Ok(old) = crate::edytor::read_data(&e.dir) {
                if old["slowa"] != e.data["slowa"] || old["teksty"] != e.data["teksty"] {
                    err = crate::edytor::save_data(&e.dir, e.data.clone()).err();
                    if err.is_none() {
                        e.undo.push(old);
                        e.mtime = None;
                    }
                } else {
                    e.typing = false;
                }
            }
        }
        let (live_on, live_data) = (pending || e.typing, (pending || e.typing || focus).then(|| e.data.clone()));
        self.update_live(ui.ctx(), id, &dir, (src0, src1), live_data, live_on);
        if let Some(x) = err {
            self.status = format!("{x:#}");
            self.status_error = true;
            return true;
        }
        if let Some(t) = seek {
            if !playing {
                self.seek_src(t);
            }
        }
        if save {
            self.save_scene(ui.ctx(), id, dir);
        } else if open {
            self.open_editor(ui.ctx(), id);
        }
        true
    }

    /// Uruchom i zasilaj podgląd na żywo. `data` = None, gdy nic się nie zmienia.
    fn update_live(&mut self, ctx: &egui::Context, id: u64, dir: &std::path::Path, range: (f64, f64), data: Option<serde_json::Value>, on: bool) {
        if self.ai.live.as_mut().is_some_and(|v| v.dir != dir || !v.src.alive() || v.used.elapsed() > Duration::from_secs(120)) {
            self.ai.live = None;
        }
        let Some(data) = data else { return };
        if self.ai.live.is_none() {
            if self.ai.live_off || !self.start_editor() {
                return;
            }
            let (Some(l), Some(ed)) = (self.loaded.as_ref(), self.ai.editor.as_ref()) else { return };
            let overlay = l.project.shots.iter().any(|s| s.id == id && s.mode == ShotMode::Overlay);
            match ed.open(&l.info.path, id, dir.into()).and_then(|u| ed.live(&u, ctx.clone())) {
                Ok(src) => self.ai.live = Some(LiveView { dir: dir.into(), src, tex: None, overlay, range, show: false, used: Instant::now() }),
                Err(e) => {
                    self.ai.live_off = true;
                    self.status = format!("Podgląd na żywo w oknie nie działa: {e:#}. Użyj przycisku „Na obrazie…”.");
                    self.status_error = true;
                    return;
                }
            }
        }
        let (Some(l), Some(v)) = (self.loaded.as_ref(), self.ai.live.as_mut()) else { return };
        let t = self.tl.out_to_src(l.player.shared.pos()) - range.0;
        (v.used, v.range) = (Instant::now(), range);
        if t >= 0.0 && t < range.1 - range.0 {
            v.src.show(&data, t);
        }
        let (frame, err) = v.src.take();
        if let Some(f) = frame {
            let img = live_image(&f, v.overlay);
            match v.tex.as_mut() {
                Some(t) => t.set(img, egui::TextureOptions::LINEAR),
                None => v.tex = Some(ctx.load_texture("podglad", img, egui::TextureOptions::LINEAR)),
            }
        }
        if let Some(e) = err {
            self.status = e;
            self.status_error = true;
        }
        v.show = on;
    }

    /// Tekstura podglądu do narysowania na filmie w chwili `src`.
    pub(crate) fn live_picture(&self, src: f64) -> Option<egui::TextureId> {
        let v = self.ai.live.as_ref().filter(|v| v.show && src >= v.range.0 && src < v.range.1)?;
        Some(v.tex.as_ref()?.id())
    }

    /// „Zapisz do filmu” z okna programu: niewidoczna przeglądarka, a gdy jej nie ma, zwykła karta.
    fn save_scene(&mut self, ctx: &egui::Context, id: u64, dir: PathBuf) {
        if !self.ai.link {
            self.ai.link = true;
            self.ai.mtime = None;
        }
        if !self.start_editor() {
            return;
        }
        let (Some(l), Some(ed)) = (self.loaded.as_ref(), self.ai.editor.as_ref()) else { return };
        let work = ed.open(&l.info.path, id, dir.clone()).and_then(|u| ed.save_job(&u));
        match work {
            Ok(work) => {
                let tx = self.tx.clone();
                let cancel = Arc::new(AtomicBool::new(false));
                self.job = Some(Job::new("Zapis napisów do filmu", "Wczytywanie sceny", Vec::new(), cancel.clone()));
                std::thread::spawn(move || {
                    let ptx = tx.clone();
                    let r = work(&move |p, s| {
                        let _ = ptx.send(JobMsg::Progress(p, s.into(), String::new()));
                    }, &cancel);
                    let _ = tx.send(match r {
                        Ok(()) => JobMsg::SceneSaved,
                        Err(e) => JobMsg::Failed(format!("{e:#}")),
                    });
                });
            }
            Err(_) => {
                self.show_editor(ctx, id, dir);
                if !self.status_error {
                    self.status = "Kliknij „Zapisz do filmu” w karcie, która się otworzyła w przeglądarce.".into();
                }
            }
        }
    }

    pub(crate) fn show_editor(&mut self, ctx: &egui::Context, id: u64, dir: PathBuf) {
        let (Some(l), Some(ed)) = (self.loaded.as_ref(), self.ai.editor.as_ref()) else { return };
        match ed.open(&l.info.path, id, dir) {
            Ok(url) => {
                // Adres zawsze trafia też do schowka: można go wkleić, gdy przeglądarka się nie pokaże.
                ctx.copy_text(url.clone());
                match crate::edytor::open_browser(&url) {
                    Ok(()) => {
                        self.status = "Edytor otwarty w przeglądarce (adres jest też w schowku). Zostaw program włączony, bo to on zapisuje film.".into();
                        self.status_error = false;
                    }
                    Err(e) => {
                        self.status = format!("Nie udało się otworzyć przeglądarki ({e:#}). Adres edytora jest w schowku, wklej go w przeglądarce.");
                        self.status_error = true;
                    }
                }
            }
            Err(e) => {
                self.status = format!("Edytor: {e:#}");
                self.status_error = true;
            }
        }
    }

    pub(crate) fn ytdlp_ready(&mut self) {
        self.ai.has_ytdlp = yt::ytdlp().is_some();
    }

    /// Przełącznik zakładek nad lewym panelem.
    pub(crate) fn tabs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let w = (ui.available_width() - 8.0) / 2.0;
            let todo = self.loaded.as_ref().map_or(0, |l| l.project.shots.len());
            let sub = if todo == 0 { "fragmenty i style".to_string() } else { format!("fragmenty: {todo}") };
            for (t, name, sub) in [(Tab::Captions, "Napisy", "transkrypcja, pauzy"), (Tab::Ai, "Montaż AI", sub.as_str())] {
                if ui::tile(ui, &self.grad, name, sub, self.ai.tab == t, Vec2::new(w, 44.0)).clicked() {
                    self.ai.tab = t;
                }
            }
        });
        ui.add_space(4.0);
    }

    pub(crate) fn ai_panel(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().id_salt("ai").auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(4.0);
            if self.loaded.is_some() {
                self.card_shots(ui);
                ui.add_space(10.0);
                self.card_style(ui);
                ui.add_space(10.0);
                self.card_link(ui);
                ui.add_space(10.0);
                self.card_download(ui);
            } else {
                self.card_download(ui);
                ui.add_space(10.0);
                self.card_link(ui);
            }
            ui.add_space(12.0);
        });
    }

    fn card_download(&mut self, ui: &mut egui::Ui) {
        let busy = self.job.is_some();
        let (mut go, mut inst) = (false, false);
        ui::card(ui, |ui| {
            ui::card_header(ui, &self.grad, "↓", "Pobierz film", "YouTube i inne strony");
            let r = ui.add(egui::TextEdit::singleline(&mut self.ai.url).hint_text("https://www.youtube.com/watch?v=…").desired_width(ui.available_width()).margin(egui::Margin::symmetric(8, 6)));
            go = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.horizontal(|ui| {
                ui.label(RichText::new("Do").color(MUTED).size(12.5));
                egui::ComboBox::from_id_salt("ythd").width(80.0).selected_text(format!("{}p", self.ai.height)).show_ui(ui, |ui| {
                    for h in [2160, 1440, 1080, 720, 480] {
                        ui.selectable_value(&mut self.ai.height, h, format!("{h}p"));
                    }
                });
                if ui::ghost_button(ui, "Folder…", true).on_hover_text(self.ai.dir.display().to_string()).clicked() {
                    if let Some(d) = rfd::FileDialog::new().pick_folder() {
                        self.ai.dir = d;
                    }
                }
            });
            if self.ai.has_ytdlp {
                let w = ui.available_width();
                go |= ui::primary_button(ui, &self.grad, "Pobierz i otwórz", !busy && !self.ai.url.trim().is_empty(), Vec2::new(w, 36.0)).clicked();
            } else {
                go = false;
                ui.label(RichText::new("Potrzebny jest darmowy program yt-dlp. Pobiorę go z oficjalnej strony na GitHubie.").color(MUTED).size(11.5));
                inst = ui::ghost_button(ui, "↓  Pobierz yt-dlp", !busy).clicked();
            }
            ui.label(RichText::new("Pobieraj tylko filmy, do których masz prawa.").color(MUTED).size(11.0));
        });
        if go && !busy && !self.ai.url.trim().is_empty() {
            self.start_video_download();
        }
        if inst {
            self.start_ytdlp_install();
        }
    }

    fn card_style(&mut self, ui: &mut egui::Ui) {
        let Some(l) = self.loaded.as_mut() else { return };
        let before = l.project.clone();
        ui::card(ui, |ui| {
            ui::card_header(ui, &self.grad, "2", "Styl montażu", "AI trzyma się tych zasad i kolorów");
            let st = &mut l.project.ai_style;
            let tw = (ui.available_width() - 8.0) / 2.0;
            for row in styles::PRESETS.chunks(2) {
                ui.horizontal(|ui| {
                    for p in row {
                        let r = ui::tile(ui, &self.grad, p.name, p.sub, st.id == p.id, Vec2::new(tw, 46.0));
                        // Próbka kolorów w rogu kafelka.
                        for (i, c) in p.colors.iter().enumerate() {
                            let c0 = r.rect.right_top() + Vec2::new(-44.0 + 10.0 * i as f32, 16.0);
                            ui.painter().circle(c0, 4.0, ui::rgb(*c), egui::Stroke::new(1.0, Color32::from_white_alpha(50)));
                        }
                        let r = if p.rules.is_empty() { r } else { r.on_hover_text(p.rules) };
                        if r.clicked() && st.id != p.id {
                            *st = styles::AiStyle { custom: std::mem::take(&mut st.custom), ..styles::AiStyle::of(p.id) };
                        }
                    }
                });
            }
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                for (i, n) in ["Tło", "Główny", "Jasny", "Dodatek"].into_iter().enumerate() {
                    ui.vertical(|ui| {
                        ui.color_edit_button_srgba_unmultiplied(&mut st.colors[i]);
                        ui.label(RichText::new(n).size(11.0).color(MUTED));
                    });
                }
                if st.colors != styles::preset(&st.id).colors && ui::ghost_button(ui, "Przywróć", true).clicked() {
                    st.colors = styles::preset(&st.id).colors;
                }
            });
            let hint = if st.id == styles::CUSTOM { "Opisz swój styl: kolory, kroje, ruch, przejścia…" } else { "Dodatkowe zasady (opcjonalnie)" };
            ui.add(egui::TextEdit::multiline(&mut st.custom).id_salt("aistyl").hint_text(hint).desired_rows(if st.id == styles::CUSTOM { 4 } else { 1 }).desired_width(ui.available_width()).margin(egui::Margin::symmetric(8, 6)));
        });
        if l.project.ai_style.id != before.ai_style.id {
            push_undo(&mut self.undo, &mut self.redo, before);
        }
    }

    fn card_shots(&mut self, ui: &mut egui::Ui) {
        let marked = self.marked();
        let clip_range = self.tlv.selected.and_then(|i| self.loaded.as_ref()?.project.clips.get(i).map(|c| (c.src0, c.src1)));
        let (mut seek, mut status, mut remove, mut add) = (None::<f64>, None::<(String, bool)>, None::<u64>, false);
        let mut mark = None;
        let mut edit = None::<u64>;
        let busy = self.job.is_some();
        let Some(l) = self.loaded.as_mut() else { return };
        let before = l.project.clone();
        let mut undo = false;
        ui::card(ui, |ui| {
            ui::card_header(ui, &self.grad, "1", "Fragmenty", "Zaznacz kawałek i opisz scenę");
            ui.horizontal(|ui| {
                let lab = |n: &str, t: Option<f64>| format!("{n}  {}", t.map_or("—".into(), fmt_time));
                if ui::ghost_button(ui, &lab("Początek", self.ai.mark_in), true).on_hover_text("Ustaw w miejscu głowicy  I").clicked() {
                    mark = Some(false);
                }
                if ui::ghost_button(ui, &lab("Koniec", self.ai.mark_out), true).on_hover_text("Ustaw w miejscu głowicy  O").clicked() {
                    mark = Some(true);
                }
            });
            if let Some((a, b)) = clip_range {
                if ui::ghost_button(ui, "Weź zaznaczony klip z osi czasu", true).clicked() {
                    (self.ai.mark_in, self.ai.mark_out) = (Some(a), Some(b));
                }
            }
            ui.add(egui::TextEdit::multiline(&mut self.ai.desc).id_salt("nowyopis").hint_text("Opis sceny, np. „stajenka z gwiazdą, postać macha z prawej, słowa wskakują w rytm”").desired_rows(3).desired_width(ui.available_width()).margin(egui::Margin::symmetric(8, 6)));
            let w = ui.available_width();
            let label = marked.map_or("Dodaj fragment".into(), |(a, b)| format!("Dodaj fragment  ·  {:.1} s", b - a));
            add = ui::primary_button(ui, &self.grad, &label, marked.is_some(), Vec2::new(w, 36.0)).clicked();
            if marked.is_none() {
                ui.label(RichText::new("Ustaw głowicę i naciśnij I (początek), potem O (koniec).").color(MUTED).size(11.5));
            }

            let vinfo = (l.info.width, l.info.height);
            let style = l.project.ai_style.clone();
            let video = l.info.path.clone();
            for s in &mut l.project.shots {
                ui.add_space(4.0);
                let sel = self.ai.selected == Some(s.id);
                let (name, col) = status_look(s.status);
                egui::Frame::new().fill(CARD_HI).corner_radius(10).inner_margin(egui::Margin::same(10)).stroke(egui::Stroke::new(1.0, if sel { ACCENT2 } else { Color32::TRANSPARENT })).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.push_id(s.id, |ui| {
                        ui.horizontal(|ui| {
                            let t = RichText::new(format!("{}.  {} – {}", s.id, fmt_time(s.src0), fmt_time(s.src1))).strong().size(13.0).color(TEXT);
                            if ui.add(egui::Button::new(t).fill(Color32::TRANSPARENT).stroke(egui::Stroke::NONE)).on_hover_text("Przejdź do fragmentu").clicked() {
                                seek = Some(s.src0);
                                self.ai.selected = if sel { None } else { Some(s.id) };
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui::pill(ui, name, col.gamma_multiply(0.2), col));
                        });
                        if !sel {
                            let d = if s.desc.trim().is_empty() { "bez opisu" } else { s.desc.trim() };
                            if ui.add(egui::Label::new(RichText::new(d).color(MUTED).size(12.0)).truncate().sense(egui::Sense::click())).on_hover_text("Rozwiń").clicked() {
                                self.ai.selected = Some(s.id);
                            }
                        }
                        // Edycja napisów widoczna zawsze, także na zwiniętym fragmencie.
                        let scene = crate::edytor::scene_dir(&video, s).is_some();
                        if scene || sel {
                            let w = ui.available_width();
                            let (name, tip) = if scene { ("Edytuj napisy na obrazie", "Otwiera scenę w przeglądarce: popraw słowa, czasy i kolory, a potem zapisz do filmu") } else { ("Zrób scenę ze słów i edytuj", "Tworzy animowane napisy w wybranym stylu, bez AI") };
                            if ui::primary_button(ui, &self.grad, name, !busy, Vec2::new(w, 34.0)).on_hover_text(tip).clicked() {
                                edit = Some(s.id);
                            }
                            ui.add_space(4.0);
                        }
                        if sel {
                            ui.add(egui::TextEdit::multiline(&mut s.desc).id_salt("opis").desired_rows(3).desired_width(ui.available_width()).margin(egui::Margin::symmetric(8, 6)));
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Styl").color(MUTED).size(12.5));
                                let cur = s.style.as_deref().map_or("jak w projekcie", |i| styles::preset(i).name);
                                egui::ComboBox::from_id_salt("styl").selected_text(cur).show_ui(ui, |ui| {
                                    undo |= ui.selectable_value(&mut s.style, None, "jak w projekcie").changed();
                                    for p in styles::PRESETS {
                                        undo |= ui.selectable_value(&mut s.style, Some(p.id.into()), p.name).changed();
                                    }
                                });
                            });
                            let mut drop_ref = None;
                            for (i, r) in s.refs.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    ui.add(egui::Label::new(RichText::new(crate::app::file_name(r)).size(12.0)).truncate());
                                    if ui.small_button("✕").clicked() {
                                        drop_ref = Some(i);
                                    }
                                });
                            }
                            if let Some(i) = drop_ref {
                                s.refs.remove(i);
                                undo = true;
                            }
                            ui.horizontal(|ui| {
                                if ui::ghost_button(ui, "+ Grafiki…", true).on_hover_text("Postać, logo, zdjęcia do użycia w scenie").clicked() {
                                    if let Some(f) = rfd::FileDialog::new().add_filter("Obraz", &["png", "jpg", "jpeg", "webp", "svg"]).pick_files() {
                                        s.refs.extend(f);
                                        undo = true;
                                    }
                                }
                                if ui::ghost_button(ui, "Gotowy klip…", true).on_hover_text("Podłącz własny MP4 zamiast obrazu fragmentu").clicked() {
                                    if let Some(f) = rfd::FileDialog::new().add_filter("Wideo", &["mp4", "mov", "m4v"]).pick_file() {
                                        match media::probe(&f) {
                                            Ok(i) if i.has_video => {
                                                s.clip = Some(f);
                                                s.status = ShotStatus::Ready;
                                                undo = true;
                                                if i.width * vinfo.1 != i.height * vinfo.0 {
                                                    status = Some(("Klip ma inne proporcje niż film i zostanie przycięty.".into(), false));
                                                }
                                            }
                                            _ => status = Some(("Tego klipu nie da się odczytać (potrzebny MP4/MOV z H.264 lub HEVC).".into(), true)),
                                        }
                                    }
                                }
                            });
                            if s.clip.is_some() {
                                undo |= ui::toggle_row(ui, "Pokazuj klip w filmie", &mut s.on);
                                undo |= ui::toggle_row(ui, "Ukryj napisy we fragmencie", &mut s.hide_captions);
                                let mut ov = s.mode == ShotMode::Overlay;
                                if ui::toggle_row(ui, "Nakładka (usuń zielone tło)", &mut ov) {
                                    s.mode = if ov { ShotMode::Overlay } else { ShotMode::Replace };
                                    undo = true;
                                }
                                if ui::ghost_button(ui, "Do poprawy", s.status == ShotStatus::Ready).on_hover_text("Zmień opis i oddaj fragment AI jeszcze raz").clicked() {
                                    s.status = ShotStatus::NeedsFix;
                                    undo = true;
                                }
                            }
                            ui.horizontal(|ui| {
                                if ui::ghost_button(ui, "Kopiuj polecenie dla AI", true).clicked() {
                                    ui.ctx().copy_text(mcp::shot_prompt(&l.info.path, s, &style.for_shot(s.style.as_deref())));
                                    status = Some(("Skopiowano polecenie. Wklej je w Claude lub innym AI połączonym z programem.".into(), false));
                                }
                                if ui::ghost_button(ui, "Usuń", true).clicked() {
                                    remove = Some(s.id);
                                }
                            });
                        }
                        if !s.note.trim().is_empty() {
                            ui.label(RichText::new(format!("AI: {}", s.note.trim())).size(12.0).color(Color32::from_rgb(200, 190, 240)));
                        }
                    });
                });
            }
        });
        if add {
            if let Some((a, b)) = marked {
                match l.project.add_shot(l.info.duration, a, b, self.ai.desc.trim()) {
                    Ok(id) => {
                        self.ai.selected = Some(id);
                        self.ai.desc.clear();
                        (self.ai.mark_in, self.ai.mark_out) = (None, None);
                        undo = true;
                    }
                    Err(e) => status = Some((e.to_string(), true)),
                }
            }
        }
        if let Some(id) = remove {
            l.project.shots.retain(|s| s.id != id);
            self.ai.selected = None;
            undo = true;
        }
        if undo {
            push_undo(&mut self.undo, &mut self.redo, before);
            self.dirty = true;
        }
        if let Some(id) = edit {
            self.open_editor(ui.ctx(), id);
        }
        if let Some(e) = mark {
            self.mark(e);
        }
        if let Some(t) = seek {
            self.seek_src(t);
        }
        if let Some((s, e)) = status {
            self.status = s;
            self.status_error = e;
        }
    }

    fn card_link(&mut self, ui: &mut egui::Ui) {
        ui::card(ui, |ui| {
            ui::card_header(ui, &self.grad, "AI", "Połącz z Claude i innymi", "Serwer MCP wbudowany w program");
            if ui::toggle_row(ui, "Połączenie z AI", &mut self.ai.link) && self.ai.link {
                self.ai.mtime = None;
            }
            ui.label(RichText::new("Włączone: projekt zapisuje się sam obok filmu, a zmiany od AI od razu widać w oknie.").color(MUTED).size(11.5));
            let exe = std::env::current_exe().unwrap_or_else(|_| "transcribvision".into());
            let mut say = None;
            if ui::ghost_button(ui, "Kopiuj komendę dla Claude Code", true).on_hover_text("Wklej w terminalu, raz").clicked() {
                ui.ctx().copy_text(format!("claude mcp add --scope user transcribvision -- \"{}\" mcp", exe.display()));
                say = Some("Skopiowano. Wklej komendę w terminalu i uruchom Claude Code od nowa.");
            }
            if ui::ghost_button(ui, "Kopiuj konfigurację JSON", true).on_hover_text("Claude Desktop, Cursor i inne programy z MCP").clicked() {
                let v = serde_json::json!({"mcpServers": {"transcribvision": {"command": exe, "args": ["mcp"]}}});
                ui.ctx().copy_text(serde_json::to_string_pretty(&v).unwrap_or_default());
                say = Some("Skopiowano. Wklej do pliku konfiguracji MCP w swoim programie AI i uruchom go od nowa.");
            }
            if ui::ghost_button(ui, "Kopiuj polecenie „zrób fragmenty”", true).clicked() {
                ui.ctx().copy_text(mcp::PROMPT.to_string());
                say = Some("Skopiowano polecenie dla AI.");
            }
            if ui::ghost_button(ui, "Kopiuj instrukcję montażu", true).on_hover_text("Dla AI bez MCP").clicked() {
                ui.ctx().copy_text(mcp::INSTRUCTIONS.to_string());
                say = Some("Skopiowano instrukcję.");
            }
            if let Some(s) = say {
                self.status = s.into();
                self.status_error = false;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_keeps_both_sides() {
        let base = Project::new("x.mp4".into());
        let snap = link::snapshot(&base);
        let (mut mine, mut theirs) = (base.clone(), base.clone());
        mine.style.max_words = 7;
        mine.language = "en".into();
        theirs.add_shot(10.0, 1.0, 2.0, "ai").unwrap();
        theirs.language = "de".into();
        let m = merge(&snap, &mine, &theirs).unwrap();
        assert_eq!((m.style.max_words, m.shots.len(), m.language.as_str()), (7, 1, "en"));
    }
}
