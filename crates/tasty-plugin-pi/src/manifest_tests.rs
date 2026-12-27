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
const DECLARED: [&str; 12] = [
    "children",
    "hook",
    "install",
    "kill",
    "launch",
    "notify-done",
    "parent",
    "result",
    "spawn",
    "state",
    "tell",
    "uninstall",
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
            &crate::hook::Memory::default(),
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
            "surface.meta.get",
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
        (
            "hook",
            json!({ "event": "turn-start", "surface": 7, "gen": "0123456789abcdef", "ord": 1 }),
            "surface.meta.get",
        ),
    ] {
        let host = Recorder::ok(json!({ "id": 1, "surface_id": 2, "child_surface_id": 3 }));
        dispatch(
            &declared[name].ipc_method,
            &params,
            &host,
            &Translator::default(),
            &crate::hook::Memory::default(),
        )
        .unwrap_or_else(|e| panic!("{name}: {}", e.message));
        assert_eq!(host.calls()[0].0, first, "{name}: first host method");
    }
}

/// 인자 하나: (위치 인자인지, 타입, 플래그, 필수, path_kind, default, stdin_field).
type ArgDecl = (
    bool,
    String,
    String,
    bool,
    Option<String>,
    Option<String>,
    Option<String>,
);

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
                str_field(arg, "stdin_field").map(str::to_owned),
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
    (
        true,
        kind.to_owned(),
        String::new(),
        required,
        None,
        None,
        None,
    )
}

fn flag(kind: &str, flag: &str, required: bool) -> ArgDecl {
    (
        false,
        kind.to_owned(),
        flag.to_owned(),
        required,
        None,
        None,
        None,
    )
}

