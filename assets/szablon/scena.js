// Scena fragmentu. render(t) rysuje klatkę TYLKO na podstawie czasu t (sekundy od początku fragmentu):
// żadnego stanu między klatkami, losowość ze stałego ziarna (rnd). Dane: dane.json.
// Wersja startowa: słowa w stylu projektu. Dopisz rysunki do `rysunek` i sceny według opisu.
let D, W, H, U, K, P, J, A, IMG = [], ZD = [];
const cv = document.getElementById('c'), g = cv.getContext('2d'), TAU = Math.PI * 2;
const cl = (x, a = 0, b = 1) => Math.min(b, Math.max(a, x)), lerp = (a, b, t) => a + (b - a) * t;
const eo = x => 1 - (1 - cl(x)) ** 3, eio = x => (x = cl(x), x < .5 ? 4 * x ** 3 : 1 - (-2 * x + 2) ** 3 / 2);
const back = x => (x = cl(x), 1 + 2.9 * (x - 1) ** 3 + 1.9 * (x - 1) ** 2);
const rnd = n => { const s = Math.sin(n * 127.1 + 311.7) * 43758.5453; return s - Math.floor(s); };
const mix = (a, b, t) => { const n = [1, 3, 5].map(i => Math.round(lerp(parseInt(a.slice(i, i + 2), 16), parseInt(b.slice(i, i + 2), 16), t))); return `rgb(${n})`; };
// Kroje dostępne w macOS i Windows; własną czcionkę dodaj przez FontFace w init().
const KROJ = { gruby: s => `900 ${s}px Impact, "Arial Narrow Bold", "Arial Black", sans-serif`, szeryf: s => `bold ${s}px Georgia, "Playfair Display", serif`, kursywa: s => `italic bold ${s}px Georgia, serif` };

// ── Klocki do rysowania ──
function gwiazda(x, y, r, kol, rot = 0) { g.save(); g.translate(x, y); g.rotate(rot); g.beginPath(); for (let i = 0; i < 4; i++) { const a = i * TAU / 4; g[i ? 'lineTo' : 'moveTo'](Math.cos(a) * r, Math.sin(a) * r); g.quadraticCurveTo(0, 0, Math.cos(a + TAU / 4) * r, Math.sin(a + TAU / 4) * r); } g.fillStyle = kol; g.fill(); g.restore(); }
function promienie(x, y, r0, r1, n, kol, rot) { g.save(); g.translate(x, y); g.rotate(rot); g.fillStyle = kol; for (let i = 0; i < n; i++) { const a = i * TAU / n, b = TAU / n / 4; g.beginPath(); for (const [q, r] of [[a - b, r0], [a - b, r1], [a + b, r1], [a + b, r0]]) g.lineTo(Math.cos(q) * r, Math.sin(q) * r); g.fill(); } g.restore(); }
// Obrazek zakotwiczony środkiem dolnej krawędzi. Dół schowaj ok. 10% pod kadrem, bo sprężysty wjazd go podnosi.
function obrazek(i, x, y, h, rot = 0) { const im = IMG[i]; if (!im) return; const w = im.width * h / im.height; g.save(); g.translate(x, y); g.rotate(rot); g.drawImage(im, -w / 2, -h, w, h); g.restore(); }

