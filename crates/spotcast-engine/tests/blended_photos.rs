//! Measures the Photos tab with pictures found by their text: the COCO captions are searched
//! first without the text of the pictures, then with the text of all of them read by the OCR
//! reader. Ignored by default: it needs the SigLIP2 and OCR models, the COCO photos, and
//! about an hour for the text. Prints recall at 1, 5 and 10 for the Photos tab order, for the
//! visual order alone, and the pictures found both ways.
//!
//! Set `SPOTCAST_TEST_COCO` to the folder of `eval/data/coco` (with `images/` and
//! `queries.json`), and `SPOTCAST_MODELS_DIR` to a folder with the SigLIP2 models and
//! `ppocr-v6-small`. Then run, on Linux with glibc,
//! `cargo test --release -p spotcast-engine --test blended_photos -- --ignored --nocapture`
#![cfg(target_os = "linux")]

mod common;

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::{Client, Home, wait_until};
use spotcast_engine::{Config, Engine, ShutdownHandle};
use spotcast_proto::{Body, Part, Reason, ReplyBody, ResultItem};

/// What one round of the captions found.
struct Round {
    /// The rank of the own photo in the Photos tab order, None when not shown.
    tab_ranks: Vec<Option<usize>>,
    /// The rank in the visual order alone: the photos by score, with the same cut.
    visual_ranks: Vec<Option<usize>>,
    /// Time to the final reply.
    times: Vec<Duration>,
    /// Pictures found both ways: (caption, name, text read for it).
    both_ways: Vec<(String, String, String)>,
    /// Files shown twice in one reply (must be zero).
    by_text: usize,
    duplicates: usize,
}

fn rank_of(list: &[&ResultItem], name: &str) -> Option<usize> {
    list.iter().position(|i| i.name == name).map(|p| p + 1)
}

fn text_of(parts: &[Part]) -> String {
    parts.iter().map(|p| p.text.as_str()).collect()
}

fn round(client: &mut Client, captions: &[(String, String)]) -> Round {
    let mut out = Round {
        tab_ranks: Vec::new(),
        visual_ranks: Vec::new(),
        times: Vec::new(),
        both_ways: Vec::new(),
        by_text: 0,
        duplicates: 0,
    };
    for (image, caption) in captions {
        let started = Instant::now();
        let id = client.send(Body::Search {
            query: caption.clone(),
            limit: 50,
            photos: true,
            apps: false,
        });
        let (items, photos) = loop {
            let reply = client.read();
            assert_eq!(reply.id, id);
            if let ReplyBody::Results {
                complete: true,
                items,
                photos,
                ..
            } = reply.body
            {
                break (items, photos);
            }
        };
        out.times.push(started.elapsed());

        let mut ids: HashSet<i64> = HashSet::new();
        for item in items.iter().chain(&photos) {
            if !ids.insert(item.id) {
                out.duplicates += 1;
            }
        }
        // The Photos tab: the results that look like the query, in their order, then the photos.
        let looks: Vec<&ResultItem> = items
            .iter()
            .filter(|i| i.reason == Reason::LooksLike || i.also.contains(&Reason::LooksLike))
            .collect();
        let tab: Vec<&ResultItem> = looks.iter().copied().chain(photos.iter()).collect();
        out.tab_ranks.push(rank_of(&tab, image));

        // The visual order alone: everything that looks like the query, by score.
        let mut visual: Vec<&ResultItem> = looks.clone();
        visual.extend(photos.iter());
        visual.sort_by(|a, b| b.score.unwrap_or(0.0).total_cmp(&a.score.unwrap_or(0.0)));
        out.visual_ranks.push(rank_of(&visual, image));

        out.by_text += items
            .iter()
            .filter(|i| i.reason == Reason::Contents && i.kind == "image")
            .count();
        for item in items.iter().filter(|i| !i.also.is_empty()) {
            out.both_ways.push((
                caption.clone(),
                item.name.clone(),
                text_of(&item.snippet_parts),
            ));
        }
    }
    out
}

