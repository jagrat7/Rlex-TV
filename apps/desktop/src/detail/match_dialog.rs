//! Find match and Fix match: pick the title that files on this computer are,
//! when the scan found none or the wrong one.

use std::collections::HashSet;
use std::path::PathBuf;

use rune::{Color, Cursor, El, Key, SurfaceFit, TextEdit, Transition, col, el, row, text};
use rune_kit::TextInput;

use crate::app::detail::Detail;
use crate::app::images::px;
use crate::app::theme::{float_shadow, t, ty};
use crate::app::widgets::{Button, Size, Tone, Variant, busy, dotted, error_text, muted, tag};
use crate::app::{App, DetailTarget, Load, icons};
use rlex_core::library::{Library, LocalFile, Match, match_files};
use rlex_core::ratings::is_imdb_id;
use rlex_core::state::CatalogRow;

/// The most titles offered for one search.
const MOST: usize = 8;
/// A result's height, with the gap under it.
const ROW_H: f32 = 72.0;

/// The dialog over a sheet.
#[derive(Default)]
pub enum MatchDialog {
    #[default]
    Closed,
    Open(Box<MatchSearch>),
}

pub struct MatchSearch {
    pub query: TextEdit,
    pub found: Load<Vec<MatchCandidate>>,
    /// Which request is wanted, so a late answer to an earlier one is dropped.
    asked: u64,
    /// Whether the automatic match is being looked up.
    pub applying: bool,
}

/// A title the files could be.
#[derive(Clone, Debug, PartialEq)]
pub struct MatchCandidate {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub year: Option<String>,
    pub poster: Option<String>,
    pub background: Option<String>,
    /// Why it looks like the one.
    pub reason: Option<String>,
}

/// What the files are to be matched with.
#[derive(Clone, Debug)]
pub enum MatchChoice {
    Title(MatchCandidate),
    /// Leave them as their names say, and don't look them up again.
    Unmatched,
    /// Whatever a scan would find.
    Automatic,
}

impl App {
    /// The files on this computer of a title. Ones on other computers are
    /// theirs to match.
    fn own_files(&self, meta_id: &str) -> Vec<&LocalFile> {
        self.core
            .library
            .files
            .iter()
            .filter(|f| f.remote.is_none() && f.meta_id() == meta_id)
            .collect()
    }

    fn match_search_mut(&mut self, id: u64) -> Option<&mut MatchSearch> {
        match &mut self.detail_mut(id)?.match_dialog {
            MatchDialog::Open(search) => Some(search),
            MatchDialog::Closed => None,
        }
    }

