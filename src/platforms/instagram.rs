//! Instagram pipeline (Phase 1).
//!
//! Spec:
//! - Warmup: `https://www.instagram.com/` (wait 6s)
//! - Goto: post URL (wait 8s)
//! - Metadata: XDT JSON in `<script data-content-len="N">` (N >= 5000), recursively
//!   find object with `code == <shortcode>` + media marker, pick most keys.
//! - Media download: browser request context (referer instagram.com), 2 retries, >10KB.
//! - Comments: popup, click candidates, poll, JS scroll, structural extraction.

use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::browser::BrowserSession;
use crate::comment::Comment;
use crate::download::download_media;

/// A single media item (video or image) within a post (carousel = multiple).
#[derive(Debug, Clone)]
pub struct MediaItem {
    pub is_video: bool,
    pub url: String,
}

/// Parsed Instagram post metadata.
#[derive(Debug, Clone)]
pub struct InstagramPost {
    pub shortcode: String,
    pub url: String,
    pub caption: String,
    pub like_count: Option<u64>,
    pub comment_count: Option<u64>,
    pub view_count: Option<u64>,
    pub user: String,
    pub taken_at: String,
    pub location: Option<String>,
    pub link: Option<String>,
    pub media: Vec<MediaItem>,
}

/// Options for the Instagram run.
#[derive(Debug, Clone)]
pub struct InstagramOpts {
    pub max_comments: usize,
    pub no_comments: bool,
    pub no_download: bool,
}

/// Run the full Instagram pipeline. Returns the post + downloaded media + comments.
pub async fn run(
    session: &BrowserSession,
    url: &str,
    shortcode: &str,
    opts: &InstagramOpts,
    downloads_dir: &Path,
) -> Result<(InstagramPost, Vec<String>, Vec<Comment>)> {
    // 1. Warmup: root page generates the session cookie (ig_shield).
    session.warmup("https://www.instagram.com/", 6).await?;

    // 2. Goto the post.
    session.goto(url, 8).await?;

    // 3. Metadata.
    let scripts = extract_scripts(session).await?;
    let post = parse_metadata(&scripts, shortcode, url)
        .with_context(|| "failed to extract Instagram metadata (challenge wall or format change?)")?;
    tracing::info!("[instagram] metadata: user={} likes={:?}", post.user, post.like_count);

    // 4. Media download.
    let downloaded = if opts.no_download {
        Vec::new()
    } else {
        let mut downloaded = Vec::new();
        for (i, m) in post.media.iter().enumerate() {
            let ext = if m.is_video { "mp4" } else { "jpg" };
            let out = downloads_dir.join(format!("media_{i}.{ext}"));
            if let Ok(size) = download_media(
                session.request_ctx(),
                &m.url,
                "https://www.instagram.com/",
                &out,
                10 * 1024, // sanity check >10KB
                2,
            )
            .await
            {
                downloaded.push(format!("{out:?} ({} bytes)", size));
            } else {
                tracing::warn!("[instagram] failed to download media index {i}: {}", m.url);
            }
        }
        downloaded
    };

    // 5. Comments.
    let comments = if opts.no_comments {
        Vec::new()
    } else {
        scrape_comments(session, opts.max_comments).await
            .with_context(|| "failed to scrape Instagram comments")?
    };

    Ok((post, downloaded, comments))
}

/// Extract all `<script data-content-len="N">` contents (N >= 5000) from the page.
pub async fn extract_scripts(session: &BrowserSession) -> Result<Vec<String>> {
    let js = r#"
        (() => {
            const out = [];
            for (const s of document.querySelectorAll('script')) {
                const len = s.getAttribute('data-content-len');
                if (len === null) continue;
                if (parseInt(len, 10) < 5000) continue;
                out.push(s.textContent || '');
            }
            return out;
        })()
    "#;
    session
        .evaluate::<serde_json::Value, Vec<String>>(js, None)
        .await
        .with_context(|| "failed to extract script blocks")
}

