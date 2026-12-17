//! scripts/release-promote.sh marks a plugin pre-release Latest only after every check
//! passes. These tests run it with the fake gh of support/fake_gh.rs first on PATH. A call
//! its table does not hold fails the run, so the tests also pin which reads the script
//! makes. Each refusal must leave the Release unedited.
//!
//! Check 7 reads the plugin set of the tag commit with git, so each test runs the script
//! from a throwaway repository whose one commit is the tag commit: it holds this
//! repository's scripts/check.sh and the tasty-plugin.toml of every crate that
//! `scripts/check.sh list-bins` names, so the good world publishes the files of a real
//! release (11 plugins on 5 platforms, 66 files). Check 8 reads min_tasty_version from those
//! manifests, so the tree drops the value the real files have and each world sets its own:
//! the good world gives every manifest MIN.
//!
//! From the Tasty release RESOLVED on, checks 3 and 7 read the Tasty Release instead of the
//! lock file of its tag: the notes with their marker block, the lock asset, the audit
//! bundle, and builtin.rs at the Tasty commit. `World::resolved()` publishes them; the
//! format they take is made in one place each (`tasty_notes`, `resolution_text`,
//! `builtin_rs`, `render_lock`), as the script reads it in one place.

#![cfg(unix)]

mod support;

use std::collections::BTreeMap;
use std::path::Path;

use support::fake_gh::{Entry, Fake, Reply, entry, not_found, ok, server_error};
use support::gate_env::GateRun;

const REPO: &str = "tasty-terminal/tasty-official-plugins";
const TASTY: &str = "tasty-terminal/tasty";
const TAG: &str = "v1.2.3";
const TAG_OBJECT: &str = "5555555555555555555555555555555555555555";
const OTHER_COMMIT: &str = "2222222222222222222222222222222222222222";
const TASTY_REV: &str = "3333333333333333333333333333333333333333";
const OTHER_REV: &str = "4444444444444444444444444444444444444444";
const MIN: &str = "0.15.0";
const NEW: &str = "0.15.0";
/// The first Tasty release whose Release carries the lock it was built with:
/// RESOLVED_FROM in the script.
const RESOLVED: &str = "0.15.2";
const TASTY_COMMIT: &str = "6666666666666666666666666666666666666666";
const TASTY_TAG_OBJECT: &str = "7777777777777777777777777777777777777777";
const LOCK_ASSET: &str = "official-plugins.lock.toml";
const AUDIT_ASSET: &str = "official-plugins-resolution.tar.gz";
const AUDIT_MEMBER: &str = "resolution.txt";
const BUILTINS_FILE: &str = "crates/tasty-host-plugin/src/builtin.rs";
const ON: &str = "linux-x64, macos-arm64, windows-x64";
const PLATFORMS: [&str; 5] = [
    "windows-x64",
    "windows-arm64",
    "macos-arm64",
    "linux-x64",
    "linux-arm64",
];

const STATE_JQ: &str = r#""\(.draft) \(.prerelease)""#;
const OBJECT_JQ: &str = r#""\(.object.type) \(.object.sha)""#;
const ASSETS_JQ: &str = r#".assets[] | "\(.name) \(.digest)""#;
const RAW: &str = "-H Accept: application/vnd.github.raw+json";

/// A plugin as an archive names it: id and version.
type Plugin = (String, String);

fn pending(rev: &str) -> String {
    format!("Requires Tasty: pending (a Tasty release that includes tasty commit {rev})")
}

/// The SHA-256 of each file, from one sha256sum run.
fn sha256_all(files: &BTreeMap<String, Vec<u8>>) -> BTreeMap<String, String> {
    let dir = tempfile::tempdir().expect("temp dir");
    for (name, data) in files {
        std::fs::write(dir.path().join(name), data).expect("write");
    }
    let out = std::process::Command::new("sha256sum")
        .args(files.keys())
        .current_dir(dir.path())
        .output()
        .expect("run sha256sum");
    assert!(out.status.success(), "sha256sum failed");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| {
            let (hash, name) = l.split_once("  ").expect("sha256sum line");
            (name.to_string(), hash.to_string())
        })
        .collect()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = support::git_env::command("git")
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

/// The first `key = "value"` line of a tasty-plugin.toml.
fn manifest_value(text: &str, key: &str) -> String {
    text.lines()
        .find(|l| {
            l.strip_prefix(key)
                .is_some_and(|rest| rest.trim_start().starts_with('='))
        })
        .and_then(|l| l.split('"').nth(1))
        .unwrap_or_else(|| panic!("no {key} in manifest"))
        .to_string()
}

/// `manifest` without its min_tasty_version lines.
fn without_min_tasty(manifest: &str) -> String {
    let out: String = manifest
        .lines()
        .filter(|l| !l.trim_start().starts_with("min_tasty_version"))
        .map(|l| format!("{l}\n"))
        .collect();
    assert!(!out.contains("min_tasty_version"), "{out}");
    out
}

/// `manifest` with `lines` right before its first table.
fn before_first_table(manifest: &str, lines: &[&str]) -> String {
    let mut out: Vec<&str> = manifest.lines().collect();
    let at = out
        .iter()
        .position(|l| l.starts_with('['))
        .expect("a table in the manifest");
    out.splice(at..at, lines.iter().copied());
    out.join("\n") + "\n"
}

/// `manifest` with the top-level line min_tasty_version = "<value>".
fn with_min_tasty(manifest: &str, value: &str) -> String {
    before_first_table(manifest, &[&format!("min_tasty_version = \"{value}\"")])
}

/// `manifest` with `lines` at its end, in its last table.
fn at_end(manifest: &str, lines: &[&str]) -> String {
    format!("{manifest}{}\n", lines.join("\n"))
}

/// The tag commit: a throwaway repository with the release scripts to run.
struct Tree {
    dir: tempfile::TempDir,
    commit: String,
    /// The plugins the tag commit packages.
    plugins: Vec<Plugin>,
    /// Their crates, in the same order.
    crates: Vec<String>,
    /// The top-level bundle value of their manifests (true when missing), in the same
    /// order.
    bundles: Vec<bool>,
}

/// The tag commit whose manifests all carry min_tasty_version = MIN.
fn tree() -> Tree {
    tree_with(|_, m| with_min_tasty(m, MIN))
}

/// The tag commit whose manifest number `i` (in list-bins order) is `manifest(i, base)`,
/// where `base` is the manifest of this repository without min_tasty_version.
fn tree_with(manifest: impl Fn(usize, &str) -> String) -> Tree {
    let dir = tempfile::tempdir().expect("temp dir");
    let d = dir.path();
    git(d, &["init", "--quiet", "-b", "main"]);
    git(d, &["config", "user.email", "fixture@example.invalid"]);
    git(d, &["config", "user.name", "fixture"]);
    // Keep the user's git hooks out of the commit of the synthetic repository.
    git(d, &["config", "core.hooksPath", "/dev/null"]);
    for script in [
        "scripts/check.sh",
        "scripts/release-check.sh",
        "scripts/release-promote.sh",
        "scripts/lib/min-tasty.sh",
    ] {
        let body = std::fs::read(support::repo_file(script)).expect("read script");
        support::write_executable(&d.join(script), body).expect("copy script");
    }
    let bins = support::git_env::command("bash")
        .arg(support::repo_file("scripts/check.sh"))
        .arg("list-bins")
        .output()
        .expect("run check.sh list-bins");
    assert!(bins.status.success(), "check.sh list-bins failed");
    let mut plugins = Vec::new();
    let mut crates = Vec::new();
    let mut bundles = Vec::new();
    for (i, crate_name) in String::from_utf8_lossy(&bins.stdout).lines().enumerate() {
        let rel = format!("crates/{crate_name}/tasty-plugin.toml");
        let real = std::fs::read_to_string(support::repo_file(&rel)).expect("read manifest");
        let text = manifest(i, &without_min_tasty(&real));
        std::fs::create_dir_all(d.join(format!("crates/{crate_name}"))).expect("crate dir");
        std::fs::write(d.join(&rel), &text).expect("write manifest");
        plugins.push((
            manifest_value(&text, "id"),
            manifest_value(&text, "version"),
        ));
        crates.push(crate_name.to_string());
        // From the real manifest: some worlds give the tree manifests that are not TOML.
        let table: toml::Table = toml::from_str(&real).expect("manifest is TOML");
        bundles.push(
            table
                .get("bundle")
                .map(|b| b.as_bool().expect("bundle is a boolean"))
                .unwrap_or(true),
        );
    }
    assert!(plugins.len() > 1, "list-bins names {plugins:?}");
    git(d, &["add", "-A"]);
    git(d, &["commit", "--quiet", "-m", "tag commit"]);
    let commit = git(d, &["rev-parse", "HEAD"]);
    let tree = Tree {
        dir,
        commit,
        plugins,
        crates,
        bundles,
    };
    // The worlds do not lean on the tags the script lists: each run starts from an empty
    // list, and the list tests set their own.
    list_unvalued(&tree, &[]);
    tree
}

/// Sets UNVALUED_TAGS of the script copy that the runs use to `entries` ("<tag>
/// <commit>"), whatever the script lists. It takes the two forms the comment above the
/// list in the script names: all on one line ending in `)`, or one entry per line with a
/// line `)` alone at the end. The tag commit is made already, so its sha stays.
fn list_unvalued(tree: &Tree, entries: &[String]) {
    let path = tree.dir.path().join("scripts/release-promote.sh");
    let script = std::fs::read_to_string(&path).expect("read script copy");
    let lines: Vec<&str> = script.lines().collect();
    let starts: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].starts_with("UNVALUED_TAGS=("))
        .collect();
    assert_eq!(starts.len(), 1, "one UNVALUED_TAGS assignment");
    let start = starts[0];
    let end = if lines[start].trim_end().ends_with(')') {
        start
    } else {
        start
            + lines[start..]
                .iter()
                .position(|l| l.trim() == ")")
                .expect("the line that closes UNVALUED_TAGS")
    };
    let list: Vec<String> = entries.iter().map(|e| format!("\"{e}\"")).collect();
    let listed = format!("UNVALUED_TAGS=({})", list.join(" "));
    let mut out: Vec<&str> = lines[..start].to_vec();
    out.push(&listed);
    out.extend_from_slice(&lines[end + 1..]);
    std::fs::write(&path, out.join("\n") + "\n").expect("write script copy");
}

/// The GitHub state the fake gh shows. `World::good()` passes every check on the path of a
/// Tasty release below RESOLVED, `World::resolved()` on the path from RESOLVED on.
struct World {
    tree: Tree,
    latest: Reply,
    /// The answer to the third Latest lookup, the one right before the edit (the first two
    /// are checks 0 and 5). None: the same as `latest`.
    latest_recheck: Option<Reply>,
    latest_after_edit: Reply,
    state: Reply,
    tag_ref: Reply,
    tag_object: Reply,
    notes: String,
    /// The --new-tasty of the run: the Tasty release that bundles the tag.
    new_tasty: String,
    tasty: BTreeMap<String, Reply>,
    /// The lock file at the tasty tag, read below RESOLVED only.
    lock: Reply,
    /// The plugins whose archives, list rows, and lock entries are published.
    archived: Vec<Plugin>,
    /// The plugins the published release-meta.toml lists.
    meta_plugins: Vec<Plugin>,
    /// The bundle line of a release-meta.toml plugin by id: the value as written, or None
    /// for no line. An id not here gets "true".
    bundle: BTreeMap<String, Option<String>>,
    /// The published files by name.
    assets: BTreeMap<String, Vec<u8>>,
    /// Digests that differ from the file content, by name.
    digests: BTreeMap<String, String>,
    /// Published files whose downloaded copies cannot be read.
    unreadable: Vec<String>,
    /// The Tasty Release of `new_tasty` with its resolution assets. None: the run must not
    /// read it (the fake has no reply for it).
    resolved: Option<Resolved>,
}

