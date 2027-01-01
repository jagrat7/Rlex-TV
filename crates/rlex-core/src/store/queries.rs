use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension as _, Transaction, TransactionBehavior, params};

use crate::episode_ratings::{CachedEpisodeRatings, EpisodeRatings, EpisodeRatingsCache};
use crate::ratings::{CachedRatings, Ratings, RatingsCache, TTL_SECS};
use crate::tracks::{Subtitles, TrackChoices, TrackKind, Wanted};
use crate::watch::{WatchDelta, WatchEntry, WatchState};

use super::migrate::{Domain, ensure_migrated, is_migrated, read_legacy_readonly};
use super::{RoDb, Store, now};

pub(crate) fn u64_to_sql(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

pub(crate) fn sql_to_u64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

pub(crate) fn usize_to_sql(v: usize) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn sql_to_usize(v: i64) -> usize {
    usize::try_from(v).unwrap_or(0)
}

pub(crate) fn set_meta(conn: &Connection, key: &str, value: &str) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub(crate) fn get_meta(conn: &Connection, key: &str) -> anyhow::Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
            row.get(0)
        })
        .optional()?)
}

pub(crate) fn insert_watch_entry(conn: &Connection, entry: &WatchEntry) -> anyhow::Result<()> {
    write_watch_entry(conn, entry, true)
}

pub(crate) fn insert_watch_entry_if_absent(
    conn: &Connection,
    entry: &WatchEntry,
) -> anyhow::Result<()> {
    write_watch_entry(conn, entry, false)
}

fn write_watch_entry(conn: &Connection, entry: &WatchEntry, overwrite: bool) -> anyhow::Result<()> {
    let sql = if overwrite {
        "INSERT INTO watch_entries
            (video_id, meta_id, kind, name, poster, episode_label, position, duration, watched, updated)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(video_id) DO UPDATE SET
            meta_id = excluded.meta_id,
            kind = excluded.kind,
            name = excluded.name,
            poster = excluded.poster,
            episode_label = excluded.episode_label,
            position = excluded.position,
            duration = excluded.duration,
            watched = excluded.watched,
            updated = excluded.updated"
    } else {
        "INSERT OR IGNORE INTO watch_entries
            (video_id, meta_id, kind, name, poster, episode_label, position, duration, watched, updated)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"
    };
    let mut stmt = conn.prepare_cached(sql)?;
    stmt.execute(params![
        entry.video_id,
        entry.meta_id,
        entry.kind,
        entry.name,
        entry.poster,
        entry.episode_label,
        entry.position,
        entry.duration,
        i64::from(entry.watched),
        u64_to_sql(entry.updated),
    ])?;
    Ok(())
}

pub(crate) fn apply_watch_delta_tx(tx: &Transaction<'_>, delta: &WatchDelta) -> anyhow::Result<()> {
    if !delta.deleted.is_empty() {
        let mut del = tx.prepare_cached("DELETE FROM watch_entries WHERE video_id = ?1")?;
        for video_id in &delta.deleted {
            del.execute([video_id])?;
        }
    }
    for entry in &delta.upserted {
        insert_watch_entry(tx, entry)?;
    }
    Ok(())
}

pub(crate) fn read_watch_entries(conn: &Connection) -> anyhow::Result<WatchState> {
    let mut stmt = conn.prepare(
        "SELECT video_id, meta_id, kind, name, poster, episode_label,
                position, duration, watched, updated
         FROM watch_entries",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(WatchEntry {
            video_id: row.get(0)?,
            meta_id: row.get(1)?,
            kind: row.get(2)?,
            name: row.get(3)?,
            poster: row.get(4)?,
            episode_label: row.get(5)?,
            position: row.get(6)?,
            duration: row.get(7)?,
            watched: row.get::<_, i64>(8)? != 0,
            updated: sql_to_u64(row.get(9)?),
        })
    })?;
    let mut entries = HashMap::new();
    for row in rows {
        let entry = row?;
        entries.insert(entry.video_id.clone(), entry);
    }
    Ok(WatchState { entries })
}

pub(crate) fn insert_track_choices_if_absent(
    conn: &Connection,
    choices: &TrackChoices,
) -> anyhow::Result<()> {
    if let Some(audio) = &choices.audio {
        write_track_row(conn, "audio", "on", Some(audio), false)?;
    }
    if let Some(sub) = &choices.subtitles {
        match sub {
            Subtitles::Off => write_track_row(conn, "sub", "off", None, false)?,
            Subtitles::On(wanted) => write_track_row(conn, "sub", "on", Some(wanted), false)?,
        }
    }
    Ok(())
}

