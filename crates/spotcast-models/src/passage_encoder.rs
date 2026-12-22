//! Turns passages and queries into vectors for text search. Three small text models
//! are candidates, compared by `eval/run_text_benchmark.sh`.
//!
//! Each model has its own pooling (how token vectors become one vector) and its own
//! query and passage prefixes. Getting either wrong costs search quality without any
//! error, so the rules live here, next to the code that uses them.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use ort::session::Session;
use ort::value::Tensor;
use tokenizers::{EncodeOptions, PaddingParams, Tokenizer, TruncationParams};

use crate::embedding::Embedding;
use crate::encoder::{load_session, pick_output, require_input};
use crate::error::{Error, Result};
use crate::store::PassageModelFiles;

/// Texts sent through the network at once; bigger slices are split.
const MAX_BATCH: usize = 16;

/// Longest input the models accept, special tokens included. Longer texts are cut.
const MAX_TOKENS: usize = 512;

/// The three candidate text models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PassageModel {
    /// all-MiniLM-L6-v2: 6 layers, 384 numbers, English only.
    MiniLmL6,
    /// bge-small-en-v1.5: 12 layers, 384 numbers, English only.
    BgeSmallEn,
    /// multilingual-e5-small: 12 layers, 384 numbers, about 100 languages.
    MultilingualE5Small,
}

/// Whether a text is a search query or a passage to be found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextRole {
    Query,
    Passage,
}

/// How the token vectors of one text become one vector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pooling {
    /// Average over the real tokens (padding is ignored).
    Mean,
    /// Take the first token, which the model trains to stand for the whole text.
    Cls,
}

impl PassageModel {
    pub(crate) fn pooling(self) -> Pooling {
        match self {
            Self::MiniLmL6 | Self::MultilingualE5Small => Pooling::Mean,
            Self::BgeSmallEn => Pooling::Cls,
        }
    }

    /// The text put in front of every input of this role. Empty when the model needs none.
    pub fn prefix(self, role: TextRole) -> &'static str {
        match (self, role) {
            (Self::MiniLmL6, _) => "",
            // bge asks for an instruction on queries only.
            (Self::BgeSmallEn, TextRole::Query) => {
                "Represent this sentence for searching relevant passages: "
            }
            (Self::BgeSmallEn, TextRole::Passage) => "",
            // e5 was trained with these two prefixes and gives poor results without them.
            (Self::MultilingualE5Small, TextRole::Query) => "query: ",
            (Self::MultilingualE5Small, TextRole::Passage) => "passage: ",
        }
    }

    /// The padding token the tokenizer must have. BERT uses [PAD], XLM-R uses <pad>.
    pub(crate) fn pad_token(self) -> &'static str {
        match self {
            Self::MiniLmL6 | Self::BgeSmallEn => "[PAD]",
            Self::MultilingualE5Small => "<pad>",
        }
    }
}

impl fmt::Display for PassageModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MiniLmL6 => "minilm",
            Self::BgeSmallEn => "bge-small",
            Self::MultilingualE5Small => "e5-small",
        })
    }
}

impl FromStr for PassageModel {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "minilm" => Ok(Self::MiniLmL6),
            "bge-small" => Ok(Self::BgeSmallEn),
            "e5-small" => Ok(Self::MultilingualE5Small),
            _ => Err(Error::Parse {
                what: "text model (expected \"minilm\", \"bge-small\" or \"e5-small\")",
                value: s.to_string(),
            }),
        }
    }
}

/// Pools `[batch, seq, dim]` token vectors into one raw vector per text. `mask` holds
/// 1 for a real token and 0 for padding, with `batch * seq` entries.
pub(crate) fn pool(
    hidden: &[f32],
    mask: &[i64],
    batch: usize,
    seq: usize,
    dim: usize,
    pooling: Pooling,
) -> std::result::Result<Vec<Vec<f32>>, String> {
    if hidden.len() != batch * seq * dim || mask.len() != batch * seq {
        return Err(format!(
            "hidden states have {} numbers and the mask {} entries, expected {} and {}",
            hidden.len(),
            mask.len(),
            batch * seq * dim,
            batch * seq
        ));
    }
    Ok((0..batch)
        .map(|b| match pooling {
            Pooling::Cls => hidden[b * seq * dim..b * seq * dim + dim].to_vec(),
            Pooling::Mean => {
                let mut sum = vec![0f32; dim];
                let mut count = 0f32;
                for (s, &m) in mask[b * seq..(b + 1) * seq].iter().enumerate() {
                    if m == 0 {
                        continue;
                    }
                    count += 1.0;
                    let base = (b * seq + s) * dim;
                    for (acc, x) in sum.iter_mut().zip(&hidden[base..base + dim]) {
                        *acc += x;
                    }
                }
                // A text with no real token gives zeros, which Embedding rejects.
                sum.iter_mut().for_each(|x| *x /= count.max(1.0));
                sum
            }
        })
        .collect())
}

