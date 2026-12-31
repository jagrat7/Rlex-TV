//! Walking the library folders for video files.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::context::{context, folder_has_release_evidence, own_base_title};
use super::matching::{is_in_full, names_more_than, normalize, triage};
use super::parse::{parse_in_folder, split_name};
use super::quality::quality_of_path_in;
use super::{Library, LocalFile, MATCHER_VERSION, is_video};

/// Files named like a sample and smaller than this are skipped.
const SAMPLE_MAX_BYTES: u64 = 300 * 1024 * 1024;

/// Walks the folders for video files and triages them. A file reached twice
/// (overlapping folders, symlinks, hardlinks) is listed once. A match from
/// `previous` survives regrouping when it still describes the same kind of title.
pub fn scan(folders: &[PathBuf], previous: &Library) -> Vec<LocalFile> {
    let mut upgraded;
    let previous = if previous.matcher < MATCHER_VERSION {
        upgraded = previous.clone();
        upgraded.upgrade_matcher();
        &upgraded
    } else {
        previous
    };
    let known: HashMap<&Path, &LocalFile> = previous
        .files
        .iter()
        .map(|f| (f.path.as_path(), f))
        .collect();
    let mut files = Vec::new();
    let mut show_folders = Vec::new();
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
            let mut parsed = parse_in_folder(
                path,
                !folders.iter().any(|root| path.parent() == Some(root)),
            );
            let context = context(path, folder);
            parsed.season = parsed.season.or(context.season);
            if context.extras && parsed.extra.is_none() && parsed.episode.is_none() {
                let stem = path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_default();
                parsed.extra = Some(stem);
                let series = context.series_hint
                    || context.season.is_some()
                    || context
                        .show
                        .as_ref()
                        .is_some_and(|show| show.season.is_some())
                    || !context.movie_hint;
                if series {
                    parsed.season = Some(0);
                }
            }
            if let Some(show) = &context.show {
                if normalize(&parsed.title).is_empty() || is_in_full(&show.title, &parsed.title) {
                    parsed.year = parsed.year.or(show.year);
                }
                let folder_name = context
                    .folder
                    .as_deref()
                    .and_then(Path::file_name)
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let (_, show_quality) = split_name(&folder_name);
                if !show.title.is_empty()
                    && !names_more_than(parsed.own_name(), &show.title)
                    && folder_has_release_evidence(&folder_name, show, &show_quality)
                {
                    parsed.folder_hint = Some(show.title.clone());
                }
            }
            let matched = known
                .get(path)
                .filter(|f| f.size == size)
                .and_then(|f| f.matched.clone())
                .filter(|m| m.kind == parsed.kind());
            show_folders.push(context.folder.clone());
            files.push(LocalFile {
                path: path.to_path_buf(),
                size,
                modified,
                parsed,
                quality: quality_of_path_in(path, folder),
                cluster: String::new(),
                matched,
                remote: None,
            });
        }
    }
    // A release folder is a title hint only when the files in it broadly agree
    // on their own base title. One spin-off among another show's episodes must
    // not inherit the folder's match through the hint.
    let mut bases: HashMap<PathBuf, HashSet<String>> = HashMap::new();
    for (file, show_folder) in files.iter().zip(&show_folders) {
        if file.parsed.folder_hint.is_none() {
            continue;
        }
        let Some(folder) = show_folder else { continue };
        let base = own_base_title(&file.path);
        if !base.is_empty() {
            bases.entry(folder.clone()).or_default().insert(base);
        }
    }
    let disagreed: HashSet<PathBuf> = bases
        .into_iter()
        .filter(|(_, titles)| titles.len() > 1)
        .map(|(folder, _)| folder)
        .collect();
    for (file, show_folder) in files.iter_mut().zip(&show_folders) {
        if show_folder
            .as_ref()
            .is_some_and(|folder| disagreed.contains(folder))
        {
            file.parsed.folder_hint = None;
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
    if !previous.rules.is_empty() {
        super::apply_rules(&mut files, &previous.rules);
    }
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
