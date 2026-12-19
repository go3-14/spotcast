use std::collections::HashMap;

use super::*;

const NOW: i64 = 1_000_000_000;

fn app(id: &str, name: &str) -> App {
    App {
        id: id.to_string(),
        name: name.to_string(),
        generic_name: None,
        comment: None,
        keywords: Vec::new(),
        icon: None,
    }
}

fn names(hits: &[AppHit]) -> Vec<&str> {
    hits.iter().map(|h| h.name.as_str()).collect()
}

fn none() -> HashMap<String, Usage> {
    HashMap::new()
}

fn used(pairs: &[(&str, f64)]) -> HashMap<String, Usage> {
    pairs
        .iter()
        .map(|(id, score)| {
            (
                id.to_string(),
                Usage {
                    score: *score,
                    used_at: NOW,
                },
            )
        })
        .collect()
}

#[test]
fn names_are_matched_by_tier_in_order() {
    let index = AppIndex::new(vec![
        app("contains", "Cobweb Tools"),
        app("wordprefix", "Old Web"),
        app("prefix", "Webcam"),
        app("exact", "Web"),
    ]);
    let hits = index.search("web", &none(), NOW, 10);
    assert_eq!(
        names(&hits),
        vec!["Web", "Webcam", "Old Web", "Cobweb Tools"]
    );
}

#[test]
fn a_tier_beats_usage_in_another_tier() {
    let index = AppIndex::new(vec![
        app("prefix", "Firefox"),
        app("wordprefix", "Old Fire"),
    ]);
    // The word-start match has been used a lot, the prefix match not at all.
    let usage = used(&[("wordprefix", 1_000.0)]);
    let hits = index.search("fire", &usage, NOW, 10);
    assert_eq!(names(&hits), vec!["Firefox", "Old Fire"]);
}

#[test]
fn usage_orders_apps_within_one_tier() {
    let index = AppIndex::new(vec![app("editor", "Editor"), app("emacs", "Emacs")]);
    let hits = index.search("e", &none(), NOW, 10);
    assert_eq!(names(&hits), vec!["Editor", "Emacs"], "no usage: by name");
    let usage = used(&[("emacs", 2.0)]);
    let hits = index.search("e", &usage, NOW, 10);
    assert_eq!(names(&hits), vec!["Emacs", "Editor"]);
}

#[test]
fn match_score_comes_after_usage_and_name_after_score() {
    // Both are word-start matches of "tool": the shorter name matches better.
    let index = AppIndex::new(vec![
        app("long", "Tool Shed Extra Long"),
        app("short", "Tool Shed"),
    ]);
    let hits = index.search("tool", &none(), NOW, 10);
    assert_eq!(names(&hits), vec!["Tool Shed", "Tool Shed Extra Long"]);
    // Same name and same score: the id decides.
    let index = AppIndex::new(vec![app("b", "Same"), app("a", "Same")]);
    let ids: Vec<String> = index
        .search("same", &none(), NOW, 10)
        .into_iter()
        .map(|h| h.id)
        .collect();
    assert_eq!(ids, vec!["a", "b"]);
}

#[test]
fn a_generic_name_or_keyword_ranks_after_word_start_names() {
    let mut browser = app("browser", "Browser");
    browser.keywords = vec!["web".into(), "internet".into()];
    let index = AppIndex::new(vec![
        app("contains", "Cobweb Tools"),
        browser,
        app("wordprefix", "Old Web"),
        app("prefix", "Webcam"),
    ]);
    let hits = index.search("web", &none(), NOW, 10);
    assert_eq!(
        names(&hits),
        vec!["Webcam", "Old Web", "Browser", "Cobweb Tools"]
    );
    let browser_hit = hits.iter().find(|h| h.id == "browser").unwrap();
    assert!(browser_hit.matched.is_empty(), "no highlight for a keyword");
}

#[test]
fn generic_names_match_word_starts() {
    let mut paint = app("paint", "Krita");
    paint.generic_name = Some("Image Editor".into());
    let index = AppIndex::new(vec![paint]);
    assert_eq!(index.search("edit", &none(), NOW, 10).len(), 1);
    assert_eq!(index.search("dit", &none(), NOW, 10).len(), 0);
}

#[test]
fn comments_do_not_match() {
    let mut a = app("a", "Plain");
    a.comment = Some("Pretty picture viewer".into());
    let index = AppIndex::new(vec![a]);
    assert!(index.search("picture", &none(), NOW, 10).is_empty());
}

#[test]
fn highlights_are_byte_ranges_in_the_name() {
    let index = AppIndex::new(vec![app("e", "Éditeur")]);
    let hits = index.search("édi", &none(), NOW, 10);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].matched, vec![0..4]);
    assert_eq!(&hits[0].name[hits[0].matched[0].clone()], "Édi");

    let index = AppIndex::new(vec![app("w", "Word Processor")]);
    let hits = index.search("proc", &none(), NOW, 10);
    assert_eq!(hits[0].matched, vec![5..9]);
}

