//! Parse interactive native launches without reinterpreting prompts as shell code.

#[derive(Debug, Default, PartialEq)]
pub(crate) struct NativeArgs {
    pub tui: Vec<String>,
    pub policy: Vec<String>,
    pub restore: Vec<String>,
}

/// Subcommands handed to the native CLI: the base names of `codex --help` Commands except
/// `resume` (intercepted) and `fork` (refused), plus the aliases `e` and `a`. A first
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
    "apply",
    "a",
    "queue",
    "archive",
    "delete",
    "migrate-rollouts",
    "migrate-nfs-db",
    "unarchive",
    "cloud",
    "exec-server",
    "features",
    "help",
];

/// Options before the subcommand that take one value (`codex --help` Options, codex-cli 0.167.1).
const ONE_VALUE_OPTIONS: &[&str] = &[
    "-c",
    "--config",
    "--enable",
    "--disable",
    "--local-provider",
    "-p",
    "--profile",
    "--add-dir",
];

/// Options before the subcommand that take no value (`codex --help` Options, codex-cli 0.167.1).
const FLAG_OPTIONS: &[&str] = &[
    "--strict-config",
    "--oss",
    "--approve-for-me",
    "--dangerously-bypass-hook-trust",
    "--worktree",
    "--no-daemon",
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
    let mut has_position = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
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
        if matches!(
            key,
            "--help" | "-h" | "--version" | "-V" | "--remote" | "--remote-auth-token-env"
        ) || (!has_position && NATIVE_COMMANDS.contains(&key))
        {
            return Ok(None);
        }
        if !has_position && key == "resume" {
            has_position = true;
            resume = true;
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
        let policy = match key {
            "-a" | "--ask-for-approval" => Some("-a"),
            "-s" | "--sandbox" => Some("-s"),
            "-m" | "--model" => Some("-m"),
            _ => None,
        };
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
            if canonical == "-m" {
                out.tui.extend([canonical.to_owned(), value.clone()]);
            }
            out.policy.extend([canonical.to_owned(), value.clone()]);
            out.restore.extend([canonical.to_owned(), value]);
        } else if key == "--dangerously-bypass-approvals-and-sandbox" {
            out.policy.push(arg.clone());
            out.restore.push(arg.clone());
        } else if matches!(key, "--last" | "--all" | "--include-non-interactive") && resume {
            out.tui.push(arg.clone());
        } else if matches!(key, "--no-alt-screen" | "--search") {
            out.tui.push(arg.clone());
            out.restore.push(arg.clone());
        } else if matches!(key, "-C" | "--cd") {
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
            out.tui.extend(["-C".into(), absolute.clone()]);
            out.restore.extend(["-C".into(), absolute]);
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
    for flag in [
        "-a",
        "-s",
        "-m",
        "--dangerously-bypass-approvals-and-sandbox",
    ] {
        if out.policy.iter().filter(|a| a.as_str() == flag).count() > 1 {
            return Err(format!("duplicate option {flag}"));
        }
    }
    if out
        .policy
        .iter()
        .any(|a| a == "--dangerously-bypass-approvals-and-sandbox")
        && out.policy.iter().any(|a| a == "-a" || a == "-s")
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

    /// Commands of `codex --help`, codex-cli 0.167.1 (2026-12-02): base names and aliases.
    const BASE_NAMES: [&str; 27] = [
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
        "apply",
        "resume",
        "fork",
        "cloud",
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
    const ALIASES: [&str; 2] = ["e", "a"];

    #[test]
    fn current_subcommands_go_to_the_native_cli() {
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
            assert_eq!(parse(&s(args)), warn(*option), "{args:?}");
        }
        assert_eq!(
            parse(&s(&["-m"])),
            Err("missing value after -m".to_string())
        );
    }
}
