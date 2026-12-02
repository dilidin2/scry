# scry

Turns TikTok, Instagram and YouTube links into **LLM-readable reports**: metadata, caption, timestamped transcript, downloaded media, top comments, like-based comment consensus, and optional local VLM frame analysis. Everything runs locally — no API keys.

## Requirements

- Rust toolchain (`cargo`)
- C++ toolchain: `g++`, `cmake`, `make` (one-time builds of whisper.cpp and llama.cpp during `scry setup`)
- `git`, `ffmpeg`
- Network access for one-time model downloads

## Installation

```bash
cargo build --release          # binary: target/release/scry
cargo install --path .        # or: copy target/release/scry into your PATH

scry setup --all               # everything: browser + curl-impersonate + STT + VLM
```

Individual setup steps (each is idempotent):

| Command | Installs |
|---|---|
| `scry setup` | Chromium (Playwright) + curl-impersonate (browser-free TikTok pipeline) |
| `scry setup --stt` | whisper.cpp (`whisper-cli`) + the `small` model (~488 MB) |
| `scry setup --vision` | llama.cpp (`llama-mtmd-cli`) + Qwen3.5-0.8B models (~1 GB) |
| `scry setup --all` | all of the above |

## Quick start

```bash
scry tiktok    "https://www.tiktok.com/@user/video/123..."
scry instagram "https://www.instagram.com/reel/ABC.../"
scry youtube   "https://www.youtube.com/watch?v=..."
scry youtube search "guess the elo"
scry auto      "https://..."        # detect the platform from the URL
```

Each run prints `Report saved to: /tmp/scry/output/<timestamp>-<platform>-<id>.md` — read that file (a `.json` with the same data sits next to it).

## Cookies (Instagram / YouTube)

Instagram and YouTube need a logged-in session. Cookies live in Netscape format at:

```
~/.config/scry/instagram_cookies.txt
~/.config/scry/youtube_cookies.txt
~/.config/scry/tiktok_cookies.txt
```

To (re)create them: run any pipeline with `--headful`, log in manually in the visible browser, then re-run with `--export-cookies ~/.config/scry/<platform>_cookies.txt`. TikTok works without a browser (curl-impersonate) but still uses the cookie file when present.

## Commands

| Command | Description |
|---|---|
| `scry tiktok <url>` | TikTok pipeline (browser-free; videos and photo posts) |
| `scry instagram <url>` | Instagram pipeline (reels, posts, carousels) |
| `scry youtube <url>` | YouTube video pipeline |
| `scry youtube search <query>` | Search results (top 10, numbered list) |
| `scry auto <url>` | Detect the platform from the URL and run it |
| `scry skill` | Install the scry AI-agent skill to `~/.agents/skills/scry/SKILL.md` |
| `scry setup [...]` | One-time dependency/model installation (see above) |
| `scry --version` | Version |

## Common options

| Option | Meaning |
|---|---|
| `--max-comments N` | Max comments to scrape (default 30) |
| `--no-comments` / `--no-download` / `--no-stt` | Skip that step |
| `--stt-model tiny\|base\|small\|medium\|large-v3` | STT model (default `small`) |
| `--language <code>` | Force the transcript language (default: auto-detect) |
| `-v` / `--vision` | Enable the local VLM (off by default; master switch — required for `--frames`, `--scenes`, `--gpu`) |
| `--gpu` | Run the VLM on the GPU (requires `--vision`; only if your llama.cpp build supports it) |
| `--cookies <file>` | Use a specific Netscape cookie file |
| `--headful` | Visible browser (to solve login/challenges by hand) |
| `--export-cookies <file>` | Save the session cookies (Netscape) at the end |
| `--tiktok-comments` | Scrape TikTok comments via the internal API (off by default) |
| `--long-form` | Allow full STT on videos longer than 10 minutes |
| `--frames <ts1,ts2,...>` | VLM at specific timestamps instead of 3-frame sampling (requires `--vision`) |
| `--scenes` | VLM at scene changes (ffmpeg `scdet`) instead of 3-frame sampling (requires `--vision`) |
| `--scene-threshold N` | `scdet` sensitivity for `--scenes` (default 10; higher = fewer, stronger cuts) |
| `--max-scenes N` | Max scenes analyzed by `--scenes` (default 10) |
| `--json` | JSON report on stdout (logs go to stderr) |

