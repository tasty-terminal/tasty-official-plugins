//! pi 확장 소스(TS)가 처리기·매니페스트·실행 줄과 같은 이름을 쓰는지 본다.
//!
//! TS에서 읽는 값은 한 줄에 한 항목인 고정 형식이다. 형식이 바뀌어 읽지 못하면 건너뛰지 않고 실패한다.

use std::collections::BTreeSet;
use std::path::Path;

use crate::ext::EXT_FILES;
use crate::hook;
use crate::start::{CONTEXT_WINDOW_FLAG, GENERATION_ENV};

fn source(name: &str) -> &'static str {
    EXT_FILES
        .iter()
        .find(|(file, _)| *file == name)
        .map(|(_, text)| *text)
        .unwrap_or_else(|| panic!("{name} is not in EXT_FILES"))
}

fn report() -> &'static str {
    source("report.ts")
}

/// `opening`이 여는 객체 리터럴의 값. 줄마다 `key: "value",` 하나만 읽는다.
fn object_values(source: &str, opening: &str) -> Vec<String> {
    let start = source
        .find(opening)
        .unwrap_or_else(|| panic!("`{opening}` not found"));
    let body = &source[start + opening.len()..];
    let end = body
        .find("};")
        .unwrap_or_else(|| panic!("end of `{opening}` not found"));
    let values: Vec<String> = body[..end]
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (_, value) = line
                .split_once(':')
                .unwrap_or_else(|| panic!("cannot read a line in `{opening}`: {line}"));
            let value = value.trim();
            value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix("\","))
                .unwrap_or_else(|| panic!("cannot read a value in `{opening}`: {line}"))
                .to_owned()
        })
        .collect();
    assert!(!values.is_empty(), "`{opening}` has no entries");
    values
}

/// 모든 TS 파일에서 `"--`로 시작하는 문자열 리터럴.
fn flag_literals() -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for (_, text) in EXT_FILES {
        for (at, _) in text.match_indices("\"--") {
            let rest = &text[at + 1..];
            let end = rest.find('"').expect("closed flag literal");
            found.insert(rest[..end].to_owned());
        }
    }
    assert!(!found.is_empty(), "no flag literal found");
    found
}

fn hook_flags() -> Vec<toml::Table> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tasty-plugin.toml");
    let text = std::fs::read_to_string(&path).expect("manifest");
    let manifest: toml::Table = text.parse().expect("manifest parses");
    manifest["contributes"]["cli"][0]["arg_groups"]["hook_args"]["flags"]
        .as_array()
        .expect("hook_args flags")
        .iter()
        .map(|f| f.as_table().expect("flag table").clone())
        .collect()
}

fn str_of<'a>(table: &'a toml::Table, key: &str) -> Option<&'a str> {
    table.get(key).and_then(toml::Value::as_str)
}

#[test]
fn the_extension_files_are_every_non_test_file_under_src_ext() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ext");
    let on_disk: BTreeSet<String> = std::fs::read_dir(&dir)
        .expect("src/ext")
        .map(|e| e.expect("entry").file_name().into_string().expect("utf-8"))
        .collect();
    let listed: BTreeSet<String> = EXT_FILES.iter().map(|(n, _)| (*n).to_owned()).collect();
    assert_eq!(listed.len(), EXT_FILES.len(), "a file is listed twice");
    assert_eq!(listed, on_disk);
    for name in &listed {
        assert!(!name.contains(".test."), "test file {name} is shipped");
    }
    for (name, text) in EXT_FILES {
        let disk = std::fs::read_to_string(dir.join(name)).expect("file");
        assert_eq!(*text, disk, "{name}");
    }
}

#[test]
fn the_extension_sends_the_hook_events_of_the_handler() {
    let sent = object_values(report(), "export const HOOK_EVENTS = {");
    let sent_set: BTreeSet<&str> = sent.iter().map(String::as_str).collect();
    let handled: BTreeSet<&str> = hook::event_names().collect();
    assert_eq!(
        sent.len(),
        sent_set.len(),
        "an event is sent for two pi events"
    );
    assert_eq!(sent_set, handled);
}

#[test]
fn the_extension_stdin_keys_are_the_manifest_stdin_fields() {
    let keys: BTreeSet<String> = object_values(report(), "export const STDIN_KEYS = {")
        .into_iter()
        .collect();
    let fields: BTreeSet<String> = hook_flags()
        .iter()
        .filter_map(|f| str_of(f, "stdin_field").map(str::to_owned))
        .collect();
    assert_eq!(keys, fields);
}

#[test]
fn the_extension_flags_are_the_manifest_hook_flags() {
    let declared: BTreeSet<String> = hook_flags()
        .iter()
        .filter(|f| str_of(f, "stdin_field").is_none())
        .map(|f| str_of(f, "flag").expect("flag").to_owned())
        .collect();
    assert_eq!(flag_literals(), declared);
}

#[test]
fn the_extension_reads_the_generation_variable_the_start_line_sets() {
    let opening = "export const GENERATION_ENV = \"";
    let start = report()
        .find(opening)
        .unwrap_or_else(|| panic!("`{opening}` not found"))
        + opening.len();
    let rest = &report()[start..];
    let name = &rest[..rest.find("\";").expect("end of GENERATION_ENV")];
    assert_eq!(name, GENERATION_ENV);
}

#[test]
fn the_extension_registers_the_context_window_flag_the_spawn_line_sets() {
    let flag = CONTEXT_WINDOW_FLAG.strip_prefix("--").unwrap();
    assert!(source("context.ts").contains(&format!("CONTEXT_WINDOW_FLAG = \"{flag}\";")));
    assert!(source("index.ts").contains("pi.registerFlag(CONTEXT_WINDOW_FLAG,"));
}

#[test]
fn the_extension_imports_only_node_modules_and_its_own_files() {
    let mut runtime = 0;
    for (file, text) in EXT_FILES {
        assert!(!text.contains("require("), "{file} calls require");
        assert!(!text.contains("import("), "{file} imports at run time");
        for line in text.lines().map(str::trim) {
            let is_import = line.starts_with("import ")
                || (line.starts_with("export ") && line.contains(" from "));
            if !is_import || line.starts_with("import type ") {
                continue;
            }
            let (_, spec) = line
                .rsplit_once(" from \"")
                .unwrap_or_else(|| panic!("cannot read an import in {file}: {line}"));
            let spec = spec.trim_end_matches("\";");
            assert!(
                spec.starts_with("node:") || spec.starts_with("./"),
                "{file} imports {spec} at run time"
            );
            runtime += 1;
        }
    }
    assert!(runtime > 0, "no run-time import found");
}
