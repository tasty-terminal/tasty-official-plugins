//! Opt-in contrast of what this plugin hands to the codex CLI against the installed CLI.
//!
//! Each `#[ignore]` test reads a list or an assembled argv from the product code and compares
//! it with what the `codex` on PATH accepts. The tests keep no copy of the product lists.
//! Run them with
//! `TASTY_CODEX_CONTRAST=1 cargo test -p tasty-plugin-codex --locked -- --ignored --nocapture ext_cli_contrast`.
//!
//! No run reaches a model. Every run ends at `--version`, at `--help`, at an argument error,
//! at the missing prompt of `exec` with a null stdin, or at the schema generator. Each run gets
//! a private home under one temporary directory, no credentials, and a proxy that refuses
//! connections.
//!
//! A failure message starts with `method failure` when a control did not hold, which means the
//! way of reading the installed CLI no longer works. It starts with `branch check` when the
//! product did not assemble the argv a sample was meant to produce. It starts with
//! `list difference` when both held and the plugin and the installed CLI disagree.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::handlers::{VALID_APPROVAL_POLICIES, VALID_SANDBOX_MODES};
use crate::session::command::ResumeSettings;
use crate::session::helper::{self, Args, Opened};
use crate::session::native_args::{self, NativeArgs};

const GATE: &str = "TASTY_CODEX_CONTRAST";
/// The installed version every contrast last passed on. A different installed version is
/// reported, not failed: the lists may still be the same.
const CHECKED_VERSION: &str = "0.177.3";
const BOGUS_FLAG: &str = "--bogus-flag-xyz";
const BOGUS_VALUE: &str = "bogus-xyz";
/// `exec` prints this once the configuration loaded and only the prompt is missing.
const REACHED: &str = "No prompt provided via stdin.";
const UNKNOWN_FIELD: &str = "unknown configuration field";
const RUN_LIMIT: Duration = Duration::from_secs(20);
const SCHEMA_LIMIT: Duration = Duration::from_secs(90);
const URL: &str = "ws://127.0.0.1:9";
const THREAD: &str = "11111111-2222-4333-8444-555555555555";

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

