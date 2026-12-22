//! Search by meaning, with a fake text model: every query is at angle 0, and each file's
//! passage is at an angle given by the test.

use std::cell::RefCell;

use spotcast_core::embed;

use super::*;
use crate::passage_index::PassageIndex;

const PASSAGE_MODEL: &str = "test-passages";
/// Angles whose cosine is clearly above and clearly below the minimum score.
const NEAR: f32 = 0.1;
const FAR: f32 = 1.55;

struct Fixture {
    ix: Indexed,
    text: Arc<FakeText>,
    model: QueryModel,
    index: PassageIndex,
    failed: AtomicBool,
}

/// What one search sent: the partial lists, then the final one.
struct Run {
    partials: Vec<Vec<ResultItem>>,
    items: Vec<ResultItem>,
}

fn names(items: &[ResultItem]) -> Vec<&str> {
    items.iter().map(|i| i.name.as_str()).collect()
}

/// Indexes the files. A file with an angle gets one passage per section, with that vector.
fn fixture(files: &[(&str, &str, Option<f32>)]) -> Fixture {
    let texts: Vec<(&str, &str)> = files.iter().map(|&(n, t, _)| (n, t)).collect();
    let ix = index(&texts);
    for &(name, _, angle) in files {
        let Some(angle) = angle else { continue };
        ix.db
            .write(|tx| {
                let id: i64 = tx.query_row(
                    "SELECT id FROM files WHERE path LIKE '%' || ?1",
                    [name.rsplit('/').next().unwrap_or(name)],
                    |r| r.get(0),
                )?;
                let sections = embed::sections_of(tx, id)?;
                let ids: Vec<i64> = sections.iter().map(|s| s.id).collect();
                let cuts: Vec<_> = sections
                    .iter()
                    .map(|s| (s.id, std::iter::once(0..s.text.len()).collect::<Vec<_>>()))
                    .collect();
                assert!(embed::save_passages(tx, id, PASSAGE_MODEL, &ids, &cuts)?);
                let vector = Quantized::from_unit(&[angle.cos(), angle.sin()]).unwrap();
                for passage in embed::pending_ids(tx, PASSAGE_MODEL, id, 0, 100)? {
                    embed::save_vectors(tx, PASSAGE_MODEL, &[(passage, vector.clone())])?;
                }
                Ok(())
            })
            .unwrap();
    }
    let text = FakeText::new();
    let model = QueryModel::new(Arc::new(text.clone()), Duration::from_secs(3600));
    Fixture {
        ix,
        text,
        model,
        index: PassageIndex::new(PASSAGE_MODEL),
        failed: AtomicBool::new(false),
    }
}

