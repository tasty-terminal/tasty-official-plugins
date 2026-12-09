//! 호스트가 물은 surface 가 없어서 호출을 거절했는지 가른다. 감시·idle 회차가 그 surface 를 더 묻지 않을 근거다.
//!
//! 호스트 공용 판별([`tasty_utils::target::says_no_live_target`])은 id 경계를 지켜 id 7 을 물을 때 id 70 의 거절을
//! 받아들이지 않는다. 이 모듈은 거절 문구가 물은 id 로 시작하는지를 더 봐서, 다른 오류 문구 안에 인용된 거절을 뺀다.

use tasty_plugin_sdk::PluginError;

/// 호출 오류가 `surface` 를 찾지 못한 호스트의 거절인가. 연결 끊김·시간 초과와 다른 거절은 거짓이다.
pub(crate) fn rejects(error: &PluginError, surface: u32) -> bool {
    let PluginError::HostCall { message, .. } = error else {
        return false;
    };
    let id = u64::from(surface);
    tasty_utils::target::says_no_live_target(message, "surface", id)
        && message.starts_with(&format!("no live surface {id} (named by '"))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tasty_utils::target::unowned_target_message;

    use super::*;

    fn host_call(message: impl Into<String>) -> PluginError {
        PluginError::HostCall {
            method: "terminal.parent".into(),
            message: message.into(),
            code: Some(-32602),
        }
    }

    /// 호스트가 만드는 문구를 그대로 알아본다. 호스트 문구가 바뀌면 이 시험이 먼저 깨진다.
    #[test]
    fn the_host_rejection_for_the_asked_surface_is_recognised() {
        let e = host_call(unowned_target_message("surface", 7, "terminal.parent"));
        assert!(rejects(&e, 7));
    }

    /// id 7 을 물을 때 id 70 의 거절과 뒤 구분자가 없는 문구는 거짓이다. id 70 에는 참이다.
    #[test]
    fn a_longer_id_that_starts_with_the_asked_one_is_not_a_match() {
        let seventy = host_call(unowned_target_message("surface", 70, "terminal.parent"));
        assert!(!rejects(&seventy, 7));
        assert!(rejects(&seventy, 70));
        assert!(!rejects(
            &host_call("no live surface 7x (named by 'terminal.parent')"),
            7
        ));
        assert!(!rejects(&host_call("no live surface 7"), 7));
    }

    /// 다른 오류 문구 안에 인용된 거절은 그 호출의 대상 부재가 아니다.
    #[test]
    fn a_quoted_rejection_inside_another_error_is_not_a_match() {
        let quoted = format!(
            "remote call failed: {}",
            unowned_target_message("surface", 7, "terminal.parent")
        );
        assert!(!rejects(&host_call(quoted), 7));
    }

    #[test]
    fn another_surface_or_another_kind_is_not_a_match() {
        let e = host_call(unowned_target_message("surface", 7, "terminal.parent"));
        assert!(!rejects(&e, 8));
        let pane = host_call(unowned_target_message("pane", 7, "pane.focus"));
        assert!(!rejects(&pane, 7));
    }

    /// 일시 오류는 대상 부재가 아니다.
    #[test]
    fn transient_errors_are_not_a_match() {
        assert!(!rejects(&host_call("connection reset"), 7));
        assert!(!rejects(
            &PluginError::HostCallTimeout {
                method: "terminal.parent".into(),
                timeout: Duration::from_secs(5),
            },
            7
        ));
        assert!(!rejects(&PluginError::HostClosed, 7));
    }
}
