//! The plugin version check leaves Rust doc comments out of the comparison
//! (`strip_comments` in scripts/check-plugin-version-bump.sh). That holds only while no
//! macro puts them into a binary, as clap derive does with help text. This test fails when a
//! crate whose source the check compares, a workspace member or a git dependency, depends on
//! a crate known to read them. crates.io crates are compared by their lock entry, so what
//! they depend on does not matter.
//!
//! The list is not complete, and a macro of our own that reads doc attributes is not found.

mod support;

const DOC_COMMENT_READERS: [&str; 12] = [
    "argh",
    "bpaf",
    "clap",
    "clap_derive",
    "displaydoc",
    "documented",
    "gumdrop",
    "schemars",
    "structopt",
    "strum",
    "strum_macros",
    "utoipa",
];

/// "<package> -> <dependency>" for each compared package of `lock` that depends on a reader,
/// and the number of compared packages.
fn readers_in(lock: &toml::Table) -> (Vec<String>, usize) {
    let mut found = Vec::new();
    let mut compared = 0;
    for package in lock["package"].as_array().expect("[[package]] list") {
        let source = package.get("source").and_then(|s| s.as_str());
        if source.is_some_and(|s| !s.starts_with("git+")) {
            continue;
        }
        compared += 1;
        let name = package["name"].as_str().expect("package name");
        let deps = package.get("dependencies").and_then(|d| d.as_array());
        for dep in deps.into_iter().flatten() {
            // "name", or "name version" when the lock holds several versions.
            let dep = dep.as_str().expect("dependency entry");
            let dep = dep.split(' ').next().unwrap_or(dep);
            if DOC_COMMENT_READERS.contains(&dep) {
                found.push(format!("{name} -> {dep}"));
            }
        }
    }
    (found, compared)
}

#[test]
fn no_compared_crate_uses_a_macro_that_reads_doc_comments() {
    let path = support::repo_file("Cargo.lock");
    let lock: toml::Table = toml::from_str(
        &std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}")),
    )
    .unwrap_or_else(|e| panic!("parse {path}: {e}"));
    let (found, compared) = readers_in(&lock);
    assert!(compared > 0, "no workspace member or git package in {path}");
    assert!(
        found.is_empty(),
        "these crates may put doc comments into a binary: {found:?}. Drop the dependency, or \
         make scripts/check-plugin-version-bump.sh compare doc comments as content"
    );
}

#[test]
fn a_reader_is_found_in_members_and_git_packages_only() {
    let lock: toml::Table = toml::from_str(
        r#"
[[package]]
name = "member"
dependencies = ["clap 4.0.0", "serde"]

[[package]]
name = "from-git"
source = "git+https://example.invalid/x#0"
dependencies = ["strum"]

[[package]]
name = "from-crates-io"
source = "registry+https://example.invalid/index"
dependencies = ["displaydoc"]
"#,
    )
    .expect("parse the sample lock");
    let (found, compared) = readers_in(&lock);
    assert_eq!(found, ["member -> clap", "from-git -> strum"]);
    assert_eq!(compared, 2);
}
