//! Search: the box in the top bar, and results grouped by the catalog that
//! answered. Typing anywhere starts a search; emptying the box goes back.
//!
//! Requests go through Rune's `Latest`: each keystroke supersedes the last,
//! after a short pause, and only the newest answer lands.

use std::borrow::Cow;
use std::rc::Rc;
use std::time::Duration;

use rune::{Cx, El, GrowthSpec, Latest, TextEdit, Tx, Waker, col};

use crate::app::grid::{self, Grid};
use crate::app::home::meta_card;
use crate::app::theme::{space, ty};
use crate::app::topbar::BAR_H;
use crate::app::widgets::{empty_state, error_text, heading, muted, page_title, skeleton};
use crate::app::{App, Load, Page, icons, scroller};
use rlex_core::services::{CatalogRow, CatalogService};

#[cfg(test)]
mod tests;

/// The search field's key, to tell when it has the keyboard.
pub const FIELD: &str = "search-field";

const TITLE_GAP: f32 = 24.0;
const HEADING_GAP: f32 = 12.0;
/// Tops up the space under the last line of posters to a section's.
const SECTION_GAP: f32 = space::SECTION - grid::LINE_GAP;

type Answer = (String, Result<Vec<CatalogRow>, String>);

pub struct Search {
    pub edit: TextEdit,
    latest: Latest<Answer>,
    /// The last answer, and the query it answers.
    shown: Option<(String, Load<Rc<[CatalogRow]>>)>,
}

impl Default for Search {
    fn default() -> Self {
        Self {
            edit: TextEdit::new(""),
            latest: Latest::default().debounce(Duration::from_millis(300)),
            shown: None,
        }
    }
}

impl Search {
    pub fn set_waker(&self, waker: Waker) {
        self.latest.set_waker(waker);
    }

    pub fn query(&self) -> &str {
        self.edit.text.trim()
    }

    /// Puts the keyboard in the box, with what's there selected.
    pub fn focus(&mut self) {
        self.edit.focused = true;
        self.edit.set_selection(0, self.edit.text.len());
    }

    /// Starts the box with a key typed while nothing had focus.
    pub fn type_first(&mut self, typed: &str) {
        self.edit.replace_text(typed);
        self.edit.set_caret(typed.len());
        self.edit.focused = true;
    }

    /// Searches for what's in the box, after the debounce.
    pub fn run_now(&mut self, catalog: &CatalogService, addons: &[rlex_core::addons::Addon]) {
        let query = self.query().to_string();
        let work = catalog.search(addons, &query);
        self.latest.request((query, work), |(query, work)| {
            let rows = rlex_core::runtime::get()
                .block_on(work)
                .map_err(|err| format!("{err:#}"));
            (query, rows)
        });
    }

