//! The text model that embeds passages and queries: all-MiniLM-L6-v2 at int8. The embed
//! job and search each load their own copy, from the same files.
//!
//! Its key is part of every stored vector, so a new model or precision needs a new key.

use std::path::PathBuf;

use spotcast_models::{
    ModelStore, PassageEncoder, PassageModel as TextModel, PassageModelFiles, Precision, TextRole,
};

use crate::passage_embed::{PassageModel, PassageModelSource};
use crate::passage_tokens::TokenizerCounter;
use crate::photos::model_threads;
use crate::query_model::{TextModel as QueryText, TextModelSource};

const TEXT_MODEL: TextModel = TextModel::MiniLmL6;
const PRECISION: Precision = Precision::Int8;
const KEY: &str = "minilm-l6/int8/v1";
const NOT_INSTALLED: &str = "the text model is not installed";
const LOAD_FAILED: &str = "the text model could not be loaded";
const EMBED_FAILED: &str = "the text model failed";
const COUNT_FAILED: &str = "the text model could not count tokens";

/// The MiniLM text model in the models folder.
pub struct MiniLmSource {
    store: Option<ModelStore>,
}

impl MiniLmSource {
    /// `models_dir` is the folder to look in. None means the default location.
    pub fn new(models_dir: Option<PathBuf>) -> Self {
        let store = match models_dir {
            Some(dir) => Some(ModelStore::at(dir)),
            None => ModelStore::default_location().ok(),
        };
        Self { store }
    }

    fn files(&self) -> Option<PassageModelFiles> {
        self.store
            .as_ref()?
            .installed_passage_model(TEXT_MODEL, PRECISION)
    }
}

impl PassageModelSource for MiniLmSource {
    fn key(&self) -> &str {
        KEY
    }

    fn installed(&self) -> bool {
        self.files().is_some()
    }

    fn load(&self) -> Result<Box<dyn PassageModel>, String> {
        let files = self.files().ok_or(NOT_INSTALLED)?;
        // The same tokenizer.json serves the cutting of text and the counting of tokens.
        let counter =
            TokenizerCounter::load(&files.tokenizer).map_err(|_| LOAD_FAILED.to_string())?;
        let encoder =
            PassageEncoder::load(&files, model_threads()).map_err(|_| LOAD_FAILED.to_string())?;
        let prefix = TEXT_MODEL.prefix(TextRole::Passage);
        let prefix_tokens = encoder
            .count_tokens(prefix)
            .map_err(|_| COUNT_FAILED.to_string())?;
        Ok(Box::new(MiniLm {
            encoder,
            counter,
            prefix_tokens,
        }))
    }
}

struct MiniLm {
    encoder: PassageEncoder,
    counter: TokenizerCounter,
    prefix_tokens: usize,
}

impl PassageModel for MiniLm {
    fn counter(&self) -> &dyn spotcast_core::passages::TokenCounter {
        &self.counter
    }

    fn exact_tokens(&self, text: &str) -> Result<usize, String> {
        self.encoder
            .count_tokens(text)
            .map_err(|_| COUNT_FAILED.to_string())
    }

    fn prefix_tokens(&self) -> usize {
        self.prefix_tokens
    }

    /// One passage per call to the encoder. The benchmark found batch size 1 the fastest,
    /// and an int8 vector then does not depend on the passages next to it in a batch.
    fn embed(&mut self, passages: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        let mut out = Vec::with_capacity(passages.len());
        for passage in passages {
            let vectors = self
                .encoder
                .embed(TextRole::Passage, std::slice::from_ref(passage))
                .map_err(|_| EMBED_FAILED.to_string())?;
            out.extend(vectors.iter().map(|v| v.as_slice().to_vec()));
        }
        Ok(out)
    }
}

/// The same model for search queries.
pub struct MiniLmQuerySource(MiniLmSource);

impl MiniLmQuerySource {
    /// `models_dir` is the folder to look in. None means the default location.
    pub fn new(models_dir: Option<PathBuf>) -> Self {
        Self(MiniLmSource::new(models_dir))
    }
}

impl TextModelSource for MiniLmQuerySource {
    fn installed(&self) -> bool {
        self.0.files().is_some()
    }

    fn load(&self) -> Result<Box<dyn QueryText>, String> {
        let files = self.0.files().ok_or(NOT_INSTALLED)?;
        let encoder =
            PassageEncoder::load(&files, model_threads()).map_err(|_| LOAD_FAILED.to_string())?;
        Ok(Box::new(MiniLmQuery(encoder)))
    }
}

struct MiniLmQuery(PassageEncoder);

impl QueryText for MiniLmQuery {
    fn embed(&mut self, text: &str) -> Result<Vec<f32>, String> {
        let vectors = self
            .0
            .embed(TextRole::Query, &[text])
            .map_err(|_| EMBED_FAILED.to_string())?;
        vectors
            .first()
            .map(|v| v.as_slice().to_vec())
            .ok_or_else(|| EMBED_FAILED.to_string())
    }
}
