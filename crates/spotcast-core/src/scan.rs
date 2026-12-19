//! Brings the files table in line with a folder on disk.
//!
//! A scan has three parts. The walk lists what is on disk. The comparison is a pure
//! function that turns the walk and the stored entries into a plan. The writer applies
//! the plan in small transactions and reports each committed change to the sink.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use ignore::{DirEntry, WalkBuilder};
use rusqlite::{OptionalExtension, Transaction};

use crate::db::Database;
use crate::error::{Error, Result};
use crate::files::{ChangeSink, FileChange, FileEntry, FileKind};
use crate::folders::{self, Folder, FolderState};
use crate::jobs::{self, JobKind};
use crate::policy;

/// Largest text file whose contents are read.
pub const MAX_TEXT_BYTES: u64 = 2 * 1024 * 1024;
/// Most items written in one transaction.
const BATCH: usize = 500;
const NANOS_PER_SECOND: i64 = 1_000_000_000;

/// Scans folders. One scan runs at a time.
pub struct Scanner {
    db: Arc<Database>,
    sink: Arc<dyn ChangeSink>,
    lock: Mutex<()>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanOptions {
    pub skip_hidden: bool,
    /// Accept a folder that now reads as empty, and clear its entries.
    pub accept_empty: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            skip_hidden: true,
            accept_empty: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanOutcome {
    Completed,
    Unavailable,
    Emptied,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanReport {
    pub outcome: ScanOutcome,
    pub added: u64,
    pub changed: u64,
    pub moved: u64,
    pub removed: u64,
    pub unchanged: u64,
    /// Names that are not valid Unicode, so they were skipped.
    pub skipped_names: u64,
    /// Errors met while walking.
    pub unreadable: u64,
}

impl ScanReport {
    fn new(outcome: ScanOutcome) -> Self {
        Self {
            outcome,
            added: 0,
            changed: 0,
            moved: 0,
            removed: 0,
            unchanged: 0,
            skipped_names: 0,
            unreadable: 0,
        }
    }
}

impl Scanner {
    pub fn new(db: Arc<Database>, sink: Arc<dyn ChangeSink>) -> Self {
        Self {
            db,
            sink,
            lock: Mutex::new(()),
        }
    }

    /// Scans one chosen folder and brings its entries up to date.
    pub fn scan_folder(
        &self,
        folder: &Folder,
        options: &ScanOptions,
        cancel: &AtomicBool,
    ) -> Result<ScanReport> {
        let _turn = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        // The state is read here, not taken from the caller's copy.
        let Some(state) = self.current_state(folder.id)? else {
            return Ok(ScanReport::new(ScanOutcome::Cancelled));
        };
        let root = Path::new(&folder.path);
        if fs::read_dir(root).is_err() {
            let report = ScanReport::new(ScanOutcome::Unavailable);
            return self.finish_early(folder.id, state, FolderState::Unavailable, report);
        }
        let known = self.load_known(folder.id)?;
        let walk = walk_folder(root, options, cancel);
        if walk.cancelled {
            return Ok(ScanReport::new(ScanOutcome::Cancelled));
        }
        let mut report = ScanReport::new(ScanOutcome::Completed);
        report.skipped_names = walk.skipped_names;
        report.unreadable = walk.unreadable;
        if walk.root_failed {
            report.outcome = ScanOutcome::Unavailable;
            return self.finish_early(folder.id, state, FolderState::Unavailable, report);
        }
        if walk.found.is_empty() && !known.is_empty() && !options.accept_empty {
            report.outcome = ScanOutcome::Emptied;
            return self.finish_early(folder.id, state, FolderState::Emptied, report);
        }

        let plan = plan(&known, &walk);
        report.unchanged = plan.unchanged;
        if plan.is_empty() {
            self.set_state(folder.id, state, FolderState::Ready)?;
            return Ok(report);
        }
        let mut writer = Writer {
            db: &self.db,
            sink: self.sink.as_ref(),
            folder_id: folder.id,
            folder_ids: folder_ids(&known),
        };
        if !writer.run(&plan, &mut report)? {
            report.outcome = ScanOutcome::Cancelled;
            return Ok(report);
        }
        self.set_state(folder.id, state, FolderState::Ready)?;
        Ok(report)
    }

    /// Ends a scan that changes no entries, only the folder's state.
    fn finish_early(
        &self,
        folder_id: i64,
        current: FolderState,
        target: FolderState,
        report: ScanReport,
    ) -> Result<ScanReport> {
        self.set_state(folder_id, current, target)?;
        Ok(report)
    }

    /// The folder's state as stored, or None if its row is gone.
    fn current_state(&self, folder_id: i64) -> Result<Option<FolderState>> {
        let conn = self.db.reader()?;
        let state = conn
            .query_row(
                "SELECT state FROM folders WHERE id = ?1",
                [folder_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(state)
    }

    /// Writes the state only when it differs from the stored one, so an unchanged
    /// folder opens no write transaction.
    fn set_state(&self, folder_id: i64, current: FolderState, target: FolderState) -> Result<()> {
        if current == target {
            return Ok(());
        }
        self.db
            .write(|tx| folders::set_state(tx, folder_id, target))
            .map(|_| ())
    }

    fn load_known(&self, folder_id: i64) -> Result<HashMap<String, Known>> {
        let conn = self.db.reader()?;
        let mut stmt = conn.prepare(
            "SELECT id, path, name, kind, size, mtime_ns FROM files WHERE folder_id = ?1",
        )?;
        let rows = stmt.query_map([folder_id], |row| {
            let size: i64 = row.get(4)?;
            let known = Known {
                id: row.get(0)?,
                name: row.get(2)?,
                kind: row.get(3)?,
                size: u64::try_from(size).unwrap_or(0),
                mtime_ns: row.get(5)?,
            };
            Ok((row.get::<_, String>(1)?, known))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

/// An entry stored for this folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Known {
    pub id: i64,
    pub name: String,
    pub kind: FileKind,
    pub size: u64,
    pub mtime_ns: i64,
}

/// A file or folder found by the walk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    pub path: String,
    /// Path of the containing folder, or None when it is the chosen folder itself.
    pub parent: Option<String>,
    pub name: String,
    pub kind: FileKind,
    pub size: u64,
    pub mtime_ns: i64,
    pub depth: usize,
}

/// What the walk saw. Folders are stored with size 0 and mtime 0, so adding a file
/// never rewrites its folder's row.
#[derive(Debug, Default)]
pub(crate) struct Walk {
    pub found: Vec<Found>,
    /// Paths that could not be read. Everything known at or below them is kept.
    pub keep: Vec<PathBuf>,
    /// An error without a path. Nothing may be removed in this scan.
    pub keep_all: bool,
    /// The chosen folder itself could not be read.
    pub root_failed: bool,
    pub skipped_names: u64,
    pub unreadable: u64,
    pub cancelled: bool,
}

impl Walk {
    fn keeps(&self, path: &str) -> bool {
        let path = Path::new(path);
        self.keep.iter().any(|kept| path.starts_with(kept))
    }
}

/// A stored entry and what the walk found at its path (or where it moved to).
#[derive(Debug)]
pub(crate) struct Existing {
    pub id: i64,
    pub found: Found,
}

/// What a scan will write, in the order it will be written.
#[derive(Debug, Default)]
pub(crate) struct Plan {
    /// Old files replaced by a folder of the same name.
    pub replaced_files: Vec<i64>,
    pub new_folders: Vec<Found>,
    pub moves: Vec<Existing>,
    /// Old folders replaced by a file of the same name. Removed after moves, because
    /// their subtree may hold files that moved out.
    pub replaced_folders: Vec<i64>,
    pub new_files: Vec<Found>,
    pub changed: Vec<Existing>,
    pub removed: Vec<i64>,
    pub unchanged: u64,
}

impl Plan {
    fn is_empty(&self) -> bool {
        self.replaced_files.is_empty()
            && self.new_folders.is_empty()
            && self.moves.is_empty()
            && self.replaced_folders.is_empty()
            && self.new_files.is_empty()
            && self.changed.is_empty()
            && self.removed.is_empty()
    }

    fn add_new(&mut self, found: &Found) {
        if found.kind == FileKind::Folder {
            self.new_folders.push(found.clone());
        } else {
            self.new_files.push(found.clone());
        }
    }
}

/// Compares the walk with the stored entries. Makes no changes.
pub(crate) fn plan(known: &HashMap<String, Known>, walk: &Walk) -> Plan {
    let mut plan = Plan::default();
    let mut seen: HashSet<&str> = HashSet::new();
    // New files that might be a file that moved. Replacements are not candidates,
    // because their path is still taken until the old entry is removed.
    let mut fresh_files: Vec<&Found> = Vec::new();
    for found in &walk.found {
        seen.insert(found.path.as_str());
        match known.get(&found.path) {
            None if found.kind == FileKind::Folder => plan.new_folders.push(found.clone()),
            None => fresh_files.push(found),
            Some(old) if is_folder(old.kind) != is_folder(found.kind) => {
                if is_folder(old.kind) {
                    plan.replaced_folders.push(old.id);
                } else {
                    plan.replaced_files.push(old.id);
                }
                plan.add_new(found);
            }
            Some(old)
                if old.kind != found.kind
                    || old.size != found.size
                    || old.mtime_ns != found.mtime_ns =>
            {
                plan.changed.push(Existing {
                    id: old.id,
                    found: found.clone(),
                });
            }
            Some(_) => plan.unchanged += 1,
        }
    }

    if walk.keep_all {
        // An error with no path: the scan cannot tell a missing entry from an unread one.
        fresh_files.iter().for_each(|f| plan.add_new(f));
    } else {
        pair_and_remove(known, &seen, walk, &fresh_files, &mut plan);
    }
    plan.new_folders
        .sort_by(|a, b| (a.depth, &a.path).cmp(&(b.depth, &b.path)));
    plan.new_files.sort_by(|a, b| a.path.cmp(&b.path));
    plan.moves.sort_by_key(|m| m.id);
    plan.changed.sort_by_key(|c| c.id);
    plan.removed.sort_unstable();
    plan
}

/// Pairs missing files with new files that look like them. Whatever is left unpaired
/// is a new file or a removal.
fn pair_and_remove(
    known: &HashMap<String, Known>,
    seen: &HashSet<&str>,
    walk: &Walk,
    fresh_files: &[&Found],
    plan: &mut Plan,
) {
    let (gone_files, gone_folders): (Vec<&Known>, Vec<&Known>) = missing(known, seen, walk)
        .into_iter()
        .partition(|k| !is_folder(k.kind));
    plan.removed.extend(gone_folders.iter().map(|k| k.id));

    let gone_shapes: Vec<Shape> = gone_files.iter().map(|k| Shape::of_known(k)).collect();
    let fresh_shapes: Vec<Shape> = fresh_files.iter().copied().map(Shape::of_found).collect();
    let pairs = pair_moves(&gone_shapes, &fresh_shapes);
    let paired_gone: HashSet<usize> = pairs.iter().map(|&(g, _)| g).collect();
    let paired_fresh: HashSet<usize> = pairs.iter().map(|&(_, f)| f).collect();

    for &(g, f) in &pairs {
        plan.moves.push(Existing {
            id: gone_files[g].id,
            found: fresh_files[f].clone(),
        });
    }
    plan.removed.extend(
        gone_files
            .iter()
            .enumerate()
            .filter(|(i, _)| !paired_gone.contains(i))
            .map(|(_, k)| k.id),
    );
    for (i, found) in fresh_files.iter().enumerate() {
        if !paired_fresh.contains(&i) {
            plan.new_files.push((*found).clone());
        }
    }
}

/// Stored entries that were not seen and are not under a path that could not be read.
fn missing<'a>(
    known: &'a HashMap<String, Known>,
    seen: &HashSet<&str>,
    walk: &Walk,
) -> Vec<&'a Known> {
    let mut gone: Vec<&Known> = known
        .iter()
        .filter(|(path, _)| !seen.contains(path.as_str()) && !walk.keeps(path))
        .map(|(_, k)| k)
        .collect();
    gone.sort_by_key(|k| k.id);
    gone
}

fn is_folder(kind: FileKind) -> bool {
    kind == FileKind::Folder
}

/// The fields that decide whether a missing file and a new file are the same file.
#[derive(Clone, Copy)]
struct Shape<'a> {
    name: &'a str,
    kind: FileKind,
    size: u64,
    mtime_ns: i64,
}

type MatchKey = (&'static str, u64, i64);

impl<'a> Shape<'a> {
    fn of_known(known: &'a Known) -> Self {
        Self {
            name: &known.name,
            kind: known.kind,
            size: known.size,
            mtime_ns: known.mtime_ns,
        }
    }

    fn of_found(found: &'a Found) -> Self {
        Self {
            name: &found.name,
            kind: found.kind,
            size: found.size,
            mtime_ns: found.mtime_ns,
        }
    }

    fn key(&self) -> MatchKey {
        (self.kind.as_str(), self.size, self.mtime_ns)
    }
}

/// Shapes indexed two ways. Whole-second times match on name too, so the index by name
/// is used for them.
struct ShapeIndex {
    by_key: HashMap<MatchKey, Vec<usize>>,
    by_key_name: HashMap<(MatchKey, String), Vec<usize>>,
}

impl ShapeIndex {
    fn new(shapes: &[Shape<'_>]) -> Self {
        let mut index = Self {
            by_key: HashMap::new(),
            by_key_name: HashMap::new(),
        };
        for (i, shape) in shapes.iter().enumerate() {
            index.by_key.entry(shape.key()).or_default().push(i);
            index
                .by_key_name
                .entry((shape.key(), shape.name.to_string()))
                .or_default()
                .push(i);
        }
        index
    }

    /// Indexes that could be the same file as `shape`.
    fn candidates(&self, shape: Shape<'_>) -> &[usize] {
        if shape.size == 0 {
            return &[];
        }
        let found = if shape.mtime_ns % NANOS_PER_SECOND != 0 {
            self.by_key.get(&shape.key())
        } else {
            self.by_key_name.get(&(shape.key(), shape.name.to_string()))
        };
        match found {
            Some(indexes) => indexes.as_slice(),
            None => &[],
        }
    }
}

/// Pairs (missing, new) indexes where each is the other's only candidate. Anything
/// ambiguous is left unpaired.
fn pair_moves(gone: &[Shape<'_>], fresh: &[Shape<'_>]) -> Vec<(usize, usize)> {
    let gone_index = ShapeIndex::new(gone);
    let fresh_index = ShapeIndex::new(fresh);
    let mut pairs = Vec::new();
    for (f, shape) in fresh.iter().enumerate() {
        let [g] = gone_index.candidates(*shape) else {
            continue;
        };
        if fresh_index.candidates(gone[*g]).len() == 1 {
            pairs.push((*g, f));
        }
    }
    pairs
}

fn folder_ids(known: &HashMap<String, Known>) -> HashMap<String, i64> {
    known
        .iter()
        .filter(|(_, k)| is_folder(k.kind))
        .map(|(path, k)| (path.clone(), k.id))
        .collect()
}

/// Lists the folder. Skipped folders are never opened.
fn walk_folder(root: &Path, options: &ScanOptions, cancel: &AtomicBool) -> Walk {
    let mut walk = Walk::default();
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(options.skip_hidden)
        .parents(false)
        .git_global(false)
        .git_ignore(true)
        .git_exclude(true)
        .follow_links(false)
        .same_file_system(true)
        .filter_entry(|entry| entry.depth() == 0 || !is_skipped_folder(entry));
    for result in builder.build() {
        if cancel.load(Ordering::Relaxed) {
            walk.cancelled = true;
            break;
        }
        match result {
            Ok(entry) => take_entry(&mut walk, root, &entry),
            Err(err) => record_error(&mut walk, root, &err),
        }
    }
    walk
}

fn is_skipped_folder(entry: &DirEntry) -> bool {
    entry.file_type().is_some_and(|t| t.is_dir()) && policy::skip_folder(entry.path())
}

fn take_entry(walk: &mut Walk, root: &Path, entry: &DirEntry) {
    if entry.depth() == 0 {
        return;
    }
    let Some(file_type) = entry.file_type() else {
        return;
    };
    // Symlinks, sockets and devices are not listed.
    if !file_type.is_dir() && !file_type.is_file() {
        return;
    }
    let (Some(name), Some(path)) = (entry.file_name().to_str(), entry.path().to_str()) else {
        walk.skipped_names += 1;
        return;
    };
    let (kind, size, mtime_ns) = if file_type.is_dir() {
        (FileKind::Folder, 0, 0)
    } else {
        match entry.metadata() {
            Ok(meta) => (
                FileKind::from_name(name),
                meta.len(),
                meta.modified().map_or(0, system_time_ns),
            ),
            Err(err) => {
                record_error(walk, root, &err);
                return;
            }
        }
    };
    walk.found.push(Found {
        path: path.to_string(),
        parent: parent_path(entry.path(), root),
        name: name.to_string(),
        kind,
        size,
        mtime_ns,
        depth: entry.depth(),
    });
}

fn parent_path(path: &Path, root: &Path) -> Option<String> {
    match path.parent() {
        Some(parent) if parent != root => parent.to_str().map(str::to_string),
        _ => None,
    }
}

fn record_error(walk: &mut Walk, root: &Path, err: &ignore::Error) {
    match err {
        ignore::Error::Partial(errors) => {
            errors.iter().for_each(|e| record_error(walk, root, e));
        }
        ignore::Error::WithLineNumber { err, .. } | ignore::Error::WithDepth { err, .. } => {
            record_error(walk, root, err);
        }
        ignore::Error::WithPath { path, .. } => record_path_error(walk, root, path),
        _ => {
            walk.unreadable += 1;
            walk.keep_all = true;
        }
    }
}

/// A path that gave an error, whatever the kind. Everything known at or below it is kept.
/// A path that is really gone is absent from its parent's listing on the next scan, and
/// is removed then. A NotFound during a walk, for example from an unplugged drive, must
/// not remove anything.
fn record_path_error(walk: &mut Walk, root: &Path, path: &Path) {
    walk.unreadable += 1;
    if path == root {
        walk.root_failed = true;
    }
    walk.keep.push(path.to_path_buf());
}

fn system_time_ns(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_nanos()).unwrap_or(i64::MAX),
        Err(before) => i64::try_from(before.duration().as_nanos()).map_or(i64::MIN, |n| -n),
    }
}

/// One step of the write. The steps run in phase order, and each phase runs in batches.
enum Op<'a> {
    Remove(i64),
    AddFolder(&'a Found),
    AddFile(&'a Found),
    Move(&'a Existing),
    Change(&'a Existing),
}

#[derive(Default, Clone, Copy)]
struct Tally {
    added: u64,
    changed: u64,
    moved: u64,
    removed: u64,
}

impl Tally {
    fn add(&mut self, other: Tally) {
        self.added += other.added;
        self.changed += other.changed;
        self.moved += other.moved;
        self.removed += other.removed;
    }
}

struct Writer<'a> {
    db: &'a Database,
    sink: &'a dyn ChangeSink,
    folder_id: i64,
    /// Row id of each folder by path, so that new entries can name their parent.
    folder_ids: HashMap<String, i64>,
}

impl Writer<'_> {
    /// Applies the plan. Returns false if the folder was removed part way through.
    fn run(&mut self, plan: &Plan, report: &mut ScanReport) -> Result<bool> {
        let phases: [Vec<Op<'_>>; 6] = [
            plan.replaced_files
                .iter()
                .map(|&id| Op::Remove(id))
                .collect(),
            plan.new_folders.iter().map(Op::AddFolder).collect(),
            plan.moves.iter().map(Op::Move).collect(),
            plan.replaced_folders
                .iter()
                .map(|&id| Op::Remove(id))
                .collect(),
            plan.new_files
                .iter()
                .map(Op::AddFile)
                .chain(plan.changed.iter().map(Op::Change))
                .collect::<Vec<_>>(),
            plan.removed.iter().map(|&id| Op::Remove(id)).collect(),
        ];
        for ops in &phases {
            if !self.run_phase(ops, report)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn run_phase(&mut self, ops: &[Op<'_>], report: &mut ScanReport) -> Result<bool> {
        for batch in ops.chunks(BATCH) {
            let folder_id = self.folder_id;
            let folder_ids = &mut self.folder_ids;
            let sink = self.sink;
            let committed = self.db.write_then(
                |tx| write_batch(tx, folder_id, folder_ids, batch),
                |result| {
                    if let Some((changes, tally)) = result {
                        if !changes.is_empty() {
                            sink.apply(changes);
                        }
                        add_tally(report, *tally);
                    }
                },
            )?;
            if committed.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn add_tally(report: &mut ScanReport, tally: Tally) {
    report.added += tally.added;
    report.changed += tally.changed;
    report.moved += tally.moved;
    report.removed += tally.removed;
}

/// Runs one batch in its transaction. Returns None if the folder row is gone.
fn write_batch(
    tx: &Transaction<'_>,
    folder_id: i64,
    folder_ids: &mut HashMap<String, i64>,
    batch: &[Op<'_>],
) -> Result<Option<(Vec<FileChange>, Tally)>> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM folders WHERE id = ?1)",
        [folder_id],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(None);
    }
    let mut changes = Vec::new();
    let mut tally = Tally::default();
    for op in batch {
        let step = apply_op(tx, folder_id, folder_ids, op, &mut changes)?;
        tally.add(step);
    }
    Ok(Some((changes, tally)))
}

fn apply_op(
    tx: &Transaction<'_>,
    folder_id: i64,
    folder_ids: &mut HashMap<String, i64>,
    op: &Op<'_>,
    changes: &mut Vec<FileChange>,
) -> Result<Tally> {
    let mut tally = Tally::default();
    match op {
        Op::Remove(id) => {
            tally.removed = remove_tree(tx, *id, changes)?;
        }
        Op::AddFolder(found) => {
            let id = insert_row(tx, folder_id, folder_ids, found, changes)?;
            folder_ids.insert(found.path.clone(), id);
            tally.added = 1;
        }
        Op::AddFile(found) => {
            let id = insert_row(tx, folder_id, folder_ids, found, changes)?;
            if wants_text(found) {
                jobs::enqueue(tx, id, JobKind::Text, 0)?;
            }
            tally.added = 1;
        }
        Op::Move(existing) => {
            let parent = parent_id(folder_ids, &existing.found)?;
            tx.execute(
                "UPDATE files SET path = ?2, name = ?3, parent_id = ?4 WHERE id = ?1",
                (
                    existing.id,
                    &existing.found.path,
                    &existing.found.name,
                    parent,
                ),
            )?;
            // A moved file keeps its index data and is not queued again. The exception is
            // a file that now qualifies for text but has never been read, such as a file
            // renamed out of a secret name.
            if !wants_text(&existing.found) {
                clear_text(tx, existing.id)?;
            } else if lacks_text_state(tx, existing.id)? {
                jobs::enqueue(tx, existing.id, JobKind::Text, 0)?;
            }
            changes.push(upserted(existing, folder_id, parent));
            tally.moved = 1;
        }
        Op::Change(existing) => {
            let parent = parent_id(folder_ids, &existing.found)?;
            tx.execute(
                "UPDATE files SET kind = ?2, size = ?3, mtime_ns = ?4 WHERE id = ?1",
                (
                    existing.id,
                    existing.found.kind,
                    sql_size(existing.found.size),
                    existing.found.mtime_ns,
                ),
            )?;
            if wants_text(&existing.found) {
                jobs::enqueue(tx, existing.id, JobKind::Text, 0)?;
            } else {
                clear_text(tx, existing.id)?;
            }
            changes.push(upserted(existing, folder_id, parent));
            tally.changed = 1;
        }
    }
    Ok(tally)
}

fn insert_row(
    tx: &Transaction<'_>,
    folder_id: i64,
    folder_ids: &HashMap<String, i64>,
    found: &Found,
    changes: &mut Vec<FileChange>,
) -> Result<i64> {
    let parent = parent_id(folder_ids, found)?;
    tx.execute(
        "INSERT INTO files (folder_id, parent_id, path, name, kind, size, mtime_ns) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        (
            folder_id,
            parent,
            &found.path,
            &found.name,
            found.kind,
            sql_size(found.size),
            found.mtime_ns,
        ),
    )?;
    let id = tx.last_insert_rowid();
    changes.push(FileChange::Upserted(FileEntry {
        id,
        folder_id,
        parent_id: parent,
        path: found.path.clone(),
        name: found.name.clone(),
        kind: found.kind,
        size: found.size,
        mtime_ns: found.mtime_ns,
    }));
    Ok(id)
}

fn upserted(existing: &Existing, folder_id: i64, parent: Option<i64>) -> FileChange {
    let found = &existing.found;
    FileChange::Upserted(FileEntry {
        id: existing.id,
        folder_id,
        parent_id: parent,
        path: found.path.clone(),
        name: found.name.clone(),
        kind: found.kind,
        size: found.size,
        mtime_ns: found.mtime_ns,
    })
}

fn parent_id(folder_ids: &HashMap<String, i64>, found: &Found) -> Result<Option<i64>> {
    match &found.parent {
        None => Ok(None),
        Some(parent) => folder_ids
            .get(parent)
            .copied()
            .map(Some)
            .ok_or_else(|| Error::NotFound("parent folder".into())),
    }
}

/// Removes an entry and everything below it. Reports each removed id, and returns how
/// many there were. Nothing is removed if the id is already gone.
fn remove_tree(tx: &Transaction<'_>, id: i64, changes: &mut Vec<FileChange>) -> Result<u64> {
    let ids = subtree_ids(tx, id)?;
    if ids.is_empty() {
        return Ok(0);
    }
    tx.execute("DELETE FROM files WHERE id = ?1", [id])?;
    changes.extend(ids.iter().map(|&removed| FileChange::Removed(removed)));
    Ok(ids.len() as u64)
}

fn subtree_ids(tx: &Transaction<'_>, id: i64) -> Result<Vec<i64>> {
    let mut stmt = tx.prepare_cached(
        "WITH RECURSIVE tree(id) AS ( \
           SELECT id FROM files WHERE id = ?1 \
           UNION ALL \
           SELECT f.id FROM files f JOIN tree t ON f.parent_id = t.id \
         ) SELECT id FROM tree",
    )?;
    let ids = stmt
        .query_map([id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

/// Whether a file's contents should be read for text.
fn wants_text(found: &Found) -> bool {
    let text_kind = matches!(
        found.kind,
        FileKind::Text | FileKind::Markdown | FileKind::Code
    );
    text_kind
        && (1..=MAX_TEXT_BYTES).contains(&found.size)
        && policy::may_read_contents(&found.name)
}

/// True if a file has no content hash and no text job, so it was never read for text.
fn lacks_text_state(tx: &Transaction<'_>, id: i64) -> Result<bool> {
    let lacks: bool = tx.query_row(
        "SELECT content_hash IS NULL AND NOT EXISTS \
           (SELECT 1 FROM jobs WHERE file_id = ?1 AND kind = 'text') \
         FROM files WHERE id = ?1",
        [id],
        |row| row.get(0),
    )?;
    Ok(lacks)
}

/// Removes the sections, text job and content hash of a file that must not be read.
fn clear_text(tx: &Transaction<'_>, id: i64) -> Result<()> {
    tx.execute("DELETE FROM sections WHERE file_id = ?1", [id])?;
    tx.execute(
        "DELETE FROM jobs WHERE file_id = ?1 AND kind = ?2",
        (id, JobKind::Text.as_str()),
    )?;
    tx.execute("UPDATE files SET content_hash = NULL WHERE id = ?1", [id])?;
    Ok(())
}

fn sql_size(size: u64) -> i64 {
    i64::try_from(size).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn shape(name: &str, size: u64, mtime_ns: i64) -> Shape<'_> {
        Shape {
            name,
            kind: FileKind::Text,
            size,
            mtime_ns,
        }
    }

    fn entry(id: i64, kind: FileKind) -> Known {
        Known {
            id,
            name: format!("{id}"),
            kind,
            size: 3,
            mtime_ns: 5,
        }
    }

    fn found(path: &str, kind: FileKind) -> Found {
        Found {
            path: path.to_string(),
            parent: Some("/r".to_string()),
            name: Path::new(path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            kind,
            size: 3,
            mtime_ns: 5,
            depth: 2,
        }
    }

    #[test]
    fn a_path_that_gave_an_error_keeps_all_below_it_whatever_the_error() {
        let mut walk = Walk::default();
        // The walk saw a NotFound below the folder: the drive may be unplugged.
        record_path_error(&mut walk, Path::new("/r"), Path::new("/r/d"));
        let known: HashMap<String, Known> = [
            ("/r/d".to_string(), entry(1, FileKind::Folder)),
            ("/r/d/f.txt".to_string(), entry(2, FileKind::Text)),
            ("/r/e.txt".to_string(), entry(3, FileKind::Text)),
        ]
        .into_iter()
        .collect();
        let plan = plan(&known, &walk);
        // Only the entry outside the errored path is removed.
        assert_eq!(plan.removed, vec![3]);
        assert!(plan.moves.is_empty());
        assert!(!walk.root_failed);
    }

    #[test]
    fn a_file_at_an_errored_path_is_not_a_move_candidate() {
        let mut walk = Walk::default();
        record_path_error(&mut walk, Path::new("/r"), Path::new("/r/old.txt"));
        walk.found.push(found("/r/new.txt", FileKind::Text));
        let known: HashMap<String, Known> = [("/r/old.txt".to_string(), entry(1, FileKind::Text))]
            .into_iter()
            .collect();
        let plan = plan(&known, &walk);
        assert!(plan.moves.is_empty());
        assert!(plan.removed.is_empty());
        assert_eq!(plan.new_files.len(), 1);
    }

    #[test]
    fn a_stored_kind_that_differs_is_a_change() {
        let mut walk = Walk::default();
        walk.found.push(found("/r/a.md", FileKind::Markdown));
        let known: HashMap<String, Known> = [("/r/a.md".to_string(), entry(1, FileKind::Text))]
            .into_iter()
            .collect();
        let plan = plan(&known, &walk);
        assert_eq!(plan.changed.len(), 1);
        assert_eq!(plan.changed[0].id, 1);
        assert_eq!(plan.unchanged, 0);
    }

    #[test]
    fn times_before_1970_do_not_panic() {
        // Windows stores times in steps of 100 ns, so the test uses a multiple of 100.
        assert_eq!(system_time_ns(UNIX_EPOCH + Duration::from_nanos(700)), 700);
        assert_eq!(
            system_time_ns(UNIX_EPOCH - Duration::from_secs(5)),
            -5_000_000_000
        );
    }

    #[test]
    fn fractional_times_match_on_size_and_time_alone() {
        let gone = [shape("a.txt", 5, 1_000_000_001)];
        let fresh = [shape("c.txt", 5, 1_000_000_001)];
        assert_eq!(pair_moves(&gone, &fresh), vec![(0, 0)]);
    }

    #[test]
    fn whole_second_times_need_the_same_name() {
        let gone = [shape("a.txt", 5, 2_000_000_000)];
        assert!(pair_moves(&gone, &[shape("c.txt", 5, 2_000_000_000)]).is_empty());
        assert_eq!(
            pair_moves(&gone, &[shape("a.txt", 5, 2_000_000_000)]),
            vec![(0, 0)]
        );
    }

    #[test]
    fn two_candidates_on_either_side_pair_with_nothing() {
        let gone = [
            shape("a.txt", 5, 1_000_000_001),
            shape("b.txt", 5, 1_000_000_001),
        ];
        let fresh = [shape("c.txt", 5, 1_000_000_001)];
        assert!(pair_moves(&gone, &fresh).is_empty());
    }

    #[test]
    fn empty_files_never_match() {
        let gone = [shape("e.txt", 0, 1_000_000_001)];
        assert!(pair_moves(&gone, &[shape("f.txt", 0, 1_000_000_001)]).is_empty());
    }
}
