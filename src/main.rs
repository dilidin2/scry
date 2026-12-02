//! scry — trasforma link TikTok/Instagram/YouTube in un report leggibile da un LLM.
//!
//! Exit codes (spec §7): 0 ok, 1 pipeline error, 2 usage/URL error, 3 missing dependency.
//! Logs go to stderr; stdout stays clean for `--json`.

use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;
use std::str::FromStr;

mod browser;
mod comment;
mod config;
mod consensus;
mod download;
mod error;
mod paths;
mod platform;
mod platforms;
mod report;
mod stt;
mod vision;

use crate::browser::BrowserSession;
use crate::comment::Comment;
use crate::consensus::Consensus;
use crate::error::ExitCode;
use std::path::Path;

/// Global CLI options shared by the pipeline subcommands.
#[derive(Debug, Clone, Args)]
struct CommonOpts {
    /// Max comments to scrape (default 30).
    #[arg(long, default_value_t = 30)]
    max_comments: usize,
    /// Skip comment scraping.
    #[arg(long)]
    no_comments: bool,
    /// Skip media download.
    #[arg(long)]
    no_download: bool,
    /// Skip STT (Phase 3).
    #[arg(long)]
    no_stt: bool,
    /// STT model (Phase 3, default small).
    #[arg(long, default_value = "small")]
    stt_model: String,
    /// Language code for STT (default auto-detect, Phase 3).
    #[arg(long)]
    language: Option<String>,
    /// Enable the local VLM (off by default; master switch). Required for
    /// `--frames`, `--scenes` and `--gpu`.
    #[arg(short = 'v', long = "vision")]
    vision: bool,
    /// Run VLM on GPU (optional, Phase 3).
    #[arg(long)]
    gpu: bool,
    /// Cookies file (Netscape format).
    #[arg(long)]
    cookies: Option<String>,
    /// Launch the browser in a visible (non-headless) window.
    #[arg(long)]
    headful: bool,
    /// Fetch TikTok comments via the internal API (headless, no captcha).
    /// Skipped by default so the pipeline stays fully automatic.
    #[arg(long)]
    tiktok_comments: bool,
    /// Allow full STT transcription of long videos (>10 min). Without this
    /// flag, STT is skipped on long videos (the report says so).
    #[arg(long)]
    long_form: bool,
    /// VLM: analyze the video at these timestamps instead of the default
    /// 3-frame sampling. Comma-separated `HH:MM:SS`, `MM:SS` or seconds
    /// (e.g. `--frames 00:01:30,90,5:00`). Requires `-v/--vision` and skips
    /// STT — the intended workflow is: transcribe once, read the transcript,
    /// then inspect the moments that matter.
    #[arg(long)]
    frames: Option<String>,
    /// VLM: analyze the video at scene changes (ffmpeg `scdet`) instead of
    /// the default 3-frame sampling. Cuts closer than 1s are deduplicated,
    /// and when there are more than `--max-scenes` the highest-scoring cut
    /// of each equal time bucket is kept (spread across the timeline).
    /// Requires `-v/--vision` and skips STT.
    #[arg(long)]
    scenes: bool,
    /// `scdet` scene-change threshold for `--scenes` (default 10; higher =
    /// fewer, stronger cuts).
    #[arg(long, default_value_t = 10.0)]
    scene_threshold: f64,
    /// Max scenes to analyze with `--scenes` (default 10).
    #[arg(long, default_value_t = 10)]
    max_scenes: usize,
    /// Export the session cookies to a Netscape file after the run.
    #[arg(long)]
    export_cookies: Option<String>,
    /// Print only JSON to stdout; logs to stderr.
    #[arg(long)]
    json: bool,
}

/// YouTube arguments: `scry youtube <url>` (video) or `scry youtube search <query>`.
#[derive(Debug, Clone, Args)]
struct YoutubeArgs {
    #[command(flatten)]
    common: CommonOpts,
    /// Video URL, or the keyword `search`.
    target: String,
    /// Query (required when `target` is `search`).
    query: Option<String>,
}

