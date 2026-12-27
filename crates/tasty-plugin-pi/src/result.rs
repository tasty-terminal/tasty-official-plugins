//! 자식 pi의 턴 결과 본문을 지시한 대화로 돌려준다.
//!
//! - 받는 곳은 pi 대화나 Codex 대화에서 부른 spawn·tell이 정해 자식 surface meta [`ROUTE_META_KEY`]에 둔다. 경로는
//!   자식 세대에 묶이고, 다음 지시가 바꾸거나 지울 때까지 그 자식의 모든 턴에 쓰인다.
//! - 결과를 만드는 곳은 `settled` 보고 처리 하나다. 보고 순번을 확정한 뒤라 같은 보고가 다시 와도 한 번만 만든다.
//! - pi 부모: 본문을 결과 폴더에 저장한 뒤 부모 완료 로그에 결과 id 한 줄을 쓴다. 본문은 `tasty pi result <id>`로
//!   읽는다. 저장과 조회는 공용 [`remote_results`]가 맡는다.
//! - Codex 부모: `codex.deliver`를 한 번 부른다. 실패하면 결과 폴더에 사유와 함께 남기고 다시 보내지 않는다.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use tasty_plugin_agent_common::host_call::{HostCall, line_not_sent, rejects_as_gone};
use tasty_plugin_agent_common::remote_results::{self, PI_SESSION_META, QueryError};
use tasty_plugin_agent_common::task_turn::TurnReport;
use tasty_plugin_sdk::{IpcMethodError, PluginError, i18n::Translator};

use crate::handlers::{host_call, t_args};
use crate::ids;
use crate::notice::{self, NoticeKind};
use crate::start::GENERATION_META_KEY;

/// 플러그인 데이터 폴더 아래 결과 폴더 이름.
pub(crate) const DIR: &str = "results";
/// 자식의 결과 수신처를 적는 surface meta 키. 값은 JSON 문자열이다.
pub(crate) const ROUTE_META_KEY: &str = "pi-result-route";
/// 저장·전달하는 본문의 상한. Codex 원장의 본문 상한과 같다.
pub(crate) const BODY_MAX: usize = 1024 * 1024;
/// `codex.deliver` 응답 상한. 처리기가 늦어지면 뒤따르는 상태 보고도 늦는다.
const DELIVER_TIMEOUT: Duration = Duration::from_secs(10);
/// 결과가 도는 고리를 찾을 때 따라가는 경로 수.
const CHAIN_MAX: usize = 32;

/// 결과를 받을 곳.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum To {
    /// pi 대화가 도는 surface와 지시할 때의 pi 세션.
    Surface { parent: u32, session: String },
    /// `codex.parent`가 준 수신처.
    Codex { receiver: String },
}

impl To {
    fn encode(&self, generation: &str) -> String {
        match self {
            Self::Surface { parent, session } => json!({
                "gen": generation, "to": "surface", "parent": parent, "session": session,
            }),
            Self::Codex { receiver } => json!({
                "gen": generation, "to": "codex", "receiver": receiver,
            }),
        }
        .to_string()
    }

    /// 저장한 경로. 다른 세대의 경로와 읽을 수 없는 값은 없는 것으로 본다.
    fn decode(stored: &str, generation: &str) -> Option<Self> {
        let v: Value = serde_json::from_str(stored).ok()?;
        let text = |key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
        if text("gen")? != generation {
            return None;
        }
        match text("to")?.as_str() {
            "surface" => Some(Self::Surface {
                parent: u32::try_from(v.get("parent")?.as_u64()?).ok()?,
                session: text("session")?,
            }),
            "codex" => Some(Self::Codex {
                receiver: text("receiver")?,
            }),
            _ => None,
        }
    }
}

fn meta<H: HostCall>(host: &H, surface: u32, key: &str) -> Result<Option<String>, PluginError> {
    host.call(
        "surface.meta.get",
        json!({ "surface_id": surface, "key": key }),
    )
    .map(|v| v.get("value").and_then(Value::as_str).map(str::to_owned))
}

fn write<H: HostCall>(host: &H, child: u32, value: Option<&str>) -> Result<(), IpcMethodError> {
    match value {
        Some(value) => host_call(
            host,
            "surface.meta.set",
            json!({ "surface_id": child, "key": ROUTE_META_KEY, "value": value }),
        ),
        None => host_call(
            host,
            "surface.meta.unset",
            json!({ "surface_id": child, "key": ROUTE_META_KEY }),
        ),
    }
    .map(|_| ())
}

/// 새 자식의 경로를 적는다.
pub(crate) fn bind_spawn<H: HostCall>(
    host: &H,
    child: u32,
    generation: &str,
    to: &To,
) -> Result<(), IpcMethodError> {
    write(host, child, Some(&to.encode(generation)))
}

