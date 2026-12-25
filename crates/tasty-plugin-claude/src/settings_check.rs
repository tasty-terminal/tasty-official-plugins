//! 권한 모드 설정 검사. 설정을 읽기만 하고 바꾸지 않는다.
//!
//! 상수 단계는 실행 경로([`crate::handlers::resolve_permission_mode`])와 같은 정규화
//! ([`crate::handlers::normalize_stored_mode`])로 판정한다. 설치판 단계는 플러그인 프로세스에서 찾은
//! claude를 격리한 임시 폴더에서 `--version`과 `--help`가 붙은 인자로만 실행해 파서가 값을 받는지
//! 본다. 모델 호출은 없다. 실제 실행은 claude를 자식 셸에서 찾으므로 결과가 다를 수 있다.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::{DeferredReply, IpcMethodError, i18n::Translator};

use crate::handlers::{
    PERMISSION_MODE_FLAG, PERMISSION_MODE_SETTING_KEY, StoredMode, normalize_stored_mode,
    permission_mode_flag, stored_choices, t_named,
};

/// 응답 형식 표시. 이 플러그인이 정한 형식이고 맞출 본체 계약은 없다.
pub(crate) const FORMAT: &str = "draft-1";
/// 설치판이 값을 거절하면 저장을 막는다. 이 판단은 여기 한 곳에서 정한다.
pub(crate) const INSTALLED_REJECTION_BLOCKS: bool = true;
/// 설정 조회부터 마지막 정리까지 한 호출의 기한. 호스트가 namespace 요청의 응답을 기다리는 기한보다 짧다.
pub(crate) const CALL_DEADLINE: Duration = Duration::from_secs(60);
/// 설치판 실행 한 번의 상한.
pub(crate) const RUN_LIMIT: Duration = Duration::from_secs(10);
/// 기한 안에 진행 중 자식의 정리와 임시 폴더 지우기를 끝내려고 남겨 두는 시간.
pub(crate) const CLEANUP_RESERVE: Duration = Duration::from_secs(5);
/// 임시 폴더 이름 앞부분.
pub(crate) const TEMP_PREFIX: &str = "tasty-claude-settings-check-";
/// 설치판이 권한 모드 파싱 오류로 거절해야 하는 대조값. 허용 목록과 겹치지 않는다.
pub(crate) const CONTROL_VALUE: &str = "tasty-settings-check-control";
/// 호스트가 플러그인 프로세스에 넣는 값. 검사하는 claude에 넘기지 않는다.
pub(crate) const HOST_ENV: [&str; 9] = [
    "TASTY_PLUGIN_ID",
    "TASTY_PLUGIN_DIR",
    "TASTY_PLUGIN_DATA_DIR",
    "TASTY_PLUGIN_CONFIG_PATH",
    "TASTY_PLUGIN_LOG_PATH",
    "TASTY_HOST_IPC_PORT",
    "TASTY_PLUGIN_TOKEN",
    "TASTY_HOST_API_VERSION",
    "TASTY_PLUGIN_HANDLE_ENDPOINT",
];
/// 검사하는 설정 키.
const KEY: &str = PERMISSION_MODE_SETTING_KEY;

/// 설치판 한 번 실행의 결과. 자식 정리가 끝난 뒤의 값이다.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Ran {
    /// 끝났다. 신호로 끝나 종료 코드가 없으면 `rc`는 None이다.
    Exited {
        rc: Option<i32>,
        stdout: String,
        stderr: String,
    },
    /// 실행 상한에 걸렸다.
    TimedOut,
}

/// 실행을 시작하지 못한 이유.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SpawnError {
    /// 프로세스를 띄우지 못했다.
    NotStarted(String),
    /// 격리 폴더를 만들지 못했거나, 띄웠지만 정리 단위에 묶지 못해 끝냈다.
    Isolation(String),
}

/// 실행 중인 검사 자식.
pub(crate) trait ProbeChild {
    /// 출력이 끝나기를 `limit`까지 기다린다. 시간 초과면 false.
    fn wait(&mut self, limit: Duration) -> bool;
    /// 그룹·Job 전체의 종료를 시도하고 자식을 회수한다. 정상 종료 뒤에도 부른다.
    fn stop(&mut self) -> Option<i32>;
    /// 모은 stdout·stderr.
    fn output(&mut self) -> (String, String);
    /// unix 시험이 실제 자식의 회수 여부를 보려고 쓰는 PID.
    #[cfg(all(test, unix))]
    fn pid(&self) -> Option<u32> {
        None
    }
}

/// 격리한 검사 실행 하나.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProbeCommand {
    pub(crate) args: Vec<String>,
    /// 원 환경 위에 덮어쓰는 환경 변수.
    pub(crate) envs: Vec<(String, PathBuf)>,
    /// 원 환경에서 지우는 환경 변수.
    pub(crate) remove: Vec<String>,
    pub(crate) cwd: PathBuf,
}

/// 설치판을 찾고 실행하는 수단. 시험은 가짜를 넣는다.
pub(crate) trait Installed {
    /// 플러그인 프로세스의 PATH로 claude를 찾는다.
    fn locate(&mut self) -> Result<PathBuf, String>;
    /// 새 임시 폴더를 만든다.
    fn make_dir(&mut self) -> std::io::Result<PathBuf>;
    /// 찾은 claude를 격리해 띄운다.
    fn spawn(&mut self, command: &ProbeCommand) -> Result<Box<dyn ProbeChild>, SpawnError>;
    /// 임시 폴더를 지운다.
    fn remove_dir(&mut self, dir: &Path) -> std::io::Result<()>;
    /// 지금 시각.
    fn now(&self) -> Instant;
}

