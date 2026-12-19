//! Keyword search over sections written straight into the database.

use spotcast_core::keywords::{KeywordHit, search};
use spotcast_core::{Database, Error};

struct Index {
    _dir: tempfile::TempDir,
    db: Database,
}

fn index() -> Index {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("spotcast.db")).unwrap();
    db.write(|tx| {
        tx.execute("INSERT INTO folders (path, added_at) VALUES ('/f', 0)", [])?;
        Ok(())
    })
    .unwrap();
    Index { _dir: dir, db }
}

impl Index {
    /// Adds a file with (start line, text) sections, in order.
    fn add(&self, name: &str, sections: &[(i64, &str)]) {
        self.db
            .write(|tx| {
                tx.execute(
                    "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                     VALUES (1, ?1, ?2, 'text', 1, 1)",
                    (format!("/f/{name}"), name),
                )?;
                let id = tx.last_insert_rowid();
                for (ord, (line, text)) in sections.iter().enumerate() {
                    tx.execute(
                        "INSERT INTO sections (file_id, ord, start_line, text) VALUES (?1, ?2, ?3, ?4)",
                        (id, ord as i64, line, text),
                    )?;
                }
                Ok(())
            })
            .unwrap();
    }

    fn find(&self, query: &str) -> Vec<KeywordHit> {
        self.find_limit(query, 100)
    }

    fn find_limit(&self, query: &str, limit: usize) -> Vec<KeywordHit> {
        let conn = self.db.reader().unwrap();
        search(&conn, query, limit, None).unwrap()
    }

    fn names(&self, query: &str) -> Vec<String> {
        self.find(query).into_iter().map(|h| h.file.name).collect()
    }
}

fn assert_names(index: &Index, query: &str, expected: &[&str]) {
    let mut names = index.names(query);
    names.sort();
    let mut want: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    want.sort();
    assert_eq!(names, want, "query {query:?}");
}

#[test]
fn every_word_must_be_in_the_same_section() {
    let ix = index();
    ix.add("both.txt", &[(1, "alpha is here\nbeta is there")]);
    ix.add("split.txt", &[(1, "alpha only"), (5, "beta only")]);
    assert_names(&ix, "alpha beta", &["both.txt"]);
}

#[test]
fn last_word_matches_as_a_prefix() {
    let ix = index();
    ix.add("report.txt", &[(1, "the report is final")]);
    assert_names(&ix, "rep", &["report.txt"]);
    assert_names(&ix, "report fin", &["report.txt"]);
    assert_names(&ix, "re", &["report.txt"]);
    assert_names(&ix, "report fi", &["report.txt"]);
}

#[test]
fn no_prefix_after_a_trailing_space_or_for_one_letter() {
    let ix = index();
    ix.add("report.txt", &[(1, "the report is final")]);
    assert_names(&ix, "report fi ", &[]);
    assert_names(&ix, "r", &[]);
    assert_names(&ix, "report-", &["report.txt"]);
}

#[test]
fn diacritics_are_ignored() {
    let ix = index();
    ix.add("cv.txt", &[(1, "Mon résumé à jour")]);
    assert_names(&ix, "resume", &["cv.txt"]);
    assert_names(&ix, "RÉSUMÉ", &["cv.txt"]);
}

#[test]
fn snake_case_and_codes_match_their_parts() {
    let ix = index();
    ix.add("code.txt", &[(1, "call snake_case now")]);
    ix.add("words.txt", &[(1, "snake case")]);
    ix.add("ticket.txt", &[(1, "see AB-1234 ok")]);
    ix.add("other.txt", &[(1, "unrelated")]);
    assert_names(&ix, "snake_case", &["code.txt", "words.txt"]);
    assert_names(&ix, "AB-1234 ", &["ticket.txt"]);
    assert_names(&ix, "ab 1234 ", &["ticket.txt"]);
}

#[test]
fn quoted_phrases_must_match_literally() {
    let ix = index();
    ix.add("exact.txt", &[(1, "foo bar baz")]);
    ix.add("case.txt", &[(1, "FOO   BAR")]);
    ix.add("line.txt", &[(1, "x\nfoo\nbar y")]);
    ix.add("dash.txt", &[(1, "foo-bar")]);
    ix.add("comma.txt", &[(1, "foo, bar")]);
    ix.add("glued.txt", &[(1, "foobar barfoo")]);
    assert_names(&ix, "\"foo bar\"", &["exact.txt", "case.txt", "line.txt"]);
    assert_names(&ix, "\"foo bar", &["exact.txt", "case.txt", "line.txt"]);
}

