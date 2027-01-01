use crate::addons::Addon;
use crate::sharing::Computer;
use crate::store::{Settings, Store};
use anyhow::anyhow;
use std::path::PathBuf;

const SETTINGS_FILE: &str = "settings.json";

pub struct Preferences {
    store: Store,
    pub settings: Settings,
}

impl Preferences {
    pub fn load(store: &Store) -> Self {
        Self {
            settings: store.load(SETTINGS_FILE),
            store: store.clone(),
        }
    }

    /// Adds a folder; `false` when it was already there.
    pub fn add_folder(&mut self, folder: PathBuf) -> bool {
        if self.settings.library_folders.contains(&folder) {
            return false;
        }
        self.settings.library_folders.push(folder);
        true
    }

    pub fn remove_folder(&mut self, folder: &PathBuf) {
        self.settings.library_folders.retain(|f| f != folder);
    }

    /// Connected again after a removal there, a computer gets a new token: the
    /// old entry goes.
    pub fn add_computer(&mut self, computer: Computer) -> anyhow::Result<()> {
        self.settings
            .computers
            .retain(|c| c.addresses[0] != computer.addresses[0]);
        self.settings.computers.push(computer);
        self.save_settings()
    }

    pub fn remove_computer(&mut self, token: &str) -> anyhow::Result<()> {
        self.settings.computers.retain(|c| c.token != token);

        self.save_settings()
    }

    pub fn sources(&self) -> &[Addon] {
        &self.settings.addons
    }

    pub fn add_addon(&mut self, addon: Addon) -> anyhow::Result<()> {
        self.settings.addons.push(addon);
        self.save_settings()
    }

    pub fn remove_addon(&mut self, base_url: &str) -> anyhow::Result<()> {
        self.settings.addons.retain(|a| a.base_url != base_url);
        self.save_settings()
    }

    pub fn save_settings(&self) -> anyhow::Result<()> {
        self.store
            .save(SETTINGS_FILE, &self.settings)
            .map_err(|err| anyhow!("Couldn't save settings: {err:#}"))
    }

    /// Whether the user saved a key of their own.
    pub fn has_own_omdb_key(&self) -> bool {
        self.own_omdb_key().is_some()
    }

    pub fn own_omdb_key(&self) -> Option<String> {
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
    fn preview_neither_overwrites_nor_moves_a_broken_file() {
        let store = Store::temporary();
        let path = store.root().join(SETTINGS_FILE);
        std::fs::write(&path, b"{").unwrap();
        let preview = Preferences::load(&store.clone().read_only());
        preview.save_settings().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{");
        let mut live = Preferences::load(&store);
        assert!(!path.exists());
        live.settings.quick_play_movies = true;
        live.save_settings().unwrap();
        assert!(Preferences::load(&store).settings.quick_play_movies);
    }
}
