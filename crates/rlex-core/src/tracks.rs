//! The audio and subtitles the user last chose, and which tracks of another
//! video match them. Track numbers differ between files, so a choice is kept
//! as what the track says about itself: its language, title and purpose.

use std::cmp::Reverse;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrackKind {
    Audio,
    Sub,
    #[serde(other)]
    Other,
}

/// An audio or subtitle track, as mpv lists it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: i64,
    #[serde(rename = "type")]
    pub kind: TrackKind,
    pub title: Option<String>,
    pub lang: Option<String>,
    #[serde(default)]
    pub selected: bool,
    /// Subtitles for only the parts in another language.
    #[serde(default)]
    pub forced: bool,
}

/// `None` means never chosen, which leaves the video's own default.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrackChoices {
    pub audio: Option<Wanted>,
    pub subtitles: Option<Subtitles>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Subtitles {
    Off,
    On(Wanted),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wanted {
    lang: Option<String>,
    title: Option<String>,
    forced: bool,
    /// The place among its kind, from 0. It only counts when neither track has a
    /// language or a title.
    place: usize,
}

impl TrackChoices {
    pub const FILE: &str = "tracks.json";

    /// Remembers track `id` of `tracks`, or that `kind` was turned off.
    pub fn choose(&mut self, tracks: &[Track], kind: TrackKind, id: Option<i64>) {
        let Some(id) = id else {
            if kind == TrackKind::Sub {
                self.subtitles = Some(Subtitles::Off);
            }
            return;
        };
        let mut of_kind = tracks.iter().filter(|t| t.kind == kind).enumerate();
        let Some((place, track)) = of_kind.find(|(_, t)| t.id == id) else {
            return;
        };
        let wanted = Wanted::of(track, place);
        match kind {
            TrackKind::Audio => self.audio = Some(wanted),
            TrackKind::Sub => self.subtitles = Some(Subtitles::On(wanted)),
            TrackKind::Other => {}
        }
    }

    /// What to switch `kind` to: a track, or `Some(None)` for off. `None` when
    /// nothing was chosen or no track matches, which leaves the video's default.
    pub fn pick(&self, tracks: &[Track], kind: TrackKind) -> Option<Option<i64>> {
        self.pick_with_default(tracks, kind, None)
    }

    /// Like [`Self::pick`], falling back to `default_language` when no
    /// remembered choice matches.
    pub fn pick_with_default(
        &self,
        tracks: &[Track],
        kind: TrackKind,
        default_language: Option<&str>,
    ) -> Option<Option<i64>> {
        let default_language = default_language.map(str::trim).filter(|l| !l.is_empty());
        match kind {
            TrackKind::Audio => {
                if let Some(wanted) = &self.audio
                    && let Some(id) = wanted.best(tracks, TrackKind::Audio)
                {
                    return Some(Some(id));
                }
                default_language
                    .and_then(|lang| Wanted::in_language(lang).best(tracks, TrackKind::Audio))
                    .map(Some)
            }
            TrackKind::Sub => match &self.subtitles {
                Some(Subtitles::Off) => tracks.iter().any(|t| t.kind == kind).then_some(None),
                Some(Subtitles::On(wanted)) => wanted.best(tracks, kind).map(Some),
                None => {
                    let lang = default_language?;
                    let sub_on = tracks
                        .iter()
                        .any(|t| t.kind == TrackKind::Sub && t.selected);
                    if sub_on || self.audio_is_foreign(tracks, lang) {
                        Wanted::in_language(lang)
                            .best(tracks, TrackKind::Sub)
                            .map(Some)
                    } else {
                        None
                    }
                }
            },
            TrackKind::Other => None,
        }
    }

    fn audio_is_foreign(&self, tracks: &[Track], default_language: &str) -> bool {
        let picked_id = self
            .pick_with_default(tracks, TrackKind::Audio, Some(default_language))
            .flatten();
        let audio = picked_id
            .and_then(|id| {
                tracks
                    .iter()
                    .find(|t| t.kind == TrackKind::Audio && t.id == id)
            })
            .or_else(|| {
                tracks
                    .iter()
                    .find(|t| t.kind == TrackKind::Audio && t.selected)
            })
            .or_else(|| tracks.iter().find(|t| t.kind == TrackKind::Audio));
        let Some(audio) = audio else {
            return false;
        };
        let Some(audio_lang) = Wanted::of(audio, 0).language() else {
            return false;
        };
        audio_lang != language(default_language)
    }

    /// The subtitles to get from somewhere else, as the video's `tracks` don't
    /// have what the user wants: what was last chosen, or else, for a video with
    /// none at all, any in `default`. `None` when they're off.
    pub fn missing_subtitles(&self, tracks: &[Track], default: &str) -> Option<Wanted> {
        self.missing_subtitles_with_default(tracks, None, default)
    }

    /// Like [`Self::missing_subtitles`], preferring the configured
    /// `default_language` (including when foreign audio lacks matching
    /// embedded subtitles) and falling back to `fallback` when unset.
    pub fn missing_subtitles_with_default(
        &self,
        tracks: &[Track],
        default_language: Option<&str>,
        fallback: &str,
    ) -> Option<Wanted> {
        let default_language = default_language.map(str::trim).filter(|l| !l.is_empty());
        match &self.subtitles {
            Some(Subtitles::Off) => None,
            Some(Subtitles::On(wanted)) if wanted.language().is_some() => wanted
                .best(tracks, TrackKind::Sub)
                .is_none()
                .then(|| wanted.clone()),
            _ => {
                let has_any_sub = tracks.iter().any(|t| t.kind == TrackKind::Sub);
                match default_language {
                    Some(lang) => {
                        let wanted = Wanted::in_language(lang);
                        let needs = !has_any_sub
                            || (self.audio_is_foreign(tracks, lang)
                                && wanted.best(tracks, TrackKind::Sub).is_none());
                        needs.then_some(wanted)
                    }
                    None => (!has_any_sub).then(|| Wanted::in_language(fallback)),
                }
            }
        }
    }

    /// The language to list subtitles in first.
    pub fn subtitle_language(&self, default: &str) -> String {
        match &self.subtitles {
            Some(Subtitles::On(wanted)) => wanted.language(),
            _ => None,
        }
        .unwrap_or_else(|| language(default))
    }
}

impl Wanted {
    pub fn in_language(lang: &str) -> Self {
        Self {
            lang: Some(lang.to_string()),
            ..Self::default()
        }
    }

    /// The `id` of the track of `kind` most like this, the first among equals.
    pub fn best(&self, tracks: &[Track], kind: TrackKind) -> Option<i64> {
        tracks
            .iter()
            .filter(|t| t.kind == kind)
            .enumerate()
            .map(|(place, track)| (track, Self::of(track, place)))
            .filter(|(_, offered)| self.accepts(offered))
            .min_by_key(|(track, offered)| Reverse((self.likeness(offered), track.selected)))
            .map(|(track, _)| track.id)
    }

    pub(crate) fn from_parts(
        lang: Option<String>,
        title: Option<String>,
        forced: bool,
        place: usize,
    ) -> Self {
        Self {
            lang,
            title,
            forced,
            place,
        }
    }

    pub(crate) fn lang(&self) -> Option<&str> {
        self.lang.as_deref()
    }

    pub(crate) fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub(crate) fn forced(&self) -> bool {
        self.forced
    }

    pub(crate) fn place(&self) -> usize {
        self.place
    }

    fn of(track: &Track, place: usize) -> Self {
        let text = |text: &Option<String>| {
            let text = text.as_deref()?.trim();
            (!text.is_empty()).then(|| text.to_string())
        };
        Self {
            lang: text(&track.lang).filter(|l| !l.eq_ignore_ascii_case("und")),
            title: text(&track.title),
            forced: track.forced,
            place,
        }
    }

    fn accepts(&self, offered: &Self) -> bool {
        let same = match (self.language(), offered.language()) {
            (Some(wanted), Some(offered)) => wanted == offered,
            (None, None) if self.title.is_none() && offered.title.is_none() => {
                self.place == offered.place
            }
            (None, None) => self.same_title(offered),
            _ => false,
        };
        same && self.is_forced() == offered.is_forced()
            && (self.is_commentary() || !offered.is_commentary())
    }

    fn likeness(&self, offered: &Self) -> impl Ord + use<> {
        (
            self.is_commentary() == offered.is_commentary(),
            self.region() == offered.region(),
            self.for_deaf() == offered.for_deaf(),
            self.same_title(offered),
        )
    }

    fn language(&self) -> Option<String> {
        if let Some(lang) = &self.lang {
            return Some(language(lang));
        }
        let mut named = LANGUAGES
            .iter()
            .filter(|(_, name)| self.says(&[&name.to_lowercase()]));
        match (named.next(), named.next()) {
            (Some((_, name)), None) => Some(name.to_string()),
            _ => None,
        }
    }

    fn region(&self) -> Option<String> {
        let (_, region) = self.lang.as_deref()?.split_once(['-', '_'])?;
        Some(region.to_lowercase())
    }

    fn same_title(&self, other: &Self) -> bool {
        let title = |w: &Self| w.title.as_deref().map(str::to_lowercase);
        title(self) == title(other)
    }

    fn is_forced(&self) -> bool {
        self.forced || self.says(&["forced", "signs", "songs"])
    }

    fn is_commentary(&self) -> bool {
        self.says(&["commentary", "descriptive", "description"])
    }

    fn for_deaf(&self) -> bool {
        self.says(&["sdh", "cc", "hearing"])
    }

    fn says(&self, words: &[&str]) -> bool {
        let title = self.title.as_deref().unwrap_or_default().to_lowercase();
        title
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| words.contains(&word))
    }
}

