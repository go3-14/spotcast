//! The photo index file: one SQLite file holding the photo vectors and the settings
//! they were made with.
//!
//! The engine database replaces this module in Phase 2.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS photos (
    path TEXT PRIMARY KEY,
    size INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL,
    vector BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

/// The size and modification time that decide whether a photo must be embedded again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileState {
    pub size: i64,
    /// Nanoseconds since the Unix epoch; negative before it.
    pub mtime_ns: i64,
}

/// One photo to add or replace.
pub struct Upsert<'a> {
    pub path: &'a str,
    pub state: FileState,
    pub vector: &'a [f32],
}

/// The model, photo precision and vector length an index was made with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub model: String,
    pub photo_precision: String,
    pub dim: usize,
}

pub struct Store {
    path: PathBuf,
    conn: Connection,
}

impl Store {
    /// Opens the index for reading and writing, creating it if needed.
    /// On Unix the file is made readable only by its owner (0600) and a folder this
    /// creates is 0700.
    pub fn create_or_open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            create_private_dir(dir)?;
        }
        create_private_file(path)?;
        let conn = Connection::open(path)
            .with_context(|| format!("cannot open index {}", path.display()))?;
        conn.execute_batch(SCHEMA)
            .with_context(|| format!("cannot prepare index {}", path.display()))?;
        Ok(Self {
            path: path.to_path_buf(),
            conn,
        })
    }

    /// Opens an existing index read-only. Returns `None` if there is no such file.
    pub fn open_read_only(path: &Path) -> Result<Option<Self>> {
        if !path.is_file() {
            return Ok(None);
        }
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("cannot open index {}", path.display()))?;
        Ok(Some(Self {
            path: path.to_path_buf(),
            conn,
        }))
    }

    pub fn settings(&self) -> Result<Option<Settings>> {
        let get = |key: &str| -> rusqlite::Result<Option<String>> {
            self.conn
                .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                    r.get(0)
                })
                .optional()
        };
        let (Some(model), Some(photo_precision), Some(dim)) =
            (get("model")?, get("photo_precision")?, get("dim")?)
        else {
            return Ok(None);
        };
        let dim = dim
            .parse()
            .with_context(|| format!("the settings in {} are corrupt", self.path.display()))?;
        Ok(Some(Settings {
            model,
            photo_precision,
            dim,
        }))
    }

    /// Refuses to continue if the index was made with another model or photo precision.
    /// Text precision does not matter: the text and photo halves only have to share a model.
    pub fn check_model(&self, model: &str, photo_precision: &str) -> Result<()> {
        if let Some(s) = self.settings()?
            && (s.model != model || s.photo_precision != photo_precision)
        {
            bail!(
                "the index {} was made with {} (photo precision {}), but this run uses {} (photo precision {}). \
                 Vectors from different models or photo precisions cannot be compared; use another --index file",
                self.path.display(),
                s.model,
                s.photo_precision,
                model,
                photo_precision
            );
        }
        Ok(())
    }

    /// Stores the settings if the index has none yet. Refuses if they differ.
    pub fn write_settings(&mut self, model: &str, photo_precision: &str, dim: usize) -> Result<()> {
        self.check_model(model, photo_precision)?;
        if let Some(s) = self.settings()? {
            if s.dim != dim {
                bail!(
                    "the index {} stores {}-number vectors, but the model makes {}-number vectors",
                    self.path.display(),
                    s.dim,
                    dim
                );
            }
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        for (key, value) in [
            ("model", model.to_string()),
            ("photo_precision", photo_precision.to_string()),
            ("dim", dim.to_string()),
        ] {
            tx.execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
                params![key, value],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The size and modification time of every stored photo, by path.
    pub fn entries(&self) -> Result<HashMap<String, FileState>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, size, mtime_ns FROM photos")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                FileState {
                    size: r.get(1)?,
                    mtime_ns: r.get(2)?,
                },
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<HashMap<_, _>>>()?)
    }

    pub fn photo_count(&self) -> Result<u64> {
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM photos", [], |r| r.get(0))?;
        Ok(n as u64)
    }

    /// Writes the upserts and deletes in one transaction.
    pub fn save(&mut self, upserts: &[Upsert<'_>], deletes: &[&str]) -> Result<()> {
        if upserts.is_empty() && deletes.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT OR REPLACE INTO photos (path, size, mtime_ns, vector) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for u in upserts {
                let mut bytes = Vec::with_capacity(u.vector.len() * 4);
                for x in u.vector {
                    bytes.extend_from_slice(&x.to_le_bytes());
                }
                insert.execute(params![u.path, u.state.size, u.state.mtime_ns, bytes])?;
            }
            let mut delete = tx.prepare_cached("DELETE FROM photos WHERE path = ?1")?;
            for path in deletes {
                delete.execute([path])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Calls `f` with the path and raw little-endian vector bytes of every photo.
    /// The bytes are borrowed from SQLite, so nothing is copied.
    pub fn for_each_vector(&self, mut f: impl FnMut(&str, &[u8]) -> Result<()>) -> Result<()> {
        let mut stmt = self.conn.prepare("SELECT path, vector FROM photos")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let path = row.get_ref(0)?.as_str()?;
            let vector = row.get_ref(1)?.as_blob()?;
            f(path, vector)?;
        }
        Ok(())
    }
}

fn create_private_dir(dir: &Path) -> Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    set_dir_mode(&mut builder);
    builder
        .create(dir)
        .with_context(|| format!("cannot create folder {}", dir.display()))
}

fn create_private_file(path: &Path) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    set_file_mode(&mut options);
    match options.open(path) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e).with_context(|| format!("cannot create index {}", path.display())),
    }
}

#[cfg(unix)]
fn set_dir_mode(builder: &mut fs::DirBuilder) {
    use std::os::unix::fs::DirBuilderExt;
    builder.mode(0o700);
}

#[cfg(not(unix))]
fn set_dir_mode(_builder: &mut fs::DirBuilder) {}

#[cfg(unix)]
fn set_file_mode(options: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(0o600);
}

#[cfg(not(unix))]
fn set_file_mode(_options: &mut OpenOptions) {}
