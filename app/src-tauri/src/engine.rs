//! The launcher's link to the engine. One connection lives on its own threads: it says
//! `hello`, then carries the searches. When the engine goes away the link keeps trying
//! again, and sends the newest search once more when it is back, so a restart in the middle
//! of a search costs the user nothing.
//!
//! Nothing here knows about Tauri. Results and state go to a `Sink`, so the whole link is
//! tested against a fake engine on a temporary socket.
//!
//! Slow requests (open, preview, settings) use `request`, which has a connection of its own,
//! so they can never delay a search.

use std::io::{BufReader, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::Serialize;
use spotcast_platform::ipc::Stream;
use spotcast_proto::{
    AppItem, Body, Line, PROTOCOL, Reply, ReplyBody, Request, ResultItem, encode_line, parse_reply,
    read_line,
};

/// The first wait before trying to connect again, and the longest one.
const FIRST_RETRY: Duration = Duration::from_millis(250);
const LONGEST_RETRY: Duration = Duration::from_secs(2);
/// How long the engine may take to answer `hello`, or to take a line we write.
const HELLO_TIME: Duration = Duration::from_secs(2);
const WRITE_TIME: Duration = Duration::from_secs(2);
/// How long `request` may take in all.
pub const REQUEST_TIME: Duration = Duration::from_secs(5);
/// The biggest reply line we accept. 200 files with snippets are well below this.
pub const MAX_REPLY_BYTES: usize = 8 * 1024 * 1024;
/// How many results of each kind the launcher asks for.
const SEARCH_LIMIT: u32 = spotcast_proto::MAX_SEARCH_LIMIT;

/// The engine is not running. The page adds how to start it, from `StateEvent::command`.
pub const NOT_RUNNING: &str = "The search engine is not running.";
/// An engine that takes connections but does not answer yet: it listens before it checks its
/// index after a crash. See "Clients during the check" in `docs/ENGINE.md`.
pub const STARTING: &str =
    "The search engine is starting. After a crash it checks its index first.";

/// How to start the engine, for the page: `spotcastd` or, inside an AppImage, the file name
/// with `engine`.
pub fn start_command() -> String {
    match std::env::current_exe() {
        Ok(me) => start_command_for(
            &me,
            std::env::var_os("APPDIR").as_deref(),
            std::env::var_os("APPIMAGE").as_deref(),
        ),
        Err(_) => "spotcastd".to_string(),
    }
}

/// `start_command` for a given program and AppImage variables.
pub fn start_command_for(
    me: &std::path::Path,
    appdir: Option<&std::ffi::OsStr>,
    appimage: Option<&std::ffi::OsStr>,
) -> String {
    let file = spotcast_platform::appimage::appimage_file(me, appdir, appimage);
    spotcast_platform::appimage::engine_hint(file.as_deref())
}

#[cfg(test)]
mod start_command_tests {
    use super::*;

    #[test]
    fn outside_an_appimage_the_page_is_told_spotcastd() {
        let down = StateEvent::down();
        assert_eq!(down.command.as_deref(), Some("spotcastd"));
        assert_eq!(down.message.as_deref(), Some(NOT_RUNNING));
        assert!(!NOT_RUNNING.contains("spotcastd"));
    }

    #[test]
    fn inside_an_appimage_the_page_is_told_the_file_and_engine() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join(".mount_Spotcast");
        let me = mount.join("usr/bin/spotcast-launcher");
        std::fs::create_dir_all(me.parent().unwrap()).unwrap();
        std::fs::write(&me, b"x").unwrap();
        let file = dir.path().join("Spotcast-0.1.0-x86_64.AppImage");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(
            start_command_for(&me, Some(mount.as_os_str()), Some(file.as_os_str())),
            "Spotcast-0.1.0-x86_64.AppImage engine"
        );
    }
}

/// Waits between attempts to connect: 250 ms, doubling up to 2 s.
#[derive(Debug, Clone)]
pub struct Backoff {
    next: Duration,
}

impl Backoff {
    pub fn new() -> Self {
        Self { next: FIRST_RETRY }
    }