    /// Opens the dialog, searching for what the file names say.
    pub fn open_match_dialog(&mut self, id: u64) {
        let Some(d) = self.nav.details.iter().find(|d| d.id == id) else {
            return;
        };
        // The files' own title: a wrong match's name would only find it again.
        let name = self
            .own_files(&d.target.id)
            .first()
            .map(|f| f.parsed.title.clone())
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| d.target.name.clone());
        let mut query = TextEdit::new(name);
        query.focused = true;
        query.set_selection(0, query.text.len());
        if let Some(d) = self.detail_mut(id) {
            d.match_dialog = MatchDialog::Open(Box::new(MatchSearch {
                query,
                found: Load::Ready(Vec::new()),
                asked: 0,
                applying: false,
            }));
        }
        self.search_match_candidates(id);
    }

    pub fn close_match_dialog(&mut self, id: u64) {
        if let Some(d) = self.detail_mut(id) {
            d.match_dialog = MatchDialog::Closed;
        }
    }

    /// Looks for titles named what's in the box.
    pub fn search_match_candidates(&mut self, id: u64) {
        let asked = self.next_id();
        let Some(d) = self.nav.details.iter().find(|d| d.id == id) else {
            return;
        };
        let kind = d.target.kind.clone();
        let parsed = self
            .own_files(&d.target.id)
            .first()
            .map(|f| (f.parsed.title.clone(), f.parsed.year));
        let Some(search) = self.match_search_mut(id) else {
            return;
        };
        if search.applying {
            return;
        }
        // Numbered even when nothing's asked, so a late answer can't come back.
        search.asked = asked;
        let query = search.query.text.trim().to_string();
        if query.is_empty() {
            search.found = Load::Ready(Vec::new());
            return;
        }
        search.found = Load::Loading;
        let work = self.core.search(&query);
        self.bg.run(work, move |s, rows, _| {
            if let Some(search) = s.match_search_mut(id)
                && search.asked == asked
            {
                let found = rows.map(|rows| candidates(rows, &kind, parsed.as_ref()));
                search.found = Load::from_result(found);
            }
        });
    }

    /// Emptying the box takes the results away with what was in it.
    fn match_query_changed(&mut self, id: u64) {
        if self
            .match_search_mut(id)
            .is_some_and(|search| search.query.text.trim().is_empty())
        {
            self.search_match_candidates(id);
        }
    }

    /// Matches this computer's files of the sheet's title as chosen, and
    /// shows the title they now belong to in its place.
    pub fn apply_local_match(&mut self, id: u64, choice: MatchChoice) {
        let Some(d) = self.nav.details.iter().find(|d| d.id == id) else {
            return;
        };
        let files: Vec<LocalFile> = self.own_files(&d.target.id).into_iter().cloned().collect();
        if files.is_empty() {
            return;
        }
        if self.core.scanning {
            // The scan would put back what it started with.
            self.toast_info("The library is being scanned. Try again when it's done.");
            return;
        }
        match choice {
            MatchChoice::Title(found) => {
                let matched = Match {
                    id: found.id,
                    kind: found.kind,
                    name: found.name,
                    poster: found.poster,
                    background: found.background,
                    year: found.year,
                };
                let changes = files
                    .into_iter()
                    .map(|f| (f.path, Some(matched.clone())))
                    .collect();
                self.set_matches(id, changes, &HashSet::new());
            }
            MatchChoice::Unmatched => {
                let misses = files.iter().map(|f| f.cluster.clone()).collect();
                let changes = files.into_iter().map(|f| (f.path, None)).collect();
                self.set_matches(id, changes, &misses);
            }
            MatchChoice::Automatic => self.look_up_match(id, files),
        }
    }

    /// Asks Cinemeta about the files as a first scan would.
    fn look_up_match(&mut self, id: u64, files: Vec<LocalFile>) {
        let asked = self.next_id();
        let Some(search) = self.match_search_mut(id) else {
            return;
        };
        search.asked = asked;
        search.applying = true;
        let mut trial = Library {
            files: files
                .into_iter()
                .map(|f| LocalFile { matched: None, ..f })
                .collect(),
            ..Library::default()
        };
        let client = self.core.client.clone();
        let work = async move {
            match_files(&client, &mut trial).await;
            trial
        };
        self.bg.run(work, move |s, trial, _| {
            // Cancelled while it looked.
            let Some(search) = s.match_search_mut(id).filter(|m| m.asked == asked) else {
                return;
            };
            search.applying = false;
            if s.core.scanning {
                return s.toast_info("The library is being scanned. Try again when it's done.");
            }
            // Only files Cinemeta answered about: a lookup that failed
            // leaves its file as it was.
            let Library { files, misses, .. } = trial;
            let changes: Vec<_> = files
                .into_iter()
                .filter(|f| f.matched.is_some() || misses.contains(&f.cluster))
                .map(|f| (f.path, f.matched))
                .collect();
            if changes.is_empty() {
                return s.toast_error("Couldn't look up an automatic match.");
            }
            s.set_matches(id, changes, &misses);
        });
    }

    /// Writes each file's match into the library. `misses` are the clusters
    /// scans shouldn't look up again.
    fn set_matches(
        &mut self,
        id: u64,
        changes: Vec<(PathBuf, Option<Match>)>,
        misses: &HashSet<String>,
    ) {
        let mut library = self.core.library.clone();
        for (path, matched) in &changes {
            let Some(file) = library.files.iter_mut().find(|f| f.path == *path) else {
                continue;
            };
            file.matched = matched.clone();
            if misses.contains(&file.cluster) {
                library.misses.insert(file.cluster.clone());
            } else {
                library.misses.remove(&file.cluster);
            }
        }
        if let Err(err) = self.core.save_and_set_library(library) {
            // The dialog stays, to try again.
            return self.toast_error(format!("Couldn't save the match: {err:#}"));
        }
        let target = changes
            .first()
            .and_then(|(path, _)| self.core.library.files.iter().find(|f| f.path == *path))
            .and_then(|f| self.core.library_title(&f.meta_id()))
            .map(|title| DetailTarget::from_title(&title));
        self.close_match_dialog(id);
        if let Some(target) = target {
            self.swap_sheet(id, target);
        }
    }

    /// Puts a sheet about `target` where sheet `id` is.
    fn swap_sheet(&mut self, id: u64, target: DetailTarget) {
        let Some(at) = self.nav.details.iter().position(|d| d.id == id) else {
            return;
        };
        if self.nav.details[at].target == target {
            return;
        }
        self.open_detail(target);
        if let Some(new) = self.nav.details.pop() {
            self.nav.details[at] = new;
        }
    }
}

