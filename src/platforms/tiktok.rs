//! TikTok pipeline (Phase 2).
//!
//! Strategy (no browser): use the `curl-impersonate` binary (Chrome TLS
//! impersonation) + a logged-in session (Netscape cookies) for all HTTP.
//!
//! - URL: `/@user/video/<id>` (or `/@user/photo/<id>`). Photo posts are the
//!   same item as their `/video/<id>` equivalent, and only the latter is
//!   server-rendered, so the caller normalizes the URL (see
//!   `platform::canonical_tiktok_url`).
//! - Metadata: GET the video page -> embedded JSON
//!   `__UNIVERSAL_DATA_FOR_REHYDRATION__` -> `__DEFAULT_SCOPE__` ->
//!   `webapp.video-detail` -> `itemInfo.itemStruct` (older: `itemInfo.item`).
//!   Photo posts: the images live in `itemStruct.imagePost.images[].imageURL.urlList[]`.
//! - Media: videos from `item.video.bitrateInfo[].PlayAddr.UrlList[0]`
//!   (fallback `item.video.playAddr`); photos from
//!   `itemStruct.imagePost.images[].imageURL.urlList[0]`.
//! - Comments: internal API `/api/comment/list/` (headless, no captcha).

use std::io::Read;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::comment::Comment;
use crate::paths;

/// Parsed TikTok video/photo metadata.
#[derive(Debug, Clone)]
pub struct TikTokVideo {
    pub video_id: String,
    pub url: String,
    pub desc: String,
    pub play_count: Option<u64>,
    pub digg_count: Option<u64>,
    pub comment_count: Option<u64>,
    pub share_count: Option<u64>,
    pub collect_count: Option<u64>,
    pub author: String,
    pub verified: bool,
    pub hashtags: Vec<String>,
    pub music: String,
    pub create_time: String,
    /// Primary media URL (video playAddr). Empty for photo posts.
    pub media_url: String,
    /// Image URLs (photo posts), in order.
    pub image_urls: Vec<String>,
    /// Whether this item is a photo post.
    pub is_photo: bool,
}

/// Options for the TikTok run.
#[derive(Debug, Clone)]
pub struct TikTokOpts {
    pub max_comments: usize,
    pub no_comments: bool,
    pub no_download: bool,
    /// Fetch comments via the internal API (headless, no captcha). Skipped by
    /// default so the pipeline stays fully automatic.
    pub tiktok_comments: bool,
}

/// Run the full TikTok pipeline. Returns the video + downloaded media + comments.
///
/// Synchronous (all HTTP goes through the curl-impersonate subprocess); callers
/// should run it in a blocking context.
pub fn run(
    url: &str,
    video_id: &str,
    opts: &TikTokOpts,
    downloads_dir: &Path,
    cookie_file: Option<&Path>,
) -> Result<(TikTokVideo, Vec<String>, Vec<Comment>)> {
    // 1. Metadata: fetch the (canonical) page and parse the embedded JSON.
    let html = retry(
        || http_get_memory(url, cookie_file, &[]),
        3,
        "TikTok: page fetch",
    )?;
    let html = std::str::from_utf8(&html)
        .with_context(|| "page response is not valid UTF-8")?;
    let value = extract_rehydration_json(html)
        .ok_or_else(|| anyhow::anyhow!("no rehydration JSON found on page (anti-bot wall or blocked IP?)"))?;

    let video = parse_metadata(&Some(value), video_id, url)
        .with_context(|| "failed to extract TikTok metadata (format change or not loaded?)")?;
    tracing::info!("[tiktok] metadata: author={} likes={:?}", video.author, video.digg_count);

    // 2. Media download (video or photos).
    let downloaded = if opts.no_download {
        Vec::new()
    } else {
        let mut downloaded = Vec::new();
        if video.is_photo {
            for (i, img_url) in video.image_urls.iter().enumerate() {
                let out = downloads_dir.join(format!("photo_{i}.jpg"));
                if let Ok(size) = http_download(img_url, cookie_file, &[], &out, 10 * 1024, true) {
                    downloaded.push(format!("{out:?} ({} bytes)", size));
                } else {
                    tracing::warn!("[tiktok] failed to download image: {img_url}");
                }
            }
        } else if !video.media_url.is_empty() {
            let out = downloads_dir.join(format!("{video_id}.mp4"));
            let referer = [("Referer", "https://www.tiktok.com/")];
            if let Ok(size) = http_download(&video.media_url, cookie_file, &referer, &out, 100 * 1024, false) {
                downloaded.push(format!("{out:?} ({} bytes)", size));
            } else {
                tracing::warn!("[tiktok] failed to download video: {}", video.media_url);
            }
        }
        downloaded
    };

    // 3. Comments.
    // Comments are fetched from the internal API only on explicit user request
    // (`--tiktok-comments`); by default the pipeline stays fully automatic and
    // the report shows no comments.
    let comments = if opts.no_comments || !opts.tiktok_comments {
        Vec::new()
    } else {
        fetch_comments(cookie_file, video_id, opts.max_comments)
            .with_context(|| "failed to fetch TikTok comments")?
    };

    Ok((video, downloaded, comments))
}

