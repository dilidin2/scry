//! YouTube pipeline (Phase 2): video + search.
//!
//! Spec:
//! - Video: open `/watch?v=<id>`; wait for `h1.ytd-watch-metadata`.
//! - Metadata: extract the needed fields from `ytInitialData`/`ytInitialPlayerResponse`
//!   in-page (too large to round-trip through the protocol); DOM fallback for fields.
//! - Download: the player downloads via a signed POST (opaque body) that can't be
//!   reconstructed, so the media download is delegated to `yt-dlp` (external
//!   dependency; see SPEC §YouTube). Cookies (Netscape) are passed when available.
//! - Comments: scroll page via JS until `ytd-comment-thread-renderer`; extract per
//!   thread (author, text, likes, replies).
//! - Search: parse `ytInitialData` search results with JS-side field extraction.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

use crate::browser::BrowserSession;
use crate::comment::Comment;

/// Parsed YouTube video metadata.
#[derive(Debug, Clone)]
pub struct YouTubeVideo {
    pub video_id: String,
    pub url: String,
    pub title: String,
    pub channel: String,
    pub published_at: String,
    pub view_count: Option<u64>,
    pub like_count: Option<u64>,
    pub comment_count: Option<u64>,
    pub duration: String,
    pub description: String,
}

/// A single YouTube search result.
#[derive(Debug, Clone)]
pub struct SearchResult {
    pub title: String,
    pub channel: String,
    pub url: String,
    pub view_count: String,
    pub duration: String,
    pub published: String,
}

/// Options for the YouTube run.
#[derive(Debug, Clone)]
pub struct YoutubeOpts {
    pub max_comments: usize,
    pub no_comments: bool,
    pub no_download: bool,
    /// Reuse an existing download in the per-video dir instead of
    /// re-downloading (used by `--frames`, which re-runs the pipeline on the
    /// same video — re-fetching a long video would be wasteful).
    pub reuse_download: bool,
}

/// Run the full YouTube video pipeline. Returns the video + media + comments.
pub async fn run(
    session: &BrowserSession,
    url: &str,
    video_id: &str,
    opts: &YoutubeOpts,
    downloads_dir: &Path,
    cookie_file: Option<&Path>,
) -> Result<(YouTubeVideo, Vec<String>, Vec<Comment>)> {
    // 1. Goto the video page; wait for the title.
    session.goto(url, 5).await?;
    session.wait_for_selector("h1.ytd-watch-metadata").await
        .with_context(|| "YouTube page did not load (h1.ytd-watch-metadata not found)")?;

    // 2. Metadata.
    let data = extract_video_data(session).await?;
    let video = parse_metadata(session, &data, video_id, url)
        .await
        .with_context(|| "failed to extract YouTube metadata (format change?)")?;
    tracing::info!("[youtube] metadata: title={} channel={}", video.title, video.channel);

    // 3. Media: download via yt-dlp (non-fatal — metadata and comments are still reported).
    let downloaded = if opts.no_download {
        Vec::new()
    } else {
        let url = url.to_string();
        let out_dir = downloads_dir.to_path_buf();
        let video_id = video_id.to_string();
        let cookie_file = cookie_file.map(PathBuf::from);
        let reuse = opts.reuse_download;
        match tokio::task::spawn_blocking(move || {
            download_video(&url, &out_dir, &video_id, cookie_file.as_deref(), reuse)
        })
        .await
        .with_context(|| "failed to run yt-dlp download")?
        {
            Ok(Some((path, size))) => {
                tracing::info!("[youtube] downloaded {} bytes to {path:?}", size);
                vec![format!("{path:?} ({} bytes)", size)]
            }
            Ok(None) => {
                tracing::warn!("[youtube] yt-dlp produced no file; no media downloaded");
                Vec::new()
            }
            Err(e) => {
                tracing::warn!("[youtube] video download failed: {e}");
                Vec::new()
            }
        }
    };

    // 4. Comments.
    let comments = if opts.no_comments {
        Vec::new()
    } else {
        scrape_comments(session, opts.max_comments).await
            .with_context(|| "failed to scrape YouTube comments")?
    };

    Ok((video, downloaded, comments))
}

