//! 실행 줄의 정확한 문자열과, POSIX 셸이 그 줄을 실행했을 때 pi가 받는 인자·환경을 본다.

use super::*;

const GEN: &str = "0123456789abcdef";
const SID: &str = "6f1c2a8e-3b4d-4e5f-8a9b-0c1d2e3f4a5b";

fn spawn_env() -> [(&'static str, &'static str); 3] {
    [
        ("TASTY_SURFACE_ID", "9"),
        ("TASTY_AGENT_ID", "pi_s9"),
        ("TASTY_PI_GEN", GEN),
    ]
}

#[test]
fn the_spawn_line_without_a_prompt_is_fixed_for_each_token_case() {
    assert_eq!(
        render(Token::Set("tok-1"), &spawn_env(), SID, &[], None),
        "( set +a; exec env TASTY_SESSION_TOKEN=tok-1 TASTY_SURFACE_ID=9 TASTY_AGENT_ID=pi_s9 \
         TASTY_PI_GEN=0123456789abcdef pi --session-id 6f1c2a8e-3b4d-4e5f-8a9b-0c1d2e3f4a5b )\r"
    );
    assert_eq!(
        render(Token::Clear, &spawn_env(), SID, &[], None),
        "( set +a; exec env -u TASTY_SESSION_TOKEN TASTY_SURFACE_ID=9 TASTY_AGENT_ID=pi_s9 \
         TASTY_PI_GEN=0123456789abcdef pi --session-id 6f1c2a8e-3b4d-4e5f-8a9b-0c1d2e3f4a5b )\r"
    );
}

#[test]
fn the_spawn_line_with_a_prompt_reads_then_removes_the_file_before_exec() {
    assert_eq!(
        render(
            Token::Set("tok-1"),
            &spawn_env(),
            SID,
            &[],
            Some("/tmp/tasty-pi-prompt-1-9.txt")
        ),
        "( set +a; unset __tasty_pi_prompt; \
         __tasty_pi_prompt=\"$(cat -- /tmp/tasty-pi-prompt-1-9.txt && printf .)\" && \
         { rm -f -- /tmp/tasty-pi-prompt-1-9.txt || :; \
         exec env TASTY_SESSION_TOKEN=tok-1 TASTY_SURFACE_ID=9 TASTY_AGENT_ID=pi_s9 \
         TASTY_PI_GEN=0123456789abcdef pi --session-id 6f1c2a8e-3b4d-4e5f-8a9b-0c1d2e3f4a5b \
         -- \"${__tasty_pi_prompt%.}\"; } )\r"
    );
}

#[test]
fn the_launch_line_leaves_the_token_alone() {
    let env = [("TASTY_PI_GEN", GEN)];
    assert_eq!(
        render(Token::Inherit, &env, SID, &[], None),
        "( set +a; exec env TASTY_PI_GEN=0123456789abcdef \
         pi --session-id 6f1c2a8e-3b4d-4e5f-8a9b-0c1d2e3f4a5b )\r"
    );
    assert_eq!(
        render(Token::Inherit, &env, SID, &[], Some("/tmp/p.txt")),
        "( set +a; unset __tasty_pi_prompt; \
         __tasty_pi_prompt=\"$(cat -- /tmp/p.txt && printf .)\" && \
         { rm -f -- /tmp/p.txt || :; exec env TASTY_PI_GEN=0123456789abcdef \
         pi --session-id 6f1c2a8e-3b4d-4e5f-8a9b-0c1d2e3f4a5b -- \"${__tasty_pi_prompt%.}\"; } )\r"
    );
}

#[test]
fn every_line_ends_in_exactly_one_carriage_return() {
    for prompt in [None, Some("/tmp/p\r.txt")] {
        for token in [Token::Inherit, Token::Set("k"), Token::Clear] {
            let line = render(token, &spawn_env(), SID, &[], prompt);
            assert!(line.ends_with(" )\r"), "{line:?}");
            let body = &line[..line.len() - 1];
            // 경로 안의 CR은 인용 안에 있으므로 줄 끝 CR과 섞이지 않는다.
            assert!(!body.ends_with('\r'), "{line:?}");
        }
    }
}

