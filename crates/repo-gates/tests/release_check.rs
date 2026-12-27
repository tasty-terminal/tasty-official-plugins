//! scripts/release-check.sh holds the release checks of release.yml: the SemVer form of a
//! tag, whether it may become Latest, the marker block at the end of the Release notes,
//! and the lines of a SHA256SUMS list. These tests run the script on notes,
//! release-meta.toml files, and lists in a temporary folder, and check that release.yml
//! calls it where a tag release checks its tag and notes. They also run the step of the publish job that checks the release files, and check that the
//! release-meta job runs the epaint release test of crates/plugin-pin-check/tests/pin.rs
//! and that the audit job runs the advisory check of ci.yml before publish.

#![cfg(unix)]

mod support;

use std::path::{Path, PathBuf};

use support::gate_env::GateRun;

const COMMIT: &str = "1111111111111111111111111111111111111111";
const OTHER_COMMIT: &str = "2222222222222222222222222222222222222222";
const TASTY_REV: &str = "3333333333333333333333333333333333333333";
const OTHER_REV: &str = "4444444444444444444444444444444444444444";

/// Free text above the block, with marker-like lines that must never be read.
const BODY: &str = "Changes since v0.1.0:\n- fixes\nCommit: 9999999999999999999999999999999999999999\n\
                    \nRequires Tasty: 0.1.0 or later\ntasty rev: 9999999999999999999999999999999999999999\n";

fn run(args: &[&str]) -> GateRun {
    let out = support::git_env::command("bash")
        .arg(support::repo_file("scripts/release-check.sh"))
        .args(args)
        .env_remove("GITHUB_ACTIONS")
        .output()
        .expect("run scripts/release-check.sh");
    GateRun::from_output(&out)
}

struct Files {
    dir: tempfile::TempDir,
}

impl Files {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().expect("temp dir"),
        }
    }

    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.dir.path().join(name);
        std::fs::write(&path, text).expect("write");
        path
    }

    fn notes(&self, block: &[String]) -> PathBuf {
        self.write("notes.md", &format!("{BODY}\n{}\n", block.join("\n")))
    }

    fn meta(&self, commit: &str, rev: &str) -> PathBuf {
        self.write(
            "release-meta.toml",
            &format!(
                "schema = 1\n\n[release]\nrepository = \"tasty-terminal/tasty-official-plugins\"\n\
                 tag = \"v1.2.3\"\ncommit = \"{commit}\"\ntasty_rev = \"{rev}\"\n\n\
                 [[plugin]]\nid = \"com.tasty.x\"\nversion = \"0.1.0\"\nbundle = true\n"
            ),
        )
    }
}

fn p(path: &Path) -> &str {
    path.to_str().expect("utf-8 path")
}

fn base_block() -> Vec<String> {
    vec![
        format!("Commit: {COMMIT}"),
        format!("tasty rev: {TASTY_REV}"),
    ]
}

#[test]
fn semver_takes_core_versions_without_leading_zeros() {
    for good in ["0.0.0", "0.1.2", "1.0.0", "10.20.30", "0.10.0"] {
        assert_eq!(run(&["semver", good]), 0, "{good}");
    }
    for bad in [
        "01.2.3",
        "1.02.3",
        "1.2.03",
        "00.1.2",
        "1.2",
        "1.2.3.4",
        "v1.2.3",
        "1.2.3-rc.1",
        "1.2.3+b",
        "",
        " 1.2.3",
        "1.2.3 ",
        "a.b.c",
    ] {
        assert_eq!(run(&["semver", bad]), 1, "{bad:?}");
    }
}

#[test]
fn tag_must_be_v_and_a_semver_version() {
    assert_eq!(run(&["tag", "v0.1.2", "0.1.2"]), 0);
    assert_eq!(run(&["tag", "v10.0.0", "10.0.0"]), 0);
    // The old check took three groups of digits, so these passed and were published.
    assert_eq!(run(&["tag", "v01.2.3", "01.2.3"]), 1);
    assert_eq!(run(&["tag", "v1.2.03", "1.2.03"]), 1);
    assert_eq!(run(&["tag", "v1.2.4", "1.2.3"]), 1);
    assert_eq!(run(&["tag", "1.2.3", "1.2.3"]), 1);
}

#[test]
fn semver_lt_compares_numbers_not_text() {
    for (a, b) in [
        ("0.1.2", "0.1.10"),
        ("0.9.0", "0.10.0"),
        ("1.9.9", "2.0.0"),
        ("0.1.2", "0.2.0"),
        ("9.0.0", "10.0.0"),
    ] {
        assert_eq!(run(&["semver-lt", a, b]), 0, "{a} < {b}");
        assert_eq!(run(&["semver-lt", b, a]), 1, "{b} < {a}");
    }
    assert_eq!(run(&["semver-lt", "1.0.0", "1.0.0"]), 1);
    assert_eq!(run(&["semver-lt", "01.0.0", "1.0.0"]), 2);
    assert_eq!(run(&["semver-lt", "1.0.0", "v1.0.0"]), 2);
}

#[test]
fn marker_reads_only_the_last_paragraph() {
    let f = Files::new();
    let notes = f.notes(&base_block());
    let r = run(&["marker", p(&notes), "Commit"]);
    assert_eq!(r, 0);
    assert_eq!(r.output, format!("{COMMIT}\n"));
    let r = run(&["marker", p(&notes), "tasty rev"]);
    assert_eq!(r.output, format!("{TASTY_REV}\n"));

    // Two Commit lines in the block, or none, have no single value.
    let mut two = base_block();
    two.push(format!("Commit: {OTHER_COMMIT}"));
    assert_eq!(run(&["marker", p(&f.notes(&two)), "Commit"]), 1);
    let none = base_block()[1..].to_vec();
    assert_eq!(run(&["marker", p(&f.notes(&none)), "Commit"]), 1);

    // A last paragraph with free text is no marker block, even with a Commit line in it.
    let free = f.write("free.md", &format!("Commit: {COMMIT}\nSome text\n"));
    assert_eq!(run(&["marker", p(&free), "Commit"]), 1);
    let empty = f.write("empty.md", "\n\n");
    assert_eq!(run(&["marker", p(&empty), "Commit"]), 1);

    // Carriage returns and trailing blank lines from the GitHub reply do not matter.
    let crlf = f.write(
        "crlf.md",
        &format!("text\r\n\r\nCommit: {COMMIT}\r\ntasty rev: {TASTY_REV}\r\n\r\n"),
    );
    let r = run(&["marker", p(&crlf), "Commit"]);
    assert_eq!(r, 0);
    assert_eq!(r.output, format!("{COMMIT}\n"));
}

#[test]
fn verify_takes_a_block_that_matches_release_meta() {
    let f = Files::new();
    let meta = f.meta(COMMIT, TASTY_REV);
    assert_eq!(run(&["verify", p(&f.notes(&base_block())), p(&meta)]), 0);
}

#[test]
fn verify_refuses_each_marker_that_differs_from_release_meta() {
    let f = Files::new();
    let meta = f.meta(COMMIT, TASTY_REV);
    let cases: Vec<(&str, Vec<String>)> = vec![
        (
            "other Commit",
            vec![
                format!("Commit: {OTHER_COMMIT}"),
                format!("tasty rev: {TASTY_REV}"),
            ],
        ),
        ("no Commit", base_block()[1..].to_vec()),
        ("two Commit", {
            let mut b = base_block();
            b.push(format!("Commit: {COMMIT}"));
            b
        }),
        (
            "other tasty rev",
            vec![
                format!("Commit: {COMMIT}"),
                format!("tasty rev: {OTHER_REV}"),
            ],
        ),
        ("no tasty rev", base_block()[..1].to_vec()),
        ("two tasty rev", {
            let mut b = base_block();
            b.push(format!("tasty rev: {TASTY_REV}"));
            b
        }),
        ("a Requires Tasty line", {
            let mut b = base_block();
            b.push("Requires Tasty: 0.14.0 or later".into());
            b
        }),
        ("a Verified with Tasty line", {
            let mut b = base_block();
            b.push("Verified with Tasty: 0.14.0 (minimum), 0.14.0 (bundled) on x".into());
            b
        }),
    ];
    for (name, block) in cases {
        let r = run(&["verify", p(&f.notes(&block)), p(&meta)]);
        assert_eq!(r, 1, "{name}");
    }
    // The values are compared with release-meta.toml, not only counted.
    let other_meta = f.meta(OTHER_COMMIT, TASTY_REV);
    assert_eq!(
        run(&["verify", p(&f.notes(&base_block())), p(&other_meta)]),
        1
    );
    let other_meta = f.meta(COMMIT, OTHER_REV);
    assert_eq!(
        run(&["verify", p(&f.notes(&base_block())), p(&other_meta)]),
        1
    );
}

const SUM_A: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const SUM_B: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
const LIST: &str = "SHA256SUMS-linux-x64.txt";
const CONTEXT: &str = "a context";

/// A run whose stderr is also kept on its own.
struct Split {
    run: GateRun,
    stderr: String,
}