/// Embeds passages and queries with one candidate text model.
pub struct PassageEncoder {
    model: PassageModel,
    path: PathBuf,
    session: Session,
    tokenizer: Tokenizer,
    /// Truncated to 512 tokens and padded to the longest text in a batch.
    content: EncodeOptions,
    /// The exact token count: no special tokens, no cut, no padding.
    counting: EncodeOptions,
    has_token_type: bool,
    output: String,
    dim: usize,
}

impl PassageEncoder {
    /// Loads a text model with its tokenizer. `threads` is the number of CPU threads.
    pub fn load(files: &PassageModelFiles, threads: usize) -> Result<Self> {
        let tok_err = |message: String| Error::Tokenizer {
            path: files.tokenizer.clone(),
            message,
        };
        let tokenizer =
            tokenizers::from_file(&files.tokenizer).map_err(|e| tok_err(e.to_string()))?;
        let pad_token = files.model.pad_token();
        let pad_id = tokenizer
            .token_to_id(pad_token)
            .ok_or_else(|| tok_err(format!("the tokenizer has no {pad_token} token")))?;
        // Set both explicitly: the tokenizer file may carry its own cut or padding.
        // PaddingParams is non-exhaustive, so its fields are set one by one.
        let mut padding = PaddingParams::default();
        padding.pad_id = pad_id;
        padding.pad_token = pad_token.to_string();
        let content = EncodeOptions::default()
            .with_truncation(TruncationParams::new(MAX_TOKENS))
            .with_padding(padding);
        let counting = EncodeOptions::default()
            .with_add_special_tokens(false)
            .without_truncation()
            .without_padding();

        let session = load_session(&files.onnx, threads, false)?;
        require_input(&session, &files.onnx, "input_ids")?;
        require_input(&session, &files.onnx, "attention_mask")?;
        let has_token_type = session
            .inputs()
            .iter()
            .any(|i| i.name() == "token_type_ids");
        let output = pick_output(&session, &files.onnx, &["last_hidden_state"])?;
        let mut encoder = Self {
            model: files.model,
            path: files.onnx.clone(),
            session,
            tokenizer,
            content,
            counting,
            has_token_type,
            output,
            dim: 0,
        };
        // Learn the vector length by embedding one word.
        encoder.dim = encoder.embed(TextRole::Passage, &["probe"])?[0].dim();
        Ok(encoder)
    }

    pub fn dim(&self) -> usize {
        self.dim
    }

    /// The exact number of tokens of `text`, without special tokens, prefix or cut.
    pub fn count_tokens(&self, text: &str) -> Result<usize> {
        let encodings = self
            .tokenizer
            .encode(text, &self.counting)
            .wait()
            .map_err(|e| self.tokenizer_error(e))?;
        Ok(encodings.first().map_or(0, |e| e.len()))
    }

    /// One vector per text, in order. The prefix for `role` is added here.
    pub fn embed(&mut self, role: TextRole, texts: &[&str]) -> Result<Vec<Embedding>> {
        let prefix = self.model.prefix(role);
        let mut out = Vec::with_capacity(texts.len());
        for chunk in texts.chunks(MAX_BATCH) {
            let owned: Vec<String> = chunk.iter().map(|t| format!("{prefix}{t}")).collect();
            let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
            out.extend(self.run_batch(&refs)?);
        }
        Ok(out)
    }

    fn tokenizer_error(&self, e: tokenizers::Error) -> Error {
        Error::Tokenizer {
            path: self.path.clone(),
            message: e.to_string(),
        }
    }

