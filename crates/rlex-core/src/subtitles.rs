//! Subtitles from outside the video: those packed with a P2P video, then those
//! online. Listing them is cheap. A file is only fetched once it's chosen, and it
//! only ever reaches a disk or mpv as checked text ([`SubtitleText`]).

mod archive;
pub mod online;
mod script;
mod text;

use std::collections::HashSet;
use std::path::Path;

pub use text::{EXTENSIONS, MAX_BYTES, Refused, SubtitleText};

use crate::tracks::{Track, TrackKind, language, language_word};

/// As many as the menu lists in one language, best first.
const PER_LANGUAGE: usize = 6;

/// One subtitle file there is for a video.
#[derive(Clone, Debug)]
pub struct Offer {
    pub lang: Option<String>,
    /// What tells it from others in its language, usually the release it's for.
    pub name: Option<String>,
    /// It also describes sounds.
    pub for_deaf: bool,
    pub origin: Origin,
}

#[derive(Clone, Debug)]
pub enum Origin {
    /// Came with the video, and is already here.
    Release(SubtitleText),
    /// A file to download, and the address of the source that listed it.
    Web { url: String, source: String },
    /// An archive on SubDL, which counts downloads, and the episode in it.
    SubDl {
        path: String,
        episode: Option<(u32, u32)>,
    },
    /// A file on OpenSubtitles, which counts downloads.
    OpenSubtitles { file: u64 },
}

impl Offer {
    pub fn came_with_the_video(&self) -> bool {
        matches!(self.origin, Origin::Release(_))
    }

    /// Whether fetching it uses up one of a day's downloads.
    fn is_metered(&self) -> bool {
        matches!(
            self.origin,
            Origin::SubDl { .. } | Origin::OpenSubtitles { .. }
        )
    }

    /// It as the track it would be, to name it and to match it with what the user
    /// chose before.
    pub fn track(&self, id: i64) -> Track {
        let says_so = |name: &str| words(name).any(is_for_deaf);
        let title = match &self.name {
            Some(name) if self.for_deaf && !says_so(name) => Some(format!("SDH · {name}")),
            None if self.for_deaf => Some("SDH".into()),
            name => name.clone(),
        };
        Track {
            id,
            kind: TrackKind::Sub,
            title,
            lang: self.lang.clone(),
            selected: false,
            forced: false,
        }
    }

    /// A subtitle file packed with the video called `video`. All it says about
    /// itself is its name, less what the video's says too.
    pub(crate) fn packed(path: &Path, video: &Path, text: SubtitleText) -> Self {
        let stem = |path: &Path| {
            path.file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        };
        let known: HashSet<String> = words(&stem(video)).map(str::to_lowercase).collect();
        let stem = stem(path);
        let mut rest: Vec<&str> = words(&stem)
            .filter(|word| !known.contains(&word.to_lowercase()))
            .filter(|word| !word.bytes().all(|b| b.is_ascii_digit()))
            .collect();
        // "hi" is Hindi too, but next to another language it's for the deaf.
        let lang = rest
            .iter()
            .rposition(|word| !is_for_deaf(word) && language_word(word).is_some())
            .or_else(|| rest.iter().rposition(|word| language_word(word).is_some()))
            .and_then(|at| language_word(rest.remove(at)));
        let for_deaf = rest.iter().any(|word| is_for_deaf(word));
        rest.retain(|word| !is_for_deaf(word));
        Self {
            lang: lang.map(|(code, _)| code.to_string()),
            name: (!rest.is_empty()).then(|| rest.join(" ")),
            for_deaf,
            origin: Origin::Release(text),
        }
    }
}

fn is_for_deaf(word: &str) -> bool {
    ["sdh", "cc", "hi"].contains(&word.to_lowercase().as_str())
}

fn words(name: &str) -> impl Iterator<Item = &str> {
    name.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

/// The subtitle files among `files` that belong to the video at `video`: all of
/// them when it's the only one, else those named after it or in a folder that is.
pub(crate) fn companions<'a>(
    video: &Path,
    only_video: bool,
    files: impl Iterator<Item = (usize, &'a Path)>,
) -> Vec<usize> {
    const MOST: usize = 40;
    let stem = video
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    let named_after = |name: &str| {
        name.strip_prefix(&stem)
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric()))
    };
    files
        .filter(|(_, path)| {
            only_video
                || path
                    .components()
                    .any(|part| named_after(&part.as_os_str().to_string_lossy().to_lowercase()))
        })
        .map(|(index, _)| index)
        .take(MOST)
        .collect()
}