impl Split {
    fn new(out: &std::process::Output) -> Self {
        Self {
            run: GateRun::from_output(out),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    /// Exactly one message: one line of all the output starts as `say` starts a message,
    /// and stderr is that one line.
    fn assert_one_message(&self, what: &str) {
        let errors = self
            .run
            .output
            .lines()
            .filter(|l| l.starts_with("error: ") || l.starts_with("::error::"))
            .count();
        assert_eq!(errors, 1, "{what}: {:?}", self.run);
        assert_eq!(
            self.stderr.lines().count(),
            1,
            "{what}: stderr {:?}",
            self.stderr
        );
    }
}

fn run_sums(list: &Path) -> Split {
    let out = support::git_env::command("bash")
        .arg(support::repo_file("scripts/release-check.sh"))
        .args(["sums", p(list), CONTEXT])
        .env_remove("GITHUB_ACTIONS")
        .output()
        .expect("run scripts/release-check.sh sums");
    Split::new(&out)
}

fn good_list() -> String {
    format!("{SUM_A}  a-0.1.0-linux-x64.tar.gz\n{SUM_B}  b-0.1.0-linux-x64.tar.gz\n")
}

/// Refused with one message that starts with the context and names the list.
fn assert_sums_refused(r: &Split, what: &str, needle: &str) {
    assert_eq!(r.run, 1, "{what}");
    r.assert_one_message(what);
    // Nothing on stdout: the caller gets no pairs from a refused list.
    assert_eq!(r.run.output, r.stderr, "{what}");
    assert!(
        r.stderr.contains(&format!("{CONTEXT}: ")) && r.stderr.contains(LIST),
        "{what}: {:?}",
        r.stderr
    );
    assert!(
        r.stderr.contains(needle),
        "{what}: no {needle:?} in {:?}",
        r.stderr
    );
}

#[test]
fn sums_prints_each_file_and_hash_with_or_without_a_final_newline() {
    let f = Files::new();
    let want = format!("a-0.1.0-linux-x64.tar.gz {SUM_A}\nb-0.1.0-linux-x64.tar.gz {SUM_B}\n");
    let r = run_sums(&f.write(LIST, &good_list()));
    assert_eq!(r.run, 0);
    assert_eq!(r.run.output, want);
    let r = run_sums(&f.write(LIST, good_list().trim_end_matches('\n')));
    assert_eq!(r.run, 0);
    assert_eq!(r.run.output, want);
}

#[test]
fn sums_refuses_every_other_line_with_one_message() {
    let f = Files::new();
    let good = good_list();
    let upper = SUM_A.to_uppercase();
    let short = &SUM_A[1..];
    let cases: Vec<(&str, String)> = vec![
        ("junk last line without a newline", format!("{good}junk")),
        (
            "blank line",
            format!("{SUM_A}  a-0.1.0-linux-x64.tar.gz\n\n{SUM_B}  b-0.1.0-linux-x64.tar.gz\n"),
        ),
        ("blank last line", format!("{good}\n")),
        ("one space", format!("{SUM_A} a-0.1.0-linux-x64.tar.gz\n")),
        ("tab", format!("{SUM_A}\ta-0.1.0-linux-x64.tar.gz\n")),
        (
            "binary mark",
            format!("{SUM_A} *a-0.1.0-linux-x64.tar.gz\n"),
        ),
        ("path", format!("{SUM_A}  ./a-0.1.0-linux-x64.tar.gz\n")),
        ("CRLF", good.replace('\n', "\r\n")),
        (
            "uppercase hex",
            format!("{upper}  a-0.1.0-linux-x64.tar.gz\n"),
        ),
        (
            "63 hex digits",
            format!("{short}  a-0.1.0-linux-x64.tar.gz\n"),
        ),
        (
            "65 hex digits",
            format!("{SUM_A}0  a-0.1.0-linux-x64.tar.gz\n"),
        ),
        (
            "BSD tag form",
            format!("SHA256 (a-0.1.0-linux-x64.tar.gz) = {SUM_A}\n"),
        ),
        (
            "trailing space",
            format!("{SUM_A}  a-0.1.0-linux-x64.tar.gz \n"),
        ),
    ];
    let runs: Vec<(&str, Split)> = cases
        .into_iter()
        .map(|(what, list)| (what, run_sums(&f.write(LIST, &list))))
        .collect();
    // Every case that was not refused, named at once.
    let taken: Vec<&str> = runs
        .iter()
        .filter(|(_, r)| r.run.code != 1)
        .map(|(what, _)| *what)
        .collect();
    assert!(taken.is_empty(), "not refused: {taken:?}");
    for (what, r) in &runs {
        assert_sums_refused(r, what, "unexpected line in ");
    }
}

#[test]
fn sums_refuses_a_list_with_a_nul_byte() {
    let f = Files::new();
    let good = good_list();
    for (what, list) in [
        (
            "NUL after an archive name",
            good.replacen(".tar.gz\n", ".tar.gz\0\n", 1),
        ),
        ("NUL alone on the last line", format!("{good}\0")),
    ] {
        let path = f.dir.path().join(LIST);
        std::fs::write(&path, list.as_bytes()).expect("write");
        let r = run_sums(&path);
        assert_sums_refused(&r, what, "NUL");
    }
}

fn running_as_root() -> bool {
    let out = std::process::Command::new("id")
        .arg("-u")
        .output()
        .expect("run id -u");
    String::from_utf8_lossy(&out.stdout).trim() == "0"
}

#[test]
fn sums_refuses_a_list_it_cannot_read_with_one_message() {
    use std::os::unix::fs::PermissionsExt;
    let f = Files::new();
    let r = run_sums(&f.dir.path().join(LIST));
    assert_sums_refused(&r, "missing list", "cannot read ");
    let dir = tempfile::tempdir().expect("temp dir");
    let list = dir.path().join(LIST);
    std::fs::create_dir(&list).expect("mkdir");
    let r = run_sums(&list);
    assert_sums_refused(&r, "directory as the list", "cannot read ");
    // A regular file without read permission. root reads it anyway, so the case is skipped.
    if running_as_root() {
        eprintln!("running as root: the unreadable list case is skipped");
        return;
    }
    let path = f.write(LIST, &good_list());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    let r = run_sums(&path);
    assert_sums_refused(&r, "unreadable list", "cannot read ");
}

#[test]
fn sums_takes_a_list_and_a_context() {
    let f = Files::new();
    let list = f.write(LIST, &good_list());
    assert_eq!(run(&["sums", p(&list)]), 2);
    assert_eq!(run(&["sums", p(&list), CONTEXT, "x"]), 2);
}

const TSV: &str = "plugins-linux-x64.tsv";
const PAIRS: &str = "sums-linux-x64.txt";
const TSV_HEADER: &str = "id\tversion\tplatform\tfile\tsha256";
const SUM_C: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

/// The rows of three archives of linux-x64, without newlines.
fn good_rows() -> Vec<String> {
    [("a", SUM_A), ("b", SUM_B), ("c", SUM_C)]
        .iter()
        .map(|(id, sum)| format!("{id}\t0.1.0\tlinux-x64\t{id}-0.1.0-linux-x64.tar.gz\t{sum}"))
        .collect()
}

/// A TSV of the header line and `rows`, each line with a newline.
fn tsv_of(rows: &[String]) -> String {
    std::iter::once(TSV_HEADER.to_string())
        .chain(rows.iter().cloned())
        .map(|l| format!("{l}\n"))
        .collect()
}

/// The sums pairs of the three archives of `good_rows`.
fn good_pairs() -> String {
    format!(
        "a-0.1.0-linux-x64.tar.gz {SUM_A}\nb-0.1.0-linux-x64.tar.gz {SUM_B}\n\
         c-0.1.0-linux-x64.tar.gz {SUM_C}\n"
    )
}

fn run_rows(tsv: &Path, pairs: &Path) -> Split {
    let out = support::git_env::command("bash")
        .arg(support::repo_file("scripts/release-check.sh"))
        .args(["rows", p(tsv), p(pairs), "linux-x64", CONTEXT])
        .env_remove("GITHUB_ACTIONS")
        .output()
        .expect("run scripts/release-check.sh rows");
    Split::new(&out)
}

/// Refused with one message that starts with the context and holds `needle`.
fn assert_rows_refused(r: &Split, what: &str, needle: &str) {
    assert_eq!(r.run, 1, "{what}");
    r.assert_one_message(what);
    // Nothing on stdout: the caller gets no rows from a refused TSV.
    assert_eq!(r.run.output, r.stderr, "{what}");
    assert!(
        r.stderr.contains(&format!("{CONTEXT}: ")),
        "{what}: {:?}",
        r.stderr
    );
    assert!(
        r.stderr.contains(needle),
        "{what}: no {needle:?} in {:?}",
        r.stderr
    );
}

#[test]
fn rows_prints_the_id_and_version_of_each_row_in_its_order() {
    let f = Files::new();
    let pairs = f.write(PAIRS, &good_pairs());
    let want = "a 0.1.0\nb 0.1.0\nc 0.1.0\n";
    let r = run_rows(&f.write(TSV, &tsv_of(&good_rows())), &pairs);
    assert_eq!(r.run, 0, "final newline");
    assert_eq!(r.run.output, want, "final newline");
    let tsv = tsv_of(&good_rows());
    let r = run_rows(&f.write(TSV, tsv.trim_end_matches('\n')), &pairs);
    assert_eq!(r.run, 0, "no final newline");
    assert_eq!(r.run.output, want, "no final newline");
    let mut rows = good_rows();
    rows.reverse();
    let r = run_rows(&f.write(TSV, &tsv_of(&rows)), &pairs);
    assert_eq!(r.run, 0, "other order");
    assert_eq!(r.run.output, "c 0.1.0\nb 0.1.0\na 0.1.0\n", "other order");
}

#[test]
fn rows_refuses_a_tsv_that_does_not_list_the_pairs() {
    let f = Files::new();
    let pairs = f.write(PAIRS, &good_pairs());
    let g = good_rows();
    let with = |i: usize, row: String| {
        let mut v = g.clone();
        v[i] = row;
        tsv_of(&v)
    };
    let cases: Vec<(&str, String)> = vec![
        ("empty file", String::new()),
        ("header line only", tsv_of(&[])),
        ("a row twice, one row missing", with(1, g[0].clone())),
        ("the last row once more", {
            let mut v = g.clone();
            v.push(g[2].clone());
            tsv_of(&v)
        }),
        ("one row missing and a blank last line", {
            format!("{}\n", tsv_of(&g[..2]))
        }),
        ("a blank line between rows", {
            let mut v = g.clone();
            v.insert(1, String::new());
            tsv_of(&v)
        }),
        ("another hash", with(0, g[0].replace(SUM_A, SUM_C))),
        (
            "another platform column",
            with(0, g[0].replacen("\tlinux-x64\t", "\tlinux-arm64\t", 1)),
        ),
        ("another id column", with(0, g[0].replacen("a\t", "x\t", 1))),
        (
            "another version column",
            with(0, g[0].replacen("\t0.1.0\t", "\t0.2.0\t", 1)),
        ),
        ("CRLF", tsv_of(&g).replace('\n', "\r\n")),
        (
            "rows without the header line",
            g.iter().map(|l| format!("{l}\n")).collect(),
        ),
        (
            "junk header line",
            tsv_of(&g).replacen(TSV_HEADER, "junk", 1),
        ),
        (
            "space after the header line",
            tsv_of(&g).replacen(TSV_HEADER, &format!("{TSV_HEADER} "), 1),
        ),
        ("a sixth column", with(1, format!("{}\textra", g[1]))),
    ];
    let runs: Vec<(&str, Split)> = cases
        .into_iter()
        .map(|(what, tsv)| (what, run_rows(&f.write(TSV, &tsv), &pairs)))
        .collect();
    // Every case that was not refused, named at once.
    let taken: Vec<&str> = runs
        .iter()
        .filter(|(_, r)| r.run.code != 1)
        .map(|(what, _)| *what)
        .collect();
    assert!(taken.is_empty(), "not refused: {taken:?}");
    for (what, r) in &runs {
        assert_rows_refused(
            r,
            what,
            &format!("{TSV} does not list the archives of SHA256SUMS-linux-x64.txt"),
        );
    }
}

#[test]
fn rows_refuses_empty_or_missing_pairs() {
    let f = Files::new();
    let empty = f.write(PAIRS, "");
    // Both sides empty would agree: an empty pairs file is refused before any row.
    for (what, tsv) in [
        ("empty pairs, right TSV", tsv_of(&good_rows())),
        ("empty pairs, header line only", tsv_of(&[])),
    ] {
        let r = run_rows(&f.write(TSV, &tsv), &empty);
        assert_rows_refused(&r, what, PAIRS);
    }
    let tsv = f.write(TSV, &tsv_of(&good_rows()));
    let r = run_rows(&tsv, &f.dir.path().join("missing-pairs.txt"));
    assert_rows_refused(&r, "missing pairs", "cannot read missing-pairs.txt");
}

#[test]
fn rows_refuses_a_tsv_it_cannot_read_with_one_message() {
    use std::os::unix::fs::PermissionsExt;
    let f = Files::new();
    let pairs = f.write(PAIRS, &good_pairs());
    let path = f.dir.path().join(TSV);
    let tsv = tsv_of(&good_rows()).replacen('\n', "\0\n", 2);
    std::fs::write(&path, tsv.as_bytes()).expect("write");
    let r = run_rows(&path, &pairs);
    assert_rows_refused(
        &r,
        "NUL at the end of a row",
        &format!("{TSV} has a NUL byte"),
    );
    let dir = tempfile::tempdir().expect("temp dir");
    let r = run_rows(&dir.path().join(TSV), &pairs);
    assert_rows_refused(&r, "missing TSV", &format!("cannot read {TSV}"));
    std::fs::create_dir(dir.path().join(TSV)).expect("mkdir");
    let r = run_rows(&dir.path().join(TSV), &pairs);
    assert_rows_refused(&r, "directory as the TSV", &format!("cannot read {TSV}"));
    // root reads the file anyway, so the case is skipped.
    if running_as_root() {
        eprintln!("running as root: the unreadable TSV case is skipped");
        return;
    }
    let path = f.write(TSV, &tsv_of(&good_rows()));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    let r = run_rows(&path, &pairs);
    assert_rows_refused(&r, "unreadable TSV", &format!("cannot read {TSV}"));
}

#[test]
fn rows_reads_a_pairs_path_that_starts_with_a_hyphen_as_that_file() {
    use std::io::Write;
    use std::process::Stdio;
    let f = Files::new();
    f.write(TSV, &tsv_of(&good_rows()));
    // "-pairs" holds the right pairs: an option to sort would refuse them.
    f.write("-pairs", &good_pairs());
    // "-" holds other hashes, and stdin holds the right pairs: stdin is never read.
    f.write("-", &good_pairs().replace(SUM_A, SUM_C));
    let rows = |pairs: &str, stdin: &str| {
        let mut child = support::git_env::command("bash")
            .arg(support::repo_file("scripts/release-check.sh"))
            .args(["rows", TSV, pairs, "linux-x64", CONTEXT])
            .current_dir(f.dir.path())
            .env_remove("GITHUB_ACTIONS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run scripts/release-check.sh rows");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(stdin.as_bytes())
            .expect("write stdin");
        Split::new(&child.wait_with_output().expect("wait"))
    };
    let r = rows("-pairs", "");
    assert_eq!(r.run, 0, "-pairs");
    assert_eq!(r.run.output, "a 0.1.0\nb 0.1.0\nc 0.1.0\n", "-pairs");
    let r = rows("-", &good_pairs());
    assert_rows_refused(
        &r,
        "- with other hashes",
        &format!("{TSV} does not list the archives of SHA256SUMS-linux-x64.txt"),
    );
}

#[test]
fn rows_takes_a_tsv_pairs_a_platform_and_a_context() {
    let f = Files::new();
    let tsv = f.write(TSV, &tsv_of(&good_rows()));
    let pairs = f.write(PAIRS, &good_pairs());
    assert_eq!(run(&["rows", p(&tsv), p(&pairs), "linux-x64"]), 2);
    assert_eq!(
        run(&["rows", p(&tsv), p(&pairs), "linux-x64", CONTEXT, "x"]),
        2
    );
}

fn run_archives(dir: &Path) -> Split {
    let out = support::git_env::command("bash")
        .arg(support::repo_file("scripts/release-check.sh"))
        .args(["archives", p(dir), "linux-x64", CONTEXT])
        .env_remove("GITHUB_ACTIONS")
        .output()
        .expect("run scripts/release-check.sh archives");
    Split::new(&out)
}

/// An artifact folder of linux-x64 with two archives, its two lists, and `extra` files.
fn artifact_folder(extra: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp dir");
    for name in [
        "a-0.1.0-linux-x64.tar.gz",
        "b-0.1.0-linux-x64.tar.gz",
        LIST,
        TSV,
    ]
    .iter()
    .chain(extra)
    {
        std::fs::write(dir.path().join(name), name).expect("write");
    }
    dir
}

#[test]
fn archives_prints_the_archives_of_the_platform() {
    let dir = artifact_folder(&["notes.txt", "c-0.1.0-linux-arm64.tar.gz"]);
    // A folder with an archive name is no archive.
    std::fs::create_dir(dir.path().join("d-0.1.0-linux-x64.tar.gz")).expect("mkdir");
    let r = run_archives(dir.path());
    assert_eq!(r.run, 0);
    let mut got: Vec<&str> = r.run.output.lines().collect();
    got.sort();
    assert_eq!(
        got,
        ["a-0.1.0-linux-x64.tar.gz", "b-0.1.0-linux-x64.tar.gz"],
        "{:?}",
        r.run
    );
}

#[test]
fn archives_refuses_a_name_that_a_list_line_cannot_hold_or_that_starts_with_a_dot() {
    let cases = [
        ("line break, archive name", "x\ny-linux-x64.tar.gz"),
        ("line break, other file", "notes\nx.txt"),
        ("space", "a b-0.1.0-linux-x64.tar.gz"),
        ("tab", "notes\tx.txt"),
        ("dot, archive name", ".x-0.1.0-linux-x64.tar.gz"),
        ("dot, other file", ".hidden"),
    ];
    let runs: Vec<(&str, Split)> = cases
        .iter()
        .map(|(what, name)| (*what, run_archives(artifact_folder(&[name]).path())))
        .collect();
    // Every case that was not refused, named at once.
    let taken: Vec<&str> = runs
        .iter()
        .filter(|(_, r)| r.run.code != 1)
        .map(|(what, _)| *what)
        .collect();
    assert!(taken.is_empty(), "not refused: {taken:?}");
    for (what, r) in &runs {
        r.assert_one_message(what);
        // Nothing on stdout: the caller gets no names from a refused folder.
        assert_eq!(r.run.output, r.stderr, "{what}");
        assert!(
            r.stderr.contains(&format!("{CONTEXT}: linux-x64: ")),
            "{what}: {:?}",
            r.stderr
        );
    }
}

#[test]
fn archives_takes_a_folder_a_platform_and_a_context() {
    let dir = artifact_folder(&[]);
    assert_eq!(run(&["archives", p(dir.path()), "linux-x64"]), 2);
    assert_eq!(
        run(&["archives", p(dir.path()), "linux-x64", CONTEXT, "x"]),
        2
    );
}

/// The text of one job of release.yml, from its key to the next job key.
fn job(workflow: &str, name: &str) -> String {
    let start = workflow
        .find(&format!("\n  {name}:\n"))
        .unwrap_or_else(|| panic!("no job {name}"));
    let mut lines = workflow[start + 1..].lines();
    let mut text = format!("{}\n", lines.next().expect("job key line"));
    for line in lines {
        // The next job key, or a top-level key, ends the job.
        let next_job = line.starts_with("  ")
            && line[2..].starts_with(|c: char| c.is_ascii_alphanumeric())
            && line.trim_end().ends_with(':');
        let top = line.starts_with(|c: char| c.is_ascii_alphanumeric());
        if next_job || top {
            break;
        }
        text.push_str(line);
        text.push('\n');
    }
    text
}

#[test]
fn release_workflow_checks_the_tag_and_the_notes_with_the_shared_script() {
    let wf = std::fs::read_to_string(support::repo_file(".github/workflows/release.yml"))
        .expect("read release.yml");
    let create = job(&wf, "create-release");
    for needle in [
        "scripts/release-check.sh tag ",
        "scripts/release-check.sh marker ",
        "scripts/release-check.sh supersedes \"$TAG\"",
        "gh release create \"$TAG\" --draft --verify-tag ",
    ] {
        assert!(create.contains(needle), "create-release lacks {needle}");
    }
    // The draft is no pre-release, and a tag that cannot become Latest makes no draft.
    assert!(!create.contains("--prerelease"), "{create}");
    let supersedes = create.find("release-check.sh supersedes").expect("check");
    let draft = create.find("gh release create").expect("draft");
    assert!(supersedes < draft, "the draft is made before the check");
    let publish = job(&wf, "publish");
    for needle in [
        "uses: actions/checkout@",
        "scripts/release-check.sh sums ",
        "scripts/release-check.sh rows ",
        "scripts/release-check.sh archives ",
        "scripts/release-check.sh verify ",
        "scripts/release-check.sh supersedes \"$TAG\"",
        "gh release edit \"$TAG\" --draft=false --prerelease=false --latest --notes-file ",
        "scripts/release-check.sh latest",
    ] {
        assert!(publish.contains(needle), "publish lacks {needle}");
    }
    // The notes are checked before the publish request.
    let verify = publish.find("release-check.sh verify").expect("verify");
    let edit = publish.find("--draft=false").expect("publish request");
    assert!(verify < edit, "publish checks the notes after publishing");
    // The one publish request is the one with --latest above.
    assert_eq!(wf.matches("--draft=false").count(), 1, "{wf}");
}

/// Two tags that publish at the same time could read the same Latest and both pass, and the
/// lower one could then take Latest last. The group name is fixed, with no tag or ref in
/// it, so the publish jobs of all tags run one at a time.
#[test]
fn publish_runs_one_at_a_time_across_tags() {
    let wf = std::fs::read_to_string(support::repo_file(".github/workflows/release.yml"))
        .expect("read release.yml");
    let publish = job(&wf, "publish");
    assert_eq!(
        block(job_head(&publish), "concurrency:", 4).as_deref(),
        Some("      group: release-publish\n      cancel-in-progress: false\n"),
        "{publish}"
    );
}

const TAG: &str = "v1.2.3";
const REPO: &str = "tasty-terminal/tasty-official-plugins";

/// The `run: |` block of the step named `step` in release.yml, without its indentation.
fn run_block(workflow: &str, step: &str) -> String {
    let mut lines = workflow.lines();
    lines
        .by_ref()
        .find(|l| l.trim() == format!("- name: {step}"))
        .unwrap_or_else(|| panic!("no step {step}"));
    let run = lines
        .by_ref()
        .find(|l| l.trim() == "run: |")
        .unwrap_or_else(|| panic!("no run block in {step}"));
    let indent = run.len() - run.trim_start().len() + 2;
    let mut script = String::new();
    for line in lines {
        if line.trim().is_empty() {
            script.push('\n');
            continue;
        }
        if line.len() - line.trim_start().len() < indent {
            break;
        }
        script.push_str(&line[indent..]);
        script.push('\n');
    }
    script
}

/// Runs a step of the create-release or publish job as GitHub runs a bash step (`bash
/// --noprofile --norc -eo pipefail`), from the repository root, with the fake gh answering
/// `entries`.
fn run_publish_step(
    step: &str,
    entries: &[support::fake_gh::Entry],
    meta: Option<&Path>,
) -> (GateRun, support::fake_gh::Fake) {
    let wf = std::fs::read_to_string(support::repo_file(".github/workflows/release.yml"))
        .expect("read release.yml");
    let fake = support::fake_gh::Fake::new(entries);
    let script = fake.dir().join("step.sh");
    std::fs::write(&script, run_block(&wf, step)).expect("write step");
    let temp = fake.dir().join("runner-temp");
    std::fs::create_dir_all(&temp).expect("runner temp");
    let mut cmd = support::git_env::command("bash");
    cmd.args(["--noprofile", "--norc", "-eo", "pipefail"])
        .arg(&script)
        .current_dir(support::repo_root())
        .env("TAG", TAG)
        .env("GH_REPO", REPO)
        .env("RUNNER_TEMP", &temp);
    if let Some(meta) = meta {
        cmd.env("META", meta);
    }
    let out = fake.apply(&mut cmd).output().expect("run the step");
    (GateRun::from_output(&out), fake)
}

fn publish_entries(notes: &str, latest: support::fake_gh::Reply) -> Vec<support::fake_gh::Entry> {
    use support::fake_gh::{entry, ok};
    vec![
        entry(
            format!("release view {TAG} --json isDraft --jq .isDraft"),
            ok("true\n"),
        ),
        entry(
            format!("release view {TAG} --json body --jq .body"),
            ok(notes.to_string()),
        ),
        entry(
            format!("api repos/{REPO}/releases/latest --jq .tag_name"),
            latest,
        ),
        entry(
            format!("api repos/{REPO} --jq .full_name"),
            ok(format!("{REPO}\n")),
        ),
    ]
}

const PUBLISH_STEP: &str = "Publish the Release";

#[test]
fn the_publish_step_publishes_the_draft_notes_as_the_latest_release() {
    let f = Files::new();
    let meta = f.meta(COMMIT, TASTY_REV);
    let notes = std::fs::read_to_string(f.notes(&base_block())).expect("notes");
    let (r, fake) = run_publish_step(
        PUBLISH_STEP,
        &publish_entries(&notes, support::fake_gh::ok("v1.2.2\n")),
        Some(&meta),
    );
    assert_eq!(r, 0);
    let edits = fake.edits();
    assert_eq!(edits.len(), 1, "{}", fake.calls());
    assert!(
        edits[0].starts_with(&format!(
            "release edit {TAG} --draft=false --prerelease=false --latest --notes-file "
        )),
        "{}",
        edits[0]
    );
    let sent = fake
        .edited_notes()
        .expect("notes sent with the publish request");
    assert_eq!(sent, notes);
}

/// A rerun of the failed jobs can come after a newer release, past the check of
/// create-release.
#[test]
fn the_publish_step_does_not_take_latest_from_a_higher_tag() {
    use support::fake_gh::{ok, server_error};
    let f = Files::new();
    let meta = f.meta(COMMIT, TASTY_REV);
    let notes = std::fs::read_to_string(f.notes(&base_block())).expect("notes");
    for (what, latest) in [
        ("higher Latest", ok("v1.3.0\n")),
        ("Latest lookup failed", server_error()),
    ] {
        let (r, fake) =
            run_publish_step(PUBLISH_STEP, &publish_entries(&notes, latest), Some(&meta));
        assert_ne!(r, 0, "{what}");
        assert!(fake.edits().is_empty(), "{what}: {}", fake.calls());
        assert!(!r.output.contains("fake gh: no reply"), "{what}: {r:?}");
    }
}

#[test]
fn the_latest_check_step_refuses_a_tag_lower_than_latest() {
    use support::fake_gh::{not_found, ok, server_error};
    for (what, latest, want_ok) in [
        ("lower Latest", ok("v1.2.2\n"), true),
        ("lower by number, not by text", ok("v0.10.0\n"), true),
        ("no Latest", not_found(), true),
        ("a rerun: the tag is Latest", ok(format!("{TAG}\n")), true),
        ("higher Latest", ok("v1.2.10\n"), false),
        ("Latest is no release tag", ok("vnext\n"), false),
        ("Latest lookup failed", server_error(), false),
    ] {
        let (r, fake) = run_publish_step(
            "Check the tag against the Latest Release",
            &publish_entries("", latest),
            None,
        );
        assert_eq!(r.code == 0, want_ok, "{what}: {r:?}");
        assert!(!r.output.contains("fake gh: no reply"), "{what}: {r:?}");
        assert!(fake.edits().is_empty(), "{what}: {}", fake.calls());
    }
}

#[test]
fn supersedes_takes_one_release_tag() {
    for bad in ["1.2.3", "v1.2", "v01.2.3", ""] {
        assert_eq!(run(&["supersedes", bad]), 2, "{bad:?}");
    }
    assert_eq!(run(&["supersedes"]), 2);
}

#[test]
fn the_publish_step_does_not_publish_notes_that_do_not_match_release_meta() {
    let f = Files::new();
    let meta = f.meta(COMMIT, TASTY_REV);
    let cases: Vec<(&str, Vec<String>)> = vec![
        ("other Commit", {
            let mut b = base_block();
            b[0] = format!("Commit: {OTHER_COMMIT}");
            b
        }),
        ("other tasty rev", {
            let mut b = base_block();
            b[1] = format!("tasty rev: {OTHER_REV}");
            b
        }),
        ("two Commit lines", {
            let mut b = base_block();
            b.push(format!("Commit: {COMMIT}"));
            b
        }),
        ("a Requires Tasty line", {
            let mut b = base_block();
            b.push("Requires Tasty: 0.14.0 or later".into());
            b
        }),
    ];
    for (what, block) in cases {
        let notes = std::fs::read_to_string(f.notes(&block)).expect("notes");
        let (r, fake) = run_publish_step(
            PUBLISH_STEP,
            &publish_entries(&notes, support::fake_gh::ok("v1.2.2\n")),
            Some(&meta),
        );
        assert_ne!(r, 0, "{what}");
        assert!(
            fake.edits().is_empty(),
            "{what}: published anyway\n{}",
            fake.calls()
        );
        assert!(!r.output.contains("fake gh: no reply"), "{what}: {r:?}");
    }
}

fn state_entries(state: &str, latest: support::fake_gh::Reply) -> Vec<support::fake_gh::Entry> {
    use support::fake_gh::{entry, ok};
    vec![
        entry(
            format!(
                "release view {TAG} --json isDraft,isPrerelease --jq \"\\(.isDraft) \\(.isPrerelease)\""
            ),
            ok(format!("{state}\n")),
        ),
        entry(
            format!("api repos/{REPO}/releases/latest --jq .tag_name"),
            latest,
        ),
        entry(
            format!("api repos/{REPO} --jq .full_name"),
            ok(format!("{REPO}\n")),
        ),
    ]
}

#[test]
fn the_published_state_step_takes_only_a_full_release_that_is_latest() {
    use support::fake_gh::{not_found, ok, server_error};
    let step = "Check the published state";
    for (what, state, latest, want_ok) in [
        (
            "the tag is Latest",
            "false false",
            ok(format!("{TAG}\n")),
            true,
        ),
        ("another Latest", "false false", ok("v1.2.2\n"), false),
        ("no Latest", "false false", not_found(), false),
        ("Latest lookup failed", "false false", server_error(), false),
        ("a pre-release", "false true", ok(format!("{TAG}\n")), false),
        ("still a draft", "true false", ok(format!("{TAG}\n")), false),
    ] {
        let (r, fake) = run_publish_step(step, &state_entries(state, latest), None);
        assert_eq!(r.code == 0, want_ok, "{what}: {r:?}");
        assert!(!r.output.contains("fake gh: no reply"), "{what}: {r:?}");
        assert!(fake.edits().is_empty(), "{what}: {}", fake.calls());
    }
}

/// The step "Verify the release files" runs on the Linux runners of the publish job only,
/// with GNU tools (find -printf, wc without padding), so its tests are Linux only.
#[cfg(target_os = "linux")]
mod release_files {
    use super::*;

    /// The platform whose list a case changes.
    const PLATFORM: &str = "linux-x64";
    const STEP: &str = "Verify the release files";

    /// The value of a top-level env key of release.yml, such as PLATFORMS.
    fn workflow_env(workflow: &str, key: &str) -> String {
        let prefix = format!("  {key}: ");
        workflow
            .lines()
            .find_map(|l| l.strip_prefix(&prefix))
            .unwrap_or_else(|| panic!("release.yml has no env {key}"))
            .trim_matches('"')
            .to_string()
    }

    fn sha256(path: &Path) -> String {
        let out = std::process::Command::new("sha256sum")
            .arg(path)
            .output()
            .expect("run sha256sum");
        assert!(out.status.success(), "sha256sum {}", path.display());
        String::from_utf8_lossy(&out.stdout)[..64].to_string()
    }

    /// The downloaded artifacts of a tag run, as the package and release-meta jobs make
    /// them, for the platforms and plugin count of release.yml.
    struct Artifacts {
        dir: tempfile::TempDir,
        workflow: String,
        platforms: String,
        count: usize,
    }

    impl Artifacts {
        fn new() -> Self {
            let workflow =
                std::fs::read_to_string(support::repo_file(".github/workflows/release.yml"))
                    .expect("read release.yml");
            let platforms = workflow_env(&workflow, "PLATFORMS");
            let count: usize = workflow_env(&workflow, "PLUGIN_COUNT")
                .parse()
                .expect("PLUGIN_COUNT");
            assert!(platforms.split_whitespace().any(|p| p == PLATFORM));
            let a = Self {
                dir: tempfile::tempdir().expect("temp dir"),
                workflow,
                platforms,
                count,
            };
            for platform in a.platforms.split_whitespace() {
                let dir = a.artifacts().join(format!("plugins-{platform}"));
                std::fs::create_dir_all(&dir).expect("artifact dir");
                let mut list = String::new();
                let mut tsv = String::from("id\tversion\tplatform\tfile\tsha256\n");
                for i in 0..count {
                    let (id, version) = (format!("com.tasty.p{i}"), format!("0.1.{i}"));
                    let file = format!("{id}-{version}-{platform}.tar.gz");
                    let path = dir.join(&file);
                    std::fs::write(&path, format!("{file}\n")).expect("archive");
                    let hash = sha256(&path);
                    list.push_str(&format!("{hash}  {file}\n"));
                    tsv.push_str(&format!("{id}\t{version}\t{platform}\t{file}\t{hash}\n"));
                }
                std::fs::write(dir.join(format!("SHA256SUMS-{platform}.txt")), list).expect("list");
                std::fs::write(dir.join(format!("plugins-{platform}.tsv")), tsv).expect("tsv");
            }
            let meta = a.artifacts().join("release-meta");
            std::fs::create_dir_all(&meta).expect("meta dir");
            let mut text = format!(
                "schema = 1\n\n[release]\nrepository = \"{REPO}\"\ntag = \"{TAG}\"\n\
                 commit = \"{COMMIT}\"\ntasty_rev = \"{TASTY_REV}\"\n"
            );
            for i in 0..count {
                text.push_str(&format!(
                    "\n[[plugin]]\nid = \"com.tasty.p{i}\"\nversion = \"0.1.{i}\"\nbundle = true\n"
                ));
            }
            std::fs::write(meta.join("release-meta.toml"), text).expect("meta");
            a
        }

        fn artifacts(&self) -> PathBuf {
            self.dir.path().join("artifacts")
        }

        fn platform_dir(&self) -> PathBuf {
            self.artifacts().join(format!("plugins-{PLATFORM}"))
        }

        fn list_path(&self) -> PathBuf {
            self.platform_dir()
                .join(format!("SHA256SUMS-{PLATFORM}.txt"))
        }

        /// The lines of the list of PLATFORM, without their newlines.
        fn lines(&self) -> Vec<String> {
            std::fs::read_to_string(self.list_path())
                .expect("read list")
                .lines()
                .map(String::from)
                .collect()
        }

        fn set_list(&self, text: &str) {
            std::fs::write(self.list_path(), text).expect("write list");
        }

        fn tsv_path(&self) -> PathBuf {
            self.platform_dir().join(format!("plugins-{PLATFORM}.tsv"))
        }

        /// The lines of the TSV of PLATFORM (the header line first), without newlines.
        fn tsv_lines(&self) -> Vec<String> {
            std::fs::read_to_string(self.tsv_path())
                .expect("read TSV")
                .lines()
                .map(String::from)
                .collect()
        }

        fn set_tsv(&self, text: &str) {
            std::fs::write(self.tsv_path(), text).expect("write TSV");
        }

        /// The archives and hashes that the SHA256SUMS list of `platform` names.
        fn listed(&self, platform: &str) -> Vec<(String, String)> {
            let list = self
                .artifacts()
                .join(format!("plugins-{platform}/SHA256SUMS-{platform}.txt"));
            std::fs::read_to_string(list)
                .expect("read list")
                .lines()
                .map(|l| (l[66..].to_string(), l[..64].to_string()))
                .collect()
        }

        /// DIST holds exactly the verified files: per platform the archives of its
        /// SHA256SUMS list with those hashes and the two lists, and release-meta.toml.
        fn assert_dist_is_verified(&self, what: &str) {
            let mut want = vec!["release-meta.toml".to_string()];
            for platform in self.platforms.split_whitespace() {
                want.push(format!("SHA256SUMS-{platform}.txt"));
                want.push(format!("plugins-{platform}.tsv"));
                for (name, hash) in self.listed(platform) {
                    assert_eq!(sha256(&self.dist().join(&name)), hash, "{what}: {name}");
                    want.push(name);
                }
            }
            want.sort();
            let mut got: Vec<String> = std::fs::read_dir(self.dist())
                .expect("dist")
                .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
                .collect();
            got.sort();
            assert_eq!(got, want, "{what}");
            let platforms = self.platforms.split_whitespace().count();
            assert_eq!(got.len(), platforms * (self.count + 2) + 1, "{what}");
        }

        fn dist(&self) -> PathBuf {
            self.dir.path().join("dist")
        }

        /// Runs the step as GitHub runs a bash step, from the repository root.
        fn run(&self) -> Split {
            self.run_on(&self.platforms)
        }

        /// Runs the step with `platforms` as PLATFORMS.
        fn run_on(&self, platforms: &str) -> Split {
            let script = self.dir.path().join("step.sh");
            std::fs::write(&script, run_block(&self.workflow, STEP)).expect("write step");
            let temp = self.dir.path().join("runner-temp");
            std::fs::create_dir_all(&temp).expect("runner temp");
            let out = support::git_env::command("bash")
                .args(["--noprofile", "--norc", "-eo", "pipefail"])
                .arg(&script)
                .current_dir(support::repo_root())
                .env("TAG", TAG)
                .env("COMMIT", COMMIT)
                .env("PLATFORMS", platforms)
                .env("PLUGIN_COUNT", self.count.to_string())
                .env("ARTIFACTS", self.artifacts())
                .env("DIST", self.dist())
                .env("RUNNER_TEMP", &temp)
                .output()
                .expect("run the step");
            Split::new(&out)
        }
    }

    fn joined(lines: &[String]) -> String {
        lines.iter().map(|l| format!("{l}\n")).collect()
    }

    #[test]
    fn the_verify_step_takes_right_lists_with_or_without_a_final_newline() {
        for (what, newline) in [("final newline", true), ("no final newline", false)] {
            let a = Artifacts::new();
            if !newline {
                let list = joined(&a.lines());
                a.set_list(list.trim_end_matches('\n'));
            }
            let r = a.run();
            assert_eq!(r.run, 0, "{what}");
            let files = std::fs::read_dir(a.dist()).expect("dist").count();
            let platforms = a.platforms.split_whitespace().count();
            assert_eq!(files, platforms * (a.count + 2) + 1, "{what}: {:?}", r.run);
        }
    }

    #[test]
    fn the_verify_step_refuses_a_list_that_release_check_refuses() {
        let probe = Artifacts::new();
        let l = probe.lines();
        let hash_of = |line: &str| line[..64].to_string();
        let file_of = |line: &str| line[66..].to_string();
        let tsv = probe.platform_dir().join(format!("plugins-{PLATFORM}.tsv"));
        let cases: Vec<(&str, String)> = vec![
            // As many lines as archives, so a count of lines alone takes it.
            ("c3 the last line replaced by junk", {
                let mut v = l[..l.len() - 1].to_vec();
                v.push("junk".into());
                joined(&v)
            }),
            ("c5 blank line", {
                let mut v = l.clone();
                v.insert(1, String::new());
                joined(&v)
            }),
            ("c6 a line twice, one archive missing", {
                let mut v = l.clone();
                v[1] = l[0].clone();
                joined(&v)
            }),
            ("c7 the TSV listed, one archive missing", {
                let mut v = l.clone();
                v[1] = format!("{}  plugins-{PLATFORM}.tsv", sha256(&tsv));
                joined(&v)
            }),
            ("c8 CRLF", joined(&l).replace('\n', "\r\n")),
            ("c9 binary mark", {
                let mut v = l.clone();
                v[0] = format!("{} *{}", hash_of(&l[0]), file_of(&l[0]));
                joined(&v)
            }),
            ("c10 path", {
                let mut v = l.clone();
                v[1] = format!("{}  ./{}", hash_of(&l[1]), file_of(&l[1]));
                joined(&v)
            }),
            ("c11 every archive and one twice", {
                let mut v = l.clone();
                v.push(l[0].clone());
                joined(&v)
            }),
            ("c12 one hash of another archive", {
                let mut v = l.clone();
                v[0] = format!("{}  {}", hash_of(&l[1]), file_of(&l[0]));
                joined(&v)
            }),
        ];
        let runs: Vec<(&str, Split)> = cases
            .into_iter()
            .map(|(what, list)| {
                let a = Artifacts::new();
                a.set_list(&list);
                (what, a.run())
            })
            .collect();
        // Every case that was not refused, named at once.
        let taken: Vec<&str> = runs
            .iter()
            .filter(|(_, r)| r.run.code != 1)
            .map(|(what, _)| *what)
            .collect();
        assert!(taken.is_empty(), "not refused: {taken:?}");
        for (what, r) in &runs {
            assert!(r.run.output.contains(PLATFORM), "{what}: {:?}", r.run);
        }
        // Only the list of the platform is missing.
        let a = Artifacts::new();
        std::fs::remove_file(a.list_path()).expect("remove list");
        let r = a.run();
        assert_eq!(r.run, 1, "missing list");
        r.assert_one_message("missing list");
        assert!(
            r.stderr.contains("publish: ")
                && r.stderr.contains(&format!("SHA256SUMS-{PLATFORM}.txt")),
            "missing list: {:?}",
            r.stderr
        );
    }

    /// A change of the TSV lines (the header line first) into the text of a TSV.
    type TsvChange = Box<dyn Fn(&[String]) -> String>;

    #[test]
    fn the_verify_step_takes_right_tsv_lists() {
        let cases: Vec<(&str, TsvChange)> = vec![
            ("final newline", Box::new(|l: &[String]| joined(l))),
            (
                "no final newline",
                Box::new(|l: &[String]| joined(l).trim_end_matches('\n').to_string()),
            ),
            (
                "rows in another order",
                Box::new(|l: &[String]| {
                    let mut v = l.to_vec();
                    v[1..].reverse();
                    joined(&v)
                }),
            ),
        ];
        for (what, change) in cases {
            let a = Artifacts::new();
            a.set_tsv(&change(&a.tsv_lines()));
            let r = a.run();
            assert_eq!(r.run, 0, "{what}");
            a.assert_dist_is_verified(what);
        }
    }

    #[test]
    fn the_verify_step_refuses_a_tsv_that_release_check_refuses() {
        let probe = Artifacts::new();
        let l = probe.tsv_lines();
        let with = |i: usize, row: String| {
            let mut v = l.clone();
            v[i] = row;
            joined(&v)
        };
        let hash_of = |row: &str| row.rsplit('\t').next().expect("hash").to_string();
        let cases: Vec<(&str, String)> = vec![
            ("t3 empty file", String::new()),
            ("t4 header line only", joined(&l[..1])),
            ("t5 a row twice, one row missing", with(2, l[1].clone())),
            (
                "t6 one hash of another archive",
                with(1, l[1].replace(&hash_of(&l[1]), &hash_of(&l[2]))),
            ),
            ("t7 one row missing and a blank last line", {
                format!("{}\n", joined(&l[..l.len() - 1]))
            }),
            (
                "t8 another platform column",
                with(
                    1,
                    l[1].replacen(&format!("\t{PLATFORM}\t"), "\tlinux-arm64\t", 1),
                ),
            ),
            ("t9 CRLF", joined(&l).replace('\n', "\r\n")),
            ("t11 a sixth column", with(1, format!("{}\textra", l[1]))),
            ("t12 junk header line", with(0, "junk".into())),
            ("t14 NUL at the end of a row", {
                let mut v = l.clone();
                v[1].push('\0');
                joined(&v)
            }),
            ("t15 the last row once more", {
                let mut v = l.clone();
                v.push(l[l.len() - 1].clone());
                joined(&v)
            }),
            ("t16 rows only, one twice", {
                let mut v = l[1..].to_vec();
                v.push(l[1].clone());
                joined(&v)
            }),
            (
                "t17 another id column",
                with(1, l[1].replacen("com.tasty.p0\t", "com.tasty.px\t", 1)),
            ),
            ("t18 a blank line between rows", {
                let mut v = l.clone();
                v.insert(2, String::new());
                joined(&v)
            }),
            (
                "t19 another version column",
                with(1, l[1].replacen("\t0.1.0\t", "\t0.2.0\t", 1)),
            ),
            ("space after the header line", with(0, format!("{} ", l[0]))),
        ];
        let runs: Vec<(&str, Split)> = cases
            .into_iter()
            .map(|(what, tsv)| {
                let a = Artifacts::new();
                a.set_tsv(&tsv);
                (what, a.run())
            })
            .collect();
        // Every case that was not refused, named at once.
        let taken: Vec<&str> = runs
            .iter()
            .filter(|(_, r)| r.run.code != 1)
            .map(|(what, _)| *what)
            .collect();
        assert!(taken.is_empty(), "not refused: {taken:?}");
        for (what, r) in &runs {
            assert!(r.run.output.contains(PLATFORM), "{what}: {:?}", r.run);
        }
        // release-check.sh reports the TSV once, and the step adds no message.
        let (what, r) = &runs[2];
        r.assert_one_message(what);
        assert!(
            r.stderr.contains(&format!(
                "publish: plugins-{PLATFORM}.tsv does not list the archives of SHA256SUMS-{PLATFORM}.txt"
            )),
            "{what}: {:?}",
            r.stderr
        );
        // t13: only the TSV of the platform is missing.
        let a = Artifacts::new();
        std::fs::remove_file(a.tsv_path()).expect("remove TSV");
        let r = a.run();
        assert_eq!(r.run, 1, "t13 missing TSV");
        r.assert_one_message("t13 missing TSV");
        assert!(
            r.stderr
                .contains(&format!("publish: cannot read plugins-{PLATFORM}.tsv")),
            "t13 missing TSV: {:?}",
            r.stderr
        );
    }

    /// The message of release-check.sh archives for an artifact of PLATFORM.
    fn archives_message() -> String {
        format!(
            "publish: {PLATFORM}: the artifact has a file whose name a SHA256SUMS line cannot hold"
        )
    }

    /// Writes `name` into the artifact folder of PLATFORM.
    fn add_file(a: &Artifacts, name: &str, text: &str) -> PathBuf {
        let path = a.platform_dir().join(name);
        std::fs::write(&path, text).expect("write file");
        path
    }

    #[test]
    fn the_verify_step_refuses_an_artifact_file_name_that_a_list_cannot_hold() {
        let mut cases: Vec<(&str, Artifacts)> = Vec::new();
        // n1: an archive name with a line break.
        let a = Artifacts::new();
        add_file(&a, "x\ny-linux-x64.tar.gz", "x");
        cases.push(("n1 line break in an archive name", a));
        // n2: the parts of a name with a line break are files of the list too, so a
        // line count of the names takes the archives.
        let a = Artifacts::new();
        let mut lines = a.lines();
        for line in lines.drain(5..) {
            std::fs::remove_file(a.platform_dir().join(&line[66..])).expect("remove archive");
        }
        let p_txt = add_file(&a, "p.txt", "p");
        let q = add_file(&a, &format!("q-{PLATFORM}.tar.gz"), "q");
        add_file(&a, &format!("p.txt\nq-{PLATFORM}.tar.gz"), "pq");
        lines.push(format!("{}  p.txt", sha256(&p_txt)));
        lines.push(format!("{}  q-{PLATFORM}.tar.gz", sha256(&q)));
        lines.push(format!("{}  q-{PLATFORM}.tar.gz", sha256(&q)));
        a.set_list(&joined(&lines));
        cases.push(("n2 the parts of a name with a line break listed", a));
        // n3: another file with a line break.
        let a = Artifacts::new();
        add_file(&a, "notes\nx.txt", "x");
        cases.push(("n3 line break in another file name", a));
        // n4: an archive whose name starts with a dot, not listed.
        let a = Artifacts::new();
        add_file(&a, &format!(".x-0.1.0-{PLATFORM}.tar.gz"), "x");
        cases.push(("n4 an archive name with a dot first", a));
        // o2: an archive renamed with a dot first and listed so, and one more file.
        let a = Artifacts::new();
        let name = a.lines()[0][66..].to_string();
        let dotted = format!(".{name}");
        std::fs::rename(a.platform_dir().join(&name), a.platform_dir().join(&dotted))
            .expect("rename");
        a.set_list(&joined(&a.lines()).replace(&name, &dotted));
        a.set_tsv(
            &joined(&a.tsv_lines()).replace(&format!("\t{name}\t"), &format!("\t{dotted}\t")),
        );
        add_file(&a, "notes.txt", "notes");
        cases.push(("o2 a listed archive name with a dot first", a));
        let runs: Vec<(&str, Split)> = cases.iter().map(|(what, a)| (*what, a.run())).collect();
        // Every case that was not refused, named at once.
        let taken: Vec<&str> = runs
            .iter()
            .filter(|(_, r)| r.run.code != 1)
            .map(|(what, _)| *what)
            .collect();
        assert!(taken.is_empty(), "not refused: {taken:?}");
        for (what, r) in &runs {
            r.assert_one_message(what);
            assert!(
                r.stderr.contains(&archives_message()),
                "{what}: {:?}",
                r.stderr
            );
        }
    }

    #[test]
    fn the_verify_step_uploads_only_the_files_it_checked() {
        // o1: a file of another platform's folder with the name of a checked archive.
        let a = Artifacts::new();
        let name = a.lines()[0][66..].to_string();
        std::fs::write(
            a.artifacts().join("plugins-linux-arm64").join(&name),
            "other bytes",
        )
        .expect("write");
        let r = a.run();
        assert_eq!(r.run, 0, "o1");
        a.assert_dist_is_verified("o1");
        // A file that no list names is left out.
        let a = Artifacts::new();
        add_file(&a, "notes.txt", "notes");
        let r = a.run();
        assert_eq!(r.run, 0, "extra file");
        a.assert_dist_is_verified("extra file");
    }

    #[test]
    fn the_verify_step_never_replaces_a_release_file() {
        // Only a platform named twice reaches the check: the names of two platforms differ.
        let a = Artifacts::new();
        let r = a.run_on(&format!("{} {PLATFORM}", a.platforms));
        assert_eq!(r.run, 1);
        let errors: Vec<&str> = r
            .run
            .output
            .lines()
            .filter(|l| l.starts_with("error: ") || l.starts_with("::error::"))
            .collect();
        assert_eq!(
            errors,
            [format!(
                "::error::{PLATFORM}: com.tasty.p0-0.1.0-{PLATFORM}.tar.gz is already in the release files"
            )],
            "{:?}",
            r.run
        );
    }

    #[test]
    fn the_verify_step_reports_a_bad_line_once() {
        // c2: the right list, then a line that is no "<sha256>  <file>", without a newline.
        let a = Artifacts::new();
        let list = format!("{}junk", joined(&a.lines()));
        a.set_list(&list);
        let r = a.run();
        assert_eq!(r.run, 1);
        r.assert_one_message("junk last line");
        assert!(
            r.stderr.contains(&format!(
                "publish: unexpected line in SHA256SUMS-{PLATFORM}.txt: 'junk'"
            )),
            "{:?}",
            r.stderr
        );
    }
}

/// The step of the release-meta job that runs the epaint release test, and that test.
const TIE_STEP: &str = "Tie the locked epaint to the tasty fork row";
const TIE_TEST: &str = "the_locked_epaint_is_the_tasty_fork_row_at_release";

/// The step of the release-meta job that reads each manifest's min_tasty_version in its
/// one-line form, and the release test it runs.
const MIN_TASTY_STEP: &str = "Read the minimum Tasty of each manifest in its one-line form";
const MIN_TASTY_TEST: &str = "each_manifest_names_its_minimum_tasty_on_one_plain_line_at_release";

/// The condition of the release-meta job: a manual candidate run, and a tag run once
/// create-release made the draft.
const RELEASE_META_IF: &str = "if: ${{ !cancelled() && (needs.create-release.result == 'success' || github.event_name == 'workflow_dispatch') }}";

/// The steps of a job, each the text of one `- ` item under its `steps:` key, with the
/// comment lines that follow it.
fn steps(job: &str) -> Vec<String> {
    let Some(at) = job.find("\n    steps:\n") else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for line in job[at + "\n    steps:\n".len()..].lines() {
        if line.starts_with("      - ") {
            out.push(String::new());
        }
        if let Some(last) = out.last_mut() {
            last.push_str(line);
            last.push('\n');
        }
    }
    out
}

/// The `run: |` block of a step item, without its indentation.
fn step_run(step: &str) -> String {
    let mut lines = step.lines();
    let Some(run) = lines.by_ref().find(|l| l.trim() == "run: |") else {
        return String::new();
    };
    let indent = run.len() - run.trim_start().len() + 2;
    let mut script = String::new();
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        if line.len() - line.trim_start().len() < indent {
            break;
        }
        script.push_str(&line[indent..]);
        script.push('\n');
    }
    script
}

/// The value after `key` in `text` up to the next blank, without quotes, and with the
/// workflow expression of the runner temp folder written as the shell variable.
fn path_after(text: &str, key: &str) -> Option<String> {
    let rest = text[text.find(key)? + key.len()..].replace("${{ runner.temp }}", "$RUNNER_TEMP");
    let value = rest.split_whitespace().next()?;
    Some(value.trim_matches('"').to_owned())
}

/// Why the head of the release-meta job `meta_job` might let a candidate or tag run go on
/// without its steps.
fn release_meta_head_problems(meta_job: &str) -> Vec<String> {
    let mut out = Vec::new();
    let head = &meta_job[..meta_job.find("\n    steps:\n").unwrap_or(meta_job.len())];
    if head.contains("continue-on-error") {
        out.push("the release-meta job may fail and go on".to_owned());
    }
    let job_ifs: Vec<&str> = head
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("if:"))
        .collect();
    if job_ifs != [RELEASE_META_IF] {
        out.push(format!(
            "the release-meta job may skip a candidate or tag run: {job_ifs:?}"
        ));
    }
    out
}

