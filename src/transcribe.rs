//! Rozpoznawanie mowy: whisper.cpp przez whisper-rs (GPU: Metal na Macu, Vulkan/CUDA na Windows),
//! słowa z czasami, potem dociągnięcie granic słów do rzeczywistego dźwięku.
//! Drugi silnik, tinyasr, jest w `tiny.rs`; wybiera się go jak model.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use whisper_rs::{DtwMode, DtwModelPreset, DtwParameters, FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

use whisper_rs_sys as sys;

use crate::project::Word;

pub struct ModelInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub mb: u32,
}

/// Modele ggml z huggingface.co/ggerganov/whisper.cpp.
pub const MODELS: &[ModelInfo] = &[
    ModelInfo { id: "large-v3-turbo-q5_0", label: "large-v3-turbo q5 (polecany, dobry polski)", mb: 547 },
    ModelInfo { id: "large-v3-turbo", label: "large-v3-turbo (pełny)", mb: 1620 },
    ModelInfo { id: "medium", label: "medium", mb: 1530 },
    ModelInfo { id: "small", label: "small", mb: 488 },
    ModelInfo { id: "base", label: "base (szybki, słabszy)", mb: 148 },
    ModelInfo { id: "tiny", label: "tiny (najmniejszy Whisper)", mb: 78 },
    ModelInfo { id: crate::tiny::ID, label: "tinyasr (najszybszy, 75 języków)", mb: 36 },
];

pub const LANGUAGES: &[(&str, &str)] = &[
    ("auto", "Wykryj automatycznie"),
    ("pl", "Polski"),
    ("en", "Angielski"),
    ("de", "Niemiecki"),
    ("uk", "Ukraiński"),
    ("es", "Hiszpański"),
    ("fr", "Francuski"),
    ("it", "Włoski"),
    ("ru", "Rosyjski"),
    ("ja", "Japoński"),
];

pub fn models_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(std::env::temp_dir).join("TranscribVision").join("models")
}

pub fn model_path(id: &str) -> PathBuf {
    if id == crate::tiny::ID {
        return crate::tiny::dir();
    }
    models_dir().join(format!("ggml-{id}.bin"))
}

/// Czy da się transkrybować w tym języku (tinyasr ma osobny plik na grupę języków).
pub fn model_installed(id: &str, lang: &str) -> bool {
    if id == crate::tiny::ID {
        return crate::tiny::missing_mb(lang) == 0;
    }
    model_path(id).metadata().map(|m| m.len() > 1_000_000).unwrap_or(false)
}

/// Ile MB zostało do pobrania dla modelu i języka.
pub fn download_mb(id: &str, lang: &str) -> u32 {
    if id == crate::tiny::ID {
        return crate::tiny::missing_mb(lang);
    }
    MODELS.iter().find(|m| m.id == id).map_or(0, |m| m.mb)
}

