# TranscribVision (Rust)

Napisy do wideo, od zera w Rust. Wczytujesz film, wybierasz język (albo tłumaczenie na angielski) i kolory, klikasz **Transkrybuj**:

![Okno aplikacji](docs/okno.png)

- **Transkrypcja**: whisper.cpp przez `whisper-rs`, na karcie graficznej (Metal na Macu, Vulkan lub CUDA na Windows) albo na procesorze, z czasami pojedynczych słów. Postęp widać krok po kroku: wczytanie modelu, rozpoznawanie mowy z ostatnimi słowami i pozostałym czasem, dopasowanie słów, mówcy. Pole **Słownik** podpowiada nazwy własne i trudne słowa. Modele ggml pobiera się w aplikacji (polecany `large-v3-turbo-q5_0`, 547 MB) do `~/Library/Application Support/TranscribVision/models`.
- **Drugi silnik: tinyasr** (na liście modeli). [tinyasr](https://github.com/dkaraush/tinyasr) liczy na samym procesorze, pobiera 30–40 MB na język zamiast 547 MB i zna 75 języków. Sam wykrywa język, a pole **Słownik** też działa. Nie tłumaczy na angielski; do tego wybierz Whisper.
- **Wycinanie pauz**: granice słów są dociągane do rzeczywistego dźwięku (energia RMS), potem cisza dłuższa niż próg jest wycinana, z zapasem po bokach. „Yyy/eee” usuwa się jednym przyciskiem, a pojedyncze słowa prawym przyciskiem.
- **Szybki podgląd**: odtwarzanie od razu bez wyciętych fragmentów, w tempie 1× / 1,5× / 2×. Obraz składa shader WGSL (YUV→RGB i nałożenie napisów) w egui + wgpu.
- **Animowane napisy**: Pop, Karaoke, Ramka pod słowem, Słowo po słowie, Tylko kolor. Aktywne słowo jest podświetlane kolorem mówcy, a mówców wykrywa się automatycznie (MFCC + k-średnich). Mówcę można też zmienić ręcznie (bardzo krótkie wtrącenia typu „Nice.” warto sprawdzić).
- **Montaż jak w CapCut**: oś czasu z miniaturami klatek, falą dźwięku i ścieżką napisów. Klipy przeciąga się myszką (reszta sama się rozsuwa, bez dziur), przycina ciągnięciem krawędzi (z przyciąganiem do granic słów i głowicy), tnie klawiszem `S`, duplikuje `⌘D`, usuwa `Delete`; `⌘Z` / `⇧⌘Z` cofa i ponawia. Napisy idą za klipami, a pauzy wycinają się dalej wewnątrz klipów. Zoom: `⌘` + kółko lub gest, `⇧←/→` skok o sekundę.
- **Montaż AI** (osobna zakładka): zaznaczasz krótki fragment, opisujesz scenę i oddajesz go AI. Gotowy klip podmienia tylko ten kawałek obrazu (albo nakłada grafikę z zielonego tła), dźwięk i reszta filmu zostają. Style do wyboru: Kinetyczny (domyślny), Czysty, Shorts, Kinowy, Komiks i Własny.
- **Edytor napisów na obrazie**: gotową scenę otwierasz w przeglądarce, klikasz słowo i je poprawiasz. Zmienisz też czasy i kolory, a „Zapisz do filmu” podmienia klip. Nie potrzeba do tego Node ani ffmpeg.
- **Pobieranie filmów** z YouTube i innych stron (przez `yt-dlp`), od razu do montażu.
- **Serwer MCP**: Claude, Codex, Cursor i inne AI widzą fragmenty, oglądają klatki, podłączają klipy i pomagają w zwykłym montażu.
- **Eksport**: MP4 (H.264 + AAC) z wypalonymi napisami i wyciętymi pauzami, do tego SRT zwykły i SRT z kolorowym słowem.
- **Cięcia do innego programu** (przycisk **Cięcia ▾**): te same fragmenty co w eksporcie (montaż z osi czasu i wycięte pauzy) jako lista cięć, którą wczytujesz w swoim programie montażowym przez *Plik → Importuj*, z oryginalnym filmem w pełnej jakości:
  - `film_ciecia.edl` (EDL CMX 3600): Premiere Pro, DaVinci Resolve, Avid, Vegas;
  - `film_ciecia.fcpxml` (FCPXML 1.10): Final Cut Pro, DaVinci Resolve;
  - `film_ciecia_premiere.xml` (XML Final Cut 7): Premiere Pro, DaVinci Resolve, Kdenlive.
  
  EDL można też skopiować do schowka. W trybie bez okna: `--cutlist`.

Demo: rozmowa dwóch osób przepuszczona przez program. Pauzy wycięte (51 s → 41 s), aktywne słowo świeci kolorem mówcy (żółty / niebieski). Pełne wideo z dźwiękiem jest w [Releases](https://github.com/JakubJakubiak/TranscribVision/releases).

![Demo](docs/demo.gif)

<sub>Tło: „Minecraft Parkour Gameplay No Copyright”, kanał Orbital - No Copyright Gameplay ([YouTube](https://www.youtube.com/watch?v=u7kdVe8q5zs)), licencja CC BY. Głosy w demo pochodzą z syntezy mowy macOS.</sub>

> Poprzednia wersja w Pythonie (stable-ts + moviepy + tkinter) jest na gałęzi [`old-version`](https://github.com/JakubJakubiak/TranscribVision/tree/old-version).

Cały tor mediów jest w czystym Rust, bez ffmpeg: dekodery H.264/HEVC, enkoder H.264, AAC i MP4 pochodzą z [craft-libs](https://github.com/storytold/craft-libs) (twórcy FilmCraft, MIT/Apache-2.0).

## Sprawdzone (M5, model large-v3-turbo q5)

- Polskie nagranie 17,7 s z dwoma głosami i wstawionymi pauzami: tekst bezbłędny, transkrypcja **~3 s na GPU**. Wycięto 3,6 s ciszy, a wynik transkrybuje się ponownie słowo w słowo, więc nic nie jest ucięte. Mówcy przypisani poprawnie.
- Angielskie demo: 39 słów, poprawnie.
- tinyasr (procesor, 4 wątki) i large-v3-turbo q5 (GPU) na 10 minutach ludzkich nagrań ze zbioru FLEURS:

  | | tinyasr | Whisper large-v3-turbo q5 |
  |---|---|---|
  | czas transkrypcji 10 min | **ok. 5 s** | ok. 47 s |
  | błędne słowa, polski | 8,7% | **7,7%** |
  | błędne słowa, angielski | 6,4% | **4,4%** |

  Błędy liczone zdanie po zdaniu (59 zdań po polsku, 58 po angielsku).
- Czasy słów: DTW whisper.cpp (dokładne początki) i dociągnięcie do energii dźwięku (końce przed pauzą, spóźnione początki).
- Uwaga: `set_abort_callback_safe` w whisper-rs 0.16 ma błąd (losowe „przerwij” → `GenericError(-6)` „failed to encode”), dlatego program używa własnego wywołania na `AtomicBool`. Gdy GPU zawiedzie, transkrypcja sama przechodzi na CPU.

## Pobranie

Gotowe wersje są w [Releases](https://github.com/JakubJakubiak/TranscribVision/releases):

- **macOS (Apple Silicon):** `TranscribVision-…-macos-arm64.zip`. Transkrypcja idzie na GPU (Metal). Aplikacja nie jest podpisana, więc przy pierwszym uruchomieniu kliknij ją prawym przyciskiem → **Otwórz**.
- **Windows (x64):** rozpakuj i uruchom `TranscribVision.exe`. Program nie jest podpisany, więc SmartScreen może pokazać ostrzeżenie: **Więcej informacji → Uruchom mimo to**.
  - `…-windows-x64-gpu.zip` — transkrypcja na karcie graficznej przez Vulkan (NVIDIA, AMD, Intel; wystarczy zwykły sterownik karty). Kilka razy szybciej niż CPU.
  - `…-windows-x64-cpu.zip` — tylko procesor, gdy wersja gpu się nie uruchamia (brak sterownika Vulkan, np. maszyna wirtualna).

W panelu **Transkrypcja → Liczy na** wybierasz kartę graficzną albo procesor. Po zakończeniu pasek stanu pokazuje czas, ile razy szybciej niż długość nagrania i na czym liczono.

**Co przyspiesza transkrypcję:** karta graficzna (największa różnica: na M5 51 s nagrania w 7 s na GPU, 26 s na CPU), mniejszy model (`base`, `small` są kilka razy szybsze, ale słabsze), wyłączone „Dokładniej (wolniej)”. Na procesorze program używa wszystkich rdzeni (do 16 wątków).

## Uruchomienie ze źródeł

```bash
brew install cmake          # potrzebny do zbudowania whisper.cpp
cargo run --release         # okno
cargo run --release -- film.mp4

# Windows / Linux z kartą graficzną:
cargo build --release --features vulkan   # potrzebny Vulkan SDK (NVIDIA, AMD, Intel)
cargo build --release --features cuda     # potrzebny CUDA Toolkit (tylko NVIDIA, najszybsze)
```

Tryb bez okna (testy, skrypty):

```bash
transcribvision cli film.mp4 --model large-v3-turbo-q5_0 --lang pl --speakers 2 --anim pop --out wynik.mp4
transcribvision cli film.mp4 --model tinyasr --lang auto   # drugi silnik, model pobierze się sam
transcribvision gpus                       # lista kart graficznych
transcribvision cli film.mp4 --model base --cpu   # albo --gpu 1
```

Projekt (słowa, styl, cięcia) zapisuje się obok filmu jako `film.napisy.json` i wczytuje automatycznie.

## Montaż AI i MCP

1. Otwórz film i przejdź do zakładki **Montaż AI**. Ustaw głowicę, naciśnij `I` (początek) i `O` (koniec), opisz scenę, kliknij **Dodaj fragment**. Do fragmentu możesz dołączyć grafiki, np. postać.
2. Raz podłącz program do swojego AI. W karcie **Połącz z Claude i innymi** skopiuj komendę dla Claude Code albo konfigurację JSON. Komenda wygląda tak:

```bash
claude mcp add --scope user transcribvision -- "/ścieżka/do/TranscribVision.app/Contents/MacOS/TranscribVision" mcp
```

3. Skopiuj polecenie „zrób fragmenty” i wklej je w AI. Zmiany pojawiają się w oknie na żywo, `⌘Z` je cofa.

### Poprawianie napisów w gotowym klipie

W zakładce **Montaż AI** napisy gotowej sceny są w prawym panelu. Podczas pisania obraz obok od razu pokazuje nowy układ. Popraw słowo, naciśnij Enter i kliknij **Zapisz do filmu**; po zaznaczeniu kawałka (`I`, `O`) widać tylko jego słowa. Zapis w tle korzysta z Chrome, Edge, Brave albo Chromium, a bez nich otwiera zwykłą kartę przeglądarki.

Podgląd na żywo i klikanie słów na filmie otwiera **Edytuj napisy na obrazie**. Gdy fragment nie ma jeszcze sceny, przycisk **Zrób scenę ze słów i edytuj** utworzy ją z szablonu w wybranym stylu, bez AI. Poprzednie klipy zostają na dysku, więc `⌘Z` w programie przywraca starszą wersję. Edytor działa tylko na Twoim komputerze i tylko przy włączonym programie.

Bez okna programu: `transcribvision edytor film.mp4 1` (numer fragmentu).

AI dostaje instrukcję [docs/MONTAZ_AI.md](docs/MONTAZ_AI.md) i działający szablon sceny (`assets/szablon`). Do renderowania szablonu potrzebne są Node 18+, ffmpeg i Playwright. Sam program nadal nie potrzebuje ffmpeg.

Przy włączonym połączeniu z AI projekt zapisuje się sam (`film.napisy.json`), a pliki fragmentów trafiają do `film.montaz/` obok filmu.

Pobieranie bez okna: `transcribvision pobierz <adres> [katalog]`. Pobieraj tylko filmy, do których masz prawa.

## Moduły

| Plik | Co robi |
|---|---|
| `media.rs` | MP4/MOV → klatki YUV 4:2:0 (H.264, HEVC 8/10-bit, obrót), audio → f32, resampling do 16 kHz |
| `transcribe.rs` | whisper-rs, katalog i pobieranie modeli, dopasowanie granic słów do dźwięku |
| `tiny.rs` + `vendor/tinyasr` | silnik tinyasr: języki, pobieranie i sprawdzanie modeli, transkrypcja na CPU |
| `speakers.rs` | rozpoznawanie mówców bez modelu |
| `cutlist.rs` | lista cięć: EDL, FCPXML, XML Premiere |
| `project.rs` | słowa, styl, wycinanie pauz, oś czasu źródło↔wynik, plansze napisów, SRT |
| `render.rs` | rasteryzacja czcionki, obrys (transformata odległości), cień, animacje; nakładanie na YUV |
| `preview.rs` + `preview.wgsl` | podgląd na GPU |
| `player.rs` | dźwięk przez cpal (zegar), dekodowanie obrazu w wątku |
| `export.rs` | eksport MP4 |
| `app.rs` | interfejs egui |
| `montaz.rs` | zakładka Montaż AI, wymiana zmian z AI na żywo |
| `shots.rs` | podmiana fragmentu klipem, nakładka z zielonego tła |
| `styles.rs` | style montażu AI |
| `edytor.rs` + `assets/edytor.html` | edytor sceny w przeglądarce, zapis sceny w tle, kodowanie klipu |
| `mcp.rs` | serwer MCP (stdio) |
| `link.rs` | wspólny plik projektu okna i MCP |
| `yt.rs` | pobieranie przez yt-dlp, łączenie obrazu z dźwiękiem |
