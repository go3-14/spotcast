//! What the user has opened, kept in memory for ranking and written to the database.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use rusqlite::Connection;
use spotcast_core::usage::{self, Kind, Usage};
use spotcast_core::{Database, Result};

/// The usage of applications and of files, by key.
#[derive(Debug, Default, Clone)]
pub(crate) struct Maps {
    pub apps: HashMap<String, Usage>,
    pub files: HashMap<String, Usage>,
}

pub(crate) struct Usages {
    maps: RwLock<Arc<Maps>>,
}

impl Usages {
    /// Loads the usage from the database, at start.
    pub(crate) fn load(conn: &Connection) -> Result<Self> {
        Ok(Usages {
            maps: RwLock::new(Arc::new(load_maps(conn)?)),
        })
    }

    /// The usage as it is now. Never waits for a record that is being written.
    pub(crate) fn snapshot(&self) -> Arc<Maps> {
        self.maps
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Drops the usage of files that were removed from the index. Call it after the
    /// database has deleted their rows.
    pub(crate) fn forget_files(&self, paths: &[String]) {
        if paths.is_empty() {
            return;
        }
        let mut guard = self.maps.write().unwrap_or_else(PoisonError::into_inner);
        let maps = Arc::make_mut(&mut *guard);
        for path in paths {
            maps.files.remove(path);
        }
    }

    /// Writes one open to the database and to memory. `now` is unix seconds.
    pub(crate) fn record(&self, db: &Database, kind: Kind, key: &str, now: i64) -> Result<()> {
        let usage = db.write(|tx| usage::record(tx, kind, key, now))?;
        let mut guard = self.maps.write().unwrap_or_else(PoisonError::into_inner);
        let maps = Arc::make_mut(&mut *guard);
        let table = match kind {
            Kind::App => &mut maps.apps,
            Kind::File => &mut maps.files,
        };
        table.insert(key.to_string(), usage);
        // The database drops its lowest rows when there are too many. Read them again, so
        // that memory holds the same rows.
        if table.len() > usage::MAX_ROWS_PER_KIND {
            *guard = Arc::new(load_maps(&db.reader()?)?);
        }
        Ok(())
    }
}

fn load_maps(conn: &Connection) -> Result<Maps> {
    Ok(Maps {
        apps: usage::load(conn, Kind::App)?,
        files: usage::load(conn, Kind::File)?,
    })
}
