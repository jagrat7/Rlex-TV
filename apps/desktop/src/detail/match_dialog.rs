//! Find match and Fix match: pick the title that files on this computer are,
//! when the scan found none or the wrong one.

use rune::{Color, Cursor, El, Key, SurfaceFit, TextEdit, Transition, col, el, row, text};
use rune_kit::TextInput;

use crate::app::detail::Detail;
use crate::app::images::px;
use crate::app::theme::{float_shadow, t, ty};
use crate::app::widgets::{Button, Size, Tone, Variant, busy, dotted, error_text, muted, tag};
use crate::app::{App, DetailTarget, Load, icons};
use rlex_core::library::{Library, LocalFile, Match, MatchRule, MatchSuggestion, match_files};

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
    pub found: Load<Vec<MatchSuggestion>>,
    /// Which request is wanted, so a late answer to an earlier one is dropped.
    asked: u64,
    /// Whether the automatic match is being looked up.
    pub applying: bool,
}

/// What the files are to be matched with.
#[derive(Clone, Debug)]
pub enum MatchChoice {
    Title(Match),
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
        let work = self.core.suggest_matches(&query, Some(&kind));
        self.bg.run(work, move |s, found, _| {
            if let Some(search) = s.match_search_mut(id)
                && search.asked == asked
            {
                search.found = Load::from_result(found.map(|mut found| {
                    if let Some((title, year)) = &parsed {
                        found
                            .iter_mut()
                            .filter(|f| f.reason.is_none())
                            .for_each(|f| f.reason = reason(&f.matched, title, *year));
                    }
                    found
                }));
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
        let meta_id = d.target.id.clone();
        let files: Vec<LocalFile> = self.own_files(&meta_id).into_iter().cloned().collect();
        if files.is_empty() {
            return;
        }
        if self.core.scanning {
            // The scan would put back what it started with.
            self.toast_info("The library is being scanned. Try again when it's done.");
            return;
        }
        let to = match choice {
            MatchChoice::Title(found) => Some(found),
            MatchChoice::Unmatched => None,
            MatchChoice::Automatic => return self.look_up_match(id, files),
        };
        let rules = self.core.new_match_rules(&meta_id, to.as_ref());
        let applied = self.core.apply_match_rules(rules);
        self.matched(id, &files, applied);
    }

    /// Asks about the files as a first scan would, leaving out what the user
    /// chose for them.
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
            s.use_automatic_match(id, trial);
        });
    }

    /// Takes what an automatic lookup of a sheet's files came to, in place of
    /// the user's own choice.
    pub(crate) fn use_automatic_match(&mut self, id: u64, trial: Library) {
        let Some(d) = self.nav.details.iter().find(|d| d.id == id) else {
            return;
        };
        let meta_id = d.target.id.clone();
        // A lookup that failed is neither a match nor a miss.
        let answered = |f: &LocalFile| f.matched.is_some() || trial.knows_no_match(f);
        if !trial.files.iter().any(answered) {
            return self.toast_error("Couldn't look up an automatic match.");
        }
        let applied = self.core.clear_match_rules(&meta_id).and_then(|_| {
            let mut library = self.core.library.clone();
            library.take_matches(&trial);
            self.core.save_and_set_library(library)
        });
        self.matched(id, &trial.files, applied);
    }

    /// Shows what the files now belong to, or why they don't.
    fn matched(&mut self, id: u64, files: &[LocalFile], applied: anyhow::Result<()>) {
        if let Err(err) = applied {
            // The dialog stays, to try again.
            return self.toast_error(format!("Couldn't save the match: {err:#}"));
        }
        let library = &self.core.library;
        let target = files
            .first()
            .and_then(|file| library.files.iter().find(|f| f.path == file.path))
            .and_then(|f| library.title(&f.meta_id()))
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

/// What a result has in common with the file names.
fn reason(found: &Match, title: &str, wanted: Option<u16>) -> Option<String> {
    let plain = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let year = || found.year.as_deref()?.get(..4)?.parse().ok();
    let same_name = plain(&found.name) == plain(title);
    let same_year = wanted.is_some() && year() == wanted;
    let reason = match (same_name, same_year) {
        (true, true) => "Same title and year",
        (true, false) => "Same title",
        (false, true) => "Same year",
        (false, false) => return None,
    };
    Some(reason.to_string())
}

/// What the user chose for a title's files before, if anything.
fn chosen(rules: &[MatchRule]) -> Option<String> {
    let newest = rules.iter().max_by_key(|rule| rule.at)?;
    Some(match &newest.to {
        Some(title) => format!("You matched this with {}.", title.name),
        None => "You chose to keep this unmatched.".to_string(),
    })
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
    let room = |rows: usize| (rows as f32 * ROW_H).min((window_h - 290.0).max(ROW_H));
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
                    0.0,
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
        .children(
            chosen(&s.core.rules_for_title(&d.target.id))
                .map(|chosen| text(chosen).font(ty::CAPTION).color(th.muted)),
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
fn candidate_row(s: &App, id: u64, suggestion: &MatchSuggestion, scale: f32) -> El {
    let th = t();
    let found = &suggestion.matched;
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
    let facts = dotted([found.year.clone(), suggestion.reason.clone()]);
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

    fn title(name: &str, year: Option<&str>) -> Match {
        Match {
            id: "tt1".into(),
            kind: "movie".into(),
            name: name.into(),
            poster: None,
            background: None,
            year: year.map(String::from),
        }
    }

    #[test]
    fn a_result_says_what_it_shares_with_the_file() {
        for (name, year, wanted, says) in [
            (
                "Dune",
                Some("2021"),
                Some(2021),
                Some("Same title and year"),
            ),
            ("DUNE!", Some("1984"), Some(2021), Some("Same title")),
            ("Dune", None, None, Some("Same title")),
            (
                "Dune: Prophecy",
                Some("2021–"),
                Some(2021),
                Some("Same year"),
            ),
            ("Arrival", Some("2016"), None, None),
        ] {
            let said = reason(&title(name, year), "dune", wanted);
            assert_eq!(said.as_deref(), says, "{name}");
        }
    }

    #[test]
    fn the_newest_choice_is_the_one_shown() {
        let rule = |at, to: Option<Match>| MatchRule {
            at,
            ..MatchRule::new("/films".into(), "Dune", to)
        };
        assert_eq!(chosen(&[]), None);
        let rules = [rule(1, None), rule(2, Some(title("Dune", None)))];
        assert_eq!(
            chosen(&rules).as_deref(),
            Some("You matched this with Dune.")
        );
        let kept = chosen(&rules[..1]).unwrap();
        assert!(kept.contains("unmatched"));
    }
}