/// Why the step `item` might not run the `pin` test `test` by name and fail unless it
/// passed, and why `pin` might run that test with the other tests.
fn release_test_step_problems(item: &str, test: &str, pin: &str) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["if:", "continue-on-error:"] {
        if item.lines().any(|l| l.trim_start().starts_with(key)) {
            out.push(format!("the step of {test} has {key}"));
        }
    }
    let run = step_run(item);
    for needle in [
        "cargo test --locked -p plugin-pin-check --test pin",
        "--ignored --exact ",
        "grep -q 'test result: ok. 1 passed'",
    ] {
        if !run.contains(needle) {
            out.push(format!("the step of {test} lacks {needle}"));
        }
    }
    if !run
        .split_whitespace()
        .any(|w| w.trim_end_matches(')') == test)
    {
        out.push(format!("the step does not run {test}"));
    }
    match pin_test_body(pin, test) {
        Ok((ignored, _)) if !ignored => out.push(format!("{test} is not ignored")),
        Ok(_) => {}
        Err(e) => out.push(e),
    }
    out
}

/// Whether the test `test` of `pin` is ignored, and its body; an error unless `pin`
/// defines it once.
fn pin_test_body<'a>(pin: &'a str, test: &str) -> Result<(bool, &'a str), String> {
    let defs: Vec<usize> = pin
        .match_indices(&format!("fn {test}()"))
        .map(|(i, _)| i)
        .collect();
    let [i] = defs.as_slice() else {
        return Err(format!("pin.rs defines {test} {} times", defs.len()));
    };
    let before: Vec<&str> = pin[..*i].lines().rev().take(3).collect();
    let ignored = before.iter().any(|l| l.starts_with("#[ignore"));
    let body = &pin[*i..];
    Ok((ignored, &body[..body.find("\n}\n").unwrap_or(body.len())]))
}

