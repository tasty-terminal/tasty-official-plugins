//! Compares the pi extension's parent watcher with the Claude notify mod. Both read the
//! same notify log that Tasty writes, so the pi copy of the log reader must stay the
//! Claude mod's reader, character for character.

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