#[derive(Debug, Clone, Subcommand)]
enum Command {
    /// TikTok pipeline.
    Tiktok {
        url: String,
        #[command(flatten)]
        common: CommonOpts,
    },
    /// Instagram pipeline (Phase 1).
    Instagram {
        url: String,
        #[command(flatten)]
        common: CommonOpts,
    },
    /// YouTube pipeline / search.
    Youtube(YoutubeArgs),
    /// Detect the platform from the URL and run the matching pipeline.
    Auto {
        url: String,
        #[command(flatten)]
        common: CommonOpts,
    },
    /// Install the scry skill (SKILL.md) into the standard personal skill
    /// directory that AI agents load from.
    Skill,
    /// One-time setup: browser (Chromium) + curl-impersonate, and/or the
    /// STT (whisper.cpp) and VLM (Qwen3.5) models.
    Setup {
        /// Install the STT binary (whisper.cpp) + model.
        #[arg(long)]
        stt: bool,
        /// Install the VLM model (~1GB) + binary (llama.cpp).
        #[arg(long)]
        vision: bool,
        /// Browser + curl-impersonate + STT + VLM.
        #[arg(long)]
        all: bool,
    },
}

#[derive(Parser, Debug)]
#[command(
    name = "scry",
    version = env!("CARGO_PKG_VERSION"),
    about = "Turn TikTok/Instagram/YouTube links into an LLM-readable report",
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    // Initialize logging to stderr (stdout stays clean for --json).
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(std::io::stderr)
        .init();

    // Point the Playwright driver at our browser dir (affects setup + launch).
    paths::setup_browsers_path();

    // SCRY_CLEAN=1: wipe old per-run data at startup.
    if std::env::var("SCRY_CLEAN").as_deref() == Ok("1") {
        if let Err(e) = paths::clean_data_dir() {
            eprintln!("warning: SCRY_CLEAN failed: {e}");
        }
    }

    let exit_code = match &cli.command {
        Command::Tiktok { url, common } => handle_pipeline("tiktok", url, common).await,
        Command::Instagram { url, common } => handle_pipeline("instagram", url, common).await,
        Command::Youtube(args) => {
            if args.target == "search" {
                match &args.query {
                    Some(q) => handle_youtube_search(q, &args.common).await,
                    None => {
                        eprintln!("error: youtube search requires a query");
                        ExitCode::UsageError
                    }
                }
            } else {
                handle_pipeline("youtube", &args.target, &args.common).await
            }
        }
        Command::Auto { url, common } => handle_auto(url, common).await,
        Command::Skill => handle_skill(),
        Command::Setup { stt, vision, all } => handle_setup(*stt, *vision, *all).await,
    };

    std::process::exit(exit_code.as_code());
}

/// Dispatch a pipeline command. Returns the exit code.
async fn handle_pipeline(platform: &str, url: &str, common: &CommonOpts) -> ExitCode {
    // The VLM is off by default; `--vision` is the master switch. The
    // VLM-only flags select *which* frames to analyze — they do not turn
    // the VLM on, so they require it.
    if (common.frames.is_some() || common.scenes || common.gpu) && !common.vision {
        eprintln!("error: --frames/--scenes/--gpu require --vision (the VLM is off by default)");
        return ExitCode::UsageError;
    }

    let platform = match platform::Platform::from_str(platform) {
        Ok(p) => p,
        Err(_) => return ExitCode::UsageError,
    };

    // Validate URL + extract content id.
    let id = match platform::extract_id(platform, url) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::UsageError;
        }
    };

    match platform {
        platform::Platform::Instagram => run_instagram(url, &id, common).await,
        platform::Platform::TikTok => run_tiktok(url, &id, common).await,
        platform::Platform::YouTube => run_youtube(url, &id, common).await,
    }
}

/// Set up the download dir and browser session for a platform run.
/// Returns the session, or an exit code on failure (message already printed).
async fn new_session(
    platform: &str,
    id: &str,
    headful: bool,
    common: &CommonOpts,
) -> Result<BrowserSession, ExitCode> {
    let cookie_file = config::resolve_cookie_file(platform, common.cookies.as_deref());

    let downloads_dir = paths::downloads_dir(platform, id);
    if let Err(e) = paths::ensure_dir(&downloads_dir) {
        eprintln!("error: cannot create download dir {downloads_dir:?}: {e}");
        return Err(ExitCode::PipelineError);
    }

    if !paths::chromium_installed() {
        eprintln!("error: Chromium is not installed; run `scry setup` first");
        return Err(ExitCode::MissingDependency);
    }

    browser::BrowserSession::new(
        platform,
        cookie_file.as_ref(),
        headful,
        common.export_cookies.clone().map(PathBuf::from),
    )
    .await
    .map_err(|e| {
        eprintln!("error: failed to launch browser: {e}");
        ExitCode::PipelineError
    })
}

