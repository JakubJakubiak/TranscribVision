//! Lista cięć do innych programów montażowych: te same fragmenty, co w eksporcie wideo
//! (montaż z osi czasu i wycięte pauzy), ale jako plik, który montażysta wczytuje u siebie.
//!
//! - **EDL** (CMX 3600): Premiere Pro, DaVinci Resolve, Avid, Vegas, Kdenlive.
//! - **FCPXML 1.10**: Final Cut Pro, DaVinci Resolve.
//! - **XML Premiere** (xmeml 4, format Final Cut 7): Premiere Pro, DaVinci Resolve, Kdenlive.
//!
//! Czasy są zaokrąglane do klatek, a pozycje w wyniku liczone z sumy klatek,
//! żeby fragmenty leżały na osi bez przerw i bez nakładania się.

use std::fmt::Write as _;
use std::path::Path;

use crate::export::fps_ratio;
use crate::media::MediaInfo;
use crate::project::Timeline;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Edl,
    Fcpxml,
    Premiere,
}

impl Format {
    pub const ALL: [Format; 3] = [Format::Edl, Format::Fcpxml, Format::Premiere];

    pub fn label(self) -> &'static str {
        match self {
            Format::Edl => "EDL — Premiere, DaVinci, Avid",
            Format::Fcpxml => "FCPXML — Final Cut Pro, DaVinci",
            Format::Premiere => "XML — Premiere Pro, DaVinci",
        }
    }

    /// Końcówka nazwy pliku obok filmu.
    pub fn suffix(self) -> &'static str {
        match self {
            Format::Edl => "_ciecia.edl",
            Format::Fcpxml => "_ciecia.fcpxml",
            Format::Premiere => "_ciecia_premiere.xml",
        }
    }
}

/// Fragment w klatkach: [src_in, src_out) źródła i początek w wyniku.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    pub src_in: u64,
    pub src_out: u64,
    pub rec_in: u64,
}

/// Dane źródła potrzebne do opisu pliku.
pub struct Source<'a> {
    pub info: &'a MediaInfo,
    pub audio_channels: usize,
    pub audio_rate: u32,
}

/// Fragmenty osi czasu w klatkach (pomija te, które po zaokrągleniu mają 0 klatek).
pub fn cuts(tl: &Timeline, fps: f64) -> Vec<Cut> {
    let (n, d) = fps_ratio(fps);
    let exact = n as f64 / d as f64;
    let mut rec = 0;
    let mut out = Vec::new();
    for s in &tl.segs {
        let a = (s.src0 * exact).round() as u64;
        let b = (s.src1 * exact).round() as u64;
        if b > a {
            out.push(Cut { src_in: a, src_out: b, rec_in: rec });
            rec += b - a;
        }
    }
    out
}

pub fn render(format: Format, src: &Source, tl: &Timeline) -> String {
    let c = cuts(tl, src.info.fps);
    match format {
        Format::Edl => edl(src, &c),
        Format::Fcpxml => fcpxml(src, &c),
        Format::Premiere => xmeml(src, &c),
    }
}

/// Zapisz wybrane formaty obok filmu; zwraca ścieżki zapisanych plików.
pub fn write_all(formats: &[Format], src: &Source, tl: &Timeline) -> std::io::Result<Vec<std::path::PathBuf>> {
    let base = src.info.path.with_extension("");
    let mut paths = Vec::new();
    for &f in formats {
        let p = std::path::PathBuf::from(format!("{}{}", base.display(), f.suffix()));
        std::fs::write(&p, render(f, src, tl))?;
        paths.push(p);
    }
    Ok(paths)
}

/// Klatki na sekundę jako liczba całkowita do kodu czasowego (29,97 → 30, bez pomijania klatek).
fn tc_base(fps: f64) -> u64 {
    let (n, d) = fps_ratio(fps);
    (n as f64 / d as f64).round().max(1.0) as u64
}

