//! Fragmenty AI: podmiana obrazu małego kawałka filmu gotowym klipem albo nałożenie
//! grafiki z zielonego tła. Ten sam kod działa w podglądzie i w eksporcie.

use std::path::PathBuf;

use crate::media::{Frame, VideoReader, probe};
use crate::project::{Project, ShotMode};

#[derive(Clone, Debug, PartialEq)]
pub struct ShotClip {
    pub src0: f64,
    pub src1: f64,
    pub path: PathBuf,
    pub mode: ShotMode,
    /// Czas zmiany pliku: klip nadpisany pod tą samą nazwą też odświeża podgląd.
    pub modified: Option<std::time::SystemTime>,
}

/// Włączone fragmenty z istniejącym klipem.
pub fn active(p: &Project) -> Vec<ShotClip> {
    p.shots
        .iter()
        .filter(|s| s.on)
        .filter_map(|s| {
            let path = s.clip.clone()?;
            let modified = path.metadata().ok()?.modified().ok();
            Some(ShotClip { src0: s.src0, src1: s.src1, path, mode: s.mode, modified })
        })
        .collect()
}

/// Czy w chwili `t` źródła napisy mają być schowane, bo pokazuje je klip AI.
pub fn hides_captions(p: &Project, t: f64) -> bool {
    p.shots.iter().any(|s| s.on && s.hide_captions && s.clip.is_some() && t >= s.src0 && t < s.src1)
}

struct Source {
    reader: VideoReader,
    fps: f64,
    last: Option<Frame>,
}

enum Slot {
    Closed,
    Open(Box<Source>),
    Broken,
}

#[derive(Default)]
pub struct Compositor {
    clips: Vec<(ShotClip, Slot)>,
}

impl Compositor {
    pub fn new(clips: Vec<ShotClip>) -> Self {
        Compositor { clips: clips.into_iter().map(|c| (c, Slot::Closed)).collect() }
    }

    /// Obraz w chwili `t` źródła: `base` albo obraz z klipów AI, które ją obejmują.
    pub fn apply(&mut self, mut base: Frame, t: f64) -> Frame {
        for (c, slot) in &mut self.clips {
            if t < c.src0 - 1e-6 || t >= c.src1 - 1e-6 {
                continue;
            }
            if matches!(slot, Slot::Closed) {
                *slot = match (probe(&c.path), VideoReader::open(&c.path)) {
                    (Ok(i), Ok(reader)) => Slot::Open(Box::new(Source { reader, fps: i.fps, last: None })),
                    _ => Slot::Broken,
                };
            }
            let Slot::Open(s) = slot else { continue };
            // Klip krótszy od fragmentu: zostaje jego ostatnia klatka.
            let Ok(Some(f)) = s.reader.frame_at(t - c.src0, &mut s.last, s.fps) else { continue };
            let bt = base.t;
            let mut top = fit(&f, base.w, base.h);
            top.t = bt;
            match c.mode {
                ShotMode::Replace => base = top,
                ShotMode::Overlay => key_green(&mut base, &top),
            }
        }
        base
    }
}

/// Dopasuj do kadru `w`×`h`: skala z zachowaniem proporcji, nadmiar przycięty.
fn fit(f: &Frame, w: usize, h: usize) -> Frame {
    if f.w == w && f.h == h {
        return f.clone();
    }
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let s = (w as f32 / f.w as f32).max(h as f32 / f.h as f32);
    // Lewy górny róg kadru w układzie klipu.
    let (ox, oy) = ((f.w as f32 - w as f32 / s) / 2.0, (f.h as f32 - h as f32 / s) / 2.0);
    Frame {
        w,
        h,
        y: scale(&f.y, f.w, f.h, w, h, s, ox, oy),
        u: scale(&f.u, f.cw(), f.ch(), cw, ch, s, ox / 2.0, oy / 2.0),
        v: scale(&f.v, f.cw(), f.ch(), cw, ch, s, ox / 2.0, oy / 2.0),
        t: f.t,
    }
}

