use super::*;
use crate::subtitles::online::Search;
use crate::subtitles::{Offer, SubtitleText};

impl CatalogService {
    /// Whether anyone can be asked for a video's subtitles.
    pub fn has_subtitles(&self, prefs: &PreferencesService, kind: &str, video_id: &str) -> bool {
        !prefs.settings().no_online_subtitles
            && (video_id.starts_with("tt")
                || prefs
                    .sources()
                    .iter()
                    .any(|a| a.provides("subtitles", kind, video_id)))
    }

    /// Lists the subtitles online for a video, best first.
    pub fn find_subtitles(
        &self,
        prefs: &PreferencesService,
        search: Search,
    ) -> impl Future<Output = anyhow::Result<Vec<Offer>>> + Send + 'static {
        let sources = prefs
            .sources()
            .iter()
            .filter(|a| a.provides("subtitles", &search.kind, &search.video_id))
            .map(|a| a.base_url.clone())
            .collect();
        let (client, keys) = (self.subtitles.clone(), prefs.subtitle_keys());
        async move { client.find(&search, sources, &keys).await }
    }

    /// Downloads one of them.
    pub fn fetch_subtitle(
        &self,
        prefs: &PreferencesService,
        offer: Offer,
    ) -> impl Future<Output = anyhow::Result<SubtitleText>> + Send + 'static {
        let (client, keys) = (self.subtitles.clone(), prefs.subtitle_keys());
        async move { client.fetch(&offer, &keys).await }
    }
}
