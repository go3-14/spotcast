use serde::{Deserialize, Serialize};

use crate::preview::Preview;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub id: u64,
    #[serde(flatten)]
    pub body: ReplyBody,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
// The status is the largest reply, but it is built once a poll, and boxing it would touch every
// use of it for no real saving.
#[allow(clippy::large_enum_variant)]
pub enum ReplyBody {
    Hello {
        protocol: u32,
        /// The engine's version.
        version: String,
    },
    /// The whole merged list so far, not a difference. The client replaces its list.
    /// `complete` is true on the last one.
    ///
    /// `photos` is a list of its own, best first, because photo scores cannot be
    /// compared with the order of names and contents. It is left out when empty.
    /// `apps` is the same for applications, and is only sent when the search asked for them.
    Results {
        complete: bool,
        items: Vec<ResultItem>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        photos: Vec<ResultItem>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        apps: Vec<AppItem>,
    },
    /// The search was replaced by a newer one, or the client went away.
    Cancelled,
    /// The indexed file asked for by `resolve`.
    File {
        file: FileRef,
    },
    /// The stored thumbnail of a photo, as a base64 JPEG.
    Thumbnail {
        jpeg: String,
    },
    /// What to show for an indexed file.
    Preview {
        preview: Preview,
    },
    Status(StatusInfo),
    /// The settings, as they are after a change.
    Settings {
        settings: SettingsInfo,
    },
    Folders {
        folders: Vec<FolderInfo>,
    },
    /// The folder that was added.
    Folder {
        folder: FolderInfo,
    },
    Done {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        count: Option<u64>,
    },
    Failures {
        failures: Vec<FailureInfo>,
    },
    Error {
        code: String,
        message: String,
    },
}

/// Error codes. Clients should cope with codes they do not know.
pub mod error_code {
    pub const BAD_REQUEST: &str = "bad_request";
    pub const NOT_FOUND: &str = "not_found";
    pub const FOLDER_OVERLAP: &str = "folder_overlap";
    pub const INVALID: &str = "invalid";
    pub const BUSY: &str = "busy";
    /// A folder cannot be read right now.
    pub const UNAVAILABLE: &str = "unavailable";
    pub const INTERNAL: &str = "internal";
}

/// Why a file is in the results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Name,
    Path,
    SimilarName,
    Spelling,
    Contents,
    /// A photo whose picture matches the description. `score` says how well.
    LooksLike,
    /// A file that passed the filters of a query that had no words left to match.
    Filter,
    /// A file with a passage that means something like the query, without its words.
    Meaning,
    /// A reason from a newer engine. An older client still shows the result.
    #[serde(other)]
    Unknown,
}

/// A piece of text, and whether the search matched it. Parts are sent instead of byte
/// offsets, because Rust counts bytes and JavaScript counts UTF-16 units.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    pub text: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub hit: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl Part {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            hit: false,
        }
    }

    pub fn hit(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            hit: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResultItem {
    pub id: i64,
    pub path: String,
    pub name: String,
    pub kind: String,
    /// Unix seconds.
    pub modified: i64,
    pub name_parts: Vec<Part>,
    /// Empty when the file was not found by its contents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub snippet_parts: Vec<Part>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    /// The slide title or the nearest heading of the hit. Left out when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading: Option<String>,
    pub reason: Reason,
    /// How well a photo matches, from 0 to 1. For `looks_like`, and for a picture found by
    /// its text that also looks like the query.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f32>,
    /// The other ways a picture was found, when it also looks like the query: `looks_like`
    /// last. Left out when there are none, so older clients and engines still parse it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<Reason>,
}

/// An application that starts with the user's search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppItem {
    /// The id the launcher gives back to start the app.
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub name_parts: Vec<Part>,
}

