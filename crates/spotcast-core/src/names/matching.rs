//! Folding, query parsing and the match rule of each tier.
//!
//! Names and queries are folded one character to one character, so a
//! character position in the folded text is also a character position in the
//! original name. That keeps matched ranges exact for any script.

use std::ops::Range;

use nucleo_matcher::chars;
use nucleo_matcher::{Config, Matcher, Utf32Str};

use super::NameTier;
use crate::files::{FileEntry, FileKind};

/// Queries are cut to this many characters before anything else.
pub(super) const MAX_QUERY_CHARS: usize = 200;
/// Spelling is only tried for single words of at least this many characters.
const MIN_SPELLING_CHARS: usize = 4;
/// A fuzzy match needs at least this nucleo score per query character.
/// Nucleo gives 16 per matched character, plus bonuses at word starts and for
/// runs, and takes a penalty for each gap. Measured: letters with gaps of
/// about 2 characters score 16 to 17 per character, and gaps of 4 or more
/// score below 16. So the threshold allows about 2 to 3 characters between
/// letters and rejects letters scattered across a name.
const FUZZY_MIN_SCORE_PER_CHAR: u32 = 16;

pub(super) const EXACT_SCORE: u32 = 1000;
pub(super) const PREFIX_SCORE: u32 = 900;
pub(super) const WORD_SCORE: u32 = 800;
pub(super) const CONTAINS_SCORE: u32 = 700;
pub(super) const PATH_SCORE: u32 = 600;
const SPELLING_SCORE: u32 = 1000;
/// Added when a spelling match covers the whole word, so that "recieve"
/// ranks receive.txt above receivership.txt.
const WHOLE_WORD_BONUS: u32 = 10;

pub(super) fn fold_char(c: char) -> char {
    chars::to_lower_case(chars::normalize(c))
}

pub(super) fn fold(text: &str) -> String {
    text.chars().map(fold_char).collect()
}

/// One bit per character, chosen from the character code. Two characters
/// may share a bit, which only makes the prefilter less selective.
pub(super) fn bit(c: char) -> u64 {
    1u64 << (c as u32 % 64)
}

/// Reusable buffers and matcher for one thread.
pub(super) struct Scratch {
    matcher: Matcher,
    chars: Vec<char>,
    rows: Vec<usize>,
}

impl Scratch {
    pub(super) fn new() -> Self {
        Scratch {
            matcher: Matcher::new(Config::DEFAULT),
            chars: Vec::new(),
            rows: Vec::new(),
        }
    }
}

/// A parsed, folded query.
pub(super) struct Query {
    /// Words joined by one space.
    pub joined: String,
    pub words: Vec<String>,
    /// All words without spaces, for fuzzy matching.
    pub compact: Vec<char>,
    /// The same text as bytes, when it is ASCII. Nucleo needs the needle and
    /// the haystack to be the same kind of string.
    compact_ascii: Option<Vec<u8>>,
    /// Bits of every query character. A name must have all of them.
    pub required: u64,
    pub has_slash: bool,
    /// The query as characters, when spelling is allowed for it.
    pub spelled: Option<Vec<char>>,
}

impl Query {
    fn needle(&self) -> Utf32Str<'_> {
        match &self.compact_ascii {
            Some(bytes) => Utf32Str::Ascii(bytes),
            None => Utf32Str::Unicode(&self.compact),
        }
    }
}

impl Query {
    /// None when the query has no words.
    pub(super) fn parse(raw: &str) -> Option<Query> {
        let limited: String = raw.chars().take(MAX_QUERY_CHARS).collect();
        let words: Vec<String> = limited
            .split(|c: char| c.is_whitespace() || c.is_control())
            .filter(|w| !w.is_empty())
            .map(fold)
            .collect();
        if words.is_empty() {
            return None;
        }
        let compact: Vec<char> = words.iter().flat_map(|w| w.chars()).collect();
        let required = compact.iter().fold(0, |m, &c| m | bit(c));
        let spelled =
            (words.len() == 1 && compact.len() >= MIN_SPELLING_CHARS).then(|| compact.clone());
        let compact_ascii = compact
            .iter()
            .all(|c| c.is_ascii())
            .then(|| compact.iter().map(|&c| c as u8).collect());
        Some(Query {
            joined: words.join(" "),
            has_slash: compact.contains(&'/'),
            words,
            compact,
            compact_ascii,
            required,
            spelled,
        })
    }
}

