#![allow(clippy::single_range_in_vec_init)]

use std::time::Instant;

use super::*;
use crate::Database;

/// A stand-in tokenizer: runs of letters and digits give a token per 4 characters,
/// every other character that is not white space is a token of its own.
struct Toy {
    overhead: usize,
}

impl TokenCounter for Toy {
    fn token_spans(&self, text: &str) -> Result<Vec<Range<usize>>> {
        let mut spans = Vec::new();
        let mut run: Option<(usize, usize)> = None; // (start, chars)
        let flush =
            |run: &mut Option<(usize, usize)>, end: usize, spans: &mut Vec<Range<usize>>| {
                if let Some((start, _)) = run.take() {
                    spans.push(start..end);
                }
            };
        for (i, c) in text.char_indices() {
            if c.is_alphanumeric() {
                match &mut run {
                    Some((_, n)) if *n == 4 => {
                        flush(&mut run, i, &mut spans);
                        run = Some((i, 1));
                    }
                    Some((_, n)) => *n += 1,
                    None => run = Some((i, 1)),
                }
            } else {
                flush(&mut run, i, &mut spans);
                if !c.is_whitespace() {
                    spans.push(i..i + c.len_utf8());
                }
            }
        }
        flush(&mut run, text.len(), &mut spans);
        Ok(spans)
    }

    fn overhead(&self) -> usize {
        self.overhead
    }
}

const TOY: Toy = Toy { overhead: 2 };

fn small() -> ChunkConfig {
    ChunkConfig {
        max_tokens: 40,
        overlap_tokens: 6,
        model_max_tokens: 64,
    }
}

/// Small deterministic generator, so the tests need no extra crate.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Checks the two promises: nothing is lost, nothing is too big.
fn check(text: &str, config: &ChunkConfig, prefix: usize) -> Vec<Range<usize>> {
    let passages = split(text, &TOY, config, prefix).unwrap();
    let mut covered = vec![false; text.len()];
    for p in &passages {
        assert!(text.is_char_boundary(p.start) && text.is_char_boundary(p.end));
        let t = &text[p.clone()];
        assert_eq!(t, t.trim(), "passage is not trimmed");
        assert!(!t.is_empty());
        let tokens = TOY.token_spans(t).unwrap().len();
        assert!(tokens <= config.max_tokens, "{tokens} tokens");
        assert!(tokens + prefix + TOY.overhead() <= config.model_max_tokens);
        covered[p.clone()].fill(true);
    }
    for w in passages.windows(2) {
        assert!(
            w[0].start < w[1].start && w[0].end < w[1].end,
            "no progress"
        );
    }
    for (i, c) in text.char_indices() {
        if !c.is_whitespace() {
            assert!(covered[i], "byte {i} ({c:?}) is in no passage");
        }
    }
    passages
}

#[test]
fn nothing_gives_no_passages() {
    assert!(split("", &TOY, &small(), 0).unwrap().is_empty());
    assert!(split(" \n\t\r\n ", &TOY, &small(), 0).unwrap().is_empty());
}

#[test]
fn short_text_is_one_trimmed_passage() {
    let text = "  \n Hello there.\n\n";
    let p = check(text, &small(), 0);
    assert_eq!(p.len(), 1);
    assert_eq!(&text[p[0].clone()], "Hello there.");
}

#[test]
fn prefers_paragraph_then_line_then_sentence_then_space() {
    let words = |n: usize| vec!["aaaa"; n].join(" ");
    // A blank line inside the window wins over later sentence ends.
    let text = format!("{}\n\n{}. {}. {}", words(25), words(4), words(4), words(30));
    let p = check(&text, &small(), 0);
    assert!(text[..p[0].end].ends_with("aaaa"));
    assert_eq!(&text[p[0].end..p[0].end + 2], "\n\n");

    // Without a blank line, a line end wins over a sentence end.
    let text = format!("{}\n{}. {}", words(25), words(8), words(30));
    let p = check(&text, &small(), 0);
    assert_eq!(&text[p[0].end..p[0].end + 1], "\n");

    // Then a sentence end over any space.
    let text = format!("{}. {} {}", words(25), words(8), words(30));
    let p = check(&text, &small(), 0);
    assert!(text[..p[0].end].ends_with('.'));

    // Then any white space.
    let text = words(100);
    let p = check(&text, &small(), 0);
    assert!(text[p[0].end..].starts_with(' '));
}

#[test]
fn decimals_and_abbreviations_are_not_sentence_ends() {
    let text = format!(
        "{} 3.14 {} Dr. Who {}",
        "ab ".repeat(14),
        "cd ".repeat(10),
        "ef ".repeat(30)
    );
    let p = check(&text, &small(), 0);
    for r in &p[..p.len() - 1] {
        let end = &text[..r.end];
        assert!(!end.ends_with("3.") && !end.ends_with("Dr."));
    }
}

