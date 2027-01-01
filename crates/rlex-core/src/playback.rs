//! Playback quality preferences: minimum resolution, picture quality
//! (bitrate for its resolution, adjusted for codec), and automatic stream
//! and local-copy selection.

use std::cmp::Reverse;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::addons::Stream;
use crate::library::{Codec, LocalFile};
use crate::p2p::is_hash_rejected;
use crate::services::{FoundStream, StreamResults};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MinResolution {
    #[default]
    Any,
    #[serde(rename = "720p")]
    P720,
    #[serde(rename = "1080p")]
    P1080,
    #[serde(rename = "4k")]
    Uhd4k,
}

impl MinResolution {
    pub const ALL: [Self; 4] = [Self::Any, Self::P720, Self::P1080, Self::Uhd4k];

    pub fn label(self) -> &'static str {
        match self {
            Self::Any => "Any",
            Self::P720 => "720p",
            Self::P1080 => "1080p",
            Self::Uhd4k => "4K",
        }
    }

    pub fn pixels(self) -> u16 {
        match self {
            Self::Any => 0,
            Self::P720 => 720,
            Self::P1080 => 1080,
            Self::Uhd4k => 2160,
        }
    }
}

/// Minimum picture quality for a video's resolution, expressed as plain levels
/// rather than raw Mbps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PictureQuality {
    #[default]
    Any,
    Standard,
    High,
    Best,
}

impl PictureQuality {
    pub const ALL: [Self; 4] = [Self::Any, Self::Standard, Self::High, Self::Best];

    pub fn label(self) -> &'static str {
        match self {
            Self::Any => "Any",
            Self::Standard => "Standard",
            Self::High => "High",
            Self::Best => "Best",
        }
    }

    /// Minimum H.264-equivalent bitrate in Mbps for a video of `resolution`
    /// vertical pixels.
    pub fn min_h264_mbps(self, resolution: u16) -> f64 {
        let base_1080p = match self {
            Self::Any => return 0.0,
            Self::Standard => 4.0,
            Self::High => 8.0,
            Self::Best => 16.0,
        };
        base_1080p * resolution_scale(resolution)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlaybackQuality {
    pub min_resolution: MinResolution,
    pub picture_quality: PictureQuality,
}

impl PlaybackQuality {
    pub fn is_default(self) -> bool {
        self.min_resolution == MinResolution::Any && self.picture_quality == PictureQuality::Any
    }
}

fn resolution_scale(resolution: u16) -> f64 {
    match resolution {
        0..=576 => 0.30,
        577..=900 => 0.50,
        901..=1200 => 1.0,
        1201..=1600 => 1.75,
        _ => 3.0,
    }
}

fn codec_factor(codec: Option<Codec>) -> f64 {
    match codec {
        Some(Codec::Av1) => 0.55,
        Some(Codec::Hevc) => 0.65,
        Some(Codec::H264) | None => 1.0,
        Some(Codec::Xvid) => 1.35,
    }
}

/// Approximate H.264-equivalent bitrate in Mbps from file size, running time
/// in seconds, and video codec.
pub fn effective_mbps(size_bytes: u64, runtime_secs: u32, codec: Option<Codec>) -> Option<f64> {
    if size_bytes == 0 || runtime_secs == 0 {
        return None;
    }
    let raw_mbps = (size_bytes as f64 * 8.0) / (f64::from(runtime_secs) * 1_000_000.0);
    Some(raw_mbps / codec_factor(codec))
}

static SIZE_IN_TEXT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(\d+(?:[.,]\d+)?)\s*(tb|tib|gb|gib|mb|mib)\b").unwrap());
static SIZE_PAIR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b\d+(?:[.,]\d+)?\s*(?:tb|tib|gb|gib|mb|mib)\s*/\s*\d+(?:[.,]\d+)?\s*(?:tb|tib|gb|gib|mb|mib)\b",
    )
    .unwrap()
});
static SEASON_RANGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\bs\d{1,2}\s*[-–~+&]\s*s?\d{1,2}\b|\bseasons?\s*\d{1,2}\s*(?:[-–~+&]|to)\s*\d{1,2}\b",
    )
    .unwrap()
});
static EPISODE_RANGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:s\d{1,2}[ ._-]?)?e\d{1,4}\s*[-–~]\s*e?\d{1,4}\b|\b(?:ep|episodes?)\s*\d{1,4}\s*[-–~]\s*\d{1,4}\b",
    )
    .unwrap()
});
static PACK_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\b(?:complete\s+(?:series|season|collection)|season\s+pack|full\s+season|all\s+seasons|batch|pack)\b|",
        r"\b(?:s\d{1,2}|season\s*\d{1,2})\b.*\bcomplete\b|",
        r"\bcomplete\b.*\b(?:s\d{1,2}|season\s*\d{1,2})\b"
    ))
    .unwrap()
});
static HAS_SEASON: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:s\d{1,2}|season\s*\d{1,2}|series\s*\d{1,2})\b").unwrap()
});
static HAS_EPISODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:s\d{1,2}[ ._-]?e\d{1,5}|\d{1,2}x\d{2,3}|e\d{2,5}|ep\.?\s*\d{1,4}|episode\s*\d{1,4})\b",
    )
    .unwrap()
});