/// The Tasty Release that carries the lock it was built with.
struct Resolved {
    tag_ref: Reply,
    tag_object: Reply,
    /// builtin.rs at TASTY_COMMIT.
    builtin_rs: Reply,
    /// The BUILTINS ids of the good builtin.rs.
    builtins: Vec<String>,
    /// The lock asset. None: not published.
    lock: Option<String>,
    /// The audit bundle. None: not published.
    audit: Option<Vec<u8>>,
    /// The marker block. None: the lines that match the assets (`World::marker_lines`).
    marker: Option<Vec<String>>,
    /// The notes reply. None: notes that end in the marker block.
    notes: Option<Reply>,
    /// GitHub digests of the Tasty assets that differ from their content, by name.
    digests: BTreeMap<String, String>,
}

/// A [[plugin]] table of a lock, with its [[plugin.artifact]] tables.
#[derive(Clone)]
struct LockPlugin {
    id: String,
    version: String,
    bundle: String,
    artifacts: Vec<LockArtifact>,
}

#[derive(Clone)]
struct LockArtifact {
    platform: String,
    file: String,
    url: String,
    sha256: String,
}

fn archive_name(plugin: &Plugin, platform: &str) -> String {
    format!("{}-{}-{platform}.tar.gz", plugin.0, plugin.1)
}

fn notes_with(block: &[String]) -> String {
    format!(
        "Changes:\n- fixes\nCommit: {OTHER_COMMIT}\n\n{}\n",
        block.join("\n")
    )
}

/// A tasty lock in the format of the lock file and the lock asset (format F8).
fn render_lock(repo: &str, tag: &str, commit: &str, rev: &str, plugins: &[LockPlugin]) -> String {
    let mut s = format!(
        "schema = 1\n\n[release]\nrepository = \"{repo}\"\ntag = \"{tag}\"\n\
         commit = \"{commit}\"\ntasty_rev = \"{rev}\"\nmanifest_version = 1\n"
    );
    for p in plugins {
        s.push_str(&format!(
            "\n[[plugin]]\nid = \"{}\"\nversion = \"{}\"\nbundle = {}\n",
            p.id, p.version, p.bundle
        ));
        for a in &p.artifacts {
            s.push_str(&format!(
                "\n  [[plugin.artifact]]\n  platform = \"{}\"\n  file = \"{}\"\n  \
                 url = \"{}\"\n  sha256 = \"{}\"\n",
                a.platform, a.file, a.url, a.sha256
            ));
        }
    }
    s
}

/// The notes of a Tasty Release that end in the marker block `marker` (formats F1 to F3).
fn tasty_notes(marker: &[String]) -> String {
    format!(
        "## Tasty v{RESOLVED}\n\n- changes\n\n{}\n",
        marker.join("\n")
    )
}

/// The resolution member of the audit bundle (formats F6 and F7).
fn resolution_text(lock_sha: &str, builtins: &[String]) -> String {
    let mut text = String::from("resolution\t1\n");
    for id in builtins {
        text.push_str(&format!("builtin\t{id}\n"));
    }
    text.push_str(&format!("lock_sha256\t{lock_sha}\n"));
    text
}

/// builtin.rs with the const BUILTINS block of `ids`, shaped as tasty writes it (format F9).
fn builtin_rs(ids: &[String]) -> String {
    let mut s = String::from(
        "//! Bundled plugins.\n\npub(crate) struct BuiltinSpec {\n    pub(crate) id: &'static str,\n}\n\n\
         pub(crate) const BUILTINS: &[BuiltinSpec] = &[\n",
    );
    for id in ids {
        s.push_str(&format!(
            "    BuiltinSpec {{\n        id: \"{id}\",\n    }},\n"
        ));
    }
    s.push_str("];\n\npub fn is_builtin_plugin(id: &str) -> bool {\n    BUILTINS.iter().any(|b| b.id == id)\n}\n");
    s
}

