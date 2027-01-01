//! First-bytes and path checks before a P2P transfer or stream is allowed near a player.
//!
//! P2P transfers are untrusted input twice over: their paths decide what appears on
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
            Self::UnsafePath => "This P2P source has a file with an unsafe name",
            Self::Symlink => "This P2P source has a link where a file should be",
            Self::NoVideo => "This P2P source has no video Rlex can play",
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
    // Too short to say what it is, or to be a video.
    if head.len() < 12 {
        return Err(Rejected::NotVideo);
    }

    if head.starts_with(b"\x1a\x45\xdf\xa3") {
        let first = &head[..head.len().min(64)];
        if contains_ascii(first, b"matroska") {
            return Ok(Container::Mkv);
        }
        if contains_ascii(first, b"webm") {
            return Ok(Container::WebM);
        }
    }
    if is_ftyp(head) {
        return Ok(match ext {
            Some("mov") => Container::Mov,
            _ => Container::Mp4,
        });
    }
    if ext == Some("mov")
        && matches!(&head[4..8], b"moov" | b"mdat" | b"wide" | b"free" | b"skip")
        && atom_size(head).is_some_and(plausible_atom)
    {
        return Ok(Container::Mov);
    }
    if head.starts_with(b"RIFF") && &head[8..12] == b"AVI " {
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

/// The size an atom at the start of `bytes` gives itself.
fn atom_size(bytes: &[u8]) -> Option<u32> {
    bytes.first_chunk().map(|size| u32::from_be_bytes(*size))
}

/// Atoms count their own eight-byte header, except 0 for "to the end" and 1 for
/// "the size comes after".
fn plausible_atom(size: u32) -> bool {
    size >= 8 || size <= 1
}

/// An `ftyp` atom of a likely size, with a brand somebody could have written
/// down, and another atom after it as far as `head` shows.
fn is_ftyp(head: &[u8]) -> bool {
    let Some(size) = atom_size(head).filter(|size| (12..=4096).contains(size)) else {
        return false;
    };
    let brand = &head[8..12];
    let next = head.get(size as usize..size as usize + 8);
    &head[4..8] == b"ftyp"
        && brand.iter().all(|b| (b' '..=b'~').contains(b))
        && next.is_none_or(|next| atom_size(next).is_some_and(plausible_atom))
}

pub(crate) fn denylisted(head: &[u8]) -> Result<(), Rejected> {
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

/// Whether `path` may be materialized from a P2P transfer as one video file.
///
/// This deliberately rejects more than Linux itself would: transfers are
/// portable input, and a component that is harmless here can be a device name,
/// separator or trailing-dot alias on Windows.
pub fn validate_p2p_path(path: &Path) -> Result<(), Rejected> {
    validate_p2p_components(plain_parts(path)?)
}

/// The same for a subtitle file. Its name is all this says anything about: what's
/// in it is for [`crate::subtitles::SubtitleText`] to check.
pub fn validate_p2p_subtitle_path(path: &Path) -> Result<(), Rejected> {
    safe_name(plain_parts(path)?, crate::subtitles::EXTENSIONS)
}

/// The same for a font inside a subtitle file, which only has a name.
pub(crate) fn validate_font_name(name: &str) -> Result<(), Rejected> {
    safe_name([name], &["ttf", "otf", "ttc", "otc", "woff", "woff2"])
}

fn plain_parts(path: &Path) -> Result<Vec<&str>, Rejected> {
    let mut parts = Vec::new();
    for component in path.components() {
        let Component::Normal(part) = component else {
            return Err(Rejected::UnsafePath);
        };
        let Some(part) = part.to_str() else {
            return Err(Rejected::UnsafePath);
        };
        parts.push(part);
    }
    Ok(parts)
}

/// Validates raw bencoded P2P path components before `PathBuf` joins them.
///
/// On Windows, `Path` splits on `\`, so checking raw components catches a
/// single P2P path element containing an embedded `\` or `/`.
pub fn validate_p2p_components<I, S>(parts: I) -> Result<(), Rejected>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    safe_name(parts, VIDEO_EXTENSIONS)
}

/// [`validate_p2p_components`] for a subtitle file.
pub fn validate_p2p_subtitle_components<I, S>(parts: I) -> Result<(), Rejected>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    safe_name(parts, crate::subtitles::EXTENSIONS)
}

