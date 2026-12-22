//! Finds passages by meaning with the installed all-MiniLM-L6-v2 model (int8). Ignored by
//! default: it needs the model. Skipped, with a note, when the model is not installed.
//!
//! Set `SPOTCAST_MODELS_DIR` if the models are not in the default place. Then run
//! `cargo test --release -p spotcast-engine --test real_passages -- --ignored --nocapture`
//! The printed lines name questions by number only.
#![cfg(unix)]

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use spotcast_core::queue::{JobHandler, Queue, Step};
use spotcast_core::scan::{ScanOptions, Scanner};
use spotcast_core::text::TextHandler;
use spotcast_core::{Database, PowerSource, SystemClock, folders};
use spotcast_engine::passage_embed::{EmbedHandler, PassageModelSource, UNLOAD_AFTER};
use spotcast_engine::passage_index::PassageIndex;
use spotcast_engine::passage_model::MiniLmSource;
use spotcast_engine::photos::model_threads;
use spotcast_models::{ModelStore, PassageEncoder, PassageModel, Precision, TextRole};

/// Short documents, each on its own subject: name and text.
const SHORT: [(&str, &str); 6] = [
    (
        "bread.txt",
        "Sourdough is leavened by a living culture of wild yeast and bacteria, kept alive in a jar of flour and water. The starter is fed every day. When it is ripe, a spoonful of it is mixed into the dough, which then rises slowly over several hours. A long, cold rest in the fridge builds a sour, complex flavour. The loaf goes into a very hot covered pot, so the crust stays crisp.",
    ),
    (
        "cycle.txt",
        "A flat tyre is usually caused by a puncture from a thorn or a sharp stone. To find the hole, pump the inner tube up and dip it in a basin of water, watching for bubbles. Mark the spot, dry it, roughen the surface and glue on a patch. Press it firmly for a minute before refitting the tube.",
    ),
    (
        "jupiter.txt",
        "Jupiter has at least seventy-nine moons. The four largest, Io, Europa, Ganymede and Callisto, were first seen by Galileo in 1610, and are called the Galilean moons. Ganymede is larger than the planet Mercury, and Europa may hide an ocean of liquid water under its icy crust.",
    ),
    (
        "bees.txt",
        "Honeybees tell their nestmates where to find flowers by dancing. A forager back at the hive performs a waggle run. The angle of the run, measured against the sun, gives the direction, and the length of the run gives the distance. Other bees follow the dance and fly straight to the patch.",
    ),
    (
        "lease.txt",
        "A lease is a contract that gives a tenant the right to use a property for a set time in return for regular payments. Most leases state the deposit, the notice needed to end the agreement, and who pays for repairs.",
    ),
    (
        "basalt.txt",
        "Basalt is a dark volcanic rock formed when lava cools quickly at the surface. Its crystals are too small to see without a microscope, so the stone looks fine-grained. Granite, by contrast, cools slowly underground and grows large crystals.",
    ),
];

/// One question per short document, 1 to 5. None shares a content word with its document.
const QUESTIONS: [(&str, usize); 5] = [
    (
        "Which pantry mixture makes a baked good swell with no commercial additives?",
        0,
    ),
    (
        "How can a cyclist locate a leak in a deflated wheel's rubber lining?",
        1,
    ),
    (
        "Which gas giant's satellites did an Italian scientist observe with a telescope?",
        2,
    ),
    (
        "How do worker insects signal the colony where the blossoms grow?",
        3,
    ),
    (
        "What signed document fixes a monthly charge for occupying a flat, and the warning before leaving?",
        4,
    ),
];