    /// Waits, up to `timeout`, for a search in flight. Headless renders
    /// only, as [`crate::app::Bg::settle`].
    pub fn settle(&self, timeout: Duration) {
        let deadline = std::time::Instant::now() + timeout;
        while self.latest.is_pending() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Takes an answer that arrived; `true` when there was one.
    pub fn land(&mut self) -> bool {
        let Some((query, rows)) = self.latest.take() else {
            return false;
        };
        self.show_answer(query, rows.map_err(anyhow::Error::msg));
        true
    }

    /// Shows `rows` as the answer to `query`, for scenes, in place of any
    /// search under way.
    pub fn show(&mut self, query: &str, rows: anyhow::Result<Vec<CatalogRow>>) {
        self.latest.cancel();
        self.edit.replace_text(query);
        self.show_answer(query.to_string(), rows);
    }

    fn show_answer(&mut self, query: String, rows: anyhow::Result<Vec<CatalogRow>>) {
        self.shown = Some((query, Load::from_result(rows.map(Rc::from))));
    }
}

impl App {
    /// Typing in the bar opens results; emptying it returns to where you
    /// were.
    pub fn search_changed(&mut self, tx: &mut Tx) {
        if self.search.query().is_empty() {
            self.search.latest.cancel();
            self.search.shown = None;
            if self.nav.page == Page::Search {
                self.show(self.nav.before_search, tx);
                self.nav.details.clear();
            }
            return;
        }
        if self.nav.page != Page::Search {
            self.nav.before_search = self.nav.page;
            self.show(Page::Search, tx);
        }
        self.nav.details.clear();
        self.nav.parked.clear();
        // Another query's results start at the top.
        tx.scroll_to_instant(Page::Search.key(), 0.0, 0.0);
        self.search.run_now(&self.catalog, self.prefs.sources());
    }
}

pub fn page(s: &App, cx: &mut Cx<App>) -> El {
    let query = s.search.query();
    let shown = s
        .search
        .shown
        .as_ref()
        .filter(|(q, _)| q == query)
        .map(|(_, rows)| rows);
    let title = match shown {
        Some(_) => format!("Results for “{query}”"),
        None => "Search".to_string(),
    };
    let grid = Grid::fit(cx);
    let pad = |e: El| col().w_full().px(space::PAGE).child(e);
    let body = match shown {
        Some(Load::Ready(rows)) if !rows.is_empty() => {
            return scroller(s, Page::Search, results(title, rows, grid, cx.env().scale));
        }
        _ if query.is_empty() => pad(muted(
            "Type to search Cinemeta and any catalogs your sources offer.",
        )),
        None | Some(Load::Loading) => col()
            .w_full()
            .child(pad(skeleton(Some(90.0), ty::HEADING.line_height)).pb(HEADING_GAP))
            .child(grid.skeleton(cx)),
        Some(Load::Failed(err)) => pad(error_text(format!("Search failed: {err}"))),
        Some(Load::Ready(_)) => empty_state(
            &icons::SEARCH_X,
            &format!("No results for “{query}”"),
            "Try another spelling, or a shorter title.",
        ),
    };
    let content = col()
        .key("search")
        .w_full()
        .gap(TITLE_GAP)
        .child(header(title))
        .child(body);
    scroller(s, Page::Search, content)
}

/// A line of the results page.
#[derive(Clone, Copy)]
enum Line {
    Title,
    Heading { section: usize },
    Cards { section: usize, line: usize },
}

impl Line {
    fn key(self) -> Cow<'static, str> {
        match self {
            Self::Title => "title".into(),
            Self::Heading { section } => format!("heading-{section}").into(),
            Self::Cards { section, line } => format!("cards-{section}-{line}").into(),
        }
    }
}

/// Each catalog's titles under its name, as a grid. A virtual list, so only
/// the lines on screen are built.
fn results(title: String, sections: &Rc<[CatalogRow]>, grid: Grid, scale: f32) -> El {
    let mut lines = vec![Line::Title];
    for (section, row) in sections.iter().enumerate() {
        lines.push(Line::Heading { section });
        lines.extend((0..grid.lines(row.items.len())).map(|line| Line::Cards { section, line }));
    }
    let lines: Rc<[Line]> = lines.into();
    let (count, keyed, sections) = (lines.len(), lines.clone(), sections.clone());

    let build = move |s: &App, i: usize| match lines[i] {
        Line::Title => header(title.clone()).pb(TITLE_GAP),
        Line::Heading { section } => heading(sections[section].title.clone())
            .px(space::PAGE)
            .pt(if section > 0 { SECTION_GAP } else { 0.0 })
            .pb(HEADING_GAP),
        Line::Cards { section, line } => {
            let items = &sections[section].items;
            grid.line(line, items.len(), |n, width| {
                meta_card(s, n, &items[n], width, scale)
            })
        }
    };
    col()
        .key("search-lines")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            count,
            grid.line_h(),
            move |_: &App, i| keyed[i].key(),
            build,
        )
}

fn header(title: String) -> El {
    page_title(title).px(space::PAGE).pt(BAR_H + 28.0)
}
