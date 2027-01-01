//! Playback: start a title or episode without choosing a source, or a
//! chosen file or stream, in Rlex's own player.
//!
//! The pick is the best copy on this computer or the user's others, then the first direct (URL)
//! stream a source offers, then the first P2P one. A series without a chosen
//! episode plays its next-up episode: the one in progress, the one after the
//! last finished, or the first.

use std::time::Duration;

use anyhow::anyhow;
use futures::FutureExt as _;

use super::subtitles::Packed;
use crate::app::{App, DetailTarget};
use rlex_core::addons::{Meta, Video};
use rlex_core::library::{LocalFile, LocalVideo};
use rlex_core::p2p::cache::Playback;
use rlex_core::playback::{PictureQuality, PlaybackQuality, is_rejected, order_local_files};
use rlex_core::services::{EngineStart, FoundStream, StreamResults};
use rlex_core::watch::{PlayItem, WatchEntry, WatchState};
use rlex_player::{Launch, Player};

/// The first video after an update has waited 81 seconds for a slow Windows
/// computer's antivirus to scan libmpv.
const OPEN_TIMEOUT: Duration = Duration::from_secs(180);

/// What to open in the player.
struct Source {
    target: String,
    token: Option<String>,
    /// Its file's name, or what its source calls it.
    release: String,
    playback: Option<Playback>,
    /// The subtitles that came with it.
    packed: Option<Packed>,
}

impl Source {
    fn new(target: String, release: String) -> Self {
        Self {
            target,
            token: None,
            release,
            playback: None,
            packed: None,
        }
    }
}

impl App {
    /// Plays a whole title from a poster or the Home billboard: the movie,
    /// or the series' next-up episode (which needs its metadata first).
    pub fn play_title(&mut self, target: DetailTarget) {
        if !self.begin_start(&target.id) {
            return;
        }
        if target.is_local() {
            return self.play_local_title(&target);
        }
        if target.kind != "series" {
            return self.play_begun(play_item(&target, None), None, None);
        }
        let meta = self
            .catalog
            .meta(self.prefs.sources(), &target.kind, &target.id);
        self.run_start(meta, move |s, meta, _| match meta {
            Ok(meta) => {
                s.collection.line_up(&mut s.history, &meta);
                let runtime_secs = meta.runtime_secs();
                let Some(video) = next_up(&meta, s.history.watch()) else {
                    return s.start_failed(anyhow!("No episodes are listed for this show yet."));
                };
                let target = DetailTarget {
                    name: meta.name.clone(),
                    poster: meta.poster.clone().or(target.poster),
                    ..target
                };
                s.play_begun(play_item(&target, Some(video)), None, runtime_secs);
            }
            // Offline, a show in the library still plays from its files.
            Err(_) if !s.collection.local_files(&target.id, None).is_empty() => {
                s.play_local_title(&target)
            }
            Err(err) => s.start_failed(err),
        });
    }

    /// Plays one video: a local copy if there is one, otherwise a stream from
    /// `known` (results already on screen) or from asking the sources now.
    pub fn play_video(
        &mut self,
        item: PlayItem,
        known: Option<StreamResults>,
        runtime_secs: Option<u32>,
    ) {
        if !self.begin_start(&item.video_id) {
            return;
        }
        // Continue watching can start before any sheet has loaded this show's
        // catalog. Resolve absolute numbers before falling back to streams.
        if item.kind == "series"
            && known.is_none()
            && self.collection.needs_shared_alignment(&item.meta_id)
            && self
                .collection
                .local_files(&item.meta_id, Some(&item.video_id))
                .is_empty()
        {
            let meta = self
                .catalog
                .meta(self.prefs.sources(), &item.kind, &item.meta_id);
            return self.run_start(meta, move |s, result, _| {
                let runtime_secs = result
                    .as_ref()
                    .ok()
                    .and_then(Meta::runtime_secs)
                    .or(runtime_secs);
                if let Ok(meta) = result {
                    s.collection.line_up(&mut s.history, &meta);
                }
                s.play_begun(item, None, runtime_secs);
            });
        }
        self.play_begun(item, known, runtime_secs);
    }

