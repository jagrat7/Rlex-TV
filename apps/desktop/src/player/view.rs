//! The player's visual layer: video, controls, seek bar and track menu.

use rune::{
    Color, Cursor, Cx, El, Icon, Phase, PointerButton, Transition, Tx, col, el, icon, row, spacer,
    text,
};

use crate::app::App;
use crate::app::format::fmt_clock;
use crate::app::icons;
use crate::app::theme::{space, t, ty};
use crate::app::widgets::{Button, Size, Variant, cover, spinner};
use rlex_player::picture::picture;
use rlex_player::{Status, TrackKind};

use super::subtitles::Online;
use super::{Choice, Cmd, LARGE_ICON_INSET, Quality, SKIP_SECS, Screen};

pub fn view(p: &Screen, full: bool, cx: &mut Cx<App>) -> El {
    let root = el().key("player").w_full().h_full();
    let scale = cx.env().scale;
    let player = p.player.clone();
    let mut root = root
        .cursor(if p.controls {
            Cursor::Default
        } else {
            Cursor::Hidden
        })
        .on_layout_tx(move |_: &mut App, [_, _, w, h], tx| {
            player
                .pictures()
                .resize([w, h].map(|v| (v * scale).round() as u32));
            tx.live_only();
        })
        .on_pointer_move_local(|s: &mut App, _, tx| s.play_cmd(Cmd::Moved, tx))
        .child(
            picture(cover().key("video"), p.player.pictures())
                .pointer_buttons([PointerButton::Primary, PointerButton::Back])
                .on_press(|s: &mut App, tx: &mut Tx| {
                    let back = tx.button() == PointerButton::Back;
                    s.play_cmd(if back { Cmd::Close } else { Cmd::Toggle }, tx);
                })
                .on_double_press(|s: &mut App, tx: &mut Tx| s.play_cmd(Cmd::FullScreen, tx)),
        );
    if p.show_loading {
        root = root.child(
            cover()
                .key("loading")
                .center()
                .label("Loading")
                .child(spinner(48.0, Color::WHITE)),
        );
    }
    if p.controls {
        root = root.child(top(p)).child(bottom(p, full));
    }
    if p.controls && p.menu {
        root = root.child(menu(p));
    }
    root
}

fn video_pill(quality: &Quality) -> El {
    row()
        .key("video-info")
        .h(20.0)
        .px(7.0)
        .center()
        .radius(5.0)
        .fill(Color::WHITE.alpha(0.14))
        .help(quality.details.clone())
        .child(
            text(&quality.label)
                .font(ty::TINY)
                .color(Color::WHITE.alpha(0.78)),
        )
}

fn strip(key: &'static str, angle: f32) -> El {
    col()
        .key(key)
        .px(space::PAGE)
        .linear_gradient(
            angle,
            [
                (0.0, Color::BLACK.alpha(0.8)),
                (1.0, Color::BLACK.alpha(0.0)),
            ],
        )
        .transition(Transition::opacity())
}

fn top(p: &Screen) -> El {
    let mut titles = col().child(
        text(p.item.name.clone())
            .font(ty::HEADING)
            .color(Color::WHITE),
    );
    if let Some(episode) = &p.item.episode_label {
        titles = titles.child(
            text(episode.clone())
                .font(ty::SMALL)
                .color(Color::WHITE.alpha(0.75)),
        );
    }
    strip("player-top", std::f32::consts::PI)
        .pin(Some(0.0), Some(0.0), Some(0.0), None)
        .pt(20.0)
        .pb(48.0)
        .child(
            row()
                .ml(-LARGE_ICON_INSET)
                .gap(8.0)
                .center_y()
                .child(control(&icons::ARROW_LEFT, "Back (Esc)", Cmd::Close))
                .child(titles.shrink())
                .children(p.cache_pin.as_ref().map(|(_, pinned)| {
                    Button::<App>::new(if *pinned {
                        "Unpin stream"
                    } else {
                        "Pin stream"
                    })
                    .size(Size::Small)
                    .ink(Color::WHITE)
                    .on_press(|s, tx| s.play_cmd(Cmd::Pin, tx))
                    .build()
                    .focusable(false)
                })),
        )
}