fn write_track_row(
    conn: &Connection,
    kind: &str,
    mode: &str,
    wanted: Option<&Wanted>,
    overwrite: bool,
) -> anyhow::Result<()> {
    let sql = if overwrite {
        "INSERT INTO track_choices (kind, mode, lang, title, forced, place)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(kind) DO UPDATE SET
            mode = excluded.mode,
            lang = excluded.lang,
            title = excluded.title,
            forced = excluded.forced,
            place = excluded.place"
    } else {
        "INSERT OR IGNORE INTO track_choices (kind, mode, lang, title, forced, place)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)"
    };
    let mut stmt = conn.prepare_cached(sql)?;
    stmt.execute(params![
        kind,
        mode,
        wanted.and_then(Wanted::lang),
        wanted.and_then(Wanted::title),
        i64::from(wanted.is_some_and(Wanted::forced)),
        usize_to_sql(wanted.map_or(0, Wanted::place)),
    ])?;
    Ok(())
}

pub(crate) fn read_track_choices(conn: &Connection) -> anyhow::Result<TrackChoices> {
    let mut stmt =
        conn.prepare("SELECT kind, mode, lang, title, forced, place FROM track_choices")?;
    let mut choices = TrackChoices::default();
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, i64>(4)? != 0,
            sql_to_usize(row.get(5)?),
        ))
    })?;
    for row in rows {
        let (kind, mode, lang, title, forced, place) = row?;
        match (kind.as_str(), mode.as_str()) {
            ("audio", "on") => {
                choices.audio = Some(Wanted::from_parts(lang, title, forced, place));
            }
            ("sub", "off") => choices.subtitles = Some(Subtitles::Off),
            ("sub", "on") => {
                choices.subtitles = Some(Subtitles::On(Wanted::from_parts(
                    lang, title, forced, place,
                )));
            }
            _ => {}
        }
    }
    Ok(choices)
}

pub(crate) fn insert_rating_entry(
    conn: &Connection,
    imdb_id: &str,
    cached: &CachedRatings,
) -> anyhow::Result<()> {
    write_rating_entry(conn, imdb_id, cached, true)
}

pub(crate) fn insert_rating_if_absent(
    conn: &Connection,
    imdb_id: &str,
    cached: &CachedRatings,
) -> anyhow::Result<()> {
    write_rating_entry(conn, imdb_id, cached, false)
}

fn write_rating_entry(
    conn: &Connection,
    imdb_id: &str,
    cached: &CachedRatings,
    overwrite: bool,
) -> anyhow::Result<()> {
    let sql = if overwrite {
        "INSERT INTO ratings_cache
            (imdb_id, fetched_at, imdb, imdb_votes, rotten_tomatoes, metacritic)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(imdb_id) DO UPDATE SET
            fetched_at = excluded.fetched_at,
            imdb = excluded.imdb,
            imdb_votes = excluded.imdb_votes,
            rotten_tomatoes = excluded.rotten_tomatoes,
            metacritic = excluded.metacritic"
    } else {
        "INSERT OR IGNORE INTO ratings_cache
            (imdb_id, fetched_at, imdb, imdb_votes, rotten_tomatoes, metacritic)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)"
    };
    let mut stmt = conn.prepare_cached(sql)?;
    stmt.execute(params![
        imdb_id,
        u64_to_sql(cached.fetched_at),
        cached.ratings.imdb,
        cached.ratings.imdb_votes,
        cached.ratings.rotten_tomatoes.map(i64::from),
        cached.ratings.metacritic.map(i64::from),
    ])?;
    Ok(())
}

pub(crate) fn read_ratings_cache(
    conn: &Connection,
    current_time: u64,
) -> anyhow::Result<RatingsCache> {
    let mut stmt = conn.prepare(
        "SELECT imdb_id, fetched_at, imdb, imdb_votes, rotten_tomatoes, metacritic
         FROM ratings_cache",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            CachedRatings {
                fetched_at: sql_to_u64(row.get(1)?),
                ratings: Ratings {
                    imdb: row.get(2)?,
                    imdb_votes: row.get(3)?,
                    rotten_tomatoes: row
                        .get::<_, Option<i64>>(4)?
                        .and_then(|n| u8::try_from(n).ok()),
                    metacritic: row
                        .get::<_, Option<i64>>(5)?
                        .and_then(|n| u8::try_from(n).ok()),
                },
            },
        ))
    })?;
    let mut entries = HashMap::new();
    for row in rows {
        let (id, cached) = row?;
        if cached.is_fresh(current_time) {
            entries.insert(id, cached);
        }
    }
    Ok(RatingsCache { entries })
}