fn argv(cmd: &Command) -> Vec<String> {
    cmd.get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

fn with(args: &[String], more: &[&str]) -> Vec<String> {
    args.iter().cloned().chain(sv(more)).collect()
}

struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Ran {
    fn both(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }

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

/// The installed codex, run under a private home that is removed when this value drops.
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
                "no version in `codex --version`: {}",
                ran.describe()
            ));
        };
        println!("codex contrast: installed={installed} checked={CHECKED_VERSION}");
        cli.installed = installed;
        cli
    }

    fn path(&self) -> &Path {
        self.root.path()
    }

    fn run<S: AsRef<str>>(&self, args: &[S]) -> Ran {
        self.run_within(args, RUN_LIMIT)
    }

    fn run_within<S: AsRef<str>>(&self, args: &[S], limit: Duration) -> Ran {
        let n = self.runs.get();
        self.runs.set(n + 1);
        let out_path = self.path().join(format!("stdout-{n}"));
        let err_path = self.path().join(format!("stderr-{n}"));
        let shown: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
        let mut cmd = Command::new("codex");
        cmd.args(&shown)
            .current_dir(self.path().join("work"))
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&out_path).expect("stdout file"))
            .stderr(std::fs::File::create(&err_path).expect("stderr file"));
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("TASTY_") {
                cmd.env_remove(key);
            }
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
            Err(e) => method_failure(format!("cannot start codex {shown:?}: {e}")),
        };
        let deadline = Instant::now() + limit;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    method_failure(format!("codex {shown:?} did not end within {limit:?}"));
                }
                Err(e) => method_failure(format!("waiting for codex {shown:?}: {e}")),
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

    /// `codex --strict-config -c <item>... exec` with a null stdin.
    fn config_probe(&self, items: &[String]) -> Ran {
        let mut args = sv(&["--strict-config"]);
        for item in items {
            args.extend(["-c".to_owned(), item.clone()]);
        }
        args.push("exec".to_owned());
        self.run(&args)
    }

    /// Call at the end of a test that passed.
    fn finish(self) {
        if self.installed != CHECKED_VERSION {
            println!(
                "codex contrast: the checked version needs an update: this contrast passed on {} and CHECKED_VERSION is {CHECKED_VERSION}",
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

/// How many values a help entry takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Flag,
    One,
    Many,
}

#[derive(Debug, PartialEq, Eq)]
struct HelpOption {
    names: Vec<String>,
    slot: Slot,
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// The entries of the `Commands:` section of a clap help: each name with its aliases. An entry
/// starts at an indent of exactly two; deeper lines continue the entry above them.
fn help_commands(help: &str) -> Vec<(String, Vec<String>)> {
    let mut entries: Vec<(String, String)> = Vec::new();
    let lines = help
        .lines()
        .skip_while(|line| line.trim_end() != "Commands:")
        .skip(1);
    for line in lines {
        if line.trim().is_empty() {
            break;
        }
        if indent(line) == 2 {
            let name = line.split_whitespace().next().unwrap_or_default();
            entries.push((name.to_owned(), line.trim().to_owned()));
        } else if let Some((_, text)) = entries.last_mut() {
            text.push(' ');
            text.push_str(line.trim());
        }
    }
    entries
        .into_iter()
        .map(|(name, text)| {
            let aliases = text
                .split_once("[aliases: ")
                .and_then(|(_, rest)| rest.split_once(']'))
                .map(|(list, _)| list.split(',').map(|a| a.trim().to_owned()).collect())
                .unwrap_or_default();
            (name, aliases)
        })
        .collect()
}

/// The entries of the `Options:` section of a clap help. An entry line starts with `-` at an
/// indent below eight; description lines are indented deeper.
fn help_options(help: &str) -> Vec<HelpOption> {
    help.lines()
        .skip_while(|line| line.trim_end() != "Options:")
        .skip(1)
        .filter(|line| indent(line) < 8 && line.trim_start().starts_with('-'))
        .map(|line| {
            let mut tokens = line.split_whitespace().peekable();
            let mut names = Vec::new();
            while let Some(token) = tokens.next_if(|token| token.starts_with('-')) {
                names.push(token.trim_end_matches(',').to_owned());
            }
            let mut slot = Slot::Flag;
            while let Some(token) =
                tokens.next_if(|token| token.starts_with('<') || token.starts_with('['))
            {
                if token.ends_with("...") {
                    slot = Slot::Many;
                } else if slot == Slot::Flag {
                    slot = Slot::One;
                }
            }
            HelpOption { names, slot }
        })
        .collect()
}

fn option_names(options: &[HelpOption]) -> BTreeSet<String> {
    options
        .iter()
        .flat_map(|option| option.names.iter().cloned())
        .collect()
}

fn slot_of(options: &[HelpOption], name: &str) -> Option<Slot> {
    options
        .iter()
        .find(|option| option.names.iter().any(|n| n == name))
        .map(|option| option.slot)
}

/// The values of a clap `[possible values: ...]` note.
fn possible_values(text: &str) -> Option<BTreeSet<String>> {
    let (_, rest) = text.split_once("[possible values: ")?;
    let (list, _) = rest.split_once(']')?;
    Some(list.split(',').map(|v| v.trim().to_owned()).collect())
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

/// Collects the string enumeration a schema node resolves to, through `$ref` and the
/// `anyOf`, `oneOf` and `allOf` members.
fn schema_enum(root: &Value, node: &Value, depth: u8, out: &mut BTreeSet<String>) {
    if depth > 8 {
        return;
    }
    if let Some(values) = node.get("enum").and_then(Value::as_array) {
        out.extend(values.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    let target = node
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|reference| reference.strip_prefix('#'))
        .and_then(|pointer| root.pointer(pointer));
    if let Some(target) = target {
        schema_enum(root, target, depth + 1, out);
    }
    for key in ["anyOf", "oneOf", "allOf"] {
        for member in node
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            schema_enum(root, member, depth + 1, out);
        }
    }
}

/// The string values the schema allows for a property, empty when it is not an enumeration.
/// `None` when the schema has no such property.
fn property_enum(schema: &Value, property: &str) -> Option<BTreeSet<String>> {
    let node = schema.get("properties")?.get(property)?;
    let mut out = BTreeSet::new();
    schema_enum(schema, node, 0, &mut out);
    Some(out)
}

/// What a request the plugin sends has that the request schema does not: a key that is not a
/// property, or a string value outside the enumeration of its property.
fn request_differences(schema: &Value, request: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for (key, value) in request.as_object().into_iter().flatten() {
        let Some(allowed) = property_enum(schema, key) else {
            out.push(format!(
                "the request key {key} is not a property of the schema"
            ));
            continue;
        };
        if let Some(value) = value.as_str()
            && !allowed.is_empty()
            && !allowed.contains(value)
        {
            out.push(format!(
                "{key}={value} is not among the schema values {allowed:?}"
            ));
        }
    }
    out
}

fn files_under(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| {
            let path = entry.path();
            if path.is_dir() { files_under(&path) } else { 1 }
        })
        .sum()
}

/// Generates the app-server schema and returns its directory.
fn generate_schema(cli: &Cli) -> PathBuf {
    let dir = cli.path().join("schema");
    let out = dir.to_string_lossy().into_owned();
    let ran = cli.run_within(
        &["app-server", "generate-json-schema", "--out", out.as_str()],
        SCHEMA_LIMIT,
    );
    control(ran.code == Some(0), || {
        format!("the schema generator failed: {}", ran.describe())
    });
    let files = files_under(&dir);
    control(files > 0, || "the schema generator wrote no file".into());
    println!("codex contrast: schema files={files}");
    dir
}

fn load_schema(dir: &Path, name: &str) -> Value {
    let path = dir.join(name);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) => method_failure(format!("no schema file {name}: {e}")),
    };
    match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(e) => method_failure(format!("schema file {name} is not JSON: {e}")),
    }
}

/// The request schema of `thread/resume`, with the controls that show it was read.
fn resume_schema(dir: &Path) -> Value {
    let schema = load_schema(dir, "v2/ThreadResumeParams.json");
    control(property_enum(&schema, "threadId").is_some(), || {
        "ThreadResumeParams has no threadId property".into()
    });
    control(property_enum(&schema, "bogus_key_xyz").is_none(), || {
        "ThreadResumeParams lists a bogus property".into()
    });
    for (property, anchor) in [("sandbox", Some("read-only")), ("approvalPolicy", None)] {
        let values = property_enum(&schema, property).unwrap_or_default();
        control(
            !values.is_empty() && anchor.is_none_or(|a| values.contains(a)),
            || format!("no enumeration read for {property}: {values:?}"),
        );
        println!(
            "codex contrast: ThreadResumeParams.{property} values={} {values:?}",
            values.len()
        );
    }
    schema
}

