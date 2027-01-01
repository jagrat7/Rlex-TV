//! Episode scores: the Ratings view of a series, a heatmap with a row per
//! season. They come from [`rlex_core::episode_ratings`].

use std::f32::consts::FRAC_PI_2;

use rune::{Color, Cursor, El, Tx, col, el, icon, row, text};

use crate::app::detail::Detail;
use crate::app::theme::{motion, t, ty};
use crate::app::widgets::cover;
use crate::app::{App, icons};
use rlex_core::addons::{Meta, Video};
use rlex_core::episode_ratings::EpisodeRatings;

/// The season labels' column.
const LABEL_W: f32 = 44.0;
const GAP: f32 = 4.0;
const CELL_H: f32 = 26.0;
/// Shows with more episodes than this start as one row per season.
const HUGE: usize = 200;
/// How far the ramp goes from `raised2` to the accent. Any further and the
/// light ink on a top score drops under 4.8:1.
const RAMP_TOP: f32 = 0.64;

/// How a series' episodes are shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EpisodesTab {
    #[default]
    List,
    Ratings,
}

impl App {
    /// Refreshes a series' episode scores. The sheet does without if none come.
    pub fn load_episode_ratings(&mut self, meta: &Meta) {
        let Some(request) = self
            .catalog
            .episode_ratings_request(self.prefs.own_omdb_key(), meta)
        else {
            return;
        };
        let meta_id = meta.id.clone();
        self.bg.run(request, move |s, result, _| {
            s.catalog.episode_ratings_fetched(&meta_id, result)
        });
    }

    /// From the heatmap to that episode in the list, without asking for its
    /// sources.
    pub fn reveal_episode(&mut self, id: u64, video_id: String, tx: &mut Tx) {
        let Some(d) = self.detail_mut(id) else { return };
        let season = d
            .meta()
            .and_then(|m| m.videos.iter().find(|v| v.id == video_id))
            .and_then(|v| v.season);
        let Some(season) = season else { return };
        d.tab = EpisodesTab::List;
        d.season = Some(season);
        d.show_sources = false;
        d.episode = None;
        d.streams = None;
        tx.scroll_into_view(format!("ep-{video_id}"));
    }
}

/// `Episodes | Ratings`, beside the Episodes heading.
pub fn tabs(id: u64, current: EpisodesTab) -> El {
    let th = t();
    let segment = |key: &str, label: &str, tab: EpisodesTab| {
        let selected = current == tab;
        row()
            .key(key)
            .h(26.0)
            .px(12.0)
            .center()
            .radius(13.0)
            .fill(if selected {
                th.text
            } else {
                Color::TRANSPARENT
            })
            .hover(if selected {
                Color::TRANSPARENT
            } else {
                th.hover
            })
            .cursor(Cursor::Pointer)
            .role("tab")
            .checked(selected)
            .focusable(true)
            .motion(motion::QUICK)
            .on_press(move |s: &mut App| {
                if let Some(d) = s.detail_mut(id) {
                    d.tab = tab;
                }
            })
            .child(
                text(label.to_string())
                    .font(ty::SMALL_STRONG)
                    .color(if selected { th.bg } else { th.text }),
            )
    };
    row()
        .key("episode-tabs")
        .h(32.0)
        .px(3.0)
        .gap(2.0)
        .center_y()
        .radius(16.0)
        .fill(th.raised2)
        .role("tablist")
        .child(segment("tab-list", "Episodes", EpisodesTab::List))
        .child(segment("tab-ratings", "Ratings", EpisodesTab::Ratings))
}

/// The lowest and highest score of the show, for the colour ramp.
#[derive(Clone, Copy)]
struct Range {
    lo: f32,
    hi: f32,
}

impl Range {
    fn of(scores: impl Iterator<Item = f32>) -> Option<Self> {
        scores.fold(None, |range, s| {
            let Range { lo, hi } = range.unwrap_or(Range { lo: s, hi: s });
            Some(Range {
                lo: lo.min(s),
                hi: hi.max(s),
            })
        })
    }

    /// Where `score` sits in the range, 0–1. A show rated within half a point
    /// throughout isn't stretched into a rainbow.
    fn place(self, score: f32) -> f32 {
        ((score - self.lo) / (self.hi - self.lo).max(0.5)).clamp(0.0, 1.0)
    }
}