    /// How long to wait now. The one after it is longer.
    pub fn next_delay(&mut self) -> Duration {
        let now = self.next;
        self.next = (now * 2).min(LONGEST_RETRY);
        now
    }

    pub fn reset(&mut self) {
        self.next = FIRST_RETRY;
    }
}

/// Which search is the newest. Only its replies are passed on.
#[derive(Debug, Default)]
pub struct Current {
    next_id: u64,
    /// Request id, generation and query of the newest search.
    newest: Option<(u64, u32, String)>,
}

impl Current {
    /// A new search. Returns its request id, or `None` when `generation` is older than the
    /// newest one (the page numbers its searches upwards).
    pub fn begin(&mut self, generation: u32, query: String) -> Option<u64> {
        if self
            .newest
            .as_ref()
            .is_some_and(|(_, g, _)| generation < *g)
        {
            return None;
        }
        let id = self.fresh_id();
        self.newest = Some((id, generation, query));
        Some(id)
    }

    /// The newest search again, with a new id, for a new connection.
    pub fn restart(&mut self) -> Option<(u64, String)> {
        let (_, generation, query) = self.newest.take()?;
        let id = self.fresh_id();
        self.newest = Some((id, generation, query.clone()));
        Some((id, query))
    }

    /// An id for a request that is not a search.
    pub fn fresh_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// The generation a reply belongs to, if it answers the newest search.
    pub fn generation_for(&self, reply_id: u64) -> Option<u32> {
        self.newest
            .as_ref()
            .filter(|(id, _, _)| *id == reply_id)
            .map(|(_, generation, _)| *generation)
    }

    fn is_newest(&self, id: u64) -> bool {
        self.newest
            .as_ref()
            .is_some_and(|(newest, _, _)| *newest == id)
    }
}

/// What the page is told about the results of its newest search.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResultsEvent {
    pub generation: u32,
    pub complete: bool,
    pub apps: Vec<AppItem>,
    pub items: Vec<ResultItem>,
    pub photos: Vec<ResultItem>,
}

/// What the page is told about the engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StateEvent {
    pub connected: bool,
    /// Not connected, but there is an engine that will answer later.
    pub starting: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// How to start the engine, shown when it is not running: `spotcastd`, or inside an
    /// AppImage the file name with `engine`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

impl StateEvent {
    fn up() -> Self {
        Self {
            connected: true,
            starting: false,
            message: None,
            command: None,
        }
    }

    fn down() -> Self {
        Self {
            connected: false,
            starting: false,
            message: Some(NOT_RUNNING.to_string()),
            command: Some(start_command()),
        }
    }

    fn starting() -> Self {
        Self {
            connected: false,
            starting: true,
            message: Some(STARTING.to_string()),
            command: None,
        }
    }
}

/// Where the link puts what it learns. It is called from the link's threads, and must be quick
/// and must not call back into the `Engine`.
pub trait Sink: Send + Sync + 'static {
    fn results(&self, event: ResultsEvent);
    fn state(&self, event: StateEvent);
}

enum Msg {
    Search {
        id: u64,
        query: String,
    },
    WarmUp,
    Poke,
    /// The reader of connection number `n` has ended.
    Closed(u64),
    Stop,
}

/// A handle on the link. Cheap to clone; the link stops when the last one is dropped.
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

struct Inner {
    tx: mpsc::Sender<Msg>,
    current: Arc<Mutex<Current>>,
    state: Arc<Mutex<StateEvent>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
    }
}

impl Engine {
    /// Starts connecting to the engine at `socket`. Returns at once.
    pub fn start(socket: PathBuf, sink: Arc<dyn Sink>) -> Self {
        let (tx, rx) = mpsc::channel();
        let current = Arc::new(Mutex::new(Current::default()));
        let state = Arc::new(Mutex::new(StateEvent::up()));
        let link = Link {
            socket,
            sink,
            current: current.clone(),
            state: state.clone(),
            tx: tx.clone(),
        };
        let spawned = std::thread::Builder::new()
            .name("engine-link".into())
            .spawn(move || link.run(&rx));
        if spawned.is_err() {
            eprintln!("spotcast-launcher: cannot start the engine link");
        }
        Self {
            inner: Arc::new(Inner { tx, current, state }),
        }
    }

