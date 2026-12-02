//! Vision analysis (VLM) via the llama.cpp `llama-mtmd-cli` binary (spec §"Vision").
//!
//! - Binary: `llama-mtmd-cli` (built from source by `scry setup`).
//! - Model: Qwen3.5-0.8B (Q8_0) + `mmproj-F16`, downloaded to
//!   `~/.cache/scry/models/qwen3.5-0.8b/`.
//! - CPU is the default. The `--gpu` flag (or `SCRY_VLM_GPU=1`) controls the
//!   GPU-offload flags passed to the binary; with a CPU-only build the VLM
//!   always runs on CPU.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

/// Path to the `llama-mtmd-cli` binary (installed by `scry setup`).
pub fn vlm_cli_path() -> PathBuf {
    crate::paths::cache_dir().join("llama-mtmd-cli")
}

/// Whether the VLM binary has been installed.
pub fn vlm_cli_installed() -> bool {
    vlm_cli_path().is_file()
}

/// Model directory: `<cache>/models/qwen3.5-0.8b`.
pub fn vlm_model_dir() -> PathBuf {
    crate::paths::cache_dir()
        .join("models")
        .join("qwen3.5-0.8b")
}

/// Model file names (from `unsloth/Qwen3.5-0.8B-GGUF`).
pub const VLM_MODEL_FILE: &str = "Qwen3.5-0.8B-Q8_0.gguf";
pub const VLM_MMPROJ_FILE: &str = "mmproj-F16.gguf";
/// HuggingFace repo hosting the model files.
pub const VLM_MODEL_REPO: &str = "unsloth/Qwen3.5-0.8B-GGUF";
/// Exact expected sizes (bytes). A mismatch means a truncated/stale download.
pub const VLM_MODEL_SIZE: u64 = 811_843_840;
pub const VLM_MMPROJ_SIZE: u64 = 204_987_232;

/// System prompt (spec §"Vision").
const SYSTEM_PROMPT: &str = "Describe this image in English, then transcribe all readable text in it verbatim. No markdown. No preamble. No translation of the text. No guesswork.";
/// Max tokens to generate per image.
const MAX_TOKENS: u32 = 512;
/// Number of frames to sample from a video.
const VIDEO_FRAME_COUNT: usize = 3;

/// Download the VLM model files if missing, verifying the exact size.
///
/// Re-downloads when the size doesn't match the expected value (a truncated
/// download). Returns the model dir.
pub fn install_vlm_model() -> Result<()> {
    let dir = vlm_model_dir();
    std::fs::create_dir_all(&dir)?;

    for (file, expected_size) in [
        (VLM_MODEL_FILE, VLM_MODEL_SIZE),
        (VLM_MMPROJ_FILE, VLM_MMPROJ_SIZE),
    ] {
        let dest = dir.join(file);
        if dest.exists() {
            let size = dest.metadata()?.len();
            if size == expected_size {
                tracing::info!("[vision] {file} already present ({size} bytes)");
                continue;
            }
            tracing::warn!(
                "[vision] {file} is {size} bytes (expected {expected_size}) — incomplete or outdated, re-downloading"
            );
            std::fs::remove_file(&dest)?;
        }
        tracing::info!("[vision] downloading {file} from {VLM_MODEL_REPO} ...");
        crate::paths::download_file(
            &format!("https://huggingface.co/{VLM_MODEL_REPO}/resolve/main/{file}"),
            &dest,
        )
        .with_context(|| format!("failed to download {file}"))?;
        // Verify the downloaded size.
        let size = dest.metadata()?.len();
        if size != expected_size {
            return Err(anyhow::anyhow!(
                "VLM model {file} downloaded with wrong size: {size} != {expected_size} (corrupt download)"
            ));
        }
    }
    tracing::info!("[vision] model ready in {}", dir.display());
    Ok(())
}

