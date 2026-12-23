//! The index size limit: how much space the index may use, and whether work that adds data
//! is held because it has been reached. See "Index size limit" in `docs/ENGINE.md`.

use rusqlite::Connection;

use crate::error::Result;

/// One megabyte, as the limit counts it: 1,048,576 bytes.
pub const MEGABYTE: u64 = 1024 * 1024;
/// The smallest limit a user can set, in megabytes.
pub const MIN_LIMIT_MB: u64 = 100;
/// Held work goes on again only when the index is below this share of the limit, so that
/// the work does not switch on and off at every file.
const RESUME_PERCENT: u64 = 95;

/// The size of the index, against its limit. `limit` is None when there is none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IndexState {
    /// Space in use: (page_count - freelist_count) * page_size.
    pub bytes: u64,
    pub limit: Option<u64>,
    /// True while work that adds data is held.
    pub full: bool,
}

/// Space in use by the database. The file does not shrink when rows are deleted, so its
/// length would keep the limit reached for ever. Three pragmas, so it is cheap to ask.
pub fn bytes_in_use(conn: &Connection) -> Result<u64> {
    let pages: i64 = conn.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    let free: i64 = conn.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
    let size: i64 = conn.query_row("PRAGMA page_size", [], |row| row.get(0))?;
    let used_pages = u64::try_from(pages.saturating_sub(free).max(0)).unwrap_or(0);
    let page_size = u64::try_from(size).unwrap_or(0);
    Ok(used_pages.saturating_mul(page_size))
}

/// Whether work is held, given the size, the limit and whether it was held before. It is
/// held at the limit, and it goes on again once the size is under the resume share of it.
pub fn is_full(bytes: u64, limit: Option<u64>, was_full: bool) -> bool {
    match limit {
        None => false,
        Some(limit) => {
            let threshold = if was_full {
                limit.saturating_mul(RESUME_PERCENT) / 100
            } else {
                limit
            };
            bytes >= threshold
        }
    }
}

/// The limit in bytes for a limit in megabytes.
pub fn bytes_for_mb(mb: u64) -> u64 {
    mb.saturating_mul(MEGABYTE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_limit_never_holds() {
        assert!(!is_full(u64::MAX, None, false));
        assert!(!is_full(u64::MAX, None, true));
    }

    #[test]
    fn held_at_the_limit_and_resumes_below_ninety_five_percent() {
        let limit = Some(1000);
        assert!(!is_full(999, limit, false));
        assert!(is_full(1000, limit, false));
        // Once held, it stays held until the size is under 95 % of the limit.
        assert!(is_full(960, limit, true));
        assert!(is_full(950, limit, true));
        assert!(!is_full(949, limit, true));
        assert!(!is_full(0, limit, false));
    }

    #[test]
    fn a_limit_below_the_size_holds_at_once() {
        assert!(is_full(5_000, Some(1_000), false));
    }

    #[test]
    fn megabytes_are_binary() {
        assert_eq!(bytes_for_mb(MIN_LIMIT_MB), 104_857_600);
    }

    #[test]
    fn size_is_pages_in_use_times_page_size() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE t (x BLOB); INSERT INTO t VALUES (zeroblob(100000));")
            .unwrap();
        let before = bytes_in_use(&conn).unwrap();
        let page_size: i64 = conn
            .query_row("PRAGMA page_size", [], |row| row.get(0))
            .unwrap();
        assert!(before >= 100_000);
        assert_eq!(before % u64::try_from(page_size).unwrap(), 0);
        // Deleted rows give their pages back to the free list, which is not counted, while
        // the file keeps its length.
        conn.execute_batch("DELETE FROM t;").unwrap();
        assert!(bytes_in_use(&conn).unwrap() < before);
    }
}
