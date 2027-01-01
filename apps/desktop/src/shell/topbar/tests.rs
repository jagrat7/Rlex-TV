//! The top bar over a scrolled page: it takes the pointer, and the posters
//! under it don't.

use rune::{Key, PointerButton, Runtime};

use super::BAR_H;
use crate::app::search::FIELD;
use crate::app::{Action, App, DetailTarget, Load, Meta, Page};
use crate::tests::{key, press, runtime, settle};

const POSTER: &str = "home-0/scroll/#0/0/poster";

/// Home without a billboard, scrolled until its first row of posters is
/// under the bar and reaches well below it.
fn posters_under_the_bar() -> Runtime<App> {
    scrolled_home().0
}

/// [`posters_under_the_bar`], and how far down it's scrolled.
fn scrolled_home() -> (Runtime<App>, f32) {
    let mut rt = runtime();
    // Enough to cross the window.
    let titles: Vec<Meta> = (0..9)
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
    let scrolled = y - BAR_H;
    scroll_home(&mut rt, scrolled);
    let (_, y) = rt.find(POSTER).expect("the first poster is still built");
    assert!(
        (y - BAR_H).abs() < 2.0,
        "the poster's middle is at the bar's edge, not {y}"
    );
    (rt, scrolled)
}

fn scroll_home(rt: &mut Runtime<App>, y: f32) {
    rt.update(move |_, tx| tx.scroll_to_instant(Page::Home.key(), 0.0, y));
    settle(rt);
}

