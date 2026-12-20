//! SessionStart 훅의 처리: 시작 상태(입력 대기면 idle)와 프로필 복원 계획.

use std::path::Path;

use serde_json::Value;

use tasty_plugin_agent_common::host_call::HostCall as HostCallSink;
use tasty_plugin_sdk::i18n::Translator;

use crate::account_run::line::{ClaudeArgs, RunLine, Session};
use crate::account_run::meta::{self, RunRecord};
use crate::account_run::spec::{self, RootView};
use crate::account_run::{entry, mismatch};
use crate::hook::{HostCall, RESTORE_COMMAND_META_KEY};
use crate::profile_attach::{self, AttachRecord};
use tasty_plugin_agent_common::accounts::AccountArg;

/// 입력을 기다리는 화면으로 시작한 세션인가. `compact` 는 [`is_compaction`] 이 따로 다루고,
/// 값이 없거나 모르는 값이면 판단하지 않는다.
fn session_start_waits_for_input(source: Option<&str>) -> bool {
    matches!(source, Some("startup" | "resume" | "clear" | "fork"))
}

/// 압축 뒤에 오는 SessionStart(`source: compact`)인가. 압축은 턴 도중에도, 턴이 끝나 쉬는 중에도
/// (Claude Code 의 idle compaction) 일어나며 같은 세션이 이어진다. 턴의 시작도 끝도 아니므로
/// 상태와 턴 경계 처리를 바꾸지 않는다.
pub(crate) fn is_compaction(event: &str, params: &Value) -> bool {
    event == "session-start" && params.get("source").and_then(Value::as_str) == Some("compact")
}

/// 압축의 SessionStart 에서 턴에 속한 호출을 뺀다. 상태 보고와 새 턴이 지우는 meta(직전 턴의 API 오류,
/// 백그라운드 작업 대기)를 남기지 않고, 세션 id·복원 명령 같은 세션 기록만 둔다. 압축은 같은 세션이 이어지므로
/// Monitor 기록도 지우지 않는다.
/// 쉬는 중의 압축이 idle 을 active 로 바꾸면 그 뒤 Stop 이 오지 않아 active 가 계속 남는다.
pub(crate) fn keep_turn_state_across_compaction(calls: &mut Vec<HostCall>) {
    calls.retain(|call| match call {
        HostCall::SetState { .. } => false,
        HostCall::MetaUnset { key, .. } => !matches!(
            *key,
            crate::hook::STOP_FAILURE_META_KEY
                | crate::hook::BACKGROUND_WAIT_META_KEY
                | crate::monitor_tasks::MONITOR_TASKS_META_KEY
        ),
        _ => true,
    });
}

/// surface meta 키 — 플러그인이 프롬프트를 실어 Claude 를 실행했다는 표시. 실행 기록이 쓰고 지우며,
/// 그 실행의 SessionStart 가 읽고 지운다. 그 세션은 시작하자마자 프롬프트를 처리하므로 idle 로 두지 않는다.
pub(crate) const LAUNCH_PROMPT_META_KEY: &str = "claude-launch-prompt";

/// SessionStart 가 첫 프롬프트 기록을 어떻게 처리했는지. 시작 상태를 정한다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FirstPromptStart {
    /// 첫 프롬프트 기록이 없다. 표지대로 정한다.
    None,
    /// 같은 세션의 첫 프롬프트를 확보했다. 곧 보내므로 표지를 읽지 못했어도 active 로 둔다.
    Taken,
    /// 기록을 처리하지 못해 보내지 않는다. 입력을 기다리므로 idle 로 둔다.
    Failed,
}

