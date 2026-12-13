#!/usr/bin/env python3
"""Produce the word-timestamps JSON consumed by `clipcaps`.

    pip install faster-whisper
    python tools/transcribe_to_words.py clip.mp4 -o words.json --model small --language pl
"""
import argparse
import json

from faster_whisper import WhisperModel

ap = argparse.ArgumentParser()
ap.add_argument("video")
ap.add_argument("-o", "--output", default="words.json")
ap.add_argument("--model", default="base")
ap.add_argument("--language", default=None)
ap.add_argument("--device", default="auto")
ap.add_argument("--compute-type", default="int8")
args = ap.parse_args()

model = WhisperModel(args.model, device=args.device, compute_type=args.compute_type)
segments, _ = model.transcribe(args.video, language=args.language,
                               word_timestamps=True, vad_filter=True)
words = [{"text": w.word.strip(), "start": round(w.start, 3), "end": round(w.end, 3)}
         for s in segments for w in (s.words or []) if w.word.strip()]
with open(args.output, "w", encoding="utf-8") as f:
    json.dump(words, f, ensure_ascii=False, indent=1)
print(f"{len(words)} words -> {args.output}")
