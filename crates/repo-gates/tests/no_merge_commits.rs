//! The hooks refuse every merge commit and let fast-forward merges pass.
//! tests/fixtures/no-merge-commits.sh checks this with real `git merge` runs, with the hooks
//! installed in a throwaway repository. The rule: docs/branching.md#no-merge-commits
//!
//! Ported from tasty crates/tasty-doc-guards/tests/githooks_are_pinned.rs
//! (hooks_refuse_every_merge_commit).

#![cfg(unix)]

mod support;

#[test]
fn hooks_refuse_every_merge_commit() {
    let scratch = tempfile::tempdir().expect("temp dir");
    let output = support::git_env::command("bash")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/no-merge-commits.sh"
        ))
        .arg(support::repo_root())
        .arg(scratch.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("run the throwaway merge repository fixture");
    assert!(
        output.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
