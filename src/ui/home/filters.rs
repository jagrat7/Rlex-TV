//! Filters apply to the catalog rows. Personal shelves have no genre metadata.
use rune::{El, col, row};

use super::super::theme::space;
use super::super::widgets::{Button, Size, Variant, muted};
use super::{App, Load, Meta, icons};

#[derive(Clone, Copy, Default, PartialEq)]
enum Category {
    #[default]
    All,
    Movies,
    Shows,
    Anime,
}

#[derive(Default)]
pub(super) struct Filters {
    category: Category,
    genre: Option<String>,
    expanded: bool,
}

impl Filters {
    pub fn active(&self) -> bool {
        self.category != Category::All || self.genre.is_some()
    }

    pub fn matches(&self, meta: &Meta) -> bool {
        let has = |genre: &str| {
            meta.genres()
                .iter()
                .any(|g| g.trim().eq_ignore_ascii_case(genre))
        };
        let category = match self.category {
            Category::All => true,
            Category::Movies => meta.kind == "movie",
            Category::Shows => meta.kind == "series",
            Category::Anime => {
                meta.kind == "anime"
                    || meta.id.starts_with("kitsu:")
                    || has("Anime")
                    || (has("Animation")
                        && meta
                            .country
                            .iter()
                            .flat_map(|c| c.split(','))
                            .any(|c| c.trim().eq_ignore_ascii_case("Japan")))
            }
        };
        category && self.genre.as_deref().is_none_or(has)
    }
}

fn choice(label: &str, selected: bool) -> Button {
    Button::new(label).variant(if selected {
        Variant::Accent
    } else {
        Variant::Outline
    })
}

pub(super) fn controls(s: &App) -> El {
    let filters = &s.home.filters;
    let mut bar = row().w_full().gap(8.0).flex_wrap();
    for (label, category) in [
        ("All", Category::All),
        ("Movies", Category::Movies),
        ("TV Shows", Category::Shows),
        ("Anime", Category::Anime),
    ] {
        let selected = category == filters.category;
        bar = bar.child(
            choice(label, selected)
                .on_press(move |s, _| {
                    s.home.filters.category = category;
                    s.home.filters.expanded = false;
                })
                .build()
                .checked(selected),
        );
    }
    let label = filters
        .genre
        .as_ref()
        .map_or_else(|| "Genre".to_owned(), |g| format!("Genre · {g}"));
    bar = bar.child(
        choice(&label, filters.genre.is_some())
            .key("genre-picker")
            .with_icon(&icons::CHEVRON_DOWN)
            .on_press(|s, _| s.home.filters.expanded = !s.home.filters.expanded)
            .build(),
    );
    if filters.active() {
        bar = bar.child(
            Button::new("Reset")
                .variant(Variant::Ghost)
                .on_press(|s: &mut App, _| s.home.filters = Filters::default())
                .build(),
        );
    }
    let controls = col()
        .key("filters")
        .w_full()
        .px(space::PAGE)
        .py(10.0)
        .gap(12.0)
        .child(bar);
    if !filters.expanded {
        return controls;
    }

    // Keep the choices stable across category changes, even for an empty intersection.
    let mut genres = Vec::new();
    for shelf in &s.home.rows {
        if let Load::Ready(items) = &shelf.items {
            genres.extend(
                items
                    .iter()
                    .flat_map(Meta::genres)
                    .map(|g| g.trim())
                    .filter(|g| !g.is_empty()),
            );
        }
    }
    genres.sort_by_cached_key(|g| g.to_ascii_lowercase());
    genres.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    if genres.is_empty() {
        return controls.child(muted("No genres available yet."));
    }
    let mut options = row().key("genres").w_full().gap(8.0).flex_wrap();
    for genre in std::iter::once(None).chain(genres.into_iter().map(Some)) {
        let selected = filters.genre.as_deref() == genre;
        let label = genre.unwrap_or("All genres");
        let value = genre.map(str::to_owned);
        options = options.child(
            choice(label, selected)
                .size(Size::Small)
                .on_press(move |s, _| {
                    s.home.filters.genre = value.clone();
                    s.home.filters.expanded = false;
                })
                .build()
                .checked(selected),
        );
    }
    controls.child(options)
}
