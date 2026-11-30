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
    assert!(
        read_or_empty(&calls).contains(&format!("--rev {own} ")),
        "{}",
        read_or_empty(&calls)
    );

    let r = install_judge(&["--for"], &cache, &calls);
    assert_eq!(r.code, 1, "{r:?}");
    let r = install_judge(&["--for", "/no/such/dir"], &cache, &calls);
    assert_eq!(r.code, 1, "{r:?}");
}
