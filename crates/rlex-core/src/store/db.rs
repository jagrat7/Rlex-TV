use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};
use rusqlite::{Connection, ErrorCode, OpenFlags, TransactionBehavior};

use super::{is_busy, now, patiently};

pub(crate) const DB_FILE: &str = "rlex.db";
pub(crate) const SCHEMA_VERSION: i32 = 1;

const SCHEMA_V1: &str = "
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS watch_entries (
    video_id      TEXT PRIMARY KEY NOT NULL,
    meta_id       TEXT NOT NULL,
    kind          TEXT NOT NULL,
    name          TEXT NOT NULL,
    poster        TEXT,
    episode_label TEXT,
    position      REAL NOT NULL,
    duration      REAL NOT NULL,
    watched       INTEGER NOT NULL,
    updated       INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_watch_entries_meta_updated
    ON watch_entries (meta_id, updated DESC);

CREATE TABLE IF NOT EXISTS track_choices (
    kind   TEXT PRIMARY KEY NOT NULL,
    mode   TEXT NOT NULL,
    lang   TEXT,
    title  TEXT,
    forced INTEGER NOT NULL DEFAULT 0,
    place  INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE TABLE IF NOT EXISTS library_files (
    path               TEXT PRIMARY KEY NOT NULL,
    position           INTEGER NOT NULL DEFAULT 0,
    size               INTEGER NOT NULL,
    modified           INTEGER NOT NULL,
    cluster            TEXT NOT NULL,
    matched_id         TEXT,
    matched_kind       TEXT,
    matched_name       TEXT,
    matched_poster     TEXT,
    matched_background TEXT,
    matched_year       TEXT,
    parsed_json        TEXT NOT NULL,
    quality_json       TEXT NOT NULL,
    place_json         TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_library_files_matched_id
    ON library_files (matched_id);

CREATE TABLE IF NOT EXISTS library_misses (
    miss_key TEXT PRIMARY KEY NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS match_rules (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    folder        TEXT NOT NULL,
    name          TEXT NOT NULL,
    to_id         TEXT,
    to_kind       TEXT,
    to_name       TEXT,
    to_poster     TEXT,
    to_background TEXT,
    to_year       TEXT,
    season        INTEGER,
    part          INTEGER NOT NULL DEFAULT 0,
    at            INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_match_rules_name
    ON match_rules (name);

CREATE TABLE IF NOT EXISTS ratings_cache (
    imdb_id         TEXT PRIMARY KEY NOT NULL,
    fetched_at      INTEGER NOT NULL,
    imdb            TEXT,
    imdb_votes      TEXT,
    rotten_tomatoes INTEGER,
    metacritic      INTEGER
) STRICT;

CREATE TABLE IF NOT EXISTS episode_ratings_series (
    meta_id    TEXT PRIMARY KEY NOT NULL,
    source     TEXT NOT NULL,
    fetched_at INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS episode_ratings (
    meta_id  TEXT NOT NULL REFERENCES episode_ratings_series(meta_id) ON DELETE CASCADE,
    video_id TEXT NOT NULL,
    score    REAL NOT NULL,
    PRIMARY KEY (meta_id, video_id)
) STRICT;
";

pub(crate) struct PreviewConnection {
    pub(crate) conn: Connection,
    _snapshot: Option<tempfile::TempDir>,
}

pub(crate) enum RoOpen {
    Missing,
    Ready(PreviewConnection),
    Unusable,
}

pub(crate) fn open_rw_recovering(path: &Path) -> anyhow::Result<Connection> {
    match open_rw(path) {
        Ok(conn) => Ok(conn),
        Err(err) if is_corrupt(&err) => {
            backup_corrupt(path)?;
            open_rw(path)
        }
        Err(err) => Err(err),
    }
}

pub(crate) fn open_rw(path: &Path) -> anyhow::Result<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("can't create {}", parent.display()))?;
    }
    let existed = path.exists();
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut conn = Connection::open_with_flags(path, flags)
        .with_context(|| format!("can't open {}", path.display()))?;
    if !existed {
        restrict_permissions(path);
    }
    configure_rw(&conn)?;
    migrate_schema(&mut conn)?;
    Ok(conn)
}

/// Opens `rlex.db` read-only for the LAN server alongside a live writer.
pub(crate) fn open_ro_live(path: &Path) -> anyhow::Result<Option<Connection>> {
    if !path.exists() {
        return Ok(None);
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)
        .with_context(|| format!("can't open {} read-only", path.display()))?;
    configure_ro(&conn)?;
    if !validate_ro_version(&conn, path)? {
        return Ok(None);
    }
    Ok(Some(conn))
}

/// Opens `rlex.db` for headless previews without creating `-wal` or `-shm`
/// sidecars in the user's profile directory.
pub(crate) fn open_ro_preview(path: &Path) -> RoOpen {
    if !path.exists() {
        return RoOpen::Missing;
    }
    let wal = append_suffix(path, "-wal");
    let result = if !wal.exists() {
        open_immutable(path).map(|conn| {
            conn.map(|conn| PreviewConnection {
                conn,
                _snapshot: None,
            })
        })
    } else {
        open_snapshot_copy(path, &wal)
    };
    match result {
        Ok(Some(preview)) => RoOpen::Ready(preview),
        Ok(None) => RoOpen::Unusable,
        Err(err) => {
            log::warn!("can't open {} read-only: {err:#}", path.display());
            RoOpen::Unusable
        }
    }
}

fn open_immutable(path: &Path) -> anyhow::Result<Option<Connection>> {
    let uri = sqlite_file_uri(path, "mode=ro&immutable=1")?;
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(uri, flags)
        .with_context(|| format!("can't open {} immutable", path.display()))?;
    configure_ro(&conn)?;
    if !validate_ro_version(&conn, path)? {
        return Ok(None);
    }
    Ok(Some(conn))
}

fn open_snapshot_copy(path: &Path, wal: &Path) -> anyhow::Result<Option<PreviewConnection>> {
    let dir = tempfile::tempdir()?;
    let copy = dir.path().join(DB_FILE);
    std::fs::copy(path, &copy)?;
    if wal.exists() {
        let wal_copy = append_suffix(&copy, "-wal");
        if let Err(err) = std::fs::copy(wal, &wal_copy)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            return Err(err.into());
        }
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(&copy, flags)?;
    configure_ro(&conn)?;
    if !validate_ro_version(&conn, path)? {
        return Ok(None);
    }
    Ok(Some(PreviewConnection {
        conn,
        _snapshot: Some(dir),
    }))
}

fn sqlite_file_uri(path: &Path, query: &str) -> anyhow::Result<String> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut url = url::Url::from_file_path(&abs)
        .map_err(|()| anyhow::anyhow!("can't form SQLite URI for {}", abs.display()))?;
    url.set_query(Some(query));
    Ok(url.into())
}

#[cfg(test)]
pub(crate) fn open_memory() -> anyhow::Result<Connection> {
    let mut conn = Connection::open_in_memory()?;
    configure_rw(&conn)?;
    migrate_schema(&mut conn)?;
    Ok(conn)
}

fn configure_rw(conn: &Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )?;
    Ok(())
}

fn configure_ro(conn: &Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "PRAGMA query_only = ON;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )?;
    Ok(())
}

fn validate_ro_version(conn: &Connection, path: &Path) -> anyhow::Result<bool> {
    let version: i32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version == 0 {
        return Ok(false);
    }
    if version > SCHEMA_VERSION {
        log::warn!(
            "{} uses schema version {version}, newer than supported ({SCHEMA_VERSION})",
            path.display()
        );
        return Ok(false);
    }
    Ok(true)
}

fn migrate_schema(conn: &mut Connection) -> anyhow::Result<()> {
    let version: i32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version > SCHEMA_VERSION {
        bail!(
            "rlex.db schema version {version} is newer than this version of Rlex supports ({SCHEMA_VERSION})"
        );
    }
    if version < 1 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: i32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if current < 1 {
            tx.execute_batch(SCHEMA_V1)?;
            tx.pragma_update(None, "user_version", 1)?;
        }
        tx.commit()?;
    }
    Ok(())
}

pub(crate) fn is_corrupt(err: &anyhow::Error) -> bool {
    err.downcast_ref::<rusqlite::Error>()
        .and_then(rusqlite::Error::sqlite_error_code)
        .is_some_and(|code| matches!(code, ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt))
}

pub(crate) fn backup_corrupt(path: &Path) -> anyhow::Result<()> {
    let stamp = now();
    let backup = path.with_added_extension(format!("broken-{stamp}"));
    patiently(is_busy, || std::fs::rename(path, &backup))
        .with_context(|| format!("can't move corrupt {} aside", path.display()))?;
    log::warn!(
        "{} is unreadable; keeping it as {} and starting fresh",
        path.display(),
        backup.display()
    );
    for suffix in ["-wal", "-shm"] {
        let sidecar = append_suffix(path, suffix);
        if sidecar.exists() {
            let sidecar_backup = append_suffix(&backup, suffix);
            patiently(is_busy, || std::fs::rename(&sidecar, &sidecar_backup)).ok();
        }
    }
    Ok(())
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    os.into()
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).ok();
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) {}
