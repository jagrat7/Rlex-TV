//! Filters apply to the catalog rows. Personal shelves have no genre metadata.
use rune::{Color, Cursor, El, col, el, row, text};
use rune_kit::{Placement, popover, scrim};
use std::collections::BTreeSet;

use crate::app::theme::{t, ty};
use crate::app::widgets::{Button, Variant};
use crate::app::{App, Load, Meta, Page, icons};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Category {
    Movies,
    Shows,
    Anime,
}

#[derive(Default)]
pub struct Filters {
    categories: BTreeSet<Category>,
    genres: BTreeSet<String>,
    open: bool,
}

impl Filters {
    pub fn active(&self) -> bool {
        !self.categories.is_empty() || !self.genres.is_empty()
    }

    pub fn matches(&self, meta: &Meta) -> bool {
        let has = |genre: &str| {
            meta.genres()
                .iter()
                .any(|g| g.trim().eq_ignore_ascii_case(genre))
        };
        let category = self.categories.is_empty()
            || self.categories.iter().any(|category| match category {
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
            });
        category && (self.genres.is_empty() || self.genres.iter().any(|genre| has(genre)))
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn title(&self) -> String {
        let single = self.genres.len() == 1 && self.categories.len() == 1;
        let categories = self
            .categories
            .iter()
            .map(|c| match (c, single) {
                (Category::Movies, true) => "movies",
                (Category::Shows, true) => "TV shows",
                (Category::Anime, true) => "anime",
                (Category::Movies, false) => "Movies",
                (Category::Shows, false) => "TV Shows",
                (Category::Anime, false) => "Anime",
            })
            .collect::<Vec<_>>()
            .join(" + ");
        let genres = if self.genres.len() > 2 {
            format!("{} genres", self.genres.len())
        } else {
            self.genres.iter().cloned().collect::<Vec<_>>().join(" + ")
        };
        match (categories.is_empty(), genres.is_empty()) {
            (true, true) => "Everything".into(),
            (true, false) => genres,
            (false, true) => categories,
            _ if single => format!("{genres} {categories}"),
            _ => format!("{categories} · {genres}"),
        }
    }
}

fn toggle<T: Ord>(set: &mut BTreeSet<T>, value: Option<T>) {
    if let Some(value) = value {
        if !set.remove(&value) {
            set.insert(value);
        }
    } else {
        set.clear();
    }
}

/// The genres the loaded shelves hold. The same for every category, so the
/// list doesn't change under a category switch.
fn genres(s: &App) -> Vec<&str> {
    let available = s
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
        .filter(|g| !g.is_empty());
    // Keep the selected spelling first when a newly loaded source differs in case.
    let mut genres: Vec<&str> = s
        .home
        .filters
        .genres
        .iter()
        .map(String::as_str)
        .chain(available)
        .collect();
    genres.sort_by_cached_key(|g| g.to_ascii_lowercase());
    genres.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    genres
}

/// The top bar's filter button. Its panel opens into `layer` and stays open
/// while choices are toggled, over the rows they change.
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
        .role("group")
        .label("Category")
        .children(
            [
                ("All", None),
                ("Movies", Some(Category::Movies)),
                ("TV Shows", Some(Category::Shows)),
                ("Anime", Some(Category::Anime)),
            ]
            .map(|(label, category)| {
                choice(
                    label,
                    category.map_or(filters.categories.is_empty(), |c| {
                        filters.categories.contains(&c)
                    }),
                    move |s| {
                        toggle(&mut s.home.filters.categories, category);
                    },
                )
            }),
        );
    let choices: Vec<El> = std::iter::once(None)
        .chain(genres(s).into_iter().map(Some))
        .map(|genre| {
            let selected = genre.map_or(filters.genres.is_empty(), |g| filters.genres.contains(g));
            let value = genre.map(str::to_owned);
            choice(genre.unwrap_or("All genres"), selected, move |s| {
                toggle(&mut s.home.filters.genres, value.clone())
            })
            .w(120.0)
        })
        .collect();
    let mut grid = col().key("genres").gap(2.0).role("group").label("Genre");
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
        .role("checkbox")
        .label(label)
        .checked(selected)
        .focusable(true)
        .focus_selected(selected)
        .on_press(choose)
        .justify_between()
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
        .children(selected.then(|| rune::icon(&icons::CHECK, 14.0).color(th.text)))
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
        let category = gens::vec(
            gens::constant_from([Category::Movies, Category::Shows, Category::Anime]),
            0..=3,
        );
        let chosen_genre = gens::vec(
            gens::constant_from(["Action", "Comedy", "Drama", "Animation", "Sci-Fi"])
                .map(str::to_string),
            0..=4,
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

                let both = Filters {
                    categories: category.iter().copied().collect(),
                    genres: chosen_genre.iter().cloned().collect(),
                    ..Default::default()
                };
                let cat_match = category.is_empty()
                    || category.iter().any(|&c| {
                        Filters {
                            categories: BTreeSet::from([c]),
                            ..Default::default()
                        }
                        .matches(&meta)
                    });
                let genre_match = chosen_genre.is_empty()
                    || chosen_genre.iter().any(|g| {
                        Filters {
                            genres: BTreeSet::from([g.to_uppercase()]),
                            ..Default::default()
                        }
                        .matches(&meta)
                    });
                prop_assert_eq!(both.matches(&meta), cat_match && genre_match);
            },
        )
        .check();
    }
}
