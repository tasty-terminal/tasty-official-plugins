//! 짧은 한 단어 첫 프롬프트를 실행 줄에 넣지 않고, 그 실행의 첫 SessionStart 뒤 Tasty 입력(`terminal.tell`)으로
//! 한 번 보낸다. Claude 는 공백 없는 한 단어 프롬프트를 서브커맨드 이름으로 읽을 수 있어서다(`--` 뒤여도 같다).
//!
//! - 보낼지는 [`FirstPromptPlan::decide`] 가 한 번 정한다. 순수 규칙은 [`first_prompt_route`] 이고, SessionStart 훅이
//!   설치되지 않았으면 위치 인자로 돌린다.
//! - spawn·launch 가 surface meta [`FIRST_PROMPT_META_KEY`] 에 세션 id 와 텍스트를 남기고, 같은 세션의 `startup`
//!   SessionStart 가 [`gate`] 로 꺼낸다. 꺼낼 때 기록을 `handled` 로 바꾸고 텍스트를 지운다.
//! - 같은 세션의 SessionStart 가 다시 오면 메모리 기록(`ClaudeState`)이나 `handled` 기록으로 중복을 알아보고 아무것도
//!   하지 않는다. 같은 텍스트를 두 번 보내면 Claude 는 두 번 제출하므로 다시 보내지 않는다.
//! - 접수된 전송의 제출이 정한 시간 안에 보이지 않으면 [`expire`] 가 알림만 한 번 낸다.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::PluginError;
use tasty_plugin_sdk::i18n::Translator;

use crate::state::{ClaudeState, lock_state};

/// surface meta 키 — 세션 시작 뒤 보낼 첫 프롬프트와 그 처리 상태(JSON).
pub(crate) const FIRST_PROMPT_META_KEY: &str = "claude-first-prompt";

/// 세션 시작 뒤 보낼 수 있는 텍스트의 최대 글자 수.
const MAX_CHARS: usize = 32;

/// 세션 시작 뒤 보낼 수 있는 텍스트의 최대 UTF-8 바이트 수.
const MAX_BYTES: usize = 96;

/// 접수한 첫 프롬프트의 제출을 기다리는 시간. 지나면 알림을 한 번 낸다.
pub(crate) const SUBMIT_WAIT: Duration = Duration::from_secs(10);

/// 첫 프롬프트를 어느 경로로 넘길지.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Route {
    /// 실행 줄에 넣지 않고 세션 시작 뒤 보낸다.
    AfterSessionStart(String),
    /// `--` 뒤 위치 인자로 넘긴다.
    Positional,
}

/// 순수 판정. `text` 는 Claude 가 받게 될 텍스트다(spawn 계열은 끝 줄바꿈을 지운 값, launch 는 원문).
/// 조건은 이 함수와 시험 `first_prompt_route_cases` 가 정본이다.
pub(crate) fn first_prompt_route(text: &str) -> Route {
    let short_word = !text.is_empty()
        && !text.chars().any(|c| c.is_whitespace() || c.is_control())
        && !text.starts_with('!')
        && text.chars().count() <= MAX_CHARS
        && text.len() <= MAX_BYTES;
    if short_word {
        Route::AfterSessionStart(text.to_string())
    } else {
        Route::Positional
    }
}

/// spawn·respawn·원격 spawn 이 판정할 텍스트. 셸의 명령 치환이 끝 줄바꿈을 모두 지우므로 같게 지운다.
pub(crate) fn spawn_text(prompt: &str) -> &str {
    prompt.trim_end_matches('\n')
}

/// SessionStart 훅 설치 판정 결과.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HookState {
    Installed,
    /// 설치되지 않았다. `problems` 는 읽지 못한 파일과 그 사유다.
    Missing {
        problems: Vec<String>,
    },
}

/// 조립·기록·경고가 함께 쓰는 결정 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FirstPromptPlan {
    AfterSessionStart {
        text: String,
    },
    /// 위치 인자로 넘긴다. `hooks_missing` 은 세션 시작 뒤 보낼 텍스트였지만 훅이 없어 돌린 경우의 사유다.
    Positional {
        hooks_missing: Option<Vec<String>>,
    },
}