    /// Starts a search. Replies to older searches are dropped from now on.
    pub fn search(&self, query: String, generation: u32) {
        let id = lock(&self.inner.current).begin(generation, query.clone());
        if let Some(id) = id {
            let _ = self.inner.tx.send(Msg::Search { id, query });
        }
    }

    /// The window was just shown: connect at once if there is no connection, and start
    /// loading the engine's text model. Neither waits for a reply.
    pub fn on_show(&self) {
        let _ = self.inner.tx.send(Msg::Poke);
        let _ = self.inner.tx.send(Msg::WarmUp);
    }

    /// Whether the engine is connected now, for a page that has just loaded.
    pub fn state(&self) -> StateEvent {
        lock(&self.inner.state).clone()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Link {
    socket: PathBuf,
    sink: Arc<dyn Sink>,
    current: Arc<Mutex<Current>>,
    state: Arc<Mutex<StateEvent>>,
    /// Given to each reader, so that it can say it has ended.
    tx: mpsc::Sender<Msg>,
}

/// An open connection.
struct Connection {
    number: u64,
    writer: Stream,
}

impl Link {
    fn run(&self, rx: &mpsc::Receiver<Msg>) {
        let mut backoff = Backoff::new();
        let mut number = 0;
        loop {
            number += 1;
            match self.connect(number) {
                Ok(connection) => {
                    backoff.reset();
                    self.publish(StateEvent::up());
                    let stopped = self.serve(&connection, rx);
                    let _ = connection.writer.close();
                    if stopped {
                        return;
                    }
                    self.publish(StateEvent::down());
                }
                Err(NoHello::Silent) => self.publish(StateEvent::starting()),
                Err(NoHello::Failed) => self.publish(StateEvent::down()),
            }
            if self.wait(rx, backoff.next_delay()) {
                return;
            }
        }
    }

    /// Sleeps until the next attempt. A show ends the wait early. Returns true to stop.
    fn wait(&self, rx: &mpsc::Receiver<Msg>, delay: Duration) -> bool {
        let end = Instant::now() + delay;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(Msg::Poke) | Err(RecvTimeoutError::Timeout) => return false,
                Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => return true,
                // Searches are kept in `current` and sent after connecting.
                Ok(_) => {}
            }
        }
    }

    fn publish(&self, event: StateEvent) {
        let changed = {
            let mut state = lock(&self.state);
            let changed = *state != event;
            *state = event.clone();
            changed
        };
        if changed {
            self.sink.state(event);
        }
    }

    /// Connects, says hello, and starts the reader of this connection.
    fn connect(&self, number: u64) -> Result<Connection, NoHello> {
        let Greeted { writer, reader } = hello(&self.socket)?;
        let current = self.current.clone();
        let sink = self.sink.clone();
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name("engine-reader".into())
            .spawn(move || {
                read_replies(reader, &current, sink.as_ref());
                let _ = tx.send(Msg::Closed(number));
            })
            .map_err(|_| NoHello::Failed)?;
        Ok(Connection { number, writer })
    }

    /// Carries searches until the connection breaks (false) or the link must stop (true).
    fn serve(&self, connection: &Connection, rx: &mpsc::Receiver<Msg>) -> bool {
        let mut writer = match connection.writer.try_clone() {
            Ok(writer) => writer,
            Err(_) => return false,
        };
        let again = lock(&self.current).restart();
        if let Some((id, query)) = again
            && send(&mut writer, search_request(id, query)).is_err()
        {
            return false;
        }
        loop {
            let Ok(msg) = rx.recv() else { return true };
            let sent = match msg {
                Msg::Search { id, query } => {
                    // A newer search has already taken over: do not bother the engine.
                    if lock(&self.current).is_newest(id) {
                        send(&mut writer, search_request(id, query))
                    } else {
                        Ok(())
                    }
                }
                Msg::WarmUp => {
                    let id = lock(&self.current).fresh_id();
                    send(
                        &mut writer,
                        Request {
                            id,
                            body: Body::WarmUp,
                        },
                    )
                }
                Msg::Closed(n) if n == connection.number => return false,
                Msg::Closed(_) | Msg::Poke => Ok(()),
                Msg::Stop => return true,
            };
            if sent.is_err() {
                return false;
            }
        }
    }
}

