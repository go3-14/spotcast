//! Merging name matches and keyword matches into one list. Photos are a list of their own.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use spotcast_core::keywords::KeywordHit;
use spotcast_core::names::{NameHit, NameTier};
use spotcast_proto::{Part, Reason, ResultItem};

const NANOS_PER_SECOND: i64 = 1_000_000_000;

/// One file in the merged list, with what found it.
#[derive(Debug, Clone, PartialEq)]
pub struct Merged {
    pub name: Option<NameHit>,
    pub keyword: Option<KeywordHit>,
    pub reason: Reason,
}

/// The order is:
/// 1. name matches of tiers Exact, Prefix, WordPrefix and Contains;
/// 2. keyword matches;
/// 3. name matches of tiers Path, Fuzzy and Spelling.
///
/// A file found both ways appears once, at its better place, with both highlights.
/// The list is cut to `limit` after merging.
pub fn merge(names: Vec<NameHit>, keywords: Vec<KeywordHit>, limit: usize) -> Vec<Merged> {
    let mut keyword_slots: HashMap<i64, usize> = keywords
        .iter()
        .enumerate()
        .map(|(slot, hit)| (hit.file.id, slot))
        .collect();
    let mut keywords: Vec<Option<KeywordHit>> = keywords.into_iter().map(Some).collect();
    let name_slots: HashMap<i64, usize> = names
        .iter()
        .enumerate()
        .map(|(slot, hit)| (hit.id, slot))
        .collect();

    let mut out = Vec::new();
    let mut used_names = HashSet::new();
    for hit in names.iter().filter(|h| h.tier <= NameTier::Contains) {
        let keyword = keyword_slots
            .remove(&hit.id)
            .and_then(|slot| keywords[slot].take());
        used_names.insert(hit.id);
        out.push(Merged {
            name: Some(hit.clone()),
            keyword,
            reason: name_reason(hit.tier),
        });
    }
    for keyword in keywords.into_iter().flatten() {
        let name = name_slots
            .get(&keyword.file.id)
            .map(|&slot| names[slot].clone());
        if name.is_some() {
            used_names.insert(keyword.file.id);
        }
        out.push(Merged {
            name,
            keyword: Some(keyword),
            reason: Reason::Contents,
        });
    }
    for hit in names.into_iter().filter(|h| !used_names.contains(&h.id)) {
        let reason = name_reason(hit.tier);
        out.push(Merged {
            name: Some(hit),
            keyword: None,
            reason,
        });
    }
    out.truncate(limit);
    out
}

fn name_reason(tier: NameTier) -> Reason {
    match tier {
        NameTier::Exact | NameTier::Prefix | NameTier::WordPrefix | NameTier::Contains => {
            Reason::Name
        }
        NameTier::Path => Reason::Path,
        NameTier::Fuzzy => Reason::SimilarName,
        NameTier::Spelling => Reason::Spelling,
    }
}

/// Splits `text` at the ends of `ranges`. Ranges that are out of order, overlap or do
/// not fall on character boundaries are repaired or skipped, never a panic.
pub fn parts(text: &str, ranges: &[Range<usize>]) -> Vec<Part> {
    let mut sorted: Vec<&Range<usize>> = ranges.iter().filter(|r| r.start < r.end).collect();
    sorted.sort_by_key(|r| (r.start, r.end));
    let mut out = Vec::new();
    let mut pos = 0;
    for range in sorted {
        let start = range.start.max(pos);
        let hit = text.get(start..range.end);
        let before = text.get(pos..start);
        let (Some(before), Some(hit)) = (before, hit) else {
            continue;
        };
        if hit.is_empty() {
            continue;
        }
        if !before.is_empty() {
            out.push(Part::plain(before));
        }
        match out.last_mut() {
            // A hit that touches the one before it joins it.
            Some(last) if last.hit && before.is_empty() => last.text.push_str(hit),
            _ => out.push(Part::hit(hit)),
        }
        pos = range.end;
    }
    if let Some(rest) = text.get(pos..).filter(|rest| !rest.is_empty()) {
        out.push(Part::plain(rest));
    }
    out
}

