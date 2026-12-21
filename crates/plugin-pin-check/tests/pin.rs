//! Checks that the plugin crates are the workspace members the build list
//! names, that every tasty crate comes from one pinned tasty commit, that
//! each plugin manifest version matches its crate version, that every plugin
//! manifest requires the same minimum Tasty, and that each
//! plugin's PLUGIN_ID constant matches its manifest id, and that no package comes
//! from a path outside the repository or from a path [patch] in the committed
//! manifest and cargo config, which a clean clone cannot build. It also ties the
//! Lucide and Feather license texts and the Lucide version to tasty at the pin, and the
//! Lucide row of THIRD_PARTY_LICENSES.md to the plugins that link tasty-icons. epaint comes
//! from the fork commit that tasty locks at the pin. The tie to the epaint row of tasty, and
//! the reading of each manifest's min_tasty_version as promotion check 8 reads it, are
//! release tests that the release-meta job of release.yml runs by name.
//!
//! The source checks read Cargo.lock, which is what the build uses.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use tasty_doc_guards::epaint_fork;
use tasty_doc_guards::floored_walk::{CountedOn, Descend, Floor, Walked, walk_with_floor};
use tasty_plugin_manifest::Manifest;

const TASTY_GIT: &str = "https://github.com/tasty-terminal/tasty";
const PLUGIN_PREFIX: &str = "tasty-plugin-";

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crate sits two levels below the workspace root")
        .to_path_buf()
}

fn read_root_file(name: &str) -> String {
    std::fs::read_to_string(workspace_root().join(name))
        .unwrap_or_else(|e| panic!("read {name}: {e}"))
}

/// Locked package entry: (version, source).
type LockEntry = (String, String);

/// Cargo.lock packages by name. Each name may appear with several versions.
fn lock_packages() -> BTreeMap<String, Vec<LockEntry>> {
    parse_lock_packages(&read_root_file("Cargo.lock"), "Cargo.lock")
}

/// Packages by name from the text of a Cargo.lock; `what` names it in panics.
fn parse_lock_packages(text: &str, what: &str) -> BTreeMap<String, Vec<LockEntry>> {
    let lock: toml::Table = text.parse().unwrap_or_else(|e| panic!("parse {what}: {e}"));
    let mut out: BTreeMap<String, Vec<LockEntry>> = BTreeMap::new();
    let packages = lock["package"]
        .as_array()
        .unwrap_or_else(|| panic!("package array in {what}"));
    for p in packages {
        let get = |k: &str| p.get(k).and_then(|v| v.as_str()).unwrap_or_default();
        out.entry(get("name").to_owned())
            .or_default()
            .push((get("version").to_owned(), get("source").to_owned()));
    }
    out
}

/// The single pinned rev, after checking every tasty entry in Cargo.toml uses it.
fn pinned_rev() -> String {
    let text = read_root_file("Cargo.toml");
    let mut revs = BTreeSet::new();
    for line in text.lines().filter(|l| l.contains(TASTY_GIT)) {
        let rest = line
            .split_once("rev = \"")
            .unwrap_or_else(|| panic!("tasty git dependency without rev: {line}"))
            .1;
        let rev = rest.split_once('"').expect("closing quote of rev").0;
        revs.insert(rev.to_owned());
    }
    assert_eq!(
        revs.len(),
        1,
        "Cargo.toml pins tasty at several revs: {revs:?}"
    );
    let rev = revs.into_iter().next().unwrap_or_default();
    assert_eq!(rev.len(), 40, "pin must be a full commit sha: {rev}");
    rev
}

fn pinned_source() -> String {
    let rev = pinned_rev();
    format!("git+{TASTY_GIT}?rev={rev}#{rev}")
}

/// The plugin list in scripts/check.sh, the single list the build uses.
fn script_plugins() -> BTreeSet<String> {
    let script = read_root_file("scripts/check.sh");
    let start = script.find("\nPLUGINS=(").expect("PLUGINS=( in check.sh");
    let body = &script[start + "\nPLUGINS=(".len()..];
    let end = body.find(')').expect("closing ) of PLUGINS");
    body[..end].split_whitespace().map(str::to_owned).collect()
}

/// The library-only crates in scripts/check.sh (LIBS).
fn script_libs() -> BTreeSet<String> {
    let script = read_root_file("scripts/check.sh");
    let start = script.find("\nLIBS=(").expect("LIBS=( in check.sh");
    let body = &script[start + "\nLIBS=(".len()..];
    let end = body.find(')').expect("closing ) of LIBS");
    body[..end].split_whitespace().map(str::to_owned).collect()
}