/// Perform a GET with the curl-impersonate binary, returning the response body
/// in memory. The HTTP status is not returned; callers infer success from the
/// body content (e.g. presence of the rehydration JSON).
fn http_get_memory(
    url: &str,
    cookie_file: Option<&Path>,
    headers: &[(&str, &str)],
) -> Result<Vec<u8>> {
    let bin = paths::curl_impersonate_path();
    let mut cmd = Command::new(&bin);
    if let Some(ca) = paths::ca_bundle_path() {
        cmd.arg("--cacert").arg(&ca);
    }
    if let Some(cf) = cookie_file {
        cmd.arg("-b").arg(cf);
    }
    for (k, v) in headers {
        cmd.arg("-H").arg(format!("{k}: {v}"));
    }
    cmd.args(["--location", "-s", "--compressed"]);
    cmd.arg(url);
    let out = cmd
        .output()
        .with_context(|| format!("failed to run curl-impersonate for {url}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow::anyhow!(
            "curl-impersonate failed for {url} ({}): {}",
            out.status,
            err.trim()
        ));
    }
    Ok(out.stdout)
}

/// Download `url` to `out_path` via the curl-impersonate binary.
///
/// Fails if the HTTP status is >= 400 or the resulting file is smaller than
/// `min_bytes` (guards against HTML error pages / empty blobs). If
/// `expect_image` is set, the file must start with a known image signature
/// (JPEG/PNG/WebP), which catches HTML error pages of any size. Returns the
/// number of bytes written.
fn http_download(
    url: &str,
    cookie_file: Option<&Path>,
    headers: &[(&str, &str)],
    out_path: &Path,
    min_bytes: u64,
    expect_image: bool,
) -> Result<u64> {
    let bin = paths::curl_impersonate_path();
    let mut cmd = Command::new(&bin);
    if let Some(ca) = paths::ca_bundle_path() {
        cmd.arg("--cacert").arg(&ca);
    }
    if let Some(cf) = cookie_file {
        cmd.arg("-b").arg(cf);
    }
    for (k, v) in headers {
        cmd.arg("-H").arg(format!("{k}: {v}"));
    }
    cmd.args([
        "--location",
        "-s",
        "--compressed",
        "-o",
        out_path.to_string_lossy().as_ref(),
        "-w",
        "%{http_code}",
    ]);
    cmd.arg(url);
    let out = cmd
        .output()
        .with_context(|| format!("failed to run curl-impersonate for {url}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow::anyhow!(
            "curl-impersonate failed for {url} ({}): {}",
            out.status,
            err.trim()
        ));
    }
    let status: u32 = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .with_context(|| "failed to parse HTTP status from curl-impersonate")?;
    if status >= 400 {
        return Err(anyhow::anyhow!("download failed: HTTP {status} for {url}"));
    }
    let bytes = std::fs::metadata(out_path).map(|m| m.len()).unwrap_or(0);
    if bytes < min_bytes {
        return Err(anyhow::anyhow!(
            "download too small: {bytes} bytes < {min_bytes} for {url}"
        ));
    }
    if expect_image && !looks_like_image(out_path) {
        return Err(anyhow::anyhow!("downloaded content is not an image for {url}"));
    }
    Ok(bytes)
}

/// Returns true if the file starts with a known image magic signature
/// (JPEG, PNG, or WebP).
fn looks_like_image(path: &Path) -> bool {
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut head = [0u8; 16];
    let n = match f.read(&mut head) {
        Ok(n) => n,
        Err(_) => return false,
    };
    match &head[..n] {
        [0xFF, 0xD8, 0xFF, ..] => true, // JPEG
        [0x89, b'P', b'N', b'G', ..] => true, // PNG
        [b'R', b'I', b'F', b'F', _, _, _, b'W', b'E', b'B', b'P', ..] => true, // WebP
        _ => false,
    }
}