    /// Runs one batch of already-prefixed texts (at most `MAX_BATCH`).
    fn run_batch(&mut self, texts: &[&str]) -> Result<Vec<Embedding>> {
        let encodings = self
            .tokenizer
            .encode(texts.to_vec(), &self.content)
            .wait()
            .map_err(|e| self.tokenizer_error(e))?;
        let batch = encodings.len();
        let seq = encodings.iter().map(|e| e.len()).max().unwrap_or(0);
        let pad_id = self
            .tokenizer
            .token_to_id(self.model.pad_token())
            .unwrap_or_default();
        let mut ids = vec![i64::from(pad_id); batch * seq];
        let mut mask = vec![0i64; batch * seq];
        for (b, e) in encodings.iter().enumerate() {
            // The tokenizer reports no mask when nothing was padded, so every token is real.
            let real_owned;
            let real: &[u8] = match e.attention_mask() {
                Some(m) => m,
                None => {
                    real_owned = vec![1u8; e.ids().len()];
                    &real_owned
                }
            };
            if real.len() != e.ids().len() {
                return Err(Error::Tokenizer {
                    path: self.path.clone(),
                    message: "the tokenizer gave masks of the wrong length".to_string(),
                });
            }
            for (s, (&id, &m)) in e.ids().iter().zip(real).enumerate() {
                ids[b * seq + s] = i64::from(id);
                mask[b * seq + s] = i64::from(m);
            }
        }

        let infer = |e: ort::Error| Error::Inference {
            path: self.path.clone(),
            message: e.to_string(),
        };
        let shape = [batch as i64, seq as i64];
        let ids_t = Tensor::from_array((shape, ids)).map_err(infer)?;
        let mask_t = Tensor::from_array((shape, mask.clone())).map_err(infer)?;
        let outputs = if self.has_token_type {
            let types_t = Tensor::from_array((shape, vec![0i64; batch * seq])).map_err(infer)?;
            self.session.run(ort::inputs![
                "input_ids" => ids_t,
                "attention_mask" => mask_t,
                "token_type_ids" => types_t,
            ])
        } else {
            self.session.run(ort::inputs![
                "input_ids" => ids_t,
                "attention_mask" => mask_t,
            ])
        }
        .map_err(infer)?;
        let (out_shape, data) = outputs[self.output.as_str()]
            .try_extract_tensor::<f32>()
            .map_err(infer)?;
        if out_shape.len() != 3 || out_shape[0] != batch as i64 || out_shape[1] != seq as i64 {
            return Err(Error::ModelShape {
                path: self.path.clone(),
                message: format!("expected output shape [{batch}, {seq}, dim], got {out_shape:?}"),
            });
        }
        let dim = out_shape[2];
        if dim <= 0 {
            return Err(Error::ModelShape {
                path: self.path.clone(),
                message: format!("the output has no width: {out_shape:?}"),
            });
        }
        let raw = pool(data, &mask, batch, seq, dim as usize, self.model.pooling()).map_err(
            |message| Error::Inference {
                path: self.path.clone(),
                message,
            },
        )?;
        raw.into_iter().map(Embedding::from_raw).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for m in [
            PassageModel::MiniLmL6,
            PassageModel::BgeSmallEn,
            PassageModel::MultilingualE5Small,
        ] {
            assert_eq!(m.to_string().parse::<PassageModel>().unwrap(), m);
        }
        assert_eq!(PassageModel::MiniLmL6.to_string(), "minilm");
        assert!("clip".parse::<PassageModel>().is_err());
    }

    #[test]
    fn prefixes_match_each_model() {
        assert_eq!(PassageModel::MiniLmL6.prefix(TextRole::Query), "");
        assert_eq!(PassageModel::MiniLmL6.prefix(TextRole::Passage), "");
        assert_eq!(
            PassageModel::BgeSmallEn.prefix(TextRole::Query),
            "Represent this sentence for searching relevant passages: "
        );
        assert_eq!(PassageModel::BgeSmallEn.prefix(TextRole::Passage), "");
        assert_eq!(
            PassageModel::MultilingualE5Small.prefix(TextRole::Query),
            "query: "
        );
        assert_eq!(
            PassageModel::MultilingualE5Small.prefix(TextRole::Passage),
            "passage: "
        );
    }

    #[test]
    fn mean_pooling_ignores_padding() {
        // Batch of two, three positions each, dim 2. The second text has one padding slot.
        let hidden = [
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, //
            10.0, 20.0, 30.0, 40.0, 900.0, 900.0,
        ];
        let mask = [1, 1, 1, 1, 1, 0];
        let rows = pool(&hidden, &mask, 2, 3, 2, Pooling::Mean).unwrap();
        assert_eq!(rows[0], vec![3.0, 4.0]);
        assert_eq!(rows[1], vec![20.0, 30.0]);
    }

    #[test]
    fn cls_pooling_takes_the_first_token() {
        let hidden = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
        let mask = [1, 1, 0, 0];
        let rows = pool(&hidden, &mask, 2, 2, 2, Pooling::Cls).unwrap();
        assert_eq!(rows[0], vec![1.0, 2.0]);
        assert_eq!(rows[1], vec![5.0, 6.0]);
    }

    #[test]
    fn pooling_rejects_wrong_sizes() {
        assert!(pool(&[1.0; 5], &[1; 2], 1, 2, 3, Pooling::Mean).is_err());
        assert!(pool(&[1.0; 6], &[1; 3], 1, 2, 3, Pooling::Mean).is_err());
    }

    #[test]
    fn a_missing_model_file_is_an_error() {
        let files = PassageModelFiles {
            model: PassageModel::MiniLmL6,
            precision: crate::Precision::Int8,
            onnx: PathBuf::from("/no/such/dir/model_int8.onnx"),
            tokenizer: PathBuf::from("/no/such/dir/tokenizer.json"),
        };
        assert!(PassageEncoder::load(&files, 1).is_err());
    }

    #[test]
    fn pooling_per_model() {
        assert_eq!(PassageModel::BgeSmallEn.pooling(), Pooling::Cls);
        assert_eq!(PassageModel::MiniLmL6.pooling(), Pooling::Mean);
        assert_eq!(PassageModel::MultilingualE5Small.pooling(), Pooling::Mean);
    }
}