fn cargo_metadata() -> Value {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let out = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--locked"])
        .current_dir(workspace_root())
        .output()
        .expect("run cargo metadata");
    assert!(
        out.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse cargo metadata")
}

/// The tasty-plugin-* workspace members, each with whether it builds a binary.
fn member_plugins() -> BTreeMap<String, bool> {
    let meta = cargo_metadata();
    let members: BTreeSet<&str> = meta["workspace_members"]
        .as_array()
        .expect("workspace_members")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    meta["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .filter(|p| members.contains(p["id"].as_str().unwrap_or_default()))
        .filter_map(|p| {
            let name = p["name"].as_str()?;
            if !name.starts_with(PLUGIN_PREFIX) {
                return None;
            }
            let has_bin = p["targets"].as_array()?.iter().any(|t| {
                t["kind"]
                    .as_array()
                    .is_some_and(|k| k.iter().any(|k| k == "bin"))
            });
            Some((name.to_owned(), has_bin))
        })
        .collect()
}

/// Directory of the pinned tasty checkout, found through tasty-plugin-manifest.
fn tasty_checkout() -> PathBuf {
    let meta = cargo_metadata();
    let pkg = meta["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .find(|p| p["name"] == "tasty-plugin-manifest")
        .expect("tasty-plugin-manifest in metadata");
    assert_eq!(pkg["source"].as_str(), Some(pinned_source().as_str()));
    Path::new(pkg["manifest_path"].as_str().expect("manifest_path"))
        .ancestors()
        .nth(3)
        .expect("checkout root above crates/tasty-plugin-manifest/Cargo.toml")
        .to_path_buf()
}

/// Cargo.lock packages of the pinned tasty checkout.
fn tasty_lock_packages() -> BTreeMap<String, Vec<LockEntry>> {
    let path = tasty_checkout().join("Cargo.lock");
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    parse_lock_packages(&text, "the tasty Cargo.lock")
}

/// The locked versions of one crate, or an empty set when it is not locked.
fn locked_versions(lock: &BTreeMap<String, Vec<LockEntry>>, name: &str) -> BTreeSet<String> {
    lock.get(name)
        .into_iter()
        .flatten()
        .map(|(version, _)| version.clone())
        .collect()
}

fn show_versions(versions: &BTreeSet<String>) -> String {
    if versions.is_empty() {
        "(none)".to_owned()
    } else {
        versions.iter().cloned().collect::<Vec<_>>().join(", ")
    }
}

#[test]
fn build_list_matches_workspace_members() {
    let members = member_plugins();
    assert_eq!(
        members.len(),
        13,
        "expected thirteen plugin crates: {members:?}"
    );
    let names: BTreeSet<String> = members.keys().cloned().collect();
    assert_eq!(script_plugins(), names, "PLUGINS in scripts/check.sh");
    let libs: BTreeSet<String> = members
        .iter()
        .filter(|(_, has_bin)| !**has_bin)
        .map(|(name, _)| name.clone())
        .collect();
    assert_eq!(script_libs(), libs, "LIBS in scripts/check.sh");
}

#[test]
fn all_tasty_crates_come_from_one_pinned_commit() {
    let expected = pinned_source();
    let lock = lock_packages();

    let plugins = script_plugins();
    for plugin in &plugins {
        let entries = lock
            .get(plugin)
            .unwrap_or_else(|| panic!("{plugin} missing from Cargo.lock"));
        assert_eq!(entries.len(), 1, "{plugin} locked more than once");
        assert_eq!(entries[0].1, "", "{plugin} must be a local workspace crate");
    }
    for (name, entries) in &lock {
        for (_, source) in entries {
            if source.contains("github.com/tasty-terminal/tasty") {
                assert_eq!(source, &expected, "{name}");
            } else if name.starts_with(PLUGIN_PREFIX) {
                assert!(
                    plugins.contains(name),
                    "{name} comes from {source:?}, not from this repository or the pin"
                );
            }
        }
    }
}

/// The commit of a lock source git+<url>?rev=<sha>#<the same sha> with a 40 digit sha, or
/// None for any other form. The url is not read.
fn source_sha(source: &str) -> Option<&str> {
    let rest = source.strip_prefix("git+")?;
    let (url, query) = rest.split_once('?')?;
    if url.is_empty() || url.contains('#') {
        return None;
    }
    let (rev, frag) = query.strip_prefix("rev=")?.split_once('#')?;
    let is_sha = rev.len() == 40 && rev.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    (is_sha && rev == frag).then_some(rev)
}

/// The one locked epaint of a Cargo.lock in the form git+<url>?rev=<sha>#<the same sha>:
/// its version and commit, or the problem.
fn locked_epaint(ours: &str) -> Result<(String, String), String> {
    let mine = parse_lock_packages(ours, "Cargo.lock");
    let entries = mine.get("epaint").map(Vec::as_slice).unwrap_or_default();
    let [(version, source)] = entries else {
        return Err(format!(
            "Cargo.lock locks epaint {} times (once expected)",
            entries.len()
        ));
    };
    let Some(sha) = source_sha(source) else {
        return Err(format!(
            "the locked epaint source is not git+<url>?rev=<sha>#<the same sha>: {source}"
        ));
    };
    Ok((version.clone(), sha.to_owned()))
}

/// What ties the epaint of this Cargo.lock (`ours`) to the tasty Cargo.lock: one locked
/// epaint, in the form git+<url>?rev=<sha>#<the same sha>, at the commit of the tasty lock.
/// The url of this source is not compared; the tasty lock is read with fork_sha, which
/// checks the url of tasty too. The tie to the epaint row of tasty is
/// epaint_row_problems, which runs at release.
fn epaint_lock_problems(ours: &str, tasty: &str) -> Vec<String> {
    let sha = match locked_epaint(ours) {
        Ok((_, sha)) => sha,
        Err(e) => return vec![e],
    };
    let mut out = Vec::new();
    let theirs = parse_lock_packages(tasty, "the tasty Cargo.lock");
    match theirs.get("epaint").map(Vec::as_slice) {
        Some([(_, s)]) => match epaint_fork::fork_sha(s) {
            Ok(t) if t != sha => out.push(format!(
                "epaint is locked at {sha}, the tasty Cargo.lock at {t}"
            )),
            Ok(_) => {}
            Err(e) => out.push(format!("the tasty Cargo.lock: {e}")),
        },
        other => out.push(format!(
            "the tasty Cargo.lock locks epaint {} times (once expected)",
            other.map_or(0, <[_]>::len)
        )),
    }
    out
}

/// What ties the epaint of this Cargo.lock (`ours`) to the epaint row of tasty: one locked
/// epaint at the row version, in the form git+<url>?rev=<sha>#<the same sha>, at the
/// commit of the row. The url of this source is not compared; the row is read with
/// fork_sha, which checks the url of the row too. The row only feeds epaint_patch_tree of
/// release-meta.toml, so this runs at release (the_locked_epaint_is_the_tasty_fork_row_at_release).
fn epaint_row_problems(ours: &str, row: &epaint_fork::ForkRow) -> Vec<String> {
    let (version, sha) = match locked_epaint(ours) {
        Ok(v) => v,
        Err(e) => return vec![e],
    };
    let mut out = Vec::new();
    if version != row.version {
        out.push(format!(
            "Cargo.lock locks epaint {version}, the epaint row of tasty {}",
            row.version
        ));
    }
    match epaint_fork::fork_sha(row.source) {
        Ok(r) if r != sha => out.push(format!(
            "epaint is locked at {sha}, the epaint row of tasty at {r}"
        )),
        Ok(_) => {}
        Err(e) => out.push(format!("the epaint row of tasty: {e}")),
    }
    out
}

#[test]
fn epaint_comes_from_the_fork_commit_tasty_locks_at_the_pin() {
    let ours = read_root_file("Cargo.lock");
    let tasty_lock = tasty_checkout().join("Cargo.lock");
    let tasty = std::fs::read_to_string(&tasty_lock)
        .unwrap_or_else(|e| panic!("read {}: {e}", tasty_lock.display()));
    let problems = epaint_lock_problems(&ours, &tasty);
    assert!(problems.is_empty(), "{problems:#?}");

    // Cargo only warns about a [patch] that matches nothing, and records it here.
    let table: toml::Table = ours.parse().expect("parse Cargo.lock");
    assert!(
        !table.contains_key("patch"),
        "Cargo.lock records an unused [patch]: {:?}",
        table.get("patch")
    );

    // The fork takes emath, ecolor and epaint_default_fonts by workspace path; the second
    // [patch] table points them back at the crates.io copies tasty checked.
    let common = epaint_fork::common_crate_problems(&ours);
    assert!(common.is_empty(), "{common:#?}");

    // The atlas patches are in the epaint that the build reads.
    let locked = lock_packages();
    let locked_source = &locked["epaint"][0].1;
    let meta = cargo_metadata();
    let pkg = meta["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .find(|p| p["name"] == "epaint")
        .expect("epaint in metadata");
    assert_eq!(pkg["source"].as_str(), Some(locked_source.as_str()));
    let atlas = Path::new(pkg["manifest_path"].as_str().expect("manifest_path"))
        .parent()
        .expect("the epaint directory")
        .join("src/texture_atlas.rs");
    let source =
        std::fs::read_to_string(&atlas).unwrap_or_else(|e| panic!("read {}: {e}", atlas.display()));
    assert!(
        source
            .contains("while required_height >= image.height() && image.height() < image.width()"),
        "the atlas height limit is gone from the fork"
    );
    // epaint 0.37 draws glyphs in text/glyph_atlas.rs; the fork leaves one over the glyph
    // size limit blank there, before it is drawn.
    let glyphs = atlas.with_file_name("text").join("glyph_atlas.rs");
    let source = std::fs::read_to_string(&glyphs)
        .unwrap_or_else(|e| panic!("read {}: {e}", glyphs.display()));
    assert!(
        source.contains("if face.is_oversized_glyph(metrics, glyph_id, bin) {"),
        "the glyph size check is gone from the fork"
    );
}

fn epaint_lock_text(source: &str) -> String {
    format!("[[package]]\nname = \"epaint\"\nversion = \"0.31.1\"\nsource = \"{source}\"\n")
}

fn fork_source(url: &str, sha: &str) -> String {
    format!("git+{url}?rev={sha}#{sha}")
}

const FORK_A: &str = "68b3f02d85de99ac7a87e605566370c7653c3f78";
const FORK_B: &str = "0123456789abcdef0123456789abcdef01234567";
/// The url of the plugin lock in the synthetic cases. It differs from FORK_URL, which the
/// tasty lock and the row use, and that is allowed.
const OURS_URL: &str = "https://github.com/tasty-terminal/egui-fix";

/// Each tie of epaint_lock_problems catches its own mismatch. The values are fixed, not
/// those of the epaint row of tasty, so this runs with every test.
#[test]
fn the_epaint_lock_check_refuses_each_mismatch() {
    let tasty = epaint_lock_text(&fork_source(epaint_fork::FORK_URL, FORK_A));

    // The same commit, the plugin url differs from the tasty url: no problem.
    let ours = epaint_lock_text(&fork_source(OURS_URL, FORK_A));
    assert_eq!(epaint_lock_problems(&ours, &tasty), Vec::<String>::new());

    // The tasty lock is at another commit.
    let p = epaint_lock_problems(
        &ours,
        &epaint_lock_text(&fork_source(epaint_fork::FORK_URL, FORK_B)),
    );
    assert_eq!(p.len(), 1, "{p:#?}");
    assert!(p[0].contains("the tasty Cargo.lock at"), "{p:#?}");

    // A branch source whose fragment is the tasty commit is not a pinned rev.
    let branch = epaint_lock_text(&format!("git+{OURS_URL}?branch=x#{FORK_A}"));
    let p = epaint_lock_problems(&branch, &tasty);
    assert_eq!(p.len(), 1, "{p:#?}");
    assert!(
        p[0].contains("is not git+<url>?rev=<sha>#<the same sha>"),
        "{p:#?}"
    );

    // Two locked epaint packages.
    let p = epaint_lock_problems(&format!("{ours}\n{ours}"), &tasty);
    assert_eq!(p.len(), 1, "{p:#?}");
    assert!(p[0].contains("locks epaint 2 times"), "{p:#?}");
}

/// Each tie of epaint_row_problems catches its own mismatch, on fixed rows.
#[test]
fn the_epaint_row_check_refuses_each_mismatch() {
    let row = epaint_fork::ForkRow {
        version: "0.31.1",
        source: Box::leak(fork_source(epaint_fork::FORK_URL, FORK_A).into_boxed_str()),
        ..epaint_fork::ACTIVE
    };
    let ours = epaint_lock_text(&fork_source(OURS_URL, FORK_A));

    // The same commit and version, the plugin url differs from the row url: no problem.
    assert_eq!(epaint_row_problems(&ours, &row), Vec::<String>::new());

    // The row is at another commit.
    let other_sha = epaint_fork::ForkRow {
        source: Box::leak(fork_source(epaint_fork::FORK_URL, FORK_B).into_boxed_str()),
        ..row
    };
    let p = epaint_row_problems(&ours, &other_sha);
    assert_eq!(p.len(), 1, "{p:#?}");
    assert!(p[0].contains("the epaint row of tasty at"), "{p:#?}");

    // The row is at another version.
    let other_version = epaint_fork::ForkRow {
        version: "0.31.2",
        ..row
    };
    let p = epaint_row_problems(&ours, &other_version);
    assert_eq!(p.len(), 1, "{p:#?}");
    assert!(p[0].contains("the epaint row of tasty 0.31.2"), "{p:#?}");

    // The row names the same commit and version in a repository that is not the fork.
    let other_url = epaint_fork::ForkRow {
        source: Box::leak(fork_source(OURS_URL, FORK_A).into_boxed_str()),
        ..row
    };
    let p = epaint_row_problems(&ours, &other_url);
    assert_eq!(p.len(), 1, "{p:#?}");
    assert!(p[0].starts_with("the epaint row of tasty: "), "{p:#?}");
}

/// What a function of scripts/lib/epaint-row.sh prints for the arguments, with `stdin` on
/// its standard input.
fn epaint_row_lib(script: &str, args: &[&str], stdin: &str) -> String {
    use std::io::Write;
    let lib = workspace_root().join("scripts/lib/epaint-row.sh");
    let mut child = Command::new("bash")
        .args(["-c", &format!("source \"$0\" && {script}")])
        .arg(&lib)
        .args(args)
        .current_dir(workspace_root())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("run bash for {}: {e}", lib.display()));
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write to the epaint row reader");
    let out = child
        .wait_with_output()
        .expect("wait for the epaint row reader");
    assert!(
        out.status.success(),
        "the epaint row reader failed: {out:?}"
    );
    String::from_utf8(out.stdout)
        .expect("the reader prints UTF-8")
        .trim_end_matches('\n')
        .to_string()
}

/// The release check of epaint: the locked epaint is the one of the epaint row of tasty at
/// the pin (version, fork url, commit), the shell reader reads the tree of that row from the
/// pinned tasty, and the release-meta.toml at TASTY_RELEASE_META, read as tasty reads it,
/// records that tree. The release-meta job of release.yml runs it by name after it writes
/// that file and before it uploads it; nothing else runs it.
#[test]
#[ignore = "release: run by name in the release-meta job of release.yml"]
fn the_locked_epaint_is_the_tasty_fork_row_at_release() {
    let row = epaint_fork::ACTIVE;
    let problems = epaint_row_problems(&read_root_file("Cargo.lock"), &row);
    assert!(problems.is_empty(), "{problems:#?}");

    let checkout = tasty_checkout();
    let got = epaint_row_lib(
        "release_epaint_patch_tree \"$1\" \"$2\" Cargo.lock",
        &[&checkout.display().to_string(), &pinned_rev()],
        "",
    );
    assert_eq!(got, format!("tree\t{}", row.vendor_tree));

    let path = std::env::var_os("TASTY_RELEASE_META")
        .expect("TASTY_RELEASE_META names the release-meta.toml to check");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read {}: {e}", Path::new(&path).display()));
    let meta = tasty_doc_guards::official_plugins::parse_release_meta(&text)
        .unwrap_or_else(|e| panic!("tasty cannot read {}: {e:#?}", Path::new(&path).display()));
    assert_eq!(meta.release.epaint_patch_tree, row.vendor_tree);
}

/// epaint_patch_tree_of on a row text and a lock text.
fn epaint_tree_of(row: &str, lock: &str) -> String {
    epaint_row_lib("epaint_patch_tree_of - <(printf '%s' \"$1\")", &[lock], row)
}

fn row_text(source: &str, tree: &str) -> String {
    format!(
        "pub const ACTIVE: ForkRow = ForkRow {{\n    version: \"0.31.1\",\n    source: \"{source}\",\n    vendor_tree: \"{tree}\",\n    markers: 7,\n}};\n"
    )
}

#[test]
fn the_epaint_row_reader_refuses_what_it_cannot_tie() {
    let a = "68b3f02d85de99ac7a87e605566370c7653c3f78";
    let b = "0123456789abcdef0123456789abcdef01234567";
    let tree = "37251c43b1d13d12fb6d4c81f3589ace67a0ac12";
    let other_tree = "1111111111111111111111111111111111111111";
    let tasty_url = "https://github.com/zilhak/egui.git";
    let ours_url = "https://github.com/tasty-terminal/egui-fix";
    let row = row_text(&fork_source(tasty_url, a), tree);
    let lock = epaint_lock_text(&fork_source(ours_url, a));
    let ok = format!("tree\t{tree}");
    let refused = |row: &str, lock: &str, why: &str| {
        let got = epaint_tree_of(row, lock);
        assert!(got.starts_with("bad\t"), "{why}: {got}");
    };

    // Only the url differs: allowed.
    assert_eq!(epaint_tree_of(&row, &lock), ok, "the url is not compared");
    refused(
        &row,
        &epaint_lock_text(&fork_source(ours_url, b)),
        "the lock commit differs from the row",
    );
    refused(
        &row,
        &epaint_lock_text(&fork_source(ours_url, a)).replace("0.31.1", "0.31.2"),
        "the lock version differs from the row",
    );
    refused(
        &row,
        &format!("{lock}\n{lock}"),
        "two locked epaint packages",
    );
    refused(
        &row,
        "[[package]]\nname = \"epaint\"\nversion = \"0.31.1\"\n",
        "a locked epaint without a source",
    );
    refused("pub const OTHER: u32 = 1;\n", &lock, "no ACTIVE block");
    let before = row_text(&fork_source(tasty_url, a), other_tree)
        .replace("pub const ACTIVE", "pub const OLD");
    assert_eq!(
        epaint_tree_of(&format!("{before}{row}"), &lock),
        ok,
        "a value outside the ACTIVE block is not read"
    );
    refused(
        &row.replace(
            &format!("    vendor_tree: \"{tree}\",\n"),
            &format!("    vendor_tree: \"{tree}\",\n    vendor_tree: \"{other_tree}\",\n"),
        ),
        &lock,
        "two vendor_tree lines in the block",
    );
    refused(
        &row_text(&fork_source(tasty_url, a), &tree[..39]),
        &lock,
        "a 39 digit tree id",
    );
    refused(
        &row,
        &epaint_lock_text(&format!("git+{ours_url}?branch=x#{a}")),
        "a branch source with the row commit as its fragment",
    );
    refused(
        &row,
        &epaint_lock_text(&format!("git+{ours_url}?rev={a}#{b}")),
        "a rev and a fragment that differ in the lock",
    );
    refused(
        &row_text(&format!("git+{tasty_url}?rev={a}#{b}"), tree),
        &lock,
        "a rev and a fragment that differ in the row",
    );
}

#[test]
fn plugin_manifest_versions_match_crate_versions() {
    let crates = workspace_root().join("crates");
    let lock = lock_packages();
    let mut checked = 0;
    for plugin in script_plugins() {
        let dir = crates.join(&plugin);
        let cargo_toml: toml::Table = std::fs::read_to_string(dir.join("Cargo.toml"))
            .unwrap_or_else(|e| panic!("{plugin}: read Cargo.toml: {e}"))
            .parse()
            .unwrap_or_else(|e| panic!("{plugin}: parse Cargo.toml: {e}"));
        let crate_version = cargo_toml["package"]["version"]
            .as_str()
            .expect("package.version");
        assert_eq!(
            lock[&plugin][0].0, crate_version,
            "{plugin}: Cargo.lock version differs from Cargo.toml"
        );
        if !dir.join("tasty-plugin.toml").exists() {
            // Library crates such as tasty-plugin-agent-common have no manifest.
            continue;
        }
        // tasty's manifest parser drops unknown fields, so a leftover permissions
        // block would still load. Check the raw TOML instead.
        let raw: toml::Table = toml::from_str(
            &std::fs::read_to_string(dir.join("tasty-plugin.toml"))
                .unwrap_or_else(|e| panic!("{plugin}: read tasty-plugin.toml: {e}")),
        )
        .unwrap_or_else(|e| panic!("{plugin}: parse tasty-plugin.toml: {e}"));
        assert!(
            !raw.contains_key("permissions"),
            "{plugin}: tasty-plugin.toml must not declare top-level permissions"
        );
        let manifest = Manifest::read(&dir).unwrap_or_else(|e| panic!("{plugin}: {e:#}"));
        manifest
            .validate()
            .unwrap_or_else(|e| panic!("{plugin}: invalid manifest: {e:#}"));
        assert_eq!(
            manifest.version, crate_version,
            "{plugin}: tasty-plugin.toml version differs from Cargo.toml version"
        );
        checked += 1;
    }
    assert_eq!(checked, 11, "expected eleven plugin manifests");
}

/// What `min_tasty_of` in scripts/lib/min-tasty.sh, the reading of promotion check 8, prints
/// for a manifest with this text: "value<TAB>X", "none", or "bad<TAB>reason".
fn min_tasty_of(text: &str) -> String {
    use std::io::Write;
    let lib = workspace_root().join("scripts/lib/min-tasty.sh");
    let mut child = Command::new("bash")
        .args(["-c", "source \"$1\" && min_tasty_of -", "bash"])
        .arg(&lib)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("run bash for {}: {e}", lib.display()));
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(text.as_bytes())
        .expect("write the manifest to min_tasty_of");
    let out = child.wait_with_output().expect("wait for min_tasty_of");
    assert!(out.status.success(), "min_tasty_of failed: {out:?}");
    String::from_utf8(out.stdout)
        .expect("min_tasty_of prints UTF-8")
        .trim_end_matches('\n')
        .to_string()
}

/// The text of each plugin manifest with its top-level min_tasty_version, the value tasty's
/// TOML reading takes, by plugin.
fn manifest_minimums() -> BTreeMap<String, (String, String)> {
    let crates = workspace_root().join("crates");
    let mut out = BTreeMap::new();
    for plugin in script_plugins() {
        let path = crates.join(&plugin).join("tasty-plugin.toml");
        if !path.exists() {
            continue;
        }
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{plugin}: read tasty-plugin.toml: {e}"));
        let raw: toml::Table = toml::from_str(&text)
            .unwrap_or_else(|e| panic!("{plugin}: parse tasty-plugin.toml: {e}"));
        // A key inside a table such as [entry] is not the top-level key the host reads.
        let top = raw
            .get("min_tasty_version")
            .and_then(toml::Value::as_str)
            .unwrap_or_else(|| panic!("{plugin}: no top-level min_tasty_version string"))
            .to_owned();
        out.insert(plugin, (text, top));
    }
    assert_eq!(out.len(), 11, "expected eleven plugin manifests");
    out
}

/// Every plugin manifest requires the same minimum Tasty. The value is the top-level value
/// of the TOML and the one tasty's parser reads; its validate() judges the format as the
/// host does.
#[test]
fn plugin_manifests_require_the_same_minimum_tasty() {
    let crates = workspace_root().join("crates");
    let mut values = BTreeMap::new();
    for (plugin, (_, top)) in manifest_minimums() {
        let manifest =
            Manifest::read(&crates.join(&plugin)).unwrap_or_else(|e| panic!("{plugin}: {e:#}"));
        manifest
            .validate()
            .unwrap_or_else(|e| panic!("{plugin}: invalid manifest: {e:#}"));
        assert_eq!(
            manifest.min_tasty_version.as_deref(),
            Some(top.as_str()),
            "{plugin}: tasty's parser reads another min_tasty_version"
        );
        values.insert(plugin, top);
    }
    let distinct: BTreeSet<&String> = values.values().collect();
    assert_eq!(
        distinct.len(),
        1,
        "the plugin manifests require different minimum Tasty versions: {values:?}"
    );
}

/// Promotion check 8 reads each manifest of the tag commit with min_tasty_of, which takes
/// only a line `min_tasty_version = "X.Y.Z"` before the first table. That shape matters
/// only when a Release is promoted, so this is a release test: the release-meta job of
/// release.yml runs it by name before publish, on the candidate run and on the tag run;
/// nothing else runs it.
#[test]
#[ignore = "release: run by name in the release-meta job of release.yml"]
fn promotion_reads_the_minimum_tasty_of_each_manifest_at_release() {
    for (plugin, (text, top)) in manifest_minimums() {
        assert_eq!(
            min_tasty_of(&text),
            format!("value\t{top}"),
            "{plugin}: promotion check 8 does not read the top-level min_tasty_version"
        );
    }
}

/// A manifest of the shape check 8 reads, for the shape test below.
const SHAPE_BASE: &str = "id = \"com.example.shape\"\nversion = \"1.0.0\"\n\
                          min_tasty_version = \"1.2.3\"\nlang_dir = \"lang\"\n\n\
                          [entry]\ncommand = \"shape\"\n";

/// Manifests that are valid TOML with a top-level min_tasty_version, but in a shape check 8
/// cannot read, fail the release test above: it reads them with the same function. The
/// manifest is a fixed one, so this runs with every test run whatever the real manifests
/// hold.
#[test]
fn manifest_shapes_that_promotion_refuses_are_refused_here() {
    let base = SHAPE_BASE.to_owned();
    let line = "min_tasty_version = \"1.2.3\"".to_owned();
    let value = "1.2.3";
    let raw: toml::Table = toml::from_str(&base).expect("parse the fixed manifest");
    assert_eq!(raw["min_tasty_version"].as_str(), Some(value));
    assert_eq!(min_tasty_of(&base), format!("value\t{value}"));
    let shapes: Vec<(&str, String)> = vec![
        (
            "the name inside a multi-line string, the key escaped",
            format!(
                "review_note = \"\"\"\n{line}\n\"\"\"\n\"min_tasty_\\u0076ersion\" = \"{value}\""
            ),
        ),
        (
            "a multi-line string beside the line",
            format!("{line}\nnotes = \"\"\"\nfirst\n\"\"\""),
        ),
        ("a comment after the value", format!("{line} # review")),
        (
            "a second line that names the key",
            format!("{line}\n# min_tasty_version note"),
        ),
    ];
    for (why, replacement) in &shapes {
        let text = base.replacen(&line, replacement, 1);
        assert_ne!(text, base, "{why}: the fixture changed nothing");
        let raw: toml::Table =
            toml::from_str(&text).unwrap_or_else(|e| panic!("{why}: not TOML: {e}"));
        assert_eq!(
            raw.get("min_tasty_version").and_then(toml::Value::as_str),
            Some(value),
            "{why}: the fixture must keep the top-level value"
        );
        let read = min_tasty_of(&text);
        assert!(read.starts_with("bad\t"), "{why}: read as {read:?}");
    }
    // A quoted key before the first table.
    let quoted = base.replacen("\nlang_dir = ", "\n\"lang_dir\" = ", 1);
    assert_ne!(quoted, base, "the fixed manifest has a lang_dir line");
    let read = min_tasty_of(&quoted);
    assert!(read.starts_with("bad\t"), "a quoted key: read as {read:?}");
}

/// Crates whose types the egui-mesh wire carries as raw bytes between tasty and a
/// plugin. The wire checks only its header and sizes, so both sides must lock the
/// same versions.
const EGUI_FAMILY: [&str; 5] = ["egui", "epaint", "emath", "ecolor", "bytemuck"];

/// Crates of the family that every plugin build must lock.
const EGUI_REQUIRED: [&str; 2] = ["egui", "epaint"];

#[test]
fn egui_family_matches_the_tasty_lock_at_the_pin() {
    let ours = lock_packages();
    let tasty = tasty_lock_packages();
    for name in EGUI_REQUIRED {
        assert!(ours.contains_key(name), "{name} missing from Cargo.lock");
    }
    for name in EGUI_FAMILY {
        let our_versions = locked_versions(&ours, name);
        if our_versions.is_empty() {
            continue;
        }
        let tasty_versions = locked_versions(&tasty, name);
        assert!(
            our_versions == tasty_versions,
            "{name} {} != tasty lock {}",
            show_versions(&our_versions),
            show_versions(&tasty_versions)
        );
    }
}

const NOTICE_INVENTORY: &str = "THIRD_PARTY_LICENSES.md";
const LUCIDE_TEXT: &str = "LICENSES/Lucide-ISC.txt";
const FEATHER_TEXT: &str = "LICENSES/Feather-MIT.txt";

/// The trimmed cells of the single table row of `text` whose first cell starts with
/// "Lucide". `what` names the file in errors.
fn lucide_row(text: &str, what: &str) -> Result<Vec<String>, String> {
    let rows: Vec<&str> = text
        .lines()
        .filter(|l| l.trim_start().starts_with("| Lucide"))
        .collect();
    let [row] = rows.as_slice() else {
        return Err(format!(
            "{what}: expected one table row for Lucide, found {}",
            rows.len()
        ));
    };
    let cells: Vec<String> = row
        .trim()
        .trim_matches('|')
        .split('|')
        .map(|c| c.trim().to_owned())
        .collect();
    if cells.len() < 5 {
        return Err(format!("{what}: the Lucide row has {} cells", cells.len()));
    }
    Ok(cells)
}

/// What follows the plugin list in the "Included in" cell of the Lucide row.
const LUCIDE_CELL_SUFFIX: &str =
    " plugins (those whose own normal and build dependencies include tasty-icons)";

/// A list of names as English writes it: "a", "a and b", or "a, b, and c".
fn english_list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

/// The plugin names in the "Included in" cell of the Lucide row. The whole cell must be
/// the list of names, written as `english_list` writes it, followed by
/// `LUCIDE_CELL_SUFFIX`, so text added anywhere in the cell fails.
fn plugins_named_in(cell: &str) -> Result<BTreeSet<String>, String> {
    let list = cell.strip_suffix(LUCIDE_CELL_SUFFIX).ok_or_else(|| {
        format!(
            "the Lucide row's Included in cell {cell:?} does not end with {LUCIDE_CELL_SUFFIX:?}"
        )
    })?;
    let names: Vec<&str> = list
        .split(", ")
        .flat_map(|n| n.split(" and "))
        .map(|n| n.strip_prefix("and ").unwrap_or(n))
        .collect();
    let plain = |n: &&str| {
        !n.is_empty()
            && n.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    if !names.iter().all(plain) || english_list(&names) != list {
        return Err(format!(
            "the Lucide row's Included in cell {cell:?} is not a plain list of plugin names \
             followed by {LUCIDE_CELL_SUFFIX:?}"
        ));
    }
    Ok(names.into_iter().map(str::to_owned).collect())
}

fn read_bytes(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))
}

/// What is wrong with this repository's icon license texts and Lucide version against
/// the tasty checkout at `pin`. An empty list means they agree.
fn icon_notice_problems(repo: &Path, checkout: &Path, pin: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let ours = match std::fs::read_to_string(repo.join(NOTICE_INVENTORY))
        .map_err(|e| format!("read {NOTICE_INVENTORY}: {e}"))
        .and_then(|t| lucide_row(&t, NOTICE_INVENTORY))
    {
        Ok(cells) => cells,
        Err(e) => return vec![e],
    };
    let our_version = &ours[1];
    let texts = [LUCIDE_TEXT, FEATHER_TEXT];
    let present: Vec<bool> = texts.iter().map(|t| checkout.join(t).is_file()).collect();
    match (present[0], present[1]) {
        (true, true) => {
            for text in texts {
                match (
                    read_bytes(&repo.join(text)),
                    read_bytes(&checkout.join(text)),
                ) {
                    (Ok(a), Ok(b)) if a == b => {}
                    (Ok(_), Ok(_)) => problems.push(format!(
                        "{text} differs from the tasty checkout at the pin {pin}"
                    )),
                    (Err(e), _) | (_, Err(e)) => problems.push(e),
                }
            }
            match std::fs::read_to_string(checkout.join(NOTICE_INVENTORY))
                .map_err(|e| format!("read the tasty {NOTICE_INVENTORY}: {e}"))
                .and_then(|t| lucide_row(&t, "the tasty THIRD_PARTY_LICENSES.md"))
            {
                Ok(theirs) if &theirs[1] == our_version => {}
                Ok(theirs) => problems.push(format!(
                    "the Lucide version {our_version:?} differs from {:?} in tasty at the pin {pin}",
                    theirs[1]
                )),
                Err(e) => problems.push(e),
            }
        }
        (false, false) => problems.push(format!(
            "the tasty checkout at the pin {pin} has neither {LUCIDE_TEXT} nor {FEATHER_TEXT}"
        )),
        _ => {
            let missing: Vec<&str> = texts
                .iter()
                .zip(&present)
                .filter(|(_, p)| !**p)
                .map(|(t, _)| *t)
                .collect();
            problems.push(format!(
                "the tasty checkout at the pin {pin} has only one icon license text; {} is missing",
                missing.join(", ")
            ));
        }
    }
    problems
}

/// The icon license texts and the Lucide version match tasty at the pin.
#[test]
fn icon_license_texts_match_tasty_at_the_pin() {
    let problems = icon_notice_problems(&workspace_root(), &tasty_checkout(), &pinned_rev());
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Whether the normal and build dependencies of `package`, resolved for that package alone
/// on every target, include tasty-icons. Uses the call of `closure_of` in
/// scripts/check-plugin-version-bump.sh.
fn links_tasty_icons(package: &str) -> bool {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let out = Command::new(cargo)
        .args([
            "tree",
            "-p",
            package,
            "-e",
            "normal,build",
            "--target",
            "all",
        ])
        .args(["--prefix", "none", "--offline", "--locked"])
        .current_dir(workspace_root())
        .output()
        .expect("run cargo tree");
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        let why = if stderr.contains("failed to download") {
            "a crate for some target is not downloaded"
        } else {
            "cargo tree failed"
        };
        panic!(
            "{package}: {why}. This test reads the dependencies of every target offline; \
             run cargo fetch --locked first. cargo's stderr:\n{stderr}"
        );
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|l| l.split_whitespace().next() == Some("tasty-icons"))
}

/// The Lucide row names the plugins whose own normal and build dependencies include
/// tasty-icons.
#[test]
fn lucide_row_names_the_plugins_that_link_tasty_icons() {
    let crates = workspace_root().join("crates");
    let mut plugins = 0;
    let mut linking = BTreeSet::new();
    for plugin in script_plugins() {
        if !crates.join(&plugin).join("tasty-plugin.toml").exists() {
            continue;
        }
        plugins += 1;
        if links_tasty_icons(&plugin) {
            let short = plugin.strip_prefix(PLUGIN_PREFIX).unwrap_or(&plugin);
            linking.insert(short.to_owned());
        }
    }
    assert_eq!(plugins, 11, "expected eleven plugin manifests");
    let row = lucide_row(&read_root_file(NOTICE_INVENTORY), NOTICE_INVENTORY)
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        plugins_named_in(&row[3]).unwrap_or_else(|e| panic!("{e}")),
        linking,
        "the Lucide row of {NOTICE_INVENTORY} and the plugins that link tasty-icons"
    );
}