/// Puts `offers` in the menu's order: `first` (a language's name) before the rest
/// by name, and in each language those most like `release`, the playing file's
/// name. Free ones go before those that count against a day's downloads.
pub fn ranked(mut offers: Vec<Offer>, first: &str, release: &str) -> Vec<Offer> {
    let playing: HashSet<String> = words(release).map(str::to_lowercase).collect();
    let shared = |offer: &Offer| {
        let name = offer.name.as_deref().unwrap_or_default();
        let name: HashSet<String> = words(name).map(str::to_lowercase).collect();
        name.intersection(&playing).count()
    };
    let named = |offer: &Offer| offer.lang.as_deref().map(language).unwrap_or_default();
    offers.sort_by_cached_key(|offer| {
        let lang = named(offer);
        (
            lang != first,
            lang,
            offer.is_metered(),
            std::cmp::Reverse(shared(offer)),
            offer.for_deaf,
        )
    });
    let mut last = (String::new(), 0);
    offers.retain(|offer| {
        let lang = named(offer);
        if lang != last.0 {
            last = (lang, 0);
        }
        last.1 += 1;
        last.1 <= PER_LANGUAGE
    });
    offers
}

/// The language the system is in, as a code.
pub fn system_language() -> String {
    // "C" and "POSIX" mean none was set.
    sys_locale::get_locale()
        .filter(|locale| {
            language_word(locale.split(['-', '_', '.']).next().unwrap_or_default()).is_some()
        })
        .unwrap_or_else(|| "en".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text() -> SubtitleText {
        SubtitleText::read(text::tests::SRT.as_bytes()).unwrap()
    }

    #[test]
    fn packed_files_are_named_by_what_the_video_doesnt_say() {
        let video = Path::new("Show/Show.S01E07.1080p.WEB.mkv");
        for (path, lang, name, for_deaf) in [
            (
                "Show/Show.S01E07.1080p.WEB.eng.srt",
                Some("en"),
                None,
                false,
            ),
            (
                "Show/Show.S01E07.1080p.WEB.en.sdh.srt",
                Some("en"),
                None,
                true,
            ),
            (
                "Show/Show.S01E07.1080p.WEB.en.hi.srt",
                Some("en"),
                None,
                true,
            ),
            ("Show/Show.S01E07.1080p.WEB.hi.srt", Some("hi"), None, false),
            ("Show/Show.S01E07.1080p.WEB.srt", None, None, false),
            ("Subs/2_English.srt", Some("en"), None, false),
            (
                "Subs/Brazilian.Portuguese.srt",
                Some("pt"),
                Some("Brazilian"),
                false,
            ),
            ("Subs/en.Forced.srt", Some("en"), Some("Forced"), false),
        ] {
            let offer = Offer::packed(Path::new(path), video, text());
            assert_eq!(
                (offer.lang.as_deref(), offer.name.as_deref(), offer.for_deaf),
                (lang, name, for_deaf),
                "{path}"
            );
        }
    }

    #[test]
    fn a_pack_keeps_each_episodes_subtitles_apart() {
        let files = [
            "Show/S01E01.mkv",
            "Show/S01E01.en.srt",
            "Show/S01E01b.en.srt",
            "Show/S01E10.en.srt",
            "Show/Subs/S01E01/2_English.srt",
            "Show/Subs/S01E02/2_English.srt",
        ];
        let subtitles = || (1..).zip(files[1..].iter().map(Path::new));
        assert_eq!(companions(Path::new(files[0]), false, subtitles()), [1, 4]);
        assert_eq!(companions(Path::new(files[0]), true, subtitles()).len(), 5);
    }

    #[test]
    fn the_users_language_and_the_same_release_come_first() {
        let web = |lang: &str, name: &str| Offer {
            lang: Some(lang.into()),
            name: Some(name.into()),
            for_deaf: false,
            origin: Origin::Web {
                url: name.into(),
                source: String::new(),
            },
        };
        let metered = Offer {
            origin: Origin::OpenSubtitles { file: 1 },
            ..web("fre", "Film.2010.1080p.BluRay-ABC")
        };
        let mut offers = vec![
            metered,
            web("ara", "Film.2010.DVDRip"),
            web("fre", "Film.2010.DVDRip"),
            web("fra", "Film.2010.1080p.BluRay-XYZ"),
        ];
        offers.extend((0..20).map(|n| web("dut", &n.to_string())));
        let ranked = ranked(offers, "French", "Film.2010.1080p.BluRay-XYZ.mkv");
        let order: Vec<_> = ranked
            .iter()
            .take(5)
            .map(|o| o.name.as_deref().unwrap())
            .collect();
        assert_eq!(
            order,
            [
                "Film.2010.1080p.BluRay-XYZ",
                "Film.2010.DVDRip",
                "Film.2010.1080p.BluRay-ABC",
                "Film.2010.DVDRip",
                "0"
            ]
        );
        assert_eq!(ranked.len(), 4 + PER_LANGUAGE);
    }
}