fn timecode(frames: u64, base: u64) -> String {
    let (f, s) = (frames % base, frames / base);
    format!("{:02}:{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60, f)
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn title(src: &Source) -> String {
    format!("{} – cięcia", src.info.path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// `file:///…` z zakodowanymi znakami spoza ASCII i spacjami (Windows: `file:///C:/…`).
fn file_url(p: &Path, localhost: bool) -> String {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut s = abs.to_string_lossy().replace('\\', "/");
    if !s.starts_with('/') {
        s.insert(0, '/');
    }
    let mut out = String::from(if localhost { "file://localhost" } else { "file://" });
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~:".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

// ── EDL (CMX 3600) ───────────────────────────────────────────────────────────

fn edl(src: &Source, cuts: &[Cut]) -> String {
    let base = tc_base(src.info.fps);
    // Wynik zaczyna się od 01:00:00:00, jak zwykle w montażu.
    let rec0 = 3600 * base;
    let chan = if src.info.has_video { "AA/V" } else { "AA" };
    let name = file_name(&src.info.path);
    let mut s = format!("TITLE: {}\nFCM: NON-DROP FRAME\n\n", title(src));
    for (i, c) in cuts.iter().enumerate() {
        let len = c.src_out - c.src_in;
        let _ = writeln!(
            s,
            "{:03}  AX       {chan:<5} C        {} {} {} {}",
            i + 1,
            timecode(c.src_in, base),
            timecode(c.src_out, base),
            timecode(rec0 + c.rec_in, base),
            timecode(rec0 + c.rec_in + len, base)
        );
        let _ = writeln!(s, "* FROM CLIP NAME: {name}\n");
    }
    s
}

// ── FCPXML 1.10 ──────────────────────────────────────────────────────────────

fn fcpxml(src: &Source, cuts: &[Cut]) -> String {
    let (n, d) = fps_ratio(src.info.fps);
    // Czas w sekundach jako ułamek wielokrotności klatki: f · d/n s.
    let t = |frames: u64| if frames == 0 { "0s".to_string() } else { format!("{}/{}s", frames * d as u64, n) };
    let (w, h) = if src.info.has_video { (src.info.width.max(2), src.info.height.max(2)) } else { (1920, 1080) };
    let total: u64 = cuts.iter().map(|c| c.src_out - c.src_in).sum();
    let src_frames = (src.info.duration * n as f64 / d as f64).ceil() as u64;
    let name = esc(&src.info.path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    let audio_layout = if src.audio_channels >= 2 { "stereo" } else { "mono" };
    let audio = src.audio_channels > 0;
    let rate_k = match src.audio_rate {
        32000 => "32k",
        44100 => "44.1k",
        88200 => "88.2k",
        96000 => "96k",
        _ => "48k",
    };
    let mut s = String::new();
    let _ = writeln!(s, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE fcpxml>\n<fcpxml version=\"1.10\">");
    let _ = writeln!(s, "  <resources>");
    let _ = writeln!(s, "    <format id=\"r1\" frameDuration=\"{}\" width=\"{w}\" height=\"{h}\"/>", t(1));
    let _ = writeln!(
        s,
        "    <asset id=\"r2\" name=\"{name}\" start=\"0s\" duration=\"{}\" hasVideo=\"{}\" hasAudio=\"{}\" format=\"r1\"{}>",
        t(src_frames),
        u8::from(src.info.has_video),
        u8::from(audio),
        if audio { format!(" audioSources=\"1\" audioChannels=\"{}\" audioRate=\"{}\"", src.audio_channels, src.audio_rate) } else { String::new() }
    );
    let _ = writeln!(s, "      <media-rep kind=\"original-media\" src=\"{}\"/>", esc(&file_url(&src.info.path, false)));
    let _ = writeln!(s, "    </asset>\n  </resources>");
    let _ = writeln!(s, "  <library>\n    <event name=\"TranscribVision\">\n      <project name=\"{}\">", esc(&title(src)));
    let _ = writeln!(
        s,
        "        <sequence format=\"r1\" duration=\"{}\" tcStart=\"0s\" tcFormat=\"NDF\" audioLayout=\"{audio_layout}\" audioRate=\"{rate_k}\">\n          <spine>",
        t(total)
    );
    for c in cuts {
        let _ = writeln!(
            s,
            "            <asset-clip ref=\"r2\" name=\"{name}\" offset=\"{}\" start=\"{}\" duration=\"{}\" format=\"r1\" tcFormat=\"NDF\"/>",
            t(c.rec_in),
            t(c.src_in),
            t(c.src_out - c.src_in)
        );
    }
    let _ = writeln!(s, "          </spine>\n        </sequence>\n      </project>\n    </event>\n  </library>\n</fcpxml>");
    s
}

// ── XML Premiere (xmeml 4) ───────────────────────────────────────────────────

fn xmeml(src: &Source, cuts: &[Cut]) -> String {
    let (n, d) = fps_ratio(src.info.fps);
    let ntsc = d == 1001;
    let base = tc_base(src.info.fps);
    let rate = format!("<rate><timebase>{base}</timebase><ntsc>{}</ntsc></rate>", if ntsc { "TRUE" } else { "FALSE" });
    let total: u64 = cuts.iter().map(|c| c.src_out - c.src_in).sum();
    let src_frames = (src.info.duration * n as f64 / d as f64).ceil() as u64;
    let name = esc(&file_name(&src.info.path));
    let (w, h) = (src.info.width.max(2), src.info.height.max(2));
    let channels = src.audio_channels.clamp(0, 2);
    let mut s = String::new();
    let _ = writeln!(s, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE xmeml>\n<xmeml version=\"4\">");
    let _ = writeln!(s, "  <sequence id=\"sequence-1\">\n    <name>{}</name>\n    <duration>{total}</duration>\n    {rate}", esc(&title(src)));
    let _ = writeln!(s, "    <timecode>{rate}<string>00:00:00:00</string><frame>0</frame><displayformat>NDF</displayformat></timecode>");
    let _ = writeln!(s, "    <media>");
    // Pełny opis pliku tylko przy pierwszym użyciu; dalej odwołanie po id.
    let file = |first: bool| {
        if !first {
            return "<file id=\"file-1\"/>".to_string();
        }
        let mut f = format!("<file id=\"file-1\"><name>{name}</name><pathurl>{}</pathurl>{rate}<duration>{src_frames}</duration><media>", esc(&file_url(&src.info.path, true)));
        if src.info.has_video {
            let _ = write!(f, "<video><samplecharacteristics>{rate}<width>{w}</width><height>{h}</height></samplecharacteristics></video>");
        }
        if channels > 0 {
            let _ = write!(f, "<audio><samplecharacteristics><depth>16</depth><samplerate>{}</samplerate></samplecharacteristics><channelcount>{channels}</channelcount></audio>", src.audio_rate);
        }
        f + "</media></file>"
    };
    let mut first = true;
    let clip = |id: &str, c: &Cut, file: String, extra: &str, links: &str| {
        format!(
            "        <clipitem id=\"{id}\"><name>{name}</name><enabled>TRUE</enabled><duration>{src_frames}</duration>{rate}<start>{}</start><end>{}</end><in>{}</in><out>{}</out>{file}{extra}{links}</clipitem>",
            c.rec_in,
            c.rec_in + (c.src_out - c.src_in),
            c.src_in,
            c.src_out
        )
    };
    // Połączenie obrazu z dźwiękiem tego samego fragmentu (przesuwają się razem).
    let links = |i: usize| {
        let mut l = String::new();
        if src.info.has_video {
            let _ = write!(l, "<link><linkclipref>v{i}</linkclipref><mediatype>video</mediatype><trackindex>1</trackindex><clipindex>{i}</clipindex></link>");
        }
        for ch in 1..=channels {
            let _ = write!(l, "<link><linkclipref>a{ch}-{i}</linkclipref><mediatype>audio</mediatype><trackindex>{ch}</trackindex><clipindex>{i}</clipindex></link>");
        }
        l
    };
    if src.info.has_video {
        let _ = writeln!(s, "      <video>\n        <format><samplecharacteristics>{rate}<width>{w}</width><height>{h}</height></samplecharacteristics></format>\n        <track>");
        for (i, c) in cuts.iter().enumerate() {
            let _ = writeln!(s, "{}", clip(&format!("v{}", i + 1), c, file(first), "", &links(i + 1)));
            first = false;
        }
        let _ = writeln!(s, "        </track>\n      </video>");
    }
    if channels > 0 {
        let _ = writeln!(s, "      <audio>");
        for ch in 1..=channels {
            let _ = writeln!(s, "        <track>");
            for (i, c) in cuts.iter().enumerate() {
                let st = format!("<sourcetrack><mediatype>audio</mediatype><trackindex>{ch}</trackindex></sourcetrack>");
                let _ = writeln!(s, "{}", clip(&format!("a{ch}-{}", i + 1), c, file(first), &st, &links(i + 1)));
                first = false;
            }
            let _ = writeln!(s, "        </track>");
        }
        let _ = writeln!(s, "      </audio>");
    }
    let _ = writeln!(s, "    </media>\n  </sequence>\n</xmeml>");
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::Seg;

    fn info(fps: f64) -> MediaInfo {
        MediaInfo { path: "/tmp/Mój film.mp4".into(), width: 1920, height: 1080, fps, duration: 10.0, has_video: true }
    }

    fn tl() -> Timeline {
        Timeline {
            segs: vec![Seg { src0: 0.5, src1: 2.0, out0: 0.0, clip: 0 }, Seg { src0: 3.0, src1: 4.25, out0: 1.5, clip: 0 }, Seg { src0: 7.0, src1: 7.01, out0: 2.75, clip: 1 }],
            total: 2.76,
        }
    }

    #[test]
    fn frames_are_contiguous() {
        let c = cuts(&tl(), 25.0);
        assert_eq!(c, vec![Cut { src_in: 13, src_out: 50, rec_in: 0 }, Cut { src_in: 75, src_out: 106, rec_in: 37 }]);
    }

    #[test]
    fn edl_timecodes() {
        let i = info(25.0);
        let e = render(Format::Edl, &Source { info: &i, audio_channels: 2, audio_rate: 48000 }, &tl());
        assert!(e.contains("001  AX       AA/V  C        00:00:00:13 00:00:02:00 01:00:00:00 01:00:01:12"), "{e}");
        assert!(e.contains("002  AX       AA/V  C        00:00:03:00 00:00:04:06 01:00:01:12 01:00:02:18"), "{e}");
        assert!(e.contains("* FROM CLIP NAME: Mój film.mp4"));
        assert!(!e.contains("003"));
    }

    #[test]
    fn fcpxml_rational_times() {
        let i = info(29.97);
        let x = render(Format::Fcpxml, &Source { info: &i, audio_channels: 2, audio_rate: 48000 }, &tl());
        assert!(x.contains("frameDuration=\"1001/30000s\""));
        // 0,5 s · 29,97 = 14,985 → 15 klatek = 15015/30000 s
        assert!(x.contains("start=\"15015/30000s\""), "{x}");
        // Na Windows ścieżka dostaje literę dysku (file:///D:/tmp/…), więc sprawdzamy początek i koniec.
        assert!(x.contains("src=\"file:///") && x.contains("/tmp/M%C3%B3j%20film.mp4\""), "{x}");
    }

    #[test]
    fn xmeml_links_audio_and_video() {
        let i = info(30.0);
        let x = render(Format::Premiere, &Source { info: &i, audio_channels: 2, audio_rate: 48000 }, &tl());
        assert_eq!(x.matches("<clipitem ").count(), 6);
        assert_eq!(x.matches("<pathurl>").count(), 1);
        assert!(x.contains("<start>45</start><end>83</end><in>90</in><out>128</out>"), "{x}");
    }
}