impl FirstPromptPlan {
    /// `hook` 은 규칙이 세션 시작 뒤 경로를 고를 때만 부른다(설정 파일을 읽는다).
    pub(crate) fn decide(text: &str, hook: impl FnOnce() -> HookState) -> Self {
        match first_prompt_route(text) {
            Route::Positional => Self::Positional {
                hooks_missing: None,
            },
            Route::AfterSessionStart(text) => match hook() {
                HookState::Installed => Self::AfterSessionStart { text },
                HookState::Missing { problems } => Self::Positional {
                    hooks_missing: Some(problems),
                },
            },
        }
    }

    /// 세션 시작 뒤 보낼 텍스트.
    pub(crate) fn text(&self) -> Option<&str> {
        match self {
            Self::AfterSessionStart { text } => Some(text),
            Self::Positional { .. } => None,
        }
    }

    /// 응답에 붙일 경고. 훅이 없어 위치 인자로 돌린 경우만 있다.
    pub(crate) fn warning(&self, tr: &Translator) -> Option<String> {
        let Self::Positional {
            hooks_missing: Some(problems),
        } = self
        else {
            return None;
        };
        let mut text = tr.t("claude.first_prompt.hooks_missing").to_string();
        for problem in problems {
            text.push('\n');
            text.push_str(&tr.t_fmt("claude.first_prompt.settings_unreadable", problem));
        }
        Some(text)
    }
}

/// 경고 사유를 줄바꿈으로 이어 붙인다. 앞선 사유를 지우지 않는다.
pub(crate) fn append_warning(obj: &mut serde_json::Map<String, Value>, text: &str) {
    let joined = match obj.get("warning").and_then(Value::as_str) {
        Some(existing) if !existing.is_empty() => format!("{existing}\n{text}"),
        _ => text.to_string(),
    };
    obj.insert("warning".into(), json!(joined));
}

/// 보낼 첫 프롬프트를 기록한다. SessionStart 가 이 값을 읽으므로 실행 명령보다 먼저 쓴다.
pub(crate) fn record_pending<H: HostCall>(
    host: &H,
    surface_id: u32,
    session: &str,
    text: &str,
) -> Result<(), PluginError> {
    let value = json!({ "session": session, "state": "pending", "text": text }).to_string();
    host.call(
        "surface.meta.set",
        json!({ "surface_id": surface_id, "key": FIRST_PROMPT_META_KEY, "value": value }),
    )
    .map(|_| ())
}

/// 첫 프롬프트 처리 결과. 훅 응답의 `first_prompt` 값이다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// 호스트가 본문 쓰기와 제출을 예약했다. Claude 의 제출은 `prompt-submit` 으로만 안다.
    Accepted,
    /// 호스트가 거절했다.
    Rejected,
    /// 호스트가 받았는지 모른다.
    Unknown,
    /// 기록을 읽거나 해석하지 못했다.
    ReadFailed,
    /// 기록을 `handled` 로 바꾸지 못해 보내지 않았다.
    WriteFailed,
}

impl Outcome {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Unknown => "unknown",
            Self::ReadFailed => "read_failed",
            Self::WriteFailed => "write_failed",
        }
    }
}

/// 이 플러그인 실행이 처리한 surface 의 첫 프롬프트. 그 세션이 끝나거나 다른 세션이 시작할 때까지 둔다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Run {
    pub session: String,
    pub outcome: Outcome,
    /// 기록 meta 가 아직 남아 있는가. 첫 `prompt-submit` 에서 지운다.
    pub record_live: bool,
    /// 접수 뒤 제출을 기다리는 동안 그 접수 시각.
    pub awaiting_submit: Option<Instant>,
}

/// SessionStart 의 첫 프롬프트 판단.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Gate {
    /// 첫 프롬프트 기록과 상관없는 SessionStart. 지금 처리 그대로다.
    None,
    /// 이미 처리한 세션의 SessionStart 가 다시 왔다. 호출자는 아무것도 하지 않고 돌아간다.
    Duplicate,
    /// 보낼 텍스트를 확보했다. 상태 호출 뒤 [`send`] 로 보낸다.
    Send { session: String, text: String },
    /// 기록을 처리하지 못해 보내지 않는다. 상태는 idle 이다.
    Failed {
        outcome: Outcome,
        reason: String,
        host_failures: usize,
    },
}

impl Gate {
    /// SessionStart 의 시작 상태에 주는 값.
    pub(crate) fn start(&self) -> crate::session_start::FirstPromptStart {
        use crate::session_start::FirstPromptStart;
        match self {
            Self::None | Self::Duplicate => FirstPromptStart::None,
            Self::Send { .. } => FirstPromptStart::Taken,
            Self::Failed { .. } => FirstPromptStart::Failed,
        }
    }
}