/// A scratch folder under the target dir that stands in for a tasty checkout.
struct FakeCheckout(PathBuf);

impl FakeCheckout {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("icon-notice-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("LICENSES")).expect("create the fake checkout");
        Self(dir)
    }

    fn write(&self, rel: &str, bytes: &[u8]) {
        std::fs::write(self.0.join(rel), bytes).expect("write into the fake checkout");
    }

    /// Both texts as this repository has them and a tasty-style Lucide row with `version`.
    fn with_texts_and_version(name: &str, version: &str) -> Self {
        let fake = Self::new(name);
        for text in [LUCIDE_TEXT, FEATHER_TEXT] {
            fake.write(
                text,
                &read_bytes(&workspace_root().join(text)).expect("read"),
            );
        }
        fake.write(
            NOTICE_INVENTORY,
            format!("| Lucide (with Feather) | {version} | ISC | tasty | x |\n").as_bytes(),
        );
        fake
    }
}

impl Drop for FakeCheckout {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn our_lucide_version() -> String {
    lucide_row(&read_root_file(NOTICE_INVENTORY), NOTICE_INVENTORY)
        .unwrap_or_else(|e| panic!("{e}"))[1]
        .clone()
}

#[test]
fn a_later_pin_with_the_same_texts_and_version_passes() {
    let fake = FakeCheckout::with_texts_and_version("same", &our_lucide_version());
    let other_pin = "0".repeat(40);
    assert_eq!(
        icon_notice_problems(&workspace_root(), &fake.0, &other_pin),
        Vec::<String>::new()
    );
}

#[test]
fn a_pin_with_only_one_icon_text_fails() {
    let fake = FakeCheckout::new("one");
    fake.write(
        LUCIDE_TEXT,
        &read_bytes(&workspace_root().join(LUCIDE_TEXT)).expect("read"),
    );
    let problems = icon_notice_problems(&workspace_root(), &fake.0, &"0".repeat(40));
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains(FEATHER_TEXT), "{problems:?}");
}

