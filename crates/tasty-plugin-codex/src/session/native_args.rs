//! Parse interactive native launches without reinterpreting prompts as shell code.

#[derive(Debug, Default, PartialEq)]
pub(crate) struct NativeArgs {
    pub explicit_resume: Option<String>,
    pub tui: Vec<String>,
    pub policy: Vec<String>,
    pub restore: Vec<String>,
}

/// Subcommands handed to the native CLI: the base names of `codex --help` Commands except
/// `resume` (intercepted) and `fork` (refused), plus the alias `e`. A first
/// positional token is a subcommand only when it equals one of these names.
pub(crate) const NATIVE_COMMANDS: &[&str] = &[
    "agents",
    "exec",
    "e",
    "review",
    "login",
    "logout",
    "mcp",
    "plugin",
    "app-server",
    "remote-control",
    "completion",
    "update",
    "doctor",
    "sandbox",
    "debug",
    "queue",
    "archive",
    "delete",
    "migrate-rollouts",
    "migrate-nfs-db",
    "unarchive",
    "exec-server",
    "features",
    "help",
];

/// Options that leave the whole invocation to the native CLI. `parse` returns at the option
/// and never reads the token after it.
pub(crate) const HANDOVER_OPTIONS: &[&str] = &[
    "--help",
    "-h",
    "--version",
    "-V",
    "--remote",
    "--remote-auth-token-env",
];

const APPROVAL: &str = "-a";
const SANDBOX: &str = "-s";
const MODEL: &str = "-m";
const CD: &str = "-C";

/// Policy and model options that take one value: each accepted name and the short name it
/// is recorded under.
pub(crate) const POLICY_OPTIONS: &[(&str, &str)] = &[
    (APPROVAL, APPROVAL),
    ("--ask-for-approval", APPROVAL),
    (SANDBOX, SANDBOX),
    ("--sandbox", SANDBOX),
    (MODEL, MODEL),
    ("--model", MODEL),
];

/// The option that turns off approvals and the sandbox. No value.
pub(crate) const BYPASS_OPTION: &str = "--dangerously-bypass-approvals-and-sandbox";

/// Options of `codex resume` that take no value. Kept only after `resume`.
pub(crate) const RESUME_ONLY_FLAGS: &[&str] = &["--last", "--all", "--include-non-interactive"];

/// TUI options that take no value and are replayed on restore.
pub(crate) const TUI_FLAGS: &[&str] = &["--no-alt-screen", "--search"];

/// Working directory options that take one value, recorded as an absolute path under `-C`.
pub(crate) const CD_OPTIONS: &[&str] = &[CD, "--cd"];

/// Options before the subcommand that take one value (`codex --help` Options, codex-cli 0.177.3).
pub(crate) const ONE_VALUE_OPTIONS: &[&str] = &[
    "-c",
    "--config",
    "--enable",
    "--disable",
    "--local-provider",
    "-p",
    "--profile",
    "--add-dir",
    "--env",
];

/// Options before the subcommand that take no value (`codex --help` Options, codex-cli 0.177.3).
pub(crate) const FLAG_OPTIONS: &[&str] = &[
    "--strict-config",
    "--oss",
    "--approve-for-me",
    "--dangerously-bypass-hook-trust",
    "--worktree",
    "--no-daemon",
    "--cloud",
];

fn unsupported(key: &str) -> String {
    format!("Tasty cannot preserve the interactive option {key}")
}

