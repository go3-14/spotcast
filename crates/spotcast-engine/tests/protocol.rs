//! What the engine does with odd, bad and many requests.
#![cfg(unix)]

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant};

use common::{Client, Home, WAIT, wait_until};
use spotcast_platform::ipc::Stream;
use spotcast_proto::{Body, MAX_REQUEST_BYTES, Reply, ReplyBody, error_code, parse_reply};

fn error_of(reply: &Reply) -> (&str, u64) {
    match &reply.body {
        ReplyBody::Error { code, .. } => (code.as_str(), reply.id),
        other => panic!("expected an error, got {other:?}"),
    }
}

/// Sends a hello with a recognisable id and reads until its answer, returning what
/// came before.
fn ping(client: &mut Client, id: u64) -> Vec<Reply> {
    let line = format!("{{\"id\":{id},\"type\":\"hello\",\"protocol\":1}}\n");
    client.send_raw(line.as_bytes());
    let mut before = Vec::new();
    loop {
        let reply = client.read();
        if reply.id == id && matches!(reply.body, ReplyBody::Hello { .. }) {
            return before;
        }
        before.push(reply);
    }
}

fn big_line(len: usize) -> Vec<u8> {
    let head = br#"{"id":9,"type":"search","query":""#;
    let tail = br#""}"#;
    let mut line = head.to_vec();
    line.resize(len - tail.len(), b'a');
    line.extend_from_slice(tail);
    assert_eq!(line.len(), len);
    line.push(b'\n');
    line
}

#[test]
fn every_kind_of_bad_message_gets_an_error_and_the_connection_stays_open() {
    let home = Home::new();
    let _daemon = home.start();
    let mut client = Client::connect(&home.socket());
    let cases: Vec<(Vec<u8>, &str, u64)> = vec![
        (b"not json\n".to_vec(), error_code::BAD_REQUEST, 0),
        (b"[]\n".to_vec(), error_code::BAD_REQUEST, 0),
        (b"null\n".to_vec(), error_code::BAD_REQUEST, 0),
        (b"{}\n".to_vec(), error_code::BAD_REQUEST, 0),
        (b"{\"id\":1}\n".to_vec(), error_code::BAD_REQUEST, 1),
        (
            b"{\"id\":2,\"type\":\"nope\"}\n".to_vec(),
            error_code::BAD_REQUEST,
            2,
        ),
        (
            b"{\"id\":3,\"type\":\"search\"}\n".to_vec(),
            error_code::BAD_REQUEST,
            3,
        ),
        (
            b"{\"id\":4,\"type\":\"search\",\"query\":5}\n".to_vec(),
            error_code::BAD_REQUEST,
            4,
        ),
        (
            b"{\"id\":5,\"type\":\"search\",\"query\":\"x\",\"limit\":\"5\"}\n".to_vec(),
            error_code::BAD_REQUEST,
            5,
        ),
        (
            b"{\"id\":6,\"type\":\"search\",\"query\":\"x\",\"limit\":0}\n".to_vec(),
            error_code::INVALID,
            6,
        ),
        (
            b"{\"id\":7,\"type\":\"search\",\"query\":\"x\",\"limit\":201}\n".to_vec(),
            error_code::INVALID,
            7,
        ),
        (
            b"{\"id\":8,\"type\":\"search\",\"query\":\"x\",\"limit\":-1}\n".to_vec(),
            error_code::BAD_REQUEST,
            8,
        ),
        (
            b"{\"id\":-1,\"type\":\"status\"}\n".to_vec(),
            error_code::BAD_REQUEST,
            0,
        ),
        (
            b"{\"id\":99999999999999999999999,\"type\":\"status\"}\n".to_vec(),
            error_code::BAD_REQUEST,
            0,
        ),
        (b"\xff\xfe\xfd\n".to_vec(), error_code::BAD_REQUEST, 0),
        (
            b"{\"id\":10,\"type\":\"search\",\"query\":\"\xff\"}\n".to_vec(),
            error_code::BAD_REQUEST,
            0,
        ),
        (b"\0\0\0\n".to_vec(), error_code::BAD_REQUEST, 0),
        (
            format!("{}{}\n", "[".repeat(5000), "]".repeat(5000)).into_bytes(),
            error_code::BAD_REQUEST,
            0,
        ),
        (
            b"{\"id\":11,\"type\":\"add_folder\",\"path\":\"relative/dir\"}\n".to_vec(),
            error_code::INVALID,
            11,
        ),
        (
            b"{\"id\":12,\"type\":\"add_folder\",\"path\":\"/does/not/exist\"}\n".to_vec(),
            error_code::INVALID,
            12,
        ),
        (
            b"{\"id\":13,\"type\":\"remove_folder\",\"path\":\"/never/added\"}\n".to_vec(),
            error_code::NOT_FOUND,
            13,
        ),
        (
            b"{\"id\":14,\"type\":\"failures\",\"limit\":0}\n".to_vec(),
            error_code::INVALID,
            14,
        ),
        (
            b"{\"id\":15,\"type\":\"rescan\",\"accept_empty\":\"/never/added\"}\n".to_vec(),
            error_code::NOT_FOUND,
            15,
        ),
        (big_line(MAX_REQUEST_BYTES + 1), error_code::BAD_REQUEST, 0),
        (big_line(500_000), error_code::BAD_REQUEST, 0),
    ];
    for (n, (line, code, id)) in cases.iter().enumerate() {
        client.send_raw(line);
        let reply = client.read();
        assert_eq!(error_of(&reply), (*code, *id), "case {n}");
        let before = ping(&mut client, 1_000 + n as u64);
        assert!(before.is_empty(), "case {n}: extra replies {before:?}");
    }
}