/// A tar.gz of `files` (path, content), made with the system tar. Each file is added from
/// its own folder, so two members may have the same path.
fn tar_gz(files: &[(&str, &str)]) -> Vec<u8> {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut cmd = std::process::Command::new("tar");
    cmd.arg("-czf").arg(dir.path().join("out.tar.gz"));
    for (i, (path, content)) in files.iter().enumerate() {
        let root = dir.path().join(format!("m{i}"));
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("member dir");
        std::fs::write(&file, content).expect("member");
        cmd.arg("-C").arg(&root).arg(path);
    }
    let out = cmd.output().expect("run tar");
    assert!(
        out.status.success(),
        "tar failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(dir.path().join("out.tar.gz")).expect("read tar.gz")
}

fn sha256_of(data: &[u8]) -> String {
    let mut one = BTreeMap::new();
    one.insert("f".to_string(), data.to_vec());
    sha256_all(&one).remove("f").expect("hash")
}

impl World {
    /// Publishes the release of the tag commit as a tag run uploads it.
    fn good() -> Self {
        Self::of(tree())
    }

    /// Publishes the release of `tree` as a tag run uploads it.
    fn of(tree: Tree) -> Self {
        let plugins = tree.plugins.clone();
        Self::publishing(tree, plugins.clone(), plugins)
    }

    /// The good world with --new-tasty `version`, a published Tasty release.
    fn with_new_tasty(mut self, version: &str) -> Self {
        self.new_tasty = version.to_string();
        self.tasty.insert(version.to_string(), ok("false false\n"));
        self
    }

    /// Publishes archives, lists, and lock entries for `archived`, and a release-meta.toml
    /// that lists `meta_plugins`. All of them agree on names and hashes.
    fn publishing(tree: Tree, archived: Vec<Plugin>, meta_plugins: Vec<Plugin>) -> Self {
        let mut tasty = BTreeMap::new();
        tasty.insert(NEW.to_string(), ok("false false\n"));
        tasty.insert(MIN.to_string(), ok("false false\n"));
        tasty.insert("0.14.0".to_string(), ok("false false\n"));
        let commit = tree.commit.clone();
        // release-meta.toml says what the manifests of the tag commit say, as
        // scripts/release-meta.sh writes it.
        let bundle = tree
            .plugins
            .iter()
            .zip(&tree.bundles)
            .map(|(p, b)| (p.0.clone(), Some(b.to_string())))
            .collect();
        let mut w = Self {
            tree,
            latest: ok("v1.2.2\n"),
            latest_recheck: None,
            latest_after_edit: ok(format!("{TAG}\n")),
            state: ok("false true\n"),
            tag_ref: ok(format!("tag {TAG_OBJECT}\n")),
            tag_object: ok(format!("commit {commit}\n")),
            notes: String::new(),
            new_tasty: NEW.to_string(),
            tasty,
            lock: ok(String::new()),
            archived,
            meta_plugins,
            bundle,
            assets: BTreeMap::new(),
            digests: BTreeMap::new(),
            unreadable: Vec::new(),
            resolved: None,
        };
        w.notes = notes_with(&w.good_block());
        let mut archives = BTreeMap::new();
        for platform in PLATFORMS {
            for plugin in &w.archived {
                let name = archive_name(plugin, platform);
                archives.insert(name.clone(), format!("archive {name}").into_bytes());
            }
        }
        let hashes = sha256_all(&archives);
        for platform in PLATFORMS {
            let mut sums = String::new();
            let mut tsv = String::from("id\tversion\tplatform\tfile\tsha256\n");
            for plugin in &w.archived {
                let name = archive_name(plugin, platform);
                let hash = &hashes[&name];
                sums.push_str(&format!("{hash}  {name}\n"));
                tsv.push_str(&format!(
                    "{}\t{}\t{platform}\t{name}\t{hash}\n",
                    plugin.0, plugin.1
                ));
            }
            w.assets
                .insert(format!("SHA256SUMS-{platform}.txt"), sums.into_bytes());
            w.assets
                .insert(format!("plugins-{platform}.tsv"), tsv.into_bytes());
        }
        w.assets.extend(archives);
        w.set_meta(TAG, &commit, TASTY_REV);
        w.lock = ok(w.lock_text(REPO, TAG, &commit, TASTY_REV));
        w
    }

    /// The good world of a Tasty release from RESOLVED on: its Release carries a lock of
    /// the bundled plugins of the tag (those with bundle = true), the audit bundle, and a
    /// marker block that matches them, and builtin.rs at its commit lists the bundled
    /// plugins and agent-stream.
    fn resolved() -> Self {
        Self::resolved_from(tree())
    }

    /// Model a host and release from before Pi joined the default bundle.
    fn resolved_before_pi() -> Self {
        let mut t = tree();
        let pi = t
            .plugins
            .iter()
            .position(|p| p.0 == "com.tasty.pi")
            .unwrap();
        t.bundles[pi] = false;
        Self::resolved_from(t)
    }

    fn resolved_from(t: Tree) -> Self {
        let mut w = Self::of(t).with_new_tasty(RESOLVED);
        let t = &w.tree;
        let builtins: Vec<String> = t
            .plugins
            .iter()
            .zip(&t.bundles)
            .filter(|(p, b)| **b || p.0 == "com.tasty.agent-stream")
            .map(|(p, _)| p.0.clone())
            .collect();
        let lock = w.resolved_lock(|_| {});
        w.resolved = Some(Resolved {
            tag_ref: ok(format!("tag {TASTY_TAG_OBJECT}\n")),
            tag_object: ok(format!("commit {TASTY_COMMIT}\n")),
            builtin_rs: ok(builtin_rs(&builtins)),
            builtins,
            lock: None,
            audit: None,
            marker: None,
            notes: None,
            digests: BTreeMap::new(),
        });
        w.set_lock(lock);
        w
    }

    fn res(&mut self) -> &mut Resolved {
        self.resolved.as_mut().expect("a resolved world")
    }

    fn builtins(&self) -> Vec<String> {
        self.resolved.as_ref().expect("resolved").builtins.clone()
    }

    /// The plugins of the tag that Tasty bundles: those whose manifest says bundle = true.
    fn bundled(&self) -> Vec<Plugin> {
        let t = &self.tree;
        t.plugins
            .iter()
            .zip(&t.bundles)
            .filter(|(_, b)| **b)
            .map(|(p, _)| p.clone())
            .collect()
    }

    /// The good lock asset after `edit` changed its plugin tables.
    fn resolved_lock(&self, edit: impl FnOnce(&mut Vec<LockPlugin>)) -> String {
        let mut plugins = self.lock_plugins(REPO, TAG, &self.bundled());
        edit(&mut plugins);
        render_lock(REPO, TAG, self.commit(), TASTY_REV, &plugins)
    }

    /// Publishes `lock` as the lock asset, with an audit bundle and marker block that
    /// match it and the good BUILTINS.
    fn set_lock(&mut self, lock: String) {
        let builtins = self.builtins();
        self.reseal(lock, &builtins);
    }

    /// Publishes `lock` and an audit bundle whose resolution names its hash and
    /// `builtins`, so that the marker block matches both.
    fn reseal(&mut self, lock: String, builtins: &[String]) {
        let resolution = resolution_text(&sha256_of(lock.as_bytes()), builtins);
        self.res().lock = Some(lock);
        self.set_audit(&[(AUDIT_MEMBER, resolution.as_str())]);
    }

    /// Publishes the audit bundle of `files`, with a candidate file as tasty keeps one.
    fn set_audit(&mut self, files: &[(&str, &str)]) {
        let meta = String::from_utf8(self.assets["release-meta.toml"].clone()).expect("utf-8");
        let candidate = format!("candidates/{TAG}/release-meta.toml");
        let mut all: Vec<(&str, &str)> = files.to_vec();
        all.push((candidate.as_str(), meta.as_str()));
        self.res().audit = Some(tar_gz(&all));
    }

    /// The sha256 of the published lock asset.
    fn lock_sha(&self) -> String {
        let r = self.resolved.as_ref().expect("resolved");
        sha256_of(r.lock.as_ref().expect("a lock asset").as_bytes())
    }

    /// The marker block that matches the published assets.
    fn marker_lines(&self) -> Vec<String> {
        let r = self.resolved.as_ref().expect("resolved");
        let sha = |data: &Option<Vec<u8>>| data.as_deref().map(sha256_of).unwrap_or_default();
        vec![
            format!("Tasty tag: v{}", self.new_tasty),
            format!("Tasty commit: {TASTY_COMMIT}"),
            format!("Official plugins tag: {TAG}"),
            format!(
                "Official plugins lock sha256: {}",
                sha(&r.lock.clone().map(String::into_bytes))
            ),
            format!("Official plugins resolution sha256: {}", sha(&r.audit)),
            "Resolution run: 123456789".to_string(),
        ]
    }

    /// The marker block with line `i` set to `line`.
    fn set_marker_line(&mut self, i: usize, line: String) {
        let mut lines = self.marker_lines();
        lines[i] = line;
        self.res().marker = Some(lines);
    }

    fn commit(&self) -> &str {
        &self.tree.commit
    }

    fn good_block(&self) -> Vec<String> {
        vec![
            format!("Commit: {}", self.commit()),
            format!("tasty rev: {TASTY_REV}"),
            pending(TASTY_REV),
        ]
    }

    fn meta_text(&self, tag: &str, commit: &str, rev: &str) -> String {
        let mut s = format!(
            "schema = 1\n\n[release]\nrepository = \"{REPO}\"\ntag = \"{tag}\"\n\
             commit = \"{commit}\"\ntasty_rev = \"{rev}\"\n"
        );
        for (id, version) in &self.meta_plugins {
            s.push_str(&format!(
                "\n[[plugin]]\nid = \"{id}\"\nversion = \"{version}\"\n"
            ));
            match self.bundle.get(id) {
                Some(Some(value)) => s.push_str(&format!("bundle = {value}\n")),
                Some(None) => {}
                None => s.push_str("bundle = true\n"),
            }
        }
        s
    }

    /// Publishes the release-meta.toml of `meta_text`.
    fn set_meta(&mut self, tag: &str, commit: &str, rev: &str) {
        let meta = self.meta_text(tag, commit, rev);
        self.assets
            .insert("release-meta.toml".into(), meta.into_bytes());
    }

    /// The lock tables of `plugins`, with the published archives of Release `tag` of `repo`.
    fn lock_plugins(&self, repo: &str, tag: &str, plugins: &[Plugin]) -> Vec<LockPlugin> {
        let hashes = sha256_all(&self.assets);
        plugins
            .iter()
            .map(|plugin| LockPlugin {
                id: plugin.0.clone(),
                version: plugin.1.clone(),
                bundle: "true".into(),
                artifacts: PLATFORMS
                    .iter()
                    .map(|platform| {
                        let name = archive_name(plugin, platform);
                        LockArtifact {
                            platform: platform.to_string(),
                            url: format!(
                                "https://github.com/{repo}/releases/download/{tag}/{name}"
                            ),
                            sha256: hashes[&name].clone(),
                            file: name,
                        }
                    })
                    .collect(),
            })
            .collect()
    }

    /// The tasty lock file that bundles the published archives.
    fn lock_text(&self, repo: &str, tag: &str, commit: &str, rev: &str) -> String {
        render_lock(
            repo,
            tag,
            commit,
            rev,
            &self.lock_plugins(repo, tag, &self.archived),
        )
    }

    fn promoted_notes(&self) -> String {
        self.promoted_notes_on(ON)
    }

    /// The notes of the promotion whose --verified-on is `on`.
    fn promoted_notes_on(&self, on: &str) -> String {
        notes_with(&[
            format!("Commit: {}", self.commit()),
            format!("tasty rev: {TASTY_REV}"),
            format!("Requires Tasty: {MIN} or later"),
            format!(
                "Verified with Tasty: {MIN} (minimum), {} (bundled) on {on}",
                self.new_tasty
            ),
        ])
    }

    /// The arguments of a good run: default_args with this world's --new-tasty.
    fn args(&self) -> Vec<&str> {
        let mut args: Vec<&str> = default_args();
        args[5] = &self.new_tasty;
        args
    }

    /// The published Tasty assets, by name.
    fn tasty_assets(&self) -> BTreeMap<String, Vec<u8>> {
        let mut assets = BTreeMap::new();
        if let Some(r) = &self.resolved {
            if let Some(lock) = &r.lock {
                assets.insert(LOCK_ASSET.to_string(), lock.clone().into_bytes());
            }
            if let Some(audit) = &r.audit {
                assets.insert(AUDIT_ASSET.to_string(), audit.clone());
            }
        }
        assets
    }

    fn entries(&self) -> Vec<Entry> {
        let release = format!("api repos/{REPO}/releases/tags/{TAG} --jq");
        let latest = format!("api repos/{REPO}/releases/latest --jq .tag_name");
        let hashes = sha256_all(&self.assets);
        let mut assets = String::new();
        for name in self.assets.keys() {
            let digest = self.digests.get(name).unwrap_or(&hashes[name]);
            assets.push_str(&format!("{name} sha256:{digest}\n"));
        }
        let mut r = Vec::new();
        if let Some(reply) = &self.latest_recheck {
            r.push(Entry {
                args: latest.clone(),
                phase: "before",
                nth: 3,
                reply: reply.clone(),
            });
        }
        r.push(Entry {
            args: latest.clone(),
            phase: "before",
            nth: 0,
            reply: self.latest.clone(),
        });
        r.push(Entry {
            args: latest,
            phase: "after",
            nth: 0,
            reply: self.latest_after_edit.clone(),
        });
        r.extend([
            entry(
                format!("api repos/{REPO} --jq .full_name"),
                ok(format!("{REPO}\n")),
            ),
            entry(format!("{release} {STATE_JQ}"), self.state.clone()),
            entry(format!("{release} .body"), ok(format!("{}\n", self.notes))),
            entry(format!("{release} {ASSETS_JQ}"), ok(assets)),
            entry(
                format!("api repos/{REPO}/git/ref/tags/{TAG} --jq {OBJECT_JQ}"),
                self.tag_ref.clone(),
            ),
            entry(
                format!("api repos/{REPO}/git/tags/{TAG_OBJECT} --jq {OBJECT_JQ}"),
                self.tag_object.clone(),
            ),
        ]);
        let new = &self.new_tasty;
        match &self.resolved {
            // Only one of the two ways to read the bundling Tasty has replies.
            None => r.push(entry(
                format!("api {RAW} repos/{TASTY}/contents/official-plugins.lock.toml?ref=v{new}"),
                self.lock.clone(),
            )),
            Some(res) => {
                let tasty_release = format!("api repos/{TASTY}/releases/tags/v{new} --jq");
                let notes = res.notes.clone().unwrap_or_else(|| {
                    let marker = res.marker.clone().unwrap_or_else(|| self.marker_lines());
                    ok(tasty_notes(&marker))
                });
                let files = self.tasty_assets();
                let hashes = sha256_all(&files);
                let mut listed =
                    format!("tasty-{new}-linux-x64.tar.gz sha256:{}\n", "a".repeat(64));
                for name in files.keys() {
                    let digest = res.digests.get(name).unwrap_or(&hashes[name]);
                    listed.push_str(&format!("{name} sha256:{digest}\n"));
                }
                r.extend([
                    entry(format!("{tasty_release} .body"), notes),
                    entry(format!("{tasty_release} {ASSETS_JQ}"), ok(listed)),
                    entry(
                        format!("api repos/{TASTY}/git/ref/tags/v{new} --jq {OBJECT_JQ}"),
                        res.tag_ref.clone(),
                    ),
                    entry(
                        format!("api repos/{TASTY}/git/tags/{TASTY_TAG_OBJECT} --jq {OBJECT_JQ}"),
                        res.tag_object.clone(),
                    ),
                    entry(
                        format!(
                            "api {RAW} repos/{TASTY}/contents/{BUILTINS_FILE}?ref={TASTY_COMMIT}"
                        ),
                        res.builtin_rs.clone(),
                    ),
                ]);
            }
        }
        for (version, reply) in &self.tasty {
            r.push(entry(
                format!("api repos/{TASTY}/releases/tags/v{version} --jq {STATE_JQ}"),
                reply.clone(),
            ));
        }
        r
    }
}

struct Run {
    result: GateRun,
    stderr: String,
    calls: String,
    edits: Vec<String>,
    edited_notes: Option<String>,
}

impl Run {
    fn edits(&self) -> &[String] {
        &self.edits
    }

    fn assert_refused(&self, what: &str) {
        assert_eq!(self.result, 1, "{what}");
        assert!(
            self.edits.is_empty(),
            "{what}: refused run edited the Release\n{}",
            self.calls
        );
        for unknown in [
            "fake gh: no reply",
            "fake gh: unknown download option",
            "fake gh: release not found",
        ] {
            assert!(
                !self.result.output.contains(unknown),
                "{what}: the script made a call the fake does not know\n{:?}",
                self.result
            );
        }
    }

    /// Refused by check `check`, with each of `words` in its message.
    fn assert_check(&self, what: &str, check: u8, words: &[&str]) {
        self.assert_refused(what);
        let prefix = format!("check {check}: ");
        for word in std::iter::once(prefix.as_str()).chain(words.iter().copied()) {
            assert!(
                self.result.output.contains(word),
                "{what}: no {word:?} in\n{:?}",
                self.result
            );
        }
    }

    /// Refused by check 8, with each of `names` in its message.
    fn assert_check_8(&self, what: &str, names: &[&str]) {
        self.assert_check(what, 8, names);
    }

    /// Promoted with the one edit, check 8 skipped or not.
    fn assert_promoted(&self, what: &str, skipped: bool) {
        assert_eq!(self.result, 0, "{what}");
        assert_eq!(self.edits.len(), 1, "{what}: {}", self.calls);
        assert_eq!(
            self.result.output.contains("Check 8 skipped"),
            skipped,
            "{what}: {:?}",
            self.result
        );
    }
}

fn promote(world: &World, args: &[&str]) -> Run {
    let fake = Fake::new(&world.entries(), &world.assets);
    for name in &world.unreadable {
        fake.unreadable(name);
    }
    if world.resolved.is_some() {
        let tag = format!("v{}", world.new_tasty);
        fake.release_assets(TASTY, &tag, &world.tasty_assets());
    }
    let mut cmd = support::git_env::command("bash");
    cmd.arg(world.tree.dir.path().join("scripts/release-promote.sh"))
        .args(args)
        .env("GH_REPO", REPO);
    let out = fake
        .apply(&mut cmd)
        .output()
        .expect("run scripts/release-promote.sh");
    Run {
        result: GateRun::from_output(&out),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        calls: fake.calls(),
        edits: fake.edits(),
        edited_notes: fake.edited_notes(),
    }
}

fn default_args() -> Vec<&'static str> {
    vec![
        "--tag",
        TAG,
        "--min-tasty",
        MIN,
        "--new-tasty",
        NEW,
        "--verified-on",
        ON,
    ]
}

fn run_good(world: &World) -> Run {
    promote(world, &world.args())
}

#[test]
fn promotion_rewrites_the_requires_line_once_and_marks_latest() {
    let w = World::good();
    let run = run_good(&w);
    assert_eq!(run.result, 0);
    let edits = run.edits();
    assert_eq!(edits.len(), 1, "{}", run.calls);
    assert!(
        edits[0].starts_with(&format!("release edit {TAG} --notes-file ")),
        "{}",
        edits[0]
    );
    assert!(
        edits[0].ends_with(" --prerelease=false --latest"),
        "{}",
        edits[0]
    );
    let notes = run.edited_notes.expect("notes sent with the edit");
    assert_eq!(notes, format!("{}\n", w.promoted_notes().trim_end()));
    assert_eq!(notes.matches("Requires Tasty:").count(), 1, "{notes}");
    assert!(!notes.contains("pending"), "{notes}");
}

#[test]
fn promotion_is_allowed_when_there_is_no_latest_release() {
    let mut w = World::good();
    w.latest = not_found();
    let run = run_good(&w);
    assert_eq!(run.result, 0);
    assert_eq!(run.edits().len(), 1);
}

#[test]
fn a_failed_latest_lookup_is_not_taken_as_no_latest_release() {
    let mut w = World::good();
    w.latest = server_error();
    promote(&w, &default_args()).assert_refused("Latest lookup failed");
}

