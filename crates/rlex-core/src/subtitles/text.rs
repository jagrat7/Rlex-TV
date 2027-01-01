//! Whether a file is subtitles, and nothing but.
//!
//! A subtitle file comes from strangers, by P2P or from the web. What's kept of
//! one, on disk or for mpv, is never its own bytes: it's the text they held, once
//! that turned out to be cues from its first line on.

use std::fmt;
use std::sync::Arc;

use super::script;
use crate::media_verify::{self, INSPECT_LEN};

/// The biggest subtitle file worth reading, with the fonts it carries. Those of an
/// anime's script can be many MB.
pub const MAX_BYTES: usize = 32 << 20;

/// The most of it that isn't fonts. A long film's text is about 200 kB.
const MAX_TEXT_BYTES: usize = 10 << 20;

/// More text than this for each cue, not counting fonts, isn't a script, whatever
/// it starts with.
const MAX_BYTES_PER_CUE: usize = 16 << 10;

pub const EXTENSIONS: &[&str] = &["srt", "vtt", "ass", "ssa"];

/// Why a file was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    TooLarge,
    /// It starts as a program, an archive, a playlist or a web page does.
    Disguised,
    NotText,
    NoCues,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLarge => "The subtitle file is too large",
            Self::Disguised => "The file isn't subtitles but something else",
            Self::NotText => "The subtitle file isn't UTF-8 or UTF-16 text",
            Self::NoCues => "The file has no subtitles Rlex can read",
        })
    }
}

impl std::error::Error for Refused {}

/// The text of a subtitle file that passed [`Self::read`]: SRT, WebVTT or ASS, in
/// UTF-8 without a byte order mark, control characters or embedded files other than
/// fonts.
#[derive(Clone, PartialEq, Eq)]
pub struct SubtitleText(Arc<str>);

impl fmt::Debug for SubtitleText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SubtitleText({} bytes)", self.0.len())
    }
}

impl SubtitleText {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn read(bytes: &[u8]) -> Result<Self, Refused> {
        if bytes.len() > MAX_BYTES {
            return Err(Refused::TooLarge);
        }
        undisguised(bytes)?;
        let text = decode(bytes).ok_or(Refused::NotText)?;
        // Again, for what UTF-16 hid.
        undisguised(text.as_bytes())?;
        // Some editors end a file with DOS's end-of-file mark.
        let text = text
            .trim_start_matches('\u{feff}')
            .trim_end_matches(['\u{1a}', '\n', '\r'])
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        if text
            .chars()
            .any(|c| c.is_ascii_control() && !matches!(c, '\n' | '\t'))
        {
            return Err(Refused::NotText);
        }
        let text = cues(text)?;
        Ok(Self(text.into()))
    }
}

fn undisguised(bytes: &[u8]) -> Result<(), Refused> {
    media_verify::denylisted(&bytes[..bytes.len().min(INSPECT_LEN)]).map_err(|_| Refused::Disguised)
}

fn decode(bytes: &[u8]) -> Option<String> {
    let utf16 = |from: fn([u8; 2]) -> u16| {
        let (units, left) = bytes[2..].as_chunks::<2>();
        let units = units.iter().map(|unit| from(*unit));
        left.is_empty().then(|| {
            char::decode_utf16(units)
                .collect::<Result<String, _>>()
                .ok()
        })?
    };
    match bytes {
        [0xff, 0xfe, ..] => utf16(u16::from_le_bytes),
        [0xfe, 0xff, ..] => utf16(u16::from_be_bytes),
        _ => String::from_utf8(bytes.to_vec()).ok(),
    }
}