/// None leaves utility commands and explicit remote connections to the native CLI.
/// Unsupported interactive options fail visibly instead of silently losing their semantics.
/// An unsupported option whose value count is known is skipped and remembered, so a
/// subcommand after it still goes to the native CLI without a warning. Otherwise the first
/// remembered warning is returned, ahead of any later failure.
pub(crate) fn parse(args: &[String]) -> Result<Option<NativeArgs>, String> {
    let mut warning: Option<String> = None;
    let fail = |warning: &Option<String>, error: String| Err(warning.clone().unwrap_or(error));
    let mut out = NativeArgs::default();
    let mut positional = false;
    let mut resume = false;
    let mut first_resume_arg = false;
    let mut has_position = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if first_resume_arg && (positional || !arg.starts_with('-')) {
            first_resume_arg = false;
            if crate::ids::is_uuid(arg) {
                out.explicit_resume = Some(arg.to_ascii_lowercase());
            }
        }
        if positional {
            out.tui.push(arg.clone());
            i += 1;
            continue;
        }
        // Only options carry an inline value. A positional token is compared whole, as codex does.
        let (key, inline) = if arg.starts_with('-') {
            arg.split_once('=')
                .map_or((arg.as_str(), None), |(k, v)| (k, Some(v)))
        } else {
            (arg.as_str(), None)
        };
        if HANDOVER_OPTIONS.contains(&key) || (!has_position && NATIVE_COMMANDS.contains(&key)) {
            return Ok(None);
        }
        if !has_position && key == "resume" {
            has_position = true;
            resume = true;
            first_resume_arg = true;
            out.tui.push(arg.clone());
            i += 1;
            continue;
        }
        if key == "--" {
            positional = true;
            out.tui.push(arg.clone());
            i += 1;
            continue;
        }
        let policy = POLICY_OPTIONS
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, canonical)| *canonical);
        if let Some(canonical) = policy {
            let value = if let Some(value) = inline {
                value.to_owned()
            } else {
                i += 1;
                match args.get(i) {
                    Some(value) => value.clone(),
                    None => return fail(&warning, format!("missing value after {key}")),
                }
            };
            if canonical == MODEL {
                out.tui.extend([canonical.to_owned(), value.clone()]);
            }
            out.policy.extend([canonical.to_owned(), value.clone()]);
            out.restore.extend([canonical.to_owned(), value]);
        } else if key == BYPASS_OPTION {
            out.policy.push(arg.clone());
            out.restore.push(arg.clone());
        } else if RESUME_ONLY_FLAGS.contains(&key) && resume {
            if key == "--last" {
                first_resume_arg = false;
            }
            out.tui.push(arg.clone());
        } else if TUI_FLAGS.contains(&key) {
            out.tui.push(arg.clone());
            out.restore.push(arg.clone());
        } else if CD_OPTIONS.contains(&key) {
            let value = if let Some(value) = inline {
                value.to_owned()
            } else {
                i += 1;
                match args.get(i) {
                    Some(value) => value.clone(),
                    None => return fail(&warning, format!("missing value after {key}")),
                }
            };
            let absolute = match std::path::absolute(&value) {
                Ok(path) => path.to_string_lossy().into_owned(),
                Err(e) => return fail(&warning, e.to_string()),
            };
            out.tui.extend([CD.into(), absolute.clone()]);
            out.restore.extend([CD.into(), absolute]);
        } else if ONE_VALUE_OPTIONS.contains(&key) {
            // The value is this token's inline part or the next token. A missing value or
            // one that looks like an option cannot be placed, so stop here.
            if inline.is_none() {
                match args.get(i + 1) {
                    Some(next) if !next.starts_with('-') => i += 1,
                    _ => return fail(&warning, unsupported(key)),
                }
            }
            warning.get_or_insert_with(|| unsupported(key));
        } else if FLAG_OPTIONS.contains(&key) && inline.is_none() {
            warning.get_or_insert_with(|| unsupported(key));
        } else if key.starts_with('-') || key == "fork" {
            return fail(&warning, unsupported(key));
        } else {
            has_position = true;
            out.tui.push(arg.clone());
        }
        i += 1;
    }
    if let Some(warning) = warning {
        return Err(warning);
    }
    for flag in [APPROVAL, SANDBOX, MODEL, BYPASS_OPTION] {
        if out.policy.iter().filter(|a| a.as_str() == flag).count() > 1 {
            return Err(format!("duplicate option {flag}"));
        }
    }
    if out.policy.iter().any(|a| a == BYPASS_OPTION)
        && out.policy.iter().any(|a| a == APPROVAL || a == SANDBOX)
    {
        return Err("conflicting permission options".into());
    }
    super::command::validate_tui_args(&out.policy)?;
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|v| (*v).into()).collect()
    }
    #[test]
    fn picker_keeps_explicit_policy_without_a_guessed_thread() {
        let args = parse(&s(&[
            "--dangerously-bypass-approvals-and-sandbox",
            "resume",
            "--all",
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(args.tui, s(&["resume", "--all"]));
        assert_eq!(
            args.policy,
            s(&["--dangerously-bypass-approvals-and-sandbox"])
        );
        assert_eq!(args.restore, args.policy);
    }
    #[test]
    fn prompts_are_not_options_and_are_not_replayed_on_restore() {
        let args = parse(&s(&["-m", "gpt-test", "--", "fix this", "--sandbox"]))
            .unwrap()
            .unwrap();
        assert_eq!(
            args.tui,
            s(&["-m", "gpt-test", "--", "fix this", "--sandbox"])
        );
        assert_eq!(args.restore, s(&["-m", "gpt-test"]));
        assert!(
            parse(&s(&["exec", "--sandbox", "read-only", "test"]))
                .unwrap()
                .is_none()
        );
        assert!(
            parse(&s(&["--remote=unix:///tmp/explicit", "resume"]))
                .unwrap()
                .is_none()
        );
        assert!(parse(&s(&["-p", "custom"])).is_err());
    }

    fn interactive(tui: &[&str], policy: &[&str], restore: &[&str]) -> NativeArgs {
        NativeArgs {
            explicit_resume: None,
            tui: s(tui),
            policy: s(policy),
            restore: s(restore),
        }
    }

    #[test]
    fn prompts_and_resume_stay_interactive() {
        let cases: &[(&[&str], NativeArgs)] = &[
            (&[], interactive(&[], &[], &[])),
            (&["hello world"], interactive(&["hello world"], &[], &[])),
            (&["fix"], interactive(&["fix"], &[], &[])),
            (&["tui-native"], interactive(&["tui-native"], &[], &[])),
            (
                &["resume", "--last"],
                interactive(&["resume", "--last"], &[], &[]),
            ),
            (
                &["-m", "x", "fix it"],
                interactive(&["-m", "x", "fix it"], &["-m", "x"], &["-m", "x"]),
            ),
            (
                &["-m", "exec"],
                interactive(&["-m", "exec"], &["-m", "exec"], &["-m", "exec"]),
            ),
            (&["--", "doctor"], interactive(&["--", "doctor"], &[], &[])),
            (
                &["fix it", "exec"],
                interactive(&["fix it", "exec"], &[], &[]),
            ),
            (
                &["-a", "untrusted", "resume", "--last"],
                interactive(
                    &["resume", "--last"],
                    &["-a", "untrusted"],
                    &["-a", "untrusted"],
                ),
            ),
        ];
        for (args, want) in cases {
            assert_eq!(parse(&s(args)).unwrap().as_ref(), Some(want), "{args:?}");
        }
    }

    /// Commands of `codex --help`, codex-cli 0.177.3 (2026-12-14): base names and aliases.
    const BASE_NAMES: [&str; 25] = [
        "exec",
        "review",
        "login",
        "logout",
        "mcp",
        "plugin",
        "remote-control",
        "app-server",
        "completion",
        "update",
        "doctor",
        "sandbox",
        "debug",
        "resume",
        "fork",
        "exec-server",
        "features",
        "agents",
        "queue",
        "archive",
        "delete",
        "unarchive",
        "migrate-rollouts",
        "migrate-nfs-db",
        "help",
    ];
    const ALIASES: [&str; 1] = ["e"];

    #[test]
    fn current_subcommands_go_to_the_native_cli() {
        assert_eq!(parse(&s(&["remote-control", "start"])), Ok(None));
        let handed = BASE_NAMES
            .iter()
            .chain(ALIASES.iter())
            .filter(|n| !matches!(**n, "resume" | "fork"));
        for &name in handed {
            assert_eq!(parse(&s(&[name])), Ok(None), "{name}");
            assert_eq!(parse(&s(&[name, "--x"])), Ok(None), "{name}");
        }
        for prompt in ["mcp-server", "doctor=x", "features=x"] {
            assert_eq!(
                parse(&s(&[prompt])),
                Ok(Some(interactive(&[prompt], &[], &[]))),
                "{prompt}"
            );
        }
        assert_eq!(parse(&s(&["--help=x"])), Ok(None));
    }

    #[test]
    fn every_listed_command_is_handed_over_intercepted_or_refused() {
        for &name in BASE_NAMES.iter().chain(ALIASES.iter()) {
            let got = parse(&s(&[name]));
            match name {
                "resume" => assert_eq!(got, Ok(Some(interactive(&["resume"], &[], &[])))),
                "fork" => assert!(got.is_err(), "{got:?}"),
                _ => assert_eq!(got, Ok(None), "{name}"),
            }
        }
    }

    /// Each option constant drives the branch of `parse` it names, with its value count.
    #[test]
    fn every_option_constant_takes_its_own_branch() {
        let policy_names: Vec<&str> = POLICY_OPTIONS.iter().map(|(name, _)| *name).collect();
        let groups: [&[&str]; 8] = [
            HANDOVER_OPTIONS,
            &policy_names,
            &[BYPASS_OPTION],
            RESUME_ONLY_FLAGS,
            TUI_FLAGS,
            CD_OPTIONS,
            ONE_VALUE_OPTIONS,
            FLAG_OPTIONS,
        ];
        let mut seen = std::collections::BTreeSet::new();
        for name in groups.iter().flat_map(|group| group.iter()) {
            assert!(name.starts_with('-'), "{name}");
            assert!(seen.insert(*name), "{name} is in two groups");
        }
        for name in ["resume", "fork"] {
            assert!(!NATIVE_COMMANDS.contains(&name), "{name}");
        }

        for &name in HANDOVER_OPTIONS {
            assert_eq!(parse(&s(&[name])), Ok(None), "{name}");
        }
        for &(name, canonical) in POLICY_OPTIONS {
            let got = parse(&s(&[name, "v"])).unwrap().unwrap();
            assert_eq!(got.policy, s(&[canonical, "v"]), "{name}");
            assert_eq!(got.restore, got.policy, "{name}");
            let tui: &[&str] = if canonical == MODEL {
                &[MODEL, "v"]
            } else {
                &[]
            };
            assert_eq!(got.tui, s(tui), "{name}");
            assert_eq!(
                parse(&s(&[name])),
                Err(format!("missing value after {name}")),
                "{name}"
            );
        }
        assert_eq!(
            parse(&s(&[BYPASS_OPTION, "p"])),
            Ok(Some(interactive(
                &["p"],
                &[BYPASS_OPTION],
                &[BYPASS_OPTION]
            )))
        );
        for &name in RESUME_ONLY_FLAGS {
            assert_eq!(
                parse(&s(&["resume", name])),
                Ok(Some(interactive(&["resume", name], &[], &[]))),
                "{name}"
            );
            assert!(parse(&s(&[name])).is_err(), "{name}");
        }
        for &name in TUI_FLAGS {
            assert_eq!(
                parse(&s(&[name, "p"])),
                Ok(Some(interactive(&[name, "p"], &[], &[name]))),
                "{name}"
            );
        }
        for &name in CD_OPTIONS {
            let dir = std::path::absolute("d").unwrap();
            let dir = dir.to_string_lossy().into_owned();
            assert_eq!(
                parse(&s(&[name, "d"])),
                Ok(Some(interactive(
                    &[CD, dir.as_str()],
                    &[],
                    &[CD, dir.as_str()]
                ))),
                "{name}"
            );
            assert_eq!(
                parse(&s(&[name])),
                Err(format!("missing value after {name}")),
                "{name}"
            );
        }
        for &name in ONE_VALUE_OPTIONS {
            assert_eq!(parse(&s(&[name, "v", "exec"])), Ok(None), "{name}");
            assert_eq!(parse(&s(&[name, "exec"])), Err(unsupported(name)), "{name}");
        }
        for &name in FLAG_OPTIONS {
            assert_eq!(parse(&s(&[name, "exec"])), Ok(None), "{name}");
            assert_eq!(parse(&s(&[name, "p"])), Err(unsupported(name)), "{name}");
        }
    }

    #[test]
    fn a_subcommand_after_known_options_still_goes_native() {
        for args in [
            &["-c", "k=v", "exec", "x"][..],
            &["--config=k=v", "exec"],
            &["--enable", "f", "doctor"],
            &["-p", "prof", "exec"],
            &["--strict-config", "plugin", "list"],
            &["--add-dir", "/tmp", "features", "list"],
            &["-c", "k=v", "--help"],
        ] {
            assert_eq!(parse(&s(args)), Ok(None), "{args:?}");
        }
    }

    #[test]
    fn the_first_unsupported_option_is_warned_about() {
        let warn = |o: &str| Err(format!("Tasty cannot preserve the interactive option {o}"));
        let cases: &[(&[&str], &str)] = &[
            (&["-c", "k=v"], "-c"),
            (&["-c", "k=v", "fix it"], "-c"),
            (&["-c", "k=v", "resume"], "-c"),
            (&["-c", "k=v", "fork"], "-c"),
            (&["-i", "a.png", "exec"], "-i"),
            (&["--bogus-flag-xyz", "exec"], "--bogus-flag-xyz"),
            (&["-p"], "-p"),
            (&["--strict-config=x", "exec"], "--strict-config"),
            (&["-p", "--oss", "exec"], "-p"),
            (&["-c", "k=v", "--enable", "f", "fix it"], "-c"),
            (&["-c", "k=v", "--bogus-flag-xyz", "exec"], "-c"),
            (&["-c", "k=v", "--strict-config=x", "exec"], "-c"),
            (&["-c", "k=v", "-m"], "-c"),
        ];
        for (args, option) in cases {
            assert_eq!(parse(&s(args)), warn(option), "{args:?}");
        }
        assert_eq!(
            parse(&s(&["-m"])),
            Err("missing value after -m".to_string())
        );
    }
}

#[test]
fn only_the_explicit_resume_position_reserves_a_thread() {
    let id = "019f55e7-3dfa-7a00-8000-0000000000aa";
    let parsed = |args: &[&str]| {
        parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
            .unwrap()
            .unwrap()
            .explicit_resume
    };
    assert_eq!(parsed(&["resume", "--all", id]).as_deref(), Some(id));
    assert_eq!(parsed(&["resume", "--", id]).as_deref(), Some(id));
    for args in [
        &[id][..],
        &["resume", "--last", id],
        &["resume", "name", id],
        &["--", "resume", id],
    ] {
        assert!(parsed(args).is_none());
    }
}
