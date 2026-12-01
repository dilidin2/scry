//! STT (speech-to-text) via the whisper.cpp `whisper-cli` binary (spec §"STT").
//!
//! - Binary: `whisper-cli` (built from source by `scry setup --stt`).
//! - Model: `whisper-small`, downloaded on first use into
//!   `~/.cache/scry/models/whisper/` (HuggingFace: `ggerganov/whisper.cpp`,
//!   file `ggml-<model>.bin`).
//! - Input: WAV 16kHz mono (produced by ffmpeg from the video).
//! - VAD: enabled to skip silence.
//! - Output (spec): text with per-segment timestamps, detected language,
//!   realtime factor.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use serde::Serialize;

/// A single transcript segment with timestamps (seconds).
#[derive(Debug, Clone, Serialize)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// STT metadata accompanying the transcript (spec §"STT").
#[derive(Debug, Clone, Serialize)]
pub struct SttInfo {
    /// Detected (or forced) language code, e.g. "en", "it".
    pub language: Option<String>,
    /// Processing time / audio duration (< 1.0 = faster than realtime).
    pub realtime_factor: Option<f64>,
    /// Per-segment transcript with timestamps.
    pub segments: Vec<Segment>,
}

/// The full result of a transcription run.
pub struct Transcript {
    /// Clean transcript text (for the report body).
    pub text: String,
    /// Language / realtime factor / timestamped segments.
    pub info: SttInfo,
}

/// Path to the `whisper-cli` binary (installed by `scry setup --stt`).
pub fn whisper_cli_path() -> PathBuf {
    crate::paths::cache_dir().join("whisper-cli")
}

/// Whether the whisper-cli binary has been installed.
pub fn whisper_cli_installed() -> bool {
    whisper_cli_path().is_file()
}

/// Model path for a given model size: `<cache>/models/whisper/whisper-<model>.bin`.
pub fn whisper_model_path(model: &str) -> PathBuf {
    crate::paths::cache_dir()
        .join("models")
        .join("whisper")
        .join(format!("whisper-{model}.bin"))
}

/// VAD model (Silero VAD v6.2.0, ggml format). whisper.cpp's `--vad` requires
/// this separate model; without it the transcription fails.
const VAD_MODEL_FILE: &str = "ggml-silero-v6.2.0.bin";
const VAD_MODEL_URL: &str =
    "https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v6.2.0.bin";

/// Path to the VAD model: `<cache>/models/whisper/ggml-silero-v6.2.0.bin`.
pub fn vad_model_path() -> PathBuf {
    crate::paths::cache_dir()
        .join("models")
        .join("whisper")
        .join(VAD_MODEL_FILE)
}

/// Download the VAD model if it is missing. Returns the model path.
pub fn install_vad_model() -> Result<PathBuf> {
    let dest = vad_model_path();
    if dest.is_file() {
        return Ok(dest);
    }
    std::fs::create_dir_all(dest.parent().unwrap())?;
    tracing::info!("[stt] downloading VAD model ({VAD_MODEL_FILE}) ...");
    crate::paths::download_file(VAD_MODEL_URL, &dest)
        .with_context(|| "failed to download VAD model")?;
    Ok(dest)
}

/// The canonical whisper ggml model URL (whisper.cpp's official model repo on
/// HuggingFace). The older `ggml-org/whisper-*` per-model repos no longer
/// exist (404); the models live in `ggerganov/whisper.cpp` as `ggml-<model>.bin`.
fn whisper_model_url(model: &str) -> String {
    format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-{model}.bin")
}

/// Download the whisper model for `model` if it is missing.
///
/// Returns the model path. This is the "first use" download per the spec.
pub fn install_whisper_model(model: &str) -> Result<PathBuf> {
    let dest = whisper_model_path(model);
    if dest.is_file() {
        return Ok(dest);
    }
    let dir = dest.parent().unwrap();
    std::fs::create_dir_all(dir)?;
    tracing::info!("[stt] downloading whisper-{model} model ...");
    crate::paths::download_file(&whisper_model_url(model), &dest)?;
    Ok(dest)
}