    pub fn play_file(&mut self, file: LocalFile, item: PlayItem) {
        if self.begin_start(&file.target()) {
            self.launch_file(&file, item);
        }
    }

    pub fn play_stream(&mut self, found: FoundStream, item: PlayItem) {
        if self.begin_start(&found.stream.dedupe_key()) {
            self.stream(found, item);
        }
    }

    pub fn ordered_local_files(
        &self,
        meta_id: &str,
        video_id: Option<&str>,
        runtime_secs: Option<u32>,
    ) -> Vec<LocalFile> {
        let mut files = self.collection.local_files(meta_id, video_id);
        let runtime_secs = video_id
            .or(Some(meta_id))
            .and_then(|id| self.watched_duration_secs(id))
            .or(runtime_secs);
        order_local_files(
            &mut files,
            self.prefs.settings().playback_quality(),
            runtime_secs,
        );
        files
    }

    fn watched_duration_secs(&self, video_id: &str) -> Option<u32> {
        let duration = self.history.watch().get(video_id)?.duration;
        (duration > 0.0).then_some(duration.round() as u32)
    }

    fn play_begun(
        &mut self,
        item: PlayItem,
        known: Option<StreamResults>,
        runtime_secs: Option<u32>,
    ) {
        let runtime_secs = self.watched_duration_secs(&item.video_id).or(runtime_secs);
        let movie = item.video_id == item.meta_id;
        let video_id = (!movie).then_some(item.video_id.as_str());
        let prefs = self.prefs.settings().playback_quality();
        let files = self.ordered_local_files(&item.meta_id, video_id, runtime_secs);
        if files.len() > 1
            && runtime_secs.is_none()
            && prefs.picture_quality != PictureQuality::Any
            && !item.meta_id.starts_with("local:")
        {
            let meta = self
                .catalog
                .meta(self.prefs.sources(), &item.kind, &item.meta_id);
            return self.run_start(meta, move |s, result, _| {
                let runtime_secs = result.ok().and_then(|m| m.runtime_secs());
                let video_id = (item.video_id != item.meta_id).then_some(item.video_id.as_str());
                let file = s
                    .ordered_local_files(&item.meta_id, video_id, runtime_secs)
                    .into_iter()
                    .next();
                match file {
                    Some(file) => s.launch_file(&file, item),
                    None => {
                        s.start_failed(anyhow!("The file for this is gone. Rescan the library."))
                    }
                }
            });
        }
        let file = files
            .into_iter()
            .next()
            .or_else(|| self.local_copy(&item, runtime_secs));
        if let Some(file) = file {
            return self.launch_file(&file, item);
        }
        if item.meta_id.starts_with("local:") {
            return self.start_failed(anyhow!("The file for this is gone. Rescan the library."));
        }
        let streams = match known {
            Some(results) => futures::future::ready(Ok(results)).left_future(),
            None => self
                .catalog
                .streams(self.prefs.sources(), &item.kind, &item.video_id)
                .right_future(),
        };
        let meta_runtime = if runtime_secs.is_none() && prefs.picture_quality != PictureQuality::Any
        {
            self.catalog
                .meta(self.prefs.sources(), &item.kind, &item.meta_id)
                .map(|result| result.ok().and_then(|meta| meta.runtime_secs()))
                .left_future()
        } else {
            futures::future::ready(runtime_secs).right_future()
        };
        let lookup = futures::future::join(streams, meta_runtime);
        self.run_start(lookup, move |s, (results, fetched_runtime), _| {
            let runtime_secs = runtime_secs.or(fetched_runtime);
            let prefs = s.prefs.settings().playback_quality();
            let is_series = item.kind == "series";
            let picked = results.and_then(|r| {
                rlex_core::playback::pick_stream(&r, prefs, runtime_secs, is_series)
                    .cloned()
                    .ok_or_else(|| no_stream_reason(&r))
            });
            match picked {
                Ok(found) => s.stream(found, item),
                Err(err) => s.start_failed(err),
            }
        });
    }