#[test]
fn a_line_of_exactly_the_limit_is_read_and_blank_lines_are_ignored() {
    let home = Home::new();
    let _daemon = home.start();
    let mut client = Client::connect(&home.socket());
    client.send_raw(b"\n   \r\n");
    client.send_raw(&big_line(MAX_REQUEST_BYTES));
    let reply = client.read();
    assert_eq!(reply.id, 9);
    assert!(matches!(
        reply.body,
        ReplyBody::Results { .. } | ReplyBody::Error { .. }
    ));
    // The line was read as a request, so it is not the "too long" error.
    if let ReplyBody::Error { message, .. } = &reply.body {
        assert!(!message.contains("longer"), "{message}");
    }
    client.read(); // the final reply, if the first was a partial one
    let _ = ping(&mut client, 5);
}

/// A small, fixed pseudo-random generator, so the test is the same every time.
struct Xorshift(u64);

impl Xorshift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[test]
fn pseudo_random_garbage_never_breaks_the_connection() {
    let home = Home::new();
    let _daemon = home.start();
    let mut client = Client::connect(&home.socket());
    let mut rng = Xorshift(0x9E37_79B9_7F4A_7C15);
    let templates: [&[u8]; 3] = [
        br#"{"id":3,"type":"search","query":"zebra","limit":5}"#,
        br#"{"id":3,"type":"hello","protocol":1}"#,
        br#"{"id":3,"type":"folders"}"#,
    ];
    for round in 0..400u64 {
        let mut line = match rng.next() % 3 {
            // Pure noise.
            0 => (0..(rng.next() % 200)).map(|_| rng.next() as u8).collect(),
            // A valid request with a few bytes changed.
            1 => {
                let mut line = templates[(rng.next() % 3) as usize].to_vec();
                for _ in 0..=(rng.next() % 4) {
                    let at = (rng.next() as usize) % line.len();
                    line[at] = rng.next() as u8;
                }
                line
            }
            // A valid request cut short.
            _ => {
                let template = templates[(rng.next() % 3) as usize];
                template[..(rng.next() as usize) % template.len()].to_vec()
            }
        };
        // One line each: a newline inside would make two lines.
        line.retain(|&b| b != b'\n');
        line.push(b'\n');
        client.send_raw(&line);
        // Whatever came back, the connection still answers an ordinary request.
        ping(&mut client, (1 << 40) + round);
    }
}

#[test]
fn a_hundred_searches_without_waiting_get_a_hundred_final_replies() {
    let home = Home::new();
    let docs = home.docs();
    for i in 0..3000 {
        fs::write(
            docs.join(format!("report-{i:04}.txt")),
            format!("line about topic{i}\n"),
        )
        .unwrap();
    }
    let _daemon = home.start();
    let mut client = Client::connect(&home.socket());
    client.add_folder(&docs);
    client.wait_indexed(3000);

    let queries: Vec<String> = (0..100).map(|i| format!("report-{i:04}")).collect();
    let ids: Vec<u64> = queries
        .iter()
        .map(|q| {
            client.send(Body::Search {
                query: q.clone(),
                limit: 10,
                photos: true,
                apps: false,
            })
        })
        .collect();
    let mut finals = std::collections::HashMap::new();
    while finals.len() < ids.len() {
        let reply = client.read();
        assert!(ids.contains(&reply.id), "unknown id {}", reply.id);
        match reply.body {
            ReplyBody::Results {
                complete: false, ..
            } => {}
            body @ (ReplyBody::Results { complete: true, .. } | ReplyBody::Cancelled) => {
                let old = finals.insert(reply.id, body);
                assert!(old.is_none(), "two final replies for {}", reply.id);
            }
            other => panic!("{other:?}"),
        }
    }
    // Nothing more arrives for these searches.
    let before = ping(&mut client, 7_777);
    assert!(before.iter().all(|r| !ids.contains(&r.id)), "{before:?}");

    // The last search always completes, and gives the right answer.
    let last = ids[99];
    let ReplyBody::Results {
        complete: true,
        items,
        ..
    } = &finals[&last]
    else {
        panic!("the last search was {:?}", finals[&last]);
    };
    assert_eq!(items[0].name, "report-0099.txt");
    assert_eq!(items, &client.search_limited("report-0099", 10));
}

