//! 부모에게 자식의 턴 종료·입력 대기·종료를 알린다. spawn·tell이 완료 그룹을 무장하고, 훅이 실행하는
//! `tasty pi notify-done`이 줄을 쓸지 정한다. 판정과 재무장은 공용 `completion_gate`가 맡는다.

use serde_json::{Value, json};
use tasty_plugin_agent_common::completion_gate::{
    self, Decision, Group, HookEvents, Tail, Threshold,
};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::{IpcMethodError, i18n::Translator};

use crate::caller::{self, Caller};
use crate::handlers::{optional_u32, require_target_surface, require_u32, t_args};
use crate::hook;
use crate::notice::{self, NoticeKind};
use crate::result::{self, To};

/// 완료 그룹의 이벤트별 호스트 훅 이름. 턴 종료·입력 대기는 매니페스트에 선언하고 종료는 호스트 내장이다.
pub(crate) const HOOK_EVENTS: HookEvents = HookEvents {
    idle: "pi-idle",
    input: "needs-input",
    exit: "process-exit",
};

/// 활동 순번 meta 키. pi의 hook 처리기가 새 활동마다 1 올린다.
pub(crate) const ACTIVITY_SEQ_META_KEY: &str = "pi-activity-seq";

/// pi가 쓰는 활동 순번의 상한. 완료 그룹은 읽은 순번에 1을 더한 문턱을 훅 명령에 싣고 CLI는 그 값을 i64로
/// 읽으므로, 순번이 이 값을 넘지 않아야 다음 무장의 문턱도 i64 안에 든다.
pub(crate) const SEQ_CAP: i64 = i64::MAX - 1;

/// 활동 순번을 읽어 상한으로 자른다. 외부에서 더 큰 값을 넣었어도 문턱이 i64를 넘지 않는다.
fn capped_activity_seq<H: HostCall>(host: &H, target: u32) -> u64 {
    completion_gate::activity_seq(host, target, ACTIVITY_SEQ_META_KEY).min(SEQ_CAP as u64)
}

/// 완료 그룹의 명령 종류.
pub(crate) const KINDS: [&str; 2] = ["spawn", "tell"];

/// 같은 부모·대상이 공유하는 훅 명령 앞부분. 끝이 `--command `이고 뒤에 종류와 꼬리가 붙는다.
pub(crate) fn group_prefix(caller: u32, target: u32) -> String {
    format!("tasty pi notify-done --caller-surface {caller} --target-surface {target} --command ")
}

pub(crate) fn group<'a>(target: u32, prefix: &'a str, kind: &'a str) -> Group<'a> {
    Group {
        target,
        prefix,
        kind,
        events: HOOK_EVENTS,
        seq_key: ACTIVITY_SEQ_META_KEY,
        agent: "pi",
    }
}

/// 새 자식의 완료 그룹을 무장한다. 새 surface라 첫 활동부터 센다. 무장 id를 돌려준다.
pub(crate) fn arm_spawn<H: HostCall>(host: &H, parent: u32, child: u32) -> (String, u64) {
    let prefix = group_prefix(parent, child);
    let done_from = capped_activity_seq(host, child) + 1;
    let arm = completion_gate::arm(
        host,
        &group(child, &prefix, "spawn"),
        Threshold::once(done_from),
        true,
    );
    (prefix, arm)
}

/// 이번 무장의 남은 훅만 지운다. 같은 그룹의 다른 무장과 다른 그룹은 건드리지 않는다. 실패는 로그만 남긴다.
pub(crate) fn reclaim<H: HostCall>(host: &H, target: u32, prefix: &str, arm: u64) {
    let hooks = match host.call("hook.list", json!({ "surface_id": target })) {
        Ok(v) => v.as_array().cloned().unwrap_or_default(),
        Err(e) => {
            tracing::warn!("pi hook.list failed while reclaiming arm {arm}: {e}");
            return;
        }
    };
    for hook_id in completion_gate::arm_members(&hooks, prefix, arm) {
        if let Err(e) = host.call("hook.unset", json!({ "hook_id": hook_id })) {
            tracing::warn!("pi hook.unset {hook_id} failed while reclaiming arm {arm}: {e}");
        }
    }
}

/// 이 tell로 시작한 턴의 결과를 받을 곳. Codex 호출이면 대상이 그 대화의 자식인지 확인한다. pi 호출은 호출자
/// surface가 받는다. 그 밖의 호출자와 받을 surface가 없는 pi 호출은 결과를 받지 않는다.
fn tell_receiver<H: HostCall>(
    host: &H,
    params: &Value,
    target: u32,
    caller_surface: Option<u32>,
    memory: &hook::Memory,
    tr: &Translator,
) -> Result<Option<To>, IpcMethodError> {
    match caller::read(params, tr)? {
        Some(Caller::Codex { context }) => {
            let parent = caller::codex_parent(host, &context, tr)?;
            parent.require_child(host, target, tr)?;
            Ok(Some(To::Codex {
                receiver: parent.receiver,
            }))
        }
        Some(Caller::Pi { session }) => Ok(caller_surface
            .filter(|_| result::can_store(memory.results()))
            .map(|parent| To::Surface { parent, session })),
        None => Ok(None),
    }
}