/// Cinemeta's movies and series from a search, taking turns, the title's own
/// kind first. `parsed` is the title and year the file names give.
fn candidates(
    mut rows: Vec<CatalogRow>,
    kind: &str,
    parsed: Option<&(String, Option<u16>)>,
) -> Vec<MatchCandidate> {
    rows.sort_by_key(|row| row.items.first().is_none_or(|m| m.kind != kind));
    let longest = rows.iter().map(|r| r.items.len()).max().unwrap_or(0);
    let mut seen = HashSet::new();
    (0..longest)
        .flat_map(|i| rows.iter().filter_map(move |row| row.items.get(i)))
        .filter(|m| is_imdb_id(&m.id) && matches!(m.kind.as_str(), "movie" | "series"))
        .filter(|m| seen.insert(m.id.clone()))
        .take(MOST)
        .map(|m| {
            let year = m.year_label().map(str::to_string);
            MatchCandidate {
                reason: parsed
                    .and_then(|(title, wanted)| reason(&m.name, year.as_deref(), title, *wanted)),
                id: m.id.clone(),
                kind: m.kind.clone(),
                name: m.name.clone(),
                year,
                poster: m.poster.clone(),
                background: m.background.clone(),
            }
        })
        .collect()
}

/// What a result has in common with the file names.
fn reason(name: &str, year: Option<&str>, title: &str, wanted: Option<u16>) -> Option<String> {
    let plain = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let same_name = plain(name) == plain(title);
    let same_year =
        wanted.is_some() && year.and_then(|y| y.get(..4)).and_then(|y| y.parse().ok()) == wanted;
    let reason = match (same_name, same_year) {
        (true, true) => "Same title and year",
        (true, false) => "Same title",
        (false, true) => "Same year",
        (false, false) => return None,
    };
    Some(reason.to_string())
}

/// "Find match" on a title that matched nothing, "Fix match" on one that did;
/// nothing when none of its files are on this computer.
pub fn button(s: &App, d: &Detail) -> Option<El> {
    if s.own_files(&d.target.id).is_empty() {
        return None;
    }
    let id = d.id;
    let (label, variant) = if d.target.is_local() {
        ("Find match", Variant::Outline)
    } else {
        ("Fix match", Variant::Ghost)
    };
    let button = Button::new(label)
        .with_icon(&icons::SEARCH)
        .variant(variant)
        .size(Size::Small)
        .key("match")
        .on_press(move |s: &mut App, _| s.open_match_dialog(id))
        .build();
    Some(row().child(button))
}

