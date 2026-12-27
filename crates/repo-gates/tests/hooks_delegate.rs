//! Delegated hook checks: the checker side (scripts/hook-remote.sh), the helper that reads
//! the setting and judges a result (scripts/lib/hook-delegate.sh), and the judge install for
//! another checkout (scripts/install-judge.sh --for). The contract is in docs/branching.md.
//! cargo, the version check and the judge are stand-ins; git and bash are real. Unix only.

#![cfg(unix)]

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use support::{git_env, repo_file, write_executable};

const NONCE: &str = "0123456789abcdef0123456789abcdef";

/// git in `dir` with a fixed identity and no user or system config.
fn git_cmd(dir: &Path) -> Command {
    let mut cmd = git_env::command("git");
    cmd.current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid");
    cmd
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_cmd(dir).args(args).output().expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} in {}:\n{}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(dir: &Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    fs::create_dir_all(p.parent().expect("parent")).expect("create dir");
    fs::write(&p, body).unwrap_or_else(|e| panic!("write {rel}: {e}"));
}

fn copy_from_repo(dir: &Path, rel: &str) {
    let p = dir.join(rel);
    fs::create_dir_all(p.parent().expect("parent")).expect("create dir");
    fs::copy(repo_file(rel), &p).unwrap_or_else(|e| panic!("copy {rel}: {e}"));
}

/// Exit code and stdout+stderr of a run.
struct Run {
    code: i32,
    output: String,
}

impl std::fmt::Debug for Run {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "rc={} output:\n{}", self.code, self.output)
    }
}

fn run(cmd: &mut Command) -> Run {
    let out = cmd.output().expect("run");
    Run {
        code: out.status.code().unwrap_or(-1),
        output: format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    }
}

fn read_or_empty(p: &Path) -> String {
    fs::read_to_string(p).unwrap_or_default()
}

/// Stand-ins shared by the tests: a cargo that records its calls and exits `$STUB_FMT_RC`,
/// and a judge whose n-th `--check-fresh` exits the n-th word of `$STUB_FRESH` (the last
/// word after that, 3 when unset).
struct Stubs {
    dir: tempfile::TempDir,
}

impl Stubs {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("stub dir");
        write_executable(
            &dir.path().join("bin/cargo"),
            "#!/bin/sh\nprintf 'cargo %s\\n' \"$*\" >> \"${CARGO_CALLS:-/dev/null}\"\nexit \"${STUB_FMT_RC:-0}\"\n",
        )
        .expect("stub cargo");
        write_executable(
            &dir.path().join("judge/strip-cfg-test"),
            r#"#!/usr/bin/env bash
if [ "${1:-}" = --check-fresh ]; then
    n=$(( $(cat "$STUB_FRESH_COUNT" 2>/dev/null || echo 0) + 1 ))
    echo "$n" > "$STUB_FRESH_COUNT"
    set -- ${STUB_FRESH:-3}
    rc=3
    i=0
    for w in "$@"; do i=$((i + 1)); rc=$w; [ "$i" -lt "$n" ] || break; done
    exit "$rc"
fi
exit 0
"#,
        )
        .expect("stub judge");
        Stubs { dir }
    }

    fn bin(&self) -> PathBuf {
        self.dir.path().join("bin")
    }

    fn judge(&self) -> PathBuf {
        self.dir.path().join("judge/strip-cfg-test")
    }

    fn path_env(&self) -> String {
        format!(
            "{}:{}",
            self.bin().display(),
            std::env::var("PATH").unwrap_or_default()
        )
    }

    fn cargo_calls(&self) -> PathBuf {
        self.dir.path().join("cargo.calls")
    }

    fn gate_calls(&self) -> PathBuf {
        self.dir.path().join("gate.calls")
    }

    fn fresh_count(&self) -> PathBuf {
        self.dir.path().join("fresh.count")
    }

    /// Forgets the recorded calls.
    fn reset(&self) {
        for p in [self.cargo_calls(), self.gate_calls(), self.fresh_count()] {
            let _ = fs::remove_file(p);
        }
    }

    /// Sets the stand-in environment on `cmd`.
    fn apply(&self, cmd: &mut Command) {
        cmd.env("PATH", self.path_env())
            .env("CARGO_CALLS", self.cargo_calls())
            .env("GATE_CALLS", self.gate_calls())
            .env("STUB_FRESH_COUNT", self.fresh_count())
            .env("TASTY_STRIP_CFG_TEST_BIN", self.judge())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
    }
}

/// A stand-in for scripts/check-plugin-version-bump.sh. It records its arguments, looks
/// for the judge the way the real check does, and exits `$STUB_GATE_RC`.
const STUB_GATE: &str = r#"#!/usr/bin/env bash
printf 'gate %s\n' "$*" >> "${GATE_CALLS:-/dev/null}"
. "$(cd "$(dirname "$0")" && pwd)/lib/judge-bin.sh"
resolve_judge strip-cfg-test TASTY_STRIP_CFG_TEST_BIN "$(git rev-parse --show-toplevel)"
exit "${STUB_GATE_RC:-0}"
"#;

/// Writes the checker files every fixture commits: the real scripts/hook-remote.sh and
/// judge lookup, and the stand-in version check.
fn write_checker_files(dir: &Path) {
    write(dir, ".gitattributes", "* text=auto eol=lf\n");
    copy_from_repo(dir, "scripts/hook-remote.sh");
    copy_from_repo(dir, "scripts/lib/judge-bin.sh");
    copy_from_repo(dir, "scripts/lib/judge-cache.sh");
    write_executable(&dir.join("scripts/check-plugin-version-bump.sh"), STUB_GATE)
        .expect("stub gate");
    write(dir, "src/lib.rs", "pub fn f() {}\n");
}

/// Copies scripts/ of `commit` into `dest/scripts` byte for byte, as a delegate does.
fn extract_checker(repo: &Path, commit: &str, dest: &Path) {
    let list = git(repo, &["ls-tree", "-r", commit, "--", "scripts/"]);
    for line in list.lines() {
        let (meta, path) = line.split_once('\t').expect("ls-tree line");
        let fields: Vec<&str> = meta.split(' ').collect();
        let out = git_cmd(repo)
            .args(["cat-file", "blob", fields[2]])
            .output()
            .expect("cat-file");
        assert!(out.status.success());
        let p = dest.join(path);
        fs::create_dir_all(p.parent().expect("parent")).expect("dir");
        if fields[0] == "100755" {
            write_executable(&p, &out.stdout).expect("write");
        } else {
            fs::write(&p, &out.stdout).expect("write");
        }
    }
}

/// A target checkout as a delegate leaves it: a detached HEAD at the target commit, the
/// checker copied next to it, and a base commit for the version check.
struct Target {
    tmp: tempfile::TempDir,
    stubs: Stubs,
    base: String,
    target: String,
    tree: String,
}

impl Target {
    fn new() -> Self {
        Self::with(|_| {})
    }

    /// `edit` changes the work tree before the target commit.
    fn with(edit: impl FnOnce(&Path)) -> Self {
        let tmp = tempfile::tempdir().expect("temp dir");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).expect("repo dir");
        git(&repo, &["init", "-q", "-b", "work"]);
        write_checker_files(&repo);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        write(&repo, "src/lib.rs", "pub fn f() {}\npub fn g() {}\n");
        edit(&repo);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "target"]);
        let target = git(&repo, &["rev-parse", "HEAD"]);
        let tree = git(&repo, &["rev-parse", "HEAD^{tree}"]);
        git(&repo, &["checkout", "-q", "--detach", &target]);
        git(&repo, &["branch", "-q", "-D", "work"]);
        let t = Target {
            tmp,
            stubs: Stubs::new(),
            base,
            target,
            tree,
        };
        extract_checker(&t.repo(), &t.target, &t.checker());
        t
    }

    fn repo(&self) -> PathBuf {
        self.tmp.path().join("repo")
    }

    fn checker(&self) -> PathBuf {
        self.tmp.path().join("checker")
    }

    fn result(&self) -> PathBuf {
        self.tmp.path().join("result")
    }

    /// The pre-commit arguments of a request for fmt and the version check.
    fn pre_commit_args(&self) -> Vec<String> {
        [
            "pre-commit",
            NONCE,
            &self.target,
            &self.tree,
            "1",
            &self.base,
            "-",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }

    fn remote(&self, args: &[String]) -> Command {
        self.remote_from(&self.checker(), args)
    }

    /// hook-remote.sh of the checker copy in `checker`.
    fn remote_from(&self, checker: &Path, args: &[String]) -> Command {
        let mut cmd = git_env::command("bash");
        cmd.arg(checker.join("scripts/hook-remote.sh"))
            .arg("--result")
            .arg(self.result())
            .arg("--checker")
            .arg(&self.target)
            .args(args)
            .current_dir(self.repo());
        self.stubs.apply(&mut cmd);
        cmd
    }

    fn run_remote(&self, args: &[String]) -> Run {
        run(&mut self.remote(args))
    }

    fn checks_ran(&self) -> String {
        format!(
            "{}{}",
            read_or_empty(&self.stubs.cargo_calls()),
            read_or_empty(&self.stubs.gate_calls())
        )
    }

    /// Asserts a refused run: the exit code, no check, and no result file.
    fn assert_refused(&self, r: &Run, code: i32) {
        assert_eq!(r.code, code, "{r:?}");
        assert_eq!(self.checks_ran(), "", "checks ran: {r:?}");
        assert!(!self.result().exists(), "a result was written: {r:?}");
    }
}

#[test]
fn hook_remote_runs_the_requested_checks_and_writes_one_result() {
    let t = Target::new();
    let r = t.run_remote(&t.pre_commit_args());
    assert_eq!(r.code, 0, "{r:?}");
    let result = read_or_empty(&t.result());
    assert_eq!(
        result,
        format!(
            "HOOK_RESULT v1 {NONCE}\nREQ hook=pre-commit target={} tree={} checker={} base={} before=- after=- release=-\nCHECK A.2 rc=0\nCHECK P.1 rc=0\nEND {NONCE}\n",
            t.target, t.tree, t.target, t.base
        )
    );
    assert_eq!(
        read_or_empty(&t.stubs.cargo_calls()),
        "cargo fmt --all --check\n"
    );
    assert_eq!(
        read_or_empty(&t.stubs.gate_calls()),
        format!("gate --staged --base {}\n", t.base)
    );
}