fn bottom(p: &Screen, full: bool) -> El {
    let st = &p.status;
    let (glyph, label) = if st.paused {
        (&icons::PLAY, "Play (Space)")
    } else {
        (&icons::PAUSE, "Pause (Space)")
    };
    let (speaker, mute) = if st.muted || st.volume == 0.0 {
        (&icons::VOLUME_OFF, "Unmute (M)")
    } else {
        (&icons::VOLUME, "Mute (M)")
    };
    let level = if st.muted {
        0.0
    } else {
        st.volume as f32 / 100.0
    };
    let mut buttons = row()
        .mx(-LARGE_ICON_INSET)
        .gap(4.0)
        .center_y()
        .child(control(glyph, label, Cmd::Toggle))
        .child(control(
            &icons::BACK_10,
            "Back 10 seconds (←)",
            Cmd::Skip(-SKIP_SECS),
        ))
        .child(control(
            &icons::FORWARD_10,
            "Forward 10 seconds (→)",
            Cmd::Skip(SKIP_SECS),
        ))
        .child(control(speaker, mute, Cmd::Mute))
        .child(
            slider("volume", "Volume", level, |drag| match drag {
                SliderDrag::Over(at) | SliderDrag::Dropped(at) | SliderDrag::Cancelled(at) => {
                    Cmd::Volume(f64::from(at) * 100.0)
                }
            })
            .w(96.0),
        )
        .child(spacer());
    if let Some(quality) = &p.quality {
        buttons = buttons.child(video_pill(quality));
    }
    if p.has_choices() {
        buttons = buttons.child(control(
            &icons::CAPTIONS,
            "Audio and subtitles (C)",
            Cmd::Menu,
        ));
    }
    let (glyph, label) = if full {
        (&icons::SHRINK, "Leave full screen (F)")
    } else {
        (&icons::EXPAND, "Full screen (F)")
    };
    strip("player-bottom", 0.0)
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .pt(48.0)
        .pb(16.0)
        .gap(8.0)
        .child(seek_bar(p))
        .child(buttons.child(control(glyph, label, Cmd::FullScreen)))
}

fn seek_bar(p: &Screen) -> El {
    let clock = |seconds: f64| {
        text(fmt_clock(seconds))
            .font(ty::SMALL_STRONG)
            .color(Color::WHITE)
    };
    let Status {
        position, duration, ..
    } = p.status;
    let bar = row().w_full().gap(14.0).center_y();
    if duration <= 0.0 {
        return bar.child(clock(position));
    }
    let at = p.seek_fraction();
    bar.child(clock(f64::from(at) * duration))
        .child(
            slider("seek", "Seek", at, |drag| match drag {
                SliderDrag::Over(at) => Cmd::DragSeek(Some(at)),
                SliderDrag::Dropped(at) => Cmd::SeekTo(at),
                SliderDrag::Cancelled(_) => Cmd::DragSeek(None),
            })
            .grow(1.0),
        )
        .child(clock(duration))
}

enum SliderDrag {
    Over(f32),
    Dropped(f32),
    Cancelled(f32),
}

fn slider(
    key: &'static str,
    label: &'static str,
    value: f32,
    to: impl Fn(SliderDrag) -> Cmd + 'static,
) -> El {
    let value = value.clamp(0.0, 1.0);
    let line = |fill: Color| el().h(4.0).radius(2.0).fill(fill);
    el().key(key)
        .h(20.0)
        .cursor(Cursor::Pointer)
        .role("slider")
        .label(label)
        .on_drag(move |s: &mut App, drag, tx| {
            let at = (drag.x / drag.w.max(1.0)).clamp(0.0, 1.0);
            let drag = match drag.phase {
                _ if drag.cancelled() => SliderDrag::Cancelled(at),
                Phase::Up => SliderDrag::Dropped(at),
                _ => SliderDrag::Over(at),
            };
            s.play_cmd(to(drag), tx);
        })
        .child(line(Color::WHITE.alpha(0.3)).pin(Some(0.0), Some(8.0), Some(0.0), None))
        .child(
            el().h_full()
                .w_frac(value)
                .child(line(t().accent).pin(Some(0.0), Some(8.0), Some(0.0), None))
                .child(
                    el().key("knob")
                        .size(14.0, 14.0)
                        .radius(7.0)
                        .fill(Color::WHITE)
                        .pin(None, Some(3.0), Some(-7.0), None),
                ),
        )
}

/// Rune presses the focused control on Space, which has to stay play and
/// pause, so none of these takes focus.
fn control(glyph: &'static Icon, help: &str, cmd: Cmd) -> El {
    Button::<App>::icon(glyph, help)
        .variant(Variant::Ghost)
        .size(Size::Large)
        .round()
        .ink(Color::WHITE)
        .on_press(move |s, tx| s.play_cmd(cmd, tx))
        .build()
        .focusable(false)
}

