//! 호스트가 물은 surface 가 없어서 호출을 거절했는지 가른다. 감시·idle 회차가 그 surface 를 더 묻지 않을 근거다.
//!
//! 판정은 [`tasty_plugin_agent_common::host_call::rejects_as_gone`] 이 정본이다(원격 결과 수신도 같은 기준을 쓴다).

use tasty_plugin_sdk::PluginError;

/// 호출 오류가 `surface` 를 찾지 못한 호스트의 거절인가. 연결 끊김·시간 초과와 다른 거절은 거짓이다.
pub(crate) fn rejects(error: &PluginError, surface: u32) -> bool {
    tasty_plugin_agent_common::host_call::rejects_as_gone(error, surface)
}