/// A name as stored in memory, with everything needed for matching.
pub(super) struct Entry {
    pub id: i64,
    pub kind: FileKind,
    pub mtime_ns: i64,
    pub path: String,
    pub name: String,
    /// The folded name.
    pub folded: String,
    /// The folded folder part of the path, with '/' between folders.
    pub dirs: String,
    /// Byte offsets in `folded` where a word starts.
    pub word_starts: Box<[usize]>,
    /// End of the name without its extension, in `folded`. 0 if none.
    pub stem_end: usize,
    pub mask: u64,
}

/// A spelling match: the word's edit distance, and the matched part of
/// `folded` as a byte offset and a character count. `whole` is set when the
/// match covers the whole word.
#[derive(Clone, Copy)]
pub(super) struct Spelled {
    pub distance: usize,
    pub start: usize,
    pub chars: usize,
    pub whole: bool,
}

/// The query matched against a prefix of a word.
#[derive(Debug, Clone, Copy)]
pub(super) struct Prefix {
    pub distance: usize,
    pub len: usize,
    pub whole: bool,
}

impl Entry {
    /// An entry for an application name, which has no file. The file fields are unused.
    fn for_name(name: &str) -> Entry {
        let (folded, word_starts, stem_end, mask) = fold_name(name);
        Entry {
            id: 0,
            kind: FileKind::Document,
            mtime_ns: 0,
            path: String::new(),
            name: name.to_string(),
            folded,
            dirs: String::new(),
            word_starts,
            stem_end,
            mask,
        }
    }

    pub(super) fn new(file: &FileEntry) -> Entry {
        let (folded, word_starts, stem_end, mask) = fold_name(&file.name);
        Entry {
            id: file.id,
            kind: file.kind,
            mtime_ns: file.mtime_ns,
            path: file.path.clone(),
            name: file.name.clone(),
            folded,
            dirs: fold_dirs(&file.path),
            word_starts,
            stem_end,
            mask,
        }
    }

    fn is_exact(&self, q: &Query) -> bool {
        self.folded == q.joined || (self.stem_end > 0 && self.folded[..self.stem_end] == q.joined)
    }

    /// The byte offset where `word` starts a word of the name.
    fn word_start_match(&self, word: &str) -> Option<usize> {
        self.word_starts
            .iter()
            .copied()
            .find(|&s| self.folded[s..].starts_with(word))
    }

    fn is_word_prefix(&self, q: &Query) -> bool {
        q.words.iter().all(|w| self.word_start_match(w).is_some())
    }

    fn is_contains(&self, q: &Query) -> bool {
        q.words.iter().all(|w| self.folded.contains(w.as_str()))
    }

    /// Words may be in the name or in a folder above it. At least one must be
    /// in the name. A query with '/' may also match the whole path.
    fn is_path(&self, q: &Query) -> bool {
        if q.has_slash && self.full_path_contains(&q.joined) {
            return true;
        }
        let mut in_name = false;
        for word in &q.words {
            if self.folded.contains(word.as_str()) {
                in_name = true;
            } else if !self.dirs.split('/').any(|dir| dir.contains(word.as_str())) {
                return false;
            }
        }
        in_name
    }

    fn full_path_contains(&self, needle: &str) -> bool {
        if self.dirs.is_empty() {
            self.folded.contains(needle)
        } else {
            format!("{}/{}", self.dirs, self.folded).contains(needle)
        }
    }

    /// The folded name as matcher input. Non-ASCII text is copied into
    /// `buf`, one character per entry.
    fn haystack<'a>(&'a self, buf: &'a mut Vec<char>) -> Utf32Str<'a> {
        if self.folded.is_ascii() {
            Utf32Str::Ascii(self.folded.as_bytes())
        } else {
            buf.clear();
            buf.extend(self.folded.chars());
            Utf32Str::Unicode(buf)
        }
    }

    pub(super) fn fuzzy(&self, q: &Query, s: &mut Scratch) -> Option<u32> {
        if self.mask & q.required != q.required {
            return None;
        }
        let hay = self.haystack(&mut s.chars);
        let raw = u32::from(s.matcher.fuzzy_match(hay, q.needle())?);
        let min = FUZZY_MIN_SCORE_PER_CHAR * q.compact.len() as u32;
        (raw >= min).then_some(raw)
    }

