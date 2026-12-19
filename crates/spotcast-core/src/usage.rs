//! What the user has opened, and how recently. Each open adds one point to a score that
//! halves every 14 days, so an app used every day outranks one used once last month.
//!
//! Scores are stored as they were at `used_at`. A score is worked out for a moment
//! later with `Usage::score_at`, so nothing has to be rewritten each day.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension};

use crate::error::Result;

/// The time for a score to halve.
pub const HALF_LIFE_SECONDS: i64 = 14 * 24 * 60 * 60;
/// Rows kept per kind. When a record makes more, the lowest current scores go.
pub const MAX_ROWS_PER_KIND: usize = 2_000;

/// What a usage row is about. The text is what the database stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    App,
    File,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::App => "app",
            Kind::File => "file",
        }
    }

    pub fn parse(text: &str) -> Option<Kind> {
        match text {
            "app" => Some(Kind::App),
            "file" => Some(Kind::File),
            _ => None,
        }
    }
}

/// A stored score and the time it was made, in unix seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Usage {
    pub score: f64,
    pub used_at: i64,
}

impl Usage {
    /// The score at `now`. A `now` before `used_at` (the clock went back) counts as no
    /// time passed.
    pub fn score_at(&self, now: i64) -> f64 {
        self.score * decay(now.saturating_sub(self.used_at))
    }
}

/// The factor that a score keeps after `age_seconds`.
fn decay(age_seconds: i64) -> f64 {
    let age = age_seconds.max(0) as f64;
    0.5f64.powf(age / HALF_LIFE_SECONDS as f64)
}

/// Adds one open of `key` at time `now`, and returns the new usage. Also keeps the table
/// at `MAX_ROWS_PER_KIND` rows for `kind`.
pub fn record(conn: &Connection, kind: Kind, key: &str, now: i64) -> Result<Usage> {
    let previous: Option<(f64, i64)> = conn
        .query_row(
            "SELECT score, used_at FROM usage WHERE kind = ?1 AND key = ?2",
            (kind.as_str(), key),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let carried = previous.map_or(0.0, |(score, used_at)| {
        Usage { score, used_at }.score_at(now)
    });
    let usage = Usage {
        score: carried + 1.0,
        used_at: now,
    };
    conn.execute(
        "INSERT INTO usage (kind, key, score, used_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (kind, key) DO UPDATE SET score = excluded.score, used_at = excluded.used_at",
        (kind.as_str(), key, usage.score, usage.used_at),
    )?;
    prune(conn, kind, now)?;
    Ok(usage)
}

/// Removes the rows with the lowest current scores, if there are too many.
fn prune(conn: &Connection, kind: Kind, now: i64) -> Result<()> {
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM usage WHERE kind = ?1",
        [kind.as_str()],
        |row| row.get(0),
    )?;
    let extra = (count as usize).saturating_sub(MAX_ROWS_PER_KIND);
    if extra == 0 {
        return Ok(());
    }
    // Scores decay by time, not by row, so they are compared in Rust.
    let mut rows = load(conn, kind)?
        .into_iter()
        .map(|(key, usage)| (usage.score_at(now), key))
        .collect::<Vec<_>>();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for (_, key) in rows.into_iter().take(extra) {
        conn.execute(
            "DELETE FROM usage WHERE kind = ?1 AND key = ?2",
            (kind.as_str(), key),
        )?;
    }
    Ok(())
}

/// Deletes the usage of files whose path is no longer in the index, such as the files of a
/// folder the user removed. Returns the paths that were deleted. Call it in the same
/// transaction as the removal, so no usage is left for a file that is gone.
pub fn forget_missing_files(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT key FROM usage WHERE kind = 'file' AND key NOT IN (SELECT path FROM files)",
    )?;
    let keys = stmt
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    drop(stmt);
    conn.execute(
        "DELETE FROM usage WHERE kind = 'file' AND key NOT IN (SELECT path FROM files)",
        [],
    )?;
    Ok(keys)
}

