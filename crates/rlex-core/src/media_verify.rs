//! First-bytes and path checks before a torrent or stream is allowed near a player.
//!
//! Torrents are untrusted input twice over: their paths decide what appears on
//! disk, and their first bytes decide whether mpv is really being handed a
//! video container. The denylist runs before sniffing so a polyglot that only
//! later resembles a video is still refused.

use std::fmt;
use std::path::{Component, Path};

use crate::library::VIDEO_EXTENSIONS;

pub(crate) const INSPECT_LEN: usize = 4096;
const ASF_GUID: [u8; 16] = [
    0x30, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, 0xa6, 0xd9, 0x00, 0xaa, 0x00, 0x62, 0xce, 0x6c,
];

/// A video container recognized from its first bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Mkv,
    WebM,
    Mp4,
    Mov,
    Avi,
    Flv,
    Ogg,
    Wmv,
    MpegTs,
    MpegPs,
}

/// Why a download or stream was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejected {
    Executable,
    Archive,
    Playlist,
    Markup,
    NotVideo,
    UnsafePath,
    Symlink,
    NoVideo,
}

impl Rejected {
    pub fn message(self) -> &'static str {
        match self {
            Self::Executable => "This download is a program, not a video",
            Self::Archive => "This download is an archive, not a video",
            Self::Playlist => "This stream is a playlist, not one video file",
            Self::Markup => "This download is a document, not a video",
            Self::NotVideo => "The first bytes aren't a supported video file",
            Self::UnsafePath => "The torrent contains an unsafe file path",
            Self::Symlink => "The torrent contains a symbolic link",
            Self::NoVideo => "The torrent has no supported video file",
        }
    }
}

impl fmt::Display for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for Rejected {}

/// Recognizes a video container in up to the first 4096 bytes of `head`.
///
/// Executable, archive, playlist and markup prefixes win even when later bytes
/// look like a video. Otherwise the bytes themselves decide the container; a
/// mislabelled extension does not. The old atom-only QuickTime form is the one
/// exception: it is too weak a signal unless the file is named `.mov`.
pub fn container(head: &[u8], ext: Option<&str>) -> Result<Container, Rejected> {
    let head = &head[..head.len().min(INSPECT_LEN)];
    denylisted(head)?;

    if head.starts_with(b"\x1a\x45\xdf\xa3") {
        let first = &head[..head.len().min(64)];
        if contains_ascii(first, b"matroska") {
            return Ok(Container::Mkv);
        }
        if contains_ascii(first, b"webm") {
            return Ok(Container::WebM);
        }
    }
    if head.len() >= 8 && &head[4..8] == b"ftyp" {
        let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        if (8..=4096).contains(&size) {
            return Ok(match ext {
                Some("mov") => Container::Mov,
                _ => Container::Mp4,
            });
        }
    }
    if ext == Some("mov")
        && head.len() >= 8
        && matches!(&head[4..8], b"moov" | b"mdat" | b"wide" | b"free" | b"skip")
    {
        return Ok(Container::Mov);
    }
    if head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"AVI " {
        return Ok(Container::Avi);
    }
    if head.starts_with(b"FLV\x01") {
        return Ok(Container::Flv);
    }
    if head.starts_with(b"OggS\x00") {
        return Ok(Container::Ogg);
    }
    if head.starts_with(&ASF_GUID) {
        return Ok(Container::Wmv);
    }
    if is_mpeg_ts(head) {
        return Ok(Container::MpegTs);
    }
    if head.starts_with(b"\x00\x00\x01\xba") || head.starts_with(b"\x00\x00\x01\xb3") {
        return Ok(Container::MpegPs);
    }
    Err(Rejected::NotVideo)
}

fn denylisted(head: &[u8]) -> Result<(), Rejected> {
    const MACHO: &[&[u8]] = &[
        b"\xfe\xed\xfa\xce",
        b"\xfe\xed\xfa\xcf",
        b"\xce\xfa\xed\xfe",
        b"\xcf\xfa\xed\xfe",
        b"\xca\xfe\xba\xbe",
    ];
    if head.starts_with(b"MZ") || head.starts_with(b"\x7fELF") || head.starts_with(b"#!") {
        return Err(Rejected::Executable);
    }
    if MACHO.iter().any(|magic| head.starts_with(magic)) {
        return Err(Rejected::Executable);
    }
    if head.starts_with(b"PK\x03\x04")
        || head.starts_with(b"PK\x05\x06")
        || head.starts_with(b"Rar!")
        || head.starts_with(b"7z\xbc\xaf\x27\x1c")
    {
        return Err(Rejected::Archive);
    }
    let ascii = head
        .iter()
        .take(16)
        .map(|b| b.to_ascii_lowercase())
        .collect::<Vec<_>>();
    if ascii.starts_with(b"#extm3u")
        || ascii.starts_with(b"[playlist]")
        || ascii.starts_with(b"# mpv edl")
    {
        return Err(Rejected::Playlist);
    }
    let text = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    let text = text
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map_or(&[][..], |at| &text[at..]);
    if text.starts_with(b"<") {
        return Err(Rejected::Markup);
    }
    Ok(())
}

