//! Filters typed inside a search text: `type:`, `is:`, `in:` and `modified:`.
//! See "Searching" in `docs/ENGINE.md`.
//!
//! `parse` is pure. `Filters::prepare` asks the database once per search for the day
//! boundaries, so that SQLite does the calendar and time zone work.

#[cfg(test)]
mod tests;

use std::ops::Range;
use std::path::Path;

use rusqlite::Connection;

use crate::error::Result;
use crate::files::FileKind;

const NANOS_PER_SECOND: i64 = 1_000_000_000;
const SECONDS_PER_DAY: i64 = 86_400;

/// The query with its filters taken out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
    /// The words left over, as typed. The query itself if no filter was valid.
    pub text: String,
    pub filters: Filters,
}

/// The filters of a query, as typed. Nothing here depends on the clock or the database.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Filters {
    /// A file must have one of these kinds. Empty means any kind.
    pub kinds: Vec<KindFilter>,
    /// Every one must match.
    pub folders: Vec<FolderFilter>,
    /// Every one must match.
    pub modified: Vec<Modified>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KindFilter {
    Kind(FileKind),
    /// A file extension, lower case, without the dot.
    Extension(String),
}

/// Folder names as typed. Names are compared without case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderFilter {
    /// The names in this order, directly after each other, somewhere above the file.
    Within(Vec<String>),
    /// The names from the start of the path. An absolute path.
    From(Vec<String>),
    /// The names after the home folder, which is only known when the filter is prepared.
    Home(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Modified {
    Today,
    Yesterday,
    /// The last this many days, counted back from now.
    LastDays(u32),
    /// A calendar day, month or year that starts on `first` ("YYYY-MM-DD").
    Period {
        first: String,
        unit: Unit,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Day,
    Month,
    Year,
}

/// A filter that the database has been asked about. Matching needs no database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    kinds: Vec<KindFilter>,
    folders: Vec<FolderFilter>,
    /// Modification times in nanoseconds. Each range is half-open.
    ranges: Vec<Range<i64>>,
    /// Set when a filter can never match, such as `in:~/` without a home folder.
    matches_nothing: bool,
}

/// One valid filter found in the query.
enum Piece {
    Kind(KindFilter),
    Folder(FolderFilter),
    Modified(Modified),
}

/// Splits the query into filters and words. A filter that is not valid is a word.
pub fn parse(query: &str) -> Parsed {
    let mut filters = Filters::default();
    let mut words = Vec::new();
    for token in tokens(query) {
        match parse_piece(token) {
            Some(Piece::Kind(k)) => filters.kinds.push(k),
            Some(Piece::Folder(f)) => filters.folders.push(f),
            Some(Piece::Modified(m)) => filters.modified.push(m),
            None => words.push(token),
        }
    }
    if filters.is_empty() {
        return Parsed {
            text: query.to_string(),
            filters,
        };
    }
    let mut text = words.join(" ");
    // Kept, so that a query that ends in a space does not match its last word as a prefix.
    if !text.is_empty() && query.ends_with(char::is_whitespace) {
        text.push(' ');
    }
    Parsed { text, filters }
}

impl Filters {
    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty() && self.folders.is_empty() && self.modified.is_empty()
    }

    /// Turns the modification times into ranges. `now` is Unix seconds. `home` is the
    /// home folder, for `in:~/...`.
    pub fn prepare(&self, conn: &Connection, home: Option<&Path>, now: i64) -> Result<Prepared> {
        let mut ranges = Vec::with_capacity(self.modified.len());
        for m in &self.modified {
            ranges.push(modified_range(conn, m, now)?);
        }
        let mut folders = Vec::with_capacity(self.folders.len());
        let mut matches_nothing = false;
        for f in &self.folders {
            match f {
                FolderFilter::Home(rest) => match home {
                    Some(home) => {
                        let mut parts = components(&home.to_string_lossy());
                        parts.extend(rest.iter().cloned());
                        folders.push(FolderFilter::From(parts));
                    }
                    None => matches_nothing = true,
                },
                other => folders.push(other.clone()),
            }
        }
        Ok(Prepared {
            kinds: self.kinds.clone(),
            folders,
            ranges,
            matches_nothing,
        })
    }
}

