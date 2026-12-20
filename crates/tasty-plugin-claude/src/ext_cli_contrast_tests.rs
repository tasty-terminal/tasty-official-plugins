//! Opt-in contrast of what this plugin hands to Claude Code against the installed CLI.
//!
//! Each `#[ignore]` test reads a list or an assembled command from the product code and
//! compares it with what the `claude` on PATH accepts. The tests keep no copy of the product
//! lists. Run them with
//! `TASTY_CLAUDE_CONTRAST=1 cargo test -p tasty-plugin-claude --locked -- --ignored --nocapture ext_cli_contrast`.
//!
//! No run reaches a model. Every run ends at `--version`, at `--help` or at an argument error,
//! under a private home in one temporary directory, without credentials and behind a proxy
//! that refuses connections. The hook payload keys and the notification types are not in the
//! help, so those tests read the bytes of the installed executable instead of running it.
//!
//! An executable that carries bytecode without its JavaScript source (seen in claude 2.1.339
//! and 2.1.340 but not in 2.1.334, see [`build_of`]) holds neither list. For such a build the hook input keys are read
//! from `sdk.d.ts` of the `@anthropic-ai/claude-agent-sdk` release whose `claudeCodeVersion`
//! is the installed version, and the notification types from the matcher table of the public
//! hooks reference, which names no version and lists only part of the types. Both are fetched
//! with `curl` into the temporary directory of the run.
//!
//! A failure message starts with `method failure` when a control did not hold, which means the
//! way of reading the installed CLI no longer works. It starts with `branch check` when the
//! product did not assemble the command a sample was meant to produce. It starts with
//! `list difference` when both held and the plugin and the installed CLI disagree.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::i18n::Translator;

use crate::first_prompt::HookState;
use crate::handlers::VALID_PERMISSION_MODES;
use crate::hook::{
    NOTIFICATION_EFFECTS, NOTIFICATION_TYPE_KEY, RESTORE_COMMAND_META_KEY,
    STOP_BACKGROUND_TASKS_KEY,
};
use crate::session_options::SessionOptions;

const GATE: &str = "TASTY_CLAUDE_CONTRAST";
/// The installed version every contrast last passed on. A different installed version is
/// reported, not failed: the lists may still be the same.
const CHECKED_VERSION: &str = "2.1.340";
const BOGUS_FLAG: &str = "--bogus-flag-xyz";
const BOGUS_LITERAL: &str = "\"bogus_notification_xyz\"";
const EFFORT_WARNING: &str = "Unknown --effort value";
const RUN_LIMIT: Duration = Duration::from_secs(20);
/// Present in an executable that carries the JavaScript source of the hook input schemas.
const SOURCE_MARK: &str = "hook_event_name:";
/// The header of a Bun bytecode module.
const BYTECODE_MARK: &str = "// @bun @bytecode";
const SDK_PACKUMENT: &str = "https://registry.npmjs.org/@anthropic-ai/claude-agent-sdk";
const HOOKS_REFERENCE: &str = "https://code.claude.com/docs/en/hooks.md";
const FETCH_LIMIT_SECS: &str = "120";
const SESSION: &str = "11111111-2222-4333-8444-555555555555";
const SURFACE: u32 = 5;

fn method_failure(what: impl std::fmt::Display) -> ! {
    panic!("method failure: {what}")
}

fn control(holds: bool, what: impl FnOnce() -> String) {
    if !holds {
        method_failure(what());
    }
}

fn branch_check(holds: bool, what: impl FnOnce() -> String) {
    assert!(holds, "branch check: {}", what());
}

fn list_difference(row: &str, differences: &[String]) {
    assert!(
        differences.is_empty(),
        "list difference ({row}):\n  {}",
        differences.join("\n  ")
    );
}

fn sv(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn with(args: &[String], more: &[&str]) -> Vec<String> {
    args.iter().cloned().chain(sv(more)).collect()
}

fn tr() -> Translator {
    Translator::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("lang"), "en")
}

struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Ran {
    fn describe(&self) -> String {
        let head = |text: &str| text.chars().take(400).collect::<String>();
        format!(
            "rc={:?} stdout={:?} stderr={:?}",
            self.code,
            head(&self.stdout),
            head(&self.stderr)
        )
    }
}

/// The installed claude, run under a private home that is removed when this value drops.
struct Cli {
    root: tempfile::TempDir,
    installed: String,
    runs: std::cell::Cell<usize>,
}

impl Cli {
    fn open() -> Self {
        assert_eq!(
            std::env::var(GATE).as_deref(),
            Ok("1"),
            "set {GATE}=1 to run the contrast tests"
        );
        let root = tempfile::tempdir().expect("temporary directory");
        for (_, dir) in crate::settings_check::isolated_envs(root.path()) {
            std::fs::create_dir_all(dir).expect("isolated directory");
        }
        std::fs::create_dir_all(root.path().join("work")).expect("working directory");
        let mut cli = Self {
            root,
            installed: String::new(),
            runs: std::cell::Cell::new(0),
        };
        let ran = cli.run(&["--version"]);
        let Some(installed) = version_of(&ran.stdout) else {
            method_failure(format!(
                "no version in `claude --version`: {}",
                ran.describe()
            ));
        };
        println!("claude contrast: installed={installed} checked={CHECKED_VERSION}");
        cli.installed = installed;
        cli
    }

    fn path(&self) -> &Path {
        self.root.path()
    }

    /// A readable settings file, so that an assembled `--settings` passes the installed check.
    fn settings_file(&self) -> String {
        let path = self.path().join("profile.json");
        std::fs::write(&path, "{}").expect("settings file");
        path.to_string_lossy().into_owned()
    }