/// Parse metadata from the XDT script blocks (or `window.__additionalData` fallback).
pub fn parse_metadata(scripts: &[String], shortcode: &str, url: &str) -> Result<InstagramPost> {
    let mut best: Option<(usize, Value)> = None;

    for script in scripts {
        let value: Value = match serde_json::from_str(script) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if let Some(obj) = find_shortcode_obj(&value, shortcode) {
            let keys = obj.as_object().map(|m| m.len()).unwrap_or(0);
            if best.as_ref().map_or(true, |(k, _)| keys > *k) {
                best = Some((keys, obj.clone()));
            }
        }
    }

    let obj = match &best {
        Some((_, obj)) => obj,
        None => {
            // Fallback: window.__additionalData handled by caller via legacy path is not
            // available here (we only have scripts). Return a clear error.
            return Err(anyhow::anyhow!(
                "no XDT object with code={shortcode} and media markers found (challenge wall or format change?)"
            ));
        }
    };

    let obj = obj.as_object().ok_or_else(|| anyhow::anyhow!("shortcode object is not a JSON object"))?;

    let caption = obj
        .get("caption")
        .and_then(|c| c.get("text"))
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string();

    let like_count = obj.get("like_count").and_then(|v| v.as_u64());
    let comment_count = obj.get("comment_count").and_then(|v| v.as_u64());
    let view_count = obj.get("view_count").and_then(|v| v.as_u64());

    let user = obj
        .get("user")
        .and_then(|u| u.get("username"))
        .and_then(|u| u.as_str())
        .unwrap_or("")
        .to_string();

    let taken_at = obj
        .get("taken_at")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string();

    let location = obj
        .get("location")
        .and_then(|l| l.get("name"))
        .and_then(|n| n.as_str())
        .map(|s| s.to_string());

    let link = obj.get("link").and_then(|l| l.as_str()).map(|s| s.to_string());

    // Media items.
    let mut media = Vec::new();
    if let Some(v) = obj.get("video_versions").and_then(|v| v.as_array()) {
        if let Some(first) = v.first() {
            if let Some(u) = first.get("url").and_then(|u| u.as_str()) {
                media.push(MediaItem { is_video: true, url: u.to_string() });
            }
        }
    }
    if let Some(v) = obj.get("image_versions2").and_then(|v| v.as_object()) {
        if let Some(cands) = v.get("candidates").and_then(|c| c.as_array()) {
            if let Some(first) = cands.first() {
                if let Some(u) = first.get("url").and_then(|u| u.as_str()) {
                    media.push(MediaItem { is_video: false, url: u.to_string() });
                }
            }
        }
    }
    if let Some(carousel) = obj.get("carousel_media").and_then(|c| c.as_array()) {
        for item in carousel {
            let is_video = item
                .get("video_versions")
                .and_then(|v| v.as_array())
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            let url = item
                .get("video_versions")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|f| f.get("url").and_then(|u| u.as_str()))
                .or_else(|| item.get("image_versions2").and_then(|v| v.as_object())
                    .and_then(|o| o.get("candidates")).and_then(|c| c.as_array())
                    .and_then(|a| a.first())
                    .and_then(|f| f.get("url").and_then(|u| u.as_str())))
                .unwrap_or("");
            if !url.is_empty() {
                media.push(MediaItem { is_video, url: url.to_string() });
            }
        }
    }

    Ok(InstagramPost {
        shortcode: shortcode.to_string(),
        url: url.to_string(),
        caption,
        like_count,
        comment_count,
        view_count,
        user,
        taken_at,
        location,
        link,
        media,
    })
}