/// A connection that has said hello. `reader` reads the same socket as `writer`, and waits
/// as long as it takes for a reply (the caller sets any limit it needs).
pub struct Greeted {
    pub writer: Stream,
    pub reader: BufReader<Stream>,
}

/// Why `hello` gave no connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoHello {
    /// Something listens, but it did not answer in time.
    Silent,
    /// Nothing listens, or what does is not our engine.
    Failed,
}

/// Connects to the engine at `socket` and says hello. Shared by the search link and the
/// media pool, so both speak the same protocol the same way.
pub fn hello(socket: &Path) -> Result<Greeted, NoHello> {
    let failed = |_| NoHello::Failed;
    let mut stream = Stream::connect(socket).map_err(failed)?;
    stream.set_write_timeout(Some(WRITE_TIME)).map_err(failed)?;
    stream.set_read_timeout(Some(HELLO_TIME)).map_err(failed)?;
    let hello = Request {
        id: 0,
        body: Body::Hello { protocol: PROTOCOL },
    };
    stream.write_all(&encode_line(&hello)).map_err(failed)?;
    let writer = stream.try_clone().map_err(failed)?;
    let mut reader = BufReader::new(stream);
    let mut buf = Vec::new();
    match read_line(&mut reader, &mut buf, MAX_REPLY_BYTES) {
        Ok(Line::Data) => {}
        // Which of the two a read that ran out of time gives depends on the system.
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            return Err(NoHello::Silent);
        }
        _ => return Err(NoHello::Failed),
    }
    match parse_reply(&buf) {
        Ok(Reply {
            body: ReplyBody::Hello { .. },
            ..
        }) => {}
        _ => return Err(NoHello::Failed),
    }
    // From here on the reader waits as long as it takes.
    reader.get_ref().set_read_timeout(None).map_err(failed)?;
    Ok(Greeted { writer, reader })
}

fn search_request(id: u64, query: String) -> Request {
    Request {
        id,
        body: Body::Search {
            query,
            limit: SEARCH_LIMIT,
            photos: true,
            apps: true,
        },
    }
}

fn send(stream: &mut Stream, request: Request) -> std::io::Result<()> {
    stream.write_all(&encode_line(&request))?;
    stream.flush()
}

/// Passes on the results of the newest search. Everything else is dropped: replies of older
/// searches, `cancelled`, and the replies to `warm_up`.
fn read_replies(mut reader: BufReader<Stream>, current: &Mutex<Current>, sink: &dyn Sink) {
    let mut buf = Vec::new();
    loop {
        match read_line(&mut reader, &mut buf, MAX_REPLY_BYTES) {
            Ok(Line::Data) => {}
            Ok(Line::TooLong) => continue,
            Ok(Line::Eof) | Err(_) => return,
        }
        let Ok(reply) = parse_reply(&buf) else {
            continue;
        };
        let ReplyBody::Results {
            complete,
            items,
            photos,
            apps,
        } = reply.body
        else {
            continue;
        };
        // The lock is held while the event goes out, so that once a newer search has begun
        // no result of an older one can follow it.
        let current = lock(current);
        if let Some(generation) = current.generation_for(reply.id) {
            sink.results(ResultsEvent {
                generation,
                complete,
                apps,
                items,
                photos,
            });
        }
    }
}

