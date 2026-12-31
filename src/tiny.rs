//! Drugi silnik rozpoznawania mowy: tinyasr (vendor/tinyasr, Apache-2.0). Czysty Rust, liczy na
//! procesorze, 30–40 MB na grupę języków. Nie tłumaczy; do tego służy Whisper.

use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};

use crate::project::Word;
use crate::transcribe::{self, Options, Report, STAGE_ALIGN, STAGE_MODEL, STAGE_SPEECH, Transcript};

/// Id na liście modeli.
pub const ID: &str = "tinyasr";
/// Rewizja repozytorium modeli, z której pochodzą sumy kontrolne.
const REV: &str = "0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239";
/// Więcej wątków nie przyspiesza (zmierzone na M5: 8 wolniejsze niż 4).
const THREADS: usize = 4;

struct Pack {
    file: &'static str,
    /// Rozmiar pobierania (.gz).
    mb: u32,
    /// SHA-256 pliku .gz.
    sha: &'static str,
}

/// Potrzebne zawsze: wykrywanie mowy (Silero VAD) i języka.
const BASE: &[Pack] = &[
    Pack { file: "silero_vad.onnx", mb: 2, sha: "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13" },
    Pack { file: "tinylid.bin", mb: 4, sha: "40237963d6012b31ac8a62a3efe887f0a1a1a07ed6dd99bf0b3e48b739029876" },
];