/// Parses a human-readable file size such as `💾 2.1 GB` or `850 MiB`.
/// Returns `None` when a `pack / episode` size pair makes the text ambiguous.
pub fn parse_size_bytes(text: &str) -> Option<u64> {
    if SIZE_PAIR.is_match(text) {
        return None;
    }
    let caps = SIZE_IN_TEXT.captures(text)?;
    let raw = &caps[1];
    let normalized = match raw.split_once(',') {
        Some((head, tail)) if tail.len() == 3 && !head.contains('.') => format!("{head}{tail}"),
        Some((head, tail)) if !head.contains('.') => format!("{head}.{tail}"),
        _ => raw.to_string(),
    };
    let amount: f64 = normalized.parse().ok()?;
    if !amount.is_finite() || amount <= 0.0 {
        return None;
    }
    let unit: f64 = match caps[2].to_ascii_lowercase().as_str() {
        "mb" => 1_000_000.0,
        "mib" => 1_048_576.0,
        "gb" => 1_000_000_000.0,
        "gib" => 1_073_741_824.0,
        "tb" => 1_000_000_000_000.0,
        "tib" => 1_099_511_627_776.0,
        _ => return None,
    };
    let bytes = (amount * unit).round();
    (bytes.is_finite() && bytes > 0.0 && bytes <= u64::MAX as f64).then_some(bytes as u64)
}