/// Build and save the report (`.md` + `.json`), then print output.
fn save_report(
    platform: &str,
    id: &str,
    url: &str,
    author: &str,
    caption: &str,
    description: Option<String>,
    stats: serde_json::Value,
    media_files: Vec<String>,
    comments: Vec<Comment>,
    transcript: Option<String>,
    stt_info: Option<stt::SttInfo>,
    visual: Option<String>,
    consensus: Option<Consensus>,
    failed_steps: Vec<String>,
    json: bool,
) -> ExitCode {
    let report = report::Report {
        platform: platform.to_string(),
        id: id.to_string(),
        url: url.to_string(),
        author: author.to_string(),
        caption: caption.to_string(),
        description,
        stats,
        transcript,
        stt: stt_info,
        visual,
        media_files,
        comments,
        consensus,
        failed_steps,
        generated_at: report::now_ts(),
    };

    let out_dir = paths::output_dir();
    let md_path = match report.save(&out_dir) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: failed to save report: {e}");
            return ExitCode::PipelineError;
        }
    };

    // Output: JSON only if --json, else a short summary + path.
    if json {
        println!("{}", report.to_json());
    } else {
        println!("Report saved to: {md_path}");
    }
    ExitCode::Ok
}

/// Find the video and image files in a downloads dir.
///
/// Returns `(Option<video path>, Vec<image paths>)`. Only the first video is
/// returned (STT transcribes the first video; VLM samples its frames).
fn find_media(downloads_dir: &Path) -> (Option<PathBuf>, Vec<PathBuf>) {
    let mut video = None;
    let mut images = Vec::new();
    if let Ok(entries) = std::fs::read_dir(downloads_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            // yt-dlp may produce webm/mkv (e.g. YouTube 4K); accept the common
            // video containers, not just mp4.
            if matches!(ext, "mp4" | "webm" | "mkv" | "mov") {
                video = Some(path);
            } else if matches!(ext, "jpg" | "jpeg" | "png" | "webp") {
                images.push(path);
            }
        }
    }
    (video, images)
}

/// Videos longer than this (seconds) are "long-form": STT is skipped unless
/// `--long-form` is given (transcribing a 44-min video takes ~15 min of CPU).
const LONG_FORM_THRESHOLD_SECS: f64 = 600.0;

/// Parse the `--frames` spec; `None` passes through, a malformed spec is a
/// usage error (exit 2).
fn parse_frames_arg(spec: &Option<String>) -> Result<Option<Vec<f64>>, String> {
    match spec {
        None => Ok(None),
        Some(s) => vision::parse_timestamps(s).map(Some).map_err(|e| e.to_string()),
    }
}

/// Options for `--scenes` mode (ffmpeg `scdet` scene detection).
struct SceneOpts {
    threshold: f64,
    max_scenes: usize,
}