// ── Układ słów: zdania z wierszami dopasowanymi do kadru ──
function uloz() {
  const S = D.slowa.filter(s => s.t.trim()), spojnik = w => w.replace(/[^\p{L}]/gu, '').length <= 3;
  let z = [];
  const zamknij = () => { if (z.length) ZD.push({ sl: z }); z = []; };
  S.forEach((s, i) => { z.push({ ...s }); const n = S[i + 1]; if (!n || /[.?!…]$/.test(s.t) || n.a - s.b > .7 || z.length >= 6) zamknij(); });
  const maxW = W * .84, mw = H > W ? 2 : 3;
  ZD.forEach((q, qi) => {
    const wiersze = []; let w = [];
    q.sl.forEach((s, i) => { s.t = s.t.replace(/[.,]$/, ''); s.k = spojnik(s.t) ? 'kursywa' : (i + qi) % 3 == 1 ? 'szeryf' : 'gruby'; if (s.k == 'gruby') s.t = s.t.toUpperCase(); s.r = s.k == 'kursywa' ? .55 : s.k == 'szeryf' ? .82 : 1; w.push(s); if (w.length >= mw || (s.k == 'gruby' && s.t.length > 8)) { wiersze.push(w); w = []; } });
    if (w.length) wiersze.push(w);
    let y = 0;
    for (const r of wiersze) {
      const mierz = f => r.map(s => (g.font = KROJ[s.k](s.r * f), g.measureText(s.t).width));
      let f = U * .24, m = mierz(f), odst = f * .16, sz = m.reduce((a, b) => a + b, 0) + odst * (r.length - 1);
      if (sz > maxW) { f *= maxW / sz; m = mierz(f); odst = f * .16; sz = m.reduce((a, b) => a + b, 0) + odst * (r.length - 1); }
      y += f * 1.0; let x = -sz / 2;
      r.forEach((s, i) => { s.f = s.r * f; s.w = m[i]; s.x = x + m[i] / 2; s.y = y; x += m[i] + odst; }); y += f * .12;
    }
    const maxH = H * .7, k = Math.min(1, maxH / y); q.h = y; q.sk = k;
    q.a = qi ? q.sl[0].a - .3 : 0; q.odw = qi % 3 == 2;
  });
  ZD.forEach((q, i) => q.b = ZD[i + 1] ? ZD[i + 1].a : D.czas);
}

function slowo(s, i, t, odw, nakl) {
  const wiek = t - s.a, on = wiek >= 0, p = cl(wiek / Math.max(.12, (s.b - s.a) * .92));
  const kol = odw ? (i % 2 ? J : K) : s.k == 'kursywa' ? A : (i % 2 ? J : P), duch = odw ? mix(P, K, .22) : mix(K, P, .42);
  const pop = on ? 1 + .2 * (1 - cl(wiek / .38)) ** 2 * Math.cos(wiek * 14) : .95;
  g.save(); g.translate(s.x, s.y - s.f * .36); g.scale(pop, pop); g.rotate(on ? (1 - cl(wiek / .4)) ** 2 * (i % 2 ? .07 : -.07) : 0);
  g.font = KROJ[s.k](s.f); g.textAlign = 'center'; g.textBaseline = 'alphabetic';
  // Fala: słowo rysowane w pionowych paskach przesuniętych sinusem.
  const n = 14, pas = s.w * 1.1 / n, rys = k => { g.fillStyle = k; for (let j = 0; j < n; j++) { const x = -s.w * .55 + j * pas; g.save(); g.beginPath(); g.rect(x - .5, -s.f * 1.4, pas + 1, s.f * 2.4); g.clip(); g.translate(0, s.f * .36 + s.f * .035 * Math.sin(TAU * j / n + t * 1.7 + i)); if (nakl) { g.lineWidth = s.f * .12; g.lineJoin = 'round'; g.strokeStyle = K; g.strokeText(s.t, 0, 0); } g.fillText(s.t, 0, 0); g.restore(); } };
  if (p < 1 && !nakl) rys(duch);
  if (on) { g.save(); g.beginPath(); g.rect(-s.w, -s.f * 2, s.w * .5 - s.w * .05 + s.w * 1.1 * p, s.f * 4); g.clip(); rys(kol); g.restore(); }
  if (on && wiek < .55) for (let j = 0; j < 5; j++) { const a = -2.6 + j * .55 + rnd(i + j) * .4, d = eo(wiek / .45); gwiazda(Math.cos(a) * (s.w * .5 + s.f * .3) * d, Math.sin(a) * s.f * .9 * d, s.f * .11 * (1 - wiek / .55), odw ? J : (j % 2 ? P : J), a); }
  g.restore();
}

