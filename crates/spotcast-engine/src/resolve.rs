//! Checking that a path the launcher holds is still an indexed file. Result actions (open,
//! reveal, copy) run only on paths that pass this check, so a stale or forged path cannot
//! reach a program.

use spotcast_core::{Database, Error, files};
use spotcast_proto::{FileRef, ReplyBody, error_code};

use crate::requests::ApiError;

/// The indexed file `file_id`, if it is stored at exactly `path` inside a chosen folder.
/// `exists` says whether the file is still on disk. It is checked without following links,
/// so a link that points nowhere still counts as present.
pub(crate) fn resolve(db: &Database, file_id: i64, path: &str) -> Result<ReplyBody, ApiError> {
    let conn = db.reader()?;
    let not_found = || {
        ApiError::new(
            error_code::NOT_FOUND,
            "this item is not in Spotcast's index any more",
        )
    };
    // Stored paths are exact, so a path with `..` or a link in it never matches.
    let file = files::by_path(&conn, path)?
        .filter(|file| file.id == file_id)
        .ok_or_else(not_found)?;
    // The folder row must still exist. Removing a folder deletes its files too, so this
    // only guards against a row that outlived its folder.
    let folder_chosen: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM folders WHERE id = ?1)",
            [file.folder_id],
            |row| row.get(0),
        )
        .map_err(|e| ApiError::from(Error::from(e)))?;
    if !folder_chosen {
        return Err(not_found());
    }
    let exists = std::fs::symlink_metadata(&file.path).is_ok();
    Ok(ReplyBody::File {
        file: FileRef {
            id: file.id,
            path: file.path,
            kind: file.kind.as_str().to_string(),
            exists,
        },
    })
}
