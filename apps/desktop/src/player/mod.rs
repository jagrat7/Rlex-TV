//! The player: the video over the whole window, or the whole screen, with
//! controls that show while the mouse moves and go when it rests.
//!
//! Full screen is the window's own native state. It belongs to the app rather
//! than the player, so pausing, changing focus, closing or finishing a video
//! each do only what they are meant to do.

pub mod play;
mod view;

pub use view::view;

use std::sync::Arc;
use std::time::{Duration, Instant};

use rune::{Key, KeyEvent, Tx};

use crate::app::App;
use crate::awake::Awake;
use rlex_core::tracks::{TrackChoices, language};
use rlex_core::watch::PlayItem;
use rlex_player::picture::{Pictures, Shows};
use rlex_player::{Player, Status, Track, TrackKind};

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
    /// The tracks last matched against what the user chose before.
    matched: Vec<Track>,
    by_hand: Vec<TrackKind>,
    controls: bool,
    menu: bool,
    menu_at: Option<usize>,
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

impl Screen {
    fn highlighted(&self) -> Option<(TrackKind, Option<i64>)> {
        choices(&self.status.tracks).get(self.menu_at?).copied()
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

    /// Switches to the tracks the user chose before, each time the video lists
    /// new ones, except those picked by hand for this video.
    fn follow_choices(&mut self, chosen: &TrackChoices) {
        let mut listed = self.status.tracks.clone();
        listed.iter_mut().for_each(|t| t.selected = false);
        if listed == self.matched {
            return;
        }
        self.matched = listed;
        for kind in [TrackKind::Audio, TrackKind::Sub] {
            let tracks = &self.status.tracks;
            let Some(id) = chosen
                .pick(tracks, kind)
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
    Select(TrackKind, Option<i64>),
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
        self.player = Some(Screen {
            saved: status.position,
            is_local,
            player: Arc::new(player),
            cache_pin: None,
            item,
            status,
            matched: Vec::new(),
            by_hand: Vec::new(),
            controls: true,
            menu: false,
            menu_at: None,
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
        screen.status = screen.player.status();
        if screen
            .landing
            .is_some_and(|landing| screen.status.settled >= landing.serial)
        {
            screen.landing = None;
        }
        self.sound = (screen.status.volume, screen.status.muted);
        let moved = (screen.status.position - screen.saved).abs();
        if let Some(ended) = screen.status.ended.clone() {
            self.close_player(tx);
            if let Err(why) = ended {
                self.toast_error(format!("Couldn't play: {why}"));
            }
            return;
        }
        screen.follow_choices(&self.core.tracks);
        if moved >= SAVE_EVERY_SECS {
            self.save_position();
        }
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
                screen.menu = !screen.menu && has_choices(&screen.status.tracks);
                screen.menu_at = None;
            }
            Cmd::MenuMove(by) => {
                let count = choices(&screen.status.tracks).len() as isize;
                let next = screen.menu_at.map_or(0, |at| at as isize + by);
                screen.menu_at = Some(next.clamp(0, count - 1) as usize);
                self.sync_player();
                return self.reveal_choice(tx);
            }
            Cmd::Select(kind, id) => {
                player.select(kind, id);
                screen.by_hand.push(kind);
                self.core.tracks.choose(&screen.status.tracks, kind, id);
                self.core.save_tracks();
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
        let Some((kind, id)) = screen.highlighted() else {
            return;
        };
        tx.scroll_into_view(choice_key(kind, id));
    }

    fn save_position(&mut self) {
        let Some(screen) = &mut self.player else {
            return;
        };
        let Status {
            position, duration, ..
        } = screen.status;
        if position != screen.saved {
            screen.saved = position;
            self.core.watch.record(&screen.item, position, duration);
            self.core.save_watch();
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
            screen.status = screen.player.status();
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
            Some((kind, id)) => Cmd::Select(kind, id),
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

fn has_choices(tracks: &[Track]) -> bool {
    let count = |kind| tracks.iter().filter(|t| t.kind == kind).count();
    count(TrackKind::Audio) > 1 || count(TrackKind::Sub) > 0
}

fn choices(tracks: &[Track]) -> Vec<(TrackKind, Option<i64>)> {
    let of_kind = |kind| {
        let ids = tracks.iter().filter(move |t| t.kind == kind);
        ids.map(move |t| (kind, Some(t.id)))
    };
    let mut all: Vec<_> = of_kind(TrackKind::Audio).collect();
    if of_kind(TrackKind::Sub).next().is_some() {
        all.push((TrackKind::Sub, None));
        all.extend(of_kind(TrackKind::Sub));
    }
    all
}

fn choice_key(kind: TrackKind, id: Option<i64>) -> String {
    format!("track-{kind:?}-{id:?}")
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
mod tests {
    use super::*;

    #[test]
    fn names_tracks() {
        let track = |title: Option<&str>, lang: Option<&str>| Track {
            id: 1,
            kind: TrackKind::Sub,
            title: title.map(str::to_string),
            lang: lang.map(str::to_string),
            selected: false,
            forced: false,
        };
        assert_eq!(track_name(&track(None, Some("eng")), 1), "English");
        assert_eq!(
            track_name(&track(Some("SDH"), Some("en-US")), 1),
            "English · SDH"
        );
        assert_eq!(
            track_name(&track(Some("English (SDH)"), Some("eng")), 1),
            "English (SDH)"
        );
        assert_eq!(
            track_name(&track(Some("Commentary"), None), 1),
            "Commentary"
        );
        assert_eq!(track_name(&track(None, Some("tlh")), 1), "TLH");
        assert_eq!(track_name(&track(None, None), 2), "Track 2");
    }

    #[test]
    fn numbers_tracks_of_the_same_name() {
        let tracks = [Some("eng"), Some("fre"), Some("eng"), None, None].map(|lang| Track {
            id: 0,
            kind: TrackKind::Audio,
            title: None,
            lang: lang.map(str::to_string),
            selected: false,
            forced: false,
        });
        let tracks: Vec<Track> = (1..).zip(tracks).map(|(id, t)| Track { id, ..t }).collect();
        let names = (1..=5).map(|id| choice_name(&tracks, TrackKind::Audio, Some(id)));
        assert_eq!(
            names.collect::<Vec<_>>(),
            ["English", "French", "English 2", "Track 4", "Track 5"]
        );
    }

    use crate::tests::{key, playing, sent};

    fn set_loading(rt: &mut rune::Runtime<App>, loading: bool) {
        rt.update(move |s, tx| {
            let player = s.player.as_ref().unwrap().player.clone();
            player.set_status(|status| status.loading = loading);
            s.player_changed(tx);
        });
    }

    #[test]
    fn local_drags_preview_keyframes_and_land_exactly() {
        let mut rt = playing();
        rt.update(|s, tx| {
            s.play_cmd(Cmd::DragSeek(Some(0.3)), tx);
            s.play_cmd(Cmd::DragSeek(Some(0.31)), tx);
        });
        assert_eq!(sent(&rt), ["seek 180.00 absolute+keyframes"]);
        for _ in 0..7 {
            rt.frame(1.0 / 60.0);
        }
        rt.update(|s, tx| s.play_cmd(Cmd::DragSeek(Some(0.32)), tx));
        assert_eq!(sent(&rt), ["seek 192.00 absolute+keyframes"]);
        rt.update(|s, tx| s.play_cmd(Cmd::SeekTo(0.32), tx));
        assert_eq!(sent(&rt), ["seek 192.00 absolute+exact"]);
    }

    #[test]
    fn streams_wait_for_the_drop_and_cancel_only_local_drags() {
        let mut rt = playing();
        rt.update(|s, _| s.player.as_mut().unwrap().is_local = false);
        rt.update(|s, tx| {
            s.play_cmd(Cmd::DragSeek(Some(0.3)), tx);
            s.play_cmd(Cmd::DragSeek(Some(0.4)), tx);
            s.play_cmd(Cmd::SeekTo(0.4), tx);
        });
        assert_eq!(sent(&rt), ["seek 240.00 absolute+keyframes"]);

        let mut rt = playing();
        rt.update(|s, tx| {
            s.play_cmd(Cmd::DragSeek(Some(0.4)), tx);
            s.play_cmd(Cmd::DragSeek(None), tx);
        });
        assert_eq!(
            sent(&rt),
            [
                "seek 240.00 absolute+keyframes",
                "seek 100.00 absolute+exact"
            ]
        );
    }

    #[test]
    fn landing_clears_only_when_its_seek_settles() {
        let mut rt = playing();
        rt.update(|s, tx| s.play_cmd(Cmd::SeekTo(0.5), tx));
        let serial = rt.state.player.as_ref().unwrap().landing_serial().unwrap();
        for (settled, stays) in [(serial - 1, true), (serial, false)] {
            rt.update(move |s, tx| {
                let player = s.player.as_ref().unwrap().player.clone();
                player.set_status(|status| status.settled = settled);
                s.player_changed(tx);
            });
            assert_eq!(
                rt.state.player.as_ref().unwrap().landing_serial().is_some(),
                stays
            );
        }
    }

    #[test]
    fn the_spinner_waits_for_a_slow_load() {
        let mut rt = playing();
        set_loading(&mut rt, true);
        for _ in 0..6 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.find("loading").is_none());
        set_loading(&mut rt, false);
        for _ in 0..20 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.find("loading").is_none());
        set_loading(&mut rt, true);
        for _ in 0..20 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.find("loading").is_some());
    }

    #[test]
    fn the_video_quality_label_sits_with_the_player_controls() {
        let mut rt = playing();
        rt.update(|s, tx| {
            let player = s.player.as_ref().unwrap().player.clone();
            player.set_status(|status| {
                status.video = Some(rlex_player::VideoInfo {
                    width: 3840,
                    height: 1608,
                    codec: "hevc".into(),
                    hwdec: None,
                });
                status.hdr = Some(rlex_player::picture::Hdr {
                    hlg: false,
                    peak: 1000.0,
                });
            });
            s.player_changed(tx);
        });
        rt.frame(1.0 / 60.0);
        assert!(rt.find("video-info").is_some());
    }

    #[test]
    fn native_fullscreen_outlives_pause_and_escape_leaves_it() {
        let mut rt = playing();
        key(&mut rt, Key::Text("f".into()));
        assert_eq!(rt.state.full.want, Some(true));
        assert!(rt.state.full.ours);
        key(&mut rt, Key::Text(" ".into()));
        assert_eq!(sent(&rt), ["cycle pause"]);
        assert_eq!(rt.state.full.want, Some(true));
        rt.update(|s, tx| {
            s.fullscreen_geometry(true, tx);
        });
        assert_eq!((rt.state.full.on, rt.state.full.want), (true, None));
        key(&mut rt, Key::Escape);
        assert_eq!(rt.state.full.want, Some(false));
        assert!(rt.state.player.is_some());
        rt.update(|s, tx| {
            s.fullscreen_geometry(false, tx);
        });
        key(&mut rt, Key::Escape);
        assert!(rt.state.player.is_none());
    }

    #[test]
    fn closing_leaves_only_the_fullscreen_rlex_made() {
        let mut rt = playing();
        rt.update(|s, tx| {
            s.fullscreen_geometry(true, tx);
        });
        rt.update(|s, tx| s.play_cmd(Cmd::Close, tx));
        assert!(rt.state.player.is_none());
        assert_eq!((rt.state.full.on, rt.state.full.want), (true, None));

        let mut rt = playing();
        key(&mut rt, Key::Text("f".into()));
        rt.update(|s, tx| {
            s.fullscreen_geometry(true, tx);
        });
        rt.update(|s, tx| s.play_cmd(Cmd::Close, tx));
        assert_eq!(rt.state.full.want, Some(false));
    }

    #[test]
    fn a_fullscreen_answer_that_never_comes_times_out() {
        let mut rt = playing();
        key(&mut rt, Key::Text("f".into()));
        for _ in 0..70 {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.state.full.want, None);
    }
}