/// 표준입력 JSON의 `stdin_field` 키로도 채우는 선택 string 플래그.
fn stdin_flag(flag: &str, stdin_field: &str) -> ArgDecl {
    (
        false,
        "string".to_owned(),
        flag.to_owned(),
        false,
        None,
        None,
        Some(stdin_field.to_owned()),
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
    stdin_json: bool,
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
            stdin_json: false,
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
            stdin_json: false,
            arguments: vec![
                surface(),
                ("workspace", flag("string", "--workspace", true)),
                ("pane", flag("u32", "--pane", false)),
                ("cwd", dir_flag("--cwd")),
                ("prompt", flag("string", "--prompt", false)),
                ("role", flag("string", "--role", false)),
                ("nickname", flag("string", "--nickname", false)),
                ("model", flag("string", "--model", false)),
                ("effort", flag("string", "--effort", false)),
                ("context_window", flag("i64", "--context-window", false)),
            ],
        },
        Expected {
            name: "tell",
            ipc_method: "pi.tell",
            args: "tell_args",
            output: None,
            internal: false,
            stdin_json: false,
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
            stdin_json: false,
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
        // pi 확장이 부르는 상태 보고. 이벤트별 값은 표준입력 JSON에서 온다. aborted·running은 string이다.
        // bool이면 지정하지 않아도 false가 채워져 표준입력 값을 가린다. 보고 순번은 필수 i64다.
        Expected {
            name: "hook",
            ipc_method: "pi.hook",
            args: "hook_args",
            output: None,
            internal: true,
            stdin_json: true,
            arguments: vec![
                ("event", positional("string", true)),
                surface(),
                ("gen", flag("string", "--gen", false)),
                ("ord", flag("i64", "--ord", true)),
                ("session", stdin_flag("--session", "session_id")),
                ("reason", stdin_flag("--reason", "reason")),
                ("aborted", stdin_flag("--aborted", "aborted")),
                ("running", stdin_flag("--running", "running")),
                ("task_prompt", stdin_flag("--task-prompt", "task_prompt")),
                ("final_answer", stdin_flag("--final-answer", "final_answer")),
                ("turn_error", stdin_flag("--turn-error", "turn_error")),
            ],
        },
        Expected {
            name: "result",
            ipc_method: "pi.result",
            args: "result_args",
            output: None,
            internal: false,
            stdin_json: false,
            arguments: vec![("id", positional("string", false))],
        },
        Expected {
            name: "children",
            ipc_method: "pi.children",
            args: "children_args",
            output: Some("child_table"),
            internal: false,
            stdin_json: false,
            arguments: vec![surface(), ("format", flag("string", "--format", false))],
        },
        Expected {
            name: "parent",
            ipc_method: "pi.parent_of",
            args: "parent_args",
            output: None,
            internal: false,
            stdin_json: false,
            arguments: vec![surface()],
        },
        Expected {
            name: "state",
            ipc_method: "pi.state",
            args: "state_args",
            output: None,
            internal: false,
            stdin_json: false,
            arguments: vec![surface()],
        },
        // 설치 대상 agent dir은 선택이고 기본값이 없다. 이미 있는 폴더만 CLI가 넘긴다.
        Expected {
            name: "install",
            ipc_method: "pi.install",
            args: "install_args",
            output: None,
            internal: false,
            stdin_json: false,
            arguments: vec![("agent_dir", dir_flag("--agent-dir"))],
        },
        Expected {
            name: "uninstall",
            ipc_method: "pi.uninstall",
            args: "install_args",
            output: None,
            internal: false,
            stdin_json: false,
            arguments: vec![("agent_dir", dir_flag("--agent-dir"))],
        },
        Expected {
            name: "kill",
            ipc_method: "pi.kill",
            args: "kill_args",
            output: None,
            internal: false,
            stdin_json: false,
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
        stdin_json,
        arguments,
    } in want
    {
        // 그룹 이름도 직접 본다. 인자 모양이 같은 두 그룹을 맞바꾸면 인자 비교로는 못 잡고,
        // 호스트 CLI는 이 이름으로 도움말을 고른다. polling이 있으면 CLI가 같은 메서드를 끝 상태까지
        // 다시 부르므로 없어야 한다. stdin_json은 pi 확장이 부르는 hook에만 있다. 사람이 부르는 명령에
        // 있으면 표준입력이 호출자 값을 먼저 넣는다.
        assert_eq!(
            declared[name],
            SubDecl {
                ipc_method: ipc_method.to_owned(),
                args: args.to_owned(),
                output: output.map(str::to_owned),
                internal,
                polling: None,
                auto_wait: None,
                stdin_json,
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
                let value = typed(kind, pair[1]).expect("declared type");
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

/// 호스트 CLI처럼 선언 타입대로 값을 읽는다: u32는 u32, i64는 i64, string은 그대로. 읽지 못하면 None.
fn typed(kind: &str, raw: &str) -> Option<Value> {
    match kind {
        "u32" => raw.parse::<u32>().ok().map(Value::from),
        "i64" => raw.parse::<i64>().ok().map(Value::from),
        "string" => Some(json!(raw)),
        other => panic!("undeclared type {other}"),
    }
}

/// 호스트 CLI가 요청을 만드는 규칙을 매니페스트 선언만으로 흉내 낸다. argv의 값은 선언 타입대로 읽고, 표준입력
/// JSON은 비어 있는 인자만 채운다(찾는 키는 `stdin_field`, 없으면 인자 이름. 넣는 키는 인자 이름). 명시한
/// `--surface`는 같은 값의 `surface_id`로도 보충한다. 변환 실패는 그 플래그를 담은 Err다.
fn cli_request(
    manifest: &toml::Table,
    group: &str,
    positional: &[&str],
    flags: &[(&str, &str)],
    stdin: &Value,
) -> Result<Value, String> {
    let table = the_cli(manifest)
        .get("arg_groups")
        .and_then(|g| g.get(group))
        .and_then(toml::Value::as_table)
        .expect("arg group");
    let list = |key: &str| -> Vec<toml::Table> {
        table
            .get(key)
            .and_then(toml::Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_table().cloned()).collect())
            .unwrap_or_default()
    };
    let (pos, fl) = (list("positional"), list("flags"));
    let mut params = serde_json::Map::new();
    for (decl, raw) in pos.iter().zip(positional) {
        let name = str_field(decl, "name").expect("name");
        let kind = str_field(decl, "type").expect("type");
        params.insert(name.to_owned(), typed(kind, raw).ok_or(name.to_owned())?);
    }
    for (flag, raw) in flags {
        let decl = fl
            .iter()
            .find(|d| str_field(d, "flag") == Some(flag))
            .unwrap_or_else(|| panic!("undeclared flag {flag}"));
        let name = str_field(decl, "name").expect("name");
        let kind = str_field(decl, "type").expect("type");
        params.insert(name.to_owned(), typed(kind, raw).ok_or((*flag).to_owned())?);
    }
    for decl in pos.iter().chain(&fl) {
        let name = str_field(decl, "name").expect("name");
        if params.contains_key(name) {
            continue;
        }
        let key = str_field(decl, "stdin_field").unwrap_or(name);
        if let Some(v) = stdin.get(key).filter(|v| !v.is_null()) {
            let v = match str_field(decl, "type").expect("type") {
                "string" => v.clone(),
                kind => {
                    let raw = v.as_str().map_or_else(|| v.to_string(), str::to_owned);
                    typed(kind, &raw).ok_or(name.to_owned())?
                }
            };
            params.insert(name.to_owned(), v);
        }
    }
    if let Some(surface) = params.get("surface").cloned() {
        params.insert("surface_id".to_owned(), surface);
    }
    Ok(Value::Object(params))
}

/// 엔진은 헤드리스 PTY id 공간의 surface를 조회 전에 거절한다.
struct PtySpace(crate::hook_tests::ModelHost);

impl tasty_plugin_agent_common::host_call::HostCall for PtySpace {
    fn call(&self, method: &str, params: Value) -> Result<Value, tasty_plugin_sdk::PluginError> {
        if let Some(id) = params["surface_id"].as_u64()
            && id >= 0x8000_0000
        {
            let _ = self.0.call(method, params.clone());
            return Err(tasty_plugin_sdk::PluginError::HostCall {
                method: "call#1".to_owned(),
                message: format!("'surface_id' {id} is inside the headless PTY id space"),
                code: Some(-32602),
            });
        }
        self.0.call(method, params)
    }
}

fn hook_dispatch(
    host: &impl tasty_plugin_agent_common::host_call::HostCall,
    params: &Value,
) -> Result<Value, tasty_plugin_sdk::IpcMethodError> {
    dispatch(
        "pi.hook",
        params,
        host,
        &crate::hook_tests::en(),
        &crate::hook::Memory::default(),
    )
}

/// 확장이 보내는 argv와 표준입력을 매니페스트 선언대로 요청으로 바꿔 분기에 넣으면, 처리기가 같은 키를 읽는다.
#[test]
fn a_hook_report_built_from_the_declared_arguments_and_stdin_reaches_the_handler() {
    use crate::hook_tests::{G, ModelHost, S};
    let manifest = manifest();
    let s = S.to_string();
    let base = [("--surface", s.as_str()), ("--gen", G), ("--ord", "1")];
    // 표준입력의 session_id는 처리기의 session으로 간다.
    let stdin = json!({ "session_id": "U-1", "reason": "startup" });
    let req =
        cli_request(&manifest, "hook_args", &["session-start"], &base, &stdin).expect("request");
    assert_eq!(
        req,
        json!({
            "event": "session-start", "surface": S, "surface_id": S, "gen": G, "ord": 1,
            "session": "U-1", "reason": "startup",
        })
    );
    let host = ModelHost::new();
    let got = hook_dispatch(&host, &req).expect("handled");
    assert_eq!(
        got,
        json!({ "event": "session-start", "session_stored": true, "host_call_failures": 0 })
    );
    assert_eq!(host.meta("pi-session-id").as_deref(), Some("U-1"));
    // 명시한 플래그가 표준입력보다 앞선다.
    let mut flags = base.to_vec();
    flags.push(("--session", "F-2"));
    let req =
        cli_request(&manifest, "hook_args", &["session-start"], &flags, &stdin).expect("request");
    let host = ModelHost::new();
    hook_dispatch(&host, &req).expect("handled");
    assert_eq!(host.meta("pi-session-id").as_deref(), Some("F-2"));
    // 표준입력의 JSON bool과 플래그의 문자열을 모두 받는다.
    for (flags_extra, stdin, want) in [
        (vec![], json!({ "aborted": true }), true),
        (
            vec![("--aborted", "false")],
            json!({ "aborted": true }),
            false,
        ),
    ] {
        let mut flags = base.to_vec();
        flags.extend(flags_extra);
        let req =
            cli_request(&manifest, "hook_args", &["settled"], &flags, &stdin).expect("request");
        let host = ModelHost::new();
        let got = hook_dispatch(&host, &req).expect("handled");
        assert_eq!(got["aborted"], json!(want), "{req}");
    }
    // 보고 순번의 i64 경계: 최댓값은 CLI를 지나고, 하나 큰 값은 CLI가 거절한다.
    let max = [
        ("--surface", s.as_str()),
        ("--gen", G),
        ("--ord", "9223372036854775807"),
    ];
    let req = cli_request(&manifest, "hook_args", &["turn-start"], &max, &json!({})).expect("max");
    assert_eq!(req["ord"], json!(i64::MAX));
    let over = [
        ("--surface", s.as_str()),
        ("--gen", G),
        ("--ord", "9223372036854775808"),
    ];
    assert_eq!(
        cli_request(&manifest, "hook_args", &["turn-start"], &over, &json!({})),
        Err("--ord".to_owned())
    );
}

#[test]
fn task_turn_reports_from_stdin_pass_hook_validation_and_preserve_completion() {
    use crate::hook_tests::{G, ModelHost, S};
    let manifest = manifest();
    let host = ModelHost::new();
    let surface = S.to_string();
    let report = |event, generation, order, stdin| {
        let params = cli_request(
            &manifest,
            "hook_args",
            &[event],
            &[
                ("--surface", &surface),
                ("--gen", generation),
                ("--ord", order),
            ],
            &stdin,
        )
        .expect("stdin request");
        hook_dispatch(&host, &params)
    };

    report(
        "turn-start",
        G,
        "1",
        json!({ "task_prompt": "[tasty-task-attempt:a1]" }),
    )
    .unwrap();
    let settled = json!({ "aborted": false, "final_answer": "actual\nanswer" });
    assert_eq!(
        report("settled", "ffffffffffffffff", "2", settled.clone()).unwrap()["ignored"],
        "stale_generation"
    );
    report("settled", G, "2", settled.clone()).unwrap();
    assert_eq!(
        report("settled", G, "2", settled).unwrap()["ignored"],
        "stale_order"
    );
    report("turn-start", G, "3", json!({ "task_prompt": "" })).unwrap();
    report(
        "settled",
        G,
        "4",
        json!({ "aborted": false, "turn_error": "Pi turn failed" }),
    )
    .unwrap();
    report(
        "settled",
        G,
        "5",
        json!({ "aborted": true, "final_answer": "partial" }),
    )
    .unwrap();

    let calls = host.calls();
    let turns: Vec<_> = calls
        .iter()
        .filter(|(method, _)| method == "agent.task_turn_report")
        .map(|(_, params)| params.clone())
        .collect();
    assert_eq!(
        turns,
        [
            json!({ "provider": "pi", "surface_id": S, "event": "turn_started", "prompt_seen": true, "attempt_marker": "a1" }),
            json!({ "provider": "pi", "surface_id": S, "event": "turn_ended", "final_answer": "actual\nanswer" }),
            json!({ "provider": "pi", "surface_id": S, "event": "turn_started", "prompt_seen": true, "attempt_marker": null }),
            json!({ "provider": "pi", "surface_id": S, "event": "turn_ended", "error": "Pi turn failed" }),
            json!({ "provider": "pi", "surface_id": S, "event": "turn_ended", "error": "Pi turn was aborted" }),
        ]
    );
    assert_eq!(
        calls
            .iter()
            .filter(|(method, _)| method == "surface.completion")
            .count(),
        3
    );

    assert!(calls.windows(2).any(|pair| {
        pair[0].0 == "surface.completion" && pair[1].1["final_answer"] == "actual\nanswer"
    }));

    let err = report(
        "settled",
        G,
        "6",
        json!({
            "aborted": false, "final_answer": { "private": "must not be in the error" },
        }),
    )
    .unwrap_err();
    assert!(!err.message.contains("private"));
    assert_eq!(host.calls(), calls);
}

/// `--surface`의 세 경계: 호스트 surface id 공간, u32 최댓값(엔진이 거절), u32 밖(CLI가 거절).
#[test]
fn the_surface_of_a_hook_report_is_judged_at_three_boundaries() {
    use crate::hook_tests::{G, ModelHost};
    let manifest = manifest();
    let req_for = |surface: &str| {
        cli_request(
            &manifest,
            "hook_args",
            &["input-done"],
            &[
                ("--surface", surface),
                ("--gen", G),
                ("--ord", "1"),
                ("--running", "true"),
            ],
            &json!({}),
        )
    };
    let req = req_for("2147483647").expect("request");
    let host = ModelHost::new();
    host.put(2_147_483_647, "pi-gen", G);
    let got = hook_dispatch(&PtySpace(host), &req).expect("handled");
    assert_eq!(
        got,
        json!({ "event": "input-done", "host_call_failures": 0 })
    );

    let req = req_for("4294967295").expect("request");
    let host = PtySpace(ModelHost::new());
    let err = hook_dispatch(&host, &req).expect_err("engine refusal");
    assert_eq!(err.code, -32602);
    assert_eq!(
        err.message,
        "host call 'call#1' failed: 'surface_id' 4294967295 is inside the headless PTY id space"
    );
    assert_eq!(host.0.calls().len(), 1);

    assert_eq!(req_for("4294967296"), Err("--surface".to_owned()));
    let host = ModelHost::new();
    let mut direct = req_for("1").expect("request");
    direct["surface"] = json!(4_294_967_296u64);
    direct["surface_id"] = json!(4_294_967_296u64);
    assert_eq!(
        hook_dispatch(&host, &direct).expect_err("refused").code,
        -32602
    );
    assert!(host.calls().is_empty());
}

/// 훅 명령 꼬리의 i64 경계도 CLI 변환에서 나뉜다.
#[test]
fn the_tail_numbers_of_a_notify_done_command_pass_the_cli_up_to_the_i64_maximum() {
    let manifest = manifest();
    let flags = |n: &'static str| {
        vec![
            ("--caller-surface", "1"),
            ("--target-surface", "7"),
            ("--command", "tell"),
            ("--event", "idle"),
            ("--done-from", n),
            ("--arm", n),
        ]
    };
    let req = cli_request(
        &manifest,
        "notify_done_args",
        &[],
        &flags("9223372036854775807"),
        &json!({}),
    )
    .expect("max");
    assert_eq!(
        (req["done_from"].clone(), req["arm"].clone()),
        (json!(i64::MAX), json!(i64::MAX))
    );
    assert_eq!(
        cli_request(
            &manifest,
            "notify_done_args",
            &[],
            &flags("9223372036854775808"),
            &json!({})
        ),
        Err("--done-from".to_owned())
    );
    // 두 플래그는 따로 판정된다. 범위 안의 문턱 0과 범위 밖 무장 id, 그 반대.
    let pair = |done_from: &'static str, arm: &'static str| {
        let mut f = flags(done_from);
        f[5] = ("--arm", arm);
        cli_request(&manifest, "notify_done_args", &[], &f, &json!({}))
    };
    assert_eq!(pair("0", "9223372036854775808"), Err("--arm".to_owned()));
    assert_eq!(
        pair("9223372036854775808", "1"),
        Err("--done-from".to_owned())
    );
    let req = pair("0", "9223372036854775807").expect("both in range");
    assert_eq!(
        (req["done_from"].clone(), req["arm"].clone()),
        (json!(0), json!(i64::MAX))
    );
}

/// 완료 전략 하나: (id, priority, 기본 메서드, spec 표 전체).
fn strategies(manifest: &toml::Table) -> Vec<(String, i64, Vec<String>, toml::Table)> {
    contributes(manifest)
        .get("completion_strategy")
        .and_then(toml::Value::as_array)
        .expect("[[contributes.completion_strategy]]")
        .iter()
        .map(|s| {
            let s = s.as_table().expect("strategy table");
            let keys: BTreeSet<&str> = s.keys().map(String::as_str).collect();
            assert_eq!(
                keys,
                BTreeSet::from(["id", "priority", "default_for_methods", "spec"]),
                "{s:?}"
            );
            (
                str_field(s, "id").expect("id").to_owned(),
                s["priority"].as_integer().expect("priority"),
                s["default_for_methods"]
                    .as_array()
                    .expect("default_for_methods")
                    .iter()
                    .map(|m| m.as_str().expect("method").to_owned())
                    .collect(),
                s["spec"].as_table().expect("spec").clone(),
            )
        })
        .collect()
}

fn spec(target_key: &str) -> toml::Table {
    format!(
        r#"
kind = "poll"
poll_method = "pi.state"
map_from_response = {{ {target_key} = "surface" }}
state_field = "state"
terminal_states = ["idle", "needs_input"]
failure_states = ["exited"]
"#
    )
    .parse()
    .expect("spec literal")
}

/// spawn·tell을 기다리는 작업은 대상 pi의 상태를 pi.state로 묻고, idle이나 needs_input이면 끝나며 exited면
/// 실패한다.
#[test]
fn the_wait_strategies_poll_the_pi_state_of_the_child_or_the_told_surface() {
    let got = strategies(&manifest());
    assert_eq!(
        got,
        vec![
            (
                "spawn-wait".to_owned(),
                100,
                vec!["pi.spawn".to_owned()],
                spec("child_surface_id")
            ),
            (
                "tell-wait".to_owned(),
                100,
                vec!["pi.tell".to_owned()],
                spec("surface_id")
            ),
        ]
    );
}

/// 실제 spawn·tell 응답에서 전략의 map_from_response대로 옮긴 요청을 pi.state에 주면, 부모가 아니라 기다릴
/// 대상의 상태를 묻고 호스트 응답을 그대로 돌려준다.
#[test]
fn a_strategy_maps_the_real_spawn_and_tell_replies_to_a_state_query_of_the_target() {
    use crate::start_tests::ScriptHost;
    let manifest = manifest();
    let tr = crate::hook_tests::en();
    let spawn_host = ScriptHost::default().reply(
        "terminal.spawn",
        json!({ "child_surface_id": 9, "child_index": 2, "pane_id": 4, "workspace_id": 3 }),
    );
    let spawned = crate::start::handle_spawn(
        &spawn_host,
        &json!({ "surface": 1, "workspace": "w" }),
        &tr,
        &crate::start::OsFresh,
        &crate::hook::Memory::default(),
    )
    .expect("spawn");
    let tell_host = ScriptHost::default()
        .reply("terminal.state", json!({ "state": "idle" }))
        .reply("terminal.tell", json!({ "sent": true, "surface_id": 5 }));
    let told = crate::notify::handle_tell(
        &tell_host,
        &json!({ "surface": 5, "message": "m", "caller_surface": 1 }),
        &tr,
        &crate::hook::Memory::default(),
    )
    .expect("tell");
    for ((id, _, methods, spec), (reply, target)) in strategies(&manifest)
        .into_iter()
        .zip([(spawned, 9), (told, 5)])
    {
        let mut request = serde_json::Map::new();
        for (from, to) in spec["map_from_response"].as_table().expect("map") {
            let to = to.as_str().expect("target key");
            request.insert(to.to_owned(), reply[from.as_str()].clone());
        }
        let state = json!({ "surface_id": target, "state": "needs_input" });
        let host = Recorder::ok(state.clone());
        let got = dispatch(
            spec["poll_method"].as_str().expect("poll_method"),
            &Value::Object(request),
            &host,
            &Translator::default(),
            &crate::hook::Memory::default(),
        )
        .unwrap_or_else(|e| panic!("{id}: {}", e.message));
        assert_eq!(got, state, "{id}");
        assert_eq!(
            host.calls(),
            vec![("terminal.state".to_owned(), json!({ "surface": target }))],
            "{id} {methods:?}"
        );
    }
}

/// pi 대화를 읽는 선언. id_format이 uuid면 `--session-id`로 준 다른 형식의 세션에서 명령이 거절되고,
/// suppress_env_surface가 켜지면 pi 안에서 `--surface`를 생략한 명령이 부모를 잃는다.
#[test]
fn a_pi_conversation_is_read_as_a_caller_that_keeps_its_surface() {
    let manifest = manifest();
    let contributes = contributes(&manifest);
    let want: toml::Table = r#"
        requires_caller_context = ["codex"]
        [[caller_context]]
        provider = "pi"
        id_env = "PI_SESSION_ID"
        id_format = "text"
        id_field = "session_id"
        path_env = [{ env = "PI_CODING_AGENT_DIR", field = "agent_dir" }]
        executable = "pi"
        suppress_env_surface = false
    "#
    .parse()
    .unwrap();
    for key in ["requires_caller_context", "caller_context"] {
        assert_eq!(contributes.get(key), want.get(key), "{key}");
    }
}

/// 새 터미널이 물려받지 않을 pi 변수는 정확히 이 여섯이다. 사용자 설정과 AI_AGENT는 남긴다.
#[test]
fn a_new_terminal_drops_exactly_the_six_pi_variables() {
    let manifest = manifest();
    let strip = contributes(&manifest)
        .get("strip_inherited_env")
        .and_then(toml::Value::as_table)
        .expect("[contributes.strip_inherited_env]");
    let keys: Vec<&str> = strip.keys().map(String::as_str).collect();
    assert_eq!(keys, ["names"], "no prefixes or values");
    let names: BTreeSet<&str> = strip["names"]
        .as_array()
        .expect("names")
        .iter()
        .map(|n| n.as_str().expect("name"))
        .collect();
    assert_eq!(
        names,
        BTreeSet::from([
            "PI_CODING_AGENT",
            "PI_MODEL",
            "PI_PROVIDER",
            "PI_REASONING_LEVEL",
            "PI_SESSION_FILE",
            "PI_SESSION_ID",
        ])
    );
    assert_eq!(
        strip["names"].as_array().expect("names").len(),
        6,
        "no duplicates"
    );
    for kept in ["AI_AGENT", "PI_CODING_AGENT_DIR"] {
        assert!(!names.contains(kept), "{kept}");
    }
}