    /// A stream that's starting: played directly when it's a URL, through the
    /// P2P engine when it's a P2P source.
    fn stream(&mut self, found: FoundStream, item: PlayItem) {
        let stream = found.stream;
        let hinted = stream.behavior_hints.filename.clone();
        let release = hinted.unwrap_or_else(|| stream.text());
        let Some(info_hash) = stream.info_hash.clone() else {
            return match stream.url {
                Some(url) => self.open_player(Source::new(url, release), item),
                None => self.start_failed(anyhow!("This stream has nothing to play")),
            };
        };
        if let Some(start) = &mut self.starting {
            start.connecting = Some(match &item.episode_label {
                Some(episode) => format!("{} {episode}", item.name),
                None => item.name.clone(),
            });
        }
        if self.prefs.settings().stream_cache {
            let Some(cache) = self.p2p.cache().cloned() else {
                return self.start_failed(anyhow!("P2P is disabled in previews"));
            };
            let work = async move {
                cache
                    .stream(
                        &info_hash,
                        stream.file_idx.map(|i| i as usize),
                        stream.behavior_hints.filename.as_deref(),
                        &stream.trackers(),
                    )
                    .await
            };
            self.run_start(work, move |s, result, _| match result {
                Ok((url, playback)) => {
                    let source = Source {
                        packed: Some(playback.subtitles().boxed()),
                        playback: Some(playback),
                        ..Source::new(url, release)
                    };
                    s.open_player(source, item)
                }
                Err(err) => s.start_failed(err),
            });
            return;
        }
        let engine = self.start_engine();
        let opened = async move {
            let engine = engine
                .await
                .map_err(|err| anyhow!("The P2P engine isn't running: {err}"))?;
            let file = stream.file_idx.map(|i| i as usize);
            let trackers = stream.trackers();
            let name = stream.behavior_hints.filename;
            let url = engine
                .stream(&info_hash, file, name.as_deref(), &trackers)
                .await?;
            let packed = async move {
                let found = engine.subtitles(&info_hash, file, name.as_deref()).await;
                found.unwrap_or_else(|err| {
                    log::warn!("subtitles that came with the video: {err:#}");
                    Vec::new()
                })
            };
            Ok(Source {
                packed: Some(packed.boxed()),
                ..Source::new(url, release)
            })
        };
        self.run_start(opened, move |s, opened, _| match opened {
            Ok(source) => s.open_player(source, item),
            Err(err) => s.start_failed(err),
        });
    }

    /// The P2P engine, starting it if it isn't running.
    pub fn start_engine(&mut self) -> EngineStart {
        let (start, began) = self.p2p.start_engine(self.prefs.settings().download_dir());
        if began {
            self.bg.run(start.clone(), |s, result, _| {
                if let Err(err) = &result {
                    log::error!("P2P engine: {err}");
                    s.toast_error(format!("P2P engine didn't start: {err}"));
                }
                s.p2p.engine_started(&result);
            });
        }
        start
    }

    fn launch_file(&mut self, file: &LocalFile, item: PlayItem) {
        let token = file.remote.as_ref().map(|r| r.token.clone());
        let source = Source {
            token,
            ..Source::new(file.target(), file.file_name())
        };
        self.open_player(source, item);
    }

    pub(crate) fn launch(&mut self, target: String, item: PlayItem) {
        if self.begin_start(&target) {
            self.open_player(Source::new(target.clone(), target), item);
        }
    }

    /// Opens `source` in the player, resuming where the history says.
    fn open_player(&mut self, source: Source, item: PlayItem) {
        let Source {
            target,
            token,
            release,
            playback,
            packed,
        } = source;
        let (volume, muted) = self.sound;
        let launch = Launch {
            target,
            token,
            start: self.history.watch().resume_position(&item.video_id),
            volume,
            muted,
        };
        if let Some(start) = &mut self.starting {
            start.connecting = None;
        }
        let bg = self.bg.clone();
        let pin = playback.as_ref().and_then(|p| p.pin_state());
        // The callback lives through decoder shutdown, including failed opens.
        let changed = move || {
            let _keep_alive = &playback;
            bg.update(|s, tx| s.player_changed(tx))
        };
        // One that opens after it's given up on closes as it's dropped.
        let open = async {
            let open = tokio::task::spawn_blocking(move || Player::open(&launch, changed));
            tokio::time::timeout(OPEN_TIMEOUT, open)
                .await
                .map_err(|_| anyhow!("The player took too long to open"))??
        };
        self.run_start(open, move |s, opened, tx| match opened {
            Ok(player) => {
                s.starting = None;
                s.history.started(&item);
                s.show_player(player, item, tx);
                if let Some(screen) = &mut s.player {
                    screen.cache_pin = pin;
                }
                s.start_subtitles(release, packed);
            }
            Err(err) => s.start_failed(err),
        });
    }

