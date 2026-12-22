use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use image::RgbImage;
use ort::environment::Environment;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::Tensor;
use tokenizers::{EncodeOptions, PaddingParams, Tokenizer, TruncationParams};

use crate::PhotoModel;
use crate::embedding::Embedding;
use crate::error::{Error, Result};
use crate::preprocess::{INPUT_SIZE, preprocess_image};
use crate::store::{ImageFiles, TextFiles};

/// Pictures sent through the network at once; bigger slices are split.
const MAX_BATCH: usize = 16;

/// Pictures per inference call that were fastest for each photo model, measured on
/// an AMD Ryzen 7 7435HS with 8 threads at full precision over 100 photos (see
/// eval/reports/2026-12-18-photo-models.md). CLIP is fastest at 16. SigLIP2 is
/// fastest at 2, but 1 was within about 1% of it. Int8 was not swept.
pub fn preferred_batch_size(model: PhotoModel) -> usize {
    match model {
        PhotoModel::ClipVitB32 => 16,
        PhotoModel::Siglip2B16 => 2,
    }
}

/// Turns pictures into vectors in the shared image-text space.
pub struct ImageEncoder {
    model: PhotoModel,
    path: PathBuf,
    session: Session,
    output: String,
    dim: usize,
}

/// Turns text into vectors in the shared image-text space.
pub struct TextEncoder {
    model: PhotoModel,
    path: PathBuf,
    session: Session,
    tokenizer: Tokenizer,
    options: EncodeOptions,
    has_attention_mask: bool,
    output: String,
    dim: usize,
}

/// ONNX Runtime allows one environment per process, so all encoders share this one.
fn environment() -> std::result::Result<&'static Environment, String> {
    static ENV: OnceLock<std::result::Result<Environment, String>> = OnceLock::new();
    ENV.get_or_init(|| ort::init().build().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(Clone::clone)
}

pub(crate) fn load_session(path: &Path, threads: usize, memory_pattern: bool) -> Result<Session> {
    load_session_with(path, threads, memory_pattern, true)
}

/// As `load_session`, and `arena` says whether ONNX Runtime keeps its memory arena. The arena
/// keeps every block it allocated for a shape, so models fed pictures of many shapes grow without
/// limit; the OCR models turn it off (see eval/reports/2026-12-22-ocr.md).
pub(crate) fn load_session_with(
    path: &Path,
    threads: usize,
    memory_pattern: bool,
    arena: bool,
) -> Result<Session> {
    fn fail<T>(path: &Path) -> impl Fn(ort::Error<T>) -> Error + '_ {
        |e| Error::ModelLoad {
            path: path.to_path_buf(),
            message: e.to_string(),
        }
    }
    if !path.is_file() {
        return Err(Error::Io {
            path: path.to_path_buf(),
            source: std::io::Error::from(std::io::ErrorKind::NotFound),
        });
    }
    let env = environment().map_err(|message| Error::ModelLoad {
        path: path.to_path_buf(),
        message,
    })?;
    let cpu = ort::ep::CPU::default().with_arena_allocator(arena).build();
    Session::builder(env)
        .map_err(fail(path))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(fail(path))?
        .with_intra_threads(threads.max(1))
        .map_err(fail(path))?
        .with_inter_threads(1)
        .map_err(fail(path))?
        .with_memory_pattern(memory_pattern)
        .map_err(fail(path))?
        .with_execution_providers([cpu])
        .map_err(fail(path))?
        .commit_from_file(path)
        .map_err(fail(path))
}

/// Picks the output that lives in the shared image-text space.
pub(crate) fn pick_output(session: &Session, path: &Path, wanted: &[&str]) -> Result<String> {
    for name in wanted {
        if session.outputs().iter().any(|o| o.name() == *name) {
            return Ok((*name).to_string());
        }
    }
    let have: Vec<_> = session
        .outputs()
        .iter()
        .map(|o| o.name().to_string())
        .collect();
    Err(Error::ModelShape {
        path: path.to_path_buf(),
        message: format!("none of the outputs {wanted:?} exist; the model has {have:?}"),
    })
}

