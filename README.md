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