/// The message for one merged file.
pub fn to_item(merged: &Merged) -> Option<ResultItem> {
    let (id, path, name, kind, mtime_ns) = match (&merged.name, &merged.keyword) {
        (Some(n), _) => (n.id, &n.path, &n.name, n.kind, n.mtime_ns),
        (None, Some(k)) => (
            k.file.id,
            &k.file.path,
            &k.file.name,
            k.file.kind,
            k.file.mtime_ns,
        ),
        (None, None) => return None,
    };
    let name_parts = match &merged.name {
        Some(n) => parts(name, &n.matched),
        None => parts(name, &[]),
    };
    let (snippet_parts, line, page, heading) = match &merged.keyword {
        Some(k) => (
            parts(&k.snippet, &k.matched),
            k.line,
            k.page,
            k.heading.clone(),
        ),
        None => (Vec::new(), None, None, None),
    };
    Some(ResultItem {
        id,
        path: path.clone(),
        name: name.clone(),
        kind: kind.as_str().to_string(),
        modified: mtime_ns.div_euclid(NANOS_PER_SECOND),
        name_parts,
        snippet_parts,
        line,
        page,
        heading,
        reason: merged.reason,
        score: None,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::single_range_in_vec_init)]
    use super::*;
    use spotcast_core::{FileEntry, FileKind};

    fn name(id: i64, tier: NameTier) -> NameHit {
        NameHit {
            id,
            path: format!("/d/n{id}.txt"),
            name: format!("n{id}.txt"),
            kind: FileKind::Text,
            mtime_ns: 1_700_000_000_500_000_000,
            tier,
            score: 0,
            matched: vec![0..2],
        }
    }

    fn keyword(id: i64) -> KeywordHit {
        KeywordHit {
            file: FileEntry {
                id,
                folder_id: 1,
                parent_id: None,
                path: format!("/d/n{id}.txt"),
                name: format!("n{id}.txt"),
                kind: FileKind::Text,
                size: 1,
                mtime_ns: 1_700_000_000_500_000_000,
            },
            line: Some(3),
            page: None,
            heading: None,
            snippet: format!("text {id}"),
            matched: vec![0..4],
            score: 1.0,
        }
    }

    fn ids(list: &[Merged]) -> Vec<i64> {
        list.iter().map(|m| to_item(m).unwrap().id).collect()
    }

    #[test]
    fn order_is_good_names_then_keywords_then_weak_names() {
        let names = vec![
            name(1, NameTier::Exact),
            name(2, NameTier::Prefix),
            name(3, NameTier::WordPrefix),
            name(4, NameTier::Contains),
            name(5, NameTier::Path),
            name(6, NameTier::Fuzzy),
            name(7, NameTier::Spelling),
        ];
        let merged = merge(names, vec![keyword(20), keyword(21)], 50);
        assert_eq!(ids(&merged), [1, 2, 3, 4, 20, 21, 5, 6, 7]);
        let reasons: Vec<Reason> = merged.iter().map(|m| m.reason).collect();
        assert_eq!(
            reasons,
            [
                Reason::Name,
                Reason::Name,
                Reason::Name,
                Reason::Name,
                Reason::Contents,
                Reason::Contents,
                Reason::Path,
                Reason::SimilarName,
                Reason::Spelling
            ]
        );
    }

    #[test]
    fn a_file_found_both_ways_stays_at_its_better_place_with_both_highlights() {
        // 1 is a good name match and also a keyword match: it stays among the names.
        // 5 is a weak name match and a keyword match: it moves up to the keywords.
        let names = vec![name(1, NameTier::Prefix), name(5, NameTier::Fuzzy)];
        let merged = merge(names, vec![keyword(20), keyword(5), keyword(1)], 50);
        assert_eq!(ids(&merged), [1, 20, 5]);
        assert!(merged[0].name.is_some() && merged[0].keyword.is_some());
        assert_eq!(merged[0].reason, Reason::Name);
        assert!(merged[1].name.is_none());
        assert!(merged[2].name.is_some() && merged[2].keyword.is_some());
        assert_eq!(merged[2].reason, Reason::Contents);
        let item = to_item(&merged[2]).unwrap();
        assert_eq!(item.name_parts[0], Part::hit("n5"));
        assert_eq!(item.snippet_parts[0], Part::hit("text"));
        assert_eq!(item.line, Some(3));
    }

    #[test]
    fn nothing_appears_twice_and_the_limit_cuts_after_merging() {
        let names = vec![name(1, NameTier::Exact), name(2, NameTier::Spelling)];
        let keywords = vec![keyword(1), keyword(2), keyword(3)];
        let merged = merge(names.clone(), keywords.clone(), 50);
        assert_eq!(ids(&merged), [1, 2, 3]);
        assert_eq!(ids(&merge(names.clone(), keywords.clone(), 2)), [1, 2]);
        assert_eq!(ids(&merge(names, keywords, 1)), [1]);
        assert!(merge(vec![], vec![], 5).is_empty());
    }

    #[test]
    fn an_empty_side_gives_the_other_side() {
        let only_names = merge(vec![name(1, NameTier::Path)], vec![], 5);
        assert_eq!(ids(&only_names), [1]);
        assert_eq!(only_names[0].reason, Reason::Path);
        let only_keywords = merge(vec![], vec![keyword(9)], 5);
        assert_eq!(ids(&only_keywords), [9]);
        let item = to_item(&only_keywords[0]).unwrap();
        assert_eq!(item.name_parts, [Part::plain("n9.txt")]);
        assert_eq!(item.modified, 1_700_000_000);
    }

    #[test]
    fn parts_count_in_characters_not_bytes() {
        // "caf\u{e9} \u{1f600} x": the hit covers the emoji, which is 4 bytes.
        let text = "caf\u{e9} \u{1f600} x";
        let start = text.find('\u{1f600}').unwrap();
        let parts = parts(text, &[start..start + 4]);
        assert_eq!(
            parts,
            [
                Part::plain("caf\u{e9} "),
                Part::hit("\u{1f600}"),
                Part::plain(" x")
            ]
        );
    }

    #[test]
    fn parts_repair_bad_ranges() {
        assert_eq!(parts("abc", &[]), [Part::plain("abc")]);
        assert_eq!(parts("", &[0..1]), Vec::<Part>::new());
        // Overlapping and unsorted.
        assert_eq!(
            parts("abcdef", &[3..5, 0..2, 1..3]),
            [Part::hit("abcde"), Part::plain("f")]
        );
        // Inside a character, past the end, or empty: skipped.
        assert_eq!(parts("\u{e9}x", &[1..2]), [Part::plain("\u{e9}x")]);
        assert_eq!(parts("ab", &[1..9, 2..2]), [Part::plain("ab")]);
        // Touching ranges become one part.
        assert_eq!(parts("abcd", &[0..2, 2..4]), [Part::hit("abcd")]);
    }
}
