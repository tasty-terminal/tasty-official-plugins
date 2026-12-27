//! Claude IPC 처리. 자식 터미널의 생성·조회·입력·종료는 호스트 terminal.*에 위임한다.
//! 여기서는 Claude 실행 명령·세션 토큰·오류 감시·알림과 공개 응답 형식을 처리한다.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tasty_plugin_agent_common::children::{join_indices, spawn_census};
use tasty_plugin_agent_common::completion_gate::Threshold;
#[cfg(test)]
use tasty_plugin_agent_common::host_call::cleanup_sibling_hooks;
use tasty_plugin_agent_common::host_call::{HostCall, line_not_sent};
use tasty_plugin_agent_common::params::{
    TargetSurfaceError, U32FieldError, forward, target_surface,
};
use tasty_plugin_agent_common::remote_attach::AttachOrigin;
use tasty_plugin_agent_common::remote_owner::{self, Admit};
use tasty_plugin_agent_common::remote_results;
use tasty_plugin_sdk::{HostHandle, IpcMethodError, i18n::Translator};

use crate::codex_return::{Binding, ParentTarget, Returns, RouteTo, TerminalParent, parent_target};
use crate::error_scan::{ErrorScanner, ScanTarget};
use crate::first_prompt::FirstPromptPlan;
use crate::reboot::reboot_surface;
use crate::stop_pairing::StopPairing;

/// 경로나 등록 이름 목록을 --settings 파일 하나로 해석한다.
/// profile_file과 profile을 함께 지정하면 우선순위를 정하지 않고 거절한다.
pub(crate) fn resolve_profile_file_param(
    data_dir: Option<&Path>,
    params: &Value,
    tr: &Translator,
) -> Result<Option<String>, IpcMethodError> {
    let path = params
        .get("profile_file")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    let names = params
        .get("profile")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    match (path, names) {
        (Some(_), Some(_)) => Err(IpcMethodError::new(
            tr.t("claude.profile.mutually_exclusive_file_and_profile"),
        )),
        (Some(p), None) => Ok(Some(p.to_string())),
        (None, Some(n)) => crate::profile::resolve_names(data_dir, n, tr)
            .map(|p| Some(p.to_string_lossy().into_owned()))
            .map_err(|e| crate::profile::to_ipc_err(e, tr)),
        (None, None) => Ok(None),
    }
}

/// 이 플러그인이 허용하는 Claude Code 권한 모드. 의미는 Claude Code가 정하며 값만 전달한다.
/// 2026-09-12의 claude --help로 확인한 목록이다.
pub(crate) const VALID_PERMISSION_MODES: &[&str] = &[
    "acceptEdits",
    "auto",
    "bypassPermissions",
    "manual",
    "dontAsk",
    "plan",
];

/// 승인 정책 기본값을 담는 plugin 설정 키. 매니페스트
/// `[[contributes.settings_pages.items]]` 의 `storage_key` 와 같은 문자열이어야 한다.
pub(crate) const PERMISSION_MODE_SETTING_KEY: &str = "default_permission_mode";

/// 저장값 오류가 안내하는 호출별 인자.
pub(crate) const PERMISSION_MODE_FLAG: &str = "--permission-mode";

/// `--permission-mode` 조각(또는 빈 문자열). 앞에 공백을 포함해 기존 명령 문자열
/// 뒤에 그대로 이어 붙인다.
pub(crate) fn permission_mode_flag(mode: Option<&str>) -> String {
    match mode {
        Some(m) => format!(" {PERMISSION_MODE_FLAG} {m}"),
        None => String::new(),
    }
}

