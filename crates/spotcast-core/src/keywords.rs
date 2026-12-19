//! Keyword search over text sections. See "Searching" in `docs/ENGINE.md`.
//!
//! Each word becomes a quoted FTS5 string, so user input is never read as FTS5 syntax.
//! Phrases are then checked literally against the section text.

use std::collections::HashSet;
use std::ops::Range;

use rusqlite::{Connection, ErrorCode, params};

use crate::error::{Error, Result};
use crate::files::{FileEntry, FileKind};
use crate::filters::Prepared;
use crate::text::{MARK_END, MARK_START};

/// Only this many characters of a query are used.
const MAX_QUERY_CHARS: usize = 500;
/// Most sections ranked for one search. Sections that fail the phrase check use this up,
/// so a common phrase cannot make a search read the whole index.
const CANDIDATE_CAP: usize = 1_000;
const SNIPPET_CHARS: usize = 160;
const ELLIPSIS: &str = "\u{2026}";

/// Ranks the matching sections inside FTS, so only the top rows are joined to `files`.
/// Rows with equal rank are cut by row id at the limit. The rest is sorted by path in Rust.
const RANKED_SQL: &str = "SELECT t.id, t.rank, f.path, s.file_id FROM \
     (SELECT rowid AS id, rank FROM sections_fts WHERE sections_fts MATCH ?1 \
      ORDER BY rank, rowid LIMIT ?2) t \
     JOIN sections s ON s.id = t.id JOIN files f ON f.id = s.file_id";

/// Every matching section, best first, with what a filter needs. Used only with a filter,
/// which is checked row by row until enough sections pass.
const FILTERED_SQL: &str = "SELECT t.id, t.rank, f.path, s.file_id, f.kind, f.mtime_ns FROM \
     (SELECT rowid AS id, rank FROM sections_fts WHERE sections_fts MATCH ?1 \
      ORDER BY rank, rowid) t \
     JOIN sections s ON s.id = t.id JOIN files f ON f.id = s.file_id \
     ORDER BY t.rank, t.id";

const TEXT_SQL: &str = "SELECT text FROM sections WHERE id = ?1";

const SECTION_SQL: &str = "SELECT s.start_line, s.page, s.heading, s.text, \
     f.id, f.folder_id, f.parent_id, f.path, f.name, f.kind, f.size, f.mtime_ns \
     FROM sections s JOIN files f ON f.id = s.file_id WHERE s.id = ?1";

const HIGHLIGHT_SQL: &str = "SELECT highlight(sections_fts, 0, char(1), char(2)) \
     FROM sections_fts WHERE sections_fts MATCH ?1 AND rowid = ?2";

#[derive(Debug, Clone, PartialEq)]
pub struct KeywordHit {
    pub file: FileEntry,
    /// 1-based line of the snippet's line in the file.
    pub line: Option<u32>,
    pub page: Option<u32>,
    pub heading: Option<String>,
    pub snippet: String,
    /// Byte ranges of the matched words in `snippet`.
    pub matched: Vec<Range<usize>>,
    /// Higher is better.
    pub score: f64,
}

/// One part of a query: a word, or a quoted phrase.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Term {
    text: String,
    phrase: bool,
    prefix: bool,
}

/// A section that matched. Its text is read only when it is checked or shown.
struct Candidate {
    section_id: i64,
    file_id: i64,
    path: String,
    rank: f64,
}

/// A section with what is needed to show it.
struct Loaded {
    start_line: Option<i64>,
    page: Option<i64>,
    heading: Option<String>,
    text: String,
    file: FileEntry,
}

/// The line chosen for a snippet, and the trimmed text shown.
struct Shown {
    line: Option<u32>,
    text: String,
    matched: Vec<Range<usize>>,
}

/// Finds files whose text matches the query. Returns at most `limit` hits, one per
/// file, best first. With a filter, only files that pass it are returned, and the
/// sections ranked count only those. Fails with `Error::Cancelled` if the connection was
/// interrupted.
///
/// All reads run in one read transaction, so every statement sees the same snapshot.
/// Without it, the writer could change a section between two statements.
pub fn search(
    conn: &Connection,
    query: &str,
    limit: usize,
    filter: Option<&Prepared>,
) -> Result<Vec<KeywordHit>> {
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| cancelled_if_interrupted(Error::Sqlite(e)))?;
    let result = run(&tx, query, limit, filter).map_err(cancelled_if_interrupted);
    // Dropping the transaction rolls it back. Nothing was written, so nothing is lost.
    drop(tx);
    if !conn.is_autocommit() {
        return Err(Error::invalid("the read transaction could not be ended"));
    }
    result
}