#[test]
fn a_pin_whose_icon_text_differs_fails() {
    let fake = FakeCheckout::with_texts_and_version("bytes", &our_lucide_version());
    let mut text = read_bytes(&workspace_root().join(FEATHER_TEXT)).expect("read");
    text.push(b'\n');
    fake.write(FEATHER_TEXT, &text);
    let problems = icon_notice_problems(&workspace_root(), &fake.0, &"0".repeat(40));
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains(FEATHER_TEXT), "{problems:?}");
}

#[test]
fn a_pin_whose_lucide_version_differs_fails() {
    // Made from our version, so it differs whatever version the row holds.
    let other = format!("{} (other)", our_lucide_version());
    let fake = FakeCheckout::with_texts_and_version("version", &other);
    let problems = icon_notice_problems(&workspace_root(), &fake.0, &"0".repeat(40));
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains(&other), "{problems:?}");
}

#[test]
fn a_pin_without_icon_texts_fails() {
    let fake = FakeCheckout::new("none");
    let problems = icon_notice_problems(&workspace_root(), &fake.0, &"0".repeat(40));
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("neither"), "{problems:?}");
}

#[test]
fn plugin_names_are_read_from_the_included_in_cell() {
    let names = |list: &str| {
        plugins_named_in(&format!("{list}{LUCIDE_CELL_SUFFIX}"))
            .map(|set| set.into_iter().collect::<Vec<_>>())
    };
    assert_eq!(
        names("clipboard-viewer, git-viewer, image, and markdown"),
        Ok(vec![
            "clipboard-viewer".to_owned(),
            "git-viewer".to_owned(),
            "image".to_owned(),
            "markdown".to_owned()
        ])
    );
    assert_eq!(
        names("image and markdown"),
        Ok(vec!["image".to_owned(), "markdown".to_owned()])
    );
    assert_eq!(names("markdown"), Ok(vec!["markdown".to_owned()]));
}

