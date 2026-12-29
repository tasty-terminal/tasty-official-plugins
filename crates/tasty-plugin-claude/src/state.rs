//! session-start 시각을 저장하고 stop/session-end에서 경과 시간을 계산한다.
//! 메인 턴이 띄운 백그라운드 작업 기록도 함께 둔다.
//! 메모리에서만 보관하므로 플러그인을 재시작하면 기록이 사라진다. 활동 순번과 작업 중 세션은 surface meta 에도
//! 남겨 재시작 뒤 이어 간다.

use std::collections::{HashMap, HashSet};

/// 훅 처리기와 Stop 확정 스레드가 함께 잠근다. poison 은 한 번 알리고 기존 상태를 계속 쓴다.
pub(crate) fn lock_state(
    state: &std::sync::Mutex<ClaudeState>,
) -> std::sync::MutexGuard<'_, ClaudeState> {
    const WHAT: &str = "the claude wall-time state";
    static REPORTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    tasty_utils::poison::recover_mutex(state.lock(), WHAT, &REPORTED)
}

/// `needs_input` 의 원인. 원인마다 풀리는 때가 달라 따로 기록한다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputWait {
    /// AskUserQuestion 의 답.
    Question,
    /// 권한 대화상자의 답. 요청한 쪽(메인·서브에이전트)의 도구 묶음이 끝나면 풀린 것이다.
    Permission,
    /// 풀렸다는 신호가 없는 대기. 턴 경계까지 둔다.
    UntilTurn,
}

/// 권한 요청을 낸 메인 스레드의 이름. 서브에이전트는 `agent_id` 다.
const MAIN_THREAD: &str = "";

/// surface 하나에 열려 있는 입력 대기.
#[derive(Debug, Default)]
struct InputWaits {
    question: bool,
    permission: bool,
    until_turn: bool,
    /// 권한 요청을 내고 도구 묶음을 아직 끝내지 않은 쪽. 권한 알림에는 누구의 요청인지가 없어 따로 기록한다.
    requesters: HashSet<String>,
}

#[derive(Debug, Default)]
pub struct ClaudeState {
    /// surface → session-start 시각 (unix ms).
    wall_time_starts: HashMap<u32, u64>,
    /// 메인 턴이 띄운 백그라운드 작업. `StopFailure` 가 대기인지 가린다.
    pub(crate) background: crate::background_tasks::BackgroundTasks,
    /// surface → 활동 순번. 처음 올릴 때 meta 에서 읽어 이어 간다.
    activity: HashMap<u32, u64>,
    /// surface → 열려 있는 입력 대기. 한 원인이 풀렸을 때 다른 대기가 남았는지 가린다.
    input_waits: HashMap<u32, InputWaits>,
    /// surface → 이 플러그인 실행이 세션 시작 뒤 보낸 첫 프롬프트. 같은 세션의 SessionStart 중복을 거르고
    /// 제출 대기를 둔다. 그 세션이 끝나거나 다른 세션이 시작하면 지운다.
    pub(crate) first_prompts: HashMap<u32, crate::first_prompt::Run>,
    /// surface → 상태를 마지막으로 `active` 로 둔 세션(`None` 은 없음). 그 세션의 턴 종료·세션 종료가 지운다. 다른
    /// 세션의 턴 종료가 그 세션의 작업 중 상태를 덮지 않게 하는 데 쓴다. surface meta 에도 남겨, 이 프로세스에서 처음
    /// 볼 때 meta 에서 읽어 이어 간다(항목이 없으면 아직 읽지 않음).
    working: HashMap<u32, Option<String>>,
}

impl ClaudeState {
    pub fn new() -> Self {
        Self::default()
    }

    /// `session-start` 시각을 기록.
    pub fn mark_session_start(&mut self, surface: u32, ts_ms: u64) {
        self.wall_time_starts.insert(surface, ts_ms);
    }

    /// 시작 시각을 꺼내 경과 시간을 반환한다. 기록이 없으면 None이다.
    pub fn take_wall_time(&mut self, surface: u32, now_ms: u64) -> Option<u64> {
        let start = self.wall_time_starts.remove(&surface)?;
        Some(now_ms.saturating_sub(start))
    }

    /// 활동 순번을 1 올려 돌려준다. 이 프로세스에서 처음이면 `stored`(meta 의 값)에서 이어 간다.
    pub fn next_activity(&mut self, surface: u32, stored: impl FnOnce() -> u64) -> u64 {
        let seq = self.activity.entry(surface).or_insert_with(stored);
        *seq += 1;
        *seq
    }

