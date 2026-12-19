//! A connection to the engine.

use std::fmt;
use std::io::{BufRead, BufReader, Write};

use anyhow::{Context, Result, anyhow, bail};
use spotcast_platform::{ipc::Stream, paths};
use spotcast_proto::{Body, PROTOCOL, ReplyBody, Request, encode_line, parse_reply};

/// The engine is not running. The command line exits with code 2.
#[derive(Debug)]
pub struct NotRunning;

pub const NOT_RUNNING_MESSAGE: &str = "The engine is not running. Start it with `spotcastd`, or run `spotcast service install` to start it at login.";

impl fmt::Display for NotRunning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(NOT_RUNNING_MESSAGE)
    }
}

impl std::error::Error for NotRunning {}

pub struct Client {
    reader: BufReader<Stream>,
    writer: Stream,
    next_id: u64,
}

impl Client {
    pub fn connect() -> Result<Self> {
        let socket = paths::socket_path()?;
        let stream = match Stream::connect(&socket) {
            Ok(stream) => stream,
            Err(e) if is_not_running(&e) => return Err(NotRunning.into()),
            Err(e) => return Err(e).context("cannot connect to the engine"),
        };
        let mut client = Client {
            reader: BufReader::new(stream.try_clone()?),
            writer: stream,
            next_id: 1,
        };
        match client.call(Body::Hello { protocol: PROTOCOL })? {
            ReplyBody::Hello { protocol, .. } if protocol == PROTOCOL => Ok(client),
            ReplyBody::Hello { version, .. } => bail!(
                "the engine (version {version}) speaks a different protocol; \
                 restart it after updating Spotcast"
            ),
            _ => bail!("the engine gave an unexpected answer"),
        }
    }

    /// Sends a request and returns its final reply. An error reply becomes an error.
    pub fn call(&mut self, body: Body) -> Result<ReplyBody> {
        let id = self.next_id;
        self.next_id += 1;
        self.writer.write_all(&encode_line(&Request { id, body }))?;
        loop {
            let mut line = Vec::new();
            if self.reader.read_until(b'\n', &mut line)? == 0 {
                bail!("the engine closed the connection");
            }
            let reply = parse_reply(&line)
                .map_err(|_| anyhow!("the engine sent a reply that cannot be read"))?;
            if reply.id != id && reply.id != 0 {
                continue;
            }
            match reply.body {
                ReplyBody::Results {
                    complete: false, ..
                } => {}
                ReplyBody::Error { message, .. } => bail!("{message}"),
                other => return Ok(other),
            }
        }
    }
}

fn is_not_running(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{ConnectionRefused, NotFound};
    matches!(e.kind(), NotFound | ConnectionRefused)
}