fn safe_name<I, S>(parts: I, extensions: &[&str]) -> Result<(), Rejected>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut last: Option<String> = None;
    for part in parts {
        let part = part.as_ref();
        if part.is_empty()
            || matches!(part, "." | "..")
            || part.ends_with('.')
            || part.ends_with(' ')
            || part.contains([':', '/', '\\'])
            || part.chars().any(is_disguising_char)
            || is_windows_device(part)
        {
            return Err(Rejected::UnsafePath);
        }
        last = Some(part.to_owned());
    }
    let Some(file_name) = last else {
        return Err(Rejected::UnsafePath);
    };
    let allowed = Path::new(&file_name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| extensions.contains(&ext.to_ascii_lowercase().as_str()));
    if allowed {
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

/// Names Windows keeps for devices, whatever follows the first dot. It takes
/// the superscript digits for ports as well.
pub(crate) fn is_windows_device(part: &str) -> bool {
    let base = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
    let port = base
        .strip_prefix("COM")
        .or_else(|| base.strip_prefix("LPT"));
    matches!(base.trim_end(), "CON" | "PRN" | "AUX" | "NUL")
        || port.is_some_and(|port| {
            let mut port = port.trim_end().chars();
            matches!(port.next(), Some('1'..='9' | '¹' | '²' | '³')) && port.next().is_none()
        })
}

/// What `VIDEO_EXTENSIONS` hold, by ffmpeg's names.
const FORMATS: &str = "matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,avi,asf,mpegts,mpeg,flv,ogg";
/// What HLS adds: the playlist, and the sound and subtitles it can keep apart.
const HLS_FORMATS: &str = "hls,webvtt,aac,ac3,eac3,mp3";

/// mpv options for opening one remote video stream and nothing else.
///
/// `is_remote_peer` is for files served by another Rlex computer, whose
/// embedded fonts are not needed and are not worth parsing. P2P files and
/// ordinary HTTP streams keep embedded fonts enabled for ASS subtitles.
///
/// HLS is admitted only for a URL whose path is explicitly `.m3u8`. It's made
/// of references, so those have to be let through for it to play at all. What
/// confines it then is that only ffmpeg reads it, not mpv's own playlist
/// reader, and ffmpeg goes nowhere but the web and opens nothing but media.
pub fn mpv_stream_options(url: &str, is_remote_peer: bool) -> Vec<(&'static str, String)> {
    let hls = !is_remote_peer
        && url::Url::parse(url).is_ok_and(|url| url.path().to_ascii_lowercase().ends_with(".m3u8"));
    let formats = if hls {
        format!("{FORMATS},{HLS_FORMATS}")
    } else {
        FORMATS.to_string()
    };
    let yes_no = |yes| if yes { "yes" } else { "no" }.to_string();
    let mut options = vec![
        ("access-references", yes_no(hls)),
        ("ordered-chapters", yes_no(false)),
        (
            "demuxer-lavf-o",
            format!("format_whitelist=[{formats}],protocol_whitelist=[http,https,tcp,tls,crypto]"),
        ),
        ("embeddedfonts", yes_no(!is_remote_peer)),
    ];
    if hls {
        options.push(("demuxer", "lavf".into()));
    }
    options
}

/// What mpv is set to before it's handed subtitles: their own text formats, and
/// nowhere to go from there. The video is open by then, with its own options.
pub const MPV_SUBTITLE_OPTIONS: [(&str, &str); 2] = [
    (
        "demuxer-lavf-o",
        "format_whitelist=[srt,ass,webvtt],protocol_whitelist=[]",
    ),
    // Not mpv's own readers, some of which are for playlists.
    ("sub-demuxer", "lavf"),
];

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
    fn mp4s_need_a_whole_and_likely_start() {
        let mp4 = |size: u32, brand: &[u8], next: u32| {
            let mut bytes = size.to_be_bytes().to_vec();
            bytes.extend_from_slice(b"ftyp");
            bytes.extend_from_slice(brand);
            bytes.resize((size as usize).clamp(12, 64), 0);
            bytes.extend_from_slice(&next.to_be_bytes());
            bytes.extend_from_slice(b"moov");
            bytes
        };
        for next in [0, 1, 8, 4096] {
            assert_eq!(
                container(&mp4(24, b"isom", next), Some("mp4")),
                Ok(Container::Mp4)
            );
        }
        for bad in [
            mp4(8, b"isom", 8),
            mp4(5000, b"isom", 8),
            mp4(24, b"\x00\x01\x02\x03", 8),
            mp4(24, b"isom", 7),
            mp4(24, b"isom", 8)[..11].to_vec(),
        ] {
            assert_eq!(container(&bad, Some("mp4")), Err(Rejected::NotVideo));
        }
        // As much as fits in what was read is all there is to check.
        assert!(container(&mp4(24, b"M4V ", 7)[..24], Some("m4v")).is_ok());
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
    fn validates_p2p_paths() {
        for good in [
            "movie.mkv",
            "Show/Season 1/www.site.com.S01E01.mkv",
            "Show/Extras/Featurette.webm",
        ] {
            assert!(validate_p2p_path(Path::new(good)).is_ok(), "{good}");
        }
        for bad in [
            "../movie.mkv",
            "/root/movie.mkv",
            "Show/../movie.mkv",
            "movie.mkv.exe",
            "movie.txt",
            "CON.mkv",
            "com1/movie.mkv",
            "COM¹.mkv",
            "lpt³/movie.mkv",
            "bad:name.mkv",
            #[cfg(not(windows))]
            "bad\\name.mkv",
            "trailing./movie.mkv",
            "trailing /movie.mkv",
            "bad\u{202e}.mkv",
        ] {
            assert!(validate_p2p_path(Path::new(bad)).is_err(), "{bad}");
        }
        for bad_parts in [
            vec!["bad\\name.mkv"],
            vec!["Show", "bad\\name.mkv"],
            vec!["bad/name.mkv"],
            vec!["..", "movie.mkv"],
        ] {
            assert!(
                validate_p2p_components(&bad_parts).is_err(),
                "{bad_parts:?}"
            );
        }
    }

    #[test]
    fn subtitle_names_follow_the_same_rules_as_videos() {
        for good in [
            "movie.srt",
            "Movie/Subs/2_English.SRT",
            "a.en.vtt",
            "b.ass",
            "c.ssa",
        ] {
            assert!(
                validate_p2p_subtitle_path(Path::new(good)).is_ok(),
                "{good}"
            );
            assert!(validate_p2p_path(Path::new(good)).is_err(), "{good}");
        }
        for bad in [
            "../movie.srt",
            "/root/movie.srt",
            "Subs/../../movie.srt",
            "movie.srt.exe",
            "movie.exe",
            "readme.txt",
            "info.nfo",
            "link.url",
            "subs.zip",
            "run.bat",
            "a.lnk",
            "a.scr",
            "movie.mkv",
            "CON.srt",
            "com1/movie.srt",
            "bad:name.srt",
            "trailing./movie.srt",
            "bad\u{202e}.srt",
        ] {
            assert!(validate_p2p_subtitle_path(Path::new(bad)).is_err(), "{bad}");
        }
        for bad_parts in [
            vec!["bad\\name.srt"],
            vec!["bad/name.srt"],
            vec!["..", "a.srt"],
        ] {
            assert!(
                validate_p2p_subtitle_components(&bad_parts).is_err(),
                "{bad_parts:?}"
            );
        }
    }

    #[test]
    fn mpv_only_follows_references_for_hls() {
        let options = |url: &str, peer| -> std::collections::HashMap<_, _> {
            mpv_stream_options(url, peer).into_iter().collect()
        };
        let formats = |options: &std::collections::HashMap<&str, String>| {
            let list = options["demuxer-lavf-o"].clone();
            assert!(list.ends_with(",protocol_whitelist=[http,https,tcp,tls,crypto]"));
            list
        };
        for (url, peer) in [
            ("http://example.test/video.mkv", false),
            (
                "http://127.0.0.1:1/torrents/0/stream/0/a.mkv?list=b.m3u8",
                false,
            ),
            ("http://peer/file.m3u8", true),
        ] {
            let plain = options(url, peer);
            assert_eq!(plain["access-references"], "no", "{url}");
            assert!(!formats(&plain).contains("hls"), "{url}");
            assert_eq!(plain["embeddedfonts"] == "no", peer, "{url}");
            assert_eq!(plain["ordered-chapters"], "no", "{url}");
        }
        let hls = options("https://example.test/list.M3U8?x=1", false);
        assert_eq!(hls["access-references"], "yes");
        assert_eq!(hls["demuxer"], "lavf");
        assert!(formats(&hls).contains("hls"));
        assert_eq!(hls["ordered-chapters"], "no");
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

    /// Bytes at random are only ever taken for a video when they start as one.
    #[tear_pbt::test]
    fn prop_only_known_starts_are_videos() {
        use tear_pbt::prelude::*;
        property(gens::bytes_len(0..=256), |_cx, bytes| {
            if container(&bytes, Some("mkv")).is_ok() {
                let magic: [&[u8]; 6] = [
                    b"\x1a\x45\xdf\xa3",
                    b"RIFF",
                    b"FLV",
                    b"OggS",
                    b"\x30\x26\xb2",
                    b"\x00\x00\x01",
                ];
                prop_assert!(bytes.len() >= 12);
                prop_assert!(magic.iter().any(|m| bytes.starts_with(m)) || &bytes[4..8] == b"ftyp");
            }
        })
        .check();
    }

    #[tear_pbt::test]
    fn prop_p2p_path_rules() {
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
            let result = validate_p2p_path(&path);
            if VIDEO_EXTENSIONS.contains(&ext) {
                prop_assert!(result.is_ok(), "{path:?}");
            } else {
                prop_assert!(result.is_err(), "{path:?}");
            }
        })
        .check();
    }
}
