use std::io::ErrorKind;
use std::path::Path;

use anyhow::Context as _;
use rusqlite::{Connection, OptionalExtension as _, Transaction, TransactionBehavior};
use serde::de::DeserializeOwned;

use crate::episode_ratings::EpisodeRatingsCache;
use crate::library::{Library, MATCHES_FILE, MatchRule};
use crate::ratings::RatingsCache;
use crate::tracks::TrackChoices;
use crate::watch::WatchState;

use super::library::{insert_library_file_if_absent, insert_match_rule};
use super::queries::{
    insert_episode_ratings_if_absent, insert_rating_if_absent, insert_track_choices_if_absent,
    insert_watch_entry_if_absent, set_meta,
};
use super::{is_busy, now, patiently};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Domain {
    Watch,
    Tracks,
    Library,
    Matches,
    Ratings,
    EpisodeRatings,
}

impl Domain {
    pub(crate) fn meta_key(self) -> &'static str {
        match self {
            Self::Watch => "migrated.watch",
            Self::Tracks => "migrated.tracks",
            Self::Library => "migrated.library",
            Self::Matches => "migrated.matches",
            Self::Ratings => "migrated.ratings",
            Self::EpisodeRatings => "migrated.episode_ratings",
        }
    }

    pub(crate) fn legacy_file(self) -> &'static str {
        match self {
            Self::Watch => WatchState::FILE,
            Self::Tracks => TrackChoices::FILE,
            Self::Library => Library::FILE,
            Self::Matches => MATCHES_FILE,
            Self::Ratings => RatingsCache::FILE,
            Self::EpisodeRatings => EpisodeRatingsCache::FILE,
        }
    }
}

enum LegacyPayload {
    Watch(WatchState),
    Tracks(TrackChoices),
    Library(Library),
    Matches(Vec<MatchRule>),
    Ratings(RatingsCache),
    EpisodeRatings(EpisodeRatingsCache),
}

enum ReadLegacy {
    Missing,
    Parsed(LegacyPayload),
    Corrupt(serde_json::Error),
}

pub(crate) fn is_migrated(conn: &Connection, domain: Domain) -> anyhow::Result<bool> {
    let found: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [domain.meta_key()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Imports a legacy JSON file into `rlex.db` once inside a single transaction.
/// Parse errors mark the domain corrupt and leave the file intact; I/O or
/// SQLite errors roll back without marking so migration retries later.
pub(crate) fn ensure_migrated(
    conn: &mut Connection,
    root: &Path,
    domain: Domain,
) -> anyhow::Result<()> {
    if is_migrated(conn, domain)? {
        return Ok(());
    }
    let path = root.join(domain.legacy_file());
    let loaded = read_and_parse(&path, domain)
        .with_context(|| format!("can't read legacy {} for migration", path.display()))?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    commit_legacy_tx(&tx, &path, domain, loaded)?;
    tx.commit()?;
    Ok(())
}

/// Like [`ensure_migrated`], but runs inside an existing write transaction and
/// returns an error if a legacy file exists yet cannot be read, preventing a
/// write from dropping unmigrated legacy data.
pub(crate) fn ensure_migrated_in_tx(
    tx: &Transaction<'_>,
    root: &Path,
    domain: Domain,
) -> anyhow::Result<()> {
    if is_migrated(tx, domain)? {
        return Ok(());
    }
    let path = root.join(domain.legacy_file());
    let loaded = read_and_parse(&path, domain)
        .with_context(|| format!("can't read legacy {} before saving", path.display()))?;
    commit_legacy_tx(tx, &path, domain, loaded)
}

fn read_and_parse(path: &Path, domain: Domain) -> anyhow::Result<ReadLegacy> {
    let bytes = match patiently(is_busy, || std::fs::read(path)) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(ReadLegacy::Missing),
        Err(err) => return Err(err.into()),
    };
    let parsed = match domain {
        Domain::Watch => serde_json::from_slice(&bytes).map(LegacyPayload::Watch),
        Domain::Tracks => serde_json::from_slice(&bytes).map(LegacyPayload::Tracks),
        Domain::Library => serde_json::from_slice(&bytes).map(LegacyPayload::Library),
        Domain::Matches => serde_json::from_slice(&bytes).map(LegacyPayload::Matches),
        Domain::Ratings => serde_json::from_slice(&bytes).map(LegacyPayload::Ratings),
        Domain::EpisodeRatings => serde_json::from_slice(&bytes).map(LegacyPayload::EpisodeRatings),
    };
    Ok(match parsed {
        Ok(payload) => ReadLegacy::Parsed(payload),
        Err(err) => ReadLegacy::Corrupt(err),
    })
}

fn commit_legacy_tx(
    tx: &Transaction<'_>,
    path: &Path,
    domain: Domain,
    loaded: ReadLegacy,
) -> anyhow::Result<()> {
    if is_migrated(tx, domain)? {
        return Ok(());
    }
    let ts = now();
    let status = match loaded {
        ReadLegacy::Missing => format!("none:{ts}"),
        ReadLegacy::Corrupt(err) => {
            log::warn!(
                "legacy {} is unreadable ({err}); leaving it in place",
                path.display()
            );
            format!("corrupt:{ts}")
        }
        ReadLegacy::Parsed(payload) => {
            import_payload(tx, payload)?;
            format!("imported:{ts}")
        }
    };
    set_meta(tx, domain.meta_key(), &status)?;
    Ok(())
}

fn import_payload(tx: &Transaction<'_>, payload: LegacyPayload) -> anyhow::Result<()> {
    match payload {
        LegacyPayload::Watch(state) => {
            for entry in state.entries.values() {
                insert_watch_entry_if_absent(tx, entry)?;
            }
        }
        LegacyPayload::Tracks(choices) => {
            insert_track_choices_if_absent(tx, &choices)?;
        }
        LegacyPayload::Library(library) => {
            for (position, file) in library.files.iter().enumerate() {
                insert_library_file_if_absent(tx, file, position)?;
            }
            for miss in &library.misses {
                tx.execute(
                    "INSERT OR IGNORE INTO library_misses (miss_key) VALUES (?1)",
                    [miss],
                )?;
            }
            set_meta(tx, "library.matcher_version", &library.matcher.to_string())?;
        }
        LegacyPayload::Matches(rules) => {
            for rule in &rules {
                if rule.folder.to_str().is_some() {
                    insert_match_rule(tx, rule)?;
                }
            }
        }
        LegacyPayload::Ratings(cache) => {
            let ts = now();
            for (imdb_id, cached) in &cache.entries {
                if cached.is_fresh(ts) {
                    insert_rating_if_absent(tx, imdb_id, cached)?;
                }
            }
        }
        LegacyPayload::EpisodeRatings(cache) => {
            let ts = now();
            for (meta_id, cached) in &cache.entries {
                if cached.is_fresh(ts) {
                    insert_episode_ratings_if_absent(tx, meta_id, cached)?;
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn read_legacy_readonly<T: DeserializeOwned + Default>(
    root: &Path,
    domain: Domain,
) -> T {
    let path = root.join(domain.legacy_file());
    match patiently(is_busy, || std::fs::read(&path)) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|err| {
            log::warn!("{} is unreadable ({err})", path.display());
            T::default()
        }),
        Err(err) if err.kind() == ErrorKind::NotFound => T::default(),
        Err(err) => {
            log::warn!("can't read {}: {err}", path.display());
            T::default()
        }
    }
}
