use super::*;
use crate::files::FileEntry;

/// Deterministic generator, so failures can be reproduced.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

fn entry_file(id: i64, path: &str, mtime_ns: i64) -> FileEntry {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path).to_string();
    FileEntry {
        id,
        folder_id: 1,
        parent_id: None,
        path: path.to_string(),
        kind: FileKind::from_name(&name),
        name,
        size: 1,
        mtime_ns,
    }
}

fn index_of(paths: &[&str]) -> NameIndex {
    let index = NameIndex::new();
    let changes: Vec<FileChange> = paths
        .iter()
        .enumerate()
        .map(|(i, p)| FileChange::Upserted(entry_file(i as i64 + 1, p, 0)))
        .collect();
    index.apply(&changes);
    index
}

fn search(index: &NameIndex, query: &str) -> Vec<NameHit> {
    index.search(query, 1000, None, &|| false)
}

fn names(hits: &[NameHit]) -> Vec<&str> {
    hits.iter().map(|h| h.name.as_str()).collect()
}

fn tier_of(index: &NameIndex, query: &str, name: &str) -> Option<NameTier> {
    search(index, query)
        .iter()
        .find(|h| h.name == name)
        .map(|h| h.tier)
}

/// The text each matched range covers in the name.
fn matched_text(hit: &NameHit) -> Vec<&str> {
    hit.matched.iter().map(|r| &hit.name[r.clone()]).collect()
}

fn assert_ranges_valid(hit: &NameHit) {
    let mut last_end = 0;
    for r in &hit.matched {
        assert!(r.start < r.end, "empty range in {hit:?}");
        assert!(r.start >= last_end, "unsorted or overlapping in {hit:?}");
        assert!(r.end <= hit.name.len(), "range past end in {hit:?}");
        assert!(hit.name.is_char_boundary(r.start), "{hit:?}");
        assert!(hit.name.is_char_boundary(r.end), "{hit:?}");
        last_end = r.end;
    }
}

#[test]
fn each_tier_matches_its_rule() {
    let index = index_of(&[
        "/d/budget.xlsx",
        "/d/budget_plan.txt",
        "/d/my_budget.txt",
        "/d/rebudgeting.txt",
    ]);
    assert_eq!(
        tier_of(&index, "budget", "budget.xlsx"),
        Some(NameTier::Exact)
    );
    assert_eq!(
        tier_of(&index, "budget", "budget_plan.txt"),
        Some(NameTier::Prefix)
    );
    assert_eq!(
        tier_of(&index, "budget", "my_budget.txt"),
        Some(NameTier::WordPrefix)
    );
    assert_eq!(
        tier_of(&index, "budget", "rebudgeting.txt"),
        Some(NameTier::Contains)
    );
}

#[test]
fn tiers_come_in_order() {
    let index = index_of(&[
        "/d/rebudgeting.txt",
        "/d/my_budget.txt",
        "/d/budget_plan.txt",
        "/d/budget.xlsx",
    ]);
    let found = search(&index, "budget");
    assert_eq!(
        names(&found),
        [
            "budget.xlsx",
            "budget_plan.txt",
            "my_budget.txt",
            "rebudgeting.txt"
        ]
    );
}

#[test]
fn exact_matches_the_name_without_extension() {
    let index = index_of(&["/d/notes.md", "/d/notes.md.bak"]);
    assert_eq!(tier_of(&index, "notes", "notes.md"), Some(NameTier::Exact));
    assert_eq!(
        tier_of(&index, "notes.md", "notes.md"),
        Some(NameTier::Exact)
    );
    // "notes.md" is the stem of "notes.md.bak", so it is exact too.
    assert_eq!(
        tier_of(&index, "notes.md", "notes.md.bak"),
        Some(NameTier::Exact)
    );
}