pub(crate) fn require_input(session: &Session, path: &Path, name: &str) -> Result<()> {
    if session.inputs().iter().any(|i| i.name() == name) {
        return Ok(());
    }
    let have: Vec<_> = session
        .inputs()
        .iter()
        .map(|i| i.name().to_string())
        .collect();
    Err(Error::ModelShape {
        path: path.to_path_buf(),
        message: format!("expected an input named {name:?}; the model has {have:?}"),
    })
}

/// Splits the model's flat output into `rows` unit vectors.
fn rows_to_embeddings(
    path: &Path,
    shape: &[i64],
    data: &[f32],
    rows: usize,
) -> Result<Vec<Embedding>> {
    let bad = |message: String| Error::ModelShape {
        path: path.to_path_buf(),
        message,
    };
    if shape.len() != 2 || shape[0] != rows as i64 || shape[1] <= 0 {
        return Err(bad(format!(
            "expected output shape [{rows}, dim], got {shape:?}"
        )));
    }
    let dim = shape[1] as usize;
    if data.len() != rows * dim {
        return Err(bad(format!(
            "output has {} numbers, expected {}",
            data.len(),
            rows * dim
        )));
    }
    data.chunks_exact(dim)
        .map(|row| Embedding::from_raw(row.to_vec()))
        .collect()
}

impl ImageEncoder {
    /// Loads the vision half of a model. `threads` is the number of CPU threads for inference.
    pub fn load(files: &ImageFiles, threads: usize) -> Result<Self> {
        let session = load_session(&files.onnx, threads, true)?;
        require_input(&session, &files.onnx, "pixel_values")?;
        let output = pick_output(&session, &files.onnx, &["image_embeds", "pooler_output"])?;
        let mut encoder = Self {
            model: files.model,
            path: files.onnx.clone(),
            session,
            output,
            dim: 0,
        };
        // Learn the vector length by running one blank picture.
        let probe = RgbImage::new(INPUT_SIZE, INPUT_SIZE);
        encoder.dim = encoder.embed(&[probe])?[0].dim();
        Ok(encoder)
    }

    pub fn dim(&self) -> usize {
        self.dim
    }

    /// One vector per picture, in order.
    pub fn embed(&mut self, images: &[RgbImage]) -> Result<Vec<Embedding>> {
        let mut out = Vec::with_capacity(images.len());
        for chunk in images.chunks(MAX_BATCH) {
            let inputs = chunk
                .iter()
                .map(|img| preprocess_image(self.model, img))
                .collect::<Result<Vec<_>>>()?;
            out.extend(self.embed_preprocessed(&inputs)?);
        }
        Ok(out)
    }

    /// Like `embed`, but takes pictures already preprocessed by `preprocess_image`,
    /// each `3 * INPUT_SIZE * INPUT_SIZE` numbers long. Returns one vector per input, in order.
    pub fn embed_preprocessed(&mut self, inputs: &[Vec<f32>]) -> Result<Vec<Embedding>> {
        let picture_len = 3 * (INPUT_SIZE * INPUT_SIZE) as usize;
        if let Some(bad) = inputs.iter().find(|input| input.len() != picture_len) {
            return Err(Error::Inference {
                path: self.path.clone(),
                message: format!(
                    "a preprocessed picture has {} numbers, expected {picture_len}",
                    bad.len()
                ),
            });
        }
        let mut out = Vec::with_capacity(inputs.len());
        for chunk in inputs.chunks(MAX_BATCH) {
            let side = INPUT_SIZE as i64;
            let mut pixels = Vec::with_capacity(chunk.len() * picture_len);
            for input in chunk {
                pixels.extend_from_slice(input);
            }
            let infer = |e: ort::Error| Error::Inference {
                path: self.path.clone(),
                message: e.to_string(),
            };
            let tensor =
                Tensor::from_array(([chunk.len() as i64, 3, side, side], pixels)).map_err(infer)?;
            let outputs = self
                .session
                .run(ort::inputs!["pixel_values" => tensor])
                .map_err(infer)?;
            let (shape, data) = outputs[self.output.as_str()]
                .try_extract_tensor::<f32>()
                .map_err(infer)?;
            out.extend(rows_to_embeddings(&self.path, shape, data, chunk.len())?);
        }
        Ok(out)
    }
}

