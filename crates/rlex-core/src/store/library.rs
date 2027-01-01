use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::bail;
use rusqlite::{Connection, OptionalExtension as _, Transaction, TransactionBehavior, params};

use crate::library::{
    Library, LocalFile, MATCHER_VERSION, Match, MatchRule, Parsed, Place, Quality,
};
use crate::watch::WatchDelta;

use super::Store;
use super::migrate::{Domain, ensure_migrated_in_tx};
use super::queries::{
    apply_watch_delta_tx, get_meta, set_meta, sql_to_u64, u64_to_sql, usize_to_sql,
};

const LIBRARY_MATCHER_KEY: &str = "library.matcher_version";
const LIBRARY_REVISION_KEY: &str = "library.revision";

pub(crate) fn insert_library_file(
    conn: &Connection,
    file: &LocalFile,
    position: usize,
) -> anyhow::Result<()> {
    write_library_file(conn, file, position, true)
}

pub(crate) fn insert_library_file_if_absent(
    conn: &Connection,
    file: &LocalFile,
    position: usize,
) -> anyhow::Result<()> {
    write_library_file(conn, file, position, false)
}

fn write_library_file(
    conn: &Connection,
    file: &LocalFile,
    position: usize,
    overwrite: bool,
) -> anyhow::Result<()> {
    let Some(path) = file.path.to_str() else {
        return Ok(());
    };
    let parsed_json = serde_json::to_string(&file.parsed)?;
    let quality_json = serde_json::to_string(&file.quality)?;
    let place_json = serde_json::to_string(&file.place)?;
    let matched = file.matched.as_ref();
    let sql = if overwrite {
        "INSERT INTO library_files
            (path, position, size, modified, cluster,
             matched_id, matched_kind, matched_name, matched_poster, matched_background, matched_year,
             parsed_json, quality_json, place_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(path) DO UPDATE SET
            position = excluded.position,
            size = excluded.size,
            modified = excluded.modified,
            cluster = excluded.cluster,
            matched_id = excluded.matched_id,
            matched_kind = excluded.matched_kind,
            matched_name = excluded.matched_name,
            matched_poster = excluded.matched_poster,
            matched_background = excluded.matched_background,
            matched_year = excluded.matched_year,
            parsed_json = excluded.parsed_json,
            quality_json = excluded.quality_json,
            place_json = excluded.place_json"
    } else {
        "INSERT OR IGNORE INTO library_files
            (path, position, size, modified, cluster,
             matched_id, matched_kind, matched_name, matched_poster, matched_background, matched_year,
             parsed_json, quality_json, place_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)"
    };
    let mut stmt = conn.prepare_cached(sql)?;
    stmt.execute(params![
        path,
        usize_to_sql(position),
        u64_to_sql(file.size),
        u64_to_sql(file.modified),
        file.cluster,
        matched.map(|m| m.id.as_str()),
        matched.map(|m| m.kind.as_str()),
        matched.map(|m| m.name.as_str()),
        matched.and_then(|m| m.poster.as_deref()),
        matched.and_then(|m| m.background.as_deref()),
        matched.and_then(|m| m.year.as_deref()),
        parsed_json,
        quality_json,
        place_json,
    ])?;
    Ok(())
}

pub(crate) fn read_library_files(conn: &Connection) -> anyhow::Result<Vec<LocalFile>> {
    let mut stmt = conn.prepare(
        "SELECT path, size, modified, cluster,
                matched_id, matched_kind, matched_name, matched_poster, matched_background, matched_year,
                parsed_json, quality_json, place_json
         FROM library_files
         ORDER BY position ASC, rowid ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            sql_to_u64(row.get(1)?),
            sql_to_u64(row.get(2)?),
            row.get::<_, String>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, Option<String>>(5)?,
            row.get::<_, Option<String>>(6)?,
            row.get::<_, Option<String>>(7)?,
            row.get::<_, Option<String>>(8)?,
            row.get::<_, Option<String>>(9)?,
            row.get::<_, String>(10)?,
            row.get::<_, String>(11)?,
            row.get::<_, String>(12)?,
        ))
    })?;
    let mut files = Vec::new();
    for row in rows {
        let (
            path,
            size,
            modified,
            cluster,
            matched_id,
            matched_kind,
            matched_name,
            matched_poster,
            matched_background,
            matched_year,
            parsed_json,
            quality_json,
            place_json,
        ) = row?;
        let parsed: Parsed = serde_json::from_str(&parsed_json)?;
        let quality: Quality = serde_json::from_str(&quality_json)?;
        let place: Place = serde_json::from_str(&place_json)?;
        let matched = match (matched_id, matched_kind, matched_name) {
            (Some(id), Some(kind), Some(name)) => Some(Match {
                id,
                kind,
                name,
                poster: matched_poster,
                background: matched_background,
                year: matched_year,
            }),
            _ => None,
        };
        files.push(LocalFile {
            path: PathBuf::from(path),
            size,
            modified,
            parsed,
            quality,
            cluster,
            matched,
            place,
            remote: None,
        });
    }
    Ok(files)
}