const PACKS: &[Pack] = &[
    Pack { file: "am.tzf", mb: 37, sha: "51a75b6df8bdc1b1d220015c5a9849499dfe63b8e1c59b7e9d4fa5777f6bb827" },
    Pack { file: "ar.tzf", mb: 31, sha: "ab77dcb6a17fd2b4b0d0ecf1534f6b1147ab28dbabcd6e5a4c4340bdd5eeb4e3" },
    Pack { file: "be.tzf", mb: 37, sha: "550c75a2e67f7d9a8f9a294a30d174ea3d4e6823035ce7905581f034c406f744" },
    Pack { file: "bg-sr-hr-bs-sl-mk.tzf", mb: 37, sha: "5a0818f88129b4ca15a6e5684901329a056661d9b8b8025d69ac8bb242d9d189" },
    Pack { file: "bn.tzf", mb: 36, sha: "acf676cdf33b97072f83224a5af7af105f1a4d86d7e448b6a4afc5d387cba791" },
    Pack { file: "el.tzf", mb: 36, sha: "d3f8672c1908d2bcc34c92ee33b32ea89deea0c0e94559b923d5b4a7f3cc2361" },
    Pack { file: "en-es-it-pt.tzf", mb: 32, sha: "7f2dcfcf16abd076769291aff538afa48ae08697c1ec69b90c7b9896f28b2e20" },
    Pack { file: "en-km.tzf", mb: 30, sha: "3c967ecf85208ef859f8610084df306b844f01a82f072aeda1413f960774d590" },
    Pack { file: "en-ru-uk.tzf", mb: 33, sha: "5215d4e6c90b9c119f1267862d83833ba5b6ea9c28c5df4ebefe4265e26f2f53" },
    Pack { file: "fa.tzf", mb: 36, sha: "88dce8f9af55e337f325834222808017fe5764a35e5a8ac52375b4779808e71f" },
    Pack { file: "fr-de.tzf", mb: 32, sha: "bad824503ae2250abab9004e36e863746e540209e01200a2294314e185a6b226" },
    Pack { file: "gu-bn-pa-si-or-as.tzf", mb: 38, sha: "5199fb8981ed019731d7baa1b078043607814b9c10ee76f0ef741a4583d9c83d" },
    Pack { file: "he.tzf", mb: 38, sha: "dcda824d137c690816796803af6dfccaab82beb3a1d9387e446803b12aa2d365" },
    Pack { file: "hi-mr-ur.tzf", mb: 32, sha: "e3e961db0dfb0fc7508b70015280a1e7aae97d5a458840ca08b7d475e59a94ed" },
    Pack { file: "hu-fi-et.tzf", mb: 38, sha: "1a9748a89206e1dd0d34111d36e9c26e6ce81118da9258287601adcaaebca353" },
    Pack { file: "id-ms.tzf", mb: 31, sha: "5f4dc3a9a59b4ffbac3dfcef3cbd487c1859cb3967f38c1400e7a85230ae7eac" },
    Pack { file: "ja.tzf", mb: 39, sha: "a45ae9ceefd835f445129186d305162ee40a2c7603b2c8bd762e4a51cbb303d7" },
    Pack { file: "ka-hy.tzf", mb: 37, sha: "28977ea8f4dae34968e1bc8f717dc8c34773fdbad97e5991c4fa369e22e5d73b" },
    Pack { file: "kk-ky.tzf", mb: 38, sha: "9af0bc3bb49824d7c5e02a9f81118b19d5d8984af75479a8ab18e8e0ccc7bd12" },
    Pack { file: "ko.tzf", mb: 38, sha: "90628502ceb88b0d06f7d47a0d01f2a2c5be7ff5df940050c8a58837396a24f0" },
    Pack { file: "ku.tzf", mb: 37, sha: "142e1985f19571e75761fecd7d40d27d67f6c21090e4245cdebbb28205b08ae8" },
    Pack { file: "lt-lv.tzf", mb: 37, sha: "908d833e27a77289c20ff114b9567e45836d33eb7b79af037df649906b7d6991" },
    Pack { file: "mn.tzf", mb: 37, sha: "4ad0c074a4996f2e7de27a96504b5967fb53dc218b1c701c7c7b34d87f50f295" },
    Pack { file: "my.tzf", mb: 36, sha: "d0deec7b8c745e5f66424c3b98e745d300b0c5f881372a040216dfcbdffda7ce" },
    Pack { file: "nl-sv-no-da-is-af.tzf", mb: 38, sha: "f3953e13b986071c11fc333ae6d9ca973fc0a67e9364fb5203e4ac7082e8d234" },
    Pack { file: "pl-cs-sk.tzf", mb: 32, sha: "66ecf9a7b787e9dc77e8b1eb56357e38f309101ea8c531825b34961f8da891fd" },
    Pack { file: "ro-sq.tzf", mb: 37, sha: "3ded1e7a2330cf38ebabbf1521d90f91ab6f3c32fbf01be009910fc190546d91" },
    Pack { file: "ta-te-kn-ml.tzf", mb: 39, sha: "650a602c38c3472f0edc7aed79419fa059dc1b8887dc2e49e2333503add04853" },
    Pack { file: "tg.tzf", mb: 37, sha: "362f72d70df36b7c7dfeb78b440165d2c3035468dcb39eed0997aa371ebe2f69" },
    Pack { file: "th-lo.tzf", mb: 37, sha: "0293cfe94a3a344c308365e348570427d6436f7bcc737da961d69eedc4c2b7d8" },
    Pack { file: "tk.tzf", mb: 37, sha: "17c8a03f92f6a80f3d20536fea81b685b8fe801f7b2226c767cf0f27fb27c967" },
    Pack { file: "tr-az.tzf", mb: 31, sha: "8c24de3262e4615cb0734a32be7ebf9e48eaddf60d9a9bfd4f95d16bb0691a78" },
    Pack { file: "tt-ba.tzf", mb: 38, sha: "3417ec872ce7cd9fff0935534a01d788d05b66d5c3e1b6c84f2b46d020442052" },
    Pack { file: "uz.tzf", mb: 34, sha: "28593eb4d94907077162a508c3953913e25ee1ae7e1c49888812e86e4a955546" },
    Pack { file: "vi.tzf", mb: 37, sha: "57435cb0ccc03aabd571b15fe550dcb5474f7abc75d4e7f541aaa7d5cf6d25fe" },
    Pack { file: "yue.tzf", mb: 40, sha: "8e7cce5aed5c546930259bb7f0eb5073b72194c2a403775b5b30e00c32fec29e" },
    Pack { file: "zh.tzf", mb: 37, sha: "533cd1ccf30fc6f4e0308dfa81f80f0323bacc51a927c1850a24e7a8e176bb59" },
];