#[test]
fn hook_remote_reports_a_refused_check_only_in_its_check_line() {
    let t = Target::new();
    let r = run(t
        .remote(&t.pre_commit_args())
        .env("STUB_FMT_RC", "1")
        .env("STUB_GATE_RC", "2"));
    assert_eq!(r.code, 0, "{r:?}");
    let result = read_or_empty(&t.result());
    assert!(
        result.contains("\nCHECK A.2 rc=1\nCHECK P.1 rc=2\n"),
        "{result}"
    );
}

#[test]
fn hook_remote_runs_the_range_check_for_pre_push() {
    let t = Target::new();
    let args: Vec<String> = [
        "pre-push", NONCE, &t.target, &t.tree, &t.base, &t.target, "-",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let r = t.run_remote(&args);
    assert_eq!(r.code, 0, "{r:?}");
    let result = read_or_empty(&t.result());
    assert!(
        result.contains(&format!(
            "REQ hook=pre-push target={} tree={} checker={} base=- before={} after={} release=-\nCHECK B.9 rc=0\nEND"
            , t.target, t.tree, t.target, t.base, t.target
        )),
        "{result}"
    );
    assert_eq!(
        read_or_empty(&t.stubs.gate_calls()),
        format!("gate --range {} {}\n", t.base, t.target)
    );
}

/// H14 (a): HEAD is not the requested target.
#[test]
fn hook_remote_refuses_another_target() {
    let t = Target::new();
    let mut args = t.pre_commit_args();
    args[2] = t.base.clone();
    let r = t.run_remote(&args);
    t.assert_refused(&r, 97);
    assert!(r.output.contains("HEAD is"), "{r:?}");
}

/// H14 (b): a git status that fails is not a clean tree.
#[test]
fn hook_remote_refuses_when_git_status_fails() {
    let t = Target::new();
    let real = std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .map(|d| Path::new(d).join("git"))
        .find(|p| p.is_file())
        .expect("git on PATH");
    let wrap = tempfile::tempdir().expect("wrapper dir");
    write_executable(
        &wrap.path().join("git"),
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = status ] && exit 128; done\nexec \"{}\" \"$@\"\n",
            real.display()
        ),
    )
    .expect("git wrapper");
    let r = run(t.remote(&t.pre_commit_args()).env(
        "PATH",
        format!("{}:{}", wrap.path().display(), t.stubs.path_env()),
    ));
    t.assert_refused(&r, 97);
    assert!(r.output.contains("git status failed"), "{r:?}");
}

/// H14 (c): a change hidden with assume-unchanged.
#[test]
fn hook_remote_refuses_a_change_hidden_from_the_index() {
    let t = Target::new();
    write(&t.repo(), "src/lib.rs", "hidden\n");
    git(
        &t.repo(),
        &["update-index", "--assume-unchanged", "src/lib.rs"],
    );
    let r = t.run_remote(&t.pre_commit_args());
    t.assert_refused(&r, 97);
    assert!(r.output.contains("assume-unchanged"), "{r:?}");
}

/// H14 (d): an ignored file in the work tree.
#[test]
fn hook_remote_refuses_an_ignored_file() {
    let t = Target::with(|d| write(d, ".gitignore", "*.log\n"));
    write(&t.repo(), "build.log", "left over\n");
    let r = t.run_remote(&t.pre_commit_args());
    t.assert_refused(&r, 97);
    assert!(r.output.contains("build.log"), "{r:?}");
}

/// H14 (e): the release baseline is not the requested one.
#[test]
fn hook_remote_refuses_another_release_baseline() {
    let t = Target::new();
    git(
        &t.repo(),
        &["update-ref", "refs/remotes/origin/main", &t.base],
    );
    let r = t.run_remote(&t.pre_commit_args());
    t.assert_refused(&r, 97);
    assert!(r.output.contains("origin/main is"), "{r:?}");

    // The same baseline passes.
    let mut args = t.pre_commit_args();
    args[6] = t.base.clone();
    let r = t.run_remote(&args);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(read_or_empty(&t.result()).contains(&format!("release={}\n", t.base)));
}

#[test]
fn hook_remote_refuses_a_main_branch_without_a_requested_baseline() {
    let t = Target::new();
    git(&t.repo(), &["update-ref", "refs/heads/main", &t.base]);
    let r = t.run_remote(&t.pre_commit_args());
    t.assert_refused(&r, 97);
    assert!(r.output.contains("main branch"), "{r:?}");
}

/// H14 (f): a version check without a usable judge.
#[test]
fn hook_remote_refuses_a_version_check_without_a_fresh_judge() {
    let t = Target::new();
    let r = run(t
        .remote(&t.pre_commit_args())
        .env("TASTY_STRIP_CFG_TEST_BIN", t.tmp.path().join("no-judge")));
    t.assert_refused(&r, 89);

    let r = run(t.remote(&t.pre_commit_args()).env("STUB_FRESH", "1"));
    t.assert_refused(&r, 89);
    assert!(
        r.output.contains("not built from the current source"),
        "{r:?}"
    );

    // A fmt-only request needs no judge.
    let mut args = t.pre_commit_args();
    args[5] = "-".to_string();
    let r = run(t
        .remote(&args)
        .env("TASTY_STRIP_CFG_TEST_BIN", t.tmp.path().join("no-judge")));
    assert_eq!(r.code, 0, "{r:?}");
    assert!(!read_or_empty(&t.result()).contains("P.1"));
}

/// H14 (f), the judge passes the readiness check but the version check finds it stale.
#[test]
fn hook_remote_fails_when_the_judge_drops_out_of_the_version_check() {
    let t = Target::new();
    let r = run(t.remote(&t.pre_commit_args()).env("STUB_FRESH", "3 1"));
    assert_eq!(r.code, 89, "{r:?}");
    assert!(r.output.contains("stale or broken"), "{r:?}");
    assert!(!t.result().exists(), "{r:?}");
    // The check ran and would have passed without the judge.
    assert!(read_or_empty(&t.stubs.gate_calls()).contains("gate --staged"));

    // Control: a judge that stays fresh.
    let r = run(t.remote(&t.pre_commit_args()).env("STUB_FRESH", "3 3"));
    assert_eq!(r.code, 0, "{r:?}");
}

/// A global attributes file of the machine converts the checked-out file; the checker reads
/// only the target's own attributes, so the file is not its blob.
#[test]
fn hook_remote_refuses_a_file_converted_by_attributes_outside_the_target() {
    let t = Target::with(|d| write(d, "sample.txt", "version $Id$\n"));
    let xdg = t.tmp.path().join("xdg");
    write(&xdg, "git/attributes", "sample.txt ident\n");
    fs::remove_file(t.repo().join("sample.txt")).expect("remove");
    let out = git_cmd(&t.repo())
        .args(["checkout", "--", "sample.txt"])
        .env("XDG_CONFIG_HOME", &xdg)
        .output()
        .expect("checkout");
    assert!(out.status.success());
    let body = fs::read_to_string(t.repo().join("sample.txt")).expect("read");
    assert!(body.starts_with("version $Id: "), "not expanded: {body}");
    // Git itself, with the same outside attributes, sees a clean tree.
    let out = git_cmd(&t.repo())
        .args([
            "status",
            "--porcelain",
            "--ignored",
            "--untracked-files=all",
        ])
        .env("XDG_CONFIG_HOME", &xdg)
        .output()
        .expect("status");
    assert!(out.status.success() && out.stdout.is_empty());

    let r = run(t.remote(&t.pre_commit_args()).env("XDG_CONFIG_HOME", &xdg));
    t.assert_refused(&r, 97);
    // The outside attributes are not read at all: the file is refused for its content (which of
    // the content checks sees it first depends on the timestamps git compares), not by the check
    // of the attributes, which would only see them if the isolation were gone.
    assert!(!r.output.contains("beyond text and eol"), "{r:?}");
}

/// The target's own attributes may only set text and eol.
#[test]
fn hook_remote_refuses_tracked_attributes_beyond_text_and_eol() {
    for attr in ["ident", "filter=x", "working-tree-encoding=ISO-8859-1"] {
        let t = Target::with(|d| {
            write(d, "sample.txt", "version $Id$\n");
            write(
                d,
                ".gitattributes",
                &format!("* text=auto eol=lf\nsample.txt {attr}\n"),
            );
        });
        let r = t.run_remote(&t.pre_commit_args());
        t.assert_refused(&r, 97);
        assert!(r.output.contains("beyond text and eol"), "{attr}: {r:?}");
    }
}

#[test]
fn hook_remote_refuses_settings_that_convert_files() {
    for (key, value) in [("core.autocrlf", "true"), ("filter.x.clean", "cat")] {
        let t = Target::new();
        git(&t.repo(), &["config", "--local", key, value]);
        let r = t.run_remote(&t.pre_commit_args());
        t.assert_refused(&r, 97);
        assert!(r.output.contains("change file content"), "{key}: {r:?}");
    }
    let t = Target::new();
    write(&t.repo(), ".git/info/attributes", "* ident\n");
    let r = t.run_remote(&t.pre_commit_args());
    t.assert_refused(&r, 97);
}

/// The checker copy must be the checker commit's scripts/ byte for byte. git archive applies
/// export-subst and export-ignore, so its copy is refused; a raw copy passes.
#[test]
fn hook_remote_refuses_a_checker_copy_that_git_archive_converted() {
    let t = Target::with(|d| {
        write(
            d,
            ".gitattributes",
            "* text=auto eol=lf\nscripts/lib/note.txt export-subst\nscripts/lib/gone.txt export-ignore\n",
        );
        write(d, "scripts/lib/note.txt", "commit $Format:%H$\n");
        write(d, "scripts/lib/gone.txt", "kept in the commit\n");
    });
    // The raw copy made by Target passes.
    let r = t.run_remote(&t.pre_commit_args());
    assert_eq!(r.code, 0, "{r:?}");
    fs::remove_file(t.result()).expect("remove result");
    t.stubs.reset();

    let archived = t.tmp.path().join("archived");
    fs::create_dir_all(&archived).expect("dir");
    let out = Command::new("sh")
        .arg("-c")
        .arg(format!(
            "git -C '{}' archive {} scripts | tar -x -C '{}'",
            t.repo().display(),
            t.target,
            archived.display()
        ))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("archive");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!archived.join("scripts/lib/gone.txt").exists());
    let r = run(&mut t.remote_from(&archived, &t.pre_commit_args()));
    t.assert_refused(&r, 97);
    assert!(r.output.contains("checker"), "{r:?}");
}