/// One document over 600 words. Its last paragraph is about a fish ladder.
const LONG_NAME: &str = "dam.txt";
const LONG_PARAGRAPHS: &[&str] = &[
    "The Harlow dam was begun in 1931 across a river that drops steeply from the hills to the plain. Its engineers chose a valley where the bedrock was hard granite, so that the wall could be anchored deep in the rock on both banks. Work took nine years and employed more than four thousand men.",
    "The reservoir behind the wall filled over three winters. It flooded a farming valley with eleven villages, and families were moved to new houses on the upper slopes. Many of them kept the names of their old streets, which still appear on the maps of the new town.",
    "Six turbines sit in the powerhouse at the foot of the wall. Water is released through steel pipes called penstocks, and each turbine turns a generator that feeds the regional grid. On a full reservoir the station can supply power to about two hundred thousand homes.",
    "Spillway gates along the crest let surplus water pass during floods. They are raised by electric motors and were tested every spring, when operators checked the seals, the cables and the emergency generators that keep the gates moving if the mains fail.",
    "Sediment is the slow enemy of any reservoir. Every year the river deposits silt in the basin, and over decades the storage shrinks. A survey in the fourth decade showed that about a tenth of the original capacity had been lost to mud and gravel.",
    "The valley below the dam is kept under constant watch. Instruments in the wall measure its movement to within a fraction of a millimetre, and a team reads them every week. Any change in the pattern is reported to the regional office within a day.",
    "Recreation came later. A lakeside path, a sailing club and a small museum about the flooded villages now draw visitors in summer. The museum keeps the church bell that was rescued from the old village before the water rose.",
    "Maintenance is planned years in advance. The steel gates are repainted every decade, and the turbine runners are removed for inspection in rotation, so that the station never loses more than one unit at a time during the dry months.",
    "Engineers still debate whether the wall should have been built with a second, thinner curtain behind it. The original design used a single thick face, and the extra layer proposed in the late seventies would have cost a great deal more than the spillways did.",
    "Visitors often ask how deep the water is near the wall. The answer changes with the season, but in a full year the deepest point is a little over ninety metres, about the height of a thirty-storey building.",
    "The schoolchildren of the town learn the history of the wall every year. Each class visits the powerhouse, sees the turbines turning, and writes a short report about the villages that were lost under the water.",
    "Electricity prices, drought and changing rainfall have all affected how the dam is run. In a wet year the operators release water early to keep room for spring snowmelt, and in a dry year they hold back every drop they can for the summer.",
    "Before the dam was completed, the river was the main route for timber from the forests upstream. Rafts of logs were floated down in spring, and a special channel was cut beside the wall so that the timber trade could continue for a few years after work started.",
    "Downstream of the wall, a fish ladder was built into the hillside on the left bank. It is a staircase of twenty shallow pools, each a little higher than the last, so that salmon can rest between leaps as they swim upstream to spawn. Cameras record every fish that climbs it, and the counts are published each autumn.",
];

const LONG_QUESTION: &str = "How can travelling creatures get over a concrete barrier?";

/// Words that do not count when checking that a question shares no word with its document.
const STOP: &[&str] = &[
    "what", "which", "does", "that", "with", "from", "have", "this", "they", "their", "there",
    "into", "when", "where", "about", "your", "will", "than", "then", "were", "been",
];

/// A value from `/proc/self/status`, in megabytes. None off Linux.
fn status_mb(field: &str) -> Option<f64> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = text.lines().find(|l| l.starts_with(field))?;
    let kb: f64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024.0)
}

struct NoBattery;

impl PowerSource for NoBattery {
    fn on_battery(&self) -> bool {
        false
    }
}

