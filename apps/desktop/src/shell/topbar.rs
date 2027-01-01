//! The top bar, laid over the page: the brand, the pages, search and
//! Settings. Clear over a page's artwork, it darkens as the page scrolls
//! under it (a live value the page sets, so scrolling never runs the view).

use std::f32::consts::PI;

use rune::{Cursor, Cx, El, el, row, spacer, text};
use rune_kit::TextInput;

use crate::app::theme::{motion, space, t, ty};
use crate::app::widgets::{Button, Variant, cover};
use crate::app::{Action, App, Page, home, icons, on, search};

#[cfg(test)]
mod tests;

pub const BAR_H: f32 = 64.0;

/// How far a link's hit target reaches past its label on each side.
const LINK_PAD: f32 = 12.0;

/// The bar takes every press and hover on it, so nothing scrolled under it
/// lights up or opens; the wheel still scrolls the page. What opens from the
/// bar goes into `layer`, over the page.
pub fn bar(s: &App, cx: &mut Cx<App>, layer: &mut Vec<El>) -> El {
    let th = t();
    let gradient = cover().linear_gradient(PI, [(0.0, th.bg.alpha(0.92)), (1.0, th.bg.alpha(0.0))]);
    // A fill, not a backdrop blur: the bar is always up, and a blur would hold
    // its textures for as long as the window is.
    let shade = cover().fill(th.bg.alpha(0.94)).live_opacity(&s.bar).child(
        el().pin(Some(0.0), None, Some(0.0), Some(0.0))
            .h(1.0)
            .fill(th.line),
    );

    let [w, _] = cx.layout_size("app").unwrap_or([1280.0, 800.0]);
    let mut bar = row()
        .key("topbar")
        .pin(Some(0.0), Some(0.0), Some(0.0), None)
        .h(BAR_H)
        .px(space::PAGE)
        .gap(if w < 960.0 { 16.0 } else { 30.0 })
        .center_y()
        .no_window_drag()
        .wheel_scrolls(s.nav.page.key())
        .on_press(|s: &mut App| s.home.filters.close())
        .child(gradient)
        .child(shade);
    if let Some(parked) = s.nav.parked.last() {
        let label = format!("Back to {}", parked.target.name);
        let back = |button: Button| {
            button
                .variant(Variant::Glass)
                .on_press(on(Action::Back))
                .build()
        };
        bar = bar.child(if w < 1100.0 {
            back(Button::icon(&icons::ARROW_LEFT, label))
        } else {
            back(Button::new(label).with_icon(&icons::ARROW_LEFT))
                .min_w(72.0)
                .max_w(220.0)
                // Shortens before the filter buttons do.
                .shrink_by(10_000.0)
        });
    }
    bar.child(brand(s))
        .child(nav(s, cx))
        .child(spacer())
        .children((s.nav.page == Page::Home).then(|| home::filters::buttons(s, layer)))
        .child({
            let field = TextInput::new(&s.search.edit)
                .placeholder("Titles, people, genres")
                .label("Search")
                .leading_icon(&icons::SEARCH)
                .width(None);
            // Clearing is offered once there's something to clear.
            if s.search.edit.text.is_empty() {
                field
            } else {
                field.clear_button()
            }
            .on_edit(|s: &mut App| &mut s.search.edit)
            .on_change(|s: &mut App, tx| s.search_changed(tx))
            // Esc clears the search and goes back to where you were.
            .on_key(|s: &mut App, ev, tx| {
                if ev.key != rune::Key::Escape {
                    return false;
                }
                tx.blur();
                s.search.edit.clear();
                s.search_changed(tx);
                true
            })
            .on_submit(|s: &mut App, _| s.search.run_now(&s.catalog, s.prefs.sources()))
            .build(&th.kit)
            .key(search::FIELD)
            // Takes the room the bar has left, ahead of the spacer.
            .grow(1000.0)
            .min_w(130.0)
            .max_w(280.0)
            .on_any_press(|s: &mut App, _, p, _| {
                if (0.0..=p.w).contains(&p.x) && (0.0..=p.h).contains(&p.y) {
                    s.home.filters.close();
                }
            })
        })
        .child({
            let here = s.nav.page == Page::Settings && s.nav.details.is_empty();
            let gear = Button::icon(&icons::SETTINGS, "Settings")
                .variant(if here { Variant::Glass } else { Variant::Ghost })
                .on_press(on(Action::Go(Page::Settings)));
            gear.build()
        })
}

/// A link as tall as the bar, padded to be easy to hit. The padding takes no
/// room in the bar.
fn link(key: &str, to: Page) -> El {
    row()
        .key(key)
        .h(BAR_H)
        .px(LINK_PAD)
        .center_y()
        .hover_group()
        .cursor(Cursor::Pointer)
        .on_press(on(Action::Go(to)))
}

fn brand(s: &App) -> El {
    link("brand", Page::Home)
        .mx(-LINK_PAD)
        .gap(10.0)
        .role("link")
        .label("Rlex, home")
        .child(el().size(30.0, 30.0).pixels(&s.images.logo))
        .child(
            text("Rlex")
                .font(rune::TextStyle::new(21.0, 800.0).tracking(-0.4))
                .color(t().text),
        )
}

/// The page links, with an underline that slides to the one showing.
fn nav(s: &App, cx: &mut Cx<App>) -> El {
    let th = t();
    let current = s.nav.page;
    let mut links = row()
        .key("nav")
        .mx(-LINK_PAD)
        .h(BAR_H)
        .center_y()
        .role("tablist");
    for page in Page::NAV {
        let active = page == current;
        let font = if active {
            ty::LABEL
        } else {
            rune::TextStyle {
                weight: 500.0,
                ..ty::LABEL
            }
        };
        links = links.child(
            link(&link_key(page), page)
                .role("tab")
                .label(page.label())
                .checked(active)
                .focusable(true)
                // Inside the link: a ring around it would leave the window.
                .child(
                    el().pin(Some(3.0), Some(12.0), Some(3.0), Some(12.0))
                        .radius(8.0)
                        .focus_ring(2.0, 0.0, th.accent),
                )
                .child(
                    text(page.label())
                        .font(font)
                        .color(if active { th.text } else { th.muted })
                        .group_color(th.text),
                ),
        );
    }
    // The current link's place along the row, from the last layout.
    let link = Page::NAV
        .contains(&current)
        .then(|| cx.layout(&link_key(current)))
        .flatten();
    let (x, w, shown) = match (link, cx.layout("nav")) {
        (Some([x, _, w, _]), Some([row_x, ..])) => (x - row_x + LINK_PAD, w - 2.0 * LINK_PAD, 1.0),
        _ => (0.0, 0.0, 0.0),
    };
    links.child(
        el().key("underline")
            .absolute(x, BAR_H / 2.0 + 14.0)
            .size(w, 2.5)
            .radius(1.25)
            .fill(th.accent)
            .opacity(shown)
            .motion(motion::PANEL)
            .a11y_hidden(),
    )
}

fn link_key(page: Page) -> String {
    format!("nav-{}", page.key())
}