#[test]
fn hook_remote_refuses_a_changed_or_extra_checker_file() {
    let t = Target::new();
    write(&t.checker(), "scripts/extra.sh", "echo extra\n");
    let r = t.run_remote(&t.pre_commit_args());
    t.assert_refused(&r, 97);
    fs::remove_file(t.checker().join("scripts/extra.sh")).expect("remove");

    let p = t.checker().join("scripts/lib/judge-cache.sh");
    let mut body = fs::read_to_string(&p).expect("read");
    body.push_str("# changed\n");
    fs::write(&p, body).expect("write");
    let r = t.run_remote(&t.pre_commit_args());
    t.assert_refused(&r, 97);
}

#[test]
fn hook_remote_rejects_wrong_arguments() {
    let t = Target::new();
    for (i, bad) in [(1, "short"), (4, "2"), (5, "HEAD")] {
        let mut args = t.pre_commit_args();
        args[i] = bad.to_string();
        let r = t.run_remote(&args);
        t.assert_refused(&r, 2);
    }
}

/// The result goes only to a regular file or a new path: a directory or a link there is
/// refused before any check, and the run reports no CHECK line.
#[test]
fn hook_remote_writes_the_result_only_to_a_regular_file() {
    let t = Target::new();
    fs::create_dir(t.result()).expect("result dir");
    let r = t.run_remote(&t.pre_commit_args());
    assert_eq!(r.code, 98, "{r:?}");
    assert!(!r.output.contains("CHECK"), "{r:?}");
    assert_eq!(t.checks_ran(), "", "checks ran: {r:?}");
    assert_eq!(
        fs::read_dir(t.result()).expect("result dir").count(),
        0,
        "{r:?}"
    );
    fs::remove_dir(t.result()).expect("remove result dir");

    let file = t.tmp.path().join("elsewhere");
    fs::write(&file, "old\n").expect("file");
    std::os::unix::fs::symlink(&file, t.result()).expect("link");
    let r = t.run_remote(&t.pre_commit_args());
    assert_eq!(r.code, 98, "{r:?}");
    assert_eq!(t.checks_ran(), "", "checks ran: {r:?}");
    assert_eq!(read_or_empty(&file), "old\n");
    fs::remove_file(t.result()).expect("remove link");

    // An existing regular file is replaced.
    fs::write(t.result(), "old\n").expect("old result");
    let r = t.run_remote(&t.pre_commit_args());
    assert_eq!(r.code, 0, "{r:?}");
    assert!(
        read_or_empty(&t.result()).starts_with(&format!("HOOK_RESULT v1 {NONCE}\n")),
        "{r:?}"
    );
}

// ---------------------------------------------------------------------------------------
// hook_delegate_result (H19) and the failure order.

/// Runs hook_delegate_result on `body` for a pre-commit request with fmt and P.1, after a
/// delegate that exited `rc`. Prints the check exit codes on success.
fn judge_result(body: Option<&str>, rc: i32, release: &str) -> Run {
    let tmp = tempfile::tempdir().expect("temp dir");
    let result = tmp.path().join("r.result");
    let log = tmp.path().join("r.log");
    fs::write(&log, "delegate log line\n").expect("log");
    if let Some(b) = body {
        fs::write(&result, b).expect("result");
    }
    run(git_env::command("bash")
        .arg("-c")
        .arg(
            r#". "$1"
HD_HOOK=pre-commit HD_TARGET=$T HD_TREE=$TR HD_CHECKER=$C HD_BASE=$B HD_BEFORE=- HD_AFTER=- HD_RELEASE=$R HD_FMT=1
HD_NONCE=$N HD_RESULT=$2 HD_LOG=$3 HD_RC=$4
rc=0; hook_delegate_result || rc=$?
echo "rc=$rc A.2=$HD_RC_A2 P.1=$HD_RC_P1"
exit "$rc""#,
        )
        .arg("bash")
        .arg(repo_file("scripts/lib/hook-delegate.sh"))
        .arg(&result)
        .arg(&log)
        .arg(rc.to_string())
        .env("T", "1".repeat(40))
        .env("TR", "2".repeat(40))
        .env("C", "3".repeat(40))
        .env("B", "4".repeat(40))
        .env("R", release)
        .env("N", NONCE))
}

fn good_result(checks: &str) -> String {
    format!(
        "HOOK_RESULT v1 {NONCE}\nREQ hook=pre-commit target={} tree={} checker={} base={} before=- after=- release=-\n{checks}END {NONCE}\n",
        "1".repeat(40),
        "2".repeat(40),
        "3".repeat(40),
        "4".repeat(40)
    )
}

#[test]
fn a_matching_result_gives_the_exit_code_of_each_check() {
    let r = judge_result(
        Some(&good_result("CHECK A.2 rc=0\nCHECK P.1 rc=1\n")),
        0,
        "-",
    );
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.output.contains("rc=0 A.2=0 P.1=1"), "{r:?}");
}

#[test]
fn a_failed_delegate_fails_even_with_a_matching_result() {
    let r = judge_result(
        Some(&good_result("CHECK A.2 rc=0\nCHECK P.1 rc=0\n")),
        91,
        "-",
    );
    assert_eq!(r.code, 1, "{r:?}");
    assert!(r.output.contains("exit code 91"), "{r:?}");
    assert!(r.output.contains("delegate log line"), "{r:?}");
}

/// H19: every result that does not answer exactly this request is undecidable.
#[test]
fn results_that_do_not_answer_the_request_are_undecidable() {
    let two = "CHECK A.2 rc=0\nCHECK P.1 rc=0\n";
    let good = good_result(two);
    let other_nonce = good.replace(NONCE, &"f".repeat(32));
    let cases: Vec<(&str, String)> = vec![
        ("no result file", String::new()),
        ("a missing check", good_result("CHECK A.2 rc=0\n")),
        (
            "a conflicting second line",
            good_result("CHECK A.2 rc=0\nCHECK A.2 rc=1\nCHECK P.1 rc=0\n"),
        ),
        (
            "the same line twice",
            good_result("CHECK A.2 rc=0\nCHECK A.2 rc=0\nCHECK P.1 rc=0\n"),
        ),
        (
            "a check not requested",
            good_result("CHECK A.2 rc=0\nCHECK P.1 rc=0\nCHECK B.9 rc=0\n"),
        ),
        ("no end line", good.replace(&format!("END {NONCE}\n"), "")),
        ("another nonce", other_nonce),
        (
            "two request lines",
            good.replacen(
                "CHECK A.2",
                &format!("{}\nCHECK A.2", good.lines().nth(1).unwrap()),
                1,
            ),
        ),
        (
            "another release",
            good.replace("release=-", &format!("release={}", "5".repeat(40))),
        ),
        (
            "another tree",
            good.replace(&"2".repeat(40), &"6".repeat(40)),
        ),
        (
            "another target",
            good.replace(
                &format!("target={}", "1".repeat(40)),
                &format!("target={}", "7".repeat(40)),
            ),
        ),
        (
            "an exit code that is no number",
            good_result("CHECK A.2 rc=0x0\nCHECK P.1 rc=0\n"),
        ),
        (
            "an exit code that wraps",
            good_result("CHECK A.2 rc=18446744073709551616\nCHECK P.1 rc=0\n"),
        ),
        (
            "an exit code above 255",
            good_result("CHECK A.2 rc=256\nCHECK P.1 rc=0\n"),
        ),
        ("a line after the end", format!("{good}CHECK A.2 rc=0\n")),
        (
            "an unknown line",
            good.replacen("CHECK A.2", "NOTE x\nCHECK A.2", 1),
        ),
        ("a carriage return", good.replace("rc=0\n", "rc=0\r\n")),
    ];
    for (what, body) in cases {
        let body = (what != "no result file").then_some(body.as_str());
        let r = judge_result(body, 0, "-");
        assert_eq!(r.code, 2, "{what}: {r:?}");
        assert!(
            r.output.contains("cannot use the delegate result"),
            "{what}: {r:?}"
        );
    }
}

/// H19 (h) seen from the request side: a request with a release baseline needs it back.
#[test]
fn the_release_baseline_of_the_request_must_come_back() {
    let rel = "5".repeat(40);
    let good = good_result("CHECK A.2 rc=0\nCHECK P.1 rc=0\n");
    let r = judge_result(Some(&good), 0, &rel);
    assert_eq!(r.code, 2, "{r:?}");
    let r = judge_result(
        Some(&good.replace("release=-", &format!("release={rel}"))),
        0,
        &rel,
    );
    assert_eq!(r.code, 0, "{r:?}");
}

// ---------------------------------------------------------------------------------------
// hook_delegate_path: which setting counts (the decision part of H8 and H9).

struct Clone {
    tmp: tempfile::TempDir,
}

impl Clone {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("temp dir");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).expect("repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        write(&repo, ".gitignore", "local/\n");
        write(&repo, "tracked.sh", "#!/bin/sh\n");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        write_executable(&tmp.path().join("outside/delegate"), "#!/bin/sh\nexit 0\n")
            .expect("delegate");
        Clone { tmp }
    }

    fn repo(&self) -> PathBuf {
        self.tmp.path().join("repo")
    }

    fn delegate(&self) -> String {
        self.outside("delegate")
    }

    fn outside(&self, name: &str) -> String {
        self.tmp
            .path()
            .join("outside")
            .join(name)
            .display()
            .to_string()
    }

    fn set(&self, scope: &str, value: &str) {
        git(
            &self.repo(),
            &["config", scope, "--add", "tasty.hookDelegate", value],
        );
    }

    /// Runs hook_delegate_path in `dir` and prints its output after the exit code.
    fn path_in(&self, dir: &Path, extra: &[(&str, &str)]) -> Run {
        let mut cmd = git_env::command("bash");
        cmd.arg("-c")
            .arg(r#". "$1"; rc=0; out=$(hook_delegate_path) || rc=$?; echo "rc=$rc path=$out"; exit "$rc""#)
            .arg("bash")
            .arg(repo_file("scripts/lib/hook-delegate.sh"))
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        for (k, v) in extra {
            cmd.env(k, v);
        }
        run(&mut cmd)
    }

    fn path(&self) -> Run {
        self.path_in(&self.repo(), &[])
    }
}

