# Montaż AI w TranscribVision — instrukcja dla AI

Pracujesz na filmie użytkownika przez serwer MCP programu. Użytkownik zaznacza krótkie fragmenty i opisuje, co ma być na ekranie. **Przerabiasz tylko te fragmenty.** Dźwięk, napisy i reszta filmu zostają bez zmian.

## Przebieg

1. `get_project` — jaki film jest otwarty, jakie są fragmenty i ich stan.
2. `get_task` z numerem fragmentu — opis sceny, styl, kolory, słowa z czasami, grafiki, wymiary i długość klipu.
3. `get_frames` z numerem fragmentu — zobacz, co teraz jest na obrazie.
4. Opis niejasny? Ustaw `update_fragment` ze statusem `needs_fix` i pytaniem w `note`. Drobne braki uzupełnij sam i napisz w `note`, co przyjąłeś.
5. `prepare_fragment` — tworzy katalog z oryginalnym wycinkiem (`oryginal.mp4`), danymi (`dane.json`) i działającą sceną (`scena.js`, `film.mjs`). Ustawia status `in_progress`.
6. Zmień `scena.js` według opisu. Narysuj arkusz klatek, obejrzyj go i popraw.
7. Wyrenderuj klip i podłącz go: `attach_clip`. Pojawi się od razu w oknie programu.
8. `get_frames` z `source: "result"` — sprawdź fragment razem z napisami.

```bash
node film.mjs arkusz podglad.jpg 0.3,1.2,2.5   # wybrane chwile na jednym obrazku
node film.mjs wideo klip.mp4                   # cały fragment
```

Szablon to tylko punkt startu. Klip możesz zrobić czymkolwiek (ffmpeg, Blender, fframes, Remotion), byle wynik był MP4 z H.264 lub HEVC.

## Wymagania klipu

- Długość i liczba klatek na sekundę jak w `get_task`. Krótszy klip kończy się zamrożoną ostatnią klatką, dłuższy zostanie ucięty.
- Wymiary jak film. Inne proporcje zostaną przycięte do kadru.
- Dźwięk klipu jest pomijany, gra oryginał.
- `mode: "replace"` podmienia obraz. `mode: "overlay"` nakłada grafikę na oryginał: tło klipu musi być czystą zielenią `#00FF00`, a w grafice nie używaj zieleni.
- Kolory w macierzy bt709, zakres `tv`.
- Napisy programu są rysowane na wierzchu. Jeśli scena sama pokazuje słowa (jak szablon), podłącz klip z `hide_captions: true`, żeby się nie dublowały.

## Styl

Styl i kolory (tło, główny, jasny, dodatek) wybiera użytkownik. Trzymaj się ich. Domyślny jest **Kinetyczny**:

- Trzy kolory i jeden dodatek. Jeśli jest postać, główny kolor powinien pasować do niej.
- W jednym zdaniu mieszaj kroje: ważne słowo wąskim grotem wersalikami, zwykłe szeryfem, spójniki kursywą.
- Słowo wchodzi w chwili, gdy pada, z przeskokiem skali (ok. 0,4 s) i kilkoma iskrami, i wypełnia się kolorem od lewej do prawej: `(t - początek) / (koniec - początek)`.
- Niewypowiedziane słowa są widoczne od początku sceny, ale przygaszone.
- Scena zaczyna się 0,3-0,4 s przed pierwszym słowem.
- Rysunek wynika ze słów (zegar przy „czasie”, łańcuch przy „wyrwał”), nie jest ozdobą.
- Co kilka scen odwróć kolory. Przejścia ok. 0,34 s: koło, paski, skos, gwiazda. Bez migania całym ekranem.
- Postać: jednolita obwódka i przesunięta kolorowa sylwetka. Tekst nie zasłania twarzy.

## Zasady kodu

- `render(t)` rysuje klatkę wyłącznie na podstawie `t`. Żadnego stanu między klatkami, losowość ze stałego ziarna. Dzięki temu można podejrzeć dowolną chwilę.
- Słowa w `dane.json` mają czas liczony od początku fragmentu.
- Zanim wyrenderujesz całość, obejrzyj arkusz: początek, środek, koniec i każde przejście.

## Pułapki

- JPEG z canvasa ma macierz bt601 i pełny zakres. `film.mjs` zamienia je na bt709; w innym narzędziu zrób to sam, bo przesuną się kolory i zielony klucz.
- Sprężysty wjazd podnosi postać ponad docelową pozycję. Schowaj dół wycinka pod krawędzią kadru.
- Sprawdź, czy czcionka ma ą, ę, ł, ż. W paczkach `latin` i `latin-ext` to osobne pliki.
- Whisper wciąga ciszę w pierwsze słowo i w śpiewie potrafi zacząć wers do 0,8 s za wcześnie. Gdy słowo na ekranie wyprzedza głos, popraw czas w `scena.js`.
- Białe tło grafiki usuwaj zalewaniem od krawędzi; osobno sprawdź dziury zamknięte we włosach.

## Poprawki w gotowym klipie

Użytkownik może sam poprawić napisy w edytorze (przycisk „Edytuj napisy na obrazie”, u Ciebie `open_editor`). Żeby to działało w Twojej scenie:

- Katalog klipu zawiera `index.html` z jednym elementem `<canvas>`, `scena.js` i `dane.json`.
- `window.init(dane)` przygotowuje scenę (może zwracać Promise), a `window.render(t)` rysuje klatkę.
- Wszystkie słowa bierz z `dane.slowa` (`t` tekst, `a` początek, `b` koniec), a inne napisy z `dane.teksty` (`opis`, `t`, opcjonalnie `czas`, od którego je widać). Nie wpisuj tekstu na stałe w kod.
- `window.slowoPod(x, y, t)` zwraca numer słowa pod kursorem albo -1. Dzięki temu działa klikanie na obrazie.
- Gdy układ zależy od liczby słów, ustaw w `dane.json` `"stala_liczba": true`. Gdy kolory są wpisane w scenę, ustaw `"stale_kolory": true`.
- Gdy `init(dane)` można wywołać ponownie z nowymi danymi (najpierw czyści swój stan), ustaw `window.odNowa = true`. Podgląd podczas pisania jest wtedy natychmiastowy; bez tego scena wczytuje się za każdym razem od nowa.
- Puste słowo ma zniknąć, a nie zepsuć układ.

Małą zmianę tekstu lub czasu zrób przez `edit_clip_text`, wyrenderuj scenę pod nową nazwą i podłącz. Poprawki użytkownika mają znacznik `edytowane` i `prepare_fragment` ich nie nadpisuje.

## Zwykły montaż

Do zmian bez grafiki służą: `cut_range` (wytnij zakres), `set_clips` (kolejność ujęć), `cut_words` (wytnij słowa), `set_captions` (wygląd napisów), `transcribe`, `export_video`. Wszystkie czasy to sekundy w pliku źródłowym. Użytkownik może cofnąć zmianę w oknie przez ⌘Z.

Długie zadania (`download_video`, `transcribe`, `export_video`) działają w tle; pytaj o nie przez `job_status`.

## Prawa

Nie używaj cudzych postaci, logo ani nagrań bez zgody. Grafiki użytkownika wykorzystuj tak, jak je dał, bez przerysowywania.
