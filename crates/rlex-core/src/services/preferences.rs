use crate::addons::Addon;
use crate::sharing::Computer;
use crate::store::{Settings, Store};
use anyhow::anyhow;
use std::path::PathBuf;

const SETTINGS_FILE: &str = "settings.json";

pub struct PreferencesService {
    store: Store,
    settings: Settings,
}

impl PreferencesService {
    pub fn load(store: &Store) -> Self {
        Self {
            settings: store.load(SETTINGS_FILE),
            store: store.clone(),
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    fn update(&mut self, change: impl FnOnce(&mut Settings)) -> anyhow::Result<()> {
        let mut next = self.settings.clone();
        change(&mut next);
        self.store
            .save(SETTINGS_FILE, &next)
            .map_err(|err| anyhow!("Couldn't save settings: {err:#}"))?;
        self.settings = next;
        Ok(())
    }

    pub fn set_cache(&mut self, enabled: bool, limit: Option<u64>) -> anyhow::Result<()> {
        self.update(|s| {
            s.stream_cache = enabled;
            s.cache_gb = limit;
        })
    }

    pub fn set_quick_play(&mut self, movies: bool, shows: bool) -> anyhow::Result<()> {
        self.update(|s| {
            s.quick_play_movies = movies;
            s.quick_play_shows = shows;
        })
    }

    pub(super) fn set_omdb_key(&mut self, key: Option<String>) -> anyhow::Result<()> {
        self.update(|s| s.omdb_api_key = key)
    }

    /// Adds a folder; `false` when it was already there.
    pub fn add_folder(&mut self, folder: PathBuf) -> anyhow::Result<bool> {
        if self.settings.library_folders.contains(&folder) {
            return Ok(false);
        }
        self.update(|s| s.library_folders.push(folder))?;
        Ok(true)
    }

    pub fn remove_folder(&mut self, folder: &PathBuf) -> anyhow::Result<()> {
        self.update(|s| s.library_folders.retain(|f| f != folder))
    }

    /// Connected again after a removal there, a computer gets a new token: the
    /// old entry goes.
    pub fn add_computer(&mut self, computer: Computer) -> anyhow::Result<()> {
        self.update(|s| {
            s.computers
                .retain(|c| c.addresses.first() != computer.addresses.first());
            s.computers.push(computer);
        })
    }

    pub fn remove_computer(&mut self, token: &str) -> anyhow::Result<()> {
        self.update(|s| s.computers.retain(|c| c.token != token))
    }

    pub fn sources(&self) -> &[Addon] {
        &self.settings.addons
    }

    pub fn add_addon(&mut self, addon: Addon) -> anyhow::Result<()> {
        self.update(|s| s.addons.push(addon))
    }

    pub fn remove_addon(&mut self, base_url: &str) -> anyhow::Result<()> {
        self.update(|s| s.addons.retain(|a| a.base_url != base_url))
    }

    /// Whether the user saved a key of their own.
    pub fn has_own_omdb_key(&self) -> bool {
        self.own_omdb_key().is_some()
    }

    pub(super) fn own_omdb_key(&self) -> Option<String> {
        self.settings
            .omdb_api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(str::to_string)
    }

    /// The user's key, else the one built in.
    pub(super) fn omdb_key(&self) -> Option<String> {
        self.own_omdb_key()
            .or_else(|| crate::ratings::built_in_key().map(str::to_string))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_write_does_not_publish_changes() {
        let dir = Store::temporary();
        let mut prefs = PreferencesService::load(&dir);
        std::fs::create_dir(dir.root().join(SETTINGS_FILE)).unwrap();
        assert!(prefs.set_cache(true, Some(5)).is_err());
        assert!(!prefs.settings().stream_cache);
        assert_eq!(prefs.settings().cache_gb, None);
    }

    #[test]
    fn preview_neither_overwrites_nor_moves_a_broken_file() {
        let store = Store::temporary();
        let path = store.root().join(SETTINGS_FILE);
        std::fs::write(&path, b"{").unwrap();
        let mut preview = PreferencesService::load(&store.clone().read_only());
        preview.set_quick_play(true, true).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{");
        let mut live = PreferencesService::load(&store);
        assert!(!path.exists());
        live.set_quick_play(true, false).unwrap();
        assert!(PreferencesService::load(&store).settings.quick_play_movies);
    }
}
