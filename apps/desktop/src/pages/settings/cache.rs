//! Stream cache preferences and the per-file pin list.
use std::sync::Arc;
use std::time::Duration;

use rune::{El, TextEdit, Tx, col, row, text};
use rune_kit::TextInput;

use crate::app::theme::{t, ty};
use crate::app::widgets::{Button, Size, Variant, muted, section};
use crate::app::{App, Page};
use rlex_core::torrent::cache::{Cache, GB, Item};

pub struct Form {
    pub store: Arc<Cache>,
    size: TextEdit,
    items: Vec<Item>,
    pending: bool,
    next: f64,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            store: Cache::new(rlex_core::store::data_dir().join("stream-cache"), 10 * GB),
            size: TextEdit::new("10"),
            items: vec![],
            pending: false,
            next: 0.0,
        }
    }
}

impl App {
    pub(crate) fn start_cache(&mut self) {
        let size = self
            .core
            .settings
            .cache_gb
            .filter(|n| (1..=u64::MAX / GB).contains(n))
            .unwrap_or(10);
        self.settings.cache.size = TextEdit::new(&size.to_string());
        self.settings.cache.store.set_limit(size * GB);
        if self.core.settings.stream_cache {
            self.refresh_cache(None);
        }
    }

    pub(crate) fn poll_cache(&mut self, clock: f64, tx: &mut Tx) {
        if self.nav.page != Page::Settings
            || !self.core.settings.stream_cache
            || rune::is_headless()
        {
            self.settings.cache.next = 0.;
            return;
        }
        // One refresh on entry. Keep watching only while playback is winding down.
        if self.settings.cache.next > 0. && !self.settings.cache.items.iter().any(|i| i.active) {
            return;
        }
        if clock >= self.settings.cache.next && !self.settings.cache.pending {
            self.settings.cache.next = clock + 3.;
            self.refresh_cache(None);
        }
        tx.wake_after(Duration::from_secs(3));
    }

    pub(crate) fn refresh_cache(&mut self, pin: Option<(String, bool)>) {
        let cache = self.settings.cache.store.clone();
        self.settings.cache.pending = true;
        let work = async move {
            tokio::task::spawn_blocking(move || {
                if let Some((key, pinned)) = pin {
                    cache.pin(&key, pinned)?;
                }
                cache.trim()
            })
            .await?
        };
        self.bg.run(work, |s, result, _| {
            s.settings.cache.pending = false;
            match result {
                Ok(items) => {
                    if let Some((key, pinned)) =
                        s.player.as_mut().and_then(|p| p.cache_pin.as_mut())
                        && let Some(item) = items.iter().find(|i| i.key == *key)
                    {
                        *pinned = item.pinned;
                        s.sync_player();
                    }
                    s.settings.cache.items = items;
                }
                Err(err) => s.toast_error(format!("Couldn't update stream cache: {err:#}")),
            }
        });
    }

    fn save_cache(&mut self, enabled: bool) {
        let old = self.core.settings.clone();
        if enabled {
            let Ok(gb) = self.settings.cache.size.text.trim().parse::<u64>() else {
                return self.toast_error("Enter a whole number of GB.");
            };
            if gb == 0 || gb.checked_mul(GB).is_none() {
                return self.toast_error("Enter a valid capacity of at least 1 GB.");
            }
            self.core.settings.cache_gb = Some(gb);
        }
        self.core.settings.stream_cache = enabled;
        if let Err(err) = self.core.save_settings() {
            self.core.settings = old;
            return self.toast_error(format!("{err:#}"));
        }
        self.start_cache();
    }
}

pub fn settings(s: &App) -> El {
    let form = &s.settings.cache;
    let enabled = s.core.settings.stream_cache;
    let controls = row()
        .center_y()
        .gap(8.)
        .child(
            Button::new(if enabled {
                "Disable cache"
            } else {
                "Enable cache"
            })
            .variant(if enabled {
                Variant::Ghost
            } else {
                Variant::Accent
            })
            .on_press(move |s: &mut App, _| s.save_cache(!enabled))
            .build(),
        )
        .child(
            TextInput::new(&form.size)
                .label("Cache size in GB")
                .width(Some(90.))
                .height(34.)
                .on_edit(|s: &mut App| &mut s.settings.cache.size)
                .on_submit(|s: &mut App, _| s.save_cache(true))
                .build(&t().kit),
        )
        .child(muted("GB"))
        .children(enabled.then(|| {
            Button::new("Apply size")
                .on_press(|s: &mut App, _| s.save_cache(true))
                .build()
        }));
    let mut panel = col().w_full().gap(12.)
        .child(muted("Reuse built-in torrent streams across restarts. Oldest pieces go first. Active streams can exceed the limit until playback stops."))
        .child(controls);
    if enabled {
        let rolling: u64 = form
            .items
            .iter()
            .filter(|i| !i.pinned)
            .map(|i| i.bytes)
            .sum();
        let pinned: u64 = form
            .items
            .iter()
            .filter(|i| i.pinned)
            .map(|i| i.bytes)
            .sum();
        panel = panel
            .child(muted(format!(
                "{} of {} GB used  ·  {} pinned outside the limit",
                size(rolling),
                s.core.settings.cache_gb.unwrap_or(10),
                size(pinned)
            )))
            .child(muted(
                "Pin to keep the pieces already streamed. Unpin to allow eviction.",
            ))
            .children(form.items.iter().map(|item| {
                let key = item.key.clone();
                let pinned = item.pinned;
                row()
                    .key(key.clone())
                    .center_y()
                    .gap(12.)
                    .w_full()
                    .child(
                        text(item.name.clone())
                            .font(ty::SMALL)
                            .color(t().text)
                            .truncate_middle()
                            .grow(1.)
                            .shrink(),
                    )
                    .child(muted(size(item.bytes)))
                    .children(item.active.then(|| muted("Playing")))
                    .child(
                        Button::new(if pinned { "Unpin" } else { "Pin" })
                            .size(Size::Small)
                            .on_press(move |s: &mut App, _| {
                                s.refresh_cache(Some((key.clone(), !pinned)))
                            })
                            .build(),
                    )
            }));
    } else {
        panel = panel.child(muted(
            "Off. Existing cached data and pins are kept. New torrent streams go to Downloads.",
        ));
    }
    section("Stream cache", panel)
}

fn size(bytes: u64) -> String {
    if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else {
        crate::app::format::fmt_bytes(bytes)
    }
}