/// Why `publish` of `wf` might start without the release-meta job.
fn publish_needs_release_meta(wf: &str) -> Option<String> {
    let publish = job(wf, "publish");
    let needs = publish
        .lines()
        .find(|l| l.trim_start().starts_with("needs:"))
        .unwrap_or("");
    (!needs
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .any(|n| n == "release-meta"))
    .then(|| format!("publish does not need release-meta: {needs}"))
}

/// Why the release-meta job of `wf` might not run the epaint release test of `pin` on the
/// file it uploads before publish, with `meta_sh` as scripts/release-meta.sh.
fn epaint_release_tie_problems(wf: &str, pin: &str, meta_sh: &str) -> Vec<String> {
    let meta_job = job(wf, "release-meta");
    let mut out = release_meta_head_problems(&meta_job);
    let items = steps(&meta_job);
    let at = |pred: &dyn Fn(&str) -> bool| -> Vec<usize> {
        (0..items.len())
            .filter(|&i| pred(items[i].lines().next().unwrap_or("").trim()))
            .collect()
    };
    let write = at(&|first| first == "- name: Write release-meta.toml");
    let tie = at(&|first| first == format!("- name: {TIE_STEP}"));
    let upload = at(&|first| first.starts_with("- uses: actions/upload-artifact@"));
    let ([w], [t], [u]) = (write.as_slice(), tie.as_slice(), upload.as_slice()) else {
        out.push(format!(
            "release-meta needs one write, one {TIE_STEP:?} and one upload step: {} {} {}",
            write.len(),
            tie.len(),
            upload.len()
        ));
        return out;
    };
    if !(w < t && t < u) {
        out.push("the tie step is not between the write and the upload".to_owned());
    }
    let tie_item = &items[*t];
    out.extend(release_test_step_problems(tie_item, TIE_TEST, pin));
    let run = step_run(tie_item);

    // The tie step reads the file the write step wrote, and the upload step uploads it.
    let written = path_after(&step_run(&items[*w]), "--out ");
    let checked = path_after(&run, "TASTY_RELEASE_META=");
    let uploaded = path_after(&items[*u], "path: ");
    if written.is_none() || written != checked || written != uploaded {
        out.push(format!(
            "written {written:?}, checked {checked:?}, uploaded {uploaded:?}"
        ));
    }
    if !items[*u].lines().any(|l| l.trim() == "name: release-meta") {
        out.push("the upload is not the artifact release-meta".to_owned());
    }

    // publish waits for release-meta and reads that artifact.
    let publish = job(wf, "publish");
    out.extend(publish_needs_release_meta(wf));
    let file = uploaded
        .as_deref()
        .and_then(|p| p.rsplit('/').next())
        .unwrap_or("");
    if !publish.contains(&format!("meta=\"$ARTIFACTS/release-meta/{file}\""))
        || !publish.contains("missing artifact release-meta")
    {
        out.push(format!("publish does not stop without release-meta/{file}"));
    }

    // The test reads the file.
    if let Ok((_, body)) = pin_test_body(pin, TIE_TEST)
        && !body.contains("\"TASTY_RELEASE_META\"")
    {
        out.push(format!("{TIE_TEST} does not read TASTY_RELEASE_META"));
    }

    // scripts/release-meta.sh stops on a row it cannot tie, wherever it runs.
    if !meta_sh.lines().any(|l| l == ". scripts/lib/epaint-row.sh")
        || !meta_sh.lines().any(|l| {
            l.starts_with("epaint_patch_tree=$(release_meta_epaint_value ")
                && l.ends_with(") || exit 1")
        })
    {
        out.push("release-meta.sh does not stop on a row it cannot tie".to_owned());
    }
    out
}

