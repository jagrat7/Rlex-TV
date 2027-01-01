//! The one subtitle file wanted out of a ZIP. Nothing is unpacked to disk, so an
//! entry's name only helps to choose it, and reading stops at the size limit
//! whatever the archive says an entry's size is.

use std::io::{Cursor, Read as _};
use std::path::Path;

use anyhow::{Context as _, ensure};

use super::{EXTENSIONS, MAX_BYTES, SubtitleText};
use crate::library::parse_name;

/// A season's subtitles in a few languages come to less.
const MAX_ENTRIES: usize = 1000;
/// How many entries to try before giving up on an archive.
const MAX_TRIES: usize = 5;

pub(super) fn subtitle(zip: &[u8], episode: Option<(u32, u32)>) -> anyhow::Result<SubtitleText> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(zip)).context("The archive can't be read")?;
    ensure!(
        archive.len() <= MAX_ENTRIES,
        "The archive has too many files"
    );
    let mut names = Vec::new();
    for index in 0..archive.len() {
        // Encrypted or damaged ones can't be opened.
        let Ok(entry) = archive.by_index(index) else {
            continue;
        };
        let Ok(name) = entry.name().map(|name| name.replace('\\', "/")) else {
            continue;
        };
        let path = Path::new(&name);
        let ext = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default();
        if entry.is_file() && EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) {
            let parsed = parse_name(&path.file_stem().unwrap_or_default().to_string_lossy());
            let number = parsed.episode.map(|number| (parsed.season, number));
            names.push((index, number));
        }
    }
    if let Some((season, wanted)) = episode {
        let is_it = |number: &Option<(Option<u32>, u32)>| {
            number.is_some_and(|(s, e)| e == wanted && s.is_none_or(|s| s == season))
        };
        if names.iter().any(|(_, number)| is_it(number)) {
            names.retain(|(_, number)| is_it(number));
        } else {
            // One file that doesn't say is the episode asked for. Any other isn't.
            ensure!(
                matches!(names[..], [(_, None)]),
                "The archive doesn't have this episode"
            );
        }
    }
    let mut refused = anyhow::anyhow!("The archive has no subtitles");
    for (index, _) in names.into_iter().take(MAX_TRIES) {
        let mut bytes = Vec::new();
        let read = archive
            .by_index(index)?
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes);
        match read
            .map_err(anyhow::Error::from)
            .and_then(|_| Ok(SubtitleText::read(&bytes)?))
        {
            Ok(text) => return Ok(text),
            Err(err) => refused = err,
        }
    }
    Err(refused)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::io::Write as _;

    pub(crate) fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in files {
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zip.start_file(*name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn cue(text: &str) -> Vec<u8> {
        format!("1\n00:00:01,000 --> 00:00:02,000\n{text}\n").into_bytes()
    }

    #[test]
    fn takes_the_episode_asked_for_and_only_subtitles() {
        let (one, two) = (cue("one"), cue("two"));
        let pack = zip(&[
            ("setup.exe", b"MZ"),
            ("readme.txt", &one),
            ("Show.S01E01.srt", &one),
            ("../../Show.S01E02.srt", &two),
        ]);
        let got = |zip: &[u8], episode| subtitle(zip, episode).map(|text| text.as_str().to_owned());
        assert!(got(&pack, Some((1, 2))).unwrap().contains("two"));
        assert!(got(&pack, None).unwrap().contains("one"));
        assert!(got(&pack, Some((1, 3))).is_err());
        assert!(got(&zip(&[("unnamed.srt", &two)]), Some((1, 2))).is_ok());
        assert!(got(&zip(&[("setup.exe", b"MZ")]), None).is_err());
        assert!(got(b"PK\x03\x04 not really", None).is_err());
    }

    #[test]
    fn a_bomb_is_read_no_further_than_the_limit() {
        let bomb = zip(&[("film.srt", &vec![b'1'; MAX_BYTES * 3])]);
        assert!(bomb.len() < MAX_BYTES / 100);
        let err = subtitle(&bomb, None).unwrap_err();
        assert_eq!(err.downcast_ref(), Some(&super::super::Refused::TooLarge));
        // A file that isn't what it's named doesn't hide the one that is.
        let mixed = zip(&[("a.srt", b"MZ\x90"), ("b.srt", &cue("b"))]);
        assert!(subtitle(&mixed, None).is_ok());
    }
}
