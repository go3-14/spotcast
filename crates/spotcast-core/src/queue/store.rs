//! The SQL behind the queue. Every update that belongs to one run is guarded by the
//! job's generation, so an old run can never touch a job that was queued again.

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::{ClaimedJob, FailedJob, QueueStatus};
use crate::error::Result;
use crate::files::FileEntry;
use crate::jobs::{JobKind, MISSING_LONG, MISSING_ONCE, MISSING_TWICE, PARKED_BELOW};

/// Seconds to wait after the first, second and third failure.
pub(super) const RETRY_DELAYS: [i64; 3] = [10, 60, 600];
/// The failure that makes a job final.
pub(super) const MAX_ATTEMPTS: u32 = 4;
pub(super) const ERROR_LIMIT: usize = 300;
pub(super) const STOPPED_MESSAGE: &str = "the engine stopped while working on this file";

/// Seconds before the next try, or `None` if the job has used all its attempts.
pub(super) fn retry_delay(attempts: u32) -> Option<i64> {
    if attempts >= MAX_ATTEMPTS {
        return None;
    }
    let index = usize::try_from(attempts.max(1) - 1).unwrap_or(0);
    RETRY_DELAYS.get(index).copied()
}

pub(super) fn trim_error(message: &str) -> String {
    message.chars().take(ERROR_LIMIT).collect()
}

fn kind_list(kinds: &[JobKind]) -> String {
    let names: Vec<String> = kinds.iter().map(|k| format!("'{}'", k.as_str())).collect();
    names.join(",")
}

const SELECT_JOB: &str = "SELECT j.id, j.kind, j.priority, j.attempts, j.generation, \
     f.id, f.folder_id, f.parent_id, f.path, f.name, f.kind, f.size, f.mtime_ns \
     FROM jobs j JOIN files f ON f.id = j.file_id";

struct Row {
    job: ClaimedJob,
    priority: i64,
}

fn read_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    let kind: String = row.get(1)?;
    let attempts: i64 = row.get(3)?;
    let size: i64 = row.get(11)?;
    let bad = |i: usize, v: i64| rusqlite::Error::IntegralValueOutOfRange(i, v);
    Ok(Row {
        priority: row.get(2)?,
        job: ClaimedJob {
            id: row.get(0)?,
            kind: kind
                .parse()
                .map_err(|_| rusqlite::Error::InvalidColumnName("kind".into()))?,
            // Claiming adds the try that is about to start.
            attempts: u32::try_from(attempts).map_err(|_| bad(3, attempts))? + 1,
            generation: row.get(4)?,
            file: FileEntry {
                id: row.get(5)?,
                folder_id: row.get(6)?,
                parent_id: row.get(7)?,
                path: row.get(8)?,
                name: row.get(9)?,
                kind: row.get(10)?,
                size: u64::try_from(size).map_err(|_| bad(11, size))?,
                mtime_ns: row.get(12)?,
            },
        },
    })
}

/// The next job to run. Jobs of unreachable folders are below the range it reads.
fn first_sql(kinds: &[JobKind]) -> String {
    format!(
        "{SELECT_JOB} WHERE j.state = 'queued' AND j.priority > {PARKED_BELOW} \
         AND j.not_before <= ?1 AND j.kind IN ({}) ORDER BY j.priority DESC, j.id LIMIT 1",
        kind_list(kinds)
    )
}

/// Picks the next batch and marks it running. `max_batch` gives the batch size for a kind.
pub(super) fn claim(
    tx: &Transaction<'_>,
    now: i64,
    kinds: &[JobKind],
    max_batch: impl Fn(JobKind) -> usize,
) -> Result<Vec<ClaimedJob>> {
    let sql = first_sql(kinds);
    let Some(first) = tx.query_row(&sql, [now], read_row).optional()? else {
        return Ok(Vec::new());
    };
    let mut batch = vec![first.job];
    // Only jobs that have never been tried share a batch. A tried job runs alone.
    let untried = batch[0].attempts == 1;
    let room = max_batch(batch[0].kind).max(1) - 1;
    if untried && room > 0 {
        let sql = format!(
            "{SELECT_JOB} WHERE j.state = 'queued' AND j.attempts = 0 AND j.kind = ?1 \
             AND j.priority = ?2 AND j.not_before <= ?3 AND j.id <> ?4 \
             ORDER BY j.id LIMIT ?5"
        );
        let mut stmt = tx.prepare_cached(&sql)?;
        let limit = i64::try_from(room).unwrap_or(i64::MAX);
        let rows = stmt.query_map(
            params![
                batch[0].kind.as_str(),
                first.priority,
                now,
                batch[0].id,
                limit
            ],
            read_row,
        )?;
        for row in rows {
            batch.push(row?.job);
        }
    }
    let mut mark = tx.prepare_cached(
        "UPDATE jobs SET state = 'running', attempts = attempts + 1 WHERE id = ?1",
    )?;
    for job in &batch {
        mark.execute([job.id])?;
    }
    Ok(batch)
}

