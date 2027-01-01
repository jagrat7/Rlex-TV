//! How Find match and Fix match look.

use rune::{Color, Cursor, El, Key, SurfaceFit, Transition, col, el, row, text};
use rune_kit::TextInput;

use super::{MatchChoice, MatchDialog, chosen, count, season_name};
use crate::app::detail::Detail;
use crate::app::images::px;
use crate::app::theme::{float_shadow, t, ty};
use crate::app::widgets::{Button, Size, Tone, Variant, busy, dotted, error_text, muted, tag};
use crate::app::{App, Load, icons};
use rlex_core::addons::Meta;
use rlex_core::library::{Match, MatchSuggestion};

/// A result's height, with the gap under it.
const ROW_H: f32 = 72.0;

/// "Find match" on a title that matched nothing, "Fix match" on one that did;
/// nothing when none of its files are on this computer.
pub fn button(s: &App, d: &Detail) -> Option<El> {
    if s.own_files(&d.target.id).is_empty() {
        return None;
    }
    let id = d.id;
    let (label, variant) = if d.target.is_local() {
        ("Find match", Variant::Outline)
    } else {
        ("Fix match", Variant::Ghost)
    };
    let button = Button::new(label)
        .with_icon(&icons::SEARCH)
        .variant(variant)
        .size(Size::Small)
        .key("match")
        .on_press(move |s: &mut App, _| s.open_match_dialog(id, None))
        .build();
    Some(row().child(button))
}

/// The dialog over sheet `d`, when it's open.
pub fn dialog(s: &App, d: &Detail, window_h: f32, scale: f32) -> Option<El> {
    let MatchDialog::Open(search) = &d.match_dialog else {
        return None;
    };
    let th = t();
    let id = d.id;
    let title = if d.target.is_local() {
        "Find match"
    } else {
        "Fix match"
    };
    let applying = search.applying;
    let field = TextInput::new(&search.query)
        .placeholder("Title of the movie or show")
        .label("Title")
        .leading_icon(&icons::SEARCH)
        .width(None)
        .height(34.0)
        .disabled(applying)
        .on_edit_opt(move |s: &mut App| s.match_search_mut(id).map(|m| &mut m.query))
        .on_change(move |s: &mut App, _| s.match_query_changed(id))
        // Esc closes the dialog rather than only leaving the box.
        .on_key(move |s: &mut App, ev, _| {
            let escape = ev.key == Key::Escape;
            if escape {
                s.close_match_dialog(id);
            }
            escape
        })
        .on_submit(move |s: &mut App, _| s.search_match_candidates(id))
        .build(&th.kit)
        .key("match-field")
        .grow(1.0);

    // Room for the rows there are, scrolling past what the window holds.
    let above = 290.0 + if search.scopes.len() > 1 { 90.0 } else { 0.0 };
    let room = |rows: usize| (rows as f32 * ROW_H).min((window_h - above).max(ROW_H));
    let scopes = (search.scopes.len() > 1).then(|| {
        let chips = search.scopes.iter().enumerate();
        row()
            .key("match-scopes")
            .w_full()
            .gap(8.0)
            .flex_wrap()
            .role("tablist")
            .children(chips.map(|(i, scope)| {
                pill(format!("scope-{i}"), &scope.label, i == search.scope)
                    .role("tab")
                    .checked(i == search.scope)
                    .on_press(move |s: &mut App| {
                        if let Some(search) = s.match_search_mut(id).filter(|m| !m.applying) {
                            search.scope = i;
                        }
                    })
            }))
    });
    let results = match &search.found {
        _ if applying => busy("Looking up the automatic match…"),
        Load::Loading => busy("Searching…"),
        Load::Failed(err) => error_text(format!("Couldn't search: {err}")),
        _ if search.query.text.trim().is_empty() => muted("Type a title to search."),
        Load::Ready(found) if found.is_empty() => {
            muted("Nothing found. Try another spelling of the title.")
        }
        Load::Ready(found) => {
            // Clear of the scroll bar.
            let list = col()
                .w_full()
                .gap(4.0)
                .pr(12.0)
                .children(found.iter().map(|c| candidate_row(s, id, c, scale)));
            el().w_full()
                .h(room(found.len()))
                .child(crate::app::scroll::scroll_area(
                    "match-results",
                    0.0,
                    list,
                    |_| {},
                ))
        }
    };

    let files = &search.scopes[search.scope].files;
    let footer = row()
        .w_full()
        .gap(8.0)
        .pt(4.0)
        .center_y()
        .child(
            text(format!("Applies to {}", count(files.len())))
                .font(ty::CAPTION)
                .color(th.muted)
                .grow(1.0)
                .shrink(),
        )
        .child(
            Button::new("Keep unmatched")
                .variant(Variant::Ghost)
                .disabled(applying)
                .on_press(move |s: &mut App, _| s.apply_local_match(id, MatchChoice::Unmatched))
                .build(),
        )
        .child(
            Button::new("Use automatic match")
                .disabled(applying)
                .on_press(move |s: &mut App, _| s.apply_local_match(id, MatchChoice::Automatic))
                .build(),
        )
        .child(
            Button::new("Cancel")
                .variant(Variant::Ghost)
                .on_press(move |s: &mut App, _| s.close_match_dialog(id))
                .build(),
        );

    let panel = col()
        .key("match-dialog")
        .w(600.0)
        .padding(20.0)
        .gap(14.0)
        .radius(14.0)
        .fill(th.raised)
        .border(1.0, th.line)
        .box_shadow(float_shadow())
        .role("dialog")
        .label(title)
        .modal(true, move |s: &mut App| s.close_match_dialog(id))
        .transition(Transition::scale(0.96).combined(Transition::opacity()))
        .child(text(title).font(ty::HEADING).color(th.text))
        .children(scopes);
    let panel = match &search.seasons {
        Some((show, seasons)) => panel.child(season_step(id, show, seasons, files.len())),
        None => panel
            .child(
                row().w_full().gap(8.0).center_y().child(field).child(
                    Button::new("Search")
                        .variant(Variant::Accent)
                        .disabled(applying)
                        .on_press(move |s: &mut App, _| s.search_match_candidates(id))
                        .build(),
                ),
            )
            .children(
                chosen(&s.collection.rules_for(files))
                    .map(|chosen| text(chosen).font(ty::CAPTION).color(th.muted)),
            )
            .child(results),
    }
    .child(footer);
    Some(
        el().key("match-layer")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center()
            .fill(Color::BLACK.alpha(0.55))
            .transition(Transition::opacity())
            .child(panel),
    )
}