/// Run the post-processing steps (STT, VLM, consensus) on the downloaded media.
///
/// Returns `(transcript, visual, consensus, failed_steps)`. Each failed step is
/// recorded in `failed_steps` so the report can note what didn't work.
fn run_post_processing(
    downloads_dir: &Path,
    no_stt: bool,
    stt_model: &str,
    language: Option<&str>,
    vision: bool,
    gpu: bool,
    comments: &[Comment],
    video_likes: Option<f64>,
    long_form: bool,
    frames_ts: Option<&[f64]>,
    scenes: Option<&SceneOpts>,
) -> (Option<stt::Transcript>, Option<String>, Option<Consensus>, Vec<String>) {
    // SCRY_VLM_GPU=1 enables the GPU like --gpu (spec §"Env vars").
    let gpu = gpu || std::env::var("SCRY_VLM_GPU").as_deref() == Ok("1");

    let (video, images) = find_media(downloads_dir);
    let mut failed_steps = Vec::new();
    let mut transcript = None;
    let mut visual = None;
    let mut visual_parts: Vec<String> = Vec::new();

    // STT: transcribe the video (if present and not skipped).
    // `--frames`/`--scenes` modes skip STT entirely: the caller already has
    // the transcript, and re-running it on a long video would waste the very
    // time these modes exist to save.
    if !no_stt && frames_ts.is_none() && scenes.is_none() {
        match &video {
            Some(v) => {
                // Long-form gate: videos over the threshold are only
                // transcribed when --long-form is given.
                let dur = vision::probe_duration(v).ok();
                if dur
                    .map(|d| d > LONG_FORM_THRESHOLD_SECS && !long_form)
                    .unwrap_or(false)
                {
                    failed_steps.push(format!(
                        "STT: video is {}s long (>{}s); re-run with --long-form to transcribe",
                        dur.unwrap_or(0.0) as i64,
                        LONG_FORM_THRESHOLD_SECS as i64
                    ));
                } else if !stt::whisper_cli_installed() {
                    failed_steps.push("STT: whisper-cli not installed; run `scry setup --stt`".to_string());
                } else {
                    match stt::transcribe_video(v, stt_model, language) {
                        Ok(t) => transcript = Some(t),
                        Err(e) => {
                            tracing::warn!("[stt] failed: {e}");
                            failed_steps.push(format!("STT: {e}"));
                        }
                    }
                }
            }
            None => tracing::info!("[stt] skipped: no video downloaded"),
        }
    }

    // VLM (only when --vision): describe the images and (if a video) its
    // sampled frames — or the exact `--frames` timestamps / `--scenes`
    // scene-change frames when given.
    if vision {
        if !vision::vlm_cli_installed() {
            failed_steps.push("VLM: llama-mtmd-cli not installed; run `scry setup --vision`".to_string());
        } else {
            for img in &images {
                match vision::describe_image(img, gpu) {
                    Ok(text) if !text.is_empty() => visual_parts.push(text),
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!("[vision] image failed: {e}");
                        failed_steps.push(format!("VLM image {}: {e}", img.display()));
                    }
                }
            }
            if let Some(v) = &video {
                // Priority: explicit --frames > --scenes > default sampling.
                let described = if let Some(ts) = frames_ts {
                    vision::describe_video_at(v, ts, gpu)
                } else if let Some(sopts) = scenes {
                    match vision::detect_scenes(v, sopts.threshold) {
                        Ok(detected) => {
                            let dur = vision::probe_duration(v).unwrap_or(0.0);
                            let ts = vision::select_scenes(&detected, dur, sopts.max_scenes, 1.0);
                            if ts.is_empty() {
                                tracing::info!("[vision] no scene changes detected");
                                Ok(String::new())
                            } else {
                                vision::describe_video_at(v, &ts, gpu)
                            }
                        }
                        Err(e) => {
                            tracing::warn!("[vision] scene detection failed: {e}");
                            failed_steps.push(format!("Scenes: {e}"));
                            Ok(String::new())
                        }
                    }
                } else {
                    vision::describe_video(v, gpu)
                };
                match described {
                    Ok(text) if !text.is_empty() => visual_parts.push(text),
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!("[vision] video failed: {e}");
                        failed_steps.push(format!("VLM video: {e}"));
                    }
                }
            }
            if !visual_parts.is_empty() {
                visual_parts.dedup();
                visual = Some(visual_parts.join("\n\n"));
                tracing::info!("[vision] produced visual analysis");
            }
        }
    }

    // Consensus: like-based heuristic over the comments.
    let consensus = consensus::analyze_comments(comments, video_likes);

    (transcript, visual, consensus, failed_steps)
}

