//! Home: a featured title across the top, then shelves: what you were
//! watching (one click resumes), what the library just gained, and the
//! catalogs every source offers, two lines each, the catalogs in a new order
//! every launch. Every poster plays from its hover button; clicking the
//! poster opens its details.

pub mod filters;

use std::f32::consts::{FRAC_PI_2, PI};
use std::hash::{DefaultHasher, Hash, Hasher};

use rune::{Cx, El, SurfaceFit, col, el, row, text};

use crate::app::format::{fmt_runtime, fmt_time_left, short_episode};
use crate::app::play::item_from_entry;
use crate::app::poster::{CARD_W, Card, remote_label};
use crate::app::ratings::badges;
use crate::app::strip::{lines_for, skeleton_strip, strip};
use crate::app::theme::{space, t, ty};
use crate::app::topbar::BAR_H;
use crate::app::widgets::{Button, Size, Variant, cover, dotted, error_text, muted, skeleton};
use crate::app::{Action, App, DetailTarget, Load, Page, icons, on, scroller};
use rlex_core::addons::Meta;
use rlex_core::services::CatalogRef;

/// How many of the first row's titles take turns being featured.
const FEATURED_POOL: usize = 8;
/// How far the shelves ride up over the bottom of the billboard.
const OVERLAP: f32 = 72.0;

/// Applies the mutually exclusive poster actions for a title card.
/// Quick Play cards click to play and expose Details. Other cards click to
/// open Details and expose Play.
pub fn title_card_actions(s: &App, card: Card, kind: &str, play: Action, details: Action) -> Card {
    if s.quick_play_enabled(kind) {
        card.on_open(play).on_info(details)
    } else {
        card.on_open(details).on_play(play)
    }
}

pub struct Home {
    /// As the sources list them; [`Home::shelves`] has the order they show in.
    pub rows: Vec<Shelf>,
    pub filters: filters::Filters,
    /// Bumped whenever the catalog list changes, so late results for an old
    /// list are dropped.
    generation: u64,
    /// Orders the shelves and picks the billboard's title: new every launch.
    /// `None` keeps the sources' order.
    pub(crate) seed: Option<u64>,
}

impl Default for Home {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            filters: filters::Filters::default(),
            generation: 0,
            // Headless renders show the same page every time.
            seed: (!rune::is_headless()).then(rand::random),
        }
    }
}

pub struct Shelf {
    pub catalog: CatalogRef,
    pub items: Load<Vec<Meta>>,
}

impl Home {
    /// The shelves in this launch's order, each with its index in `rows`.
    /// Each one's place comes from the seed and its own catalog, so none move
    /// when more loads, a filter changes or a source comes or goes.
    fn shelves(&self) -> Vec<(usize, &Shelf)> {
        let mut shelves: Vec<_> = self.rows.iter().enumerate().collect();
        if let Some(seed) = self.seed {
            shelves.sort_by_cached_key(|(_, row)| {
                let CatalogRef {
                    base_url, kind, id, ..
                } = &row.catalog;
                let mut hasher = DefaultHasher::new();
                (seed, base_url, kind, id).hash(&mut hasher);
                hasher.finish()
            });
        }
        shelves
    }

    /// The billboard's title: one with artwork from the first row that has
    /// titles. Rows are taken in the sources' order, best known first, waiting
    /// on one still loading, so the pick doesn't change as later rows arrive.
    /// `None` while it loads.
    fn featured(&self) -> Option<&Meta> {
        let items = self.rows.iter().find_map(|row| match &row.items {
            Load::Ready(items) if !items.is_empty() => Some(Some(items)),
            Load::Loading => Some(None),
            _ => None,
        })??;
        let pool: Vec<&Meta> = items
            .iter()
            .filter(|m| m.background.is_some())
            .take(FEATURED_POOL)
            .collect();
        match pool.len() {
            0 => items.first(),
            n => Some(pool[self.seed.unwrap_or(0) as usize % n]),
        }
    }