#[test]
fn ties_break_by_shorter_name_then_newer_then_path() {
    let index = NameIndex::new();
    index.apply(&[
        FileChange::Upserted(entry_file(1, "/a/budget.txt.bak", 5)),
        FileChange::Upserted(entry_file(2, "/a/budget.txt", 1)),
        FileChange::Upserted(entry_file(3, "/z/budget.txt", 9)),
        FileChange::Upserted(entry_file(4, "/y/budget.txt", 9)),
    ]);
    let found = search(&index, "budget.txt");
    // Exact ties on score. Shorter name first, then newer, then path.
    let paths: Vec<&str> = found.iter().map(|h| h.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "/y/budget.txt",
            "/z/budget.txt",
            "/a/budget.txt",
            "/a/budget.txt.bak"
        ]
    );
}

#[test]
fn diacritics_fold_both_ways() {
    let index = index_of(&["/d/Résumé.pdf", "/d/cv_resume.docx"]);
    let found = search(&index, "resume");
    assert_eq!(names(&found), ["Résumé.pdf", "cv_resume.docx"]);
    assert_eq!(found[0].tier, NameTier::Exact);
    assert_eq!(matched_text(&found[0]), ["Résumé"]);
    let upper = search(&index, "RÉSUMÉ");
    assert_eq!(upper[0].name, "Résumé.pdf");
    assert_ranges_valid(&found[0]);
}

#[test]
fn multi_byte_names_give_byte_ranges_on_the_original() {
    let index = index_of(&[
        "/d/日本語 notes.txt",
        "/d/Straße plan.md",
        "/d/😀 smile.png",
    ]);
    let notes = search(&index, "notes");
    assert_eq!(notes[0].tier, NameTier::WordPrefix);
    assert_eq!(matched_text(&notes[0]), ["notes"]);
    let plan = search(&index, "plan");
    assert_eq!(matched_text(&plan[0]), ["plan"]);
    let smile = search(&index, "smile");
    assert_eq!(matched_text(&smile[0]), ["smile"]);
    for hit in notes.iter().chain(&plan).chain(&smile) {
        assert_ranges_valid(hit);
    }
}

#[test]
fn camel_case_and_digits_start_words() {
    let index = index_of(&[
        "/d/monthlyBudgetReport.xlsx",
        "/d/IMG2024.jpg",
        "/d/scan_v2final.pdf",
    ]);
    let report = search(&index, "budget report");
    assert_eq!(report[0].tier, NameTier::WordPrefix);
    // Adjacent ranges are merged.
    assert_eq!(matched_text(&report[0]), ["BudgetReport"]);
    assert_eq!(
        tier_of(&index, "2024", "IMG2024.jpg"),
        Some(NameTier::WordPrefix)
    );
    assert_eq!(
        tier_of(&index, "img 2024", "IMG2024.jpg"),
        Some(NameTier::WordPrefix)
    );
    assert_eq!(
        tier_of(&index, "img2024", "IMG2024.jpg"),
        Some(NameTier::Exact)
    );
    assert_eq!(
        tier_of(&index, "v2", "scan_v2final.pdf"),
        Some(NameTier::WordPrefix)
    );
}

#[test]
fn multi_word_queries_need_every_word() {
    let index = index_of(&["/d/budget final.docx", "/d/final.docx"]);
    let found = search(&index, "final budget");
    assert_eq!(names(&found), ["budget final.docx"]);
    assert_eq!(found[0].tier, NameTier::WordPrefix);
}

#[test]
fn path_words_match_folders_when_the_name_has_one() {
    let index = index_of(&["/home/u/2024/budget.xlsx", "/home/u/2023/budget.xlsx"]);
    let found = search(&index, "budget 2024");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].path, "/home/u/2024/budget.xlsx");
    assert_eq!(found[0].tier, NameTier::Path);
    // A single word that only appears in a folder does not match.
    assert!(search(&index, "2024").is_empty());
}

#[test]
fn slash_queries_match_the_path_directly() {
    let index = index_of(&["/home/u/2024/budget.xlsx"]);
    let found = search(&index, "2024/budget");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].tier, NameTier::Path);
}