/// 입력 대기로 시작한 세션은 첫 Stop 전에도 idle 로 기록한다. 그래야 기존 세션 agent task 처럼
/// idle 을 기다리는 소비자가 사용자 턴 없이 진행한다. 완료 훅(`claude-idle`)·화면 알림·
/// telemetry 는 턴이 끝난 것이 아니므로 만들지 않는다. 상태 값만 바꾼다.
/// 프롬프트를 실어 실행한 세션은 곧 그 턴이 시작되므로 active 로 둔다. idle 을 거치면
/// spawn 노드처럼 idle 을 완료로 보는 소비자가 프롬프트를 처리하기 전에 끝난다.
/// 세션 시작 뒤 보낼 첫 프롬프트를 확보했으면 표지와 상관없이 active, 그 기록을 처리하지 못했으면 idle 이다.
/// 어느 쪽이든 표지가 있으면 지운다.
pub(crate) fn session_start_state<H: HostCallSink>(
    calls: &mut Vec<HostCall>,
    host: &H,
    surface_id: u32,
    source: Option<&str>,
    first_prompt: FirstPromptStart,
) {
    if !session_start_waits_for_input(source) {
        return;
    }
    let marked =
        crate::stop_pairing::meta_value(host, surface_id, LAUNCH_PROMPT_META_KEY).is_some();
    if marked {
        calls.push(HostCall::MetaUnset {
            surface_id,
            key: LAUNCH_PROMPT_META_KEY,
        });
    }
    let active = match first_prompt {
        FirstPromptStart::Taken => true,
        FirstPromptStart::Failed => false,
        FirstPromptStart::None => marked,
    };
    if active {
        return;
    }
    for call in calls.iter_mut() {
        if let HostCall::SetState { state, .. } = call
            && *state == "active"
        {
            *state = "idle";
        }
    }
}

/// session-start 가 복원할 프로필 계획.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct SessionStartProfile {
    /// 저장 기록에서 복구했을 때 메타데이터를 되돌릴 호출 목록.
    pub meta_calls: Vec<HostCall>,
    /// 이번 세션에 실제로 실을 프로필 파일 경로. `None` 이면 프로필 없이 진행한다.
    pub profile_file: Option<String>,
    /// 프로필을 확인한 뒤 다시 저장할 기록.
    pub restamp: Option<AttachRecord>,
}

/// surface 메타데이터를 먼저 보고 없으면 저장된 프로필 기록을 읽는다.
/// 등록 이름은 매번 다시 해석해 변경된 내용을 반영한다.
/// 실패하면 경고 후 프로필 없이 복원 명령을 남긴다. 프로필 문제로 세션 복원까지 막지 않기 위해서다.
pub(crate) fn plan_session_start_profile(
    session_id: &str,
    meta: &crate::reboot::AttachedProfile,
    data_dir: Option<&Path>,
    tr: &Translator,
) -> SessionStartProfile {
    let (attached, from_record) = match (&meta.names, &meta.path) {
        (Some(names), _) => (Some(AttachRecord::Names(names.clone())), false),
        (None, Some(path)) => (Some(AttachRecord::Path(path.clone())), false),
        (None, None) => (profile_attach::load(data_dir, session_id), true),
    };
    let Some(record) = attached else {
        return SessionStartProfile::default();
    };

    let resolved = match &record {
        AttachRecord::Names(names) => {
            match crate::profile::resolve_names(data_dir, names, tr) {
                Ok(path) => Some(path.to_string_lossy().into_owned()),
                Err(e) => {
                    // 부착 후 unregister 됐거나 파일이 깨진 경우.
                    tracing::warn!(
                        "claude hook session-start {session_id}: profile names {names:?} no longer resolve ({e:?}) — restoring without a profile"
                    );
                    None
                }
            }
        }
        AttachRecord::Path(path) => match crate::reboot::validate_profile_file(path, tr) {
            Ok(()) => Some(path.clone()),
            Err(e) => {
                tracing::warn!(
                    "claude hook session-start {session_id}: attached profile file {path:?} is unusable ({}) — restoring without a profile",
                    e.message
                );
                None
            }
        },
    };

    let Some(profile_file) = resolved else {
        // 실패 시 기존 메타데이터와 기록은 유지해 다음 session-start에서 다시 시도할 수 있게 한다.
        return SessionStartProfile::default();
    };

    let meta_calls = if from_record {
        vec![match &record {
            AttachRecord::Names(names) => HostCall::MetaSet {
                surface_id: 0,
                key: crate::reboot::PROFILE_NAMES_META_KEY,
                value: names.clone(),
            },
            AttachRecord::Path(path) => HostCall::MetaSet {
                surface_id: 0,
                key: crate::reboot::PROFILE_META_KEY,
                value: path.clone(),
            },
        }]
    } else {
        Vec::new()
    };

    SessionStartProfile {
        meta_calls,
        profile_file: Some(profile_file),
        restamp: Some(record),
    }
}

