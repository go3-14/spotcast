use std::path::PathBuf;

use rusqlite::Connection;

use super::*;
use crate::db::Database;

fn filters_of(query: &str) -> Filters {
    parse(query).filters
}

fn path_of(parts: &[&str]) -> String {
    PathBuf::from_iter(parts).to_string_lossy().into_owned()
}

fn ext(e: &str) -> KindFilter {
    KindFilter::Extension(e.to_string())
}

fn words(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| p.to_string()).collect()
}

#[test]
fn a_query_with_filters_keeps_the_words_and_the_filters() {
    let parsed = parse("budget type:pdf in:Documents modified:week");
    assert_eq!(parsed.text, "budget");
    assert_eq!(parsed.filters.kinds, [KindFilter::Kind(FileKind::Pdf)]);
    assert_eq!(
        parsed.filters.folders,
        [FolderFilter::Within(words(&["Documents"]))]
    );
    assert_eq!(parsed.filters.modified, [Modified::LastDays(7)]);
}

#[test]
fn every_valid_form_parses() {
    let cases: &[(&str, KindFilter)] = &[
        ("type:pdf", KindFilter::Kind(FileKind::Pdf)),
        ("TYPE:PDF", KindFilter::Kind(FileKind::Pdf)),
        ("type:images", KindFilter::Kind(FileKind::Image)),
        ("type:image", KindFilter::Kind(FileKind::Image)),
        ("type:photo", KindFilter::Kind(FileKind::Image)),
        ("type:photos", KindFilter::Kind(FileKind::Image)),
        ("type:picture", KindFilter::Kind(FileKind::Image)),
        ("type:pictures", KindFilter::Kind(FileKind::Image)),
        ("type:docs", KindFilter::Kind(FileKind::Document)),
        ("type:doc", KindFilter::Kind(FileKind::Document)),
        ("type:documents", KindFilter::Kind(FileKind::Document)),
        ("type:spreadsheets", KindFilter::Kind(FileKind::Spreadsheet)),
        (
            "type:presentations",
            KindFilter::Kind(FileKind::Presentation),
        ),
        ("type:slides", KindFilter::Kind(FileKind::Presentation)),
        ("type:videos", KindFilter::Kind(FileKind::Video)),
        ("type:folders", KindFilter::Kind(FileKind::Folder)),
        ("type:archives", KindFilter::Kind(FileKind::Archive)),
        ("type:md", KindFilter::Kind(FileKind::Markdown)),
        ("type:markdown", KindFilter::Kind(FileKind::Markdown)),
        ("type:text", KindFilter::Kind(FileKind::Text)),
        ("type:code", KindFilter::Kind(FileKind::Code)),
        ("type:other", KindFilter::Kind(FileKind::Other)),
        ("type:png", ext("png")),
        ("type:PNG", ext("png")),
        ("type:rs", ext("rs")),
        ("type:heic", ext("heic")),
        ("is:image", KindFilter::Kind(FileKind::Image)),
        ("IS:Folder", KindFilter::Kind(FileKind::Folder)),
    ];
    for (query, expected) in cases {
        assert_eq!(
            filters_of(query).kinds,
            std::slice::from_ref(expected),
            "{query}"
        );
    }
}

#[test]
fn several_type_filters_are_kept_in_order() {
    let f = filters_of("type:pdf type:png");
    assert_eq!(f.kinds, [KindFilter::Kind(FileKind::Pdf), ext("png")]);
}

#[test]
fn folder_forms_parse() {
    let cases: Vec<(&str, FolderFilter)> = vec![
        ("in:Documents", FolderFilter::Within(words(&["Documents"]))),
        (
            "in:work/reports",
            FolderFilter::Within(words(&["work", "reports"])),
        ),
        ("in:work/", FolderFilter::Within(words(&["work"]))),
        (
            "in:\"My Documents\"",
            FolderFilter::Within(words(&["My Documents"])),
        ),
        ("in:/home/a", FolderFilter::From(words(&["home", "a"]))),
        ("in:~/Docs/x", FolderFilter::Home(words(&["Docs", "x"]))),
        ("in:~", FolderFilter::Within(words(&["~"]))),
    ];
    for (query, expected) in cases {
        assert_eq!(filters_of(query).folders, [expected], "{query}");
    }
}

