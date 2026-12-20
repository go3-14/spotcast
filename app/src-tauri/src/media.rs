//! Thumbnails and previews for the launcher page. The page never reads a file: a picture
//! comes from the engine, over a few connections that stay open, and only for a file id and
//! path the engine knows.
//!
//! Work waits in one queue. Workers take the newest request first, so the tiles on screen,
//! asked for last, are answered before tiles that scrolled away. At most 300 thumbnails wait;
//! the oldest is refused. Previews are never refused for that reason.
//!
//! Nothing here calls the file system or Tauri's state, so the pool is tested against a fake
//! engine on a temporary socket.

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use spotcast_proto::{
    Body, Line, Preview, ReplyBody, Request, encode_line, parse_reply, read_line,
};
use tauri::http::{self, HeaderValue, Response, StatusCode, header};
use tauri::{State, UriSchemeResponder};

use crate::engine::{self, Greeted, MAX_REPLY_BYTES};

/// Connections to the engine, and so the most requests in progress at once.
pub const WORKERS: usize = 4;
/// Thumbnails that may wait. The oldest one is refused when another comes.
pub const MAX_WAITING_THUMBNAILS: usize = 300;
/// The thumbnail cache: at most this many pictures, and this many bytes.
pub const CACHE_ENTRIES: usize = 300;
pub const CACHE_BYTES: usize = 16 * 1024 * 1024;
/// How long the engine may take to answer one request on a connection.
const ANSWER_TIME: Duration = Duration::from_secs(15);
/// The longest path a thumbnail URL may carry, in bytes.
const MAX_PATH_BYTES: usize = 4096;

/// Receives a thumbnail's JPEG, or `None` when there is none (or it was refused).
pub type ThumbAnswer = Box<dyn FnOnce(Option<Vec<u8>>) + Send>;
/// Receives a preview, or the engine's sentence why there is none.
pub type PreviewAnswer = Box<dyn FnOnce(Result<Preview, String>) + Send>;

enum Job {
    Thumbnail {
        file_id: i64,
        path: String,
        answer: ThumbAnswer,
    },
    Preview {
        body: Body,
        answer: PreviewAnswer,
    },
}

impl Job {
    /// Answers without asking the engine.
    fn refuse(self) {
        match self {
            Job::Thumbnail { answer, .. } => answer(None),
            Job::Preview { answer, .. } => {
                answer(Err("The launcher is busy. Try again in a moment.".into()));
            }
        }
    }
}

struct Queue {
    queue: VecDeque<Job>,
    cache: Cache,
}

struct Shared {
    socket: PathBuf,
    state: Mutex<Queue>,
    ready: Condvar,
}

/// A handle on the pool. Cheap to clone; all clones share the queue and the cache.
#[derive(Clone)]
pub struct Media {
    shared: Arc<Shared>,
}

impl Media {
    /// Starts the workers. They connect to the engine on their first request.
    pub fn start(socket: PathBuf) -> Self {
        Self::start_with(socket, WORKERS)
    }

