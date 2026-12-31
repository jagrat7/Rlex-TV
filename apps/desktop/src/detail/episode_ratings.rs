//! Episode scores: where they come from, and the Ratings view of a series, a
//! heatmap with a row per season.

use std::collections::{BTreeMap, HashMap};
use std::f32::consts::FRAC_PI_2;

use anyhow::Context as _;
use rune::{Color, Cursor, El, Tx, col, el, icon, row, text};
use serde_json::Value;

use crate::app::detail::Detail;
use crate::app::theme::{motion, t, ty};
use crate::app::widgets::cover;
use crate::app::{App, icons};
use rlex_core::addons::{Meta, Video};
use rlex_core::ratings::{http_client, is_imdb_id};

const TVMAZE: &str = "https://api.tvmaze.com";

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

/// Episode scores out of ten, by video id. Unrated episodes aren't listed.
#[derive(Clone, Debug, PartialEq)]
pub struct EpisodeScores {
    pub source: String,
    pub scores: HashMap<String, f32>,
}

impl EpisodeScores {
    pub fn get(&self, video_id: &str) -> Option<f32> {
        self.scores.get(video_id).copied().filter(|&s| s > 0.0)
    }

    /// Whether enough is rated to be worth a view of its own: at least half
    /// of the aired episodes, specials aside.
    pub fn covers(&self, meta: &Meta) -> bool {
        let today = i64::try_from(rlex_core::store::now() / 86_400).unwrap_or(i64::MAX);
        let aired = meta.videos.iter().filter(|v| {
            v.season.is_some_and(|s| s > 0) && aired_day(v).is_none_or(|day| day <= today)
        });
        let (mut all, mut rated) = (0, 0);
        for video in aired {
            all += 1;
            rated += usize::from(self.get(&video.id).is_some());
        }
        all > 0 && rated * 2 >= all
    }
}

impl Detail {
    pub fn score(&self, video_id: &str) -> Option<f32> {
        self.scores.as_ref()?.get(video_id)
    }
}

