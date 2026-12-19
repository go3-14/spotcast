//! One client connection: a reader thread, and a search thread.
//!
//! The reader answers plain requests itself. A search goes into a one-place mailbox for
//! the search thread, replacing any search still waiting there. Every search gets exactly
//! one final reply, either complete results or `cancelled`.

use std::io::{self, BufRead, BufReader, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use rusqlite::{Connection, InterruptHandle};
use spotcast_platform::ipc::Stream;
use spotcast_proto::{
    Body, MAX_REQUEST_BYTES, MAX_SEARCH_LIMIT, Reply, ReplyBody, encode_line, error_code,
    parse_request,
};

use crate::apps;
use crate::requests::{self, ApiError};
use crate::search::{self, Outcome, PhotoSearch, Ranking, now_seconds};
use crate::shared::{Admission, Shared, lock};

const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

struct Job {
    id: u64,
    /// The search number, to tell whether a newer search has come since.
    number: u64,
    query: String,
    limit: usize,
    photos: bool,
    apps: bool,
}

#[derive(Default)]
struct Mailbox {
    job: Option<Job>,
    closed: bool,
}

struct Conn {
    shared: Arc<Shared>,
    writer: Mutex<Stream>,
    /// Set when a write failed. The connection is then closed.
    dead: AtomicBool,
    /// Goes up with every search. A search is current while it holds the newest number.
    search_no: AtomicU64,
    mailbox: Mutex<Mailbox>,
    wake: Condvar,
    interrupt: Mutex<Option<InterruptHandle>>,
}

/// Serves one connection until it ends. Returns when both threads are done.
pub(crate) fn serve(admission: Admission, stream: Stream) {
    let shared = admission.shared.clone();
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    if stream.set_write_timeout(Some(WRITE_TIMEOUT)).is_err() {
        return;
    }
    let conn = Conn {
        shared,
        writer: Mutex::new(stream),
        dead: AtomicBool::new(false),
        search_no: AtomicU64::new(0),
        mailbox: Mutex::new(Mailbox::default()),
        wake: Condvar::new(),
        interrupt: Mutex::new(None),
    };
    std::thread::scope(|scope| {
        let searcher = std::thread::Builder::new()
            .name("spotcast-search".into())
            .spawn_scoped(scope, || conn.search_loop());
        if searcher.is_ok() {
            conn.read_loop(read_half);
        }
        conn.close();
    });
    drop(admission);
}

enum Line {
    Eof,
    Data,
    TooLong,
}

/// Reads one line into `buf`. A line over `max` bytes is read to its end and dropped,
/// without keeping it in memory.
fn read_line(reader: &mut impl BufRead, buf: &mut Vec<u8>, max: usize) -> io::Result<Line> {
    buf.clear();
    let mut too_long = false;
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Ok(Line::Eof);
        }
        let end = chunk.iter().position(|&b| b == b'\n');
        let piece = &chunk[..end.unwrap_or(chunk.len())];
        if !too_long {
            if buf.len() + piece.len() > max {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(piece);
            }
        }
        let used = end.map_or(chunk.len(), |i| i + 1);
        reader.consume(used);
        if end.is_some() {
            return Ok(if too_long { Line::TooLong } else { Line::Data });
        }
    }
}

impl Conn {
    fn send(&self, id: u64, body: ReplyBody) -> bool {
        if self.dead.load(Ordering::Acquire) {
            return false;
        }
        let line = encode_line(&Reply { id, body });
        let mut writer = lock(&self.writer);
        let sent = writer.write_all(&line).and_then(|()| writer.flush());
        if sent.is_err() {
            // A client that does not read is closed, so nothing else waits for it.
            self.dead.store(true, Ordering::Release);
            let _ = writer.close();
            return false;
        }
        true
    }

    fn send_error(&self, id: u64, code: &str, message: &str) {
        self.send(
            id,
            ReplyBody::Error {
                code: code.to_string(),
                message: message.to_string(),
            },
        );
    }

    fn read_loop(&self, stream: Stream) {
        let mut reader = BufReader::new(stream);
        let mut buf = Vec::new();
        loop {
            if self.dead.load(Ordering::Acquire) || self.shared.is_stopping() {
                return;
            }
            match read_line(&mut reader, &mut buf, MAX_REQUEST_BYTES) {
                Ok(Line::Data) => self.handle_line(&buf),
                Ok(Line::TooLong) => self.send_error(
                    0,
                    error_code::BAD_REQUEST,
                    "the request is longer than 64 KB",
                ),
                Ok(Line::Eof) | Err(_) => return,
            }
        }
    }

    fn handle_line(&self, line: &[u8]) {
        let line = line.trim_ascii();
        if line.is_empty() {
            return;
        }
        let request = match parse_request(line) {
            Ok(request) => request,
            Err(e) => return self.send_error(e.id, error_code::BAD_REQUEST, e.message),
        };
        let id = request.id;
        let handled = catch_unwind(AssertUnwindSafe(|| match request.body {
            Body::Search {
                query,
                limit,
                photos,
                apps,
            } => self.submit_search(id, query, limit, photos, apps),
            other => {
                let shutdown = matches!(other, Body::Shutdown);
                let sent = match requests::handle(&self.shared, other) {
                    Ok(body) => self.send(id, body),
                    Err(e) => {
                        self.send_error(id, e.code, &e.message);
                        true
                    }
                };
                // The reply goes first, because stopping closes the connections.
                if shutdown {
                    self.shared.shutdown.trigger();
                }
                sent
            }
        }));
        if handled.is_err() {
            eprintln!("spotcastd: a request failed unexpectedly");
            self.send_error(
                id,
                error_code::INTERNAL,
                "the engine could not finish the request",
            );
        }
    }