/// Kod języka, nazwa, plik modelu.
const LANGS: &[(&str, &str, &str)] = &[
    ("pl", "Polski", "pl-cs-sk.tzf"),
    ("en", "Angielski", "en-ru-uk.tzf"),
    ("de", "Niemiecki", "fr-de.tzf"),
    ("uk", "Ukraiński", "en-ru-uk.tzf"),
    ("es", "Hiszpański", "en-es-it-pt.tzf"),
    ("fr", "Francuski", "fr-de.tzf"),
    ("it", "Włoski", "en-es-it-pt.tzf"),
    ("ru", "Rosyjski", "en-ru-uk.tzf"),
    ("ja", "Japoński", "ja.tzf"),
    ("af", "Afrikaans", "nl-sv-no-da-is-af.tzf"),
    ("sq", "Albański", "ro-sq.tzf"),
    ("am", "Amharski", "am.tzf"),
    ("ar", "Arabski", "ar.tzf"),
    ("as", "Asamski", "gu-bn-pa-si-or-as.tzf"),
    ("az", "Azerski", "tr-az.tzf"),
    ("ba", "Baszkirski", "tt-ba.tzf"),
    ("bn", "Bengalski", "bn.tzf"),
    ("be", "Białoruski", "be.tzf"),
    ("my", "Birmański", "my.tzf"),
    ("bs", "Bośniacki", "bg-sr-hr-bs-sl-mk.tzf"),
    ("bg", "Bułgarski", "bg-sr-hr-bs-sl-mk.tzf"),
    ("zh", "Chiński (uproszczony)", "zh.tzf"),
    ("zh-Hant", "Chiński (tradycyjny)", "zh.tzf"),
    ("hr", "Chorwacki", "bg-sr-hr-bs-sl-mk.tzf"),
    ("cs", "Czeski", "pl-cs-sk.tzf"),
    ("da", "Duński", "nl-sv-no-da-is-af.tzf"),
    ("et", "Estoński", "hu-fi-et.tzf"),
    ("fi", "Fiński", "hu-fi-et.tzf"),
    ("el", "Grecki", "el.tzf"),
    ("ka", "Gruziński", "ka-hy.tzf"),
    ("gu", "Gudżarati", "gu-bn-pa-si-or-as.tzf"),
    ("he", "Hebrajski", "he.tzf"),
    ("hi", "Hindi", "hi-mr-ur.tzf"),
    ("id", "Indonezyjski", "id-ms.tzf"),
    ("is", "Islandzki", "nl-sv-no-da-is-af.tzf"),
    ("kn", "Kannada", "ta-te-kn-ml.tzf"),
    ("yue", "Kantoński", "yue.tzf"),
    ("kk", "Kazachski", "kk-ky.tzf"),
    ("km", "Khmerski", "en-km.tzf"),
    ("ky", "Kirgiski", "kk-ky.tzf"),
    ("ko", "Koreański", "ko.tzf"),
    ("ku-Kurmanji", "Kurdyjski (kurmandżi)", "ku.tzf"),
    ("ku-Sorani", "Kurdyjski (sorani)", "ku.tzf"),
    ("lo", "Laotański", "th-lo.tzf"),
    ("lt", "Litewski", "lt-lv.tzf"),
    ("lv", "Łotewski", "lt-lv.tzf"),
    ("mk", "Macedoński", "bg-sr-hr-bs-sl-mk.tzf"),
    ("ml", "Malajalam", "ta-te-kn-ml.tzf"),
    ("ms", "Malajski", "id-ms.tzf"),
    ("mr", "Marathi", "hi-mr-ur.tzf"),
    ("mn", "Mongolski", "mn.tzf"),
    ("nl", "Niderlandzki", "nl-sv-no-da-is-af.tzf"),
    ("no", "Norweski (bokmål)", "nl-sv-no-da-is-af.tzf"),
    ("no-Nynorsk", "Norweski (nynorsk)", "nl-sv-no-da-is-af.tzf"),
    ("or", "Orija", "gu-bn-pa-si-or-as.tzf"),
    ("hy", "Ormiański", "ka-hy.tzf"),
    ("pa", "Pendżabski", "gu-bn-pa-si-or-as.tzf"),
    ("fa", "Perski", "fa.tzf"),
    ("pt", "Portugalski", "en-es-it-pt.tzf"),
    ("ro", "Rumuński", "ro-sq.tzf"),
    ("sr", "Serbski (cyrylica)", "bg-sr-hr-bs-sl-mk.tzf"),
    ("sr-latn", "Serbski (łaciński)", "bg-sr-hr-bs-sl-mk.tzf"),
    ("sk", "Słowacki", "pl-cs-sk.tzf"),
    ("sl", "Słoweński", "bg-sr-hr-bs-sl-mk.tzf"),
    ("si", "Syngaleski", "gu-bn-pa-si-or-as.tzf"),
    ("sv", "Szwedzki", "nl-sv-no-da-is-af.tzf"),
    ("tg", "Tadżycki", "tg.tzf"),
    ("th", "Tajski", "th-lo.tzf"),
    ("ta", "Tamilski", "ta-te-kn-ml.tzf"),
    ("tt", "Tatarski", "tt-ba.tzf"),
    ("te", "Telugu", "ta-te-kn-ml.tzf"),
    ("tr", "Turecki", "tr-az.tzf"),
    ("tk", "Turkmeński", "tk.tzf"),
    ("ur", "Urdu", "hi-mr-ur.tzf"),
    ("uz", "Uzbecki (łaciński)", "uz.tzf"),
    ("uz-Cyrl", "Uzbecki (cyrylica)", "uz.tzf"),
    ("hu", "Węgierski", "hu-fi-et.tzf"),
    ("vi", "Wietnamski", "vi.tzf"),
];

