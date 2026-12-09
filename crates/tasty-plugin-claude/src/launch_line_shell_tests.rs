//! 프롬프트가 있는 실행 줄을 실제 셸에 넘겨, PATH 앞의 가짜 `claude`가 받은 인자와 줄의 종료 상태,
//! 프롬프트 파일의 뒤처리를 본다.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use tasty_plugin_agent_common::prompt_file::{PromptFile, TTL, path_for_run};

use super::claude_launch_command_with_prompt;
use crate::prompt_files::PREFIX;
use crate::session_options::posix_single_quote as quote;

const SID: &str = "11111111-2222-4333-8444-555555555555";

/// 셸 하나로 줄을 한 번 실행한 결과.
#[derive(Debug)]
struct Run {
    /// 셸의 종료 상태. 줄이 마지막 명령이므로 줄의 종료 상태다.
    status: i32,
    stderr: String,
    /// 가짜 claude가 받은 인자. 실행되지 않았으면 None.
    args: Option<Vec<Vec<u8>>>,
    /// 가짜 claude가 본 `TASTY_SURFACE_ID`.
    seen_surface: Option<Vec<u8>>,
    /// 줄을 실행한 뒤 바깥 셸의 `TASTY_SURFACE_ID`(없으면 None). `after`를 켠 실행에서만 읽는다.
    outer_surface: Option<Vec<u8>>,
}

impl Run {
    /// 대역이 받은 인자. 대역이 돌지 않았으면 시험 실패다.
    fn stand_in_args(&self, shell: &str) -> &Vec<Vec<u8>> {
        self.args.as_ref().unwrap_or_else(|| {
            panic!(
                "{shell}: the stand-in did not run (another executable ran or the line stopped before it): {}",
                self.stderr
            )
        })
    }
}

/// 셸 확인이 어긋남을 알릴 때 stderr에 쓰는 표지.
const CHECK_MARK: &str = "STAND-IN-CHECK:";

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// 셸이 사용자 시작 설정을 읽지 않게 한다. 시작 설정이 PATH 앞에 다른 `claude`를 두면 대역 대신 그것이
/// 불린다. zsh는 `-f`여도 시스템 zshenv를 읽고 그것이 `RCS`를 다시 켤 수 있어, 사용자 시작 파일 자리를 빈 폴더
/// `zdotdir`로 돌린다. `Command`의 환경 설정은 같은 키에서 마지막 것이 이기므로 다른 환경을 넣은 뒤 부른다.
fn isolate(cmd: &mut Command, shell: &str, zdotdir: &Path) {
    for key in ["BASH_ENV", "ENV", "ZDOTDIR", "SHELLOPTS", "BASHOPTS"] {
        cmd.env_remove(key);
    }
    match shell {
        "bash" => {
            cmd.args(["--noprofile", "--norc"]);
        }
        "zsh" => {
            cmd.arg("-f").env("ZDOTDIR", zdotdir);
        }
        "fish" => {
            cmd.arg("--no-config");
        }
        _ => {}
    }
}

/// `shell`이 있는지 본다. `sh`는 필수다. 없는 셸(`sh` 밖)과 `--no-config`를 받지 않는 fish는 이유를 출력하고
/// 건너뛴다. 그 밖의 실행 실패와 비정상 종료는 시험 실패다.
fn has(shell: &str) -> bool {
    let zdotdir = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(shell);
    isolate(&mut cmd, shell, zdotdir.path());
    match cmd.args(["-c", "exit 0"]).stdin(Stdio::null()).output() {
        Ok(output) if output.status.success() => true,
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if shell == "fish" && stderr.contains("no-config") {
                eprintln!("SKIP fish: --no-config is not supported: {stderr}");
                return false;
            }
            panic!("{shell} failed to start: {output:?}");
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && shell != "sh" => {
            eprintln!("SKIP {shell}: not installed");
            false
        }
        Err(error) => panic!("cannot start {shell}: {error}"),
    }
}

/// POSIX 문법을 받는 셸. `sh`는 항상, 나머지는 있을 때만 쓴다.
fn posix_shells() -> Vec<&'static str> {
    let found: Vec<_> = ["sh", "bash", "zsh"]
        .into_iter()
        .filter(|s| has(s))
        .collect();
    assert!(found.contains(&"sh"), "sh is required");
    found
}

