//! Shared by the unit tests and `tests/install_entry.rs`, which includes this file by path.

use std::path::Path;

/// Writes an executable file. Use this, not `fs::write` and a chmod, for a file that the test
/// runs by its path.
///
/// A child process writes the file. If this process had it open for writing, a child that
/// another test thread starts at that moment would hold a copy of the descriptor until its
/// own exec, and running the file in that time fails with ETXTBSY ("Text file busy").
pub(crate) fn write_executable(path: &Path, body: impl AsRef<[u8]>) -> std::io::Result<()> {
    use std::io::{Error, Write};
    use std::process::{Command, Stdio};
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut child = Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()?;
    // The temporary drops the pipe, so that cat sees the end of the body.
    let sent = child
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(body.as_ref());
    let status = child.wait()?;
    if !status.success() {
        return Err(Error::other(format!("write {}: {status}", path.display())));
    }
    sent
}
