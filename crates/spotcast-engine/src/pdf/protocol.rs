//! The lines that the child prints, shared by both sides. The child writes one JSON object
//! per line: a page, then `{"done":true}`, or `{"error":"..."}` instead. Nothing else.

use serde::{Deserialize, Serialize};

/// The argument that makes `spotcastd` act as the child.
pub const FLAG: &str = "--read-pdf";

pub const ERR_ENCRYPTED: &str = "encrypted";
pub const ERR_DAMAGED: &str = "damaged";
pub const ERR_LIBRARY: &str = "library";

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Line {
    /// 1-based position of the page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// True when the page has almost no text and a picture covers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scanned: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Line {
    pub fn page(number: u32, text: String, scanned: bool) -> Self {
        Self {
            page: Some(number),
            text: Some(text),
            scanned: Some(scanned),
            ..Self::default()
        }
    }

    pub fn done() -> Self {
        Self {
            done: Some(true),
            ..Self::default()
        }
    }

    pub fn error(code: &str) -> Self {
        Self {
            error: Some(code.to_string()),
            ..Self::default()
        }
    }
}