/// Build and install the `whisper-cli` binary from source.
///
/// Requires a C++ toolchain (g++/cmake/make). This is a one-time, multi-minute
/// step. Returns the binary path.
pub fn install_whisper_cli() -> Result<PathBuf> {
    let cache = crate::paths::cache_dir();
    std::fs::create_dir_all(&cache)?;
    let bin = whisper_cli_path();
    if bin.is_file() {
        return Ok(bin);
    }

    // 1. Clone the pinned whisper.cpp source.
    let src = cache.join("whisper.cpp-src");
    let clone = Command::new("git")
        .args([
            "clone",
            "--depth",
            "1",
            "https://github.com/ggerganov/whisper.cpp.git",
            src.to_string_lossy().as_ref(),
        ])
        .output()
        .with_context(|| "failed to clone whisper.cpp")?;
    if !clone.status.success() {
        return Err(anyhow::anyhow!(
            "failed to clone whisper.cpp: {}",
            String::from_utf8_lossy(&clone.stderr)
        ));
    }

    // 2. Configure.
    let build_dir = src.join("build");
    let cfg = Command::new("cmake")
        .args([
            "-B",
            build_dir.to_string_lossy().as_ref(),
            "-DCMAKE_BUILD_TYPE=Release",
            "-DWHISPER_BUILD_TESTS=OFF",
            "-DWHISPER_BUILD_EXAMPLES=ON",
            "-DGGML_CUDA=OFF",
        ])
        .current_dir(&src)
        .output()
        .with_context(|| "failed to run cmake")?;
    if !cfg.status.success() {
        return Err(anyhow::anyhow!(
            "whisper.cpp cmake configure failed: {}",
            String::from_utf8_lossy(&cfg.stderr)
        ));
    }

    // 3. Build the whisper-cli target.
    let build = Command::new("cmake")
        .args([
            "--build",
            build_dir.to_string_lossy().as_ref(),
            "--target",
            "whisper-cli",
            "-j",
            "8",
        ])
        .current_dir(&src)
        .output()
        .with_context(|| "failed to build whisper.cpp")?;
    if !build.status.success() {
        return Err(anyhow::anyhow!(
            "whisper.cpp build failed: {}",
            String::from_utf8_lossy(&build.stderr)
        ));
    }

    let built = build_dir.join("bin").join("whisper-cli");
    if !built.is_file() {
        return Err(anyhow::anyhow!("whisper-cli binary not found after build"));
    }
    std::fs::copy(&built, &bin)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))?;
    tracing::info!("[stt] whisper-cli installed to {}", bin.display());
    Ok(bin)
}

