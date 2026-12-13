# clipcaps

Narzędzie w Rust inspirowane OpusClip Captions: automatyczne, stylizowane napisy
wypalane w wideo, kadr 9:16 pod Shorts/Reels/TikTok i eksport SRT.

## Wymagania
- Rust (cargo) 1.75+
- `ffmpeg` / `ffprobe` w PATH (z libass, czyli filtrem `ass`)
- Python + `faster-whisper` do transkrypcji (lub dowolny inny transkrybent zwracający znaczniki czasu słów)

## Build
```bash
cargo build --release
# binarka: target/release/clipcaps
```

## Użycie
```bash
# 1. transkrypcja -> words.json
python tools/transcribe_to_words.py clip.mp4 -o words.json --model small --language pl

# 2. napisy w stylu karaoke, kadr pionowy 1080x1920
clipcaps clip.mp4 -w words.json --vertical --style karaoke -o short.mp4

# 3. fragment 12.5s–45s, styl pop, tylko SRT
clipcaps clip.mp4 -w words.json --start 12.5 --end 45 --style pop -o part.mp4
clipcaps clip.mp4 -w words.json --srt-only -o clip.mp4
```

Style: `karaoke` (słowa podświetlane w trakcie mówienia), `pop` (animacja skali),
`classic` (białe napisy na półprzezroczystym tle). Pozycja: `--position bottom|center|top`.

## Interfejs w przeglądarce (plik MP4 z dysku)
```bash
target/release/clipcaps --serve            # http://127.0.0.1:8080
```
Wybierz plik `.mp4` (do 4 GB), ustaw długość fragmentu (domyślnie **59 s**, żeby mieściły się w Shorts),
styl i model. Program: zapisuje plik → transkrybuje → tnie na fragmenty →
wypala napisy w każdym fragmencie i daje linki do MP4 oraz SRT.

Wymaga: `ffmpeg`/`ffprobe` oraz `python3` z `faster-whisper`. Pliki zadań trafiają do katalogu `jobs/` (`--jobs-dir`).

## Format words.json
```json
[{"text": "To", "start": 0.50, "end": 0.90}, {"text": "jest", "start": 0.90, "end": 1.30}]
```

## Testy
```bash
cargo test
```

## Co dalej (poza zakresem tej wersji)
- Wbudowana transkrypcja w Rust (`whisper-rs`) zamiast skryptu Python
- Wykrywanie najciekawszych fragmentów (scoring) i automatyczne cięcie klipów
- Edycja tekstu napisów i interfejs webowy

## Wersja portable (Windows)
Paczka zawiera:
- `clipcaps.exe` — program
- `ffmpeg\bin\` — ffmpeg i ffprobe (BtbN, GPL)
- `python\` — Python 3.12 (portable, NuGet) z `faster-whisper` w `python\Lib\site-packages`
- `tools\transcribe_to_words.py` — skrypt transkrypcji

Wszystko rozpakowane do jednego folderu i uruchamiane przez `clipcaps.exe --serve` (lub `start-ui.bat`).
Nie trzeba instalować niczego w systemie. Model Whisper pobiera się przy pierwszym użyciu (wymaga internetu).

## Windows: program się nie uruchamia / nie działa
- **Okno SmartScreen „Windows chronił ten komputer”**: kliknij „Więcej informacji” → „Uruchom mimo to” (plik nie jest podpisany cyfrowo).
- **„nie znaleziono `ffmpeg`”**: zainstaluj ffmpeg (`winget install Gyan.FFmpeg`), otwórz nowe okno terminala i uruchom ponownie.
- **„nie znaleziono Python” / „Python was not found”**: `python` w Windows bywa atrapą ze Sklepu Microsoft. Zainstaluj Python 3 z python.org (zaznacz „Add to PATH”), potem w wierszu poleceń `pip install faster-whisper`.
  Program sam szuka działającego `py -3`, `python` lub `python3`. Można też ustawić zmienną `CLIPCAPS_PYTHON` na pełną ścieżkę do `python.exe`.
- **„nie mogę uruchomić serwera na 127.0.0.1:8080”**: port jest zajęty. Uruchom z innym adresem: `clipcaps.exe --serve --addr 127.0.0.1:8090`.
- Błędy przy starcie zostają widoczne w oknie, które czeka na Enter.