#[test]
fn a_phrase_reports_the_line_where_it_starts() {
    let ix = index();
    ix.add("line.txt", &[(1, "x\nfoo\nbar y")]);
    let hit = &ix.find("\"foo bar\"")[0];
    assert_eq!(hit.line, Some(2));
    // The phrase starts on the line "foo", so only that line is shown.
    assert_eq!(hit.snippet, "foo");
}

#[test]
fn phrases_match_whole_words_only() {
    let ix = index();
    ix.add("word.txt", &[(1, "the art of it")]);
    ix.add("inside.txt", &[(1, "a start only")]);
    assert_names(&ix, "\"art\"", &["word.txt"]);
}

#[test]
fn phrase_check_ignores_diacritics_in_the_quotes() {
    let ix = index();
    ix.add("cv.txt", &[(1, "résumé")]);
    // The search finds the word, but the literal phrase is not "resume".
    assert_names(&ix, "\"resume\"", &[]);
    assert_names(&ix, "\"résumé\"", &["cv.txt"]);
}

#[test]
fn operators_are_plain_text_and_never_errors() {
    let ix = index();
    ix.add("ops.txt", &[(1, "NOT here and AND there, NEAR me OR you")]);
    let queries = [
        "AND",
        "OR NOT",
        "NEAR(a b)",
        "NOT here",
        "*",
        "^x",
        "a:b",
        "(",
        ")",
        "+",
        "-",
        "{x}",
        "'",
        "\"",
        "NEAR/2 here",
        "here*",
        "title:here",
        "\"\"\"",
        "a OR",
        "- -",
    ];
    for query in queries {
        let conn = ix.db.reader().unwrap();
        search(&conn, query, 10, None).unwrap_or_else(|e| panic!("query {query:?}: {e}"));
    }
    assert_names(&ix, "NOT here", &["ops.txt"]);
}

#[test]
fn a_file_gives_one_hit_for_its_best_section() {
    let ix = index();
    ix.add(
        "many.txt",
        &[(1, "target one"), (10, "target two"), (20, "target three")],
    );
    ix.add("single.txt", &[(1, "target")]);
    let hits = ix.find("target");
    assert_eq!(hits.len(), 2);
    assert!(hits.iter().all(|h| h.score > 0.0));
    assert!(hits.iter().all(|h| h.page.is_none() && h.heading.is_none()));
}

#[test]
fn line_numbers_count_across_sections() {
    let ix = index();
    ix.add(
        "two.txt",
        &[
            (1, "intro\nnothing here"),
            (3, "more text\nthe target word"),
        ],
    );
    let hit = &ix.find("target")[0];
    assert_eq!(hit.line, Some(4));
    assert_eq!(hit.snippet, "the target word");
    assert_eq!(&hit.snippet[hit.matched[0].clone()], "target");
}

#[test]
fn snippets_have_valid_ranges_with_emoji_and_accents() {
    let ix = index();
    ix.add("emoji.txt", &[(1, "🙂 café 🙂 résumé target here")]);
    let hit = &ix.find("target")[0];
    for range in &hit.matched {
        assert!(hit.snippet.is_char_boundary(range.start));
        assert!(hit.snippet.is_char_boundary(range.end));
        assert_eq!(&hit.snippet[range.clone()], "target");
    }
    let hit = &ix.find("resume")[0];
    assert_eq!(&hit.snippet[hit.matched[0].clone()], "résumé");
}

#[test]
fn long_lines_are_cut_with_valid_ranges() {
    let ix = index();
    let text = format!("{} target {}", "é".repeat(300), "😀".repeat(200));
    ix.add("long.txt", &[(1, text.as_str())]);
    let hit = &ix.find("target")[0];
    assert!(hit.snippet.starts_with('\u{2026}'));
    assert!(hit.snippet.ends_with('\u{2026}'));
    assert!(hit.snippet.chars().count() <= 162);
    assert_eq!(&hit.snippet[hit.matched[0].clone()], "target");
}

#[test]
fn empty_and_odd_queries_give_no_error() {
    let ix = index();
    ix.add("a.txt", &[(1, "some text")]);
    for query in ["", "   ", "\"\"", "--", "\"", "!!!", "a", "\u{0}", "\n\t"] {
        let _ = ix.find(query);
    }
    assert!(ix.find("   ").is_empty());
    let long = "x".repeat(600);
    assert!(ix.find(&long).is_empty());
    assert!(ix.find("").is_empty());
}

#[test]
fn ties_are_ordered_by_path() {
    let ix = index();
    ix.add("b.txt", &[(1, "same words here")]);
    ix.add("a.txt", &[(1, "same words here")]);
    assert_eq!(ix.names("same"), ["a.txt", "b.txt"]);
}