#[test]
fn a_client_that_never_reads_does_not_slow_others() {
    let home = Home::new();
    let _daemon = home.start();
    let stuck = Stream::connect(&home.socket()).unwrap();
    let mut flood = stuck.try_clone().unwrap();
    // Enough requests that the replies cannot fit in the socket's buffers.
    let sender = std::thread::spawn(move || {
        let line = b"{\"id\":1,\"type\":\"status\"}\n";
        for _ in 0..30_000 {
            if flood.write_all(line).is_err() {
                break;
            }
        }
    });
    std::thread::sleep(Duration::from_millis(300));
    let mut other = Client::connect(&home.socket());
    let start = Instant::now();
    for _ in 0..20 {
        other.status();
    }
    assert!(start.elapsed() < Duration::from_secs(3));
    // After the write timeout (5 s) the engine closes the stuck connection. What it had
    // already sent can still be read, and then the stream ends.
    std::thread::sleep(Duration::from_secs(6));
    stuck
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let mut reader = BufReader::new(stuck);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => assert!(
                e.kind() != std::io::ErrorKind::WouldBlock
                    && e.kind() != std::io::ErrorKind::TimedOut,
                "the connection was not closed"
            ),
        }
    }
    sender.join().unwrap();
}

#[test]
fn the_thirty_third_connection_is_refused_with_an_error() {
    let home = Home::new();
    let _daemon = home.start();
    let mut held: Vec<Client> = (0..32).map(|_| Client::connect(&home.socket())).collect();
    let extra = Stream::connect(&home.socket()).unwrap();
    let mut line = String::new();
    BufReader::new(extra).read_line(&mut line).unwrap();
    let reply = parse_reply(line.as_bytes()).unwrap();
    assert_eq!(error_of(&reply).0, error_code::BUSY);
    // A place frees up when a client leaves.
    held.pop();
    wait_until("a free place", WAIT, || {
        Client::try_connect(&home.socket()).is_some()
    });
}

#[cfg(target_os = "linux")]
fn threads_named(prefix: &str) -> usize {
    fs::read_dir("/proc/self/task")
        .unwrap()
        .flatten()
        .filter(|t| {
            fs::read_to_string(t.path().join("comm")).is_ok_and(|name| name.starts_with(prefix))
        })
        .count()
}

/// Clients that leave in the middle of searches leave no thread behind.
#[cfg(target_os = "linux")]
#[test]
fn clients_that_disconnect_in_the_middle_of_a_search_leave_no_thread() {
    use spotcast_engine::{Config, Engine, ShutdownHandle};

    let home = Home::new();
    let docs = home.docs();
    for i in 0..2000 {
        fs::write(docs.join(format!("file-{i}.txt")), "some words\n").unwrap();
    }
    let engine = Engine::start(
        Config {
            data_dir: home.data(),
            socket_path: home.socket(),
            private_socket_dir: true,
            models_dir: Some(home.models()),
            home_dir: None,
        },
        ShutdownHandle::new(),
    )
    .unwrap();
    {
        let mut setup = Client::connect(&home.socket());
        setup.add_folder(&docs);
        setup.wait_indexed(2000);
    }
    for _ in 0..30 {
        let mut client = Client::connect(&home.socket());
        for i in 0..20 {
            client.send(Body::Search {
                query: format!("file words {i}"),
                limit: 50,
                photos: true,
                apps: false,
            });
        }
        // Dropped here, with searches still running.
    }
    wait_until("connection threads to end", Duration::from_secs(10), || {
        threads_named("spotcast-conn") == 0 && threads_named("spotcast-search") == 0
    });
    let start = Instant::now();
    engine.stop();
    assert!(start.elapsed() < Duration::from_secs(5));
}
