//! Checks the candidate text models on real files. A model that is not on disk is
//! skipped with a message, so this runs cleanly in CI, which has no models. Models are
//! never downloaded here; run `eval/run_text_benchmark.sh` once to fetch them.

use spotcast_models::{ModelStore, PassageEncoder, PassageModel, Precision, TextRole};

// multilingual-e5-small is left out until its Unigram tokenizer can be read; see the report.
const MODELS: [PassageModel; 2] = [PassageModel::MiniLmL6, PassageModel::BgeSmallEn];

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

#[test]
fn installed_text_models_rank_a_match_first() {
    let store = ModelStore::default_location().unwrap();
    let mut checked = 0;
    for model in MODELS {
        let Some(files) = store.installed_passage_model(model, Precision::Full) else {
            eprintln!("skipped {model}: its files are not on disk");
            continue;
        };
        checked += 1;
        let mut encoder = PassageEncoder::load(&files, 2).unwrap();
        assert_eq!(encoder.dim(), 384, "{model}");
        assert!(encoder.count_tokens("cats sleep a lot").unwrap() > 0);

        let passages = [
            "Cats sleep for up to sixteen hours a day.",
            "The stock market closed higher on Tuesday.",
        ];
        let query = encoder
            .embed(TextRole::Query, &["how many hours do cats sleep"])
            .unwrap()
            .remove(0);
        let docs = encoder.embed(TextRole::Passage, &passages).unwrap();
        let scores: Vec<f32> = docs
            .iter()
            .map(|d| dot(query.as_slice(), d.as_slice()))
            .collect();
        assert!(scores[0] > scores[1], "{model}: {scores:?}");

        // A text gives the same vector alone and in a batch of other lengths (full precision).
        let alone = encoder
            .embed(TextRole::Passage, &passages[..1])
            .unwrap()
            .remove(0);
        let batched = docs[0].clone();
        assert!(
            dot(alone.as_slice(), batched.as_slice()) > 0.9999,
            "{model}"
        );
    }
    if checked == 0 {
        eprintln!("skipped every text model: none is on disk");
    }
}