/// 기록 meta 의 해석 결과.
enum Record {
    Pending { session: String, text: String },
    Handled { session: String },
}

fn parse_record(raw: &str) -> Result<Record, String> {
    let value: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
    let field = |name: &str| {
        value
            .get(name)
            .and_then(Value::as_str)
            .map(String::from)
            .ok_or_else(|| format!("missing field {name}"))
    };
    let session = field("session")?;
    match field("state")?.as_str() {
        "pending" => Ok(Record::Pending {
            session,
            text: field("text")?,
        }),
        "handled" => Ok(Record::Handled { session }),
        other => Err(format!("unknown state {other}")),
    }
}

fn handled_value(session: &str, outcome: Outcome) -> String {
    json!({ "session": session, "state": "handled", "outcome": outcome.as_str() }).to_string()
}

fn set_record<H: HostCall>(host: &H, surface_id: u32, value: String) -> Result<(), PluginError> {
    host.call(
        "surface.meta.set",
        json!({ "surface_id": surface_id, "key": FIRST_PROMPT_META_KEY, "value": value }),
    )
    .map(|_| ())
}

fn unset_record<H: HostCall>(host: &H, surface_id: u32) {
    if let Err(e) = host.call(
        "surface.meta.unset",
        json!({ "surface_id": surface_id, "key": FIRST_PROMPT_META_KEY }),
    ) {
        tracing::warn!("claude s{surface_id}: failed to clear the first prompt record: {e}");
    }
}

/// SessionStart 의 첫 프롬프트 판단. `startup` 이 아니거나 세션 id 가 없으면 [`Gate::None`] 이다.
/// 턴 경계 처리·상태 호출보다 먼저 불러야 중복을 아무것도 건드리기 전에 걸러 낸다.
pub(crate) fn gate<H: HostCall>(
    state: &std::sync::Mutex<ClaudeState>,
    host: &H,
    surface_id: u32,
    session: Option<&str>,
    source: Option<&str>,
) -> Gate {
    if source != Some("startup") {
        return Gate::None;
    }
    let Some(session) = session else {
        return Gate::None;
    };
    {
        let mut st = lock_state(state);
        match st.first_prompts.get(&surface_id) {
            Some(run) if run.session == session => return Gate::Duplicate,
            // 같은 surface 에 다른 세션이 시작했다. 앞 실행의 기록은 끝났다.
            Some(_) => {
                st.first_prompts.remove(&surface_id);
            }
            None => {}
        }
    }
    let reply = match host.call(
        "surface.meta.get",
        json!({ "surface_id": surface_id, "key": FIRST_PROMPT_META_KEY }),
    ) {
        Ok(reply) => reply,
        Err(e) => {
            return Gate::Failed {
                outcome: Outcome::ReadFailed,
                reason: e.to_string(),
                host_failures: 1,
            };
        }
    };
    let raw = match reply.get("value") {
        None | Some(Value::Null) => return Gate::None,
        Some(Value::String(raw)) if raw.is_empty() => return Gate::None,
        Some(Value::String(raw)) => raw.clone(),
        Some(other) => format!("{other}"),
    };
    match parse_record(&raw) {
        Ok(Record::Pending { session: owner, .. }) | Ok(Record::Handled { session: owner })
            if owner != session =>
        {
            Gate::None
        }
        Ok(Record::Handled { .. }) => Gate::Duplicate,
        Ok(Record::Pending { text, .. }) => {
            {
                // 확인과 넣기를 한 잠금 안에서 한다. 같은 세션의 SessionStart 를 다른 스레드가 먼저 꺼냈으면 중복이다.
                let mut st = lock_state(state);
                if st
                    .first_prompts
                    .get(&surface_id)
                    .is_some_and(|run| run.session == session)
                {
                    return Gate::Duplicate;
                }
                st.first_prompts.insert(
                    surface_id,
                    Run {
                        session: session.to_string(),
                        outcome: Outcome::Unknown,
                        record_live: true,
                        awaiting_submit: None,
                    },
                );
            }
            match set_record(host, surface_id, handled_value(session, Outcome::Unknown)) {
                Ok(()) => Gate::Send {
                    session: session.to_string(),
                    text,
                },
                Err(e) => {
                    if let Some(run) = lock_state(state).first_prompts.get_mut(&surface_id) {
                        run.outcome = Outcome::WriteFailed;
                    }
                    Gate::Failed {
                        outcome: Outcome::WriteFailed,
                        reason: e.to_string(),
                        host_failures: 1,
                    }
                }
            }
        }
        Err(problem) => {
            // 읽은 값을 해석하지 못했다. 이 세션의 처리 결과로 덮어써서 같은 세션이 다시 오면 중복으로, 다른 세션이면
            // 상관없는 기록으로 보게 한다. 그 세션의 `session-end` 가 지운다.
            {
                let mut st = lock_state(state);
                if st
                    .first_prompts
                    .get(&surface_id)
                    .is_some_and(|run| run.session == session)
                {
                    return Gate::Duplicate;
                }
                st.first_prompts.insert(
                    surface_id,
                    Run {
                        session: session.to_string(),
                        outcome: Outcome::ReadFailed,
                        record_live: true,
                        awaiting_submit: None,
                    },
                );
            }
            let failures = usize::from(
                set_record(
                    host,
                    surface_id,
                    handled_value(session, Outcome::ReadFailed),
                )
                .is_err(),
            );
            Gate::Failed {
                outcome: Outcome::ReadFailed,
                reason: problem,
                host_failures: failures,
            }
        }
    }
}