/// `text` if it's subtitles from its first line on, without the files an ASS
/// script can carry, except fonts.
fn cues(text: String) -> Result<String, Refused> {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let first = lines.next().ok_or(Refused::NoCues)?;
    let (text, fonts, count) = if first.eq_ignore_ascii_case("[script info]") {
        let (text, fonts) = script::with_only_fonts(&text);
        let count = text.lines().filter(|line| is_dialogue(line)).count();
        (text, fonts, count)
    } else {
        let vtt = first
            .strip_prefix("WEBVTT")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']));
        let numbered =
            first.bytes().all(|b| b.is_ascii_digit()) && lines.next().is_some_and(is_timing);
        if !vtt && !numbered && !is_timing(first) {
            return Err(Refused::NoCues);
        }
        let count = text.lines().filter(|line| is_timing(line)).count();
        // ffmpeg takes a file for SRT only if its first cue has a number.
        let text = if is_timing(first) {
            format!("1\n{}", text.trim_start())
        } else {
            text
        };
        (text, 0, count)
    };
    let plain = text.len() - fonts;
    // UTF-16 can also take up more as UTF-8.
    if plain > MAX_TEXT_BYTES || text.len() > MAX_BYTES {
        return Err(Refused::TooLarge);
    }
    if count == 0 || plain / count > MAX_BYTES_PER_CUE {
        return Err(Refused::NoCues);
    }
    Ok(text)
}

/// `00:01:02,345 --> 00:01:04,000`, and WebVTT's settings after it.
fn is_timing(line: &str) -> bool {
    let Some((from, to)) = line.split_once("-->") else {
        return false;
    };
    let to = to.split_whitespace().next().unwrap_or_default();
    is_time(from.trim()) && is_time(to)
}

/// `Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,Text`
fn is_dialogue(line: &str) -> bool {
    let Some(fields) = line.trim_start().strip_prefix("Dialogue:") else {
        return false;
    };
    let mut times = fields.split(',').skip(1);
    let mut next = || times.next().is_some_and(|time| is_time(time.trim()));
    next() && next()
}