/// 대상 pi에 메시지를 보낸다. 보내기 전에 결과 경로를 이번 호출자로 바꾸거나 끊는다. `caller_surface`가 있으면
/// 보내기 전에 문턱을 정하고, 보낸 뒤 그 호출자의 완료 그룹을 무장한다. 보내기에 실패하면 무장하지 않고 이전
/// 무장을 그대로 두며, 메시지가 가지 않았다고 확정되면 경로도 되돌린다.
pub(crate) fn handle_tell<H: HostCall>(
    host: &H,
    params: &Value,
    tr: &Translator,
    memory: &hook::Memory,
) -> Result<Value, IpcMethodError> {
    let target = require_target_surface(params, tr)?;
    let message = match params.get("message") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => {
            return Err(IpcMethodError::invalid_params(&tr.t_replace(
                "pi.params.missing",
                "{key}",
                "message",
            )));
        }
        Some(other) => {
            return Err(IpcMethodError::invalid_params(&t_args(
                tr,
                "pi.params.not_a_string",
                &[("{key}", "message"), ("{raw}", &other.to_string())],
            )));
        }
    };
    let caller = optional_u32(params, "caller_surface", tr)?;
    let to = tell_receiver(host, params, target, caller, memory, tr)?;
    let armed = caller.map(|caller| {
        let state = completion_gate::target_state(host, target);
        let seq = capped_activity_seq(host, target);
        let threshold = completion_gate::threshold(state.as_deref(), seq, false);
        (caller, threshold)
    });
    let route = result::rebind_tell(host, target, to.as_ref())?;
    let resp = match host.call(
        "terminal.tell",
        json!({ "surface": target, "text": message }),
    ) {
        Ok(resp) => resp,
        Err(e) => {
            route.undo_if_not_sent(host, &e);
            return Err(e.into());
        }
    };
    if let Some((caller, threshold)) = armed {
        let prefix = group_prefix(caller, target);
        completion_gate::arm(host, &group(target, &prefix, "tell"), threshold, true);
    }
    Ok(resp)
}

/// 완료 훅 하나를 처리한다. 판정대로 부모 로그에 한 줄을 쓰거나 쓰지 않고, 자기 이벤트의 훅을 다시 걸거나
/// 덮인 무장을 치운다. `written`은 줄을 실제로 썼는지다.
pub(crate) fn handle_notify_done<H: HostCall>(
    host: &H,
    params: &Value,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let caller = require_u32(params, "caller_surface", tr)?;
    let target = require_u32(params, "target_surface", tr)?;
    let kind = match params.get("command").and_then(Value::as_str) {
        Some(k) if KINDS.contains(&k) => k.to_owned(),
        _ => {
            return Err(IpcMethodError::invalid_params(
                &tr.t_replace(
                    "pi.notify.bad_command",
                    "{raw}",
                    &params
                        .get("command")
                        .map(Value::to_string)
                        .unwrap_or_default(),
                ),
            ));
        }
    };
    // 다시 거는 훅 명령은 이 두 값을 그대로 싣고, CLI는 그 값을 i64로 읽는다. 그보다 큰 값을 받으면 다음 발화를
    // CLI가 거절하므로 처음부터 받지 않는다.
    for key in ["done_from", "arm"] {
        if let Some(n) = params.get(key).and_then(Value::as_u64)
            && n > i64::MAX as u64
        {
            return Err(IpcMethodError::invalid_params(&t_args(
                tr,
                "pi.notify.tail_too_large",
                &[("{key}", key), ("{raw}", &n.to_string())],
            )));
        }
    }
    // 꼬리 없는 옛 형식 훅은 pi에 없다. 꼬리를 읽지 못하면 거절한다.
    let Some(tail) = Tail::of_params(params) else {
        return Err(IpcMethodError::invalid_params(tr.t("pi.notify.bad_tail")));
    };
    let _serial = completion_gate::serialize();
    let prefix = group_prefix(caller, target);
    let group = group(target, &prefix, &kind);
    let evaluation = completion_gate::evaluate(host, &group, tail, false, || {});
    let line = match evaluation.verdict.decision {
        Decision::Done => Some(NoticeKind::TurnEnded),
        Decision::NeedsInput => Some(NoticeKind::NeedsInput),
        Decision::Exited => Some(NoticeKind::Exited),
        Decision::Skip => None,
    };
    let written = match line {
        Some(k) => {
            let text = t_args(
                tr,
                k.message_key(),
                &[("{target}", &target.to_string()), ("{kind}", &kind)],
            );
            match notice::append(caller, k, &text) {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!("pi notify-done completion-log append failed: {e}");
                    false
                }
            }
        }
        None => false,
    };
    completion_gate::finish(host, &group, tail, evaluation.verdict);
    Ok(json!({ "written": written }))
}
