//! Checks that need the real model files. Run with
//! `cargo test -p spotcast-models --test models -- --ignored --nocapture --test-threads=1`.
//! They download into $SPOTCAST_MODELS_DIR (or the default folder) on first use.
//! Only one model is held in memory at a time.

mod common;

use common::{cosine, fixture, floats, key, reference};
use spotcast_models::{
    Embedding, ImageEncoder, ModelStore, PhotoModel, Precision, TextEncoder, decode_photo,
};

const MODELS: [PhotoModel; 2] = [PhotoModel::ClipVitB32, PhotoModel::Siglip2B16];

fn store() -> ModelStore {
    ModelStore::default_location().unwrap()
}

fn threads() -> usize {
    std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(8)
}

fn image_encoder(model: PhotoModel, precision: Precision) -> ImageEncoder {
    let files = store().ensure_image(model, precision, &mut |_| {}).unwrap();
    ImageEncoder::load(&files, threads()).unwrap()
}

fn text_encoder(model: PhotoModel, precision: Precision) -> TextEncoder {
    let files = store().ensure_text(model, precision, &mut |_| {}).unwrap();
    TextEncoder::load(&files, threads()).unwrap()
}

fn image_names(reference: &serde_json::Value) -> Vec<String> {
    reference["images"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

fn decode_all(names: &[String]) -> Vec<spotcast_models::RgbImage> {
    names
        .iter()
        .map(|n| decode_photo(&fixture(n)).unwrap().image)
        .collect()
}

struct Stats {
    min: f64,
    sum: f64,
    n: usize,
}

impl Stats {
    fn new() -> Self {
        Self {
            min: f64::MAX,
            sum: 0.0,
            n: 0,
        }
    }
    fn add(&mut self, v: f64) {
        self.min = self.min.min(v);
        self.sum += v;
        self.n += 1;
    }
    fn report(&self, label: &str) {
        println!(
            "{label}: min cosine {:.6}, mean cosine {:.6} over {} vectors",
            self.min,
            self.sum / self.n as f64,
            self.n
        );
    }
}

#[test]
#[ignore = "needs model files"]
fn token_ids_match_the_reference_exactly() {
    let reference = reference();
    for model in MODELS {
        let encoder = text_encoder(model, Precision::Full);
        let texts = reference["models"][key(model)]["text"]["texts"]
            .as_array()
            .unwrap();
        assert!(texts.len() >= 8);
        for t in texts {
            let text = t["text"].as_str().unwrap();
            let expected: Vec<u32> = t["ids"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap() as u32)
                .collect();
            assert_eq!(
                encoder.token_ids(text).unwrap(),
                expected,
                "{} tokens for {text:?}",
                key(model)
            );
        }
        println!(
            "{}: token ids identical for {} texts",
            key(model),
            texts.len()
        );
    }
}

#[test]
#[ignore = "needs model files"]
fn text_embeddings_match_the_reference() {
    let reference = reference();
    for model in MODELS {
        let mut encoder = text_encoder(model, Precision::Full);
        let mut stats = Stats::new();
        for t in reference["models"][key(model)]["text"]["texts"]
            .as_array()
            .unwrap()
        {
            let text = t["text"].as_str().unwrap();
            let got = encoder.embed(text).unwrap();
            let c = cosine(got.as_slice(), &floats(&t["embedding"]));
            assert!(c >= 0.999, "{} {text:?}: cosine {c}", key(model));
            stats.add(c);
        }
        stats.report(&format!("{} text", key(model)));
    }
}

#[test]
#[ignore = "needs model files"]
fn image_embeddings_match_the_reference() {
    let reference = reference();
    let names = image_names(&reference);
    let images = decode_all(&names);
    for model in MODELS {
        let mut encoder = image_encoder(model, Precision::Full);
        let got = encoder.embed(&images).unwrap();
        let mut stats = Stats::new();
        for (name, emb) in names.iter().zip(&got) {
            let expected = floats(
                &reference["models"][key(model)]["image"]["images"][name.as_str()]["embedding"],
            );
            let c = cosine(emb.as_slice(), &expected);
            println!("  {} {name}: cosine {c:.6}", key(model));
            assert!(c >= 0.999, "{} {name}: cosine {c}", key(model));
            stats.add(c);
        }
        stats.report(&format!("{} image", key(model)));
    }
}

#[test]
#[ignore = "needs model files"]
fn int8_loads_and_stays_close_to_full_precision() {
    let reference = reference();
    let names = image_names(&reference);
    let images = decode_all(&names);
    for model in MODELS {
        let mut image_stats = Stats::new();
        {
            let mut encoder = image_encoder(model, Precision::Int8);
            for (name, emb) in names.iter().zip(encoder.embed(&images).unwrap()) {
                assert!(emb.as_slice().iter().all(|v| v.is_finite()));
                let full = floats(
                    &reference["models"][key(model)]["image"]["images"][name.as_str()]["embedding"],
                );
                image_stats.add(cosine(emb.as_slice(), &full));
            }
        }
        image_stats.report(&format!("{} int8 vs full, image", key(model)));

        let mut text_stats = Stats::new();
        {
            let mut encoder = text_encoder(model, Precision::Int8);
            for t in reference["models"][key(model)]["text"]["texts"]
                .as_array()
                .unwrap()
            {
                let emb = encoder.embed(t["text"].as_str().unwrap()).unwrap();
                assert!(emb.as_slice().iter().all(|v| v.is_finite()));
                text_stats.add(cosine(emb.as_slice(), &floats(&t["embedding"])));
            }
        }
        text_stats.report(&format!("{} int8 vs full, text", key(model)));
        // The int8 files from these repos are noticeably lossy (the text side more than the
        // picture side; Python onnxruntime gives the same numbers). 0.7 only guards against
        // a broken load; the real question, whether matching pairs still win, is checked in
        // `matching_pairs_score_above_mismatched_ones`.
        assert!(
            image_stats.min > 0.7 && text_stats.min > 0.7,
            "int8 output is unrelated to full precision"
        );
    }
}

#[test]
#[ignore = "needs model files"]
fn matching_pairs_score_above_mismatched_ones() {
    for precision in [Precision::Full, Precision::Int8] {
        for model in MODELS {
            check_pairs(model, precision);
        }
    }
}

fn check_pairs(model: PhotoModel, precision: Precision) {
    // Pictures painted so that the description is obviously true of one picture only.
    let sky = image_from(|_, y| {
        if y < 112 {
            [90, 160, 255]
        } else {
            [60, 170, 60]
        }
    });
    let red = image_from(|_, _| [220, 20, 20]);
    let stripes = image_from(|x, _| {
        if (x / 16) % 2 == 0 {
            [0, 0, 0]
        } else {
            [255, 255, 255]
        }
    });
    let pictures = [sky, red, stripes];
    let texts = [
        "a blue sky above green grass",
        "a plain red picture",
        "black and white vertical stripes",
    ];

    let img: Vec<Embedding> = image_encoder(model, precision).embed(&pictures).unwrap();
    let mut text_enc = text_encoder(model, precision);
    let txt: Vec<Embedding> = texts.iter().map(|t| text_enc.embed(t).unwrap()).collect();
    for i in 0..3 {
        let row: Vec<String> = (0..3)
            .map(|j| format!("{:.4}", img[i].similarity(&txt[j])))
            .collect();
        println!(
            "  {} {precision} picture {i} vs texts: {}",
            key(model),
            row.join("  ")
        );
        let own = img[i].similarity(&txt[i]);
        for j in (0..3).filter(|&j| j != i) {
            assert!(
                own > img[i].similarity(&txt[j]),
                "{} {precision}: picture {i} prefers text {j}",
                key(model)
            );
        }
    }
}

fn image_from(f: impl Fn(u32, u32) -> [u8; 3]) -> spotcast_models::RgbImage {
    spotcast_models::RgbImage::from_fn(224, 224, |x, y| image::Rgb(f(x, y)))
}

#[test]
#[ignore = "needs model files"]
fn batch_and_single_results_agree() {
    let names = image_names(&reference());
    let images = decode_all(&names);
    for model in MODELS {
        let mut encoder = image_encoder(model, Precision::Full);
        let batch = encoder.embed(&images).unwrap();
        let mut worst = 1.0f32;
        for (img, in_batch) in images.iter().zip(&batch) {
            let single = encoder.embed(std::slice::from_ref(img)).unwrap().remove(0);
            worst = worst.min(single.similarity(in_batch));
        }
        println!("{} batch vs single: min cosine {worst:.7}", key(model));
        assert!(worst > 0.9999);
    }
}

#[test]
#[ignore = "needs model files"]
fn ensure_verifies_files_already_on_disk_without_downloading() {
    use spotcast_models::Phase;
    for model in MODELS {
        for precision in [Precision::Full, Precision::Int8] {
            for round in 0..2 {
                let (mut downloaded, mut verified) = (0, 0);
                let mut count = |p: spotcast_models::Progress| match p.phase {
                    Phase::Downloading => downloaded += 1,
                    Phase::Verifying => verified += 1,
                };
                let image = store().ensure_image(model, precision, &mut count).unwrap();
                let text = store().ensure_text(model, precision, &mut count).unwrap();
                assert!(image.onnx.is_file() && text.onnx.is_file() && text.tokenizer.is_file());
                println!(
                    "{} {precision} round {round}: downloaded {downloaded} chunks, verified {verified} chunks",
                    key(model)
                );
                assert_eq!(downloaded, 0, "nothing may be downloaded");
                if round == 1 {
                    assert_eq!(verified, 0, "the marker file means no second hash");
                }
            }
        }
    }
}