    fn featured_loading(&self) -> bool {
        self.featured().is_none()
            && self
                .rows
                .iter()
                .any(|row| matches!(row.items, Load::Loading))
    }
}

impl App {
    /// Reloads the shelves when the set of catalogs changed (a source was
    /// added or removed); otherwise leaves what's loaded alone.
    pub fn sync_home(&mut self) {
        let catalogs = self.catalog.home_catalogs(self.prefs.sources());
        if catalogs
            .iter()
            .eq(self.home.rows.iter().map(|row| &row.catalog))
        {
            return;
        }
        self.home.generation += 1;
        let generation = self.home.generation;
        self.home.rows = catalogs
            .into_iter()
            .map(|catalog| Shelf {
                catalog,
                items: Load::Loading,
            })
            .collect();
        for (i, row) in self.home.rows.iter().enumerate() {
            self.bg
                .run(self.catalog.catalog(&row.catalog), move |s, items, _| {
                    if s.home.generation != generation {
                        return;
                    }
                    if let Some(row) = s.home.rows.get_mut(i) {
                        row.items = Load::from_result(items);
                    }
                    if let Some(id) = s.home.featured().map(|m| m.id.clone()) {
                        s.load_ratings(&id);
                    }
                });
        }
    }
}

pub fn page(s: &App, cx: &mut Cx<App>) -> El {
    let [w, h] = cx.layout_size("app").unwrap_or([1280.0, 800.0]);
    let scale = cx.env().scale;
    let filtered = s.home.filters.active();
    let billboard = if filtered {
        None
    } else {
        billboard(s, w, (h * 0.68).clamp(440.0, 660.0))
    };
    let has_billboard = billboard.is_some();

    let mut shelves = col().key("shelves").w_full().gap(space::SECTION).pb(64.0);
    shelves = if has_billboard {
        shelves.mt(-OVERLAP)
    } else {
        shelves.pt(BAR_H + 24.0)
    };
    if !filtered {
        shelves = shelves
            .children(continue_watching(s, scale))
            .children(recently_added(s, scale));
    }
    let mut shown = false;
    for (i, row) in s.home.shelves() {
        let body = match &row.items {
            Load::Loading => skeleton_strip(2),
            Load::Failed(err) => {
                error_text(format!("Couldn't load this list: {err}")).mx(space::PAGE)
            }
            Load::Ready(items) if items.is_empty() && !filtered => {
                muted("Nothing here yet.").mx(space::PAGE)
            }
            Load::Ready(items) => {
                let titles: Vec<_> = items.iter().filter(|m| s.home.filters.matches(m)).collect();
                if titles.is_empty() {
                    continue;
                }
                let key = if filtered { "filtered" } else { "home" };
                let lines = lines_for(titles.len(), w);
                strip(s, &format!("{key}-{i}"), titles.len(), lines, |i| {
                    meta_card(s, i, titles[i], CARD_W, scale)
                })
            }
        };
        shown = true;
        shelves = shelves.child(shelf(&row.catalog.title, body));
    }
    if filtered && !shown {
        shelves = shelves.child(muted("No matching titles. Try another genre.").mx(space::PAGE));
    }
    scroller(
        s,
        Page::Home,
        col()
            .key("home")
            .w_full()
            .children(billboard)
            .child(shelves),
    )
}

/// A titled shelf: the heading in the page margin, the strip edge to edge.
pub fn shelf(title: &str, body: El) -> El {
    col()
        .key(title)
        .w_full()
        .gap(12.0)
        .child(
            text(title)
                .font(ty::HEADING)
                .color(t().text)
                .px(space::PAGE),
        )
        .child(body)
}

/// A strip of catalog titles: clicking opens one, its Play plays it.
pub fn meta_strip(s: &App, key: &str, items: &[Meta], scale: f32) -> El {
    strip(s, key, items.len(), 1, |i| {
        meta_card(s, i, &items[i], CARD_W, scale)
    })
}