#[test]
fn modified_forms_parse() {
    let cases: Vec<(&str, Modified)> = vec![
        ("modified:today", Modified::Today),
        ("modified:yesterday", Modified::Yesterday),
        ("modified:week", Modified::LastDays(7)),
        ("modified:month", Modified::LastDays(30)),
        ("modified:year", Modified::LastDays(365)),
        ("modified:3d", Modified::LastDays(3)),
        ("modified:2w", Modified::LastDays(14)),
        ("modified:6m", Modified::LastDays(180)),
        ("modified:1y", Modified::LastDays(365)),
        ("modified:WEEK", Modified::LastDays(7)),
        (
            "modified:2026",
            Modified::Period {
                first: "2026-01-01".into(),
                unit: Unit::Year,
            },
        ),
        (
            "modified:2026-12",
            Modified::Period {
                first: "2026-12-01".into(),
                unit: Unit::Month,
            },
        ),
        (
            "modified:2026-12-19",
            Modified::Period {
                first: "2026-12-19".into(),
                unit: Unit::Day,
            },
        ),
        (
            "modified:2024-02-29",
            Modified::Period {
                first: "2024-02-29".into(),
                unit: Unit::Day,
            },
        ),
    ];
    for (query, expected) in cases {
        assert_eq!(filters_of(query).modified, [expected], "{query}");
    }
}

/// Each of these is not a filter, so it stays in the text exactly as typed.
const PLAIN: &[&str] = &[
    "http://example.com",
    "foo:bar",
    "type:",
    "type:banana",
    "type:pd",
    "type:a/b",
    "type:p\"df\"",
    "is:big",
    "is:pdf",
    "is:",
    "modified:soon",
    "modified:0d",
    "modified:3x",
    "modified:3",
    "modified:99999999999999999999d",
    "modified:2026-02-30",
    "modified:2025-02-29",
    "modified:2026-13",
    "modified:2026-00-10",
    "modified:0000",
    "modified:26",
    "modified:2026-1-1",
    "modified:2026-12-19-01",
    "in:",
    "in:\"\"",
    "in:\"My Documents",
    "in:My\"Documents\"",
    "\"type:pdf\"",
    "\"a in:Documents\"",
    "ty\"pe:pdf",
    "\"type:pdf",
    "type:\"pdf",
    "type:pdf\"",
    "Type pdf",
];

#[test]
fn invalid_filters_stay_in_the_text_exactly_as_typed() {
    for query in PLAIN {
        let parsed = parse(query);
        assert_eq!(parsed.text, *query, "{query}");
        assert!(parsed.filters.is_empty(), "{query}");
    }
}

#[test]
fn a_query_with_no_valid_filter_is_returned_unchanged() {
    for query in ["", "   ", "  budget  ", "a  b\tc", "\"quoted words\""] {
        assert_eq!(parse(query).text, query);
    }
}

#[test]
fn valid_and_invalid_parts_mix() {
    let parsed = parse("http://x type:pdf  foo:bar  in:\"My Docs\"");
    assert_eq!(parsed.text, "http://x foo:bar");
    assert_eq!(parsed.filters.kinds, [KindFilter::Kind(FileKind::Pdf)]);
    assert_eq!(
        parsed.filters.folders,
        [FolderFilter::Within(words(&["My Docs"]))]
    );
}

#[test]
fn a_filter_inside_quotes_is_a_word_and_a_quoted_phrase_stays_whole() {
    let parsed = parse("\"budget plan\" type:pdf");
    assert_eq!(parsed.text, "\"budget plan\"");
    assert_eq!(parsed.filters.kinds.len(), 1);
}

#[test]
fn a_trailing_space_is_kept_so_the_last_word_is_not_a_prefix() {
    assert_eq!(parse("budget type:pdf ").text, "budget ");
    assert_eq!(parse("type:pdf budget").text, "budget");
    assert_eq!(parse("type:pdf").text, "");
}

/// Made-up strings from a small alphabet with the characters that matter here.
#[test]
fn any_input_parses_without_a_panic_and_plain_text_is_unchanged() {
    const ALPHABET: &[char] = &[
        'a',
        'p',
        'd',
        'f',
        'y',
        'T',
        ':',
        '"',
        ' ',
        '/',
        '\\',
        '~',
        'i',
        'n',
        'm',
        'o',
        'd',
        '0',
        '2',
        '6',
        '-',
        'é',
        '\u{0}',
        'Z',
        '\t',
        '.',
        '\u{1F600}',
    ];
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..20_000 {
        let len = (next() % 30) as usize;
        let query: String = (0..len)
            .map(|_| ALPHABET[(next() % ALPHABET.len() as u64) as usize])
            .collect();
        let parsed = parse(&query);
        if parsed.filters.is_empty() {
            assert_eq!(parsed.text, query);
        }
        assert!(parsed.text.len() <= query.len() + 1, "{query:?}");
    }
}

fn database() -> (tempfile::TempDir, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("spotcast.db")).unwrap();
    let conn = db.reader().unwrap();
    (dir, conn)
}

/// 2026-12-19 12:00:00 UTC.
const NOW: i64 = 1_797_681_600;

