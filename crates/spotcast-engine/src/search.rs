//! One search: names first, then keywords, then meaning, merged into one list, then photos.
//! Filters typed in the query narrow every part of it. See "Searching" in `docs/ENGINE.md`.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use spotcast_core::apps::AppIndex;
use spotcast_core::filters::{self, Filters, Prepared};
use spotcast_core::keywords;
use spotcast_core::names::{NameHit, NameIndex};
use spotcast_core::passages;
use spotcast_core::usage::Usage;
use spotcast_core::{Error, Result};
use spotcast_proto::{AppItem, Part, Reason, ResultItem};

use crate::merge::{MeaningHit, Merged, Visual, merge, merge_with_visual, parts, to_item};
use crate::passage_index::{PassageHit, PassageIndex};
use crate::photo_index::{PhotoHit, PhotoIndex};
use crate::photo_query::is_description;
use crate::query_model::{QueryModel, QueryModelError};
use crate::ranking::Maps;

/// Photos with a lower score are left out, so a search with no good match shows none.
/// Chosen from the scores of SigLIP2 on 1,000 public photos (decision 12 in
/// `docs/DECISIONS.md`): this keeps 98% of the correct photos for their captions and
/// every short description, and cuts the photos shown for text that is not about
/// pictures from 24 to under 2 on average.
pub(crate) const MIN_PHOTO_SCORE: f32 = 0.09;
/// The most photos in one reply.
pub(crate) const MAX_PHOTOS: usize = 24;
/// Passages with a lower score are left out, so a search with no good match shows none.
/// Chosen on development queries with all-MiniLM-L6-v2 at int8 (decision 16 in
/// `docs/DECISIONS.md`).
pub(crate) const MIN_MEANING_SCORE: f32 = 0.3;
/// The most files found by meaning in one search.
pub(crate) const MAX_MEANING: usize = 20;
/// The most applications in one search.
pub(crate) const MAX_APPS: usize = 8;
/// How often a search by vectors is tried again after an interrupt that was not meant for it.
const ATTEMPTS: usize = 3;
/// How often the dates of a filter are looked up again after such an interrupt.
const FILTER_ATTEMPTS: usize = 3;

/// What a search needs to look among photos.
pub(crate) struct PhotoSearch<'a> {
    pub index: &'a PhotoIndex,
    pub model: &'a QueryModel,
    /// Set when the text model failed, cleared when it worked.
    pub failed: &'a AtomicBool,
}

/// What a search needs to look for passages by meaning.
pub(crate) struct MeaningSearch<'a> {
    pub index: &'a PassageIndex,
    pub model: &'a QueryModel,
    /// Set when the text model failed, cleared when it worked.
    pub failed: &'a AtomicBool,
}

/// The lists of a finished search.
pub(crate) struct Found {
    pub items: Vec<ResultItem>,
    pub photos: Vec<ResultItem>,
    pub apps: Vec<AppItem>,
}

/// What ranks the results besides the query: the applications to offer, if the search
/// asked for them, and what the user has opened.
pub(crate) struct Ranking<'a> {
    pub apps: Option<&'a AppIndex>,
    pub usage: Option<&'a Maps>,
    /// Unix seconds, for scores that decay.
    pub now: i64,
}

impl Ranking<'_> {
    /// No applications and no usage. Searches that do not rank by usage use it.
    #[cfg(test)]
    pub(crate) const fn none() -> Ranking<'static> {
        Ranking {
            apps: None,
            usage: None,
            now: 0,
        }
    }
}

/// How often a search that was interrupted by mistake is started again.
const MAX_RESTARTS: usize = 20;

pub(crate) enum Outcome {
    Done(Found),
    Cancelled,
}