    fn run<S: AsRef<str>>(&self, args: &[S]) -> Ran {
        let n = self.runs.get();
        self.runs.set(n + 1);
        let out_path = self.path().join(format!("stdout-{n}"));
        let err_path = self.path().join(format!("stderr-{n}"));
        let shown: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
        let mut cmd = Command::new("claude");
        cmd.args(&shown)
            .current_dir(self.path().join("work"))
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&out_path).expect("stdout file"))
            .stderr(std::fs::File::create(&err_path).expect("stderr file"));
        for key in crate::settings_check::HOST_ENV {
            cmd.env_remove(key);
        }
        for key in ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "CODEX_THREAD_ID"] {
            cmd.env_remove(key);
        }
        for (key, dir) in crate::settings_check::isolated_envs(self.path()) {
            cmd.env(key, dir);
        }
        for key in ["HTTPS_PROXY", "HTTP_PROXY"] {
            cmd.env(key, "http://127.0.0.1:9");
        }
        cmd.env("NO_PROXY", "127.0.0.1,localhost");
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => method_failure(format!("cannot start claude {shown:?}: {e}")),
        };
        let deadline = Instant::now() + RUN_LIMIT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    method_failure(format!("claude {shown:?} did not end within {RUN_LIMIT:?}"));
                }
                Err(e) => method_failure(format!("waiting for claude {shown:?}: {e}")),
            }
        };
        let read = |path: &PathBuf| {
            String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned()
        };
        Ran {
            code: status.code(),
            stdout: read(&out_path),
            stderr: read(&err_path),
        }
    }

    /// The Options section of `claude --help`, with the controls that show it was read.
    fn options(&self) -> Vec<HelpOption> {
        let options = help_options(&self.run(&["--help"]).stdout);
        let names = option_names(&options);
        control(
            names.contains("--help") && !names.contains(BOGUS_FLAG),
            || format!("the Options section was not read: {names:?}"),
        );
        let refused = self.run(&[BOGUS_FLAG]);
        control(
            refused.code != Some(0) && refused.stderr.contains("unknown option"),
            || format!("a bogus option is not refused: {}", refused.describe()),
        );
        println!("claude contrast: options={}", options.len());
        options
    }

    /// Call at the end of a test that passed.
    fn finish(self) {
        if self.installed != CHECKED_VERSION {
            println!(
                "claude contrast: the checked version needs an update: this contrast passed on {} and CHECKED_VERSION is {CHECKED_VERSION}",
                self.installed
            );
        }
    }
}

fn version_of(text: &str) -> Option<String> {
    text.split_whitespace()
        .find(|token| token.starts_with(|c: char| c.is_ascii_digit()) && token.contains('.'))
        .map(str::to_owned)
}

/// What follows an option name in the help.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Flag,
    One,
    Optional,
    Many,
}

#[derive(Debug, PartialEq, Eq)]
struct HelpOption {
    names: Vec<String>,
    slot: Slot,
    /// The entry line and its continuation lines, joined with spaces.
    text: String,
}

/// The entries of the `Options:` section of a commander help, up to `Commands:`. An entry
/// starts with `-` at an indent of exactly two; deeper lines continue the entry above them.
fn help_options(help: &str) -> Vec<HelpOption> {
    let mut entries: Vec<String> = Vec::new();
    let lines = help
        .lines()
        .skip_while(|line| line.trim_end() != "Options:")
        .skip(1)
        .take_while(|line| line.trim_end() != "Commands:");
    for line in lines {
        if line.starts_with("  -") {
            entries.push(line.trim().to_owned());
        } else if let Some(text) = entries.last_mut() {
            text.push(' ');
            text.push_str(line.trim());
        }
    }
    entries
        .into_iter()
        .map(|text| {
            let mut tokens = text.split_whitespace().peekable();
            let mut names = Vec::new();
            while let Some(token) = tokens.next_if(|token| token.starts_with('-')) {
                names.push(token.trim_end_matches(',').to_owned());
            }
            let slot = match tokens.peek() {
                Some(token) if token.starts_with('<') && token.contains("...") => Slot::Many,
                Some(token) if token.starts_with('<') => Slot::One,
                Some(token) if token.starts_with('[') => Slot::Optional,
                _ => Slot::Flag,
            };
            HelpOption { names, slot, text }
        })
        .collect()
}

fn option_names(options: &[HelpOption]) -> BTreeSet<String> {
    options
        .iter()
        .flat_map(|option| option.names.iter().cloned())
        .collect()
}

fn option<'a>(options: &'a [HelpOption], name: &str) -> Option<&'a HelpOption> {
    options
        .iter()
        .find(|option| option.names.iter().any(|n| n == name))
}

/// The first parenthesised list of a help entry, such as the effort levels.
fn listed_in_parentheses(text: &str) -> Option<BTreeSet<String>> {
    let (_, rest) = text.split_once('(')?;
    let (list, _) = rest.split_once(')')?;
    Some(list.split(',').map(|v| v.trim().to_owned()).collect())
}

/// The choices of the commander error for an invalid `--permission-mode` argument.
fn allowed_choices(stderr: &str) -> Option<BTreeSet<String>> {
    let line = stderr
        .lines()
        .find(|line| line.starts_with("error: option '--permission-mode"))?;
    let (_, list) = line.split_once("Allowed choices are ")?;
    Some(
        list.trim_end_matches('.')
            .split(',')
            .map(|v| v.trim().to_owned())
            .collect(),
    )
}

fn set_differences(plugin: &BTreeSet<String>, installed: &BTreeSet<String>) -> Vec<String> {
    let mut out: Vec<String> = plugin
        .difference(installed)
        .map(|v| format!("only in the plugin: {v}"))
        .collect();
    out.extend(
        installed
            .difference(plugin)
            .map(|v| format!("only in the installed CLI: {v}")),
    );
    out
}

fn owned_set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// What the installed list lacks or adds, once the values the plugin keeps on purpose are
/// set aside. Those values must be in the plugin list and absent from the installed one.
fn differences_with_exceptions(
    plugin: &BTreeSet<String>,
    installed: &BTreeSet<String>,
    exceptions: &[&str],
) -> Vec<String> {
    let mut out = Vec::new();
    for value in exceptions {
        if !plugin.contains(*value) {
            out.push(format!("the exception {value} is not in the plugin list"));
        }
        if installed.contains(*value) {
            out.push(format!(
                "the exception {value} is now in the installed list"
            ));
        }
    }
    let without = |set: &BTreeSet<String>| -> BTreeSet<String> {
        set.iter()
            .filter(|value| !exceptions.contains(&value.as_str()))
            .cloned()
            .collect()
    };
    out.extend(set_differences(&without(plugin), &without(installed)));
    out
}

/// Splits a POSIX shell command line into words: quotes group, a backslash escapes.
fn shell_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut open = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('"'), '\\') => word.extend(chars.next()),
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                open = true;
            }
            (None, '\\') => {
                word.extend(chars.next());
                open = true;
            }
            (None, c) if c.is_whitespace() => {
                if open {
                    words.push(std::mem::take(&mut word));
                    open = false;
                }
            }
            (None, c) => {
                word.push(c);
                open = true;
            }
        }
    }
    if open {
        words.push(word);
    }
    words
}

