//! 훅·게이트 호출의 입구 판정. 지금 surface를 가진 실행의 호출만 받는다.
//!
//! 훅 명령은 `--run "r:${TASTY_CLAUDE_RUN_ID-}"`를 붙여 자기를 낸 실행을 알린다. `r:<실행 ID>`는 helper가
//! 띄운 관리 실행, `r:`는 직접 실행한 `claude`, 인자 없음은 이 기능 전에 설치된 훅(구형 훅)이다. 같은
//! 세션 ID를 다른 계정으로 재개한 뒤 앞 실행이 늦게 낸 훅이 새 실행의 상태·복원 값을 바꾸지 않게 한다.
//!
//! - `r:<실행 ID>`: 소유 기록([`meta::RUN_META_KEY`])의 실행 ID와 같을 때만 받는다(끝난 기록이어도 같은
//!   실행의 늦은 훅이다). 기록이 없거나 다르면 버린다.
//! - `r:`: 소유 실행이 살아 있으면 버린다. 기록이 없거나 끝났거나 죽었으면 받는다(죽었으면 끝남으로 적는다).
//! - 구형 훅: 실행을 가릴 수 없다. 소유 실행이 살아 있으면 그 실행의 훅으로 받는다.

use serde_json::Value;
use tasty_plugin_agent_common::host_call::HostCall;

use super::meta::{self, RunRecord};

/// 훅 인자 이름. 매니페스트 `hook_args`·`checklist_hook_args`의 `run`이다.
pub(crate) const RUN_PARAM: &str = "run";

/// 훅 명령에 붙이는 인자. 값 앞의 `r:`는 변수가 비었을 때도 값이 빈 문자열이 되지 않게 한다.
pub(crate) const RUN_HOOK_ARG: &str = "--run \"r:${TASTY_CLAUDE_RUN_ID-}\"";

const RUN_PREFIX: &str = "r:";

/// 훅이 알린 실행.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Caller {
    /// helper가 띄운 실행. 값은 실행 ID다.
    Managed(String),
    /// 직접 실행한 `claude`.
    Direct,
    /// `--run`이 없는 훅.
    OldHook,
}

impl Caller {
    pub(crate) fn of(params: &Value) -> Caller {
        match params.get(RUN_PARAM).and_then(Value::as_str) {
            None => Caller::OldHook,
            Some(value) => match value.strip_prefix(RUN_PREFIX) {
                Some("") => Caller::Direct,
                Some(id) => Caller::Managed(id.to_owned()),
                // 형식이 다른 값은 이 기능의 훅이 낸 값이 아니다. 구형 훅처럼 다룬다.
                None => Caller::OldHook,
            },
        }
    }
}

/// 입구 판정 결과.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Entry {
    /// 받는다. 소유 실행의 호출이면 그 기록이다.
    Accept { owner: Option<RunRecord> },
    /// 버린다. 호스트에 아무것도 쓰지 않는다.
    Drop { reason: &'static str },
}

/// surface의 소유 기록을 읽어 판정한다. 직접 실행이나 구형 훅이 죽은 소유 실행을 보면 그 기록을 끝남으로 적는다.
pub(crate) fn judge<H: HostCall>(host: &H, surface_id: u32, caller: &Caller) -> Entry {
    let record = meta::read_run(host, surface_id);
    let (entry, ended) = decide(caller, record, |r| r.live());
    if let Some(record) = ended {
        meta::mark_ended(host, surface_id, record);
    }
    entry
}

/// 판정 본문. `live`는 기록이 살아 있는지 본다. 끝남으로 적어야 할 기록을 함께 돌려준다.
pub(crate) fn decide(
    caller: &Caller,
    record: Option<RunRecord>,
    live: impl Fn(&RunRecord) -> bool,
) -> (Entry, Option<RunRecord>) {
    match caller {
        Caller::Managed(id) => match record {
            Some(r) if &r.run_id == id => (Entry::Accept { owner: Some(r) }, None),
            _ => (
                Entry::Drop {
                    reason: "a hook of a run that no longer owns the surface",
                },
                None,
            ),
        },
        Caller::Direct => match record {
            Some(r) if live(&r) => (
                Entry::Drop {
                    reason: "a direct claude hook while a managed run owns the surface",
                },
                None,
            ),
            Some(r) if !r.ended => (Entry::Accept { owner: None }, Some(r)),
            _ => (Entry::Accept { owner: None }, None),
        },
        Caller::OldHook => match record {
            Some(r) if live(&r) => (Entry::Accept { owner: Some(r) }, None),
            Some(r) if !r.ended => (Entry::Accept { owner: None }, Some(r)),
            _ => (Entry::Accept { owner: None }, None),
        },
    }
}

/// 게이트 호출(`claude.checklist_hook`)을 버리는가. 버린 호출은 회차 상태·보류 idle을 건드리지 않고 block 없음으로
/// 끝난다. 그 호출을 낸 실행은 이미 surface를 가지지 않아 게이트를 걸 대상이 없다.
pub(crate) fn drops_gate_call<H: HostCall>(host: &H, params: &Value) -> bool {
    let Some(surface_id) = crate::checklist::surface_id_param(params) else {
        return false;
    };
    match judge(host, surface_id, &Caller::of(params)) {
        Entry::Accept { .. } => false,
        Entry::Drop { reason } => {
            tracing::info!("claude checklist-hook s{surface_id}: {reason} — ignored");
            true
        }
    }
}

/// SessionEnd가 실행을 끝내는 사유인가. `clear`·`resume`은 같은 프로세스가 이어진다.
pub(crate) fn session_end_ends_run(reason: Option<&str>) -> bool {
    !matches!(reason, Some("clear" | "resume"))
}

/// 전경 프로세스 이름이 helper 실행 파일인가(대소문자·`.exe` 무시).
pub(crate) fn is_helper_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let stem = super::line::HELPER_NAME.trim_end_matches(".exe");
    lower.strip_suffix(".exe").unwrap_or(&lower) == stem
}

/// 전경이 이 surface를 가진 helper인가. Windows의 helper는 자식 `claude`를 기다리므로 전경 이름이 helper다
/// (Unix는 helper가 자기를 `claude`로 바꿔 이 경우가 없다). 이름이 helper이고 pid가 살아 있는 소유 실행의 pid와
/// 같을 때만 참이다.
pub(crate) fn owned_helper_foreground<H: HostCall>(
    host: &H,
    surface_id: u32,
    name: &str,
    pid: Option<u64>,
) -> bool {
    is_helper_name(name)
        && pid.is_some_and(|pid| {
            meta::read_run(host, surface_id).is_some_and(|r| owns_pid(&r, pid, |r| r.live()))
        })
}

/// 기록이 그 pid의 살아 있는 실행인가.
pub(crate) fn owns_pid(record: &RunRecord, pid: u64, live: impl Fn(&RunRecord) -> bool) -> bool {
    u64::from(record.pid) == pid && live(record)
}