pub(crate) fn insert_episode_ratings_entry(
    conn: &Connection,
    meta_id: &str,
    cached: &CachedEpisodeRatings,
) -> anyhow::Result<()> {
    conn.prepare_cached(
        "INSERT INTO episode_ratings_series (meta_id, source, fetched_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(meta_id) DO UPDATE SET
            source = excluded.source,
            fetched_at = excluded.fetched_at",
    )?
    .execute(params![
        meta_id,
        cached.ratings.source,
        u64_to_sql(cached.fetched_at),
    ])?;
    conn.prepare_cached("DELETE FROM episode_ratings WHERE meta_id = ?1")?
        .execute([meta_id])?;
    let mut stmt = conn.prepare_cached(
        "INSERT INTO episode_ratings (meta_id, video_id, score) VALUES (?1, ?2, ?3)",
    )?;
    for (video_id, &score) in &cached.ratings.scores {
        stmt.execute(params![meta_id, video_id, f64::from(score)])?;
    }
    Ok(())
}

pub(crate) fn insert_episode_ratings_if_absent(
    conn: &Connection,
    meta_id: &str,
    cached: &CachedEpisodeRatings,
) -> anyhow::Result<()> {
    let inserted = conn
        .prepare_cached(
            "INSERT OR IGNORE INTO episode_ratings_series (meta_id, source, fetched_at)
             VALUES (?1, ?2, ?3)",
        )?
        .execute(params![
            meta_id,
            cached.ratings.source,
            u64_to_sql(cached.fetched_at),
        ])?;
    if inserted == 0 {
        return Ok(());
    }
    let mut stmt = conn.prepare_cached(
        "INSERT OR IGNORE INTO episode_ratings (meta_id, video_id, score) VALUES (?1, ?2, ?3)",
    )?;
    for (video_id, &score) in &cached.ratings.scores {
        stmt.execute(params![meta_id, video_id, f64::from(score)])?;
    }
    Ok(())
}

pub(crate) fn read_episode_ratings_cache(
    conn: &Connection,
    current_time: u64,
) -> anyhow::Result<EpisodeRatingsCache> {
    let mut entries = HashMap::new();
    {
        let mut stmt =
            conn.prepare("SELECT meta_id, source, fetched_at FROM episode_ratings_series")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                sql_to_u64(row.get(2)?),
            ))
        })?;
        for row in rows {
            let (meta_id, source, fetched_at) = row?;
            let cached = CachedEpisodeRatings {
                fetched_at,
                ratings: EpisodeRatings {
                    source,
                    scores: HashMap::new(),
                },
            };
            if cached.is_fresh(current_time) {
                entries.insert(meta_id, cached);
            }
        }
    }
    if !entries.is_empty() {
        let mut stmt = conn.prepare("SELECT meta_id, video_id, score FROM episode_ratings")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, f64>(2)? as f32,
            ))
        })?;
        for row in rows {
            let (meta_id, video_id, score) = row?;
            if let Some(entry) = entries.get_mut(&meta_id) {
                entry.ratings.scores.insert(video_id, score);
            }
        }
    }
    Ok(EpisodeRatingsCache { entries })
}

impl Store {
    pub(crate) fn load_watch(&self) -> WatchState {
        self.load_domain(Domain::Watch, read_watch_entries)
            .unwrap_or_default()
    }

    pub(crate) fn upsert_watch_entry(&self, entry: &WatchEntry) -> anyhow::Result<()> {
        if self.is_read_only() {
            return Ok(());
        }
        self.with_rw_db(|conn| insert_watch_entry(conn, entry))
    }