/// An indexed file, as the engine knows it right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRef {
    pub id: i64,
    pub path: String,
    /// file, folder, photo and so on, as in search results.
    pub kind: String,
    /// False when the file is no longer on disk, but is still in the index.
    pub exists: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderInfo {
    pub id: i64,
    pub path: String,
    /// new, ready, unavailable or emptied.
    pub state: String,
    /// Unix seconds.
    pub added_at: i64,
    /// Whether text in the pictures of the folder is read. Off unless switched on.
    #[serde(default)]
    pub read_images: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureInfo {
    pub file_id: i64,
    pub path: String,
    pub job: String,
    pub attempts: u32,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusInfo {
    pub version: String,
    /// Files found, not counting folders inside the chosen ones.
    pub files: u64,
    pub folders: u64,
    /// Text jobs that have never been tried.
    pub waiting: u64,
    /// Text jobs that failed and will be tried again.
    pub retrying: u64,
    pub running: u64,
    pub failed: u64,
    pub paused: bool,
    pub on_battery: bool,
    pub scanning: bool,
    /// Folders the engine receives change events for, and folders it does not.
    pub watched: u64,
    pub unwatched: u64,
    pub photos: PhotoStatus,
    /// PDF text jobs waiting, and whether the library that reads PDFs is installed.
    #[serde(default)]
    pub pdf: PdfStatus,
    /// Passages waiting for their vectors, for meaning search, and whether its model is installed.
    #[serde(default)]
    pub meaning: MeaningStatus,
    /// Text read from pictures. Older engines do not send it.
    #[serde(default)]
    pub image_text: ImageTextStatus,
    /// Plain sentences about things the user may want to fix.
    pub problems: Vec<String>,
    /// How far text and photo work has got. Older engines do not send it.
    #[serde(default)]
    pub progress: ProgressInfo,
    /// The size of the index against its limit. Older engines do not send it.
    #[serde(default)]
    pub index: IndexStatus,
}

/// The size of the index. `full` is true while new work is held because the limit is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct IndexStatus {
    /// Space in use by the index, in bytes. Models, the log and the `-wal` file are not counted.
    #[serde(default)]
    pub bytes: u64,
    /// The limit in bytes. Left out when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    #[serde(default)]
    pub full: bool,
}

/// The user's settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsInfo {
    /// Whether the text of files is read.
    pub contents: bool,
    /// Whether photos are indexed.
    pub photos: bool,
    /// "slow", "pause" or "normal".
    pub battery: String,
    /// Absolute folder paths that are left out.
    pub excluded: Vec<String>,
    /// The index size limit in megabytes. Left out when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_index_mb: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProgressInfo {
    pub text: KindProgress,
    pub photos: KindProgress,
}

/// Progress of one kind of work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KindProgress {
    /// Jobs that finished a try since the engine started.
    #[serde(default)]
    pub done: u64,
    /// Jobs queued or running now. Switched-off and blocked work is not counted.
    #[serde(default)]
    pub left: u64,
    /// Seconds until done, from the speed measured so far. Absent when not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds_left: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhotoStatus {
    /// Photos with a vector for the current model.
    pub indexed: u64,
    /// Photo jobs queued, including ones waiting for the model.
    pub waiting: u64,
    /// "ready" when the model's files are on disk, else "missing".
    pub model: String,
}

/// The PDF reader's state. `library` is "ready" when the library is on disk, else "missing".
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PdfStatus {
    /// PDF jobs queued, including ones waiting for the library.
    pub waiting: u64,
    pub library: String,
}

/// Meaning search: documents waiting for passage vectors. `model` is "ready" or "missing".
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MeaningStatus {
    pub waiting: u64,
    pub model: String,
    /// Documents whose meaning could not be read. They are still found by name and by words.
    #[serde(default)]
    pub failed: u64,
}

