use serde::{Deserialize, Serialize};

use crate::DEFAULT_LIMIT;

/// Reads a field that may be `null`: `null` gives `Some(None)`, a value `Some(Some(_))`, and a
/// missing field, which uses the default, gives `None`.
fn present_or_null<'de, D>(deserializer: D) -> Result<Option<Option<u64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<u64>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(flatten)]
    pub body: Body,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Body {
    Hello {
        protocol: u32,
    },
    Search {
        query: String,
        #[serde(default = "default_limit")]
        limit: u32,
        /// False leaves photos out of the results.
        #[serde(default = "yes", skip_serializing_if = "is_true")]
        photos: bool,
        /// True adds applications to every reply of this search, at most 8. A query with
        /// a filter gets none.
        #[serde(default, skip_serializing_if = "is_false")]
        apps: bool,
    },
    /// Records that the user opened an item, to rank it higher next time. `kind` is `app`
    /// (a key is an app id) or `file` (a key is an indexed path). Replies `done`.
    Used {
        kind: String,
        key: String,
    },
    /// Photos that look like the photo at `path`, without that photo itself.
    Similar {
        path: String,
        #[serde(default = "default_limit", skip_serializing_if = "is_default_limit")]
        limit: u32,
    },
    /// Asks whether `path` is the indexed file `file_id`. The engine answers only for an exact
    /// match inside a chosen folder. The field is not called `id`, which is the request's own.
    Resolve {
        file_id: i64,
        path: String,
    },
    /// The stored thumbnail of the indexed photo `path`. Replies `thumbnail`, or
    /// `not_found` when there is none. Same check as `resolve`.
    Thumbnail {
        file_id: i64,
        path: String,
    },
    /// What to show for the indexed file `path`. Text comes from the index; a photo is
    /// decoded from disk. `line` starts the text at most 5 lines before it, and `max_px`
    /// is the longer side of a photo, from 64 to 1600 (default 800). `page` starts the
    /// text of a PDF, presentation or document at that page or slide. Replies `preview`.
    Preview {
        file_id: i64,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        line: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_px: Option<u32>,
    },
    Status,
    Folders,
    AddFolder {
        path: String,
    },
    RemoveFolder {
        path: String,
    },
    /// Switches reading of the text in the pictures of the chosen folder `path` on or off.
    /// Replies `folder`, or `invalid`, `not_found`.
    SetFolder {
        path: String,
        read_images: bool,
    },
    /// Scans every folder again. A folder named in `accept_empty` may also be
    /// cleared if it now reads as empty.
    Rescan {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        accept_empty: Option<String>,
    },
    /// Replies `settings` with the settings as they are now.
    Settings,
    /// Changes only the fields given. `excluded` is the whole new list of excluded folders.
    /// Replies `settings` with the state after the change. A bad value replies `invalid`
    /// and changes nothing.
    ChangeSettings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        contents: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        photos: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        battery: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        excluded: Option<Vec<String>>,
        /// The index size limit in megabytes. `null` removes the limit. Missing leaves it as it is.
        #[serde(
            default,
            deserialize_with = "present_or_null",
            skip_serializing_if = "Option::is_none"
        )]
        max_index_mb: Option<Option<u64>>,
    },
    Pause,
    Resume,
    RetryFailed,
    Failures {
        #[serde(default = "default_limit")]
        limit: u32,
    },
    /// Looks again for the photo model's files, and starts photo jobs if they are there.
    CheckModels,
    /// Starts loading the text model, so the first search is quick. Replies `done` at once.
    WarmUp,
    Shutdown,
}

fn yes() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn default_limit() -> u32 {
    DEFAULT_LIMIT
}

fn is_default_limit(limit: &u32) -> bool {
    *limit == DEFAULT_LIMIT
}

/// Why a line could not be read as a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestError {
    /// The request's id if it could be found, otherwise 0.
    pub id: u64,
    /// A fixed sentence. It never repeats what the client sent.
    pub message: &'static str,
}

