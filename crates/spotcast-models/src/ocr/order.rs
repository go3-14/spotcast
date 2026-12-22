//! Puts recognised lines in reading order: rows top to bottom, and within a row left to
//! right. Two boxes share a row when their vertical extents overlap by at least half of
//! the shorter one.

/// One recognised line with the box it came from.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Line {
    pub text: String,
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

/// The lines as text: each row's words joined by a space, rows joined by '\n'.
pub(crate) fn reading_order(lines: &[Line]) -> String {
    let mut by_top: Vec<&Line> = lines.iter().collect();
    by_top.sort_by(|a, b| a.top.total_cmp(&b.top).then(a.left.total_cmp(&b.left)));

    // Each row remembers the extent of its first (highest) member.
    let mut rows: Vec<(f32, Vec<&Line>)> = Vec::new();
    for line in by_top {
        let height = (line.bottom - line.top).max(0.0);
        let home = rows.iter_mut().find(|(_, members)| {
            let first = members[0];
            let row_height = (first.bottom - first.top).max(0.0);
            let overlap = line.bottom.min(first.bottom) - line.top.max(first.top);
            let shorter = height.min(row_height);
            if shorter <= 0.0 {
                // A zero-height box can only join a row it sits inside.
                overlap >= 0.0 && line.top >= first.top && line.top <= first.bottom
            } else {
                overlap >= 0.5 * shorter
            }
        });
        match home {
            Some((_, members)) => members.push(line),
            None => rows.push((line.top, vec![line])),
        }
    }

    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out = String::new();
    for (i, (_, mut members)) in rows.into_iter().enumerate() {
        members.sort_by(|a, b| a.left.total_cmp(&b.left));
        if i > 0 {
            out.push('\n');
        }
        for (j, line) in members.iter().enumerate() {
            if j > 0 {
                out.push(' ');
            }
            out.push_str(&line.text);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, left: f32, top: f32, right: f32, bottom: f32) -> Line {
        Line {
            text: text.to_string(),
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn rows_go_top_to_bottom_and_words_left_to_right() {
        let lines = vec![
            line("second", 60.0, 30.0, 110.0, 42.0),
            line("world", 60.0, 2.0, 110.0, 14.0),
            line("line", 0.0, 31.0, 50.0, 41.0),
            line("hello", 0.0, 1.0, 50.0, 13.0),
        ];
        assert_eq!(reading_order(&lines), "hello world\nline second");
    }

    #[test]
    fn a_slightly_skewed_row_stays_one_row() {
        let lines = vec![
            line("a", 0.0, 10.0, 20.0, 30.0),
            line("b", 30.0, 14.0, 50.0, 34.0),
            line("c", 60.0, 9.0, 80.0, 29.0),
        ];
        assert_eq!(reading_order(&lines), "a b c");
    }

    #[test]
    fn touching_rows_are_not_merged() {
        let lines = vec![
            line("top", 0.0, 0.0, 40.0, 20.0),
            line("next", 0.0, 20.0, 40.0, 40.0),
        ];
        assert_eq!(reading_order(&lines), "top\nnext");
    }

    #[test]
    fn no_lines_give_an_empty_string() {
        assert_eq!(reading_order(&[]), "");
    }

    #[test]
    fn zero_height_boxes_do_not_panic_or_vanish() {
        let lines = vec![line("x", 5.0, 5.0, 9.0, 5.0), line("y", 0.0, 5.0, 4.0, 5.0)];
        let text = reading_order(&lines);
        assert!(text.contains('x') && text.contains('y'), "{text:?}");
    }
}