/// Download the video via `yt-dlp` (subprocess) into `downloads_dir`.
///
/// The player downloads the video via a signed POST with an opaque body that we
/// can't reconstruct, and in-browser capture was fragile, so the media download
/// is delegated to yt-dlp (external dependency; see SPEC §YouTube). Cookies
/// (Netscape) are passed when available.
///
/// yt-dlp is given a literal output path without an extension; it appends the
/// format's real extension, so the actual file is discovered in `downloads_dir`
/// afterwards (the dir is per-video, so only this video's files are present).
///
/// Returns the downloaded path + size, or `Ok(None)` if no file was produced.
fn download_video(
    url: &str,
    downloads_dir: &Path,
    video_id: &str,
    cookie_file: Option<&Path>,
    reuse: bool,
) -> Result<Option<(PathBuf, u64)>> {
    // Reuse a previous download when allowed (the per-video dir lives in
    // /tmp/scry, so a reused file is from this boot's run of the same video).
    if reuse {
        if let Some(found) = find_existing_video(downloads_dir, video_id) {
            tracing::info!(
                "[youtube] reusing existing download: {found:?} ({} bytes)",
                found.1
            );
            return Ok(Some(found));
        }
    }

    // Remove any stale output for this video so we always download fresh.
    if let Ok(entries) = std::fs::read_dir(downloads_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(&format!("{video_id}.")) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    // Literal output path, no extension: yt-dlp appends the format's extension.
    let out_base = downloads_dir.join(video_id);
    let mut cmd = std::process::Command::new("yt-dlp");
    cmd.arg("--output")
        .arg(&out_base)
        .arg("--format")
        .arg("bestvideo+bestaudio/best")
        .arg("-q")
        .arg("--no-progress");
    if let Some(cookie_file) = cookie_file {
        cmd.arg("--cookies").arg(cookie_file);
    }
    cmd.arg(url);

    let output = cmd
        .output()
        .with_context(|| "failed to run yt-dlp (is it installed?)")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow::anyhow!("yt-dlp failed: {stderr}"));
    }

    // Discover the actual file: `<video_id>.<ext>` in the per-video dir.
    Ok(find_existing_video(downloads_dir, video_id))
}

/// Find a previously downloaded file for `video_id` (`<video_id>.<ext>`,
/// non-empty) in `downloads_dir`.
fn find_existing_video(downloads_dir: &Path, video_id: &str) -> Option<(PathBuf, u64)> {
    let mut found = None;
    if let Ok(entries) = std::fs::read_dir(downloads_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with(&format!("{video_id}.")) {
                continue;
            }
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if let Ok(meta) = std::fs::metadata(&path) {
                if meta.len() > 0 {
                    found = Some((path, meta.len()));
                }
            }
        }
    }
    found
}

