//! helper `login` 모드: 계정 추가·재인증 로그인 터미널에서 실행된다.
//!
//! 플러그인에 시작을 보고해 로그인할 홈을 받고, 그 홈을 `CLAUDE_CONFIG_DIR`로 준 `claude auth login`을
//! 자식으로 실행한다. 끝을 보고해야 하므로 자신을 바꾸지 않고(`exec` 없음) 자식 종료를 기다린다. 결과
//! 문구는 플러그인이 정해 돌려준다.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::Value;

use super::auth::AUTH_ENV;
use super::helper::host_cli;

const EXIT_USAGE: i32 = 2;
const EXIT_FAILED: i32 = 1;

fn parse(args: &[OsString]) -> Result<String, String> {
    match args {
        [flag, job] if flag == "--job" => job
            .to_str()
            .map(String::from)
            .ok_or_else(|| "--job is not valid UTF-8".to_owned()),
        _ => Err("usage: login --job <ID>".to_owned()),
    }
}

/// 플러그인에 보고하고 응답 JSON을 받는다.
fn report(job: &str, event: &str, extra: &[String]) -> Result<Value, String> {
    let mut cli = host_cli(std::env::var_os("TASTY_PARENT_HOME"));
    cli.args([
        "claude",
        "account-login-report",
        "--job",
        job,
        "--event",
        event,
    ]);
    cli.args(extra);
    let out = cli
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("cannot run the tasty CLI: {e}"))?;
    if !out.status.success() {
        return Err(format!("the tasty CLI exited with {}", out.status));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("unexpected response: {e}"))
}

fn say(text: &str) {
    use std::io::Write as _;
    let mut stdout = std::io::stdout().lock();
    let written = writeln!(stdout, "{text}");
    drop(written);
}

/// 그 홈으로 `claude`가 로그인돼 있는가.
fn signed_in(home: &std::path::Path) -> bool {
    let mut command = Command::new("claude");
    command
        .args(["auth", "status"])
        .env("CLAUDE_CONFIG_DIR", home)
        .stdin(Stdio::null());
    for name in AUTH_ENV {
        command.env_remove(name);
    }
    command
        .output()
        .ok()
        .and_then(|out| serde_json::from_slice::<Value>(&out.stdout).ok())
        .and_then(|v| v.get("loggedIn").and_then(Value::as_bool))
        .unwrap_or(false)
}

/// `login` 모드 진입점.
pub(crate) fn main(args: &[OsString]) -> i32 {
    let job = match parse(args) {
        Ok(job) => job,
        Err(e) => {
            tracing::error!("{e}");
            return EXIT_USAGE;
        }
    };
    let pid = std::process::id().to_string();
    let home = match report(&job, "start", &["--pid".to_owned(), pid]) {
        Ok(v) => match v.get("home").and_then(Value::as_str) {
            Some(home) => PathBuf::from(home),
            None => {
                // 끝난 작업의 줄을 셸 기록에서 다시 실행한 경우다.
                match v.get("message").and_then(Value::as_str) {
                    Some(message) => say(message),
                    None => tracing::error!("unexpected response: {v}"),
                }
                return EXIT_FAILED;
            }
        },
        Err(e) => {
            tracing::error!("{e}");
            return EXIT_FAILED;
        }
    };
    let mut command = Command::new("claude");
    command
        .args(["auth", "login"])
        .env("CLAUDE_CONFIG_DIR", &home);
    for name in AUTH_ENV {
        command.env_remove(name);
    }
    let (code, spawn_failed) = match command.spawn() {
        Ok(mut child) => {
            #[cfg(windows)]
            super::console::ignore_ctrl_c();
            if let Err(e) = report(&job, "child", &["--pid".to_owned(), child.id().to_string()]) {
                tracing::error!("{e}");
            }
            match child.wait() {
                // macOS의 로그인은 Keychain에 있어 플러그인이 파일로 확인할 수 없다. 여기서 CLI에 묻는다.
                Ok(status) if cfg!(target_os = "macos") && status.success() => {
                    (Some(i32::from(!signed_in(&home))), false)
                }
                Ok(status) => (status.code(), false),
                Err(e) => {
                    tracing::error!("cannot wait for claude: {e}");
                    (None, false)
                }
            }
        }
        Err(e) => {
            tracing::error!("cannot start claude: {e}");
            (None, true)
        }
    };
    let mut extra = Vec::new();
    if let Some(code) = code {
        // 음수 코드(Windows NTSTATUS 등)도 하이픈 없이 넘기려고 32비트 부호 없는 값으로 보낸다.
        extra.extend(["--code".to_owned(), (code as u32).to_string()]);
    }
    if spawn_failed {
        extra.push("--spawn-failed".to_owned());
    }
    match report(&job, "end", &extra) {
        Ok(v) => {
            if let Some(message) = v.get("message").and_then(Value::as_str) {
                say(message);
            }
            if v.get("state").and_then(Value::as_str) == Some("done") {
                0
            } else {
                EXIT_FAILED
            }
        }
        Err(e) => {
            tracing::error!("{e}");
            EXIT_FAILED
        }
    }
}
