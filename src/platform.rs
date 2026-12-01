//! Platform detection and content-ID extraction from URLs.
//!
//! Spec: `scry auto <url>` detects the platform from the URL; each platform
//! has its own content ID (TikTok video id, Instagram shortcode, YouTube video id).

use std::str::FromStr;
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    TikTok,
    Instagram,
    YouTube,
}

impl Platform {
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::TikTok => "tiktok",
            Platform::Instagram => "instagram",
            Platform::YouTube => "youtube",
        }
    }
}

impl FromStr for Platform {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "tiktok" => Ok(Platform::TikTok),
            "instagram" => Ok(Platform::Instagram),
            "youtube" => Ok(Platform::YouTube),
            other => Err(format!("unknown platform: {other}")),
        }
    }
}

/// Detect the platform from a URL's host.
pub fn detect(url: &str) -> Result<Platform, String> {
    let url = match Url::parse(url) {
        Ok(u) => u,
        Err(e) => return Err(format!("invalid URL {url:?}: {e}")),
    };
    let host = url.domain().unwrap_or("");
    // Normalize away a leading "www." so both tiktok.com and www.tiktok.com
    // resolve to the same platform.
    let host = host.strip_prefix("www.").unwrap_or(host);
    match host {
        "tiktok.com" | "vm.tiktok.com" => Ok(Platform::TikTok),
        "instagram.com" => Ok(Platform::Instagram),
        "youtube.com" | "m.youtube.com" | "music.youtube.com" => Ok(Platform::YouTube),
        other => Err(format!("unrecognized platform from URL: {other:?}")),
    }
}

/// Extract the content ID for a platform from the URL.
pub fn extract_id(platform: Platform, url: &str) -> Result<String, String> {
    let url = Url::parse(url)
        .map_err(|e| format!("invalid URL {url:?}: {e}"))?;
    match platform {
        Platform::TikTok => extract_tiktok_id(&url),
        Platform::Instagram => extract_instagram_shortcode(&url),
        Platform::YouTube => extract_youtube_id(&url),
    }
}

/// TikTok content id: from `/@user/video/<id>`, `/video/<id>` or `/@user/photo/<id>`.
fn extract_tiktok_id(url: &Url) -> Result<String, String> {
    let path = url.path();
    // Match the last path segment after "/video/" or "/photo/".
    for segment in ["/video/", "/photo/"] {
        if let Some(idx) = path.rfind(segment) {
            let rest = &path[idx + segment.len()..];
            let id = rest.split('/').next().unwrap_or("").trim();
            if !id.is_empty() {
                return Ok(id.to_string());
            }
        }
    }
    Err(format!("could not find TikTok content id in path: {path}"))
}

/// Normalize a TikTok URL to the canonical server-rendered page form.
///
/// Photo posts (`/photo/<id>`) are the same item as their `/video/<id>`
/// equivalent, but only the latter is server-rendered (the `/photo/` path
/// triggers an anti-bot captcha). Rewriting `/photo/` to `/video/` lets the
/// same page fetch serve both videos and photos. Query params are dropped and
/// the host is normalized to `www.tiktok.com`.
pub fn canonical_tiktok_url(url: &str) -> String {
    let u = match Url::parse(url) {
        Ok(u) => u,
        Err(_) => return url.to_string(),
    };
    let path = u.path().replace("/photo/", "/video/");
    format!("https://www.tiktok.com{path}")
}

/// Instagram shortcode: from `/p/<shortcode>/`, `/reel/<shortcode>/`, `/<shortcode>/`.
fn extract_instagram_shortcode(url: &Url) -> Result<String, String> {
    let path = url.path();
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    for (i, seg) in segments.iter().enumerate() {
        // The shortcode follows /p/ or /reel/
        if *seg == "p" || *seg == "reel" {
            if i + 1 < segments.len() {
                return Ok(segments[i + 1].to_string());
            }
        }
    }
    Err(format!("could not find Instagram shortcode in path: {path}"))
}

/// YouTube video id: from `?v=<id>`, `/watch?v=<id>`, `/<id>`, `/shorts/<id>`.
fn extract_youtube_id(url: &Url) -> Result<String, String> {
    // Query param `v`
    if let Some((_, v)) = url.query_pairs().find(|(k, _)| k == "v") {
        return Ok(v.to_string());
    }
    let path = url.path();
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    // /watch?v=... already handled; /<id> or /shorts/<id>
    if segments.first() == Some(&"shorts") && segments.len() >= 2 {
        return Ok(segments[1].to_string());
    }
    if segments.first() == Some(&"watch") {
        // /watch/<id>
        if segments.len() >= 2 {
            return Ok(segments[1].to_string());
        }
    }
    // Bare /<id> (single segment, not a known route)
    if segments.len() == 1 && segments[0] != "home" && segments[0] != "live" && segments[0] != "results" {
        return Ok(segments[0].to_string());
    }
    Err(format!("could not find YouTube video id in path: {path}"))
}
