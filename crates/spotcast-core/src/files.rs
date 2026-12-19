use std::str::FromStr;

use rusqlite::types::{Assign, FromSql, FromSqlResult, ToSql, ValueRef};
use rusqlite::{Connection, OptionalExtension};

use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Folder,
    Text,
    Markdown,
    Code,
    Pdf,
    Document,
    Spreadsheet,
    Presentation,
    Image,
    Audio,
    Video,
    Archive,
    Other,
}

impl FileKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FileKind::Folder => "folder",
            FileKind::Text => "text",
            FileKind::Markdown => "markdown",
            FileKind::Code => "code",
            FileKind::Pdf => "pdf",
            FileKind::Document => "document",
            FileKind::Spreadsheet => "spreadsheet",
            FileKind::Presentation => "presentation",
            FileKind::Image => "image",
            FileKind::Audio => "audio",
            FileKind::Video => "video",
            FileKind::Archive => "archive",
            FileKind::Other => "other",
        }
    }

    /// The kind of a file from its name. Matching is ASCII case-insensitive.
    pub fn from_name(name: &str) -> FileKind {
        match name.to_ascii_lowercase().as_str() {
            "makefile" | "dockerfile" => return FileKind::Code,
            "license" | "readme" => return FileKind::Text,
            _ => {}
        }
        match name.rsplit_once('.') {
            // A leading dot alone (".bashrc") does not start an extension.
            Some((stem, ext)) if !stem.is_empty() => from_extension(&ext.to_ascii_lowercase()),
            _ => FileKind::Other,
        }
    }
}

fn from_extension(ext: &str) -> FileKind {
    match ext {
        "txt" | "text" | "log" | "rst" | "tex" | "csv" | "tsv" => FileKind::Text,
        "md" | "markdown" | "mdx" => FileKind::Markdown,
        "rs" | "py" | "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx" | "go" | "c" | "h" | "cc"
        | "cpp" | "cxx" | "hpp" | "hh" | "java" | "kt" | "kts" | "swift" | "rb" | "php" | "cs"
        | "scala" | "lua" | "pl" | "r" | "dart" | "zig" | "ex" | "exs" | "erl" | "hs" | "clj"
        | "ml" | "vue" | "svelte" | "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat" | "cmd"
        | "json" | "yaml" | "yml" | "toml" | "ini" | "cfg" | "conf" | "xml" | "sql" | "html"
        | "htm" | "css" | "scss" | "less" => FileKind::Code,
        "pdf" => FileKind::Pdf,
        "doc" | "docx" | "odt" | "rtf" | "pages" | "epub" => FileKind::Document,
        "xls" | "xlsx" | "xlsm" | "ods" | "numbers" => FileKind::Spreadsheet,
        "ppt" | "pptx" | "odp" | "key" => FileKind::Presentation,
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "heic" | "heif"
        | "avif" | "svg" | "ico" => FileKind::Image,
        "mp3" | "wav" | "flac" | "ogg" | "oga" | "opus" | "m4a" | "aac" | "wma" | "aiff"
        | "aif" => FileKind::Audio,
        "mp4" | "m4v" | "mkv" | "mov" | "avi" | "webm" | "wmv" | "flv" | "mpg" | "mpeg" => {
            FileKind::Video
        }
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "7z" | "rar" => FileKind::Archive,
        _ => FileKind::Other,
    }
}

impl FromStr for FileKind {
    type Err = Error;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        Ok(match s {
            "folder" => FileKind::Folder,
            "text" => FileKind::Text,
            "markdown" => FileKind::Markdown,
            "code" => FileKind::Code,
            "pdf" => FileKind::Pdf,
            "document" => FileKind::Document,
            "spreadsheet" => FileKind::Spreadsheet,
            "presentation" => FileKind::Presentation,
            "image" => FileKind::Image,
            "audio" => FileKind::Audio,
            "video" => FileKind::Video,
            "archive" => FileKind::Archive,
            "other" => FileKind::Other,
            _ => return Err(Error::invalid("unknown file kind")),
        })
    }
}

impl ToSql for FileKind {
    fn to_sql(&self, a: Assign) -> rusqlite::Result<()> {
        a.assign_transient_text(self.as_str())
    }
}