/// Every stored usage of `kind`, by key.
pub fn load(conn: &Connection, kind: Kind) -> Result<HashMap<String, Usage>> {
    let mut stmt = conn.prepare_cached("SELECT key, score, used_at FROM usage WHERE kind = ?1")?;
    let rows = stmt.query_map([kind.as_str()], |row| {
        Ok((
            row.get::<_, String>(0)?,
            Usage {
                score: row.get(1)?,
                used_at: row.get(2)?,
            },
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<HashMap<_, _>>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_support::temp_db;

    const DAY: i64 = 24 * 60 * 60;

    #[test]
    fn a_score_halves_every_fourteen_days() {
        let usage = Usage {
            score: 8.0,
            used_at: 1_000,
        };
        assert_eq!(usage.score_at(1_000), 8.0);
        assert!((usage.score_at(1_000 + 14 * DAY) - 4.0).abs() < 1e-9);
        assert!((usage.score_at(1_000 + 28 * DAY) - 2.0).abs() < 1e-9);
    }

    #[test]
    fn a_clock_that_went_back_does_not_grow_the_score() {
        let usage = Usage {
            score: 3.0,
            used_at: 1_000 * DAY,
        };
        assert_eq!(usage.score_at(999 * DAY), 3.0);
    }

    #[test]
    fn recording_adds_one_to_the_decayed_score() {
        let (_dir, db) = temp_db();
        db.write(|tx| {
            let first = record(tx, Kind::App, "foo.desktop", 0)?;
            assert_eq!(
                first,
                Usage {
                    score: 1.0,
                    used_at: 0
                }
            );
            let second = record(tx, Kind::App, "foo.desktop", 14 * DAY)?;
            assert!((second.score - 1.5).abs() < 1e-9);
            assert_eq!(second.used_at, 14 * DAY);
            // A record in the past does not decay the score backwards.
            let third = record(tx, Kind::App, "foo.desktop", 0)?;
            assert!((third.score - 2.5).abs() < 1e-9);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn kinds_are_kept_apart() {
        let (_dir, db) = temp_db();
        db.write(|tx| {
            record(tx, Kind::App, "same", 0)?;
            record(tx, Kind::File, "same", 0)?;
            record(tx, Kind::File, "same", 0)?;
            Ok(())
        })
        .unwrap();
        let conn = db.reader().unwrap();
        assert_eq!(load(&conn, Kind::App).unwrap()["same"].score, 1.0);
        assert_eq!(load(&conn, Kind::File).unwrap()["same"].score, 2.0);
    }

    #[test]
    fn kind_text_round_trips_and_other_text_is_refused() {
        assert_eq!(Kind::parse(Kind::App.as_str()), Some(Kind::App));
        assert_eq!(Kind::parse(Kind::File.as_str()), Some(Kind::File));
        assert_eq!(Kind::parse("folder"), None);
        assert_eq!(Kind::parse("App"), None);
    }

    #[test]
    fn the_table_refuses_other_kinds() {
        let (_dir, db) = temp_db();
        let result = db.write(|tx| {
            tx.execute(
                "INSERT INTO usage (kind, key, score, used_at) VALUES ('folder', 'x', 1, 0)",
                [],
            )?;
            Ok(())
        });
        assert!(result.is_err());
    }

    #[test]
    fn only_the_lowest_scores_are_pruned() {
        let (_dir, db) = temp_db();
        // Fill the table directly, so the test is quick. Row i has score i + 1.
        db.write(|tx| {
            for i in 0..MAX_ROWS_PER_KIND {
                tx.execute(
                    "INSERT INTO usage (kind, key, score, used_at) VALUES ('app', ?1, ?2, 0)",
                    (format!("k{i:04}"), (i + 1) as f64),
                )?;
            }
            Ok(())
        })
        .unwrap();
        db.write(|tx| {
            // A new row takes the table to one over the limit, and the lowest one goes.
            record(tx, Kind::App, "new", 0)?;
            Ok(())
        })
        .unwrap();
        let conn = db.reader().unwrap();
        let rows = load(&conn, Kind::App).unwrap();
        assert_eq!(rows.len(), MAX_ROWS_PER_KIND);
        assert!(!rows.contains_key("k0000"));
        assert!(rows.contains_key("k0001"));
        assert!(rows.contains_key("new"));
    }

    #[test]
    fn pruning_uses_current_scores_not_stored_ones() {
        let (_dir, db) = temp_db();
        let now = 100 * 365 * DAY;
        db.write(|tx| {
            // Stored high, but last used long ago, so now it is the lowest.
            tx.execute(
                "INSERT INTO usage (kind, key, score, used_at) VALUES ('app', 'stale', 1000, 0)",
                [],
            )?;
            for i in 0..MAX_ROWS_PER_KIND {
                tx.execute(
                    "INSERT INTO usage (kind, key, score, used_at) VALUES ('app', ?1, 5, ?2)",
                    (format!("k{i:04}"), now),
                )?;
            }
            record(tx, Kind::App, "new", now)?;
            Ok(())
        })
        .unwrap();
        let conn = db.reader().unwrap();
        let rows = load(&conn, Kind::App).unwrap();
        assert!(!rows.contains_key("stale"));
        assert_eq!(rows.len(), MAX_ROWS_PER_KIND);
    }

    #[test]
    fn the_limit_is_per_kind() {
        let (_dir, db) = temp_db();
        db.write(|tx| {
            for i in 0..MAX_ROWS_PER_KIND {
                tx.execute(
                    "INSERT INTO usage (kind, key, score, used_at) VALUES ('file', ?1, 1, 0)",
                    [format!("f{i}")],
                )?;
            }
            record(tx, Kind::App, "a", 0)?;
            Ok(())
        })
        .unwrap();
        let conn = db.reader().unwrap();
        assert_eq!(load(&conn, Kind::File).unwrap().len(), MAX_ROWS_PER_KIND);
        assert_eq!(load(&conn, Kind::App).unwrap().len(), 1);
    }
}
