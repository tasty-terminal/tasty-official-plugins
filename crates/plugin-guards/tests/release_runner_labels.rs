//! Checks that the release and promotion jobs still ask for the x64 Linux runner. The push
//! and pull request checks ask for a separate check label, which a runner may carry without
//! any other label; a release or promotion job that loses `X64` could then run on such a
//! runner, and the Linux release binaries would be built on a machine they do not target.
//!
//! The jobs are found by name and the `package` matrix row by its platform, not by their
//! labels, so a job that is renamed, removed, or moved to another label fails here too. The
//! check label itself is not named in this file.

use plugin_guards::repo_root;
use tasty_doc_guards::workflow_triggers::{JobSpan, job_spans};

/// Jobs that name their runner directly: (workflow file, job name).
const DIRECT_JOBS: [(&str, &str); 4] = [
    ("release.yml", "create-release"),
    ("release.yml", "release-meta"),
    ("release.yml", "publish"),
    ("promote.yml", "promote"),
];

/// The labels every one of these jobs must ask for.
const X64_LINUX: [&str; 3] = ["self-hosted", "Linux", "X64"];

const PACKAGE_JOB: &str = "package";
const PACKAGE_RUNS_ON: &str = "${{ matrix.runner }}";
const PACKAGE_PLATFORM: &str = "linux-x64";

/// The workflow text with CRLF turned into LF, so a checkout on Windows reads the same.
fn read_workflow(file: &str) -> String {
    let path = repo_root().join(".github/workflows").join(file);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
        .replace("\r\n", "\n")
}

fn spans(file: &str, text: &str) -> Vec<JobSpan> {
    job_spans(file, text).unwrap_or_else(|why| {
        panic!(
            "cannot read the jobs of .github/workflows/{file}:\n{}",
            why.join("\n")
        )
    })
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// Lines that hold YAML content: no blank lines and no comment lines.
fn code_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter(|l| {
        let t = l.trim_start();
        !t.is_empty() && !t.starts_with('#')
    })
}

/// The value of `key:` on this line, also as the first key of a sequence item.
fn value_of<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let bare = line.trim_start();
    let bare = bare.strip_prefix("- ").unwrap_or(bare);
    bare.strip_prefix(key)?.strip_prefix(':').map(str::trim)
}

/// A one-line flow sequence of plain words, such as `[self-hosted, Linux, X64]`. A block
/// sequence, an expression, a quoted label, or anything else is an error.
fn flow_sequence(value: &str) -> Result<Vec<String>, String> {
    let inner = value
        .strip_prefix('[')
        .and_then(|v| v.strip_suffix(']'))
        .ok_or_else(|| format!("not a one-line flow sequence: {value:?}"))?;
    let labels: Vec<String> = inner.split(',').map(|l| l.trim().to_string()).collect();
    for l in &labels {
        let plain = !l.is_empty()
            && l.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !plain {
            return Err(format!("not a plain label {l:?} in {value:?}"));
        }
    }
    Ok(labels)
}

fn has_label(labels: &[String], want: &str) -> bool {
    labels.iter().any(|l| l.eq_ignore_ascii_case(want))
}

fn asks_for_x64_linux(labels: &[String]) -> bool {
    X64_LINUX.iter().all(|want| has_label(labels, want))
}

/// The `runs-on:` values of a job body.
fn runs_on_values(body: &str) -> Vec<&str> {
    code_lines(body)
        .filter_map(|l| {
            let t = l.trim_start();
            t.starts_with("runs-on:")
                .then(|| value_of(l, "runs-on"))
                .flatten()
        })
        .collect()
}

/// The rows of the job's one `include:` list, each as its (key, value) pairs in order.
fn include_rows(body: &str) -> Result<Vec<Vec<(String, String)>>, String> {
    let lines: Vec<&str> = code_lines(body).collect();
    let heads: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].trim() == "include:")
        .collect();
    let [head] = heads[..] else {
        return Err(format!("expected one include: list, found {}", heads.len()));
    };
    let base = indent_of(lines[head]);
    let mut rows: Vec<Vec<(String, String)>> = Vec::new();
    let mut item_indent = None;
    for line in &lines[head + 1..] {
        let indent = indent_of(line);
        if indent <= base {
            break;
        }
        let t = line.trim_start();
        let starts_item = t.starts_with("- ");
        let item = *item_indent.get_or_insert(indent);
        if starts_item && indent == item {
            rows.push(Vec::new());
        } else if indent <= item {
            return Err(format!("unexpected line in include: {line:?}"));
        }
        let row = rows
            .last_mut()
            .ok_or_else(|| format!("include: does not start with an item: {line:?}"))?;
        let pair = t.strip_prefix("- ").unwrap_or(t);
        let (k, v) = pair
            .split_once(':')
            .ok_or_else(|| format!("not a key: value line in include: {line:?}"))?;
        row.push((k.trim().to_string(), v.trim().to_string()));
    }
    Ok(rows)
}

