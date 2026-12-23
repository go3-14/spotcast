//! Partial scans: the same walk and rules as a full scan, limited to the folders that
//! changed.
//!
//! The walk goes down only through folders that lead to a listed folder. Inside a listed
//! folder every direct child is seen. A child folder that is already known is recorded as
//! seen but not entered. One that is not known is walked completely. The comparison then
//! judges only what was listed, and the shared `plan` and writer do the rest.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use ignore::DirEntry;
use rusqlite::{Connection, OptionalExtension};

use super::scope::Scope;
use super::write::Writer;
use super::{
    Found, KNOWN_COLUMNS, Known, ScanOptions, ScanOutcome, ScanReport, Scanner, Walk, blocks_walk,
    excluded_exists, folder_ids, is_folder, is_under, keep_blocked, known_from_row, parent_path,
    plan, record_error, record_path_error, skip_blocked, take_entry, walk_builder,
};
use crate::error::Result;
use crate::files::FileKind;
use crate::folders::{Folder, FolderState};
use crate::policy;

impl Scanner {
    /// Brings the parts of a chosen folder around the dirty paths up to date, by the same
    /// rules as a full scan. Paths outside the folder are ignored. A folder that has not
    /// been scanned completely yet is scanned in full.
    pub fn scan_paths(
        &self,
        folder: &Folder,
        dirty: &[PathBuf],
        options: &ScanOptions,
        cancel: &AtomicBool,
    ) -> Result<ScanReport> {
        let _turn = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(state) = self.current_state(folder.id)? else {
            return Ok(ScanReport::new(ScanOutcome::Cancelled));
        };
        let root = Path::new(&folder.path);
        if state != FolderState::Ready || fs::read_dir(root).is_err() {
            return self.scan_all(folder, options, cancel);
        }
        let scope = Scope::new(root, dirty);
        if scope.listed.is_empty() {
            return Ok(ScanReport::new(ScanOutcome::Completed));
        }
        self.scan_scope(folder, scope, options, cancel)
    }

    fn scan_scope(
        &self,
        folder: &Folder,
        scope: Scope,
        options: &ScanOptions,
        cancel: &AtomicBool,
    ) -> Result<ScanReport> {
        let root = Path::new(&folder.path);
        let conn = self.db.reader()?;
        let mut loaded = load_scope(&conn, folder, &scope, self)?;
        let excluded = self.excluded_now();
        let (mut walk, pruned, visited) =
            walk_scope(root, &scope, &loaded, options, cancel, &excluded);
        if walk.cancelled {
            return Ok(ScanReport::new(ScanOutcome::Cancelled));
        }
        let mut report = ScanReport::new(ScanOutcome::Completed);
        report.skipped_names = walk.skipped_names;
        report.unreadable = walk.unreadable;
        if walk.root_failed {
            report.outcome = ScanOutcome::Unavailable;
            return self.finish_early(
                folder.id,
                FolderState::Ready,
                FolderState::Unavailable,
                report,
            );
        }
        walk.found
            .extend(pruned.iter().map(|path| pruned_found(path, root)));

        let mut judged = judged_entries(&loaded, &scope, &visited);
        add_gone_subtrees(&conn, &mut loaded, &mut judged, &walk)?;
        let has_children = |path: &str| judged.keys().any(|p| parent_is(p, path));
        let root_listed = scope.listed.contains(root);
        let root_empty = !walk.found.iter().any(|f| f.depth == 1);
        if root_listed
            && root_empty
            && has_children(&folder.path)
            && !options.accept_empty
            && !excluded_exists(root, &excluded)
        {
            report.outcome = ScanOutcome::Emptied;
            return self.finish_early(folder.id, FolderState::Ready, FolderState::Emptied, report);
        }

        let plan = plan(&judged, &walk);
        report.unchanged = plan.unchanged;
        if plan.is_empty() {
            return Ok(report);
        }
        let mut writer = Writer {
            db: &self.db,
            sink: self.sink.as_ref(),
            folder_id: folder.id,
            folder_ids: folder_ids(&loaded),
            cancel,
        };
        if !writer.run(&plan, &mut report)? {
            report.outcome = ScanOutcome::Cancelled;
        }
        Ok(report)
    }
}

fn parent_is(path: &str, parent: &str) -> bool {
    Path::new(path).parent() == Some(Path::new(parent))
}

/// A known folder the walk did not enter. It counts as seen.
fn pruned_found(path: &Path, root: &Path) -> Found {
    Found {
        path: path.to_string_lossy().into_owned(),
        parent: parent_path(path, root),
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        kind: FileKind::Folder,
        size: 0,
        mtime_ns: 0,
        depth: path
            .strip_prefix(root)
            .map_or(0, |p| p.components().count()),
    }
}

