//! Tasty가 실행하는 Codex 세션: 전용 app-server와 `--remote` TUI.
//!
//! launch·spawn·respawn·reboot은 [`command::command_line`](`session` 모드)으로 helper를 실행한다.
//! 저장 복원 명령은 [`restore_line`]이 기록한 세대의 모드에 따라 만든다.
//! helper는 시작할 때 `codex.session_open`으로 새 세대를 발급받고, 그 세대의 서버 환경에
//! `TASTY_CODEX_GEN`을 넣는다. 설치된 훅은 이 값과 터미널의 surface를 함께 보내며, 플러그인은
//! surface의 현재 세대와 같을 때만 훅을 적용한다.

pub(crate) mod claims;
pub(crate) mod command;
pub(crate) mod helper;
pub(crate) mod native_args;
mod readiness;
pub(crate) mod registry;
pub(crate) mod relay;

use std::path::Path;

use serde_json::{Value, json};
use tasty_plugin_agent_common::accounts::AccountArg;
use tasty_plugin_sdk::{IpcMethodError, i18n::Translator};

/// `codex.session_open`: helper가 자기 터미널의 새 세대를 발급받는다.
///
/// 계정은 helper 줄의 `--account`다. 값이 없으면 계정 기능 이전의 복원 줄이라 System default다.
/// 등록 계정이면 기록된 공유 루트로 그 홈을 점검한 뒤에만 세대를 등록한다. 점검이나 해석이
/// 실패하면 알림 1건을 내고 IPC 오류를 돌려준다(helper는 서버·TUI를 띄우지 않고 끝난다).
pub(crate) fn handle_open<H: tasty_plugin_agent_common::host_call::HostCall>(
    host: &H,
    accounts: Option<&crate::accounts::Accounts>,
    root: &Path,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let surface = crate::handlers::require_u32(params, "surface", tr)?;
    let resume = match params.get("resume").and_then(Value::as_str) {
        Some(t) if crate::ids::is_uuid(t) => Some(t.to_ascii_lowercase()),
        Some(_) => {
            return Err(IpcMethodError::invalid_params(
                "resume must be a thread UUID",
            ));
        }
        None => None,
    };
    let tui_args: Vec<String> = match params.get("tui_args").and_then(Value::as_str) {
        Some(raw) => serde_json::from_str(raw)
            .map_err(|e| IpcMethodError::invalid_params(&format!("tui_args: {e}")))?,
        None => Vec::new(),
    };
    let native_args: Option<Vec<String>> = params
        .get("native_args")
        .and_then(Value::as_str)
        .map(serde_json::from_str)
        .transpose()
        .map_err(|e| IpcMethodError::invalid_params(&format!("native_args: {e}")))?;
    if let Some(args) = &native_args {
        let parsed = native_args::parse(args)
            .map_err(|e| IpcMethodError::invalid_params(&e))?
            .ok_or_else(|| IpcMethodError::invalid_params("native_args must be interactive"))?;
        if parsed.restore != *args {
            return Err(IpcMethodError::invalid_params(
                "native_args must contain only normalized restore options",
            ));
        }
    }
    command::validate_tui_args(&tui_args).map_err(|e| IpcMethodError::invalid_params(&e))?;
    let shell_default = params
        .get("account_default")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let account = match params.get("account").and_then(Value::as_str) {
        Some(raw) => AccountArg::parse(raw)
            .ok_or_else(|| IpcMethodError::invalid_params(tr.t("codex.accounts.bad_account")))?,
        // 셸 통합 함수가 감싼 실행은 새 실행이라 기본 계정이다. 기본을 읽지 못하면 다른 계정으로
        // 대체하지 않고 알린다.
        None if shell_default => match accounts.map(|a| a.default_account(tr)) {
            None => AccountArg::SystemDefault,
            Some(Ok(arg)) => arg,
            Some(Err(detail)) => return Err(run_refused(host, surface, "-", &detail, tr)),
        },
        None => AccountArg::SystemDefault,
    };
    let system_home = match params.get("system_home").and_then(Value::as_str) {
        Some(raw) if Path::new(raw).is_absolute() => Some(std::path::PathBuf::from(raw)),
        Some(_) => {
            return Err(IpcMethodError::invalid_params(
                "system_home must be an absolute path",
            ));
        }
        None => None,
    };
    let run_home = match &account {
        AccountArg::SystemDefault => None,
        AccountArg::Id(id) => {
            let prepared = match accounts {
                Some(accounts) => accounts.prepare_run(id, tr),
                None => Err(tr.t("codex.state.no_data_dir").to_string()),
            };
            match prepared {
                Ok(home) => Some(home),
                Err(detail) => return Err(run_refused(host, surface, id.as_str(), &detail, tr)),
            }
        }
    };
    let helper = match params.get("helper_pid").and_then(Value::as_u64) {
        Some(pid) => Some(claims::HelperId {
            pid: u32::try_from(pid)
                .map_err(|_| IpcMethodError::invalid_params("helper_pid out of range"))?,
            start: match params.get("helper_start").and_then(Value::as_str) {
                Some(raw) => Some(
                    raw.parse()
                        .map_err(|_| IpcMethodError::invalid_params("invalid helper_start"))?,
                ),
                None => None,
            },
        }),
        None => None,
    };
    let codex_home = match &run_home {
        Some(home) => Some(home.codex_home.clone()),
        None => system_home,
    };
    let session = open_admitted(root, surface, resume.as_deref(), tui_args, || {
        registry::Opening {
            native_args: native_args.clone(),
            account: Some(account.as_arg().to_string()),
            codex_home: codex_home.clone(),
            helper: helper.clone(),
        }
    });
    let session = match session {
        Ok(session) => session,
        Err(registry::OpenError::Busy { surface: owner }) => {
            let detail = crate::handlers::t_args(
                tr,
                "codex.session.thread_busy",
                &[
                    ("{thread}", resume.as_deref().unwrap_or("-")),
                    ("{surface}", &owner.map_or("-".into(), |s| s.to_string())),
                ],
            );
            return Err(run_refused(host, surface, account.as_arg(), &detail, tr));
        }
        Err(registry::OpenError::Io(e)) => {
            return Err(IpcMethodError::new(format!("codex session registry: {e}")));
        }
    };
    let mut opened = json!({
        "gen": session.generation,
        "state_dir": registry::session_dir(root, &session.generation),
        "listen": session.listen,
        "token_file": session.token_file,
    });
    // helper가 만들 socket 디렉터리. helper는 listen 주소에서 추측하지 않고 이 값만 쓴다.
    if let Some(dir) = &session.helper_socket_dir {
        opened["socket_dir"] = json!(dir);
    }
    // 등록 계정만 홈을 준다. System default는 helper가 셸 환경 그대로 실행한다.
    if let Some(home) = &run_home {
        opened["codex_home"] = json!(home.codex_home);
        opened["sqlite_home"] = json!(home.sqlite_home);
    }
    Ok(opened)
}