fn release_files() -> (String, String, String) {
    let read = |rel: &str| {
        std::fs::read_to_string(support::repo_file(rel))
            .unwrap_or_else(|e| panic!("read {rel}: {e}"))
    };
    (
        read(".github/workflows/release.yml"),
        read("crates/plugin-pin-check/tests/pin.rs"),
        read("scripts/release-meta.sh"),
    )
}

/// The tie of the locked epaint to the epaint row of tasty runs only at release, so the
/// release-meta job must run it on every release run, before publish can take the file.
#[test]
fn release_meta_job_ties_epaint_to_the_tasty_row_before_publish() {
    let (wf, pin, meta_sh) = release_files();
    let p = epaint_release_tie_problems(&wf, &pin, &meta_sh);
    assert!(p.is_empty(), "{p:#?}");
}

/// Each way of dropping the tie from a release run is caught.
#[test]
fn the_epaint_release_tie_check_catches_each_way_to_drop_it() {
    let (wf, pin, meta_sh) = release_files();
    let tie_at = wf
        .find(&format!("      - name: {TIE_STEP}\n"))
        .expect("the tie step");
    let upload_at = wf[tie_at..]
        .find("      - uses: actions/upload-artifact@")
        .map(|i| tie_at + i)
        .expect("the upload step");
    let tie_item = &wf[tie_at..upload_at];
    let package_at = wf.find("\n  package:\n").expect("the package job") + 1;
    let moved = format!(
        "{}{}{}{}",
        &wf[..tie_at],
        &wf[upload_at..package_at - 1],
        tie_item.trim_end_matches('\n'),
        &wf[package_at - 1..]
    );
    let swap = |from: &str, to: &str| {
        assert_eq!(wf.matches(from).count(), 1, "{from}");
        wf.replace(from, to)
    };
    let named = format!("      - name: {TIE_STEP}\n");
    // The package job has the same condition, so only the one of release-meta changes.
    let job_if = format!("    {RELEASE_META_IF}\n");
    let meta_at = wf
        .find("\n  release-meta:\n")
        .expect("the release-meta job");
    let meta_if = |to: &str| {
        let at = meta_at
            + wf[meta_at..]
                .find(&job_if)
                .expect("the release-meta condition");
        format!("{}{to}{}", &wf[..at], &wf[at + job_if.len()..])
    };
    let cases = [
        (
            "no tie step",
            format!("{}{}", &wf[..tie_at], &wf[upload_at..]),
            meta_sh.clone(),
        ),
        (
            "another test name",
            swap(
                &format!("--exact {TIE_TEST} "),
                &format!("--exact {TIE_TEST}x "),
            ),
            meta_sh.clone(),
        ),
        (
            "if: false",
            swap(&named, &format!("{named}        if: false\n")),
            meta_sh.clone(),
        ),
        (
            "continue-on-error",
            swap(&named, &format!("{named}        continue-on-error: true\n")),
            meta_sh.clone(),
        ),
        ("after the upload", moved, meta_sh.clone()),
        ("job if: false", meta_if("    if: false\n"), meta_sh.clone()),
        (
            "job skips the candidate run",
            meta_if("    if: ${{ !cancelled() && needs.create-release.result == 'success' }}\n"),
            meta_sh.clone(),
        ),
        (
            "publish does not need release-meta",
            swap(
                "needs: [create-release, release-meta, package, audit]",
                "needs: [create-release, package, audit]",
            ),
            meta_sh.clone(),
        ),
        (
            "release-meta.sh goes on",
            wf.clone(),
            meta_sh.replacen(" Cargo.lock) || exit 1", " Cargo.lock)", 1),
        ),
        (
            "another uploaded file",
            swap(
                "path: ${{ runner.temp }}/release-meta/release-meta.toml",
                "path: ${{ runner.temp }}/release-meta/other.toml",
            ),
            meta_sh.clone(),
        ),
        (
            "another checked file",
            swap(
                "TASTY_RELEASE_META=\"$RUNNER_TEMP/release-meta/release-meta.toml\"",
                "TASTY_RELEASE_META=\"$RUNNER_TEMP/other.toml\"",
            ),
            meta_sh.clone(),
        ),
        (
            "another artifact name",
            swap(
                "          name: release-meta\n          path:",
                "          name: release-meta-x\n          path:",
            ),
            meta_sh.clone(),
        ),
    ];
    assert_ne!(
        meta_sh, cases[8].2,
        "the release-meta.sh case changes the script"
    );
    for (why, wf, meta_sh) in cases {
        let p = epaint_release_tie_problems(&wf, &pin, &meta_sh);
        assert!(!p.is_empty(), "{why}: not caught");
    }
}

