//! Shared by the tests of several crates, included with `#[path]`.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Writes a program for a test to run. A child process writes the file, so this process never
/// has it open for writing. When it does, a program that another test starts at that moment
/// inherits the open file until it has started, and running the script then fails with "text
/// file busy".
pub(crate) fn write_program(path: &Path, text: &str) {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success(), "{}", path.display());
}