#[test]
fn fuzzy_matches_need_three_characters() {
    let index = AppIndex::new(vec![app("apex", "Apex")]);
    assert_eq!(names(&index.search("apx", &none(), NOW, 10)), vec!["Apex"]);
    assert!(
        index.search("ax", &none(), NOW, 10).is_empty(),
        "a two letter query must not fuzzy match"
    );
}

#[test]
fn a_fuzzy_match_must_start_at_a_word_start() {
    // "f", "i", "r", "e" all occur in order in "LibreOffice Impress", but no word starts
    // with "f", so it must not be found.
    let index = AppIndex::new(vec![app("impress", "LibreOffice Impress")]);
    assert!(index.search("fire", &none(), NOW, 10).is_empty());
}

#[test]
fn a_fuzzy_match_can_use_word_initials() {
    let index = AppIndex::new(vec![app("code", "Visual Studio Code")]);
    let hits = index.search("vsc", &none(), NOW, 10);
    assert_eq!(names(&hits), vec!["Visual Studio Code"]);
    // The first alignment in the name: the "s" of "Visual" comes before the one of "Studio".
    assert_eq!(hits[0].matched, vec![0..1, 2..3, 14..15]);
}

#[test]
fn a_fuzzy_match_may_skip_a_word_start_that_is_not_first() {
    // "cmk" starts at the word "Coffee", and "Maker" and "Kit" follow it in order.
    let index = AppIndex::new(vec![app("maker", "Coffee Maker Kit")]);
    assert_eq!(
        names(&index.search("cmk", &none(), NOW, 10)),
        vec!["Coffee Maker Kit"]
    );
}

#[test]
fn spelling_is_only_tried_for_five_characters_or_more() {
    // "fires" is one letter from "Files": a spelling match.
    let index = AppIndex::new(vec![app("files", "Files")]);
    assert!(index.search("fire", &none(), NOW, 10).is_empty());
    assert_eq!(
        names(&index.search("fires", &none(), NOW, 10)),
        vec!["Files"]
    );
    let index = AppIndex::new(vec![app("firefox", "Firefox")]);
    assert_eq!(
        names(&index.search("firefix", &none(), NOW, 10)),
        vec!["Firefox"]
    );
}

#[test]
fn a_blank_query_gives_apps_by_usage_then_name() {
    let index = AppIndex::new(vec![app("b", "Beta"), app("a", "Alpha"), app("c", "Gamma")]);
    let hits = index.search("   ", &none(), NOW, 10);
    assert_eq!(names(&hits), vec!["Alpha", "Beta", "Gamma"]);
    let hits = index.search("", &used(&[("c", 3.0)]), NOW, 10);
    assert_eq!(names(&hits), vec!["Gamma", "Alpha", "Beta"]);
    assert!(hits.iter().all(|h| h.matched.is_empty()));
}

#[test]
fn the_limit_is_respected() {
    let index = AppIndex::new(vec![app("a", "Aa"), app("b", "Ab"), app("c", "Ac")]);
    assert_eq!(index.search("a", &none(), NOW, 2).len(), 2);
    assert!(index.search("a", &none(), NOW, 0).is_empty());
    assert_eq!(index.search("", &none(), NOW, 1).len(), 1);
}

#[test]
fn usage_decays_with_time() {
    let index = AppIndex::new(vec![app("old", "Oldie"), app("new", "Newbie")]);
    // Oldie was used 40 points long ago, Newbie 10 points just now. After many
    // half-lives Oldie's score is nearly gone and Newbie wins.
    let mut usage = HashMap::new();
    usage.insert(
        "old".to_string(),
        Usage {
            score: 40.0,
            used_at: 0,
        },
    );
    usage.insert(
        "new".to_string(),
        Usage {
            score: 10.0,
            used_at: NOW,
        },
    );
    let hits = index.search("", &usage, NOW, 10);
    assert_eq!(names(&hits), vec!["Newbie", "Oldie"]);
}

#[test]
fn contains_finds_ids_exactly() {
    let index = AppIndex::new(vec![app("b.desktop", "B"), app("a.desktop", "A")]);
    assert!(index.contains("a.desktop"));
    assert!(index.contains("b.desktop"));
    assert!(!index.contains("../a.desktop"));
    assert!(!index.contains("c.desktop"));
    assert_eq!(index.len(), 2);
}

#[test]
fn duplicate_ids_keep_the_first() {
    let index = AppIndex::new(vec![app("same", "First"), app("same", "Second")]);
    assert_eq!(index.len(), 1);
    assert_eq!(index.search("", &none(), NOW, 10)[0].name, "First");
}

#[test]
fn an_empty_index_finds_nothing() {
    let index = AppIndex::default();
    assert!(index.is_empty());
    assert!(index.search("anything", &none(), NOW, 10).is_empty());
    assert!(index.search("", &none(), NOW, 10).is_empty());
}