fn recall(ranks: &[Option<usize>], n: usize, of: usize) -> f64 {
    let hits = ranks
        .iter()
        .filter(|r| matches!(r, Some(r) if *r <= n))
        .count();
    100.0 * hits as f64 / of as f64
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

fn print_round(label: &str, r: &Round, total: usize) {
    let mut times = r.times.clone();
    times.sort();
    println!("{label}:");
    for n in [1, 5, 10] {
        println!(
            "  Photos tab recall@{n}: {:.2}%   visual order recall@{n}: {:.2}%",
            recall(&r.tab_ranks, n, total),
            recall(&r.visual_ranks, n, total)
        );
    }
    println!(
        "  time to the final reply: median {:?}, 95% {:?}",
        percentile(&times, 0.5),
        percentile(&times, 0.95)
    );
    println!(
        "  pictures found by their text: {}; results that are both text and look: {}; files shown twice: {}",
        r.by_text,
        r.both_ways.len(),
        r.duplicates
    );
}

#[test]
#[ignore = "needs the SigLIP2 and OCR models and SPOTCAST_TEST_COCO; about an hour"]
fn photos_tab_with_and_without_picture_text() {
    let Some(coco) = std::env::var_os("SPOTCAST_TEST_COCO").map(PathBuf::from) else {
        eprintln!("SPOTCAST_TEST_COCO is not set; nothing to do");
        return;
    };
    let captions: Vec<(String, String)> = serde_json::from_slice::<Vec<serde_json::Value>>(
        &std::fs::read(coco.join("queries.json")).unwrap(),
    )
    .unwrap()
    .iter()
    .map(|r| {
        (
            r["image"].as_str().unwrap().to_string(),
            r["query"].as_str().unwrap().to_string(),
        )
    })
    .collect();
    let images = coco.join("images");

    let home = Home::new();
    std::fs::create_dir_all(home.data()).unwrap();
    let _engine = Engine::start(
        Config {
            data_dir: home.data(),
            socket_path: home.socket(),
            private_socket_dir: true,
            models_dir: None,
            home_dir: None,
        },
        ShutdownHandle::new(),
    )
    .unwrap();
    let mut client = Client::connect(&home.socket());
    client.add_folder(&images);
    let total = captions.len();
    wait_until(
        "the photos to be indexed",
        Duration::from_secs(7200),
        || {
            let s = client.status();
            s.photos.indexed as usize == total && !s.scanning && s.waiting == 0
        },
    );
    std::thread::sleep(Duration::from_secs(2));

    // Round one: no text of the pictures is read.
    let without = round(&mut client, &captions);
    print_round("without picture text", &without, total);

    // Read the text of every picture, then search again.
    let started = Instant::now();
    client.ok(Body::SetFolder {
        path: images.to_str().unwrap().to_string(),
        read_images: true,
    });
    std::thread::sleep(Duration::from_secs(3));
    // Picture text is queued as image_text jobs, which the other counts do not include.
    let mut seen_waiting = false;
    wait_until(
        "the text of the pictures to be read",
        Duration::from_secs(7200),
        || {
            let s = client.status();
            seen_waiting |= s.image_text.waiting > 0;
            seen_waiting
                && s.image_text.waiting == 0
                && s.waiting + s.retrying + s.running == 0
                && !s.scanning
                && s.progress.text.left == 0
        },
    );
    let s = client.status();
    println!(
        "text of the pictures read in {:?}; jobs failed: {}; picture text model: {}; folders with picture text: {}; picture text jobs done: {}",
        started.elapsed(),
        s.failed,
        s.image_text.model,
        s.image_text.folders,
        s.progress.text.done
    );
    std::thread::sleep(Duration::from_secs(2));

    let with = round(&mut client, &captions);
    println!("meaning: {:?}", client.status().meaning);
    print_round("with picture text", &with, total);
    // The short queries: words and neighbouring pairs of the captions (eval/make_caption_words.py).
    // Only the queries with a picture found both ways are scored.
    let words_path = std::env::var_os("SPOTCAST_TEST_QUERIES")
        .map(PathBuf::from)
        .expect("SPOTCAST_TEST_QUERIES is the file eval/make_caption_words.py wrote");
    let words: Vec<(String, Vec<String>)> =
        serde_json::from_slice::<Vec<serde_json::Value>>(&std::fs::read(words_path).unwrap())
            .unwrap()
            .iter()
            .map(|q| {
                (
                    q["query"].as_str().unwrap().to_string(),
                    q["pictures"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|p| p.as_str().unwrap().to_string())
                        .collect(),
                )
            })
            .collect();
    let mut scored = 0usize;
    let mut file_rows_all = 0usize;
    let mut file_rows_scored = 0usize;
    let (mut p5, mut p10, mut mrr) = ([0.0f64; 2], [0.0f64; 2], [0.0f64; 2]);
    let (mut tab_wrong, mut visual_wrong) = (0usize, 0usize);
    let (mut good, mut bad): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    for (query, right) in &words {
        let relevant: HashSet<&str> = right.iter().map(String::as_str).collect();
        let id = client.send(Body::Search {
            query: query.clone(),
            limit: 50,
            photos: true,
            apps: false,
        });
        let (items, photos) = loop {
            let reply = client.read();
            assert_eq!(reply.id, id);
            if let ReplyBody::Results {
                complete: true,
                items,
                photos,
                ..
            } = reply.body
            {
                break (items, photos);
            }
        };
        file_rows_all += items.len();
        let blended: Vec<&ResultItem> = items
            .iter()
            .filter(|i| i.also.contains(&Reason::LooksLike))
            .collect();
        if blended.is_empty() {
            continue;
        }
        scored += 1;
        file_rows_scored += items.len();
        // The Photos tab: the results that look like the query, then the photos. The visual
        // order: the same pictures, by score alone.
        let tab: Vec<&ResultItem> = items
            .iter()
            .filter(|i| i.reason == Reason::LooksLike || i.also.contains(&Reason::LooksLike))
            .chain(photos.iter())
            .collect();
        let mut visual = tab.clone();
        visual.sort_by(|a, b| b.score.unwrap_or(0.0).total_cmp(&a.score.unwrap_or(0.0)));
        for (k, list) in [&tab, &visual].into_iter().enumerate() {
            let hit = |i: &ResultItem| relevant.contains(i.name.as_str());
            p5[k] += list.iter().take(5).filter(|i| hit(i)).count() as f64 / 5.0;
            p10[k] += list.iter().take(10).filter(|i| hit(i)).count() as f64 / 10.0;
            if let Some(rank) = list.iter().position(|i| hit(i)) {
                mrr[k] += 1.0 / (rank + 1) as f64;
            }
        }
        let first_right = |list: &[&ResultItem]| {
            list.first()
                .is_some_and(|i| relevant.contains(i.name.as_str()))
        };
        if !first_right(&tab) && first_right(&visual) {
            tab_wrong += 1;
        }
        if first_right(&tab) && !first_right(&visual) {
            visual_wrong += 1;
        }
        for b in blended {
            let line = format!(
                "{}; query {:?}; text read {:?}; right answer: {}",
                b.name,
                query,
                text_of(&b.snippet_parts),
                relevant.contains(b.name.as_str())
            );
            if relevant.contains(b.name.as_str()) {
                good.push(line);
            } else {
                bad.push(line);
            }
        }
    }
    let n = scored.max(1) as f64;
    println!(
        "Files rows per query: {:.2} over all {} queries, {:.2} over the {scored} scored",
        file_rows_all as f64 / words.len().max(1) as f64,
        words.len(),
        file_rows_scored as f64 / n
    );
    let keeps = p5[0] >= p5[1] && p10[0] >= p10[1] && mrr[0] >= mrr[1];
    println!(
        "rule (tab order kept only if P@5, P@10 and MRR are each no lower than visual): {}",
        if keeps {
            "TAB ORDER KEPT"
        } else {
            "TAB ORDER FAILS: launcher uses visual score order"
        }
    );
    println!(
        "word and pair queries: {} run, {scored} scored (at least one picture found both ways)",
        words.len()
    );
    println!(
        "precision@5: tab {:.4}, visual {:.4}; precision@10: tab {:.4}, visual {:.4}; MRR: tab {:.4}, visual {:.4}",
        p5[0] / n,
        p5[1] / n,
        p10[0] / n,
        p10[1] / n,
        mrr[0] / n,
        mrr[1] / n
    );
    println!(
        "first place: wrong in the tab and right in the visual order: {tab_wrong}; right in the tab and wrong in the visual order: {visual_wrong}"
    );
    for line in good.iter().take(5) {
        println!("  good: {line}");
    }
    for line in bad.iter().take(5) {
        println!("  bad: {line}");
    }
    println!(
        "pictures found both ways: {} in {} scored queries",
        good.len() + bad.len(),
        scored
    );
    assert_eq!(without.duplicates + with.duplicates, 0);
}