#[test]
fn full_width_sentence_ends_cut_without_spaces() {
    let text = "今日は天気がいいです。".repeat(40);
    let p = check(&text, &small(), 0);
    assert!(p.len() > 1);
    for r in &p[..p.len() - 1] {
        assert!(text[..r.end].ends_with('。'));
    }
}

#[test]
fn a_blob_without_white_space_is_cut_at_token_edges() {
    let text = "x".repeat(4000);
    let p = check(&text, &small(), 0);
    assert!(p.len() > 20);
}

#[test]
fn neighbours_overlap_at_a_word_start() {
    let text: String = (0..300).map(|i| format!("w{i:03} ")).collect();
    let p = check(&text, &small(), 0);
    assert!(p.len() > 3);
    for w in p.windows(2) {
        assert!(w[1].start < w[0].end, "no overlap");
        assert!(text[..w[1].start].ends_with(' '), "starts inside a word");
    }
}

#[test]
fn the_prefix_shrinks_the_passages() {
    let text = "word ".repeat(2000);
    let wide = check(&text, &small(), 0);
    let narrow = check(&text, &small(), 30);
    assert!(narrow.len() > wide.len());
}

#[test]
fn bad_configs_are_refused() {
    let text = "word ".repeat(100);
    let mut c = small();
    c.overlap_tokens = 20;
    assert!(split(&text, &TOY, &c, 0).is_err());
    assert!(split(&text, &TOY, &small(), 60).is_err());
    assert!(ChunkConfig::default().validate(2, 100).is_ok());
}

#[test]
fn broken_token_ranges_are_an_error_not_a_panic() {
    struct Bad(Vec<Range<usize>>);
    impl TokenCounter for Bad {
        fn token_spans(&self, _: &str) -> Result<Vec<Range<usize>>> {
            Ok(self.0.clone())
        }
        fn overhead(&self) -> usize {
            0
        }
    }
    let t = "añb";
    for spans in [vec![0..9], vec![0..2], vec![1..3, 0..1], vec![1..1]] {
        assert!(split(t, &Bad(spans), &small(), 0).is_err());
    }
}

#[test]
fn adversarial_texts_lose_nothing() {
    let mut texts = vec![
        "你好世界".repeat(500),
        "👨‍👩‍👧‍👦 e\u{301}a\u{308} 🇯🇵 ".repeat(200),
        format!("{}\n{}", "a".repeat(5000), "b".repeat(5000)),
        "!?.;,。！？".repeat(300),
        "line one\r\nline two\r\n\r\npara\r\n".repeat(100),
        "\n\n\n   \t\n".repeat(50) + "end",
        "a. ".repeat(500),
    ];
    texts.push(texts[0].clone() + &texts[2]);
    for t in &texts {
        check(t, &small(), 0);
        check(t, &ChunkConfig::default(), 10);
    }
}

#[test]
fn random_texts_lose_nothing() {
    let pieces = [
        "word",
        "the",
        "a",
        "3.14",
        "Dr.",
        ".",
        "! ",
        "? ",
        "\n",
        "\n\n",
        "\r\n",
        " ",
        "  ",
        "漢字",
        "。",
        "é",
        "e\u{301}",
        "😀",
        "x".repeat(70).leak(),
        "0123456789",
        "-",
        "…",
    ];
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for round in 0..300 {
        let n = 1 + rng.below(if round % 10 == 0 { 3000 } else { 200 });
        let text: String = (0..n).map(|_| pieces[rng.below(pieces.len())]).collect();
        let config = ChunkConfig {
            max_tokens: 16 + rng.below(60),
            overlap_tokens: rng.below(8),
            model_max_tokens: 128,
        };
        check(&text, &config, rng.below(10));
    }
}

#[test]
fn a_big_text_is_split_fast_and_whole() {
    let para = "The quick brown fox jumps over the lazy dog. It was 3.14 metres long!\n";
    let text = para.repeat(30_000); // about 2 MiB
    assert!(text.len() > 2_000_000);
    let begin = Instant::now();
    let p = check(&text, &ChunkConfig::default(), 20);
    let took = begin.elapsed();
    eprintln!(
        "split of {} bytes into {} passages took {took:?}",
        text.len(),
        p.len()
    );
}

#[test]
#[ignore = "timing only: cargo test --release -p spotcast-core passages -- --ignored --nocapture"]
fn timing() {
    let para = "The quick brown fox jumps over the lazy dog. It was 3.14 metres long!\n";
    for (name, text) in [
        ("32 KiB section", para.repeat(32 * 1024 / para.len())),
        ("2 MiB file", para.repeat(2 * 1024 * 1024 / para.len())),
    ] {
        let counter = Toy { overhead: 2 };
        let begin = Instant::now();
        let spans = counter.token_spans(&text).unwrap();
        let counted = begin.elapsed();
        let begin = Instant::now();
        let p = split(&text, &counter, &ChunkConfig::default(), 20).unwrap();
        eprintln!(
            "{name}: {} tokens, {} passages; counter {counted:?}, counter + split {:?}",
            spans.len(),
            p.len(),
            begin.elapsed()
        );
    }
}

