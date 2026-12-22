//! Reads the text in a picture with PP-OCRv6 (PaddlePaddle, Apache-2.0), run through ONNX
//! Runtime. The steps follow PaddleOCR's own pipeline:
//!
//! 1. the detector finds text areas on a probability map (`detect`),
//! 2. each area is cut out, scaled to a height of 48 and read one line at a time by the
//!    recogniser (`recognise`), decoded greedily with CTC,
//! 3. lines are put in reading order (`order`).
//!
//! The geometry, the YAML reading and the decoding are plain Rust with no new crates. The
//! models are loaded once and reused; `read` takes `&mut self` because ONNX Runtime runs
//! one call at a time per session.

mod detect;
mod geometry;
mod order;
mod recognise;
mod yaml;

use std::path::{Path, PathBuf};

use image::RgbImage;
use image::imageops::{self, FilterType};
use ort::session::Session;
use ort::value::Tensor;

use crate::encoder::load_session_with;
use crate::error::{Error, Result};
use crate::store::OcrFiles;

use detect::{DetParams, boxes_from_map, det_size};
use geometry::Quad;
use order::{Line, reading_order};
use recognise::{MIN_CONFIDENCE, REC_HEIGHT, crop_tensor, ctc_greedy, rec_shape};
use yaml::{parse_character_dict, parse_det_params};

/// The detector's input normalisation, one value per channel in blue, green, red order.
/// These are the ImageNet values that PaddleOCR uses.
const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const STD: [f32; 3] = [0.229, 0.224, 0.225];

/// Reads text in pictures. Holds two ONNX sessions, which take a few hundred MiB for the
/// small model and less for the tiny one.
pub struct OcrReader {
    det: Session,
    rec: Session,
    det_path: PathBuf,
    rec_path: PathBuf,
    params: DetParams,
    chars: Vec<String>,
    /// Whether the recogniser's output is already probabilities (softmax inside the
    /// model) or raw scores. Found once at load time.
    probabilities: bool,
}

impl OcrReader {
    /// Loads both models and their character list. `threads` is the number of threads
    /// ONNX Runtime uses for one picture.
    ///
    /// Fails clearly if the recogniser's number of outputs does not match the character
    /// list (blank, one class per character, and a space), since then every line would be
    /// read with the wrong characters.
    pub fn load(files: &OcrFiles, threads: usize) -> Result<Self> {
        let read = |path: &Path| {
            std::fs::read_to_string(path).map_err(|source| Error::Io {
                path: path.to_path_buf(),
                source,
            })
        };
        let yml_error = |path: &Path| {
            let path = path.to_path_buf();
            move |e: Error| Error::ModelLoad {
                path,
                message: e.to_string(),
            }
        };
        let params = parse_det_params(&read(&files.det_yml)?).map_err(yml_error(&files.det_yml))?;
        let chars =
            parse_character_dict(&read(&files.rec_yml)?).map_err(yml_error(&files.rec_yml))?;
        // No arena: pictures of many shapes would otherwise grow the memory without limit.
        let det = load_session_with(&files.det, threads, false, false)?;
        let rec = load_session_with(&files.rec, threads, false, false)?;
        if det.inputs().is_empty() || det.outputs().is_empty() {
            return Err(Error::ModelShape {
                path: files.det.clone(),
                message: "the detector has no input or no output".to_string(),
            });
        }
        if rec.inputs().is_empty() || rec.outputs().is_empty() {
            return Err(Error::ModelShape {
                path: files.rec.clone(),
                message: "the recogniser has no input or no output".to_string(),
            });
        }
        let mut reader = Self {
            det,
            rec,
            det_path: files.det.clone(),
            rec_path: files.rec.clone(),
            params,
            chars,
            probabilities: false,
        };
        // One dummy line finds the output size and whether the values are probabilities.
        let (out, steps, classes) = reader.run_rec(vec![0.0; 3 * REC_HEIGHT as usize * 32], 32)?;
        let expected = reader.chars.len() + 2;
        if classes != expected || steps == 0 {
            return Err(Error::ModelShape {
                path: files.rec.clone(),
                message: format!(
                    "the recogniser has {classes} outputs per step but its character list has {} characters, so it needs {expected}",
                    reader.chars.len()
                ),
            });
        }
        reader.probabilities = is_probability_row(&out[..classes]);
        Ok(reader)
    }