fn contains_ascii(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn is_mpeg_ts(head: &[u8]) -> bool {
    let repeats =
        |packet: usize, start: usize| (0..5).all(|n| head.get(start + n * packet) == Some(&0x47));
    // A TS sync byte can begin within the first packet. M2TS prefixes every
    // 188-byte packet with four bytes, so its first sync byte is at offset 4
    // and packets recur every 192 bytes.
    (0..188).any(|start| repeats(188, start)) || repeats(192, 4)
}

/// Whether `path` may be materialized from a torrent as one video file.
///
/// This deliberately rejects more than Linux itself would: torrents are
/// portable input, and a component that is harmless here can be a device name,
/// separator or trailing-dot alias on Windows.
pub fn validate_torrent_path(path: &Path) -> Result<(), Rejected> {
    let mut count = 0usize;
    for component in path.components() {
        let Component::Normal(part) = component else {
            return Err(Rejected::UnsafePath);
        };
        count += 1;
        let Some(part) = part.to_str() else {
            return Err(Rejected::UnsafePath);
        };
        if part.is_empty()
            || part.ends_with('.')
            || part.ends_with(' ')
            || part.contains([':', '\\'])
            || part.chars().any(is_disguising_char)
            || is_windows_device(part)
        {
            return Err(Rejected::UnsafePath);
        }
    }
    if count == 0 {
        return Err(Rejected::UnsafePath);
    }
    let valid_video = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| VIDEO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()));
    if valid_video {
        Ok(())
    } else {
        Err(Rejected::UnsafePath)
    }
}

fn is_disguising_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
}

fn is_windows_device(part: &str) -> bool {
    let base = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
    matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && base.as_bytes()[3].is_ascii_digit()
            && base.as_bytes()[3] != b'0')
}