fn unquote(v: &str) -> &str {
    v.trim_matches(|c| c == '"' || c == '\'')
}

fn find<'a>(spans: &'a [JobSpan], name: &str) -> Option<&'a JobSpan> {
    spans.iter().find(|s| s.name == name)
}

fn check_direct_job(file: &str, job: &str, spans: &[JobSpan], errors: &mut Vec<String>) {
    let Some(span) = find(spans, job) else {
        errors.push(format!("{file}: job {job} is missing"));
        return;
    };
    let values = runs_on_values(&span.body);
    let [value] = values[..] else {
        errors.push(format!(
            "{file}: job {job} has {} runs-on: lines, expected one",
            values.len()
        ));
        return;
    };
    match flow_sequence(value) {
        Ok(labels) if asks_for_x64_linux(&labels) => {}
        Ok(labels) => errors.push(format!(
            "{file}: job {job} asks for {labels:?}, which lacks one of {X64_LINUX:?}"
        )),
        Err(why) => errors.push(format!("{file}: job {job} runs-on: {why}")),
    }
}

fn check_package(spans: &[JobSpan], errors: &mut Vec<String>) {
    let Some(span) = find(spans, PACKAGE_JOB) else {
        errors.push(format!("release.yml: job {PACKAGE_JOB} is missing"));
        return;
    };
    let values = runs_on_values(&span.body);
    if values != [PACKAGE_RUNS_ON] {
        errors.push(format!(
            "release.yml: job {PACKAGE_JOB} runs-on is {values:?}, expected [{PACKAGE_RUNS_ON:?}]"
        ));
    }
    let rows = match include_rows(&span.body) {
        Ok(rows) => rows,
        Err(why) => {
            errors.push(format!("release.yml: job {PACKAGE_JOB}: {why}"));
            return;
        }
    };
    // Every row with this platform counts, so a second row of the same name after the
    // right one cannot hide behind it.
    let matching: Vec<&Vec<(String, String)>> = rows
        .iter()
        .filter(|row| {
            row.iter()
                .any(|(k, v)| k == "platform" && unquote(v) == PACKAGE_PLATFORM)
        })
        .collect();
    let [row] = matching[..] else {
        errors.push(format!(
            "release.yml: job {PACKAGE_JOB} has {} matrix rows with platform {PACKAGE_PLATFORM}, expected one",
            matching.len()
        ));
        return;
    };
    let runners: Vec<&str> = row
        .iter()
        .filter(|(k, _)| k == "runner")
        .map(|(_, v)| v.as_str())
        .collect();
    let [runner] = runners[..] else {
        errors.push(format!(
            "release.yml: package row {PACKAGE_PLATFORM} has {} runner: keys, expected one",
            runners.len()
        ));
        return;
    };
    match flow_sequence(runner) {
        Ok(labels) if asks_for_x64_linux(&labels) => {}
        Ok(labels) => errors.push(format!(
            "release.yml: package row {PACKAGE_PLATFORM} asks for {labels:?}, which lacks one of {X64_LINUX:?}"
        )),
        Err(why) => errors.push(format!(
            "release.yml: package row {PACKAGE_PLATFORM} runner: {why}"
        )),
    }
}

/// Every other `runs-on:` and `runner:` of the file that asks for `Linux` must also ask
/// for `X64`. A GitHub-hosted label such as `ubuntu-24.04-arm` has no `Linux` element.
fn check_other_linux_labels(file: &str, text: &str, errors: &mut Vec<String>) {
    for line in code_lines(text) {
        let Some(value) = value_of(line, "runs-on").or_else(|| value_of(line, "runner")) else {
            continue;
        };
        if value == PACKAGE_RUNS_ON {
            continue;
        }
        match flow_sequence(value) {
            Ok(labels) if has_label(&labels, "Linux") && !has_label(&labels, "X64") => {
                errors.push(format!("{file}: {labels:?} asks for Linux without X64"));
            }
            Ok(_) => {}
            Err(why) => errors.push(format!("{file}: {why}")),
        }
    }
}

#[test]
fn release_and_promotion_jobs_ask_for_the_x64_linux_runner() {
    let mut errors = Vec::new();
    let release = read_workflow("release.yml");
    let promote = read_workflow("promote.yml");
    let release_spans = spans("release.yml", &release);
    let promote_spans = spans("promote.yml", &promote);
    for (file, job) in DIRECT_JOBS {
        let spans = if file == "release.yml" {
            &release_spans
        } else {
            &promote_spans
        };
        check_direct_job(file, job, spans, &mut errors);
    }
    check_package(&release_spans, &mut errors);
    check_other_linux_labels("release.yml", &release, &mut errors);
    check_other_linux_labels("promote.yml", &promote, &mut errors);
    assert!(
        errors.is_empty(),
        "release and promotion jobs must keep asking for {X64_LINUX:?} (see docs/ci.md#platforms-and-runners):\n{}",
        errors.join("\n")
    );
}