/// One assembled command: the words after `claude` and before the `--` separator.
#[derive(Debug)]
struct Branch {
    name: &'static str,
    words: Vec<String>,
    separator: bool,
}

impl Branch {
    fn from_line(name: &'static str, line: &str) -> Self {
        let all = shell_words(line);
        let Some(at) = all.iter().position(|word| word == "claude") else {
            panic!("branch check: {name}: no claude word in {line:?}");
        };
        let rest = &all[at + 1..];
        Self {
            name,
            words: rest.iter().take_while(|w| *w != "--").cloned().collect(),
            separator: rest.iter().any(|w| w == "--"),
        }
    }

    fn has(&self, option: &str) -> bool {
        self.words.iter().any(|word| word == option)
    }

    /// Each option with whether a value word follows it.
    fn options(&self) -> Vec<(&str, bool)> {
        self.words
            .iter()
            .enumerate()
            .filter(|(_, word)| word.starts_with('-'))
            .map(|(at, word)| {
                let valued = self
                    .words
                    .get(at + 1)
                    .is_some_and(|next| !next.starts_with('-'));
                (word.as_str(), valued)
            })
            .collect()
    }
}

/// Remembers surface metadata and what was typed into the terminal.
#[derive(Default)]
struct RecordingHost {
    meta: RefCell<HashMap<(u64, String), String>>,
    sets: RefCell<Vec<(String, String)>>,
    sent: RefCell<Vec<String>>,
}

impl HostCall for RecordingHost {
    fn call(&self, method: &str, p: Value) -> Result<Value, tasty_plugin_sdk::PluginError> {
        let key = || {
            (
                p["surface_id"].as_u64().unwrap_or(0),
                p["key"].as_str().unwrap_or_default().to_owned(),
            )
        };
        Ok(match method {
            "surface.meta.get" => json!({ "value": self.meta.borrow().get(&key()) }),
            "surface.meta.set" => {
                let value = p["value"].as_str().unwrap_or_default().to_owned();
                self.sets.borrow_mut().push((key().1, value.clone()));
                self.meta.borrow_mut().insert(key(), value);
                json!({})
            }
            "surface.meta.unset" => {
                self.meta.borrow_mut().remove(&key());
                json!({})
            }
            "surface.send" => {
                let text = p["text"].as_str().unwrap_or_default().to_owned();
                self.sent.borrow_mut().push(text);
                json!({})
            }
            _ => json!({}),
        })
    }
}

fn session_options() -> SessionOptions {
    let params = json!({
        "model": "opus",
        "effort": crate::session_options::efforts()[0],
        "context_window": 1000000,
        "auto_compact_tokens": 100000,
    });
    match SessionOptions::parse(&params, &tr()) {
        Ok(options) => options,
        Err(e) => method_failure(format!("session options rejected the sample: {e:?}")),
    }
}

/// The command a spawn types, through the handler that sends it.
fn spawn_branch(name: &'static str, prompt: Option<&str>, profile: &str) -> Branch {
    // A prompt is passed through a file. It goes to a folder this call owns.
    let _prompts = crate::prompt_files::test_dir::scoped();
    let host = RecordingHost::default();
    let started = crate::handlers::start_claude_with_options(
        &host,
        SURFACE,
        prompt,
        Some(profile),
        Some(VALID_PERMISSION_MODES[0]),
        &session_options(),
        crate::account_run::resolve::Launcher::Direct,
        &tr(),
    );
    branch_check(started.is_ok(), || format!("{name}: {started:?}"));
    let sent = host.sent.borrow();
    branch_check(sent.len() == 1, || format!("{name}: sent {sent:?}"));
    Branch::from_line(name, &sent[0])
}

/// The restore command the hook handler records for a SessionStart of a session that has a
/// stored profile and stored session options.
fn restore_branch(name: &'static str, source: &str, profile: &str) -> Branch {
    let dir = tempfile::tempdir().expect("data directory");
    let data_dir = Some(dir.path());
    crate::session_options::store(data_dir, SESSION, &session_options());
    crate::profile_attach::store(
        data_dir,
        SESSION,
        &crate::profile_attach::AttachRecord::Path(profile.to_owned()),
    );
    let host = RecordingHost::default();
    let reply = crate::hook::handle_claude_hook(
        &Mutex::new(crate::state::ClaudeState::default()),
        &Arc::new(Mutex::new(crate::error_scan::ErrorScanner::new())),
        &Mutex::new(Default::default()),
        &Mutex::new(crate::stop_pairing::StopPairing::default()),
        &crate::codex_return::Returns::new(data_dir),
        &host,
        &json!({
            "event": "session-start",
            "surface": SURFACE,
            "session": SESSION,
            "source": source,
        }),
        data_dir,
        &tr(),
    );
    branch_check(reply.is_ok(), || format!("{name}: {reply:?}"));
    let sets = host.sets.borrow();
    branch_check(!sets.is_empty(), || {
        format!("{name}: the handler set no surface metadata")
    });
    let restore = sets
        .iter()
        .rev()
        .find(|(key, _)| key == RESTORE_COMMAND_META_KEY);
    let Some((_, line)) = restore else {
        panic!("branch check: {name}: no restore command among {sets:?}");
    };
    Branch::from_line(name, line)
}