/// Why the release-meta job of `wf` might not read each manifest's min_tasty_version in its
/// one-line form, with the release test of `pin`, before publish.
fn min_tasty_release_problems(wf: &str, pin: &str) -> Vec<String> {
    let meta_job = job(wf, "release-meta");
    let mut out = release_meta_head_problems(&meta_job);
    let items = steps(&meta_job);
    let named: Vec<&String> = items
        .iter()
        .filter(|i| i.lines().next().unwrap_or("").trim() == format!("- name: {MIN_TASTY_STEP}"))
        .collect();
    match named.as_slice() {
        [item] => out.extend(release_test_step_problems(item, MIN_TASTY_TEST, pin)),
        other => out.push(format!(
            "release-meta needs one {MIN_TASTY_STEP:?} step: {}",
            other.len()
        )),
    }
    out.extend(publish_needs_release_meta(wf));
    out
}

/// The reading of each manifest's min_tasty_version in its one-line form runs only at
/// release, so the release-meta job must run it on every release run, before publish.
#[test]
fn release_meta_job_reads_the_minimum_tasty_in_its_one_line_form() {
    let (wf, pin, _) = release_files();
    let p = min_tasty_release_problems(&wf, &pin);
    assert!(p.is_empty(), "{p:#?}");
}

/// Each way of dropping the min_tasty reading from a release run is caught.
#[test]
fn the_min_tasty_release_check_catches_each_way_to_drop_it() {
    let (wf, pin, _) = release_files();
    let named = format!("      - name: {MIN_TASTY_STEP}\n");
    let at = wf.find(&named).expect("the min_tasty step");
    let end = at
        + wf[at + named.len()..]
            .find("\n      - ")
            .map(|i| i + named.len() + 1)
            .expect("the step after it");
    let swap = |text: &str, from: &str, to: &str| {
        assert_eq!(text.matches(from).count(), 1, "{from}");
        text.replace(from, to)
    };
    let ignore = format!(
        "#[ignore = \"release: run by name in the release-meta job of release.yml\"]\nfn {MIN_TASTY_TEST}()"
    );
    let cases = [
        (
            "no step",
            format!("{}{}", &wf[..at], &wf[end..]),
            pin.clone(),
        ),
        (
            "another test name",
            swap(
                &wf,
                &format!("--exact {MIN_TASTY_TEST} "),
                &format!("--exact {MIN_TASTY_TEST}x "),
            ),
            pin.clone(),
        ),
        (
            "if: false",
            swap(&wf, &named, &format!("{named}        if: false\n")),
            pin.clone(),
        ),
        (
            "continue-on-error",
            swap(
                &wf,
                &named,
                &format!("{named}        continue-on-error: true\n"),
            ),
            pin.clone(),
        ),
        (
            "publish does not need release-meta",
            swap(
                &wf,
                "needs: [create-release, release-meta, package, audit]",
                "needs: [create-release, package, audit]",
            ),
            pin.clone(),
        ),
        (
            "the test runs with the other tests",
            wf.clone(),
            swap(&pin, &ignore, &format!("fn {MIN_TASTY_TEST}()")),
        ),
    ];
    for (why, wf, pin) in cases {
        let p = min_tasty_release_problems(&wf, &pin);
        assert!(!p.is_empty(), "{why}: not caught");
    }
}

