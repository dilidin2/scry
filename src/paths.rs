//! Filesystem layout.
//!
//! - Config:  `~/.config/scry`      (override: `XDG_CONFIG_HOME`)
//! - Cache:   `~/.cache/scry`        (override: `SCRY_CACHE_DIR` / `XDG_CACHE_HOME`)
//! - Data:    `/tmp/scry`            (override: `SCRY_DATA_DIR`) — per-run, non persistent
//!
//! See SPEC.md §"Layout file XDG".

use std::path::{Path, PathBuf};

fn home_dir() -> PathBuf {
    // Best-effort: `std::env::home_dir` (Rust >= 1.70)
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/root"))
}

/// Cache directory: `SCRY_CACHE_DIR` > `XDG_CACHE_HOME/scry` > `~/.cache/scry`.
pub fn cache_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("SCRY_CACHE_DIR") {
        return PathBuf::from(dir);
    }
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME") {
        return PathBuf::from(xdg).join("scry");
    }
    home_dir().join(".cache").join("scry")
}

/// Config directory: `XDG_CONFIG_HOME/scry` > `~/.config/scry`.
pub fn config_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        return PathBuf::from(xdg).join("scry");
    }
    home_dir().join(".config").join("scry")
}

/// Per-run data directory: `SCRY_DATA_DIR` > `/tmp/scry`.
pub fn data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("SCRY_DATA_DIR") {
        return PathBuf::from(dir);
    }
    PathBuf::from("/tmp/scry")
}

/// Browser install dir: `<cache>/browsers`.
pub fn browsers_dir() -> PathBuf {
    cache_dir().join("browsers")
}

/// Whether Chromium has been installed into the browser dir (by `scry setup`).
pub fn chromium_installed() -> bool {
    let dir = browsers_dir();
    dir.read_dir()
        .ok()
        .map(|mut entries| {
            entries
                .any(|e| e.is_ok() && e.unwrap().file_name().to_string_lossy().starts_with("chromium-"))
        })
        .unwrap_or(false)
}

/// Whether `yt-dlp` is available on PATH (required for the YouTube download step).
pub fn yt_dlp_installed() -> bool {
    std::process::Command::new("yt-dlp")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Point the Playwright driver at our browser dir so both install (`scry setup`)
/// and launch use `<cache>/browsers`. Must be called before any browser operation.
pub fn setup_browsers_path() {
    let dir = browsers_dir();
    // NOTE: `set_var` is unsafe in Rust 1.100 (global env is not thread-safe).
    // Called once at process start, before any thread is spawned, so it's safe.
    unsafe {
        std::env::set_var("PLAYWRIGHT_BROWSERS_PATH", dir.to_string_lossy().to_string());
    }
}

/// Downloads for a run: `<data>/downloads/<platform>-<id>`.
pub fn downloads_dir(platform: &str, id: &str) -> PathBuf {
    data_dir().join("downloads").join(format!("{platform}-{id}"))
}

/// Output dir for reports: `<data>/output`.
pub fn output_dir() -> PathBuf {
    data_dir().join("output")
}

/// Ensure a directory exists, creating parents. Returns the path.
pub fn ensure_dir(path: &Path) -> std::io::Result<PathBuf> {
    if path.exists() && path.is_dir() {
        return Ok(path.to_path_buf());
    }
    std::fs::create_dir_all(path)?;
    Ok(path.to_path_buf())
}

/// Wipe the per-run data dir entirely (used by `SCRY_CLEAN=1` at startup).
pub fn clean_data_dir() -> std::io::Result<()> {
    let dir = data_dir();
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    Ok(())
}
