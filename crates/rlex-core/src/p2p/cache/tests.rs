use super::*;
use std::time::{Duration, SystemTime};

fn key(file: usize) -> String {
    format!("{:040x}-{file}", 42)
}

fn stamp(path: &Path, seconds: u64) -> Result<()> {
    File::options()
        .write(true)
        .open(path)?
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))?;
    Ok(())
}

fn entry(cache: &Arc<Cache>, file: usize, sizes: &[usize]) -> Result<Lease> {
    let lease = cache.acquire(key(file), "episode", b"metadata")?;
    let dir = cache.root.join(&lease.key);
    for (i, &size) in sizes.iter().enumerate() {
        let path = dir.join(format!("{i}.piece"));
        fs::write(&path, vec![1; size])?;
        stamp(&path, i as u64 + 1)?;
    }
    stamp(&dir.join(DESCRIPTOR), file as u64 + 1)?;
    Ok(lease)
}

#[test]
fn oversized_stream_keeps_newest_pieces_after_playback() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let cache = Cache::new(tmp.path().join("cache"), 8);
    let active = entry(&cache, 0, &[4, 4, 4, 4])?;
    assert_eq!(cache.trim()?[0].bytes, 16);
    drop(active);
    assert_eq!(cache.trim()?[0].bytes, 8);
    let dir = cache.root.join(key(0));
    assert!(!dir.join("1.piece").exists());
    assert!(dir.join("2.piece").exists() && dir.join("3.piece").exists());
    Ok(())
}

#[test]
fn restart_pins_resize_and_unpin_preserve_unrelated_files() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("cache");
    let download = tmp.path().join("download.mp4");
    fs::write(&download, b"explicit")?;
    let cache = Cache::new(root.clone(), 20);
    drop(entry(&cache, 0, &[8])?);
    drop(entry(&cache, 1, &[8])?);
    cache.pin(&key(0), true)?;
    drop(cache);
    let local = root.join(key(0)).join("local.mkv");
    fs::write(&local, b"local")?;
    let cache = Cache::new(root.clone(), 8);
    let items = cache.trim()?;
    assert_eq!(items.len(), 2);
    assert!(items[1].pinned);
    cache.pin(&key(0), false)?;
    assert_eq!(cache.trim()?[0].key, key(1));
    assert!(!root.join(key(0)).join("0.piece").exists());
    cache.set_limit(4);
    assert!(cache.trim()?.is_empty());
    assert_eq!(fs::read(local)?, b"local");
    assert_eq!(fs::read(download)?, b"explicit");
    assert!(cache.pin("../downloads", true).is_err());
    Ok(())
}

#[test]
fn only_the_file_that_was_checked_counts_as_checked() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let cache = Cache::new(tmp.path().to_owned(), 16);
    let lease = entry(&cache, 0, &[8])?;
    assert!(!lease.verified());
    lease.mark_verified()?;
    assert!(lease.verified());
    for other in ["", key(1).as_str()] {
        fs::write(tmp.path().join(key(0)).join("verified"), other)?;
        assert!(!lease.verified(), "{other:?}");
    }
    Ok(())
}

#[test]
fn an_entry_from_before_the_rename_keeps_its_place() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let cache = Cache::new(tmp.path().to_owned(), 16);
    drop(entry(&cache, 0, &[8])?);
    drop(entry(&cache, 1, &[8])?);
    let dir = tmp.path().join(key(0));
    fs::rename(dir.join(DESCRIPTOR), dir.join(OLD_DESCRIPTOR))?;

    let items = cache.trim()?;
    assert_eq!(items.len(), 2);
    assert_eq!(items[1].key, key(0), "still the one played longest ago");
    assert_eq!(fs::read(dir.join(DESCRIPTOR))?, b"metadata");
    assert!(!dir.join(OLD_DESCRIPTOR).exists());

    fs::rename(dir.join(DESCRIPTOR), dir.join(OLD_DESCRIPTOR))?;
    let lease = cache.acquire(key(0), "replay", b"metadata")?;
    assert!(!lease.fresh, "it was cached before");
    Ok(())
}

#[test]
fn replay_promotes_the_older_episode() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let cache = Cache::new(tmp.path().to_owned(), 16);
    drop(entry(&cache, 0, &[8])?);
    drop(entry(&cache, 1, &[8])?);
    drop(cache.acquire(key(0), "replay", b"metadata")?);
    cache.set_limit(8);
    let items = cache.trim()?;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].key, key(0));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn offline_restart_serves_retained_piece_after_a_hole() -> Result<()> {
    use librqbit::{CreateTorrentOptions, create_torrent, spawn_utils::BlockingSpawner};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("cache");
    let source = tmp.path().join("episode.mkv");
    const N: usize = 16384;
    fs::write(&source, [vec![1; N], vec![2; N]].concat())?;
    let metadata = create_torrent(
        &source,
        CreateTorrentOptions {
            piece_length: Some(N as u32),
            ..Default::default()
        },
        &BlockingSpawner::new(2),
    )
    .await?;
    let hash = metadata.info_hash().as_string();
    let key = format!("{hash}-0");
    let cache = Cache::new(root.clone(), N as u64);
    let lease = cache.acquire(key.clone(), "episode.mkv", &metadata.as_bytes()?)?;
    let storage = Storage {
        dir: root.join(&key),
        open: RwLock::new(true),
        files: Arc::from([(0, None)]),
        length: N as u64,
    };
    storage.pwrite_all(0, 0, &vec![1; N])?;
    stamp(&storage.dir.join("0.piece"), 1)?;
    storage.pwrite_all(0, N as u64, &vec![2; N])?;
    drop(lease);
    drop(cache);
    fs::remove_file(source)?;
    assert!(!storage.dir.join("0.piece").exists());
    // As v0.0.17 left it.
    fs::rename(
        root.join(&key).join(DESCRIPTOR),
        root.join(&key).join(OLD_DESCRIPTOR),
    )?;
    // It can't be checked again without its first piece.
    fs::write(root.join(&key).join("verified"), &key)?;
    let cache = Cache::new(root, N as u64);
    let (url, _playback) = tokio::time::timeout(
        Duration::from_secs(5),
        cache.stream(&hash, Some(0), None, &[]),
    )
    .await??;
    let response = reqwest::Client::new()
        .get(url)
        .header("Range", "bytes=16384-32767")
        .timeout(Duration::from_secs(5))
        .send()
        .await?;
    assert_eq!(response.status(), 206);
    assert_eq!(&response.bytes().await?[..], &vec![2; N]);
    Ok(())
}