#[test]
fn spelling_finds_swaps_and_wrong_first_letters() {
    let index = index_of(&["/d/receive.txt", "/d/budget.xlsx", "/d/quarterly.txt"]);
    assert_eq!(
        tier_of(&index, "recieve", "receive.txt"),
        Some(NameTier::Spelling)
    );
    assert_eq!(
        tier_of(&index, "budegt", "budget.xlsx"),
        Some(NameTier::Spelling)
    );
    assert_eq!(
        tier_of(&index, "xeceive", "receive.txt"),
        Some(NameTier::Spelling)
    );
    assert_eq!(
        tier_of(&index, "xuarterly", "quarterly.txt"),
        Some(NameTier::Spelling)
    );
    assert_eq!(
        tier_of(&index, "bugdet", "budget.xlsx"),
        Some(NameTier::Spelling)
    );
}

#[test]
fn spelling_matched_range_covers_the_word() {
    let index = index_of(&["/d/receive.txt"]);
    let found = search(&index, "recieve");
    assert_eq!(matched_text(&found[0]), ["receive"]);
}

#[test]
fn short_and_multi_word_queries_get_no_spelling() {
    let index = index_of(&["/d/receive.txt", "/d/budget.xlsx"]);
    // Three characters: no spelling tier at all.
    assert!(
        search(&index, "rcv")
            .iter()
            .all(|h| h.tier != NameTier::Spelling)
    );
    // Four characters, two edits from "rece", the start of "receive".
    assert!(search(&index, "rxcv").is_empty());
    // Two words: spelling is for single words only.
    assert!(
        search(&index, "budegt xlsx")
            .iter()
            .all(|h| h.tier != NameTier::Spelling)
    );
}

#[test]
fn spelling_only_runs_when_better_tiers_are_short() {
    let index = index_of(&["/d/budget.xlsx", "/d/budegt.txt"]);
    let one = index.search("budget", 1, None, &|| false);
    assert_eq!(names(&one), ["budget.xlsx"]);
    let two = index.search("budget", 2, None, &|| false);
    assert_eq!(names(&two), ["budget.xlsx", "budegt.txt"]);
    assert_eq!(two[1].tier, NameTier::Spelling);
}

#[test]
fn nonsense_queries_find_nothing() {
    let index = index_of(&["/d/budget.xlsx", "/d/receive.txt", "/d/IMG2024.jpg"]);
    assert!(search(&index, "zqxjkvwpq").is_empty());
    assert!(search(&index, "qwrtpsdfgh").is_empty());
}

#[test]
fn fuzzy_matches_scattered_letters_in_a_short_name() {
    let index = index_of(&["/d/resume_final.pdf"]);
    let found = search(&index, "rsmfnl");
    assert_eq!(found.first().map(|h| h.tier), Some(NameTier::Fuzzy));
    assert_eq!(found[0].matched.len(), 6);
    assert_ranges_valid(&found[0]);
}

#[test]
fn fuzzy_rejects_letters_spread_over_a_long_name() {
    // Ten filler characters between the letters: each gap is too long.
    let filler = "x".repeat(10);
    let spread = format!("a{filler}b{filler}c{filler}d{filler}e.txt");
    let index = index_of(&[spread.as_str()]);
    assert!(search(&index, "abcde").is_empty());
    // The same letters close together still match.
    let index = index_of(&["/d/a1b2c3d4e5.txt"]);
    assert_eq!(
        tier_of(&index, "abcde", "a1b2c3d4e5.txt"),
        Some(NameTier::Fuzzy)
    );
}

#[test]
fn empty_and_odd_queries_return_nothing_and_do_not_panic() {
    let index = index_of(&["/d/budget.xlsx", "/d/IMG2024.jpg", "/d/😀 emoji.txt"]);
    for query in [
        "",
        "   ",
        "\t\n",
        "\u{7}\u{0}",
        ".*+?[](){}|^$\\",
        "😀",
        "a\u{301}",
    ] {
        let found = search(&index, query);
        for hit in &found {
            assert_ranges_valid(hit);
        }
    }
    assert!(search(&index, "   ").is_empty());
    let long = "a".repeat(1000);
    assert!(search(&index, &long).is_empty());
}

#[test]
fn zero_limit_and_cancellation_give_empty_results() {
    let index = index_of(&["/d/budget.xlsx"]);
    assert!(index.search("budget", 0, None, &|| false).is_empty());
    assert!(index.search("budget", 10, None, &|| true).is_empty());
}

