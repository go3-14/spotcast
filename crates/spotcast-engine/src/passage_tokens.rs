//! Joins the passage splitter (in the core) to a real tokenizer (in the models crate).
//!
//! The core must not depend on the models crate, and the models crate knows nothing of
//! the core. The engine sees both, so the small adapter lives here.

use std::ops::Range;
use std::path::Path;

use spotcast_core::passages::TokenCounter;
use spotcast_core::{Error, Result};
use spotcast_models::HfTokenCounter;

/// A model's tokenizer, as the passage splitter wants it.
pub struct TokenizerCounter(HfTokenCounter);

impl TokenizerCounter {
    /// Loads the `tokenizer.json` of a text model.
    pub fn load(path: &Path) -> Result<Self> {
        HfTokenCounter::load(path)
            .map(Self)
            .map_err(|e| Error::Invalid(e.to_string()))
    }
}

impl TokenCounter for TokenizerCounter {
    fn token_spans(&self, text: &str) -> Result<Vec<Range<usize>>> {
        self.0
            .token_spans(text)
            .map_err(|e| Error::Invalid(e.to_string()))
    }

    fn overhead(&self) -> usize {
        self.0.overhead()
    }
}

#[cfg(test)]
mod tests {
    use spotcast_core::passages::{ChunkConfig, split};

    use super::*;

    #[test]
    fn a_missing_tokenizer_is_an_error() {
        assert!(TokenizerCounter::load(Path::new("/nonexistent/tokenizer.json")).is_err());
    }

    /// Uses a tokenizer already on this machine, read only. Skipped when there is none.
    #[test]
    fn splits_with_a_real_tokenizer() {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let path =
            Path::new(&home).join(".local/share/spotcast/models/siglip2-b16-224/tokenizer.json");
        let Ok(counter) = TokenizerCounter::load(&path) else {
            return;
        };
        let text = "A sentence about 3.14 and cafés. 你好世界！\n\n".repeat(300);
        let config = ChunkConfig {
            max_tokens: 64,
            overlap_tokens: 8,
            model_max_tokens: 128,
        };
        let passages = split(&text, &counter, &config, 10).unwrap();
        assert!(passages.len() > 3);
        for p in &passages {
            let n = counter.token_spans(&text[p.clone()]).unwrap().len();
            assert!(n <= config.max_tokens, "{n}");
        }
        assert_eq!(passages.last().unwrap().end, text.trim_end().len());
    }
}