/// Runs a search. `partial` gets the name matches as soon as they are known. A meaning
/// model that is already loaded answers in a few ms, so its hits are merged in before the
/// next list is sent, and the list does not reorder in front of the user. While it has to
/// load, names with contents are sent first. Photos are looked for last, so they never
/// hold up the files, and nothing waits for the photo model.
///
/// An interrupt meant for an older search can land just after that search ended and hit
/// this one instead. So a search that was interrupted while `cancelled` is still false
/// is run again.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run(
    names: &NameIndex,
    conn: &Connection,
    query: &str,
    limit: usize,
    home: Option<&Path>,
    meaning: Option<&MeaningSearch<'_>>,
    photos: Option<&PhotoSearch<'_>>,
    ranking: &Ranking<'_>,
    cancelled: &(dyn Fn() -> bool + Sync),
    partial: &mut dyn FnMut(Vec<ResultItem>, Vec<AppItem>),
) -> Result<Outcome> {
    let parsed = filters::parse(query);
    // An interrupt meant for an older search can land here too.
    let mut attempts = 1;
    let filter = loop {
        match prepare_filter(conn, &parsed.filters, home) {
            Ok(filter) => break filter,
            Err(_) if cancelled() => return Ok(Outcome::Cancelled),
            Err(_) if attempts < FILTER_ATTEMPTS => attempts += 1,
            Err(e) => return Err(e),
        }
    };
    let text = parsed.text.as_str();
    if let Some(filter) = filter.as_ref().filter(|_| !has_words(text)) {
        return filter_only(names, filter, limit, cancelled);
    }
    run_with(
        names,
        conn,
        text,
        limit,
        filter.as_ref(),
        meaning,
        photos,
        ranking,
        cancelled,
        partial,
        &|| keywords::search(conn, text, limit, filter.as_ref()),
    )
}

/// The filters of a query, prepared, or None if it has none.
fn prepare_filter(
    conn: &Connection,
    filters: &Filters,
    home: Option<&Path>,
) -> Result<Option<Prepared>> {
    if filters.is_empty() {
        return Ok(None);
    }
    Ok(Some(filters.prepare(conn, home, now_seconds())?))
}

pub(crate) fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// True if the text has a letter or a digit. Without one, only the filters can match.
fn has_words(text: &str) -> bool {
    text.chars().any(char::is_alphanumeric)
}