/// Recursively find an object with `code == shortcode` and a media marker.
/// Returns the object if found.
fn find_shortcode_obj<'a>(value: &'a Value, shortcode: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => {
            let is_match = map.get("code").and_then(|c| c.as_str()) == Some(shortcode)
                && has_media_marker(map);
            if is_match {
                return Some(value);
            }
            for v in map.values() {
                if let Some(found) = find_shortcode_obj(v, shortcode) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => {
            for v in arr {
                if let Some(found) = find_shortcode_obj(v, shortcode) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn has_media_marker(map: &serde_json::Map<String, Value>) -> bool {
    map.contains_key("video_versions")
        || map.contains_key("image_versions2")
        || map.contains_key("carousel_media")
}

/// Scrape Instagram comments via the popup.
pub async fn scrape_comments(session: &BrowserSession, max_comments: usize) -> Result<Vec<Comment>> {
    // Step 1: click the comment icon (try candidates in order).
    let candidates = [
        r#"div[data-test-id="comment-icon"]"#,
        r#"svg[data-test-id="comment-icon"]"#,
        r#"[aria-label*="ommenti"]"#,
        r#"[aria-label*="omment"]"#,
        r#"div[placeholder="Commenta"]"#,
        r#"input[placeholder*="omment"]"#,
    ];
    for sel in &candidates {
        let locator = session.locator(sel);
        // Try clicking with a short timeout; stop on first success.
        if locator.click(None).await.is_ok() {
            tracing::info!("[instagram] clicked comment icon via {sel}");
            break;
        }
    }

    // Step 2: poll for the comments to appear (max ~6 times, every 2s).
    let appeared = poll_for_comments(session, 6).await?;
    if !appeared {
        tracing::warn!("[instagram] comments did not appear (challenge wall? logged-out?)");
        return Ok(Vec::new());
    }

    // Step 3+4: scroll to load more until max reached or no new comments.
    let mut comments = extract_comments(session).await?;
    let mut prev_count = comments.len();
    let mut no_change = 0u32;

    loop {
        if comments.len() >= max_comments || no_change >= 2 {
            break;
        }
        // Scroll the popup container via JS.
        scroll_comments_popup(session).await;
        tokio::time::sleep(tokio::time::Duration::from_millis(2500)).await;
        let batch = extract_comments(session).await?;
        let new = batch.len() - prev_count;
        prev_count = batch.len();
        comments = batch;
        if new == 0 {
            no_change += 1;
        } else {
            no_change = 0;
        }
    }

    // Cap at max_comments.
    if comments.len() > max_comments {
        comments.truncate(max_comments);
    }
    Ok(comments)
}

/// Poll until the DOM contains comment permalinks (`a[href*="/c/"]`) or the
/// popup input matches /comment/i.
async fn poll_for_comments(session: &BrowserSession, attempts: u32) -> Result<bool> {
    let js = r#"
        (() => {
            const links = document.querySelectorAll('a[href*="/c/"]');
            if (links.length > 0) return true;
            const inputs = document.querySelectorAll('input');
            for (const i of inputs) {
                if (/comment/i.test(i.getAttribute('placeholder') || '')) return true;
            }
            return false;
        })()
    "#;
    for _ in 0..attempts {
        if session.evaluate_value(js).await.is_ok_and(|v| v == "true") {
            return Ok(true);
        }
        tokio::time::sleep(tokio::time::Duration::from_secs(2)).await;
    }
    Ok(false)
}

/// Scroll the comments popup container via JS (never with the mouse).
async fn scroll_comments_popup(session: &BrowserSession) {
    let js = r#"
        (() => {
            const permalink = document.querySelector('a[href*="/c/"]');
            if (!permalink) return;
            let el = permalink;
            let container = null;
            while (el) {
                if (el.scrollHeight > el.clientHeight + 100) {
                    container = el;
                    break;
                }
                el = el.parentElement;
            }
            if (container) container.scrollBy(0, 1200);
        })()
    "#;
    session.evaluate_value(js).await.ok();
}

/// Extract comments from the DOM using structural selectors.
pub async fn extract_comments(session: &BrowserSession) -> Result<Vec<Comment>> {
    let js = r#"
        (() => {
            const permalinkRe = /\/p\/[^/]+\/c\/[^/]+\/?/;
            const likesRe = /^(Mi piace|Liked|Likes?)\s*:\s*([\d.,]+[KM]?)\s*$/;
            const links = Array.from(document.querySelectorAll('a[href]'));
            const permalinks = links.filter(a => permalinkRe.test(a.getAttribute('href') || ''));
            const out = [];
            for (const a of permalinks) {
                const href = a.getAttribute('href') || '';
                const row = a.closest('div') || a.parentElement;
                // username
                let username = '';
                if (row) {
                    const userA = row.querySelector('a[href^="/"]');
                    if (userA && userA.getAttribute('href') !== href) {
                        username = (userA.getAttribute('href') || '').replace(/^\/|\/$/g, '');
                    }
                }
                // time
                let time = null;
                if (row) {
                    const t = row.querySelector('time[datetime]');
                    if (t) time = t.getAttribute('datetime');
                }
                // likes
                let likes = null;
                if (row) {
                    for (const span of row.querySelectorAll('span')) {
                        const txt = (span.textContent || '').trim();
                        const m = likesRe.exec(txt);
                        if (m) { likes = parseNum(m[2]); break; }
                    }
                }
                // images
                const images = [];
                if (row) {
                    for (const img of row.querySelectorAll('img[src*="cdninstagram"]')) {
                        const src = img.getAttribute('src') || '';
                        if (src.includes('s150x150') || src.includes('profile_pic')) continue;
                        images.push(src);
                        if (images.length >= 4) break;
                    }
                }
                // text: sibling element after the row (skip Reply/Rispondi/Commenta)
                let text = '';
                if (row) {
                    const textEl = findCommentText(row);
                    if (textEl) text = textEl.textContent || '';
                }
                out.push({ permalink: href, username, text, likes, is_reply: false, images, time });
            }
            return out;
            function parseNum(s) {
                if (s == null || s == '') return null;
                let suffix = '';
                if (/[km]/i.test(s.slice(-1))) { suffix = s.slice(-1).toLowerCase(); s = s.slice(0, -1); }
                let val;
                if (s.includes('.') && s.includes(',')) { val = parseFloat(s.replace(/,/g, '')); }
                else if (s.includes(',')) {
                    // could be thousands separator (1,234) or decimal (1,5)
                    val = s.replace(/,/g, '').replace(/\./g, '');
                    val = parseFloat(val);
                } else if (s.includes('.')) {
                    val = parseFloat(s.replace(/\./g, ''));
                } else {
                    val = parseFloat(s);
                }
                if (suffix === 'k') val = val * 1000;
                else if (suffix === 'm') val = val * 1000000;
                return val;
            }
            function findCommentText(row) {
                // Walk siblings after the permalink row looking for a text container.
                let el = row;
                let parent = row.parentElement;
                while (parent) {
                    // Look for a sibling after `el` that is a text container
                    const next = el.nextSibling;
                    if (next && next.nodeType === 1) {
                        const txt = (next.textContent || '').trim();
                        if (txt && !/^Rispondi$|^Reply$|^Commenta$/.test(txt)) {
                            return next;
                        }
                    }
                    if (!parent.parentElement) break;
                    el = parent;
                    parent = parent.parentElement;
                }
                // Fallback: the row's own text minus known fields
                const txt = (row.textContent || '').trim();
                if (txt) return row;
                return null;
            }
        })()
    "#;
    session
        .evaluate::<serde_json::Value, Vec<Comment>>(js, None)
        .await
        .with_context(|| "failed to evaluate comment extraction JS")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_metadata_video_post_nested() {
        // The post object is nested a few levels deep, as in real XDT payloads.
        let json = r#"{
            "data": {
                "id": "123",
                "media": {
                    "code": "ABC123",
                    "caption": {"text": "hello world"},
                    "like_count": 1234,
                    "comment_count": 56,
                    "view_count": 7890,
                    "user": {"username": "testuser"},
                    "taken_at": "2024-01-01T00:00:00Z",
                    "location": {"name": "Rome"},
                    "link": "https://example.com",
                    "video_versions": [{"url": "https://video.example.com/abc.mp4"}]
                }
            }
        }"#;
        let scripts = vec![json.to_string()];
        let post = parse_metadata(&scripts, "ABC123", "https://www.instagram.com/p/ABC123/")
            .unwrap();
        assert_eq!(post.user, "testuser");
        assert_eq!(post.caption, "hello world");
        assert_eq!(post.like_count, Some(1234));
        assert_eq!(post.comment_count, Some(56));
        assert_eq!(post.view_count, Some(7890));
        assert_eq!(post.location, Some("Rome".to_string()));
        assert_eq!(post.link, Some("https://example.com".to_string()));
        assert_eq!(post.media.len(), 1);
        assert!(post.media[0].is_video);
        assert_eq!(post.media[0].url, "https://video.example.com/abc.mp4");
    }

    #[test]
    fn parse_metadata_image_post_root() {
        let json = r#"{
            "code": "DEF456",
            "caption": {"text": "a photo"},
            "like_count": 100,
            "image_versions2": {"candidates": [{"url": "https://img.example.com/def.jpg"}]}
        }"#;
        let scripts = vec![json.to_string()];
        let post = parse_metadata(&scripts, "DEF456", "https://www.instagram.com/p/DEF456/")
            .unwrap();
        assert_eq!(post.caption, "a photo");
        assert_eq!(post.like_count, Some(100));
        assert_eq!(post.media.len(), 1);
        assert!(!post.media[0].is_video);
        assert_eq!(post.media[0].url, "https://img.example.com/def.jpg");
    }

    #[test]
    fn parse_metadata_carousel() {
        let json = r#"{
            "code": "CAR999",
            "caption": {"text": "carousel"},
            "carousel_media": [
                {"video_versions": [{"url": "https://v.example.com/a.mp4"}]},
                {"image_versions2": {"candidates": [{"url": "https://i.example.com/b.jpg"}]}}
            ]
        }"#;
        let scripts = vec![json.to_string()];
        let post = parse_metadata(&scripts, "CAR999", "https://www.instagram.com/p/CAR999/")
            .unwrap();
        assert_eq!(post.media.len(), 2);
        assert!(post.media[0].is_video);
        assert!(!post.media[1].is_video);
        assert_eq!(post.media[1].url, "https://i.example.com/b.jpg");
    }

    #[test]
    fn parse_metadata_no_match_errors() {
        let json = r#"{"code": "OTHER", "caption": {"text": "no media markers"}}"#;
        let scripts = vec![json.to_string()];
        assert!(parse_metadata(&scripts, "ABC123", "https://www.instagram.com/p/ABC123/").is_err());
    }

    #[test]
    fn parse_metadata_picks_most_keys() {
        // Two objects match the shortcode; the one with more keys wins.
        let json = r#"{
            "small": {"code": "DUP1", "video_versions": [{"url": "https://v.example.com/small.mp4"}]},
            "big": {
                "code": "DUP1",
                "video_versions": [{"url": "https://v.example.com/big.mp4"}],
                "caption": {"text": "big"},
                "like_count": 5,
                "user": {"username": "u"}
            }
        }"#;
        let scripts = vec![json.to_string()];
        let post = parse_metadata(&scripts, "DUP1", "https://www.instagram.com/p/DUP1/").unwrap();
        assert_eq!(post.media[0].url, "https://v.example.com/big.mp4");
        assert_eq!(post.user, "u");
    }
}
