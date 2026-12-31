//! Release tags: resolution, source, codec and HDR.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::parse::split_name;
#[cfg(test)]
use super::parse::name_of;
use super::{Codec, Quality, Source};

static RESOLUTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(2160|1440|1080|720|576|480|360)[pi]\b|\b(4k|uhd)\b").unwrap());
static SOURCES: LazyLock<[(Regex, Source); 7]> = LazyLock::new(|| {
    let re = |pattern: &str| Regex::new(pattern).unwrap();
    [
        (re(r"\b(remux|bdremux)\b"), Source::Remux),
        (
            re(r"\b(blu-?ray|bd-?rip|br-?rip|bdmv|bd25|bd50|bd)\b"),
            Source::BluRay,
        ),
        (re(r"\b(web-?dl)\b"), Source::WebDl),
        (re(r"\bweb-?rip\b"), Source::WebRip),
        (re(r"\b(hdtv|pdtv)\b"), Source::Hdtv),
        (re(r"\b(dvd-?rip|dvd|dvd5|dvd9)\b"), Source::Dvd),
        // Scene releases say just "WEB".
        (re(r"\bweb\b"), Source::WebDl),
    ]
});
static CODECS: LazyLock<[(Regex, Codec); 4]> = LazyLock::new(|| {
    let re = |pattern: &str| Regex::new(pattern).unwrap();
    [
        (re(r"\b(x265|h ?265|hevc)\b"), Codec::Hevc),
        (re(r"\bav1\b"), Codec::Av1),
        (re(r"\b(x264|h ?264|avc)\b"), Codec::H264),
        (re(r"\b(xvid|divx)\b"), Codec::Xvid),
    ]
});
static HDR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(hdr|hdr10|hdr10plus|dv|dovi|dolby vision)\b").unwrap());

/// Reads release tags: resolution, source, codec, HDR.
pub(super) fn parse_quality(tags: &str) -> Quality {
    let text: String = tags
        .to_lowercase()
        .chars()
        .map(|c| {
            if matches!(c, '.' | '_' | '[' | ']' | '(' | ')') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let resolution = RESOLUTION
        .captures(&text)
        .map_or(0, |caps| match caps.get(1) {
            Some(r) => r.as_str().parse().unwrap_or(0),
            None => 2160,
        });
    Quality {
        resolution,
        source: SOURCES
            .iter()
            .find(|(re, _)| re.is_match(&text))
            .map(|(_, s)| *s),
        codec: CODECS
            .iter()
            .find(|(re, _)| re.is_match(&text))
            .map(|(_, c)| *c),
        hdr: HDR.is_match(&text),
    }
}

/// The file's quality from its name, filling gaps from its folder's
/// (`Inception (2010) [1080p BluRay]/Inception.mkv`).
#[cfg(test)]
pub(super) fn quality_of_path(path: &Path) -> Quality {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    split_name(&stem)
        .1
        .or(split_name(&name_of(path.parent())).1)
}

/// The file's quality, with gaps filled from folders down to `root` but never
/// above the first show folder.
pub(super) fn quality_of_path_in(path: &Path, root: &Path) -> Quality {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    split_name(&stem)
        .1
        .or(super::context::context(path, root).quality)
}