impl TextEncoder {
    /// Loads the text half of a model with its tokenizer.
    pub fn load(files: &TextFiles, threads: usize) -> Result<Self> {
        let tok_err = |message: String| Error::Tokenizer {
            path: files.tokenizer.clone(),
            message,
        };
        let tokenizer =
            tokenizers::from_file(&files.tokenizer).map_err(|e| tok_err(e.to_string()))?;
        let options = match files.model {
            // At most 77 tokens, the start and end tokens included. The tokenizer
            // reserves room for them, so a long text keeps its end token.
            PhotoModel::ClipVitB32 => EncodeOptions::default()
                .with_truncation(TruncationParams::new(77))
                .without_padding(),
            // Exactly 64 tokens: the model reads its answer from the last position.
            PhotoModel::Siglip2B16 => {
                let pad_id = tokenizer
                    .token_to_id("<pad>")
                    .ok_or_else(|| tok_err("the tokenizer has no <pad> token".to_string()))?;
                EncodeOptions::default()
                    .with_truncation(TruncationParams::new(64))
                    .with_padding(
                        PaddingParams::fixed(64)
                            .with_pad_id(pad_id)
                            .with_pad_token("<pad>"),
                    )
            }
        };

        let session = load_session(&files.onnx, threads, false)?;
        require_input(&session, &files.onnx, "input_ids")?;
        let has_attention_mask = session
            .inputs()
            .iter()
            .any(|i| i.name() == "attention_mask");
        let output = pick_output(&session, &files.onnx, &["text_embeds", "pooler_output"])?;
        let mut encoder = Self {
            model: files.model,
            path: files.onnx.clone(),
            session,
            tokenizer,
            options,
            has_attention_mask,
            output,
            dim: 0,
        };
        encoder.dim = encoder.embed("a photo")?.dim();
        Ok(encoder)
    }

    pub fn dim(&self) -> usize {
        self.dim
    }

    /// The token ids this encoder feeds the model for `text`.
    pub fn token_ids(&self, text: &str) -> Result<Vec<u32>> {
        let prepared;
        let text = match self.model {
            // SigLIP2 was trained on lowercase text.
            PhotoModel::Siglip2B16 => {
                prepared = text.to_lowercase();
                prepared.as_str()
            }
            PhotoModel::ClipVitB32 => text,
        };
        let tok_err = |e: tokenizers::Error| Error::Tokenizer {
            path: self.path.clone(),
            message: e.to_string(),
        };
        let encodings = self
            .tokenizer
            .encode(text, &self.options)
            .wait()
            .map_err(tok_err)?;
        let encoding = encodings.first().ok_or_else(|| Error::Tokenizer {
            path: self.path.clone(),
            message: "the tokenizer returned nothing".to_string(),
        })?;
        Ok(encoding.ids().to_vec())
    }

    pub fn embed(&mut self, text: &str) -> Result<Embedding> {
        let ids: Vec<i64> = self.token_ids(text)?.into_iter().map(i64::from).collect();
        let infer = |e: ort::Error| Error::Inference {
            path: self.path.clone(),
            message: e.to_string(),
        };
        let shape = [1i64, ids.len() as i64];
        let outputs = if self.has_attention_mask {
            let mask = vec![1i64; ids.len()];
            self.session.run(ort::inputs![
                "input_ids" => Tensor::from_array((shape, ids)).map_err(infer)?,
                "attention_mask" => Tensor::from_array((shape, mask)).map_err(infer)?,
            ])
        } else {
            self.session
                .run(ort::inputs!["input_ids" => Tensor::from_array((shape, ids)).map_err(infer)?])
        }
        .map_err(infer)?;
        let (out_shape, data) = outputs[self.output.as_str()]
            .try_extract_tensor::<f32>()
            .map_err(infer)?;
        Ok(rows_to_embeddings(&self.path, out_shape, data, 1)?.remove(0))
    }
}