/// Words are separated by white space outside quotes. Quotes stay in the token.
fn tokens(query: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = None;
    let mut in_quote = false;
    for (i, c) in query.char_indices() {
        if c == '"' {
            in_quote = !in_quote;
            start.get_or_insert(i);
        } else if c.is_whitespace() && !in_quote {
            if let Some(s) = start.take() {
                out.push(&query[s..i]);
            }
        } else {
            start.get_or_insert(i);
        }
    }
    if let Some(s) = start {
        out.push(&query[s..]);
    }
    out
}

fn parse_piece(token: &str) -> Option<Piece> {
    let (key, rest) = token.split_once(':')?;
    if key.contains('"') {
        return None;
    }
    let value = unquote(rest)?;
    if value.is_empty() {
        return None;
    }
    if key.eq_ignore_ascii_case("type") {
        kind_filter(value).map(Piece::Kind)
    } else if key.eq_ignore_ascii_case("is") {
        is_filter(value).map(Piece::Kind)
    } else if key.eq_ignore_ascii_case("in") {
        Some(Piece::Folder(folder_filter(value)))
    } else if key.eq_ignore_ascii_case("modified") {
        modified_filter(value).map(Piece::Modified)
    } else {
        None
    }
}

/// The value without its quotes. None if the quotes are not a matching pair around it.
fn unquote(rest: &str) -> Option<&str> {
    match rest.strip_prefix('"') {
        Some(inner) => {
            let inner = inner.strip_suffix('"')?;
            (!inner.contains('"')).then_some(inner)
        }
        None => (!rest.contains('"')).then_some(rest),
    }
}

fn kind_filter(value: &str) -> Option<KindFilter> {
    let lower = value.to_ascii_lowercase();
    if let Some(kind) = kind_by_name(&lower) {
        return Some(KindFilter::Kind(kind));
    }
    // An extension counts only if the file kinds know it. Words that are not extensions
    // stay as text.
    let known = lower.chars().all(|c| c.is_ascii_alphanumeric())
        && FileKind::from_name(&format!("f.{lower}")) != FileKind::Other;
    known.then_some(KindFilter::Extension(lower))
}

/// A kind name, or one of its plurals and short forms. Kind names win over extensions.
fn kind_by_name(name: &str) -> Option<FileKind> {
    let kind = match name {
        "images" | "image" | "photo" | "photos" | "picture" | "pictures" => FileKind::Image,
        "docs" | "doc" | "documents" => FileKind::Document,
        "spreadsheets" => FileKind::Spreadsheet,
        "presentations" | "slides" => FileKind::Presentation,
        "videos" => FileKind::Video,
        "folders" => FileKind::Folder,
        "archives" => FileKind::Archive,
        "md" => FileKind::Markdown,
        _ => return name.parse().ok(),
    };
    Some(kind)
}

fn is_filter(value: &str) -> Option<KindFilter> {
    match value.to_ascii_lowercase().as_str() {
        "image" => Some(KindFilter::Kind(FileKind::Image)),
        "folder" => Some(KindFilter::Kind(FileKind::Folder)),
        _ => None,
    }
}

fn is_sep(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

/// The non-empty parts of a path, split at separators.
fn components(path: &str) -> Vec<String> {
    path.split(is_sep)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect()
}

fn folder_filter(value: &str) -> FolderFilter {
    let mut chars = value.chars();
    if let (Some('~'), Some(sep)) = (chars.next(), chars.next())
        && is_sep(sep)
    {
        return FolderFilter::Home(components(&value[2..]));
    }
    if value.starts_with(is_sep) || is_drive(value) {
        return FolderFilter::From(components(value));
    }
    FolderFilter::Within(components(value))
}

/// `C:` or `C:\...` on Windows. Never a drive on other systems.
fn is_drive(value: &str) -> bool {
    let bytes = value.as_bytes();
    cfg!(windows)
        && bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || is_sep(char::from(bytes[2])))
}

