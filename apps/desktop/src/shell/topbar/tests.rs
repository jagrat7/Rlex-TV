//! The top bar over a scrolled page: it takes the pointer, and the posters
//! under it don't.

use rune::{PointerButton, Runtime};

use super::BAR_H;
use crate::app::search::FIELD;
use crate::app::{Action, App, DetailTarget, Load, Meta, Page};
use crate::tests::{runtime, settle};

const POSTER: &str = "home-0/scroll/#0/0/poster";

/// Home without a billboard, scrolled until its first row of posters is
/// under the bar and reaches well below it.
fn posters_under_the_bar() -> Runtime<App> {
    let mut rt = runtime();
    let titles: Vec<Meta> = (0..30)
        .map(|i| {
            serde_json::from_value(serde_json::json!({
                "id": format!("tt{i}"), "type": "movie", "name": format!("Film {i}")
            }))
            .unwrap()
        })
        .collect();
    rt.update(move |s, _| {
        s.sync_home();
        for row in &mut s.home.rows {
            row.items = Load::Ready(titles.clone());
        }
    });
    settle(&mut rt);
    let (_, y) = rt.find(POSTER).expect("the first poster is built");
    scroll_home(&mut rt, y - BAR_H);
    let (_, y) = rt.find(POSTER).expect("the first poster is still built");
    assert!(
        (y - BAR_H).abs() < 2.0,
        "the poster's middle is at the bar's edge, not {y}"
    );
    rt
}

fn scroll_home(rt: &mut Runtime<App>, y: f32) {
    rt.update(move |_, tx| tx.scroll_to_instant(Page::Home.key(), 0.0, y));
    settle(rt);
}

/// How visible the most visible poster's quick Play is: it shows on hover.
fn hovered(rt: &Runtime<App>) -> f32 {
    rt.elements()
        .iter()
        .filter(|e| e.path.contains("/poster/") && e.label.as_deref() == Some("Play"))
        .map(|e| e.opacity)
        .fold(0.0, f32::max)
}

