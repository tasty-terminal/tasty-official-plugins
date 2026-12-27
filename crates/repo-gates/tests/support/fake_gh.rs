//! A fake gh for the release tests. It answers each call from a table of exact argument
//! lists, and records `release edit` with the notes file it was given. A call the table
//! does not hold prints "fake gh: no reply" and fails, so a test also pins which reads a
//! script makes. The script runs under bash 3.2, as the macOS CI runner has it.

use std::path::{Path, PathBuf};
use std::process::Command;

const SCRIPT: &str = r#"#!/usr/bin/env bash
d="$FAKE_GH_DIR"
printf '%s\n' "$*" >>"$d/calls.log"
if [[ "$1 ${2:-}" == "release edit" ]]; then
  prev=""
  for a in "$@"; do
    [[ "$prev" == --notes-file ]] && cp "$a" "$d/edited-notes.md"
    prev=$a
  done
  exit 0
fi
for r in "$d"/replies/*; do
  [[ "$(cat "$r/args")" == "$*" ]] || continue
  cat "$r/out"
  cat "$r/err" >&2
  exit "$(cat "$r/code")"
done
echo "fake gh: no reply for: $*" >&2
exit 97
"#;

/// One answer of the fake gh.
#[derive(Clone)]
pub struct Reply {
    pub out: String,
    pub err: String,
    pub code: i32,
}

pub fn ok(out: impl Into<String>) -> Reply {
    Reply {
        out: out.into(),
        err: String::new(),
        code: 0,
    }
}

pub fn not_found() -> Reply {
    Reply {
        out: String::new(),
        err: "gh: Not Found (HTTP 404)\n".into(),
        code: 1,
    }
}

pub fn server_error() -> Reply {
    Reply {
        out: String::new(),
        err: "gh: HTTP 502: Bad Gateway\n".into(),
        code: 1,
    }
}

/// A table row: the reply to every call with exactly `args`. The first row that matches
/// answers.
pub struct Entry {
    pub args: String,
    pub reply: Reply,
}

pub fn entry(args: impl Into<String>, reply: Reply) -> Entry {
    Entry {
        args: args.into(),
        reply,
    }
}

pub struct Fake {
    dir: tempfile::TempDir,
}

impl Fake {
    pub fn new(entries: &[Entry]) -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let d = dir.path();
        super::write_executable(&d.join("bin/gh"), SCRIPT).expect("write fake gh");
        for (i, e) in entries.iter().enumerate() {
            // Zero-padded so the shell glob keeps the table order.
            let r = d.join("replies").join(format!("{i:04}"));
            std::fs::create_dir_all(&r).expect("reply dir");
            std::fs::write(r.join("args"), &e.args).expect("args");
            std::fs::write(r.join("out"), &e.reply.out).expect("out");
            std::fs::write(r.join("err"), &e.reply.err).expect("err");
            std::fs::write(r.join("code"), e.reply.code.to_string()).expect("code");
        }
        Self { dir }
    }

    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    fn bin(&self) -> PathBuf {
        self.dir.path().join("bin")
    }

    /// Puts the fake first on PATH. The real gh, if it were ever reached, has no account
    /// to act with.
    pub fn apply<'a>(&self, cmd: &'a mut Command) -> &'a mut Command {
        let path = format!(
            "{}:{}",
            self.bin().display(),
            std::env::var("PATH").unwrap_or_default()
        );
        cmd.env("PATH", path)
            .env("FAKE_GH_DIR", self.dir.path())
            .env("GH_TOKEN", "fake")
            .env("GH_CONFIG_DIR", self.dir.path().join("gh-config"))
            .env_remove("GITHUB_ACTIONS")
    }

    pub fn calls(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("calls.log")).unwrap_or_default()
    }

    pub fn edits(&self) -> Vec<String> {
        self.calls()
            .lines()
            .filter(|l| l.starts_with("release edit"))
            .map(String::from)
            .collect()
    }

    pub fn edited_notes(&self) -> Option<String> {
        std::fs::read_to_string(self.dir.path().join("edited-notes.md")).ok()
    }
}
