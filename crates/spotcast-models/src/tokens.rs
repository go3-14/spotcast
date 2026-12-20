//! Counts the tokens a text model would read, for cutting documents into passages.

use std::ops::Range;
use std::path::{Path, PathBuf};

use tokenizers::{EncodeOptions, Tokenizer};

use crate::error::{Error, Result};

/// Pieces sent to the tokenizer in one call.
const BATCH: usize = 4096;

/// Tells how a model's tokenizer cuts a text: how many tokens, and where each one lies.
///
/// This crate does not depend on the engine core, so the trait the splitter uses lives
/// in the core and is implemented for this type in the engine, which sees both.
///
/// The tokenizer library gives no offsets, so they are worked out here. The text is cut
/// into pieces that no tokenizer joins across (a run of letters and digits, a single
/// punctuation mark, a single Chinese character, an emoji with its modifiers). Each
/// piece is tokenized alone, and its token count is spread evenly over its characters.
/// The total is exact for WordPiece and close for others (a SentencePiece model adds a
/// word-start mark per piece, so it may count a little high, the safe side). Where a
/// piece has several tokens, the range of one token inside it is approximate; the
/// splitter only needs the count and the boundaries between pieces.
pub struct HfTokenCounter {
    tokenizer: Tokenizer,
    path: PathBuf,
    overhead: usize,
}

impl HfTokenCounter {
    /// Loads a `tokenizer.json`. Truncation and padding are switched off, so a long
    /// text is counted in full and never silently cut.
    pub fn load(path: &Path) -> Result<Self> {
        let tokenizer = tokenizers::from_file(path).map_err(|e| Error::Tokenizer {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
        Self::new(tokenizer, path)
    }

    /// Wraps a tokenizer that is already built. `path` is only used in error messages.
    pub fn new(tokenizer: Tokenizer, path: &Path) -> Result<Self> {
        let mut counter = Self {
            tokenizer,
            path: path.to_path_buf(),
            overhead: 0,
        };
        let with = counter.encode(&[""], &Self::options(true))?;
        counter.overhead = with.first().copied().unwrap_or(0);
        Ok(counter)
    }

    fn options(special: bool) -> EncodeOptions {
        EncodeOptions::default()
            .with_add_special_tokens(special)
            .without_truncation()
            .without_padding()
    }

    fn encode(&self, pieces: &[&str], options: &EncodeOptions) -> Result<Vec<usize>> {
        let fail = |message: String| Error::Tokenizer {
            path: self.path.clone(),
            message,
        };
        let encodings = self
            .tokenizer
            .encode(pieces.to_vec(), options)
            .wait()
            .map_err(|e| fail(e.to_string()))?;
        if encodings.len() != pieces.len() {
            return Err(fail(
                "the tokenizer returned the wrong number of results".into(),
            ));
        }
        Ok(encodings.iter().map(|e| e.len()).collect())
    }

    /// How many special tokens the model adds to any text (start, end, ...).
    pub fn overhead(&self) -> usize {
        self.overhead
    }

    /// The tokens of `text` as byte ranges of `text`, special tokens left out. See the
    /// type's notes for how exact the ranges are.
    pub fn token_spans(&self, text: &str) -> Result<Vec<Range<usize>>> {
        let pieces = pieces(text);
        let options = Self::options(false);
        let mut spans = Vec::new();
        for batch in pieces.chunks(BATCH) {
            let inputs: Vec<&str> = batch.iter().map(|r| &text[r.clone()]).collect();
            let counts = self.encode(&inputs, &options)?;
            for (piece, n) in batch.iter().zip(counts) {
                spread(text, piece, n, &mut spans);
            }
        }
        Ok(spans)
    }
}

/// Gives a piece with `n` tokens `n` ranges, evenly over its characters. More tokens
/// than characters repeat a character.
fn spread(text: &str, piece: &Range<usize>, n: usize, spans: &mut Vec<Range<usize>>) {
    if n == 0 {
        return;
    }
    let part = &text[piece.clone()];
    let mut edges: Vec<usize> = part.char_indices().map(|(i, _)| piece.start + i).collect();
    let k = edges.len();
    edges.push(piece.end);
    for i in 0..n {
        let first = i * k / n;
        let last = ((i + 1) * k / n).max(first + 1);
        spans.push(edges[first]..edges[last]);
    }
}

/// Characters that belong to the one before: combining marks, variation selectors,
/// emoji skin tones and the joiner of emoji sequences.
fn attaches(c: char) -> bool {
    matches!(c as u32,
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF
        | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F | 0x200C | 0x200D | 0x1F3FB..=0x1F3FF
        | 0xE0100..=0xE01EF)
}

/// Chinese, Japanese kana and similar characters: each is a word of its own.
fn is_ideograph(c: char) -> bool {
    matches!(c as u32,
        0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x3FFFF)
}

/// Cuts text into the pieces that are tokenized alone. White space is dropped.
fn pieces(text: &str) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut open = false; // the last piece may still grow
    let mut joined = false; // the last character was a joiner, so the next attaches
    for (i, c) in text.char_indices() {
        let end = i + c.len_utf8();
        if c.is_whitespace() {
            open = false;
            joined = false;
        } else if attaches(c) || joined {
            match out.last_mut() {
                Some(last) if last.end == i => last.end = end,
                _ => out.push(i..end),
            }
            joined = c == '\u{200d}';
        } else if c.is_alphanumeric() && !is_ideograph(c) {
            match out.last_mut() {
                Some(last) if open && last.end == i => last.end = end,
                _ => out.push(i..end),
            }
            open = true;
            joined = false;
        } else {
            out.push(i..end);
            open = false;
            joined = c == '\u{200d}';
        }
    }
    out
}

#[cfg(test)]
mod tests;