/// 번역 문구의 이름 자리표시자를 채운다. 원문 템플릿을 왼쪽부터 한 번 훑으며 `pairs`에 있는
/// 자리표시자만 바꾸고, 넣은 값은 다시 훑지 않는다. 목록에 없는 `{…}`는 그대로 둔다.
pub(crate) fn t_named(tr: &Translator, key: &str, pairs: &[(&str, &str)]) -> String {
    let mut rest = tr.t(key);
    let mut out = String::with_capacity(rest.len());
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        match pairs.iter().find(|(token, _)| tail.starts_with(token)) {
            Some((token, value)) => {
                out.push_str(value);
                rest = &tail[token.len()..];
            }
            None => {
                out.push('{');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// 저장된 권한 모드(또는 같은 꼴의 제안값)를 정규화한 결과. 실행 경로와 설정 검사가 같은 규칙을 쓴다.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum StoredMode {
    /// 값이 없거나 `null`·`""`·`"inherit"`이다. 플래그를 붙이지 않는다.
    Unset,
    /// 허용 목록에 있는 값이다.
    Valid(String),
    /// 목록 밖 문자열이거나 문자열이 아닌 값이다. 원래 JSON을 담는다.
    Invalid(Value),
    /// 호스트 조회가 실패했다. 오류 문자열을 담는다.
    Unreadable(String),
}

/// 저장값을 [`VALID_PERMISSION_MODES`]로 정규화한다.
pub(crate) fn normalize_stored_mode(value: Option<&Value>) -> StoredMode {
    match value {
        None | Some(Value::Null) => StoredMode::Unset,
        Some(Value::String(s)) if s.is_empty() || s == "inherit" => StoredMode::Unset,
        Some(Value::String(s)) if VALID_PERMISSION_MODES.contains(&s.as_str()) => {
            StoredMode::Valid(s.clone())
        }
        Some(other) => StoredMode::Invalid(other.clone()),
    }
}

/// 저장된 권한 모드를 읽어 정규화한다. 조회 실패는 미설정으로 버리지 않는다.
pub(crate) fn read_stored_mode<H: HostCall>(host: &H) -> StoredMode {
    match host.call(
        "settings.get_plugin_setting",
        json!({ "storage_key": PERMISSION_MODE_SETTING_KEY }),
    ) {
        Ok(v) => normalize_stored_mode(v.get("value")),
        Err(e) => StoredMode::Unreadable(e.to_string()),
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
pub(crate) fn stored_choices() -> Vec<&'static str> {
    let mut choices = VALID_PERMISSION_MODES.to_vec();
    choices.push("inherit");
    choices
}

/// permissions.defaultMode를 지정했는지 확인한다. allow·deny 규칙 목록은 모드와 별개다.
fn settings_json_sets_default_mode(settings: &Value) -> bool {
    settings
        .get("permissions")
        .and_then(|p| p.get("defaultMode"))
        .is_some()
}

/// 프로필이 권한 모드를 지정했는지 확인한다. 읽기·파싱에 실패하면 false로 처리한다.
fn profile_file_sets_default_mode(path: &str) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .is_some_and(|v| settings_json_sets_default_mode(&v))
}

/// 실행에 쓸 저장 권한 모드. 미설정·inherit이면 플래그를 붙이지 않는다.
/// 무효값과 조회 실패는 원인이 보이는 오류로 끝낸다.
fn stored_permission_mode<H: HostCall>(
    host: &H,
    tr: &Translator,
) -> Result<Option<String>, IpcMethodError> {
    match read_stored_mode(host) {
        StoredMode::Unset => Ok(None),
        StoredMode::Valid(v) => Ok(Some(v)),
        StoredMode::Invalid(value) => Err(IpcMethodError::invalid_params(&t_named(
            tr,
            "claude.params.invalid_setting",
            &[
                ("{key}", PERMISSION_MODE_SETTING_KEY),
                ("{value}", &stored_value_text(&value)),
                ("{valid}", &stored_choices().join(", ")),
                ("{flag}", PERMISSION_MODE_FLAG),
            ],
        ))),
        StoredMode::Unreadable(error) => Err(IpcMethodError::new(t_named(
            tr,
            "claude.params.unreadable_setting",
            &[
                ("{key}", PERMISSION_MODE_SETTING_KEY),
                ("{error}", &error),
                ("{flag}", PERMISSION_MODE_FLAG),
            ],
        ))),
    }
}

/// 호출별 `permission_mode`. 없거나 `null`·`""`이면 미지정, 문자열이 아니면 오류다.
/// 목록 검사는 하지 않는다.
fn call_permission_mode(params: &Value, tr: &Translator) -> Result<Option<String>, IpcMethodError> {
    match params.get("permission_mode") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(other) => Err(IpcMethodError::invalid_params(&t_named(
            tr,
            "claude.params.permission_mode_not_a_string",
            &[
                ("{flag}", "permission_mode"),
                ("{value}", &other.to_string()),
            ],
        ))),
    }
}

/// 명시한 인자, 플러그인 설정, 플래그 생략 순서로 권한 모드를 고른다.
/// 명시한 인자가 있으면 저장값을 읽지 않는다. 명시한 인자와 프로필의 permissions.defaultMode가
/// 함께 있으면 거절한다. 명시하지 않은 설정 폴백에는 이 충돌 검사를 적용하지 않는다.
pub(crate) fn resolve_permission_mode<H: HostCall>(
    host: &H,
    params: &Value,
    profile_file: Option<&str>,
    tr: &Translator,
) -> Result<Option<String>, IpcMethodError> {
    let Some(mode) = call_permission_mode(params, tr)? else {
        return stored_permission_mode(host, tr);
    };
    if !VALID_PERMISSION_MODES.contains(&mode.as_str()) {
        return Err(IpcMethodError::invalid_params(&t_named(
            tr,
            "claude.params.invalid_permission_mode",
            &[
                ("{flag}", "permission_mode"),
                ("{value}", &mode),
                ("{valid}", &VALID_PERMISSION_MODES.join(", ")),
            ],
        )));
    }
    if profile_file.is_some_and(profile_file_sets_default_mode) {
        return Err(IpcMethodError::invalid_params(
            tr.t("claude.params.permission_mode_conflicts_with_profile"),
        ));
    }
    Ok(Some(mode))
}

/// 공용 u32 판정으로 누락·잘못된 값·범위 초과를 구분하고 Claude 번역문으로 안내한다.
/// 큰 값을 잘라 다른 대상 id로 해석하지 않는다.
fn require_u32(
    params: &Value,
    key: &str,
    missing_key: &str,
    malformed_key: &str,
    tr: &Translator,
) -> Result<u32, IpcMethodError> {
    tasty_plugin_agent_common::params::u32_field(params, key).map_err(|e| match e {
        U32FieldError::Missing => IpcMethodError::invalid_params(tr.t(missing_key)),
        U32FieldError::Malformed { raw } => {
            IpcMethodError::invalid_params(&tr.t_fmt(malformed_key, &raw))
        }
    })
}

/// 공용 판정으로 surface·surface_id를 읽고 오류를 Claude 번역문으로 안내한다.
pub(crate) fn optional_target_surface(
    params: &Value,
    tr: &Translator,
) -> Result<Option<u32>, IpcMethodError> {
    target_surface(params).map_err(|e| match e {
        // 두 인자 중 잘못된 키 이름도 안내에 포함한다.
        TargetSurfaceError::Malformed { key, raw } => IpcMethodError::invalid_params(&tr.t_fmt(
            "claude.params.target_surface_not_a_number",
            &format!("'{key}' = {raw}"),
        )),
        TargetSurfaceError::Conflict {
            surface,
            surface_id,
        } => IpcMethodError::invalid_params(&tr.t_fmt(
            "claude.params.surface_conflict",
            &format!("surface={surface}, surface_id={surface_id}"),
        )),
    })
}

/// surface·surface_id를 같은 대상 필드로 읽되 둘 다 없으면 거절한다.
pub(crate) fn require_target_surface(
    params: &Value,
    tr: &Translator,
) -> Result<u32, IpcMethodError> {
    optional_target_surface(params, tr)?
        .ok_or_else(|| IpcMethodError::invalid_params(tr.t("claude.params.missing_surface_id")))
}

/// 호스트로 넘길 params 에 대상 surface 를 싣는다 — 실패 문구만 claude 것으로 옮긴다.
#[cfg(test)]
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

pub(crate) fn require_child_index(params: &Value, tr: &Translator) -> Result<u32, IpcMethodError> {
    require_u32(
        params,
        "child_index",
        "claude.params.missing_child_index",
        "claude.params.child_index_not_a_number",
        tr,
    )
}

/// 부모의 자식 인덱스를 surface id로 바꾼다.
/// terminal.children 원본의 surface_id를 읽으며 Claude 응답의 child_surface_id와 구분한다.
pub(crate) fn resolve_child_surface_id<H: HostCall>(
    host: &H,
    parent_surface_id: u32,
    child_index: u32,
    tr: &Translator,
) -> Result<u32, IpcMethodError> {
    let resp = host
        .call("terminal.children", json!({ "surface": parent_surface_id }))
        .map_err(IpcMethodError::from)?;
    let children = resp
        .get("children")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let found = children
        .iter()
        .find(|c| c.get("index").and_then(|v| v.as_u64()) == Some(child_index as u64))
        .and_then(|c| c.get("surface_id").and_then(|v| v.as_u64()))
        .map(|v| v as u32);
    found.ok_or_else(|| {
        // 대상 인덱스를 찾지 못하면 현재 사용할 수 있는 인덱스도 안내한다.
        let available: Vec<String> = children
            .iter()
            .filter_map(|c| c.get("index").and_then(|v| v.as_u64()))
            .map(|i| i.to_string())
            .collect();
        let available = if available.is_empty() {
            "-".to_string()
        } else {
            available.join(", ")
        };
        IpcMethodError::invalid_params(&tr.t_args(
            "claude.child.unknown_index",
            &[
                &child_index.to_string(),
                &parent_surface_id.to_string(),
                &available,
            ],
        ))
    })
}

fn host_call<H: HostCall>(host: &H, method: &str, params: Value) -> Result<Value, IpcMethodError> {
    host.call(method, params).map_err(IpcMethodError::from)
}

/// 호스트 자식 목록에 전경 프로세스 정보를 추가한다.
/// 공개 응답은 배열이며 호스트의 surface_id를 child_surface_id로 바꾼다.
/// 호스트 객체를 그대로 반환하는 Codex와 형식이 다르다.
pub(crate) fn handle_children<H: HostCall>(
    returns: &Returns,
    host: &H,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let target = parent_target(host, params, tr)?;
    let mut cp = serde_json::Map::new();
    returns.insert_parent(host, &target, params, &mut cp, "surface", None, tr)?;
    let resp = host_call(host, "terminal.children", Value::Object(cp))?;
    let list = resp
        .get("children")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut entries: Vec<Value> = list
        .iter()
        .map(|c| {
            json!({
                "child_surface_id": c.get("surface_id").cloned().unwrap_or(Value::Null),
                "index": c.get("index").cloned().unwrap_or(Value::Null),
                "cwd": c.get("cwd").cloned().unwrap_or(Value::Null),
                "role": c.get("role").cloned().unwrap_or(Value::Null),
                "nickname": c.get("nickname").cloned().unwrap_or(Value::Null),
                "state": c.get("state").cloned().unwrap_or(Value::Null),
                // 상태뿐 아니라 판단 근거와 확실성도 함께 전달한다.
                "evidence": c.get("evidence").cloned().unwrap_or(Value::Null),
                "confidence": c.get("confidence").cloned().unwrap_or(Value::Null),
                // attach mirror 의 원격 자식 표지와, 연결이 끊긴 동안의 확인 불가 상태.
                "remote": c.get("remote").cloned().unwrap_or(Value::Null),
                "liveness": c.get("liveness").cloned().unwrap_or(Value::Null),
                "parent": c.get("parent").cloned().unwrap_or(Value::Null),
                "last_report_at": c.get("last_report_at").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    for entry in &mut entries {
        let Some(sid) = entry
            .get("child_surface_id")
            .and_then(|v| v.as_u64())
            .map(|v| v as u32)
        else {
            continue;
        };
        if let Ok(resp) = host.call("surface.foreground_process", json!({ "surface_id": sid })) {
            if let Some(name) = resp.get("name").and_then(|v| v.as_str()) {
                entry["foreground_process"] = json!(name);
            }
            if let Some(pid) = resp.get("pid").and_then(|v| v.as_u64()) {
                entry["foreground_pid"] = json!(pid);
            }
        }
    }
    Ok(json!(entries))
}

/// terminal.kill에 종료를 위임하고 호스트 응답에 `killed`를 더해 반환한다.
/// 실제로 닫힌 경우(killed_surface_id)에만 `killed: true`로 답하고 오류 감시에서 제거한다.
/// 원격으로 넘긴 kill은 forwarded 응답에 `killed: false`를 붙인다.
pub(crate) fn handle_kill<H: HostCall>(
    scanner: &Arc<Mutex<ErrorScanner>>,
    returns: &Returns,
    host: &H,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    if let Some(origin) = AttachOrigin::of(params) {
        return crate::remote::serve_kill(scanner, returns, host, params, &origin, tr);
    }
    let child_index = require_child_index(params, tr)?;
    let target = parent_target(host, params, tr)?;
    let mut kp = serde_json::Map::new();
    returns.insert_parent(host, &target, params, &mut kp, "surface", None, tr)?;
    kp.insert("child".into(), json!(child_index));
    // attach mirror 의 원격 자식은 서버의 같은 메서드로 닫는다.
    if let Some(child) = crate::remote::child_by_index(host, &kp, child_index)
        && let Some(anchor) = crate::remote::child_anchor(host, child, tr)?
    {
        return crate::remote::kill(returns, host, anchor, child, child_index, tr);
    }
    let resp = host_call(host, "terminal.kill", Value::Object(kp))?;
    let killed_id = resp
        .get("killed_surface_id")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32);
    // 다음 폴링을 기다리지 않고 오류 감시에서 제거한다.
    if let Some(killed) = killed_id {
        crate::error_scan::lock_scanner(scanner).stop_tracking(host, killed);
        // 닫힌 자식의 결과 경로를 지운다. 보내지 못한 결과는 남는다.
        returns.forget_child(killed);
    }
    // 기존 호출자가 읽던 `killed`를 유지하되, 실제로 닫힌 경우에만 true로 둔다.
    let mut out = resp;
    if let Value::Object(m) = &mut out {
        m.insert("killed".into(), json!(killed_id.is_some()));
    }
    Ok(out)
}

/// 부모의 자식에게 텍스트를 보내는 terminal.broadcast에 위임한다. role 필터도 전달한다.
pub(crate) fn handle_broadcast<H: HostCall>(
    returns: &Returns,
    host: &H,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let text = params
        .get("text")
        .and_then(|v| v.as_str())
        .ok_or_else(|| IpcMethodError::invalid_params(tr.t("claude.params.missing_text")))?;
    let target = parent_target(host, params, tr)?;
    let mut bp = forward(params, &["role"]);
    returns.insert_parent(host, &target, params, &mut bp, "surface", None, tr)?;
    bp.insert("text".into(), json!(text));
    host_call(host, "terminal.broadcast", Value::Object(bp))
}

/// terminal.tell에 메시지를 전달한다. 줄바꿈과 제출 처리는 호스트가 담당한다.
/// Codex 호출이면 명시한 대상이 그 대화의 자식인지 확인하고, 이 턴의 결과를 그 대화로 돌려보내도록
/// 경로를 먼저 저장한 뒤 보낸다.
/// 실행 경로는 idle 체크를 함께 거는 [`crate::idle_check::handle_tell_with_idle_check`] 를 쓴다.
#[cfg(test)]
pub(crate) fn handle_tell<H: HostCall>(
    returns: &Returns,
    pairing: &Mutex<StopPairing>,
    host: &H,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    handle_tell_with_threshold(returns, pairing, host, params, tr).map(|(resp, _)| resp)
}

/// [`handle_tell`] 과 같고, 로컬 대상이면 보내기 전에 정한 완료 문턱과 그때 대상이 턴을 진행 중이었는지(`active`,
/// 보류 Stop 없음)도 돌려준다. idle 체크가 그것으로 이 메시지를 처리하는 턴의 끝을 가린다. 원격 대상과 원격 출처
/// 호출은 `None` 이다.
pub(crate) fn handle_tell_with_threshold<H: HostCall>(
    returns: &Returns,
    pairing: &Mutex<StopPairing>,
    host: &H,
    params: &Value,
    tr: &Translator,
) -> Result<(Value, Option<(Threshold, bool)>), IpcMethodError> {
    if let Some(origin) = AttachOrigin::of(params) {
        return crate::remote::serve_tell(returns, pairing, host, params, &origin, tr)
            .map(|resp| (resp, None));
    }
    let surface_id = require_target_surface(params, tr)?;
    let message = params
        .get("message")
        .and_then(|v| v.as_str())
        .ok_or_else(|| IpcMethodError::invalid_params(tr.t("claude.params.missing_message")))?;
    let remote = crate::remote::child_anchor(host, surface_id, tr)?;
    let resolved = match crate::codex_return::codex_caller(params, tr)? {
        Some(caller) => Some(crate::codex_return::resolve_parent(host, &caller, tr)?),
        None => None,
    };
    // 조회와 검사는 경로를 바꾸기 전에 끝낸다. 여기서 실패하면 아무 기록도 바뀌지 않는다.
    let to = tell_target(
        returns,
        host,
        params,
        surface_id,
        remote.is_some(),
        &resolved,
        tr,
    )?;
    let saved = returns.child_routes(surface_id).map_err(|e| {
        IpcMethodError::new(tr.t_args(
            "claude.codex.route_not_released",
            &[&surface_id.to_string(), &e],
        ))
    })?;
    // 원격 자식의 결과 소유자는 만든 부모로 고정한다. 다른 부모의 tell 은 경로를 바꾸기 전에 거절한다.
    let owner = remote.map(|_| {
        to.as_ref()
            .map_or_else(|| remote_owner::NOBODY.to_string(), RouteTo::owner)
    });
    let claimed = match &owner {
        Some(owner) => crate::remote::admit(returns, surface_id, owner, tr)? == Admit::Claimed,
        None => false,
    };
    // 확정된 실패는 경로와 소유를 이전 상태로 되돌린다. 결과불명이면 서버에서 실행됐을 수 있으므로 그대로 둔다.
    let rollback = |e: IpcMethodError| {
        if let Err(r) = returns.restore_child(surface_id, saved.clone()) {
            tracing::warn!("claude tell: could not restore the route of s{surface_id}: {r}");
        }
        if claimed && let Some(owner) = &owner {
            crate::remote::unclaim(returns, surface_id, owner);
        }
        e
    };
    let route = tell_route(
        returns,
        surface_id,
        resolved.as_ref(),
        remote.and(to.as_ref()),
        tr,
    )
    .map_err(rollback)?;
    let mut running = false;
    let (resp, done_from) = match remote {
        Some(anchor) => match crate::remote::tell(host, anchor, surface_id, message, route, tr) {
            // 원격 자식의 문턱은 서버가 보내기 전에 정해 응답에 싣는다. 없으면 업그레이드 전 서버다.
            Ok(resp) => {
                let done_from = Threshold::of_reply(&resp, DONE_FROM_KEY);
                (resp, done_from)
            }
            Err(e) if e.unknown => return Err(e.error),
            Err(e) => return Err(rollback(e.error)),
        },
        None => {
            // 보내면 호스트가 바로 active 로 바꾸므로 문턱은 보내기 전에 정한다.
            let (done_from, was_running) = tell_threshold_and_running(pairing, host, surface_id);
            running = was_running;
            let resp = host_call(
                host,
                "terminal.tell",
                json!({ "surface": surface_id, "text": message }),
            )
            .map_err(rollback)?;
            (resp, Some(done_from))
        }
    };
    let local = remote.is_none();

    // 알림을 받을 caller_surface가 없으면 훅 등록만 생략하고 tell 결과는 유지한다.
    if let Some(caller_surface) = params.get("caller_surface").and_then(|v| v.as_u64()) {
        register_notify_hooks(host, caller_surface as u32, surface_id, "tell", done_from);
    }

    Ok((resp, done_from.filter(|_| local).map(|t| (t, running))))
}

/// 원격 tell·spawn 응답에서 서버가 정한 완료 문턱을 싣는 키.
pub(crate) const DONE_FROM_KEY: &str = "done_from";

/// tell 의 완료 문턱. 입력을 보내기 전의 상태·활동 순번·보류 Stop 으로 정한다. 진행 중인 턴에 흡수되거나 입력
/// 대기를 이어 갈 수 있으면 그 턴의 끝도 완료로 세고, 다음 턴으로 넘어가는 경우를 위해 턴 종료를 두 번 알린다.
pub(crate) fn tell_threshold<H: HostCall>(
    pairing: &Mutex<StopPairing>,
    host: &H,
    surface_id: u32,
) -> Threshold {
    tell_threshold_and_running(pairing, host, surface_id).0
}

/// [`tell_threshold`] 과 같고, 보내기 전 대상이 턴을 진행 중이었는지(상태 `active`, 끝난 턴의 보류 Stop 없음)도
/// 돌려준다. 입력 대기(`needs_input`)는 진행 중으로 세지 않는다. 답은 대기하던 턴을 이어 간다.
pub(crate) fn tell_threshold_and_running<H: HostCall>(
    pairing: &Mutex<StopPairing>,
    host: &H,
    surface_id: u32,
) -> (Threshold, bool) {
    let state = tasty_plugin_agent_common::completion_gate::target_state(host, surface_id);
    let seq = crate::notifications::activity_seq(host, surface_id);
    let held = crate::stop_pairing::lock_pairing(pairing).holds_turn_end(surface_id);
    let running = state.as_deref() == Some("active") && !held;
    (
        tasty_plugin_agent_common::completion_gate::threshold(state.as_deref(), seq, held),
        running,
    )
}

/// 완료 알림을 받을 호출 surface.
fn caller_surface_of(params: &Value) -> Option<u32> {
    params
        .get("caller_surface")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
}

/// tell 의 수신처를 정한다. 기록은 바꾸지 않는다. Codex 호출이면 대상이 그 대화의 자식인지 확인한다. 원격 자식에게
/// 일반 호출이 보내면 호출 surface 가 수신처다. 호출 surface 가 없거나 로컬 자식의 일반 호출이면 수신처가 없다.
fn tell_target<H: HostCall>(
    returns: &Returns,
    host: &H,
    params: &Value,
    surface_id: u32,
    remote: bool,
    resolved: &Option<crate::codex_return::ResolvedParent>,
    tr: &Translator,
) -> Result<Option<RouteTo>, IpcMethodError> {
    if let Some(resolved) = resolved {
        require_returns(returns, tr)?;
        let target = ParentTarget::Codex(resolved.clone());
        let mut parent = serde_json::Map::new();
        returns.insert_parent(
            host,
            &target,
            params,
            &mut parent,
            "surface",
            Some(surface_id),
            tr,
        )?;
        if !crate::codex_return::is_child_of(host, parent, surface_id)? {
            return Err(IpcMethodError::invalid_params(
                &tr.t_fmt("claude.codex.not_a_child", &surface_id.to_string()),
            ));
        }
        return Ok(Some(RouteTo::Codex(resolved.receiver_id.clone())));
    }
    if !remote {
        return Ok(None);
    }
    // 원격 자식의 본문은 서버에만 있으므로 호출 surface 에 결과를 돌려받을 토큰을 보낸다.
    let Some(caller) = caller_surface_of(params) else {
        return Ok(None);
    };
    require_returns(returns, tr)?;
    Ok(Some(RouteTo::Surface {
        surface: caller,
        // 세션 조회 실패를 세션 없음으로 낮추면 세션 보호가 빠진 토큰이 나간다. 보내기 전에 실패한다.
        session: remote_results::parent_session(host, caller, remote_results::CLAUDE_SESSION_META)
            .map_err(|e| IpcMethodError::new(tr.t_fmt("claude.codex.route_not_saved", &e)))?,
    }))
}

/// 정한 수신처로 경로를 바꾼다. Codex 호출이면 경로를 묶고, 일반 호출이면 이전 Codex 경로를 끊는다. 원격 자식이면
/// 이 지시의 route 토큰을 준다. 서버는 이 지시로 시작한 턴의 결과에 토큰을 실어 돌려준다.
fn tell_route(
    returns: &Returns,
    surface_id: u32,
    resolved: Option<&crate::codex_return::ResolvedParent>,
    remote_to: Option<&RouteTo>,
    tr: &Translator,
) -> Result<Option<String>, IpcMethodError> {
    let route_err = |e: String| IpcMethodError::new(tr.t_fmt("claude.codex.route_not_saved", &e));
    match resolved {
        Some(resolved) => returns
            .bind_tell(surface_id, &Binding::new(resolved))
            .map_err(route_err)?,
        // 일반 호출이 새 지시를 보내면 이 자식의 다음 결과는 그 호출자의 것이다. 보내기 전에 Codex 경로를 끊는다.
        None => release_codex_route(returns, surface_id, tr)?,
    }
    remote_to
        .map(|to| returns.issue_attach_route(to).map_err(route_err))
        .transpose()
}

/// 일반 호출(tell·respawn)이 자식에게 새 지시를 보내기 전에 이전 Codex 부모의 결과 경로를 끊는다.
/// 이미 claim 한 결과는 그대로 보낸다. 끊지 못하면 결과가 엉뚱한 대화로 갈 수 있으므로 지시를 보내지 않는다.
pub(crate) fn release_codex_route(
    returns: &Returns,
    child_surface: u32,
    tr: &Translator,
) -> Result<(), IpcMethodError> {
    match returns.release_child(child_surface) {
        Ok(true) => {
            tracing::info!(
                "claude codex return: s{child_surface} got a non-Codex instruction; its Codex return route was released"
            );
            Ok(())
        }
        Ok(false) => Ok(()),
        Err(e) => Err(IpcMethodError::new(tr.t_args(
            "claude.codex.route_not_released",
            &[&child_surface.to_string(), &e],
        ))),
    }
}

/// Codex 부모의 결과 경로를 저장할 수 있어야 한다. 저장할 수 없으면 자식을 만들거나 메시지를 보내기 전에 거절한다.
fn require_returns(returns: &Returns, tr: &Translator) -> Result<(), IpcMethodError> {
    if returns.is_available() {
        Ok(())
    } else {
        Err(IpcMethodError::new(tr.t("claude.codex.no_data_dir")))
    }
}

/// 부모를 정하고, 일반 호출이면 기존처럼 부모 surface 를 요구한다.
fn require_parent<H: HostCall>(
    host: &H,
    returns: &Returns,
    params: &Value,
    tr: &Translator,
) -> Result<ParentTarget, IpcMethodError> {
    let target = parent_target(host, params, tr)?;
    match &target {
        ParentTarget::Legacy(None) => Err(IpcMethodError::invalid_params(
            tr.t("claude.params.missing_surface_id"),
        )),
        ParentTarget::Codex(_) => require_returns(returns, tr).map(|()| target),
        ParentTarget::Legacy(Some(_)) => Ok(target),
    }
}

/// 호출자가 `parent_external` 로 준 외부 부모 키. 없으면 `None` 이다. workflow 실행(`run:`)과
/// task(`task:`)의 키만 받는다. `attach:`·`codex:` 처럼 다른 경로가 정하는 부모는 호출자가 직접 줄 수
/// 없다. 키의 나머지 규칙은 호스트가 검사한다.
fn external_parent(params: &Value, tr: &Translator) -> Result<Option<String>, IpcMethodError> {
    match params.get("parent_external") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(key))
            if ["run:", "task:"]
                .iter()
                .any(|p| key.len() > p.len() && key.starts_with(p)) =>
        {
            Ok(Some(key.clone()))
        }
        Some(_) => Err(IpcMethodError::invalid_params(
            tr.t("claude.params.parent_external_invalid"),
        )),
    }
}

/// 응답에 싣는 부모. 물리 부모는 기존 `parent_surface_id`, 외부 부모는 `parent_external` 이다.
pub(crate) fn describe_parent(target: &ParentTarget, out: &mut serde_json::Map<String, Value>) {
    match target {
        ParentTarget::Legacy(Some(id)) => {
            out.insert("parent_surface_id".into(), json!(id));
        }
        ParentTarget::Legacy(None) => {}
        ParentTarget::Codex(resolved) => resolved.parent.describe(out),
    }
}

/// 물리 부모 surface. 외부 부모에는 없다.
fn parent_surface(target: &ParentTarget) -> Option<u32> {
    match target {
        ParentTarget::Legacy(id) => *id,
        ParentTarget::Codex(resolved) => match resolved.parent {
            TerminalParent::Surface(id) => Some(id),
            TerminalParent::External(_) => None,
        },
    }
}

/// 호스트에 자식 생성(또는 재실행)을 맡기고, Codex 부모면 Claude 를 띄우기 전에 결과 경로를 저장한다.
/// 같은 워커가 처리할 자식의 첫 hook 보다 경로가 먼저 있어야 한다. 저장하지 못하면 만든 자식 id 와 함께 실패한다.
fn create_child<H: HostCall>(
    returns: &Returns,
    host: &H,
    method: &str,
    request: serde_json::Map<String, Value>,
    target: &ParentTarget,
    with_prompt: bool,
    tr: &Translator,
) -> Result<(Value, u32), IpcMethodError> {
    let missing_key = if method == "terminal.respawn" {
        "claude.respawn.missing_child_surface_id"
    } else {
        "claude.spawn.missing_child_surface_id"
    };
    let resp = host_call(host, method, Value::Object(request))?;
    let child_surface_id = resp
        .get("child_surface_id")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32)
        .ok_or_else(|| IpcMethodError::new(tr.t_fmt(missing_key, &resp.to_string())))?;
    match target {
        ParentTarget::Codex(resolved) => {
            returns
                .bind_new_child(child_surface_id, &Binding::new(resolved), with_prompt)
                .map_err(|e| {
                    IpcMethodError::new(tr.t_args(
                        "claude.codex.child_route_not_saved",
                        &[&child_surface_id.to_string(), &e],
                    ))
                })?;
        }
        // 일반 호출의 respawn 은 Claude 를 띄우기 전에 이전 Codex 경로를 끊는다. 새 자식(spawn)에는 끊을 경로가 없다.
        ParentTarget::Legacy(_) if method == "terminal.respawn" => {
            release_codex_route(returns, child_surface_id, tr)?;
        }
        ParentTarget::Legacy(_) => {}
    }
    Ok((resp, child_surface_id))
}

#[cfg(test)]
use crate::notifications::*;
pub(crate) use crate::notifications::{
    handle_notify_done, handle_notify_error, handle_notify_stop_failure, register_notify_hooks,
};

/// 새 워크스페이스에 Claude를 실행하고 독립 surface로 오류 감시에 등록한다.
pub(crate) fn handle_launch<H: HostCall>(
    scanner: &Arc<Mutex<ErrorScanner>>,
    host: &H,
    params: &Value,
    data_dir: Option<&Path>,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let workspace_name = params
        .get("workspace")
        .and_then(|v| v.as_str())
        .unwrap_or("claude")
        .to_string();
    let directory = params
        .get("directory")
        .and_then(|v| v.as_str())
        .map(String::from);
    // 빈 작업은 작업이 없는 실행과 같게 다룬다. claude 에 빈 프롬프트를 넘기지 않고 표지도 남기지 않는다.
    let task = params
        .get("task")
        .and_then(|v| v.as_str())
        .filter(|t| !t.is_empty())
        .map(String::from);
    let profile_file = resolve_profile_file_param(data_dir, params, tr)?;
    let permission_mode = resolve_permission_mode(host, params, profile_file.as_deref(), tr)?;
    // 계정을 정하지 못하면 워크스페이스를 만들지 않는다.
    let launcher = account_launcher(host, data_dir, params, tr)?;

    // CLI에서 정규화한 작업 디렉터리를 PTY 생성에 전달한다.
    let mut ws_params = json!({
        "type": "terminal",
        "name": workspace_name,
    });
    if let Some(dir) = directory.as_deref() {
        ws_params["cwd"] = Value::String(dir.to_string());
    }
    let ws_resp = host
        .call("workspace.create", ws_params)
        .map_err(IpcMethodError::from)?;

    let workspace_id = ws_resp
        .get("id")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32)
        .ok_or_else(|| IpcMethodError::new(tr.t("claude.launch.workspace_create_missing_id")))?;
    let surface_id = ws_resp
        .get("surface_id")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32);

    let mut warning = None;
    if let Some(sid) = surface_id {
        let session_id = uuid::Uuid::new_v4().to_string();
        let launch = build_launch_command(
            task.as_deref(),
            profile_file.as_deref(),
            permission_mode.as_deref(),
            &session_id,
            || crate::install::session_start_hook_state(profile_file.as_deref(), tr),
        );
        warning = launch.plan.as_ref().and_then(|p| p.warning(tr));
        // SessionStart 가 첫 프롬프트와 표지를 읽어야 하므로 명령보다 먼저 기록한다. 첫 프롬프트를 기록하지
        // 못하면 첫 프롬프트 없이 Claude 만 뜨지 않도록 실행하지 않는다. surface 는 이미 있으므로 경고로 알린다.
        let recorded = match launch.plan.as_ref().and_then(FirstPromptPlan::text) {
            Some(text) => crate::first_prompt::record_pending(host, sid, &session_id, text)
                .inspect_err(|e| {
                    tracing::warn!("claude launch s{sid}: failed to record the first prompt: {e}");
                    warning =
                        Some(tr.t_fmt("claude.first_prompt.record_failed_start", &e.to_string()));
                })
                .is_ok(),
            None => true,
        };
        if recorded {
            record_launch_prompt(host, sid, task.is_some());
            match launch_text(
                &launcher,
                &launch,
                task.as_deref(),
                sid,
                &session_id,
                profile_file.as_deref(),
                permission_mode.as_deref(),
                tr,
            ) {
                Ok((text, prompt_file)) => {
                    let sent = host.call(
                        "surface.send",
                        json!({ "surface_id": sid, "text": format!("{text}\r") }),
                    );
                    if let Some((file, _)) = prompt_file {
                        match &sent {
                            Err(e) if line_not_sent(e) => drop(file),
                            _ => file.hand_over(),
                        }
                    }
                    if let Err(e) = sent {
                        tracing::warn!("surface.send (launch) failed: {e}");
                    }
                }
                Err(e) => {
                    tracing::warn!("claude launch s{sid}: {}", e.message);
                    warning = Some(e.message);
                }
            }
        }

        crate::retrack::enable_and_record(host, scanner, sid, ScanTarget::TopLevel);
        crate::stop_pairing::record_settings_file(host, sid, profile_file.as_deref());
    }

    let mut out = serde_json::Map::new();
    out.insert("workspace_id".into(), json!(workspace_id));
    out.insert("workspace_name".into(), json!(workspace_name));
    out.insert("surface_id".into(), json!(surface_id));
    if let Some(warning) = warning {
        crate::first_prompt::append_warning(&mut out, &warning);
    }
    Ok(Value::Object(out))
}

/// 줄이 읽을 파일과 줄에 넣은 경로.
type PromptHandOff = (tasty_plugin_agent_common::prompt_file::PromptFile, String);

