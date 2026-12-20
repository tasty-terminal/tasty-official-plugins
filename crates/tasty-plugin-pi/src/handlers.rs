//! pi.* 요청 중 자식 조회·닫기를 호스트의 terminal.* IPC로 넘긴다. 호스트 응답은 가공하지 않고 그대로
//! 돌려준다. 모든 host.call은 응답을 동기로 기다린다.

use serde_json::{Map, Value, json};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_agent_common::params::{
    TargetSurfaceError, U32FieldError, target_surface, u32_field,
};
use tasty_plugin_sdk::{IpcMethodError, i18n::Translator};

/// 번역 문구의 여러 자리표시자를 채운다.
pub(crate) fn t_args(tr: &Translator, key: &str, pairs: &[(&str, &str)]) -> String {
    let mut out = tr.t(key).to_string();
    for (token, value) in pairs {
        out = out.replace(token, value);
    }
    out
}

/// 호스트 오류의 코드와 표시 문자열을 IPC 오류로 옮긴다.
pub(crate) fn host_call<H: HostCall>(
    host: &H,
    method: &str,
    params: Value,
) -> Result<Value, IpcMethodError> {
    host.call(method, params).map_err(IpcMethodError::from)
}

/// 필수 u32 값을 읽는다. 범위를 넘는 값은 잘라서 다른 대상으로 읽지 않고 거절한다.
pub(crate) fn require_u32(
    params: &Value,
    key: &str,
    tr: &Translator,
) -> Result<u32, IpcMethodError> {
    u32_field(params, key).map_err(|e| match e {
        U32FieldError::Missing => {
            IpcMethodError::invalid_params(&tr.t_replace("pi.params.missing", "{key}", key))
        }
        U32FieldError::Malformed { raw } => IpcMethodError::invalid_params(&t_args(
            tr,
            "pi.params.not_a_number",
            &[("{key}", key), ("{raw}", &raw)],
        )),
    })
}

/// 선택 u32 값을 읽는다. 없으면 None이고, 있는데 틀리면 거절한다.
pub(crate) fn optional_u32(
    params: &Value,
    key: &str,
    tr: &Translator,
) -> Result<Option<u32>, IpcMethodError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => require_u32(params, key, tr).map(Some),
    }
}

/// surface와 surface_id를 한 대상으로 읽는다. 둘이 다르거나 값이 틀리면 거절한다.
pub(crate) fn optional_target_surface(
    params: &Value,
    tr: &Translator,
) -> Result<Option<u32>, IpcMethodError> {
    target_surface(params).map_err(|e| match e {
        TargetSurfaceError::Malformed { key, raw } => IpcMethodError::invalid_params(&t_args(
            tr,
            "pi.params.not_a_number",
            &[("{key}", key), ("{raw}", &raw)],
        )),
        TargetSurfaceError::Conflict {
            surface,
            surface_id,
        } => IpcMethodError::invalid_params(&t_args(
            tr,
            "pi.params.surface_conflict",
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
    optional_target_surface(params, tr)?
        .ok_or_else(|| IpcMethodError::invalid_params(tr.t("pi.params.missing_target_surface")))
}

/// 지정한 대상만 `surface` 한 키로 넘긴다. 생략하면 호스트의 단일 부모 선택 규칙을 따른다.
fn put_target_surface(
    dst: &mut Map<String, Value>,
    params: &Value,
    tr: &Translator,
) -> Result<(), IpcMethodError> {
    if let Some(surface) = optional_target_surface(params, tr)? {
        dst.insert("surface".into(), json!(surface));
    }
    Ok(())
}

/// 부모의 자식 목록. 호스트의 children 응답을 그대로 반환한다.
pub(crate) fn handle_children<H: HostCall>(
    host: &H,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let mut p = Map::new();
    put_target_surface(&mut p, params, tr)?;
    host_call(host, "terminal.children", Value::Object(p))
}

/// 자식 surface의 부모를 조회한다.
pub(crate) fn handle_parent_of<H: HostCall>(
    host: &H,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let surface = require_target_surface(params, tr)?;
    host_call(host, "terminal.parent", json!({ "surface": surface }))
}

/// surface 하나의 상태를 조회한다.
pub(crate) fn handle_state<H: HostCall>(
    host: &H,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let surface = require_target_surface(params, tr)?;
    host_call(host, "terminal.state", json!({ "surface": surface }))
}

/// 자식 인덱스로 자식을 닫는다. 호스트의 killed_surface_id·child_index 응답을 그대로 반환한다.
pub(crate) fn handle_kill<H: HostCall>(
    host: &H,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let child = require_u32(params, "child", tr)?;
    let mut p = Map::new();
    put_target_surface(&mut p, params, tr)?;
    p.insert("child".into(), json!(child));
    host_call(host, "terminal.kill", Value::Object(p))
}