#[test]
fn an_already_promoted_release_with_the_same_lines_succeeds_without_an_edit() {
    let mut w = World::good();
    w.latest = ok(format!("{TAG}\n"));
    w.notes = w.promoted_notes();
    // Check 0 comes before check 1, which would refuse a release that is no pre-release.
    w.state = ok("false false\n");
    let run = run_good(&w);
    assert_eq!(run.result, 0);
    assert!(run.edits().is_empty(), "{}", run.calls);
}

#[test]
fn an_already_latest_release_with_other_lines_is_refused() {
    let mut w = World::good();
    w.latest = ok(format!("{TAG}\n"));
    w.notes = w.promoted_notes().replace(ON, "linux-x64");
    run_good(&w).assert_refused("Latest with other Verified line");
    let mut w = World::good();
    w.latest = ok(format!("{TAG}\n"));
    run_good(&w).assert_refused("Latest with a pending line");
}

#[test]
fn promotion_refuses_a_release_that_is_not_a_published_prerelease() {
    for state in ["false false\n", "true true\n"] {
        let mut w = World::good();
        w.state = ok(state);
        run_good(&w).assert_refused(state);
    }
    let mut w = World::good();
    w.state = not_found();
    run_good(&w).assert_refused("no Release");
}

#[test]
fn the_commit_line_is_compared_with_the_peeled_tag_commit() {
    // The Commit line names the tag object, not the commit it points at.
    let mut w = World::good();
    w.notes = notes_with(&[
        format!("Commit: {TAG_OBJECT}"),
        format!("tasty rev: {TASTY_REV}"),
        pending(TASTY_REV),
    ]);
    run_good(&w).assert_refused("Commit is the tag object");
    // The annotated tag points at another commit.
    let mut w = World::good();
    w.tag_object = ok(format!("commit {OTHER_COMMIT}\n"));
    run_good(&w).assert_refused("tag points at another commit");
    // A lightweight tag points at the commit directly.
    let mut w = World::good();
    w.tag_ref = ok(format!("commit {}\n", w.commit()));
    assert_eq!(run_good(&w).result, 0);
}

#[test]
fn promotion_refuses_tasty_releases_that_are_not_published() {
    let mut w = World::good();
    w.tasty.insert(NEW.into(), ok("false true\n"));
    run_good(&w).assert_refused("new Tasty is a pre-release");
    let mut w = World::good();
    w.tasty.insert(NEW.into(), not_found());
    run_good(&w).assert_refused("no new Tasty release");
    let mut w = World::good();
    w.tasty.insert("0.14.0".into(), ok("true false\n"));
    let mut args = default_args();
    args[3] = "0.14.0";
    promote(&w, &args).assert_refused("min Tasty is a draft");
}

#[test]
fn promotion_refuses_a_release_that_no_published_tasty_bundles() {
    let mut w = World::good();
    w.lock = not_found();
    run_good(&w).assert_refused("no lock file");
    for what in [
        "other repository",
        "other tag",
        "other commit",
        "tag object",
    ] {
        let mut w = World::good();
        let commit = w.commit().to_string();
        let lock = match what {
            "other repository" => {
                w.lock_text("someone/tasty-official-plugins", TAG, &commit, TASTY_REV)
            }
            "other tag" => w.lock_text(REPO, "v1.2.2", &commit, TASTY_REV),
            "other commit" => w.lock_text(REPO, TAG, OTHER_COMMIT, TASTY_REV),
            _ => w.lock_text(REPO, TAG, TAG_OBJECT, TASTY_REV),
        };
        w.lock = ok(lock);
        run_good(&w).assert_refused(what);
    }
}

#[test]
fn the_minimum_tasty_may_not_be_newer_than_the_bundling_tasty() {
    // The manifests require 0.16.0 too, so that only check 4 is left to refuse.
    let mut w = World::of(tree_with(|_, m| with_min_tasty(m, "0.16.0")));
    w.tasty.insert("0.16.0".into(), ok("false false\n"));
    let mut args = default_args();
    args[3] = "0.16.0";
    let run = promote(&w, &args);
    run.assert_refused("min > new");
    assert!(run.result.output.contains("check 4: "), "{:?}", run.result);
    // An older minimum is fine.
    let mut args = default_args();
    args[3] = "0.14.0";
    let w = World::of(tree_with(|_, m| with_min_tasty(m, "0.14.0")));
    promote(&w, &args).assert_promoted("older minimum", false);
}

#[test]
fn check_8_judges_the_manifests_of_the_good_world() {
    run_good(&World::good()).assert_promoted("values equal to --min-tasty", false);
}

#[test]
fn a_tag_without_values_passes_check_8_while_no_tag_is_listed() {
    let w = World::of(tree_with(|_, m| m.to_string()));
    run_good(&w).assert_promoted("no values, empty list", true);
}

#[test]
fn a_listed_tag_skips_check_8_before_its_manifests_are_read() {
    let t = tree_with(|_, m| m.to_string());
    list_unvalued(
        &t,
        &[
            format!("v1.2.2 {OTHER_COMMIT}"),
            format!("{TAG} {}", t.commit),
        ],
    );
    run_good(&World::of(t)).assert_promoted("listed, no values", true);
    // A manifest shape check 8 cannot read does not matter for a listed tag.
    let t = tree_with(|_, m| {
        before_first_table(
            m,
            &[
                "review_note = \"\"\"",
                "min_tasty_version = \"0.14.1\"",
                "\"\"\"",
            ],
        )
    });
    list_unvalued(&t, &[format!("{TAG} {}", t.commit)]);
    run_good(&World::of(t)).assert_promoted("listed, unreadable manifests", true);
}

#[test]
fn a_tag_without_values_is_refused_once_tags_are_listed() {
    // Another tag is listed.
    let t = tree_with(|_, m| m.to_string());
    list_unvalued(&t, &[format!("v1.2.2 {}", t.commit)]);
    run_good(&World::of(t)).assert_check_8("not listed", &[TAG]);
    // The tag is listed for another commit.
    let t = tree_with(|_, m| m.to_string());
    list_unvalued(&t, &[format!("{TAG} {OTHER_COMMIT}")]);
    run_good(&World::of(t)).assert_check_8("listed for another commit", &[TAG, OTHER_COMMIT]);
}

#[test]
fn each_manifest_is_compared_with_the_minimum_tasty_on_its_own() {
    let count = tree().crates.len();
    for i in [0, count / 2, count - 1] {
        // One value differs; the others are MIN.
        let t = tree_with(|j, m| with_min_tasty(m, if j == i { "0.14.1" } else { MIN }));
        let name = t.crates[i].clone();
        run_good(&World::of(t)).assert_check_8("one value differs", &[&name, "0.14.1"]);
        // One manifest has no value.
        let t = tree_with(|j, m| {
            if j == i {
                m.to_string()
            } else {
                with_min_tasty(m, MIN)
            }
        });
        let name = t.crates[i].clone();
        run_good(&World::of(t))
            .assert_check_8("one value missing", &[&name, "no min_tasty_version"]);
    }
}

/// Gives the work tree manifests of `tree` min_tasty_version = `value`, after the tag
/// commit is made: the commit keeps its own values.
fn change_work_tree_min_tasty(tree: &Tree, value: &str) {
    for crate_name in &tree.crates {
        let path = tree
            .dir
            .path()
            .join(format!("crates/{crate_name}/tasty-plugin.toml"));
        let text = std::fs::read_to_string(&path).expect("read work tree manifest");
        let changed = with_min_tasty(&without_min_tasty(&text), value);
        std::fs::write(&path, changed).expect("write work tree manifest");
    }
}

#[test]
fn check_8_reads_the_manifests_of_the_tag_commit_not_the_work_tree() {
    // The tag commit requires MIN; the work tree has another value.
    let t = tree();
    change_work_tree_min_tasty(&t, "0.14.1");
    run_good(&World::of(t)).assert_promoted("tag commit MIN, work tree other", false);
    // The work tree requires MIN; the tag commit has another value.
    let t = tree_with(|_, m| with_min_tasty(m, "0.14.1"));
    change_work_tree_min_tasty(&t, MIN);
    let name = t.crates[0].clone();
    run_good(&World::of(t)).assert_check_8("work tree MIN, tag commit other", &[&name, "0.14.1"]);
}

/// Refused by check 8 as unreadable when only manifest 1 is `shape(base with MIN)`, or when
/// every manifest is `shape(base)`.
fn assert_unreadable(what: &str, shape: impl Fn(&str) -> String) {
    let t = tree_with(|j, m| {
        let m = with_min_tasty(m, MIN);
        if j == 1 { shape(&m) } else { m }
    });
    let name = t.crates[1].clone();
    run_good(&World::of(t)).assert_check_8(what, &[&name, "cannot be read"]);
}

/// Refused by check 8 as unreadable when every manifest has `shape` and no plain line, the
/// world that would pass as "no manifest has the key" if the shape were taken for no key.
fn assert_unreadable_everywhere(what: &str, shape: impl Fn(&str) -> String) {
    let t = tree_with(|_, m| shape(m));
    let name = t.crates[0].clone();
    run_good(&World::of(t)).assert_check_8(what, &[&name, "cannot be read"]);
}