/// 재개 접수가 다른 세대에 막히면 잠시 다시 시도한다. reboot·다른 계정으로 다시 열기는 이전
/// helper가 서버를 정리하고 표지를 남기기 전에 새 helper가 등록을 요청할 수 있다.
const ADMIT_WAIT: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_millis(300)
} else {
    std::time::Duration::from_secs(10)
};
const ADMIT_POLL: std::time::Duration = std::time::Duration::from_millis(250);

fn open_admitted(
    root: &Path,
    surface: u32,
    resume: Option<&str>,
    tui_args: Vec<String>,
    opening: impl Fn() -> registry::Opening,
) -> Result<registry::Session, registry::OpenError> {
    let deadline = std::time::Instant::now() + ADMIT_WAIT;
    let ended = claims::ended_with_server(root, resume.unwrap_or_default());
    loop {
        match registry::open_session_with(
            root,
            surface,
            resume,
            tui_args.clone(),
            opening(),
            &ended,
        ) {
            Err(registry::OpenError::Busy { .. }) if std::time::Instant::now() < deadline => {
                std::thread::sleep(ADMIT_POLL);
            }
            other => return other,
        }
    }
}

/// 계정 세션을 열 수 없을 때: 그 터미널에 알림 1건을 내고 helper에 돌려줄 오류를 만든다.
fn run_refused<H: tasty_plugin_agent_common::host_call::HostCall>(
    host: &H,
    surface: u32,
    account: &str,
    detail: &str,
    tr: &Translator,
) -> IpcMethodError {
    let body = crate::handlers::t_args(
        tr,
        "codex.accounts.run_failed",
        &[("{account}", account), ("{detail}", detail)],
    );
    if let Err(e) = host.call(
        "notification.create",
        json!({ "title": tr.t("codex.accounts.run_title"), "body": body, "surface_id": surface }),
    ) {
        tracing::warn!("codex session s{surface}: account notification failed: {e}");
    }
    IpcMethodError::new(body)
}

/// codex 실행 파일을 이 프로세스의 PATH·cwd로 찾는다. helper가 자식 터미널에서 서버·TUI를
/// 띄울 때와 설정 검사가 설치판을 찾을 때 같은 함수를 쓴다.
pub(crate) fn codex_execution() -> std::io::Result<tasty_utils::execution::ExecutionContext> {
    tasty_utils::execution::ExecutionContext::capture("codex")
}

/// 터미널에 보낼 helper 명령(제출 문자 포함).
pub(crate) fn submit_line(
    account: Option<&str>,
    resume: Option<&str>,
    prompt_file: Option<&Path>,
    tui_args: &[String],
) -> std::io::Result<String> {
    Ok(format!(
        "{}\r",
        command::command_line(
            &command::helper_program()?,
            account,
            resume,
            prompt_file,
            tui_args
        )
    ))
}

