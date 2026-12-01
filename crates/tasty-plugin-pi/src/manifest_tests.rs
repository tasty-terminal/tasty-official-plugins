//! 매니페스트와 실행 파일, 언어 파일이 같은 사실을 말하는지 본다.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tasty_plugin_sdk::Plugin;
use tasty_plugin_sdk::i18n::Translator;

use crate::handlers_tests::{COMMANDS, Recorder};
use crate::{PiPlugin, dispatch};

const MANIFEST: &str = include_str!("../tasty-plugin.toml");

fn manifest() -> toml::Table {
    MANIFEST.parse().expect("tasty-plugin.toml parses")
}

fn contributes(manifest: &toml::Table) -> &toml::Table {
    manifest
        .get("contributes")
        .and_then(toml::Value::as_table)
        .expect("[contributes] table")
}

/// 표의 값을 점으로 이은 키로 찾는다. 언어 파일은 표 이름과 따옴표 친 점 키를 섞어 쓰므로
/// 남은 키 전체부터 짧은 앞부분 순으로 맞춰 본다.
fn lookup<'a>(table: &'a toml::Table, key: &str) -> Option<&'a toml::Value> {
    if let Some(v) = table.get(key) {
        return Some(v);
    }
    let mut cut = key.len();
    while let Some(pos) = key[..cut].rfind('.') {
        let (head, tail) = (&key[..pos], &key[pos + 1..]);
        if let Some(inner) = table.get(head).and_then(toml::Value::as_table)
            && let Some(v) = lookup(inner, tail)
        {
            return Some(v);
        }
        cut = pos;
    }
    None
}

fn lang_dir(manifest: &toml::Table) -> PathBuf {
    let dir = manifest
        .get("lang_dir")
        .and_then(toml::Value::as_str)
        .expect("lang_dir");
    Path::new(env!("CARGO_MANIFEST_DIR")).join(dir)
}

#[test]
fn reported_id_and_version_match_the_manifest() {
    let manifest = manifest();
    let plugin = PiPlugin::default();
    assert_eq!(
        Some(plugin.id()),
        manifest.get("id").and_then(toml::Value::as_str),
        "Plugin::id against the manifest id"
    );
    assert_eq!(
        Some(plugin.version()),
        manifest.get("version").and_then(toml::Value::as_str),
        "Plugin::version against the manifest version"
    );
}

/// 선언한 namespace와 그 설명 키를 돌려준다.
fn namespace_declaration(manifest: &toml::Table) -> (String, String) {
    let decls = contributes(manifest)
        .get("ipc_namespace")
        .and_then(toml::Value::as_array)
        .expect("[[contributes.ipc_namespace]]");
    assert_eq!(decls.len(), 1, "exactly one namespace: {decls:?}");
    let field = |name: &str| {
        decls[0]
            .get(name)
            .and_then(toml::Value::as_str)
            .unwrap_or_else(|| panic!("ipc_namespace.{name}"))
            .to_owned()
    };
    (field("prefix"), field("description_i18n_key"))
}

#[test]
fn the_one_namespace_is_pi_with_its_description_key() {
    assert_eq!(
        namespace_declaration(&manifest()),
        ("pi".to_owned(), "pi.namespace.desc".to_owned())
    );
}

#[test]
fn every_builtin_language_translates_the_namespace_description() {
    let manifest = manifest();
    // 키는 선언에서 읽는다. 시험에 같은 문자열을 따로 적으면 선언이 빠져도 사용처가 남는다.
    let (_, key) = namespace_declaration(&manifest);
    let dir = lang_dir(&manifest);
    for code in tasty_i18n::BUILTIN_CODES {
        let path = dir.join(format!("{code}.toml"));
        let text =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let table: toml::Table = text
            .parse()
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let value = lookup(&table, &key).and_then(toml::Value::as_str);
        assert!(
            value.is_some_and(|v| !v.trim().is_empty()),
            "{}: {key} is missing or empty",
            path.display()
        );
    }
}

