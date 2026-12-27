//! helper `run` 모드: 터미널 셸이 실행하는 계정 실행 줄의 실행 파일 쪽.
//!
//! 준비(인자 해석, 토큰·프롬프트 파일 소비, 실행 ID, Tasty CLI로 플러그인의 `account-run` 호출)를 끝낸 뒤
//! 자식 `claude`를 PATH에서 찾아 실행한다. 계정 홈은 자식 환경(`CLAUDE_CONFIG_DIR`)에만 준다. 이
//! 프로세스와 플러그인 프로세스의 환경은 바꾸지 않는다.
//!
//! Unix는 자신을 `claude`로 바꾼다(`exec`). pid·프로세스 그룹·제어 터미널이 그대로라 Tasty가 보는 전경
//! 프로세스 이름·pid와 Ctrl+C 전달이 `claude`를 직접 실행할 때와 같다. Windows는 `exec`가 없어 자식을
//! 띄우고 기다린 뒤 종료 코드를 넘긴다. 기다리는 동안 콘솔 Ctrl+C는 자식만 받는다.
//!
//! 해석에 실패하면 원인을 stderr에 쓰고 0이 아닌 코드로 끝난다. 다른 계정으로 실행하지 않는다.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use super::auth::AUTH_ENV;
use super::line::{CONTEXT_FLAG, TRIM_FLAG};
use super::shell_env::{ACCOUNT_DIR_ENV, BASE_DIR_ENV};
use super::spec::{self, RootView};

/// 자식 환경에 넣는 실행 ID 변수. 훅 명령이 `--run`으로 플러그인에 넘긴다.
pub(crate) const RUN_ID_ENV: &str = "TASTY_CLAUDE_RUN_ID";

/// 인자 오류.
const EXIT_USAGE: i32 = 2;
/// 계정 해석 실패·준비 실패. 자식을 띄우지 않았다.
const EXIT_REFUSED: i32 = 1;
/// 자식 실행 실패.
const EXIT_EXEC: i32 = 127;

/// `run` 뒤의 인자.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Args {
    pub account: String,
    pub surface: Option<u32>,
    pub agent_id: Option<String>,
    pub token_file: Option<PathBuf>,
    pub prompt_file: Option<PathBuf>,
    pub trim: bool,
    pub disable_1m_context: Option<bool>,
    pub claude: Vec<OsString>,
}

