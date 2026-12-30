//! The player: the video over the whole window, or the whole screen, with
//! controls that show while the mouse moves and go when it rests.
//!
//! Rune's windows have no full-screen mode, so full screen is a second
//! surface over everything ([`Full`]) that shows the same video. The app keeps
//! the state for both and hands that surface a copy whenever it changes; the
//! window keeps the keyboard throughout.

pub mod play;

use std::sync::Arc;
use std::time::{Duration, Instant};

use rune::{
    Availability, Color, Cursor, Cx, El, Icon, Key, KeyEvent, OverlayHandle, OverlayInput,
    OverlayLevel, OverlayOptions, OverlayPlacement, OverlaySpec, Phase, PointerButton, Transition,
    Tx, Waker, col, el, icon, row, spacer, text,
};

use crate::app::format::fmt_clock;
use crate::app::theme::{space, t, ty};
use crate::app::widgets::{Button, Size, Variant, cover, spinner};
use crate::app::{App, Bg, icons};
use crate::awake::Awake;
use rlex_player::picture::{self, Pictures, Shows, picture};
use rlex_player::{Player, Status, Track, TrackKind};
use rlex_core::tracks::{TrackChoices, language};
use rlex_core::watch::PlayItem;

const CONTROLS_LINGER_SECS: f64 = 3.0;
const SAVE_EVERY_SECS: f64 = 5.0;
const SKIP_SECS: f64 = 10.0;
const LARGE_ICON_INSET: f32 = 12.0;

#[derive(Clone)]
pub struct Screen {
    pub(crate) player: Arc<Player>,
    pub(crate) cache_pin: Option<(String, bool)>,
    item: PlayItem,
    status: Status,
    /// The tracks last matched against what the user chose before.
    matched: Vec<Track>,
    by_hand: Vec<TrackKind>,
    controls: bool,
    menu: bool,
    menu_at: Option<usize>,
    drag_seek: Option<f32>,
    landing: Option<Landing>,
    full: bool,
    opening: Option<Opening>,
    focused: bool,
    hide_at: Option<f64>,
    saved: f64,
}

/// Where the seek bar was let go. It's shown there until mpv gets there, or,
/// since mpv doesn't report a seek the stream refuses, for a second.
#[derive(Clone, Copy)]
struct Landing {
    at: f32,
    until: Option<f64>,
}

/// Opening the full screen can fail while the window is still drawing (wgpu
/// won't set up a surface while another thread submits work), so the window
/// goes black first, and it's tried a few times.
#[derive(Clone, Copy, Default)]
struct Opening {
    tries: u32,
    at: Option<f64>,
}

impl Screen {
    fn highlighted(&self) -> Option<(TrackKind, Option<i64>)> {
        choices(&self.status.tracks).get(self.menu_at?).copied()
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

pub trait Host: 'static {
    const FULL: bool;
    fn act(&mut self, cmd: Cmd, tx: &mut Tx);
}

impl Host for App {
    const FULL: bool = false;
    fn act(&mut self, cmd: Cmd, tx: &mut Tx) {
        self.play_cmd(cmd, tx);
    }
}

impl Shows for App {
    fn pictures(&self) -> Option<Arc<Pictures>> {
        let screen = self.player.as_ref().filter(|s| !s.full)?;
        Some(screen.player.pictures().clone())
    }
}

impl Shows for Full {
    fn pictures(&self) -> Option<Arc<Pictures>> {
        Some(self.screen.as_ref()?.player.pictures().clone())
    }
}

pub struct Full {
    bg: Bg,
    screen: Option<Screen>,
    waker: Option<Waker>,
    moved: Option<Instant>,
}

impl Host for Full {
    const FULL: bool = true;
    fn act(&mut self, cmd: Cmd, tx: &mut Tx) {
        tx.live_only();
        if cmd == Cmd::Moved {
            if self
                .moved
                .is_some_and(|at| at.elapsed() < Duration::from_millis(250))
            {
                return;
            }
            self.moved = Some(Instant::now());
        }
        self.bg.update(move |s, tx| s.play_cmd(cmd, tx));
    }
}

pub fn add_full(app: &mut rune::App<App>, bg: Bg) -> OverlayHandle<Full> {
    let spec = OverlaySpec::new("rlex-player", (1280.0, 800.0), |s: &Full, cx| {
        match &s.screen {
            Some(screen) => view(screen, cx),
            None => el(),
        }
    })
    .options(OverlayOptions {
        placement: Some(OverlayPlacement::FullScreen),
        display: rune::DisplayTarget::UnderPointer,
        level: OverlayLevel::AboveOverlays,
        input: OverlayInput::All,
        ..OverlayOptions::default()
    })
    .setup(|s, waker| s.waker = Some(waker))
    .compositor(picture::Screen::default())
    .release_gpu_when_hidden();
    let state = Full {
        bg,
        screen: None,
        waker: None,
        moved: None,
    };
    app.overlay(spec, state)
}

impl App {
    pub fn show_player(&mut self, player: Player, item: PlayItem, tx: &mut Tx) {
        let status = player.status();
        player.raise_subtitles(true);
        self.player = Some(Screen {
            saved: status.position,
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
            landing: None,
            full: false,
            opening: None,
            focused: true,
            hide_at: None,
        });
        self.window_draws();
        self.player_changed(tx);
    }