    pub fn start_with(socket: PathBuf, workers: usize) -> Self {
        let shared = Arc::new(Shared {
            socket,
            state: Mutex::new(Queue {
                queue: VecDeque::new(),
                cache: Cache::default(),
            }),
            ready: Condvar::new(),
        });
        for n in 0..workers {
            let for_worker = shared.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("media-{n}"))
                .spawn(move || worker(&for_worker));
            if spawned.is_err() {
                eprintln!("spotcast-launcher: cannot start a media worker");
            }
        }
        Self { shared }
    }

    /// A thumbnail: from the cache when it is there, otherwise from the engine. `answer` is
    /// called from a worker, or at once.
    pub fn thumbnail(&self, file_id: i64, path: String, answer: ThumbAnswer) {
        let cached = lock(&self.shared.state).cache.get(file_id, &path);
        match cached {
            Some(jpeg) => answer(Some(jpeg)),
            None => self.submit(Job::Thumbnail {
                file_id,
                path,
                answer,
            }),
        }
    }

    /// A request the engine answers with a preview.
    pub fn preview(&self, body: Body, answer: PreviewAnswer) {
        self.submit(Job::Preview { body, answer });
    }

    /// Forgets every cached picture. Called when the launcher is shown, so that a photo that
    /// changed since the last time is not shown from memory.
    pub fn clear_cache(&self) {
        lock(&self.shared.state).cache.clear();
    }

    /// Answers a `thumb` URL from the page. Anything the URL should not carry gets a 404.
    pub fn protocol(&self, request: http::Request<Vec<u8>>, responder: UriSchemeResponder) {
        match thumbnail_request(request.uri()) {
            Some((file_id, path)) => self.thumbnail(
                file_id,
                path,
                Box::new(move |jpeg| responder.respond(picture_response(jpeg))),
            ),
            None => responder.respond(picture_response(None)),
        }
    }

    fn submit(&self, job: Job) {
        let mut refused = Vec::new();
        {
            let mut state = lock(&self.shared.state);
            if matches!(job, Job::Thumbnail { .. }) {
                let waiting = state
                    .queue
                    .iter()
                    .filter(|j| matches!(j, Job::Thumbnail { .. }))
                    .count();
                if waiting >= MAX_WAITING_THUMBNAILS
                    && let Some(at) = state
                        .queue
                        .iter()
                        .position(|j| matches!(j, Job::Thumbnail { .. }))
                    && let Some(oldest) = state.queue.remove(at)
                {
                    refused.push(oldest);
                }
            }
            state.queue.push_back(job);
        }
        self.shared.ready.notify_one();
        for job in refused {
            job.refuse();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One worker: takes the newest job, asks the engine on its own connection, answers.
fn worker(shared: &Shared) {
    let mut link: Option<Link> = None;
    loop {
        let job = {
            let mut state = lock(&shared.state);
            loop {
                if let Some(job) = state.queue.pop_back() {
                    break job;
                }
                state = shared
                    .ready
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        match job {
            Job::Thumbnail {
                file_id,
                path,
                answer,
            } => {
                let body = Body::Thumbnail {
                    file_id,
                    path: path.clone(),
                };
                let jpeg = match fetch(&shared.socket, &mut link, &body) {
                    Ok(ReplyBody::Thumbnail { jpeg }) => decode_base64(&jpeg),
                    _ => None,
                };
                if let Some(bytes) = &jpeg {
                    lock(&shared.state)
                        .cache
                        .insert(file_id, path, bytes.clone());
                }
                answer(jpeg);
            }
            Job::Preview { body, answer } => {
                let result = match fetch(&shared.socket, &mut link, &body) {
                    Ok(ReplyBody::Preview { preview }) => Ok(preview),
                    Ok(ReplyBody::Error { message, .. }) => Err(message),
                    Ok(_) => {
                        Err("The search engine sent an answer the launcher does not expect.".into())
                    }
                    Err(message) => Err(message),
                };
                answer(result);
            }
        }
    }
}

/// An open connection to the engine, with the request numbers used on it.
struct Link {
    greeted: Greeted,
    next_id: u64,
}

impl Link {
    fn open(socket: &Path) -> Result<Self, String> {
        // Any failure to connect or to say hello means the engine cannot be used right now.
        let greeted = engine::hello(socket).map_err(|_| engine::NOT_RUNNING.to_string())?;
        greeted
            .reader
            .get_ref()
            .set_read_timeout(Some(ANSWER_TIME))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            greeted,
            next_id: 0,
        })
    }

    /// Sends one request and waits for its reply. Any other line on the way is skipped.
    fn exchange(&mut self, body: &Body) -> Result<ReplyBody, String> {
        self.next_id += 1;
        let id = self.next_id;
        let line = encode_line(&Request {
            id,
            body: body.clone(),
        });
        self.greeted
            .writer
            .write_all(&line)
            .map_err(|e| e.to_string())?;
        let mut buf = Vec::new();
        loop {
            match read_line(&mut self.greeted.reader, &mut buf, MAX_REPLY_BYTES) {
                Ok(Line::Data) => {}
                Ok(Line::TooLong) => return Err("The engine's answer was too long.".into()),
                Ok(Line::Eof) => return Err("The search engine closed the connection.".into()),
                Err(_) => return Err("The search engine did not answer in time.".into()),
            }
            if let Ok(reply) = parse_reply(&buf)
                && reply.id == id
            {
                return Ok(reply.body);
            }
        }
    }
}

/// Asks the engine on the worker's connection. A connection that broke (the engine was
/// restarted) is replaced once and the request sent again; the second failure is the answer.
fn fetch(socket: &Path, link: &mut Option<Link>, body: &Body) -> Result<ReplyBody, String> {
    for attempt in 0..2 {
        if link.is_none() {
            *link = Some(Link::open(socket)?);
        }
        let Some(open) = link.as_mut() else {
            break;
        };
        match open.exchange(body) {
            Ok(reply) => return Ok(reply),
            Err(message) => {
                *link = None;
                if attempt == 1 {
                    return Err(message);
                }
            }
        }
    }
    Err(engine::NOT_RUNNING.to_string())
}

/// The thumbnail a page asks for: `thumb://localhost/<file id>?path=<percent-encoded path>`
/// (on Windows the host is `thumb.localhost`). Nothing else is accepted: another host, a
/// file id that is not a positive number, any query key but `path`, a repeated `path`, a bad
/// escape, a path that is not UTF-8, empty, too long or with a NUL.
pub fn thumbnail_request(uri: &http::Uri) -> Option<(i64, String)> {
    match uri.host()? {
        "localhost" | "thumb.localhost" => {}
        _ => return None,
    }
    let id_text = uri.path().strip_prefix('/')?;
    if id_text.is_empty() || id_text.len() > 18 || !id_text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let file_id: i64 = id_text.parse().ok()?;
    if file_id <= 0 {
        return None;
    }
    let mut path = None;
    for pair in uri.query()?.split('&') {
        let (key, value) = pair.split_once('=')?;
        if key != "path" || path.is_some() {
            return None;
        }
        path = Some(percent_decode(value)?);
    }
    let path = path?;
    if path.is_empty() || path.len() > MAX_PATH_BYTES || path.contains('\0') {
        return None;
    }
    Some((file_id, path))
}

/// Undoes percent-encoding. `+` stays a plus sign, as the page's encoder never writes a space
/// as `+`. A bad escape or bytes that are not UTF-8 give None.
pub fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let high = hex_value(*bytes.get(i + 1)?)?;
            let low = hex_value(*bytes.get(i + 2)?)?;
            out.push(high * 16 + low);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decodes standard base64 with padding. Anything else gives None.
pub fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let data = text.trim_end_matches('=');
    let padding = text.len() - data.len();
    if !text.len().is_multiple_of(4) || padding > 2 || data.contains('=') {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() / 4 * 3 + 3);
    let mut bits: u32 = 0;
    let mut count = 0;
    for byte in data.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(value);
        count += 1;
        if count == 4 {
            out.extend([(bits >> 16) as u8, (bits >> 8) as u8, bits as u8]);
            bits = 0;
            count = 0;
        }
    }
    // Two or three characters left: one or two bytes. The length check above makes the
    // padding agree with them.
    match count {
        0 => {}
        2 => out.push((bits >> 4) as u8),
        3 => out.extend([(bits >> 10) as u8, (bits >> 2) as u8]),
        _ => return None,
    }
    Some(out)
}

