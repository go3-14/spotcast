//! Helpers for tests that run the engine and talk to it over its socket.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use spotcast_platform::ipc::Stream;
use spotcast_proto::{
    Body, Reply, ReplyBody, Request, ResultItem, StatusInfo, encode_line, parse_reply,
};

pub const WAIT: Duration = Duration::from_secs(30);

pub fn wait_until(what: &str, timeout: Duration, mut check: impl FnMut() -> bool) {
    let start = Instant::now();
    while !check() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// A temp folder with the data folder and socket path for one engine.
pub struct Home {
    pub dir: tempfile::TempDir,
}

impl Home {
    pub fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    pub fn data(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    /// The socket in its default place, below the data folder.
    pub fn socket(&self) -> PathBuf {
        self.data().join("run").join("engine.sock")
    }

    /// A folder for models that does not exist, so no model is installed.
    pub fn models(&self) -> PathBuf {
        self.dir.path().join("models")
    }

    /// A folder of files to index.
    pub fn docs(&self) -> PathBuf {
        let docs = self.dir.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        docs.canonicalize().unwrap()
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_spotcastd"));
        command
            .env("SPOTCAST_DATA_DIR", self.data())
            .env("SPOTCAST_MODELS_DIR", self.models())
            .env_remove("SPOTCAST_SOCKET")
            .env_remove("XDG_RUNTIME_DIR")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    pub fn start(&self) -> Daemon {
        let child = self.command().spawn().unwrap();
        let daemon = Daemon { child: Some(child) };
        wait_until("the engine to answer", WAIT, || {
            Client::try_connect(&self.socket()).is_some()
        });
        daemon
    }
}

/// A running `spotcastd`. It is killed, by its process id, when dropped.
pub struct Daemon {
    child: Option<Child>,
}

impl Daemon {
    pub fn pid(&self) -> u32 {
        self.child.as_ref().unwrap().id()
    }

    pub fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    pub fn terminate(&mut self) {
        let status = Command::new("kill")
            .arg("-TERM")
            .arg(self.pid().to_string())
            .status()
            .unwrap();
        assert!(status.success());
    }

    pub fn wait_exit(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let child = self.child.as_mut().unwrap();
        let start = Instant::now();
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                self.child = None;
                return status;
            }
            assert!(start.elapsed() < timeout, "the engine did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.kill();
    }
}

pub struct Client {
    reader: BufReader<Stream>,
    writer: Stream,
    next_id: u64,
}

impl Client {
    pub fn try_connect(socket: &Path) -> Option<Self> {
        let stream = Stream::connect(socket).ok()?;
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .ok()?;
        let mut client = Client {
            reader: BufReader::new(stream.try_clone().ok()?),
            writer: stream,
            next_id: 1,
        };
        // The engine may already have refused and closed this connection.
        let hello = encode_line(&Request {
            id: 1,
            body: Body::Hello { protocol: 1 },
        });
        client.writer.write_all(&hello).ok()?;
        let mut line = Vec::new();
        client.reader.read_until(b'\n', &mut line).ok()?;
        match parse_reply(&line).ok()?.body {
            ReplyBody::Hello { .. } => Some(client),
            _ => None,
        }
    }

    pub fn connect(socket: &Path) -> Self {
        Self::try_connect(socket).expect("the engine does not answer")
    }

    pub fn send_raw(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).unwrap();
    }

    pub fn send(&mut self, body: Body) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let line = encode_line(&Request { id, body });
        self.send_raw(&line);
        id
    }

    pub fn read(&mut self) -> Reply {
        let mut line = Vec::new();
        let n = self.reader.read_until(b'\n', &mut line).unwrap();
        assert!(n > 0, "the engine closed the connection");
        parse_reply(&line).unwrap_or_else(|e| panic!("bad reply {line:?}: {e}"))
    }

    /// Reads replies up to and including the final one of this request.
    pub fn read_final(&mut self, id: u64) -> Vec<Reply> {
        let mut replies = Vec::new();
        loop {
            let reply = self.read();
            assert_eq!(reply.id, id, "a reply for another request: {reply:?}");
            let last = is_final(&reply.body);
            replies.push(reply);
            if last {
                return replies;
            }
        }
    }

    pub fn request(&mut self, body: Body) -> Vec<Reply> {
        let id = self.send(body);
        self.read_final(id)
    }

    pub fn ok(&mut self, body: Body) -> ReplyBody {
        let reply = self.request(body).pop().unwrap().body;
        assert!(!matches!(reply, ReplyBody::Error { .. }), "{reply:?}");
        reply
    }

    pub fn search(&mut self, query: &str) -> Vec<ResultItem> {
        let body = Body::Search {
            query: query.to_string(),
            limit: 50,
            photos: true,
            apps: false,
        };
        match self.request(body).pop().unwrap().body {
            ReplyBody::Results {
                complete: true,
                items,
                ..
            } => items,
            other => panic!("not a complete result: {other:?}"),
        }
    }

    pub fn search_limited(&mut self, query: &str, limit: u32) -> Vec<ResultItem> {
        let body = Body::Search {
            query: query.to_string(),
            limit,
            photos: true,
            apps: false,
        };
        match self.request(body).pop().unwrap().body {
            ReplyBody::Results {
                complete: true,
                items,
                ..
            } => items,
            other => panic!("not a complete result: {other:?}"),
        }
    }

    pub fn search_names(&mut self, query: &str) -> Vec<String> {
        self.search(query).into_iter().map(|i| i.name).collect()
    }

    pub fn status(&mut self) -> StatusInfo {
        match self.ok(Body::Status) {
            ReplyBody::Status(status) => status,
            other => panic!("{other:?}"),
        }
    }

    pub fn add_folder(&mut self, path: &Path) {
        self.ok(Body::AddFolder {
            path: path.to_str().unwrap().to_string(),
        });
    }

    /// Waits until `files` files are known and no work is left.
    pub fn wait_indexed(&mut self, files: u64) {
        let start = Instant::now();
        loop {
            let s = self.status();
            if s.files == files && !s.scanning && s.waiting + s.retrying + s.running == 0 {
                return;
            }
            assert!(start.elapsed() < WAIT, "not indexed in time: {s:?}");
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Searches until the names found are exactly `expected`.
    pub fn wait_for(&mut self, query: &str, expected: &[&str]) {
        let start = Instant::now();
        loop {
            let last = self.search_names(query);
            if last == expected {
                return;
            }
            assert!(
                start.elapsed() < WAIT,
                "search {query:?}: wanted {expected:?}, last saw {last:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

pub fn is_final(body: &ReplyBody) -> bool {
    !matches!(
        body,
        ReplyBody::Results {
            complete: false,
            ..
        }
    )
}

/// Another way to look for processes left behind: none of ours should still run.
pub fn process_is_gone(pid: u32) -> bool {
    !Path::new(&format!("/proc/{pid}")).exists()
}
