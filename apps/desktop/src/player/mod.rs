//! The player: the video over the whole window, or the whole screen, with
//! controls that show while the mouse moves and go when it rests.
//!
//! Full screen is the window's own native state. It belongs to the app rather
//! than the player, so pausing, changing focus, closing or finishing a video
//! each do only what they are meant to do.

pub mod play;
pub mod start;
mod subtitles;
mod view;

pub use view::view;

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rune::{Key, KeyEvent, Tx};

use crate::app::App;
use crate::awake::Awake;
use rlex_core::tracks::{TrackChoices, language};
use rlex_core::watch::PlayItem;
use rlex_player::picture::{Hdr, Pictures, Shows};
use rlex_player::{Player, Status, Track, TrackKind, VideoInfo};

const CONTROLS_LINGER_SECS: f64 = 3.0;
const SAVE_EVERY_SECS: f64 = 5.0;
const SKIP_SECS: f64 = 10.0;
const DRAG_SEEK_EVERY_SECS: f64 = 0.1;
const DRAG_SEEK_STEP: f32 = 0.005;
const SPINNER_DELAY_SECS: f64 = 0.2;
const LARGE_ICON_INSET: f32 = 12.0;

pub struct Screen {
    pub(crate) player: Arc<Player>,
    pub(crate) cache_pin: Option<(String, bool)>,
    item: PlayItem,
    is_local: bool,
    status: Status,
    quality: Option<Quality>,
    /// The tracks last matched against what the user chose before.
    matched: Vec<Track>,
    by_hand: Vec<TrackKind>,
    controls: bool,
    menu: bool,
    menu_at: Option<Choice>,
    /// `None` until the video's file is known, and in tests.
    subtitles: Option<subtitles::Finder>,
    drag_seek: Option<f32>,
    drag_from: Option<f32>,
    drag_sent: Option<(f32, f64)>,
    landing: Option<Landing>,
    loading_since: Option<f64>,
    show_loading: bool,
    hide_at: Option<f64>,
    saved: f64,
}

/// Where the seek bar was let go. It's shown there until mpv gets there, or,
/// since mpv doesn't report a seek the stream refuses, for a second.
#[derive(Clone, Copy)]
struct Landing {
    at: f32,
    serial: u64,
    until: Option<f64>,
}

/// What the quality pill says, made when the video or its colours change
/// rather than each time the controls are drawn.
struct Quality {
    video: VideoInfo,
    hdr: Option<Hdr>,
    label: Rc<str>,
    details: String,
}

impl Quality {
    fn of(status: &Status) -> Option<Self> {
        let (video, hdr) = (status.video.clone()?, status.hdr);
        Some(Self {
            label: video.label(hdr).into(),
            details: video.details(hdr),
            video,
            hdr,
        })
    }

    fn is_for(&self, status: &Status) -> bool {
        status.video.as_ref() == Some(&self.video) && status.hdr == self.hdr
    }
}

impl Screen {
    /// Takes the player's status, and what follows from it.
    fn take_status(&mut self) {
        self.status = self.player.status();
        if !self
            .quality
            .as_ref()
            .is_some_and(|quality| quality.is_for(&self.status))
        {
            self.quality = Quality::of(&self.status);
        }
        if self
            .landing
            .is_some_and(|landing| self.status.settled >= landing.serial)
        {
            self.landing = None;
        }
    }

    /// Whether the video is where the user means to be, rather than previewing
    /// a drag or on its way somewhere.
    fn at_rest(&self) -> bool {
        self.drag_seek.is_none() && self.landing.is_none()
    }

    fn highlighted(&self) -> Option<Choice> {
        self.menu_at.filter(|at| self.choices().contains(at))
    }

    /// Whether the track menu has anything in it.
    fn has_choices(&self) -> bool {
        let count = |kind| self.status.tracks.iter().filter(|t| t.kind == kind).count();
        count(TrackKind::Audio) > 1 || self.lists_subtitles()
    }

    fn lists_subtitles(&self) -> bool {
        self.status.tracks.iter().any(|t| t.kind == TrackKind::Sub)
            || self
                .subtitles
                .as_ref()
                .is_some_and(|finder| finder.has_any())
    }

    /// Everything the track menu lists, in its order.
    fn choices(&self) -> Vec<Choice> {
        let of_kind = |kind| {
            let ids = self.status.tracks.iter().filter(move |t| t.kind == kind);
            ids.map(move |t| Choice::Track(kind, Some(t.id)))
        };
        let mut all: Vec<_> = of_kind(TrackKind::Audio).collect();
        if self.lists_subtitles() {
            all.push(Choice::Track(TrackKind::Sub, None));
            all.extend(of_kind(TrackKind::Sub));
        }
        if let Some(finder) = &self.subtitles {
            let listed = finder.listed(true).chain(finder.listed(false));
            all.extend(listed.map(Choice::Offer));
        }
        all
    }

