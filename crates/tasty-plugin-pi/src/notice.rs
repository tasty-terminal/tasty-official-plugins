//! 부모 완료 로그에 남기는 pi 자식 알림의 종류와 타입. 줄마다 타입 표지를 붙여 reader가 언어와 무관하게 거른다.

use tasty_utils::notify::NoticeType;

/// 완료 로그에 쓰는 pi 알림 종류.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoticeKind {
    /// 일을 시작한 뒤 턴이 끝났다.
    TurnEnded,
    /// 입력을 기다린다. 부모가 답해야 하므로 warning이다.
    NeedsInput,
    /// 터미널의 셸 프로세스가 끝났다.
    Exited,
    /// 자식의 턴 결과를 저장했다. 줄에는 결과 id만 싣는다.
    Result,
    /// 같은 결과 줄인데, 지금 부모 세션이 지시한 세션과 다르거나 알 수 없어 지시한 세션 id를 함께 적는다.
    ResultForSession,
}

impl NoticeKind {
    pub(crate) fn notice_type(self) -> NoticeType {
        match self {
            Self::TurnEnded | Self::Result | Self::ResultForSession => NoticeType::Info,
            Self::NeedsInput => NoticeType::Warning,
            Self::Exited => NoticeType::Error,
        }
    }

    /// 이 종류의 문구 키.
    pub(crate) fn message_key(self) -> &'static str {
        match self {
            Self::TurnEnded => "pi.notify.turn_ended",
            Self::NeedsInput => "pi.notify.needs_input",
            Self::Exited => "pi.notify.exited",
            Self::Result => "pi.notify.result",
            Self::ResultForSession => "pi.notify.result_for_session",
        }
    }
}

/// 부모 완료 로그에 종류의 타입 표지를 붙여 한 줄을 쓴다.
#[cfg(not(test))]
pub(crate) fn append(caller_surface: u32, kind: NoticeKind, line: &str) -> std::io::Result<()> {
    tasty_utils::notify::append_notice(caller_surface, kind.notice_type(), line)
}

/// 시험은 실제 완료 로그에 쓰지 않고 이 스레드의 기록에 남긴다. 표지는 실제 쓰기와 같게 붙인다.
#[cfg(test)]
pub(crate) fn append(caller_surface: u32, kind: NoticeKind, line: &str) -> std::io::Result<()> {
    test_log::append(
        caller_surface,
        tasty_utils::notify::notice_line(kind.notice_type(), line),
    )
}

/// 시험 기록. 호스트 호출과 부모 로그 쓰기를 한 순서 목록에 남겨 둘의 순서를 비교한다.
#[cfg(test)]
pub(crate) mod test_log {
    use std::cell::{Cell, RefCell};

    use serde_json::{Value, json};

    /// 기록 목록에서 부모 로그 쓰기를 나타내는 이름.
    pub(crate) const APPEND: &str = "append";
    /// 실패한 부모 로그 쓰기 시도. 쓰기를 건너뛴 경우와 구별한다.
    pub(crate) const APPEND_FAILED: &str = "append_failed";

    thread_local! {
        static JOURNAL: RefCell<Vec<(String, Value)>> = const { RefCell::new(Vec::new()) };
        static FAIL_NEXT: Cell<bool> = const { Cell::new(false) };
    }

    /// 호스트 호출 하나를 기록한다.
    pub(crate) fn host_call(method: &str, params: &Value) {
        JOURNAL.with(|j| j.borrow_mut().push((method.to_owned(), params.clone())));
    }

    /// 다음 쓰기 한 번을 실패시킨다. 실패한 시도는 `APPEND_FAILED`로 기록에 남는다.
    pub(crate) fn fail_next_append() {
        FAIL_NEXT.with(|f| f.set(true));
    }

    pub(super) fn append(caller_surface: u32, line: String) -> std::io::Result<()> {
        let failed = FAIL_NEXT.with(|f| f.replace(false));
        let name = if failed { APPEND_FAILED } else { APPEND };
        JOURNAL.with(|j| {
            j.borrow_mut().push((
                name.to_owned(),
                json!({ "caller_surface": caller_surface, "line": line }),
            ))
        });
        if failed {
            return Err(std::io::Error::other("injected write failure"));
        }
        Ok(())
    }

    /// 이 스레드의 기록을 꺼내고 비운다. 쓰이지 않은 실패 주입이 남아 있으면 시험이 실패한다.
    pub(crate) fn take() -> Vec<(String, Value)> {
        assert!(
            !FAIL_NEXT.with(Cell::get),
            "an injected write failure was never used"
        );
        JOURNAL.with(|j| std::mem::take(&mut *j.borrow_mut()))
    }
}