fn picture_response(jpeg: Option<Vec<u8>>) -> Response<Vec<u8>> {
    let (status, body, kind) = match jpeg {
        Some(bytes) => (StatusCode::OK, bytes, "image/jpeg"),
        None => (StatusCode::NOT_FOUND, Vec::new(), "text/plain"),
    };
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// The preview of a file, from the engine. The page asks for it once the selection settles.
#[tauri::command]
pub async fn preview(
    media: State<'_, Media>,
    file_id: i64,
    path: String,
    line: Option<u32>,
    page: Option<u32>,
    max_px: Option<u32>,
) -> Result<Preview, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    media.preview(
        Body::Preview {
            file_id,
            path,
            line,
            page,
            max_px,
        },
        Box::new(move |result| {
            let _ = tx.send(result);
        }),
    );
    tauri::async_runtime::spawn_blocking(move || rx.recv())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?
}

/// Thumbnails by file id and path. Evicts the least recently used one when a limit is passed.
#[derive(Default)]
pub struct Cache {
    entries: HashMap<(i64, String), Entry>,
    bytes: usize,
    clock: u64,
}

struct Entry {
    jpeg: Vec<u8>,
    used: u64,
}

impl Cache {
    pub fn get(&mut self, file_id: i64, path: &str) -> Option<Vec<u8>> {
        self.clock += 1;
        let clock = self.clock;
        let entry = self.entries.get_mut(&(file_id, path.to_string()))?;
        entry.used = clock;
        Some(entry.jpeg.clone())
    }

