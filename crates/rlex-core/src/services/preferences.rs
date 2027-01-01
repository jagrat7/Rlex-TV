use crate::addons::Addon;
use crate::playback::{MinResolution, PictureQuality};
use crate::sharing::Computer;
use crate::store::{Settings, Store};
use crate::subtitles::online::Keys;
use crate::tracks::language_word;
use anyhow::anyhow;
use std::path::PathBuf;

const SETTINGS_FILE: &str = "settings.json";

/// The services that list more subtitles with a key of the user's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtitleKey {
    SubDl,
    OpenSubtitles,
}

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

    pub fn set_min_resolution(&mut self, min_resolution: MinResolution) -> anyhow::Result<()> {
        self.update(|s| s.min_resolution = min_resolution)
    }

    pub fn set_picture_quality(&mut self, picture_quality: PictureQuality) -> anyhow::Result<()> {
        self.update(|s| s.picture_quality = picture_quality)
    }

    pub fn set_default_language(&mut self, language: Option<&str>) -> anyhow::Result<()> {
        let language = language
            .map(str::trim)
            .filter(|lang| !lang.is_empty())
            .map(|lang| {
                language_word(lang)
                    .map(|(code, _)| code.to_string())
                    .unwrap_or_else(|| lang.to_lowercase())
            });
        self.update(|s| s.default_language = language)
    }

    pub fn set_online_subtitles(&mut self, on: bool) -> anyhow::Result<()> {
        self.update(|s| s.no_online_subtitles = !on)
    }

    /// Saves the user's key for one of the subtitle services; a blank one removes it.
    pub fn set_subtitle_key(&mut self, service: SubtitleKey, key: &str) -> anyhow::Result<()> {
        let key = Some(key.trim().to_string()).filter(|key| !key.is_empty());
        self.update(|s| match service {
            SubtitleKey::SubDl => s.subdl_api_key = key,
            SubtitleKey::OpenSubtitles => s.opensubtitles_api_key = key,
        })
    }

    pub fn subtitle_key(&self, service: SubtitleKey) -> Option<&str> {
        match service {
            SubtitleKey::SubDl => &self.settings.subdl_api_key,
            SubtitleKey::OpenSubtitles => &self.settings.opensubtitles_api_key,
        }
        .as_deref()
    }

    pub(super) fn subtitle_keys(&self) -> Keys {
        let key = |service| self.subtitle_key(service).map(str::to_string);
        Keys {
            subdl: key(SubtitleKey::SubDl),
            opensubtitles: key(SubtitleKey::OpenSubtitles),
        }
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
    fn subtitle_settings_are_kept_and_a_blank_key_is_none() {
        let store = Store::temporary();
        let mut prefs = PreferencesService::load(&store);
        assert!(!prefs.settings().no_online_subtitles, "on until turned off");
        prefs.set_online_subtitles(false).unwrap();
        prefs.set_subtitle_key(SubtitleKey::SubDl, " abc ").unwrap();
        prefs
            .set_subtitle_key(SubtitleKey::OpenSubtitles, "  ")
            .unwrap();
        let saved = PreferencesService::load(&store);
        assert!(saved.settings().no_online_subtitles);
        assert_eq!(saved.subtitle_key(SubtitleKey::SubDl), Some("abc"));
        assert_eq!(saved.subtitle_key(SubtitleKey::OpenSubtitles), None);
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

    #[test]
    fn playback_preferences_persist_and_old_settings_files_load_defaults() {
        let store = Store::temporary();
        std::fs::write(
            store.root().join(SETTINGS_FILE),
            br#"{"quick_play_movies": true}"#,
        )
        .unwrap();

        let mut prefs = PreferencesService::load(&store);
        assert!(prefs.settings().quick_play_movies);
        assert_eq!(prefs.settings().min_resolution, MinResolution::Any);
        assert_eq!(prefs.settings().picture_quality, PictureQuality::Any);
        assert_eq!(prefs.settings().default_language, None);

        prefs.set_min_resolution(MinResolution::P1080).unwrap();
        prefs.set_picture_quality(PictureQuality::High).unwrap();
        prefs.set_default_language(Some("fra")).unwrap();

        let reloaded = PreferencesService::load(&store);
        assert_eq!(reloaded.settings().min_resolution, MinResolution::P1080);
        assert_eq!(reloaded.settings().picture_quality, PictureQuality::High);
        assert_eq!(reloaded.settings().default_language.as_deref(), Some("fr"));

        prefs.set_default_language(Some("   ")).unwrap();
        assert_eq!(
            PreferencesService::load(&store).settings().default_language,
            None
        );
    }
}