/// Every command the plugin assembles, one per branch, with the checks that each sample took
/// the branch it names.
fn branches(profile: &str) -> Vec<Branch> {
    let mode = Some(VALID_PERMISSION_MODES[0]);
    let launch = |name, task: Option<&str>| {
        let command =
            crate::handlers::build_launch_command(task, Some(profile), mode, SESSION, || {
                HookState::Installed
            });
        Branch::from_line(name, &command.text)
    };
    let reboot =
        crate::reboot::resume_with_options(SESSION, Some(profile), mode, &session_options());
    let all = vec![
        launch("launch, no task", None),
        launch("launch, task as an argument", Some("fix the bug")),
        launch("launch, task after SessionStart", Some("fix")),
        spawn_branch("spawn, prompt as an argument", Some("fix the bug"), profile),
        spawn_branch("spawn, no prompt in the command", None, profile),
        Branch::from_line("reboot", &reboot),
        restore_branch("restore, startup", "startup", profile),
        restore_branch("restore, compaction", "compact", profile),
    ];
    let expect = |at: usize, option: &str, present: bool| {
        let branch: &Branch = &all[at];
        branch_check(branch.has(option) == present, || {
            format!(
                "{}: {option} present={} in {:?}",
                branch.name, !present, branch.words
            )
        });
    };
    expect(0, "--session-id", false);
    expect(1, "--session-id", false);
    expect(2, "--session-id", true);
    for (at, separator) in [(0, false), (1, true), (2, false), (3, true), (4, false)] {
        branch_check(all[at].separator == separator, || {
            format!("{}: separator={}", all[at].name, all[at].separator)
        });
    }
    for at in [3, 4] {
        for option in ["--session-id", "--model", "--effort", "--autocompact"] {
            expect(at, option, true);
        }
    }
    expect(5, "-r", true);
    for at in [6, 7] {
        for option in ["-r", "--settings", "--model", "--effort", "--autocompact"] {
            expect(at, option, true);
        }
    }
    all
}

/// The bytes of the `claude` executable on PATH, as text. Invalid sequences are replaced; the
/// JavaScript the executable carries is valid UTF-8 and is kept as it is.
fn executable_text() -> String {
    let found = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .map(|dir| dir.join("claude"))
        .find(|path| path.is_file());
    let Some(path) = found else {
        method_failure("no claude on PATH");
    };
    let bytes = std::fs::canonicalize(&path).and_then(std::fs::read);
    match bytes {
        Ok(bytes) => {
            println!("claude contrast: executable bytes={}", bytes.len());
            String::from_utf8_lossy(&bytes).into_owned()
        }
        Err(e) => method_failure(format!("cannot read {}: {e}", path.display())),
    }
}

/// How the installed executable carries its JavaScript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Build {
    /// The source text is in the executable.
    Source,
    /// Only bytecode modules are, so the lists cannot be read from the bytes.
    Bytecode,
}

fn build_of(text: &str) -> Build {
    let build = if text.contains(SOURCE_MARK) {
        Build::Source
    } else if text.contains(BYTECODE_MARK) {
        Build::Bytecode
    } else {
        method_failure(format!(
            "the executable holds neither {SOURCE_MARK:?} nor {BYTECODE_MARK:?}"
        ));
    };
    println!("claude contrast: build={build:?}");
    build
}