/// Text added to the cell, after the suffix or inside the list, fails instead of being
/// dropped.
#[test]
fn text_added_to_the_included_in_cell_fails() {
    let row = "clipboard-viewer, git-viewer, image, and markdown";
    for cell in [
        format!("{row}{LUCIDE_CELL_SUFFIX}, plus the claude plugin"),
        format!("{row}, plus the claude{LUCIDE_CELL_SUFFIX}"),
        format!("{row} plugins, and claude{LUCIDE_CELL_SUFFIX}"),
        format!("clipboard-viewer, git-viewer, image and markdown{LUCIDE_CELL_SUFFIX}"),
        format!("{row} plugins"),
        LUCIDE_CELL_SUFFIX.to_owned(),
    ] {
        assert!(plugins_named_in(&cell).is_err(), "{cell:?} was accepted");
    }
}

/// Rust files under crates/*/src: 147 measured on 2026-11-14 at 25f4750.
const CRATES_FLOOR: Floor = Floor {
    min: 110,
    measured: 147,
    measured_on: "2026-11-14",
    counted_on: CountedOn::Tree("25f4750 — Rust files under crates/*/src"),
    why_this_gap: "The floor leaves room for files being merged or split and fails when the \
                   walk loses a large plugin.",
};

/// A crate source as (path relative to the workspace root with `/`, text).
type Source = (String, String);