    /// A file of an unmatched title, found by its video id.
    fn local_copy(&self, item: &PlayItem, runtime_secs: Option<u32>) -> Option<LocalFile> {
        if !item.meta_id.starts_with("local:") {
            return None;
        }
        let title = self.collection.library_title(&item.meta_id)?;
        let mut versions = title
            .videos()
            .into_iter()
            .find(|v| v.video_id == item.video_id || item.video_id == item.meta_id)?
            .versions;
        order_local_files(
            &mut versions,
            self.prefs.settings().playback_quality(),
            runtime_secs,
        );
        versions.into_iter().next()
    }

    /// An unmatched title: the file in progress, else its first unfinished
    /// file, in episode order.
    fn play_local_title(&mut self, target: &DetailTarget) {
        let Some(title) = self.collection.library_title(&target.id) else {
            return self.start_failed(anyhow!("This title is no longer in the library."));
        };
        let videos = title.videos();
        let watch = self.history.watch();
        let entry = |v: &LocalVideo| watch.get(&v.video_id);
        let in_progress = videos
            .iter()
            .filter_map(|v| {
                entry(v)
                    .filter(|e| !e.watched && e.position > 0.0)
                    .map(|e| (v, e))
            })
            .max_by_key(|(_, e)| e.updated)
            .map(|(v, _)| v);
        let video = in_progress
            .or_else(|| videos.iter().find(|v| !entry(v).is_some_and(|e| e.watched)))
            .or(videos.first());
        let Some(video) = video else {
            return self.start_failed(anyhow!("No files found for this title."));
        };
        let mut versions = video.versions.clone();
        let runtime_secs = self.watched_duration_secs(&video.video_id);
        order_local_files(
            &mut versions,
            self.prefs.settings().playback_quality(),
            runtime_secs,
        );
        let Some(file) = versions.into_iter().next() else {
            return self.start_failed(anyhow!("No files found for this title."));
        };
        let item = local_item(target, video);
        self.launch_file(&file, item);
    }
}

/// The first stream worth playing without asking: direct links start
/// faster than P2P, so they win. A P2P one that turned out not to be a
/// video earlier isn't tried again.
pub fn pick_stream(results: &StreamResults) -> Option<&FoundStream> {
    rlex_core::playback::pick_stream(results, PlaybackQuality::default(), None, false)
}

/// Why nothing could be picked, worded for a toast.
pub fn no_stream_reason(results: &StreamResults) -> anyhow::Error {
    if results.asked == 0 {
        anyhow!("Nothing on your computers, and no sources added. Add one in Settings.")
    } else if results.streams.is_empty() && !results.failures.is_empty() {
        anyhow!("Your sources didn't answer. Try again in a moment.")
    } else if results.playable().any(is_rejected) {
        anyhow!("What your sources have for this isn't a video.")
    } else {
        anyhow!("No source has a stream for this yet.")
    }
}

