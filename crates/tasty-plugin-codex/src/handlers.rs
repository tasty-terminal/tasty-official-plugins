//! codex.* 요청을 처리한다. 자식 관리는 호스트의 terminal.* IPC에 맡긴다.
//! 여기서는 기동 명령을 만들고 Codex 훅을 상태·알림 호출로 변환한다. Codex 호출자의 spawn·tell은
//! 결과를 그 대화로 돌려보내도록 수신자를 준비한다.
//! 모든 host.call은 응답을 동기로 기다린다.

use serde_json::{Map, Value, json};
use tasty_plugin_agent_common::children::{join_indices, spawn_census_for};
use tasty_plugin_agent_common::completion_gate;
use tasty_plugin_agent_common::host_call::{
    HostCall, cleanup_sibling_hooks, line_not_sent, surface_is_alive,
};
use tasty_plugin_agent_common::params::{
    TargetSurfaceError, U32FieldError, forward, target_surface,
};
use tasty_plugin_agent_common::prompt_file::PromptFile;
use tasty_plugin_sdk::{HostHandle, IpcMethodError, i18n::Translator};

use tasty_plugin_agent_common::remote_attach::AttachOrigin;
use tasty_plugin_agent_common::remote_owner::Admit;

use crate::caller::CallerContext as CodexCaller;
use crate::delivery::Ctx as DeliveryCtx;
use crate::ownership;

/// 번역 문구의 여러 자리표시자를 채운다.
pub(crate) fn t_args(tr: &Translator, key: &str, pairs: &[(&str, &str)]) -> String {
    let mut out = tr.t(key).to_string();
    for (token, value) in pairs {
        out = out.replace(token, value);
    }
    out
}

/// 호스트 오류를 IPC 오류로 변환한다. 이미 포함된 오류 접두어를 다시 붙이지 않는다.
fn host_call<H: HostCall>(host: &H, method: &str, params: Value) -> Result<Value, IpcMethodError> {
    host.call(method, params).map_err(IpcMethodError::from)
}

/// 필수 u32 값을 읽고 공용 검사 결과를 이 플러그인의 오류 문구로 바꾼다.
/// 누락과 잘못된 값을 구분하며, 범위를 넘는 ID를 자르지 않고 거부한다.
pub(crate) fn require_u32(
    params: &Value,
    key: &str,
    tr: &Translator,
) -> Result<u32, IpcMethodError> {
    tasty_plugin_agent_common::params::u32_field(params, key).map_err(|e| match e {
        U32FieldError::Missing => {
            IpcMethodError::invalid_params(&tr.t_replace("codex.params.missing", "{key}", key))
        }
        U32FieldError::Malformed { raw } => IpcMethodError::invalid_params(&t_args(
            tr,
            "codex.params.not_a_number",
            &[("{key}", key), ("{raw}", &raw)],
        )),
    })
}

/// surface와 surface_id를 공용 함수로 검사하고 오류 문구를 번역한다.
pub(crate) fn optional_target_surface(
    params: &Value,
    tr: &Translator,
) -> Result<Option<u32>, IpcMethodError> {
    target_surface(params).map_err(|e| match e {
        TargetSurfaceError::Malformed { key, raw } => IpcMethodError::invalid_params(&t_args(
            tr,
            "codex.params.not_a_number",
            &[("{key}", key), ("{raw}", &raw)],
        )),
        TargetSurfaceError::Conflict {
            surface,
            surface_id,
        } => IpcMethodError::invalid_params(&t_args(
            tr,
            "codex.params.surface_conflict",
            &[
                ("{surface}", &surface.to_string()),
                ("{surface_id}", &surface_id.to_string()),
            ],
        )),
    })
}

pub(crate) fn require_target_surface(
    params: &Value,
    tr: &Translator,
) -> Result<u32, IpcMethodError> {
    optional_target_surface(params, tr)?.ok_or_else(|| {
        // 두 필드 모두 사용할 수 있으므로 전용 안내를 반환한다.
        IpcMethodError::invalid_params(tr.t("codex.params.missing_target_surface"))
    })
}

/// 지정된 대상만 호스트에 전달한다. 생략하면 호스트의 단일 부모 선택 규칙을 따른다.
fn put_target_surface(
    dst: &mut serde_json::Map<String, Value>,
    params: &Value,
    tr: &Translator,
) -> Result<(), IpcMethodError> {
    if let Some(surface) = optional_target_surface(params, tr)? {
        dst.insert("surface".into(), json!(surface));
    }
    Ok(())
}

fn optional_str(params: &Value, key: &str) -> Option<String> {
    params.get(key).and_then(|v| v.as_str()).map(String::from)
}

/// 터미널에 보낼 세션 helper 명령과 그 실행의 프롬프트 파일.
///
/// [`send_command`]로 보낸다. 보내지 않고 놓으면 프롬프트 파일이 지워진다.
#[derive(Debug)]
pub(crate) struct CodexCommand {
    /// 제출 문자까지 든 명령 한 줄.
    pub text: String,
    prompt_file: Option<PromptFile>,
}

/// 터미널에 보낼 세션 helper 명령을 만든다. 프롬프트는 그 실행만의 파일로 넘기고 helper가 읽은 뒤
/// 지운다. 서버·TUI의 실행과 훅 대상 세대는 helper가 정한다.
/// `account`는 줄에 적을 계정(`AccountArg` 문자열)이다. 새 실행은 해석한 계정, 기존 세션은
/// 세대 기록의 계정을 준다.
fn make_codex_command(
    surface_id: u32,
    prompt: Option<&str>,
    policy_args: &str,
    account: Option<&str>,
) -> Result<CodexCommand, IpcMethodError> {
    make_codex_command_with_args(
        surface_id,
        prompt,
        &crate::session::command::policy_tokens(policy_args),
        account,
    )
}

fn make_codex_command_with_args(
    surface_id: u32,
    prompt: Option<&str>,
    args: &[String],
    account: Option<&str>,
) -> Result<CodexCommand, IpcMethodError> {
    let prompt_file = match prompt {
        Some(p) if !p.is_empty() => Some(crate::prompt_files::create(surface_id, p)?),
        _ => None,
    };
    // 여기서 실패하면 프롬프트 파일 값이 놓이면서 파일이 지워진다.
    let text = crate::session::submit_line(
        account,
        None,
        prompt_file.as_ref().map(PromptFile::path),
        args,
    )
    .map_err(|e| IpcMethodError::new(format!("codex session command: {e}")))?;
    Ok(CodexCommand { text, prompt_file })
}

/// helper 명령을 터미널에 보낸다. 줄이 가지 않았다고 확정된 오류([`line_not_sent`])면 그 실행의 프롬프트
/// 파일을 바로 지운다. 줄이 갔거나 갔는지 알 수 없으면 helper가 읽고 지우도록 둔다.
fn send_command<H: HostCall>(
    host: &H,
    surface_id: u32,
    command: CodexCommand,
) -> Result<(), IpcMethodError> {
    let CodexCommand { text, prompt_file } = command;
    let sent = host.call(
        "surface.send",
        json!({ "surface_id": surface_id, "text": text }),
    );
    if let Some(file) = prompt_file {
        match &sent {
            Err(e) if line_not_sent(e) => drop(file),
            _ => file.hand_over(),
        }
    }
    sent.map(|_| ()).map_err(IpcMethodError::from)
}

pub(crate) const VALID_APPROVAL_POLICIES: &[&str] = &["on-request", "never"];
pub(crate) const VALID_SANDBOX_MODES: &[&str] =
    &["read-only", "workspace-write", "danger-full-access"];

fn validate_choice(
    flag_name: &str,
    value: &str,
    valid: &[&str],
    tr: &Translator,
) -> Result<(), IpcMethodError> {
    if valid.contains(&value) {
        Ok(())
    } else {
        Err(IpcMethodError::invalid_params(&t_args(
            tr,
            "codex.params.invalid_choice",
            &[
                ("{flag}", flag_name),
                ("{value}", value),
                ("{valid}", &valid.join(", ")),
            ],
        )))
    }
}

/// 승인 정책 설정의 저장 키.
pub(crate) const APPROVAL_SETTING: &str = "default_approval_policy";
/// 샌드박스 모드 설정의 저장 키.
pub(crate) const SANDBOX_SETTING: &str = "default_sandbox_mode";
/// 호출별 정책이 없을 때 bypass 플래그를 붙일지 정하는 토글의 저장 키.
pub(crate) const AUTO_BYPASS_SETTING: &str = "auto_bypass";
/// 승인과 샌드박스를 함께 끄는 codex 플래그.
pub(crate) const BYPASS_FLAG: &str = "--dangerously-bypass-approvals-and-sandbox";

/// 저장된 정책 값 하나를 정규화한 결과. 실행 경로와 설정 검사가 같은 규칙을 쓴다.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Stored {
    /// 값이 없거나 `""`·`"inherit"`이다.
    Unset,
    /// 허용 목록에 있는 값이다.
    Valid(String),
    /// 목록 밖 문자열이거나 문자열이 아닌 값이다. 원래 JSON을 담는다.
    Invalid(Value),
    /// 호스트 조회가 실패했다. 오류 문자열을 담는다.
    Unreadable(String),
}

/// 저장값(또는 같은 꼴의 제안값)을 허용 목록으로 정규화한다.
pub(crate) fn normalize_stored(value: Option<&Value>, valid: &[&str]) -> Stored {
    match value {
        None | Some(Value::Null) => Stored::Unset,
        Some(Value::String(s)) if s.is_empty() || s == "inherit" => Stored::Unset,
        Some(Value::String(s)) if valid.contains(&s.as_str()) => Stored::Valid(s.clone()),
        Some(other) => Stored::Invalid(other.clone()),
    }
}

/// 플러그인 설정 하나를 읽어 정규화한다. 조회 실패는 미설정으로 버리지 않는다.
pub(crate) fn read_stored<H: HostCall>(host: &H, storage_key: &str, valid: &[&str]) -> Stored {
    match host.call(
        "settings.get_plugin_setting",
        json!({ "storage_key": storage_key }),
    ) {
        Ok(v) => normalize_stored(v.get("value"), valid),
        Err(e) => Stored::Unreadable(e.to_string()),
    }
}

/// 저장된 토글 값을 정규화한 결과.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum StoredToggle {
    /// 켜짐(`true`).
    On,
    /// 꺼짐(`false`, 값 없음, `null`).
    Off,
    /// bool이 아닌 값이다. 원래 JSON을 담는다.
    Invalid(Value),
    /// 호스트 조회가 실패했다. 오류 문자열을 담는다.
    Unreadable(String),
}

/// 토글 저장값(또는 같은 꼴의 제안값)을 정규화한다.
pub(crate) fn normalize_toggle(value: Option<&Value>) -> StoredToggle {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => StoredToggle::Off,
        Some(Value::Bool(true)) => StoredToggle::On,
        Some(other) => StoredToggle::Invalid(other.clone()),
    }
}

/// bypass 토글을 읽어 정규화한다.
pub(crate) fn read_toggle<H: HostCall>(host: &H) -> StoredToggle {
    match host.call(
        "settings.get_plugin_setting",
        json!({ "storage_key": AUTO_BYPASS_SETTING }),
    ) {
        Ok(v) => normalize_toggle(v.get("value")),
        Err(e) => StoredToggle::Unreadable(e.to_string()),
    }
}

/// 오류 문구에 보일 저장값. 문자열은 따옴표로 감싸고 그 밖의 값은 JSON 그대로 둔다.
pub(crate) fn stored_value_text(value: &Value) -> String {
    match value {
        Value::String(s) => format!("'{s}'"),
        other => other.to_string(),
    }
}

/// 저장값으로 고를 수 있는 값. 허용 목록과 미설정을 뜻하는 `inherit`이다.
pub(crate) fn stored_choices(valid: &[&str]) -> String {
    let mut choices = valid.to_vec();
    choices.push("inherit");
    choices.join(", ")
}

/// 실행에 쓸 저장값을 읽는다. 무효값과 조회 실패는 원인이 보이는 오류로 끝낸다.
fn stored_policy<H: HostCall>(
    host: &H,
    storage_key: &str,
    valid: &[&str],
    flag: &str,
    tr: &Translator,
) -> Result<Option<String>, IpcMethodError> {
    match read_stored(host, storage_key, valid) {
        Stored::Unset => Ok(None),
        Stored::Valid(v) => Ok(Some(v)),
        Stored::Invalid(value) => Err(IpcMethodError::invalid_params(&t_args(
            tr,
            "codex.params.invalid_setting",
            &[
                ("{key}", storage_key),
                ("{value}", &stored_value_text(&value)),
                ("{valid}", &stored_choices(valid)),
                ("{flag}", flag),
            ],
        ))),
        Stored::Unreadable(error) => Err(IpcMethodError::new(t_args(
            tr,
            "codex.params.unreadable_setting",
            &[
                ("{key}", storage_key),
                ("{error}", &error),
                ("{flag}", flag),
            ],
        ))),
    }
}

/// 실행에 쓸 bypass 토글을 읽는다. 무효값과 조회 실패는 원인이 보이는 오류로 끝낸다.
fn stored_toggle<H: HostCall>(host: &H, tr: &Translator) -> Result<bool, IpcMethodError> {
    match read_toggle(host) {
        StoredToggle::On => Ok(true),
        StoredToggle::Off => Ok(false),
        StoredToggle::Invalid(value) => Err(IpcMethodError::invalid_params(&t_args(
            tr,
            "codex.params.invalid_toggle",
            &[
                ("{key}", AUTO_BYPASS_SETTING),
                ("{value}", &stored_value_text(&value)),
            ],
        ))),
        StoredToggle::Unreadable(error) => Err(IpcMethodError::new(t_args(
            tr,
            "codex.params.unreadable_toggle",
            &[("{key}", AUTO_BYPASS_SETTING), ("{error}", &error)],
        ))),
    }
}

/// 호출별로 준 정책 인자. `full_auto`는 `true`일 때만 켜진 것으로 본다.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct CallPolicy {
    pub(crate) approval: Option<String>,
    pub(crate) sandbox: Option<String>,
    pub(crate) full_auto: bool,
}

/// 호출별 정책 인자 하나. 없거나 `null`이면 미지정, 문자열이 아니면 오류다.
fn call_string(
    params: &Value,
    key: &str,
    tr: &Translator,
) -> Result<Option<String>, IpcMethodError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(other) => Err(IpcMethodError::invalid_params(&t_args(
            tr,
            "codex.params.not_a_string",
            &[("{flag}", key), ("{value}", &other.to_string())],
        ))),
    }
}

/// 호출별 정책 인자를 검사한다. 설정은 읽지 않는다.
/// 타입 오류, `full_auto`와 개별 정책의 병용, 목록 밖 값 순서로 먼저 걸린 것을 돌려준다.
pub(crate) fn call_policy(params: &Value, tr: &Translator) -> Result<CallPolicy, IpcMethodError> {
    let approval = call_string(params, "approval", tr)?;
    let sandbox = call_string(params, "sandbox", tr)?;
    let full_auto = match params.get("full_auto") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(on)) => *on,
        Some(other) => {
            return Err(IpcMethodError::invalid_params(&t_args(
                tr,
                "codex.params.not_a_bool",
                &[("{flag}", "full_auto"), ("{value}", &other.to_string())],
            )));
        }
    };
    if full_auto && (approval.is_some() || sandbox.is_some()) {
        return Err(IpcMethodError::invalid_params(
            tr.t("codex.params.full_auto_conflict"),
        ));
    }
    if let Some(v) = &approval {
        validate_choice("approval", v, VALID_APPROVAL_POLICIES, tr)?;
    }
    if let Some(v) = &sandbox {
        validate_choice("sandbox", v, VALID_SANDBOX_MODES, tr)?;
    }
    Ok(CallPolicy {
        approval,
        sandbox,
        full_auto,
    })
}

/// 명시한 승인·샌드박스 정책을 설정값보다 우선한다.
/// 둘 다 없으면 -a·-s를 넘기지 않아 Codex 자체 설정을 따른다.
/// 호출별 값이 없는 키의 저장값만 읽고, 그 값이 무효이거나 읽을 수 없으면 오류로 끝낸다.
/// full_auto는 두 제한을 우회하는 플래그로 바꾸며 설정을 읽지 않는다.
/// 호출별 정책이 하나도 없으면 bypass 토글을 읽는다. 켜져 있으면 승인·샌드박스 설정이
/// 없을 때만 bypass 플래그를 붙이고, 있으면 충돌 오류로 끝낸다.
pub(crate) fn resolve_policy_args<H: HostCall>(
    host: &H,
    params: &Value,
    tr: &Translator,
) -> Result<String, IpcMethodError> {
    let call = call_policy(params, tr)?;
    if call.full_auto {
        return Ok(BYPASS_FLAG.to_string());
    }
    let per_call = call.approval.is_some() || call.sandbox.is_some();
    let approval = match call.approval {
        Some(v) => Some(v),
        None => stored_policy(
            host,
            APPROVAL_SETTING,
            VALID_APPROVAL_POLICIES,
            "--approval",
            tr,
        )?,
    };
    let sandbox = match call.sandbox {
        Some(v) => Some(v),
        None => stored_policy(host, SANDBOX_SETTING, VALID_SANDBOX_MODES, "--sandbox", tr)?,
    };
    if !per_call && stored_toggle(host, tr)? {
        let set: Vec<&str> = [
            (APPROVAL_SETTING, approval.is_some()),
            (SANDBOX_SETTING, sandbox.is_some()),
        ]
        .into_iter()
        .filter_map(|(key, set)| set.then_some(key))
        .collect();
        if !set.is_empty() {
            return Err(IpcMethodError::invalid_params(&tr.t_replace(
                "codex.params.auto_bypass_conflict",
                "{keys}",
                &set.join(", "),
            )));
        }
        return Ok(BYPASS_FLAG.to_string());
    }

    let mut parts = Vec::new();
    if let Some(a) = approval {
        parts.push(format!("-a {a}"));
    }
    if let Some(s) = sandbox {
        parts.push(format!("-s {s}"));
    }
    Ok(parts.join(" "))
}

pub(crate) fn handle_launch(
    host: &HostHandle,
    accounts: Option<&crate::accounts::Accounts>,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let workspace_name = params
        .get("workspace")
        .and_then(|v| v.as_str())
        .unwrap_or("codex")
        .to_string();
    let directory = optional_str(params, "directory");
    let task = optional_str(params, "task");
    // 정책·계정 오류는 워크스페이스를 만들기 전에 알린다.
    let policy_args = resolve_policy_args(host, params, tr)?;
    let account = crate::accounts::resolve_new(accounts, params, tr)?;

    // cwd는 PTY의 시작 경로로 전달하므로 셸에 cd를 보내지 않는다.
    let mut ws_params = Map::new();
    ws_params.insert("name".into(), Value::String(workspace_name.clone()));
    ws_params.insert("type".into(), Value::String("terminal".into()));
    if let Some(dir) = directory.as_deref() {
        ws_params.insert("cwd".into(), Value::String(dir.to_string()));
    }
    let ws_result = host_call(host, "workspace.create", Value::Object(ws_params))?;
    let workspace_id = ws_result
        .get("id")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| {
            IpcMethodError::new(tr.t_replace(
                "codex.launch.workspace_create_missing_id",
                "{resp}",
                &ws_result.to_string(),
            ))
        })? as u32;
    let surface_id = ws_result
        .get("surface_id")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32);

    if let Some(sid) = surface_id {
        let cmd = make_codex_command(sid, task.as_deref(), &policy_args, Some(account.as_arg()))?;
        send_command(host, sid, cmd)?;
    }

    Ok(json!({
        "workspace_id": workspace_id,
        "workspace_name": workspace_name,
        "surface_id": surface_id,
    }))
}