fn modified_filter(value: &str) -> Option<Modified> {
    let lower = value.to_ascii_lowercase();
    let relative = match lower.as_str() {
        "today" => return Some(Modified::Today),
        "yesterday" => return Some(Modified::Yesterday),
        "week" => Some(7),
        "month" => Some(30),
        "year" => Some(365),
        _ => None,
    };
    if let Some(days) = relative {
        return Some(Modified::LastDays(days));
    }
    relative_days(&lower)
        .map(Modified::LastDays)
        .or_else(|| calendar_date(&lower))
}

/// `3d`, `2w`, `6m` (30 days each) and `1y` (365 days).
fn relative_days(value: &str) -> Option<u32> {
    let unit = value.chars().last()?;
    let number = &value[..value.len() - unit.len_utf8()];
    let per_unit: u32 = match unit {
        'd' => 1,
        'w' => 7,
        'm' => 30,
        'y' => 365,
        _ => return None,
    };
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let count: u32 = number.parse().ok()?;
    if count == 0 {
        return None;
    }
    count.checked_mul(per_unit)
}

/// `2026`, `2026-12` or `2026-12-19`. The date must exist.
fn calendar_date(value: &str) -> Option<Modified> {
    let parts: Vec<&str> = value.split('-').collect();
    let (year, month, day) = match parts.as_slice() {
        [y] => (digits(y, 4)?, 1, 1),
        [y, m] => (digits(y, 4)?, digits(m, 2)?, 1),
        [y, m, d] => (digits(y, 4)?, digits(m, 2)?, digits(d, 2)?),
        _ => return None,
    };
    if year == 0 || !(1..=12).contains(&month) || !(1..=days_in_month(year, month)).contains(&day) {
        return None;
    }
    let (first, unit) = match parts.len() {
        1 => (format!("{year:04}-01-01"), Unit::Year),
        2 => (format!("{year:04}-{month:02}-01"), Unit::Month),
        _ => (format!("{year:04}-{month:02}-{day:02}"), Unit::Day),
    };
    Some(Modified::Period { first, unit })
}

