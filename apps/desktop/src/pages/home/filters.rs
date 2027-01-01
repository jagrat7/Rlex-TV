//! Filters apply to the catalog rows. Personal shelves have no genre metadata.
use rune::{Color, Cursor, El, col, row, text};
use rune_kit::{Placement, popover};
use std::collections::BTreeSet;

use crate::app::theme::{t, ty};
use crate::app::widgets::{Button, Size, Variant};
use crate::app::{App, Load, Meta, Page, icons};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Category {
    Movies,
    Shows,
    Anime,
}

impl Category {
    fn label(self) -> &'static str {
        match self {
            Category::Movies => "Movies",
            Category::Shows => "TV Shows",
            Category::Anime => "Anime",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Menu {
    Category,
    Genre,
}

impl Menu {
    fn name(self) -> &'static str {
        match self {
            Menu::Category => "Type",
            Menu::Genre => "Genre",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Menu::Category => "filter-category",
            Menu::Genre => "filter-genre",
        }
    }

    fn panel_key(self) -> &'static str {
        match self {
            Menu::Category => "category-panel",
            Menu::Genre => "genre-panel",
        }
    }
}

#[derive(Default)]
pub struct Filters {
    categories: BTreeSet<Category>,
    genres: BTreeSet<String>,
    open: Option<Menu>,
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
        self.open = None;
    }

    /// What `menu` has chosen, short enough for its button. `None` when
    /// nothing is.
    fn choice(&self, menu: Menu) -> Option<String> {
        let names: Vec<&str> = match menu {
            Menu::Category => self.categories.iter().map(|c| c.label()).collect(),
            Menu::Genre => self.genres.iter().map(String::as_str).collect(),
        };
        match names.len() {
            0 => None,
            1 | 2 => Some(names.join(" + ")),
            n => Some(format!("{n} {}s", menu.name().to_lowercase())),
        }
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
                (c, false) => c.label(),
            })
            .collect::<Vec<_>>()
            .join(" + ");
        let genres = self.choice(Menu::Genre).unwrap_or_default();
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

/// The top bar's filter buttons. The open one's panel goes into `layer` and
/// stays open while choices are toggled, over the rows they change.
pub fn buttons(s: &App, layer: &mut Vec<El>) -> El {
    if let Some(menu) = s.home.filters.open {
        let content = panel(s, menu)
            .focus_return(menu.key())
            // Only the page is behind it: the bar stays live, so the other
            // button opens its own panel with one press.
            .modal(true, |s: &mut App| s.home.filters.close())
            .modal_scope(Page::Home.key());
        layer.push(popover::anchored(
            &t().kit,
            content,
            menu.key(),
            // The edge that stays put as the button's label grows.
            Placement::BottomEnd,
            8.0,
        ));
    }
    row()
        .key("filters")
        .gap(6.0)
        .shrink()
        .children([Menu::Category, Menu::Genre].map(|menu| button(&s.home.filters, menu)))
}

fn button(filters: &Filters, menu: Menu) -> El {
    let open = filters.open == Some(menu);
    let choice = filters.choice(menu);
    let button = Button::new(choice.as_deref().unwrap_or(menu.name()))
        .key(menu.key())
        .size(Size::Compact)
        .trailing(&icons::CHEVRON_DOWN)
        .variant(if open { Variant::Glass } else { Variant::Ghost })
        .on_press(move |s: &mut App, tx| {
            let open = &mut s.home.filters.open;
            *open = (*open != Some(menu)).then_some(menu);
            // Choices change what's at the top, so show it.
            tx.scroll_to_instant(Page::Home.key(), 0.0, 0.0);
        });
    let (button, name) = match choice {
        Some(choice) => (
            button
                .ink(t().accent_hover)
                .build()
                .min_w(60.0)
                .max_w(150.0)
                .shrink(),
            format!("{}: {choice}", menu.name()),
        ),
        None => (button.build(), menu.name().into()),
    };
    button.label(name).expanded(open)
}

fn panel(s: &App, menu: Menu) -> El {
    let choices = match menu {
        Menu::Category => categories(&s.home.filters),
        Menu::Genre => genre_grid(s),
    };
    let content = col()
        .key(menu.panel_key())
        .role("dialog")
        .label(menu.name())
        .padding(8.0)
        .child(choices);
    popover::raised(&t().kit, content, 12.0).fill(t().raised)
}

fn categories(filters: &Filters) -> El {
    let choices = [
        None,
        Some(Category::Movies),
        Some(Category::Shows),
        Some(Category::Anime),
    ];
    col().w(132.0).gap(2.0).children(choices.map(|category| {
        choice(
            category.map_or("All", Category::label),
            category.map_or(filters.categories.is_empty(), |c| {
                filters.categories.contains(&c)
            }),
            move |s| toggle(&mut s.home.filters.categories, category),
        )
    }))
}

fn genre_grid(s: &App) -> El {
    const COLUMNS: usize = 3;
    let filters = &s.home.filters;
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
    let mut grid = col().gap(2.0);
    let mut choices = choices.into_iter().peekable();
    while choices.peek().is_some() {
        grid = grid.child(row().gap(2.0).children(choices.by_ref().take(COLUMNS)));
    }
    grid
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