/// Build and install the `llama-mtmd-cli` binary from source.
///
/// Requires a C++ toolchain (g++/cmake/make). This is a one-time, multi-minute
/// step. Returns the binary path.
pub fn install_vlm_cli() -> Result<PathBuf> {
    let cache = crate::paths::cache_dir();
    std::fs::create_dir_all(&cache)?;
    let bin = vlm_cli_path();
    if bin.is_file() {
        return Ok(bin);
    }

    // Clone the pinned llama.cpp source.
    let src = cache.join("llama.cpp-src");
    let fresh = !src.is_dir();
    let clone = Command::new("git")
        .args([
            "clone",
            "--depth",
            "1",
            "https://github.com/ggerganov/llama.cpp.git",
            src.to_string_lossy().as_ref(),
        ])
        .output()
        .with_context(|| "failed to clone llama.cpp")?;
    if !clone.status.success() {
        return Err(anyhow::anyhow!(
            "failed to clone llama.cpp: {}",
            String::from_utf8_lossy(&clone.stderr)
        ));
    }
    let _ = fresh;

    // Configure + build (CPU-only; tools only, no server/tests/examples).
    let build_dir = src.join("build");
    let cfg = Command::new("cmake")
        .args([
            "-B",
            build_dir.to_string_lossy().as_ref(),
            "-DCMAKE_BUILD_TYPE=Release",
            "-DLLAMA_BUILD_TESTS=OFF",
            "-DLLAMA_BUILD_SERVER=OFF",
            "-DLLAMA_BUILD_EXAMPLES=OFF",
            "-DLLAMA_BUILD_TOOLS=ON",
            "-DGGML_CUDA=OFF",
        ])
        .current_dir(&src)
        .output()
        .with_context(|| "failed to run cmake")?;
    if !cfg.status.success() {
        return Err(anyhow::anyhow!(
            "llama.cpp cmake configure failed: {}",
            String::from_utf8_lossy(&cfg.stderr)
        ));
    }
    let build = Command::new("cmake")
        .args([
            "--build",
            build_dir.to_string_lossy().as_ref(),
            "--target",
            "llama-mtmd-cli",
            "-j",
            "8",
        ])
        .current_dir(&src)
        .output()
        .with_context(|| "failed to build llama.cpp")?;
    if !build.status.success() {
        return Err(anyhow::anyhow!(
            "llama.cpp build failed: {}",
            String::from_utf8_lossy(&build.stderr)
        ));
    }

    let built = build_dir.join("bin").join("llama-mtmd-cli");
    if !built.is_file() {
        return Err(anyhow::anyhow!(
            "llama-mtmd-cli binary not found after build"
        ));
    }
    std::fs::copy(&built, &bin)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))?;
    tracing::info!("[vision] llama-mtmd-cli installed to {}", bin.display());
    Ok(bin)
}