/// 한 호출의 시간 한도.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) deadline: Instant,
    pub(crate) run: Duration,
    pub(crate) reserve: Duration,
}

/// 검사 요청.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Request {
    pub(crate) proposed: Option<Map<String, Value>>,
    pub(crate) check_installed: bool,
}

/// IPC 인자를 요청으로 바꾼다. `proposed`는 객체나 객체를 담은 JSON 문자열이어야 한다.
/// 이 플러그인 키가 아닌 제안 키는 판정에 쓰지 않는다.
pub(crate) fn parse_request(params: &Value, tr: &Translator) -> Result<Request, IpcMethodError> {
    let bad = || IpcMethodError::invalid_params(tr.t("claude.settings_check.bad_proposed"));
    let proposed = match params.get("proposed") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => Some(map.clone()),
        Some(Value::String(text)) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(map)) => Some(map),
            _ => return Err(bad()),
        },
        Some(_) => return Err(bad()),
    };
    let flag = |key: &str| params.get(key).and_then(Value::as_bool);
    let check_installed =
        flag("check_installed").unwrap_or(true) && !flag("skip_installed").unwrap_or(false);
    Ok(Request {
        proposed,
        check_installed,
    })
}

/// 한 키의 조회 결과. 조회 실패면 오류 문자열.
pub(crate) type Read = Result<Option<Value>, String>;

/// 설정 하나를 남은 시간 안에서 읽는 곳.
pub(crate) trait SettingsSource {
    /// 호스트 응답을 `limit`까지만 기다린다.
    fn read(&self, key: &str, limit: Duration) -> Read;
}

impl<H: HostCall> SettingsSource for H {
    fn read(&self, key: &str, limit: Duration) -> Read {
        self.call_within(
            "settings.get_plugin_setting",
            json!({ "storage_key": key }),
            limit,
        )
        .map(|v| v.get("value").cloned())
        .map_err(|e| e.to_string())
    }
}

/// 설정 키를 호출 기한 안에서 한 번 읽는다. 기한에 닿았으면 두 번째 값이 true다.
fn read_setting(
    source: &dyn SettingsSource,
    now: &dyn Fn() -> Instant,
    deadline: Instant,
    tr: &Translator,
) -> (Read, bool) {
    let left = deadline.saturating_duration_since(now());
    if left.is_zero() {
        let detail = tr.t("claude.settings_check.deadline_exceeded").to_string();
        return (Err(detail), true);
    }
    let read = source.read(KEY, left);
    (read, now() >= deadline)
}

/// 조회 결과를 실행 경로와 같은 규칙으로 정규화한다.
fn normalize(read: &Read) -> StoredMode {
    match read {
        Err(e) => StoredMode::Unreadable(e.clone()),
        Ok(v) => normalize_stored_mode(v.as_ref()),
    }
}

fn status(mode: &StoredMode) -> &'static str {
    match mode {
        StoredMode::Unreadable(_) => "unreadable",
        StoredMode::Invalid(_) => "invalid",
        StoredMode::Unset | StoredMode::Valid(_) => "ok",
    }
}

/// 실행 경로가 붙일 인자. 값이 없거나 정상 값이 아니면 빈 문자열.
fn flags(mode: &StoredMode) -> String {
    match mode {
        StoredMode::Valid(v) => permission_mode_flag(Some(v)).trim_start().to_string(),
        _ => String::new(),
    }
}

/// 설치판에 넘겨 볼 값. 정상 값이 있을 때만.
fn probe_value(mode: &StoredMode) -> Option<&str> {
    match mode {
        StoredMode::Valid(v) => Some(v),
        _ => None,
    }
}

/// 항목의 설치판 결과.
#[derive(Debug, Clone, PartialEq)]
enum InstalledResult {
    Accepted,
    /// 파서 진단 줄.
    RejectedValue(String),
    /// 옵션이 없다는 설명.
    RejectedFlag(String),
    Unchecked(String),
    Skipped,
    NotApplicable,
}

impl InstalledResult {
    fn name(&self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::RejectedValue(_) => "rejected_value",
            Self::RejectedFlag(_) => "rejected_flag",
            Self::Unchecked(_) => "unchecked",
            Self::Skipped => "skipped",
            Self::NotApplicable => "not_applicable",
        }
    }

    fn rejected(&self) -> Option<&str> {
        match self {
            Self::RejectedValue(line) | Self::RejectedFlag(line) => Some(line),
            _ => None,
        }
    }
}

/// `value`를 권한 모드 파싱 오류로 거절한 진단 줄. rc 1이고 그 옵션과 그 값을 함께 든 줄만 인정한다.
/// 옵션 이름 바로 뒤는 값 이름 앞의 공백이나 닫는 따옴표여야 한다. 이름이 더 긴 옵션은 다른 옵션이다.
fn parse_rejection(value: &str, ran: &Ran) -> Option<String> {
    let Ran::Exited {
        rc: Some(1),
        stderr,
        ..
    } = ran
    else {
        return None;
    };
    let option = format!("error: option '{PERMISSION_MODE_FLAG}");
    let argument = format!("argument '{value}' is invalid");
    stderr
        .lines()
        .map(str::trim)
        .find(|line| {
            line.strip_prefix(&option)
                .is_some_and(|rest| rest.starts_with([' ', '\'']))
                && line.contains(&argument)
        })
        .map(str::to_string)
}