/// Run `f` up to `attempts` times, retrying on failure with a growing delay.
fn retry<T>(mut f: impl FnMut() -> Result<T>, attempts: u32, what: &str) -> Result<T> {
    let mut last: Option<Result<T>> = None;
    for i in 1..=attempts {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) => {
                if i < attempts {
                    let delay = std::time::Duration::from_secs(i as u64);
                    tracing::warn!(
                        "[tiktok] {what}: attempt {i}/{attempts} failed: {e}; retrying in {delay:?}"
                    );
                    std::thread::sleep(delay);
                }
                last = Some(Err(e));
            }
        }
    }
    last.unwrap_or_else(|| Err(anyhow::anyhow!("{what}: failed after {attempts} attempts")))
}

/// Extract and parse the `__UNIVERSAL_DATA_FOR_REHYDRATION__` JSON from the page.
pub fn extract_rehydration_json(html: &str) -> Option<Value> {
    let marker = "__UNIVERSAL_DATA_FOR_REHYDRATION__";
    let idx = html.find(marker)?;
    // Find the opening `<script` before the marker and its closing `>`.
    let script_start = html[..idx].rfind("<script")?;
    let body_start = script_start + html[script_start..].find('>')? + 1;
    let body_end = html[body_start..].find("</script>")? + body_start;
    serde_json::from_str(&html[body_start..body_end]).ok()
}