    /// 이 프로세스가 아는 활동 순번. 아직 올린 적이 없으면 `None` 이다(meta 에서 읽는다).
    pub fn activity_of(&self, surface: u32) -> Option<u64> {
        self.activity.get(&surface).copied()
    }

    /// 입력 대기를 연다. 질문 하나에 권한 알림이 함께 오므로, 질문 대기 중의 권한 대기는 다른 쪽(서브에이전트)의
    /// 권한 요청이 남아 있을 때만 연다.
    pub(crate) fn open_input_wait(&mut self, surface: u32, wait: InputWait) {
        let waits = self.input_waits.entry(surface).or_default();
        match wait {
            InputWait::Question => waits.question = true,
            InputWait::Permission => {
                waits.permission |=
                    !waits.question || waits.requesters.iter().any(|r| r != MAIN_THREAD);
            }
            InputWait::UntilTurn => waits.until_turn = true,
        }
    }

    pub fn is_asking(&self, surface: u32) -> bool {
        self.input_waits.get(&surface).is_some_and(|w| w.question)
    }

    pub(crate) fn has_input_wait(&self, surface: u32) -> bool {
        self.input_waits
            .get(&surface)
            .is_some_and(|w| w.question || w.permission || w.until_turn)
    }

    /// 요청한 쪽이 기록된 권한 대기가 열려 있는지. 그 쪽의 도구 묶음이나 종료가 이 대기를 닫는다. 요청 기록이 없는 권한
    /// 대기와 질문·턴까지 남는 대기는 백그라운드 작업을 기다리는 동안 닫아 줄 훅이 없어 세지 않는다.
    pub(crate) fn permission_answer_pending(&self, surface: u32) -> bool {
        self.input_waits
            .get(&surface)
            .is_some_and(|w| w.permission && !w.requesters.is_empty())
    }

    /// 질문에 답했다.
    pub(crate) fn close_question(&mut self, surface: u32) {
        if let Some(waits) = self.input_waits.get_mut(&surface) {
            waits.question = false;
        }
    }

    /// `agent`(`None` 은 메인 스레드)가 권한을 요청했다.
    pub(crate) fn permission_requested(&mut self, surface: u32, agent: Option<&str>) {
        self.input_waits
            .entry(surface)
            .or_default()
            .requesters
            .insert(agent.unwrap_or(MAIN_THREAD).to_string());
    }

    /// `agent`(`None` 은 메인 스레드)의 도구 묶음이나 서브에이전트가 끝났다. 그 쪽의 대화상자는 모두 답을 받았다.
    /// 다른 쪽의 권한 요청이 남아 있으면 권한 대기는 그대로 둔다. 권한 요청 기록이 없는 서브에이전트는 아무것도 풀지
    /// 않는다. 대기를 하나라도 닫았으면 참이다.
    pub(crate) fn tools_finished(&mut self, surface: u32, agent: Option<&str>) -> bool {
        let Some(waits) = self.input_waits.get_mut(&surface) else {
            return false;
        };
        let requested = waits.requesters.remove(agent.unwrap_or(MAIN_THREAD));
        let main = agent.is_none();
        let mut closed = false;
        if main {
            closed |= std::mem::take(&mut waits.question);
        }
        if (main || requested) && waits.requesters.is_empty() {
            closed |= std::mem::take(&mut waits.permission);
        }
        closed
    }

    /// 턴 경계. 대기와 권한 요청 기록을 모두 지운다.
    pub(crate) fn clear_input_waits(&mut self, surface: u32) {
        self.input_waits.remove(&surface);
    }

    /// `session` 이 surface 의 상태를 `active` 로 두었다. 기록이 바뀌었으면(meta 에 새로 써야 하면) 참이다.
    /// `stored` 는 이 프로세스에서 처음 볼 때 meta 의 값을 읽는다(읽기 실패는 `None`).
    pub fn set_working(
        &mut self,
        surface: u32,
        session: &str,
        stored: impl FnOnce() -> Option<Option<String>>,
    ) -> bool {
        let changed = self.working_of(surface, stored) != Some(Some(session));
        self.working.insert(surface, Some(session.to_string()));
        changed
    }

    /// `session` 의 턴이나 세션이 끝났다. 다른 세션이 작업 중으로 둔 기록은 그대로 둔다. 기록을 지웠으면(meta 에서도
    /// 지워야 하면) 참이다.
    pub fn end_working(
        &mut self,
        surface: u32,
        session: &str,
        stored: impl FnOnce() -> Option<Option<String>>,
    ) -> bool {
        if !self.is_working(surface, session, stored) {
            return false;
        }
        self.working.insert(surface, None);
        true
    }