/// Everything stored that a partial scan might need to compare.
fn load_scope(
    conn: &Connection,
    folder: &Folder,
    scope: &Scope,
    scanner: &Scanner,
) -> Result<HashMap<String, Known>> {
    let root = Path::new(&folder.path);
    if scope.subtrees.contains(root) {
        return scanner.load_known(folder.id);
    }
    let mut loaded = HashMap::new();
    for listed in &scope.listed {
        let parent = if listed == root {
            Some(None)
        } else {
            row_id(conn, folder.id, listed)?.map(Some)
        };
        if let Some(parent) = parent {
            load_children(conn, folder.id, parent, &mut loaded)?;
        }
        // New entries name this folder as their parent.
        load_row(conn, folder.id, listed, &mut loaded)?;
    }
    for subtree in &scope.subtrees {
        if let Some(id) = row_id(conn, folder.id, subtree)? {
            load_subtree(conn, id, &mut loaded)?;
        }
    }
    Ok(loaded)
}

fn row_id(conn: &Connection, folder_id: i64, path: &Path) -> Result<Option<i64>> {
    let Some(text) = path.to_str() else {
        return Ok(None);
    };
    Ok(conn
        .query_row(
            "SELECT id FROM files WHERE folder_id = ?1 AND path = ?2",
            (folder_id, text),
            |row| row.get(0),
        )
        .optional()?)
}

fn load_row(
    conn: &Connection,
    folder_id: i64,
    path: &Path,
    out: &mut HashMap<String, Known>,
) -> Result<()> {
    let Some(text) = path.to_str() else {
        return Ok(());
    };
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {KNOWN_COLUMNS} FROM files WHERE folder_id = ?1 AND path = ?2"
    ))?;
    if let Some((path, known)) = stmt
        .query_row((folder_id, text), known_from_row)
        .optional()?
    {
        out.insert(path, known);
    }
    Ok(())
}

fn load_children(
    conn: &Connection,
    folder_id: i64,
    parent: Option<i64>,
    out: &mut HashMap<String, Known>,
) -> Result<()> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {KNOWN_COLUMNS} FROM files WHERE folder_id = ?1 AND parent_id IS ?2"
    ))?;
    for row in stmt.query_map((folder_id, parent), known_from_row)? {
        let (path, known) = row?;
        out.insert(path, known);
    }
    Ok(())
}

fn load_subtree(conn: &Connection, id: i64, out: &mut HashMap<String, Known>) -> Result<()> {
    let mut stmt = conn.prepare_cached(&format!(
        "WITH RECURSIVE tree(id) AS ( \
           SELECT id FROM files WHERE id = ?1 \
           UNION ALL \
           SELECT f.id FROM files f JOIN tree t ON f.parent_id = t.id \
         ) SELECT {KNOWN_COLUMNS} FROM files WHERE id IN (SELECT id FROM tree)"
    ))?;
    for row in stmt.query_map([id], known_from_row)? {
        let (path, known) = row?;
        out.insert(path, known);
    }
    Ok(())
}

/// What the walk's filter decides, and what it learned.
struct FilterState {
    /// Folders that are walked completely: whole subtrees, and new folders.
    free: HashSet<PathBuf>,
    /// Known folders that were seen but not entered.
    pruned: Vec<PathBuf>,
}

impl FilterState {
    fn is_free(&self, path: &Path) -> bool {
        path.ancestors().any(|a| self.free.contains(a))
    }
}