/// The models folder from `SPOTCAST_MODELS_DIR`, or None for the default place.
fn models_dir() -> Option<PathBuf> {
    std::env::var_os("SPOTCAST_MODELS_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The content words of a text: at least four letters, not a stop word, in lower case.
fn content_words(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphabetic())
        .filter(|w| w.len() >= 4)
        .map(str::to_lowercase)
        .filter(|w| !STOP.contains(&w.as_str()))
        .collect()
}

fn embed_query(encoder: &mut PassageEncoder, text: &str) -> Vec<f32> {
    encoder.embed(TextRole::Query, &[text]).unwrap()[0]
        .as_slice()
        .to_vec()
}

/// The text of one passage, from the section it belongs to.
fn passage_text(conn: &rusqlite::Connection, passage_id: i64) -> String {
    let (text, start, end): (String, i64, i64) = conn
        .query_row(
            "SELECT s.text, p.start_byte, p.end_byte FROM passages p \
             JOIN sections s ON s.id = p.section_id WHERE p.id = ?1",
            [passage_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    String::from_utf8_lossy(&text.as_bytes()[start as usize..end as usize]).into_owned()
}

#[test]
#[ignore = "needs the all-MiniLM-L6-v2 model (int8)"]
fn passages_are_found_by_meaning_with_the_real_model() {
    let source = MiniLmSource::new(models_dir());
    if !source.installed() {
        eprintln!("passages_are_found_by_meaning: skipped, the text model is not installed");
        return;
    }
    let key = source.key().to_string();
    // As spotcastd does, before any thread starts.
    spotcast_platform::memory::return_freed_memory_to_system();

    let dir = tempfile::tempdir().unwrap();
    let docs = dir.path().join("documents");
    fs::create_dir(&docs).unwrap();
    for (name, text) in SHORT {
        fs::write(docs.join(name), text).unwrap();
    }
    let long = LONG_PARAGRAPHS.join("\n\n");
    assert!(
        long.split_whitespace().count() > 600,
        "the long document is too short"
    );
    fs::write(docs.join(LONG_NAME), &long).unwrap();

    let db = Arc::new(Database::open(&dir.path().join("spotcast.db")).unwrap());
    let folder = db.write(|tx| folders::add(tx, &docs)).unwrap();
    let scanner = Scanner::new(db.clone(), Arc::new(()));
    scanner
        .scan_folder(&folder, &ScanOptions::default(), &AtomicBool::new(false))
        .unwrap();

    // Text is read and cut, then every passage is embedded, as the engine does it.
    let embed = Arc::new(EmbedHandler::new(
        db.clone(),
        Arc::new(source),
        UNLOAD_AFTER,
    ));
    let handlers: Vec<Arc<dyn JobHandler>> =
        vec![Arc::new(TextHandler::new(db.clone())), embed.clone()];
    let queue = Queue::new(
        db.clone(),
        handlers,
        Arc::new(NoBattery),
        Arc::new(SystemClock),
    )
    .unwrap();
    while let Step::Ran { .. } = queue.run_once().unwrap() {}

    let conn = db.reader().unwrap();
    let passages: i64 = conn
        .query_row("SELECT count(*) FROM passages", [], |r| r.get(0))
        .unwrap();
    let vectors: i64 = conn
        .query_row(
            "SELECT count(*) FROM passage_vectors WHERE model = ?1",
            [&key],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        passages > 0 && vectors == passages,
        "{vectors} of {passages} passages are embedded"
    );

    let store = match models_dir() {
        Some(path) => ModelStore::at(path),
        None => ModelStore::default_location().unwrap(),
    };
    let files = store
        .installed_passage_model(PassageModel::MiniLmL6, Precision::Int8)
        .unwrap();
    let mut encoder = PassageEncoder::load(&files, model_threads()).unwrap();
    let index = PassageIndex::new(&key);
    index.refresh(&conn).unwrap();

    let mut failed = Vec::new();
    for (number, (question, doc)) in QUESTIONS.iter().enumerate() {
        let (name, text) = SHORT[*doc];
        let shared = content_words(question)
            .intersection(&content_words(text))
            .count();
        assert_eq!(
            shared,
            0,
            "question {}: shares words with its document",
            number + 1
        );
        let query = embed_query(&mut encoder, question);
        let hits = index
            .search(&conn, &query, 6, -1.0, None, &|| false)
            .unwrap();
        let rank = hits
            .iter()
            .position(|h| h.file.name == name)
            .map_or(0, |p| p + 1);
        println!("question {}: right document at rank {rank}", number + 1);
        if rank != 1 {
            failed.push(number + 1);
        }
    }

    // The long document: several passages, and the question about its end finds the end.
    let long_passages: i64 = conn
        .query_row(
            "SELECT count(*) FROM passages p JOIN sections s ON s.id = p.section_id \
             JOIN files f ON f.id = s.file_id WHERE f.name = ?1",
            [LONG_NAME],
            |r| r.get(0),
        )
        .unwrap();
    println!("long document: {long_passages} passages");
    assert!(
        long_passages >= 3,
        "the long document has {long_passages} passages"
    );
    let long_shared = content_words(LONG_QUESTION)
        .intersection(&content_words(LONG_PARAGRAPHS.last().unwrap()))
        .count();
    assert_eq!(
        long_shared, 0,
        "the long question shares words with its last part"
    );
    let query = embed_query(&mut encoder, LONG_QUESTION);
    let hits = index
        .search(&conn, &query, 6, -1.0, None, &|| false)
        .unwrap();
    let top = hits.first().expect("the long question finds something");
    let found =
        top.file.name == LONG_NAME && passage_text(&conn, top.passage_id).contains("ladder");
    println!("long question: the end of the long document is first: {found}");
    if !found {
        failed.push(QUESTIONS.len() + 1);
    }

    // The encoder and the index are dropped before memory is measured.
    drop(encoder);
    drop(index);
    drop(conn);
    assert!(
        embed.model_loaded(),
        "the model is loaded right after indexing"
    );
    let loaded_mb = status_mb("VmRSS:");

    embed.idle(Duration::MAX);
    let after = status_mb("VmRSS:");
    println!(
        "RSS while the model was loaded: {}",
        loaded_mb.map_or_else(|| "not measured".to_string(), |mb| format!("{mb:.0} MB"))
    );
    println!(
        "RSS after unloading: {}",
        after.map_or_else(|| "not measured".to_string(), |mb| format!("{mb:.0} MB"))
    );
    assert!(!embed.model_loaded());
    if cfg!(all(target_os = "linux", target_env = "gnu")) {
        let after = after.expect("RSS is readable on Linux");
        assert!(
            after < 150.0,
            "RSS after unloading is {after:.0} MB, expected under 150 MB"
        );
    }

    assert!(
        failed.is_empty(),
        "questions not answered first: {failed:?}"
    );
}

/// Runs the text and embed jobs over a folder of text files, and prints the speed and the
/// memory. Times the queue only, not the scan. Ignored by default. Run it alone, in release:
/// `SPOTCAST_TEST_TEXT=<folder> cargo test --release -p spotcast-engine --test real_passages -- --ignored --exact text_queue_speed_and_memory_with_the_real_model --nocapture`
#[test]
#[ignore = "measures the text queue; needs the model and SPOTCAST_TEST_TEXT"]
fn text_queue_speed_and_memory_with_the_real_model() {
    let Some(folder) = std::env::var_os("SPOTCAST_TEST_TEXT").map(PathBuf::from) else {
        eprintln!("SPOTCAST_TEST_TEXT is not set; nothing to do");
        return;
    };
    let source = MiniLmSource::new(models_dir());
    if !source.installed() {
        eprintln!("text_queue_speed_and_memory: skipped, the text model is not installed");
        return;
    }
    let key = source.key().to_string();
    spotcast_platform::memory::return_freed_memory_to_system();

    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Database::open(&dir.path().join("spotcast.db")).unwrap());
    let added = db.write(|tx| folders::add(tx, &folder)).unwrap();
    let scanner = Scanner::new(db.clone(), Arc::new(()));
    scanner
        .scan_folder(&added, &ScanOptions::default(), &AtomicBool::new(false))
        .unwrap();

    let embed = Arc::new(EmbedHandler::new(
        db.clone(),
        Arc::new(source),
        UNLOAD_AFTER,
    ));
    let handlers: Vec<Arc<dyn JobHandler>> =
        vec![Arc::new(TextHandler::new(db.clone())), embed.clone()];
    let queue = Queue::new(
        db.clone(),
        handlers,
        Arc::new(NoBattery),
        Arc::new(SystemClock),
    )
    .unwrap();

    let started = Instant::now();
    while let Step::Ran { .. } = queue.run_once().unwrap() {}
    let took = started.elapsed().as_secs_f64();
    // VmHWM is the highest RSS this process has had: the peak while the queue ran.
    let peak = status_mb("VmHWM:");

    let conn = db.reader().unwrap();
    let files: i64 = conn
        .query_row("SELECT count(DISTINCT file_id) FROM sections", [], |r| {
            r.get(0)
        })
        .unwrap();
    let passages: i64 = conn
        .query_row("SELECT count(*) FROM passages", [], |r| r.get(0))
        .unwrap();
    let vectors: i64 = conn
        .query_row(
            "SELECT count(*) FROM passage_vectors WHERE model = ?1",
            [&key],
            |r| r.get(0),
        )
        .unwrap();
    drop(conn);
    assert_eq!(vectors, passages, "every passage has a vector");

    embed.idle(Duration::MAX);
    let after = status_mb("VmRSS:");
    assert!(!embed.model_loaded());

    println!("text files: {files}, passages: {passages}");
    println!(
        "queue time: {took:.1} s, files per second: {:.2}, passages per second: {:.2}",
        files as f64 / took.max(1e-9),
        passages as f64 / took.max(1e-9)
    );
    println!(
        "peak RSS during the queue: {}",
        peak.map_or_else(|| "not measured".to_string(), |mb| format!("{mb:.0} MB"))
    );
    println!(
        "RSS after unloading: {}",
        after.map_or_else(|| "not measured".to_string(), |mb| format!("{mb:.0} MB"))
    );
}