pub fn parse_request(line: &[u8]) -> Result<Request, RequestError> {
    let fail = |id, message| RequestError { id, message };
    let value: serde_json::Value =
        serde_json::from_slice(line).map_err(|_| fail(0, "the request is not valid JSON"))?;
    let Some(object) = value.as_object() else {
        return Err(fail(0, "the request must be a JSON object"));
    };
    let id = object
        .get("id")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    serde_json::from_value(value).map_err(|e| {
        let message = if e.to_string().starts_with("unknown variant") {
            "unknown request type"
        } else {
            "a field is missing or has the wrong type"
        };
        fail(id, message)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(request: &Request) -> String {
        serde_json::to_string(request).unwrap()
    }

    fn roundtrip(text: &str, expected: Body) {
        let request = parse_request(text.as_bytes()).unwrap();
        assert_eq!(
            request,
            Request {
                id: 7,
                body: expected
            }
        );
        assert_eq!(json(&request), text);
    }

    #[test]
    fn every_request_has_this_exact_json() {
        roundtrip(
            r#"{"id":7,"type":"hello","protocol":1}"#,
            Body::Hello { protocol: 1 },
        );
        roundtrip(
            r#"{"id":7,"type":"search","query":"quar","limit":50}"#,
            Body::Search {
                query: "quar".into(),
                limit: 50,
                photos: true,
                apps: false,
            },
        );
        roundtrip(
            r#"{"id":7,"type":"search","query":"quar","limit":50,"photos":false}"#,
            Body::Search {
                query: "quar".into(),
                limit: 50,
                photos: false,
                apps: false,
            },
        );
        roundtrip(
            r#"{"id":7,"type":"search","query":"quar","limit":50,"apps":true}"#,
            Body::Search {
                query: "quar".into(),
                limit: 50,
                photos: true,
                apps: true,
            },
        );
        roundtrip(
            r#"{"id":7,"type":"used","kind":"app","key":"firefox.desktop"}"#,
            Body::Used {
                kind: "app".into(),
                key: "firefox.desktop".into(),
            },
        );
        roundtrip(r#"{"id":7,"type":"warm_up"}"#, Body::WarmUp);
        roundtrip(
            r#"{"id":7,"type":"similar","path":"/data/pics/a.jpg"}"#,
            Body::Similar {
                path: "/data/pics/a.jpg".into(),
                limit: 50,
            },
        );
        roundtrip(
            r#"{"id":7,"type":"similar","path":"/data/pics/a.jpg","limit":5}"#,
            Body::Similar {
                path: "/data/pics/a.jpg".into(),
                limit: 5,
            },
        );
        roundtrip(
            r#"{"id":7,"type":"resolve","file_id":42,"path":"/data/docs/a b.txt"}"#,
            Body::Resolve {
                file_id: 42,
                path: "/data/docs/a b.txt".into(),
            },
        );
        roundtrip(r#"{"id":7,"type":"status"}"#, Body::Status);
        roundtrip(r#"{"id":7,"type":"check_models"}"#, Body::CheckModels);
        roundtrip(r#"{"id":7,"type":"folders"}"#, Body::Folders);
        roundtrip(
            r#"{"id":7,"type":"add_folder","path":"/data/docs"}"#,
            Body::AddFolder {
                path: "/data/docs".into(),
            },
        );
        roundtrip(
            r#"{"id":7,"type":"remove_folder","path":"/data/docs"}"#,
            Body::RemoveFolder {
                path: "/data/docs".into(),
            },
        );
        roundtrip(
            r#"{"id":7,"type":"set_folder","path":"/data/docs","read_images":true}"#,
            Body::SetFolder {
                path: "/data/docs".into(),
                read_images: true,
            },
        );
        roundtrip(
            r#"{"id":7,"type":"rescan"}"#,
            Body::Rescan { accept_empty: None },
        );
        roundtrip(
            r#"{"id":7,"type":"rescan","accept_empty":"/data/docs"}"#,
            Body::Rescan {
                accept_empty: Some("/data/docs".into()),
            },
        );
        roundtrip(r#"{"id":7,"type":"settings"}"#, Body::Settings);
        roundtrip(
            r#"{"id":7,"type":"change_settings","contents":false}"#,
            Body::ChangeSettings {
                contents: Some(false),
                photos: None,
                battery: None,
                excluded: None,
                max_index_mb: None,
            },
        );
        roundtrip(
            r#"{"id":7,"type":"change_settings","photos":true,"battery":"pause","excluded":["/data/docs/a"]}"#,
            Body::ChangeSettings {
                contents: None,
                photos: Some(true),
                battery: Some("pause".into()),
                excluded: Some(vec!["/data/docs/a".into()]),
                max_index_mb: None,
            },
        );
        roundtrip(
            r#"{"id":7,"type":"change_settings","max_index_mb":2000}"#,
            Body::ChangeSettings {
                contents: None,
                photos: None,
                battery: None,
                excluded: None,
                max_index_mb: Some(Some(2000)),
            },
        );
        roundtrip(
            r#"{"id":7,"type":"change_settings","max_index_mb":null}"#,
            Body::ChangeSettings {
                contents: None,
                photos: None,
                battery: None,
                excluded: None,
                max_index_mb: Some(None),
            },
        );
        roundtrip(r#"{"id":7,"type":"pause"}"#, Body::Pause);
        roundtrip(r#"{"id":7,"type":"resume"}"#, Body::Resume);
        roundtrip(r#"{"id":7,"type":"retry_failed"}"#, Body::RetryFailed);
        roundtrip(
            r#"{"id":7,"type":"failures","limit":20}"#,
            Body::Failures { limit: 20 },
        );
        roundtrip(r#"{"id":7,"type":"shutdown"}"#, Body::Shutdown);
    }

    #[test]
    fn limit_defaults_to_fifty() {
        let request = parse_request(br#"{"id":1,"type":"search","query":"a"}"#).unwrap();
        assert_eq!(
            request.body,
            Body::Search {
                query: "a".into(),
                limit: 50,
                photos: true,
                apps: false,
            }
        );
        let request = parse_request(br#"{"id":1,"type":"failures"}"#).unwrap();
        assert_eq!(request.body, Body::Failures { limit: 50 });
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let text = br#"{"extra":[1,2],"id":3,"type":"status","future":{"a":1}}"#;
        assert_eq!(
            parse_request(text).unwrap(),
            Request {
                id: 3,
                body: Body::Status
            }
        );
    }

    #[test]
    fn bad_requests_say_why_and_keep_the_id_when_they_can() {
        let cases: [(&[u8], u64, &str); 8] = [
            (b"not json", 0, "the request is not valid JSON"),
            (b"[1,2]", 0, "the request must be a JSON object"),
            (b"\xff\xfe", 0, "the request is not valid JSON"),
            (br#"{"id":4,"type":"dance"}"#, 4, "unknown request type"),
            (
                br#"{"id":5,"type":"search"}"#,
                5,
                "a field is missing or has the wrong type",
            ),
            (
                br#"{"id":6,"type":"search","query":3}"#,
                6,
                "a field is missing or has the wrong type",
            ),
            (
                br#"{"type":"status"}"#,
                0,
                "a field is missing or has the wrong type",
            ),
            (
                br#"{"id":"x","type":"status"}"#,
                0,
                "a field is missing or has the wrong type",
            ),
        ];
        for (line, id, message) in cases {
            let err = parse_request(line).unwrap_err();
            assert_eq!((err.id, err.message), (id, message), "{line:?}");
        }
    }

    #[test]
    fn errors_do_not_repeat_what_was_sent() {
        let err = parse_request(br#"{"id":1,"type":"secret-word"}"#).unwrap_err();
        assert!(!err.message.contains("secret"));
    }
}
