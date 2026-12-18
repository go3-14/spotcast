use rusqlite::{Connection, OptionalExtension, Transaction};

use crate::error::Result;

pub fn get(conn: &Connection, key: &str) -> Result<Option<String>> {
    let mut stmt = conn.prepare_cached("SELECT value FROM settings WHERE key = ?1")?;
    Ok(stmt.query_row([key], |row| row.get(0)).optional()?)
}

pub fn set(tx: &Transaction<'_>, key: &str, value: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        (key, value),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_support::temp_db;

    #[test]
    fn set_then_get_and_overwrite() {
        let (dir, db) = temp_db();
        assert_eq!(get(&db.reader().unwrap(), "paused").unwrap(), None);
        db.write(|tx| set(tx, "paused", "yes")).unwrap();
        db.write(|tx| set(tx, "paused", "no")).unwrap();
        assert_eq!(
            get(&db.reader().unwrap(), "paused").unwrap().as_deref(),
            Some("no")
        );
        drop(db);
        drop(dir);
    }
}