/// A cell's colour and its ink, for a score `at` 0–1 of the show's range.
fn ramp(at: f32) -> (Color, Color) {
    let th = t();
    let mix = 0.12 + at * (RAMP_TOP - 0.12);
    let ink = if at > 0.45 { th.on_accent } else { th.text };
    (th.raised2.mix(th.accent, mix), ink)
}

/// How many cells a row holds, and how wide each is, in `avail` points of
/// room for seasons of up to `longest` episodes. Long seasons break in fives.
fn columns(avail: f32, longest: usize) -> (usize, f32) {
    let fit = ((avail + GAP) / 30.0).floor().max(5.0) as usize;
    let cols = if longest <= fit {
        longest.max(1)
    } else {
        (fit / 5 * 5).max(5)
    };
    let cell = ((avail - GAP * (cols - 1) as f32) / cols as f32).clamp(26.0, 40.0);
    (cols, cell)
}

/// The Ratings view: every season's episodes, coloured by score. `width` is
/// the room it has.
pub fn heatmap(s: &App, d: &Detail, meta: &Meta, ratings: &EpisodeRatings, width: f32) -> El {
    let th = t();
    let seasons: Vec<(u32, Vec<&Video>)> = meta
        .seasons()
        .into_iter()
        .map(|n| (n, meta.episodes(n)))
        .collect();
    let all = || seasons.iter().flat_map(|(_, episodes)| episodes);
    let Some(range) = Range::of(all().filter_map(|v| ratings.get(&v.id))) else {
        return el();
    };
    let huge = all().count() > HUGE;
    let longest = seasons.iter().map(|(_, e)| e.len()).max().unwrap_or(0);
    let (cols, cell) = columns(width - LABEL_W - GAP, longest);

    let numbers = || {
        row()
            .key("columns")
            .gap(GAP)
            .child(el().w(LABEL_W))
            .children((1..=cols).map(|n| {
                text(n.to_string())
                    .font(ty::TINY)
                    .color(th.muted)
                    .w(cell)
                    .align(rune::Align::Center)
            }))
    };
    let chunks = |season: u32, episodes: &[&Video]| -> Vec<El> {
        episodes
            .chunks(cols)
            .enumerate()
            .map(|(i, chunk)| {
                row()
                    .key(format!("ratings-{season}-{i}"))
                    .gap(GAP)
                    .center_y()
                    .child(season_label(season, i == 0))
                    .children(chunk.iter().map(|video| {
                        score_cell(s, d.id, video, ratings.get(&video.id), range, cell)
                    }))
            })
            .collect()
    };

    let mut grid = col()
        .key("heatmap")
        .gap(GAP)
        .focus_group()
        .role("grid")
        .label("Episode ratings");
    if !huge {
        grid = grid.child(numbers());
    }
    for (season, episodes) in &seasons {
        let season = *season;
        if !huge {
            grid = grid.children(chunks(season, episodes));
            continue;
        }
        let open = d.expanded_season == Some(season);
        grid = grid.child(summary_row(
            d.id, season, episodes, ratings, range, cell, open,
        ));
        if open {
            grid = grid.child(numbers()).children(chunks(season, episodes));
        }
    }

    col()
        .key("ratings")
        .w_full()
        .gap(12.0)
        .child(
            row()
                .w_full()
                .gap(12.0)
                .center_y()
                .child(
                    text("Episode ratings")
                        .font(ty::SUBHEAD)
                        .color(th.text)
                        .grow(1.0),
                )
                .child(legend(range)),
        )
        .child(grid)
        .child(
            text(format!("Ratings from {}", ratings.source))
                .font(ty::CAPTION)
                .color(th.muted),
        )
}

fn legend(range: Range) -> El {
    let th = t();
    let number = |score: f32| {
        text(format!("{score:.1}"))
            .font(ty::CAPTION)
            .color(th.muted)
    };
    row()
        .key("legend")
        .gap(8.0)
        .center_y()
        .child(number(range.lo))
        .child(
            el().w(96.0).h(8.0).radius(4.0).clip_rounded(4.0).child(
                cover().linear_gradient(FRAC_PI_2, [(0.0, ramp(0.0).0), (1.0, ramp(1.0).0)]),
            ),
        )
        .child(number(range.hi))
}

fn season_label(season: u32, shown: bool) -> El {
    let label = match season {
        0 => "SP".to_string(),
        n => format!("S{n}"),
    };
    el().w(LABEL_W)
        .children(shown.then(|| text(label).font(ty::SMALL_STRONG).color(t().muted)))
}