/// Downloads `url` to `to` with curl, outside the private home of the CLI runs.
fn fetch(url: &str, to: &Path) {
    let ran = Command::new("curl")
        .args(["-fsSL", "--max-time", FETCH_LIMIT_SECS, "-o"])
        .arg(to)
        .arg(url)
        .stdin(Stdio::null())
        .output();
    match ran {
        Ok(out) if out.status.success() => {}
        Ok(out) => method_failure(format!(
            "cannot fetch {url}: {} {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )),
        Err(e) => method_failure(format!("cannot start curl for {url}: {e}")),
    }
}

fn read_text(path: &Path) -> String {
    match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => method_failure(format!("cannot read {}: {e}", path.display())),
    }
}

/// The SDK releases whose `claudeCodeVersion` is `installed`, from the registry document.
fn sdk_releases_of(packument: &Value, installed: &str) -> Vec<(String, String)> {
    let Some(versions) = packument["versions"].as_object() else {
        return Vec::new();
    };
    versions
        .iter()
        .filter(|(_, meta)| meta["claudeCodeVersion"].as_str() == Some(installed))
        .filter_map(|(version, meta)| {
            let tarball = meta["dist"]["tarball"].as_str()?;
            Some((version.clone(), tarball.to_owned()))
        })
        .collect()
}

/// `sdk.d.ts` of the SDK release made with the installed claude, kept in the run directory.
fn sdk_types(cli: &Cli) -> String {
    let dir = cli.path().join("sdk");
    std::fs::create_dir_all(&dir).expect("sdk directory");
    let packument_path = dir.join("packument.json");
    fetch(SDK_PACKUMENT, &packument_path);
    let packument: Value = match serde_json::from_str(&read_text(&packument_path)) {
        Ok(value) => value,
        Err(e) => method_failure(format!("the SDK registry document is not JSON: {e}")),
    };
    let releases = sdk_releases_of(&packument, &cli.installed);
    let [(version, tarball)] = releases.as_slice() else {
        method_failure(format!(
            "{} SDK releases with claudeCodeVersion {}, not one: {releases:?}",
            releases.len(),
            cli.installed
        ));
    };
    let archive = dir.join("sdk.tgz");
    fetch(tarball, &archive);
    let untar = Command::new("tar")
        .arg("-xzf")
        .arg(&archive)
        .arg("-C")
        .arg(&dir)
        .args(["package/package.json", "package/sdk.d.ts"])
        .stdin(Stdio::null())
        .output();
    match untar {
        Ok(out) if out.status.success() => {}
        Ok(out) => method_failure(format!(
            "cannot unpack {tarball}: {} {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )),
        Err(e) => method_failure(format!("cannot start tar: {e}")),
    }
    let meta: Value =
        serde_json::from_str(&read_text(&dir.join("package/package.json"))).unwrap_or(Value::Null);
    let made_with = meta["claudeCodeVersion"].as_str().unwrap_or_default();
    control(made_with == cli.installed, || {
        format!(
            "the SDK package {version} names claudeCodeVersion {made_with:?}, not {}",
            cli.installed
        )
    });
    let types = read_text(&dir.join("package/sdk.d.ts"));
    println!(
        "claude contrast: hook input source=claude-agent-sdk {version} sdk.d.ts length={}",
        types.len()
    );
    types
}

/// The lines of `sdk.d.ts` with every comment line made empty: a line that starts with `//`
/// or `*`, and every line from one that starts with `/*` to the one that holds `*/`.
fn sdk_code_lines(types: &str) -> Vec<&str> {
    let mut in_block = false;
    types
        .lines()
        .map(|line| {
            let code = line.trim_start();
            let comment = if in_block {
                in_block = !code.contains("*/");
                true
            } else if let Some(rest) = code.strip_prefix("/*") {
                in_block = !rest.contains("*/");
                true
            } else {
                code.starts_with("//") || code.starts_with('*')
            };
            if comment { "" } else { line }
        })
        .collect()
}

/// The top-level property names of each type literal in `sdk.d.ts` that declares
/// `hook_event_name: '<event>';`. A property line is indented by four spaces; comment lines
/// are skipped.
fn sdk_hook_keys(types: &str, event: &str) -> Vec<BTreeSet<String>> {
    let mark = format!("    hook_event_name: '{event}';");
    let lines = sdk_code_lines(types);
    lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.trim_end() == mark)
        .map(|(at, _)| {
            let start = lines[..at]
                .iter()
                .rposition(|line| line.trim_end().ends_with('{') && !line.starts_with(' '))
                .map_or(at, |open| open + 1);
            let end = lines[at..]
                .iter()
                .position(|line| line.starts_with('}'))
                .map_or(lines.len(), |close| at + close);
            lines[start..end]
                .iter()
                .filter_map(|line| {
                    let name = line.strip_prefix("    ")?;
                    if name.starts_with(' ') {
                        return None;
                    }
                    let (name, _) = name.split_once(':')?;
                    let name = name.strip_suffix('?').unwrap_or(name);
                    name.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                        .then(|| name.to_owned())
                })
                .collect()
        })
        .collect()
}

/// The key sets of an event's SDK type that hold its anchor key, with the controls that show
/// the type was read.
fn anchored_key_sets(types: &str, event: &str, anchor: &str) -> Vec<BTreeSet<String>> {
    let sets: Vec<BTreeSet<String>> = sdk_hook_keys(types, event)
        .into_iter()
        .filter(|keys| keys.contains(anchor))
        .collect();
    control(!sets.is_empty(), || {
        format!("no {event} hook input type with {anchor} in sdk.d.ts")
    });
    for absent in ["waiting_on_background_work", "bogus_key_xyz"] {
        control(!sets.iter().any(|keys| keys.contains(absent)), || {
            format!("the {event} hook input type holds {absent}")
        });
    }
    println!(
        "claude contrast: {event} hook input types={} {sets:?}",
        sets.len()
    );
    sets
}

/// The values of each `Notification` row of the matcher table of the hooks reference: the
/// third cell of a row whose second cell is `notification type`, a list of names in
/// backticks separated by `, `. A value outside backticks is a method failure.
fn reference_notification_rows(markdown: &str) -> Vec<BTreeSet<String>> {
    markdown
        .lines()
        .filter_map(|line| {
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            match cells.as_slice() {
                ["", "`Notification`", "notification type", values, ""] => Some(*values),
                _ => None,
            }
        })
        .map(|values| {
            values
                .split(", ")
                .map(|item| {
                    let name = item
                        .strip_prefix('`')
                        .and_then(|item| item.strip_suffix('`'))
                        .filter(|name| !name.contains('`'));
                    match name {
                        Some(name) => name.to_owned(),
                        None => method_failure(format!(
                            "the notification type row holds {item:?}, not a name in backticks: {values:?}"
                        )),
                    }
                })
                .collect()
        })
        .collect()
}

/// The notification types of the hooks reference, with the controls that show the table was
/// read.
fn reference_notification_types(cli: &Cli) -> BTreeSet<String> {
    let path = cli.path().join("hooks.md");
    fetch(HOOKS_REFERENCE, &path);
    let rows = reference_notification_rows(&read_text(&path));
    control(rows.len() == 1, || {
        format!("{} notification type rows, not one: {rows:?}", rows.len())
    });
    let types = rows.into_iter().flatten().collect::<BTreeSet<_>>();
    control(
        ["permission_prompt", "idle_prompt"]
            .iter()
            .all(|anchor| types.contains(*anchor)),
        || format!("the notification type row lacks an anchor: {types:?}"),
    );
    control(
        types.iter().all(|name| {
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        }),
        || format!("the notification type row holds a value that is not a name: {types:?}"),
    );
    control(!types.contains("bogus_notification_xyz"), || {
        "the notification type row holds the bogus name".into()
    });
    types
}

fn quoted(name: &str) -> String {
    format!("\"{name}\"")
}

/// The distinct array literals of lowercase names that hold every anchor name.
fn name_arrays(text: &str, anchors: &[&str]) -> BTreeSet<Vec<String>> {
    let Some(first) = anchors.first() else {
        return BTreeSet::new();
    };
    let inside = |b: u8| b.is_ascii_lowercase() || matches!(b, b'_' | b'"' | b',');
    let bytes = text.as_bytes();
    let mut out = BTreeSet::new();
    for (at, mark) in text.match_indices(&quoted(first)) {
        let mut start = at;
        while start > 0 && inside(bytes[start - 1]) {
            start -= 1;
        }
        let mut end = at + mark.len();
        while end < bytes.len() && inside(bytes[end]) {
            end += 1;
        }
        if start == 0 || bytes[start - 1] != b'[' || bytes.get(end) != Some(&b']') {
            continue;
        }
        let names: Option<Vec<String>> = text[start..end]
            .split(',')
            .map(|item| {
                item.strip_prefix('"')
                    .and_then(|item| item.strip_suffix('"'))
                    .filter(|name| !name.contains('"'))
                    .map(str::to_owned)
            })
            .collect();
        if let Some(names) = names
            && anchors.iter().all(|a| names.iter().any(|n| n == a))
        {
            out.insert(names);
        }
    }
    out
}

/// The schema text that follows `hook_event_name:<identifier>("<event>"),` up to the next
/// `hook_event_name:`.
fn hook_fragments<'a>(text: &'a str, event: &str) -> Vec<&'a str> {
    const NEXT: &str = "hook_event_name:";
    const LIMIT: usize = 4000;
    let mark = format!("(\"{event}\"),");
    text.match_indices(&mark)
        .filter_map(|(at, _)| {
            let head = text[..at]
                .trim_end_matches(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '$'));
            if !head.ends_with(NEXT) {
                return None;
            }
            let rest = &text[at + mark.len()..];
            let mut end = rest.find(NEXT).unwrap_or(rest.len()).min(LIMIT);
            while !rest.is_char_boundary(end) {
                end -= 1;
            }
            Some(&rest[..end])
        })
        .collect()
}