#[test]
fn values_are_single_quoted_only_when_the_shell_would_read_them_differently() {
    let cases = [
        (
            "/tmp/tasty-pi-prompt-1-9.txt",
            "/tmp/tasty-pi-prompt-1-9.txt",
        ),
        ("/tmp/a b/p.txt", "'/tmp/a b/p.txt'"),
        ("/tmp/it's/p.txt", r"'/tmp/it'\''s/p.txt'"),
        ("/tmp/$HOME/p.txt", "'/tmp/$HOME/p.txt'"),
        ("/tmp/`id`/p.txt", "'/tmp/`id`/p.txt'"),
        ("/tmp/\"q\"/p.txt", "'/tmp/\"q\"/p.txt'"),
        ("/tmp/hi!/p.txt", r"'/tmp/hi'\!'/p.txt'"),
        ("/tmp/\u{d55c}/p.txt", "'/tmp/\u{d55c}/p.txt'"),
        ("/tmp/a\nb/p.txt", "'/tmp/a\nb/p.txt'"),
        ("", "''"),
    ];
    for (raw, want) in cases {
        assert_eq!(quote(raw), want, "{raw:?}");
    }
}

/// 실제 셸에 줄을 넘겨 PATH 앞의 가짜 `pi`가 받은 인자·환경을 기록한다.
#[cfg(unix)]
pub(crate) mod shell {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use super::*;

    /// 가짜 pi가 기록하는 환경 변수.
    const WATCHED: [&str; 5] = [
        "TASTY_SESSION_TOKEN",
        "TASTY_SURFACE_ID",
        "TASTY_AGENT_ID",
        "TASTY_PI_GEN",
        PROMPT_VAR,
    ];