fn cancelled_if_interrupted(e: Error) -> Error {
    match e {
        Error::Sqlite(rusqlite::Error::SqliteFailure(f, _))
            if f.code == ErrorCode::OperationInterrupted =>
        {
            Error::Cancelled
        }
        other => other,
    }
}

fn run(
    conn: &Connection,
    query: &str,
    limit: usize,
    filter: Option<&Prepared>,
) -> Result<Vec<KeywordHit>> {
    let terms = parse_query(query);
    if terms.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let expr = fts_expression(&terms);
    let mut fetch = limit.saturating_mul(4).clamp(16, CANDIDATE_CAP);
    loop {
        let ranked = ranked(conn, &expr, fetch, filter)?;
        let exhausted = ranked.len() < fetch;
        let picked = pick(conn, ranked, &terms, limit)?;
        if picked.len() >= limit || exhausted || fetch >= CANDIDATE_CAP {
            return picked.iter().map(|c| hit(conn, &expr, &terms, c)).collect();
        }
        fetch = fetch.saturating_mul(4).min(CANDIDATE_CAP);
    }
}

/// The best `fetch` sections, sorted by rank, then path, then section id. With a filter,
/// the best `fetch` sections that pass it.
fn ranked(
    conn: &Connection,
    expr: &str,
    fetch: usize,
    filter: Option<&Prepared>,
) -> Result<Vec<Candidate>> {
    let mut found = match filter {
        None => ranked_top(conn, expr, fetch)?,
        Some(filter) => ranked_passing(conn, expr, fetch, filter)?,
    };
    found.sort_by(|a, b| {
        a.rank
            .total_cmp(&b.rank)
            .then_with(|| a.path.cmp(&b.path))
            .then(a.section_id.cmp(&b.section_id))
    });
    Ok(found)
}

