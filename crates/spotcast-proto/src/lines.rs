//! Reading JSON lines with a size limit.

use std::io::{self, BufRead};

/// What `read_line` found.
pub enum Line {
    /// The connection ended. A last line without a newline does not count.
    Eof,
    /// A whole line is in the buffer, without its newline.
    Data,
    /// The line was over the limit. It was read to its end and dropped.
    TooLong,
}

/// Reads one line into `buf`. A line over `max` bytes is read to its end and dropped,
/// without keeping it in memory.
pub fn read_line(reader: &mut impl BufRead, buf: &mut Vec<u8>, max: usize) -> io::Result<Line> {
    buf.clear();
    let mut too_long = false;
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Ok(Line::Eof);
        }
        let end = chunk.iter().position(|&b| b == b'\n');
        let piece = &chunk[..end.unwrap_or(chunk.len())];
        if !too_long {
            if buf.len() + piece.len() > max {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(piece);
            }
        }
        let used = end.map_or(chunk.len(), |i| i + 1);
        reader.consume(used);
        if end.is_some() {
            return Ok(if too_long { Line::TooLong } else { Line::Data });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Cursor};

    fn lines(input: &[u8], max: usize) -> Vec<(String, bool)> {
        let mut reader = BufReader::with_capacity(8, Cursor::new(input.to_vec()));
        let mut buf = Vec::new();
        let mut out = Vec::new();
        loop {
            match read_line(&mut reader, &mut buf, max).unwrap() {
                Line::Eof => return out,
                Line::Data => out.push((String::from_utf8_lossy(&buf).into_owned(), false)),
                Line::TooLong => out.push((String::new(), true)),
            }
        }
    }

    #[test]
    fn lines_are_split_on_newlines() {
        let got = lines(b"one\ntwo\n\nthree\n", 100);
        let text: Vec<&str> = got.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(text, ["one", "two", "", "three"]);
    }

    #[test]
    fn a_line_over_the_limit_is_dropped_and_the_next_one_still_reads() {
        let mut input = vec![b'x'; 50];
        input.extend_from_slice(b"\nok\n");
        let got = lines(&input, 10);
        assert_eq!(got, [(String::new(), true), ("ok".to_string(), false)]);
        // Exactly at the limit is fine.
        let got = lines(b"0123456789\n", 10);
        assert_eq!(got, [("0123456789".to_string(), false)]);
    }

    #[test]
    fn a_line_without_a_newline_at_the_end_is_not_a_request() {
        assert!(lines(b"partial", 100).is_empty());
    }
}