    /// The best match among the spelling candidates: the start of each word,
    /// of any length up to the query's length plus its typo allowance.
    pub(super) fn spelling(&self, q: &Query, s: &mut Scratch) -> Option<Spelled> {
        let target = q.spelled.as_deref()?;
        let max = max_typos(target.len());
        // Every query character missing from the name costs one edit.
        let missing = target.iter().filter(|&&c| self.mask & bit(c) == 0).count();
        if missing > max {
            return None;
        }
        let limit = target.len() + max;
        let mut best: Option<((usize, bool, usize), Spelled)> = None;
        for &start in self.word_starts.iter() {
            s.chars.clear();
            s.chars.extend(
                self.folded[start..]
                    .chars()
                    .take_while(|c| c.is_alphanumeric())
                    .take(limit + 1),
            );
            let word_complete = s.chars.len() <= limit;
            s.chars.truncate(limit);
            let Some(p) = best_prefix(target, &s.chars, word_complete, max, &mut s.rows) else {
                continue;
            };
            let key = (p.distance, !p.whole, target.len().abs_diff(p.len));
            if best.is_none_or(|(k, _)| key < k) {
                let found = Spelled {
                    distance: p.distance,
                    start,
                    chars: p.len,
                    whole: p.whole,
                };
                best = Some((key, found));
            }
        }
        best.map(|(_, found)| found)
    }