fn find(lang: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    LANGS.iter().find(|l| l.0 == lang)
}

/// Języki do listy w oknie, z wykrywaniem na początku.
pub fn languages() -> impl Iterator<Item = (&'static str, &'static str)> {
    std::iter::once(("auto", "Wykryj automatycznie")).chain(LANGS.iter().map(|&(c, n, _)| (c, n)))
}

pub fn dir() -> PathBuf {
    transcribe::models_dir().join(ID)
}

fn installed(p: &Pack) -> bool {
    dir().join(p.file).exists()
}

/// Pliki dla języka; `auto` i nieznane kody: tylko podstawa.
fn packs(lang: &str) -> impl Iterator<Item = &'static Pack> {
    let file = find(lang).map(|l| l.2);
    BASE.iter().chain(PACKS.iter().filter(move |p| Some(p.file) == file))
}

/// Ile MB brakuje do transkrypcji w tym języku (0 = gotowe).
pub fn missing_mb(lang: &str) -> u32 {
    packs(lang).filter(|p| !installed(p)).map(|p| p.mb).sum()
}

/// Pobierz brakujące pliki dla języka, sprawdź sumy i rozpakuj.
pub fn download(lang: &str, progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<()> {
    let need: Vec<&Pack> = packs(lang).filter(|p| !installed(p)).collect();
    let total = need.iter().map(|p| p.mb).sum::<u32>() as f32;
    let mut done = 0.0;
    for p in need {
        let (gz, part) = (dir().join(format!("{}.gz.part", p.file)), dir().join(format!("{}.part", p.file)));
        let url = format!("https://huggingface.co/TelegramMessenger/TinyASR/resolve/{REV}/models/{}.gz", p.file);
        transcribe::fetch(&url, &gz, &|f| progress((done + f * p.mb as f32) / total), cancel)?;
        let packed = std::fs::read(&gz)?;
        let _ = std::fs::remove_file(&gz);
        let sum: String = Sha256::digest(&packed).iter().map(|b| format!("{b:02x}")).collect();
        if sum != p.sha {
            bail!("pobrany plik {} jest uszkodzony, spróbuj ponownie", p.file);
        }
        let mut raw = Vec::new();
        flate2::read::GzDecoder::new(&packed[..]).read_to_end(&mut raw).with_context(|| format!("rozpakowanie {}", p.file))?;
        std::fs::write(&part, raw)?;
        std::fs::rename(&part, dir().join(p.file))?;
        done += p.mb as f32;
    }
    Ok(())
}

/// Transkrypcja mono 16 kHz. Zwracany czas nie obejmuje ewentualnego pobierania modelu.
pub fn transcribe(audio: &[f32], opts: &Options, progress: Report, cancel: Arc<AtomicBool>) -> Result<Transcript> {
    if opts.translate {
        bail!("tinyasr nie tłumaczy; do tłumaczenia wybierz model Whisper");
    }
    let get = |lang: &str| -> Result<()> {
        let mb = missing_mb(lang);
        if mb == 0 {
            return Ok(());
        }
        let name = find(lang).map_or("wykrywanie mowy i języka", |l| l.1);
        if !opts.fetch {
            bail!("brak modelu tinyasr ({name}); pobierz go w zakładce Napisy");
        }
        progress(0.0, STAGE_MODEL, &format!("pobieram tinyasr: {name}, {mb} MB"));
        download(lang, &|f| progress(0.02 * f, STAGE_MODEL, ""), &cancel)
    };
    let mut spent = std::time::Duration::ZERO;
    let lang = if opts.language == "auto" {
        get("auto")?;
        progress(0.0, STAGE_MODEL, "wykrywam język");
        let t = Instant::now();
        let lang = detect(audio)?;
        spent = t.elapsed();
        lang
    } else {
        opts.language.as_str()
    };
    let &(_, name, file) = find(lang).with_context(|| format!("tinyasr nie zna języka „{lang}”"))?;
    get(lang)?;

    let t0 = Instant::now();
    progress(0.02, STAGE_MODEL, &format!("tinyasr · {name}"));
    let mut models = tinyasr::Models::load_file(dir().join(file), dir().join("silero_vad.onnx")).map_err(|e| anyhow!("wczytanie modelu: {e}"))?;
    let threads = std::thread::available_parallelism().map_or(THREADS, |n| n.get().min(THREADS));
    models.set_threads(threads);

    let beam = if opts.beam { 2 * tinyasr::DEFAULT_BEAM } else { tinyasr::DEFAULT_BEAM };
    let mut tr = tinyasr::Transcription::new(&models, lang, beam).map_err(|e| anyhow!("tinyasr: {e}"))?;
    let phrases: Vec<&str> = opts.prompt.split([',', ';', '\n']).map(str::trim).filter(|p| !p.is_empty()).collect();
    tr.set_context_phrases(&phrases, tinyasr::DEFAULT_CONTEXT_SCORE);
    tr.push(audio);
    tr.finish();
    progress(0.03, STAGE_SPEECH, "");
    let total = audio.len() as f64 / 16_000.0;
    let mut words: Vec<Word> = Vec::new();
    while let Some(piece) = tr.next() {
        if cancel.load(Ordering::Relaxed) {
            bail!("przerwano");
        }
        append(&mut words, piece);
        let at = (tr.position() as f64).min(total);
        let recent: Vec<&str> = words[words.len().saturating_sub(6)..].iter().map(|w| w.text.as_str()).collect();
        progress(0.03 + 0.87 * (at / total.max(0.01)) as f32, STAGE_SPEECH, &format!("{} / {}  ·  „…{}”", transcribe::clock(at), transcribe::clock(total), recent.join(" ")));
    }
    progress(0.92, STAGE_ALIGN, "czasy słów z głośności");
    let words = align(words, audio);
    progress(1.0, STAGE_ALIGN, "");
    Ok(Transcript { words, device: format!("tinyasr ({name}), CPU, wątki: {threads}"), seconds: (spent + t0.elapsed()).as_secs_f64() })
}

/// Język nagrania: z pierwszych trzech minut, a gdy nie ma w nich mowy — z całości.
fn detect(audio: &[f32]) -> Result<&'static str> {
    let read = |f: &str| std::fs::read(dir().join(f)).with_context(|| format!("odczyt {f}"));
    let mut lid = tinyasr::lid::Model::from_bytes(&read("tinylid.bin")?).map_err(|e| anyhow!("model języka: {e}"))?;
    lid.set_vad(&read("silero_vad.onnx")?).map_err(|e| anyhow!("model mowy: {e}"))?;
    let codes: Vec<&str> = LANGS.iter().map(|l| l.0).collect();
    let head = &audio[..audio.len().min(180 * 16_000)];
    let (code, _) = lid.detect(head, &codes).or_else(|| lid.detect(audio, &codes)).context("nie słychać mowy w nagraniu")?;
    find(&code).map(|l| l.0).with_context(|| format!("nieobsługiwany język {code}"))
}