fn clean_line(line: &str) -> String {
    line.chars()
        .map(|c| {
            if matches!(c, '.' | '_' | '[' | ']' | '(' | ')') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn line_looks_like_pack(line: &str) -> bool {
    let cleaned = clean_line(line);
    SEASON_RANGE.is_match(&cleaned)
        || EPISODE_RANGE.is_match(&cleaned)
        || PACK_WORD.is_match(&cleaned)
        || (HAS_SEASON.is_match(&cleaned) && !HAS_EPISODE.is_match(&cleaned))
}

fn names_single_episode(name: &str) -> bool {
    let cleaned = clean_line(name);
    HAS_EPISODE.is_match(&cleaned)
        && !SEASON_RANGE.is_match(&cleaned)
        && !EPISODE_RANGE.is_match(&cleaned)
        && !PACK_WORD.is_match(&cleaned)
}

/// Whether `stream` appears to come from a season or multi-episode pack.
pub fn is_season_pack(stream: &Stream, is_series: bool) -> bool {
    if !is_series {
        return false;
    }
    let text = stream.text();
    text.lines().any(line_looks_like_pack)
        || stream
            .behavior_hints
            .filename
            .as_deref()
            .is_some_and(line_looks_like_pack)
}

/// The single video file's size in bytes, never a season pack's total size.
pub fn stream_size_bytes(stream: &Stream, is_series: bool) -> Option<u64> {
    let hinted = stream.behavior_hints.video_size.filter(|&b| b > 0);
    if is_season_pack(stream, is_series) {
        let single_file = stream
            .behavior_hints
            .filename
            .as_deref()
            .is_some_and(names_single_episode);
        return single_file.then_some(hinted).flatten();
    }
    hinted.or_else(|| parse_size_bytes(&stream.text()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ResolutionRank {
    Unknown,
    Below(u16),
    Meets,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum QualityRank {
    Below(u32),
    Unknown,
    Meets,
}

fn rank_quality(
    resolution: u16,
    codec: Option<Codec>,
    size_bytes: Option<u64>,
    runtime_secs: Option<u32>,
    prefs: PlaybackQuality,
) -> (ResolutionRank, QualityRank) {
    let res_rank = if prefs.min_resolution == MinResolution::Any {
        ResolutionRank::Meets
    } else if resolution == 0 {
        ResolutionRank::Unknown
    } else if resolution >= prefs.min_resolution.pixels() {
        ResolutionRank::Meets
    } else {
        ResolutionRank::Below(resolution)
    };

    let qual_rank = if prefs.picture_quality == PictureQuality::Any {
        QualityRank::Meets
    } else if resolution == 0 {
        QualityRank::Unknown
    } else {
        match (size_bytes, runtime_secs)
            .0
            .zip(runtime_secs)
            .and_then(|(bytes, secs)| effective_mbps(bytes, secs, codec))
        {
            Some(mbps) => {
                let threshold = prefs.picture_quality.min_h264_mbps(resolution);
                if mbps >= threshold {
                    QualityRank::Meets
                } else {
                    let ratio = ((mbps / threshold).clamp(0.0, 1.0) * 10_000.0).round() as u32;
                    QualityRank::Below(ratio)
                }
            }
            None => QualityRank::Unknown,
        }
    };

    (res_rank, qual_rank)
}

/// Picks the best stream to play automatically according to `prefs`, falling
/// back to the closest match when nothing meets the minimums. Within equally
/// good streams, direct links beat P2P and the source's order is preserved.
pub fn pick_stream(
    results: &StreamResults,
    prefs: PlaybackQuality,
    runtime_secs: Option<u32>,
    is_series: bool,
) -> Option<&FoundStream> {
    results
        .playable()
        .enumerate()
        .filter(|(_, found)| !is_rejected(found))
        .max_by_key(|(index, found)| {
            let tier = if prefs.is_default() {
                (ResolutionRank::Meets, QualityRank::Meets)
            } else {
                let parsed = found.stream.parsed_quality();
                let size = stream_size_bytes(&found.stream, is_series);
                rank_quality(parsed.resolution, parsed.codec, size, runtime_secs, prefs)
            };
            (tier, !found.stream.is_p2p(), Reverse(*index))
        })
        .map(|(_, found)| found)
}

/// Orders local copies best first according to `prefs`, falling back to the
/// default copy ranking among equals. Never hides or drops a local file.
pub fn order_local_files(
    files: &mut [LocalFile],
    prefs: PlaybackQuality,
    runtime_secs: Option<u32>,
) {
    if prefs.is_default() {
        files.sort_by_key(|f| Reverse(f.rank()));
        return;
    }
    files.sort_by_key(|f| {
        let tier = rank_quality(
            f.quality.resolution,
            f.quality.codec,
            (f.size > 0).then_some(f.size),
            runtime_secs,
            prefs,
        );
        Reverse((tier, f.rank()))
    });
}

pub fn is_rejected(found: &FoundStream) -> bool {
    found
        .stream
        .info_hash
        .as_deref()
        .is_some_and(is_hash_rejected)
}

#[cfg(test)]
mod tests;