/// Text read from pictures. `waiting` counts queued pictures, blocked ones included.
/// `folders` is how many folders have it switched on. `model` is "ready" or "missing", for
/// the reader that is not installed yet.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ImageTextStatus {
    pub waiting: u64,
    pub folders: u64,
    pub model: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{encode_line, parse_reply};

    #[test]
    fn a_status_without_index_still_parses_and_has_no_limit() {
        // An engine before the size limit sends no `index`, and no `max_index_mb` in settings.
        let old = r#"{"id":4,"type":"status","version":"0.1.0","files":1,"folders":1,"waiting":0,"retrying":0,"running":0,"failed":0,"paused":false,"on_battery":false,"scanning":false,"watched":1,"unwatched":0,"photos":{"indexed":0,"waiting":0,"model":"missing"},"problems":[]}"#;
        let ReplyBody::Status(status) = parse_reply(old.as_bytes()).unwrap().body else {
            panic!("not a status")
        };
        assert_eq!(status.index, IndexStatus::default());
        assert!(!status.index.full);
        let old_settings = r#"{"id":6,"type":"settings","settings":{"contents":true,"photos":true,"battery":"slow","excluded":[]}}"#;
        let ReplyBody::Settings { settings } = parse_reply(old_settings.as_bytes()).unwrap().body
        else {
            panic!("not settings")
        };
        assert_eq!(settings.max_index_mb, None);
    }

    #[test]
    fn a_status_with_an_index_and_fields_from_newer_engines_parses_for_old_clients() {
        // A newer engine adds `index`, and a field this client does not know: both are read
        // past, and the parts this client does know are unchanged.
        let newer = r#"{"id":4,"type":"status","version":"0.9.0","files":1,"folders":1,"waiting":0,"retrying":0,"running":0,"failed":0,"paused":false,"on_battery":false,"scanning":false,"watched":1,"unwatched":0,"photos":{"indexed":0,"waiting":0,"model":"missing"},"problems":[],"something_new":{"x":1},"index":{"bytes":5,"limit":104857600,"full":true,"extra":2}}"#;
        let ReplyBody::Status(status) = parse_reply(newer.as_bytes()).unwrap().body else {
            panic!("not a status")
        };
        assert_eq!(status.files, 1);
        assert_eq!(
            status.index,
            IndexStatus {
                bytes: 5,
                limit: Some(104_857_600),
                full: true
            }
        );
    }

    fn check(id: u64, body: ReplyBody, expected: &str) {
        let reply = Reply { id, body };
        let line = encode_line(&reply);
        assert_eq!(
            String::from_utf8(line.clone()).unwrap(),
            format!("{expected}\n")
        );
        assert_eq!(parse_reply(&line).unwrap(), reply);
    }

    fn folder() -> FolderInfo {
        FolderInfo {
            id: 2,
            path: "/data/docs".into(),
            state: "ready".into(),
            added_at: 1700000000,
            read_images: false,
        }
    }

    #[test]
    fn meaning_is_sent_as_meaning_and_an_unknown_reason_is_accepted() {
        assert_eq!(
            serde_json::to_string(&Reason::Meaning).unwrap(),
            "\"meaning\""
        );
        let reason: Reason = serde_json::from_str("\"from_the_future\"").unwrap();
        assert_eq!(reason, Reason::Unknown);
    }

    #[test]
    fn the_filter_reason_is_sent_as_filter() {
        check(
            4,
            ReplyBody::Results {
                complete: true,
                items: vec![ResultItem {
                    id: 1,
                    path: "/d/a.md".into(),
                    name: "a.md".into(),
                    kind: "markdown".into(),
                    modified: 1700000000,
                    name_parts: vec![Part::plain("a.md")],
                    snippet_parts: Vec::new(),
                    line: None,
                    page: None,
                    heading: None,
                    reason: Reason::Filter,
                    score: None,
                    also: Vec::new(),
                }],
                photos: vec![],
                apps: vec![],
            },
            r#"{"id":4,"type":"results","complete":true,"items":[{"id":1,"path":"/d/a.md","name":"a.md","kind":"markdown","modified":1700000000,"name_parts":[{"text":"a.md"}],"reason":"filter"}]}"#,
        );
    }

    #[test]
    fn every_reply_has_this_exact_json() {
        check(
            1,
            ReplyBody::Hello {
                protocol: 1,
                version: "0.1.0".into(),
            },
            r#"{"id":1,"type":"hello","protocol":1,"version":"0.1.0"}"#,
        );
        check(
            2,
            ReplyBody::Results {
                complete: true,
                items: vec![ResultItem {
                    id: 9,
                    path: "/data/docs/quarterly.txt".into(),
                    name: "quarterly.txt".into(),
                    kind: "text".into(),
                    modified: 1700000000,
                    name_parts: vec![Part::hit("quar"), Part::plain("terly.txt")],
                    snippet_parts: vec![
                        Part::plain("the "),
                        Part::hit("quarterly"),
                        Part::plain(" plan"),
                    ],
                    line: Some(12),
                    page: None,
                    heading: None,
                    reason: Reason::Contents,
                    score: None,
                    also: Vec::new(),
                }],
                photos: vec![],
                apps: vec![],
            },
            r#"{"id":2,"type":"results","complete":true,"items":[{"id":9,"path":"/data/docs/quarterly.txt","name":"quarterly.txt","kind":"text","modified":1700000000,"name_parts":[{"text":"quar","hit":true},{"text":"terly.txt"}],"snippet_parts":[{"text":"the "},{"text":"quarterly","hit":true},{"text":" plan"}],"line":12,"reason":"contents"}]}"#,
        );
        check(
            3,
            ReplyBody::Results {
                complete: true,
                items: vec![],
                photos: vec![ResultItem {
                    id: 4,
                    path: "/data/pics/bus.jpg".into(),
                    name: "bus.jpg".into(),
                    kind: "image".into(),
                    modified: 1700000000,
                    name_parts: vec![Part::plain("bus.jpg")],
                    snippet_parts: vec![],
                    line: None,
                    page: None,
                    heading: None,
                    reason: Reason::LooksLike,
                    score: Some(0.125),
                    also: Vec::new(),
                }],
                apps: vec![],
            },
            r#"{"id":3,"type":"results","complete":true,"items":[],"photos":[{"id":4,"path":"/data/pics/bus.jpg","name":"bus.jpg","kind":"image","modified":1700000000,"name_parts":[{"text":"bus.jpg"}],"reason":"looks_like","score":0.125}]}"#,
        );
        check(3, ReplyBody::Cancelled, r#"{"id":3,"type":"cancelled"}"#);
        check(
            4,
            ReplyBody::Status(StatusInfo {
                version: "0.1.0".into(),
                files: 98112,
                folders: 2,
                waiting: 1204,
                retrying: 1,
                running: 0,
                failed: 3,
                paused: false,
                on_battery: false,
                scanning: false,
                watched: 40,
                unwatched: 0,
                photos: PhotoStatus {
                    indexed: 120,
                    waiting: 492,
                    model: "ready".into(),
                },
                pdf: PdfStatus {
                    waiting: 3,
                    library: "missing".into(),
                },
                meaning: MeaningStatus {
                    waiting: 2,
                    model: "missing".into(),
                    failed: 1,
                },
                image_text: ImageTextStatus {
                    waiting: 4,
                    folders: 1,
                    model: "missing".into(),
                },
                problems: vec!["The folder /mnt/usb cannot be read right now.".into()],
                progress: ProgressInfo {
                    text: KindProgress {
                        done: 900,
                        left: 1205,
                        seconds_left: Some(240),
                    },
                    photos: KindProgress::default(),
                },
                index: IndexStatus {
                    bytes: 2_097_152,
                    limit: Some(104_857_600),
                    full: false,
                },
            }),
            r#"{"id":4,"type":"status","version":"0.1.0","files":98112,"folders":2,"waiting":1204,"retrying":1,"running":0,"failed":3,"paused":false,"on_battery":false,"scanning":false,"watched":40,"unwatched":0,"photos":{"indexed":120,"waiting":492,"model":"ready"},"pdf":{"waiting":3,"library":"missing"},"meaning":{"waiting":2,"model":"missing","failed":1},"image_text":{"waiting":4,"folders":1,"model":"missing"},"problems":["The folder /mnt/usb cannot be read right now."],"progress":{"text":{"done":900,"left":1205,"seconds_left":240},"photos":{"done":0,"left":0}},"index":{"bytes":2097152,"limit":104857600,"full":false}}"#,
        );
        check(
            6,
            ReplyBody::Settings {
                settings: SettingsInfo {
                    contents: false,
                    photos: true,
                    battery: "pause".into(),
                    excluded: vec!["/data/docs/a".into()],
                    max_index_mb: Some(2000),
                },
            },
            r#"{"id":6,"type":"settings","settings":{"contents":false,"photos":true,"battery":"pause","excluded":["/data/docs/a"],"max_index_mb":2000}}"#,
        );
        check(
            6,
            ReplyBody::Settings {
                settings: SettingsInfo {
                    contents: true,
                    photos: true,
                    battery: "slow".into(),
                    excluded: Vec::new(),
                    max_index_mb: None,
                },
            },
            r#"{"id":6,"type":"settings","settings":{"contents":true,"photos":true,"battery":"slow","excluded":[]}}"#,
        );
        check(
            5,
            ReplyBody::Folders {
                folders: vec![folder()],
            },
            r#"{"id":5,"type":"folders","folders":[{"id":2,"path":"/data/docs","state":"ready","added_at":1700000000,"read_images":false}]}"#,
        );
        check(
            6,
            ReplyBody::Folder { folder: folder() },
            r#"{"id":6,"type":"folder","folder":{"id":2,"path":"/data/docs","state":"ready","added_at":1700000000,"read_images":false}}"#,
        );
        check(
            7,
            ReplyBody::Done { count: None },
            r#"{"id":7,"type":"done"}"#,
        );
        check(
            8,
            ReplyBody::Done { count: Some(3) },
            r#"{"id":8,"type":"done","count":3}"#,
        );
        check(
            9,
            ReplyBody::Failures {
                failures: vec![FailureInfo {
                    file_id: 9,
                    path: "/data/docs/broken.txt".into(),
                    job: "text".into(),
                    attempts: 4,
                    error: "the file could not be read".into(),
                }],
            },
            r#"{"id":9,"type":"failures","failures":[{"file_id":9,"path":"/data/docs/broken.txt","job":"text","attempts":4,"error":"the file could not be read"}]}"#,
        );
        check(
            0,
            ReplyBody::Error {
                code: error_code::BAD_REQUEST.into(),
                message: "the request is not valid JSON".into(),
            },
            r#"{"id":0,"type":"error","code":"bad_request","message":"the request is not valid JSON"}"#,
        );
    }
    #[test]
    fn a_status_from_an_older_engine_still_parses() {
        // No progress, and no seconds_left: the fields take their defaults.
        let old = br#"{"id":9,"type":"status","version":"0.1.0","files":3,"folders":1,"waiting":2,"retrying":0,"running":0,"failed":0,"paused":false,"on_battery":false,"scanning":false,"watched":1,"unwatched":0,"photos":{"indexed":0,"waiting":0,"model":"missing"},"problems":[]}"#;
        let reply = parse_reply(old).unwrap();
        let ReplyBody::Status(status) = reply.body else {
            panic!("not a status reply");
        };
        assert_eq!(status.files, 3);
        assert_eq!(status.progress, ProgressInfo::default());
        assert_eq!(status.progress.text.seconds_left, None);
    }

    #[test]
    fn a_folder_from_an_older_engine_has_no_picture_text() {
        let old = br#"{"id":5,"type":"folders","folders":[{"id":2,"path":"/data/docs","state":"ready","added_at":1700000000}]}"#;
        let ReplyBody::Folders { folders } = parse_reply(old).unwrap().body else {
            panic!("not a folders reply");
        };
        assert!(!folders[0].read_images);
    }

    #[test]
    fn applications_are_sent_only_when_there_are_some() {
        check(
            5,
            ReplyBody::Results {
                complete: false,
                items: vec![],
                photos: vec![],
                apps: vec![AppItem {
                    id: "firefox.desktop".into(),
                    name: "Firefox".into(),
                    comment: Some("Browse".into()),
                    icon: None,
                    name_parts: vec![Part::hit("Fire"), Part::plain("fox")],
                }],
            },
            r#"{"id":5,"type":"results","complete":false,"items":[],"apps":[{"id":"firefox.desktop","name":"Firefox","comment":"Browse","name_parts":[{"text":"Fire","hit":true},{"text":"fox"}]}]}"#,
        );
    }

    #[test]
    fn done_after_used_has_no_count() {
        check(
            6,
            ReplyBody::Done { count: None },
            r#"{"id":6,"type":"done"}"#,
        );
    }

    #[test]
    fn also_is_left_out_when_empty_and_read_when_old_or_unknown() {
        let mut item = ResultItem {
            id: 7,
            path: "/d/a.png".into(),
            name: "a.png".into(),
            kind: "image".into(),
            modified: 0,
            name_parts: vec![Part::plain("a.png")],
            snippet_parts: Vec::new(),
            line: None,
            page: None,
            heading: None,
            reason: Reason::Contents,
            score: None,
            also: Vec::new(),
        };
        let line = serde_json::to_string(&item).unwrap();
        assert!(!line.contains("also"), "{line}");
        // An older engine sends no `also`: it reads as empty.
        let old: ResultItem = serde_json::from_str(&line).unwrap();
        assert!(old.also.is_empty());
        // A newer engine may send a reason this client does not know: it reads as unknown.
        item.also = vec![Reason::LooksLike];
        let text = serde_json::to_string(&item).unwrap();
        assert!(text.contains(r#""also":["looks_like"]"#), "{text}");
        let future = text.replace(r#""looks_like""#, r#""sound_like""#);
        let parsed: ResultItem = serde_json::from_str(&future).unwrap();
        assert_eq!(parsed.also, [Reason::Unknown]);
    }
}