    /// The text of a picture: lines separated by '\n', in reading order. A picture with no
    /// text, or no text the models are confident about, gives an empty string.
    pub fn read(&mut self, img: &RgbImage) -> Result<String> {
        if img.width() == 0 || img.height() == 0 {
            return Ok(String::new());
        }
        let quads = self.detect(img)?;
        let mut lines = Vec::with_capacity(quads.len());
        for quad in &quads {
            let (out_w, out_h, rotated) = rec_shape(quad);
            let data = crop_tensor(img, quad, out_w, out_h, rotated);
            let (out, steps, classes) = self.run_rec(data, out_w)?;
            let decoded = ctc_greedy(&out, steps, classes, &self.chars, self.probabilities);
            if decoded.text.is_empty() || decoded.confidence < MIN_CONFIDENCE {
                continue;
            }
            let (left, top, right, bottom) = geometry::bounds(quad);
            lines.push(Line {
                text: decoded.text,
                left,
                top,
                right,
                bottom,
            });
        }
        Ok(reading_order(&lines))
    }

    /// The text boxes of a picture, in picture coordinates.
    fn detect(&mut self, img: &RgbImage) -> Result<Vec<Quad>> {
        let (w, h) = img.dimensions();
        let (dw, dh) = det_size(w, h);
        let scaled;
        let src = if (dw, dh) == (w, h) {
            img
        } else {
            scaled = imageops::resize(img, dw, dh, FilterType::Triangle);
            &scaled
        };
        let plane = dw as usize * dh as usize;
        let mut data = vec![0f32; 3 * plane];
        for (x, y, px) in src.enumerate_pixels() {
            let i = y as usize * dw as usize + x as usize;
            for c in 0..3 {
                // Channel c of the tensor is blue, green or red: the picture's byte 2 - c.
                let v = f32::from(px.0[2 - c]) / 255.0;
                data[c * plane + i] = (v - MEAN[c]) / STD[c];
            }
        }
        let name = self.det.inputs()[0].name().to_string();
        let out_name = self.det.outputs()[0].name().to_string();
        let tensor = Tensor::from_array(([1i64, 3, i64::from(dh), i64::from(dw)], data))
            .map_err(|e| inference(&self.det_path, e))?;
        let outputs = self
            .det
            .run(ort::inputs![name.as_str() => tensor])
            .map_err(|e| inference(&self.det_path, e))?;
        let (shape, map) = outputs[out_name.as_str()]
            .try_extract_tensor::<f32>()
            .map_err(|e| inference(&self.det_path, e))?;
        if map.len() != plane {
            return Err(Error::ModelShape {
                path: self.det_path.clone(),
                message: format!(
                    "the detector gave {} values for a {dw} x {dh} input, expected {plane} (shape {:?})",
                    map.len(),
                    shape.iter().copied().collect::<Vec<i64>>()
                ),
            });
        }
        Ok(boxes_from_map(
            map,
            dw as usize,
            dh as usize,
            &self.params,
            w,
            h,
        ))
    }

    /// One line through the recogniser. `data` is the crop in the layout `crop_tensor`
    /// makes; the output is `steps` rows of `classes` values.
    fn run_rec(&mut self, data: Vec<f32>, width: u32) -> Result<(Vec<f32>, usize, usize)> {
        let name = self.rec.inputs()[0].name().to_string();
        let out_name = self.rec.outputs()[0].name().to_string();
        let shape = [1i64, 3, i64::from(REC_HEIGHT), i64::from(width)];
        let tensor = Tensor::from_array((shape, data)).map_err(|e| inference(&self.rec_path, e))?;
        let outputs = self
            .rec
            .run(ort::inputs![name.as_str() => tensor])
            .map_err(|e| inference(&self.rec_path, e))?;
        let (shape, values) = outputs[out_name.as_str()]
            .try_extract_tensor::<f32>()
            .map_err(|e| inference(&self.rec_path, e))?;
        let dims: Vec<i64> = shape.iter().copied().collect();
        let classes = dims.last().copied().unwrap_or(0).max(0) as usize;
        let steps = if dims.len() >= 2 {
            dims[dims.len() - 2].max(0) as usize
        } else {
            0
        };
        if classes == 0 || steps * classes != values.len() {
            return Err(Error::ModelShape {
                path: self.rec_path.clone(),
                message: format!("unexpected output shape {dims:?}"),
            });
        }
        Ok((values.to_vec(), steps, classes))
    }
}

/// Whether one row of values is a probability distribution.
fn is_probability_row(row: &[f32]) -> bool {
    let sum: f32 = row.iter().sum();
    row.iter().all(|v| (0.0..=1.0).contains(v)) && (sum - 1.0).abs() < 1e-2
}

fn inference(path: &Path, e: impl std::fmt::Display) -> Error {
    Error::Inference {
        path: path.to_path_buf(),
        message: e.to_string(),
    }
}
