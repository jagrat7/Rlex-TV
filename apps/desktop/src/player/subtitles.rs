//! Subtitles the video doesn't have itself: those that came with a P2P one, and
//! those online.
//!
//! Once the video has opened and its tracks are known, the best ones are added
//! if it has none the user wants. The track menu lists the rest. Online ones are
//! looked for at most once for a video, and only when something needs them.

use std::collections::HashSet;

use futures::future::BoxFuture;
use rune::Tx;

use super::{Choice, Screen};
use crate::app::App;
use rlex_core::subtitles::online::Search;
use rlex_core::subtitles::{Offer, system_language};
use rlex_player::{Track, TrackKind};

/// How many that turn out not to be subtitles to try before leaving it.
const MOST_TRIES: usize = 3;

/// The subtitles that came with a video, once they're here.
pub(super) type Packed = BoxFuture<'static, Vec<Offer>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Online {
    /// Turned off, or there's nobody to ask about this video.
    Unavailable,
    Unasked,
    Looking,
    Found,
    Failed,
}

pub(super) struct Finder {
    /// Which playback this is, as answers can come after it's closed.
    id: u64,
    release: String,
    waiting_for_packed: bool,
    pub online: Online,
    offers: Vec<Offer>,
    /// Each offer as the track it would be, its place for an id.
    tracks: Vec<Track>,
    added: HashSet<usize>,
    refused: HashSet<usize>,
    pub fetching: Option<usize>,
    /// Nothing more is added without being asked for.
    settled: bool,
}

impl Finder {
    fn extend(&mut self, offers: Vec<Offer>) {
        for offer in offers {
            self.tracks.push(offer.track(self.tracks.len() as i64));
            self.offers.push(offer);
        }
    }

    /// Those not added yet: what came with the video, or what's online.
    pub fn listed(&self, packed: bool) -> impl Iterator<Item = usize> {
        let fits = move |at: &usize| {
            !self.added.contains(at) && self.offers[*at].came_with_the_video() == packed
        };
        (0..self.offers.len()).filter(fits)
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// Whether there's anything to show, or to wait for, in the menu.
    pub fn has_any(&self) -> bool {
        self.online != Online::Unavailable || !self.offers.is_empty()
    }

    /// The user chose something else meanwhile.
    pub fn leave_it(&mut self) {
        self.settled = true;
        self.fetching = None;
    }
}

enum Next {
    Nothing,
    LookOnline,
    Add(usize),
}

impl App {
    /// Starts looking for subtitles for the video that just opened. `release` is
    /// its file's name.
    pub(super) fn start_subtitles(&mut self, release: String, packed: Option<Packed>) {
        let id = self.next_id();
        let Some(screen) = &mut self.player else {
            return;
        };
        let item = &screen.item;
        let available = self
            .catalog
            .has_subtitles(&self.prefs, &item.kind, &item.video_id);
        screen.subtitles = Some(Finder {
            id,
            release,
            waiting_for_packed: packed.is_some(),
            online: if available {
                Online::Unasked
            } else {
                Online::Unavailable
            },
            offers: Vec::new(),
            tracks: Vec::new(),
            added: HashSet::new(),
            refused: HashSet::new(),
            fetching: None,
            settled: false,
        });
        if let Some(packed) = packed {
            self.bg.run(packed, move |s, offers, _| {
                if let Some(finder) = s.finder(id) {
                    finder.waiting_for_packed = false;
                    finder.extend(offers);
                    s.add_missing_subtitles();
                }
            });
        }
        self.add_missing_subtitles();
    }

    fn finder(&mut self, id: u64) -> Option<&mut Finder> {
        let finder = self.player.as_mut()?.subtitles.as_mut()?;
        (finder.id == id).then_some(finder)
    }

    /// Adds the best subtitles there are if the video lacks the user's, or takes
    /// the next step towards it.
    pub(super) fn add_missing_subtitles(&mut self) {
        match self.next_step() {
            Next::Nothing => {}
            Next::LookOnline => self.look_online(),
            Next::Add(at) => self.take_offer(at, false),
        }
    }