/// 줄을 받는 모든 셸. fish는 있을 때만 쓴다.
fn all_shells() -> Vec<&'static str> {
    let mut shells = posix_shells();
    if has("fish") {
        shells.push("fish");
    }
    shells
}

/// 물려받은 PATH에서 절대 경로 항목만 남겨 `first` 뒤에 붙인다. 빈 항목·상대 경로는 작업 폴더에 따라 해석이
/// 바뀌므로 뺀다.
fn search_path(first: &Path) -> String {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let dirs = std::iter::once(first.to_path_buf())
        .chain(std::env::split_paths(&inherited).filter(|p| p.is_absolute()));
    std::env::join_paths(dirs)
        .unwrap()
        .into_string()
        .expect("a UTF-8 PATH")
}

/// fish의 작은따옴표 인용.
fn fish_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// 줄 앞에서 같은 셸이 PATH와 `claude` 해석을 확인하는 글. 어긋나면 표지와 실제 값을 stderr에 쓰고 줄을 실행하지
/// 않고 끝난다. 확인은 변수를 만들지 않는다(`set -a` 아래에서도 대역 환경에 섞이지 않게).
fn check(shell: &str, path: &str, stand_in: &str) -> String {
    if shell == "fish" {
        let (p, c) = (fish_quote(path), fish_quote(stand_in));
        format!(
            "if test \"$(string join : -- $PATH)\" != {p}; or test \"$(command -v claude)\" != {c}; \
             or set -q ENV; or set -q BASH_ENV\n\
             printf '{CHECK_MARK} PATH=%s claude=%s\\n' \"$(string join : -- $PATH)\" \"$(command -v claude)\" >&2\n\
             exit 97\n\
             end\n"
        )
    } else {
        let (p, c) = (quote(path), quote(stand_in));
        format!(
            "[ \"$PATH\" = {p} ] && [ \"$(command -v claude)\" = {c} ] && [ -z \"${{ENV+x}}\" ] && \
             [ -z \"${{BASH_ENV+x}}\" ] || {{ printf '{CHECK_MARK} PATH=%s claude=%s ENV=%s BASH_ENV=%s\\n' \
             \"$PATH\" \"$(command -v claude)\" \"${{ENV-}}\" \"${{BASH_ENV-}}\" >&2; exit 97; }}\n"
        )
    }
}

/// 가짜 claude가 `exit_code`로 끝나게 하고, `prelude`를 실행한 셸에서 줄을 실행한다. 줄 끝의 CR은 대화형
/// 셸의 제출 키이므로 하나만 떼고 넘긴다. `after`면 줄 뒤에 바깥 셸의 변수를 기록하고 줄의 종료 상태로
/// 끝낸다(POSIX 셸 전용). 실행은 한 번에 하나씩 한다: 가짜 스크립트를 쓰는 동안 다른 시험이 띄운 자식이 그
/// 쓰기 fd 사본을 쥐면 스크립트 실행이 "Text file busy"로 거절된다.
fn run(shell: &str, prelude: &str, line: &str, exit_code: i32, after: bool) -> Run {
    run_with_env(shell, &[], prelude, line, exit_code, after)
}

