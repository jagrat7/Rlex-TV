//! Walking the library folders for video files.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::matching::{normalize, triage};
use super::parse::parse_in_folder;
use super::quality::quality_of_path;
use super::{Library, LocalFile, is_video};

/// Files named like a sample and smaller than this are skipped.
const SAMPLE_MAX_BYTES: u64 = 300 * 1024 * 1024;

/// Walks the folders for video files and triages them. A file reached twice
/// (overlapping folders, symlinks, hardlinks) is listed once. A match from
/// `previous` survives regrouping when it still describes the same kind of title.
pub fn scan(folders: &[PathBuf], previous: &Library) -> Vec<LocalFile> {
    let known: HashMap<&Path, &LocalFile> = previous
        .files
        .iter()
        .map(|f| (f.path.as_path(), f))
        .collect();
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    for folder in folders {
        let walker = walkdir::WalkDir::new(folder)
            .follow_links(true)
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || !e.file_name().to_string_lossy().starts_with('.'));
        for entry in walker.filter_map(Result::ok) {
            let path = entry.path();
            if !entry.file_type().is_file() || !is_video(path) {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if !seen.insert(file_identity(path, &metadata)) {
                continue;
            }
            let size = metadata.len();
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if name.contains("sample") && size < SAMPLE_MAX_BYTES {
                continue;
            }
            let modified = metadata
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            // The scan root may hold unrelated shows, even if it has a custom name.
            let parsed = parse_in_folder(
                path,
                !folders.iter().any(|root| path.parent() == Some(root)),
            );
            let matched = known
                .get(path)
                .filter(|f| f.size == size)
                .and_then(|f| f.matched.clone())
                .filter(|m| m.kind == parsed.kind());
            files.push(LocalFile {
                path: path.to_path_buf(),
                size,
                modified,
                parsed,
                quality: quality_of_path(path),
                cluster: String::new(),
                matched,
                remote: None,
            });
        }
    }
    // A collection subfolder can contain several unrelated anime releases.
    // Trust its alias only when their base names agree across arcs.
    let mut bases = HashMap::new();
    let mut mixed = HashSet::new();
    for file in &files {
        if file.parsed.season.is_some() || file.parsed.episode.is_none() {
            continue;
        }
        let name = file.parsed.alt_title.as_ref().unwrap_or(&file.parsed.title);
        let base = normalize(name.split(" - ").next().unwrap_or(name));
        let folder = file.path.parent().map(Path::to_path_buf);
        if bases.entry(folder.clone()).or_insert_with(|| base.clone()) != &base {
            mixed.insert(folder);
        }
    }
    for file in &mut files {
        if file.parsed.alt_title.is_some()
            && mixed.contains(&file.path.parent().map(Path::to_path_buf))
        {
            file.parsed = parse_in_folder(&file.path, false);
        }
    }
    triage(&mut files);
    files
}

/// The same file however it's reached, hard links included: its inode on Unix, its volume
/// and file ID on Windows, else its real path.
fn file_identity(path: &Path, metadata: &std::fs::Metadata) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = path;
        format!("{}:{}", metadata.dev(), metadata.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        #[cfg(windows)]
        if let Some(id) = rlex_platform::windows_file_id(path) {
            return id;
        }
        std::fs::canonicalize(path)
            .unwrap_or_else(|_| path.to_path_buf())
            .display()
            .to_string()
    }
}