/// The fragments of an event that hold its anchor key, with the controls that show the
/// fragment was read.
fn anchored_fragments<'a>(text: &'a str, event: &str, anchor: &str) -> Vec<&'a str> {
    let fragments: Vec<&str> = hook_fragments(text, event)
        .into_iter()
        .filter(|fragment| fragment.contains(&format!("{anchor}:")))
        .collect();
    control(!fragments.is_empty(), || {
        format!("no {event} hook input fragment with {anchor}")
    });
    for absent in ["waiting_on_background_work", "bogus_key_xyz"] {
        control(!fragments.iter().any(|f| f.contains(absent)), || {
            format!("the {event} fragment holds {absent}")
        });
    }
    println!(
        "claude contrast: {event} fragments={} length={}",
        fragments.len(),
        fragments.iter().map(|f| f.len()).sum::<usize>()
    );
    fragments
}

#[test]
#[ignore = "TASTY_CLAUDE_CONTRAST=1 with claude on PATH"]
fn every_assembled_option_is_in_the_installed_help() {
    let cli = Cli::open();
    let options = cli.options();
    let branches = branches(&cli.settings_file());
    println!("claude contrast: branches={}", branches.len());
    let mut differences = Vec::new();
    for branch in &branches {
        for (name, valued) in branch.options() {
            let Some(installed) = option(&options, name) else {
                differences.push(format!("{}: only in the plugin: {name}", branch.name));
                continue;
            };
            let takes_value = installed.slot != Slot::Flag;
            if valued != takes_value {
                differences.push(format!(
                    "{}: {name} is assembled with value={valued}, the installed CLI has {:?}",
                    branch.name, installed.slot
                ));
            }
        }
    }
    list_difference("assembled options", &differences);
    cli.finish();
}

#[test]
#[ignore = "TASTY_CLAUDE_CONTRAST=1 with claude on PATH"]
fn every_assembled_command_is_accepted() {
    let cli = Cli::open();
    let missing = cli.path().join("missing.json");
    let missing = missing.to_string_lossy();
    let refused = cli.run(&["--settings", missing.as_ref(), "--help"]);
    control(refused.code != Some(0), || {
        format!("a missing settings file passes: {}", refused.describe())
    });
    let refused = cli.run(&["--permission-mode", "bogus-mode-xyz", "--help"]);
    control(refused.code != Some(0), || {
        format!("a bogus permission mode passes: {}", refused.describe())
    });
    let branches = branches(&cli.settings_file());
    println!("claude contrast: branches={}", branches.len());
    let mut differences = Vec::new();
    for branch in &branches {
        let ran = cli.run(&with(&branch.words, &["--help"]));
        if ran.code != Some(0) {
            differences.push(format!(
                "{}: {:?}: {}",
                branch.name,
                branch.words,
                ran.describe()
            ));
        }
    }
    list_difference("assembled commands", &differences);
    cli.finish();
}

#[test]
#[ignore = "TASTY_CLAUDE_CONTRAST=1 with claude on PATH"]
fn permission_modes_match_the_installed_choices() {
    let cli = Cli::open();
    let refused = cli.run(&["--permission-mode", "bogus-mode-xyz", "--help"]);
    control(refused.code != Some(0), || {
        format!("a bogus permission mode passes: {}", refused.describe())
    });
    let Some(installed) = allowed_choices(&refused.stderr) else {
        method_failure(format!("no choices in the error: {}", refused.describe()));
    };
    println!(
        "claude contrast: permission modes={} {installed:?}",
        installed.len()
    );
    let mut differences = set_differences(&owned_set(VALID_PERMISSION_MODES), &installed);
    for mode in VALID_PERMISSION_MODES {
        let ran = cli.run(&["--permission-mode", mode, "--help"]);
        if ran.code != Some(0) {
            differences.push(format!("{mode} is refused: {}", ran.describe()));
        }
    }
    list_difference("permission modes", &differences);
    cli.finish();
}

#[test]
#[ignore = "TASTY_CLAUDE_CONTRAST=1 with claude on PATH"]
fn effort_levels_are_known_to_the_installed_cli() {
    // In the plugin list on the authority of the CLI reference, absent from the help.
    const NOT_IN_THE_HELP: [&str; 1] = ["ultracode"];
    let cli = Cli::open();
    let options = cli.options();
    let listed = option(&options, "--effort").and_then(|o| listed_in_parentheses(&o.text));
    let Some(listed) = listed.filter(|listed| listed.contains("low")) else {
        method_failure("the --effort entry lists no levels");
    };
    println!("claude contrast: effort levels={} {listed:?}", listed.len());
    let warned = cli.run(&["--effort", "bogus-effort-xyz", "--help"]);
    control(warned.stderr.contains(EFFORT_WARNING), || {
        format!("a bogus effort gives no warning: {}", warned.describe())
    });
    println!(
        "claude contrast: bogus effort warning length={}",
        warned.stderr.trim_end().len()
    );

    let plugin = owned_set(crate::session_options::efforts());
    let mut differences = differences_with_exceptions(&plugin, &listed, &NOT_IN_THE_HELP);
    for effort in crate::session_options::efforts() {
        let ran = cli.run(&["--effort", effort, "--help"]);
        if ran.code != Some(0) || ran.stderr.contains(EFFORT_WARNING) {
            differences.push(format!("{effort} is not taken: {}", ran.describe()));
        }
    }
    let text = executable_text();
    control(!text.contains(BOGUS_LITERAL), || {
        "the executable holds the bogus literal".into()
    });
    for effort in NOT_IN_THE_HELP {
        let count = text.matches(&quoted(effort)).count();
        println!("claude contrast: literal {effort} count={count}");
        if count == 0 {
            differences.push(format!("{effort} is not a literal of the executable"));
        }
    }
    list_difference("effort levels", &differences);
    cli.finish();
}