/// 저장 복원(`restore.command`)이 같은 thread를 기록한 실행 옵션으로 다시 여는 명령(제출 문자 없음).
/// reboot는 이 함수를 쓰지 않고 [`submit_line`]으로 명령을 만든다. 두 갈래 모두 세대 기록의 계정을
/// 적는다. 계정 필드가 없는 옛 기록은 줄에 적지 않는다(복원하면 System default).
pub(crate) fn restore_line(session: &registry::Session, thread: &str) -> std::io::Result<String> {
    if let Some(args) = &session.native_args {
        let mut parts = vec![
            command::sh_quote(&command::helper_program()?),
            "terminal".into(),
        ];
        if let Some(account) = &session.account {
            parts.push("--account".into());
            parts.push(command::sh_quote(account));
        }
        parts.extend(["resume".into(), command::sh_quote(thread)]);
        let args = command::with_model(args.clone(), session.model.as_deref());
        parts.extend(args.iter().map(|a| command::sh_quote(a)));
        return Ok(parts.join(" "));
    }
    let args = command::with_model(session.tui_args.clone(), session.model.as_deref());
    Ok(command::command_line(
        &command::helper_program()?,
        session.account.as_deref(),
        Some(thread),
        None,
        &args,
    ))
}

/// The launch-scoped relay reports the successful thread response it delivered to its TUI.
/// This is registration, independent of native hook approval and turn completion reporting.
pub(crate) fn handle_bind<H: tasty_plugin_agent_common::host_call::HostCall>(
    host: &H,
    root: &Path,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    handle_bind_with(
        host,
        root,
        params,
        tr,
        &crate::delivery::owned_thread_loaded,
    )
}

fn handle_bind_with<H: tasty_plugin_agent_common::host_call::HostCall>(
    host: &H,
    root: &Path,
    params: &Value,
    tr: &Translator,
    loaded: &dyn Fn(&crate::rpc::Endpoint, &str) -> Result<bool, String>,
) -> Result<Value, IpcMethodError> {
    let surface = crate::handlers::require_u32(params, "surface", tr)?;
    let generation = params["gen"]
        .as_str()
        .filter(|g| crate::ids::is_generation(g))
        .ok_or_else(|| IpcMethodError::invalid_params("invalid generation"))?;
    let thread = params["session"]
        .as_str()
        .filter(|t| crate::ids::is_uuid(t))
        .ok_or_else(|| IpcMethodError::invalid_params("invalid thread"))?
        .to_ascii_lowercase();
    let io_error = |e: std::io::Error| IpcMethodError::new(e.to_string());
    let mut session = registry::current_session(root, surface, generation)
        .map_err(io_error)?
        .filter(|s| s.native_args.is_some())
        .ok_or_else(|| IpcMethodError::invalid_params("stale native session"))?;
    let endpoint = registry::ready_endpoint(root, &session).map_err(IpcMethodError::new)?;
    if !loaded(&endpoint, &thread).map_err(IpcMethodError::new)? {
        return Err(IpcMethodError::invalid_params(
            "selected thread is not loaded in the owned server",
        ));
    }
    // 다른 세대가 실행 중인 UUID면 등록하지 않는다(relay가 TUI 응답을 오류로 바꾼다).
    let ended = claims::ended_with_server(root, &thread);
    if let claims::Admit::Busy { surface: owner } =
        claims::admit(root, &thread, generation, &ended).map_err(io_error)?
    {
        return Err(IpcMethodError::new(crate::handlers::t_args(
            tr,
            "codex.session.thread_busy",
            &[
                ("{thread}", &thread),
                ("{surface}", &owner.map_or("-".into(), |s| s.to_string())),
            ],
        )));
    }
    if let Some(old) = &session.thread
        && old != &thread
    {
        registry::unbind_thread(root, old, generation).map_err(io_error)?;
        release_unloaded(root, &endpoint, old, generation, loaded);
    }
    registry::bind_thread(root, &thread, generation).map_err(io_error)?;
    session.thread = Some(thread.clone());
    session.model = params["model"].as_str().map(str::to_owned);
    registry::write_session(root, &session).map_err(io_error)?;
    let restore = restore_line(&session, &thread).map_err(io_error)?;
    for (key, value) in [("codex-session-id", thread), ("restore.command", restore)] {
        host.call(
            "surface.meta.set",
            json!({"surface_id":surface,"key":key,"value":value}),
        )
        .map_err(IpcMethodError::from)?;
    }
    Ok(json!({"host_call_failures":0}))
}

/// 세대가 내려놓은 thread의 claim을 그 서버에서 내려간 것이 확인될 때만 해제한다. 아직 로드돼
/// 있거나(백그라운드 thread) 확인하지 못하면 남긴다(세대가 끝나면 넘겨받을 수 있다).
pub(crate) fn release_unloaded(
    root: &Path,
    endpoint: &crate::rpc::Endpoint,
    thread: &str,
    generation: &str,
    loaded: &dyn Fn(&crate::rpc::Endpoint, &str) -> Result<bool, String>,
) {
    if matches!(loaded(endpoint, thread), Ok(false))
        && let Err(e) = claims::release(root, thread, generation)
    {
        tracing::warn!("codex thread {thread}: claim release: {e}");
    }
}

#[cfg(test)]
#[path = "native_bind_tests.rs"]
mod native_bind_tests;