fn db_with_section(text: &str) -> (tempfile::TempDir, Database, i64, i64) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("spotcast.db")).unwrap();
    let (file, section) = db
        .write(|tx| {
            tx.execute("INSERT INTO folders (path, added_at) VALUES ('f', 0)", [])?;
            tx.execute(
                "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                 VALUES (1, 'a.txt', 'a.txt', 'text', 1, 1)",
                [],
            )?;
            tx.execute(
                "INSERT INTO sections (file_id, ord, start_line, page, heading, text) \
                 VALUES (1, 0, 10, 3, 'Intro', ?1)",
                [text],
            )?;
            Ok((1, tx.last_insert_rowid()))
        })
        .unwrap();
    (dir, db, file, section)
}

#[test]
fn passages_are_stored_read_and_replaced() {
    let text = "first line\nsecond line é\nthird line";
    let (_dir, db, file, section) = db_with_section(text);
    let second = text.find("second").unwrap();
    db.write(|tx| replace(tx, section, &[0..10, second..second + 14]))
        .unwrap();
    let conn = db.reader().unwrap();
    let list = for_section(&conn, section).unwrap();
    assert_eq!(list.len(), 2);
    let one = text_of(&conn, list[1].id).unwrap();
    assert_eq!(one.text, "second line é");
    assert_eq!(one.heading.as_deref(), Some("Intro"));
    assert_eq!((one.page, one.line, one.file_id), (Some(3), Some(11), file));

    db.write(|tx| {
        tx.execute(
            "INSERT INTO passage_vectors (passage_id, model, scale, vector) VALUES (?1, 'm', 1.0, x'00')",
            [list[0].id],
        )?;
        replace(tx, section, &[0..5])
    })
    .unwrap();
    let conn = db.reader().unwrap();
    assert_eq!(for_section(&conn, section).unwrap().len(), 1);
    let vectors: i64 = conn
        .query_row("SELECT count(*) FROM passage_vectors", [], |r| r.get(0))
        .unwrap();
    assert_eq!(vectors, 0, "replacing passages drops their vectors");
}

#[test]
fn a_stale_range_is_an_error() {
    let (_dir, db, _file, section) = db_with_section("héllo world");
    // 2 is inside the two-byte "é" (bytes 1..3); 99 is past the end.
    for r in [0..2, 3..99, 2..4] {
        let id = db
            .write(|tx| {
                tx.execute("DELETE FROM passages", [])?;
                tx.execute(
                    "INSERT INTO passages (section_id, ord, start_byte, end_byte) VALUES (?1, 0, ?2, ?3)",
                    (section, r.start as i64, r.end as i64),
                )?;
                Ok(tx.last_insert_rowid())
            })
            .unwrap();
        let result = text_of(&db.reader().unwrap(), id);
        assert!(result.is_err(), "{r:?}");
    }
    assert!(matches!(
        text_of(&db.reader().unwrap(), 9999),
        Err(Error::NotFound(_))
    ));
}

#[test]
fn deleting_sections_or_files_removes_passages_and_vectors() {
    let (_dir, db, _file, section) = db_with_section("some text here");
    let count = |db: &Database, table: &str| -> i64 {
        db.reader()
            .unwrap()
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    };
    let fill = |db: &Database| {
        db.write(|tx| {
            replace(tx, section, &[0..4, 5..9])?;
            tx.execute(
                "INSERT INTO passage_vectors (passage_id, model, scale, vector) SELECT id, 'm', 1.0, x'00' FROM passages",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    };
    fill(&db);
    assert_eq!(
        (count(&db, "passages"), count(&db, "passage_vectors")),
        (2, 2)
    );
    db.write(|tx| Ok(tx.execute("DELETE FROM sections", [])?))
        .unwrap();
    assert_eq!(
        (count(&db, "passages"), count(&db, "passage_vectors")),
        (0, 0)
    );

    let (_dir, db, _file, section) = db_with_section("some text here");
    fill_for(&db, section);
    db.write(|tx| Ok(tx.execute("DELETE FROM files", [])?))
        .unwrap();
    assert_eq!(
        (count(&db, "passages"), count(&db, "passage_vectors")),
        (0, 0)
    );
}

fn fill_for(db: &Database, section: i64) {
    db.write(|tx| {
        replace(tx, section, &[0..4])?;
        tx.execute(
            "INSERT INTO passage_vectors (passage_id, model, scale, vector) SELECT id, 'm', 1.0, x'00' FROM passages",
            [],
        )?;
        Ok(())
    })
    .unwrap();
}