#[test]
#[ignore = "TASTY_CLAUDE_CONTRAST=1 with claude on PATH"]
fn notification_types_match_the_installed_list() {
    // Matcher values of the hooks reference that the installed type list does not hold.
    const MATCHER_ONLY: [&str; 2] = ["elicitation_complete", "elicitation_response"];
    // Types of the installed list of claude 2.1.334 that the hooks reference does not list.
    const NOT_IN_THE_REFERENCE: [&str; 5] = [
        "computer_use_enter",
        "computer_use_exit",
        "model_refusal_fallback",
        "push_notification",
        "worker_permission_prompt",
    ];
    let cli = Cli::open();
    let text = executable_text();
    control(!text.contains(BOGUS_LITERAL), || {
        "the executable holds the bogus literal".into()
    });
    let plugin: BTreeSet<String> = NOTIFICATION_EFFECTS
        .iter()
        .map(|(name, _)| (*name).to_owned())
        .collect();
    if build_of(&text) == Build::Bytecode {
        // The reference leaves out the types in NOT_IN_THE_REFERENCE, so those are not compared.
        let documented = reference_notification_types(&cli);
        println!(
            "claude contrast: notification types read from the hooks reference, not from the installed executable: {} {documented:?}",
            documented.len()
        );
        println!(
            "claude contrast: plugin notification types the hooks reference does not list (not compared): {} {NOT_IN_THE_REFERENCE:?}",
            NOT_IN_THE_REFERENCE.len()
        );
        let differences = differences_with_exceptions(&plugin, &documented, &NOT_IN_THE_REFERENCE);
        list_difference("notification types, hooks reference", &differences);
        cli.finish();
        return;
    }
    let arrays = name_arrays(&text, &["permission_prompt", "idle_prompt"]);
    control(arrays.len() == 1, || {
        format!(
            "{} notification type lists, not one: {arrays:?}",
            arrays.len()
        )
    });
    let installed: BTreeSet<String> = arrays.into_iter().flatten().collect();
    println!(
        "claude contrast: notification types={} {installed:?}",
        installed.len()
    );
    let mut differences = differences_with_exceptions(&plugin, &installed, &MATCHER_ONLY);
    for name in MATCHER_ONLY {
        if !text.contains(&quoted(name)) {
            differences.push(format!("{name} is not a literal of the executable"));
        }
    }
    list_difference("notification types", &differences);
    cli.finish();
}

#[test]
#[ignore = "TASTY_CLAUDE_CONTRAST=1 with claude on PATH"]
fn the_hook_input_keys_are_in_the_installed_payload() {
    let cli = Cli::open();
    let text = executable_text();
    let types = match build_of(&text) {
        Build::Source => None,
        Build::Bytecode => Some(sdk_types(&cli)),
    };
    let mut differences = Vec::new();
    for (event, anchor, key) in [
        ("Stop", "stop_hook_active", STOP_BACKGROUND_TASKS_KEY),
        ("Notification", "message", NOTIFICATION_TYPE_KEY),
    ] {
        let declared = match &types {
            None => anchored_fragments(&text, event, anchor)
                .iter()
                .any(|f| f.contains(&format!("{key}:"))),
            Some(types) => anchored_key_sets(types, event, anchor)
                .iter()
                .any(|keys| keys.contains(key)),
        };
        if !declared {
            differences.push(format!("{event}: only in the plugin: {key}"));
        }
    }
    list_difference("hook input keys", &differences);
    cli.finish();
}

// The tests below need no installed CLI. They fix the reading rules on short excerpts of
// claude 2.1.334 output.

const HELP_EXCERPT: &str = "\
Usage: claude [options] [command] [prompt]

Arguments:
  prompt                                Your prompt

Options:
  --add-dir <directories...>            More directories Claude can access
  --allowedTools, --allowed-tools <tools...>
      Comma or space-separated list of tool names to allow (e.g. \"Bash(git *)
      Edit\")
  --effort <level>                      Effort level for the current session
                                        (low, medium, high, xhigh, max)
  -h, --help                            Display help for command
  -r, --resume [value]                  Resume a conversation by session ID or
                                        name, or pick from a list (optionally
                                        with a search term)
  --verbose                             Override the verbose setting

Commands:
  agents [options]                      Manage background agents
  --not-an-option                       A line after the Options section
";

#[test]
fn the_options_section_gives_names_and_value_slots() {
    let options = help_options(HELP_EXCERPT);
    let got: Vec<(Vec<&str>, Slot)> = options
        .iter()
        .map(|o| (o.names.iter().map(String::as_str).collect(), o.slot))
        .collect();
    assert_eq!(
        got,
        vec![
            (vec!["--add-dir"], Slot::Many),
            (vec!["--allowedTools", "--allowed-tools"], Slot::Many),
            (vec!["--effort"], Slot::One),
            (vec!["-h", "--help"], Slot::Flag),
            (vec!["-r", "--resume"], Slot::Optional),
            (vec!["--verbose"], Slot::Flag),
        ]
    );
    let effort = option(&options, "--effort").unwrap();
    assert_eq!(
        listed_in_parentheses(&effort.text),
        Some(owned_set(&["low", "medium", "high", "xhigh", "max"]))
    );
    assert!(help_options("no such section").is_empty());
    assert_eq!(
        version_of("2.1.334 (Claude Code)\n").as_deref(),
        Some("2.1.334")
    );
}

#[test]
fn choices_are_read_from_the_error_line() {
    let stderr = "error: option '--permission-mode <mode>' argument 'bogus-mode-xyz' is invalid. Allowed choices are acceptEdits, auto, plan.\n";
    assert_eq!(
        allowed_choices(stderr),
        Some(owned_set(&["acceptEdits", "auto", "plan"]))
    );
    assert_eq!(allowed_choices("error: unknown option '--x'"), None);
}

#[test]
fn exceptions_are_set_aside_only_while_they_hold() {
    let plugin = owned_set(&["low", "max", "ultracode"]);
    let installed = owned_set(&["low", "max"]);
    let none: Vec<String> = Vec::new();
    assert_eq!(
        differences_with_exceptions(&plugin, &installed, &["ultracode"]),
        none
    );
    assert_eq!(
        differences_with_exceptions(&plugin, &installed, &[]),
        sv(&["only in the plugin: ultracode"])
    );
    assert_eq!(
        differences_with_exceptions(&plugin, &plugin, &["ultracode"]),
        sv(&["the exception ultracode is now in the installed list"])
    );
    assert_eq!(
        differences_with_exceptions(&installed, &owned_set(&["low", "max", "new"]), &[]),
        sv(&["only in the installed CLI: new"])
    );
}

#[test]
fn shell_words_follow_the_quoting_the_plugin_writes() {
    assert_eq!(
        shell_words(
            "A=1 claude -r id --settings \"/tmp/a b/p.json\" --model 'x'\\''y' -- \"$(cat '/tmp/p')\"\r"
        ),
        sv(&[
            "A=1",
            "claude",
            "-r",
            "id",
            "--settings",
            "/tmp/a b/p.json",
            "--model",
            "x'y",
            "--",
            "$(cat '/tmp/p')",
        ])
    );
    let branch = Branch::from_line("sample", "A=1 claude -r id --verbose -- --task x");
    assert_eq!(branch.words, sv(&["-r", "id", "--verbose"]));
    assert!(branch.separator);
    // The commands in front of a line that reads a prompt file are not options of claude.
    let with_file = Branch::from_line(
        "prompt file",
        "touch -c -- /tmp/p 2>/dev/null || true; cat -- /tmp/p >/dev/null && A=1 claude -r id -- \"$(cat -- /tmp/p && rm -f -- /tmp/p >/dev/null)\"\r",
    );
    assert_eq!(with_file.words, sv(&["-r", "id"]));
    assert!(with_file.separator);
    assert_eq!(branch.options(), vec![("-r", true), ("--verbose", false)]);
}

#[test]
fn name_arrays_and_hook_fragments_are_cut_from_minified_text() {
    let text = "a=[\"x\",\"permission_prompt\",\"idle_prompt\"];b=[\"permission_prompt\"];\
c=[\"x\",\"permission_prompt\",\"idle_prompt\"];d=[\"permission_prompt\",\"idle_prompt\",1];\
A=q.extend({hook_event_name:x(\"Stop\"),stop_hook_active:b(),background_tasks:o()});\
B=q.extend({hook_event_name:x(\"Other\"),message:o()});C=y(\"Stop\"),z";
    let arrays = name_arrays(text, &["permission_prompt", "idle_prompt"]);
    assert_eq!(
        arrays.into_iter().collect::<Vec<_>>(),
        vec![sv(&["x", "permission_prompt", "idle_prompt"])]
    );
    assert_eq!(
        hook_fragments(text, "Stop"),
        vec!["stop_hook_active:b(),background_tasks:o()});B=q.extend({"]
    );
    assert!(hook_fragments(text, "Notification").is_empty());
}

#[test]
fn the_build_kind_follows_the_source_mark() {
    assert_eq!(
        build_of("// @bun @bytecode\nx={hook_event_name:y(\"Stop\")}"),
        Build::Source
    );
    assert_eq!(
        build_of("// @bun @bytecode\npermissionDisplaystop_hook_active"),
        Build::Bytecode
    );
}

#[test]
#[should_panic(expected = "method failure")]
fn an_executable_without_either_mark_is_a_method_failure() {
    build_of("stop_hook_active");
}

// An excerpt of sdk.d.ts of @anthropic-ai/claude-agent-sdk 0.3.340 (claudeCodeVersion 2.1.340).
const SDK_EXCERPT: &str = "\
export declare type NotificationHookInput = BaseHookInput & {
    hook_event_name: 'Notification';
    message: string;
    title?: string;
    notification_type: string;
};

