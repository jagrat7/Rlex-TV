//! A strip: a horizontally scrolling row of cards, as on every browse page,
//! or two lines of them that scroll together.
//!
//! A catalog has 50 titles or more, and a page has several strips, so a strip
//! builds only the cards within reach of where it's scrolled: what shows,
//! and a screen more. Scrolling toward the end of what's built asks for a
//! rebuild that reaches further. The cards past it are one empty box of
//! their width, so the strip scrolls as far as it would with all of them.
//!
//! Arrows at its edges, shown on hover, page it a screenful at a time. They
//! fade out at the ends through live values, without running the view.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune::{El, Live, ScrollPos, Tx, col, el, icon, row};

use crate::app::poster::{CAPTION_H, CARD_W, POSTER_H, skeleton_card};
use crate::app::theme::{motion, space, t};
use crate::app::{App, Bg, icons};

/// Where a strip is scrolled, and how far its cards are built.
struct Track {
    offset: Cell<f32>,
    viewport: Cell<f32>,
    built: Cell<f32>,
    back: Live<f32>,
    forward: Live<f32>,
}

/// Every strip's track, by key, and whether one needs to build further.
pub struct Strips {
    tracks: RefCell<HashMap<String, Rc<Track>>>,
    dirty: Rc<Cell<bool>>,
    bg: Bg,
}

impl Strips {
    pub fn new(bg: Bg) -> Self {
        Self {
            tracks: RefCell::default(),
            dirty: Rc::default(),
            bg,
        }
    }

    fn track(&self, key: &str) -> Rc<Track> {
        self.tracks
            .borrow_mut()
            .entry(key.to_string())
            .or_insert_with(|| {
                Rc::new(Track {
                    offset: Cell::new(0.0),
                    viewport: Cell::new(0.0),
                    built: Cell::new(0.0),
                    back: Live::new(0.0),
                    forward: Live::new(1.0),
                })
            })
            .clone()
    }

    /// Whether a strip scrolled near the end of its built cards since the
    /// last call; `poll` returns it so the view runs again.
    pub fn take_dirty(&self) -> bool {
        self.dirty.replace(false)
    }

    /// Scrolls strip `key` a screenful back or forward.
    pub fn page(&self, key: &str, forward: bool, tx: &mut Tx) {
        let track = self.track(key);
        let step = (track.viewport.get() - CARD_STEP).max(CARD_STEP);
        let to = track.offset.get() + if forward { step } else { -step };
        tx.scroll_to_with(scroll_key(key), to.max(0.0), 0.0, motion::GLIDE);
    }
}

/// A card's width plus the gap after it, for paging and reach.
const CARD_STEP: f32 = CARD_W + GAP;
const GAP: f32 = 14.0;
/// Between a strip's two lines.
const LINE_GAP: f32 = 20.0;
/// Under the cards, inside what scrolls.
const FOOT: f32 = 6.0;

fn scroll_key(key: &str) -> String {
    format!("{key}/scroll")
}

/// How many lines `count` cards take in a strip `width` wide: two, unless
/// they'd leave more than a quarter of it empty.
pub fn lines_for(count: usize, width: f32) -> usize {
    let filled = count.div_ceil(2) as f32 * CARD_STEP;
    if filled < 0.75 * width { 1 } else { 2 }
}

/// From the top of the first line's posters to the bottom of the last's.
fn posters_h(lines: usize) -> f32 {
    (lines - 1) as f32 * (POSTER_H + CAPTION_H + LINE_GAP) + POSTER_H
}