async fn run_instagram(url: &str, id: &str, common: &CommonOpts) -> ExitCode {
    let platform = platform::Platform::Instagram;
    let mut session = match new_session(platform.as_str(), id, common.headful, common).await {
        Ok(s) => s,
        Err(e) => return e,
    };

    let opts = platforms::instagram::InstagramOpts {
        max_comments: common.max_comments,
        no_comments: common.no_comments,
        no_download: common.no_download,
    };

    let result = platforms::instagram::run(
        &session,
        url,
        id,
        &opts,
        &paths::downloads_dir(platform.as_str(), id),
    )
    .await;
    let _ = session.close().await;

    match result {
        Ok((post, downloaded, comments)) => {
            let video_likes = post.like_count.map(|l| l as f64);
            let downloads_dir = paths::downloads_dir(platform.as_str(), id);
            let frames_ts = match parse_frames_arg(&common.frames) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("error: {e}");
                    return ExitCode::UsageError;
                }
            };
            let scenes_opts = common.scenes.then(|| SceneOpts {
                threshold: common.scene_threshold,
                max_scenes: common.max_scenes,
            });
            let (transcript, visual, consensus, failed_steps) = run_post_processing(
                &downloads_dir,
                common.no_stt,
                &common.stt_model,
                common.language.as_deref(),
                common.vision,
                common.gpu,
                &comments,
                video_likes,
                common.long_form,
                frames_ts.as_deref(),
                scenes_opts.as_ref(),
            );
            save_report(
                platform.as_str(),
                &post.shortcode,
                &post.url,
                &post.user,
                &post.caption,
                None,
                serde_json::json!({
                    "likes": post.like_count,
                    "comments": post.comment_count,
                    "views": post.view_count,
                    "taken_at": post.taken_at,
                    "location": post.location,
                    "link": post.link,
                }),
                downloaded,
                comments,
                transcript.as_ref().map(|t| t.text.clone()),
                transcript.as_ref().map(|t| t.info.clone()),
                visual,
                consensus,
                failed_steps,
                common.json,
            )
        }
        Err(e) => {
            eprintln!("error: pipeline failed: {e}");
            ExitCode::PipelineError
        }
    }
}

async fn run_tiktok(url: &str, id: &str, common: &CommonOpts) -> ExitCode {
    let platform = platform::Platform::TikTok;

    // The TikTok pipeline is browser-free: it uses the curl-impersonate binary
    // (TLS impersonation + cookies). Missing dependency -> exit 3.
    if !paths::curl_impersonate_installed() {
        eprintln!("error: curl-impersonate is not installed; run `scry setup` first");
        return ExitCode::MissingDependency;
    }

    let cookie_file = config::resolve_cookie_file(platform.as_str(), common.cookies.as_deref());

    let downloads_dir = paths::downloads_dir(platform.as_str(), id);
    if let Err(e) = paths::ensure_dir(&downloads_dir) {
        eprintln!("error: cannot create download dir {downloads_dir:?}: {e}");
        return ExitCode::PipelineError;
    }

    let opts = platforms::tiktok::TikTokOpts {
        max_comments: common.max_comments,
        no_comments: common.no_comments,
        no_download: common.no_download,
        tiktok_comments: common.tiktok_comments,
    };

    // Normalize the URL so photo posts (/photo/<id>) are fetched as the
    // server-rendered /video/<id> page.
    let canonical_url = platform::canonical_tiktok_url(url);
    let id_owned = id.to_string();
    let cookie_file_owned = cookie_file.clone();

    // The pipeline is synchronous (subprocesses); run it on a blocking thread.
    let result = tokio::task::spawn_blocking(move || {
        platforms::tiktok::run(
            &canonical_url,
            &id_owned,
            &opts,
            &downloads_dir,
            cookie_file_owned.as_deref(),
        )
    })
    .await;

    match result {
        Ok(Ok((video, downloaded, comments))) => {
            let video_likes = video.digg_count.map(|l| l as f64);
            let downloads_dir = paths::downloads_dir(platform.as_str(), id);
            let frames_ts = match parse_frames_arg(&common.frames) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("error: {e}");
                    return ExitCode::UsageError;
                }
            };
            let scenes_opts = common.scenes.then(|| SceneOpts {
                threshold: common.scene_threshold,
                max_scenes: common.max_scenes,
            });
            let (transcript, visual, consensus, failed_steps) = run_post_processing(
                &downloads_dir,
                common.no_stt,
                &common.stt_model,
                common.language.as_deref(),
                common.vision,
                common.gpu,
                &comments,
                video_likes,
                common.long_form,
                frames_ts.as_deref(),
                scenes_opts.as_ref(),
            );
            save_report(
                platform.as_str(),
                &video.video_id,
                &video.url,
                &video.author,
                &video.desc,
                None,
                serde_json::json!({
                    "plays": video.play_count,
                    "likes": video.digg_count,
                    "comments": video.comment_count,
                    "shares": video.share_count,
                    "collects": video.collect_count,
                    "verified": video.verified,
                    "hashtags": video.hashtags,
                    "music": video.music,
                    "created_at": video.create_time,
                    "is_photo": video.is_photo,
                }),
                downloaded,
                comments,
                transcript.as_ref().map(|t| t.text.clone()),
                transcript.as_ref().map(|t| t.info.clone()),
                visual,
                consensus,
                failed_steps,
                common.json,
            )
        }
        Ok(Err(e)) => {
            eprintln!("error: pipeline failed: {e}");
            ExitCode::PipelineError
        }
        Err(e) => {
            eprintln!("error: pipeline failed: {e}");
            ExitCode::PipelineError
        }
    }
}