/// 실행 줄이 가지 않은 자식의 경로를 지운다. 실패는 로그만 남긴다.
pub(crate) fn unbind_spawn<H: HostCall>(host: &H, child: u32) {
    if let Err(e) = write(host, child, None) {
        tracing::warn!(
            "pi result route of s{child} could not be removed: {}",
            e.message
        );
    }
}

/// tell이 바꾼 경로. 메시지가 가지 않았다고 확정되면 이전 값으로 되돌린다.
pub(crate) struct Rebound {
    child: u32,
    previous: Option<String>,
}

impl Rebound {
    pub(crate) fn undo_if_not_sent<H: HostCall>(self, host: &H, error: &PluginError) {
        if !line_not_sent(error) {
            return;
        }
        if let Err(e) = write(host, self.child, self.previous.as_deref()) {
            tracing::warn!(
                "pi result route of s{} could not be restored: {}",
                self.child,
                e.message
            );
        }
    }
}

/// tell을 보내기 전에 경로를 바꾼다. `to`가 없으면 이전 경로를 끊는다. 바꾸지 못하면 오류이고 호출자는 보내지
/// 않는다. 결과가 이전 지시의 대화로 가지 않게 하기 위해서다.
///
/// 받는 쪽의 결과가 이미 (다른 자식을 거쳐서라도) 이 대상으로 돌아오게 돼 있거나 자기 자신에게 보내면 `to`가 없는
/// 것과 같다. 결과 줄은 받는 pi의 새 턴을 열므로, 경로가 고리를 이루면 두 대화가 끝없이 서로를 깨운다. 이전 경로를
/// 남기면 이 지시의 결과가 이전 지시의 대화로 간다.
pub(crate) fn rebind_tell<H: HostCall>(
    host: &H,
    child: u32,
    to: Option<&To>,
) -> Result<Rebound, IpcMethodError> {
    let to = match to {
        Some(To::Surface { parent, .. }) if loops_back(host, *parent, child)? => {
            tracing::info!(
                "pi result route: s{parent} already reports to s{child}; the route of s{child} is removed"
            );
            None
        }
        to => to,
    };
    let previous = meta(host, child, ROUTE_META_KEY).map_err(IpcMethodError::from)?;
    let value = match to {
        Some(to) => {
            let generation =
                meta(host, child, GENERATION_META_KEY).map_err(IpcMethodError::from)?;
            // 세대가 없는 pi는 상태를 보고하지 않아 결과도 만들지 않는다.
            generation
                .filter(|g| ids::is_generation(g))
                .map(|g| to.encode(&g))
        }
        None => None,
    };
    write(host, child, value.as_deref())?;
    Ok(Rebound { child, previous })
}

/// `from`에서 결과 경로를 따라가면 `target`에 닿는가. 너무 길면 닿는 것으로 본다. 닫힌 surface는 결과를 넘기지
/// 않으므로 거기서 끝난다.
fn loops_back<H: HostCall>(host: &H, from: u32, target: u32) -> Result<bool, IpcMethodError> {
    let mut at = from;
    for _ in 0..CHAIN_MAX {
        if at == target {
            return Ok(true);
        }
        let read = |key| match meta(host, at, key) {
            Err(e) if rejects_as_gone(&e, at) => Ok(None),
            got => got.map_err(IpcMethodError::from),
        };
        let Some(stored) = read(ROUTE_META_KEY)? else {
            return Ok(false);
        };
        let generation = read(GENERATION_META_KEY)?;
        match generation.and_then(|g| To::decode(&stored, &g)) {
            Some(To::Surface { parent, .. }) => at = parent,
            _ => return Ok(false),
        }
    }
    Ok(true)
}

/// pi 대화의 결과를 저장할 폴더가 있는가. 없으면 지시는 결과 없이 진행한다.
pub(crate) fn can_store(dir: Option<&Path>) -> bool {
    if dir.is_none() {
        tracing::warn!("pi results are not returned: the plugin has no data directory");
    }
    dir.is_some()
}

/// 문자 경계에서 자른 본문과 잘랐는지.
fn cut(body: &str) -> (&str, bool) {
    if body.len() <= BODY_MAX {
        return (body, false);
    }
    let mut end = BODY_MAX;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    (&body[..end], true)
}

/// 끝난 턴 하나.
pub(crate) struct Turn<'a> {
    pub(crate) child: u32,
    pub(crate) generation: &'a str,
    /// 이 턴을 끝낸 보고의 순번.
    pub(crate) order: i64,
    pub(crate) report: &'a TurnReport<'a>,
}