    pub fn insert(&mut self, file_id: i64, path: String, jpeg: Vec<u8>) {
        if jpeg.len() > CACHE_BYTES {
            return;
        }
        if let Some(old) = self.entries.remove(&(file_id, path.clone())) {
            self.bytes -= old.jpeg.len();
        }
        self.clock += 1;
        self.bytes += jpeg.len();
        self.entries.insert(
            (file_id, path),
            Entry {
                jpeg,
                used: self.clock,
            },
        );
        while self.entries.len() > CACHE_ENTRIES || self.bytes > CACHE_BYTES {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone());
            let Some(key) = oldest else {
                break;
            };
            if let Some(gone) = self.entries.remove(&key) {
                self.bytes -= gone.jpeg.len();
            }
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    /// How many pictures are kept. For the tests.
    #[cfg(all(test, unix))]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The bytes the pictures take. For the tests.
    #[cfg(all(test, unix))]
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use spotcast_proto::{PreviewContent, Reply, encode_line as encode, parse_request};
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::mpsc::{self, Receiver};

    const WAIT: Duration = Duration::from_secs(10);
    /// The JPEG bytes the fake engine sends, as base64 of "jpeg:<id>".
    fn jpeg_for(id: i64) -> Vec<u8> {
        format!("jpeg:{id}").into_bytes()
    }

    /// The fake engine's side of one connection.
    struct Peer {
        reader: BufReader<UnixStream>,
        writer: UnixStream,
    }

    impl Peer {
        fn new(stream: UnixStream) -> Self {
            stream.set_read_timeout(Some(WAIT)).unwrap();
            Self {
                writer: stream.try_clone().unwrap(),
                reader: BufReader::new(stream),
            }
        }

        fn read(&mut self) -> Request {
            let mut line = String::new();
            let n = self.reader.read_line(&mut line).unwrap();
            assert!(n > 0, "the launcher closed the connection");
            parse_request(line.as_bytes()).unwrap()
        }

        fn reply(&mut self, id: u64, body: ReplyBody) {
            self.writer.write_all(&encode(&Reply { id, body })).unwrap();
        }

        fn greet(&mut self) {
            let hello = self.read();
            assert!(matches!(hello.body, Body::Hello { .. }));
            self.reply(
                hello.id,
                ReplyBody::Hello {
                    protocol: spotcast_proto::PROTOCOL,
                    version: "test".into(),
                },
            );
        }

        /// Reads the next request, which must be a thumbnail, and returns its id and file id.
        fn read_thumbnail(&mut self) -> (u64, i64) {
            let request = self.read();
            match request.body {
                Body::Thumbnail { file_id, .. } => (request.id, file_id),
                other => panic!("expected a thumbnail request, got {other:?}"),
            }
        }

        /// Answers a thumbnail with the picture `jpeg_for` gives.
        fn picture(&mut self, id: u64, file_id: i64) {
            self.reply(
                id,
                ReplyBody::Thumbnail {
                    jpeg: base64_of(&jpeg_for(file_id)),
                },
            );
        }
    }

    /// Standard base64 with padding, written out so the decoder is tested on a second opinion.
    fn base64_of(bytes: &[u8]) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let n = chunk
                .iter()
                .enumerate()
                .fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    fn socket() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("e.sock");
        (dir, path)
    }

    fn accept(listener: &UnixListener) -> Peer {
        let mut peer = Peer::new(listener.accept().unwrap().0);
        peer.greet();
        peer
    }

    /// A thumbnail request whose answer goes to a channel.
    fn ask(media: &Media, file_id: i64, path: &str) -> Receiver<Option<Vec<u8>>> {
        let (tx, rx) = mpsc::channel();
        media.thumbnail(
            file_id,
            path.to_string(),
            Box::new(move |jpeg| {
                let _ = tx.send(jpeg);
            }),
        );
        rx
    }

    fn wait_for(rx: &Receiver<Option<Vec<u8>>>) -> Option<Vec<u8>> {
        rx.recv_timeout(WAIT).expect("no answer in time")
    }

