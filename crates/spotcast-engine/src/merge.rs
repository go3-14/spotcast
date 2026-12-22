//! Merging name, keyword and meaning matches into one list. Photos are a list of their own.
//! Why the order is this: decision 16 in `docs/DECISIONS.md`.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use spotcast_core::keywords::KeywordHit;
use spotcast_core::names::{NameHit, NameTier};
use spotcast_core::{FileEntry, FileKind};
use spotcast_proto::{Part, Reason, ResultItem};

const NANOS_PER_SECOND: i64 = 1_000_000_000;
/// The constant of reciprocal rank fusion. A large one keeps the first ranks of one list
/// from outweighing a file that two lists agree on.
const RRF_K: f64 = 60.0;

/// A file found by the meaning of one of its passages, and what is shown of that passage.
#[derive(Debug, Clone, PartialEq)]
pub struct MeaningHit {
    pub file: FileEntry,
    pub snippet: String,
    pub line: Option<u32>,
    pub page: Option<u32>,
    pub heading: Option<String>,
}

/// A picture that looks like the query. The list of them is best first, so the place of a
/// picture in it is its visual rank: 1 is the best photo. Taken before anything is removed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Visual {
    pub id: i64,
    pub score: f32,
}

/// One file in the merged list, with what found it.
#[derive(Debug, Clone, PartialEq)]
pub struct Merged {
    pub name: Option<NameHit>,
    pub keyword: Option<KeywordHit>,
    /// Only for a file that nothing else found: it is what such a row shows.
    pub meaning: Option<MeaningHit>,
    pub reason: Reason,
    /// For a picture that also looks like the query: how well. None otherwise.
    pub visual: Option<f32>,
    /// For a picture that also looks like the query: every other way it was found, the
    /// look last. Empty otherwise.
    pub also: Vec<Reason>,
}

/// A file that is not a good name match, with its place in each list that found it.
struct Fused {
    id: i64,
    kind: FileKind,
    merged: Merged,
    keyword_rank: Option<usize>,
    name_rank: Option<usize>,
    meaning_rank: Option<usize>,
    visual_rank: Option<usize>,
}

impl Fused {
    fn new(id: i64, kind: FileKind, reason: Reason) -> Self {
        Self {
            id,
            kind,
            merged: Merged {
                name: None,
                keyword: None,
                meaning: None,
                reason,
                visual: None,
                also: Vec::new(),
            },
            keyword_rank: None,
            name_rank: None,
            meaning_rank: None,
            visual_rank: None,
        }
    }

    /// Reciprocal rank fusion: the sum of 1 / (60 + rank) over the lists.
    fn score(&self) -> f64 {
        [
            self.keyword_rank,
            self.name_rank,
            self.meaning_rank,
            self.visual_rank,
        ]
        .into_iter()
        .flatten()
        .map(|rank| 1.0 / (RRF_K + rank as f64))
        .sum()
    }

    /// The ways this file was found besides the look: its name, its contents, its meaning.
    fn ways(&self) -> Vec<Reason> {
        let mut out = Vec::new();
        if let Some(name) = &self.merged.name {
            out.push(name_reason(name.tier));
        }
        if self.keyword_rank.is_some() {
            out.push(Reason::Contents);
        }
        if self.meaning_rank.is_some() {
            out.push(Reason::Meaning);
        }
        out
    }

    fn path(&self) -> &str {
        let m = &self.merged;
        m.name
            .as_ref()
            .map(|n| n.path.as_str())
            .or_else(|| m.keyword.as_ref().map(|k| k.file.path.as_str()))
            .or_else(|| m.meaning.as_ref().map(|s| s.file.path.as_str()))
            .unwrap_or("")
    }