/// A query of filters only: the newest files that pass them. No photos.
fn filter_only(
    names: &NameIndex,
    filter: &Prepared,
    limit: usize,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Outcome> {
    let items: Vec<ResultItem> = names
        .matching(filter, limit)
        .into_iter()
        .filter_map(|hit| {
            to_item(&Merged {
                name: Some(hit),
                keyword: None,
                meaning: None,
                reason: Reason::Filter,
                visual: None,
                also: Vec::new(),
            })
        })
        .collect();
    if cancelled() {
        return Ok(Outcome::Cancelled);
    }
    Ok(Outcome::Done(Found {
        items,
        photos: Vec::new(),
        apps: Vec::new(),
    }))
}

type KeywordSearch<'a> = &'a dyn Fn() -> Result<Vec<keywords::KeywordHit>>;

#[allow(clippy::too_many_arguments)]
fn run_with(
    names: &NameIndex,
    conn: &Connection,
    query: &str,
    limit: usize,
    filter: Option<&Prepared>,
    meaning: Option<&MeaningSearch<'_>>,
    photos: Option<&PhotoSearch<'_>>,
    ranking: &Ranking<'_>,
    cancelled: &(dyn Fn() -> bool + Sync),
    partial: &mut dyn FnMut(Vec<ResultItem>, Vec<AppItem>),
    keyword_search: KeywordSearch<'_>,
) -> Result<Outcome> {
    // Quotes mean "this exact text" for keywords. Names are matched without them.
    let name_query = query.replace('"', "");
    // Applications are offered only when no filter is in the query.
    let apps = match (ranking.apps, filter) {
        (Some(index), None) => app_items(index, &name_query, ranking),
        _ => Vec::new(),
    };
    let mut name_hits = names.search(&name_query, limit, filter, cancelled);
    if let Some(usage) = ranking.usage {
        reorder_by_usage(&mut name_hits, &usage.files, ranking.now);
    }
    if cancelled() {
        return Ok(Outcome::Cancelled);
    }
    partial(
        items(merge(name_hits.clone(), Vec::new(), Vec::new(), limit)),
        apps.clone(),
    );
    let mut restarts = 0;
    let keyword_hits = loop {
        match keyword_search() {
            Ok(hits) => break hits,
            Err(Error::Cancelled) if cancelled() => return Ok(Outcome::Cancelled),
            Err(Error::Cancelled) if restarts < MAX_RESTARTS => restarts += 1,
            Err(Error::Cancelled) => {
                return Err(Error::Invalid(
                    "the search kept being interrupted".to_string(),
                ));
            }
            Err(e) => return Err(e),
        }
    };
    if cancelled() {
        return Ok(Outcome::Cancelled);
    }
    let photos = photos.filter(|p| photos_will_follow(p, conn, query, filter));
    let meaning = meaning.filter(|m| meaning_will_follow(m, conn, query));
    let only = (meaning.is_some() || photos.is_some())
        .then(|| filter.map(|f| names.ids_matching(f)))
        .flatten();
    let mut meaning_hits = Vec::new();
    if let Some(meaning) = meaning {
        if !meaning.model.is_loaded() {
            // Names and contents are shown while the model loads. The photo model loads
            // at the same time, so that photos are not later for it.
            let first = merge(name_hits.clone(), keyword_hits.clone(), Vec::new(), limit);
            partial(items(first), apps.clone());
            if let Some(photos) = photos {
                photos.model.warm_up();
            }
        }
        let count = limit.min(MAX_MEANING);
        match search_meaning(
            meaning,
            conn,
            query,
            count,
            only.as_ref(),
            filter,
            cancelled,
        ) {
            Some(hits) => meaning_hits = hits,
            None => return Ok(Outcome::Cancelled),
        }
    }
    let Some(photos) = photos else {
        let items = items(merge(name_hits, keyword_hits, meaning_hits, limit));
        return Ok(Outcome::Done(Found {
            items,
            photos: Vec::new(),
            apps,
        }));
    };
    // Names and contents are shown now, as they were before pictures were looked at. Photos
    // come when the model has answered.
    partial(
        items(merge(
            name_hits.clone(),
            keyword_hits.clone(),
            meaning_hits.clone(),
            limit,
        )),
        apps.clone(),
    );
    let Some(hits) = search_photos(photos, conn, query, limit, only.as_ref(), filter, cancelled)
    else {
        return Ok(Outcome::Cancelled);
    };
    // The visual list is taken as it is here, before anything is removed from it.
    let visual: Vec<Visual> = hits
        .iter()
        .map(|hit| Visual {
            id: hit.file.id,
            score: hit.score,
        })
        .collect();
    let items = items(merge_with_visual(
        name_hits,
        keyword_hits,
        meaning_hits,
        &visual,
        limit,
    ));
    // A picture in the results is not shown again as a photo. One cut from the results by
    // `limit` is still a photo.
    let shown: HashSet<i64> = items.iter().map(|item| item.id).collect();
    let photos = hits
        .iter()
        .filter(|hit| !shown.contains(&hit.file.id))
        .map(photo_item)
        .collect();
    Ok(Outcome::Done(Found {
        items,
        photos,
        apps,
    }))
}

/// The applications for a query, best first, with their name highlights.
fn app_items(index: &AppIndex, query: &str, ranking: &Ranking<'_>) -> Vec<AppItem> {
    let usage = ranking.usage.map(|m| &m.apps);
    let empty = std::collections::HashMap::new();
    index
        .search(query, usage.unwrap_or(&empty), ranking.now, MAX_APPS)
        .into_iter()
        .map(|hit| AppItem {
            name_parts: parts(&hit.name, &hit.matched),
            id: hit.id,
            name: hit.name,
            comment: hit.comment,
            icon: hit.icon,
        })
        .collect()
}

/// Moves hits of the same tier so that the most opened come first. Hits of different
/// tiers keep their places, and so do hits with equal scores (the sort is stable).
fn reorder_by_usage(
    hits: &mut [NameHit],
    usage: &std::collections::HashMap<String, Usage>,
    now: i64,
) {
    if usage.is_empty() {
        return;
    }
    let score = |hit: &NameHit| usage.get(&hit.path).map_or(0.0, |u| u.score_at(now));
    let mut start = 0;
    while start < hits.len() {
        let tier = hits[start].tier;
        let len = hits[start..].iter().take_while(|h| h.tier == tier).count();
        hits[start..start + len].sort_by(|a, b| score(b).total_cmp(&score(a)));
        start += len;
    }
}

/// True if passages are worth looking at: the text may be a description and is not quoted
/// (quotes mean "this exact text"), the model's files are there, and there are vectors.
fn meaning_will_follow(meaning: &MeaningSearch<'_>, conn: &Connection, query: &str) -> bool {
    !query.contains('"')
        && is_description(query)
        && meaning.model.installed()
        && (0..ATTEMPTS).any(|_| meaning.index.refresh(conn).is_ok())
        && !meaning.index.is_empty()
}

/// The files found by meaning, best first. None if the search was cancelled. As for photos,
/// a failure of the model gives no hits, is remembered for `status`, and never fails the
/// search.
fn search_meaning(
    meaning: &MeaningSearch<'_>,
    conn: &Connection,
    query: &str,
    limit: usize,
    only: Option<&HashSet<i64>>,
    filter: Option<&Prepared>,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<Vec<MeaningHit>> {
    let vector = match meaning.model.embed(query, cancelled) {
        Ok(Some(vector)) => {
            meaning.failed.store(false, Ordering::Relaxed);
            vector
        }
        Ok(None) => return None,
        Err(QueryModelError::NotInstalled) => return Some(Vec::new()),
        Err(QueryModelError::Failed(_)) => {
            meaning.failed.store(true, Ordering::Relaxed);
            return Some(Vec::new());
        }
    };
    for _ in 0..ATTEMPTS {
        let found = meaning
            .index
            .search(conn, &vector, limit, MIN_MEANING_SCORE, only, cancelled)
            .and_then(|mut hits| {
                if let Some(filter) = filter {
                    // The file may have moved since the names were read.
                    hits.retain(|h| filter.matches(&h.file.path, h.file.kind, h.file.mtime_ns));
                }
                meaning_hits(conn, hits)
            });
        if cancelled() {
            return None;
        }
        // An error is most likely an interrupt meant for an older search: try again.
        if let Ok(found) = found {
            return Some(found);
        }
    }
    Some(Vec::new())
}

/// Each hit with the text that is shown for it. A passage that was rewritten in the
/// meantime is left out.
fn meaning_hits(conn: &Connection, hits: Vec<PassageHit>) -> Result<Vec<MeaningHit>> {
    let mut out = Vec::with_capacity(hits.len());
    for hit in hits {
        let passage = match passages::text_of(conn, hit.passage_id) {
            Ok(passage) if passage.file_id == hit.file.id => passage,
            Ok(_) | Err(Error::NotFound(_) | Error::Invalid(_)) => continue,
            Err(e) => return Err(e),
        };
        let shown = passages::snippet(&passage);
        out.push(MeaningHit {
            file: hit.file,
            line: shown.line,
            page: passage.page.and_then(|p| u32::try_from(p).ok()),
            heading: passage.heading,
            snippet: shown.text,
        });
    }
    Ok(out)
}

/// True if photos are worth looking at: the text may be a description, the model's files
/// are there, and there are photos with vectors.
fn photos_will_follow(
    photos: &PhotoSearch<'_>,
    conn: &Connection,
    query: &str,
    filter: Option<&Prepared>,
) -> bool {
    is_description(&photo_text(query))
        && filter.is_none_or(Prepared::may_match_images)
        && photos.model.installed()
        && refreshed(photos.index, conn)
        && !photos.index.is_empty()
}

/// Brings the index up to date. An interrupt for an older search may hit the first try.
fn refreshed(index: &PhotoIndex, conn: &Connection) -> bool {
    (0..ATTEMPTS).any(|_| index.refresh(conn).is_ok())
}

/// Quotes mean "this exact text" for keywords. They mean nothing to a picture.
fn photo_text(query: &str) -> String {
    query.replace('"', "")
}

/// The photos for a query. None if the search was cancelled. A failure of the model
/// gives no photos and is remembered for `status`. It never fails the search.
fn search_photos(
    photos: &PhotoSearch<'_>,
    conn: &Connection,
    query: &str,
    limit: usize,
    only: Option<&HashSet<i64>>,
    filter: Option<&Prepared>,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<Vec<PhotoHit>> {
    let vector = match photos.model.embed(&photo_text(query), cancelled) {
        Ok(Some(vector)) => {
            photos.failed.store(false, Ordering::Relaxed);
            vector
        }
        Ok(None) => return None,
        Err(QueryModelError::NotInstalled) => return Some(Vec::new()),
        Err(QueryModelError::Failed(_)) => {
            photos.failed.store(true, Ordering::Relaxed);
            return Some(Vec::new());
        }
    };
    let count = limit.min(MAX_PHOTOS);
    for _ in 0..ATTEMPTS {
        match photos
            .index
            .search(conn, &vector, count, MIN_PHOTO_SCORE, None, only, cancelled)
        {
            Ok(mut hits) => {
                if let Some(filter) = filter {
                    // The file may have moved since the names were read.
                    hits.retain(|h| filter.matches(&h.file.path, h.file.kind, h.file.mtime_ns));
                }
                return if cancelled() { None } else { Some(hits) };
            }
            // An interrupt meant for an older search can land here. If this search is
            // still the newest, it is tried again.
            Err(_) if cancelled() => return None,
            Err(_) => {}
        }
    }
    Some(Vec::new())
}

pub(crate) fn photo_item(hit: &PhotoHit) -> ResultItem {
    ResultItem {
        id: hit.file.id,
        path: hit.file.path.clone(),
        name: hit.file.name.clone(),
        kind: hit.file.kind.as_str().to_string(),
        modified: hit.file.mtime_ns.div_euclid(1_000_000_000),
        name_parts: vec![Part::plain(hit.file.name.clone())],
        snippet_parts: Vec::new(),
        line: None,
        page: None,
        heading: None,
        reason: Reason::LooksLike,
        score: Some(hit.score),
        also: Vec::new(),
    }
}

fn items(merged: Vec<crate::merge::Merged>) -> Vec<ResultItem> {
    merged.iter().filter_map(to_item).collect()
}

#[cfg(test)]
mod eval;

#[cfg(test)]
pub(crate) mod tests {
    mod blend;
    mod meaning;

    use super::*;
    use std::fs;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use spotcast_core::scan::{ScanOptions, Scanner};
    use spotcast_core::text::TextHandler;
    use spotcast_core::{ChangeSink, Database, Queue, Step, SystemClock, folders};
    use spotcast_proto::Reason;

    pub(crate) struct NoBattery;

    impl spotcast_core::PowerSource for NoBattery {
        fn on_battery(&self) -> bool {
            false
        }
    }

    /// A temp database with the files below `root` scanned and their text indexed.
    pub(crate) struct Indexed {
        pub _dir: tempfile::TempDir,
        pub db: Arc<Database>,
        pub names: Arc<NameIndex>,
    }

    pub(crate) fn index(files: &[(&str, &str)]) -> Indexed {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        for (name, text) in files {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        fs::create_dir_all(&root).unwrap();
        let db = Arc::new(Database::open(&dir.path().join("spotcast.db")).unwrap());
        let names = Arc::new(NameIndex::new());
        let scanner = Scanner::new(db.clone(), names.clone() as Arc<dyn ChangeSink>);
        let folder = db.write(|tx| folders::add(tx, &root)).unwrap();
        scanner
            .scan_folder(&folder, &ScanOptions::default(), &AtomicBool::new(false))
            .unwrap();
        let queue = Queue::new(
            db.clone(),
            vec![Arc::new(TextHandler::new(db.clone()))],
            Arc::new(NoBattery),
            Arc::new(SystemClock),
        )
        .unwrap();
        while matches!(queue.run_once().unwrap(), Step::Ran { .. }) {}
        Indexed {
            _dir: dir,
            db,
            names,
        }
    }

    fn search(ix: &Indexed, query: &str, limit: usize) -> Vec<ResultItem> {
        let conn = ix.db.reader().unwrap();
        let mut partials = 0;
        let outcome = run(
            &ix.names,
            &conn,
            query,
            limit,
            None,
            None,
            None,
            &Ranking::none(),
            &|| false,
            &mut |_, _| {
                partials += 1;
            },
        )
        .unwrap();
        assert_eq!(partials, 1);
        match outcome {
            Outcome::Done(found) => found.items,
            Outcome::Cancelled => panic!("cancelled"),
        }
    }

    #[test]
    fn names_and_contents_are_found_and_merged() {
        let ix = index(&[
            ("quarterly.txt", "revenue grew"),
            ("notes.txt", "the quarterly numbers look fine"),
            ("other.txt", "nothing here"),
        ]);
        let items = search(&ix, "quarterly", 10);
        let found: Vec<(&str, Reason)> =
            items.iter().map(|i| (i.name.as_str(), i.reason)).collect();
        assert_eq!(
            found,
            [
                ("quarterly.txt", Reason::Name),
                ("notes.txt", Reason::Contents)
            ]
        );
        assert_eq!(items[1].line, Some(1));
        assert!(items[1].snippet_parts.iter().any(|p| p.hit));
    }

    #[test]
    fn a_quoted_phrase_is_also_searched_by_name_without_the_quotes() {
        let ix = index(&[
            ("red fox.txt", "unrelated"),
            ("story.txt", "the red fox jumped"),
            ("fox red.txt", "unrelated"),
        ]);
        let items = search(&ix, "\"red fox\"", 10);
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names[0], "red fox.txt");
        assert!(names.contains(&"story.txt"));
    }

    #[test]
    fn a_cancelled_search_says_so_and_sends_no_partial_results() {
        let ix = index(&[("a.txt", "hello")]);
        let conn = ix.db.reader().unwrap();
        let mut partials = 0;
        let outcome = run(
            &ix.names,
            &conn,
            "hello",
            5,
            None,
            None,
            None,
            &Ranking::none(),
            &|| true,
            &mut |_, _| partials += 1,
        )
        .unwrap();
        assert!(matches!(outcome, Outcome::Cancelled));
        assert_eq!(partials, 0);
    }

    #[test]
    fn an_interrupt_that_hit_the_newest_search_runs_it_again() {
        let ix = index(&[("a.txt", "hello world")]);
        let conn = ix.db.reader().unwrap();
        let calls = std::cell::Cell::new(0);
        let outcome = run_with(
            &ix.names,
            &conn,
            "hello",
            5,
            None,
            None,
            None,
            &Ranking::none(),
            &|| false,
            &mut |_, _| {},
            &|| {
                calls.set(calls.get() + 1);
                if calls.get() < 3 {
                    Err(Error::Cancelled)
                } else {
                    keywords::search(&conn, "hello", 5, None)
                }
            },
        )
        .unwrap();
        assert_eq!(calls.get(), 3);
        let Outcome::Done(found) = outcome else {
            panic!("cancelled")
        };
        assert_eq!(found.items.len(), 1);
    }

    #[test]
    fn an_interrupt_that_always_comes_back_ends_in_an_error() {
        let ix = index(&[("a.txt", "hello world")]);
        let conn = ix.db.reader().unwrap();
        let result = run_with(
            &ix.names,
            &conn,
            "hello",
            5,
            None,
            None,
            None,
            &Ranking::none(),
            &|| false,
            &mut |_, _| {},
            &|| Err(Error::Cancelled),
        );
        assert!(matches!(result, Err(Error::Invalid(_))));
    }

    #[test]
    fn an_interrupt_after_the_search_was_replaced_gives_cancelled() {
        let ix = index(&[("a.txt", "hello world")]);
        let replaced = AtomicBool::new(false);
        let conn = ix.db.reader().unwrap();
        let outcome = run_with(
            &ix.names,
            &conn,
            "hello",
            5,
            None,
            None,
            None,
            &Ranking::none(),
            &|| replaced.load(Ordering::SeqCst),
            &mut |_, _| replaced.store(true, Ordering::SeqCst),
            &|| Err(Error::Cancelled),
        )
        .unwrap();
        assert!(matches!(outcome, Outcome::Cancelled));
    }

    #[test]
    fn a_real_interrupt_leaves_the_connection_usable() {
        let ix = index(&[("a.txt", "hello world")]);
        let conn = ix.db.reader().unwrap();
        conn.get_interrupt_handle().interrupt();
        // With no statement running, the interrupt is forgotten or ends the next search.
        // Either way, one more search works.
        let first = keywords::search(&conn, "hello", 5, None);
        assert!(matches!(first, Ok(_) | Err(Error::Cancelled)));
        assert_eq!(keywords::search(&conn, "hello", 5, None).unwrap().len(), 1);
    }

    // Photos ------------------------------------------------------------------------

    use crate::query_model::{QueryModel, TextModel, TextModelSource};
    use spotcast_core::photos::{self, PhotoData};
    use spotcast_core::vectors::Quantized;
    use std::sync::Mutex;
    use std::time::Duration;

    const PHOTO_MODEL: &str = "test-model";

    /// Gives every query the same vector. Can be made to fail or to wait.
    struct FakeText {
        installed: AtomicBool,
        fail: AtomicBool,
        open: Mutex<bool>,
        changed: std::sync::Condvar,
    }

    impl FakeText {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                installed: AtomicBool::new(true),
                fail: AtomicBool::new(false),
                open: Mutex::new(true),
                changed: std::sync::Condvar::new(),
            })
        }
        fn set_open(&self, open: bool) {
            *self.open.lock().unwrap() = open;
            self.changed.notify_all();
        }
    }

    struct FakeTextModel;

    impl TextModel for FakeTextModel {
        fn embed(&mut self, _text: &str) -> std::result::Result<Vec<f32>, String> {
            Ok(vec![1.0, 0.0])
        }
    }

    impl TextModelSource for Arc<FakeText> {
        fn installed(&self) -> bool {
            self.installed.load(Ordering::SeqCst)
        }
        fn load(&self) -> std::result::Result<Box<dyn TextModel>, String> {
            let mut open = self.open.lock().unwrap();
            while !*open {
                open = self.changed.wait(open).unwrap();
            }
            if self.fail.load(Ordering::SeqCst) {
                return Err("no".into());
            }
            Ok(Box::new(FakeTextModel))
        }
    }

    struct PhotoFixture {
        ix: Indexed,
        text: Arc<FakeText>,
        model: QueryModel,
        index: PhotoIndex,
        failed: AtomicBool,
    }

    /// Photos with these angles in a plane: the query vector is at angle 0.
    fn photo_fixture(photos_at: &[(&str, f32)]) -> PhotoFixture {
        let ix = index(&[("quarterly.txt", "revenue grew")]);
        for (name, angle) in photos_at {
            ix.db
                .write(|tx| {
                    let folder: i64 = tx.query_row("SELECT id FROM folders", [], |r| r.get(0))?;
                    tx.execute(
                        "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                         VALUES (?1, ?2, ?3, 'image', 1, 5000000000)",
                        (folder, format!("/pics/{name}"), name),
                    )?;
                    let id = tx.last_insert_rowid();
                    let data = PhotoData {
                        width: 300,
                        height: 200,
                        hash: vec![1],
                        thumbnail: None,
                        vector: Quantized::from_unit(&[angle.cos(), angle.sin()]),
                    };
                    photos::save(tx, id, PHOTO_MODEL, &data)
                })
                .unwrap();
        }
        let text = FakeText::new();
        let model = QueryModel::new(Arc::new(text.clone()), Duration::from_secs(3600));
        PhotoFixture {
            ix,
            text,
            model,
            index: PhotoIndex::new(PHOTO_MODEL),
            failed: AtomicBool::new(false),
        }
    }

    impl PhotoFixture {
        fn run(
            &self,
            query: &str,
            limit: usize,
            cancelled: &(dyn Fn() -> bool + Sync),
        ) -> (Outcome, Vec<usize>) {
            let conn = self.ix.db.reader().unwrap();
            let photo_search = PhotoSearch {
                index: &self.index,
                model: &self.model,
                failed: &self.failed,
            };
            let mut partial_sizes = Vec::new();
            let outcome = run(
                &self.ix.names,
                &conn,
                query,
                limit,
                None,
                None,
                Some(&photo_search),
                &Ranking::none(),
                cancelled,
                &mut |items, _| partial_sizes.push(items.len()),
            )
            .unwrap();
            (outcome, partial_sizes)
        }

        fn photo_names(&self, query: &str, limit: usize) -> Vec<String> {
            match self.run(query, limit, &|| false).0 {
                Outcome::Done(found) => found.photos.into_iter().map(|p| p.name).collect(),
                Outcome::Cancelled => panic!("cancelled"),
            }
        }
    }

    #[test]
    fn photos_come_after_names_and_contents_and_best_first() {
        let f = photo_fixture(&[
            ("far.jpg", 1.4),
            ("near.jpg", 0.1),
            ("best.jpg", 0.0),
            ("mid.jpg", 0.9),
        ]);
        let (outcome, partials) = f.run("quarterly", 10, &|| false);
        // Names, then names with contents because photos follow.
        assert_eq!(partials.len(), 2);
        let Outcome::Done(found) = outcome else {
            panic!("cancelled")
        };
        assert_eq!(found.items.len(), 1);
        let names: Vec<&str> = found.photos.iter().map(|p| p.name.as_str()).collect();
        // cos(1.4) = 0.17 is above the minimum score, so far.jpg stays.
        assert_eq!(names, ["best.jpg", "near.jpg", "mid.jpg", "far.jpg"]);
        assert!(found.photos.iter().all(|p| p.reason == Reason::LooksLike));
        assert!(found.photos[0].score.unwrap() > 0.99);
        assert_eq!(found.photos[0].modified, 5);
    }

    #[test]
    fn photos_below_the_minimum_score_are_left_out() {
        let f = photo_fixture(&[("ok.jpg", 1.2), ("low.jpg", 1.5), ("away.jpg", 3.0)]);
        // cos(1.2) = 0.36, cos(1.5) = 0.07, cos(3.0) < 0.
        assert_eq!(f.photo_names("quarterly", 10), ["ok.jpg"]);
    }

    #[test]
    fn the_limit_applies_to_photos_and_at_most_24_come() {
        let many: Vec<(String, f32)> = (0..40)
            .map(|i| (format!("p{i:02}.jpg"), i as f32 * 0.01))
            .collect();
        let refs: Vec<(&str, f32)> = many.iter().map(|(n, a)| (n.as_str(), *a)).collect();
        let f = photo_fixture(&refs);
        assert_eq!(
            f.photo_names("quarterly", 3),
            ["p00.jpg", "p01.jpg", "p02.jpg"]
        );
        assert_eq!(f.photo_names("quarterly", 200).len(), MAX_PHOTOS);
    }

    #[test]
    fn text_that_is_not_a_description_does_not_look_for_photos() {
        let f = photo_fixture(&[("a.jpg", 0.0)]);
        for query in ["setup.exe", "ab", "123", "--help", "src/main"] {
            let (outcome, partials) = f.run(query, 10, &|| false);
            assert_eq!(partials.len(), 1, "{query}");
            let Outcome::Done(found) = outcome else {
                panic!("cancelled")
            };
            assert!(found.photos.is_empty(), "{query}");
        }
        // The model was never asked, so it was never loaded.
        assert!(!f.model.is_loaded());
    }

    #[test]
    fn without_the_model_or_photo_vectors_the_second_reply_is_already_complete() {
        let f = photo_fixture(&[("a.jpg", 0.0)]);
        f.text.installed.store(false, Ordering::SeqCst);
        let (outcome, partials) = f.run("quarterly", 10, &|| false);
        assert_eq!(partials.len(), 1);
        assert!(matches!(outcome, Outcome::Done(found) if found.photos.is_empty()));

        let empty = photo_fixture(&[]);
        let (_, partials) = empty.run("quarterly", 10, &|| false);
        assert_eq!(partials.len(), 1);
    }

    #[test]
    fn a_failing_model_gives_no_photos_but_the_search_works() {
        let f = photo_fixture(&[("a.jpg", 0.0)]);
        f.text.fail.store(true, Ordering::SeqCst);
        let (outcome, partials) = f.run("quarterly", 10, &|| false);
        assert_eq!(partials.len(), 2);
        let Outcome::Done(found) = outcome else {
            panic!("cancelled")
        };
        assert_eq!(found.items.len(), 1);
        assert!(found.photos.is_empty());
        assert!(f.failed.load(Ordering::SeqCst));
    }

    #[test]
    fn a_cancelled_search_does_not_wait_for_the_model_and_names_came_first() {
        let f = photo_fixture(&[("a.jpg", 0.0)]);
        f.text.set_open(false);
        let started = std::time::Instant::now();
        let (outcome, partials) = f.run("quarterly", 10, &|| {
            started.elapsed() > Duration::from_millis(50)
        });
        assert!(matches!(outcome, Outcome::Cancelled));
        // Names, and names with contents, were sent before the model was waited for.
        assert_eq!(partials.len(), 2);
        assert!(started.elapsed() < Duration::from_secs(5));
        f.text.set_open(true);
    }
    #[test]
    fn usage_reorders_only_within_a_tier() {
        use spotcast_core::files::FileKind;
        use spotcast_core::names::{NameHit, NameTier};
        use spotcast_core::usage::Usage;
        let hit = |path: &str, tier: NameTier| NameHit {
            id: 0,
            path: path.to_string(),
            name: path.to_string(),
            kind: FileKind::Text,
            mtime_ns: 0,
            tier,
            score: 0,
            matched: Vec::new(),
        };
        let mut hits = vec![
            hit("/d/prefix-a", NameTier::Prefix),
            hit("/d/prefix-b", NameTier::Prefix),
            hit("/d/word", NameTier::WordPrefix),
        ];
        let mut usage = std::collections::HashMap::new();
        usage.insert(
            "/d/prefix-b".to_string(),
            Usage {
                score: 5.0,
                used_at: 100,
            },
        );
        usage.insert(
            "/d/word".to_string(),
            Usage {
                score: 500.0,
                used_at: 100,
            },
        );
        reorder_by_usage(&mut hits, &usage, 100);
        let paths: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
        // The word-start hit is opened far more, but stays after the prefix hits.
        assert_eq!(paths, ["/d/prefix-b", "/d/prefix-a", "/d/word"]);

        // With no usage, nothing moves.
        let mut same = hits.clone();
        reorder_by_usage(&mut same, &std::collections::HashMap::new(), 100);
        assert_eq!(same, hits);
    }
}
