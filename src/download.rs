//! Media download through the browser's request context.
//!
//! Spec: downloads go through the browser request context (same cookies/TLS as
//! the session), with 2 retries (exponential backoff + jitter) and a size
//! sanity check.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use playwright_rs::protocol::APIRequestContext;
use playwright_rs::protocol::FetchOptions;

/// Download `url` via the browser request context to `out_path`.
///
/// - `referer` is set on the request.
/// - `retries` = number of retries after the first attempt (spec: 2).
/// - `min_bytes` = minimum acceptable size; smaller responses are treated as failures.
///
/// Returns the downloaded size in bytes.
pub async fn download_media(
    request_ctx: &APIRequestContext,
    url: &str,
    referer: &str,
    out_path: &Path,
    min_bytes: usize,
    retries: u32,
) -> Result<usize> {
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        match attempt_media(request_ctx, url, referer, min_bytes).await {
            Ok(bytes) => {
                std::fs::write(out_path, &bytes)
                    .with_context(|| format!("failed to write {out_path:?}"))?;
                tracing::info!("[download] {out_path:?} = {} bytes (attempt {attempt})", bytes.len());
                return Ok(bytes.len());
            }
            Err(e) => {
                if attempt > retries {
                    return Err(anyhow::anyhow!(
                        "download failed after {attempt} attempt(s): {url}: {e}"
                    ));
                }
                // Exponential backoff + jitter.
                let base = 1000u64 * (1u64 << attempt); // 2s, 4s, ...
                let jitter = (base / 2) * (rand_f64_0_1() as u64);
                let delay_ms = base + jitter;
                tracing::warn!("[download] attempt {attempt} failed: {e}; retrying in {delay_ms}ms");
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
        }
    }
}

async fn attempt_media(
    request_ctx: &APIRequestContext,
    url: &str,
    referer: &str,
    min_bytes: usize,
) -> Result<Vec<u8>> {
    let headers = std::collections::HashMap::from([("Referer".to_string(), referer.to_string())]);
    let resp = request_ctx
        .get(url, FetchOptions::builder().headers(headers).build())
        .await
        .with_context(|| format!("GET {url} failed"))?;
    let status = resp.status();
    if status >= 400 {
        return Err(anyhow::anyhow!("GET {url} returned HTTP {status}"));
    }
    let body = resp.body().await.with_context(|| "failed to read response body")?;
    if body.len() < min_bytes {
        return Err(anyhow::anyhow!(
            "downloaded body too small: {} bytes < {min_bytes} (URL: {url})",
            body.len()
        ));
    }
    Ok(body)
}

/// Deterministic-enough pseudo-random in [0,1) for backoff jitter.
fn rand_f64_0_1() -> f64 {
    // Use a simple time-based source to avoid adding a dependency.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let x = (now ^ (now >> 13)) & 0x7fffffff;
    (x as f64) / (0x7fffffff as f64)
}