impl Turn<'_> {
    fn completion<H: HostCall>(&self, host: &H) -> Option<Value> {
        let (status, body) = match self.report {
            TurnReport::Started { .. } => return None,
            TurnReport::Ended { final_answer } => ("turn_ended", *final_answer),
            TurnReport::Failed { error } => ("turn_failed", Some(*error)),
        };
        let session = meta(host, self.child, PI_SESSION_META).unwrap_or_else(|e| {
            tracing::warn!("pi result: session of s{} is unknown: {e}", self.child);
            None
        });
        let cut = body.map(cut);
        Some(json!({
            "completion_key": format!("pi:s{}:{}:{}", self.child, self.generation, self.order),
            "provider": "pi",
            "child_surface": self.child,
            "child_session": session,
            "status": status,
            "body": cut.map(|c| c.0),
            "body_truncated": cut.is_some_and(|c| c.1),
        }))
    }
}

/// 끝난 턴의 결과를 경로대로 전한다. 경로가 없으면 아무것도 하지 않는다. 실패한 단계 수를 돌려준다.
pub(crate) fn deliver<H: HostCall>(
    host: &H,
    dir: Option<&Path>,
    turn: &Turn<'_>,
    tr: &Translator,
) -> u64 {
    let child = turn.child;
    let route = match meta(host, child, ROUTE_META_KEY) {
        Ok(stored) => stored.and_then(|s| To::decode(&s, turn.generation)),
        Err(e) => {
            tracing::warn!("pi result: route of s{child} could not be read: {e}");
            return 1;
        }
    };
    let Some(route) = route else { return 0 };
    let Some(completion) = turn.completion(host) else {
        return 0;
    };
    match route {
        To::Surface { parent, session } => {
            to_surface(host, dir, child, parent, &session, completion, tr)
        }
        To::Codex { receiver } => to_codex(host, dir, child, &receiver, completion),
    }
}

fn to_surface<H: HostCall>(
    host: &H,
    dir: Option<&Path>,
    child: u32,
    parent: u32,
    session: &str,
    mut completion: Value,
    tr: &Translator,
) -> u64 {
    let Some(dir) = dir else {
        tracing::warn!("pi result of s{child} is lost: the plugin has no data directory");
        return 1;
    };
    completion["parent_session"] = json!(session);
    let mut failures = 0;
    // 조회 실패를 부모 없음으로 낮추지 않는다. 그때는 줄을 쓴다.
    let gone =
        remote_results::suppression(host, parent, None, PI_SESSION_META).unwrap_or_else(|e| {
            tracing::warn!("pi result of s{child}: parent lookup failed: {e}");
            failures += 1;
            None
        });
    let stored = remote_results::receive(dir, parent, child, &completion, gone, |stored| {
        let now =
            remote_results::parent_session(host, parent, PI_SESSION_META).unwrap_or_else(|e| {
                tracing::warn!("pi result of s{child}: parent session lookup failed: {e}");
                None
            });
        let kind = if now.as_deref() == Some(session) {
            NoticeKind::Result
        } else {
            NoticeKind::ResultForSession
        };
        let line = t_args(
            tr,
            kind.message_key(),
            &[
                ("{target}", &child.to_string()),
                ("{id}", &stored.id),
                ("{status}", stored.status),
                ("{session}", session),
            ],
        );
        notice::append(parent, kind, &line).map_err(|e| format!("completion log of s{parent}: {e}"))
    });
    if let Err(e) = stored {
        tracing::warn!("pi result of s{child} was not announced: {e}");
        failures += 1;
    }
    failures
}

fn to_codex<H: HostCall>(
    host: &H,
    dir: Option<&Path>,
    child: u32,
    receiver: &str,
    completion: Value,
) -> u64 {
    let mut request = completion.clone();
    request["receiver_id"] = json!(receiver);
    let Err(e) = host.call_within("codex.deliver", request, DELIVER_TIMEOUT) else {
        return 0;
    };
    tracing::warn!("pi result of s{child}: codex.deliver failed: {e}");
    let kept = match dir {
        Some(dir) => {
            remote_results::keep_undelivered(dir, child, &completion, "codex_deliver_failed")
                .map(|_| ())
        }
        None => Err("the plugin has no data directory".to_owned()),
    };
    match kept {
        Ok(()) => 1,
        Err(e) => {
            tracing::warn!("pi result of s{child} is lost: {e}");
            2
        }
    }
}

/// `pi.result`: id가 있으면 본문까지 담은 그 결과, 없으면 본문을 뺀 목록.
pub(crate) fn handle_result(
    dir: Option<&Path>,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let dir = dir.ok_or_else(|| IpcMethodError::new(tr.t("pi.result.no_data_dir")))?;
    remote_results::query(dir, params).map_err(|e| match e {
        QueryError::BadId(id) => {
            IpcMethodError::invalid_params(&tr.t_replace("pi.result.bad_id", "{id}", &id))
        }
        QueryError::NotFound(id) => {
            IpcMethodError::invalid_params(&tr.t_replace("pi.result.not_found", "{id}", &id))
        }
        QueryError::Io(message) => IpcMethodError::new(message),
    })
}
