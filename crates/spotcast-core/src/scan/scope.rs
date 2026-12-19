//! Which folders a partial scan lists, and which it only passes through.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Names whose change alters the rules for everything below their folder. The marker
/// names must match the marker files in `policy`.
const RULE_NAMES: &[&str] = &[
    ".gitignore",
    ".ignore",
    "CACHEDIR.TAG",
    "pyvenv.cfg",
    "conda-meta",
];

#[derive(Debug, Default)]
pub(super) struct Scope {
    /// Folders whose direct children are all listed.
    pub listed: HashSet<PathBuf>,
    /// Folders that are walked completely, because the rules below them may have changed.
    pub subtrees: HashSet<PathBuf>,
    /// Listed folders and every folder above them, down to the chosen folder.
    pub on_way: HashSet<PathBuf>,
}

impl Scope {
    pub fn new(root: &Path, dirty: &[PathBuf]) -> Self {
        let mut scope = Scope::default();
        for path in dirty {
            let path = &normalise(path);
            if path.strip_prefix(root).is_err() {
                continue;
            }
            if let Some(folder) = rule_folder(path, root) {
                scope.add_subtree(root, folder);
            }
            if path == root || is_folder_now(path) {
                scope.list(root, path);
            }
            if let Some(parent) = path.parent().filter(|_| path != root) {
                scope.list(root, parent);
            }
        }
        for listed in &scope.listed {
            scope.on_way.extend(
                listed
                    .ancestors()
                    .take_while(|a| a.starts_with(root))
                    .map(Path::to_path_buf),
            );
        }
        scope
    }

    fn add_subtree(&mut self, root: &Path, folder: PathBuf) {
        if let Some(parent) = folder.parent().filter(|_| folder != root) {
            self.list(root, parent);
        }
        self.list(root, &folder);
        self.subtrees.insert(folder);
    }

    /// Lists the folder, or the nearest folder above it that exists.
    fn list(&mut self, root: &Path, path: &Path) {
        for candidate in path.ancestors() {
            if !candidate.starts_with(root) {
                return;
            }
            if is_folder_now(candidate) {
                self.listed.insert(candidate.to_path_buf());
                return;
            }
        }
    }
}

/// Rebuilds a path from its parts, so that separators match the stored paths, and drops
/// the `\\?\` prefix of a drive path.
pub(super) fn normalise(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    let plain = match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with(r"UNC\") && rest.as_bytes().get(1) == Some(&b':') => rest,
        _ => &text,
    };
    Path::new(plain).components().collect()
}

/// A folder, not a link to one.
fn is_folder_now(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// The folder whose rules this path can change, if it is a rule file or a version
/// control path.
fn rule_folder(path: &Path, root: &Path) -> Option<PathBuf> {
    let relative = path.strip_prefix(root).ok()?;
    let mut folder = root.to_path_buf();
    for part in relative.components() {
        if part.as_os_str() == ".git" {
            return Some(folder);
        }
        folder.push(part);
    }
    let name = path.file_name()?.to_str()?;
    if RULE_NAMES.contains(&name) {
        return path.parent().map(Path::to_path_buf);
    }
    // bin/internal/engine.version marks an SDK folder.
    let mut above = path.ancestors().skip(1);
    if name == "engine.version"
        && above.next()?.file_name()? == "internal"
        && above.next()?.file_name()? == "bin"
    {
        return above.next().map(Path::to_path_buf);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_rebuilt_from_their_parts() {
        assert_eq!(normalise(Path::new("/a//b/./c/")), PathBuf::from("/a/b/c"));
    }

    #[test]
    fn rule_files_name_their_folder() {
        let root = Path::new("/r");
        for (path, folder) in [
            ("/r/a/.gitignore", "/r/a"),
            ("/r/.ignore", "/r"),
            ("/r/a/b/CACHEDIR.TAG", "/r/a/b"),
            ("/r/venv/pyvenv.cfg", "/r/venv"),
            ("/r/a/.git", "/r/a"),
            ("/r/a/.git/info/exclude", "/r/a"),
            ("/r/sdk/bin/internal/engine.version", "/r/sdk"),
            ("/r/env/conda-meta", "/r/env"),
        ] {
            assert_eq!(
                rule_folder(Path::new(path), root),
                Some(folder.into()),
                "{path}"
            );
        }
        for path in ["/r/a/notes.txt", "/r/a/internal/engine.version"] {
            assert_eq!(rule_folder(Path::new(path), root), None, "{path}");
        }
    }
}