/// 자식 surface의 부모를 조회한다(`tasty codex parent`). 수신 준비인 `codex.parent`와 다르다.
pub(crate) fn handle_parent_of(
    host: &HostHandle,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let surface = require_target_surface(params, tr)?;
    host_call(host, "terminal.parent", json!({ "surface": surface }))
}

/// 완료 전략의 poll_method가 같은 namespace를 사용하도록 terminal.state를 중계한다.
pub(crate) fn handle_state(
    host: &HostHandle,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let surface = require_target_surface(params, tr)?;
    host_call(host, "terminal.state", json!({ "surface": surface }))
}

/// Codex 호출 문맥을 읽는다. 형식이 틀리면 invalid_params다.
fn codex_caller_of(params: &Value) -> Result<Option<CodexCaller>, IpcMethodError> {
    crate::caller::codex_caller(params).map_err(|e| IpcMethodError::invalid_params(&e))
}

pub(crate) fn handle_tell<H: HostCall>(
    host: &H,
    params: &Value,
    tr: &Translator,
    delivery: &DeliveryCtx<'_>,
) -> Result<Value, IpcMethodError> {
    if let Some(origin) = AttachOrigin::of(params) {
        return remote::serve_tell(host, params, tr, delivery, &origin);
    }
    let caller = codex_caller_of(params)?;
    let surface_id = require_target_surface(params, tr)?;
    // 원격 자식이면 훅은 서버에서 돌므로 이 Tasty 에 세션 기록이 없다. 원격 자식도 결과 경로를 둔다.
    let remote_anchor = remote::child_anchor(host, surface_id, tr)?;
    let message = params
        .get("message")
        .and_then(|v| v.as_str())
        .ok_or_else(|| IpcMethodError::invalid_params(tr.t("codex.params.missing_message")))?;
    // 조회와 검사는 경로를 바꾸기 전에 끝낸다. 여기서 실패하면 아무 기록도 바뀌지 않는다.
    let receiver = match &caller {
        Some(c) => {
            let (receiver, _) = crate::delivery::prepare_receiver(delivery, c)?;
            let key = ownership::caller_key(c);
            if !ownership::owns_child(host, &key, surface_id).map_err(IpcMethodError::from)? {
                return Err(IpcMethodError::invalid_params(&tr.t_replace(
                    "codex.owner.not_own_child",
                    "{surface}",
                    &surface_id.to_string(),
                )));
            }
            Some(receiver)
        }
        None => None,
    };
    let caller_surface = require_u32(params, "caller_surface", tr).ok();
    // 원격 자식이면 이 지시의 수신처.
    let to = match (remote_anchor, &receiver, caller_surface) {
        (None, _, _) | (Some(_), None, None) => None,
        (Some(_), Some(r), _) => Some(crate::delivery::ledger::codex_route(&r.receiver_id)),
        (Some(_), None, Some(surface)) => Some(remote::surface_route(host, surface)?),
    };
    let previous = crate::delivery::ledger::child_receiver(delivery.root, surface_id)
        .map_err(|e| IpcMethodError::new(format!("codex child return record: {e}")))?;
    // 원격 자식의 결과 소유자는 만든 부모로 고정한다. 다른 부모의 tell 은 경로를 바꾸기 전에 거절한다.
    let owner = remote_anchor.map(|_| {
        to.as_ref().map_or_else(
            || tasty_plugin_agent_common::remote_owner::NOBODY.to_string(),
            remote::route_owner,
        )
    });
    let claimed = match &owner {
        Some(owner) => remote::admit(delivery, surface_id, owner, tr)? == Admit::Claimed,
        None => false,
    };
    // 확정된 실패는 경로와 소유를 이전 상태로 되돌린다. 결과불명이면 서버에서 실행됐을 수 있으므로 그대로 둔다.
    let rollback = |e: IpcMethodError| {
        ownership::restore_route(delivery, surface_id, previous.clone());
        if claimed && let Some(owner) = &owner {
            remote::unclaim(delivery, surface_id, owner);
        }
        e
    };
    // 반환 경로는 지시를 보내기 전에 정한다. 자식의 첫 훅이 그 기록을 읽는다.
    let mut warning = None;
    let bound = match &receiver {
        Some(receiver)
            if remote_anchor.is_some() || ownership::is_codex_child(delivery, surface_id) =>
        {
            ownership::bind_route(delivery, surface_id, &receiver.receiver_id).map(|_| ())
        }
        Some(_) => {
            // Codex 훅이 없는 surface에는 완료를 만들지 못하는 경로를 두지 않는다.
            warning = Some(tr.t_replace(
                "codex.owner.not_codex_child",
                "{surface}",
                &surface_id.to_string(),
            ));
            ownership::invalidate_route(delivery, surface_id)
        }
        None => ownership::invalidate_route(delivery, surface_id),
    };
    bound.map_err(rollback)?;
    // 원격 자식이면 이 지시의 route 토큰. 서버는 이 지시로 시작한 턴의 결과에 토큰을 실어 돌려준다.
    let route = to
        .map(|to| {
            crate::delivery::ledger::issue_attach_route(delivery.root, &to)
                .map_err(|e| IpcMethodError::new(format!("codex attach route: {e}")))
        })
        .transpose()
        .map_err(rollback)?;
    // 개행과 제출 처리는 호스트의 terminal.tell에 맡긴다. 원격 자식은 서버의 같은 메서드로 보낸다.
    // 로컬 자식의 완료 문턱은 보내기 전에 정한다. 보내면 호스트가 바로 active 로 바꾼다.
    let local_done_from = remote_anchor
        .is_none()
        .then(|| tell_threshold(host, surface_id));
    let sent = match remote_anchor {
        Some(anchor) => remote::tell(host, anchor, surface_id, message, route, tr)
            .map_err(|e| (e.error, e.unknown)),
        None => host_call(
            host,
            "terminal.tell",
            json!({ "surface": surface_id, "text": message }),
        )
        .map_err(|e| (e, false)),
    };
    let resp = match sent {
        Ok(resp) => resp,
        Err((e, true)) => return Err(e),
        Err((e, false)) => return Err(rollback(e)),
    };
    // 원격 자식의 문턱은 서버가 보내기 전에 정해 응답에 싣는다. 없으면 업그레이드 전 서버다.
    let done_from =
        local_done_from.or_else(|| completion_gate::Threshold::of_reply(&resp, DONE_FROM_KEY));

    if caller.is_none()
        && let Ok(caller) = require_u32(params, "caller_surface", tr)
    {
        // CLI는 호출자 ID를 자동으로 채운다. 유효한 값이 없으면 알림을 등록하지 않는다.
        register_notify_hooks(host, caller, surface_id, "tell", done_from);
    }

    let mut out = resp;
    if let Some(warning) = warning
        && let Some(obj) = out.as_object_mut()
    {
        obj.insert("warning".into(), json!(warning));
    }
    Ok(out)
}

/// Codex 자식의 턴 결과를 받을 수신자를 기록한다. 자식 명령을 보내기 전에 기록해야 첫 훅이
/// 기록을 찾는다.
fn set_child_return(
    delivery: &DeliveryCtx<'_>,
    child: u32,
    child_index: Option<u32>,
    receiver: &crate::delivery::ledger::Receiver,
) -> Result<(), IpcMethodError> {
    crate::delivery::ledger::set_child_receiver(
        delivery.root,
        child,
        &receiver.receiver_id,
        child_index,
    )
    .map_err(|e| IpcMethodError::new(format!("codex child return record: {e}")))
}

fn child_index_of(resp: &Value) -> Option<u32> {
    resp.get("child_index")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
}

/// 부모를 지정하는 요청 인자. Codex 호출자는 자기 부모 키만 쓰며 다른 부모를 명시하면 거절한다.
/// 그 밖의 호출자는 CLI가 채운 surface를 쓴다. `child`는 index로 자식 하나를 고르는 요청의 번호다.
fn parent_args<H: HostCall>(
    host: &H,
    base: Map<String, Value>,
    child: Option<u32>,
    params: &Value,
    caller: Option<&CodexCaller>,
    delivery: &DeliveryCtx<'_>,
    tr: &Translator,
) -> Result<Map<String, Value>, IpcMethodError> {
    let mut p = match caller {
        Some(c) => ownership::parent_request(host, delivery, c, params, child, &base, tr)?,
        None => {
            let mut p = base;
            put_target_surface(&mut p, params, tr)?;
            p
        }
    };
    if let Some(child) = child {
        p.insert("child".into(), json!(child));
    }
    Ok(p)
}

pub(crate) mod remote;
mod sandbox_hint;
mod spawn;
pub(crate) use spawn::handle_spawn;

/// 꼬리가 없는 옛 형식의 완료 훅 명령. 업그레이드 전 서버의 원격 자식과 옛 훅의 정리에 쓴다.
/// 새 형식은 이 명령 뒤에 이벤트·문턱·무장 id 를 붙인다([`completion_gate`]).
fn notify_caller_command(caller_surface: u32, target_surface: u32, kind: &str) -> String {
    format!(
        "{}{kind}",
        notify_caller_group_prefix(caller_surface, target_surface)
    )
}

/// 같은 부모·대상의 완료 그룹이 공유하는 명령 앞부분. 등록할 때 이 앞부분으로 기존 그룹을 찾아 바꾼다.
fn notify_caller_group_prefix(caller_surface: u32, target_surface: u32) -> String {
    format!("tasty codex notify-caller --caller {caller_surface} --target {target_surface} --kind ")
}

/// 턴 종료·종료 줄의 문구. 상태 변경을 알릴 뿐 작업 성공을 뜻하지는 않는다.
fn notify_caller_message(tr: &Translator, kind: &str, target: u32) -> String {
    tr.t("codex.notify.done_message")
        .replace("{target}", &target.to_string())
        .replace("{kind}", kind)
}

/// 샌드박스 초기화 실패를 추정할 때 찾는 문구. 꼬리 없는 옛 훅은 화면에서 찾으며, 화면에서는 대화 내용에도 나타날
/// 수 있다. 새 형식은 도구 결과의 `bwrap:` 줄에서 찾는다([`sandbox_hint`]).
const SANDBOX_FAILURE_MARKER: &str = "RTM_NEWADDR";

/// 완료 로그에 덧붙일 번역된 샌드박스 안내의 키.
const SANDBOX_FAILURE_HINT_KEY: &str = "codex.notify.sandbox_hint";

/// 화면에 오류 표식이 있으면 샌드박스 초기화 실패 가능성을 안내한다.
fn detect_sandbox_failure_hint(tr: &Translator, screen_text: &str) -> Option<String> {
    if screen_text.contains(SANDBOX_FAILURE_MARKER) {
        Some(tr.t(SANDBOX_FAILURE_HINT_KEY).to_string())
    } else {
        None
    }
}

/// 화면 조회에 실패하거나 표식이 없으면 원래 완료 문구만 반환한다.
fn append_sandbox_hint_if_detected(
    tr: &Translator,
    base: String,
    screen_text: Option<&str>,
) -> String {
    match screen_text.and_then(|s| detect_sandbox_failure_hint(tr, s)) {
        Some(hint) => format!("{base} {hint}"),
        None => base,
    }
}

/// 꼬리 없는 옛 훅에서 오류 표식을 찾을 최근 화면 줄 수.
const SCREEN_TEXT_SCAN_LINES: u64 = 800;

/// 힌트에 쓸 화면 내용을 읽는다. 조회에 실패하면 힌트만 생략한다.
fn fetch_screen_text_for_hint<H: HostCall>(host: &H, target: u32) -> Option<String> {
    host.call(
        "surface.screen_text",
        json!({ "surface_id": target, "lines": SCREEN_TEXT_SCAN_LINES }),
    )
    .ok()
    .and_then(|v| v.get("text").and_then(|t| t.as_str()).map(str::to_string))
}

/// 원격 tell·spawn 응답에서 서버가 정한 완료 문턱을 싣는 키.
pub(crate) const DONE_FROM_KEY: &str = "done_from";

/// 완료 그룹의 이벤트별 호스트 훅 이름. 매니페스트에 선언한 이름이다(process-exit 는 내장).
const NOTIFY_HOOK_EVENTS: completion_gate::HookEvents = completion_gate::HookEvents {
    idle: "codex-idle",
    input: "needs-input",
    exit: "process-exit",
};

fn notify_group<'a>(target: u32, prefix: &'a str, kind: &'a str) -> completion_gate::Group<'a> {
    completion_gate::Group {
        target,
        prefix,
        kind,
        events: NOTIFY_HOOK_EVENTS,
        seq_key: ACTIVITY_SEQ_META_KEY,
        agent: "codex",
    }
}

/// tell 의 완료 문턱. 보내기 전의 상태와 활동 순번으로 정한다. 진행 중인 턴에 흡수되거나 승인 대기를 이어 갈
/// 수 있으면 그 턴의 끝도 완료로 세고, 다음 턴으로 넘어가는 경우를 위해 턴 종료를 두 번 알린다. Codex 에는
/// 보류하는 Stop 이 없다.
pub(crate) fn tell_threshold<H: HostCall>(host: &H, target: u32) -> completion_gate::Threshold {
    let state = completion_gate::target_state(host, target);
    let seq = completion_gate::activity_seq(host, target, ACTIVITY_SEQ_META_KEY);
    completion_gate::threshold(state.as_deref(), seq, false)
}

/// 새 활동이 시작된 뒤의 턴 종료만 완료로 세는 문턱. spawn 이 쓴다.
pub(crate) fn next_activity_threshold<H: HostCall>(host: &H, target: u32) -> u64 {
    completion_gate::activity_seq(host, target, ACTIVITY_SEQ_META_KEY) + 1
}

/// codex-idle·needs-input·process-exit 완료 훅을 이벤트마다 다른 명령으로 등록한다. `done_from` 은 완료로 셀
/// 활동 순번의 문턱이다. `None` 이면 문턱을 모르는 원격 서버(업그레이드 전)의 자식이므로 예전처럼 세 이벤트에
/// 같은 명령을 건다.
/// 등록 실패는 경고만 남기며 spawn/tell 성공을 취소하지 않는다.
fn register_notify_hooks<H: HostCall>(
    host: &H,
    caller_surface: u32,
    target_surface: u32,
    kind: &str,
    done_from: Option<completion_gate::Threshold>,
) {
    let prefix = notify_caller_group_prefix(caller_surface, target_surface);
    match done_from {
        Some(done_from) => {
            completion_gate::arm(
                host,
                &notify_group(target_surface, &prefix, kind),
                done_from,
                true,
            );
        }
        None => {
            let cmd = notify_caller_command(caller_surface, target_surface, kind);
            tasty_plugin_agent_common::host_call::register_completion_hooks(
                host,
                target_surface,
                &cmd,
                &prefix,
                &[
                    NOTIFY_HOOK_EVENTS.idle,
                    NOTIFY_HOOK_EVENTS.input,
                    NOTIFY_HOOK_EVENTS.exit,
                ],
                "codex",
            );
        }
    }
}

/// 완료 훅 하나의 처리. 명령 꼬리(`--event`·`--done-from`·`--arm`)가 있으면 활동과 무장으로 줄을 정한다.
/// 턴 종료는 spawn·tell 뒤 새 활동이 있었을 때 한 번만, 승인 대기는 대기마다, 종료는 항상 알린다.
/// 꼬리가 없는 옛 훅은 예전처럼 상태로 줄을 정하고, 새 형식으로 다시 무장한다.
pub(crate) fn handle_notify_caller<H: HostCall>(
    host: &H,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let caller = require_u32(params, "caller", tr)?;
    let target = require_u32(params, "target", tr)?;
    let kind = optional_str(params, "kind").unwrap_or_else(|| "tell".into());
    let Some(tail) = completion_gate::Tail::of_params(params) else {
        return legacy_notify_caller(host, caller, target, &kind, tr);
    };
    let _serial = completion_gate::serialize();
    let prefix = notify_caller_group_prefix(caller, target);
    let group = notify_group(target, &prefix, &kind);
    let remote = remote::child_anchor(host, target, tr)
        .ok()
        .flatten()
        .is_some();
    let evaluation = completion_gate::evaluate(host, &group, tail, remote, || {
        std::thread::sleep(completion_gate::REMOTE_SEQ_PAUSE)
    });
    let line = match evaluation.verdict.decision {
        completion_gate::Decision::Done => Some(done_line(
            host,
            tr,
            &kind,
            target,
            evaluation.state.as_deref(),
            HintBasis::SinceActivity(tail.done_from),
        )),
        completion_gate::Decision::NeedsInput => Some((
            crate::notice::NoticeKind::NeedsInput,
            needs_input_message(tr, &kind, target),
        )),
        completion_gate::Decision::Exited => Some((
            crate::notice::NoticeKind::Exited,
            notify_caller_message(tr, &kind, target),
        )),
        completion_gate::Decision::Skip => None,
    };
    let written = line.is_some();
    if let Some((notice, line)) = line
        && let Err(e) = crate::notice::append(caller, notice, &line)
    {
        tracing::warn!("codex notify-caller completion-log append failed: {e}");
    }
    completion_gate::finish(host, &group, tail, evaluation.verdict);
    Ok(json!({ "written": written }))
}

/// 샌드박스 안내를 판정할 근거.
enum HintBasis {
    /// 이 활동 순번 이상에서 도구 결과가 실패를 냈는가. 새 형식 훅의 `done_from` 이다. `idle-twice` 의 두 번째
    /// 턴 종료는 `finish` 가 다시 건 꼬리의 `done_from`(그때 순번 + 1)이라 두 번째 턴의 도구만 본다.
    SinceActivity(u64),
    /// 최근 화면에 표식이 있는가. 꼬리 없는 옛 훅만 쓴다.
    Screen,
}

/// 끝난 턴의 줄. 샌드박스 실패 근거가 있으면 안내를 붙여 error 로 쓴다.
fn done_line<H: HostCall>(
    host: &H,
    tr: &Translator,
    kind: &str,
    target: u32,
    state: Option<&str>,
    basis: HintBasis,
) -> (crate::notice::NoticeKind, String) {
    let message = notify_caller_message(tr, kind, target);
    let with_hint = match basis {
        HintBasis::SinceActivity(done_from) => {
            if sandbox_hint::failed_since(host, target, done_from) {
                format!("{message} {}", tr.t(SANDBOX_FAILURE_HINT_KEY))
            } else {
                message.clone()
            }
        }
        HintBasis::Screen => {
            let screen_text = fetch_screen_text_for_hint(host, target);
            append_sandbox_hint_if_detected(tr, message.clone(), screen_text.as_deref())
        }
    };
    let notice = crate::notice::NoticeKind::of_done_line(state, with_hint != message);
    (notice, with_hint)
}

/// 대상이 승인을 기다린다는 줄. 턴 종료 줄과 문구가 다르다.
fn needs_input_message(tr: &Translator, kind: &str, target: u32) -> String {
    tr.t("codex.notify.needs_input_message")
        .replace("{target}", &target.to_string())
        .replace("{kind}", kind)
}

/// 꼬리가 없는 옛 훅의 처리. 상태로 줄을 정해 쓰고 같은 명령의 남은 훅을 지운다. 대상이 조회되면 새 형식으로
/// 다시 무장한다.
fn legacy_notify_caller<H: HostCall>(
    host: &H,
    caller: u32,
    target: u32,
    kind: &str,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let (notice, line) = done_line(
        host,
        tr,
        kind,
        target,
        target_state(host, target).as_deref(),
        HintBasis::Screen,
    );

    // 로그 쓰기에 실패해도 경고를 남기고 훅 정리를 계속한다.
    if let Err(e) = crate::notice::append(caller, notice, &line) {
        tracing::warn!("codex notify-caller completion-log append failed: {e}");
    }

    let expected_command = notify_caller_command(caller, target, kind);
    cleanup_sibling_hooks(host, target, &expected_command);

    rearm_if_still_alive(host, caller, target, kind);

    Ok(json!({ "written": true }))
}

