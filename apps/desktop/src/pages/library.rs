//! My Library: every title found in the user's folders, as a grid that fills
//! the window's width. It's a virtual list of grid lines, so a library of
//! thousands builds only the lines on screen. Also the library's actions:
//! adding folders and rescanning.

use std::borrow::Cow;
use std::path::PathBuf;
use std::rc::Rc;

use rune::{Cx, El, FileDialogOptions, GrowthSpec, Tx, col, row};

use crate::app::grid::Grid;
use crate::app::home::title_card_actions;
use crate::app::poster::{Card, remote_label};
use crate::app::theme::space;
use crate::app::topbar::BAR_H;
use crate::app::widgets::{Button, Size, Variant, busy, empty_state, page_title};
use crate::app::{Action, App, DetailTarget, Page, icons, scroller};
use rlex_core::library::{Library, LibraryTitle, LocalFile};

impl App {
    /// Asks for a folder and adds it to the library.
    pub fn pick_folder(&mut self, tx: &mut Tx) {
        let options = FileDialogOptions {
            title: "Add to library".into(),
            ..Default::default()
        };
        tx.open_folder(options, |s: &mut App, picked, _| match picked {
            Ok(Some(folder)) => s.add_folder(folder),
            Ok(None) => {}
            Err(err) => s.toast_error(format!("Couldn't open the folder picker: {err}")),
        });
    }

    pub fn add_folder(&mut self, folder: PathBuf) {
        match self.prefs.add_folder(folder) {
            Ok(true) => self.rescan(false),
            Ok(false) => {}
            Err(err) => self.toast_error(format!("{err:#}")),
        }
    }

    pub fn remove_folder(&mut self, folder: &PathBuf) {
        match self.prefs.remove_folder(folder) {
            Ok(()) => self.rescan(false),
            Err(err) => self.toast_error(format!("{err:#}")),
        }
    }

    /// Re-reads the library folders and matches new files to titles.
    /// `retry_unmatched` also asks Cinemeta again about files it didn't
    /// know before.
    pub fn rescan(&mut self, retry_unmatched: bool) {
        let Some(scan) = self
            .collection
            .scan(&self.prefs.settings().library_folders, retry_unmatched)
        else {
            return;
        };
        self.bg.run(scan, |s, scanned, _| match scanned {
            Err(err) => {
                s.collection.end_scan();
                s.toast_error(format!("Library scan failed: {err:#}"));
            }
            Ok(library) => {
                // Show the files straight away; posters follow once matched.
                s.take_library(library.clone());
                let matched = s.catalog.match_files(library);
                s.bg.run(matched, |s, library, _| {
                    s.collection.finish_scan(&mut s.history, library);
                    s.refresh_library_sheets();
                });
            }
        });
    }
}

impl App {
    /// Shows what a scan found, in open sheets as well: one about an unmatched
    /// title is about nothing once the scan has matched its files.
    pub(crate) fn take_library(&mut self, library: Library) {
        self.collection.set_library(&mut self.history, library);
        self.refresh_library_sheets();
    }

    pub(crate) fn take_shared(&mut self, token: &str, files: Vec<LocalFile>) {
        self.collection.set_shared(token, files);
        self.sync_home();
        self.refresh_library_sheets();
    }

    fn refresh_library_sheets(&mut self) {
        let sheets = self.nav.details.iter().chain(&self.nav.parked);
        for id in sheets.map(|d| d.id).collect::<Vec<_>>() {
            self.follow_files(id);
        }
    }
}

pub fn page(s: &App, cx: &mut Cx<App>) -> El {
    let titles: Rc<[LibraryTitle]> = s.collection.library().titles().into();
    if titles.is_empty() {
        return scroller(s, Page::Library,
            col().key("library")
                .w_full()
                .px(space::PAGE)
                .pt(BAR_H + 28.0)
                .child(header(s))
                .child(
                    empty_state(
                        &icons::FOLDER_OPEN,
                        if s.collection.scanning() { "Looking for videos…" } else { "Your library is empty" },
                        "Add a folder of movies or shows. Rlex matches the file names to titles and shows them here.",
                    )
                    .children((!s.collection.scanning()).then(|| add_folder_button("library-add-empty", Size::Large))),
                ),
        );
    }

    let grid = Grid::fit(cx);
    let lines = grid.lines(titles.len());
    let scale = cx.env().scale;

    let build = move |s: &App, i: usize| -> El {
        if i == 0 {
            return col()
                .w_full()
                .px(space::PAGE)
                .pt(BAR_H + 28.0)
                .pb(24.0)
                .child(header(s));
        }
        grid.line(i - 1, titles.len(), |n, width| {
            title_card(s, n, &titles[n], width, scale)
        })
    };
    scroller(
        s,
        Page::Library,
        col()
            .key("library-lines")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(lines + 1, grid.line_h(), line_key, build),
    )
}

/// The list's rows: the page header, then one per line of the grid.
fn line_key(_: &App, i: usize) -> Cow<'_, str> {
    match i {
        0 => "header".into(),
        i => format!("line-{i}").into(),
    }
}

fn header(s: &App) -> El {
    row()
        .w_full()
        .center_y()
        .justify_between()
        .child(page_title("My Library"))
        .child(
            row()
                .gap(16.0)
                .center_y()
                .children(s.collection.scanning().then(|| busy("Scanning folders…")))
                .child(add_folder_button("library-add", Size::Medium)),
        )
}

fn add_folder_button(key: &str, size: Size) -> El {
    Button::new("Add folder")
        .with_icon(&icons::FOLDER_PLUS)
        .variant(Variant::Accent)
        .size(size)
        .key(key)
        .on_press(|s: &mut App, tx| s.pick_folder(tx))
        .build()
}

pub(crate) fn library_caption(title: &LibraryTitle) -> Option<String> {
    if title.kind != "series" {
        return title.year.clone();
    }
    let episodes: std::collections::HashSet<_> = title
        .files
        .iter()
        .filter(|f| f.extra().is_none())
        .map(LocalFile::video_id)
        .collect();
    match episodes.len() {
        0 => None,
        1 => Some("1 episode".into()),
        n => Some(format!("{n} episodes")),
    }
}

fn title_card(s: &App, i: usize, title: &LibraryTitle, width: f32, scale: f32) -> El {
    let target = DetailTarget::from_title(title);
    title_card_actions(
        s,
        Card::new(format!("{i}"), title.name.clone())
            .poster(title.poster.as_deref())
            .subtitle(library_caption(title))
            .availability(remote_label(&title.files))
            .width(width)
            .busy(s.is_starting(&title.meta_id)),
        &title.kind,
        Action::PlayTitle(target.clone()),
        Action::Open(target),
    )
    .build(s, scale)
}