/// 최상위 `[[contributes.cli]]` 선언 하나.
fn the_cli(manifest: &toml::Table) -> &toml::Table {
    let cli = contributes(manifest)
        .get("cli")
        .and_then(toml::Value::as_array)
        .expect("[[contributes.cli]]");
    assert_eq!(cli.len(), 1, "exactly one top-level command: {cli:?}");
    cli[0].as_table().expect("cli table")
}

fn str_field<'a>(table: &'a toml::Table, key: &str) -> Option<&'a str> {
    table.get(key).and_then(toml::Value::as_str)
}

#[test]
fn the_top_level_command_is_pi_in_the_agents_group() {
    let manifest = manifest();
    let cli = the_cli(&manifest);
    assert_eq!(str_field(cli, "name"), Some("pi"));
    assert_eq!(str_field(cli, "help_group"), Some("agents"));
}

/// 하위 명령 하나의 선언. 실행 방식 필드는 있는지와 값을 함께 본다.
#[derive(Debug, PartialEq, Eq)]
struct SubDecl {
    ipc_method: String,
    args: String,
    output: Option<String>,
    internal: bool,
    /// `polling` 표가 있으면 Some(그 표의 문자열 표현).
    polling: Option<String>,
    auto_wait: Option<String>,
    stdin_json: bool,
}

/// 매니페스트의 하위 명령 전부: 이름 → 선언.
fn subcommands(manifest: &toml::Table) -> BTreeMap<String, SubDecl> {
    let subs = the_cli(manifest)
        .get("subcommands")
        .and_then(toml::Value::as_array)
        .expect("subcommands");
    let mut out = BTreeMap::new();
    for sub in subs {
        let sub = sub.as_table().expect("subcommand table");
        let name = str_field(sub, "name").expect("name").to_owned();
        let flag = |key: &str| sub.get(key).and_then(toml::Value::as_bool).unwrap_or(false);
        let entry = SubDecl {
            ipc_method: str_field(sub, "ipc_method").expect("ipc_method").to_owned(),
            args: str_field(sub, "args").expect("args").to_owned(),
            output: str_field(sub, "output").map(str::to_owned),
            internal: flag("internal"),
            polling: sub.get("polling").map(toml::Value::to_string),
            auto_wait: sub.get("auto_wait").map(toml::Value::to_string),
            stdin_json: flag("stdin_json"),
        };
        assert!(
            out.insert(name.clone(), entry).is_none(),
            "duplicate subcommand {name}"
        );
    }
    out
}

/// 선언해야 하는 하위 명령 전체. 별칭이나 빠진 명령이 있으면 시험이 실패한다.
const DECLARED: [&str; 8] = [
    "children",
    "kill",
    "launch",
    "notify-done",
    "parent",
    "spawn",
    "state",
    "tell",
];