#[rustfmt::skip]
const LANGUAGES: [(&[&str], &str); 52] = [
    (&["en", "eng"], "English"), (&["es", "spa"], "Spanish"), (&["fr", "fre", "fra"], "French"),
    (&["de", "ger", "deu"], "German"), (&["it", "ita"], "Italian"), (&["pt", "por"], "Portuguese"),
    (&["nl", "dut", "nld"], "Dutch"), (&["sv", "swe"], "Swedish"), (&["da", "dan"], "Danish"),
    (&["no", "nor", "nb", "nob"], "Norwegian"), (&["fi", "fin"], "Finnish"), (&["pl", "pol"], "Polish"),
    (&["cs", "cze", "ces"], "Czech"), (&["hu", "hun"], "Hungarian"), (&["ro", "rum", "ron"], "Romanian"),
    (&["el", "gre", "ell"], "Greek"), (&["tr", "tur"], "Turkish"), (&["ru", "rus"], "Russian"),
    (&["uk", "ukr"], "Ukrainian"), (&["ar", "ara"], "Arabic"), (&["he", "heb"], "Hebrew"),
    (&["hi", "hin"], "Hindi"), (&["gu", "guj"], "Gujarati"), (&["ta", "tam"], "Tamil"),
    (&["te", "tel"], "Telugu"), (&["ja", "jpn"], "Japanese"), (&["ko", "kor"], "Korean"),
    (&["zh", "chi", "zho"], "Chinese"), (&["th", "tha"], "Thai"), (&["vi", "vie"], "Vietnamese"),
    (&["bg", "bul"], "Bulgarian"), (&["hr", "hrv"], "Croatian"), (&["sr", "srp"], "Serbian"),
    (&["sk", "slo", "slk"], "Slovak"), (&["sl", "slv"], "Slovenian"), (&["id", "ind"], "Indonesian"),
    (&["ms", "may", "msa"], "Malay"), (&["fa", "per", "fas"], "Persian"), (&["ca", "cat"], "Catalan"),
    (&["bn", "ben"], "Bengali"), (&["bs", "bos"], "Bosnian"), (&["mk", "mac", "mkd"], "Macedonian"),
    (&["et", "est"], "Estonian"), (&["lv", "lav"], "Latvian"), (&["lt", "lit"], "Lithuanian"),
    (&["sq", "alb", "sqi"], "Albanian"), (&["is", "ice", "isl"], "Icelandic"), (&["ur", "urd"], "Urdu"),
    (&["ml", "mal"], "Malayalam"), (&["eu", "baq", "eus"], "Basque"), (&["gl", "glg"], "Galician"),
    (&["ka", "geo", "kat"], "Georgian"),
];