impl Fixture {
    fn search(&self) -> MeaningSearch<'_> {
        MeaningSearch {
            index: &self.index,
            model: &self.model,
            failed: &self.failed,
        }
    }

    fn run(&self, query: &str) -> Run {
        let conn = self.ix.db.reader().unwrap();
        let mut partials = Vec::new();
        let outcome = run(
            &self.ix.names,
            &conn,
            query,
            50,
            None,
            Some(&self.search()),
            None,
            &Ranking::none(),
            &|| false,
            &mut |items, _| partials.push(items),
        )
        .unwrap();
        let Outcome::Done(found) = outcome else {
            panic!("cancelled")
        };
        Run {
            partials,
            items: found.items,
        }
    }

    fn load(&self) {
        self.model.warm_up();
        let started = std::time::Instant::now();
        while !self.model.is_loaded() {
            assert!(started.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[test]
fn a_file_found_only_by_meaning_shows_a_line_of_its_passage() {
    let f = fixture(&[
        (
            "a.txt",
            "Title\r\n\r\nthe levain is fed every day\r\nand rises slowly\r\n",
            Some(NEAR),
        ),
        ("b.txt", "nothing to do with it at all", Some(FAR)),
    ]);
    let run = f.run("sourdough starter");
    assert_eq!(names(&run.items), ["a.txt"]);
    let item = &run.items[0];
    assert_eq!(item.reason, Reason::Meaning);
    assert_eq!(
        item.snippet_parts,
        [Part::plain("the levain is fed every day")]
    );
    assert_eq!(item.line, Some(3));
    assert_eq!(item.name_parts, [Part::plain("a.txt")]);
}

#[test]
fn keyword_and_meaning_hits_are_one_list_and_exact_names_stay_on_top() {
    let f = fixture(&[
        ("sourdough", "unrelated words only here", None),
        ("both.txt", "my sourdough notes", Some(0.2)),
        (
            "meaning.txt",
            "feed the levain every single day",
            Some(NEAR),
        ),
    ]);
    let run = f.run("sourdough");
    assert_eq!(names(&run.items), ["sourdough", "both.txt", "meaning.txt"]);
    let reasons: Vec<Reason> = run.items.iter().map(|i| i.reason).collect();
    assert_eq!(reasons, [Reason::Name, Reason::Contents, Reason::Meaning]);
    // The keyword snippet stays, with its highlight.
    assert!(run.items[1].snippet_parts.iter().any(|p| p.hit));
}

#[test]
fn filters_narrow_meaning_hits() {
    let f = fixture(&[
        ("in/a.md", "feed the levain every single day", Some(NEAR)),
        ("out/b.txt", "feed the levain every single day", Some(NEAR)),
    ]);
    assert_eq!(names(&f.run("sourdough type:md").items), ["a.md"]);
    assert_eq!(names(&f.run("sourdough").items).len(), 2);
}

#[test]
fn quotes_and_code_looking_text_do_not_look_by_meaning() {
    let f = fixture(&[("a.txt", "feed the levain every single day", Some(NEAR))]);
    for query in [
        "\"sourdough starter\"",
        "starter \"bread\"",
        "main.rs",
        "a=b",
    ] {
        let run = f.run(query);
        assert!(run.items.is_empty(), "{query}");
        assert_eq!(run.partials.len(), 1, "{query}");
    }
    assert!(!f.model.is_loaded());
}

#[test]
fn without_the_model_or_vectors_nothing_is_loaded() {
    let f = fixture(&[("a.txt", "feed the levain every single day", Some(NEAR))]);
    f.text.installed.store(false, Ordering::SeqCst);
    let run = f.run("sourdough");
    assert!(run.items.is_empty());
    assert_eq!(run.partials.len(), 1);

    let empty = fixture(&[("a.txt", "feed the levain every single day", None)]);
    assert_eq!(empty.run("sourdough").partials.len(), 1);
    assert!(!empty.model.is_loaded());
}

#[test]
fn a_failing_model_never_fails_the_search() {
    let f = fixture(&[("a.txt", "sourdough notes", Some(NEAR))]);
    f.text.fail.store(true, Ordering::SeqCst);
    let run = f.run("sourdough");
    assert_eq!(names(&run.items), ["a.txt"]);
    assert_eq!(run.items[0].reason, Reason::Contents);
    assert!(f.failed.load(Ordering::SeqCst));
}

#[test]
fn while_the_model_loads_names_and_contents_are_sent_first() {
    let f = fixture(&[
        ("words.txt", "sourdough notes", None),
        (
            "meaning.txt",
            "feed the levain every single day",
            Some(NEAR),
        ),
    ]);
    let cold = f.run("sourdough");
    assert_eq!(cold.partials.len(), 2);
    assert!(cold.partials[0].is_empty());
    assert_eq!(names(&cold.partials[1]), ["words.txt"]);
    assert_eq!(names(&cold.items), ["words.txt", "meaning.txt"]);
}

#[test]
fn a_loaded_model_answers_before_the_next_list_is_sent() {
    let f = fixture(&[
        ("words.txt", "sourdough notes", None),
        (
            "meaning.txt",
            "feed the levain every single day",
            Some(NEAR),
        ),
    ]);
    f.load();
    let warm = f.run("sourdough");
    // Only the names, then the whole list at once.
    assert_eq!(warm.partials.len(), 1);
    assert_eq!(names(&warm.items), ["words.txt", "meaning.txt"]);
}

#[test]
fn meaning_does_not_wait_for_the_photo_model() {
    let f = fixture(&[(
        "meaning.txt",
        "feed the levain every single day",
        Some(NEAR),
    )]);
    f.load();
    let photos = photo_fixture(&[("a.jpg", 0.0)]);
    // The photo model never finishes loading. Its index is read from the other database.
    photos.text.set_open(false);
    let photo_conn = photos.ix.db.reader().unwrap();
    photos.index.refresh(&photo_conn).unwrap();
    let conn = f.ix.db.reader().unwrap();
    // The vectors of one photo in this database too, so that photos are looked for.
    f.ix.db
        .write(|tx| {
            let folder: i64 = tx.query_row("SELECT id FROM folders", [], |r| r.get(0))?;
            tx.execute(
                "INSERT INTO files (folder_id, path, name, kind, size, mtime_ns) \
                 VALUES (?1, '/pics/x.jpg', 'x.jpg', 'image', 1, 1)",
                [folder],
            )?;
            let data = PhotoData {
                width: 1,
                height: 1,
                hash: vec![1],
                thumbnail: None,
                vector: Quantized::from_unit(&[1.0, 0.0]),
            };
            photos::save(tx, tx.last_insert_rowid(), PHOTO_MODEL, &data)
        })
        .unwrap();
    let index = PhotoIndex::new(PHOTO_MODEL);
    let photo_search = PhotoSearch {
        index: &index,
        model: &photos.model,
        failed: &photos.failed,
    };
    let sent = AtomicBool::new(false);
    let partials = RefCell::new(Vec::new());
    let outcome = run(
        &f.ix.names,
        &conn,
        "sourdough",
        50,
        None,
        Some(&f.search()),
        Some(&photo_search),
        &Ranking::none(),
        // The user types on once the list with the meaning hit has been sent.
        &|| sent.load(Ordering::SeqCst),
        &mut |items: Vec<ResultItem>, _| {
            if !items.is_empty() {
                sent.store(true, Ordering::SeqCst);
            }
            partials.borrow_mut().push(items);
        },
    )
    .unwrap();
    // Before any check: a model that stays closed could never be dropped.
    photos.text.set_open(true);
    assert!(matches!(outcome, Outcome::Cancelled));
    let partials = partials.into_inner();
    assert_eq!(partials.len(), 2);
    assert_eq!(names(&partials[1]), ["meaning.txt"]);
}

#[test]
fn a_cancelled_search_does_not_wait_for_the_model() {
    let f = fixture(&[("a.txt", "sourdough notes", Some(NEAR))]);
    f.text.set_open(false);
    let conn = f.ix.db.reader().unwrap();
    let started = std::time::Instant::now();
    let mut partials = 0;
    let outcome = run(
        &f.ix.names,
        &conn,
        "sourdough",
        50,
        None,
        Some(&f.search()),
        None,
        &Ranking::none(),
        &|| started.elapsed() > Duration::from_millis(50),
        &mut |_, _| partials += 1,
    )
    .unwrap();
    f.text.set_open(true);
    assert!(matches!(outcome, Outcome::Cancelled));
    assert_eq!(partials, 2);
    assert!(started.elapsed() < Duration::from_secs(5));
}