/// launch 가 셸에 보낼 줄(끝 CR 없음)과 그 줄이 읽을 프롬프트 파일. helper 줄이면 작업을 줄에 넣지 않고
/// 파일로 넘긴다(바이트 그대로, 끝 줄바꿈도 지우지 않는다). 지금 줄이면 [`build_launch_command`]의 줄이다.
#[allow(clippy::too_many_arguments)]
fn launch_text(
    launcher: &crate::account_run::resolve::Launcher,
    launch: &LaunchCommand,
    task: Option<&str>,
    surface_id: u32,
    session_id: &str,
    profile_file: Option<&str>,
    permission_mode: Option<&str>,
    tr: &Translator,
) -> Result<(String, Option<PromptHandOff>), IpcMethodError> {
    use crate::account_run::line::{ClaudeArgs, PromptArg, RunLine, Session};
    use crate::account_run::resolve::Launcher;

    let Launcher::Helper { program, account } = launcher else {
        return Ok((launch.text.clone(), None));
    };
    let deferred = launch
        .plan
        .as_ref()
        .and_then(FirstPromptPlan::text)
        .is_some();
    let prompt_file = task
        .filter(|_| !deferred)
        .map(|t| crate::prompt_files::create(surface_id, session_id, t, tr))
        .transpose()?;
    let line = RunLine {
        helper: program.clone(),
        account: account.clone(),
        spawn: None,
        disable_1m_context: None,
        prompt: prompt_file.as_ref().map(|(_, path)| PromptArg {
            path: path.clone(),
            trim_trailing_newlines: false,
        }),
        claude_args: ClaudeArgs {
            session: deferred.then(|| Session::New(session_id.to_owned())),
            settings: profile_file.map(String::from),
            permission_mode: permission_mode.map(String::from),
            options: Default::default(),
        }
        .to_vec(),
    };
    Ok((render_run_line(&line, tr)?, prompt_file))
}

/// launch 가 셸에 보낼 실행 명령과 그 첫 프롬프트 결정.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LaunchCommand {
    /// 끝 CR 을 붙이기 전의 명령.
    pub text: String,
    /// 작업이 있을 때의 결정. 세션 시작 뒤 보낼 텍스트와 경고를 함께 정한다.
    pub plan: Option<FirstPromptPlan>,
}

/// settings 경로·권한 모드를 붙이고, 작업은 그 뒤에 `--`와 함께 Claude의 첫 프롬프트 위치 인자로
/// 넣은 실행 명령을 만든다. `--`가 있어야 `-`로 시작하는 작업을 Claude가 옵션으로 읽지 않는다.
/// 짧은 한 단어 작업은 실행 줄에 넣지 않고 `--session-id` 를 붙여, 그 세션의 SessionStart 뒤 보낸다
/// ([`FirstPromptPlan::decide`]). `hook` 은 그 판단에 쓰는 SessionStart 훅 설치 판정이다.
/// 빈 작업은 작업이 없는 것과 같은 명령이 된다.
pub(crate) fn build_launch_command(
    task: Option<&str>,
    profile_file: Option<&str>,
    permission_mode: Option<&str>,
    session_id: &str,
    hook: impl FnOnce() -> crate::first_prompt::HookState,
) -> LaunchCommand {
    let task = task.filter(|t| !t.is_empty());
    let plan = task.map(|t| FirstPromptPlan::decide(t, hook));
    let mut cmd = "claude".to_string();
    if plan.as_ref().and_then(FirstPromptPlan::text).is_some() {
        cmd.push_str(&format!(" --session-id {session_id}"));
    }
    if let Some(path) = profile_file {
        cmd.push_str(&format!(
            " --settings {}",
            crate::session_options::quote_path(path)
        ));
    }
    cmd.push_str(&permission_mode_flag(permission_mode));
    if let Some(t) = task
        && plan.as_ref().and_then(FirstPromptPlan::text).is_none()
    {
        let escaped = crate::session_options::posix_single_quote(t);
        cmd.push_str(&format!(" -- {escaped}"));
    }
    LaunchCommand { text: cmd, plan }
}

/// 호스트 terminal.respawn으로 자식을 준비한 뒤 Claude 실행 명령을 보낸다.
/// 같은 surface id를 다시 쓰므로 오류 감시의 중복 알림 상태도 초기화한다.
pub(crate) fn handle_respawn<H: HostCall>(
    scanner: &Arc<Mutex<ErrorScanner>>,
    returns: &Returns,
    host: &H,
    params: &Value,
    data_dir: Option<&Path>,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let target = require_parent(host, returns, params, tr)?;
    let child_index = require_child_index(params, tr)?;
    let prompt = params
        .get("prompt")
        .and_then(|v| v.as_str())
        .map(String::from);
    let profile_file = resolve_profile_file_param(data_dir, params, tr)?;
    let permission_mode = resolve_permission_mode(host, params, profile_file.as_deref(), tr)?;
    let launcher = respawn_launcher(host, &target, child_index, data_dir, params, tr)?;
    let registered_at = crate::error_scan::idle::At::now();

    // 호스트가 cwd에 따른 PTY 교체와 자식 메타데이터·idle 상태를 처리한다.
    let mut rp = forward(params, &["cwd", "role", "nickname"]);
    returns.insert_parent(host, &target, params, &mut rp, "surface", None, tr)?;
    rp.insert("child".into(), json!(child_index));
    let (_, child_surface_id) = create_child(
        returns,
        host,
        "terminal.respawn",
        rp,
        &target,
        prompt.is_some(),
        tr,
    )?;

    let warning = start_claude_in_surface(
        host,
        child_surface_id,
        prompt.as_deref(),
        profile_file.as_deref(),
        permission_mode.as_deref(),
        launcher,
        tr,
    );

    // 재실행 뒤 같은 오류도 알릴 수 있도록 중복 기록을 지운다.
    crate::retrack::enable_and_record(host, scanner, child_surface_id, ScanTarget::Child);
    crate::error_scan::lock_scanner(scanner).reset_dedupe(child_surface_id);
    crate::idle_check::after_respawn(
        scanner,
        host,
        &target,
        child_surface_id,
        prompt.is_some(),
        registered_at,
    );

    let mut out = serde_json::Map::new();
    out.insert("child_surface_id".into(), json!(child_surface_id));
    out.insert("child_index".into(), json!(child_index));
    describe_parent(&target, &mut out);
    if let Some(warning) = warning {
        crate::first_prompt::append_warning(&mut out, &warning);
    }
    Ok(Value::Object(out))
}

/// 자식 인덱스를 surface id로 바꿔 같은 reboot 경로로 프로필을 적용한다.
/// 재시작 중복 검사도 공유한다. 부모가 아닌 자식을 재시작하고 부모에게 완료 알림을 등록한다.
pub(crate) fn handle_child_profile<H: crate::reboot::RebootHost>(
    inflight: &Arc<Mutex<HashSet<u32>>>,
    host: &H,
    params: &Value,
    data_dir: Option<&Path>,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let parent_surface_id = require_target_surface(params, tr)?;
    // child는 필수이며 생략을 호출자 자신으로 해석하지 않는다.
    let child_index = require_child_index(params, tr)?;
    let child_surface_id = resolve_child_surface_id(host, parent_surface_id, child_index, tr)?;

    let resp = reboot_surface(inflight, host, child_surface_id, params, data_dir, tr)?;

    // 재기동의 세션 종료·시작은 활동이 아니므로 다음 활동 뒤의 턴 종료만 완료로 센다.
    let done_from = crate::notifications::next_activity_threshold(host, child_surface_id);
    register_notify_hooks(
        host,
        parent_surface_id,
        child_surface_id,
        "child-profile",
        Some(Threshold::once(done_from)),
    );

    Ok(json!({
        "child_surface_id": child_surface_id,
        "child_index": child_index,
        "parent_surface_id": parent_surface_id,
        "session_id": resp.get("session_id").cloned().unwrap_or(Value::Null),
        "reboot_in_secs": resp.get("reboot_in_secs").cloned().unwrap_or(Value::Null),
    }))
}

/// 자식 surface에서 Claude를 실행한다. 위치와 관측용 agent id를 환경 변수로 전달하고,
/// 세션 토큰 발급이 성공했으면 인증 토큰도 붙인다. 응답에 붙일 경고를 돌려준다. 실행하지 못한 사유도 경고다.
pub(crate) fn start_claude_in_surface<H: HostCall>(
    host: &H,
    surface_id: u32,
    prompt: Option<&str>,
    profile_file: Option<&str>,
    permission_mode: Option<&str>,
    launcher: crate::account_run::resolve::Launcher,
    tr: &Translator,
) -> Option<String> {
    match start_claude_with_options(
        host,
        surface_id,
        prompt,
        profile_file,
        permission_mode,
        &crate::session_options::SessionOptions::default(),
        launcher,
        tr,
    ) {
        Ok(started) => started.warning,
        Err(e) => {
            tracing::warn!("claude start failed: {}", e.message);
            Some(e.message)
        }
    }
}

/// Claude 실행 명령을 보낸 결과.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct StartOutcome {
    /// 응답에 붙일 경고. 짧은 한 단어 첫 프롬프트를 훅이 없어 위치 인자로 넘긴 경우다.
    pub warning: Option<String>,
}

/// 짧은 한 단어 첫 프롬프트는 실행 줄에 넣지 않고 세션 시작 뒤 보낸다([`FirstPromptPlan::decide`]).
/// 그 기록을 쓰지 못하면 실행 명령을 보내지 않고 오류로 돌려준다.
///
/// `launcher`가 helper면 그 계정의 helper 줄을 보낸다([`crate::account_run`]). 계정은 호출자가 surface를
/// 만들기 전에 정한다([`account_launcher`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn start_claude_with_options<H: HostCall>(
    host: &H,
    surface_id: u32,
    prompt: Option<&str>,
    profile_file: Option<&str>,
    permission_mode: Option<&str>,
    options: &crate::session_options::SessionOptions,
    launcher: crate::account_run::resolve::Launcher,
    tr: &Translator,
) -> Result<StartOutcome, IpcMethodError> {
    use crate::account_run::line::{ClaudeArgs, PromptArg, RunLine, Session, SpawnEnv};
    use crate::account_run::resolve::Launcher;

    let session_id = uuid::Uuid::new_v4().to_string();
    let plan = prompt.map(|p| {
        FirstPromptPlan::decide(crate::first_prompt::spawn_text(p), || {
            crate::install::session_start_hook_state(profile_file, tr)
        })
    });
    // 위치 인자로 넘길 프롬프트. 세션 시작 뒤 보내는 프롬프트는 실행 줄에 넣지 않는다.
    let positional = prompt.filter(|_| plan.as_ref().and_then(FirstPromptPlan::text).is_none());
    // 파일을 준비한 뒤에 이 실행의 세션을 surface에 적고 토큰을 발급한다. 쓰지 못하면 줄을 보내지 않으므로,
    // 뜨지 않을 세션을 기다리는 기록을 남기지 않는다. 아래 기록이 실패해 돌아가면 값이 놓이면서 파일이 지워진다.
    let prompt_file = positional
        .map(|p| crate::prompt_files::create(surface_id, &session_id, p, tr))
        .transpose()?;
    let agent_id = format!("claude_s{surface_id}");
    // helper 줄은 기록 전에 한 번 만들어 본다. 넣을 수 없는 값(제어 문자)이 있으면 기록 없이 끝난다.
    let mut run_line = match launcher {
        Launcher::Direct => None,
        Launcher::Helper { program, account } => {
            let line = RunLine {
                helper: program,
                account,
                disable_1m_context: options.disable_1m_context(),
                spawn: Some(SpawnEnv {
                    surface_id,
                    agent_id: agent_id.clone(),
                    token_file: None,
                }),
                prompt: prompt_file.as_ref().map(|(_, path)| PromptArg {
                    path: path.clone(),
                    trim_trailing_newlines: true,
                }),
                claude_args: ClaudeArgs {
                    session: Some(Session::New(session_id.clone())),
                    settings: profile_file.map(String::from),
                    permission_mode: permission_mode.map(String::from),
                    options: options.clone(),
                }
                .to_vec(),
            };
            render_run_line(&line, tr)?;
            Some(line)
        }
    };
    options.record(host, surface_id, &session_id)?;
    // Stop 이 부착 게이트 수를 셀 수 있도록 붙인 settings 경로를 남긴다.
    crate::stop_pairing::record_settings_file(host, surface_id, profile_file);
    // SessionStart 가 읽으므로 실행 명령보다 먼저 쓴다.
    if let Some(text) = plan.as_ref().and_then(FirstPromptPlan::text) {
        crate::first_prompt::record_pending(host, surface_id, &session_id, text).map_err(|e| {
            IpcMethodError::new(tr.t_fmt("claude.first_prompt.record_failed_start", &e.to_string()))
        })?;
    }
    record_launch_prompt(host, surface_id, prompt.is_some());
    let session_token = issue_session_token(host, &agent_id);
    let mut token_file = None;
    let text = match run_line.as_mut() {
        Some(line) => {
            // 토큰은 줄에 넣지 않고 한 번 쓰는 파일로 helper에 넘긴다. 파일을 만들지 못하면 토큰 발급에
            // 실패했을 때처럼 토큰 없이 실행한다.
            token_file = session_token.as_deref().and_then(|token| {
                crate::prompt_files::create_token(surface_id, &session_id, token, tr)
                    .inspect_err(|e| {
                        tracing::warn!("claude s{surface_id}: session token file: {}", e.message)
                    })
                    .ok()
            });
            if let Some(spawn) = line.spawn.as_mut() {
                spawn.token_file = token_file.as_ref().map(|(_, path)| path.clone());
            }
            format!("{}\r", render_run_line(line, tr)?)
        }
        None => {
            let agent_prefix = match session_token {
                Some(tok) => format!(
                    "TASTY_SURFACE_ID={surface_id} TASTY_AGENT_ID={agent_id} TASTY_SESSION_TOKEN={tok} "
                ),
                None => format!("TASTY_SURFACE_ID={surface_id} TASTY_AGENT_ID={agent_id} "),
            };
            let agent_prefix = format!("{agent_prefix}{}", options.env_prefix());
            // Invocation flags go before the positional prompt (which may itself start with '-').
            let flags = format!(" --session-id {session_id}{}", options.flags());
            match &prompt_file {
                Some((_, path)) => claude_launch_command_with_prompt(
                    &agent_prefix,
                    &flags,
                    path,
                    profile_file,
                    permission_mode,
                ),
                None => {
                    let settings_flag = match profile_file {
                        Some(path) => {
                            format!(" --settings {}", crate::session_options::quote_path(path))
                        }
                        None => String::new(),
                    };
                    format!(
                        "{agent_prefix}claude{flags}{settings_flag}{}\r",
                        permission_mode_flag(permission_mode)
                    )
                }
            }
        }
    };

    let sent = host.call(
        "surface.send",
        json!({ "surface_id": surface_id, "text": text }),
    );
    for (file, _) in prompt_file.into_iter().chain(token_file) {
        match &sent {
            // 줄이 가지 않았으니 읽을 셸이 없다. 값이 놓이면서 파일이 지워진다.
            Err(e) if line_not_sent(e) => drop(file),
            // 줄이 갔거나 갔는지 모른다. 셸(helper)이 읽고 지운다.
            _ => file.hand_over(),
        }
    }
    sent.map_err(IpcMethodError::from)?;
    Ok(StartOutcome {
        warning: plan.and_then(|p| p.warning(tr)),
    })
}

/// 새로 띄우는 Claude의 계정. 계정 기능이 꺼져 있으면(플러그인 데이터 폴더 없음) 지금 줄을 쓴다.
/// 정하지 못하면 알림 1건과 오류다. 호출자는 surface를 만들기 전에 불러 빈 surface를 남기지 않는다.
pub(crate) fn account_launcher<H: HostCall>(
    host: &H,
    data_dir: Option<&Path>,
    params: &Value,
    tr: &Translator,
) -> Result<crate::account_run::resolve::Launcher, IpcMethodError> {
    crate::account_run::resolve::launcher(
        host,
        None,
        data_dir,
        account_param(params),
        crate::account_run::resolve::Fallback::Default,
        tr,
    )
}

/// 요청의 `--account` 값.
pub(crate) fn account_param(params: &Value) -> Option<&str> {
    params.get("account").and_then(Value::as_str)
}

/// respawn이 다시 쓰는 자식 surface. 인자 없는 respawn은 그 surface의 마지막 관리 실행 계정을 잇는다.
/// 호스트가 PTY를 바꿔도 같은 값을 쓰도록 respawn 전에 읽는다. 자식을 찾지 못하면 기록이 없는 것이다
/// (respawn 자체가 그 자식이 없다고 거절한다).
fn respawn_launcher<H: HostCall>(
    host: &H,
    target: &ParentTarget,
    child_index: u32,
    data_dir: Option<&Path>,
    params: &Value,
    tr: &Translator,
) -> Result<crate::account_run::resolve::Launcher, IpcMethodError> {
    use crate::account_run::resolve::{Fallback, launcher};
    let explicit = account_param(params).filter(|v| !v.is_empty());
    let recorded = if explicit.is_none() && data_dir.is_some() {
        let mut request = serde_json::Map::new();
        target.insert(&mut request, "surface");
        let children = host
            .call("terminal.children", Value::Object(request))
            .map_err(IpcMethodError::from)?;
        children
            .get("children")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|c| c.get("index").and_then(Value::as_u64) == Some(u64::from(child_index)))
            .and_then(|c| c.get("surface_id").and_then(Value::as_u64))
            .and_then(|v| u32::try_from(v).ok())
            .and_then(|sid| crate::account_run::meta::read_last_account(host, sid))
    } else {
        None
    };
    launcher(
        host,
        None,
        data_dir,
        explicit,
        Fallback::Recorded(recorded),
        tr,
    )
}

/// helper 줄을 만든다. 넣을 수 없는 값이 있으면 그 옵션 이름을 담은 오류다.
fn render_run_line(
    line: &crate::account_run::line::RunLine,
    tr: &Translator,
) -> Result<String, IpcMethodError> {
    line.render()
        .map_err(|e| IpcMethodError::new(tr.t_fmt("claude.accounts.line_invalid", &e.what)))
}

/// 프롬프트를 실어 실행하는지 기록한다. SessionStart 가 이 표시로 시작 상태를 정한다.
fn record_launch_prompt<H: HostCall>(host: &H, surface_id: u32, with_prompt: bool) {
    let key = crate::session_start::LAUNCH_PROMPT_META_KEY;
    let result = if with_prompt {
        host.call(
            "surface.meta.set",
            json!({ "surface_id": surface_id, "key": key, "value": "1" }),
        )
    } else {
        host.call(
            "surface.meta.unset",
            json!({ "surface_id": surface_id, "key": key }),
        )
    };
    if let Err(e) = result {
        tracing::warn!("claude s{surface_id}: failed to record the launch prompt mark: {e}");
    }
}