/// `run`과 같되 셸에 `extra` 환경을 더한다. 격리는 그 뒤에 적용되므로, 부모 환경에서 물려받은 값을 격리가
/// 지우는 실제 상황과 같다.
fn run_with_env(
    shell: &str,
    extra: &[(&str, &Path)],
    prelude: &str,
    line: &str,
    exit_code: i32,
    after: bool,
) -> Run {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _serial = LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let body = line.strip_suffix('\r').expect("one trailing CR");
    assert!(!body.ends_with('\r'), "a second CR: {line:?}");
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    let out = dir.path().join("out");
    let zdotdir = dir.path().join("zdotdir");
    std::fs::create_dir(&bin).unwrap();
    std::fs::create_dir(&out).unwrap();
    std::fs::create_dir(&zdotdir).unwrap();
    let o = quote(out.to_str().unwrap());
    let stand_in = bin.join("claude");
    script(
        &stand_in,
        &format!(
            "OUT={o}\n\
             i=0\nfor a in \"$@\"; do printf '%s' \"$a\" > \"$OUT/arg.$i\"; i=$((i+1)); done\n\
             if [ -n \"${{TASTY_SURFACE_ID+x}}\" ]; then printf '%s' \"$TASTY_SURFACE_ID\" > \"$OUT/env.surface\"; fi\n\
             printf '%s' \"$i\" > \"$OUT/argc\"\n\
             exit {exit_code}\n"
        ),
    );
    let path = search_path(&bin);
    let check = check(shell, &path, stand_in.to_str().unwrap());
    let mut text = format!("{prelude}\n{check}{body}\n");
    if after {
        text.push_str(&format!(
            "__rc=$?\n\
             if [ -n \"${{TASTY_SURFACE_ID+x}}\" ]; then printf '%s' \"$TASTY_SURFACE_ID\" > {o}/outer.surface; fi\n\
             exit $__rc\n"
        ));
    }
    let mut cmd = Command::new(shell);
    for (key, value) in extra {
        cmd.env(key, value);
    }
    isolate(&mut cmd, shell, &zdotdir);
    let output = cmd
        .arg("-c")
        .arg(text)
        .env("PATH", path)
        .env_remove("TASTY_SURFACE_ID")
        .env_remove("TASTY_AGENT_ID")
        .env_remove("TASTY_SESSION_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        !stderr.contains(CHECK_MARK),
        "{shell}: a different executable than the stand-in would run: {stderr}"
    );
    let read = |name: &str| std::fs::read(out.join(name)).ok();
    let args = read("argc").map(|argc| {
        let argc: usize = String::from_utf8(argc).unwrap().parse().unwrap();
        (0..argc)
            .map(|i| read(&format!("arg.{i}")).unwrap())
            .collect()
    });
    Run {
        status: output
            .status
            .code()
            .unwrap_or_else(|| panic!("{shell} ended by a signal: {:?}", output.status)),
        stderr,
        args,
        seen_surface: read("env.surface"),
        outer_surface: read("outer.surface"),
    }
}

/// 프롬프트 파일을 제품과 같은 함수로 만들고(읽는 줄이 지우도록 넘긴다) 그 경로를 돌려준다.
fn prompt_file(dir: &Path, text: &str) -> PathBuf {
    let path = path_for_run(dir, PREFIX, 5, SID);
    PromptFile::create(&path, text).unwrap().hand_over();
    path
}

/// 제품 줄. 환경 접두와 실행 플래그는 실제 실행과 같은 꼴이다.
fn line(path: &Path) -> String {
    claude_launch_command_with_prompt(
        "TASTY_SURFACE_ID=5 ",
        &format!(" --session-id {SID}"),
        path.to_str().unwrap(),
        None,
        None,
    )
}

fn args(prompt: &str) -> Vec<Vec<u8>> {
    ["--session-id", SID, "--", prompt]
        .iter()
        .map(|a| a.as_bytes().to_vec())
        .collect()
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    found.sort();
    found
}

/// 프롬프트가 `--` 뒤 첫 인자로 가고(명령 치환이 끝 줄바꿈을 지운 값), 실행 뒤 파일이 없다.
#[test]
fn the_prompt_arrives_after_the_separator_and_the_file_is_gone() {
    let prompts = [
        ("hello there", "hello there"),
        (
            "\u{d55c}\u{ae00} and 'quotes' and \"double\" and $HOME and `id`",
            "\u{d55c}\u{ae00} and 'quotes' and \"double\" and $HOME and `id`",
        ),
        ("-x", "-x"),
        ("--help me", "--help me"),
        ("first\nsecond", "first\nsecond"),
        ("ends with two\n\n", "ends with two"),
    ];
    for shell in all_shells() {
        for (prompt, want) in prompts {
            let dir = tempfile::tempdir().unwrap();
            let path = prompt_file(dir.path(), prompt);
            let got = run(shell, "", &line(&path), 0, false);
            assert_eq!(
                got.stand_in_args(shell),
                &args(want),
                "{shell} {prompt:?}: {got:?}"
            );
            assert_eq!(
                got.seen_surface.as_deref(),
                Some(b"5".as_slice()),
                "{shell}"
            );
            assert_eq!(got.status, 0, "{shell} {prompt:?}: {got:?}");
            assert_eq!(
                entries(dir.path()),
                Vec::<PathBuf>::new(),
                "{shell} {prompt:?}"
            );
        }
    }
}

