//! TikTok pipeline (Phase 2).
//!
//! Spec:
//! - URL: always full share URL `/@user/video/<id>`; short link `vm.tiktok.com/...`
//!   is followed via redirect.
//! - Warmup: `https://www.tiktok.com/` (wait 6s), then the video page (wait 8s).
//! - Metadata: JSON in `<script id="__UNIVERSAL_DATA_FOR_REHYDRATION__">`
//!   -> `__DEFAULT_SCOPE__` -> `webapp.video-detail` -> `itemInfo.itemStruct`
//!   (older: `itemInfo.item`).
//! - Media: `item.video.bitrateInfo[].PlayAddr.UrlList[0]` (fallback
//!   `item.video.playAddr`); pick largest by size.
//! - Download: browser request context, referer tiktok.com, 2 retries, >100KB.

use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::browser::BrowserSession;
use crate::comment::Comment;
use crate::download::download_media;

/// Parsed TikTok video metadata.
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
    pub media_url: String,
}

/// Options for the TikTok run.
#[derive(Debug, Clone)]
pub struct TikTokOpts {
    pub max_comments: usize,
    pub no_comments: bool,
    pub no_download: bool,
    /// Fetch comments (requires headful mode + a human solving the captcha).
    /// Skipped by default so the pipeline stays fully automatic.
    pub tiktok_comments: bool,
}

/// Run the full TikTok pipeline. Returns the video + downloaded media + comments.
pub async fn run(
    session: &BrowserSession,
    url: &str,
    video_id: &str,
    opts: &TikTokOpts,
    downloads_dir: &Path,
) -> Result<(TikTokVideo, Vec<String>, Vec<Comment>)> {
    // 1. Warmup: root page, then the video page.
    session.warmup("https://www.tiktok.com/", 6).await?;
    session.goto(url, 8).await?;

    // 2. Metadata.
    let value = extract_rehydration_json(session).await?;
    let video = parse_metadata(&value, video_id, url)
        .with_context(|| "failed to extract TikTok metadata (format change or not loaded?)")?;
    tracing::info!("[tiktok] metadata: author={} likes={:?}", video.author, video.digg_count);

    // 3. Media download.
    let downloaded = if opts.no_download || video.media_url.is_empty() {
        Vec::new()
    } else {
        let mut downloaded = Vec::new();
        let out = downloads_dir.join(format!("{}.mp4", video_id));
        if let Ok(size) = download_media(
            session.request_ctx(),
            &video.media_url,
            "https://www.tiktok.com/",
            &out,
            100 * 1024, // sanity check >100KB
            2,
        )
        .await
        {
            downloaded.push(format!("{out:?} ({} bytes)", size));
        } else {
            tracing::warn!("[tiktok] failed to download video: {}", video.media_url);
        }
        downloaded
    };

    // 4. Comments.
    // TikTok gates comment data behind an interactive captcha, so comments are
    // only fetched with an explicit user request (`--tiktok-comments`); by
    // default the pipeline stays fully automatic and the report shows no
    // comments.
    let comments = if opts.no_comments || !opts.tiktok_comments {
        Vec::new()
    } else {
        scrape_comments(session, opts.max_comments).await
            .with_context(|| "failed to scrape TikTok comments")?
    };

    Ok((video, downloaded, comments))
}