/// Run the VLM on a single image. Returns the generated text.
pub fn describe_image(image_path: &Path, use_gpu: bool) -> Result<String> {
    let model = vlm_model_dir().join(VLM_MODEL_FILE);
    let mmproj = vlm_model_dir().join(VLM_MMPROJ_FILE);

    let mut cmd = Command::new(vlm_cli_path());
    cmd.arg("-m").arg(&model);
    cmd.arg("--mmproj").arg(&mmproj);
    cmd.arg("--image").arg(image_path);
    cmd.arg("-sys").arg(SYSTEM_PROMPT);
    cmd.arg("-p").arg("Describe the image.");
    cmd.arg("-n").arg(MAX_TOKENS.to_string());
    if use_gpu {
        // Let the binary offload to the GPU (no-op on a CPU-only build).
    } else {
        cmd.arg("--no-mmproj-offload").arg("--no-op-offload");
    }
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    cmd.arg("-t").arg(threads.to_string());

    let out = cmd
        .output()
        .with_context(|| format!("failed to run llama-mtmd-cli for {image_path:?}"))?;
    if !out.status.success() {
        return Err(anyhow::anyhow!(
            "VLM inference failed for {image_path:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    Ok(strip_thinking(&stdout))
}

/// Describe a video by sampling `n_frames` frames and describing each,
/// deduplicating identical text.
pub fn describe_video(video_path: &Path, use_gpu: bool) -> Result<String> {
    let outdir = video_path
        .parent()
        .map(|p| p.join("frames"))
        .unwrap_or_else(|| PathBuf::from("frames"));
    let frames = extract_frames(video_path, &outdir, VIDEO_FRAME_COUNT)?;
    if frames.is_empty() {
        return Ok(String::new());
    }

    let mut texts: Vec<String> = Vec::new();
    for (i, f) in frames.iter().enumerate() {
        tracing::info!("[vision] frame {}/{} ...", i + 1, frames.len());
        let text = describe_image(f, use_gpu)?;
        if !text.is_empty() && !texts.contains(&text) {
            texts.push(text);
        }
    }
    Ok(texts.join("\n\n"))
}

/// Describe a video at specific timestamps (one frame each, `--frames` mode).
///
/// Each frame's description is prefixed with its clock time (`[@ HH:MM:SS]`)
/// so the report can say which moment of the video it refers to. This is the
/// targeted-analysis workflow: transcribe first, read the transcript, then
/// inspect the moments that matter.
pub fn describe_video_at(video_path: &Path, timestamps: &[f64], use_gpu: bool) -> Result<String> {
    let outdir = video_path
        .parent()
        .map(|p| p.join("frames"))
        .unwrap_or_else(|| PathBuf::from("frames"));
    std::fs::create_dir_all(&outdir)?;

    let mut parts: Vec<String> = Vec::new();
    for (i, &t) in timestamps.iter().enumerate() {
        let frame_path = outdir.join(format!("at_{i:02}.jpg"));
        let out = Command::new("ffmpeg")
            .arg("-y")
            .arg("-ss")
            .arg(t.to_string())
            .arg("-i")
            .arg(video_path.to_string_lossy().as_ref())
            .arg("-frames:v")
            .arg("1")
            .arg("-q:v")
            .arg("2")
            .arg(frame_path.to_string_lossy().as_ref())
            .output()
            .with_context(|| "failed to run ffmpeg to extract a frame")?;
        if !out.status.success() || !frame_path.exists() {
            tracing::warn!("[vision] frame at {t}s could not be extracted");
            continue;
        }
        tracing::info!("[vision] frame @ {} ...", fmt_clock(t));
        let text = describe_image(&frame_path, use_gpu)?;
        if !text.is_empty() {
            parts.push(format!("[@ {}] {}", fmt_clock(t), text));
        }
    }
    Ok(parts.join("\n\n"))
}

/// Detect scene changes via ffmpeg's `scdet` filter.
///
/// Runs a full decode pass with the video downscaled to 640px (scene scores
/// are resolution-independent, and the smaller frames decode faster). Each
/// detected cut prints one line to stderr:
/// `lavfi.scd.score: <f>, lavfi.scd.time: <f>`. Returns `(time, score)`
/// pairs in detection order.
pub fn detect_scenes(video_path: &Path, threshold: f64) -> Result<Vec<(f64, f64)>> {
    let out = Command::new("ffmpeg")
        .arg("-nostdin")
        .arg("-i")
        .arg(video_path.to_string_lossy().as_ref())
        .arg("-vf")
        .arg(format!("scale=640:-2,scdet=t={threshold}"))
        .arg("-f")
        .arg("null")
        .arg("-")
        .output()
        .with_context(|| "failed to run ffmpeg for scene detection")?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    let mut scenes = Vec::new();
    for line in stderr.lines() {
        let score_key = "lavfi.scd.score: ";
        let time_key = "lavfi.scd.time: ";
        let Some(s) = line.find(score_key) else { continue };
        let Some(t) = line.find(time_key) else { continue };
        let score_str = line[s + score_key.len()..].split(',').next().unwrap_or("");
        let time_str = line[t + time_key.len()..].trim();
        match (score_str.parse::<f64>(), time_str.parse::<f64>()) {
            (Ok(score), Ok(time)) => scenes.push((time, score)),
            _ => {}
        }
    }
    tracing::info!("[vision] scene detection: {} cuts (threshold {threshold})", scenes.len());
    Ok(scenes)
}

/// Pick which detected scenes to analyze.
///
/// 1. Sort by time and dedup: cuts closer than `dedup_window` seconds keep
///    only the higher-scoring one (a hard cut often triggers two frames in a
///    row).
/// 2. If the result exceeds `max_scenes`, apply the bucket strategy: split
///    the timeline into `max_scenes` equal buckets and keep the
///    highest-scoring cut of each bucket — this spreads the analysis across
///    the whole video instead of clustering on the noisiest region.
///
/// Returns timestamps sorted by time.
pub fn select_scenes(scenes: &[(f64, f64)], duration: f64, max_scenes: usize, dedup_window: f64) -> Vec<f64> {
    let max_scenes = max_scenes.max(1);
    let mut sorted: Vec<(f64, f64)> = scenes.to_vec();
    sorted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

    // Dedup within the window, keeping the higher score.
    let mut deduped: Vec<(f64, f64)> = Vec::new();
    for (t, score) in sorted {
        if let Some(last) = deduped.last_mut() {
            if t - last.0 <= dedup_window && score > last.1 {
                *last = (t, score);
                continue;
            }
            if t - last.0 <= dedup_window {
                continue;
            }
        }
        deduped.push((t, score));
    }

    if deduped.len() <= max_scenes || duration <= 0.0 {
        return deduped.into_iter().map(|(t, _)| t).collect();
    }

    // Bucket strategy: highest-scoring cut per equal time bucket.
    let bucket_size = duration / max_scenes as f64;
    let mut buckets: Vec<Option<(f64, f64)>> = vec![None; max_scenes];
    for (t, score) in deduped {
        let idx = ((t / bucket_size) as usize).min(max_scenes - 1);
        match &mut buckets[idx] {
            None => buckets[idx] = Some((t, score)),
            Some(best) if score > best.1 => buckets[idx] = Some((t, score)),
            _ => {}
        }
    }
    buckets.into_iter().filter_map(|b| b.map(|(t, _)| t)).collect()
}

/// Format seconds as a `HH:MM:SS` clock label (for `--frames` output).
fn fmt_clock(secs: f64) -> String {
    let s = secs.max(0.0) as i64;
    format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

/// Parse a comma-separated timestamp spec into seconds.
///
/// Each element accepts `HH:MM:SS`, `MM:SS`, or plain seconds (`"90"`,
/// `"90.5"`). Example: `"00:01:30, 90, 5:00"`.
pub fn parse_timestamps(spec: &str) -> Result<Vec<f64>> {
    let mut out = Vec::new();
    for part in spec.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        let secs = parse_one_timestamp(p).ok_or_else(|| {
            anyhow::anyhow!(
                "invalid timestamp {p:?} (expected HH:MM:SS, MM:SS, or seconds)"
            )
        })?;
        out.push(secs);
    }
    if out.is_empty() {
        return Err(anyhow::anyhow!("no timestamps given in {spec:?}"));
    }
    Ok(out)
}

/// Parse a single timestamp (`HH:MM:SS`, `MM:SS`, or seconds).
fn parse_one_timestamp(p: &str) -> Option<f64> {
    if let Ok(s) = p.parse::<f64>() {
        return Some(s);
    }
    let parts: Vec<f64> = p.split(':').filter_map(|x| x.trim().parse().ok()).collect();
    match parts.len() {
        2 => Some(parts[0] * 60.0 + parts[1]),
        3 => Some(parts[0] * 3600.0 + parts[1] * 60.0 + parts[2]),
        _ => None,
    }
}

/// Extract `n` frames from a video using ffmpeg, distributed to avoid the
/// 0%/100% ends. Returns the frame paths.
pub fn extract_frames(video_path: &Path, outdir: &Path, n: usize) -> Result<Vec<PathBuf>> {
    if n == 0 {
        return Ok(Vec::new());
    }
    std::fs::create_dir_all(outdir)?;

    // Probe the duration.
    let dur = probe_duration(video_path)?;
    let mut frames = Vec::new();
    for i in 0..n {
        // Distribute frames across the video, avoiding the very first/last
        // instant (offset by a fraction of the segment length).
        let t = if dur > 0.0 {
            (i as f64 + 0.5) / n as f64 * dur
        } else {
            0.0
        };
        let frame_path = outdir.join(format!("frame_{i}.jpg"));
        let out = Command::new("ffmpeg")
            .arg("-y")
            .arg("-ss")
            .arg(t.to_string())
            .arg("-i")
            .arg(video_path.to_string_lossy().as_ref())
            .arg("-frames:v")
            .arg("1")
            .arg("-q:v")
            .arg("2")
            .arg(frame_path.to_string_lossy().as_ref())
            .output()
            .with_context(|| "failed to run ffmpeg to extract a frame")?;
        if out.status.success() && frame_path.exists() {
            frames.push(frame_path);
        }
    }
    Ok(frames)
}

/// Probe the media duration in seconds (0.0 if unavailable).
pub fn probe_duration(video_path: &Path) -> Result<f64> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=nw=1:nk=1",
            video_path.to_string_lossy().as_ref(),
        ])
        .output()
        .with_context(|| "failed to run ffprobe")?;
    let s = String::from_utf8_lossy(&out.stdout);
    s.trim()
        .parse::<f64>()
        .map_err(|_| anyhow::anyhow!("failed to parse video duration: {}", s.trim()))
}