    #[test]
    fn the_newest_request_is_answered_first_and_the_others_follow_newest_first() {
        let (_dir, path) = socket();
        let listener = UnixListener::bind(&path).unwrap();
        let media = Media::start_with(path, 1);
        // The first request holds the only worker until the fake engine answers it.
        let first = ask(&media, 1, "/p/1.jpg");
        let mut peer = accept(&listener);
        let (held, file_id) = peer.read_thumbnail();
        assert_eq!(file_id, 1);
        let _b = ask(&media, 2, "/p/2.jpg");
        let _c = ask(&media, 3, "/p/3.jpg");
        let _d = ask(&media, 4, "/p/4.jpg");
        peer.picture(held, 1);
        assert_eq!(wait_for(&first), Some(jpeg_for(1)));
        let mut order = Vec::new();
        for _ in 0..3 {
            let (id, file_id) = peer.read_thumbnail();
            order.push(file_id);
            peer.picture(id, file_id);
        }
        assert_eq!(order, [4, 3, 2]);
    }

    #[test]
    fn more_than_300_waiting_thumbnails_refuse_the_oldest_only() {
        let (_dir, path) = socket();
        let listener = UnixListener::bind(&path).unwrap();
        let media = Media::start_with(path, 1);
        let held = ask(&media, 0, "/p/held.jpg");
        let mut peer = accept(&listener);
        let (held_id, _) = peer.read_thumbnail();
        let waiting: Vec<_> = (1..=MAX_WAITING_THUMBNAILS as i64 + 1)
            .map(|id| ask(&media, id, &format!("/p/{id}.jpg")))
            .collect();
        // The first one waiting is refused at once; the rest are still waiting.
        assert_eq!(waiting[0].recv_timeout(WAIT).unwrap(), None);
        for rx in &waiting[1..] {
            assert!(
                rx.try_recv().is_err(),
                "a waiting request was answered early"
            );
        }
        peer.picture(held_id, 0);
        assert_eq!(wait_for(&held), Some(jpeg_for(0)));
    }

    #[test]
    fn a_thumbnail_is_kept_in_the_cache_and_clear_forgets_it() {
        let (_dir, path) = socket();
        let listener = UnixListener::bind(&path).unwrap();
        let media = Media::start_with(path, 1);
        let first = ask(&media, 7, "/p/7.jpg");
        let mut peer = accept(&listener);
        let (id, file_id) = peer.read_thumbnail();
        peer.picture(id, file_id);
        assert_eq!(wait_for(&first), Some(jpeg_for(7)));
        // From the cache: answered at once, with the engine not asked again.
        let again = ask(&media, 7, "/p/7.jpg");
        assert_eq!(
            again.recv_timeout(Duration::from_millis(100)).unwrap(),
            Some(jpeg_for(7))
        );
        // After the launcher is shown again, the engine is asked.
        media.clear_cache();
        let third = ask(&media, 7, "/p/7.jpg");
        let (id, file_id) = peer.read_thumbnail();
        assert_eq!(file_id, 7);
        peer.picture(id, file_id);
        assert_eq!(wait_for(&third), Some(jpeg_for(7)));
    }

    #[test]
    fn an_engine_that_has_no_thumbnail_gives_none() {
        let (_dir, path) = socket();
        let listener = UnixListener::bind(&path).unwrap();
        let media = Media::start_with(path, 1);
        let answer = ask(&media, 5, "/p/5.jpg");
        let mut peer = accept(&listener);
        let (id, _) = peer.read_thumbnail();
        peer.reply(
            id,
            ReplyBody::Error {
                code: spotcast_proto::error_code::NOT_FOUND.into(),
                message: "no thumbnail".into(),
            },
        );
        assert_eq!(wait_for(&answer), None);
    }

    #[test]
    fn a_request_after_the_engine_restarts_is_sent_on_a_new_connection() {
        let (_dir, path) = socket();
        let listener = UnixListener::bind(&path).unwrap();
        let media = Media::start_with(path, 1);
        let answer = ask(&media, 9, "/p/9.jpg");
        // The engine goes away while it holds the request.
        let mut first = accept(&listener);
        let _ = first.read_thumbnail();
        drop(first);
        // The worker reconnects once and sends the request again.
        let mut second = accept(&listener);
        let (id, file_id) = second.read_thumbnail();
        assert_eq!(file_id, 9);
        second.picture(id, file_id);
        assert_eq!(wait_for(&answer), Some(jpeg_for(9)));
    }