fn menu(p: &Screen) -> El {
    const MAX_H: f32 = 360.0;
    const PADDING: f32 = 14.0;
    const HEADING_H: f32 = 30.0;
    let highlighted = p.highlighted();
    let choices = p.choices();
    let list = |title: &'static str, w: f32, rows: Vec<El>| {
        col()
            .key(title)
            .w(w)
            .min_h(0.0)
            .max_h(MAX_H - 2.0 * PADDING)
            .gap(8.0)
            .child(text(title).font(ty::SUBHEAD).color(t().text).px(10.0))
            .child(rune_kit::popover::fit_scroll(
                col().w_full().gap(2.0).children(rows),
            ))
    };
    let row_of = |choice: Choice| {
        let (selected, fetching) = match choice {
            Choice::Track(kind, id) => {
                let mut of_kind = p.status.tracks.iter().filter(|t| t.kind == kind);
                (of_kind.find(|t| t.selected).map(|t| t.id) == id, false)
            }
            Choice::Offer(at) => {
                let fetching = p.subtitles.as_ref().and_then(|finder| finder.fetching);
                (false, fetching == Some(at))
            }
        };
        let mark = if fetching {
            spinner(16.0, t().text)
        } else {
            icon(&icons::CHECK, 16.0).color(if selected {
                t().accent_hover
            } else {
                Color::TRANSPARENT
            })
        };
        choice_row(
            p.choice_name(choice),
            selected,
            highlighted == Some(choice),
            mark,
            choice,
        )
    };
    let tracks = |wanted: TrackKind| {
        let of_kind = choices
            .iter()
            .filter(move |c| matches!(c, Choice::Track(kind, _) if *kind == wanted));
        of_kind.copied().map(row_of).collect::<Vec<_>>()
    };
    let mut panel = row()
        .key("tracks")
        .pin(None, None, Some(space::PAGE), Some(112.0))
        .max_h(MAX_H)
        .padding(PADDING)
        .gap(PADDING)
        .items_start()
        .radius(12.0)
        .fill(t().raised)
        .role("menu")
        .label("Audio and subtitles")
        .transition(Transition::opacity());
    let audio = tracks(TrackKind::Audio);
    if !audio.is_empty() {
        panel = panel.child(list("Audio", 220.0, audio));
    }
    let mut subtitles = tracks(TrackKind::Sub);
    let mut w = 220.0;
    if let Some(finder) = &p.subtitles {
        let group = |title: &'static str| {
            row()
                .key(title)
                .h(HEADING_H)
                .px(10.0)
                .center_y()
                .child(text(title).font(ty::TINY).color(t().muted))
        };
        let packed: Vec<_> = finder.listed(true).map(Choice::Offer).map(row_of).collect();
        let online: Vec<_> = finder
            .listed(false)
            .map(Choice::Offer)
            .map(row_of)
            .collect();
        // Room for the names of releases.
        if !packed.is_empty() || !online.is_empty() {
            w = 360.0;
        }
        if !packed.is_empty() {
            subtitles.push(group("With this video"));
            subtitles.extend(packed);
        }
        let note = match finder.online {
            Online::Unasked | Online::Looking => Some("Looking for more…"),
            Online::Failed => Some("Nobody answered. Open this menu again to retry."),
            Online::Found if online.is_empty() => Some("No others found."),
            Online::Found | Online::Unavailable => None,
        };
        if finder.online != Online::Unavailable || !online.is_empty() {
            subtitles.push(group("Online"));
            subtitles.extend(online);
        }
        if let Some(note) = note {
            let note = text(note).font(ty::SMALL).color(t().muted).wrap();
            subtitles.push(
                row()
                    .key("online-note")
                    .w_full()
                    .px(10.0)
                    .py(6.0)
                    .child(note),
            );
        }
    }
    if !subtitles.is_empty() {
        panel = panel.child(list("Subtitles", w, subtitles));
    }
    // The keyboard stays with the window, so there's no focus to announce.
    if let Some(choice) = highlighted {
        panel = panel.child(
            el().key("highlighted")
                .absolute(0.0, 0.0)
                .role("status")
                .live_region(rune::LiveRegion::Polite)
                .label(p.choice_name(choice)),
        );
    }
    panel
}

fn choice_row(name: String, selected: bool, highlighted: bool, mark: El, choice: Choice) -> El {
    let th = t();
    row()
        .key(choice.key())
        .w_full()
        .h(34.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(if highlighted {
            th.raised2
        } else {
            Color::TRANSPARENT
        })
        .hover(th.hover)
        .cursor(Cursor::Pointer)
        .role("menuitemradio")
        .label(name.clone())
        .checked(selected)
        .on_press(move |s: &mut App, tx: &mut Tx| s.play_cmd(Cmd::Select(choice), tx))
        .child(mark)
        .child(
            text(name.clone())
                .font(ty::SMALL)
                .color(if selected { th.text } else { th.muted })
                .truncate()
                .help_when_truncated(name),
        )
}