fn translator() -> tasty_plugin_sdk::i18n::Translator {
    let lang_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("lang");
    tasty_plugin_sdk::i18n::Translator::load(&lang_dir, "en")
}

fn policy_tokens() -> Vec<String> {
    sv(&[
        "-a",
        VALID_APPROVAL_POLICIES[0],
        "-s",
        VALID_SANDBOX_MODES[0],
    ])
}

/// The model and effort tokens as the spawn handler produces them.
fn model_tokens() -> Vec<String> {
    let params =
        serde_json::json!({ "model": "gpt-x", "effort": crate::spawn_options::EFFORTS[0] });
    match crate::spawn_options::parse(&params, &translator()) {
        Ok(tokens) => tokens,
        Err(e) => method_failure(format!("spawn options rejected the sample: {e:?}")),
    }
}

/// One assembled TUI argv and what the product's branch conditions say about it.
struct Sample {
    name: &'static str,
    argv: Vec<String>,
    resume: bool,
    token_env: bool,
}

fn native(args: &[&str]) -> NativeArgs {
    match native_args::parse(&sv(args)) {
        Ok(Some(native)) => native,
        other => method_failure(format!("{args:?} is not an interactive launch: {other:?}")),
    }
}

/// The session branch through `helper::tui_command` and the native branch through the
/// assembly of `SessionCommands::tui`.
fn tui_samples() -> Vec<Sample> {
    let session = |resume: bool, tui_args: Vec<String>, token: Option<&str>| {
        let args = Args {
            resume: resume.then(|| THREAD.to_owned()),
            tui_args,
            ..Args::default()
        };
        argv(&helper::tui_command(URL, token, &args, None))
    };
    let with_model = [policy_tokens(), model_tokens()].concat();
    let resumed = [policy_tokens(), sv(&["-m", "gpt-x"])].concat();
    vec![
        Sample {
            name: "session, new, policy with model and effort",
            argv: session(false, with_model, None),
            resume: false,
            token_env: true,
        },
        Sample {
            name: "session, new, policy only",
            argv: session(false, policy_tokens(), None),
            resume: false,
            token_env: false,
        },
        Sample {
            name: "session, resume, policy with model",
            argv: session(true, resumed, None),
            resume: true,
            token_env: false,
        },
        Sample {
            name: "session, resume, with a token",
            argv: session(true, Vec::new(), Some("token")),
            resume: true,
            token_env: true,
        },
        Sample {
            name: "native, new",
            argv: helper::native_tui_args(URL, native(&["-m", "gpt-x"])),
            resume: false,
            token_env: true,
        },
        Sample {
            name: "native, resume",
            argv: helper::native_tui_args(URL, native(&["resume", "--last"])),
            resume: true,
            token_env: true,
        },
    ]
}

fn before_separator(argv: &[String]) -> Vec<String> {
    argv.iter()
        .take_while(|arg| *arg != "--")
        .cloned()
        .collect()
}

fn config_items(argv: &[String]) -> Vec<String> {
    argv.windows(2)
        .filter(|pair| pair[0] == "-c")
        .map(|pair| pair[1].clone())
        .collect()
}

fn shows_resume_usage(ran: &Ran) -> bool {
    ran.stdout
        .lines()
        .any(|line| line.starts_with("Usage: codex resume"))
}

/// The configuration loaded and `exec` stopped at the missing prompt.
fn reached_the_prompt_check(ran: &Ran) -> bool {
    ran.code == Some(1) && ran.both().contains(REACHED)
}

/// The controls every strict-config probe shares: a known key reaches the prompt check, an
/// unknown key is named, and a different configuration error does not reach it either.
fn config_probe_controls(cli: &Cli) {
    let known = cli.config_probe(&sv(&["approval_policy=never"]));
    control(reached_the_prompt_check(&known), || {
        format!(
            "a known key does not reach the prompt check: {}",
            known.describe()
        )
    });
    for bogus in ["bogus_key_xyz=1", "sandbox_workspace_write.bogus_xyz=true"] {
        let ran = cli.config_probe(&sv(&[bogus]));
        control(
            ran.both().contains(UNKNOWN_FIELD) && !ran.both().contains(REACHED),
            || format!("{bogus} is not refused as unknown: {}", ran.describe()),
        );
    }
    let alone = cli.config_probe(&sv(&["default_permissions=p"]));
    control(
        alone.both().contains("default_permissions requires a") && !alone.both().contains(REACHED),
        || {
            format!(
                "default_permissions alone is not refused: {}",
                alone.describe()
            )
        },
    );
}

/// The `-c` items that put a permission key into a loadable configuration. The key names come
/// from the product list; this gives each a value the installed CLI can parse.
fn permission_sample(key: &str) -> Vec<String> {
    match key {
        "approval_policy" => sv(&["approval_policy=never"]),
        "approvals_reviewer" => sv(&["approvals_reviewer=user"]),
        "sandbox_mode" => sv(&["sandbox_mode=read-only"]),
        "permissions" => sv(&["permissions={}"]),
        "sandbox_workspace_write" => sv(&["sandbox_workspace_write={network_access=true}"]),
        "default_permissions" => sv(&[
            "default_permissions=p",
            "permissions.p.network.enabled=true",
        ]),
        other => vec![format!("{other}=true")],
    }
}