/// The episode to play next, in airing order (specials last): the latest
/// one in progress, else the first unfinished one after the latest finished,
/// else the first. In-progress wins, and finished episodes are skipped, so
/// ticking off an old episode doesn't move the pick back.
pub fn next_up<'a>(meta: &'a Meta, watch: &WatchState) -> Option<&'a Video> {
    let episodes: Vec<&Video> = meta
        .seasons()
        .into_iter()
        .flat_map(|s| meta.episodes(s))
        .collect();
    let latest = |finished: bool| {
        episodes
            .iter()
            .enumerate()
            .filter_map(|(i, v)| watch.get(&v.id).map(|e| (i, e)))
            .filter(|(_, e)| e.watched == finished && (finished || e.position > 0.0))
            .max_by_key(|(_, e)| e.updated)
            .map(|(i, _)| i)
    };
    if let Some(index) = latest(false) {
        return Some(episodes[index]);
    }
    let Some(index) = latest(true) else {
        return episodes.first().copied();
    };
    let watched = |v: &&&Video| watch.get(&v.id).is_some_and(|e| e.watched);
    let after = &episodes[index + 1..];
    after
        .iter()
        .find(|v| !watched(v))
        // All of the rest seen: a rewatch, so go on in order.
        .or(after.first())
        // Past the last episode, start the show again.
        .or(episodes.first())
        .copied()
}

/// The episode a details sheet should bring into view: the next one up, once
/// any episode has been played. `None` for a show that's never been watched,
/// which opens at the top.
pub fn latest_relevant<'a>(meta: &'a Meta, watch: &WatchState) -> Option<&'a Video> {
    if !meta.videos.iter().any(|v| watch.get(&v.id).is_some()) {
        return None;
    }
    next_up(meta, watch)
}

/// What a Play button for `video_id` says: Resume at a position, or Play.
pub fn play_label(watch: &WatchState, video_id: &str, episode: Option<&str>) -> String {
    let resume = watch.get(video_id).and_then(WatchEntry::resume_position);
    match (resume, episode) {
        (Some(_), Some(ep)) => format!("Resume {ep}"),
        (Some(_), None) => "Resume".to_string(),
        (None, Some(ep)) => format!("Play {ep}"),
        (None, None) => "Play".to_string(),
    }
}

/// The history entry for one video of a title with metadata.
pub fn play_item(target: &DetailTarget, video: Option<&Video>) -> PlayItem {
    let (video_id, episode_label) = match video {
        Some(video) => (video.id.clone(), Some(video.label())),
        None => (target.id.clone(), None),
    };
    PlayItem {
        meta_id: target.id.clone(),
        kind: target.kind.clone(),
        name: target.name.clone(),
        poster: target.poster.clone(),
        video_id,
        episode_label,
    }
}

/// The history entry for a file of a title that matched nothing.
pub fn local_item(target: &DetailTarget, video: &LocalVideo) -> PlayItem {
    PlayItem {
        meta_id: target.id.clone(),
        kind: target.kind.clone(),
        name: target.name.clone(),
        poster: None,
        video_id: video.video_id.clone(),
        episode_label: video.versions.first().and_then(LocalFile::episode_label),
    }
}