## Long-form YouTube

Videos over 10 minutes skip STT by default (transcribing 44 minutes of audio takes ~15 minutes of CPU). The report notes this under "Failed steps". The intended workflow:

1. `scry youtube <url> --long-form` → full timestamped transcript (slow, expected).
2. Read the transcript and pick the moments that matter.
3. `scry youtube <url> -v --frames 00:01:30,5:00` → the VLM describes the frame at each timestamp, labeled `[@ HH:MM:SS]`. This reuses the existing download and skips STT, so it is fast. Run it again with other timestamps as needed.

Timestamps accept `HH:MM:SS`, `MM:SS`, or plain seconds.

### Scene-based analysis (`--scenes`)

Instead of picking timestamps by hand, let scry find the visual cuts:

```bash
scry youtube <url> -v --scenes --max-scenes 10
```

How it works: a full ffmpeg decode pass runs the `scdet` filter, which scores
every frame's difference from the previous one. Cuts above
`--scene-threshold` (default 10) are candidates; cuts closer than 1 second are
deduplicated (highest score wins); if there are more candidates than
`--max-scenes`, the timeline is split into equal buckets and the
highest-scoring cut of each bucket is kept, so the analysis is spread across
the whole video. Each picked frame is described by the VLM and labeled
`[@ HH:MM:SS]` in the report.

Latency (measured on a Ryzen 7 7800X3D): the detection pass costs ~74 s for a
44-minute AV1 1080p60 video (~35x realtime — decoding dominates, not the
comparison), and sub-second for short clips. The real cost is the VLM
inference per scene (~20 s each on CPU), which is why the cap exists.
Scene detection finds hard cuts, not "interesting moments": fades and
dissolves are often missed, and a montage-heavy intro produces many cuts.

## Reports

Saved per run to `/tmp/scry/output/<timestamp>-<platform>-<id>.{md,json}`. Markdown sections: header (URL, platform, stats), Caption, Description, Transcript (timestamped segments `[mm:ss.xxx --> mm:ss.xxx]`), Visual (VLM output, only with `-v`/`--frames`), Media files, Top comments, Consensus (like-based reliability per comment), Failed steps.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | ok |
| 1 | pipeline error |
| 2 | usage / URL error |
| 3 | missing dependency (run the matching `scry setup`) |

## Files & directories

| Path | Content |
|---|---|
| `~/.config/scry/` | cookie files (Netscape) |
| `~/.cache/scry/` | binaries (curl-impersonate, whisper-cli, llama-mtmd-cli) + models |
| `/tmp/scry/output/` | reports (one pair of `.md`/`.json` per run) |
| `/tmp/scry/downloads/` | downloaded media, per `<platform>-<id>/` (reused by `--frames`) |

Per-run data under `/tmp/scry` is intentionally not persistent (wiped on reboot, or at startup with `SCRY_CLEAN=1`). XDG overrides (`XDG_CONFIG_HOME`, `XDG_CACHE_HOME`) are respected.

## Environment variables

| Variable | Effect |
|---|---|
| `SCRY_CLEAN=1` | Wipe old per-run data (`/tmp/scry`) at startup |
| `SCRY_VLM_GPU=1` | Same as `--gpu` |
| `SCRY_CA_BUNDLE` | Custom CA bundle for the curl-impersonate calls |

## Development

```bash
cargo test        # unit tests
cargo run -- ...  # run from source
```

`SPEC.md` is the detailed specification (pipeline steps, selectors, known limitations).