pub(crate) fn db_lists_video(conn: &Connection, path: &Path) -> anyhow::Result<bool> {
    let Some(path) = path.to_str() else {
        return Ok(false);
    };
    let mut stmt = conn.prepare_cached("SELECT 1 FROM library_files WHERE path = ?1 LIMIT 1")?;
    let found: Option<i64> = stmt.query_row([path], |row| row.get(0)).optional()?;
    Ok(found.is_some())
}

pub(crate) fn insert_match_rule(conn: &Connection, rule: &MatchRule) -> anyhow::Result<()> {
    let Some(folder) = rule.folder.to_str() else {
        bail!(
            "“{}” has characters that can't be saved. Rename it, then try again.",
            rule.folder.display()
        );
    };
    let to = rule.to.as_ref();
    let mut stmt = conn.prepare_cached(
        "INSERT INTO match_rules
            (folder, name, to_id, to_kind, to_name, to_poster, to_background, to_year, season, part, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
    )?;
    stmt.execute(params![
        folder,
        rule.name,
        to.map(|m| m.id.as_str()),
        to.map(|m| m.kind.as_str()),
        to.map(|m| m.name.as_str()),
        to.and_then(|m| m.poster.as_deref()),
        to.and_then(|m| m.background.as_deref()),
        to.and_then(|m| m.year.as_deref()),
        rule.season.map(i64::from),
        i64::from(rule.part),
        u64_to_sql(rule.at),
    ])?;
    Ok(())
}

pub(crate) fn read_match_rules(conn: &Connection) -> anyhow::Result<Vec<MatchRule>> {
    let mut stmt = conn.prepare(
        "SELECT folder, name, to_id, to_kind, to_name, to_poster, to_background, to_year,
                season, part, at
         FROM match_rules
         ORDER BY id ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        let to = match (
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Option<String>>(4)?,
        ) {
            (Some(id), Some(kind), Some(name)) => Some(Match {
                id,
                kind,
                name,
                poster: row.get(5)?,
                background: row.get(6)?,
                year: row.get(7)?,
            }),
            _ => None,
        };
        let season = row
            .get::<_, Option<i64>>(8)?
            .and_then(|n| u32::try_from(n).ok());
        Ok(MatchRule {
            folder: PathBuf::from(row.get::<_, String>(0)?),
            name: row.get(1)?,
            to,
            season,
            part: row.get::<_, i64>(9)? != 0,
            at: sql_to_u64(row.get(10)?),
        })
    })?;
    let mut rules = Vec::new();
    for row in rows {
        rules.push(row?);
    }
    Ok(rules)
}

pub(crate) fn read_library_misses(conn: &Connection) -> anyhow::Result<HashSet<String>> {
    let mut stmt = conn.prepare("SELECT miss_key FROM library_misses")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut misses = HashSet::new();
    for row in rows {
        misses.insert(row?);
    }
    Ok(misses)
}