/// True if the job row still exists and has not been queued again since the claim.
pub(super) fn is_current(tx: &Transaction<'_>, job: &ClaimedJob) -> Result<bool> {
    let mut stmt = tx.prepare_cached("SELECT 1 FROM jobs WHERE id = ?1 AND generation = ?2")?;
    Ok(stmt.exists(params![job.id, job.generation])?)
}

pub(super) fn delete(tx: &Transaction<'_>, id: i64) -> Result<()> {
    tx.execute("DELETE FROM jobs WHERE id = ?1", [id])?;
    Ok(())
}

/// Queues the job again at once, with no attempts counted. A run stops early only after it
/// saved something, so the job got further, and crashes far apart in a long job do not add
/// up. Work that kills the engine each time saves nothing and still runs out. Guarded by
/// the generation.
pub(super) fn unfinished(tx: &Transaction<'_>, job: &ClaimedJob) -> Result<()> {
    tx.execute(
        "UPDATE jobs SET state = 'queued', attempts = 0, not_before = 0, last_error = NULL \
         WHERE id = ?1 AND generation = ?2",
        params![job.id, job.generation],
    )?;
    Ok(())
}

/// Queues the job again to run at `until`, without counting the try.
pub(super) fn release(tx: &Transaction<'_>, job: &ClaimedJob, until: i64) -> Result<()> {
    tx.execute(
        "UPDATE jobs SET state = 'queued', attempts = attempts - 1, not_before = ?1 \
         WHERE id = ?2 AND generation = ?3",
        params![until, job.id, job.generation],
    )?;
    Ok(())
}

/// `release` for every running job. Only one batch runs at a time, so they are its jobs.
pub(super) fn release_running(tx: &Transaction<'_>, until: i64) -> Result<()> {
    tx.execute(
        "UPDATE jobs SET state = 'queued', attempts = max(attempts - 1, 0), not_before = ?1 \
         WHERE state = 'running'",
        [until],
    )?;
    Ok(())
}

/// `release` for a job whose file is not at its path. The wait grows with each look,
/// from one minute to ten and then an hour.
pub(super) fn release_missing(tx: &Transaction<'_>, job: &ClaimedJob, now: i64) -> Result<()> {
    tx.execute(
        "UPDATE jobs SET state = 'queued', attempts = attempts - 1, \
         not_before = ?1 + CASE WHEN last_error = ?4 THEN 600 \
           WHEN last_error IN (?5, ?6) THEN 3600 ELSE 60 END, \
         last_error = CASE WHEN last_error = ?4 THEN ?5 \
           WHEN last_error IN (?5, ?6) THEN ?6 ELSE ?4 END \
         WHERE id = ?2 AND generation = ?3",
        params![
            now,
            job.id,
            job.generation,
            MISSING_ONCE,
            MISSING_TWICE,
            MISSING_LONG
        ],
    )?;
    Ok(())
}

/// Queues the job again after a delay, or marks it failed. Does nothing if the job
/// was queued again or removed in the meantime.
pub(super) fn mark_failed(
    tx: &Transaction<'_>,
    job: &ClaimedJob,
    permanent: bool,
    now: i64,
    message: &str,
) -> Result<()> {
    let delay = if permanent {
        None
    } else {
        retry_delay(job.attempts)
    };
    let message = trim_error(message);
    match delay {
        Some(delay) => tx.execute(
            "UPDATE jobs SET state = 'queued', not_before = ?1, last_error = ?2 \
             WHERE id = ?3 AND generation = ?4",
            params![now + delay, message, job.id, job.generation],
        )?,
        None => tx.execute(
            "UPDATE jobs SET state = 'failed', last_error = ?1 WHERE id = ?2 AND generation = ?3",
            params![message, job.id, job.generation],
        )?,
    };
    Ok(())
}

/// Puts jobs left running by a stopped engine back in the queue, or fails them if they
/// have used all their attempts. Returns how many there were.
pub(super) fn recover(tx: &Transaction<'_>, now: i64) -> Result<usize> {
    let failed = tx.execute(
        "UPDATE jobs SET state = 'failed', last_error = ?1 WHERE state = 'running' AND attempts >= ?2",
        params![STOPPED_MESSAGE, MAX_ATTEMPTS],
    )?;
    let [first, second, third] = RETRY_DELAYS;
    let queued = tx.execute(
        "UPDATE jobs SET state = 'queued', not_before = ?1 + \
           CASE WHEN attempts <= 1 THEN ?2 WHEN attempts = 2 THEN ?3 ELSE ?4 END \
         WHERE state = 'running'",
        params![now, first, second, third],
    )?;
    Ok(failed + queued)
}

/// The earliest time a queued job with a handler becomes due.
pub(super) fn next_due(conn: &Connection, kinds: &[JobKind]) -> Result<Option<i64>> {
    let sql = format!(
        "SELECT min(not_before) FROM jobs \
         WHERE state = 'queued' AND priority > {PARKED_BELOW} AND kind IN ({})",
        kind_list(kinds)
    );
    Ok(conn.query_row(&sql, [], |row| row.get(0))?)
}