    /// The character ranges of `folded` that a match at `tier` covers.
    pub(super) fn matched_chars(
        &self,
        q: &Query,
        tier: NameTier,
        s: &mut Scratch,
    ) -> Vec<Range<usize>> {
        match tier {
            NameTier::Exact | NameTier::Prefix => {
                std::iter::once(0..q.joined.chars().count()).collect()
            }
            NameTier::WordPrefix => q
                .words
                .iter()
                .filter_map(|w| self.word_start_match(w).map(|b| self.span(b, w)))
                .collect(),
            NameTier::Contains | NameTier::Path => q
                .words
                .iter()
                .filter_map(|w| self.folded.find(w.as_str()).map(|b| self.span(b, w)))
                .collect(),
            NameTier::Fuzzy => self.fuzzy_positions(q, s),
            NameTier::Spelling => self
                .spelling(q, s)
                .map(|m| {
                    std::iter::once(self.char_index(m.start)..self.char_index(m.start) + m.chars)
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    fn span(&self, byte: usize, word: &str) -> Range<usize> {
        let start = self.char_index(byte);
        start..start + word.chars().count()
    }

    fn char_index(&self, byte: usize) -> usize {
        self.folded[..byte].chars().count()
    }

    fn fuzzy_positions(&self, q: &Query, s: &mut Scratch) -> Vec<Range<usize>> {
        let hay = self.haystack(&mut s.chars);
        let mut indices = Vec::new();
        if s.matcher
            .fuzzy_indices(hay, q.needle(), &mut indices)
            .is_none()
        {
            return Vec::new();
        }
        indices
            .into_iter()
            .map(|i| i as usize..i as usize + 1)
            .collect()
    }
}

/// The best tier from Exact to Fuzzy, with its score.
pub(super) fn primary(entry: &Entry, q: &Query, s: &mut Scratch) -> Option<(NameTier, u32)> {
    // The name must hold every query character for the first four tiers.
    if entry.mask & q.required == q.required {
        if entry.is_exact(q) {
            return Some((NameTier::Exact, EXACT_SCORE));
        }
        if entry.folded.starts_with(&q.joined) {
            return Some((NameTier::Prefix, PREFIX_SCORE));
        }
        if entry.is_word_prefix(q) {
            return Some((NameTier::WordPrefix, WORD_SCORE));
        }
        if entry.is_contains(q) {
            return Some((NameTier::Contains, CONTAINS_SCORE));
        }
    }
    if entry.is_path(q) {
        return Some((NameTier::Path, PATH_SCORE));
    }
    entry.fuzzy(q, s).map(|score| (NameTier::Fuzzy, score))
}

/// The spelling tier. Only called on entries that matched no better tier.
pub(super) fn spelling_match(entry: &Entry, q: &Query, s: &mut Scratch) -> Option<(NameTier, u32)> {
    let found = entry.spelling(q, s)?;
    let whole_word_bonus = if found.whole { WHOLE_WORD_BONUS } else { 0 };
    Some((
        NameTier::Spelling,
        SPELLING_SCORE - 100 * found.distance as u32 + whole_word_bonus,
    ))
}

/// Typos allowed for a word of `len` characters (`len` is at least 4).
fn max_typos(len: usize) -> usize {
    if len >= 8 { 2 } else { 1 }
}

/// Optimal string alignment distance (a swap of two neighbours costs 1)
/// between `a` and each prefix of `b`. Returns the prefix with the smallest
/// distance, if that distance is at most `max`. Ties prefer the whole word
/// (when `word_complete`), then the prefix closest in length to `a`.
/// Stops as soon as every value in a row exceeds `max`.
pub(super) fn best_prefix(
    a: &[char],
    b: &[char],
    word_complete: bool,
    max: usize,
    rows: &mut Vec<usize>,
) -> Option<Prefix> {
    let (n, m) = (a.len(), b.len());
    // Three rows in one buffer, row i at offset (i % 3) * width.
    let width = m + 1;
    let row = |i: usize| (i % 3) * width;
    rows.clear();
    rows.resize(3 * width, 0);
    for (j, cell) in rows.iter_mut().take(width).enumerate() {
        *cell = j;
    }
    for i in 1..=n {
        let (cur, prev, prev2) = (row(i), row(i - 1), row(i + 1));
        rows[cur] = i;
        let mut best = i;
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (rows[prev + j] + 1)
                .min(rows[cur + j - 1] + 1)
                .min(rows[prev + j - 1] + cost);
            // prev2 is row i - 2; i + 1 selects the same slot modulo 3.
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(rows[prev2 + j - 2] + 1);
            }
            rows[cur + j] = v;
            best = best.min(v);
        }
        if best > max {
            return None;
        }
    }
    let last = row(n);
    let mut best: Option<((usize, bool, usize), Prefix)> = None;
    for j in 1..=m {
        let distance = rows[last + j];
        if distance > max {
            continue;
        }
        let whole = word_complete && j == m;
        let key = (distance, !whole, n.abs_diff(j));
        if best.is_none_or(|(k, _)| key < k) {
            best = Some((
                key,
                Prefix {
                    distance,
                    len: j,
                    whole,
                },
            ));
        }
    }
    best.map(|(_, p)| p)
}

fn fold_name(name: &str) -> (String, Box<[usize]>, usize, u64) {
    let mut folded = String::with_capacity(name.len());
    let mut starts = Vec::new();
    let mut stem_end = 0;
    let mut mask = 0;
    let mut prev: Option<char> = None;
    for c in name.chars() {
        if prev.is_none_or(|p| starts_word(p, c)) {
            starts.push(folded.len());
        }
        // A dot first in the name does not start an extension.
        if c == '.' && prev.is_some() {
            stem_end = folded.len();
        }
        let f = fold_char(c);
        mask |= bit(f);
        folded.push(f);
        prev = Some(c);
    }
    (folded, starts.into_boxed_slice(), stem_end, mask)
}

/// Whether `c` begins a word after `prev`: after a non-alphanumeric
/// character, at a lower-to-upper case change, or between a letter and a digit.
fn starts_word(prev: char, c: char) -> bool {
    (!prev.is_alphanumeric() && c.is_alphanumeric())
        || (prev.is_lowercase() && c.is_uppercase())
        || (prev.is_alphabetic() && c.is_numeric())
        || (prev.is_numeric() && c.is_alphabetic())
}

fn fold_dirs(path: &str) -> String {
    let parent = path.rsplit_once(['/', '\\']).map_or("", |(dir, _)| dir);
    parent
        .chars()
        .map(|c| if c == '\\' { '/' } else { fold_char(c) })
        .collect()
}

/// Applications need at least this many query characters for fuzzy matching, so that a
/// short query does not show apps with unrelated letters.
const MIN_APP_FUZZY_CHARS: usize = 3;
/// Applications need at least this many query characters for spelling matches. A short
/// word has too many near misses ("fire" is one letter from "files").
const MIN_APP_SPELLING_CHARS: usize = 5;
/// Where a match on the generic name or a keyword ranks: after word-start name matches.
const META_RANK: u8 = 3;

/// How an application matched. A match on its generic name or a keyword has no
/// highlighted ranges, because the text is not shown.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AppMatch {
    pub tier: NameTier,
    /// True for a match on the generic name or a keyword.
    pub meta: bool,
    pub score: u32,
    /// Character ranges of the name that matched.
    pub ranges: Vec<Range<usize>>,
}

impl AppMatch {
    /// Lower is better. Name tiers keep their order, with the metadata tier between
    /// WordPrefix and Contains.
    pub(crate) fn rank(&self) -> u8 {
        if self.meta {
            return META_RANK;
        }
        match self.tier {
            NameTier::Exact => 0,
            NameTier::Prefix => 1,
            NameTier::WordPrefix => 2,
            NameTier::Contains | NameTier::Path => 4,
            NameTier::Fuzzy => 5,
            NameTier::Spelling => 6,
        }
    }
}

/// Matches a query against an application's name, and against its generic name and
/// keywords (given as one text). None if nothing matches or the query has no words.
pub(crate) fn app_match(name: &str, meta: &str, raw: &str) -> Option<AppMatch> {
    let q = Query::parse(raw)?;
    let entry = Entry::for_name(name);
    let mut s = Scratch::new();
    let name_match = name_tier(&entry, &q, &mut s).map(|(tier, score)| AppMatch {
        tier,
        meta: false,
        score,
        ranges: match tier {
            // The fuzzy rule has its own alignment, which the matcher may not choose.
            NameTier::Fuzzy => word_start_alignment(&entry, &q)
                .unwrap_or_default()
                .into_iter()
                .map(|i| i..i + 1)
                .collect(),
            _ => entry.matched_chars(&q, tier, &mut s),
        },
    });
    let meta_words: Vec<String> = fold(meta)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();
    let meta_match = q
        .words
        .iter()
        .all(|w| meta_words.iter().any(|m| m.starts_with(w.as_str())))
        .then(|| AppMatch {
            tier: NameTier::WordPrefix,
            meta: true,
            score: 0,
            ranges: Vec::new(),
        });
    match (name_match, meta_match) {
        (Some(n), Some(m)) => Some(if m.rank() < n.rank() { m } else { n }),
        (Some(n), None) => Some(n),
        (None, m) => m,
    }
}

/// The name tiers for applications: the same as for files, except that fuzzy matches
/// must start at a word, and spelling needs longer queries.
fn name_tier(entry: &Entry, q: &Query, s: &mut Scratch) -> Option<(NameTier, u32)> {
    if entry.mask & q.required == q.required {
        if entry.is_exact(q) {
            return Some((NameTier::Exact, EXACT_SCORE));
        }
        if entry.folded.starts_with(&q.joined) {
            return Some((NameTier::Prefix, PREFIX_SCORE));
        }
        if entry.is_word_prefix(q) {
            return Some((NameTier::WordPrefix, WORD_SCORE));
        }
        if entry.is_contains(q) {
            return Some((NameTier::Contains, CONTAINS_SCORE));
        }
    }
    if q.compact.len() >= MIN_APP_FUZZY_CHARS && word_start_alignment(entry, q).is_some() {
        // The score only orders matches within the tier. It is 0 when the matcher
        // would not have accepted the match on its own.
        return Some((NameTier::Fuzzy, entry.fuzzy(q, s).unwrap_or(0)));
    }
    if q.compact.len() >= MIN_APP_SPELLING_CHARS {
        return spelling_match(entry, q, s);
    }
    None
}

/// The positions in the folded name of one alignment of the query: the first query
/// character is the first character of a word, and the rest follow in order after it.
/// The first word that works is used. None if no word works.
fn word_start_alignment(entry: &Entry, q: &Query) -> Option<Vec<usize>> {
    let (&first, rest) = q.compact.split_first()?;
    entry.word_starts.iter().find_map(|&start| {
        let text = &entry.folded[start..];
        if text.chars().next() != Some(first) {
            return None;
        }
        let base = entry.char_index(start);
        let mut found = vec![base];
        let mut wanted = rest.iter().peekable();
        for (offset, c) in text.chars().enumerate().skip(1) {
            if wanted.peek() == Some(&&c) {
                wanted.next();
                found.push(base + offset);
            }
        }
        wanted.peek().is_none().then_some(found)
    })
}