/// Local midnight at the start of `day` ("YYYY-MM-DD"), in Unix seconds, from SQLite.
fn local_midnight(conn: &Connection, day: &str) -> i64 {
    conn.query_row("SELECT unixepoch(?1 || ' 00:00:00', 'utc')", [day], |row| {
        row.get(0)
    })
    .unwrap()
}

fn prepared(conn: &Connection, query: &str, now: i64) -> Prepared {
    parse(query).filters.prepare(conn, None, now).unwrap()
}

fn ns(seconds: i64) -> i64 {
    seconds * NANOS_PER_SECOND
}

#[test]
fn a_day_is_one_local_day() {
    let (_dir, conn) = database();
    let p = prepared(&conn, "modified:2026-12-19", NOW);
    let start = local_midnight(&conn, "2026-12-19");
    let end = local_midnight(&conn, "2026-12-20");
    assert!(p.matches("/x/a.txt", FileKind::Text, ns(start)));
    assert!(p.matches("/x/a.txt", FileKind::Text, ns(end) - 1));
    assert!(!p.matches("/x/a.txt", FileKind::Text, ns(start) - 1));
    assert!(!p.matches("/x/a.txt", FileKind::Text, ns(end)));
}

#[test]
fn month_and_year_ends_are_right_including_29_february() {
    let (_dir, conn) = database();
    let feb = prepared(&conn, "modified:2024-02", NOW);
    let first = local_midnight(&conn, "2024-02-01");
    let next = local_midnight(&conn, "2024-03-01");
    assert!(feb.matches("a", FileKind::Text, ns(next) - 1));
    assert!(!feb.matches("a", FileKind::Text, ns(next)));
    assert!(!feb.matches("a", FileKind::Text, ns(first) - 1));

    let leap = prepared(&conn, "modified:2024-02-29", NOW);
    let leap_start = local_midnight(&conn, "2024-02-29");
    assert!(leap.matches("a", FileKind::Text, ns(leap_start)));
    assert!(!leap.matches("a", FileKind::Text, ns(leap_start) - 1));
    assert!(!leap.matches("a", FileKind::Text, ns(local_midnight(&conn, "2024-03-01"))));

    let year = prepared(&conn, "modified:2026", NOW);
    assert!(year.matches("a", FileKind::Text, ns(local_midnight(&conn, "2026-12-31"))));
    assert!(!year.matches("a", FileKind::Text, ns(local_midnight(&conn, "2027-01-01"))));
}

#[test]
fn today_and_yesterday_are_calendar_days_next_to_each_other() {
    let (_dir, conn) = database();
    let today = prepared(&conn, "modified:today", NOW);
    let yesterday = prepared(&conn, "modified:yesterday", NOW);
    let day_start: i64 = conn
        .query_row(
            "SELECT unixepoch(date(?1, 'unixepoch', 'localtime') || ' 00:00:00', 'utc')",
            [NOW],
            |row| row.get(0),
        )
        .unwrap();
    assert!(today.matches("a", FileKind::Text, ns(day_start)));
    assert!(!today.matches("a", FileKind::Text, ns(day_start) - 1));
    assert!(yesterday.matches("a", FileKind::Text, ns(day_start) - 1));
    assert!(!yesterday.matches("a", FileKind::Text, ns(day_start)));
    assert!(today.matches("a", FileKind::Text, ns(NOW)));
}

#[test]
fn counted_days_go_back_from_now() {
    let (_dir, conn) = database();
    let p = prepared(&conn, "modified:3d", NOW);
    let back = NOW - 3 * SECONDS_PER_DAY;
    assert!(p.matches("a", FileKind::Text, ns(back)));
    assert!(!p.matches("a", FileKind::Text, ns(back) - 1));
    assert!(p.matches("a", FileKind::Text, ns(NOW)));
}

#[test]
fn several_modified_filters_must_all_match() {
    let (_dir, conn) = database();
    let p = prepared(&conn, "modified:2026 modified:2026-12", NOW);
    assert!(p.matches("a", FileKind::Text, ns(local_midnight(&conn, "2026-12-19"))));
    assert!(!p.matches("a", FileKind::Text, ns(local_midnight(&conn, "2026-11-19"))));
    assert!(!p.matches("a", FileKind::Text, ns(local_midnight(&conn, "2025-12-19"))));
}

#[test]
fn kinds_and_extensions_match_as_typed() {
    let (_dir, conn) = database();
    let pdf = prepared(&conn, "type:pdf", NOW);
    assert!(pdf.matches("/x/a.pdf", FileKind::Pdf, 0));
    assert!(!pdf.matches("/x/a.txt", FileKind::Text, 0));

    let png = prepared(&conn, "type:png", NOW);
    assert!(png.matches("/x/Photo.PNG", FileKind::Image, 0));
    assert!(!png.matches("/x/Photo.jpg", FileKind::Image, 0));
    assert!(!png.matches("/x/.png", FileKind::Other, 0));

    let text = prepared(&conn, "type:text", NOW);
    assert!(text.matches("/x/notes.csv", FileKind::Text, 0));

    let either = prepared(&conn, "type:pdf type:png", NOW);
    assert!(either.matches("/x/a.pdf", FileKind::Pdf, 0));
    assert!(either.matches("/x/a.png", FileKind::Image, 0));
    assert!(!either.matches("/x/a.txt", FileKind::Text, 0));
}