async fn run_youtube(url: &str, id: &str, common: &CommonOpts) -> ExitCode {
    let platform = platform::Platform::YouTube;

    // The download step uses yt-dlp (an external dependency).
    if !common.no_download && !paths::yt_dlp_installed() {
        eprintln!("error: yt-dlp is not installed; required for YouTube video downloads");
        return ExitCode::MissingDependency;
    }

    let mut session = match new_session(platform.as_str(), id, common.headful, common).await {
        Ok(s) => s,
        Err(e) => return e,
    };

    let opts = platforms::youtube::YoutubeOpts {
        max_comments: common.max_comments,
        no_comments: common.no_comments,
        no_download: common.no_download,
        // `--frames`/`--scenes` re-run the pipeline on the same video: reuse
        // the download instead of re-fetching (a long video can be huge).
        reuse_download: common.frames.is_some() || common.scenes,
    };

    let cookie_file = config::resolve_cookie_file(platform.as_str(), common.cookies.as_deref());
    let result = platforms::youtube::run(
        &session,
        url,
        id,
        &opts,
        &paths::downloads_dir(platform.as_str(), id),
        cookie_file.as_deref(),
    )
    .await;
    let _ = session.close().await;

    match result {
        Ok((video, downloaded, comments)) => {
            let video_likes = video.like_count.map(|l| l as f64);
            let downloads_dir = paths::downloads_dir(platform.as_str(), id);
            let frames_ts = match parse_frames_arg(&common.frames) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("error: {e}");
                    return ExitCode::UsageError;
                }
            };
            let scenes_opts = common.scenes.then(|| SceneOpts {
                threshold: common.scene_threshold,
                max_scenes: common.max_scenes,
            });
            let (transcript, visual, consensus, failed_steps) = run_post_processing(
                &downloads_dir,
                common.no_stt,
                &common.stt_model,
                common.language.as_deref(),
                common.vision,
                common.gpu,
                &comments,
                video_likes,
                common.long_form,
                frames_ts.as_deref(),
                scenes_opts.as_ref(),
            );
            save_report(
                platform.as_str(),
                &video.video_id,
                &video.url,
                &video.channel,
                &video.title,
                Some(video.description),
                serde_json::json!({
                    "views": video.view_count,
                    "likes": video.like_count,
                    "comments": video.comment_count,
                    "duration": video.duration,
                    "published_at": video.published_at,
                }),
                downloaded,
                comments,
                transcript.as_ref().map(|t| t.text.clone()),
                transcript.as_ref().map(|t| t.info.clone()),
                visual,
                consensus,
                failed_steps,
                common.json,
            )
        }
        Err(e) => {
            eprintln!("error: pipeline failed: {e}");
            ExitCode::PipelineError
        }
    }
}

async fn handle_youtube_search(query: &str, common: &CommonOpts) -> ExitCode {
    let platform = platform::Platform::YouTube;
    let mut session = match new_session(platform.as_str(), "search", common.headful, common).await {
        Ok(s) => s,
        Err(e) => return e,
    };

    let result = platforms::youtube::search(&session, query, 10).await;
    let _ = session.close().await;

    match result {
        Ok(results) => {
            for (i, r) in results.iter().enumerate() {
                println!("{i}. {} — {}", r.title, r.channel);
                println!("   views: {} | duration: {} | published: {}", r.view_count, r.duration, r.published);
                println!("   url: {}", r.url);
            }
            ExitCode::Ok
        }
        Err(e) => {
            eprintln!("error: youtube search failed: {e}");
            ExitCode::PipelineError
        }
    }
}

