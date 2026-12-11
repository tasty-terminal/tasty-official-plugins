//! attach mirror의 원격 Claude 계정.
//!
//! 계정 저장소와 인증은 Claude가 실제로 도는 서버의 것이다. client는 서버의 같은 메서드를 원격 호출로 부르고, 이
//! Tasty의 계정을 서버로 보내지 않는다.
//!
//! - 계정을 고른 원격 spawn은 새 메서드 `spawn_account`로만 보낸다. 서버 플러그인이 그 메서드를 선언하지 않은 구판이면
//!   서버 Tasty가 `-32601`로 거절하므로 실행 0으로 끝나고, client가 알림 1건을 낸다. 계정을 고르지 않은 spawn은
//!   지금 `spawn` 그대로다(서버의 기본 계정).
//! - 계정 목록(`accounts_list`)은 대상 없이 실행 위치(anchor)만으로 부른다. 등록 원격 자식이든 일반 mirror든 된다.
//! - 지금 계정과 재개(`accounts_resume_targets`·`accounts_resume_with`)는 서버의 그 surface가 필요해 이 Tasty가 만든
//!   원격 자식만 대상으로 보낸다. 일반 mirror는 서버가 받는 인자(workspace·pane)로 그 Claude surface를 가릴 수 없어
//!   목록만 주고 지금 계정은 `unknown`, 재개는 거절한다.

use serde_json::{Map, Value, json};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_agent_common::remote_attach::{self, AttachOrigin, CallError, Request, Target};
use tasty_plugin_sdk::{IpcMethodError, i18n::Translator};

/// 서버 Tasty가 선언되지 않은 원격 메서드를 거절하는 코드.
const METHOD_NOT_DECLARED: i32 = -32601;

/// 원격 메서드 이름. 서버에서는 `claude.` 접두의 같은 IPC로 받는다.
pub(crate) const SPAWN_ACCOUNT: &str = "spawn_account";
pub(crate) const LIST: &str = "accounts_list";
pub(crate) const RESUME_TARGETS: &str = "accounts_resume_targets";
pub(crate) const RESUME_WITH: &str = "accounts_resume_with";

/// surface의 위치. 이 Tasty의 것이거나, 원격 자식이거나, 일반 mirror다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    Local,
    /// 이 Tasty가 만든 원격 자식. anchor는 실행 위치 surface다.
    Child {
        anchor: u32,
    },
    /// 원격 자식이 아닌 mirror surface.
    Mirror {
        anchor: u32,
    },
}

pub(crate) fn place_of<H: HostCall>(
    host: &H,
    surface: u32,
    tr: &Translator,
) -> Result<Place, IpcMethodError> {
    let query = Map::from_iter([("surface_id".to_string(), json!(surface))]);
    match remote_attach::target(host, query) {
        Ok(Target::Local) => Ok(Place::Local),
        Ok(Target::Remote {
            anchor_surface_id,
            child: true,
        }) => Ok(Place::Child {
            anchor: anchor_surface_id,
        }),
        Ok(Target::Remote {
            anchor_surface_id, ..
        }) => Ok(Place::Mirror {
            anchor: anchor_surface_id,
        }),
        Err(remote_attach::TargetError::Unsupported) => {
            Err(IpcMethodError::new(tr.t("claude.remote.unsupported")))
        }
        Err(remote_attach::TargetError::Host(m)) => Err(IpcMethodError::new(
            tr.t_fmt("claude.remote.lookup_failed", &m),
        )),
    }
}

/// 원격 호출 실패를 오류로 바꾼다. 구판 서버(메서드 미선언)면 알림 1건과 갱신 안내다.
pub(crate) fn call_failed<H: HostCall>(host: &H, e: CallError, tr: &Translator) -> IpcMethodError {
    match e {
        CallError::Failed {
            code: Some(METHOD_NOT_DECLARED),
            ..
        } => super::resolve::refuse(
            host,
            None,
            tr,
            tr.t("claude.accounts.remote_unsupported").to_owned(),
        ),
        CallError::Unknown(m) => IpcMethodError::new(tr.t_fmt("claude.remote.outcome_unknown", &m)),
        CallError::Failed { code, message } => {
            let mut error = IpcMethodError::new(message);
            if let Some(code) = code {
                error.code = code;
            }
            error
        }
    }
}

fn request(
    method: &'static str,
    anchor: u32,
    target: Option<u32>,
    params: Map<String, Value>,
) -> Request {
    Request {
        method,
        anchor_surface_id: anchor,
        target_surface_id: target,
        params,
        parent: None,
        role: None,
        nickname: None,
    }
}