    /// Best first. Equal scores: the better keyword rank first, then name, then meaning.
    fn order(&self, other: &Self) -> std::cmp::Ordering {
        let ranks = |f: &Self| {
            [f.keyword_rank, f.name_rank, f.meaning_rank].map(|r| r.unwrap_or(usize::MAX))
        };
        other
            .score()
            .total_cmp(&self.score())
            .then_with(|| ranks(self).cmp(&ranks(other)))
            .then_with(|| self.path().cmp(other.path()))
    }
}

/// The order is:
/// 1. name matches of tiers Exact, Prefix, WordPrefix and Contains, as the names search
///    gave them;
/// 2. everything else, by reciprocal rank fusion of three lists: keyword matches, meaning
///    matches, and the weak name matches (Path, Fuzzy and Spelling). The files of part 1
///    are not in these lists. Keyword and meaning ranks start at 1. The ranks of the weak
///    names continue after the keyword matches, so that a folder whose name is like the
///    word typed does not take every second place from files that have the word.
///
/// A file appears once. One found by keyword is `Contents`, also if meaning found it,
/// because its snippet shows the matched words. The list is cut to `limit` after merging.
pub fn merge(
    names: Vec<NameHit>,
    keywords: Vec<KeywordHit>,
    meaning: Vec<MeaningHit>,
    limit: usize,
) -> Vec<Merged> {
    merge_with_visual(names, keywords, meaning, &[], limit)
}

/// `merge`, with the pictures that look like the query as a fourth list. A picture that
/// the text lists found too gets its visual score and `also`, and its visual rank adds to
/// its fused score, so a picture found both ways ranks above the same picture found one
/// way. A picture that only looks like the query is not added: the caller shows it as a
/// photo. Good name matches keep their places; they only get the look. Only pictures (kind
/// image) take part. With an empty visual list, the result is exactly that of `merge`.
pub fn merge_with_visual(
    names: Vec<NameHit>,
    keywords: Vec<KeywordHit>,
    meaning: Vec<MeaningHit>,
    visual: &[Visual],
    limit: usize,
) -> Vec<Merged> {
    // The files that meaning found, before the good names are taken out of its list. Only
    // the `also` of a picture that looks like the query uses them: no rank changes.
    let meant: HashSet<i64> = meaning.iter().map(|h| h.file.id).collect();
    // Id to (visual rank from 1, score).
    let looks: HashMap<i64, (usize, f32)> = visual
        .iter()
        .enumerate()
        .map(|(i, v)| (v.id, (i + 1, v.score)))
        .collect();
    let mut keyword_slots: HashMap<i64, usize> = keywords
        .iter()
        .enumerate()
        .map(|(slot, hit)| (hit.file.id, slot))
        .collect();
    let mut keywords: Vec<Option<KeywordHit>> = keywords.into_iter().map(Some).collect();
    let (good, weak): (Vec<NameHit>, Vec<NameHit>) = names
        .into_iter()
        .partition(|h| h.tier <= NameTier::Contains);

    let mut out = Vec::new();
    let mut placed = HashSet::new();
    for hit in good {
        let keyword = keyword_slots
            .remove(&hit.id)
            .and_then(|slot| keywords[slot].take());
        placed.insert(hit.id);
        let reason = name_reason(hit.tier);
        let mut found = Vec::new();
        if keyword.is_some() {
            found.push(Reason::Contents);
        }
        if meant.contains(&hit.id) {
            found.push(Reason::Meaning);
        }
        let (visual, also) = match blend(&looks, hit.id, hit.kind, reason, &found) {
            Some((score, also)) => (Some(score), also),
            None => (None, Vec::new()),
        };
        out.push(Merged {
            reason,
            name: Some(hit),
            keyword,
            meaning: None,
            visual,
            also,
        });
    }

    let mut rest: HashMap<i64, Fused> = HashMap::new();
    let mut keyword_count = 0;
    for (i, hit) in keywords.into_iter().flatten().enumerate() {
        keyword_count = i + 1;
        let entry = rest
            .entry(hit.file.id)
            .or_insert_with(|| Fused::new(hit.file.id, hit.file.kind, Reason::Contents));
        entry.keyword_rank = Some(i + 1);
        entry.merged.keyword = Some(hit);
    }
    for (i, hit) in weak.into_iter().enumerate() {
        let entry = rest
            .entry(hit.id)
            .or_insert_with(|| Fused::new(hit.id, hit.kind, name_reason(hit.tier)));
        entry.name_rank = Some(keyword_count + i + 1);
        entry.merged.name = Some(hit);
    }
    let meaning = meaning.into_iter().filter(|h| !placed.contains(&h.file.id));
    for (i, hit) in meaning.enumerate() {
        let entry = rest
            .entry(hit.file.id)
            .or_insert_with(|| Fused::new(hit.file.id, hit.file.kind, Reason::Meaning));
        entry.meaning_rank = Some(i + 1);
        if entry.merged.reason == Reason::Meaning {
            entry.merged.meaning = Some(hit);
        }
    }
    let mut rest: Vec<Fused> = rest.into_values().collect();
    for entry in &mut rest {
        let Some(&(rank, score)) = looks.get(&entry.id) else {
            continue;
        };
        if entry.kind != FileKind::Image {
            continue;
        }
        entry.visual_rank = Some(rank);
        entry.merged.visual = Some(score);
        entry.merged.also = also_list(entry.merged.reason, &entry.ways());
    }
    rest.sort_by(Fused::order);
    out.extend(rest.into_iter().map(|f| f.merged));
    out.truncate(limit);
    out
}