fn ranked_top(conn: &Connection, expr: &str, fetch: usize) -> Result<Vec<Candidate>> {
    let mut stmt = conn.prepare_cached(RANKED_SQL)?;
    let fetch = i64::try_from(fetch).unwrap_or(i64::MAX);
    let rows = stmt.query_map(params![expr, fetch], |row| {
        Ok(Candidate {
            section_id: row.get(0)?,
            rank: row.get(1)?,
            path: row.get(2)?,
            file_id: row.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<Candidate>>>()?)
}

/// Walks the matching sections in rank order and keeps the first `fetch` that pass.
fn ranked_passing(
    conn: &Connection,
    expr: &str,
    fetch: usize,
    filter: &Prepared,
) -> Result<Vec<Candidate>> {
    let mut stmt = conn.prepare_cached(FILTERED_SQL)?;
    let mut rows = stmt.query(params![expr])?;
    let mut found = Vec::new();
    while found.len() < fetch {
        let Some(row) = rows.next()? else {
            break;
        };
        let path: String = row.get(2)?;
        let kind: FileKind = row.get(4)?;
        let mtime_ns: i64 = row.get(5)?;
        if filter.matches(&path, kind, mtime_ns) {
            found.push(Candidate {
                section_id: row.get(0)?,
                rank: row.get(1)?,
                path,
                file_id: row.get(3)?,
            });
        }
    }
    Ok(found)
}

/// Keeps the best section of each file that passes the phrase check, in order. Text is
/// read only when a phrase has to be checked.
fn pick(
    conn: &Connection,
    ranked: Vec<Candidate>,
    terms: &[Term],
    limit: usize,
) -> Result<Vec<Candidate>> {
    let needs_text = terms.iter().any(|t| t.phrase);
    let mut seen = HashSet::new();
    let mut picked = Vec::new();
    for c in ranked {
        if picked.len() >= limit {
            break;
        }
        if seen.contains(&c.file_id) {
            continue;
        }
        if needs_text && !phrases_found(&section_text(conn, c.section_id)?, terms) {
            continue;
        }
        seen.insert(c.file_id);
        picked.push(c);
    }
    Ok(picked)
}

fn section_text(conn: &Connection, section_id: i64) -> Result<String> {
    let mut stmt = conn.prepare_cached(TEXT_SQL)?;
    Ok(stmt.query_row([section_id], |row| row.get(0))?)
}

fn load_section(conn: &Connection, section_id: i64) -> Result<Loaded> {
    let mut stmt = conn.prepare_cached(SECTION_SQL)?;
    Ok(stmt.query_row([section_id], loaded_row)?)
}

fn loaded_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Loaded> {
    let size: i64 = row.get(10)?;
    Ok(Loaded {
        start_line: row.get(0)?,
        page: row.get(1)?,
        heading: row.get(2)?,
        text: row.get(3)?,
        file: FileEntry {
            id: row.get(4)?,
            folder_id: row.get(5)?,
            parent_id: row.get(6)?,
            path: row.get(7)?,
            name: row.get(8)?,
            kind: row.get::<_, FileKind>(9)?,
            size: u64::try_from(size)
                .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(10, size))?,
            mtime_ns: row.get(11)?,
        },
    })
}

fn hit(conn: &Connection, expr: &str, terms: &[Term], c: &Candidate) -> Result<KeywordHit> {
    let loaded = load_section(conn, c.section_id)?;
    let marks = highlights(conn, expr, c.section_id)?;
    let start_line = loaded.start_line.and_then(|n| u32::try_from(n).ok());
    let shown = snippet(&loaded.text, start_line, &marks, terms);
    Ok(KeywordHit {
        file: loaded.file,
        line: shown.line,
        page: loaded.page.and_then(|p| u32::try_from(p).ok()),
        heading: loaded.heading,
        snippet: shown.text,
        matched: shown.matched,
        score: -c.rank,
    })
}

fn highlights(conn: &Connection, expr: &str, section_id: i64) -> Result<Vec<Range<usize>>> {
    let marked: String = conn.query_row(HIGHLIGHT_SQL, params![expr, section_id], |r| r.get(0))?;
    Ok(marked_ranges(&marked))
}

/// Byte ranges of the marked text, counted in the text without the markers.
fn marked_ranges(marked: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut pos = 0;
    let mut open = None;
    for c in marked.chars() {
        match c {
            MARK_START => open = Some(pos),
            MARK_END => {
                if let Some(start) = open.take() {
                    ranges.push(start..pos);
                }
            }
            _ => pos += c.len_utf8(),
        }
    }
    ranges
}

/// Splits the query into words and phrases, and drops anything with no letter or digit.
fn parse_query(query: &str) -> Vec<Term> {
    // Control characters, NUL included, would end an FTS5 string early, so they act as spaces.
    let capped: String = query
        .chars()
        .take(MAX_QUERY_CHARS)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut parts = split_terms(&capped);
    parts.retain(|(text, _)| text.chars().any(char::is_alphanumeric));
    let open_word = !capped.ends_with(char::is_whitespace);
    let last_word = parts.iter().rposition(|(_, phrase)| !phrase);
    parts
        .into_iter()
        .enumerate()
        .map(|(i, (text, phrase))| {
            let prefix = open_word
                && Some(i) == last_word
                && text.chars().last().is_some_and(char::is_alphanumeric)
                && text.chars().count() >= 2;
            Term {
                text,
                phrase,
                prefix,
            }
        })
        .collect()
}

/// Splits on white space outside quotes. Returns (text, is_phrase) pairs.
fn split_terms(query: &str) -> Vec<(String, bool)> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut in_phrase = false;
    for c in query.chars() {
        if c == '"' {
            push_part(&mut parts, &mut current, in_phrase);
            in_phrase = !in_phrase;
        } else if c.is_whitespace() && !in_phrase {
            push_part(&mut parts, &mut current, false);
        } else {
            current.push(c);
        }
    }
    push_part(&mut parts, &mut current, in_phrase);
    parts
}

fn push_part(parts: &mut Vec<(String, bool)>, current: &mut String, phrase: bool) {
    if !current.is_empty() {
        parts.push((std::mem::take(current), phrase));
    }
}

/// One FTS5 string per term, each quoted, joined with AND. Words that end a query
/// as typed also match as prefixes.
fn fts_expression(terms: &[Term]) -> String {
    terms
        .iter()
        .map(|t| {
            let quoted = format!("\"{}\"", t.text.replace('"', "\"\""));
            if t.prefix {
                format!("{quoted}*")
            } else {
                quoted
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

fn phrases_found(text: &str, terms: &[Term]) -> bool {
    terms
        .iter()
        .filter(|t| t.phrase)
        .all(|t| find_phrase(text, &t.text).is_some())
}

/// Lower-case characters with each run of white space as one space. Each character
/// keeps its byte range in the original text.
fn normalized(text: &str) -> Vec<(char, Range<usize>)> {
    let mut out = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if c.is_whitespace() {
            let mut end = start + c.len_utf8();
            while let Some(&(i, d)) = chars.peek() {
                if !d.is_whitespace() {
                    break;
                }
                end = i + d.len_utf8();
                chars.next();
            }
            out.push((' ', start..end));
        } else {
            let end = start + c.len_utf8();
            out.extend(c.to_lowercase().map(|l| (l, start..end)));
        }
    }
    out
}

/// The first literal occurrence of `phrase` in `text`. Only letter case and the amount
/// of white space may differ, and the match must start and end on whole words.
fn find_phrase(text: &str, phrase: &str) -> Option<Range<usize>> {
    let pattern: Vec<char> = normalized(phrase.trim())
        .into_iter()
        .map(|(c, _)| c)
        .collect();
    let hay = normalized(text);
    if pattern.is_empty() || hay.len() < pattern.len() {
        return None;
    }
    let start = (0..=hay.len() - pattern.len()).find(|&i| {
        hay[i..i + pattern.len()]
            .iter()
            .map(|(c, _)| *c)
            .eq(pattern.iter().copied())
            && at_word_edges(&hay, i, &pattern)
    })?;
    Some(hay[start].1.start..hay[start + pattern.len() - 1].1.end)
}

fn at_word_edges(hay: &[(char, Range<usize>)], start: usize, pattern: &[char]) -> bool {
    let end = start + pattern.len();
    let before_ok =
        !pattern[0].is_alphanumeric() || start == 0 || !hay[start - 1].0.is_alphanumeric();
    let after_ok = !pattern[pattern.len() - 1].is_alphanumeric()
        || end == hay.len()
        || !hay[end].0.is_alphanumeric();
    before_ok && after_ok
}

fn snippet(text: &str, start_line: Option<u32>, marks: &[Range<usize>], terms: &[Term]) -> Shown {
    let lines = line_ranges(text);
    let index = chosen_line(text, &lines, marks, terms);
    let line = lines[index].clone();
    let newlines = text[..line.start].matches('\n').count();
    let line_number =
        start_line.map(|n| n.saturating_add(u32::try_from(newlines).unwrap_or(u32::MAX)));

    let raw = &text[line.clone()];
    let body = raw.trim();
    let base = line.start + (raw.len() - raw.trim_start().len());
    let body_range = base..base + body.len();
    let spans: Vec<Range<usize>> = marks
        .iter()
        .filter(|m| body_range.contains(&m.start))
        .map(|m| m.start - base..m.end - base)
        .collect();
    let (text, matched) = window(body, &spans);
    Shown {
        line: line_number,
        text,
        matched,
    }
}

fn line_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for (i, _) in text.match_indices('\n') {
        ranges.push(start..i);
        start = i + 1;
    }
    ranges.push(start..text.len());
    ranges
}

fn line_of(lines: &[Range<usize>], byte: usize) -> usize {
    lines.partition_point(|r| r.start <= byte).saturating_sub(1)
}

/// The line where the first phrase starts, or else the line with the most different
/// words. The earliest line wins a tie.
fn chosen_line(
    text: &str,
    lines: &[Range<usize>],
    marks: &[Range<usize>],
    terms: &[Term],
) -> usize {
    let phrase_start = terms
        .iter()
        .filter(|t| t.phrase)
        .find_map(|t| find_phrase(text, &t.text));
    if let Some(range) = phrase_start {
        return line_of(lines, range.start);
    }
    let mut best = 0;
    let mut best_score = 0;
    for (i, line) in lines.iter().enumerate() {
        let tokens: HashSet<String> = marks
            .iter()
            .filter(|m| line.contains(&m.start))
            .flat_map(|m| word_tokens(&text[m.clone()]))
            .collect();
        let score = terms.iter().filter(|t| term_matches(t, &tokens)).count();
        if score > best_score {
            best = i;
            best_score = score;
        }
    }
    best
}

fn term_matches(term: &Term, tokens: &HashSet<String>) -> bool {
    let words = word_tokens(&term.text);
    words.iter().enumerate().any(|(i, word)| {
        tokens.contains(word)
            || (term.prefix && i + 1 == words.len() && tokens.iter().any(|t| t.starts_with(word)))
    })
}

/// Lower-case, accent-free words of `s`, split like the FTS5 tokenizer does.
fn word_tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(fold)
        .collect()
}

fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(fold_accent)
        .collect()
}

/// Maps accented Latin letters to their base letter. Input is lower case.
fn fold_accent(c: char) -> char {
    match c {
        'à'..='å' => 'a',
        'ç' => 'c',
        'è'..='ë' => 'e',
        'ì'..='ï' => 'i',
        'ñ' => 'n',
        'ò'..='ö' | 'ø' => 'o',
        'ù'..='ü' => 'u',
        'ý' | 'ÿ' => 'y',
        _ => c,
    }
}

/// Cuts `body` to about `SNIPPET_CHARS` characters around the spans. Returns the text
/// with "…" where it was cut, and the spans moved to match.
fn window(body: &str, spans: &[Range<usize>]) -> (String, Vec<Range<usize>>) {
    let starts: Vec<usize> = body
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(body.len()))
        .collect();
    let chars = starts.len() - 1;
    if chars <= SNIPPET_CHARS {
        return (body.to_string(), spans.to_vec());
    }
    let char_at = |byte: usize| starts.partition_point(|&s| s < byte);
    let first = spans.first().map_or(0, |s| char_at(s.start));
    let last = spans.iter().map(|s| char_at(s.end)).max().unwrap_or(first);
    let span = last.saturating_sub(first).min(SNIPPET_CHARS);
    let lead = (SNIPPET_CHARS - span) / 2;
    let from = first.saturating_sub(lead).min(chars - SNIPPET_CHARS);
    let to = from + SNIPPET_CHARS;
    let (from_byte, to_byte) = (starts[from], starts[to]);

    let pre = if from > 0 { ELLIPSIS } else { "" };
    let post = if to < chars { ELLIPSIS } else { "" };
    let text = format!("{pre}{}{post}", &body[from_byte..to_byte]);
    let shift = |byte: usize| byte - from_byte + pre.len();
    let matched = spans
        .iter()
        .filter_map(|s| {
            let a = s.start.max(from_byte);
            let b = s.end.min(to_byte);
            (a < b).then(|| shift(a)..shift(b))
        })
        .collect();
    (text, matched)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_words_phrases_and_prefix() {
        let terms = parse_query("alpha \"beta gamma\" del");
        let texts: Vec<(&str, bool, bool)> = terms
            .iter()
            .map(|t| (t.text.as_str(), t.phrase, t.prefix))
            .collect();
        assert_eq!(
            texts,
            [
                ("alpha", false, false),
                ("beta gamma", true, false),
                ("del", false, true)
            ]
        );
    }

    #[test]
    fn no_prefix_after_trailing_space_or_for_short_or_punctuated_words() {
        assert!(!parse_query("del ")[0].prefix);
        assert!(!parse_query("d")[0].prefix);
        assert!(!parse_query("ab-")[0].prefix);
        assert!(parse_query("ab1")[0].prefix);
    }

    #[test]
    fn words_without_letters_or_digits_are_dropped() {
        assert!(parse_query("--- !! \"\" \"?\"").is_empty());
        assert_eq!(parse_query("x -- y").len(), 2);
    }

    #[test]
    fn control_characters_separate_words() {
        assert_eq!(parse_query("a\0b\u{7}c").len(), 3);
    }

    #[test]
    fn unclosed_quote_runs_to_the_end() {
        let terms = parse_query("\"one two three");
        assert_eq!(terms.len(), 1);
        assert!(terms[0].phrase);
        assert_eq!(terms[0].text, "one two three");
    }

    #[test]
    fn quotes_inside_words_are_doubled() {
        let expr = fts_expression(&parse_query("say\"hi"));
        assert_eq!(expr, "\"say\"* AND \"hi\"");
        let plain = fts_expression(&[Term {
            text: "a\"b".into(),
            phrase: false,
            prefix: false,
        }]);
        assert_eq!(plain, "\"a\"\"b\"");
    }

    #[test]
    fn phrase_match_ignores_case_and_spacing_only() {
        assert_eq!(find_phrase("Foo   BAR", "foo bar"), Some(0..9));
        assert_eq!(find_phrase("x foo\n\tbar y", "foo bar"), Some(2..10));
        assert_eq!(find_phrase("foo-bar", "foo bar"), None);
        assert_eq!(find_phrase("foo, bar", "foo bar"), None);
        assert_eq!(find_phrase("start", "art"), None);
        assert_eq!(find_phrase("the art.", "art"), Some(4..7));
        assert_eq!(find_phrase("résumé", "resume"), None);
    }

    #[test]
    fn marks_become_byte_ranges_without_markers() {
        let marked = "a\u{1}bé\u{2} \u{1}c\u{2}";
        assert_eq!(marked_ranges(marked), [1..4, 5..6]);
    }

    #[test]
    fn long_snippets_are_cut_around_the_match() {
        let body = format!("{}target{}", "é".repeat(300), "x".repeat(300));
        let start = body.find("target").unwrap();
        let spans: Vec<Range<usize>> = std::iter::once(start..start + 6).collect();
        let (text, matched) = window(&body, &spans);
        assert!(text.starts_with(ELLIPSIS) && text.ends_with(ELLIPSIS));
        let shown = &text[matched[0].clone()];
        assert_eq!(shown, "target");
        assert_eq!(text.chars().count(), SNIPPET_CHARS + 2);
    }
}