/// Transcribe a video file to text.
///
/// Converts the video to a 16kHz mono WAV via ffmpeg, runs `whisper-cli` with
/// VAD, and returns the transcript with per-segment timestamps, detected
/// language and realtime factor (spec §"STT").
pub fn transcribe_video(
    video_path: &Path,
    model: &str,
    language: Option<&str>,
) -> Result<Transcript> {
    // Ensure the model is available (first-use download).
    let model_path = install_whisper_model(model)?;

    // 1. Extract the audio to 16kHz mono WAV.
    let wav_path = video_path.with_extension("wav");
    let out = Command::new("ffmpeg")
        .args([
            "-y",
            "-i",
            video_path.to_string_lossy().as_ref(),
            "-ar",
            "16000",
            "-ac",
            "1",
            "-f",
            "wav",
            wav_path.to_string_lossy().as_ref(),
        ])
        .output()
        .with_context(|| "failed to run ffmpeg to extract audio")?;
    if !out.status.success() {
        return Err(anyhow::anyhow!(
            "ffmpeg audio extraction failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    // Audio duration in seconds (for the realtime factor).
    let audio_duration = crate::vision::probe_duration(&wav_path).ok();

    // 2. Run whisper-cli with VAD, writing the text to a file.
    let vad_model = install_vad_model()?;
    let prefix = video_path.with_extension("whisper_out");
    let mut cmd = Command::new(whisper_cli_path());
    cmd.arg("-m").arg(&model_path);
    cmd.arg("-f").arg(&wav_path);
    // "auto" = auto-detect (whisper.cpp supports it); a user-supplied language
    // code is passed through verbatim.
    cmd.arg("-l").arg(language.unwrap_or("auto"));
    // --vad requires the separate Silero VAD model (-vm).
    cmd.arg("--vad");
    cmd.arg("-vm").arg(&vad_model);
    cmd.arg("-of").arg(&prefix);
    cmd.arg("-otxt");
    cmd.arg("-t").arg(threads());

    let out = cmd.output().with_context(|| "failed to run whisper-cli")?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&wav_path);
        return Err(anyhow::anyhow!(
            "whisper-cli transcription failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    // 3. Read the output text file. whisper-cli writes `<prefix>.txt` (the
    //    prefix keeps its own extension, so `with_extension("txt")` would
    //    produce the wrong path).
    let file_name = prefix.file_name().and_then(|f| f.to_str()).unwrap_or("");
    let txt_path = prefix.with_file_name(format!("{file_name}.txt"));
    let text = if txt_path.is_file() {
        std::fs::read_to_string(&txt_path)
            .with_context(|| format!("failed to read {txt_path:?}"))?
    } else {
        // Fallback: the transcript lines are also printed to the console.
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    let _ = std::fs::remove_file(&wav_path);
    let _ = std::fs::remove_file(&txt_path);

    // 4. Parse the console output: detected language, wall-clock time,
    //    timestamped segment lines.
    let console = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let info = parse_console_output(&console, language, audio_duration.as_ref());

    Ok(Transcript {
        text: text.trim().to_string(),
        info,
    })
}

/// Parse whisper-cli's console output (stdout + stderr combined).
///
/// Extracts the detected language (`auto-detected language: xx (p = ...)`),
/// the total processing time (`whisper_print_timings: total time = ... ms`)
/// and the timestamped segment lines (`[HH:MM:SS.mmm --> HH:MM:SS.mmm] text`).
fn parse_console_output(
    console: &str,
    forced_language: Option<&str>,
    audio_duration: Option<&f64>,
) -> SttInfo {
    // Language: the forced one wins; otherwise the auto-detected line
    // (whisper.cpp >= 1.6: `auto-detected language: en (p = 0.999628)`;
    // older versions quote the code: `auto-detected language 'en' (...)`).
    let language = forced_language.map(|s| s.to_string()).or_else(|| {
        console.lines().find_map(|l| {
            let i = l.find("auto-detected language")?;
            let rest = l[i + "auto-detected language".len()..]
                .trim()
                .trim_start_matches(':')
                .trim();
            if let Some(q) = rest.strip_prefix('\'') {
                // Quoted variant: 'en' (p = ...)
                q.find('\'').map(|end| q[..end].to_string())
            } else {
                // Unquoted variant: en (p = ...)
                let word: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphabetic())
                    .collect();
                (!word.is_empty()).then_some(word)
            }
        })
    });

    // Total processing time in ms (`whisper_print_timings: total time = ... ms`).
    let wall_ms = console
        .lines()
        .find(|l| l.contains("total time"))
        .and_then(|l| {
            l.split('=')
                .nth(1)
                .and_then(|s| s.split_whitespace().next())
                .and_then(|n| n.parse::<f64>().ok())
        });

    // Realtime factor = processing time / audio duration.
    let realtime_factor = match (wall_ms, audio_duration) {
        (Some(ms), Some(dur)) if *dur > 0.0 => Some(ms / 1000.0 / dur),
        _ => None,
    };

    // Timestamped segments: "[00:00:01.234 --> 00:00:04.567]  text".
    let mut segments = Vec::new();
    for line in console.lines() {
        let Some(open) = line.find('[') else { continue };
        let Some(arrow) = line[open..].find("-->") else {
            continue;
        };
        let Some(close) = line[open..].find(']') else {
            continue;
        };
        let start = parse_timestamp(&line[open + 1..open + arrow]);
        let end = parse_timestamp(&line[open + arrow + 3..open + close]);
        let text = line[open + close + 1..].trim().to_string();
        if let (Some(start), Some(end)) = (start, end) {
            segments.push(Segment { start, end, text });
        }
    }

    SttInfo {
        language,
        realtime_factor,
        segments,
    }
}

/// Parse "HH:MM:SS.mmm" (or "MM:SS.mmm") into seconds.
fn parse_timestamp(s: &str) -> Option<f64> {
    let parts: Vec<f64> = s.trim().split(':').filter_map(|p| p.parse().ok()).collect();
    let (h, m, sec) = match parts.len() {
        3 => (parts[0], parts[1], parts[2]),
        2 => (0.0, parts[0], parts[1]),
        _ => return None,
    };
    Some(h * 3600.0 + m * 60.0 + sec)
}

/// Number of CPU threads to use (all available, min 1).
fn threads() -> String {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .to_string()
}
