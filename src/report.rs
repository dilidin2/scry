//! Report generation: `.md` + `.json` in the output dir.
//!
//! Spec layout: `/tmp/scry/output/<ts>-<platform>-<id>.md` / `.json`.
//! MD structure: header (autore, URL, data, stats) → caption → transcript →
//! visual (se `-v`) → media files → top commenti (max 15 nel MD) → consenso.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::comment::Comment;
use crate::consensus::Consensus;
use crate::stt::SttInfo;

/// The full report for one run.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub platform: String,
    pub id: String,
    pub url: String,
    pub author: String,
    pub caption: String,
    /// Description (e.g. YouTube description); None for platforms without one.
    pub description: Option<String>,
    /// Platform-specific stats (likes, comments, views, ...).
    pub stats: serde_json::Value,
    /// Transcript from STT (Phase 3).
    pub transcript: Option<String>,
    /// STT metadata: language, realtime factor, timestamped segments (Phase 3).
    pub stt: Option<SttInfo>,
    /// Visual analysis from VLM (Phase 3).
    pub visual: Option<String>,
    /// Downloaded media file paths.
    pub media_files: Vec<String>,
    pub comments: Vec<Comment>,
    /// Community consensus (Phase 3).
    pub consensus: Option<Consensus>,
    /// Steps that failed, with the reason (spec §5).
    pub failed_steps: Vec<String>,
    pub generated_at: String,
}

impl Report {
    /// Build the output filename stem: `<ts>-<platform>-<id>`.
    pub fn stem(&self) -> String {
        format!("{}-{}-{}", self.generated_at, self.platform, self.id)
    }

    /// Render the Markdown report.
    pub fn to_markdown(&self) -> String {
        let mut md = String::new();
        md.push_str("# ");
        md.push_str(&self.author);
        md.push_str(" — ");
        md.push_str(&self.id);
        md.push('\n');
        md.push_str(&format!("- URL: {}\n", self.url));
        md.push_str(&format!("- Piattaforma: {}\n", self.platform));
        md.push_str(&format!("- Generato: {}\n", self.generated_at));
        md.push_str(&format!("- Stats: {}\n\n", describe_stats(&self.stats)));

        md.push_str("## Caption\n\n");
        md.push_str(&self.caption);
        md.push_str("\n\n");

        if let Some(d) = &self.description {
            md.push_str("## Description\n\n");
            md.push_str(d);
            md.push_str("\n\n");
        }

        if let Some(t) = &self.transcript {
            md.push_str("## Transcript\n\n");
            if t.trim().is_empty() {
                // VAD found no speech (e.g. a music video): say so explicitly
                // instead of rendering an empty section with "n/d" metadata.
                md.push_str("Nessun speech rilevato nel video (VAD).\n\n");
            } else {
                let segments = self.stt.as_ref().map(|i| &i.segments);
                if let Some(info) = &self.stt {
                    let lang = info.language.as_deref().unwrap_or("n/d");
                    let rt = info
                        .realtime_factor
                        .map(|f| format!("{f:.2}x"))
                        .unwrap_or_else(|| "n/d".to_string());
                    md.push_str(&format!("Lingua: {lang} | Fattore realtime: {rt}\n\n"));
                }
                // Spec: "testo con timestamp per segmento" — render the
                // timestamped segments when available, else the plain text.
                match segments {
                    Some(segs) if !segs.is_empty() => {
                        for seg in segs {
                            md.push_str(&format!(
                                "[{} --> {}] {}\n",
                                fmt_ts(seg.start),
                                fmt_ts(seg.end),
                                seg.text
                            ));
                        }
                    }
                    _ => {
                        md.push_str(t);
                        md.push('\n');
                    }
                }
                md.push('\n');
            }
        }

        if let Some(v) = &self.visual {
            md.push_str("## Visual\n\n");
            md.push_str(v);
            md.push_str("\n\n");
        }

        md.push_str("## Media files\n\n");
        if self.media_files.is_empty() {
            md.push_str("(nessuna media scaricata)\n\n");
        } else {
            for f in &self.media_files {
                md.push_str(&format!("- {}\n", f));
            }
            md.push('\n');
        }

        md.push_str("## Top commenti\n\n");
        let top = self.comments.iter().take(15).enumerate();
        if self.comments.is_empty() {
            md.push_str("(nessun commento)\n\n");
        } else {
            for (i, c) in top {
                let likes = match &c.likes {
                    Some(l) => format!(" ({} like)", pretty_num(*l)),
                    None => String::new(),
                };
                let reply = if c.is_reply { " (risposta)" } else { "" };
                md.push_str(&format!(
                    "{}. @{}{} {}{}\n",
                    i + 1, c.username, reply, c.text, likes
                ));
            }
            md.push('\n');
        }

        if let Some(c) = &self.consensus {
            md.push_str(&consensus_to_markdown(c));
        }

        if !self.failed_steps.is_empty() {
            md.push_str("## Step falliti\n\n");
            for f in &self.failed_steps {
                md.push_str(&format!("- {}\n", f));
            }
            md.push('\n');
        }

        md
    }