/// Pobierz model (z postępem 0..1). Plik pojawia się dopiero po pełnym pobraniu.
pub fn download_model(id: &str, lang: &str, progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<()> {
    if id == crate::tiny::ID {
        return crate::tiny::download(lang, progress, cancel);
    }
    let dest = model_path(id);
    let part = dest.with_extension("part");
    fetch(&format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-{id}.bin"), &part, progress, cancel)?;
    std::fs::rename(&part, &dest)?;
    Ok(())
}

/// Pobierz adres do pliku; przerwane pobieranie usuwa plik.
pub(crate) fn fetch(url: &str, part: &Path, progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<()> {
    use std::io::{Read, Write};
    if let Some(d) = part.parent() {
        std::fs::create_dir_all(d)?;
    }
    let resp = ureq::get(url).call().map_err(|e| anyhow!("pobieranie {url}: {e}"))?;
    let total: u64 = resp.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut body = resp.into_body();
    let mut reader = body.as_reader();
    let mut file = std::fs::File::create(part)?;
    let mut buf = vec![0u8; 1 << 16];
    let mut done = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(file);
            let _ = std::fs::remove_file(part);
            bail!("przerwano");
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        done += n as u64;
        if total > 0 {
            progress(done as f32 / total as f32);
        }
    }
    file.flush()?;
    Ok(())
}

pub struct Options {
    pub language: String,
    pub translate: bool,
    pub beam: bool,
    /// Podpowiedź: nazwy własne i trudne słowa (Whisper: initial prompt, tinyasr: frazy rozdzielone przecinkami).
    pub prompt: String,
    /// Na czym liczyć (tylko Whisper; tinyasr zawsze liczy na procesorze).
    pub device: Device,
    /// Czy wolno dociągnąć brakujący model języka (tinyasr przy wykrywaniu języka).
    pub fetch: bool,
}

/// Urządzenie dla whisper.cpp.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Device {
    /// Pierwsza karta graficzna, a gdy jej brak lub zawiedzie — procesor.
    #[default]
    Auto,
    /// Karta graficzna o tym numerze (kolejność jak w [`gpus`]).
    Gpu(usize),
    Cpu,
}

/// Z jaką obsługą GPU zbudowano program.
pub const GPU_BACKEND: &str = if cfg!(target_os = "macos") {
    "Metal"
} else if cfg!(feature = "cuda") {
    "CUDA"
} else if cfg!(feature = "vulkan") {
    "Vulkan"
} else {
    ""
};

/// Wycisz logi whisper.cpp (tryb MCP).
pub fn quiet_logs() {
    whisper_rs::install_logging_hooks();
}

/// Karty graficzne widoczne dla whisper.cpp (nazwy w kolejności numerów `gpu_device`).
pub fn gpus() -> Vec<String> {
    if std::env::var_os("TV_DEBUG").is_none() {
        whisper_rs::install_logging_hooks();
    }
    let mut out = Vec::new();
    // SAFETY: rejestr ggml jest statyczny; zwracane napisy żyją do końca programu.
    unsafe {
        for i in 0..sys::ggml_backend_dev_count() {
            let dev = sys::ggml_backend_dev_get(i);
            let t = sys::ggml_backend_dev_type(dev);
            if t != sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_GPU && t != sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_IGPU {
                continue;
            }
            let txt = |p: *const std::os::raw::c_char| if p.is_null() { String::new() } else { std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned() };
            let desc = txt(sys::ggml_backend_dev_description(dev));
            out.push(if desc.is_empty() { txt(sys::ggml_backend_dev_name(dev)) } else { desc });
        }
    }
    out
}

/// Ile wątków procesora dać whisper.cpp: wszystkie rdzenie na CPU, kilka przy GPU
/// (wtedy procesor tylko podaje dane, a za dużo wątków przeszkadza).
pub fn threads(gpu: bool) -> i32 {
    let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    (if gpu { n.min(4) } else { n.min(16) }) as i32
}

/// Postęp: (ułamek 0..1 całej transkrypcji, etap, szczegół). Pusty szczegół = bez zmiany.
pub type Report = Arc<dyn Fn(f32, &str, &str) + Send + Sync>;

pub const STAGE_MODEL: &str = "Wczytywanie modelu";
pub const STAGE_SPEECH: &str = "Rozpoznawanie mowy";
pub const STAGE_ALIGN: &str = "Dopasowanie słów";

/// Wynik transkrypcji z informacją, na czym liczono.
pub struct Transcript {
    pub words: Vec<Word>,
    /// Np. „GPU: NVIDIA GeForce RTX 3060 (Vulkan)” albo „CPU, 12 wątków”.
    pub device: String,
    pub seconds: f64,
}

/// Transkrypcja mono 16 kHz na wybranym urządzeniu; gdy GPU zawiedzie (np. brak sterownika
/// albo pamięci), w trybie Auto powtarza na CPU.
pub fn transcribe(audio: &[f32], model: &Path, opts: &Options, progress: Report, cancel: Arc<AtomicBool>) -> Result<Transcript> {
    if model == crate::tiny::dir() {
        return crate::tiny::transcribe(audio, opts, progress, cancel);
    }
    let t0 = std::time::Instant::now();
    let gpus = if GPU_BACKEND.is_empty() || std::env::var_os("TV_CPU").is_some() { Vec::new() } else { gpus() };
    let gpu = match opts.device {
        Device::Cpu => None,
        Device::Auto => (!gpus.is_empty()).then_some(0),
        Device::Gpu(i) => Some(i.min(gpus.len().saturating_sub(1))).filter(|_| !gpus.is_empty()),
    };
    let cpu_name = || format!("CPU, {} wątków", threads(false));
    let (words, device) = match gpu {
        Some(i) => {
            let name = format!("GPU: {} ({GPU_BACKEND})", gpus[i]);
            progress(0.0, STAGE_MODEL, &name);
            match transcribe_on(audio, model, opts, progress.clone(), cancel.clone(), Some(i)) {
                Ok(w) => (w, name),
                Err(e) if opts.device == Device::Auto && !cancel.load(Ordering::Relaxed) => {
                    eprintln!("GPU zawiodło ({e}), ponawiam na CPU");
                    progress(0.0, STAGE_MODEL, &format!("GPU zawiodło, liczę na procesorze ({})", cpu_name()));
                    (transcribe_on(audio, model, opts, progress, cancel, None)?, cpu_name())
                }
                Err(e) => return Err(e),
            }
        }
        None => {
            progress(0.0, STAGE_MODEL, &cpu_name());
            (transcribe_on(audio, model, opts, progress, cancel, None)?, cpu_name())
        }
    };
    Ok(Transcript { words, device, seconds: t0.elapsed().as_secs_f64() })
}

fn transcribe_on(audio: &[f32], model: &Path, opts: &Options, progress: Report, cancel: Arc<AtomicBool>, gpu: Option<usize>) -> Result<Vec<Word>> {
    if std::env::var_os("TV_DEBUG").is_none() {
        whisper_rs::install_logging_hooks();
    }
    let mut cp = WhisperContextParameters::default();
    cp.use_gpu(gpu.is_some());
    cp.gpu_device(gpu.unwrap_or(0) as i32);
    // DTW: dokładne czasy słów z wyrównania uwagi (dobrane do modelu po nazwie pliku).
    if let Some(preset) = dtw_preset(model) {
        cp.dtw_parameters(DtwParameters { mode: DtwMode::ModelPreset { model_preset: preset }, ..Default::default() });
    }
    let ctx = WhisperContext::new_with_params(model.to_str().context("ścieżka modelu")?, cp).map_err(|e| anyhow!("wczytanie modelu: {e:?}"))?;
    let mut state = ctx.create_state().map_err(|e| anyhow!("{e:?}"))?;
    progress(0.03, STAGE_SPEECH, "pierwszy fragment (do 30 s)…");

    let strategy = if opts.beam { SamplingStrategy::BeamSearch { beam_size: 5, patience: -1.0 } } else { SamplingStrategy::Greedy { best_of: 1 } };
    let mut p = FullParams::new(strategy);
    let lang = if opts.language == "auto" { None } else { Some(opts.language.as_str()) };
    p.set_language(lang);
    p.set_translate(opts.translate);
    if !opts.prompt.trim().is_empty() {
        p.set_initial_prompt(opts.prompt.trim());
    }
    p.set_token_timestamps(true);
    p.set_split_on_word(true);
    p.set_max_len(1);
    p.set_print_progress(false);
    p.set_print_realtime(false);
    p.set_print_special(false);
    p.set_print_timestamps(false);
    p.set_suppress_blank(true);
    p.set_n_threads(threads(gpu.is_some()));
    // Postęp na żywo: koniec ostatniego rozpoznanego fragmentu względem długości nagrania
    // i kilka ostatnich słów. Własne callbacki C (bez przecieków `*_safe` z whisper-rs).
    let live = Live { report: progress.clone(), total: audio.len() as f64 / 16_000.0, recent: Mutex::new(String::new()), next: std::sync::atomic::AtomicI32::new(0), best: std::sync::atomic::AtomicU32::new(0) };
    unsafe extern "C" fn on_segment(_: *mut sys::whisper_context, st: *mut sys::whisper_state, _n_new: i32, ud: *mut std::ffi::c_void) {
        // SAFETY: `ud` wskazuje na `live`, który żyje do końca `state.full`; `st` jest ważny w callbacku.
        unsafe { pump(&*(ud as *const Live), st, None) }
    }
    unsafe extern "C" fn on_progress(_: *mut sys::whisper_context, st: *mut sys::whisper_state, pct: i32, ud: *mut std::ffi::c_void) {
        // SAFETY: jak wyżej.
        unsafe { pump(&*(ud as *const Live), st, Some(pct as f32 / 100.0)) }
    }
    let ud = &live as *const Live as *mut std::ffi::c_void;
    // SAFETY: `live` żyje dłużej niż `state.full`, callbacki tylko czytają (tekst pod Mutexem).
    unsafe {
        p.set_new_segment_callback(Some(on_segment));
        p.set_new_segment_callback_user_data(ud);
        p.set_progress_callback(Some(on_progress));
        p.set_progress_callback_user_data(ud);
    }
    // Własne przerywanie: `set_abort_callback_safe` z whisper-rs 0.16 ma błąd (trampolina czyta
    // `Box<Box<dyn FnMut>>` jako `F` i zwraca losową wartość, przez co koder „przerywa się” sam).
    unsafe extern "C" fn abort_cb(user_data: *mut std::ffi::c_void) -> bool {
        // SAFETY: wskaźnik na AtomicBool z Arc `cancel`, który żyje dłużej niż wywołanie `full`.
        unsafe { (*(user_data as *const AtomicBool)).load(Ordering::Relaxed) }
    }
    // SAFETY: `cancel` jest trzymany do końca funkcji, a `abort_cb` tylko odczytuje AtomicBool.
    unsafe {
        p.set_abort_callback(Some(abort_cb));
        p.set_abort_callback_user_data(Arc::as_ptr(&cancel) as *mut std::ffi::c_void);
    }

    state.full(p, audio).map_err(|e| if cancel.load(Ordering::Relaxed) { anyhow!("przerwano") } else { anyhow!("whisper: {e:?}") })?;

    progress(0.92, STAGE_ALIGN, "czasy słów z DTW i głośności");
    let eot = ctx.token_eot();
    let mut words: Vec<Word> = Vec::new();
    for seg in state.as_iter() {
        let raw = seg.to_str_lossy().map(|s| s.into_owned()).unwrap_or_default();
        if raw.trim().is_empty() || raw.contains("[_") {
            continue;
        }
        let mut t0 = seg.start_timestamp() as f64 / 100.0;
        let t1 = seg.end_timestamp() as f64 / 100.0;
        // Początek słowa z DTW (pierwszy token tekstu), jeśli dostępny.
        let dtw = (0..seg.n_tokens()).filter_map(|i| seg.get_token(i)).map(|t| t.token_data()).find(|d| d.id < eot && d.t_dtw >= 0).map(|d| d.t_dtw as f64 / 100.0);
        if let Some(d) = dtw {
            t0 = d;
        }
        let text = raw.trim().to_string();
        let joins = !raw.starts_with(' ') || text.chars().all(|c| c.is_ascii_punctuation() || "…„”«»".contains(c));
        match words.last_mut() {
            Some(prev) if joins => {
                prev.text.push_str(&text);
                prev.end = prev.end.max(t1);
            }
            _ => words.push(Word { text, start: t0, end: t1.max(t0 + 0.02), speaker: 0, cut: false, prob: 1.0 - seg.no_speech_probability() }),
        }
    }
    words.retain(|w| !w.text.trim().is_empty());
    if dtw_preset(model).is_some() {
        // DTW daje początki słów; koniec = początek następnego (ciszę przytnie refine_bounds).
        for i in 0..words.len() {
            let next = words.get(i + 1).map(|n| n.start);
            let w = &mut words[i];
            w.end = match next {
                Some(n) if n > w.start + 0.02 => n,
                _ => w.end.max(w.start + 0.25),
            };
        }
    }
    refine_bounds(&mut words, audio, 16_000);
    progress(1.0, STAGE_ALIGN, "");
    Ok(words)
}

/// Energia (RMS) w ramkach 10 ms.
pub fn rms_frames(audio: &[f32], rate: u32) -> Vec<f32> {
    let hop = (rate / 100) as usize;
    audio.chunks(hop).map(|c| (c.iter().map(|s| s * s).sum::<f32>() / c.len() as f32).sqrt()).collect()
}

/// Próg głośności mowy dla niepustych ramek RMS.
pub fn loud_threshold(rms: &[f32]) -> f32 {
    let mut sorted = rms.to_vec();
    sorted.sort_by(f32::total_cmp);
    let floor = sorted[sorted.len() / 10];
    let peak = sorted[sorted.len() * 98 / 100].max(1e-6);
    (floor * 3.0).max(peak * 0.04)
}

/// Zwęża słowa do fragmentów z dźwiękiem: Whisper często „rozciąga” słowo na ciszę po nim,
/// przez co pauzy wyglądają na krótsze, niż są.
pub fn refine_bounds(words: &mut [Word], audio: &[f32], rate: u32) {
    let rms = rms_frames(audio, rate);
    if rms.is_empty() {
        return;
    }
    let thr = loud_threshold(&rms);
    let fr = |t: f64| ((t * 100.0) as usize).min(rms.len() - 1);
    for w in words.iter_mut() {
        let (mut a, mut b) = (fr(w.start), fr(w.end));
        if b <= a {
            continue;
        }
        // Słowo bez żadnego dźwięku zostaw w spokoju.
        if !rms[a..=b].iter().any(|&r| r > thr) {
            continue;
        }
        while a < b && rms[a] < thr {
            a += 1;
        }
        // Cisza ≥ 0.2 s w środku słowa: słowo kończy się przed nią (DTW daje tylko początki,
        // więc koniec słowa przed pauzą sięga do początku następnego).
        let mut run = 0;
        for f in a..=b {
            if rms[f] < thr {
                run += 1;
                if run >= 20 {
                    b = f - run;
                    break;
                }
            } else {
                run = 0;
            }
        }
        while b > a && rms[b] < thr {
            b -= 1;
        }
        // Margines 30 ms, żeby nie ucinać spółgłosek.
        let ns = (a as f64 / 100.0 - 0.03).max(w.start);
        let ne = ((b + 1) as f64 / 100.0 + 0.03).min(w.end);
        if ne - ns >= 0.06 {
            w.start = ns;
            w.end = ne;
        }
    }
    // Spóźniony początek (mowa trwa już przed nim): cofnij do początku dźwięku, najwyżej 0.3 s
    // i nie przed koniec poprzedniego słowa.
    for i in 0..words.len() {
        let prev_end = if i > 0 { words[i - 1].end } else { 0.0 };
        let from = fr(words[i].start + 0.03);
        let limit = from.saturating_sub(30);
        // Przeskakuj krótkie przerwy w słowie (zwarcia spółgłosek) do 80 ms.
        let (mut j, mut first, mut gap) = (from, from, 0);
        while j > limit && j > 0 && (j - 1) as f64 / 100.0 > prev_end {
            j -= 1;
            if rms[j] >= thr {
                first = j;
                gap = 0;
            } else {
                gap += 1;
                if gap > 8 {
                    break;
                }
            }
        }
        let ns = (first as f64 / 100.0 - 0.03).max(prev_end);
        if ns < words[i].start {
            words[i].start = ns;
        }
    }
}

fn dtw_preset(model: &Path) -> Option<DtwModelPreset> {
    let name = model.file_stem()?.to_str()?.to_ascii_lowercase();
    let name = name.trim_start_matches("ggml-");
    let base = name.split(['-', '_', '.']).collect::<Vec<_>>();
    Some(match () {
        _ if name.starts_with("large-v3-turbo") => DtwModelPreset::LargeV3Turbo,
        _ if name.starts_with("large-v3") => DtwModelPreset::LargeV3,
        _ if name.starts_with("large-v2") => DtwModelPreset::LargeV2,
        _ if name.starts_with("large-v1") || name == "large" => DtwModelPreset::LargeV1,
        _ if base.first() == Some(&"medium") => if name.contains(".en") { DtwModelPreset::MediumEn } else { DtwModelPreset::Medium },
        _ if base.first() == Some(&"small") => if name.contains(".en") { DtwModelPreset::SmallEn } else { DtwModelPreset::Small },
        _ if base.first() == Some(&"base") => if name.contains(".en") { DtwModelPreset::BaseEn } else { DtwModelPreset::Base },
        _ if base.first() == Some(&"tiny") => if name.contains(".en") { DtwModelPreset::TinyEn } else { DtwModelPreset::Tiny },
        _ => return None,
    })
}

struct Live {
    report: Report,
    total: f64,
    recent: Mutex<String>,
    /// Ile fragmentów już pokazano.
    next: std::sync::atomic::AtomicI32,
    /// Największy dotąd postęp (bity f32; dodatnie f32 porównują się jak u32).
    best: std::sync::atomic::AtomicU32,
}

pub(crate) fn clock(t: f64) -> String {
    let t = t.max(0.0) as u64;
    format!("{}:{:02}", t / 60, t % 60)
}

/// Pokaż nowe fragmenty (czas i ostatnie słowa) i postęp, który nigdy się nie cofa.
///
/// # Safety
/// `st` musi być ważnym stanem whisper.cpp w trakcie `whisper_full`.
unsafe fn pump(live: &Live, st: *mut sys::whisper_state, pct: Option<f32>) {
    // `n_new` przy podziale na słowa bywa niespójne — liczymy przetworzone fragmenty sami.
    let n = unsafe { sys::whisper_full_n_segments_from_state(st) };
    let from = live.next.swap(n, Ordering::Relaxed).min(n);
    let mut recent = live.recent.lock().unwrap_or_else(|e| e.into_inner());
    let mut t1 = None;
    for i in from..n {
        // SAFETY: indeks w zakresie 0..n segmentów stanu.
        unsafe {
            t1 = Some(sys::whisper_full_get_segment_t1_from_state(st, i) as f64 / 100.0);
            let p = sys::whisper_full_get_segment_text_from_state(st, i);
            if !p.is_null() {
                let t = std::ffi::CStr::from_ptr(p).to_string_lossy();
                if !t.contains("[_") {
                    recent.push_str(&t);
                }
            }
        }
    }
    // Zostaw końcówkę (~48 znaków) do podglądu.
    let cs: Vec<char> = recent.chars().collect();
    if cs.len() > 48 {
        *recent = cs[cs.len() - 48..].iter().collect();
    }
    let mut frac = pct.unwrap_or(0.0);
    if let Some(t) = t1 {
        frac = frac.max((t / live.total.max(0.01)).clamp(0.0, 1.0) as f32);
    }
    let frac = f32::from_bits(live.best.fetch_max(frac.to_bits(), Ordering::Relaxed)).max(frac);
    let detail = match t1 {
        Some(t) => format!("{} / {}  ·  „…{}”", clock(t.min(live.total)), clock(live.total), recent.trim()),
        None => String::new(),
    };
    (live.report)(0.03 + 0.87 * frac, STAGE_SPEECH, &detail);
}