#[test]
#[ignore = "TASTY_CODEX_CONTRAST=1 with codex on PATH"]
fn every_installed_subcommand_is_handed_over_intercepted_or_warned() {
    let cli = Cli::open();
    let help = cli.run(&["--help"]);
    let commands = help_commands(&help.stdout);
    let aliases: usize = commands.iter().map(|(_, aliases)| aliases.len()).sum();
    println!(
        "codex contrast: commands={} aliases={aliases}",
        commands.len()
    );
    let installed: BTreeSet<String> = commands
        .iter()
        .flat_map(|(name, aliases)| std::iter::once(name).chain(aliases).cloned())
        .collect();
    control(
        ["exec", "resume", "fork"]
            .iter()
            .all(|name| installed.contains(*name))
            && !installed.contains("bogus-sub-xyz"),
        || format!("the Commands section was not read: {installed:?}"),
    );
    control(
        matches!(native_args::parse(&sv(&["bogus-sub-xyz"])), Ok(Some(_))),
        || "an unknown first word is not a prompt".into(),
    );

    let mut differences = Vec::new();
    for name in &installed {
        let got = native_args::parse(std::slice::from_ref(name));
        let as_expected = match name.as_str() {
            "resume" => matches!(&got, Ok(Some(args)) if args.tui.first() == Some(name)),
            "fork" => got.is_err(),
            _ => got == Ok(None),
        };
        if !as_expected {
            differences.push(format!("installed {name}: parse gave {got:?}"));
        }
    }
    for name in native_args::NATIVE_COMMANDS {
        if !installed.contains(*name) {
            differences.push(format!("only in the plugin: {name}"));
        }
        if matches!(*name, "resume" | "fork") {
            differences.push(format!("{name} is listed as a native command"));
        }
    }
    list_difference("subcommands", &differences);
    cli.finish();
}

#[test]
#[ignore = "TASTY_CODEX_CONTRAST=1 with codex on PATH"]
fn every_installed_global_option_is_in_a_group_with_its_value_count() {
    let cli = Cli::open();
    let options = help_options(&cli.run(&["--help"]).stdout);
    let installed = option_names(&options);
    println!(
        "codex contrast: options={} names={}",
        options.len(),
        installed.len()
    );
    control(
        installed.contains("--help") && !installed.contains(BOGUS_FLAG),
        || format!("the Options section was not read: {installed:?}"),
    );
    let refused = cli.run(&[BOGUS_FLAG, "--help"]);
    control(
        refused.code == Some(2) && refused.stderr.contains("unexpected argument"),
        || format!("a bogus option is not refused: {}", refused.describe()),
    );
    control(
        native_args::parse(&sv(&[BOGUS_FLAG, "exec"])).is_err(),
        || "parse accepts a bogus option".into(),
    );

    let policy: Vec<&str> = native_args::POLICY_OPTIONS
        .iter()
        .map(|(name, _)| *name)
        .collect();
    // The handover group returns before reading a value, so it fixes no value count here.
    let groups: [(&[&str], Option<Slot>); 7] = [
        (native_args::HANDOVER_OPTIONS, None),
        (policy.as_slice(), Some(Slot::One)),
        (&[native_args::BYPASS_OPTION], Some(Slot::Flag)),
        (native_args::TUI_FLAGS, Some(Slot::Flag)),
        (native_args::CD_OPTIONS, Some(Slot::One)),
        (native_args::ONE_VALUE_OPTIONS, Some(Slot::One)),
        (native_args::FLAG_OPTIONS, Some(Slot::Flag)),
    ];
    // Deliberately refused: a variable number of values cannot be skipped safely.
    let refused_by_design = ["-i", "--image"];

    let mut differences = Vec::new();
    for option in &options {
        for name in &option.names {
            let handed = native_args::HANDOVER_OPTIONS.contains(&name.as_str());
            let mut sample = vec![name.clone()];
            if !handed {
                if option.slot != Slot::Flag {
                    sample.push("v".to_owned());
                }
                sample.push("exec".to_owned());
            }
            let got = native_args::parse(&sample);
            if refused_by_design.contains(&name.as_str()) {
                if !matches!(&got, Err(e) if e.contains(name.as_str())) {
                    differences.push(format!("{name} is not refused by name: {got:?}"));
                }
                continue;
            }
            let Some((_, slot)) = groups
                .iter()
                .find(|(group, _)| group.contains(&name.as_str()))
            else {
                differences.push(format!("only in the installed CLI: {name}"));
                continue;
            };
            if let Some(slot) = slot
                && *slot != option.slot
            {
                differences.push(format!(
                    "{name}: the plugin reads {slot:?}, the installed CLI takes {:?}",
                    option.slot
                ));
            }
            if got != Ok(None) {
                differences.push(format!("{sample:?} is not handed over: {got:?}"));
            }
        }
    }
    for (group, _) in &groups {
        for name in group.iter().filter(|name| !installed.contains(**name)) {
            differences.push(format!("only in the plugin: {name}"));
        }
    }
    list_difference("global options", &differences);
    cli.finish();
}