fn click(rt: &mut Runtime<App>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn rect(rt: &Runtime<App>, key: &str) -> [f32; 4] {
    let elements = rt.elements();
    let found = elements.iter().find(|e| e.key.as_deref() == Some(key));
    found.unwrap_or_else(|| panic!("{key} is on screen")).rect
}

#[test]
fn nothing_under_the_bar_is_hovered_or_opened_through_it() {
    let mut rt = posters_under_the_bar();
    for y in [1.0, 14.0, 32.0, 50.0, BAR_H - 1.0] {
        for x in (4..1264).step_by(28) {
            let x = x as f32;
            rt.pointer_move(x, y);
            for _ in 0..4 {
                rt.frame(1.0 / 15.0);
            }
            assert!(hovered(&rt) < 0.01, "a poster lights up at {x}, {y}");
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
            rt.update(|s, _| s.home.filters.close());
            let s = &rt.state;
            assert!(s.nav.details.is_empty(), "a poster opens at {x}, {y}");
            assert!(s.starting.is_none(), "a poster plays at {x}, {y}");
            if s.nav.page != Page::Home || s.bar.get() < 1.0 {
                rt = posters_under_the_bar();
            }
        }
    }
    // The same posters, just below the bar.
    for i in 0..6 {
        let x = 60.0 + 170.0 * i as f32;
        rt.pointer_move(x, BAR_H + 20.0);
        settle(&mut rt);
        assert!(hovered(&rt) > 0.99, "the poster at {x} lights up");
    }
    click(&mut rt, 60.0, BAR_H + 20.0);
    assert_eq!(rt.state.nav.details[0].target.id, "tt0");
}

#[test]
fn the_links_fill_the_bar_and_leave_no_gap() {
    let mut rt = posters_under_the_bar();
    let [home, library] = ["nav-page-home", "nav-page-library"].map(|key| rect(&rt, key));
    for [_, y, w, h] in [home, library, rect(&rt, "brand")] {
        assert!(y <= 0.0 && y + h >= BAR_H && w >= 60.0);
    }
    assert!((home[0] + home[2] - library[0]).abs() < 0.5);
    let corners = |[x, _, w, _]: [f32; 4]| [(x + 1.0, 1.0), (x + w - 1.0, BAR_H - 1.0)];
    for (x, y) in corners(library) {
        click(&mut rt, x, y);
        assert_eq!(rt.state.nav.page, Page::Library, "at {x}, {y}");
        rt.update(|s, tx| s.act(Action::Go(Page::Home), tx));
        settle(&mut rt);
    }
    for (x, y) in corners(home).into_iter().chain(corners(rect(&rt, "brand"))) {
        rt.update(|s, tx| s.act(Action::Go(Page::Library), tx));
        settle(&mut rt);
        click(&mut rt, x, y);
        assert_eq!(rt.state.nav.page, Page::Home, "at {x}, {y}");
    }
}

#[test]
fn the_underline_sits_under_the_label_of_the_page_showing() {
    let mut rt = posters_under_the_bar();
    for page in [Page::Home, Page::Library] {
        rt.update(move |s, tx| s.act(Action::Go(page), tx));
        for _ in 0..4 {
            settle(&mut rt);
        }
        let elements = rt.elements();
        let label = elements
            .iter()
            .find(|e| e.path.contains("topbar") && e.text.as_deref() == Some(page.label()))
            .expect("the label shows")
            .rect;
        let underline = rect(&rt, "underline");
        assert!(
            (underline[0] - label[0]).abs() < 1.0,
            "{underline:?} {label:?}"
        );
        assert!(
            (underline[2] - label[2]).abs() < 1.0,
            "{underline:?} {label:?}"
        );
        assert!(underline[1] >= label[1] + label[3]);
    }
}

#[test]
fn the_wheel_and_the_mouses_back_button_work_over_the_bar() {
    let mut rt = posters_under_the_bar();
    for key in ["nav-page-library", "brand", "topbar", FIELD, "Settings"] {
        let (_, before) = rt.find(POSTER).unwrap();
        let (x, y) = rt.find(key).unwrap();
        rt.pointer_move(x, y);
        rt.wheel(x, y, -20.0);
        settle(&mut rt);
        let (_, after) = rt.find(POSTER).unwrap();
        assert!(after < before - 5.0, "the page scrolls over {key}");
    }

    let target = DetailTarget {
        kind: "movie".into(),
        id: "local:/films/one.mkv".into(),
        name: "One".into(),
        poster: None,
    };
    rt.update(move |s, tx| {
        s.act(Action::Open(target), tx);
        s.act(Action::AddSource, tx);
    });
    settle(&mut rt);
    assert_eq!(rt.state.nav.page, Page::Settings);
    let (x, y) = rt.find("nav-page-library").unwrap();
    rt.button_down(x, y, PointerButton::Back);
    rt.button_up(x, y, PointerButton::Back);
    settle(&mut rt);
    assert_eq!(rt.state.nav.page, Page::Home);
    assert_eq!(rt.state.nav.details.len(), 1);
}

#[test]
fn the_page_scroll_bar_can_be_dragged_from_the_top_of_the_page() {
    let mut rt = posters_under_the_bar();
    scroll_home(&mut rt, 0.0);
    let (_, before) = rt.find(POSTER).unwrap();
    let x = 1280.0 - 5.0;
    rt.pointer_move(x, BAR_H + 6.0);
    settle(&mut rt);
    rt.pointer_down(x, BAR_H + 6.0);
    rt.pointer_move(x, BAR_H + 60.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x, BAR_H + 60.0);
    settle(&mut rt);
    let (_, after) = rt.find(POSTER).unwrap_or((0.0, f32::MIN));
    assert!(after < before - 40.0, "dragging the thumb scrolls the page");
}