#[allow(clippy::too_many_arguments)]
fn scale(src: &[u8], sw: usize, sh: usize, w: usize, h: usize, s: f32, ox: f32, oy: f32) -> Vec<u8> {
    let axis = |n: usize, o: f32, max: usize| -> Vec<(usize, usize, f32)> {
        (0..n)
            .map(|i| {
                let p = ((i as f32 + 0.5) / s + o - 0.5).clamp(0.0, (max - 1) as f32);
                let a = p as usize;
                (a, (a + 1).min(max - 1), p - a as f32)
            })
            .collect()
    };
    let (xs, ys) = (axis(w, ox, sw), axis(h, oy, sh));
    let mut out = Vec::with_capacity(w * h);
    for &(y0, y1, fy) in &ys {
        let (r0, r1) = (&src[y0 * sw..(y0 + 1) * sw], &src[y1 * sw..(y1 + 1) * sw]);
        for &(x0, x1, fx) in &xs {
            let a = r0[x0] as f32 * (1.0 - fx) + r0[x1] as f32 * fx;
            let b = r1[x0] as f32 * (1.0 - fx) + r1[x1] as f32 * fx;
            out.push((a * (1.0 - fy) + b * fy).round() as u8);
        }
    }
    out
}

/// Kolor klucza #00FF00 w YUV (BT.709, zakres ograniczony).
const KEY: [f32; 3] = [173.0, 42.0, 26.0];

/// Nałóż `top` na `base`, usuwając zielone tło. Przezroczystość wynika z odległości
/// barwy od klucza, a udział zieleni jest odejmowany, więc krawędzie nie świecą na zielono.
fn key_green(base: &mut Frame, top: &Frame) {
    let (cw, ch) = (base.cw(), base.ch());
    let mut alpha = vec![0f32; cw * ch];
    for i in 0..cw * ch {
        let d = (top.u[i] as f32 - KEY[1]).hypot(top.v[i] as f32 - KEY[2]);
        let a = ((d - 14.0) / 112.0).clamp(0.0, 1.0);
        alpha[i] = a;
        let mix = |b: u8, t: u8, k: f32| (b as f32 * (1.0 - a) + t as f32 - k * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
        if a <= 0.0 {
            continue;
        }
        base.u[i] = mix(base.u[i], top.u[i], KEY[1]);
        base.v[i] = mix(base.v[i], top.v[i], KEY[2]);
    }
    for y in 0..base.h {
        for x in 0..base.w {
            let a = alpha[(y / 2) * cw + x / 2];
            if a <= 0.0 {
                continue;
            }
            let i = y * base.w + x;
            base.y[i] = (base.y[i] as f32 * (1.0 - a) + top.y[i] as f32 - KEY[0] * (1.0 - a)).round().clamp(16.0, 235.0) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(w: usize, h: usize, c: [u8; 3]) -> Frame {
        let n = w.div_ceil(2) * h.div_ceil(2);
        Frame { w, h, y: vec![c[0]; w * h], u: vec![c[1]; n], v: vec![c[2]; n], t: 1.0 }
    }

    #[test]
    fn green_disappears_and_white_stays() {
        let mut base = flat(8, 4, [60, 100, 160]);
        let mut top = flat(8, 4, [173, 42, 26]);
        // Prawa połowa: biel.
        for y in 0..4 {
            for x in 4..8 {
                top.y[y * 8 + x] = 235;
            }
        }
        for y in 0..2 {
            for x in 2..4 {
                top.u[y * 4 + x] = 128;
                top.v[y * 4 + x] = 128;
            }
        }
        key_green(&mut base, &top);
        assert_eq!((base.y[0], base.u[0], base.v[0]), (60, 100, 160));
        assert_eq!((base.y[7], base.u[3], base.v[3]), (235, 128, 128));
    }

    #[test]
    fn fit_covers_frame_without_distortion() {
        // Klip 4:3 w kadrze 16:9: przycięta góra i dół, bez czarnych pasów.
        let f = fit(&flat(40, 30, [90, 110, 120]), 64, 36);
        assert_eq!((f.w, f.h, f.y.len(), f.u.len()), (64, 36, 64 * 36, 32 * 18));
        assert!(f.y.iter().all(|&v| v == 90) && f.u.iter().all(|&v| v == 110));
    }
}
