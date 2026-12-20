use serde::{Deserialize, Serialize};

/// The default longest side of a photo in a preview, in pixels.
pub const DEFAULT_PREVIEW_PX: u32 = 800;
pub const MIN_PREVIEW_PX: u32 = 64;
pub const MAX_PREVIEW_PX: u32 = 1600;

/// What the launcher shows beside an indexed file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
    pub file_id: i64,
    pub path: String,
    pub name: String,
    /// The kind of the file, as in search results.
    pub kind: String,
    /// Size in bytes, as the index knows it.
    pub size: u64,
    /// Unix seconds, as the index knows it.
    pub modified: i64,
    /// False when the file is no longer on disk.
    pub exists: bool,
    pub content: PreviewContent,
}

/// The part of a preview that depends on the kind of file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PreviewContent {
    /// Text from the index. `first_line` is the 1-based number of the first line shown.
    Text {
        text: String,
        first_line: u32,
        truncated: bool,
    },
    /// A photo, as a JPEG in base64. Width and height are those of the original, after
    /// its rotation, not of the JPEG.
    Image {
        jpeg: String,
        width: u32,
        height: u32,
    },
    /// Nothing to show. `reason` is a plain sentence.
    None { reason: String },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Body, Reply, ReplyBody, Request, encode_line, parse_reply, parse_request};

    #[test]
    fn previews_have_this_exact_json() {
        let text = Reply {
            id: 3,
            body: ReplyBody::Preview {
                preview: Preview {
                    file_id: 9,
                    path: "/d/a.md".into(),
                    name: "a.md".into(),
                    kind: "markdown".into(),
                    size: 12,
                    modified: 1700000000,
                    exists: true,
                    content: PreviewContent::Text {
                        text: "hi".into(),
                        first_line: 4,
                        truncated: false,
                    },
                },
            },
        };
        let line = String::from_utf8(encode_line(&text)).unwrap();
        assert_eq!(
            line,
            "{\"id\":3,\"type\":\"preview\",\"preview\":{\"file_id\":9,\"path\":\"/d/a.md\",\"name\":\"a.md\",\"kind\":\"markdown\",\"size\":12,\"modified\":1700000000,\"exists\":true,\"content\":{\"type\":\"text\",\"text\":\"hi\",\"first_line\":4,\"truncated\":false}}}\n"
        );
        assert_eq!(parse_reply(line.as_bytes()).unwrap(), text);

        let none = ReplyBody::Thumbnail {
            jpeg: "AA==".into(),
        };
        let line = String::from_utf8(encode_line(&Reply { id: 4, body: none })).unwrap();
        assert_eq!(
            line,
            "{\"id\":4,\"type\":\"thumbnail\",\"jpeg\":\"AA==\"}\n"
        );
    }

    #[test]
    fn preview_requests_leave_out_unset_fields() {
        let plain = Request {
            id: 1,
            body: Body::Preview {
                file_id: 2,
                path: "/d/a.txt".into(),
                line: None,
                page: None,
                max_px: None,
            },
        };
        let line = encode_line(&plain);
        assert_eq!(
            String::from_utf8(line.clone()).unwrap(),
            "{\"id\":1,\"type\":\"preview\",\"file_id\":2,\"path\":\"/d/a.txt\"}\n"
        );
        assert_eq!(parse_request(&line[..line.len() - 1]).unwrap(), plain);
    }
}