/// The dialog over sheet `d`, when it's open.
pub fn dialog(s: &App, d: &Detail, window_h: f32, scale: f32) -> Option<El> {
    let MatchDialog::Open(search) = &d.match_dialog else {
        return None;
    };
    let th = t();
    let id = d.id;
    let title = if d.target.is_local() {
        "Find match"
    } else {
        "Fix match"
    };
    let applying = search.applying;
    let field = TextInput::new(&search.query)
        .placeholder("Title of the movie or show")
        .label("Title")
        .leading_icon(&icons::SEARCH)
        .width(None)
        .height(34.0)
        .disabled(applying)
        .on_edit_opt(move |s: &mut App| s.match_search_mut(id).map(|m| &mut m.query))
        .on_change(move |s: &mut App, _| s.match_query_changed(id))
        // Esc closes the dialog rather than only leaving the box.
        .on_key(move |s: &mut App, ev, _| {
            let escape = ev.key == Key::Escape;
            if escape {
                s.close_match_dialog(id);
            }
            escape
        })
        .on_submit(move |s: &mut App, _| s.search_match_candidates(id))
        .build(&th.kit)
        .key("match-field")
        .grow(1.0);

    // Room for the rows there are, scrolling past what the window holds.
    let room = |rows: usize| (rows as f32 * ROW_H).min((window_h - 260.0).max(ROW_H));
    let results = match &search.found {
        _ if applying => busy("Looking up the automatic match…"),
        Load::Loading => busy("Searching…"),
        Load::Failed(err) => error_text(format!("Couldn't search: {err}")),
        _ if search.query.text.trim().is_empty() => muted("Type a title to search."),
        Load::Ready(found) if found.is_empty() => {
            muted("Nothing found. Try another spelling of the title.")
        }
        Load::Ready(found) => {
            // Clear of the scroll bar.
            let list = col()
                .w_full()
                .gap(4.0)
                .pr(12.0)
                .children(found.iter().map(|c| candidate_row(s, id, c, scale)));
            el().w_full()
                .h(room(found.len()))
                .child(crate::app::scroll::scroll_area(
                    "match-results",
                    list,
                    |_| {},
                ))
        }
    };

    let count = s.own_files(&d.target.id).len();
    let footer = row()
        .w_full()
        .gap(8.0)
        .pt(4.0)
        .center_y()
        .child(
            text(format!(
                "Applies to {count} local {}",
                if count == 1 { "file" } else { "files" }
            ))
            .font(ty::CAPTION)
            .color(th.muted)
            .grow(1.0)
            .shrink(),
        )
        .child(
            Button::new("Keep unmatched")
                .variant(Variant::Ghost)
                .disabled(applying)
                .on_press(move |s: &mut App, _| s.apply_local_match(id, MatchChoice::Unmatched))
                .build(),
        )
        .child(
            Button::new("Use automatic match")
                .disabled(applying)
                .on_press(move |s: &mut App, _| s.apply_local_match(id, MatchChoice::Automatic))
                .build(),
        )
        .child(
            Button::new("Cancel")
                .variant(Variant::Ghost)
                .on_press(move |s: &mut App, _| s.close_match_dialog(id))
                .build(),
        );

    let panel = col()
        .key("match-dialog")
        .w(600.0)
        .padding(20.0)
        .gap(14.0)
        .radius(14.0)
        .fill(th.raised)
        .border(1.0, th.line)
        .box_shadow(float_shadow())
        .role("dialog")
        .label(title)
        .modal(true, move |s: &mut App| s.close_match_dialog(id))
        .transition(Transition::scale(0.96).combined(Transition::opacity()))
        .child(text(title).font(ty::HEADING).color(th.text))
        .child(
            row().w_full().gap(8.0).center_y().child(field).child(
                Button::new("Search")
                    .variant(Variant::Accent)
                    .disabled(applying)
                    .on_press(move |s: &mut App, _| s.search_match_candidates(id))
                    .build(),
            ),
        )
        .child(results)
        .child(footer);
    Some(
        el().key("match-layer")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center()
            .fill(Color::BLACK.alpha(0.55))
            .transition(Transition::opacity())
            .child(panel),
    )
}

