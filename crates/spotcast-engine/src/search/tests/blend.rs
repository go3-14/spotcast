//! Pictures found both by their name and by their look: each is sent once, and a picture
//! that is left out of the results is still a photo.

use std::sync::atomic::Ordering;

use spotcast_core::photos::{self, PhotoData};
use spotcast_core::vectors::Quantized;

use super::*;

/// The pictures named `pictures`, in the root of a new index, with photo vectors at these
/// angles. The query vector is at angle 0, so a picture's score is the cosine of its angle.
fn picture_fixture(pictures: &[(&str, f32)]) -> PhotoFixture {
    // A text file that only the word "quarterly" finds, so the results are never empty.
    let mut files = vec![("quarterly.txt", "revenue grew")];
    files.extend(pictures.iter().map(|(name, _)| (*name, "")));
    let ix = index(&files);
    for (name, angle) in pictures {
        ix.db
            .write(|tx| {
                let id: i64 =
                    tx.query_row("SELECT id FROM files WHERE name = ?1", [name], |r| r.get(0))?;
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

fn done(outcome: Outcome) -> Found {
    match outcome {
        Outcome::Done(found) => found,
        Outcome::Cancelled => panic!("the search was cancelled"),
    }
}

fn ids(items: &[ResultItem]) -> Vec<i64> {
    items.iter().map(|i| i.id).collect()
}

#[test]
fn a_picture_found_both_ways_is_shown_once_and_the_rest_are_photos() {
    let f = picture_fixture(&[
        ("chart-chart.png", 0.0),
        ("chart-table.png", 1.0),
        ("far.png", 1.4),
    ]);
    let found = done(f.run("chart", 10, &|| false).0);
    let names: Vec<&str> = found.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names.contains(&"chart-chart.png") && names.contains(&"chart-table.png"));
    for item in &found.items {
        assert_eq!(item.reason, Reason::Name);
        assert_eq!(item.also, [Reason::LooksLike]);
        assert!(item.score.is_some());
    }
    // Both name matches also look like the query, so neither is a photo. Only the picture
    // found by its look alone is.
    let photos: Vec<&str> = found.photos.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(photos, ["far.png"]);
    assert!(found.photos.iter().all(|p| p.also.is_empty()));
}

#[test]
fn no_id_is_sent_twice_across_results_and_photos() {
    let f = picture_fixture(&[
        ("chart-a.png", 0.0),
        ("chart-b.png", 0.1),
        ("chart-c.png", 0.2),
        ("far.png", 1.0),
    ]);
    for limit in [1, 2, 3, 10] {
        let found = done(f.run("chart", limit, &|| false).0);
        let mut all = ids(&found.items);
        all.extend(ids(&found.photos));
        let mut unique = all.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), all.len(), "limit {limit}: {all:?}");
        assert!(found.items.len() <= limit, "limit {limit}");
    }
}

#[test]
fn a_picture_cut_from_the_results_by_the_limit_is_still_a_photo() {
    // Three good name matches. The visual list holds the best two, so the name match that
    // the limit cuts out of the results is in the photos if it looks like the query.
    let f = picture_fixture(&[
        ("chart-a.png", 0.0),
        ("chart-b.png", 0.1),
        ("chart-c.png", 0.2),
    ]);
    let found = done(f.run("chart", 2, &|| false).0);
    assert_eq!(found.items.len(), 2);
    let shown: Vec<&str> = found.items.iter().map(|i| i.name.as_str()).collect();
    for photo in &found.photos {
        assert!(!shown.contains(&photo.name.as_str()), "{photo:?}");
        assert_eq!(photo.reason, Reason::LooksLike);
    }
    let cut = ["chart-a.png", "chart-b.png", "chart-c.png"]
        .into_iter()
        .filter(|name| !shown.contains(name))
        .count();
    assert_eq!(cut, 1);
}

#[test]
fn results_are_the_same_as_before_when_no_picture_is_found_both_ways() {
    let f = picture_fixture(&[("far.png", 1.4), ("near.png", 0.9)]);
    let with = done(f.run("quarterly", 10, &|| false).0);
    let conn = f.ix.db.reader().unwrap();
    let mut partials = Vec::new();
    let without = match run(
        &f.ix.names,
        &conn,
        "quarterly",
        10,
        None,
        None,
        None,
        &Ranking::none(),
        &|| false,
        &mut |items, _| partials.push(items),
    )
    .unwrap()
    {
        Outcome::Done(found) => found,
        Outcome::Cancelled => panic!("cancelled"),
    };
    assert_eq!(with.items, without.items);
    assert_eq!(with.items.len(), 1);
    assert!(
        with.items
            .iter()
            .all(|i| i.also.is_empty() && i.score.is_none())
    );
    assert_eq!(with.photos.len(), 2);
}

#[test]
fn without_the_photo_model_the_results_have_no_look_at_all() {
    let f = picture_fixture(&[("chart-chart.png", 0.0)]);
    f.text.installed.store(false, Ordering::SeqCst);
    let found = done(f.run("chart", 10, &|| false).0);
    assert!(found.photos.is_empty());
    assert_eq!(found.items.len(), 1);
    assert!(found.items[0].also.is_empty());
    assert_eq!(found.items[0].score, None);
}

#[test]
fn a_cancelled_search_sends_nothing_as_done() {
    let f = picture_fixture(&[("chart-chart.png", 0.0)]);
    let (outcome, _) = f.run("chart", 10, &|| true);
    assert!(matches!(outcome, Outcome::Cancelled));
}