/// Known languages as `(code, name)` sorted alphabetically by name.
pub fn language_choices() -> Vec<(&'static str, &'static str)> {
    let mut choices: Vec<_> = LANGUAGES
        .iter()
        .map(|(codes, name)| (codes[0], *name))
        .collect();
    choices.sort_unstable_by_key(|(_, name)| *name);
    choices
}

/// The code and name of the language one word of a file's name stands for, as in
/// `Film.en.srt` and `2_English.srt`.
pub fn language_word(word: &str) -> Option<(&'static str, &'static str)> {
    let word = word.to_lowercase();
    LANGUAGES
        .iter()
        .find(|(codes, name)| codes.contains(&word.as_str()) || name.to_lowercase() == word)
        .map(|(codes, name)| (codes[0], *name))
}

/// The two-letter code of a language by its name, as [`language`] gives it.
pub fn language_code(name: &str) -> Option<&'static str> {
    let (codes, _) = LANGUAGES.iter().find(|(_, known)| *known == name)?;
    Some(codes[0])
}

/// The language's name, the same for every code it goes by, or the code itself.
pub fn language(code: &str) -> String {
    let short = code.split(['-', '_']).next().unwrap_or(code).to_lowercase();
    LANGUAGES
        .iter()
        .find(|(codes, _)| codes.contains(&short.as_str()))
        .map_or_else(|| short.to_uppercase(), |(_, name)| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use TrackKind::{Audio, Sub};

    fn track(kind: TrackKind, lang: &str, title: &str) -> Track {
        let text = |text: &str| (!text.is_empty()).then(|| text.to_string());
        Track {
            id: 0,
            kind,
            title: text(title),
            lang: text(lang),
            selected: false,
            forced: false,
        }
    }

    /// Numbered from 1 within each kind, as mpv does.
    fn video(tracks: &[Track]) -> Vec<Track> {
        let mut last = [0, 0];
        let number = |t: &Track| {
            let last = &mut last[usize::from(t.kind == Sub)];
            *last += 1;
            Track {
                id: *last,
                ..t.clone()
            }
        };
        tracks.iter().map(number).collect()
    }

    fn picked(chosen: &Track, offered: &[Track]) -> Option<Track> {
        let mut choices = TrackChoices::default();
        choices.choose(&video(std::slice::from_ref(chosen)), chosen.kind, Some(1));
        let saved = serde_json::to_vec(&choices).unwrap();
        let choices: TrackChoices = serde_json::from_slice(&saved).unwrap();
        let tracks = video(offered);
        let id = choices.pick(&tracks, chosen.kind)??;
        let at = tracks
            .iter()
            .position(|t| t.kind == chosen.kind && t.id == id);
        Some(offered[at.unwrap()].clone())
    }

    #[test]
    fn finds_the_same_track_in_every_order() {
        for kind in [Audio, Sub] {
            let tracks = [
                track(kind, "eng", "Surround"),
                track(kind, "eng", "Commentary"),
                track(kind, "eng", "SDH"),
                track(kind, "eng", "Forced"),
                track(kind, "jpn", ""),
                track(kind, "pt-BR", ""),
                track(kind, "pt-PT", ""),
            ];
            for turn in 0..tracks.len() {
                for backwards in [false, true] {
                    let mut offered = tracks.clone();
                    offered.rotate_left(turn);
                    if backwards {
                        offered.reverse();
                    }
                    for chosen in &tracks {
                        assert_eq!(picked(chosen, &offered).as_ref(), Some(chosen));
                    }
                }
            }
        }
    }

    #[test]
    fn a_language_goes_by_several_codes_and_names() {
        let chosen = track(Audio, "eng", "Surround 5.1");
        for same in [
            track(Audio, "en", ""),
            track(Audio, "en-US", "Stereo"),
            track(Audio, "", "English 2.0"),
            track(Audio, "und", "English"),
        ] {
            let offered = [track(Audio, "jpn", "Surround 5.1"), same.clone()];
            assert_eq!(picked(&chosen, &offered), Some(same));
        }
        let mixed = track(Audio, "", "French and English");
        assert_eq!(picked(&chosen, &[mixed]), None);
    }

    #[test]
    fn leaves_the_default_when_no_track_fits() {
        let forced = |lang| Track {
            forced: true,
            ..track(Sub, lang, "")
        };
        for (chosen, offered) in [
            (track(Audio, "eng", ""), track(Audio, "fre", "")),
            (track(Audio, "eng", ""), track(Audio, "", "")),
            (track(Audio, "eng", ""), track(Audio, "eng", "Commentary")),
            (track(Sub, "eng", ""), forced("eng")),
            (forced("eng"), track(Sub, "eng", "")),
            (track(Sub, "eng", ""), track(Audio, "eng", "")),
        ] {
            assert_eq!(picked(&chosen, &[offered]), None);
        }
        let main = track(Audio, "eng", "");
        assert_eq!(
            picked(
                &track(Audio, "eng", "Commentary"),
                std::slice::from_ref(&main)
            ),
            Some(main)
        );
    }

    #[test]
    fn tracks_that_say_nothing_go_by_their_place() {
        let blank = track(Audio, "", "");
        let mut choices = TrackChoices::default();
        choices.choose(&video(&[blank.clone(), blank.clone()]), Audio, Some(2));
        let two = video(&[blank.clone(), blank.clone()]);
        assert_eq!(choices.pick(&two, Audio), Some(Some(2)));
        let tagged = video(&[blank.clone(), track(Audio, "fre", "")]);
        assert_eq!(choices.pick(&tagged, Audio), None);
        assert_eq!(choices.pick(&video(&[blank]), Audio), None);
    }

    #[test]
    fn keeps_the_default_among_equals_and_when_nothing_was_chosen() {
        let mut tracks = video(&[track(Audio, "eng", ""), track(Audio, "eng", "")]);
        tracks[1].selected = true;
        let mut choices = TrackChoices::default();
        assert_eq!(choices.pick(&tracks, Audio), None);
        assert_eq!(choices.pick(&tracks, Sub), None);
        choices.choose(&tracks, Audio, Some(1));
        assert_eq!(choices.pick(&tracks, Audio), Some(Some(2)));
    }

    #[test]
    fn subtitles_are_missing_when_the_video_has_none_that_fit() {
        let (english, french) = (track(Sub, "eng", ""), track(Sub, "fre", ""));
        let mut choices = TrackChoices::default();
        let none = video(&[track(Audio, "eng", "")]);
        // Never chosen: only a video with no subtitles at all.
        let missing = choices.missing_subtitles(&none, "de-DE").unwrap();
        assert_eq!(missing.language().as_deref(), Some("German"));
        assert_eq!(choices.subtitle_language("de-DE"), "German");
        assert_eq!(
            choices.missing_subtitles(&video(std::slice::from_ref(&french)), "de"),
            None
        );

        choices.choose(&video(std::slice::from_ref(&english)), Sub, Some(1));
        let only_french = video(std::slice::from_ref(&french));
        let missing = choices.missing_subtitles(&only_french, "de").unwrap();
        assert_eq!(missing.language().as_deref(), Some("English"));
        assert_eq!(
            missing.best(&video(&[french, english.clone()]), Sub),
            Some(2)
        );
        assert_eq!(choices.missing_subtitles(&video(&[english]), "de"), None);

        choices.choose(&none, Sub, None);
        assert_eq!(choices.missing_subtitles(&none, "de"), None);
    }

    #[test]
    fn off_is_a_choice_of_its_own() {
        let mut choices = TrackChoices::default();
        let tracks = video(&[track(Audio, "eng", ""), track(Sub, "eng", "")]);
        choices.choose(&tracks, Audio, Some(1));
        choices.choose(&tracks, Sub, None);
        let saved = serde_json::to_vec(&choices).unwrap();
        let choices: TrackChoices = serde_json::from_slice(&saved).unwrap();
        assert_eq!(choices.pick(&tracks, Sub), Some(None));
        assert_eq!(choices.pick(&tracks, Audio), Some(Some(1)));
        assert_eq!(choices.pick(&tracks[..1], Sub), None);
    }

    #[tear_pbt::test]
    fn prop_language_code_normalizes_case_and_region() {
        use tear_pbt::prelude::*;

        let code = gens::one_of([
            gens::constant_from([
                "en", "eng", "ja", "jpn", "fr", "fre", "fra", "pt", "por", "zh", "chi", "zho",
            ])
            .map(str::to_string),
            gens::ascii_printable()
                .min_len(2)
                .max_len(4)
                .filter(|s| !s.contains(['-', '_'])),
        ]);
        let region = gens::alphanumeric().min_len(1).max_len(4);
        let sep = gens::constant_from(['-', '_']);
        let upper = gens::bool();

        property(
            (code, region, sep, upper),
            |_cx, (code, region, sep, upper)| {
                let base = language(&code);
                let decorated = if upper {
                    format!("{}{sep}{}", code.to_uppercase(), region.to_uppercase())
                } else {
                    format!("{}{sep}{}", code.to_lowercase(), region.to_lowercase())
                };
                prop_assert_eq!(language(&decorated), base);
            },
        )
        .check();
    }

    #[tear_pbt::test]
    fn prop_track_choice_survives_reorder_roundtrip_and_respects_flags() {
        use tear_pbt::prelude::*;

        let lang = gens::constant_from(["", "en", "eng", "en-US", "jpn", "fre", "pt-BR", "pt-PT"]);
        let title = gens::constant_from(["", "Main", "Commentary", "SDH", "Forced", "English 5.1"]);
        let track_spec = gens::tuple((gens::bool(), lang, title, gens::bool()));
        let specs = gens::unique_vec(track_spec, 1..=7);
        let pick_idx = gens::usize_range(0..=15);
        let rotate = gens::usize_range(0..=15);
        let reverse = gens::bool();

        property(
            (specs, pick_idx, rotate, reverse),
            |cx, (specs, pick_idx, rotate, reverse)| {
                let mut raw: Vec<Track> = specs
                    .iter()
                    .map(|&(is_sub, l, t, forced)| Track {
                        forced,
                        ..track(if is_sub { Sub } else { Audio }, l, t)
                    })
                    .collect();
                let chosen_i = pick_idx % raw.len();
                let chosen_kind = raw[chosen_i].kind;
                let chosen = raw[chosen_i].clone();

                let initial = video(&raw);
                let chosen_id = initial[chosen_i].id;
                let mut choices = TrackChoices::default();
                choices.choose(&initial, chosen_kind, Some(chosen_id));

                let saved = serde_json::to_vec(&choices).unwrap();
                let restored: TrackChoices = serde_json::from_slice(&saved).unwrap();
                prop_assert_eq!(restored, choices);

                let shift = rotate % raw.len();
                raw.rotate_left(shift);
                if reverse {
                    raw.reverse();
                }
                let reordered = video(&raw);
                let picked_id = restored.pick(&reordered, chosen_kind);
                cx.collect(if chosen_kind == Audio { "audio" } else { "sub" });

                let chosen_wanted = Wanted::of(&chosen, 0);
                if chosen_wanted.language().is_some() || chosen_wanted.title.is_some() {
                    let id = picked_id.flatten();
                    prop_assert!(id.is_some(), "expected a match for {chosen:?}");
                    let picked = reordered
                        .iter()
                        .find(|t| t.kind == chosen_kind && Some(t.id) == id)
                        .unwrap();
                    let picked_wanted = Wanted::of(picked, 0);
                    prop_assert_eq!(picked_wanted.is_forced(), chosen_wanted.is_forced());
                    if !chosen_wanted.is_commentary() {
                        prop_assert!(!picked_wanted.is_commentary());
                    }
                }

                let mut off = TrackChoices::default();
                off.choose(&reordered, Sub, None);
                let has_sub = reordered.iter().any(|t| t.kind == Sub);
                prop_assert_eq!(off.pick(&reordered, Sub), has_sub.then_some(None));
            },
        )
        .check();
    }
}