/// JS (as a string): extract compact video metadata + media URL from the page.
///
/// The full `ytInitialData`/`ytInitialPlayerResponse` JSON is too large to
/// round-trip through the Playwright protocol (recursion limit), especially
/// when authenticated, so only the needed fields are extracted in-page.
const VIDEO_DATA_JS: &str = r#"(() => {
    function extractObject(text) {
        const start = text.indexOf('{');
        if (start === -1) return null;
        let depth = 0;
        let inStr = null;
        let esc = false;
        for (let i = start; i < text.length; i++) {
            const c = text[i];
            if (esc) { esc = false; continue; }
            if (inStr) {
                if (c === '\\') esc = true;
                else if (c === inStr) inStr = null;
            } else if (c === '"' || c === "'" || c === '`') {
                inStr = c;
            } else if (c === '{') depth++;
            else if (c === '}') {
                depth--;
                if (depth === 0) return text.slice(start, i + 1);
            }
        }
        return null;
    }
    // Text of a YouTube text element: string, `simpleText` or joined `runs[].text`.
    function textOf(obj) {
        if (!obj) return '';
        if (typeof obj === 'string') return obj;
        if (obj.simpleText) return obj.simpleText;
        if (obj.runs && obj.runs.length) return obj.runs.map(r => r.text || '').join('');
        return '';
    }
    // Pick the largest JSON object among matching script tags (the main
    // ytInitialData / ytInitialPlayerResponse script is by far the biggest).
    let initial = null, initialLen = -1;
    let player = null, playerLen = -1;
    for (const el of document.querySelectorAll('script')) {
        const text = el.textContent || '';
        if (!/^\s*(?:var\s+|window\.)?ytInitialData\s*=/.test(text)) continue;
        const json = extractObject(text);
        if (!json) continue;
        try {
            const d = JSON.parse(json);
            if (json.length > initialLen) { initial = d; initialLen = json.length; }
        } catch (e) {}
    }
    for (const el of document.querySelectorAll('script')) {
        const text = el.textContent || '';
        if (!/^\s*(?:var\s+|window\.)?ytInitialPlayerResponse\s*=/.test(text)) continue;
        const json = extractObject(text);
        if (!json) continue;
        try {
            const d = JSON.parse(json);
            if (json.length > playerLen) { player = d; playerLen = json.length; }
        } catch (e) {}
    }
    if (!initial && !player) return null;
    // videoDetails: newer pages in ytInitialPlayerResponse, older in ytInitialData.
    const vd = (player && player.videoDetails) || (initial && initial.videoDetails) || null;
    // microformat: newer pages in ytInitialPlayerResponse.microformat.playerMicroformatRenderer,
    // older pages in ytInitialData.microformat.microformatDataRenderer.videoDetails.
    const mf = (player && player.microformat && player.microformat.playerMicroformatRenderer)
        || (initial && initial.microformat && initial.microformat.microformatDataRenderer && initial.microformat.microformatDataRenderer.videoDetails)
        || null;
    return {
        title: textOf(vd && vd.title) || textOf(mf && mf.title),
        channel: textOf(vd && vd.ownerChannelName) || textOf(vd && vd.author) || textOf(mf && mf.ownerChannelName),
        description: textOf(vd && vd.shortDescription) || textOf(mf && mf.description),
        viewCount: textOf(vd && vd.viewCount) || textOf(mf && mf.viewCount),
        likeCount: textOf(vd && vd.likeCount) || textOf(mf && mf.likeCount),
        commentCount: textOf(vd && vd.commentCount) || textOf(mf && mf.commentCount),
        publishDate: (mf && (mf.publishDate || mf.uploadDate)) || (vd && vd.publishedAt) || '',
        lengthSeconds: (vd && vd.lengthSeconds) || '',
        duration: (vd && vd.duration) || '',
    };
})()"#;

/// Extract compact video metadata + media URL from the page (see `VIDEO_DATA_JS`).
pub async fn extract_video_data(session: &BrowserSession) -> Result<Option<Value>> {
    session
        .evaluate::<serde_json::Value, Option<Value>>(VIDEO_DATA_JS, None)
        .await
        .with_context(|| "failed to extract YouTube video data")
}

