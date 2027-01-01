use std::collections::HashSet;
use std::path::Path;

use rusqlite::{Connection, TransactionBehavior};

use crate::episode_ratings::EpisodeRatingsCache;
use crate::library::{LocalFile, MatchRule};
use crate::ratings::RatingsCache;
use crate::tracks::TrackChoices;
use crate::watch::WatchState;

use super::db::{backup_corrupt, open_rw};
use super::library::{
    insert_library_file, insert_match_rule, read_library_files, read_library_misses,
    read_match_rules,
};
use super::migrate::Domain;
use super::now;
use super::queries::{
    insert_episode_ratings_entry, insert_rating_entry, insert_track_choices_if_absent,
    insert_watch_entry, read_episode_ratings_cache, read_ratings_cache, read_track_choices,
    read_watch_entries, set_meta,
};

#[derive(Default)]
struct Salvaged {
    meta: Vec<(String, String)>,
    salvaged_domains: Vec<Domain>,
    watch: WatchState,
    tracks: TrackChoices,
    library_files: Vec<LocalFile>,
    library_misses: HashSet<String>,
    match_rules: Vec<MatchRule>,
    ratings: RatingsCache,
    episode_ratings: EpisodeRatingsCache,
}

fn read_all_meta(conn: &Connection) -> anyhow::Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare("SELECT key, value FROM meta")?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut meta = Vec::new();
    for row in rows {
        meta.push(row?);
    }
    Ok(meta)
}

fn salvage_from(conn: &Connection) -> Salvaged {
    let ts = now();
    let meta = read_all_meta(conn).unwrap_or_default();
    let mut salvaged_domains = Vec::new();
    let watch = match read_watch_entries(conn) {
        Ok(val) => {
            salvaged_domains.push(Domain::Watch);
            val
        }
        Err(_) => WatchState::default(),
    };
    let tracks = match read_track_choices(conn) {
        Ok(val) => {
            salvaged_domains.push(Domain::Tracks);
            val
        }
        Err(_) => TrackChoices::default(),
    };
    let library_files = match read_library_files(conn) {
        Ok(val) => {
            salvaged_domains.push(Domain::Library);
            val
        }
        Err(_) => Vec::new(),
    };
    let library_misses = read_library_misses(conn).unwrap_or_default();
    let match_rules = match read_match_rules(conn) {
        Ok(val) => {
            salvaged_domains.push(Domain::Matches);
            val
        }
        Err(_) => Vec::new(),
    };
    let ratings = match read_ratings_cache(conn, ts) {
        Ok(val) => {
            salvaged_domains.push(Domain::Ratings);
            val
        }
        Err(_) => RatingsCache::default(),
    };
    let episode_ratings = match read_episode_ratings_cache(conn, ts) {
        Ok(val) => {
            salvaged_domains.push(Domain::EpisodeRatings);
            val
        }
        Err(_) => EpisodeRatingsCache::default(),
    };
    Salvaged {
        meta,
        salvaged_domains,
        watch,
        tracks,
        library_files,
        library_misses,
        match_rules,
        ratings,
        episode_ratings,
    }
}

/// Salvages every still-readable table from `corrupt` (if open), moves the
/// damaged database aside, creates a fresh `rlex.db`, and restores the
/// salvaged data inside one transaction.
pub(crate) fn salvage_and_recreate(
    path: &Path,
    corrupt: Option<Connection>,
) -> anyhow::Result<Connection> {
    let salvaged = corrupt.map(|conn| {
        let data = salvage_from(&conn);
        drop(conn);
        data
    });
    backup_corrupt(path)?;
    let mut fresh = open_rw(path)?;
    if let Some(salvaged) = salvaged {
        restore(&mut fresh, salvaged)?;
    }
    Ok(fresh)
}

fn restore(conn: &mut Connection, salvaged: Salvaged) -> anyhow::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for (key, value) in &salvaged.meta {
        set_meta(&tx, key, value)?;
    }
    let ts = now();
    for domain in &salvaged.salvaged_domains {
        tx.execute(
            "INSERT OR IGNORE INTO meta (key, value) VALUES (?1, ?2)",
            rusqlite::params![domain.meta_key(), format!("salvaged:{ts}")],
        )?;
    }
    for entry in salvaged.watch.entries.values() {
        insert_watch_entry(&tx, entry)?;
    }
    insert_track_choices_if_absent(&tx, &salvaged.tracks)?;
    for (position, file) in salvaged.library_files.iter().enumerate() {
        insert_library_file(&tx, file, position)?;
    }
    for miss in &salvaged.library_misses {
        tx.execute(
            "INSERT OR IGNORE INTO library_misses (miss_key) VALUES (?1)",
            [miss],
        )?;
    }
    for rule in &salvaged.match_rules {
        if rule.folder.to_str().is_some() {
            insert_match_rule(&tx, rule)?;
        }
    }
    for (imdb_id, cached) in &salvaged.ratings.entries {
        insert_rating_entry(&tx, imdb_id, cached)?;
    }
    for (meta_id, cached) in &salvaged.episode_ratings.entries {
        insert_episode_ratings_entry(&tx, meta_id, cached)?;
    }
    tx.commit()?;
    Ok(())
}