/// Dopisz słowa. Chiński i khmerski przychodzą po znaku lub sylabie (`join`): łącz je w kawałki
/// do 4 znaków, żeby napisy nie miały odstępu po każdym znaku.
fn append(words: &mut Vec<Word>, piece: Vec<tinyasr::Word>) {
    for w in piece {
        let text = w.text.trim();
        if text.is_empty() {
            continue;
        }
        let (start, end) = (w.start as f64, w.end as f64);
        match words.last_mut() {
            Some(p) if w.join && p.text.chars().count() < 4 && !p.text.ends_with(|c: char| "，。！？、；：,.!?".contains(c)) => {
                p.text.push_str(text);
                p.end = p.end.max(end);
            }
            _ => words.push(Word { text: text.to_string(), start, end: end.max(start + 0.02), speaker: 0, cut: false, prob: 1.0 }),
        }
    }
}

/// Dłuższe „słowo” to cała fraza (japoński, tajski…): może mieć w środku pauzę.
const PHRASE: f64 = 1.5;

/// Dopasuj granice słów do dźwięku i podziel japońskie frazy.
fn align(words: Vec<Word>, audio: &[f32]) -> Vec<Word> {
    let rms = transcribe::rms_frames(audio, 16_000);
    if rms.is_empty() {
        return words;
    }
    let mut out = words.clone();
    widen(&mut out, audio.len() as f64 / 16_000.0);
    transcribe::refine_bounds(&mut out, audio, 16_000);
    let thr = transcribe::loud_threshold(&rms);
    let mut done = Vec::with_capacity(out.len());
    for (mut w, raw) in out.into_iter().zip(words) {
        // `refine_bounds` kończy słowo na pierwszej ciszy; frazie ucięłoby to resztę mowy.
        if raw.end - raw.start > PHRASE {
            w.end = raw.end;
        }
        let parts = split_japanese(&w.text);
        if parts.len() < 2 {
            done.push(w);
            continue;
        }
        // Czas rozłóż po znakach, ale tylko na ramki z dźwiękiem: pauza nie zabiera czasu
        // słowom, a poza kawałkami zostaje wyłącznie cisza (bezpieczne dla wycinania pauz).
        let (a, b) = ((w.start * 100.0) as usize, ((w.end * 100.0).ceil() as usize).min(rms.len()));
        let mut loud: Vec<usize> = (a..b).filter(|&f| rms[f] > thr).collect();
        if loud.len() < parts.len() {
            loud = (a..b.max(a + parts.len())).collect();
        }
        let n = w.text.chars().count();
        let (last, mut at) = (parts.len() - 1, 0);
        for (i, text) in parts.into_iter().enumerate() {
            let next = at + text.chars().count();
            let (f0, f1) = (at * loud.len() / n, (next * loud.len() / n).max(at * loud.len() / n + 1));
            let start = if i == 0 { w.start } else { loud[f0.min(loud.len() - 1)] as f64 / 100.0 };
            let end = if i == last { w.end } else { (loud[f1.min(loud.len()) - 1] + 1) as f64 / 100.0 };
            done.push(Word { text, start, end: end.max(start + 0.01), ..w.clone() });
            at = next;
        }
    }
    done
}

