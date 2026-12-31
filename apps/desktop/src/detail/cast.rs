//! The cast in a title's details: a strip of portraits with who plays whom.
//! Pressing someone searches for what else they're in.

use rune::{El, Tx};

use crate::app::detail::Detail;
use crate::app::home::shelf;
use crate::app::poster::{Card, POSTER_H, skeleton_strip};
use crate::app::strip::strip;
use crate::app::{Action, App, Load, icons};
use rlex_core::addons::Meta;
use rlex_core::cast::{self, Person};
use rlex_core::ratings::is_imdb_id;

impl App {
    pub fn load_cast(&mut self, id: u64, meta: &Meta) {
        if !is_imdb_id(&meta.id) {
            return;
        }
        let Some(d) = self.detail_mut(id) else { return };
        d.cast = Some(Load::Loading);
        let work = cast::fetch(meta.kind == "series", meta.id.clone(), meta.cast.clone());
        self.bg.run(work, move |s, people, _| {
            if let Err(err) = &people {
                log::warn!("cast: {err:#}");
            }
            if let Some(d) = s.detail_mut(id) {
                d.cast = Some(Load::from_result(people));
            }
        });
    }

    /// Searches for someone, with the details set aside to come back to.
    pub fn search_person(&mut self, name: &str, tx: &mut Tx) {
        let details = std::mem::take(&mut self.nav.details);
        let page = self.nav.page;
        self.search.edit.replace_text(name);
        self.search_changed(tx);
        self.nav.parked = details;
        self.nav.parked_page = page;
    }
}

/// The strip, or `None` when no portrait was found: names alone read better
/// as a line of text ([`names`]).
pub fn section(s: &App, d: &Detail, scale: f32) -> Option<El> {
    let body = match d.cast.as_ref()? {
        Load::Loading => skeleton_strip(),
        Load::Ready(people) if has_portraits(people) => {
            strip(s, &format!("cast-{}", d.id), people.len(), POSTER_H, |i| {
                card(s, &people[i], scale)
            })
            // One Tab stop, so the cast never stands between the episodes
            // and what's below; arrows move along it.
            .focus_group()
            .role("grid")
            .label("Cast")
        }
        _ => return None,
    };
    Some(shelf("Cast", body))
}

fn card(s: &App, person: &Person, scale: f32) -> El {
    let label = match &person.role {
        Some(role) => format!("{}, {role}", person.name),
        None => person.name.clone(),
    };
    Card::new(person.name.clone(), person.name.clone())
        .subtitle(person.role.clone())
        .poster(person.portrait.as_deref())
        .glyph(&icons::USER)
        .on_open(Action::SearchPerson(person.name.clone()))
        .build(s, scale)
        .label(label)
}

/// Who to name in the About section, when there's no strip.
pub fn names(d: &Detail, meta: &Meta) -> Vec<String> {
    match &d.cast {
        Some(Load::Loading) => Vec::new(),
        Some(Load::Ready(people)) if has_portraits(people) => Vec::new(),
        Some(Load::Ready(people)) if !people.is_empty() => people
            .iter()
            .map(|p| match &p.role {
                Some(role) => format!("{} ({role})", p.name),
                None => p.name.clone(),
            })
            .collect(),
        _ => meta.cast.clone(),
    }
}

fn has_portraits(people: &[Person]) -> bool {
    people.iter().any(|p| p.portrait.is_some())
}