/// Whether pointing at `x, y` starts to show any poster's quick Play.
fn lights_a_poster(rt: &mut Runtime<App>, x: f32, y: f32) -> bool {
    rt.pointer_move(x, y);
    for _ in 0..2 {
        rt.frame(1.0 / 15.0);
    }
    rt.elements().iter().any(|e| {
        e.path.contains("/poster/") && e.label.as_deref() == Some("Play") && e.opacity > 0.01
    })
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
    let (mut rt, scrolled) = scrolled_home();
    // Above, through and below the buttons and the search box.
    for y in [1.0, BAR_H / 2.0, BAR_H - 1.0] {
        for x in (4..1264).step_by(28) {
            let x = x as f32;
            let (_, poster) = rt.find(POSTER).expect("the first poster is built");
            assert!(
                (poster - BAR_H).abs() < 2.0,
                "{x}, {y}: the posters moved to {poster}"
            );
            assert!(
                !lights_a_poster(&mut rt, x, y),
                "a poster lights up at {x}, {y}"
            );
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
            let s = &rt.state;
            assert!(s.nav.details.is_empty(), "a poster opens at {x}, {y}");
            assert!(s.starting.is_none(), "a poster plays at {x}, {y}");
            // The press may have been on a link, a button or the search box.
            rt.update(move |s, tx| {
                s.show(Page::Home, tx);
                tx.scroll_to_instant(Page::Home.key(), 0.0, scrolled);
            });
            rt.frame(1.0 / 60.0);
        }
    }
    // The same posters, just below the bar.
    for i in 0..6 {
        let x = 60.0 + 170.0 * i as f32;
        let lit = lights_a_poster(&mut rt, x, BAR_H + 20.0);
        assert!(lit, "the poster at {x} lights up");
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

const MENUS: [(&str, &str); 2] = [
    ("filter-category", "category-panel"),
    ("filter-genre", "genre-panel"),
];

fn open_panels(rt: &Runtime<App>) -> Vec<&'static str> {
    let panels = MENUS.map(|(_, panel)| panel);
    panels
        .into_iter()
        .filter(|panel| rt.find(panel).is_some())
        .collect()
}

#[test]
fn a_filter_panel_opens_at_the_top_and_closes_from_anywhere_else() {
    let (mut rt, scrolled) = scrolled_home();
    for ((button, panel), (other, other_panel)) in [(MENUS[0], MENUS[1]), (MENUS[1], MENUS[0])] {
        scroll_home(&mut rt, scrolled);
        press(&mut rt, button);
        assert_eq!(open_panels(&rt), [panel]);
        let elements = rt.elements();
        let pressed = elements.iter().find(|e| e.key.as_deref() == Some(button));
        assert_eq!(pressed.unwrap().help, None, "no tooltip over the panel");
        let (_, poster) = rt.find(POSTER).unwrap();
        assert!(poster > BAR_H + 2.0, "{button} shows the top of the page");

        press(&mut rt, other);
        assert_eq!(open_panels(&rt), [other_panel]);
        press(&mut rt, other);
        assert!(open_panels(&rt).is_empty(), "{other} closes its own panel");

        press(&mut rt, button);
        key(&mut rt, Key::Escape);
        assert!(open_panels(&rt).is_empty());
        assert_eq!(rt.presented_focus_key(), Some(button));

        // The page, the empty part of the bar, and the search box.
        let [x, y, _, h] = rect(&rt, "filters");
        let (search_x, search_y) = rt.find(FIELD).unwrap();
        for (x, y) in [(40.0, 700.0), (x - 20.0, y + h / 2.0), (search_x, search_y)] {
            press(&mut rt, button);
            assert_eq!(open_panels(&rt), [panel]);
            click(&mut rt, x, y);
            assert!(open_panels(&rt).is_empty(), "a press at {x}, {y} closes it");
            assert!(rt.state.nav.details.is_empty(), "and does nothing else");
        }
    }
}

#[test]
fn the_filter_buttons_keep_their_size_and_name_every_choice() {
    let mut rt = runtime();
    let titles: Vec<Meta> = serde_json::from_value(serde_json::json!([{
        "id": "tt1", "type": "movie", "name": "Film",
        "genres": ["Action", "Adventure", "Documentary"]
    }]))
    .unwrap();
    rt.update(move |s, _| {
        s.sync_home();
        for row in &mut s.home.rows {
            row.items = Load::Ready(titles.clone());
        }
    });
    settle(&mut rt);
    let steps = [
        ("", ["Type", "Genre"]),
        ("Movies", ["Type: Movies", "Genre"]),
        ("Documentary", ["Type: Movies", "Genre: Documentary"]),
        (
            "Adventure",
            ["Type: Movies", "Genre: Adventure + Documentary"],
        ),
        (
            "TV Shows",
            ["Type: Movies + TV Shows", "Genre: Adventure + Documentary"],
        ),
        (
            "Action",
            [
                "Type: Movies + TV Shows",
                "Genre: Action + Adventure + Documentary",
            ],
        ),
        (
            "Anime",
            [
                "Type: Movies + TV Shows + Anime",
                "Genre: Action + Adventure + Documentary",
            ],
        ),
    ];
    for (chosen, labels) in steps {
        if !chosen.is_empty() {
            let (menu, _) = MENUS[usize::from(!["Movies", "TV Shows", "Anime"].contains(&chosen))];
            press(&mut rt, menu);
            press(&mut rt, &format!("choice-{chosen}"));
            key(&mut rt, Key::Escape);
        }
        for ((button, _), label) in MENUS.into_iter().zip(labels) {
            let elements = rt.elements();
            let found = elements.iter().find(|e| e.key.as_deref() == Some(button));
            let found = found.unwrap();
            assert_eq!(found.label.as_deref(), Some(label));
            assert_eq!(found.help.as_deref(), Some(label), "the tooltip");
            // No count when nothing is chosen, or when a type's own icon says it.
            let chosen = label.split(": ").nth(1).map(|c| c.split(" + ").count());
            let count = chosen.filter(|n| *n > 1 || label.starts_with("Genre"));
            let shown = elements.iter().find_map(|e| {
                let text = e.text.clone()?;
                e.path.contains(&format!("{button}/")).then_some(text)
            });
            assert_eq!(shown, count.map(|n| n.to_string()), "{label}");
        }
        for parked in [false, true] {
            rt.update(move |s, _| {
                s.nav.parked = Vec::new();
                if parked {
                    s.open_detail(DetailTarget {
                        kind: "movie".into(),
                        id: "local:/films/long.mkv".into(),
                        name: "A film with a name much longer than the bar has room for".into(),
                        poster: None,
                    });
                    s.nav.parked = std::mem::take(&mut s.nav.details);
                }
            });
            for w in [800.0, 960.0, 1280.0] {
                rt.set_viewport((w, 600.0), 1.0);
                settle(&mut rt);
                let bar: Vec<_> = ["brand", "nav", "filter-category", "filter-genre", FIELD]
                    .into_iter()
                    .chain(["Settings"])
                    .map(|key| (key, rect(&rt, key)))
                    .collect();
                for pair in bar.windows(2) {
                    let (left, right) = (pair[0], pair[1]);
                    assert!(
                        left.1[0] + left.1[2] <= right.1[0] + 24.0 * f32::from(left.0 == "brand"),
                        "{w}, {chosen}, back {parked}: {left:?} runs into {right:?}"
                    );
                }
                assert!(bar[0].1[0] >= 0.0);
                let [x, _, settings, _] = bar[5].1;
                assert!(
                    x + settings <= w - 31.0,
                    "{w}, {chosen}, back {parked}: {x}"
                );
                assert!(bar[2].1[2] == 34.0 && bar[3].1[2] == 34.0 && bar[4].1[2] >= 129.0);
            }
        }
        rt.update(|s, _| s.nav.parked = Vec::new());
        rt.set_viewport((1280.0, 800.0), 1.0);
        settle(&mut rt);
    }
}