#[test]
fn each_declared_command_reaches_its_fixed_host_method() {
    let declared = subcommands(&manifest());
    let names: Vec<&str> = declared.keys().map(String::as_str).collect();
    assert_eq!(
        names, DECLARED,
        "the declared subcommands are exactly these"
    );
    for (name, method, host_method) in COMMANDS {
        let ipc_method = &declared[name].ipc_method;
        assert_eq!(ipc_method, method, "{name}: ipc_method");
        // 선언이 가리키는 메서드를 분기에 넣어, 실제로 고정 대응의 호스트 메서드에 닿는지 본다.
        let reply = json!({ "from": host_method });
        let host = Recorder::ok(reply.clone());
        let got = dispatch(
            ipc_method,
            &json!({ "surface": 7, "child": 2 }),
            &host,
            &Translator::default(),
        )
        .unwrap_or_else(|e| panic!("{name}: {}", e.message));
        assert_eq!(got, reply, "{name}: reply");
        let calls = host.calls();
        assert_eq!(calls.len(), 1, "{name}: {calls:?}");
        assert_eq!(calls[0].0, host_method, "{name}: host method");
    }
    // 새 터미널을 여는 명령은 첫 호스트 호출로 구별한다.
    for (name, params, first) in [
        ("launch", json!({}), "workspace.create"),
        (
            "spawn",
            json!({ "surface": 7, "workspace": "w" }),
            "terminal.spawn",
        ),
        (
            "tell",
            json!({ "surface": 7, "message": "m" }),
            "terminal.tell",
        ),
        (
            "notify-done",
            json!({
                "caller_surface": 1,
                "target_surface": 7,
                "command": "tell",
                "event": "exit",
                "done_from": 1,
                "arm": 5,
            }),
            "hook.list",
        ),
    ] {
        let host = Recorder::ok(json!({ "id": 1, "surface_id": 2, "child_surface_id": 3 }));
        dispatch(
            &declared[name].ipc_method,
            &params,
            &host,
            &Translator::default(),
        )
        .unwrap_or_else(|e| panic!("{name}: {}", e.message));
        assert_eq!(host.calls()[0].0, first, "{name}: first host method");
    }
}

/// 인자 하나: (위치 인자인지, 타입, 플래그, 필수, path_kind, default).
type ArgDecl = (bool, String, String, bool, Option<String>, Option<String>);

/// 인자 그룹 하나의 인자 전부: 이름 → 선언. 위치 인자와 플래그를 함께 모은다.
fn group_args(manifest: &toml::Table, group: &str) -> BTreeMap<String, ArgDecl> {
    let table = the_cli(manifest)
        .get("arg_groups")
        .and_then(|g| g.get(group))
        .and_then(toml::Value::as_table)
        .unwrap_or_else(|| panic!("arg group {group}"));
    let mut out = BTreeMap::new();
    for (positional, key) in [(true, "positional"), (false, "flags")] {
        let Some(list) = table.get(key) else {
            continue;
        };
        for arg in list
            .as_array()
            .unwrap_or_else(|| panic!("{group}.{key} is a list"))
        {
            let arg = arg.as_table().expect("argument table");
            let name = str_field(arg, "name").expect("name").to_owned();
            let entry = (
                positional,
                str_field(arg, "type").expect("type").to_owned(),
                str_field(arg, "flag").unwrap_or_default().to_owned(),
                arg.get("required")
                    .and_then(toml::Value::as_bool)
                    .unwrap_or(false),
                str_field(arg, "path_kind").map(str::to_owned),
                arg.get("default").map(toml::Value::to_string),
            );
            assert!(
                out.insert(name.clone(), entry).is_none(),
                "{group}: duplicate argument {name}"
            );
        }
    }
    out
}

fn positional(kind: &str, required: bool) -> ArgDecl {
    (true, kind.to_owned(), String::new(), required, None, None)
}

fn flag(kind: &str, flag: &str, required: bool) -> ArgDecl {
    (
        false,
        kind.to_owned(),
        flag.to_owned(),
        required,
        None,
        None,
    )
}

fn dir_flag(flag: &str) -> ArgDecl {
    (
        false,
        "string".to_owned(),
        flag.to_owned(),
        false,
        Some("directory".to_owned()),
        None,
    )
}