/// 작은따옴표가 든 폴더의 파일도 읽고 지운다.
#[test]
fn a_path_with_a_single_quote_is_read_and_removed() {
    for shell in all_shells() {
        let dir = tempfile::tempdir().unwrap();
        let odd = dir.path().join("it's here");
        std::fs::create_dir(&odd).unwrap();
        let path = prompt_file(&odd, "hello there");
        let got = run(shell, "", &line(&path), 0, false);
        assert_eq!(
            got.stand_in_args(shell),
            &args("hello there"),
            "{shell}: {got:?}"
        );
        assert_eq!(entries(&odd), Vec::<PathBuf>::new(), "{shell}");
    }
}

/// 파일이 없으면 Claude를 띄우지 않는다. 읽기 명령의 오류가 보이고 줄의 종료 상태가 0이 아니다.
#[test]
fn a_missing_file_shows_the_read_error_and_does_not_start_claude() {
    for shell in all_shells() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_for_run(dir.path(), PREFIX, 5, SID);
        let got = run(shell, "", &line(&path), 0, false);
        assert_eq!(
            got.args, None,
            "{shell}: claude ran without a prompt: {got:?}"
        );
        assert_ne!(got.status, 0, "{shell}: {got:?}");
        assert!(got.stderr.contains("cat"), "{shell}: {got:?}");
        assert_eq!(
            entries(dir.path()),
            Vec::<PathBuf>::new(),
            "{shell}: the line made a file"
        );
        // 대조: 같은 줄이 파일이 있을 때는 Claude를 띄운다.
        let path = prompt_file(dir.path(), "hello there");
        run(shell, "", &line(&path), 0, false).stand_in_args(shell);
    }
}

/// 줄의 종료 상태는 Claude의 종료 상태다.
#[test]
fn the_line_ends_with_the_exit_status_of_claude() {
    for shell in all_shells() {
        for code in [0, 7] {
            let dir = tempfile::tempdir().unwrap();
            let path = prompt_file(dir.path(), "hello there");
            let got = run(shell, "", &line(&path), code, false);
            assert_eq!(got.status, code, "{shell}: {got:?}");
            got.stand_in_args(shell);
        }
    }
}

/// 지우는 명령이 표준 출력에 글을 써도 프롬프트에 섞이지 않는다.
#[test]
fn output_of_the_remove_command_does_not_reach_the_prompt() {
    for shell in posix_shells() {
        let dir = tempfile::tempdir().unwrap();
        let path = prompt_file(dir.path(), "hello there");
        let prelude = "rm() { echo removed-noise; command rm \"$@\"; }";
        let got = run(shell, prelude, &line(&path), 0, false);
        assert_eq!(
            got.stand_in_args(shell),
            &args("hello there"),
            "{shell}: {got:?}"
        );
        assert_eq!(entries(dir.path()), Vec::<PathBuf>::new(), "{shell}");
    }
}

/// 줄은 바깥 셸의 변수를 만들거나 바꾸지 않는다. 환경 접두의 값은 Claude만 받는다.
#[test]
fn the_line_leaves_the_outer_shell_variables_alone() {
    for shell in posix_shells() {
        for (prelude, want_outer) in [
            ("TASTY_SURFACE_ID=outer", Some(b"outer".as_slice())),
            ("", None),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = prompt_file(dir.path(), "hello there");
            let got = run(shell, prelude, &line(&path), 3, true);
            got.stand_in_args(shell);
            assert_eq!(
                got.seen_surface.as_deref(),
                Some(b"5".as_slice()),
                "{shell}"
            );
            assert_eq!(
                got.outer_surface.as_deref(),
                want_outer,
                "{shell} {prelude:?}: {got:?}"
            );
            assert_eq!(got.status, 3, "{shell} {prelude:?}: {got:?}");
        }
    }
}

/// 폴더 권한을 되돌려 임시 폴더가 지워지게 한다(panic으로 풀릴 때 포함).
struct Writable<'a>(&'a Path);

impl Drop for Writable<'_> {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o755));
    }
}