/// 대상의 현재 상태(`idle`·`needs_input`·`exited` 등). 조회에 실패하면 `None` 이며 완료 줄은 info 로 남는다.
fn target_state<H: HostCall>(host: &H, target: u32) -> Option<String> {
    completion_gate::target_state(host, target)
}

/// 옛 훅을 처리한 뒤 대상 터미널이 조회되면 새 형식으로 다시 무장한다. 조회 실패 시 생략한다.
/// 이미 idle 이면 그 턴 종료를 알렸으므로 턴 종료 훅은 걸지 않는다.
/// 터미널의 존재 여부만 확인하므로 프로세스가 실행 중이라는 뜻은 아니다.
fn rearm_if_still_alive<H: HostCall>(host: &H, caller: u32, target: u32, kind: &str) {
    if !surface_is_alive(host, target) {
        return;
    }
    let prefix = notify_caller_group_prefix(caller, target);
    let with_idle = target_state(host, target).as_deref() != Some("idle");
    completion_gate::arm(
        host,
        &notify_group(target, &prefix, kind),
        completion_gate::Threshold::once(next_activity_threshold(host, target)),
        with_idle,
    );
}

/// 자식 목록과 상태를 읽어 경고를 만든다. 조회 실패 시 경고를 생략한다.
fn compute_spawn_warning<H: HostCall>(host: &H, parent: Value, tr: &Translator) -> Option<String> {
    let c = spawn_census_for(host, parent)?;
    build_spawn_warning(tr, c.total, &c.idle, &c.stale, c.threshold)
}

/// 자식 수가 기준을 넘으면 경고한다. idle과 stale은 확인 근거가 달라 따로 안내한다.
fn build_spawn_warning(
    tr: &Translator,
    total: usize,
    idle_indices: &[u64],
    stale_indices: &[u64],
    threshold: f64,
) -> Option<String> {
    if (total as f64) <= threshold {
        return None;
    }
    let mut msg = tr
        .t_replace("codex.spawn_warning.total", "{total}", &total.to_string())
        .replace("{threshold}", &threshold.to_string());
    if !idle_indices.is_empty() {
        msg.push_str(&tr.t_replace(
            "codex.spawn_warning.idle",
            "{indices}",
            &join_indices(idle_indices),
        ));
    }
    if !stale_indices.is_empty() {
        msg.push_str(&tr.t_replace(
            "codex.spawn_warning.stale",
            "{indices}",
            &join_indices(stale_indices),
        ));
    }
    Some(msg)
}

/// 호스트의 children 응답을 그대로 반환한다. Claude 플러그인의 배열 응답과 다르다.
pub(crate) fn handle_children<H: HostCall>(
    host: &H,
    params: &Value,
    tr: &Translator,
    delivery: &DeliveryCtx<'_>,
) -> Result<Value, IpcMethodError> {
    let caller = codex_caller_of(params)?;
    let cp = parent_args(
        host,
        Map::new(),
        None,
        params,
        caller.as_ref(),
        delivery,
        tr,
    )?;
    host_call(host, "terminal.children", Value::Object(cp))
}

/// 부모와 선택한 역할의 자식에게 보낼 텍스트를 호스트에 전달한다.
pub(crate) fn handle_broadcast<H: HostCall>(
    host: &H,
    params: &Value,
    tr: &Translator,
    delivery: &DeliveryCtx<'_>,
) -> Result<Value, IpcMethodError> {
    let caller = codex_caller_of(params)?;
    let text = params
        .get("text")
        .and_then(|v| v.as_str())
        .ok_or_else(|| IpcMethodError::invalid_params(tr.t("codex.params.missing_text")))?;
    let mut bp = forward(params, &["role"]);
    bp.insert("text".into(), json!(text));
    let bp = parent_args(host, bp, None, params, caller.as_ref(), delivery, tr)?;
    host_call(host, "terminal.broadcast", Value::Object(bp))
}

/// 호스트의 killed_surface_id·child_index 응답을 그대로 반환한다.
pub(crate) fn handle_kill<H: HostCall>(
    host: &H,
    params: &Value,
    tr: &Translator,
    delivery: &DeliveryCtx<'_>,
) -> Result<Value, IpcMethodError> {
    if let Some(origin) = AttachOrigin::of(params) {
        return remote::serve_kill(host, params, tr, delivery, &origin);
    }
    let caller = codex_caller_of(params)?;
    let child = require_u32(params, "child", tr)?;
    let kp = parent_args(
        host,
        Map::new(),
        Some(child),
        params,
        caller.as_ref(),
        delivery,
        tr,
    )?;
    if let Some(surface) = remote::child_by_index(host, &kp, child)
        && let Some(anchor) = remote::child_anchor(host, surface, tr)?
    {
        return remote::kill(host, delivery, anchor, surface, child, tr);
    }
    let resp = host_call(host, "terminal.kill", Value::Object(kp))?;
    // 닫힌 자식의 경로는 더 쓰지 않는다. 이미 기록한 결과는 남는다.
    if let Some(killed) = resp
        .get("killed_surface_id")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        && let Err(e) = crate::delivery::ledger::clear_child_receiver(delivery.root, killed)
    {
        tracing::warn!("codex child return record for killed surface {killed}: {e}");
    }
    Ok(resp)
}

pub(crate) fn handle_respawn<H: HostCall>(
    host: &H,
    params: &Value,
    tr: &Translator,
    delivery: &DeliveryCtx<'_>,
) -> Result<Value, IpcMethodError> {
    let caller = codex_caller_of(params)?;
    let child = require_u32(params, "child", tr)?;
    let prompt = optional_str(params, "prompt");
    // 정책 오류는 수신처 준비와 재시작 전에 알린다.
    let policy_args = resolve_policy_args(host, params, tr)?;
    let receiver = match &caller {
        Some(c) => Some(crate::delivery::prepare_receiver(delivery, c)?.0),
        None => None,
    };

    // 자식 재시작과 상태 갱신은 호스트에 맡긴 뒤 Codex 명령을 보낸다.
    let rp = parent_args(
        host,
        forward(params, &["cwd", "role", "nickname"]),
        Some(child),
        params,
        caller.as_ref(),
        delivery,
        tr,
    )?;
    // 재시작하는 자식은 기존 세션이라 기본 계정이 아니라 그 세대 기록의 계정으로 연다. 자식
    // surface를 읽기 전용 조회로 먼저 정하고, 계정을 확인한 뒤에야 재시작한다.
    let mut lookup = rp.clone();
    for key in ["cwd", "role", "nickname"] {
        lookup.remove(key);
    }
    let looked_up = remote::child_by_index(host, &lookup, child).ok_or_else(|| {
        IpcMethodError::new(tr.t_replace("codex.respawn.no_child", "{child}", &child.to_string()))
    })?;
    let account = recorded_account(delivery, looked_up, tr)?;
    let resp = host_call(host, "terminal.respawn", Value::Object(rp))?;
    let child_sid = resp
        .get("child_surface_id")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32)
        .ok_or_else(|| {
            IpcMethodError::new(tr.t_replace(
                "codex.respawn.missing_child_surface_id",
                "{resp}",
                &resp.to_string(),
            ))
        })?;
    // 조회와 재시작 사이에 자식이 바뀌었으면 확인한 계정이 그 자식의 것이 아니다.
    if child_sid != looked_up {
        return Err(IpcMethodError::new(t_args(
            tr,
            "codex.respawn.child_changed",
            &[
                ("{expected}", &looked_up.to_string()),
                ("{actual}", &child_sid.to_string()),
            ],
        )));
    }
    // 새 Codex 명령을 보내기 전에 경로를 정한다. Codex 대화가 아닌 호출자는 이전 경로를 지운다.
    match &receiver {
        Some(receiver) => set_child_return(delivery, child_sid, child_index_of(&resp), receiver)?,
        None => ownership::invalidate_route(delivery, child_sid)?,
    }

    let cmd = make_codex_command(
        child_sid,
        prompt.as_deref(),
        &policy_args,
        Some(account.as_arg()),
    )?;
    send_command(host, child_sid, cmd)?;

    Ok(resp)
}

/// surface의 현재 세대 기록이 정한 계정. 기록이 없거나 계정 필드 이전 기록이면 System default다.
/// 기록의 계정이 지워졌으면 오류다(다른 계정으로 대체하지 않는다).
pub(crate) fn recorded_account(
    delivery: &DeliveryCtx<'_>,
    surface: u32,
    tr: &Translator,
) -> Result<tasty_plugin_agent_common::accounts::AccountArg, IpcMethodError> {
    let recorded = crate::session::registry::current_gen(delivery.root, surface)
        .and_then(|generation| match generation {
            Some(generation) => crate::session::registry::read_session(delivery.root, &generation),
            None => Ok(None),
        })
        .map_err(|e| IpcMethodError::new(format!("codex session registry: {e}")))?
        .and_then(|session| session.account);
    crate::accounts::check_recorded(delivery.accounts, recorded.as_deref(), tr)
}

/// 훅이 무시된 이유. 상태·메타데이터·턴 보고를 바꾸지 않는다.
fn ignored(reason: &str) -> Value {
    json!({ "ignored": reason, "host_call_failures": 0 })
}

/// 세대의 thread를 incoming으로 옮겨도 되는지 세대의 소유 서버에 확인한다. 훅은 동기로 실행되므로
/// 같은 TUI가 대화를 바꾼 훅이면 그 thread가 지금 `active`이고 이전 thread는 아니다. 늦게 도착한
/// 이전 대화의 훅이면 그 thread는 이미 `active`가 아니다. 확인하지 못하면 옮기지 않는다.
fn verify_switch(
    delivery: &DeliveryCtx<'_>,
    session: &crate::session::registry::Session,
    bound: &str,
    incoming: &str,
) -> Result<(), &'static str> {
    let endpoint =
        crate::session::registry::ready_endpoint(delivery.root, session).map_err(|e| {
            tracing::warn!("codex hook: cannot verify a thread switch: {e}");
            "unverified_session"
        })?;
    let live = |thread: &str| {
        (delivery.live)(&endpoint, thread).map_err(|e| {
            tracing::warn!("codex hook: cannot verify a thread switch: {e}");
            "unverified_session"
        })
    };
    if live(incoming)? && !live(bound)? {
        Ok(())
    } else {
        Err("stale_session")
    }
}

/// thread가 빈 세대에 `incoming`을 묶어도 되는지 세대의 소유 서버에 확인한다. SessionStart는 그
/// thread가 로드돼 있을 때(`owned_loaded`), 그 밖의 훅은 지금 실행 중일 때(`live`) 묶는다. Codex
/// 도구가 실행한 중첩 codex는 세대 값을 물려받지만 그 thread는 이 서버에 없다. 서버가 아니라고
/// 답하면 `stale_session`, 확인하지 못하면 `unverified_session`이다.
fn verify_adopt(
    delivery: &DeliveryCtx<'_>,
    session: &crate::session::registry::Session,
    incoming: &str,
    session_start: bool,
) -> Result<(), &'static str> {
    let unverified = |e: String| {
        tracing::warn!("codex hook: cannot verify a thread for an empty session: {e}");
        "unverified_session"
    };
    let endpoint =
        crate::session::registry::ready_endpoint(delivery.root, session).map_err(unverified)?;
    let probe = if session_start {
        delivery.owned_loaded
    } else {
        delivery.live
    };
    if probe(&endpoint, incoming).map_err(unverified)? {
        Ok(())
    } else {
        Err("stale_session")
    }
}

/// 설치한 Codex 훅을 호스트 상태와 알림으로 변환한다.
/// helper가 넘긴 세대가 그 surface의 현재 세대일 때만 적용한다. 사용자가 직접 실행한
/// codex, 공유 daemon의 오래된 환경, 이전 세대의 훅은 무시한다. 세대 값을 물려받은 중첩
/// codex의 훅은 그 thread를 소유 서버가 확인하지 못하므로 무시한다.
/// 전파하지 않은 호출 실패는 host_call_failures에 센다.
/// Codex용 셸 명령은 이 내부 응답을 버리고 빈 객체를 반환한다.
pub(crate) fn handle_hook<H: HostCall>(
    host: &H,
    params: &Value,
    tr: &Translator,
    delivery: &DeliveryCtx<'_>,
) -> Result<Value, IpcMethodError> {
    let event = params
        .get("event")
        .and_then(|v| v.as_str())
        .ok_or_else(|| IpcMethodError::invalid_params(tr.t("codex.params.missing_event")))?;
    // 대상 누락에만 훅 전용 안내를 쓰고 형식 오류·값 충돌은 그대로 반환한다.
    let surface_id = optional_target_surface(params, tr)?
        .ok_or_else(|| IpcMethodError::invalid_params(tr.t("codex.hook.requires_surface")))?;
    let new_state = if event == "session-end" {
        None
    } else {
        Some(hook_event_to_state(event, tr)?)
    };
    let Some(generation) = params
        .get("gen")
        .and_then(Value::as_str)
        .filter(|g| crate::ids::is_generation(g))
    else {
        return Ok(ignored("no_generation"));
    };
    let registry_err =
        |e: std::io::Error| IpcMethodError::new(format!("codex session registry: {e}"));
    let Some(mut session) =
        crate::session::registry::current_session(delivery.root, surface_id, generation)
            .map_err(registry_err)?
    else {
        return Ok(ignored("stale_generation"));
    };
    let hook_session = params
        .get("session")
        .and_then(Value::as_str)
        .filter(|s| crate::ids::is_uuid(s))
        .map(str::to_ascii_lowercase);
    // Native TUI selections are registered by the relay before its response is delivered.
    // Background threads can stay active in the same server; their hooks cannot select a tab.
    if session.native_args.is_some() && session.thread.as_ref() != hook_session.as_ref() {
        return Ok(ignored("other_thread"));
    }
    let mut moved = false;
    // 세대의 thread가 비었으면(새 대화, 또는 이전 대화가 내려간 뒤) 소유 서버가 그 thread를
    // 확인할 때만 묶는다. 확인하지 못한 훅은 상태를 바꾸지 않고 무시한다.
    if session.thread.is_none()
        && event != "session-end"
        && let Some(other) = &hook_session
    {
        if let Err(reason) = verify_adopt(delivery, &session, other, event == "session-start") {
            return Ok(ignored(reason));
        }
        if !admit_hook_thread(host, delivery, &session, other)? {
            return Ok(ignored("thread_busy"));
        }
        crate::session::registry::bind_thread(delivery.root, other, &session.generation)
            .map_err(registry_err)?;
        session.thread = Some(other.clone());
        crate::session::registry::write_session(delivery.root, &session).map_err(registry_err)?;
        moved = true;
    }
    // 이 세대의 thread와 다른 thread의 훅은 같은 TUI가 대화를 바꾼 것일 수도, 이전 대화의 늦은
    // 훅일 수도 있다. 세대의 소유 서버가 그 thread를 지금 실행 중이라고 확인할 때만 옮긴다.
    if let (Some(bound), Some(other)) = (session.thread.clone(), &hook_session)
        && &bound != other
    {
        if event == "session-end" {
            return Ok(ignored("other_thread"));
        }
        if let Err(reason) = verify_switch(delivery, &session, &bound, other) {
            return Ok(ignored(reason));
        }
        if !admit_hook_thread(host, delivery, &session, other)? {
            return Ok(ignored("thread_busy"));
        }
        crate::session::registry::bind_thread(delivery.root, other, &session.generation)
            .map_err(registry_err)?;
        crate::session::registry::unbind_thread(delivery.root, &bound, &session.generation)
            .map_err(registry_err)?;
        release_ended(delivery, &session, &bound);
        session.thread = Some(other.clone());
        crate::session::registry::write_session(delivery.root, &session).map_err(registry_err)?;
        moved = true;
    }
    let bound_now = if moved { session.thread.clone() } else { None };
    if event == "session-end" {
        return handle_session_end(host, delivery, &session, hook_session.as_deref());
    }
    let Some(new_state) = new_state else {
        return Ok(ignored("unknown_event"));
    };

    // terminal.set_state 실패는 반환 오류로 전파하므로 이 수에는 포함하지 않는다.
    let mut host_call_failures: usize = 0;
    // 대화를 옮겼으면 복원 명령도 새 thread로 바꾼다. session-start는 아래에서 기록한다.
    if moved
        && event != "session-start"
        && let Some(thread) = session.thread.clone()
    {
        host_call_failures += record_session_meta(host, surface_id, &session, &thread);
    }
    match event {
        "session-start" => {
            if let Some(thread) = &hook_session {
                if let Some(model) = params.get("model").and_then(Value::as_str) {
                    session.model = Some(model.to_string());
                }
                crate::session::registry::write_session(delivery.root, &session)
                    .map_err(registry_err)?;
                // 재시작·복원에 쓸 세션 메타데이터를 기록한다.
                host_call_failures += record_session_meta(host, surface_id, &session, thread);
            }
        }
        "prompt-submit" => {
            crate::child_return::note_prompt(&mut session, params);
            crate::session::registry::write_session(delivery.root, &session)
                .map_err(registry_err)?;
        }
        _ => {}
    }
    // 새로 묶인 thread가 있으면 같은 세대의 이전 thread가 unload로 남긴 종료 후보는 종료가 아니다.
    // 이후 세대가 끝나도 종료는 지금 thread의 SessionEnd로 한 번만 기록된다.
    if let Some(thread) = &bound_now
        && let Err(e) =
            crate::delivery::turns::retire_unloaded_exits(delivery, &session.generation, thread)
    {
        tracing::warn!("codex hook: retire exits of unloaded threads: {e}");
        host_call_failures += 1;
    }
    // agent task 의 턴 결과를 idle 상태보다 먼저 보고한다.
    crate::task_turn::report(host, event, surface_id, params);
    // 새 활동이면 상태보다 먼저 활동 순번을 올린다. 부모 완료 알림은 이 순번이 오른 뒤의 턴 종료만 센다.
    if new_state == "active" {
        let seq = completion_gate::activity_seq(host, surface_id, ACTIVITY_SEQ_META_KEY) + 1;
        // 샌드박스 실패 기록을 순번보다 먼저 쓴다. 순번 N 을 본 쪽은 그 순번의 기록도 본다(원격 relay 도 같은 순서).
        if event == "post-tool-use" && sandbox_hint::tool_failed(params.get("tool_response")) {
            host_call_failures += sandbox_hint::record(host, surface_id, seq);
        }
        host_call_failures += count_activity(host, surface_id, seq);
    }
    // 턴 진행 보고는 상태보다 먼저 보낸다. 상태 갱신이 실패해 여기서 돌아가도 해제가 빠지지 않는다.
    // 승인 대기는 턴이 끝난 것이 아니므로 앞선 보고를 그대로 둔다.
    match new_state {
        "active" => crate::busy::report(host, surface_id, true),
        "idle" => crate::busy::report(host, surface_id, false),
        _ => {}
    }
    // 상태 갱신 실패는 호출자에게 알린다. 뒤의 알림 실패는 집계하고 계속한다.
    host_call(
        host,
        "terminal.set_state",
        json!({"surface":surface_id,"state":new_state}),
    )?;
    // 턴 종료 훅과 승인 대기 화면 알림은 상태 갱신과 별도로 보낸다.
    host_call_failures += apply_hook_side_effects(host, event, surface_id);
    // 이 터미널이 Codex 부모의 자식이면 턴 경계를 부모 대화로 보낸다.
    let report = crate::child_return::report(delivery, &session, event, params);
    host_call_failures += report.failures;
    // 붙어 있는 부모 TUI가 생겼으면 보류한 결과를 보낸다.
    if (event == "session-start" || moved)
        && let Some(thread) = &session.thread
    {
        crate::delivery::flush_thread(delivery, thread);
    }
    let mut out = json!({ "host_call_failures": host_call_failures });
    if let Some(reason) = report.rejected {
        out["child_return_rejected"] = json!(reason);
    }
    Ok(out)
}

