//! The lines that the child prints, shared by both sides. The child writes one JSON object
//! per line: a page, then `{"done":true}`, or `{"error":"..."}` instead. Nothing else.

use serde::{Deserialize, Serialize};

/// The argument that makes `spotcastd` act as the child.
pub const FLAG: &str = "--read-pdf";
/// The argument that makes `spotcastd` render one page of a PDF to pixels. See `render.rs`.
pub const RENDER_FLAG: &str = "--render-pdf-page";

pub const ERR_ENCRYPTED: &str = "encrypted";
pub const ERR_DAMAGED: &str = "damaged";
pub const ERR_LIBRARY: &str = "library";
/// The page does not exist, or cannot be drawn.
pub const ERR_PAGE: &str = "page";

/// The first line of a rendered page: its size. The pixels follow it, as RGB, without any
/// separator: exactly `width * height * 3` bytes. An error line replaces both.
#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RenderHeader {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl RenderHeader {
    pub fn size(width: u32, height: u32) -> Self {
        Self {
            width: Some(width),
            height: Some(height),
            error: None,
        }
    }

    pub fn error(code: &str) -> Self {
        Self {
            width: None,
            height: None,
            error: Some(code.to_string()),
        }
    }
}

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