#[test]
#[ignore = "TASTY_CODEX_CONTRAST=1 with codex on PATH"]
fn resume_only_options_reach_the_native_resume_argv() {
    let cli = Cli::open();
    let top = option_names(&help_options(&cli.run(&["--help"]).stdout));
    let resume = option_names(&help_options(&cli.run(&["resume", "--help"]).stdout));
    let resume_only: Vec<&String> = resume.difference(&top).collect();
    println!(
        "codex contrast: resume options={} resume-only={} {resume_only:?}",
        resume.len(),
        resume_only.len()
    );
    control(resume.contains("--help") && !resume_only.is_empty(), || {
        format!("the resume Options section was not read: {resume:?}")
    });
    let refused = cli.run(&["resume", BOGUS_FLAG]);
    control(refused.code == Some(2), || {
        format!("resume accepts a bogus option: {}", refused.describe())
    });

    let mut differences = Vec::new();
    for name in native_args::RESUME_ONLY_FLAGS {
        if !resume.contains(*name) {
            differences.push(format!("only in the plugin: {name}"));
        }
    }
    for name in resume_only {
        control(
            native_args::parse(std::slice::from_ref(name)).is_err(),
            || format!("{name} is accepted without resume"),
        );
        let want = NativeArgs {
            tui: vec!["resume".to_owned(), name.clone()],
            ..NativeArgs::default()
        };
        let got = native_args::parse(&["resume".to_owned(), name.clone()]);
        if got.as_ref().ok().and_then(Option::as_ref) != Some(&want) {
            differences.push(format!("resume {name}: parse gave {got:?}"));
            continue;
        }
        let assembled = helper::native_tui_args(URL, want);
        let at = |token: &str| assembled.iter().position(|arg| arg == token);
        if !matches!((at("resume"), at(name)), (Some(r), Some(o)) if r < o) {
            differences.push(format!("{name} is not in the native argv: {assembled:?}"));
            continue;
        }
        // This order, with the connection options before `resume`, is the product's own.
        let ran = cli.run(&with(&assembled, &["--help"]));
        if ran.code != Some(0) || !shows_resume_usage(&ran) {
            differences.push(format!(
                "the installed CLI does not take the native resume argv {assembled:?}: {}",
                ran.describe()
            ));
        }
    }
    list_difference("resume-only options", &differences);
    cli.finish();
}

#[test]
#[ignore = "TASTY_CODEX_CONTRAST=1 with codex on PATH"]
fn approval_and_sandbox_values_match_the_installed_choices() {
    let cli = Cli::open();
    let mut differences = Vec::new();
    for (flag, plugin) in [("-a", VALID_APPROVAL_POLICIES), ("-s", VALID_SANDBOX_MODES)] {
        let refused = cli.run(&[flag, BOGUS_VALUE, "--help"]);
        control(
            refused.code == Some(2) && refused.stderr.contains("invalid value"),
            || format!("{flag} accepts a bogus value: {}", refused.describe()),
        );
        let Some(installed) = possible_values(&refused.stderr) else {
            method_failure(format!(
                "no possible values for {flag}: {}",
                refused.describe()
            ));
        };
        println!(
            "codex contrast: {flag} values={} {installed:?}",
            installed.len()
        );
        differences.extend(
            set_differences(&owned_set(plugin), &installed)
                .into_iter()
                .map(|d| format!("{flag}: {d}")),
        );
        for value in plugin {
            let ran = cli.run(&[flag, value, "--help"]);
            if ran.code != Some(0) {
                differences.push(format!("{flag} {value} is refused: {}", ran.describe()));
            }
        }
    }
    list_difference("approval and sandbox values", &differences);
    cli.finish();
}

#[test]
#[ignore = "TASTY_CODEX_CONTRAST=1 with codex on PATH"]
fn resume_requests_fit_the_installed_request_schema() {
    let cli = Cli::open();
    let dir = generate_schema(&cli);
    let schema = resume_schema(&dir);

    let mut differences = Vec::new();
    let mut requests = Vec::new();
    for (flag, key, values) in [
        ("-a", "approvalPolicy", VALID_APPROVAL_POLICIES),
        ("-s", "sandbox", VALID_SANDBOX_MODES),
    ] {
        for value in values {
            let request = ResumeSettings::from_tui_args(&sv(&[flag, value])).params(THREAD);
            if request.get(key).and_then(Value::as_str) != Some(*value) {
                differences.push(format!("{flag} {value} is sent as {request}"));
            }
            requests.push(request);
        }
    }
    requests.push(ResumeSettings::from_tui_args(&sv(&[native_args::BYPASS_OPTION])).params(THREAD));
    let full = ResumeSettings::from_tui_args(&[policy_tokens(), model_tokens()].concat());
    requests.push(full.params(THREAD));
    for request in &requests {
        differences.extend(request_differences(&schema, request));
    }

    // The relay fills the same keys into the thread requests the TUI sends, except the two
    // that name the thread.
    let mut filled = full.params("");
    if let Some(object) = filled.as_object_mut() {
        object.remove("threadId");
        object.remove("excludeTurns");
    }
    for name in ["v2/ThreadStartParams.json", "v2/ThreadForkParams.json"] {
        let relayed = load_schema(&dir, name);
        differences.extend(
            request_differences(&relayed, &filled)
                .into_iter()
                .map(|d| format!("{name}: {d}")),
        );
    }

    let unified = load_schema(&dir, "codex_app_server_protocol.schemas.json");
    for (property, definition) in [
        ("approvalPolicy", "/definitions/v2/AskForApproval"),
        ("sandbox", "/definitions/v2/SandboxMode"),
    ] {
        let mut shared = BTreeSet::new();
        if let Some(node) = unified.pointer(definition) {
            schema_enum(&unified, node, 0, &mut shared);
        }
        println!(
            "codex contrast: unified {definition} values={} same as the request schema={}",
            shared.len(),
            Some(&shared) == property_enum(&schema, property).as_ref()
        );
    }
    list_difference("resume request", &differences);
    cli.finish();
}

