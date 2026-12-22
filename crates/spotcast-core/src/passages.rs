//! Cuts the text of a section into passages that fit a text model.
//!
//! A section (a page, a slide, a heading, a block of lines) can be far longer than a
//! model reads at once. A passage is a byte range of one section, short enough for the
//! model and cut where a person would cut. Passages are always rebuilt from `sections`:
//! the table holds only ranges, so nothing else has to be kept in step. A section that
//! is rewritten (deleted and inserted again) drops its passages, and their vectors,
//! through `ON DELETE CASCADE`. Never use `INSERT OR REPLACE` on `sections`: it would
//! skip the keyword-index trigger.
//!
//! The splitting code is pure. It knows no model; a [`TokenCounter`] tells it what the
//! model's tokenizer would see.

use std::ops::Range;

use rusqlite::{Connection, OptionalExtension, Transaction};

use crate::error::{Error, Result};

mod snippet;
pub use snippet::{Snippet, snippet};

/// Gives the splitter the tokens a model would read, without tying it to one model.
pub trait TokenCounter {
    /// The byte range in `text` of every token the model would see, in order. Special
    /// tokens (start, end) are not listed. Ranges lie on character boundaries, are not
    /// empty and never go backwards (a start or an end is never smaller than the one
    /// before). A character that the tokenizer splits into several tokens may be
    /// listed several times. Text that makes no token (white space) is just not listed.
    fn token_spans(&self, text: &str) -> Result<Vec<Range<usize>>>;

    /// How many special tokens the model adds around a text (start, end, ...).
    fn overhead(&self) -> usize;
}

/// How big a passage may be.
///
/// The defaults suit a model that reads 512 tokens: a passage holds at most 256 tokens
/// of content, leaving the other half for a heading, the "passage:" or "query:" prefix
/// some models want, and the special tokens. Smaller passages rank sharper, because one
/// vector then describes one idea, not a whole page. Neighbouring passages share 32
/// tokens, so a sentence that is cut at an edge is whole in one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkConfig {
    /// The most content tokens in one passage.
    pub max_tokens: usize,
    /// About how many tokens a passage repeats from the one before it.
    pub overlap_tokens: usize,
    /// What the model can read at all, special tokens and prefix included.
    pub model_max_tokens: usize,
}

/// A passage always has at least this many content tokens of room.
const MIN_BUDGET: usize = 16;

impl Default for ChunkConfig {
    fn default() -> Self {
        Self {
            max_tokens: 256,
            overlap_tokens: 32,
            model_max_tokens: 512,
        }
    }
}

impl ChunkConfig {
    /// Checks the numbers and returns how many content tokens a passage may hold:
    /// `min(max_tokens, model_max_tokens - overhead - prefix_tokens)`. A passage of that
    /// many tokens, plus the prefix and the special tokens, never exceeds
    /// `model_max_tokens`.
    pub fn validate(&self, overhead: usize, prefix_tokens: usize) -> Result<usize> {
        if self.overlap_tokens * 2 >= self.max_tokens {
            return Err(Error::invalid(
                "the passage overlap must be less than half the passage size",
            ));
        }
        let room = self
            .model_max_tokens
            .saturating_sub(overhead.saturating_add(prefix_tokens));
        let budget = self.max_tokens.min(room);
        if budget < MIN_BUDGET || budget <= self.overlap_tokens * 2 {
            return Err(Error::invalid(
                "the model's limit leaves too little room for the text of a passage",
            ));
        }
        Ok(budget)
    }
}

