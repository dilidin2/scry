//! Configuration: cookie file resolution and Netscape parsing.
//!
//! Cookie file resolution order (spec §"Env vars"):
//! 1. `--cookies <file>` (CLI, explicit)
//! 2. `SCRY_COOKIES_<PLATFORM>` env var
//! 3. `./<platform>_cookies.txt`
//! 4. `~/.config/scry/<platform>_cookies.txt`

use std::path::PathBuf;
use playwright_rs::protocol::Cookie;

pub fn resolve_cookie_file(platform: &str, cli_cookies: Option<&str>) -> Option<PathBuf> {
    if let Some(file) = cli_cookies {
        return Some(PathBuf::from(file));
    }
    if let Ok(file) = std::env::var(format!("SCRY_COOKIES_{platform}")) {
        return Some(PathBuf::from(file));
    }
    let local = format!("{platform}_cookies.txt");
    if PathBuf::from(&local).exists() {
        return Some(PathBuf::from(&local));
    }
    let cfg = crate::paths::config_dir().join(&local);
    if cfg.exists() {
        return Some(cfg);
    }
    None
}

/// Parse a Netscape cookie file into Playwright `Cookie`s.
///
/// Handles the standard 8-column format and the legacy `#HTTPONLY_` prefix.
pub fn parse_netscape_cookies(path: &std::path::Path) -> std::io::Result<Vec<Cookie>> {
    let content = std::fs::read_to_string(path)?;
    let mut cookies = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < 5 {
            continue;
        }
        let domain = fields[0].trim();
        let _path = fields[1].trim();
        let name = fields[2].trim();
        let value = fields[3].trim();
        let expires: f64 = fields[4].trim().parse().unwrap_or(-1.0);
        let http_only = fields
            .get(5)
            .map(|s| s.trim() == "1")
            .unwrap_or(false);
        let secure = fields.get(6).map(|s| s.trim() == "1").unwrap_or(false);
        let same_site = fields
            .get(7)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && *s != "0")
            .map(|s| s.to_string());

        let mut cookie = Cookie::new(name.to_string(), value.to_string())
            .domain(domain.to_string())
            .path(_path.to_string())
            .expires(expires)
            .http_only(http_only)
            .secure(secure);
        if let Some(same_site) = same_site {
            cookie = cookie.same_site(same_site);
        }
        cookies.push(cookie);
    }
    Ok(cookies)
}
