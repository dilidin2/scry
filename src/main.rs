//! scry — trasforma link TikTok/Instagram/YouTube in un report leggibile da un LLM.
//!
//! Exit codes (spec §7): 0 ok, 1 pipeline error, 2 usage/URL error, 3 missing dependency.
//! Logs go to stderr; stdout stays clean for `--json`.

use clap::{Args, Parser, Subcommand};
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

    // Platforms not implemented yet.
    match platform {
        platform::Platform::Instagram => run_instagram(url, &id, common).await,
        _ => {
            eprintln!("error: {} pipeline not implemented yet (Phase 2)", platform.as_str());
            ExitCode::PipelineError
        }
    }
}

async fn run_instagram(url: &str, id: &str, common: &CommonOpts) -> ExitCode {
    let platform = platform::Platform::Instagram;

    // Resolve cookie file.
    let cookie_file = config::resolve_cookie_file(platform.as_str(), common.cookies.as_deref());

    // Ensure download dir.
    let downloads_dir = paths::downloads_dir(platform.as_str(), id);
    if let Err(e) = paths::ensure_dir(&downloads_dir) {
        eprintln!("error: cannot create download dir {downloads_dir:?}: {e}");
        return ExitCode::PipelineError;
    }

    // Check the browser dependency is present (exit 3 if missing).
    if !paths::chromium_installed() {
        eprintln!("error: Chromium is not installed; run `scry setup` first");
        return ExitCode::MissingDependency;
    }

    // Create browser session.
    let mut session = match browser::BrowserSession::new(platform.as_str(), cookie_file.as_ref()).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: failed to launch browser: {e}");
            return ExitCode::PipelineError;
        }
    };

    let opts = platforms::instagram::InstagramOpts {
        max_comments: common.max_comments,
        no_comments: common.no_comments,
        no_download: common.no_download,
    };

    let result = platforms::instagram::run(&session, url, id, &opts, &downloads_dir).await;

    // Close the session regardless of outcome.
    let _ = session.close().await;

    match result {
        Ok((post, downloaded, comments)) => {
            let report = report::Report {
                platform: platform.as_str().to_string(),
                id: post.shortcode.clone(),
                url: post.url.clone(),
                author: post.user.clone(),
                caption: post.caption.clone(),
                stats: serde_json::json!({
                    "likes": post.like_count,
                    "comments": post.comment_count,
                    "views": post.view_count,
                    "taken_at": post.taken_at,
                    "location": post.location,
                    "link": post.link,
                }),
                transcript: None,
                visual: None,
                media_files: downloaded,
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
            if common.json {
                println!("{}", report.to_json());
            } else {
                println!("Report saved to: {md_path}");
            }
            ExitCode::Ok
        }
        Err(e) => {
            eprintln!("error: pipeline failed: {e}");
            ExitCode::PipelineError
        }
    }
}

async fn handle_youtube_search(_query: &str, _common: &CommonOpts) -> ExitCode {
    eprintln!("error: youtube search not implemented yet (Phase 2)");
    ExitCode::PipelineError
}

async fn handle_auto(_url: &str, _common: &CommonOpts) -> ExitCode {
    eprintln!("error: auto pipeline not implemented yet (Phase 2)");
    ExitCode::PipelineError
}

async fn handle_setup(vision: bool, all: bool) -> ExitCode {
    let want_browser = all || !vision;
    let want_vision = all || vision;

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