    /// `session` 이 surface 를 작업 중으로 두고 아직 끝나지 않았는지.
    pub fn is_working(
        &mut self,
        surface: u32,
        session: &str,
        stored: impl FnOnce() -> Option<Option<String>>,
    ) -> bool {
        self.working_of(surface, stored) == Some(Some(session))
    }

    /// 작업 중 기록. 이 프로세스에서 처음이면 meta 에서 읽어 둔다. 읽지 못하면 `None` 이고 다음에 다시 읽는다.
    fn working_of(
        &mut self,
        surface: u32,
        stored: impl FnOnce() -> Option<Option<String>>,
    ) -> Option<Option<&str>> {
        let working = match self.working.entry(surface) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => entry.insert(stored()?),
        };
        Some(working.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wall_time_start_then_elapsed() {
        let mut s = ClaudeState::default();
        s.mark_session_start(7, 1_000);
        assert_eq!(s.take_wall_time(7, 5_000), Some(4_000));
        // 두 번째 호출은 이미 소비돼 None.
        assert_eq!(s.take_wall_time(7, 9_000), None);
    }

    /// 활동 순번은 meta 값에서 이어 가고 그 뒤로는 표의 값을 올린다.
    #[test]
    fn activity_continues_from_the_stored_value() {
        let mut s = ClaudeState::default();
        assert_eq!(s.next_activity(3, || 7), 8);
        assert_eq!(s.next_activity(3, || unreachable!()), 9);
        assert_eq!(s.next_activity(4, || 0), 1);
    }

    /// 한 원인을 닫아도 다른 원인은 남는다.
    #[test]
    fn each_input_wait_closes_on_its_own() {
        let mut s = ClaudeState::default();
        s.open_input_wait(1, InputWait::Question);
        s.open_input_wait(1, InputWait::UntilTurn);
        s.close_question(1);
        assert!(!s.is_asking(1));
        assert!(s.has_input_wait(1));
        s.open_input_wait(1, InputWait::Permission);
        assert!(s.tools_finished(1, None));
        assert!(s.has_input_wait(1), "턴까지 남는 대기");
        assert!(!s.tools_finished(1, None), "닫을 것이 없다");
        s.clear_input_waits(1);
        assert!(!s.has_input_wait(1));
    }

    /// 권한 대기는 요청한 쪽이 모두 풀려야 닫힌다. 요청 기록이 없는 서브에이전트는 풀지 않는다.
    #[test]
    fn a_permission_wait_closes_when_every_requester_finished() {
        let mut s = ClaudeState::default();
        s.permission_requested(1, None);
        s.permission_requested(1, Some("a1"));
        s.open_input_wait(1, InputWait::Permission);
        assert!(!s.tools_finished(1, Some("a2")));
        assert!(!s.tools_finished(1, None));
        assert!(s.has_input_wait(1));
        assert!(s.tools_finished(1, Some("a1")));
        assert!(!s.has_input_wait(1));
    }

    /// 요청한 쪽이 기록된 권한 대기만 답을 기다리는 것으로 본다.
    #[test]
    fn only_a_permission_wait_with_a_requester_is_answer_pending() {
        let mut s = ClaudeState::default();
        assert!(!s.permission_answer_pending(1));
        for wait in [
            InputWait::Permission,
            InputWait::Question,
            InputWait::UntilTurn,
        ] {
            s.open_input_wait(1, wait);
            assert!(!s.permission_answer_pending(1));
        }
        s.clear_input_waits(1);
        s.permission_requested(1, Some("a1"));
        assert!(!s.permission_answer_pending(1), "대화상자 알림 전");
        s.open_input_wait(1, InputWait::Permission);
        assert!(s.permission_answer_pending(1));
        assert!(s.tools_finished(1, Some("a1")));
        assert!(!s.permission_answer_pending(1));
    }

    #[test]
    fn take_wall_time_without_start_is_none() {
        let mut s = ClaudeState::default();
        assert_eq!(s.take_wall_time(1, 100), None);
    }

    #[test]
    fn saturating_when_now_before_start() {
        let mut s = ClaudeState::default();
        s.mark_session_start(1, 5_000);
        // now < start → saturating_sub → 0 (음수 방지).
        assert_eq!(s.take_wall_time(1, 1_000), Some(0));
    }
}
