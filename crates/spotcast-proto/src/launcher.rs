//! Messages for the launcher window, on its own socket. They use the same JSON lines
//! as the engine's messages.

use serde::{Deserialize, Serialize};

/// The longest request line, without its newline. These messages are tiny.
pub const MAX_LAUNCHER_REQUEST_BYTES: usize = 1024;

/// What a client asks the launcher to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LauncherRequest {
    /// Show the window if it is hidden, hide it if it is shown.
    Toggle,
    Show,
    Hide,
    /// End the launcher.
    Quit,
}

/// The launcher's answer to one request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LauncherReply {
    /// The request was done. `visible` says whether the window is shown now.
    Done {
        visible: bool,
    },
    Error {
        message: String,
    },
}

/// Reads one request line.
pub fn parse_launcher_request(line: &[u8]) -> Result<LauncherRequest, serde_json::Error> {
    serde_json::from_slice(line)
}

/// Reads one reply line.
pub fn parse_launcher_reply(line: &[u8]) -> Result<LauncherReply, serde_json::Error> {
    serde_json::from_slice(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode_line;

    #[test]
    fn requests_round_trip_as_lines() {
        for request in [
            LauncherRequest::Toggle,
            LauncherRequest::Show,
            LauncherRequest::Hide,
            LauncherRequest::Quit,
        ] {
            let line = encode_line(&request);
            assert!(line.ends_with(b"\n"));
            assert_eq!(parse_launcher_request(&line).unwrap(), request);
        }
        assert_eq!(
            encode_line(&LauncherRequest::Toggle),
            b"{\"type\":\"toggle\"}\n"
        );
    }

    #[test]
    fn replies_round_trip_as_lines() {
        let done = LauncherReply::Done { visible: true };
        assert_eq!(
            encode_line(&done),
            b"{\"type\":\"done\",\"visible\":true}\n"
        );
        assert_eq!(parse_launcher_reply(&encode_line(&done)).unwrap(), done);
        let error = LauncherReply::Error {
            message: "no".into(),
        };
        assert_eq!(parse_launcher_reply(&encode_line(&error)).unwrap(), error);
    }

    #[test]
    fn junk_is_an_error() {
        assert!(parse_launcher_request(b"nonsense").is_err());
        assert!(parse_launcher_request(b"{\"type\":\"explode\"}").is_err());
        assert!(parse_launcher_request(b"").is_err());
    }
}