/// 지울 수 없는 폴더에서도 `set -e`인 셸이 Claude를 띄운다. 지우기 오류가 보이고, 줄은 그 폴더에 새 항목을
/// 만들지 않으며, 남은 파일의 mtime은 줄을 실행한 때로 새로워져 있다.
#[test]
fn a_failed_remove_still_starts_claude_and_refreshes_the_file_time() {
    for shell in posix_shells() {
        let dir = tempfile::tempdir().unwrap();
        let path = prompt_file(dir.path(), "hello there");
        let old = std::time::SystemTime::now() - (TTL + std::time::Duration::from_secs(60));
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let _restore = Writable(dir.path());
        if std::fs::write(dir.path().join("probe"), "x").is_ok() {
            // 권한 검사를 받지 않는 사용자(root)는 지우기 실패를 만들 수 없다.
            eprintln!("skipped: this user can write into a read-only folder");
            return;
        }
        let started = std::time::SystemTime::now();

        let got = run(shell, "set -e", &line(&path), 0, false);

        assert_eq!(
            got.stand_in_args(shell),
            &args("hello there"),
            "{shell}: {got:?}"
        );
        assert_eq!(got.status, 0, "{shell}: {got:?}");
        assert!(got.stderr.contains("rm"), "{shell}: {got:?}");
        assert_eq!(entries(dir.path()), vec![path.clone()], "{shell}");
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert!(
            modified + std::time::Duration::from_secs(5) >= started,
            "{shell}: the file time was not refreshed: {modified:?} < {started:?}"
        );
    }
}

/// 사용자 셸 시작 설정이 PATH 앞에 다른 `claude`를 두어도 줄은 대역을 부른다. 시작 설정은 셸마다 그 셸이 읽는
/// 자리에 둔다. zsh는 사용자 홈의 `.zshenv`와 `ZDOTDIR`의 `.zshenv`, bash는 `BASH_ENV`, sh는 `ENV`, fish는
/// `XDG_CONFIG_HOME`의 `config.fish`다. 미끼 `claude`는 실행되면 표지 파일을 남긴다.
#[test]
fn user_startup_files_do_not_change_which_claude_runs() {
    let root = tempfile::tempdir().unwrap();
    let bait = root.path().join("bait");
    let mark = root.path().join("bait.ran");
    std::fs::create_dir(&bait).unwrap();
    script(
        &bait.join("claude"),
        &format!(": > {}\n", quote(mark.to_str().unwrap())),
    );
    let bait_dir = bait.to_str().unwrap();
    let posix = format!("PATH={}:\"$PATH\"; export PATH\n", quote(bait_dir));
    let dir = |name: &str| {
        let path = root.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        path
    };
    let quiet_home = dir("quiet-home");
    let zsh_home = dir("zsh-home");
    std::fs::write(zsh_home.join(".zshenv"), &posix).unwrap();
    let zdotdir = dir("zdotdir");
    std::fs::write(zdotdir.join(".zshenv"), &posix).unwrap();
    let rc = root.path().join("rc.sh");
    std::fs::write(&rc, &posix).unwrap();
    let xdg = dir("xdg");
    std::fs::create_dir(xdg.join("fish")).unwrap();
    std::fs::write(
        xdg.join("fish/config.fish"),
        format!("set -gx PATH {} $PATH\n", fish_quote(bait_dir)),
    )
    .unwrap();

    let shells = all_shells();
    if !shells.contains(&"zsh") {
        eprintln!("SKIP zsh: not installed");
    }
    let cases = [
        ("zsh", "HOME/.zshenv", vec![("HOME", zsh_home.as_path())]),
        (
            "zsh",
            "ZDOTDIR/.zshenv",
            vec![
                ("HOME", quiet_home.as_path()),
                ("ZDOTDIR", zdotdir.as_path()),
            ],
        ),
        (
            "bash",
            "BASH_ENV",
            vec![("HOME", quiet_home.as_path()), ("BASH_ENV", rc.as_path())],
        ),
        (
            "sh",
            "ENV",
            vec![("HOME", quiet_home.as_path()), ("ENV", rc.as_path())],
        ),
        (
            "fish",
            "config.fish",
            vec![
                ("HOME", quiet_home.as_path()),
                ("XDG_CONFIG_HOME", xdg.as_path()),
            ],
        ),
    ];
    for (shell, case, env) in &cases {
        if !shells.contains(shell) {
            continue;
        }
        let prompts = tempfile::tempdir().unwrap();
        let path = prompt_file(prompts.path(), "hello there");
        let got = run_with_env(shell, env, "", &line(&path), 0, false);
        assert_eq!(
            got.stand_in_args(shell),
            &args("hello there"),
            "{shell} {case}: {got:?}"
        );
        assert!(!mark.exists(), "{shell} {case}: the bait claude ran");
    }
}