    fn choice_name(&self, choice: Choice) -> String {
        match (choice, &self.subtitles) {
            (Choice::Track(kind, id), _) => choice_name(&self.status.tracks, kind, id),
            (Choice::Offer(at), Some(finder)) => {
                choice_name(finder.tracks(), TrackKind::Sub, Some(at as i64))
            }
            (Choice::Offer(_), None) => String::new(),
        }
    }

    fn seek_fraction(&self) -> f32 {
        let played = if self.status.duration > 0.0 {
            (self.status.position / self.status.duration) as f32
        } else {
            0.0
        };
        self.drag_seek
            .or(self.landing.map(|landing| landing.at))
            .unwrap_or(played)
            .clamp(0.0, 1.0)
    }

    #[cfg(test)]
    pub(crate) fn landing_serial(&self) -> Option<u64> {
        self.landing.map(|landing| landing.serial)
    }

    /// Switches to the tracks the user chose before (or the default language),
    /// each time the video lists new ones, except those picked by hand for this
    /// video.
    fn follow_choices(&mut self, chosen: &TrackChoices, default_language: Option<&str>) {
        let mut listed = self.status.tracks.clone();
        listed.iter_mut().for_each(|t| t.selected = false);
        if listed == self.matched {
            return;
        }
        self.matched = listed;
        for kind in [TrackKind::Audio, TrackKind::Sub] {
            let tracks = &self.status.tracks;
            let Some(id) = chosen
                .pick_with_default(tracks, kind, default_language)
                .filter(|_| !self.by_hand.contains(&kind))
            else {
                continue;
            };
            let on = tracks
                .iter()
                .any(|t| t.kind == kind && t.selected && Some(t.id) == id);
            if !on {
                self.player.select(kind, id);
            }
        }
    }
}

/// A row of the track menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// One of the video's tracks, or `None` for subtitles off.
    Track(TrackKind, Option<i64>),
    /// Subtitles that aren't in the video yet, by their place in the finder's list.
    Offer(usize),
}