const AUDIT_RUN: &str = "scripts/check.sh audit";
const AUDIT_INSTALL_STEP: &str = "Install cargo-audit (runner tool cache)";
const RELEASE_RUNNER: &str = "runs-on: [self-hosted, Linux, X64]";
/// The condition of publish: GitHub adds `success() &&` to a condition without a status
/// function, so publish starts only when every job it needs succeeded.
const PUBLISH_IF: &str = "if: github.event_name == 'push'";
/// Top-level env keys that would change the installed cargo-audit, the tool that
/// `cargo audit` finds, or the toolchain.
const AUDIT_TOOL_ENV_KEYS: [&str; 4] = [
    "CARGO_AUDIT_VERSION",
    "CARGO_HOME",
    "PATH",
    "RUSTUP_TOOLCHAIN",
];

/// The value of the one-line `run:` of a step item, if it has one.
fn step_run_line(step: &str) -> Option<&str> {
    step.lines()
        .map(|l| l.trim().trim_start_matches("- "))
        .find_map(|l| l.strip_prefix("run: "))
        .map(str::trim)
        .filter(|v| *v != "|")
}

/// A step item without its comment and blank lines.
fn step_body(step: &str) -> String {
    step.lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .map(|l| format!("{}\n", l.trim_end()))
        .collect()
}