#[test]
fn limit_is_respected() {
    let ix = index();
    for i in 0..5 {
        ix.add(&format!("f{i}.txt"), &[(1, "shared word")]);
    }
    assert_eq!(ix.find_limit("shared", 2).len(), 2);
    assert!(ix.find_limit("shared", 0).is_empty());
}

#[test]
fn later_files_are_found_when_earlier_ones_fail_the_phrase() {
    let ix = index();
    for i in 0..300 {
        ix.add(&format!("a{i:03}.txt"), &[(1, "foo-bar")]);
    }
    ix.add("z.txt", &[(1, "foo bar")]);
    assert_names(&ix, "\"foo bar\"", &["z.txt"]);
}

#[test]
fn search_gives_up_after_a_thousand_candidates() {
    let ix = index();
    for i in 0..1100 {
        ix.add(&format!("a{i:04}.txt"), &[(1, "foo-bar")]);
    }
    ix.add("z.txt", &[(1, "foo bar")]);
    assert!(ix.find("\"foo bar\"").is_empty());
}

#[test]
fn an_interrupted_search_is_cancelled() {
    let ix = index();
    ix.add("a.txt", &[(1, "some words")]);
    let conn = ix.db.reader().unwrap();
    // SQLite stops new statements only while another one is running, so keep one
    // half-read statement open, then interrupt. This makes the test deterministic.
    let mut stmt = conn.prepare("SELECT id FROM sections").unwrap();
    let mut rows = stmt.query([]).unwrap();
    rows.next().unwrap();
    conn.get_interrupt_handle().interrupt();
    let result = search(&conn, "words", 10, None);
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
}

#[test]
fn generated_queries_never_fail() {
    let ix = index();
    ix.add(
        "a.txt",
        &[(
            1,
            "NOT and OR text, snake_case AB-1234 café 🙂\nsecond line",
        )],
    );
    ix.add(
        "b.txt",
        &[(
            1,
            "plain words (with) brackets: and {braces} + 'quotes' *star^",
        )],
    );
    let pieces = [
        "A",
        "N",
        "D",
        "O",
        "R",
        "NEAR",
        "NOT",
        "AND",
        "*",
        "^",
        ":",
        "(",
        ")",
        "+",
        "-",
        "{",
        "}",
        "'",
        "\"",
        " ",
        "  ",
        "a",
        "b",
        "é",
        "1",
        "_",
        ".",
        "\u{0}",
        "🙂",
        "\n",
        "text",
        "word",
        "snake_case",
        "AB-1234",
        "\"",
        "\\",
        "/",
        "%",
        "?",
    ];
    // A small deterministic generator, so the same queries run every time.
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = move |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
    let conn = ix.db.reader().unwrap();
    for _ in 0..3000 {
        let len = next(12);
        let query: String = (0..len).map(|_| pieces[next(pieces.len())]).collect();
        search(&conn, &query, 10, None).unwrap_or_else(|e| panic!("query {query:?}: {e}"));
    }
}

/// A filter is applied before the limit, and the cap on ranked sections counts only the
/// sections that pass. 1,500 better matches fail the filter, 3 weaker ones pass it.
#[test]
fn a_filter_is_applied_before_the_limit_and_the_cap() {
    let index = index();
    for i in 0..1_500 {
        index.add(&format!("log{i}.log"), &[(1, "budget budget notes")]);
    }
    let filler = "word ".repeat(200);
    index
        .db
        .write(|tx| {
            for j in 0..3 {
                tx.execute(
                    "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                     VALUES (1, ?1, ?2, 'pdf', 1, 1)",
                    (format!("/f/plan{j}.pdf"), format!("plan{j}.pdf")),
                )?;
                let id = tx.last_insert_rowid();
                let text = format!("budget {filler}");
                tx.execute(
                    "INSERT INTO sections (file_id, ord, start_line, text) VALUES (?1, 0, 1, ?2)",
                    (id, text),
                )?;
            }
            Ok(())
        })
        .unwrap();
    let conn = index.db.reader().unwrap();
    let pdf = spotcast_core::filters::parse("type:pdf")
        .filters
        .prepare(&conn, None, 0)
        .unwrap();
    let found = search(&conn, "budget", 5, Some(&pdf)).unwrap();
    let mut names: Vec<&str> = found.iter().map(|h| h.file.name.as_str()).collect();
    names.sort();
    assert_eq!(names, ["plan0.pdf", "plan1.pdf", "plan2.pdf"]);
    assert_eq!(search(&conn, "budget", 5, None).unwrap().len(), 5);
}
