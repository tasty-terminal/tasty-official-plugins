//! 승인·샌드박스·bypass 토글 설정 검사. 설정을 읽기만 하고 바꾸지 않는다.
//!
//! 상수 단계는 실행 경로([`crate::handlers::resolve_policy_args`])와 같은 정규화로 판정한다.
//! 설치판 단계는 플러그인 프로세스에서 찾은 codex를 격리한 임시 폴더에서 `--help`로만 실행해
//! 파서가 값을 받는지 본다. 모델 호출은 없다.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::{IpcMethodError, i18n::Translator};

use crate::handlers::{
    APPROVAL_SETTING, AUTO_BYPASS_SETTING, BYPASS_FLAG, SANDBOX_SETTING, Stored, StoredToggle,
    VALID_APPROVAL_POLICIES, VALID_SANDBOX_MODES, normalize_stored, normalize_toggle,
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
pub(crate) const TEMP_PREFIX: &str = "tasty-codex-settings-check-";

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
    /// 띄웠지만 격리·정리 단위에 묶지 못해 끝냈다.
    Isolation(String),
}

/// 실행 중인 검사 자식.
pub(crate) trait ProbeChild {
    /// 출력이 끝나기를 `limit`까지 기다린다. 시간 초과면 false.
    fn wait(&mut self, limit: Duration) -> bool;
    /// 그룹·Job 전체를 끝내고 자식을 회수한다. 정상 종료 뒤에도 부른다.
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
    pub(crate) cwd: PathBuf,
}

