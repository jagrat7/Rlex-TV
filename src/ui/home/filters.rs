//! Filters apply to the catalog rows. Personal shelves have no genre metadata.
use rune::{Color, Cursor, El, col, el, row, text};
use rune_kit::{Placement, popover, scrim};

use super::super::theme::{t, ty};
use super::super::widgets::{Button, Variant};
use super::{App, Load, Meta, Page, icons};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Category {
    #[default]
    All,
    Movies,
    Shows,
    Anime,
}

#[derive(Default)]
pub struct Filters {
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

    pub fn close(&mut self) {
        self.open = false;
    }

    /// What's showing, as a heading: "Comedy movies", "TV Shows", "Drama".
    pub fn title(&self) -> String {
        let (alone, after) = match self.category {
            Category::All => ("Everything", ""),
            Category::Movies => ("Movies", " movies"),
            Category::Shows => ("TV Shows", " TV shows"),
            Category::Anime => ("Anime", " anime"),
        };
        match &self.genre {
            Some(genre) => format!("{genre}{after}"),
            None => alone.to_owned(),
        }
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

/// The top bar's filter button. Its panel opens into `layer` and stays open
/// while a category and a genre are chosen, over the rows they change.
pub fn button(s: &App, layer: &mut Vec<El>) -> El {
    const KEY: &str = "filter";
    let filters = &s.home.filters;
    if filters.open {
        let content = panel(s)
            .focus_return(KEY)
            .modal(true, |s: &mut App| s.home.filters.close());
        layer.push(scrim("filter-scrim", |s: &mut App| s.home.filters.close()));
        layer.push(popover::anchored(
            &t().kit,
            content,
            KEY,
            Placement::BottomEnd,
            8.0,
        ));
    }
    let button = Button::icon(&icons::FILTER, "Filter")
        .key(KEY)
        .variant(if filters.open {
            Variant::Glass
        } else {
            Variant::Ghost
        })
        .on_press(|s: &mut App, tx| {
            s.home.filters.open = !s.home.filters.open;
            // Choices change what's at the top, so show it.
            tx.scroll_to_instant(Page::Home.key(), 0.0, 0.0);
        });
    if filters.active() {
        button.ink(t().accent_hover)
    } else {
        button
    }
    .build()
    .expanded(filters.open)
}

/// Categories on the left, genres in columns on the right.
fn panel(s: &App) -> El {
    const COLUMNS: usize = 3;
    let filters = &s.home.filters;
    let categories = col()
        .key("categories")
        .w(112.0)
        .gap(2.0)
        .role("radiogroup")
        .label("Category")
        .children(
            [
                ("All", Category::All),
                ("Movies", Category::Movies),
                ("TV Shows", Category::Shows),
                ("Anime", Category::Anime),
            ]
            .map(|(label, category)| {
                choice(label, category == filters.category, move |s| {
                    s.home.filters.category = category;
                })
            }),
        );
    let choices: Vec<El> = std::iter::once(None)
        .chain(genres(s).into_iter().map(Some))
        .map(|genre| {
            let value = genre.map(str::to_owned);
            choice(
                genre.unwrap_or("All genres"),
                filters.genre.as_deref() == genre,
                move |s| s.home.filters.genre = value.clone(),
            )
            .w(120.0)
        })
        .collect();
    let mut grid = col()
        .key("genres")
        .gap(2.0)
        .role("radiogroup")
        .label("Genre");
    let mut choices = choices.into_iter().peekable();
    while choices.peek().is_some() {
        grid = grid.child(row().gap(2.0).children(choices.by_ref().take(COLUMNS)));
    }
    let content = row()
        .key("filter-panel")
        .role("dialog")
        .label("Filter")
        .padding(10.0)
        .gap(10.0)
        .items_start()
        .child(categories)
        .child(el().w(1.0).self_stretch().fill(t().line))
        .child(grid);
    popover::raised(&t().kit, content, 12.0).fill(t().raised)
}

fn choice(label: &str, selected: bool, choose: impl Fn(&mut App) + 'static) -> El {
    let th = t();
    row()
        .key(format!("choice-{label}"))
        .h(30.0)
        .px(10.0)
        .center_y()
        .radius(6.0)
        .fill(if selected {
            Color::WHITE.alpha(0.12)
        } else {
            Color::TRANSPARENT
        })
        .hover(th.hover)
        .cursor(Cursor::Pointer)
        .role("radio")
        .label(label)
        .checked(selected)
        .focusable(true)
        .focus_selected(selected)
        .on_press(choose)
        .child(
            text(label)
                .font(if selected {
                    ty::SMALL_STRONG
                } else {
                    ty::SMALL
                })
                .color(if selected { th.text } else { th.muted })
                .group_color(th.text)
                .truncate(),
        )
}

#[cfg(test)]
mod prop_tests {
    use super::*;
    use tear_pbt::prelude::*;

    #[tear_pbt::test]
    fn prop_filters_are_monotonic_and_case_insensitive_on_genres() {
        let kind = gens::constant_from(["movie", "series", "anime"]);
        let id = gens::constant_from(["tt0133093", "tt0903747", "kitsu:12"]);
        let genre_word = gens::constant_from([
            "Action",
            "Comedy",
            "Drama",
            "Anime",
            "Animation",
            "  comedy  ",
            "DRAMA",
        ]);
        let genres = gens::vec(genre_word.map(str::to_string), 0..=3);
        let country = gens::option(
            gens::constant_from(["Japan", "USA, Japan", "United States"]).map(str::to_string),
        );
        let category = gens::constant_from([
            Category::All,
            Category::Movies,
            Category::Shows,
            Category::Anime,
        ]);
        let chosen_genre = gens::option(
            gens::constant_from(["Action", "Comedy", "Drama", "Animation", "Sci-Fi"])
                .map(str::to_string),
        );

        property(
            (kind, id, genres, country, category, chosen_genre),
            |_cx, (kind, id, genres, country, category, chosen_genre)| {
                let meta: Meta = serde_json::from_value(serde_json::json!({
                    "id": id,
                    "type": kind,
                    "name": "Sample",
                    "genres": genres,
                    "country": country,
                }))
                .unwrap();

                let all = Filters::default();
                prop_assert!(all.matches(&meta));

                let cat_only = Filters {
                    category,
                    genre: None,
                    open: false,
                };
                let genre_only = Filters {
                    category: Category::All,
                    genre: chosen_genre.clone(),
                    open: false,
                };
                let both = Filters {
                    category,
                    genre: chosen_genre.clone(),
                    open: false,
                };

                prop_assert_eq!(
                    both.matches(&meta),
                    cat_only.matches(&meta) && genre_only.matches(&meta)
                );

                if let Some(ref g) = chosen_genre {
                    let upper = Filters {
                        category,
                        genre: Some(g.to_uppercase()),
                        open: false,
                    };
                    prop_assert_eq!(both.matches(&meta), upper.matches(&meta));
                }
            },
        )
        .check();
    }
}
