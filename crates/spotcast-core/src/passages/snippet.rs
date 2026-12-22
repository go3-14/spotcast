//! The text shown for a file that was found only by meaning. No word of the query is
//! known to be in it, so nothing is highlighted.

use super::PassageText;

const SNIPPET_CHARS: usize = 160;
const ELLIPSIS: char = '\u{2026}';
/// A line with fewer words is likely a heading, a number or a rule.
const MIN_WORDS: usize = 4;

/// One line of a passage, ready to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snippet {
    pub text: String,
    /// The line of the file that the text is on, when the section has lines.
    pub line: Option<u32>,
}

/// The first line of the passage with at least four words, or else its first line that is
/// not blank, cut at a word to about 160 characters. "…" marks a cut, also where the
/// passage itself starts or ends inside the line.
pub fn snippet(passage: &PassageText) -> Snippet {
    let lines: Vec<&str> = passage.text.split('\n').collect();
    let index = lines
        .iter()
        .position(|l| l.split_whitespace().count() >= MIN_WORDS)
        .or_else(|| lines.iter().position(|l| !l.trim().is_empty()))
        .unwrap_or(0);
    // `trim` also takes the carriage return of a Windows line end.
    let body = lines[index].trim();
    let cut_before = index == 0 && passage.starts_mid_line;
    let cut_after = index + 1 == lines.len() && passage.ends_mid_line;

    let (kept, shortened) = cut_at_word(body, SNIPPET_CHARS);
    let mut text = String::new();
    if cut_before {
        text.push(ELLIPSIS);
    }
    text.push_str(kept);
    if shortened || cut_after {
        text.push(ELLIPSIS);
    }
    let line = passage.line.and_then(|first| {
        u32::try_from(first.saturating_add(i64::try_from(index).unwrap_or(i64::MAX))).ok()
    });
    Snippet { text, line }
}

/// At most `max` characters of `text`, ending at a word where there is one, and whether
/// anything was left out.
fn cut_at_word(text: &str, max: usize) -> (&str, bool) {
    let Some((end, next)) = text.char_indices().nth(max) else {
        return (text, false);
    };
    let head = &text[..end];
    if next.is_whitespace() {
        return (head.trim_end(), true);
    }
    match head.rfind(char::is_whitespace) {
        Some(space) => (head[..space].trim_end(), true),
        None => (head, true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn passage(text: &str, line: Option<i64>) -> PassageText {
        PassageText {
            text: text.to_string(),
            heading: None,
            page: None,
            line,
            file_id: 1,
            starts_mid_line: false,
            ends_mid_line: false,
        }
    }

    fn shown(text: &str) -> (String, Option<u32>) {
        let s = snippet(&passage(text, Some(10)));
        (s.text, s.line)
    }

    #[test]
    fn the_first_line_with_four_words_is_shown_with_its_line_number() {
        assert_eq!(
            shown("Title\n\nthe second real line\nanother real line of text"),
            ("the second real line".to_string(), Some(12))
        );
        // Windows line ends count as one line each, and the return is not shown.
        assert_eq!(
            shown("Title\r\n\r\nthe second real line\r\nmore"),
            ("the second real line".to_string(), Some(12))
        );
    }

    #[test]
    fn without_such_a_line_the_first_line_that_is_not_blank_is_shown() {
        assert_eq!(
            shown("\n  \nshort one\nno"),
            ("short one".to_string(), Some(12))
        );
        assert_eq!(shown(""), (String::new(), Some(10)));
        assert_eq!(snippet(&passage("a b c d", None)).line, None);
    }

    #[test]
    fn a_long_line_is_cut_at_a_word() {
        let long = "word ".repeat(60);
        let (text, _) = shown(&long);
        assert_eq!(text, format!("{}\u{2026}", "word ".repeat(32).trim_end()));
        // One word longer than the snippet is cut inside, at a character.
        let blob = "é".repeat(400);
        let (text, _) = shown(&blob);
        assert_eq!(text.chars().count(), SNIPPET_CHARS + 1);
    }

    #[test]
    fn a_passage_that_starts_or_ends_inside_a_line_is_marked() {
        let mut p = passage("of a sentence that goes on", Some(3));
        p.starts_mid_line = true;
        p.ends_mid_line = true;
        assert_eq!(
            snippet(&p).text,
            "\u{2026}of a sentence that goes on\u{2026}"
        );
        // A later line starts at a line, so only the passage's own ends are marked.
        let mut p = passage("x\nwhole line of four words\ntail", Some(1));
        p.starts_mid_line = true;
        p.ends_mid_line = true;
        assert_eq!(snippet(&p).text, "whole line of four words");
    }
}