    fn submit_search(&self, id: u64, query: String, limit: u32, photos: bool, apps: bool) -> bool {
        if !(1..=MAX_SEARCH_LIMIT).contains(&limit) {
            let e = ApiError::new(
                error_code::INVALID,
                format!("the limit must be from 1 to {MAX_SEARCH_LIMIT}"),
            );
            self.send_error(id, e.code, &e.message);
            return true;
        }
        // Order matters: the new number first, so the old search sees that it is old
        // before it is interrupted.
        let number = self.search_no.fetch_add(1, Ordering::SeqCst) + 1;
        let replaced = lock(&self.mailbox).job.replace(Job {
            id,
            number,
            query,
            limit: limit as usize,
            photos,
            apps,
        });
        if let Some(old) = replaced {
            self.send(old.id, ReplyBody::Cancelled);
        }
        self.interrupt_running();
        self.wake.notify_all();
        true
    }

    fn interrupt_running(&self) {
        if let Some(handle) = lock(&self.interrupt).as_ref() {
            handle.interrupt();
        }
    }

    /// Called when the reader is done: cancels what runs and lets the search thread end.
    fn close(&self) {
        self.search_no.fetch_add(1, Ordering::SeqCst);
        lock(&self.mailbox).closed = true;
        self.interrupt_running();
        self.wake.notify_all();
        let _ = lock(&self.writer).close();
    }

    fn is_current(&self, number: u64) -> bool {
        self.search_no.load(Ordering::SeqCst) == number
            && !self.dead.load(Ordering::Acquire)
            && !self.shared.is_stopping()
    }

    /// Waits for the next search. None when the connection is closed.
    fn next_job(&self) -> Option<Job> {
        let mut mailbox = lock(&self.mailbox);
        loop {
            if mailbox.closed {
                return None;
            }
            if let Some(job) = mailbox.job.take() {
                return Some(job);
            }
            mailbox = self
                .wake
                .wait(mailbox)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn search_loop(&self) {
        let mut reader: Option<Connection> = None;
        while let Some(job) = self.next_job() {
            let body = self.run_job(&job, &mut reader);
            self.send(job.id, body);
        }
    }

    /// The final reply of one search.
    fn run_job(&self, job: &Job, reader: &mut Option<Connection>) -> ReplyBody {
        if !self.is_current(job.number) {
            return ReplyBody::Cancelled;
        }
        if reader.is_none() {
            match self.shared.db.reader() {
                Ok(conn) => {
                    *lock(&self.interrupt) = Some(conn.get_interrupt_handle());
                    *reader = Some(conn);
                }
                Err(_) => return internal_error(),
            }
        }
        let Some(conn) = reader.as_ref() else {
            return internal_error();
        };
        let cancelled = || !self.is_current(job.number);
        let mut partial = |items, apps| {
            self.send(
                job.id,
                ReplyBody::Results {
                    complete: false,
                    items,
                    photos: Vec::new(),
                    apps,
                },
            );
        };
        // A stale list is reloaded in the background. This search uses what it has.
        if job.apps {
            self.shared.apps.reload_if_older_than(apps::MAX_AGE);
        }
        let apps_index = job.apps.then(|| self.shared.apps.snapshot());
        let usage = self.shared.usages.snapshot();
        let ranking = Ranking {
            apps: apps_index.as_deref(),
            usage: Some(usage.as_ref()),
            now: now_seconds(),
        };
        let photo_search = PhotoSearch {
            index: &self.shared.photo_index,
            model: &self.shared.query_model,
            failed: &self.shared.photo_search_failed,
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            search::run(
                &self.shared.names,
                conn,
                &job.query,
                job.limit,
                self.shared.home_dir.as_deref(),
                job.photos.then_some(&photo_search),
                &ranking,
                &cancelled,
                &mut partial,
            )
        }));
        match outcome {
            Ok(Ok(Outcome::Done(found))) => ReplyBody::Results {
                complete: true,
                items: found.items,
                photos: found.photos,
                apps: found.apps,
            },
            Ok(Ok(Outcome::Cancelled)) => ReplyBody::Cancelled,
            Ok(Err(_)) | Err(_) => internal_error(),
        }
    }
}

fn internal_error() -> ReplyBody {
    ReplyBody::Error {
        code: error_code::INTERNAL.to_string(),
        message: "the search could not be finished".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn lines(input: &[u8], max: usize) -> Vec<(String, bool)> {
        let mut reader = BufReader::with_capacity(8, Cursor::new(input.to_vec()));
        let mut buf = Vec::new();
        let mut out = Vec::new();
        loop {
            match read_line(&mut reader, &mut buf, max).unwrap() {
                Line::Eof => return out,
                Line::Data => out.push((String::from_utf8_lossy(&buf).into_owned(), false)),
                Line::TooLong => out.push((String::new(), true)),
            }
        }
    }

    #[test]
    fn lines_are_split_on_newlines() {
        let got = lines(b"one\ntwo\n\nthree\n", 100);
        let text: Vec<&str> = got.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(text, ["one", "two", "", "three"]);
    }

    #[test]
    fn a_line_over_the_limit_is_dropped_and_the_next_one_still_reads() {
        let mut input = vec![b'x'; 50];
        input.extend_from_slice(b"\nok\n");
        let got = lines(&input, 10);
        assert_eq!(got, [(String::new(), true), ("ok".to_string(), false)]);
        // Exactly at the limit is fine.
        let got = lines(b"0123456789\n", 10);
        assert_eq!(got, [("0123456789".to_string(), false)]);
    }

    #[test]
    fn a_line_without_a_newline_at_the_end_is_not_a_request() {
        assert!(lines(b"partial", 100).is_empty());
    }
}
