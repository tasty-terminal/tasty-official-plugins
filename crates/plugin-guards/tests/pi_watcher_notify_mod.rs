//! Compares the pi extension's parent watcher with the Claude notify mod. Both read the
//! same notify log that Tasty writes, so the pi copy of the log reader must stay the
//! Claude mod's reader, character for character, and the pi headings must be the Claude
//! mod's texts in every built-in language. The TypeScript cannot call the Rust
//! translator, and a language missing there falls back to English.

use std::collections::{BTreeMap, BTreeSet};

const MOD_DIR: &str = "crates/tasty-plugin-claude/src/notify_mod/claude";
const PI_EXT_DIR: &str = "crates/tasty-plugin-pi/src/ext";

fn read(rel: &str) -> String {
    let path = plugin_guards::repo_root().join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The text of the item that starts with `opening` at the start of a line: up to the end
/// of that line for a one-line item, otherwise up to the first line that is `}` alone.
fn item(source: &str, opening: &str) -> String {
    let start = source
        .match_indices(opening)
        .map(|(at, _)| at)
        .find(|&at| at == 0 || source[..at].ends_with('\n'))
        .unwrap_or_else(|| panic!("`{opening}` not found at the start of a line"));
    let rest = &source[start..];
    let first_end = rest.find('\n').unwrap_or(rest.len());
    if rest[..first_end].trim_end().ends_with(';') {
        return rest[..first_end].to_string();
    }
    let end = rest
        .find("\n}\n")
        .unwrap_or_else(|| panic!("end of `{opening}` not found"));
    rest[..end + 2].to_string()
}

/// Entries of the object literal that `opening` starts, one `key: "text",` per line.
/// Any other form fails instead of being skipped.
fn object_entries(source: &str, opening: &str) -> BTreeMap<String, String> {
    let start = source
        .find(opening)
        .unwrap_or_else(|| panic!("`{opening}` not found"));
    let body = &source[start + opening.len()..];
    let end = body
        .find("};")
        .unwrap_or_else(|| panic!("end of `{opening}` not found"));
    let entries: BTreeMap<String, String> = body[..end]
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (key, value) = line
                .split_once(':')
                .unwrap_or_else(|| panic!("cannot read a line in `{opening}`: {line}"));
            let value = value
                .trim()
                .strip_suffix(',')
                .unwrap_or_else(|| panic!("cannot read a value in `{opening}`: {line}"));
            let text = ['"', '\'']
                .iter()
                .find_map(|q| value.strip_prefix(*q).and_then(|v| v.strip_suffix(*q)))
                .unwrap_or_else(|| panic!("cannot read a value in `{opening}`: {line}"));
            (key.trim_matches(['\'', '"']).to_string(), text.to_string())
        })
        .collect();
    assert!(!entries.is_empty(), "`{opening}` has no entries");
    entries
}

fn builtin() -> BTreeSet<String> {
    tasty_i18n::BUILTIN_CODES
        .iter()
        .map(std::string::ToString::to_string)
        .collect()
}

const HEADING_OBJECTS: [&str; 2] = ["const messages = {", "const queueMessages = {"];

#[test]
fn pi_watcher_headings_cover_every_builtin_language() {
    let file = format!("{PI_EXT_DIR}/messages.ts");
    let source = read(&file);
    for opening in HEADING_OBJECTS {
        let keys: BTreeSet<String> = object_entries(&source, opening).into_keys().collect();
        let want = builtin();
        assert_eq!(
            keys,
            want,
            "`{opening}` in {file} differs from BUILTIN_CODES. A missing language shows English without notice.\nmissing: {:?}\nextra: {:?}",
            want.difference(&keys).collect::<Vec<_>>(),
            keys.difference(&want).collect::<Vec<_>>()
        );
    }
}