fn catalog_availability(s: &App, id: &str) -> Option<String> {
    let library = s.collection.library();
    let belongs =
        |f: &&rlex_core::library::LocalFile| f.matched.as_ref().is_some_and(|m| m.id == id);
    let mut peers = library.shared.iter().filter(belongs).peekable();
    peers.peek()?;
    remote_label(peers.chain(library.files.iter().filter(belongs).take(1)))
}

pub fn meta_card(s: &App, i: usize, meta: &Meta, width: f32, scale: f32) -> El {
    let target = DetailTarget::from_meta(meta);
    title_card_actions(
        s,
        Card::new(format!("{i}"), meta.name.clone())
            .poster(meta.poster.as_deref())
            .subtitle(meta.year_label().map(str::to_string))
            .availability(catalog_availability(s, &meta.id))
            .rating(meta.imdb_rating.as_deref())
            .width(width)
            .busy(s.is_starting(&meta.id)),
        &meta.kind,
        Action::PlayTitle(target.clone()),
        Action::Open(target),
    )
    .build(s, scale)
}

fn continue_watching(s: &App, scale: f32) -> Option<El> {
    let entries = s.history.watch().continue_watching();
    if entries.is_empty() {
        return None;
    }
    let cards = strip(s, "home-continue", entries.len(), 1, |i| {
        let entry = &entries[i];
        let left = (entry.duration > 0.0).then(|| fmt_time_left(entry.position, entry.duration));
        let item = item_from_entry(entry);
        let target = DetailTarget::from_entry(entry);
        title_card_actions(
            s,
            Card::new(format!("{i}"), entry.name.clone())
                .poster(entry.poster.as_deref())
                .subtitle(Some(dotted([
                    entry.episode_label.as_deref().map(short_episode),
                    left,
                ])))
                .availability(remote_label(
                    &s.collection
                        .local_files(&entry.meta_id, Some(&entry.video_id)),
                ))
                .progress(Some(entry.progress()))
                .busy(s.is_starting(&entry.video_id)),
            &entry.kind,
            Action::PlayVideo(item),
            Action::Open(target),
        )
        .build(s, scale)
    });
    Some(shelf("Continue watching", cards))
}

fn recently_added(s: &App, scale: f32) -> Option<El> {
    let titles = s.collection.library().recently_added(20);
    if titles.is_empty() {
        return None;
    }
    let cards = strip(s, "home-recent", titles.len(), 1, |i| {
        let title = &titles[i];
        let target = DetailTarget::from_title(title);
        title_card_actions(
            s,
            Card::new(format!("{i}"), title.name.clone())
                .poster(title.poster.as_deref())
                .subtitle(crate::app::library::library_caption(title))
                .availability(remote_label(&title.files))
                .busy(s.is_starting(&title.meta_id)),
            &title.kind,
            Action::PlayTitle(target.clone()),
            Action::Open(target),
        )
        .build(s, scale)
    });
    Some(shelf("New in your library", cards))
}