#[test]
#[ignore = "TASTY_CODEX_CONTRAST=1 with codex on PATH"]
fn a_recorded_approval_outside_the_current_choices_is_still_resumable() {
    // A value that sessions recorded before it left the launch choices. Resume sends a
    // recorded value unchanged, and no product list names what a record may hold.
    const RECORDED: [&str; 1] = ["untrusted"];
    let cli = Cli::open();
    let dir = generate_schema(&cli);
    let schema = resume_schema(&dir);
    println!("codex contrast: recorded samples={}", RECORDED.len());
    let mut differences = Vec::new();
    for value in RECORDED {
        control(!VALID_APPROVAL_POLICIES.contains(&value), || {
            format!("{value} is a current choice; the launch-value contrast covers it")
        });
        let request = ResumeSettings::from_tui_args(&sv(&["-a", value])).params(THREAD);
        if request.get("approvalPolicy").and_then(Value::as_str) != Some(value) {
            differences.push(format!("-a {value} is sent as {request}"));
        }
        differences.extend(request_differences(&schema, &request));
    }
    list_difference("recorded approval", &differences);
    cli.finish();
}

#[test]
#[ignore = "TASTY_CODEX_CONTRAST=1 with codex on PATH"]
fn relay_permission_config_keys_are_known_to_the_installed_cli() {
    let cli = Cli::open();
    config_probe_controls(&cli);
    let keys = crate::session::relay::permission_config_keys();
    println!("codex contrast: permission config keys={}", keys.len());
    control(!keys.is_empty(), || "the key list is empty".into());
    let mut differences = Vec::new();
    for key in keys {
        let ran = cli.config_probe(&permission_sample(key));
        if !reached_the_prompt_check(&ran) {
            differences.push(format!("{key}: {}", ran.describe()));
        }
    }
    list_difference("relay permission config keys", &differences);
    cli.finish();
}

#[test]
#[ignore = "TASTY_CODEX_CONTRAST=1 with codex on PATH"]
fn the_app_server_command_is_accepted() {
    let cli = Cli::open();
    let refused = cli.run(&["app-server", BOGUS_FLAG]);
    control(refused.code == Some(2), || {
        format!("app-server accepts a bogus option: {}", refused.describe())
    });
    let auth = cli.run(&[
        "app-server",
        "--listen",
        "ws://127.0.0.1:0",
        "--ws-auth",
        BOGUS_VALUE,
        "--help",
    ]);
    control(
        auth.code == Some(2)
            && possible_values(&auth.stderr).is_some_and(|v| v.contains("capability-token")),
        || format!("--ws-auth accepts a bogus value: {}", auth.describe()),
    );

    let socket = format!("unix://{}", cli.path().join("s.sock").display());
    let opened = |listen: &str, token_file: Option<PathBuf>| Opened {
        generation: "0123456789abcdef".into(),
        state_dir: cli.path().to_path_buf(),
        listen: listen.to_owned(),
        token_file,
        socket_dir: None,
        codex_home: None,
        sqlite_home: None,
    };
    let mut differences = Vec::new();
    for opened in [
        opened(&socket, None),
        opened("ws://127.0.0.1:0", Some(cli.path().join("token"))),
    ] {
        let args = argv(&helper::server_command(&opened));
        let ran = cli.run(&with(&args, &["--help"]));
        if ran.code != Some(0) || !ran.stdout.contains("Usage: codex app-server") {
            differences.push(format!("{args:?}: {}", ran.describe()));
        }
    }
    list_difference("app-server command", &differences);
    cli.finish();
}

#[test]
#[ignore = "TASTY_CODEX_CONTRAST=1 with codex on PATH"]
fn every_assembled_tui_argv_is_accepted() {
    let cli = Cli::open();
    let options = help_options(&cli.run(&["--help"]).stdout);
    let samples = tui_samples();
    println!("codex contrast: tui samples={}", samples.len());
    let mut differences = Vec::new();
    for option in ["--remote", "--remote-auth-token-env"] {
        match slot_of(&options, option) {
            Some(Slot::One) => {}
            None => method_failure(format!("{option} is not in the Options section")),
            Some(other) => differences.push(format!("{option} takes {other:?}, not one value")),
        }
    }
    for sample in &samples {
        let name = sample.name;
        let args = before_separator(&sample.argv);
        let after = |option: &str| {
            args.iter()
                .position(|arg| arg == option)
                .map(|at| args.get(at + 1).cloned())
        };
        branch_check(
            sample.resume == args.iter().any(|arg| arg == "resume"),
            || format!("{name}: not the expected branch: {args:?}"),
        );
        branch_check(
            after("--remote-auth-token-env").is_some() == sample.token_env,
            || format!("{name}: the token option does not follow the branch: {args:?}"),
        );
        let refused = cli.run(&with(&args, &[BOGUS_FLAG, "--help"]));
        control(refused.code == Some(2), || {
            format!(
                "{name}: a bogus option is not refused: {}",
                refused.describe()
            )
        });
        match after("--remote") {
            Some(Some(address)) if address == URL => {}
            _ => differences.push(format!(
                "{name}: --remote does not carry the address: {args:?}"
            )),
        }
        if let Some(value) = after("--remote-auth-token-env")
            && value.is_none_or(|v| v.starts_with('-'))
        {
            differences.push(format!(
                "{name}: --remote-auth-token-env has no value: {args:?}"
            ));
        }
        let ran = cli.run(&with(&args, &["--help"]));
        let shown = if sample.resume {
            shows_resume_usage(&ran)
        } else {
            ran.stdout.lines().next() == Some("Codex CLI")
        };
        if ran.code != Some(0) || !shown {
            differences.push(format!("{name}: {args:?}: {}", ran.describe()));
        }
    }
    list_difference("TUI argv", &differences);
    cli.finish();
}

