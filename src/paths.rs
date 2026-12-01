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

/// curl-impersonate binary location: `<cache>/curl-impersonate`.
///
/// Downloaded by `scry setup` (see `install_curl_impersonate`). It is the
/// TLS-impersonating HTTP client used by the TikTok pipeline (no browser).
pub fn curl_impersonate_path() -> PathBuf {
    cache_dir().join("curl-impersonate")
}

/// Whether curl-impersonate has been installed into the cache dir.
pub fn curl_impersonate_installed() -> bool {
    let p = curl_impersonate_path();
    p.is_file()
}

/// Detect the system CA bundle path (for curl-impersonate TLS verification).
///
/// Order: `SCRY_CA_BUNDLE` > a list of well-known paths. Returns `None` if none
/// exists (curl-impersonate will then use its compiled-in default, which may
/// fail to verify on some systems).
pub fn ca_bundle_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("SCRY_CA_BUNDLE") {
        let p = PathBuf::from(p);
        if p.exists() {
            return Some(p);
        }
    }
    for p in [
        "/etc/ssl/ca-bundle.pem",
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/cert.pem",
        "/etc/ssl/ca-bundle.crt",
    ] {
        let p = PathBuf::from(p);
        if p.exists() {
            return Some(p);
        }
    }
    None
}

/// Pinned curl-impersonate release (the pre-configured `curl-impersonate-chrome`
/// binary). Verified working against TikTok (page metadata, comment API, and
/// CDN media downloads).
const CURL_IMPERSONATE_URL: &str = "https://github.com/lwthiker/curl-impersonate/releases/download/v0.6.1/curl-impersonate-v0.6.1.x86_64-linux-gnu.tar.gz";
const CURL_IMPERSONATE_SHA256: &str = "fa1e1614f7ba69ccc66721a0f38be457a3647eb64c75d66974b56186e3316b12";
const CURL_IMPERSONATE_BINARY: &str = "curl-impersonate-chrome";

/// Download the pinned curl-impersonate release, verify its SHA256, extract the
/// binary and install it to `<cache>/curl-impersonate` (executable).
///
/// Uses the system `curl` and `sha256sum` (both present on standard distros).
pub fn install_curl_impersonate() -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let cache = cache_dir();
    std::fs::create_dir_all(&cache)?;
    let tarball = cache.join("curl-impersonate-v0.6.1.x86_64-linux-gnu.tar.gz");
    let bin = curl_impersonate_path();

    if bin.is_file() {
        return Ok(());
    }

    // 1. Download.
    let dl = std::process::Command::new("curl")
        .args(["-sL", "-o", tarball.to_string_lossy().as_ref(), CURL_IMPERSONATE_URL])
        .output()
        .map_err(std::io::Error::other)?;
    if !dl.status.success() {
        return Err(std::io::Error::other(format!(
            "curl-impersonate download failed: {}",
            String::from_utf8_lossy(&dl.stderr)
        )));
    }

    // 2. Verify SHA256.
    let hash = sha256_of(&tarball)?;
    if hash != CURL_IMPERSONATE_SHA256 {
        return Err(std::io::Error::other(
            "curl-impersonate checksum mismatch (tarball may be corrupt or tampered)",
        ));
    }

    // 3. Extract the binary into a temp dir.
    let tmp = cache.join(".curl-impersonate-extract");
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp)?;
    }
    std::fs::create_dir_all(&tmp)?;
    let ex = std::process::Command::new("tar")
        .args([
            "-xzf",
            tarball.to_string_lossy().as_ref(),
            "-C",
            tmp.to_string_lossy().as_ref(),
            CURL_IMPERSONATE_BINARY,
        ])
        .output()
        .map_err(std::io::Error::other)?;
    if !ex.status.success() {
        return Err(std::io::Error::other(format!(
            "curl-impersonate extraction failed: {}",
            String::from_utf8_lossy(&ex.stderr)
        )));
    }

    // 4. Move into place and mark executable.
    std::fs::rename(tmp.join(CURL_IMPERSONATE_BINARY), &bin)?;
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))?;

    // Cleanup.
    let _ = std::fs::remove_dir_all(&tmp);
    let _ = std::fs::remove_file(&tarball);
    Ok(())
}

/// Download `url` to `dest` using the system `curl` (following redirects).
pub fn download_file(url: &str, dest: &Path) -> std::io::Result<()> {
    let out = std::process::Command::new("curl")
        .args([
            "-fsSL",
            "--retry",
            "3",
            "-o",
            dest.to_string_lossy().as_ref(),
            url,
        ])
        .output()
        .map_err(std::io::Error::other)?;
    if !out.status.success() {
        return Err(std::io::Error::other(format!(
            "download failed for {url}: {}",
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    Ok(())
}

/// Compute the SHA256 hex digest of a file via the system `sha256sum`.
fn sha256_of(path: &Path) -> std::io::Result<String> {
    let out = std::process::Command::new("sha256sum").arg(path).output()?;
    if !out.status.success() {
        return Err(std::io::Error::other("sha256sum failed"));
    }
    let s = String::from_utf8_lossy(&out.stdout);
    Ok(
        s.split_whitespace()
            .next()
            .ok_or_else(|| std::io::Error::other("sha256sum empty output"))?
            .to_string(),
    )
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