#[test]
fn no_setting_means_no_delegate() {
    let c = Clone::new();
    let r = c.path();
    assert_eq!(r.code, 1, "{r:?}");
}

/// Without any value nothing more is read: a temporary directory that does not exist does
/// not matter, as before the setting existed. With a value it does.
#[test]
fn no_setting_needs_no_temporary_file() {
    let c = Clone::new();
    let missing = c.tmp.path().join("no-such-tmp").display().to_string();
    let r = c.path_in(&c.repo(), &[("TMPDIR", &missing)]);
    assert_eq!(r.code, 1, "{r:?}");
    c.set("--local", &c.delegate());
    let r = c.path_in(&c.repo(), &[("TMPDIR", &missing)]);
    assert_eq!(r.code, 2, "{r:?}");
    assert!(r.output.contains("cannot make a temporary file"), "{r:?}");
}

#[test]
fn a_local_executable_outside_the_clone_is_the_delegate() {
    let c = Clone::new();
    c.set("--local", &c.delegate());
    let r = c.path();
    assert_eq!(r.code, 0, "{r:?}");
    assert!(
        r.output.contains(&format!("path={}", c.delegate())),
        "{r:?}"
    );
}

/// H8, the decision part: every unusable local value is an error, never "no delegate".
#[test]
fn unusable_local_values_are_errors() {
    use std::os::unix::fs::PermissionsExt;
    type Setup = fn(&Clone) -> String;
    let cases: [(&str, Setup); 7] = [
        ("empty", |_| String::new()),
        ("relative", |_| "outside/delegate".to_string()),
        ("missing", |c| c.outside("missing")),
        ("not executable", |c| {
            write(c.tmp.path(), "outside/plain", "not executable\n");
            c.outside("plain")
        }),
        ("a directory", |c| {
            c.tmp.path().join("outside").display().to_string()
        }),
        ("a link to a tracked file", |c| {
            let link = c.outside("to-tracked");
            std::os::unix::fs::symlink(c.repo().join("tracked.sh"), &link).expect("link");
            link
        }),
        ("a tracked file", |c| {
            c.repo().join("tracked.sh").display().to_string()
        }),
    ];
    for (what, setup) in cases {
        let c = Clone::new();
        fs::set_permissions(
            c.repo().join("tracked.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .expect("chmod");
        let value = setup(&c);
        c.set("--local", &value);
        let r = c.path();
        assert_eq!(r.code, 2, "{what}: {r:?}");
    }

    let c = Clone::new();
    c.set("--local", &c.delegate());
    c.set("--local", &c.delegate());
    let r = c.path();
    assert_eq!(r.code, 2, "two values: {r:?}");
    assert!(r.output.contains("2 local values"), "{r:?}");
}

/// A worktree path with a newline is read whole: a tracked file there is refused, an
/// ignored one is accepted.
#[test]
fn a_worktree_path_with_a_newline_is_checked_whole() {
    use std::os::unix::fs::PermissionsExt;

    for (rel, code) in [("tracked.sh", 2), ("local/delegate", 0)] {
        let c = Clone::new();
        let wt = c.tmp.path().join("wt\nnext");
        let wt_arg = wt.to_str().expect("utf-8 path");
        git(&c.repo(), &["worktree", "add", "-q", "--detach", wt_arg]);
        if rel != "tracked.sh" {
            write(&wt, rel, "#!/bin/sh\nexit 0\n");
        }
        let file = wt.join(rel);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).expect("chmod");
        c.set("--local", &file.display().to_string());
        let r = c.path();
        assert_eq!(r.code, code, "{rel}: {r:?}");
        if code == 2 {
            assert!(r.output.contains("which is not an ignored file"), "{r:?}");
        }
    }
}

/// An ignored file inside a work tree of the clone may be the delegate.
#[test]
fn an_ignored_file_in_the_clone_may_be_the_delegate() {
    let c = Clone::new();
    let p = c.repo().join("local/delegate");
    write_executable(&p, "#!/bin/sh\n").expect("delegate");
    c.set("--local", &p.display().to_string());
    let r = c.path();
    assert_eq!(r.code, 0, "{r:?}");

    // Also through a link, and from a linked worktree whose index git names to the hook.
    let wt = c.tmp.path().join("wt");
    git(
        &c.repo(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt",
            &wt.display().to_string(),
        ],
    );
    let r = c.path_in(
        &wt,
        &[(
            "GIT_INDEX_FILE",
            &c.repo().join(".git/index").display().to_string(),
        )],
    );
    assert_eq!(r.code, 0, "{r:?}");
}

/// H9, the decision part: only the local scope selects the delegate.
#[test]
fn values_outside_the_local_scope_are_ignored() {
    // (a) only global.
    let c = Clone::new();
    let global = c.tmp.path().join("global.gitconfig");
    write(
        c.tmp.path(),
        "global.gitconfig",
        &format!("[tasty]\n\thookDelegate = {}\n", c.delegate()),
    );
    let mut cmd = git_env::command("bash");
    let r = run(cmd
        .arg("-c")
        .arg(r#". "$1"; rc=0; out=$(hook_delegate_path) || rc=$?; echo "rc=$rc path=$out"; exit "$rc""#)
        .arg("bash")
        .arg(repo_file("scripts/lib/hook-delegate.sh"))
        .current_dir(c.repo())
        .env("GIT_CONFIG_GLOBAL", &global)
        .env("GIT_CONFIG_NOSYSTEM", "1"));
    assert_eq!(r.code, 1, "{r:?}");
    assert!(
        r.output
            .contains("ignoring tasty.hookDelegate in the global scope"),
        "{r:?}"
    );

    // (b) local plus a command-scope value: the local one wins and the other is named.
    let c = Clone::new();
    c.set("--local", &c.delegate());
    let r = c.path_in(
        &c.repo(),
        &[(
            "GIT_CONFIG_PARAMETERS",
            "'tasty.hookDelegate'='/elsewhere/delegate'",
        )],
    );
    assert_eq!(r.code, 0, "{r:?}");
    assert!(
        r.output.contains(&format!("path={}", c.delegate())),
        "{r:?}"
    );
    assert!(r.output.contains("in the command scope"), "{r:?}");

    // (c) local plus a worktree-scope value, and (d) only a worktree-scope value.
    let c = Clone::new();
    git(&c.repo(), &["config", "extensions.worktreeConfig", "true"]);
    c.set("--worktree", "/elsewhere/delegate");
    let r = c.path();
    assert_eq!(r.code, 1, "(d) {r:?}");
    assert!(r.output.contains("in the worktree scope"), "(d) {r:?}");
    c.set("--local", &c.delegate());
    let r = c.path();
    assert_eq!(r.code, 0, "(c) {r:?}");
    assert!(
        r.output.contains(&format!("path={}", c.delegate())),
        "(c) {r:?}"
    );
    assert!(r.output.contains("in the worktree scope"), "(c) {r:?}");
}

#[test]
fn a_config_that_cannot_be_read_is_an_error() {
    let c = Clone::new();
    let cfg = c.repo().join(".git/config");
    let mut body = fs::read_to_string(&cfg).expect("config");
    body.push_str("[tasty\n");
    fs::write(&cfg, body).expect("config");
    let r = c.path();
    assert_eq!(r.code, 2, "{r:?}");
}

// ---------------------------------------------------------------------------------------
// install-judge.sh --for (H23).

/// Runs scripts/install-judge.sh with a cargo that records its arguments and installs a
/// stand-in judge into --root.
fn install_judge(args: &[&str], cache: &Path, calls: &Path) -> Run {
    let stub = tempfile::tempdir().expect("stub dir");
    write_executable(
        &stub.path().join("cargo"),
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$CALLS"
root=""
while [ "$#" -gt 0 ]; do [ "$1" = --root ] && root=$2; shift; done
mkdir -p "$root/bin"
printf '#!/bin/sh\nexit 3\n' > "$root/bin/strip-cfg-test"
chmod +x "$root/bin/strip-cfg-test"
"#,
    )
    .expect("stub cargo");
    run(git_env::command("bash")
        .arg(repo_file("scripts/install-judge.sh"))
        .args(args)
        .env("TASTY_JUDGE_CACHE", cache)
        .env("CALLS", calls)
        .env(
            "PATH",
            format!(
                "{}:{}",
                stub.path().display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        ))
}

#[test]
fn install_judge_takes_the_pin_of_the_checkout_named_with_for() {
    let tmp = tempfile::tempdir().expect("temp dir");
    let sha = "abcdef0123456789abcdef0123456789abcdef01";
    write(
        tmp.path(),
        "target/Cargo.lock",
        &format!(
            "[[package]]\nname = \"tasty-plugin-sdk\"\nversion = \"0.1.0\"\nsource = \"git+https://example.invalid/tasty.git?rev={sha}#{sha}\"\n"
        ),
    );
    let calls = tmp.path().join("calls");
    let cache = tmp.path().join("cache");
    let r = install_judge(
        &["--for", &tmp.path().join("target").display().to_string()],
        &cache,
        &calls,
    );
    assert_eq!(r.code, 0, "{r:?}");
    let c = read_or_empty(&calls);
    assert!(
        c.contains(&format!(
            "--git https://example.invalid/tasty.git --rev {sha} "
        )),
        "{c}"
    );
    // Builds during development use the debug profile.
    assert!(c.split_whitespace().any(|w| w == "--debug"), "{c}");
    assert!(
        r.output
            .contains(&format!("{}/abcdef01/bin/strip-cfg-test", cache.display())),
        "{r:?}"
    );

    // Without --for it takes this repository's own pin, as before.
    fs::remove_file(&calls).expect("remove");
    let r = install_judge(&[], &cache, &calls);
    assert_eq!(r.code, 0, "{r:?}");
    let lock = fs::read_to_string(repo_file("Cargo.lock")).expect("lock");
    let own = lock
        .split("[[package]]")
        .find(|p| p.contains("name = \"tasty-plugin-sdk\"") && p.contains("source = \"git+"))
        .and_then(|p| p.split('#').nth(1))
        .and_then(|s| s.split('"').next())
        .expect("own pin");
    let c = read_or_empty(&calls);
    assert!(c.contains(&format!("--rev {own} ")), "{c}");
    assert!(c.split_whitespace().any(|w| w == "--debug"), "{c}");

    let r = install_judge(&["--for"], &cache, &calls);
    assert_eq!(r.code, 1, "{r:?}");
    let r = install_judge(&["--for", "/no/such/dir"], &cache, &calls);
    assert_eq!(r.code, 1, "{r:?}");
}

// ---------------------------------------------------------------------------------------
// pre-commit with a delegate (H1 to H12, H16, H17, H20, H22, H25).

/// A stand-in delegate that follows the contract with a throwaway local repository: it
/// records its arguments and git variables, borrows the objects of the calling clone,
/// checks out the target, copies scripts/ of the checker byte for byte and runs its
/// hook-remote.sh with the remote stand-ins. FAKE_MODE spoils the result or stages a change
/// in the clone, FAKE_EXIT replaces the exit code.
const FAKE_DELEGATE: &str = r#"#!/usr/bin/env bash
set -u
{ printf 'call'; printf ' %s' "$@"; printf '\n'; env | sed -n 's/^\(GIT_[A-Z_]*\)=.*/env \1/p' | sort; } >> "$FAKE_RECORD"
target=""; checker=""; needs=""; release=""; result=""; judge=0; crates=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        --request) shift 2 ;;
        --target) target=$2; shift 2 ;;
        --checker) checker=$2; shift 2 ;;
        --need) needs="$needs $2"; shift 2 ;;
        --release) release=$2; shift 2 ;;
        --result) result=$2; shift 2 ;;
        --judge) judge=1; shift ;;
        --crates) crates=1; shift ;;
        --) shift; break ;;
        *) echo "fake delegate: unknown argument $1" >&2; exit 2 ;;
    esac