/// The Rust files under crates/<crate>/src, through the shared walk that skips symbolic
/// links, build caches, and dependency trees.
fn crate_sources() -> Vec<Source> {
    let root = workspace_root();
    walk_with_floor(
        &root.join("crates"),
        &root,
        &CRATES_FLOOR,
        Descend::SkipBuildCaches,
        &|w: &Walked| w.rel.ends_with(".rs") && w.rel.contains("/src/"),
    )
    .unwrap_or_else(|why| panic!("{why}"))
    .iter()
    .map(|w| {
        (
            w.rel.clone(),
            std::fs::read_to_string(&w.path).unwrap_or_default(),
        )
    })
    .collect()
}

/// The value of a `const PLUGIN_ID: ... = "..."` declaration. The colon after the name
/// keeps other constants with a longer name out.
fn plugin_id_in_line(line: &str) -> Option<&str> {
    let (_, rest) = line.trim_start().split_once("const PLUGIN_ID:")?;
    rest.split('"').nth(1)
}

/// Plugins without any constant, and constants whose value differs from the manifest.
/// Counted per plugin, so an extra constant in one plugin does not hide a missing one in
/// another.
struct IdScan {
    blind: Vec<String>,
    mismatches: Vec<String>,
}

/// Takes the sources and the (crate, manifest id) pairs, so synthetic inputs go through
/// the same check.
fn id_scan(sources: &[Source], plugins: &[(String, String)]) -> IdScan {
    let mut blind = Vec::new();
    let mut mismatches = Vec::new();
    for (name, manifest_id) in plugins {
        let mut found_here = 0usize;
        let prefix = format!("crates/{name}/src/");
        for (rel, text) in sources.iter().filter(|(rel, _)| rel.starts_with(&prefix)) {
            for line in text.lines() {
                let Some(value) = plugin_id_in_line(line) else {
                    continue;
                };
                found_here += 1;
                if value != manifest_id {
                    mismatches.push(format!(
                        "  {rel}: manifest id={manifest_id} vs const PLUGIN_ID={value}"
                    ));
                }
            }
        }
        if found_here == 0 {
            blind.push(format!("  {name}"));
        }
    }
    IdScan { blind, mismatches }
}

#[test]
fn manifest_id_matches_the_plugin_id_constant() {
    let sources = crate_sources();
    let crates = workspace_root().join("crates");
    let plugins: Vec<(String, String)> = script_plugins()
        .into_iter()
        .filter(|plugin| crates.join(plugin).join("tasty-plugin.toml").exists())
        .map(|plugin| {
            let manifest =
                Manifest::read(&crates.join(&plugin)).unwrap_or_else(|e| panic!("{plugin}: {e:#}"));
            (plugin, manifest.id)
        })
        .collect();
    assert_eq!(plugins.len(), 11, "expected eleven plugin manifests");
    let IdScan { blind, mismatches } = id_scan(&sources, &plugins);
    assert!(
        blind.is_empty(),
        "no PLUGIN_ID constant found for these plugins. Check the constant name and the walk:\n{}",
        blind.join("\n")
    );
    assert!(
        mismatches.is_empty(),
        "the manifest id and the PLUGIN_ID constant differ. Keep the id a plugin sends equal to the one it registers:\n{}",
        mismatches.join("\n")
    );
}