/// Podział japońskiego na krótkie kawałki: po znaku przestankowym i tam, gdzie po hiraganie
/// (końcówki, partykuły) zaczyna się kanji, katakana lub cyfra; najwyżej 8 znaków.
/// Tekst bez kany zostaje w całości.
fn split_japanese(text: &str) -> Vec<String> {
    let hira = |c: char| ('\u{3041}'..='\u{309F}').contains(&c);
    let kana = |c: char| ('\u{3041}'..='\u{30FF}').contains(&c);
    if !text.chars().any(kana) {
        return vec![text.to_string()];
    }
    let mark = |c: char| "、。！？」』）,.!?".contains(c);
    let mut out: Vec<String> = Vec::new();
    let (mut cur, mut len, mut prev) = (String::new(), 0, None);
    for c in text.chars() {
        let brk = prev.is_some_and(|p| {
            // Znaki, od których nie zaczyna się kawałek: przestankowe, małe kany, przedłużenie.
            let glued = mark(c) || "っゃゅょぁぃぅぇぉッャュョァィゥェォーん".contains(c);
            !glued && (mark(p) && !p.is_ascii() || (len >= 2 && hira(p) && !hira(c)) || (len >= 8 && !c.is_ascii_alphanumeric()))
        });
        if brk {
            out.push(std::mem::take(&mut cur));
            len = 0;
        }
        cur.push(c);
        len += 1;
        prev = Some(c);
    }
    out.push(cur);
    out
}

