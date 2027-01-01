//! The subtitle files packed with a P2P video.
//!
//! They're fetched once the video has started, and read whole before anything is
//! done with them. One that isn't subtitles is left where the engine keeps what
//! it only needs to check pieces: in the data folder, under no name of its own.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use futures::future::join_all;
use librqbit::ManagedTorrent;
use tokio::io::AsyncReadExt as _;

use super::{Engine, P2pFile, files_of, pick_file, selected};
use crate::subtitles::{MAX_BYTES, Offer, SubtitleText, companions};

/// For each file. The video plays meanwhile.
const FETCH: Duration = Duration::from_secs(30);

/// For all of a video's together, which are kept while it plays.
const MOST_BYTES: u64 = 4 * MAX_BYTES as u64;

/// Which of `files` are subtitles for the video at `video`, up to [`MOST_BYTES`].
pub(super) fn with_video(files: &[P2pFile], video: usize) -> Vec<usize> {
    let videos = files.iter().filter(|file| file.valid_video()).count();
    let subtitles = files
        .iter()
        .enumerate()
        .filter(|(_, file)| file.valid_subtitle())
        .map(|(index, file)| (index, file.path.as_path()));
    let mut wanted = companions(&files[video].path, videos == 1, subtitles);
    let mut room = MOST_BYTES;
    wanted.retain(|&index| {
        let left = room.checked_sub(files[index].len);
        room = left.unwrap_or(room);
        left.is_some()
    });
    wanted
}

/// Reads those at `wanted`, leaving out any that don't arrive or aren't subtitles.
pub(super) async fn read(
    handle: &Arc<ManagedTorrent>,
    files: &[P2pFile],
    video: usize,
    wanted: &[usize],
) -> Vec<(usize, SubtitleText, Offer)> {
    let read = wanted.iter().map(|&index| async move {
        let file = &files[index];
        let text = async {
            let mut bytes = Vec::with_capacity(file.len as usize);
            let stream = handle.clone().stream(index).await?;
            stream.take(file.len).read_to_end(&mut bytes).await?;
            ensure!(bytes.len() as u64 == file.len, "it ends too soon");
            Ok(SubtitleText::read(&bytes)?)
        };
        let text = tokio::time::timeout(FETCH, text)
            .await
            .context("nobody is sharing it")
            .flatten();
        match text {
            Ok(text) => {
                let offer = Offer::packed(&file.path, &files[video].path, text.clone());
                Some((index, text, offer))
            }
            Err(err) => {
                log::warn!("subtitles {}: {err:#}", file.path.display());
                None
            }
        }
    });
    join_all(read).await.into_iter().flatten().collect()
}

impl Engine {
    /// The subtitles that came with a video [`Self::stream`] answered an address
    /// for, also saved next to it.
    pub async fn subtitles(
        &self,
        info_hash: &str,
        file_idx: Option<usize>,
        file_name: Option<&str>,
    ) -> anyhow::Result<Vec<Offer>> {
        let hash = info_hash.to_lowercase();
        let handle = self.find(&hash).context("no such P2P transfer")?;
        let files = files_of(&handle)?;
        let video = pick_file(&files, file_idx, file_name)?;
        let wanted = with_video(&files, video);
        if wanted.is_empty() {
            return Ok(Vec::new());
        }
        self.reselect(&handle, |chosen| chosen.extend(&wanted))
            .await?;
        let found = read(&handle, &files, video, &wanted).await;
        let good: HashSet<usize> = found.iter().map(|(index, ..)| *index).collect();
        if good.len() < wanted.len() {
            // So the transfer can finish without them.
            let bad = |index: &usize| wanted.contains(index) && !good.contains(index);
            self.reselect(&handle, |chosen| chosen.retain(|index| !bad(index)))
                .await?;
        }
        for (index, text, _) in &found {
            if let Err(err) = self.storage.publish(&hash, *index, text) {
                log::warn!("couldn't save subtitles: {err:#}");
            }
        }
        Ok(found.into_iter().map(|(.., offer)| offer).collect())
    }

    /// Changes which files are fetched, in between streams that are starting.
    async fn reselect(
        &self,
        handle: &Arc<ManagedTorrent>,
        change: impl FnOnce(&mut HashSet<usize>),
    ) -> anyhow::Result<()> {
        let _turn = self.starts.lock().await;
        let mut files = selected(handle);
        let before = files.clone();
        change(&mut files);
        if files != before {
            self.session.update_only_files(handle, &files).await?;
        }
        Ok(())
    }
}