impl FromSql for FileKind {
    /// A kind this build does not know becomes `Other`, so newer data still loads.
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        Ok(value.as_str()?.parse().unwrap_or(FileKind::Other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub id: i64,
    pub folder_id: i64,
    pub parent_id: Option<i64>,
    pub path: String,
    pub name: String,
    pub kind: FileKind,
    pub size: u64,
    pub mtime_ns: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChange {
    Upserted(FileEntry),
    Removed(i64),
}

/// Receives changes after they are committed. The engine sends them to its in-memory
/// copies, such as the name index.
pub trait ChangeSink: Send + Sync {
    fn apply(&self, changes: &[FileChange]);
}

impl ChangeSink for () {
    fn apply(&self, _changes: &[FileChange]) {}
}

pub(crate) const SELECT_ENTRY: &str =
    "SELECT id, folder_id, parent_id, path, name, kind, size, mtime_ns FROM files";

pub(crate) fn row_to_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<FileEntry> {
    let size: i64 = row.get(6)?;
    Ok(FileEntry {
        id: row.get(0)?,
        folder_id: row.get(1)?,
        parent_id: row.get(2)?,
        path: row.get(3)?,
        name: row.get(4)?,
        kind: row.get(5)?,
        size: u64::try_from(size).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(6, size))?,
        mtime_ns: row.get(7)?,
    })
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<FileEntry>> {
    let sql = format!("{SELECT_ENTRY} WHERE id = ?1");
    let mut stmt = conn.prepare_cached(&sql)?;
    Ok(stmt.query_row([id], row_to_entry).optional()?)
}

/// The entry with this exact stored path, if it is in a chosen folder.
pub fn by_path(conn: &Connection, path: &str) -> Result<Option<FileEntry>> {
    let sql = format!("{SELECT_ENTRY} WHERE path = ?1");
    let mut stmt = conn.prepare_cached(&sql)?;
    Ok(stmt.query_row([path], row_to_entry).optional()?)
}

pub fn for_each(conn: &Connection, mut f: impl FnMut(FileEntry)) -> Result<()> {
    let sql = format!("{SELECT_ENTRY} ORDER BY id");
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        f(row_to_entry(row)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [FileKind; 13] = [
        FileKind::Folder,
        FileKind::Text,
        FileKind::Markdown,
        FileKind::Code,
        FileKind::Pdf,
        FileKind::Document,
        FileKind::Spreadsheet,
        FileKind::Presentation,
        FileKind::Image,
        FileKind::Audio,
        FileKind::Video,
        FileKind::Archive,
        FileKind::Other,
    ];

    #[test]
    fn names_round_trip() {
        for kind in ALL {
            assert_eq!(kind.as_str().parse::<FileKind>().unwrap(), kind);
        }
        assert!("bogus".parse::<FileKind>().is_err());
    }

    #[test]
    fn unknown_stored_kind_reads_as_other() {
        let conn = Connection::open_in_memory().unwrap();
        let kind: FileKind = conn
            .query_row("SELECT 'from-the-future'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(kind, FileKind::Other);
    }

    #[test]
    fn by_path_needs_the_exact_stored_path() {
        let (_dir, db) = crate::db::test_support::temp_db();
        db.write(|tx| {
            tx.execute("INSERT INTO folders (path, added_at) VALUES ('/f', 0)", [])?;
            tx.execute(
                "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                 VALUES (1, '/f/a.jpg', 'a.jpg', 'image', 1, 1)",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        let conn = db.reader().unwrap();
        let found = by_path(&conn, "/f/a.jpg").unwrap().unwrap();
        assert_eq!(
            (found.name.as_str(), found.kind),
            ("a.jpg", FileKind::Image)
        );
        assert!(by_path(&conn, "/f/A.jpg").unwrap().is_none());
        assert!(by_path(&conn, "/f/a.jpg/").unwrap().is_none());
        assert!(by_path(&conn, "/f/b.jpg").unwrap().is_none());
    }

    #[test]
    fn kinds_from_names() {
        let cases = [
            ("notes.txt", FileKind::Text),
            ("data.CSV", FileKind::Text),
            ("README.md", FileKind::Markdown),
            ("main.RS", FileKind::Code),
            ("config.yaml", FileKind::Code),
            ("settings.json", FileKind::Code),
            ("run.sh", FileKind::Code),
            ("index.html", FileKind::Code),
            ("Makefile", FileKind::Code),
            ("Dockerfile", FileKind::Code),
            ("LICENSE", FileKind::Text),
            ("README", FileKind::Text),
            ("paper.pdf", FileKind::Pdf),
            ("letter.docx", FileKind::Document),
            ("budget.xlsx", FileKind::Spreadsheet),
            ("deck.pptx", FileKind::Presentation),
            ("photo.JPG", FileKind::Image),
            ("logo.svg", FileKind::Image),
            ("song.flac", FileKind::Audio),
            ("clip.mkv", FileKind::Video),
            ("backup.tar.gz", FileKind::Archive),
            (".bashrc", FileKind::Other),
            ("trailing.", FileKind::Other),
            ("binary.xyz", FileKind::Other),
        ];
        for (name, kind) in cases {
            assert_eq!(FileKind::from_name(name), kind, "{name}");
        }
    }
}