done
[ "${1:-}" = scripts/hook-remote.sh ] || { echo "fake delegate: not hook-remote.sh: $*" >&2; exit 2; }
shift
common=$(cd "$(git rev-parse --git-common-dir)" && pwd -P) || exit 90
d=$(mktemp -d "${TMPDIR:-/tmp}/fake-delegate.XXXXXX") || exit 90
trap 'rm -rf "${d:?}"' EXIT
git init -q "$d/repo" || exit 90
echo "$common/objects" > "$d/repo/.git/objects/info/alternates"
for s in $target $checker $needs; do git -C "$d/repo" cat-file -e "$s^{commit}" || exit 96; done
if [ "$release" != - ]; then
    git -C "$d/repo" cat-file -e "$release^{commit}" || exit 96
fi
git -C "$d/repo" checkout -q --detach "$target" || exit 97
[ "$release" = - ] || git -C "$d/repo" update-ref refs/remotes/origin/main "$release" || exit 97
git -C "$d/repo" ls-tree -r -z "$checker" -- scripts/ | while IFS= read -r -d '' ent; do
    meta=${ent%%$'\t'*}; p=${ent#*$'\t'}; mode=${meta%% *}; oid=${meta##* }
    mkdir -p "$(dirname "$d/checker/$p")" && git -C "$d/repo" cat-file blob "$oid" > "$d/checker/$p" || exit 1
    [ "$mode" != 100755 ] || chmod +x "$d/checker/$p" || exit 1
done || exit 97
if [ "$judge" = 1 ]; then echo prep judge >> "$FAKE_RECORD"; export TASTY_STRIP_CFG_TEST_BIN="$FAKE_JUDGE"; fi
if [ "$crates" = 1 ]; then echo prep crates >> "$FAKE_RECORD"; fi
export CARGO_CALLS="$FAKE_REMOTE_CARGO" GATE_CALLS="$FAKE_REMOTE_GATE"
export STUB_FMT_RC="${FAKE_REMOTE_FMT_RC:-0}" STUB_GATE_RC="${FAKE_REMOTE_GATE_RC:-0}"
rc=0
(cd "$d/repo" && bash "$d/checker/scripts/hook-remote.sh" --result "$d/result" --checker "$checker" "$@") || rc=$?
spoil() { sed "$1" "$d/result" > "$d/spoiled" && mv "$d/spoiled" "$d/result"; }
case "${FAKE_MODE:-}" in
    noresult) rm -f "$d/result" ;;
    othertree) spoil 's/ tree=[0-9a-f]* / tree=4b825dc642cb6eb9a060e54bf8d69288fbee4904 /' ;;
    othertarget)
        tree=$(git -C "$d/repo" rev-parse 'HEAD^{tree}')
        other=$(GIT_AUTHOR_NAME=x GIT_AUTHOR_EMAIL=x@x.invalid GIT_COMMITTER_NAME=x GIT_COMMITTER_EMAIL=x@x.invalid \
            git -C "$d/repo" commit-tree "$tree" -m other) || exit 90
        spoil "s/ target=[0-9a-f]* / target=$other /" ;;
    restage)
        # Another terminal stages a change while the delegate checks (the hook's cwd is the clone).
        printf 'pub fn late() {}\n' >> src/lib.rs && git add src/lib.rs && echo restaged >> "$FAKE_RECORD" ;;
esac
if [ -f "$d/result" ]; then cp "$d/result" "$result" || { [ "$rc" != 0 ] || rc=88; }; fi
exit "${FAKE_EXIT:-$rc}"
"#;

/// Drops the identity the outer git had, records that a hook ran and which git variables
/// it then has, and runs the real hook of this checkout.
fn hook_wrapper(name: &str) -> String {
    format!(
        "#!/usr/bin/env bash\nunset GIT_AUTHOR_NAME GIT_AUTHOR_EMAIL GIT_COMMITTER_NAME GIT_COMMITTER_EMAIL EMAIL\n{{ echo \"hook {name}\"; env | sed -n 's/^\\(GIT_[A-Z_]*\\)=.*/hookenv \\1/p' | sort; }} >> \"$HOOK_RECORD\"\nexec bash '{}' \"$@\"\n",
        repo_file(&format!(".githooks/{name}"))
    )
}

/// A clone whose hooks are this checkout's, run through [`hook_wrapper`], with the fake
/// delegate and stand-ins outside it. `arm` sets core.hooksPath and the delegate.
struct HookRepo {
    tmp: tempfile::TempDir,
    stubs: Stubs,
}

impl HookRepo {
    fn new() -> Self {
        Self::init(true)
    }

    /// A clone with the committed checker files, a develop branch at that commit, and the
    /// branch work checked out.
    fn init(commit: bool) -> Self {
        let tmp = tempfile::tempdir().expect("temp dir");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).expect("repo");
        git(&repo, &["init", "-q", "-b", "work"]);
        write_checker_files(&repo);
        copy_from_repo(&repo, "scripts/lib/plugin-bump-mode.sh");
        if commit {
            git(&repo, &["add", "-A"]);
            git(&repo, &["commit", "-q", "-m", "base"]);
            git(&repo, &["branch", "develop"]);
        }
        for name in ["pre-commit", "pre-push"] {
            write_executable(&tmp.path().join("hooks").join(name), hook_wrapper(name))
                .expect("hook wrapper");
        }
        write_executable(&tmp.path().join("outside/delegate"), FAKE_DELEGATE)
            .expect("fake delegate");
        HookRepo {
            tmp,
            stubs: Stubs::new(),
        }
    }

    fn repo(&self) -> PathBuf {
        self.tmp.path().join("repo")
    }

    fn delegate(&self) -> String {
        self.tmp
            .path()
            .join("outside/delegate")
            .display()
            .to_string()
    }

    fn hooks_only(&self) {
        let hooks = self.tmp.path().join("hooks").display().to_string();
        git(
            &self.repo(),
            &["config", "--local", "core.hooksPath", &hooks],
        );
    }

    fn arm(&self) {
        self.hooks_only();
        git(
            &self.repo(),
            &["config", "--local", "tasty.hookDelegate", &self.delegate()],
        );
    }

    fn file(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    /// The outer git: an identity of its own, which the hook does not see, no user config,
    /// and user.useConfigOnly so that git never guesses one.
    fn outer(&self, dir: &Path, args: &[&str]) -> Command {
        let mut cmd = git_env::command("git");
        cmd.arg("-c")
            .arg("user.useConfigOnly=true")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "outer")
            .env("GIT_AUTHOR_EMAIL", "outer@example.invalid")
            .env("GIT_COMMITTER_NAME", "outer")
            .env("GIT_COMMITTER_EMAIL", "outer@example.invalid")
            .env_remove("EMAIL")
            .env("HOOK_RECORD", self.file("hook.record"))
            .env("FAKE_RECORD", self.file("delegate.record"))
            .env("FAKE_JUDGE", self.stubs.judge())
            .env("FAKE_REMOTE_CARGO", self.file("remote.cargo"))
            .env("FAKE_REMOTE_GATE", self.file("remote.gate"));
        self.stubs.apply(&mut cmd);
        // The local stand-ins: no judge here.
        cmd.env_remove("TASTY_STRIP_CFG_TEST_BIN");
        cmd
    }

    fn commit_in(&self, dir: &Path, extra: &[&str], env: &[(&str, &str)]) -> Run {
        let mut args = vec!["commit", "-q", "-m", "change"];
        args.extend_from_slice(extra);
        let mut cmd = self.outer(dir, &args);
        for (k, v) in env {
            cmd.env(k, v);
        }
        run(&mut cmd)
    }

    fn commit(&self, env: &[(&str, &str)]) -> Run {
        self.commit_in(&self.repo(), &[], env)
    }

    /// Stages a Rust change, so that both A.2 and P.1 apply.
    fn stage_rust(&self) {
        self.stage_rust_in(&self.repo());
    }

    fn stage_rust_in(&self, dir: &Path) {
        let p = dir.join("src/lib.rs");
        let mut body = fs::read_to_string(&p).unwrap_or_default();
        body.push_str("pub fn h() {}\n");
        fs::write(&p, body).expect("write");
        git(dir, &["add", "src/lib.rs"]);
    }

    fn record(&self) -> String {
        read_or_empty(&self.file("delegate.record"))
    }

    fn calls(&self) -> Vec<String> {
        self.record()
            .lines()
            .filter(|l| l.starts_with("call "))
            .map(str::to_owned)
            .collect()
    }

    fn local_calls(&self) -> String {
        format!(
            "{}{}",
            read_or_empty(&self.stubs.cargo_calls()),
            read_or_empty(&self.stubs.gate_calls())
        )
    }

    fn remote_calls(&self) -> String {
        format!(
            "{}{}",
            read_or_empty(&self.file("remote.cargo")),
            read_or_empty(&self.file("remote.gate"))
        )
    }

    fn rev(&self, rev: &str) -> String {
        git(&self.repo(), &["rev-parse", rev])
    }

    /// The value after `flag` in the one delegate call.
    fn arg_of(&self, flag: &str) -> String {
        let calls = self.calls();
        assert_eq!(calls.len(), 1, "delegate calls: {calls:?}");
        let words: Vec<&str> = calls[0].split(' ').collect();
        let i = words
            .iter()
            .position(|w| *w == flag)
            .unwrap_or_else(|| panic!("no {flag} in {}", calls[0]));
        words[i + 1].to_string()
    }

    /// The words after `--` in the one delegate call.
    fn remote_args(&self) -> Vec<String> {
        let calls = self.calls();
        assert_eq!(calls.len(), 1, "delegate calls: {calls:?}");
        calls[0]
            .split(" -- ")
            .nth(1)
            .expect("remote command")
            .split(' ')
            .map(str::to_owned)
            .collect()
    }
}