/// Splits `text` into passages: byte ranges, in order, trimmed of white space.
///
/// `prefix_tokens` is the room the caller keeps for what it puts before the text (a
/// heading, a "passage:" prefix). The guarantee: tokenizing a passage gives at most
/// `config.max_tokens` tokens, and that plus `prefix_tokens` plus the counter's
/// `overhead` is at most `config.model_max_tokens`.
///
/// Every byte that is not white space lies in at least one passage. A passage ends at
/// the best place near the end of its window, in this order: a blank line, a line end,
/// the end of a sentence, any white space, and only when there is none (a long base64
/// blob, text without spaces) between two tokens. The next passage starts about
/// `overlap_tokens` before the end of the last, moved forward to a word start.
///
/// The counter is asked once, for the whole text; the work after that is linear.
pub fn split(
    text: &str,
    counter: &dyn TokenCounter,
    config: &ChunkConfig,
    prefix_tokens: usize,
) -> Result<Vec<Range<usize>>> {
    let budget = config.validate(counter.overhead(), prefix_tokens)?;
    let spans = counter.token_spans(text)?;
    check_spans(text, &spans)?;
    let n = spans.len();
    if n == 0 {
        let range = trimmed(text, 0, text.len());
        return Ok(if range.is_empty() {
            vec![]
        } else {
            vec![range]
        });
    }
    let cuts = Cuts {
        text,
        spans: &spans,
    };
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut a = 0;
    loop {
        let b = if n - a <= budget {
            n
        } else {
            cuts.choose(a, a + budget)
        };
        let start = if a == 0 { 0 } else { spans[a].start };
        let end = if b == n {
            text.len()
        } else {
            spans[b - 1].end.max(spans[b].start)
        };
        let range = trimmed(text, start, end);
        let inside_last = out
            .last()
            .is_some_and(|p| range.start >= p.start && range.end <= p.end);
        if !range.is_empty() && !inside_last {
            out.push(range);
        }
        if b >= n {
            break;
        }
        a = cuts.next_start(a, b, config.overlap_tokens);
    }
    Ok(out)
}

fn check_spans(text: &str, spans: &[Range<usize>]) -> Result<()> {
    let bad = |what: &str| Err(Error::invalid(format!("the tokenizer gave {what}")));
    let (mut prev_start, mut prev_end) = (0, 0);
    for s in spans {
        if s.start >= s.end || s.end > text.len() {
            return bad("an empty or outside token range");
        }
        if !text.is_char_boundary(s.start) || !text.is_char_boundary(s.end) {
            return bad("a token range inside a character");
        }
        if s.start < prev_start || s.end < prev_end {
            return bad("token ranges out of order");
        }
        (prev_start, prev_end) = (s.start, s.end);
    }
    Ok(())
}

fn trimmed(text: &str, start: usize, end: usize) -> Range<usize> {
    let part = &text[start..end];
    let lead = part.len() - part.trim_start().len();
    let body = part.trim();
    start + lead..start + lead + body.len()
}

/// How good a place to cut a boundary between two tokens is. Higher is better.
const EDGE: u8 = 0;
const SPACE: u8 = 1;
const SENTENCE: u8 = 2;
const LINE: u8 = 3;
const PARAGRAPH: u8 = 4;

struct Cuts<'a> {
    text: &'a str,
    spans: &'a [Range<usize>],
}

impl Cuts<'_> {
    /// The rank of the boundary before token `i` (0 < i < n).
    fn rank(&self, i: usize) -> u8 {
        let before = self.spans[i - 1].end;
        let after = self.spans[i].start;
        if after < before {
            return EDGE; // both tokens come from one character
        }
        let gap = &self.text[before..after];
        let newlines = gap.bytes().filter(|&b| b == b'\n').count();
        if newlines >= 2 || gap.contains('\u{2029}') {
            return PARAGRAPH;
        }
        if newlines == 1 || gap.contains(['\u{2028}', '\u{b}', '\u{c}']) {
            return LINE;
        }
        if self.ends_sentence(before, !gap.is_empty()) {
            return SENTENCE;
        }
        if gap.is_empty() { EDGE } else { SPACE }
    }

    /// Whether the text before `end` finishes a sentence. `.`, `!` and `?` need white
    /// space after them, so "3.14" and "a.b" stay whole. The full-width marks used in
    /// Chinese and Japanese need none.
    fn ends_sentence(&self, end: usize, spaced: bool) -> bool {
        let head = &self.text[..end];
        match head.chars().next_back() {
            Some('。' | '！' | '？') => true,
            Some('!' | '?') => spaced,
            Some('.') => spaced && !abbreviation(&head[..head.len() - 1]),
            _ => false,
        }
    }

    /// Where the passage that starts at token `a` ends (exclusive), when it cannot take
    /// everything up to `limit`.
    fn choose(&self, a: usize, limit: usize) -> usize {
        let fill = a + ((limit - a) / 2).max(1);
        // Best rank wins, the later cut wins a tie. The second half of the window is
        // looked at first so a paragraph break near the start does not make a tiny
        // passage; only if it has no good cut is the first half used.
        let best = |from: usize, to: usize| {
            (from..=to)
                .map(|i| (self.rank(i), i))
                .filter(|&(r, _)| r >= SPACE)
                .max()
        };
        best(fill, limit)
            .or_else(|| best(a + 1, fill - 1))
            .map_or(limit, |(_, i)| i)
    }

    /// Where the next passage starts, given that the one before covered tokens `a..b`.
    fn next_start(&self, a: usize, b: usize, overlap: usize) -> usize {
        // Repeat about `overlap` tokens, but never more than half the passage, so
        // every passage brings something new.
        let lo = b.saturating_sub(overlap).max(a + (b - a).div_ceil(2));
        if lo >= b {
            return b;
        }
        (lo..b).find(|&c| self.rank(c) >= SPACE).unwrap_or(lo)
    }
}

