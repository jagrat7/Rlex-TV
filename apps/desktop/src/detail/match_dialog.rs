//! Find match and Fix match: pick the title that files on this computer are,
//! and the season they go in, when the scan found none or the wrong one.

mod view;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use rune::TextEdit;

use crate::app::{App, DetailTarget, Load};
pub use view::{button, dialog};

use rlex_core::addons::Meta;
use rlex_core::library::{Library, LocalFile, Match, MatchRule, MatchSuggestion, Place};

/// The most groups of files offered; a few rows' worth.
const MOST_SCOPES: usize = 10;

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
    /// What can be matched on its own. The files are named, not the title they
    /// were in: a scan can move them to another while the dialog is up.
    scopes: Vec<Scope>,
    scope: usize,
    /// The show whose seasons there are to choose from, once asked for.
    pub seasons: Option<(Match, Load<Box<Meta>>)>,
}

/// Some of a title's files, to match together.
#[derive(Debug, PartialEq)]
struct Scope {
    label: String,
    files: HashSet<PathBuf>,
}

/// What the files are to be matched with.
#[derive(Clone, Debug)]
pub enum MatchChoice {
    /// A title, and the season of it if that's not what the names say.
    Title(Match, Option<u32>),
    /// Leave them as their names say, and don't look them up again.
    Unmatched,
    /// Whatever a scan would find.
    Automatic,
}

impl App {
    /// The files on this computer of a title. Ones on other computers are
    /// theirs to match.
    fn own_files(&self, meta_id: &str) -> Vec<&LocalFile> {
        self.collection
            .library()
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

    /// Opens the dialog for a sheet's files, or first of all for `one` of them,
    /// searching for what the file names say.
    pub fn open_match_dialog(&mut self, id: u64, one: Option<&Path>) {
        let Some(d) = self.nav.details.iter().find(|d| d.id == id) else {
            return;
        };
        let files = self.own_files(&d.target.id);
        // The files' own title: a wrong match's name would only find it again.
        let name = match one {
            Some(one) => files.iter().find(|f| f.path == one),
            None => files.first(),
        }
        .map(|f| match one {
            // Its folder's may be the wrong one.
            Some(_) => f.parsed.own_name().to_string(),
            None => f.parsed.title.clone(),
        })
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| d.target.name.clone());
        let scopes = scopes(&files, one);
        let mut query = TextEdit::new(name);
        query.focused = true;
        query.set_selection(0, query.text.len());
        if let Some(d) = self.detail_mut(id) {
            d.match_dialog = MatchDialog::Open(Box::new(MatchSearch {
                query,
                found: Load::Ready(Vec::new()),
                asked: 0,
                applying: false,
                scopes,
                scope: 0,
                seasons: None,
            }));
        }
        self.search_match_candidates(id);
    }

