//! Checks that the check workflows start only on a `v*` tag push and by hand. Branch pushes
//! and pull requests start none (decided 2026-12-27): during development the local hooks and
//! `scripts/check.sh` are the only checks. See docs/ci.md.

use plugin_guards::repo_root;
use tasty_doc_guards::workflow_triggers::{PushTrigger, automatic_job_names, push_trigger};

const CHECK_WORKFLOWS: [&str; 2] = ["ci.yml", "plugin-version-check.yml"];

/// The workflow text with CRLF turned into LF, so a checkout on Windows reads the same.
fn read_workflow(file: &str) -> String {
    let path = repo_root().join(".github/workflows").join(file);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
        .replace("\r\n", "\n")
}

/// The lines under the top-level `on:`, trimmed, without blank and comment lines.
fn trigger_lines(text: &str) -> Vec<&str> {
    text.lines()
        .skip_while(|l| l.trim_end() != "on:")
        .skip(1)
        .take_while(|l| l.is_empty() || l.starts_with([' ', '#']))
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect()
}

#[test]
fn check_workflows_start_only_on_version_tags_and_by_hand() {
    for file in CHECK_WORKFLOWS {
        let text = read_workflow(file);
        assert_eq!(
            push_trigger(&text),
            Some(PushTrigger {
                present: true,
                path_filtered: false,
                tags_only: true,
            }),
            "{file}"
        );
        // The whole block, so any other trigger or filter fails here.
        assert_eq!(
            trigger_lines(&text),
            ["push:", "tags: ['v*']", "workflow_dispatch:"],
            "{file}"
        );
    }
}

/// On a tag push the `audit` job of release.yml runs the same check, so the one of ci.yml
/// must not run a second time.
#[test]
fn the_audit_job_of_ci_runs_only_by_hand() {
    let names = automatic_job_names("ci.yml", &read_workflow("ci.yml"))
        .unwrap_or_else(|why| panic!("cannot read the jobs of ci.yml:\n{}", why.join("\n")));
    assert!(names.iter().any(|n| n == "check"), "{names:?}");
    assert!(!names.iter().any(|n| n == "audit"), "{names:?}");
}