#[test]
fn manifests_whose_value_is_not_one_plain_top_level_line_are_refused() {
    let quoted = r#""min_tasty_version" = "0.15.0""#;
    assert_unreadable("quoted key", |m| {
        m.replace(r#"min_tasty_version = "0.15.0""#, quoted)
    });
    assert_unreadable("key in a table", |m| {
        at_end(&without_min_tasty(m), &[r#"min_tasty_version = "0.15.0""#])
    });
    assert_unreadable("empty string", |m| m.replace("\"0.15.0\"", "\"\""));
    assert_unreadable("leading zero", |m| m.replace("\"0.15.0\"", "\"01.0.0\""));
    assert_unreadable("two lines", |m| {
        before_first_table(m, &[r#"min_tasty_version = "0.15.0""#])
    });
    assert_unreadable("table named min_tasty_version", |m| {
        at_end(m, &["[min_tasty_version]", "probe = 1"])
    });
}

#[test]
fn shapes_where_a_line_search_misreads_the_top_level_value_are_refused() {
    let fake = [
        "review_note = \"\"\"",
        r#"min_tasty_version = "0.14.1""#,
        "\"\"\"",
    ];
    let escaped = r#""min_tasty_version" = "0.15.0""#;
    // A line inside a multi-line string, and an escaped key that TOML reads as the key.
    assert_unreadable("multi-line string and escaped key", |m| {
        let mut lines = fake.to_vec();
        lines.push(escaped);
        before_first_table(&without_min_tasty(m), &lines)
    });
    assert_unreadable("multi-line string", |m| {
        before_first_table(&without_min_tasty(m), &fake)
    });
    assert_unreadable("escaped key", |m| {
        before_first_table(&without_min_tasty(m), &[escaped])
    });
    // A top-level key made a table by a quoted header after the tables.
    assert_unreadable("quoted table header", |m| {
        at_end(m, &[r#"["min_tasty_version"]"#, "probe = 1"])
    });
    // An array element that looks like a table header does not end the top level.
    assert_unreadable("array then escaped key", |m| {
        before_first_table(
            &without_min_tasty(m),
            &["review_note = [", r#"["x"]"#, "]", escaped],
        )
    });
    // In every manifest and with no plain line, so that "no key" would pass the tag.
    assert_unreadable_everywhere("multi-line string only", |m| {
        before_first_table(
            m,
            &[
                "review_note = \"\"\"",
                r#"min_tasty_version = "0.15.0""#,
                "\"\"\"",
            ],
        )
    });
    // The string ends on a line that also reads as a bare key line, so only the multi-line
    // string itself makes the manifest unreadable.
    assert_unreadable_everywhere("multi-line string ending on a key line", |m| {
        before_first_table(
            m,
            &[
                "review_note = \"\"\"",
                r#"min_tasty_version = "0.15.0""#,
                "end = 1\"\"\"",
            ],
        )
    });
    assert_unreadable_everywhere("escape in a key", |m| {
        before_first_table(m, &[r#""min_tasty\u005fversion" = "0.15.0""#])
    });
    assert_unreadable_everywhere("escape in a table header", |m| {
        at_end(m, &[r#"["min_tasty\u005fversion"]"#, "probe = 1"])
    });
}

/// Refused by check 8 as unreadable for `reason` when manifest 1 is `shape(base)`, with
/// `base` holding no min_tasty_version, and the others carry MIN.
fn assert_unreadable_because(what: &str, reason: &str, shape: impl Fn(&str) -> String) {
    let t = tree_with(|j, m| {
        if j == 1 {
            shape(m)
        } else {
            with_min_tasty(m, MIN)
        }
    });
    let name = t.crates[1].clone();
    run_good(&World::of(t)).assert_check_8(what, &[&name, "cannot be read", reason]);
}

#[test]
fn table_headers_are_refused_for_their_first_part() {
    let quoted = "a quote or backslash in the first part of a table name";
    // Valid TOML whose quoted table does not spell the key: only the quote rule refuses it.
    assert_unreadable_because("quoted table beside the value", quoted, |m| {
        at_end(
            &with_min_tasty(m, MIN),
            &[r#"["release-notes"]"#, "probe = 1"],
        )
    });
    // Valid TOML whose escaped table is the top-level key min_tasty_version.
    assert_unreadable_because("escaped table only", quoted, |m| {
        at_end(m, &[r#"["min_tasty\u005fversion"]"#, "probe = 1"])
    });
    // Valid TOML with the bare table [min_tasty_version] only. The line names the key, so
    // the rule for lines that name it reports it first; the table rule gives the same
    // refusal.
    assert_unreadable_because("bare table only", "min_tasty_version not on a line", |m| {
        at_end(m, &["[min_tasty_version]", "probe = 1"])
    });
}

#[test]
fn brackets_must_balance_outside_strings() {
    assert_unreadable_because(
        "brackets open at the end",
        "brackets still open at the end of the file",
        |m| at_end(&with_min_tasty(m, MIN), &["review_note = ["]),
    );
    assert_unreadable_because(
        "a bracket that closes nothing",
        "a bracket that closes nothing",
        |m| at_end(&with_min_tasty(m, MIN), &["review_note = ]"]),
    );
}

#[test]
fn a_plain_value_line_is_read_beside_arrays_and_other_lines() {
    // A multi-line array before the first table, with an element like a table header.
    let w = World::of(tree_with(|_, m| {
        before_first_table(
            &with_min_tasty(m, MIN),
            &["review_note = [", r#"["x"]"#, "]"],
        )
    }));
    run_good(&w).assert_promoted("array with a header-like element", false);
    // A multi-line array whose element lines carry comments.
    let w = World::of(tree_with(|_, m| {
        before_first_table(
            &with_min_tasty(m, MIN),
            &[
                "permissions = [",
                r#"  "a", # a comment ]"#,
                r#"  "b",  # ["c"]"#,
                "]",
            ],
        )
    }));
    run_good(&w).assert_promoted("array with comments", false);
    // Check 8 does not judge whether a manifest is TOML: a value next to a line that is
    // not TOML is still read. The check CI of the tag commit parses the manifests with the
    // tasty parser (crates/plugin-pin-check/tests/pin.rs) and fails on it.
    let w = World::of(tree_with(|_, m| {
        before_first_table(&with_min_tasty(m, MIN), &["review_note = not_toml"])
    }));
    run_good(&w).assert_promoted("a line that is not TOML", false);
}

#[test]
fn the_latest_release_is_compared_again_right_before_the_edit() {
    // A newer Release becomes Latest while the checks run: check 5 passed with v1.2.2, the
    // lookup right before the edit sees v1.3.0.
    let mut w = World::good();
    w.latest_recheck = Some(ok("v1.3.0\n"));
    let run = run_good(&w);
    run.assert_refused("newer Latest right before the edit");
    assert!(run.result.output.contains("check 5"), "{:?}", run.result);
    assert_eq!(
        run.calls
            .lines()
            .filter(|l| l.ends_with("releases/latest --jq .tag_name"))
            .count(),
        3,
        "{}",
        run.calls
    );
}

#[test]
fn an_older_tag_is_never_made_latest_again() {
    for latest in ["v1.3.0\n", "v1.2.10\n", "v2.0.0\n"] {
        let mut w = World::good();
        w.latest = ok(latest);
        run_good(&w).assert_refused(latest);
    }
    let mut w = World::good();
    w.latest = ok("v1.2.03\n");
    run_good(&w).assert_refused("Latest is no SemVer tag");
}

#[test]
fn the_marker_block_must_hold_one_pending_line() {
    for what in [
        "no Requires line",
        "settled Requires line",
        "two pending lines",
    ] {
        let mut w = World::good();
        let mut block = w.good_block();
        match what {
            "no Requires line" => block.truncate(2),
            "settled Requires line" => block[2] = "Requires Tasty: 0.14.0 or later".into(),
            _ => block.push(pending(TASTY_REV)),
        }
        w.notes = notes_with(&block);
        run_good(&w).assert_refused(what);
    }
}

#[test]
fn the_published_files_must_be_the_set_a_tag_release_uploads() {
    let mut w = World::good();
    w.assets.insert("extra.txt".into(), b"extra".to_vec());
    run_good(&w).assert_refused("extra file");

    let mut w = World::good();
    let name = archive_name(&w.archived[0], "linux-x64");
    w.assets.remove(&name);
    run_good(&w).assert_refused("missing archive");

    let mut w = World::good();
    w.assets.remove("plugins-macos-arm64.tsv");
    run_good(&w).assert_refused("missing TSV list");
}

#[test]
fn the_published_hashes_must_agree() {
    // An archive whose GitHub digest is not its SHA256SUMS hash.
    let mut w = World::good();
    let name = archive_name(&w.archived[1], "windows-arm64");
    w.digests.insert(name, "0".repeat(64));
    run_good(&w).assert_refused("archive digest");

    // A downloaded list whose GitHub digest differs from its content.
    let mut w = World::good();
    w.digests
        .insert("SHA256SUMS-linux-arm64.txt".into(), "0".repeat(64));
    run_good(&w).assert_refused("list digest");

    // The TSV list names another hash than SHA256SUMS.
    let mut w = World::good();
    let tsv = String::from_utf8(w.assets["plugins-linux-x64.tsv"].clone()).expect("utf-8");
    let first_hash = tsv
        .lines()
        .nth(1)
        .expect("row")
        .rsplit('\t')
        .next()
        .expect("hash");
    let changed = tsv.replace(first_hash, &"f".repeat(64));
    w.assets
        .insert("plugins-linux-x64.tsv".into(), changed.into_bytes());
    run_good(&w).assert_refused("TSV hash");

    // The lock file pins another hash.
    let mut w = World::good();
    let lock = w.lock.out.clone();
    let name = archive_name(&w.archived[0], "macos-arm64");
    let hash = sha256_all(&w.assets)[&name].clone();
    assert!(lock.contains(&hash));
    w.lock = ok(lock.replacen(&hash, &"e".repeat(64), 1));
    run_good(&w).assert_refused("lock hash");
}

#[test]
fn the_marker_block_and_the_lock_must_match_the_published_release_meta() {
    // release-meta.toml for another commit.
    let mut w = World::good();
    let meta = w.meta_text(TAG, OTHER_COMMIT, TASTY_REV);
    w.assets
        .insert("release-meta.toml".into(), meta.into_bytes());
    run_good(&w).assert_refused("release-meta commit");

    // Only the tasty rev line changed.
    let mut w = World::good();
    let mut block = w.good_block();
    block[1] = format!("tasty rev: {OTHER_REV}");
    w.notes = notes_with(&block);
    run_good(&w).assert_refused("tasty rev line");

    // Only the pending pin changed.
    let mut w = World::good();
    let mut block = w.good_block();
    block[2] = pending(OTHER_REV);
    w.notes = notes_with(&block);
    run_good(&w).assert_refused("pending pin");

    // The lock file was made from another tasty rev.
    let mut w = World::good();
    let commit = w.commit().to_string();
    w.lock = ok(w.lock_text(REPO, TAG, &commit, OTHER_REV));
    run_good(&w).assert_refused("lock tasty_rev");
}

#[test]
fn release_meta_for_another_tag_is_refused() {
    let mut w = World::good();
    let commit = w.commit().to_string();
    let meta = w.meta_text("v1.2.4", &commit, TASTY_REV);
    w.assets
        .insert("release-meta.toml".into(), meta.into_bytes());
    let run = run_good(&w);
    run.assert_refused("release-meta tag");
    assert!(
        run.result
            .output
            .contains("release-meta.toml is not for v1.2.3"),
        "{:?}",
        run.result
    );
}

#[test]
fn a_plugin_left_out_of_every_list_is_still_missing() {
    // The published files, lists, release-meta.toml, and lock agree with each other, but
    // the tag commit packages one plugin more.
    let t = tree();
    let mut published = t.plugins.clone();
    published.remove(0);
    let w = World::publishing(t, published.clone(), published);
    run_good(&w).assert_refused("one plugin left out everywhere");
}

#[test]
fn archives_named_unlike_the_tag_commit_are_refused() {
    // release-meta.toml lists the plugins of the tag commit, but the archives of one plugin
    // carry another name on all five platforms, and the lists, lock, and hashes follow it.
    let t = tree();
    let meta_plugins = t.plugins.clone();
    let mut archived = t.plugins.clone();
    archived[1].0 = format!("{}-renamed", archived[1].0);
    let w = World::publishing(t, archived, meta_plugins);
    run_good(&w).assert_refused("renamed archives");
}

#[test]
fn release_meta_must_list_the_plugins_of_the_tag_commit() {
    // The archives, lists, lock, and hashes are those of the tag commit; only the
    // [[plugin]] entries of release-meta.toml differ.
    for what in [
        "one version differs",
        "one plugin twice",
        "one plugin left out",
    ] {
        let t = tree();
        let archived = t.plugins.clone();
        let mut meta_plugins = t.plugins.clone();
        match what {
            "one version differs" => meta_plugins[1].1 = "9.9.9".into(),
            "one plugin twice" => meta_plugins.push(meta_plugins[0].clone()),
            _ => {
                meta_plugins.remove(1);
            }
        }
        let run = run_good(&World::publishing(t, archived, meta_plugins));
        run.assert_refused(what);
        assert!(
            run.result
                .output
                .contains("check 7: release-meta.toml lists other plugins"),
            "{what}: {:?}",
            run.result
        );
    }
}

/// `manifest` with its first version line, the one an archive name reads, set to
/// `version`.
fn with_version(manifest: &str, version: &str) -> String {
    let mut done = false;
    let out: String = manifest
        .lines()
        .map(|l| {
            let is_version = l
                .strip_prefix("version")
                .is_some_and(|rest| rest.trim_start().starts_with('='));
            if is_version && !done {
                done = true;
                format!("version = \"{version}\"\n")
            } else {
                format!("{l}\n")
            }
        })
        .collect();
    assert!(done, "no version line in\n{manifest}");
    out
}

/// Gives the work tree manifests of `tree` the version `version(i, tag commit version)`,
/// after the tag commit is made: the commit keeps its own versions.
fn change_work_tree_versions(tree: &Tree, version: impl Fn(usize, &str) -> String) {
    for (i, crate_name) in tree.crates.iter().enumerate() {
        let path = tree
            .dir
            .path()
            .join(format!("crates/{crate_name}/tasty-plugin.toml"));
        let text = std::fs::read_to_string(&path).expect("read work tree manifest");
        let changed = with_version(&text, &version(i, &tree.plugins[i].1));
        std::fs::write(&path, changed).expect("write work tree manifest");
    }
}

#[test]
fn check_7_reads_the_manifests_of_the_tag_commit_not_the_work_tree() {
    // The tag commit has the published versions; the work tree has other ones.
    let t = tree();
    change_work_tree_versions(&t, |_, _| "9.9.9".into());
    run_good(&World::of(t)).assert_promoted("tag commit published, work tree other", false);
    // The work tree has the published versions; the tag commit has other ones.
    let t = tree_with(|_, m| with_version(&with_min_tasty(m, MIN), "9.9.9"));
    let real = tree();
    change_work_tree_versions(&t, |i, _| real.plugins[i].1.clone());
    let published = real.plugins.clone();
    let run = run_good(&World::publishing(t, published.clone(), published));
    run.assert_refused("work tree published, tag commit other");
    assert!(run.result.output.contains("check 7: "), "{:?}", run.result);
}

#[test]
fn check_7_runs_the_list_bins_of_the_tag_commit_not_the_work_tree() {
    // The work tree scripts/check.sh lists one plugin crate less than the tag commit.
    let t = tree();
    let fewer: Vec<String> = t.crates[1..].to_vec();
    let script = format!(
        "#!/usr/bin/env bash\n[[ \"$1\" == list-bins ]] || exit 2\nprintf '%s\\n' {}\n",
        fewer.join(" ")
    );
    support::write_executable(&t.dir.path().join("scripts/check.sh"), script.into_bytes())
        .expect("write work tree check.sh");
    run_good(&World::of(t)).assert_promoted("work tree list-bins lists one less", false);
}

#[test]
fn every_sha256sums_line_is_judged_with_or_without_a_final_newline() {
    let sums = "SHA256SUMS-macos-arm64.txt";
    // The right list, ending without a newline. The GitHub digest follows the bytes.
    let mut w = World::good();
    let list = w.assets[sums].clone();
    assert_eq!(list.last(), Some(&b'\n'));
    w.assets
        .insert(sums.into(), list[..list.len() - 1].to_vec());
    run_good(&w).assert_promoted("right list without a final newline", false);
    // The right list, then a line that is no "<sha256>  <file>" without a newline.
    let mut w = World::good();
    let mut list = w.assets[sums].clone();
    list.extend_from_slice(b"junk");
    w.assets.insert(sums.into(), list);
    let run = run_good(&w);
    run.assert_refused("junk last line without a newline");
    assert!(
        run.result
            .output
            .contains(&format!("check 7: unexpected line in {sums}: 'junk'")),
        "{:?}",
        run.result
    );
    // One message: release-check.sh sums reports the line, and check 7 adds none.
    let errors = run
        .result
        .output
        .lines()
        .filter(|l| l.starts_with("error: ") || l.starts_with("::error::"))
        .count();
    assert_eq!(errors, 1, "{:?}", run.result);
    assert_eq!(run.stderr.lines().count(), 1, "{:?}", run.stderr);
}

const TSV_X64: &str = "plugins-linux-x64.tsv";

/// The published TSV list of linux-x64, as text.
fn tsv_of(w: &World) -> String {
    String::from_utf8(w.assets[TSV_X64].clone()).expect("utf-8 TSV")
}

/// Publishes `text` as the TSV list of linux-x64. The GitHub digest follows the bytes.
fn set_tsv(w: &mut World, text: impl Into<Vec<u8>>) {
    w.assets.insert(TSV_X64.into(), text.into());
}

/// Exactly one message, and stderr is that one line.
fn assert_one_message(run: &Run, what: &str) {
    let errors = run
        .result
        .output
        .lines()
        .filter(|l| l.starts_with("error: ") || l.starts_with("::error::"))
        .count();
    assert_eq!(errors, 1, "{what}: {:?}", run.result);
    assert_eq!(run.stderr.lines().count(), 1, "{what}: {:?}", run.stderr);
}

fn running_as_root() -> bool {
    let out = std::process::Command::new("id")
        .arg("-u")
        .output()
        .expect("run id -u");
    String::from_utf8_lossy(&out.stdout).trim() == "0"
}

#[test]
fn check_7_judges_the_tsv_rows_with_the_shared_script() {
    let script = read("scripts/release-promote.sh");
    assert!(
        script.contains("\"$CHECK\" rows \"$tsv\" "),
        "release-promote.sh does not call release-check.sh rows"
    );
}

#[test]
fn a_tsv_list_without_a_final_newline_is_taken() {
    let mut w = World::good();
    let tsv = tsv_of(&w);
    set_tsv(&mut w, tsv.trim_end_matches('\n'));
    run_good(&w).assert_promoted("TSV without a final newline", false);
}

#[test]
fn a_tsv_list_with_a_row_twice_is_reported_once() {
    let mut w = World::good();
    let tsv = tsv_of(&w);
    let mut lines: Vec<&str> = tsv.lines().collect();
    lines[2] = lines[1];
    set_tsv(&mut w, lines.join("\n") + "\n");
    let run = run_good(&w);
    run.assert_refused("a row twice, one row missing");
    assert!(
        run.result.output.contains(&format!(
            "check 7: {TSV_X64} does not list the archives of SHA256SUMS-linux-x64.txt"
        )),
        "{:?}",
        run.result
    );
    assert_one_message(&run, "a row twice, one row missing");
}

#[test]
fn a_tsv_row_must_name_the_id_and_version_of_the_tag_commit() {
    // The file column stays; the id with a hyphen is split another way.
    let mut w = World::good();
    let (id, version) = w
        .archived
        .iter()
        .find(|(id, _)| id.contains('-'))
        .cloned()
        .expect("a plugin id with a hyphen");
    let (head, tail) = id.rsplit_once('-').expect("hyphen");
    let file = format!("{id}-{version}-linux-x64.tar.gz");
    let tsv = tsv_of(&w);
    let old = format!("{id}\t{version}\tlinux-x64\t{file}\t");
    let new = format!("{head}\t{tail}-{version}\tlinux-x64\t{file}\t");
    assert!(tsv.contains(&old), "{tsv}");
    set_tsv(&mut w, tsv.replace(&old, &new));
    let run = run_good(&w);
    run.assert_refused("id split at another hyphen");
    assert!(
        run.result
            .output
            .contains(&format!("check 7: {TSV_X64} does not list the archives")),
        "{:?}",
        run.result
    );
    assert_one_message(&run, "id split at another hyphen");
}

#[test]
fn a_tsv_list_with_a_nul_byte_is_refused() {
    let mut w = World::good();
    let tsv = tsv_of(&w).replacen('\n', "\0\n", 2);
    set_tsv(&mut w, tsv);
    let run = run_good(&w);
    run.assert_refused("NUL");
    assert!(
        run.result
            .output
            .contains(&format!("check 7: {TSV_X64} has a NUL byte")),
        "{:?}",
        run.result
    );
    assert_one_message(&run, "NUL");
}

#[test]
fn a_tsv_list_that_cannot_be_read_is_reported_once() {
    // root reads the file anyway, so the case is skipped.
    if running_as_root() {
        eprintln!("running as root: the unreadable TSV case is skipped");
        return;
    }
    let mut w = World::good();
    w.unreadable.push(TSV_X64.into());
    let run = run_good(&w);
    run.assert_refused("unreadable TSV");
    assert!(
        run.stderr
            .contains(&format!("check 7: cannot read {TSV_X64}")),
        "{:?}",
        run.result
    );
    assert_one_message(&run, "unreadable TSV");
}

/// A change of the text of a TSV list.
type TsvChange = Box<dyn Fn(&str) -> String>;

#[test]
fn a_tsv_list_needs_the_header_line_and_five_columns() {
    let header = "id\tversion\tplatform\tfile\tsha256\n";
    let cases: Vec<(&str, TsvChange)> = vec![
        (
            "junk header line",
            Box::new(move |t: &str| t.replacen(header, "junk\n", 1)),
        ),
        (
            "space after the header line",
            Box::new(move |t: &str| {
                t.replacen(header, "id\tversion\tplatform\tfile\tsha256 \n", 1)
            }),
        ),
        (
            "a sixth column",
            Box::new(|t: &str| {
                let mut lines: Vec<String> = t.lines().map(String::from).collect();
                lines[1].push_str("\textra");
                lines.join("\n") + "\n"
            }),
        ),
    ];
    for (what, change) in cases {
        let mut w = World::good();
        let tsv = tsv_of(&w);
        let changed = change(&tsv);
        assert_ne!(changed, tsv, "{what}");
        set_tsv(&mut w, changed);
        let run = run_good(&w);
        run.assert_refused(what);
        assert!(
            run.result.output.contains(&format!("check 7: {TSV_X64} ")),
            "{what}: {:?}",
            run.result
        );
        assert_one_message(&run, what);
    }
}

#[test]
fn the_good_world_publishes_the_files_of_a_real_release() {
    let w = World::good();
    // Each list-bins crate on each platform, the two lists per platform, release-meta.toml.
    assert_eq!(
        w.assets.len(),
        w.tree.plugins.len() * PLATFORMS.len() + 2 * PLATFORMS.len() + 1
    );
    // As many plugins as a tag run of release.yml checks for.
    let release = read(".github/workflows/release.yml");
    let count: usize = line_value(&release, "  PLUGIN_COUNT: ", "release.yml")
        .trim_matches('"')
        .parse()
        .expect("PLUGIN_COUNT");
    assert_eq!(w.tree.plugins.len(), count, "{:?}", w.tree.plugins);
}

#[test]
fn the_latest_release_must_be_the_tag_after_the_edit() {
    let mut w = World::good();
    w.latest_after_edit = ok("v1.2.2\n");
    let run = run_good(&w);
    assert_eq!(run.result, 1);
    assert_eq!(run.edits().len(), 1);
}

#[test]
fn bad_inputs_are_refused_before_any_call() {
    let cases: Vec<(&str, Vec<&str>)> = vec![
        ("two-line platforms", {
            let mut a = default_args();
            a[7] = "linux-x64\nmacos-arm64";
            a
        }),
        ("carriage return", {
            let mut a = default_args();
            a[7] = "linux-x64\r";
            a
        }),
        ("empty platforms", {
            let mut a = default_args();
            a[7] = " ";
            a
        }),
        ("tag with a leading zero", {
            let mut a = default_args();
            a[1] = "v01.2.3";
            a
        }),
        ("tag without v", {
            let mut a = default_args();
            a[1] = "1.2.3";
            a
        }),
        ("min is no version", {
            let mut a = default_args();
            a[3] = "0.15";
            a
        }),
        ("new is no version", {
            let mut a = default_args();
            a[5] = "v0.15.0";
            a
        }),
        ("missing option value", vec!["--tag"]),
    ];
    for (what, args) in cases {
        let run = promote(&World::good(), &args);
        assert_eq!(run.result, 2, "{what}");
        assert!(run.calls.is_empty(), "{what}: {}", run.calls);
    }
    // Each --verified-on below breaks one rule only, so that each rule is caught on its
    // own: the required platforms are there unless one is left out on purpose.
    for (what, on) in [
        // A line break after a comma, which the platform names alone would take.
        ("line feed", "linux-x64,\n macos-arm64, windows-x64"),
        ("carriage return", "linux-x64,\r macos-arm64, windows-x64"),
        // An empty name, which must not be skipped.
        ("leading comma", ", linux-x64, macos-arm64, windows-x64"),
        ("two commas", "linux-x64,, macos-arm64, windows-x64"),
        ("trailing comma", "linux-x64, macos-arm64, windows-x64,"),
        // A name that is not a release platform.
        ("typo", "linux-x64, linux-x86, macos-arm64, windows-x64"),
        (
            "names split by a space",
            "linux-x64, macos-arm64, windows-x64, linux-arm64 windows-arm64",
        ),
        (
            "a name twice",
            "linux-x64, linux-x64, macos-arm64, windows-x64",
        ),
        // A required platform left out.
        ("no linux-x64", "macos-arm64, windows-x64"),
        ("no macos-arm64", "linux-x64, windows-x64"),
        ("no windows-x64", "linux-x64, macos-arm64"),
        // Unknown and missing at once.
        ("no commas", "linux-x64 macos-arm64 windows-x64"),
    ] {
        let mut args = default_args();
        args[7] = on;
        let run = promote(&World::good(), &args);
        assert_eq!(run.result, 2, "{what}: {:?}", run.result);
        assert!(run.calls.is_empty(), "{what}: {}", run.calls);
        assert!(
            run.result.output.contains("--verified-on "),
            "{what}: {:?}",
            run.result
        );
    }
}

#[test]
fn verified_on_is_written_as_given_and_the_same_inputs_pass_check_0() {
    for on in [
        // All five platforms, in another order and with other spaces.
        "windows-x64,linux-x64 ,  macos-arm64, linux-arm64, windows-arm64",
        // One optional platform on its own.
        "linux-x64, macos-arm64, windows-x64, linux-arm64",
        "linux-x64, macos-arm64, windows-x64, windows-arm64",
    ] {
        let mut args = default_args();
        args[7] = on;
        let w = World::good();
        let run = promote(&w, &args);
        run.assert_promoted(on, false);
        let notes = run.edited_notes.expect("notes sent with the edit");
        assert_eq!(
            notes,
            format!("{}\n", w.promoted_notes_on(on).trim_end()),
            "{on}"
        );
        assert!(notes.contains(&format!("(bundled) on {on}\n")), "{notes}");
        // The same inputs once the Release is Latest with those notes.
        let mut w = World::good();
        w.latest = ok(format!("{TAG}\n"));
        w.notes = notes;
        w.state = ok("false false\n");
        let run = promote(&w, &args);
        assert_eq!(run.result, 0, "{on} again: {:?}", run.result);
        assert!(run.edits().is_empty(), "{on} again: {}", run.calls);
    }
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(support::repo_file(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
}

fn line_value<'a>(text: &'a str, prefix: &str, rel: &str) -> &'a str {
    text.lines()
        .find_map(|l| l.strip_prefix(prefix))
        .unwrap_or_else(|| panic!("{rel} has no line starting with {prefix:?}"))
}

#[test]
fn the_promotion_platforms_are_the_release_platforms() {
    let release = read(".github/workflows/release.yml");
    let promote = read("scripts/release-promote.sh");
    let from_release: Vec<&str> = line_value(&release, "  PLATFORMS: ", "release.yml")
        .split_whitespace()
        .collect();
    let from_promote: Vec<&str> = line_value(&promote, "PLATFORMS=(", "release-promote.sh")
        .trim_end_matches(')')
        .split_whitespace()
        .collect();
    assert_eq!(from_promote, from_release);
    assert_eq!(from_release, PLATFORMS);
    // The platforms --verified-on must name are release platforms.
    let required: Vec<&str> = line_value(&promote, "REQUIRED_PLATFORMS=(", "release-promote.sh")
        .trim_end_matches(')')
        .split_whitespace()
        .collect();
    assert!(!required.is_empty());
    for platform in &required {
        assert!(PLATFORMS.contains(platform), "{platform} in {required:?}");
    }
}

#[test]
fn the_promote_workflow_runs_the_script_one_at_a_time() {
    let wf = read(".github/workflows/promote.yml");
    assert!(wf.contains("\n  workflow_dispatch:\n"), "{wf}");
    assert!(!wf.contains("\n  push:"), "{wf}");
    // One group for the whole repository, not one per tag.
    assert!(
        wf.contains("concurrency:\n  group: promote\n  cancel-in-progress: false\n"),
        "{wf}"
    );
    assert!(
        wf.contains("scripts/release-promote.sh --tag \"$TAG\""),
        "{wf}"
    );
    assert!(wf.contains("refs/heads/main"), "{wf}");
}

// ---- A Tasty release from RESOLVED on: checks 3 and 7 read its Release ----

/// The plugin of the tag that BUILTINS leaves out in the pre-Pi fixture.
fn outside_builtins(w: &World) -> Plugin {
    let builtins = w.builtins();
    let outside: Vec<&Plugin> = w
        .tree
        .plugins
        .iter()
        .filter(|p| !builtins.contains(&p.0))
        .collect();
    assert_eq!(outside.len(), 1, "{outside:?}");
    outside[0].clone()
}

#[test]
fn a_resolved_tasty_release_promotes_with_the_assets_of_its_release() {
    let w = World::resolved();
    assert!(w.bundled().iter().any(|p| p.0 == "com.tasty.pi"));
    run_good(&w).assert_promoted("current bundle", false);

    let w = World::resolved_before_pi();
    let builtins = w.builtins();
    let bundled = w.bundled();
    assert!(builtins.len() > bundled.len(), "{builtins:?}");
    assert!(w.tree.plugins.len() > builtins.len(), "{builtins:?}");
    let run = run_good(&w);
    run.assert_promoted("resolved world", false);
    let notes = run.edited_notes.expect("notes sent with the edit");
    assert_eq!(notes, format!("{}\n", w.promoted_notes().trim_end()));
    assert!(notes.contains(&format!("{RESOLVED} (bundled)")), "{notes}");
    // The table has no reply for the lock file of the tag, and the run did not ask.
    assert!(
        !run.calls.contains("contents/official-plugins.lock.toml"),
        "{}",
        run.calls
    );
    assert!(
        run.calls
            .contains(&format!("release download v{RESOLVED} -R {TASTY} ")),
        "{}",
        run.calls
    );
}

#[test]
fn a_tasty_release_below_the_resolved_one_reads_the_lock_file_of_its_tag() {
    for version in [NEW, "0.15.1"] {
        let w = World::good().with_new_tasty(version);
        let run = run_good(&w);
        run.assert_promoted(version, false);
        let notes = run.edited_notes.expect("notes sent with the edit");
        assert_eq!(notes, format!("{}\n", w.promoted_notes().trim_end()));
        assert!(
            run.calls.contains(&format!(
                "contents/official-plugins.lock.toml?ref=v{version}"
            )),
            "{}",
            run.calls
        );
    }
}

#[test]
fn a_resolved_tasty_release_without_its_marker_block_or_assets_is_refused() {
    let mut w = World::resolved();
    w.res().notes = Some(ok(format!("## Tasty v{RESOLVED}\n\n- changes\n")));
    run_good(&w).assert_check("no marker block", 3, &["Tasty tag"]);

    // The marker lines are there, but not in the last paragraph.
    let mut w = World::resolved();
    let marker = w.marker_lines();
    w.res().notes = Some(ok(format!("{}\nThanks.\n", tasty_notes(&marker))));
    run_good(&w).assert_check("marker block not last", 3, &["Tasty tag"]);

    let mut w = World::resolved();
    w.res().notes = Some(not_found());
    run_good(&w).assert_check("no notes", 3, &["notes"]);

    for asset in [LOCK_ASSET, AUDIT_ASSET] {
        let mut w = World::resolved();
        let marker = w.marker_lines();
        w.res().marker = Some(marker);
        if asset == LOCK_ASSET {
            w.res().lock = None;
        } else {
            w.res().audit = None;
        }
        run_good(&w).assert_check(asset, 3, &[asset]);
    }
}

#[test]
fn the_marker_commit_must_be_the_peeled_tasty_tag_commit() {
    for (what, line) in [
        ("other commit", OTHER_COMMIT),
        ("tag object", TASTY_TAG_OBJECT),
    ] {
        let mut w = World::resolved();
        w.set_marker_line(1, format!("Tasty commit: {line}"));
        run_good(&w).assert_check(what, 3, &["names commit", TASTY_COMMIT]);
    }
    // The annotated tag points at another commit.
    let mut w = World::resolved();
    w.res().tag_object = ok(format!("commit {OTHER_COMMIT}\n"));
    run_good(&w).assert_check("tag points elsewhere", 3, &[OTHER_COMMIT]);
    // A lightweight tag points at the commit directly.
    let mut w = World::resolved();
    w.res().tag_ref = ok(format!("commit {TASTY_COMMIT}\n"));
    run_good(&w).assert_promoted("lightweight tag", false);
}

#[test]
fn each_asset_must_have_the_sha256_of_its_marker_line_and_its_digest() {
    for (line, asset) in [(3, LOCK_ASSET), (4, AUDIT_ASSET)] {
        let mut w = World::resolved();
        let lines = w.marker_lines();
        let prefix = lines[line].split(": ").next().expect("key").to_string();
        w.set_marker_line(line, format!("{prefix}: {}", "e".repeat(64)));
        run_good(&w).assert_check(asset, 3, &[asset, "marker block"]);

        let mut w = World::resolved();
        w.res().digests.insert(asset.to_string(), "0".repeat(64));
        run_good(&w).assert_check(asset, 3, &[asset, "GitHub digest"]);
    }
}

#[test]
fn a_lock_without_one_bundled_plugin_is_refused_by_check_7() {
    // The marker block and the resolution follow the changed lock, so check 3 passes.
    let mut w = World::resolved();
    let lock = w.resolved_lock(|p| {
        p.remove(0);
    });
    w.set_lock(lock);
    run_good(&w).assert_check("one plugin left out", 7, &["exactly the plugins"]);
}

#[test]
fn a_plugin_left_out_of_both_the_lock_and_the_audit_builtins_is_refused_by_check_3() {
    // builtin.rs of the Tasty commit still names it.
    let mut w = World::resolved();
    let left_out = w.bundled()[0].0.clone();
    let lock = w.resolved_lock(|p| p.retain(|x| x.id != left_out));
    let builtins: Vec<String> = w
        .builtins()
        .into_iter()
        .filter(|id| *id != left_out)
        .collect();
    w.reseal(lock, &builtins);
    run_good(&w).assert_check("left out of lock and audit", 3, &["BUILTINS", &left_out]);
}

#[test]
fn builtin_rs_that_cannot_be_read_is_refused() {
    for reply in [not_found(), server_error()] {
        let mut w = World::resolved();
        w.res().builtin_rs = reply;
        run_good(&w).assert_check("unreadable builtin.rs", 3, &[BUILTINS_FILE]);
    }
}

#[test]
fn an_empty_bundled_set_is_refused() {
    let mut w = World::resolved();
    w.res().builtin_rs = ok("pub fn is_builtin_plugin(_: &str) -> bool {\n    false\n}\n");
    run_good(&w).assert_check("no BUILTINS", 3, &["no const BUILTINS"]);

    let mut w = World::resolved();
    w.res().builtin_rs = ok(builtin_rs(&[]));
    run_good(&w).assert_check("empty BUILTINS", 3, &["names no"]);

    // Every BUILTINS id has bundle = false in release-meta.toml.
    let mut w = World::resolved();
    for id in w.builtins() {
        w.bundle.insert(id, Some("false".into()));
    }
    let commit = w.commit().to_string();
    w.set_meta(TAG, &commit, TASTY_REV);
    run_good(&w).assert_check("nothing bundled", 7, &["no plugin of"]);
}

#[test]
fn a_lock_entry_on_one_platform_only_is_refused() {
    let mut w = World::resolved();
    let lock = w.resolved_lock(|p| p[0].artifacts.truncate(1));
    w.set_lock(lock);
    run_good(&w).assert_check("one platform", 7, &["artifacts for"]);
}

#[test]
fn a_lock_hash_unlike_the_published_digest_is_refused() {
    let mut w = World::resolved();
    let lock = w.resolved_lock(|p| p[1].artifacts[2].sha256 = "e".repeat(64));
    w.set_lock(lock);
    run_good(&w).assert_check("lock hash", 7, &["GitHub digest"]);
}

#[test]
fn below_the_resolved_release_the_lock_file_must_still_pin_every_archive() {
    // The lock file of the tag leaves out a plugin that Tasty does not bundle.
    let mut w = World::good().with_new_tasty("0.15.1");
    let commit = w.commit().to_string();
    let kept: Vec<Plugin> = w
        .archived
        .iter()
        .filter(|p| p.0 != "com.tasty.agent-stream")
        .cloned()
        .collect();
    assert!(kept.len() < w.archived.len());
    let plugins = w.lock_plugins(REPO, TAG, &kept);
    w.lock = ok(render_lock(REPO, TAG, &commit, TASTY_REV, &plugins));
    run_good(&w).assert_check(
        "lock file without agent-stream",
        7,
        &["the lock file of v0.15.1"],
    );
}

#[test]
fn builtin_rs_is_read_as_tasty_reads_its_const() {
    // An id in a comment does not count.
    let mut w = World::resolved_before_pi();
    let pi = outside_builtins(&w).0;
    let text = builtin_rs(&w.builtins()).replace(
        "= &[\n",
        &format!("= &[\n    // BuiltinSpec {{ id: \"{pi}\" }},\n"),
    );
    w.res().builtin_rs = ok(text);
    run_good(&w).assert_promoted("commented id", false);

    // Two definitions with the same ids.
    let mut w = World::resolved();
    let one = builtin_rs(&w.builtins());
    w.res().builtin_rs = ok(format!("{one}\n#[cfg(test)]\n{one}"));
    run_good(&w).assert_promoted("two equal definitions", false);

    // Two definitions with other ids.
    let mut w = World::resolved();
    let one = builtin_rs(&w.builtins());
    let mut fewer = w.builtins();
    fewer.pop();
    w.res().builtin_rs = ok(format!("{one}\n#[cfg(test)]\n{}", builtin_rs(&fewer)));
    run_good(&w).assert_check("two other definitions", 3, &["different ids"]);

    // No line that starts with "];".
    let mut w = World::resolved();
    let open = builtin_rs(&w.builtins()).replace("\n];\n", "\n]\n");
    w.res().builtin_rs = ok(open);
    run_good(&w).assert_check("open block", 3, &["no end"]);

    // A literal is an id as a whole, not up to its first space.
    let mut w = World::resolved();
    let id = w.builtins()[0].clone();
    let text = builtin_rs(&w.builtins()).replace(&format!("\"{id}\""), &format!("\"{id} extra\""));
    w.res().builtin_rs = ok(text);
    run_good(&w).assert_check("literal with a space", 3, &["BUILTINS list"]);
}

#[test]
fn release_meta_decides_which_builtins_are_bundled() {
    // A BUILTINS id that release-meta.toml does not list.
    let mut w = World::resolved();
    let ghost = "com.tasty.ghost".to_string();
    let mut builtins = w.builtins();
    builtins.push(ghost.clone());
    w.res().builtin_rs = ok(builtin_rs(&builtins));
    let lock = w.resolved_lock(|_| {});
    w.reseal(lock, &builtins);
    run_good(&w).assert_check("id not in meta", 7, &["lists no plugin", &ghost]);

    // A BUILTINS id whose bundle line is missing or not one boolean.
    for value in [
        None,
        Some("\"yes\"".to_string()),
        Some("\"true\"".to_string()),
        Some("true garbage".to_string()),
        Some("true\tgarbage".to_string()),
    ] {
        let mut w = World::resolved();
        let id = w.bundled()[0].0.clone();
        w.bundle.insert(id.clone(), value.clone());
        let commit = w.commit().to_string();
        w.set_meta(TAG, &commit, TASTY_REV);
        run_good(&w).assert_check(&format!("bundle {value:?}"), 7, &["cannot tell", &id]);
    }

    // A boolean is read without spaces around "=" and before a comment.
    for (what, from, to) in [
        ("no spaces", "bundle = true\n", "bundle=true\n"),
        ("comment", "bundle = true\n", "bundle = true # bundled\n"),
    ] {
        let mut w = World::resolved();
        let meta = String::from_utf8(w.assets["release-meta.toml"].clone()).expect("utf-8");
        assert!(meta.contains(from), "{what}");
        w.assets.insert(
            "release-meta.toml".into(),
            meta.replace(from, to).into_bytes(),
        );
        let lock = w.resolved_lock(|_| {});
        w.set_lock(lock);
        run_good(&w).assert_promoted(what, false);
    }

    // A plugin outside BUILTINS stays out even with bundle = true.
    let mut w = World::resolved_before_pi();
    let pi = outside_builtins(&w);
    w.bundle.insert(pi.0.clone(), Some("true".into()));
    let commit = w.commit().to_string();
    w.set_meta(TAG, &commit, TASTY_REV);
    run_good(&w).assert_promoted("outside BUILTINS with bundle = true", false);

    // So a lock that pins it too is not the bundled set: no subset passes.
    let mut w = World::resolved_before_pi();
    let pi = outside_builtins(&w);
    let extra = w.lock_plugins(REPO, TAG, &[pi]);
    let lock = w.resolved_lock(|p| p.extend(extra));
    w.set_lock(lock);
    run_good(&w).assert_check("extra plugin in the lock", 7, &["exactly the plugins"]);
}

#[test]
fn the_lock_asset_must_name_this_release() {
    for what in [
        "other repository",
        "other tag",
        "other commit",
        "tag object",
    ] {
        let mut w = World::resolved();
        let commit = w.commit().to_string();
        let plugins = w.lock_plugins(REPO, TAG, &w.bundled());
        let (repo, tag, commit) = match what {
            "other repository" => ("someone/tasty-official-plugins", TAG, commit.as_str()),
            "other tag" => (REPO, "v1.2.2", commit.as_str()),
            "other commit" => (REPO, TAG, OTHER_COMMIT),
            _ => (REPO, TAG, TAG_OBJECT),
        };
        w.set_lock(render_lock(repo, tag, commit, TASTY_REV, &plugins));
        run_good(&w).assert_check(what, 3, &["the lock asset"]);
    }
}

#[test]
fn each_lock_entry_needs_one_artifact_per_platform_with_its_own_file() {
    // One platform twice.
    let mut w = World::resolved();
    let lock = w.resolved_lock(|p| {
        let again = p[0].artifacts[0].clone();
        p[0].artifacts.push(again);
    });
    w.set_lock(lock);
    run_good(&w).assert_check("platform twice", 7, &["artifacts for"]);

    // A platform that is not a release platform in place of one.
    let mut w = World::resolved();
    let lock = w.resolved_lock(|p| p[0].artifacts[4].platform = "freebsd-x64".into());
    w.set_lock(lock);
    run_good(&w).assert_check("unknown platform", 7, &["linux-arm64 artifact"]);

    // The file, URL, and hash of another platform.
    let mut w = World::resolved();
    let lock = w.resolved_lock(|p| {
        let other = p[0].artifacts[1].clone();
        let a = &mut p[0].artifacts[0];
        a.file = other.file;
        a.url = other.url;
        a.sha256 = other.sha256;
    });
    w.set_lock(lock);
    run_good(&w).assert_check("file of another platform", 7, &["windows-x64"]);
}

#[test]
fn the_audit_bundle_must_agree_with_the_marker_and_builtin_rs() {
    // The marker block names another Tasty tag.
    let mut w = World::resolved();
    w.set_marker_line(0, "Tasty tag: v0.15.3".into());
    run_good(&w).assert_check("other Tasty tag", 3, &["v0.15.3"]);

    // No resolution member at the root, and the member twice.
    let mut w = World::resolved();
    let good = resolution_text(&w.lock_sha(), &w.builtins());
    w.set_audit(&[("audit/resolution.txt", good.as_str())]);
    run_good(&w).assert_check("no member", 3, &["0 resolution.txt members"]);
    let mut w = World::resolved();
    w.set_audit(&[(AUDIT_MEMBER, good.as_str()), (AUDIT_MEMBER, good.as_str())]);
    run_good(&w).assert_check("member twice", 3, &["2 resolution.txt members"]);

    // Not a gzip.
    let mut w = World::resolved();
    w.res().audit = Some(b"not a gzip stream\n".to_vec());
    run_good(&w).assert_check("broken gzip", 3, &["not a readable tar.gz"]);

    // Only the lock sha256 of the resolution differs; the marker names the changed bundle.
    let mut w = World::resolved();
    let text = resolution_text(&"e".repeat(64), &w.builtins());
    w.set_audit(&[(AUDIT_MEMBER, text.as_str())]);
    run_good(&w).assert_check("resolution lock sha256", 3, &["lock sha256"]);

    for extra in ["lock_sha256\t", "builtin\tcom.tasty.extra\tgarbage"] {
        let mut w = World::resolved();
        let good = resolution_text(&w.lock_sha(), &w.builtins());
        let text = format!("{good}{extra}\n");
        w.set_audit(&[(AUDIT_MEMBER, text.as_str())]);
        run_good(&w).assert_check("invalid audit row", 3, &["malformed"]);
    }

    // Only the BUILTINS list of the resolution differs; the lock is the good one.
    let mut w = World::resolved();
    let mut fewer = w.builtins();
    fewer.remove(0);
    let text = resolution_text(&w.lock_sha(), &fewer);
    w.set_audit(&[(AUDIT_MEMBER, text.as_str())]);
    run_good(&w).assert_check("resolution BUILTINS", 3, &["BUILTINS list"]);
}

/// A change of the plugin tables of the good lock asset.
type LockEdit = Box<dyn Fn(&mut Vec<LockPlugin>)>;

#[test]
fn the_lock_values_must_be_those_of_the_published_archives() {
    let cases: Vec<(&str, &str, LockEdit)> = vec![
        (
            "other version",
            "pins",
            Box::new(|p| p[0].version = "9.9.9".into()),
        ),
        (
            "bundle false",
            "bundle 'false'",
            Box::new(|p| p[0].bundle = "false".into()),
        ),
        (
            "bundle as a string",
            "bundle as a string",
            Box::new(|p| p[0].bundle = "\"true\"".into()),
        ),
        (
            "bundle with more than one value",
            "not one value",
            Box::new(|p| p[0].bundle = "true garbage".into()),
        ),
        (
            "url of another tag",
            "downloads",
            Box::new(|p| p[0].artifacts[0].url = p[0].artifacts[0].url.replace(TAG, "v1.2.2")),
        ),
        (
            "url of another repository",
            "downloads",
            Box::new(|p| {
                p[0].artifacts[0].url = p[0].artifacts[0].url.replace(REPO, "someone/plugins")
            }),
        ),
        (
            "plugin table twice",
            "more than one plugin table",
            Box::new(|p| {
                let again = p[0].clone();
                p.push(again);
            }),
        ),
    ];
    for (what, word, edit) in cases {
        let mut w = World::resolved();
        let lock = w.resolved_lock(|p| edit(p));
        w.set_lock(lock);
        run_good(&w).assert_check(what, 7, &[word]);
    }

    // A key twice in one table, a string value without quotes, and an artifact before the
    // first plugin. Each tree has its own commit, so each lock is made from the world it is
    // published in.
    type TextEdit = fn(&str, &str) -> String;
    let cases: [(&str, &str, TextEdit); 4] = [
        ("id twice", "twice", |good, id| {
            let line = format!("id = \"{id}\"\n");
            good.replacen(&line, &format!("{line}{line}"), 1)
        }),
        (
            "version without quotes",
            "without double quotes",
            |good, id| {
                let at = good
                    .find(&format!("id = \"{id}\"\nversion = \""))
                    .expect("id");
                let line = &good[at..];
                let start = at + line.find("version = \"").expect("version");
                let end = start + good[start..].find('\n').expect("line end");
                let bare = good[start..end].replace('"', "");
                format!("{}{bare}{}", &good[..start], &good[end..])
            },
        ),
        ("platform twice", "twice", |good, _| {
            let line = "  platform = \"windows-x64\"\n";
            good.replacen(line, &format!("{line}{line}"), 1)
        }),
        (
            "artifact without a plugin",
            "before the first plugin",
            |good, _| {
                good.replacen(
                    "\n[[plugin]]\n",
                    "\n[[plugin.artifact]]\nplatform = \"linux-x64\"\n\n[[plugin]]\n",
                    1,
                )
            },
        ),
    ];
    for (what, word, edit) in cases {
        let mut w = World::resolved();
        let good = w.resolved_lock(|_| {});
        let id = w.bundled()[0].0.clone();
        let lock = edit(&good, &id);
        assert_ne!(lock, good, "{what}");
        w.set_lock(lock);
        run_good(&w).assert_check(what, 7, &[word]);
    }

    // The lock asset was made from another tasty rev.
    let mut w = World::resolved();
    let commit = w.commit().to_string();
    let plugins = w.lock_plugins(REPO, TAG, &w.bundled());
    w.set_lock(render_lock(REPO, TAG, &commit, OTHER_REV, &plugins));
    run_good(&w).assert_check("lock tasty_rev", 7, &["tasty_rev"]);
}