#[test]
fn random_queries_and_names_keep_ranges_valid() {
    let alphabet: Vec<char> = "abcdeAZ09_.- éÉßЖ日😀\u{301}".chars().collect();
    let mut rng = Lcg(7);
    let mut paths = Vec::new();
    for i in 0..400 {
        let len = 1 + rng.below(20);
        let name: String = (0..len)
            .map(|_| alphabet[rng.below(alphabet.len())])
            .collect();
        paths.push(format!("/root/dir{}/{}", i % 7, name));
    }
    let path_refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    let index = index_of(&path_refs);
    for _ in 0..300 {
        let len = rng.below(12);
        let query: String = (0..len)
            .map(|_| alphabet[rng.below(alphabet.len())])
            .collect();
        for hit in search(&index, &query) {
            assert_ranges_valid(&hit);
        }
    }
}

#[test]
fn threaded_and_single_threaded_searches_agree() {
    let mut rng = Lcg(42);
    let words = [
        "budget", "report", "IMG", "2024", "receive", "notes", "résumé", "main",
    ];
    let index = NameIndex::new();
    let changes: Vec<FileChange> = (0..12_000)
        .map(|i| {
            let name = format!(
                "{}{}_{}.{}",
                rng.pick(&words),
                rng.below(50),
                rng.pick(&words),
                rng.pick(&["txt", "pdf", "md"])
            );
            let path = format!("/root/{}/{}", rng.pick(&words), name);
            FileChange::Upserted(entry_file(i, &path, rng.below(1000) as i64))
        })
        .collect();
    index.apply(&changes);
    for query in [
        "budget",
        "budgte 2024",
        "recieve",
        "report1",
        "zzzzqq",
        "notes_main",
    ] {
        let single = index.search_with_threads(query, 50, None, &|| false, 1);
        let multi = index.search_with_threads(query, 50, None, &|| false, 8);
        assert_eq!(single, multi, "{query}");
    }
}

#[test]
fn sink_adds_renames_and_removes() {
    let index = index_of(&["/d/old_name.txt"]);
    assert_eq!(index.len(), 1);
    assert!(!index.is_empty());

    index.apply(&[FileChange::Upserted(entry_file(1, "/d/new_name.txt", 0))]);
    assert_eq!(index.len(), 1);
    assert!(search(&index, "old_name").is_empty());
    assert_eq!(names(&search(&index, "new_name")), ["new_name.txt"]);

    index.apply(&[FileChange::Removed(1)]);
    assert!(index.is_empty());
    assert!(search(&index, "new_name").is_empty());
}

#[test]
fn sink_ignores_unknown_and_repeated_removals() {
    let index = index_of(&["/d/a.txt", "/d/b.txt"]);
    index.apply(&[
        FileChange::Removed(99),
        FileChange::Removed(1),
        FileChange::Removed(1),
    ]);
    assert_eq!(index.len(), 1);
    assert_eq!(names(&search(&index, "b.txt")), ["b.txt"]);
}

#[test]
fn sink_matches_a_simple_model_over_random_changes() {
    let mut rng = Lcg(2024);
    let index = NameIndex::new();
    let mut model: HashMap<i64, String> = HashMap::new();
    for step in 0..600 {
        let id = rng.below(60) as i64;
        if rng.below(3) == 0 {
            index.apply(&[FileChange::Removed(id)]);
            model.remove(&id);
        } else {
            // Unique names, so each id can be found by its own name.
            let name = format!("file{id}x{}.txt", step % 5);
            index.apply(&[FileChange::Upserted(entry_file(
                id,
                &format!("/m/{name}"),
                0,
            ))]);
            model.insert(id, name);
        }
        assert_eq!(index.len(), model.len(), "step {step}");
    }
    for id in 0..60 {
        let found = search(&index, &format!("file{id}x"));
        match model.get(&id) {
            Some(name) => {
                let hit = found.iter().find(|h| h.id == id);
                assert_eq!(hit.map(|h| h.name.as_str()), Some(name.as_str()), "id {id}");
            }
            None => assert!(found.iter().all(|h| h.id != id), "removed id {id} found"),
        }
    }
}