    pub fn close_match_dialog(&mut self, id: u64) {
        if let Some(d) = self.detail_mut(id) {
            d.match_dialog = MatchDialog::Closed;
        }
        self.follow_files(id);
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
        let work = self.catalog.suggest_matches(&query, Some(&kind));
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

    /// Shows a show's seasons, to put the files in one.
    fn ask_for_season(&mut self, id: u64, show: Match) {
        let Some(search) = self.match_search_mut(id) else {
            return;
        };
        search.seasons = Some((show.clone(), Load::Loading));
        self.bg.run(
            self.catalog
                .meta(self.prefs.sources(), &show.kind, &show.id),
            move |s, meta, _| {
                if let Some(search) = s.match_search_mut(id)
                    && let Some((asked, seasons)) = &mut search.seasons
                    && asked.id == show.id
                {
                    *seasons = Load::from_result(meta.map(Box::new));
                }
            },
        );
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

    /// Matches the dialog's files as chosen, and shows the title they now
    /// belong to in the sheet's place.
    pub fn apply_local_match(&mut self, id: u64, choice: MatchChoice) {
        let Some(search) = self.match_search_mut(id) else {
            return;
        };
        let files = search.scopes[search.scope].files.clone();
        let seasons = match &search.seasons {
            Some((_, Load::Ready(meta))) => Some(meta.clone()),
            _ => None,
        };
        let known = |f: &&LocalFile| files.contains(&f.path);
        if !self.collection.library().files.iter().any(|f| known(&f)) {
            self.close_match_dialog(id);
            return self.toast_error("Those files aren't in the library any more.");
        }
        let (to, season) = match choice {
            MatchChoice::Title(found, season) => (Some(found), season),
            MatchChoice::Unmatched => (None, None),
            MatchChoice::Automatic => return self.look_up_match(id, &files),
        };
        let rules = self.collection.new_match_rules(&files, to.as_ref(), season);
        let applied = self.collection.apply_match_rules(&mut self.history, rules);
        if let (Ok(()), Some(meta)) = (&applied, seasons) {
            self.collection.line_up(&mut self.history, &meta);
        }
        let done = applied.is_ok();
        self.matched(id, &files, applied);
        if let (true, Some(to)) = (done, to) {
            let season = season.map(|n| match n {
                0 => ", specials".to_string(),
                n => format!(", season {n}"),
            });
            self.toast_success(format!(
                "Matched {} with {}{}.",
                count(files.len()),
                to.name,
                season.unwrap_or_default()
            ));
        }
    }

    /// Asks about the files as a first scan would, leaving out what the user
    /// chose for them.
    fn look_up_match(&mut self, id: u64, files: &HashSet<PathBuf>) {
        let asked = self.next_id();
        let trial = Library {
            files: self
                .collection
                .library()
                .files
                .iter()
                .filter(|f| files.contains(&f.path))
                .map(|f| LocalFile {
                    matched: None,
                    place: Place::default(),
                    ..f.clone()
                })
                .collect(),
            ..Library::default()
        };
        let Some(search) = self.match_search_mut(id) else {
            return;
        };
        search.asked = asked;
        search.applying = true;
        let work = self.catalog.match_files(trial);
        self.bg.run(work, move |s, trial, _| {
            // Cancelled while it looked.
            let Some(search) = s.match_search_mut(id).filter(|m| m.asked == asked) else {
                return;
            };
            search.applying = false;
            s.use_automatic_match(id, trial);
        });
    }

    /// Takes what an automatic lookup of a sheet's files came to, in place of
    /// the user's own choice.
    pub(crate) fn use_automatic_match(&mut self, id: u64, trial: Library) {
        // A lookup that failed is neither a match nor a miss.
        let answered = |f: &LocalFile| f.matched.is_some() || trial.knows_no_match(f);
        if !trial.files.iter().any(answered) {
            return self.toast_error("Couldn't look up an automatic match.");
        }
        let files = trial.files.iter().map(|f| f.path.clone()).collect();
        let applied = self
            .collection
            .use_automatic_match(&mut self.history, &files, &trial);
        self.matched(id, &files, applied);
    }

    /// Shows what the files now belong to, or why they don't.
    fn matched(&mut self, id: u64, files: &HashSet<PathBuf>, applied: anyhow::Result<()>) {
        if let Err(err) = applied {
            // The dialog stays, to try again.
            return self.toast_error(format!("Couldn't save the match: {err:#}"));
        }
        if let Some(d) = self.detail_mut(id) {
            d.match_dialog = MatchDialog::Closed;
        }
        let target = self.target_of(files);
        let id = target.map_or(id, |target| self.swap_sheet(id, target));
        if let Some(d) = self.detail_mut(id) {
            d.files.clone_from(files);
        }
        // The same title again: its episodes are known already.
        if let Some(meta) = self.detail_mut(id).and_then(|d| d.meta().cloned()) {
            self.collection.line_up(&mut self.history, &meta);
            self.open_on_files(id);
        }
    }

    /// Turns a show's sheet to the season of the files just matched. Ones its
    /// catalog has no episode for are only in the list of what's on disk, so
    /// it turns to that; also for a show with no other files.
    pub(crate) fn open_on_files(&mut self, id: u64) {
        let Some(d) = self
            .nav
            .details
            .iter()
            .chain(&self.nav.parked)
            .find(|d| d.id == id)
        else {
            return;
        };
        let Some(meta) = d.meta().filter(|meta| meta.kind == "series") else {
            return;
        };
        let matched = !d.files.is_empty();
        let files: Vec<&LocalFile> = self
            .own_files(&meta.id)
            .into_iter()
            .filter(|f| !matched || d.files.contains(&f.path))
            .collect();
        let listed = |f: &&&LocalFile| meta.videos.iter().any(|v| v.id == f.video_id());
        let seasons = files.iter().filter(listed).map(|f| f.season().unwrap_or(1));
        let first = seasons.min_by_key(|&n| (n == 0, n));
        let any = !files.is_empty();
        match first {
            Some(season) if matched => self.pick_season(id, season),
            None if any => {
                if let Some(d) = self.detail_mut(id) {
                    d.show_sources = true;
                }
            }
            _ => {}
        }
    }

    /// The title that some files are in now.
    fn target_of(&self, files: &HashSet<PathBuf>) -> Option<DetailTarget> {
        let library = self.collection.library();
        let file = library.files.iter().find(|f| files.contains(&f.path))?;
        let title = library.title(&file.meta_id())?;
        Some(DetailTarget::from_title(&title))
    }

    /// Shows the title an unmatched one's files went to, once a scan or
    /// another choice took them all from it.
    pub fn follow_files(&mut self, id: u64) {
        let Some(d) = self.detail_mut(id) else { return };
        // The dialog knows its files, and has the last word on them.
        if !d.target.is_local() || !matches!(d.match_dialog, MatchDialog::Closed) {
            return;
        }
        let (files, title) = (d.files.clone(), d.target.id.clone());
        if self.collection.library_title(&title).is_none()
            && let Some(target) = self.target_of(&files)
        {
            self.swap_sheet(id, target);
        }
    }

    /// Puts a sheet about `target` where sheet `id` is, and says which it is.
    fn swap_sheet(&mut self, id: u64, target: DetailTarget) -> u64 {
        let same = self.detail_mut(id).is_none_or(|d| d.target.id == target.id);
        if same {
            return id;
        }
        self.open_detail(target);
        let Some(new) = self.nav.details.pop() else {
            return id;
        };
        let new_id = new.id;
        if let Some(d) = self.detail_mut(id) {
            *d = new;
        }
        new_id
    }
}

/// What there is to match on its own among a title's files: `one` of them if
/// that's what was pressed, all of them, each season, and each name. A title can
/// have another's files in it, and those are told apart by one or the other.
fn scopes(files: &[&LocalFile], one: Option<&Path>) -> Vec<Scope> {
    let mut scopes: Vec<Scope> = Vec::new();
    let mut add = |label: String, files: Vec<&LocalFile>| {
        let files: HashSet<PathBuf> = files.iter().map(|f| f.path.clone()).collect();
        if !scopes.iter().any(|scope| scope.files == files) {
            scopes.push(Scope { label, files });
        }
    };
    if let Some(one) = one {
        let of_one = files.iter().copied().filter(|f| f.path == one).collect();
        add("This file".to_string(), of_one);
    }
    add("All files".to_string(), files.to_vec());
    let mut seasons: BTreeMap<_, Vec<&LocalFile>> = BTreeMap::new();
    let mut names: BTreeMap<_, Vec<&LocalFile>> = BTreeMap::new();
    for file in files {
        // Specials last, as everywhere.
        let season = file.season();
        let key = (season == Some(0), season);
        seasons.entry(key).or_default().push(file);
        names.entry(file.parsed.own_name()).or_default().push(file);
    }
    for ((_, season), files) in seasons {
        add(season_name(season), files);
    }
    for (name, files) in names {
        add(format!("“{name}”"), files);
    }
    scopes.truncate(MOST_SCOPES);
    scopes
}

/// How a season is headed in the list of files.
pub fn season_name(season: Option<u32>) -> String {
    match season {
        Some(0) => "Specials".to_string(),
        Some(n) => format!("Season {n}"),
        None => "Episodes".to_string(),
    }
}

fn count(files: usize) -> String {
    match files {
        1 => "1 file".to_string(),
        n => format!("{n} files"),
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
