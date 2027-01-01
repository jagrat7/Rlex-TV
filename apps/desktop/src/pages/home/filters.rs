//! Filters apply to the catalog rows. Personal shelves have no genre metadata.
use rune::{Color, Cursor, El, Icon, TextStyle, col, el, icon, row, text};
use rune_kit::{Placement, popover};
use std::collections::BTreeSet;

use crate::app::theme::{t, ty};
use crate::app::widgets::{Button, Variant};
use crate::app::{App, Load, Meta, Page, icons};

/// The button's key, which its panel hangs from and returns focus to.
const KEY: &str = "filters";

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

    fn icon(self) -> &'static Icon {
        match self {
            Category::Movies => &icons::FILM,
            Category::Shows => &icons::TV,
            Category::Anime => &icons::SPARKLES,
        }
    }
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

    /// Every choice, as in `Filters: Movies · Action + Drama`.
    fn name(&self) -> String {
        let categories: Vec<&str> = self.categories.iter().map(|c| c.label()).collect();
        let genres: Vec<&str> = self.genres.iter().map(String::as_str).collect();
        let chosen: Vec<String> = [categories, genres]
            .iter()
            .filter(|names| !names.is_empty())
            .map(|names| names.join(" + "))
            .collect();
        if chosen.is_empty() {
            "Filters".into()
        } else {
            format!("Filters: {}", chosen.join(" · "))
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

/// The top bar's filter button. Its panel goes into `layer` and stays open
/// while choices are toggled, over the rows they change.
pub fn button(s: &App, layer: &mut Vec<El>) -> El {
    const GLYPH: f32 = 16.0;
    const GAP: f32 = 12.0;
    const PAD: f32 = 10.0;
    const CHEVRON: f32 = 14.0;
    let th = t();
    let filters = &s.home.filters;
    let open = filters.open;
    if open {
        let content = panel(s)
            .focus_return(KEY)
            // Only the page is behind it: the bar stays live.
            .modal(true, |s: &mut App| s.home.filters.close())
            .modal_scope(Page::Home.key());
        layer.push(popover::anchored(
            &th.kit,
            content,
            KEY,
            Placement::BottomEnd,
            8.0,
        ));
    }
    let (types, genres) = (filters.categories.len(), filters.genres.len());
    let (glyph, type_count) = match filters.categories.first() {
        // A single type's own icon already says what's chosen.
        Some(category) if types == 1 => (category.icon(), 0),
        _ => (&icons::LAYERS, types),
    };
    let ink = |chosen: usize| {
        if chosen > 0 { th.accent_hover } else { th.text }
    };
    let count = |n: usize, key: &str, x: f32| {
        (n > 0).then(|| {
            text(n.to_string())
                .key(key)
                .font(TextStyle::new(10.0, 700.0).lh(10.0))
                .color(th.accent_hover)
                .pin(Some(x), Some(4.0), None, None)
                .a11y_hidden()
        })
    };
    let button = Button::icon(glyph, filters.name())
        .key(KEY)
        .variant(if open { Variant::Glass } else { Variant::Ghost })
        .ink(ink(types))
        .on_press(|s: &mut App, tx| {
            s.home.filters.open = !s.home.filters.open;
            // Choices change what's at the top, so show it.
            tx.scroll_to_instant(Page::Home.key(), 0.0, 0.0);
        })
        .build()
        .expanded(open)
        // The same size whatever is chosen.
        .w(2.0 * (PAD + GLYPH + GAP) + CHEVRON)
        .gap(GAP)
        .child(icon(&icons::TAG, GLYPH).color(ink(genres)))
        .child(icon(&icons::CHEVRON_DOWN, CHEVRON).color(th.muted))
        .children(count(type_count, "type-count", PAD + GLYPH + 1.0))
        .children(count(genres, "genre-count", PAD + 2.0 * GLYPH + GAP + 1.0));
    // The panel says it all, and a tooltip would cover it.
    if open { button.help("") } else { button }
}

fn panel(s: &App) -> El {
    let content = col()
        .key("filter-panel")
        .role("dialog")
        .label("Filters")
        .padding(8.0)
        .gap(8.0)
        .child(categories(&s.home.filters))
        .child(el().w_full().h(1.0).fill(t().line))
        .child(genre_grid(s));
    popover::raised(&t().kit, content, 12.0).fill(t().raised)
}

fn categories(filters: &Filters) -> El {
    // Together as wide as the genres, and each fits its name when chosen.
    let choices = [
        (None, 84.0),
        (Some(Category::Movies), 112.0),
        (Some(Category::Shows), 136.0),
        (Some(Category::Anime), 110.0),
    ];
    row().gap(2.0).children(choices.map(|(category, w)| {
        choice(
            category.map_or("All", Category::label),
            Some(category.map_or(&icons::LAYERS, Category::icon)),
            category.map_or(filters.categories.is_empty(), |c| {
                filters.categories.contains(&c)
            }),
            move |s| toggle(&mut s.home.filters.categories, category),
        )
        .w(w)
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
            choice(genre.unwrap_or("All genres"), None, selected, move |s| {
                toggle(&mut s.home.filters.genres, value.clone())
            })
            .w(148.0)
        })
        .collect();
    let mut grid = col().gap(2.0);
    let mut choices = choices.into_iter().peekable();
    while choices.peek().is_some() {
        grid = grid.child(row().gap(2.0).children(choices.by_ref().take(COLUMNS)));
    }
    grid
}

fn choice(
    label: &str,
    glyph: Option<&'static Icon>,
    selected: bool,
    choose: impl Fn(&mut App) + 'static,
) -> El {
    let th = t();
    let ink = if selected { th.text } else { th.muted };
    row()
        .key(format!("choice-{label}"))
        .h(30.0)
        .px(10.0)
        .gap(8.0)
        .hover_group()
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
        .children(glyph.map(|i| icon(i, 16.0).color(ink).group_color(th.text)))
        .child(
            text(label)
                .font(if selected {
                    ty::SMALL_STRONG
                } else {
                    ty::SMALL
                })
                .color(ink)
                .group_color(th.text)
                .truncate()
                .grow(1.0),
        )
        .children(selected.then(|| icon(&icons::CHECK, 14.0).color(th.text)))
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