#[test]
#[ignore = "TASTY_CODEX_CONTRAST=1 with codex on PATH"]
fn text_after_the_separator_is_read_as_the_prompt() {
    const PROMPTS: [&str; 11] = [
        "-x",
        "--task x",
        "--help",
        "--version",
        "doctor",
        "mcp",
        "e",
        "a",
        "resume",
        "fork",
        "--",
    ];
    let cli = Cli::open();
    println!("codex contrast: prompts={}", PROMPTS.len());
    let fresh = Args {
        tui_args: policy_tokens(),
        ..Args::default()
    };
    let resumed = Args {
        resume: Some(THREAD.to_owned()),
        ..Args::default()
    };
    // The control argv is written here, apart from the product assembly, so that a product
    // that stops writing the separator is a list difference and not a reading failure.
    // The resume control names a session: without one the plain word is read as the session
    // and `--help` as the prompt.
    let cases: [(&Args, Option<&str>, &str, &[&str]); 2] = [
        (
            &fresh,
            None,
            "unrecognized subcommand '--help'",
            &["--", "x", "--help"],
        ),
        (
            &resumed,
            Some("token"),
            "unexpected argument '--help' found",
            &["resume", THREAD, "--", "x", "--help"],
        ),
    ];
    let probe = |args: &Args, token: Option<&str>, prompt: &str, mark: &str| {
        let assembled = argv(&helper::tui_command(URL, token, args, Some(prompt)));
        let ran = cli.run(&with(&assembled, &["--help"]));
        let read_as_prompt = ran.code == Some(2) && ran.stderr.contains(mark);
        (read_as_prompt, assembled, ran)
    };
    let mut differences = Vec::new();
    for (args, token, mark, plain) in cases {
        let ran = cli.run(plain);
        control(ran.code == Some(2) && ran.stderr.contains(mark), || {
            format!(
                "a plain prompt does not give the mark: {plain:?}: {}",
                ran.describe()
            )
        });
        for prompt in PROMPTS.into_iter().chain(["x"]) {
            let (holds, assembled, ran) = probe(args, token, prompt, mark);
            if !holds {
                differences.push(format!("{assembled:?}: {}", ran.describe()));
            }
        }
    }
    list_difference("prompt after the separator", &differences);
    cli.finish();
}

#[test]
#[ignore = "TASTY_CODEX_CONTRAST=1 with codex on PATH"]
fn config_overrides_in_the_tui_argv_are_known_to_the_installed_cli() {
    let cli = Cli::open();
    config_probe_controls(&cli);
    let samples = tui_samples();
    let items = config_items(&samples[0].argv);
    println!("codex contrast: config overrides={} {items:?}", items.len());
    let effort_key = format!("{}=", crate::spawn_options::EFFORT_KEY);
    branch_check(
        items.len() >= 2 && items.iter().any(|item| item.starts_with(&effort_key)),
        || format!("the new-session argv does not carry both overrides: {items:?}"),
    );
    branch_check(!config_items(&samples[2].argv).is_empty(), || {
        "the resume argv carries no override".into()
    });
    let mut differences = Vec::new();
    for item in items {
        let ran = cli.config_probe(std::slice::from_ref(&item));
        if !reached_the_prompt_check(&ran) {
            differences.push(format!("{item}: {}", ran.describe()));
        }
    }
    list_difference("config overrides", &differences);
    cli.finish();
}

#[test]
#[ignore = "TASTY_CODEX_CONTRAST=1 with codex on PATH"]
fn the_proxy_command_is_accepted() {
    let cli = Cli::open();
    let args = sv(&crate::rpc::proxy_args());
    let refused = cli.run(&with(&args, &[BOGUS_FLAG]));
    control(refused.code == Some(2), || {
        format!("the proxy accepts a bogus option: {}", refused.describe())
    });
    let commands = help_commands(&cli.run(&["app-server", "--help"]).stdout);
    println!("codex contrast: app-server commands={}", commands.len());
    control(commands.iter().any(|(name, _)| name == "help"), || {
        format!("the app-server Commands section was not read: {commands:?}")
    });
    let mut differences = Vec::new();
    if let Some(sub) = args.get(1)
        && !commands.iter().any(|(name, _)| name == sub)
    {
        differences.push(format!("only in the plugin: app-server {sub}"));
    }
    let ran = cli.run(&with(&args, &["--help"]));
    if ran.code != Some(0) || !ran.stdout.contains("Usage: codex app-server proxy") {
        differences.push(format!("{args:?}: {}", ran.describe()));
    }
    list_difference("proxy command", &differences);
    cli.finish();
}

// The tests below need no installed CLI. They fix the reading rules on short excerpts of
// codex-cli 0.167.1 output.

const HELP_EXCERPT: &str = "\
Codex CLI

Usage: codex [OPTIONS] [PROMPT]

