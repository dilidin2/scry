---
name: scry
description: Turn a TikTok, Instagram or YouTube link into an LLM-readable report (metadata, timestamped transcript, comments, like-based consensus, optional VLM frame analysis). Use whenever the user shares a TikTok/Instagram/YouTube URL — video, reel, post, photo or carousel — and wants its content, transcript, summary or analysis, even if they never mention scry by name.
---

# scry

scry downloads the media from a social link and writes a report (`.md` + `.json`) to `/tmp/scry/output/`. Run the pipeline, read the `.md` report, and answer from it.

## Commands

```bash
scry tiktok <url>              # browser-free (curl-impersonate)
scry instagram <url>           # reel or post (video/photo/carousel)
scry youtube <url>             # video
scry youtube search "<query>"  # search results, numbered list
scry auto <url>                # detect the platform from the URL
```

## Reading the report

The last stdout line says where the report was saved:
`Report saved to: /tmp/scry/output/<timestamp>-<platform>-<id>.md`.
Read that file. Sections: caption/description, stats, Transcript (timestamped
segments `[mm:ss.xxx --> mm:ss.xxx]`), Media files, Top comments, Consensus
(like-based comment analysis), Failed steps (if any).
The `.json` next to it has the same data machine-readable (`stt.segments[]`
carries the timestamps).

## Reading images directly

The downloaded media is plain files on disk (paths are listed in the report,
under `/tmp/scry/downloads/<platform>-<id>/`). If you know you can read images
directly and the user has not asked for scry's VLM — e.g. "use scry's built-in
VLM", "analyze it with --frames", "use --scenes", "run the local vision
model", "use --gpu" —
then just read the image files yourself instead of passing `-v` or `--frames`:
it is faster and usually better than the small local model. This also applies
to the frames a `--frames` run extracts
(`/tmp/scry/downloads/youtube-<id>/frames/at_NN.jpg`). Use scry's VLM when the
user explicitly asks for it, when you cannot read images yourself, or when the
analysis has to end up inside the report.

## Long-form YouTube (videos >10 min)

STT is skipped by default on long videos — transcribing 44 min of audio takes
~15 min of CPU. The report notes it under "Failed steps". Workflow:

1. `scry youtube <url> --long-form` → full timestamped transcript (slow, expected).
2. Read the transcript and pick the moments that matter.
3. `scry youtube <url> -v --frames 00:01:30,5:00` → the VLM describes the frame
   at each timestamp, labeled `[@ HH:MM:SS]`. This reuses the existing download
   and skips STT, so it is fast. Run it again with other timestamps as needed.
4. Or let scry pick the moments: `scry youtube <url> -v --scenes` → scene
   detection (ffmpeg `scdet`) finds the visual cuts and the VLM describes up
   to `--max-scenes` (default 10) of them, spread across the timeline
   (highest-scoring cut per time bucket). Scene detection itself is cheap
   (~1.5 min for a 44-min AV1 video); the cost is the VLM inference per scene
   (~20 s each on CPU).

Timestamps accept `HH:MM:SS`, `MM:SS`, or plain seconds.

## Useful options

- `--json` — JSON report on stdout (logs go to stderr).
- `-v/--vision` — enable the local VLM (off by default; master switch).
  Required for `--frames`, `--scenes` and `--gpu`.
- `--gpu` — run the VLM on the GPU instead of CPU (requires `-v`).
- `--scenes` — VLM at scene changes instead of 3-frame sampling (requires
  `-v`; skips STT, reuses the download on YouTube).
- `--scene-threshold N` — scdet sensitivity for `--scenes` (default 10; higher
  = fewer, stronger cuts).
- `--max-scenes N` — cap on scenes analyzed by `--scenes` (default 10).
- `--max-comments N` (default 30), `--no-comments`.
- `--no-stt`, `--stt-model tiny|base|small|medium|large-v3`, `--language <code>`.
- `--cookies <file>` (Netscape), `--headful` (visible browser), `--export-cookies <file>`.
- `--tiktok-comments` — TikTok comments via the internal API (off by default).

## Setup (once)

`scry setup --all` installs Chromium, curl-impersonate, whisper.cpp + model,
and the VLM model. Instagram/YouTube need valid cookies in
`~/.config/scry/<platform>_cookies.txt`; if a run dies on a login wall, re-run
with `--headful`, log in manually, then re-run with `--export-cookies` to save.

## Gotchas

- Exit codes: 0 ok, 1 pipeline error, 2 usage/URL error, 3 missing dependency.
- Music-only videos: the report says "No speech detected in the video (VAD)" —
  that is correct, not an error.
- Photos and carousels have no transcript (STT is skipped automatically).
- Reports are per-run under `/tmp/scry/output/`; downloads persist in
  `/tmp/scry/downloads/` and are reused by `--frames`.