/// 복원 명령에 settings를 반영하고 기록에서 복구할 메타데이터 호출을 덧붙인다.
pub(crate) fn apply_session_start_profile(
    calls: &mut Vec<HostCall>,
    surface_id: u32,
    session_id: &str,
    plan: &SessionStartProfile,
) {
    if let Some(path) = &plan.profile_file {
        for call in calls.iter_mut() {
            if let HostCall::MetaSet { key, value, .. } = call
                && *key == RESTORE_COMMAND_META_KEY
            {
                *value = crate::reboot::resume_command_line(session_id, Some(path));
            }
        }
    }
    calls.extend(plan.meta_calls.iter().map(|call| match call {
        // 프로필 선택 단계에서 알 수 없던 대상 surface를 채운다.
        HostCall::MetaSet { key, value, .. } => HostCall::MetaSet {
            surface_id,
            key,
            value: value.clone(),
        },
        other => other.clone(),
    }));
}

/// 세션 시작·종료에서 프로필 복원 기록과 settings meta 를 맞추는 호출을 덧붙인다.
#[allow(clippy::too_many_arguments)] // reason: 훅 처리기가 가진 입력을 그대로 넘겨받는다.
pub(crate) fn session_lifecycle_calls<H: HostCallSink>(
    calls: &mut Vec<HostCall>,
    host: &H,
    event: &str,
    surface_id: u32,
    session: Option<&str>,
    params: &Value,
    owner: Option<&RunRecord>,
    data_dir: Option<&Path>,
    tr: &Translator,
) {
    // surface 메타데이터는 복원 시 유지되지 않으므로 복원 명령에도 프로필을 넣는다.
    if event == "session-start"
        && let Some(session_id) = session
    {
        match crate::session_options::stale_start(host, surface_id, session_id, tr) {
            Ok(false) => {}
            other => {
                // Also protect callers that plan lifecycle calls without the full hook handler.
                calls.clear();
                tracing::warn!(
                    "claude session-start ignored while launch ownership cannot be established: {other:?}"
                );
                return;
            }
        }
        let meta = crate::reboot::attached_profile_summary(host, surface_id);
        let plan = plan_session_start_profile(session_id, &meta, data_dir, tr);
        apply_session_start_profile(calls, surface_id, session_id, &plan);
        let options = crate::session_options::session_start(
            calls, host, surface_id, data_dir, session_id, tr,
        );
        restore_as_run(
            calls,
            surface_id,
            session_id,
            owner,
            direct_account(params, data_dir, &spec::root_from_env()),
            plan.profile_file.as_deref(),
            options.as_ref(),
        );

        calls.extend(crate::stop_pairing::settings_file_for_resumed_session(
            surface_id,
            params.get("source").and_then(Value::as_str),
            plan.profile_file.as_deref(),
        ));
        calls.push(HostCall::MetaSet {
            surface_id,
            key: crate::stop_pairing::SETTINGS_SESSION_META_KEY,
            value: session_id.to_string(),
        });
        if let Some(dir) = params
            .get("transcript_path")
            .and_then(Value::as_str)
            .and_then(|p| config_dir_of(Path::new(p)))
        {
            calls.push(HostCall::MetaSet {
                surface_id,
                key: mismatch::CONFIG_DIR_META_KEY,
                value: serde_json::json!({ "session_id": session_id, "dir": dir }).to_string(),
            });
        }
        // reboot 중 session-end가 남긴 종료 표시를 새 session-start 기록으로 갱신한다.
        if let Some(record) = &plan.restamp {
            profile_attach::store(data_dir, session_id, record);
        }
        // 종료 훅이 오지 않은 세션의 오래된 기록도 정리한다.
        profile_attach::sweep(data_dir);
    }
    if event == "session-end" {
        let reason = params.get("reason").and_then(Value::as_str);
        // 소유 실행이 끝나면 기록을 지우지 않고 끝남으로 적는다. 같은 실행의 늦은 훅만 그 기록으로 받는다.
        if let Some(owner) = owner
            && !owner.ended
            && entry::session_end_ends_run(reason)
        {
            let mut ended = owner.clone();
            ended.ended = true;
            calls.push(HostCall::MetaSet {
                surface_id,
                key: meta::RUN_META_KEY,
                value: ended.to_json().to_string(),
            });
        }
        if entry::session_end_ends_run(reason)
            && session.is_some()
            && crate::stop_pairing::settings_owner_session(host, surface_id).as_deref() == session
        {
            // Keep the session file for closed-tab restore, but do not attach these options to
            // an unrelated process later started manually in the same terminal.
            calls.push(HostCall::MetaUnset {
                surface_id,
                key: crate::session_options::META_KEY,
            });
        }
        calls.extend(crate::stop_pairing::settings_file_after_session_end(
            surface_id,
            params.get("reason").and_then(Value::as_str),
            session,
            crate::stop_pairing::settings_owner_session(host, surface_id).as_deref(),
        ));
    }
}