/// Synthetic file names stay inside strings so that they are not taken for real paths.
fn corpus(pairs: &[(&str, &str)]) -> Vec<Source> {
    pairs
        .iter()
        .map(|(rel, src)| ((*rel).to_string(), (*src).to_string()))
        .collect()
}

fn roster(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, id)| ((*name).to_string(), (*id).to_string()))
        .collect()
}

#[test]
fn the_constant_needle_needs_the_colon_and_the_quotes() {
    assert_eq!(
        plugin_id_in_line("    pub const PLUGIN_ID: &str = \"zone.alpha\";"),
        Some("zone.alpha")
    );
    assert_eq!(
        plugin_id_in_line("const PLUGIN_IDENT: &str = \"zone.alpha\";"),
        None,
        "counted another constant as this one"
    );
    assert_eq!(
        plugin_id_in_line("    let sent = PLUGIN_ID;"),
        None,
        "counted a use as the declaration"
    );
    assert_eq!(
        plugin_id_in_line("const PLUGIN_ID: &str = OTHER;"),
        None,
        "made up a value without quotes"
    );
}

#[test]
fn a_plugin_with_no_constant_is_blind_not_matching() {
    let sources = corpus(&[(
        "crates/tasty-plugin-zonealpha/src/lib.rs",
        "pub const PLUGIN_ID: &str = \"zone.alpha\";",
    )]);
    let plugins = roster(&[
        ("tasty-plugin-zonealpha", "zone.alpha"),
        ("tasty-plugin-zonebeta", "zone.beta"),
    ]);

    let scan = id_scan(&sources, &plugins);
    assert_eq!(scan.blind, vec!["  tasty-plugin-zonebeta".to_string()]);
    assert_eq!(
        scan.mismatches,
        Vec::<String>::new(),
        "counted a missing constant as a mismatch too"
    );
}

/// Two constants in one plugin cannot stand in for one missing from another.
#[test]
fn the_blind_check_is_per_plugin_not_a_sum() {
    let sources = corpus(&[
        (
            "crates/tasty-plugin-zonealpha/src/lib.rs",
            "pub const PLUGIN_ID: &str = \"zone.alpha\";",
        ),
        (
            "crates/tasty-plugin-zonealpha/src/main.rs",
            "const PLUGIN_ID: &str = \"zone.alpha\";",
        ),
    ]);
    let plugins = roster(&[
        ("tasty-plugin-zonealpha", "zone.alpha"),
        ("tasty-plugin-zonebeta", "zone.beta"),
    ]);

    assert_eq!(
        id_scan(&sources, &plugins).blind,
        vec!["  tasty-plugin-zonebeta".to_string()]
    );
}

/// Another crate with a longer name that starts the same is not this plugin.
#[test]
fn a_constant_under_another_prefix_does_not_cover_this_plugin() {
    let sources = corpus(&[(
        "crates/tasty-plugin-zonealphax/src/lib.rs",
        "pub const PLUGIN_ID: &str = \"zone.alpha\";",
    )]);
    let plugins = roster(&[("tasty-plugin-zonealpha", "zone.alpha")]);

    assert_eq!(
        id_scan(&sources, &plugins).blind,
        vec!["  tasty-plugin-zonealpha".to_string()],
        "counted the constant of a crate with an overlapping prefix for this plugin"
    );
}

#[test]
fn a_drifted_constant_is_named_with_the_file_that_holds_it() {
    let sources = corpus(&[
        (
            "crates/tasty-plugin-zonealpha/src/lib.rs",
            "pub const PLUGIN_ID: &str = \"zone.alpha\";",
        ),
        (
            "crates/tasty-plugin-zonealpha/src/main.rs",
            "const PLUGIN_ID: &str = \"zone.alpha.old\";",
        ),
    ]);
    let plugins = roster(&[("tasty-plugin-zonealpha", "zone.alpha")]);

    let scan = id_scan(&sources, &plugins);
    assert_eq!(scan.blind, Vec::<String>::new());
    assert_eq!(
        scan.mismatches,
        vec![
            "  crates/tasty-plugin-zonealpha/src/main.rs: manifest id=zone.alpha vs const PLUGIN_ID=zone.alpha.old"
                .to_string()
        ]
    );
}

// ── Path sources ─────────────────────────────────────────────────────────────
// A path [patch] or a paths override names a folder that a clean clone and CI do not have.
// Cargo.lock shows the result as a package without a source; the declarations are read
// from the committed manifest and cargo config. scripts/dev-bundle.sh passes local tasty
// copies with cargo --config in a copy of the repository, so neither check sees them.

/// The packages without a source (path packages) whose manifest is not a file that git
/// tracks inside `root`, as "name version (manifest path)". Packages are told apart by name,
/// version, and path, not by name alone.
fn sourceless_outside(packages: &[Value], root: &Path, tracked: &BTreeSet<String>) -> Vec<String> {
    let mut out = Vec::new();
    for p in packages {
        if !p["source"].is_null() {
            continue;
        }
        let manifest = p["manifest_path"].as_str().unwrap_or_default();
        let inside = Path::new(manifest)
            .strip_prefix(root)
            .ok()
            .and_then(|rel| rel.to_str())
            .is_some_and(|rel| tracked.contains(rel));
        if !inside {
            out.push(format!(
                "{} {} ({manifest})",
                p["name"].as_str().unwrap_or_default(),
                p["version"].as_str().unwrap_or_default()
            ));
        }
    }
    out
}

/// The path patches and the paths override of a parsed manifest or cargo config, as
/// "patch.<source>.<name>" and "paths". A git or registry entry is not listed.
fn path_patches(doc: &toml::Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(sources) = doc.get("patch").and_then(toml::Value::as_table) {
        for (source, entries) in sources {
            for (name, entry) in entries.as_table().into_iter().flatten() {
                if entry.get("path").is_some() {
                    out.push(format!("patch.{source}.{name}"));
                }
            }
        }
    }
    if doc.get("paths").is_some() {
        out.push("paths".to_owned());
    }
    out
}

/// The include entries of a parsed cargo config as (path as written, optional): a string, an
/// array of strings, or an array of { path, optional } tables.
fn config_includes(doc: &toml::Value) -> Result<Vec<(String, bool)>, String> {
    let entry = |v: &toml::Value| match v {
        toml::Value::String(s) => Ok((s.clone(), false)),
        toml::Value::Table(t) => match t.get("path").and_then(toml::Value::as_str) {
            Some(p) => Ok((
                p.to_owned(),
                t.get("optional")
                    .and_then(toml::Value::as_bool)
                    .unwrap_or(false),
            )),
            None => Err(format!("an include table without a path: {t}")),
        },
        other => Err(format!("an include entry that is not read: {other}")),
    };
    match doc.get("include") {
        None => Ok(Vec::new()),
        Some(toml::Value::Array(items)) => items.iter().map(entry).collect(),
        Some(one) => Ok(vec![entry(one)?]),
    }
}