/// `[hours:]minutes:seconds[.,]fraction`
fn is_time(time: &str) -> bool {
    let digits = |part: &str, most: usize| {
        (1..=most).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit())
    };
    let Some((clock, fraction)) = time.split_once([',', '.']) else {
        return false;
    };
    let parts: Vec<&str> = clock.split(':').map(str::trim).collect();
    digits(fraction, 3) && matches!(parts.len(), 2 | 3) && parts.iter().all(|part| digits(part, 3))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const SRT: &str = "1\r\n00:00:01,000 --> 00:00:03,000\r\nHello <i>there</i>\r\n\r\n2\r\n00:00:04,000 --> 00:00:05,500\r\n¿Qué?\r\n";
    const VTT: &str =
        "WEBVTT - a film\n\nSTYLE\n::cue { color: red }\n\n00:01.000 --> 00:03.000 line:0\nHello\n";
    const ASS: &str = "[Script Info]\nScriptType: v4.00+\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,Hello\n";

    fn utf16(text: &str, mark: [u8; 2], to: fn(u16) -> [u8; 2]) -> Vec<u8> {
        mark.into_iter()
            .chain(text.encode_utf16().flat_map(to))
            .collect()
    }

    #[test]
    fn real_subtitles_pass_as_plain_utf8() {
        for text in [SRT, VTT, ASS] {
            let plain = SubtitleText::read(text.as_bytes()).unwrap();
            assert!(!plain.as_str().contains('\r'));
            let marked = format!("\u{feff}{text}\r\n\u{1a}");
            for bytes in [
                marked.into_bytes(),
                utf16(text, [0xff, 0xfe], u16::to_le_bytes),
                utf16(text, [0xfe, 0xff], u16::to_be_bytes),
            ] {
                assert_eq!(
                    SubtitleText::read(&bytes).unwrap().as_str().trim(),
                    plain.as_str().trim()
                );
            }
        }
        // Without numbers, and after blank lines, as some are.
        let bare = SubtitleText::read(b"\n\n00:00:01,000 --> 00:00:02,000\nHi\n").unwrap();
        assert_eq!(bare.as_str(), "1\n00:00:01,000 --> 00:00:02,000\nHi");
    }

    #[test]
    fn whats_disguised_as_subtitles_is_refused() {
        let with = |start: &[u8]| [start, SRT.as_bytes()].concat();
        for start in [
            &b"MZ\x90\0"[..],
            b"\x7fELF",
            b"#!/bin/sh\n",
            b"PK\x03\x04",
            b"Rar!",
            b"7z\xbc\xaf\x27\x1c",
            b"#EXTM3U\nhttp://example.test\n",
            b"# mpv EDL v0\n",
            b"<html><script>",
            b"  \n<?xml version='1.0'?>",
        ] {
            assert_eq!(
                SubtitleText::read(&with(start)),
                Err(Refused::Disguised),
                "{start:?}"
            );
        }
        let page = utf16("<!doctype html>", [0xff, 0xfe], u16::to_le_bytes);
        assert_eq!(SubtitleText::read(&page), Err(Refused::Disguised));
        // Scripts have no signature, but don't start with a cue either.
        for start in [
            "@echo off\r\ndel *\r\n",
            "powershell -enc AAAA\n",
            "var shell = new ActiveXObject('WScript.Shell');\n",
            "[InternetShortcut]\nURL=http://example.test\n",
            "[autorun]\nopen=setup.exe\n",
            "12\n",
        ] {
            assert_eq!(
                SubtitleText::read(&with(start.as_bytes())),
                Err(Refused::NoCues),
                "{start}"
            );
        }
    }

    #[test]
    fn binary_empty_and_oversized_files_are_refused() {
        let with = |end: &[u8]| [SRT.as_bytes(), end].concat();
        for end in [&b"\0\0\0"[..], b"\x01\x02", b"\x1b[2J", b"\xff\xfe\xfd"] {
            assert_eq!(
                SubtitleText::read(&with(end)),
                Err(Refused::NotText),
                "{end:?}"
            );
        }
        for nothing in [
            "",
            "\n\n",
            "WEBVTT\n",
            "[Script Info]\n[Events]\n",
            "1\n2\n3\n",
        ] {
            assert_eq!(
                SubtitleText::read(nothing.as_bytes()),
                Err(Refused::NoCues),
                "{nothing}"
            );
        }
        assert_eq!(
            SubtitleText::read(&vec![b'1'; MAX_BYTES + 1]),
            Err(Refused::TooLarge)
        );
        // One real cue doesn't carry a payload in.
        assert_eq!(
            SubtitleText::read(&with(&vec![b'A'; 1 << 20])),
            Err(Refused::NoCues)
        );
        assert_eq!(
            SubtitleText::read(&[0xff, 0xfe, 0x31]),
            Err(Refused::NotText)
        );
    }

    /// With a real font in it, encoded by another program.
    const WITH_FONT: &str = include_str!("../../../../assets/test/font.ass");

    fn encoded(bytes: &[u8]) -> String {
        let mut text = String::new();
        for three in bytes.chunks(3) {
            let bits = (0..3).fold(0, |bits, i| {
                bits << 8 | u32::from(three.get(i).copied().unwrap_or_default())
            });
            let four = [18, 12, 6, 0].map(|by| char::from((bits >> by & 63) as u8 + 0x21));
            text.extend(&four[..=three.len()]);
        }
        let lines: Vec<_> = text.as_bytes().chunks(80).collect();
        String::from_utf8(lines.join(&b'\n')).unwrap()
    }

    /// One entry of `[Fonts]`.
    fn font(name: &str, bytes: &[u8]) -> String {
        format!("fontname: {name}\n{}\n", encoded(bytes))
    }

    fn with_fonts(fonts: &str) -> String {
        ASS.replace("[Events]", &format!("[Fonts]\n{fonts}\n[Events]"))
    }

    fn read(text: &str) -> String {
        let read = SubtitleText::read(text.as_bytes()).unwrap();
        read.as_str().to_owned()
    }

    #[test]
    fn a_scripts_fonts_are_kept_as_they_were() {
        assert_eq!(read(WITH_FONT), WITH_FONT);
        let starts: [&[u8]; 7] = [
            b"\0\x01\0\0",
            b"OTTO",
            b"true",
            b"typ1",
            b"ttcf",
            b"wOFF",
            b"wOF2",
        ];
        let names = [
            "a.ttf",
            "Arial_B0.ttf",
            "B 0.OTF",
            "\u{6587}.ttc",
            "c.woff",
            "d.woff2",
        ];
        for name in names {
            for start in starts {
                // However many bytes the last characters make.
                for end in [&b""[..], b"1", b"22"] {
                    let text = with_fonts(&font(name, &[start, end].concat()));
                    assert_eq!(read(&text), text);
                }
            }
        }
        // At the end of the file too.
        let text = format!("{ASS}[fonts]\n{}", font("a.ttf", b"OTTO"));
        assert_eq!(read(&text), text);
    }

    #[test]
    fn what_isnt_a_font_is_left_out_of_a_scripts_fonts() {
        let good = font("good.ttf", b"OTTO, a font");
        let only_good = read(&with_fonts(&good));
        let mut bad: Vec<String> = [
            &b"MZ\x90\0"[..],
            b"\x7fELF",
            b"PK\x03\x04",
            b"Rar!",
            b"7z\xbc\xaf\x27\x1c",
            b"#!/bin/sh\n",
            b"<script>",
            b"\x89PNG",
            b"MZOTTO",
            b"OTT",
            b"",
        ]
        .map(|bytes| font("bad.ttf", bytes))
        .into();
        bad.extend(
            [
                "../bad.ttf",
                "/etc/bad.ttf",
                "C:\\bad.ttf",
                "a\\bad.ttf",
                "CON.ttf",
                "bad.exe",
                "bad.ttf.exe",
                "bad",
                "bad\u{202e}.ttf",
                "",
            ]
            .map(|name| font(name, b"OTTO, a font")),
        );
        let whole = encoded(b"OTTO, a font");
        bad.extend([
            format!("fontname: bad.ttf\n{whole}!\n"),
            format!("fontname: bad.ttf\n{whole}\nlower case\n"),
            format!("fontname: bad.ttf\n{whole}\u{e9}\n"),
            format!("fontname: bad.ttf\n!{whole}\n"),
            format!("{whole}\n"),
            "echo bad\n".into(),
        ]);
        for bad in bad {
            // A font that goes before it ends where it starts.
            let fonts = [&bad, &good, &bad].map(String::as_str);
            let fonts = if bad.starts_with("fontname:") {
                fonts.concat()
            } else {
                fonts[..2].concat()
            };
            assert_eq!(
                read(&with_fonts(&fonts)).replace("\n\n", "\n"),
                only_good.replace("\n\n", "\n"),
                "{bad}"
            );
            let alone = read(&with_fonts(&bad));
            assert!(
                !alone.contains("ont") && alone.contains("Dialogue:"),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_line_of_a_font_isnt_taken_for_a_section() {
        let data = encoded(b"OTTO, a font");
        for line in ["[AB]", "[]23", "[GRAPHIC]234", "[!\"#$]23"] {
            let text = with_fonts(&format!("fontname: a.ttf\n{data}\n{line}\n{data}\n"));
            assert_eq!(read(&text), text);
        }
    }

    /// libass has its own idea of where the fonts start and end.
    #[test]
    fn nothing_is_hidden_from_or_added_to_a_scripts_fonts() {
        let program = font("bad.ttf", b"MZ\x90\0");
        for header in [
            "[fonts] x",
            " \t[FONTS]",
            "\u{feff}[Fonts]",
            "[Fonts][Extra]",
        ] {
            let text = read(&format!("{ASS}{header}\n{program}"));
            assert!(!text.to_lowercase().contains("font"), "{header}");
        }
        let fonts = format!("[Fonts]\n{}", font("a.ttf", b"OTTO"));
        // It takes these for more of the font.
        for header in ["[Extra]", "[Graphics]", "[Aegisub Extradata]"] {
            let text = read(&format!("{ASS}{fonts}{header}\nDATA\n[Extra]\nDATA\n"));
            assert_eq!(text, format!("{ASS}{fonts}"));
        }
        for header in ["[Script Info]", "[v4 styles]", "[V4+ Styles] x", "[Events]"] {
            let text = format!("{ASS}{fonts}{header}\nkept\n[Extra]\nkept\n");
            assert_eq!(read(&text), text);
            assert_eq!(
                read(&text.replace(header, &format!("\u{feff} {header}"))),
                text
            );
        }
    }

    #[test]
    fn a_scripts_pictures_are_left_out() {
        let pictures = format!(
            "{ASS}\n[Graphics]\nfilename: b.png\n[!\"#$]\n{}\n[Extra]\nkept\n",
            "M".repeat(1 << 20)
        );
        let text = read(&pictures);
        assert!(text.contains("Dialogue:") && text.contains("kept"));
        for gone in ["Graphics", "MMMM", "png", "#$"] {
            assert!(!text.contains(gone), "{gone}");
        }
    }

    #[test]
    fn only_fonts_can_be_large() {
        let payload = |bytes: usize| {
            let mut font = b"OTTO".to_vec();
            font.resize(bytes, b'x');
            font
        };
        let large = font("a.ttf", &payload(20 << 20));
        let text = with_fonts(&large);
        assert_eq!(read(&text), text);

        let (_, data) = large.split_once('\n').unwrap();
        for hidden in [
            format!("{ASS}{}", &data[..1 << 20]),
            ASS.replace("[Events]", &format!("{}\n[Events]", &data[..1 << 20])),
            with_fonts(&font(&format!("{}.ttf", "a".repeat(1 << 20)), b"OTTO")),
        ] {
            let read = SubtitleText::read(hidden.as_bytes());
            assert_eq!(read, Err(Refused::NoCues));
        }
        let many = ASS.lines().last().unwrap();
        let many = format!(
            "{ASS}{}",
            format!("{many}\n").repeat((11 << 20) / many.len())
        );
        let too_large = font("a.ttf", &payload(MAX_BYTES / 4 * 3));
        for text in [many, with_fonts(&too_large)] {
            let read = SubtitleText::read(text.as_bytes());
            assert_eq!(read, Err(Refused::TooLarge));
        }
    }

    /// A font stays whatever's in it and however it's split into lines, and
    /// anything that starts as something else goes.
    #[tear_pbt::test]
    fn prop_fonts_stay_and_nothing_else_does() {
        use tear_pbt::prelude::*;
        let start = gens::constant_from([&b"OTTO"[..], b"\0\x01\0\0", b"wOF2", b"MZ", b""]);
        property(
            (start, gens::bytes_len(0..=300), gens::usize_range(1..=90)),
            |_cx, (start, rest, width)| {
                let is_font = ["OTTO", "\0\x01\0\0", "true", "typ1", "ttcf", "wOFF", "wOF2"];
                let bytes = [start, &rest].concat();
                let is_font = is_font
                    .iter()
                    .any(|font| bytes.starts_with(font.as_bytes()));
                let data = encoded(&bytes).replace('\n', "");
                let lines: Vec<_> = data.as_bytes().chunks(width).collect();
                let data = String::from_utf8(lines.join(&b'\n')).unwrap();
                let text = with_fonts(&format!("fontname: a.ttf\n{data}\n"));
                let read = SubtitleText::read(text.as_bytes()).unwrap();
                if is_font {
                    prop_assert!(read.as_str() == text);
                } else {
                    prop_assert!(!read.as_str().contains("ont"));
                }
                prop_assert!(read.as_str().contains("Dialogue:"));
            },
        )
        .check();
    }

    /// Whatever comes in, what comes out has nothing but text in it, and passes again.
    #[tear_pbt::test]
    fn prop_what_passes_is_clean() {
        use tear_pbt::prelude::*;
        let base = gens::constant_from([SRT, VTT, ASS, WITH_FONT]);
        property(
            (base, gens::bytes_len(0..=64), gens::usize_range(0..=2000)),
            |_cx, (base, junk, at)| {
                let mut bytes = base.as_bytes().to_vec();
                let at = at.min(bytes.len());
                bytes.splice(at..at, junk);
                if let Ok(text) = SubtitleText::read(&bytes) {
                    prop_assert!(
                        !text
                            .as_str()
                            .chars()
                            .any(|c| c.is_ascii_control() && c != '\n' && c != '\t')
                    );
                    let again = SubtitleText::read(text.as_str().as_bytes());
                    prop_assert!(again.is_ok_and(|again| again == text));
                }
            },
        )
        .check();
    }
}