/// mpv options for opening one remote video stream and nothing else.
///
/// `is_remote_peer` is for files served by another Rlex computer, whose
/// embedded fonts are not needed and are not worth parsing. Torrents and
/// ordinary HTTP streams keep embedded fonts enabled for ASS subtitles. HLS
/// is admitted only for a URL whose path is explicitly `.m3u8`; playlist
/// content can otherwise make mpv follow more addresses.
pub fn mpv_stream_options(url: &str, is_remote_peer: bool) -> Vec<(&'static str, &'static str)> {
    const FORMATS: &str = "format_whitelist=[matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,avi,asf,mpegts,mpeg,flv,ogg],protocol_whitelist=[http,https,tcp,tls,crypto]";
    const FORMATS_HLS: &str = "format_whitelist=[matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,avi,asf,mpegts,mpeg,flv,ogg,hls],protocol_whitelist=[http,https,tcp,tls,crypto]";
    let hls = url::Url::parse(url).is_ok_and(|url| {
        url.path()
            .rsplit('/')
            .next()
            .is_some_and(|leaf| leaf.to_ascii_lowercase().ends_with(".m3u8"))
    });
    vec![
        ("access-references", "no"),
        ("ordered-chapters", "no"),
        ("demuxer-lavf-o", if hls { FORMATS_HLS } else { FORMATS }),
        ("embeddedfonts", if is_remote_peer { "no" } else { "yes" }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn padded(mut bytes: Vec<u8>) -> Vec<u8> {
        bytes.resize(4096, 0);
        bytes
    }

    fn mp4() -> Vec<u8> {
        let mut bytes = vec![0, 0, 0, 24];
        bytes.extend_from_slice(b"ftypisom");
        padded(bytes)
    }

    fn mkv() -> Vec<u8> {
        let mut bytes = b"\x1a\x45\xdf\xa3\x93\x42\x82\x88matroska".to_vec();
        bytes.extend_from_slice(b"videocontent");
        padded(bytes)
    }

    #[test]
    fn recognizes_video_containers() {
        assert_eq!(container(&mkv(), Some("mp4")), Ok(Container::Mkv));
        assert_eq!(container(&mp4(), Some("mkv")), Ok(Container::Mp4));

        let mut avi = b"RIFFxxxxAVI ".to_vec();
        avi.resize(4096, 0);
        assert_eq!(container(&avi, None), Ok(Container::Avi));

        let mut mov = vec![0, 0, 0, 0];
        mov.extend_from_slice(b"wide");
        mov.resize(4096, 0);
        assert!(container(&mov, Some("mkv")).is_err());
        assert_eq!(container(&mov, Some("mov")), Ok(Container::Mov));

        let mut ts = vec![0; 4096];
        for n in 0..5 {
            ts[n * 188] = 0x47;
        }
        assert_eq!(container(&ts, None), Ok(Container::MpegTs));

        let mut m2ts = vec![0; 4096];
        for n in 0..5 {
            m2ts[4 + n * 192] = 0x47;
        }
        assert_eq!(container(&m2ts, Some("m2ts")), Ok(Container::MpegTs));
    }

    #[test]
    fn denylist_wins_over_later_video_bytes() {
        for mut bytes in [
            b"MZ".to_vec(),
            b"\x7fELF".to_vec(),
            b"#!/bin/sh".to_vec(),
            b"PK\x03\x04".to_vec(),
            b"Rar!".to_vec(),
            b"#EXTM3U".to_vec(),
            b"  \xef\xbb\xbf\n<html>".to_vec(),
        ] {
            bytes.extend_from_slice(&mkv()[..128]);
            bytes.resize(4096, 0);
            assert!(container(&bytes, Some("mkv")).is_err());
        }
    }

    #[test]
    fn validates_torrent_paths() {
        for good in [
            "movie.mkv",
            "Show/Season 1/www.site.com.S01E01.mkv",
            "Show/Extras/Featurette.webm",
        ] {
            assert!(validate_torrent_path(Path::new(good)).is_ok(), "{good}");
        }
        for bad in [
            "../movie.mkv",
            "/root/movie.mkv",
            "Show/../movie.mkv",
            "movie.mkv.exe",
            "movie.txt",
            "CON.mkv",
            "com1/movie.mkv",
            "bad:name.mkv",
            "bad\\name.mkv",
            "trailing./movie.mkv",
            "trailing /movie.mkv",
            "bad\u{202e}.mkv",
        ] {
            assert!(validate_torrent_path(Path::new(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn mpv_policy_only_admits_hls_for_m3u8_urls() {
        let plain = mpv_stream_options("http://example.test/video.mkv", false);
        let hls = mpv_stream_options("https://example.test/list.M3U8?x=1", false);
        assert!(
            plain
                .iter()
                .any(|(k, v)| *k == "demuxer-lavf-o" && !v.contains("hls]"))
        );
        assert!(
            hls.iter()
                .any(|(k, v)| *k == "demuxer-lavf-o" && v.contains(",hls]"))
        );
        assert!(hls.iter().any(|(k, v)| *k == "demuxer-lavf-o"
            && v.contains("protocol_whitelist=[http,https,tcp,tls,crypto]")));
        assert!(
            plain
                .iter()
                .any(|(k, v)| *k == "embeddedfonts" && *v == "yes")
        );
        assert!(
            mpv_stream_options("http://peer/file.mkv", true)
                .iter()
                .any(|(k, v)| *k == "embeddedfonts" && *v == "no")
        );
    }

    #[tear_pbt::test]
    fn prop_denylist_always_wins() {
        use tear_pbt::prelude::*;
        let prefix = gens::constant_from([
            b"MZ".to_vec(),
            b"\x7fELF".to_vec(),
            b"#!/usr/bin/env x".to_vec(),
            b"PK\x03\x04".to_vec(),
            b"Rar!".to_vec(),
            b"#EXTM3U".to_vec(),
            b"[playlist]".to_vec(),
            b" <svg".to_vec(),
        ]);
        let tail = gens::bytes_len(0..=512);
        property((prefix, tail), |_cx, (mut prefix, tail)| {
            prefix.extend_from_slice(&tail);
            prefix.extend_from_slice(&mkv()[..128]);
            prop_assert!(container(&prefix, Some("mkv")).is_err());
        })
        .check();
    }

    #[tear_pbt::test]
    fn prop_random_prefixes_without_a_container_are_rejected() {
        use tear_pbt::prelude::*;
        property(gens::bytes_len(0..=256), |_cx, bytes| {
            if bytes.len() < 16 {
                prop_assert!(container(&bytes, Some("mkv")).is_err());
                return;
            }
            assume!(container(&bytes, Some("mkv")).is_err());
            prop_assert!(container(&bytes, Some("mkv")).is_err());
        })
        .check();
    }

    #[tear_pbt::test]
    fn prop_torrent_path_rules() {
        use tear_pbt::prelude::*;
        let component = gens::alphanumeric().min_len(1).max_len(12);
        let ext = gens::constant_from(["mkv", "mp4", "exe", "txt"]);
        property((gens::vec(component, 1..=4), ext), |_cx, (parts, ext)| {
            let mut path = PathBuf::new();
            for part in &parts {
                path.push(part);
            }
            let leaf = parts.last().unwrap().clone();
            path.pop();
            path.push(format!("{leaf}.{ext}"));
            let result = validate_torrent_path(&path);
            if VIDEO_EXTENSIONS.contains(&ext) {
                prop_assert!(result.is_ok(), "{path:?}");
            } else {
                prop_assert!(result.is_err(), "{path:?}");
            }
        })
        .check();
    }
}
