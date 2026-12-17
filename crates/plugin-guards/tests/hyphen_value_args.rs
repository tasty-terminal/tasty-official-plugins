//! The agent CLI arguments that take a sentence the user wrote (the first
//! task or prompt, the text added to a restart notice, a message to send) accept values
//! that start with `-`, and no other argument of any plugin manifest does.
//!
//! Each manifest is loaded with tasty's manifest loader, which also validates it: the
//! loader rejects `allow_hyphen_values` on a bool argument, and a positional argument
//! that turns it on requires every value flag of its group to turn it on too. The
//! arguments that turn it on are then compared with [`EXPECTED`] both ways. The parser
//! drops unknown fields, so a misspelled field name is caught here as a missing entry.

use std::collections::BTreeSet;
use std::path::Path;

use plugin_guards::plugin_crates;
use tasty_plugin_manifest::Manifest;

/// (plugin crate, arg group, argument) that set `allow_hyphen_values = true`.
///
/// The tell groups take the message as a positional argument, so their `surface` and
/// `caller_surface` flags turn it on too, as the loader requires. The broadcast groups
/// stay off: turning on their text would also turn on `--role` and `--workspace`, and
/// a call that leaves out one of those values would then reach more children.
const EXPECTED: &[(&str, &str, &str)] = &[
    ("tasty-plugin-claude", "launch_args", "task"),
    ("tasty-plugin-claude", "spawn_args", "prompt"),
    ("tasty-plugin-claude", "respawn_args", "prompt"),
    ("tasty-plugin-claude", "reboot_args", "prompt"),
    ("tasty-plugin-claude", "child_profile_args", "prompt"),
    ("tasty-plugin-claude", "tell_args", "message"),
    ("tasty-plugin-claude", "tell_args", "surface"),
    ("tasty-plugin-claude", "tell_args", "caller_surface"),
    ("tasty-plugin-codex", "launch_args", "task"),
    ("tasty-plugin-codex", "spawn_args", "prompt"),
    ("tasty-plugin-codex", "respawn_args", "prompt"),
    ("tasty-plugin-codex", "reboot_args", "prompt"),
    ("tasty-plugin-codex", "tell_args", "message"),
    ("tasty-plugin-codex", "tell_args", "surface"),
    ("tasty-plugin-codex", "tell_args", "caller_surface"),
    ("tasty-plugin-omp", "launch_args", "task"),
    ("tasty-plugin-omp", "spawn_args", "prompt"),
    ("tasty-plugin-omp", "tell_args", "message"),
    ("tasty-plugin-omp", "tell_args", "surface"),
    ("tasty-plugin-omp", "tell_args", "caller_surface"),
    ("tasty-plugin-opencode", "launch_args", "task"),
    ("tasty-plugin-opencode", "spawn_args", "prompt"),
    ("tasty-plugin-opencode", "tell_args", "message"),
    ("tasty-plugin-opencode", "tell_args", "surface"),
    ("tasty-plugin-opencode", "tell_args", "caller_surface"),
    ("tasty-plugin-pi", "launch_args", "task"),
    ("tasty-plugin-pi", "spawn_args", "prompt"),
    ("tasty-plugin-pi", "tell_args", "message"),
    ("tasty-plugin-pi", "tell_args", "surface"),
    ("tasty-plugin-pi", "tell_args", "caller_surface"),
];

/// Plugin manifests: 9 measured on 2026-12-10 at 0563835.
const MIN_MANIFESTS: usize = 9;

/// The (plugin, group, argument) triples of the manifest in `dir` that turn the field on.
fn opted_args(plugin: &str, dir: &Path) -> BTreeSet<(String, String, String)> {
    let manifest = Manifest::load(dir).unwrap_or_else(|e| panic!("{plugin}: {e:#}"));
    let mut out = BTreeSet::new();
    for cli in &manifest.contributes.cli {
        for (group, args) in &cli.arg_groups {
            for arg in args.positional.iter().chain(&args.flags) {
                if arg.allow_hyphen_values {
                    out.insert((plugin.to_owned(), group.clone(), arg.name.clone()));
                }
            }
        }
    }
    out
}

#[test]
fn sentence_args_take_dash_leading_values() {
    let plugins = plugin_crates();
    assert!(
        plugins.len() >= MIN_MANIFESTS,
        "found {} plugin manifests (floor {MIN_MANIFESTS})",
        plugins.len()
    );
    let names: BTreeSet<&str> = plugins.iter().map(|(name, _)| name.as_str()).collect();
    for (plugin, _, _) in EXPECTED {
        assert!(names.contains(plugin), "{plugin} has no manifest");
    }
    let found: BTreeSet<(String, String, String)> = plugins
        .iter()
        .flat_map(|(name, dir)| opted_args(name, dir))
        .collect();
    let expected: BTreeSet<(String, String, String)> = EXPECTED
        .iter()
        .map(|(p, g, a)| ((*p).to_owned(), (*g).to_owned(), (*a).to_owned()))
        .collect();
    let missing: Vec<_> = expected.difference(&found).collect();
    let extra: Vec<_> = found.difference(&expected).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "allow_hyphen_values differs from the expected arguments.\n missing (expected on, \
         found off or misspelled): {missing:?}\n extra (found on, not expected): {extra:?}"
    );
}
