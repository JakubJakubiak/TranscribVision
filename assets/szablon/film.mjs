// Render fragmentu.  node film.mjs arkusz podglad.jpg 0.3,1.2,2.5   |   node film.mjs wideo klip.mp4
// Potrzebne: Node 18+, ffmpeg i Playwright (npm i playwright && npx playwright install chromium).
import fs from 'fs'; import http from 'http'; import path from 'path'; import { spawn, execSync } from 'child_process'; import { createRequire } from 'module'; import { fileURLToPath } from 'url';
const kat = path.dirname(fileURLToPath(import.meta.url)), [tryb, wyj, czasy] = process.argv.slice(2);
if (!['arkusz', 'wideo'].includes(tryb) || !wyj) { console.error('użycie: node film.mjs arkusz plik.jpg 0.5,1.5 | node film.mjs wideo klip.mp4'); process.exit(2); }
let pw; const miejsca = [kat + '/', process.cwd() + '/']; try { miejsca.push(execSync('npm root -g', { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim() + '/'); } catch {}
for (const m of miejsca) for (const n of ['playwright', 'playwright-core']) if (!pw) try { pw = createRequire(m)(n); } catch {}
if (!pw) { console.error('Brak Playwright. W tym katalogu uruchom: npm i playwright && npx playwright install chromium'); process.exit(3); }
const D = JSON.parse(fs.readFileSync(path.join(kat, 'dane.json'), 'utf8')), typ = { '.html': 'text/html', '.js': 'text/javascript', '.json': 'application/json', '.png': 'image/png', '.jpg': 'image/jpeg', '.jpeg': 'image/jpeg', '.webp': 'image/webp', '.svg': 'image/svg+xml' };
const srv = http.createServer((q, r) => { const f = path.normalize(path.join(kat, decodeURIComponent(q.url.split('?')[0]))); if (!f.startsWith(kat + path.sep) || !fs.existsSync(f)) { r.statusCode = 404; return r.end(); } r.setHeader('content-type', typ[path.extname(f).toLowerCase()] ?? 'application/octet-stream'); r.end(fs.readFileSync(f)); });
await new Promise(r => srv.listen(0, '127.0.0.1', r));
let b; try { b = await pw.chromium.launch(); } catch { b = await pw.chromium.launch({ channel: 'chrome' }); }
const s = await b.newPage(); let blad = null; s.on('pageerror', e => { blad = e.message; }); s.on('console', m => m.type() == 'error' && console.error(m.text()));
await s.goto(`http://127.0.0.1:${srv.address().port}/index.html`); await s.evaluate(d => init(d), D);
const jpg = async (d, f) => fs.writeFileSync(f, Buffer.from(d.split(',')[1], 'base64'));
if (tryb == 'arkusz') {
  const t = (czasy ?? '').split(',').filter(Boolean).map(Number); if (!t.length) for (let i = 0; i < 8; i++) t.push(D.czas * (i + .5) / 8);
  await jpg(await s.evaluate(t => { const c = document.getElementById('c'), k = Math.min(4, t.length), w = c.width > c.height ? 480 : 300, h = w * c.height / c.width, o = document.createElement('canvas'); o.width = k * w; o.height = Math.ceil(t.length / k) * h; const x = o.getContext('2d'); t.forEach((q, i) => { render(q); x.drawImage(c, i % k * w, Math.floor(i / k) * h, w - 3, h - 3); }); return o.toDataURL('image/jpeg', .9); }, t), wyj);
} else {
  const fps = D.fps[0] / D.fps[1], n = Math.max(1, Math.round(D.czas * fps)), tmp = wyj + '.tmp.mp4';
  // JPEG z przeglądarki to pełny zakres i macierz bt601; film ma mieć bt709, inaczej kolory (i zielony klucz) się przesuną.
  const ff = spawn('ffmpeg', ['-y', '-loglevel', 'error', '-f', 'image2pipe', '-c:v', 'mjpeg', '-framerate', `${D.fps[0]}/${D.fps[1]}`, '-i', '-', '-vf', 'scale=in_range=full:out_range=tv:in_color_matrix=bt601:out_color_matrix=bt709,format=yuv420p', '-c:v', 'libx264', '-crf', '16', '-preset', 'veryfast', '-color_range', 'tv', '-colorspace', 'bt709', '-color_primaries', 'bt709', '-color_trc', 'bt709', '-movflags', '+faststart', tmp], { stdio: ['pipe', 'inherit', 'inherit'] });
  const koniec = new Promise((ok, zle) => { ff.on('error', () => zle(new Error('nie można uruchomić ffmpeg'))); ff.on('close', c => c ? zle(new Error('ffmpeg zakończył się błędem ' + c)) : ok()); }); koniec.catch(() => {}); ff.stdin.on('error', () => {});
  for (let i = 0; i < n && !blad; i++) { const d = await s.evaluate(t => { render(t); return document.getElementById('c').toDataURL('image/jpeg', .95); }, i / fps); if (!ff.stdin.write(Buffer.from(d.split(',')[1], 'base64'))) await Promise.race([new Promise(r => ff.stdin.once('drain', r)), koniec]); }
  ff.stdin.end(); await koniec; if (!blad) fs.renameSync(tmp, wyj);
}
await b.close(); srv.close(); if (blad) { console.error('Błąd w scena.js: ' + blad); process.exit(1); } console.log(path.resolve(wyj));
