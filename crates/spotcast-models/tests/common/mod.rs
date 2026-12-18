#![allow(dead_code)]

use std::path::{Path, PathBuf};

use serde_json::Value;
use spotcast_models::PhotoModel;

pub fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// The reference data made by eval/reference/make_reference.py.
pub fn reference() -> Value {
    let text =
        std::fs::read_to_string(fixture("reference.json")).expect("reference.json is committed");
    serde_json::from_str(&text).unwrap()
}

pub fn key(model: PhotoModel) -> &'static str {
    match model {
        PhotoModel::ClipVitB32 => "clip",
        PhotoModel::Siglip2B16 => "siglip2",
    }
}

pub fn floats(v: &Value) -> Vec<f32> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_f64().unwrap() as f32)
        .collect()
}

pub fn cosine(a: &[f32], b: &[f32]) -> f64 {
    assert_eq!(a.len(), b.len());
    let dot: f64 = a
        .iter()
        .zip(b)
        .map(|(x, y)| f64::from(*x) * f64::from(*y))
        .sum();
    let na: f64 = a.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>().sqrt();
    let nb: f64 = b.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>().sqrt();
    dot / (na * nb)
}