/// 알림 문구. 훅 처리기와 만료 스레드가 같은 문구를 쓴다.
#[derive(Debug, Clone, Default)]
pub(crate) struct Texts {
    pub title: String,
    pub rejected: String,
    pub record_failed: String,
    pub unknown: String,
    pub not_submitted: String,
}

impl Texts {
    pub(crate) fn load(tr: &Translator) -> Self {
        Self {
            title: tr.t("claude.first_prompt.notify_title").to_string(),
            rejected: tr.t("claude.first_prompt.rejected").to_string(),
            record_failed: tr.t("claude.first_prompt.record_failed").to_string(),
            unknown: tr.t("claude.first_prompt.unknown").to_string(),
            not_submitted: tr.t("claude.first_prompt.not_submitted").to_string(),
        }
    }
}

/// 알림 하나를 낸다. 실패하면 경고 로그만 남기고 다시 시도하지 않는다. 실패 수(0 또는 1)를 돌려준다.
fn notify<H: HostCall>(
    host: &H,
    surface_id: u32,
    title: &str,
    template: &str,
    args: &[&str],
) -> usize {
    let mut all = vec![surface_id.to_string()];
    all.extend(args.iter().map(|a| a.to_string()));
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    let body = tasty_plugin_sdk::i18n::fill_args(template, &refs);
    match host.call(
        "notification.create",
        json!({ "title": title, "body": body, "surface_id": surface_id }),
    ) {
        Ok(_) => 0,
        Err(e) => {
            tracing::warn!("claude s{surface_id}: first prompt notification failed: {e}");
            1
        }
    }
}

/// 기록을 처리하지 못한 SessionStart 의 알림. 실패 수를 돌려준다.
pub(crate) fn report_failure<H: HostCall>(
    host: &H,
    surface_id: u32,
    reason: &str,
    texts: &Texts,
) -> usize {
    tracing::warn!(
        "claude s{surface_id}: the first prompt record was not handled ({reason}) — not sent"
    );
    notify(
        host,
        surface_id,
        &texts.title,
        &texts.record_failed,
        &[reason],
    )
}

/// 첫 프롬프트를 한 번 보낸 결과.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Sent {
    pub outcome: Outcome,
    /// 실패한 호스트 호출 수(전송 자체·기록·상태·알림).
    pub host_failures: usize,
}