/// 원격 호출의 서버 응답. 묶을 자식이 없는 호출이라도 서버가 보관분을 붙들지 않게 commit한다.
fn call<H: HostCall>(host: &H, request: Request, tr: &Translator) -> Result<Value, IpcMethodError> {
    let reply = remote_attach::call(host, request).map_err(|e| call_failed(host, e, tr))?;
    if let Err(e) = remote_attach::commit(host, reply.call_id) {
        tracing::warn!(
            "claude remote accounts: commit of call {} failed: {e}",
            reply.call_id
        );
    }
    Ok(reply.result)
}

/// client: 원격 surface의 서버 계정 목록.
pub(crate) fn list<H: HostCall>(
    host: &H,
    anchor: u32,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let mut out = call(host, request(LIST, anchor, None, Map::new()), tr)?;
    if let Some(obj) = out.as_object_mut() {
        obj.insert("remote".into(), json!(true));
    }
    Ok(out)
}

/// client: 원격 surface의 재개 대상. 원격 자식이면 서버가 그 surface로 답하고, 일반 mirror면 서버 목록과
/// `current: unknown`이다.
pub(crate) fn resume_targets<H: HostCall>(
    host: &H,
    surface: u32,
    place: Place,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    match place {
        Place::Local => Err(IpcMethodError::new(tr.t("claude.remote.no_target"))),
        Place::Child { anchor } => {
            let mut out = call(
                host,
                request(RESUME_TARGETS, anchor, Some(surface), Map::new()),
                tr,
            )?;
            if let Some(obj) = out.as_object_mut() {
                obj.insert("surface_id".into(), json!(surface));
                obj.insert("remote".into(), json!(true));
            }
            Ok(out)
        }
        Place::Mirror { anchor } => {
            let listed = call(host, request(LIST, anchor, None, Map::new()), tr)?;
            Ok(json!({
                "surface_id": surface,
                "remote": true,
                "host": listed.get("host").cloned().unwrap_or(Value::Null),
                "accounts": listed,
                "current": "unknown",
                "reason": tr.t("claude.accounts.remote_mirror"),
            }))
        }
    }
}

/// client: 원격 자식의 세션을 고른 계정으로 재개한다. 일반 mirror는 서버의 그 surface를 가릴 수 없어 거절한다.
pub(crate) fn resume_with<H: HostCall>(
    host: &H,
    surface: u32,
    place: Place,
    account: &str,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    match place {
        Place::Local => Err(IpcMethodError::new(tr.t("claude.remote.no_target"))),
        Place::Child { anchor } => {
            let params = Map::from_iter([("account".to_string(), json!(account))]);
            let mut out = call(
                host,
                request(RESUME_WITH, anchor, Some(surface), params),
                tr,
            )?;
            if let Some(obj) = out.as_object_mut() {
                obj.insert("surface_id".into(), json!(surface));
                obj.insert("remote".into(), json!(true));
            }
            Ok(out)
        }
        Place::Mirror { .. } => Err(IpcMethodError::invalid_params(
            tr.t("claude.accounts.remote_mirror"),
        )),
    }
}

/// 서버: 이 서버의 이름. 원격 목록에 실어 어느 서버의 계정인지 보인다. 알 수 없으면 `None`.
pub(crate) fn host_name() -> Option<String> {
    let from_env = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok();
    from_env
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_owned())
        })
        .filter(|s| !s.is_empty())
}

/// 서버: 원격 출처 호출의 대상 자식. host가 확인한 대상이 지금도 그 출처의 자식일 때만이다.
pub(crate) fn origin_surface<H: HostCall>(
    host: &H,
    origin: &AttachOrigin,
    tr: &Translator,
) -> Result<u32, IpcMethodError> {
    remote_attach::origin_child(host, origin)
        .map_err(IpcMethodError::from)?
        .ok_or_else(|| IpcMethodError::invalid_params(tr.t("claude.remote.no_target")))
}

/// 서버: `claude.spawn_account`. 원격 출처 호출만 받는다(공개 호출은 `claude spawn --account`를 쓴다).
pub(crate) fn require_origin(
    params: &Value,
    tr: &Translator,
) -> Result<AttachOrigin, IpcMethodError> {
    AttachOrigin::of(params)
        .ok_or_else(|| IpcMethodError::invalid_params(tr.t("claude.accounts.remote_only")))
}

/// 서버: 원격 목록 응답에 서버 이름을 싣는다.
pub(crate) fn with_host(mut out: Value) -> Value {
    if let Some(obj) = out.as_object_mut() {
        obj.insert("host".into(), json!(host_name()));
    }
    out
}