/// The language names of the lines `assert.equal(<call>("<name>"),` in a test source.
fn asserted_languages(source: &str, call: &str) -> BTreeSet<String> {
    let prefix = format!("assert.equal({call}(\"");
    source
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix(prefix.as_str()))
        .map(|rest| {
            let (name, after) = rest
                .split_once('"')
                .unwrap_or_else(|| panic!("cannot read a language in `{call}`: {rest}"));
            assert!(
                after.starts_with("),"),
                "cannot read a language in `{call}`: {rest}"
            );
            name.to_string()
        })
        .collect()
}

#[test]
fn pi_watcher_heading_tests_expect_every_builtin_language() {
    let file = "crates/tasty-plugin-pi/tests/ext/messages.test.ts";
    let source = read(file);
    for call in ["heading", "queueHeading"] {
        let names = asserted_languages(&source, call);
        let want = builtin();
        assert_eq!(
            names,
            want,
            "the `{call}` assertions in {file} differ from BUILTIN_CODES.\nmissing: {:?}\nextra: {:?}",
            want.difference(&names).collect::<Vec<_>>(),
            names.difference(&want).collect::<Vec<_>>()
        );
    }
}

#[test]
fn the_language_reader_takes_only_whole_heading_calls() {
    let source = "  assert.equal(heading(\"en\"), EN);\n  assert.equal(queueHeading(\"ko\"), X);\n  assert.equal(heading(locale), EN);\n";
    assert_eq!(
        asserted_languages(source, "heading"),
        BTreeSet::from(["en".to_string()])
    );
    assert_eq!(
        asserted_languages(source, "queueHeading"),
        BTreeSet::from(["ko".to_string()])
    );
}

#[test]
fn pi_watcher_headings_match_the_claude_mod() {
    let pi = read(&format!("{PI_EXT_DIR}/messages.ts"));
    let claude = read(&format!("{MOD_DIR}/hooks/messages.ts"));
    for opening in HEADING_OBJECTS {
        assert_eq!(
            object_entries(&pi, opening),
            object_entries(&claude, opening),
            "`{opening}`: the pi headings differ from the Claude mod's"
        );
    }
}

#[test]
fn the_entry_reader_takes_both_quotes_and_colons_in_the_text() {
    let source = "const other = {\n  xx: 'no',\n};\nconst messages = {\n  en: 'a: b',\n  \"zh-Hans\": \"c's\",\n};\n";
    assert_eq!(
        object_entries(source, "const messages = {"),
        BTreeMap::from([
            ("en".to_string(), "a: b".to_string()),
            ("zh-Hans".to_string(), "c's".to_string()),
        ])
    );
}

#[test]
#[should_panic(expected = "cannot read a value")]
fn an_entry_without_a_quoted_text_fails_instead_of_being_skipped() {
    object_entries("const m = {\n  en: base,\n};\n", "const m = {");
}

const READER_ITEMS: [&str; 5] = [
    "export const MAX_READ =",
    "export const MAX_BATCH =",
    "export function retention(",
    "export function batch(",
    "export function position(",
];

#[test]
fn the_pi_watcher_reads_the_log_like_the_claude_mod() {
    let claude = read(&format!("{MOD_DIR}/hooks/reader.ts"));
    let pi = read(&format!("{PI_EXT_DIR}/reader.ts"));
    for opening in READER_ITEMS {
        let want = item(&claude, opening);
        let found = item(&pi, opening);
        assert_eq!(
            found, want,
            "`{opening}` in the pi reader differs from the Claude mod's"
        );
    }
}

#[test]
fn the_item_reader_takes_one_line_or_a_whole_function() {
    let source = "// export function a(\nexport const A = 1;\nexport function a(x: number): number {\n  if (x) {\n    return 1;\n  }\n  return 2;\n}\nexport function b() {\n}\n";
    assert_eq!(item(source, "export const A ="), "export const A = 1;");
    assert_eq!(
        item(source, "export function a("),
        "export function a(x: number): number {\n  if (x) {\n    return 1;\n  }\n  return 2;\n}"
    );
}

#[test]
#[should_panic(expected = "not found at the start of a line")]
fn a_missing_item_fails_instead_of_being_skipped() {
    item("const x = 1;\n", "export function retention(");
}