/// H1: without the setting the checks run here, as before.
#[test]
fn pre_commit_without_a_delegate_runs_the_checks_here() {
    let h = HookRepo::new();
    h.hooks_only();
    h.stage_rust();
    let base = h.rev("develop");
    let r = h.commit(&[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert_eq!(
        h.local_calls(),
        format!("cargo fmt --all --check\ngate --staged --base {base}\n")
    );
    assert_eq!(h.record(), "", "the delegate ran");
}

/// H1, the temporary directory: without the setting a commit does not need one.
#[test]
fn pre_commit_without_a_delegate_needs_no_temporary_file() {
    let h = HookRepo::new();
    h.hooks_only();
    let head = h.rev("HEAD");
    let missing = h.file("no-such-tmp").display().to_string();
    let r = h.commit_in(&h.repo(), &["--allow-empty"], &[("TMPDIR", &missing)]);
    assert_eq!(r.code, 0, "{r:?}");
    assert_ne!(h.rev("HEAD"), head);
    assert_eq!(h.record(), "", "the delegate ran");
}

/// H2: the delegate checks the commit's own tree with the committed HEAD as checker, and the
/// hook's synthetic commit has its own identity: the outer git's is not passed to the hook.
#[test]
fn pre_commit_hands_both_checks_to_the_delegate_once() {
    let h = HookRepo::new();
    h.arm();
    h.stage_rust();
    let head = h.rev("HEAD");
    let base = h.rev("develop");
    let r = h.commit(&[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert_eq!(h.calls().len(), 1, "{}", h.record());
    let target = h.arg_of("--target");
    assert_eq!(h.rev(&format!("{target}^{{tree}}")), h.rev("HEAD^{tree}"));
    assert_eq!(h.rev(&format!("{target}^")), head);
    assert_eq!(h.arg_of("--checker"), head);
    assert_eq!(h.arg_of("--need"), base);
    assert_eq!(h.arg_of("--release"), "-");
    assert!(
        h.calls()[0].contains(" --judge --crates -- "),
        "{}",
        h.record()
    );
    assert_eq!(
        h.remote_args()[1..],
        [
            "pre-commit".to_string(),
            h.remote_args()[2].clone(),
            target.clone(),
            h.rev("HEAD^{tree}"),
            "1".to_string(),
            base.clone(),
            "-".to_string()
        ][..]
    );
    assert_eq!(h.local_calls(), "", "checks ran here");
    assert_eq!(
        h.remote_calls(),
        format!("cargo fmt --all --check\ngate --staged --base {base}\n")
    );
    // The synthetic commit carries the hook's identity; the real commit the outer one.
    assert_eq!(
        git(&h.repo(), &["log", "-1", "--format=%an <%ae>|%cn", &target]),
        "pre-commit check <pre-commit-check@hook.invalid>|pre-commit check"
    );
    assert_eq!(git(&h.repo(), &["log", "-1", "--format=%an"]), "outer");
    let hook_env = read_or_empty(&h.file("hook.record"));
    assert!(!hook_env.contains("GIT_AUTHOR_NAME"), "{hook_env}");
    // The local evidence stays under hook-logs, named by the request.
    let nonce = &h.remote_args()[2];
    let logs = h.repo().join(".git/hook-logs");
    assert!(logs.join(format!("{nonce}.log")).is_file());
    assert!(
        read_or_empty(&logs.join(format!("{nonce}.result")))
            .starts_with(&format!("HOOK_RESULT v1 {nonce}\n"))
    );
}

/// H3 and H4: a check that refuses stops the commit with the message of that check.
#[test]
fn pre_commit_reports_a_refused_delegated_check_with_its_own_message() {
    let h = HookRepo::new();
    h.arm();
    h.stage_rust();
    let r = h.commit(&[("FAKE_REMOTE_FMT_RC", "1")]);
    assert_eq!(r.code, 1, "{r:?}");
    assert!(
        r.output
            .contains("[A.2 cargo fmt] The code is not formatted"),
        "{r:?}"
    );

    let r = h.commit(&[("FAKE_REMOTE_GATE_RC", "1")]);
    assert_eq!(r.code, 1, "{r:?}");
    assert!(
        r.output
            .contains("[P.1] Plugin content changed but its version did not"),
        "{r:?}"
    );

    let r = h.commit(&[("FAKE_REMOTE_GATE_RC", "2")]);
    assert_eq!(r.code, 1, "{r:?}");
    assert!(
        r.output
            .contains("[P.1] The version check could not decide (exit code 2)"),
        "{r:?}"
    );
    assert_eq!(h.local_calls(), "");
}

/// H5, H6, H7 and H22: a missing or foreign result and a failed delegate stop the commit.
#[test]
fn pre_commit_refuses_a_result_it_cannot_trust_and_a_failed_delegate() {
    for (env, words) in [
        (("FAKE_MODE", "noresult"), "there is no result file"),
        (("FAKE_MODE", "othertree"), "the request line differs"),
        (("FAKE_MODE", "othertarget"), "the request line differs"),
        (("FAKE_EXIT", "91"), "The delegate failed (exit code 91)"),
    ] {
        let h = HookRepo::new();
        h.arm();
        h.stage_rust();
        let head = h.rev("HEAD");
        let r = h.commit(&[env]);
        assert_eq!(r.code, 1, "{env:?}: {r:?}");
        assert!(r.output.contains(words), "{env:?}: {r:?}");
        assert_eq!(h.rev("HEAD"), head, "{env:?}");
        assert_eq!(h.local_calls(), "", "{env:?}");
    }
}

/// A change staged while the delegate checks is not in the checked tree, so the commit stops
/// and records nothing.
#[test]
fn pre_commit_refuses_a_change_staged_while_the_delegate_checks() {
    let h = HookRepo::new();
    h.arm();
    h.stage_rust();
    let head = h.rev("HEAD");
    let r = h.commit(&[("FAKE_MODE", "restage")]);
    assert!(h.record().contains("restaged"), "{}", h.record());
    assert_eq!(r.code, 1, "{r:?}");
    assert!(
        r.output
            .contains("The staged files changed while the delegate checked them"),
        "{r:?}"
    );
    assert_eq!(h.rev("HEAD"), head);
    assert_eq!(h.local_calls(), "");
}

/// H8: a setting that cannot be used stops the commit and never runs the checks here.
#[test]
fn pre_commit_stops_on_an_unusable_setting() {
    let outside_plain = |h: &HookRepo| {
        write(h.tmp.path(), "outside/plain", "x\n");
        h.tmp.path().join("outside/plain").display().to_string()
    };
    type Value = Box<dyn Fn(&HookRepo) -> Vec<String>>;
    let cases: Vec<(&str, Value)> = vec![
        ("empty", Box::new(|_| vec![String::new()])),
        ("relative", Box::new(|_| vec!["outside/delegate".into()])),
        (
            "missing",
            Box::new(|h| vec![h.tmp.path().join("nothing").display().to_string()]),
        ),
        ("not executable", Box::new(move |h| vec![outside_plain(h)])),
        (
            "a link to a tracked file",
            Box::new(|h| {
                let link = h.tmp.path().join("outside/link");
                std::os::unix::fs::symlink(h.repo().join("scripts/hook-remote.sh"), &link)
                    .expect("link");
                vec![link.display().to_string()]
            }),
        ),
        ("two values", Box::new(|h| vec![h.delegate(), h.delegate()])),
    ];
    for (what, values) in cases {
        let h = HookRepo::new();
        h.hooks_only();
        for v in values(&h) {
            git(
                &h.repo(),
                &["config", "--local", "--add", "tasty.hookDelegate", &v],
            );
        }
        h.stage_rust();
        let r = h.commit(&[]);
        assert_eq!(r.code, 1, "{what}: {r:?}");
        assert!(
            r.output.contains("tasty.hookDelegate cannot be used"),
            "{what}: {r:?}"
        );
        assert_eq!(h.local_calls(), "", "{what}");
        assert_eq!(h.calls().len(), 0, "{what}");
    }
}

/// H9: only the local value selects the delegate. Others are named and ignored.
#[test]
fn pre_commit_follows_only_the_local_setting() {
    // (a) global only: the checks run here.
    let h = HookRepo::new();
    h.hooks_only();
    let global = h.file("global.gitconfig");
    fs::write(
        &global,
        format!("[tasty]\n\thookDelegate = {}\n", h.delegate()),
    )
    .expect("global");
    h.stage_rust();
    let r = h.commit(&[("GIT_CONFIG_GLOBAL", &global.display().to_string())]);
    assert_eq!(r.code, 0, "(a) {r:?}");
    assert!(r.output.contains("in the global scope"), "(a) {r:?}");
    assert!(h.local_calls().contains("cargo fmt --all --check"), "(a)");
    assert_eq!(h.calls().len(), 0, "(a)");

    // (b) local plus a command-scope value.
    let h = HookRepo::new();
    h.arm();
    h.stage_rust();
    let mut cmd = h.outer(
        &h.repo(),
        &[
            "-c",
            "tasty.hookDelegate=/elsewhere/delegate",
            "commit",
            "-q",
            "-m",
            "change",
        ],
    );
    let r = run(&mut cmd);
    assert_eq!(r.code, 0, "(b) {r:?}");
    assert!(r.output.contains("in the command scope"), "(b) {r:?}");
    assert_eq!(h.calls().len(), 1, "(b)");
    assert_eq!(h.local_calls(), "", "(b)");

    // (c) local plus a worktree-scope value, (d) only a worktree-scope value.
    let h = HookRepo::new();
    h.hooks_only();
    git(&h.repo(), &["config", "extensions.worktreeConfig", "true"]);
    git(
        &h.repo(),
        &[
            "config",
            "--worktree",
            "tasty.hookDelegate",
            "/elsewhere/delegate",
        ],
    );
    h.stage_rust();
    let r = h.commit(&[]);
    assert_eq!(r.code, 0, "(d) {r:?}");
    assert!(r.output.contains("in the worktree scope"), "(d) {r:?}");
    assert!(h.local_calls().contains("cargo fmt --all --check"), "(d)");
    assert_eq!(h.calls().len(), 0, "(d)");
    git(
        &h.repo(),
        &["config", "--local", "tasty.hookDelegate", &h.delegate()],
    );
    fs::remove_file(h.stubs.cargo_calls()).expect("reset");
    fs::remove_file(h.stubs.gate_calls()).expect("reset");
    h.stage_rust();
    let r = h.commit(&[]);
    assert_eq!(r.code, 0, "(c) {r:?}");
    assert!(r.output.contains("in the worktree scope"), "(c) {r:?}");
    assert_eq!(h.calls().len(), 1, "(c)");
    assert_eq!(h.local_calls(), "", "(c)");
}

/// H10 and H11: a partial commit sends the tree of git's own index for it, and the delegate
/// gets none of the repository variables that git gave the hook.
#[test]
fn pre_commit_sends_the_tree_of_a_partial_commit() {
    let h = HookRepo::new();
    h.arm();
    write(&h.repo(), "other.txt", "staged but not committed\n");
    git(&h.repo(), &["add", "other.txt"]);
    let p = h.repo().join("src/lib.rs");
    let mut body = fs::read_to_string(&p).expect("read");
    body.push_str("pub fn partial() {}\n");
    fs::write(&p, body).expect("write");
    let r = h.commit_in(&h.repo(), &["src/lib.rs"], &[]);
    assert_eq!(r.code, 0, "{r:?}");
    let target = h.arg_of("--target");
    let committed = h.rev("HEAD^{tree}");
    assert_eq!(h.rev(&format!("{target}^{{tree}}")), committed);
    // The main index still holds other.txt, so its tree differs from the commit's.
    assert_ne!(git(&h.repo(), &["write-tree"]), committed);

    let hook_env = read_or_empty(&h.file("hook.record"));
    assert!(hook_env.contains("hookenv GIT_INDEX_FILE"), "{hook_env}");
    let record = h.record();
    for name in ["GIT_DIR", "GIT_INDEX_FILE", "GIT_WORK_TREE"] {
        assert!(
            !record.contains(&format!("env {name}\n")),
            "{name}: {record}"
        );
    }
}

/// H12: a deferred lane worktree delegates fmt only, without the judge or crates.
#[test]
fn pre_commit_in_a_deferred_worktree_delegates_fmt_only() {
    let h = HookRepo::new();
    h.arm();
    git(&h.repo(), &["config", "extensions.worktreeConfig", "true"]);
    let wt = h.file("wt");
    git(
        &h.repo(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "lane",
            &wt.display().to_string(),
        ],
    );
    git(
        &wt,
        &["config", "--worktree", "tasty.pluginBump", "deferred"],
    );
    h.stage_rust_in(&wt);
    let r = h.commit_in(&wt, &[], &[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.output.contains("tasty.pluginBump=deferred"), "{r:?}");
    let call = &h.calls()[0];
    assert!(
        !call.contains("--judge") && !call.contains("--crates"),
        "{call}"
    );
    assert!(!call.contains("--need"), "{call}");
    let args = h.remote_args();
    assert_eq!(
        args[5..],
        ["1".to_string(), "-".to_string(), "-".to_string()][..]
    );
    assert_eq!(h.remote_calls(), "cargo fmt --all --check\n");
}

/// H16: the first commit delegates fmt only and checks with its own commit.
#[test]
fn pre_commit_on_the_first_commit_delegates_fmt_only() {
    let h = HookRepo::init(false);
    h.arm();
    git(&h.repo(), &["add", "-A"]);
    let r = h.commit(&[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.output.contains("First commit"), "{r:?}");
    let target = h.arg_of("--target");
    assert_eq!(h.arg_of("--checker"), target);
    assert_eq!(h.rev(&format!("{target}^{{tree}}")), h.rev("HEAD^{tree}"));
    assert_eq!(h.remote_args()[6], "-");
    assert_eq!(h.remote_calls(), "cargo fmt --all --check\n");
}

/// H17: without develop the base is the HEAD commit, never the name HEAD.
#[test]
fn pre_commit_sends_a_commit_as_the_base_without_develop() {
    let h = HookRepo::new();
    git(&h.repo(), &["branch", "-D", "develop"]);
    h.arm();
    h.stage_rust();
    let head = h.rev("HEAD");
    let r = h.commit(&[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.output.contains("Comparing with HEAD"), "{r:?}");
    assert_eq!(h.remote_args()[6], head);
    assert_eq!(h.arg_of("--need"), head);
}

/// H20: the checker is the committed HEAD. Edits to the check scripts, staged or not, do
/// not change what checks the commit.
#[test]
fn pre_commit_checks_with_the_committed_checker() {
    for staged in [true, false] {
        let h = HookRepo::new();
        h.arm();
        let pass = "#!/usr/bin/env bash\nexit 0\n";
        write_executable(&h.repo().join("scripts/hook-remote.sh"), pass).expect("write");
        write_executable(&h.repo().join("scripts/check-plugin-version-bump.sh"), pass)
            .expect("write");
        if staged {
            git(&h.repo(), &["add", "scripts"]);
        }
        h.stage_rust();
        let r = h.commit(&[("FAKE_REMOTE_GATE_RC", "1")]);
        assert_eq!(r.code, 1, "staged={staged}: {r:?}");
        assert!(
            r.output
                .contains("[P.1] Plugin content changed but its version did not"),
            "staged={staged}: {r:?}"
        );
    }
}

/// H25: the release baseline is the one of this clone, bound to the request.
#[test]
fn pre_commit_binds_the_release_baseline() {
    for which in ["origin/main", "main", "none"] {
        let h = HookRepo::new();
        let base = h.rev("HEAD");
        match which {
            "origin/main" => git(
                &h.repo(),
                &["update-ref", "refs/remotes/origin/main", &base],
            ),
            "main" => git(&h.repo(), &["branch", "main", &base]),
            _ => String::new(),
        };
        h.arm();
        h.stage_rust();
        let r = h.commit(&[]);
        assert_eq!(r.code, 0, "{which}: {r:?}");
        let want = if which == "none" {
            "-".to_string()
        } else {
            base
        };
        assert_eq!(h.arg_of("--release"), want, "{which}");
        assert_eq!(h.remote_args()[7], want, "{which}");
    }
}

/// A staged list that git cannot give is not an empty list: with a delegate the commit
/// stops before anything runs. Without one the hook keeps its old behavior.
#[test]
fn pre_commit_stops_when_the_staged_list_fails() {
    let env_file = tempfile::NamedTempFile::new().expect("env file");
    fs::write(
        env_file.path(),
        "git() { case \" $* \" in *\" diff --cached --name-only \"*) return 128 ;; esac; command git \"$@\"; }\n",
    )
    .expect("write");
    let bash_env = env_file.path().display().to_string();

    let h = HookRepo::new();
    h.arm();
    h.stage_rust();
    let head = h.rev("HEAD");
    let r = h.commit(&[("BASH_ENV", &bash_env)]);
    assert_eq!(r.code, 1, "{r:?}");
    assert!(r.output.contains("cannot list the staged files"), "{r:?}");
    assert_eq!(h.rev("HEAD"), head);
    assert_eq!(h.calls().len(), 0);
    assert_eq!(h.local_calls(), "");

    // Control without a delegate: the failed list reads as empty and nothing is checked.
    let h = HookRepo::new();
    h.hooks_only();
    h.stage_rust();
    let r = h.commit(&[("BASH_ENV", &bash_env)]);
    assert_eq!(r.code, 0, "{r:?}");
    assert_eq!(h.local_calls(), "");
}

// ---------------------------------------------------------------------------------------
// pre-push with a delegate (H13, H18, H21, H24, H25).

impl HookRepo {
    /// Adds a bare remote that already has work and develop, and one more commit on work
    /// that it does not have. Done before the hooks are armed.
    fn with_remote(&self) -> PathBuf {
        let bare = self.file("remote.git");
        git(
            self.tmp.path(),
            &["init", "-q", "--bare", &bare.display().to_string()],
        );
        git(
            &self.repo(),
            &["remote", "add", "origin", &bare.display().to_string()],
        );
        git(&self.repo(), &["push", "-q", "origin", "work", "develop"]);
        write(
            &self.repo(),
            "src/lib.rs",
            "pub fn f() {}\npub fn pushed() {}\n",
        );
        git(&self.repo(), &["commit", "-q", "-am", "to push"]);
        bare
    }

    fn push(&self, args: &[&str], env: &[(&str, &str)]) -> Run {
        let mut all = vec!["push", "origin"];
        all.extend_from_slice(args);
        let mut cmd = self.outer(&self.repo(), &all);
        for (k, v) in env {
            cmd.env(k, v);
        }
        run(&mut cmd)
    }

    fn object_count(&self) -> String {
        git(&self.repo(), &["count-objects", "-v"])
            .lines()
            .filter(|l| l.starts_with("count:") || l.starts_with("in-pack:"))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// H18: without the setting the range check runs here, once per existing ref.
#[test]
fn pre_push_without_a_delegate_runs_the_range_check_here() {
    for (gate_rc, push_rc, words) in [
        ("0", 0, "All pre-push checks that ran passed"),
        ("1", 1, "a changed plugin must have a higher version"),
        ("2", 1, "the version check could not decide (exit code 2)"),
    ] {
        let h = HookRepo::new();
        h.with_remote();
        h.hooks_only();
        let before = h.rev("origin/work");
        let after = h.rev("work");
        let r = h.push(&["work"], &[("STUB_GATE_RC", gate_rc)]);
        assert_eq!(r.code, push_rc, "gate {gate_rc}: {r:?}");
        let log = pre_push_log(&h);
        assert!(
            log.contains(words) || r.output.contains(words),
            "gate {gate_rc}: {r:?}\n{log}"
        );
        assert_eq!(
            read_or_empty(&h.stubs.gate_calls()),
            format!("gate --range {before} {after}\n")
        );
        assert_eq!(h.record(), "");
    }

    // A new ref, a deleted ref and a remote tip that is not here are not checked.
    let h = HookRepo::new();
    h.with_remote();
    h.hooks_only();
    let r = h.push(&["work:refs/heads/fresh"], &[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(pre_push_log(&h).contains("a new ref"), "{r:?}");
    let r = h.push(&[":refs/heads/develop"], &[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(pre_push_log(&h).contains("a ref to delete"), "{r:?}");
    assert_eq!(read_or_empty(&h.stubs.gate_calls()), "");
}

/// The B.9 log of the last pre-push run.
fn pre_push_log(h: &HookRepo) -> String {
    let logs = h.repo().join(".git/hook-logs");
    let mut runs: Vec<PathBuf> = fs::read_dir(&logs)
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with("pre-push."))
                })
                .collect()
        })
        .unwrap_or_default();
    runs.sort_by_key(|p| fs::metadata(p).and_then(|m| m.modified()).ok());
    runs.last()
        .map(|p| read_or_empty(&p.join("B.9.log")))
        .unwrap_or_default()
}

/// H13: an existing ref goes to the delegate once with the remote tip as a needed commit;
/// new and deleted refs keep their messages; no object is made; a refused check stops it.
#[test]
fn pre_push_hands_the_range_check_to_the_delegate() {
    let h = HookRepo::new();
    h.with_remote();
    h.arm();
    let before = h.rev("origin/work");
    let after = h.rev("work");
    let objects = h.object_count();
    let r = h.push(&["work"], &[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert_eq!(h.arg_of("--target"), after);
    assert_eq!(h.arg_of("--need"), before);
    assert_eq!(h.arg_of("--checker"), after);
    assert!(
        h.calls()[0].contains(" --judge --crates -- "),
        "{}",
        h.record()
    );
    assert_eq!(
        h.remote_args()[3..],
        [
            after.clone(),
            h.rev(&format!("{after}^{{tree}}")),
            before.clone(),
            after.clone(),
            "-".to_string()
        ][..]
    );
    assert_eq!(
        read_or_empty(&h.file("remote.gate")),
        format!("gate --range {before} {after}\n")
    );
    assert_eq!(h.local_calls(), "");
    assert_eq!(h.object_count(), objects, "the push made objects");

    let r = h.push(&["work:refs/heads/fresh", ":refs/heads/develop"], &[]);
    assert_eq!(r.code, 0, "{r:?}");
    let log = pre_push_log(&h);
    assert!(
        log.contains("a new ref") && log.contains("a ref to delete"),
        "{log}"
    );
    assert_eq!(
        h.calls().len(),
        1,
        "new and deleted refs went to the delegate"
    );

    let h = HookRepo::new();
    h.with_remote();
    h.arm();
    let r = h.push(&["work"], &[("FAKE_REMOTE_GATE_RC", "1")]);
    assert_eq!(r.code, 1, "{r:?}");
    assert!(pre_push_log(&h).contains("a changed plugin must have a higher version"));
    let r = h.push(&["work"], &[("FAKE_EXIT", "91")]);
    assert_eq!(r.code, 1, "{r:?}");
    assert!(
        pre_push_log(&h).contains("The delegate failed")
            || pre_push_log(&h).contains("exit code 91")
    );
}

/// H21: a tip from before the delegate existed is checked with the committed HEAD.
#[test]
fn pre_push_checks_an_old_tip_with_the_head_checker() {
    let h = HookRepo::new();
    h.with_remote();
    git(&h.repo(), &["switch", "-q", "--orphan", "old"]);
    for e in fs::read_dir(h.repo()).expect("read") {
        let p = e.expect("entry").path();
        if p.file_name().is_some_and(|n| n != ".git") {
            if p.is_dir() {
                fs::remove_dir_all(&p).expect("rm");
            } else {
                fs::remove_file(&p).expect("rm");
            }
        }
    }
    write(&h.repo(), "old.txt", "old\n");
    git(&h.repo(), &["add", "old.txt"]);
    git(&h.repo(), &["commit", "-q", "-m", "old 1"]);
    git(&h.repo(), &["push", "-q", "origin", "old"]);
    let old1 = h.rev("old");
    write(&h.repo(), "old.txt", "old 2\n");
    git(&h.repo(), &["commit", "-q", "-am", "old 2"]);
    let old2 = h.rev("old");
    git(&h.repo(), &["switch", "-q", "work"]);
    assert!(
        git(&h.repo(), &["ls-tree", "-r", "--name-only", &old2])
            .lines()
            .all(|l| !l.starts_with("scripts/"))
    );
    h.arm();
    let r = h.push(&["old"], &[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert_eq!(h.arg_of("--checker"), h.rev("work"));
    assert_eq!(
        read_or_empty(&h.file("remote.gate")),
        format!("gate --range {old1} {old2}\n")
    );
}

/// H24: an updated annotated tag sends the commits it names.
#[test]
fn pre_push_peels_an_annotated_tag() {
    let h = HookRepo::new();
    h.with_remote();
    let first = h.rev("work^");
    git(&h.repo(), &["tag", "-a", "-m", "v1", "v1", &first]);
    git(&h.repo(), &["push", "-q", "origin", "v1"]);
    let second = h.rev("work");
    git(
        &h.repo(),
        &["tag", "-f", "-a", "-m", "v1 again", "v1", &second],
    );
    h.arm();
    let r = h.push(&["--force", "v1"], &[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert_eq!(h.arg_of("--target"), second);
    assert_eq!(h.arg_of("--need"), first);
    let nonce = h.remote_args()[2].clone();
    let result = read_or_empty(&h.repo().join(format!(".git/hook-logs/{nonce}.result")));
    assert!(
        result.contains(&format!(" before={first} after={second} ")),
        "{result}"
    );
}

/// H25 for pre-push.
#[test]
fn pre_push_binds_the_release_baseline() {
    for which in ["origin/main", "main", "none"] {
        let h = HookRepo::new();
        h.with_remote();
        let base = h.rev("develop");
        match which {
            "origin/main" => git(
                &h.repo(),
                &["update-ref", "refs/remotes/origin/main", &base],
            ),
            "main" => git(&h.repo(), &["branch", "main", &base]),
            _ => String::new(),
        };
        h.arm();
        let r = h.push(&["work"], &[]);
        assert_eq!(r.code, 0, "{which}: {r:?}");
        let want = if which == "none" {
            "-".to_string()
        } else {
            base
        };
        assert_eq!(h.arg_of("--release"), want, "{which}");
        assert_eq!(h.remote_args()[7], want, "{which}");
    }
}

// ---------------------------------------------------------------------------------------
// scripts/dev-setup.sh (H15).

/// Runs this checkout's dev-setup.sh in a fresh clone with a cargo that records its calls.
fn dev_setup(setting: Option<&dyn Fn(&Path) -> String>) -> (Run, String) {
    let tmp = tempfile::tempdir().expect("temp dir");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join(".githooks")).expect("hooks dir");
    write_executable(&repo.join(".githooks/pre-commit"), "#!/usr/bin/env bash\n").expect("hook");
    git(&repo, &["init", "-q", "-b", "main"]);
    if let Some(value) = setting {
        let v = value(tmp.path());
        git(&repo, &["config", "--local", "tasty.hookDelegate", &v]);
    }
    let stubs = Stubs::new();
    let mut cmd = git_env::command("bash");
    cmd.arg(repo_file("scripts/dev-setup.sh"))
        .current_dir(&repo);
    stubs.apply(&mut cmd);
    let r = run(&mut cmd);
    let calls = read_or_empty(&stubs.cargo_calls());
    (r, calls)
}

#[test]
fn dev_setup_skips_the_crate_fetch_only_with_a_usable_delegate() {
    let (r, calls) = dev_setup(None);
    assert_eq!(r.code, 0, "{r:?}");
    assert_eq!(calls, "cargo fetch --locked\n");

    let usable = |d: &Path| {
        let p = d.join("outside/delegate");
        write_executable(&p, "#!/bin/sh\n").expect("delegate");
        p.display().to_string()
    };
    let (r, calls) = dev_setup(Some(&usable));
    assert_eq!(r.code, 0, "{r:?}");
    assert_eq!(calls, "", "{r:?}");
    assert!(r.output.contains("skipping cargo fetch --locked"), "{r:?}");

    let unusable = |d: &Path| {
        write(d, "outside/plain", "not executable\n");
        d.join("outside/plain").display().to_string()
    };
    let (r, calls) = dev_setup(Some(&unusable));
    assert_ne!(r.code, 0, "{r:?}");
    assert_eq!(calls, "", "{r:?}");
    assert!(
        r.output.contains("tasty.hookDelegate cannot be used"),
        "{r:?}"
    );
}
