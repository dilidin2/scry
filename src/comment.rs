//! Shared comment model (used by all platforms).
//!
//! Extraction selectors are structural (per-platform) but need phase-1 validation
//! against live DOMs.

use serde::{Deserialize, Serialize};

/// A single comment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Comment {
    /// permalink (e.g. `https://.../p/<code>/c/<id>/`)
    pub permalink: String,
    /// username of the author
    pub username: String,
    /// comment text
    pub text: String,
    /// like count (absent if 0 or unknown)
    pub likes: Option<f64>,
    /// whether it's a reply (heuristic on DOM depth)
    pub is_reply: bool,
    /// attached image URLs (max 4)
    pub images: Vec<String>,
    /// posting time (ISO datetime, if present)
    pub time: Option<String>,
}
