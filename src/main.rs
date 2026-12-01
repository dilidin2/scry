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
mod download;
mod error;
mod paths;
mod platform;
mod platforms;
mod report;

use crate::browser::BrowserSession;
use crate::comment::Comment;
use crate::error::ExitCode;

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
    /// Enable local VLM vision analysis (Phase 3).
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
    /// One-time setup: browser (Chromium) and/or VLM model.
    Setup {
        /// Install the VLM model (~1GB).
        #[arg(long)]
        vision: bool,
        /// Browser + VLM.
        #[arg(long)]
        all: bool,
    },
}

#[derive(Parser, Debug)]
#[command(
    name = "scry",
    version = env!("CARGO_PKG_VERSION"),
    about = "Trasforma link TikTok/Instagram/YouTube in un report leggibile da un LLM",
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
        Command::Setup { vision, all } => handle_setup(*vision, *all).await,
    };

    std::process::exit(exit_code.as_code());
}

/// Dispatch a pipeline command. Returns the exit code.
async fn handle_pipeline(platform: &str, url: &str, common: &CommonOpts) -> ExitCode {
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
        transcript: None,
        visual: None,
        media_files,
        comments,
        consensus: None,
        failed_steps: Vec::new(),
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
        Ok((post, downloaded, comments)) => save_report(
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
            common.json,
        ),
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
        Ok(Ok((video, downloaded, comments))) => save_report(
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
            common.json,
        ),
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
        Ok((video, downloaded, comments)) => save_report(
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
            common.json,
        ),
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

async fn handle_setup(vision: bool, all: bool) -> ExitCode {
    let want_browser = all || !vision;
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

    if want_vision {
        eprintln!("error: VLM model install not implemented yet (Phase 3)");
        return ExitCode::PipelineError;
    }

    ExitCode::Ok
}