/// Jobs of one kind that are queued or running, blocked or not. Those of unreachable
/// folders do not count.
pub(super) fn left(conn: &Connection, kind: JobKind) -> Result<u64> {
    let n: i64 = conn.query_row(
        &format!(
            "SELECT count(*) FROM jobs WHERE kind = ?1 AND state IN ('queued', 'running') \
             AND priority > {PARKED_BELOW}"
        ),
        [kind.as_str()],
        |row| row.get(0),
    )?;
    Ok(u64::try_from(n).unwrap_or(0))
}

/// One pass over the table. The count of jobs is small next to the work each one does.
pub(super) fn counts(conn: &Connection, not_ready: &[JobKind]) -> Result<QueueStatus> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT state, attempts > 0, kind, count(*), priority <= {PARKED_BELOW} \
         FROM jobs GROUP BY 1, 2, 3, 5"
    ))?;
    let mut rows = stmt.query([])?;
    let mut status = QueueStatus::default();
    while let Some(row) = rows.next()? {
        let state: String = row.get(0)?;
        let tried: bool = row.get(1)?;
        let kind: String = row.get(2)?;
        let count = u64::try_from(row.get::<_, i64>(3)?).unwrap_or(0);
        let kind = kind.parse::<JobKind>().ok();
        if row.get(4)? && state == "queued" {
            status.blocked += count;
            continue;
        }
        if kind == Some(JobKind::Embed) {
            // Meaning jobs have their own count, and a failed one is not a failed file.
            match state.as_str() {
                "queued" => status.waiting_meaning += count,
                "failed" => status.failed_meaning += count,
                _ => {}
            }
            continue;
        }
        if kind == Some(JobKind::ImageText) && state == "queued" {
            // Text in pictures has its own count, so a missing reader is not work left.
            status.waiting_image_text += count;
            continue;
        }
        if kind == Some(JobKind::ScannedPdf) && state == "queued" {
            // Scanned pages have their own count too, for the same reason.
            status.waiting_scanned_pdf += count;
            continue;
        }
        let blocked = kind.is_some_and(|k| not_ready.contains(&k));
        match (state.as_str(), tried, blocked) {
            ("queued", _, true) => status.blocked += count,
            ("queued", false, false) => status.waiting += count,
            ("queued", true, false) => status.retrying += count,
            ("running", _, _) => status.running += count,
            ("failed", _, _) => status.failed += count,
            _ => {}
        }
        if state == "queued" && kind == Some(JobKind::Image) {
            status.waiting_images += count;
        }
    }
    Ok(status)
}

pub(super) fn failures(conn: &Connection, limit: usize) -> Result<Vec<FailedJob>> {
    let mut stmt = conn.prepare_cached(
        "SELECT j.file_id, f.path, j.kind, j.attempts, coalesce(j.last_error, '') \
         FROM jobs j JOIN files f ON f.id = j.file_id \
         WHERE j.state = 'failed' AND j.kind <> 'embed' ORDER BY j.id LIMIT ?1",
    )?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = stmt.query_map([limit], |row| {
        let kind: String = row.get(2)?;
        let attempts: i64 = row.get(3)?;
        Ok((
            kind.parse::<JobKind>().ok(),
            FailedJob {
                file_id: row.get(0)?,
                path: row.get(1)?,
                // Placeholder, replaced below once the kind is known.
                kind: JobKind::Text,
                attempts: u32::try_from(attempts).unwrap_or(0),
                error: row.get(4)?,
            },
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (kind, mut failed) = row?;
        if let Some(kind) = kind {
            failed.kind = kind;
            out.push(failed);
        }
    }
    Ok(out)
}

pub(super) fn retry_failed(tx: &Transaction<'_>) -> Result<u64> {
    let n = tx.execute(
        "UPDATE jobs SET state = 'queued', attempts = 0, not_before = 0, last_error = NULL \
         WHERE state = 'failed'",
        [],
    )?;
    Ok(n as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_support::temp_db;

    /// The claim must walk the index in order, however many jobs there are.
    #[test]
    fn the_claim_reads_the_index_in_order_and_never_sorts() {
        let (_dir, db) = temp_db();
        db.write(|tx| {
            tx.execute_batch(
                "INSERT INTO folders (path, added_at) VALUES ('/f', 0); \
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100000) \
                 INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                 SELECT 1, '/f/' || i, i, 'text', 1, 1 FROM n; \
                 INSERT INTO jobs (file_id, kind) SELECT id, 'text' FROM files;",
            )?;
            crate::jobs::park(tx, 1, true)?;
            Ok(())
        })
        .unwrap();
        let conn = db.reader().unwrap();
        let sql = format!("EXPLAIN QUERY PLAN {}", first_sql(&[JobKind::Text]));
        let mut stmt = conn.prepare(&sql).unwrap();
        let plan: Vec<String> = stmt
            .query_map([0], |r| r.get(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert!(
            plan[0].contains("jobs_next (state=? AND priority>?)"),
            "{plan:?}"
        );
        assert!(!plan.iter().any(|l| l.contains("TEMP B-TREE")), "{plan:?}");
    }
}
