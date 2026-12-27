//! CLI가 요청에 붙이는 호출자 문맥(`params._tasty_context`)을 읽고, Codex 호출자의 부모를 `codex.parent`로 정한다.
//!
//! 문맥은 호출자가 가진 환경 변수일 뿐 인증된 신원이 아니다. 자식의 결과 본문을 어디로 돌려줄지 고르는 데만 쓴다.

use serde_json::{Map, Value, json};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_agent_common::reboot::is_safe_session_id;
use tasty_plugin_sdk::{IpcMethodError, i18n::Translator};

use crate::handlers::{host_call, optional_target_surface};

const CONTEXT_KEY: &str = "_tasty_context";

/// 결과 본문을 돌려받는 호출자. 그 밖의 호출자(Claude, 셸)는 `None`으로 읽는다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Caller {
    /// pi 대화. 세션 id는 결과 줄에 그대로 실릴 수 있는 형식만 받는다.
    Pi { session: String },
    /// Codex 대화. 문맥은 `codex.parent`에 그대로 넘긴다.
    Codex { context: Value },
}

/// 호출자를 읽는다. pi 문맥의 세션 id가 결과 줄에 실을 수 없는 값이면 거절한다.
pub(crate) fn read(params: &Value, tr: &Translator) -> Result<Option<Caller>, IpcMethodError> {
    let Some(context) = params.get(CONTEXT_KEY) else {
        return Ok(None);
    };
    match context.get("provider").and_then(Value::as_str) {
        Some("pi") => {
            let raw = context.get("session_id").unwrap_or(&Value::Null);
            raw.as_str()
                .filter(|s| is_safe_session_id(s))
                .map(|s| Some(Caller::Pi { session: s.into() }))
                .ok_or_else(|| {
                    IpcMethodError::invalid_params(&tr.t_replace(
                        "pi.caller.bad_session",
                        "{raw}",
                        &raw.to_string(),
                    ))
                })
        }
        Some("codex") => Ok(Some(Caller::Codex {
            context: context.clone(),
        })),
        _ => Ok(None),
    }
}

/// 호스트가 자식을 묶는 부모.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TerminalParent {
    Surface(u32),
    /// surface가 없는 Codex 대화의 부모 키.
    External(String),
}

impl TerminalParent {
    /// 물리 부모 키는 메서드마다 다르다(spawn은 `parent`, children은 `surface`).
    fn insert(&self, map: &mut Map<String, Value>, physical_key: &str) {
        match self {
            Self::Surface(id) => map.insert(physical_key.into(), json!(id)),
            Self::External(key) => map.insert("parent_external".into(), json!(key)),
        };
    }
}

/// `codex.parent`가 준비한 수신처와 그 대화의 부모.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CodexParent {
    pub(crate) receiver: String,
    pub(crate) parent: TerminalParent,
    origin_surface: Option<u32>,
}

impl CodexParent {
    /// `terminal.spawn` 인자에 부모와 출처 surface를 싣는다.
    pub(crate) fn insert_spawn(&self, map: &mut Map<String, Value>) {
        self.parent.insert(map, "parent");
        if let Some(origin) = self.origin_surface {
            map.insert("origin_surface".into(), json!(origin));
        }
    }

    /// 대상이 이 대화의 자식이 아니면 거절한다. 다른 부모의 자식에 이 대화의 수신처를 걸지 않는다.
    pub(crate) fn require_child<H: HostCall>(
        &self,
        host: &H,
        child: u32,
        tr: &Translator,
    ) -> Result<(), IpcMethodError> {
        let mut p = Map::new();
        self.parent.insert(&mut p, "surface");
        let reply = host_call(host, "terminal.children", Value::Object(p))?;
        let found = reply
            .get("children")
            .and_then(Value::as_array)
            .is_some_and(|children| {
                children
                    .iter()
                    .any(|c| c.get("surface_id").and_then(Value::as_u64) == Some(child.into()))
            });
        if found {
            return Ok(());
        }
        Err(IpcMethodError::invalid_params(&tr.t_replace(
            "pi.codex.not_a_child",
            "{surface}",
            &child.to_string(),
        )))
    }
}

/// Codex 플러그인에 수신처 준비를 맡긴다. 실패하면 다른 부모로 대신하지 않고 그 오류를 알린다.
pub(crate) fn codex_parent<H: HostCall>(
    host: &H,
    context: &Value,
    tr: &Translator,
) -> Result<CodexParent, IpcMethodError> {
    let reply = host
        .call("codex.parent", json!({ CONTEXT_KEY: context }))
        .map_err(|e| {
            let mut error = IpcMethodError::from(e);
            error.message = tr.t_replace("pi.codex.parent_failed", "{error}", &error.message);
            error
        })?;
    parse(&reply).ok_or_else(|| {
        IpcMethodError::new(tr.t_replace("pi.codex.parent_malformed", "{resp}", &reply.to_string()))
    })
}

/// spawn의 Codex 부모. 명시한 `--surface`가 그 부모와 다르면 거절한다.
pub(crate) fn codex_spawn_parent<H: HostCall>(
    host: &H,
    context: &Value,
    params: &Value,
    tr: &Translator,
) -> Result<CodexParent, IpcMethodError> {
    let explicit = optional_target_surface(params, tr)?;
    let resolved = codex_parent(host, context, tr)?;
    if let Some(surface) = explicit
        && resolved.parent != TerminalParent::Surface(surface)
    {
        return Err(IpcMethodError::invalid_params(&tr.t_replace(
            "pi.codex.parent_mismatch",
            "{surface}",
            &surface.to_string(),
        )));
    }
    Ok(resolved)
}

fn surface(v: &Value) -> Option<u32> {
    v.as_u64().and_then(|n| u32::try_from(n).ok())
}

fn parse(reply: &Value) -> Option<CodexParent> {
    let receiver = reply
        .get("receiver_id")?
        .as_str()
        .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))?
        .to_owned();
    let parent = reply.get("terminal_parent")?;
    let parent = match (parent.get("parent"), parent.get("parent_external")) {
        (Some(id), None) => TerminalParent::Surface(surface(id)?),
        (None, Some(key)) => {
            TerminalParent::External(key.as_str().filter(|s| !s.is_empty())?.to_owned())
        }
        _ => return None,
    };
    let origin_surface = match reply.get("origin_surface") {
        None | Some(Value::Null) => None,
        Some(v) => Some(surface(v)?),
    };
    Some(CodexParent {
        receiver,
        parent,
        origin_surface,
    })
}
