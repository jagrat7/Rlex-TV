//! The Playback tab: what Play prefers, what a poster does, and where missing subtitles come
//! from.

use rune::{El, col, row, text};
use rune_kit::{Select, SelectOption};

use super::{KeyField, link, switch};
use crate::app::theme::{t, ty};
use crate::app::widgets::{Button, Variant, muted, ruled, section, setting_row};
use crate::app::{App, icons};
use rlex_core::playback::{MinResolution, PictureQuality};
use rlex_core::services::{PreferencesService, SubtitleKey};
use rlex_core::tracks::language_choices;

pub(super) fn settings(s: &App, layer: &mut Vec<El>) -> El {
    col()
        .w_full()
        .gap(36.0)
        .child(preferred(s, layer))
        .child(quick_play(s))
        .child(subtitles(s))
}

fn preferred(s: &App, layer: &mut Vec<El>) -> El {
    let saved = s.prefs.settings();
    let languages: Vec<_> = std::iter::once((None, "Default"))
        .chain(
            language_choices()
                .into_iter()
                .map(|(code, name)| (Some(code), name)),
        )
        .collect();
    let language = languages
        .iter()
        .map(|(code, _)| *code)
        .find(|code| *code == saved.default_language.as_deref())
        .flatten();
    ruled([
        choice_row(
            s,
            layer,
            "Minimum resolution",
            MinResolution::ALL.map(|r| (r, r.label())).to_vec(),
            saved.min_resolution,
            PreferencesService::set_min_resolution,
        ),
        choice_row(
            s,
            layer,
            "Picture quality",
            PictureQuality::ALL.map(|q| (q, q.label())).to_vec(),
            saved.picture_quality,
            PreferencesService::set_picture_quality,
        ),
        choice_row(
            s,
            layer,
            "Default language",
            languages,
            language,
            PreferencesService::set_default_language,
        ),
    ])
}

/// A setting that's one of `choices`. Its control is `{title}-trigger`, and each choice in the
/// open list is `{title}-option-{name}`.
fn choice_row<T: Copy + PartialEq + 'static>(
    s: &App,
    layer: &mut Vec<El>,
    title: &'static str,
    choices: Vec<(T, &'static str)>,
    chosen: T,
    set: fn(&mut PreferencesService, T) -> anyhow::Result<()>,
) -> El {
    let th = t();
    let current = choices
        .iter()
        .find(|(value, _)| *value == chosen)
        .map(|(_, name)| *name);
    let control = Select::options(
        title,
        choices
            .iter()
            .map(|(_, name)| SelectOption::new(*name, *name)),
    )
    .label(title)
    .current(current)
    .surface_fill(th.raised2)
    .max_height(320.0)
    .open(s.settings.choosing == Some(title))
    .on_toggle_tx(move |s: &mut App, tx| {
        s.settings.choosing = Some(title);
        tx.scroll_center_in_instant(
            format!("{title}-content"),
            format!("{title}-option-{}", current.unwrap_or_default()),
        );
    })
    .on_close(|s: &mut App| s.settings.close_list())
    .on_choose(move |s: &mut App, name, _| {
        s.settings.close_list();
        let Some((value, _)) = choices.iter().find(|(_, n)| *n == name) else {
            return;
        };
        if let Err(err) = set(&mut s.prefs, *value) {
            s.toast_error(format!("{err:#}"));
        }
    })
    .build(&th.kit, layer);
    setting_row(title, None, control)
}

fn quick_play(s: &App) -> El {
    section(
        "Quick Play",
        col()
            .w_full()
            .gap(14.0)
            .child(muted(
                "Start playback by selecting a poster. Explicit Play buttons are always available.",
            ))
            .child(ruled([
                quick_play_row(
                    "Movies",
                    "Click a movie poster to start playing immediately.",
                    s.prefs.settings().quick_play_movies,
                    |prefs, on| prefs.set_quick_play(on, prefs.settings().quick_play_shows),
                ),
                quick_play_row(
                    "TV shows",
                    "Click a TV show poster to jump straight into the next episode.",
                    s.prefs.settings().quick_play_shows,
                    |prefs, on| prefs.set_quick_play(prefs.settings().quick_play_movies, on),
                ),
            ])),
    )
}

fn quick_play_row(
    title: &str,
    about: &str,
    on: bool,
    set: impl Fn(&mut PreferencesService, bool) -> anyhow::Result<()> + 'static,
) -> El {
    let control = switch(title, on, move |s| {
        if let Err(err) = set(&mut s.prefs, !on) {
            s.toast_error(format!("{err:#}"));
        }
    });
    setting_row(title, Some(muted(about.to_string())), control)
}

fn subtitles(s: &App) -> El {
    let on = !s.prefs.settings().no_online_subtitles;
    let control = switch("Find subtitles online", on, move |s| {
        if let Err(err) = s.prefs.set_online_subtitles(!on) {
            s.toast_error(format!("{err:#}"));
        }
    });
    let form = &s.settings;
    section(
        "Subtitles",
        col()
            .w_full()
            .gap(14.0)
            .child(muted(
                "For a video without subtitles in your language. Press C while it plays to choose others.",
            ))
            .child(ruled([
                setting_row(
                    "Find subtitles online",
                    Some(muted(
                        "Asks Stremio's free OpenSubtitles addon, and your sources that have subtitles, by the title's IMDb number.",
                    )),
                    control,
                ),
                key_row(
                    s,
                    "SubDL",
                    "https://subdl.com/panel/api",
                    &form.subdl_key,
                    |s| &mut s.settings.subdl_key,
                    SubtitleKey::SubDl,
                ),
                key_row(
                    s,
                    "OpenSubtitles",
                    "https://www.opensubtitles.com/consumers",
                    &form.opensubtitles_key,
                    |s| &mut s.settings.opensubtitles_key,
                    SubtitleKey::OpenSubtitles,
                ),
            ])),
    )
}

/// One more place to look, with a key of the user's own.
fn key_row(
    s: &App,
    name: &'static str,
    url: &'static str,
    field: &KeyField,
    at: fn(&mut App) -> &mut KeyField,
    service: SubtitleKey,
) -> El {
    let label = match service {
        SubtitleKey::SubDl => "SubDL API key",
        SubtitleKey::OpenSubtitles => "OpenSubtitles API key",
    };
    let save = move |s: &mut App| {
        let key = at(s).edit.text.clone();
        match s.prefs.set_subtitle_key(service, &key) {
            Ok(()) if key.trim().is_empty() => s.toast_success(format!("Removed the {name} key")),
            Ok(()) => s.toast_success(format!("Saved the {name} key")),
            Err(err) => s.toast_error(format!("{err:#}")),
        }
    };
    let saved = s.prefs.subtitle_key(service).is_some();
    col()
        .key(name)
        .w_full()
        .gap(10.0)
        .px(16.0)
        .py(14.0)
        .child(
            col()
                .gap(2.0)
                .child(text(name).font(ty::LABEL).color(t().text))
                .child(
                    row()
                        .flex_wrap()
                        .gap(6.0)
                        .center_y()
                        .child(muted("Optional. Finds more, with a free key from"))
                        .child(link(url)),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(field.input(label, at, |_| {}, save))
                .child(
                    Button::new("Save")
                        .with_icon(&icons::CHECK)
                        .on_press(move |s: &mut App, _| save(s))
                        .build(),
                )
                .children(saved.then(|| {
                    Button::new("Remove")
                        .with_icon(&icons::TRASH)
                        .variant(Variant::Ghost)
                        .on_press(move |s: &mut App, _| {
                            at(s).edit.clear();
                            save(s);
                        })
                        .build()
                })),
        )
}