pub fn item_from_entry(entry: &WatchEntry) -> PlayItem {
    PlayItem {
        meta_id: entry.meta_id.clone(),
        kind: entry.kind.clone(),
        name: entry.name.clone(),
        poster: entry.poster.clone(),
        video_id: entry.video_id.clone(),
        episode_label: entry.episode_label.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::{latest_relevant, next_up, no_stream_reason, pick_stream};
    use rlex_core::addons::Meta;
    use rlex_core::services::{FoundStream, StreamResults};
    use rlex_core::watch::{PlayItem, WatchState};

    fn show() -> Meta {
        serde_json::from_value(serde_json::json!({
            "id": "tt1", "type": "series", "name": "Show",
            "videos": [
                {"id": "tt1:0:1", "season": 0, "episode": 1},
                {"id": "tt1:1:1", "season": 1, "episode": 1},
                {"id": "tt1:1:2", "season": 1, "episode": 2},
                {"id": "tt1:2:1", "season": 2, "episode": 1},
            ]
        }))
        .unwrap()
    }

    #[test]
    fn latest_relevant_returns_none_without_history() {
        let meta = show();
        let mut watch = WatchState::default();
        assert!(latest_relevant(&meta, &watch).is_none());
        // Another show's history doesn't count.
        watch.started(&item("tt2:1:1"));
        assert!(latest_relevant(&meta, &watch).is_none());
    }

    #[test]
    fn latest_relevant_uses_resume_or_next_up_progress() {
        let meta = show();
        let mut watch = WatchState::default();
        watch.started(&item("tt1:1:1"));
        assert_eq!(latest_relevant(&meta, &watch).unwrap().id, "tt1:1:1");
    }

    fn item(video_id: &str) -> PlayItem {
        PlayItem {
            meta_id: "tt1".into(),
            kind: "series".into(),
            name: "Show".into(),
            poster: None,
            video_id: video_id.into(),
            episode_label: None,
        }
    }

    #[test]
    fn quick_play_skips_p2p_streams_that_werent_videos() {
        let stream = |json| FoundStream {
            source: "Source".into(),
            stream: serde_json::from_value(json).unwrap(),
        };
        let (bad, good) = ("AB".repeat(20), "cd".repeat(20));
        let mut results = StreamResults {
            streams: vec![
                stream(serde_json::json!({"infoHash": bad})),
                stream(serde_json::json!({"infoHash": good})),
            ],
            asked: 1,
            ..StreamResults::default()
        };
        let picked = |r: &StreamResults| pick_stream(r).and_then(|f| f.stream.info_hash.clone());
        assert_eq!(picked(&results).as_ref(), Some(&bad));
        rlex_core::p2p::reject_hash(&bad.to_lowercase());
        assert_eq!(picked(&results).as_ref(), Some(&good));

        results.streams.pop();
        assert_eq!(picked(&results), None);
        assert!(
            no_stream_reason(&results)
                .to_string()
                .contains("isn't a video")
        );
    }

    #[test]
    fn next_up_starts_at_the_first_episode() {
        let meta = show();
        assert_eq!(
            next_up(&meta, &WatchState::default()).unwrap().id,
            "tt1:1:1"
        );
    }

    #[test]
    fn next_up_resumes_or_moves_on() {
        let meta = show();
        let mut watch = WatchState::default();
        watch.record(&item("tt1:1:1"), 100.0, 3000.0);
        assert_eq!(next_up(&meta, &watch).unwrap().id, "tt1:1:1");
        watch.set_watched(&item("tt1:1:1"), true);
        assert_eq!(next_up(&meta, &watch).unwrap().id, "tt1:1:2");
        watch.set_watched(&item("tt1:2:1"), true);
        watch.entries.get_mut("tt1:2:1").unwrap().updated += 10;
        // The specials come after the last season.
        assert_eq!(next_up(&meta, &watch).unwrap().id, "tt1:0:1");
    }

    #[test]
    fn marking_an_old_episode_keeps_the_one_in_progress() {
        let meta = show();
        let mut watch = WatchState::default();
        watch.record(&item("tt1:1:2"), 600.0, 3000.0);
        watch.entries.get_mut("tt1:1:2").unwrap().updated = 1;
        watch.set_watched(&item("tt1:1:1"), true);
        assert_eq!(next_up(&meta, &watch).unwrap().id, "tt1:1:2");
    }

    #[test]
    fn remarking_an_old_episode_skips_ones_already_seen() {
        let meta = show();
        let mut watch = WatchState::default();
        for (n, id) in ["tt1:1:1", "tt1:1:2"].into_iter().enumerate() {
            watch.set_watched(&item(id), true);
            watch.entries.get_mut(id).unwrap().updated = n as u64;
        }
        // S1 E1 ticked again last: S1 E2 is done, so S2 E1 is next.
        watch.entries.get_mut("tt1:1:1").unwrap().updated = 10;
        assert_eq!(next_up(&meta, &watch).unwrap().id, "tt1:2:1");
    }

    #[test]
    fn a_rewatch_goes_on_in_order() {
        let meta = show();
        let mut watch = WatchState::default();
        for id in ["tt1:1:1", "tt1:1:2", "tt1:2:1", "tt1:0:1"] {
            watch.set_watched(&item(id), true);
            watch.entries.get_mut(id).unwrap().updated = 1;
        }
        watch.entries.get_mut("tt1:1:1").unwrap().updated = 10;
        assert_eq!(next_up(&meta, &watch).unwrap().id, "tt1:1:2");
    }
}
