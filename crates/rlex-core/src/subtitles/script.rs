//! The files an ASS script carries as text: fonts, which stay if that's what they
//! are, and pictures, which nothing shows.
//!
//! What's checked has to be what libass reads, so sections begin where it has
//! them begin, and no line that's kept has anything around it that was skipped.

use crate::media_verify;

/// How a font's first bytes start: TrueType, OpenType, Apple's two, a collection
/// and the web's two. No program, archive, page or script starts like that.
const FONT_STARTS: [&[u8; 4]; 7] = [
    b"\0\x01\0\0",
    b"OTTO",
    b"true",
    b"typ1",
    b"ttcf",
    b"wOFF",
    b"wOF2",
];

enum Section {
    Fonts,
    Graphics,
    /// One libass reads, which ends the fonts.
    Known,
    /// One it doesn't. After fonts, it takes this for more of the last one.
    Unknown,
}

/// `text` without its `[Graphics]` and whatever in its `[Fonts]` isn't a font,
/// and how many of its bytes are fonts.
pub(super) fn with_only_fonts(text: &str) -> (String, usize) {
    let lines: Vec<&str> = text.lines().collect();
    let mut kept = String::with_capacity(text.len());
    let (mut font_bytes, mut after_fonts) = (0, false);
    for lines in lines.chunk_by(|_, next| section(next).is_none()) {
        match section(lines[0]) {
            Some(Section::Graphics) => continue,
            Some(Section::Unknown) if after_fonts => continue,
            Some(Section::Fonts) => {
                let fonts = lines[1..].chunk_by(|_, next| font_name(next).is_none());
                let mut header = Some(lines[0]);
                for (font, bytes) in fonts.filter_map(|font| Some((font, size_of_font(font)?))) {
                    for line in header.take().iter().chain(font) {
                        push(&mut kept, bare(line));
                    }
                    font_bytes += bytes;
                    after_fonts = true;
                }
                continue;
            }
            Some(Section::Known) => after_fonts = false,
            Some(Section::Unknown) | None => {}
        }
        push(&mut kept, bare(lines[0]));
        for line in &lines[1..] {
            push(&mut kept, line);
        }
    }
    (kept, font_bytes)
}

fn push(text: &mut String, line: &str) {
    text.push_str(line);
    text.push('\n');
}

/// `line` without what libass skips around it, which can be a byte order mark.
fn bare(line: &str) -> &str {
    line.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// The section that starts at `line`.
fn section(line: &str) -> Option<Section> {
    let line = bare(line);
    // libass doesn't look at what's after the name.
    let is = |name: &str| {
        let start = line.as_bytes().get(..name.len());
        start.is_some_and(|start| start.eq_ignore_ascii_case(name.as_bytes()))
    };
    if is("[Fonts]") {
        return Some(Section::Fonts);
    }
    if is("[Graphics]") {
        return Some(Section::Graphics);
    }
    if ["[Script Info]", "[V4 Styles]", "[V4+ Styles]", "[Events]"]
        .into_iter()
        .any(is)
    {
        return Some(Section::Known);
    }
    let name = line.strip_prefix('[')?.strip_suffix(']')?;
    let is_name = name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'+'));
    // Encoded data can have brackets around it too.
    (is_name && !line.bytes().all(is_encoded)).then_some(Section::Unknown)
}

fn font_name(line: &str) -> Option<&str> {
    let name = bare(line).strip_prefix("fontname:")?;
    Some(name.trim_start_matches([' ', '\t']))
}

/// How many bytes the data of a font takes up, if the lines from its name on are
/// a font.
fn size_of_font(lines: &[&str]) -> Option<usize> {
    let (name, data) = lines.split_first()?;
    media_verify::validate_font_name(font_name(name)?).ok()?;
    let data = || data.iter().map(|line| bare(line));
    let encoded = || data().flat_map(str::bytes);
    // libass refuses a font with one character over, which doesn't make a byte.
    let whole = encoded().count() % 4 != 1 && encoded().all(is_encoded);
    if !whole || !FONT_STARTS.contains(&&first_bytes(encoded())?) {
        return None;
    }
    let with_line_end = |line: &str| line.len() + usize::from(!line.is_empty());
    Some(data().map(with_line_end).sum())
}

/// Whether it's one of the 64 characters files are written in. Small letters and
/// spaces aren't.
fn is_encoded(b: u8) -> bool {
    (b'!'..=b'`').contains(&b)
}

/// The first four bytes of a file. Each character is six bits, from `!` on.
fn first_bytes(mut encoded: impl Iterator<Item = u8>) -> Option<[u8; 4]> {
    let bits = (0..6).try_fold(0, |bits, _| {
        Some(bits << 6 | u64::from(encoded.next()?.wrapping_sub(b'!') & 63))
    })?;
    Some(((bits >> 4) as u32).to_be_bytes())
}