/// Strip the model's thinking block(s) from the VLM output and trim.
///
/// The Qwen3.5-0.8B model emits a thinking block (usually empty) before the
/// actual answer, wrapped in <think>/</think> tags (and, in some
/// runs, the standard <thinking>/</thinking> tags). The block can
/// also be truncated by `-n` (no closing tag) or appear only as an orphan
/// closing tag (the opening tag was already in the prompt). We remove all of
/// these variants, leaving the clean description/transcription.
fn strip_thinking(text: &str) -> String {
    const PAIRS: [(&str, &str); 2] = [("<think>", "</think>"), ("<thinking>", "</thinking>")];
    let mut s = text.to_string();

    for (open_tag, close_tag) in PAIRS {
        // Complete block: open_tag ... close_tag.
        while let (Some(o), Some(c)) = (s.find(open_tag), s.find(close_tag)) {
            if c < o {
                break;
            }
            s.replace_range(o..c + close_tag.len(), "");
        }
        // Orphan closing tag: the opening tag was in the prompt, so discard
        // everything up to and including the close tag.
        if let Some(c) = s.find(close_tag) {
            s.replace_range(..c + close_tag.len(), "");
        }
        // Unclosed opening tag (output truncated by `-n`): discard from the
        // tag to the end.
        if let Some(o) = s.find(open_tag) {
            s.truncate(o);
        }
    }
    s.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::{fmt_clock, parse_timestamps, select_scenes, strip_thinking};

    #[test]
    fn strips_empty_think_block() {
        assert_eq!(strip_thinking("\n\n<think>\n\n</think>\n\nHello"), "Hello");
    }

    #[test]
    fn strips_thinking_variant() {
        assert_eq!(strip_thinking("<thinking>x</thinking>Hello"), "Hello");
    }

    #[test]
    fn strips_orphan_close() {
        assert_eq!(strip_thinking("reasoning\n</think>\n\nHello"), "Hello");
    }

    #[test]
    fn strips_unclosed_open() {
        assert_eq!(strip_thinking("Hello <think>reasoning cut off"), "Hello");
    }

    #[test]
    fn passthrough() {
        assert_eq!(strip_thinking("  plain text \n"), "plain text");
    }

    #[test]
    fn parses_plain_seconds() {
        assert_eq!(parse_timestamps("90").unwrap(), vec![90.0]);
        assert_eq!(parse_timestamps("90.5").unwrap(), vec![90.5]);
    }

    #[test]
    fn parses_mixed_list() {
        let v = parse_timestamps("00:01:30, 90, 5:00").unwrap();
        assert_eq!(v, vec![90.0, 90.0, 300.0]);
    }

    #[test]
    fn parses_mm_ss() {
        assert_eq!(parse_timestamps("1:30").unwrap(), vec![90.0]);
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_timestamps("abc").is_err());
        assert!(parse_timestamps("1:2:3:4").is_err());
        assert!(parse_timestamps("").is_err());
        assert!(parse_timestamps(",,,").is_err());
    }

    #[test]
    fn clock_labels() {
        assert_eq!(fmt_clock(0.0), "00:00:00");
        assert_eq!(fmt_clock(90.0), "00:01:30");
        assert_eq!(fmt_clock(3671.0), "01:01:11");
    }

    #[test]
    fn select_scenes_passthrough_under_cap() {
        let scenes = vec![(10.0, 5.0), (50.0, 9.0)];
        assert_eq!(select_scenes(&scenes, 100.0, 10, 1.0), vec![10.0, 50.0]);
    }

    #[test]
    fn select_scenes_dedups_within_window() {
        // Two cuts 0.3s apart: keep the higher-scoring one.
        let scenes = vec![(10.0, 5.0), (10.3, 9.0), (50.0, 7.0)];
        assert_eq!(select_scenes(&scenes, 100.0, 10, 1.0), vec![10.3, 50.0]);
        // Lower score second: keep the first.
        let scenes = vec![(10.0, 9.0), (10.3, 5.0)];
        assert_eq!(select_scenes(&scenes, 100.0, 10, 1.0), vec![10.0]);
    }

    #[test]
    fn select_scenes_buckets_spread_across_timeline() {
        // 30 scenes clustered in the first half of a 300s video, cap 5:
        // buckets are [0-60), [60-120), [120-180), [180-240), [240-300).
        let mut scenes = Vec::new();
        for i in 0..30 {
            scenes.push((i as f64 * 2.0, i as f64)); // t=0..58s, score 0..29
        }
        let picked = select_scenes(&scenes, 300.0, 5, 1.0);
        // All 30 fall in bucket 0, so only bucket 0 gets a pick.
        assert_eq!(picked, vec![58.0]); // highest score in bucket 0
    }

    #[test]
    fn select_scenes_bucket_picks_best_per_bucket() {
        // One noisy region (t=10..20, high scores) + one quiet cut per
        // region of a 100s video, cap 4 → buckets [0,25),[25,50),[50,75),[75,100).
        let scenes = vec![
            (10.0, 50.0), (12.0, 60.0), (15.0, 55.0), // bucket 0
            (30.0, 8.0),                                // bucket 1
            (60.0, 9.0),                                // bucket 2
            (90.0, 7.0),                                // bucket 3
        ];
        assert_eq!(select_scenes(&scenes, 100.0, 4, 1.0), vec![12.0, 30.0, 60.0, 90.0]);
    }

    #[test]
    fn select_scenes_empty_and_zero_duration() {
        assert_eq!(select_scenes(&[], 100.0, 5, 1.0), Vec::<f64>::new());
        // Zero duration: no bucketing, just the deduped list (window 0.5
        // keeps both).
        let scenes = vec![(0.0, 5.0), (1.0, 6.0)];
        assert_eq!(select_scenes(&scenes, 0.0, 1, 0.5), vec![0.0, 1.0]);
    }
}