fn walk_scope(
    root: &Path,
    scope: &Scope,
    loaded: &HashMap<String, Known>,
    options: &ScanOptions,
    cancel: &AtomicBool,
    excluded: &Arc<Vec<PathBuf>>,
) -> (Walk, Vec<PathBuf>, HashSet<PathBuf>) {
    let scope = Arc::new(scope_copy(scope));
    let known_folders: Arc<HashSet<PathBuf>> = Arc::new(
        loaded
            .iter()
            .filter(|(_, k)| is_folder(k.kind))
            .map(|(path, _)| PathBuf::from(path))
            .collect(),
    );
    let state = Arc::new(Mutex::new(FilterState {
        free: scope.subtrees.clone(),
        pruned: Vec::new(),
    }));
    let filter = {
        let (scope, known, state, excluded) = (
            scope.clone(),
            known_folders,
            state.clone(),
            excluded.clone(),
        );
        move |entry: &DirEntry| keep_entry(entry, &scope, &known, &state, &excluded)
    };
    let mut walk = Walk::default();
    let mut visited = HashSet::new();
    if blocks_walk(root) {
        record_path_error(&mut walk, root, root);
        return (walk, Vec::new(), visited);
    }
    let blocked = Arc::new(Mutex::new(Vec::new()));
    let mut builder = walk_builder(root, options);
    let blocked_in = blocked.clone();
    builder
        .filter_entry(move |entry: &DirEntry| filter(entry) && !skip_blocked(entry, &blocked_in));
    for result in builder.build() {
        if cancel.load(Ordering::Relaxed) {
            walk.cancelled = true;
            break;
        }
        match result {
            Ok(entry) => {
                if scope.listed.contains(entry.path()) {
                    visited.insert(entry.path().to_path_buf());
                }
                let before = walk.found.len();
                take_entry(&mut walk, root, &entry);
                if walk.found.len() > before && !in_scope(&walk.found[before], root, &scope, &state)
                {
                    walk.found.truncate(before);
                }
            }
            Err(err) => record_error(&mut walk, root, &err),
        }
    }
    keep_blocked(&mut walk, root, &blocked);
    let pruned = std::mem::take(&mut state.lock().unwrap_or_else(PoisonError::into_inner).pruned);
    (walk, pruned, visited)
}

fn scope_copy(scope: &Scope) -> Scope {
    Scope {
        listed: scope.listed.clone(),
        subtrees: scope.subtrees.clone(),
        on_way: scope.on_way.clone(),
    }
}

/// Whether the walk goes into or past this entry.
fn keep_entry(
    entry: &DirEntry,
    scope: &Scope,
    known_folders: &HashSet<PathBuf>,
    state: &Mutex<FilterState>,
    excluded: &[PathBuf],
) -> bool {
    if entry.depth() == 0 {
        return true;
    }
    let path = entry.path();
    let is_dir = entry.file_type().is_some_and(|t| t.is_dir());
    if is_dir && policy::skip_folder(path) {
        return false;
    }
    if is_under(path, excluded) {
        return false;
    }
    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
    let parent = path.parent().unwrap_or(path);
    if !is_dir {
        return scope.listed.contains(parent) || state.is_free(parent);
    }
    if state.is_free(path) || scope.on_way.contains(path) {
        return true;
    }
    if !scope.listed.contains(parent) {
        return false;
    }
    if known_folders.contains(path) {
        state.pruned.push(path.to_path_buf());
        return false;
    }
    state.free.insert(path.to_path_buf());
    true
}

/// Entries of folders that are only passed through are not part of the comparison.
fn in_scope(found: &Found, root: &Path, scope: &Scope, state: &Mutex<FilterState>) -> bool {
    let parent = found.parent.as_deref().map_or(root, Path::new);
    scope.listed.contains(parent)
        || state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_free(parent)
}

/// The stored entries that this scan judges: the children of listed folders that were
/// visited, and everything below a subtree that was visited.
fn judged_entries(
    loaded: &HashMap<String, Known>,
    scope: &Scope,
    visited: &HashSet<PathBuf>,
) -> HashMap<String, Known> {
    let subtrees: Vec<&Path> = scope
        .subtrees
        .iter()
        .filter(|p| visited.contains(*p))
        .map(PathBuf::as_path)
        .collect();
    loaded
        .iter()
        .filter(|(path, _)| {
            let path = Path::new(path.as_str());
            path.parent().is_some_and(|p| visited.contains(p))
                || subtrees.iter().any(|s| path.starts_with(s))
        })
        .map(|(path, known)| (path.clone(), known.clone()))
        .collect()
}

/// A judged folder that is gone, or is now a file, takes its whole stored subtree with
/// it. Those entries are judged too, so files that moved out of it are recognised.
fn add_gone_subtrees(
    conn: &Connection,
    loaded: &mut HashMap<String, Known>,
    judged: &mut HashMap<String, Known>,
    walk: &Walk,
) -> Result<()> {
    let found_folders: HashSet<&str> = walk
        .found
        .iter()
        .filter(|f| f.kind == FileKind::Folder)
        .map(|f| f.path.as_str())
        .collect();
    let mut gone: Vec<(&String, i64)> = judged
        .iter()
        .filter(|(path, k)| {
            is_folder(k.kind) && !found_folders.contains(path.as_str()) && !walk.keeps(path)
        })
        .map(|(path, k)| (path, k.id))
        .collect();
    gone.sort();
    let ids: Vec<i64> = gone.into_iter().map(|(_, id)| id).collect();
    let mut below = HashMap::new();
    for id in ids {
        load_subtree(conn, id, &mut below)?;
    }
    judged.extend(below.iter().map(|(p, k)| (p.clone(), k.clone())));
    loaded.extend(below);
    Ok(())
}