/// 확보한 첫 프롬프트를 `terminal.tell` 로 한 번 보낸다. 상태 호출을 보낸 뒤에 부른다.
/// 거절이면 idle 을 따로 보고하고, 거절·응답 불명이면 알림을 낸다. 어느 경우에도 다시 보내지 않는다.
pub(crate) fn send<H: HostCall>(
    state: &std::sync::Mutex<ClaudeState>,
    host: &H,
    surface_id: u32,
    session: &str,
    text: &str,
    texts: &Texts,
) -> Sent {
    let reply = host.call(
        "terminal.tell",
        json!({ "surface": surface_id, "text": text }),
    );
    let (outcome, reason) = match reply {
        Ok(v) if v.get("sent") == Some(&Value::Bool(true)) => (Outcome::Accepted, String::new()),
        Ok(v) => (Outcome::Unknown, format!("unexpected reply {v}")),
        Err(e @ PluginError::HostCall { .. }) => (Outcome::Rejected, e.to_string()),
        Err(e) => (Outcome::Unknown, e.to_string()),
    };
    let mut failures = usize::from(outcome != Outcome::Accepted);
    // 슬래시 명령은 사용자 턴이 없어 제출 훅이 오지 않는다. 기다리지 않는다.
    let awaiting = (outcome == Outcome::Accepted && !text.starts_with('/')).then(Instant::now);
    if let Some(run) = lock_state(state).first_prompts.get_mut(&surface_id)
        && run.session == session
    {
        run.outcome = outcome;
        run.awaiting_submit = awaiting;
    }
    if let Err(e) = set_record(host, surface_id, handled_value(session, outcome)) {
        tracing::warn!("claude s{surface_id}: failed to record the first prompt outcome: {e}");
        failures += 1;
    }
    match outcome {
        Outcome::Accepted => {
            tracing::info!("claude s{surface_id}: first prompt accepted by the host");
        }
        Outcome::Rejected => {
            tracing::warn!(
                "claude s{surface_id}: first prompt rejected ({reason}) — not sent again"
            );
            if let Err(e) = host.call(
                "terminal.set_state",
                json!({ "surface": surface_id, "state": "idle" }),
            ) {
                tracing::warn!(
                    "claude s{surface_id}: idle after a rejected first prompt failed: {e}"
                );
                failures += 1;
            }
            crate::busy::report(host, surface_id, false);
            failures += notify(host, surface_id, &texts.title, &texts.rejected, &[&reason]);
        }
        _ => {
            tracing::warn!(
                "claude s{surface_id}: first prompt delivery unknown ({reason}) — not sent again"
            );
            failures += notify(host, surface_id, &texts.title, &texts.unknown, &[&reason]);
        }
    }
    Sent {
        outcome,
        host_failures: failures,
    }
}

/// 첫 `prompt-submit`: 제출 대기를 끝내고 기록 meta 를 지운다. 중복 판정용 메모리 기록은 남긴다. 세션 id 가 없는
/// 제출은 어느 세션의 것인지 알 수 없어 대기와 기록을 그대로 둔다.
pub(crate) fn on_prompt_submit<H: HostCall>(
    state: &std::sync::Mutex<ClaudeState>,
    host: &H,
    surface_id: u32,
    session: Option<&str>,
) {
    let clear = {
        let mut st = lock_state(state);
        match st.first_prompts.get_mut(&surface_id) {
            Some(run) if session.is_some_and(|s| s == run.session) => {
                run.awaiting_submit = None;
                std::mem::replace(&mut run.record_live, false)
            }
            _ => false,
        }
    };
    if clear {
        unset_record(host, surface_id);
    }
}

/// `session-end`: 그 세션의 메모리 기록과 기록 meta 를 지운다. SessionStart 없이 끝난 실행(시작 확인 취소)의
/// 기록도 세션이 같으면 지운다. 다른 세션의 기록은 그대로 둔다.
pub(crate) fn on_session_end<H: HostCall>(
    state: &std::sync::Mutex<ClaudeState>,
    host: &H,
    surface_id: u32,
    session: Option<&str>,
) {
    let Some(session) = session else {
        return;
    };
    {
        let mut st = lock_state(state);
        if st
            .first_prompts
            .get(&surface_id)
            .is_some_and(|run| run.session == session)
        {
            st.first_prompts.remove(&surface_id);
        }
    }
    let Ok(reply) = host.call(
        "surface.meta.get",
        json!({ "surface_id": surface_id, "key": FIRST_PROMPT_META_KEY }),
    ) else {
        return;
    };
    let owned = reply
        .get("value")
        .and_then(Value::as_str)
        .and_then(|raw| parse_record(raw).ok())
        .is_some_and(|record| match record {
            Record::Pending { session: s, .. } | Record::Handled { session: s } => s == session,
        });
    if owned {
        unset_record(host, surface_id);
    }
}