/// The lines of the block under the key line `key` (such as `env:`) at `indent` spaces in
/// `text`, up to the first line indented no deeper.
fn block(text: &str, key: &str, indent: usize) -> Option<String> {
    let head = format!("\n{}{key}\n", " ".repeat(indent));
    let at = text.find(&head)? + head.len();
    let mut out = String::new();
    for line in text[at..].lines() {
        if !line.trim().is_empty() && line.len() - line.trim_start().len() <= indent {
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    Some(out)
}

/// The part of a job before its `steps:` key.
fn job_head(job: &str) -> &str {
    &job[..job.find("\n    steps:\n").unwrap_or(job.len())]
}

/// The audit job of `wf`, or why `wf` does not have exactly one.
fn audit_job(wf: &str, which: &str) -> Result<String, String> {
    match wf.matches("\n  audit:\n").count() {
        1 => Ok(job(wf, "audit")),
        n => Err(format!("{which} has {n} audit jobs")),
    }
}

/// Whether the step item `item` has the name `name`.
fn is_named(item: &str, name: &str) -> bool {
    item.lines().next().unwrap_or("").trim() == format!("- name: {name}")
}

/// A step the audit job must hold: its name in messages, and whether a step item is it.
type StepFinder = (&'static str, fn(&String) -> bool);

/// The indices in `items` of the checkout, the PATH setup, the toolchain, the install,
/// and the audit steps, or why one of them is not there exactly once.
fn audit_step_order(items: &[String], which: &str) -> Result<[usize; 5], String> {
    let finders: [StepFinder; 5] = [
        ("checkout", |i| i.contains("uses: actions/checkout@")),
        ("Setup PATH", |i| is_named(i, "Setup PATH")),
        ("Show toolchain", |i| is_named(i, "Show toolchain")),
        (AUDIT_INSTALL_STEP, |i| is_named(i, AUDIT_INSTALL_STEP)),
        (AUDIT_RUN, |i| step_run_line(i) == Some(AUDIT_RUN)),
    ];
    let mut at = [0; 5];
    for (k, (what, find)) in finders.iter().enumerate() {
        let hits: Vec<usize> = (0..items.len()).filter(|&j| find(&items[j])).collect();
        let [j] = hits.as_slice() else {
            return Err(format!(
                "the {which} audit job has {} {what} steps",
                hits.len()
            ));
        };
        at[k] = *j;
    }
    if !at.windows(2).all(|w| w[0] < w[1]) {
        return Err(format!(
            "the {which} audit job runs its steps out of order: {at:?}"
        ));
    }
    Ok(at)
}

/// Why the release run of `release_wf` might publish without the advisory check that the
/// audit job of `ci_wf` runs, on the commit it releases.
fn release_audit_problems(release_wf: &str, ci_wf: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (wf, which) in [(release_wf, "release.yml"), (ci_wf, "ci.yml")] {
        let env = block(wf, "env:", 0).unwrap_or_default();
        for key in AUDIT_TOOL_ENV_KEYS {
            if env
                .lines()
                .any(|l| l.trim_start().starts_with(&format!("{key}:")))
            {
                out.push(format!("the top-level env of {which} sets {key}"));
            }
        }
    }
    for needle in ["\n  workflow_dispatch:\n", "\n  push:\n    tags: ['v*']\n"] {
        if !release_wf.contains(needle) {
            out.push(format!("release.yml lacks the trigger {needle:?}"));
        }
    }
    let publish = job(release_wf, "publish");
    let publish_head = job_head(&publish);
    let publish_ifs: Vec<&str> = publish_head
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("if:"))
        .collect();
    if publish_ifs != [PUBLISH_IF] {
        out.push(format!(
            "publish may start after a failed job: {publish_ifs:?}"
        ));
    }
    if publish_head.contains("continue-on-error") {
        out.push("publish may fail and go on".to_owned());
    }
    let needs = publish_head
        .lines()
        .find(|l| l.trim_start().starts_with("needs:"))
        .unwrap_or("");
    // A comment is not a need: `needs: [a] # audit` does not wait for audit.
    let needs = needs.split('#').next().unwrap_or("");
    if !needs
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .any(|n| n == "audit")
    {
        out.push(format!("publish does not need audit: {needs}"));
    }

    let (rel, ci) = match (
        audit_job(release_wf, "release.yml"),
        audit_job(ci_wf, "ci.yml"),
    ) {
        (Ok(rel), Ok(ci)) => (rel, ci),
        (rel, ci) => {
            out.extend(rel.err());
            out.extend(ci.err());
            return out;
        }
    };
    let head = job_head(&rel);
    for key in ["needs:", "if:", "continue-on-error"] {
        if head.lines().any(|l| l.trim_start().starts_with(key)) {
            out.push(format!("the release.yml audit job has {key} on the job"));
        }
    }
    let runs_on: Vec<&str> = head
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("runs-on:"))
        .collect();
    if runs_on != [RELEASE_RUNNER] {
        out.push(format!("the release.yml audit job runs on {runs_on:?}"));
    }
    for line in rel.lines().map(|l| l.trim().trim_start_matches("- ")) {
        if line.starts_with("if:") || line.starts_with("continue-on-error") {
            out.push(format!("the release.yml audit job has {line}"));
        }
    }
    if rel.contains("working-directory") {
        out.push("the release.yml audit job sets a working directory".to_owned());
    }
    let env = |j: &str| block(job_head(j), "env:", 4).unwrap_or_default();
    let version = |j: &str| {
        env(j)
            .lines()
            .find_map(|l| {
                l.trim()
                    .strip_prefix("CARGO_AUDIT_VERSION:")
                    .map(|v| v.trim().to_owned())
            })
            .unwrap_or_default()
    };
    if version(&rel).is_empty() || version(&rel) != version(&ci) {
        out.push(format!(
            "the release.yml audit job installs cargo-audit {:?}, ci.yml {:?}",
            version(&rel),
            version(&ci)
        ));
    }
    if env(&rel) != env(&ci) {
        out.push("the env of the two audit jobs differs".to_owned());
    }

    let (rel_items, ci_items) = (steps(&rel), steps(&ci));
    let order = (
        audit_step_order(&rel_items, "release.yml"),
        audit_step_order(&ci_items, "ci.yml"),
    );
    let (Ok(r), Ok(c)) = order else {
        out.extend(order.0.err());
        out.extend(order.1.err());
        return out;
    };
    let checkout = &rel_items[r[0]];
    if step_body(checkout)
        .lines()
        .any(|l| l.trim_start().starts_with("with:"))
    {
        out.push("the checkout of the release.yml audit job has with:".to_owned());
    }
    let pin = |i: &str| {
        i.lines()
            .map(str::trim)
            .find(|l| l.contains("uses: actions/checkout@"))
            .map(str::to_owned)
    };
    if pin(checkout) != pin(&ci_items[c[0]]) {
        out.push("the two audit jobs check out with another action".to_owned());
    }
    let (rel_install, ci_install) = (step_run(&rel_items[r[3]]), step_run(&ci_items[c[3]]));
    if rel_install.is_empty() || rel_install != ci_install {
        out.push("the two audit jobs install cargo-audit differently".to_owned());
    }
    for k in [1, 3, 4] {
        if step_body(&rel_items[r[k]]) != step_body(&ci_items[c[k]]) {
            out.push(format!("the step {k} of the two audit jobs differs"));
        }
        if ci_items[c[k]]
            .lines()
            .any(|l| l.trim_start().starts_with("env:"))
        {
            out.push(format!("the step {k} of the ci.yml audit job has env:"));
        }
    }
    out
}

fn audit_files() -> (String, String) {
    let read = |rel: &str| {
        std::fs::read_to_string(support::repo_file(rel))
            .unwrap_or_else(|e| panic!("read {rel}: {e}"))
    };
    (
        read(".github/workflows/release.yml"),
        read(".github/workflows/ci.yml"),
    )
}

/// A dependency with an advisory in a published release is a release problem, and
/// the audit job of ci.yml runs only by hand, so every release run must run the same
/// advisory check on the commit it releases, and publish must wait for it.
#[test]
fn release_workflow_runs_the_advisory_check_of_ci_before_publish() {
    let (rel, ci) = audit_files();
    let p = release_audit_problems(&rel, &ci);
    assert!(p.is_empty(), "{p:#?}");
}

/// Each way of dropping the advisory check from a release run, or of making it check
/// something else than ci.yml checks, is caught.
#[test]
fn the_release_audit_check_catches_each_way_to_drop_it() {
    let (wf, ci) = audit_files();
    let aj = job(&wf, "audit");
    let pj = job(&wf, "publish");
    let swap = |text: &str, from: &str, to: &str| {
        assert_eq!(text.matches(from).count(), 1, "{from}");
        text.replace(from, to)
    };
    let in_audit = |from: &str, to: &str| swap(&wf, &aj, &swap(&aj, from, to));
    let in_publish = |from: &str, to: &str| swap(&wf, &pj, &swap(&pj, from, to));
    let at = aj.find("\n    steps:\n").expect("the steps of audit") + "\n    steps:\n".len();
    let items = steps(&aj);
    assert_eq!(
        format!("{}{}", &aj[..at], items.concat()),
        aj,
        "the steps rebuild the job"
    );
    let reorder = |order: &[usize]| {
        let moved: String = order.iter().map(|&i| items[i].as_str()).collect();
        swap(&wf, &aj, &format!("{}{moved}", &aj[..at]))
    };
    let n = items.len();
    assert_eq!(n, 5, "the five steps of the audit job");
    let run_step = "      - name: cargo audit\n";
    let install_step = format!("      - name: {AUDIT_INSTALL_STEP}\n");
    let cases = [
        ("no audit job", swap(&wf, "\n  audit:\n", "\n  audit-x:\n")),
        ("two audit jobs", swap(&wf, &aj, &format!("{aj}{aj}"))),
        (
            "job if: false",
            in_audit("    runs-on:", "    if: false\n    runs-on:"),
        ),
        (
            "job continue-on-error",
            in_audit("    runs-on:", "    continue-on-error: true\n    runs-on:"),
        ),
        (
            "job needs",
            in_audit("    runs-on:", "    needs: create-release\n    runs-on:"),
        ),
        (
            "step if: false",
            in_audit(run_step, &format!("{run_step}        if: false\n")),
        ),
        (
            "step continue-on-error",
            in_audit(
                run_step,
                &format!("{run_step}        continue-on-error: true\n"),
            ),
        ),
        (
            "another command",
            in_audit(
                "run: scripts/check.sh audit\n",
                "run: scripts/check.sh licenses\n",
            ),
        ),
        (
            "a run block",
            in_audit(
                "run: scripts/check.sh audit\n",
                "run: |\n          scripts/check.sh audit || true\n",
            ),
        ),
        (
            "another version",
            in_audit("CARGO_AUDIT_VERSION: 0.22.2", "CARGO_AUDIT_VERSION: 0.21.0"),
        ),
        ("another install", in_audit(" --locked --root", " --root")),
        (
            "the check runner",
            in_audit("runs-on: [self-hosted, Linux, X64]", "runs-on: [X64-check]"),
        ),
        (
            "another ref",
            in_audit(
                "# v7.0.1\n",
                "# v7.0.1\n        with:\n          ref: develop\n",
            ),
        ),
        (
            "publish does not need audit",
            in_publish(
                "needs: [create-release, release-meta, package, audit]",
                "needs: [create-release, release-meta, package]",
            ),
        ),
        (
            "audit only in a comment of needs",
            in_publish(
                "needs: [create-release, release-meta, package, audit]",
                "needs: [create-release, release-meta, package] # audit",
            ),
        ),
        (
            "publish always",
            in_publish(
                PUBLISH_IF,
                "if: ${{ always() && github.event_name == 'push' }}",
            ),
        ),
        (
            "publish not cancelled",
            in_publish(
                PUBLISH_IF,
                "if: ${{ !cancelled() && github.event_name == 'push' }}",
            ),
        ),
        ("install after the check", reorder(&[0, 1, 2, 4, 3])),
        ("the check before checkout", reorder(&[4, 0, 1, 2, 3])),
        ("no manual run", swap(&wf, "\n  workflow_dispatch:\n", "\n")),
        (
            "step env of the version",
            in_audit(
                &install_step,
                &format!("{install_step}        env:\n          CARGO_AUDIT_VERSION: 0.21.0\n"),
            ),
        ),
        (
            "step env of the Cargo home",
            in_audit(
                run_step,
                &format!("{run_step}        env:\n          CARGO_HOME: /tmp/x\n"),
            ),
        ),
        (
            "job env of the Cargo home",
            in_audit(
                "      CARGO_AUDIT_VERSION: 0.22.2\n",
                "      CARGO_AUDIT_VERSION: 0.22.2\n      CARGO_HOME: /tmp/x\n",
            ),
        ),
        (
            "top-level env of the toolchain",
            swap(&wf, "\nenv:\n", "\nenv:\n  RUSTUP_TOOLCHAIN: stable\n"),
        ),
    ];
    for (why, wf) in cases {
        let p = release_audit_problems(&wf, &ci);
        assert!(!p.is_empty(), "{why}: not caught");
    }
}
