//! A grid of poster cards that fills the window's width, for pages that list
//! titles. It's laid out a line at a time, so a page can put its lines in a
//! virtual list and build only the ones on screen.

use rune::{Cx, El, col, row};

use crate::app::App;
use crate::app::poster::{CAPTION_H, CARD_W, skeleton_card};
use crate::app::theme::space;

const GAP: f32 = 18.0;
/// Under each line of cards.
pub const LINE_GAP: f32 = 28.0;

/// As many columns as fit, each card widened to share the spare room.
#[derive(Clone, Copy)]
pub struct Grid {
    columns: usize,
    card_w: f32,
}

impl Grid {
    pub fn fit(cx: &Cx<App>) -> Self {
        let window = cx.layout_size("app").map_or(1280.0, |[w, _]| w);
        let width = window - 2.0 * space::PAGE;
        let columns = (((width + GAP) / (CARD_W + GAP)).floor() as usize).max(1);
        Self {
            columns,
            card_w: (width - GAP * (columns - 1) as f32) / columns as f32,
        }
    }

    /// How many lines `count` cards take.
    pub fn lines(self, count: usize) -> usize {
        count.div_ceil(self.columns)
    }

    /// About how tall a line is, before it's laid out.
    pub fn line_h(self) -> f32 {
        self.card_w * 1.5 + CAPTION_H + LINE_GAP
    }

    /// Line `line` of `count` cards, each built by `card(i, width)`.
    pub fn line(self, line: usize, count: usize, card: impl Fn(usize, f32) -> El) -> El {
        let start = line * self.columns;
        row()
            .w_full()
            .px(space::PAGE)
            .pb(LINE_GAP)
            .gap(GAP)
            .items_start()
            .children((start..(start + self.columns).min(count)).map(|i| card(i, self.card_w)))
    }

    /// The silhouette of enough lines to fill a window while titles load.
    pub fn skeleton(self, cx: &Cx<App>) -> El {
        let window = cx.layout_size("app").map_or(800.0, |[_, h]| h);
        let lines = (window / self.line_h()).ceil() as usize;
        col().key("loading").w_full().children(
            (0..lines)
                .map(|line| self.line(line, lines * self.columns, |_, width| skeleton_card(width))),
        )
    }
}
