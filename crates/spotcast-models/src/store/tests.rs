use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;

/// What the test server does with one request.
#[derive(Clone)]
enum Reply {
    /// Send the file from `from`. `claimed_start` is what Content-Range says.
    Send {
        from: usize,
        partial: bool,
        claimed_start: usize,
        /// Close the connection after this many bytes while promising the rest.
        cut_after: Option<usize>,
        /// Send this many bytes, then wait, to imitate a slow link.
        pace: Option<(usize, Duration)>,
        /// Bytes appended after the real file.
        extra: usize,
    },
    /// Read the request and never answer.
    Silent,
    Status(u16),
}

fn normal(range: Option<usize>, honour_range: bool) -> Reply {
    match range {
        Some(s) if honour_range => Reply::Send {
            from: s,
            partial: true,
            claimed_start: s,
            cut_after: None,
            pace: None,
            extra: 0,
        },
        _ => Reply::Send {
            from: 0,
            partial: false,
            claimed_start: 0,
            cut_after: None,
            pace: None,
            extra: 0,
        },
    }
}

/// A one-file HTTP server. `handler` gets the request number (from 0) and the start of
/// its Range header, and every request's Range header is recorded.
struct TestServer {
    url: &'static str,
    ranges: Arc<Mutex<Vec<Option<String>>>>,
}

impl TestServer {
    fn requests(&self) -> usize {
        self.ranges.lock().unwrap().len()
    }
}

fn serve_with(
    body: Vec<u8>,
    handler: impl Fn(usize, Option<usize>) -> Reply + Send + 'static,
) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let ranges = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&ranges);
    std::thread::spawn(move || {
        for (index, stream) in listener.incoming().enumerate() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut range = None;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                    range = Some(v.trim().trim_end_matches('-').to_string());
                }
            }
            log.lock().unwrap().push(range.clone());
            let start = range.as_deref().and_then(|r| r.parse::<usize>().ok());
            match handler(index, start) {
                Reply::Silent => {
                    // Keep the socket open without answering, on its own thread.
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs(10));
                        drop(stream);
                    });
                }
                Reply::Status(code) => {
                    let head = format!(
                        "HTTP/1.1 {code} Status\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(head.as_bytes());
                }
                Reply::Send {
                    from,
                    partial,
                    claimed_start,
                    cut_after,
                    pace,
                    extra,
                } => {
                    let mut payload = body[from.min(body.len())..].to_vec();
                    payload.extend(std::iter::repeat_n(9u8, extra));
                    let status = if partial {
                        "206 Partial Content"
                    } else {
                        "200 OK"
                    };
                    let content_range = if partial {
                        format!(
                            "Content-Range: bytes {claimed_start}-{}/{}\r\n",
                            body.len() - 1,
                            body.len()
                        )
                    } else {
                        String::new()
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\n{content_range}Content-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let limit = cut_after.unwrap_or(payload.len()).min(payload.len());
                    match pace {
                        None => {
                            let _ = stream.write_all(&payload[..limit]);
                        }
                        Some((chunk, delay)) => {
                            for piece in payload[..limit].chunks(chunk) {
                                if stream.write_all(piece).is_err() {
                                    break;
                                }
                                std::thread::sleep(delay);
                            }
                        }
                    }
                }
            }
        }
    });
    TestServer {
        url: Box::leak(format!("http://127.0.0.1:{port}/file.bin").into_boxed_str()),
        ranges,
    }
}

fn serve(body: Vec<u8>, honour_range: bool) -> TestServer {
    serve_with(body, move |_, range| normal(range, honour_range))
}

/// Settings with short times so failing paths finish quickly.
fn fast() -> Settings {
    Settings {
        allow_http: true,
        connect_timeout: Duration::from_secs(2),
        stall_timeout: Duration::from_millis(400),
        backoff: Duration::from_millis(5),
        max_attempts_without_progress: 5,
    }
}

fn sha_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn sample(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 % 251) as u8).collect()
}

