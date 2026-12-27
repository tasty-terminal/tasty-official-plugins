//! 턴이 진행 중인지를 호스트의 작업 표시(`surface.set_busy`)로 보고한다. 호스트는 (surface, 플러그인)마다
//! 마지막 값 하나만 두므로 겹친 턴은 훅 처리기가 상태를 정할 때 가린다.
//!
//! 보고 실패는 훅을 중단시키지 않고 `host_call_failures` 에도 세지 않는다. 이 메서드가 없는 호스트와 이미 닫힌
//! surface, 원격 mirror 는 거절로 답한다.

use serde_json::json;
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::PluginError;

/// `surface_id` 의 턴이 진행 중인지를 한 번 보고한다. 응답의 `busy` 는 전경 프로세스와 다른 플러그인의 보고까지
/// 합친 값이라 `false` 를 보낸 뒤 `true` 가 와도 다시 보내지 않는다.
pub(crate) fn report<H: HostCall>(host: &H, surface_id: u32, busy: bool) {
    match host.call(
        "surface.set_busy",
        json!({ "surface_id": surface_id, "busy": busy }),
    ) {
        Ok(reply) => tracing::debug!(
            "claude s{surface_id}: reported busy={busy}, the surface shows busy={}",
            reply["busy"]
        ),
        Err(e @ PluginError::HostCall { .. }) => {
            tracing::debug!("claude s{surface_id}: the host refused busy={busy}: {e}");
        }
        Err(e) => tracing::warn!("claude s{surface_id}: reporting busy={busy} failed: {e}"),
    }
}

/// 보낸 호출 목록의 마지막 상태를 따라 보고한다. `active` 면 진행 중, `idle` 이면 끝이다. 입력 대기는 턴이 끝난
/// 것이 아니므로 앞선 보고를 그대로 둔다. 상태를 바꾸지 않는 목록은 보고하지 않는다.
pub(crate) fn follow<H: HostCall>(host: &H, calls: &[crate::hook::HostCall]) {
    let last = calls.iter().rev().find_map(|call| match call {
        crate::hook::HostCall::SetState { surface_id, state } => Some((*surface_id, *state)),
        _ => None,
    });
    match last {
        Some((surface_id, "active")) => report(host, surface_id, true),
        Some((surface_id, "idle")) => report(host, surface_id, false),
        _ => {}
    }
}