/// A strip of `count` cards built by `card(i)`, filled a column of `lines`
/// at a time.
pub fn strip(s: &App, key: &str, count: usize, lines: usize, card: impl Fn(usize) -> El) -> El {
    let track = s.strips.track(key);
    let columns = count.div_ceil(lines);
    let total = columns as f32 * CARD_STEP;
    // Before the first layout, assume a wide window.
    let viewport = match track.viewport.get() {
        0.0 => 1920.0,
        v => v,
    };
    let reach = (track.offset.get() + 2.0 * viewport).max(track.built.get());
    let built = ((reach / CARD_STEP).ceil() as usize).min(columns);
    track.built.set(built as f32 * CARD_STEP);

    let mut cards = row().gap(GAP).px(space::PAGE).items_start();
    for column in 0..built {
        let first = column * lines;
        cards = cards.child(if lines == 1 {
            card(first)
        } else {
            col()
                .key(format!("column-{column}"))
                .gap(LINE_GAP)
                .children((first..(first + lines).min(count)).map(&card))
        });
    }
    if built < columns {
        cards = cards.child(
            el().key("rest")
                .w(total - built as f32 * CARD_STEP - GAP)
                .h(1.0),
        );
    }

    let watch = {
        let (track, dirty, bg) = (track.clone(), s.strips.dirty.clone(), s.strips.bg.clone());
        move |at: ScrollPos| {
            let ([x, _], [w, _], [max, _]) = (at.offset, at.viewport, at.max);
            track.offset.set(x);
            track.viewport.set(w);
            track.back.set(if x > 1.0 { 1.0 } else { 0.0 });
            track.forward.set(if x < max - 1.0 { 1.0 } else { 0.0 });
            let wanted = x + 1.5 * w;
            if wanted > track.built.get() && track.built.get() < total && !dirty.get() {
                dirty.set(true);
                bg.wake();
            }
        }
    };

    el().key(key)
        .w_full()
        .hover_group()
        .child(
            el().key("scroll")
                .w_full()
                .scroll_x()
                .scroll_edge_fade(24.0)
                .on_scroll_offset(watch)
                .child(cards.pb(FOOT)),
        )
        .child(arrow(key, false, lines, &track.back))
        .child(arrow(key, true, lines, &track.forward))
}

/// A strip's silhouette while its titles load: the same height as real
/// cards, so nothing moves when they arrive.
pub fn skeleton_strip(lines: usize) -> El {
    let line = || {
        row()
            .gap(GAP)
            .px(space::PAGE)
            .children((0..10).map(|_| skeleton_card(CARD_W)))
    };
    el().key("loading")
        .w_full()
        .h(posters_h(lines) + CAPTION_H + FOOT)
        .clip_rounded(0.1)
        .child(col().gap(LINE_GAP).children((0..lines).map(|_| line())))
}

/// The edge arrow that pages a strip; shown while the strip is hovered and
/// there's more that way. Centred on the posters, over every line.
fn arrow(strip: &str, forward: bool, lines: usize, shown: &Live<f32>) -> El {
    let th = t();
    let edge = if forward {
        (None, Some(0.0))
    } else {
        (Some(0.0), None)
    };
    let fade = [(0.0, th.bg.alpha(0.0)), (1.0, th.bg.alpha(0.88))];
    let stops = if forward {
        fade
    } else {
        [(0.0, fade[1].1), (1.0, fade[0].1)]
    };
    let key = strip.to_string();
    el().key(if forward { "next" } else { "prev" })
        .pin(edge.0, Some(0.0), edge.1, None)
        .w(64.0)
        .h(posters_h(lines))
        .center()
        .linear_gradient(std::f32::consts::FRAC_PI_2, stops)
        .live_opacity(shown)
        .group_opacity(0.0, 1.0)
        .cursor(rune::Cursor::Pointer)
        .role("button")
        .label(if forward { "Next" } else { "Previous" })
        .on_press(move |s: &mut App, tx: &mut Tx| s.strips.page(&key, forward, tx))
        .child(
            el().size(40.0, 40.0)
                .radius(20.0)
                .center()
                .fill(rune::Color::BLACK.alpha(0.6))
                .border(1.0, rune::Color::WHITE.alpha(0.45))
                .hover(rune::Color::WHITE.alpha(0.18))
                .child(
                    icon(
                        if forward {
                            &icons::CHEVRON_RIGHT
                        } else {
                            &icons::CHEVRON_LEFT
                        },
                        22.0,
                    )
                    .color(rune::Color::WHITE),
                ),
        )
}