/// The featured title across the top: its backdrop, logo, scores, story,
/// and Play.
fn billboard(s: &App, width: f32, height: f32) -> Option<El> {
    let th = t();
    let stage = el().key("billboard").w_full().h(height).fill(th.raised);
    let text_box = |e: El| {
        e.pin(Some(space::PAGE), None, None, Some(OVERLAP + 40.0))
            .w((width * 0.46).clamp(400.0, 560.0))
    };
    if s.home.featured_loading() {
        return Some(
            stage.child(text_box(
                col()
                    .gap(14.0)
                    .child(skeleton(Some(340.0), 76.0))
                    .child(skeleton(Some(220.0), 16.0))
                    .child(skeleton(None, 14.0))
                    .child(skeleton(Some(300.0), 14.0))
                    .child(
                        row()
                            .gap(12.0)
                            .pt(8.0)
                            .child(skeleton(Some(130.0), 46.0))
                            .child(skeleton(Some(150.0), 46.0)),
                    ),
            )),
        );
    }
    let meta = s.home.featured()?;
    let target = DetailTarget::from_meta(meta);
    let series = meta.kind == "series";
    let facts = dotted([
        meta.year_label().map(str::to_string),
        (!series)
            .then(|| meta.runtime.as_deref().map(fmt_runtime))
            .flatten(),
        Some(if series { "Series" } else { "Movie" }.to_string()),
        catalog_availability(s, &meta.id),
    ]);

    let mut info = col()
        .gap(14.0)
        .child(title_art(s, meta, 420.0, 120.0, ty::DISPLAY));
    info = info.child(
        row()
            .gap(16.0)
            .center_y()
            .children(badges(
                s.catalog.ratings(&meta.id).as_ref(),
                meta.imdb_rating.as_deref(),
                false,
            ))
            .child(
                text(facts)
                    .font(ty::SMALL_STRONG)
                    .color(th.text.alpha(0.88)),
            ),
    );
    let genres = meta.genres().iter().take(3).cloned().collect::<Vec<_>>();
    if !genres.is_empty() {
        info = info.child(text(genres.join("  •  ")).font(ty::SMALL).color(th.muted));
    }
    if let Some(about) = &meta.description {
        info = info.child(
            text(about.clone())
                .font(ty::BODY)
                .color(th.text.alpha(0.9))
                .max_lines(3),
        );
    }
    info = info.child(
        row()
            .gap(12.0)
            .pt(8.0)
            .child(
                Button::new(if s.is_starting(&meta.id) {
                    "Starting…"
                } else {
                    "Play"
                })
                .with_icon(&icons::PLAY)
                .variant(Variant::Light)
                .size(Size::Large)
                .busy(s.is_starting(&meta.id))
                .key("billboard-play")
                .on_press(on(Action::PlayTitle(target.clone())))
                .build(),
            )
            .child(
                Button::new("More info")
                    .with_icon(&icons::INFO)
                    .variant(Variant::Glass)
                    .size(Size::Large)
                    .key("billboard-info")
                    .on_press(on(Action::Open(target)))
                    .build(),
            ),
    );

    let mut stage = stage;
    if let Some(url) = &meta.background {
        stage = stage.child(cover().pixels_fit(&s.images.get(url, None).pixels, SurfaceFit::Fill));
    }
    Some(stage.child(backdrop_shade(th.bg)).child(text_box(info)))
}

/// Darkens artwork on the left for the text, and fades its bottom into the
/// page.
pub fn backdrop_shade(bg: rune::Color) -> El {
    cover()
        .child(cover().linear_gradient(
            FRAC_PI_2,
            [
                (0.0, bg.alpha(0.92)),
                (0.38, bg.alpha(0.55)),
                (0.7, bg.alpha(0.0)),
            ],
        ))
        .child(
            cover().linear_gradient(PI, [(0.5, bg.alpha(0.0)), (0.85, bg.alpha(0.7)), (1.0, bg)]),
        )
}

/// A title's logo art, or its name in big type when it has none (or it
/// didn't load).
pub fn title_art(s: &App, meta: &Meta, w: f32, h: f32, font: rune::TextStyle) -> El {
    let name = || {
        text(meta.name.clone())
            .font(font)
            .color(t().text)
            .max_lines(2)
    };
    match meta.logo.as_deref().map(|url| s.images.get(url, None)) {
        // Only the height is set: the logo's own shape gives the width, so
        // it sits flush left however wide it is.
        Some(art) if !art.failed => el()
            .key("logo")
            .h(h)
            .max_w(w)
            .self_start()
            .pixels_fit(&art.pixels, SurfaceFit::Fit)
            .label(meta.name.clone()),
        _ => name(),
    }
}

#[cfg(test)]
mod tests;