fn spec(server: &TestServer, data: &[u8]) -> RemoteFile {
    RemoteFile {
        name: "file.bin",
        url: server.url,
        sha256: Box::leak(sha_hex(data).into_boxed_str()),
        size: data.len() as u64,
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("spotcast-test-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

#[test]
fn downloads_then_trusts_the_marker() {
    let data = sample(300_000);
    let server = serve(data.clone(), true);
    let file = spec(&server, &data);
    let dir = temp_dir("fresh");

    let mut phases = Vec::new();
    let path = ensure_file(&file, &dir, &fast(), &mut |p| phases.push(p.phase)).unwrap();
    assert_eq!(fs::read(&path).unwrap(), data);
    assert!(phases.contains(&Phase::Downloading) && phases.contains(&Phase::Verifying));
    assert!(!dir.join("file.bin.part").exists());
    let requests = server.requests();
    assert_eq!(requests, 1);

    // Second call: no request and no hashing.
    let mut called = false;
    ensure_file(&file, &dir, &fast(), &mut |_| called = true).unwrap();
    assert!(!called, "a verified file must not be hashed again");
    assert_eq!(server.requests(), requests);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn resumes_a_partial_file_with_a_range_request() {
    let data = sample(500_000);
    let server = serve(data.clone(), true);
    let file = spec(&server, &data);
    let dir = temp_dir("resume");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("file.bin.part"), &data[..123_456]).unwrap();

    let path = ensure_file(&file, &dir, &fast(), &mut |_| {}).unwrap();
    assert_eq!(fs::read(path).unwrap(), data);
    let ranges = server.ranges.lock().unwrap().clone();
    assert_eq!(ranges, vec![Some("123456".to_string())]);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn restarts_when_the_server_ignores_ranges() {
    let data = sample(200_000);
    let server = serve(data.clone(), false);
    let file = spec(&server, &data);
    let dir = temp_dir("norange");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("file.bin.part"), &data[..50_000]).unwrap();

    let path = ensure_file(&file, &dir, &fast(), &mut |_| {}).unwrap();
    assert_eq!(fs::read(path).unwrap(), data);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_part_file_with_wrong_bytes_is_caught_by_the_checksum() {
    let data = sample(200_000);
    let server = serve(data.clone(), true);
    let file = spec(&server, &data);
    let dir = temp_dir("badpart");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("file.bin.part"), vec![7u8; 1000]).unwrap();

    let err = ensure_file(&file, &dir, &fast(), &mut |_| {}).unwrap_err();
    assert!(matches!(err, Error::Checksum { .. }), "{err}");
    assert!(!dir.join("file.bin").exists());
    assert!(!dir.join("file.bin.part").exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn checksum_mismatch_is_a_clear_error_and_leaves_no_file() {
    let served = sample(100_000);
    let mut expected = served.clone();
    expected[10] ^= 0xff; // same size, different content
    let server = serve(served, true);
    let file = spec(&server, &expected);
    let dir = temp_dir("mismatch");

    let err = ensure_file(&file, &dir, &fast(), &mut |_| {}).unwrap_err();
    assert!(matches!(err, Error::Checksum { .. }), "{err}");
    let message = err.to_string();
    assert!(
        message.contains("file.bin") && message.contains("checksum"),
        "{message}"
    );
    assert!(!dir.join("file.bin").exists());
    assert!(!dir.join("file.bin.part").exists());
    assert!(!dir.join("file.bin.ok").exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_corrupted_file_on_disk_is_replaced() {
    let data = sample(100_000);
    let server = serve(data.clone(), true);
    let file = spec(&server, &data);
    let dir = temp_dir("corrupt");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("file.bin"), vec![0u8; data.len()]).unwrap(); // right size, no marker

    let path = ensure_file(&file, &dir, &fast(), &mut |_| {}).unwrap();
    assert_eq!(fs::read(path).unwrap(), data);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn plain_http_is_refused_by_default() {
    let data = sample(10);
    let server = serve(data.clone(), true);
    let file = spec(&server, &data);
    let dir = temp_dir("http");
    let err = ensure_file(&file, &dir, &Settings::default(), &mut |_| {}).unwrap_err();
    assert!(matches!(err, Error::Download { .. }), "{err}");
    assert!(
        server.ranges.lock().unwrap().is_empty(),
        "no request may be sent"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn an_unreachable_server_is_an_error_not_a_panic() {
    let data = sample(10);
    let file = RemoteFile {
        name: "file.bin",
        url: "http://127.0.0.1:1/file.bin",
        sha256: Box::leak(sha_hex(&data).into_boxed_str()),
        size: 10,
    };
    let dir = temp_dir("down");
    let err = ensure_file(&file, &dir, &fast(), &mut |_| {}).unwrap_err();
    assert!(matches!(err, Error::Download { .. }), "{err}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn files_live_in_one_folder_per_model() {
    // Reading $SPOTCAST_MODELS_DIR would need set_var, which is unsafe, so only the
    // path building is checked here.
    let store = ModelStore::at("/some/where");
    assert_eq!(store.root(), Path::new("/some/where"));
    assert_eq!(
        store.model_dir(PhotoModel::Siglip2B16),
        Path::new("/some/where").join("siglip2-b16-224")
    );
    assert_ne!(
        store.model_dir(PhotoModel::ClipVitB32),
        store.model_dir(PhotoModel::Siglip2B16)
    );
}

#[test]
fn a_slow_transfer_longer_than_the_timeout_still_succeeds() {
    let data = sample(120_000);
    // 10 KB every 60 ms: about 0.7 s in all, longer than the 0.4 s per-connection budget.
    let server = serve_with(data.clone(), |_, range| match normal(range, true) {
        Reply::Send {
            from,
            partial,
            claimed_start,
            extra,
            ..
        } => Reply::Send {
            from,
            partial,
            claimed_start,
            cut_after: None,
            pace: Some((10_000, Duration::from_millis(60))),
            extra,
        },
        other => other,
    });
    let file = spec(&server, &data);
    let dir = temp_dir("slow");
    let path = ensure_file(&file, &dir, &fast(), &mut |_| {}).unwrap();
    assert_eq!(fs::read(path).unwrap(), data);
    assert!(
        server.requests() > 1,
        "it should have reconnected and resumed"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_connection_dropped_many_times_still_succeeds() {
    let data = sample(400_000);
    // Eight drops, more than the five allowed without progress, each after some bytes.
    let server = serve_with(data.clone(), |index, range| match normal(range, true) {
        Reply::Send {
            from,
            partial,
            claimed_start,
            extra,
            pace,
            ..
        } if index < 8 => Reply::Send {
            from,
            partial,
            claimed_start,
            cut_after: Some(30_000),
            pace,
            extra,
        },
        other => other,
    });
    let file = spec(&server, &data);
    let dir = temp_dir("drops");
    let path = ensure_file(&file, &dir, &fast(), &mut |_| {}).unwrap();
    assert_eq!(fs::read(path).unwrap(), data);
    assert_eq!(server.requests(), 9);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_silent_server_is_given_up_on_with_a_clear_error() {
    let data = sample(1000);
    let server = serve_with(data.clone(), |_, _| Reply::Silent);
    let file = spec(&server, &data);
    let dir = temp_dir("silent");
    let started = std::time::Instant::now();
    let err = ensure_file(&file, &dir, &fast(), &mut |_| {}).unwrap_err();
    assert!(matches!(err, Error::Download { .. }), "{err}");
    let message = err.to_string();
    assert!(
        message.contains("gave up after 5 attempts") && message.contains(server.url),
        "{message}"
    );
    assert_eq!(server.requests(), 5);
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "took {:?}",
        started.elapsed()
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_404_fails_at_once() {
    let data = sample(1000);
    let server = serve_with(data.clone(), |_, _| Reply::Status(404));
    let file = spec(&server, &data);
    let dir = temp_dir("404");
    let err = ensure_file(&file, &dir, &fast(), &mut |_| {}).unwrap_err();
    assert!(err.to_string().contains("404"), "{err}");
    assert_eq!(server.requests(), 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn server_errors_and_429_are_retried() {
    let data = sample(50_000);
    let server = serve_with(data.clone(), |index, range| match index {
        0 => Reply::Status(503),
        1 => Reply::Status(429),
        2 => Reply::Status(500),
        _ => normal(range, true),
    });
    let file = spec(&server, &data);
    let dir = temp_dir("5xx");
    let path = ensure_file(&file, &dir, &fast(), &mut |_| {}).unwrap();
    assert_eq!(fs::read(path).unwrap(), data);
    assert_eq!(server.requests(), 4);
    fs::remove_dir_all(&dir).unwrap();

    // A server that only ever fails is abandoned after five tries.
    let server = serve_with(data.clone(), |_, _| Reply::Status(500));
    let file = spec(&server, &data);
    let err = ensure_file(&file, &dir, &fast(), &mut |_| {}).unwrap_err();
    assert!(err.to_string().contains("500"), "{err}");
    assert_eq!(server.requests(), 5);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_wrong_content_range_starts_the_file_again() {
    let data = sample(200_000);
    // The first resume claims to start at 0 although it was asked for 50 000.
    let server = serve_with(data.clone(), |index, range| match (index, range) {
        (0, Some(s)) => Reply::Send {
            from: s,
            partial: true,
            claimed_start: 0,
            cut_after: None,
            pace: None,
            extra: 0,
        },
        (_, r) => normal(r, true),
    });
    let file = spec(&server, &data);
    let dir = temp_dir("badrange");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("file.bin.part"), &data[..50_000]).unwrap();
    let path = ensure_file(&file, &dir, &fast(), &mut |_| {}).unwrap();
    assert_eq!(fs::read(path).unwrap(), data);
    let ranges = server.ranges.lock().unwrap().clone();
    assert_eq!(ranges, vec![Some("50000".to_string()), None]);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_body_longer_than_expected_is_cut_off_and_refused() {
    let data = sample(100_000);
    let server = serve_with(data.clone(), |_, _| Reply::Send {
        from: 0,
        partial: false,
        claimed_start: 0,
        cut_after: None,
        pace: None,
        extra: 5_000_000,
    });
    let file = spec(&server, &data);
    let dir = temp_dir("long");
    let err = ensure_file(&file, &dir, &fast(), &mut |_| {}).unwrap_err();
    assert!(err.to_string().contains("more than the expected"), "{err}");
    assert!(!dir.join("file.bin.part").exists() && !dir.join("file.bin").exists());
    assert_eq!(server.requests(), 1);
    let _ = fs::remove_dir_all(&dir);
}

/// Talks to the real Hugging Face server (HTTPS, redirects to the CDN, Range requests)
/// using the smallest pinned file, the CLIP tokenizer.
#[test]
#[ignore = "needs the network"]
fn real_download_with_resume_from_hugging_face() {
    let file = catalog::tokenizer_file(PhotoModel::ClipVitB32);
    let dir = temp_dir("real");

    // Fresh download.
    let path = ensure_file(&file, &dir, &Settings::default(), &mut |_| {}).unwrap();
    let bytes = fs::read(&path).unwrap();
    assert_eq!(bytes.len() as u64, file.size);
    fs::remove_file(&path).unwrap();
    fs::remove_file(dir.join("tokenizer.json.ok")).unwrap();

    // Resume from a partial file through the CDN redirect.
    fs::write(dir.join("tokenizer.json.part"), &bytes[..100_000]).unwrap();
    let mut first_report = None;
    let path = ensure_file(&file, &dir, &Settings::default(), &mut |p| {
        if first_report.is_none() && p.phase == Phase::Downloading {
            first_report = Some(p.done);
        }
    })
    .unwrap();
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert!(
        first_report.unwrap() > 100_000,
        "progress should continue from the partial file"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn installed_file_needs_the_right_size_and_a_matching_marker() {
    use crate::catalog::RemoteFile;
    let dir = scratch_dir("installed-file");
    let file = RemoteFile {
        name: "model.onnx",
        url: "",
        sha256: "abc",
        size: 3,
    };
    let dest = dir.join(file.name);
    fs::write(&dest, b"xyz").unwrap();
    assert!(installed_file(&dir, &file).is_none(), "no marker yet");

    let marker = dir.join("model.onnx.ok");
    fs::write(&marker, "other 3\n").unwrap();
    assert!(installed_file(&dir, &file).is_none(), "marker differs");

    fs::write(&marker, marker_text(&file)).unwrap();
    assert_eq!(installed_file(&dir, &file), Some(dest.clone()));

    fs::write(&dest, b"xyzw").unwrap();
    assert!(installed_file(&dir, &file).is_none(), "wrong size");
}

#[test]
fn installed_lookups_never_create_anything() {
    let dir = scratch_dir("installed-none");
    let store = ModelStore::at(dir.join("models"));
    assert!(
        store
            .installed_image(PhotoModel::Siglip2B16, Precision::Full)
            .is_none()
    );
    assert!(
        store
            .installed_text(PhotoModel::Siglip2B16, Precision::Int8)
            .is_none()
    );
    assert!(!dir.join("models").exists());
}

/// An empty folder for one test. Tests in this crate do not use `tempfile`.
fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("spotcast-models-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}