/// 프롬프트 파일을 읽어 `--` 뒤 위치 인자로 넘기고, 읽은 직후 그 파일을 지우는 POSIX 셸 실행 줄을 만든다.
///
/// - `touch -c`는 파일의 mtime만 새로 한다. 쓴 지 오래된 뒤에 실행되는 줄에서 두 읽기 사이에 TTL 정리가
///   파일을 지울 틈을 줄인다. 정리가 옛 mtime을 이미 읽은 뒤면 막지 못한다. 실패해도 줄을 막지 않는다.
/// - 첫 `cat`이 실행 여부를 정한다. 파일을 읽지 못하면 그 오류가 터미널에 보이고 Claude를 띄우지 않는다.
/// - 인자의 명령 치환이 파일을 다시 읽고 지운다. 지우는 명령의 표준 출력은 버려 프롬프트에 섞이지 않고,
///   지우기에 실패해도 Claude는 뜬다.
///
/// 셸 변수·중괄호·서브셸을 쓰지 않는다. Claude는 대화형 셸이 직접 띄우는 마지막 명령이라 줄의 종료 상태가
/// Claude의 것이고 셸의 alias·함수 `claude`도 그대로 풀린다. settings·권한 모드는 본문 앞에 두고, 본문은
/// `--` 뒤에 둔다. `--`가 있어야 `-`로 시작하는 프롬프트를 Claude가 옵션으로 읽지 않는다.
/// `flags`는 `claude` 바로 뒤에 붙는 실행 플래그다. `prompt_path`는 [`crate::prompt_files::create`]가 돌려준
/// 경로다.
fn claude_launch_command_with_prompt(
    agent_prefix: &str,
    flags: &str,
    prompt_path: &str,
    profile_file: Option<&str>,
    permission_mode: Option<&str>,
) -> String {
    let settings_flag = match profile_file {
        Some(path) => format!("--settings {} ", crate::session_options::quote_path(path)),
        None => String::new(),
    };
    let mode_flag = match permission_mode {
        Some(m) => format!("--permission-mode {m} "),
        None => String::new(),
    };
    let file = crate::session_options::posix_single_quote(prompt_path);
    format!(
        "touch -c -- {file} 2>/dev/null || true; cat -- {file} >/dev/null && \
         {agent_prefix}claude{flags} {settings_flag}{mode_flag}\
         -- \"$(cat -- {file} && rm -f -- {file} >/dev/null)\"\r"
    )
}

/// 자식의 세션 토큰을 발급한다. 실패하면 새 토큰 없이 실행하도록 None을 반환한다.
/// 일반 권한 일곱 개와 세 에이전트 namespace(claude·codex·pi) 호출 권한을 준다. 플러그인 호출자가
/// 발급하는 권한은 호스트가 제한하지 않으므로 플러그인이 이 권한을 따로 갖지 않아도 넘길 수 있다.
pub(crate) fn issue_session_token<H: HostCall>(host: &H, agent_id: &str) -> Option<String> {
    let resp = match host.call(
        "session.issue",
        json!({
            "agent_id": agent_id,
            "permissions": [
                "surface.read",
                "surface.write",
                "terminal.write",
                "terminal.read",
                "notification",
                "telemetry",
                "agent",
                "ipc.invoke:claude",
                "ipc.invoke:codex",
                "ipc.invoke:pi",
            ],
        }),
    ) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("session.issue failed for child {agent_id}: {e}");
            return None;
        }
    };
    let token = resp.get("token").and_then(|v| v.as_str()).map(String::from);
    if token.is_none() {
        tracing::warn!("session.issue returned no 'token' field for child {agent_id}");
    }
    token
}

/// terminal.spawn으로 자식 surface를 만든 뒤 Claude 명령을 보내고 오류 감시에 등록한다.
/// 인덱스·탭·페인·점유 상태는 호스트가 관리한다.
pub(crate) fn handle_spawn<H: HostCall>(
    scanner: &Arc<Mutex<ErrorScanner>>,
    returns: &Returns,
    host: &H,
    params: &Value,
    data_dir: Option<&Path>,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    if let Some(origin) = AttachOrigin::of(params) {
        return crate::remote::serve_spawn(
            scanner, returns, host, params, &origin, None, data_dir, tr,
        );
    }
    let options = crate::session_options::SessionOptions::parse(params, tr)?;
    // 호출자가 준 외부 부모. surface 가 없는 부모라 부모에게 알리는 훅과 체크를 걸지 않는다.
    let external = external_parent(params, tr)?;
    let target = match &external {
        Some(_) => match parent_target(host, params, tr)? {
            ParentTarget::Legacy(None) => ParentTarget::Legacy(None),
            _ => {
                return Err(IpcMethodError::invalid_params(
                    tr.t("claude.params.parent_conflict"),
                ));
            }
        },
        None => require_parent(host, returns, params, tr)?,
    };
    let registered_at = crate::error_scan::idle::At::now();
    let with_prompt = params.get("prompt").and_then(|v| v.as_str()).is_some();
    if let Some(anchor) = crate::remote::spawn_anchor(host, params, tr)? {
        if external.is_some() {
            return Err(IpcMethodError::invalid_params(
                tr.t("claude.params.parent_external_remote"),
            ));
        }
        let out = crate::remote::spawn(returns, host, params, &target, anchor, tr)?;
        // 결과불명으로 늦게 묶이는 자식(late_spawn)에는 체크를 걸지 않는다. 응답에 자식이 있을 때만 건다.
        if let Some(child) = out
            .get("child_surface_id")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok())
        {
            crate::idle_check::register_for_child(
                scanner,
                host,
                &target,
                child,
                with_prompt,
                crate::error_scan::idle::Origin::Spawn,
                registered_at,
            );
        }
        return Ok(out);
    }
    let prompt = params
        .get("prompt")
        .and_then(|v| v.as_str())
        .map(String::from);
    let profile_file = resolve_profile_file_param(data_dir, params, tr)?;
    let permission_mode = resolve_permission_mode(host, params, profile_file.as_deref(), tr)?;
    let launcher = account_launcher(host, data_dir, params, tr)?;

    let mut sp = forward(params, &["workspace", "pane", "cwd", "role", "nickname"]);
    target.insert(&mut sp, "parent");
    if let Some(key) = &external {
        sp.insert("parent_external".into(), json!(key));
    }
    let (resp, child_surface_id) = create_child(
        returns,
        host,
        "terminal.spawn",
        sp,
        &target,
        prompt.is_some(),
        tr,
    )?;

    let started = start_claude_with_options(
        host,
        child_surface_id,
        prompt.as_deref(),
        profile_file.as_deref(),
        permission_mode.as_deref(),
        &options,
        launcher,
        tr,
    )?;

    // 자식 관계로 추적해 surface가 남는 release도 정리할 수 있게 한다.
    crate::retrack::enable_and_record(host, scanner, child_surface_id, ScanTarget::Child);

    // 호스트 응답에 부모를 추가하고 나머지 필드는 그대로 전달한다.
    let mut out = resp;
    if let Some(obj) = out.as_object_mut() {
        describe_parent(&target, obj);
        if let Some(key) = &external {
            obj.insert("parent_external".into(), json!(key));
        }
        obj.insert("requested_session_options".into(), options.json());
    }

    // 자식 수 경고는 생성 성공을 바꾸지 않는다. 자식 수 집계는 물리 부모 surface 로만 조회한다.
    if let Some(parent_surface_id) = parent_surface(&target)
        && let Some(warning) = compute_spawn_warning(host, parent_surface_id, tr)
        && let Some(obj) = out.as_object_mut()
    {
        crate::first_prompt::append_warning(obj, &warning);
    }
    if let Some(warning) = started.warning
        && let Some(obj) = out.as_object_mut()
    {
        crate::first_prompt::append_warning(obj, &warning);
    }

    // 부모가 자식 상태 전환을 알 수 있도록 완료 훅을 등록한다. Codex 부모는 확정된 턴 결과를 받으므로 등록하지 않는다.
    if let ParentTarget::Legacy(Some(parent_surface_id)) = target {
        let done_from = crate::notifications::next_activity_threshold(host, child_surface_id);
        register_notify_hooks(
            host,
            parent_surface_id,
            child_surface_id,
            "spawn",
            Some(Threshold::once(done_from)),
        );
    }
    crate::idle_check::register_for_child(
        scanner,
        host,
        &target,
        child_surface_id,
        with_prompt,
        crate::error_scan::idle::Origin::Spawn,
        registered_at,
    );

    Ok(out)
}

/// 공용 자식 상태 집계로 생성 후 경고를 만든다. 조회 실패는 경고 생략으로 처리한다.
fn compute_spawn_warning<H: HostCall>(
    host: &H,
    parent_surface_id: u32,
    tr: &Translator,
) -> Option<String> {
    let c = spawn_census(host, parent_surface_id)?;
    build_spawn_warning(tr, c.total, &c.idle, &c.stale, c.threshold)
}

/// idle과 confirmed stale을 별도로 안내한다.
/// 전자는 완료 보고가 있고 후자는 보고 없이 전경이 셸로 돌아온 상태다.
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
    let mut msg = tr.t_args(
        "claude.spawn.warning_threshold",
        &[&total.to_string(), &threshold.to_string()],
    );
    if !idle_indices.is_empty() {
        msg.push_str(&tr.t_fmt(
            "claude.spawn.warning_idle_children",
            &join_indices(idle_indices),
        ));
    }
    if !stale_indices.is_empty() {
        msg.push_str(&tr.t_fmt(
            "claude.spawn.warning_stale_children",
            &join_indices(stale_indices),
        ));
    }
    Some(msg)
}

/// 자식 surface 의 parent 를 조회 — 호스트 `terminal.parent` 로 위임.
pub(crate) fn handle_parent(
    host: &HostHandle,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let surface = require_target_surface(params, tr)?;
    host_call(host, "terminal.parent", json!({ "surface": surface }))
}

/// 완료 전략은 자기 namespace의 메서드를 사용해야 하므로 terminal.state를 claude.state로 제공한다.
pub(crate) fn handle_state(
    host: &HostHandle,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let surface = require_target_surface(params, tr)?;
    host_call(host, "terminal.state", json!({ "surface": surface }))
}

#[cfg(test)]
// 테스트의 정리 작업에서 결과를 의도적으로 무시한다.
#[allow(clippy::let_underscore_must_use)]
mod tests {
    use super::*;

    /// 어느 대상 키로 입력해도 호스트 params의 surface에 전달돼야 한다.
    #[test]
    fn the_target_surface_reaches_the_host_under_either_name() {
        let tr = test_translator();
        for params in [json!({ "surface": 7 }), json!({ "surface_id": 7 })] {
            let mut out = serde_json::Map::new();
            put_target_surface(&mut out, &params, &tr).expect("두 대상 키를 모두 받아야 한다");
            assert_eq!(
                out.get("surface"),
                Some(&json!(7)),
                "{params} 에서 대상이 호스트로 안 실렸다 — 유일-parent 폴백에 떨어진다"
            );
        }
    }

    /// 대상을 생략한 요청에는 값을 넣지 않아 호스트의 기본 대상 선택을 유지한다.
    #[test]
    fn no_target_named_stays_no_target_sent() {
        let tr = test_translator();
        let mut out = serde_json::Map::new();
        put_target_surface(&mut out, &json!({ "child_index": 0 }), &tr).expect("없어도 성공");
        assert!(
            out.is_empty(),
            "대상을 안 준 호출에 값을 지어냈다 — 폴백이 사라진다: {out:?}"
        );
    }

    /// 두 대상 키가 서로 다르면 거절한다.
    #[test]
    fn two_names_with_different_values_are_refused_not_picked() {
        let tr = test_translator();
        let e = optional_target_surface(&json!({ "surface": 1, "surface_id": 2 }), &tr)
            .expect_err("서로 다른 두 대상을 조용히 하나로 고르면 안 된다");
        let msg = format!("{e:?}");
        assert!(
            msg.contains('1') && msg.contains('2'),
            "충돌한 두 값이 오류 안내에 없다: {msg}"
        );
        // 같은 값이면 부딪힌 것이 아니다.
        assert_eq!(
            optional_target_surface(&json!({ "surface": 3, "surface_id": 3 }), &tr).unwrap(),
            Some(3),
            "CLI 가 두 키를 같은 값으로 채워 보내는 형태를 막으면 안 된다"
        );
    }

    /// 실제 자원을 만들지 않고 누락·정상·형식 오류·범위 초과를 검사한다.
    #[test]
    fn required_u32_params_separate_absent_from_malformed_and_refuse_to_truncate() {
        let tr = test_translator();

        // ① 키 없음.
        assert!(require_target_surface(&json!({}), &tr).is_err());
        assert!(require_child_index(&json!({}), &tr).is_err());

        // ② 정상 — 경계값이 그대로 통과한다.
        assert_eq!(
            require_target_surface(&json!({ "surface_id": 0 }), &tr).unwrap(),
            0
        );
        assert_eq!(
            require_target_surface(&json!({ "surface_id": u32::MAX }), &tr).unwrap(),
            u32::MAX
        );

        // ③ 숫자가 아니다 — 거부하고, "missing" 이라고 답하지 않는다.
        let e = require_target_surface(&json!({ "surface_id": "conductor" }), &tr).unwrap_err();
        let m = format!("{e:?}");
        assert!(m.contains("32 bits"), "{m}");
        assert!(!m.contains("Missing"), "값이 왔는데 없다고 답한다: {m}");

        // 범위를 넘는 값을 잘라 다른 id로 해석해서는 안 된다.
        for over in [
            u64::from(u32::MAX) + 1,
            u64::from(u32::MAX) + 2,
            5_000_000_000,
        ] {
            assert!(
                require_target_surface(&json!({ "surface_id": over }), &tr).is_err(),
                "범위를 넘는 {over}를 거절해야 한다"
            );
            assert!(require_child_index(&json!({ "child_index": over }), &tr).is_err());
        }

        assert!(require_target_surface(&json!({ "surface_id": -1 }), &tr).is_err());
    }

    /// null도 인자 부재로 처리한다.
    #[test]
    fn a_null_slot_reads_as_absent_not_as_a_malformed_value() {
        let tr = test_translator();
        let e = require_target_surface(&json!({ "surface_id": Value::Null }), &tr).unwrap_err();
        assert!(format!("{e:?}").contains("Missing"), "{e:?}");
    }

    /// 실제 영어 카탈로그로 오류 안내를 검사한다.
    fn test_translator() -> Translator {
        let lang_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lang");
        Translator::load(&lang_dir, "en")
    }

    fn test_translator_for(code: &str) -> Translator {
        let lang_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lang");
        Translator::load(&lang_dir, code)
    }