/// The seasons of a chosen show: pressing one puts the files in it.
fn season_step(id: u64, show: &Match, seasons: &Load<Box<Meta>>, files: usize) -> El {
    let th = t();
    let back = Button::new("Back")
        .with_icon(&icons::ARROW_LEFT)
        .variant(Variant::Ghost)
        .size(Size::Small)
        .key("match-back")
        .on_press(move |s: &mut App, _| {
            if let Some(search) = s.match_search_mut(id) {
                search.seasons = None;
            }
        })
        .build();
    let choices = match seasons {
        Load::Loading => busy("Looking up its seasons…"),
        Load::Failed(err) => error_text(format!("Couldn't look up its seasons: {err}")),
        Load::Ready(meta) if meta.seasons().is_empty() => muted("It has no seasons listed."),
        Load::Ready(meta) => row()
            .key("match-seasons")
            .w_full()
            .gap(8.0)
            .flex_wrap()
            .children(meta.seasons().into_iter().map(|n| {
                let show = show.clone();
                pill(format!("to-season-{n}"), &season_name(Some(n)), false)
                    .role("button")
                    .on_press(move |s: &mut App| {
                        s.apply_local_match(id, MatchChoice::Title(show.clone(), Some(n)))
                    })
            })),
    };
    let which = format!(
        "Which season {} in?",
        match files {
            1 => "is this file".to_string(),
            n => format!("are these {n} files"),
        }
    );
    col()
        .key("match-season")
        .w_full()
        .gap(12.0)
        .child(
            row().gap(8.0).center_y().child(back).child(
                text(show.name.clone())
                    .font(ty::LABEL)
                    .color(th.text)
                    .truncate()
                    .shrink(),
            ),
        )
        .child(text(which).font(ty::SMALL).color(th.muted))
        .child(choices)
}

/// A rounded choice among a few, as the seasons over the episodes are.
fn pill(key: String, label: &str, selected: bool) -> El {
    let th = t();
    let (fill, ink) = if selected {
        (th.text, th.bg)
    } else {
        (th.raised2, th.text)
    };
    row()
        .key(key)
        .h(30.0)
        .max_w(260.0)
        .px(12.0)
        .center()
        .radius(15.0)
        .fill(fill)
        .hover(if selected {
            Color::TRANSPARENT
        } else {
            th.hover
        })
        .cursor(Cursor::Pointer)
        .label(label.to_string())
        .focusable(true)
        .child(
            text(label.to_string())
                .font(ty::SMALL_STRONG)
                .color(ink)
                .truncate(),
        )
}

/// One candidate: pressing it matches the files with it.
fn candidate_row(s: &App, id: u64, suggestion: &MatchSuggestion, scale: f32) -> El {
    let th = t();
    let found = &suggestion.matched;
    let (w, h) = (40.0, 60.0);
    let mut poster = el()
        .w(w)
        .h(h)
        .radius(6.0)
        .clip_rounded(6.0)
        .fill(th.raised2);
    if let Some(url) = &found.poster {
        let art = s.images.get(url, px([w, h], scale));
        if !art.failed {
            poster = poster.child(
                el().w_full()
                    .h_full()
                    .pixels_fit(&art.pixels, SurfaceFit::Fill),
            );
        }
    }
    let (kind, tone) = match found.kind.as_str() {
        "series" => ("Series", Tone::Info),
        _ => ("Movie", Tone::Neutral),
    };
    let facts = dotted([found.year.clone(), suggestion.reason.clone()]);
    let choice = MatchChoice::Title(found.clone(), None);
    let seasons = (found.kind == "series").then(|| {
        let show = found.clone();
        Button::new("Season…")
            .variant(Variant::Ghost)
            .size(Size::Small)
            .key("season")
            .help("Choose the season the files go in")
            .on_press(move |s: &mut App, _| s.ask_for_season(id, show.clone()))
            .build()
    });
    row()
        .key(format!("match-{}", found.id))
        .w_full()
        .h(ROW_H - 4.0)
        .px(8.0)
        .gap(12.0)
        .center_y()
        .radius(10.0)
        .hover(th.hover)
        .cursor(Cursor::Pointer)
        .role("button")
        .label(dotted([Some(found.name.clone()), found.year.clone()]))
        .focusable(true)
        .on_press(move |s: &mut App| s.apply_local_match(id, choice.clone()))
        .child(poster)
        .child(
            col()
                .gap(3.0)
                .grow(1.0)
                .shrink()
                .child(
                    text(found.name.clone())
                        .font(ty::LABEL)
                        .color(th.text)
                        .truncate(),
                )
                .child(text(facts).font(ty::CAPTION).color(th.muted).truncate()),
        )
        .children(seasons)
        .child(tag(kind, tone))
}