/// session-end는 그 thread가 내려갔다는 뜻이다. TUI가 끝났을 수도, 대화를 바꾼 뒤 이전 thread가
/// unload됐을 수도 있다(Codex 0.154의 `reason`은 늘 `other`). 종료 후보를 남기고(세대가 끝났을
/// 때만 종료로 기록된다), 그 thread의 경로·세션 메타데이터를 지우고 세대의 thread를 비운다.
/// 다음 대화의 SessionStart는 첫 턴 직전에 오며 소유 서버가 그 thread를 확인하면 비운 세대에
/// 묶인다. 이미 내려간 thread의 늦은 훅은 확인되지 않아 무시된다. 실패는 집계한다.
fn handle_session_end<H: HostCall>(
    host: &H,
    delivery: &DeliveryCtx<'_>,
    session: &crate::session::registry::Session,
    hook_session: Option<&str>,
) -> Result<Value, IpcMethodError> {
    let Some(thread) = session
        .thread
        .as_deref()
        .filter(|t| Some(*t) == hook_session)
    else {
        return Ok(ignored("other_thread"));
    };
    // 턴 도중에 끝난 대화는 Stop 을 보내지 않는다.
    crate::busy::report(host, session.surface, false);
    let failures = crate::child_return::report(delivery, session, "session-end", &json!({}))
        .failures
        + clear_ended_thread(host, delivery, session, thread);
    Ok(json!({"host_call_failures":failures}))
}

/// 훅이 본 thread를 이 세대로 접수한다. 다른 세대가 실행 중이면(relay 접수를 거치지 않은 서버 직접
/// 연결) 색인하지 않고 알림 1건을 낸 뒤 거짓을 돌려준다.
fn admit_hook_thread<H: HostCall>(
    host: &H,
    delivery: &DeliveryCtx<'_>,
    session: &crate::session::registry::Session,
    thread: &str,
) -> Result<bool, IpcMethodError> {
    use crate::session::claims;
    let ended = claims::ended_with_server(delivery.root, thread);
    match claims::admit(delivery.root, thread, &session.generation, &ended)
        .map_err(|e| IpcMethodError::new(format!("codex thread claim: {e}")))?
    {
        claims::Admit::Admitted => Ok(true),
        claims::Admit::Busy { surface } => {
            let body = t_args(
                delivery.tr,
                "codex.session.thread_busy",
                &[
                    ("{thread}", thread),
                    ("{surface}", &surface.map_or("-".into(), |s| s.to_string())),
                ],
            );
            tracing::warn!("codex session s{}: {body}", session.surface);
            if let Err(e) = host.call(
                "notification.create",
                json!({
                    "title": delivery.tr.t("codex.accounts.run_title"),
                    "body": body,
                    "surface_id": session.surface,
                }),
            ) {
                tracing::warn!("codex thread busy notification: {e}");
            }
            Ok(false)
        }
    }
}

/// 세대가 내려놓은 thread의 claim을 해제한다(그 서버에서 내려갔을 때만).
fn release_ended(
    delivery: &DeliveryCtx<'_>,
    session: &crate::session::registry::Session,
    thread: &str,
) {
    if let Ok(endpoint) = crate::session::registry::ready_endpoint(delivery.root, session) {
        crate::session::release_unloaded(
            delivery.root,
            &endpoint,
            thread,
            &session.generation,
            delivery.owned_loaded,
        );
    }
}

/// 내려간 `thread`의 경로·세션 메타데이터를 지우고 세대의 thread를 비운다. 실패한 수를 돌려준다.
fn clear_ended_thread<H: HostCall>(
    host: &H,
    delivery: &DeliveryCtx<'_>,
    session: &crate::session::registry::Session,
    thread: &str,
) -> usize {
    let mut failures = 0;
    if let Err(e) =
        crate::session::registry::unbind_thread(delivery.root, thread, &session.generation)
    {
        tracing::warn!("codex session-end route cleanup: {e}");
        failures += 1;
    }
    release_ended(delivery, session, thread);
    if let Err(error) = host.call(
        "surface.meta.unset",
        json!({"surface_id":session.surface,"key":"codex-session-id"}),
    ) {
        tracing::warn!("codex session-end metadata cleanup: {error}");
        failures += 1;
    }
    failures + clear_generation_thread(delivery, session)
}

/// 세대의 thread를 비운다. 실패한 수를 돌려준다.
fn clear_generation_thread(
    delivery: &DeliveryCtx<'_>,
    session: &crate::session::registry::Session,
) -> usize {
    let ended = crate::session::registry::Session {
        thread: None,
        ..session.clone()
    };
    if let Err(e) = crate::session::registry::write_session(delivery.root, &ended) {
        tracing::warn!("codex session-end thread cleanup: {e}");
        return 1;
    }
    0
}

/// 세션 ID와 복원 명령을 기록하고 실패한 호출 수를 반환한다.
fn record_session_meta<H: HostCall>(
    host: &H,
    surface_id: u32,
    session: &crate::session::registry::Session,
    thread: &str,
) -> usize {
    let restore = match crate::session::restore_line(session, thread) {
        Ok(line) => line,
        Err(e) => {
            tracing::warn!("codex restore command: {e}");
            return 1;
        }
    };
    let mut failures = 0;
    for (key, value) in [
        ("codex-session-id", thread.to_string()),
        ("restore.command", restore),
    ] {
        if let Err(e) = host.call(
            "surface.meta.set",
            json!({ "surface_id": surface_id, "key": key, "value": value }),
        ) {
            tracing::warn!("codex hook meta.set '{key}' failed: {e}");
            failures += 1;
        }
    }
    failures
}

/// surface meta 키 — 새 활동(prompt-submit·session-start·post-tool-use)마다 1 올리는 순번. 부모 완료 알림은
/// spawn·tell 뒤 이 순번이 오른 다음의 턴 종료만 완료로 센다. 원격 mirror 에도 relay 한다.
pub(crate) const ACTIVITY_SEQ_META_KEY: &str = "codex-activity-seq";

/// 새 활동 순번(지금 값 + 1)을 meta 에 쓴다. 실패한 호출 수를 반환한다.
fn count_activity<H: HostCall>(host: &H, surface_id: u32, seq: u64) -> usize {
    match host.call(
        "surface.meta.set",
        json!({ "surface_id": surface_id, "key": ACTIVITY_SEQ_META_KEY, "value": seq.to_string() }),
    ) {
        Ok(_) => 0,
        Err(e) => {
            tracing::warn!("codex hook: activity sequence of s{surface_id} not recorded: {e}");
            1
        }
    }
}

/// 턴 종료·승인 대기 알림을 보내고 실패한 호출 수를 반환한다.
fn apply_hook_side_effects<H: HostCall>(host: &H, event: &str, surface_id: u32) -> usize {
    let mut failures = 0;
    for (event_key, value) in hook_side_effects(event) {
        if let Err(e) = host.call(event_key, value(surface_id)) {
            tracing::warn!("codex hook '{event}' side-effect {event_key} failed: {e}");
            failures += 1;
        }
    }
    failures
}

/// Codex 훅을 상태로 변환한다. interrupt는 idle로 바꿔 중단된 턴을 알린다.
/// post-tool-use는 도구 실행 후 active로 바꾸므로 승인 직후 needs_input을 해제하지는 못한다.
/// 화면 알림의 확인·삭제는 이 상태 변경과 별개다.
fn hook_event_to_state(event: &str, tr: &Translator) -> Result<&'static str, IpcMethodError> {
    match event {
        "stop" | "interrupt" => Ok("idle"),
        "session-end" => Ok("exited"),
        "permission-request" => Ok("needs_input"),
        "prompt-submit" | "session-start" | "post-tool-use" => Ok("active"),
        other => Err(IpcMethodError::invalid_params(&tr.t_replace(
            "codex.hook.unknown_event",
            "{event}",
            other,
        ))),
    }
}