/// 접수한 지 [`SUBMIT_WAIT`] 가 지나도 제출이 보이지 않은 surface 마다 알림을 한 번 낸다. 다시 보내지 않고
/// 상태도 바꾸지 않는다. 만료 처리와 제출·종료 처리는 같은 잠금 아래에서 대기 표지를 꺼내므로 먼저 꺼낸 쪽만 효과가 있다.
pub(crate) fn expire<H: HostCall>(
    state: &std::sync::Mutex<ClaudeState>,
    host: &H,
    texts: &Texts,
    now: Instant,
) -> Vec<u32> {
    let due: Vec<u32> = {
        let mut st = lock_state(state);
        st.first_prompts
            .iter_mut()
            .filter_map(|(surface, run)| {
                let since = run.awaiting_submit?;
                (now.saturating_duration_since(since) >= SUBMIT_WAIT).then(|| {
                    run.awaiting_submit = None;
                    *surface
                })
            })
            .collect()
    };
    for surface_id in &due {
        tracing::warn!(
            "claude s{surface_id}: no submission of the first prompt within {SUBMIT_WAIT:?} — not sent again"
        );
        notify(host, *surface_id, &texts.title, &texts.not_submitted, &[]);
    }
    due
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    fn tr() -> Translator {
        Translator::load(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("lang"),
            "en",
        )
    }

    /// 순수 판정의 사례 표.
    #[test]
    fn first_prompt_route_cases() {
        let after = |t: &str| Route::AfterSessionStart(t.to_string());
        let word32 = "a".repeat(32);
        let hangul32 = "가".repeat(32);
        let accented32 = "é".repeat(32);
        let emoji24 = "\u{1F600}".repeat(24);
        for text in [
            "mcp",
            "-x",
            "MCP",
            "code",
            "fix",
            "a-b",
            "\u{FEFF}mcp",
            word32.as_str(),
            hangul32.as_str(),
            accented32.as_str(),
            emoji24.as_str(),
        ] {
            assert_eq!(first_prompt_route(text), after(text), "{text:?}");
        }
        let word33 = "a".repeat(33);
        let emoji25 = "\u{1F600}".repeat(25);
        let emoji32 = "\u{1F600}".repeat(32);
        for text in [
            "",
            "\n",
            "mcp x",
            "mcp ",
            " mcp",
            "a\tb",
            "mcp\u{0085}",
            "!mcp",
            "!",
            "ab\u{15}cd",
            "\u{1}mcp",
            "mcp\u{7f}",
            word33.as_str(),
            emoji25.as_str(),
            emoji32.as_str(),
        ] {
            assert_eq!(first_prompt_route(text), Route::Positional, "{text:?}");
        }
    }

    /// spawn 계열은 셸이 지우는 끝 줄바꿈을 지운 텍스트로 판정한다. launch 는 원문이다.
    #[test]
    fn spawn_text_drops_trailing_newlines_only() {
        assert_eq!(spawn_text("mcp\n"), "mcp");
        assert_eq!(spawn_text("mcp\n\n"), "mcp");
        assert_eq!(spawn_text("hi\n"), "hi");
        assert_eq!(spawn_text("a\nb"), "a\nb");
        assert_eq!(
            first_prompt_route(spawn_text("mcp\n")),
            Route::AfterSessionStart("mcp".into())
        );
        assert_eq!(first_prompt_route("mcp\n"), Route::Positional);
    }

    /// 훅 상태와 만나는 결정. 훅이 없어 세션 시작 뒤 경로를 위치 인자로 돌린 경우만 경고한다.
    #[test]
    fn decide_meets_the_hook_state_once() {
        let missing = || HookState::Missing {
            problems: vec!["/x/settings.json: bad".into()],
        };
        let installed = || HookState::Installed;
        let word32 = "a".repeat(32);
        let hangul32 = "가".repeat(32);
        for text in ["mcp", word32.as_str(), hangul32.as_str()] {
            assert_eq!(
                FirstPromptPlan::decide(text, installed),
                FirstPromptPlan::AfterSessionStart { text: text.into() }
            );
            let plan = FirstPromptPlan::decide(text, missing);
            assert_eq!(
                plan,
                FirstPromptPlan::Positional {
                    hooks_missing: Some(vec!["/x/settings.json: bad".into()])
                }
            );
            let warning = plan.warning(&tr()).unwrap();
            assert!(warning.contains("tasty claude install"), "{warning}");
            assert!(warning.contains("/x/settings.json: bad"), "{warning}");
        }
        let word33 = "a".repeat(33);
        let emoji32 = "\u{1F600}".repeat(32);
        for text in [
            word33.as_str(),
            emoji32.as_str(),
            "!mcp",
            "mcp x",
            "ab\u{15}cd",
        ] {
            for hook in [installed as fn() -> HookState, || HookState::Missing {
                problems: Vec::new(),
            }] {
                let plan = FirstPromptPlan::decide(text, hook);
                assert_eq!(
                    plan,
                    FirstPromptPlan::Positional {
                        hooks_missing: None
                    },
                    "{text:?}"
                );
                assert_eq!(plan.warning(&tr()), None);
            }
        }
        // 위치 인자 규칙이면 훅 판정(파일 읽기)을 부르지 않는다.
        FirstPromptPlan::decide("mcp x", || {
            panic!("hook state read for a positional prompt")
        });
    }

    #[test]
    fn append_warning_keeps_earlier_reasons() {
        let mut obj = serde_json::Map::new();
        append_warning(&mut obj, "first");
        append_warning(&mut obj, "second");
        append_warning(&mut obj, "third");
        assert_eq!(obj["warning"], "first\nsecond\nthird");
    }

    /// 여러 스레드가 함께 쓰는 기록형 호스트. meta 는 실제처럼 저장한다.
    #[derive(Default)]
    struct SharedHost {
        calls: Mutex<Vec<(String, Value)>>,
        meta: Mutex<Option<String>>,
    }

    impl HostCall for SharedHost {
        fn call(&self, method: &str, params: Value) -> Result<Value, PluginError> {
            self.calls
                .lock()
                .unwrap()
                .push((method.to_string(), params.clone()));
            Ok(match method {
                "surface.meta.get" => json!({ "value": *self.meta.lock().unwrap() }),
                "surface.meta.set" => {
                    *self.meta.lock().unwrap() = params["value"].as_str().map(String::from);
                    json!({})
                }
                "surface.meta.unset" => {
                    *self.meta.lock().unwrap() = None;
                    json!({})
                }
                "terminal.tell" => json!({ "sent": true, "surface_id": params["surface"] }),
                _ => json!({}),
            })
        }
    }

    impl SharedHost {
        fn pending(text: &str) -> Self {
            let host = Self::default();
            *host.meta.lock().unwrap() =
                Some(json!({ "session": "s-1", "state": "pending", "text": text }).to_string());
            host
        }

        fn count(&self, method: &str) -> usize {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(m, _)| m == method)
                .count()
        }
    }

    /// 같은 세션의 SessionStart 를 두 스레드가 함께 처리해도 보낼 텍스트는 한 번만 꺼낸다.
    #[test]
    fn two_threads_take_the_first_prompt_once() {
        for _ in 0..50 {
            let state = Mutex::new(ClaudeState::default());
            let host = SharedHost::pending("mcp");
            let gates: Vec<Gate> = std::thread::scope(|scope| {
                let handles: Vec<_> = (0..2)
                    .map(|_| scope.spawn(|| gate(&state, &host, 7, Some("s-1"), Some("startup"))))
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            });
            let sends = gates
                .iter()
                .filter(|g| matches!(g, Gate::Send { .. }))
                .count();
            assert_eq!(sends, 1, "{gates:?}");
            assert!(gates.contains(&Gate::Duplicate), "{gates:?}");
        }
    }

    /// 만료: 접수 뒤 정한 시간 안에 제출이 없으면 알림을 한 번만 낸다. 제출·종료가 먼저면 내지 않는다.
    #[test]
    fn expiry_notifies_once_and_yields_to_a_submission() {
        let texts = Texts::load(&tr());
        let state = Mutex::new(ClaudeState::default());
        let host = SharedHost::pending("mcp");
        let Gate::Send { session, text } = gate(&state, &host, 7, Some("s-1"), Some("startup"))
        else {
            panic!("expected a send");
        };
        let sent = send(&state, &host, 7, &session, &text, &texts);
        assert_eq!(sent.outcome, Outcome::Accepted);
        let since = lock_state(&state).first_prompts[&7]
            .awaiting_submit
            .unwrap();
        // 9.9초에는 내지 않는다.
        assert!(expire(&state, &host, &texts, since + Duration::from_millis(9_900)).is_empty());
        assert_eq!(expire(&state, &host, &texts, since + SUBMIT_WAIT), vec![7]);
        assert_eq!(host.count("notification.create"), 1);
        assert!(expire(&state, &host, &texts, since + SUBMIT_WAIT * 2).is_empty());
        assert_eq!(host.count("notification.create"), 1);
        assert_eq!(host.count("terminal.tell"), 1);
        assert_eq!(host.count("terminal.set_state"), 0);

        // 제출이 먼저 오면 알림이 없다.
        let state = Mutex::new(ClaudeState::default());
        let host = SharedHost::pending("mcp");
        let Gate::Send { session, text } = gate(&state, &host, 7, Some("s-1"), Some("startup"))
        else {
            panic!("expected a send");
        };
        send(&state, &host, 7, &session, &text, &texts);
        let since = lock_state(&state).first_prompts[&7]
            .awaiting_submit
            .unwrap();
        on_prompt_submit(&state, &host, 7, Some("s-1"));
        assert!(expire(&state, &host, &texts, since + SUBMIT_WAIT).is_empty());
        assert_eq!(host.count("notification.create"), 0);
        // 제출이 기록을 지워도 메모리 기록이 남아 같은 세션의 SessionStart 는 중복이다.
        assert_eq!(*host.meta.lock().unwrap(), None);
        assert_eq!(
            gate(&state, &host, 7, Some("s-1"), Some("startup")),
            Gate::Duplicate
        );

        // 종료나 다른 세션의 시작이 먼저 와도 알림이 없다.
        for end_first in [true, false] {
            let state = Mutex::new(ClaudeState::default());
            let host = SharedHost::pending("mcp");
            let Gate::Send { session, text } = gate(&state, &host, 7, Some("s-1"), Some("startup"))
            else {
                panic!("expected a send");
            };
            send(&state, &host, 7, &session, &text, &texts);
            let since = lock_state(&state).first_prompts[&7]
                .awaiting_submit
                .unwrap();
            if end_first {
                on_session_end(&state, &host, 7, Some("s-1"));
            } else {
                assert_eq!(
                    gate(&state, &host, 7, Some("s-2"), Some("startup")),
                    Gate::None
                );
            }
            assert!(expire(&state, &host, &texts, since + SUBMIT_WAIT).is_empty());
            assert_eq!(host.count("notification.create"), 0);
        }
    }

    /// 슬래시 명령은 제출 훅이 없으므로 기다리지 않는다. 응답 불명은 즉시 알림만 내고 기다리지 않는다.
    #[test]
    fn no_expiry_wait_for_slash_commands_or_unknown_delivery() {
        let texts = Texts::load(&tr());
        let state = Mutex::new(ClaudeState::default());
        let host = SharedHost::pending("/help");
        let Gate::Send { session, text } = gate(&state, &host, 7, Some("s-1"), Some("startup"))
        else {
            panic!("expected a send");
        };
        assert_eq!(
            send(&state, &host, 7, &session, &text, &texts).outcome,
            Outcome::Accepted
        );
        assert_eq!(lock_state(&state).first_prompts[&7].awaiting_submit, None);

        struct NoSentHost(SharedHost);
        impl HostCall for NoSentHost {
            fn call(&self, method: &str, params: Value) -> Result<Value, PluginError> {
                if method == "terminal.tell" {
                    self.0.calls.lock().unwrap().push((method.into(), params));
                    return Ok(json!({}));
                }
                self.0.call(method, params)
            }
        }
        let state = Mutex::new(ClaudeState::default());
        let host = NoSentHost(SharedHost::pending("mcp"));
        let Gate::Send { session, text } = gate(&state, &host, 7, Some("s-1"), Some("startup"))
        else {
            panic!("expected a send");
        };
        let sent = send(&state, &host, 7, &session, &text, &texts);
        assert_eq!(sent.outcome, Outcome::Unknown);
        assert_eq!(sent.host_failures, 1);
        assert_eq!(lock_state(&state).first_prompts[&7].awaiting_submit, None);
        assert_eq!(host.0.count("notification.create"), 1);
        assert_eq!(host.0.count("terminal.set_state"), 0);
    }

    /// 만료와 제출이 같은 때 오면 먼저 대기 표지를 꺼낸 쪽만 효과가 있다(두 순서).
    #[test]
    fn expiry_and_submission_at_the_same_time_take_effect_once() {
        let texts = Texts::load(&tr());
        for expire_first in [true, false] {
            let state = Mutex::new(ClaudeState::default());
            let host = SharedHost::pending("mcp");
            let Gate::Send { session, text } = gate(&state, &host, 7, Some("s-1"), Some("startup"))
            else {
                panic!("expected a send");
            };
            send(&state, &host, 7, &session, &text, &texts);
            let due = lock_state(&state).first_prompts[&7]
                .awaiting_submit
                .unwrap()
                + SUBMIT_WAIT;
            if expire_first {
                assert_eq!(expire(&state, &host, &texts, due), vec![7]);
                on_prompt_submit(&state, &host, 7, Some("s-1"));
                assert_eq!(host.count("notification.create"), 1);
            } else {
                on_prompt_submit(&state, &host, 7, Some("s-1"));
                assert!(expire(&state, &host, &texts, due).is_empty());
                assert_eq!(host.count("notification.create"), 0);
            }
        }
    }
}