    pub fn player_changed(&mut self, tx: &mut Tx) {
        let Some(screen) = &mut self.player else {
            return;
        };
        let was_loading = screen.status.loading;
        screen.status = screen.player.status();
        if was_loading && !screen.status.loading {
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

    fn play_cmd(&mut self, cmd: Cmd, tx: &mut Tx) {
        let Some(screen) = &mut self.player else {
            return;
        };
        screen.hide_at = None;
        let shown = std::mem::replace(&mut screen.controls, true);
        let player = &screen.player;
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
            Cmd::Skip(seconds) => player.seek_by(seconds),
            Cmd::DragSeek(at) => screen.drag_seek = at,
            Cmd::SeekTo(at) => {
                screen.drag_seek = None;
                screen.landing = Some(Landing { at, until: None });
                player.seek_to(f64::from(at) * screen.status.duration);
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
                let full = !screen.full;
                return self.set_full(full, tx);
            }
        }
        self.sync_player();
    }

    /// A window that loses the keyboard leaves the full screen, which would
    /// otherwise cover what the user went to. Compositors also take the
    /// keyboard away for a moment when one is plugged in, so it has to stay
    /// away. A hidden window isn't polled, hence the timer.
    pub fn player_focus(&mut self, focused: bool) {
        let Some(screen) = &mut self.player else {
            return;
        };
        screen.focused = focused;
        if !focused && screen.full {
            let wait = async { tokio::time::sleep(Duration::from_millis(300)).await };
            self.bg.run(wait, |s, (), tx| {
                if s.player.as_ref().is_some_and(|p| p.full && !p.focused) {
                    s.set_full(false, tx);
                }
            });
        }
    }

    fn set_full(&mut self, full: bool, tx: &mut Tx) {
        let (Some(screen), Some(surface)) = (&mut self.player, &self.full) else {
            return;
        };
        screen.full = full;
        screen.opening = full.then(Opening::default);
        if full {
            tx.instant();
            screen.player.pictures().bell().set_waker(Arc::new(|| {}));
        } else {
            surface.hide();
            self.window_draws();
        }
        self.sync_player();
    }

    fn step_opening_full(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let (Some(screen), Some(surface)) = (&mut self.player, &self.full) else {
            return false;
        };
        let Some(opening) = &mut screen.opening else {
            return false;
        };
        let at = *opening.at.get_or_insert(clock + 0.05);
        if clock >= at {
            if opening.tries > 0 && surface.availability() == Availability::Available {
                screen.opening = None;
                return false;
            }
            if opening.tries == 5 {
                self.set_full(false, tx);
                self.toast_info(
                    "Full screen isn't available here. Use your desktop's own shortcut.",
                );
                return true;
            }
            surface.show();
            opening.tries += 1;
            opening.at = Some(clock + 0.15);
        }
        tx.wake_after(Duration::from_millis(50));
        false
    }

    fn window_draws(&self) {
        let Some(screen) = &self.player else {
            return;
        };
        let bg = self.bg.clone();
        let waker: Waker = Arc::new(move || bg.wake());
        let video = screen.player.pictures().bell().clone();
        video.set_waker(waker.clone());
        // Rune runs these updates in order, so this one follows any that
        // `sync_player` queued.
        if let Some(surface) = &self.full {
            surface.update(move |s, _| {
                s.screen = None;
                video.set_waker(waker);
            });
        }
    }

    pub(crate) fn sync_player(&mut self) {
        let playing = self.player.as_ref().is_some_and(|s| !s.status.paused);
        if playing != self.awake.is_some() {
            self.awake = playing.then(Awake::new);
        }
        let (Some(screen), Some(surface)) = (&self.player, &self.full) else {
            return;
        };
        if screen.full {
            let screen = screen.clone();
            surface.update(move |s, _| {
                if let Some(waker) = &s.waker {
                    screen.player.pictures().bell().set_waker(waker.clone());
                }
                s.screen = Some(screen);
            });
        }
    }

    fn reveal_choice(&self, tx: &mut Tx) {
        let Some(screen) = &self.player else {
            return;
        };
        let Some((kind, id)) = screen.highlighted() else {
            return;
        };
        let row = choice_key(kind, id);
        match &self.full {
            Some(surface) if screen.full => {
                surface.update(move |_, tx| tx.scroll_into_view(row));
            }
            _ => tx.scroll_into_view(row),
        }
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
        if let Some(surface) = self.full.as_ref().filter(|_| screen.full) {
            surface.hide();
            surface.update(|s, _| s.screen = None);
        }
        self.restore_scroll(tx);
    }

    pub fn tick_player(&mut self, clock: f64, tx: &mut Tx) -> bool {
        if self.step_opening_full(clock, tx) {
            return true;
        }
        let Some(screen) = &mut self.player else {
            return false;
        };
        if let Some(landing) = &mut screen.landing {
            let left = *landing.until.get_or_insert(clock + 1.0) - clock;
            if left > 0.0 {
                tx.wake_after(Duration::from_secs_f64(left));
            } else if !screen.status.loading {
                screen.landing = None;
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
        Key::Escape if screen.full => Cmd::FullScreen,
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

pub fn view<S: Host>(p: &Screen, cx: &mut Cx<S>) -> El {
    let root = el().key("player").w_full().h_full();
    if p.full != S::FULL {
        return root.fill(Color::BLACK);
    }
    let scale = cx.env().scale;
    let player = p.player.clone();
    let mut root = root
        .cursor(if p.controls {
            Cursor::Default
        } else {
            Cursor::Hidden
        })
        .on_layout_tx(move |_: &mut S, [_, _, w, h], tx| {
            player
                .pictures()
                .resize([w, h].map(|v| (v * scale).round() as u32));
            tx.live_only();
        })
        .on_pointer_move_local(|s: &mut S, _, tx| s.act(Cmd::Moved, tx))
        .child(
            picture(cover().key("video"), p.player.pictures())
                .pointer_buttons([PointerButton::Primary, PointerButton::Back])
                .on_press(|s: &mut S, tx: &mut Tx| {
                    let back = tx.button() == PointerButton::Back;
                    s.act(if back { Cmd::Close } else { Cmd::Toggle }, tx);
                })
                .on_double_press(|s: &mut S, tx: &mut Tx| s.act(Cmd::FullScreen, tx)),
        );
    if p.status.loading {
        root = root.child(
            cover()
                .key("loading")
                .center()
                .label("Loading")
                .child(spinner(48.0, Color::WHITE)),
        );
    }
    if p.controls {
        root = root.child(top::<S>(p)).child(bottom::<S>(p));
    }
    if p.controls && p.menu {
        root = root.child(menu::<S>(&p.status.tracks, p.highlighted()));
    }
    root
}

fn strip(key: &'static str, angle: f32) -> El {
    col()
        .key(key)
        .px(space::PAGE)
        .linear_gradient(
            angle,
            [
                (0.0, Color::BLACK.alpha(0.8)),
                (1.0, Color::BLACK.alpha(0.0)),
            ],
        )
        .transition(Transition::opacity())
}

fn top<S: Host>(p: &Screen) -> El {
    let mut titles = col().child(
        text(p.item.name.clone())
            .font(ty::HEADING)
            .color(Color::WHITE),
    );
    if let Some(episode) = &p.item.episode_label {
        titles = titles.child(
            text(episode.clone())
                .font(ty::SMALL)
                .color(Color::WHITE.alpha(0.75)),
        );
    }
    strip("player-top", std::f32::consts::PI)
        .pin(Some(0.0), Some(0.0), Some(0.0), None)
        .pt(20.0)
        .pb(48.0)
        .child(
            row()
                .ml(-LARGE_ICON_INSET)
                .gap(8.0)
                .center_y()
                .child(control::<S>(&icons::ARROW_LEFT, "Back (Esc)", Cmd::Close))
                .child(titles.shrink())
                .children(p.cache_pin.as_ref().map(|(_, pinned)| {
                    Button::<S>::new(if *pinned {
                        "Unpin stream"
                    } else {
                        "Pin stream"
                    })
                    .size(Size::Small)
                    .ink(Color::WHITE)
                    .on_press(|s, tx| s.act(Cmd::Pin, tx))
                    .build()
                    .focusable(false)
                })),
        )
}

fn bottom<S: Host>(p: &Screen) -> El {
    let st = &p.status;
    let (glyph, label) = if st.paused {
        (&icons::PLAY, "Play (Space)")
    } else {
        (&icons::PAUSE, "Pause (Space)")
    };
    let (speaker, mute) = if st.muted || st.volume == 0.0 {
        (&icons::VOLUME_OFF, "Unmute (M)")
    } else {
        (&icons::VOLUME, "Mute (M)")
    };
    let level = if st.muted {
        0.0
    } else {
        st.volume as f32 / 100.0
    };
    let mut buttons = row()
        .mx(-LARGE_ICON_INSET)
        .gap(4.0)
        .center_y()
        .child(control::<S>(glyph, label, Cmd::Toggle))
        .child(control::<S>(
            &icons::BACK_10,
            "Back 10 seconds (←)",
            Cmd::Skip(-SKIP_SECS),
        ))
        .child(control::<S>(
            &icons::FORWARD_10,
            "Forward 10 seconds (→)",
            Cmd::Skip(SKIP_SECS),
        ))
        .child(control::<S>(speaker, mute, Cmd::Mute))
        .child(
            slider::<S>("volume", "Volume", level, |drag| match drag {
                SliderDrag::Over(at) | SliderDrag::Dropped(at) | SliderDrag::Cancelled(at) => {
                    Cmd::Volume(f64::from(at) * 100.0)
                }
            })
            .w(96.0),
        )
        .child(spacer());
    if has_choices(&st.tracks) {
        buttons = buttons.child(control::<S>(
            &icons::CAPTIONS,
            "Audio and subtitles (C)",
            Cmd::Menu,
        ));
    }
    let (glyph, label) = if p.full {
        (&icons::SHRINK, "Leave full screen (F)")
    } else {
        (&icons::EXPAND, "Full screen (F)")
    };
    strip("player-bottom", 0.0)
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .pt(48.0)
        .pb(16.0)
        .gap(8.0)
        .child(seek_bar::<S>(p))
        .child(buttons.child(control::<S>(glyph, label, Cmd::FullScreen)))
}

fn seek_bar<S: Host>(p: &Screen) -> El {
    let clock = |seconds: f64| {
        text(fmt_clock(seconds))
            .font(ty::SMALL_STRONG)
            .color(Color::WHITE)
    };
    let Status {
        position, duration, ..
    } = p.status;
    let bar = row().w_full().gap(14.0).center_y();
    if duration <= 0.0 {
        return bar.child(clock(position));
    }
    let at = p
        .drag_seek
        .or(p.landing.map(|l| l.at))
        .unwrap_or((position / duration) as f32);
    bar.child(clock(f64::from(at) * duration))
        .child(
            slider::<S>("seek", "Seek", at, |drag| match drag {
                SliderDrag::Over(at) => Cmd::DragSeek(Some(at)),
                SliderDrag::Dropped(at) => Cmd::SeekTo(at),
                SliderDrag::Cancelled(_) => Cmd::DragSeek(None),
            })
            .grow(1.0),
        )
        .child(clock(duration))
}

enum SliderDrag {
    Over(f32),
    Dropped(f32),
    Cancelled(f32),
}

fn slider<S: Host>(
    key: &'static str,
    label: &'static str,
    value: f32,
    to: impl Fn(SliderDrag) -> Cmd + 'static,
) -> El {
    let value = value.clamp(0.0, 1.0);
    let line = |fill: Color| el().h(4.0).radius(2.0).fill(fill);
    el().key(key)
        .h(20.0)
        .cursor(Cursor::Pointer)
        .role("slider")
        .label(label)
        .on_drag(move |s: &mut S, drag, tx| {
            let at = (drag.x / drag.w.max(1.0)).clamp(0.0, 1.0);
            let drag = match drag.phase {
                _ if drag.cancelled() => SliderDrag::Cancelled(at),
                Phase::Up => SliderDrag::Dropped(at),
                _ => SliderDrag::Over(at),
            };
            s.act(to(drag), tx);
        })
        .child(line(Color::WHITE.alpha(0.3)).pin(Some(0.0), Some(8.0), Some(0.0), None))
        .child(
            el().h_full()
                .w_frac(value)
                .child(line(t().accent).pin(Some(0.0), Some(8.0), Some(0.0), None))
                .child(
                    el().key("knob")
                        .size(14.0, 14.0)
                        .radius(7.0)
                        .fill(Color::WHITE)
                        .pin(None, Some(3.0), Some(-7.0), None),
                ),
        )
}

/// Rune presses the focused control on Space, which has to stay play and
/// pause, so none of these takes focus.
fn control<S: Host>(glyph: &'static Icon, help: &str, cmd: Cmd) -> El {
    Button::<S>::icon(glyph, help)
        .variant(Variant::Ghost)
        .size(Size::Large)
        .round()
        .ink(Color::WHITE)
        .on_press(move |s, tx| s.act(cmd, tx))
        .build()
        .focusable(false)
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

fn menu<S: Host>(tracks: &[Track], highlighted: Option<(TrackKind, Option<i64>)>) -> El {
    const MAX_H: f32 = 360.0;
    const PADDING: f32 = 14.0;
    let list = |title: &'static str, kind: TrackKind| {
        let mut of_kind = tracks.iter().filter(|t| t.kind == kind);
        let on = of_kind.find(|t| t.selected).map(|t| t.id);
        let ids = choices(tracks).into_iter().filter(|(k, _)| *k == kind);
        let rows = ids.map(|(_, id)| {
            choice::<S>(
                choice_name(tracks, kind, id),
                id == on,
                highlighted == Some((kind, id)),
                kind,
                id,
            )
        });
        col()
            .key(title)
            .w(220.0)
            .min_h(0.0)
            .max_h(MAX_H - 2.0 * PADDING)
            .gap(8.0)
            .child(text(title).font(ty::SUBHEAD).color(t().text).px(10.0))
            .child(rune_kit::popover::fit_scroll(
                col().w_full().gap(2.0).children(rows),
            ))
    };
    let mut panel = row()
        .key("tracks")
        .pin(None, None, Some(space::PAGE), Some(112.0))
        .max_h(MAX_H)
        .padding(PADDING)
        .gap(PADDING)
        .items_start()
        .radius(12.0)
        .fill(t().raised)
        .role("menu")
        .label("Audio and subtitles")
        .transition(Transition::opacity());
    for (title, kind) in [("Audio", TrackKind::Audio), ("Subtitles", TrackKind::Sub)] {
        if tracks.iter().any(|t| t.kind == kind) {
            panel = panel.child(list(title, kind));
        }
    }
    // The keyboard stays with the window, so there's no focus to announce.
    if let Some((kind, id)) = highlighted {
        panel = panel.child(
            el().key("highlighted")
                .absolute(0.0, 0.0)
                .role("status")
                .live_region(rune::LiveRegion::Polite)
                .label(choice_name(tracks, kind, id)),
        );
    }
    panel
}

fn choice<S: Host>(
    name: String,
    selected: bool,
    highlighted: bool,
    kind: TrackKind,
    id: Option<i64>,
) -> El {
    let th = t();
    let tick = icon(&icons::CHECK, 16.0).color(if selected {
        th.accent_hover
    } else {
        Color::TRANSPARENT
    });
    row()
        .key(choice_key(kind, id))
        .w_full()
        .h(34.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(if highlighted {
            th.raised2
        } else {
            Color::TRANSPARENT
        })
        .hover(th.hover)
        .cursor(Cursor::Pointer)
        .role("menuitemradio")
        .label(name.clone())
        .checked(selected)
        .on_press(move |s: &mut S, tx: &mut Tx| s.act(Cmd::Select(kind, id), tx))
        .child(tick)
        .child(
            text(name)
                .font(ty::SMALL)
                .color(if selected { th.text } else { th.muted })
                .truncate(),
        )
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
}