/// A word before a full stop that probably does not end a sentence: an initial or a
/// common short form.
fn abbreviation(before_dot: &str) -> bool {
    let word: String = before_dot
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<String>()
        .to_lowercase();
    word.chars().count() == 1 && word.chars().all(char::is_alphabetic)
        || matches!(
            word.as_str(),
            "mr" | "mrs"
                | "ms"
                | "dr"
                | "prof"
                | "vs"
                | "fig"
                | "no"
                | "st"
                | "jr"
                | "sr"
                | "eg"
                | "ie"
        )
}

/// A stored passage: a byte range of its section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Passage {
    pub id: i64,
    pub ord: i64,
    pub start_byte: usize,
    pub end_byte: usize,
}

/// A passage with its text and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassageText {
    pub text: String,
    pub heading: Option<String>,
    pub page: Option<i64>,
    /// The line of the file where the passage starts, for sections cut by lines.
    pub line: Option<i64>,
    pub file_id: i64,
    /// Whether text of the first line lies before the passage, and of the last after it.
    pub starts_mid_line: bool,
    pub ends_mid_line: bool,
}

/// Stores the passages of a section, replacing the old ones (and, by the cascade, their
/// vectors).
pub fn replace(tx: &Transaction<'_>, section_id: i64, ranges: &[Range<usize>]) -> Result<()> {
    tx.execute("DELETE FROM passages WHERE section_id = ?1", [section_id])?;
    let mut insert = tx.prepare_cached(
        "INSERT INTO passages (section_id, ord, start_byte, end_byte) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (ord, r) in ranges.iter().enumerate() {
        insert.execute((section_id, ord as i64, r.start as i64, r.end as i64))?;
    }
    Ok(())
}

/// The passages of a section, in order.
pub fn for_section(conn: &Connection, section_id: i64) -> Result<Vec<Passage>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, ord, start_byte, end_byte FROM passages WHERE section_id = ?1 ORDER BY ord",
    )?;
    let rows = stmt.query_map([section_id], |row| {
        Ok(Passage {
            id: row.get(0)?,
            ord: row.get(1)?,
            start_byte: row.get::<_, i64>(2)? as usize,
            end_byte: row.get::<_, i64>(3)? as usize,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// The text of a passage. A range that no longer fits the section (it was rewritten and
/// the passages were not rebuilt) is an error, never a panic.
pub fn text_of(conn: &Connection, passage_id: i64) -> Result<PassageText> {
    type Row = (
        String,
        Option<String>,
        Option<i64>,
        Option<i64>,
        i64,
        i64,
        i64,
    );
    let row: Option<Row> = conn
        .prepare_cached(
            "SELECT s.text, s.heading, s.page, s.start_line, s.file_id, p.start_byte, p.end_byte \
             FROM passages p JOIN sections s ON s.id = p.section_id WHERE p.id = ?1",
        )?
        .query_row([passage_id], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .optional()?;
    let Some((section, heading, page, start_line, file_id, start, end)) = row else {
        return Err(Error::NotFound("passage".to_string()));
    };
    let stale = || Error::invalid("the passage no longer matches its section");
    let (start, end) = (
        usize::try_from(start).map_err(|_| stale())?,
        usize::try_from(end).map_err(|_| stale())?,
    );
    let text = section
        .get(start..end)
        .filter(|t| !t.is_empty())
        .ok_or_else(stale)?;
    let line =
        start_line.map(|l| l + section[..start].bytes().filter(|&b| b == b'\n').count() as i64);
    let inside = |part: &str| !part.trim().is_empty();
    let before = section[..start].rsplit('\n').next().unwrap_or("");
    let after = section[end..].split('\n').next().unwrap_or("");
    Ok(PassageText {
        starts_mid_line: inside(before),
        ends_mid_line: inside(after) && !text.ends_with('\n'),
        text: text.to_string(),
        heading,
        page,
        line,
        file_id,
    })
}

#[cfg(test)]
mod tests;