/// A season of a long show in one line: its average, and the way into it.
fn summary_row(
    id: u64,
    season: u32,
    episodes: &[&Video],
    ratings: &EpisodeRatings,
    range: Range,
    cell: f32,
    open: bool,
) -> El {
    let th = t();
    let scores: Vec<f32> = episodes.iter().filter_map(|v| ratings.get(&v.id)).collect();
    let average = (!scores.is_empty()).then(|| scores.iter().sum::<f32>() / scores.len() as f32);
    let name = match season {
        0 => "Specials".to_string(),
        n => format!("Season {n}"),
    };
    let count = format!("{} episodes  ·  {} rated", episodes.len(), scores.len());
    row()
        .key(format!("summary-{season}"))
        .w_full()
        .gap(GAP)
        .center_y()
        .radius(6.0)
        .hover(th.hover)
        .cursor(Cursor::Pointer)
        .role("button")
        .label(format!("{name}, {count}"))
        .checked(open)
        .focusable(true)
        .on_press(move |s: &mut App| {
            if let Some(d) = s.detail_mut(id) {
                d.expanded_season = (!open).then_some(season);
            }
        })
        .child(season_label(season, true))
        .child(score_box(average, range, cell))
        .child(text(count).font(ty::CAPTION).color(th.muted).ml(8.0))
        .child(
            icon(
                if open {
                    &icons::CHEVRON_DOWN
                } else {
                    &icons::CHEVRON_RIGHT
                },
                14.0,
            )
            .color(th.muted),
        )
}

/// A cell's colour and score, or a dash for none.
fn score_box(score: Option<f32>, range: Range, width: f32) -> El {
    let th = t();
    let out = row().w(width).h(CELL_H).center().radius(5.0);
    let (out, label, ink) = match score {
        Some(score) => {
            let (fill, ink) = ramp(range.place(score));
            (out.fill(fill), format!("{score:.1}"), ink)
        }
        None => (
            out.fill(th.raised2).border(1.0, th.line),
            "–".to_string(),
            th.muted,
        ),
    };
    out.child(text(label).font(ty::TINY).color(ink))
}

fn score_cell(s: &App, id: u64, video: &Video, score: Option<f32>, range: Range, width: f32) -> El {
    let name = [
        video
            .season
            .zip(video.episode_number())
            .map(|(season, episode)| format!("S{season} E{episode}")),
        video.title().map(str::to_string),
        Some(score.map_or_else(|| "–".to_string(), |s| format!("{s:.1}"))),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let mut cell = score_box(score, range, width)
        .key(format!("cell-{}", video.id))
        .hover(Color::WHITE.alpha(0.16))
        .cursor(Cursor::Pointer)
        .role("button")
        .focusable(true)
        .label(name.clone())
        .help(name);
    if s.history.watch.get(&video.id).is_some_and(|e| e.watched) {
        let ink = score.map_or(t().muted, |score| ramp(range.place(score)).1);
        cell = cell.child(el().size(5.0, 5.0).radius(2.5).fill(ink).pin(
            None,
            Some(3.0),
            Some(3.0),
            None,
        ));
    }
    let video_id = video.id.clone();
    cell.on_press(move |s: &mut App, tx: &mut Tx| s.reveal_episode(id, video_id.clone(), tx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_colour_of_the_ramp_reads() {
        let luminance = |c: Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
        for step in 0..=1000 {
            let (fill, ink) = ramp(step as f32 / 1000.0);
            let contrast = (luminance(ink) + 0.05) / (luminance(fill) + 0.05);
            assert!(contrast >= 4.8, "{contrast:.2} at {step}");
        }
    }

    #[test]
    fn rows_fill_the_room_and_long_seasons_break_in_fives() {
        // A short show: no more columns than episodes, cells at their widest.
        assert_eq!(columns(938.0, 10), (10, 40.0));
        let (cols, cell) = columns(938.0, 100);
        assert_eq!(cols, 30);
        assert!((26.0..=40.0).contains(&cell));
        assert!(cols as f32 * (cell + GAP) - GAP <= 938.0);
        assert_eq!(columns(10.0, 100).0, 5);
    }

    #[test]
    fn an_even_show_isnt_stretched_across_the_ramp() {
        let range = Range::of([8.0, 8.1].into_iter()).unwrap();
        assert_eq!(range.place(8.0), 0.0);
        assert!((range.place(8.1) - 0.2).abs() < 1e-3);
        assert!(Range::of(std::iter::empty()).is_none());
    }
}
