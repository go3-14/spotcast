//! The user's settings: whether text and photos are read, how indexing behaves on battery,
//! and which folders below a chosen folder are left out.
//!
//! They live in the `settings` table, as `settings.rs` describes. The engine reads them once
//! at start and keeps them in memory. A change is checked as a whole before anything is
//! written, so a bad value leaves every setting as it was.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use rusqlite::{Connection, Transaction};

use crate::error::{Error, Result};
use crate::queue::MIN_LIMIT_MB;
use crate::settings;

const CONTENTS_KEY: &str = "contents";
const PHOTOS_KEY: &str = "photos";
const BATTERY_KEY: &str = "battery";
/// The index size limit in megabytes. Missing means no limit.
const MAX_INDEX_KEY: &str = "max_index_mb";
/// Each excluded folder is one row. Its key is this prefix followed by the folder's path.
const EXCLUDED_PREFIX: &str = "excluded:";

/// What indexing does on battery power.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Battery {
    /// Rest three times as long as the work takes. The default.
    #[default]
    Slow,
    /// Claim no work at all until the power is back.
    Pause,
    /// Work without resting.
    Normal,
}

impl Battery {
    pub fn as_str(self) -> &'static str {
        match self {
            Battery::Slow => "slow",
            Battery::Pause => "pause",
            Battery::Normal => "normal",
        }
    }
}

impl FromStr for Battery {
    type Err = Error;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        Ok(match s {
            "slow" => Battery::Slow,
            "pause" => Battery::Pause,
            "normal" => Battery::Normal,
            _ => return Err(Error::invalid("battery must be slow, pause or normal")),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserSettings {
    /// Read the text of files.
    pub contents: bool,
    /// Index photos.
    pub photos: bool,
    pub battery: Battery,
    /// Absolute folder paths below a chosen folder that are not indexed. Sorted.
    pub excluded: Vec<String>,
    /// The most space the index may use, in megabytes. None for no limit.
    pub max_index_mb: Option<u64>,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            contents: true,
            photos: true,
            battery: Battery::Slow,
            excluded: Vec::new(),
            max_index_mb: None,
        }
    }
}

/// A change asked for by a client. A field that is None is left as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Change {
    pub contents: Option<bool>,
    pub photos: Option<bool>,
    pub battery: Option<String>,
    /// The whole new list of excluded folders.
    pub excluded: Option<Vec<String>>,
    /// The index size limit in megabytes. `Some(None)` removes the limit.
    pub max_index_mb: Option<Option<u64>>,
}

/// Reads the settings. A missing key has its default, and a stored value that is not
/// understood also gets its default rather than stopping the engine.
pub fn load(conn: &Connection) -> Result<UserSettings> {
    let flag = |key| -> Result<Option<bool>> { Ok(settings::get(conn, key)?.map(|v| v != "0")) };
    let defaults = UserSettings::default();
    let battery = settings::get(conn, BATTERY_KEY)?
        .and_then(|v| v.parse().ok())
        .unwrap_or(defaults.battery);
    let mut stmt = conn.prepare(
        "SELECT substr(key, ?1) FROM settings WHERE substr(key, 1, ?2) = ?3 ORDER BY key",
    )?;
    let prefix_len = EXCLUDED_PREFIX.chars().count();
    let excluded = stmt
        .query_map(
            (
                i64::try_from(prefix_len + 1).unwrap_or(i64::MAX),
                i64::try_from(prefix_len).unwrap_or(i64::MAX),
                EXCLUDED_PREFIX,
            ),
            |row| row.get::<_, String>(0),
        )?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    // A stored limit that is not a number, or is under the smallest, is no limit rather
    // than a stopped engine.
    let max_index_mb = settings::get(conn, MAX_INDEX_KEY)?
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|mb| *mb >= MIN_LIMIT_MB);
    Ok(UserSettings {
        contents: flag(CONTENTS_KEY)?.unwrap_or(defaults.contents),
        photos: flag(PHOTOS_KEY)?.unwrap_or(defaults.photos),
        battery,
        excluded,
        max_index_mb,
    })
}

