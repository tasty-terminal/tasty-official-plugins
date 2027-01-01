//! Helpers shared by the gate tests. Each test binary uses a different subset.

// Each test file compiles this module on its own and uses only part of it.
#![allow(dead_code)]

pub mod fake_gh;
#[cfg(unix)]
pub mod gate_env;
pub mod git_env;

use std::path::{Path, PathBuf};

/// A file of this repository, by its path from the repository root.
pub fn repo_file(rel: &str) -> String {
    repo_root().join(rel).to_string_lossy().into_owned()
}

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crate sits two levels below the repository root")
        .to_path_buf()
}

/// Writes an executable file. Use this, not `fs::write` and a chmod, for a file that the test
/// runs by its path.
///
/// A child process writes the file. If this process had it open for writing, a child that
/// another test thread starts at that moment would hold a copy of the descriptor until its
/// own exec, and running the file in that time fails with ETXTBSY ("Text file busy").
pub fn write_executable(path: &Path, body: impl AsRef<[u8]>) -> std::io::Result<()> {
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