    /// 잘못된 인자 이름을 내장 언어 모두에서 알려야 한다.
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
                "{locale}: 'surface_id' 가 틀렸는데 그 이름을 안 댄다 — {by_surface_id}"
            );
            assert!(
                !by_surface.contains("surface_id"),
                "{locale}: 'surface' 가 틀렸는데 'surface_id' 를 댄다 — {by_surface}"
            );
            assert_ne!(
                by_surface, by_surface_id,
                "{locale}: 두 키가 같은 문구를 받는다 — 어느 쪽이 틀렸는지 못 가른다"
            );
        }
    }

    #[test]
    fn build_spawn_warning_none_below_threshold() {
        let tr = test_translator();
        assert_eq!(build_spawn_warning(&tr, 3, &[], &[], 6.0), None);
    }

    #[test]
    fn build_spawn_warning_above_threshold_lists_idle_and_mentions_respawn() {
        let tr = test_translator();
        let w = build_spawn_warning(&tr, 7, &[2, 5], &[], 6.0).unwrap();
        assert!(w.contains("respawn"));
        assert!(w.contains('2') && w.contains('5'));
    }

    #[test]
    fn build_spawn_warning_above_threshold_no_idle_has_no_respawn_word() {
        let tr = test_translator();
        let w = build_spawn_warning(&tr, 7, &[], &[], 6.0).unwrap();
        assert!(!w.contains("respawn"));
    }

    #[test]
    fn build_spawn_warning_respects_custom_threshold() {
        let tr = test_translator();
        assert_eq!(build_spawn_warning(&tr, 3, &[], &[], 6.0), None);
        assert!(build_spawn_warning(&tr, 4, &[], &[], 3.0).is_some());
    }

    /// confirmed stale도 재실행 후보로 안내한다.
    #[test]
    fn build_spawn_warning_lists_stale_children_as_respawn_candidates() {
        let tr = test_translator();
        let w = build_spawn_warning(&tr, 7, &[], &[3], 6.0).unwrap();
        assert!(w.contains("respawn"), "{w}");
        assert!(w.contains('3'), "{w}");
    }

    /// 완료 보고가 없었던 stale을 idle과 같은 문구로 안내하지 않는다.
    #[test]
    fn build_spawn_warning_separates_stale_wording_from_idle() {
        let tr = test_translator();
        let idle_only = build_spawn_warning(&tr, 7, &[2], &[], 6.0).unwrap();
        let stale_only = build_spawn_warning(&tr, 7, &[], &[3], 6.0).unwrap();
        assert!(idle_only.contains("Idle children"), "{idle_only}");
        assert!(!stale_only.contains("Idle children"), "{stale_only}");
        assert!(
            stale_only.contains("never reported completion"),
            "{stale_only}"
        );

        let both = build_spawn_warning(&tr, 7, &[2], &[3], 6.0).unwrap();
        assert!(both.contains("Idle children"), "{both}");
        assert!(both.contains("never reported completion"), "{both}");
    }

    /// launch 조립 시험의 세션 id.
    const SID: &str = "00000000-0000-4000-8000-000000000001";

    fn installed() -> crate::first_prompt::HookState {
        crate::first_prompt::HookState::Installed
    }

    fn missing() -> crate::first_prompt::HookState {
        crate::first_prompt::HookState::Missing {
            problems: Vec::new(),
        }
    }

    /// SessionStart 훅이 설치된 컴퓨터의 launch 명령.
    fn launch_text(task: Option<&str>, profile: Option<&str>, mode: Option<&str>) -> String {
        build_launch_command(task, profile, mode, SID, installed).text
    }

    #[test]
    fn build_launch_command_no_task() {
        assert_eq!(launch_text(None, None, None), "claude");
    }

    /// 짧은 한 단어 작업은 실행 줄에 넣지 않고 세션 id 를 붙인다. 작업은 SessionStart 뒤 보낸다.
    #[test]
    fn build_launch_command_with_simple_task() {
        let cmd = build_launch_command(Some("fix"), None, None, SID, installed);
        assert_eq!(cmd.text, format!("claude --session-id {SID}"));
        assert_eq!(
            cmd.plan.as_ref().and_then(FirstPromptPlan::text),
            Some("fix")
        );
    }

    #[test]
    fn build_launch_command_with_spaces_gets_escaped() {
        assert_eq!(
            launch_text(Some("fix the bug"), None, None),
            "claude -- 'fix the bug'"
        );
    }

    /// Every OS gets the POSIX single-quote rule, whatever `MSYSTEM` the plugin inherited.
    #[test]
    fn build_launch_command_quotes_the_task_for_posix_shells() {
        assert_eq!(
            launch_text(Some("it's $HOME & !x; a|b"), None, None),
            r"claude -- 'it'\''s $HOME & '\!'x; a|b'"
        );
    }

    /// Linux·macOS keep the double-quoted path; Git Bash on Windows gets the POSIX single-quote
    /// rule, which leaves a path of plain characters bare.
    const PROFILE_ARG: &str = if cfg!(windows) {
        "/home/user/profile.json"
    } else {
        "\"/home/user/profile.json\""
    };

    #[test]
    fn build_launch_command_with_profile_appends_quoted_settings_path() {
        assert_eq!(
            launch_text(None, Some("/home/user/profile.json"), None),
            format!("claude --settings {PROFILE_ARG}")
        );
    }

    #[test]
    fn build_launch_command_with_task_and_profile_appends_both() {
        assert_eq!(
            launch_text(Some("fix"), Some("/home/user/profile.json"), None),
            format!("claude --session-id {SID} --settings {PROFILE_ARG}")
        );
    }

    #[test]
    fn build_launch_command_with_task_profile_and_mode_puts_flags_before_the_prompt() {
        assert_eq!(
            launch_text(
                Some("fix the bug"),
                Some("/home/user/profile.json"),
                Some("plan")
            ),
            format!("claude --settings {PROFILE_ARG} --permission-mode plan -- 'fix the bug'")
        );
    }

    /// Claude reads a word that starts with '-' as an option unless it comes after `--`. A short word
    /// is sent after the session starts; a task with a space stays after the separator.
    #[test]
    fn build_launch_command_keeps_a_task_that_looks_like_an_option_after_the_separator() {
        assert_eq!(
            launch_text(Some("-x"), None, None),
            format!("claude --session-id {SID}")
        );
        assert_eq!(
            launch_text(Some("--task x"), None, None),
            "claude -- '--task x'"
        );
        assert_eq!(
            build_launch_command(Some("-x"), None, None, SID, missing).text,
            "claude -- -x"
        );
    }

    #[test]
    fn build_launch_command_passes_the_task_text_unchanged() {
        let cmd = build_launch_command(Some("mcp"), None, None, SID, installed);
        assert_eq!(cmd.text, format!("claude --session-id {SID}"));
        assert_eq!(
            cmd.plan,
            Some(FirstPromptPlan::AfterSessionStart { text: "mcp".into() })
        );
    }

    /// 세션 시작 뒤 보내지 않는 작업은 기존 인용 규칙으로 `--` 뒤에 둔다.
    #[test]
    fn build_launch_command_keeps_the_positional_cases_quoted() {
        let thirty_three = "a".repeat(33);
        let emoji = "\u{1F600}".repeat(32);
        for (task, expected) in [
            ("!mcp", r"claude -- ''\!'mcp'".to_string()),
            (thirty_three.as_str(), format!("claude -- {thirty_three}")),
            ("mcp\n", "claude -- 'mcp\n'".to_string()),
            (emoji.as_str(), format!("claude -- '{emoji}'")),
            ("ab\u{15}cd", "claude -- 'ab\u{15}cd'".to_string()),
        ] {
            let cmd = build_launch_command(Some(task), None, None, SID, installed);
            assert_eq!(cmd.text, expected, "{task:?}");
            assert_eq!(
                cmd.plan,
                Some(FirstPromptPlan::Positional {
                    hooks_missing: None
                }),
                "{task:?}"
            );
        }
        for task in ["a".repeat(32), "가".repeat(32)] {
            assert_eq!(
                launch_text(Some(&task), None, None),
                format!("claude --session-id {SID}"),
                "{task:?}"
            );
        }
    }

    /// 훅이 없으면 짧은 한 단어도 지금처럼 위치 인자로 넘기고 경고를 남긴다.
    #[test]
    fn build_launch_command_without_the_hook_keeps_the_word_positional() {
        let cmd = build_launch_command(Some("fix"), None, None, SID, missing);
        assert_eq!(cmd.text, "claude -- fix");
        assert!(cmd.plan.unwrap().warning(&test_translator()).is_some());
    }

    #[test]
    fn build_launch_command_with_an_empty_task_matches_no_task() {
        assert_eq!(launch_text(Some(""), None, None), "claude");
        assert_eq!(
            launch_text(Some(""), Some("/home/user/profile.json"), Some("plan")),
            format!("claude --settings {PROFILE_ARG} --permission-mode plan")
        );
    }

    /// launch 가 부르는 호스트 호출을 순서대로 기록한다. 표지 기록이나 첫 프롬프트 기록을 실패시킬 수 있다.
    struct LaunchHost {
        calls: std::cell::RefCell<Vec<(String, Value)>>,
        fail_launch_mark: bool,
        fail_first_prompt: bool,
    }

    impl HostCall for LaunchHost {
        fn call(
            &self,
            method: &str,
            params: Value,
        ) -> Result<Value, tasty_plugin_sdk::PluginError> {
            let is_mark = method.starts_with("surface.meta.")
                && params["key"] == crate::session_start::LAUNCH_PROMPT_META_KEY;
            let is_first = method == "surface.meta.set"
                && params["key"] == crate::first_prompt::FIRST_PROMPT_META_KEY;
            self.calls.borrow_mut().push((method.to_string(), params));
            if (is_mark && self.fail_launch_mark) || (is_first && self.fail_first_prompt) {
                return Err(tasty_plugin_sdk::PluginError::HostCall {
                    method: method.to_string(),
                    message: "meta write refused".to_string(),
                    code: None,
                });
            }
            match method {
                "workspace.create" => Ok(json!({ "id": 5, "surface_id": 9 })),
                _ => Ok(json!({})),
            }
        }
    }

    fn launch_calls_with(
        params: Value,
        fail_launch_mark: bool,
        fail_first_prompt: bool,
    ) -> (Value, Vec<(String, Value)>) {
        let _settings = crate::install::test_settings::install_session_start_hook();
        let host = LaunchHost {
            calls: std::cell::RefCell::new(Vec::new()),
            fail_launch_mark,
            fail_first_prompt,
        };
        let scanner = Arc::new(Mutex::new(ErrorScanner::new()));
        let out = handle_launch(&scanner, &host, &params, None, &test_translator()).unwrap();
        (out, host.calls.into_inner())
    }

    fn launch_calls(params: Value, fail_launch_mark: bool) -> (Value, Vec<(String, Value)>) {
        launch_calls_with(params, fail_launch_mark, false)
    }

    /// 표지 기록과 명령 이외의 호출: 권한 기본값 조회, 워크스페이스 생성, 전송 뒤의 감시·settings 기록.
    fn expected_launch_calls(mark: (&str, Value), text: &str) -> Vec<(String, Value)> {
        let mut calls = vec![
            (
                "settings.get_plugin_setting".to_string(),
                json!({ "storage_key": "default_permission_mode" }),
            ),
            (
                "workspace.create".to_string(),
                json!({ "type": "terminal", "name": "claude" }),
            ),
            (mark.0.to_string(), mark.1),
            (
                "surface.send".to_string(),
                json!({ "surface_id": 9, "text": text }),
            ),
        ];
        calls.extend(launch_tail_calls());
        calls
    }

    /// 전송 여부와 상관없이 마지막에 오는 감시·settings 기록.
    fn launch_tail_calls() -> Vec<(String, Value)> {
        vec![
            (
                "surface.meta.set".to_string(),
                json!({ "surface_id": 9, "key": "claude-scan-target", "value": "top-level" }),
            ),
            (
                "surface.meta.unset".to_string(),
                json!({ "surface_id": 9, "key": "claude-settings-file" }),
            ),
            (
                "surface.meta.unset".to_string(),
                json!({ "surface_id": 9, "key": "claude-settings-session" }),
            ),
        ]
    }

    /// 짧은 한 단어 작업을 실은 launch 의 기대 호출. 첫 프롬프트 기록이 표지와 명령보다 앞이고, 명령에는 같은
    /// 세션 id 가 있다.
    fn assert_first_prompt_launch(calls: &[(String, Value)], task: &str) {
        let record = &calls[2];
        assert_eq!(record.0, "surface.meta.set");
        assert_eq!(record.1["key"], crate::first_prompt::FIRST_PROMPT_META_KEY);
        let value: Value = serde_json::from_str(record.1["value"].as_str().unwrap()).unwrap();
        let session = value["session"].as_str().unwrap().to_string();
        assert_eq!(
            value,
            json!({ "session": session, "state": "pending", "text": task })
        );
        let mut expected = expected_launch_calls(
            (
                "surface.meta.set",
                json!({ "surface_id": 9, "key": "claude-launch-prompt", "value": "1" }),
            ),
            &format!("claude --session-id {session}\r"),
        );
        expected.insert(2, record.clone());
        assert_eq!(calls, expected);
    }

    #[test]
    fn launch_with_a_task_marks_the_prompt_before_sending_the_command() {
        let (out, calls) = launch_calls(json!({ "task": "fix" }), false);
        assert_first_prompt_launch(&calls, "fix");
        assert_eq!(
            out,
            json!({ "workspace_id": 5, "workspace_name": "claude", "surface_id": 9 })
        );
    }

    /// 32자 한 단어도 세션 시작 뒤 보낸다. 공백 있는 작업은 지금처럼 위치 인자다.
    #[test]
    fn launch_sends_a_short_word_after_the_session_starts_and_keeps_others_positional() {
        let word = "a".repeat(32);
        let (_, calls) = launch_calls(json!({ "task": word }), false);
        assert_first_prompt_launch(&calls, &word);
        let (_, calls) = launch_calls(json!({ "task": "fix the bug" }), false);
        assert_eq!(
            calls,
            expected_launch_calls(
                (
                    "surface.meta.set",
                    json!({ "surface_id": 9, "key": "claude-launch-prompt", "value": "1" }),
                ),
                "claude -- 'fix the bug'\r",
            )
        );
    }

    #[test]
    fn launch_without_a_task_clears_the_prompt_mark() {
        let (_, calls) = launch_calls(json!({}), false);
        assert_eq!(
            calls,
            expected_launch_calls(
                (
                    "surface.meta.unset",
                    json!({ "surface_id": 9, "key": "claude-launch-prompt" }),
                ),
                "claude\r",
            )
        );
    }

    #[test]
    fn launch_with_an_empty_task_clears_the_prompt_mark() {
        let (_, calls) = launch_calls(json!({ "task": "" }), false);
        assert_eq!(
            calls,
            expected_launch_calls(
                (
                    "surface.meta.unset",
                    json!({ "surface_id": 9, "key": "claude-launch-prompt" }),
                ),
                "claude\r",
            )
        );
    }

    /// 표지 기록만 실패하면 지금처럼 명령을 보낸다. 첫 프롬프트 기록은 남아 SessionStart 가 보낸다.
    #[test]
    fn launch_still_sends_the_command_when_the_prompt_mark_fails() {
        let (out, calls) = launch_calls(json!({ "task": "fix" }), true);
        assert_first_prompt_launch(&calls, "fix");
        assert_eq!(
            out,
            json!({ "workspace_id": 5, "workspace_name": "claude", "surface_id": 9 })
        );
    }

    /// 첫 프롬프트를 기록하지 못하면 표지도 명령도 보내지 않고, 만든 surface 와 경고를 돌려준다.
    #[test]
    fn launch_does_not_start_claude_when_the_first_prompt_record_fails() {
        let (out, calls) = launch_calls_with(json!({ "task": "fix" }), false, true);
        assert_eq!(
            calls[2].1["key"],
            crate::first_prompt::FIRST_PROMPT_META_KEY
        );
        assert!(!calls.iter().any(|(m, _)| m == "surface.send"), "{calls:?}");
        assert!(
            !calls
                .iter()
                .any(|(_, p)| p["key"] == crate::session_start::LAUNCH_PROMPT_META_KEY),
            "{calls:?}"
        );
        let mut expected = calls[..3].to_vec();
        expected.extend(launch_tail_calls());
        assert_eq!(calls, expected);
        let refused = tasty_plugin_sdk::PluginError::HostCall {
            method: "surface.meta.set".to_string(),
            message: "meta write refused".to_string(),
            code: None,
        };
        assert_eq!(
            out,
            json!({
                "workspace_id": 5,
                "workspace_name": "claude",
                "surface_id": 9,
                "warning": test_translator()
                    .t_fmt("claude.first_prompt.record_failed_start", &refused.to_string()),
            })
        );
    }

    /// 훅이 없는 컴퓨터의 launch 는 짧은 한 단어도 위치 인자로 보내고 경고를 붙인다.
    #[test]
    fn launch_without_the_session_start_hook_warns_and_keeps_the_word_positional() {
        let host = LaunchHost {
            calls: std::cell::RefCell::new(Vec::new()),
            fail_launch_mark: false,
            fail_first_prompt: false,
        };
        let scanner = Arc::new(Mutex::new(ErrorScanner::new()));
        let out = handle_launch(
            &scanner,
            &host,
            &json!({ "task": "fix" }),
            None,
            &test_translator(),
        )
        .unwrap();
        assert_eq!(
            host.calls.into_inner(),
            expected_launch_calls(
                (
                    "surface.meta.set",
                    json!({ "surface_id": 9, "key": "claude-launch-prompt", "value": "1" }),
                ),
                "claude -- fix\r",
            )
        );
        assert_eq!(
            out,
            json!({
                "workspace_id": 5,
                "workspace_name": "claude",
                "surface_id": 9,
                "warning": test_translator().t("claude.first_prompt.hooks_missing"),
            })
        );
    }

    /// 권한 기본 설정만 반환하는 시험용 호스트.
    struct SettingHost(Option<&'static str>);

    impl HostCall for SettingHost {
        fn call(
            &self,
            method: &str,
            _params: Value,
        ) -> Result<Value, tasty_plugin_sdk::PluginError> {
            match (method, self.0) {
                ("settings.get_plugin_setting", Some(v)) => Ok(json!({ "value": v })),
                ("settings.get_plugin_setting", None) => Ok(json!({})),
                _ => Ok(json!({})),
            }
        }
    }

    #[test]
    fn build_launch_command_with_permission_mode_appends_flag() {
        assert_eq!(
            launch_text(None, None, Some("acceptEdits")),
            "claude --permission-mode acceptEdits"
        );
    }

    /// 두 플래그가 함께 오면 순서가 고정된다 — `--settings` 먼저, 정책이 뒤.
    #[test]
    fn build_launch_command_with_profile_and_permission_mode_fixes_order() {
        assert_eq!(
            launch_text(None, Some("/home/u/p.json"), Some("plan")),
            if cfg!(windows) {
                "claude --settings /home/u/p.json --permission-mode plan"
            } else {
                "claude --settings \"/home/u/p.json\" --permission-mode plan"
            }
        );
    }

    /// 프롬프트가 있는 실행 줄의 기대값. `head`는 환경 접두부터 `--` 앞까지, `file`은 인용한 경로다.
    fn prompt_line(head: &str, file: &str) -> String {
        format!(
            "touch -c -- {file} 2>/dev/null || true; cat -- {file} >/dev/null && \
             {head} -- \"$(cat -- {file} && rm -f -- {file} >/dev/null)\"\r"
        )
    }

    #[test]
    fn claude_launch_command_with_prompt_puts_mode_before_the_positional_prompt() {
        let out = claude_launch_command_with_prompt(
            "TASTY_SURFACE_ID=3 ",
            "",
            "/tmp/p.txt",
            None,
            Some("dontAsk"),
        );
        assert_eq!(
            out,
            prompt_line(
                "TASTY_SURFACE_ID=3 claude --permission-mode dontAsk",
                "/tmp/p.txt"
            )
        );
    }

    /// 실행 플래그는 `claude` 바로 뒤, settings와 권한 모드 앞에 붙는다.
    #[test]
    fn claude_launch_command_with_prompt_puts_the_invocation_flags_right_after_claude() {
        let out = claude_launch_command_with_prompt(
            "A=1 ",
            " --session-id sid --model x",
            "/tmp/p.txt",
            None,
            Some("plan"),
        );
        assert_eq!(
            out,
            prompt_line(
                "A=1 claude --session-id sid --model x --permission-mode plan",
                "/tmp/p.txt"
            )
        );
    }

    /// 경로는 POSIX 작은따옴표로 인용한다. Windows 경로의 역슬래시와 경로 안의 `'`가 그대로 간다.
    #[test]
    fn claude_launch_command_with_prompt_quotes_the_path() {
        for (path, quoted) in [
            ("/tmp/it's/p.txt", r"'/tmp/it'\''s/p.txt'"),
            (r"C:\Users\me\Temp\p.txt", r"'C:\Users\me\Temp\p.txt'"),
            ("/tmp/a b/p.txt", "'/tmp/a b/p.txt'"),
        ] {
            assert_eq!(
                claude_launch_command_with_prompt("", "", path, None, None),
                prompt_line("claude", quoted),
                "{path}"
            );
        }
    }

    /// `-`로 시작하는 프롬프트도 `--` 뒤 위치 인자로 넘기고, 파일에는 원문을 쓴다.
    #[test]
    fn claude_launch_command_with_prompt_puts_a_dash_prompt_after_the_separator() {
        let _prompts = crate::prompt_files::test_dir::scoped();
        for (surface, prompt) in [(940_004u32, "-x"), (940_005, "--task x")] {
            let (file, path) =
                crate::prompt_files::create(surface, "aa", prompt, &test_translator()).unwrap();
            let out = claude_launch_command_with_prompt("", "", &path, None, None);
            assert_eq!(
                out,
                prompt_line("claude", &crate::session_options::posix_single_quote(&path))
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), prompt);
            drop(file);
        }
    }

    #[test]
    fn resolve_permission_mode_defaults_to_no_flag() {
        // 인자와 플러그인 설정이 모두 없으면 Claude Code의 설정을 따른다.
        let host = SettingHost(None);
        assert_eq!(
            resolve_permission_mode(&host, &json!({}), None, &test_translator()).unwrap(),
            None
        );
    }

    #[test]
    fn resolve_permission_mode_takes_the_explicit_param() {
        let host = SettingHost(None);
        assert_eq!(
            resolve_permission_mode(
                &host,
                &json!({ "permission_mode": "plan" }),
                None,
                &test_translator()
            )
            .unwrap(),
            Some("plan".to_string())
        );
    }

    #[test]
    fn resolve_permission_mode_falls_back_to_the_plugin_setting() {
        let host = SettingHost(Some("acceptEdits"));
        assert_eq!(
            resolve_permission_mode(&host, &json!({}), None, &test_translator()).unwrap(),
            Some("acceptEdits".to_string())
        );
    }

    /// 호출별 params 가 설정 기본값을 이 호출에 한해 덮는다(docs/plugins/claude/index.md#승인-정책---permission-mode).
    #[test]
    fn explicit_param_overrides_the_plugin_setting() {
        let host = SettingHost(Some("acceptEdits"));
        assert_eq!(
            resolve_permission_mode(
                &host,
                &json!({ "permission_mode": "plan" }),
                None,
                &test_translator()
            )
            .unwrap(),
            Some("plan".to_string())
        );
    }

    /// `inherit` 은 "플래그를 안 붙인다" 와 같은 뜻이다.
    #[test]
    fn inherit_setting_means_no_flag() {
        let host = SettingHost(Some("inherit"));
        assert_eq!(
            resolve_permission_mode(&host, &json!({}), None, &test_translator()).unwrap(),
            None
        );
    }

    /// 권한 모드 저장값 하나를 돌려주고 받은 호출을 기록한다. `Err`면 조회가 실패한다.
    struct ModeHost {
        stored: Result<Option<Value>, String>,
        calls: std::cell::RefCell<Vec<String>>,
    }

    impl ModeHost {
        fn new(stored: Result<Option<Value>, String>) -> Self {
            Self {
                stored,
                calls: std::cell::RefCell::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.borrow().clone()
        }
    }

    impl HostCall for ModeHost {
        fn call(
            &self,
            method: &str,
            _params: Value,
        ) -> Result<Value, tasty_plugin_sdk::PluginError> {
            self.calls.borrow_mut().push(method.to_string());
            match &self.stored {
                Ok(Some(v)) => Ok(json!({ "value": v })),
                Ok(None) => Ok(json!({})),
                Err(message) => Err(host_refusal(message)),
            }
        }
    }

    fn host_refusal(message: &str) -> tasty_plugin_sdk::PluginError {
        tasty_plugin_sdk::PluginError::HostCall {
            method: "settings.get_plugin_setting".to_string(),
            message: message.to_string(),
            code: None,
        }
    }

    const STORED_CHOICES: &str =
        "acceptEdits, auto, bypassPermissions, manual, dontAsk, plan, inherit";

    /// 목록 밖 저장값은 무시하지 않고 설정 키·저장값·허용값·고치는 방법을 담은 오류로 끝낸다.
    #[test]
    fn an_unknown_stored_permission_mode_stops_the_launch_with_its_cause() {
        let host = SettingHost(Some("yolo"));
        let err = resolve_permission_mode(&host, &json!({}), None, &test_translator()).unwrap_err();
        assert_eq!(err.code, -32602);
        assert_eq!(
            err.message,
            format!(
                "invalid params: default_permission_mode is set to 'yolo', which Claude Code does not \
                 accept (expected one of: {STORED_CHOICES}). Change the setting or pass --permission-mode."
            )
        );
    }

    /// 호출별 유효값이 있으면 저장값을 읽지 않으므로 무효 저장값이 있어도 실행할 수 있다.
    #[test]
    fn an_explicit_mode_runs_even_when_the_stored_one_is_unknown() {
        let host = ModeHost::new(Ok(Some(json!("yolo"))));
        assert_eq!(
            resolve_permission_mode(
                &host,
                &json!({ "permission_mode": "plan" }),
                None,
                &test_translator()
            )
            .unwrap(),
            Some("plan".to_string())
        );
        assert!(host.calls().is_empty(), "{:?}", host.calls());
    }

    /// 저장값의 경계값. 실행 경로가 쓰는 정규화와 오류 문구를 함께 본다.
    #[test]
    fn stored_permission_mode_boundaries() {
        let tr = test_translator();
        let invalid = |value: &str| {
            format!(
                "invalid params: default_permission_mode is set to {value}, which Claude Code does not \
                 accept (expected one of: {STORED_CHOICES}). Change the setting or pass --permission-mode."
            )
        };
        type Stored = Result<Option<Value>, String>;
        type Expected<'a> = Result<Option<&'a str>, String>;
        let cases: Vec<(Stored, Expected<'_>)> = vec![
            (Ok(None), Ok(None)),
            (Ok(Some(Value::Null)), Ok(None)),
            (Ok(Some(json!(""))), Ok(None)),
            (Ok(Some(json!("inherit"))), Ok(None)),
            (Ok(Some(json!("plan"))), Ok(Some("plan"))),
            (
                Ok(Some(json!("bypassPermissions"))),
                Ok(Some("bypassPermissions")),
            ),
            (Ok(Some(json!("yolo"))), Err(invalid("'yolo'"))),
            (Ok(Some(json!("Plan"))), Err(invalid("'Plan'"))),
            (Ok(Some(json!(5))), Err(invalid("5"))),
            (Ok(Some(json!(true))), Err(invalid("true"))),
            (Ok(Some(json!(["plan"]))), Err(invalid("[\"plan\"]"))),
            // 자리표시자 모양의 값은 다시 치환되지 않는다.
            (Ok(Some(json!("{valid}"))), Err(invalid("'{valid}'"))),
            (Ok(Some(json!("{flag}"))), Err(invalid("'{flag}'"))),
            (Ok(Some(json!("{key}"))), Err(invalid("'{key}'"))),
        ];
        for (stored, expected) in cases {
            let host = ModeHost::new(stored.clone());
            let got = resolve_permission_mode(&host, &json!({}), None, &tr).map_err(|e| e.message);
            assert_eq!(
                got,
                expected.map(|m| m.map(String::from)),
                "stored {stored:?}"
            );
            assert_eq!(host.calls(), vec!["settings.get_plugin_setting"]);
        }

        // 조회 실패는 미설정으로 접지 않는다.
        let host = ModeHost::new(Err("settings store offline".into()));
        let err = resolve_permission_mode(&host, &json!({}), None, &tr).unwrap_err();
        assert_eq!(err.code, -32000);
        assert_eq!(
            err.message,
            format!(
                "default_permission_mode could not be read: {}. Check the setting or pass --permission-mode.",
                host_refusal("settings store offline")
            )
        );
    }

    /// 호출별 값의 경계값. 저장값은 미지정일 때만 읽는다.
    #[test]
    fn call_permission_mode_boundaries() {
        let tr = test_translator();
        let call = |params: Value| {
            let host = ModeHost::new(Ok(Some(json!("acceptEdits"))));
            let got = resolve_permission_mode(&host, &params, None, &tr).map_err(|e| e.message);
            (got, host.calls().len())
        };
        // 없음·null·빈 문자열은 미지정이라 저장값으로 간다.
        for params in [
            json!({}),
            json!({ "permission_mode": null }),
            json!({ "permission_mode": "" }),
        ] {
            assert_eq!(call(params), (Ok(Some("acceptEdits".to_string())), 1));
        }
        let choices = "acceptEdits, auto, bypassPermissions, manual, dontAsk, plan";
        for (value, shown) in [
            ("inherit", "inherit"),
            ("yolo", "yolo"),
            ("{valid}", "{valid}"),
        ] {
            assert_eq!(
                call(json!({ "permission_mode": value })),
                (
                    Err(format!(
                        "invalid params: invalid 'permission_mode' value '{shown}' (expected one of: {choices})"
                    )),
                    0
                )
            );
        }
        for (value, shown) in [(json!(5), "5"), (json!(false), "false")] {
            assert_eq!(
                call(json!({ "permission_mode": value })),
                (
                    Err(format!(
                        "invalid params: invalid 'permission_mode' value {shown} (expected a string)"
                    )),
                    0
                )
            );
        }
    }

    /// 프로필의 defaultMode는 명시값과만 충돌 검사를 한다. 저장값 폴백은 그대로 붙는다.
    #[test]
    fn a_profile_default_mode_does_not_block_the_stored_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.json");
        std::fs::write(&path, r#"{"permissions":{"defaultMode":"plan"}}"#).unwrap();
        let host = ModeHost::new(Ok(Some(json!("acceptEdits"))));
        assert_eq!(
            resolve_permission_mode(&host, &json!({}), path.to_str(), &test_translator()).unwrap(),
            Some("acceptEdits".to_string())
        );
    }

    /// 한국어 문구에서도 자리표시자가 모두 채워지고, 자리표시자 모양의 저장값은 다시 바뀌지 않는다.
    #[test]
    fn stored_permission_mode_errors_fill_every_placeholder_in_korean() {
        let tr = test_translator_ko();
        let host = ModeHost::new(Ok(Some(json!("{valid}"))));
        let err = resolve_permission_mode(&host, &json!({}), None, &tr).unwrap_err();
        assert_eq!(
            err.message,
            format!(
                "invalid params: default_permission_mode이 '{{valid}}'로 저장되어 있지만 Claude Code가 받지 \
                 않는 값입니다(가능한 값: {STORED_CHOICES}). 설정을 바꾸거나 --permission-mode를 지정하세요."
            )
        );
        let host = ModeHost::new(Err("down".into()));
        let err = resolve_permission_mode(&host, &json!({}), None, &tr).unwrap_err();
        assert!(!err.message.contains('{'), "{}", err.message);
        let err = resolve_permission_mode(&host, &json!({ "permission_mode": 1 }), None, &tr)
            .unwrap_err();
        assert!(!err.message.contains('{'), "{}", err.message);
        let err = resolve_permission_mode(&host, &json!({ "permission_mode": "x" }), None, &tr)
            .unwrap_err();
        assert!(!err.message.contains('{'), "{}", err.message);
    }

    /// launch: 무효 저장값이면 설정 조회 하나만 하고 워크스페이스를 만들지 않는다. 이름 프로필의 병합
    /// 파일은 권한 검사 전에 다시 쓰는 것이 예외로 남는다.
    #[test]
    fn an_unknown_stored_mode_stops_the_launch_before_the_workspace_is_made() {
        let tr = test_translator();
        let scanner = Arc::new(Mutex::new(ErrorScanner::new()));
        let host = ModeHost::new(Ok(Some(json!("yolo"))));
        let err = handle_launch(&scanner, &host, &json!({ "task": "hi" }), None, &tr).unwrap_err();
        assert!(
            err.message
                .contains("default_permission_mode is set to 'yolo'"),
            "{}",
            err.message
        );
        assert_eq!(host.calls(), vec!["settings.get_plugin_setting"]);

        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.json");
        std::fs::write(&src, r#"{"hooks":{}}"#).unwrap();
        crate::profile::register(Some(dir.path()), "probe", &src).unwrap();
        let generated = dir.path().join("profiles/generated/probe.json");
        assert!(!generated.exists());
        let host = ModeHost::new(Ok(Some(json!("yolo"))));
        handle_launch(
            &scanner,
            &host,
            &json!({ "profile": "probe" }),
            Some(dir.path()),
            &tr,
        )
        .unwrap_err();
        assert_eq!(host.calls(), vec!["settings.get_plugin_setting"]);
        assert!(generated.is_file(), "{}", generated.display());
    }

    /// 시그니처로 찾은 함수의 본문. 중괄호 균형으로 자른다.
    fn fn_body<'a>(src: &'a str, sig: &str) -> &'a str {
        let at = src.find(sig).unwrap_or_else(|| panic!("{sig} not found"));
        let open = src[at..].find('{').unwrap() + at;
        let mut depth = 0usize;
        for (i, c) in src[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return &src[open..open + i];
                    }
                }
                _ => {}
            }
        }
        panic!("{sig}: unbalanced body");
    }

    /// respawn·spawn은 권한 검사를 반환 경로 준비와 자식 생성보다 먼저 한다. 호출 순서는 소스로,
    /// respawn의 실제 처리 결과는 `an_unknown_stored_mode_stops_the_respawn_before_the_child_is_made`가
    /// 기록 호스트로 본다.
    #[test]
    fn respawn_and_spawn_check_the_permission_mode_before_making_the_child() {
        let src = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/handlers.rs"),
        )
        .unwrap()
        .replace("\r\n", "\n");
        for (sig, later) in [
            (
                "pub(crate) fn handle_respawn<",
                &["returns.insert_parent(", "create_child("][..],
            ),
            ("pub(crate) fn handle_spawn<", &["create_child("][..]),
        ] {
            let body = fn_body(&src, sig);
            let check = body
                .find("resolve_permission_mode(host")
                .unwrap_or_else(|| panic!("{sig} does not check the permission mode"));
            for call in later {
                let at = body.find(call).unwrap_or_else(|| panic!("{sig}: {call}"));
                assert!(
                    check < at,
                    "{sig}: the permission check must come before {call}"
                );
            }
        }
    }

    /// Codex 부모 호출에 권한 기본 설정을 더한 기록 호스트. 나머지는 `CodexParentHost`가 답한다.
    struct StoredModeParentHost {
        stored: &'static str,
        inner: CodexParentHost,
    }

    impl StoredModeParentHost {
        fn methods(&self) -> Vec<String> {
            self.inner
                .seen
                .borrow()
                .iter()
                .map(|(m, _)| m.clone())
                .collect()
        }
    }

    impl HostCall for StoredModeParentHost {
        fn call(
            &self,
            method: &str,
            params: Value,
        ) -> Result<Value, tasty_plugin_sdk::PluginError> {
            if method == "settings.get_plugin_setting" {
                self.inner
                    .seen
                    .borrow_mut()
                    .push((method.to_string(), params));
                return Ok(json!({ "value": self.stored }));
            }
            self.inner.call(method, params)
        }
    }

    /// respawn: 무효 저장값이면 자식 생성·부모 등록·반환 경로 준비를 하지 않는다. 같은 Codex 부모
    /// 호출에 유효 저장값을 주면 자식을 만들고 경로를 저장하므로 관찰 대상이 실제로 움직임을 대조한다.
    #[test]
    fn an_unknown_stored_mode_stops_the_respawn_before_the_child_is_made() {
        let tr = test_translator();
        let scanner = Arc::new(Mutex::new(ErrorScanner::new()));
        let refusal = "default_permission_mode is set to 'yolo'";

        let host = ModeHost::new(Ok(Some(json!("yolo"))));
        let err = handle_respawn(
            &scanner,
            &Returns::new(None),
            &host,
            &json!({ "surface_id": 1, "child_index": 0 }),
            None,
            &tr,
        )
        .unwrap_err();
        assert!(err.message.contains(refusal), "{}", err.message);
        assert_eq!(host.calls(), vec!["settings.get_plugin_setting"]);

        for (stored, stops) in [("yolo", true), ("plan", false)] {
            let dir = tempfile::tempdir().unwrap();
            let returns = Returns::new(Some(dir.path()));
            let host = StoredModeParentHost {
                stored,
                inner: CodexParentHost::external(vec![55]),
            };
            let result = handle_respawn(
                &scanner,
                &returns,
                &host,
                &codex_call(json!({ "child_index": 0 })),
                None,
                &tr,
            );
            let methods = host.methods();
            let routes = dir.path().join("codex-return/routes.json");
            if stops {
                let err = result.expect_err("an unknown stored mode stops the respawn");
                assert!(err.message.contains(refusal), "{}", err.message);
                assert!(
                    methods
                        .iter()
                        .all(|m| m == "codex.parent" || m == "settings.get_plugin_setting"),
                    "{methods:?}"
                );
                assert!(!routes.exists(), "{}", routes.display());
            } else {
                assert!(result.is_ok(), "{:?}", result.err().map(|e| e.message));
                assert!(
                    methods.iter().any(|m| m == "terminal.respawn"),
                    "{methods:?}"
                );
                assert!(routes.is_file(), "{}", routes.display());
            }
        }
    }

    /// 이름 자리표시자를 한 번만 훑어 채운다.
    #[test]
    fn t_named_does_not_rescan_the_values_it_put_in() {
        let tr = test_translator();
        assert_eq!(
            t_named(
                &tr,
                "claude.params.invalid_permission_mode",
                &[
                    ("{flag}", "{value}"),
                    ("{value}", "{flag}"),
                    ("{valid}", "a")
                ]
            ),
            "invalid '{value}' value '{flag}' (expected one of: a)"
        );
        // 목록에 없는 자리표시자는 그대로 남는다.
        assert_eq!(
            t_named(&tr, "claude.params.invalid_permission_mode", &[]),
            "invalid '{flag}' value '{value}' (expected one of: {valid})"
        );
    }

    #[test]
    fn resolve_permission_mode_rejects_an_unknown_value() {
        let host = SettingHost(None);
        let err = resolve_permission_mode(
            &host,
            &json!({ "permission_mode": "yolo" }),
            None,
            &test_translator(),
        )
        .unwrap_err();
        assert!(format!("{err:?}").contains("yolo"), "got {err:?}");
    }

    #[test]
    fn resolve_permission_mode_rejects_a_profile_that_sets_the_same_axis() {
        // docs/plugins/claude/index.md#승인-정책---permission-mode — 어느 쪽이 이기는지 조용히 정하지 않는다.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.json");
        std::fs::write(&path, r#"{"permissions":{"defaultMode":"plan"}}"#).unwrap();
        let host = SettingHost(None);
        let err = resolve_permission_mode(
            &host,
            &json!({ "permission_mode": "acceptEdits" }),
            path.to_str(),
            &test_translator(),
        )
        .unwrap_err();
        assert!(format!("{err:?}").contains("defaultMode"), "got {err:?}");
    }

    /// allow·deny는 모드가 아닌 규칙이므로 권한 모드와 함께 지정할 수 있다.
    #[test]
    fn resolve_permission_mode_allows_a_profile_that_only_lists_rules() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.json");
        std::fs::write(&path, r#"{"permissions":{"allow":["Bash(ls:*)"]}}"#).unwrap();
        let host = SettingHost(None);
        assert_eq!(
            resolve_permission_mode(
                &host,
                &json!({ "permission_mode": "acceptEdits" }),
                path.to_str(),
                &test_translator()
            )
            .unwrap(),
            Some("acceptEdits".to_string())
        );
    }

    #[test]
    fn claude_launch_command_with_prompt_no_profile_unchanged() {
        let out =
            claude_launch_command_with_prompt("TASTY_SURFACE_ID=1 ", "", "/tmp/p.txt", None, None);
        assert_eq!(out, prompt_line("TASTY_SURFACE_ID=1 claude", "/tmp/p.txt"));
    }

    #[test]
    fn claude_launch_command_with_prompt_and_profile_prepends_settings() {
        let out = claude_launch_command_with_prompt(
            "TASTY_SURFACE_ID=2 ",
            "",
            "/tmp/p.txt",
            Some("/home/user/profile.json"),
            None,
        );
        assert_eq!(
            out,
            prompt_line(
                &format!("TASTY_SURFACE_ID=2 claude --settings {PROFILE_ARG}"),
                "/tmp/p.txt"
            )
        );
    }

    // 실제 한국어 번역으로 상태 변경 안내를 검사한다.
    fn test_translator_ko() -> Translator {
        let lang_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lang");
        Translator::load(&lang_dir, "ko")
    }

    #[test]
    fn notify_done_message_describes_state_change() {
        let tr = test_translator_ko();
        let msg = notify_done_message(&tr, "spawn", 42);
        assert!(
            msg.contains("상태 변경"),
            "상태 변경을 알리는 문구여야 한다: {msg}"
        );
        assert!(msg.contains("42"), "target surface 번호 누락: {msg}");
        assert!(msg.contains("spawn"), "호출 방식 정보 누락: {msg}");
    }

    #[test]
    fn notify_done_message_does_not_read_as_command_itself_completing() {
        // spawn/tell 명령 자체가 완료된 것으로 읽히는 문장으로 시작하지 않아야 한다.
        let tr = test_translator_ko();
        for command_name in ["spawn", "tell"] {
            let msg = notify_done_message(&tr, command_name, 7);
            assert!(
                !msg.starts_with(&format!("{command_name} 완료")),
                "명령 자체의 완료로 읽히는 안내다: {msg}"
            );
        }
    }

    #[test]
    fn stop_failure_hint_is_appended_after_the_completion_text() {
        let tr = test_translator_ko();
        let base = notify_done_message(&tr, "spawn", 42);
        let msg =
            crate::notifications::with_stop_failure_hint(&tr, base.clone(), Some("overloaded"));
        assert!(
            msg.starts_with(&base),
            "완료 문구 앞부분은 그대로여야 함: {msg}"
        );
        assert!(msg.contains("overloaded"), "에러 종류 누락: {msg}");
        assert!(
            msg.contains("API 에러"),
            "에러로 끝났음이 드러나야 함: {msg}"
        );
    }

    #[test]
    fn no_stop_failure_record_leaves_the_completion_text_unchanged() {
        let tr = test_translator();
        let base = notify_done_message(&tr, "tell", 7);
        for error in [None, Some("")] {
            assert_eq!(
                crate::notifications::with_stop_failure_hint(&tr, base.clone(), error),
                base
            );
        }
    }

    #[test]
    fn require_child_index_missing_is_invalid_params() {
        let tr = test_translator();
        let err = require_child_index(&json!({ "surface_id": 1 }), &tr).unwrap_err();
        assert_eq!(err.code, -32602);
    }

    // 같은 명령으로 등록한 완료 훅의 정리와 재등록.

    use std::cell::RefCell;

    struct MockHook {
        id: u64,
        surface_id: u32,
        command: String,
        event: String,
        /// once=false 인 상시 hook 은 발화해도 남는다(에러 정지 알림 hook).
        once: bool,
    }

    /// 훅 등록·정리와 메시지 전달을 모의 실행한다.
    /// surface.locate는 기본적으로 exists=false이며 mark_alive/mark_dead로 바꾼다.
    struct MockHost {
        hooks: RefCell<Vec<MockHook>>,
        next_id: RefCell<u64>,
        alive: RefCell<std::collections::HashSet<u32>>,
        /// terminal.children 원본 배열. 변환 전이므로 surface_id를 사용한다.
        children: RefCell<Vec<Value>>,
    }

    impl MockHost {
        fn new() -> Self {
            Self {
                hooks: RefCell::new(Vec::new()),
                next_id: RefCell::new(1),
                alive: RefCell::new(std::collections::HashSet::new()),
                children: RefCell::new(Vec::new()),
            }
        }

        fn set_children(&self, children: Vec<Value>) {
            *self.children.borrow_mut() = children;
        }

        /// 매칭되는 once 훅을 제거하고 해당 개수를 반환한다. 상시 훅은 남긴다.
        fn fire(&self, surface_id: u32, event: &str) -> usize {
            let mut hooks = self.hooks.borrow_mut();
            let fired = hooks
                .iter()
                .filter(|h| h.surface_id == surface_id && h.event == event)
                .count();
            hooks.retain(|h| !(h.surface_id == surface_id && h.event == event && h.once));
            fired
        }

        /// 완료 훅의 command만 모은다. 상시 오류 알림은 수명이 달라 제외한다.
        fn done_commands_on(&self, surface_id: u32) -> Vec<String> {
            self.commands_on(surface_id)
                .into_iter()
                .filter(|c| c.contains("notify-done"))
                .collect()
        }

        /// 특정 event 로 등록된 hook 개수.
        fn hooks_for_event(&self, surface_id: u32, event: &str) -> usize {
            self.hooks
                .borrow()
                .iter()
                .filter(|h| h.surface_id == surface_id && h.event == event)
                .count()
        }

        fn commands_on(&self, surface_id: u32) -> Vec<String> {
            self.hooks
                .borrow()
                .iter()
                .filter(|h| h.surface_id == surface_id)
                .map(|h| h.command.clone())
                .collect()
        }

        /// surface.locate가 exists=true를 반환하도록 한다.
        fn mark_alive(&self, surface_id: u32) {
            self.alive.borrow_mut().insert(surface_id);
        }

        /// surface.locate가 exists=false를 반환하도록 한다.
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
                        once: params["once"].as_bool().unwrap_or(false),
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
                "terminal.children" => Ok(json!({ "children": self.children.borrow().clone() })),
                _ => Ok(json!({})),
            }
        }
    }

    // 호스트 자식 인덱스를 surface id로 해석한다.

    #[test]
    fn child_index_resolves_to_the_hosts_surface_id() {
        let tr = test_translator();
        let host = MockHost::new();
        host.set_children(vec![
            json!({ "index": 0, "surface_id": 7 }),
            json!({ "index": 1, "surface_id": 9 }),
        ]);
        assert_eq!(resolve_child_surface_id(&host, 3, 1, &tr).unwrap(), 9);
        assert_eq!(resolve_child_surface_id(&host, 3, 0, &tr).unwrap(), 7);
    }

    #[test]
    fn child_index_out_of_range_is_invalid_params_and_lists_what_exists() {
        let tr = test_translator();
        let host = MockHost::new();
        host.set_children(vec![
            json!({ "index": 0, "surface_id": 7 }),
            json!({ "index": 1, "surface_id": 9 }),
        ]);
        let err = resolve_child_surface_id(&host, 3, 99, &tr).unwrap_err();
        assert_eq!(err.code, -32602);
        // 오타인지 자식이 죽은 것인지 구분할 수 있게 실제 index 목록이 실린다.
        assert!(err.message.contains("99"), "{}", err.message);
        assert!(err.message.contains("0, 1"), "{}", err.message);
    }

    #[test]
    fn child_index_with_no_children_at_all_is_rejected() {
        let tr = test_translator();
        let host = MockHost::new();
        let err = resolve_child_surface_id(&host, 3, 0, &tr).unwrap_err();
        assert_eq!(err.code, -32602);
    }

    #[test]
    fn child_index_does_not_read_the_claude_remapped_field() {
        // 변환된 Claude 응답의 필드명으로 원본 호스트 응답을 읽어서는 안 된다.
        let tr = test_translator();
        let host = MockHost::new();
        host.set_children(vec![json!({ "index": 0, "child_surface_id": 7 })]);
        assert!(resolve_child_surface_id(&host, 3, 0, &tr).is_err());
    }

    #[test]
    fn sibling_cleanup_removes_all_after_one_fires() {
        let host = MockHost::new();
        let (caller, target) = (7u32, 1650u32);
        register_notify_hooks(&host, caller, target, "tell", None);
        assert_eq!(host.done_commands_on(target).len(), 3, "3 형제 등록");

        // needs-input 이 fire(once 제거) → 나머지 형제(claude-idle, process-exit) 정리.
        assert_eq!(host.fire(target, "needs-input"), 1);
        let expected = notify_done_command(caller, target, "tell");
        cleanup_sibling_hooks(&host, target, &expected);

        assert!(
            host.done_commands_on(target).is_empty(),
            "같은 완료 그룹의 훅이 모두 제거돼야 한다: {:?}",
            host.done_commands_on(target)
        );
    }

    #[test]
    fn a_new_registration_replaces_the_completion_group_of_the_same_caller() {
        // 같은 부모가 spawn 뒤 tell 하면 tell 그룹이 spawn 그룹을 대신한다. 둘 다 두면 한 번의 상태 변경에
        // 완료 줄이 두 줄 남는다.
        let host = MockHost::new();
        let (caller, target) = (7u32, 1650u32);
        register_notify_hooks(&host, caller, target, "spawn", None);
        register_notify_hooks(&host, caller, target, "tell", None);
        let tell_cmd = notify_done_command(caller, target, "tell");
        assert_eq!(host.done_commands_on(target), vec![tell_cmd.clone(); 3]);
        // 에러 정지 hook 은 명령 이름이 없어 두 번 등록해도 1 개만 남는다.
        assert_eq!(
            host.hooks_for_event(target, crate::error_scan::STALLED_EVENT),
            1,
            "에러 정지 hook 은 중복 등록되지 않아야 함"
        );

        assert_eq!(host.fire(target, "claude-idle"), 1, "완료 줄은 한 줄");
        cleanup_sibling_hooks(&host, target, &tell_cmd);
        assert!(
            host.done_commands_on(target).is_empty(),
            "형제 hook 이 전부 사라져야 함: {:?}",
            host.done_commands_on(target)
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
        assert_eq!(host.done_commands_on(target).len(), 3);
        assert_eq!(host.fire(target, "claude-idle"), 1);
        register_notify_hooks(&host, other, target, "tell", None);
        register_notify_hooks(&host, caller, target, "tell", None);
        let commands = host.done_commands_on(target);
        assert_eq!(commands.len(), 6, "{commands:?}");
        assert_eq!(host.fire(target, "needs-input"), 2, "부모마다 한 줄");
    }

    // 대상 surface가 남아 있으면 완료 훅을 다시 등록해 이후 상태 전환도 알린다.

    #[test]
    fn handle_notify_done_rearms_when_target_still_alive() {
        let host = MockHost::new();
        let (caller, target) = (7u32, 1650u32);
        host.mark_alive(target);
        register_notify_hooks(&host, caller, target, "tell", None);
        assert_eq!(host.done_commands_on(target).len(), 3, "최초 3 형제 등록");

        let tr = test_translator();

        // 1번째 전환: needs-input(되묻기) — child 는 여전히 살아있다.
        assert_eq!(host.fire(target, "needs-input"), 1);
        handle_notify_done(
            &std::sync::Mutex::new(crate::error_scan::ErrorScanner::new()),
            &host,
            &json!({ "caller_surface": caller, "target_surface": target, "command": "tell" }),
            &tr,
        )
        .unwrap();
        assert_eq!(
            host.done_commands_on(target).len(),
            3,
            "대상 surface가 남아 있으면 완료 훅 3개를 다시 등록해야 한다"
        );

        // surface가 남아 있는 두 번째 상태 전환에서도 재등록해야 한다.
        assert_eq!(host.fire(target, "claude-idle"), 1);
        handle_notify_done(
            &std::sync::Mutex::new(crate::error_scan::ErrorScanner::new()),
            &host,
            &json!({ "caller_surface": caller, "target_surface": target, "command": "tell" }),
            &tr,
        )
        .unwrap();
        assert_eq!(
            host.done_commands_on(target).len(),
            3,
            "두 번째 상태 전환에도 완료 훅을 다시 등록해야 한다"
        );
    }

    #[test]
    fn spawn_tell_wiring_subscribes_the_error_axis() {
        let host = MockHost::new();
        let (caller, target) = (7u32, 1650u32);
        register_notify_hooks(&host, caller, target, "spawn", None);
        assert_eq!(
            host.hooks_for_event(target, crate::error_scan::STALLED_EVENT),
            1,
            "완료 3종과 함께 에러 정지 hook 도 등록돼야 함"
        );
        assert!(
            host.commands_on(target)
                .iter()
                .any(|c| c == &notify_error_command(caller, target))
        );
    }

    /// spawn·tell 은 백그라운드 대기 중 API 오류를 알릴 상시 훅도 하나 등록한다.
    /// 완료 훅 정리·재등록을 거쳐도 하나로 남는다.
    #[test]
    fn spawn_tell_wiring_subscribes_the_stop_failure_notice() {
        let host = MockHost::new();
        let (caller, target) = (7u32, 1650u32);
        host.mark_alive(target);
        register_notify_hooks(&host, caller, target, "spawn", None);
        let tr = test_translator();
        for _ in 0..2 {
            assert_eq!(
                host.hooks_for_event(target, crate::hook::STOP_FAILURE_EVENT),
                1
            );
            assert!(
                host.commands_on(target)
                    .iter()
                    .any(|c| c == &notify_stop_failure_command(caller, target))
            );
            assert_eq!(host.fire(target, crate::hook::STOP_FAILURE_EVENT), 1);
            assert_eq!(host.fire(target, "claude-idle"), 1);
            handle_notify_done(
                &std::sync::Mutex::new(crate::error_scan::ErrorScanner::new()),
                &host,
                &json!({ "caller_surface": caller, "target_surface": target, "command": "spawn" }),
                &tr,
            )
            .unwrap();
        }
    }

    #[test]
    fn error_hook_survives_the_sibling_fire_cleanup_rearm_cycle() {
        // 형제 그룹은 fire → 정리 → 재무장 사이클을 도는데, 에러 정지 hook 은 그
        // 사이클에 휘말리지 않아야 한다(수명이 다르다).
        let host = MockHost::new();
        let (caller, target) = (7u32, 1650u32);
        host.mark_alive(target);
        register_notify_hooks(&host, caller, target, "tell", None);
        let tr = test_translator();

        for _ in 0..3 {
            assert_eq!(host.fire(target, "needs-input"), 1);
            handle_notify_done(
                &std::sync::Mutex::new(crate::error_scan::ErrorScanner::new()),
                &host,
                &json!({ "caller_surface": caller, "target_surface": target, "command": "tell" }),
                &tr,
            )
            .unwrap();
            assert_eq!(
                host.hooks_for_event(target, crate::error_scan::STALLED_EVENT),
                1,
                "완료 훅을 다시 등록해도 오류 훅은 하나만 유지해야 한다"
            );
            assert_eq!(
                host.done_commands_on(target).len(),
                3,
                "완료 훅 3개도 다시 등록해야 한다"
            );
        }
    }

    #[test]
    fn error_hook_is_standing_so_repeated_stalls_keep_notifying() {
        // once=true 였다면 첫 발화 후 사라져 두 번째 정지를 놓친다.
        let host = MockHost::new();
        let (caller, target) = (7u32, 1650u32);
        register_notify_hooks(&host, caller, target, "spawn", None);
        assert_eq!(host.fire(target, crate::error_scan::STALLED_EVENT), 1);
        assert_eq!(
            host.hooks_for_event(target, crate::error_scan::STALLED_EVENT),
            1,
            "상시 hook 이라 발화해도 남아야 한다"
        );
        assert_eq!(host.fire(target, crate::error_scan::STALLED_EVENT), 1);
    }

    #[test]
    fn handle_notify_error_requires_both_surfaces() {
        let host = MockHost::new();
        let tr = test_translator();
        assert_eq!(
            handle_notify_error(
                &std::sync::Mutex::new(crate::error_scan::ErrorScanner::new()),
                &host,
                &json!({ "target_surface": 5 }),
                &tr
            )
            .unwrap_err()
            .code,
            -32602
        );
        assert_eq!(
            handle_notify_error(
                &std::sync::Mutex::new(crate::error_scan::ErrorScanner::new()),
                &host,
                &json!({ "caller_surface": 5 }),
                &tr
            )
            .unwrap_err()
            .code,
            -32602
        );
    }

    #[test]
    fn notify_error_message_appends_error_line_hint() {
        // 화면에 오류 줄이 있으면 알림에 그 내용을 덧붙인다.
        struct ScreenHost(&'static str);
        impl HostCall for ScreenHost {
            fn call(
                &self,
                method: &str,
                _params: Value,
            ) -> Result<Value, tasty_plugin_sdk::PluginError> {
                match method {
                    "surface.screen_text" => Ok(json!({ "text": self.0 })),
                    // 백그라운드 대기 기록이 없다.
                    "surface.meta.get" => Ok(json!({ "value": null })),
                    other => panic!("unexpected host call: {other}"),
                }
            }
        }
        let tr = test_translator();
        let with_hint = notify_error_message(
            &tr,
            &ScreenHost("working…\n  API Error: Connection error\n"),
            42,
        );
        assert_eq!(with_hint.0, crate::notice::NoticeKind::Stalled);
        let with_hint = with_hint.1;
        assert!(with_hint.contains("42"), "대상 surface 가 문구에 있어야 함");
        assert!(
            with_hint.contains("API Error: Connection error"),
            "에러 줄 힌트: {with_hint}"
        );

        // 화면에 에러 줄이 없으면 힌트 없이 본문만.
        let (kind, plain) = notify_error_message(&tr, &ScreenHost("all good\n"), 42);
        assert_eq!(kind, crate::notice::NoticeKind::StalledNoError);
        assert!(!plain.contains("Last error"), "{plain}");
    }

    /// 백그라운드 작업을 기다리는 자식에는 "looks stuck" 대신 대기 문구를 쓴다.
    #[test]
    fn notify_error_message_describes_a_background_wait() {
        struct WaitHost(String);
        impl HostCall for WaitHost {
            fn call(
                &self,
                method: &str,
                params: Value,
            ) -> Result<Value, tasty_plugin_sdk::PluginError> {
                match method {
                    "surface.meta.get"
                        if params["key"] == crate::hook::BACKGROUND_WAIT_META_KEY =>
                    {
                        Ok(json!({ "value": self.0 }))
                    }
                    "surface.meta.get"
                        if params["key"] == crate::task_watch::BACKGROUND_QUIET_META_KEY =>
                    {
                        Ok(json!({}))
                    }
                    other => panic!("unexpected host call: {other} {params}"),
                }
            }
        }
        let since_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
            - 11 * 60_000;
        let wait = json!({ "since_ms": since_ms, "tasks": 1, "types": ["shell"] }).to_string();
        let tr = test_translator();
        let (kind, message) = notify_error_message(&tr, &WaitHost(wait.clone()), 42);
        assert_eq!(kind, crate::notice::NoticeKind::StalledBackgroundWait);
        assert_eq!(
            message,
            "surface 42: waiting on background work (shell) for 11 min, with no output meanwhile"
        );
        let (_, ko) = notify_error_message(&test_translator_ko(), &WaitHost(wait), 42);
        assert!(
            ko.contains("백그라운드 작업(shell)") && ko.contains("11분째"),
            "{ko}"
        );
    }

    /// 출력 파일 감시가 같은 대기에 남긴 기록이 있으면 조용한 작업의 이름과 분을 적는다.
    /// 시작 시각이 다른 대기의 기록은 쓰지 않는다.
    #[test]
    fn notify_error_message_names_the_quiet_background_tasks() {
        struct QuietHost(String, String);
        impl HostCall for QuietHost {
            fn call(
                &self,
                method: &str,
                params: Value,
            ) -> Result<Value, tasty_plugin_sdk::PluginError> {
                assert_eq!(method, "surface.meta.get");
                if params["key"] == crate::hook::BACKGROUND_WAIT_META_KEY {
                    Ok(json!({ "value": self.0 }))
                } else {
                    assert_eq!(params["key"], crate::task_watch::BACKGROUND_QUIET_META_KEY);
                    Ok(json!({ "value": self.1 }))
                }
            }
        }
        let wait = json!({ "since_ms": 5_000, "tasks": 1, "types": ["shell"] }).to_string();
        let long = "x".repeat(100);
        let quiet = |since: u64| {
            json!({ "since_ms": since, "labels": ["sleep 300", long], "quiet_ms": 125_000 })
                .to_string()
        };
        let tr = test_translator();
        let (kind, line) = notify_error_message(&tr, &QuietHost(wait.clone(), quiet(5_000)), 42);
        assert_eq!(kind, crate::notice::NoticeKind::StalledBackgroundTaskQuiet);
        assert_eq!(
            line,
            format!(
                "surface 42: background work sleep 300, {}… has written no output for 2 min",
                "x".repeat(80)
            )
        );
        let (_, other) = notify_error_message(&tr, &QuietHost(wait, quiet(4_000)), 42);
        assert!(
            other.contains("waiting on background work (shell)"),
            "{other}"
        );
    }

    #[test]
    fn the_background_wait_message_names_the_flag_when_no_task_types_are_known() {
        let tr = test_translator();
        let message = crate::notifications::background_wait_message(
            &tr,
            3,
            &json!({ "since_ms": 0, "tasks": 0, "types": [] }),
            600_000,
        );
        assert_eq!(
            message,
            "surface 3: waiting on background work (waiting_on_background_work) for 10 min, with no output meanwhile"
        );
    }

    #[test]
    fn handle_notify_done_does_not_rearm_when_target_exited() {
        let host = MockHost::new();
        let (caller, target) = (7u32, 1650u32);
        host.mark_alive(target);
        register_notify_hooks(&host, caller, target, "spawn", None);

        // surface가 없다고 응답하는 상태에서 process-exit 훅을 처리한다.
        assert_eq!(host.fire(target, "process-exit"), 1);
        host.mark_dead(target);
        let tr = test_translator();
        handle_notify_done(
            &std::sync::Mutex::new(crate::error_scan::ErrorScanner::new()),
            &host,
            &json!({ "caller_surface": caller, "target_surface": target, "command": "spawn" }),
            &tr,
        )
        .unwrap();

        assert!(
            host.done_commands_on(target).is_empty(),
            "없는 surface에 완료 훅을 다시 등록해서는 안 된다: {:?}",
            host.done_commands_on(target)
        );
    }

    /// 호스트 자식 목록·전경 프로세스·종료 응답을 반환해 Claude 응답 변환을 검사하는 mock.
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
                    "cwd": "/w",
                    "role": "reviewer",
                    "nickname": "nick",
                    "state": "idle",
                    "evidence": "prompt",
                    "confidence": "certain",
                    "parent": 1,
                    "last_report_at": 1_767_613_200_000_u64,
                }]})),
                "surface.foreground_process" => Ok(json!({ "name": "claude", "pid": 4242 })),
                "terminal.kill" => Ok(json!({ "killed_surface_id": 42, "child_index": 0 })),
                // kill 은 대상이 attach mirror 의 원격 자식인지 먼저 묻는다.
                "attach.agent_target" => Ok(json!({ "remote": false })),
                other => panic!("unexpected host call: {other}"),
            }
        }
    }

    /// 배열 응답과 child_surface_id 변환, 전경 프로세스 정보 추가를 유지해야 한다.
    #[test]
    fn children_response_is_a_bare_remapped_array() {
        let out = handle_children(
            &Returns::new(None),
            &ShapeHost,
            &json!({ "surface_id": 1 }),
            &test_translator(),
        )
        .expect("handle_children");
        let arr = out
            .as_array()
            .unwrap_or_else(|| panic!("응답이 배열이 아니다: {out}"));
        assert_eq!(arr.len(), 1);
        let e = &arr[0];
        assert_eq!(
            e["child_surface_id"],
            json!(42),
            "child_surface_id 필드로 변환되지 않았다: {e}"
        );
        assert!(
            e.get("surface_id").is_none(),
            "호스트 필드명이 그대로 남았다: {e}"
        );
        // 상태와 판단 근거·확실성을 모두 전달한다.
        assert_eq!(e["state"], json!("idle"));
        assert_eq!(e["evidence"], json!("prompt"));
        assert_eq!(e["confidence"], json!("certain"));
        assert_eq!(e["foreground_process"], json!("claude"));
        assert_eq!(e["foreground_pid"], json!(4242));
        // 표의 parents·last_report_at 열이 읽는 값이다.
        assert_eq!(e["parent"], json!(1));
        assert_eq!(e["last_report_at"], json!(1_767_613_200_000_u64));
    }

    /// CLI 의 --format 은 출력 방식만 고른다. 플러그인 응답은 바뀌지 않는다.
    #[test]
    fn children_response_ignores_the_cli_format_param() {
        let call = |params: Value| {
            handle_children(&Returns::new(None), &ShapeHost, &params, &test_translator())
                .expect("handle_children")
        };
        assert_eq!(
            call(json!({ "surface_id": 1, "format": "table" })),
            call(json!({ "surface_id": 1 }))
        );
    }

    /// 실제로 닫힌 kill은 호스트 응답에 `killed: true`를 더해 돌려주고 닫힌 surface의 오류 감시를 끈다.
    #[test]
    fn kill_response_is_the_host_response() {
        let scanner = Arc::new(Mutex::new(ErrorScanner::new()));
        crate::error_scan::lock_scanner(&scanner).enable(42, ScanTarget::Child);
        let out = handle_kill(
            &scanner,
            &Returns::new(None),
            &ShapeHost,
            &json!({ "surface_id": 1, "child_index": 0 }),
            &test_translator(),
        )
        .expect("handle_kill");
        assert_eq!(
            out,
            json!({ "killed_surface_id": 42, "child_index": 0, "killed": true })
        );
        assert!(!crate::error_scan::lock_scanner(&scanner).is_enabled(42));
    }

    /// 원격으로 넘긴 kill은 `killed: false`로 답하고 surface의 오류 감시도 유지한다.
    #[test]
    fn a_forwarded_kill_is_not_reported_as_killed() {
        struct ForwardHost;
        impl HostCall for ForwardHost {
            fn call(
                &self,
                method: &str,
                _params: Value,
            ) -> Result<Value, tasty_plugin_sdk::PluginError> {
                match method {
                    // 원격 자식 판별 조회. 이 부모 아래 자식 목록이 비어 있으면 로컬 kill 이다.
                    "terminal.children" => Ok(json!({ "children": [] })),
                    other => {
                        assert_eq!(other, "terminal.kill");
                        Ok(json!({ "forwarded": true, "surface_id": 42, "child_index": 0 }))
                    }
                }
            }
        }
        let scanner = Arc::new(Mutex::new(ErrorScanner::new()));
        crate::error_scan::lock_scanner(&scanner).enable(42, ScanTarget::Child);
        let out = handle_kill(
            &scanner,
            &Returns::new(None),
            &ForwardHost,
            &json!({ "surface_id": 1, "child_index": 0 }),
            &test_translator(),
        )
        .expect("handle_kill");
        assert_eq!(
            out,
            json!({ "forwarded": true, "surface_id": 42, "child_index": 0, "killed": false })
        );
        assert!(crate::error_scan::lock_scanner(&scanner).is_enabled(42));
    }

    /// Codex 부모의 자식 관리 시험. `codex.parent`·`terminal.*` 을 흉내 내고 호출을 기록한다.
    struct CodexParentHost {
        terminal_parent: Value,
        children: Vec<u32>,
        seen: std::cell::RefCell<Vec<(String, Value)>>,
    }

    const RECEIVER: &str = "0123456789abcdef0123456789abcdef";
    const EXTERNAL: &str = "codex:0193a6f2-7c1e-7b3d-9a40-1f2e3d4c5b6a";

    impl CodexParentHost {
        fn external(children: Vec<u32>) -> Self {
            Self {
                terminal_parent: json!({ "parent_external": EXTERNAL }),
                children,
                seen: Default::default(),
            }
        }

        fn calls(&self, method: &str) -> Vec<Value> {
            self.seen
                .borrow()
                .iter()
                .filter(|(m, _)| m == method)
                .map(|(_, p)| p.clone())
                .collect()
        }
    }

    impl HostCall for CodexParentHost {
        fn call(
            &self,
            method: &str,
            params: Value,
        ) -> Result<Value, tasty_plugin_sdk::PluginError> {
            self.seen.borrow_mut().push((method.to_string(), params));
            Ok(match method {
                "codex.parent" => {
                    json!({ "receiver_id": RECEIVER, "terminal_parent": self.terminal_parent })
                }
                "terminal.children" => json!({ "children": self.children.iter().enumerate()
                    .map(|(i, id)| json!({ "index": i, "surface_id": id })).collect::<Vec<_>>() }),
                "terminal.spawn" | "terminal.respawn" => json!({ "child_surface_id": 55 }),
                "codex.deliver" => json!({ "event_id": "e", "delivery_state": "captured" }),
                // 자식은 모두 workspace 9 에 있다.
                "surface.list" => json!(
                    self.children
                        .iter()
                        .map(|id| json!({ "id": id, "workspace_id": 9 }))
                        .collect::<Vec<_>>()
                ),
                _ => json!({}),
            })
        }
    }

    fn codex_call(extra: Value) -> Value {
        let mut v = json!({ "_tasty_context": {
            "provider": "codex",
            "thread_id": "0193a6f2-7c1e-7b3d-9a40-1f2e3d4c5b6a",
        } });
        if let (Some(dst), Some(src)) = (v.as_object_mut(), extra.as_object()) {
            dst.extend(src.clone());
        }
        v
    }

    /// 외부 부모의 index 명령은 호스트가 지금 그 자식들을 둔 workspace 로 보낸다. spawn 때 준 이름을
    /// 다시 쓰지 않는다. 자기 surface id 를 요구하지 않는다.
    #[test]
    fn index_commands_of_an_external_parent_use_the_workspace_that_holds_the_children() {
        let dir = tempfile::tempdir().unwrap();
        let returns = Returns::new(Some(dir.path()));
        let host = CodexParentHost::external(vec![55]);
        let target = parent_target(&host, &codex_call(json!({})), &test_translator()).unwrap();
        let mut sp = serde_json::Map::new();
        target.insert(&mut sp, "parent");
        sp.insert("workspace".into(), json!("lane"));
        create_child(
            &returns,
            &host,
            "terminal.spawn",
            sp,
            &target,
            true,
            &test_translator(),
        )
        .unwrap();
        assert_eq!(
            host.calls("terminal.spawn"),
            vec![json!({ "parent_external": EXTERNAL, "workspace": "lane" })]
        );

        let tr = test_translator();
        handle_children(&returns, &host, &codex_call(json!({})), &tr).unwrap();
        handle_kill(
            &Arc::new(Mutex::new(ErrorScanner::new())),
            &returns,
            &host,
            &codex_call(json!({ "child_index": 0 })),
            &tr,
        )
        .unwrap();
        handle_broadcast(&returns, &host, &codex_call(json!({ "text": "hi" })), &tr).unwrap();
        let routed = json!({ "parent_external": EXTERNAL, "workspace": "9" });
        // children 과, kill 이 원격 자식인지 확인한 조회.
        assert_eq!(
            host.calls("terminal.children"),
            vec![routed.clone(), routed.clone()]
        );
        assert_eq!(
            host.calls("terminal.kill"),
            vec![json!({ "parent_external": EXTERNAL, "workspace": "9", "child": 0 })]
        );
        assert_eq!(
            host.calls("terminal.broadcast"),
            vec![json!({ "parent_external": EXTERNAL, "workspace": "9", "text": "hi" })]
        );
    }

    /// respawn 은 프롬프트 파일을 쓰지 못해도 자식 id 와 경고를 담은 성공 응답을 돌려준다. 실행 줄은 보내지
    /// 않는다.
    #[test]
    fn a_respawn_that_cannot_write_the_prompt_file_answers_with_a_warning_and_sends_no_line() {
        let dir = tempfile::tempdir().unwrap();
        let returns = Returns::new(Some(dir.path()));
        let scanner = Arc::new(Mutex::new(ErrorScanner::new()));
        let tr = test_translator();
        let params = codex_call(json!({ "child_index": 0, "prompt": "fix the bug" }));

        let host = CodexParentHost::external(vec![55]);
        let out = {
            let _prompts =
                crate::prompt_files::test_dir::scoped_at(dir.path().join("missing-folder"));
            handle_respawn(&scanner, &returns, &host, &params, None, &tr).unwrap()
        };
        assert_eq!(out["child_surface_id"], 55, "{out}");
        let lead = tr.t("claude.prompt_file.write_failed");
        let lead = lead.split("{}").next().unwrap();
        assert!(
            out["warning"].as_str().is_some_and(|w| w.contains(lead)),
            "{out}"
        );
        assert_eq!(host.calls("surface.send"), Vec::<Value>::new());

        // 대조: 쓸 수 있는 폴더에서는 같은 요청이 줄을 한 번 보낸다.
        let host = CodexParentHost::external(vec![55]);
        let _prompts = crate::prompt_files::test_dir::scoped();
        handle_respawn(&scanner, &returns, &host, &params, None, &tr).unwrap();
        assert_eq!(host.calls("surface.send").len(), 1);
    }

    /// 결과 경로는 Claude 를 띄우기 전에, 자식 생성 직후 저장된다. 첫 hook 이 바로 와도 경로가 있다.
    #[test]
    fn a_spawned_child_has_its_route_before_its_first_hook() {
        let dir = tempfile::tempdir().unwrap();
        let returns = Returns::new(Some(dir.path()));
        let host = CodexParentHost::external(vec![]);
        let target = parent_target(&host, &codex_call(json!({})), &test_translator()).unwrap();
        let (_, child) = create_child(
            &returns,
            &host,
            "terminal.spawn",
            serde_json::Map::new(),
            &target,
            true,
            &test_translator(),
        )
        .unwrap();
        returns.observe("session-start", child, Some("s"), None);
        returns.turn_end(crate::codex_return::TurnEnd {
            surface: child,
            session: Some("s"),
            status: crate::codex_return::ReturnStatus::TurnEnded,
            body: Some("done"),
            attempt_id: None,
            turn: None,
        });
        returns.pump_once(&host, crate::codex_return::now_ms());
        let sent = host.calls("codex.deliver");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["receiver_id"], RECEIVER);
        assert_eq!(sent[0]["child_surface"], 55);
    }

    /// 경로를 저장하지 못하면 만든 자식 id 를 알리며 실패한다. 결과를 잃은 채 성공으로 끝나지 않는다.
    #[test]
    fn a_route_that_cannot_be_saved_fails_the_spawn_with_the_child_id() {
        let dir = tempfile::tempdir().unwrap();
        // 저장 파일 자리에 폴더를 두어 쓰기를 실패시킨다.
        std::fs::create_dir_all(dir.path().join("codex-return/routes.json")).unwrap();
        let returns = Returns::new(Some(dir.path()));
        let host = CodexParentHost::external(vec![]);
        let target = parent_target(&host, &codex_call(json!({})), &test_translator()).unwrap();
        let err = create_child(
            &returns,
            &host,
            "terminal.spawn",
            serde_json::Map::new(),
            &target,
            false,
            &test_translator(),
        )
        .unwrap_err();
        assert!(err.message.contains("55"), "{}", err.message);
    }

    /// Codex 대화는 자기 자식에게만 tell 할 수 있다. 다른 부모의 자식은 경로를 만들지 않고 거절한다.
    #[test]
    fn a_codex_tell_reaches_only_its_own_children() {
        let dir = tempfile::tempdir().unwrap();
        let returns = Returns::new(Some(dir.path()));
        let host = CodexParentHost::external(vec![55]);
        let tr = test_translator();
        let err = handle_tell(
            &returns,
            &Default::default(),
            &host,
            &codex_call(json!({ "surface": 77, "message": "hi" })),
            &tr,
        )
        .unwrap_err();
        assert_eq!(err.code, -32602);
        assert!(host.calls("terminal.tell").is_empty());

        handle_tell(
            &returns,
            &Default::default(),
            &host,
            &codex_call(json!({ "surface": 55, "message": "go" })),
            &tr,
        )
        .unwrap();
        assert_eq!(
            host.calls("terminal.tell"),
            vec![json!({ "surface": 55, "text": "go" })],
            "the explicit child stays the target"
        );
        returns.observe("prompt-submit", 55, Some("s"), None);
        returns.turn_end(crate::codex_return::TurnEnd {
            surface: 55,
            session: Some("s"),
            status: crate::codex_return::ReturnStatus::TurnEnded,
            body: Some("answer"),
            attempt_id: None,
            turn: None,
        });
        returns.pump_once(&host, crate::codex_return::now_ms());
        assert_eq!(host.calls("codex.deliver")[0]["body"], "answer");
    }

    /// Codex 경로가 있는 자식에게 일반 호출자가 tell·respawn 으로 새 지시를 보내면, 지시를 보내기 전에 경로를
    /// 끊는다. 그 뒤 결과는 Codex 대화로 가지 않고, 이미 claim 한 결과는 그대로 보낸다.
    #[test]
    fn a_legacy_instruction_releases_the_codex_route_before_it_is_sent() {
        for via in ["tell", "respawn"] {
            let dir = tempfile::tempdir().unwrap();
            let returns = Returns::new(Some(dir.path()));
            let host = CodexParentHost::external(vec![55]);
            let tr = test_translator();
            let target = parent_target(&host, &codex_call(json!({})), &tr).unwrap();
            create_child(
                &returns,
                &host,
                "terminal.spawn",
                serde_json::Map::new(),
                &target,
                true,
                &tr,
            )
            .unwrap();
            returns.observe("session-start", 55, Some("s"), None);
            returns.turn_end(crate::codex_return::TurnEnd {
                surface: 55,
                session: Some("s"),
                status: crate::codex_return::ReturnStatus::TurnEnded,
                body: Some("claimed before"),
                attempt_id: None,
                turn: None,
            });
            match via {
                "tell" => {
                    handle_tell(
                        &returns,
                        &Default::default(),
                        &host,
                        &json!({ "surface": 55, "message": "plain" }),
                        &tr,
                    )
                    .unwrap();
                }
                _ => {
                    create_child(
                        &returns,
                        &host,
                        "terminal.respawn",
                        serde_json::Map::new(),
                        &ParentTarget::Legacy(Some(3)),
                        true,
                        &tr,
                    )
                    .unwrap();
                }
            }
            returns.observe("prompt-submit", 55, Some("s"), None);
            returns.turn_end(crate::codex_return::TurnEnd {
                surface: 55,
                session: Some("s"),
                status: crate::codex_return::ReturnStatus::TurnEnded,
                body: Some("for the plain caller"),
                attempt_id: None,
                turn: None,
            });
            returns.pump_once(&host, crate::codex_return::now_ms());
            let sent = host.calls("codex.deliver");
            assert_eq!(sent.len(), 1, "{via}: {sent:?}");
            assert_eq!(sent[0]["body"], "claimed before", "{via}");
        }
    }

    /// 경로를 끊지 못하면 일반 tell 도 보내지 않는다. 결과가 이전 Codex 대화로 갈 수 있기 때문이다.
    #[test]
    fn a_legacy_tell_is_not_sent_when_the_route_cannot_be_released() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("codex-return")).unwrap();
        std::fs::write(dir.path().join("codex-return/routes.json"), "not json").unwrap();
        let returns = Returns::new(Some(dir.path()));
        let host = CodexParentHost::external(vec![55]);
        let err = handle_tell(
            &returns,
            &Default::default(),
            &host,
            &json!({ "surface": 55, "message": "plain" }),
            &test_translator(),
        )
        .unwrap_err();
        assert!(err.message.contains("55"), "{}", err.message);
        assert!(host.calls("terminal.tell").is_empty());
    }

    /// 닫힌 자식의 결과 경로는 지운다. 그 surface 의 늦은 hook 은 결과를 만들지 않는다.
    #[test]
    fn killing_a_codex_child_forgets_its_route() {
        struct KillHost(CodexParentHost);
        impl HostCall for KillHost {
            fn call(
                &self,
                method: &str,
                params: Value,
            ) -> Result<Value, tasty_plugin_sdk::PluginError> {
                if method == "terminal.kill" {
                    return Ok(json!({ "killed_surface_id": 55, "child_index": 0 }));
                }
                self.0.call(method, params)
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let returns = Returns::new(Some(dir.path()));
        let host = KillHost(CodexParentHost::external(vec![55]));
        let tr = test_translator();
        let target = parent_target(&host, &codex_call(json!({})), &tr).unwrap();
        create_child(
            &returns,
            &host,
            "terminal.spawn",
            serde_json::Map::new(),
            &target,
            true,
            &tr,
        )
        .unwrap();
        returns.observe("session-start", 55, Some("s"), None);
        handle_kill(
            &Arc::new(Mutex::new(ErrorScanner::new())),
            &returns,
            &host,
            &codex_call(json!({ "child_index": 0 })),
            &tr,
        )
        .unwrap();
        returns.turn_end(crate::codex_return::TurnEnd {
            surface: 55,
            session: Some("s"),
            status: crate::codex_return::ReturnStatus::Exited,
            body: None,
            attempt_id: None,
            turn: None,
        });
        assert!(returns.pending().unwrap().is_empty());
    }

    /// 일반 호출은 Codex 를 부르지 않고 기존 surface 인자와 응답을 그대로 쓴다.
    #[test]
    fn a_legacy_call_never_asks_codex() {
        let returns = Returns::new(None);
        let host = CodexParentHost::external(vec![55]);
        let tr = test_translator();
        handle_children(&returns, &host, &json!({ "surface": 3 }), &tr).unwrap();
        handle_tell(
            &returns,
            &Default::default(),
            &host,
            &json!({ "surface": 55, "message": "x" }),
            &tr,
        )
        .unwrap();
        assert!(host.calls("codex.parent").is_empty());
        assert_eq!(
            host.calls("terminal.children"),
            vec![json!({ "surface": 3 })]
        );
    }

    /// 자식 세션 발급은 호스트 호출 한 번이고, 넘기는 권한 목록 전체와 순서를 고정한다.
    #[test]
    fn child_session_is_issued_the_agent_namespaces() {
        let host = CodexParentHost::external(vec![]);
        issue_session_token(&host, "claude_s7");
        assert_eq!(
            *host.seen.borrow(),
            vec![(
                "session.issue".to_string(),
                json!({
                    "agent_id": "claude_s7",
                    "permissions": [
                        "surface.read",
                        "surface.write",
                        "terminal.write",
                        "terminal.read",
                        "notification",
                        "telemetry",
                        "agent",
                        "ipc.invoke:claude",
                        "ipc.invoke:codex",
                        "ipc.invoke:pi",
                    ],
                }),
            )]
        );
    }
}

#[cfg(all(test, unix))]
#[path = "launch_line_shell_tests.rs"]
mod launch_line_shell_tests;