/// Parse metadata from the compact page data (with DOM fallback for fields).
///
/// `data` is the compact object produced by `extract_video_data`; the full JSON
/// payloads are never round-tripped through the protocol (see `VIDEO_DATA_JS`).
pub async fn parse_metadata(
    session: &BrowserSession,
    data: &Option<Value>,
    video_id: &str,
    url: &str,
) -> Result<YouTubeVideo> {
    let get = |key: &str| -> String {
        data.as_ref()
            .and_then(|v| v.get(key))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string()
    };

    let title = if get("title").is_empty() {
        session
            .evaluate_value(r#"document.querySelector('h1.ytd-watch-metadata')?.textContent || ''"#)
            .await
            .unwrap_or_default()
    } else {
        get("title")
    };

    let channel = if get("channel").is_empty() {
        session
            .evaluate_value(r#"document.querySelector('#owner #channel-name a')?.textContent || ''"#)
            .await
            .unwrap_or_default()
    } else {
        get("channel")
    };

    let description = if get("description").is_empty() {
        session
            .evaluate_value(r#"document.querySelector('#description-inline-expander')?.textContent || ''"#)
            .await
            .unwrap_or_default()
    } else {
        get("description")
    };

    let view_count = parse_count_str(&get("viewCount"));
    let like_count = parse_count_str(&get("likeCount"));
    let comment_count = parse_count_str(&get("commentCount"));
    let published_at = get("publishDate");
    let duration = if get("lengthSeconds").is_empty() {
        get("duration")
    } else {
        format_seconds(&get("lengthSeconds"))
    };

    Ok(YouTubeVideo {
        video_id: video_id.to_string(),
        url: url.to_string(),
        title,
        channel,
        published_at,
        view_count,
        like_count,
        comment_count,
        duration,
        description,
    })
}

/// Format a duration expressed in seconds (e.g. `"213"`) as `"H:MM:SS"`.
fn format_seconds(s: &str) -> String {
    if let Ok(secs) = s.parse::<u64>() {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        let sec = secs % 60;
        if h > 0 {
            format!("{h}:{m:02}:{sec:02}")
        } else {
            format!("{m}:{sec:02}")
        }
    } else {
        s.to_string()
    }
}

/// Parse a count expressed as a string (e.g. `"1,842,208,369"`).
fn parse_count_str(s: &str) -> Option<u64> {
    s.replace(',', "").parse::<u64>().ok()
}

/// Scrape YouTube comments by scrolling the page and extracting per thread.
pub async fn scrape_comments(session: &BrowserSession, max_comments: usize) -> Result<Vec<Comment>> {
    // Scroll until comment threads appear (max 6 times, 3s each).
    let mut found = false;
    for _ in 0..6 {
        let count = session
            .evaluate_value(r#"document.querySelectorAll('.ytd-comment-thread-renderer').length"#)
            .await
            .unwrap_or_else(|_| "0".to_string());
        if count != "0" {
            found = true;
            break;
        }
        let js = r#"window.scrollBy(0, 1200);"#;
        session.evaluate_value(js).await.ok();
        tokio::time::sleep(tokio::time::Duration::from_secs(3)).await;
    }
    if !found {
        tracing::warn!("[youtube] no comment threads found");
        return Ok(Vec::new());
    }

    // Extract comments from the DOM.
    let js = r#"
        (() => {
            const out = [];
            const seen = new Set();
            const threads = document.querySelectorAll('.ytd-comment-thread-renderer');
            for (const t of threads) {
                if (t.hasAttribute('hidden')) continue;
                const author = (t.querySelector('#author-text')?.textContent || '').trim().replace(/^@/, '');
                const text = (t.querySelector('#content-text')?.textContent || '').trim();
                if (!text) continue;
                if (seen.has(text)) continue;
                seen.add(text);
                // Like count: the like button's aria-label contains the count
                // (e.g. "Metti Mi piace a questo commento insieme ad altre 571K persone").
                let likes = null;
                for (const btn of t.querySelectorAll('button, [role="button"]')) {
                    const label = btn.getAttribute('aria-label') || '';
                    if (!/mi piace|like this comment/i.test(label)) continue;
                    const m = /([\d,]+)\s*([kKmM]?)\b/.exec(label);
                    if (m) {
                        let n = parseInt(m[1].replace(/,/g, ''), 10);
                        if (m[2] === 'k' || m[2] === 'K') n *= 1000;
                        else if (m[2] === 'm' || m[2] === 'M') n *= 1000000;
                        likes = n;
                    }
                    break;
                }
                out.push({ permalink: '', username: author, text, likes, is_reply: false, images: [], time: null });
            }
            return out;
        })()
    "#;
    let mut comments = session
        .evaluate::<serde_json::Value, Vec<Comment>>(js, None)
        .await
        .with_context(|| "failed to evaluate YouTube comment extraction JS")?;
    if comments.len() > max_comments {
        comments.truncate(max_comments);
    }
    Ok(comments)
}

/// JS (as a string): extract the top search results from `ytInitialData`.
/// The `__MAX_RESULTS__` placeholder is replaced at runtime with the max count.
const SEARCH_RESULTS_JS: &str = r#"(() => {
    function extractObject(text) {
        const start = text.indexOf('{');
        if (start === -1) return null;
        let depth = 0;
        let inStr = null;
        let esc = false;
        for (let i = start; i < text.length; i++) {
            const c = text[i];
            if (esc) { esc = false; continue; }
            if (inStr) {
                if (c === '\\') esc = true;
                else if (c === inStr) inStr = null;
            } else if (c === '"' || c === "'" || c === '`') {
                inStr = c;
            } else if (c === '{') depth++;
            else if (c === '}') {
                depth--;
                if (depth === 0) return text.slice(start, i + 1);
            }
        }
        return null;
    }
    // Text of a YouTube text element: `simpleText` or the joined `runs[].text`.
    function textOf(obj) {
        if (!obj) return '';
        if (typeof obj === 'string') return obj;
        if (obj.simpleText) return obj.simpleText;
        if (obj.runs && obj.runs.length) return obj.runs.map(r => r.text || '').join('');
        return '';
    }
    for (const el of document.querySelectorAll('script')) {
        const text = el.textContent || '';
        if (!/^\s*(?:var\s+|window\.)?ytInitialData\s*=/.test(text)) continue;
        const json = extractObject(text);
        if (!json) continue;
        try {
            const data = JSON.parse(json);
            // Items: old layout (`content.items`), then the modern search layout
            // (`contents.twoColumnSearchResultsRenderer.primaryContents.sectionListRenderer.contents[].itemSectionRenderer.contents[]`).
            let items = (data.content && data.content.items) || (data.contents && data.contents.items) || [];
            if (items.length === 0) {
                const tcsr = data.contents && data.contents.twoColumnSearchResultsRenderer;
                const pcr = tcsr && tcsr.primaryContents;
                const slr = pcr && pcr.sectionListRenderer;
                for (const section of (slr && slr.contents) || []) {
                    const isr = section.itemSectionRenderer;
                    for (const item of (isr && isr.contents) || []) items.push(item);
                }
            }
            return items.slice(0, __MAX_RESULTS__).map(item => {
                const vr = item.videoRenderer;
                if (!vr) return null;
                const url = vr.videoUrl
                    ? vr.videoUrl
                    : (vr.videoId ? 'https://www.youtube.com/watch?v=' + vr.videoId : '');
                return {
                    title: textOf(vr.title),
                    channel: textOf(vr.ownerText),
                    url,
                    viewCount: textOf(vr.viewCountText),
                    duration: textOf(vr.lengthText),
                    published: textOf(vr.publishedTimeText),
                };
            }).filter(Boolean);
        } catch (e) {}
    }
    return null;
})()"#;




/// Run the YouTube search. Returns the top-N results.
pub async fn search(session: &BrowserSession, query: &str, max_results: usize) -> Result<Vec<SearchResult>> {
    let url = format!("https://www.youtube.com/results?q={}", url_encoded(query));
    session.goto(&url, 5).await?;
    // Wait for results.
    session
        .wait_for_any(".ytd-video-renderer")
        .await
        .with_context(|| "YouTube search results did not load")?;

    // Extract the needed fields on the JS side: the full `ytInitialData` on a
    // search page is too large to round-trip through the protocol.
    let js = SEARCH_RESULTS_JS.replace("__MAX_RESULTS__", &max_results.to_string());
    let items: Vec<Value> = session
        .evaluate::<serde_json::Value, Vec<Value>>(&js, None)
        .await
        .with_context(|| "failed to extract YouTube search results")?;
    let results = parse_search(&items, max_results)
        .with_context(|| "failed to parse YouTube search results")?;
    Ok(results)
}

fn url_encoded(s: &str) -> String {
    // Minimal URL encoding for query strings.
    let mut out = String::new();
    for c in s.chars() {
        match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' | '~' => out.push(c),
            ' ' => out.push_str("%20"),
            c => {
                let b = c as u8;
                out.push_str(&format!("{:02x}", b));
            }
        }
    }
    out
}

/// Parse search results from the `videoRenderer` items.
pub fn parse_search(items: &[Value], max_results: usize) -> Result<Vec<SearchResult>> {
    if items.is_empty() {
        return Err(anyhow::anyhow!("no search results found in ytInitialData"));
    }

    let mut results = Vec::new();
    for item in items {
        if results.len() >= max_results {
            break;
        }
        let title = item.get("title").and_then(|t| t.as_str()).unwrap_or("").to_string();
        let channel = item.get("channel").and_then(|c| c.as_str()).unwrap_or("").to_string();
        let url = item.get("url").and_then(|u| u.as_str()).unwrap_or("").to_string();
        let view_count = item.get("viewCount").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let duration = item.get("duration").and_then(|d| d.as_str()).unwrap_or("").to_string();
        let published = item.get("published").and_then(|p| p.as_str()).unwrap_or("").to_string();

        results.push(SearchResult {
            title,
            channel,
            url,
            view_count,
            duration,
            published,
        });
    }
    Ok(results)
}
