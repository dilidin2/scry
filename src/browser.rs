//! Headless browser session.
//!
//! Per spec: Playwright (Rust) + Chromium headless, **one browser context per run**.
//! The Playwright driver is a child process that reads `PLAYWRIGHT_BROWSERS_PATH`
//! to locate the installed Chromium, so we point it at `<cache>/browsers`.

use std::path::PathBuf;

use anyhow::{Context, Result};
use playwright_rs::api::LaunchOptions;
use playwright_rs::protocol::{
    APIRequestContext, Browser, BrowserContext, BrowserContextOptions, Page, Playwright, Viewport,
};

/// Desktop Chrome user agent — used for stealth fingerprinting (spec §Risks).
pub const STEALTH_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/121.0.0.0 Safari/537.36";

/// Default viewport (desktop).
pub const DEFAULT_VIEWPORT: Viewport = Viewport {
    width: 1920,
    height: 1080,
};

/// One browser session: Playwright handle + browser + context + page + request context.
///
/// `playwright` is kept alive for the whole session so the driver process (and
/// therefore the browser) stays alive.
pub struct BrowserSession {
    playwright: Playwright,
    browser: Browser,
    context: BrowserContext,
    page: Page,
    request_ctx: APIRequestContext,
}

impl BrowserSession {
    /// Launch the browser and create the run's single context + page + request context.
    ///
    /// `cookie_file` (optional Netscape file) is injected into the context.
    pub async fn new(platform: &str, cookie_file: Option<&PathBuf>) -> Result<Self> {
        tracing::info!("[browser] launching headless Chromium (platform={platform})");
        let playwright = Playwright::launch().await?;
        let browser = playwright
            .chromium()
            .launch_with_options(LaunchOptions::new().headless(true).timeout(120_000.0))
            .await
            .with_context(|| "failed to launch Chromium (is it installed? run `scry setup`)")?;

        let context = browser
            .new_context_with_options(
                BrowserContextOptions::builder()
                    .user_agent(STEALTH_USER_AGENT.to_string())
                    .viewport(DEFAULT_VIEWPORT)
                    .build(),
            )
            .await?;

        // Inject cookies for logged-in content.
        if let Some(file) = cookie_file {
            let cookies = crate::config::parse_netscape_cookies(file)
                .with_context(|| format!("failed to parse cookie file {file:?}"))?;
            tracing::info!("[browser] injecting {} cookies from {file:?}", cookies.len());
            context.add_cookies(&cookies).await?;
        }

        let page = context.new_page().await?;
        let request_ctx = context.request().await?;

        Ok(Self {
            playwright,
            browser,
            context,
            page,
            request_ctx,
        })
    }

    /// Navigate to `url` and wait the given seconds for the page to settle.
    pub async fn goto(&self, url: &str, settle_secs: u64) -> Result<()> {
        tracing::info!("[browser] goto {url}");
        self.page.goto(url, None).await?;
        if settle_secs > 0 {
            tokio::time::sleep(tokio::time::Duration::from_secs(settle_secs)).await;
        }
        Ok(())
    }

    /// Warm up: visit the platform root first (generates session cookies), then wait.
    pub async fn warmup(&self, url: &str, settle_secs: u64) -> Result<()> {
        tracing::info!("[browser] warmup {url}");
        self.page.goto(url, None).await?;
        if settle_secs > 0 {
            tokio::time::sleep(tokio::time::Duration::from_secs(settle_secs)).await;
        }
        Ok(())
    }

    /// Evaluate a JS expression, deserializing the result into `U`.
    pub async fn evaluate<T: serde::Serialize, U: serde::de::DeserializeOwned>(
        &self,
        expression: &str,
        arg: Option<&T>,
    ) -> Result<U> {
        self.page
            .evaluate::<T, U>(expression, arg)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))
    }

    /// Evaluate a JS expression, returning it as a String.
    pub async fn evaluate_value(&self, expression: &str) -> Result<String> {
        self.page
            .evaluate_value(expression)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))
    }

    /// A locator for a CSS selector (auto-waiting).
    pub fn locator(&self, selector: &str) -> playwright_rs::protocol::Locator {
        self.page.locator(selector)
    }

    /// Wait until a CSS selector is present in the DOM.
    pub async fn wait_for_selector(&self, selector: &str) -> Result<()> {
        self.page.locator(selector).wait_for(None).await
            .map_err(|e| anyhow::anyhow!("timeout waiting for selector {selector}: {e}"))
    }

    /// Wait until at least one element matching a CSS selector is in the DOM
    /// (selectors matching many elements are fine).
    pub async fn wait_for_any(&self, selector: &str) -> Result<()> {
        self.page
            .locator(selector)
            .first()
            .wait_for(None)
            .await
            .map_err(|e| anyhow::anyhow!("timeout waiting for selector {selector}: {e}"))
    }

    /// The API request context (shares the session's cookies/TLS) for media downloads.
    pub fn request_ctx(&self) -> &APIRequestContext {
        &self.request_ctx
    }

    /// Close the context, browser and shut down the driver.
    pub async fn close(&mut self) -> Result<()> {
        self.context.close().await.ok();
        self.browser.close().await.ok();
        self.playwright.shutdown().await.ok();
        Ok(())
    }
}
