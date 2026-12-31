//! Walking the library folders for video files.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::context::folder_has_release_evidence;
use super::describe::{Description, Evidence, describe};
use super::matching::{is_in_full, names_more_than, normalize, triage};
use super::numbering::Place;
use super::parse::{name_of, split_name};
use super::{Library, LocalFile, MATCHER_VERSION, Quality, is_video};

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
    let found = find(folders);
    let mut evidence = Evidence::from_names(found.iter().map(|f| f.path.as_path()));
    let read = |evidence: &Evidence| -> Vec<Description> {
        found
            .iter()
            .map(|file| describe(&file.path, &file.root, evidence))
            .collect()
    };
    evidence.set_mixed(folders.iter().cloned().collect());
    let first = read(&evidence);

    // A collection subfolder can contain several unrelated anime releases.
    // Trust its alias only when their base names agree across arcs.
    let mut bases: HashMap<&Path, &str> = HashMap::new();
    // A library folder may hold unrelated shows, even if it has a custom name.
    let mut mixed: HashSet<PathBuf> = folders.iter().cloned().collect();
    for (file, is) in found.iter().zip(&first) {
        let (Some(folder), Some(_), None) =
            (file.path.parent(), is.parsed.episode, is.parsed.season)
        else {
            continue;
        };
        if *bases.entry(folder).or_insert(&is.own_base) != is.own_base {
            mixed.insert(folder.to_path_buf());
        }
    }
    evidence.set_mixed(mixed);
    let described = read(&evidence);

    // A release folder is a title hint only when the files in it broadly agree
    // on their own base title. One spin-off among another show's episodes must
    // not inherit the folder's match through the hint.
    let mut bases: HashMap<&Path, HashSet<&str>> = HashMap::new();
    for is in described.iter().filter(|is| !is.own_base.is_empty()) {
        if let Some(folder) = &is.context.folder {
            bases.entry(folder).or_default().insert(&is.own_base);
        }
    }
    let hints: Vec<Option<String>> = described
        .iter()
        .map(|is| {
            let folder = is.context.folder.as_deref()?;
            let agreed = bases.get(folder).is_none_or(|titles| titles.len() == 1);
            folder_hint(is).filter(|_| agreed)
        })
        .collect();

    let mut files: Vec<LocalFile> = found
        .iter()
        .zip(described)
        .zip(hints)
        .map(|((file, is), folder_hint)| {
            let mut parsed = is.parsed;
            if let Some(show) = &is.context.show
                && (normalize(&parsed.title).is_empty() || is_in_full(&show.title, &parsed.title))
            {
                parsed.year = parsed.year.or(show.year);
            }
            parsed.folder_hint = folder_hint;
            let before = known
                .get(file.path.as_path())
                .filter(|f| f.size == file.size)
                .filter(|f| f.matched.as_ref().is_some_and(|m| m.kind == parsed.kind()));
            LocalFile {
                size: file.size,
                modified: file.modified,
                quality: file.quality.clone().or(is.context.quality),
                cluster: String::new(),
                matched: before.and_then(|f| f.matched.clone()),
                place: Place {
                    whole_name: before.and_then(|f| f.place.whole_name),
                    ..Default::default()
                },
                remote: None,
                path: file.path.clone(),
                parsed,
            }
        })
        .collect();
    triage(&mut files);
    super::apply_rules(&mut files, &previous.rules);
    files
}

/// The show folder's title, when it can vouch for the files in it.
fn folder_hint(is: &Description) -> Option<String> {
    let show = is.context.show.as_ref()?;
    let name = name_of(is.context.folder.as_deref());
    let (_, quality) = split_name(&name);
    (!show.title.is_empty()
        && !names_more_than(is.parsed.own_name(), &show.title)
        && folder_has_release_evidence(&name, show, &quality))
    .then(|| show.title.clone())
}

struct Found {
    path: PathBuf,
    /// The library folder it's under.
    root: PathBuf,
    size: u64,
    modified: u64,
    /// As its own name gives it.
    quality: Quality,
}

fn find(folders: &[PathBuf]) -> Vec<Found> {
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
            // Of library folders inside one another, the outer one: the inner
            // one's name says something too.
            let root = folders
                .iter()
                .filter(|root| path.starts_with(root))
                .min_by_key(|root| root.components().count())
                .unwrap_or(folder);
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            files.push(Found {
                path: path.to_path_buf(),
                root: root.clone(),
                size,
                modified,
                quality: split_name(&stem).1,
            });
        }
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