    pub(crate) fn apply_watch_delta(&self, delta: &WatchDelta) -> anyhow::Result<()> {
        if self.is_read_only() || delta.is_empty() {
            return Ok(());
        }
        self.with_rw_db(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            apply_watch_delta_tx(&tx, delta)?;
            tx.commit()?;
            Ok(())
        })
    }

    pub(crate) fn load_tracks(&self) -> TrackChoices {
        self.load_domain(Domain::Tracks, read_track_choices)
            .unwrap_or_default()
    }

    pub(crate) fn upsert_track_choice(
        &self,
        kind: TrackKind,
        choices: &TrackChoices,
    ) -> anyhow::Result<()> {
        if self.is_read_only() {
            return Ok(());
        }
        self.with_rw_db(|conn| match kind {
            TrackKind::Audio => {
                if let Some(wanted) = &choices.audio {
                    write_track_row(conn, "audio", "on", Some(wanted), true)?;
                }
                Ok(())
            }
            TrackKind::Sub => {
                if let Some(sub) = &choices.subtitles {
                    match sub {
                        Subtitles::Off => write_track_row(conn, "sub", "off", None, true)?,
                        Subtitles::On(wanted) => {
                            write_track_row(conn, "sub", "on", Some(wanted), true)?;
                        }
                    }
                }
                Ok(())
            }
            TrackKind::Other => Ok(()),
        })
    }

    pub(crate) fn load_ratings(&self) -> RatingsCache {
        let current = now();
        let mut cache = self
            .load_domain(Domain::Ratings, |conn| read_ratings_cache(conn, current))
            .unwrap_or_default();
        cache.entries.retain(|_, entry| entry.is_fresh(current));
        if !self.is_read_only() && current >= TTL_SECS {
            let cutoff = u64_to_sql(current - TTL_SECS);
            if let Err(err) = self.with_rw_db(|conn| {
                conn.execute("DELETE FROM ratings_cache WHERE fetched_at <= ?1", [cutoff])?;
                Ok(())
            }) {
                log::warn!("pruning expired ratings: {err:#}");
            }
        }
        cache
    }

    pub(crate) fn upsert_rating(
        &self,
        imdb_id: &str,
        cached: &CachedRatings,
    ) -> anyhow::Result<()> {
        if self.is_read_only() {
            return Ok(());
        }
        self.with_rw_db(|conn| insert_rating_entry(conn, imdb_id, cached))
    }

    pub(crate) fn save_ratings_cache(&self, cache: &RatingsCache) -> anyhow::Result<()> {
        if self.is_read_only() {
            return Ok(());
        }
        self.with_rw_db(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute("DELETE FROM ratings_cache", [])?;
            for (imdb_id, cached) in &cache.entries {
                insert_rating_entry(&tx, imdb_id, cached)?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub(crate) fn load_episode_ratings(&self) -> EpisodeRatingsCache {
        let current = now();
        let mut cache = self
            .load_domain(Domain::EpisodeRatings, |conn| {
                read_episode_ratings_cache(conn, current)
            })
            .unwrap_or_default();
        cache.entries.retain(|_, entry| entry.is_fresh(current));
        if !self.is_read_only() && current >= TTL_SECS {
            let cutoff = u64_to_sql(current - TTL_SECS);
            if let Err(err) = self.with_rw_db(|conn| {
                conn.execute(
                    "DELETE FROM episode_ratings_series WHERE fetched_at <= ?1",
                    [cutoff],
                )?;
                Ok(())
            }) {
                log::warn!("pruning expired episode ratings: {err:#}");
            }
        }
        cache
    }

    pub(crate) fn upsert_episode_ratings(
        &self,
        meta_id: &str,
        cached: &CachedEpisodeRatings,
    ) -> anyhow::Result<()> {
        if self.is_read_only() {
            return Ok(());
        }
        self.with_rw_db(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            insert_episode_ratings_entry(&tx, meta_id, cached)?;
            tx.commit()?;
            Ok(())
        })
    }

    pub(crate) fn save_episode_ratings_cache(
        &self,
        cache: &EpisodeRatingsCache,
    ) -> anyhow::Result<()> {
        if self.is_read_only() {
            return Ok(());
        }
        self.with_rw_db(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute("DELETE FROM episode_ratings_series", [])?;
            for (meta_id, cached) in &cache.entries {
                insert_episode_ratings_entry(&tx, meta_id, cached)?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub(crate) fn invalidate_ratings_for_key_change(&self) -> anyhow::Result<()> {
        if self.is_read_only() {
            return Ok(());
        }
        self.with_rw_db(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "DELETE FROM ratings_cache WHERE rotten_tomatoes IS NULL OR metacritic IS NULL",
                [],
            )?;
            tx.execute("DELETE FROM episode_ratings_series", [])?;
            tx.commit()?;
            Ok(())
        })
    }

    pub(crate) fn load_domain<T>(
        &self,
        domain: Domain,
        mut read: impl FnMut(&Connection) -> anyhow::Result<T>,
    ) -> anyhow::Result<T>
    where
        T: serde::de::DeserializeOwned + Default,
    {
        if self.is_read_only() {
            let result = self.with_ro_db(|db| match db {
                RoDb::Ready(conn) if is_migrated(conn, domain)? => read(conn),
                RoDb::Ready(_) | RoDb::Missing => Ok(read_legacy_readonly(self.root(), domain)),
                RoDb::Unusable => Ok(T::default()),
            });
            if let Err(err) = &result {
                log::warn!(
                    "can't load {:?} read-only from {}: {err:#}",
                    domain,
                    self.db_path().display()
                );
            }
            return result;
        }
        let result = self.with_rw_db(|conn| {
            ensure_migrated(conn, self.root(), domain)?;
            read(conn)
        });
        if let Err(err) = &result {
            log::warn!(
                "can't load {:?} from {}: {err:#}",
                domain,
                self.db_path().display()
            );
        }
        result
    }
}