impl App {
    /// Asks for a series' episode scores. The sheet does without if none come.
    pub fn load_episode_scores(&mut self, id: u64, meta: &Meta) {
        if !is_imdb_id(&meta.id) {
            return;
        }
        let work = tvmaze_scores(meta.id.clone(), meta.videos.clone());
        self.bg.run(work, move |s, scores, _| match scores {
            Ok(scores) => {
                if let Some(d) = s.detail_mut(id) {
                    d.scores = Some(scores);
                }
            }
            Err(err) => log::warn!("episode ratings: {err:#}"),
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

// Where scores come from

async fn tvmaze_scores(imdb_id: String, videos: Vec<Video>) -> anyhow::Result<EpisodeScores> {
    let http = http_client();
    let get = async |url: String| -> anyhow::Result<Value> {
        Ok(http
            .get(url)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    let show = get(format!("{TVMAZE}/lookup/shows?imdb={imdb_id}")).await?;
    let id = show["id"].as_u64().context("TVmaze gave no show id")?;
    let list = get(format!("{TVMAZE}/shows/{id}/episodes?specials=1")).await?;
    Ok(EpisodeScores {
        source: "TVmaze".to_string(),
        scores: align(&videos, &parse_tvmaze(&list)),
    })
}

/// One episode as TVmaze lists it.
struct Listed {
    season: u32,
    /// Specials have none.
    number: Option<u32>,
    day: Option<i64>,
    /// 0 when nobody has rated it.
    score: f32,
}

fn parse_tvmaze(body: &Value) -> Vec<Listed> {
    let small = |v: &Value| v.as_u64().and_then(|n| u32::try_from(n).ok());
    body.as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            Some(Listed {
                season: small(&e["season"])?,
                number: small(&e["number"]),
                day: e["airdate"].as_str().and_then(day_number),
                score: e["rating"]["average"].as_f64().unwrap_or(0.0) as f32,
            })
        })
        .collect()
}

/// Pairs the catalog's episodes with the listed ones. First by season and
/// number, when their air dates are within a day. The two number long-running
/// shows differently, so the rest pair by air date: a day's episodes go
/// together when both sides have as many.
fn align(videos: &[Video], listed: &[Listed]) -> HashMap<String, f32> {
    let numbered: HashMap<(u32, u32), usize> = listed
        .iter()
        .enumerate()
        .filter_map(|(i, e)| Some(((e.season, e.number?), i)))
        .collect();
    let mut claimed = vec![false; listed.len()];
    let mut pairs = Vec::new();
    let mut rest = Vec::new();
    for video in videos {
        let day = aired_day(video);
        let same = video
            .season
            .zip(video.episode_number())
            .and_then(|key| numbered.get(&key).copied())
            .filter(|&i| {
                day.zip(listed[i].day)
                    .is_none_or(|(a, b)| a.abs_diff(b) <= 1)
            });
        match same {
            Some(i) => {
                claimed[i] = true;
                pairs.push((video, i));
            }
            None => rest.push(video),
        }
    }
    // The same day first; then TVmaze's local date a day behind, or ahead.
    for offset in [0, -1, 1] {
        let mut days: BTreeMap<(bool, i64), Vec<&Video>> = BTreeMap::new();
        for video in &rest {
            if let Some(day) = aired_day(video) {
                let special = video.season == Some(0);
                days.entry((special, day)).or_default().push(video);
            }
        }
        for ((special, day), mut group) in days {
            let mut found: Vec<usize> = (0..listed.len())
                .filter(|&i| {
                    !claimed[i]
                        && listed[i].number.is_none() == special
                        && listed[i].day == Some(day + offset)
                })
                .collect();
            if found.len() != group.len() {
                continue;
            }
            group.sort_by_key(|v| (v.season, v.episode_number()));
            found.sort_by_key(|&i| (listed[i].season, listed[i].number));
            for (video, i) in group.into_iter().zip(found) {
                claimed[i] = true;
                pairs.push((video, i));
                rest.retain(|v| v.id != video.id);
            }
        }
    }
    pairs
        .into_iter()
        .filter(|&(_, i)| listed[i].score > 0.0)
        .map(|(video, i)| (video.id.clone(), listed[i].score))
        .collect()
}

fn aired_day(video: &Video) -> Option<i64> {
    video.released.as_deref().and_then(day_number)
}

/// Days from 1970-01-01 to the date `text` starts with (`2008-01-20…`).
fn day_number(text: &str) -> Option<i64> {
    let mut parts = text
        .get(..10)?
        .splitn(3, '-')
        .map(|p| p.parse::<i64>().ok());
    let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Howard Hinnant's `days_from_civil`: years run from March.
    let year = if month <= 2 { year - 1 } else { year };
    let (era, of_era) = (year.div_euclid(400), year.rem_euclid(400));
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    Some(era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468)
}

// The view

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
pub fn heatmap(s: &App, d: &Detail, meta: &Meta, width: f32) -> El {
    let th = t();
    let seasons: Vec<(u32, Vec<&Video>)> = meta
        .seasons()
        .into_iter()
        .map(|n| (n, meta.episodes(n)))
        .collect();
    let all = || seasons.iter().flat_map(|(_, episodes)| episodes);
    let Some(range) = Range::of(all().filter_map(|v| d.score(&v.id))) else {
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
                    .children(
                        chunk
                            .iter()
                            .map(|video| score_cell(s, d, video, range, cell)),
                    )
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
        grid = grid.child(summary_row(d, season, episodes, range, cell, open));
        if open {
            grid = grid.child(numbers()).children(chunks(season, episodes));
        }
    }

    let source = d.scores.as_ref().map_or("", |s| s.source.as_str());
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
            text(format!("Ratings from {source}"))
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
    d: &Detail,
    season: u32,
    episodes: &[&Video],
    range: Range,
    cell: f32,
    open: bool,
) -> El {
    let th = t();
    let id = d.id;
    let scores: Vec<f32> = episodes.iter().filter_map(|v| d.score(&v.id)).collect();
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

fn score_cell(s: &App, d: &Detail, video: &Video, range: Range, width: f32) -> El {
    let id = d.id;
    let score = d.score(&video.id);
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
    if s.core.watch.get(&video.id).is_some_and(|e| e.watched) {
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
    use serde_json::json;

    fn videos(list: &[(u32, u32, &str)]) -> Vec<Video> {
        let videos: Vec<Value> = list
            .iter()
            .map(|(season, episode, released)| {
                json!({"id": format!("tt1:{season}:{episode}"), "season": season,
                       "episode": episode, "released": released})
            })
            .collect();
        serde_json::from_value(Value::Array(videos)).unwrap()
    }

    fn listed(list: &[(u32, Option<u32>, &str, Option<f64>)]) -> Vec<Listed> {
        let list: Vec<Value> = list
            .iter()
            .map(|(season, number, airdate, average)| {
                json!({"season": season, "number": number, "airdate": airdate,
                       "rating": {"average": average}})
            })
            .collect();
        parse_tvmaze(&Value::Array(list))
    }

    fn scored(aligned: &HashMap<String, f32>) -> Vec<(&str, f32)> {
        let mut all: Vec<_> = aligned.iter().map(|(k, &v)| (k.as_str(), v)).collect();
        all.sort_by(|a, b| a.0.cmp(b.0));
        all
    }

    #[test]
    fn dates_count_days_from_1970() {
        assert_eq!(day_number("1970-01-01"), Some(0));
        assert_eq!(day_number("2000-03-01T14:15:00.000Z"), Some(11_017));
        assert_eq!(
            day_number("2024-03-01").unwrap() - day_number("2024-02-28").unwrap(),
            2
        );
        for bad in ["", "2024", "2024-13-01", "soon enough"] {
            assert_eq!(day_number(bad), None, "{bad}");
        }
    }

    #[test]
    fn episodes_align_by_number_within_a_day_and_skip_the_unrated() {
        let ours = videos(&[
            (1, 1, "2008-01-21T05:00:00.000Z"),
            (1, 2, "2008-01-28T05:00:00.000Z"),
            (1, 3, "2008-02-11T05:00:00.000Z"),
        ]);
        let theirs = listed(&[
            (1, Some(1), "2008-01-20", Some(8.2)),
            (1, Some(2), "2008-01-28", None),
            // The same number, a season's break away: something else.
            (1, Some(3), "2009-05-01", Some(5.0)),
        ]);
        assert_eq!(scored(&align(&ours, &theirs)), [("tt1:1:1", 8.2)]);
    }

    #[test]
    fn differently_numbered_shows_align_by_air_date() {
        let ours = videos(&[
            (2, 1, "2001-03-07T14:15:00.000Z"),
            (2, 2, "2001-03-14T14:15:00.000Z"),
            // Two at once, a day after TVmaze's date.
            (2, 3, "2001-03-22T01:00:00.000Z"),
            (2, 4, "2001-03-22T01:00:00.000Z"),
            // Two that day here, one there: no telling which.
            (2, 5, "2001-04-04T14:15:00.000Z"),
            (2, 6, "2001-04-04T14:15:00.000Z"),
        ]);
        let theirs = listed(&[
            (2001, Some(40), "2001-03-07", Some(7.1)),
            (2001, Some(41), "2001-03-14", Some(7.2)),
            (2001, Some(43), "2001-03-21", Some(7.4)),
            (2001, Some(42), "2001-03-21", Some(7.3)),
            (2001, Some(44), "2001-04-04", Some(7.5)),
            (2001, None, "2001-03-07", Some(1.0)),
        ]);
        assert_eq!(
            scored(&align(&ours, &theirs)),
            [
                ("tt1:2:1", 7.1),
                ("tt1:2:2", 7.2),
                ("tt1:2:3", 7.3),
                ("tt1:2:4", 7.4)
            ]
        );
    }

    #[test]
    fn half_of_the_aired_episodes_must_be_rated() {
        let meta: Meta = serde_json::from_value(json!({
            "id": "tt1", "type": "series", "name": "Show",
            "videos": [
                {"id": "a", "season": 1, "episode": 1, "released": "2008-01-01"},
                {"id": "b", "season": 1, "episode": 2, "released": "2008-01-08"},
                {"id": "c", "season": 1, "episode": 3, "released": "2008-01-15"},
                {"id": "later", "season": 2, "episode": 1, "released": "2999-01-01"},
                {"id": "extra", "season": 0, "episode": 1, "released": "2008-01-01"},
            ]
        }))
        .unwrap();
        let with = |rated: &[(&str, f32)]| EpisodeScores {
            source: "TVmaze".into(),
            scores: rated.iter().map(|&(k, v)| (k.to_string(), v)).collect(),
        };
        assert!(!with(&[("a", 8.0), ("b", 0.0), ("extra", 9.0)]).covers(&meta));
        assert!(with(&[("a", 8.0), ("b", 7.0)]).covers(&meta));
        assert_eq!(with(&[("a", 0.0)]).get("a"), None);
    }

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