/// Extract and parse the `__UNIVERSAL_DATA_FOR_REHYDRATION__` JSON from the page.
pub async fn extract_rehydration_json(session: &BrowserSession) -> Result<Option<Value>> {
    let js = r#"
        (() => {
            const s = document.querySelector('script[id="__UNIVERSAL_DATA_FOR_REHYDRATION__"]');
            if (!s) return null;
            try {
                return JSON.parse(s.textContent);
            } catch (e) {
                return null;
            }
        })()
    "#;
    session.evaluate::<serde_json::Value, Option<Value>>(js, None).await
        .with_context(|| "failed to extract rehydration JSON")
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

    // Media URL: pick largest from bitrateInfo, fallback to playAddr.
    let media_url = extract_media_url(item);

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

/// Scrape TikTok comments by scrolling the comment section and extracting from the DOM.
///
/// The comment section is behind the "Comments" tab and its items are
/// `DivCommentItemWrapper`. Comment content is lazy-loaded; items that have not
/// loaded yet (skeleton placeholders) are skipped so the report never contains
/// garbage.
///
/// TikTok gates comment data behind an interactive captcha ("Drag the slider to
/// fit the puzzle"). This function is only called in headful mode with an
/// explicit user request (`--tiktok-comments`): if the captcha shows up, the run
/// pauses and the user solves it by hand before scraping continues.
pub async fn scrape_comments(session: &BrowserSession, max_comments: usize) -> Result<Vec<Comment>> {
    // Click the "Comments" tab so the comment section is shown.
    let click = r#"(() => {
        const btns = Array.from(document.querySelectorAll('button'));
        const target = btns.find(b => (b.textContent||'').trim() === 'Comments' && (b.className||'').includes('tux-button__element'));
        if (target) target.click();
        return true;
    })"#;
    session.evaluate_value(click).await.ok();

    // The captcha appears with some probability when the comment section loads;
    // poll for up to 15s (clicking the tab a second time mid-way, since some
    // sessions only show it on the second click).
    let mut captcha = false;
    for i in 0..30 {
        if i == 15 {
            session.evaluate_value(click).await.ok();
        }
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
        if captcha_visible(session).await {
            captcha = true;
            break;
        }
    }

    if captcha {
        eprintln!("[tiktok] captcha detected: solve the puzzle in the browser, then press Enter to continue");
        session.pause_interactive().await;
        // Wait for the puzzle to disappear (the user solved it).
        let mut solved = false;
        for _ in 0..120 {
            if !captcha_visible(session).await {
                solved = true;
                break;
            }
            tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
        }
        if !solved {
            eprintln!("[tiktok] captcha not solved; skipping comments");
            return Ok(Vec::new());
        }
        // Give the comment list a few seconds to reload after verification.
        tokio::time::sleep(tokio::time::Duration::from_millis(5000)).await;
    }

    // Scroll the page to load comments.
    for _ in 0..6 {
        let js = r#"window.scrollBy(0, 1200);"#;
        session.evaluate_value(js).await.ok();
        tokio::time::sleep(tokio::time::Duration::from_millis(1500)).await;
    }

    let js = r#"
        (() => {
            const out = [];
            const items = document.querySelectorAll('[class*="DivCommentItemWrapper"]');
            for (const item of items) {
                const content = item.querySelector('[class*="DivCommentContentWrapper"]');
                if (!content) continue;
                const split = content.querySelector('[class*="DivCommentSubContentSplitWrapper"]');
                // username + text are the direct children of content other than the split wrapper
                const kids = Array.from(content.children)
                    .filter(k => !/[Cc]ommentSubContentSplitWrapper/.test(k.className || ''));
                const username = (kids[0] && kids[0].textContent || '').trim();
                const text = (kids[1] && kids[1].textContent || '').trim();
                if (!text) continue; // skip skeleton / unloaded comments
                // like count from the first element of the sub-content split
                let likes = null;
                if (split && split.children[0]) {
                    const t = (split.children[0].textContent || '').trim();
                    const m = /^([\d,]+)\s*([kKmM]?)\b/.exec(t);
                    if (m) {
                        let n = parseInt(m[1].replace(/,/g, ''), 10);
                        if (m[2] === 'k' || m[2] === 'K') n *= 1000;
                        else if (m[2] === 'm' || m[2] === 'M') n *= 1000000;
                        likes = n;
                    }
                }
                out.push({ permalink: '', username, text, likes, is_reply: false, images: [], time: null });
            }
            return out;
        })()
    "#;
    let mut comments = session
        .evaluate::<serde_json::Value, Vec<Comment>>(js, None)
        .await
        .with_context(|| "failed to evaluate TikTok comment extraction JS")?;
    if comments.len() > max_comments {
        comments.truncate(max_comments);
    }
    Ok(comments)
}

/// Returns true if the interactive captcha ("Drag the slider to fit the puzzle")
/// is visible on the page.
async fn captcha_visible(session: &BrowserSession) -> bool {
    let js = r#"(() => Array.from(document.querySelectorAll('div, span, p, button')).some(el => (el.textContent || '').includes('Drag the slider to fit the puzzle')))"#;
    session
        .evaluate_value(js)
        .await
        .map(|s| s == "true")
        .unwrap_or(false)
}
