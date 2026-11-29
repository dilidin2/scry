//! YouTube pipeline (Phase 2): video + search.
//!
//! Spec:
//! - Video: open `/watch?v=<id>`; wait for `h1.ytd-watch-metadata`.
//! - Metadata: prefer `ytInitialData` (`videoDetails`, `ownerText.content`,
//!   description). Fallback DOM selectors.
//! - Download: `ytInitialData.playerResponse.formats` — largest progressive mp4
//!   (video+audio); download via browser request context.
//! - Comments: scroll page via JS until `ytd-comment-thread-renderer`; extract per
//!   thread (author, text, likes, replies).
//! - Search: parse `ytInitialData.content.items[]` → `videoRenderer`.

use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::browser::BrowserSession;
use crate::comment::Comment;
use crate::download::download_media;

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
    pub media_url: String,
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
}

/// Run the full YouTube video pipeline. Returns the video + media + comments.
pub async fn run(
    session: &BrowserSession,
    url: &str,
    video_id: &str,
    opts: &YoutubeOpts,
    downloads_dir: &Path,
) -> Result<(YouTubeVideo, Vec<String>, Vec<Comment>)> {
    // 1. Goto the video page; wait for the title.
    session.goto(url, 5).await?;
    session.wait_for_selector("h1.ytd-watch-metadata").await
        .with_context(|| "YouTube page did not load (h1.ytd-watch-metadata not found)")?;

    // 2. Metadata.
    let value = extract_yt_initial_data(session).await?;
    let player = extract_player_response(session).await?;
    let video = parse_metadata(session, &value, video_id, url, &player)
        .await
        .with_context(|| "failed to extract YouTube metadata (format change?)")?;
    tracing::info!("[youtube] metadata: title={} channel={}", video.title, video.channel);

    // 3. Media download.
    let downloaded = if opts.no_download || video.media_url.is_empty() {
        Vec::new()
    } else {
        let mut downloaded = Vec::new();
        let out = downloads_dir.join(format!("{}.mp4", video_id));
        if let Ok(size) = download_media(
            session.request_ctx(),
            &video.media_url,
            "https://www.youtube.com/",
            &out,
            100 * 1024, // sanity check >100KB
            2,
        )
        .await
        {
            downloaded.push(format!("{out:?} ({} bytes)", size));
        } else {
            tracing::warn!("[youtube] failed to download video: {}", video.media_url);
        }
        downloaded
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

/// JS helper: extract the balanced JSON object starting at the first `{` in
/// the text (script tags may carry extra JS after the JSON literal).
fn extract_object_js() -> &'static str {
    r#"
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
    "#
}

/// Extract and parse the `ytInitialData` JSON from the page.
pub async fn extract_yt_initial_data(session: &BrowserSession) -> Result<Option<Value>> {
    let js = format!(
        "(() => {{\n        {}\n        for (const el of document.querySelectorAll('script')) {{\n            const text = el.textContent || '';\n            if (!/^\\s*(?:var\\s+|window\\.)?ytInitialData\\s*=/.test(text)) continue;\n            const json = extractObject(text);\n            if (!json) continue;\n            try {{\n                return JSON.parse(json);\n            }} catch (e) {{}}\n        }}\n        return null;\n    }})()",
        extract_object_js()
    );
    session
        .evaluate::<serde_json::Value, Option<Value>>(&js, None)
        .await
        .with_context(|| "failed to extract ytInitialData")
}

/// Extract the `ytInitialPlayerResponse` JSON (player formats, for download)
/// from the page. Older pages carry the player response inside `ytInitialData`.
pub async fn extract_player_response(session: &BrowserSession) -> Result<Option<Value>> {
    let js = format!(
        "(() => {{\n        {}\n        for (const el of document.querySelectorAll('script')) {{\n            const text = el.textContent || '';\n            if (!/^\\s*(?:var\\s+|window\\.)?ytInitialPlayerResponse\\s*=/.test(text)) continue;\n            const json = extractObject(text);\n            if (!json) continue;\n            try {{\n                return JSON.parse(json);\n            }} catch (e) {{}}\n        }}\n        return null;\n    }})()",
        extract_object_js()
    );
    session
        .evaluate::<serde_json::Value, Option<Value>>(&js, None)
        .await
        .with_context(|| "failed to extract player response")
}

/// Parse metadata from the page's JSON payloads (with DOM fallback for fields).
///
/// Newer pages carry the video details in `ytInitialPlayerResponse.videoDetails`;
/// older pages in `ytInitialData.videoDetails`.
pub async fn parse_metadata(
    session: &BrowserSession,
    value: &Option<Value>,
    video_id: &str,
    url: &str,
    player: &Option<Value>,
) -> Result<YouTubeVideo> {
    // `videoDetails`: newer pages carry it in `ytInitialPlayerResponse`,
    // older pages in `ytInitialData`.
    let video_details = player
        .as_ref()
        .and_then(|p| p.get("videoDetails"))
        .or_else(|| value.as_ref().and_then(|v| v.get("videoDetails")));

    // The microformat renderer holds the fuller stats (likes, publish date, description):
    // newer pages use `ytInitialPlayerResponse.microformat.playerMicroformatRenderer`,
    // older pages `ytInitialData.microformat.microformatDataRenderer.videoDetails`.
    let microformat = player
        .as_ref()
        .and_then(|p| p.get("microformat"))
        .and_then(|m| m.get("playerMicroformatRenderer"))
        .or_else(|| {
            value.as_ref()
                .and_then(|v| v.get("microformat"))
                .and_then(|m| m.get("microformatDataRenderer"))
                .and_then(|m| m.get("videoDetails"))
        });

    let title = match field(video_details, microformat, "title") {
        Some(s) => s.to_string(),
        None => session
            .evaluate_value(r#"document.querySelector('h1.ytd-watch-metadata')?.textContent || ''"#)
            .await
            .unwrap_or_default(),
    };

    let channel = match field(video_details, microformat, "ownerChannelName")
        .or_else(|| field(video_details, microformat, "author"))
    {
        Some(s) => s.to_string(),
        None => session
            .evaluate_value(r#"document.querySelector('#owner #channel-name a')?.textContent || ''"#)
            .await
            .unwrap_or_default(),
    };

    let description = match field(video_details, microformat, "shortDescription")
        .or_else(|| field(video_details, microformat, "description"))
    {
        Some(s) => s.to_string(),
        None => session
            .evaluate_value(r#"document.querySelector('#description-inline-expander')?.textContent || ''"#)
            .await
            .unwrap_or_default(),
    };

    let view_count = field(video_details, microformat, "viewCount").and_then(parse_count_str);
    let like_count = field(video_details, microformat, "likeCount").and_then(parse_count_str);
    let comment_count = field(video_details, microformat, "commentCount").and_then(parse_count_str);
    let published_at = field(microformat, video_details, "publishDate")
        .or_else(|| field(microformat, video_details, "uploadDate"))
        .or_else(|| field(video_details, microformat, "publishedAt"))
        .unwrap_or("")
        .to_string();
    let duration = match field(video_details, microformat, "lengthSeconds") {
        Some(s) => format_seconds(s),
        None => field(video_details, microformat, "duration").unwrap_or("").to_string(),
    };

    // Media URL: largest progressive format (has both video + audio).
    // Newer pages keep the player response in a separate script (`ytInitialPlayerResponse`);
    // older ones embed it as `ytInitialData.playerResponse`.
    let media_url = match player.as_ref().or_else(|| value.as_ref().and_then(|v| v.get("playerResponse"))) {
        Some(pr) => extract_media_url(pr),
        None => String::new(),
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
        media_url,
    })
}

/// Look up a string field in the given JSON payloads. The field may be a plain
/// string or an object with a `simpleText` member.
fn field<'a>(vd: Option<&'a Value>, mf: Option<&'a Value>, key: &str) -> Option<&'a str> {
    for source in [vd, mf] {
        if let Some(v) = source {
            if let Some(s) = v.get(key).and_then(|v| v.as_str()) {
                return Some(s);
            }
            if let Some(s) = v.get(key).and_then(|v| v.get("simpleText")).and_then(|v| v.as_str()) {
                return Some(s);
            }
        }
    }
    None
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

/// Parse a count field that may be a number or a string (e.g. `"1,842,208,369"`).
fn parse_count(v: &Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    if let Some(s) = v.as_str() {
        return parse_count_str(s);
    }
    None
}

/// Parse a count expressed as a string (e.g. `"1,842,208,369"`).
fn parse_count_str(s: &str) -> Option<u64> {
    s.replace(',', "").parse::<u64>().ok()
}

/// Pick the largest progressive format (has video + audio) from the player response.
/// Newer pages keep the formats in `streamingData.formats`; older ones in `formats`.
fn extract_media_url(value: &Value) -> String {
    let formats = value
        .get("streamingData")
        .and_then(|s| s.get("formats"))
        .and_then(|f| f.as_array())
        .or_else(|| value.get("formats").and_then(|f| f.as_array()));
    let mut candidates: Vec<(u64, String)> = Vec::new();
    if let Some(formats) = formats {
        for entry in formats {
            let has_video = entry.get("width").is_some()
                || entry.get("height").is_some()
                || entry.get("videoCodec").is_some()
                || entry.get("videoBitrate").is_some();
            let has_audio = entry.get("audioSampleRate").is_some()
                || entry.get("audioChannels").is_some()
                || entry.get("audioCodec").is_some()
                || entry.get("audioBitrate").is_some();
            if !has_video || !has_audio {
                continue;
            }
            let url = entry.get("url").and_then(|u| u.as_str()).unwrap_or("");
            if url.is_empty() {
                continue;
            }
            // Prefer `size` (bytes); fall back to bitrate for ranking.
            let size = entry
                .get("size")
                .and_then(parse_count)
                .or_else(|| entry.get("bitrate").and_then(parse_count))
                .or_else(|| entry.get("videoBitrate").and_then(parse_count))
                .unwrap_or(0);
            candidates.push((size, url.to_string()));
        }
    }
    if candidates.is_empty() {
        return String::new();
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    candidates.first().map(|(_, u)| u.clone()).unwrap_or_default()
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