impl UserSettings {
    /// The settings that `change` would give. Nothing is written, and the first
    /// problem found is returned, so a change is all or nothing. `chosen` lists the
    /// chosen folders, which the excluded folders must lie inside.
    pub fn with_change(&self, change: &Change, chosen: &[String]) -> Result<UserSettings> {
        let mut next = self.clone();
        if let Some(contents) = change.contents {
            next.contents = contents;
        }
        if let Some(photos) = change.photos {
            next.photos = photos;
        }
        if let Some(battery) = &change.battery {
            next.battery = battery.parse()?;
        }
        if let Some(limit) = change.max_index_mb {
            if limit.is_some_and(|mb| mb < MIN_LIMIT_MB) {
                return Err(Error::invalid(
                    "the index limit must be at least 100 MB, or off to have no limit",
                ));
            }
            next.max_index_mb = limit;
        }
        if let Some(excluded) = &change.excluded {
            let mut checked = excluded
                .iter()
                .map(|path| check_exclusion(path, chosen))
                .collect::<Result<Vec<String>>>()?;
            checked.sort();
            checked.dedup();
            next.excluded = checked;
        }
        Ok(next)
    }

    /// Writes every setting, in the caller's transaction.
    pub fn save(&self, tx: &Transaction<'_>) -> Result<()> {
        let flag = |value: bool| if value { "1" } else { "0" };
        settings::set(tx, CONTENTS_KEY, flag(self.contents))?;
        settings::set(tx, PHOTOS_KEY, flag(self.photos))?;
        settings::set(tx, BATTERY_KEY, self.battery.as_str())?;
        match self.max_index_mb {
            Some(mb) => settings::set(tx, MAX_INDEX_KEY, &mb.to_string())?,
            None => {
                tx.execute("DELETE FROM settings WHERE key = ?1", [MAX_INDEX_KEY])?;
            }
        }
        tx.execute(
            "DELETE FROM settings WHERE substr(key, 1, ?1) = ?2",
            (
                i64::try_from(EXCLUDED_PREFIX.chars().count()).unwrap_or(i64::MAX),
                EXCLUDED_PREFIX,
            ),
        )?;
        for path in &self.excluded {
            settings::set(tx, &format!("{EXCLUDED_PREFIX}{path}"), "1")?;
        }
        Ok(())
    }
}