#[tear_pbt::test(runs = 60)]
fn prop_rolling_cache_preserves_pins_bounds_unpinned_and_keeps_decoys() {
    use std::collections::HashMap;
    use tear_pbt::prelude::*;

    #[derive(Clone, Debug)]
    enum Op {
        Write {
            slot: usize,
            pieces: Vec<usize>,
            pin_live: bool,
        },
        Pin {
            slot: usize,
            pinned: bool,
        },
        SetLimit(u64),
        Trim,
    }

    let op = gens::frequency([
        (
            3,
            gens::tuple((
                gens::usize_range(0..=2),
                gens::vec(gens::usize_range(1..=5), 1..=3),
                gens::bool(),
            ))
            .map(|(slot, pieces, pin_live)| Op::Write {
                slot,
                pieces,
                pin_live,
            }),
        ),
        (
            3,
            gens::tuple((gens::usize_range(0..=2), gens::bool()))
                .map(|(slot, pinned)| Op::Pin { slot, pinned }),
        ),
        (2, gens::u64_range(0..=20).map(Op::SetLimit)),
        (1, gens::constant(Op::Trim)),
    ]);

    property(
        (gens::u64_range(4..=20), gens::vec(op, 2..=12)),
        |cx, (initial_limit, ops)| {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("cache");
            fs::create_dir_all(&root).unwrap();
            let decoy_root = root.join("unrelated.mkv");
            fs::write(&decoy_root, b"keep-me").unwrap();

            let cache = Cache::new(root.clone(), initial_limit);
            let mut limit = initial_limit;
            let mut tick = 1u64;
            let mut pinned_bytes: HashMap<String, u64> = HashMap::new();

            for step in ops {
                match step {
                    Op::Write {
                        slot,
                        pieces,
                        pin_live,
                    } => {
                        let k = key(slot);
                        let lease = cache.acquire(k.clone(), "ep", b"meta").unwrap();
                        let dir = root.join(&k);
                        let decoy = dir.join("keep.txt");
                        fs::write(&decoy, b"stay").unwrap();
                        for (i, size) in pieces.iter().enumerate() {
                            let path = dir.join(format!("{i}.piece"));
                            fs::write(&path, vec![7u8; *size]).unwrap();
                            tick += 1;
                            stamp(&path, tick).unwrap();
                        }
                        tick += 1;
                        stamp(&dir.join(DESCRIPTOR), tick).unwrap();
                        if pin_live && !pinned_bytes.contains_key(&k) {
                            cache.pin(&k, true).unwrap();
                            cx.collect("pinned");
                        }
                        let during = cache.trim().unwrap();
                        let active = during.iter().find(|it| it.key == k && it.active);
                        prop_assert!(active.is_some(), "active lease {k} must not be evicted");
                        let active = active.unwrap();
                        if active.pinned {
                            pinned_bytes.insert(k.clone(), active.bytes);
                        }
                        drop(lease);
                    }
                    Op::Pin { slot, pinned } => {
                        let k = key(slot);
                        let before = cache.trim().unwrap();
                        if let Some(item) = before.iter().find(|it| it.key == k)
                            && item.pinned != pinned
                        {
                            cache.pin(&k, pinned).unwrap();
                            if pinned {
                                pinned_bytes.insert(k, item.bytes);
                                cx.collect("pinned");
                            } else {
                                pinned_bytes.remove(&k);
                                cx.collect("unpinned");
                            }
                        }
                    }
                    Op::SetLimit(new_limit) => {
                        limit = new_limit;
                        cache.set_limit(new_limit);
                    }
                    Op::Trim => {}
                }

                let items = cache.trim().unwrap();
                let unpinned_total: u64 = items
                    .iter()
                    .filter(|it| !it.pinned)
                    .map(|it| it.bytes)
                    .sum();
                prop_assert!(
                    unpinned_total <= limit,
                    "unpinned bytes {unpinned_total} exceeded limit {limit}"
                );
                for (k, expected) in &pinned_bytes {
                    let found = items.iter().find(|it| &it.key == k);
                    prop_assert!(found.is_some(), "pinned item {k} was evicted");
                    let found = found.unwrap();
                    prop_assert!(found.pinned);
                    prop_assert_eq!(found.bytes, *expected);
                }
                prop_assert_eq!(fs::read(&decoy_root).unwrap(), b"keep-me");
                for slot in 0..=2 {
                    let decoy = root.join(key(slot)).join("keep.txt");
                    if decoy.parent().unwrap().exists() {
                        prop_assert_eq!(fs::read(&decoy).unwrap(), b"stay");
                    }
                }
            }
        },
    )
    .cover("pinned", 25.0)
    .cover("unpinned", 5.0)
    .check();
}
