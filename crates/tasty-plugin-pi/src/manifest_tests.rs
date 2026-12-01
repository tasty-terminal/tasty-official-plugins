//! 매니페스트와 실행 파일, 언어 파일이 같은 사실을 말하는지 본다.

use std::path::{Path, PathBuf};

use tasty_plugin_sdk::Plugin;

use crate::PiPlugin;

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
    let plugin = PiPlugin;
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

#[test]
fn no_command_is_declared_yet() {
    let manifest = manifest();
    let cli = contributes(&manifest)
        .get("cli")
        .and_then(toml::Value::as_array)
        .map_or(0, Vec::len);
    assert_eq!(cli, 0, "this version declares no [[contributes.cli]]");
}