/// Końce słów z tinyasr bywają za wczesne (np. „jak” 40 ms), a od nich zależy wycinanie pauz.
/// Wydłuż je z zapasem, nie dalej niż do następnego słowa; ciszę przytnie `refine_bounds`.
fn widen(words: &mut [Word], total: f64) {
    for i in 0..words.len() {
        let limit = words.get(i + 1).map_or(total, |n| n.start);
        let w = &mut words[i];
        w.end = w.end.max((w.end + 0.4).min(limit));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_has_a_pack() {
        for (code, _, file) in LANGS {
            assert_eq!(packs(code).count(), BASE.len() + 1, "{code}: {file}");
        }
        // Języki Whispera z listy muszą działać też tutaj (wspólne pole „Język”).
        for (code, _) in transcribe::LANGUAGES {
            assert!(languages().any(|l| l.0 == *code), "{code}");
        }
    }

    #[test]
    fn joins_characters_into_chunks() {
        let w = |t: &str, start: f32, join| tinyasr::Word { text: t.into(), start, end: start + 0.1, join };
        let mut out = Vec::new();
        append(&mut out, vec![w("大", 0.0, false), w("家", 0.1, true), w("好，", 0.2, true), w("今", 1.0, true), w("天", 1.1, true)]);
        let texts: Vec<&str> = out.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, ["大家好，", "今天"]);
        assert!((out[1].start - 1.0).abs() < 1e-6);
    }

    #[test]
    fn splits_japanese_phrases() {
        assert_eq!(split_japanese("今日は字幕を作ります。とても簡単です。"), ["今日は", "字幕を", "作ります。", "とても", "簡単です。"]);
        assert_eq!(split_japanese("transkrypcja"), ["transkrypcja"]);
        assert_eq!(split_japanese("大家好，"), ["大家好，"]);
    }

    /// Fraza z pauzą w środku: żadna głośna ramka nie może wypaść poza słowa (wycinanie pauz
    /// usunęłoby mowę), a pauza ma nie zabierać czasu słowom.
    #[test]
    fn phrases_keep_all_speech() {
        let loud = |t: f64| (0.5..2.0).contains(&t) || (3.0..5.0).contains(&t);
        let audio: Vec<f32> = (0..16_000 * 6).map(|i| if loud(i as f64 / 16_000.0) { 0.3 * (i as f32 * 0.2).sin() } else { 0.0 }).collect();
        for text in ["今日は字幕を作ります。とても簡単です。", "วันนี้เราจะทำคำบรรยาย"] {
            let ws = align(vec![Word { text: text.into(), start: 0.5, end: 5.0, speaker: 0, cut: false, prob: 1.0 }], &audio);
            assert_eq!(ws.iter().map(|w| w.text.as_str()).collect::<String>(), text);
            for f in (50..500).filter(|&f| loud(f as f64 / 100.0)) {
                let t = f as f64 / 100.0 + 0.005;
                assert!(ws.iter().any(|w| w.start <= t && t <= w.end), "{text}: {t}");
            }
            assert!(ws.windows(2).all(|p| p[0].end <= p[1].start + 1e-6), "{text}");
        }
    }

    #[test]
    fn widened_words_do_not_overlap() {
        let w = |start, end| Word { text: "a".into(), start, end, speaker: 0, cut: false, prob: 1.0 };
        let mut ws = vec![w(0.0, 0.1), w(0.3, 0.4), w(5.0, 5.1)];
        widen(&mut ws, 5.2);
        assert_eq!(ws.iter().map(|w| (w.end * 100.0).round() as i32).collect::<Vec<_>>(), [30, 80, 520]);
    }
}