/// One request on a connection of its own, with a time limit for all of it. For commands
/// that may be slow, so that they never wait behind a search.
pub fn request(socket: &Path, body: Body, limit: Duration) -> Result<ReplyBody, String> {
    let end = Instant::now() + limit;
    let mut stream = Stream::connect(socket).map_err(|_| NOT_RUNNING.to_string())?;
    stream
        .set_write_timeout(Some(limit))
        .map_err(|e| e.to_string())?;
    let mut hello_and_request = encode_line(&Request {
        id: 1,
        body: Body::Hello { protocol: PROTOCOL },
    });
    hello_and_request.extend(encode_line(&Request { id: 2, body }));
    stream
        .write_all(&hello_and_request)
        .map_err(|e| e.to_string())?;
    let reader_stream = stream.try_clone().map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(reader_stream);
    let mut buf = Vec::new();
    let slow = || "The search engine did not answer in time.".to_string();
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(slow());
        }
        reader
            .get_ref()
            .set_read_timeout(Some(left))
            .map_err(|e| e.to_string())?;
        match read_line(&mut reader, &mut buf, MAX_REPLY_BYTES) {
            Ok(Line::Data) => {}
            Ok(Line::TooLong) => return Err("The engine's answer was too long.".into()),
            Ok(Line::Eof) => return Err("The search engine closed the connection.".into()),
            Err(_) => return Err(slow()),
        }
        if let Ok(reply) = parse_reply(&buf)
            && reply.id == 2
        {
            return Ok(reply.body);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use spotcast_proto::{Part, Reason};
    use std::io::BufRead;
    use std::os::unix::net::{UnixListener, UnixStream};

    #[test]
    fn the_wait_between_attempts_grows_to_two_seconds_and_starts_over() {
        let mut backoff = Backoff::new();
        let waits: Vec<u64> = (0..6)
            .map(|_| backoff.next_delay().as_millis() as u64)
            .collect();
        assert_eq!(waits, [250, 500, 1000, 2000, 2000, 2000]);
        backoff.reset();
        assert_eq!(backoff.next_delay(), Duration::from_millis(250));
    }

    #[test]
    fn only_the_newest_search_has_replies_that_count() {
        let mut current = Current::default();
        let first = current.begin(1, "a".into()).unwrap();
        let second = current.begin(2, "ab".into()).unwrap();
        assert_eq!(current.generation_for(first), None);
        assert_eq!(current.generation_for(second), Some(2));
        assert_eq!(current.generation_for(999), None);
    }

    #[test]
    fn an_older_generation_does_not_replace_a_newer_one() {
        let mut current = Current::default();
        let id = current.begin(5, "a".into()).unwrap();
        assert_eq!(current.begin(4, "b".into()), None);
        assert_eq!(current.generation_for(id), Some(5));
    }

    #[test]
    fn a_restart_keeps_the_query_and_generation_but_makes_old_replies_stale() {
        let mut current = Current::default();
        assert_eq!(current.restart(), None);
        let id = current.begin(3, "report".into()).unwrap();
        let (again, query) = current.restart().unwrap();
        assert_eq!(query, "report");
        assert_ne!(again, id);
        assert_eq!(current.generation_for(id), None);
        assert_eq!(current.generation_for(again), Some(3));
    }

    #[derive(Debug)]
    enum Seen {
        Results(ResultsEvent),
        State(StateEvent),
    }

    struct Collect(Mutex<mpsc::Sender<Seen>>);

    impl Sink for Collect {
        fn results(&self, event: ResultsEvent) {
            let _ = lock(&self.0).send(Seen::Results(event));
        }
        fn state(&self, event: StateEvent) {
            let _ = lock(&self.0).send(Seen::State(event));
        }
    }

    fn collector() -> (Arc<Collect>, mpsc::Receiver<Seen>) {
        let (tx, rx) = mpsc::channel();
        (Arc::new(Collect(Mutex::new(tx))), rx)
    }

    const WAIT: Duration = Duration::from_secs(10);

    fn next(rx: &mpsc::Receiver<Seen>) -> Seen {
        rx.recv_timeout(WAIT)
            .expect("the link said nothing in time")
    }

    /// The next result, skipping state changes.
    fn next_results(rx: &mpsc::Receiver<Seen>) -> ResultsEvent {
        loop {
            if let Seen::Results(event) = next(rx) {
                return event;
            }
        }
    }

    fn app(name: &str) -> AppItem {
        AppItem {
            id: format!("{name}.desktop"),
            name: name.into(),
            comment: None,
            icon: None,
            name_parts: vec![Part::plain(name)],
        }
    }

    fn file(id: i64) -> ResultItem {
        ResultItem {
            id,
            path: format!("/d/{id}.txt"),
            name: format!("{id}.txt"),
            kind: "text".into(),
            modified: 0,
            name_parts: vec![Part::plain(format!("{id}.txt"))],
            snippet_parts: vec![],
            line: None,
            page: None,
            heading: None,
            reason: Reason::Name,
            score: None,
            also: Vec::new(),
        }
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
            spotcast_proto::parse_request(line.as_bytes()).unwrap()
        }

        fn reply(&mut self, id: u64, body: ReplyBody) {
            self.writer
                .write_all(&encode_line(&Reply { id, body }))
                .unwrap();
        }

        /// Answers `hello`, and returns.
        fn greet(&mut self) {
            let hello = self.read();
            assert!(matches!(hello.body, Body::Hello { .. }));
            self.reply(
                hello.id,
                ReplyBody::Hello {
                    protocol: PROTOCOL,
                    version: "test".into(),
                },
            );
        }

        /// Reads requests until a search comes (warm_up is answered on the way).
        fn read_search(&mut self) -> (u64, String, bool) {
            loop {
                let request = self.read();
                match request.body {
                    Body::Search { query, apps, .. } => return (request.id, query, apps),
                    Body::WarmUp => self.reply(request.id, ReplyBody::Done { count: None }),
                    other => panic!("unexpected request {other:?}"),
                }
            }
        }

        fn results(&mut self, id: u64, complete: bool, items: Vec<ResultItem>) {
            self.reply(
                id,
                ReplyBody::Results {
                    complete,
                    items,
                    photos: vec![],
                    apps: vec![app("firefox")],
                },
            );
        }
    }

    fn fake_socket() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("e.sock");
        (dir, path)
    }

    fn accept(listener: &UnixListener) -> Peer {
        Peer::new(listener.accept().unwrap().0)
    }

    #[test]
    fn a_search_is_sent_with_apps_and_the_reply_comes_back_with_its_generation() {
        let (_dir, path) = fake_socket();
        let listener = UnixListener::bind(&path).unwrap();
        let (sink, rx) = collector();
        let engine = Engine::start(path, sink);
        let mut peer = accept(&listener);
        peer.greet();
        engine.search("quar".into(), 7);
        let (id, query, apps) = peer.read_search();
        assert_eq!(query, "quar");
        assert!(apps);
        peer.results(id, false, vec![file(1)]);
        peer.results(id, true, vec![file(1), file(2)]);
        let first = next_results(&rx);
        assert_eq!(
            (first.generation, first.complete, first.items.len()),
            (7, false, 1)
        );
        assert_eq!(first.apps.len(), 1);
        let second = next_results(&rx);
        assert_eq!(
            (second.generation, second.complete, second.items.len()),
            (7, true, 2)
        );
    }

    #[test]
    fn replies_of_an_older_search_and_cancelled_are_dropped() {
        let (_dir, path) = fake_socket();
        let listener = UnixListener::bind(&path).unwrap();
        let (sink, rx) = collector();
        let engine = Engine::start(path, sink);
        let mut peer = accept(&listener);
        peer.greet();
        engine.search("a".into(), 1);
        let (old, _, _) = peer.read_search();
        engine.search("ab".into(), 2);
        let (new, query, _) = peer.read_search();
        assert_eq!(query, "ab");
        peer.reply(old, ReplyBody::Cancelled);
        peer.results(old, true, vec![file(100)]);
        peer.results(new, true, vec![file(1)]);
        let event = next_results(&rx);
        assert_eq!(event.generation, 2);
        assert_eq!(event.items[0].id, 1);
    }

    #[test]
    fn the_newest_search_is_sent_again_when_the_engine_restarts() {
        let (_dir, path) = fake_socket();
        let listener = UnixListener::bind(&path).unwrap();
        let (sink, rx) = collector();
        let engine = Engine::start(path, sink);
        let mut peer = accept(&listener);
        peer.greet();
        engine.search("report".into(), 3);
        let (_, query, _) = peer.read_search();
        assert_eq!(query, "report");
        // The engine goes away in the middle of the search.
        drop(peer);
        let mut again = accept(&listener);
        again.greet();
        let (id, query, apps) = again.read_search();
        assert_eq!(query, "report");
        assert!(apps);
        again.results(id, true, vec![file(9)]);
        let event = next_results(&rx);
        assert_eq!((event.generation, event.items[0].id), (3, 9));
        assert!(!engine.state().message.is_some());
    }

    #[test]
    fn the_state_follows_the_engine_and_a_show_connects_at_once() {
        let (_dir, path) = fake_socket();
        let (sink, rx) = collector();
        let engine = Engine::start(path.clone(), sink);
        match next(&rx) {
            Seen::State(state) => {
                assert!(!state.connected);
                assert_eq!(state.message.as_deref(), Some(NOT_RUNNING));
            }
            other => panic!("{other:?}"),
        }
        assert!(!engine.state().connected);
        let listener = UnixListener::bind(&path).unwrap();
        engine.on_show();
        let mut peer = accept(&listener);
        peer.greet();
        match next(&rx) {
            Seen::State(state) => assert!(state.connected),
            other => panic!("{other:?}"),
        }
        // A show also asks the engine to warm up.
        assert_eq!(peer.read().body, Body::WarmUp);
    }

    /// An engine that checks its index listens, but answers only when it is done.
    #[test]
    fn an_engine_that_listens_but_does_not_answer_yet_is_starting() {
        let (_dir, path) = fake_socket();
        let listener = UnixListener::bind(&path).unwrap();
        let (sink, rx) = collector();
        let engine = Engine::start(path, sink);
        let silent = accept(&listener);
        match next(&rx) {
            Seen::State(state) => {
                assert!(!state.connected && state.starting);
                assert_eq!(state.message.as_deref(), Some(STARTING));
            }
            other => panic!("{other:?}"),
        }
        drop(silent);
        accept(&listener).greet();
        assert!(matches!(next(&rx), Seen::State(s) if s.connected && !s.starting));
        drop(engine);
    }

    #[test]
    fn a_search_made_while_the_engine_is_away_is_sent_when_it_returns() {
        let (_dir, path) = fake_socket();
        let (sink, rx) = collector();
        let engine = Engine::start(path.clone(), sink);
        assert!(matches!(next(&rx), Seen::State(s) if !s.connected));
        engine.search("early".into(), 1);
        let listener = UnixListener::bind(&path).unwrap();
        engine.on_show();
        let mut peer = accept(&listener);
        peer.greet();
        let (id, query, _) = peer.read_search();
        assert_eq!(query, "early");
        peer.results(id, true, vec![]);
        assert_eq!(next_results(&rx).generation, 1);
    }

    #[test]
    fn a_request_has_a_connection_of_its_own_and_gets_its_reply() {
        let (_dir, path) = fake_socket();
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let mut peer = accept(&listener);
            peer.greet();
            let asked = peer.read();
            assert_eq!(asked.body, Body::Pause);
            peer.reply(asked.id, ReplyBody::Done { count: Some(4) });
        });
        let reply = request(&path, Body::Pause, REQUEST_TIME).unwrap();
        assert_eq!(reply, ReplyBody::Done { count: Some(4) });
        server.join().unwrap();
    }

    #[test]
    fn a_request_to_an_engine_that_never_answers_gives_up_in_time() {
        let (_dir, path) = fake_socket();
        let listener = UnixListener::bind(&path).unwrap();
        let started = Instant::now();
        let silent = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            std::thread::sleep(Duration::from_secs(2));
            drop(stream);
        });
        let error = request(&path, Body::Status, Duration::from_millis(300)).unwrap_err();
        assert!(error.contains("did not answer"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(2));
        silent.join().unwrap();
    }

    #[test]
    fn a_request_with_no_engine_says_how_to_start_it() {
        let (_dir, path) = fake_socket();
        let error = request(&path, Body::Status, REQUEST_TIME).unwrap_err();
        assert_eq!(error, NOT_RUNNING);
    }
}
