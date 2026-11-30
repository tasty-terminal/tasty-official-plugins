//! The epaint_patch_tree value of scripts/release-meta.sh comes from scripts/lib/epaint-row.sh:
//! the epaint row of tasty read from a commit of the tasty checkout, never from its work
//! tree, and tied to the locked epaint. These tests make a throwaway tasty checkout whose
//! commit holds crates/tasty-doc-guards/src/epaint_fork.rs, and run the functions of the
//! library on it; release_meta_epaint_value is the step release-meta.sh runs.

#![cfg(unix)]

mod support;

use std::fs;
use std::path::Path;

use support::git_env;

const SHA: &str = "68b3f02d85de99ac7a87e605566370c7653c3f78";
const OTHER_SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const TREE_ONE: &str = "37251c43b1d13d12fb6d4c81f3589ace67a0ac12";
const TREE_TWO: &str = "1111111111111111111111111111111111111111";
const ROW_FILE: &str = "crates/tasty-doc-guards/src/epaint_fork.rs";

fn write(dir: &Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    fs::create_dir_all(p.parent().expect("parent")).expect("create dir");
    fs::write(&p, body).unwrap_or_else(|e| panic!("write {rel}: {e}"));
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_env::command("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("run git {args:?}: {e}"));
    assert!(
        out.status.success(),
        "git {args:?} failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .expect("git prints UTF-8")
        .trim()
        .to_string()
}

/// A repository with the hooks and signing of the person running the tests turned off.
fn init_repo(d: &Path) {
    git(d, &["init", "--quiet"]);
    git(d, &["config", "user.email", "fixture@example.invalid"]);
    git(d, &["config", "user.name", "fixture"]);
    git(d, &["config", "core.hooksPath", "/dev/null"]);
    git(d, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(d: &Path, msg: &str) -> String {
    git(d, &["add", "-A"]);
    git(d, &["commit", "--quiet", "-m", msg]);
    git(d, &["rev-parse", "HEAD"])
}

fn row_file(tree: &str) -> String {
    format!(
        "pub const FORK_URL: &str = \"https://github.com/zilhak/egui.git\";\n\n\
         pub const ACTIVE: ForkRow = ForkRow {{\n    version: \"0.31.1\",\n    \
         source: \"git+https://github.com/zilhak/egui.git?rev={SHA}#{SHA}\",\n    \
         vendor_tree: \"{tree}\",\n    markers: 7,\n}};\n"
    )
}

fn lock(sha: &str) -> String {
    format!(
        "[[package]]\nname = \"epaint\"\nversion = \"0.31.1\"\n\
         source = \"git+https://github.com/tasty-terminal/egui-fix?rev={sha}#{sha}\"\n"
    )
}

/// The exit code, stdout and stderr of a function of scripts/lib/epaint-row.sh.
fn lib(function: &str, args: &[&str]) -> (i32, String, String) {
    let out = git_env::command("bash")
        .args(["-c", &format!("source \"$0\" && {function} \"$@\"")])
        .arg(support::repo_file("scripts/lib/epaint-row.sh"))
        .args(args)
        .output()
        .expect("run bash");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).trim_end().to_string(),
        String::from_utf8_lossy(&out.stderr).trim_end().to_string(),
    )
}

struct Checkout {
    _tmp: tempfile::TempDir,
    repo: std::path::PathBuf,
    lock: std::path::PathBuf,
    bad_lock: std::path::PathBuf,
}

impl Checkout {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("temp dir");
        let repo = tmp.path().join("tasty");
        fs::create_dir_all(&repo).expect("checkout dir");
        init_repo(&repo);
        write(&repo, ROW_FILE, &row_file(TREE_ONE));
        commit_all(&repo, "the epaint row");
        let lock_path = tmp.path().join("Cargo.lock");
        fs::write(&lock_path, lock(SHA)).expect("write the lock");
        let bad_lock = tmp.path().join("Cargo.lock.other");
        fs::write(&bad_lock, lock(OTHER_SHA)).expect("write the other lock");
        Self {
            _tmp: tmp,
            repo,
            lock: lock_path,
            bad_lock,
        }
    }

    fn tree(&self, rev: &str, lock: &Path) -> String {
        let (code, out, err) = lib(
            "release_epaint_patch_tree",
            &[
                &self.repo.display().to_string(),
                rev,
                &lock.display().to_string(),
            ],
        );
        assert_eq!(code, 0, "{err}");
        out
    }
}

#[test]
fn the_row_is_read_from_the_commit() {
    let c = Checkout::new();
    let head = git(&c.repo, &["rev-parse", "HEAD"]);
    assert_eq!(c.tree(&head, &c.lock), format!("tree\t{TREE_ONE}"));

    // The work tree changes, the commit does not: the value stays that of the commit.
    write(&c.repo, ROW_FILE, &row_file(TREE_TWO));
    assert_eq!(c.tree(&head, &c.lock), format!("tree\t{TREE_ONE}"));

    // A commit without the row file.
    fs::remove_file(c.repo.join(ROW_FILE)).expect("remove the row file");
    let gone = commit_all(&c.repo, "no epaint row");
    assert_eq!(
        c.tree(&gone, &c.lock),
        format!(
            "bad\tcannot read crates/tasty-doc-guards/src/epaint_fork.rs at {} in {}",
            &gone[..8],
            c.repo.display()
        )
    );

    // A lock at another commit than the row.
    let got = c.tree(&head, &c.bad_lock);
    assert!(got.starts_with("bad\t"), "{got}");
    assert!(got.contains(OTHER_SHA), "{got}");
}

#[test]
fn release_meta_stops_on_a_row_it_cannot_tie() {
    let c = Checkout::new();
    let head = git(&c.repo, &["rev-parse", "HEAD"]);
    let repo = c.repo.display().to_string();

    let (code, out, err) = lib(
        "release_meta_epaint_value",
        &[&repo, &head, &c.lock.display().to_string()],
    );
    assert_eq!((code, out.as_str(), err.as_str()), (0, TREE_ONE, ""));

    let (code, out, err) = lib(
        "release_meta_epaint_value",
        &[&repo, &head, &c.bad_lock.display().to_string()],
    );
    assert_eq!(code, 1, "{out}\n{err}");
    assert_eq!(out, "");
    assert!(
        err.starts_with(&format!(
            "error: the locked epaint does not match the epaint row of tasty at {head}: "
        )),
        "{err}"
    );
}