export declare type StopHookInput = BaseHookInput & {
    hook_event_name: 'Stop';
    stop_hook_active: boolean;
    /**
     * Text content of the last assistant message before stopping: a summary.
     */
    last_assistant_message?: string;
    background_tasks?: BackgroundTaskSummary[];
    session_crons?: {
        id: string;
    }[];
    /*
    waiting_on_background_work?: boolean;
    */
    // bogus_key_xyz?: string;


};

export declare type SubagentStopHookInput = BaseHookInput & {
    hook_event_name: 'SubagentStop';
    stop_hook_active: boolean;
};
";

#[test]
fn hook_input_keys_are_read_from_the_sdk_types() {
    assert_eq!(
        sdk_hook_keys(SDK_EXCERPT, "Stop"),
        vec![owned_set(&[
            "hook_event_name",
            "stop_hook_active",
            "last_assistant_message",
            "background_tasks",
            "session_crons",
        ])]
    );
    assert_eq!(
        sdk_hook_keys(SDK_EXCERPT, "Notification"),
        vec![owned_set(&[
            "hook_event_name",
            "message",
            "title",
            "notification_type",
        ])]
    );
    assert!(sdk_hook_keys(SDK_EXCERPT, "Other").is_empty());
    assert_eq!(
        sdk_code_lines("a\n/* b\n    c: d;\n */\n    e: f; /* g */\n/** h */\n    i: j;"),
        vec!["a", "", "", "", "    e: f; /* g */", "", "    i: j;"]
    );
    assert_eq!(
        anchored_key_sets(SDK_EXCERPT, "Stop", "stop_hook_active").len(),
        1
    );
}

#[test]
#[should_panic(expected = "method failure: no Stop hook input type with bogus_anchor_xyz")]
fn a_missing_sdk_anchor_is_a_method_failure() {
    anchored_key_sets(SDK_EXCERPT, "Stop", "bogus_anchor_xyz");
}

#[test]
fn sdk_releases_are_chosen_by_the_claude_code_version() {
    let packument = json!({ "versions": {
        "0.3.339": { "claudeCodeVersion": "2.1.339", "dist": { "tarball": "https://r/a-0.3.339.tgz" } },
        "0.3.340": { "claudeCodeVersion": "2.1.340", "dist": { "tarball": "https://r/a-0.3.340.tgz" } },
        "0.1.0": { "dist": { "tarball": "https://r/a-0.1.0.tgz" } },
    }});
    assert_eq!(
        sdk_releases_of(&packument, "2.1.340"),
        vec![("0.3.340".to_owned(), "https://r/a-0.3.340.tgz".to_owned())]
    );
    assert!(sdk_releases_of(&packument, "2.1.341").is_empty());
    assert!(sdk_releases_of(&json!({}), "2.1.340").is_empty());
}

#[test]
fn notification_types_are_read_from_the_reference_table() {
    let markdown = "\
| `Notification` | When Claude Code sends a notification |
| Event | What the matcher filters | Example matcher values |
| :- | :- | :- |
| `SessionStart` | how the session started | `startup`, `resume` |
| `Notification` | notification type | `permission_prompt`, `idle_prompt`, `auth_success` |
| `Notification` | No | Exit code and stderr are ignored |
";
    assert_eq!(
        reference_notification_rows(markdown),
        vec![owned_set(&[
            "permission_prompt",
            "idle_prompt",
            "auth_success"
        ])]
    );
    assert!(reference_notification_rows("| `Notification` | No | x |").is_empty());
}

#[test]
#[should_panic(expected = "method failure: the notification type row holds \"agent_completed\"")]
fn a_notification_type_outside_backticks_is_a_method_failure() {
    reference_notification_rows(
        "| `Notification` | notification type | `permission_prompt`, `idle_prompt`, agent_completed |",
    );
}