/// Parse metadata from the rehydration JSON object.
pub fn parse_metadata(value: &Option<Value>, video_id: &str, url: &str) -> Result<TikTokVideo> {
    let value = value
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("no rehydration JSON found on page"))?;

    // The video-detail object moved from nested `webapp` -> `video-detail` to a
    // flat dotted key `"webapp.video-detail"`; support both.
    let video_detail = value
        .get("__DEFAULT_SCOPE__")
        .and_then(|d| {
            d.get("webapp.video-detail")
                .or_else(|| d.get("webapp").and_then(|w| w.get("video-detail")))
        });

    let item = video_detail
        .and_then(|vd| vd.get("itemInfo"))
        .and_then(|ii| ii.get("itemStruct"))
        .or_else(|| {
            video_detail
                .and_then(|vd| vd.get("itemInfo"))
                .and_then(|ii| ii.get("item"))
        })
        .ok_or_else(|| anyhow::anyhow!("no itemInfo.itemStruct found (format change?)"))?;

    let desc = item.get("desc").and_then(|d| d.as_str()).unwrap_or("").to_string();

    let stats = item.get("stats");
    let play_count = stats.and_then(|s| s.get("playCount")).and_then(|v| v.as_u64());
    let digg_count = stats.and_then(|s| s.get("diggCount")).and_then(|v| v.as_u64());
    let comment_count = stats.and_then(|s| s.get("commentCount")).and_then(|v| v.as_u64());
    let share_count = stats.and_then(|s| s.get("shareCount")).and_then(|v| v.as_u64());
    let collect_count = stats.and_then(|s| s.get("collectCount")).and_then(|v| v.as_u64());

    let author = item
        .get("author")
        .and_then(|a| a.get("nickname"))
        .or_else(|| item.get("author").and_then(|a| a.get("uniqueId")))
        .and_then(|a| a.as_str())
        .unwrap_or("")
        .to_string();

    let verified = item
        .get("author")
        .and_then(|a| a.get("verified"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let hashtags = item
        .get("textExtra")
        .and_then(|t| t.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|e| e.get("hashtagName").and_then(|h| h.as_str()))
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();

    let music = item.get("music").and_then(|m| m.get("title")).and_then(|t| t.as_str()).unwrap_or("").to_string();
    let create_time = item.get("createTime").and_then(|t| t.as_str()).unwrap_or("").to_string();

    // Media URL: pick largest from bitrateInfo, fallback to playAddr (videos).
    let media_url = extract_media_url(item);

    // Photo posts: image URLs from imagePost.images[].imageURL.urlList[0].
    let image_urls: Vec<String> = item
        .get("imagePost")
        .and_then(|ip| ip.get("images"))
        .and_then(|imgs| imgs.as_array())
        .map(|imgs| {
            imgs.iter()
                // imageURL.urlList is an array of URL strings; take the first.
                .filter_map(|img| {
                    img.get("imageURL")
                        .and_then(|u| u.get("urlList"))
                        .and_then(|l| l.as_array())
                        .and_then(|l| l.first())
                        .and_then(|u| u.as_str())
                })
                .filter(|u| !u.is_empty())
                .map(|u| u.to_string())
                .collect()
        })
        .unwrap_or_default();
    let is_photo = !image_urls.is_empty();

    Ok(TikTokVideo {
        video_id: video_id.to_string(),
        url: url.to_string(),
        desc,
        play_count,
        digg_count,
        comment_count,
        share_count,
        collect_count,
        author,
        verified,
        hashtags,
        music,
        create_time,
        media_url,
        image_urls,
        is_photo,
    })
}

/// Pick the largest media URL from `bitrateInfo[].PlayAddr.UrlList[0]`,
/// falling back to `video.playAddr`.
fn extract_media_url(item: &Value) -> String {
    let mut candidates: Vec<(u64, String)> = Vec::new();
    if let Some(bitrate_info) = item.get("video").and_then(|v| v.get("bitrateInfo")).and_then(|b| b.as_array()) {
        for entry in bitrate_info {
            let url = entry
                .get("PlayAddr")
                .and_then(|p| p.get("UrlList"))
                .and_then(|l| l.as_array())
                .and_then(|l| l.first())
                .and_then(|u| u.get("Url").and_then(|u| u.as_str()))
                .unwrap_or("");
            if url.is_empty() {
                continue;
            }
            let size = entry.get("size").and_then(|s| s.as_u64()).unwrap_or(0);
            candidates.push((size, url.to_string()));
        }
    }
    if candidates.is_empty() {
        return item
            .get("video")
            .and_then(|v| v.get("playAddr"))
            .and_then(|p| p.as_str())
            .unwrap_or("")
            .to_string();
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    candidates.first().map(|(_, u)| u.clone()).unwrap_or_default()
}

/// Fetch comments from the internal `/api/comment/list/` API.
///
/// The API is headless (no captcha). It is paginated (35 per page) and the
/// result is sorted by likes (descending), matching the reference behavior.
fn fetch_comments(
    cookie_file: Option<&Path>,
    video_id: &str,
    max_comments: usize,
) -> Result<Vec<Comment>> {
    let mut all: Vec<Comment> = Vec::new();
    let mut cursor: i64 = 0;
    let mut page_no = 0;
    while all.len() < max_comments && page_no < (max_comments / 35 + 1) {
        let params = format!(
            "aweme_id={video_id}&cursor={cursor}&count=35&current_region=US&aid=1988&item_id={video_id}&device_platform=webapp&app_language=en"
        );
        let url = format!("https://www.tiktok.com/api/comment/list/?{params}");
        let body = retry(
            || http_get_memory(&url, cookie_file, &[]),
            3,
            &format!("TikTok: comment API page {}", page_no + 1),
        )?;
        let data: Value = serde_json::from_slice(&body)
            .with_context(|| "comment API returned invalid JSON")?;

        let comments = match data.get("comments").and_then(|c| c.as_array()) {
            Some(c) => c,
            None => break, // no comments field (IP block or done)
        };
        if comments.is_empty() {
            // Empty page: likely IP block or no more comments.
            break;
        }
        for c in comments {
            let user = c
                .get("user")
                .and_then(|u| u.get("uniqueId"))
                .or_else(|| c.get("user").and_then(|u| u.get("unique_id")))
                .and_then(|u| u.as_str())
                .unwrap_or("");
            let text = c.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string();
            let likes = c.get("diggCount").or_else(|| c.get("digg_count")).and_then(|l| l.as_f64());
            all.push(Comment {
                permalink: String::new(),
                username: user.to_string(),
                text,
                likes,
                is_reply: false,
                images: Vec::new(),
                time: None,
            });
        }

        let has_more = data.get("hasMore").and_then(|h| h.as_bool()).unwrap_or(false);
        if !has_more {
            break;
        }
        cursor = data.get("cursor").and_then(|c| c.as_i64()).unwrap_or(0);
        if cursor == 0 {
            break;
        }
        page_no += 1;
    }

    // Sort by likes (descending) and keep the top `max_comments`.
    all.sort_by(|a, b| b.likes.unwrap_or(0.0).partial_cmp(&a.likes.unwrap_or(0.0)).unwrap_or(std::cmp::Ordering::Equal));
    all.truncate(max_comments);
    Ok(all)
}
