//! One search: names first, then keywords, merged.

use rusqlite::Connection;
use spotcast_core::keywords;
use spotcast_core::names::NameIndex;
use spotcast_core::{Error, Result};
use spotcast_proto::ResultItem;

use crate::merge::{merge, to_item};

/// How often a search that was interrupted by mistake is started again.
const MAX_RESTARTS: usize = 20;

pub(crate) enum Outcome {
    Done(Vec<ResultItem>),
    Cancelled,
}

/// Runs a search. `partial` gets the name matches as soon as they are known.
///
/// An interrupt meant for an older search can land just after that search ended and hit
/// this one instead. So a search that was interrupted while `cancelled` is still false
/// is run again.
pub(crate) fn run(
    names: &NameIndex,
    conn: &Connection,
    query: &str,
    limit: usize,
    cancelled: &(dyn Fn() -> bool + Sync),
    partial: &mut dyn FnMut(Vec<ResultItem>),
) -> Result<Outcome> {
    run_with(names, query, limit, cancelled, partial, &|| {
        keywords::search(conn, query, limit)
    })
}

type KeywordSearch<'a> = &'a dyn Fn() -> Result<Vec<keywords::KeywordHit>>;

fn run_with(
    names: &NameIndex,
    query: &str,
    limit: usize,
    cancelled: &(dyn Fn() -> bool + Sync),
    partial: &mut dyn FnMut(Vec<ResultItem>),
    keyword_search: KeywordSearch<'_>,
) -> Result<Outcome> {
    // Quotes mean "this exact text" for keywords. Names are matched without them.
    let name_query = query.replace('"', "");
    let name_hits = names.search(&name_query, limit, cancelled);
    if cancelled() {
        return Ok(Outcome::Cancelled);
    }
    partial(items(merge(name_hits.clone(), Vec::new(), limit)));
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
    Ok(Outcome::Done(items(merge(name_hits, keyword_hits, limit))))
}

fn items(merged: Vec<crate::merge::Merged>) -> Vec<ResultItem> {
    merged.iter().filter_map(to_item).collect()
}

#[cfg(test)]
pub(crate) mod tests {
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
            vec![Arc::new(TextHandler)],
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
        let outcome = run(&ix.names, &conn, query, limit, &|| false, &mut |_| {
            partials += 1;
        })
        .unwrap();
        assert_eq!(partials, 1);
        match outcome {
            Outcome::Done(items) => items,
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
        let outcome = run(&ix.names, &conn, "hello", 5, &|| true, &mut |_| {
            partials += 1
        })
        .unwrap();
        assert!(matches!(outcome, Outcome::Cancelled));
        assert_eq!(partials, 0);
    }

    #[test]
    fn an_interrupt_that_hit_the_newest_search_runs_it_again() {
        let ix = index(&[("a.txt", "hello world")]);
        let conn = ix.db.reader().unwrap();
        let calls = std::cell::Cell::new(0);
        let outcome = run_with(&ix.names, "hello", 5, &|| false, &mut |_| {}, &|| {
            calls.set(calls.get() + 1);
            if calls.get() < 3 {
                Err(Error::Cancelled)
            } else {
                keywords::search(&conn, "hello", 5)
            }
        })
        .unwrap();
        assert_eq!(calls.get(), 3);
        let Outcome::Done(items) = outcome else {
            panic!("cancelled")
        };
        assert_eq!(items.len(), 1);
    }

    #[test]
    fn an_interrupt_that_always_comes_back_ends_in_an_error() {
        let ix = index(&[("a.txt", "hello world")]);
        let result = run_with(&ix.names, "hello", 5, &|| false, &mut |_| {}, &|| {
            Err(Error::Cancelled)
        });
        assert!(matches!(result, Err(Error::Invalid(_))));
    }

    #[test]
    fn an_interrupt_after_the_search_was_replaced_gives_cancelled() {
        let ix = index(&[("a.txt", "hello world")]);
        let replaced = AtomicBool::new(false);
        let outcome = run_with(
            &ix.names,
            "hello",
            5,
            &|| replaced.load(Ordering::SeqCst),
            &mut |_| replaced.store(true, Ordering::SeqCst),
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
        let first = keywords::search(&conn, "hello", 5);
        assert!(matches!(first, Ok(_) | Err(Error::Cancelled)));
        assert_eq!(keywords::search(&conn, "hello", 5).unwrap().len(), 1);
    }
}