// Tu rysuj to, o czym mówi zdanie `q` (numer `i`): t = czas fragmentu, tz = czas od początku zdania.
function rysunek(q, i, t, tz, odw) {
  if (i % 2 == 0) promienie(W / 2, H / 2, U * .34, W + H, 28, odw ? mix(P, K, .12) : mix(K, P, .16), t * .1);
  else for (let k = 0; k < 14; k++) { const r = U * (.012 + .03 * rnd(k + i)) * back(tz * 2.4 - k * .1) * (1 + .25 * Math.sin(t * 5 + k * 2)); if (r > 0) gwiazda(rnd(k * 3 + i) * W, rnd(k * 7 + i) * H, r, k % 3 ? J : (odw ? K : A)); }
}

function scena(q, i, t) {
  const nakl = D.tryb == 'overlay', odw = q.odw && !nakl, tz = t - q.a;
  g.fillStyle = nakl ? '#00ff00' : odw ? P : K; g.fillRect(-W, -H, W * 3, H * 3);
  if (!nakl) rysunek(q, i, t, tz, odw);
  g.save(); g.translate(W / 2, H / 2); const z = q.sk * (1 + .035 * cl(tz / 4)); g.scale(z, z); g.rotate(-.04 + .012 * Math.sin(t * .9)); g.translate(0, -q.h / 2);
  q.sl.forEach((s, k) => slowo(s, k, t, odw, nakl)); g.restore();
}

function wytnij(rodzaj, p) { g.beginPath(); if (rodzaj == 0) g.arc(W / 2, H / 2, Math.hypot(W, H) * .52 * eio(p), 0, TAU); else if (rodzaj == 1) for (let i = 0; i < 9; i++) { const w = W * eio(p * 1.6 - rnd(i + 4) * .6), h = H / 9; g.rect(i % 2 ? W - w : 0, i * h, w, h + 1); } else { const x = lerp(-H * .7, W, eio(p)); g.moveTo(0, 0); g.lineTo(x + H * .7, 0); g.lineTo(x, H); g.lineTo(0, H); } g.clip(); }

window.render = t => {
  g.setTransform(1, 0, 0, 1, 0, 0); g.globalAlpha = 1;
  if (!ZD.length) return scena({ sl: [], a: 0, h: 0, sk: 1 }, 0, t);
  let i = ZD.findIndex(q => t >= q.a && t < q.b); if (i < 0) i = ZD.length - 1;
  const p = (t - ZD[i].a) / .34;
  if (i && p < 1 && D.tryb != 'overlay') { scena(ZD[i - 1], i - 1, t); g.save(); wytnij(i % 3, p); scena(ZD[i], i, t); g.restore(); }
  else scena(ZD[i], i, t);
};
// Dla edytora: numer słowa pod punktem (x, y) w chwili t albo -1.
window.slowoPod = (x, y, t) => {
  let q = ZD.find(q => t >= q.a && t < q.b) ?? ZD.at(-1); if (!q) return -1;
  const z = q.sk * (1 + .035 * cl((t - q.a) / 4)), r = .04 - .012 * Math.sin(t * .9), a = (x - W / 2) / z, b = (y - H / 2) / z;
  const px = a * Math.cos(r) - b * Math.sin(r), py = a * Math.sin(r) + b * Math.cos(r) + q.h / 2;
  return q.sl.find(s => Math.abs(px - s.x) < s.w * .55 && py > s.y - s.f && py < s.y + s.f * .3)?.nr ?? -1;
};
// Można wywołać init() ponownie z nowymi danymi (szybki podgląd podczas pisania).
window.odNowa = true;
window.init = async d => {
  D = d; ZD = []; IMG = []; d.slowa.forEach((s, i) => s.nr = i); W = cv.width = d.szer; H = cv.height = d.wys; U = Math.min(W, H); [K, P, J, A] = d.styl.kolory;
  for (const s of d.grafiki) { const im = new Image(); im.src = s; await im.decode(); IMG.push(im); }
  await document.fonts.ready; uloz();
};
