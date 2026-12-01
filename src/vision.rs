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
const SYSTEM_PROMPT: &str = "Describe this image, then transcribe all readable text in it verbatim. No markdown. No preamble. No translation of the text. No guesswork.";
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
    use super::strip_thinking;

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
}
