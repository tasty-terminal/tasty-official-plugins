//! 계정 실행 줄을 sh·bash·zsh·fish가 읽어 실제 helper 실행 파일에 넘기고, helper가 가짜 `claude`에 넘긴
//! argv가 원래 값과 바이트까지 같은지 본다. 줄의 단어는 플러그인과 같은 인용 함수로 만든다.
#![cfg(unix)]

#[path = "../src/account_run/word.rs"]
mod word;

use std::path::Path;
use std::process::{Command, Stdio};

/// 셸마다 다르게 풀릴 수 있는 글자를 모은 값들.
const VALUES: &[&str] = &[
    "plain",
    "",
    " ",
    "a  b",
    "it's",
    "'",
    "''",
    "\\",
    "\\\\",
    "a\\'b",
    "\\'",
    "'\\",
    "\"q\"",
    "$HOME",
    "${HOME}",
    "$(echo x)",
    "`echo x`",
    "*",
    "?",
    "[a]",
    "~",
    "~/x",
    "{a,b}",
    "a;b",
    "a|b",
    "a&b",
    "a>b",
    "!",
    "!!",
    "#c",
    "%s",
    "--",
    "-x",
    "--settings",
    "ünï 한글 \u{2603}",
    "a\u{a0}b",
];

fn isolate(cmd: &mut Command, shell: &str, home: &Path) {
    cmd.env_clear()
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home);
    match shell {
        "bash" => {
            cmd.args(["--noprofile", "--norc"]);
        }
        "zsh" => {
            cmd.arg("-f").env("ZDOTDIR", home);
        }
        "fish" => {
            cmd.arg("--no-config");
        }
        _ => {}
    }
}

fn has(shell: &str, home: &Path) -> bool {
    let mut cmd = Command::new(shell);
    isolate(&mut cmd, shell, home);
    cmd.env("PATH", "/usr/bin:/bin");
    match cmd.args(["-c", "exit 0"]).stdin(Stdio::null()).output() {
        Ok(out) if out.status.success() => true,
        Ok(out) => panic!("{shell} failed to start: {out:?}"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && shell != "sh" => {
            eprintln!("SKIP {shell}: not installed");
            false
        }
        Err(e) => panic!("{shell}: {e}"),
    }
}

fn script(path: &Path, body: &str) {
    tasty_test_support::write_executable(path, body).unwrap();
}

#[test]
fn every_shell_hands_the_same_argv_to_claude_through_the_helper() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    script(
        &bin.join("tasty"),
        "#!/bin/sh\nprintf x >> \"$OUT.tasty\"\n[ -n \"$FAIL\" ] && exit 1\necho '{\"home\": null}'\n",
    );
    script(
        &bin.join("claude"),
        "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\0' \"$a\"; done > \"$OUT\"\n",
    );
    // 설치 폴더 이름에 셸이 따로 읽는 글자를 넣는다. helper는 그 절대 경로로 뜬다.
    let plugin_dir = dir.path().join("plug 'in\\ $dir");
    std::fs::create_dir(&plugin_dir).unwrap();
    let helper = plugin_dir.join("tasty-plugin-claude");
    // `fs::copy`를 쓰지 않는다. 시험 프로세스가 실행할 파일을 쓰기로 열면 그 실행이 "Text file busy"로 거절될 수 있다.
    let built = std::fs::read(env!("CARGO_BIN_EXE_tasty-plugin-claude")).unwrap();
    tasty_test_support::write_executable(&helper, built).unwrap();
    let helper = helper.to_str().unwrap();
    let mut words = vec![
        word::shell_word(helper).unwrap(),
        word::shell_word("run").unwrap(),
        word::shell_word("--account").unwrap(),
        word::shell_word("system").unwrap(),
        word::shell_word("--").unwrap(),
    ];
    words.extend(VALUES.iter().map(|v| word::shell_word(v).unwrap()));
    let line = words.join(" ");
    let mut expected = Vec::new();
    for v in VALUES {
        expected.extend_from_slice(v.as_bytes());
        expected.push(0);
    }

    let mut ran = Vec::new();
    for shell in ["sh", "bash", "zsh", "fish"] {
        if !has(shell, dir.path()) {
            continue;
        }
        let out_file = dir.path().join(format!("{shell}.argv"));
        let mut cmd = Command::new(shell);
        isolate(&mut cmd, shell, dir.path());
        let out = cmd
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("OUT", &out_file)
            .current_dir(dir.path())
            .args(["-c", &line])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success(), "{shell}: {out:?}");
        let got = std::fs::read(&out_file).unwrap();
        assert!(
            got == expected,
            "{shell}: argv differs\n got {:?}",
            String::from_utf8_lossy(&got)
        );

        // 층 2: helper가 뜬 뒤 계정 해석이 실패한다. helper가 Tasty CLI를 한 번 부르고 claude는 뜨지 않는다.
        let failed_out = dir.path().join(format!("{shell}.fail.argv"));
        let run = |line: &str, out: &Path, fail: bool| {
            let mut cmd = Command::new(shell);
            isolate(&mut cmd, shell, dir.path());
            cmd.env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .env("OUT", out)
                .current_dir(dir.path())
                .args(["-c", line])
                .stdin(Stdio::null());
            if fail {
                cmd.env("FAIL", "1");
            }
            cmd.output().unwrap()
        };
        let out = run(&line, &failed_out, true);
        assert_eq!(out.status.code(), Some(1), "{shell}: {out:?}");
        assert!(!failed_out.exists(), "{shell}: claude ran");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(format!("{shell}.fail.argv.tasty"))).unwrap(),
            "x"
        );
        // 층 1: 셸이 줄을 읽지 못하면 helper가 뜨지 않는다(인용을 깨뜨린 줄).
        let broken_out = dir.path().join(format!("{shell}.broken.argv"));
        let out = run(&format!("{line} 'unterminated"), &broken_out, false);
        assert!(!out.status.success(), "{shell}: {out:?}");
        assert!(!out.stderr.is_empty(), "{shell}: no shell error");
        assert!(
            !dir.path()
                .join(format!("{shell}.broken.argv.tasty"))
                .exists()
        );
        assert!(!broken_out.exists());
        ran.push(shell);
    }
    eprintln!("shells run: {ran:?}");
    assert!(ran.contains(&"sh"));
}