pub(crate) fn parse(args: &[OsString]) -> Result<Args, String> {
    let mut out = Args::default();
    let mut account = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let flag = arg
            .to_str()
            .ok_or_else(|| format!("unknown argument {arg:?}"))?;
        let mut value = |name: &str| {
            iter.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match flag {
            "--" => {
                out.claude = iter.cloned().collect();
                break;
            }
            "--account" => account = Some(utf8(value(flag)?, flag)?),
            "--surface" => {
                let raw = utf8(value(flag)?, flag)?;
                out.surface = Some(raw.parse().map_err(|_| format!("bad --surface {raw}"))?);
            }
            "--agent-id" => out.agent_id = Some(utf8(value(flag)?, flag)?),
            "--token-file" => out.token_file = Some(PathBuf::from(value(flag)?)),
            "--prompt-file" => out.prompt_file = Some(PathBuf::from(value(flag)?)),
            TRIM_FLAG => out.trim = true,
            CONTEXT_FLAG => {
                out.disable_1m_context = Some(match value(flag)?.to_str() {
                    Some("1") => true,
                    Some("0") => false,
                    _ => return Err(format!("{CONTEXT_FLAG} needs 0 or 1")),
                });
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    out.account = account.ok_or("--account is required")?;
    if out.trim && out.prompt_file.is_none() {
        return Err(format!("{TRIM_FLAG} needs --prompt-file"));
    }
    Ok(out)
}

fn utf8(value: OsString, flag: &str) -> Result<String, String> {
    value
        .into_string()
        .map_err(|v| format!("{flag} is not valid UTF-8: {v:?}"))
}

/// 파일을 읽고 바로 지운다. 지우지 못해도 TTL 정리가 지운다.
fn consume(path: &Path) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if let Err(e) = std::fs::remove_file(path) {
        tracing::warn!("could not remove {}: {e}", path.display());
    }
    Ok(bytes)
}

/// 끝 `\n`을 모두 지운다. POSIX 명령 치환과 같은 규칙이다(`\r`은 남긴다).
pub(crate) fn trim_trailing_newlines(mut text: String) -> String {
    while text.ends_with('\n') {
        text.pop();
    }
    text
}

/// 자식에 넘길 `--settings` 값들. 설정 인증 검사가 읽는다.
pub(crate) fn settings_values(claude: &[OsString]) -> Vec<String> {
    let mut out = Vec::new();
    let mut iter = claude.iter();
    while let Some(arg) = iter.next() {
        let arg = arg.to_string_lossy();
        if arg == "--" {
            break;
        }
        if arg == "--settings" {
            if let Some(value) = iter.next() {
                out.push(value.to_string_lossy().into_owned());
            }
        } else if let Some(value) = arg.strip_prefix("--settings=") {
            out.push(value.to_owned());
        }
    }
    out
}

/// 같은 인스턴스의 Tasty CLI. 터미널이 알려 준 인스턴스 홈(`TASTY_PARENT_HOME`)을 CLI 자식의
/// `TASTY_HOME`으로 넘긴다. 이 프로세스의 환경은 바꾸지 않는다.
pub(crate) fn host_cli(parent_home: Option<OsString>) -> Command {
    let mut cmd = Command::new(if cfg!(windows) { "tasty.exe" } else { "tasty" });
    if let Some(home) = parent_home.filter(|h| !h.is_empty()) {
        cmd.env("TASTY_HOME", home);
    }
    cmd
}

/// 준비를 마친 실행.
#[derive(Debug)]
pub(crate) struct Prepared {
    pub command: Command,
}

/// 준비 실패. 원인과 종료 코드.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Refused {
    pub code: i32,
    pub reason: String,
}

fn refused(code: i32, reason: impl Into<String>) -> Refused {
    Refused {
        code,
        reason: reason.into(),
    }
}

/// 이 프로세스의 바깥 입력. 시험이 대역을 넣는다.
pub(crate) struct Inputs {
    pub surface_env: Option<String>,
    pub parent_home: Option<OsString>,
    pub config_dir: Option<OsString>,
    pub home: Option<PathBuf>,
    pub cwd: std::io::Result<PathBuf>,
    pub pid: u32,
}

impl Inputs {
    pub(super) fn from_process() -> Inputs {
        Inputs {
            surface_env: std::env::var("TASTY_SURFACE_ID").ok(),
            parent_home: std::env::var_os("TASTY_PARENT_HOME"),
            config_dir: super::shell_env::base_config_dir_from_env(),
            home: directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf()),
            cwd: std::env::current_dir(),
            pid: std::process::id(),
        }
    }
}

/// 인자를 해석하고 파일을 소비하고 계정을 해석해 자식 명령을 만든다.
pub(crate) fn prepare(raw: &[OsString], inputs: Inputs) -> Result<Prepared, Refused> {
    let args = parse(raw).map_err(|e| refused(EXIT_USAGE, e))?;
    // 파일은 해석 전에 소비한다. 실행이 거절돼도 토큰·프롬프트 파일이 남지 않는다.
    let token = args
        .token_file
        .as_deref()
        .map(consume)
        .transpose()
        .map_err(|e| refused(EXIT_REFUSED, e))?
        .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned());
    let prompt = args
        .prompt_file
        .as_deref()
        .map(consume)
        .transpose()
        .map_err(|e| refused(EXIT_REFUSED, e))?
        .map(|bytes| {
            let text = String::from_utf8(bytes).map_err(|_| "the prompt is not valid UTF-8")?;
            if text.contains('\0') {
                return Err("the prompt contains a NUL character");
            }
            Ok(if args.trim {
                trim_trailing_newlines(text)
            } else {
                text
            })
        })
        .transpose()
        .map_err(|e| refused(EXIT_REFUSED, e))?;
    let run_id = super::line::new_run_id().map_err(|e| refused(EXIT_REFUSED, e.to_string()))?;
    let cwd = inputs
        .cwd
        .map_err(|e| refused(EXIT_REFUSED, format!("current directory: {e}")))?;
    let base = inputs.config_dir.clone();
    let root = spec::resolve_root(inputs.config_dir, inputs.home);
    let surface = args
        .surface
        .or_else(|| inputs.surface_env.as_deref().and_then(|s| s.parse().ok()));

    let mut cli = host_cli(inputs.parent_home);
    cli.args([
        "claude",
        "account-run",
        "--account",
        &args.account,
        "--run-id",
        &run_id,
    ]);
    cli.args(["--pid", &inputs.pid.to_string()]);
    cli.arg("--cwd").arg(&cwd);
    if let Some(sid) = surface {
        cli.args(["--surface", &sid.to_string()]);
    }
    match &root {
        RootView::Path(path) => {
            cli.arg("--root").arg(path);
        }
        RootView::Unsupported(kind) => {
            cli.args(["--root-unsupported", kind.as_arg()]);
        }
    }
    let settings = settings_values(&args.claude);
    if !settings.is_empty() {
        let json =
            serde_json::to_string(&settings).map_err(|e| refused(EXIT_REFUSED, e.to_string()))?;
        cli.args(["--settings-json", &json]);
    }
    let home = account_run(cli)?;

    let mut command = Command::new("claude");
    command.args(&args.claude);
    if let Some(prompt) = prompt {
        command.arg("--").arg(prompt);
    }
    command.env(RUN_ID_ENV, &run_id);
    if let Some(disabled) = args.disable_1m_context {
        command.env(
            crate::session_options::DISABLE_1M_CONTEXT_ENV,
            if disabled { "1" } else { "0" },
        );
    }
    // 터미널 환경에 든 다른 계정의 홈을 물려주지 않는다.
    match home {
        Some(home) => {
            command.env(BASE_DIR_ENV, base.unwrap_or_default());
            command.env(ACCOUNT_DIR_ENV, &home);
            command.env("CLAUDE_CONFIG_DIR", home);
            for name in AUTH_ENV {
                command.env_remove(name);
            }
        }
        None => {
            command.env_remove(BASE_DIR_ENV).env_remove(ACCOUNT_DIR_ENV);
            match base {
                Some(base) => command.env("CLAUDE_CONFIG_DIR", base),
                None => command.env_remove("CLAUDE_CONFIG_DIR"),
            };
        }
    }
    if let Some(agent) = &args.agent_id {
        if let Some(sid) = args.surface {
            command.env("TASTY_SURFACE_ID", sid.to_string());
        }
        command.env("TASTY_AGENT_ID", agent);
        if let Some(token) = token.filter(|t| !t.is_empty()) {
            command.env("TASTY_SESSION_TOKEN", token);
        }
    }
    Ok(Prepared { command })
}