async fn handle_auto(url: &str, common: &CommonOpts) -> ExitCode {
    let platform = match platform::detect(url) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::UsageError;
        }
    };
    handle_pipeline(platform.as_str(), url, common).await
}

/// Install the scry skill into `~/.agents/skills/scry/SKILL.md` — the
/// harness-neutral personal skill directory (Agent Skills standard) that AI
/// agents load skills from. The SKILL.md is embedded at compile time so the
/// command works from any CWD.
fn handle_skill() -> ExitCode {
    let skill_md = include_str!("../skill/SKILL.md");
    let home = match std::env::var("HOME") {
        Ok(h) => PathBuf::from(h),
        Err(e) => {
            eprintln!("error: cannot resolve $HOME: {e}");
            return ExitCode::PipelineError;
        }
    };
    let dest = home.join(".agents/skills/scry/SKILL.md");
    if let Some(parent) = dest.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            eprintln!("error: cannot create {}: {e}", parent.display());
            return ExitCode::PipelineError;
        }
    }
    if let Err(e) = std::fs::write(&dest, skill_md) {
        eprintln!("error: cannot write {}: {e}", dest.display());
        return ExitCode::PipelineError;
    }
    println!("skill installed: {}", dest.display());
    ExitCode::Ok
}

async fn handle_setup(stt: bool, vision: bool, all: bool) -> ExitCode {
    // No flags at all => install the browser (the common case). A specific flag
    // targets only that component. `--all` installs everything.
    let want_browser = all || (!stt && !vision);
    let want_stt = all || stt;
    let want_vision = all || vision;

    // curl-impersonate is a core dependency (the browser-free TikTok pipeline).
    // Install it on every setup so TikTok works out of the box.
    eprintln!("Installing curl-impersonate...");
    if let Err(e) = paths::install_curl_impersonate() {
        eprintln!("error: curl-impersonate install failed: {e}");
        return ExitCode::PipelineError;
    }
    eprintln!("curl-impersonate installed to {}.", paths::curl_impersonate_path().display());

    if want_browser {
        eprintln!("Installing Chromium browser...");
        if let Err(e) = playwright_rs::install_browsers(Some(&["chromium"])).await {
            eprintln!("error: browser install failed: {e}");
            return ExitCode::PipelineError;
        }
        eprintln!("Browser installed to {}.", paths::browsers_dir().display());
    }

    if want_stt {
        eprintln!("Installing STT (whisper.cpp) — builds the binary, then downloads the model...");
        if let Err(e) = stt::install_whisper_cli() {
            eprintln!("error: whisper.cpp install failed: {e}");
            return ExitCode::PipelineError;
        }
        eprintln!("whisper-cli installed to {}.", stt::whisper_cli_path().display());
        if let Err(e) = stt::install_whisper_model("small") {
            eprintln!("error: whisper model download failed: {e}");
            return ExitCode::PipelineError;
        }
        eprintln!("whisper model installed to {}.", stt::whisper_model_path("small").display());
        if let Err(e) = stt::install_vad_model() {
            eprintln!("error: VAD model download failed: {e}");
            return ExitCode::PipelineError;
        }
        eprintln!("VAD model installed to {}.", stt::vad_model_path().display());
    }

    if want_vision {
        eprintln!("Installing VLM (llama.cpp) — builds the binary, then downloads the model (~1GB)...");
        if let Err(e) = vision::install_vlm_cli() {
            eprintln!("error: llama.cpp install failed: {e}");
            return ExitCode::PipelineError;
        }
        eprintln!("llama-mtmd-cli installed to {}.", vision::vlm_cli_path().display());
        if let Err(e) = vision::install_vlm_model() {
            eprintln!("error: VLM model download failed: {e}");
            return ExitCode::PipelineError;
        }
        eprintln!("VLM model installed to {}.", vision::vlm_model_dir().display());
    }

    ExitCode::Ok
}