const WORDS: [&str; 42] = [
    "budget",
    "report",
    "notes",
    "meeting",
    "invoice",
    "photo",
    "holiday",
    "resume",
    "draft",
    "final",
    "project",
    "summary",
    "design",
    "receipt",
    "contract",
    "plan",
    "minutes",
    "agenda",
    "roadmap",
    "backup",
    "config",
    "main",
    "utils",
    "test",
    "data",
    "export",
    "archive",
    "logo",
    "slides",
    "budgets",
    "quarterly",
    "vacation",
    "invoices",
    "scan",
    "screenshot",
    "todo",
    "homework",
    "recipe",
    "travel",
    "music",
    "sketch",
    "analysis",
];
const EXTS: [&str; 8] = ["txt", "pdf", "docx", "xlsx", "md", "rs", "jpg", "png"];

/// Realistic names and deep paths, generated from a fixed seed.
fn realistic_paths(count: usize, seed: u64) -> Vec<String> {
    let mut rng = Lcg(seed);
    let mut paths = Vec::with_capacity(count);
    for i in 0..count {
        let a = rng.pick(&WORDS);
        let b = rng.pick(&WORDS);
        let ext = rng.pick(&EXTS);
        let name = match rng.below(5) {
            0 => format!(
                "{a}_{b}_{}-{:02}-{:02}.{ext}",
                2015 + rng.below(12),
                1 + rng.below(12),
                1 + rng.below(28)
            ),
            1 => format!("{}{}{}.{ext}", capitalise(a), capitalise(b), rng.below(999)),
            2 => format!("{a}_{b}_v{}.{ext}", rng.below(20)),
            3 => format!("IMG_{:08}.jpg", 20_000_000 + rng.below(9_000_000)),
            _ => format!("{}-{}-{i}.{ext}", a, b),
        };
        let depth = 2 + rng.below(6);
        let mut path = String::from("/home/user/Work");
        for _ in 0..depth {
            path.push('/');
            path.push_str(rng.pick(&WORDS));
        }
        path.push('/');
        path.push_str(&name);
        paths.push(path);
    }
    paths
}