    #[test]
    fn a_preview_comes_back_from_the_engine_and_an_error_is_its_sentence() {
        let (_dir, path) = socket();
        let listener = UnixListener::bind(&path).unwrap();
        let media = Media::start_with(path, 1);
        let (tx, rx) = mpsc::channel();
        media.preview(
            Body::Preview {
                file_id: 3,
                path: "/d/a.txt".into(),
                line: Some(4),
                page: None,
                max_px: None,
            },
            Box::new(move |result| {
                let _ = tx.send(result);
            }),
        );
        let mut peer = accept(&listener);
        let asked = peer.read();
        assert_eq!(
            asked.body,
            Body::Preview {
                file_id: 3,
                path: "/d/a.txt".into(),
                line: Some(4),
                page: None,
                max_px: None,
            }
        );
        let preview = Preview {
            file_id: 3,
            path: "/d/a.txt".into(),
            name: "a.txt".into(),
            kind: "text".into(),
            size: 12,
            modified: 0,
            exists: true,
            content: PreviewContent::Text {
                text: "hi".into(),
                first_line: 1,
                truncated: false,
            },
        };
        peer.reply(
            asked.id,
            ReplyBody::Preview {
                preview: preview.clone(),
            },
        );
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), Ok(preview));

        let (tx, rx) = mpsc::channel();
        media.preview(
            Body::Preview {
                file_id: 4,
                path: "/d/b.txt".into(),
                line: None,
                page: None,
                max_px: Some(600),
            },
            Box::new(move |result| {
                let _ = tx.send(result);
            }),
        );
        let asked = peer.read();
        peer.reply(
            asked.id,
            ReplyBody::Error {
                code: spotcast_proto::error_code::INVALID.into(),
                message: "max_px is out of range".into(),
            },
        );
        assert_eq!(
            rx.recv_timeout(WAIT).unwrap(),
            Err("max_px is out of range".to_string())
        );
    }

    #[test]
    fn with_no_engine_a_thumbnail_is_none_and_a_preview_says_so() {
        let (_dir, path) = socket();
        let media = Media::start_with(path, 1);
        let answer = ask(&media, 1, "/p/1.jpg");
        assert_eq!(wait_for(&answer), None);
        let (tx, rx) = mpsc::channel();
        media.preview(
            Body::Preview {
                file_id: 1,
                path: "/p/1.jpg".into(),
                line: None,
                page: None,
                max_px: None,
            },
            Box::new(move |result| {
                let _ = tx.send(result);
            }),
        );
        let error = rx.recv_timeout(WAIT).unwrap().unwrap_err();
        assert_eq!(error, engine::NOT_RUNNING);
    }

    fn uri(text: &str) -> Option<(i64, String)> {
        thumbnail_request(&text.parse::<http::Uri>().ok()?)
    }

    #[test]
    fn paths_with_spaces_quotes_unicode_and_percent_signs_come_back_exactly() {
        // The encoding of encodeURIComponent: spaces, quotes, double quotes, non-ASCII and
        // a percent sign are escaped; an apostrophe is not.
        assert_eq!(
            uri(
                "thumb://localhost/42?path=%2Fhome%2Fu%2FPhotos%2Fa%20b's%20%22q%22%20caf%C3%A9%20100%25.jpg"
            ),
            Some((42, "/home/u/Photos/a b's \"q\" café 100%.jpg".to_string()))
        );
        assert_eq!(
            uri("thumb://localhost/7?path=%2Fp%2F%E2%82%AC%2B%2B%26a%3Db.png"),
            Some((7, "/p/€++&a=b.png".to_string()))
        );
        assert_eq!(
            uri("http://thumb.localhost/7?path=%2Fp%2Fa.jpg"),
            Some((7, "/p/a.jpg".to_string()))
        );
    }

    #[test]
    fn junk_urls_are_refused() {
        for junk in [
            "thumb://localhost/",
            "thumb://localhost/abc?path=%2Fa",
            "thumb://localhost/0?path=%2Fa",
            "thumb://localhost/-3?path=%2Fa",
            "thumb://localhost/1",
            "thumb://localhost/1?",
            "thumb://localhost/1?path=",
            "thumb://localhost/1?path",
            "thumb://localhost/1?path=%2Fa&path=%2Fb",
            "thumb://localhost/1?path=%2Fa&size=2",
            "thumb://localhost/1/2?path=%2Fa",
            "thumb://localhost/1?path=%ZZ",
            "thumb://localhost/1?path=%2",
            "thumb://localhost/1?path=%FF",
            "thumb://localhost/1?path=%00",
            "thumb://localhost/99999999999999999999?path=%2Fa",
            "thumb://example.com/1?path=%2Fa",
            "thumb://localhost/1?path=a%20b&path=",
        ] {
            assert_eq!(uri(junk), None, "{junk} was accepted");
        }
        let long = format!(
            "thumb://localhost/1?path={}",
            "a".repeat(MAX_PATH_BYTES + 1)
        );
        assert_eq!(uri(&long), None);
    }

    #[test]
    fn percent_decoding_and_base64_are_exact() {
        assert_eq!(percent_decode("a+b%20c").as_deref(), Some("a+b c"));
        assert_eq!(percent_decode("%41%61"), Some("Aa".to_string()));
        assert_eq!(percent_decode("%4"), None);
        assert_eq!(decode_base64(""), Some(vec![]));
        assert_eq!(decode_base64("AAEC"), Some(vec![0, 1, 2]));
        assert_eq!(decode_base64("/w=="), Some(vec![255]));
        assert_eq!(decode_base64("AAE="), Some(vec![0, 1]));
        assert_eq!(decode_base64("/w"), None);
        assert_eq!(decode_base64("@@@@"), None);
        assert_eq!(decode_base64("AA==AA=="), None);
        for bytes in [&b""[..], b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar"] {
            assert_eq!(decode_base64(&base64_of(bytes)), Some(bytes.to_vec()));
        }
    }

    #[test]
    fn a_picture_is_a_jpeg_and_a_miss_is_a_404() {
        let found = picture_response(Some(vec![0xff, 0xd8]));
        assert_eq!(found.status(), StatusCode::OK);
        assert_eq!(
            found.headers()[header::CONTENT_TYPE].to_str().unwrap(),
            "image/jpeg"
        );
        assert_eq!(found.body(), &vec![0xff, 0xd8]);
        let missing = picture_response(None);
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert!(missing.body().is_empty());
    }

    #[test]
    fn the_cache_keeps_at_most_300_pictures() {
        let mut cache = Cache::default();
        for id in 0..(CACHE_ENTRIES as i64 + 1) {
            cache.insert(id, format!("/p/{id}.jpg"), vec![1; 10]);
        }
        assert_eq!(cache.len(), CACHE_ENTRIES);
        assert!(
            cache.get(0, "/p/0.jpg").is_none(),
            "the oldest is the one out"
        );
        assert!(cache.get(CACHE_ENTRIES as i64, "/p/300.jpg").is_some());
    }

    #[test]
    fn the_cache_keeps_at_most_16_mb_and_drops_the_least_recently_used() {
        let mut cache = Cache::default();
        let big = 6 * 1024 * 1024;
        cache.insert(1, "/a".into(), vec![0; big]);
        cache.insert(2, "/b".into(), vec![0; big]);
        // Using 1 makes 2 the least recently used.
        assert!(cache.get(1, "/a").is_some());
        cache.insert(3, "/c".into(), vec![0; big]);
        assert!(cache.bytes() <= CACHE_BYTES);
        assert_eq!(cache.len(), 2);
        assert!(cache.get(2, "/b").is_none());
        assert!(cache.get(1, "/a").is_some());
        assert!(cache.get(3, "/c").is_some());
        // One picture over the whole limit is not kept at all.
        cache.insert(4, "/d".into(), vec![0; CACHE_BYTES + 1]);
        assert!(cache.get(4, "/d").is_none());
        assert!(cache.bytes() <= CACHE_BYTES);
    }

    #[test]
    fn the_cache_key_is_the_file_id_and_the_path() {
        let mut cache = Cache::default();
        cache.insert(1, "/a.jpg".into(), vec![1]);
        assert_eq!(cache.get(1, "/a.jpg"), Some(vec![1]));
        assert_eq!(cache.get(1, "/b.jpg"), None);
        assert_eq!(cache.get(2, "/a.jpg"), None);
        cache.insert(1, "/a.jpg".into(), vec![1, 2]);
        assert_eq!(cache.bytes(), 2, "a replaced picture is counted once");
    }
}