fn sync_library_files(tx: &Transaction<'_>, files: &[LocalFile]) -> anyhow::Result<()> {
    let keep: HashSet<&str> = files.iter().filter_map(|f| f.path.to_str()).collect();
    let existing: Vec<String> = {
        let mut stmt = tx.prepare("SELECT path FROM library_files")?;
        stmt.query_map([], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?
    };
    {
        let mut del = tx.prepare_cached("DELETE FROM library_files WHERE path = ?1")?;
        for path in existing {
            if !keep.contains(path.as_str()) {
                del.execute([path])?;
            }
        }
    }
    for (position, file) in files.iter().enumerate() {
        insert_library_file(tx, file, position)?;
    }
    Ok(())
}

fn sync_library_misses(tx: &Transaction<'_>, misses: &HashSet<String>) -> anyhow::Result<()> {
    tx.execute("DELETE FROM library_misses", [])?;
    let mut stmt = tx.prepare_cached("INSERT INTO library_misses (miss_key) VALUES (?1)")?;
    for miss in misses {
        stmt.execute([miss])?;
    }
    Ok(())
}

fn bump_library_revision(tx: &Transaction<'_>) -> anyhow::Result<()> {
    let next = get_meta(tx, LIBRARY_REVISION_KEY)?
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        + 1;
    set_meta(tx, LIBRARY_REVISION_KEY, &next.to_string())
}

impl Store {
    pub(crate) fn load_library(&self) -> (Library, bool) {
        let mut library = self
            .load_domain(Domain::Library, |conn| {
                let files = read_library_files(conn)?;
                let misses = read_library_misses(conn)?;
                let matcher = get_meta(conn, LIBRARY_MATCHER_KEY)?
                    .and_then(|v| v.parse::<u32>().ok())
                    .unwrap_or(MATCHER_VERSION);
                Ok(Library {
                    files,
                    shared: Vec::new(),
                    misses,
                    matcher,
                    rules: Vec::new(),
                })
            })
            .unwrap_or_default();
        library.upgrade_matcher();
        let (rules, rules_loaded) = match self.load_match_rules() {
            Ok(rules) => (rules, true),
            Err(_) => (Vec::new(), false),
        };
        library.rules = rules;
        (library, rules_loaded)
    }

    pub(crate) fn load_match_rules(&self) -> anyhow::Result<Vec<MatchRule>> {
        self.load_domain(Domain::Matches, read_match_rules)
    }

    pub(crate) fn save_library_scan(
        &self,
        library: &Library,
        watch_delta: &WatchDelta,
    ) -> anyhow::Result<()> {
        if self.is_read_only() {
            return Ok(());
        }
        let root = self.root().to_owned();
        self.with_rw_db(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            ensure_migrated_in_tx(&tx, &root, Domain::Library)?;
            sync_library_files(&tx, &library.files)?;
            sync_library_misses(&tx, &library.misses)?;
            set_meta(&tx, LIBRARY_MATCHER_KEY, &library.matcher.to_string())?;
            bump_library_revision(&tx)?;
            apply_watch_delta_tx(&tx, watch_delta)?;
            tx.commit()?;
            self.library_changes.send_replace(rand::random());
            Ok(())
        })
    }

    /// Commits a manual match rule change (or episode line-up) across
    /// `match_rules`, `library_files`, `library_misses`, and `watch_entries`
    /// in a single atomic SQLite transaction.
    pub(crate) fn commit_match_change(
        &self,
        rules: Option<&[MatchRule]>,
        updated_files: &[(usize, LocalFile)],
        base_files: &[LocalFile],
        force_full_file_sync: bool,
        misses: Option<&HashSet<String>>,
        watch_delta: &WatchDelta,
    ) -> anyhow::Result<()> {
        if let Some(rules) = rules
            && let Some(rule) = rules.iter().find(|r| r.folder.to_str().is_none())
        {
            bail!(
                "“{}” has characters that can't be saved. Rename it, then try again.",
                rule.folder.display()
            );
        }
        if self.is_read_only() {
            return Ok(());
        }
        let root = self.root().to_owned();
        self.with_rw_db(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            ensure_migrated_in_tx(&tx, &root, Domain::Library)?;
            if let Some(rules) = rules {
                ensure_migrated_in_tx(&tx, &root, Domain::Matches)?;
                tx.execute("DELETE FROM match_rules", [])?;
                for rule in rules {
                    insert_match_rule(&tx, rule)?;
                }
            }
            let db_count: i64 =
                tx.query_row("SELECT COUNT(*) FROM library_files", [], |row| row.get(0))?;
            let saveable_count = base_files
                .iter()
                .filter(|f| f.path.to_str().is_some())
                .count();
            if !force_full_file_sync && usize::try_from(db_count).ok() == Some(saveable_count) {
                for (position, file) in updated_files {
                    insert_library_file(&tx, file, *position)?;
                }
            } else {
                let mut merged = base_files.to_vec();
                for (idx, file) in updated_files {
                    if let Some(slot) = merged.get_mut(*idx) {
                        *slot = file.clone();
                    }
                }
                sync_library_files(&tx, &merged)?;
            }
            if let Some(misses) = misses {
                sync_library_misses(&tx, misses)?;
            }
            apply_watch_delta_tx(&tx, watch_delta)?;
            tx.commit()?;
            self.library_changes.send_replace(rand::random());
            Ok(())
        })
    }
}
