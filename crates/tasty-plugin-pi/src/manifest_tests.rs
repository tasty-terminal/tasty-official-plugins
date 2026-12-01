//! 매니페스트와 실행 파일, 언어 파일이 같은 사실을 말하는지 본다.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::json;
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

/// 매니페스트의 하위 명령 전부: 이름 → (IPC 메서드, 인자 그룹, 출력 형식).
fn subcommands(manifest: &toml::Table) -> BTreeMap<String, (String, String, Option<String>)> {
    let subs = the_cli(manifest)
        .get("subcommands")
        .and_then(toml::Value::as_array)
        .expect("subcommands");
    let mut out = BTreeMap::new();
    for sub in subs {
        let sub = sub.as_table().expect("subcommand table");
        let name = str_field(sub, "name").expect("name").to_owned();
        let entry = (
            str_field(sub, "ipc_method").expect("ipc_method").to_owned(),
            str_field(sub, "args").expect("args").to_owned(),
            str_field(sub, "output").map(str::to_owned),
        );
        assert!(
            out.insert(name.clone(), entry).is_none(),
            "duplicate subcommand {name}"
        );
    }
    out
}

#[test]
fn each_declared_command_reaches_its_fixed_host_method() {
    let declared = subcommands(&manifest());
    let names: Vec<&str> = declared.keys().map(String::as_str).collect();
    let mut want: Vec<&str> = COMMANDS.iter().map(|c| c.0).collect();
    want.sort_unstable();
    assert_eq!(
        names, want,
        "the declared subcommands are exactly the fixed four"
    );
    for (name, method, host_method) in COMMANDS {
        let (ipc_method, _, _) = &declared[name];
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
}

/// 플래그 하나의 (타입, 플래그, 필수).
type FlagDecl = (String, String, bool);

/// 인자 그룹 하나의 플래그: 이름 → 선언. 위치 인자는 없어야 한다.
fn flags(manifest: &toml::Table, group: &str) -> BTreeMap<String, FlagDecl> {
    let table = the_cli(manifest)
        .get("arg_groups")
        .and_then(|g| g.get(group))
        .and_then(toml::Value::as_table)
        .unwrap_or_else(|| panic!("arg group {group}"));
    assert!(
        table.get("positional").is_none(),
        "{group} declares no positional argument"
    );
    let mut out = BTreeMap::new();
    for flag in table
        .get("flags")
        .and_then(toml::Value::as_array)
        .unwrap_or_else(|| panic!("{group}.flags"))
    {
        let flag = flag.as_table().expect("flag table");
        let name = str_field(flag, "name").expect("name").to_owned();
        let entry = (
            str_field(flag, "type").expect("type").to_owned(),
            str_field(flag, "flag").expect("flag").to_owned(),
            flag.get("required")
                .and_then(toml::Value::as_bool)
                .unwrap_or(false),
        );
        assert!(
            out.insert(name.clone(), entry).is_none(),
            "{group}: duplicate flag {name}"
        );
    }
    out
}

fn flag(kind: &str, flag: &str, required: bool) -> FlagDecl {
    (kind.to_owned(), flag.to_owned(), required)
}

/// 하위 명령 하나에 기대하는 IPC 메서드, 인자 그룹, 출력 형식과 플래그.
struct Expected {
    name: &'static str,
    ipc_method: &'static str,
    args: &'static str,
    output: Option<&'static str>,
    flags: Vec<(String, FlagDecl)>,
}

#[test]
fn the_arguments_and_output_of_each_command_are_fixed() {
    let manifest = manifest();
    let declared = subcommands(&manifest);
    // 대상 surface는 모두 선택이다. 필수로 바꾸면 인자 파싱이 먼저 실패해 호출자의
    // TASTY_SURFACE_ID 자동 채움이나 호스트의 단일 부모 선택에 닿지 못한다.
    let surface = || ("surface".to_owned(), flag("u32", "--surface", false));
    let want = [
        Expected {
            name: "children",
            ipc_method: "pi.children",
            args: "children_args",
            output: Some("child_table"),
            flags: vec![
                surface(),
                ("format".to_owned(), flag("string", "--format", false)),
            ],
        },
        Expected {
            name: "parent",
            ipc_method: "pi.parent_of",
            args: "parent_args",
            output: None,
            flags: vec![surface()],
        },
        Expected {
            name: "state",
            ipc_method: "pi.state",
            args: "state_args",
            output: None,
            flags: vec![surface()],
        },
        Expected {
            name: "kill",
            ipc_method: "pi.kill",
            args: "kill_args",
            output: None,
            flags: vec![
                surface(),
                ("child".to_owned(), flag("u32", "--child", true)),
            ],
        },
    ];
    for Expected {
        name,
        ipc_method,
        args,
        output,
        flags: want_flags,
    } in want
    {
        let (got_method, group, got_output) = &declared[name];
        // 그룹 이름도 직접 본다. 플래그 모양이 같은 두 그룹을 맞바꾸면 플래그 비교로는 못 잡고,
        // 호스트 CLI는 이 이름으로 도움말을 고른다.
        assert_eq!(
            (name, got_method.as_str(), group.as_str()),
            (name, ipc_method, args),
            "{name}: (name, ipc_method, args)"
        );
        assert_eq!(got_output.as_deref(), output, "{name}: output");
        let want_flags: BTreeMap<_, _> = want_flags.into_iter().collect();
        assert_eq!(
            flags(&manifest, group),
            want_flags,
            "{name}: flags of {group}"
        );
    }
}