/// 대화 기록 경로(`<구성 폴더>/projects/<작업 폴더>/<세션>.jsonl`)의 구성 폴더.
fn config_dir_of(transcript: &Path) -> Option<&Path> {
    let projects = transcript.parent()?.parent()?;
    (projects.file_name()? == "projects").then(|| projects.parent())?
}

/// 직접 친 `claude`의 계정. 훅이 알린 대화 기록 경로의 구성 폴더로 가린다. 등록 계정 홈도 `root`도 아니면
/// (사용자가 따로 정한 폴더) 모른다.
pub(crate) fn direct_account(
    params: &Value,
    data_dir: Option<&Path>,
    root: &RootView,
) -> Option<AccountArg> {
    let transcript = Path::new(params.get("transcript_path")?.as_str()?);
    let dir = config_dir_of(transcript)?;
    if matches!(root, RootView::Path(root) if root == dir) {
        return Some(AccountArg::SystemDefault);
    }
    let store = crate::account_run::resolve::store(data_dir?);
    let list = store.list(None).ok()?;
    list.rows
        .into_iter()
        .find(|row| dir == store.home_path(&row.id))
        .map(|row| AccountArg::Id(row.id))
}

/// 세션의 계정을 적고, 계정을 알면 복원 명령을 그 계정의 helper 줄로 바꾼다.
///
/// 복원 명령은 앞 단계가 기본 명령 → 프로필 → 옵션 순으로 덧붙인 `claude -r …`이다. helper 줄은 `--` 뒤
/// 인자 위치가 정해져 있어 덧붙일 수 없으므로 세션·프로필·옵션·계정으로 처음부터 다시 만든다. 직접 친
/// `claude`의 계정을 모르면 지금 줄을 둔다. helper 줄을 만들 수 없으면 다른 계정으로 복원되지 않도록 이번
/// 복원 명령을 쓰지 않는다(앞 값이 남는다).
pub(crate) fn restore_as_run(
    calls: &mut Vec<HostCall>,
    surface_id: u32,
    session_id: &str,
    owner: Option<&RunRecord>,
    direct: Option<AccountArg>,
    profile_file: Option<&str>,
    options: Option<&crate::session_options::SessionOptions>,
) {
    let known = owner.map(|o| o.account.clone()).or(direct);
    let pinned = known.is_some();
    let account = known.unwrap_or(AccountArg::SystemDefault);
    calls.push(HostCall::MetaSet {
        surface_id,
        key: meta::SESSION_ACCOUNT_META_KEY,
        value: meta::session_account_value(session_id, &account),
    });
    // System default도 적는다. `claude -r`은 복원할 때의 기본 계정으로 실행된다.
    if !pinned {
        return;
    }
    let line = crate::account_run::line::helper_program()
        .map_err(|e| e.to_string())
        .and_then(|helper| {
            RunLine {
                helper,
                account,
                spawn: None,
                prompt: None,
                disable_1m_context: options.and_then(|o| o.disable_1m_context()),
                claude_args: ClaudeArgs {
                    session: Some(Session::Resume(session_id.to_owned())),
                    settings: profile_file.map(String::from),
                    permission_mode: None,
                    options: options.cloned().unwrap_or_default(),
                }
                .to_vec(),
            }
            .render()
            .map_err(|e| e.what)
        });
    match line {
        Ok(line) => {
            for call in calls.iter_mut() {
                if let HostCall::MetaSet { key, value, .. } = call
                    && *key == RESTORE_COMMAND_META_KEY
                {
                    *value = line.clone();
                }
            }
        }
        Err(e) => {
            calls.retain(|call| {
                !matches!(call, HostCall::MetaSet { key, .. } if *key == RESTORE_COMMAND_META_KEY)
            });
            tracing::warn!(
                "claude session-start s{surface_id}: cannot build the account restore line ({e}) — keeping the previous one"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_folder_is_above_projects() {
        let of = |p: &'static str| config_dir_of(Path::new(p));
        assert_eq!(
            of("/h/config/projects/-w/s.jsonl"),
            Some(Path::new("/h/config"))
        );
        assert_eq!(of("/h/elsewhere/-w/s.jsonl"), None);
        assert_eq!(of("s.jsonl"), None);
    }
}
