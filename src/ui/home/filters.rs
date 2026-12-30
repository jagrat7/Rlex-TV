//! Filters apply to the catalog rows. Personal shelves have no genre metadata.
use rune::{El, row};
use rune_kit::{Placement, Select};

use super::super::theme::{space, t};
use super::super::widgets::{Button, Variant};
use super::{App, Load, Meta};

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
    open: bool,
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

/// The genres the loaded shelves hold. The same for every category, so the
/// list doesn't change under a category switch.
fn genres(s: &App) -> Vec<&str> {
    let mut genres: Vec<&str> = s
        .home
        .rows
        .iter()
        .filter_map(|shelf| match &shelf.items {
            Load::Ready(items) => Some(items),
            _ => None,
        })
        .flatten()
        .flat_map(Meta::genres)
        .map(|g| g.trim())
        .filter(|g| !g.is_empty())
        .collect();
    genres.sort_by_cached_key(|g| g.to_ascii_lowercase());
    genres.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    genres
}

/// One centred row: the categories, then the genre menu, which opens into `layer`.
pub(super) fn controls(s: &App, layer: &mut Vec<El>) -> El {
    const ANY: &str = "All genres";
    let filters = &s.home.filters;
    let mut categories = row().key("categories").gap(4.0);
    for (label, category) in [
        ("All", Category::All),
        ("Movies", Category::Movies),
        ("TV Shows", Category::Shows),
        ("Anime", Category::Anime),
    ] {
        let selected = category == filters.category;
        let button = Button::new(label).on_press(move |s: &mut App, _| {
            s.home.filters.category = category;
        });
        let button = if selected {
            button.variant(Variant::Glass)
        } else {
            button.variant(Variant::Ghost).ink(t().muted)
        };
        categories = categories.child(button.build().checked(selected));
    }

    let mut options = vec![ANY];
    options.extend(genres(s));
    let genre = Select::new("genre", &options)
        .label("Genre")
        .current(Some(filters.genre.as_deref().unwrap_or(ANY)))
        .placement(Placement::BottomStart)
        .open(filters.open)
        .on_toggle(|s: &mut App| s.home.filters.open = !s.home.filters.open)
        .on_close(|s: &mut App| s.home.filters.open = false)
        .on_choose(|s: &mut App, genre, _| {
            s.home.filters.genre = (genre != ANY).then(|| genre.to_owned());
            s.home.filters.open = false;
        })
        .disabled(options.len() == 1 && filters.genre.is_none())
        .build(&t().kit, layer);

    row()
        .key("filters")
        .w_full()
        .px(space::PAGE)
        .py(10.0)
        .gap(16.0)
        .center()
        .child(categories)
        // Room for the longest usual genre, so choosing one doesn't move the row.
        .child(row().key("genre-slot").min_w(120.0).child(genre))
}