/// 하위 명령 하나에 기대하는 IPC 메서드, 인자 그룹, 출력 형식, 내부 여부와 인자.
struct Expected {
    name: &'static str,
    ipc_method: &'static str,
    args: &'static str,
    output: Option<&'static str>,
    internal: bool,
    arguments: Vec<(&'static str, ArgDecl)>,
}

#[test]
fn the_arguments_and_output_of_each_command_are_fixed() {
    let manifest = manifest();
    let declared = subcommands(&manifest);
    // 대상 surface는 모두 선택이다. 필수로 바꾸면 인자 파싱이 먼저 실패해 호출자의
    // TASTY_SURFACE_ID 자동 채움이나 호스트의 단일 부모 선택에 닿지 못한다. 기본값도 두지 않는다.
    // CLI는 선언 기본값을 자동 채움보다 먼저 넣으므로, 자동 채움이 꺼진 호출자의 생략이 그 값이 된다.
    let surface = || ("surface", flag("u32", "--surface", false));
    let want = [
        Expected {
            name: "launch",
            ipc_method: "pi.launch",
            args: "launch_args",
            output: None,
            internal: false,
            arguments: vec![
                ("workspace", flag("string", "--workspace", false)),
                ("directory", dir_flag("--directory")),
                ("task", flag("string", "--task", false)),
            ],
        },
        Expected {
            name: "spawn",
            ipc_method: "pi.spawn",
            args: "spawn_args",
            output: None,
            internal: false,
            arguments: vec![
                surface(),
                ("workspace", flag("string", "--workspace", true)),
                ("pane", flag("u32", "--pane", false)),
                ("cwd", dir_flag("--cwd")),
                ("prompt", flag("string", "--prompt", false)),
                ("role", flag("string", "--role", false)),
                ("nickname", flag("string", "--nickname", false)),
            ],
        },
        Expected {
            name: "tell",
            ipc_method: "pi.tell",
            args: "tell_args",
            output: None,
            internal: false,
            arguments: vec![
                ("message", positional("string", true)),
                surface(),
                ("caller_surface", flag("u32", "--caller-surface", false)),
            ],
        },
        Expected {
            name: "notify-done",
            ipc_method: "pi.notify_done",
            args: "notify_done_args",
            output: None,
            internal: true,
            // 꼬리 셋은 필수다. 무장 id는 u32를 넘는다.
            arguments: vec![
                ("caller_surface", flag("u32", "--caller-surface", true)),
                ("target_surface", flag("u32", "--target-surface", true)),
                ("command", flag("string", "--command", true)),
                ("event", flag("string", "--event", true)),
                ("done_from", flag("i64", "--done-from", true)),
                ("arm", flag("i64", "--arm", true)),
            ],
        },
        Expected {
            name: "children",
            ipc_method: "pi.children",
            args: "children_args",
            output: Some("child_table"),
            internal: false,
            arguments: vec![surface(), ("format", flag("string", "--format", false))],
        },
        Expected {
            name: "parent",
            ipc_method: "pi.parent_of",
            args: "parent_args",
            output: None,
            internal: false,
            arguments: vec![surface()],
        },
        Expected {
            name: "state",
            ipc_method: "pi.state",
            args: "state_args",
            output: None,
            internal: false,
            arguments: vec![surface()],
        },
        Expected {
            name: "kill",
            ipc_method: "pi.kill",
            args: "kill_args",
            output: None,
            internal: false,
            arguments: vec![surface(), ("child", flag("u32", "--child", true))],
        },
    ];
    let mut covered: Vec<&str> = want.iter().map(|w| w.name).collect();
    covered.sort_unstable();
    assert_eq!(
        covered, DECLARED,
        "every declared command has an expectation"
    );
    for Expected {
        name,
        ipc_method,
        args,
        output,
        internal,
        arguments,
    } in want
    {
        // 그룹 이름도 직접 본다. 인자 모양이 같은 두 그룹을 맞바꾸면 인자 비교로는 못 잡고,
        // 호스트 CLI는 이 이름으로 도움말을 고른다. polling이 있으면 CLI가 같은 메서드를 끝 상태까지
        // 다시 부르고, stdin_json이 있으면 표준입력이 호출자 값을 먼저 넣으므로 모두 없어야 한다.
        assert_eq!(
            declared[name],
            SubDecl {
                ipc_method: ipc_method.to_owned(),
                args: args.to_owned(),
                output: output.map(str::to_owned),
                internal,
                polling: None,
                auto_wait: None,
                stdin_json: false,
            },
            "{name}"
        );
        let want_args: BTreeMap<String, ArgDecl> = arguments
            .into_iter()
            .map(|(n, a)| (n.to_owned(), a))
            .collect();
        assert_eq!(
            group_args(&manifest, args),
            want_args,
            "{name}: arguments of {args}"
        );
    }
}

/// 매니페스트가 선언한 훅 이벤트 이름.
fn declared_hook_events(manifest: &toml::Table) -> BTreeSet<String> {
    contributes(manifest)
        .get("hook_events")
        .and_then(toml::Value::as_array)
        .expect("[[contributes.hook_events]]")
        .iter()
        .map(|e| {
            e.get("key")
                .and_then(toml::Value::as_str)
                .expect("hook_events.key")
                .to_owned()
        })
        .collect()
}

/// 선언과 제품 상수를 각각 고정 집합에 대조한다. 서로만 비교하면 두 곳의 같은 오타가 통과한다.
/// 종료 이벤트는 호스트 내장이라 선언하지 않는다.
#[test]
fn the_declared_hook_events_and_the_group_events_are_the_fixed_names() {
    let fixed: BTreeSet<String> = ["pi-idle", "needs-input"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(declared_hook_events(&manifest()), fixed, "declared");
    let events = crate::notify::HOOK_EVENTS;
    let used: BTreeSet<String> = [events.idle, events.input]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(used, fixed, "used by the completion group");
    assert_eq!(events.exit, "process-exit");
}

/// 그룹이 만드는 훅 명령을 단어로 나눠 선언만으로 읽고, 읽은 값을 요청으로 바꾸면 같은 꼬리가 된다.
#[test]
fn a_hook_command_parses_with_the_declared_flags_back_into_the_same_tail() {
    use tasty_plugin_agent_common::completion_gate::{NoticeEvent, Tail};
    let manifest = manifest();
    let declared = subcommands(&manifest);
    let args = group_args(&manifest, &declared["notify-done"].args);
    let by_flag: BTreeMap<&str, (&str, &str)> = args
        .iter()
        .filter(|(_, a)| !a.0)
        .map(|(name, a)| (a.2.as_str(), (name.as_str(), a.1.as_str())))
        .collect();
    let tails = [
        (NoticeEvent::Idle, false),
        (NoticeEvent::Idle, true),
        (NoticeEvent::Input, false),
        (NoticeEvent::Exit, false),
    ];
    for kind in ["spawn", "tell"] {
        for (event, twice) in tails {
            let tail = Tail {
                event,
                done_from: 8,
                arm: 1_796_119_246_142_007,
                twice,
            };
            let command = format!(
                "{}{kind}{}",
                crate::notify::group_prefix(3, 9),
                tail.render()
            );
            let words: Vec<&str> = command.split_whitespace().collect();
            assert_eq!(&words[..3], ["tasty", "pi", "notify-done"], "{command}");
            assert_eq!(str_field(the_cli(&manifest), "name"), Some(words[1]));
            assert!(declared.contains_key(words[2]), "{command}");
            let mut params = serde_json::Map::new();
            for pair in words[3..].chunks(2) {
                let (name, kind) = by_flag
                    .get(pair[0])
                    .unwrap_or_else(|| panic!("undeclared flag {} in {command}", pair[0]));
                let value = match *kind {
                    "string" => json!(pair[1]),
                    _ => json!(pair[1].parse::<i64>().expect("integer")),
                };
                params.insert((*name).to_owned(), value);
            }
            let params = Value::Object(params);
            assert_eq!(Tail::of_params(&params), Some(tail), "{command}");
            assert_eq!(params["command"], json!(kind));
            assert_eq!(
                (
                    params["caller_surface"].clone(),
                    params["target_surface"].clone()
                ),
                (json!(3), json!(9))
            );
        }
    }
}