/// One candidate: pressing it matches the files with it.
fn candidate_row(s: &App, id: u64, found: &MatchCandidate, scale: f32) -> El {
    let th = t();
    let (w, h) = (40.0, 60.0);
    let mut poster = el()
        .w(w)
        .h(h)
        .radius(6.0)
        .clip_rounded(6.0)
        .fill(th.raised2);
    if let Some(url) = &found.poster {
        let art = s.images.get(url, px([w, h], scale));
        if !art.failed {
            poster = poster.child(
                el().w_full()
                    .h_full()
                    .pixels_fit(&art.pixels, SurfaceFit::Fill),
            );
        }
    }
    let (kind, tone) = match found.kind.as_str() {
        "series" => ("Series", Tone::Info),
        _ => ("Movie", Tone::Neutral),
    };
    let facts = dotted([found.year.clone(), found.reason.clone()]);
    let choice = MatchChoice::Title(found.clone());
    row()
        .key(format!("match-{}", found.id))
        .w_full()
        .h(ROW_H - 4.0)
        .px(8.0)
        .gap(12.0)
        .center_y()
        .radius(10.0)
        .hover(th.hover)
        .cursor(Cursor::Pointer)
        .role("button")
        .label(dotted([Some(found.name.clone()), found.year.clone()]))
        .focusable(true)
        .on_press(move |s: &mut App| s.apply_local_match(id, choice.clone()))
        .child(poster)
        .child(
            col()
                .gap(3.0)
                .grow(1.0)
                .shrink()
                .child(
                    text(found.name.clone())
                        .font(ty::LABEL)
                        .color(th.text)
                        .truncate(),
                )
                .child(text(facts).font(ty::CAPTION).color(th.muted).truncate()),
        )
        .child(tag(kind, tone))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rlex_core::addons::Meta;

    fn metas(list: &[(&str, &str, &str, &str)]) -> CatalogRow {
        let items: Vec<Meta> = list
            .iter()
            .map(|(id, kind, name, year)| {
                serde_json::from_value(serde_json::json!({
                    "id": id, "type": kind, "name": name, "releaseInfo": year
                }))
                .unwrap()
            })
            .collect();
        CatalogRow {
            title: String::new(),
            items,
        }
    }

    #[test]
    fn candidates_take_turns_with_the_titles_own_kind_first() {
        let movies = metas(&[
            ("tt1", "movie", "Dune", "2021"),
            ("tt2", "movie", "Dune", "1984"),
            ("kitsu:3", "movie", "Elsewhere", "2000"),
        ]);
        let series = metas(&[
            ("tt4", "series", "Dune: Prophecy", "2024–"),
            ("tt1", "movie", "Dune", "2021"),
        ]);
        let parsed = ("dune".to_string(), Some(2021));
        let found = candidates(vec![series, movies], "movie", Some(&parsed));
        let shown: Vec<_> = found
            .iter()
            .map(|c| (c.id.as_str(), c.reason.as_deref()))
            .collect();
        assert_eq!(
            shown,
            [
                ("tt1", Some("Same title and year")),
                ("tt4", None),
                ("tt2", Some("Same title")),
            ]
        );
    }

    #[test]
    fn at_most_eight_are_offered() {
        let many: Vec<(String, String)> = (0..20)
            .map(|i| (format!("tt{i}"), format!("Title {i}")))
            .collect();
        let many: Vec<_> = many
            .iter()
            .map(|(id, name)| (id.as_str(), "movie", name.as_str(), "2000"))
            .collect();
        assert_eq!(candidates(vec![metas(&many)], "movie", None).len(), MOST);
    }
}