/// 저장값 실행의 rc와 stderr로 설치판 결과를 정한다.
fn classify(value: &str, ran: &Ran) -> InstalledResult {
    let (rc, stdout, stderr) = match ran {
        Ran::TimedOut => return InstalledResult::Unchecked("timed out".into()),
        Ran::Exited { rc, stdout, stderr } => (*rc, stdout, stderr),
    };
    if rc == Some(0) {
        return InstalledResult::Accepted;
    }
    match parse_rejection(value, ran) {
        Some(line) => InstalledResult::RejectedValue(line),
        None => InstalledResult::Unchecked(exit_summary(rc, stdout, stderr)),
    }
}

/// `--help` 출력의 옵션 줄에 권한 모드 옵션이 있는가. 옵션 줄은 `-`로 시작하고 그 앞부분의 옵션
/// 이름들 가운데 하나가 그 옵션이다.
fn help_lists_option(stdout: &str) -> bool {
    stdout
        .lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with('-'))
        .any(|line| {
            line.split_whitespace()
                .map(|word| word.trim_end_matches(','))
                .take_while(|word| word.starts_with('-'))
                .any(|word| word == PERMISSION_MODE_FLAG)
        })
}

/// `--version` 출력에서 판 번호가 든 첫 줄. 판 번호는 낱말 전체가 `숫자.숫자[.숫자…]` 뒤에
/// `-prerelease`와 `+build`만 붙은 꼴이다(앞의 `v`는 허용, 예: `2.1.334`, `v1.2.3-beta.1`).
/// 그런 낱말이 없으면 판 번호를 얻지 못한 것이다.
fn version_line(stdout: &str) -> Option<String> {
    fn is_version(word: &str) -> bool {
        let word = word.strip_prefix('v').unwrap_or(word);
        let (word, build) = match word.split_once('+') {
            Some((word, build)) => (word, Some(build)),
            None => (word, None),
        };
        let (core, pre) = match word.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (word, None),
        };
        // prerelease·build는 점으로 나눈 비지 않은 영숫자·`-` 조각들이다.
        let identifiers = |s: Option<&str>| {
            s.is_none_or(|s| {
                s.split('.').all(|p| {
                    !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
            })
        };
        core.split('.').count() >= 2
            && core
                .split('.')
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
            && identifiers(pre)
            && identifiers(build)
    }
    stdout
        .lines()
        .map(str::trim)
        .find(|l| l.split_whitespace().any(is_version))
        .map(str::to_string)
}

/// 분류하지 못한 실행의 요약: rc와 `error:`로 시작하는 첫 줄, 없으면 마지막 줄.
fn exit_summary(rc: Option<i32>, stdout: &str, stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .chain(stdout.lines())
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let line = lines
        .iter()
        .find(|l| l.starts_with("error:"))
        .or(lines.last())
        .copied()
        .unwrap_or("");
    match rc {
        Some(rc) => format!("rc {rc}: {line}"),
        None => format!("ended by a signal: {line}"),
    }
}

/// 검사 단위 진단.
#[derive(Debug, Clone, PartialEq)]
struct Diagnostic {
    code: &'static str,
    detail: String,
}

impl Diagnostic {
    /// 검사에 필요한 것을 확인하지 못했다는 진단인가. 임시 폴더 정리 실패는 검사 뒤의 일이다.
    fn unverified(&self) -> bool {
        self.code != "cleanup_failed"
    }
}

/// 설치판 단계의 결과.
struct InstalledStage {
    item: InstalledResult,
    found: Option<(PathBuf, Option<String>)>,
    diagnostics: Vec<Diagnostic>,
}

/// 격리 폴더 아래로 돌릴 환경 변수.
pub(crate) fn isolated_envs(root: &Path) -> Vec<(String, PathBuf)> {
    let mut envs = vec![
        ("CLAUDE_CONFIG_DIR", root.join("claude-config")),
        ("HOME", root.join("home")),
        ("XDG_CONFIG_HOME", root.join("config")),
        ("XDG_CACHE_HOME", root.join("cache")),
        ("XDG_DATA_HOME", root.join("data")),
        ("XDG_STATE_HOME", root.join("state")),
    ];
    if cfg!(windows) {
        envs.push(("USERPROFILE", root.join("home")));
    }
    envs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// 설치판 실행 인자. 서브커맨드 이름은 쓰지 않는다.
pub(crate) fn probe_args(value: &str) -> Vec<String> {
    vec![PERMISSION_MODE_FLAG.into(), value.into(), "--help".into()]
}

/// 정리에 남겨 둔 시간을 뺀, 새 단계를 시작할 수 있는 남은 시간.
fn time_left(installed: &dyn Installed, limits: Limits) -> Option<Duration> {
    limits
        .deadline
        .checked_duration_since(installed.now())
        .and_then(|d| d.checked_sub(limits.reserve))
        .filter(|d| !d.is_zero())
}

/// 실행 하나의 결과.
enum Step {
    Ran(Ran),
    Failed(SpawnError),
    /// 새 단계를 시작할 시간이 없었다.
    OutOfTime,
}

/// 격리한 실행 하나. 기동에 걸린 시간을 빼고 다시 잰 남은 시간만 기다린다.
fn run_one(installed: &mut dyn Installed, root: &Path, args: Vec<String>, limits: Limits) -> Step {
    if time_left(&*installed, limits).is_none() {
        return Step::OutOfTime;
    }
    let command = ProbeCommand {
        args,
        envs: isolated_envs(root),
        remove: HOST_ENV.iter().map(|k| k.to_string()).collect(),
        cwd: root.to_path_buf(),
    };
    let mut child = match installed.spawn(&command) {
        Ok(child) => child,
        Err(e) => return Step::Failed(e),
    };
    let Some(left) = time_left(&*installed, limits) else {
        child.stop();
        return Step::OutOfTime;
    };
    let finished = child.wait(left.min(limits.run));
    let rc = child.stop();
    Step::Ran(if finished {
        let (stdout, stderr) = child.output();
        Ran::Exited { rc, stdout, stderr }
    } else {
        Ran::TimedOut
    })
}

/// 설치판 단계. 동기 호출 하나(탐색·기동·회수·삭제)가 막히는 것은 중간에 끊지 못하므로, 마지막
/// 정리까지 마친 뒤 기한을 넘겼으면 얻은 결과를 쓰지 않고 `deadline_exceeded`로 돌려준다.
fn run_installed(
    installed: &mut dyn Installed,
    value: Option<&str>,
    limits: Limits,
    tr: &Translator,
) -> InstalledStage {
    let mut stage = run_stages(installed, value, limits, tr);
    if installed.now() > limits.deadline {
        // 단계 중에 이미 기한 진단을 만들었어도 그 앞에서 얻은 판 번호와 대조 결과는 버린다.
        let detail = tr.t("claude.settings_check.deadline_exceeded").to_string();
        if value.is_some() {
            stage.item = InstalledResult::Unchecked(detail.clone());
        }
        if let Some((_, version)) = &mut stage.found {
            *version = None;
        }
        if !stage
            .diagnostics
            .iter()
            .any(|d| d.code == "deadline_exceeded")
        {
            stage.diagnostics.push(Diagnostic {
                code: "deadline_exceeded",
                detail,
            });
        }
    }
    stage
}

/// 기동하지 못한 실행을 항목 결과로 옮긴다. 격리 실패는 진단도 남긴다.
fn failed_item(stage: &mut InstalledStage, error: SpawnError) {
    match error {
        SpawnError::NotStarted(e) => stage.item = InstalledResult::Unchecked(e),
        SpawnError::Isolation(e) => {
            stage.item = InstalledResult::Unchecked(e.clone());
            stage.diagnostics.push(Diagnostic {
                code: "isolation_failed",
                detail: e,
            });
        }
    }
}

fn run_stages(
    installed: &mut dyn Installed,
    value: Option<&str>,
    limits: Limits,
    tr: &Translator,
) -> InstalledStage {
    let mut stage = InstalledStage {
        item: match value {
            Some(_) => InstalledResult::Unchecked(String::new()),
            None => InstalledResult::NotApplicable,
        },
        found: None,
        diagnostics: Vec::new(),
    };
    let unchecked = |stage: &mut InstalledStage, reason: &str| {
        if let InstalledResult::Unchecked(detail) = &mut stage.item
            && detail.is_empty()
        {
            *detail = reason.to_string();
        }
    };
    let out_of_time = |stage: &mut InstalledStage| {
        let detail = tr.t("claude.settings_check.deadline_exceeded").to_string();
        unchecked(stage, &detail);
        stage.diagnostics.push(Diagnostic {
            code: "deadline_exceeded",
            detail,
        });
    };
    if time_left(&*installed, limits).is_none() {
        out_of_time(&mut stage);
        return stage;
    }
    let path = match installed.locate() {
        Ok(path) => path,
        Err(e) => {
            let detail = t_named(
                tr,
                "claude.settings_check.claude_not_found",
                &[("{error}", &e)],
            );
            unchecked(&mut stage, &detail);
            stage.diagnostics.push(Diagnostic {
                code: "claude_not_found",
                detail,
            });
            return stage;
        }
    };
    stage.found = Some((path.clone(), None));
    if time_left(&*installed, limits).is_none() {
        out_of_time(&mut stage);
        return stage;
    }
    let root = match installed.make_dir() {
        Ok(root) => root,
        Err(e) => {
            let detail = t_named(
                tr,
                "claude.settings_check.isolation_failed",
                &[("{error}", &e.to_string())],
            );
            unchecked(&mut stage, &detail);
            stage.diagnostics.push(Diagnostic {
                code: "isolation_failed",
                detail,
            });
            return stage;
        }
    };

    let deadline_hit = 'runs: {
        // ① 판 번호.
        match run_one(installed, &root, vec!["--version".into()], limits) {
            Step::OutOfTime => break 'runs true,
            Step::Ran(Ran::Exited {
                rc: Some(0),
                stdout,
                ..
            }) => match version_line(&stdout) {
                Some(line) => {
                    if let Some((_, version)) = &mut stage.found {
                        *version = Some(line);
                    }
                }
                // rc 0이어도 판 번호를 얻지 못하면 확인하지 못한 것이다.
                None => stage.diagnostics.push(Diagnostic {
                    code: "version_failed",
                    detail: format!("rc 0 without a version number: {:?}", stdout.trim()),
                }),
            },
            Step::Ran(ran) => {
                let detail = match ran {
                    Ran::Exited { rc, stdout, stderr } => exit_summary(rc, &stdout, &stderr),
                    Ran::TimedOut => "timed out".to_string(),
                };
                stage.diagnostics.push(Diagnostic {
                    code: "version_failed",
                    detail,
                });
            }
            Step::Failed(SpawnError::NotStarted(e)) => stage.diagnostics.push(Diagnostic {
                code: "version_failed",
                detail: e,
            }),
            Step::Failed(SpawnError::Isolation(e)) => stage.diagnostics.push(Diagnostic {
                code: "isolation_failed",
                detail: e,
            }),
        }
        let Some(value) = value else {
            break 'runs false;
        };
        let shown = path.to_string_lossy();

        // ② 옵션이 있는지. 모르는 옵션도 `--help`와 함께면 받아들이므로 도움말 출력으로 본다.
        match run_one(installed, &root, vec!["--help".into()], limits) {
            Step::OutOfTime => break 'runs true,
            Step::Failed(e) => {
                failed_item(&mut stage, e);
                break 'runs false;
            }
            Step::Ran(Ran::Exited {
                rc: Some(0),
                stdout,
                ..
            }) => {
                if !help_lists_option(&stdout) {
                    stage.item = InstalledResult::RejectedFlag(t_named(
                        tr,
                        "claude.settings_check.no_option",
                        &[("{path}", &shown), ("{flag}", PERMISSION_MODE_FLAG)],
                    ));
                    break 'runs false;
                }
            }
            Step::Ran(ran) => {
                stage.item = InstalledResult::Unchecked(match ran {
                    Ran::Exited { rc, stdout, stderr } => exit_summary(rc, &stdout, &stderr),
                    Ran::TimedOut => "timed out".to_string(),
                });
                break 'runs false;
            }
        }

        // ③ 값 검사가 `--help`보다 먼저 도는지 대조값으로 본다.
        match run_one(installed, &root, probe_args(CONTROL_VALUE), limits) {
            Step::OutOfTime => break 'runs true,
            Step::Failed(e) => {
                failed_item(&mut stage, e);
                break 'runs false;
            }
            Step::Ran(ran) if parse_rejection(CONTROL_VALUE, &ran).is_some() => {}
            Step::Ran(ran) => {
                let reason = match ran {
                    Ran::Exited { rc, stdout, stderr } => exit_summary(rc, &stdout, &stderr),
                    Ran::TimedOut => "timed out".to_string(),
                };
                stage.item = InstalledResult::Unchecked(t_named(
                    tr,
                    "claude.settings_check.control_failed",
                    &[("{value}", CONTROL_VALUE), ("{reason}", &reason)],
                ));
                break 'runs false;
            }
        }

        // ④ 저장값.
        match run_one(installed, &root, probe_args(value), limits) {
            Step::OutOfTime => break 'runs true,
            Step::Failed(e) => failed_item(&mut stage, e),
            Step::Ran(ran) => stage.item = classify(value, &ran),
        }
        false
    };
    if deadline_hit {
        out_of_time(&mut stage);
    }
    if let Err(e) = installed.remove_dir(&root) {
        stage.diagnostics.push(Diagnostic {
            code: "cleanup_failed",
            detail: format!("{}: {e}", root.display()),
        });
    }
    stage
}

/// 검사를 끝까지 하고 응답을 만든다. 입력 오류는 [`parse_request`]가 이미 걸렀다.
pub(crate) fn check(
    source: &dyn SettingsSource,
    request: &Request,
    installed: &mut dyn Installed,
    limits: Limits,
    tr: &Translator,
) -> Value {
    check_with(
        source,
        request,
        installed,
        limits,
        tr,
        INSTALLED_REJECTION_BLOCKS,
    )
}

/// [`check`]의 본체. `rejection_blocks`가 설치판 거절의 항목 차단과 저장 판단을 함께 정한다.
fn check_with(
    source: &dyn SettingsSource,
    request: &Request,
    installed: &mut dyn Installed,
    limits: Limits,
    tr: &Translator,
    rejection_blocks: bool,
) -> Value {
    let (stored, late) = read_setting(source, &|| installed.now(), limits.deadline, tr);
    let proposal = request.proposed.is_some();
    // 항목이 하나라 제안의 영향을 받는 키는 제안에 그 키가 있을 때뿐이다.
    let affected = request
        .proposed
        .as_ref()
        .is_some_and(|map| map.contains_key(KEY));
    let after: Read = match &request.proposed {
        Some(map) if affected => Ok(map.get(KEY).cloned()),
        _ => stored,
    };
    let state = normalize(&after);
    let value_to_probe = probe_value(&state);

    let mut stage = if request.check_installed && !late {
        run_installed(installed, value_to_probe, limits, tr)
    } else {
        InstalledStage {
            item: match value_to_probe {
                Some(_) if request.check_installed => InstalledResult::Unchecked(
                    tr.t("claude.settings_check.deadline_exceeded").to_string(),
                ),
                Some(_) => InstalledResult::Skipped,
                None => InstalledResult::NotApplicable,
            },
            found: None,
            diagnostics: Vec::new(),
        }
    };
    if late {
        stage.diagnostics.push(Diagnostic {
            code: "deadline_exceeded",
            detail: tr.t("claude.settings_check.deadline_exceeded").to_string(),
        });
    }

    let result = &stage.item;
    let status = status(&state);
    let rejected = result.rejected().map(str::to_string);
    // 설치판 거절이 막는지는 여기서 한 번 정하고 항목 차단과 저장 판단이 같이 쓴다.
    let rejection_blocking = if rejection_blocks {
        rejected.as_deref()
    } else {
        None
    };
    let blocking = status != "ok" || rejection_blocking.is_some();
    let runnable = !blocking;
    let all_ok = status == "ok" && rejected.is_none();
    // 제안과 무관한 키의 조회 실패는 필요한 확인의 실패가 아니다.
    let complete = stage.diagnostics.iter().all(|d| !d.unverified())
        && !matches!(result, InstalledResult::Unchecked(_))
        && !(status == "unreadable" && (!proposal || affected));
    let value = match &after {
        Ok(Some(v)) => v.clone(),
        _ => Value::Null,
    };
    let detail = item_detail(&state, result, &stage, tr);
    let origin = if !proposal || !blocking {
        Value::Null
    } else {
        let introduced = (status == "invalid" || rejected.is_some()) && affected;
        json!(if introduced {
            "introduced"
        } else {
            "pre_existing"
        })
    };
    // 저장 판단: 제안값 모드는 이번 변경이 만든 오류와 영향 키의 확인 실패, 저장값 모드는
    // 모든 오류가 막는다. 설치판 확인 실패는 어느 쪽이든 막는다.
    let counts = !proposal || origin == json!("introduced");
    let code = match (status, rejection_blocking, result) {
        ("unreadable", _, _) if !proposal || affected => Some("unreadable"),
        ("invalid", _, _) if counts => Some("invalid"),
        ("ok", Some(_), _) if counts => Some("rejected_by_installed"),
        (_, _, InstalledResult::Unchecked(_)) => Some("installed_unchecked"),
        _ => None,
    };
    let mut blockers = Vec::new();
    if let Some(code) = code {
        // 거절 사유는 파서 진단 줄 그대로다. 항목의 표시 문장은 `detail`에 따로 있다.
        let reason = match (code, rejection_blocking) {
            ("rejected_by_installed", Some(line)) => line.to_string(),
            _ => detail.clone(),
        };
        blockers.push(json!({ "code": code, "key": KEY, "detail": reason }));
    }
    for d in stage.diagnostics.iter().filter(|d| d.unverified()) {
        blockers.push(json!({ "code": d.code, "key": null, "detail": d.detail }));
    }
    let item = json!({
        "key": KEY,
        "source": if affected { "proposed" } else { "stored" },
        "value": value,
        "status": status,
        "installed": result.name(),
        "blocking": blocking,
        "origin": origin,
        "effective_flags": if blocking { String::new() } else { flags(&state) },
        "allowed": stored_choices(),
        "detail": detail,
    });
    json!({
        "format": FORMAT,
        "mode": if proposal { "proposed" } else { "stored" },
        "ok": complete && all_ok,
        "complete": complete,
        "runnable": runnable,
        "installed_check": if request.check_installed { "done" } else { "skipped" },
        "save_allowed": blockers.is_empty(),
        "save_blockers": blockers,
        "effective_flags": if runnable { json!(flags(&state)) } else { Value::Null },
        "diagnostics": stage
            .diagnostics
            .iter()
            .map(|d| json!({ "code": d.code, "detail": d.detail }))
            .collect::<Vec<_>>(),
        "claude": stage.found.as_ref().map(|(path, version)| json!({
            "path": path.to_string_lossy(),
            "version": version,
            "resolved_in": "plugin_process",
        })),
        "items": [item],
    })
}

/// 항목의 사람이 읽는 한 줄.
fn item_detail(
    state: &StoredMode,
    result: &InstalledResult,
    stage: &InstalledStage,
    tr: &Translator,
) -> String {
    match state {
        StoredMode::Unreadable(e) => {
            return t_named(
                tr,
                "claude.settings_check.unreadable",
                &[("{key}", KEY), ("{error}", e)],
            );
        }
        StoredMode::Invalid(_) => {
            return t_named(tr, "claude.settings_check.invalid", &[("{key}", KEY)]);
        }
        StoredMode::Unset | StoredMode::Valid(_) => {}
    }
    let path = stage
        .found
        .as_ref()
        .map(|(p, _)| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    match result {
        InstalledResult::RejectedValue(line) => t_named(
            tr,
            "claude.settings_check.rejected",
            &[("{path}", &path), ("{line}", line)],
        ),
        InstalledResult::RejectedFlag(text) => text.clone(),
        InstalledResult::Accepted => {
            t_named(tr, "claude.settings_check.accepted", &[("{path}", &path)])
        }
        InstalledResult::Unchecked(reason) => t_named(
            tr,
            "claude.settings_check.unchecked",
            &[("{reason}", reason)],
        ),
        InstalledResult::Skipped | InstalledResult::NotApplicable => String::new(),
    }
}

/// 미룬 답을 보낼 곳. SDK의 지연 응답과 시험의 기록기가 구현한다.
pub(crate) trait Reply: Send {
    fn send(self: Box<Self>, result: Result<Value, IpcMethodError>);
}

impl Reply for DeferredReply {
    fn send(self: Box<Self>, result: Result<Value, IpcMethodError>) {
        if !DeferredReply::send(*self, result) {
            tracing::warn!("the claude settings check reply did not reach the host");
        }
    }
}

/// 설정 검사기. 검사 스레드에 번역기를 넘기려고 따로 만든 번역기를 갖는다.
pub(crate) struct Checker {
    tr: Translator,
}

impl Checker {
    pub(crate) fn new(tr: Translator) -> Self {
        Self { tr }
    }

    /// 다른 스레드에서 쓸 번역기. 번역기는 복제할 수 없어 이 검사기의 것을 함께 쓴다.
    pub(crate) fn translator(&self) -> &Translator {
        &self.tr
    }
}

/// 설치판을 새로 만드는 함수. 검사 스레드 안에서 부른다.
type MakeInstalled = Box<dyn FnOnce() -> Box<dyn Installed> + Send>;

/// IPC `claude.settings_check`. 설정을 읽기만 하고 실제 설치판을 격리해 실행한다.
/// 답을 미룰 수 있으면 다른 스레드에서 검사하고 미룬 답으로 보낸다(이때 돌려주는 값은 쓰이지 않는다).
/// 미룰 수 없으면 여기서 처리한다. 호출마다 새 임시 폴더와 자기 기한을 쓰므로 동시 호출을 막지 않는다.
pub(crate) fn handle<H>(
    checker: &Arc<Checker>,
    host: &H,
    params: &Value,
    defer: impl FnOnce() -> Option<Box<dyn Reply>>,
) -> Result<Value, IpcMethodError>
where
    H: HostCall + Clone + Send + 'static,
{
    handle_with(
        checker,
        host,
        params,
        defer,
        Box::new(|| Box::new(real::System::default()) as Box<dyn Installed>),
    )
}

fn handle_with<S>(
    checker: &Arc<Checker>,
    source: &S,
    params: &Value,
    defer: impl FnOnce() -> Option<Box<dyn Reply>>,
    make_installed: MakeInstalled,
) -> Result<Value, IpcMethodError>
where
    S: SettingsSource + Clone + Send + 'static,
{
    let request = parse_request(params, &checker.tr)?;
    let Some(reply) = defer() else {
        return Ok(run(&checker.tr, source, &request, make_installed()));
    };
    let checker = Arc::clone(checker);
    let source = source.clone();
    let spawned = std::thread::Builder::new()
        .name("claude-settings-check".to_owned())
        .spawn(move || {
            let out = run(&checker.tr, &source, &request, make_installed());
            reply.send(Ok(out));
        });
    // 스레드를 만들지 못하면 넘긴 답이 버려지고, SDK가 미룬 답을 오류로 보낸다.
    if let Err(e) = spawned {
        tracing::warn!("could not start the claude settings check thread: {e}");
    }
    Ok(Value::Null)
}

fn run(
    tr: &Translator,
    source: &dyn SettingsSource,
    request: &Request,
    mut installed: Box<dyn Installed>,
) -> Value {
    let limits = Limits {
        deadline: installed.now() + CALL_DEADLINE,
        run: RUN_LIMIT,
        reserve: CLEANUP_RESERVE,
    };
    check(source, request, installed.as_mut(), limits, tr)
}

/// 실제 설치판 실행.
mod real {
    use std::io::Read as _;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::{Installed, ProbeChild, ProbeCommand, SpawnError, TEMP_PREFIX};

    /// 자식을 끝낼 때 SIGTERM 뒤 기다리는 시간.
    const STOP_GRACE: Duration = Duration::from_millis(500);
    /// 출력이 닫힌 뒤 직접 자식의 종료를 확인하는 간격.
    const EXIT_POLL: Duration = Duration::from_millis(20);

    #[derive(Default)]
    pub(super) struct System {
        execution: Option<tasty_utils::execution::ExecutionContext>,
    }

    impl Installed for System {
        fn locate(&mut self) -> Result<PathBuf, String> {
            let execution = tasty_utils::execution::ExecutionContext::capture("claude")
                .map_err(|e| e.to_string())?;
            let path = execution.executable.clone();
            self.execution = Some(execution);
            Ok(path)
        }

        fn make_dir(&mut self) -> std::io::Result<PathBuf> {
            let mut bytes = [0u8; 8];
            getrandom::fill(&mut bytes).map_err(|e| std::io::Error::other(e.to_string()))?;
            let name: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            let dir = std::env::temp_dir().join(format!("{TEMP_PREFIX}{name}"));
            std::fs::create_dir(&dir)?;
            Ok(dir)
        }

        fn spawn(&mut self, command: &ProbeCommand) -> Result<Box<dyn ProbeChild>, SpawnError> {
            let execution = self
                .execution
                .as_ref()
                .ok_or_else(|| SpawnError::NotStarted("claude was not located".into()))?;
            let cmd = command_for(execution, command)?;
            let mut child = tasty_reaper::spawn_bound_to_host(cmd)
                .map_err(|e| SpawnError::NotStarted(e.to_string()))?;
            #[cfg(windows)]
            let job = match tasty_reaper::JobObject::new().and_then(|job| {
                job.assign_pid(child.id())?;
                Ok(job)
            }) {
                Ok(job) => job,
                Err(e) => {
                    let _ = tasty_reaper::terminate_process_group(&mut child, STOP_GRACE);
                    return Err(SpawnError::Isolation(e.to_string()));
                }
            };
            let (tx, rx) = mpsc::channel();
            for (index, pipe) in [
                child
                    .stdout
                    .take()
                    .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
                child
                    .stderr
                    .take()
                    .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
            ]
            .into_iter()
            .enumerate()
            {
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let mut out = Vec::new();
                    if let Some(mut pipe) = pipe {
                        let _ = pipe.read_to_end(&mut out);
                    }
                    let _ = tx.send((index, out));
                });
            }
            Ok(Box::new(Running {
                child,
                #[cfg(windows)]
                job,
                rx,
                outputs: [None, None],
                #[cfg(not(unix))]
                exited: None,
            }))
        }

        fn remove_dir(&mut self, dir: &Path) -> std::io::Result<()> {
            std::fs::remove_dir_all(dir)
        }

        fn now(&self) -> Instant {
            Instant::now()
        }
    }

    /// 격리한 실행 명령. 호스트 IPC 변수를 지운 뒤 격리 폴더를 만들어 그 아래로 환경을 돌린다.
    pub(super) fn command_for(
        execution: &tasty_utils::execution::ExecutionContext,
        command: &ProbeCommand,
    ) -> Result<Command, SpawnError> {
        let mut cmd: Command = execution.command();
        cmd.args(&command.args)
            .current_dir(&command.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for key in &command.remove {
            cmd.env_remove(key);
        }
        for (key, value) in &command.envs {
            std::fs::create_dir_all(value)
                .map_err(|e| SpawnError::Isolation(format!("{}: {e}", value.display())))?;
            cmd.env(key, value);
        }
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        Ok(cmd)
    }

    /// 띄운 검사 자식. stdout·stderr는 스레드가 끝까지 읽는다.
    struct Running {
        child: std::process::Child,
        #[cfg(windows)]
        job: tasty_reaper::JobObject,
        rx: mpsc::Receiver<(usize, Vec<u8>)>,
        outputs: [Option<Vec<u8>>; 2],
        /// `wait`가 본 직접 자식의 종료 상태. Windows만 쓴다(핸들을 쥐고 있어 회수해도 된다).
        #[cfg(not(unix))]
        exited: Option<std::process::ExitStatus>,
    }

    impl Running {
        /// 직접 자식이 끝났는지 본다. Unix는 회수하지 않는다. 좀비가 PID와 그룹 ID를 붙잡고 있어야
        /// 그 뒤의 그룹 신호가 다른 프로세스 그룹에 가지 않는다. 회수는 그룹 신호 뒤에 stop이 한다.
        #[cfg(unix)]
        fn exited(&mut self) -> std::io::Result<bool> {
            use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
            let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
            loop {
                match waitid(WaitId::Pid(Pid::from_child(&self.child)), options) {
                    // 끝난 자식이 없으면 None이다.
                    Ok(status) => return Ok(status.is_some()),
                    Err(e) if e == rustix::io::Errno::INTR => continue,
                    Err(e) => return Err(e.into()),
                }
            }
        }

        #[cfg(not(unix))]
        fn exited(&mut self) -> std::io::Result<bool> {
            let status = self.child.try_wait()?;
            if status.is_some() {
                self.exited = status;
            }
            Ok(status.is_some())
        }
    }

    impl ProbeChild for Running {
        fn wait(&mut self, limit: Duration) -> bool {
            // 출력은 EOF까지 모두 읽는다. 끝은 직접 자식의 종료로 보고, 파이프를 먼저 닫고 나중에
            // 끝나는 래퍼의 종료 코드도 기다린다. 그룹 정리는 stop에 맡긴다.
            let deadline = Instant::now() + limit;
            while self.outputs.iter().any(Option::is_none) {
                let left = deadline.saturating_duration_since(Instant::now());
                match self.rx.recv_timeout(left) {
                    Ok((index, out)) => self.outputs[index] = Some(out),
                    Err(_) => return false,
                }
            }
            loop {
                match self.exited() {
                    Ok(true) => return true,
                    Ok(false) if Instant::now() < deadline => std::thread::sleep(EXIT_POLL),
                    Ok(false) => return false,
                    Err(e) => {
                        tracing::warn!("claude settings check: wait: {e}");
                        return false;
                    }
                }
            }
        }

        fn stop(&mut self) -> Option<i32> {
            #[cfg(windows)]
            if let Err(e) = self.job.terminate() {
                tracing::warn!("claude settings check: job terminate: {e}");
            }
            // 직접 자식이 이미 끝났어도 그룹(Windows는 Job)에 남은 하위 프로세스의 종료를 시도한다.
            // 실패는 로그에만 남긴다. Unix는 끝난 직접 자식을 이때 처음 회수하므로 돌려받는 상태가
            // 그 자식의 실제 종료 상태다.
            let ended = tasty_reaper::terminate_process_group(&mut self.child, STOP_GRACE);
            #[cfg(not(unix))]
            if let Some(status) = self.exited {
                return status.code();
            }
            match ended {
                Ok(status) => status.code(),
                Err(e) => {
                    tracing::warn!("claude settings check: stop: {e}");
                    None
                }
            }
        }

        #[cfg(all(test, unix))]
        fn pid(&self) -> Option<u32> {
            Some(self.child.id())
        }

        fn output(&mut self) -> (String, String) {
            let text = |o: &Option<Vec<u8>>| {
                String::from_utf8_lossy(o.as_deref().unwrap_or_default()).into_owned()
            };
            (text(&self.outputs[0]), text(&self.outputs[1]))
        }
    }

    /// 그룹 정리 시험용: 실제 기동 함수로 `sh -c <script>`를 띄운다. 호스트 IPC 변수는 지운다.
    #[cfg(all(test, unix))]
    pub(super) fn spawn_shell(script: &str, cwd: &Path) -> Box<dyn ProbeChild> {
        let mut system = System {
            execution: Some(
                tasty_utils::execution::ExecutionContext::capture("sh").expect("sh on PATH"),
            ),
        };
        system
            .spawn(&ProbeCommand {
                args: vec!["-c".into(), script.into()],
                envs: Vec::new(),
                remove: super::HOST_ENV.iter().map(|k| k.to_string()).collect(),
                cwd: cwd.to_path_buf(),
            })
            .unwrap_or_else(|e| panic!("spawn sh: {e:?}"))
    }
}

#[cfg(test)]
#[path = "settings_check_tests.rs"]
mod tests;