impl Choice {
    fn key(self) -> String {
        match self {
            Self::Track(kind, id) => format!("track-{kind:?}-{id:?}"),
            Self::Offer(at) => format!("offer-{at}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cmd {
    Close,
    Pin,
    Toggle,
    Skip(f64),
    DragSeek(Option<f32>),
    SeekTo(f32),
    Volume(f64),
    Mute,
    Menu,
    MenuMove(isize),
    Select(Choice),
    FullScreen,
    Moved,
}

impl Shows for App {
    fn pictures(&self) -> Option<Arc<Pictures>> {
        let screen = self.player.as_ref()?;
        Some(screen.player.pictures().clone())
    }
}

impl App {
    pub fn show_player(&mut self, player: Player, item: PlayItem, tx: &mut Tx) {
        let status = player.status();
        player.raise_subtitles(true);
        let is_local = player.is_local();
        // Each decoded picture has the window draw again.
        let bg = self.bg.clone();
        player
            .pictures()
            .bell()
            .set_waker(Arc::new(move || bg.wake()));
        self.player = Some(Screen {
            saved: status.position,
            is_local,
            player: Arc::new(player),
            cache_pin: None,
            item,
            quality: Quality::of(&status),
            status,
            matched: Vec::new(),
            by_hand: Vec::new(),
            controls: true,
            menu: false,
            menu_at: None,
            subtitles: None,
            drag_seek: None,
            drag_from: None,
            drag_sent: None,
            landing: None,
            loading_since: None,
            show_loading: false,
            hide_at: None,
        });
        self.player_changed(tx);
    }

    pub fn player_changed(&mut self, tx: &mut Tx) {
        let Some(screen) = &mut self.player else {
            return;
        };
        screen.take_status();
        self.sound = (screen.status.volume, screen.status.muted);
        let moved = (screen.status.position - screen.saved).abs();
        if let Some(ended) = screen.status.ended.clone() {
            self.close_player(tx);
            if let Err(why) = ended {
                self.toast_error(format!("Couldn't play: {why}"));
            }
            return;
        }
        screen.follow_choices(
            self.history.tracks(),
            self.prefs.settings().default_language.as_deref(),
        );
        if moved >= SAVE_EVERY_SECS {
            self.save_position();
        }
        self.add_missing_subtitles();
        self.sync_player();
    }

    pub(crate) fn play_cmd(&mut self, cmd: Cmd, tx: &mut Tx) {
        let Some(screen) = &mut self.player else {
            return;
        };
        screen.hide_at = None;
        let shown = std::mem::replace(&mut screen.controls, true);
        let player = screen.player.clone();
        if !shown {
            player.raise_subtitles(true);
        }
        match cmd {
            Cmd::Close => return self.close_player(tx),
            Cmd::Pin => {
                if let Some((key, pinned)) = screen.cache_pin.clone() {
                    self.refresh_cache(Some((key, !pinned)));
                }
                return;
            }
            Cmd::Moved if shown => return tx.live_only(),
            Cmd::Moved => {}
            Cmd::Toggle if screen.menu => screen.menu = false,
            Cmd::Toggle => player.toggle_pause(),
            Cmd::Skip(seconds) => {
                player.seek_by(seconds);
            }
            Cmd::DragSeek(Some(at)) => {
                if screen.drag_seek.is_none() {
                    screen.drag_from = Some(screen.seek_fraction());
                    screen.drag_sent = None;
                }
                screen.drag_seek = Some(at);
                if screen.is_local {
                    let now = tx.clock();
                    let send = match screen.drag_sent {
                        None => screen
                            .drag_from
                            .is_some_and(|from| (at - from).abs() >= DRAG_SEEK_STEP),
                        Some((last, sent_at)) => {
                            now - sent_at >= DRAG_SEEK_EVERY_SECS
                                && (at - last).abs() >= DRAG_SEEK_STEP
                        }
                    };
                    if send
                        && player
                            .seek_to_keyframes(f64::from(at) * screen.status.duration)
                            .is_some()
                    {
                        screen.drag_sent = Some((at, now));
                    }
                }
            }
            Cmd::DragSeek(None) => {
                screen.drag_seek = None;
                screen.drag_sent = None;
                if let Some(from) = screen.drag_from.take().filter(|_| screen.is_local) {
                    let seconds = f64::from(from) * screen.status.duration;
                    if let Some(serial) = player.seek_to(seconds) {
                        screen.landing = Some(Landing {
                            at: from,
                            serial,
                            until: None,
                        });
                    }
                }
            }
            Cmd::SeekTo(at) => {
                screen.drag_seek = None;
                screen.drag_from = None;
                screen.drag_sent = None;
                let seconds = f64::from(at) * screen.status.duration;
                let serial = if screen.is_local {
                    player.seek_to(seconds)
                } else {
                    player.seek_to_keyframes(seconds)
                };
                if let Some(serial) = serial {
                    screen.landing = Some(Landing {
                        at,
                        serial,
                        until: None,
                    });
                }
            }
            Cmd::Volume(volume) => {
                screen.status.volume = volume.clamp(0.0, 100.0);
                player.set_volume(screen.status.volume);
                if screen.status.muted {
                    player.set_muted(false);
                }
            }
            Cmd::Mute => player.set_muted(!screen.status.muted),
            Cmd::Menu => {
                screen.menu = !screen.menu && screen.has_choices();
                screen.menu_at = None;
                if screen.menu {
                    self.look_online();
                }
            }
            Cmd::MenuMove(by) => {
                let choices = screen.choices();
                let at = choices.iter().position(|c| Some(*c) == screen.menu_at);
                let next = at.map_or(0, |at| at.saturating_add_signed(by));
                screen.menu_at = choices.get(next).or(choices.last()).copied();
                self.sync_player();
                return self.reveal_choice(tx);
            }
            Cmd::Select(Choice::Track(kind, id)) => {
                player.select(kind, id);
                screen.by_hand.push(kind);
                self.history.choose(&screen.status.tracks, kind, id);
                if let Some(finder) = screen.subtitles.as_mut().filter(|_| kind == TrackKind::Sub) {
                    finder.leave_it();
                }
            }
            Cmd::Select(Choice::Offer(at)) => {
                if let Some(finder) = &screen.subtitles {
                    screen.by_hand.push(TrackKind::Sub);
                    let id = Some(at as i64);
                    self.history.choose(finder.tracks(), TrackKind::Sub, id);
                    self.take_offer(at, true);
                }
            }
            Cmd::FullScreen => {
                let full = !self.full.effective();
                return self.player_fullscreen(full, tx);
            }
        }
        self.sync_player();
    }

    pub(crate) fn sync_player(&mut self) {
        let playing = self.player.as_ref().is_some_and(|s| !s.status.paused);
        if playing != self.awake.is_some() {
            self.awake = playing.then(Awake::new);
        }
    }

    fn reveal_choice(&self, tx: &mut Tx) {
        let Some(screen) = &self.player else {
            return;
        };
        if let Some(choice) = screen.highlighted() {
            tx.scroll_into_view(choice.key());
        }
    }

    /// Remembers how far the video got, once it's where the user means to be:
    /// a drag only passing the end mustn't mark it watched.
    fn save_position(&mut self) {
        let Some(screen) = self.player.as_mut().filter(|s| s.at_rest()) else {
            return;
        };
        let Status {
            position, duration, ..
        } = screen.status;
        if position != screen.saved {
            screen.saved = position;
            self.history.record(&screen.item, position, duration);
        }
    }

    pub fn close_player(&mut self, tx: &mut Tx) {
        self.save_position();
        let Some(screen) = self.player.take() else {
            return;
        };
        screen.player.quit();
        self.awake = None;
        self.leave_player_fullscreen(tx);
        self.restore_scroll(tx);
    }

    pub fn tick_player(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let Some(screen) = &mut self.player else {
            return false;
        };
        if let Some(landing) = &mut screen.landing {
            if screen.status.settled >= landing.serial {
                screen.landing = None;
                self.sync_player();
                return true;
            }
            let left = *landing.until.get_or_insert(clock + 1.0) - clock;
            if left > 0.0 {
                tx.wake_after(Duration::from_secs_f64(left));
            } else if !screen.status.loading {
                screen.landing = None;
                self.sync_player();
                return true;
            }
        }
        if screen.status.loading {
            let since = *screen.loading_since.get_or_insert(clock);
            let left = SPINNER_DELAY_SECS - (clock - since);
            if left > 0.0 {
                tx.wake_after(Duration::from_secs_f64(left));
            } else if !screen.show_loading {
                screen.show_loading = true;
                self.sync_player();
                return true;
            }
        } else {
            screen.loading_since = None;
            if screen.show_loading {
                screen.show_loading = false;
                self.sync_player();
                return true;
            }
        }
        let busy = screen.status.paused || screen.status.loading;
        if !screen.controls || busy || screen.menu || screen.drag_seek.is_some() {
            screen.hide_at = None;
            return false;
        }
        let left = *screen.hide_at.get_or_insert(clock + CONTROLS_LINGER_SECS) - clock;
        if left > 0.0 {
            tx.wake_after(Duration::from_secs_f64(left));
            return false;
        }
        screen.controls = false;
        screen.player.raise_subtitles(false);
        self.sync_player();
        true
    }

    pub fn settle_player(&mut self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while let Some(screen) = &mut self.player {
            screen.take_status();
            if !screen.status.loading || Instant::now() > deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

pub fn on_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(screen) = &s.player else {
        return false;
    };
    let volume = screen.status.volume;
    let cmd = match &ev.key {
        Key::Escape if screen.menu => Cmd::Menu,
        Key::Down | Key::Tab if screen.menu => Cmd::MenuMove(1),
        Key::Up if screen.menu => Cmd::MenuMove(-1),
        Key::Enter if screen.menu => match screen.highlighted() {
            Some(choice) => Cmd::Select(choice),
            None => return true,
        },
        Key::Escape if s.full.effective() => Cmd::FullScreen,
        Key::Escape => Cmd::Close,
        Key::Left => Cmd::Skip(-SKIP_SECS),
        Key::Right => Cmd::Skip(SKIP_SECS),
        Key::Up => Cmd::Volume(volume + 5.0),
        Key::Down => Cmd::Volume(volume - 5.0),
        Key::Function(11) => Cmd::FullScreen,
        Key::Text(typed) => match typed.to_lowercase().as_str() {
            " " | "k" => Cmd::Toggle,
            "f" => Cmd::FullScreen,
            "m" => Cmd::Mute,
            "c" => Cmd::Menu,
            _ => return false,
        },
        _ => return false,
    };
    s.play_cmd(cmd, tx);
    true
}

fn choice_name(tracks: &[Track], kind: TrackKind, id: Option<i64>) -> String {
    let of_kind: Vec<&Track> = tracks.iter().filter(|t| t.kind == kind).collect();
    let Some(at) = of_kind.iter().position(|t| Some(t.id) == id) else {
        return "Off".into();
    };
    let name = track_name(of_kind[at], at + 1);
    let before = &of_kind[..at];
    match before.iter().filter(|t| track_name(t, 0) == name).count() {
        0 => name,
        repeats => format!("{name} {}", repeats + 1),
    }
}

fn track_name(track: &Track, number: usize) -> String {
    let lang = track.lang.as_deref().map(language);
    let title = track.title.clone().filter(|t| !t.trim().is_empty());
    match (lang, title) {
        (Some(lang), Some(title)) if title.contains(&lang) => title,
        (Some(lang), Some(title)) => format!("{lang} · {title}"),
        (Some(lang), None) => lang,
        (None, Some(title)) => title,
        (None, None) => format!("Track {number}"),
    }
}

#[cfg(test)]
mod start_tests;
#[cfg(test)]
mod tests;