    /// Render the JSON report (compact, for `--json`-compatible consumers).
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self)
            .unwrap_or_else(|e| format!("{{\"error\":\"serialize failed: {e}\"}}"))
    }

    /// Write the `.md` and `.json` reports to `out_dir`. Returns the md path.
    pub fn save(&self, out_dir: &Path) -> std::io::Result<String> {
        std::fs::create_dir_all(out_dir)?;
        let stem = self.stem();
        let md_path = out_dir.join(format!("{stem}.md"));
        let json_path = out_dir.join(format!("{stem}.json"));
        std::fs::write(&md_path, self.to_markdown())?;
        std::fs::write(&json_path, self.to_json())?;
        Ok(md_path.to_string_lossy().to_string())
    }
}

/// Format seconds as `MM:SS.mmm` (transcript segment timestamps).
fn fmt_ts(secs: f64) -> String {
    let m = (secs / 60.0).floor() as i64;
    let s = secs - m as f64 * 60.0;
    format!("{m:02}:{s:06.3}")
}

/// Timestamp `YYYYMMDD_HHMMSS`.
pub fn now_ts() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Convert seconds to a date using a fixed epoch. Simple civil-from-days algorithm.
    let days = secs / 86400;
    let secs_of_day = secs % 86400;
    let (year, month, day) = civil_from_days(days as i64);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    format!("{year:04}{month:02}{day:02}_{hour:02}{minute:02}{second:02}")
}

/// Convert a day count since 1970-01-01 to (year, month, day).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

/// Describe the stats as a short string.
fn describe_stats(stats: &serde_json::Value) -> String {
    if stats.is_null() || stats.is_object() {
        if let Some(obj) = stats.as_object() {
            let parts: Vec<String> = obj
                .iter()
                .map(|(k, v)| format!("{k}={}", v))
                .collect();
            return parts.join(", ");
        }
    }
    stats.to_string()
}

/// Pretty-print a number (for likes).
fn pretty_num(n: f64) -> String {
    if n.fract() == 0.0 && n < 1e6 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

/// Render the consensus section as markdown.
fn consensus_to_markdown(c: &Consensus) -> String {
    let mut md = String::new();
    md.push_str("## Consenso\n\n");

    let video_likes = match &c.video_likes {
        Some(v) => format!(" (like video: {})", pretty_num(*v)),
        None => String::new(),
    };
    md.push_str(&format!(
        "Analisi di {} commenti{}.\n\n",
        c.total_analyzed, video_likes
    ));

    for cc in &c.comments {
        md.push_str(&format!(
            "{}. @{} {} ({} like) — {}\n",
            cc.rank,
            cc.username,
            cc.text,
            pretty_num(cc.likes),
            cc.reliability
        ));
    }
    md.push('\n');
    md.push_str(&format!(
        "Distribuzione: {} high, {} medium, {} low\n\n",
        c.high, c.medium, c.low
    ));
    md.push_str(
        "Nota: l'affidabilità è un'euristica basata sui like — chi è d'accordo dà il like, quindi un \
         commento che raccoglie una quota significativa dei like del video è validato dalla community. \
         Lo stance (acordo/disaccordo) lo decide chi legge il commento stesso.\n\n",
    );
    md
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stt::Segment;

    fn sample_report() -> Report {
        Report {
            platform: "tiktok".to_string(),
            id: "123".to_string(),
            url: "https://example.com".to_string(),
            author: "Test".to_string(),
            caption: "caption".to_string(),
            description: None,
            stats: serde_json::json!({}),
            transcript: None,
            stt: None,
            visual: None,
            media_files: Vec::new(),
            comments: Vec::new(),
            consensus: None,
            failed_steps: Vec::new(),
            generated_at: "20260101_000000".to_string(),
        }
    }

    #[test]
    fn empty_transcript_renders_no_speech_note() {
        let mut r = sample_report();
        r.transcript = Some(String::new());
        r.stt = Some(SttInfo {
            language: None,
            realtime_factor: None,
            segments: Vec::new(),
        });
        let md = r.to_markdown();
        assert!(
            md.contains("Nessun speech rilevato nel video (VAD)."),
            "missing no-speech note: {md}"
        );
        assert!(
            !md.contains("Lingua: n/d"),
            "empty transcript must not render n/d metadata: {md}"
        );
    }

    #[test]
    fn transcript_renders_timestamped_segments() {
        let mut r = sample_report();
        r.transcript = Some("hello world".to_string());
        r.stt = Some(SttInfo {
            language: Some("en".to_string()),
            realtime_factor: Some(0.5),
            segments: vec![Segment {
                start: 0.13,
                end: 4.27,
                text: "hello world".into(),
            }],
        });
        let md = r.to_markdown();
        assert!(
            md.contains("[00:00.130 --> 00:04.270] hello world"),
            "missing timestamped segment: {md}"
        );
        assert!(md.contains("Lingua: en | Fattore realtime: 0.50x"), "{md}");
    }

    #[test]
    fn fmt_ts_formats_seconds() {
        assert_eq!(fmt_ts(0.0), "00:00.000");
        assert_eq!(fmt_ts(4.27), "00:04.270");
        assert_eq!(fmt_ts(65.5), "01:05.500");
    }
}