/// Checks one excluded folder and returns it in the form the scanner compares with.
/// The path must be absolute, without `.` or `..`, and lie strictly inside a chosen
/// folder. A folder that does not exist yet is allowed. Repeated and trailing
/// separators are dropped, so the comparison is by whole components.
pub fn check_exclusion(raw: &str, chosen: &[String]) -> Result<String> {
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(Error::invalid(
            "an excluded folder must be an absolute path",
        ));
    }
    // Checked in the text, because `components` would drop a `.` part without a word.
    if raw
        .split(['/', '\\'])
        .any(|part| part == "." || part == "..")
    {
        return Err(Error::invalid(
            "an excluded folder must not contain `..` or `.`",
        ));
    }
    let clean: PathBuf = path.components().collect();
    let inside_some = chosen.iter().any(|root| {
        let root = Path::new(root);
        clean.starts_with(root) && clean != root
    });
    if chosen.iter().any(|root| Path::new(root) == clean) {
        return Err(Error::invalid(
            "that is a chosen folder. Remove it with `folders remove` instead of excluding it",
        ));
    }
    if !inside_some {
        return Err(Error::invalid(
            "an excluded folder must be inside a chosen folder",
        ));
    }
    clean
        .to_str()
        .map(str::to_string)
        .ok_or_else(|| Error::invalid("the folder path is not valid Unicode"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_support::temp_db;

    /// A path as this system writes it. Windows needs a drive for a path to be absolute.
    fn os(path: &str) -> String {
        if cfg!(windows) && path.starts_with('/') {
            format!("C:{}", path.replace('/', "\\"))
        } else {
            path.to_string()
        }
    }

    fn chosen() -> Vec<String> {
        vec![os("/data/docs")]
    }

    #[test]
    fn defaults_are_read_everything_and_slow_on_battery() {
        let (dir, db) = temp_db();
        let loaded = load(&db.reader().unwrap()).unwrap();
        assert_eq!(loaded, UserSettings::default());
        assert!(loaded.contents && loaded.photos);
        assert_eq!(loaded.battery, Battery::Slow);
        drop(db);
        drop(dir);
    }

    #[test]
    fn saved_settings_load_back_unchanged() {
        let (dir, db) = temp_db();
        let wanted = UserSettings {
            contents: false,
            photos: false,
            battery: Battery::Pause,
            excluded: vec!["/data/docs/a".to_string(), "/data/docs/b c".to_string()],
            max_index_mb: Some(2000),
        };
        db.write(|tx| wanted.save(tx)).unwrap();
        assert_eq!(load(&db.reader().unwrap()).unwrap(), wanted);
        // Saving again with fewer exclusions removes the old rows.
        let fewer = UserSettings {
            excluded: vec!["/data/docs/b c".to_string()],
            ..wanted.clone()
        };
        db.write(|tx| fewer.save(tx)).unwrap();
        assert_eq!(load(&db.reader().unwrap()).unwrap(), fewer);
        drop(db);
        drop(dir);
    }

    #[test]
    fn the_index_limit_is_at_least_a_hundred_megabytes_or_off() {
        let before = UserSettings::default();
        assert_eq!(before.max_index_mb, None);
        let set = |mb| Change {
            max_index_mb: Some(mb),
            ..Change::default()
        };
        let after = before.with_change(&set(Some(100)), &[]).unwrap();
        assert_eq!(after.max_index_mb, Some(100));
        let err = before.with_change(&set(Some(99)), &[]).unwrap_err();
        assert!(err.to_string().contains("100 MB"), "{err}");
        let off = after.with_change(&set(None), &[]).unwrap();
        assert_eq!(off.max_index_mb, None);
    }

    #[test]
    fn a_stored_limit_that_is_too_small_or_not_a_number_is_no_limit() {
        let (dir, db) = temp_db();
        db.write(|tx| settings::set(tx, MAX_INDEX_KEY, "99"))
            .unwrap();
        assert_eq!(load(&db.reader().unwrap()).unwrap().max_index_mb, None);
        db.write(|tx| settings::set(tx, MAX_INDEX_KEY, "lots"))
            .unwrap();
        assert_eq!(load(&db.reader().unwrap()).unwrap().max_index_mb, None);
        db.write(|tx| settings::set(tx, MAX_INDEX_KEY, "100"))
            .unwrap();
        assert_eq!(load(&db.reader().unwrap()).unwrap().max_index_mb, Some(100));
        drop(db);
        drop(dir);
    }

    #[test]
    fn an_unknown_stored_battery_value_gets_the_default() {
        let (dir, db) = temp_db();
        db.write(|tx| settings::set(tx, BATTERY_KEY, "sometimes"))
            .unwrap();
        assert_eq!(load(&db.reader().unwrap()).unwrap().battery, Battery::Slow);
        drop(db);
        drop(dir);
    }

    #[test]
    fn a_change_touches_only_the_given_fields() {
        let before = UserSettings::default();
        let after = before
            .with_change(
                &Change {
                    photos: Some(false),
                    ..Change::default()
                },
                &chosen(),
            )
            .unwrap();
        assert!(after.contents);
        assert!(!after.photos);
        assert_eq!(after.battery, Battery::Slow);
    }

    #[test]
    fn a_bad_battery_value_changes_nothing() {
        let before = UserSettings::default();
        let change = Change {
            contents: Some(false),
            battery: Some("fast".into()),
            ..Change::default()
        };
        let err = before.with_change(&change, &chosen()).unwrap_err();
        assert!(err.to_string().contains("battery must be"), "{err}");
        assert_eq!(before, UserSettings::default());
    }

    #[test]
    fn bad_exclusions_are_refused_and_nothing_else_changes() {
        let before = UserSettings::default();
        for bad in [
            "relative/dir",
            "/data/docs/../other",
            "/data/docs/./x",
            "/elsewhere/x",
            "/data/docs",
            "/data/docsx",
        ] {
            let change = Change {
                contents: Some(false),
                excluded: Some(vec![os(bad)]),
                ..Change::default()
            };
            assert!(
                matches!(
                    before.with_change(&change, &chosen()),
                    Err(Error::Invalid(_))
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn exclusions_compare_whole_components() {
        // "/data/docs/bc" is not inside "/data/docs/b", and is inside "/data/docs".
        assert_eq!(
            check_exclusion(&os("/data/docs/b/"), &chosen()).unwrap(),
            os("/data/docs/b")
        );
        assert_eq!(
            check_exclusion(&os("/data/docs//bc"), &chosen()).unwrap(),
            os("/data/docs/bc")
        );
        let with_b = vec![os("/data/docs/b")];
        assert!(check_exclusion(&os("/data/docs/bc"), &with_b).is_err());
    }

    #[test]
    fn a_folder_that_does_not_exist_yet_may_be_excluded() {
        assert!(check_exclusion(&os("/data/docs/not/yet/there"), &chosen()).is_ok());
    }

    #[test]
    fn the_list_is_sorted_and_without_repeats() {
        let before = UserSettings::default();
        let change = Change {
            excluded: Some(vec![
                os("/data/docs/z"),
                os("/data/docs/a"),
                os("/data/docs/z/"),
            ]),
            ..Change::default()
        };
        let after = before.with_change(&change, &chosen()).unwrap();
        assert_eq!(after.excluded, vec![os("/data/docs/a"), os("/data/docs/z")]);
    }
}
