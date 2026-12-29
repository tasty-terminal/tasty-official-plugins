//! The help of every plugin CLI command says what the command prints.
//!
//! The host shows the `description` of a manifest subcommand as the help of the command and,
//! whole, as its line in the command lists. So the note is the last sentences of the
//! description, on the same line: `Output: JSON object; ...` in English, and the label of
//! the language in a translation. For every subcommand:
//!
//! - `no note` / `N notes`: the text does not have the label of its language exactly once.
//! - `line break`: the text would break the command lists.
//!
//! The manifest text and the value of each built-in language are checked. That the English
//! value equals the manifest text is checked in `manifest_cli_catalog_keys`. Whether a note
//! matches what the command really prints is not checked: read the handler of its
//! `ipc_method` when the note or the response changes.

use std::path::Path;

use plugin_guards::{MANIFEST_NAME, plugin_crates};
use tasty_i18n::BUILTIN_CODES;

/// Manifests with a CLI: 9 measured on 2026-12-29 at fd6ad1e.
const MIN_MANIFESTS: usize = 7;

/// Subcommands: 123 measured on 2026-12-29 at fd6ad1e.
const MIN_SUBCOMMANDS: usize = 100;

/// The label that starts the note. The colon is ASCII in every language.
fn label(code: &str) -> &'static str {
    match code {
        "en" => "Output: ",
        "ko" => "출력: ",
        "ja" => "出力: ",
        "zh-Hans" => "输出: ",
        other => panic!("no output label for the language {other}; add one"),
    }
}

/// What is wrong with one text, or nothing.
fn check_text(at: &str, code: &str, text: &str, out: &mut Vec<String>) {
    let label = label(code);
    match text.matches(label).count() {
        0 => out.push(format!("  {at}: no note ({label:?})")),
        1 => {}
        n => out.push(format!("  {at}: {n} notes ({label:?})")),
    }
    if text.contains(['\n', '\r']) {
        out.push(format!("  {at}: line break"));
    }
}

/// The subcommand count and diagnostics of the plugin manifest in `dir`.
fn check_manifest(dir: &Path) -> (usize, Vec<String>) {
    let path = dir.join(MANIFEST_NAME);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
        .replace("\r\n", "\n");
    let manifest: tasty_plugin_manifest::Manifest =
        toml::from_str(&text).unwrap_or_else(|e| panic!("cannot parse {}: {e}", path.display()));
    let lang_dir = dir.join(&manifest.lang_dir);
    let catalogs: Vec<_> = BUILTIN_CODES
        .iter()
        .map(|code| {
            (
                *code,
                tasty_i18n::plugin_catalog::load(&lang_dir, code, &manifest.id, None),
            )
        })
        .collect();
    let mut count = 0;
    let mut out = Vec::new();
    for cli in &manifest.contributes.cli {
        for sub in &cli.subcommands {
            count += 1;
            let at = format!("{} {}", cli.name, sub.name);
            let description = sub.description.as_deref().unwrap_or_default();
            check_text(&at, "en", description, &mut out);
            // A missing key is reported by manifest_cli_catalog_keys.
            let Some(key) = &sub.description_i18n_key else {
                continue;
            };
            for (code, catalog) in &catalogs {
                let value = catalog.get(key).map(String::as_str).unwrap_or_default();
                check_text(&format!("{at} [{code}]"), code, value, &mut out);
            }
        }
    }
    (count, out)
}

#[test]
fn every_plugin_command_states_its_output() {
    let (mut manifests, mut subcommands) = (0, 0);
    let mut found = Vec::new();
    for (_, dir) in &plugin_crates() {
        let (count, diagnostics) = check_manifest(dir);
        manifests += usize::from(count > 0);
        subcommands += count;
        found.extend(diagnostics);
    }
    assert!(
        manifests >= MIN_MANIFESTS && subcommands >= MIN_SUBCOMMANDS,
        "read {subcommands} subcommands in {manifests} manifests (floors {MIN_SUBCOMMANDS} and \
         {MIN_MANIFESTS}). Check the manifest reader. If the CLI really shrank, update the \
         floor with the new measurement."
    );
    assert!(
        found.is_empty(),
        "{} plugin command help texts without a proper output note. End the description with \
         the format and the fields other commands take, on the same line, in every \
         language:\n{}",
        found.len(),
        found.join("\n")
    );
}

/// Diagnostics of a synthetic plugin with one command and these en and ko texts.
fn diagnostics_of(en: &str, ko: &str) -> Vec<String> {
    let dir = tasty_doc_guards::temp_scratch::Scratch::new("manifest-cli-output-note");
    let root = dir.path();
    let manifest = format!(
        "manifest_version = 1
id = \"com.example.x\"
name = \"X\"
version = \"0.0.0\"
api_version = \"1\"

[entry]
type = \"process\"
command = \"x\"

[[contributes.cli]]
name = \"x\"
subcommands = [
    {{ name = \"a\", ipc_method = \"x.a\", args = \"g\", description = \"{en}\", description_i18n_key = \"x.a\" }},
]
"
    );
    std::fs::write(root.join(MANIFEST_NAME), manifest).expect("write manifest");
    std::fs::create_dir_all(root.join("lang")).expect("mkdir lang");
    for (code, text) in [
        ("en", en),
        ("ko", ko),
        ("ja", "A。出力: なし。"),
        ("zh-Hans", "A。输出: 无。"),
    ] {
        std::fs::write(
            root.join("lang").join(format!("{code}.toml")),
            format!("[x]\na = \"{text}\"\n"),
        )
        .expect("write lang");
    }
    let (count, found) = check_manifest(root);
    assert_eq!(count, 1);
    found
}

#[test]
fn a_note_in_every_language_passes() {
    let found = diagnostics_of("A. Output: none.", "A. 출력: 없음.");
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn a_description_without_a_note_is_reported() {
    assert_eq!(
        diagnostics_of("A", "A. 출력: 없음."),
        [
            "  x a: no note (\"Output: \")",
            "  x a [en]: no note (\"Output: \")"
        ]
    );
}

/// The English label in a translation does not count, nor does a full-width colon.
#[test]
fn a_translation_without_its_own_label_is_reported() {
    for ko in ["A", "A. Output: none.", "A. 출력：없음."] {
        assert_eq!(
            diagnostics_of("A. Output: none.", ko),
            ["  x a [ko]: no note (\"출력: \")"],
            "{ko}"
        );
    }
}

#[test]
fn a_second_note_is_reported() {
    let found = diagnostics_of("A. Output: none. Output: none.", "A. 출력: 없음.");
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.iter().all(|d| d.contains("2 notes")), "{found:?}");
}

#[test]
fn a_line_break_is_reported() {
    assert_eq!(
        diagnostics_of("A. Output: none.", "A.\\n\\n출력: 없음."),
        ["  x a [ko]: line break"]
    );
}
