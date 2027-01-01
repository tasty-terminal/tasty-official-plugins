//! Pass, violation and undecidable cases of the plugin version check in synthetic git
//! repositories. Nothing depends on the history or shallowness of this repository. Bash, so
//! Unix only; on Windows the cfg leaves the tests out, so a build there is not a test run.
//! Different errors can share an exit code; these tests do not check every failure branch
//! on its own.
//!
//! Ported from tasty tests/plugin_version_bump_channel.rs.

#![cfg(unix)]

mod support;

use std::fs;
use std::path::Path;
use std::process::Command;

use support::{gate_env, git_env};

fn script() -> String {
    support::repo_file("scripts/check-plugin-version-bump.sh")
}

fn run_git(dir: &Path, args: &[&str]) {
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
}

fn write(dir: &Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    fs::create_dir_all(p.parent().expect("parent")).expect("create dir");
    fs::write(&p, body).unwrap_or_else(|e| panic!("write {rel}: {e}"));
}

/// The gate as a child process without the judge, so a test does not depend on whether the
/// person running it installed one. Tests that need the judge use `judged_command`.
fn gate_command(gate: &str, dir: &Path) -> Command {
    let mut cmd = git_env::command("bash");
    cmd.arg(gate)
        .current_dir(dir)
        .env("TASTY_STRIP_CFG_TEST_BIN", "")
        .env("TASTY_JUDGE_CACHE", "/nonexistent/judge-cache");
    cmd
}

fn run(mut cmd: Command, args: &[&str]) -> (i32, String) {
    let out = cmd.args(args).output().expect("run the gate script");
    let run = gate_env::GateRun::from_output(&out);
    (run.code, run.output)
}

/// An explicit missing path, which is not replaced by a default one, reproduces a missing judge.
fn check_without_the_stripper(dir: &Path, args: &[&str]) -> (i32, String) {
    let mut cmd = gate_command(&script(), dir);
    cmd.env("TASTY_STRIP_CFG_TEST_BIN", "/nonexistent/strip-cfg-test");
    run(cmd, args)
}

fn check(dir: &Path, args: &[&str]) -> (i32, String) {
    run(gate_command(&script(), dir), args)
}

const PLUGIN: &str = "crates/tasty-plugin-fixture";

/// A copy of the script with another scan root, to see that every step that uses paths
/// follows the same root.
fn widened_script(d: &Path, root: &str) -> String {
    let src = fs::read_to_string(script()).expect("read the gate script");
    let from = "\nSCAN_ROOT=crates\n";
    assert_eq!(
        src.matches(from).count(),
        1,
        "the scan root must be declared in exactly one place"
    );
    // The helpers that the script reads by relative path are copied too.
    let gate_dir = d.join(".gate");
    fs::create_dir_all(gate_dir.join("lib")).expect("create the copy directory");
    for lib in ["judge-bin.sh", "judge-cache.sh"] {
        fs::copy(
            support::repo_file(&format!("scripts/lib/{lib}")),
            gate_dir.join("lib").join(lib),
        )
        .expect("copy a helper");
    }
    let out = gate_dir.join("widened-gate.sh");
    fs::write(&out, src.replace(from, &format!("\nSCAN_ROOT={root}\n"))).expect("write the copy");
    out.to_string_lossy().into_owned()
}

fn check_with(gate: &str, dir: &Path, args: &[&str]) -> (i32, String) {
    run(gate_command(gate, dir), args)
}

fn seed_repo() -> tempfile::TempDir {
    seed_repo_under("crates")
}

fn plugin_cargo_toml(v: &str) -> String {
    format!("[package]\nname = \"tasty-plugin-fixture\"\nversion = \"{v}\"\nedition = \"2024\"\n")
}

fn init_repo(d: &Path) {
    run_git(d, &["init", "--quiet"]);
    run_git(d, &["config", "user.email", "fixture@example.invalid"]);
    run_git(d, &["config", "user.name", "fixture"]);
    // Keep the user's git hooks out of the synthetic repository.
    run_git(d, &["config", "core.hooksPath", "/dev/null"]);
    run_git(d, &["config", "commit.gpgsign", "false"]);
}

fn seed_repo_under(root: &str) -> tempfile::TempDir {
    let plugin = format!("{root}/tasty-plugin-fixture");
    let tmp = tempfile::tempdir().expect("temp dir");
    let d = tmp.path();
    init_repo(d);
    write(
        d,
        "Cargo.toml",
        &format!("[workspace]\nmembers = [\"{root}/*\"]\n"),
    );
    write(
        d,
        &format!("{plugin}/Cargo.toml"),
        &plugin_cargo_toml("0.1.0"),
    );
    write(
        d,
        &format!("{plugin}/tasty-plugin.toml"),
        "id = \"com.tasty.fixture\"\nversion = \"0.1.0\"\n",
    );
    write(
        d,
        &format!("{plugin}/src/main.rs"),
        "fn main() {\n    let msg = \"a  b\";\n}\n",
    );
    run_git(d, &["add", "-A"]);
    run_git(d, &["commit", "--quiet", "-m", "seed"]);
    tmp
}

fn bump_to(d: &Path, v: &str) {
    write(d, &format!("{PLUGIN}/Cargo.toml"), &plugin_cargo_toml(v));
    write(
        d,
        &format!("{PLUGIN}/tasty-plugin.toml"),
        &format!("id = \"com.tasty.fixture\"\nversion = \"{v}\"\n"),
    );
}

fn commit_all(d: &Path, msg: &str) {
    run_git(d, &["add", "-A"]);
    run_git(d, &["commit", "--quiet", "-m", msg]);
}

/// commit_all, with the files in `raw` stored as their bytes: git add applies the
/// attributes (ident, eol) on the way in, and some cases need what it would change.
fn commit_raw(d: &Path, msg: &str, raw: &[&str]) {
    stage_raw(d, raw);
    run_git(d, &["commit", "--quiet", "-m", msg]);
}

/// git add -A, with the files in `raw` staged as their bytes.
fn stage_raw(d: &Path, raw: &[&str]) {
    run_git(d, &["add", "-A"]);
    for rel in raw {
        let oid = git_out(d, &["hash-object", "-w", "--no-filters", "--", rel]);
        run_git(
            d,
            &[
                "update-index",
                "--cacheinfo",
                &format!("100644,{oid},{rel}"),
            ],
        );
    }
}

/// A change that the original scope does not see must be found in both modes after widening.
#[test]
fn widening_the_left_side_moves_both_modes() {
    let tmp = seed_repo_under("extra");
    let d = tmp.path();
    let changed = "extra/tasty-plugin-fixture/src/main.rs";
    write(d, changed, "fn main() {\n    let msg = \"changed\";\n}\n");
    commit_all(d, "feat(fixture): change behaviour");

    let (base_code, base_text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(
        base_code, 0,
        "extra is checked before widening, so the effect cannot be compared:\n{base_text}"
    );
    assert!(
        base_text.contains("0 judged"),
        "nothing should be judged before widening:\n{base_text}"
    );

    let gate = widened_script(d, "extra");
    let (code, text) = check_with(&gate, d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(
        code, 1,
        "--range did not check the added directory:\n{text}"
    );
    assert!(
        text.contains("src/main.rs"),
        "does not name the file:\n{text}"
    );

    write(
        d,
        changed,
        "fn main() {\n    let msg = \"changed twice\";\n}\n",
    );
    run_git(d, &["add", "-A"]);
    let (staged_code, staged_text) = check_with(&gate, d, &["--staged"]);
    assert_eq!(
        staged_code, 1,
        "--staged did not check the added directory:\n{staged_text}"
    );
}

#[test]
fn a_content_change_without_a_bump_is_rejected() {
    let tmp = seed_repo();
    let d = tmp.path();
    write(
        d,
        &format!("{PLUGIN}/src/main.rs"),
        "fn main() {\n    let msg = \"changed\";\n}\n",
    );
    commit_all(d, "feat(fixture): change behaviour");

    let (code, text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(code, 1, "a change that needs a bump passed:\n{text}");
    assert!(
        text.contains("the version did not go up"),
        "the reason is missing:\n{text}"
    );
    assert!(text.contains("src/main.rs"), "the file is missing:\n{text}");
}

#[test]
fn the_same_change_with_a_bump_passes() {
    let tmp = seed_repo();
    let d = tmp.path();
    write(
        d,
        &format!("{PLUGIN}/src/main.rs"),
        "fn main() {\n    let msg = \"changed\";\n}\n",
    );
    bump_to(d, "0.1.1");
    commit_all(d, "feat(fixture): change behaviour + bump");

    let (code, text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(code, 0, "blocked after a bump:\n{text}");
    assert!(
        text.contains("pass"),
        "a pass with a target is not called a pass:\n{text}"
    );
    assert!(
        text.contains("1 judged"),
        "the judged count is not 1 (the gate may not have looked at the change):\n{text}"
    );
}

#[test]
fn a_formatting_only_change_needs_no_bump() {
    let tmp = seed_repo();
    let d = tmp.path();
    // Only formatting differs; the spaces inside the string stay.
    write(
        d,
        &format!("{PLUGIN}/src/main.rs"),
        "fn  main( )\n{\n        let  msg =   \"a  b\" ;\n}\n",
    );
    commit_all(d, "style(fixture): reformat");

    let (code, text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(code, 0, "asked for a bump on a formatting change:\n{text}");
    assert!(
        text.contains("0 judged"),
        "the formatting change was judged:\n{text}"
    );
    // The changed file count tells "nothing changed" from "left out".
    assert!(
        text.contains("of 1 changed files under crates"),
        "the changed file count is missing:\n{text}"
    );
}

#[test]
fn a_literal_only_change_is_not_swallowed_by_normalization() {
    let tmp = seed_repo();
    let d = tmp.path();
    // Spaces inside a string must not be removed by the formatting step.
    write(
        d,
        &format!("{PLUGIN}/src/main.rs"),
        "fn main() {\n    let msg = \"ab\";\n}\n",
    );
    commit_all(d, "fix(fixture): collapse the literal");

    let (code, text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(
        code, 1,
        "a space change inside a string literal was normalized away (false negative):\n{text}"
    );
}

/// The check of a commit that changes main.rs of the fixture plugin from `before` to
/// `after`, without the judge.
fn main_rs_changed(before: &str, after: &str) -> (i32, String) {
    let tmp = seed_repo();
    let d = tmp.path();
    let main = format!("{PLUGIN}/src/main.rs");
    write(d, &main, before);
    run_git(d, &["add", "-A"]);
    // The state before may be the seed itself, so it is no commit of its own.
    run_git(d, &["commit", "--quiet", "--amend", "-m", "seed"]);
    write(d, &main, after);
    commit_all(d, "chore(fixture): the state after");
    check(d, &["--range", "HEAD^", "HEAD"])
}

/// Line, block (nested too) and doc comments are not built, so adding, removing or changing
/// one asks for no bump, also at the end of a code line and when the line count changes.
#[test]
fn a_comment_only_change_needs_no_bump() {
    let code = "fn main() {\n    let msg = \"a  b\";\n}\n";
    let cases = [
        (
            "a line comment",
            code.replace("    let", "    // why\n    let"),
        ),
        (
            "a comment after code",
            code.replace("\";\n", "\"; // it's \"open\n"),
        ),
        ("a block comment", format!("/* one\n   two */\n{code}")),
        (
            "a block comment inside a line",
            code.replace("msg =", "msg /* m */ ="),
        ),
        (
            "a block comment before code on its last line",
            code.replace("    let", "    /* one\n    two */ let"),
        ),
        (
            "a nested block comment",
            format!("/* a /* \" */ b */\n{code}"),
        ),
        ("an outer doc comment", format!("/// Runs.\n{code}")),
        ("an inner doc comment", format!("//! The plugin.\n\n{code}")),
        (
            "a block doc comment",
            format!("/** Runs.\n * It. */\n{code}"),
        ),
        ("a CR LF line comment", format!("// one\r\n{code}")),
    ];
    let mut failures = Vec::new();
    for (what, with) in &cases {
        let reworded = with
            .replace("why", "because")
            .replace("one", "1")
            .replace("Runs", "Starts");
        for (how, before, after) in [
            ("added", code, with.as_str()),
            ("removed", with.as_str(), code),
            ("reworded", with.as_str(), reworded.as_str()),
        ] {
            if before == after {
                continue;
            }
            let (rc, text) = main_rs_changed(before, after);
            if rc != 0 || !text.contains("0 judged") {
                failures.push(format!("{what} {how}: exit {rc}\n{text}"));
            }
        }
    }
    assert_cases(failures);
}

/// What is built still counts: code next to a changed comment, the text of a string that
/// looks like a comment, and a doc attribute, which is no comment.
#[test]
fn a_change_that_only_looks_like_a_comment_demands_a_bump() {
    let f = |body: &str| format!("fn main() {{\n    {body}\n}}\n");
    let cases = [
        (
            "code and a comment",
            f("let n = 1; // one"),
            f("let n = 2; // two"),
        ),
        (
            "code after a block comment",
            f("/* n */ let n = 1;"),
            f("/* n */ let n = 2;"),
        ),
        (
            "// in a string",
            f("let u = \"http://a\";"),
            f("let u = \"http://b\";"),
        ),
        (
            "/* in a raw string",
            f("let u = r#\"/* \"x\" */\"#;"),
            f("let u = r#\"/* \"y\" */\"#;"),
        ),
        (
            "// in a string over several lines",
            f("let u = \"a\n// x\n\";"),
            f("let u = \"a\n// y\n\";"),
        ),
        (
            "a string after a quote character",
            f("let q = '\"'; let u = \"//a\";"),
            f("let q = '\"'; let u = \"//b\";"),
        ),
        (
            "a doc attribute",
            format!("#[doc = \"one\"]\n{}", f("")),
            format!("#[doc = \"two\"]\n{}", f("")),
        ),
    ];
    let mut failures = Vec::new();
    for (what, before, after) in &cases {
        let (rc, text) = main_rs_changed(before, after);
        if rc != 1 || !text.contains("src/main.rs") {
            failures.push(format!("{what}: exit {rc}\n{text}"));
        }
    }
    assert_cases(failures);
}

/// A file whose tokens cannot be read to the end keeps its comments, and the check says so.
#[test]
fn a_comment_change_in_a_file_that_cannot_be_read_demands_a_bump() {
    let (code, text) = main_rs_changed(
        "// one\nfn main() {}\n/* open\n",
        "// two\nfn main() {}\n/* open\n",
    );
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("cannot read the comments of crates/tasty-plugin-fixture/src/main.rs"),
        "does not say that the comments are compared:\n{text}"
    );
}

/// The text of a Rust file read with include_str! ships with its comments.
#[test]
fn a_comment_change_in_a_rust_file_read_as_text_demands_a_bump() {
    let tmp = seed_repo();
    let d = tmp.path();
    let text_rs = format!("{PLUGIN}/src/sample.rs");
    write(
        d,
        &format!("{PLUGIN}/src/main.rs"),
        "fn main() {\n    let msg = include_str!(\"sample.rs\");\n}\n",
    );
    write(d, &text_rs, "// one\nfn sample() {}\n");
    commit_all(d, "chore(fixture): the state before");
    write(d, &text_rs, "// two\nfn sample() {}\n");
    commit_all(d, "docs(fixture): reword a comment");

    let (code, text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(code, 1, "a comment that ships passed:\n{text}");
    assert!(text.contains("src/sample.rs"), "{text}");
}

/// The check of a commit that changes only the comment of `changed`, a Rust file of the
/// workspace fixture that starts with a line comment, in a tree that also holds `files`.
fn comment_changed(files: &[(&str, &str)], changed: &str, code: &str) -> (i32, String) {
    let tmp = seed_workspace();
    let d = tmp.path();
    for (path, body) in files {
        write(d, path, body);
    }
    write(d, changed, &format!("// one\n{code}"));
    commit_all(d, "chore(fixture): the state before");
    write(d, changed, &format!("// two\n{code}"));
    commit_all(d, "docs(fixture): reword a comment");
    check(d, &["--range", "HEAD^", "HEAD"])
}

/// The check of a commit that changes only the comment of src/sample.rs of the fixture
/// plugin, whose main.rs is `main` and whose src/ holds the links `(name, target)`.
fn linked_sample_comment_changed(main: &str, links: &[(&str, &str)]) -> (i32, String) {
    let tmp = seed_repo();
    let d = tmp.path();
    let sample = format!("{PLUGIN}/src/sample.rs");
    write(d, &format!("{PLUGIN}/src/main.rs"), main);
    write(d, &sample, "// one\nfn sample() {}\n");
    for (name, target) in links {
        let link = d.join(PLUGIN).join("src").join(name);
        std::os::unix::fs::symlink(target, link).expect("link");
    }
    commit_all(d, "chore(fixture): the state before");
    write(d, &sample, "// two\nfn sample() {}\n");
    commit_all(d, "docs(fixture): reword a comment");
    check(d, &["--range", "HEAD^", "HEAD"])
}

/// An include_str! path that goes through a link reads the file the link leads to, whatever
/// the link is called. A link that leads to no file of the tree may stand for any.
#[test]
fn a_comment_change_in_a_rust_file_read_through_a_link_demands_a_bump() {
    let mut failures = Vec::new();
    for (what, path, links) in [
        ("a link", "alias.rs", vec![("alias.rs", "sample.rs")]),
        (
            "a link with another extension",
            "alias.txt",
            vec![("alias.txt", "sample.rs")],
        ),
        (
            "a link to a link",
            "alias.rs",
            vec![("alias.rs", "mid.rs"), ("mid.rs", "sample.rs")],
        ),
        (
            "a link to a directory",
            "dir/sample.rs",
            vec![("dir", "../src")],
        ),
        (
            "a link out of the repository",
            "alias.rs",
            vec![("alias.rs", "/nowhere/sample.rs")],
        ),
    ] {
        let main = format!("fn main() {{\n    let _ = include_str!(\"{path}\");\n}}\n");
        let (code, text) = linked_sample_comment_changed(&main, &links);
        if code != 1 || !text.contains("src/sample.rs") {
            failures.push(format!("{what}: exit {code}\n{text}"));
        }
    }
    assert_cases(failures);
}

/// A link that no include_str! reads does not keep the comments of the file it leads to, nor
/// of any other.
#[test]
fn a_comment_change_next_to_a_link_that_no_include_reads_needs_no_bump() {
    let (code, text) = linked_sample_comment_changed(
        "fn main() {\n    let _ = include_str!(\"main.rs\");\n}\n",
        &[("alias.rs", "sample.rs"), ("gone.rs", "/nowhere/x.rs")],
    );
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("0 judged"), "{text}");
}

/// The crate that holds the include_str! call did not change: only the file of the path
/// dependency that it reads did.
#[test]
fn a_comment_change_in_a_dependency_file_read_by_an_unchanged_plugin_demands_a_bump() {
    let (code, text) = comment_changed(
        &[(
            &format!("{PLUGIN}/src/main.rs"),
            "fn main() {\n    let _ = include_str!(\"../../tasty-shared/src/sample.rs\");\n}\n",
        )],
        "crates/tasty-shared/src/sample.rs",
        "fn sample() {}\n",
    );
    assert_eq!(code, 1, "a comment that ships passed:\n{text}");
    assert!(text.contains("tasty-shared/src/sample.rs"), "{text}");
}

/// A path that a macro builds may name any Rust file, so comments count. The last piece of a
/// concat! rules that out only as a plain string with another extension.
#[test]
fn a_comment_change_next_to_a_macro_built_include_demands_a_bump() {
    let mut failures = Vec::new();
    for arg in [
        "concat!(\"sample\", \".rs\")",
        "concat!(\"sample.\", \"rs\")",
        "concat!(\"sample\", \".rs\" /* \".toml\" */)",
        "concat!(\"sample.toml\", ext!())",
        "path!(\"sample.toml\")",
    ] {
        let (code, text) = comment_changed(
            &[(
                &format!("{PLUGIN}/src/main.rs"),
                &format!("fn main() {{\n    let _ = include_str!({arg});\n}}\n"),
            )],
            &format!("{PLUGIN}/src/sample.rs"),
            "fn sample() {}\n",
        );
        if code != 1
            || !text.contains("changed:\n      crates/tasty-plugin-fixture/src/sample.rs")
            || !text
                .contains("cannot tell which file crates/tasty-plugin-fixture/src/main.rs line 2")
        {
            failures.push(format!("{arg}: exit {code}\n{text}"));
        }
    }
    assert_cases(failures);
}

/// Calls in other crates do not keep the comments of a file they do not read: a file name in
/// a comment is no call, a concat! that ends in .toml names no Rust file, and a call in a
/// doc attribute or below tests/ does not ship.
#[test]
fn a_comment_change_in_a_file_that_no_include_reads_needs_no_bump() {
    let main_rs = format!("{PLUGIN}/src/main.rs");
    let mut failures = Vec::new();
    for (what, path, body) in [
        (
            "the name in a comment",
            "crates/tasty-lonely/src/lib.rs",
            "// Unlike main.rs, and crates/tasty-plugin-fixture/src/main.rs.\n\
             pub const T: &str = include_str!(\"../lang/en.toml\");\n",
        ),
        (
            "a file of the same name",
            "crates/tasty-lonely/src/lib.rs",
            "pub const T: &str = include_str!(\"main.rs\");\n",
        ),
        (
            "a concat! that ends in .toml",
            "crates/tasty-lonely/src/lib.rs",
            "macro_rules! lang {\n    ($c:literal) => {\n        \
             include_str!(concat!(\n            \"../lang/\",\n            $c,\n            \".toml\",\n        ))\n    };\n}\n",
        ),
        (
            "a call in a doc attribute",
            "crates/tasty-lonely/src/lib.rs",
            "#[doc = include_str!(concat!(\"a\", \".rs\"))]\npub fn a() {}\n",
        ),
        (
            "a call below tests/",
            "crates/tasty-lonely/tests/it.rs",
            "const T: &str = include_str!(concat!(\"a\", \".rs\"));\n",
        ),
    ] {
        let (code, text) = comment_changed(&[(path, body)], &main_rs, "fn main() {}\n");
        if code != 0 || !text.contains("0 judged") {
            failures.push(format!("{what}: exit {code}\n{text}"));
        }
    }
    assert_cases(failures);
}

#[test]
fn a_docs_only_file_outside_the_build_output_needs_no_bump() {
    let tmp = seed_repo();
    let d = tmp.path();
    write(d, &format!("{PLUGIN}/README.md"), "more notes\n");
    commit_all(d, "docs(fixture): add a readme");

    let (code, text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(
        code, 0,
        "asked for a bump on a file outside the output:\n{text}"
    );
    assert!(text.contains("0 judged"), "{text}");
}

/// With nothing to judge the exit code is 0, but nothing was checked, so the output must not
/// read as a pass.
#[test]
fn zero_judged_targets_read_as_none_not_as_a_pass() {
    let tmp = seed_repo();
    let d = tmp.path();
    write(d, &format!("{PLUGIN}/README.md"), "more notes\n");
    commit_all(d, "docs(fixture): add a readme");

    let (code, text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(code, 0, "a commit with nothing to judge is normal:\n{text}");
    assert!(text.contains("nothing to judge"), "{text}");
    assert!(
        !text.contains("pass"),
        "0 judged was called a pass:\n{text}"
    );
}

#[test]
fn staged_mode_sees_the_index_before_a_commit_exists_for_it() {
    let tmp = seed_repo();
    let d = tmp.path();
    write(
        d,
        &format!("{PLUGIN}/src/main.rs"),
        "fn main() {\n    let msg = \"staged\";\n}\n",
    );
    run_git(d, &["add", "-A"]);

    let (code, text) = check(d, &["--staged"]);
    assert_eq!(
        code, 1,
        "a staged change without a bump was not found:\n{text}"
    );

    bump_to(d, "0.1.1");
    run_git(d, &["add", "-A"]);
    let (code, text) = check(d, &["--staged"]);
    assert_eq!(code, 0, "blocked after a staged bump:\n{text}");
    assert!(text.contains("1 judged"), "{text}");
}

#[test]
fn a_new_plugin_has_nothing_to_bump_from() {
    let tmp = seed_repo();
    let d = tmp.path();
    let other = "crates/tasty-plugin-newcomer";
    write(
        d,
        &format!("{other}/Cargo.toml"),
        "[package]\nname = \"tasty-plugin-newcomer\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write(
        d,
        &format!("{other}/tasty-plugin.toml"),
        "id = \"com.tasty.newcomer\"\nversion = \"0.1.0\"\n",
    );
    write(d, &format!("{other}/src/main.rs"), "fn main() {}\n");
    commit_all(d, "feat(newcomer): add a plugin");

    let (code, text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(
        code, 0,
        "asked to bump the first version of a new plugin:\n{text}"
    );
}

#[test]
fn a_version_that_goes_down_is_undecidable_not_a_pass() {
    // A lower version cannot be told from a wrong range, so it is a measurement failure.
    // Both possible causes must be named.
    let tmp = seed_repo();
    let d = tmp.path();
    bump_to(d, "0.1.5");
    commit_all(d, "chore(fixture): move to 0.1.5");
    write(
        d,
        &format!("{PLUGIN}/src/main.rs"),
        "fn main() {\n    let msg = \"down\";\n}\n",
    );
    bump_to(d, "0.1.4");
    commit_all(d, "feat(fixture): change with a lower version");

    let (code, text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(
        code, 2,
        "the version went down but this is not undecidable:\n{text}"
    );
    assert!(
        text.contains("the start of this range is newer than its end"),
        "the lowered plugin is not named:\n{text}"
    );
    assert!(
        text.contains("you are behind") && text.contains("lowered on purpose"),
        "only one of the two causes is named:\n{text}"
    );
    assert!(
        !text.contains("the version did not go up"),
        "a lowered version was reported as not raised, which invites a bump:\n{text}"
    );
}

#[test]
fn a_version_change_alone_is_not_evidence_that_the_artifact_changed() {
    // Counting a version-only revert as content would ask for another bump in a loop.
    let tmp = seed_repo();
    let d = tmp.path();
    bump_to(d, "0.1.5");
    commit_all(d, "chore(fixture): move to 0.1.5");
    bump_to(d, "0.1.4");
    commit_all(d, "revert(fixture): put the value back");

    let (code, text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(
        code, 0,
        "asked for another bump after a value revert:\n{text}"
    );
    assert!(
        text.contains("0 judged"),
        "the version line itself made a target:\n{text}"
    );
}

#[test]
fn the_rest_of_the_manifest_is_still_content() {
    // Leaving out the version line must not leave out the whole manifest.
    let tmp = seed_repo();
    let d = tmp.path();
    write(
        d,
        &format!("{PLUGIN}/Cargo.toml"),
        &format!(
            "{}\n[features]\ndefault = [\"extra\"]\nextra = []\n",
            plugin_cargo_toml("0.1.0")
        ),
    );
    commit_all(d, "feat(fixture): turn on a feature");

    let (code, text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(
        code, 1,
        "a line other than the version changed but it passed:\n{text}"
    );
    assert!(text.contains("Cargo.toml"), "the file is missing:\n{text}");
}

#[test]
fn a_non_git_directory_is_undecidable_not_a_pass() {
    let tmp = tempfile::tempdir().expect("temp dir");
    let (code, text) = check(tmp.path(), &["--range", "HEAD^", "HEAD"]);
    assert_eq!(
        code, 2,
        "outside git the exit code is not undecidable; 0 would count undecidable as a pass:\n{text}"
    );
    assert!(text.contains("undecidable"), "{text}");
}

#[test]
fn a_missing_rev_is_undecidable_not_a_pass() {
    let tmp = seed_repo();
    let (code, text) = check(tmp.path(), &["--range", "deadbeefdeadbeef", "HEAD"]);
    assert_eq!(
        code, 2,
        "a missing rev (as in a shallow clone) is not undecidable:\n{text}"
    );
    assert!(
        text.contains("shallow"),
        "the shallow hint is missing:\n{text}"
    );
}

#[test]
fn the_first_commit_has_no_baseline_and_says_so() {
    let tmp = tempfile::tempdir().expect("temp dir");
    let d = tmp.path();
    init_repo(d);
    write(d, "Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n");
    write(
        d,
        &format!("{PLUGIN}/tasty-plugin.toml"),
        "id = \"com.tasty.fixture\"\nversion = \"0.1.0\"\n",
    );
    run_git(d, &["add", "-A"]);

    let (code, text) = check(d, &["--staged"]);
    assert_eq!(code, 0, "blocked on the first commit:\n{text}");
    assert!(
        text.contains("first commit"),
        "the output does not say it is the first commit, so it reads like a silent pass:\n{text}"
    );
}

/// Only an unborn HEAD is a first commit. A --base that names no object is undecidable.
#[test]
fn a_base_that_names_no_commit_is_undecidable_not_a_first_commit() {
    let tmp = seed_repo();
    let d = tmp.path();
    write(
        d,
        &format!("{PLUGIN}/src/main.rs"),
        "fn main() {\n    let msg = \"staged\";\n}\n",
    );
    run_git(d, &["add", "-A"]);

    let (code, text) = check(
        d,
        &[
            "--staged",
            "--base",
            "0123456789012345678901234567890123456789",
        ],
    );
    assert_eq!(code, 2, "{text}");
    assert!(!text.contains("first commit"), "{text}");
    assert!(text.contains("cannot find the --base rev"), "{text}");
}

/// Staged mode compares the whole base..index difference: a change committed after the base
/// still counts when only an unrelated file is staged on top of it.
#[test]
fn staged_mode_lists_the_changes_between_the_base_and_the_index() {
    let tmp = seed_repo();
    let d = tmp.path();
    let base = {
        let out = git_env::command("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(d)
            .output()
            .expect("rev-parse");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    write(
        d,
        &format!("{PLUGIN}/src/main.rs"),
        "fn main() {\n    let msg = \"committed\";\n}\n",
    );
    commit_all(d, "change the plugin without a bump");
    write(d, "notes.md", "unrelated\n");
    run_git(d, &["add", "-A"]);

    let (code, text) = check(d, &["--staged", "--base", &base]);
    assert_eq!(
        code, 1,
        "the committed change after the base was not listed:\n{text}"
    );
    assert!(
        text.contains("crates/tasty-plugin-fixture: shipped content changed"),
        "{text}"
    );
}

#[test]
fn crates_that_disagree_on_the_edition_are_undecidable() {
    let tmp = seed_repo();
    let d = tmp.path();
    write(
        d,
        "crates/other/Cargo.toml",
        "[package]\nname = \"other\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(
        d,
        &format!("{PLUGIN}/src/main.rs"),
        "fn main() {\n    let msg = \"changed\";\n}\n",
    );
    commit_all(d, "feat(fixture): change behaviour");

    let (code, text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(code, 2, "two editions must be undecidable:\n{text}");
    assert!(text.contains("must declare one edition"), "{text}");
    assert!(text.contains("2021") && text.contains("2024"), "{text}");
}

// Whether the judge is stale comes from its --check-fresh exit code. A stale judge is not used,
// test-only code is then compared too, and the gate says so. These tests check the exit code
// contract; the fingerprint itself is tested in tasty.

fn plant_judge(d: &Path, fresh: bool) {
    let bin = d.join("target/debug/strip-cfg-test");
    let body = if fresh {
        "#!/bin/sh\nexit 0\n"
    } else {
        "#!/bin/sh\n[ \"$1\" = \"--check-fresh\" ] && exit 1\nexit 0\n"
    };
    support::write_executable(&bin, body).expect("stub judge");
}

#[test]
fn a_judge_that_reports_itself_stale_is_announced_and_widens() {
    let tmp = seed_repo();
    let d = tmp.path();
    plant_judge(d, false);
    let (_, text) = check(d, &["--staged"]);
    assert!(
        text.contains("was not built from the current source"),
        "a judge not built from the current source was used without a notice:\n{text}"
    );
    assert!(
        text.contains("bash scripts/install-judge.sh"),
        "does not say what to do:\n{text}"
    );
}

#[test]
fn a_judge_that_reports_itself_fresh_is_not_called_stale() {
    let tmp = seed_repo();
    let d = tmp.path();
    plant_judge(d, true);
    let (_, text) = check(d, &["--staged"]);
    assert!(
        !text.contains("was not built from the current source"),
        "a judge built from the current source was called stale:\n{text}"
    );
}

/// Real manifests that cargo tree can read, with one crate the plugin links and one it does not.
fn seed_workspace() -> tempfile::TempDir {
    seed_workspace_under("crates")
}

fn seed_workspace_under(root: &str) -> tempfile::TempDir {
    let plugin = format!("{root}/tasty-plugin-fixture");
    let tmp = tempfile::tempdir().expect("temp dir");
    let d = tmp.path();
    init_repo(d);

    write(
        d,
        "Cargo.toml",
        &format!(
            "[workspace]\nresolver = \"2\"\n\
             members = [\"{root}/tasty-plugin-fixture\", \"{root}/tasty-shared\", \"{root}/tasty-lonely\"]\n"
        ),
    );
    write(
        d,
        &format!("{plugin}/Cargo.toml"),
        &format!(
            "{}[dependencies]\ntasty-shared = {{ path = \"../tasty-shared\" }}\n",
            plugin_cargo_toml("0.1.0")
        ),
    );
    write(
        d,
        &format!("{plugin}/tasty-plugin.toml"),
        "id = \"com.tasty.fixture\"\nversion = \"0.1.0\"\n",
    );
    write(
        d,
        &format!("{plugin}/src/main.rs"),
        "fn main() {\n    tasty_shared::greet();\n}\n",
    );
    for c in ["tasty-shared", "tasty-lonely"] {
        write(
            d,
            &format!("{root}/{c}/Cargo.toml"),
            &format!("[package]\nname = \"{c}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
        );
        write(
            d,
            &format!("{root}/{c}/src/lib.rs"),
            "pub fn greet() {\n    let _ = 1;\n}\n",
        );
    }
    run_git(d, &["add", "-A"]);
    run_git(d, &["commit", "--quiet", "-m", "seed"]);
    tmp
}

/// The plugin roster that only shared crate changes build must follow the widened root too.
#[test]
fn widening_the_left_side_moves_the_plugin_roster() {
    let tmp = seed_workspace_under("extra");
    let d = tmp.path();
    write(
        d,
        "extra/tasty-shared/src/lib.rs",
        "pub fn greet() {\n    let _ = 2;\n}\n",
    );
    commit_all(d, "fix(shared): change behaviour");

    let (base_code, base_text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(
        base_code, 0,
        "extra is checked before widening, so the effect cannot be compared:\n{base_text}"
    );

    let gate = widened_script(d, "extra");
    let (code, text) = check_with(&gate, d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(
        code, 1,
        "the plugin under the widened root is not in the roster; check the manifest lookup:\n{text}"
    );
    assert!(
        text.contains("tasty-shared/src/lib.rs"),
        "does not name the file:\n{text}"
    );
}

#[test]
fn a_change_in_a_linked_workspace_crate_demands_a_bump() {
    let tmp = seed_workspace();
    let d = tmp.path();
    write(
        d,
        "crates/tasty-shared/src/lib.rs",
        "pub fn greet() {\n    let _ = 2;\n}\n",
    );
    commit_all(d, "fix(shared): change behaviour");

    let (code, text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(
        code, 1,
        "a linked crate changed but no bump was asked for:\n{text}"
    );
    assert!(
        text.contains("tasty-shared/src/lib.rs"),
        "the file is missing:\n{text}"
    );
}

#[test]
fn a_change_in_an_unlinked_workspace_crate_does_not() {
    let tmp = seed_workspace();
    let d = tmp.path();
    write(
        d,
        "crates/tasty-lonely/src/lib.rs",
        "pub fn greet() {\n    let _ = 2;\n}\n",
    );
    commit_all(d, "fix(lonely): change behaviour");

    let (code, text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(code, 0, "a crate no plugin links asked for a bump:\n{text}");
}

// Path dependencies outside the workspace are in scope too. These synthetic tests have no real
// judge, so they do not check that test-only changes in such a dependency are left out.

/// The path dependencies under the root are excluded so they do not become members.
fn seed_vendored_workspace() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("temp dir");
    let d = tmp.path();
    init_repo(d);
    write(
        d,
        "Cargo.toml",
        "[workspace]\nresolver = \"2\"\n\
         members = [\"crates/tasty-plugin-fixture\"]\n\
         exclude = [\"vendor/upstream\", \"vendor/orphan\"]\n",
    );
    write(
        d,
        &format!("{PLUGIN}/Cargo.toml"),
        &format!(
            "{}[dependencies]\nupstream = {{ path = \"../../vendor/upstream\" }}\n",
            plugin_cargo_toml("0.1.0")
        ),
    );
    write(
        d,
        &format!("{PLUGIN}/tasty-plugin.toml"),
        "id = \"com.tasty.fixture\"\nversion = \"0.1.0\"\n",
    );
    write(
        d,
        &format!("{PLUGIN}/src/main.rs"),
        "fn main() {\n    upstream::greet();\n}\n",
    );
    for c in ["upstream", "orphan"] {
        write(
            d,
            &format!("vendor/{c}/Cargo.toml"),
            &format!("[package]\nname = \"{c}\"\nversion = \"0.1.0\"\nedition = \"2018\"\n"),
        );
        write(
            d,
            &format!("vendor/{c}/src/lib.rs"),
            "pub fn greet() {\n    let _ = 1;\n}\n\n#[cfg(test)]\nmod t {\n    #[test]\n    fn probe() {\n        assert_eq!(1, 1);\n    }\n}\n",
        );
    }
    run_git(d, &["add", "-A"]);
    run_git(d, &["commit", "--quiet", "-m", "seed"]);
    tmp
}

#[test]
fn a_change_in_a_linked_path_dependency_outside_the_workspace_demands_a_bump() {
    let tmp = seed_vendored_workspace();
    let d = tmp.path();
    write(
        d,
        "vendor/upstream/src/lib.rs",
        "pub fn greet() {\n    let _ = 2;\n}\n\n#[cfg(test)]\nmod t {\n    #[test]\n    fn probe() {\n        assert_eq!(1, 1);\n    }\n}\n",
    );
    run_git(d, &["add", "-A"]);

    let (code, text) = check(d, &["--staged"]);
    assert_eq!(
        code, 1,
        "a path dependency outside the workspace changed but no bump was asked for:\n{text}"
    );
    assert!(
        text.contains("vendor/upstream/src/lib.rs"),
        "the file is missing:\n{text}"
    );

    run_git(
        d,
        &["commit", "--quiet", "-m", "fix(upstream): change behaviour"],
    );
    let (code, text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(code, 1, "--range did not find the outside change:\n{text}");
}

/// A build input of a linked path dependency outside the workspace whose name git quotes
/// stops the check, on the index (staged) and on a commit (range). The quoted line of a
/// build.rs or a Cargo.toml ends in a quote and matches no build input pattern, so only the
/// -z list brings in the path dependency for it. Every input is run in both modes and reported.
#[test]
fn a_quoted_name_in_a_linked_path_dependency_is_undecidable() {
    let mut failures = Vec::new();
    for (path, body) in [
        ("vendor/upstream/src/a\"b.rs", "pub fn quoted() {}\n"),
        ("vendor/upstream/a\"b/build.rs", "fn main() {}\n"),
        (
            "vendor/upstream/a\"b/Cargo.toml",
            "[package]\nname = \"quoted\"\nversion = \"0.1.0\"\n",
        ),
    ] {
        let tmp = seed_vendored_workspace();
        let d = tmp.path();
        write(d, path, body);
        run_git(d, &["add", "-A"]);
        let want = format!(
            "{path} changed in the path dependency vendor/upstream, but git prints its name quoted"
        );
        let mut wrong = Vec::new();
        let (code, text) = check(d, &["--staged"]);
        if code != 2 || !text.contains(&want) {
            wrong.push(format!("staged: got exit {code}:\n{text}"));
        }
        commit_all(d, "feat(upstream): add a file with a quote in its name");
        let (code, text) = check(d, &["--range", "HEAD^", "HEAD"]);
        if code != 2 || !text.contains(&want) {
            wrong.push(format!("range: got exit {code}:\n{text}"));
        }
        if !wrong.is_empty() {
            failures.push(format!(
                "{path}: want exit 2 with {want:?}\n{}",
                wrong.join("\n")
            ));
        }
    }
    assert_cases(failures);
}

#[test]
fn a_change_in_an_unlinked_path_dependency_outside_the_workspace_does_not() {
    let tmp = seed_vendored_workspace();
    let d = tmp.path();
    write(
        d,
        "vendor/orphan/src/lib.rs",
        "pub fn greet() {\n    let _ = 2;\n}\n",
    );
    commit_all(d, "fix(orphan): change behaviour");

    let (code, text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(code, 0, "a copy no plugin links asked for a bump:\n{text}");
}

fn path_with(stub: &Path) -> String {
    format!(
        "{}:{}",
        stub.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

#[test]
fn an_unreadable_member_roster_is_undecidable_and_says_why() {
    const MARK: &str = "zz-cargo-metadata-died-here";
    let tmp = seed_vendored_workspace();
    let d = tmp.path();
    write(
        d,
        "vendor/upstream/src/lib.rs",
        "pub fn greet() {\n    let _ = 2;\n}\n",
    );
    commit_all(d, "fix(upstream): change behaviour");

    let stub = tempfile::tempdir().expect("stub dir");
    support::write_executable(
        &stub.path().join("cargo"),
        // tree succeeds so that no other error comes before the metadata failure.
        format!(
            "#!/bin/sh\nif [ \"$1\" = metadata ]; then echo {MARK} >&2; exit 101; fi\nexec \"{real}\" \"$@\"\n",
            real = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into())
        ),
    )
    .expect("write the stub");

    let mut cmd = gate_command(&script(), d);
    cmd.env("PATH", path_with(stub.path()));
    let (code, text) = run(cmd, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(
        code, 2,
        "the member roster was unreadable but this is not undecidable:\n{text}"
    );
    assert!(text.contains("cargo metadata failed"), "{text}");
    assert!(text.contains(MARK), "cargo's stderr is missing:\n{text}");
}

/// The closure runs in a subshell; its failure must reach the outer script.
#[test]
fn an_unreadable_dependency_closure_is_undecidable_and_says_why() {
    const MARK: &str = "zz-cargo-tree-died-here";
    let tmp = seed_workspace();
    let d = tmp.path();
    write(
        d,
        "crates/tasty-shared/src/lib.rs",
        "pub fn greet() {\n    let _ = 2;\n}\n",
    );
    commit_all(d, "fix(shared): change behaviour");

    let stub = tempfile::tempdir().expect("stub dir");
    support::write_executable(
        &stub.path().join("cargo"),
        format!("#!/bin/sh\nif [ \"$1\" = tree ]; then echo {MARK} >&2; exit 101; fi\nexit 0\n"),
    )
    .expect("write the stub");

    let mut cmd = gate_command(&script(), d);
    cmd.env("PATH", path_with(stub.path()));
    let (code, text) = run(cmd, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(
        code, 2,
        "the closure was unreadable but this is not undecidable; 0 would let a linked change pass:\n{text}"
    );
    assert!(text.contains("cargo tree failed"), "{text}");
    assert!(text.contains(MARK), "cargo's stderr is missing:\n{text}");
}

#[test]
fn a_missing_shipping_judge_widens_and_says_so() {
    let tmp = seed_repo();
    let d = tmp.path();
    write(
        d,
        &format!("{PLUGIN}/src/main.rs"),
        "fn main() {\n    let msg = \"changed\";\n}\n",
    );
    commit_all(d, "feat(fixture): change behaviour");

    let (code, text) = check(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("cannot narrow to shipped code"),
        "does not say the check got wider:\n{text}"
    );
}

#[test]
fn without_the_stripper_a_test_only_change_is_told_to_bump_and_that_is_deliberate() {
    // pre-commit also runs in a new clone without the judge. Then the raw text is compared and
    // a test change asks for a bump too. A missing judge is neither a pass nor undecidable.
    let tmp = seed_repo();
    let d = tmp.path();
    write(
        d,
        &format!("{PLUGIN}/src/main.rs"),
        "fn main() {\n    let msg = \"a  b\";\n}\n\n#[cfg(test)]\nmod t {\n    #[test]\n    fn probe() {}\n}\n",
    );
    commit_all(d, "test(fixture): add a test-only block");

    let (code, text) = check_without_the_stripper(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(
        code, 1,
        "without the judge the raw text is compared and this test change needs a bump:\n{text}"
    );
    assert!(text.contains("cannot narrow to shipped code"), "{text}");
}

/// The judge from scripts/install-judge.sh. scripts/check.sh test exports it; running the
/// tests without it is a setup error, not a skip.
fn installed_judge() -> String {
    match std::env::var("TASTY_STRIP_CFG_TEST_BIN") {
        Ok(bin) if !bin.is_empty() => bin,
        _ => panic!(
            "this test needs the real judge: export TASTY_STRIP_CFG_TEST_BIN=\"$(bash scripts/install-judge.sh)\" \
             or run scripts/check.sh test"
        ),
    }
}

fn check_with_the_judge(dir: &Path, args: &[&str]) -> (i32, String) {
    let mut cmd = gate_command(&script(), dir);
    cmd.env("TASTY_STRIP_CFG_TEST_BIN", installed_judge());
    run(cmd, args)
}

#[test]
fn with_the_judge_a_test_only_change_needs_no_bump() {
    let tmp = seed_repo();
    let d = tmp.path();
    write(
        d,
        &format!("{PLUGIN}/src/main.rs"),
        "fn main() {\n    let msg = \"a  b\";\n}\n\n#[cfg(test)]\nmod t {\n    #[test]\n    fn probe() {}\n}\n",
    );
    commit_all(d, "test(fixture): add a test-only block");

    let (code, text) = check_with_the_judge(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(code, 0, "a test-only change asked for a bump:\n{text}");
    assert!(text.contains("nothing to judge"), "{text}");
    assert!(
        !text.contains("cannot narrow"),
        "the judge was not used:\n{text}"
    );
}

/// The copy that the judge writes loses its comments too.
#[test]
fn with_the_judge_a_test_only_and_a_comment_change_need_no_bump() {
    let tmp = seed_repo();
    let d = tmp.path();
    write(
        d,
        &format!("{PLUGIN}/src/main.rs"),
        "//! The plugin.\n\nfn main() {\n    // why\n    let msg = \"a  b\"; // what\n}\n\n\
         #[cfg(test)]\nmod t {\n    #[test]\n    fn probe() {}\n}\n",
    );
    commit_all(d, "test(fixture): add a test-only block and comments");

    let (code, text) = check_with_the_judge(d, &["--range", "HEAD^", "HEAD"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("nothing to judge"), "{text}");
}

/// The printed count follows the judged plugins, apart from the plugin count and the file count.
#[test]
fn the_reported_considered_count_follows_the_judged_plugins() {
    const OTHER: &str = "crates/tasty-plugin-second";
    let tmp = seed_repo();
    let d = tmp.path();
    write(
        d,
        &format!("{OTHER}/Cargo.toml"),
        "[package]\nname = \"tasty-plugin-second\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write(
        d,
        &format!("{OTHER}/tasty-plugin.toml"),
        "id = \"com.tasty.second\"\nversion = \"0.1.0\"\n",
    );
    write(d, &format!("{OTHER}/src/main.rs"), "fn main() {}\n");
    commit_all(d, "a second plugin");

    write(
        d,
        &format!("{PLUGIN}/src/main.rs"),
        "fn main() {\n    let msg = \"changed\";\n}\n",
    );
    bump_to(d, "0.1.1");
    commit_all(d, "change and bump only the first plugin");

    let (code, text) = check(d, &["--range", "HEAD~1", "HEAD"]);
    assert_eq!(
        code, 0,
        "the value followed but this is not a pass:\n{text}"
    );
    assert!(
        text.contains("1 judged"),
        "the printed count differs from the judged plugins:\n{text}"
    );
    assert!(
        text.contains("of 3 changed files under crates"),
        "the file count is not told apart from the judged count:\n{text}"
    );
}

#[test]
fn a_missing_rustfmt_is_undecidable_not_a_pass() {
    let tmp = seed_repo();
    // Keep git, leave rustfmt out of PATH. The message must tell this apart from other errors.
    let path = gate_env::only(&["bash", "git"]);
    let mut cmd = gate_command(&script(), tmp.path());
    cmd.env("PATH", path.path());
    let (code, text) = run(cmd, &["--staged"]);
    assert_eq!(
        code, 2,
        "rustfmt is missing but this is not undecidable:\n{text}"
    );
    assert!(text.contains("rustfmt is missing"), "{text}");
}

#[test]
fn no_mode_argument_is_undecidable_not_a_pass() {
    let tmp = seed_repo();
    let (code, text) = check(tmp.path(), &[]);
    assert_eq!(
        code, 2,
        "no mode was given but this is not undecidable:\n{text}"
    );
    assert!(text.contains("--staged or --range"), "{text}");
}

// ── tasty pin moves ──────────────────────────────────────────────────────────
// A synthetic "tasty" repository is a git dependency through a file:// URL. CARGO_HOME is a
// temporary directory, so the user's cache is not touched, and the gate reads the commits from
// the cargo git database that `cargo metadata` fills.

/// - tasty-a: used by alpha, reads themes/x.toml inside its crate.
/// - tasty-b: used by beta.
/// - tasty-i18n: used by alpha, reads lang/en.toml at the tasty root (listed in
///   scripts/lib/tasty-extra-inputs.txt).
struct PinFixture {
    _tmp: tempfile::TempDir,
    tasty: std::path::PathBuf,
    repo: std::path::PathBuf,
    cargo_home: std::path::PathBuf,
}

fn real_cargo() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".into())
}

fn git_out(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

const TASTY_A_LIB: &str = "pub const THEME: &str = include_str!(\"../themes/x.toml\");\n\
pub fn a() -> u32 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        assert_eq!(super::a(), 1);\n    }\n}\n";

impl PinFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("temp dir");
        let tasty = tmp.path().join("tasty");
        let repo = tmp.path().join("plugins");
        let cargo_home = tmp.path().join("cargo-home");
        fs::create_dir_all(&tasty).expect("tasty dir");
        fs::create_dir_all(&repo).expect("plugins dir");
        fs::create_dir_all(&cargo_home).expect("cargo home");

        init_repo(&tasty);
        write(
            &tasty,
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
        );
        for c in ["tasty-a", "tasty-b", "tasty-i18n"] {
            write(
                &tasty,
                &format!("crates/{c}/Cargo.toml"),
                &format!("[package]\nname = \"{c}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            );
        }
        write(&tasty, "crates/tasty-a/src/lib.rs", TASTY_A_LIB);
        write(&tasty, "crates/tasty-a/themes/x.toml", "accent = 1\n");
        write(
            &tasty,
            "crates/tasty-b/src/lib.rs",
            "pub fn b() -> u32 {\n    2\n}\n",
        );
        write(
            &tasty,
            "crates/tasty-i18n/src/lib.rs",
            "pub const EN: &str = include_str!(\"../../../lang/en.toml\");\n",
        );
        write(&tasty, "lang/en.toml", "hello = \"Hello\"\n");
        commit_all(&tasty, "tasty seed");
        let t1 = git_out(&tasty, &["rev-parse", "HEAD"]);

        init_repo(&repo);
        write(&repo, ".gitignore", "target\n");
        let url = format!("file://{}", tasty.display());
        write(
            &repo,
            "Cargo.toml",
            &format!(
                "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n\n\
                 [workspace.dependencies]\n\
                 tasty-a = {{ git = \"{url}\", rev = \"{t1}\" }}\n\
                 tasty-b = {{ git = \"{url}\", rev = \"{t1}\" }}\n\
                 tasty-i18n = {{ git = \"{url}\", rev = \"{t1}\" }}\n\n\
                 [profile.release]\nopt-level = 3\n\n\
                 [profile.dist]\ninherits = \"release\"\n"
            ),
        );
        for (p, deps) in [
            (
                "alpha",
                "tasty-a.workspace = true\ntasty-i18n.workspace = true\n",
            ),
            ("beta", "tasty-b.workspace = true\n"),
        ] {
            write(
                &repo,
                &format!("crates/tasty-plugin-{p}/Cargo.toml"),
                &format!(
                    "[package]\nname = \"tasty-plugin-{p}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
                     [dependencies]\n{deps}"
                ),
            );
            write(
                &repo,
                &format!("crates/tasty-plugin-{p}/tasty-plugin.toml"),
                &format!("id = \"com.tasty.{p}\"\nversion = \"0.1.0\"\n"),
            );
            write(
                &repo,
                &format!("crates/tasty-plugin-{p}/src/main.rs"),
                "fn main() {}\n",
            );
        }
        let f = Self {
            _tmp: tmp,
            tasty,
            repo,
            cargo_home,
        };
        f.cargo(&["generate-lockfile"]);
        commit_all(&f.repo, "seed");
        f
    }

    fn cargo(&self, args: &[&str]) {
        let out = git_env::command(real_cargo())
            .args(args)
            .current_dir(&self.repo)
            .env("CARGO_HOME", &self.cargo_home)
            .output()
            .expect("run cargo");
        assert!(
            out.status.success(),
            "cargo {args:?} failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn tasty_write(&self, rel: &str, body: &str) {
        write(&self.tasty, rel, body);
    }

    fn tasty_commit(&self, msg: &str) -> String {
        commit_all(&self.tasty, msg);
        git_out(&self.tasty, &["rev-parse", "HEAD"])
    }

    /// Points every tasty entry at `rev`, lets Cargo update the lock, and commits.
    fn move_pin(&self, rev: &str) {
        let toml = fs::read_to_string(self.repo.join("Cargo.toml")).expect("read Cargo.toml");
        let mut out = String::new();
        for line in toml.lines() {
            match line.split_once("rev = \"") {
                Some((head, tail)) => {
                    let rest = tail.split_once('"').expect("closing quote").1;
                    out.push_str(&format!("{head}rev = \"{rev}\"{rest}\n"));
                }
                None => {
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
        write(&self.repo, "Cargo.toml", &out);
        self.cargo(&["metadata", "--format-version", "1"]);
    }

    fn bump(&self, plugin: &str, v: &str) {
        for rel in [
            format!("crates/tasty-plugin-{plugin}/Cargo.toml"),
            format!("crates/tasty-plugin-{plugin}/tasty-plugin.toml"),
        ] {
            let body = fs::read_to_string(self.repo.join(&rel)).expect("read");
            let line = body
                .lines()
                .find(|l| l.starts_with("version"))
                .expect("version line")
                .to_string();
            write(
                &self.repo,
                &rel,
                &body.replacen(&line, &format!("version = \"{v}\""), 1),
            );
        }
        self.cargo(&["metadata", "--format-version", "1"]);
    }

    fn commit(&self, msg: &str) {
        commit_all(&self.repo, msg);
    }

    fn command(&self, judged: bool) -> Command {
        let mut cmd = gate_command(&script(), &self.repo);
        cmd.env("CARGO_HOME", &self.cargo_home)
            .env_remove("TASTY_GIT_DIR");
        if judged {
            cmd.env("TASTY_STRIP_CFG_TEST_BIN", installed_judge());
        }
        cmd
    }

    fn check(&self, args: &[&str]) -> (i32, String) {
        run(self.command(false), args)
    }

    fn check_judged(&self, args: &[&str]) -> (i32, String) {
        run(self.command(true), args)
    }
}

const HEAD_RANGE: [&str; 3] = ["--range", "HEAD^", "HEAD"];

// Git packages that share a name across repositories or references.
mod pin_sources {
    use super::*;

    const A_LIB: &str = "crates/tasty-a/src/lib.rs";
    const BETA: &str = "crates/tasty-plugin-beta/Cargo.toml";

    impl PinFixture {
        fn link_from_beta(&self, alias: &str, url: &str, rev: &str) {
            self.add_entry(&format!(
                "{alias} = {{ package = \"tasty-a\", git = \"{url}\", rev = \"{rev}\" }}"
            ));
            self.edit_file(
                BETA,
                "tasty-b.workspace = true",
                &format!("tasty-b.workspace = true\n{alias}.workspace = true"),
            );
            self.cargo(&["metadata", "--format-version", "1"]);
            self.commit("link another tasty-a from beta");
        }

        fn with_second_source(
            &self,
            version: &str,
            fork: bool,
            proc_macro: bool,
        ) -> (std::path::PathBuf, String) {
            let other = self._tmp.path().join("tasty-other");
            if fork {
                run_git(self._tmp.path(), &["clone", "-q", "tasty", "tasty-other"]);
            } else {
                fs::create_dir(&other).expect("second source");
            }
            init_repo(&other);
            let lib = if proc_macro {
                "\n[lib]\nproc-macro = true\n"
            } else {
                ""
            };
            write(
                &other,
                "crates/tasty-a/Cargo.toml",
                &format!(
                    "[package]\nname = \"tasty-a\"\nversion = \"{version}\"\nedition = \"2021\"\n{lib}"
                ),
            );
            write(&other, A_LIB, "fn a() -> u32 { 1 }\n");
            commit_all(&other, "another tasty-a");
            let url = format!("file://{}", other.display());
            self.link_from_beta(
                "tasty-a-other",
                &url,
                &git_out(&other, &["rev-parse", "HEAD"]),
            );
            (other, url)
        }

        fn move_pin_of(&self, url: &str, rev: &str) {
            let toml = fs::read_to_string(self.repo.join("Cargo.toml")).expect("read");
            let prefix = format!("git = \"{url}\", rev = \"");
            let old = toml
                .split_once(&prefix)
                .expect("source")
                .1
                .split_once('"')
                .expect("rev")
                .0;
            self.write(
                "Cargo.toml",
                &toml.replace(&format!("{prefix}{old}\""), &format!("{prefix}{rev}\"")),
            );
            self.cargo(&["metadata", "--format-version", "1"]);
        }

        fn move_second_source(&self, version: &str, fork: bool, proc_macro: bool) {
            let (other, url) = self.with_second_source(version, fork, proc_macro);
            write(&other, A_LIB, "fn a() -> u32 { 2 }\n");
            commit_all(&other, "change only the second copy");
            self.move_pin_of(&url, &git_out(&other, &["rev-parse", "HEAD"]));
        }

        fn add_second_reference(&self) {
            self.tasty_write(
                "crates/tasty-a/Cargo.toml",
                "[package]\nname = \"tasty-a\"\nversion = \"0.2.0\"\nedition = \"2021\"\n",
            );
            let rev = self.tasty_commit("tasty-a 0.2.0");
            self.link_from_beta("tasty-a-next", &self.tasty_url(), &rev);
        }

        fn assert_duplicate(&self, side: &str) {
            let out = self.check(&HEAD_RANGE);
            assert_undecidable_with(
                &out,
                &format!(
                    "Cargo.lock ({side}) locks tasty-a from {} more than once",
                    self.tasty_url()
                ),
            );
            assert!(out.1.contains("0.1.0, 0.2.0"), "{}", out.1);
        }
    }

    fn assert_only_pin((code, text): (i32, String), plugin: &str, reason: &str) {
        assert_eq!(code, 1, "{text}");
        assert!(text.contains("1 violations"), "{text}");
        assert!(
            text.contains(&format!(
                "crates/tasty-plugin-{plugin}: shipped content changed"
            )),
            "{text}"
        );
        let reasons = reasons_of(&text, plugin);
        assert_eq!(reasons.len(), 1, "{text}");
        assert!(reasons[0].starts_with(reason), "{text}");
    }

    fn check_second_source(version: &str, fork: bool, proc_macro: bool) {
        let f = PinFixture::new();
        f.move_second_source(version, fork, proc_macro);
        f.commit("move the second source");
        assert_only_pin(
            f.check(&HEAD_RANGE),
            "beta",
            &format!("tasty-a {version} → {version} (tasty-other "),
        );
    }

    #[test]
    fn a_pin_move_of_one_of_two_git_sources_flags_only_its_plugins() {
        check_second_source("0.2.0", false, false);
    }

    #[test]
    fn two_git_sources_with_the_same_name_and_version() {
        check_second_source("0.1.0", false, false);
    }

    #[test]
    fn a_pin_move_of_the_other_source_with_the_same_name() {
        let f = PinFixture::new();
        f.with_second_source("0.2.0", false, false);
        f.tasty_write(A_LIB, "pub fn a() -> u32 { 3 }\n");
        let rev = f.tasty_commit("change the original tasty-a");
        f.move_pin_of(&f.tasty_url(), &rev);
        f.commit("move only the original source");
        assert_only_pin(
            f.check(&HEAD_RANGE),
            "alpha",
            "tasty-a 0.1.0 → 0.1.0 (tasty ",
        );
    }

    #[test]
    fn a_lock_change_beside_two_git_sources_moves_no_pin() {
        let f = PinFixture::new();
        f.with_second_source("0.2.0", false, false);
        f.bump("alpha", "0.1.1");
        f.commit("bump alpha");
        assert!(!git_out(&f.repo, &["diff", "HEAD^", "HEAD", "--", "Cargo.lock"]).is_empty());
        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 0, "{text}");
    }

    #[test]
    fn one_repository_locking_a_name_twice_is_undecidable() {
        let f = PinFixture::new();
        f.add_second_reference();
        f.bump("alpha", "0.1.1");
        f.commit("bump alpha");
        f.assert_duplicate("before");
    }

    #[test]
    fn one_repository_locking_a_name_twice_on_the_after_side() {
        let f = PinFixture::new();
        f.add_second_reference();
        f.assert_duplicate("after");
    }

    #[test]
    fn one_repository_locking_a_name_twice_on_the_before_side() {
        let f = PinFixture::new();
        f.add_second_reference();
        f.git(&[
            "restore",
            "--source=HEAD^",
            "--",
            "Cargo.toml",
            "Cargo.lock",
            BETA,
        ]);
        f.commit("drop the second reference");
        f.assert_duplicate("before");
    }

    #[test]
    fn a_duplicate_no_plugin_links_is_skipped() {
        let f = PinFixture::new();
        let mut deps = String::new();
        for i in [1, 2] {
            f.tasty_write(
                "crates/tasty-c/Cargo.toml",
                &format!(
                    "[package]\nname = \"tasty-c\"\nversion = \"0.{i}.0\"\nedition = \"2021\"\n"
                ),
            );
            f.tasty_write("crates/tasty-c/src/lib.rs", "pub fn c() {}\n");
            let rev = f.tasty_commit("another version of tasty-c");
            deps.push_str(&format!(
                "c{i} = {{ package = \"tasty-c\", git = \"{}\", rev = \"{rev}\" }}\n",
                f.tasty_url()
            ));
        }
        f.write(
            "crates/helper/Cargo.toml",
            &format!("[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\n{deps}"),
        );
        f.write("crates/helper/src/lib.rs", "pub fn helper() {}\n");
        f.cargo(&["metadata", "--format-version", "1"]);
        f.commit("only a non-plugin uses both copies");
        let lock = fs::read_to_string(f.repo.join("Cargo.lock")).expect("lock");
        assert_eq!(lock.matches("name = \"tasty-c\"").count(), 2, "{lock}");
        f.bump("alpha", "0.1.1");
        f.commit("bump alpha");
        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 0, "{text}");
    }

    #[test]
    fn a_git_proc_macro_is_linked_by_its_source() {
        check_second_source("0.2.0", false, true);
    }

    #[test]
    fn a_name_locked_from_the_registry_and_git_is_linked_by_source() {
        let f = ExtFixture::new();
        let old = f.side_commit(
            "ext-two",
            &[
                (
                    "Cargo.toml",
                    "[package]\nname = \"ext\"\nversion = \"2.0.0\"\nedition = \"2021\"\n",
                ),
                ("src/lib.rs", "pub fn two() {}\n"),
            ],
        );
        let url = f.side_url("ext-two");
        let root = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
        let root =
            format!("{root}extb = {{ package = \"ext\", git = \"{url}\", rev = \"{old}\" }}\n");
        write(&f.repo, "Cargo.toml", &root);
        let beta = fs::read_to_string(f.repo.join(BETA)).expect("read");
        write(
            &f.repo,
            BETA,
            &beta.replace("ext.workspace", "extb.workspace"),
        );
        f.cargo(&["metadata", "--format-version", "1"]);
        f.commit("only beta uses git ext");
        let new = f.side_commit("ext-two", &[("src/lib.rs", "pub fn three() {}\n")]);
        write(&f.repo, "Cargo.toml", &root.replace(&old, &new));
        f.cargo(&["metadata", "--format-version", "1"]);
        f.commit("move git ext");
        assert_only_pin(f.check(&HEAD_RANGE), "beta", "ext 2.0.0 → 2.0.0 (ext-two ");
    }

    #[test]
    fn a_fork_as_the_second_source_is_compared_within_itself() {
        check_second_source("0.2.0", true, false);
    }

    #[test]
    fn staged_mode_judges_two_git_sources_too() {
        let f = PinFixture::new();
        f.move_second_source("0.2.0", false, false);
        f.git(&["add", "-A"]);
        assert_only_pin(
            f.check(&["--staged"]),
            "beta",
            "tasty-a 0.2.0 → 0.2.0 (tasty-other ",
        );
    }

    #[test]
    fn a_second_source_that_moves_to_another_repository_at_another_commit_is_new() {
        let f = PinFixture::new();
        let (_, url) = f.with_second_source("0.2.0", false, false);
        let third = f._tmp.path().join("tasty-third");
        fs::create_dir(&third).expect("third source");
        init_repo(&third);
        write(
            &third,
            "Cargo.toml",
            "[package]\nname = \"tasty-a\"\nversion = \"0.3.0\"\nedition = \"2021\"\n",
        );
        write(&third, "src/lib.rs", "pub fn third() {}\n");
        commit_all(&third, "third copy");
        let new_url = format!("file://{}", third.display());
        f.edit_root(&url, &new_url);
        f.move_pin_of(&new_url, &git_out(&third, &["rev-parse", "HEAD"]));
        f.commit("switch the second source");
        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 1, "{text}");
        assert!(!text.contains("cannot read"), "{text}");
        assert!(
            reasons_of(&text, "beta").iter().any(|r| r
                .starts_with("tasty-a <none> → 0.3.0 (tasty-third (new)")
                && r.contains("new in Cargo.lock")),
            "{text}"
        );
        assert!(!text.contains("crates/tasty-plugin-alpha:"), "{text}");
        assert_eq!(reasons_of(&text, "beta").len(), 1, "{text}");
    }

    impl PinFixture {
        fn clone_url(&self, src: &str, dest: &str) -> String {
            run_git(self._tmp.path(), &["clone", "-q", src, dest]);
            format!("file://{}", self._tmp.path().join(dest).display())
        }

        fn relocate_second_source(&self) -> String {
            let (other, url) = self.with_second_source("0.2.0", false, false);
            let rev = git_out(&other, &["rev-parse", "HEAD"]);
            let clone = self.clone_url("tasty-other", "tasty-clone");
            self.edit_root(&url, &clone);
            self.cargo(&["metadata", "--format-version", "1"]);
            let lock = fs::read_to_string(self.repo.join("Cargo.lock")).expect("lock");
            assert!(lock.contains(&clone), "{lock}");
            format!(
                "tasty-a 0.2.0: source moved from {url} to {clone} at the same commit {}",
                &rev[..8]
            )
        }

        fn link_mirror(&self) -> String {
            let mirror = self.clone_url("tasty", "mirror");
            self.link_from_beta("tasty-a-other", &mirror, &self.pinned_rev());
            let lock = fs::read_to_string(self.repo.join("Cargo.lock")).expect("lock");
            assert_eq!(lock.matches("name = \"tasty-a\"").count(), 2, "{lock}");
            mirror
        }
    }

    #[test]
    fn a_second_source_at_the_same_commit_of_another_url_moves_no_pin() {
        let f = PinFixture::new();
        let note = f.relocate_second_source();
        f.commit("get the second copy at the same commit from a clone");
        let (code, text) = f.check(&HEAD_RANGE);
        assert!(!text.contains("cannot read"), "{text}");
        assert!(!text.contains("new in Cargo.lock"), "{text}");
        for p in ["alpha", "beta"] {
            assert!(!has_entry_reason(&text, p, "tasty-a-other"), "{text}");
        }
        assert_eq!(text.matches(&note).count(), 1, "{text}");
        assert_eq!(text.matches("source moved from").count(), 1, "{text}");
        assert_same_commit((code, text), "tasty-a-other");
    }

    #[test]
    fn staged_mode_notes_a_same_commit_url_change() {
        let f = PinFixture::new();
        let note = f.relocate_second_source();
        f.git(&["add", "-A"]);
        let out = f.check(&["--staged"]);
        assert_eq!(out.1.matches(&note).count(), 1, "{}", out.1);
        assert_same_commit(out, "tasty-a-other");
    }

    #[test]
    fn a_copy_added_at_an_already_locked_commit_names_no_move() {
        let f = PinFixture::new();
        let mirror = f.link_mirror();
        let (_, text) = f.check(&HEAD_RANGE);
        assert!(!text.contains("source moved from"), "{text}");
        assert!(!text.contains("new in Cargo.lock"), "{text}");
        let commit = &f.pinned_rev()[..8];
        assert!(
            text.contains(&format!("locks commit {commit} from {mirror}")),
            "{text}"
        );
        assert!(
            text.contains(&format!("has that commit from {}", f.tasty_url())),
            "{text}"
        );
    }

    #[test]
    fn two_sources_at_one_commit_that_both_change_url_are_not_paired() {
        let f = PinFixture::new();
        let mirror = f.link_mirror();
        let first = f.clone_url("tasty", "c1");
        let second = f.clone_url("tasty", "c2");
        let original = f.tasty_url();
        f.edit_root(&mirror, &second);
        f.edit_tasty_a_entry(|line| line.replace(&original, &first));
        f.commit("use two new URLs for tasty-a");

        // Check each ambiguity separately as well as both together.
        let commit = &f.pinned_rev()[..8];
        let both = format!("{mirror}, {original}");
        let check_urls = |base: &str, previous: &str, urls: &[&str]| {
            let (_, text) = f.check(&["--range", base, "HEAD"]);
            assert!(!text.contains("source moved from"), "{text}");
            assert!(!text.contains("new in Cargo.lock"), "{text}");
            assert!(!text.contains("cannot read"), "{text}");
            for url in urls {
                let new = format!("locks commit {commit} from {url}");
                let old = format!("has that commit from {previous}");
                assert!(
                    text.lines().any(|l| l.contains(&new) && l.contains(&old)),
                    "{text}"
                );
            }
        };
        check_urls("HEAD^", &both, &[&first, &second]);
        check_urls("HEAD~2", &original, &[&first, &second]);

        f.edit_root(&second, &first);
        f.cargo(&["metadata", "--format-version", "1"]);
        f.commit("share a single new URL for tasty-a");
        check_urls("HEAD~2", &both, &[&first]);
    }

    fn relocate_helper_dependency() -> PinFixture {
        let f = PinFixture::new();
        let mirror = f.clone_url("tasty", "mirror");
        let clone = f.clone_url("tasty", "clone");
        let helper = "crates/helper/Cargo.toml";
        let rev = f.pinned_rev();
        f.write(
            helper,
            &format!(
                "[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                 [dependencies]\ntasty-a = {{ git = \"{mirror}\", rev = \"{rev}\" }}\n"
            ),
        );
        f.write("crates/helper/src/lib.rs", "pub fn helper() {}\n");
        f.cargo(&["metadata", "--format-version", "1"]);
        f.commit("only a non-plugin uses the mirror");
        f.edit_file(helper, &mirror, &clone);
        f.cargo(&["metadata", "--format-version", "1"]);
        f.commit("switch the helper to a clone");
        let lock = fs::read_to_string(f.repo.join("Cargo.lock")).expect("lock");
        assert!(lock.contains(&clone) && !lock.contains(&mirror), "{lock}");
        f
    }

    #[test]
    fn a_same_commit_url_change_no_plugin_links_prints_no_note() {
        let f = relocate_helper_dependency();
        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 0, "{text}");
        assert!(!text.contains("at the same commit"), "{text}");
        assert!(!text.contains("a URL new for this package"), "{text}");
    }

    fn check_edited_tree(edit: &str) -> (i32, String) {
        let f = PinFixture::new();
        f.move_second_source("0.2.0", false, false);
        f.commit("move the second source");
        check_tree_with_edit(&f, edit)
    }

    #[test]
    fn a_same_commit_url_change_with_an_unknown_tree_source_is_undecidable() {
        let f = relocate_helper_dependency();
        let out = check_tree_with_edit(&f, "/^tasty-a /s|/tasty?|/unknown-source?|g");
        assert_undecidable_with(&out, "Cargo.lock (after) has no git source");
        assert!(out.1.contains("unknown-source"), "{}", out.1);
    }

    fn check_tree_with_edit(f: &PinFixture, edit: &str) -> (i32, String) {
        let bin = f._tmp.path().join("bin");
        support::write_executable(
            &bin.join("cargo"),
            "#!/bin/bash\nset -o pipefail\nif [ \"$1\" = tree ]; then\n\
             \"$REAL_CARGO\" \"$@\" | sed \"$TREE_EDIT\"\n\
             else exec \"$REAL_CARGO\" \"$@\"; fi\n",
        )
        .expect("write cargo");
        let mut cmd = f.command(false);
        cmd.env("PATH", path_with(&bin))
            .env("TREE_EDIT", edit)
            .env("REAL_CARGO", real_tool("cargo"));
        run(cmd, &HEAD_RANGE)
    }

    #[test]
    fn a_dependency_list_source_that_the_lock_does_not_have_is_undecidable() {
        let out = check_edited_tree("s|/tasty-other?|/unknown-source?|g");
        assert_undecidable_with(&out, "Cargo.lock (after) has no git source");
        assert!(out.1.contains("unknown-source"), "{}", out.1);
    }

    #[test]
    fn an_unreadable_git_source_in_the_dependency_list_is_undecidable() {
        let out = check_edited_tree("s|/tasty-other?|/tasty other?|g");
        assert_undecidable_with(&out, "cannot read the source in tasty-a");
    }

    #[test]
    fn a_repeated_dependency_marker_leaves_the_git_source_visible() {
        assert_only_pin(
            check_edited_tree("/^tasty-a .*tasty-other/s/$/ (*)/"),
            "beta",
            "tasty-a 0.2.0 → 0.2.0 (tasty-other ",
        );
    }

    fn assert_same_commit((code, text): (i32, String), key: &str) {
        assert_eq!(code, 0, "{text}");
        let entry = format!("Cargo.toml [workspace.dependencies] {key}:");
        assert!(
            text.lines()
                .any(|l| l.contains(&entry) && l.contains("locked at the same commit")),
            "{text}"
        );
    }

    impl PinFixture {
        fn set_source(&self, key: &str, url: &str, spec: &str) {
            let root = fs::read_to_string(self.repo.join("Cargo.toml")).expect("read");
            let line = root
                .lines()
                .find(|l| l.starts_with(&format!("{key} = ")))
                .expect("dependency");
            let tail = if spec.is_empty() {
                String::new()
            } else {
                format!(", {spec}")
            };
            self.edit_root(line, &format!("{key} = {{ git = \"{url}\"{tail} }}"));
            self.cargo(&["metadata", "--format-version", "1"]);
        }

        fn reference(&self, kind: &str, name: &str, sha: &str) -> String {
            if kind == "rev" {
                let rev = if name == "same" { &sha[..12] } else { sha };
                return format!("rev = \"{rev}\"");
            }
            run_git(&self.tasty, &[kind, name, sha]);
            format!("{kind} = \"{name}\"")
        }

        fn lock(&self) -> String {
            fs::read_to_string(self.repo.join("Cargo.lock")).expect("read")
        }
    }

    fn check_reference(kind: &str) {
        let f = PinFixture::new();
        let url = f.tasty_url();
        let seed = f.pinned_rev();
        if kind != "rev" {
            let spec = f.reference(kind, "first", &seed);
            f.set_source("tasty-a", &url, &spec);
            f.set_source("tasty-b", &url, &spec);
            f.commit("name the first commit");
        }
        let base = git_out(&f.repo, &["rev-parse", "HEAD"]);
        f.tasty_write("README.md", "read me\n");
        let docs = f.tasty_commit("change only documentation");
        f.tasty_write(A_LIB, "pub fn a() -> u32 { 3 }\n");
        let changed = f.tasty_commit("change only tasty-a");
        for (name, rev) in [("same", seed), ("docs", docs), ("changed", changed)] {
            let spec = f.reference(kind, name, &rev);
            f.set_source("tasty-a", &url, &spec);
            f.set_source("tasty-b", &url, &spec);
            f.commit(name);
            let out = f.check(&["--range", &base, "HEAD"]);
            if name == "same" {
                assert_same_commit(out, "tasty-a");
                continue;
            }
            assert_eq!(
                out.1.matches("judged as a pin move").count(),
                2,
                "{}",
                out.1
            );
            if name == "docs" {
                assert_eq!(out.0, 0, "{}", out.1);
            } else {
                assert_only_pin(out, "alpha", "tasty-a 0.1.0 → 0.1.0 (tasty ");
            }
        }
    }

    #[test]
    fn a_rev_change_is_judged_by_the_locked_commit() {
        check_reference("rev");
    }

    #[test]
    fn a_tag_change_is_judged_by_the_locked_commit() {
        check_reference("tag");
    }

    #[test]
    fn a_branch_change_is_judged_by_the_locked_commit() {
        check_reference("branch");
    }

    #[test]
    fn switching_rev_to_a_tag_and_then_the_default_branch_keeps_the_commit() {
        let f = PinFixture::new();
        let (url, rev) = (f.tasty_url(), f.pinned_rev());
        let tag = f.reference("tag", "v1", &rev);
        for (spec, query) in [(tag.as_str(), "?tag=v1"), ("", "")] {
            f.set_source("tasty-a", &url, spec);
            assert!(f.lock().contains(&format!("git+{url}{query}#{rev}")));
            f.commit("change the reference kind");
            let out = f.check(&HEAD_RANGE);
            assert!(!out.1.contains("source moved"), "{}", out.1);
            assert_same_commit(out, "tasty-a");
        }
    }

    #[test]
    fn switching_rev_to_a_branch_at_a_changed_commit_flags_the_closure() {
        let f = PinFixture::new();
        f.tasty_write(A_LIB, "pub fn a() -> u32 { 3 }\n");
        let branch = f.reference("branch", "next", &f.tasty_commit("change a"));
        f.set_source("tasty-a", &f.tasty_url(), &branch);
        f.commit("switch to the branch");
        assert_only_pin(
            f.check(&HEAD_RANGE),
            "alpha",
            "tasty-a 0.1.0 → 0.1.0 (tasty ",
        );
    }

    #[test]
    fn a_tag_with_special_characters_is_resolved() {
        let f = PinFixture::new();
        let tag = f.reference("tag", "v1+x#y", &f.pinned_rev());
        f.set_source("tasty-a", &f.tasty_url(), &tag);
        assert!(f.lock().contains("?tag=v1%2Bx%23y#"));
        f.commit("use an encoded tag");
        assert_same_commit(f.check(&HEAD_RANGE), "tasty-a");
    }

    #[test]
    fn a_same_commit_source_move_only_needs_a_bump_with_another_field_change() {
        for other in ["", ", default-features = false"] {
            let f = PinFixture::new();
            let clone = f.clone_url("tasty", "mirror");
            let spec = format!("rev = \"{}\"{other}", f.pinned_rev());
            f.set_source("tasty-b", &clone, &spec);
            assert!(f.lock().contains(&format!("git+{clone}?rev=")));
            f.commit("use the mirror");
            let out = f.check(&HEAD_RANGE);
            assert!(out.1.contains("source moved from"), "{}", out.1);
            if other.is_empty() {
                assert_same_commit(out, "tasty-b");
            } else {
                assert_eq!(out.0, 1, "{}", out.1);
                assert!(has_entry_reason(&out.1, "beta", "tasty-b"), "{}", out.1);
                assert!(out.1.contains("default-features = false"), "{}", out.1);
            }
        }
    }

    #[test]
    fn a_source_move_to_another_commit_is_judged_as_new() {
        let f = PinFixture::new();
        let clone = f.clone_url("tasty", "mirror");
        let dir = f._tmp.path().join("mirror");
        init_repo(&dir);
        write(&dir, "README.md", "a new commit\n");
        commit_all(&dir, "same crate");
        let rev = git_out(&dir, &["rev-parse", "HEAD"]);
        f.set_source("tasty-b", &clone, &format!("rev = \"{rev}\""));
        f.commit("use a new commit in the mirror");
        let out = f.check(&HEAD_RANGE);
        assert!(out.1.contains("judged as a pin move"), "{}", out.1);
        assert!(out.1.contains("new in Cargo.lock"), "{}", out.1);
        assert_only_pin(out, "beta", "tasty-b <none> → 0.1.0 (mirror (new)");
    }

    #[test]
    fn a_spelling_change_of_a_shared_source_passes_with_a_note() {
        let f = PinFixture::new();
        let lock = f.lock();
        let spec = format!("rev = \"{}\"", f.pinned_rev());
        f.set_source("tasty-b", &format!("{}/", f.tasty_url()), &spec);
        assert_eq!(f.lock(), lock);
        f.commit("spell one shared URL differently");
        assert_same_commit(f.check(&HEAD_RANGE), "tasty-b");
    }

    #[test]
    fn a_stale_lock_is_undecidable_for_url_tag_and_rev_changes() {
        for kind in ["url", "tag", "rev"] {
            let f = PinFixture::new();
            let lock = f.lock();
            if kind == "url" {
                let clone = f.clone_url("tasty", "mirror");
                f.set_source("tasty-a", &clone, &format!("rev = \"{}\"", f.pinned_rev()));
            } else {
                f.tasty_write(A_LIB, "pub fn a() -> u32 { 3 }\n");
                let spec = f.reference(kind, "next", &f.tasty_commit("change a"));
                f.set_source("tasty-a", &f.tasty_url(), &spec);
            }
            // Fetch the new source for offline tree, then commit just the manifest.
            assert_ne!(f.lock(), lock);
            f.write("Cargo.lock", &lock);
            f.commit("forget to update the lock");
            assert_undecidable_with(
                &f.check(&HEAD_RANGE),
                "Cargo.lock does not resolve [workspace.dependencies] tasty-a",
            );
        }
    }

    #[test]
    fn a_stale_before_reference_cannot_establish_the_old_commit() {
        let f = PinFixture::new();
        let (url, rev) = (f.tasty_url(), f.pinned_rev());
        let lock = f.lock();
        f.set_source("tasty-a", &url, &f.reference("tag", "v1", &rev));
        f.write("Cargo.lock", &lock);
        f.commit("forget the first tag in the lock");
        f.set_source("tasty-a", &url, &f.reference("tag", "v2", &rev));
        f.commit("lock the second tag");
        assert_undecidable_with(
            &f.check(&HEAD_RANGE),
            "Cargo.lock (before) does not resolve",
        );
    }

    #[test]
    fn two_different_unreadable_references_do_not_cancel_out() {
        let f = PinFixture::new();
        for tag in ["v1", "v2"] {
            let spec = f.reference("tag", tag, &f.pinned_rev());
            f.set_source("tasty-a", &f.tasty_url(), &spec.replace('v', "\\u0076"));
            f.commit(tag);
        }
        assert_undecidable_with(&f.check(&HEAD_RANGE), "git source cannot be read");
    }

    #[test]
    fn a_reference_that_another_dependency_already_locks_is_undecidable() {
        let f = PinFixture::new();
        f.add_second_reference();
        let lock = f.lock();
        let (url, rev) = (f.tasty_url(), f.pinned_rev());
        // Even selecting the first row by reference would hide the ambiguity.
        f.edit_root(
            &format!("tasty-a = {{ git = \"{url}\""),
            &format!("tasty-a = {{ git = \"{url}/\""),
        );
        assert_eq!(f.lock(), lock);
        f.commit("change the spelling of the first source");
        assert_undecidable_with(
            &f.check(&HEAD_RANGE),
            "Cargo.lock does not resolve [workspace.dependencies] tasty-a",
        );

        let next = git_out(&f.tasty, &["rev-parse", "HEAD"]);
        // The offline tree for the spelling check can rewrite the working lock.
        f.write("Cargo.lock", &lock);
        f.edit_root(
            &format!("tasty-a = {{ git = \"{url}/\", rev = \"{rev}\" }}"),
            &format!("tasty-a = {{ git = \"{url}\", rev = \"{next}\" }}"),
        );
        f.commit("move to the reference already locked by beta");
        assert_eq!(
            git_out(&f.repo, &["diff", "HEAD^", "HEAD", "--", "Cargo.lock"]),
            ""
        );
        assert_undecidable_with(
            &f.check(&HEAD_RANGE),
            "Cargo.lock does not resolve [workspace.dependencies] tasty-a",
        );
    }

    #[test]
    fn switching_to_a_different_commit_already_locked_for_beta_cannot_pass() {
        let f = PinFixture::new();
        let (other, url) = f.with_second_source("0.2.0", false, false);
        let rev = git_out(&other, &["rev-parse", "HEAD"]);
        let before = f.lock();
        f.set_source("tasty-a", &url, &format!("rev = \"{rev}\""));
        assert_ne!(f.lock(), before);
        f.commit("use beta's copy of tasty-a for alpha too");
        assert_undecidable_with(&f.check(&HEAD_RANGE), "already locked");
    }

    #[test]
    fn staged_mode_reads_the_index_lock_for_a_tag_or_url_change() {
        for mirror in [false, true] {
            let f = PinFixture::new();
            let rev = f.pinned_rev();
            let tag = f.reference("tag", "v1", &rev);
            f.set_source("tasty-a", &f.tasty_url(), &tag);
            f.commit("start with a tag");
            f.tasty_write("README.md", "unstaged commit");
            let next = f.tasty_commit("advance HEAD");
            let (url, spec) = if mirror {
                (f.clone_url("tasty", "mirror"), tag)
            } else {
                (f.tasty_url(), f.reference("tag", "v1b", &rev))
            };
            f.set_source("tasty-a", &url, &spec);
            f.git(&["add", "-A"]);
            f.set_source("tasty-a", &url, &format!("rev = \"{next}\""));
            assert!(f.lock().contains(&format!("#{next}")));
            let out = f.check(&["--staged"]);
            assert_eq!(out.1.contains("source moved from"), mirror, "{}", out.1);
            assert_same_commit(out, "tasty-a");
        }
    }

    #[test]
    fn rev_and_tag_between_other_fields_are_removed_the_same_way() {
        let f = PinFixture::new();
        f.with_features();
        f.edit_tasty_a_entry(|line| {
            line.replace("{ git", "{ default-features = false, git")
                .replace(" }", ", features = [\"x\"] }")
        });
        f.commit("set fields around the reference");
        let rev = f.pinned_rev();
        let tag = f.reference("tag", "v1", &rev);
        f.edit_tasty_a_entry(|line| line.replace(&format!("rev = \"{rev}\""), &tag));
        f.commit("change only the reference");
        assert_same_commit(f.check(&HEAD_RANGE), "tasty-a");
    }

    #[test]
    fn fields_that_only_mention_rev_are_still_compared() {
        for field in ["xrev = \"one\"", "extra = 'rev = \"one\"'"] {
            let f = PinFixture::new();
            f.edit_tasty_a_entry(|line| line.replace(" }", &format!(", {field} }}")));
            f.commit("add another field");
            f.edit_root(field, &field.replace("one", "two"));
            f.commit("change the other field");
            f.assert_only_alpha_flagged(field);
        }
    }

    #[test]
    fn dotted_keys_and_subtables_judge_the_tag_separately_from_other_fields() {
        for dotted in [true, false] {
            let f = PinFixture::new();
            let (url, rev) = (f.tasty_url(), f.pinned_rev());
            let tag = f.reference("tag", "v1", &rev);
            f.set_source("tasty-a", &url, &tag);
            let prefix = if dotted {
                f.edit_tasty_a_entry(|_| format!("tasty-a.git = '{url}'\ntasty-a.{tag}"));
                "tasty-a."
            } else {
                f.tasty_a_as_subtable("tasty-a");
                ""
            };
            f.commit("use a tag");
            let other = f.reference("tag", "v1b", &rev);
            f.edit_root(&tag, &other);
            f.cargo(&["metadata", "--format-version", "1"]);
            f.commit("use another tag");
            assert_same_commit(f.check(&HEAD_RANGE), "tasty-a");

            let clone = f.clone_url("tasty", "mirror");
            let quote = if dotted { "'" } else { "\"" };
            f.edit_root(
                &format!("git = {quote}{url}{quote}\n"),
                &format!("git = '{clone}'\n{prefix}default-features = false\n"),
            );
            f.cargo(&["metadata", "--format-version", "1"]);
            f.commit("switch URL and turn off default features");
            let (code, text) = f.check(&HEAD_RANGE);
            assert_eq!(code, 1, "{text}");
            assert!(has_entry_reason(&text, "alpha", "tasty-a"), "{text}");
            assert!(text.contains("default-features = false"), "{text}");
        }
    }

    #[test]
    fn adding_or_removing_a_source_only_entry_is_judged() {
        let f = PinFixture::new();
        let url = f.tasty_url();
        let tag = f.reference("tag", "v1", &f.pinned_rev());
        let inline = format!("tasty-a = {{ git = '{url}', {tag} }}");
        // Keep alpha linked even when the workspace entry is absent.
        f.edit_file(
            "crates/tasty-plugin-alpha/Cargo.toml",
            "tasty-a.workspace = true",
            &inline,
        );
        f.edit_tasty_a_entry(|_| String::new());
        f.commit("link tasty-a directly");
        for entry in [
            inline,
            format!("tasty-a.git = '{url}'\ntasty-a.{tag}"),
            format!("[workspace.dependencies.tasty-a]\ngit = '{url}'\n{tag}"),
        ] {
            f.add_entry(&entry);
            f.commit("add the workspace entry");
            f.assert_only_alpha_flagged(&entry);
            f.edit_root(&entry, "");
            f.commit("remove the workspace entry");
            f.assert_only_alpha_flagged(&entry);
        }
    }

    #[test]
    fn a_git_to_registry_switch_keeping_the_version_needs_a_bump() {
        let f = ExtFixture::new();
        release_at(&f.repo);
        let (url, rev) = f.patch_source();
        let root = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
        let registry = root.replace("ext = \"1\"", "ext = { version = \"1\" }");
        let git = registry.replace(
            "version = \"1\"",
            &format!("version = \"1\", git = \"{url}\", rev = \"{rev}\""),
        );
        write(&f.repo, "Cargo.toml", &git);
        f.cargo(&["metadata", "--format-version", "1"]);
        f.bump("beta", "0.1.1");
        f.commit("link git ext and bump beta above the release");
        write(&f.repo, "Cargo.toml", &registry);
        f.cargo(&["metadata", "--offline", "--format-version", "1"]);
        f.commit("return to crates.io");
        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 1, "{text}");
        for plugin in ["alpha", "beta"] {
            assert!(has_entry_reason(&text, plugin, "ext"), "{text}");
        }
    }
}

/// Case 1: A pin move that changes only a crate in alpha's closure.
#[test]
fn a_pin_move_flags_only_the_plugins_whose_closure_changed() {
    let f = PinFixture::new();
    f.tasty_write(
        "crates/tasty-a/src/lib.rs",
        &TASTY_A_LIB.replace("    1\n}\n\n#", "    10\n}\n\n#"),
    );
    let t2 = f.tasty_commit("change a");
    f.move_pin(&t2);
    f.commit("move the pin");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("crates/tasty-plugin-alpha: shipped content changed"),
        "{text}"
    );
    assert!(
        !text.contains("crates/tasty-plugin-beta:"),
        "beta does not link tasty-a:\n{text}"
    );
    // The cause names the crate with both lock versions, the pin move, and the plugins.
    assert!(text.contains("tasty-a 0.1.0 → 0.1.0 (tasty "), "{text}");
    assert!(text.contains("crates/tasty-a/src/lib.rs"), "{text}");
    assert!(
        text.contains("plugins: crates/tasty-plugin-alpha"),
        "{text}"
    );
}

/// Case 2: The same move with alpha's patch version raised passes.
#[test]
fn a_pin_move_with_the_bump_passes() {
    let f = PinFixture::new();
    f.tasty_write(
        "crates/tasty-a/src/lib.rs",
        &TASTY_A_LIB.replace("    1\n}\n\n#", "    10\n}\n\n#"),
    );
    let t2 = f.tasty_commit("change a");
    f.move_pin(&t2);
    f.bump("alpha", "0.1.1");
    f.commit("move the pin and bump alpha");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("pass — 1 judged"), "{text}");
}

/// Case 3: Only the #[cfg(test)] part changed; needs the real judge.
#[test]
fn a_pin_move_that_changes_only_test_code_needs_no_bump() {
    let f = PinFixture::new();
    f.tasty_write(
        "crates/tasty-a/src/lib.rs",
        &TASTY_A_LIB.replace(
            "assert_eq!(super::a(), 1);",
            "assert_eq!(super::a(), 1, \"a\");",
        ),
    );
    let t2 = f.tasty_commit("change a test");
    f.move_pin(&t2);
    f.commit("move the pin");

    let (code, text) = f.check_judged(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("nothing to judge"), "{text}");
}

/// A test-only module file that is added and later removed ships nothing either way; needs
/// the real judge.
#[test]
fn a_pin_move_that_adds_or_removes_a_test_only_module_file_needs_no_bump() {
    let f = PinFixture::new();
    f.tasty_write(
        "crates/tasty-a/src/lib.rs",
        &format!("{TASTY_A_LIB}\n#[cfg(test)]\nmod more;\n"),
    );
    f.tasty_write(
        "crates/tasty-a/src/more.rs",
        "#[test]\nfn more() {\n    assert_eq!(super::a(), 1);\n}\n",
    );
    let t2 = f.tasty_commit("add a test module file");
    f.move_pin(&t2);
    f.commit("move the pin to the added test file");

    let (code, text) = f.check_judged(&HEAD_RANGE);
    assert_eq!(code, 0, "adding a test-only file asked for a bump:\n{text}");
    assert!(text.contains("nothing to judge"), "{text}");

    f.tasty_write("crates/tasty-a/src/lib.rs", TASTY_A_LIB);
    fs::remove_file(f.tasty.join("crates/tasty-a/src/more.rs")).expect("remove more.rs");
    let t3 = f.tasty_commit("remove the test module file");
    f.move_pin(&t3);
    f.commit("move the pin past the removed test file");

    let (code, text) = f.check_judged(&HEAD_RANGE);
    assert_eq!(
        code, 0,
        "removing a test-only file asked for a bump:\n{text}"
    );
    assert!(text.contains("nothing to judge"), "{text}");
}

/// Case 4: Only the formatting changed.
#[test]
fn a_pin_move_that_changes_only_formatting_needs_no_bump() {
    let f = PinFixture::new();
    f.tasty_write(
        "crates/tasty-b/src/lib.rs",
        "pub fn   b( ) -> u32\n{\n        2\n}\n",
    );
    let t2 = f.tasty_commit("reformat b");
    f.move_pin(&t2);
    f.commit("move the pin");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("nothing to judge"), "{text}");
}

/// Only the comments of a tasty crate changed.
#[test]
fn a_pin_move_that_changes_only_comments_needs_no_bump() {
    let f = PinFixture::new();
    f.tasty_write(
        "crates/tasty-b/src/lib.rs",
        "//! The b crate.\n\n/// Two.\npub fn b() -> u32 {\n    /* the */ 2 // value\n}\n",
    );
    let t2 = f.tasty_commit("comment b");
    f.move_pin(&t2);
    f.commit("move the pin");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("nothing to judge"), "{text}");
}

/// The check of a pin move that changes only the comment of src/sample.rs of tasty-b, which
/// has a call with the macro-built path `arg`.
fn pinned_sample_comment_changed(arg: &str) -> (i32, String) {
    let f = PinFixture::tasty_moved_twice(
        &[
            (
                "crates/tasty-b/src/lib.rs",
                &format!("pub const S: &[u8] = include_bytes!({arg});\n"),
            ),
            ("crates/tasty-b/src/sample.rs", "// one\nfn sample() {}\n"),
        ],
        &[("crates/tasty-b/src/sample.rs", "// two\nfn sample() {}\n")],
    );
    f.check(&HEAD_RANGE)
}

/// A pinned crate whose macro-built path may name a Rust file keeps its comments.
#[test]
fn a_pin_move_that_changes_a_comment_next_to_a_macro_built_include_demands_a_bump() {
    let (code, text) = pinned_sample_comment_changed("concat!(\"sample\", \".rs\")");
    assert_eq!(code, 1, "a comment that ships passed:\n{text}");
    assert!(text.contains("crates/tasty-b/src/sample.rs"), "{text}");
}

/// A macro-built path that ends in .toml, as in tasty-i18n, names no Rust file.
#[test]
fn a_pin_move_that_changes_a_comment_next_to_a_toml_concat_needs_no_bump() {
    let (code, text) = pinned_sample_comment_changed("concat!(\"sample\", \".toml\")");
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("nothing to judge"), "{text}");
}

/// A pin move that changes only the comment of src/sample.rs of tasty-b, whose
/// src/ holds the link `name` to `target` and whose lib.rs is `lib`.
fn pinned_linked_sample(lib: &str, name: &str, target: &str) -> PinFixture {
    PinFixture::tasty_moved_twice_with_links(
        &[
            ("crates/tasty-b/src/lib.rs", lib),
            ("crates/tasty-b/src/sample.rs", "// one\nfn sample() {}\n"),
        ],
        &[(&format!("crates/tasty-b/src/{name}"), target)],
        &[("crates/tasty-b/src/sample.rs", "// two\nfn sample() {}\n")],
    )
}

/// A pinned crate reads a Rust file through a link, with and without the judge, which has
/// the include lists made again.
#[test]
fn a_pin_move_that_changes_a_comment_read_through_a_link_demands_a_bump() {
    let mut failures = Vec::new();
    for (name, target) in [
        ("alias.rs", "sample.rs"),
        ("alias.txt", "sample.rs"),
        ("alias.txt", "/nowhere/sample.rs"),
    ] {
        let lib = format!("pub const S: &str = include_str!(\"{name}\");\n");
        let f = pinned_linked_sample(&lib, name, target);
        for (how, (code, text)) in [
            ("without the judge", f.check(&HEAD_RANGE)),
            ("with the judge", f.check_judged(&HEAD_RANGE)),
        ] {
            if code != 1 || !text.contains("crates/tasty-b/src/sample.rs") {
                failures.push(format!("{name} to {target} {how}: exit {code}\n{text}"));
            }
        }
    }
    assert_cases(failures);
}

/// A link of a pinned crate that no include_str! reads keeps no comments.
#[test]
fn a_pin_move_that_changes_a_comment_next_to_an_unread_link_needs_no_bump() {
    let f = pinned_linked_sample(TASTY_B_FN, "alias.rs", "sample.rs");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("nothing to judge"), "{text}");
}

/// A // inside a string of a tasty crate is no comment.
#[test]
fn a_pin_move_that_changes_slashes_in_a_string_demands_a_bump() {
    let f = PinFixture::new();
    let lib = |url: &str| format!("pub fn b() -> &'static str {{\n    \"http://{url}\"\n}}\n");
    f.tasty_write("crates/tasty-b/src/lib.rs", &lib("one"));
    let t2 = f.tasty_commit("return a url");
    f.move_pin(&t2);
    f.commit("move the pin to the url");
    f.tasty_write("crates/tasty-b/src/lib.rs", &lib("two"));
    let t3 = f.tasty_commit("change the url");
    f.move_pin(&t3);
    f.commit("move the pin");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("crates/tasty-b/src/lib.rs"), "{text}");
}

/// Case 5: A file inside the crate but outside src/ (read with include_str!) is content.
#[test]
fn a_pin_move_that_changes_a_crate_file_outside_src_is_content() {
    let f = PinFixture::new();
    f.tasty_write("crates/tasty-a/themes/x.toml", "accent = 2\n");
    let t2 = f.tasty_commit("change a theme");
    f.move_pin(&t2);
    f.commit("move the pin");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("crates/tasty-a/themes/x.toml"), "{text}");
    assert!(!text.contains("crates/tasty-plugin-beta:"), "{text}");
}

/// Case 6: A listed input at the tasty root (lang/) reaches only the plugins that link its crate.
#[test]
fn a_pin_move_that_changes_a_listed_root_input_flags_its_crate() {
    let f = PinFixture::new();
    f.tasty_write("lang/en.toml", "hello = \"Hi\"\n");
    let t2 = f.tasty_commit("change a string");
    f.move_pin(&t2);
    f.commit("move the pin");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("tasty-i18n 0.1.0 → 0.1.0"), "{text}");
    assert!(text.contains("lang/en.toml"), "{text}");
    assert!(
        text.contains("crates/tasty-plugin-alpha: shipped content changed"),
        "{text}"
    );
    assert!(!text.contains("crates/tasty-plugin-beta:"), "{text}");
}

/// Case 7: An unlisted path outside a crate stops the check.
#[test]
fn a_pin_move_with_an_unlisted_outside_input_is_undecidable() {
    let f = PinFixture::new();
    f.tasty_write("other/x.txt", "data\n");
    f.tasty_write(
        "crates/tasty-b/src/lib.rs",
        "pub const X: &str = include_str!(\"../../../other/x.txt\");\npub fn b() -> u32 {\n    2\n}\n",
    );
    let t2 = f.tasty_commit("read a file outside the crate");
    f.move_pin(&t2);
    f.commit("move the pin");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("tasty-b reads other/x.txt outside its crate"),
        "{text}"
    );
    assert!(text.contains("tasty-extra-inputs.txt"), "{text}");
}

// The outside input check also takes the include calls read as Rust tokens.

impl PinFixture {
    /// tasty with `files`, pinned; then `change` and another pin move.
    fn tasty_moved_twice(files: &[(&str, &str)], change: &[(&str, &str)]) -> PinFixture {
        PinFixture::tasty_moved_twice_with_links(files, &[], change)
    }

    /// tasty_moved_twice with the links `(path, target)` added before the first pin move.
    fn tasty_moved_twice_with_links(
        files: &[(&str, &str)],
        links: &[(&str, &str)],
        change: &[(&str, &str)],
    ) -> PinFixture {
        let f = PinFixture::new();
        for (rel, body) in files {
            f.tasty_write(rel, body);
        }
        for (rel, target) in links {
            let path = f.tasty.join(rel);
            fs::create_dir_all(path.parent().expect("a parent")).expect("create the parent");
            std::os::unix::fs::symlink(target, &path).expect("link");
        }
        let t2 = f.tasty_commit("add the inputs");
        f.move_pin(&t2);
        f.commit("move the pin to the inputs");
        for (rel, body) in change {
            f.tasty_write(rel, body);
        }
        let t3 = f.tasty_commit("change an input");
        f.move_pin(&t3);
        f.commit("move the pin past the change");
        f
    }
}

const TASTY_B_FN: &str = "pub fn b() -> u32 {\n    2\n}\n";

/// Each `(label, files)`: tasty-b with `files` and other/x.txt, then a pin move that changes
/// only other/x.txt, stops the check with `want`.
fn outside_cases(cases: &[(&str, Vec<(&str, String)>)], want: &str) {
    outside_cases_of("other/x.txt", cases, want);
}

/// outside_cases with `other` in place of other/x.txt.
fn outside_cases_of(other: &str, cases: &[(&str, Vec<(&str, String)>)], want: &str) {
    let mut failures = Vec::new();
    for (label, files) in cases {
        let mut all: Vec<(&str, &str)> = vec![(other, "one\n")];
        all.extend(files.iter().map(|(p, b)| (*p, b.as_str())));
        let f = PinFixture::tasty_moved_twice(&all, &[(other, "two\n")]);
        let (code, text) = f.check(&HEAD_RANGE);
        if code != 2 || !text.contains(want) {
            failures.push(format!(
                "{label}: want exit 2 with {want:?}, got exit {code}:\n{text}"
            ));
        }
    }
    assert_cases(failures);
}

fn tasty_b_lib(line: &str) -> Vec<(&'static str, String)> {
    vec![("crates/tasty-b/src/lib.rs", format!("{line}\n{TASTY_B_FN}"))]
}

const OTHER_X: &str = "tasty-b reads other/x.txt outside its crate (crates/tasty-b/src/";

#[test]
fn an_include_reading_outside_its_crate_over_several_lines_is_undecidable() {
    outside_cases(
        &[(
            "over three lines",
            tasty_b_lib("pub const X: &str = include_str!(\n    \"../../../other/x.txt\"\n);"),
        )],
        OTHER_X,
    );
}

#[test]
fn an_include_through_a_path_macro_reading_outside_its_crate_is_undecidable() {
    let def = "macro_rules! path { ($p:literal) => { $p }; }\n";
    outside_cases(
        &[
            (
                "one line",
                tasty_b_lib(&format!(
                    "{def}pub const X: &str = include_str!(path!(\"../../../other/x.txt\"));"
                )),
            ),
            (
                "over three lines",
                tasty_b_lib(&format!(
                    "{def}pub const X: &str = include_str!(\n    path!(\"../../../other/x.txt\")\n);"
                )),
            ),
        ],
        OTHER_X,
    );
}

#[test]
fn an_included_fragment_reading_outside_its_crate_is_undecidable() {
    let mut cases = Vec::new();
    for (label, body) in [
        (
            "one line",
            "pub const X: &str = include_str!(\"../../../other/x.txt\");\n",
        ),
        (
            "over three lines",
            "pub const X: &str = include_str!(\n    \"../../../other/x.txt\"\n);\n",
        ),
    ] {
        let mut files = tasty_b_lib("include!(\"body.inc\");");
        files.push(("crates/tasty-b/src/body.inc", body.to_string()));
        cases.push((label, files));
    }
    outside_cases(&cases, OTHER_X);
}

/// Each `(label, files)`: tasty-b with `files` and other/x.txt, then a pin move that changes
/// only other/x.txt, passes: the files name no call that reads it.
fn not_outside_cases(cases: &[(&str, Vec<(&str, String)>)]) {
    let mut failures = Vec::new();
    for (label, files) in cases {
        let mut all: Vec<(&str, &str)> = vec![("other/x.txt", "one\n")];
        all.extend(files.iter().map(|(p, b)| (*p, b.as_str())));
        let f = PinFixture::tasty_moved_twice(&all, &[("other/x.txt", "two\n")]);
        let (code, text) = f.check(&HEAD_RANGE);
        if code != 0 {
            failures.push(format!("{label}: want exit 0, got exit {code}:\n{text}"));
        }
    }
    assert_cases(failures);
}

/// A call written in a comment or a string is no call, also when the text search finds its
/// name and a ../ path on the line (mask_literals and path_candidate in the script). A raw
/// string whose ../ sits between two quotes inside it is read whole as a path, which goes up
/// from a name that is no directory of the tree: the check stops there, as it cannot tell
/// such a string from one that is the path. In the last file only concat names the file for
/// the token reading.
#[test]
fn an_include_name_in_a_comment_or_a_string_is_no_outside_input() {
    not_outside_cases(&[
        (
            "a block comment next to a real concat!",
            tasty_b_lib(
                "pub const A: &str = concat!(\"a\"); /* include_str!(\"../../../other/x.txt\") */",
            ),
        ),
        (
            "a directive in a block comment",
            tasty_b_lib(
                "pub const A: &str = concat!(\"a\"); /* \"cargo:rerun-if-changed=../../../other/x.txt\" */",
            ),
        ),
        (
            "a block comment on a line with the key of a directive",
            tasty_b_lib(
                "pub const A: &str = concat!(\"a\"); /* rerun-if-changed include_str!(\"../../../other/x.txt\") */",
            ),
        ),
    ]);
    outside_cases(
        &[
            (
                "a raw string",
                tasty_b_lib("pub const S: &str = r#\"include_str!(\"../../../other/x.txt\")\"#;"),
            ),
            (
                "a raw string with concat! alone",
                tasty_b_lib("pub const S: &str = r#\"concat!(\"../../../other/x.txt\")\"#;"),
            ),
        ],
        "which is no directory of the tree",
    );
}

/// A real string with ../ still counts in a file the tokens read, whatever name calls it
/// (path_candidate in the script): here only a comment or another string on the line names
/// an include.
#[test]
fn a_path_called_through_an_alias_or_a_macro_still_stops_the_check() {
    outside_cases(
        &[
            (
                "an alias",
                tasty_b_lib(
                    "use std::include_str as load;\n\
                     pub const DATA: &str = /* include_str! */ load!(\"../../../other/x.txt\");",
                ),
            ),
            (
                "a macro that wraps it",
                tasty_b_lib(
                    "macro_rules! inc {\n    ($p:literal) => {\n        include_str!($p)\n    };\n}\n\
                     pub const DATA: &str = /* include_str! through inc */ inc!(\"../../../other/x.txt\");",
                ),
            ),
            (
                "a raw string",
                tasty_b_lib(
                    "use std::include_str as load;\n\
                     pub const DATA: &str = /* include_str! */ load!(r#\"../../../other/x.txt\"#);",
                ),
            ),
            (
                "a raw string that opens with a quote",
                tasty_b_lib(
                    "use std::include_str as load;\n\
                     pub const DATA: &str = /* include_str! */ load!(r#\"\"dir/../../../../other/x.txt\"#);",
                ),
            ),
            (
                "an alias after a raw string whose quoted part stays in the crate",
                with_file(
                    tasty_b_lib(
                        "use std::include_str as load;\n\
                         pub const DATA: (&str, &str) = /* include_str! */ \
                         (r#\"a/b/c\"x/../../../../other/x.txt\"#, load!(\"../../../other/x.txt\"));",
                    ),
                    "crates/tasty-b/src/a/b/c\"x/keep",
                ),
            ),
            (
                "an alias after a string whose quoted part stays in the crate",
                with_file(
                    tasty_b_lib(
                        "use std::include_str as load;\n\
                         pub const DATA: (&str, &str) = /* include_str! */ \
                         (\"a/b/c\\\"x/../../../../other/x.txt\", load!(\"../../../other/x.txt\"));",
                    ),
                    "crates/tasty-b/src/a/b/c\\\"x/keep",
                ),
            ),
            (
                "a raw string whose own whole text leaves the crate after a quoted part",
                with_file(
                    tasty_b_lib(
                        "use std::include_str as load;\n\
                         pub const DATA: &str = /* include_str! */ load!(r#\"../a\"b/../../../other/x.txt\"#);",
                    ),
                    "crates/tasty-b/a\"b/keep",
                ),
            ),
            (
                "an alias after a string that stays in the crate",
                with_file(
                    tasty_b_lib(
                        "use std::include_str as load;\n\
                         pub const DATA: (&str, &str) = /* include_str! */ (\"../keep\", load!(\"../../../other/x.txt\"));",
                    ),
                    "crates/tasty-b/keep",
                ),
            ),
        ],
        "tasty-b reads other/x.txt outside its crate",
    );
    // The raw string is read whole as a path first, which goes up from a name that is no
    // directory of the tree.
    outside_cases(
        &[(
            "an alias after a raw string that names an include",
            tasty_b_lib(
                "use std::include_str as load;\n\
                 pub const DATA: (&str, &str) = (r#\"include_str!(\"in/../keep\")\"#, load!(\"../../../other/x.txt\"));",
            ),
        )],
        "which is no directory of the tree",
    );
}

/// A string whose path has ../ only between two quotes inside it, neither at its opening
/// nor at its closing quote, is still read whole as the path (path_candidate).
#[test]
fn a_path_between_two_quotes_inside_a_string_still_stops_the_check() {
    outside_cases_of(
        "other/x\"b",
        &[(
            "a raw string",
            with_file(
                tasty_b_lib(
                    "use std::include_str as load;\n\
                     pub const DATA: &str = /* include_str! */ load!(r#\"a\"/../../../../other/x\"b\"#);",
                ),
                "crates/tasty-b/src/a\"/keep",
            ),
        )],
        "tasty-b reads other/x\"b outside its crate",
    );
    // The text search reads the escapes of a string as they are written.
    outside_cases_of(
        "other/x\\\"b",
        &[(
            "a string",
            with_file(
                tasty_b_lib(
                    "use std::include_str as load;\n\
                     pub const DATA: &str = /* include_str! */ load!(\"a\\\"/../../../../other/x\\\"b\");",
                ),
                "crates/tasty-b/src/a\\\"/keep",
            ),
        )],
        "tasty-b reads other/x\\\"b outside its crate",
    );
}

/// <files> with a file at <path> too.
fn with_file(
    mut files: Vec<(&'static str, String)>,
    path: &'static str,
) -> Vec<(&'static str, String)> {
    files.push((path, "keep\n".to_string()));
    files
}

/// A string whose quoted text closes at an escaped quote before its own end still counts
/// from its opening quote: the path it reads, other/x.txt" here, is outside the crate.
#[test]
fn a_path_string_with_an_escaped_quote_still_stops_the_check() {
    outside_cases(
        &[(
            "an alias",
            tasty_b_lib(
                "use std::include_str as load;\n\
                 pub const DATA: &str = /* include_str! */ load!(\"../../../other/x.txt\\\"\");",
            ),
        )],
        "tasty-b reads other/x.txt",
    );
}

/// A file whose tokens are not read to its end, here for a comment left open, is searched
/// as text as before: its comments are not blanked out, so the path in one still stops the
/// check.
#[test]
fn a_file_read_only_in_part_keeps_its_comments_for_the_text_search() {
    let mut files = tasty_b_lib("");
    files.push((
        "crates/tasty-b/src/unreferenced.rs",
        "/* concat!(\"../../../other/x.txt\") */\n/*\n".to_string(),
    ));
    outside_cases(
        &[("a comment left open", files)],
        "tasty-b reads other/x.txt outside its crate",
    );
}

/// A file that the tokens do not read, such as a build script named generator.inc, is
/// still searched as text, line by line.
#[test]
fn a_file_the_tokens_do_not_read_is_still_searched_as_text() {
    let f = PinFixture::tasty_moved_twice(
        &[
            ("crates/outside.txt", "one\n"),
            (
                "crates/tasty-b/Cargo.toml",
                "[package]\nname = \"tasty-b\"\nversion = \"0.1.0\"\nedition = \"2021\"\nbuild = \"generator.inc\"\n",
            ),
            (
                "crates/tasty-b/generator.inc",
                "fn main() {\n    let _ = include_str!(concat!(\"../../crates/outside.txt\"));\n}\n",
            ),
        ],
        &[("crates/outside.txt", "two\n")],
    );
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("tasty-b reads crates/outside.txt outside its crate"),
        "{text}"
    );
}

/// Before the text search the string literals and comments are blanked out of the line by
/// awk; when that awk fails, the check stops instead of searching an empty line and losing
/// its candidate. Only the awk that blanks the literals fails here.
#[test]
fn a_line_whose_literals_cannot_be_blanked_is_undecidable() {
    const MARK: &str = "zz-blank-literals-died-here";
    let f = PinFixture::tasty_moved_twice(
        &[
            ("other/x.txt", "one\n"),
            (
                "crates/tasty-b/src/lib.rs",
                &format!(
                    "pub const S: &str = include_str!(concat!(\"../../../other/\", \"x.txt\"));\n{TASTY_B_FN}"
                ),
            ),
        ],
        &[("other/x.txt", "two\n")],
    );
    let stub = tempfile::tempdir().expect("stub dir");
    support::write_executable(
        &stub.path().join("awk"),
        format!(
            "#!/bin/sh\ncase \"$*\" in *'($1 == \"lit\" || $1 == \"str\" || $1 == \"cmt\") && $3'*) echo {MARK} >&2; exit 68 ;; esac\nexec \"{real}\" \"$@\"\n",
            real = real_tool("awk")
        ),
    )
    .expect("write the stub");
    let mut cmd = f.command(false);
    cmd.env("PATH", path_with(stub.path()));
    let (code, text) = run(cmd, &HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("cannot blank the literals of "), "{text}");
    assert!(
        text.contains(MARK),
        "the stand-in did not fail the blanking:\n{text}"
    );
}

#[test]
fn an_escaped_outside_path_is_undecidable() {
    outside_cases(
        &[(
            "escaped dots",
            tasty_b_lib(
                "pub const X: &str = include_str!(\"\\x2e\\x2e/\\x2e\\x2e/\\x2e\\x2e/other/x.txt\");",
            ),
        )],
        OTHER_X,
    );
}

/// The path that a macro builds is no literal: the string with ../ in its arguments is read
/// as a line is, so the listed lang/ of tasty-i18n is judged, also from a doc comment of the
/// macro.
#[test]
fn a_macro_built_include_of_a_listed_root_input_is_judged() {
    let lib = "/// The built-in languages.\nmacro_rules! builtin_languages {\n    ($($code:literal),*) => {\n        \
               pub const BUILTIN: &[(&str, &str)] = &[$(\n            ($code, include_str!(concat!(\"../../../lang/\", $code, \".toml\"))),\n        )*];\n    };\n}\n\
               builtin_languages!(\"en\");\n";
    let f = PinFixture::tasty_moved_twice(
        &[("crates/tasty-i18n/src/lib.rs", lib)],
        &[("lang/en.toml", "hello = \"Hi\"\n")],
    );
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        reasons_of(&text, "alpha")
            .iter()
            .any(|r| r.starts_with("tasty-i18n ") && r.contains("lang/en.toml")),
        "{text}"
    );
}

/// tasty-b reads `lit` (which comes back into the crate) and `dir`/keep exists; a change of
/// crates/tasty-b/src/help.txt alone is a change of the crate.
fn assert_resolves_inside_the_crate(lit: &str, dir: &str) {
    let f = PinFixture::tasty_moved_twice(
        &[
            (&format!("{dir}/keep"), "keep\n"),
            ("crates/tasty-b/src/help.txt", "one\n"),
            (
                "crates/tasty-b/src/lib.rs",
                &format!("pub const H: &str = include_str!(\"{lit}\");\n{TASTY_B_FN}"),
            ),
        ],
        &[("crates/tasty-b/src/help.txt", "two\n")],
    );
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{lit}:\n{text}");
    assert!(
        reasons_of(&text, "beta")
            .iter()
            .any(|r| r.contains("changed: crates/tasty-b/src/help.txt")),
        "{lit}:\n{text}"
    );
}

/// The decoded path is resolved whole, so an escaped quote in it does not cut it.
#[test]
fn an_include_path_that_resolves_inside_its_crate_is_not_cut_at_an_escaped_quote() {
    assert_resolves_inside_the_crate(
        "../../../other/\\\"dir/../../crates/tasty-b/src/help.txt",
        "other/\"dir",
    );
}

/// A brace is cut only from a path guessed from the text (a format string), not from a
/// decoded literal.
#[test]
fn a_resolved_include_path_is_not_cut_at_a_brace() {
    assert_resolves_inside_the_crate("../../../{dir}/../crates/tasty-b/src/help.txt", "{dir}");
}

/// A string of a resolved include is taken out of the line before the text search, so a
/// build directive after it on the same line is still read, with its own path.
#[test]
fn a_build_directive_after_a_resolved_include_on_the_same_line_is_still_read() {
    let f = PinFixture::tasty_moved_twice(
        &[
            ("crates/outside.txt", "one\n"),
            ("crates/tasty-b/data.txt", "data\n"),
            (
                "crates/tasty-b/build.rs",
                "fn main() {\n    let _ = include_str!(\"data.txt\"); /* ../rerun-if-changed=../outside.txt */ \
                 println!(\"cargo:rerun-if-changed=../outside.txt\");\n}\n",
            ),
        ],
        &[("crates/outside.txt", "two\n")],
    );
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "tasty-b reads crates/outside.txt outside its crate (crates/tasty-b/build.rs)",
    );
}

/// A build directive is read within its own quotes: the closing quote of a string before it
/// and a comment that names rerun-if-changed= do not swallow it.
#[test]
fn a_build_directive_after_another_string_and_a_comment_is_still_read() {
    let f = PinFixture::tasty_moved_twice(
        &[
            ("crates/outside.txt", "one\n"),
            ("crates/tasty-b/data.txt", "data\n"),
            ("crates/tasty-b/sub/keep", "keep\n"),
            (
                "crates/tasty-b/build.rs",
                "fn main() {\n    let _ = include_str!(\"sub/../data.txt\"); let _ = \"prefix\"; \
                 /* rerun-if-changed=sub/../data.txt */ \
                 println!(\"cargo:rerun-if-changed=../outside.txt\");\n}\n",
            ),
        ],
        &[("crates/outside.txt", "two\n")],
    );
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "tasty-b reads crates/outside.txt outside its crate (crates/tasty-b/build.rs)",
    );
}

/// rustc goes up from the target of a link, but the path is folded as written: a .. step
/// right after a link is undecidable.
#[test]
fn an_include_path_that_goes_up_from_a_link_is_undecidable() {
    let f = PinFixture::tasty_moved_twice_with_links(
        &[
            (
                "crates/tasty-b/src/lib.rs",
                &format!("include!(\"link/../body.inc\");\n{TASTY_B_FN}"),
            ),
            ("other/sub/keep", "keep\n"),
            (
                "other/body.inc",
                "pub const H: &str = include_str!(\"help.md\");\n",
            ),
            ("other/help.md", "one\n"),
        ],
        &[("crates/tasty-b/src/link", "../../../other/sub")],
        &[("other/help.md", "two\n")],
    );
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "a path that goes up from the link crates/tasty-b/src/link",
    );
}

/// The same holds for a path that include_str! reads: the file is the one under the target
/// of the link, not the one the folded path names.
#[test]
fn a_text_include_path_that_goes_up_from_a_link_is_undecidable() {
    let f = PinFixture::tasty_moved_twice_with_links(
        &[
            (
                "crates/tasty-b/src/lib.rs",
                &format!("pub const H: &str = include_str!(\"link/../help.txt\");\n{TASTY_B_FN}"),
            ),
            ("other/sub/keep", "keep\n"),
            ("other/help.txt", "one\n"),
        ],
        &[("crates/tasty-b/src/link", "../../../other/sub")],
        &[("other/help.txt", "two\n")],
    );
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "a path that goes up from the link crates/tasty-b/src/link",
    );
}

/// A link below another link has no entry of its own in the tree, so a .. step after it
/// cannot be told from one after a directory: a .. step that leaves a path without an
/// entry is undecidable when the nearest entry above it is a link. Here the file read is
/// src/d/e/help.md, while the folded path names src/a/help.md.
#[test]
fn an_include_path_that_goes_up_from_a_link_below_a_link_is_undecidable() {
    let f = PinFixture::tasty_moved_twice_with_links(
        &[
            (
                "crates/tasty-b/src/lib.rs",
                &format!("pub const H: &str = include_str!(\"a/l2/../help.md\");\n{TASTY_B_FN}"),
            ),
            ("crates/tasty-b/src/d/help.md", "a\n"),
            ("crates/tasty-b/src/d/e/help.md", "a\n"),
            ("crates/tasty-b/src/d/e/f/keep", "keep\n"),
        ],
        &[
            ("crates/tasty-b/src/a", "d"),
            ("crates/tasty-b/src/d/l2", "e/f"),
        ],
        &[("crates/tasty-b/src/d/e/help.md", "b\n")],
    );
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "crates/tasty-b/src/lib.rs reads crates/tasty-b/src/a/l2/../help.md, a path that goes up \
         from crates/tasty-b/src/a/l2, which is below the link crates/tasty-b/src/a",
    );
}

/// The target of a link is folded as written too, so a .. step in it right after a link is
/// undecidable: alias.inc opens dirlink/../gen/build.rs, which is nested/gen/build.rs, the
/// build script of another package, not gen/build.rs.
#[test]
fn a_link_target_that_goes_up_from_a_link_is_undecidable() {
    let f = PinFixture::tasty_moved_twice_with_links(
        &[
            ("crates/tasty-b/build.rs", "include!(\"alias.inc\");\n"),
            ("crates/tasty-b/nested/level/keep", "keep\n"),
            (
                "crates/tasty-b/nested/gen/Cargo.toml",
                "[package]\nname = \"gen\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "crates/tasty-b/nested/gen/build.rs",
                "fn main() {\n    println!(\"cargo:rerun-if-changed=../outside.txt\");\n}\n",
            ),
            ("crates/outside.txt", "one\n"),
        ],
        &[
            ("crates/tasty-b/alias.inc", "dirlink/../gen/build.rs"),
            ("crates/tasty-b/dirlink", "nested/level"),
        ],
        &[("crates/outside.txt", "two\n")],
    );
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "crates/tasty-b/alias.inc opens the link crates/tasty-b/alias.inc, whose target is \
         crates/tasty-b/dirlink/../gen/build.rs, a path that goes up from the link \
         crates/tasty-b/dirlink",
    );
}

/// A .. step that leaves a directory of the tree, with no link on the way, is folded as
/// before: the file is in the crate and its change is a change of the crate.
#[test]
fn an_include_path_that_goes_up_from_a_directory_is_compared() {
    let f = PinFixture::tasty_moved_twice(
        &[
            ("crates/tasty-b/src/sub/keep", "keep\n"),
            ("crates/tasty-b/src/data.txt", "one\n"),
            (
                "crates/tasty-b/src/lib.rs",
                &format!("pub const H: &str = include_str!(\"sub/../data.txt\");\n{TASTY_B_FN}"),
            ),
        ],
        &[("crates/tasty-b/src/data.txt", "two\n")],
    );
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        reasons_of(&text, "beta")
            .iter()
            .any(|r| r.contains("changed: crates/tasty-b/src/data.txt")),
        "{text}"
    );
}

/// The shipped sources leave a call inside a doc attribute out before the link steps are
/// checked, so a doc include through a link in a test module does not stop the check. The
/// outside input check still reads doc attributes, so the same call in a shipped file does.
#[test]
fn a_doc_include_through_a_link_stops_only_where_doc_attributes_are_read() {
    let doc = "#![doc = include_str!(\"link/../help.md\")]\n";
    let mut failures = Vec::new();
    for (label, lib, tests, code_want) in [
        (
            "test module",
            format!("#[cfg(test)]\nmod tests;\n{TASTY_B_FN}"),
            Some(format!("{doc}#[test]\nfn t() {{}}\n")),
            0,
        ),
        ("shipped file", format!("{doc}{TASTY_B_FN}"), None, 2),
    ] {
        let mut files = vec![
            ("crates/tasty-b/src/sub/keep", "keep\n"),
            ("crates/tasty-b/src/help.md", "one\n"),
            ("crates/tasty-b/src/lib.rs", lib.as_str()),
        ];
        if let Some(t) = &tests {
            files.push(("crates/tasty-b/src/tests.rs", t.as_str()));
        }
        let f = PinFixture::tasty_moved_twice_with_links(
            &files,
            &[("crates/tasty-b/src/link", "sub")],
            &[("crates/tasty-b/src/help.md", "two\n")],
        );
        let (code, text) = f.check(&HEAD_RANGE);
        let ok = code == code_want
            && (code_want != 2
                || text.contains("a path that goes up from the link crates/tasty-b/src/link"));
        if !ok {
            failures.push(format!(
                "{label}: want exit {code_want}, got exit {code}:\n{text}"
            ));
        }
    }
    assert_cases(failures);
}

/// A path that the build script makes has no entry in the tree, and the tree cannot tell
/// whether it is a directory or a link, so a .. step after it is undecidable. For a link
/// the file read is the one beside its target (src/real/help.md here), not the folded
/// src/help.md. For a plain directory (create_dir_all) the folded path is right, and the
/// stop is a false refusal: it is kept on the safe side, since the two cannot be told
/// apart.
#[test]
fn an_include_path_that_goes_up_from_a_path_the_build_makes_is_undecidable() {
    let want = "crates/tasty-b/src/lib.rs reads crates/tasty-b/src/dir/../help.md, a path that goes \
                up from crates/tasty-b/src/dir, which is no directory of the tree";
    let mut failures = Vec::new();
    for (label, make, changed) in [
        (
            "a directory",
            "std::fs::create_dir_all(\"src/dir\").unwrap();",
            "crates/tasty-b/src/help.md",
        ),
        (
            "a link",
            "std::os::unix::fs::symlink(\"real/sub\", \"src/dir\").unwrap();",
            "crates/tasty-b/src/real/help.md",
        ),
    ] {
        let build = format!("fn main() {{\n    {make}\n}}\n");
        let f = PinFixture::tasty_moved_twice(
            &[
                ("crates/tasty-b/build.rs", &build),
                ("crates/tasty-b/src/real/sub/keep", "keep\n"),
                ("crates/tasty-b/src/help.md", "top\n"),
                ("crates/tasty-b/src/real/help.md", "old\n"),
                (
                    "crates/tasty-b/src/lib.rs",
                    &format!("pub const H: &str = include_str!(\"dir/../help.md\");\n{TASTY_B_FN}"),
                ),
            ],
            &[(changed, "new\n")],
        );
        let (code, text) = f.check(&HEAD_RANGE);
        if code != 2 || !text.contains(want) {
            failures.push(format!(
                "{label}: want exit 2 with {want:?}, got exit {code}:\n{text}"
            ));
        }
    }
    assert_cases(failures);
}

/// A directory that a .. step leaves and that git cannot look up is undecidable, not taken
/// as no link. Only the lookup of that directory fails here.
#[test]
fn a_link_step_lookup_that_fails_is_undecidable() {
    const MARK: &str = "zz-link-step-lookup-died-here";
    let f = PinFixture::tasty_moved_twice(
        &[
            ("crates/tasty-b/src/sub/keep", "keep\n"),
            ("crates/tasty-b/src/help.txt", "one\n"),
            (
                "crates/tasty-b/src/lib.rs",
                &format!("pub const H: &str = include_str!(\"sub/../help.txt\");\n{TASTY_B_FN}"),
            ),
        ],
        &[("crates/tasty-b/src/help.txt", "two\n")],
    );
    let stub = tempfile::tempdir().expect("stub dir");
    support::write_executable(
        &stub.path().join("git"),
        format!(
            "#!/bin/sh\ncase \" $* \" in *\" ls-tree \"*\" crates/tasty-b/src/sub \"*) echo {MARK} >&2; exit 68 ;; esac\nexec \"{real}\" \"$@\"\n",
            real = real_git()
        ),
    )
    .expect("write the stub");
    let mut cmd = f.command(false);
    cmd.env("PATH", path_with(stub.path()));
    let (code, text) = run(cmd, &HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("cannot read the tree entry of crates/tasty-b/src/sub at "),
        "{text}"
    );
    assert!(
        text.contains(MARK),
        "the stand-in did not fail the lookup:\n{text}"
    );
}

/// The list of include paths with a .. step comes from awk; when awk fails, the check stops
/// instead of reading the list as empty and skipping the link steps. Only the awk that
/// makes that list fails here.
#[test]
fn an_include_path_list_that_cannot_be_made_is_undecidable() {
    const MARK: &str = "zz-link-step-list-died-here";
    let f = PinFixture::tasty_moved_twice(
        &[
            ("crates/tasty-b/src/sub/keep", "keep\n"),
            ("crates/tasty-b/src/help.txt", "one\n"),
            (
                "crates/tasty-b/src/lib.rs",
                &format!("pub const H: &str = include_str!(\"sub/../help.txt\");\n{TASTY_B_FN}"),
            ),
        ],
        &[("crates/tasty-b/src/help.txt", "two\n")],
    );
    let stub = tempfile::tempdir().expect("stub dir");
    support::write_executable(
        &stub.path().join("awk"),
        format!(
            "#!/bin/sh\ncase \"$*\" in *'index($8, \"..\")'*) echo {MARK} >&2; exit 68 ;; esac\nexec \"{real}\" \"$@\"\n",
            real = real_tool("awk")
        ),
    )
    .expect("write the stub");
    let mut cmd = f.command(false);
    cmd.env("PATH", path_with(stub.path()));
    let (code, text) = run(cmd, &HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("cannot list the include paths of "), "{text}");
    assert!(
        text.contains(MARK),
        "the stand-in did not fail the list:\n{text}"
    );
}

/// The same holds for the list of include! paths to follow: an awk that fails there stops
/// the check instead of leaving the included files unread.
#[test]
fn an_include_list_to_follow_that_cannot_be_made_is_undecidable() {
    const MARK: &str = "zz-include-list-died-here";
    let f = PinFixture::tasty_moved_twice(
        &[
            (
                "crates/tasty-b/src/body.inc",
                "pub const H: &str = include_str!(\"help.txt\");\n",
            ),
            ("crates/tasty-b/src/help.txt", "one\n"),
            (
                "crates/tasty-b/src/lib.rs",
                &format!("include!(\"body.inc\");\n{TASTY_B_FN}"),
            ),
        ],
        &[("crates/tasty-b/src/help.txt", "two\n")],
    );
    let stub = tempfile::tempdir().expect("stub dir");
    support::write_executable(
        &stub.path().join("awk"),
        format!(
            "#!/bin/sh\ncase \"$*\" in *'$2 == \"include\" && $4 == 0'*) echo {MARK} >&2; exit 68 ;; esac\nexec \"{real}\" \"$@\"\n",
            real = real_tool("awk")
        ),
    )
    .expect("write the stub");
    let mut cmd = f.command(false);
    cmd.env("PATH", path_with(stub.path()));
    let (code, text) = run(cmd, &HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("cannot list the include! paths of "),
        "{text}"
    );
    assert!(
        text.contains(MARK),
        "the stand-in did not fail the list:\n{text}"
    );
}

/// The build script of a nested package opened under another name, through a link, is still
/// that build script.
#[test]
fn a_nested_build_script_included_through_a_link_is_undecidable() {
    let f = PinFixture::tasty_moved_twice_with_links(
        &[
            (
                "crates/tasty-b/nested/Cargo.toml",
                "[package]\nname = \"nested\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "crates/tasty-b/nested/build.rs",
                "fn main() {\n    println!(\"cargo:rerun-if-changed=../outside.txt\");\n}\n",
            ),
            ("crates/tasty-b/build.rs", "include!(\"alias.inc\");\n"),
            ("crates/outside.txt", "one\n"),
        ],
        &[("crates/tasty-b/alias.inc", "nested/build.rs")],
        &[("crates/outside.txt", "two\n")],
    );
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "tasty-b uses crates/tasty-b/nested/build.rs, the build script of another package \
         (crates/tasty-b/nested/Cargo.toml), as a source",
    );
}

/// A build directive string is also taken out of the line before the text search, so a
/// comment before it that names rerun-if-changed= with ../ is not read as a path that runs
/// up to the quote of the directive.
#[test]
fn a_comment_before_a_build_directive_is_not_read_as_its_path() {
    let f = PinFixture::tasty_moved_twice(
        &[(
            "crates/tasty-b/build.rs",
            "fn main() {\n    let _ = \"prefix\"; /* rerun-if-changed=../../junk.txt */ \
             println!(\"cargo:rerun-if-changed=build.rs\");\n}\n",
        )],
        &[(
            "crates/tasty-b/src/lib.rs",
            "pub fn b() -> u32 {\n    3\n}\n",
        )],
    );
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        reasons_of(&text, "beta")
            .iter()
            .any(|r| r.contains("changed: crates/tasty-b/src/lib.rs")),
        "{text}"
    );
}

/// Cargo splits the output of a build script at LF only and trims each line, so a string
/// that holds two directives on two lines (an escaped LF, an escaped byte 0x0a or a raw
/// string over two lines, also in a file with CR LF line ends, also indented by blanks, a
/// tab or a CR) names the path of each, while an escaped CR inside a line stays in the
/// path. A line that names another directive outright, such as a warning, is no input, also
/// when indented and next to a real directive on the same source line. A line whose prefix
/// a format argument may give is read as a directive, and so is a warning with a format
/// brace before rerun-if-changed=, whose argument may print an LF and a new prefix there. Two directives on one line are one
/// path, which stays in the crate.
#[test]
fn each_line_of_a_build_directive_string_is_read() {
    let want = "tasty-b reads crates/outside.txt outside its crate (crates/tasty-b/build.rs)";
    let mut failures = Vec::new();
    for (label, eol, call, code_want) in [
        (
            "escaped line break",
            "\n",
            r#"println!("cargo:rerun-if-changed=inside\"\ncargo:rerun-if-changed=../outside.txt");"#,
            2,
        ),
        (
            "escaped byte",
            "\n",
            r#"println!("cargo:rerun-if-changed=inside\x0acargo:rerun-if-changed=../outside.txt");"#,
            2,
        ),
        (
            "raw string",
            "\n",
            "println!(r\"cargo:rerun-if-changed=inside\ncargo:rerun-if-changed=../outside.txt\");",
            2,
        ),
        (
            "raw string, CR LF",
            "\r\n",
            "println!(r\"cargo:rerun-if-changed=inside\r\ncargo:rerun-if-changed=../outside.txt\");",
            2,
        ),
        (
            "CR LF, in the crate",
            "\r\n",
            "println!(r\"cargo:rerun-if-changed=build.rs\r\ncargo:rerun-if-changed=src/lib.rs\");",
            0,
        ),
        (
            "escaped CR",
            "\n",
            r#"println!("cargo:rerun-if-changed=sub\r/../../outside.txt");"#,
            2,
        ),
        (
            "escaped byte 0x0d",
            "\n",
            r#"println!("cargo:rerun-if-changed=sub\x0d/../../outside.txt");"#,
            2,
        ),
        (
            "escaped U+000D",
            "\n",
            r#"println!("cargo:rerun-if-changed=sub\u{d}/../../outside.txt");"#,
            2,
        ),
        (
            "cargo:: form",
            "\n",
            r#"println!("cargo::rerun-if-changed=../outside.txt");"#,
            2,
        ),
        (
            "warning",
            "\n",
            r#"println!("cargo::rerun-if-changed=build.rs\ncargo::warning=example rerun-if-changed=../outside.txt");"#,
            0,
        ),
        (
            "warning alone",
            "\n",
            r#"println!("cargo::warning=example rerun-if-changed=../outside.txt");"#,
            0,
        ),
        (
            "warning, then a directive on the same line",
            "\n",
            r#"println!("cargo::warning=a rerun-if-changed=b"); println!("cargo:rerun-if-changed=../outside.txt");"#,
            2,
        ),
        (
            "indented after a written LF",
            "\n",
            "println!(\"cargo:rerun-if-changed=build.rs\n    cargo:rerun-if-changed=../outside.txt\");",
            2,
        ),
        (
            "raw string, indented after a written LF",
            "\n",
            "println!(r\"cargo:rerun-if-changed=build.rs\n    cargo:rerun-if-changed=../outside.txt\");",
            2,
        ),
        (
            "tab after an escaped LF",
            "\n",
            r#"println!("cargo:rerun-if-changed=build.rs\n\tcargo:rerun-if-changed=../outside.txt");"#,
            2,
        ),
        (
            "CR after an escaped LF",
            "\n",
            r#"println!("cargo:rerun-if-changed=build.rs\n\rcargo:rerun-if-changed=../outside.txt");"#,
            2,
        ),
        (
            "indented warning",
            "\n",
            r#"println!("cargo:rerun-if-changed=build.rs\n    cargo::warning=example rerun-if-changed=../outside.txt");"#,
            0,
        ),
        (
            "prefix from a format argument after an LF",
            "\n",
            r#"println!("cargo:rerun-if-changed=build.rs\n{}rerun-if-changed=../outside.txt", "cargo:");"#,
            2,
        ),
        (
            "prefix from a format argument on a later line",
            "\n",
            r#"println!("building\n{}rerun-if-changed=../outside.txt", "cargo:");"#,
            2,
        ),
        (
            "name from a format argument",
            "\n",
            r#"println!("cargo:{}rerun-if-changed=../outside.txt", ":");"#,
            2,
        ),
        (
            "prefix in another string",
            "\n",
            r#"println!("cargo:{}", "rerun-if-changed=../outside.txt");"#,
            2,
        ),
        (
            "LF and prefix from a format argument in a warning",
            "\n",
            r#"println!("cargo::warning=x{}rerun-if-changed=../outside.txt", "\ncargo:");"#,
            2,
        ),
        (
            "LF and prefix from a named format argument in a warning",
            "\n",
            r#"let p = "\ncargo::"; println!("cargo::warning=x{p}rerun-if-changed=../outside.txt");"#,
            2,
        ),
        (
            "LF and prefix from a format argument, then a directive",
            "\n",
            r#"println!("cargo::warning=x{}rerun-if-changed=../outside.txt", "\ncargo::"); println!("cargo::rerun-if-changed=build.rs");"#,
            2,
        ),
        (
            "indented warning whose argument prints a directive",
            "\n",
            r#"println!("  cargo::warning={}rerun-if-changed=../outside.txt", "note\ncargo::");"#,
            2,
        ),
        (
            "warning whose argument prints a directive",
            "\n",
            r#"println!("cargo::warning={}rerun-if-changed=../outside.txt", "note\ncargo::");"#,
            2,
        ),
        (
            "cargo: warning whose argument prints a directive",
            "\n",
            r#"println!("cargo:warning={}rerun-if-changed=../outside.txt", "note\ncargo:");"#,
            2,
        ),
        (
            "warning with a format brace after the path only",
            "\n",
            r#"println!("cargo::warning=x rerun-if-changed=../outside.txt{}", "y");"#,
            0,
        ),
        (
            "one line",
            "\n",
            r#"println!("cargo:rerun-if-changed=inside rerun-if-changed=../outside.txt");"#,
            0,
        ),
    ] {
        let build = format!("fn main() {{{eol}    {call}{eol}}}{eol}");
        let f = PinFixture::tasty_moved_twice(
            &[
                ("crates/outside.txt", "one\n"),
                ("crates/tasty-b/build.rs", &build),
            ],
            &[("crates/outside.txt", "two\n")],
        );
        let (code, text) = f.check(&HEAD_RANGE);
        let ok = code == code_want && (code_want != 2 || text.contains(want));
        if !ok {
            failures.push(format!(
                "{label}: want exit {code_want}, got exit {code}:\n{text}"
            ));
        }
    }
    assert_cases(failures);
}

/// A path continued on the next line still climbs out of the crate, after a LF line end and
/// after a CR LF one.
#[test]
fn an_outside_path_after_a_line_continuation_is_undecidable() {
    let want = "tasty-b reads crates/outside.txt outside its crate (crates/tasty-b/build.rs)";
    let mut failures = Vec::new();
    for (label, eol) in [("LF", "\n"), ("CR LF", "\r\n")] {
        let build = format!(
            "fn main() {{{eol}    let _ = include_str!(\"\\{eol}        ../outside.txt\");{eol}}}{eol}"
        );
        let f = PinFixture::tasty_moved_twice(
            &[
                ("crates/outside.txt", "one\n"),
                ("crates/tasty-b/build.rs", &build),
            ],
            &[("crates/outside.txt", "two\n")],
        );
        let (code, text) = f.check(&HEAD_RANGE);
        if code != 2 || !text.contains(want) {
            failures.push(format!(
                "{label}: want exit 2 with {want:?}, got exit {code}:\n{text}"
            ));
        }
    }
    assert_cases(failures);
}

/// Case 8: The old commit cannot be found anywhere (no TASTY_GIT_DIR, not in the cargo database,
/// and the URL does not have it).
#[test]
fn a_pin_move_from_an_unreadable_commit_is_undecidable() {
    let f = PinFixture::new();
    let t1 = git_out(&f.tasty, &["rev-parse", "HEAD"]);
    let lock = fs::read_to_string(f.repo.join("Cargo.lock")).expect("read lock");
    let gone = "1111111111111111111111111111111111111111";
    write(&f.repo, "Cargo.lock", &lock.replace(&t1, gone));
    f.commit("a lock that names a commit nobody has");
    write(&f.repo, "Cargo.lock", &lock);
    f.commit("back to the real commit");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("cannot read file://"), "{text}");
    assert!(text.contains("11111111"), "{text}");
}

/// The first git on PATH, which a stand-in in front of it hands every other call to.
fn real_git() -> String {
    real_tool("git")
}

/// The first `name` on PATH, for a stand-in that hands the calls it does not fail on.
fn real_tool(name: &str) -> String {
    let path = std::env::var("PATH").unwrap_or_default();
    path.split(':')
        .filter(|d| !d.is_empty())
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("{name} on PATH"))
        .to_string_lossy()
        .into_owned()
}

/// The list of changed paths of a pin move comes from git; when git cannot give it, the
/// move is undecidable, not a move without changes. Only the diff of the pinned repository
/// (`git -C <dir> diff -z --name-only`) fails here, so no other branch stops first.
#[test]
fn a_pin_move_whose_changed_paths_cannot_be_listed_is_undecidable() {
    const MARK: &str = "zz-pin-diff-died-here";
    let f = PinFixture::new();
    f.tasty_write(
        "crates/tasty-a/src/lib.rs",
        &TASTY_A_LIB.replace("    1\n}\n\n#", "    10\n}\n\n#"),
    );
    let t2 = f.tasty_commit("change a");
    f.move_pin(&t2);
    f.commit("move the pin");

    let stub = tempfile::tempdir().expect("stub dir");
    support::write_executable(
        &stub.path().join("git"),
        format!(
            "#!/bin/sh\nif [ \"$1\" = -C ]; then case \" $* \" in *\" diff -z --name-only \"*) echo {MARK} >&2; exit 128 ;; esac; fi\nexec \"{real}\" \"$@\"\n",
            real = real_git()
        ),
    )
    .expect("write the stub");
    let mut cmd = f.command(false);
    cmd.env("PATH", path_with(stub.path()));
    let (code, text) = run(cmd, &HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("cannot list the paths of tasty-a that changed between"),
        "{text}"
    );
    assert!(
        text.contains(MARK),
        "the stand-in did not fail the diff:\n{text}"
    );
}

/// Case 15: A lower version together with a pin move is undecidable, not a pass.
#[test]
fn a_pin_move_with_a_lower_version_is_undecidable() {
    let f = PinFixture::new();
    f.bump("alpha", "0.1.5");
    f.commit("alpha at 0.1.5");
    f.tasty_write(
        "crates/tasty-a/src/lib.rs",
        &TASTY_A_LIB.replace("    1\n}\n\n#", "    10\n}\n\n#"),
    );
    let t2 = f.tasty_commit("change a");
    f.move_pin(&t2);
    f.bump("alpha", "0.1.4");
    f.commit("move the pin and lower alpha");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("the start of this range is newer than its end"),
        "{text}"
    );
}

// A crate at the root of its git repository: package_dirs_at gives it the directory ".".

const EXT_MANIFEST: &str = "[package]\nname = \"ext\"\nversion = \"1.0.0\"\nedition = \"2021\"\n";
const EXT_LIB: &str = "pub fn e() -> u32 {\n    1\n}\n";

impl PinFixture {
    /// The git repository whose root is the crate ext, next to the fixture repositories.
    fn ext_dir(&self) -> std::path::PathBuf {
        self.repo.parent().expect("temp dir").join("ext-src")
    }

    fn ext_write(&self, rel: &str, body: &str) {
        write(&self.ext_dir(), rel, body);
    }

    /// Makes the repository of ext with `manifest` at its root, src/lib.rs, README.md,
    /// tests/t.rs and `files`, pins ext in [workspace.dependencies] for beta, and commits.
    fn root_crate_source(&self, manifest: &str, files: &[(&str, &str)]) {
        self.root_crate_source_raw(manifest, files, &[]);
    }

    /// root_crate_source, with the files in `raw` stored as their bytes (no attribute applied
    /// on the way in).
    fn root_crate_source_raw(&self, manifest: &str, files: &[(&str, &str)], raw: &[&str]) {
        let e = self.ext_dir();
        fs::create_dir_all(&e).expect("ext dir");
        init_repo(&e);
        self.ext_write("Cargo.toml", manifest);
        self.ext_write("src/lib.rs", EXT_LIB);
        self.ext_write("README.md", "ext\n");
        self.ext_write("tests/t.rs", "#[test]\nfn t() {}\n");
        for (rel, body) in files {
            self.ext_write(rel, body);
        }
        commit_raw(&e, "ext seed", raw);
        let r1 = git_out(&e, &["rev-parse", "HEAD"]);
        self.add_entry(&format!(
            "ext = {{ git = \"file://{}\", rev = \"{r1}\" }}",
            e.display()
        ));
        self.edit_file(
            "crates/tasty-plugin-beta/Cargo.toml",
            "tasty-b.workspace = true\n",
            "tasty-b.workspace = true\next.workspace = true\n",
        );
        self.cargo(&["metadata", "--format-version", "1"]);
        self.commit("let beta use ext");
    }

    /// Commits the repository of ext and moves only the ext entry there (move_pin would move
    /// the tasty entries too), then commits.
    fn move_ext_pin(&self) {
        self.move_ext_pin_raw(&[]);
    }

    /// move_ext_pin, with the files in `raw` stored as their bytes.
    fn move_ext_pin_raw(&self, raw: &[&str]) {
        let e = self.ext_dir();
        commit_raw(&e, "change ext", raw);
        let r2 = git_out(&e, &["rev-parse", "HEAD"]);
        let toml = fs::read_to_string(self.repo.join("Cargo.toml")).expect("read");
        let line = toml
            .lines()
            .find(|l| l.starts_with("ext = "))
            .expect("ext entry")
            .to_string();
        let head = line.split_once("rev = \"").expect("rev").0;
        self.edit_root(&line, &format!("{head}rev = \"{r2}\" }}"));
        self.cargo(&["metadata", "--format-version", "1"]);
        self.commit("move the ext pin");
    }

    /// move_ext_pin with the new commit written in place of the old one in the root
    /// Cargo.toml and in Cargo.lock, so the two locks differ also where Cargo cannot check
    /// ext out. Cargo then reads the lock as it is (--locked); the result tells whether it
    /// could.
    fn move_ext_pin_by_text(&self) -> bool {
        let e = self.ext_dir();
        commit_raw(&e, "change ext", &[]);
        let new = git_out(&e, &["rev-parse", "HEAD"]);
        let toml = fs::read_to_string(self.repo.join("Cargo.toml")).expect("read");
        let line = toml
            .lines()
            .find(|l| l.starts_with("ext = "))
            .expect("ext entry");
        let old = line
            .split_once("rev = \"")
            .and_then(|(_, r)| r.split_once('"'))
            .expect("rev")
            .0
            .to_string();
        for file in ["Cargo.toml", "Cargo.lock"] {
            let body = fs::read_to_string(self.repo.join(file)).expect("read");
            assert!(body.contains(&old), "{old} in {file}");
            self.write(file, &body.replace(&old, &new));
        }
        let ok = git_env::command(real_cargo())
            .args(["metadata", "--locked", "--format-version", "1"])
            .current_dir(&self.repo)
            .env("CARGO_HOME", &self.cargo_home)
            .output()
            .is_ok_and(|o| o.status.success());
        self.commit("move the ext pin");
        ok
    }

    /// The pin move of ext after `change`, with the default manifest and files.
    fn ext_move(change: impl Fn(&PinFixture)) -> (i32, String) {
        let f = PinFixture::new();
        f.root_crate_source(EXT_MANIFEST, &[]);
        change(&f);
        f.move_ext_pin();
        f.check(&HEAD_RANGE)
    }
}

#[test]
fn a_pin_move_of_a_root_crate_with_only_a_readme_change_needs_no_bump() {
    let (code, text) = PinFixture::ext_move(|f| f.ext_write("README.md", "ext, more\n"));
    assert_eq!(code, 0, "{text}");
}

#[test]
fn a_pin_move_of_a_root_crate_that_changes_its_source_demands_a_bump() {
    let (code, text) =
        PinFixture::ext_move(|f| f.ext_write("src/lib.rs", &EXT_LIB.replace("1\n", "2\n")));
    assert_eq!(code, 1, "{text}");
    assert!(
        reasons_of(&text, "beta")
            .iter()
            .any(|r| r.starts_with("ext ") && r.contains("changed: src/lib.rs")),
        "{text}"
    );
    assert!(!text.contains("crates/tasty-plugin-alpha:"), "{text}");
}

#[test]
fn a_pin_move_of_a_root_crate_that_changes_only_its_tests_needs_no_bump() {
    let (code, text) = PinFixture::ext_move(|f| {
        f.ext_write("tests/t.rs", "#[test]\nfn t() {\n    assert!(true);\n}\n")
    });
    assert_eq!(code, 0, "{text}");
}

/// A root crate may read any file of its repository: data.txt is inside the crate, so its
/// change is content, not an outside input.
#[test]
fn a_root_crate_reading_a_file_of_its_repository_is_not_outside_its_crate() {
    let f = PinFixture::new();
    f.root_crate_source(
        EXT_MANIFEST,
        &[
            (
                "src/lib.rs",
                "pub const D: &str = include_str!(\"../data.txt\");\n",
            ),
            ("data.txt", "1\n"),
        ],
    );
    f.ext_write("data.txt", "2\n");
    f.move_ext_pin();
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("changed: data.txt"), "{text}");
}

/// git archive leaves out an export-ignore file, but Cargo builds with it: its change is
/// still a change.
#[test]
fn a_pin_move_that_changes_an_export_ignored_build_input_demands_a_bump() {
    let f = PinFixture::new();
    f.root_crate_source(
        EXT_MANIFEST,
        &[
            (
                "src/lib.rs",
                &format!("{EXT_LIB}pub const D: &str = include_str!(\"../data.txt\");\n"),
            ),
            ("data.txt", "1\n"),
            (".gitattributes", "data.txt export-ignore\n"),
        ],
    );
    f.ext_write("data.txt", "2\n");
    f.move_ext_pin();
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        reasons_of(&text, "beta")
            .iter()
            .any(|r| r.contains("changed: data.txt")),
        "{text}"
    );
}

/// git archive writes a submodule as an empty directory, so the copies have nothing to
/// compare; a move of only the submodule commit is still a change (Cargo checks submodules
/// of a git dependency out).
#[test]
fn a_pin_move_that_moves_only_a_submodule_demands_a_bump() {
    let f = PinFixture::new();
    let sub = f.repo.parent().expect("temp dir").join("sub-src");
    fs::create_dir_all(&sub).expect("sub dir");
    init_repo(&sub);
    write(&sub, "data.txt", "1\n");
    commit_all(&sub, "sub 1");
    let s1 = git_out(&sub, &["rev-parse", "HEAD"]);
    write(&sub, "data.txt", "2\n");
    commit_all(&sub, "sub 2");
    let s2 = git_out(&sub, &["rev-parse", "HEAD"]);
    f.root_crate_source(
        EXT_MANIFEST,
        &[(
            "src/lib.rs",
            &format!("{EXT_LIB}pub const D: &str = include_str!(\"../sub/data.txt\");\n"),
        )],
    );
    let e = f.ext_dir();
    f.ext_write(
        ".gitmodules",
        &format!(
            "[submodule \"sub\"]\n\tpath = sub\n\turl = file://{}\n",
            sub.display()
        ),
    );
    fs::create_dir_all(e.join("sub")).expect("submodule dir");
    let gitlink = |sha: &str| {
        run_git(
            &e,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{sha},sub"),
            ],
        )
    };
    gitlink(&s1);
    f.move_ext_pin();
    gitlink(&s2);
    f.move_ext_pin();
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        reasons_of(&text, "beta")
            .iter()
            .any(|r| r.contains("changed: sub")),
        "{text}"
    );
}

/// A link whose target git archive leaves out (export-ignore) reads as missing in both
/// copies; pointing it at another such file is still a change.
#[test]
fn a_link_retargeted_between_export_ignored_files_demands_a_bump() {
    let f = PinFixture::new();
    f.root_crate_source(
        EXT_MANIFEST,
        &[
            (
                "src/lib.rs",
                &format!("{EXT_LIB}pub const D: &str = include_str!(\"../data.txt\");\n"),
            ),
            ("a.txt", "1\n"),
            ("b.txt", "2\n"),
            (
                ".gitattributes",
                "a.txt export-ignore\nb.txt export-ignore\n",
            ),
        ],
    );
    let link = f.ext_dir().join("data.txt");
    std::os::unix::fs::symlink("a.txt", &link).expect("link to a.txt");
    f.move_ext_pin();
    fs::remove_file(&link).expect("remove the link");
    std::os::unix::fs::symlink("b.txt", &link).expect("link to b.txt");
    f.move_ext_pin();
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        reasons_of(&text, "beta")
            .iter()
            .any(|r| r.contains("changed: data.txt")),
        "{text}"
    );
}

// A file that is neither Rust nor the manifest is compared by its git tree entry, as Cargo
// checks it out, not by the git archive copy.

const EXT_READS_DATA: &str = "pub const D: &str = include_str!(\"data.txt\");\n";

/// git archive expands export-subst ($Format:%s$ is the subject of the first commit, ext
/// seed), so both copies read the same while the file in git changed.
#[test]
fn an_export_subst_file_is_compared_as_git_stores_it() {
    let lib = format!("{EXT_LIB}{EXT_READS_DATA}");
    let f = PinFixture::ext_moved(
        &[
            ("src/lib.rs", &lib),
            ("src/data.txt", "$Format:%s$\n"),
            (".gitattributes", "src/data.txt export-subst\n"),
        ],
        &[("src/data.txt", "ext seed\n")],
    );
    assert_ext_changed(&f.check(&HEAD_RANGE), "src/data.txt", "export-subst");
}

#[test]
fn an_empty_and_a_missing_shipped_file_differ() {
    let f = PinFixture::new();
    f.root_crate_source(EXT_MANIFEST, &[("src/data.txt", "")]);
    fs::remove_file(f.ext_dir().join("src/data.txt")).expect("remove data.txt");
    f.move_ext_pin();
    assert_ext_changed(&f.check(&HEAD_RANGE), "src/data.txt", "removed");
}

/// The mode is set in the index and on disk, so the commit does not depend on how the
/// working tree keeps the executable bit.
#[test]
fn a_mode_only_change_of_a_shipped_file_counts() {
    use std::os::unix::fs::PermissionsExt;
    let f = PinFixture::new();
    f.root_crate_source(EXT_MANIFEST, &[("src/data.txt", "data\n")]);
    let data = f.ext_dir().join("src/data.txt");
    fs::set_permissions(&data, fs::Permissions::from_mode(0o755)).expect("chmod data.txt");
    run_git(
        &f.ext_dir(),
        &["update-index", "--chmod=+x", "--", "src/data.txt"],
    );
    f.move_ext_pin();
    let mode = git_out(&f.ext_dir(), &["ls-tree", "HEAD", "--", "src/data.txt"]);
    assert!(mode.starts_with("100755 "), "{mode}");
    assert_ext_changed(&f.check(&HEAD_RANGE), "src/data.txt", "mode only");
}

/// A tree entry that git cannot list is undecidable, not two equal empty values. Only the
/// exact-path listing of the pinned repository fails here.
#[test]
fn a_tree_lookup_that_fails_on_both_sides_is_undecidable() {
    const MARK: &str = "zz-tree-entry-died-here";
    let f = PinFixture::ext_moved(&[("src/data.txt", "1\n")], &[("src/data.txt", "2\n")]);
    let stub = tempfile::tempdir().expect("stub dir");
    support::write_executable(
        &stub.path().join("git"),
        format!(
            "#!/bin/sh\nif [ \"$1\" = -C ]; then case \" $* \" in *\" ls-tree -z --full-tree \"*\" -- src/data.txt \"*) echo {MARK} >&2; exit 128 ;; esac; fi\nexec \"{real}\" \"$@\"\n",
            real = real_git()
        ),
    )
    .expect("write the stub");
    let mut cmd = f.command(false);
    cmd.env("PATH", path_with(stub.path()));
    let (code, text) = run(cmd, &HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("cannot read the tree entry of src/data.txt at "),
        "{text}"
    );
    assert!(
        text.contains(MARK),
        "the stand-in did not fail the listing:\n{text}"
    );
}

/// A list of the shipped Rust files that cannot be made is undecidable, not a list without
/// includes. Only the listing in the copies of the shipped sources fails here.
#[test]
fn a_shipped_source_list_that_cannot_be_made_is_undecidable() {
    const MARK: &str = "zz-find-died-here";
    let lib = format!("{EXT_LIB}pub const H: &str = include_str!(\"help.md\");\n");
    let f = PinFixture::ext_moved(
        &[("src/lib.rs", &lib), ("src/help.md", "1\n")],
        &[("src/help.md", "2\n")],
    );
    let stub = tempfile::tempdir().expect("stub dir");
    support::write_executable(
        &stub.path().join("find"),
        format!(
            "#!/bin/sh\ncase \"$PWD\" in *.ship) echo {MARK} >&2; exit 70 ;; esac\nexec \"{real}\" \"$@\"\n",
            real = real_tool("find")
        ),
    )
    .expect("write the stub");
    let mut cmd = f.command(false);
    cmd.env("PATH", path_with(stub.path()));
    let (code, text) = run(cmd, &HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("cannot list the Rust files of "), "{text}");
    assert!(
        text.contains(MARK),
        "the stand-in did not fail the listing:\n{text}"
    );
}

// A Rust file that shipped code reads as text (include_str!, include_bytes!) is compared as
// its bytes; one compiled through include! is still compared as code.

/// Two spellings of the same code: rustfmt and the blank line removal make them equal.
const TEXT_RS: [&str; 2] = [
    "fn main() {\n    let a = 1;\n}\n",
    "fn main() {\n\n  let a   =  1;\n}\n",
];

/// The pin move of ext with `files` and then `change`, with the judge or without.
fn ext_checked(files: &[(&str, &str)], change: &[(&str, &str)], judged: bool) -> (i32, String) {
    let f = PinFixture::ext_moved(files, change);
    if judged {
        f.check_judged(&HEAD_RANGE)
    } else {
        f.check(&HEAD_RANGE)
    }
}

#[test]
fn a_rust_file_that_shipped_code_reads_as_text_is_compared_as_bytes() {
    let lib = format!("{EXT_LIB}pub const X: &str = include_str!(\"../tests/x.rs\");\n");
    let mut failures = Vec::new();
    for judged in [false, true] {
        let r = ext_checked(
            &[("src/lib.rs", &lib), ("tests/x.rs", TEXT_RS[0])],
            &[("tests/x.rs", TEXT_RS[1])],
            judged,
        );
        if let Err(e) = ext_outcome(&r, Some("tests/x.rs")) {
            failures.push(format!("judged {judged}: {e}"));
        }
    }
    assert_cases(failures);
}

/// The judge empties a test file in the judged copies; the bytes of the file that shipped
/// code reads are still compared.
#[test]
fn a_text_included_test_file_is_compared_when_the_judge_blanks_it() {
    let lib = |msg: &str| {
        format!(
            "{EXT_LIB}pub const X: &str = include_str!(\"../tests/x.rs\");\n\n#[cfg(test)]\nmod tests {{\n    \
             #[test]\n    fn t() {{\n        assert_eq!(super::e(), 1{msg});\n    }}\n}}\n"
        )
    };
    let r = ext_checked(
        &[("src/lib.rs", &lib("")), ("tests/x.rs", "fn main() {}\n")],
        &[
            ("src/lib.rs", &lib(", \"e\"")),
            ("tests/x.rs", "fn main() {\n    let _ = 2;\n}\n"),
        ],
        true,
    );
    assert_cases(
        ext_outcome(&r, Some("tests/x.rs"))
            .err()
            .into_iter()
            .collect(),
    );
}

#[test]
fn a_source_file_read_as_text_is_compared_as_bytes() {
    let lib = format!("{EXT_LIB}pub const T: &str = include_str!(\"tpl.rs\");\n");
    let mut failures = Vec::new();
    for judged in [false, true] {
        let r = ext_checked(
            &[("src/lib.rs", &lib), ("src/tpl.rs", TEXT_RS[0])],
            &[("src/tpl.rs", TEXT_RS[1])],
            judged,
        );
        if let Err(e) = ext_outcome(&r, Some("src/tpl.rs")) {
            failures.push(format!("judged {judged}: {e}"));
        }
    }
    assert_cases(failures);
}

/// With the judge, a file that only its test module reads as text is not shipped text, so
/// its formatting change is still left out as for code.
#[test]
fn a_source_read_as_text_only_by_its_tests_is_still_compared_as_code() {
    let tests = "\n#[cfg(test)]\nmod tests {\n    const SELF: &str = include_str!(\"lib.rs\");\n\n    \
                 #[test]\n    fn t() {\n        assert!(!SELF.is_empty());\n    }\n}\n";
    let before = format!("{EXT_LIB}{tests}");
    let after = format!("pub fn   e() -> u32\n{{\n        1\n}}\n{tests}");
    let r = ext_checked(&[("src/lib.rs", &before)], &[("src/lib.rs", &after)], true);
    assert_cases(ext_outcome(&r, None).err().into_iter().collect());
}

#[test]
fn a_rust_file_compiled_through_include_is_still_compared_as_code() {
    let lib = format!("{EXT_LIB}include!(\"piece.rs\");\n");
    let mut failures = Vec::new();
    for judged in [false, true] {
        let r = ext_checked(
            &[
                ("src/lib.rs", &lib),
                ("src/piece.rs", "pub fn p() -> u32 {\n    1\n}\n"),
            ],
            &[("src/piece.rs", "pub fn   p() -> u32\n{\n    1\n}\n")],
            judged,
        );
        if let Err(e) = ext_outcome(&r, None) {
            failures.push(format!("judged {judged}: {e}"));
        }
    }
    assert_cases(failures);
}

#[test]
fn a_text_included_rust_file_with_export_subst_is_compared_as_git_stores_it() {
    let lib = format!("{EXT_LIB}pub const T: &str = include_str!(\"tpl.rs\");\n");
    let r = ext_checked(
        &[
            ("src/lib.rs", &lib),
            ("src/tpl.rs", "$Format:%s$\n"),
            (".gitattributes", "src/tpl.rs export-subst\n"),
        ],
        &[("src/tpl.rs", "ext seed\n")],
        false,
    );
    assert_cases(
        ext_outcome(&r, Some("src/tpl.rs"))
            .err()
            .into_iter()
            .collect(),
    );
}

/// The version line of the root manifest is left out as for a crate in a directory, also
/// when [workspace.package] comes first with a version of its own.
#[test]
fn a_pin_move_of_a_root_crate_that_changes_only_its_version_line() {
    let workspace_first = "[workspace]\n\n[workspace.package]\nversion = \"9.0.0\"\n\n\
                           [package]\nname = \"ext\"\nversion = \"1.0.0\"\nedition = \"2021\"\n";
    for manifest in [EXT_MANIFEST, workspace_first] {
        let f = PinFixture::new();
        f.root_crate_source(manifest, &[]);
        f.ext_write(
            "Cargo.toml",
            &manifest.replacen("version = \"1.0.0\"", "version = \"1.0.1\"", 1),
        );
        f.move_ext_pin();
        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 0, "{manifest}:\n{text}");
    }
}

/// git prints a path outside ASCII quoted; the pin comparison reads it as it is, so a test
/// file with such a name is still left out.
#[test]
fn a_test_file_with_a_non_ascii_name_is_still_left_out() {
    let f = PinFixture::new();
    f.root_crate_source(EXT_MANIFEST, &[("tests/실험.rs", "#[test]\nfn a() {}\n")]);
    f.ext_write("tests/실험.rs", "#[test]\nfn b() {}\n");
    f.move_ext_pin();
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
}

/// The same for a Markdown file.
#[test]
fn a_markdown_file_with_a_non_ascii_name_is_still_left_out() {
    let f = PinFixture::new();
    f.root_crate_source(EXT_MANIFEST, &[("안내.md", "하나\n")]);
    f.ext_write("안내.md", "둘\n");
    f.move_ext_pin();
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
}

/// A shipped input with a name outside ASCII is compared and named as it is.
#[test]
fn a_shipped_file_with_a_non_ascii_name_is_compared_by_its_name() {
    let f = PinFixture::new();
    f.root_crate_source(
        EXT_MANIFEST,
        &[
            (
                "src/lib.rs",
                &format!("{EXT_LIB}pub const D: &str = include_str!(\"데이터.txt\");\n"),
            ),
            ("src/데이터.txt", "1\n"),
        ],
    );
    f.ext_write("src/데이터.txt", "2\n");
    f.move_ext_pin();
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        reasons_of(&text, "beta")
            .iter()
            .any(|r| r.contains("changed: src/데이터.txt")),
        "{text}"
    );
}

// Files that shipped code of a pinned crate includes are compared, also when they are
// Markdown or sit under tests/, benches/, or examples/.

impl PinFixture {
    /// The repository of ext with `files`, pinned; then `change` and a move of the pin.
    fn ext_moved(files: &[(&str, &str)], change: &[(&str, &str)]) -> PinFixture {
        let f = PinFixture::new();
        f.root_crate_source(EXT_MANIFEST, files);
        for (rel, body) in change {
            f.ext_write(rel, body);
        }
        f.move_ext_pin();
        f
    }
}

fn assert_ext_changed((code, text): &(i32, String), path: &str, what: &str) {
    assert_eq!(*code, 1, "{what}:\n{text}");
    assert!(
        reasons_of(text, "beta")
            .iter()
            .any(|r| r.starts_with("ext ") && r.contains(&format!("changed: {path}"))),
        "{what}:\n{text}"
    );
}

#[test]
fn a_markdown_or_test_file_that_shipped_code_includes_is_compared() {
    let lib = |call: &str| format!("{EXT_LIB}pub const H: &str = {call};\n");
    let cases = [
        ("src/help.md", lib("include_str!(\"help.md\")"), "one line"),
        (
            "README.md",
            lib("include_str!(\"../README.md\")"),
            "one line",
        ),
        (
            "tests/data.txt",
            lib("include_bytes!(\"../tests/data.txt\")"),
            "one line",
        ),
        (
            "src/help.md",
            lib("include_str!(\n    \"help.md\"\n)"),
            "over several lines",
        ),
    ];
    for (path, source, how) in &cases {
        let f = PinFixture::ext_moved(&[("src/lib.rs", source), (path, "1\n")], &[(path, "2\n")]);
        assert_ext_changed(&f.check(&HEAD_RANGE), path, &format!("{path}, {how}"));
    }
}

/// git archive leaves an export-ignore source out, but Cargo builds it: its includes count,
/// with the judge and without.
#[test]
fn a_file_included_by_an_export_ignored_source_is_compared() {
    let source = format!("{EXT_LIB}pub const H: &str = include_str!(\"help.md\");\n");
    for judged in [false, true] {
        let f = PinFixture::ext_moved(
            &[
                ("src/lib.rs", &source),
                ("src/help.md", "1\n"),
                (".gitattributes", "src/lib.rs export-ignore\n"),
            ],
            &[("src/help.md", "2\n")],
        );
        let r = if judged {
            f.check_judged(&HEAD_RANGE)
        } else {
            f.check(&HEAD_RANGE)
        };
        assert_ext_changed(&r, "src/help.md", &format!("judged {judged}"));
    }
}

/// A README that the crate documentation includes is not shipped content.
#[test]
fn a_readme_included_as_crate_docs_is_still_left_out() {
    for attr in [
        "#![doc = include_str!(\"../README.md\")]\n",
        "#![doc =\n    include_str!(\"../README.md\")\n]\n",
    ] {
        let f = PinFixture::ext_moved(
            &[("src/lib.rs", &format!("{attr}{EXT_LIB}"))],
            &[("README.md", "ext, more\n")],
        );
        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 0, "{attr}:\n{text}");
    }
}

/// With the judge, an include in test-only code does not make its file shipped content.
#[test]
fn a_test_fixture_read_only_by_test_code_is_still_left_out() {
    let source = format!(
        "{EXT_LIB}\n#[cfg(test)]\nmod tests {{\n    const F: &str = include_str!(\"../tests/fixture.txt\");\n\n    #[test]\n    fn t() {{\n        assert!(!F.is_empty());\n    }}\n}}\n"
    );
    let f = PinFixture::ext_moved(
        &[("src/lib.rs", &source), ("tests/fixture.txt", "1\n")],
        &[("tests/fixture.txt", "2\n")],
    );
    let (code, text) = f.check_judged(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
}

/// Examples and benches are Cargo targets of their own, not part of a plugin binary.
#[test]
fn an_example_or_bench_that_includes_a_readme_is_left_out() {
    for rel in ["examples/demo.rs", "benches/smoke.rs"] {
        for judged in [false, true] {
            let f = PinFixture::ext_moved(
                &[(
                    rel,
                    "const R: &str = include_str!(\"../README.md\");\n\nfn main() {\n    let _ = R;\n}\n",
                )],
                &[("README.md", "ext, more\n")],
            );
            let r = if judged {
                f.check_judged(&HEAD_RANGE)
            } else {
                f.check(&HEAD_RANGE)
            };
            assert_eq!(r.0, 0, "{rel}, judged {judged}:\n{}", r.1);
        }
    }
}

impl PinFixture {
    /// ext with a test fixture that is not UTF-8 under tests/, pinned in one move, and with
    /// `source` as src/lib.rs; then a second move that changes only the README.
    fn ext_with_a_non_utf8_fixture(source: &str) -> PinFixture {
        let f = PinFixture::new();
        f.root_crate_source(EXT_MANIFEST, &[("src/lib.rs", source)]);
        fs::create_dir_all(f.ext_dir().join("tests/fixtures")).expect("fixture dir");
        fs::write(
            f.ext_dir().join("tests/fixtures/invalid-utf8.rs"),
            b"// \xff\xfe not UTF-8\n",
        )
        .expect("write the fixture");
        f.move_ext_pin();
        f.ext_write("README.md", "ext, more\n");
        f.move_ext_pin();
        f
    }
}

/// A README that no Rust source reads does not start the judge, which would stop on a test
/// fixture that is not UTF-8.
#[test]
fn a_readme_unread_by_rust_code_does_not_start_the_judge() {
    let f = PinFixture::ext_with_a_non_utf8_fixture(EXT_LIB);
    let (code, text) = f.check_judged(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
}

/// When shipped code includes the README, the judge runs on the shipped sources only, so the
/// fixture under tests/ does not stop it.
#[test]
fn a_judge_started_for_an_included_file_skips_non_shipping_sources() {
    let f = PinFixture::ext_with_a_non_utf8_fixture(&format!(
        "{EXT_LIB}pub const HELP: &str = include_str!(\"../README.md\");\n"
    ));
    assert_ext_changed(&f.check_judged(&HEAD_RANGE), "README.md", "judged");
}

// The include calls of a pinned crate are read as Rust tokens (RUST_SCAN_AWK in the script).
// Each test runs all its inputs and fails once with every input that did not hold.

/// Fails with every collected failure, so one input does not hide the others.
fn assert_cases(failures: Vec<String>) {
    assert!(
        failures.is_empty(),
        "{} case(s) failed:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

/// `Some(path)`: exit 1 with beta flagged for `changed: <path>` of ext; `None`: exit 0.
fn ext_outcome((code, text): &(i32, String), want: Option<&str>) -> Result<(), String> {
    let ok = match want {
        Some(path) => {
            *code == 1
                && text.contains("crates/tasty-plugin-beta: shipped content changed")
                && reasons_of(text, "beta")
                    .iter()
                    .any(|r| r.starts_with("ext ") && r.contains(&format!("changed: {path}")))
        }
        None => *code == 0,
    };
    if ok {
        return Ok(());
    }
    let want = want.map_or("exit 0".to_string(), |p| format!("exit 1 for {p}"));
    Err(format!("want {want}, got exit {code}:\n{text}"))
}

/// ext with `files` and src/help.md, then a pin move that changes only src/help.md; the gate
/// with the judge or without.
fn help_moved(files: &[(&str, &str)], judged: bool) -> (i32, String) {
    let mut all = vec![("src/help.md", "1\n")];
    all.extend_from_slice(files);
    let f = PinFixture::ext_moved(&all, &[("src/help.md", "2\n")]);
    if judged {
        f.check_judged(&HEAD_RANGE)
    } else {
        f.check(&HEAD_RANGE)
    }
}

/// Each `(line, want)`: src/lib.rs is EXT_LIB and `line`, then only src/help.md changes.
fn help_line_cases(cases: &[(&str, Option<&str>)]) {
    let mut failures = Vec::new();
    for (line, want) in cases {
        let lib = format!("{EXT_LIB}{line}\n");
        if let Err(e) = ext_outcome(&help_moved(&[("src/lib.rs", &lib)], false), *want) {
            failures.push(format!("{line:?}: {e}"));
        }
    }
    assert_cases(failures);
}

const HELP: Option<&str> = Some("src/help.md");

#[test]
fn an_include_with_another_delimiter_or_a_comment_is_compared() {
    help_line_cases(&[
        ("pub const H: &str = include_str!{\"help.md\"};", HELP),
        ("pub const H: &str = include_str![\"help.md\"];", HELP),
        (
            "pub const H: &str = include_str!(/* c */ \"help.md\");",
            HELP,
        ),
        (
            "pub const H: &str = include_str!(// c\n    \"help.md\");",
            HELP,
        ),
        ("pub const H: &str = include_str !(\"help.md\");", HELP),
        (
            "pub const H: &str = include_str /* c */ ! (\"help.md\");",
            HELP,
        ),
        ("pub const H: &[u8] = include_bytes! { \"help.md\" };", HELP),
        ("pub const H: &str = r#include_str!(\"help.md\");", HELP),
        ("pub const H: &str = std::include_str!(\"help.md\");", HELP),
    ]);
}

#[test]
fn a_raw_string_doc_attribute_does_not_hide_a_later_include() {
    help_line_cases(&[(
        "#[doc = r#\"a \" b\"#]\npub fn d() {}\npub const H: &str = include_str!(\"help.md\");",
        HELP,
    )]);
}

/// A raw string ends at a quote with as many hashes as opened it: fewer do not end it, and
/// more leave the rest as tokens of their own.
#[test]
fn a_raw_string_ends_after_its_own_hashes() {
    help_line_cases(&[
        (
            "pub const S: &str = r##\"a \"# include_str!(\"help.md\") b\"##;",
            None,
        ),
        (
            "macro_rules! tail { ($x:literal #) => {}; }\ntail!(r#\"ok\"##);\n\
             pub const H: &str = include_str!(\"help.md\");",
            HELP,
        ),
    ]);
}

/// The macro name is a whole identifier: a longer name that ends in include_str is another
/// macro, also with a prefix outside ASCII, while Rust whitespace outside ASCII (U+200E)
/// before the name separates it.
#[test]
fn an_include_name_is_read_as_a_whole_token() {
    help_line_cases(&[
        (
            "macro_rules! my_include_str { ($p:literal) => { \"\" }; }\n\
             pub const H: &str = my_include_str!(\"help.md\");",
            None,
        ),
        (
            "macro_rules! 가include_str { ($p:literal) => { \"\" }; }\n\
             pub const H: &str = 가include_str!(\"help.md\");",
            None,
        ),
        (
            "pub const H: &str = \u{200e}include_str!(\"help.md\");",
            HELP,
        ),
        ("pub const H: &str = include_str!(\"help.md\");", HELP),
    ]);
}

#[test]
fn a_quote_in_a_char_literal_does_not_hide_an_include() {
    let call = "pub const H: &str = include_str!(\"help.md\");";
    let cases: Vec<String> = [
        "pub const Q: char = '\"';",
        "pub const Q: char = '\\'';",
        "pub const Q: u8 = b'\"';",
        "pub const Q: char = '가';",
        "pub fn f<'a>(x: &'a str) -> &'a str { x }",
    ]
    .iter()
    .map(|l| format!("{l}\n{call}"))
    .collect();
    let cases: Vec<(&str, Option<&str>)> = cases.iter().map(|c| (c.as_str(), HELP)).collect();
    help_line_cases(&cases);
}

#[test]
fn an_include_after_a_nested_block_comment_is_compared() {
    help_line_cases(&[(
        "/* a /* b */ c */\npub const H: &str = include_str!(\"help.md\");",
        HELP,
    )]);
}

#[test]
fn an_include_between_the_closes_of_a_nested_comment_is_not_read() {
    help_line_cases(&[("/* a /* b */ include_str!(\"help.md\") */", None)]);
}

#[test]
fn an_include_written_inside_a_plain_string_is_not_read() {
    help_line_cases(&[(
        "pub const S: &str = \"include_str!(\\\"help.md\\\")\";",
        None,
    )]);
}

#[test]
fn an_include_written_inside_a_comment_or_raw_string_is_not_read() {
    help_line_cases(&[
        ("// include_str!(\"help.md\")", None),
        (
            "pub const S: &str = r#\"include_str!(\"help.md\")\"#;",
            None,
        ),
        (
            "pub const S: &[u8] = br#\"include_str!(\"help.md\")\"#;",
            None,
        ),
        (
            "pub const S: &std::ffi::CStr = cr#\"include_str!(\"help.md\")\"#;",
            None,
        ),
    ]);
}

#[test]
fn a_byte_or_c_raw_string_does_not_hide_a_later_include() {
    let call = "pub const H: &str = include_str!(\"help.md\");";
    let byte = format!("pub const A: &[u8] = br#\"one \" two\"#;\n{call}");
    let c = format!("pub const C: &std::ffi::CStr = cr#\"one \" two\"#;\n{call}");
    help_line_cases(&[(&byte, HELP), (&c, HELP)]);
}

#[test]
fn an_include_path_with_escapes_is_decoded() {
    help_line_cases(&[
        ("pub const H: &str = include_str!(\"he\\x6cp.md\");", HELP),
        ("pub const H: &str = include_str!(\"\\u{68}elp.md\");", HELP),
        (
            "pub const H: &str = include_str!(\"he\\\n    lp.md\");",
            HELP,
        ),
    ]);
}

/// A path that cannot be decoded to one line stops the check and names the file and the
/// line of the call (EXT_LIB has three lines).
#[test]
fn an_include_path_that_cannot_be_decoded_is_undecidable() {
    let mut failures = Vec::new();
    for line in [
        "pub const H: &str = include_str!(\"help\\n.md\");",
        "pub const H: &str = include_str!(\"he\\u{e9}lp.md\");",
    ] {
        let lib = format!("{EXT_LIB}{line}\n");
        let (code, text) = help_moved(&[("src/lib.rs", &lib)], false);
        if code != 2 || !text.contains("cannot read the path of an include in src/lib.rs line 4") {
            failures.push(format!(
                "{line:?}: want exit 2 naming src/lib.rs line 4, got exit {code}:\n{text}"
            ));
        }
    }
    assert_cases(failures);
}

/// The shipped sources are searched by awk for a path that cannot be decoded; when that awk
/// fails, the check stops instead of reading as no such path. Only that awk fails here.
#[test]
fn a_search_for_undecodable_include_paths_that_fails_is_undecidable() {
    const MARK: &str = "zz-bad-record-search-died-here";
    let f = PinFixture::tasty_moved_twice(
        &[
            ("crates/tasty-b/src/help.md", "one\n"),
            (
                "crates/tasty-b/src/lib.rs",
                &format!("pub const H: &str = include_str!(\"he\\u{{e9}}lp.md\");\n{TASTY_B_FN}"),
            ),
        ],
        &[("crates/tasty-b/src/help.md", "two\n")],
    );
    let stub = tempfile::tempdir().expect("stub dir");
    support::write_executable(
        &stub.path().join("awk"),
        format!(
            "#!/bin/sh\ncase \"$*\" in *'$1 == \"bad\" && $4 == 0'*) echo {MARK} >&2; exit 68 ;; esac\nexec \"{real}\" \"$@\"\n",
            real = real_tool("awk")
        ),
    )
    .expect("write the stub");
    let mut cmd = f.command(false);
    cmd.env("PATH", path_with(stub.path()));
    let (code, text) = run(cmd, &HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("cannot look for the include paths that cannot be read in "),
        "{text}"
    );
    assert!(
        text.contains(MARK),
        "the stand-in did not fail the search:\n{text}"
    );
}

/// A call in a doc attribute is left out before its path is read, so one that cannot be
/// decoded does not stop the check.
#[test]
fn an_undecodable_include_in_crate_docs_is_still_left_out() {
    let mut failures = Vec::new();
    for attr in [
        "#![doc = include_str!(\"he\\u{e9}lp.md\")]\n",
        "#![doc = include_str!(\"he\\\nlp.md\")]\n",
    ] {
        for judged in [false, true] {
            let lib = format!("{attr}{EXT_LIB}");
            let f = PinFixture::ext_moved(
                &[("src/lib.rs", &lib), ("src/help.md", "1\n")],
                &[("src/help.md", "2\n"), ("README.md", "ext, more\n")],
            );
            let r = if judged {
                f.check_judged(&HEAD_RANGE)
            } else {
                f.check(&HEAD_RANGE)
            };
            if let Err(e) = ext_outcome(&r, None) {
                failures.push(format!("{attr:?}, judged {judged}: {e}"));
            }
        }
    }
    assert_cases(failures);
}

#[test]
fn an_include_inside_another_macro_call_is_compared() {
    help_line_cases(&[(
        "pub const H: &str = concat!(\"[\", include_str!(\"help.md\"), \"]\");",
        HELP,
    )]);
}

/// A name that is no call (not followed by !) does not hide the call right after it.
#[test]
fn an_include_after_an_include_name_that_is_no_call_is_compared() {
    help_line_cases(&[(
        "macro_rules! before { (include_str $e:expr) => {$e}; }\n\
         pub const H: &str = before!(include_str include_str!(\"help.md\"));",
        HELP,
    )]);
}

/// A line continuation in a path is read before a LF and before a CR LF line end, as rustc
/// reads it.
#[test]
fn an_include_path_after_a_crlf_line_continuation_is_compared() {
    help_line_cases(&[(
        "pub const H: &str = include_str!(\"\\\r\n    help.md\");",
        HELP,
    )]);
}

/// stringify! does not open the file, but a call that the tokens name counts: a bump that
/// may not be needed, not a missed one.
#[test]
fn an_include_inside_stringify_is_counted() {
    help_line_cases(&[(
        "pub const S: &str = stringify!(include_str!(\"help.md\"));",
        HELP,
    )]);
}

#[test]
fn an_include_inside_an_included_fragment_is_compared() {
    let lib = format!("{EXT_LIB}include!(\"body.inc\");\n");
    let r = help_moved(
        &[
            ("src/lib.rs", &lib),
            (
                "src/body.inc",
                "pub const H: &str = include_str!(\n    \"help.md\"\n);\n",
            ),
        ],
        false,
    );
    assert_cases(ext_outcome(&r, HELP).err().into_iter().collect());
}

/// git archive leaves an export-ignore fragment out, so the fragment is read from git.
#[test]
fn an_include_inside_an_export_ignored_fragment_is_compared() {
    let lib = format!("{EXT_LIB}include!(\"body.inc\");\n");
    let mut failures = Vec::new();
    for judged in [false, true] {
        let r = help_moved(
            &[
                ("src/lib.rs", &lib),
                (
                    "src/body.inc",
                    "pub const H: &str = include_str!(\"help.md\");\n",
                ),
                (".gitattributes", "src/body.inc export-ignore\n"),
            ],
            judged,
        );
        if let Err(e) = ext_outcome(&r, HELP) {
            failures.push(format!("judged {judged}: {e}"));
        }
    }
    assert_cases(failures);
}

/// A fragment that is a link is read through it, and the paths in it are resolved from the
/// link, as rustc does: help.md sits next to the link only. A link out of the repository
/// stops the check.
#[test]
fn an_include_through_a_linked_fragment_reads_the_link_target() {
    let lib = format!("{EXT_LIB}include!(\"body.inc\");\n");
    let mut failures = Vec::new();
    for (target, inside) in [
        ("../piece/body.inc", true),
        ("../../outside/body.inc", false),
    ] {
        let f = PinFixture::new();
        let src = f.ext_dir().join("src");
        fs::create_dir_all(&src).expect("ext src dir");
        std::os::unix::fs::symlink(target, src.join("body.inc")).expect("link the fragment");
        f.root_crate_source(
            EXT_MANIFEST,
            &[
                ("src/lib.rs", &lib),
                ("src/help.md", "1\n"),
                (
                    "piece/body.inc",
                    "pub const H: &str = include_str!(\"help.md\");\n",
                ),
            ],
        );
        f.ext_write("src/help.md", "2\n");
        f.move_ext_pin();
        let (code, text) = f.check(&HEAD_RANGE);
        if inside {
            if let Err(e) = ext_outcome(&(code, text), HELP) {
                failures.push(format!("{target}: {e}"));
            }
        } else if code != 2 || !text.contains("is a link that leaves the repository") {
            failures.push(format!(
                "{target}: want exit 2 for a link that leaves the repository, got exit {code}:\n{text}"
            ));
        }
    }
    assert_cases(failures);
}

/// A line that only looks like the version line, inside a multi-line string, is content:
/// only the version line of the package section is left out.
#[test]
fn a_version_line_inside_a_multi_line_string_is_content() {
    for quote in ["'''", "\"\"\""] {
        let manifest = format!(
            "[package]\nname = \"ext\"\nedition = \"2021\"\ndescription = {quote}\n\
             version = \"2.1.0\"\n{quote}\nversion = \"1.0.0\"\n"
        );
        let f = PinFixture::new();
        f.root_crate_source(&manifest, &[]);
        f.ext_write(
            "Cargo.toml",
            &manifest.replacen("version = \"2.1.0\"", "version = \"2.2.0\"", 1),
        );
        f.move_ext_pin();
        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 1, "{quote}:\n{text}");
        assert!(
            reasons_of(&text, "beta")
                .iter()
                .any(|r| r.contains("changed: Cargo.toml")),
            "{quote}:\n{text}"
        );
    }
}

/// The package version is found as a TOML record, so a manifest with a multi-line string
/// still leaves its version line out: a move that changes only the version passes, and one
/// that also changes the string is a change. The same for a crate in a directory.
#[test]
fn the_version_line_of_a_manifest_with_a_multi_line_string_is_left_out() {
    let mut failures = Vec::new();
    for quote in ["'''", "\"\"\""] {
        let manifest = format!(
            "[package]\nname = \"ext\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\
             description = {quote}\nfirst\n{quote}\n"
        );
        let nested = format!(
            "[package]\nname = \"tasty-b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             description = {quote}\nfirst\n{quote}\n"
        );
        for also_text in [false, true] {
            let edit = |m: &str, from: &str, to: &str| {
                let m = m.replacen(from, to, 1);
                if also_text {
                    m.replacen("first", "second", 1)
                } else {
                    m
                }
            };
            let want = if also_text { 1 } else { 0 };
            let f = PinFixture::new();
            f.root_crate_source(&manifest, &[]);
            f.ext_write(
                "Cargo.toml",
                &edit(&manifest, "version = \"1.0.0\"", "version = \"1.0.1\""),
            );
            f.move_ext_pin();
            let (code, text) = f.check(&HEAD_RANGE);
            if code != want {
                failures.push(format!(
                    "root {quote}, text changed {also_text}: want exit {want}, got exit {code}:\n{text}"
                ));
            }
            let f = PinFixture::tasty_moved_twice(
                &[("crates/tasty-b/Cargo.toml", &nested)],
                &[(
                    "crates/tasty-b/Cargo.toml",
                    &edit(&nested, "version = \"0.1.0\"", "version = \"0.1.1\""),
                )],
            );
            let (code, text) = f.check(&HEAD_RANGE);
            if code != want {
                failures.push(format!(
                    "tasty-b {quote}, text changed {also_text}: want exit {want}, got exit {code}:\n{text}"
                ));
            }
        }
    }
    assert_cases(failures);
}

/// A root crate that inherits its version leaves out the version line of
/// [workspace.package], whose change is judged as an inherited source, also with a
/// multi-line string in the manifest.
#[test]
fn an_inherited_version_leaves_out_the_version_line_of_the_workspace_package() {
    let manifest = "[workspace]\n\n[workspace.package]\nversion = \"1.0.0\"\n\n\
                    [package]\nname = \"ext\"\nversion.workspace = true\nedition = \"2021\"\n\
                    description = \"\"\"\nfirst\n\"\"\"\n";
    let f = PinFixture::new();
    f.root_crate_source(manifest, &[]);
    f.ext_write(
        "Cargo.toml",
        &manifest.replacen("version = \"1.0.0\"", "version = \"1.0.1\"", 1),
    );
    f.move_ext_pin();
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        reasons_of(&text, "beta")
            .iter()
            .any(|r| r
                .contains("the inherited [workspace.dependencies] or [workspace.package] changed")),
        "{text}"
    );
    assert!(!text.contains("changed: Cargo.toml"), "{text}");
}

/// The version of a dependency table is no package version, also when that table comes
/// before [package]: its change is a change of the manifest.
#[test]
fn the_version_of_a_dependency_table_is_not_left_out() {
    let manifest = "[dependencies.tasty-a]\npath = \"../tasty-a\"\nversion = \"0.1.0\"\n\n\
                    [package]\nname = \"tasty-b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let f = PinFixture::tasty_moved_twice(
        &[("crates/tasty-b/Cargo.toml", manifest)],
        &[(
            "crates/tasty-b/Cargo.toml",
            &manifest.replacen("version = \"0.1.0\"", "version = \"0.1\"", 1),
        )],
    );
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        reasons_of(&text, "beta")
            .iter()
            .any(|r| r.contains("changed: crates/tasty-b/Cargo.toml")),
        "{text}"
    );
}

/// tasty-b in a directory that is the root of a workspace of its own, with `manifest`, then a
/// pin move that changes only the version of its [workspace.package] from 0.1.0 to 0.1.1.
fn nested_workspace_version_move(manifest: &str) -> (i32, String) {
    let f = PinFixture::tasty_moved_twice(
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/*\"]\nexclude = [\"crates/tasty-b\"]\nresolver = \"2\"\n",
            ),
            ("crates/tasty-b/Cargo.toml", manifest),
        ],
        &[(
            "crates/tasty-b/Cargo.toml",
            &manifest.replacen("version = \"0.1.0\"", "version = \"0.1.1\"", 1),
        )],
    );
    f.check(&HEAD_RANGE)
}

const NESTED_WORKSPACE: &str = "[workspace]\n\n[workspace.package]\nversion = \"0.1.0\"\n\n\
                                [package]\nname = \"tasty-b\"\nversion.workspace = true\n\
                                edition = \"2021\"\n";

/// A crate that inherits its version from a workspace of its own, away from the root of the
/// repository, has no inherited sources judged: its manifest with a multi-line string is
/// compared whole, as before, so that version counts as a change.
#[test]
fn an_inherited_version_of_a_nested_workspace_is_compared() {
    let (code, text) = nested_workspace_version_move(&format!(
        "{NESTED_WORKSPACE}description = \"\"\"\nfirst\n\"\"\"\n"
    ));
    assert_eq!(code, 1, "{text}");
    assert!(
        reasons_of(&text, "beta")
            .iter()
            .any(|r| r.contains("changed: crates/tasty-b/Cargo.toml")),
        "{text}"
    );
}

/// Three quotes anywhere in the text of such a manifest, in a comment or in a string on one
/// line too, keep it compared whole, as before.
#[test]
fn an_inherited_version_of_a_nested_workspace_with_three_quotes_is_compared() {
    for (what, extra) in [
        ("a comment", "# \"\"\"\n"),
        ("a literal string on one line", "description = '''x'''\n"),
    ] {
        let (code, text) = nested_workspace_version_move(&format!("{NESTED_WORKSPACE}{extra}"));
        assert_eq!(code, 1, "{what}: {text}");
        assert!(
            reasons_of(&text, "beta")
                .iter()
                .any(|r| r.contains("changed: crates/tasty-b/Cargo.toml")),
            "{what}: {text}"
        );
    }
}

/// The same manifest without three quotes in its text leaves the inherited version line out,
/// as the first version line was before: a move that changes only it passes.
#[test]
fn an_inherited_version_of_a_nested_workspace_without_a_multi_line_string_is_left_out() {
    let (code, text) = nested_workspace_version_move(NESTED_WORKSPACE);
    assert_eq!(code, 0, "{text}");
}

/// A version written as a literal string is the version line too, next to a multi-line
/// string: a move that changes only that version passes.
#[test]
fn a_version_written_as_a_literal_string_is_left_out() {
    let manifest = "[package]\nname = \"ext\"\nversion = '1.0.0'\nedition = \"2021\"\n\
                    description = \"\"\"\nfirst\n\"\"\"\n";
    let f = PinFixture::new();
    f.root_crate_source(manifest, &[]);
    f.ext_write(
        "Cargo.toml",
        &manifest.replacen("version = '1.0.0'", "version = '1.0.1'", 1),
    );
    f.move_ext_pin();
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
}

// The inherited sources of a tasty root manifest are read as TOML keys.

impl PinFixture {
    /// tasty with `root` after the members of its root [workspace] and `a` after the
    /// [package] lines of tasty-a, pinned; then `from` → `to` in the root manifest (or a new
    /// docs/new.md when `from` is empty) and another pin move.
    fn inherited_move(root: &str, a: &str, from: &str, to: &str) -> PinFixture {
        PinFixture::inherited_move_whole(
            &format!("[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n{root}"),
            a,
            from,
            to,
        )
    }

    /// inherited_move with `root` as the whole root manifest.
    fn inherited_move_whole(root: &str, a: &str, from: &str, to: &str) -> PinFixture {
        let f = PinFixture::new();
        f.tasty_write("Cargo.toml", root);
        f.tasty_write(
            "crates/tasty-a/Cargo.toml",
            &format!("[package]\nname = \"tasty-a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{a}"),
        );
        let t2 = f.tasty_commit("inherit from the root");
        f.move_pin(&t2);
        f.commit("move the pin");
        if from.is_empty() {
            f.tasty_write("docs/new.md", "new\n");
        } else {
            let body = fs::read_to_string(f.tasty.join("Cargo.toml")).expect("read");
            assert_eq!(body.matches(from).count(), 1, "{from:?} in {body}");
            f.tasty_write("Cargo.toml", &body.replacen(from, to, 1));
        }
        let t3 = f.tasty_commit("change the root");
        f.move_pin(&t3);
        f.commit("move the pin again");
        f
    }
}

const INHERITED: &str = "the inherited [workspace.dependencies] or [workspace.package] changed";

fn assert_inherited((code, text): &(i32, String), what: &str) {
    assert_eq!(*code, 1, "{what}:\n{text}");
    assert!(
        reasons_of(text, "alpha")
            .iter()
            .any(|r| r.starts_with("tasty-a ") && r.contains(INHERITED)),
        "{what}:\n{text}"
    );
}

const AUTHORS: &str = "authors.workspace = true\n";

#[test]
fn a_root_inherited_section_written_with_quotes_or_spaces_or_dotted_keys_is_judged() {
    for root in [
        "\n[workspace.\"package\"]\nauthors = [\"one\"]\n",
        "\n[ workspace.package ]\nauthors = [\"one\"]\n",
        "package.authors = [\"one\"]\n",
    ] {
        let f = PinFixture::inherited_move(root, AUTHORS, "\"one\"", "\"two\"");
        assert_inherited(&f.check(&HEAD_RANGE), root);
    }
}

#[test]
fn a_comment_only_change_of_an_inherited_section_needs_no_bump() {
    let f = PinFixture::inherited_move(
        "\n[workspace.package]\nauthors = [\"one\"] # the first\n",
        AUTHORS,
        "# the first",
        "# the only one",
    );
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
}

/// A multi-line string outside the inherited sections is passed over within its delimiters,
/// so a line in it that looks like a table does not swallow what follows.
#[test]
fn a_multi_line_string_outside_the_inherited_sections_is_passed_over() {
    let root = "\n[workspace.package]\nauthors = [\"one\"]\n\n[workspace.metadata.deb]\n\
                extended-description = \"\"\"\n[not a table]\nThe first line.\n\"\"\"\n";
    let f = PinFixture::inherited_move(root, AUTHORS, "The first line.", "The only line.");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    let f = PinFixture::inherited_move(root, AUTHORS, "\"one\"", "\"two\"");
    assert_inherited(&f.check(&HEAD_RANGE), "the inherited authors");
    // A line in the string that names an inherited section is no table either: neither the
    // text after it nor a key of the same table after the string is in that section.
    let root = "\n[workspace.package]\nauthors = [\"one\"]\n\n[workspace.metadata.deb]\n\
                extended-description = \"\"\"\n[workspace.package]\nThe first line.\n\"\"\"\n\
                section = \"utils\"\n";
    for (from, to) in [
        ("The first line.", "The only line."),
        ("\"utils\"", "\"misc\""),
    ] {
        let f = PinFixture::inherited_move(root, AUTHORS, from, to);
        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 0, "{from}:\n{text}");
    }
}

#[test]
fn an_unchanged_multi_line_string_inside_an_inherited_section_is_passed_over() {
    let root = "\n[workspace.package]\nauthors = [\"one\"]\n\
                description = \"\"\"\nA long text.\n[not a table]\n\"\"\"\n";
    let f = PinFixture::inherited_move(root, AUTHORS, "\"one\"", "\"two\"");
    assert_inherited(&f.check(&HEAD_RANGE), "authors");
    let f = PinFixture::inherited_move(root, AUTHORS, "", "");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
}

#[test]
fn a_multi_line_string_inside_an_inherited_section_is_undecidable() {
    let root = "\n[workspace.package]\nauthors = [\"one\"]\n\
                description = \"\"\"\nA long text.\n\"\"\"\n";
    let f = PinFixture::inherited_move(root, AUTHORS, "A long text.", "A longer text.");
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "a multi-line string in the inherited sections of the root Cargo.toml",
    );
    // The text on the line that opens the string is part of it, blanks at its end too.
    let root = "\n[workspace.package]\nauthors = [\"one\"]\n\
                description = \"\"\"hello\nworld\n\"\"\"\n";
    for (from, to) in [("hello\n", "hello  \n"), ("world", "earth")] {
        let f = PinFixture::inherited_move(root, AUTHORS, from, to);
        assert_undecidable_with(
            &f.check(&HEAD_RANGE),
            "a multi-line string in the inherited sections of the root Cargo.toml",
        );
    }
}

/// A quoted workspace key inherits as a bare one does; a [lints] table, also written with a
/// quoted name, inherits only lints, which the check does not compare.
#[test]
fn an_inheritance_written_with_a_quoted_workspace_key_is_judged() {
    let root = "\n[workspace.package]\nauthors = [\"one\"]\n";
    for a in [
        "authors.\"workspace\" = true\n",
        "authors.'workspace' = true\n",
        "authors = { \"workspace\" = true }\n",
    ] {
        let f = PinFixture::inherited_move(root, a, "\"one\"", "\"two\"");
        assert_inherited(&f.check(&HEAD_RANGE), a);
    }
    let root = "\n[workspace.package]\nauthors = [\"one\"]\n\n\
                [workspace.lints.rust]\nunsafe_code = \"forbid\"\n";
    for a in [
        "\n[lints]\n\"workspace\" = true\n",
        "\n[ \"lints\" ]\nworkspace = true\n",
    ] {
        let f = PinFixture::inherited_move(root, a, "\"one\"", "\"two\"");
        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 0, "{a}:\n{text}");
    }
}

/// The crate manifest is read as TOML records: a line inside a multi-line string that looks
/// like a [lints] table opens no table.
#[test]
fn a_lints_header_inside_a_multi_line_string_does_not_hide_an_inheritance() {
    let root = "\n[workspace.package]\nauthors = [\"one\"]\n";
    let a = "description = \"\"\"\n[ \"lints\" ]\n\"\"\"\nauthors.workspace = true\n";
    let f = PinFixture::inherited_move(root, a, "\"one\"", "\"two\"");
    assert_inherited(&f.check(&HEAD_RANGE), a);
}

/// Text inside a string that reads like a workspace key inherits nothing.
#[test]
fn a_workspace_key_inside_a_string_is_no_inheritance() {
    let root = "\n[workspace.package]\nauthors = [\"one\"]\n";
    let mut failures = Vec::new();
    for a in [
        "description = \"authors.workspace = true\"\n",
        "description = \"\"\"\nauthors.workspace = true\n\"\"\"\n",
    ] {
        let f = PinFixture::inherited_move(root, a, "\"one\"", "\"two\"");
        let (code, text) = f.check(&HEAD_RANGE);
        if code != 0 {
            failures.push(format!("{a:?}: exit {code}\n{text}"));
        }
    }
    assert_cases(failures);
}

/// The keys package and dependencies of the root [workspace] are inherited sources also
/// when written as inline tables, at the top under workspace. as well.
#[test]
fn an_inline_table_of_the_root_workspace_is_an_inherited_source() {
    let mut failures = Vec::new();
    let mut case = |what: &str, f: PinFixture| {
        let (code, text) = f.check(&HEAD_RANGE);
        // reasons_of panics without a violation, which would hide the other inputs.
        let inherited = code == 1
            && text.contains("crates/tasty-plugin-alpha: shipped content changed")
            && reasons_of(&text, "alpha")
                .iter()
                .any(|r| r.starts_with("tasty-a ") && r.contains(INHERITED));
        if code != 1 || !inherited {
            failures.push(format!("{what}: exit {code}\n{text}"));
        }
    };
    case(
        "package in [workspace]",
        PinFixture::inherited_move(
            "package = { authors = [\"one\"] }\n",
            AUTHORS,
            "\"one\"",
            "\"two\"",
        ),
    );
    case(
        "dependencies in [workspace]",
        PinFixture::inherited_move(
            "dependencies = { tasty-b = { path = \"crates/tasty-b\", version = \"0.1.0\" } }\n",
            "\n[dependencies]\ntasty-b.workspace = true\n",
            "\"0.1.0\" }",
            "\"0.1\" }",
        ),
    );
    case(
        "workspace.package at the top",
        PinFixture::inherited_move_whole(
            "workspace.members = [\"crates/*\"]\nworkspace.resolver = \"2\"\n\
             workspace.package = { authors = [\"one\"] }\n",
            AUTHORS,
            "\"one\"",
            "\"two\"",
        ),
    );
    assert_cases(failures);
}

/// A dotted key at the top of the root manifest is read as the same key in its table: a
/// multi-line value there stops the check when it changed, and a plain one is compared.
#[test]
fn a_multi_line_top_level_dotted_key_of_the_inherited_sources_is_read() {
    let root = "workspace.members = [\"crates/*\"]\nworkspace.resolver = \"2\"\n\
                workspace.package.description = \"\"\"\none\n\"\"\"\n\
                workspace.package.authors = [\"a\"]\n";
    let f = PinFixture::inherited_move_whole(root, AUTHORS, "one\n", "two\n");
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "a multi-line string in the inherited sections of the root Cargo.toml",
    );
    let f = PinFixture::inherited_move_whole(root, AUTHORS, "[\"a\"]", "[\"b\"]");
    assert_inherited(&f.check(&HEAD_RANGE), "authors");
}

/// version.workspace = true in [package] takes the version of [workspace.package] in the
/// same manifest: a change there is the inherited change, not content.
#[test]
fn a_root_crate_that_inherits_a_changed_workspace_version_demands_a_bump() {
    let manifest = "[workspace]\n\n[workspace.package]\nversion = \"1.0.0\"\n\n\
                    [package]\nname = \"ext\"\nversion.workspace = true\nedition = \"2021\"\n";
    let f = PinFixture::new();
    f.root_crate_source(manifest, &[]);
    f.ext_write(
        "Cargo.toml",
        &manifest.replacen("version = \"1.0.0\"", "version = \"1.0.1\"", 1),
    );
    f.move_ext_pin();
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        reasons_of(&text, "beta")
            .iter()
            .any(|r| r
                .contains("the inherited [workspace.dependencies] or [workspace.package] changed")),
        "{text}"
    );
    assert!(!text.contains("changed: Cargo.toml"), "{text}");
}

const OTHER_MANIFEST: &str =
    "[package]\nname = \"other\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

/// The build script of a package in a directory of the repository reads its
/// rerun-if-changed paths from that package, as Cargo runs it: ../../data.txt is the
/// data.txt at the root.
#[test]
fn a_root_crate_scans_a_sub_package_build_script_from_its_own_root() {
    let f = PinFixture::new();
    f.root_crate_source(
        EXT_MANIFEST,
        &[
            ("crates/other/Cargo.toml", OTHER_MANIFEST),
            ("crates/other/src/lib.rs", "pub fn o() {}\n"),
            (
                "crates/other/build.rs",
                "fn main() {\n    println!(\"cargo:rerun-if-changed=../../data.txt\");\n}\n",
            ),
            ("data.txt", "1\n"),
        ],
    );
    f.ext_write("data.txt", "2\n");
    f.move_ext_pin();
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        reasons_of(&text, "beta")
            .iter()
            .any(|r| r.contains("changed: data.txt")),
        "{text}"
    );
}

/// A file that a build script includes is not a build script next to a package manifest,
/// so its rerun-if-changed paths are read from the crate judged: both stop the check.
#[test]
fn a_root_crate_resolves_a_helper_of_a_build_script_from_the_crate_being_judged() {
    for target in ["../../data.txt", "../../../outside.txt"] {
        let f = PinFixture::new();
        f.root_crate_source(
            EXT_MANIFEST,
            &[
                ("crates/other/Cargo.toml", OTHER_MANIFEST),
                ("crates/other/src/lib.rs", "pub fn o() {}\n"),
                (
                    "crates/other/build.rs",
                    "#[path = \"support/helper.rs\"]\nmod helper;\n\nfn main() {\n    helper::h();\n}\n",
                ),
                (
                    "crates/other/support/helper.rs",
                    &format!(
                        "pub fn h() {{\n    println!(\"cargo:rerun-if-changed={target}\");\n}}\n"
                    ),
                ),
                ("data.txt", "1\n"),
            ],
        );
        f.ext_write("data.txt", "2\n");
        f.move_ext_pin();
        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 2, "{target}:\n{text}");
        assert!(
            text.contains(&format!(
                "ext reads a path above the source root (crates/other/support/helper.rs: {target})"
            )),
            "{target}:\n{text}"
        );
    }
}

/// A file named build.rs that is not next to a package manifest is not a build script of
/// its own package: its rerun-if-changed paths are read from the crate judged.
#[test]
fn a_build_rs_away_from_a_package_manifest_is_read_from_the_crate_being_judged() {
    let f = PinFixture::new();
    f.root_crate_source(
        EXT_MANIFEST,
        &[
            ("crates/other/Cargo.toml", OTHER_MANIFEST),
            ("crates/other/src/lib.rs", "pub fn o() {}\n"),
            (
                "crates/other/build.rs",
                "#[path = \"support/build.rs\"]\nmod helper;\n\nfn main() {\n    helper::h();\n}\n",
            ),
            (
                "crates/other/support/build.rs",
                "pub fn h() {\n    println!(\"cargo:rerun-if-changed=../../data.txt\");\n}\n",
            ),
            ("data.txt", "1\n"),
        ],
    );
    f.ext_write("data.txt", "2\n");
    f.move_ext_pin();
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains(
            "ext reads a path above the source root (crates/other/support/build.rs: ../../data.txt)"
        ),
        "{text}"
    );
}

/// Sets `build = <value>` in the manifest of tasty-a, puts a build script that reruns on
/// ../outside.txt at `script` (with a manifest of the package nested next to it when
/// `nested`), moves the pin there, then changes crates/outside.txt and moves the pin again.
fn move_past_a_build_script(value: &str, script: &str, nested: bool) -> (i32, String) {
    let f = PinFixture::new();
    f.tasty_write(
        "crates/tasty-a/Cargo.toml",
        &format!(
            "[package]\nname = \"tasty-a\"\nversion = \"0.1.0\"\nedition = \"2021\"\nbuild = {value}\n"
        ),
    );
    let dir = Path::new("crates/tasty-a").join(script);
    let dir = dir.parent().expect("script directory");
    if nested {
        f.tasty_write(
            &dir.join("Cargo.toml").to_string_lossy(),
            "[package]\nname = \"nested\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
    }
    f.tasty_write(
        &Path::new("crates/tasty-a").join(script).to_string_lossy(),
        "fn main() {\n    println!(\"cargo:rerun-if-changed=../outside.txt\");\n}\n",
    );
    f.tasty_write("crates/outside.txt", "one\n");
    let t2 = f.tasty_commit("give tasty-a a build script");
    f.move_pin(&t2);
    f.commit("move the pin to the build script");
    f.tasty_write("crates/outside.txt", "two\n");
    let t3 = f.tasty_commit("change the file the build script reruns on");
    f.move_pin(&t3);
    f.commit("move the pin past the change");
    f.check(&HEAD_RANGE)
}

/// Cargo reads the paths of a build script from the package that runs it. A `build` that
/// names the build.rs of a package nested in the crate (also through ./, or with an escape
/// that is not decoded) stops the check instead of reading ../outside.txt from the nested
/// package.
#[test]
fn a_build_script_borrowed_from_a_nested_package_is_undecidable() {
    for (value, want) in [
        (
            "\"nested/build.rs\"",
            "tasty-a uses crates/tasty-a/nested/build.rs as its build script, which sits next \
             to the manifest of another package (crates/tasty-a/nested/Cargo.toml)",
        ),
        (
            "\"./nested/build.rs\"",
            "tasty-a uses crates/tasty-a/nested/build.rs as its build script",
        ),
        (
            "\"nest\\u0065d/build.rs\"",
            "cannot read the build script of tasty-a (crates/tasty-a/Cargo.toml at ",
        ),
    ] {
        let (code, text) = move_past_a_build_script(value, "nested/build.rs", true);
        assert_eq!(code, 2, "{value}:\n{text}");
        assert!(text.contains(want), "{value}:\n{text}");
    }
}

/// The build.rs of a package nested in tasty-a, used by a source of tasty-a through
/// include!, reads ../outside.txt from tasty-a as Cargo runs it, not from the nested
/// package: a change of crates/outside.txt alone stops the check, from the build script of
/// tasty-a (one line or several) or from a module of its library.
#[test]
fn a_crate_that_uses_the_build_script_of_a_nested_package_as_a_source_is_undecidable() {
    let nested = "fn main() {\n    println!(\"cargo:rerun-if-changed=../outside.txt\");\n    \
                  let text = std::fs::read_to_string(\"../outside.txt\").unwrap();\n    \
                  let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
                  std::fs::write(format!(\"{out}/outside.txt\"), text).unwrap();\n}\n";
    let want = "tasty-a uses crates/tasty-a/nested/build.rs, the build script of another \
                package (crates/tasty-a/nested/Cargo.toml), as a source";
    let mut failures = Vec::new();
    for (label, rel, body) in [
        (
            "build.rs, one line",
            "crates/tasty-a/build.rs",
            "include!(\"nested/build.rs\");\n".to_string(),
        ),
        (
            "build.rs, over three lines",
            "crates/tasty-a/build.rs",
            "include!(\n    \"nested/build.rs\"\n);\n".to_string(),
        ),
        (
            "src/lib.rs, in a module",
            "crates/tasty-a/src/lib.rs",
            format!("{TASTY_A_LIB}mod m {{\n    include!(\"../nested/build.rs\");\n}}\n"),
        ),
    ] {
        let f = PinFixture::tasty_moved_twice(
            &[
                (
                    "crates/tasty-a/nested/Cargo.toml",
                    "[package]\nname = \"nested\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
                ),
                ("crates/tasty-a/nested/build.rs", nested),
                ("crates/outside.txt", "one\n"),
                (rel, &body),
            ],
            &[("crates/outside.txt", "two\n")],
        );
        let (code, text) = f.check(&HEAD_RANGE);
        if code != 2 || !text.contains(want) {
            failures.push(format!(
                "{label}: want exit 2 with {want:?}, got exit {code}:\n{text}"
            ));
        }
    }
    assert_cases(failures);
}

/// A manifest next to an included build.rs that git cannot look up is not taken as missing:
/// the first lookup of whether that manifest is there fails here, and the later ones go to
/// git.
#[test]
fn a_manifest_lookup_of_an_included_build_script_that_fails_is_undecidable() {
    const MARK: &str = "zz-manifest-lookup-died-here";
    let f = PinFixture::tasty_moved_twice(
        &[
            (
                "crates/tasty-a/nested/Cargo.toml",
                "[package]\nname = \"nested\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "crates/tasty-a/nested/build.rs",
                "fn main() {\n    println!(\"cargo:rerun-if-changed=../outside.txt\");\n}\n",
            ),
            (
                "crates/tasty-a/build.rs",
                "include!(\"nested/build.rs\");\n",
            ),
            ("crates/outside.txt", "one\n"),
        ],
        &[("crates/outside.txt", "two\n")],
    );
    let stub = tempfile::tempdir().expect("stub dir");
    let once = stub.path().join("failed-once");
    support::write_executable(
        &stub.path().join("git"),
        format!(
            "#!/bin/sh\ncase \" $* \" in *\" cat-file -e \"*nested/Cargo.toml*|*\" ls-tree \"*nested/Cargo.toml*) if [ ! -e \"{once}\" ]; then : > \"{once}\"; echo {MARK} >&2; exit 68; fi ;; esac\nexec \"{real}\" \"$@\"\n",
            once = once.display(),
            real = real_git()
        ),
    )
    .expect("write the stub");
    let mut cmd = f.command(false);
    cmd.env("PATH", path_with(stub.path()));
    let (code, text) = run(cmd, &HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("cannot read the tree entry of crates/tasty-a/nested/Cargo.toml at "),
        "{text}"
    );
    assert!(
        text.contains(MARK),
        "the stand-in did not fail the lookup:\n{text}"
    );
}

/// A build script of the crate itself, and `build = false`, take the usual path: the
/// rerun-if-changed path is read from the crate and stops the check as outside it.
#[test]
fn an_own_or_disabled_build_script_takes_the_usual_path() {
    for (value, script) in [
        ("\"./build.rs\"", "build.rs"),
        ("\"tools/build.rs\"", "tools/build.rs"),
        ("false", "build.rs"),
    ] {
        let (code, text) = move_past_a_build_script(value, script, false);
        assert_eq!(code, 2, "{value}:\n{text}");
        assert!(
            text.contains(&format!(
                "tasty-a reads crates/outside.txt outside its crate (crates/tasty-a/{script})"
            )),
            "{value}:\n{text}"
        );
    }
}

/// rustfmt gets the edition of [package], or of [workspace.package] when [package] inherits
/// it, not an edition of another table that comes first. `gen` is reserved in 2024, so the
/// wrong edition makes a formatting change look like content.
#[test]
fn a_root_crate_reads_the_edition_of_its_package_section() {
    let inherits = "[workspace]\n\n[workspace.package]\nedition = \"2021\"\n\n\
                    [package]\nname = \"ext\"\nversion = \"1.0.0\"\nedition.workspace = true\n";
    let own = "[workspace]\n\n[workspace.package]\nedition = \"2024\"\n\n\
               [package]\nname = \"ext\"\nversion = \"1.0.0\"\nedition = \"2021\"\n";
    for manifest in [inherits, own] {
        let f = PinFixture::new();
        f.root_crate_source(manifest, &[("src/lib.rs", "pub fn gen( ){}\n")]);
        f.ext_write("src/lib.rs", "pub fn gen() {}\n");
        f.move_ext_pin();
        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 0, "{manifest}:\n{text}");
    }
}

/// A path above the repository stops the check from shipped code, not from tests/.
#[test]
fn a_root_crate_reads_above_its_repository_only_from_shipped_code() {
    let line = "pub const X: &str = include_str!(\"../../x\");\n";
    let (code, text) = PinFixture::ext_move(|f| {
        f.ext_write("tests/t.rs", &format!("#[test]\nfn t() {{}}\n{line}"))
    });
    assert_eq!(code, 0, "tests/:\n{text}");

    let (code, text) =
        PinFixture::ext_move(|f| f.ext_write("src/lib.rs", &format!("{EXT_LIB}{line}")));
    assert_eq!(code, 2, "src/:\n{text}");
    assert!(
        text.contains("ext reads a path above the source root (src/lib.rs: ../../x)"),
        "src/:\n{text}"
    );
}

/// The root crate covers its whole repository: a change of another package in it is a
/// change of the root crate too.
#[test]
fn a_pin_move_of_a_root_crate_covers_the_whole_repository() {
    let f = PinFixture::new();
    f.root_crate_source(
        EXT_MANIFEST,
        &[
            ("crates/other/Cargo.toml", OTHER_MANIFEST),
            ("crates/other/src/lib.rs", "pub fn o() {}\n"),
        ],
    );
    f.ext_write("crates/other/src/lib.rs", "pub fn o() {}\npub fn p() {}\n");
    f.move_ext_pin();
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("changed: crates/other/src/lib.rs"), "{text}");
}

/// Only the #[cfg(test)] part of the root crate changed; needs the real judge.
#[test]
fn a_pin_move_of_a_root_crate_that_changes_only_test_code_needs_no_bump() {
    let lib = format!(
        "{EXT_LIB}\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn t() {{\n        assert_eq!(super::e(), 1);\n    }}\n}}\n"
    );
    let f = PinFixture::new();
    f.root_crate_source(EXT_MANIFEST, &[("src/lib.rs", &lib)]);
    f.ext_write(
        "src/lib.rs",
        &lib.replace(
            "assert_eq!(super::e(), 1);",
            "assert_eq!(super::e(), 1, \"e\");",
        ),
    );
    f.move_ext_pin();
    let (code, text) = f.check_judged(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");

    // The same with the library outside src/: the whole repository is scanned.
    let f = PinFixture::new();
    f.root_crate_source(
        &format!("{EXT_MANIFEST}\n[lib]\npath = \"app/lib.rs\"\n"),
        &[("app/lib.rs", &lib)],
    );
    f.ext_write(
        "app/lib.rs",
        &lib.replace(
            "assert_eq!(super::e(), 1);",
            "assert_eq!(super::e(), 1, \"e\");",
        ),
    );
    f.move_ext_pin();
    let (code, text) = f.check_judged(&HEAD_RANGE);
    assert_eq!(code, 0, "app/lib.rs:\n{text}");
}

// ── root build inputs ────────────────────────────────────────────────────────

/// Case 9: Only an entry of [workspace.dependencies] changed (no rev change).
#[test]
fn a_workspace_dependency_entry_change_flags_the_plugins_that_link_it() {
    let f = PinFixture::new();
    let toml = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
    let line = toml
        .lines()
        .find(|l| l.starts_with("tasty-b = "))
        .expect("tasty-b entry")
        .to_string();
    let changed = line.replacen(" }", ", default-features = false }", 1);
    write(&f.repo, "Cargo.toml", &toml.replacen(&line, &changed, 1));
    f.cargo(&["metadata", "--format-version", "1"]);
    f.commit("turn off the default features of tasty-b");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("crates/tasty-plugin-beta: shipped content changed"),
        "{text}"
    );
    assert!(!text.contains("crates/tasty-plugin-alpha:"), "{text}");
    assert!(
        text.contains("Cargo.toml [workspace.dependencies] tasty-b:"),
        "{text}"
    );
    assert!(text.contains("default-features = false"), "{text}");
}

impl PinFixture {
    /// Gives tasty-a the features `x` and `y` and moves the pin there, so that entries can
    /// name them.
    fn with_features(&self) {
        self.tasty_write(
            "crates/tasty-a/Cargo.toml",
            "[package]\nname = \"tasty-a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [features]\nx = []\ny = []\n",
        );
        let t2 = self.tasty_commit("add features");
        self.move_pin(&t2);
        self.commit("move the pin to the features");
    }

    /// Replaces the tasty-a entry line of the root Cargo.toml with `with(line)`.
    fn edit_tasty_a_entry(&self, with: impl Fn(&str) -> String) {
        let toml = fs::read_to_string(self.repo.join("Cargo.toml")).expect("read");
        let line = toml
            .lines()
            .find(|l| l.trim_start().starts_with("tasty-a = "))
            .expect("tasty-a entry")
            .to_string();
        write(
            &self.repo,
            "Cargo.toml",
            &toml.replacen(&line, &with(&line), 1),
        );
        self.cargo(&["metadata", "--format-version", "1"]);
    }

    fn assert_only_alpha_flagged(&self, what: &str) {
        let (code, text) = self.check(&HEAD_RANGE);
        assert_eq!(code, 1, "{what}:\n{text}");
        assert!(
            text.contains("crates/tasty-plugin-alpha: shipped content changed"),
            "{what}:\n{text}"
        );
        assert!(
            !text.contains("crates/tasty-plugin-beta:"),
            "{what}:\n{text}"
        );
        assert!(
            text.contains("Cargo.toml [workspace.dependencies] tasty-a:"),
            "{what}:\n{text}"
        );
    }
}

/// An entry written over several lines is one entry: changing only a continuation line
/// changes the entry.
#[test]
fn a_continuation_line_of_a_multi_line_entry_is_part_of_the_entry() {
    let f = PinFixture::new();
    f.with_features();
    f.edit_tasty_a_entry(|l| l.replacen(" }", ", features = [\n    \"x\",\n] }", 1));
    f.commit("list the features of tasty-a on several lines");
    let toml = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
    write(
        &f.repo,
        "Cargo.toml",
        &toml.replacen("    \"x\",\n", "    \"x\",\n    \"y\",\n", 1),
    );
    f.cargo(&["metadata", "--format-version", "1"]);
    f.commit("add a feature on its own line");

    f.assert_only_alpha_flagged("a continuation line was skipped");
}

/// `name.features = [...]` belongs to the entry `name`.
#[test]
fn a_dotted_key_belongs_to_its_entry() {
    let f = PinFixture::new();
    f.with_features();
    f.edit_tasty_a_entry(|l| {
        let inner = l
            .trim_start_matches("tasty-a = { ")
            .trim_end_matches(" }")
            .to_string();
        inner
            .split(", ")
            .map(|kv| format!("tasty-a.{kv}"))
            .collect::<Vec<_>>()
            .join("\n")
    });
    f.commit("write tasty-a with dotted keys");
    let toml = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
    let rev_line = toml
        .lines()
        .find(|l| l.starts_with("tasty-a.rev = "))
        .expect("dotted rev")
        .to_string();
    write(
        &f.repo,
        "Cargo.toml",
        &toml.replacen(
            &rev_line,
            &format!("{rev_line}\ntasty-a.features = [\"x\"]"),
            1,
        ),
    );
    f.cargo(&["metadata", "--format-version", "1"]);
    f.commit("turn on a feature with a dotted key");

    f.assert_only_alpha_flagged("a dotted key was skipped");
}

/// Indentation does not hide an entry.
#[test]
fn an_indented_entry_is_still_an_entry() {
    let f = PinFixture::new();
    f.with_features();
    f.edit_tasty_a_entry(|l| format!("  {l}"));
    f.commit("indent the tasty-a entry");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "indentation alone changed the entry:\n{text}");

    f.edit_tasty_a_entry(|l| l.replacen(" }", ", features = [\"x\"] }", 1));
    f.commit("turn on a feature in the indented entry");
    f.assert_only_alpha_flagged("an indented entry was skipped");
}

/// An entry that no locked package answers to cannot be judged.
#[test]
fn a_changed_entry_without_a_locked_package_is_undecidable() {
    let f = PinFixture::new();
    let toml = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
    write(
        &f.repo,
        "Cargo.toml",
        &toml.replacen(
            "[workspace.dependencies]\n",
            "[workspace.dependencies]\nnot-locked = \"1\"\n",
            1,
        ),
    );
    f.commit("declare an unused dependency");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains(
            "not-locked changed in the root Cargo.toml, but no package not-locked is in Cargo.lock"
        ),
        "{text}"
    );
}

/// A changed line whose key is not read (here a quoted key) stops the check.
#[test]
fn a_changed_entry_line_that_cannot_be_read_is_undecidable() {
    let f = PinFixture::new();
    let toml = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
    write(
        &f.repo,
        "Cargo.toml",
        &toml.replacen(
            "[workspace.dependencies]\n",
            "[workspace.dependencies]\n\"quoted\" = \"1\"\n",
            1,
        ),
    );
    f.commit("declare a dependency with a quoted key");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("cannot read a changed line of [workspace.dependencies]"),
        "{text}"
    );
    assert!(text.contains("\"quoted\" = \"1\""), "{text}");
}

impl PinFixture {
    /// Turns off the default features of tasty-b in its entry line and commits.
    fn turn_off_tasty_b_defaults(&self) {
        let toml = fs::read_to_string(self.repo.join("Cargo.toml")).expect("read");
        let line = toml
            .lines()
            .find(|l| l.starts_with("tasty-b = "))
            .expect("tasty-b entry")
            .to_string();
        let changed = line.replacen(" }", ", default-features = false }", 1);
        write(&self.repo, "Cargo.toml", &toml.replacen(&line, &changed, 1));
        self.cargo(&["metadata", "--format-version", "1"]);
        self.commit("turn off the default features of tasty-b");
    }

    /// Moves the tasty-a entry line into a table `[workspace.dependencies.<name>]` written
    /// as `name` (quotes kept), one key per line, in front of [profile.release]. Does not
    /// commit.
    fn tasty_a_as_subtable(&self, name: &str) {
        let toml = fs::read_to_string(self.repo.join("Cargo.toml")).expect("read");
        let line = toml
            .lines()
            .find(|l| l.starts_with("tasty-a = { "))
            .expect("tasty-a entry")
            .to_string();
        let body = line
            .trim_start_matches("tasty-a = { ")
            .trim_end_matches(" }")
            .split(", ")
            .collect::<Vec<_>>()
            .join("\n");
        let toml = toml.replacen(&format!("{line}\n"), "", 1).replacen(
            "[profile.release]",
            &format!("[workspace.dependencies.{name}]\n{body}\n\n[profile.release]"),
            1,
        );
        write(&self.repo, "Cargo.toml", &toml);
        self.cargo(&["metadata", "--format-version", "1"]);
    }
}

/// Quotes and spaces around the dots do not change the table cargo reads, so a quoted
/// `[workspace.dependencies]` header is read as that table.
#[test]
fn a_quoted_workspace_dependencies_table_is_read() {
    for header in [
        "[workspace.\"dependencies\"]",
        "[ \"workspace\" . dependencies ]",
        "['workspace'.'dependencies']",
    ] {
        let f = PinFixture::new();
        f.edit_root("[workspace.dependencies]\n", &format!("{header}\n"));
        f.cargo(&["metadata", "--format-version", "1"]);
        f.commit("quote the dependencies table");
        f.turn_off_tasty_b_defaults();

        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 1, "{header}:\n{text}");
        assert!(
            text.contains("crates/tasty-plugin-beta: shipped content changed"),
            "{header}:\n{text}"
        );
        assert!(
            !text.contains("crates/tasty-plugin-alpha:"),
            "{header}:\n{text}"
        );
        assert!(
            text.contains("Cargo.toml [workspace.dependencies] tasty-b:"),
            "{header}:\n{text}"
        );
    }
}

/// A `[workspace.dependencies."<name>"]` table with a quoted name is the entry `<name>`.
#[test]
fn a_quoted_workspace_dependency_subtable_is_read() {
    let f = PinFixture::new();
    f.with_features();
    f.tasty_a_as_subtable("\"tasty-a\"");
    f.commit("write tasty-a as a quoted table");
    f.edit_root(
        "[workspace.dependencies.\"tasty-a\"]\n",
        "[workspace.dependencies.\"tasty-a\"]\nfeatures = [\"x\"]\n",
    );
    f.cargo(&["metadata", "--format-version", "1"]);
    f.commit("turn on a feature in the quoted table");

    f.assert_only_alpha_flagged("a quoted table name was skipped");
}

/// A table that reads as [workspace.dependencies] once quotes are dropped, but that TOML
/// reads as another table (a dot inside the quotes), is not read as entries; a changed line
/// of it stops the check instead of passing unseen.
#[test]
fn a_workspace_dependencies_table_name_that_is_not_read_is_undecidable() {
    let f = PinFixture::new();
    f.edit_root(
        "[profile.release]",
        "[workspace.\"dependencies.tasty-a\"]\nfeatures = [\"x\"]\n\n[profile.release]",
    );
    f.cargo(&["metadata", "--format-version", "1"]);
    f.commit("add a table whose quoted name holds a dot");
    f.edit_root("features = [\"x\"]", "features = [\"y\"]");
    f.commit("change a line of that table");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("cannot read a changed line of [workspace.dependencies]"),
        "{text}"
    );
    assert!(
        text.contains("[workspace.\"dependencies.tasty-a\"] features = [\"y\"]"),
        "{text}"
    );
}

/// A tab inside an entry line does not cut off what follows it: the change after the tab is
/// seen, and the violation block shows both values in full.
#[test]
fn a_tab_inside_a_workspace_dependency_entry_does_not_hide_a_change() {
    let f = PinFixture::new();
    f.with_features();
    f.edit_tasty_a_entry(|l| l.replacen(" }", ",\tfeatures = [\"x\"] }", 1));
    f.commit("turn on a feature after a tab");
    f.edit_tasty_a_entry(|l| l.replacen("[\"x\"]", "[\"y\"]", 1));
    f.commit("change the feature after the tab");

    f.assert_only_alpha_flagged("a change after a tab was cut off");
    let (_, text) = f.check(&HEAD_RANGE);
    let reason = reasons_of(&text, "alpha")
        .into_iter()
        .find(|r| r.starts_with("Cargo.toml [workspace.dependencies] tasty-a:"))
        .unwrap_or_else(|| panic!("the tasty-a reason:\n{text}"));
    let (before, after) = reason.split_once(" → ").expect("before → after");
    assert!(before.contains("features = [\"x\"]"), "{reason}");
    assert!(after.contains("features = [\"y\"]"), "{reason}");
}

/// The same in a `[workspace.dependencies.<name>]` table, with the tab on either side of
/// the `=`.
#[test]
fn a_tab_inside_a_workspace_dependency_subtable_line_does_not_hide_a_change() {
    for line in ["features =\t[\"x\"]", "features\t= [\"x\"]"] {
        let f = PinFixture::new();
        f.with_features();
        f.tasty_a_as_subtable("tasty-a");
        f.edit_root(
            "[workspace.dependencies.tasty-a]\n",
            &format!("[workspace.dependencies.tasty-a]\n{line}\n"),
        );
        f.cargo(&["metadata", "--format-version", "1"]);
        f.commit("turn on a feature in the table, with a tab");
        f.edit_root(line, &line.replacen("[\"x\"]", "[\"y\"]", 1));
        f.cargo(&["metadata", "--format-version", "1"]);
        f.commit("change the feature after the tab");

        f.assert_only_alpha_flagged(&format!("{line:?}: a change after a tab was cut off"));
    }
}

/// Adds a line that is not read as an entry; gives the line, its changed form, and how the
/// changed line is shown.
type AddUnreadableLine = fn(&PinFixture) -> (String, String, String);

/// A line that is not read as an entry still stops the check when only the part after a
/// tab changed. One input per place that reports such a line: a quoted key in
/// [workspace.dependencies], a quoted key in a `[workspace.dependencies.<name>]` table, a
/// table name that is not read as an entry name, and a table that only reads as
/// [workspace.dependencies] once quotes are dropped.
#[test]
fn an_unreadable_workspace_dependency_line_changed_after_a_tab_is_undecidable() {
    let cases: [(&str, AddUnreadableLine); 4] = [
        ("a quoted key in the table", |f| {
            let line = "\"q\" = { version = \"1\",\tdefault-features = true }".to_string();
            f.edit_root(
                "[workspace.dependencies]\n",
                &format!("[workspace.dependencies]\n{line}\n"),
            );
            let to = line.replacen("true", "false", 1);
            (
                line,
                to,
                "\"q\" = { version = \"1\",\tdefault-features = false }".into(),
            )
        }),
        ("a quoted key in a dependency table", |f| {
            f.tasty_a_as_subtable("tasty-a");
            let line = "\"q\" = [1,\t2]".to_string();
            f.edit_root(
                "[workspace.dependencies.tasty-a]\n",
                &format!("[workspace.dependencies.tasty-a]\n{line}\n"),
            );
            (
                line,
                "\"q\" = [1,\t3]".into(),
                "[workspace.dependencies.tasty-a] \"q\" = [1,\t3]".into(),
            )
        }),
        ("a table name that is not an entry name", |f| {
            let url = format!("file://{}", f.tasty.display());
            let line = "default-features =\ttrue".to_string();
            f.edit_root(
                "[profile.release]",
                &format!(
                    "[workspace.dependencies.\"별칭\"]\ngit = \"{url}\"\npackage = \"tasty-b\"\n\
                     {line}\n\n[profile.release]"
                ),
            );
            (
                line,
                "default-features =\tfalse".into(),
                "[workspace.dependencies.\"별칭\"] default-features =\tfalse".into(),
            )
        }),
        ("a table that is another table in TOML", |f| {
            let line = "x = [1,\t2]".to_string();
            f.edit_root(
                "[profile.release]",
                &format!("[workspace.\"dependencies.tasty-a\"]\n{line}\n\n[profile.release]"),
            );
            (
                line,
                "x = [1,\t3]".into(),
                "[workspace.\"dependencies.tasty-a\"] x = [1,\t3]".into(),
            )
        }),
    ];
    for (what, add) in cases {
        let f = PinFixture::new();
        let (from, to, shown) = add(&f);
        f.cargo(&["metadata", "--format-version", "1"]);
        f.commit("add a line that is not read as an entry");
        f.edit_root(&from, &to);
        f.cargo(&["metadata", "--format-version", "1"]);
        f.commit("change it after the tab");

        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 2, "{what}:\n{text}");
        assert!(
            text.contains("cannot read a changed line of [workspace.dependencies]"),
            "{what}:\n{text}"
        );
        assert!(text.contains(&shown), "{what}:\n{text}");
    }
}

impl PinFixture {
    /// The file:// url of the tasty repository.
    fn tasty_url(&self) -> String {
        format!("file://{}", self.tasty.display())
    }

    /// The commit the tasty entries of the root Cargo.toml point at.
    fn pinned_rev(&self) -> String {
        let toml = fs::read_to_string(self.repo.join("Cargo.toml")).expect("read");
        let line = toml
            .lines()
            .find(|l| l.starts_with("tasty-b = "))
            .expect("tasty-b entry");
        let tail = line.split_once("rev = \"").expect("rev").1;
        tail.split_once('"').expect("closing quote").0.to_string()
    }

    /// Puts `entry` on its own line after the tasty-i18n entry of the root Cargo.toml.
    fn add_entry(&self, entry: &str) {
        let toml = fs::read_to_string(self.repo.join("Cargo.toml")).expect("read");
        let line = toml
            .lines()
            .find(|l| l.starts_with("tasty-i18n = "))
            .expect("tasty-i18n entry")
            .to_string();
        write(
            &self.repo,
            "Cargo.toml",
            &toml.replacen(&format!("{line}\n"), &format!("{line}\n{entry}\n"), 1),
        );
    }

    /// Replaces the one occurrence of `from` in the file `rel` of the plugins repository.
    fn edit_file(&self, rel: &str, from: &str, to: &str) {
        let body = fs::read_to_string(self.repo.join(rel)).expect("read");
        assert_eq!(body.matches(from).count(), 1, "{from:?} in {rel}");
        write(&self.repo, rel, &body.replacen(from, to, 1));
    }
}

/// Whether the violation block of `plugin` carries the [workspace.dependencies] reason of
/// `key`.
fn has_entry_reason(text: &str, plugin: &str, key: &str) -> bool {
    let head = format!("crates/tasty-plugin-{plugin}: shipped content changed");
    text.contains(&head)
        && reasons_of(text, plugin)
            .iter()
            .any(|r| r.starts_with(&format!("Cargo.toml [workspace.dependencies] {key}:")))
}

/// Removing `package` from an entry points it at another package. Both the package before
/// and the package after are judged: beta, which links the new package, and alpha, which
/// links the old one, both carry the entry reason. Without alpha linking the old package,
/// beta still does.
#[test]
fn removing_a_package_rename_judges_the_new_package() {
    for alpha_links_tasty_b in [true, false] {
        let what = format!("alpha links tasty-b: {alpha_links_tasty_b}");
        let f = PinFixture::new();
        f.tasty_write(
            "crates/alias/Cargo.toml",
            "[package]\nname = \"alias\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        f.tasty_write("crates/alias/src/lib.rs", "pub fn z() {}\n");
        let t2 = f.tasty_commit("add the crate alias");
        f.move_pin(&t2);
        f.add_entry(&format!(
            "alias = {{ package = \"tasty-b\", git = \"{}\", rev = \"{t2}\" }}",
            f.tasty_url()
        ));
        f.edit_file(
            "crates/tasty-plugin-beta/Cargo.toml",
            "tasty-b.workspace = true",
            "alias.workspace = true",
        );
        if alpha_links_tasty_b {
            f.edit_file(
                "crates/tasty-plugin-alpha/Cargo.toml",
                "tasty-a.workspace = true\n",
                "tasty-a.workspace = true\ntasty-b.workspace = true\n",
            );
        }
        f.cargo(&["metadata", "--format-version", "1"]);
        f.commit("let beta use tasty-b under the name alias");
        f.edit_root("alias = { package = \"tasty-b\", ", "alias = { ");
        f.cargo(&["metadata", "--format-version", "1"]);
        f.commit("point alias at the crate alias");

        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 1, "{what}:\n{text}");
        assert!(has_entry_reason(&text, "beta", "alias"), "{what}:\n{text}");
        assert_eq!(
            has_entry_reason(&text, "alpha", "alias"),
            alpha_links_tasty_b,
            "{what}:\n{text}"
        );
    }
}

/// A removed entry is judged by the package it named.
#[test]
fn removing_a_workspace_dependency_judges_the_old_package() {
    let f = PinFixture::new();
    f.add_entry(&format!(
        "alias2 = {{ package = \"tasty-b\", git = \"{}\", rev = \"{}\" }}",
        f.tasty_url(),
        f.pinned_rev()
    ));
    f.cargo(&["metadata", "--format-version", "1"]);
    f.commit("declare an unused rename of tasty-b");
    let toml = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
    let line = toml
        .lines()
        .find(|l| l.starts_with("alias2 = "))
        .expect("alias2 entry")
        .to_string();
    f.edit_root(&format!("{line}\n"), "");
    f.cargo(&["metadata", "--format-version", "1"]);
    f.commit("remove it");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(has_entry_reason(&text, "beta", "alias2"), "{text}");
}

/// Adds the entry `alias = { <fields> }` (alias is no package, tasty-b is), commits, then
/// turns off its default features and commits again.
fn change_an_alias_entry(fields: &str) -> (i32, String) {
    let f = PinFixture::new();
    let fields = fields
        .replace("URL", &f.tasty_url())
        .replace("REV", &f.pinned_rev());
    f.add_entry(&format!("alias = {{ {fields} }}"));
    f.cargo(&["metadata", "--format-version", "1"]);
    f.commit("declare an unused rename of tasty-b");
    f.edit_root(
        &format!("alias = {{ {fields} }}"),
        &format!("alias = {{ {fields}, default-features = false }}"),
    );
    f.cargo(&["metadata", "--format-version", "1"]);
    f.commit("turn off its default features");
    f.check(&HEAD_RANGE)
}

/// The `package` field is read with a quoted key, with single quotes, and when `rev` comes
/// first: the entry is judged by tasty-b, which beta links, not by its key.
#[test]
fn a_package_field_written_with_a_quoted_key_or_single_quotes_is_read() {
    for fields in [
        "\"package\" = \"tasty-b\", git = \"URL\", rev = \"REV\"",
        "package = 'tasty-b', git = \"URL\", rev = \"REV\"",
        "rev = \"REV\", git = \"URL\", package = \"tasty-b\"",
    ] {
        let (code, text) = change_an_alias_entry(fields);
        assert_eq!(code, 1, "{fields}:\n{text}");
        assert!(
            has_entry_reason(&text, "beta", "alias"),
            "{fields}:\n{text}"
        );
        assert!(
            !text.contains("crates/tasty-plugin-alpha:"),
            "{fields}:\n{text}"
        );
    }
}

/// Only a field whose key is exactly `package` names the package: not a longer key that
/// ends in it, and not `package = ` inside a string.
#[test]
fn a_field_that_only_looks_like_package_is_not_the_package() {
    for extra in [
        "not-package = \"tasty-b\"",
        "'package' = 'tasty-a', note = 'package = \"tasty-b\"'",
    ] {
        let f = PinFixture::new();
        f.edit_tasty_a_entry(|l| l.replacen(" }", &format!(", {extra} }}"), 1));
        f.commit("add a field to tasty-a");
        f.edit_tasty_a_entry(|l| l.replacen(" }", ", default-features = false }", 1));
        f.commit("turn off the default features of tasty-a");

        f.assert_only_alpha_flagged(extra);
    }
}

/// `package` written as a dotted key or as a line of the entry table names the package.
#[test]
fn a_package_field_written_as_a_dotted_key_or_in_a_subtable_is_read() {
    for dotted in [true, false] {
        let f = PinFixture::new();
        let (url, rev) = (f.tasty_url(), f.pinned_rev());
        if dotted {
            f.add_entry(&format!(
                "alias.git = \"{url}\"\nalias.rev = \"{rev}\"\nalias.package = \"tasty-b\""
            ));
        } else {
            f.edit_root(
                "[profile.release]",
                &format!(
                    "[workspace.dependencies.alias]\ngit = \"{url}\"\nrev = \"{rev}\"\n\
                     package = \"tasty-b\"\n\n[profile.release]"
                ),
            );
        }
        f.cargo(&["metadata", "--format-version", "1"]);
        f.commit("declare an unused rename of tasty-b");
        if dotted {
            f.edit_root(
                "alias.package = \"tasty-b\"\n",
                "alias.package = \"tasty-b\"\nalias.default-features = false\n",
            );
        } else {
            f.edit_root(
                "package = \"tasty-b\"\n",
                "package = \"tasty-b\"\ndefault-features = false\n",
            );
        }
        f.cargo(&["metadata", "--format-version", "1"]);
        f.commit("turn off its default features");

        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 1, "dotted: {dotted}:\n{text}");
        assert!(
            has_entry_reason(&text, "beta", "alias"),
            "dotted: {dotted}:\n{text}"
        );
    }
}

/// The name is read apart from the compared value: moving only the rev of a renamed entry
/// is no entry change.
#[test]
fn a_rev_only_change_of_a_renamed_entry_is_not_an_entry_change() {
    let f = PinFixture::new();
    f.add_entry(&format!(
        "alias = {{ git = \"{}\", package = \"tasty-b\", rev = \"{}\" }}",
        f.tasty_url(),
        f.pinned_rev()
    ));
    f.cargo(&["metadata", "--format-version", "1"]);
    f.commit("declare an unused rename of tasty-b");
    f.tasty_write("README.md", "tasty\n");
    let t2 = f.tasty_commit("add a readme");
    f.move_pin(&t2);
    f.commit("move the pin");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("nothing to judge"), "{text}");
    assert!(
        text.lines().any(|line| {
            line.contains("note: Cargo.toml [workspace.dependencies] alias:")
                && line.contains("judged as a pin move")
        }),
        "{text}"
    );
}

/// A `package` that is there but cannot be read (an escape in its value or in its key)
/// stops the check; the key is not used in its place.
#[test]
fn an_unreadable_package_field_is_undecidable_not_the_key() {
    for (from, to) in [
        (" }", ", package = \"tasty\\u002db\" }"),
        (
            "tasty-b = { ",
            "tasty-b = { \"pack\\u0061ge\" = \"tasty-b\", ",
        ),
    ] {
        let f = PinFixture::new();
        let toml = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
        let line = toml
            .lines()
            .find(|l| l.starts_with("tasty-b = "))
            .expect("tasty-b entry")
            .to_string();
        f.edit_root(&line, &line.replacen(from, to, 1));
        f.cargo(&["metadata", "--format-version", "1"]);
        f.commit("name the package of tasty-b with an escape");

        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 2, "{to}:\n{text}");
        assert!(
            text.contains("the package name of the entry cannot be read on the after side"),
            "{to}:\n{text}"
        );
    }
}

/// A line of an entry that is not read (here a quoted `package` key, in a dotted key or in
/// the entry table) may rename its package, so the key does not stand in for the name:
/// beta links tasty-b through the key tasty-a while alpha links the real tasty-a under
/// another key, and a change of that entry stops the check.
#[test]
fn a_workspace_dependency_with_an_unreadable_package_line_is_undecidable() {
    for dotted in [true, false] {
        let f = PinFixture::new();
        let (url, rev) = (f.tasty_url(), f.pinned_rev());
        let toml = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
        let line = toml
            .lines()
            .find(|l| l.starts_with("tasty-a = "))
            .expect("tasty-a entry")
            .to_string();
        let real = format!("ta = {{ git = \"{url}\", rev = \"{rev}\", package = \"tasty-a\" }}");
        if dotted {
            f.edit_root(
                &line,
                &format!(
                    "{real}\ntasty-a.git = \"{url}\"\ntasty-a.rev = \"{rev}\"\n\
                     tasty-a.\"package\" = \"tasty-b\""
                ),
            );
        } else {
            f.edit_root(&line, &real);
            f.edit_root(
                "[profile.release]",
                &format!(
                    "[workspace.dependencies.tasty-a]\ngit = \"{url}\"\nrev = \"{rev}\"\n\
                     \"package\" = \"tasty-b\"\n\n[profile.release]"
                ),
            );
        }
        f.edit_file(
            "crates/tasty-plugin-alpha/Cargo.toml",
            "tasty-a.workspace = true",
            "ta.workspace = true",
        );
        f.edit_file(
            "crates/tasty-plugin-beta/Cargo.toml",
            "tasty-b.workspace = true",
            "tasty-a.workspace = true",
        );
        f.cargo(&["metadata", "--format-version", "1"]);
        f.commit("let beta use tasty-b under the key tasty-a");
        if dotted {
            f.edit_root(
                "tasty-a.\"package\" = \"tasty-b\"\n",
                "tasty-a.\"package\" = \"tasty-b\"\ntasty-a.default-features = false\n",
            );
        } else {
            f.edit_root(
                "\"package\" = \"tasty-b\"\n",
                "\"package\" = \"tasty-b\"\ndefault-features = false\n",
            );
        }
        f.cargo(&["metadata", "--format-version", "1"]);
        f.commit("turn off its default features");

        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 2, "dotted: {dotted}:\n{text}");
        assert!(
            text.contains(
                "[workspace.dependencies] tasty-a changed in the root Cargo.toml, but the \
                 package name of the entry cannot be read"
            ),
            "dotted: {dotted}:\n{text}"
        );
    }
}

/// Puts `block` in front of [workspace.dependencies], commits, then turns on feature `x` of
/// tasty-a and commits again.
fn multi_line_string_then_feature(block: &str) -> (i32, String) {
    let f = PinFixture::new();
    f.with_features();
    let toml = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
    write(
        &f.repo,
        "Cargo.toml",
        &toml.replacen(
            "[workspace.dependencies]\n",
            &format!("{block}\n[workspace.dependencies]\n"),
            1,
        ),
    );
    f.cargo(&["metadata", "--format-version", "1"]);
    f.commit("add a lint with a multi-line string");
    f.edit_tasty_a_entry(|l| l.replacen(" }", ", features = [\"x\"] }", 1));
    f.commit("turn on a feature of tasty-a");
    f.check(&HEAD_RANGE)
}

/// A multi-line string with a bracket in a skipped section must not swallow the
/// [workspace.dependencies] change after it.
#[test]
fn a_multi_line_string_in_an_inline_lint_table_is_undecidable() {
    let (code, text) = multi_line_string_then_feature(
        "[workspace.lints.rust]\n\
         dead_code = { level = \"deny\", priority = 0, note = \"\"\"\nkeep { open\n\"\"\" }\n",
    );
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("cannot read the root Cargo.toml"), "{text}");
    assert!(text.contains("a multi-line string"), "{text}");
}

#[test]
fn a_multi_line_string_in_a_lint_table_is_undecidable() {
    let (code, text) = multi_line_string_then_feature(
        "[workspace.lints.rust.dead_code]\nlevel = \"deny\"\nreason = \"\"\"\n[\n\"\"\"\n",
    );
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("cannot read the root Cargo.toml"), "{text}");
}

/// Build settings case 24: the release profile dist inherits release, so a change of
/// [profile.release] changes every plugin binary.
#[test]
fn a_release_profile_change_flags_every_plugin() {
    let f = PinFixture::new();
    f.edit_root("opt-level = 3", "opt-level = 2");
    f.commit("change the release profile");
    assert_every_plugin_flagged(
        &f.check(&HEAD_RANGE),
        "Cargo.toml [profile.release] (release profile chain: dist → release)",
    );
}

/// Case 12: The resolver changed; that can change feature resolution, so judge by hand.
#[test]
fn a_workspace_resolver_change_is_undecidable() {
    let f = PinFixture::new();
    let toml = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
    write(
        &f.repo,
        "Cargo.toml",
        &toml.replace("resolver = \"2\"", "resolver = \"3\""),
    );
    f.commit("move to resolver 3");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("[workspace] changed in the root Cargo.toml"),
        "{text}"
    );
}

/// Build settings case 27: the cargo config and the toolchain change every plugin binary.
#[test]
fn cargo_config_and_toolchain_changes_flag_every_plugin() {
    let f = PinFixture::new();
    f.write(
        ".cargo/config.toml",
        "[build]\nrustflags = [\"-C\", \"debuginfo=1\"]\n",
    );
    f.commit("add a cargo config");
    assert_every_plugin_flagged(&f.check(&HEAD_RANGE), ".cargo/config.toml (build settings)");

    f.write("rust-toolchain.toml", "[toolchain]\nchannel = \"1.96.0\"\n");
    f.commit("pin the toolchain");
    f.write("rust-toolchain.toml", "[toolchain]\nchannel = \"1.95.0\"\n");
    f.commit("move the toolchain");
    assert_every_plugin_flagged(
        &f.check(&HEAD_RANGE),
        "rust-toolchain.toml (build settings)",
    );
}

// ── Cargo.lock: external crates ──────────────────────────────────────────────
// A directory source stands in for crates.io, so the lock keeps the crates.io source without
// any network access. alpha and beta use `ext`; alpha also has `devx` as a dev-dependency;
// gamma uses neither.

struct ExtFixture {
    _tmp: tempfile::TempDir,
    repo: std::path::PathBuf,
    vendor: std::path::PathBuf,
    cargo_home: std::path::PathBuf,
}

impl ExtFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("temp dir");
        let repo = tmp.path().join("plugins");
        let vendor = tmp.path().join("vendor");
        let cargo_home = tmp.path().join("cargo-home");
        write(
            &cargo_home,
            "config.toml",
            &format!(
                "[source.crates-io]\nreplace-with = \"vendored\"\n[source.vendored]\ndirectory = \"{}\"\n",
                vendor.display()
            ),
        );
        fs::create_dir_all(&repo).expect("plugins dir");
        init_repo(&repo);
        run_git(&repo, &["checkout", "--quiet", "-b", "main"]);
        write(&repo, ".gitignore", "target\n");
        write(
            &repo,
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n\n\
             [workspace.dependencies]\next = \"1\"\ndevx = \"1\"\n",
        );
        for (p, deps) in [
            (
                "alpha",
                "[dependencies]\next.workspace = true\n\n[dev-dependencies]\ndevx.workspace = true\n",
            ),
            ("beta", "[dependencies]\next.workspace = true\n"),
            ("gamma", ""),
        ] {
            write(
                &repo,
                &format!("crates/tasty-plugin-{p}/Cargo.toml"),
                &format!(
                    "[package]\nname = \"tasty-plugin-{p}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n{deps}"
                ),
            );
            write(
                &repo,
                &format!("crates/tasty-plugin-{p}/tasty-plugin.toml"),
                &format!("id = \"com.tasty.{p}\"\nversion = \"0.1.0\"\n"),
            );
            write(
                &repo,
                &format!("crates/tasty-plugin-{p}/src/main.rs"),
                "fn main() {}\n",
            );
        }
        let f = Self {
            _tmp: tmp,
            repo,
            vendor,
            cargo_home,
        };
        f.stock("ext", "1.0.0");
        f.stock("devx", "1.0.0");
        f.cargo(&["generate-lockfile", "--offline"]);
        commit_all(&f.repo, "seed");
        f
    }

    /// Makes one more version of a crate available, as a new crates.io release would.
    fn stock(&self, name: &str, v: &str) {
        let dir = self.vendor.join(format!("{name}-{v}"));
        write(
            &dir,
            "Cargo.toml",
            &format!("[package]\nname = \"{name}\"\nversion = \"{v}\"\nedition = \"2021\"\n"),
        );
        write(&dir, "src/lib.rs", "pub fn f() {}\n");
        write(
            &dir,
            ".cargo-checksum.json",
            "{\"files\":{},\"package\":null}\n",
        );
    }

    fn cargo(&self, args: &[&str]) {
        let out = git_env::command(real_cargo())
            .args(args)
            .current_dir(&self.repo)
            .env("CARGO_HOME", &self.cargo_home)
            .output()
            .expect("run cargo");
        assert!(
            out.status.success(),
            "cargo {args:?} failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// `cargo update -p <name>` after `v` becomes available. (--precise is not used: with
    /// --offline it picks the newest available version anyway.)
    fn update(&self, name: &str, v: &str) {
        self.stock(name, v);
        self.cargo(&["update", "--offline", "-p", name]);
        let lock = fs::read_to_string(self.repo.join("Cargo.lock")).expect("read lock");
        assert!(
            lock.contains(&format!("name = \"{name}\"\nversion = \"{v}\"\n")),
            "{name} is not at {v}:\n{lock}"
        );
    }

    fn bump(&self, plugin: &str, v: &str) {
        for rel in [
            format!("crates/tasty-plugin-{plugin}/Cargo.toml"),
            format!("crates/tasty-plugin-{plugin}/tasty-plugin.toml"),
        ] {
            let body = fs::read_to_string(self.repo.join(&rel)).expect("read");
            write(
                &self.repo,
                &rel,
                &body.replacen("version = \"0.1.0\"", &format!("version = \"{v}\""), 1),
            );
        }
        self.cargo(&["metadata", "--offline", "--format-version", "1"]);
    }

    fn check(&self, args: &[&str]) -> (i32, String) {
        let mut cmd = gate_command(&script(), &self.repo);
        cmd.env("CARGO_HOME", &self.cargo_home);
        run(cmd, args)
    }
}

/// Case 10: An external crate update in Cargo.lock flags the plugins whose normal/build
/// closure holds it, and names the crate, both versions and the plugins.
#[test]
fn an_external_lock_update_flags_the_plugins_that_link_the_crate() {
    let f = ExtFixture::new();
    f.update("ext", "1.0.1");
    commit_all(&f.repo, "update ext");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    for p in ["alpha", "beta"] {
        assert!(
            text.contains(&format!("crates/tasty-plugin-{p}: shipped content changed")),
            "{text}"
        );
    }
    assert!(!text.contains("crates/tasty-plugin-gamma:"), "{text}");
    assert!(text.contains("ext 1.0.0 → 1.0.1 (Cargo.lock)"), "{text}");
    assert!(
        text.contains("plugins: crates/tasty-plugin-alpha crates/tasty-plugin-beta"),
        "{text}"
    );
}

/// A dev-only crate is not in the normal/build closure, so its update needs no bump.
#[test]
fn a_dev_only_lock_update_needs_no_bump() {
    let f = ExtFixture::new();
    f.update("devx", "1.0.1");
    commit_all(&f.repo, "update devx");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("nothing to judge"), "{text}");
}

/// Releases the current commit of `repo` (origin/main points at it); work goes on in branch
/// `work`.
fn release_at(repo: &Path) {
    run_git(repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    run_git(repo, &["checkout", "--quiet", "-b", "work"]);
}

/// Lock updates that go out in one release need one bump: a plugin already raised above
/// its version at the tip of origin/main passes a second update, and a plugin still at its
/// released version does not.
#[test]
fn a_second_lock_update_after_a_bump_since_the_release_passes() {
    let f = ExtFixture::new();
    release_at(&f.repo);
    f.update("ext", "1.0.1");
    f.bump("alpha", "0.1.1");
    commit_all(&f.repo, "update ext and bump alpha");
    f.update("ext", "1.0.2");
    commit_all(&f.repo, "update ext again");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "beta was not bumped since the release:\n{text}");
    assert!(!text.contains("crates/tasty-plugin-alpha:"), "{text}");
    assert!(
        text.contains("crates/tasty-plugin-beta: shipped content changed"),
        "{text}"
    );
    assert!(text.contains("ext 1.0.1 → 1.0.2 (Cargo.lock)"), "{text}");
    assert!(
        text.contains(
            "crates/tasty-plugin-alpha is already at 0.1.1, above 0.1.0 at origin/main ("
        ),
        "{text}"
    );
}

/// The baseline is the tip of origin/main. A local main left at an older release would let
/// a version that is already published pass as a new bump.
#[test]
fn the_release_baseline_is_origin_main_not_an_old_local_main() {
    let f = ExtFixture::new();
    let old = git_out(&f.repo, &["rev-parse", "HEAD"]);
    f.update("ext", "1.0.1");
    f.bump("alpha", "0.1.1");
    commit_all(&f.repo, "update ext and bump alpha");
    // Release that commit on origin/main; the local main stays at the older release.
    release_at(&f.repo);
    run_git(&f.repo, &["branch", "--force", "main", &old]);
    f.update("ext", "1.0.2");
    commit_all(&f.repo, "update ext after the release");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("crates/tasty-plugin-alpha: shipped content changed"),
        "0.1.1 is already published on origin/main:\n{text}"
    );
    assert!(!text.contains("above 0.1.0"), "{text}");
}

/// Tags do not matter: with origin/main at a new release whose tag the clone never fetched,
/// and only an older tag present, the published version is still the baseline.
#[test]
fn a_release_whose_tag_was_not_fetched_is_still_the_baseline() {
    let f = ExtFixture::new();
    run_git(&f.repo, &["tag", "v0.1.0"]);
    f.update("ext", "1.0.1");
    f.bump("alpha", "0.1.1");
    commit_all(&f.repo, "update ext and bump alpha");
    // Released on origin/main, but its tag (say v0.2.0) is missing here.
    release_at(&f.repo);
    f.update("ext", "1.0.2");
    commit_all(&f.repo, "update ext after the release");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("crates/tasty-plugin-alpha: shipped content changed"),
        "0.1.1 is already published on origin/main:\n{text}"
    );
    assert!(!text.contains("at v0.1.0"), "{text}");
}

/// Without origin/main or main the second update still asks every linked plugin for a bump.
#[test]
fn without_a_release_branch_every_lock_update_needs_a_bump() {
    let f = ExtFixture::new();
    run_git(&f.repo, &["checkout", "--quiet", "-b", "work"]);
    run_git(&f.repo, &["branch", "--delete", "--force", "main"]);
    f.update("ext", "1.0.1");
    f.bump("alpha", "0.1.1");
    commit_all(&f.repo, "update ext and bump alpha");
    f.update("ext", "1.0.2");
    commit_all(&f.repo, "update ext again");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("crates/tasty-plugin-alpha: shipped content changed"),
        "{text}"
    );
}

/// A workspace dependency that only a crate outside every plugin uses passes, even when its
/// package sits near the start of a Cargo.lock bigger than a pipe buffer.
#[test]
fn an_entry_used_only_outside_the_plugins_passes_in_a_large_lock() {
    let f = ExtFixture::new();
    f.stock("aaa-early", "1.0.0");
    let mut deps = String::from("[dependencies]\naaa-early.workspace = true\n");
    for i in 0..700 {
        let name = format!("pad-{i:03}");
        f.stock(&name, "1.0.0");
        deps.push_str(&format!("{name} = \"1\"\n"));
    }
    write(
        &f.repo,
        "crates/helper/Cargo.toml",
        &format!("[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n{deps}"),
    );
    write(&f.repo, "crates/helper/src/lib.rs", "");
    let toml = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
    write(
        &f.repo,
        "Cargo.toml",
        &toml.replacen(
            "[workspace.dependencies]\n",
            "[workspace.dependencies]\naaa-early = \"1\"\n",
            1,
        ),
    );
    f.cargo(&["metadata", "--offline", "--format-version", "1"]);
    commit_all(&f.repo, "add a helper crate");
    let lock = fs::read_to_string(f.repo.join("Cargo.lock")).expect("read lock");
    assert!(
        lock.len() > 64 * 1024,
        "the lock is only {} bytes",
        lock.len()
    );
    let first = lock
        .find("name = \"aaa-early\"")
        .expect("aaa-early is locked");
    assert!(first < 4096, "aaa-early is at byte {first}");

    let toml = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
    write(
        &f.repo,
        "Cargo.toml",
        &toml.replacen(
            "aaa-early = \"1\"",
            "aaa-early = { version = \"1\", default-features = false }",
            1,
        ),
    );
    f.cargo(&["metadata", "--offline", "--format-version", "1"]);
    commit_all(&f.repo, "turn off the default features of aaa-early");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("nothing to judge"), "{text}");
}

/// The plugins ship for several platforms, so a crate that only Windows links is in the
/// closure on any host: its lock update needs a bump of the plugin that links it.
#[test]
fn a_lock_update_of_a_platform_only_crate_flags_its_plugin() {
    let f = ExtFixture::new();
    f.stock("winx", "1.0.0");
    write(
        &f.repo,
        "crates/tasty-plugin-gamma/Cargo.toml",
        "[package]\nname = \"tasty-plugin-gamma\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
         [target.'cfg(windows)'.dependencies]\nwinx = \"1\"\n",
    );
    f.cargo(&["metadata", "--offline", "--format-version", "1"]);
    f.bump("gamma", "0.1.1");
    commit_all(&f.repo, "gamma links winx on Windows");
    f.update("winx", "1.0.1");
    commit_all(&f.repo, "update winx");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("crates/tasty-plugin-gamma: shipped content changed"),
        "{text}"
    );
    assert!(text.contains("winx 1.0.0 → 1.0.1 (Cargo.lock)"), "{text}");
    assert!(!text.contains("crates/tasty-plugin-alpha:"), "{text}");
}

// ── Archive inputs outside the crates ────────────────────────────────────────
// alpha and beta have archives (tasty-plugin.toml); lib has none. The repository has the
// notice set, .gitattributes, small packaging files with the markers that the list looks
// for, and a copy of this repository's scripts/lib/archive-inputs.txt: the gate reads the
// list from the trees it judges.

const ARCHIVE_LIST: &str = "scripts/lib/archive-inputs.txt";

fn archive_list() -> String {
    fs::read_to_string(support::repo_file(ARCHIVE_LIST)).expect("read the archive input list")
}

const FIXTURE_CHECK_SH: &str = r#"#!/usr/bin/env bash
# The check entry point.
#
#   scripts/check.sh build   build the plugin crates
set -euo pipefail

PLUGINS=(
  tasty-plugin-alpha
  tasty-plugin-beta
  tasty-plugin-lib
)
LIBS=(
  tasty-plugin-lib
)

run() {
  echo "+ $*" >&2
  "$@"
}

cmd_fmt() { run cargo fmt --all --check; }
cmd_test() {
  local a
  for a in "$@"; do
    echo "$a"
  done
  run cargo test "$@"
}

cmd_list_bins() {
  echo tasty-plugin-alpha
  echo tasty-plugin-beta
}

cmd_build() {
  run cargo build --locked "$@"
}

cmd_audit() { run cargo audit; }

sub="${1:-all}"
case "$sub" in
  all)
    cmd_fmt
    cmd_test
    cmd_build "$@"
    ;;
  fmt) cmd_fmt ;;
  test) cmd_test "$@" ;;
  build) cmd_build "$@" ;;
  list-bins) cmd_list_bins ;;
  audit) cmd_audit ;;
  -h | --help | help)
    sed -n '2,4p' "$0" | sed 's/^# \{0,1\}//'
    ;;
  *)
    echo "unknown subcommand: $sub" >&2
    exit 2
    ;;
esac
"#;

const FIXTURE_PACKAGE_SH: &str = r#"#!/usr/bin/env bash
# Packs the plugins.

# Copies the files.
stage() {
  cp "$exe" "$dest/"
  grep -v '^#' "$list" > "$dest/list"
}
"#;

const FIXTURE_RELEASE_YML: &str = r#"name: Release

env:
  CARGO_TERM_COLOR: always

defaults:
  run:
    shell: bash

jobs:
  create-release:
    runs-on: x
    steps:
      - run: echo create
  package:
    runs-on: x
    steps:
      - run: bash scripts/package-plugin.sh stage --all --profile dist
  publish:
    runs-on: x
    steps:
      - run: echo publish
"#;

struct ArchiveFixture {
    _tmp: tempfile::TempDir,
    repo: std::path::PathBuf,
}

impl ArchiveFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("temp dir");
        let repo = tmp.path().to_path_buf();
        init_repo(&repo);
        run_git(&repo, &["checkout", "--quiet", "-b", "main"]);
        let files: Vec<(String, String)> =
            vec![
            (
                "Cargo.toml".into(),
                "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n".into(),
            ),
            ("LICENSE".into(), "MIT License\n".into()),
            (ARCHIVE_LIST.into(), archive_list()),
            (
                "THIRD_PARTY_LICENSES.md".into(),
                "# Third-party licenses\n".into(),
            ),
            ("LICENSES/a.txt".into(), "license a\n".into()),
            (".gitattributes".into(), "* text=auto eol=lf\n".into()),
            ("scripts/check.sh".into(), FIXTURE_CHECK_SH.into()),
            ("scripts/package-plugin.sh".into(), FIXTURE_PACKAGE_SH.into()),
            (
                "scripts/lib/notice-set.sh".into(),
                "# The notice set.\nNOTICE_ASSET=\"assets/NOTICE.md\"\n".into(),
            ),
            (
                "scripts/lib/plugin-build.sh".into(),
                "# Build helpers.\nto_unix_path() { printf '%s\\n' \"$1\"; }\n".into(),
            ),
            (
                ".github/workflows/release.yml".into(),
                FIXTURE_RELEASE_YML.into(),
            ),
            (
                "crates/tasty-plugin-lib/Cargo.toml".into(),
                "[package]\nname = \"tasty-plugin-lib\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"
                    .into(),
            ),
            (
                "crates/tasty-plugin-lib/src/lib.rs".into(),
                "pub fn f() {}\n".into(),
            ),
            (
                "crates/tasty-plugin-alpha/assets/NOTICE.md".into(),
                "# Notice\n".into(),
            ),
        ];
        for (rel, body) in &files {
            write(&repo, rel, body);
        }
        for p in ["alpha", "beta"] {
            let dir = format!("crates/tasty-plugin-{p}");
            write(
                &repo,
                &format!("{dir}/Cargo.toml"),
                &format!(
                    "[package]\nname = \"tasty-plugin-{p}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"
                ),
            );
            write(
                &repo,
                &format!("{dir}/tasty-plugin.toml"),
                &format!("id = \"com.tasty.{p}\"\nversion = \"0.1.0\"\n"),
            );
            write(&repo, &format!("{dir}/src/main.rs"), "fn main() {}\n");
            write(&repo, &format!("{dir}/lang/en.toml"), "hello = \"Hello\"\n");
        }
        commit_all(&repo, "seed");
        Self { _tmp: tmp, repo }
    }

    fn write(&self, rel: &str, body: &str) {
        write(&self.repo, rel, body);
    }

    /// Replaces the one occurrence of `from` in `rel` with `to`.
    fn edit(&self, rel: &str, from: &str, to: &str) {
        let body = fs::read_to_string(self.repo.join(rel)).expect("read");
        assert_eq!(body.matches(from).count(), 1, "{from:?} in {rel}");
        self.write(rel, &body.replacen(from, to, 1));
    }

    fn commit(&self, msg: &str) {
        commit_all(&self.repo, msg);
    }

    fn git(&self, args: &[&str]) {
        run_git(&self.repo, args);
    }

    fn bump(&self, plugin: &str, v: &str) {
        for rel in [
            format!("crates/tasty-plugin-{plugin}/Cargo.toml"),
            format!("crates/tasty-plugin-{plugin}/tasty-plugin.toml"),
        ] {
            self.edit(&rel, "version = \"0.1.0\"", &format!("version = \"{v}\""));
        }
    }

    fn check(&self, args: &[&str]) -> (i32, String) {
        check(&self.repo, args)
    }
}

/// Exit 1 with both archived plugins flagged for `path`, and the library left out.
fn assert_every_archive_flagged((code, text): &(i32, String), path: &str) {
    assert_eq!(*code, 1, "{text}");
    for p in ["alpha", "beta"] {
        assert!(
            text.contains(&format!("crates/tasty-plugin-{p}: shipped content changed")),
            "{text}"
        );
    }
    assert!(!text.contains("tasty-plugin-lib"), "{text}");
    assert!(text.contains(&format!("{path} (archive input)")), "{text}");
}

fn assert_nothing_to_judge((code, text): &(i32, String)) {
    assert_eq!(*code, 0, "{text}");
    assert!(text.contains("nothing to judge"), "{text}");
}

/// Exit 1 with only alpha flagged.
fn assert_only_alpha((code, text): &(i32, String)) {
    assert_eq!(*code, 1, "{text}");
    assert!(
        text.contains("crates/tasty-plugin-alpha: shipped content changed"),
        "{text}"
    );
    assert!(!text.contains("crates/tasty-plugin-beta:"), "{text}");
}

/// Archive case 1.
#[test]
fn a_notice_change_flags_every_archived_plugin() {
    let f = ArchiveFixture::new();
    f.edit(
        "THIRD_PARTY_LICENSES.md",
        "licenses\n",
        "licenses\n\nOne more crate.\n",
    );
    f.commit("add a notice");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "THIRD_PARTY_LICENSES.md");
}

/// Archive case 2.
#[test]
fn a_new_license_text_flags_every_archived_plugin() {
    let f = ArchiveFixture::new();
    f.write("LICENSES/b.txt", "license b\n");
    f.commit("add a license text");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "LICENSES/");
}

/// Archive case 3: the archive keeps the file mode, so a mode change is content.
#[test]
fn a_license_text_mode_change_is_content() {
    let f = ArchiveFixture::new();
    f.git(&["update-index", "--chmod=+x", "LICENSES/a.txt"]);
    f.git(&["commit", "--quiet", "-m", "make a license text executable"]);
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "LICENSES/");
}

/// Archive case 4.
#[test]
fn a_gitattributes_change_flags_every_archived_plugin() {
    let f = ArchiveFixture::new();
    f.edit(".gitattributes", "eol=lf", "eol=crlf");
    f.commit("check out with CRLF");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), ".gitattributes");
}

/// Archive case 5: a script is compared by its text as it is, so a comment or a blank line
/// counts. Whether a line that starts with # is a comment or data of a string, a
/// here-document, or a continued line takes a shell parser to tell.
#[test]
fn a_comment_only_change_in_a_packaging_script_flags_every_archived_plugin() {
    let f = ArchiveFixture::new();
    f.edit(
        "scripts/package-plugin.sh",
        "# Copies the files.\n",
        "\n  # Copies the files into the stage folder.\n\n",
    );
    f.commit("reword a comment");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "scripts/package-plugin.sh");
}

/// Archive case 6: a code line counts, also a change after a # inside a string.
#[test]
fn a_code_change_in_a_packaging_script_flags_every_archived_plugin() {
    let f = ArchiveFixture::new();
    f.edit("scripts/package-plugin.sh", "\"$dest/\"", "\"$dest/bin/\"");
    f.commit("copy into bin");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "scripts/package-plugin.sh");

    f.edit("scripts/package-plugin.sh", "'^#'", "'^#x'");
    f.commit("change the pattern after a #");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "scripts/package-plugin.sh");
}

/// Archive case 7: check.sh is compared whole, comments and blank lines included; like the
/// other archive inputs it needs one bump per release.
#[test]
fn a_check_sh_comment_or_blank_change_needs_a_bump_once_per_release() {
    let comment = |f: &ArchiveFixture| {
        f.edit(
            "scripts/check.sh",
            "#   scripts/check.sh build   build the plugin crates\n",
            "#   scripts/check.sh build   build the plugin crates\n\
             #   scripts/check.sh audit   audit the dependencies\n",
        );
        f.edit(
            "scripts/check.sh",
            "cmd_audit() { run cargo audit; }\n",
            "cmd_audit() { run cargo audit; }\n\n# Subcommands.\n\n",
        );
        f.commit("comment check.sh");
    };
    let f = ArchiveFixture::new();
    comment(&f);
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "scripts/check.sh");

    let f = ArchiveFixture::new();
    release_at(&f.repo);
    f.bump("alpha", "0.1.1");
    f.bump("beta", "0.1.1");
    f.commit("bump both plugins");
    comment(&f);
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("archive inputs changed (scripts/check.sh)"),
        "{text}"
    );
    assert!(
        text.contains("crates/tasty-plugin-beta is already at 0.1.1, above 0.1.0 at origin/main"),
        "{text}"
    );
}

/// Archive case 8.
#[test]
fn a_check_sh_build_block_change_flags_every_archived_plugin() {
    let f = ArchiveFixture::new();
    f.edit(
        "scripts/check.sh",
        "build --locked",
        "build --locked --verbose",
    );
    f.commit("build verbosely");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "scripts/check.sh");

    f.edit(
        "scripts/check.sh",
        "  tasty-plugin-beta\n  tasty-plugin-lib\n)",
        "  tasty-plugin-lib\n)",
    );
    f.commit("stop building beta");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "scripts/check.sh");
}

/// Archive case 9: another job of the release workflow does not decide the archives.
#[test]
fn a_release_workflow_change_outside_the_package_job_needs_no_bump() {
    let f = ArchiveFixture::new();
    f.edit(
        ".github/workflows/release.yml",
        "echo publish",
        "echo publish twice",
    );
    f.commit("change the publish job");
    assert_nothing_to_judge(&f.check(&HEAD_RANGE));
}

/// Archive case 9, second part.
#[test]
fn a_release_workflow_package_job_change_flags_every_archived_plugin() {
    let f = ArchiveFixture::new();
    f.edit(".github/workflows/release.yml", "stage --all", "stage");
    f.commit("stage only the bundled plugins");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), ".github/workflows/release.yml");
}

/// Archive case 10. check.sh has no regions any more: a renamed function there is a change.
#[test]
fn a_missing_region_marker_is_undecidable() {
    let f = ArchiveFixture::new();
    f.edit(".github/workflows/release.yml", "  package:\n", "  pack:\n");
    f.commit("rename the package job");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains(".github/workflows/release.yml"), "{text}");
    assert!(text.contains("cannot find the line ^  package:"), "{text}");

    let f = ArchiveFixture::new();
    f.edit("scripts/check.sh", "cmd_build() {\n", "build_all() {\n");
    f.commit("rename cmd_build");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "scripts/check.sh");
}

/// Archive case 11: like a lock update, one bump per release covers the archive inputs.
#[test]
fn a_second_notice_change_after_a_bump_since_the_release_passes() {
    let f = ArchiveFixture::new();
    release_at(&f.repo);
    f.bump("alpha", "0.1.1");
    f.commit("bump alpha");
    f.write("LICENSE", "MIT License\n\nCopyright\n");
    f.commit("change the license");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "beta was not bumped since the release:\n{text}");
    assert!(!text.contains("crates/tasty-plugin-alpha:"), "{text}");
    assert!(
        text.contains("crates/tasty-plugin-beta: shipped content changed"),
        "{text}"
    );
    assert!(
        text.contains("crates/tasty-plugin-alpha is already at 0.1.1, above 0.1.0 at origin/main"),
        "{text}"
    );
}

/// Archive case 12.
#[test]
fn without_a_release_branch_a_notice_change_needs_a_bump() {
    let f = ArchiveFixture::new();
    f.git(&["checkout", "--quiet", "-b", "work"]);
    f.git(&["branch", "--delete", "--force", "main"]);
    f.bump("alpha", "0.1.1");
    f.commit("bump alpha");
    f.write("LICENSE", "MIT License\n\nCopyright\n");
    f.commit("change the license");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "LICENSE");
}

/// Archive case 13.
#[test]
fn a_lang_mode_change_is_content() {
    let f = ArchiveFixture::new();
    f.git(&[
        "update-index",
        "--chmod=+x",
        "crates/tasty-plugin-alpha/lang/en.toml",
    ]);
    f.git(&["commit", "--quiet", "-m", "make a lang file executable"]);
    assert_only_alpha(&f.check(&HEAD_RANGE));
}

/// Archive case 14: the index is listed with ls-files.
#[test]
fn staged_mode_judges_archive_inputs_too() {
    let f = ArchiveFixture::new();
    f.edit(
        "THIRD_PARTY_LICENSES.md",
        "licenses\n",
        "licenses\n\nMore.\n",
    );
    f.git(&["add", "-A"]);
    assert_every_archive_flagged(&f.check(&["--staged"]), "THIRD_PARTY_LICENSES.md");
    f.git(&["update-index", "--chmod=+x", "LICENSES/a.txt"]);
    f.git(&["reset", "--quiet", "THIRD_PARTY_LICENSES.md"]);
    assert_every_archive_flagged(&f.check(&["--staged"]), "LICENSES/");

    // Modes come from ls-files -s in the index: a mode alone is a change, and an unchanged
    // mode is not one.
    f.git(&["reset", "--quiet", "--hard"]);
    f.git(&["update-index", "--chmod=+x", "LICENSE"]);
    assert_every_archive_flagged(&f.check(&["--staged"]), "LICENSE");
    f.git(&["reset", "--quiet", "--hard"]);
    f.git(&[
        "update-index",
        "--chmod=+x",
        "crates/tasty-plugin-alpha/tasty-plugin.toml",
    ]);
    assert_only_alpha(&f.check(&["--staged"]));
    f.git(&["reset", "--quiet", "--hard"]);
    f.bump("alpha", "0.1.1");
    f.git(&["add", "-A"]);
    assert_nothing_to_judge(&f.check(&["--staged"]));
}

/// Archive case 15: a move out of LICENSES/ removes a license text, so both paths count.
#[test]
fn moving_a_license_text_out_of_licenses_is_a_notice_change() {
    let f = ArchiveFixture::new();
    fs::create_dir_all(f.repo.join("docs")).expect("docs dir");
    f.git(&["mv", "LICENSES/a.txt", "docs/a.txt"]);
    assert_every_archive_flagged(&f.check(&["--staged"]), "LICENSES/");
    f.git(&["commit", "--quiet", "-m", "move a license text"]);
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "LICENSES/");
}

/// Archive case 16: a file that turns into a symbolic link would let its target change
/// unseen, so a link among the blob inputs stops the check.
#[test]
fn a_license_text_that_becomes_a_symlink_is_a_notice_change() {
    let f = ArchiveFixture::new();
    f.write("docs/a.txt", "license a\n");
    f.commit("keep a copy in docs");
    fs::remove_file(f.repo.join("LICENSES/a.txt")).expect("remove");
    std::os::unix::fs::symlink("../docs/a.txt", f.repo.join("LICENSES/a.txt")).expect("link");
    f.commit("link the license text");
    let r = f.check(&HEAD_RANGE);
    assert_undecidable_with(
        &r,
        "the archive input LICENSES/ is or holds a symbolic link",
    );
    assert!(r.1.contains("    LICENSES/a.txt"), "{}", r.1);
}

/// A root notice file that is a symbolic link stops every run, so a later change of its
/// target alone is not missed. The index is read in staged mode.
#[test]
fn a_root_notice_symlink_is_undecidable() {
    let f = ArchiveFixture::new();
    f.write("docs/license.txt", "MIT License\n");
    fs::remove_file(f.repo.join("LICENSE")).expect("remove");
    std::os::unix::fs::symlink("docs/license.txt", f.repo.join("LICENSE")).expect("link");
    f.git(&["add", "-A"]);
    assert_undecidable_with(
        &f.check(&["--staged"]),
        "the archive input LICENSE is or holds a symbolic link",
    );
    f.commit("link LICENSE");
    f.write("docs/license.txt", "MIT License\n\nCopyright\n");
    f.commit("change the link target alone");
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "the archive input LICENSE is or holds",
    );
}

/// Archive case 17: every file in LICENSES/ ships, Markdown too.
#[test]
fn a_markdown_license_text_is_a_notice_change() {
    let f = ArchiveFixture::new();
    f.write("LICENSES/example.md", "# Example\n");
    f.commit("add a Markdown license text");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "LICENSES/");
    f.write("LICENSES/example.md", "# Example\n\nMore.\n");
    f.commit("change it");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "LICENSES/");
}

/// Archive case 18: the archive copies these files as they are, final newline included.
#[test]
fn a_trailing_newline_change_in_lang_is_content() {
    let f = ArchiveFixture::new();
    f.write(
        "crates/tasty-plugin-alpha/lang/en.toml",
        "hello = \"Hello\"",
    );
    f.commit("drop the final newline of a lang file");
    assert_only_alpha(&f.check(&HEAD_RANGE));

    f.write("crates/tasty-plugin-alpha/assets/NOTICE.md", "# Notice");
    f.commit("drop the final newline of the notice");
    assert_only_alpha(&f.check(&HEAD_RANGE));
}

/// Archive case 19: line 1 of a sourced library counts like every other line.
#[test]
fn a_first_line_comment_change_in_a_sourced_lib_flags_every_archived_plugin() {
    let f = ArchiveFixture::new();
    f.edit(
        "scripts/lib/notice-set.sh",
        "# The notice set.",
        "# The notice set of every archive.",
    );
    f.commit("reword the first line");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "scripts/lib/notice-set.sh");

    f.edit(
        "scripts/lib/notice-set.sh",
        "# The notice set of every archive.",
        "#!/usr/bin/env bash",
    );
    f.commit("start with a #! line");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "scripts/lib/notice-set.sh");
}

/// Lines that start with # but are data: inside a multi-line single-quoted awk program,
/// in a here-document, in a multi-line string, and after a continued line. The reviews
/// changed only such a line in a second commit; the text is compared as it is, so that
/// commit counts too.
#[test]
fn a_hash_line_inside_a_string_or_here_document_counts() {
    let cases = [
        (
            "scripts/lib/plugin-build.sh",
            "cargo_executables() {\n  awk '\n    /x/ { print }\n#REVIEW_MARK=1\n  ' \"$1\"\n}\n",
        ),
        (
            "scripts/package-plugin.sh",
            "readme() {\n  cat > \"$dest/README.md\" <<EOF\n#REVIEW_MARK=1\nEOF\n}\n",
        ),
        (
            "scripts/check.sh",
            "REVIEW_NOTE='first\n#REVIEW_MARK=1\nlast'\nexport REVIEW_NOTE\n",
        ),
        ("scripts/check.sh", "export REVIEW_A=1 \\\n#REVIEW_MARK=1\n"),
    ];
    for (path, block) in cases {
        let f = ArchiveFixture::new();
        let body = fs::read_to_string(f.repo.join(path)).expect("read");
        f.write(path, &format!("{body}{block}"));
        f.commit("add code with a # line");
        assert_every_archive_flagged(&f.check(&HEAD_RANGE), path);
        f.edit(path, "#REVIEW_MARK=1", "#REVIEW_MARK=2");
        f.commit("change only the # line");
        assert_every_archive_flagged(&f.check(&HEAD_RANGE), path);
    }
}

/// A region is compared by its text as it is: a comment in the package job or in the
/// top-level env counts. A comment outside the regions, in another job or in a script the
/// list does not name, needs nothing.
#[test]
fn comments_inside_a_region_count_and_outside_do_not() {
    for (from, to) in [
        (
            "      - run: bash scripts/package-plugin.sh",
            "      # REVIEW_MARK\n      - run: bash scripts/package-plugin.sh",
        ),
        (
            "  CARGO_TERM_COLOR: always\n",
            "  CARGO_TERM_COLOR: always\n  # REVIEW_MARK\n",
        ),
    ] {
        let f = ArchiveFixture::new();
        f.edit(".github/workflows/release.yml", from, to);
        f.commit("comment a region");
        assert_every_archive_flagged(&f.check(&HEAD_RANGE), ".github/workflows/release.yml");
    }

    let f = ArchiveFixture::new();
    f.edit(
        ".github/workflows/release.yml",
        "      - run: echo publish\n",
        "      # REVIEW_MARK\n      - run: echo publish\n",
    );
    f.write("scripts/other.sh", "# other\ntrue\n");
    f.commit("comment the publish job and add another script");
    assert_nothing_to_judge(&f.check(&HEAD_RANGE));
    f.write("scripts/other.sh", "# other, REVIEW_MARK\n\ntrue\n");
    f.commit("comment the other script");
    assert_nothing_to_judge(&f.check(&HEAD_RANGE));
}

/// Archive case 20: package-plugin.sh also runs list-bins and run().
#[test]
fn a_check_sh_list_bins_or_run_change_flags_every_archived_plugin() {
    let f = ArchiveFixture::new();
    for (what, from, to) in [
        (
            "list-bins body",
            "  echo tasty-plugin-beta\n}",
            "  echo tasty-plugin-beta\n  return 0\n}",
        ),
        ("run()", "  echo \"+ $*\" >&2\n", "  echo \"> $*\" >&2\n"),
        (
            "list-bins branch",
            "  list-bins) cmd_list_bins ;;",
            "  list-bins) cmd_list_bins | sort ;;",
        ),
    ] {
        f.edit("scripts/check.sh", from, to);
        f.commit(what);
        assert_every_archive_flagged(&f.check(&HEAD_RANGE), "scripts/check.sh");
    }
}

/// Archive case 21: the package job inherits the top-level env and defaults.
#[test]
fn a_release_workflow_top_level_env_change_flags_every_archived_plugin() {
    let f = ArchiveFixture::new();
    f.edit(
        ".github/workflows/release.yml",
        "  CARGO_TERM_COLOR: always\n",
        "  CARGO_TERM_COLOR: always\n  RUSTFLAGS: -C debuginfo=1\n",
    );
    f.commit("add RUSTFLAGS");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), ".github/workflows/release.yml");

    f.edit(".github/workflows/release.yml", "shell: bash", "shell: sh");
    f.commit("change the default shell");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), ".github/workflows/release.yml");
}

/// Archive case 22: a die inside the region reader ends the check, not only a subshell. A
/// block that is not closed before the next block opens is not closed, so the reader does not
/// take the closing line of the next function and compare it with the first.
#[test]
fn a_missing_closing_marker_is_undecidable() {
    let f = ArchiveFixture::new();
    f.write(
        "scripts/extra.sh",
        "a() {\n  echo a\n}\n\nb() {\n  echo b\n}\n",
    );
    let list = archive_list();
    f.write(
        ARCHIVE_LIST,
        &format!("{list}region\tscripts/extra.sh\tblock\t^a\\(\\) \\{{$\t^\\}}$\n"),
    );
    f.commit("judge a block of extra.sh");
    f.edit("scripts/extra.sh", "  echo a\n}\n", "  echo a\n");
    f.commit("drop the closing brace of a");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("is not closed by ^\\}$ before line"),
        "{text}"
    );
}

/// A trailing comment on a marker or on the key line of another job does not move a region:
/// the publish job stays outside the package job, and the markers are still found.
#[test]
fn trailing_comments_on_region_markers_are_read() {
    let f = ArchiveFixture::new();
    f.edit(
        ".github/workflows/release.yml",
        "  publish:\n",
        "  publish:  # publication\n",
    );
    f.edit(
        ".github/workflows/release.yml",
        "echo publish",
        "echo publish twice",
    );
    f.commit("comment the publish job and change it");
    assert_nothing_to_judge(&f.check(&HEAD_RANGE));

    for (from, to) in [
        ("env:\n", "env: # shared settings\n"),
        ("  package:\n", "  package:   # builds the archives\n"),
    ] {
        f.edit(".github/workflows/release.yml", from, to);
        f.commit("comment a marker");
        assert_every_archive_flagged(&f.check(&HEAD_RANGE), ".github/workflows/release.yml");
    }
}

/// Comment lines no deeper than the region key and blank lines right before the end of a top
/// or job region belong to what follows, not to the region: the head comment of the next
/// job, a blank line between jobs, and a column 0 comment before the next top-level key need
/// nothing. A deeper comment there, or one that more region text follows, counts.
#[test]
fn comments_and_blank_lines_before_the_end_of_a_region_are_outside_it() {
    let f = ArchiveFixture::new();
    for (from, to, what) in [
        (
            "  publish:\n",
            "  # Publishes the release.\n  publish:\n",
            "add a publish head comment",
        ),
        (
            "  # Publishes the release.\n",
            "  # Publishes the draft release.\n",
            "reword it",
        ),
        (
            "\n  # Publishes",
            "\n\n  # Publishes",
            "add a blank line before it",
        ),
        (
            "jobs:\n",
            "# REVIEW_MARK jobs\njobs:\n",
            "comment before jobs",
        ),
        (
            "defaults:\n",
            "# REVIEW_MARK defaults\n\ndefaults:\n",
            "comment before defaults",
        ),
    ] {
        f.edit(".github/workflows/release.yml", from, to);
        f.commit(what);
        assert_nothing_to_judge(&f.check(&HEAD_RANGE));
    }

    for (from, to) in [
        (
            "  # Publishes",
            "        # REVIEW_MARK in a step\n  # Publishes",
        ),
        ("  # Publishes", "      # REVIEW_MARK\n  # Publishes"),
        (
            "  # Publishes",
            "  # REVIEW_MARK\n      - run: echo more\n  # Publishes",
        ),
        (
            "# REVIEW_MARK defaults\n",
            "  # REVIEW_MARK env\n# REVIEW_MARK defaults\n",
        ),
        (
            "      - run: bash scripts/package-plugin.sh",
            "\n  # REVIEW_MARK\n      - run: bash scripts/package-plugin.sh",
        ),
    ] {
        let g = ArchiveFixture::new();
        g.edit(
            ".github/workflows/release.yml",
            "  publish:\n",
            "  # Publishes the release.\n  publish:\n",
        );
        g.edit(
            ".github/workflows/release.yml",
            "defaults:\n",
            "# REVIEW_MARK defaults\ndefaults:\n",
        );
        g.commit("comment the boundaries");
        g.edit(".github/workflows/release.yml", from, to);
        g.commit("comment inside a region");
        assert_every_archive_flagged(&g.check(&HEAD_RANGE), ".github/workflows/release.yml");
    }
}

/// Archive case 23: a .gitattributes in a crate changes how its shipped files check out.
#[test]
fn a_crate_gitattributes_change_flags_its_plugin() {
    let f = ArchiveFixture::new();
    f.write(
        "crates/tasty-plugin-alpha/lang/.gitattributes",
        "*.toml eol=crlf\n",
    );
    f.commit("check out the lang files of alpha with CRLF");
    assert_only_alpha(&f.check(&HEAD_RANGE));

    f.write("crates/tasty-plugin-alpha/.gitattributes", "* -text\n");
    f.commit("check out alpha as binary");
    assert_only_alpha(&f.check(&HEAD_RANGE));
}

/// Like the commit that added the license check to check.sh: a head comment line, a wider
/// help range, a cmd_licenses function, and its branch.
fn add_the_license_check(f: &ArchiveFixture) {
    f.edit(
        "scripts/check.sh",
        "#   scripts/check.sh build   build the plugin crates\n",
        "#   scripts/check.sh build   build the plugin crates\n\
         #   scripts/check.sh licenses   cargo deny license policy\n",
    );
    f.edit("scripts/check.sh", "'2,4p'", "'2,5p'");
    f.edit(
        "scripts/check.sh",
        "cmd_audit() { run cargo audit; }\n",
        "cmd_audit() { run cargo audit; }\n# Only the license check.\n\
         cmd_licenses() { run cargo deny --locked --workspace check licenses; }\n",
    );
    f.edit(
        "scripts/check.sh",
        "  audit) cmd_audit ;;\n",
        "  audit) cmd_audit ;;\n  licenses) cmd_licenses ;;\n",
    );
    f.commit("add the license check");
}

/// Like the commit that added the hook warning to check.sh, called in a subshell.
fn add_the_hook_warning(f: &ArchiveFixture) {
    f.edit(
        "scripts/check.sh",
        "sub=\"${1:-all}\"\n",
        "# Warns when the hooks do not run.\nwarn_hooks() {\n  local hp\n  \
         hp=$(git config --path --get core.hooksPath 2>/dev/null) || hp=\"\"\n  \
         if [[ -z \"$hp\" ]]; then\n    echo \"warning: no hooks\" >&2\n  fi\n  return 0\n}\n\n\
         sub=\"${1:-all}\"\n\ncase \"$sub\" in\n  # Never stops the run.\n  \
         all | fmt | test | build) ( warn_hooks ) || true ;;\nesac\n",
    );
    f.commit("warn when the hooks do not run");
}

/// check.sh is compared whole: changes like the ones that added the license check and the
/// hook warning need a bump.
#[test]
fn check_sh_changes_like_the_license_and_hook_lanes_need_a_bump() {
    for change in [add_the_license_check, add_the_hook_warning] {
        let f = ArchiveFixture::new();
        change(&f);
        assert_every_archive_flagged(&f.check(&HEAD_RANGE), "scripts/check.sh");
    }
}

/// Like the other archive inputs, check.sh changes need one bump per release: once both
/// plugins are above their versions at origin/main, the two changes pass with notes.
#[test]
fn check_sh_changes_like_the_license_and_hook_lanes_pass_once_bumped_since_the_release() {
    let f = ArchiveFixture::new();
    release_at(&f.repo);
    f.bump("alpha", "0.1.1");
    f.bump("beta", "0.1.1");
    f.commit("bump both plugins");
    for change in [add_the_license_check, add_the_hook_warning] {
        change(&f);
        let (code, text) = f.check(&HEAD_RANGE);
        assert_eq!(code, 0, "{text}");
        assert!(
            text.contains("archive inputs changed (scripts/check.sh)"),
            "{text}"
        );
        for p in ["alpha", "beta"] {
            assert!(
                text.contains(&format!(
                    "crates/tasty-plugin-{p} is already at 0.1.1, above 0.1.0 at origin/main"
                )),
                "{text}"
            );
        }
    }
}

/// Ways the reviews found to change the build through parts of check.sh that an earlier
/// version of the list left out. check.sh is compared whole now, so each is a change.
#[test]
fn review_bypasses_of_left_out_check_sh_parts_flag_every_archived_plugin() {
    let warn = "warn_hooks() {\n  echo \"warning: no hooks\" >&2\n}\n\nsub=\"${1:-all}\"\n\n\
                case \"$sub\" in\n  all | fmt | test | build) ( warn_hooks ) || true ;;\nesac\n";
    // (name, edits committed first, edits of the judged commit)
    type Edits<'a> = Vec<(&'a str, &'a str)>;
    let cases: [(&str, Edits, Edits); 7] = [
        (
            "N1 one-line help branch before build",
            vec![],
            vec![(
                "  build) cmd_build \"$@\" ;;\n",
                "  -h | --help | help) ;; build) export RUSTFLAGS=\"-C opt-level=0\"; \
                 cmd_build \"$@\" ;;\n  build) cmd_build \"$@\" ;;\n",
            )],
        ),
        (
            "N2 indented closing brace, then a group",
            vec![],
            vec![(
                "cmd_audit() { run cargo audit; }\n",
                "cmd_audit() {\n  run cargo audit --file Cargo.lock\n  }\n  \
                 { export RUSTFLAGS=\"-C opt-level=0\"\n}\n",
            )],
        ),
        (
            "N3 the hook warning writes the cargo config",
            vec![("sub=\"${1:-all}\"\n", warn)],
            vec![(
                "  echo \"warning: no hooks\" >&2\n",
                "  printf \"[build]\\nrustflags = [\\\"-Copt-level=0\\\"]\\n\" >> .cargo/config.toml\n  \
                 echo \"warning: no hooks\" >&2\n",
            )],
        ),
        (
            "N5 a compared function calls cmd_audit, then cmd_audit changes",
            vec![(
                "  run cargo build --locked \"$@\"\n",
                "  cmd_audit\n  run cargo build --locked \"$@\"\n",
            )],
            vec![(
                "cmd_audit() { run cargo audit; }\n",
                "cmd_audit() { export RUSTFLAGS=\"-C opt-level=0\"; }\n",
            )],
        ),
        (
            "R1 cmd_fmt closed by an indented brace",
            vec![],
            vec![(
                "cmd_fmt() { run cargo fmt --all --check; }\n",
                "cmd_fmt() {\n  run cargo fmt --all --check\n  }\n\
                 export RUSTFLAGS=\"-C opt-level=0\"\nfunction review_dummy {\n  :\n}\n",
            )],
        ),
        (
            "R2 one-line help branch in its own case",
            vec![],
            vec![(
                "sub=\"${1:-all}\"\n",
                "sub=\"${1:-all}\"\ncase \"$sub\" in\n  -h | --help | help) : ;; \
                 build) export RUSTFLAGS=\"-C opt-level=0\" ;;\nesac\n",
            )],
        ),
        (
            "R3 the hook warning writes LICENSE",
            vec![("sub=\"${1:-all}\"\n", warn)],
            vec![(
                "  echo \"warning: no hooks\" >&2\n",
                "  printf \"changed notice\\n\" >> LICENSE\n  echo \"warning: no hooks\" >&2\n",
            )],
        ),
    ];
    for (name, first, judged) in cases {
        let f = ArchiveFixture::new();
        if !first.is_empty() {
            for (from, to) in first {
                f.edit("scripts/check.sh", from, to);
            }
            f.commit("set up");
        }
        for (from, to) in judged {
            f.edit("scripts/check.sh", from, to);
        }
        f.commit(name);
        let r = f.check(&HEAD_RANGE);
        assert!(
            r.1.contains("scripts/check.sh (archive input)"),
            "{name}: {}",
            r.1
        );
        assert_every_archive_flagged(&r, "scripts/check.sh");
    }
}

/// What runs for check.sh build outside the named functions counts: top-level statements and
/// a change of an array outside its declaration.
#[test]
fn a_top_level_check_sh_change_flags_every_archived_plugin() {
    for (what, from, to) in [
        (
            "export RUSTFLAGS",
            "set -euo pipefail\n",
            "set -euo pipefail\nexport RUSTFLAGS=\"-C debuginfo=2\"\n",
        ),
        (
            "PLUGINS+=",
            "run() {\n",
            "PLUGINS+=(tasty-plugin-extra)\nrun() {\n",
        ),
    ] {
        let f = ArchiveFixture::new();
        f.edit("scripts/check.sh", from, to);
        f.commit(what);
        assert_every_archive_flagged(&f.check(&HEAD_RANGE), "scripts/check.sh");
    }
}

/// A sourced file must be in the list, by a path written out, so its later changes are
/// judged. The check runs on every commit.
#[test]
fn a_source_outside_the_list_is_undecidable() {
    let f = ArchiveFixture::new();
    f.write(
        "scripts/lib/extra.sh",
        "export CARGO_PROFILE_DIST_OPT_LEVEL=0\n",
    );
    f.edit(
        "scripts/lib/notice-set.sh",
        "# The notice set.\n",
        "# The notice set.\n. scripts/lib/extra.sh\n",
    );
    f.commit("source a helper");
    let r = f.check(&HEAD_RANGE);
    assert_undecidable_with(
        &r,
        "scripts/lib/notice-set.sh line 2 sources scripts/lib/extra.sh",
    );
    assert!(r.1.contains("does not list"), "{}", r.1);
    f.write(
        "scripts/lib/extra.sh",
        "export CARGO_PROFILE_DIST_OPT_LEVEL=1\n",
    );
    f.commit("change the helper alone");
    assert_undecidable_with(&f.check(&HEAD_RANGE), "sources scripts/lib/extra.sh");

    let f = ArchiveFixture::new();
    f.edit(
        "scripts/package-plugin.sh",
        "stage() {\n",
        "if true; then source \"$(dirname \"$0\")/lib/x.sh\"; fi\nstage() {\n",
    );
    f.commit("source by a computed path");
    assert_undecidable_with(&f.check(&HEAD_RANGE), "whose path is not written out");

    // A listed file may be sourced; the change itself is judged as usual.
    let f = ArchiveFixture::new();
    f.edit(
        "scripts/package-plugin.sh",
        "stage() {\n",
        ". ./scripts/lib/notice-set.sh\nstage() {\n",
    );
    f.commit("source the notice set");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "scripts/package-plugin.sh");
}

/// A source in any command position is checked: after if, builtin, command, and !, too.
/// Quoted text and comments are not commands, so a file that only mentions a source in them
/// needs nothing.
#[test]
fn sources_in_every_command_position_are_checked_and_quoted_text_is_not() {
    for line in [
        "if . scripts/lib/extra.sh; then :; fi",
        "builtin source scripts/lib/extra.sh",
        "command . scripts/lib/extra.sh",
        "! . scripts/lib/extra.sh",
        "while . \"scripts/lib/extra.sh\"; do break; done",
        "A=1 . scripts/lib/extra.sh",
    ] {
        let f = ArchiveFixture::new();
        f.write(
            "scripts/lib/extra.sh",
            "export CARGO_PROFILE_DIST_OPT_LEVEL=0\n",
        );
        f.edit(
            "scripts/check.sh",
            "set -euo pipefail\n",
            &format!("set -euo pipefail\n{line}\n"),
        );
        f.commit(line);
        let r = f.check(&HEAD_RANGE);
        assert_undecidable_with(&r, "scripts/check.sh line 6 sources scripts/lib/extra.sh");
    }

    // extra.sh is a region file: the whole file is checked for sources, but only its block
    // is compared, and the lines below are outside it.
    let f = ArchiveFixture::new();
    f.write("scripts/extra.sh", "a() {\n  echo a\n}\n");
    let list = archive_list();
    f.write(
        ARCHIVE_LIST,
        &format!("{list}region\tscripts/extra.sh\tblock\t^a\\(\\) \\{{$\t^\\}}$\n"),
    );
    f.commit("judge a block of extra.sh");
    f.write(
        "scripts/extra.sh",
        "a() {\n  echo a\n}\n: # example; . scripts/review.sh\n\
         review_note=\"text; . scripts/review.sh\"\necho '. scripts/review.sh'\n\
         echo 'a; . scripts/review.sh'\necho \"${PATH%;. scripts/review.sh}\"\n\
         echo ${HOME%;. scripts/review.sh}\necho a &> /dev/null . scripts/review.sh\n",
    );
    f.commit("mention a source in a comment and in strings");
    assert_nothing_to_judge(&f.check(&HEAD_RANGE));
}

/// Sources behind a redirection, behind the options of time, command, exec, and builtin,
/// after coproc, and with the target on a continued line are found. A command word with a
/// backslash or with $'...' or $"..." quoting is not read: it stops the check.
#[test]
fn sources_behind_redirections_options_and_odd_quoting_are_caught() {
    let found = "sources scripts/lib/extra.sh";
    let odd = "has a command word written with a backslash or with $'...' or $\"...\" quoting";
    for (line, what) in [
        ("command -- source scripts/lib/extra.sh", found),
        ("> /dev/null source scripts/lib/extra.sh", found),
        (
            ": < /dev/null; > /dev/null source scripts/lib/extra.sh",
            found,
        ),
        ("</dev/null source scripts/lib/extra.sh", found),
        ("2>/dev/null . scripts/lib/extra.sh", found),
        ("2>&1 . scripts/lib/extra.sh", found),
        ("&>/dev/null . scripts/lib/extra.sh", found),
        ("time -p . scripts/lib/extra.sh", found),
        ("command -p . scripts/lib/extra.sh", found),
        ("coproc . scripts/lib/extra.sh", found),
        (". \\\n  scripts/lib/extra.sh", found),
        ("sou\\rce scripts/lib/extra.sh", odd),
        ("\\. scripts/lib/extra.sh", odd),
        ("$'.' scripts/lib/extra.sh", odd),
        ("$\"source\" scripts/lib/extra.sh", odd),
    ] {
        let f = ArchiveFixture::new();
        f.write("scripts/lib/extra.sh", "export REVIEW_MARK=1\n");
        f.edit(
            "scripts/check.sh",
            "set -euo pipefail\n",
            &format!("set -euo pipefail\n{line}\n"),
        );
        f.commit(line);
        let r = f.check(&HEAD_RANGE);
        assert_undecidable_with(&r, what);
        assert!(r.1.contains("scripts/check.sh line "), "{line}: {}", r.1);
    }
}

/// Braces inside a word, the words after a substitution, case patterns, and here-document
/// bodies are no command positions, so ordinary code there is only a change of check.sh.
/// The substitutions in the body of a here-document with an unquoted end word are read. A
/// source in a brace group, a substitution (also on a later line of it, and inside ${ }),
/// after a case pattern, after the end of a here-document, and after an indexed or +=
/// assignment is still found, and a here-document without its end word stops the check.
#[test]
fn heredocs_substitutions_and_case_patterns_are_read_like_bash() {
    for code in [
        "find target -name '*.tmp' -exec rm -f {} \\;",
        "echo $(pwd) a\\ b",
        "echo `pwd` a\\ b",
        "case \"$x\" in a) : ;; *\\\\*) : ;; esac",
        "cat << 'EOF'\n. REVIEW_MARK\nEOF",
        "cat <<'EOF'\nsource REVIEW_MARK\nEOF",
        "cat <<-EOF\n\tsource REVIEW_MARK\n\tEOF",
        "cat <<EOF\n\\\\server\\share\nEOF",
        "cat <<A <<\"B\"\n. REVIEW_MARK\nA\n$'.' REVIEW_MARK\nB",
        "cat <<<\"$x\"",
        "x=$((1 << 2))",
        "x=$((1<<2))",
        "(( x = 1 << 2 ))",
        "(( x <<= 1 ))",
        "for (( i = 0; i < 3; i++ )); do :; done",
        "cat<<'EOF'\nsource REVIEW_MARK\nEOF",
        "cat<<-EOF\n\tsource REVIEW_MARK\n\tEOF",
        "cmd>f<<EOF\nsource REVIEW_MARK\nEOF",
        "echo ${#x} ${x%%*/} ${x:-a b}",
        "echo ${x:-; . REVIEW_MARK}",
        "x=$(( (1 + (2)) << 3 ))",
        "y=$(\n  cd scripts\n  pwd\n)",
        "artifacts=$(\n  scripts/check.sh build --message-format=json |\n    cat\n)",
        "x=$((\n  1 << 2\n))",
        "cat <<'EOF'\n$(. REVIEW_MARK)\nsource REVIEW_MARK\nEOF",
        "cat <<\"EOF\"\n$(. REVIEW_MARK)\nEOF",
        "cat <<\\EOF\n$(. REVIEW_MARK)\nEOF",
        "cat << 'EOF'\n$(. REVIEW_MARK)\nEOF",
        "cat << \"EOF\"\n$(. REVIEW_MARK)\nEOF",
        "cat << \\EOF\n$(. REVIEW_MARK)\nEOF",
        "cat <<EOF\nsource REVIEW_MARK\nDon't panic\n\\$(. REVIEW_MARK)\n$(( 1 << 2 ))\n$(date)\nEOF",
    ] {
        let f = ArchiveFixture::new();
        f.edit(
            "scripts/check.sh",
            "set -euo pipefail\n",
            &format!("set -euo pipefail\n{code}\n"),
        );
        f.commit(code);
        assert_every_archive_flagged(&f.check(&HEAD_RANGE), "scripts/check.sh");
    }

    let found = "sources scripts/lib/extra.sh";
    for code in [
        "{ . scripts/lib/extra.sh; }",
        "y=$( . scripts/lib/extra.sh )",
        "y=`. scripts/lib/extra.sh`",
        "case \"$x\" in *\\\\*) . scripts/lib/extra.sh ;; esac",
        "case \"$x\" in\n  a) : ;;\n  (b) . scripts/lib/extra.sh ;;\nesac",
        "case \"$x\" in a) : ;; esac\n. scripts/lib/extra.sh",
        "cat <<EOF\ntext\nEOF\n. scripts/lib/extra.sh",
        "B+=x . scripts/lib/extra.sh",
        "a[0]=1 . scripts/lib/extra.sh",
        "x=$((1 << 2))\n. scripts/lib/extra.sh",
        "(( x <<= 1 ))\n. scripts/lib/extra.sh",
        "y=$(( $(. scripts/lib/extra.sh) ))",
        "cat<<EOF\nDon't forget\nEOF\n. scripts/lib/extra.sh",
        "y=${y:-$(. scripts/lib/extra.sh)}",
        "y=${y:-`. scripts/lib/extra.sh`}",
        "y=$(\n  foo bar\n  . scripts/lib/extra.sh\n)",
        "y=`\n  foo bar\n  . scripts/lib/extra.sh\n`",
        "cat <(\n  foo bar\n  . scripts/lib/extra.sh\n)",
        "y=$( (\n  a\n  . scripts/lib/extra.sh\n) )",
        "RUSTFLAGS=$(cat <<EOF\n$(. scripts/lib/extra.sh; printf '%s' ' -Cdebuginfo=0')\nEOF\n)",
        "cat <<EOF\n`. scripts/lib/extra.sh`\nEOF",
        "cat <<EOF\n${x:-$(. scripts/lib/extra.sh)}\nEOF",
        "cat <<-EOF\n\t$(. scripts/lib/extra.sh)\n\tEOF",
    ] {
        let f = ArchiveFixture::new();
        f.write("scripts/lib/extra.sh", "export REVIEW_MARK=1\n");
        f.edit(
            "scripts/check.sh",
            "set -euo pipefail\n",
            &format!("set -euo pipefail\n{code}\n"),
        );
        f.commit(code);
        assert_undecidable_with(&f.check(&HEAD_RANGE), found);
    }

    let f = ArchiveFixture::new();
    f.edit(
        "scripts/check.sh",
        "set -euo pipefail\n",
        "set -euo pipefail\ncat <<EOF\ntext\n",
    );
    f.commit("open a here-document");
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "has a here-document whose end word EOF is not found",
    );

    // A quote that is still open at the end of the file stops the check too.
    let f = ArchiveFixture::new();
    f.write(
        "scripts/check.sh",
        &format!("{FIXTURE_CHECK_SH}echo 'REVIEW_MARK\n"),
    );
    f.commit("open a quote");
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "opens a quote (') that is not closed by the end of the file",
    );

    // So does a substitution or arithmetic that is still open there, which would hide the
    // commands after it.
    for (tail, what) in [
        (
            "x=$((cd a; . REVIEW_MARK) 2>&1)\n. REVIEW_MARK\n",
            "opens (( that is not closed by the end of the file",
        ),
        (
            "y=$(\n  echo REVIEW_MARK\n",
            "opens ( that is not closed by the end of the file",
        ),
        (
            "y=${REVIEW_MARK\n",
            "opens ${ that is not closed by the end of the file",
        ),
        (
            "y=`echo REVIEW_MARK\n",
            "opens ` that is not closed by the end of the file",
        ),
    ] {
        let f = ArchiveFixture::new();
        f.write("scripts/check.sh", &format!("{FIXTURE_CHECK_SH}{tail}"));
        f.commit("open a substitution");
        let r = f.check(&HEAD_RANGE);
        assert_undecidable_with(&r, what);
        assert!(r.1.contains("scripts/check.sh line "), "{}", r.1);
    }

    // A ${ } with a substitution inside, in a file with no substitution before it, is
    // counted at the top level like any other: the line after it is read as commands.
    let f = ArchiveFixture::new();
    f.write("scripts/lib/extra.sh", "export REVIEW_MARK=1\n");
    f.write(
        "scripts/check.sh",
        &format!("{FIXTURE_CHECK_SH}y=${{y:-$(pwd)}}\n. scripts/lib/extra.sh\n"),
    );
    f.commit("source after a ${ } with a substitution");
    assert_undecidable_with(&f.check(&HEAD_RANGE), "sources scripts/lib/extra.sh");
    let f = ArchiveFixture::new();
    f.write(
        "scripts/check.sh",
        &format!("{FIXTURE_CHECK_SH}y=${{y:-$(pwd)}}\necho REVIEW_MARK\n"),
    );
    f.commit("a ${ } with a substitution");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "scripts/check.sh");

    // A source on a later line of a substitution over several lines is found, and a change
    // of the sourced file alone stays undecidable.
    let f = ArchiveFixture::new();
    f.write(
        "scripts/lib/extra.sh",
        "printf '%s' '--cfg=REVIEW_MARK_1'\n",
    );
    f.edit(
        "scripts/check.sh",
        "set -euo pipefail\n",
        "set -euo pipefail\nRUSTFLAGS=$(printf '%s' '-Cdebuginfo=0 '\n\
         . scripts/lib/extra.sh\n)\nexport RUSTFLAGS\n",
    );
    f.commit("source a helper in a substitution");
    assert_undecidable_with(&f.check(&HEAD_RANGE), "sources scripts/lib/extra.sh");
    f.write(
        "scripts/lib/extra.sh",
        "printf '%s' '--cfg=REVIEW_MARK_2'\n",
    );
    f.commit("change the helper");
    assert_undecidable_with(&f.check(&HEAD_RANGE), "sources scripts/lib/extra.sh");
}

/// The package job may use only actions written as owner/repo@ref or owner/repo/path@ref on
/// the line of their uses: key; anything else could run content the list does not judge.
/// Another job may.
#[test]
fn a_package_job_action_not_written_as_owner_repo_at_ref_is_undecidable() {
    let step = "      - run: bash scripts/package-plugin.sh stage --all --profile dist\n";
    for added in [
        "      - uses: ./.github/actions/pack\n",
        "      - uses: \"./.github/actions/pack\"\n",
        "      - uses:\n          ./.github/actions/review\n",
        "      - uses: >-\n          ./.github/actions/review\n",
        "      - uses: |\n          actions/cache@v4\n",
        "      - uses: docker://alpine:3.20\n",
        "      - name: x\n        uses: ../other/action@v1\n",
        "      - \"uses\": ./.github/actions/x\n",
        "      - 'uses': ./.github/actions/x\n",
    ] {
        let f = ArchiveFixture::new();
        f.edit(
            ".github/workflows/release.yml",
            step,
            &format!("{step}{added}"),
        );
        f.commit("use another action");
        assert_undecidable_with(
            &f.check(&HEAD_RANGE),
            "has a uses: value that is not owner/repo@ref or owner/repo/path@ref",
        );
    }

    // The forms of the package job today, and a sub-path action, pass the check; the change
    // of the job itself is judged as usual.
    let f = ArchiveFixture::new();
    f.edit(
        ".github/workflows/release.yml",
        step,
        &format!(
            "      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1\n\
             {step}      - uses: 'actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9'\n\
             \x20       with:\n          name: x\n\
             \x20     - name: y\n        uses: \"github/codeql-action/upload-sarif@v3\"  # sub-path\n"
        ),
    );
    f.commit("check out, upload, and report");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), ".github/workflows/release.yml");

    let f = ArchiveFixture::new();
    f.edit(
        ".github/workflows/release.yml",
        "      - run: echo publish\n",
        "      - run: echo publish\n      - uses: './.github/actions/notify'\n",
    );
    f.commit("notify with a local action");
    assert_nothing_to_judge(&f.check(&HEAD_RANGE));
}

/// YAML forms that could spell a uses: key another way stop the check in the package job:
/// an explicit key, a double-quoted key with an escape, an anchor, an alias, and a merge key.
/// The body of a block scalar is data: a uses: line, & or * there is not read.
#[test]
fn yaml_forms_that_hide_a_uses_key_in_the_package_job_are_undecidable() {
    let step = "      - run: bash scripts/package-plugin.sh stage --all --profile dist\n";
    for added in [
        "      - ? uses\n        : ./.github/actions/x\n",
        "      - \"u\\x73es\": ./.github/actions/x\n",
        "      - &localstep\n        uses: actions/cache@v4\n",
        "      - *localstep\n",
        "      - <<: *base\n        name: x\n",
        "      - <<: { name: x }\n        run: echo x\n",
        "      - name: x\n        uses: &u actions/cache@v4\n",
        "      - !!str uses: ./.github/actions/x\n",
        "      - <<: m\n        run: echo x\n",
        "      - name: x\n        run: echo a\n          'b\n      - uses: actions/cache@v4\n",
        "      - \"a\n        b\": x\n",
        "      - name: x\n        !!str uses: ./.github/actions/x\n",
        "      - { uses: ./.github/actions/x }\n",
        "      - [a]\n",
        "      - uses: actions/cache@v4\n        with: { path: x }\n",
        "      - uses: actions/cache@v4\n        with:\n          key: [a, { uses: x }]\n",
    ] {
        let f = ArchiveFixture::new();
        f.edit(
            ".github/workflows/release.yml",
            step,
            &format!("{step}{added}"),
        );
        f.commit("add a step");
        assert_undecidable_with(
            &f.check(&HEAD_RANGE),
            "uses a YAML form the gate does not read",
        );
    }

    let f = ArchiveFixture::new();
    f.edit(
        ".github/workflows/release.yml",
        step,
        &format!(
            "{step}      - run: |\n          uses: ./.github/actions/x\n          \
             a && b & c\n          echo *\n\n          ? q\n        shell: bash\n      \
             - name: y\n        run: >-\n          \"u\\x73es\": x\n"
        ),
    );
    f.commit("add run blocks");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), ".github/workflows/release.yml");

    // Text inside a scalar value is not read: JSON, a quoted value with ": *", a glob list,
    // a quoted key-like text, a quoted value over two lines, and a flow sequence of words.
    for added in [
        "      - run: echo \"{\\\"REVIEW_MARK\\\":1}\"\n",
        "      - run: echo '{\"uses\":\"REVIEW_MARK\"}'\n",
        "      - run: 'echo \"REVIEW_MARK: *review\"'\n",
        "      - uses: actions/upload-artifact@v4\n        with:\n          \
         path: ${{ env.PKG_OUT }}/*.sha256,*.txt\n",
        "      - run: printf '%s' \"a\\tb\":x\n",
        "      - run: \"echo a\n          - *x &y: z\"\n",
        "      - uses: actions/cache@v4\n        with:\n          list: [self-hosted, Linux, X64]\n",
    ] {
        let f = ArchiveFixture::new();
        f.edit(
            ".github/workflows/release.yml",
            step,
            &format!("{step}{added}"),
        );
        f.commit("add a step");
        assert_every_archive_flagged(&f.check(&HEAD_RANGE), ".github/workflows/release.yml");
    }

    // After a block scalar the next key is read again.
    let f = ArchiveFixture::new();
    f.edit(
        ".github/workflows/release.yml",
        step,
        &format!("{step}      - run: |\n          echo a\n        uses: ./.github/actions/x\n"),
    );
    f.commit("add a run block and a local action");
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "has a uses: value that is not owner/repo@ref",
    );
}

/// The list is read from both judged trees: a commit that drops an input from the list and
/// changes it at once is still judged, in either mode, and the work tree list does not count.
#[test]
fn dropping_an_input_from_the_list_does_not_hide_its_change() {
    let f = ArchiveFixture::new();
    f.edit(ARCHIVE_LIST, "blob\tLICENSE\n", "");
    f.write("LICENSE", "MIT License\n\nCopyright\n");
    f.git(&["add", "-A"]);
    assert_every_archive_flagged(&f.check(&["--staged"]), "LICENSE");
    f.commit("drop LICENSE from the list and change it");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "LICENSE");

    // Only LICENSE is staged; the list line is dropped in the work tree alone.
    f.git(&["reset", "--quiet", "--hard", "HEAD^"]);
    f.write("LICENSE", "MIT License\n\nCopyright\n");
    f.git(&["add", "LICENSE"]);
    f.edit(ARCHIVE_LIST, "blob\tLICENSE\n", "");
    assert_every_archive_flagged(&f.check(&["--staged"]), "LICENSE");

    // A line added in the work tree alone is not an input of the staged change.
    f.git(&["reset", "--quiet", "--hard"]);
    f.write("NOTES.txt", "notes\n");
    f.commit("add notes");
    f.write("NOTES.txt", "more notes\n");
    f.git(&["add", "NOTES.txt"]);
    f.edit(
        ARCHIVE_LIST,
        "blob\tLICENSE\n",
        "blob\tLICENSE\nblob\tNOTES.txt\n",
    );
    assert_nothing_to_judge(&f.check(&["--staged"]));
}

/// The region lines of a path that differ between the two lists count as a change
/// of that path, also when the file itself did not change.
#[test]
fn a_changed_region_line_counts_as_a_change_of_its_file() {
    let f = ArchiveFixture::new();
    let list = archive_list();
    let line = list
        .lines()
        .find(|l| l.starts_with("region\t.github/workflows/release.yml\tjob\t"))
        .expect("the package job region");
    f.edit(
        ARCHIVE_LIST,
        &format!("{line}\n"),
        &format!("{}\n", line.replace("package", "publish")),
    );
    f.commit("look at another job");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), ".github/workflows/release.yml");
}

/// The list has no way to leave part of a script out: an except line of an earlier format
/// is an unknown kind on the after side. On the before side it is dropped, so a range that
/// starts before the change is still judged.
#[test]
fn an_except_line_in_the_list_is_undecidable() {
    let f = ArchiveFixture::new();
    f.edit(
        ARCHIVE_LIST,
        "script\tscripts/check.sh\n",
        "script\tscripts/check.sh\nexcept\tscripts/check.sh\tfunction\tcmd_audit\n",
    );
    f.commit("leave cmd_audit out");
    assert_undecidable_with(&f.check(&HEAD_RANGE), "unknown kind 'except'");

    f.edit(
        ARCHIVE_LIST,
        "except\tscripts/check.sh\tfunction\tcmd_audit\n",
        "",
    );
    f.edit(
        "scripts/check.sh",
        "run cargo audit;",
        "run cargo audit --deny warnings;",
    );
    f.commit("compare check.sh whole and change cmd_audit");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "scripts/check.sh");
}

/// A side without the list uses the list of the other side; without a list on either side
/// nothing outside the crates is an archive input.
#[test]
fn a_side_without_the_list_uses_the_other_list() {
    let f = ArchiveFixture::new();
    f.git(&["rm", "--quiet", ARCHIVE_LIST]);
    f.commit("before the list existed");
    // The region lines of the new list are on both sides, so they did not change.
    f.write(ARCHIVE_LIST, &archive_list());
    f.edit(
        ".github/workflows/release.yml",
        "echo publish",
        "echo publish twice",
    );
    f.commit("add the list and change the publish job");
    assert_nothing_to_judge(&f.check(&HEAD_RANGE));

    f.git(&["rm", "--quiet", ARCHIVE_LIST]);
    f.commit("remove the list again");
    f.write(ARCHIVE_LIST, &archive_list());
    f.write("LICENSE", "MIT License\n\nCopyright\n");
    f.commit("add the list and change LICENSE");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "LICENSE");

    f.git(&["rm", "--quiet", ARCHIVE_LIST]);
    f.write("LICENSE", "MIT License\n\nCopyright 2\n");
    f.commit("remove the list and change LICENSE");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "LICENSE");

    f.write("LICENSE", "MIT License\n\nCopyright 3\n");
    f.commit("change LICENSE without a list");
    assert_nothing_to_judge(&f.check(&HEAD_RANGE));
}

/// A .gitattributes directly in crates/ belongs to no crate but decides how the files of
/// every crate check out, so it is an archive input like the root one.
#[test]
fn a_gitattributes_directly_in_crates_flags_every_archived_plugin() {
    let f = ArchiveFixture::new();
    f.write("crates/.gitattributes", "*.toml eol=crlf\n");
    f.commit("check out every lang file with CRLF");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "crates/.gitattributes");
    f.git(&["rm", "--quiet", "crates/.gitattributes"]);
    assert_every_archive_flagged(&f.check(&["--staged"]), "crates/.gitattributes");

    // The other files of a crate stay with their crate.
    f.git(&["reset", "--quiet", "--hard"]);
    f.write(
        "crates/tasty-plugin-alpha/lang/de.toml",
        "hello = \"Hallo\"\n",
    );
    f.commit("add a lang file");
    assert_only_alpha(&f.check(&HEAD_RANGE));
}

/// A folder in crates/ without a Cargo.toml on either side belongs to no crate, so a change
/// in it stops the check instead of being dropped. A crate that is added has its Cargo.toml
/// on the after side.
#[test]
fn a_change_in_a_crates_folder_that_is_no_crate_is_undecidable() {
    let f = ArchiveFixture::new();
    f.write("crates/shared/x.txt", "shared\n");
    f.commit("add a shared folder");
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "crates/shared/x.txt is in crates/shared, which has no Cargo.toml on either side",
    );
    f.write("crates/shared/x.txt", "shared 2\n");
    f.commit("change the shared file");
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "crates/shared/x.txt is in crates/shared",
    );
    f.write("crates/shared/x.txt", "shared 3\n");
    f.git(&["add", "-A"]);
    assert_undecidable_with(
        &f.check(&["--staged"]),
        "crates/shared/x.txt is in crates/shared",
    );

    let f = ArchiveFixture::new();
    f.write(
        "crates/tasty-plugin-alpha/lang/de.toml",
        "hello = \"Hallo\"\n",
    );
    f.write(
        "crates/tasty-plugin-gamma/Cargo.toml",
        "[package]\nname = \"tasty-plugin-gamma\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    f.write("crates/tasty-plugin-gamma/src/lib.rs", "pub fn g() {}\n");
    f.commit("add a lang file and a crate");
    assert_only_alpha(&f.check(&HEAD_RANGE));
}

// ── Build settings: profiles, toolchain, cargo config ───────────────────────
// PinFixture's root Cargo.toml has [profile.release] opt-level = 3 and [profile.dist]
// inherits = "release", like this repository.

const SEED_PROFILES: &str =
    "[profile.release]\nopt-level = 3\n\n[profile.dist]\ninherits = \"release\"\n";

impl PinFixture {
    fn write(&self, rel: &str, body: &str) {
        write(&self.repo, rel, body);
    }

    /// Replaces the one occurrence of `from` in the root Cargo.toml with `to`.
    fn edit_root(&self, from: &str, to: &str) {
        let body = fs::read_to_string(self.repo.join("Cargo.toml")).expect("read");
        assert_eq!(body.matches(from).count(), 1, "{from:?} in Cargo.toml");
        self.write("Cargo.toml", &body.replacen(from, to, 1));
    }

    fn git(&self, args: &[&str]) {
        run_git(&self.repo, args);
    }
}

/// Exit 1 with alpha and beta flagged, each for `reason`.
fn assert_every_plugin_flagged((code, text): &(i32, String), reason: &str) {
    assert_eq!(*code, 1, "{text}");
    for p in ["alpha", "beta"] {
        assert!(
            text.contains(&format!("crates/tasty-plugin-{p}: shipped content changed")),
            "{text}"
        );
    }
    assert!(text.matches(reason).count() >= 2, "{reason:?}:\n{text}");
}

fn assert_undecidable_with((code, text): &(i32, String), what: &str) {
    assert_eq!(*code, 2, "{text}");
    assert!(text.contains(what), "{what:?}:\n{text}");
}

/// Build settings case 25: dev is not in the chain of dist, so it passes with a note.
#[test]
fn a_dev_profile_change_passes_with_a_note() {
    let f = PinFixture::new();
    f.edit_root(
        SEED_PROFILES,
        &format!("{SEED_PROFILES}\n[profile.dev]\nopt-level = 1\n"),
    );
    f.commit("add a dev profile");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("note: [profile.dev] changed"), "{text}");
    assert!(text.contains("not in the inheritance chain"), "{text}");
    assert!(text.contains("nothing to judge"), "{text}");
}

/// Build settings case 26: per-package settings and build-override belong to their profile.
#[test]
fn a_profile_package_override_in_the_chain_is_content() {
    let f = PinFixture::new();
    for table in [
        "[profile.release.package.\"*\"]\nopt-level = 2\n",
        "[profile.release.build-override]\nopt-level = 0\n",
    ] {
        let body = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
        f.write("Cargo.toml", &format!("{body}\n{table}"));
        f.commit("add a profile table");
        assert_every_plugin_flagged(
            &f.check(&HEAD_RANGE),
            "Cargo.toml [profile.release] (release profile chain",
        );
    }
}

/// Build settings case 28: aliases and toolchain components do not change the build.
#[test]
fn config_alias_or_toolchain_components_only_pass_with_a_note() {
    let f = PinFixture::new();
    f.write(".cargo/config.toml", "[build]\nincremental = false\n");
    f.write("rust-toolchain.toml", "[toolchain]\nchannel = \"1.96.0\"\n");
    f.commit("add a cargo config and a toolchain file");
    f.write(
        ".cargo/config.toml",
        "[build]\nincremental = false\n\n[alias]\nxt = \"test --workspace\"\n",
    );
    f.write(
        "rust-toolchain.toml",
        "[toolchain]\nchannel = \"1.96.0\"\ncomponents = [\"rustfmt\"]\nprofile = \"minimal\"\n",
    );
    f.commit("add an alias and toolchain components");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("note: .cargo/config.toml changed only in [alias]"),
        "{text}"
    );
    assert!(
        text.contains("note: rust-toolchain.toml changed only in components or profile"),
        "{text}"
    );
}

/// Build settings case 29: a chain that cannot be followed stops the check, with the chain.
#[test]
fn an_undefined_or_cyclic_release_profile_is_undecidable() {
    let cases = [
        (
            "opt-level = 3\n\n[profile.dist]\ninherits = \"release\"\n",
            "opt-level = 2\n",
            "profile dist is not defined (dist)",
        ),
        (
            "inherits = \"release\"",
            "inherits = \"nosuch\"",
            "inherits nosuch, which is not defined (dist → nosuch)",
        ),
        (
            "inherits = \"release\"\n",
            "inherits = \"loop\"\n\n[profile.loop]\ninherits = \"dist\"\n",
            "the profiles inherit in a cycle (dist → loop → dist)",
        ),
    ];
    for (from, to, what) in cases {
        let f = PinFixture::new();
        f.edit_root(from, to);
        f.commit("break the release profile");
        assert_undecidable_with(&f.check(&HEAD_RANGE), what);
    }
}

/// Build settings case 30: one bump per release, as for a lock update.
#[test]
fn a_second_toolchain_change_after_a_bump_since_the_release_passes() {
    let f = PinFixture::new();
    release_at(&f.repo);
    f.bump("alpha", "0.1.1");
    f.commit("bump alpha");
    f.write("rust-toolchain.toml", "[toolchain]\nchannel = \"1.96.0\"\n");
    f.commit("pin the toolchain");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "beta was not bumped since the release:\n{text}");
    assert!(!text.contains("crates/tasty-plugin-alpha:"), "{text}");
    assert!(
        text.contains("crates/tasty-plugin-beta: shipped content changed"),
        "{text}"
    );
    assert!(
        text.contains(
            "rust-toolchain.toml (build settings): crates/tasty-plugin-alpha is already at 0.1.1"
        ),
        "{text}"
    );
}

/// Build settings case 31: the gate, the release workflow, and the packaging script name the
/// same release profile.
#[test]
fn the_release_profile_is_the_same_in_the_gate_the_workflow_and_the_packaging_script() {
    let read = |rel: &str| fs::read_to_string(support::repo_file(rel)).expect("read");
    let gate = read("scripts/check-plugin-version-bump.sh");
    let gate_profiles: Vec<&str> = gate
        .lines()
        .filter_map(|l| l.strip_prefix("RELEASE_PROFILE="))
        .collect();
    assert_eq!(gate_profiles, ["dist"], "RELEASE_PROFILE in the gate");
    let release = read(".github/workflows/release.yml");
    let package_job = release
        .split_once("\n  package:\n")
        .expect("the package job")
        .1
        .split_once("\n  publish:\n")
        .expect("the job after package")
        .0;
    // The profile of every call, without comments, so an old value in a comment does not
    // stand in for the call.
    let profiles: Vec<&str> = package_job
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .map(|l| l.split(" #").next().unwrap_or(l))
        .flat_map(|l| l.split("--profile").skip(1))
        .map(|rest| rest.split_whitespace().next().unwrap_or(""))
        .collect();
    assert!(!profiles.is_empty(), "release.yml names no --profile");
    assert!(
        profiles.iter().all(|p| *p == "dist"),
        "release.yml builds the archives with another profile: {profiles:?}"
    );
    let package = read("scripts/package-plugin.sh");
    assert_eq!(
        package
            .lines()
            .filter(|l| l.starts_with("PROFILE="))
            .collect::<Vec<_>>(),
        ["PROFILE=\"dist\""],
        "the default profile of scripts/package-plugin.sh"
    );
}

/// Build settings case 32: the cargo config wins over the manifest, so a dist defined there
/// moves the chain.
#[test]
fn a_config_profile_redirects_the_chain() {
    let f = PinFixture::new();
    f.write(".cargo/config.toml", "[profile.dist]\ninherits = \"dev\"\n");
    f.commit("build dist from dev");
    f.edit_root(
        SEED_PROFILES,
        &format!("{SEED_PROFILES}\n[profile.dev]\nopt-level = 1\n"),
    );
    f.commit("change the dev profile");
    assert_every_plugin_flagged(
        &f.check(&HEAD_RANGE),
        "Cargo.toml [profile.dev] (release profile chain: dist → dev)",
    );
}

/// Build settings case 33.
#[test]
fn a_dist_defined_only_in_the_cargo_config_is_not_undecidable() {
    let f = PinFixture::new();
    f.edit_root("\n[profile.dist]\ninherits = \"release\"\n", "");
    f.write(
        ".cargo/config.toml",
        "[profile.dist]\ninherits = \"release\"\n",
    );
    f.commit("define dist in the cargo config");
    f.edit_root("opt-level = 3", "opt-level = 2");
    f.commit("change the release profile");
    assert_every_plugin_flagged(
        &f.check(&HEAD_RANGE),
        "Cargo.toml [profile.release] (release profile chain: dist → release)",
    );
}

/// Build settings case 34: an included config file is a build setting too; an include that
/// leaves the repository or is a glob cannot be followed.
#[test]
fn a_change_in_an_included_cargo_config_flags_every_plugin() {
    let f = PinFixture::new();
    f.write(".cargo/config.toml", "include = [\"extra.toml\"]\n");
    f.write(".cargo/extra.toml", "[profile.release]\ndebug = 1\n");
    f.commit("include a cargo config");
    f.write(".cargo/extra.toml", "[profile.release]\ndebug = 2\n");
    f.commit("change the included config");
    assert_every_plugin_flagged(&f.check(&HEAD_RANGE), ".cargo/extra.toml (build settings)");

    for include in [
        "include = \"../../outside.toml\"\n",
        "include = [\"*.toml\"]\n",
    ] {
        f.write(".cargo/config.toml", include);
        f.commit("include something that cannot be read");
        assert_undecidable_with(
            &f.check(&HEAD_RANGE),
            "the cargo config .cargo/config.toml includes",
        );
    }
}

/// Build settings case 35: cargo reads quoted table names and single quotes too.
#[test]
fn quoted_profile_headers_are_read() {
    let f = PinFixture::new();
    f.edit_root(
        SEED_PROFILES,
        "[profile.\"release\"]\nopt-level = 3\n\n[ \"profile\" . \"dist\" ]\ninherits = 'release'\n",
    );
    f.commit("quote the profile tables");
    f.edit_root("opt-level = 3", "opt-level = 2");
    f.commit("change the release profile");
    assert_every_plugin_flagged(
        &f.check(&HEAD_RANGE),
        "Cargo.toml [profile.release] (release profile chain: dist → release)",
    );

    let body = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
    f.write(
        "Cargo.toml",
        &format!("{body}\n[profile.release.package.\"a.b\"]\nopt-level = 1\n"),
    );
    f.commit("tune one package of the release profile");
    assert_every_plugin_flagged(
        &f.check(&HEAD_RANGE),
        "Cargo.toml [profile.release] (release profile chain: dist → release)",
    );
}

/// Build settings case 36: in one [profile] table, each dotted key belongs to its profile.
#[test]
fn mixed_dotted_keys_in_one_profile_table_are_judged_per_key() {
    let f = PinFixture::new();
    f.edit_root(
        SEED_PROFILES,
        "[profile]\nrelease.opt-level = 3\ndist.inherits = \"release\"\ndev.opt-level = 0\n",
    );
    f.commit("write the profiles as dotted keys");
    f.edit_root("dev.opt-level = 0", "dev.opt-level = 1");
    f.commit("change the dev key");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("note: [profile.dev] changed"), "{text}");

    f.edit_root(
        "dist.inherits = \"release\"\n",
        "dist.inherits = \"release\"\ndist.lto = true\n",
    );
    f.commit("change a dist key");
    assert_every_plugin_flagged(
        &f.check(&HEAD_RANGE),
        "Cargo.toml [profile.dist] (release profile chain: dist → release)",
    );
}

/// Build settings case 37: a top-level dotted profile key is not read.
#[test]
fn a_top_level_dotted_profile_key_is_undecidable() {
    let f = PinFixture::new();
    f.edit_root(
        "[workspace]\n",
        "profile.dist.opt-level = 2\n\n[workspace]\n",
    );
    f.commit("set a profile with a top-level dotted key");
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "[top level] changed in the root Cargo.toml",
    );
}

/// Build settings case 38: a user profile needs inherits; cargo fails without it.
#[test]
fn a_user_profile_without_inherits_is_undecidable() {
    let f = PinFixture::new();
    f.edit_root("inherits = \"release\"", "lto = true");
    f.commit("drop the inherits of dist");
    assert_undecidable_with(&f.check(&HEAD_RANGE), "profile dist has no inherits (dist)");
}

/// Build settings case 38: an explicit inherits on test wins over its default (dev).
#[test]
fn an_explicit_inherits_on_test_is_followed() {
    let f = PinFixture::new();
    f.edit_root(
        "inherits = \"release\"\n",
        "inherits = \"test\"\n\n[profile.test]\ninherits = \"release\"\n",
    );
    f.commit("build dist from test");
    f.edit_root("opt-level = 3", "opt-level = 2");
    f.commit("change the release profile");
    assert_every_plugin_flagged(
        &f.check(&HEAD_RANGE),
        "Cargo.toml [profile.release] (release profile chain: dist → test → release)",
    );
}

/// Build settings case 39: the chains of both sides count.
#[test]
fn an_inherits_change_widens_the_chain_on_either_side() {
    let f = PinFixture::new();
    f.edit_root("inherits = \"release\"", "inherits = \"dev\"");
    f.commit("build dist from dev");
    assert_every_plugin_flagged(
        &f.check(&HEAD_RANGE),
        "Cargo.toml [profile.dist] (release profile chain: dist → release before, dist → dev after)",
    );
}

/// Build settings case 40.
#[test]
fn staged_mode_judges_build_config_too() {
    let f = PinFixture::new();
    f.edit_root("opt-level = 3", "opt-level = 2");
    f.git(&["add", "-A"]);
    assert_every_plugin_flagged(
        &f.check(&["--staged"]),
        "Cargo.toml [profile.release] (release profile chain: dist → release)",
    );
    f.git(&["reset", "--quiet", "--hard"]);
    f.write(
        ".cargo/config.toml",
        "[build]\nrustflags = [\"-C\", \"debuginfo=1\"]\n",
    );
    f.git(&["add", "-A"]);
    assert_every_plugin_flagged(
        &f.check(&["--staged"]),
        ".cargo/config.toml (build settings)",
    );
}

/// Build settings case 41: a side without the root manifest is not compared as empty.
#[test]
fn an_unreadable_root_manifest_side_is_undecidable() {
    let f = PinFixture::new();
    f.git(&["rm", "--quiet", "--cached", "Cargo.toml"]);
    f.git(&[
        "commit",
        "--quiet",
        "-m",
        "drop the manifest from the index",
    ]);
    f.edit_root("opt-level = 3", "opt-level = 2");
    f.git(&["add", "Cargo.toml"]);
    f.git(&["commit", "--quiet", "-m", "bring it back changed"]);
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "the root Cargo.toml is missing on one side of the range",
    );

    // The manifest exists on both sides, but git show fails on one of them: a git wrapper
    // fails `git show <side>:Cargo.toml` from its <n>th call on (the after side is read once
    // before, by the path patch check).
    let real_git = std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .map(|d| Path::new(d).join("git"))
        .find(|g| g.is_file())
        .expect("git on PATH");
    let stub = tempfile::tempdir().expect("stub dir");
    support::write_executable(
        &stub.path().join("git"),
        format!(
            "#!/usr/bin/env bash
             if [ \"$1\" = show ] && [ \"$2\" = \"$FAIL_SHOW\" ]; then
               n=$(( $(cat \"$FAIL_COUNT\" 2>/dev/null || echo 0) + 1 )); echo \"$n\" > \"$FAIL_COUNT\"
               if [ \"$n\" -ge \"$FAIL_FROM\" ]; then echo 'fatal: injected' >&2; exit 128; fi
             fi
             exec '{}' \"$@\"
",
            real_git.display()
        ),
    )
    .expect("write git");
    let f = PinFixture::new();
    f.edit_root("opt-level = 3", "opt-level = 2");
    f.git(&["commit", "--quiet", "-am", "change the release profile"]);
    for (side, from, what) in [
        (
            "HEAD^:Cargo.toml",
            "1",
            "cannot read the root Cargo.toml at HEAD^.",
        ),
        (
            "HEAD:Cargo.toml",
            "2",
            "cannot read the root Cargo.toml at HEAD.",
        ),
    ] {
        let count = stub.path().join(format!("count.{from}"));
        let mut cmd = f.command(false);
        cmd.env("PATH", path_with(stub.path()))
            .env("FAIL_SHOW", side)
            .env("FAIL_FROM", from)
            .env("FAIL_COUNT", &count);
        let r = run(cmd, &HEAD_RANGE);
        assert_undecidable_with(&r, what);
        assert!(count.exists(), "the wrapper did not run:\n{}", r.1);
    }
}

// ── [patch] ──────────────────────────────────────────────────────────────────
// ExtFixture with [patch.crates-io] ext taken from a git repository (patch-src) that holds
// ext 1.0.0 and devx 1.0.0, or from a path outside the repository (local-ext). alpha and
// beta link ext; gamma does not.

impl ExtFixture {
    fn side_dir(&self, name: &str) -> std::path::PathBuf {
        self.repo.parent().expect("temp dir").join(name)
    }

    /// The git repository that patches come from: its file:// url and its HEAD.
    fn patch_source(&self) -> (String, String) {
        let src = self.side_dir("patch-src");
        if !src.join(".git").exists() {
            fs::create_dir_all(&src).expect("patch source");
            init_repo(&src);
            for name in ["ext", "devx"] {
                write(
                    &src,
                    &format!("crates/{name}/Cargo.toml"),
                    &format!(
                        "[package]\nname = \"{name}\"\nversion = \"1.0.0\"\nedition = \"2021\"\n"
                    ),
                );
                write(
                    &src,
                    &format!("crates/{name}/src/lib.rs"),
                    "pub fn f() {}\n",
                );
            }
            commit_all(&src, "patched copies");
        }
        (
            format!("file://{}", src.display()),
            git_out(&src, &["rev-parse", "HEAD"]),
        )
    }

    /// Commits `body` to `rel` in the patch source and returns the new commit.
    fn patch_source_commit(&self, rel: &str, body: &str) -> String {
        self.patch_source();
        let src = self.side_dir("patch-src");
        write(&src, rel, body);
        commit_all(&src, "change the patched copy");
        git_out(&src, &["rev-parse", "HEAD"])
    }

    /// A copy of ext outside the repository, for path patches.
    fn local_ext(&self) -> String {
        let dir = self.side_dir("local-ext");
        write(
            &dir,
            "Cargo.toml",
            "[package]\nname = \"ext\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
        );
        write(&dir, "src/lib.rs", "pub fn f() {}\n");
        "../local-ext".into()
    }

    /// Sets the [patch.crates-io] table of the root Cargo.toml to `entries` (none when
    /// empty), optionally updating the lock.
    fn set_patch(&self, entries: &str, lock: bool) {
        let body = fs::read_to_string(self.repo.join("Cargo.toml")).expect("read");
        let base = body
            .split("\n[patch.crates-io]\n")
            .next()
            .expect("manifest");
        let out = if entries.is_empty() {
            format!("{}\n", base.trim_end())
        } else {
            format!("{}\n\n[patch.crates-io]\n{entries}", base.trim_end())
        };
        write(&self.repo, "Cargo.toml", &out);
        if lock {
            self.cargo(&["metadata", "--format-version", "1"]);
        }
    }

    fn git_patch(&self, rev: &str) -> String {
        let (url, _) = self.patch_source();
        format!("ext = {{ git = \"{url}\", rev = \"{rev}\" }}\n")
    }

    fn commit(&self, msg: &str) {
        commit_all(&self.repo, msg);
    }
}

/// PATH with a wc in `dir` in front that pads its output with blanks, as BSD wc does.
fn padded_wc_path(dir: &Path) -> String {
    let path = std::env::var("PATH").expect("PATH");
    let real = std::env::split_paths(&path)
        .map(|d| d.join("wc"))
        .find(|w| w.is_file())
        .expect("a wc on PATH");
    let wc = dir.join("wc");
    support::write_executable(
        &wc,
        format!(
            "#!/bin/sh\nout=$('{}' \"$@\") || exit\nprintf '       %s\\n' \"$out\"\n",
            real.display()
        ),
    )
    .expect("write wc");
    format!("{}:{path}", dir.display())
}

/// An ExtFixture whose ext comes from the patch source at its first commit.
fn git_patched() -> (ExtFixture, String) {
    let f = ExtFixture::new();
    let (_, rev) = f.patch_source();
    f.set_patch(&f.git_patch(&rev), true);
    f.commit("patch ext from git");
    (f, rev)
}

/// The reason lines under the violation of <plugin>.
fn reasons_of(text: &str, plugin: &str) -> Vec<String> {
    let head = format!("crates/tasty-plugin-{plugin}: shipped content changed");
    let block = text.split_once(&head).expect("the violation").1;
    let block = block.split_once("    fix:").expect("the fix line").0;
    block
        .lines()
        .filter(|l| l.starts_with("      "))
        .map(|l| l.trim().to_string())
        .collect()
}

fn assert_path_patch_rejected((code, text): &(i32, String), file: &str) {
    assert_eq!(*code, 2, "{text}");
    assert!(
        text.contains("is not reproducible in a clean clone"),
        "{text}"
    );
    assert!(
        text.contains(&format!("{file}: patch.crates-io.ext")),
        "{text}"
    );
    assert!(text.contains("scripts/dev-bundle.sh"), "{text}");
}

/// [patch] case 42.
#[test]
fn a_git_to_path_patch_is_rejected() {
    let (f, _) = git_patched();
    let path = f.local_ext();
    f.set_patch(&format!("ext = {{ path = \"{path}\" }}\n"), true);
    f.commit("patch ext from a local copy");
    assert_path_patch_rejected(&f.check(&HEAD_RANGE), "Cargo.toml");
}

/// [patch] case 43: the repository cargo config and what it includes are read too.
#[test]
fn a_path_patch_or_paths_in_the_cargo_config_is_rejected() {
    let f = ExtFixture::new();
    f.write_config(
        ".cargo/config.toml",
        "[patch.crates-io]\next = { path = \"../local-ext\" }\n",
    );
    assert_path_patch_rejected(&f.check(&HEAD_RANGE), ".cargo/config.toml");

    f.write_config(".cargo/config.toml", "paths = [\"../x\"]\n");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains(".cargo/config.toml: paths = [\"../x\"]"),
        "{text}"
    );

    f.write_config(
        ".cargo/config.toml",
        "include = [{ path = \"extra.toml\", optional = true }]\n",
    );
    f.write_config(
        ".cargo/extra.toml",
        "[patch.crates-io.ext]\npath = \"../local-ext\"\n",
    );
    assert_path_patch_rejected(&f.check(&HEAD_RANGE), ".cargo/extra.toml");

    // Two files that include each other are each read once.
    f.write_config(
        ".cargo/extra.toml",
        "include = \"config.toml\"\n[build]\njobs = 2\n",
    );
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains(".cargo/extra.toml (build settings)"),
        "{text}"
    );

    // A tab after the key: the line is read whole, also by a later commit that does not
    // touch the config.
    f.write_config(".cargo/config.toml", "paths\t= [\"../x\"]\n");
    write(&f.repo, "docs/note.md", "unrelated\n");
    f.commit("an unrelated commit");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains(".cargo/config.toml: paths\t= [\"../x\"]"),
        "{text}"
    );
}

impl ExtFixture {
    fn write_config(&self, rel: &str, body: &str) {
        write(&self.repo, rel, body);
        self.commit("change the cargo config");
    }
}

/// [patch] case 44: a path patch committed earlier blocks a commit that does not touch it.
#[test]
fn an_existing_path_patch_blocks_an_unrelated_commit() {
    let f = ExtFixture::new();
    let path = f.local_ext();
    f.set_patch(&format!("ext = {{ path = \"{path}\" }}\n"), true);
    f.commit("patch ext from a local copy, without the hooks");
    write(
        &f.repo,
        "crates/tasty-plugin-alpha/src/main.rs",
        "fn main() {\n    println!(\"x\");\n}\n",
    );
    f.commit("change alpha");
    assert_path_patch_rejected(&f.check(&HEAD_RANGE), "Cargo.toml");
}

/// [patch] case 45: from a path back to git, the lock shows a new git source; that rule
/// alone flags the plugins that link ext, with no relief and no second reason.
#[test]
fn moving_a_path_patch_back_to_git_is_judged_as_a_new_git_source() {
    let f = ExtFixture::new();
    let path = f.local_ext();
    f.set_patch(&format!("ext = {{ path = \"{path}\" }}\n"), true);
    f.commit("patch ext from a local copy, without the hooks");
    release_at(&f.repo);
    f.bump("alpha", "0.1.1");
    f.commit("bump alpha");
    let (_, rev) = f.patch_source();
    f.set_patch(&f.git_patch(&rev), true);
    f.commit("patch ext from git again");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    for p in ["alpha", "beta"] {
        let reasons = reasons_of(&text, p);
        assert_eq!(reasons.len(), 1, "{p}: {reasons:?}\n{text}");
        assert!(reasons[0].contains("new in Cargo.lock"), "{text}");
    }
    assert!(!text.contains("crates/tasty-plugin-gamma:"), "{text}");
    assert!(
        text.contains("note: [patch] crates-io.ext changed; judged through Cargo.lock"),
        "{text}"
    );
}

/// [patch] case 46.
#[test]
fn a_patch_rev_move_is_judged_once_through_the_lock() {
    let (f, _) = git_patched();
    let rev = f.patch_source_commit("crates/ext/src/lib.rs", "pub fn f() {}\npub fn g() {}\n");
    f.set_patch(&f.git_patch(&rev), true);
    f.commit("move the patch");

    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("2 violations"), "{text}");
    for p in ["alpha", "beta"] {
        let reasons = reasons_of(&text, p);
        assert_eq!(reasons.len(), 1, "{p}: {reasons:?}\n{text}");
        assert!(
            reasons[0].contains("changed: crates/ext/src/lib.rs"),
            "{text}"
        );
    }
    assert!(
        text.contains("note: [patch] crates-io.ext changed; judged through Cargo.lock"),
        "{text}"
    );
}

/// [patch] case 47.
#[test]
fn a_patch_rev_move_without_content_change_needs_no_bump() {
    let (f, _) = git_patched();
    let rev = f.patch_source_commit("README.md", "outside the crates\n");
    f.set_patch(&f.git_patch(&rev), true);
    f.commit("move the patch");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("nothing to judge"), "{text}");
}

/// [patch] case 48: back to crates.io is a registry update, once per release.
#[test]
fn removing_a_git_patch_back_to_crates_io_follows_the_lock_rule() {
    let (f, _) = git_patched();
    f.set_patch("", true);
    f.commit("drop the patch");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("ext <none> → 1.0.0 (Cargo.lock)"), "{text}");

    let (f, rev) = git_patched();
    release_at(&f.repo);
    f.bump("alpha", "0.1.1");
    f.commit("bump alpha");
    f.set_patch("", true);
    f.commit("drop the patch");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        !text.contains("crates/tasty-plugin-alpha:"),
        "{rev}\n{text}"
    );
    assert!(
        text.contains("crates/tasty-plugin-beta: shipped content changed"),
        "{text}"
    );
}

/// [patch] case 49.
#[test]
fn an_unused_or_unlocked_patch_entry() {
    // devx is locked but no plugin links it.
    let (f, rev) = git_patched();
    let (url, _) = f.patch_source();
    f.set_patch(
        &format!(
            "{}devx = {{ git = \"{url}\", rev = \"{rev}\" }}\n",
            f.git_patch(&rev)
        ),
        true,
    );
    f.commit("patch devx too");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("note: [patch] crates-io.devx changed"),
        "{text}"
    );

    // A name in no lock.
    let (f, rev) = git_patched();
    let (url, _) = f.patch_source();
    f.set_patch(
        &format!(
            "{}nothere = {{ git = \"{url}\", rev = \"{rev}\" }}\n",
            f.git_patch(&rev)
        ),
        false,
    );
    f.commit("patch a crate that is not locked");
    assert_undecidable_with(&f.check(&HEAD_RANGE), "no package nothere is in Cargo.lock");

    // Only the spelling changed.
    let (f, rev) = git_patched();
    let (url, _) = f.patch_source();
    f.set_patch(
        &format!("ext = {{ rev = \"{rev}\", git = \"{url}\" }}\n"),
        false,
    );
    f.commit("reorder the patch keys");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("note: [patch] crates-io.ext changed, but Cargo.lock locks ext the same"),
        "{text}"
    );
}

/// [patch] case 50.
#[test]
fn a_package_rename_in_a_patch_judges_both_packages() {
    let (f, rev) = git_patched();
    let (url, _) = f.patch_source();
    f.set_patch(
        &format!("ext = {{ git = \"{url}\", rev = \"{rev}\", package = \"devx\" }}\n"),
        false,
    );
    f.commit("name another package");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    for pkg in ["ext", "devx"] {
        assert!(
            text.contains(&format!("Cargo.lock locks {pkg} the same")),
            "{text}"
        );
    }

    f.set_patch(
        &format!("ext = {{ git = \"{url}\", rev = \"{rev}\", package = \"nothere\" }}\n"),
        false,
    );
    f.commit("name a package that is not locked");
    assert_undecidable_with(&f.check(&HEAD_RANGE), "no package nothere is in Cargo.lock");

    // Single quotes name the package as double quotes do, on either side.
    f.set_patch(
        &format!("ext = {{ git = \"{url}\", rev = \"{rev}\", package = 'devx' }}\n"),
        false,
    );
    f.commit("name the package in single quotes");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 2, "the side before still names nothere:\n{text}");
    assert!(
        text.contains("no package nothere is in Cargo.lock"),
        "{text}"
    );
    f.set_patch(
        &format!("ext = {{ git = \"{url}\", rev = \"{rev}\", package = 'nothere' }}\n"),
        false,
    );
    f.commit("a package that is not locked, in single quotes");
    f.set_patch(
        &format!("ext = {{ git = \"{url}\", rev = \"{rev}\", package = \"devx\" }}\n"),
        false,
    );
    f.commit("back to a locked package, in double quotes");
    assert_undecidable_with(&f.check(&HEAD_RANGE), "no package nothere is in Cargo.lock");
    f.set_patch(
        &format!("ext = {{ git = \"{url}\", rev = \"{rev}\", package = 'devx' }}\n"),
        false,
    );
    f.commit("the same package in single quotes");
    f.set_patch(
        &format!(
            "ext = {{ git = \"{url}\", rev = \"{rev}\", package = 'devx', default-features = false }}\n"
        ),
        false,
    );
    f.commit("single quotes on both sides");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("Cargo.lock locks devx the same"), "{text}");
    assert!(!text.contains("Cargo.lock locks ext the same"), "{text}");

    // A package that is not a string is not read.
    f.set_patch(
        &format!("ext = {{ git = \"{url}\", rev = \"{rev}\", package = 1 }}\n"),
        false,
    );
    f.commit("a package that is no string");
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "but the package of the entry cannot be read",
    );
}

/// A renamed entry that is added or removed is judged by its package: the side without the
/// entry adds no name (fork-alias is in no lock).
#[test]
fn a_renamed_patch_entry_added_or_removed_is_judged_by_its_package() {
    let (f, _) = git_patched();
    let (url, rev) = f.patch_source();
    let base = f.git_patch(&rev);
    f.set_patch(
        &format!("{base}fork-alias = {{ git = \"{url}\", rev = \"{rev}\", package = \"devx\" }}\n"),
        false,
    );
    f.commit("add a renamed entry");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("Cargo.lock locks devx the same"), "{text}");
    f.set_patch(&base, false);
    f.commit("remove the renamed entry");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("Cargo.lock locks devx the same"), "{text}");
}

/// The value of a [patch] entry is read whole, also after a tab inside it: a path field
/// there is still a path patch, on a later commit that does not touch the entry too.
#[test]
fn a_path_patch_after_a_tab_inside_a_value_is_rejected() {
    for gap in ["\t", " "] {
        let f = ExtFixture::new();
        let path = f.local_ext();
        f.set_patch(
            &format!("ext = {{ features = [\"std\",{gap}\"alloc\"], path = \"{path}\" }}\n"),
            false,
        );
        f.commit("patch ext from a local copy, without the hooks");
        write(&f.repo, "docs/note.md", "unrelated\n");
        f.commit("an unrelated commit");
        assert_path_patch_rejected(&f.check(&HEAD_RANGE), "Cargo.toml");
    }
}

/// path is a field of the entry only at its top level: a string that mentions path= is no
/// path patch.
#[test]
fn a_git_patch_whose_string_mentions_path_is_not_rejected() {
    let f = ExtFixture::new();
    let (url, _) = f.patch_source();
    f.set_patch(
        &format!(
            "ext = {{ features = [\"std\",\t\"alloc\"], git = \"{url}\", branch = \"topic,path=demo\" }}\n"
        ),
        false,
    );
    f.commit("patch ext from a branch");
    write(&f.repo, "docs/note.md", "unrelated\n");
    f.commit("an unrelated commit");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
}

/// The package field after a tab inside the value is read, on the side that has the entry:
/// here it names a package that Cargo.lock does not have. ext, the entry name, is locked, so
/// reading the name from the entry instead would pass.
#[test]
fn a_patch_package_after_a_tab_inside_a_value_is_read() {
    let entry = "ext = { features = [\"std\",\t\"alloc\"], package = \"nothere\", git = \"file:///unused\" }\n";
    let f = ExtFixture::new();
    f.set_patch(entry, false);
    f.commit("add the entry");
    assert_undecidable_with(&f.check(&HEAD_RANGE), "no package nothere is in Cargo.lock");
    f.set_patch("", false);
    f.commit("remove the entry");
    assert_undecidable_with(&f.check(&HEAD_RANGE), "no package nothere is in Cargo.lock");
}

/// package is a field of the entry only at its top level: a string that mentions package= is
/// no package name, and the entry name (ext, locked) is judged.
#[test]
fn a_patch_branch_string_mentioning_package_is_not_a_package_name() {
    let f = ExtFixture::new();
    f.set_patch(
        "ext = { features = [\"std\",\t\"alloc\"], branch = \"topic,package=\", git = \"file:///unused\" }\n",
        false,
    );
    f.commit("add the entry");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("Cargo.lock locks ext the same"), "{text}");
}

/// [patch] case 51: a changed patch still fails closed on two git sources of ext,
/// even when the pin rule can distinguish their repositories.
#[test]
fn two_git_sources_for_one_patched_name_are_undecidable() {
    let (f, _) = git_patched();
    let other = f.side_dir("ext-two");
    fs::create_dir_all(&other).expect("second source");
    init_repo(&other);
    write(
        &other,
        "Cargo.toml",
        "[package]\nname = \"ext\"\nversion = \"2.0.0\"\nedition = \"2021\"\n",
    );
    write(&other, "src/lib.rs", "pub fn two() {}\n");
    commit_all(&other, "ext 2");
    let rev_b = git_out(&other, &["rev-parse", "HEAD"]);
    let body = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
    write(
        &f.repo,
        "Cargo.toml",
        &body.replacen(
            "devx = \"1\"\n",
            &format!(
                "devx = \"1\"\nextb = {{ git = \"file://{}\", rev = \"{rev_b}\", package = \"ext\" }}\n",
                other.display()
            ),
            1,
        ),
    );
    write(
        &f.repo,
        "crates/tasty-plugin-beta/Cargo.toml",
        "[package]\nname = \"tasty-plugin-beta\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
         [dependencies]\next.workspace = true\nextb.workspace = true\n",
    );
    f.cargo(&["metadata", "--format-version", "1"]);
    f.commit("beta links ext 2 from a second source");
    let lock = fs::read_to_string(f.repo.join("Cargo.lock")).expect("lock");
    assert_eq!(lock.matches("name = \"ext\"").count(), 2, "{lock}");

    let rev = f.patch_source_commit("crates/ext/src/lib.rs", "pub fn f() {}\npub fn g() {}\n");
    f.set_patch(&f.git_patch(&rev), true);
    f.commit("move the patch of ext 1");
    assert_undecidable_with(&f.check(&HEAD_RANGE), "has ext from 2 git sources");

    // BSD wc (macOS) pads its count with blanks; the message keeps the plain number.
    let mut cmd = gate_command(&script(), &f.repo);
    cmd.env("CARGO_HOME", &f.cargo_home)
        .env("PATH", padded_wc_path(&f.side_dir("bsd-wc")));
    assert_undecidable_with(&run(cmd, &HEAD_RANGE), "has ext from 2 git sources");
}

/// [patch] case 52.
#[test]
fn unsupported_patch_table_spellings_are_undecidable() {
    for (from, to) in [
        ("\n[patch.crates-io]\n", "\n[\"patch\".\"crates-io\"]\n"),
        ("\n[patch.crates-io]\next = ", "\n[patch]\ncrates-io.ext = "),
    ] {
        let (f, _) = git_patched();
        let body = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
        assert_eq!(body.matches(from).count(), 1, "{from:?}");
        write(&f.repo, "Cargo.toml", &body.replacen(from, to, 1));
        f.commit("spell the patch table another way");
        assert_undecidable_with(&f.check(&HEAD_RANGE), "cannot read a [patch] table");
    }

    let (f, rev) = git_patched();
    let (url, _) = f.patch_source();
    let body = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
    write(
        &f.repo,
        "Cargo.toml",
        &format!(
            "{body}\n[patch.\"https://example.invalid/x\"]\next = {{ git = \"{url}\", rev = \"{rev}\" }}\n"
        ),
    );
    f.commit("patch a git source");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("note: [patch] https://example.invalid/x.ext changed"),
        "{text}"
    );
}

/// A quoted key of an inline table is the same key as a bare one, so { "path" = .. } and
/// { 'path' = .. } are path patches too, in the root Cargo.toml and in the cargo config. A
/// key with a backslash escape is not decoded and stops the check.
#[test]
fn quoted_inline_table_keys_read_as_bare_keys() {
    for key in ["\"path\"", "'path'"] {
        let (f, _) = git_patched();
        let path = f.local_ext();
        f.set_patch(&format!("ext = {{ {key} = \"{path}\" }}\n"), false);
        f.commit("patch ext from a local copy");
        assert_path_patch_rejected(&f.check(&HEAD_RANGE), "Cargo.toml");
    }

    let f = ExtFixture::new();
    f.write_config(
        ".cargo/config.toml",
        "[patch.crates-io]\next = { \"path\" = \"../local-ext\" }\n",
    );
    assert_path_patch_rejected(&f.check(&HEAD_RANGE), ".cargo/config.toml");
    f.write_config(
        ".cargo/config.toml",
        "include = [{ \"path\" = \"extra.toml\", 'optional' = true }]\n",
    );
    f.write_config(
        ".cargo/extra.toml",
        "[patch.crates-io]\next = { 'path' = \"../local-ext\" }\n",
    );
    assert_path_patch_rejected(&f.check(&HEAD_RANGE), ".cargo/extra.toml");

    let (f, _) = git_patched();
    f.set_patch("ext = { \"pa\\u0074h\" = \"../local-ext\" }\n", false);
    f.commit("spell path with an escape");
    assert_undecidable_with(&f.check(&HEAD_RANGE), "cannot read a [patch] table");
}

/// TOML escapes in table names and keys are not decoded, so a name that uses one stops the
/// check with the file and the line, on every run, instead of reading as another name.
#[test]
fn backslash_escapes_in_toml_names_are_undecidable() {
    let f = PinFixture::new();
    f.edit_root("[profile.release]", "[profile.\"rele\\u0061se\"]");
    f.commit("spell release with an escape");
    let r = f.check(&HEAD_RANGE);
    assert_undecidable_with(&r, "cannot read the root Cargo.toml");
    assert!(
        r.1.contains("a backslash escape in a table name: [profile.\"rele\\u0061se\"]"),
        "{}",
        r.1
    );
    f.edit_root("opt-level = 3", "opt-level = 2");
    f.commit("change the escaped profile");
    assert_undecidable_with(&f.check(&HEAD_RANGE), "a backslash escape in a table name");

    let (f, _) = git_patched();
    let body = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
    write(
        &f.repo,
        "Cargo.toml",
        &body.replacen("[patch.crates-io]", "[patch.\"crates\\u002dio\"]", 1),
    );
    f.commit("spell crates-io with an escape");
    assert_undecidable_with(&f.check(&HEAD_RANGE), "a backslash escape in a table name");

    let f = ExtFixture::new();
    f.write_config(".cargo/config.toml", "[build]\n\"job\\u0073\" = 2\n");
    let r = f.check(&HEAD_RANGE);
    assert_undecidable_with(&r, ".cargo/config.toml");
    assert!(
        r.1.contains("a backslash escape in a key: \"job\\u0073\" = 2"),
        "{}",
        r.1
    );
}

/// [patch] case 53.
#[test]
fn staged_mode_rejects_a_path_patch_too() {
    let (f, _) = git_patched();
    let path = f.local_ext();
    f.set_patch(&format!("ext = {{ path = \"{path}\" }}\n"), true);
    run_git(&f.repo, &["add", "-A"]);
    assert_path_patch_rejected(&f.check(&["--staged"]), "Cargo.toml");
}

// ── [patch] moves between git sources ────────────────────────────────────────
// Side repositories beside the plugins repository hold other copies of ext. A copy laid out
// as a workspace (ws_root, ws_nested) inherits its edition, as the crates of a fork do.

/// The root manifest of a copy whose repository root is the workspace root.
fn ws_root(edition: &str) -> String {
    format!(
        "[workspace]\nmembers = [\"crates/ext\"]\nresolver = \"2\"\n\n[workspace.package]\nedition = \"{edition}\"\n"
    )
}

const WS_MEMBER: &str =
    "[package]\nname = \"ext\"\nversion = \"1.0.0\"\nedition.workspace = true\n";

/// The manifest of crates/ in a copy whose workspace root sits below the repository root.
fn ws_nested(edition: &str) -> String {
    format!(
        "[workspace]\nmembers = [\"ext\"]\nresolver = \"2\"\n\n[workspace.package]\nedition = \"{edition}\"\n"
    )
}

impl ExtFixture {
    fn side_url(&self, name: &str) -> String {
        format!("file://{}", self.side_dir(name).display())
    }

    /// Writes `files` in the side repository `name` (made on first use; an empty body removes
    /// the file) and commits them. Returns the new commit.
    fn side_commit(&self, name: &str, files: &[(&str, &str)]) -> String {
        let dir = self.side_dir(name);
        if !dir.join(".git").exists() {
            fs::create_dir_all(&dir).expect("side repository");
            init_repo(&dir);
        }
        for (rel, body) in files {
            if body.is_empty() {
                fs::remove_file(dir.join(rel)).expect("remove a side file");
            } else {
                write(&dir, rel, body);
            }
        }
        commit_all(&dir, "change the copy");
        git_out(&dir, &["rev-parse", "HEAD"])
    }

    /// Points [patch.crates-io] ext at `rev` of the side repository `name`.
    fn patch_to(&self, name: &str, rev: &str, lock: bool) {
        let url = self.side_url(name);
        self.set_patch(
            &format!("ext = {{ git = \"{url}\", rev = \"{rev}\" }}\n"),
            lock,
        );
    }

    /// Sets the version of a plugin from `from` to `to` in its two manifests.
    fn set_version(&self, plugin: &str, from: &str, to: &str) {
        for rel in [
            format!("crates/tasty-plugin-{plugin}/Cargo.toml"),
            format!("crates/tasty-plugin-{plugin}/tasty-plugin.toml"),
        ] {
            let body = fs::read_to_string(self.repo.join(&rel)).expect("read");
            let next = body.replacen(
                &format!("version = \"{from}\""),
                &format!("version = \"{to}\""),
                1,
            );
            assert_ne!(body, next, "{rel} is not at {from}");
            write(&self.repo, &rel, &next);
        }
        self.cargo(&["metadata", "--offline", "--format-version", "1"]);
    }

    /// The gate with a cargo in front of PATH that records the output of every cargo call
    /// (`record`) or plays it back (`replay`). Cargo cannot lock a copy whose edition cannot
    /// be read, so the gate gets the dependency lists of a lock that Cargo could read.
    fn check_cargo_tape(&self, mode: &str, args: &[&str]) -> (i32, String) {
        let tape = self.side_dir("cargo-tape");
        let bin = self.side_dir("cargo-tape-bin");
        fs::create_dir_all(&tape).expect("tape dir");
        let path = std::env::var("PATH").expect("PATH");
        let mut real = std::path::PathBuf::from(real_cargo());
        if !real.is_absolute() {
            real = std::env::split_paths(&path)
                .map(|d| d.join(&real))
                .find(|c| c.is_file())
                .expect("a cargo on PATH");
        }
        support::write_executable(
            &bin.join("cargo"),
            format!(
                "#!/bin/sh\n\
                 key=$(printf '%s\\n' \"$*\" | cksum | cut -d' ' -f1)\n\
                 t='{tape}'\n\
                 if [ \"$CARGO_TAPE\" = record ]; then\n\
                 \x20   '{real}' \"$@\" > \"$t/$key.out\" 2> \"$t/$key.err\"; rc=$?\n\
                 \x20   echo \"$rc\" > \"$t/$key.rc\"\n\
                 else\n\
                 \x20   [ -f \"$t/$key.rc\" ] || {{ echo \"cargo tape: nothing recorded for: $*\" >&2; exit 101; }}\n\
                 \x20   rc=$(cat \"$t/$key.rc\")\n\
                 fi\n\
                 cat \"$t/$key.out\"; cat \"$t/$key.err\" >&2; exit \"$rc\"\n",
                tape = tape.display(),
                real = real.display()
            ),
        )
        .expect("write cargo");
        let mut cmd = gate_command(&script(), &self.repo);
        cmd.env("CARGO_HOME", &self.cargo_home)
            .env("CARGO_TAPE", mode)
            .env("PATH", format!("{}:{path}", bin.display()));
        run(cmd, args)
    }

    /// Moves the patch of ext in the work tree from commit `from` to `to` of the side
    /// repository `name` by editing the manifest and the lock as text, without Cargo.
    fn retarget_patch_text(&self, name: &str, from: &str, to: &str) {
        let url = self.side_url(name);
        for rel in ["Cargo.toml", "Cargo.lock"] {
            let body = fs::read_to_string(self.repo.join(rel)).expect("read");
            assert!(body.contains(&url) && body.contains(from), "{rel}:\n{body}");
            write(&self.repo, rel, &body.replace(from, to));
        }
    }
}

fn assert_new_source((code, text): &(i32, String), repo: &str) {
    assert_eq!(*code, 1, "{text}");
    for p in ["alpha", "beta"] {
        let reasons = reasons_of(text, p);
        assert_eq!(reasons.len(), 1, "{p}: {reasons:?}\n{text}");
        assert!(reasons[0].contains("new in Cargo.lock"), "{text}");
        assert!(reasons[0].contains(&format!("{repo} (new)")), "{text}");
    }
    assert!(!text.contains("crates/tasty-plugin-gamma:"), "{text}");
}

/// [patch] case 54: a patch that moves to another repository at another commit leaves one
/// git source of ext on each side; the lock shows it as new, so the plugins that link ext
/// need a bump against the parent, also above the released version, and pass with it. The
/// other copy inherits its edition from its workspace root.
#[test]
fn a_patch_that_moves_to_another_repository_at_another_commit_is_new() {
    let (f, _) = git_patched();
    let rev = f.side_commit(
        "ext-two",
        &[
            ("Cargo.toml", &ws_root("2021")),
            ("crates/ext/Cargo.toml", WS_MEMBER),
            ("crates/ext/src/lib.rs", "pub fn two() {}\n"),
        ],
    );
    f.patch_to("ext-two", &rev, true);
    f.commit("patch ext from another repository");
    let out = f.check(&HEAD_RANGE);
    assert_new_source(&out, "ext-two");
    assert!(
        out.1
            .contains("note: [patch] crates-io.ext changed; judged through Cargo.lock"),
        "{}",
        out.1
    );

    // Above the released version, a move that keeps the versions of the parent is still a
    // violation, and the same move with a bump passes.
    let (f, _) = git_patched();
    release_at(&f.repo);
    f.bump("alpha", "0.1.1");
    f.bump("beta", "0.1.1");
    f.commit("raise alpha and beta after the release");
    let parent = git_out(&f.repo, &["rev-parse", "HEAD"]);
    let rev = f.side_commit(
        "ext-two",
        &[
            ("Cargo.toml", &ws_root("2021")),
            ("crates/ext/Cargo.toml", WS_MEMBER),
            ("crates/ext/src/lib.rs", "pub fn two() {}\n"),
        ],
    );
    f.patch_to("ext-two", &rev, true);
    f.commit("patch ext from another repository, versions kept");
    let kept = git_out(&f.repo, &["rev-parse", "HEAD"]);
    let (code, text) = f.check(&["--range", &parent, &kept]);
    assert_eq!(code, 1, "{text}");
    for p in ["alpha", "beta"] {
        assert!(
            text.contains(&format!("crates/tasty-plugin-{p}: shipped content changed")),
            "{text}"
        );
    }
    f.set_version("alpha", "0.1.1", "0.1.2");
    f.set_version("beta", "0.1.1", "0.1.2");
    f.commit("bump alpha and beta");
    let bumped = git_out(&f.repo, &["rev-parse", "HEAD"]);
    let (code, text) = f.check(&["--range", &parent, &bumped]);
    assert_eq!(code, 0, "{text}");
}

/// [patch] case 55: the same commit at another url is no move; one more commit there is.
#[test]
fn the_same_commit_at_another_url_is_no_move() {
    let (f, rev) = git_patched();
    let src = f.side_dir("patch-src");
    let clone = f.side_dir("patch-clone");
    run_git(
        f.repo.parent().expect("temp dir"),
        &[
            "clone",
            "--quiet",
            &src.display().to_string(),
            &clone.display().to_string(),
        ],
    );
    init_repo(&clone);
    f.patch_to("patch-clone", &rev, true);
    f.commit("the same commit from a clone");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(!text.contains("shipped content changed"), "{text}");
    let note = format!(
        "source moved from {} to {} at the same commit {}",
        f.side_url("patch-src"),
        f.side_url("patch-clone"),
        &rev[..8]
    );
    assert_eq!(text.matches(&note).count(), 1, "{text}");
    assert!(
        text.contains("note: [patch] crates-io.ext changed; judged through Cargo.lock"),
        "{text}"
    );

    let next = f.side_commit(
        "patch-clone",
        &[("crates/ext/src/lib.rs", "pub fn f() {}\npub fn g() {}\n")],
    );
    f.patch_to("patch-clone", &next, true);
    f.commit("one more commit in the clone");
    let (code, text) = f.check(&["--range", "HEAD~2", "HEAD"]);
    assert_eq!(code, 1, "{text}");
    assert!(!text.contains("at the same commit"), "{text}");
    for p in ["alpha", "beta"] {
        let reasons = reasons_of(&text, p);
        assert!(
            reasons.iter().any(|r| r.contains("patch-clone (new)")),
            "{text}"
        );
    }
}

/// [patch] case 56: dropping one git source of ext leaves the other pin unchanged.
#[test]
fn a_kept_source_of_a_name_that_had_two_git_sources_does_not_move() {
    let (f, _) = git_patched();
    let other = f.side_dir("ext-two");
    fs::create_dir_all(&other).expect("second source");
    init_repo(&other);
    write(
        &other,
        "Cargo.toml",
        "[package]\nname = \"ext\"\nversion = \"2.0.0\"\nedition = \"2021\"\n",
    );
    write(&other, "src/lib.rs", "pub fn two() {}\n");
    commit_all(&other, "ext 2");
    let rev_b = git_out(&other, &["rev-parse", "HEAD"]);
    let manifest = fs::read_to_string(f.repo.join("Cargo.toml")).expect("read");
    let beta =
        fs::read_to_string(f.repo.join("crates/tasty-plugin-beta/Cargo.toml")).expect("read");
    write(
        &f.repo,
        "Cargo.toml",
        &manifest.replacen(
            "devx = \"1\"\n",
            &format!(
                "devx = \"1\"\nextb = {{ git = \"file://{}\", rev = \"{rev_b}\", package = \"ext\" }}\n",
                other.display()
            ),
            1,
        ),
    );
    write(
        &f.repo,
        "crates/tasty-plugin-beta/Cargo.toml",
        &format!("{beta}extb.workspace = true\n"),
    );
    f.cargo(&["metadata", "--format-version", "1"]);
    f.commit("beta links ext 2 from a second source");
    let lock = fs::read_to_string(f.repo.join("Cargo.lock")).expect("lock");
    assert_eq!(lock.matches("name = \"ext\"").count(), 2, "{lock}");

    write(&f.repo, "Cargo.toml", &manifest);
    write(&f.repo, "crates/tasty-plugin-beta/Cargo.toml", &beta);
    f.cargo(&["metadata", "--format-version", "1"]);
    f.commit("drop the second source");
    // Removing extb changes the workspace entry for both plugins. Beta also
    // loses a dependency in its own manifest and in the release build.
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        !text.contains("cannot read") && !text.contains("(new)"),
        "{text}"
    );
    for p in ["alpha", "beta"] {
        assert!(has_entry_reason(&text, p, "extb"), "{text}");
        assert!(
            !reasons_of(&text, p)
                .iter()
                .any(|r| r.starts_with("ext ") && r.contains(" → ")),
            "{text}"
        );
    }
}

/// [patch] case 57: a copy that inherits its edition from a workspace root without one
/// stops the check. Cargo cannot lock that copy, so the lock is moved as text and the gate
/// gets the dependency lists recorded at the copy that Cargo could lock, which is judged as
/// new (the control).
#[test]
fn an_inherited_edition_that_the_workspace_root_lacks_is_undecidable() {
    let (f, _) = git_patched();
    let seeded = git_out(&f.repo, &["rev-parse", "HEAD"]);
    let good = f.side_commit(
        "ext-two",
        &[
            ("Cargo.toml", &ws_root("2021")),
            ("crates/ext/Cargo.toml", WS_MEMBER),
            ("crates/ext/src/lib.rs", "pub fn two() {}\n"),
        ],
    );
    f.patch_to("ext-two", &good, true);
    f.commit("patch ext from another repository");
    assert_new_source(&f.check_cargo_tape("record", &HEAD_RANGE), "ext-two");

    let bad = f.side_commit(
        "ext-two",
        &[(
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/ext\"]\nresolver = \"2\"\n\n[workspace.package]\nversion = \"1.0.0\"\n",
        )],
    );
    f.retarget_patch_text("ext-two", &good, &bad);
    f.commit("the copy loses the edition of its workspace");
    let head = git_out(&f.repo, &["rev-parse", "HEAD"]);
    assert_undecidable_with(
        &f.check_cargo_tape("replay", &["--range", &seeded, &head]),
        "cannot read the edition of ext (crates/ext/Cargo.toml at",
    );
}

/// [patch] case 58: the nearest manifest above the crate that has a workspace table is the
/// root it inherits from, here crates/Cargo.toml and not the root manifest of the copy.
/// Without an edition in that nearest root the check stops instead of reading the outer one.
#[test]
fn an_inherited_edition_is_read_from_the_nearest_workspace_root() {
    let (f, _) = git_patched();
    let seeded = git_out(&f.repo, &["rev-parse", "HEAD"]);
    let good = f.side_commit(
        "ext-nest",
        &[
            ("Cargo.toml", "[workspace.package]\nedition = \"2021\"\n"),
            ("crates/Cargo.toml", &ws_nested("2018")),
            ("crates/ext/Cargo.toml", WS_MEMBER),
            ("crates/ext/src/lib.rs", "pub fn nest() {}\n"),
        ],
    );
    f.patch_to("ext-nest", &good, true);
    f.commit("patch ext from a nested workspace");
    assert_new_source(&f.check_cargo_tape("record", &HEAD_RANGE), "ext-nest");

    let bad = f.side_commit(
        "ext-nest",
        &[(
            "crates/Cargo.toml",
            "[workspace]\nmembers = [\"ext\"]\nresolver = \"2\"\n\n[workspace.package]\nversion = \"1.0.0\"\n",
        )],
    );
    f.retarget_patch_text("ext-nest", &good, &bad);
    f.commit("the nested root loses its edition");
    let head = git_out(&f.repo, &["rev-parse", "HEAD"]);
    assert_undecidable_with(
        &f.check_cargo_tape("replay", &["--range", &seeded, &head]),
        "cannot read the edition of ext (crates/ext/Cargo.toml at",
    );
}

/// [patch] case 59: an edition written in the crate is read as before, also next to a
/// workspace key; an inherited one with a workspace key stops, as that root is not read.
#[test]
fn a_workspace_key_stops_only_an_inherited_edition() {
    let (f, _) = git_patched();
    let explicit = f.side_commit(
        "ext-key",
        &[
            ("Cargo.toml", &ws_root("2021")),
            (
                "crates/ext/Cargo.toml",
                "[package]\nname = \"ext\"\nversion = \"1.0.0\"\nedition = \"2021\"\nworkspace = \"../..\"\n",
            ),
            ("crates/ext/src/lib.rs", "pub fn key() {}\n"),
        ],
    );
    f.patch_to("ext-key", &explicit, true);
    f.commit("patch ext from a copy that names its workspace");
    assert_new_source(&f.check(&HEAD_RANGE), "ext-key");

    let (f, _) = git_patched();
    let inherited = f.side_commit(
        "ext-key",
        &[
            ("Cargo.toml", &ws_root("2021")),
            (
                "crates/ext/Cargo.toml",
                "[package]\nname = \"ext\"\nversion = \"1.0.0\"\nedition.workspace = true\nworkspace = \"../..\"\n",
            ),
            ("crates/ext/src/lib.rs", "pub fn key() {}\n"),
        ],
    );
    f.patch_to("ext-key", &inherited, true);
    f.commit("patch ext from a copy that names its workspace and inherits");
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "cannot read the edition of ext (crates/ext/Cargo.toml at",
    );
}

/// [patch] case 60: at a move of the same url, an edition inherited from a workspace root
/// below the root of the repository is not compared, so the check stops.
#[test]
fn an_edition_inherited_from_a_nested_workspace_stops_a_move_at_the_same_url() {
    let (f, _) = git_patched();
    let a = f.side_commit(
        "ext-nest",
        &[
            ("Cargo.toml", "[workspace.package]\nedition = \"2021\"\n"),
            ("crates/Cargo.toml", &ws_nested("2018")),
            ("crates/ext/Cargo.toml", WS_MEMBER),
            ("crates/ext/src/lib.rs", "pub fn nest() {}\n"),
        ],
    );
    f.patch_to("ext-nest", &a, true);
    f.commit("patch ext from a nested workspace");
    let b = f.side_commit("ext-nest", &[("crates/Cargo.toml", &ws_nested("2021"))]);
    f.patch_to("ext-nest", &b, true);
    f.commit("the nested root moves to edition 2021");
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "the edition of ext is inherited from crates/Cargo.toml in",
    );
}

/// [patch] case 61: at a move of the same url, an edition inherited from the root manifest
/// of the repository is compared through that manifest.
#[test]
fn an_edition_inherited_from_the_root_of_a_moved_patch_is_compared() {
    let (f, _) = git_patched();
    let a = f.side_commit(
        "ext-two",
        &[
            ("Cargo.toml", &ws_root("2021")),
            ("crates/ext/Cargo.toml", WS_MEMBER),
            ("crates/ext/src/lib.rs", "pub fn two() {}\n"),
        ],
    );
    f.patch_to("ext-two", &a, true);
    f.commit("patch ext from another repository");
    let b = f.side_commit("ext-two", &[("Cargo.toml", &ws_root("2018"))]);
    f.patch_to("ext-two", &b, true);
    f.commit("the root moves to edition 2018");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    for p in ["alpha", "beta"] {
        let reasons = reasons_of(&text, p);
        assert_eq!(reasons.len(), 1, "{p}: {reasons:?}\n{text}");
        assert!(
            reasons[0]
                .contains("the inherited [workspace.dependencies] or [workspace.package] changed"),
            "{text}"
        );
    }
}

/// [patch] case 62: at a move of the same url, the root manifest is compared only when both
/// commits take the edition from it. Here the old commit took it from crates/Cargo.toml,
/// which the move removes, so the check stops: the root manifest alone does not show that
/// the edition changed.
#[test]
fn a_move_at_the_same_url_from_a_nested_workspace_root_to_the_root_stops() {
    let (f, _) = git_patched();
    let a = f.side_commit(
        "ext-nest",
        &[
            ("Cargo.toml", "[workspace.package]\nedition = \"2021\"\n"),
            ("crates/Cargo.toml", &ws_nested("2018")),
            ("crates/ext/Cargo.toml", WS_MEMBER),
            ("crates/ext/src/lib.rs", "pub fn nest() {}\n"),
        ],
    );
    f.patch_to("ext-nest", &a, true);
    f.commit("patch ext from a nested workspace");
    let b = f.side_commit(
        "ext-nest",
        &[("crates/Cargo.toml", ""), ("Cargo.toml", &ws_root("2021"))],
    );
    f.patch_to("ext-nest", &b, true);
    f.commit("the root of the copy becomes its workspace root");
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "the edition of ext is inherited from Cargo.toml in",
    );
}

// ── Path names as git writes them ────────────────────────────────────────────
// The line lists are taken with core.quotePath off, so a name outside ASCII comes as it is.
// A name with a double quote, a backslash, or a control character is still quoted; it stops
// the check only where it is judged.

/// The plugin of seed_repo with `rel` (under the plugin) at `before`, then at `after`.
fn plugin_file_change(rel: &str, before: &str, after: &str) -> (i32, String) {
    let tmp = seed_repo();
    let d = tmp.path();
    write(d, &format!("{PLUGIN}/{rel}"), before);
    commit_all(d, "add the file");
    write(d, &format!("{PLUGIN}/{rel}"), after);
    commit_all(d, "change the file");
    check(d, &HEAD_RANGE)
}

#[test]
fn a_non_ascii_crate_file_change_is_judged() {
    let (code, text) = plugin_file_change("src/데이터.txt", "1\n", "2\n");
    assert_eq!(code, 1, "{text}");
    assert!(text.contains(&format!("{PLUGIN}/src/데이터.txt")), "{text}");
}

#[test]
fn a_shipped_file_with_a_space_in_its_name_is_compared() {
    let (code, text) = plugin_file_change("src/my data.txt", "1\n", "2\n");
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains(&format!("{PLUGIN}/src/my data.txt")),
        "{text}"
    );
}

#[test]
fn a_quoted_file_name_is_undecidable() {
    let (code, text) = plugin_file_change("src/a\"b.txt", "1\n", "2\n");
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains(&format!("{PLUGIN}/src/a\"b.txt changed")),
        "{text}"
    );
    assert!(text.contains("git prints its name quoted"), "{text}");
}

/// A file of the plugin crate that is not judged (outside src, lang, assets, and the
/// manifests) does not stop the check, quoted or not.
#[test]
fn a_quoted_document_inside_a_plugin_crate_does_not_stop_the_check() {
    let tmp = seed_repo();
    let d = tmp.path();
    write(d, &format!("{PLUGIN}/README \"stable\".md"), "stable\n");
    commit_all(d, "add a document");
    let (code, text) = check(d, &HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
}

#[test]
fn an_unrelated_document_with_a_quoted_name_does_not_stop_the_check() {
    let tmp = seed_repo();
    let d = tmp.path();
    write(d, "docs/What \"stable\" means.md", "stable\n");
    commit_all(d, "add a document");
    let (code, text) = check(d, &HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
}

/// A file directly in crates/ is an archive input of every plugin, so a quoted name there
/// stops the check in both modes.
#[test]
fn a_quoted_file_directly_under_crates_is_undecidable() {
    let tmp = seed_repo();
    let d = tmp.path();
    write(d, "crates/NOTICE \"stable\".md", "stable\n");
    run_git(d, &["add", "-A"]);
    let staged = check(d, &["--staged"]);
    assert_undecidable_with(&staged, "crates/NOTICE \"stable\".md changed");
    commit_all(d, "add a file in crates");
    assert_undecidable_with(
        &check(d, &HEAD_RANGE),
        "crates/NOTICE \"stable\".md changed",
    );
}

/// Each archive input path is a reason of its own, also with a space in it.
#[test]
fn archive_input_paths_with_spaces_get_a_reason_each() {
    let tmp = seed_repo();
    let d = tmp.path();
    write(d, "crates/another.txt", "a\n");
    write(d, "crates/my data.txt", "b\n");
    commit_all(d, "add two files in crates");
    let (code, text) = check(d, &HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    let reasons = reasons_of(&text, "fixture");
    for path in ["crates/another.txt", "crates/my data.txt"] {
        assert!(
            reasons.contains(&format!("{path} (archive input)")),
            "{path}: {reasons:?}\n{text}"
        );
    }
}

/// Names outside ASCII in the notice set and directly in crates/ are archive inputs as
/// before; the reason of a file in LICENSES/ is the directory input.
#[test]
fn a_non_ascii_archive_input_change_asks_every_plugin() {
    let f = ArchiveFixture::new();
    f.write("LICENSES/Ünï.txt", "license\n");
    f.write("crates/Ünï.md", "one\n");
    f.commit("add the files");
    f.write("LICENSES/Ünï.txt", "license, changed\n");
    f.git(&["add", "-A"]);
    assert_every_archive_flagged(&f.check(&["--staged"]), "LICENSES/");
    f.commit("change the license text");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "LICENSES/");
    f.write("crates/Ünï.md", "two\n");
    f.git(&["add", "-A"]);
    assert_every_archive_flagged(&f.check(&["--staged"]), "crates/Ünï.md");
    f.commit("change the file in crates");
    assert_every_archive_flagged(&f.check(&HEAD_RANGE), "crates/Ünï.md");
}

/// The link check of the archive inputs names a link outside ASCII as it is, on the index
/// (staged) and on a commit (range).
#[test]
fn a_non_ascii_link_in_an_archive_input_is_named() {
    let f = ArchiveFixture::new();
    std::os::unix::fs::symlink("a.txt", f.repo.join("LICENSES/링크.txt")).expect("link");
    f.git(&["add", "-A"]);
    assert_undecidable_with(&f.check(&["--staged"]), "    LICENSES/링크.txt");
    f.commit("add a link");
    assert_undecidable_with(&f.check(&HEAD_RANGE), "    LICENSES/링크.txt");
}

/// An archive input whose name git quotes cannot be told apart from the inputs by the path
/// lists, so it stops the check, on the index (staged) and on a commit (range).
#[test]
fn a_quoted_name_in_an_archive_input_is_undecidable() {
    let f = ArchiveFixture::new();
    f.write("LICENSES/a\"b.txt", "license\n");
    f.git(&["add", "-A"]);
    let want =
        "LICENSES/a\"b.txt changed in the archive input LICENSES/, but git prints its name quoted";
    assert_undecidable_with(&f.check(&["--staged"]), want);
    f.commit("add a license text");
    assert_undecidable_with(&f.check(&HEAD_RANGE), want);
}

impl PinFixture {
    /// Moves the directory of tasty-a to `to` in one pin move, then changes its source in a
    /// second one, so that the last move finds the crate in the same directory on both sides.
    fn tasty_a_in(&self, to: &str) {
        run_git(&self.tasty, &["mv", "crates/tasty-a", to]);
        let t2 = self.tasty_commit("move tasty-a");
        self.move_pin(&t2);
        self.commit("move the pin");
        self.tasty_write(
            &format!("{to}/src/lib.rs"),
            &TASTY_A_LIB.replace("    1\n}\n\n#", "    10\n}\n\n#"),
        );
        let t3 = self.tasty_commit("change a");
        self.move_pin(&t3);
        self.commit("move the pin again");
    }
}

#[test]
fn a_pin_move_of_a_crate_in_a_non_ascii_directory_is_judged() {
    let f = PinFixture::new();
    f.tasty_a_in("crates/에이");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        reasons_of(&text, "alpha")
            .iter()
            .any(|r| r.contains("changed: crates/에이/src/lib.rs")),
        "{text}"
    );
}

/// The package that is looked up has a manifest path that git quotes: undecidable, with the
/// package named.
#[test]
fn a_linked_package_with_a_quoted_manifest_is_undecidable() {
    let f = PinFixture::new();
    f.tasty_a_in("crates/tasty \"a\"");
    let r = f.check(&HEAD_RANGE);
    assert_undecidable_with(&r, "cannot read the directory of tasty-a in file://");
    assert!(r.1.contains("git prints its name quoted"), "{}", r.1);
}

/// A package that no plugin links may have a manifest path that git quotes: the packages
/// that are looked up are judged as usual.
#[test]
fn an_unrelated_package_with_a_quoted_manifest_does_not_stop_the_pin_check() {
    let f = PinFixture::new();
    f.tasty_write(
        "tools/What \"stable\" means/Cargo.toml",
        "[package]\nname = \"what-stable\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    f.tasty_write("tools/What \"stable\" means/src/lib.rs", "");
    let t2 = f.tasty_commit("add a tool");
    f.move_pin(&t2);
    f.commit("move the pin");
    f.tasty_write(
        "crates/tasty-a/src/lib.rs",
        &TASTY_A_LIB.replace("    1\n}\n\n#", "    10\n}\n\n#"),
    );
    let t3 = f.tasty_commit("change a");
    f.move_pin(&t3);
    f.commit("move the pin again");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        reasons_of(&text, "alpha")
            .iter()
            .any(|r| r.contains("changed: crates/tasty-a/src/lib.rs")),
        "{text}"
    );
}

#[test]
fn a_non_ascii_helper_reading_outside_its_crate_names_the_path() {
    let f = PinFixture::new();
    f.tasty_write("other/x.txt", "data\n");
    f.tasty_write(
        "crates/tasty-b/src/도움.rs",
        "pub const X: &str = include_str!(\"../../../other/x.txt\");\n",
    );
    let t2 = f.tasty_commit("read a file outside the crate");
    f.move_pin(&t2);
    f.commit("move the pin");
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "tasty-b reads other/x.txt outside its crate (crates/tasty-b/src/도움.rs)",
    );
}

/// A file name that git quotes cannot be resolved against its crate, so a line of it that
/// may read another file stops the check, also in a crate at the root of its repository.
#[test]
fn a_quoted_helper_name_reading_outside_its_crate_is_undecidable() {
    let f = PinFixture::new();
    f.root_crate_source(
        EXT_MANIFEST,
        &[
            (
                "src/a\"b.rs",
                "pub const D: &str = include_str!(\"../data.txt\");\n",
            ),
            ("data.txt", "1\n"),
        ],
    );
    f.ext_write("README.md", "ext, more\n");
    f.move_ext_pin();
    let r = f.check(&HEAD_RANGE);
    assert_undecidable_with(&r, "ext has a file \"src/a\\\"b.rs\" that may read outside");
    assert!(r.1.contains("git prints its name quoted"), "{}", r.1);
}

/// A comment line is no reference, so a quoted document that holds one does not stop the
/// check.
#[test]
fn a_commented_include_in_a_quoted_document_does_not_stop_the_check() {
    let f = PinFixture::new();
    f.root_crate_source(
        EXT_MANIFEST,
        &[(
            "docs/What \"stable\" means.md",
            "// include_str!(\"../data.txt\")\n",
        )],
    );
    f.ext_write("docs/other.md", "more\n");
    f.move_ext_pin();
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
}

// Git lookups of a pin move whose status the check reads. A stand-in fails one call of the
// shape a rule names and logs every call of that shape, so a test can say which call failed.

/// A git stand-in on PATH. Each rule `(label, pattern, nth, before)` counts the calls whose
/// arguments, as `" $* "`, match the shell case pattern `pattern`; the call numbered `nth`
/// runs the shell commands `before`, writes `zz-<label>-died-here` to stderr and exits 68.
/// Every counted call goes to the log as `<label> <n>: <arguments>`; the others reach git.
struct GitStub {
    dir: tempfile::TempDir,
}

impl GitStub {
    fn new(rules: &[(&str, &str, u32, &str)]) -> Self {
        let dir = tempfile::tempdir().expect("stub dir");
        let d = dir.path().display().to_string();
        let mut body = String::from("#!/bin/sh\n");
        for (i, (label, pattern, nth, before)) in rules.iter().enumerate() {
            body.push_str(&format!(
                "case \" $* \" in {pattern})\n    n=$(( $(cat \"{d}/n.{i}\" 2>/dev/null || echo 0) + 1 ))\n    echo \"$n\" > \"{d}/n.{i}\"\n    printf '%s %s: %s\\n' '{label}' \"$n\" \"$*\" >> \"{d}/calls\"\n    if [ \"$n\" = {nth} ]; then {before}\n        echo zz-{label}-died-here >&2; exit 68\n    fi ;;\nesac\n"
            ));
        }
        body.push_str(&format!("exec \"{}\" \"$@\"\n", real_git()));
        support::write_executable(&dir.path().join("git"), body).expect("write the stub");
        Self { dir }
    }

    /// The gate of `f` with this stand-in first on PATH.
    fn check(&self, f: &PinFixture) -> (i32, String) {
        let mut cmd = f.command(false);
        cmd.env("PATH", path_with(self.dir.path()));
        run(cmd, &HEAD_RANGE)
    }

    /// The calls the rules counted, one per line.
    fn calls(&self) -> String {
        fs::read_to_string(self.dir.path().join("calls")).unwrap_or_default()
    }
}

impl PinFixture {
    /// The full id of `rev` in the tasty repository.
    fn tasty_rev(&self, rev: &str) -> String {
        git_out(&self.tasty, &["rev-parse", rev])
    }
}

/// Exit 2 with `what`, the mark of `label` and its failed call `nth` in the log, whose
/// arguments hold `shape`.
fn assert_stub_stop(
    r: &(i32, String),
    stub: &GitStub,
    label: &str,
    nth: u32,
    shape: &str,
    what: &str,
) {
    let (code, text) = r;
    let calls = stub.calls();
    let failed = calls
        .lines()
        .find(|l| l.starts_with(&format!("{label} {nth}: ")))
        .unwrap_or("");
    assert!(
        *code == 2
            && text.contains(what)
            && text.contains(&format!("zz-{label}-died-here"))
            && failed.contains(shape),
        "want exit 2 with {what:?} after the failed call {label} {nth} ({shape:?}), got exit {code}:\n{text}\ncalls:\n{calls}"
    );
}

const NESTED_MANIFEST: &str =
    "[package]\nname = \"nested\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
const NESTED_OUTSIDE_BUILD: &str =
    "fn main() {\n    println!(\"cargo:rerun-if-changed=../outside.txt\");\n}\n";

/// The lookup of the manifest next to the build script that a crate names (`build =
/// "nested/build.rs"`) is not taken as no manifest when git cannot do it. The stand-in fails
/// the first lookup of that manifest, as `cat-file -e` before and as a tree entry now; read
/// as missing, the path of the build script would be resolved from the nested package.
#[test]
fn a_failed_manifest_lookup_next_to_a_named_build_script_is_undecidable() {
    let f = PinFixture::tasty_moved_twice(
        &[
            (
                "crates/tasty-b/Cargo.toml",
                "[package]\nname = \"tasty-b\"\nversion = \"0.1.0\"\nedition = \"2021\"\nbuild = \"nested/build.rs\"\n",
            ),
            ("crates/tasty-b/nested/Cargo.toml", NESTED_MANIFEST),
            ("crates/tasty-b/nested/build.rs", NESTED_OUTSIDE_BUILD),
            ("crates/outside.txt", "one\n"),
        ],
        &[("crates/outside.txt", "two\n")],
    );
    let new = f.tasty_rev("HEAD");
    let m = "crates/tasty-b/nested/Cargo.toml";
    let stub = GitStub::new(&[(
        "manifest",
        &format!("*\" cat-file -e {new}:{m} \"|*\" ls-tree -z --full-tree {new} -- {m} \""),
        1,
        "",
    )]);
    assert_stub_stop(
        &stub.check(&f),
        &stub,
        "manifest",
        1,
        &format!("ls-tree -z --full-tree {new} -- {m}"),
        &format!("cannot read the tree entry of {m} at "),
    );
}

/// A failed lookup of a part with the name of the key of a directive, in a string read as a
/// path, stops the check: the stand-in fails the lookup of that part at the new pin, which
/// runs in a command substitution. Read as no entry, the part and the .. step after it would
/// be left out and the pin move judged.
#[test]
fn a_failed_lookup_of_a_key_part_is_undecidable() {
    let f = PinFixture::tasty_moved_twice(
        &[
            ("crates/outside.txt", "one\n"),
            (
                "crates/tasty-b/build.rs",
                "fn main() {\n    println!(\"cargo:rerun-if-changed =scratch/../local.txt\");\n}\n",
            ),
            ("crates/tasty-b/scratch/keep", "keep\n"),
            ("crates/tasty-b/local.txt", "local\n"),
        ],
        &[("crates/outside.txt", "two\n")],
    );
    let new = f.tasty_rev("HEAD");
    let m = "crates/tasty-b/cargo:rerun-if-changed =scratch";
    let stub = GitStub::new(&[(
        "key",
        &format!("*\" ls-tree -z --full-tree {new} -- {m} \"*"),
        1,
        "",
    )]);
    assert_stub_stop(
        &stub.check(&f),
        &stub,
        "key",
        1,
        &format!("ls-tree -z --full-tree {new} -- {m}"),
        &format!("cannot read the tree entry of {m} at "),
    );
}

/// The same for the lookup that follows the links of a build script another package
/// declares (tree_real_path, also in a command substitution): the stand-in fails the lookup
/// of the directory link on its way.
#[test]
fn a_failed_lookup_on_the_way_to_a_declared_build_script_is_undecidable() {
    let f = PinFixture::tasty_moved_twice_with_links(
        &[
            ("crates/outside.txt", "one\n"),
            (
                "crates/tasty-b/owner/Cargo.toml",
                "[package]\nname = \"owner\"\nversion = \"0.1.0\"\nedition = \"2021\"\nbuild = \"gen/other.rs\"\n",
            ),
            ("crates/tasty-b/shared/other.rs", "fn main() {}\n"),
            ("crates/tasty-b/build.rs", "include!(\"inc.rs\");\n"),
            ("crates/tasty-b/inc.rs", "fn main() {}\n"),
        ],
        &[("crates/tasty-b/owner/gen", "../shared")],
        &[("crates/outside.txt", "two\n")],
    );
    let new = f.tasty_rev("HEAD");
    let m = "crates/tasty-b/owner/gen";
    let stub = GitStub::new(&[(
        "link",
        &format!("*\" ls-tree -z --full-tree {new} -- {m} \"*"),
        1,
        "",
    )]);
    assert_stub_stop(
        &stub.check(&f),
        &stub,
        "link",
        1,
        &format!("ls-tree -z --full-tree {new} -- {m}"),
        &format!("cannot read the tree entry of {m} at "),
    );
}

/// The same for the manifest next to a build.rs whose rerun-if-changed path is read: the
/// crate names no build script, so the first lookup of the nested manifest is the one that
/// picks the package the path is read from. Read as missing, ../outside.txt would be read
/// from the crate and stop the check with another reason.
#[test]
fn a_failed_manifest_lookup_next_to_a_build_rs_with_a_directive_is_undecidable() {
    let f = PinFixture::tasty_moved_twice(
        &[
            ("crates/tasty-b/nested/Cargo.toml", NESTED_MANIFEST),
            ("crates/tasty-b/nested/build.rs", NESTED_OUTSIDE_BUILD),
            ("crates/outside.txt", "one\n"),
        ],
        &[("crates/outside.txt", "two\n")],
    );
    let new = f.tasty_rev("HEAD");
    let m = "crates/tasty-b/nested/Cargo.toml";
    let stub = GitStub::new(&[(
        "manifest",
        &format!("*\" cat-file -e {new}:{m} \"|*\" ls-tree -z --full-tree {new} -- {m} \""),
        1,
        "",
    )]);
    assert_stub_stop(
        &stub.check(&f),
        &stub,
        "manifest",
        1,
        &format!("ls-tree -z --full-tree {new} -- {m}"),
        &format!("cannot read the tree entry of {m} at "),
    );
}

/// The text search for outside inputs is no search without matches when git cannot do it:
/// the stand-in fails that search, and only it sees the concat! below, which no include
/// call reads.
#[test]
fn a_failed_text_search_for_outside_inputs_is_undecidable() {
    let f = PinFixture::tasty_moved_twice(
        &[
            ("other/x.txt", "one\n"),
            (
                "crates/tasty-b/src/lib.rs",
                &format!("pub const P: &str = concat!(\"../../../other/x.txt\");\n{TASTY_B_FN}"),
            ),
        ],
        &[("other/x.txt", "two\n")],
    );
    let new = f.tasty_rev("HEAD");
    let stub = GitStub::new(&[(
        "search",
        &format!("*\" grep -nE \"*\" {new} -- crates/tasty-b \"*"),
        1,
        "",
    )]);
    assert_stub_stop(
        &stub.check(&f),
        &stub,
        "search",
        1,
        &format!("{new} -- crates/tasty-b "),
        "cannot search the sources of tasty-b at ",
    );
}

/// A manifest whose [workspace.metadata] holds the text of another package section, with
/// the name of tasty-b, then a change of tasty-b.
fn tasty_b_with_a_bait_manifest() -> PinFixture {
    PinFixture::tasty_moved_twice(
        &[(
            "fixture/Cargo.toml",
            "[workspace]\n\n[workspace.metadata]\nnote = \"\"\"\n[package]\nname = \"tasty-b\"\nedition = \"2021\"\n\"\"\"\n",
        )],
        &[(
            "crates/tasty-b/src/lib.rs",
            "pub fn b() -> u32 {\n    3\n}\n",
        )],
    )
}

/// The list of manifests of a pin is not used when git gives only a part of it. The
/// stand-in writes the bait manifest and the manifests of the other packages, all but
/// that of tasty-b, and fails the list: of both commits (read as a list, that part would
/// find no other stop and compare the bait directory on both sides), of the new commit
/// only, and of the old commit only.
#[test]
fn a_manifest_list_that_git_gives_only_a_part_of_is_undecidable() {
    let f = tasty_b_with_a_bait_manifest();
    let new = f.tasty_rev("HEAD");
    let old = f.tasty_rev("HEAD^");
    let part = "printf 'fixture/Cargo.toml\\000crates/tasty-a/Cargo.toml\\000crates/tasty-i18n/Cargo.toml\\000'";
    let list = |label: &str, rev: &str| {
        (
            label.to_string(),
            format!("*\" ls-tree -r -z --name-only {rev} \""),
        )
    };
    let (ln, pn) = list("list-new", &new);
    let (lo, po) = list("list-old", &old);
    let mut failures = Vec::new();
    for (input, rules, label, rev) in [
        (
            "both lists",
            vec![
                (ln.as_str(), pn.as_str(), 1, part),
                (lo.as_str(), po.as_str(), 1, part),
            ],
            "list-new",
            &new,
        ),
        (
            "the new list",
            vec![(ln.as_str(), pn.as_str(), 1, part)],
            "list-new",
            &new,
        ),
        (
            "the old list",
            vec![(lo.as_str(), po.as_str(), 1, part)],
            "list-old",
            &old,
        ),
    ] {
        let stub = GitStub::new(&rules);
        let r = stub.check(&f);
        let what = format!("at {}.", &rev[..8]);
        let failed = stub
            .calls()
            .lines()
            .any(|l| l.starts_with(&format!("{label} 1: ")));
        if !(r.0 == 2
            && r.1.contains("cannot list the files of ")
            && r.1.contains(&what)
            && r.1.contains(&format!("zz-{label}-died-here"))
            && failed)
        {
            failures.push(format!(
                "{input}: want exit 2, the list of {label} failed, got exit {}:\n{}\ncalls:\n{}",
                r.0,
                r.1,
                stub.calls()
            ));
        }
    }
    assert_cases(failures);
}

/// tasty-b inherits its description from the root [workspace.package], whose description
/// is the only change.
fn tasty_b_with_an_inherited_change() -> PinFixture {
    let root = |d: &str| {
        format!(
            "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n\n[workspace.package]\ndescription = \"{d}\"\n"
        )
    };
    PinFixture::tasty_moved_twice(
        &[
            ("Cargo.toml", &root("one")),
            (
                "crates/tasty-b/Cargo.toml",
                "[package]\nname = \"tasty-b\"\nversion = \"0.1.0\"\nedition = \"2021\"\ndescription.workspace = true\n",
            ),
        ],
        &[("Cargo.toml", &root("two"))],
    )
}

/// The root manifest that the inherited sources are read from is no empty manifest when git
/// cannot look it up or read it. The list of manifests reads it first, so the stand-in lets
/// that read through and fails the read for the inherited sources: on both commits (read as
/// empty, both sides would be the same), the tree entry of the new commit, the read of the
/// new commit after that entry, and the read of the old commit.
#[test]
fn a_root_manifest_that_git_cannot_read_for_the_inherited_sources_is_undecidable() {
    let f = tasty_b_with_an_inherited_change();
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "the inherited change itself:\n{text}");
    let new = f.tasty_rev("HEAD");
    let old = f.tasty_rev("HEAD^");
    let show_new = format!("*\" show {new}:Cargo.toml \"");
    let show_old = format!("*\" show {old}:Cargo.toml \"");
    let entry_new = format!("*\" ls-tree -z --full-tree {new} -- Cargo.toml \"");
    let read = "cannot read the root Cargo.toml of ";
    let mut failures = Vec::new();
    for (input, rules, label, nth, what) in [
        (
            "both reads",
            vec![
                ("show-old", show_old.as_str(), 2, ""),
                ("show-new", show_new.as_str(), 2, ""),
            ],
            "show-old",
            2,
            read,
        ),
        (
            "the tree entry of the new commit",
            vec![("entry-new", entry_new.as_str(), 1, "")],
            "entry-new",
            1,
            "cannot read the tree entry of Cargo.toml at ",
        ),
        (
            "the read of the new commit",
            vec![("show-new", show_new.as_str(), 2, "")],
            "show-new",
            2,
            read,
        ),
        (
            "the read of the old commit",
            vec![("show-old", show_old.as_str(), 2, "")],
            "show-old",
            2,
            read,
        ),
    ] {
        let stub = GitStub::new(&rules);
        let r = stub.check(&f);
        let failed = stub
            .calls()
            .lines()
            .any(|l| l.starts_with(&format!("{label} {nth}: ")));
        if !(r.0 == 2
            && r.1.contains(what)
            && r.1.contains(&format!("zz-{label}-died-here"))
            && failed)
        {
            failures.push(format!(
                "{input}: want exit 2 with {what:?} after {label} {nth}, got exit {}:\n{}\ncalls:\n{}",
                r.0,
                r.1,
                stub.calls()
            ));
        }
    }
    assert_cases(failures);
}

/// tasty-b with the manifest `manifest` and the files `extra`, then a change of its code:
/// the exit and output of the gate.
fn tasty_b_code_change_with(extra: &[(&str, &str)], manifest: &str) -> (i32, String) {
    let mut files = vec![("crates/tasty-b/Cargo.toml", manifest)];
    files.extend_from_slice(extra);
    let f = PinFixture::tasty_moved_twice(
        &files,
        &[(
            "crates/tasty-b/src/lib.rs",
            "pub fn b() -> u32 {\n    3\n}\n",
        )],
    );
    f.check(&HEAD_RANGE)
}

/// Exit 1 with beta flagged for its changed code.
fn beta_code_flagged((code, text): &(i32, String)) -> bool {
    *code == 1 && text.contains("changed: crates/tasty-b/src/lib.rs")
}

/// The package name is read as TOML: a table name with blanks, a comment or quotes, and a
/// name in single quotes name the package as `[package]` and double quotes do.
#[test]
fn a_package_name_written_in_another_legal_form_is_found() {
    let rest = "version = \"0.1.0\"\nedition = \"2021\"\n";
    let mut failures = Vec::new();
    for (label, manifest) in [
        (
            "blanks in the table name",
            format!("[ package ]\nname = \"tasty-b\"\n{rest}"),
        ),
        (
            "a comment after the table name",
            format!("[package] # c\nname = \"tasty-b\"\n{rest}"),
        ),
        (
            "a quoted table name",
            format!("[\"package\"]\nname = \"tasty-b\"\n{rest}"),
        ),
        (
            "a literal string",
            format!("[package]\nname = 'tasty-b'\n{rest}"),
        ),
    ] {
        let r = tasty_b_code_change_with(&[], &manifest);
        if !beta_code_flagged(&r) {
            failures.push(format!(
                "{label}: want exit 1 with beta flagged, got exit {}:\n{}",
                r.0, r.1
            ));
        }
    }
    assert_cases(failures);
}

/// The text of a package section inside a multi-line string of another manifest is no
/// package: next to the real tasty-b it is no second manifest of the name, and next to a
/// tasty-b whose table name has a comment it does not take the place of tasty-b, which
/// would compare the directory of the bait instead.
#[test]
fn a_package_section_in_the_text_of_another_manifest_is_no_package() {
    let bait = (
        "fixture/Cargo.toml",
        "[workspace]\n\n[workspace.metadata]\nnote = \"\"\"\n[package]\nname = \"tasty-b\"\nedition = \"2021\"\n\"\"\"\n",
    );
    let rest = "name = \"tasty-b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let mut failures = Vec::new();
    for (label, head) in [
        ("[package]", "[package]"),
        ("[package] # note", "[package] # note"),
    ] {
        let r = tasty_b_code_change_with(&[bait], &format!("{head}\n{rest}"));
        if !beta_code_flagged(&r) {
            failures.push(format!(
                "{label}: want exit 1 with beta flagged, got exit {}:\n{}",
                r.0, r.1
            ));
        }
    }
    assert_cases(failures);
}

/// A manifest whose package name cannot be read (an escape, which is not decoded) may be the
/// package looked up, so it stops the lookup of the first package, tasty-a.
#[test]
fn a_manifest_whose_package_name_cannot_be_read_stops_the_lookup() {
    let r = tasty_b_code_change_with(
        &[
            (
                "vendor/odd/Cargo.toml",
                "[package]\nname = \"od\\u0064\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("vendor/odd/src/lib.rs", "pub fn o() {}\n"),
        ],
        "[package]\nname = \"tasty-b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    assert_undecidable_with(
        &r,
        "cannot read the package name of vendor/odd/Cargo.toml in file://",
    );
    assert!(r.1.contains("which may be tasty-a"), "{}", r.1);
}

/// A rerun-if-changed path that goes up from a link names what is above the target of the
/// link, not the directory the path seems to stay in: l/../x is x at the root here.
#[test]
fn a_build_directive_path_that_goes_up_from_a_link_is_undecidable() {
    let f = PinFixture::tasty_moved_twice_with_links(
        &[
            ("far/keep", "keep\n"),
            ("x", "one\n"),
            (
                "crates/tasty-b/build.rs",
                "fn main() {\n    println!(\"cargo:rerun-if-changed=l/../x\");\n}\n",
            ),
        ],
        &[("crates/tasty-b/l", "../../far")],
        &[("x", "two\n")],
    );
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "crates/tasty-b/build.rs reads crates/tasty-b/l/../x, a path that goes up from the link crates/tasty-b/l",
    );
}

/// Each `(label, build.rs body, exit)`: tasty-b with that build script, then a pin move that
/// changes only crates/outside.txt; exit 2 must name it as read outside the crate.
fn directive_cases(cases: &[(&str, String, i32)]) {
    let want = "tasty-b reads crates/outside.txt outside its crate (crates/tasty-b/build.rs)";
    let mut failures = Vec::new();
    for (label, build, code_want) in cases {
        let f = PinFixture::tasty_moved_twice(
            &[
                ("crates/outside.txt", "one\n"),
                ("crates/tasty-b/build.rs", build),
            ],
            &[("crates/outside.txt", "two\n")],
        );
        let (code, text) = f.check(&HEAD_RANGE);
        if code != *code_want || (*code_want == 2 && !text.contains(want)) {
            failures.push(format!(
                "{label}: want exit {code_want}, got exit {code}:\n{text}"
            ));
        }
    }
    assert_cases(failures);
}

fn build_main(call: &str) -> String {
    format!("fn main() {{\n    {call}\n}}\n")
}

/// A build directive with blanks between its name and the = is read, whether Cargo trims the
/// name or not: a space, a tab written as \t, \x09 or \u{9}, and a tab in a raw and in a
/// plain string.
#[test]
fn a_build_directive_with_blanks_before_the_equals_sign_is_read() {
    directive_cases(&[
        (
            "a space",
            build_main(r#"println!("cargo::rerun-if-changed =../outside.txt");"#),
            2,
        ),
        (
            "an escaped tab",
            build_main(r#"println!("cargo:rerun-if-changed\t=../outside.txt");"#),
            2,
        ),
        (
            "an escaped byte 0x09",
            build_main(r#"println!("cargo:rerun-if-changed\x09=../outside.txt");"#),
            2,
        ),
        (
            "an escaped U+0009",
            build_main(r#"println!("cargo:rerun-if-changed\u{9}=../outside.txt");"#),
            2,
        ),
        (
            "a tab in a raw string",
            build_main("println!(r\"cargo:rerun-if-changed\t=../outside.txt\");"),
            2,
        ),
        (
            "a tab in a plain string",
            build_main("println!(\"cargo:rerun-if-changed\t=../outside.txt\");"),
            2,
        ),
    ]);
}

/// The key with blanks in the value of another directive is no directive: a warning that
/// names it. Read as the path of a file, the string stays in the crate.
#[test]
fn a_warning_that_names_the_key_with_blanks_is_no_directive() {
    directive_cases(&[(
        "a warning",
        build_main(r#"println!("cargo::warning=see rerun-if-changed =../outside.txt");"#),
        0,
    )]);
}

/// A file whose only directive key with blanks sits on a line of a raw string without a
/// quote is read as Rust tokens: the text search sees no string on that line.
#[test]
fn a_directive_with_blanks_inside_a_multi_line_raw_string_is_read() {
    directive_cases(&[(
        "the middle line",
        "fn main() {\n    println!(r\"building\ncargo::rerun-if-changed =../outside.txt\ndone\");\n}\n"
            .to_string(),
        2,
    )]);
}

/// A key with blanks before a directive that a format brace may start does not hide that
/// directive: rerun-if-changed= is read where it first comes.
#[test]
fn a_key_with_blanks_does_not_hide_a_later_directive() {
    directive_cases(&[(
        "a warning, then a brace",
        build_main(
            r#"println!("cargo::warning=rerun-if-changed ={}rerun-if-changed=../outside.txt", "\ncargo:");"#,
        ),
        2,
    )]);
}

/// The awk program RUST_SCAN_AWK of the gate script, as the script runs it.
fn rust_scan_awk() -> String {
    let src = fs::read_to_string(script()).expect("read the gate script");
    let head = "\nRUST_SCAN_AWK='";
    let start = src.find(head).expect("RUST_SCAN_AWK in the script") + head.len();
    let end = start
        + src[start..]
            .find("\n'\n")
            .expect("the end of RUST_SCAN_AWK");
    src[start..end].to_string()
}

/// The records RUST_SCAN_AWK gives for the Rust text `body` of `name`.
fn rust_scan(name: &str, body: &str) -> String {
    use std::io::Write;
    let mut child = Command::new("awk")
        .arg(rust_scan_awk())
        .env("RS_NAME", name)
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("run awk");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(body.as_bytes())
        .expect("write the Rust text");
    let out = child.wait_with_output().expect("wait for awk");
    assert!(out.status.success(), "awk failed");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A file path that holds the key with blanks is still read as a path: as the path of an
/// include argument, and as a string that holds the key only with blanks. Its value after
/// the key would stay in the crate. The tokens give both an arg record and a directive
/// record, whose string is the whole text.
#[test]
fn a_file_path_that_holds_the_key_with_blanks_is_read_as_a_path() {
    let lit = "../../outside/rerun-if-changed =data.txt";
    let line = format!("pub const X: &str = include_str!(concat!(\"{lit}\"));");
    let records = rust_scan("crates/tasty-b/src/lib.rs", &format!("{line}\n"));
    assert!(
        records.lines().any(|r| r
            .starts_with("arg\tinclude_str\tcrates/tasty-b/src/lib.rs\t0\t1\t")
            && r.contains(lit)),
        "no arg record:\n{records}"
    );
    assert!(
        records.lines().any(
            |r| r.starts_with("str\trerun\tcrates/tasty-b/src/lib.rs\t0\t1\t")
                && r.ends_with(&format!("\t0\t{lit}\tdata.txt"))
        ),
        "no directive record with the whole string:\n{records}"
    );
    let f = PinFixture::tasty_moved_twice(
        &[
            ("crates/outside/rerun-if-changed =data.txt", "one\n"),
            (
                "crates/tasty-b/src/lib.rs",
                &format!("{line}\n{TASTY_B_FN}"),
            ),
        ],
        &[("crates/outside/rerun-if-changed =data.txt", "two\n")],
    );
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "tasty-b reads crates/outside/rerun-if-changed =data.txt outside its crate (crates/tasty-b/src/lib.rs)",
    );
}

/// A string that holds the key only with blanks and that reads as a warning is still read
/// as a path: blanked out of its line as a directive string, it would otherwise not be read
/// at all.
#[test]
fn a_warning_string_that_holds_the_key_with_blanks_is_read_as_a_path() {
    let f = PinFixture::tasty_moved_twice(
        &[
            ("crates/outside/rerun-if-changed =data.txt", "one\n"),
            ("crates/tasty-b/cargo::warning=/keep", "keep\n"),
            (
                "crates/tasty-b/build.rs",
                "fn main() {\n    let file = concat!(\"cargo::warning=/../../outside/rerun-if-changed =data.txt\");\n    let _ = std::fs::read_to_string(file);\n}\n",
            ),
        ],
        &[("crates/outside/rerun-if-changed =data.txt", "two\n")],
    );
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "tasty-b reads crates/outside/rerun-if-changed =data.txt outside its crate (crates/tasty-b/build.rs)",
    );
}

/// A Rust file that git archive gives as a link to a target it leaves out (export-ignore) is
/// read through that link, as rustc reads it, not as the text of the link: the file it leads
/// to includes help.md, whose change counts.
#[test]
fn a_shipped_rust_link_to_an_export_ignored_target_is_read_through_the_link() {
    let f = PinFixture::tasty_moved_twice_with_links(
        &[
            (
                ".gitattributes",
                "crates/tasty-b/piece/chunk.inc export-ignore\n",
            ),
            (
                "crates/tasty-b/piece/chunk.inc",
                "pub const H: &str = include_str!(\"help.md\");\n",
            ),
            ("crates/tasty-b/src/help.md", "one\n"),
            (
                "crates/tasty-b/src/lib.rs",
                &format!("include!(\"body.rs\");\n{TASTY_B_FN}"),
            ),
        ],
        &[("crates/tasty-b/src/body.rs", "../piece/chunk.inc")],
        &[("crates/tasty-b/src/help.md", "two\n")],
    );
    let (code, text) = f.check(&HEAD_RANGE);
    assert!(
        code == 1 && text.contains("changed: crates/tasty-b/src/help.md"),
        "want exit 1 with help.md changed, got exit {code}:\n{text}"
    );
}

/// One input of outside_txt_cases: label, files, exit code, and the text for exit 2.
type OutsideCase<'a> = (&'a str, Vec<(&'a str, String)>, i32, &'a str);

/// Each `(label, files, exit, text)`: tasty with `files` and crates/outside.txt, then a pin
/// move that changes only crates/outside.txt; the gate must exit with `exit` and, for 2,
/// print `text`.
fn outside_txt_cases(cases: &[OutsideCase]) {
    let mut failures = Vec::new();
    for (label, files, code_want, want) in cases {
        let mut all: Vec<(&str, &str)> = vec![("crates/outside.txt", "one\n")];
        all.extend(files.iter().map(|(p, b)| (*p, b.as_str())));
        let f = PinFixture::tasty_moved_twice(&all, &[("crates/outside.txt", "two\n")]);
        let (code, text) = f.check(&HEAD_RANGE);
        if code != *code_want || (*code_want == 2 && !text.contains(want)) {
            failures.push(format!(
                "{label}: want exit {code_want} with {want:?}, got exit {code}:\n{text}"
            ));
        }
    }
    assert_cases(failures);
}

/// A nested package `dir` of tasty-b with its build.rs, which names crates/outside.txt.
fn nested_package_at(dir: &str) -> Vec<(String, String)> {
    vec![
        (
            format!("crates/tasty-b/{dir}/Cargo.toml"),
            NESTED_MANIFEST.to_string(),
        ),
        (
            format!("crates/tasty-b/{dir}/build.rs"),
            NESTED_OUTSIDE_BUILD.to_string(),
        ),
    ]
}

/// An input of the #[path] build script test with its files owned: label, files, text.
type OwnedCase<'a> = (&'a str, Vec<(String, String)>, String);

/// The build script of a nested package used as a module of the build script of tasty-b
/// through #[path] is undecidable, as through include!: at the top, with r#path, inside an
/// inline module and with a visibility, below an inline module with its own #[path], and
/// with a raw identifier as the module name (r#pub is a name, not a visibility).
#[test]
fn a_nested_build_script_used_through_a_path_module_is_undecidable() {
    let mut cases = Vec::new();
    for (label, build, dir) in [
        (
            "at the top",
            "#[path = \"nested/build.rs\"]\nmod worker;\nfn main() {}\n",
            "nested",
        ),
        (
            "r#path",
            "#[r#path = \"nested/build.rs\"]\nmod worker;\nfn main() {}\n",
            "nested",
        ),
        (
            "a raw module name",
            "#[path = \"nested/build.rs\"]\nmod r#pub;\nfn main() {\n    r#pub::emit();\n}\n",
            "nested",
        ),
        (
            "inside an inline module",
            "mod outer {\n    #[path = \"nested/build.rs\"]\n    pub(crate) mod worker;\n}\nfn main() {}\n",
            "outer/nested",
        ),
        (
            "below an inline module with a path",
            "#[path = \"elsewhere\"]\nmod outer {\n    mod inner {\n        #[path = \"build.rs\"]\n        pub mod child;\n    }\n}\nfn main() {}\n",
            "elsewhere/inner",
        ),
    ] {
        cases.push((label, build, dir));
    }
    let owned: Vec<OwnedCase> = cases
        .iter()
        .map(|(label, build, dir)| {
            let mut files = nested_package_at(dir);
            files.push(("crates/tasty-b/build.rs".to_string(), build.to_string()));
            (
                *label,
                files,
                format!(
                    "tasty-b uses crates/tasty-b/{dir}/build.rs, the build script of another package \
                     (crates/tasty-b/{dir}/Cargo.toml), as a source through #[path]"
                ),
            )
        })
        .collect();
    let refs: Vec<OutsideCase> = owned
        .iter()
        .map(|(label, files, want)| {
            (
                *label,
                files.iter().map(|(p, b)| (p.as_str(), b.clone())).collect(),
                2,
                want.as_str(),
            )
        })
        .collect();
    outside_txt_cases(&refs);
}

/// leaf.inc reads crates/outside.txt, `up` directories up, with the call name and the path
/// on two lines, so that only the module it is read as finds it.
fn outside_leaf(up: usize) -> String {
    format!(
        "pub const X: &str = include_str!(\n    \"{}outside.txt\"\n);\n",
        "../".repeat(up)
    )
}

const HARMLESS_LEAF: &str = "pub const X: &str = \"\";\n";
const OUTSIDE_TXT: &str = "tasty-b reads crates/outside.txt outside its crate";

/// The file of a #[path] module inside inline modules depends on the file it is declared
/// in: a mod.rs, a file that is no mod.rs (below the directory of its stem), and a file
/// opened through #[path] add the levels to their own directory; an explicit path on the
/// outermost level starts from the directory of the file, and one below a plain level does
/// not. Each input has one file at the place it names; the controls have a harmless file
/// there and one that reads outside at the place a wrong rule would name, also for a file
/// that is read on its own before a #[path] opens it.
#[test]
fn a_path_module_inside_inline_modules_is_read_where_rustc_reads_it() {
    let chain = "mod outer {\n    mod inner {\n        #[path = \"leaf.inc\"]\n        mod child;\n    }\n}\n";
    let lib = |body: &str| ("crates/tasty-b/src/lib.rs", format!("{body}{TASTY_B_FN}"));
    let s = |p: &'static str, b: &str| (p, b.to_string());
    let explicit_first = "#[path = \"elsewhere\"]\npub(crate) mod outer {\n    pub(in crate) mod inner {\n        #[r#path = \"leaf.inc\"]\n        pub(super) mod child;\n    }\n}\n";
    let below_plain = "mod wrapper {\n    #[path = \"elsewhere\"]\n    mod outer {\n        mod inner {\n            #[path = \"leaf.inc\"]\n            mod child;\n        }\n    }\n}\n";
    outside_txt_cases(&[
        (
            "a mod.rs",
            vec![
                lib("mod mod_dir;\n"),
                s("crates/tasty-b/src/mod_dir/mod.rs", chain),
                (
                    "crates/tasty-b/src/mod_dir/outer/inner/leaf.inc",
                    outside_leaf(5),
                ),
            ],
            2,
            OUTSIDE_TXT,
        ),
        (
            "a file that is no mod.rs",
            vec![
                lib("mod foo;\n"),
                s("crates/tasty-b/src/foo.rs", chain),
                (
                    "crates/tasty-b/src/foo/outer/inner/leaf.inc",
                    outside_leaf(5),
                ),
            ],
            2,
            OUTSIDE_TXT,
        ),
        (
            "a file opened through #[path]",
            vec![
                lib("#[path = \"custom.inc\"]\nmod container;\n"),
                s("crates/tasty-b/src/custom.inc", chain),
                ("crates/tasty-b/src/outer/inner/leaf.inc", outside_leaf(4)),
            ],
            2,
            OUTSIDE_TXT,
        ),
        (
            "a file opened through #[path], not below its stem",
            vec![
                lib("#[path = \"custom.inc\"]\nmod container;\n"),
                s("crates/tasty-b/src/custom.inc", chain),
                s("crates/tasty-b/src/outer/inner/leaf.inc", HARMLESS_LEAF),
                (
                    "crates/tasty-b/src/custom/outer/inner/leaf.inc",
                    outside_leaf(5),
                ),
            ],
            0,
            "",
        ),
        (
            "an explicit path on the outermost level, not below the stem",
            vec![
                lib("mod foo;\n"),
                s("crates/tasty-b/src/foo.rs", explicit_first),
                s("crates/tasty-b/src/elsewhere/inner/leaf.inc", HARMLESS_LEAF),
                (
                    "crates/tasty-b/src/foo/elsewhere/inner/leaf.inc",
                    outside_leaf(5),
                ),
            ],
            0,
            "",
        ),
        (
            "an explicit path below a plain level",
            vec![
                lib("mod foo;\n"),
                s("crates/tasty-b/src/foo.rs", below_plain),
                (
                    "crates/tasty-b/src/foo/wrapper/elsewhere/inner/leaf.inc",
                    outside_leaf(6),
                ),
            ],
            2,
            OUTSIDE_TXT,
        ),
        (
            "a file read on its own and opened through #[path]",
            vec![
                lib("#[path = \"custom.rs\"]\nmod container;\n"),
                s(
                    "crates/tasty-b/src/custom.rs",
                    "mod outer {\n    #[path = \"leaf.inc\"]\n    mod child;\n}\n",
                ),
                s("crates/tasty-b/src/outer/leaf.inc", HARMLESS_LEAF),
                ("crates/tasty-b/src/custom/outer/leaf.inc", outside_leaf(4)),
            ],
            0,
            "",
        ),
    ]);
}

/// A file is a mod-rs file only when every way it is opened makes it one: opened through
/// #[path] and as a plain module, also from a file that only declares the plain module, it
/// keeps the place below its stem. A #[path] that the reading meets late, in a file it reaches
/// through another #[path], still makes the file it opens a mod-rs file. A plain module
/// inside an inline module with a #[path] opens the file there, as a #[path] module would,
/// not one below the stem, so another file there stays a mod-rs file.
#[test]
fn a_path_module_file_is_judged_by_every_way_it_is_opened() {
    let lib = |body: &str| ("crates/tasty-b/src/lib.rs", format!("{body}{TASTY_B_FN}"));
    let s = |p: &'static str, b: &str| (p, b.to_string());
    let custom = "mod outer {\n    #[path = \"leaf.inc\"]\n    pub(super) mod child;\n}\n";
    // lib.rs opens src/wrapped/candidate/item.rs through #[path] and wrapped.rs; the plain
    // module of wrapped.rs is src/candidate/item.rs. `real` is the leaf the alias reads,
    // `wrong` the one below the stem of the alias.
    let explicit_plain = |real: &str, wrong: String| {
        vec![
            lib("#[path = \"wrapped/candidate/item.rs\"]\nmod alias;\nmod wrapped;\n"),
            s(
                "crates/tasty-b/src/wrapped.rs",
                "#[path = \"candidate\"]\nmod outer {\n    pub(super) mod item;\n}\n",
            ),
            s("crates/tasty-b/src/candidate/item.rs", HARMLESS_LEAF),
            s(
                "crates/tasty-b/src/wrapped/candidate/item.rs",
                "mod nested {\n    #[path = \"leaf.inc\"]\n    pub(super) mod child;\n}\n",
            ),
            s("crates/tasty-b/src/wrapped/candidate/nested/leaf.inc", real),
            (
                "crates/tasty-b/src/wrapped/candidate/item/nested/leaf.inc",
                wrong,
            ),
        ]
    };
    outside_txt_cases(&[
        (
            "opened through #[path] and as a plain module",
            vec![
                lib("#[path = \"custom.rs\"]\nmod alias;\nmod custom;\n"),
                s("crates/tasty-b/src/custom.rs", custom),
                s("crates/tasty-b/src/outer/leaf.inc", HARMLESS_LEAF),
                ("crates/tasty-b/src/custom/outer/leaf.inc", outside_leaf(4)),
            ],
            2,
            OUTSIDE_TXT,
        ),
        (
            "a plain module in a file without #[path]",
            vec![
                lib("#[path = \"custom.rs\"]\nmod alias;\n"),
                s("crates/tasty-b/src/main.rs", "mod custom;\nfn main() {}\n"),
                s("crates/tasty-b/src/custom.rs", custom),
                s("crates/tasty-b/src/outer/leaf.inc", HARMLESS_LEAF),
                ("crates/tasty-b/src/custom/outer/leaf.inc", outside_leaf(4)),
            ],
            2,
            OUTSIDE_TXT,
        ),
        (
            "a plain module below an explicit inline path",
            explicit_plain(HARMLESS_LEAF, outside_leaf(6)),
            0,
            "",
        ),
        (
            "a plain module below an explicit inline path, the file that is read",
            explicit_plain(&outside_leaf(5), HARMLESS_LEAF.to_string()),
            2,
            OUTSIDE_TXT,
        ),
        (
            "a #[path] met late",
            vec![
                lib("mod z;\n"),
                s(
                    "crates/tasty-b/src/z.rs",
                    "mod outer {\n    #[path = \"leaf.inc\"]\n    mod child;\n}\n",
                ),
                s(
                    "crates/tasty-b/src/z/outer/leaf.inc",
                    "#[path = \"../../a.rs\"]\nmod a;\n",
                ),
                s(
                    "crates/tasty-b/src/a.rs",
                    "mod outer {\n    #[path = \"a_leaf.inc\"]\n    mod child;\n}\n",
                ),
                s("crates/tasty-b/src/outer/a_leaf.inc", HARMLESS_LEAF),
                ("crates/tasty-b/src/a/outer/a_leaf.inc", outside_leaf(4)),
            ],
            0,
            "",
        ),
    ]);
}

/// A #[path] module file outside the crate is an outside input; a module file named
/// build.rs without a manifest next to it is an ordinary source.
#[test]
fn a_path_module_outside_its_crate_is_undecidable() {
    outside_txt_cases(&[
        (
            "outside",
            vec![
                (
                    "crates/tasty-b/src/lib.rs",
                    format!("#[path = \"../../outside/x.rs\"]\nmod x;\n{TASTY_B_FN}"),
                ),
                ("crates/outside/x.rs", "pub fn x() {}\n".to_string()),
            ],
            2,
            "tasty-b reads crates/outside/x.rs outside its crate (crates/tasty-b/src/lib.rs)",
        ),
        (
            "a build.rs without a manifest",
            vec![
                (
                    "crates/tasty-b/src/lib.rs",
                    format!("#[path = \"tools/build.rs\"]\nmod tools;\n{TASTY_B_FN}"),
                ),
                (
                    "crates/tasty-b/src/tools/build.rs",
                    "pub fn t() {}\n".to_string(),
                ),
            ],
            0,
            "",
        ),
    ]);
}

/// A file is read for its #[path] modules even when it does not name include; a #[path] of
/// an inline module that cannot be decoded leaves the file of the modules below it unknown.
#[test]
fn a_path_module_is_read_in_any_file_and_an_unreadable_one_is_undecidable() {
    outside_txt_cases(&[
        (
            "no include in the file",
            vec![
                (
                    "crates/tasty-b/src/lib.rs",
                    format!("#[path = \"sub/leaf.inc\"]\nmod leaf;\n{TASTY_B_FN}"),
                ),
                ("crates/tasty-b/src/sub/leaf.inc", outside_leaf(3)),
            ],
            2,
            OUTSIDE_TXT,
        ),
        (
            "an inline module path that cannot be decoded",
            vec![(
                "crates/tasty-b/src/lib.rs",
                format!(
                    "#[path = \"\\u{{e9}}\"]\nmod outer {{\n    #[path = \"leaf.inc\"]\n    mod child;\n}}\n{TASTY_B_FN}"
                ),
            )],
            2,
            "cannot read the #[path] of a module in crates/tasty-b/src/lib.rs line ",
        ),
    ]);
}

const OTHER_RS_OUTSIDE: &str = "fn main() {\n    println!(\"cargo:rerun-if-changed={}\", \"../outside.txt\");\n    let _ = std::fs::read_to_string(\"../outside.txt\");\n}\n";

/// The build script that another package names with its build key, used as a source by the
/// build script of tasty-b, is undecidable as one named build.rs is: owned by a nested
/// package, by a package in a sibling directory, and by one that names it with dotted keys.
/// Text in a multi-line string that only looks like the key names no script, and neither
/// does a crate where no manifest has the key.
#[test]
fn a_source_that_another_package_names_as_its_build_script_is_undecidable() {
    let owner = |manifest: &str| {
        vec![
            ("crates/tasty-b/owner/Cargo.toml", manifest.to_string()),
            (
                "crates/tasty-b/shared/other.rs",
                OTHER_RS_OUTSIDE.to_string(),
            ),
            (
                "crates/tasty-b/build.rs",
                "include!(\"shared/other.rs\");\n".to_string(),
            ),
        ]
    };
    let sibling = "tasty-b uses crates/tasty-b/shared/other.rs, the build script of another package \
                   (crates/tasty-b/owner/Cargo.toml), as a source";
    outside_txt_cases(&[
        (
            "a nested owner",
            vec![
                (
                    "crates/tasty-b/nested/Cargo.toml",
                    format!("{NESTED_MANIFEST}build = \"other.rs\"\n"),
                ),
                (
                    "crates/tasty-b/nested/other.rs",
                    OTHER_RS_OUTSIDE.to_string(),
                ),
                (
                    "crates/tasty-b/build.rs",
                    "include!(\"nested/other.rs\");\n".to_string(),
                ),
            ],
            2,
            "tasty-b uses crates/tasty-b/nested/other.rs, the build script of another package \
             (crates/tasty-b/nested/Cargo.toml), as a source",
        ),
        (
            "a sibling owner",
            owner(
                "[package]\nname = \"owner\"\nversion = \"0.1.0\"\nedition = \"2021\"\nbuild = \"../shared/other.rs\"\n",
            ),
            2,
            sibling,
        ),
        (
            "a sibling owner with dotted keys",
            owner(
                "package.name = \"owner\"\npackage.version = \"0.1.0\"\npackage.edition = \"2021\"\npackage.build = \"../shared/other.rs\"\n",
            ),
            2,
            sibling,
        ),
        (
            "the key only in a multi-line string",
            owner(
                "[package]\nname = \"owner\"\nversion = \"0.1.0\"\nedition = \"2021\"\ndescription = \"\"\"\nbuild = \"../shared/other.rs\"\n\"\"\"\n",
            ),
            0,
            "",
        ),
        (
            "no build key",
            vec![
                (
                    "crates/tasty-b/shared/other.rs",
                    OTHER_RS_OUTSIDE.to_string(),
                ),
                (
                    "crates/tasty-b/build.rs",
                    "include!(\"shared/other.rs\");\n".to_string(),
                ),
            ],
            0,
            "",
        ),
    ]);
}

/// An include path that cannot be decoded stops the outside input check when its decoded
/// part climbs out of the directory of its file. The call name and the path are on two
/// lines, so that the text search does not stop the check first.
#[test]
fn an_include_path_that_cannot_be_read_and_climbs_out_is_undecidable() {
    let f = PinFixture::tasty_moved_twice(
        &[
            ("crates/\u{e9}/x.txt", "one\n"),
            (
                "crates/tasty-b/build.rs",
                "fn main() {\n    let _ = include_str!(\n        \"../\\u{e9}/x.txt\");\n}\n",
            ),
        ],
        &[("crates/\u{e9}/x.txt", "two\n")],
    );
    let got = f.check(&HEAD_RANGE);
    assert_undecidable_with(
        &got,
        "tasty-b has a include_str! in crates/tasty-b/build.rs line ",
    );
    assert_undecidable_with(&got, "whose path cannot be read (the escape \\u{e9})");
    assert_undecidable_with(&got, "and climbs out of its directory");
}

const ESCAPED_BUILD_RS: &str = "tasty-b includes a file in crates/tasty-b/build.rs line 1 \
    whose path cannot be read (the escape \\n) and may be the build script of another package";

/// An include! path that cannot be decoded and ends in build.rs may name the build script
/// of another package, so it stops the check.
#[test]
fn an_include_path_that_cannot_be_read_and_ends_in_build_rs_is_undecidable() {
    let mut files = nested_package_at("nested");
    files.push((
        "crates/tasty-b/build.rs".to_string(),
        "include!(\"nested\\n/build.rs\");\n".to_string(),
    ));
    let files: Vec<(&str, String)> = files.iter().map(|(p, b)| (p.as_str(), b.clone())).collect();
    outside_txt_cases(&[("an escaped line break", files, 2, ESCAPED_BUILD_RS)]);
}

/// A string that holds the key of a build directive is read as a path too, but only for
/// the outside check: the key is no directory, so the .. step after it is no step up from
/// a link. The listed lang/ of tasty-i18n is judged, with the key with blanks in build.rs
/// and with the plain key in a text line of another file, as with the plain key and an
/// include. A directive value that goes up from a tracked directory of its crate passes,
/// also when a tracked file has the name of the key part of the same string read as a path.
#[test]
fn the_key_of_a_directive_read_as_a_path_is_no_directory() {
    let mut failures = Vec::new();
    for (label, path, body) in [
        (
            "the key with blanks in build.rs",
            "crates/tasty-i18n/build.rs",
            "fn main() {\n    println!(\"cargo::rerun-if-changed =../../lang/en.toml\");\n}\n",
        ),
        (
            "the plain key in a text line",
            "crates/tasty-i18n/README.md",
            "    println!(\"cargo:rerun-if-changed=../../lang/en.toml\");\n",
        ),
        (
            "the plain key in build.rs",
            "crates/tasty-i18n/build.rs",
            "fn main() {\n    println!(\"cargo::rerun-if-changed=../../lang/en.toml\");\n}\n",
        ),
        (
            "an include in a text line",
            "crates/tasty-i18n/README.md",
            "    include_str!(\"../../lang/en.toml\");\n",
        ),
    ] {
        let f = PinFixture::tasty_moved_twice(&[(path, body)], &[("lang/en.toml", "x = 2\n")]);
        let (code, text) = f.check(&HEAD_RANGE);
        // reasons_of stops on a text without the violation of alpha, so it is looked for
        // first.
        let judged = code == 1
            && text.contains("crates/tasty-plugin-alpha: shipped content changed")
            && reasons_of(&text, "alpha")
                .iter()
                .any(|r| r.starts_with("tasty-i18n ") && r.contains("lang/en.toml"));
        if code != 1 || !judged {
            failures.push(format!(
                "{label}: want exit 1 with lang/en.toml of tasty-i18n, got exit {code}:\n{text}"
            ));
        }
    }
    // The second time a regular file has the name of the key part; a .. step goes up from
    // no file, so the path read from the string stays as it is.
    for (label, file) in [
        ("a value that goes up from a tracked directory", None),
        (
            "the same with a file named like the key",
            Some("crates/tasty-b/cargo:rerun-if-changed =scratch"),
        ),
    ] {
        let mut files = vec![
            ("crates/outside.txt", "one\n"),
            (
                "crates/tasty-b/build.rs",
                "fn main() {\n    println!(\"cargo:rerun-if-changed =scratch/../local.txt\");\n}\n",
            ),
            ("crates/tasty-b/scratch/keep", "keep\n"),
            ("crates/tasty-b/local.txt", "local\n"),
        ];
        files.extend(file.map(|p| (p, "file\n")));
        let f = PinFixture::tasty_moved_twice(&files, &[("crates/outside.txt", "two\n")]);
        let (code, text) = f.check(&HEAD_RANGE);
        if code != 0 {
            failures.push(format!("{label}: want exit 0, got exit {code}:\n{text}"));
        }
    }
    assert_cases(failures);
}

/// A string read as a path goes through the link steps, also when it is no directive: a
/// concat! that goes up from a link, a string whose .. step before the key of a directive
/// goes up from one, and links whose names hold the name of the key, also with an = after
/// it, also below a directory link, where git has no entry for them. Only a part that holds
/// the key, in a directory that git finds without a link, and that the tree has not got is
/// no directory; the tracked tag/ keeps the same string read as a directive value from
/// stopping. A part with the name of the key and no = that the tree has not got is a step
/// that the build may make.
#[test]
fn a_path_read_from_a_string_that_goes_up_from_a_link_is_undecidable() {
    let concat = |link: &str| {
        format!("pub const X: &str = include_str!(concat!(\"{link}/../\", \"x.txt\"));\n")
    };
    let at = |link: &str| format!("crates/tasty-b/src/{link}");
    let up_from_link = |link: &str| format!("a path that goes up from the link {}", at(link));
    let src_link = |link: &str| vec![(at(link), "../../../other/sub".to_string())];
    // <first>/<name> through the directory link <first>, as the system reads it.
    let below = |first: &str, name: &str| {
        format!(
            "a path that goes up from {}, which is below the link {}",
            at(&format!("{first}/{name}")),
            at(first)
        )
    };
    let in_dl = |name: &str| {
        vec![
            (at("dl"), "../d".to_string()),
            (
                format!("crates/tasty-b/d/{name}"),
                "../../../other/sub".to_string(),
            ),
        ]
    };
    let in_outer = |name: &str| {
        vec![
            (at("outer"), "../../../other".to_string()),
            (format!("other/{name}"), "deep/sub".to_string()),
        ]
    };
    let mut failures = Vec::new();
    for (label, lib, links, want) in [
        (
            "a concat! with no key",
            concat("link"),
            src_link("link"),
            up_from_link("link"),
        ),
        (
            "a .. step before the key",
            "pub const X: &str = \"link/../cargo:rerun-if-changed =x.txt\";\n".to_string(),
            src_link("link"),
            up_from_link("link"),
        ),
        (
            "a link named after the key",
            concat("rerun-if-changed-link"),
            src_link("rerun-if-changed-link"),
            up_from_link("rerun-if-changed-link"),
        ),
        (
            "a link named like a key and its value",
            concat("cache-rerun-if-changed=tag"),
            src_link("cache-rerun-if-changed=tag"),
            up_from_link("cache-rerun-if-changed=tag"),
        ),
        (
            "a link named like a directive",
            concat("cargo:rerun-if-changed=tag"),
            src_link("cargo:rerun-if-changed=tag"),
            up_from_link("cargo:rerun-if-changed=tag"),
        ),
        (
            "a link named like a key and its value below a directory link",
            concat("dl/cache-rerun-if-changed=tag"),
            in_dl("cache-rerun-if-changed=tag"),
            below("dl", "cache-rerun-if-changed=tag"),
        ),
        (
            "a link named like a directive below a directory link",
            concat("dl/cargo:rerun-if-changed=tag"),
            in_dl("cargo:rerun-if-changed=tag"),
            below("dl", "cargo:rerun-if-changed=tag"),
        ),
        (
            "a plain link below a directory link",
            concat("dl/plain"),
            in_dl("plain"),
            below("dl", "plain"),
        ),
        (
            "a link named like a key and its value below a link out of the crate",
            concat("outer/cache-rerun-if-changed=tag"),
            in_outer("cache-rerun-if-changed=tag"),
            below("outer", "cache-rerun-if-changed=tag"),
        ),
        (
            "a link named after the key below a link out of the crate",
            concat("outer/rerun-if-changed-link"),
            in_outer("rerun-if-changed-link"),
            below("outer", "rerun-if-changed-link"),
        ),
        (
            "an untracked part named after the key",
            concat("rerun-if-changed-dir"),
            Vec::new(),
            format!(
                "a path that goes up from {}, which is no directory of the tree",
                at("rerun-if-changed-dir")
            ),
        ),
    ] {
        let links: Vec<(&str, &str)> = links
            .iter()
            .map(|(p, t)| (p.as_str(), t.as_str()))
            .collect();
        let f = PinFixture::tasty_moved_twice_with_links(
            &[
                ("other/sub/keep", "keep\n"),
                ("other/x.txt", "one\n"),
                ("other/deep/sub/keep", "keep\n"),
                ("other/deep/x.txt", "one\n"),
                ("crates/tasty-b/d/keep", "keep\n"),
                ("crates/tasty-b/tag/keep", "keep\n"),
                ("crates/tasty-b/src/lib.rs", &format!("{lib}{TASTY_B_FN}")),
            ],
            &links,
            &[("other/x.txt", "two\n"), ("other/deep/x.txt", "two\n")],
        );
        let (code, text) = f.check(&HEAD_RANGE);
        if code != 2 || !text.contains(&want) {
            failures.push(format!(
                "{label}: want exit 2 with {want:?}, got exit {code}:\n{text}"
            ));
        }
    }
    assert_cases(failures);
}

/// A build script that another package names through a link is the file the link leads to:
/// a source that includes that file under its own name uses the build script of another
/// package.
#[test]
fn a_build_script_declared_through_a_link_is_found_under_its_target() {
    let f = PinFixture::tasty_moved_twice_with_links(
        &[
            ("crates/outside.txt", "one\n"),
            (
                "crates/tasty-b/owner/Cargo.toml",
                "[package]\nname = \"owner\"\nversion = \"0.1.0\"\nedition = \"2021\"\nbuild = \"build-alias.rs\"\n",
            ),
            ("crates/tasty-b/shared/other.rs", OTHER_RS_OUTSIDE),
            (
                "crates/tasty-b/build.rs",
                "include!(\"shared/other.rs\");\n",
            ),
        ],
        &[("crates/tasty-b/owner/build-alias.rs", "../shared/other.rs")],
        &[("crates/outside.txt", "two\n")],
    );
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "tasty-b uses crates/tasty-b/shared/other.rs, the build script of another package \
         (crates/tasty-b/owner/Cargo.toml), as a source",
    );
}

/// `(label, files, links, exit, text a stop names)` of a pin move that changes only
/// crates/outside.txt.
type DeclCase<'a> = (
    &'a str,
    Vec<(&'a str, String)>,
    &'a [(&'a str, &'a str)],
    i32,
    &'a str,
);

/// A build script that another package names below a link or through a link out of the
/// repository is the file the links lead to, if any: a pinned crate that does not open it
/// is judged, one whose source opens it by its link name stops where that source does, and
/// one that opens it by the name of the target uses the build script of another package.
/// The links are read as the system reads them: a target at the root of the repository or
/// with a slash at its end, and up to 40 links in a row. A declaration whose links go on
/// past that stops every crate that checks its sources.
#[test]
fn a_build_script_declared_where_no_file_opens_stops_only_its_users() {
    let manifest = |build: &str| {
        format!("[package]\nname = \"other-pkg\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{build}")
    };
    let inc = [
        (
            "crates/tasty-b/build.rs",
            "include!(\"inc.rs\");\n".to_string(),
        ),
        ("crates/tasty-b/inc.rs", "fn main() {}\n".to_string()),
    ];
    let below_link = [
        (
            "crates/other-pkg/Cargo.toml",
            manifest("build = \"gen/build.rs\"\n"),
        ),
        ("crates/other-src/build.rs", "fn main() {}\n".to_string()),
    ];
    let out_link = [(
        "crates/other-pkg/Cargo.toml",
        manifest("build = \"b.rs\"\n"),
    )];
    let no_build = [("crates/other-pkg/Cargo.toml", manifest(""))];
    let assets = [
        (
            "owner/Cargo.toml",
            "[package]\nname = \"owner\"\nversion = \"0.1.0\"\nedition = \"2021\"\nbuild = \"assets/build.rs\"\n"
                .to_string(),
        ),
        ("tools/build.rs", "fn main() {}\n".to_string()),
        ("crates/tasty-b/build.rs", "include!(\"shared/helper.inc\");\n".to_string()),
        ("crates/tasty-b/shared/helper.inc", "fn main() {}\n".to_string()),
    ];
    let user = [(
        "crates/tasty-b/build.rs",
        "include!(\"../other-pkg/gen/build.rs\");\n".to_string(),
    )];
    let gen_link = [("crates/other-pkg/gen", "../other-src")];
    let out = [("crates/other-pkg/b.rs", "/usr/share/other-b.rs")];
    let assets_link = [("owner/assets", "../tools")];
    let owner = |build: &str| {
        (
            "crates/tasty-b/owner/Cargo.toml",
            format!(
                "[package]\nname = \"owner\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{build}"
            ),
        )
    };
    let real = [
        owner("build = \"gen/other.rs\"\n"),
        (
            "crates/tasty-b/shared/other.rs",
            OTHER_RS_OUTSIDE.to_string(),
        ),
        (
            "crates/tasty-b/build.rs",
            "include!(\"shared/other.rs\");\n".to_string(),
        ),
    ];
    let dir_link = [("crates/tasty-b/owner/gen", "../shared")];
    // `n` links from <dir>/<first> through g1, g2, ... to `target`.
    let links = |dir: &str, first: &str, n: usize, target: &str| -> Vec<(String, String)> {
        (0..n)
            .map(|i| {
                let from = if i == 0 {
                    first.to_string()
                } else {
                    format!("g{i}")
                };
                let to = if i + 1 == n {
                    target.to_string()
                } else {
                    format!("g{}", i + 1)
                };
                (format!("{dir}/{from}"), to)
            })
            .collect()
    };
    let nine_used = links("crates/tasty-b/owner", "gen", 9, "../shared");
    let nine_other = links("crates/other-pkg", "g0", 9, "../../other-src");
    let too_many = links("crates/tasty-b/owner", "gen", 41, "../shared");
    fn refs(v: &[(String, String)]) -> Vec<(&str, &str)> {
        v.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect()
    }
    let (nine_used, nine_other, too_many) = (refs(&nine_used), refs(&nine_other), refs(&too_many));
    let root_link = [("crates/tasty-b/owner/gen", "../../..")];
    let slash_link = [("crates/tasty-b/owner/gen", "../shared/")];
    let real_at = |build: &str| {
        let mut v = real.to_vec();
        v[0] = owner(build);
        v
    };
    let other_nine = [
        (
            "crates/other-pkg/Cargo.toml",
            manifest("build = \"g0/build.rs\"\n"),
        ),
        ("other-src/build.rs", "fn main() {}\n".to_string()),
    ];
    let uses = "tasty-b uses crates/tasty-b/shared/other.rs, the build script of another package \
                (crates/tasty-b/owner/Cargo.toml), as a source";
    let cases: [DeclCase; 11] = [
        (
            "below a link",
            [&inc[..], &below_link[..]].concat(),
            &gen_link,
            0,
            "",
        ),
        (
            "a link out of the repository",
            [&inc[..], &out_link[..]].concat(),
            &out,
            0,
            "",
        ),
        (
            "no build key",
            [&inc[..], &no_build[..]].concat(),
            &out,
            0,
            "",
        ),
        (
            "a directory link of another owner",
            assets.to_vec(),
            &assets_link,
            0,
            "",
        ),
        (
            "a source that opens it",
            [&user[..], &below_link[..]].concat(),
            &gen_link,
            2,
            "crates/other-pkg/gen/build.rs at ",
        ),
        (
            "a source that opens the target of a directory link",
            real.to_vec(),
            &dir_link,
            2,
            "tasty-b uses crates/tasty-b/shared/other.rs, the build script of another package \
             (crates/tasty-b/owner/Cargo.toml), as a source",
        ),
        (
            "a directory link to the root",
            real_at("build = \"gen/crates/tasty-b/shared/other.rs\"\n"),
            &root_link,
            2,
            uses,
        ),
        (
            "a directory link with a slash at its end",
            real.to_vec(),
            &slash_link,
            2,
            uses,
        ),
        (
            "nine links to a script the crate uses",
            real.to_vec(),
            &nine_used,
            2,
            uses,
        ),
        (
            "nine links to a script the crate does not use",
            [&inc[..], &other_nine[..]].concat(),
            &nine_other,
            0,
            "",
        ),
        (
            "more links than the system follows",
            [&inc[..], &[owner("build = \"gen/other.rs\"\n")][..]].concat(),
            &too_many,
            2,
            "cannot follow the links of the build script crates/tasty-b/owner/gen/other.rs that \
             crates/tasty-b/owner/Cargo.toml names",
        ),
    ];
    let mut failures = Vec::new();
    for (label, files, links, code_want, want) in cases {
        let mut files: Vec<(&str, &str)> = files.iter().map(|(p, b)| (*p, b.as_str())).collect();
        files.push(("crates/outside.txt", "one\n"));
        let f = PinFixture::tasty_moved_twice_with_links(
            &files,
            links,
            &[("crates/outside.txt", "two\n")],
        );
        let (code, text) = f.check(&HEAD_RANGE);
        let named = code_want != 2
            || (text.contains(want)
                && (!want.ends_with(" at ") || text.contains("is below crates/other-pkg/gen")));
        if code != code_want || !named {
            failures.push(format!(
                "{label}: want exit {code_want}, got exit {code}:\n{text}"
            ));
        }
    }
    assert_cases(failures);
}

/// A build script that another package names at a submodule, whose files git has not got,
/// stops only a crate whose source may lie below the submodule; tasty-b, which includes
/// only its own inc.rs, is judged. One that parts go on past a submodule may lead anywhere
/// through the links in its files, so it stops every crate that checks its sources: a
/// script in the submodule, a link that goes up out of it again, and a link in its files
/// out of it, the last two to the file that tasty-b includes. A link to the submodule is
/// the submodule itself, also with empty and . parts after it. The submodule stays at one
/// commit.
#[test]
fn a_build_script_declared_in_a_submodule_stops_only_the_sources_below_it() {
    let inc = [
        ("crates/tasty-b/build.rs", "include!(\"inc.rs\");\n"),
        ("crates/tasty-b/inc.rs", "fn main() {}\n"),
    ];
    let shared = [
        (
            "crates/tasty-b/build.rs",
            "include!(\"owner/shared/other.rs\");\n",
        ),
        ("crates/tasty-b/owner/shared/other.rs", "fn main() {}\n"),
    ];
    let past = "cannot follow the links of the build script crates/tasty-b/owner/gen/other.rs that \
                crates/tasty-b/owner/Cargo.toml names";
    let past_used =
        "which may be crates/tasty-b/owner/shared/other.rs that tasty-b uses as a source";
    /// A pin move of one declaration at a submodule.
    struct SubCase<'a> {
        label: &'a str,
        build: &'a str,
        /// The path of the submodule.
        at: &'a str,
        links: &'a [(&'a str, &'a str)],
        /// other.rs in the submodule is a link to ../shared/other.rs.
        sub_link: bool,
        files: &'a [(&'a str, &'a str)],
        code: i32,
        want: &'a str,
    }
    // A link to the submodule, with empty and . parts after it, is the submodule itself.
    let to_sub = [
        [("crates/tasty-b/owner/gen", "sub")],
        [("crates/tasty-b/owner/gen", "sub/")],
        [("crates/tasty-b/owner/gen", "sub//")],
        [("crates/tasty-b/owner/gen", "sub/.")],
        [("crates/tasty-b/owner/gen", "sub/././")],
    ];
    let mut cases = vec![
        SubCase {
            label: "the submodule itself, a source outside it",
            build: "gen",
            at: "crates/tasty-b/owner/gen",
            links: &[],
            sub_link: false,
            files: &inc,
            code: 0,
            want: "",
        },
        SubCase {
            label: "a script in the submodule, a source outside it",
            build: "gen/other.rs",
            at: "crates/tasty-b/owner/gen",
            links: &[],
            sub_link: false,
            files: &inc,
            code: 2,
            want: past,
        },
        SubCase {
            label: "a link that goes up out of the submodule",
            build: "gen/other.rs",
            at: "crates/tasty-b/owner/sub",
            links: &[("crates/tasty-b/owner/gen", "sub/../shared")],
            sub_link: false,
            files: &shared,
            code: 2,
            want: past_used,
        },
        SubCase {
            label: "a link in the submodule out of it",
            build: "gen/other.rs",
            at: "crates/tasty-b/owner/sub",
            links: &[("crates/tasty-b/owner/gen", "sub")],
            sub_link: true,
            files: &shared,
            code: 2,
            want: past_used,
        },
    ];
    for links in &to_sub {
        cases.push(SubCase {
            label: links[0].1,
            build: "gen",
            at: "crates/tasty-b/owner/sub",
            links,
            sub_link: false,
            files: &inc,
            code: 0,
            want: "",
        });
    }
    let mut failures = Vec::new();
    for c in cases {
        let (label, build, at, links, sub_link, files, code_want, want) = (
            c.label, c.build, c.at, c.links, c.sub_link, c.files, c.code, c.want,
        );
        let f = PinFixture::new();
        let sub = f.repo.parent().expect("temp dir").join("gen-src");
        fs::create_dir_all(&sub).expect("sub dir");
        init_repo(&sub);
        if sub_link {
            std::os::unix::fs::symlink("../shared/other.rs", sub.join("other.rs")).expect("link");
        } else {
            write(&sub, "other.rs", "fn main() {}\n");
        }
        commit_all(&sub, "gen 1");
        let sub_head = git_out(&sub, &["rev-parse", "HEAD"]);
        let manifest = format!(
            "[package]\nname = \"owner\"\nversion = \"0.1.0\"\nedition = \"2021\"\nbuild = \"{build}\"\n"
        );
        let modules = format!(
            "[submodule \"gen\"]\n\tpath = {at}\n\turl = file://{}\n",
            sub.display()
        );
        f.tasty_write("crates/tasty-b/owner/Cargo.toml", &manifest);
        f.tasty_write("crates/outside.txt", "one\n");
        f.tasty_write(".gitmodules", &modules);
        for (rel, body) in files {
            f.tasty_write(rel, body);
        }
        for (rel, target) in links {
            let path = f.tasty.join(rel);
            fs::create_dir_all(path.parent().expect("a parent")).expect("create the parent");
            std::os::unix::fs::symlink(target, &path).expect("link");
        }
        fs::create_dir_all(f.tasty.join(at)).expect("submodule dir");
        run_git(
            &f.tasty,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{sub_head},{at}"),
            ],
        );
        let t2 = f.tasty_commit("add the inputs");
        f.move_pin(&t2);
        f.commit("move the pin to the inputs");
        f.tasty_write("crates/outside.txt", "two\n");
        let t3 = f.tasty_commit("change an input");
        f.move_pin(&t3);
        f.commit("move the pin past the change");
        let (code, text) = f.check(&HEAD_RANGE);
        if code != code_want || (code_want == 2 && !text.contains(want)) {
            failures.push(format!(
                "{label}: want exit {code_want} with {want:?}, got exit {code}:\n{text}"
            ));
        }
    }
    assert_cases(failures);
}

// A pinned crate is compared as git stores it, not as git archive writes it: git
// archive applies export-subst, ident, eol, smudge filters and the settings of the machine,
// but Cargo builds a git dependency from what git stores. A Rust file or a manifest with an
// ident marker is compared by its bytes too, since a checkout writes the blob id into the
// marker.

const EXT_FORMAT_LIB: &str =
    "pub fn e() -> u32 {\n    1\n}\npub const S: &str = \"$Format:%s$\";\n";
const EXT_SEED_LIB: &str = "pub fn e() -> u32 {\n    1\n}\npub const S: &str = \"ext seed\";\n";

/// Runs `check` once with the judge and once without, and collects the failures.
fn both_ways(check: impl Fn(bool) -> Result<(), String>) {
    let mut failures = Vec::new();
    for judged in [false, true] {
        if let Err(e) = check(judged) {
            failures.push(format!("judged {judged}: {e}"));
        }
    }
    assert_cases(failures);
}

/// The pin move of ext with `files` and then `change`, the files in `raw` stored as their
/// bytes in both commits.
fn ext_raw_moved(
    manifest: &str,
    files: &[(&str, &str)],
    change: &[(&str, &str)],
    raw: &[&str],
) -> PinFixture {
    let f = PinFixture::new();
    f.root_crate_source_raw(manifest, files, raw);
    for (rel, body) in change {
        f.ext_write(rel, body);
    }
    f.move_ext_pin_raw(raw);
    f
}

fn checked(f: &PinFixture, judged: bool) -> (i32, String) {
    if judged {
        f.check_judged(&HEAD_RANGE)
    } else {
        f.check(&HEAD_RANGE)
    }
}

/// An export-subst Rust constant that changes to what git archive expands it to.
#[test]
fn an_export_subst_rust_file_is_compared_as_git_stores_it() {
    both_ways(|judged| {
        let r = ext_checked(
            &[
                ("src/lib.rs", EXT_FORMAT_LIB),
                (".gitattributes", "src/lib.rs export-subst\n"),
            ],
            &[("src/lib.rs", EXT_SEED_LIB)],
            judged,
        );
        ext_outcome(&r, Some("src/lib.rs"))
    });
}

const EXT_FORMAT_MANIFEST: &str = "[package]\nname = \"ext\"\nversion = \"1.0.0\"\nedition = \"2021\"\ndescription = \"$Format:%s$\"\n";

/// An export-subst manifest field that changes to what git archive expands it to.
#[test]
fn an_export_subst_manifest_is_compared_as_git_stores_it() {
    let f = ext_raw_moved(
        EXT_FORMAT_MANIFEST,
        &[(".gitattributes", "Cargo.toml export-subst\n")],
        &[(
            "Cargo.toml",
            &EXT_FORMAT_MANIFEST.replace("$Format:%s$", "ext seed"),
        )],
        &[],
    );
    assert_cases(
        ext_outcome(&f.check(&HEAD_RANGE), Some("Cargo.toml"))
            .err()
            .into_iter()
            .collect(),
    );
}

/// The version line of an export-subst manifest is left out as in any other.
#[test]
fn the_version_line_of_an_export_subst_manifest_is_left_out() {
    let mut failures = Vec::new();
    for (label, manifest) in [
        ("with the placeholder", EXT_FORMAT_MANIFEST),
        ("without it", EXT_MANIFEST),
    ] {
        let f = ext_raw_moved(
            manifest,
            &[(".gitattributes", "Cargo.toml export-subst\n")],
            &[("Cargo.toml", &manifest.replace("1.0.0", "1.0.1"))],
            &[],
        );
        if let Err(e) = ext_outcome(&f.check(&HEAD_RANGE), None) {
            failures.push(format!("{label}: {e}"));
        }
    }
    assert_cases(failures);
}

const EXT_ID_LIB: &str = "pub fn e() -> u32 {\n    1\n}\npub const ID: &str = \"$Id$\";\n";

/// An ident marker in shipped code makes every change of the file a change, also
/// one that rustfmt undoes: a checkout writes the new blob id into it.
#[test]
fn an_ident_marker_in_shipped_code_makes_a_formatting_change_count() {
    both_ways(|judged| {
        let r = ext_checked(
            &[
                ("src/lib.rs", EXT_ID_LIB),
                (".gitattributes", "src/lib.rs ident\n"),
            ],
            &[("src/lib.rs", &EXT_ID_LIB.replace("    1\n", "        1\n"))],
            judged,
        );
        ext_outcome(&r, Some("src/lib.rs"))
    });
}

/// The marker counts in a file whose test-only part holds it too (conservative).
#[test]
fn an_ident_marker_in_test_code_still_makes_the_file_count() {
    let lib =
        format!("{EXT_LIB}\n#[cfg(test)]\nmod tests {{\n    const ID: &str = \"$Id$\";\n}}\n");
    let r = ext_checked(
        &[
            ("src/lib.rs", &lib),
            (".gitattributes", "src/lib.rs ident\n"),
        ],
        &[("src/lib.rs", &lib.replace("    1\n", "        1\n"))],
        true,
    );
    assert_cases(
        ext_outcome(&r, Some("src/lib.rs"))
            .err()
            .into_iter()
            .collect(),
    );
}

/// The markers looked for (id_mark): the marked cases count and the others do not. Each case
/// adds one final line feed to src/lib.rs, which rustfmt and the blank line removal undo.
#[test]
fn the_ident_markers_are_the_ones_git_rewrites() {
    let cases: [(&str, bool); 5] = [
        ("$Id$", true),
        ("$Id: 0000000000000000000000000000000000000000 $", true),
        ("$Id:old$", true),
        ("$Identity$", false),
        ("$Id: foreign version here $", false),
    ];
    let mut failures = Vec::new();
    for (marker, counts) in cases {
        let lib = format!("{EXT_LIB}pub const ID: &str = \"{marker}\";\n");
        let f = ext_raw_moved(
            EXT_MANIFEST,
            &[
                ("src/lib.rs", &lib),
                (".gitattributes", "src/lib.rs ident\n"),
            ],
            &[("src/lib.rs", &format!("{lib}\n"))],
            &["src/lib.rs"],
        );
        let want = counts.then_some("src/lib.rs");
        if let Err(e) = ext_outcome(&f.check_judged(&HEAD_RANGE), want) {
            failures.push(format!("{marker}: {e}"));
        }
    }
    assert_cases(failures);
}

/// An ident marker in the manifest, which shipped code can read
/// (env!("CARGO_PKG_DESCRIPTION")), makes a version-only change count.
#[test]
fn an_ident_marker_in_the_manifest_makes_a_version_change_count() {
    let manifest = EXT_MANIFEST.replace("edition", "description = \"$Id$\"\nedition");
    let f = ext_raw_moved(
        &manifest,
        &[(".gitattributes", "Cargo.toml ident\n")],
        &[("Cargo.toml", &manifest.replace("1.0.0", "1.0.1"))],
        &[],
    );
    assert_cases(
        ext_outcome(&f.check(&HEAD_RANGE), Some("Cargo.toml"))
            .err()
            .into_iter()
            .collect(),
    );
}

/// ext with src/a.inc and src/b.inc and a Rust module src/gen.rs that is a link to a.inc,
/// then a move to b.inc.
fn ext_link_moved(a: &str, b: &str, attributes: &str) -> PinFixture {
    let f = PinFixture::new();
    let lib = format!("{EXT_LIB}mod gen;\npub use gen::G;\n");
    f.root_crate_source(
        EXT_MANIFEST,
        &[
            ("src/lib.rs", &lib),
            ("src/a.inc", a),
            ("src/b.inc", b),
            (".gitattributes", attributes),
        ],
    );
    let link = f.ext_dir().join("src/gen.rs");
    std::os::unix::fs::symlink("a.inc", &link).expect("link to a.inc");
    f.move_ext_pin();
    fs::remove_file(&link).expect("remove the link");
    std::os::unix::fs::symlink("b.inc", &link).expect("link to b.inc");
    f.move_ext_pin();
    f
}

/// A Rust link moved between two targets that git archive makes equal: both pin
/// commits are called "change ext", which git archive writes into a.inc.
#[test]
fn a_rust_link_is_compared_by_what_git_stores_in_its_target() {
    both_ways(|judged| {
        let f = ext_link_moved(
            "pub const G: &str = \"$Format:%s$\";\n",
            "pub const G: &str = \"change ext\";\n",
            "src/a.inc export-subst\n",
        );
        ext_outcome(&checked(&f, judged), Some("src/gen.rs"))
    });
}

/// The ident marker of a Rust link is read in its target, not in the link.
#[test]
fn the_ident_marker_of_a_rust_link_is_read_in_its_target() {
    let f = ext_link_moved(
        "pub const G: &str = \"$Id$\";\n",
        "pub const G: &str =   \"$Id$\";\n",
        "src/a.inc ident\nsrc/b.inc ident\n",
    );
    assert_cases(
        ext_outcome(&f.check_judged(&HEAD_RANGE), Some("src/gen.rs"))
            .err()
            .into_iter()
            .collect(),
    );
}

/// A Rust link of a pinned crate moved between two targets that git stores the same, one
/// with the ident attribute and one without, counts; between two with the same attributes
/// it does not.
#[test]
fn a_rust_link_moved_to_a_target_with_other_attributes_counts() {
    both_ways(|judged| {
        let f = ext_link_moved(G_ID, G_ID, "src/a.inc ident\nsrc/b.inc -ident\n");
        ext_outcome(&checked(&f, judged), Some("src/gen.rs"))
            .map_err(|e| format!("ident to -ident: {e}"))?;
        let f = ext_link_moved(G_ID, G_ID, "src/a.inc ident\nsrc/b.inc ident\n");
        ext_outcome(&checked(&f, judged), None).map_err(|e| format!("ident to ident: {e}"))
    });
}

/// A link moved between two targets with the same code is no change, and the copy the
/// judge reads still has the link where git has one.
#[test]
fn a_rust_link_moved_between_equal_targets_stays_a_link() {
    let f = ext_link_moved("pub const G: u32 = 1;\n", "pub const G: u32 = 1;\n", "");
    let spy = tempfile::tempdir().expect("spy dir");
    let log = spy.path().join("links");
    let judge = spy.path().join("strip-cfg-test");
    support::write_executable(
        &judge,
        format!(
            "#!/bin/sh\ncase \"$3\" in *.raw) if [ -L \"$3/src/gen.rs\" ]; then readlink \"$3/src/gen.rs\" >> \"{log}\"; else echo '<no link>' >> \"{log}\"; fi ;; esac\nexec \"{real}\" \"$@\"\n",
            log = log.display(),
            real = installed_judge()
        ),
    )
    .expect("write the spy");
    let mut cmd = f.command(false);
    cmd.env("TASTY_STRIP_CFG_TEST_BIN", &judge);
    let r = run(cmd, &HEAD_RANGE);
    let mut failures: Vec<String> = ext_outcome(&r, None).err().into_iter().collect();
    let seen = fs::read_to_string(&log).unwrap_or_default();
    let mut seen: Vec<&str> = seen.lines().collect();
    seen.sort_unstable();
    if seen != ["a.inc", "b.inc"] {
        failures.push(format!(
            "the judge saw {seen:?} at src/gen.rs, want the two links"
        ));
    }
    assert_cases(failures);
}

/// The includes of a source are read as git stores the source: an export-subst
/// include path names the file Cargo reads, not the one git archive would name.
#[test]
fn an_export_subst_include_path_names_the_file_git_stores() {
    let lib = format!("{EXT_LIB}pub const T: &str = include_str!(\"$Format:%s$.rs\");\n");
    both_ways(|judged| {
        let files = [
            ("src/lib.rs", lib.as_str()),
            (".gitattributes", "src/lib.rs export-subst\n"),
            ("src/$Format:%s$.rs", TEXT_RS[0]),
            ("src/ext seed.rs", TEXT_RS[0]),
        ];
        let named = ext_checked(&files, &[("src/$Format:%s$.rs", TEXT_RS[1])], judged);
        let other = ext_checked(&files, &[("src/ext seed.rs", TEXT_RS[1])], judged);
        ext_outcome(&named, Some("src/$Format:%s$.rs")).and_then(|()| ext_outcome(&other, None))
    });
}

/// Under text eol=crlf, a Rust file whose stored line ends change and one whose
/// formatting changes are no change, as before.
#[test]
fn stored_line_ends_of_rust_under_eol_crlf_are_no_change() {
    let crlf = EXT_LIB.replace('\n', "\r\n");
    let mut failures = Vec::new();
    for (label, after) in [
        ("line ends", crlf.as_str()),
        ("formatting", "pub fn e() -> u32 {\n        1\n}\n"),
    ] {
        let f = ext_raw_moved(
            EXT_MANIFEST,
            &[(".gitattributes", "src/lib.rs text eol=crlf\n")],
            &[("src/lib.rs", after)],
            &["src/lib.rs"],
        );
        let ids = git_out(
            &f.ext_dir(),
            &["rev-parse", "HEAD^:src/lib.rs", "HEAD:src/lib.rs"],
        );
        let ids: Vec<&str> = ids.lines().collect();
        if ids.len() != 2 || ids[0] == ids[1] {
            failures.push(format!("{label}: the stored blobs do not differ: {ids:?}"));
            continue;
        }
        if let Err(e) = ext_outcome(&f.check_judged(&HEAD_RANGE), None) {
            failures.push(format!("{label}: {e}"));
        }
    }
    assert_cases(failures);
}

/// A gate command of `f` whose git reads `config` as the global config, with a temporary
/// folder of its own; returns the command and that folder.
fn with_git_config(f: &PinFixture, judged: bool, config: &str) -> (Command, tempfile::TempDir) {
    let home = tempfile::tempdir().expect("config dir");
    let file = home.path().join("gitconfig");
    fs::write(&file, config).expect("write the config");
    let tmp = home.path().join("tmp");
    fs::create_dir_all(&tmp).expect("tmp dir");
    let mut cmd = f.command(judged);
    cmd.env("GIT_CONFIG_GLOBAL", &file).env("TMPDIR", &tmp);
    (cmd, home)
}

/// Gives the owner every right below `dir` again, so that it can be removed: the gate may
/// leave a work folder that tar made read-only.
fn unlock(dir: &Path) {
    let _ = Command::new("chmod")
        .arg("-R")
        .arg("u+rwx")
        .arg(dir)
        .status();
}

/// What the machine's git settings do to git archive does not move the result. The
/// manifest is stored with LF and then with CRLF and has no attributes, so core.autocrlf
/// changes what git archive writes.
#[test]
fn the_git_settings_of_the_machine_do_not_move_the_result() {
    let f = ext_raw_moved(
        EXT_MANIFEST,
        &[],
        &[("Cargo.toml", &EXT_MANIFEST.replace('\n', "\r\n"))],
        &["Cargo.toml"],
    );
    let mut failures = Vec::new();
    for setting in ["false", "true"] {
        let (cmd, home) = with_git_config(&f, false, &format!("[core]\n\tautocrlf = {setting}\n"));
        let r = run(cmd, &HEAD_RANGE);
        unlock(home.path());
        if let Err(e) = ext_outcome(&r, Some("Cargo.toml")) {
            failures.push(format!("core.autocrlf {setting}: {e}"));
        }
    }
    assert_cases(failures);
}

/// Tar.umask decides whether the extracted copy can be read and
/// written. Putting a file back to what git stores still works when the copy is
/// read-only, a copy that was unreadable before is not read where it was not read before,
/// and what failed to read it before still fails.
#[test]
fn an_extracted_copy_that_tar_locks_reads_as_before() {
    let mut failures = Vec::new();
    let mut case = |label: &str,
                    f: &PinFixture,
                    umask: &str,
                    judged: bool,
                    want: Result<Option<&str>, &str>| {
        let (cmd, home) = with_git_config(f, judged, &format!("[tar]\n\tumask = {umask}\n"));
        let (code, text) = run(cmd, &HEAD_RANGE);
        unlock(home.path());
        let r = match want {
            Ok(w) => ext_outcome(&(code, text), w),
            Err(why) if code == 2 && text.contains(why) => Ok(()),
            Err(why) => Err(format!("want exit 2 ({why}), got exit {code}:\n{text}")),
        };
        if let Err(e) = r {
            failures.push(format!("{label}: {e}"));
        }
    };
    let subst = PinFixture::ext_moved(
        &[
            ("src/lib.rs", EXT_FORMAT_LIB),
            (".gitattributes", "src/lib.rs export-subst\n"),
        ],
        &[("src/lib.rs", EXT_SEED_LIB)],
    );
    case(
        "read-only copy, export-subst",
        &subst,
        "0222",
        true,
        Ok(Some("src/lib.rs")),
    );
    let readme = PinFixture::ext_moved(
        &[(".gitattributes", "src/lib.rs export-ignore\n")],
        &[("README.md", "ext, more\n")],
    );
    case(
        "unreadable copy, README only",
        &readme,
        "0444",
        false,
        Ok(None),
    );
    let data = PinFixture::ext_moved(&[("src/data.txt", "1\n")], &[("src/data.txt", "2\n")]);
    case(
        "unreadable copy, data only",
        &data,
        "0444",
        false,
        Ok(Some("src/data.txt")),
    );
    // A crate whose library is lib.rs at its root, which the judge reads.
    let root_lib = PinFixture::new();
    root_lib.root_crate_source(
        &format!("{EXT_MANIFEST}\n[lib]\npath = \"lib.rs\"\n"),
        &[("lib.rs", EXT_LIB)],
    );
    fs::remove_file(root_lib.ext_dir().join("src/lib.rs")).expect("remove src/lib.rs");
    root_lib.move_ext_pin();
    root_lib.ext_write("lib.rs", "pub fn e() -> u32 {\n        1\n}\n");
    root_lib.move_ext_pin();
    case(
        "unreadable copy the judge reads",
        &root_lib,
        "0444",
        true,
        Err("the test-only code remover failed"),
    );
    let f = PinFixture::new();
    f.root_crate_source(EXT_MANIFEST, &[("a", "same\n"), ("b", "same\n")]);
    let link = f.ext_dir().join("data");
    std::os::unix::fs::symlink("a", &link).expect("link to a");
    f.move_ext_pin();
    fs::remove_file(&link).expect("remove the link");
    std::os::unix::fs::symlink("b", &link).expect("link to b");
    f.move_ext_pin();
    case("unreadable link target", &f, "0444", false, Err(""));
    assert_cases(failures);
}

/// A listing of the files to put back that git cannot give is undecidable.
#[test]
fn a_file_list_to_put_back_that_cannot_be_read_is_undecidable() {
    const MARK: &str = "zz-restore-list-died-here";
    let f = PinFixture::ext_moved(&[("src/data.txt", "1\n")], &[("src/data.txt", "2\n")]);
    let stub = tempfile::tempdir().expect("stub dir");
    support::write_executable(
        &stub.path().join("git"),
        format!(
            "#!/bin/sh\nif [ \"$1\" = -C ]; then case \" $* \" in *\" ls-tree -r -z --full-tree \"*) echo {MARK} >&2; exit 128 ;; esac; fi\nexec \"{real}\" \"$@\"\n",
            real = real_git()
        ),
    )
    .expect("write the stub");
    let mut cmd = f.command(false);
    cmd.env("PATH", path_with(stub.path()));
    let (code, text) = run(cmd, &HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("cannot list the files of "), "{text}");
    assert!(
        text.contains(MARK),
        "the stand-in did not fail the listing:\n{text}"
    );
}

/// A blob to put back that git cannot read is undecidable.
#[test]
fn a_blob_to_put_back_that_cannot_be_read_is_undecidable() {
    const MARK: &str = "zz-restore-blob-died-here";
    let f = PinFixture::ext_moved(
        &[
            ("src/lib.rs", EXT_FORMAT_LIB),
            (".gitattributes", "src/lib.rs export-subst\n"),
        ],
        &[("src/lib.rs", EXT_SEED_LIB)],
    );
    let stub = tempfile::tempdir().expect("stub dir");
    support::write_executable(
        &stub.path().join("git"),
        format!(
            "#!/bin/sh\nif [ \"$1\" = -C ]; then case \" $* \" in *\" cat-file blob \"*) echo {MARK} >&2; exit 128 ;; esac; fi\nexec \"{real}\" \"$@\"\n",
            real = real_git()
        ),
    )
    .expect("write the stub");
    let mut cmd = f.command(false);
    cmd.env("PATH", path_with(stub.path()));
    let (code, text) = run(cmd, &HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("as git stores it"), "{text}");
    assert!(
        text.contains(MARK),
        "the stand-in did not fail the read:\n{text}"
    );
}

/// An ident marker lookup that cannot read the file is undecidable, not "no marker".
#[test]
fn an_ident_marker_lookup_that_fails_is_undecidable() {
    const MARK: &str = "zz-id-mark-died-here";
    let f = PinFixture::ext_moved(
        &[
            ("src/lib.rs", EXT_ID_LIB),
            (".gitattributes", "src/lib.rs ident\n"),
        ],
        &[("src/lib.rs", &EXT_ID_LIB.replace("    1\n", "        1\n"))],
    );
    let stub = tempfile::tempdir().expect("stub dir");
    support::write_executable(
        &stub.path().join("awk"),
        format!(
            "#!/bin/sh\ncase \"$*\" in *'\"$Id\"'*) echo {MARK} >&2; exit 2 ;; esac\nexec \"{real}\" \"$@\"\n",
            real = real_tool("awk")
        ),
    )
    .expect("write the stub");
    let mut cmd = f.command(false);
    cmd.env("PATH", path_with(stub.path()));
    let (code, text) = run(cmd, &HEAD_RANGE);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("cannot compare src/lib.rs"), "{text}");
    assert!(
        text.contains(MARK),
        "the stand-in did not fail the lookup:\n{text}"
    );
}

/// A cksum that fails on any input that holds G4CHECK and works as before otherwise.
fn failing_cksum(dir: &Path, mark: &str) {
    support::write_executable(
        &dir.join("cksum"),
        format!(
            "#!/bin/sh\n[ \"$#\" -eq 0 ] || exec \"{real}\" \"$@\"\n\
             t=\"{dir}/in.$$\"\ncat > \"$t\"\n\
             if grep -q G4CHECK \"$t\"; then rm -f \"$t\"; echo {mark} >&2; exit 7; fi\n\
             \"{real}\" < \"$t\"; rc=$?; rm -f \"$t\"; exit $rc\n",
            real = real_tool("cksum"),
            dir = dir.display()
        ),
    )
    .expect("write the stub");
}

/// A cksum of the compared content of a pinned crate that fails stops the check: neither
/// the Rust file nor the manifest reads as the same on both sides.
#[test]
fn a_failing_cksum_of_a_pinned_crate_is_undecidable() {
    const MARK: &str = "zz-pin-cksum-died-here";
    let stub = tempfile::tempdir().expect("stub dir");
    failing_cksum(stub.path(), MARK);
    let lib = format!("{EXT_LIB}pub const G4CHECK: u32 = 1;\n");
    let manifest = EXT_MANIFEST.replace("edition", "description = \"G4CHECK one\"\nedition");
    let mut failures = Vec::new();
    for (label, f) in [
        (
            "Rust constant",
            PinFixture::ext_moved(
                &[("src/lib.rs", &lib)],
                &[("src/lib.rs", &lib.replace("= 1;", "= 2;"))],
            ),
        ),
        (
            "manifest description",
            ext_raw_moved(
                &manifest,
                &[],
                &[("Cargo.toml", &manifest.replace("one", "two"))],
                &[],
            ),
        ),
    ] {
        for judged in [false, true] {
            let mut cmd = f.command(judged);
            cmd.env("PATH", path_with(stub.path()));
            let (code, text) = run(cmd, &HEAD_RANGE);
            if code != 2 || !text.contains("cannot compare") || !text.contains(MARK) {
                failures.push(format!(
                    "{label}, judged {judged}: want exit 2, got exit {code}:\n{text}"
                ));
            }
        }
    }
    assert_cases(failures);
}

/// The same for a plugin, staged and by range.
#[test]
fn a_failing_cksum_of_a_plugin_is_undecidable() {
    const MARK: &str = "zz-plugin-cksum-died-here";
    let stub = tempfile::tempdir().expect("stub dir");
    failing_cksum(stub.path(), MARK);
    let main = "fn main() {\n    let g4check = \"G4CHECK 1\";\n    println!(\"{g4check}\");\n}\n";
    let mut failures = Vec::new();
    for judged in [false, true] {
        let r = plugin_both_modes(
            &[("src/main.rs", main)],
            &[("src/main.rs", &main.replace("G4CHECK 1", "G4CHECK 2"))],
            &[],
            "next",
            |d| {
                let mut cmd = if judged {
                    judged_gate(d)
                } else {
                    plain_gate(d)
                };
                cmd.env("PATH", path_with(stub.path()));
                cmd
            },
        );
        for (mode, (code, text)) in r {
            if code != 2 || !text.contains("cannot compare") || !text.contains(MARK) {
                failures.push(format!(
                    "judged {judged}, {mode}: want exit 2, got exit {code}:\n{text}"
                ));
            }
        }
    }
    assert_cases(failures);
}

/// A relative TMPDIR gives the same result: the work directory is read from the pin
/// source too. A formatting change of a pinned crate is no change, a constant is one.
#[test]
fn a_relative_temporary_directory_reads_a_pin_move_as_before() {
    let mut failures = Vec::new();
    for (label, after, want) in [
        ("formatting", "pub fn e() -> u32 {\n        1\n}\n", None),
        (
            "constant",
            "pub fn e() -> u32 {\n    2\n}\n",
            Some("src/lib.rs"),
        ),
    ] {
        let f = PinFixture::ext_moved(&[], &[("src/lib.rs", after)]);
        fs::create_dir_all(f.repo.join(".git/gate-tmp")).expect("temporary directory");
        for judged in [false, true] {
            let mut cmd = f.command(judged);
            cmd.env("TMPDIR", ".git/gate-tmp");
            if let Err(e) = ext_outcome(&run(cmd, &HEAD_RANGE), want) {
                failures.push(format!("{label}, judged {judged}: {e}"));
            }
        }
    }
    assert_cases(failures);
}

/// A name that is no valid UTF-8 does not hide the files listed after it: the file
/// list is read as bytes. The name is put into the tree as a git object and the pins are
/// moved in the text of the lock, so the two locks differ on any file system. The constant
/// changes to what git archive expands it to on the side before (the subject of that
/// commit). Where the file system cannot hold the name (as on macOS), Cargo cannot check ext
/// out and git archive cannot write it, so the check of the pin move is undecidable.
#[test]
fn a_name_that_is_no_valid_text_does_not_hide_the_files_after_it() {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::OsStr::from_bytes(b"a\xc2");
    let probe = tempfile::tempdir().expect("probe dir");
    let holds = fs::write(probe.path().join(name), "x\n").is_ok();
    let f = PinFixture::new();
    f.root_crate_source(
        EXT_MANIFEST,
        &[
            ("src/lib.rs", EXT_FORMAT_LIB),
            (".gitattributes", "src/lib.rs export-subst\n"),
        ],
    );
    let e = f.ext_dir();
    let oid = git_out(&e, &["hash-object", "-w", "--stdin"]);
    let mut entry = std::ffi::OsString::from(format!("100644,{oid},"));
    entry.push(name);
    for args in [
        vec![
            std::ffi::OsString::from("update-index"),
            "--add".into(),
            "--cacheinfo".into(),
            entry,
        ],
        vec![
            "update-index".into(),
            "--skip-worktree".into(),
            "--".into(),
            name.into(),
        ],
    ] {
        let out = git_env::command("git")
            .args(&args)
            .current_dir(&e)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?} failed");
    }
    let mut moved = f.move_ext_pin_by_text();
    f.ext_write(
        "src/lib.rs",
        &EXT_SEED_LIB.replace("ext seed", "change ext"),
    );
    moved &= f.move_ext_pin_by_text();
    let lock_at = |rev: &str| git_out(&f.repo, &["rev-parse", &format!("{rev}:Cargo.lock")]);
    assert_ne!(
        lock_at("HEAD^"),
        lock_at("HEAD"),
        "the pin move left Cargo.lock as it was"
    );
    let listed = git_env::command("git")
        .args(["ls-tree", "-r", "--name-only", "-z", "HEAD"])
        .current_dir(&e)
        .output()
        .expect("list the tree")
        .stdout;
    let at = |entry: &[u8]| listed.split(|b| *b == 0).position(|n| n == entry);
    assert!(
        matches!((at(b"a\xc2"), at(b"src/lib.rs")), (Some(n), Some(l)) if n < l),
        "the name is not listed before src/lib.rs: {}",
        String::from_utf8_lossy(&listed)
    );
    let mut cmd = f.command(false);
    cmd.env("LC_ALL", "C.UTF-8");
    let (code, text) = run(cmd, &HEAD_RANGE);
    if holds {
        assert!(moved, "cargo could not check out the name");
        assert_cases(
            ext_outcome(&(code, text), Some("src/lib.rs"))
                .err()
                .into_iter()
                .collect(),
        );
    } else {
        assert_eq!(code, 2, "a name the file system cannot hold:\n{text}");
        assert!(
            text.contains("cargo tree failed") || text.contains("cannot extract ext at"),
            "the check did not stop at the pin move:\n{text}"
        );
    }
}

// The plugin crates are judged as git stores them too: the extract for the judge is put
// back to the blobs, and a Rust file with an ident marker is compared by its bytes.

/// What follows this line in the output of run_listed is the list --violations-out wrote.
const LISTED: &str = "\n<violations-out>\n";

/// Runs the gate with --violations-out and appends the list it wrote to its output.
fn run_listed(cmd: Command, args: &[&str]) -> (i32, String) {
    let dir = tempfile::tempdir().expect("list dir");
    let list = dir.path().join("violations");
    let list_arg = list.to_str().expect("a list path in UTF-8");
    let mut all = args.to_vec();
    all.extend(["--violations-out", list_arg]);
    let (code, text) = run(cmd, &all);
    let listed = fs::read_to_string(&list).unwrap_or_else(|e| format!("<no list: {e}>"));
    (code, format!("{text}{LISTED}{listed}"))
}

/// The outcome of a plugin check of run_listed: `Some(file)` wants one violation that names
/// `file`, with the fixture plugin as the only line of the list, `None` wants a pass with an
/// empty list.
fn plugin_outcome((code, text): &(i32, String), want: Option<&str>) -> Result<(), String> {
    let listed = text.rsplit_once(LISTED).map_or("<no list>", |(_, l)| l);
    let ok = match want {
        Some(file) => {
            *code == 1
                && text.contains("1 violations")
                && text.contains(file)
                && listed == format!("{PLUGIN}\n")
        }
        None => *code == 0 && listed.is_empty(),
    };
    if ok {
        Ok(())
    } else {
        Err(format!("want {want:?}, got exit {code}:\n{text}"))
    }
}

/// The fixture plugin with `files` added below it (the ones in `raw` stored as their bytes),
/// then `change` staged and checked with --staged, then committed as `subject` and checked
/// with --range. `cmd` makes the gate command for the repository.
fn plugin_both_modes(
    files: &[(&str, &str)],
    change: &[(&str, &str)],
    raw: &[&str],
    subject: &str,
    cmd: impl Fn(&Path) -> Command,
) -> [(&'static str, (i32, String)); 2] {
    let tmp = seed_repo();
    let d = tmp.path();
    let raw: Vec<String> = raw.iter().map(|p| format!("{PLUGIN}/{p}")).collect();
    let raw: Vec<&str> = raw.iter().map(String::as_str).collect();
    for (rel, body) in files {
        write(d, &format!("{PLUGIN}/{rel}"), body);
    }
    commit_raw(d, "base", &raw);
    for (rel, body) in change {
        write(d, &format!("{PLUGIN}/{rel}"), body);
    }
    stage_raw(d, &raw);
    let staged = run_listed(cmd(d), &["--staged"]);
    run_git(d, &["commit", "--quiet", "-m", subject]);
    let range = run_listed(cmd(d), &["--range", "HEAD^", "HEAD"]);
    [("staged", staged), ("range", range)]
}

/// Makes the gate command for a repository.
type Gate = fn(&Path) -> Command;

fn judged_gate(d: &Path) -> Command {
    let mut cmd = gate_command(&script(), d);
    cmd.env("TASTY_STRIP_CFG_TEST_BIN", installed_judge());
    cmd
}

fn plain_gate(d: &Path) -> Command {
    gate_command(&script(), d)
}

/// Checks both modes of `plugin_both_modes` against `want` and collects the failures.
fn plugin_cases(
    label: &str,
    results: [(&'static str, (i32, String)); 2],
    want: Option<&str>,
    failures: &mut Vec<String>,
) {
    for (mode, r) in results {
        if let Err(e) = plugin_outcome(&r, want) {
            failures.push(format!("{label}, {mode}: {e}"));
        }
    }
}

const MAIN_FORMAT: &str =
    "fn main() {\n    let msg = \"$Format:%s$\";\n    println!(\"{msg}\");\n}\n";

/// An export-subst constant of a plugin that changes to what git archive
/// writes for it on the side before, or from what it writes on the side after. git archive
/// expands the placeholder in a commit and not in a tree, so without the blobs the staged
/// and the range check would disagree.
#[test]
fn an_export_subst_plugin_file_is_judged_as_git_stores_it() {
    let attributes = ("src/.gitattributes", "main.rs export-subst\n");
    let mut failures = Vec::new();
    let gates: [(&str, Gate); 2] = [("judged", judged_gate), ("without the judge", plain_gate)];
    for (label, cmd) in gates {
        let to_subject = MAIN_FORMAT.replace("$Format:%s$", "base");
        let r = plugin_both_modes(
            &[("src/main.rs", MAIN_FORMAT), attributes],
            &[("src/main.rs", &to_subject)],
            &[],
            "next",
            cmd,
        );
        plugin_cases(
            &format!("{label}, placeholder to the subject before"),
            r,
            Some("src/main.rs"),
            &mut failures,
        );
        let from_subject = MAIN_FORMAT.replace("$Format:%s$", "next");
        let r = plugin_both_modes(
            &[("src/main.rs", &from_subject), attributes],
            &[("src/main.rs", MAIN_FORMAT)],
            &[],
            "next",
            cmd,
        );
        plugin_cases(
            &format!("{label}, the subject after to the placeholder"),
            r,
            Some("src/main.rs"),
            &mut failures,
        );
    }
    assert_cases(failures);
}

/// The staged tree may live only in an object directory of the caller's git, as in a
/// hook; the blobs are put back through that git, not through the repository alone.
#[test]
fn the_blobs_of_a_staged_plugin_tree_are_read_through_the_callers_git() {
    let objects = tempfile::tempdir().expect("object dir");
    let r = plugin_both_modes(
        &[
            ("src/main.rs", MAIN_FORMAT),
            ("src/.gitattributes", "main.rs export-subst\n"),
        ],
        &[("src/main.rs", &MAIN_FORMAT.replace("$Format:%s$", "base"))],
        &[],
        "next",
        |d| {
            let mut cmd = judged_gate(d);
            cmd.env("GIT_OBJECT_DIRECTORY", objects.path())
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", d.join(".git/objects"));
            cmd
        },
    );
    let [(mode, staged), _] = r;
    assert_cases(
        plugin_outcome(&staged, Some("src/main.rs"))
            .err()
            .map(|e| format!("{mode}: {e}"))
            .into_iter()
            .collect(),
    );
}

const MAIN_ID: &str = "fn main() {\n    let id = \"$Id$\";\n    println!(\"{id}\");\n}\n";

/// An ident marker in shipped plugin code makes a formatting change count.
#[test]
fn an_ident_marker_in_a_plugin_makes_a_formatting_change_count() {
    let r = plugin_both_modes(
        &[
            ("src/main.rs", MAIN_ID),
            ("src/.gitattributes", "main.rs ident\n"),
        ],
        &[("src/main.rs", &MAIN_ID.replace("let id =", "let  id  ="))],
        &[],
        "next",
        judged_gate,
    );
    let mut failures = Vec::new();
    plugin_cases("ident", r, Some("src/main.rs"), &mut failures);
    assert_cases(failures);
}

/// The fixture plugin whose Rust module src/gen.rs is a link to src/a.inc, then to
/// src/b.inc, with `attributes` in src/.gitattributes; checked staged and by range.
fn plugin_link_moved(a: &str, b: &str, attributes: &str) -> [(&'static str, (i32, String)); 2] {
    let tmp = seed_repo();
    let d = tmp.path();
    let src = d.join(PLUGIN).join("src");
    write(
        d,
        &format!("{PLUGIN}/src/main.rs"),
        "mod gen;\nfn main() {\n    println!(\"{}\", gen::G);\n}\n",
    );
    write(d, &format!("{PLUGIN}/src/a.inc"), a);
    write(d, &format!("{PLUGIN}/src/b.inc"), b);
    write(d, &format!("{PLUGIN}/src/.gitattributes"), attributes);
    std::os::unix::fs::symlink("a.inc", src.join("gen.rs")).expect("link to a.inc");
    commit_all(d, "base");
    fs::remove_file(src.join("gen.rs")).expect("remove the link");
    std::os::unix::fs::symlink("b.inc", src.join("gen.rs")).expect("link to b.inc");
    run_git(d, &["add", "-A"]);
    let staged = run_listed(judged_gate(d), &["--staged"]);
    run_git(d, &["commit", "--quiet", "-m", "next"]);
    let range = run_listed(judged_gate(d), &["--range", "HEAD^", "HEAD"]);
    [("staged", staged), ("range", range)]
}

/// The ident marker of a plugin's Rust link is read in its target.
#[test]
fn the_ident_marker_of_a_plugin_rust_link_is_read_in_its_target() {
    let r = plugin_link_moved(
        "pub const G: &str = \"$Id$\";\n",
        "pub const G: &str =   \"$Id$\";\n",
        "a.inc ident\nb.inc ident\n",
    );
    let mut failures = Vec::new();
    plugin_cases("link", r, Some("src/gen.rs"), &mut failures);
    assert_cases(failures);
}

const G_ID: &str = "pub const G: &str = \"$Id$\";\n";

/// A plugin's Rust link moved between two targets that git stores the same, one with the
/// ident attribute and one without: a checkout writes the blob id into the first only, so
/// the move counts. Between two targets with the same attributes it does not.
#[test]
fn a_plugin_rust_link_moved_to_a_target_with_other_attributes_counts() {
    let mut failures = Vec::new();
    let r = plugin_link_moved(G_ID, G_ID, "a.inc ident\nb.inc -ident\n");
    plugin_cases("ident to -ident", r, Some("src/gen.rs"), &mut failures);
    let r = plugin_link_moved(G_ID, G_ID, "a.inc ident\nb.inc ident\n");
    plugin_cases("ident to ident", r, None, &mut failures);
    assert_cases(failures);
}

/// The markers looked for in a plugin file, staged and by range. Each case adds one
/// final line feed, which rustfmt and the blank line removal undo.
#[test]
fn the_ident_markers_of_a_plugin_are_the_ones_git_rewrites() {
    let cases: [(&str, bool); 5] = [
        ("$Id$", true),
        ("$Id: 0000000000000000000000000000000000000000 $", true),
        ("$Id:old$", true),
        ("$Identity$", false),
        ("$Id: foreign version here $", false),
    ];
    let mut failures = Vec::new();
    for (marker, counts) in cases {
        let main = MAIN_ID.replace("$Id$", marker);
        let r = plugin_both_modes(
            &[
                ("src/main.rs", &main),
                ("src/.gitattributes", "main.rs ident\n"),
            ],
            &[("src/main.rs", &format!("{main}\n"))],
            &["src/main.rs"],
            "next",
            judged_gate,
        );
        plugin_cases(marker, r, counts.then_some("src/main.rs"), &mut failures);
    }
    assert_cases(failures);
}

/// A plugin file with an ident marker after a NUL byte: some awk implementations stop reading
/// a line at a NUL, so the file counts as marked whatever awk runs. Each case adds one final
/// line feed. With the stand-in, awk reads each file only up to its first NUL byte.
#[test]
fn an_ident_marker_after_a_nul_byte_is_not_missed() {
    let stub = tempfile::tempdir().expect("stub dir");
    support::write_executable(
        &stub.path().join("awk"),
        format!(
            "#!/bin/sh\ncase \"$*\" in *'\"$Id\"'*) ;; *) exec \"{real}\" \"$@\" ;; esac\n\
             for f; do :; done\n\
             n=$(od -An -tu1 -v \"$f\" | tr -s ' ' '\\n' | sed '/^$/d' | grep -n '^0$' | head -n 1 | cut -d: -f1)\n\
             [ -n \"$n\" ] || exec \"{real}\" \"$@\"\n\
             head -c $((n - 1)) \"$f\" > \"{dir}/cut\"\n\
             exec \"{real}\" \"$1\" \"{dir}/cut\"\n",
            real = real_tool("awk"),
            dir = stub.path().display()
        ),
    )
    .expect("write the stub");
    let main = "fn main() {\n    let id = \"A\0$Id$\";\n    println!(\"{id:?}\");\n}\n";
    let mut failures = Vec::new();
    for (label, stand_in) in [("this awk", false), ("an awk that stops at a NUL", true)] {
        let r = plugin_both_modes(
            &[
                ("src/main.rs", main),
                ("src/.gitattributes", "main.rs ident\n"),
            ],
            &[("src/main.rs", &format!("{main}\n"))],
            &[],
            "next",
            |d| {
                let mut cmd = judged_gate(d);
                if stand_in {
                    cmd.env("PATH", path_with(stub.path()));
                }
                cmd
            },
        );
        plugin_cases(label, r, Some("src/main.rs"), &mut failures);
    }
    assert_cases(failures);
}

/// An ident marker lookup of a plugin file that cannot read the file is undecidable,
/// also when only the side after fails.
#[test]
fn an_ident_marker_lookup_of_a_plugin_that_fails_is_undecidable() {
    const MARK: &str = "zz-plugin-id-mark-died-here";
    let stub = tempfile::tempdir().expect("stub dir");
    support::write_executable(
        &stub.path().join("awk"),
        format!(
            "#!/bin/sh\ncase \"$*\" in *'\"$Id\"'*after.raw*) echo {MARK} >&2; exit 2 ;; esac\nexec \"{real}\" \"$@\"\n",
            real = real_tool("awk")
        ),
    )
    .expect("write the stub");
    let r = plugin_both_modes(
        &[
            ("src/main.rs", MAIN_ID),
            ("src/.gitattributes", "main.rs ident\n"),
        ],
        &[("src/main.rs", &MAIN_ID.replace("println", "eprintln"))],
        &[],
        "next",
        |d| {
            let mut cmd = judged_gate(d);
            cmd.env("PATH", path_with(stub.path()));
            cmd
        },
    );
    let mut failures = Vec::new();
    for (mode, (code, text)) in r {
        if code != 2 || !text.contains("cannot compare") || !text.contains(MARK) {
            failures.push(format!(
                "{mode}: want exit 2 from the lookup, got exit {code}:\n{text}"
            ));
        }
    }
    assert_cases(failures);
}

/// A plugin file that the judge empties as test-only is no shipped file, so its marker is
/// not looked for: a lookup of it that would fail does not stop the check.
#[test]
fn the_marker_of_a_test_only_plugin_file_is_not_looked_for() {
    const MARK: &str = "zz-test-only-id-mark-looked-for";
    let stub = tempfile::tempdir().expect("stub dir");
    support::write_executable(
        &stub.path().join("awk"),
        format!(
            "#!/bin/sh\ncase \"$*\" in *'\"$Id\"'*only.rs) echo {MARK} >&2; exit 2 ;; esac\nexec \"{real}\" \"$@\"\n",
            real = real_tool("awk")
        ),
    )
    .expect("write the stub");
    let only = "pub const ID: &str = \"$Id$\";\n// one\n";
    let mut failures = Vec::new();
    for (label, stand_in) in [("this awk", false), ("a failing lookup of only.rs", true)] {
        let r = plugin_both_modes(
            &[
                (
                    "src/main.rs",
                    "#[cfg(test)]\nmod only;\n\nfn main() {\n    println!(\"main\");\n}\n",
                ),
                ("src/only.rs", only),
                ("src/.gitattributes", "only.rs ident\n"),
            ],
            &[("src/only.rs", &only.replace("one", "two"))],
            &[],
            "next",
            |d| {
                let mut cmd = judged_gate(d);
                if stand_in {
                    cmd.env("PATH", path_with(stub.path()));
                }
                cmd
            },
        );
        plugin_cases(label, r, None, &mut failures);
    }
    assert_cases(failures);
}

/// A Rust file that git archive leaves out has no copy from the judge, so its marker
/// and bytes are read from what git stores, also when the judge runs.
#[test]
fn the_ident_marker_of_an_export_ignored_plugin_file_is_read_from_git() {
    let hidden = "pub const ID: &str = \"$Id$\";\n";
    let r = plugin_both_modes(
        &[
            (
                "src/main.rs",
                "mod hidden;\nfn main() {\n    println!(\"{}\", hidden::ID);\n}\n",
            ),
            ("src/hidden.rs", hidden),
            ("src/.gitattributes", "hidden.rs ident export-ignore\n"),
        ],
        &[("src/hidden.rs", &format!("{hidden}\n"))],
        &[],
        "next",
        judged_gate,
    );
    let mut failures = Vec::new();
    plugin_cases("export-ignore", r, Some("src/hidden.rs"), &mut failures);
    assert_cases(failures);
}

// ── Release build feature unification ───────────────────────────────────────
// A workspace of the plugins alpha and beta, which both link the library tasty-feat
// (features extra and other); alpha also links it through tasty-mid, so cargo tree reaches
// tasty-feat twice under alpha. resolver = "2" is written out: a virtual workspace does not
// take it from the edition of its members. Without scripts/check.sh the plugins are the
// build set, and without release.yml the resolve is for the host.

const FEAT_MARK: &str = "release build feature unification";
const ALPHA_DEPS: &str = "[dependencies]\ntasty-feat = { path = \"../tasty-feat\" }\n\
                          tasty-mid = { path = \"../tasty-mid\" }\n";
const ALPHA_EXTRA: &str = "[dependencies]\ntasty-feat = { path = \"../tasty-feat\", features = [\"extra\"] }\n\
                           tasty-mid = { path = \"../tasty-mid\" }\n";
const BETA_DEPS: &str = "[dependencies]\ntasty-feat = { path = \"../tasty-feat\" }\n";

struct FeatFixture {
    _tmp: tempfile::TempDir,
    repo: std::path::PathBuf,
    cargo_home: std::path::PathBuf,
    locked: bool,
}

impl FeatFixture {
    fn new() -> Self {
        Self::with_lock(true)
    }

    /// Without a lock the fixture never runs cargo in the repository and ignores Cargo.lock.
    fn with_lock(locked: bool) -> Self {
        let tmp = tempfile::tempdir().expect("temp dir");
        let repo = tmp.path().join("plugins");
        let cargo_home = tmp.path().join("cargo-home");
        fs::create_dir_all(&repo).expect("plugins dir");
        fs::create_dir_all(&cargo_home).expect("cargo home");
        init_repo(&repo);
        run_git(&repo, &["checkout", "--quiet", "-b", "main"]);
        let ignore = if locked {
            "target\n"
        } else {
            "target\nCargo.lock\n"
        };
        write(&repo, ".gitignore", ignore);
        write(
            &repo,
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
        );
        write(
            &repo,
            "crates/tasty-feat/Cargo.toml",
            "[package]\nname = \"tasty-feat\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [features]\nextra = []\nother = []\n",
        );
        write(&repo, "crates/tasty-feat/src/lib.rs", "pub fn f() {}\n");
        write(
            &repo,
            "crates/tasty-mid/Cargo.toml",
            "[package]\nname = \"tasty-mid\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [dependencies]\ntasty-feat = { path = \"../tasty-feat\" }\n",
        );
        write(&repo, "crates/tasty-mid/src/lib.rs", "pub fn m() {}\n");
        let f = Self {
            _tmp: tmp,
            repo,
            cargo_home,
            locked,
        };
        for p in ["alpha", "beta"] {
            write(
                &f.repo,
                &format!("crates/tasty-plugin-{p}/src/main.rs"),
                "fn main() {}\n",
            );
            write(
                &f.repo,
                &format!("crates/tasty-plugin-{p}/build.rs"),
                "fn main() {}\n",
            );
        }
        f.write_manifest("alpha", "0.1.0", ALPHA_DEPS);
        f.write_manifest("beta", "0.1.0", BETA_DEPS);
        f.lock();
        commit_all(&f.repo, "seed");
        f
    }

    /// Writes the manifests of `plugin` at version `v` with `deps` after [package], and
    /// updates the lock.
    fn manifest(&self, plugin: &str, v: &str, deps: &str) {
        self.write_manifest(plugin, v, deps);
        self.lock();
    }

    fn write_manifest(&self, plugin: &str, v: &str, deps: &str) {
        let dir = format!("crates/tasty-plugin-{plugin}");
        write(
            &self.repo,
            &format!("{dir}/Cargo.toml"),
            &format!(
                "[package]\nname = \"tasty-plugin-{plugin}\"\nversion = \"{v}\"\nedition = \"2024\"\n\n{deps}"
            ),
        );
        write(
            &self.repo,
            &format!("{dir}/tasty-plugin.toml"),
            &format!("id = \"com.tasty.{plugin}\"\nversion = \"{v}\"\n"),
        );
    }

    fn lock(&self) {
        if !self.locked {
            return;
        }
        let out = git_env::command(real_cargo())
            .args(["generate-lockfile", "--offline"])
            .current_dir(&self.repo)
            .env("CARGO_HOME", &self.cargo_home)
            .output()
            .expect("run cargo");
        assert!(
            out.status.success(),
            "cargo generate-lockfile failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// alpha turns on extra of tasty-feat and goes up; beta does not change.
    fn alpha_turns_on_extra(&self) {
        self.manifest("alpha", "0.1.1", ALPHA_EXTRA);
    }

    fn write(&self, rel: &str, body: &str) {
        write(&self.repo, rel, body);
    }

    fn commit(&self, msg: &str) {
        commit_all(&self.repo, msg);
    }

    fn command(&self) -> Command {
        let mut cmd = gate_command(&script(), &self.repo);
        cmd.env("CARGO_HOME", &self.cargo_home);
        cmd
    }

    fn check(&self, args: &[&str]) -> (i32, String) {
        run(self.command(), args)
    }
}

/// Exit 1 with beta flagged for `what` from the feature unification, and alpha passing.
fn assert_beta_unified((code, text): &(i32, String), what: &str) {
    assert_eq!(*code, 1, "{text}");
    let reasons = reasons_of(text, "beta");
    assert!(
        reasons
            .iter()
            .any(|r| r.contains(what) && r.contains(FEAT_MARK)),
        "{what:?} in {reasons:?}:\n{text}"
    );
    assert!(
        !text.contains("crates/tasty-plugin-alpha: shipped content changed"),
        "{text}"
    );
}

fn host_triple() -> String {
    let out = Command::new("rustc")
        .arg("-vV")
        .output()
        .expect("run rustc");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("host: "))
        .expect("host line")
        .to_string()
}

/// A release.yml whose package job passes --target with the targets of `targets`.
fn release_yml_with_targets(targets: &[&str]) -> String {
    let mut matrix = String::new();
    for t in targets {
        matrix.push_str(&format!("          - target: {t}\n"));
    }
    format!(
        "name: Release\n\njobs:\n  package:\n    runs-on: x\n    strategy:\n      matrix:\n        include:\n\
         {matrix}    steps:\n      - run: |\n          scripts/package-plugin.sh stage --all \\\n\
         \x20           --target ${{{{ matrix.target }}}} --profile dist\n  publish:\n    runs-on: x\n"
    )
}

const FEAT_CHECK_SH: &str = "#!/usr/bin/env bash\nset -euo pipefail\n\n\
                             PLUGINS=(\n  tasty-plugin-alpha\n  tasty-plugin-beta\n)\n";

/// Alpha turns on a feature of a library that beta links too. The release
/// build gives beta that feature, so beta must go up.
#[test]
fn a_feature_another_plugin_turns_on_asks_for_a_bump() {
    let f = FeatFixture::new();
    f.alpha_turns_on_extra();
    f.commit("feat(alpha): turn on extra");
    assert_beta_unified(
        &f.check(&HEAD_RANGE),
        "tasty-feat v0.1.0: no features → extra",
    );
}

/// CI sets CARGO_TERM_COLOR=always. The cargo tree output that the dependency closure and
/// the feature resolve read stays without color codes, so the same change is judged.
#[test]
fn a_feature_demand_is_judged_with_cargo_color_forced_on() {
    let f = FeatFixture::new();
    f.alpha_turns_on_extra();
    f.commit("feat(alpha): turn on extra");
    let mut cmd = f.command();
    cmd.env("CARGO_TERM_COLOR", "always");
    let r = run(cmd, &HEAD_RANGE);
    assert!(!r.1.contains('\u{1b}'), "{}", r.1);
    assert_beta_unified(&r, "tasty-feat v0.1.0: no features → extra");
}

/// A manifest change that turns on nothing adds no feature reason.
#[test]
fn a_version_only_manifest_change_adds_no_feature_demand() {
    let f = FeatFixture::new();
    f.manifest("alpha", "0.1.1", ALPHA_DEPS);
    f.commit("build(alpha): bump");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(!text.contains(FEAT_MARK), "{text}");
}

/// A dev-dependency is not in the release build.
#[test]
fn a_dev_dependency_feature_is_not_in_the_release_build() {
    let f = FeatFixture::new();
    f.manifest(
        "alpha",
        "0.1.1",
        &format!(
            "{ALPHA_DEPS}\n[dev-dependencies]\ntasty-feat = {{ path = \"../tasty-feat\", features = [\"extra\"] }}\n"
        ),
    );
    f.commit("test(alpha): turn on extra in tests");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(!text.contains(FEAT_MARK), "{text}");
}

/// Once per release, as a lock update: beta already went up since the
/// release, so the change passes with a note.
#[test]
fn a_feature_change_already_covered_since_the_release_passes() {
    let f = FeatFixture::new();
    release_at(&f.repo);
    f.manifest("beta", "0.1.1", BETA_DEPS);
    f.commit("build(beta): bump");
    f.alpha_turns_on_extra();
    f.commit("feat(alpha): turn on extra");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains(
            "release build features of crates/tasty-plugin-beta changed: crates/tasty-plugin-beta is already at 0.1.1"
        ),
        "{text}"
    );
}

/// A feature turned on for one release target counts, and the reason names
/// that target only. cargo tree resolves another target without its standard library.
#[test]
fn a_feature_change_on_one_release_target_counts() {
    let f = FeatFixture::new();
    let host = host_triple();
    let other = "x86_64-pc-windows-msvc";
    f.write(
        ".github/workflows/release.yml",
        &release_yml_with_targets(&[&host, other]),
    );
    f.commit("ci: release for two targets");
    f.manifest(
        "alpha",
        "0.1.1",
        &format!(
            "{ALPHA_DEPS}\n[target.'cfg(windows)'.dependencies]\ntasty-feat = {{ path = \"../tasty-feat\", features = [\"extra\"] }}\n"
        ),
    );
    f.commit("feat(alpha): turn on extra on Windows");
    let r = f.check(&HEAD_RANGE);
    assert_beta_unified(
        &r,
        &format!("tasty-feat v0.1.0: no features → extra ({FEAT_MARK}; {other})"),
    );
    assert!(!r.1.contains(&format!("{FEAT_MARK}; {host}")), "{}", r.1);
}

/// A build dependency that alpha takes only on Windows turns on a feature for the build
/// scripts of the Windows release job, which runs on Windows: each target is resolved with
/// itself as the host, not with the machine that runs the check.
#[test]
fn a_build_dependency_for_the_host_of_one_release_target_counts() {
    let f = FeatFixture::new();
    let host = host_triple();
    let other = "x86_64-pc-windows-msvc";
    assert_ne!(host, other, "the check must run on another host");
    f.write(
        ".github/workflows/release.yml",
        &release_yml_with_targets(&[&host, other]),
    );
    f.manifest(
        "beta",
        "0.1.0",
        &format!(
            "{BETA_DEPS}\n[build-dependencies]\ntasty-feat = {{ path = \"../tasty-feat\" }}\n"
        ),
    );
    f.commit("ci: release for two targets");
    f.manifest(
        "alpha",
        "0.1.1",
        &format!(
            "{ALPHA_DEPS}\n[target.'cfg(windows)'.build-dependencies]\ntasty-feat = {{ path = \"../tasty-feat\", features = [\"extra\"] }}\n"
        ),
    );
    f.commit("build(alpha): turn on extra for the Windows build script");
    let r = f.check(&HEAD_RANGE);
    assert_beta_unified(
        &r,
        &format!("tasty-feat v0.1.0 (host): no features → extra ({FEAT_MARK}; {other})"),
    );
    assert!(!r.1.contains(&format!("{FEAT_MARK}; {host}")), "{}", r.1);
}

/// A check.sh without a readable PLUGINS array leaves the build set unknown.
#[test]
fn an_unreadable_plugin_list_is_undecidable() {
    let f = FeatFixture::new();
    f.write(
        "scripts/check.sh",
        "#!/usr/bin/env bash\nfor p in alpha beta; do echo \"$p\"; done\n",
    );
    f.commit("build: add check.sh");
    f.alpha_turns_on_extra();
    f.commit("feat(alpha): turn on extra");
    assert_undecidable_with(&f.check(&HEAD_RANGE), "cannot read the PLUGINS list");
}

/// The resolve failing stops the check with cargo's stderr.
#[test]
fn a_feature_resolve_that_fails_is_undecidable_and_says_why() {
    const MARK: &str = "zz-cargo-tree-died-here";
    let f = FeatFixture::new();
    f.alpha_turns_on_extra();
    f.commit("feat(alpha): turn on extra");
    let stub = tempfile::tempdir().expect("stub dir");
    support::write_executable(
        &stub.path().join("cargo"),
        format!("#!/bin/sh\nif [ \"$1\" = tree ]; then echo {MARK} >&2; exit 101; fi\nexit 0\n"),
    )
    .expect("write the stub");
    let mut cmd = f.command();
    cmd.env("PATH", path_with(stub.path()));
    let r = run(cmd, &HEAD_RANGE);
    assert_undecidable_with(
        &r,
        "cargo tree failed for the before side of the feature resolve",
    );
    assert!(r.1.contains(MARK), "cargo's stderr is missing:\n{}", r.1);
}

/// The awk program `name` of the gate script, as the script passes it to awk.
fn script_awk(name: &str) -> String {
    let src = fs::read_to_string(script()).expect("read the gate script");
    let head = format!("\n{name}='");
    let start = src
        .find(&head)
        .unwrap_or_else(|| panic!("{name} in the script"))
        + head.len();
    let end = start + src[start..].find('\'').expect("the closing quote");
    src[start..end].to_string()
}

fn run_awk(prog: &str, vars: &[(&str, String)], files: &[&Path]) -> String {
    let mut cmd = Command::new("awk");
    for (k, v) in vars {
        cmd.arg("-v").arg(format!("{k}={v}"));
    }
    let out = cmd.arg(prog).args(files).output().expect("run awk");
    assert!(
        out.status.success(),
        "awk failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The unit records of cargo tree output `tree` of a copy at `dir`, sorted and unique, as
/// feature_resolve keeps them; `lockgit` is the git table of the copy's lock.
fn feature_units(tree: &str, dir: &str, lockgit: &str) -> Vec<String> {
    let tmp = tempfile::tempdir().expect("temp dir");
    let (t, l) = (tmp.path().join("tree"), tmp.path().join("lockgit"));
    fs::write(&t, tree).expect("write the tree");
    fs::write(&l, lockgit).expect("write the lock table");
    let out = run_awk(
        &script_awk("FEATURE_UNITS_AWK"),
        &[
            ("DIR", dir.to_string()),
            ("LOCKGIT", l.display().to_string()),
        ],
        &[t.as_path()],
    );
    let mut lines: Vec<String> = out.lines().map(str::to_string).collect();
    lines.sort();
    lines.dedup();
    lines
}

/// The differences of the roots in `roots` between two unit record lists.
fn feature_diff(before: &[String], after: &[String], roots: &str) -> Vec<String> {
    let tmp = tempfile::tempdir().expect("temp dir");
    let (b, a) = (tmp.path().join("before"), tmp.path().join("after"));
    fs::write(&b, before.join("\n") + "\n").expect("write the units");
    fs::write(&a, after.join("\n") + "\n").expect("write the units");
    let out = run_awk(
        &script_awk("FEATURE_DIFF_AWK"),
        &[
            ("BEFORE", b.display().to_string()),
            ("ROOTS", roots.to_string()),
        ],
        &[b.as_path(), a.as_path()],
    );
    let mut lines: Vec<String> = out.lines().map(str::to_string).collect();
    lines.sort();
    lines
}

/// Two versions of one crate that swap their features both count; the
/// version is part of the key, so the swap does not cancel out.
#[test]
fn features_swapped_between_two_versions_ask_for_a_bump() {
    let tree = |a: &str, b: &str| {
        format!("r v0.1.0 (/c/crates/r)|\n|-- dep v1.0.0|{a}\n`-- dep v2.0.0|{b}\n")
    };
    let before = feature_units(&tree("a", "b"), "/c", "");
    let after = feature_units(&tree("b", "a"), "/c", "");
    assert_eq!(
        feature_diff(&before, &after, "r"),
        vec!["r\tdep v1.0.0: a → b", "r\tdep v2.0.0: b → a"],
        "{before:?}\n{after:?}"
    );
}

/// Alpha swaps the features it turns on for the normal and the build
/// dependency on tasty-feat, which beta takes both ways. beta's units differ only when the
/// host and target builds are told apart: the union of each side is the same.
#[test]
fn a_feature_swapped_between_host_and_target_asks_for_a_bump() {
    let f = FeatFixture::new();
    let both = "[build-dependencies]\ntasty-feat = { path = \"../tasty-feat\" }\n";
    f.manifest("beta", "0.1.0", &format!("{BETA_DEPS}\n{both}"));
    let alpha = |normal: &str, build: &str| {
        format!(
            "[dependencies]\ntasty-feat = {{ path = \"../tasty-feat\", features = [\"{normal}\"] }}\n\
             tasty-mid = {{ path = \"../tasty-mid\" }}\n\n\
             [build-dependencies]\ntasty-feat = {{ path = \"../tasty-feat\", features = [\"{build}\"] }}\n"
        )
    };
    f.manifest("alpha", "0.1.0", &alpha("extra", "other"));
    f.commit("build: both ways");
    f.manifest("alpha", "0.1.1", &alpha("other", "extra"));
    f.commit("feat(alpha): swap");
    let r = f.check(&HEAD_RANGE);
    assert_beta_unified(&r, "tasty-feat v0.1.0: extra → other");
    assert_beta_unified(&r, "tasty-feat v0.1.0 (host): other → extra");
    // Without the build kind, the features of each side join to the same set.
    let mut sides = [
        std::collections::BTreeSet::new(),
        std::collections::BTreeSet::new(),
    ];
    for reason in reasons_of(&r.1, "beta") {
        let Some(change) = reason.strip_prefix("tasty-feat v0.1.0") else {
            continue;
        };
        let change = change
            .trim_start_matches(" (host)")
            .trim_start_matches(": ");
        let change = change.split(" (").next().expect("the change");
        let (b, a) = change.split_once(" → ").expect("before and after");
        sides[0].extend(b.split(',').map(str::to_string));
        sides[1].extend(a.split(',').map(str::to_string));
    }
    assert!(!sides[0].is_empty(), "{}", r.1);
    assert_eq!(sides[0], sides[1], "{}", r.1);
}

/// An export-ignored manifest and source of the library are still in the
/// copies that are resolved.
#[test]
fn an_export_ignored_manifest_is_resolved() {
    let f = FeatFixture::new();
    f.write(
        ".gitattributes",
        "crates/tasty-feat/Cargo.toml export-ignore\ncrates/tasty-feat/src/lib.rs export-ignore\n",
    );
    f.commit("build: leave tasty-feat out of archives");
    f.alpha_turns_on_extra();
    f.commit("feat(alpha): turn on extra");
    assert_beta_unified(
        &f.check(&HEAD_RANGE),
        "tasty-feat v0.1.0: no features → extra",
    );
}

/// A cargo config that fails every cargo call that reads it.
const BROKEN_CARGO_CONFIG: &str = "this is not [[ toml\n";

/// The staged check resolves the index; a cargo config only in the work
/// tree does not enter it.
#[test]
fn an_unstaged_cargo_config_does_not_enter_the_staged_check() {
    let f = FeatFixture::new();
    f.alpha_turns_on_extra();
    run_git(&f.repo, &["add", "-A"]);
    f.write(".cargo/config.toml", BROKEN_CARGO_CONFIG);
    assert_beta_unified(
        &f.check(&["--staged"]),
        "tasty-feat v0.1.0: no features → extra",
    );
}

/// When an archive input judges every plugin, the resolve is skipped with a
/// note: the release.yml of the after side passes --target without targets, which would stop
/// the resolve.
#[test]
fn a_release_matrix_change_skips_the_feature_resolve() {
    let f = ArchiveFixture::new();
    f.edit(
        ".github/workflows/release.yml",
        "stage --all",
        "stage --all --target ${{ matrix.target }}",
    );
    f.bump("alpha", "0.1.1");
    f.commit("build: release for a target");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("crates/tasty-plugin-beta: shipped content changed"),
        "{text}"
    );
    assert!(
        text.contains(".github/workflows/release.yml (archive input)"),
        "{text}"
    );
    assert!(!text.contains(FEAT_MARK), "{text}");
    assert!(
        text.contains("release build features are not compared: every plugin is judged"),
        "{text}"
    );
}

/// Without a lock on either side the resolve runs without --locked.
#[test]
fn a_lockless_side_resolves_without_locked() {
    let f = FeatFixture::with_lock(false);
    f.alpha_turns_on_extra();
    f.commit("feat(alpha): turn on extra");
    assert!(!f.repo.join("Cargo.lock").exists());
    assert_beta_unified(
        &f.check(&HEAD_RANGE),
        "tasty-feat v0.1.0: no features → extra",
    );
}

/// A range back from a path [patch] is judged through the lock alone; the
/// copy cannot reproduce a path outside the repository.
#[test]
fn a_path_patch_on_the_before_side_skips_the_feature_resolve() {
    let f = ExtFixture::new();
    let path = f.local_ext();
    f.set_patch(&format!("ext = {{ path = \"{path}\" }}\n"), true);
    f.commit("patch ext from a local copy, without the hooks");
    let (_, rev) = f.patch_source();
    f.set_patch(&f.git_patch(&rev), true);
    f.commit("patch ext from git again");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert!(!text.contains(FEAT_MARK), "{text}");
    assert!(
        text.contains("the before side uses a path [patch] or paths override"),
        "{text}"
    );
}

/// A source move with the same features adds nothing to what the lock rules
/// ask for; the same move with a feature that alpha turns on for the patched ext adds a
/// reason for beta.
#[test]
fn a_source_move_with_the_same_features_adds_no_feature_demand() {
    let f = ExtFixture::new();
    let (_, rev) = f.patch_source();
    f.set_patch(&f.git_patch(&rev), true);
    f.commit("patch ext from git");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    for p in ["alpha", "beta"] {
        let reasons = reasons_of(&text, p);
        assert!(
            reasons.iter().any(|r| r.contains("new in Cargo.lock")),
            "{p}: {reasons:?}\n{text}"
        );
        assert!(
            reasons
                .iter()
                .all(|r| r.ends_with("(Cargo.lock)") || r.ends_with("new in Cargo.lock)")),
            "{p}: {reasons:?}\n{text}"
        );
    }
    assert!(!text.contains(FEAT_MARK), "{text}");

    let g = ExtFixture::new();
    let rev = g.patch_source_commit(
        "crates/ext/Cargo.toml",
        "[package]\nname = \"ext\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[features]\nmore = []\n",
    );
    g.set_patch(&g.git_patch(&rev), false);
    let alpha = "crates/tasty-plugin-alpha/Cargo.toml";
    let body = fs::read_to_string(g.repo.join(alpha)).expect("read");
    write(
        &g.repo,
        alpha,
        &body.replacen(
            "ext.workspace = true",
            "ext = { workspace = true, features = [\"more\"] }",
            1,
        ),
    );
    g.cargo(&["metadata", "--format-version", "1"]);
    g.commit("patch ext from git and turn on more");
    let (code, text) = g.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    let reasons = reasons_of(&text, "beta");
    assert!(
        reasons
            .iter()
            .any(|r| r.contains("ext v1.0.0: no features → more") && r.contains(FEAT_MARK)),
        "{reasons:?}\n{text}"
    );
}

/// A plugin that the work tree does not list is still judged for the
/// reasons of the rules that judge every plugin, also when the work tree lists none.
#[test]
fn a_plugin_missing_from_the_work_tree_is_still_judged_when_the_resolve_is_skipped() {
    let f = ArchiveFixture::new();
    f.edit(".github/workflows/release.yml", "stage --all", "stage");
    f.bump("alpha", "0.1.1");
    f.git(&["add", "-A"]);
    fs::remove_dir_all(f.repo.join("crates/tasty-plugin-beta")).expect("remove beta");
    let (code, text) = f.check(&["--staged"]);
    assert_eq!(code, 1, "{text}");
    assert!(
        reasons_of(&text, "beta")
            .iter()
            .any(|r| r == ".github/workflows/release.yml (archive input)"),
        "{text}"
    );

    let g = ArchiveFixture::new();
    g.edit(".github/workflows/release.yml", "stage --all", "stage");
    g.edit(
        "Cargo.toml",
        "resolver = \"2\"\n",
        "resolver = \"2\"\n# the plugins\n",
    );
    g.git(&["add", "-A"]);
    for p in ["alpha", "beta"] {
        fs::remove_dir_all(g.repo.join(format!("crates/tasty-plugin-{p}"))).expect("remove");
    }
    let (code, text) = g.check(&["--staged"]);
    assert_eq!(code, 1, "{text}");
    for p in ["alpha", "beta"] {
        assert!(
            reasons_of(&text, p)
                .iter()
                .any(|r| r == ".github/workflows/release.yml (archive input)"),
            "{p}:\n{text}"
        );
    }
}

/// A relative TMPDIR puts the work directory inside the repository; the
/// copies are made outside it, so the work tree's cargo config does not reach them.
#[test]
fn a_work_directory_inside_the_repository_does_not_read_the_work_tree_config() {
    let f = FeatFixture::new();
    f.alpha_turns_on_extra();
    f.commit("feat(alpha): turn on extra");
    fs::create_dir_all(f.repo.join(".tmp")).expect("tmp dir");
    f.write(".cargo/config.toml", BROKEN_CARGO_CONFIG);
    let mut cmd = f.command();
    cmd.env("TMPDIR", ".tmp");
    assert_beta_unified(
        &run(cmd, &HEAD_RANGE),
        "tasty-feat v0.1.0: no features → extra",
    );
}

/// A lock on one side stops in the lock rules, before this rule.
#[test]
fn a_lock_on_one_side_stops_before_the_feature_resolve() {
    let f = FeatFixture::with_lock(false);
    f.write(".gitignore", "target\n");
    let out = git_env::command(real_cargo())
        .args(["generate-lockfile", "--offline"])
        .current_dir(&f.repo)
        .env("CARGO_HOME", &f.cargo_home)
        .output()
        .expect("run cargo");
    assert!(out.status.success(), "{out:?}");
    f.commit("build: commit the lock");
    for r in [f.check(&HEAD_RANGE), {
        run_git(&f.repo, &["rm", "--quiet", "Cargo.lock"]);
        f.write(".gitignore", "target\nCargo.lock\n");
        f.commit("build: drop the lock");
        f.check(&HEAD_RANGE)
    }] {
        assert_undecidable_with(&r, "cannot read Cargo.lock at");
        assert!(!r.1.contains(FEAT_MARK), "{}", r.1);
        assert!(!r.1.contains("release build features"), "{}", r.1);
    }
}

/// Path packages are told apart by their path, not their name, and a git
/// package by the full commit of the copy's lock (cargo prints 8 characters).
#[test]
fn same_named_path_packages_are_told_apart() {
    const SHA: &str = "81d61424ae428ab846dde0f4c2e57a56a87f90b2";
    let tree = |root: &str, one: &str| {
        format!(
            "r v0.1.0 ({root}/crates/r)|\n|-- same v0.1.0 ({root}/crates/one)|{one}\n\
             |-- same v0.1.0 ({root}/vendor/same)|x\n\
             `-- g v0.2.0 (https://example.invalid/g?rev={SHA}#81d61424)|\n"
        )
    };
    let lock = format!("g\t0.2.0\thttps://example.invalid/g?rev={SHA}\t{SHA}\n");
    let before = feature_units(&tree("/b", "x"), "/b", &lock);
    let after = feature_units(&tree("/a", "x,y"), "/a", &lock);
    assert!(
        before.iter().any(|l| l.contains(&format!(
            "git g v0.2.0 https://example.invalid/g?rev={SHA}#{SHA}"
        ))),
        "{before:?}"
    );
    assert_eq!(
        feature_diff(&before, &after, "r"),
        vec!["r\tsame v0.1.0: x → x,y"],
        "{before:?}\n{after:?}"
    );
    let unlocked = feature_units(&tree("/b", "x"), "/b", "");
    assert!(
        unlocked
            .iter()
            .any(|l| l.starts_with("<error>") && l.contains("not locked")),
        "{unlocked:?}"
    );
}

/// The commit that cargo prints (its first 8 characters) picks the lock row of its url and
/// query, and a prefix that two such rows share stops the check.
#[test]
fn two_commits_of_one_git_crate_are_told_apart() {
    const ONE: &str = "81d61424ae428ab846dde0f4c2e57a56a87f90b2";
    const TWO: &str = "c0ffee00ae428ab846dde0f4c2e57a56a87f90b2";
    const SAME_START: &str = "c0ffee001111111111111111111111111111111f";
    let row = |c: &str| format!("g\t0.2.0\thttps://example.invalid/g?rev=c0ffee00\t{c}\n");
    let tree = "r v0.1.0 (/c/crates/r)|\n`-- g v0.2.0 (https://example.invalid/g?rev=c0ffee00#c0ffee00)|\n";
    let units = feature_units(tree, "/c", &(row(ONE) + &row(TWO)));
    assert!(
        units.iter().any(|l| l.contains(&format!(
            "git g v0.2.0 https://example.invalid/g?rev=c0ffee00#{TWO}"
        ))),
        "{units:?}"
    );
    assert!(!units.iter().any(|l| l.starts_with("<error>")), "{units:?}");
    let shared = feature_units(tree, "/c", &(row(ONE) + &row(TWO) + &row(SAME_START)));
    assert!(
        shared
            .iter()
            .any(|l| l.starts_with("<error>") && l.contains("locked more than once")),
        "{shared:?}"
    );
}

/// Two workspace members that take one git commit by a tag and by a branch lock it in two
/// rows that differ only in the query, as cargo writes them: the query picks the row.
#[test]
fn two_references_of_one_git_commit_are_told_apart() {
    const SHA: &str = "f46a9d3ea532da69c39703e70ed8e1f34be0d0f0";
    let lock = format!(
        "g\t0.2.0\tfile:///w/g?tag=v1\t{SHA}\ng\t0.2.0\tfile:///w/g?branch=feat%2Fx\t{SHA}\n"
    );
    let tree = "a v0.1.0 (/c/a)|\n`-- g v0.2.0 (file:///w/g?tag=v1#f46a9d3e)|\n\n\
                b v0.1.0 (/c/b)|\n`-- g v0.2.0 (file:///w/g?branch=feat%2Fx#f46a9d3e)|extra\n";
    let units = feature_units(tree, "/c", &lock);
    assert!(!units.iter().any(|l| l.starts_with("<error>")), "{units:?}");
    assert!(
        units.contains(&format!(
            "a\tgit g v0.2.0 file:///w/g?tag=v1#{SHA}\ttarget\tg\tg v0.2.0\t"
        )),
        "{units:?}"
    );
    assert!(
        units.contains(&format!(
            "b\tgit g v0.2.0 file:///w/g?branch=feat%2Fx#{SHA}\ttarget\tg\tg v0.2.0\textra"
        )),
        "{units:?}"
    );
}

/// Each side is resolved with its own build set. alpha joins the build set
/// and turns on extra in one commit: beta gets extra and must go up, alpha passes with its
/// bump. A plugin that leaves the build set is judged for that alone.
#[test]
fn a_build_set_change_resolves_each_side_with_its_own_set() {
    let f = FeatFixture::new();
    f.write(
        "scripts/check.sh",
        &FEAT_CHECK_SH.replace("  tasty-plugin-alpha\n", ""),
    );
    f.commit("build: build beta only");
    f.write("scripts/check.sh", FEAT_CHECK_SH);
    f.alpha_turns_on_extra();
    f.commit("build: build alpha with extra");
    assert_beta_unified(
        &f.check(&HEAD_RANGE),
        "tasty-feat v0.1.0: no features → extra",
    );

    let g = FeatFixture::new();
    g.write("scripts/check.sh", FEAT_CHECK_SH);
    g.commit("build: add check.sh");
    g.write(
        "scripts/check.sh",
        &FEAT_CHECK_SH.replace("  tasty-plugin-beta\n", ""),
    );
    g.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n# beta is not built\n",
    );
    g.commit("build: stop building beta");
    let (code, text) = g.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    assert_eq!(
        reasons_of(&text, "beta"),
        vec!["release build set changed (-tasty-plugin-beta)"],
        "{text}"
    );
    assert!(
        !text.contains("crates/tasty-plugin-alpha: shipped content changed"),
        "{text}"
    );
}

/// A changed target list judges every plugin, as the archive rule would
/// where the archive input lists are missing.
#[test]
fn a_release_target_change_without_archive_lists_judges_every_plugin() {
    let g = FeatFixture::new();
    g.write(
        ".github/workflows/release.yml",
        &release_yml_with_targets(&["x86_64-unknown-linux-gnu"]),
    );
    g.commit("ci: release for linux");
    g.write(
        ".github/workflows/release.yml",
        &release_yml_with_targets(&["aarch64-unknown-linux-gnu"]),
    );
    g.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n# arm\n",
    );
    g.commit("ci: release for arm");
    let (code, text) = g.check(&HEAD_RANGE);
    assert_eq!(code, 1, "{text}");
    for p in ["alpha", "beta"] {
        assert!(
            reasons_of(&text, p).iter().any(|r| r
                == "release targets changed (+aarch64-unknown-linux-gnu, -x86_64-unknown-linux-gnu)"),
            "{p}:\n{text}"
        );
    }
}

/// A package job that passes --target without readable targets stops the
/// check; one without --target (ArchiveFixture) resolves for the host.
#[test]
fn an_unreadable_release_target_list_is_undecidable() {
    let f = FeatFixture::new();
    f.write(
        ".github/workflows/release.yml",
        &release_yml_with_targets(&[]),
    );
    f.commit("ci: release without targets");
    f.alpha_turns_on_extra();
    f.commit("feat(alpha): turn on extra");
    assert_undecidable_with(
        &f.check(&HEAD_RANGE),
        "cannot read the release targets of the before side",
    );
}

/// A [patch] source the lock does not record leaves no locked release
/// build to resolve; the lock rules judge the entry as before.
#[test]
fn a_patch_the_lock_does_not_record_skips_the_feature_resolve() {
    let f = ExtFixture::new();
    f.set_patch(
        "ext = { branch = \"topic\", git = \"file:///unused\" }\n",
        false,
    );
    f.commit("add the entry");
    let (code, text) = f.check(&HEAD_RANGE);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("Cargo.lock locks ext the same"), "{text}");
    assert!(
        text.contains(
            "Cargo.lock at the after side does not record the [patch] source of Cargo.toml: patch.crates-io.ext (git file:///unused)"
        ),
        "{text}"
    );
}

/// A unit reached on several paths (printed again by --no-dedupe, or ending in (*) without
/// it) is one unit; other features for one unit stop the check. FeatFixture reaches
/// tasty-feat from alpha twice, so a_feature_another_plugin_turns_on_asks_for_a_bump also
/// reads such output.
#[test]
fn units_repeated_by_no_dedupe_are_merged() {
    let tree = |second: &str| {
        format!(
            "r v0.1.0 (/c/crates/r)|\n|-- f v0.1.0 (/c/crates/f)|x\n\
             `-- m v0.1.0 (/c/crates/m)|\n    `-- f v0.1.0 (/c/crates/f)|{second}\n"
        )
    };
    let units = feature_units(&tree("x"), "/c", "");
    assert_eq!(
        units
            .iter()
            .filter(|l| l.contains("\tpath crates/f\t"))
            .count(),
        1,
        "{units:?}"
    );
    assert!(feature_diff(&units, &units, "r").is_empty());
    let deduped = feature_units(
        "r v0.1.0 (/c/crates/r)|\n|-- f v0.1.0 (/c/crates/f)|x\n\
         `-- m v0.1.0 (/c/crates/m)|\n    `-- f v0.1.0 (/c/crates/f)|x (*)\n",
        "/c",
        "",
    );
    assert_eq!(deduped, units);
    let split = feature_units(&tree("y"), "/c", "");
    assert!(
        split
            .iter()
            .any(|l| l.starts_with("<error>") && l.contains("two feature sets")),
        "{split:?}"
    );
    let f = FeatFixture::new();
    f.alpha_turns_on_extra();
    f.commit("feat(alpha): turn on extra");
    assert_eq!(f.check(&HEAD_RANGE).0, 1);
}
