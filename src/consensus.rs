//! Community consensus over comments (spec §"Consenso").
//!
//! Deliberately down to earth: no word matching, no sentiment. Stance
//! (agree/disagree) is left to whoever reads the comment — a human or an LLM,
//! which knows the difference between "no cap" and "no this video sucks".
//!
//! What we compute is the one thing a number can say: whether a comment gathered
//! a meaningful share of the video's likes. Readers who agree upvote, so
//! comment likes are the community's "yes" — that's all this module claims.
//!
//! Per-comment reliability (like-based):
//! - "high":   likes >= max(10, 5% of the video's likes); when the video's
//!   likes are unknown, the relative floor falls back to 50% of the top
//!   comment's likes.
//! - "medium": likes >= 10, below the "high" bar.
//! - "low":    likes < 10.
//!
//! Note: the like-count criterion only. A `(replies >= 20)` sub-criterion
//! exists in the reference implementation but is not applied here because the
//! per-comment reply count is not extracted by the platform scrapers.

use serde::Serialize;

use crate::comment::Comment;

/// A single comment with its computed reliability.
#[derive(Debug, Clone, Serialize)]
pub struct ConsensusComment {
    pub rank: usize,
    pub username: String,
    pub text: String,
    pub likes: f64,
    pub reliability: String,
}

/// The full consensus result.
#[derive(Debug, Clone, Serialize)]
pub struct Consensus {
    pub total_analyzed: usize,
    pub high: usize,
    pub medium: usize,
    pub low: usize,
    pub video_likes: Option<f64>,
    pub comments: Vec<ConsensusComment>,
}

/// Analyze comments (already sorted by likes, descending) into a consensus.
///
/// Returns `None` when there are no comments to analyze.
pub fn analyze_comments(comments: &[Comment], video_likes: Option<f64>) -> Option<Consensus> {
    if comments.is_empty() {
        return None;
    }

    let max_likes = comments
        .iter()
        .map(|c| c.likes.unwrap_or(0.0))
        .fold(0.0, f64::max);

    let abs_floor = 10.0;
    let rel_floor = match video_likes {
        Some(vl) => f64::max(abs_floor, vl * 0.05),
        None => f64::max(abs_floor, max_likes * 0.5),
    };

    let mut analyzed = Vec::with_capacity(comments.len());
    let mut high = 0usize;
    let mut medium = 0usize;
    let mut low = 0usize;

    for (i, c) in comments.iter().enumerate() {
        let likes = c.likes.unwrap_or(0.0);
        let reliability = if likes >= rel_floor {
            high += 1;
            "high"
        } else if likes >= abs_floor {
            medium += 1;
            "medium"
        } else {
            low += 1;
            "low"
        };
        analyzed.push(ConsensusComment {
            rank: i + 1,
            username: c.username.clone(),
            text: c.text.clone(),
            likes,
            reliability: reliability.to_string(),
        });
    }

    Some(Consensus {
        total_analyzed: analyzed.len(),
        high,
        medium,
        low,
        video_likes,
        comments: analyzed,
    })
}