/// A number of exactly `len` ASCII digits.
fn digits(s: &str, len: usize) -> Option<u32> {
    (s.len() == len && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

fn days_in_month(year: u32, month: u32) -> u32 {
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// The modification times a filter allows, in nanoseconds.
fn modified_range(conn: &Connection, m: &Modified, now: i64) -> Result<Range<i64>> {
    let open_end = i64::MAX;
    let range = match m {
        Modified::LastDays(days) => {
            let start = now.saturating_sub(i64::from(*days).saturating_mul(SECONDS_PER_DAY));
            ns(start)..open_end
        }
        Modified::Today => {
            let day = local_day(conn, now, "")?;
            day_span(conn, &day, Unit::Day)?
        }
        Modified::Yesterday => {
            let day = local_day(conn, now, ", '-1 day'")?;
            day_span(conn, &day, Unit::Day)?
        }
        Modified::Period { first, unit } => day_span(conn, first, *unit)?,
    };
    Ok(range)
}

fn ns(seconds: i64) -> i64 {
    seconds.saturating_mul(NANOS_PER_SECOND)
}

/// The local calendar day of `now`, moved by `shift` (SQLite modifiers, or nothing).
fn local_day(conn: &Connection, now: i64, shift: &str) -> Result<String> {
    let sql = format!("SELECT date(?1, 'unixepoch', 'localtime'{shift})");
    Ok(conn.query_row(&sql, [now], |row| row.get(0))?)
}

/// From the start of `first` in local time, to the start of the next period.
/// `first` is "YYYY-MM-DD" and starts on the first day of its unit.
fn day_span(conn: &Connection, first: &str, unit: Unit) -> Result<Range<i64>> {
    let step = match unit {
        Unit::Day => "+1 day",
        Unit::Month => "+1 month",
        Unit::Year => "+1 year",
    };
    let (start, end): (i64, i64) = conn.query_row(
        "SELECT unixepoch(?1 || ' 00:00:00', 'utc'), \
         unixepoch(date(?1, ?2) || ' 00:00:00', 'utc')",
        [first, step],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(ns(start)..ns(end))
}

impl Prepared {
    /// Whether a file passes every filter. `path` is the whole path as stored.
    pub fn matches(&self, path: &str, kind: FileKind, mtime_ns: i64) -> bool {
        if self.matches_nothing
            || !(self.kinds.is_empty() || self.kinds.iter().any(|k| kind_matches(k, path, kind)))
            || !self.ranges.iter().all(|r| r.contains(&mtime_ns))
        {
            return false;
        }
        self.folders.iter().all(|f| folder_matches(f, path))
    }

    /// False if no picture can pass. Photos are then not searched at all.
    pub fn may_match_images(&self) -> bool {
        if self.matches_nothing {
            return false;
        }
        self.kinds.is_empty()
            || self.kinds.iter().any(|k| match k {
                KindFilter::Kind(kind) => *kind == FileKind::Image,
                KindFilter::Extension(ext) => {
                    FileKind::from_name(&format!("f.{ext}")) == FileKind::Image
                }
            })
    }
}

fn kind_matches(filter: &KindFilter, path: &str, kind: FileKind) -> bool {
    match filter {
        KindFilter::Kind(k) => *k == kind,
        KindFilter::Extension(ext) => extension(path).is_some_and(|e| e.eq_ignore_ascii_case(ext)),
    }
}

/// The extension of the file name, if it has one. A name that starts with a dot does not.
fn extension(path: &str) -> Option<&str> {
    let name = match path.rfind(is_sep) {
        Some(i) => &path[i + 1..],
        None => path,
    };
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty()).then_some(ext)
}

fn folder_matches(filter: &FolderFilter, path: &str) -> bool {
    let dirs = directories(path);
    match filter {
        FolderFilter::Within(parts) => contains_run(dirs, parts),
        FolderFilter::From(parts) => starts_with(dirs, parts),
        FolderFilter::Home(_) => false,
    }
}

/// The folder names above a file, without the file's own name.
fn directories(path: &str) -> impl Iterator<Item = &str> + Clone {
    let dir = match path.rfind(is_sep) {
        Some(i) => &path[..i],
        None => "",
    };
    dir.split(is_sep).filter(|p| !p.is_empty())
}

/// True if `parts` appear one after the other in `dirs`, comparing without case.
fn contains_run<'a>(dirs: impl Iterator<Item = &'a str> + Clone, parts: &[String]) -> bool {
    if parts.is_empty() {
        return true;
    }
    let mut starts = dirs;
    loop {
        let mut probe = starts.clone();
        if parts
            .iter()
            .all(|p| probe.next().is_some_and(|d| same_name(d, p)))
        {
            return true;
        }
        if starts.next().is_none() {
            return false;
        }
    }
}

/// True if `parts` are the first folder names of `dirs`. Case counts on Unix only.
fn starts_with<'a>(dirs: impl Iterator<Item = &'a str>, parts: &[String]) -> bool {
    let mut dirs = dirs;
    parts.iter().all(|p| {
        dirs.next().is_some_and(|d| {
            if cfg!(windows) {
                same_name(d, p)
            } else {
                d == p
            }
        })
    })
}

/// Case-insensitive comparison of one name.
fn same_name(a: &str, b: &str) -> bool {
    a.chars()
        .flat_map(char::to_lowercase)
        .eq(b.chars().flat_map(char::to_lowercase))
}