/// 플러그인의 `account-run`을 부르고 계정 홈을 받는다(System default면 없음).
fn account_run(mut cli: Command) -> Result<Option<PathBuf>, Refused> {
    let out = cli
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| refused(EXIT_REFUSED, format!("cannot run the tasty CLI: {e}")))?;
    if !out.status.success() {
        return Err(refused(
            EXIT_REFUSED,
            format!(
                "the account was not resolved (tasty CLI exited with {}); claude was not started",
                out.status
            ),
        ));
    }
    let value: Value = serde_json::from_slice(&out.stdout).map_err(|e| {
        refused(
            EXIT_REFUSED,
            format!("unexpected account-run response: {e}"),
        )
    })?;
    match value.get("home") {
        Some(Value::String(home)) if Path::new(home).is_absolute() => Ok(Some(PathBuf::from(home))),
        Some(Value::Null) => Ok(None),
        _ => Err(refused(
            EXIT_REFUSED,
            format!("unexpected account-run response: {value}"),
        )),
    }
}

/// `run` 모드 진입점. 종료 코드를 돌려준다(Unix 성공은 돌아오지 않는다).
pub(crate) fn main(args: &[OsString]) -> i32 {
    match prepare(args, Inputs::from_process()) {
        Ok(prepared) => launch(prepared.command),
        Err(Refused { code, reason }) => {
            tracing::error!("{reason}");
            code
        }
    }
}

#[cfg(unix)]
pub(super) fn launch(mut command: Command) -> i32 {
    use std::os::unix::process::CommandExt;
    let error = command.exec();
    tracing::error!("cannot start {}: {error}", program_name(&command));
    EXIT_EXEC
}

#[cfg(windows)]
pub(super) fn launch(mut command: Command) -> i32 {
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            tracing::error!("cannot start {}: {error}", program_name(&command));
            return EXIT_EXEC;
        }
    };
    // 띄운 뒤에 건다. 이 설정은 뒤에 만드는 자식에 물려지므로 `claude`는 Ctrl+C를 그대로 받는다.
    super::console::ignore_ctrl_c();
    match child.wait() {
        Ok(status) => status.code().unwrap_or(EXIT_EXEC),
        Err(error) => {
            tracing::error!("cannot wait for {}: {error}", program_name(&command));
            EXIT_EXEC
        }
    }
}

fn program_name(command: &Command) -> String {
    Path::new(command.get_program())
        .file_name()
        .unwrap_or(OsStr::new("claude"))
        .to_string_lossy()
        .into_owned()
}