/// 설치판을 찾고 실행하는 수단. 시험은 가짜를 넣는다.
pub(crate) trait Installed {
    /// 실행 경로와 같은 함수로 codex를 찾는다.
    fn locate(&mut self) -> Result<PathBuf, String>;
    /// 새 임시 폴더를 만든다.
    fn make_dir(&mut self) -> std::io::Result<PathBuf>;
    /// 찾은 codex를 격리해 띄운다.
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
pub(crate) fn parse_request(params: &Value, tr: &Translator) -> Result<Request, IpcMethodError> {
    let bad = || IpcMethodError::invalid_params(tr.t("codex.settings_check.bad_proposed"));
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

/// 세 설정 키를 호출 기한 안에서 한 번씩 읽는다. 기한에 닿으면 남은 키는 읽지 않고 실패로 두며
/// 두 번째 값이 true다.
fn read_settings(
    source: &dyn SettingsSource,
    now: &dyn Fn() -> Instant,
    deadline: Instant,
    tr: &Translator,
) -> ([Read; 3], bool) {
    let mut late = false;
    let reads = KEYS.map(|key| {
        let left = deadline.saturating_duration_since(now());
        if late || left.is_zero() {
            late = true;
            return Err(tr.t("codex.settings_check.deadline_exceeded").to_string());
        }
        source.read(key, left)
    });
    (reads, late || now() >= deadline)
}

/// 검사하는 설정 키. 응답 항목도 이 순서다.
const KEYS: [&str; 3] = [APPROVAL_SETTING, SANDBOX_SETTING, AUTO_BYPASS_SETTING];

/// 정규화한 키 하나.
#[derive(Debug, Clone, PartialEq)]
enum Norm {
    Unset,
    /// 승인·샌드박스 값, 토글이면 `"true"`.
    Set(String),
    Invalid,
    Unreadable(String),
}

fn normalize(index: usize, read: &Read) -> Norm {
    let value = match read {
        Err(e) => return Norm::Unreadable(e.clone()),
        Ok(v) => v.as_ref(),
    };
    match index {
        0 | 1 => {
            let valid = if index == 0 {
                VALID_APPROVAL_POLICIES
            } else {
                VALID_SANDBOX_MODES
            };
            match normalize_stored(value, valid) {
                Stored::Unset => Norm::Unset,
                Stored::Valid(v) => Norm::Set(v),
                Stored::Invalid(_) => Norm::Invalid,
                Stored::Unreadable(e) => Norm::Unreadable(e),
            }
        }
        _ => match normalize_toggle(value) {
            StoredToggle::Off => Norm::Unset,
            StoredToggle::On => Norm::Set("true".into()),
            StoredToggle::Invalid(_) => Norm::Invalid,
            StoredToggle::Unreadable(e) => Norm::Unreadable(e),
        },
    }
}

/// 세 키의 상수 단계 판정.
#[derive(Debug, Clone, PartialEq)]
struct State {
    norms: [Norm; 3],
    /// 충돌에 참여한 키(토글이 켜졌을 때 토글과 값이 있는 정책 키).
    conflict: Vec<usize>,
}

fn judge(reads: &[Read; 3]) -> State {
    let norms = [0, 1, 2].map(|i| normalize(i, &reads[i]));
    let mut conflict = Vec::new();
    if norms[2] == Norm::Set("true".into()) {
        conflict = (0..2)
            .filter(|&i| matches!(norms[i], Norm::Set(_)))
            .collect();
        if !conflict.is_empty() {
            conflict.push(2);
        }
    }
    State { norms, conflict }
}

impl State {
    fn status(&self, i: usize) -> &'static str {
        match &self.norms[i] {
            Norm::Unreadable(_) => "unreadable",
            Norm::Invalid => "invalid",
            _ if self.conflict.contains(&i) => "conflict",
            _ => "ok",
        }
    }

    /// 그 키가 보탤 실행 인자. 정상 값이 아니면 빈 문자열.
    fn flags(&self, i: usize) -> String {
        match (&self.norms[i], self.status(i)) {
            (Norm::Set(v), "ok") => match i {
                0 => format!("-a {v}"),
                1 => format!("-s {v}"),
                _ => BYPASS_FLAG.to_string(),
            },
            _ => String::new(),
        }
    }

    /// 설치판에 넘겨 볼 인자. 정상 값이 있을 때만.
    fn probe_args(&self, i: usize) -> Option<Vec<String>> {
        match (&self.norms[i], self.status(i)) {
            (Norm::Set(v), "ok") => Some(match i {
                0 => vec!["-a".into(), v.clone(), "--help".into()],
                1 => vec!["-s".into(), v.clone(), "--help".into()],
                _ => vec![BYPASS_FLAG.into(), "--help".into()],
            }),
            _ => None,
        }
    }
}

/// 항목 하나의 설치판 결과.
#[derive(Debug, Clone, PartialEq)]
enum InstalledResult {
    Accepted,
    RejectedValue(String),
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

/// 값을 받는 플래그가 파서 진단에 보이는 긴 이름.
fn long_name(flag: &str) -> &str {
    match flag {
        "-a" => "--ask-for-approval",
        "-s" => "--sandbox",
        other => other,
    }
}

/// rc와 stderr로 설치판 결과를 정한다. `args[0]`은 플래그, 값이 있으면 `args[1]`이다.
/// 값 거절은 검사한 값과 그 플래그의 긴 이름이 함께 든 진단 줄일 때만 인정한다.
fn classify(args: &[String], ran: &Ran) -> InstalledResult {
    let (rc, stdout, stderr) = match ran {
        Ran::TimedOut => return InstalledResult::Unchecked("timed out".into()),
        Ran::Exited { rc, stdout, stderr } => (*rc, stdout, stderr),
    };
    if rc == Some(0) {
        return InstalledResult::Accepted;
    }
    if rc == Some(2) {
        let flag = &args[0];
        let value_line = args
            .get(1)
            .filter(|v| v.as_str() != "--help")
            .map(|v| format!("error: invalid value '{v}' for '{}", long_name(flag)));
        let flag_line = format!("error: unexpected argument '{flag}'");
        for line in stderr.lines().map(str::trim) {
            let names_the_flag = value_line
                .as_deref()
                .and_then(|p| line.strip_prefix(p))
                .is_some_and(|rest| rest.starts_with(' ') || rest.starts_with('\''));
            if names_the_flag {
                return InstalledResult::RejectedValue(line.to_string());
            }
            if line.starts_with(&flag_line) {
                return InstalledResult::RejectedFlag(line.to_string());
            }
        }
    }
    InstalledResult::Unchecked(exit_summary(rc, stdout, stderr))
}

/// `--version` 출력에서 판 번호가 든 첫 줄. 판 번호는 낱말 전체가 `숫자.숫자[.숫자…]` 뒤에
/// `-prerelease`와 `+build`만 붙은 꼴이다(앞의 `v`는 허용, 예: `0.167.1`, `v1.2.3-beta.1`).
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
    items: [InstalledResult; 3],
    codex: Option<(PathBuf, Option<String>)>,
    diagnostics: Vec<Diagnostic>,
}

/// 격리 폴더 아래로 돌릴 환경 변수.
pub(crate) fn isolated_envs(root: &Path) -> Vec<(String, PathBuf)> {
    let mut envs = vec![
        ("CODEX_HOME", root.join("codex-home")),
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

/// 설치판 단계. 동기 호출 하나(탐색·기동·회수·삭제)가 막히는 것은 중간에 끊지 못하므로, 마지막
/// 정리까지 마친 뒤 기한을 넘겼으면 얻은 결과를 쓰지 않고 `deadline_exceeded`로 돌려준다.
fn run_installed(
    installed: &mut dyn Installed,
    state: &State,
    limits: Limits,
    tr: &Translator,
) -> InstalledStage {
    let mut stage = run_stages(installed, state, limits, tr);
    if installed.now() > limits.deadline {
        // 단계 중에 이미 기한 진단을 만들었어도 그 앞에서 얻은 판 번호와 대조 결과는 버린다.
        let detail = tr.t("codex.settings_check.deadline_exceeded").to_string();
        for (i, item) in stage.items.iter_mut().enumerate() {
            if state.probe_args(i).is_some() {
                *item = InstalledResult::Unchecked(detail.clone());
            }
        }
        if let Some((_, version)) = &mut stage.codex {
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

fn run_stages(
    installed: &mut dyn Installed,
    state: &State,
    limits: Limits,
    tr: &Translator,
) -> InstalledStage {
    let mut stage = InstalledStage {
        items: [0, 1, 2].map(|i| match state.probe_args(i) {
            Some(_) => InstalledResult::Unchecked(String::new()),
            None => InstalledResult::NotApplicable,
        }),
        codex: None,
        diagnostics: Vec::new(),
    };
    let unchecked = |stage: &mut InstalledStage, reason: &str| {
        for item in stage.items.iter_mut() {
            if let InstalledResult::Unchecked(detail) = item
                && detail.is_empty()
            {
                *detail = reason.to_string();
            }
        }
    };
    // 정리에 남겨 둔 시간을 뺀, 새 단계를 시작할 수 있는 남은 시간.
    let time_left = |installed: &dyn Installed| {
        limits
            .deadline
            .checked_duration_since(installed.now())
            .and_then(|d| d.checked_sub(limits.reserve))
            .filter(|d| !d.is_zero())
    };
    let out_of_time = |stage: &mut InstalledStage| {
        let detail = tr.t("codex.settings_check.deadline_exceeded").to_string();
        unchecked(stage, &detail);
        stage.diagnostics.push(Diagnostic {
            code: "deadline_exceeded",
            detail,
        });
    };
    if time_left(&*installed).is_none() {
        out_of_time(&mut stage);
        return stage;
    }
    let path = match installed.locate() {
        Ok(path) => path,
        Err(e) => {
            let detail = tr.t_replace("codex.settings_check.codex_not_found", "{error}", &e);
            unchecked(&mut stage, &detail);
            stage.diagnostics.push(Diagnostic {
                code: "codex_not_found",
                detail,
            });
            return stage;
        }
    };
    stage.codex = Some((path, None));
    if time_left(&*installed).is_none() {
        out_of_time(&mut stage);
        return stage;
    }
    let root = match installed.make_dir() {
        Ok(root) => root,
        Err(e) => {
            let detail = tr.t_replace(
                "codex.settings_check.isolation_failed",
                "{error}",
                &e.to_string(),
            );
            unchecked(&mut stage, &detail);
            stage.diagnostics.push(Diagnostic {
                code: "isolation_failed",
                detail,
            });
            return stage;
        }
    };
    let envs = isolated_envs(&root);
    let mut runs: Vec<(Option<usize>, Vec<String>)> = vec![(None, vec!["--version".into()])];
    runs.extend((0..3).filter_map(|i| state.probe_args(i).map(|a| (Some(i), a))));
    let mut deadline_hit = false;
    for (item, args) in runs {
        if time_left(&*installed).is_none() {
            deadline_hit = true;
            break;
        }
        let command = ProbeCommand {
            args: args.clone(),
            envs: envs.clone(),
            cwd: root.clone(),
        };
        let outcome = match installed.spawn(&command) {
            Ok(mut child) => {
                // 기동에 걸린 시간을 빼고 다시 잰 남은 시간만 기다린다.
                let Some(left) = time_left(&*installed) else {
                    child.stop();
                    deadline_hit = true;
                    break;
                };
                let finished = child.wait(left.min(limits.run));
                let rc = child.stop();
                Ok(if finished {
                    let (stdout, stderr) = child.output();
                    Ran::Exited { rc, stdout, stderr }
                } else {
                    Ran::TimedOut
                })
            }
            Err(e) => Err(e),
        };
        match (item, outcome) {
            (
                None,
                Ok(Ran::Exited {
                    rc: Some(0),
                    stdout,
                    ..
                }),
            ) => match version_line(&stdout) {
                Some(line) => {
                    if let Some((_, version)) = &mut stage.codex {
                        *version = Some(line);
                    }
                }
                // rc 0이어도 판 번호를 얻지 못하면 확인하지 못한 것이다.
                None => stage.diagnostics.push(Diagnostic {
                    code: "version_failed",
                    detail: format!("rc 0 without a version number: {:?}", stdout.trim()),
                }),
            },
            (None, Ok(ran)) => {
                let detail = match ran {
                    Ran::Exited { rc, stdout, stderr } => exit_summary(rc, &stdout, &stderr),
                    Ran::TimedOut => "timed out".to_string(),
                };
                stage.diagnostics.push(Diagnostic {
                    code: "version_failed",
                    detail,
                });
            }
            (Some(i), Ok(ran)) => stage.items[i] = classify(&args, &ran),
            (item, Err(SpawnError::NotStarted(e))) => {
                if let Some(i) = item {
                    stage.items[i] = InstalledResult::Unchecked(e);
                } else {
                    stage.diagnostics.push(Diagnostic {
                        code: "version_failed",
                        detail: e,
                    });
                }
            }
            (item, Err(SpawnError::Isolation(e))) => {
                if let Some(i) = item {
                    stage.items[i] = InstalledResult::Unchecked(e.clone());
                }
                stage.diagnostics.push(Diagnostic {
                    code: "isolation_failed",
                    detail: e,
                });
            }
        }
    }
    if deadline_hit {
        let detail = tr.t("codex.settings_check.deadline_exceeded").to_string();
        unchecked(&mut stage, &detail);
        stage.diagnostics.push(Diagnostic {
            code: "deadline_exceeded",
            detail,
        });
    }
    if let Err(e) = installed.remove_dir(&root) {
        stage.diagnostics.push(Diagnostic {
            code: "cleanup_failed",
            detail: format!("{}: {e}", root.display()),
        });
    }
    stage
}

/// 응답 항목의 허용값 리터럴.
fn allowed(i: usize) -> Value {
    match i {
        0 => json!(["on-request", "never", "inherit"]),
        1 => json!([
            "read-only",
            "workspace-write",
            "danger-full-access",
            "inherit"
        ]),
        _ => json!([true, false]),
    }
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
    let (stored, late) = read_settings(source, &|| installed.now(), limits.deadline, tr);
    let stored = &stored;
    let proposed_keys: Vec<usize> = match &request.proposed {
        Some(map) => (0..3).filter(|&i| map.contains_key(KEYS[i])).collect(),
        None => Vec::new(),
    };
    let after: [Read; 3] = [0, 1, 2].map(|i| match &request.proposed {
        Some(map) if map.contains_key(KEYS[i]) => Ok(map.get(KEYS[i]).cloned()),
        _ => stored[i].clone(),
    });
    let before = judge(stored);
    let state = judge(&after);

    let mut stage = if request.check_installed && !late {
        run_installed(installed, &state, limits, tr)
    } else {
        let deadline = tr.t("codex.settings_check.deadline_exceeded");
        InstalledStage {
            items: [0, 1, 2].map(|i| match state.probe_args(i) {
                Some(_) if request.check_installed => {
                    InstalledResult::Unchecked(deadline.to_string())
                }
                Some(_) => InstalledResult::Skipped,
                None => InstalledResult::NotApplicable,
            }),
            codex: None,
            diagnostics: Vec::new(),
        }
    };
    if late {
        stage.diagnostics.push(Diagnostic {
            code: "deadline_exceeded",
            detail: tr.t("codex.settings_check.deadline_exceeded").to_string(),
        });
    }

    let proposal = request.proposed.is_some();
    // 제안의 영향을 받는 키: 제안한 키, 토글을 제안했으면 정책 키, 정책 키를 제안했으면 토글.
    let affected: Vec<usize> = (0..3)
        .filter(|&i| {
            proposed_keys.contains(&i)
                || (i < 2 && proposed_keys.contains(&2))
                || (i == 2 && proposed_keys.iter().any(|&k| k < 2))
        })
        .collect();
    let new_conflict = state.conflict.iter().any(|k| !before.conflict.contains(k));

    let mut items = Vec::new();
    let mut blockers = Vec::new();
    let mut runnable = true;
    let mut complete = stage.diagnostics.iter().all(|d| !d.unverified());
    let mut all_ok = true;
    for (i, result) in stage.items.iter().enumerate() {
        let status = state.status(i);
        let rejected = result.rejected().map(str::to_string);
        // 설치판 거절이 막는지는 여기서 한 번 정하고 항목 차단과 저장 판단이 같이 쓴다.
        let rejection_blocking = if rejection_blocks {
            rejected.as_deref()
        } else {
            None
        };
        let blocking = status != "ok" || rejection_blocking.is_some();
        runnable &= !blocking;
        all_ok &= status == "ok" && rejected.is_none();
        // 영향 키의 조회 실패는 필요한 확인의 실패다. 제안과 무관한 키는 예외다.
        if matches!(result, InstalledResult::Unchecked(_))
            || (status == "unreadable" && (!proposal || affected.contains(&i)))
        {
            complete = false;
        }
        let value = match &after[i] {
            Ok(Some(v)) => v.clone(),
            _ => Value::Null,
        };
        let detail = item_detail(i, &value, &state, result, &stage, tr);
        let origin = if !proposal || !blocking {
            Value::Null
        } else {
            let introduced = (status == "invalid" && proposed_keys.contains(&i))
                || (status == "conflict" && new_conflict)
                || (rejected.is_some() && affected.contains(&i));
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
            ("unreadable", _, _) if !proposal || affected.contains(&i) => Some("unreadable"),
            ("invalid" | "conflict", _, _) if counts => Some(status),
            ("ok", Some(_), _) if counts => Some("rejected_by_installed"),
            (_, _, InstalledResult::Unchecked(_)) => Some("installed_unchecked"),
            _ => None,
        };
        if let Some(code) = code {
            // 거절 사유는 파서 진단 줄 그대로다. 항목의 표시 문장은 `detail`에 따로 있다.
            let reason = match (code, rejection_blocking) {
                ("rejected_by_installed", Some(line)) => line.to_string(),
                _ => detail.clone(),
            };
            blockers.push(json!({ "code": code, "key": KEYS[i], "detail": reason }));
        }
        let source = if proposed_keys.contains(&i) {
            "proposed"
        } else {
            "stored"
        };
        items.push(json!({
            "key": KEYS[i],
            "source": source,
            "value": value,
            "status": status,
            "installed": result.name(),
            "blocking": blocking,
            "origin": origin,
            "effective_flags": if blocking { String::new() } else { state.flags(i) },
            "allowed": allowed(i),
            "detail": detail,
        }));
    }
    for d in stage.diagnostics.iter().filter(|d| d.unverified()) {
        blockers.push(json!({ "code": d.code, "key": null, "detail": d.detail }));
    }
    let effective_flags = if runnable {
        let flags = if state.norms[2] == Norm::Set("true".into()) {
            BYPASS_FLAG.to_string()
        } else {
            (0..2)
                .map(|i| state.flags(i))
                .filter(|f| !f.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        };
        json!(flags)
    } else {
        Value::Null
    };
    json!({
        "format": FORMAT,
        "mode": if proposal { "proposed" } else { "stored" },
        "ok": complete && all_ok,
        "complete": complete,
        "runnable": runnable,
        "installed_check": if request.check_installed { "done" } else { "skipped" },
        "save_allowed": blockers.is_empty(),
        "save_blockers": blockers,
        "effective_flags": effective_flags,
        "diagnostics": stage
            .diagnostics
            .iter()
            .map(|d| json!({ "code": d.code, "detail": d.detail }))
            .collect::<Vec<_>>(),
        "codex": stage.codex.as_ref().map(|(path, version)| json!({
            "path": path.to_string_lossy(),
            "version": version,
            "resolved_in": "plugin_process",
        })),
        "items": items,
    })
}

/// 항목의 사람이 읽는 한 줄.
fn item_detail(
    i: usize,
    value: &Value,
    state: &State,
    result: &InstalledResult,
    stage: &InstalledStage,
    tr: &Translator,
) -> String {
    let key = KEYS[i];
    match &state.norms[i] {
        Norm::Unreadable(e) => {
            return crate::handlers::t_args(
                tr,
                "codex.settings_check.unreadable",
                &[("{key}", key), ("{error}", e)],
            );
        }
        // 토글은 스위치라 선택지 복구 안내 대신 기대 타입을 알린다.
        Norm::Invalid if i == 2 => {
            return crate::handlers::t_args(
                tr,
                "codex.settings_check.invalid_toggle",
                &[("{key}", key), ("{value}", &value.to_string())],
            );
        }
        Norm::Invalid => {
            return tr.t_replace("codex.settings_check.invalid", "{key}", key);
        }
        _ => {}
    }
    if state.status(i) == "conflict" {
        let keys: Vec<&str> = state
            .conflict
            .iter()
            .filter(|&&k| k < 2)
            .map(|&k| KEYS[k])
            .collect();
        return tr.t_replace("codex.settings_check.conflict", "{keys}", &keys.join(", "));
    }
    let path = stage
        .codex
        .as_ref()
        .map(|(p, _)| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    match result {
        InstalledResult::RejectedValue(line) | InstalledResult::RejectedFlag(line) => {
            crate::handlers::t_args(
                tr,
                "codex.settings_check.rejected",
                &[("{path}", &path), ("{line}", line)],
            )
        }
        InstalledResult::Accepted => tr.t_replace("codex.settings_check.accepted", "{path}", &path),
        InstalledResult::Unchecked(reason) => {
            tr.t_replace("codex.settings_check.unchecked", "{reason}", reason)
        }
        InstalledResult::Skipped | InstalledResult::NotApplicable => String::new(),
    }
}

/// IPC `codex.settings_check`. 설정을 읽기만 하고 실제 설치판을 격리해 실행한다.
pub(crate) fn handle_settings_check(
    host: &dyn SettingsSource,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let started = Instant::now();
    let request = parse_request(params, tr)?;
    let limits = Limits {
        deadline: started + CALL_DEADLINE,
        run: RUN_LIMIT,
        reserve: CLEANUP_RESERVE,
    };
    Ok(check(
        host,
        &request,
        &mut real::System::default(),
        limits,
        tr,
    ))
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
            let execution = crate::session::codex_execution().map_err(|e| e.to_string())?;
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
                .ok_or_else(|| SpawnError::NotStarted("codex was not located".into()))?;
            let mut cmd: Command = execution.command();
            cmd.args(&command.args)
                .current_dir(&command.cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            for (key, value) in &command.envs {
                std::fs::create_dir_all(value)
                    .map_err(|e| SpawnError::Isolation(format!("{}: {e}", value.display())))?;
                cmd.env(key, value);
            }
            #[cfg(unix)]
            std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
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
                        tracing::warn!("codex settings check: wait: {e}");
                        return false;
                    }
                }
            }
        }

        fn stop(&mut self) -> Option<i32> {
            #[cfg(windows)]
            if let Err(e) = self.job.terminate() {
                tracing::warn!("codex settings check: job terminate: {e}");
            }
            // 직접 자식이 이미 끝났어도 그룹(Windows는 Job)에 남은 하위 프로세스를 끝낸다. Unix는
            // 끝난 직접 자식을 이때 처음 회수하므로 돌려받는 상태가 그 자식의 실제 종료 상태다.
            let ended = tasty_reaper::terminate_process_group(&mut self.child, STOP_GRACE);
            #[cfg(not(unix))]
            if let Some(status) = self.exited {
                return status.code();
            }
            match ended {
                Ok(status) => status.code(),
                Err(e) => {
                    tracing::warn!("codex settings check: stop: {e}");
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

    /// 그룹 정리 시험용: 실제 기동 함수로 `sh -c <script>`를 띄운다.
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
                cwd: cwd.to_path_buf(),
            })
            .unwrap_or_else(|e| panic!("spawn sh: {e:?}"))
    }
}

#[cfg(test)]
#[path = "settings_check_tests.rs"]
mod tests;