    /// 가짜 pi 한 번의 실행 기록.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct Seen {
        pub(crate) args: Vec<Vec<u8>>,
        /// (이름, 값). 없는 변수는 들어가지 않는다.
        pub(crate) env: Vec<(String, Vec<u8>)>,
    }

    /// 셸 하나로 한 번 실행한 결과.
    #[derive(Debug)]
    pub(crate) struct Run {
        /// 가짜 pi가 실행되지 않았으면 None.
        pub(crate) pi: Option<Seen>,
        /// 줄을 실행한 뒤 바깥 셸에서 읽은 프롬프트 변수와 토큰(없으면 None).
        pub(crate) outer_prompt_var: Option<Vec<u8>>,
        pub(crate) outer_token: Option<Vec<u8>>,
        stderr: String,
    }

    impl Run {
        /// 대역 pi의 실행 기록. 대역이 돌지 않았으면 시험 실패다.
        pub(crate) fn stand_in(&self, shell: &str) -> Seen {
            self.pi.clone().unwrap_or_else(|| {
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

    fn read(path: PathBuf) -> Option<Vec<u8>> {
        std::fs::read(path).ok()
    }

    /// 셸이 사용자 시작 설정을 읽지 않게 한다. 시작 설정이 PATH 앞에 다른 `pi`나 `env`를 두면 대역 대신 그것이
    /// 불린다. `Command`의 환경 설정은 같은 키에서 마지막 것이 이기므로 다른 환경을 넣은 뒤 부른다.
    fn isolate(cmd: &mut Command, shell: &str) {
        for key in ["BASH_ENV", "ENV", "ZDOTDIR", "SHELLOPTS", "BASHOPTS"] {
            cmd.env_remove(key);
        }
        if shell == "bash" {
            cmd.args(["--noprofile", "--norc"]);
        }
    }

    /// 시험할 셸. `sh`는 항상, `bash`는 있을 때만 쓴다. 없는 bash는 이유를 출력하고 건너뛰고, 그 밖의 실행
    /// 실패와 비정상 종료는 시험 실패다.
    pub(crate) fn shells() -> Vec<&'static str> {
        let found: Vec<_> = ["sh", "bash"]
            .into_iter()
            .filter(|sh| {
                let mut cmd = Command::new(sh);
                isolate(&mut cmd, sh);
                match cmd.args(["-c", "exit 0"]).stdin(Stdio::null()).output() {
                    Ok(output) => {
                        assert!(output.status.success(), "{sh} failed to start: {output:?}");
                        true
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound && *sh != "sh" => {
                        eprintln!("SKIP {sh}: not installed");
                        false
                    }
                    Err(error) => panic!("cannot start {sh}: {error}"),
                }
            })
            .collect();
        assert!(found.contains(&"sh"), "sh is required");
        found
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

    /// `path`에서 처음 찾히는 실행 가능한 `env`.
    fn env_in(path: &str) -> String {
        std::env::split_paths(path)
            .map(|dir| dir.join("env"))
            .find(|file| {
                std::fs::metadata(file)
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
            .expect("env on PATH")
            .to_str()
            .unwrap()
            .to_owned()
    }

    /// `prelude`를 실행한 셸에서 줄을 실행한다. 줄 끝의 CR은 대화형 셸의 제출 키이므로 하나만 떼고
    /// 넘긴다. 실행은 한 번에 하나씩 한다. 가짜 스크립트를 쓰는 동안 다른 시험이 띄운 자식이 그 쓰기
    /// fd 사본을 쥐면 스크립트 실행이 "Text file busy"로 거절되기 때문이다.
    pub(crate) fn run(shell: &str, prelude: &str, line: &str) -> Run {
        run_with_env(shell, &[], prelude, line)
    }

    /// `run`과 같되 셸에 `extra` 환경을 더한다. 격리는 그 뒤에 적용되므로, 부모 환경에서 물려받은 값을 격리가
    /// 지우는 실제 상황과 같다.
    ///
    /// 줄 바로 앞에서 같은 셸이 PATH와 `env` 해석을 확인한다. 줄의 `pi`는 셸이 아니라 `env`가 PATH에서
    /// 찾으므로, PATH가 넘긴 값과 같고 첫 칸이 대역 폴더면 대역이 선택된다. 어긋나면 표지와 실제 값을 stderr에
    /// 쓰고 줄을 실행하지 않는다. 확인은 변수를 만들지 않는다(`set -a` 아래에서도 대역 환경에 섞이지 않게).
    pub(crate) fn run_with_env(
        shell: &str,
        extra: &[(&str, &Path)],
        prelude: &str,
        line: &str,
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
        std::fs::create_dir(&bin).unwrap();
        std::fs::create_dir(&out).unwrap();
        let mut record = String::from(
            "i=0\nfor a in \"$@\"; do printf '%s' \"$a\" > \"$OUT/arg.$i\"; i=$((i+1)); done\n",
        );
        for name in WATCHED {
            record.push_str(&format!(
                "if [ -n \"${{{name}+x}}\" ]; then printf '%s' \"${name}\" > \"$OUT/env.{name}\"; fi\n"
            ));
        }
        record.push_str("printf '%s' \"$i\" > \"$OUT/argc\"\n");
        script(
            &bin.join("pi"),
            &format!("OUT={}\n{record}", quote(out.to_str().unwrap())),
        );
        let after = format!(
            "if [ -n \"${{{PROMPT_VAR}+x}}\" ]; then printf '%s' \"${PROMPT_VAR}\" > {o}/outer.var; fi\n\
             if [ -n \"${{TASTY_SESSION_TOKEN+x}}\" ]; then printf '%s' \"$TASTY_SESSION_TOKEN\" > {o}/outer.token; fi\n",
            o = quote(out.to_str().unwrap()),
        );
        let path = search_path(&bin);
        let check = format!(
            "[ \"$PATH\" = {p} ] && [ \"$(command -v env)\" = {e} ] && [ -z \"${{ENV+x}}\" ] && \
             [ -z \"${{BASH_ENV+x}}\" ] || {{ printf '{CHECK_MARK} PATH=%s env=%s ENV=%s BASH_ENV=%s\\n' \
             \"$PATH\" \"$(command -v env)\" \"${{ENV-}}\" \"${{BASH_ENV-}}\" >&2; exit 97; }}\n",
            p = quote(&path),
            e = quote(&env_in(&path)),
        );
        let mut cmd = Command::new(shell);
        for (key, value) in extra {
            cmd.env(key, value);
        }
        isolate(&mut cmd, shell);
        cmd.arg("-c")
            .arg(format!("{prelude}\n{check}{body}\n{after}"))
            .env("PATH", &path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        for name in WATCHED {
            cmd.env_remove(name);
        }
        let output = cmd.output().unwrap();
        assert!(
            output.status.code().is_some(),
            "{shell} ended by a signal: {:?}",
            output.status
        );
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            !stderr.contains(CHECK_MARK),
            "{shell}: a different executable than the stand-in would run: {stderr}"
        );
        let pi = read(out.join("argc")).map(|argc| {
            let argc: usize = String::from_utf8(argc).unwrap().parse().unwrap();
            Seen {
                args: (0..argc)
                    .map(|i| read(out.join(format!("arg.{i}"))).unwrap())
                    .collect(),
                env: WATCHED
                    .iter()
                    .filter_map(|name| {
                        read(out.join(format!("env.{name}"))).map(|v| ((*name).to_owned(), v))
                    })
                    .collect(),
            }
        });
        Run {
            pi,
            outer_prompt_var: read(out.join("outer.var")),
            outer_token: read(out.join("outer.token")),
            stderr,
        }
    }

    /// 프롬프트 파일을 제품과 같은 함수로 만들고 그 경로를 돌려준다. 줄이 읽은 뒤 지우므로 실행마다 다시
    /// 부른다(같은 폴더면 같은 경로다). 쓴 값은 파일을 넘기고 놓는다.
    pub(crate) fn prompt_file(dir: &Path, text: &str) -> String {
        use tasty_plugin_agent_common::prompt_file::{PromptFile, path_for_run};
        let path = path_for_run(dir, "tasty-pi-prompt-", 9, GEN);
        PromptFile::create(&path, text).unwrap().hand_over();
        path.to_str().unwrap().to_owned()
    }

    pub(crate) fn args(rest: &[&[u8]]) -> Vec<Vec<u8>> {
        let mut out = vec![b"--session-id".to_vec(), SID.as_bytes().to_vec()];
        out.extend(rest.iter().map(|a| a.to_vec()));
        out
    }

    pub(crate) fn env(pairs: &[(&str, &[u8])]) -> Vec<(String, Vec<u8>)> {
        // WATCHED 순서로 맞춘다.
        WATCHED
            .iter()
            .filter_map(|name| {
                pairs
                    .iter()
                    .find(|(n, _)| n == name)
                    .map(|(n, v)| ((*n).to_owned(), v.to_vec()))
            })
            .collect()
    }
}

#[cfg(unix)]
mod shell_round_trip {
    use std::path::Path;

    use super::shell::{args, env, prompt_file, run, run_with_env, shells};
    use super::*;

    fn spawn_env_bytes(token: Option<&[u8]>) -> Vec<(String, Vec<u8>)> {
        let mut pairs: Vec<(&str, &[u8])> = vec![
            ("TASTY_SURFACE_ID", b"9"),
            ("TASTY_AGENT_ID", b"pi_s9"),
            ("TASTY_PI_GEN", GEN.as_bytes()),
        ];
        if let Some(t) = token {
            pairs.push(("TASTY_SESSION_TOKEN", t));
        }
        env(&pairs)
    }

    /// 경계 프롬프트가 바이트 그대로 `--` 뒤 첫 인자로 간다. 끝 줄바꿈과 본래 끝의 `.`도 보존된다.
    #[test]
    fn a_prompt_arrives_byte_for_byte_after_the_separator() {
        let long = "x".repeat(100 * 1024);
        let prompts = [
            "hello",
            "\u{d55c}\u{ae00} and 'quotes' and \"double\" and $HOME and `id`",
            "-x",
            "--help",
            "--offline\n",
            "first\nsecond",
            "ends with two\n\n",
            "\n",
            "ends with a dot.",
            "ends with dot and newline.\n",
            long.as_str(),
        ];
        for shell in shells() {
            for prompt in prompts {
                let dir = tempfile::tempdir().unwrap();
                for (token, want_token) in [
                    (Token::Set("tok-1"), Some(b"tok-1".as_slice())),
                    (Token::Clear, None),
                ] {
                    let path = prompt_file(dir.path(), prompt);
                    let line = render(token, &spawn_env(), SID, &[], Some(&path));
                    let got = run(shell, "", &line).stand_in(shell);
                    assert_eq!(
                        got.args,
                        args(&[b"--", prompt.as_bytes()]),
                        "{shell} {:?}",
                        prompt.chars().take(40).collect::<String>()
                    );
                    assert_eq!(got.env, spawn_env_bytes(want_token), "{shell}");
                    assert!(!Path::new(&path).exists(), "{shell}: 읽은 파일이 남았다");
                }
                let path = prompt_file(dir.path(), prompt);
                let launch = render(
                    Token::Inherit,
                    &[("TASTY_PI_GEN", GEN)],
                    SID,
                    &[],
                    Some(&path),
                );
                let got = run(shell, "", &launch).stand_in(shell);
                assert_eq!(got.args, args(&[b"--", prompt.as_bytes()]), "{shell}");
                assert_eq!(got.env, env(&[("TASTY_PI_GEN", GEN.as_bytes())]), "{shell}");
                assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "{shell}");
            }
        }
    }

    /// 프롬프트 파일 경로가 셸 특수 문자를 담아도 같은 파일을 읽는다.
    #[test]
    fn an_awkward_prompt_path_still_reads_the_same_file() {
        for shell in shells() {
            for name in [
                "a b",
                "it's",
                "$HOME",
                "`id`",
                "\"q\"",
                "hi!",
                "\u{d55c}\u{ae00}",
                "a\nb",
            ] {
                let root = tempfile::tempdir().unwrap();
                let dir = root.path().join(name);
                std::fs::create_dir(&dir).unwrap();
                let path = prompt_file(&dir, "body");
                let line = render(Token::Clear, &spawn_env(), SID, &[], Some(&path));
                let got = run(shell, "", &line).stand_in(shell);
                assert_eq!(got.args, args(&[b"--", b"body"]), "{shell} {name:?}");
            }
        }
    }

    #[test]
    fn without_a_prompt_pi_gets_only_the_session_id() {
        for shell in shells() {
            let line = render(Token::Clear, &spawn_env(), SID, &[], None);
            let got = run(shell, "", &line).stand_in(shell);
            assert_eq!(got.args, args(&[]), "{shell}");
            assert_eq!(got.env, spawn_env_bytes(None), "{shell}");
        }
    }

    #[test]
    fn model_and_effort_are_individual_shell_arguments_before_the_prompt() {
        let model = "provider/it's * here $(printf injected); --no-session !";
        let options = [
            ("--model", model.to_owned()),
            ("--thinking", "high".to_owned()),
        ];
        for shell in shells() {
            let dir = tempfile::tempdir().unwrap();
            let path = prompt_file(dir.path(), "hi\n");
            let line = render(Token::Clear, &spawn_env(), SID, &options, Some(&path));
            let got = run(shell, "", &line).stand_in(shell);
            assert_eq!(
                got.args,
                args(&[
                    b"--model",
                    model.as_bytes(),
                    b"--thinking",
                    b"high",
                    b"--",
                    b"hi\n"
                ]),
                "{shell}"
            );
        }
    }

    /// 파일이 없으면 빈 인자로 pi를 띄우지 않는다.
    #[test]
    fn pi_does_not_run_when_the_prompt_file_cannot_be_read() {
        for shell in shells() {
            let dir = tempfile::tempdir().unwrap();
            let missing = dir.path().join("missing.txt");
            let line = render(
                Token::Clear,
                &spawn_env(),
                SID,
                &[],
                Some(missing.to_str().unwrap()),
            );
            assert!(run(shell, "", &line).pi.is_none(), "{shell}");
        }
    }

    /// 읽기에 성공한 줄은 pi를 띄우기 전에 프롬프트 파일을 지운다. 읽지 못한 줄은 폴더에 아무것도 만들지 않는다.
    #[test]
    fn the_prompt_file_is_gone_once_the_line_has_read_it() {
        for shell in shells() {
            let dir = tempfile::tempdir().unwrap();
            let path = prompt_file(dir.path(), "body\n");
            let line = render(Token::Clear, &spawn_env(), SID, &[], Some(&path));
            let got = run(shell, "", &line).stand_in(shell);
            assert_eq!(got.args, args(&[b"--", b"body\n"]), "{shell}");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "{shell}");
            // 같은 줄을 다시 실행하면 파일이 없어 pi가 뜨지 않는다.
            assert!(run(shell, "", &line).pi.is_none(), "{shell}");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "{shell}");
        }
    }

    /// 지울 수 없는 폴더에서도 `set -e`인 셸이 pi를 띄운다. 파일은 남는다.
    #[test]
    fn a_failed_remove_still_starts_pi_under_errexit() {
        use std::os::unix::fs::PermissionsExt;
        /// 폴더 권한을 되돌려 임시 폴더가 지워지게 한다(panic으로 풀릴 때 포함).
        struct Writable<'a>(&'a Path);
        impl Drop for Writable<'_> {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o755));
            }
        }
        for shell in shells() {
            let dir = tempfile::tempdir().unwrap();
            let path = prompt_file(dir.path(), "body\n");
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
            let _restore = Writable(dir.path());
            if std::fs::write(dir.path().join("probe"), "x").is_ok() {
                // 권한 검사를 받지 않는 사용자(root)는 지우기 실패를 만들 수 없다.
                eprintln!("skipped: this user can write into a read-only folder");
                return;
            }
            let line = render(Token::Clear, &spawn_env(), SID, &[], Some(&path));
            let got = run(shell, "set -e", &line).stand_in(shell);
            assert_eq!(got.args, args(&[b"--", b"body\n"]), "{shell}");
            assert!(
                Path::new(&path).exists(),
                "{shell}: 대조 — 지우기는 실패했다"
            );
        }
    }

    /// 바깥 셸이 같은 이름의 변수를 export하고 `set -a`여도 프롬프트는 pi 환경에 새지 않고 바깥 값은 남는다.
    #[test]
    fn the_prompt_variable_stays_inside_the_subshell() {
        for shell in shells() {
            let dir = tempfile::tempdir().unwrap();
            let prelude = format!("{PROMPT_VAR}=outer; export {PROMPT_VAR}; set -a");
            for token in [Token::Set("tok-1"), Token::Clear, Token::Inherit] {
                let path = prompt_file(dir.path(), "--offline\n");
                let line = render(token, &spawn_env(), SID, &[], Some(&path));
                let run = run(shell, &prelude, &line);
                let pi = run.stand_in(shell);
                assert_eq!(pi.args, args(&[b"--", b"--offline\n"]), "{shell}");
                assert!(
                    pi.env.iter().all(|(name, _)| name != PROMPT_VAR),
                    "{shell}: {:?}",
                    pi.env
                );
                assert_eq!(
                    run.outer_prompt_var.as_deref(),
                    Some(b"outer".as_slice()),
                    "{shell}"
                );
            }
        }
    }

    /// 셸 설정이 export한 이전 토큰은 발급 실패 때 지워지고 성공 때 새 값으로 바뀐다. `readonly`여도 같다.
    /// launch는 바깥 토큰을 그대로 둔다.
    #[test]
    fn an_old_shell_token_never_reaches_a_spawned_child() {
        let preludes = [
            "TASTY_SESSION_TOKEN=old; export TASTY_SESSION_TOKEN",
            "TASTY_SESSION_TOKEN=old; export TASTY_SESSION_TOKEN; readonly TASTY_SESSION_TOKEN; set -a",
        ];
        for shell in shells() {
            let dir = tempfile::tempdir().unwrap();
            for prelude in preludes {
                for with_prompt in [false, true] {
                    // 줄은 읽은 파일을 지우므로 실행마다 다시 둔다.
                    let fresh = || with_prompt.then(|| prompt_file(dir.path(), "--offline\n"));
                    let want_args: Vec<Vec<u8>> = match with_prompt {
                        true => args(&[b"--", b"--offline\n"]),
                        false => args(&[]),
                    };
                    let prompt = fresh();
                    let prompt = prompt.as_deref();
                    let failed = run(
                        shell,
                        prelude,
                        &render(Token::Clear, &spawn_env(), SID, &[], prompt),
                    );
                    let pi = failed.stand_in(shell);
                    assert_eq!(pi.env, spawn_env_bytes(None), "{shell} {prelude}");
                    assert_eq!(pi.args, want_args, "{shell} {prelude}");
                    assert_eq!(
                        failed.outer_token.as_deref(),
                        Some(b"old".as_slice()),
                        "{shell}"
                    );

                    let prompt = fresh();
                    let prompt = prompt.as_deref();
                    let issued = run(
                        shell,
                        prelude,
                        &render(Token::Set("new"), &spawn_env(), SID, &[], prompt),
                    );
                    let pi = issued.stand_in(shell);
                    assert_eq!(pi.env, spawn_env_bytes(Some(b"new")), "{shell} {prelude}");
                    assert_eq!(pi.args, want_args, "{shell} {prelude}");

                    let prompt = fresh();
                    let prompt = prompt.as_deref();
                    let launched = run(
                        shell,
                        prelude,
                        &render(Token::Inherit, &[("TASTY_PI_GEN", GEN)], SID, &[], prompt),
                    );
                    let pi = launched.stand_in(shell);
                    assert_eq!(
                        pi.env,
                        env(&[
                            ("TASTY_SESSION_TOKEN", b"old"),
                            ("TASTY_PI_GEN", GEN.as_bytes())
                        ]),
                        "{shell} {prelude}"
                    );
                }
            }
        }
    }

    /// 토큰 값에 셸 특수 문자가 있어도 그대로 간다.
    #[test]
    fn an_awkward_token_value_arrives_unchanged() {
        for shell in shells() {
            let token = "a b'c$d`e\"f!";
            let line = render(Token::Set(token), &spawn_env(), SID, &[], None);
            let pi = run(shell, "", &line).stand_in(shell);
            assert_eq!(pi.env, spawn_env_bytes(Some(token.as_bytes())), "{shell}");
        }
    }

    /// 사용자 셸 시작 설정이 PATH 앞에 다른 `pi`를 두어도 줄은 대역을 부른다. 시작 설정은 bash는 `BASH_ENV`,
    /// sh는 `ENV`가 가리키는 파일에 둔다. 미끼 `pi`는 실행되면 표지 파일을 남긴다.
    #[test]
    fn user_startup_files_do_not_change_which_pi_runs() {
        let root = tempfile::tempdir().unwrap();
        let bait = root.path().join("bait");
        let mark = root.path().join("bait.ran");
        let home = root.path().join("home");
        std::fs::create_dir(&bait).unwrap();
        std::fs::create_dir(&home).unwrap();
        let pi = bait.join("pi");
        std::fs::write(
            &pi,
            format!("#!/bin/sh\n: > {}\n", quote(mark.to_str().unwrap())),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&pi, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let rc = root.path().join("rc.sh");
        std::fs::write(
            &rc,
            format!(
                "PATH={}:\"$PATH\"; export PATH\n",
                quote(bait.to_str().unwrap())
            ),
        )
        .unwrap();
        let shells = shells();
        for (shell, key) in [("bash", "BASH_ENV"), ("sh", "ENV")] {
            if !shells.contains(&shell) {
                continue;
            }
            let line = render(Token::Clear, &spawn_env(), SID, &[], None);
            let got = run_with_env(
                shell,
                &[("HOME", home.as_path()), (key, rc.as_path())],
                "",
                &line,
            );
            assert_eq!(got.stand_in(shell).args, args(&[]), "{shell} {key}");
            assert!(!mark.exists(), "{shell} {key}: the bait pi ran");
        }
    }
}