/// 보낼 호출 하나 — IPC 메서드 이름과 surface id 로 본문을 만드는 함수.
type HookSideEffect = (&'static str, fn(u32) -> Value);

/// 상태 변경 외에 보낼 알림 호출을 만든다.
/// stop/interrupt는 완료 훅을, permission-request는 입력 대기 훅과 화면 알림을 보낸다.
fn hook_side_effects(event: &str) -> Vec<HookSideEffect> {
    match event {
        "stop" | "interrupt" => vec![(
            "surface.fire_hook",
            |sid| json!({ "surface_id": sid, "event": "codex-idle" }),
        )],
        "permission-request" => vec![
            (
                "surface.fire_hook",
                |sid| json!({ "surface_id": sid, "event": "needs-input" }),
            ),
            (
                "surface.completion",
                |sid| json!({ "surface_id": sid, "kind": "needs_input" }),
            ),
        ],
        _ => Vec::new(),
    }
}

#[cfg(test)]
use crate::install::*;

#[cfg(test)]
// 시험의 let _는 제품 코드에서 반환값을 버리는 목록에 포함하지 않는다.
#[allow(clippy::let_underscore_must_use)]
mod tests {
    use super::*;

    /// 번역 카탈로그를 사용해 누락과 형식 오류 문구를 구분한다.
    fn absent_msg(tr: &Translator, key: &str) -> String {
        tr.t_replace("codex.params.missing", "{key}", key)
    }

    fn malformed_msg(tr: &Translator, key: &str, raw: &str) -> String {
        t_args(
            tr,
            "codex.params.not_a_number",
            &[("{key}", key), ("{raw}", raw)],
        )
    }

    #[test]
    fn require_u32_separates_absent_from_malformed_and_refuses_to_truncate() {
        let tr = test_translator();
        let e = require_u32(&json!({}), "surface", &tr).unwrap_err();
        assert!(e.message.contains(&absent_msg(&tr, "surface")), "{e:?}");

        assert_eq!(
            require_u32(&json!({ "surface": 0 }), "surface", &tr).unwrap(),
            0
        );
        assert_eq!(
            require_u32(&json!({ "surface": u32::MAX }), "surface", &tr).unwrap(),
            u32::MAX
        );

        let e = require_u32(&json!({ "surface": "conductor" }), "surface", &tr).unwrap_err();
        let m = e.message.clone();
        assert!(
            m.contains(&malformed_msg(&tr, "surface", "\"conductor\"")),
            "{m}"
        );
        assert!(
            !m.contains(&absent_msg(&tr, "surface")),
            "값이 왔는데 없다고 답한다: {m}"
        );

        // 범위를 넘는 ID를 자르면 다른 대상을 가리키므로 거부해야 한다.
        for over in [
            u64::from(u32::MAX) + 1,
            u64::from(u32::MAX) + 2,
            5_000_000_000,
        ] {
            let e = require_u32(&json!({ "surface": over }), "surface", &tr).unwrap_err();
            assert!(
                e.message
                    .contains(&malformed_msg(&tr, "surface", &over.to_string())),
                "범위를 넘는 {over}을 거부해야 한다"
            );
        }

        assert!(require_u32(&json!({ "surface": -1 }), "surface", &tr).is_err());
    }

    /// 모든 언어에서 누락과 형식 오류를 구분해야 한다.
    #[test]
    fn the_two_branches_stay_distinguishable_in_every_locale() {
        for locale in tasty_i18n::BUILTIN_CODES {
            let tr = test_translator_for(locale);
            let absent = absent_msg(&tr, "surface");
            let malformed = malformed_msg(&tr, "surface", "5000000000");
            assert_ne!(
                absent, malformed,
                "{locale}: 누락과 형식 오류의 문구가 같다"
            );
            assert!(
                !absent.contains("{key}"),
                "{locale}: 자리표시자가 치환되지 않았다"
            );
            assert!(
                !malformed.contains("{key}") && !malformed.contains("{raw}"),
                "{locale}: 자리표시자가 치환되지 않았다 — {malformed}"
            );
        }
    }

    /// 모든 언어에서 잘못된 필드 이름을 오류에 포함해야 한다.
    #[test]
    fn a_malformed_target_surface_names_which_of_the_two_keys_was_wrong() {
        for locale in tasty_i18n::BUILTIN_CODES {
            let tr = test_translator_for(locale);
            let by_surface = optional_target_surface(&json!({ "surface": "x" }), &tr)
                .expect_err("문자열은 surface id 가 아니다")
                .message;
            let by_surface_id = optional_target_surface(&json!({ "surface_id": "x" }), &tr)
                .expect_err("문자열은 surface id 가 아니다")
                .message;
            assert!(
                by_surface_id.contains("surface_id"),
                "{locale}: 오류에 잘못된 surface_id 필드를 포함해야 한다: {by_surface_id}"
            );
            assert!(
                !by_surface.contains("surface_id"),
                "{locale}: 오류에 surface 대신 surface_id를 표시했다: {by_surface}"
            );
            assert_ne!(
                by_surface, by_surface_id,
                "{locale}: 오류 문구로 잘못된 필드를 구분할 수 있어야 한다"
            );
        }
    }

    /// JSON null은 값이 생략된 경우로 처리한다.
    #[test]
    fn a_null_slot_reads_as_absent_not_as_a_malformed_value() {
        let tr = test_translator();
        let e = require_u32(&json!({ "surface": Value::Null }), "surface", &tr).unwrap_err();
        assert!(e.message.contains(&absent_msg(&tr, "surface")), "{e:?}");
    }

    /// 플러그인 디렉터리 환경 없이 이 크레이트의 영어 카탈로그를 읽는다.
    fn test_translator() -> Translator {
        let lang_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lang");
        Translator::load(&lang_dir, "en")
    }

    fn test_translator_for(code: &str) -> Translator {
        let lang_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lang");
        Translator::load(&lang_dir, code)
    }

    /// 지정한 메서드 호출만 실패시키는 호스트 대역.
    struct FlakyHost {
        fail: Vec<&'static str>,
        /// 같은 메서드의 이벤트별 호출을 구분하도록 파라미터도 기록한다.
        seen: RefCell<Vec<(String, Value)>>,
    }

    impl FlakyHost {
        fn failing(fail: Vec<&'static str>) -> Self {
            Self {
                fail,
                seen: RefCell::new(Vec::new()),
            }
        }
    }

    impl HostCall for FlakyHost {
        fn call(
            &self,
            method: &str,
            _params: Value,
        ) -> Result<Value, tasty_plugin_sdk::PluginError> {
            self.seen.borrow_mut().push((method.to_string(), _params));
            if self.fail.contains(&method) {
                Err(tasty_plugin_sdk::PluginError::HostCall {
                    method: method.to_string(),
                    message: "internal error".to_string(),
                    code: Some(-32602),
                })
            } else {
                Ok(json!({}))
            }
        }
    }

    use crate::delivery::testing::Fixture;

    const THREAD: &str = "019f55e7-3dfa-7a00-8000-0123456789ab";

    /// 현재 세대의 훅을 보낸다.
    fn hook<H: HostCall>(fx: &Fixture, host: &H, params: Value) -> Result<Value, IpcMethodError> {
        fx.with(|d| handle_hook(host, &params, &fx.tr, d))
    }

    #[test]
    fn session_end_closes_execution_without_synthesizing_an_idle_turn() {
        let fx = Fixture::new();
        let generation = fx.open(99, &[]);
        fx.owned_thread(&generation, THREAD);
        let host = FlakyHost::failing(vec![]);
        hook(
            &fx,
            &host,
            json!({"surface":99,"event":"session-start","session":THREAD,"gen":generation}),
        )
        .unwrap();
        host.seen.borrow_mut().clear();
        hook(
            &fx,
            &host,
            json!({"surface":99,"event":"session-end","session":THREAD,"gen":generation}),
        )
        .unwrap();
        let calls = host.seen.borrow();
        assert_eq!(
            calls[0],
            (
                "surface.set_busy".to_string(),
                json!({ "surface_id": 99, "busy": false })
            )
        );
        assert_eq!(calls[1].0, "surface.meta.unset");
        assert_eq!(calls[1].1["key"], "codex-session-id");
        assert!(
            !calls
                .iter()
                .any(|(method, _)| method == "terminal.set_state" || method == "surface.fire_hook")
        );
        assert!(
            crate::session::registry::thread_session(fx.root(), THREAD)
                .unwrap()
                .is_none(),
            "끝난 thread는 더 이상 이 surface로 라우팅하지 않는다"
        );
    }

    /// 정리된 surface의 meta 지우기 거절을 흉내 낸다. 문구는 분류에 쓰이지 않는다. 거절은 실패 하나로 세고,
    /// 경로 색인과 세대의 thread는 그대로 정리한다.
    #[test]
    fn a_refused_session_end_unset_is_counted_and_the_thread_is_still_cleared() {
        let fx = Fixture::new();
        let generation = fx.open(99, &[]);
        fx.owned_thread(&generation, THREAD);
        hook(
            &fx,
            &FlakyHost::failing(vec![]),
            json!({"surface":99,"event":"session-start","session":THREAD,"gen":generation}),
        )
        .unwrap();
        let host = FlakyHost::failing(vec!["surface.meta.unset"]);
        let out = hook(
            &fx,
            &host,
            json!({"surface":99,"event":"session-end","session":THREAD,"gen":generation}),
        )
        .unwrap();
        assert_eq!(
            out["host_call_failures"],
            1,
            "시도한 호출: {:?}",
            host.seen.borrow()
        );
        let calls = host.seen.borrow();
        assert_eq!(
            calls[0],
            (
                "surface.set_busy".to_string(),
                json!({ "surface_id": 99, "busy": false })
            )
        );
        assert_eq!(calls[1].0, "surface.meta.unset");
        assert_eq!(calls[1].1["key"], "codex-session-id");
        assert!(
            !calls
                .iter()
                .any(|(method, _)| method == "terminal.set_state" || method == "surface.fire_hook")
        );
        assert!(
            crate::session::registry::thread_session(fx.root(), THREAD)
                .unwrap()
                .is_none(),
            "끝난 thread는 더 이상 이 surface로 라우팅하지 않는다"
        );
        let session = crate::session::registry::read_session(fx.root(), &generation)
            .unwrap()
            .expect("the generation record stays");
        assert_eq!(session.thread, None, "세대의 thread를 비운다");
    }

    /// session-start의 메타데이터 기록 두 건과 활동 순번 기록이 실패하면 응답에 3을 담아야 한다.
    #[test]
    fn a_hook_response_reports_the_best_effort_calls_that_failed() {
        let fx = Fixture::new();
        let generation = fx.open(999, &[]);
        fx.owned_thread(&generation, THREAD);
        let host = FlakyHost::failing(vec!["surface.meta.set"]);
        let out = hook(
            &fx,
            &host,
            json!({ "surface_id": 999, "event": "session-start", "session": THREAD, "gen": generation }),
        )
        .unwrap();

        assert_eq!(
            out["host_call_failures"],
            3,
            "시도한 호출: {:?}",
            host.seen.borrow()
        );
    }

    /// 모든 호출이 성공해도 실패 수 필드는 0으로 반환해야 한다.
    #[test]
    fn the_failure_count_is_present_even_when_nothing_failed() {
        let fx = Fixture::new();
        let generation = fx.open(1, &[]);
        fx.owned_thread(&generation, THREAD);
        let host = FlakyHost::failing(Vec::new());
        let out = hook(
            &fx,
            &host,
            json!({ "surface_id": 1, "event": "session-start", "session": THREAD, "gen": generation }),
        )
        .unwrap();

        assert_eq!(out["host_call_failures"], 0);
        assert!(
            out.get("host_call_failures").is_some(),
            "실패가 0 이어도 필드는 있어야 한다"
        );
    }

    #[test]
    fn session_start_saves_a_restore_command_that_reopens_the_thread_through_the_helper() {
        let fx = Fixture::new();
        let generation = fx.open(42, &["-a", "never", "-s", "read-only"]);
        fx.owned_thread(&generation, THREAD);
        let host = FlakyHost::failing(Vec::new());
        hook(
            &fx,
            &host,
            json!({"surface":42,"event":"session-start","session":THREAD,"gen":generation,"model":"gpt-test"}),
        )
        .unwrap();
        let calls = host.seen.borrow();
        let restore = calls
            .iter()
            .find(|(method, params)| {
                method == "surface.meta.set" && params["key"] == "restore.command"
            })
            .unwrap();
        assert_eq!(restore.1["surface_id"], 42);
        let command = restore.1["value"].as_str().unwrap();
        let program = crate::session::command::helper_program().unwrap();
        assert_eq!(
            command,
            format!(
                "{} session --resume '{THREAD}' -- '-a' 'never' '-s' 'read-only' '-m' 'gpt-test'",
                crate::session::command::sh_quote(&program)
            ),
            "정책과 모델을 보존하고 같은 helper를 거친다"
        );
        assert!(!command.contains('\r'));
        assert!(!command.contains("bypass-hook-trust"));
        let routed = crate::session::registry::thread_session(fx.root(), THREAD)
            .unwrap()
            .unwrap();
        assert_eq!(
            (routed.surface, routed.generation.as_str()),
            (42, generation.as_str())
        );
    }

    /// 세대가 없거나 지난 세대이거나 다른 thread의 훅은 상태를 바꾸지 않는다.
    #[test]
    fn hooks_outside_the_current_generation_and_thread_change_nothing() {
        let fx = Fixture::new();
        let old = fx.open(7, &[]);
        let current = fx.open(7, &[]);
        let host = FlakyHost::failing(Vec::new());
        let ignored = |params: Value| hook(&fx, &host, params).unwrap()["ignored"].clone();
        assert_eq!(
            ignored(json!({"surface":7,"event":"stop"})),
            "no_generation"
        );
        assert_eq!(
            ignored(json!({"surface":7,"event":"stop","gen":"../x"})),
            "no_generation"
        );
        assert_eq!(
            ignored(json!({"surface":7,"event":"stop","gen":old})),
            "stale_generation"
        );
        assert_eq!(
            ignored(json!({"surface":8,"event":"stop","gen":current})),
            "stale_generation"
        );
        assert!(host.seen.borrow().is_empty(), "{:?}", host.seen.borrow());

        fx.owned_thread(&current, THREAD);
        hook(
            &fx,
            &host,
            json!({"surface":7,"event":"session-start","session":THREAD,"gen":current}),
        )
        .unwrap();
        host.seen.borrow_mut().clear();
        let other = "019f55e7-3dfa-7a00-8000-0000000000ff";
        // 소유 서버로 확인하지 못한 다른 thread의 훅은 경로·상태를 바꾸지 않는다.
        assert_eq!(
            ignored(json!({"surface":7,"event":"stop","session":other,"gen":current})),
            "unverified_session"
        );
        assert_eq!(
            ignored(json!({"surface":7,"event":"session-end","session":other,"gen":current})),
            "other_thread"
        );
        assert!(host.seen.borrow().is_empty());
    }

    /// 세대 값을 물려받은 중첩 codex의 thread. 세대의 소유 서버에는 없다.
    const NESTED: &str = "019f55e7-3dfa-7a00-8000-0000000000dd";

    /// `thread`의 훅을 보낸다. `extra`의 필드를 더한다.
    fn send<H: HostCall>(
        fx: &Fixture,
        host: &H,
        surface: u32,
        generation: &str,
        event: &str,
        thread: &str,
        extra: Value,
    ) -> Value {
        let mut params = json!({"surface":surface,"event":event,"session":thread,"gen":generation});
        for (k, v) in extra.as_object().unwrap() {
            params[k] = v.clone();
        }
        hook(fx, host, params).unwrap()
    }

    fn session_now(
        fx: &Fixture,
        surface: u32,
        generation: &str,
    ) -> crate::session::registry::Session {
        crate::session::registry::current_session(fx.root(), surface, generation)
            .unwrap()
            .unwrap()
    }

    /// 회차 표지가 든 프롬프트. `note_prompt`가 기록하는 모양이다.
    fn turn_with_attempt() -> Value {
        json!({"turn_id":"t1","prompt":"[tasty-task-attempt:a1] go"})
    }

    fn meta_keys(host: &FlakyHost) -> Vec<String> {
        host.seen
            .borrow()
            .iter()
            .filter(|(method, _)| method == "surface.meta.set")
            .filter_map(|(_, params)| params["key"].as_str().map(str::to_owned))
            .collect()
    }

    /// 세대의 thread가 비었을 때, 소유 서버가 로드하지도 실행하지도 않는 thread(Codex 도구가 실행한
    /// 중첩 codex 등)의 SessionStart와 뒤 훅은 무시되고 등록부·메타데이터·상태·회차 표지를 바꾸지
    /// 않는다. 같은 입력이 확인된 thread에서 오면 묶이고 기록된다.
    #[test]
    fn an_empty_session_ignores_the_hooks_of_a_thread_its_owned_server_does_not_show() {
        let fx = Fixture::new();
        let generation = fx.open(11, &[]);
        fx.owned_thread(&generation, THREAD);
        fx.set_live(&[THREAD]);
        let host = FlakyHost::failing(Vec::new());
        let h = |event: &str, thread: &str, extra: Value| {
            send(&fx, &host, 11, &generation, event, thread, extra)
        };
        let start = json!({"model":"nested-model"});
        assert_eq!(
            h("session-start", NESTED, start.clone())["ignored"],
            "stale_session"
        );
        for event in [
            "prompt-submit",
            "post-tool-use",
            "permission-request",
            "stop",
        ] {
            assert_eq!(
                h(event, NESTED, turn_with_attempt())["ignored"],
                "stale_session",
                "{event}"
            );
        }
        assert!(host.seen.borrow().is_empty(), "{:?}", host.seen.borrow());
        let session = session_now(&fx, 11, &generation);
        assert_eq!(session.thread, None);
        assert_eq!(session.model, None);
        assert!(session.turn_attempts.is_empty());
        assert!(
            crate::session::registry::thread_session(fx.root(), NESTED)
                .unwrap()
                .is_none()
        );
        assert!(fx.rec.jobs.borrow().is_empty());

        // 대조: 소유 서버가 로드한 thread의 같은 훅은 묶이고 기록된다.
        let out = h("session-start", THREAD, start);
        assert!(out.get("ignored").is_none(), "{out}");
        let out = h("prompt-submit", THREAD, turn_with_attempt());
        assert!(out.get("ignored").is_none(), "{out}");
        let session = session_now(&fx, 11, &generation);
        assert_eq!(session.thread.as_deref(), Some(THREAD));
        assert_eq!(session.model.as_deref(), Some("nested-model"));
        assert_eq!(session.turn_attempts.len(), 1);
        let keys = meta_keys(&host);
        assert!(keys.iter().any(|k| k == "restore.command"), "{keys:?}");
        assert!(keys.iter().any(|k| k == ACTIVITY_SEQ_META_KEY), "{keys:?}");
    }

    /// 세대의 thread가 비었을 때 소유 서버로 확인하지 못하면(서버 조회 오류) 훅을 무시한다.
    /// 소유 서버가 모르는 thread를 `thread/read`가 오류로 답하는 경우도 같다.
    #[test]
    fn an_empty_session_ignores_hooks_it_cannot_verify() {
        let fx = Fixture::new();
        let generation = fx.open(12, &[]);
        fx.ready(&generation, "unix:///owned/s.sock");
        let host = FlakyHost::failing(Vec::new());
        let h = |event: &str, thread: &str, extra: Value| {
            send(&fx, &host, 12, &generation, event, thread, extra)
        };
        for event in ["session-start", "prompt-submit", "stop"] {
            assert_eq!(
                h(event, THREAD, turn_with_attempt())["ignored"],
                "unverified_session",
                "{event}"
            );
        }
        assert!(host.seen.borrow().is_empty(), "{:?}", host.seen.borrow());
        let session = session_now(&fx, 12, &generation);
        assert_eq!(session.thread, None);
        assert!(session.turn_attempts.is_empty());
    }

    /// helper 상태 파일이 없는 세대(helper가 시작하지 않았거나 상태를 쓰지 못함)는 소유 서버에
    /// 물을 수 없으므로, 로드되고 실행 중인 thread의 훅도 무시한다. thread ID가 없는 훅은 묶지
    /// 않고 그대로 처리한다.
    #[test]
    fn without_the_helper_state_an_empty_session_binds_no_thread() {
        let fx = Fixture::new();
        let generation = fx.open(13, &[]);
        fx.set_owned_loaded(&[THREAD]);
        fx.set_live(&[THREAD]);
        let host = FlakyHost::failing(Vec::new());
        let h = |event: &str, thread: &str, extra: Value| {
            send(&fx, &host, 13, &generation, event, thread, extra)
        };
        for event in [
            "session-start",
            "prompt-submit",
            "post-tool-use",
            "permission-request",
            "stop",
        ] {
            assert_eq!(
                h(event, THREAD, turn_with_attempt())["ignored"],
                "unverified_session",
                "{event}"
            );
        }
        assert!(host.seen.borrow().is_empty(), "{:?}", host.seen.borrow());
        let session = session_now(&fx, 13, &generation);
        assert_eq!(session.thread, None);
        assert!(session.turn_attempts.is_empty());

        let out = hook(
            &fx,
            &host,
            json!({"surface":13,"event":"stop","gen":generation}),
        )
        .unwrap();
        assert!(out.get("ignored").is_none(), "{out}");
        assert!(
            host.seen
                .borrow()
                .iter()
                .any(|(method, _)| method == "terminal.set_state")
        );
        assert_eq!(session_now(&fx, 13, &generation).thread, None);
    }

    /// 새 대화의 첫 SessionStart는 소유 서버가 그 thread를 로드했으면 실행 중 확인 없이 묶이고
    /// 복원 명령과 model을 남긴다.
    #[test]
    fn the_first_session_start_binds_a_thread_the_owned_server_loaded() {
        let fx = Fixture::new();
        let generation = fx.open(14, &[]);
        fx.owned_thread(&generation, THREAD);
        let host = FlakyHost::failing(Vec::new());
        let h = |event: &str, thread: &str, extra: Value| {
            send(&fx, &host, 14, &generation, event, thread, extra)
        };
        let out = h("session-start", THREAD, json!({"model":"gpt-test"}));
        assert!(out.get("ignored").is_none(), "{out}");
        let session = session_now(&fx, 14, &generation);
        assert_eq!(session.thread.as_deref(), Some(THREAD));
        assert_eq!(session.model.as_deref(), Some("gpt-test"));
        let keys = meta_keys(&host);
        assert!(keys.iter().any(|k| k == "codex-session-id"), "{keys:?}");
        assert!(keys.iter().any(|k| k == "restore.command"), "{keys:?}");
    }

    /// 재개한 세대는 열 때 thread가 정해지므로 같은 thread의 훅은 소유 서버에 묻지 않고
    /// 처리된다.
    #[test]
    fn a_resumed_session_handles_its_thread_without_asking_the_owned_server() {
        let fx = Fixture::new();
        let generation =
            crate::session::registry::open_session(fx.root(), 15, Some(THREAD), Vec::new())
                .unwrap()
                .generation;
        fx.ready(&generation, "unix:///owned/s.sock");
        let host = FlakyHost::failing(Vec::new());
        let h = |event: &str, thread: &str, extra: Value| {
            send(&fx, &host, 15, &generation, event, thread, extra)
        };
        let out = h("session-start", THREAD, json!({"model":"gpt-test"}));
        assert!(out.get("ignored").is_none(), "{out}");
        let out = h("prompt-submit", THREAD, turn_with_attempt());
        assert!(out.get("ignored").is_none(), "{out}");
        let session = session_now(&fx, 15, &generation);
        assert_eq!(session.thread.as_deref(), Some(THREAD));
        assert_eq!(session.model.as_deref(), Some("gpt-test"));
        assert_eq!(session.turn_attempts.len(), 1);
        let keys = meta_keys(&host);
        assert!(keys.iter().any(|k| k == "codex-session-id"), "{keys:?}");
        assert!(keys.iter().any(|k| k == "restore.command"), "{keys:?}");
    }

    /// 첫 SessionStart가 로드 확인에 실패해 무시돼도, 실행 중으로 확인되는 다음 prompt가 그
    /// thread를 묶고 복원 명령과 회차 표지를 남긴다.
    #[test]
    fn a_running_prompt_binds_the_thread_after_its_session_start_was_ignored() {
        let fx = Fixture::new();
        let generation = fx.open(16, &[]);
        fx.ready(&generation, "unix:///owned/s.sock");
        fx.set_owned_loaded(&[]);
        fx.set_live(&[THREAD]);
        let host = FlakyHost::failing(Vec::new());
        let h = |event: &str, thread: &str, extra: Value| {
            send(&fx, &host, 16, &generation, event, thread, extra)
        };
        assert_eq!(
            h("session-start", THREAD, json!({}))["ignored"],
            "stale_session"
        );
        let out = h("prompt-submit", THREAD, turn_with_attempt());
        assert!(out.get("ignored").is_none(), "{out}");
        let session = session_now(&fx, 16, &generation);
        assert_eq!(session.thread.as_deref(), Some(THREAD));
        assert_eq!(session.turn_attempts.len(), 1);
        assert!(meta_keys(&host).iter().any(|k| k == "restore.command"));
    }

    /// 첫 SessionStart와 prompt가 모두 확인되지 않고 Stop에서야 묶이면, 복원 명령은 남지만
    /// SessionStart의 model, 그 턴의 회차 표지, 두 훅의 활동 순번은 남지 않는다.
    #[test]
    fn a_stop_that_binds_late_does_not_recover_the_ignored_start_and_prompt() {
        let fx = Fixture::new();
        let generation = fx.open(17, &[]);
        fx.ready(&generation, "unix:///owned/s.sock");
        fx.set_owned_loaded(&[]);
        fx.set_live(&[]);
        let host = FlakyHost::failing(Vec::new());
        let h = |event: &str, thread: &str, extra: Value| {
            send(&fx, &host, 17, &generation, event, thread, extra)
        };
        let start = json!({"model":"gpt-test"});
        assert_eq!(
            h("session-start", THREAD, start)["ignored"],
            "stale_session"
        );
        assert_eq!(
            h("prompt-submit", THREAD, turn_with_attempt())["ignored"],
            "stale_session"
        );
        fx.set_live(&[THREAD]);
        let out = h("stop", THREAD, json!({"turn_id":"t1"}));
        assert!(out.get("ignored").is_none(), "{out}");
        let session = session_now(&fx, 17, &generation);
        assert_eq!(session.thread.as_deref(), Some(THREAD));
        assert_eq!(session.model, None);
        assert!(session.turn_attempts.is_empty());
        let keys = meta_keys(&host);
        assert!(keys.iter().any(|k| k == "restore.command"), "{keys:?}");
        assert!(!keys.iter().any(|k| k == ACTIVITY_SEQ_META_KEY), "{keys:?}");
    }

    /// 상태 갱신 실패는 집계가 아니라 Err로 반환한다.
    #[test]
    fn the_propagated_call_is_an_error_not_a_counted_failure() {
        let fx = Fixture::new();
        let generation = fx.open(999, &[]);
        let host = FlakyHost::failing(vec!["terminal.set_state"]);
        let err = hook(
            &fx,
            &host,
            json!({ "surface_id": 999, "event": "stop", "gen": generation }),
        );

        assert!(err.is_err(), "전파하는 호출의 실패는 Err 로 나간다");
        assert_eq!(
            busy_reports(&host),
            vec![json!({ "surface_id": 999, "busy": false })],
            "상태 갱신이 실패해도 턴 진행은 해제한다"
        );
    }

    /// 대상 형식 오류와 값 충돌을 누락 안내로 바꾸지 않아야 한다. 내장 언어를 모두 확인한다.
    #[test]
    fn a_hook_does_not_answer_malformed_or_conflicting_names_with_requires_surface() {
        for locale in tasty_i18n::BUILTIN_CODES {
            let tr = test_translator_for(locale);
            let host = FlakyHost::failing(Vec::new());
            let requires = tr.t("codex.hook.requires_surface");

            let fx = Fixture::new();
            let call = |params| {
                fx.with(|d| handle_hook(&host, &params, &tr, d))
                    .expect_err("대상 surface 를 못 정하면 Err 다")
                    .message
            };

            let by_surface = call(json!({ "surface": "x", "event": "stop" }));
            let by_surface_id = call(json!({ "surface_id": "x", "event": "stop" }));
            let conflict = call(json!({ "surface": 1, "surface_id": 2, "event": "stop" }));
            let absent = call(json!({ "event": "stop" }));

            for (label, msg) in [
                ("surface", &by_surface),
                ("surface_id", &by_surface_id),
                ("conflict", &conflict),
            ] {
                assert!(
                    !msg.contains(requires),
                    "{locale}/{label}: 잘못된 값을 누락으로 안내했다: {msg}"
                );
            }
            assert!(
                by_surface_id.contains("surface_id"),
                "{locale}: 오류에 잘못된 surface_id 필드를 포함해야 한다: {by_surface_id}"
            );
            assert!(
                !by_surface.contains("surface_id"),
                "{locale}: 오류에 surface 대신 surface_id를 표시했다: {by_surface}"
            );
            assert!(
                conflict.contains('1') && conflict.contains('2'),
                "{locale}: 충돌한 두 값을 오류에 포함해야 한다: {conflict}"
            );
            assert!(
                absent.contains(requires),
                "{locale}: 대상 누락에는 훅 전용 안내를 사용해야 한다: {absent}"
            );
        }
    }

    fn helper() -> String {
        crate::session::command::sh_quote(&crate::session::command::helper_program().unwrap())
    }

    #[test]
    fn make_codex_command_no_prompt() {
        assert_eq!(
            make_codex_command(42, None, "", None).unwrap().text,
            format!("{} session\r", helper())
        );
        assert_eq!(
            make_codex_command(42, Some(""), "", None).unwrap().text,
            format!("{} session\r", helper())
        );
    }

    /// 프롬프트는 시험이 쥔 폴더의 파일로 넘어가고, 명령은 그 파일의 경로를 싣는다.
    #[test]
    fn make_codex_command_passes_the_prompt_as_a_file() {
        let prompts = crate::prompt_files::test_dir::scoped();
        let cmd = make_codex_command(7, Some("hello"), "", None).unwrap();
        let path = cmd.prompt_file.as_ref().unwrap().path().to_owned();
        assert_eq!(
            cmd.text,
            format!("{} session --prompt-file '{}'\r", helper(), path.display())
        );
        assert_eq!(prompts.files(), vec![path]);
    }

    #[test]
    fn make_codex_command_prompt_file_preserves_content_verbatim() {
        // 셸에서 특별한 의미가 있는 문자도 파일 안에서는 그대로 보존해야 한다.
        let prompt = "fix [!NOTE] \"bug\" in path\\to\\file $(x) 'q'";
        let _prompts = crate::prompt_files::test_dir::scoped();
        // 명령 문자열 대신 생성된 파일 내용을 검사한다.
        let cmd = make_codex_command(7, Some(prompt), "", None).unwrap();
        let written = std::fs::read_to_string(cmd.prompt_file.as_ref().unwrap().path())
            .expect("prompt file should exist");
        assert_eq!(written, prompt);
    }

    /// 보내지 않고 놓인 명령의 프롬프트 파일은 남지 않는다. 명령을 만든 뒤 보내기 전에 실패한 요청이 이 길이다.
    #[test]
    fn a_command_that_is_never_sent_leaves_no_prompt_file() {
        let prompts = crate::prompt_files::test_dir::scoped();
        let cmd = make_codex_command(7, Some("hello"), "", None).unwrap();
        assert_eq!(prompts.files().len(), 1, "대조: 놓기 전에는 파일이 있다");
        drop(cmd);
        assert_eq!(prompts.files(), Vec::<std::path::PathBuf>::new());
    }

    /// `surface.send`를 정해 둔 결과로 끝내는 호스트.
    struct SendHost {
        fail: Option<fn() -> tasty_plugin_sdk::PluginError>,
        sent: std::cell::RefCell<Vec<Value>>,
    }

    impl HostCall for SendHost {
        fn call(
            &self,
            method: &str,
            params: Value,
        ) -> Result<Value, tasty_plugin_sdk::PluginError> {
            assert_eq!(method, "surface.send");
            self.sent.borrow_mut().push(params);
            match self.fail {
                Some(fail) => Err(fail()),
                None => Ok(json!({})),
            }
        }
    }

    /// 줄이 가지 않았다고 확정된 오류면 프롬프트 파일을 바로 지운다. 줄이 갔거나 갔는지 알 수 없으면 helper가
    /// 읽고 지울 몫으로 남긴다.
    #[test]
    fn send_command_removes_the_prompt_file_only_when_the_line_certainly_did_not_go() {
        use tasty_plugin_sdk::PluginError;
        type Fail = fn() -> PluginError;
        let cases: [(Option<Fail>, bool); 5] = [
            (None, true),
            (
                Some(|| PluginError::HostCall {
                    method: "surface.send".into(),
                    message: "no such surface".into(),
                    code: None,
                }),
                false,
            ),
            (Some(|| PluginError::LockPoisoned("host writer")), false),
            (Some(|| PluginError::HostClosed), true),
            (
                Some(|| PluginError::HostCallTimeout {
                    method: "surface.send".into(),
                    timeout: std::time::Duration::from_secs(1),
                }),
                true,
            ),
        ];
        for (i, (fail, kept)) in cases.into_iter().enumerate() {
            let prompts = crate::prompt_files::test_dir::scoped();
            let host = SendHost {
                fail,
                sent: Default::default(),
            };
            let cmd = make_codex_command(7, Some("hello"), "", None).unwrap();
            let text = cmd.text.clone();
            let out = send_command(&host, 7, cmd);
            assert_eq!(out.is_ok(), fail.is_none(), "case {i}: {out:?}");
            assert_eq!(
                *host.sent.borrow(),
                vec![json!({ "surface_id": 7, "text": text })],
                "case {i}"
            );
            assert_eq!(prompts.files().len(), usize::from(kept), "case {i}");
        }
    }

    /// 프롬프트 파일을 쓸 수 없으면 명령을 만들지 못한다. 호출자는 `?`로 끝나 줄을 보내지 않는다.
    #[test]
    fn make_codex_command_fails_when_the_prompt_file_cannot_be_written() {
        let base = tempfile::tempdir().unwrap();
        let _prompts = crate::prompt_files::test_dir::scoped_at(base.path().join("missing"));
        let error = make_codex_command(7, Some("hello"), "", None).unwrap_err();
        assert!(
            error.message.starts_with("codex prompt file: "),
            "{}",
            error.message
        );
        // 대조: 프롬프트가 없으면 같은 폴더 설정에서도 명령이 만들어진다.
        make_codex_command(7, None, "", None).unwrap();
    }

    #[test]
    fn make_codex_command_passes_policy_arguments_to_the_helper() {
        assert_eq!(
            make_codex_command(42, None, "-a never -s read-only", None)
                .unwrap()
                .text,
            format!("{} session -- '-a' 'never' '-s' 'read-only'\r", helper())
        );
        assert_eq!(
            make_codex_command(42, None, "--dangerously-bypass-approvals-and-sandbox", None)
                .unwrap()
                .text,
            format!(
                "{} session -- '--dangerously-bypass-approvals-and-sandbox'\r",
                helper()
            )
        );
        let cmd = make_codex_command(42, None, "-a never", None).unwrap().text;
        assert!(
            !cmd.contains("bypass-hook-trust"),
            "훅 검토를 우회하지 않는다: {cmd}"
        );
        assert!(
            !cmd.contains("TASTY_SURFACE_ID="),
            "surface는 터미널 환경에서 읽는다: {cmd}"
        );
    }

    /// 고른 값만 넘기고, 고르지 않은 정책은 Codex 자체 설정에 맡긴다.
    #[test]
    fn resolve_policy_args_passes_only_the_chosen_policies() {
        /// (저장값, 호출별 인자, 기대 결과)
        type Case<'a> = (&'a [(&'a str, &'a str)], Value, &'a str);
        let cases: &[Case] = &[
            (&[], json!({}), ""),
            (&[("default_approval_policy", "inherit")], json!({}), ""),
            (&[("default_approval_policy", "")], json!({}), ""),
            (
                &[("default_approval_policy", "never")],
                json!({}),
                "-a never",
            ),
            (
                &[
                    ("default_approval_policy", "on-request"),
                    ("default_sandbox_mode", "read-only"),
                ],
                json!({}),
                "-a on-request -s read-only",
            ),
            (
                &[("default_sandbox_mode", "workspace-write")],
                json!({}),
                "-s workspace-write",
            ),
            (&[], json!({ "approval": "never" }), "-a never"),
            (
                &[],
                json!({ "full_auto": true }),
                "--dangerously-bypass-approvals-and-sandbox",
            ),
        ];
        for (settings, params, want) in cases {
            let host = MockHost::new();
            for (key, value) in *settings {
                host.set_setting(key, value);
            }
            assert_eq!(
                resolve_policy_args(&host, params, &test_translator()).unwrap(),
                *want,
                "{settings:?} {params}"
            );
        }
    }

    /// 저장값 `stored`와 조회 실패 키 `failing`을 둔 host로 정책을 정한다. 오류면 메시지 전체.
    fn policy_with(
        stored: &[(&str, Value)],
        failing: Option<&str>,
        params: Value,
    ) -> Result<String, String> {
        let host = MockHost::new();
        for (key, value) in stored {
            host.set_setting_value(key, value.clone());
        }
        if let Some(key) = failing {
            host.fail_setting(key);
        }
        resolve_policy_args(&host, &params, &test_translator()).map_err(|e| e.message)
    }

    /// 호출별 인자는 codex-cli가 받는 값과 맞는 타입만 받는다.
    #[test]
    fn per_call_policies_take_only_values_and_types_codex_cli_accepts() {
        let cases: &[(Value, Result<&str, &str>)] = &[
            (
                json!({ "approval": "untrusted" }),
                Err("invalid params: invalid 'approval' value 'untrusted' \
                     (expected one of: on-request, never)"),
            ),
            (
                json!({ "sandbox": "yolo" }),
                Err("invalid params: invalid 'sandbox' value 'yolo' \
                     (expected one of: read-only, workspace-write, danger-full-access)"),
            ),
            (
                json!({ "approval": true }),
                Err("invalid params: invalid 'approval' value true (expected a string)"),
            ),
            (
                json!({ "sandbox": 1 }),
                Err("invalid params: invalid 'sandbox' value 1 (expected a string)"),
            ),
            (
                json!({ "full_auto": "true" }),
                Err("invalid params: invalid 'full_auto' value \"true\" (expected true or false)"),
            ),
            (
                json!({ "approval": "" }),
                Err("invalid params: invalid 'approval' value '' \
                     (expected one of: on-request, never)"),
            ),
            (json!({ "full_auto": false }), Ok("")),
            (json!({ "full_auto": null }), Ok("")),
        ];
        for (params, want) in cases {
            assert_eq!(
                policy_with(&[], None, params.clone()),
                want.map(String::from).map_err(String::from),
                "{params}"
            );
        }
    }

    /// 저장값은 정규화한 뒤 검사하고, 무효값과 조회 실패는 그 키를 읽어야 할 때만 오류다.
    #[test]
    fn stored_policies_are_normalized_and_bad_ones_stop_the_call() {
        const APPROVAL: &str = "default_approval_policy";
        const SANDBOX: &str = "default_sandbox_mode";
        let bad_approval = "invalid params: default_approval_policy is set to 'untrusted', \
            which codex-cli does not accept (expected one of: on-request, never, inherit). \
            Change the setting or pass --approval.";
        let bad_sandbox = "invalid params: default_sandbox_mode is set to 'bogus', \
            which codex-cli does not accept \
            (expected one of: read-only, workspace-write, danger-full-access, inherit). \
            Change the setting or pass --sandbox.";
        let untrusted = || (APPROVAL, json!("untrusted"));
        let bogus = || (SANDBOX, json!("bogus"));

        for value in [json!(""), json!("inherit"), Value::Null] {
            assert_eq!(
                policy_with(&[(APPROVAL, value.clone())], None, json!({})),
                Ok(String::new()),
                "{value}"
            );
        }
        assert_eq!(
            policy_with(&[(APPROVAL, json!(true))], None, json!({})),
            Err("invalid params: default_approval_policy is set to true, \
                 which codex-cli does not accept (expected one of: on-request, never, inherit). \
                 Change the setting or pass --approval."
                .to_string())
        );
        assert_eq!(
            policy_with(&[], Some(APPROVAL), json!({})),
            Err("default_approval_policy could not be read: host call \
                 'settings.get_plugin_setting' failed: settings store unavailable. \
                 Check the setting or pass --approval."
                .to_string())
        );
        assert_eq!(
            policy_with(&[], Some(APPROVAL), json!({ "approval": "never" })),
            Ok("-a never".to_string())
        );

        assert_eq!(
            policy_with(&[untrusted()], None, json!({})),
            Err(bad_approval.to_string())
        );
        assert_eq!(
            policy_with(&[bogus()], None, json!({})),
            Err(bad_sandbox.to_string())
        );
        assert_eq!(
            policy_with(&[untrusted()], None, json!({ "approval": "never" })),
            Ok("-a never".to_string())
        );
        assert_eq!(
            policy_with(&[untrusted()], None, json!({ "full_auto": true })),
            Ok("--dangerously-bypass-approvals-and-sandbox".to_string())
        );

        assert_eq!(
            policy_with(&[bogus()], None, json!({ "approval": "never" })),
            Err(bad_sandbox.to_string())
        );
        assert_eq!(
            policy_with(&[untrusted()], None, json!({ "sandbox": "read-only" })),
            Err(bad_approval.to_string())
        );
        assert_eq!(
            policy_with(&[untrusted(), bogus()], None, json!({})),
            Err(bad_approval.to_string())
        );
    }

    /// 토글 조회 실패 오류는 대신 줄 수 있는 플래그를 각 언어 문장으로 적는다.
    #[test]
    fn an_unreadable_toggle_names_the_flags_in_each_language() {
        let cases = [
            (
                "en",
                "Check the setting or pass --approval, --sandbox or --full-auto.",
            ),
            (
                "ko",
                "설정을 확인하거나 --approval·--sandbox·--full-auto 중 하나를 지정하세요.",
            ),
            (
                "ja",
                "設定を確認するか、--approval・--sandbox・--full-auto のいずれかを指定してください。",
            ),
            (
                "zh-Hans",
                "请检查设置或指定 --approval、--sandbox 或 --full-auto。",
            ),
        ];
        for (lang, tail) in cases {
            let host = MockHost::new();
            host.fail_setting("auto_bypass");
            let message = resolve_policy_args(&host, &json!({}), &test_translator_for(lang))
                .unwrap_err()
                .message;
            assert!(message.contains("auto_bypass"), "{lang}: {message}");
            assert!(message.ends_with(tail), "{lang}: {message}");
            if lang != "en" {
                assert!(!message.contains(" or "), "{lang}: {message}");
            }
        }
    }

    /// bypass 토글은 호출별 정책이 없고 승인·샌드박스 설정이 비었을 때만 플래그를 붙인다.
    #[test]
    fn the_bypass_toggle_applies_only_without_other_policies() {
        const APPROVAL: &str = "default_approval_policy";
        const TOGGLE: &str = "auto_bypass";
        let bypass = Ok("--dangerously-bypass-approvals-and-sandbox".to_string());
        let on = || (TOGGLE, json!(true));
        let conflict = "invalid params: auto_bypass is on, \
            but default_approval_policy is also set. \
            The bypass already turns off approval prompts and the sandbox. \
            Set those to inherit, turn auto_bypass off, \
            or pass --approval, --sandbox or --full-auto.";

        assert_eq!(policy_with(&[on()], None, json!({})), bypass);
        assert_eq!(
            policy_with(&[on(), (APPROVAL, json!("never"))], None, json!({})),
            Err(conflict.to_string())
        );
        for value in [json!("inherit"), json!("")] {
            assert_eq!(
                policy_with(&[on(), (APPROVAL, value.clone())], None, json!({})),
                bypass,
                "{value}"
            );
        }
        assert_eq!(
            policy_with(&[on(), (APPROVAL, json!("untrusted"))], None, json!({})),
            Err(
                "invalid params: default_approval_policy is set to 'untrusted', \
                 which codex-cli does not accept (expected one of: on-request, never, inherit). \
                 Change the setting or pass --approval."
                    .to_string()
            )
        );
        assert_eq!(
            policy_with(
                &[on(), (APPROVAL, json!("never"))],
                None,
                json!({ "full_auto": true })
            ),
            bypass
        );
        assert_eq!(
            policy_with(&[on()], None, json!({ "approval": "on-request" })),
            Ok("-a on-request".to_string())
        );
        assert_eq!(
            policy_with(&[(TOGGLE, json!("true"))], None, json!({})),
            Err(
                "invalid params: auto_bypass is set to 'true', which is not true or false. \
                 Change the setting."
                    .to_string()
            )
        );
        assert_eq!(
            policy_with(&[on()], None, json!({ "approval": true })),
            Err("invalid params: invalid 'approval' value true (expected a string)".to_string())
        );
        for full_auto in [json!(false), Value::Null] {
            assert_eq!(
                policy_with(&[on()], None, json!({ "full_auto": full_auto })),
                bypass,
                "{full_auto}"
            );
        }

        let off = || (TOGGLE, json!(false));
        assert_eq!(policy_with(&[off()], None, json!({})), Ok(String::new()));
        assert_eq!(
            policy_with(&[off(), (APPROVAL, json!("never"))], None, json!({})),
            Ok("-a never".to_string())
        );
    }

    #[test]
    fn resolve_policy_args_uses_explicit_approval_and_sandbox() {
        let host = MockHost::new();
        let params = json!({ "approval": "never", "sandbox": "read-only" });
        assert_eq!(
            resolve_policy_args(&host, &params, &test_translator()).unwrap(),
            "-a never -s read-only"
        );
    }

    #[test]
    fn resolve_policy_args_rejects_invalid_approval_value() {
        let host = MockHost::new();
        let err = resolve_policy_args(&host, &json!({ "approval": "yolo" }), &test_translator())
            .unwrap_err();
        assert!(format!("{err:?}").contains("invalid 'approval'"));
    }

    #[test]
    fn resolve_policy_args_rejects_invalid_sandbox_value() {
        let host = MockHost::new();
        let err = resolve_policy_args(&host, &json!({ "sandbox": "yolo" }), &test_translator())
            .unwrap_err();
        assert!(format!("{err:?}").contains("invalid 'sandbox'"));
    }

    #[test]
    fn resolve_policy_args_full_auto_bypasses_both() {
        let host = MockHost::new();
        let params = json!({ "full_auto": true });
        assert_eq!(
            resolve_policy_args(&host, &params, &test_translator()).unwrap(),
            "--dangerously-bypass-approvals-and-sandbox"
        );
    }

    #[test]
    fn resolve_policy_args_full_auto_rejects_combination_with_approval() {
        let host = MockHost::new();
        let params = json!({ "full_auto": true, "approval": "never" });
        let err = resolve_policy_args(&host, &params, &test_translator()).unwrap_err();
        assert!(format!("{err:?}").contains("full_auto"));
    }

    #[test]
    fn resolve_policy_args_falls_back_to_global_defaults() {
        let host = MockHost::new();
        host.set_setting("default_approval_policy", "never");
        host.set_setting("default_sandbox_mode", "workspace-write");
        assert_eq!(
            resolve_policy_args(&host, &json!({}), &test_translator()).unwrap(),
            "-a never -s workspace-write"
        );
    }

    #[test]
    fn resolve_policy_args_per_call_override_wins_over_global_default() {
        let host = MockHost::new();
        host.set_setting("default_approval_policy", "never");
        let params = json!({ "approval": "on-request" });
        assert_eq!(
            resolve_policy_args(&host, &params, &test_translator()).unwrap(),
            "-a on-request"
        );
    }

    /// 승인 대기는 상태 변경 외에 입력 대기 훅과 화면 알림도 보내야 한다.
    #[test]
    fn a_permission_request_raises_state_notification_and_attention_together() {
        let fx = Fixture::new();
        let generation = fx.open(42, &[]);
        let host = FlakyHost::failing(Vec::new());
        let out = hook(
            &fx,
            &host,
            json!({ "surface_id": 42, "event": "permission-request", "gen": generation }),
        )
        .unwrap();
        assert_eq!(out["host_call_failures"], 0);

        let seen = host.seen.borrow();
        assert!(
            seen.contains(&(
                "terminal.set_state".to_string(),
                json!({ "surface": 42, "state": "needs_input" })
            )),
            "{seen:?}"
        );
        assert!(
            seen.contains(&(
                "surface.fire_hook".to_string(),
                json!({ "surface_id": 42, "event": "needs-input" })
            )),
            "{seen:?}"
        );
        assert!(
            seen.contains(&(
                "surface.completion".to_string(),
                json!({ "surface_id": 42, "kind": "needs_input" })
            )),
            "{seen:?}"
        );
    }

    /// interrupt는 idle 상태와 완료 훅을 전달해야 한다.
    #[test]
    fn an_interrupt_goes_idle_and_fires_the_completion_hook() {
        let fx = Fixture::new();
        let generation = fx.open(42, &[]);
        let host = FlakyHost::failing(Vec::new());
        hook(
            &fx,
            &host,
            json!({ "surface_id": 42, "event": "interrupt", "gen": generation }),
        )
        .unwrap();

        let seen = host.seen.borrow();
        assert!(
            seen.contains(&(
                "terminal.set_state".to_string(),
                json!({ "surface": 42, "state": "idle" })
            )),
            "{seen:?}"
        );
        assert!(
            seen.contains(&(
                "surface.fire_hook".to_string(),
                json!({ "surface_id": 42, "event": "codex-idle" })
            )),
            "{seen:?}"
        );
    }

    fn busy_reports(host: &FlakyHost) -> Vec<Value> {
        host.seen
            .borrow()
            .iter()
            .filter(|(method, _)| method == "surface.set_busy")
            .map(|(_, params)| params.clone())
            .collect()
    }

    /// 턴을 시작하거나 이어 가는 훅은 진행 중으로, 끝내는 훅은 해제로 같은 surface에 한 번 보고한다.
    /// 승인 대기는 앞선 보고를 그대로 둔다. 보고가 거절돼도 훅은 성공하고 실패로 세지 않는다.
    #[test]
    fn a_turn_reports_busy_until_it_stops_or_is_interrupted() {
        for refused in [false, true] {
            for (event, expected) in [
                ("session-start", Some(true)),
                ("prompt-submit", Some(true)),
                ("post-tool-use", Some(true)),
                ("permission-request", None),
                ("stop", Some(false)),
                ("interrupt", Some(false)),
            ] {
                let fx = Fixture::new();
                let generation = fx.open(42, &[]);
                let host = FlakyHost::failing(if refused {
                    vec!["surface.set_busy"]
                } else {
                    Vec::new()
                });
                let out = hook(
                    &fx,
                    &host,
                    json!({ "surface_id": 42, "event": event, "gen": generation }),
                )
                .unwrap();
                assert_eq!(out["host_call_failures"], 0, "{event} {refused}");
                let expected: Vec<Value> = expected
                    .map(|busy| json!({ "surface_id": 42, "busy": busy }))
                    .into_iter()
                    .collect();
                assert_eq!(busy_reports(&host), expected, "{event} {refused}");
            }
        }
    }

    /// 도구 실행 후에는 활동 순번을 올리고 active로만 바꾼다. 알림은 추가하지 않는다.
    #[test]
    fn a_post_tool_use_only_returns_to_active() {
        let fx = Fixture::new();
        let generation = fx.open(42, &[]);
        let host = FlakyHost::failing(Vec::new());
        hook(
            &fx,
            &host,
            json!({ "surface_id": 42, "event": "post-tool-use", "gen": generation }),
        )
        .unwrap();

        let seen = host.seen.borrow();
        assert_eq!(
            *seen,
            vec![
                (
                    "surface.meta.get".to_string(),
                    json!({ "surface_id": 42, "key": ACTIVITY_SEQ_META_KEY })
                ),
                (
                    "surface.meta.set".to_string(),
                    json!({ "surface_id": 42, "key": ACTIVITY_SEQ_META_KEY, "value": "1" })
                ),
                (
                    "surface.set_busy".to_string(),
                    json!({ "surface_id": 42, "busy": true })
                ),
                (
                    "terminal.set_state".to_string(),
                    json!({ "surface": 42, "state": "active" })
                )
            ],
            "{seen:?}"
        );
    }

    #[test]
    fn hook_event_to_state_maps_known_events() {
        assert_eq!(
            hook_event_to_state("stop", &test_translator()).unwrap(),
            "idle"
        );
        assert_eq!(
            hook_event_to_state("prompt-submit", &test_translator()).unwrap(),
            "active"
        );
        assert_eq!(
            hook_event_to_state("session-start", &test_translator()).unwrap(),
            "active"
        );
        assert_eq!(
            hook_event_to_state("permission-request", &test_translator()).unwrap(),
            "needs_input"
        );
        assert_eq!(
            hook_event_to_state("post-tool-use", &test_translator()).unwrap(),
            "active"
        );
        assert_eq!(
            hook_event_to_state("interrupt", &test_translator()).unwrap(),
            "idle"
        );
    }

    /// 설치한 모든 이벤트를 상태 변환에서 처리해야 한다.
    #[test]
    fn every_installed_event_has_a_state_mapping() {
        for (camel, kebab, _) in HOOK_EVENTS {
            assert!(
                hook_event_to_state(kebab, &test_translator()).is_ok(),
                "설치한 {camel} 이벤트의 {kebab} 처리가 없다"
            );
        }
    }

    #[test]
    fn hook_event_to_state_rejects_unsupported() {
        // 설치하지 않는 notification은 오류로 거부한다.
        let err = hook_event_to_state("notification", &test_translator()).unwrap_err();
        assert!(format!("{err:?}").contains("unknown hook event"));
    }

    #[test]
    fn build_spawn_warning_none_below_threshold() {
        assert_eq!(
            build_spawn_warning(&test_translator(), 3, &[], &[], 6.0),
            None
        );
    }

    #[test]
    fn build_spawn_warning_above_threshold_lists_idle_and_mentions_respawn() {
        let w = build_spawn_warning(&test_translator(), 7, &[2, 5], &[], 6.0).unwrap();
        assert!(w.contains("respawn"));
        assert!(w.contains('2') && w.contains('5'));
    }

    #[test]
    fn build_spawn_warning_above_threshold_no_idle_has_no_respawn_word() {
        let w = build_spawn_warning(&test_translator(), 7, &[], &[], 6.0).unwrap();
        assert!(!w.contains("respawn"));
    }

    #[test]
    fn build_spawn_warning_respects_custom_threshold() {
        // threshold=6 이면 안 뜨는 3개가, threshold=3 이면 뜬다(설정 override 시나리오).
        let tr = test_translator();
        assert_eq!(build_spawn_warning(&tr, 3, &[], &[], 6.0), None);
        assert!(build_spawn_warning(&tr, 4, &[], &[], 3.0).is_some());
    }

    /// stale 자식도 재시작 후보로 안내해야 한다.
    #[test]
    fn build_spawn_warning_lists_stale_children_as_respawn_candidates() {
        let w = build_spawn_warning(&test_translator(), 7, &[], &[3], 6.0).unwrap();
        assert!(w.contains("respawn"), "{w}");
        assert!(w.contains('3'), "{w}");
    }

    /// stale은 완료 보고가 없으므로 idle과 다른 문구를 사용한다.
    #[test]
    fn build_spawn_warning_separates_stale_wording_from_idle() {
        let tr = test_translator();
        let idle_only = build_spawn_warning(&tr, 7, &[2], &[], 6.0).unwrap();
        let stale_only = build_spawn_warning(&tr, 7, &[], &[3], 6.0).unwrap();
        assert!(idle_only.contains("have already finished their work"));
        assert!(
            !stale_only.contains("have already finished their work"),
            "{stale_only}"
        );
        assert!(
            stale_only.contains("never reported completion"),
            "{stale_only}"
        );

        let both = build_spawn_warning(&tr, 7, &[2], &[3], 6.0).unwrap();
        assert!(both.contains("have already finished their work"), "{both}");
        assert!(both.contains("never reported completion"), "{both}");
    }

    /// 실제 출력이 번역 카탈로그를 사용한 결과와 같아야 한다.
    #[test]
    fn build_spawn_warning_matches_lang_catalog_after_substitution() {
        let tr = test_translator();
        let expected = tr
            .t("codex.spawn_warning.total")
            .replace("{total}", "7")
            .replace("{threshold}", "6")
            + &tr
                .t("codex.spawn_warning.idle")
                .replace("{indices}", "2, 5")
            + &tr.t("codex.spawn_warning.stale").replace("{indices}", "3");
        assert_eq!(
            build_spawn_warning(&tr, 7, &[2, 5], &[3], 6.0).unwrap(),
            expected
        );
    }

    /// 언어를 바꿔도 자식 수와 인덱스는 그대로 표시해야 한다.
    #[test]
    fn build_spawn_warning_follows_active_locale() {
        let lang_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lang");
        let messages: Vec<(&str, String)> = tasty_i18n::BUILTIN_CODES
            .iter()
            .map(|code| {
                let tr = Translator::load(&lang_dir, code);
                (*code, build_spawn_warning(&tr, 7, &[2], &[3], 6.0).unwrap())
            })
            .collect();
        let distinct: std::collections::BTreeSet<&String> =
            messages.iter().map(|(_, msg)| msg).collect();
        assert_eq!(distinct.len(), messages.len(), "{messages:?}");
        // 어느 로케일이든 치환 자체는 성공해야 한다(플레이스홀더가 남지 않는다).
        for (locale, msg) in &messages {
            assert!(!msg.contains("{total}"), "{locale}: {msg}");
            assert!(!msg.contains("{threshold}"), "{locale}: {msg}");
            assert!(!msg.contains("{indices}"), "{locale}: {msg}");
            assert!(
                msg.contains('7') && msg.contains('2') && msg.contains('3'),
                "{locale}: {msg}"
            );
        }
    }

    // 카탈로그 키·자리표시자·호출 정합은 tests/i18n_key_parity.rs에서 검사한다.

    fn parse_toml(text: &str) -> toml::Value {
        toml::from_str(text).expect("valid toml")
    }

    #[test]
    fn merge_install_adds_three_events() {
        let result = merge_install(toml::Value::Table(toml::map::Map::new()));
        let hooks = result
            .as_table()
            .and_then(|t| t.get("hooks"))
            .and_then(|v| v.as_table())
            .unwrap();
        for (event_key, _, _) in HOOK_EVENTS {
            assert!(hooks.contains_key(*event_key), "missing {event_key}");
            // 각 event 는 marker 가진 MatcherGroup 한 개.
            let arr = hooks.get(*event_key).unwrap().as_array().unwrap();
            assert_eq!(arr.len(), 1);
            assert!(matcher_group_has_marker(&arr[0], HOOK_MARKER));
        }
    }

    /// 세대·surface 값이 없으면 실행하지 않고, 명령 실패는 Codex 턴을 막지 않아야 한다.
    /// 실패 기록은 Tasty CLI가 담당하므로 안쪽 || true를 유지한다.
    #[cfg(not(windows))]
    #[test]
    fn posix_hook_command_separates_guard_from_failure_handling() {
        for (_, kebab, _) in HOOK_EVENTS {
            let cmd = hook_command(kebab);
            assert!(
                cmd.starts_with(
                    "if [ -n \"$TASTY_CODEX_GEN\" ] && [ -n \"$TASTY_SURFACE_ID\" ]; then "
                ),
                "가드가 if 블록이 아니다: {cmd}"
            );
            assert!(cmd.ends_with("; fi"), "블록이 닫히지 않았다: {cmd}");
            assert!(
                cmd.contains(" > /dev/null || true; printf"),
                "CLI 실패가 Codex 응답을 막으면 안 된다: {cmd}"
            );
            assert!(
                cmd.contains("--gen \"$TASTY_CODEX_GEN\""),
                "세대를 넘기지 않는다: {cmd}"
            );
            // 기존 훅을 찾아 교체할 표식이 필요하다.
            assert!(cmd.contains(HOOK_MARKER), "marker 를 잃었다: {cmd}");
        }
    }

    /// 옛 명령을 다시 설치하면 항목을 늘리지 않고 새 명령으로 교체해야 한다.
    #[cfg(not(windows))]
    #[test]
    fn merge_install_replaces_legacy_command_without_growing() {
        let initial = parse_toml(
            r#"
[[hooks.Stop]]
[[hooks.Stop.hooks]]
type = "command"
command = "[ -n \"$TASTY_SURFACE_ID\" ] && tasty codex hook stop --surface $TASTY_SURFACE_ID || true"
"#,
        );
        let result = merge_install(initial);
        let arr = result
            .get("hooks")
            .and_then(|v| v.get("Stop"))
            .and_then(|v| v.as_array())
            .unwrap();
        assert_eq!(arr.len(), 1, "중복 entry 가 생기면 hook 이 두 번 발화한다");
        let cmd = arr[0]
            .get("hooks")
            .and_then(|v| v.as_array())
            .and_then(|a| a[0].get("command"))
            .and_then(|c| c.as_str())
            .unwrap();
        assert_eq!(cmd, hook_command("stop"));
    }

    /// 실제 셸에서 세대나 surface 값이 없을 때 출력 없이 성공하는지 확인한다.
    /// 세대 값이 없는 경우는 사용자가 Tasty 터미널에서 직접 실행한 codex다.
    #[cfg(unix)]
    #[test]
    fn posix_guard_exits_silently_without_generation_or_surface() {
        for (surface, generation) in [
            (None, None),
            (Some("42"), None),
            (None, Some("0123456789abcdef")),
        ] {
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.arg("-c")
                .arg(hook_command("stop"))
                .env_remove("TASTY_SURFACE_ID")
                .env_remove("TASTY_CODEX_GEN")
                .env("PATH", "/nonexistent");
            if let Some(v) = surface {
                cmd.env("TASTY_SURFACE_ID", v);
            }
            if let Some(v) = generation {
                cmd.env("TASTY_CODEX_GEN", v);
            }
            let out = cmd.output().expect("/bin/sh");
            assert!(out.status.success());
            assert!(out.stdout.is_empty(), "{surface:?}/{generation:?}");
            assert!(
                out.stderr.is_empty(),
                "stderr가 비어 있어야 한다: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    /// Codex receives a no-decision response, while the CLI still receives the
    /// event, surface and stdin payload and can report diagnostics on stderr.
    #[cfg(unix)]
    #[test]
    fn posix_hook_output_is_codex_json_even_when_delivery_fails() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        for (_, event, _) in HOOK_EVENTS {
            for exit_code in [0, 1] {
                let script = format!(
                    r#"tasty() {{
    [ "$*" = "codex hook {event} --surface 42 --gen 0123456789abcdef" ] || exit 91
    [ "$TASTY_HOME" = "/parent home" ] || exit 93
    IFS= read -r payload
    [ "$payload" = '{{"session_id":"test-session"}}' ] || exit 92
    printf '{{"host_call_failures":2}}\n'
    printf 'delivery diagnostic\n' >&2
    return {exit_code}
}}
{}"#,
                    hook_command(event)
                );
                let mut child = Command::new("/bin/sh")
                    .args(["-c", &script])
                    .env("TASTY_SURFACE_ID", "42")
                    .env("TASTY_CODEX_GEN", "0123456789abcdef")
                    .env("TASTY_PARENT_HOME", "/parent home")
                    .env("TASTY_HOME", "/other instance")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("/bin/sh");
                // 셸이 입력을 읽기 전에 실패로 끝나면 쓰기가 파이프 끊김으로 끝난다. 그때는 아래
                // 종료 상태 검사가 실패 이유를 보여 준다.
                let written = child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(b"{\"session_id\":\"test-session\"}\n");
                if let Err(e) = written {
                    assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe, "{e}");
                }
                let out = child.wait_with_output().unwrap();
                assert!(out.status.success(), "{event}, exit={exit_code}: {out:?}");
                assert_eq!(out.stdout, b"{}\n", "{event}, exit={exit_code}");
                assert_eq!(out.stderr, b"delivery diagnostic\n");
            }
        }
    }

    #[test]
    fn merge_install_preserves_other_keys_and_other_hook_events() {
        let initial = parse_toml(
            r#"
model = "gpt-5.5"

[projects."/path"]
trust_level = "trusted"

[[hooks.PreToolUse]]
[[hooks.PreToolUse.hooks]]
type = "command"
command = "user's own hook"
"#,
        );
        let result = merge_install(initial);
        let table = result.as_table().unwrap();
        assert_eq!(table.get("model").and_then(|v| v.as_str()), Some("gpt-5.5"));
        assert!(table.get("projects").is_some());
        let hooks = table.get("hooks").and_then(|v| v.as_table()).unwrap();
        // 사용자의 PreToolUse 는 그대로.
        let pre = hooks.get("PreToolUse").unwrap().as_array().unwrap();
        assert_eq!(pre.len(), 1);
        assert!(!matcher_group_has_marker(&pre[0], HOOK_MARKER));
        // Tasty 훅이 추가됐는지 확인한다.
        for (key, _, _) in HOOK_EVENTS {
            let arr = hooks.get(*key).unwrap().as_array().unwrap();
            assert_eq!(arr.len(), 1);
            assert!(matcher_group_has_marker(&arr[0], HOOK_MARKER));
        }
    }

    #[test]
    fn merge_install_is_idempotent() {
        let empty = toml::Value::Table(toml::map::Map::new());
        let once = merge_install(empty);
        let twice = merge_install(once.clone());
        assert_eq!(
            toml::to_string(&once).unwrap(),
            toml::to_string(&twice).unwrap()
        );
    }

    #[test]
    fn merge_install_keeps_coexisting_non_tasty_stop_hook() {
        let initial = parse_toml(
            r#"
[[hooks.Stop]]
[[hooks.Stop.hooks]]
type = "command"
command = "user wrote this Stop hook themselves"
"#,
        );
        let result = merge_install(initial);
        let stop = result
            .as_table()
            .and_then(|t| t.get("hooks"))
            .and_then(|v| v.as_table())
            .and_then(|t| t.get("Stop"))
            .and_then(|v| v.as_array())
            .unwrap();
        // 사용자 hook + tasty hook = 2 entries.
        assert_eq!(stop.len(), 2);
        assert_eq!(
            stop.iter()
                .filter(|i| matcher_group_has_marker(i, HOOK_MARKER))
                .count(),
            1
        );
    }

    #[test]
    fn remove_install_removes_only_tasty_marker_entries() {
        let initial = parse_toml(
            r#"
[[hooks.Stop]]
[[hooks.Stop.hooks]]
type = "command"
command = "keep me — not tasty"

[[hooks.Stop]]
[[hooks.Stop.hooks]]
type = "command"
command = "tasty codex hook stop --surface $TASTY_SURFACE_ID"
"#,
        );
        let result = remove_install(initial);
        let stop = result
            .as_table()
            .and_then(|t| t.get("hooks"))
            .and_then(|v| v.as_table())
            .and_then(|t| t.get("Stop"))
            .and_then(|v| v.as_array())
            .unwrap();
        assert_eq!(stop.len(), 1);
        assert!(!matcher_group_has_marker(&stop[0], HOOK_MARKER));
    }

    #[test]
    fn remove_install_drops_empty_hooks_block() {
        let initial = parse_toml(
            r#"
[[hooks.Stop]]
[[hooks.Stop.hooks]]
type = "command"
command = "tasty codex hook stop"
"#,
        );
        let result = remove_install(initial);
        // [hooks] 가 통째로 사라져야 함.
        assert!(result.as_table().unwrap().get("hooks").is_none());
    }

    #[test]
    fn codex_hooks_all_trusted_in_returns_true_when_every_installed_event_present() {
        let path = "/Users/x/.codex/config.toml";
        let toml = format!(
            r#"
[hooks.state."{path}:stop:0:0"]
trusted_hash = "sha256:abc123"

[hooks.state."{path}:user_prompt_submit:0:0"]
trusted_hash = "sha256:def456"

[hooks.state."{path}:session_start:0:0"]
trusted_hash = "sha256:fff999"

[hooks.state."{path}:session_end:0:0"]
trusted_hash = "sha256:end777"

[hooks.state."{path}:permission_request:0:0"]
trusted_hash = "sha256:aaa111"

[hooks.state."{path}:post_tool_use:0:0"]
trusted_hash = "sha256:bbb222"

[hooks.state."{path}:interrupt:0:0"]
trusted_hash = "sha256:ccc333"
"#
        );
        let value = parse_toml(&toml);
        assert!(codex_hooks_all_trusted_in(&value, path));
    }

    #[test]
    fn codex_hooks_all_trusted_in_false_when_any_missing() {
        let path = "/Users/x/.codex/config.toml";
        // Stop + UserPromptSubmit 만, SessionStart 빠짐.
        let toml = format!(
            r#"
[hooks.state."{path}:stop:0:0"]
trusted_hash = "sha256:abc"

[hooks.state."{path}:user_prompt_submit:0:0"]
trusted_hash = "sha256:def"
"#
        );
        let value = parse_toml(&toml);
        assert!(!codex_hooks_all_trusted_in(&value, path));
    }

    #[test]
    fn codex_hooks_all_trusted_in_false_when_hash_value_invalid() {
        let path = "/Users/x/.codex/config.toml";
        // 일부 이벤트만 있고 신뢰 해시도 비어 있는 입력.
        let toml = format!(
            r#"
[hooks.state."{path}:stop:0:0"]
trusted_hash = "sha256:abc"

[hooks.state."{path}:user_prompt_submit:0:0"]
trusted_hash = ""

[hooks.state."{path}:session_start:0:0"]
trusted_hash = "sha256:abc"
"#
        );
        let value = parse_toml(&toml);
        assert!(!codex_hooks_all_trusted_in(&value, path));
    }

    #[test]
    fn codex_hooks_all_trusted_in_false_when_no_state_section() {
        let value = parse_toml("model = \"gpt-5.5\"");
        assert!(!codex_hooks_all_trusted_in(&value, "/x"));
    }

    #[test]
    fn codex_hooks_all_trusted_in_false_when_only_other_paths_present() {
        // 다른 config 경로의 hook 만 있는 경우 → 우리 경로 기준 false.
        let toml = r#"
[hooks.state."/other/path:stop:0:0"]
trusted_hash = "sha256:xyz"

[hooks.state."/other/path:user_prompt_submit:0:0"]
trusted_hash = "sha256:xyz"

[hooks.state."/other/path:session_start:0:0"]
trusted_hash = "sha256:xyz"
"#;
        let value = parse_toml(toml);
        assert!(!codex_hooks_all_trusted_in(
            &value,
            "/Users/x/.codex/config.toml"
        ));
    }

    use std::cell::RefCell;

    struct MockHook {
        id: u64,
        surface_id: u32,
        command: String,
        event: String,
    }

    /// 훅과 터미널 조회를 흉내 낸다. 터미널은 명시적으로 등록한 경우에만 존재한다.
    struct MockHost {
        hooks: RefCell<Vec<MockHook>>,
        next_id: RefCell<u64>,
        alive: RefCell<std::collections::HashSet<u32>>,
        settings: RefCell<std::collections::HashMap<String, Value>>,
        /// 조회하면 호스트 오류를 돌려줄 설정 키.
        failing_settings: RefCell<std::collections::HashSet<String>>,
        /// None이면 화면 조회 실패, Some이면 해당 텍스트를 반환한다.
        screen_text: RefCell<Option<String>>,
    }

    impl MockHost {
        fn new() -> Self {
            Self {
                hooks: RefCell::new(Vec::new()),
                next_id: RefCell::new(1),
                alive: RefCell::new(std::collections::HashSet::new()),
                settings: RefCell::new(std::collections::HashMap::new()),
                failing_settings: RefCell::new(std::collections::HashSet::new()),
                screen_text: RefCell::new(None),
            }
        }

        /// `surface.screen_text` 가 이 텍스트를 `text` 필드로 돌려주도록 세팅한다.
        fn set_screen_text(&self, text: &str) {
            *self.screen_text.borrow_mut() = Some(text.to_string());
        }

        /// `settings.get_plugin_setting` 응답을 시뮬레이션 — 전역 기본 정책
        /// (`default_approval_policy`/`default_sandbox_mode`) fallback 테스트용.
        fn set_setting(&self, storage_key: &str, value: &str) {
            self.set_setting_value(storage_key, json!(value));
        }

        /// 문자열이 아닌 저장값(bool·숫자·null 등)을 넣는다.
        fn set_setting_value(&self, storage_key: &str, value: Value) {
            self.settings
                .borrow_mut()
                .insert(storage_key.to_string(), value);
        }

        /// 이 키의 조회가 호스트 오류로 끝나게 한다.
        fn fail_setting(&self, storage_key: &str) {
            self.failing_settings
                .borrow_mut()
                .insert(storage_key.to_string());
        }

        /// 발생한 이벤트와 일치하는 일회성 훅을 제거한다.
        fn fire(&self, surface_id: u32, event: &str) -> usize {
            let mut hooks = self.hooks.borrow_mut();
            let before = hooks.len();
            hooks.retain(|h| !(h.surface_id == surface_id && h.event == event));
            before - hooks.len()
        }

        fn commands_on(&self, surface_id: u32) -> Vec<String> {
            self.hooks
                .borrow()
                .iter()
                .filter(|h| h.surface_id == surface_id)
                .map(|h| h.command.clone())
                .collect()
        }

        /// 대상 터미널이 조회되도록 한다.
        fn mark_alive(&self, surface_id: u32) {
            self.alive.borrow_mut().insert(surface_id);
        }

        /// 대상 터미널이 조회되지 않도록 한다.
        fn mark_dead(&self, surface_id: u32) {
            self.alive.borrow_mut().remove(&surface_id);
        }
    }

    impl HostCall for MockHost {
        fn call(
            &self,
            method: &str,
            params: Value,
        ) -> Result<Value, tasty_plugin_sdk::PluginError> {
            match method {
                "hook.set" => {
                    let mut id = self.next_id.borrow_mut();
                    let hid = *id;
                    *id += 1;
                    self.hooks.borrow_mut().push(MockHook {
                        id: hid,
                        surface_id: params["surface_id"].as_u64().unwrap() as u32,
                        command: params["command"].as_str().unwrap().to_string(),
                        event: params["event"].as_str().unwrap().to_string(),
                    });
                    Ok(json!({ "hook_id": hid }))
                }
                "hook.list" => {
                    let sid = params["surface_id"].as_u64().map(|v| v as u32);
                    let arr: Vec<Value> = self
                        .hooks
                        .borrow()
                        .iter()
                        .filter(|h| sid.is_none_or(|s| h.surface_id == s))
                        .map(|h| {
                            json!({ "id": h.id, "surface_id": h.surface_id, "command": h.command, "event": h.event })
                        })
                        .collect();
                    Ok(json!(arr))
                }
                "hook.unset" => {
                    let hid = params["hook_id"].as_u64().unwrap();
                    self.hooks.borrow_mut().retain(|h| h.id != hid);
                    Ok(json!({ "removed": true }))
                }
                "surface.locate" => {
                    let sid = params["surface_id"].as_u64().unwrap() as u32;
                    let exists = self.alive.borrow().contains(&sid);
                    Ok(json!({ "surface_id": sid, "exists": exists }))
                }
                "settings.get_plugin_setting" => {
                    let key = params["storage_key"].as_str().unwrap();
                    if self.failing_settings.borrow().contains(key) {
                        return Err(tasty_plugin_sdk::PluginError::HostCall {
                            method: method.to_string(),
                            message: "settings store unavailable".to_string(),
                            code: None,
                        });
                    }
                    match self.settings.borrow().get(key) {
                        Some(v) => Ok(json!({ "value": v })),
                        None => Ok(json!({})),
                    }
                }
                "surface.screen_text" => match self.screen_text.borrow().as_ref() {
                    Some(text) => Ok(json!({ "text": text })),
                    None => Err(tasty_plugin_sdk::PluginError::HostCall {
                        method: method.to_string(),
                        message: "no screen_text set (mock soft-fail)".to_string(),
                        code: None,
                    }),
                },
                _ => Ok(json!({})),
            }
        }
    }

    #[test]
    fn notify_caller_message_describes_state_change() {
        let msg = notify_caller_message(&test_translator_for("ko"), "spawn", 42);
        assert!(
            msg.contains("상태 변경"),
            "상태 변경을 알리는 문구여야 한다: {msg}"
        );
        assert!(msg.contains("42"), "target surface 번호 누락: {msg}");
        assert!(msg.contains("spawn"), "호출 방식 정보 누락: {msg}");
    }

    /// 모든 언어에서 대상 번호와 호출 방식이 치환돼야 한다.
    #[test]
    fn notify_caller_message_keeps_its_substitutions_in_every_locale() {
        for code in tasty_i18n::BUILTIN_CODES {
            let msg = notify_caller_message(&test_translator_for(code), "tell", 42);
            assert!(msg.contains("42"), "[{code}] target 번호 누락: {msg}");
            assert!(msg.contains("tell"), "[{code}] 호출 방식 누락: {msg}");
            assert!(
                !msg.contains("{target}") && !msg.contains("{kind}"),
                "[{code}] 자리표시자가 치환되지 않았다: {msg}"
            );
        }
    }

    /// 언어별 카탈로그가 실제로 사용되는지 확인한다.
    #[test]
    fn notify_caller_message_changes_with_the_locale() {
        let en = notify_caller_message(&test_translator_for("en"), "spawn", 42);
        let ko = notify_caller_message(&test_translator_for("ko"), "spawn", 42);
        assert_ne!(en, ko, "언어가 달라도 같은 문구를 반환했다");
    }

    #[test]
    fn notify_caller_message_does_not_read_as_command_itself_completing() {
        // spawn/tell 접수 완료로 오해하지 않도록 한다.
        let tr = test_translator_for("ko");
        for kind in ["spawn", "tell"] {
            let msg = notify_caller_message(&tr, kind, 7);
            assert!(
                !msg.starts_with(&format!("{kind} 완료")),
                "명령 자체의 완료로 읽히는 안내다: {msg}"
            );
        }
    }

    #[test]
    fn detect_sandbox_failure_hint_matches_rtm_newaddr() {
        let text = "...\nbwrap: loopback: Failed RTM_NEWADDR: Operation not permitted\n...";
        assert!(detect_sandbox_failure_hint(&test_translator(), text).is_some());
    }

    #[test]
    fn detect_sandbox_failure_hint_ignores_unrelated_text() {
        assert!(
            detect_sandbox_failure_hint(&test_translator(), "normal codex output, no errors here")
                .is_none()
        );
    }

    #[test]
    fn append_sandbox_hint_if_detected_appends_when_marker_present() {
        let tr = test_translator();
        let base = notify_caller_message(&tr, "spawn", 100);
        let text = "bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted";
        let msg = append_sandbox_hint_if_detected(&tr, base.clone(), Some(text));
        assert!(
            msg.starts_with(&base),
            "원래 완료 문구를 보존해야 한다: {msg}"
        );
        assert!(msg.contains("full-auto"), "우회법 안내 누락: {msg}");
        assert!(msg.contains("RTM_NEWADDR"), "탐지 근거 노출 누락: {msg}");
    }

    #[test]
    fn append_sandbox_hint_if_detected_unchanged_when_no_marker() {
        let tr = test_translator();
        let base = notify_caller_message(&tr, "spawn", 100);
        let msg = append_sandbox_hint_if_detected(&tr, base.clone(), Some("normal codex output"));
        assert_eq!(msg, base, "표식이 없으면 원래 완료 문구를 유지해야 한다");
    }

    #[test]
    fn append_sandbox_hint_if_detected_unchanged_when_query_failed() {
        // screen_text 조회 자체가 실패(soft-fail)한 경우 — None.
        let tr = test_translator();
        let base = notify_caller_message(&tr, "spawn", 100);
        let msg = append_sandbox_hint_if_detected(&tr, base.clone(), None);
        assert_eq!(msg, base, "조회에 실패해도 원래 완료 문구를 유지해야 한다");
    }

    #[test]
    fn notify_caller_appends_sandbox_hint_when_rtm_newaddr_detected() {
        let host = MockHost::new();
        host.set_screen_text(
            "...\nbwrap: loopback: Failed RTM_NEWADDR: Operation not permitted\n...",
        );
        let tr = test_translator();
        let base = notify_caller_message(&tr, "spawn", 100);
        let screen_text = fetch_screen_text_for_hint(&host, 100);
        let msg = append_sandbox_hint_if_detected(&tr, base, screen_text.as_deref());
        assert!(
            msg.contains("full-auto"),
            "힌트가 실제로 덧붙어야 함: {msg}"
        );
    }

    #[test]
    fn notify_caller_message_unchanged_when_no_sandbox_failure() {
        let host = MockHost::new();
        host.set_screen_text("normal codex output, no errors here");
        let tr = test_translator();
        let base = notify_caller_message(&tr, "spawn", 100);
        let screen_text = fetch_screen_text_for_hint(&host, 100);
        let msg = append_sandbox_hint_if_detected(&tr, base.clone(), screen_text.as_deref());
        assert_eq!(
            msg, base,
            "오류 표식이 없으면 원래 완료 문구를 유지해야 한다"
        );
    }

    #[test]
    fn notify_caller_message_unchanged_when_screen_text_query_fails() {
        // 화면 조회 실패를 재현한다.
        let host = MockHost::new();
        let tr = test_translator();
        let base = notify_caller_message(&tr, "spawn", 100);
        let screen_text = fetch_screen_text_for_hint(&host, 100);
        assert!(screen_text.is_none(), "조회 실패는 None 이어야 함");
        let msg = append_sandbox_hint_if_detected(&tr, base.clone(), screen_text.as_deref());
        assert_eq!(msg, base);
    }

    #[test]
    fn sibling_cleanup_removes_all_after_one_fires() {
        let host = MockHost::new();
        let (caller, target) = (7u32, 1650u32);
        register_notify_hooks(&host, caller, target, "tell", None);
        assert_eq!(
            host.commands_on(target).len(),
            3,
            "완료 훅 3개를 등록해야 한다"
        );

        // codex-idle 훅 실행 뒤 같은 그룹의 나머지 훅도 정리한다.
        assert_eq!(host.fire(target, "codex-idle"), 1);
        let expected = notify_caller_command(caller, target, "tell");
        cleanup_sibling_hooks(&host, target, &expected);

        assert!(
            host.commands_on(target).is_empty(),
            "같은 그룹의 완료 훅이 모두 제거돼야 한다: {:?}",
            host.commands_on(target)
        );
    }

    #[test]
    fn a_new_registration_replaces_the_completion_group_of_the_same_caller() {
        // 같은 부모가 spawn 뒤 tell 하면 tell 그룹이 spawn 그룹을 대신한다.
        let host = MockHost::new();
        let (caller, target) = (7u32, 1650u32);
        register_notify_hooks(&host, caller, target, "spawn", None);
        register_notify_hooks(&host, caller, target, "tell", None);
        let tell_cmd = notify_caller_command(caller, target, "tell");
        assert_eq!(host.commands_on(target), vec![tell_cmd.clone(); 3]);

        assert_eq!(host.fire(target, "codex-idle"), 1, "완료 줄은 한 줄");
        cleanup_sibling_hooks(&host, target, &tell_cmd);
        assert!(
            host.commands_on(target).is_empty(),
            "최종적으로 모든 완료 훅이 제거돼야 한다: {:?}",
            host.commands_on(target)
        );
    }

    /// tell 을 반복해도 같은 부모·대상의 완료 그룹은 하나다. 다른 부모의 그룹은 건드리지 않는다.
    #[test]
    fn repeated_tells_keep_one_completion_group_per_caller() {
        let host = MockHost::new();
        let (caller, other, target) = (7u32, 8u32, 1650u32);
        for _ in 0..3 {
            register_notify_hooks(&host, caller, target, "tell", None);
        }
        assert_eq!(host.commands_on(target).len(), 3);
        register_notify_hooks(&host, other, target, "tell", None);
        assert_eq!(host.commands_on(target).len(), 6);
        assert_eq!(host.fire(target, "codex-idle"), 2, "부모마다 한 줄");
    }

    #[test]
    fn handle_notify_caller_rearms_when_target_still_alive() {
        let host = MockHost::new();
        let (caller, target) = (7u32, 1650u32);
        host.mark_alive(target);
        register_notify_hooks(&host, caller, target, "tell", None);
        assert_eq!(
            host.commands_on(target).len(),
            3,
            "처음에 완료 훅 3개를 등록해야 한다"
        );

        // 첫 알림 뒤에도 대상 터미널은 조회된다.
        assert_eq!(host.fire(target, "codex-idle"), 1);
        handle_notify_caller(
            &host,
            &json!({ "caller": caller, "target": target, "kind": "tell" }),
            &test_translator(),
        )
        .unwrap();
        assert_eq!(
            host.commands_on(target).len(),
            3,
            "대상이 조회되면 완료 훅 3개를 다시 등록해야 한다"
        );

        // 다음 알림 뒤에도 다시 등록해야 한다.
        assert_eq!(host.fire(target, "codex-idle"), 1);
        handle_notify_caller(
            &host,
            &json!({ "caller": caller, "target": target, "kind": "tell" }),
            &test_translator(),
        )
        .unwrap();
        assert_eq!(
            host.commands_on(target).len(),
            3,
            "두 번째 알림 뒤에도 완료 훅을 다시 등록해야 한다"
        );
    }

    #[test]
    fn handle_notify_caller_does_not_rearm_when_target_exited() {
        let host = MockHost::new();
        let (caller, target) = (7u32, 1650u32);
        host.mark_alive(target);
        register_notify_hooks(&host, caller, target, "spawn", None);

        // process-exit 알림과 함께 대상 터미널이 조회되지 않는 상황을 재현한다.
        assert_eq!(host.fire(target, "process-exit"), 1);
        host.mark_dead(target);
        handle_notify_caller(
            &host,
            &json!({ "caller": caller, "target": target, "kind": "spawn" }),
            &test_translator(),
        )
        .unwrap();

        assert!(
            host.commands_on(target).is_empty(),
            "조회되지 않는 대상의 훅을 다시 등록했다: {:?}",
            host.commands_on(target)
        );
    }

    /// children·kill에 호스트 원본 응답을 반환하는 대역.
    struct ShapeHost;

    impl HostCall for ShapeHost {
        fn call(
            &self,
            method: &str,
            _params: Value,
        ) -> Result<Value, tasty_plugin_sdk::PluginError> {
            match method {
                "terminal.children" => Ok(json!({ "children": [{
                    "surface_id": 42,
                    "index": 0,
                    "state": "idle",
                    "parent": "codex:t1",
                    "last_report_at": 7,
                }]})),
                "terminal.kill" => Ok(json!({ "killed_surface_id": 42, "child_index": 0 })),
                // kill 은 원격 자식인지 먼저 묻는다. 로컬 자식이다.
                "attach.agent_target" => Ok(json!({ "remote": false })),
                other => panic!("unexpected host call: {other}"),
            }
        }
    }

    /// 기존 호출자 호환성을 위해 호스트의 children 객체를 그대로 반환한다.
    #[test]
    fn children_response_is_the_host_response_verbatim() {
        let fx = Fixture::new();
        let out = fx
            .with(|d| handle_children(&ShapeHost, &json!({ "surface": 1 }), &fx.tr, d))
            .expect("handle_children");
        assert_eq!(
            out,
            json!({ "children": [{
                "surface_id": 42, "index": 0, "state": "idle",
                "parent": "codex:t1", "last_report_at": 7,
            }] }),
            "호스트의 children 응답을 그대로 반환해야 한다"
        );
        let with_format = fx
            .with(|d| {
                let params = json!({ "surface": 1, "format": "table" });
                handle_children(&ShapeHost, &params, &fx.tr, d)
            })
            .expect("handle_children");
        assert_eq!(with_format, out, "CLI 의 --format 은 응답을 바꾸지 않는다");
    }

    /// 성공 응답의 killed_surface_id·child_index를 그대로 반환해야 한다.
    #[test]
    fn kill_response_is_the_host_response_verbatim() {
        let fx = Fixture::new();
        let out = fx
            .with(|d| handle_kill(&ShapeHost, &json!({ "surface": 1, "child": 0 }), &fx.tr, d))
            .expect("handle_kill");
        assert_eq!(
            out,
            json!({ "killed_surface_id": 42, "child_index": 0 }),
            "호스트의 kill 응답을 그대로 반환해야 한다"
        );
    }
}

#[cfg(all(test, unix))]
#[path = "handlers_shell_tests.rs"]
mod shell_tests;

#[cfg(test)]
#[path = "handlers_gate_tests.rs"]
mod gate_tests;