    fn next_step(&mut self) -> Next {
        let chosen = self.history.tracks();
        let Some(Screen {
            subtitles: Some(finder),
            status,
            by_hand,
            ..
        }) = &mut self.player
        else {
            return Next::Nothing;
        };
        // mpv lists the tracks before it knows the picture's size.
        let opened = !status.loading && status.video.is_some();
        let busy = finder.waiting_for_packed || finder.fetching.is_some();
        if finder.settled || !opened || busy {
            return Next::Nothing;
        }
        let default_language = self.prefs.settings().default_language.as_deref();
        let fallback = system_language();
        let wanted = chosen
            .missing_subtitles_with_default(&status.tracks, default_language, &fallback)
            .filter(|_| !by_hand.contains(&TrackKind::Sub) && finder.refused.len() < MOST_TRIES);
        let Some(wanted) = wanted else {
            finder.settled = true;
            return Next::Nothing;
        };
        for packed in [true, false] {
            let left = finder
                .listed(packed)
                .filter(|at| !finder.refused.contains(at));
            let tracks: Vec<Track> = left.map(|at| finder.tracks[at].clone()).collect();
            if let Some(id) = wanted.best(&tracks, TrackKind::Sub) {
                return Next::Add(id as usize);
            }
            // `Film.srt` next to `Film.mkv` doesn't say, but is better than none.
            if let [only] = &tracks[..]
                && packed
                && only.lang.is_none()
                && chosen.subtitles.is_none()
            {
                return Next::Add(only.id as usize);
            }
        }
        match finder.online {
            Online::Unasked => return Next::LookOnline,
            Online::Looking => {}
            Online::Found | Online::Failed | Online::Unavailable => finder.settled = true,
        }
        Next::Nothing
    }

    /// Lists what's online, unless that's been done.
    pub(super) fn look_online(&mut self) {
        let default = self
            .prefs
            .settings()
            .default_language
            .clone()
            .unwrap_or_else(system_language);
        let language = self.history.tracks().subtitle_language(&default);
        let Some(Screen {
            subtitles: Some(finder),
            item,
            ..
        }) = &mut self.player
        else {
            return;
        };
        if !matches!(finder.online, Online::Unasked | Online::Failed) {
            return;
        }
        finder.online = Online::Looking;
        let id = finder.id;
        let search = Search {
            kind: item.kind.clone(),
            video_id: item.video_id.clone(),
            release: finder.release.clone(),
            language,
        };
        let found = self.catalog.find_subtitles(&self.prefs, search);
        self.bg.run(found, move |s, found, _| {
            let Some(finder) = s.finder(id) else {
                return;
            };
            match found {
                Ok(offers) => {
                    finder.online = Online::Found;
                    finder.extend(offers);
                }
                Err(_) => finder.online = Online::Failed,
            }
            s.add_missing_subtitles();
        });
    }

    /// Fetches one of the listed subtitles and switches to it. `by_hand` when the
    /// user picked it, who's then told if it doesn't work.
    pub(super) fn take_offer(&mut self, at: usize, by_hand: bool) {
        let Some(finder) = self.player.as_mut().and_then(|s| s.subtitles.as_mut()) else {
            return;
        };
        let Some(offer) = finder.offers.get(at).cloned() else {
            return;
        };
        finder.fetching = Some(at);
        let id = finder.id;
        let text = self.catalog.fetch_subtitle(&self.prefs, offer);
        self.bg.run(text, move |s, text, _: &mut Tx| {
            // Something else may have been picked since.
            let Some(finder) = s.finder(id).filter(|f| f.fetching == Some(at)) else {
                return;
            };
            finder.fetching = None;
            match text {
                Ok(text) => {
                    finder.added.insert(at);
                    finder.settled = true;
                    let track = finder.tracks[at].clone();
                    let Some(screen) = &mut s.player else {
                        return;
                    };
                    if screen.menu_at == Some(Choice::Offer(at)) {
                        screen.menu_at = None;
                    }
                    let (title, lang) = (track.title.as_deref(), track.lang.as_deref());
                    screen.player.add_subtitles(&text, title, lang);
                }
                Err(err) if by_hand => s.toast_error(format!("Couldn't get subtitles: {err:#}")),
                Err(err) => {
                    log::warn!("subtitles: {err:#}");
                    finder.refused.insert(at);
                    s.add_missing_subtitles();
                }
            }
        });
    }
}
