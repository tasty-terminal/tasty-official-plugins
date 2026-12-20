//! 계정 helper(`tasty-plugin-claude run`)를 실제 실행 파일로 돌린다. PATH에는 호출을 기록하는 가짜
//! `tasty`와 `claude`만 둔다. 실제 Tasty·Claude는 실행하지 않는다.
#![cfg(unix)]

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ID: &str = "0123456789abcdef0123456789abcdef";

struct Fake {
    dir: tempfile::TempDir,
}

impl Fake {
    fn new() -> Fake {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        std::fs::create_dir(dir.path().join("home")).unwrap();
        std::fs::create_dir(dir.path().join("work")).unwrap();
        script(
            &bin.join("tasty"),
            r#"#!/bin/sh
for a in "$@"; do printf '%s\n' "$a"; done > "$FAKE_DIR/tasty.args"
printf '%s' "${TASTY_HOME-unset}" > "$FAKE_DIR/tasty.home"
case "$FAKE_MODE" in
  fail) echo "refused by the fake" >&2; exit 1 ;;
  system) echo '{"home": null}' ;;
  garbage) echo 'not json' ;;
  *) printf '{\n  "home": "%s"\n}\n' "$FAKE_DIR/acct" ;;
esac
"#,
        );
        script(
            &bin.join("claude"),
            r#"#!/bin/sh
printf '%s' "$$" > "$FAKE_DIR/claude.pid"
for a in "$@"; do printf '%s\0' "$a"; done > "$FAKE_DIR/claude.args"
env > "$FAKE_DIR/claude.env"
exit 7
"#,
        );
        Fake { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn write(&self, name: &str, body: &str) -> PathBuf {
        let path = self.path(name);
        std::fs::write(&path, body).unwrap();
        path
    }

    fn run(&self, mode: &str, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tasty-plugin-claude"));
        cmd.env_clear()
            .current_dir(self.path("work"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("HOME", self.path("home"))
            .env("FAKE_DIR", self.dir.path())
            .env("FAKE_MODE", mode)
            .env("TASTY_PARENT_HOME", self.path("tasty-home"))
            .env("ANTHROPIC_API_KEY", "from-the-shell")
            .arg("run")
            .args(args);
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    }

    fn tasty_args(&self) -> Vec<String> {
        std::fs::read_to_string(self.path("tasty.args"))
            .unwrap()
            .lines()
            .map(String::from)
            .collect()
    }

    fn claude_args(&self) -> Option<Vec<String>> {
        let raw = std::fs::read(self.path("claude.args")).ok()?;
        // 인자마다 끝에 NUL이 붙는다.
        let mut args: Vec<String> = raw
            .split(|b| *b == 0)
            .map(|s| String::from_utf8(s.to_vec()).unwrap())
            .collect();
        args.pop();
        Some(args)
    }

    fn claude_env(&self) -> HashMap<String, String> {
        std::fs::read_to_string(self.path("claude.env"))
            .unwrap()
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    }
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn helper_applies_context_to_claude_and_passes_auto_compact_as_argv() {
    const CONTEXT_ENV: &str = "CLAUDE_CODE_DISABLE_1M_CONTEXT";
    for (inherited, requested) in [("0", "1"), ("1", "0")] {
        let fake = Fake::new();
        let out = fake.run(
            "account",
            &[
                "--account",
                ID,
                "--disable-1m-context",
                requested,
                "--",
                "--autocompact",
                "100000",
            ],
            &[(CONTEXT_ENV, inherited)],
        );
        assert_eq!(out.status.code(), Some(7), "{out:?}");
        assert_eq!(fake.claude_env()[CONTEXT_ENV], requested);
        assert_eq!(fake.claude_args().unwrap(), ["--autocompact", "100000"]);
    }
}

/// `--name` 바로 뒤 값.
fn value_of<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

#[test]
fn a_registered_account_runs_claude_in_place_with_the_account_home_and_no_auth_env() {
    let fake = Fake::new();
    let token = fake.write("tok.txt", "secret-token");
    let prompt = fake.write("p.txt", "-x 'q'\r\n\tz\n\n");
    let out = fake.run(
        "account",
        &[
            "--account",
            ID,
            "--surface",
            "5",
            "--agent-id",
            "claude_s5",
            "--token-file",
            token.to_str().unwrap(),
            "--prompt-file",
            prompt.to_str().unwrap(),
            "--prompt-trim-trailing-newlines",
            "--",
            "--session-id",
            "s1",
            "--model",
            "opus",
        ],
        &[],
    );
    assert_eq!(out.status.code(), Some(7), "{out:?}");
    assert!(!token.exists() && !prompt.exists());

    let args = fake.tasty_args();
    assert_eq!(&args[..2], ["claude", "account-run"]);
    assert_eq!(value_of(&args, "--account"), Some(ID));
    assert_eq!(value_of(&args, "--surface"), Some("5"));
    let work = std::fs::canonicalize(fake.path("work")).unwrap();
    assert_eq!(value_of(&args, "--cwd"), work.to_str());
    let root = fake.path("home").join(".claude");
    assert_eq!(value_of(&args, "--root"), root.to_str());
    assert_eq!(value_of(&args, "--settings-json"), None);
    let run_id = value_of(&args, "--run-id").unwrap().to_owned();
    assert_eq!(run_id.len(), 32);
    assert!(!args.iter().any(|a| a.contains("secret-token")));
    assert_eq!(
        std::fs::read_to_string(fake.path("tasty.home")).unwrap(),
        fake.path("tasty-home").to_str().unwrap()
    );

    // Unix에서는 helper가 자신을 claude로 바꾼다. 같은 pid다.
    assert_eq!(
        value_of(&args, "--pid").unwrap(),
        std::fs::read_to_string(fake.path("claude.pid")).unwrap()
    );
    assert_eq!(
        fake.claude_args().unwrap(),
        [
            "--session-id",
            "s1",
            "--model",
            "opus",
            "--",
            "-x 'q'\r\n\tz"
        ]
    );
    let env = fake.claude_env();
    assert_eq!(
        env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
        fake.path("acct").to_str()
    );
    assert_eq!(env.get("ANTHROPIC_API_KEY"), None);
    assert_eq!(env.get("TASTY_CLAUDE_RUN_ID"), Some(&run_id));
    assert_eq!(
        env.get("TASTY_SESSION_TOKEN").map(String::as_str),
        Some("secret-token")
    );
    assert_eq!(env.get("TASTY_SURFACE_ID").map(String::as_str), Some("5"));
    assert_eq!(
        env.get("TASTY_AGENT_ID").map(String::as_str),
        Some("claude_s5")
    );
    // CLI 자식에만 넣은 값은 claude에 가지 않는다.
    assert_eq!(env.get("TASTY_HOME"), None);
}

#[test]
fn the_system_default_keeps_the_environment_and_the_prompt_bytes() {
    let fake = Fake::new();
    let prompt = fake.write("p.txt", "line\tone\r\ntwo\n\n");
    let out = fake.run(
        "system",
        &[
            "--account",
            "system",
            "--prompt-file",
            prompt.to_str().unwrap(),
            "--",
            "--settings",
            "/s/a.json",
        ],
        &[("CLAUDE_CONFIG_DIR", "/abs/claude")],
    );
    assert_eq!(out.status.code(), Some(7), "{out:?}");
    let args = fake.tasty_args();
    assert_eq!(value_of(&args, "--account"), Some("system"));
    assert_eq!(value_of(&args, "--root"), Some("/abs/claude"));
    assert_eq!(value_of(&args, "--settings-json"), Some(r#"["/s/a.json"]"#));
    assert_eq!(
        fake.claude_args().unwrap(),
        ["--settings", "/s/a.json", "--", "line\tone\r\ntwo\n\n"]
    );
    let env = fake.claude_env();
    assert_eq!(
        env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
        Some("/abs/claude")
    );
    assert_eq!(
        env.get("ANTHROPIC_API_KEY").map(String::as_str),
        Some("from-the-shell")
    );
    assert!(env.contains_key("TASTY_CLAUDE_RUN_ID"));
}

/// 터미널 환경에 든 기본 계정의 홈은 공유 루트가 아니고, System default 실행에 물려주지 않는다.
#[test]
fn the_account_home_of_the_terminal_is_not_taken_for_the_users_folder() {
    for (base, root) in [("", None), ("/abs/claude", Some("/abs/claude"))] {
        let env = [
            ("CLAUDE_CONFIG_DIR", "/acct/b"),
            ("TASTY_CLAUDE_ACCOUNT_DIR", "/acct/b"),
            ("TASTY_CLAUDE_BASE_DIR", base),
        ];
        let fake = Fake::new();
        let expected = root.map_or(fake.path("home/.claude"), PathBuf::from);
        fake.run("system", &["--account", "system", "--"], &env);
        assert_eq!(value_of(&fake.tasty_args(), "--root"), expected.to_str());
        let seen = fake.claude_env();
        assert_eq!(seen.get("CLAUDE_CONFIG_DIR").map(String::as_str), root);
        assert_eq!(seen.get("TASTY_CLAUDE_ACCOUNT_DIR"), None);

        let fake = Fake::new();
        fake.run("account", &["--account", ID, "--"], &env);
        let seen = fake.claude_env();
        let home = fake.path("acct").to_str().map(String::from);
        assert_eq!(seen.get("CLAUDE_CONFIG_DIR"), home.as_ref());
        assert_eq!(seen.get("TASTY_CLAUDE_ACCOUNT_DIR"), home.as_ref());
        assert_eq!(
            seen.get("TASTY_CLAUDE_BASE_DIR").map(String::as_str),
            Some(base)
        );
    }
}

#[test]
fn an_unsupported_claude_folder_is_reported_to_the_plugin() {
    let fake = Fake::new();
    for (value, kind) in [("", "empty"), ("rel/dir", "relative")] {
        let out = fake.run(
            "system",
            &["--account", "system", "--"],
            &[("CLAUDE_CONFIG_DIR", value)],
        );
        assert_eq!(out.status.code(), Some(7), "{out:?}");
        let args = fake.tasty_args();
        assert_eq!(value_of(&args, "--root-unsupported"), Some(kind));
        assert_eq!(value_of(&args, "--root"), None);
    }
}

#[test]
fn a_refused_account_starts_nothing_and_still_removes_the_files() {
    let fake = Fake::new();
    for mode in ["fail", "garbage"] {
        let token = fake.write("tok.txt", "secret-token");
        let prompt = fake.write("p.txt", "hello");
        let out = fake.run(
            mode,
            &[
                "--account",
                ID,
                "--surface",
                "5",
                "--agent-id",
                "claude_s5",
                "--token-file",
                token.to_str().unwrap(),
                "--prompt-file",
                prompt.to_str().unwrap(),
                "--",
            ],
            &[],
        );
        assert_eq!(out.status.code(), Some(1), "{mode}: {out:?}");
        assert!(fake.claude_args().is_none(), "{mode}");
        assert!(!token.exists() && !prompt.exists(), "{mode}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("claude was not started") || mode == "garbage",
            "{stderr}"
        );
        assert!(!stderr.contains("secret-token"));
    }
}

#[test]
fn bad_helper_arguments_exit_with_a_usage_code() {
    let fake = Fake::new();
    for args in [
        &["--", "x"][..],
        &["--account"][..],
        &["--account", "system", "--x"][..],
    ] {
        let out = fake.run("system", args, &[]);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        assert!(!fake.path("tasty.args").exists());
    }
}

#[test]
fn a_missing_claude_is_reported_after_the_account_is_resolved() {
    let fake = Fake::new();
    std::fs::remove_file(fake.path("bin").join("claude")).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tasty-plugin-claude"));
    let out = cmd
        .env_clear()
        .current_dir(fake.path("work"))
        .env("PATH", fake.path("bin"))
        .env("HOME", fake.path("home"))
        .env("FAKE_DIR", fake.dir.path())
        .env("FAKE_MODE", "system")
        .args(["run", "--account", "system", "--"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(127), "{out:?}");
    assert!(fake.path("tasty.args").exists());
}

/// 같은 시험 프로세스에서 두 계정의 helper를 동시에 띄운다. 각 claude는 자기 계정 홈만 받고, 이 시험
/// 프로세스의 환경은 바뀌지 않는다.
#[test]
fn two_accounts_run_at_once_each_with_its_own_home() {
    const OTHER: &str = "fedcba9876543210fedcba9876543210";
    let fake = Fake::new();
    script(
        &fake.path("bin").join("tasty"),
        r#"#!/bin/sh
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--account" ]; then account=$2; fi
  shift
done
printf '{"home": "%s"}\n' "$FAKE_DIR/homes/$account"
"#,
    );
    script(
        &fake.path("bin").join("claude"),
        r#"#!/bin/sh
sleep 1
printf '%s' "$CLAUDE_CONFIG_DIR" > "$FAKE_DIR/seen-$TASTY_CLAUDE_RUN_ID"
"#,
    );
    let before = std::env::var_os("CLAUDE_CONFIG_DIR");
    let start = |account: &str| {
        Command::new(env!("CARGO_BIN_EXE_tasty-plugin-claude"))
            .env_clear()
            .current_dir(fake.path("work"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", fake.path("bin").display()),
            )
            .env("HOME", fake.path("home"))
            .env("FAKE_DIR", fake.dir.path())
            .args(["run", "--account", account, "--"])
            .spawn()
            .unwrap()
    };
    let mut a = start(ID);
    let mut b = start(OTHER);
    assert!(a.wait().unwrap().success());
    assert!(b.wait().unwrap().success());
    let mut seen: Vec<String> = std::fs::read_dir(fake.dir.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("seen-"))
        .map(|e| std::fs::read_to_string(e.path()).unwrap())
        .collect();
    seen.sort();
    let homes = fake.path("homes");
    let mut expected = vec![
        homes.join(ID).to_string_lossy().into_owned(),
        homes.join(OTHER).to_string_lossy().into_owned(),
    ];
    expected.sort();
    assert_eq!(seen, expected);
    assert_eq!(std::env::var_os("CLAUDE_CONFIG_DIR"), before);
}

/// Unix의 helper는 claude로 바뀐다. pid·프로세스 이름·프로세스 그룹이 claude의 것이고 Ctrl+C(SIGINT)는
/// claude가 받는다.
#[cfg(target_os = "linux")]
#[test]
fn claude_takes_the_helper_process_name_group_and_signals() {
    use std::os::unix::process::CommandExt;

    let fake = Fake::new();
    script(
        &fake.path("bin").join("claude"),
        r#"#!/bin/sh
trap 'printf int > "$FAKE_DIR/signal"; exit 130' INT
cat /proc/$$/comm > "$FAKE_DIR/comm"
cut -d' ' -f5 /proc/$$/stat > "$FAKE_DIR/pgid"
printf '%s' "$$" > "$FAKE_DIR/claude.pid"
while :; do sleep 0.05; done
"#,
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_tasty-plugin-claude"))
        .env_clear()
        .current_dir(fake.path("work"))
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", fake.path("bin").display()),
        )
        .env("HOME", fake.path("home"))
        .env("FAKE_DIR", fake.dir.path())
        .env("FAKE_MODE", "system")
        .args(["run", "--account", "system", "--"])
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = child.id();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !fake.path("claude.pid").exists() {
        assert!(std::time::Instant::now() < deadline, "claude did not start");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(
        std::fs::read_to_string(fake.path("claude.pid")).unwrap(),
        pid.to_string()
    );
    assert_eq!(
        std::fs::read_to_string(fake.path("comm")).unwrap().trim(),
        "claude"
    );
    assert_eq!(
        std::fs::read_to_string(fake.path("pgid")).unwrap().trim(),
        pid.to_string()
    );
    let killed = Command::new("kill")
        .args(["-INT", &pid.to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(130));
    assert_eq!(std::fs::read_to_string(fake.path("signal")).unwrap(), "int");
}

/// 로그인 helper: 시작 보고로 홈을 받고, 그 홈으로 `claude auth login`을 자식으로 돌린 뒤 자식 pid와 종료
/// 코드를 보고한다. 결과 문구는 플러그인이 준 것을 쓴다.
#[test]
fn the_login_helper_reports_start_child_and_exit_code() {
    // macOS는 로그인이 Keychain에 있어 helper가 `auth status`로 확인하고, 로그인이 없으면 코드를 1로 바꾼다.
    let unsaved = if cfg!(target_os = "macos") { 1 } else { 0 };
    for (exit, signed_in, code) in [(0, true, 0), (0, false, unsaved), (3, false, 3)] {
        let done = code == 0;
        let fake = Fake::new();
        script(
            &fake.path("bin").join("tasty"),
            r#"#!/bin/sh
printf '%s\n' "$*" >> "$FAKE_DIR/reports"
case "$*" in
  *"--event start"*) printf '{"home": "%s"}\n' "$FAKE_DIR/login-home" ;;
  *"--event end"*) printf '{"state": "%s", "message": "plugin says %s"}\n' "$FAKE_STATE" "$FAKE_STATE" ;;
  *) echo '{}' ;;
esac
"#,
        );
        script(
            &fake.path("bin").join("claude"),
            &format!(
                r#"#!/bin/sh
if [ "$2" = status ]; then echo "{{\"loggedIn\": {signed_in}}}"; exit; fi
printf '%s' "$$" > "$FAKE_DIR/claude.pid"
for a in "$@"; do printf '%s\0' "$a"; done > "$FAKE_DIR/claude.args"
env > "$FAKE_DIR/claude.env"
exit {exit}
"#
            ),
        );
        let out = Command::new(env!("CARGO_BIN_EXE_tasty-plugin-claude"))
            .env_clear()
            .current_dir(fake.path("work"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", fake.path("bin").display()),
            )
            .env("HOME", fake.path("home"))
            .env("FAKE_DIR", fake.dir.path())
            .env("FAKE_STATE", if done { "done" } else { "failed" })
            .env("ANTHROPIC_API_KEY", "from-the-shell")
            .env("CLAUDE_CODE_OAUTH_TOKEN", "t")
            .args(["login", "--job", ID])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(if done { 0 } else { 1 }), "{out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("plugin says"), "{stdout}");
        assert_eq!(fake.claude_args().unwrap(), ["auth", "login"]);
        let env = fake.claude_env();
        assert_eq!(
            env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
            fake.path("login-home").to_str()
        );
        assert_eq!(env.get("ANTHROPIC_API_KEY"), None);
        assert_eq!(env.get("CLAUDE_CODE_OAUTH_TOKEN"), None);
        let reports: Vec<String> = std::fs::read_to_string(fake.path("reports"))
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        let claude_pid = std::fs::read_to_string(fake.path("claude.pid")).unwrap();
        assert_eq!(reports.len(), 3, "{reports:?}");
        assert!(reports[0].starts_with(&format!(
            "claude account-login-report --job {ID} --event start --pid "
        )));
        assert_eq!(
            reports[1],
            format!("claude account-login-report --job {ID} --event child --pid {claude_pid}")
        );
        assert_eq!(
            reports[2],
            format!("claude account-login-report --job {ID} --event end --code {code}")
        );
    }
}

#[test]
fn the_login_helper_reports_a_missing_claude_and_a_refused_start() {
    let fake = Fake::new();
    script(
        &fake.path("bin").join("tasty"),
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$FAKE_DIR/reports"
case "$*" in
  *"--event start"*) printf '{"home": "%s"}\n' "$FAKE_DIR/login-home" ;;
  *) echo '{"state": "failed", "message": "m"}' ;;
esac
"#,
    );
    std::fs::remove_file(fake.path("bin").join("claude")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_tasty-plugin-claude"))
        .env_clear()
        .env("PATH", fake.path("bin"))
        .env("FAKE_DIR", fake.dir.path())
        .args(["login", "--job", ID])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let reports = std::fs::read_to_string(fake.path("reports")).unwrap();
    assert!(
        reports
            .lines()
            .last()
            .unwrap()
            .ends_with("--event end --spawn-failed"),
        "{reports}"
    );

    // 플러그인이 시작을 거절하면 claude를 띄우지 않는다.
    let fake = Fake::new();
    script(&fake.path("bin").join("tasty"), "#!/bin/sh\nexit 1\n");
    let out = Command::new(env!("CARGO_BIN_EXE_tasty-plugin-claude"))
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", fake.path("bin").display()),
        )
        .env("FAKE_DIR", fake.dir.path())
        .args(["login", "--job", ID])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(fake.claude_args().is_none());
}