#[test]
fn only_images_and_image_extensions_allow_photos() {
    let (_dir, conn) = database();
    let cases = [
        ("type:pdf", false),
        ("type:md", false),
        ("is:folder", false),
        ("type:png", true),
        ("is:image", true),
        ("type:photos", true),
        ("type:jpg", true),
        ("type:pdf type:png", true),
        ("in:Documents", true),
        ("modified:week", true),
    ];
    for (query, expected) in cases {
        assert_eq!(
            prepared(&conn, query, NOW).may_match_images(),
            expected,
            "{query}"
        );
    }
}

#[test]
fn a_folder_name_matches_any_folder_above_but_never_the_file_itself() {
    let (_dir, conn) = database();
    let p = prepared(&conn, "in:documents", NOW);
    let inside = path_of(&["root", "DOCS", "Documents", "a.txt"]);
    assert!(p.matches(&inside, FileKind::Text, 0));
    let named = path_of(&["root", "Documents"]);
    assert!(!p.matches(&named, FileKind::Folder, 0));
    let named_file = path_of(&["root", "Documents.txt"]);
    assert!(!p.matches(&named_file, FileKind::Text, 0));
}

#[test]
fn several_folder_names_must_appear_in_order_and_together() {
    let (_dir, conn) = database();
    let p = prepared(&conn, "in:work/reports", NOW);
    assert!(p.matches(
        &path_of(&["r", "work", "reports", "x.md"]),
        FileKind::Markdown,
        0
    ));
    assert!(p.matches(
        &path_of(&["r", "work", "reports", "sub", "x.md"]),
        FileKind::Markdown,
        0
    ));
    assert!(!p.matches(
        &path_of(&["r", "work", "x", "reports", "y.md"]),
        FileKind::Markdown,
        0
    ));
    assert!(!p.matches(
        &path_of(&["r", "reports", "work", "y.md"]),
        FileKind::Markdown,
        0
    ));
    assert!(!p.matches(
        &path_of(&["r", "work", "reports.md"]),
        FileKind::Markdown,
        0
    ));
}

#[test]
fn a_repeated_name_is_found_when_it_is_not_the_first_one() {
    let (_dir, conn) = database();
    let p = prepared(&conn, "in:a/a/b", NOW);
    assert!(p.matches(&path_of(&["a", "a", "a", "b", "f.txt"]), FileKind::Text, 0));
    assert!(!p.matches(&path_of(&["a", "b", "a", "f.txt"]), FileKind::Text, 0));
}

#[test]
fn a_folder_given_by_path_matches_everything_below_it_only() {
    let (dir, conn) = database();
    let base = dir.path().join("base");
    let filter = format!("in:\"{}\"", base.display());
    let p = prepared(&conn, &filter, NOW);
    assert!(p.matches(
        &base.join("sub").join("a.txt").to_string_lossy(),
        FileKind::Text,
        0
    ));
    assert!(p.matches(&base.join("a.txt").to_string_lossy(), FileKind::Text, 0));
    let sibling = dir.path().join("base2").join("a.txt");
    assert!(!p.matches(&sibling.to_string_lossy(), FileKind::Text, 0));
    let parent = dir.path().join("a.txt");
    assert!(!p.matches(&parent.to_string_lossy(), FileKind::Text, 0));
}

#[test]
fn home_folder_filters_use_the_home_given_to_prepare() {
    let (dir, conn) = database();
    let home = dir.path().join("home");
    let filters = parse("in:~/Docs").filters;
    let p = filters.prepare(&conn, Some(&home), NOW).unwrap();
    assert!(p.matches(
        &home.join("Docs").join("a.txt").to_string_lossy(),
        FileKind::Text,
        0
    ));
    assert!(!p.matches(
        &home.join("Other").join("a.txt").to_string_lossy(),
        FileKind::Text,
        0
    ));

    let none = filters.prepare(&conn, None, NOW).unwrap();
    assert!(!none.matches(
        &home.join("Docs").join("a.txt").to_string_lossy(),
        FileKind::Text,
        0
    ));
    assert!(!none.may_match_images());
}

#[test]
fn an_empty_filter_set_matches_everything() {
    let (_dir, conn) = database();
    let p = Filters::default().prepare(&conn, None, NOW).unwrap();
    assert!(p.matches("/x/a", FileKind::Other, i64::MIN));
    assert!(p.may_match_images());
}