Commands:
  exec              Run Codex non-interactively [aliases: e]
  apply             Apply the latest diff produced by Codex agent as a `git apply` to your local
                    working tree [aliases: a]
  resume            Resume a previous interactive session (picker by default; use --last to continue
                    the most recent)
  help              Print this message or the help of the given subcommand(s)

Arguments:
  [PROMPT]
          Optional user prompt to start the session

Options:
  -c, --config <key=value>
          Override a configuration value.

          Examples: - `-c model=\"o3\"` - `-c
          shell_environment_policy.inherit=all`

      --enable <FEATURE>
          Enable a feature (repeatable)

  -i, --image <FILE>...
          Optional image(s) to attach to the initial prompt

  -a, --ask-for-approval <APPROVAL_POLICY>
          Configure when the model requires human approval before executing a command

          Possible values:
          - on-request: The model decides when to ask the user for approval
          - never:      Never ask for user approval

      --search
          Enable live web search

  -h, --help
          Print help (see a summary with '-h')
";

#[test]
fn the_commands_section_gives_names_and_aliases() {
    let commands = help_commands(HELP_EXCERPT);
    let want: Vec<(String, Vec<String>)> = vec![
        ("exec".into(), sv(&["e"])),
        ("apply".into(), sv(&["a"])),
        ("resume".into(), Vec::new()),
        ("help".into(), Vec::new()),
    ];
    assert_eq!(commands, want);
    assert!(help_commands("no such section").is_empty());
}

#[test]
fn the_options_section_gives_names_and_value_counts() {
    let option = |names: &[&str], slot| HelpOption {
        names: sv(names),
        slot,
    };
    assert_eq!(
        help_options(HELP_EXCERPT),
        vec![
            option(&["-c", "--config"], Slot::One),
            option(&["--enable"], Slot::One),
            option(&["-i", "--image"], Slot::Many),
            option(&["-a", "--ask-for-approval"], Slot::One),
            option(&["--search"], Slot::Flag),
            option(&["-h", "--help"], Slot::Flag),
        ]
    );
    assert_eq!(
        slot_of(&help_options(HELP_EXCERPT), "--image"),
        Some(Slot::Many)
    );
    assert!(help_options("no such section").is_empty());
}

#[test]
fn possible_values_are_read_from_the_error_line() {
    let stderr = "\
WARNING: proceeding, even though we could not create PATH aliases
error: invalid value 'bogus-xyz' for '--ask-for-approval <APPROVAL_POLICY>'
  [possible values: on-request, never]

For more information, try '--help'.
";
    assert_eq!(
        possible_values(stderr),
        Some(owned_set(&["on-request", "never"]))
    );
    assert_eq!(possible_values("error: unexpected argument"), None);
    assert_eq!(
        version_of("codex-cli 0.167.1\n").as_deref(),
        Some("0.167.1")
    );
    assert_eq!(version_of("no version here"), None);
}

fn schema_excerpt() -> Value {
    serde_json::json!({
        "definitions": {
            "AskForApproval": {
                "oneOf": [
                    { "enum": ["untrusted", "on-request", "never"], "type": "string" },
                    { "type": "object", "properties": { "granular": { "type": "object" } } }
                ]
            },
            "SandboxMode": {
                "enum": ["read-only", "workspace-write", "danger-full-access"],
                "type": "string"
            },
            "Other": { "enum": ["something-else"], "type": "string" }
        },
        "properties": {
            "threadId": { "type": "string" },
            "excludeTurns": { "type": "boolean" },
            "model": { "type": ["string", "null"] },
            "config": { "type": ["object", "null"], "additionalProperties": true },
            "approvalPolicy": {
                "anyOf": [{ "$ref": "#/definitions/AskForApproval" }, { "type": "null" }]
            },
            "sandbox": {
                "anyOf": [{ "$ref": "#/definitions/SandboxMode" }, { "type": "null" }]
            }
        }
    })
}

#[test]
fn a_request_is_compared_with_the_properties_and_their_enumerations() {
    let schema = schema_excerpt();
    let recorded =
        ResumeSettings::from_tui_args(&sv(&["-a", "untrusted", "-s", "read-only"])).params(THREAD);
    assert_eq!(
        request_differences(&schema, &recorded),
        Vec::<String>::new()
    );
    let full = ResumeSettings::from_tui_args(&[policy_tokens(), model_tokens()].concat());
    assert_eq!(
        request_differences(&schema, &full.params(THREAD)),
        Vec::<String>::new()
    );

    // The installed schema drops a value the plugin still sends.
    let mut dropped = schema.clone();
    dropped["definitions"]["AskForApproval"]["oneOf"][0]["enum"] =
        serde_json::json!(["on-request", "never"]);
    let got = request_differences(&dropped, &recorded);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].starts_with("approvalPolicy=untrusted"), "{got:?}");

    // The request loses the property.
    let mut removed = schema.clone();
    removed["properties"]
        .as_object_mut()
        .unwrap()
        .remove("approvalPolicy");
    let got = request_differences(&removed, &recorded);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(
        got[0].contains("approvalPolicy is not a property"),
        "{got:?}"
    );

    // The property points at another definition.
    let mut repointed = schema;
    repointed["properties"]["approvalPolicy"] =
        serde_json::json!({ "$ref": "#/definitions/Other" });
    let got = request_differences(&repointed, &recorded);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].starts_with("approvalPolicy=untrusted"), "{got:?}");
}