fn capitalise(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn bulk_index(paths: &[String]) -> NameIndex {
    let index = NameIndex::new();
    let changes: Vec<FileChange> = paths
        .iter()
        .enumerate()
        .map(|(i, p)| FileChange::Upserted(entry_file(i as i64, p, i as i64)))
        .collect();
    index.apply(&changes);
    index
}

/// Rough heap and struct bytes per entry, without the id map.
fn bytes_per_entry(index: &NameIndex) -> f64 {
    let inner = index.read();
    let total: usize = inner
        .entries
        .iter()
        .map(|e| {
            std::mem::size_of_val(e)
                + e.path.capacity()
                + e.name.capacity()
                + e.folded.capacity()
                + e.dirs.capacity()
                + e.word_starts.len() * std::mem::size_of::<usize>()
        })
        .sum();
    total as f64 / inner.entries.len().max(1) as f64
}

#[test]
#[ignore = "timing run; use --release --ignored --nocapture"]
fn bench_100k_names() {
    let paths = realistic_paths(100_000, 11);
    let index = bulk_index(&paths);
    println!(
        "entries {} bytes per entry (estimate) {:.0}",
        index.len(),
        bytes_per_entry(&index)
    );
    let common = [
        "budget",
        "report 2024",
        "notes",
        "IMG_2024",
        "photo jpg",
        "resume",
        "main rs",
        "budget 2021",
        "final plan",
        "invoice",
    ];
    let fuzzy = [
        "rprt",
        "bdgt",
        "prjct main",
        "vacatn",
        "nots",
        "qrtrly",
        "rcpt 2022",
        "archve",
        "slds",
        "dsgn",
    ];
    let misspelled = [
        "recieve",
        "budegt",
        "accomodation",
        "seperate",
        "definately",
        "wierd",
        "quarterlu",
        "invocie",
        "holday",
        "meetng",
    ];
    let nomatch = [
        "zqxjkvwpq",
        "qqqxxzzjj",
        "xkcdwvq",
        "pjjqzzv",
        "zzzzqqqq",
        "wqxvkjb",
        "qwrtpsdfgh",
        "xyzzyq",
        "bbbkkkqqq",
        "jjjqqqxxx",
    ];
    for (label, set) in [
        ("common", &common[..]),
        ("fuzzy", &fuzzy[..]),
        ("misspelled", &misspelled[..]),
        ("nomatch", &nomatch[..]),
    ] {
        let mut times = Vec::new();
        for i in 0..60 {
            let query = set[i % set.len()];
            let start = std::time::Instant::now();
            let hits = index.search(query, 50, None, &|| false);
            times.push(start.elapsed());
            std::hint::black_box(hits);
        }
        times.sort();
        let median = times[times.len() / 2];
        let worst = times[times.len() - 1];
        println!(
            "{label}: queries {} median {:?} worst {:?}",
            times.len(),
            median,
            worst
        );
    }
    let batch: Vec<FileChange> = (0..500)
        .map(|i| FileChange::Upserted(entry_file(200_000 + i, &format!("/new/{i}.txt"), 0)))
        .collect();
    let start = std::time::Instant::now();
    index.apply(&batch);
    println!("apply 500 upserts {:?}", start.elapsed());
    let removals: Vec<FileChange> = (0..50_000).map(FileChange::Removed).collect();
    let start = std::time::Instant::now();
    for chunk in removals.chunks(500) {
        index.apply(chunk);
    }
    println!(
        "remove 50000 entries in batches of 500 {:?}, left {}",
        start.elapsed(),
        index.len()
    );
}

#[test]
fn spelling_handles_missing_extra_wrong_and_swapped_letters() {
    let index = index_of(&["/d/receive.txt"]);
    for query in ["recive", "receeive", "recieve", "reveive", "eceive"] {
        let found = search(&index, query);
        let hit = found.iter().find(|h| h.name == "receive.txt");
        let hit = hit.unwrap_or_else(|| panic!("{query} not found"));
        if hit.tier == NameTier::Spelling {
            assert_eq!(matched_text(hit), ["receive"], "{query}");
        }
        assert_ranges_valid(hit);
    }
}

#[test]
fn spelling_match_length_is_exact_for_missing_and_extra_letters() {
    use super::matching::{Entry, Query, Scratch};
    let entry = Entry::new(&entry_file(1, "/d/receive.txt", 0));
    let mut scratch = Scratch::new();
    for (query, distance) in [
        ("recive", 1),
        ("receeive", 1),
        ("recieve", 1),
        ("reveive", 1),
        ("eceive", 1),
    ] {
        let q = Query::parse(query).unwrap();
        let found = entry.spelling(&q, &mut scratch).expect(query);
        assert_eq!(found.distance, distance, "{query}");
        // The whole word "receive" is seven characters.
        assert_eq!(found.chars, 7, "{query}");
        assert!(found.whole, "{query}");
    }
}

#[test]
fn spelling_finds_partly_typed_words() {
    let index = index_of(&["/d/budget_report.xlsx"]);
    for query in ["buget", "bugdet"] {
        let found = search(&index, query);
        assert!(
            found.iter().any(|h| h.name == "budget_report.xlsx"),
            "{query}"
        );
    }
}

#[test]
fn spelling_does_not_match_unrelated_short_words() {
    let index = index_of(&["/d/rent.txt", "/d/voice.txt"]);
    assert!(search(&index, "test").iter().all(|h| h.name != "rent.txt"));
    assert!(
        search(&index, "invoice")
            .iter()
            .all(|h| h.name != "voice.txt")
    );
    // A three letter query never gets a spelling match.
    let index = index_of(&["/d/budget.xlsx"]);
    assert!(
        search(&index, "bgt")
            .iter()
            .all(|h| h.tier != NameTier::Spelling)
    );
}

#[test]
fn whole_word_bonus_ranks_the_full_word_first() {
    let index = index_of(&["/d/receivership.txt", "/d/receive.txt"]);
    let found = search(&index, "recieve");
    assert_eq!(names(&found), ["receive.txt", "receivership.txt"]);
    assert!(found[0].score > found[1].score);
}

/// Optimal string alignment distance between `a` and every prefix of `b`,
/// computed with the full table. Returns the last row.
fn full_table_last_row(a: &[char], b: &[char]) -> Vec<usize> {
    let (n, m) = (a.len(), b.len());
    let mut d = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[n].clone()
}

#[test]
fn rolling_prefix_distance_matches_the_full_table() {
    use super::matching::best_prefix;
    let alphabet: Vec<char> = "abcd".chars().collect();
    let mut rng = Lcg(99);
    let mut rows = Vec::new();
    for case in 0..20_000 {
        let n = 4 + rng.below(7);
        let m = rng.below(13);
        let a: Vec<char> = (0..n).map(|_| alphabet[rng.below(4)]).collect();
        let b: Vec<char> = (0..m).map(|_| alphabet[rng.below(4)]).collect();
        let word_complete = rng.below(2) == 0;
        for max in [1, 2] {
            let last = full_table_last_row(&a, &b);
            let best = (1..=m).filter(|&j| last[j] <= max).map(|j| last[j]).min();
            let got = best_prefix(&a, &b, word_complete, max, &mut rows);
            match (best, got) {
                (None, None) => {}
                (Some(d), Some(p)) => {
                    assert_eq!(p.distance, d, "case {case} max {max}");
                    assert_eq!(
                        last[p.len], d,
                        "case {case}: length {} is not at distance {d}",
                        p.len
                    );
                    assert_eq!(p.whole, word_complete && p.len == m, "case {case}");
                }
                other => panic!("case {case} max {max}: {other:?}"),
            }
        }
    }
}

fn prepared(query: &str) -> crate::filters::Prepared {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    crate::filters::parse(query)
        .filters
        .prepare(&conn, None, 1_797_681_600)
        .unwrap()
}

#[test]
fn a_filter_is_applied_before_the_limit() {
    // 300 names match better (a prefix) but fail the filter. 3 match less well and pass.
    let mut paths: Vec<String> = (0..300).map(|i| format!("/r/budget{i}.log")).collect();
    paths.extend((0..3).map(|j| format!("/r/xbudgetx{j}.pdf")));
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    let index = index_of(&refs);

    let unfiltered = index.search("budget", 5, None, &|| false);
    assert_eq!(unfiltered.len(), 5);
    assert!(unfiltered.iter().all(|h| h.kind == FileKind::Text));

    let pdf = prepared("type:pdf");
    let found = index.search("budget", 5, Some(&pdf), &|| false);
    assert_eq!(found.len(), 3);
    assert!(found.iter().all(|h| h.kind == FileKind::Pdf));
}

#[test]
fn a_filter_that_matches_nothing_gives_no_names() {
    let index = index_of(&["/r/budget.txt", "/r/budget2.txt"]);
    let none = prepared("type:png");
    assert!(index.search("budget", 5, Some(&none), &|| false).is_empty());
    assert!(index.matching(&none, 5).is_empty());
}

#[test]
fn filters_alone_list_the_newest_files_first_up_to_the_limit() {
    let index = NameIndex::new();
    let changes: Vec<FileChange> = [
        (1, "/a/old.txt", 10),
        (2, "/a/new.txt", 30),
        (3, "/b/mid.txt", 20),
        (4, "/b/pic.png", 40),
    ]
    .iter()
    .map(|&(id, path, mtime)| FileChange::Upserted(entry_file(id, path, mtime)))
    .collect();
    index.apply(&changes);

    let texts = prepared("type:txt");
    let all = index.matching(&texts, 10);
    assert_eq!(names(&all), ["new.txt", "mid.txt", "old.txt"]);
    assert_eq!(all[0].tier, NameTier::Exact);
    assert!(all[0].matched.is_empty());
    assert_eq!(names(&index.matching(&texts, 2)), ["new.txt", "mid.txt"]);
    assert!(index.matching(&texts, 0).is_empty());
}

#[test]
fn ids_of_the_files_that_pass_a_filter() {
    let index = index_of(&["/work/a.pdf", "/work/b.txt", "/home/c.pdf"]);
    let within_work = prepared("in:work type:pdf");
    assert_eq!(index.ids_matching(&within_work), HashSet::from([1]));
    let pdfs = prepared("type:pdf");
    assert_eq!(index.ids_matching(&pdfs), HashSet::from([1, 3]));
}