/// `dir/rel` with "." and ".." resolved, or None when it leaves the root or is absolute.
fn join_inside(dir: &str, rel: &str) -> Option<String> {
    if rel.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in dir.split('/').chain(rel.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

/// The repository cargo config files (.cargo/config.toml, .cargo/config, and what they
/// include, each once) as (path, parsed file). `read` gives the text of a repository path.
fn committed_cargo_configs(
    read: impl Fn(&str) -> Option<String>,
) -> Result<Vec<(String, toml::Value)>, String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let mut todo: Vec<(String, bool)> = vec![
        (".cargo/config".to_owned(), true),
        (".cargo/config.toml".to_owned(), true),
    ];
    while let Some((path, optional)) = todo.pop() {
        if !seen.insert(path.clone()) {
            continue;
        }
        let Some(text) = read(&path) else {
            if optional {
                continue;
            }
            return Err(format!("{path} is included but missing"));
        };
        let doc: toml::Value = toml::from_str(&text).map_err(|e| format!("parse {path}: {e}"))?;
        let dir = path.rsplit_once('/').map_or("", |(d, _)| d).to_owned();
        for (inc, opt) in config_includes(&doc).map_err(|e| format!("{path}: {e}"))? {
            if inc.contains(['*', '?', '[']) {
                return Err(format!("{path} includes a glob: {inc}"));
            }
            let target = join_inside(&dir, &inc)
                .ok_or_else(|| format!("{path} includes {inc}, outside the repository"))?;
            todo.push((target, opt));
        }
        out.push((path, doc));
    }
    Ok(out)
}

/// The files that git tracks in the workspace, as paths relative to its root.
fn tracked_files(root: &Path) -> BTreeSet<String> {
    let out = Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(root)
        .output()
        .expect("run git ls-files");
    assert!(
        out.status.success(),
        "git ls-files failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect()
}

#[test]
fn no_path_sources_outside_the_repository() {
    let meta = cargo_metadata();
    let root = PathBuf::from(meta["workspace_root"].as_str().expect("workspace_root"));
    let packages = meta["packages"].as_array().expect("packages");
    let outside = sourceless_outside(packages, &root, &tracked_files(&root));
    assert!(
        outside.is_empty(),
        "path packages outside the repository, from a path [patch] or override that a clean \
         clone does not have; use git with the pinned rev, or scripts/dev-bundle.sh --tasty \
         for a local copy: {outside:#?}"
    );
}

#[test]
fn no_path_patch_in_the_committed_cargo_config() {
    let root = workspace_root();
    let read = |rel: &str| std::fs::read_to_string(root.join(rel)).ok();
    let manifest: toml::Value = toml::from_str(&read_root_file("Cargo.toml")).expect("Cargo.toml");
    let mut found: Vec<String> = path_patches(&manifest)
        .into_iter()
        .filter(|p| p != "paths")
        .map(|p| format!("Cargo.toml: {p}"))
        .collect();
    for (path, doc) in committed_cargo_configs(read).unwrap_or_else(|e| panic!("{e}")) {
        found.extend(
            path_patches(&doc)
                .into_iter()
                .map(|p| format!("{path}: {p}")),
        );
    }
    assert!(
        found.is_empty(),
        "path patches that a clean clone cannot build; use git with the pinned rev, or \
         scripts/dev-bundle.sh --tasty for a local copy: {found:?}"
    );
}

fn package(name: &str, version: &str, source: Option<&str>, manifest: &str) -> Value {
    serde_json::json!({
        "name": name,
        "version": version,
        "source": source,
        "manifest_path": manifest,
    })
}

#[test]
fn sourceless_outside_keeps_tracked_packages_in_the_repository() {
    let root = Path::new("/repo");
    let tracked: BTreeSet<String> = [
        "crates/plugin-guards/Cargo.toml",
        "crates/tasty-plugin-alpha/Cargo.toml",
        "vendor/inside/Cargo.toml",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let packages = [
        package(
            "plugin-guards",
            "0.0.0",
            None,
            "/repo/crates/plugin-guards/Cargo.toml",
        ),
        package(
            "tasty-plugin-alpha",
            "0.1.0",
            None,
            "/repo/crates/tasty-plugin-alpha/Cargo.toml",
        ),
        package("inside", "1.0.0", None, "/repo/vendor/inside/Cargo.toml"),
        package(
            "serde",
            "1.0.0",
            Some("registry+https://github.com/rust-lang/crates.io-index"),
            "/home/x/serde/Cargo.toml",
        ),
        package(
            "tiny_http",
            "0.12.0",
            None,
            "/elsewhere/tasty/vendor/tiny_http/Cargo.toml",
        ),
        package(
            "untracked",
            "0.1.0",
            None,
            "/repo/scratch/untracked/Cargo.toml",
        ),
        // Same names as members, other versions or paths.
        package(
            "tasty-plugin-rogue",
            "0.1.0",
            None,
            "/elsewhere/tasty-plugin-rogue/Cargo.toml",
        ),
        package(
            "plugin-guards",
            "9.9.9",
            None,
            "/elsewhere/plugin-guards/Cargo.toml",
        ),
    ];
    assert_eq!(
        sourceless_outside(&packages, root, &tracked),
        [
            "tiny_http 0.12.0 (/elsewhere/tasty/vendor/tiny_http/Cargo.toml)",
            "untracked 0.1.0 (/repo/scratch/untracked/Cargo.toml)",
            "tasty-plugin-rogue 0.1.0 (/elsewhere/tasty-plugin-rogue/Cargo.toml)",
            "plugin-guards 9.9.9 (/elsewhere/plugin-guards/Cargo.toml)",
        ]
    );
}

#[test]
fn path_patches_are_found_in_every_spelling() {
    let cases = [
        (
            "[patch.crates-io]\na = { path = \"x\" }\n",
            "patch.crates-io.a",
        ),
        ("[patch.crates-io]\na.path = \"x\"\n", "patch.crates-io.a"),
        ("[patch.crates-io.a]\npath = \"x\"\n", "patch.crates-io.a"),
        (
            "[patch.\"https://github.com/tasty-terminal/tasty\"]\nb = { path = \"y\" }\n",
            "patch.https://github.com/tasty-terminal/tasty.b",
        ),
        (
            "[\"patch\".\"crates-io\"]\nc = { path = \"z\" }\n",
            "patch.crates-io.c",
        ),
        ("[patch]\ncrates-io.d.path = \"w\"\n", "patch.crates-io.d"),
        (
            "[patch.crates-io]\nf = { path = \"x\", version = \"1\" }\n",
            "patch.crates-io.f",
        ),
        ("paths = [\"z\"]\n", "paths"),
    ];
    for (text, want) in cases {
        let doc: toml::Value = toml::from_str(text).expect(text);
        assert_eq!(path_patches(&doc), [want], "{text}");
    }
    let git: toml::Value = toml::from_str(
        "[patch.crates-io]\na = { git = \"https://github.com/tasty-terminal/tasty\", rev = \"abc\" }\n",
    )
    .expect("git patch");
    assert!(path_patches(&git).is_empty());
}

#[test]
fn config_includes_are_followed_once_and_optional_ones_may_be_missing() {
    let files: BTreeMap<&str, &str> = [
        (".cargo/config.toml", "include = \"a.toml\"\n"),
        (".cargo/a.toml", "include = [\"b.toml\", \"../c.toml\"]\n"),
        (
            ".cargo/b.toml",
            "include = [{ path = \"config.toml\" }, { path = \"gone.toml\", optional = true }]\n",
        ),
        ("c.toml", "[patch.crates-io]\ne = { path = \"v\" }\n"),
    ]
    .into_iter()
    .collect();
    let read = |p: &str| files.get(p).map(|s| (*s).to_owned());
    let configs = committed_cargo_configs(read).expect("follow the includes");
    let paths: BTreeSet<&str> = configs.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(
        paths,
        [
            ".cargo/a.toml",
            ".cargo/b.toml",
            ".cargo/config.toml",
            "c.toml"
        ]
        .into_iter()
        .collect()
    );
    let found: Vec<String> = configs
        .iter()
        .flat_map(|(p, d)| {
            path_patches(d)
                .into_iter()
                .map(move |x| format!("{p}: {x}"))
        })
        .collect();
    assert_eq!(found, ["c.toml: patch.crates-io.e"]);

    let missing =
        |p: &str| (p == ".cargo/config.toml").then(|| "include = \"gone.toml\"\n".to_owned());
    assert!(committed_cargo_configs(missing).is_err());
    let outside =
        |p: &str| (p == ".cargo/config.toml").then(|| "include = \"../../x.toml\"\n".to_owned());
    assert!(committed_cargo_configs(outside).is_err());
    let glob = |p: &str| (p == ".cargo/config.toml").then(|| "include = [\"*.toml\"]\n".to_owned());
    assert!(committed_cargo_configs(glob).is_err());
}
