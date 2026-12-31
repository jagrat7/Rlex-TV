//! Keeps what a transfer names inside the folder it was given.

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};

/// `relative` under `root`, if it can only mean something in there: plain names
/// all the way down, none of which is a link that leads elsewhere.
pub(super) fn resolve(root: &Path, relative: &Path) -> Result<PathBuf> {
    let mut at = root.to_path_buf();
    // The deepest part that's there now.
    let mut real = root.to_path_buf();
    let mut names = relative.components().peekable();
    while let Some(name) = names.next() {
        ensure!(
            matches!(name, Component::Normal(_)),
            "{} leaves its folder",
            relative.display()
        );
        at.push(name);
        match at.symlink_metadata() {
            Ok(found) if found.is_symlink() => bail!("{} is a link", at.display()),
            Ok(found) if names.peek().is_some() && !found.is_dir() => {
                bail!("{} isn't a folder", at.display())
            }
            Ok(_) => real.clone_from(&at),
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(err).with_context(|| format!("can't check {}", at.display())),
        }
    }
    if real != root {
        ensure!(
            fs::canonicalize(&real)?.starts_with(fs::canonicalize(root)?),
            "{} leads out of its folder",
            real.display()
        );
    }
    Ok(at)
}

/// [`resolve`], with the folders above it made. Checked again after, since they
/// weren't all there to check before.
pub(super) fn resolve_with_parents(root: &Path, relative: &Path) -> Result<PathBuf> {
    let path = resolve(root, relative)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("can't create {}", parent.display()))?;
    }
    resolve(root, relative)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_names_resolve() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        assert_eq!(
            resolve(root, Path::new("a/b.mkv")).unwrap(),
            root.join("a/b.mkv")
        );
        assert_eq!(resolve(root, Path::new("")).unwrap(), root);
        for bad in ["..", "../a", "a/../../b", "/etc", "./a"] {
            assert!(resolve(root, Path::new(bad)).is_err(), "{bad}");
        }
        fs::write(root.join("file"), b"").unwrap();
        assert!(resolve(root, Path::new("file/a")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn links_are_refused_wherever_they_are() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let (root, outside) = (tmp.path().join("root"), tmp.path().join("outside"));
        fs::create_dir_all(root.join("show")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, root.join("away")).unwrap();
        symlink(outside.join("a.mkv"), root.join("show/a.mkv")).unwrap();
        for bad in ["away", "away/new/a.mkv", "show/a.mkv"] {
            assert!(
                resolve_with_parents(&root, Path::new(bad)).is_err(),
                "{bad}"
            );
        }
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        // The user's own folder can be a link itself.
        symlink(&root, tmp.path().join("link")).unwrap();
        assert!(resolve(&tmp.path().join("link"), Path::new("show/b.mkv")).is_ok());
    }

    /// Whatever the names, what resolves is under the root.
    #[tear_pbt::test]
    fn prop_nothing_resolves_outside_the_root() {
        use tear_pbt::prelude::*;
        let name = gens::constant_from(["..", ".", "", "/", "a", "b.mkv", "...", "~"]);
        property(gens::vec(name, 0..=6), |_cx, names| {
            let root = Path::new("/rlex-no-such-root");
            let relative = names.join("/");
            if let Ok(path) = resolve(root, Path::new(&relative)) {
                prop_assert!(path.starts_with(root));
                prop_assert!(!path.components().any(|c| c == Component::ParentDir));
            }
        })
        .check();
    }
}