/// The visual score of a picture that looks like the query, and its other reasons, if it is
/// a picture (kind image) and in the visual list. `found` are the text ways it was found by.
fn blend(
    looks: &HashMap<i64, (usize, f32)>,
    id: i64,
    kind: FileKind,
    reason: Reason,
    found: &[Reason],
) -> Option<(f32, Vec<Reason>)> {
    let &(_, score) = looks.get(&id).filter(|_| kind == FileKind::Image)?;
    Some((score, also_list(reason, found)))
}

/// The ways besides `reason`, each once, then the look: a picture that looks like the
/// query always has the look in its list.
fn also_list(reason: Reason, found: &[Reason]) -> Vec<Reason> {
    let mut out = Vec::new();
    for way in found.iter().copied().chain([Reason::LooksLike]) {
        if way != reason && !out.contains(&way) {
            out.push(way);
        }
    }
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
    let from_file = |f: &FileEntry| (f.id, f.path.clone(), f.name.clone(), f.kind, f.mtime_ns);
    let (id, path, name, kind, mtime_ns) = match (&merged.name, &merged.keyword, &merged.meaning) {
        (Some(n), _, _) => (n.id, n.path.clone(), n.name.clone(), n.kind, n.mtime_ns),
        (None, Some(k), _) => from_file(&k.file),
        (None, None, Some(m)) => from_file(&m.file),
        (None, None, None) => return None,
    };
    let name_parts = match &merged.name {
        Some(n) => parts(&name, &n.matched),
        None => parts(&name, &[]),
    };
    let (snippet_parts, line, page, heading) = match (&merged.keyword, &merged.meaning) {
        (Some(k), _) => (
            parts(&k.snippet, &k.matched),
            k.line,
            k.page,
            k.heading.clone(),
        ),
        (None, Some(m)) => (parts(&m.snippet, &[]), m.line, m.page, m.heading.clone()),
        (None, None) => (Vec::new(), None, None, None),
    };
    Some(ResultItem {
        id,
        path,
        name,
        kind: kind.as_str().to_string(),
        modified: mtime_ns.div_euclid(NANOS_PER_SECOND),
        name_parts,
        snippet_parts,
        line,
        page,
        heading,
        reason: merged.reason,
        score: merged.visual,
        also: merged.also.clone(),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::single_range_in_vec_init)]
    use super::*;
    use spotcast_core::FileKind;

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

    fn meaning(id: i64) -> MeaningHit {
        MeaningHit {
            file: keyword(id).file,
            snippet: format!("passage {id}"),
            line: Some(7),
            page: Some(2),
            heading: Some("Head".to_string()),
        }
    }

    #[test]
    fn good_names_come_first_and_the_rest_is_fused() {
        let names = vec![
            name(1, NameTier::Exact),
            name(2, NameTier::Prefix),
            name(3, NameTier::WordPrefix),
            name(4, NameTier::Contains),
            name(5, NameTier::Path),
            name(6, NameTier::Fuzzy),
            name(7, NameTier::Spelling),
        ];
        // Ranks: keyword 20=1, 21=2. Weak names follow them: 5=3, 6=4, 7=5. Meaning 30=1,
        // 21=2, 7=3; 2 is a good name, so it is not in the meaning list and 30 keeps rank 1.
        // 21: 2/62. 7: 1/65 + 1/63. 20 and 30: 1/61, keyword before meaning. 5: 1/63.
        // 6: 1/64.
        let merged = merge(
            names,
            vec![keyword(20), keyword(21)],
            vec![meaning(2), meaning(30), meaning(21), meaning(7)],
            50,
        );
        assert_eq!(ids(&merged), [1, 2, 3, 4, 21, 7, 20, 30, 5, 6]);
        let reasons: Vec<Reason> = merged.iter().map(|m| m.reason).collect();
        assert_eq!(
            reasons,
            [
                Reason::Name,
                Reason::Name,
                Reason::Name,
                Reason::Name,
                Reason::Contents,
                Reason::Spelling,
                Reason::Contents,
                Reason::Meaning,
                Reason::Path,
                Reason::SimilarName
            ]
        );
    }

    #[test]
    fn without_meaning_keywords_come_first_then_weak_names() {
        let names = (31..=40).map(|id| name(id, NameTier::Path)).collect();
        let keywords = (1..=10).map(keyword).collect();
        let merged = merge(names, keywords, vec![], 50);
        let expected: Vec<i64> = (1..=10).chain(31..=40).collect();
        assert_eq!(ids(&merged), expected);
    }

    #[test]
    fn a_file_in_the_keyword_and_weak_name_lists_moves_up() {
        // Keyword: 20=1, 21=2, 22=3. Weak names follow: 5=4, 22=5. 22: 1/63 + 1/65.
        let names = vec![name(5, NameTier::Path), name(22, NameTier::Fuzzy)];
        let merged = merge(
            names,
            vec![keyword(20), keyword(21), keyword(22)],
            vec![],
            50,
        );
        assert_eq!(ids(&merged), [22, 20, 21, 5]);
        assert_eq!(merged[0].reason, Reason::Contents);
    }

    #[test]
    fn a_mistyped_name_is_not_buried_under_meaning_hits() {
        let hits: Vec<MeaningHit> = (100..120).map(meaning).collect();
        let merged = merge(vec![name(7, NameTier::Spelling)], vec![], hits, 50);
        assert_eq!(ids(&merged)[..3], [7, 100, 101]);
        assert_eq!(merged.len(), 21);
    }

    #[test]
    fn equal_scores_with_equal_ranks_go_by_path() {
        // Keyword rank 2 with meaning rank 1 equals keyword rank 1 with meaning rank 2.
        let merged = merge(
            vec![],
            vec![keyword(9), keyword(3)],
            vec![meaning(3), meaning(9)],
            50,
        );
        assert_eq!(ids(&merged), [9, 3]);
    }

    #[test]
    fn a_meaning_only_hit_shows_its_passage_without_highlights() {
        let merged = merge(vec![], vec![keyword(1)], vec![meaning(1), meaning(8)], 50);
        let shared = to_item(&merged[0]).unwrap();
        assert_eq!(shared.reason, Reason::Contents);
        assert_eq!(shared.snippet_parts[0], Part::hit("text"));
        assert_eq!(shared.line, Some(3));
        let alone = to_item(&merged[1]).unwrap();
        assert_eq!(alone.reason, Reason::Meaning);
        assert_eq!(alone.snippet_parts, [Part::plain("passage 8")]);
        assert_eq!((alone.line, alone.page), (Some(7), Some(2)));
        assert_eq!(alone.heading.as_deref(), Some("Head"));
    }

    #[test]
    fn a_file_found_both_ways_appears_once_with_both_highlights() {
        // 1 is a good name match and also a keyword match: it stays among the names.
        // 5 is a weak name match and a keyword match: the two lists add up (1/62 + 1/63).
        let names = vec![name(1, NameTier::Prefix), name(5, NameTier::Fuzzy)];
        let merged = merge(names, vec![keyword(20), keyword(5), keyword(1)], vec![], 50);
        assert_eq!(ids(&merged), [1, 5, 20]);
        assert!(merged[0].name.is_some() && merged[0].keyword.is_some());
        assert_eq!(merged[0].reason, Reason::Name);
        assert!(merged[1].name.is_some() && merged[1].keyword.is_some());
        assert_eq!(merged[1].reason, Reason::Contents);
        assert!(merged[2].name.is_none());
        let item = to_item(&merged[1]).unwrap();
        assert_eq!(item.name_parts[0], Part::hit("n5"));
        assert_eq!(item.snippet_parts[0], Part::hit("text"));
        assert_eq!(item.line, Some(3));
    }

    #[test]
    fn nothing_appears_twice_and_the_limit_cuts_after_merging() {
        let names = vec![name(1, NameTier::Exact), name(2, NameTier::Spelling)];
        let keywords = vec![keyword(1), keyword(2), keyword(3)];
        let merged = merge(names.clone(), keywords.clone(), vec![], 50);
        assert_eq!(ids(&merged), [1, 2, 3]);
        assert_eq!(
            ids(&merge(names.clone(), keywords.clone(), vec![], 2)),
            [1, 2]
        );
        assert_eq!(ids(&merge(names, keywords, vec![], 1)), [1]);
        assert!(merge(vec![], vec![], vec![], 5).is_empty());
    }

    #[test]
    fn an_empty_side_gives_the_other_side() {
        let only_names = merge(vec![name(1, NameTier::Path)], vec![], vec![], 5);
        assert_eq!(ids(&only_names), [1]);
        assert_eq!(only_names[0].reason, Reason::Path);
        let only_keywords = merge(vec![], vec![keyword(9)], vec![], 5);
        assert_eq!(ids(&only_keywords), [9]);
        let item = to_item(&only_keywords[0]).unwrap();
        assert_eq!(item.name_parts, [Part::plain("n9.txt")]);
        assert_eq!(item.modified, 1_700_000_000);
    }

    fn picture_keyword(id: i64) -> KeywordHit {
        let mut hit = keyword(id);
        hit.file.kind = FileKind::Image;
        hit
    }

    fn visual(ids: &[i64]) -> Vec<Visual> {
        ids.iter()
            .enumerate()
            .map(|(i, &id)| Visual {
                id,
                score: 0.9 - i as f32 * 0.1,
            })
            .collect()
    }

    #[test]
    fn a_picture_found_both_ways_ranks_above_the_same_one_way() {
        // Keyword rank 1 is a text file, rank 2 a picture. The picture is also the best look:
        // it moves above the text file, which is found one way only.
        let merged = merge_with_visual(
            vec![],
            vec![keyword(20), picture_keyword(21)],
            vec![],
            &visual(&[21]),
            50,
        );
        assert_eq!(ids(&merged), [21, 20]);
        assert_eq!(merged[0].reason, Reason::Contents);
        assert_eq!(merged[0].visual, Some(0.9));
        assert_eq!(merged[0].also, [Reason::LooksLike]);
        assert_eq!(merged[1].visual, None);
        assert!(merged[1].also.is_empty());
        let item = to_item(&merged[0]).unwrap();
        assert_eq!(item.score, Some(0.9));
        assert_eq!(item.also, [Reason::LooksLike]);
    }

    #[test]
    fn a_picture_only_in_the_visual_list_is_not_a_result() {
        let merged = merge_with_visual(vec![], vec![keyword(20)], vec![], &visual(&[77]), 50);
        assert_eq!(ids(&merged), [20]);
    }

    #[test]
    fn good_names_keep_their_place_and_only_get_the_look() {
        let mut picture = name(1, NameTier::Exact);
        picture.kind = FileKind::Image;
        let merged = merge_with_visual(
            vec![picture],
            vec![picture_keyword(3), picture_keyword(1)],
            vec![],
            // Picture 3 is the best look, but name matches stay first.
            &visual(&[3, 1]),
            50,
        );
        assert_eq!(ids(&merged), [1, 3]);
        assert_eq!(merged[0].reason, Reason::Name);
        assert_eq!(merged[0].also, [Reason::Contents, Reason::LooksLike]);
        assert!((merged[0].visual.unwrap() - 0.8).abs() < 1e-6);
        assert!((merged[1].visual.unwrap() - 0.9).abs() < 1e-6);
    }

    #[test]
    fn with_no_picture_found_both_ways_the_result_is_exactly_the_same() {
        let names = vec![name(1, NameTier::Exact), name(5, NameTier::Path)];
        let keywords = || vec![keyword(20), keyword(21), keyword(22)];
        let meanings = || vec![meaning(2), meaning(30), meaning(21)];
        // Visual matches that are not in any text list, and text files that look alike: none
        // of them is a picture found both ways.
        let looks = visual(&[99, 30, 21, 5]);
        let plain = merge(names.clone(), keywords(), meanings(), 50);
        let blended = merge_with_visual(names, keywords(), meanings(), &looks, 50);
        assert_eq!(plain, blended);
    }

    #[test]
    fn a_scanned_pdf_is_not_a_picture_and_gets_no_look() {
        let mut pdf = keyword(20);
        pdf.file.kind = FileKind::Pdf;
        let merged = merge_with_visual(vec![], vec![pdf], vec![], &visual(&[20]), 50);
        assert_eq!(ids(&merged), [20]);
        assert_eq!(merged[0].visual, None);
        assert!(merged[0].also.is_empty());
    }

    #[test]
    fn the_look_comes_last_in_also_and_is_not_repeated() {
        // Found by name (path), keyword and meaning, and by the look.
        let mut picture = name(5, NameTier::Path);
        picture.kind = FileKind::Image;
        let mut hit = meaning(5);
        hit.file.kind = FileKind::Image;
        let merged = merge_with_visual(
            vec![picture],
            vec![picture_keyword(5)],
            vec![hit],
            &visual(&[5]),
            50,
        );
        assert_eq!(merged[0].reason, Reason::Contents);
        assert_eq!(
            merged[0].also,
            [Reason::Path, Reason::Meaning, Reason::LooksLike]
        );
    }

    #[test]
    fn a_good_name_that_meaning_also_found_says_so_in_also_without_moving() {
        let mut picture = name(1, NameTier::Exact);
        picture.kind = FileKind::Image;
        let mut hit = meaning(1);
        hit.file.kind = FileKind::Image;
        let without = merge(vec![picture.clone()], vec![], vec![hit.clone()], 50);
        let with = merge_with_visual(vec![picture], vec![], vec![hit], &visual(&[1]), 50);
        assert_eq!(ids(&with), ids(&without));
        assert_eq!(with[0].reason, Reason::Name);
        assert_eq!(with[0].also, [Reason::Meaning, Reason::LooksLike]);
    }

    #[test]
    fn the_limit_cuts_after_the_blend() {
        let merged = merge_with_visual(
            vec![],
            vec![keyword(20), keyword(21), picture_keyword(22)],
            vec![],
            &visual(&[22]),
            1,
        );
        assert_eq!(ids(&merged), [22]);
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
