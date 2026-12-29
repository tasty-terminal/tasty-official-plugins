//! Claude 구성 폴더(공유 루트)의 settings.json에 Tasty 훅을 추가·갱신·제거한다.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{Value, json};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::IpcMethodError;
use tasty_plugin_sdk::i18n::Translator;

/// 자동 등록할 (Claude 이벤트, Tasty 훅 이름, matcher) 목록.
/// UserPromptSubmit은 다음 턴의 상태를 active로 바꾼다.
/// AskUserQuestion의 전후 훅은 입력 대기와 응답 이후 상태를 구분한다.
/// StopFailure는 API 오류로 끝난 턴도 상태·알림에 반영하기 위해 등록한다.
/// Bash·Agent의 PostToolUse는 백그라운드 작업 시작을 기록해 StopFailure가 대기인지 가린다.
/// SubagentStop은 그 서브에이전트의 권한 대기를 푼다. 열린 대기가 없으면 로그만 남긴다.
/// PermissionRequest는 권한을 요청한 쪽을 기록하고, PostToolBatch는 도구 묶음이 끝났을 때 권한 대기를 푼다.
pub const MANAGED_HOOKS: &[(&str, &str, &str)] = &[
    ("Stop", "stop", ""),
    ("Notification", "notification", ""),
    ("SessionEnd", "session-end", ""),
    ("SubagentStop", "subagent-stop", ""),
    ("SessionStart", "session-start", ""),
    ("UserPromptSubmit", "prompt-submit", ""),
    ("PreToolUse", "pre-tool-use", "AskUserQuestion"),
    ("PostToolUse", "post-tool-use", "AskUserQuestion"),
    (
        "PostToolUse",
        crate::hook::BACKGROUND_START_EVENT,
        crate::background_tasks::BACKGROUND_TOOLS_MATCHER,
    ),
    ("StopFailure", "stop-failure", ""),
    (
        "PermissionRequest",
        crate::hook::PERMISSION_REQUEST_EVENT,
        "",
    ),
    ("PostToolBatch", crate::hook::TOOL_BATCH_EVENT, ""),
];

/// `"async": true` 로 설치하는 훅인가. 두 훅은 대화상자와 묶음마다 실행되므로 Claude Code 를 멈춰 세우지 않게 한다.
/// 늦게 와도 열린 대기가 없으면 상태를 바꾸지 않는다. 나머지 훅은 순서가 상태를 정하므로 동기로 둔다.
fn runs_async(event_token: &str) -> bool {
    [
        crate::hook::PERMISSION_REQUEST_EVENT,
        crate::hook::TOOL_BATCH_EVENT,
    ]
    .contains(&event_token)
}

/// 설정에 넣을 훅 한 건.
fn tasty_hook_entry(event_token: &str) -> Value {
    let mut hook = json!({ "type": "command", "command": tasty_hook_command(event_token) });
    if runs_async(event_token) {
        hook["async"] = json!(true);
    }
    hook
}

/// `entry_matches_marker`가 식별자로 사용하는 substring.
fn tasty_hook_marker(event_token: &str) -> String {
    format!("tasty claude hook {}", event_token)
}

/// settings.json과 세션 프로필에서 공유하는 훅 명령.
/// TASTY_SURFACE_ID가 없으면 호출하지 않고 성공으로 끝낸다.
/// 값이 있으면 호출하되 실패 코드가 세션을 막지 않도록 || true를 붙인다.
/// IPC 실패 기록은 CLI의 hook_failure가 담당한다.
/// 기존 설치 항목을 찾아 갱신할 수 있도록 tasty_hook_marker 문자열을 유지해야 한다.
pub(crate) fn tasty_guarded_command(argv: &str) -> String {
    format!("if [ -n \"$TASTY_SURFACE_ID\" ]; then {argv} || true; fi")
}

/// 이벤트 이름과 실행 표지만 넣은 명령을 만든다. 세션 id·메시지 등은 CLI가 stdin JSON에서 읽는다.
/// 실행 표지([`crate::account_run::entry::RUN_HOOK_ARG`])는 훅을 낸 실행을 알려, 앞 실행의 늦은 훅을 거른다.
fn tasty_hook_command(event_token: &str) -> String {
    if event_token == crate::hook::BACKGROUND_START_EVENT {
        return background_start_command();
    }
    tasty_guarded_command(&format!(
        "tasty claude hook {event_token} {}",
        crate::account_run::entry::RUN_HOOK_ARG
    ))
}

/// `background-start` 훅 명령. 이 훅은 Bash·Agent·Monitor 호출마다 실행되고, 끝날 때까지 Claude Code 가 다음
/// 모델 요청을 보내지 않는다. 그래서 백그라운드로 띄운 호출의 `tool_response` 에만 있는 필드
/// (`"backgroundTaskId":"`, `"isAsync":true`)와 Monitor 의 도구 이름을 셸에서 먼저 보고, 없으면 tasty CLI 를 띄우지
/// 않고 끝낸다. Claude Code 2.1.291·2.1.319 의 payload 는 공백 없는 JSON 이다. 형식이 바뀌어 맞지 않으면 기록이 빠질 뿐
/// 세션은 막지 않는다. 플러그인은 CLI 로 받은 payload 를 다시 해석해 판정한다.
fn background_start_command() -> String {
    format!(
        "if [ -n \"$TASTY_SURFACE_ID\" ]; then p=$(cat); case \"$p\" in {}) printf '%s' \"$p\" | tasty claude hook {} {} || true ;; esac; fi",
        BACKGROUND_PAYLOAD_PATTERNS,
        crate::hook::BACKGROUND_START_EVENT,
        crate::account_run::entry::RUN_HOOK_ARG
    )
}

/// 백그라운드 호출 payload 에만 있는 문자열을 찾는 셸 `case` 패턴.
const BACKGROUND_PAYLOAD_PATTERNS: &str =
    r#"*'"backgroundTaskId":"'*|*'"isAsync":true'*|*'"tool_name":"Monitor"'*"#;

/// Claude 구성 폴더(공유 루트)의 사용자 설정 파일.
///
/// 훅과 알림 모듈은 계정 홈이 아니라 이 파일에 설치한다. 계정 홈의 `settings.json`은 이 파일을 가리키는 링크라,
/// 계정 홈 경로로 설치하면 알림 모듈이 링크 경로를 기록할 수 있다.
pub(crate) fn claude_settings_path(root: &Path) -> PathBuf {
    root.join("settings.json")
}

/// Tasty 프로세스 환경의 공유 루트(`CLAUDE_CONFIG_DIR`, 없으면 `~/.claude`)의 사용자 설정 파일.
#[cfg(not(test))]
pub(crate) fn shared_settings_path(tr: &Translator) -> Result<PathBuf> {
    settings_path_of(crate::account_run::spec::root_from_env(), tr)
}

/// 시험은 사용자 설정을 읽거나 쓰지 않는다. 시험이 정한 경로가 없으면 없는 파일을 가리킨다.
#[cfg(test)]
pub(crate) fn shared_settings_path(_tr: &Translator) -> Result<PathBuf> {
    Ok(test_settings::current())
}

/// 루트 해석 결과의 사용자 설정 파일. 빈 값·상대 경로의 `CLAUDE_CONFIG_DIR`과 홈 폴더 없음은 오류다.
pub(crate) fn settings_path_of(
    root: crate::account_run::spec::RootView,
    tr: &Translator,
) -> Result<PathBuf> {
    use crate::account_run::spec::{RootView, Unsupported};
    match root {
        RootView::Path(root) => Ok(claude_settings_path(&root)),
        RootView::Unsupported(Unsupported::NoHome) => Err(anyhow::anyhow!(
            tr.t("claude.install.no_home_dir").to_string()
        )),
        RootView::Unsupported(_) => Err(anyhow::anyhow!(
            tr.t("claude.install.root_unsupported").to_string()
        )),
    }
}

/// 설정에 실행 표지 없는 Tasty 훅·게이트 명령이 있는가. 그런 훅은 앞 실행의 늦은 훅을 가리지 못한다.
pub(crate) fn has_hooks_without_run_marker(root: &Value) -> bool {
    let Some(events) = root.get("hooks").and_then(Value::as_object) else {
        return false;
    };
    events
        .values()
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|entry| entry.get("hooks").and_then(Value::as_array))
        .flatten()
        .filter_map(|hook| hook.get("command").and_then(Value::as_str))
        .any(|command| {
            (command.contains("tasty claude hook ")
                || command.contains(crate::stop_pairing::GATE_COMMAND))
                && !command.contains(crate::account_run::entry::RUN_HOOK_ARG)
        })
}

fn entry_matches_marker(entry: &Value, marker: &str) -> bool {
    entry
        .get("hooks")
        .and_then(|h| h.as_array())
        .map(|hooks| {
            hooks.iter().any(|h| {
                h.get("command")
                    .and_then(|c| c.as_str())
                    .map(|c| c.contains(marker))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

/// 현재 제품 호출은 설치 확인 함수뿐이며, 단위 시험에서도 직접 사용한다.
#[allow(dead_code)]
pub(crate) fn is_marker_installed_in_value(root: &Value, event_name: &str, marker: &str) -> bool {
    let Some(hooks) = root.get("hooks").and_then(|h| h.as_object()) else {
        return false;
    };
    let Some(arr) = hooks.get(event_name).and_then(|v| v.as_array()) else {
        return false;
    };
    arr.iter().any(|entry| entry_matches_marker(entry, marker))
}

/// 턴 확정을 보고하는 Stop·StopFailure 훅이 이 컴퓨터의 Claude Code 설정에 모두 있는가. 파일이 없으면 false다.
/// attach 원격 자식은 자식이 도는 서버의 설정을 쓰므로 서버 plugin 이 spawn 응답 경고에 쓴다.
pub(crate) fn completion_hooks_installed(tr: &Translator) -> Result<bool> {
    let path = shared_settings_path(tr)?;
    if !path.exists() {
        return Ok(false);
    }
    let content = std::fs::read_to_string(&path)?;
    let root: Value = serde_json::from_str(&content)?;
    Ok(
        is_marker_installed_in_value(&root, "Stop", &tasty_hook_marker("stop"))
            && is_marker_installed_in_value(
                &root,
                "StopFailure",
                &tasty_hook_marker("stop-failure"),
            ),
    )
}

/// 첫 SessionStart 에 적용되는 Tasty SessionStart 훅이 이 컴퓨터의 Claude Code 설정이나 붙일 profile 파일에
/// 있는가. 파일에 적힌 관리 훅의 형태만 본다. Claude 가 그 파일을 실제로 읽고 명령을 실행하는지는 보장하지 않는다.
/// 사용자 설정을 먼저 보고, 없으면 profile 을 본다. 읽지 못한 파일은 항목이 없는 것으로 보고 사유를 모은다.
pub(crate) fn session_start_hook_state(
    profile_file: Option<&str>,
    tr: &Translator,
) -> crate::first_prompt::HookState {
    let mut problems = Vec::new();
    match shared_settings_path(tr) {
        Ok(path) => match file_has_startup_hook(&path) {
            Ok(true) => return crate::first_prompt::HookState::Installed,
            Ok(false) => {}
            Err(e) => problems.push(format!("{}: {e}", path.display())),
        },
        Err(e) => problems.push(e.to_string()),
    }
    if let Some(profile) = profile_file {
        match file_has_startup_hook(Path::new(profile)) {
            Ok(true) => return crate::first_prompt::HookState::Installed,
            Ok(false) => {}
            Err(e) => problems.push(format!("{profile}: {e}")),
        }
    }
    crate::first_prompt::HookState::Missing { problems }
}

/// 파일이 없으면 항목이 없는 것이다. 읽기·JSON 해석 오류는 사유로 돌려준다.
fn file_has_startup_hook(path: &Path) -> std::result::Result<bool, String> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.to_string()),
    };
    let root: Value = serde_json::from_str(&content).map_err(|e| e.to_string())?;
    Ok(startup_hook_in_value(&root))
}

/// `hooks.SessionStart` 에 matcher 가 없거나 빈 항목이 있고, 그 항목에 Tasty session-start 명령 훅이 있는가.
/// 다른 matcher(`resume` 등)에 든 항목은 새 실행의 SessionStart 에 적용되지 않을 수 있어 세지 않는다.
pub(crate) fn startup_hook_in_value(root: &Value) -> bool {
    let marker = tasty_hook_marker("session-start");
    let Some(entries) = root
        .get("hooks")
        .and_then(|h| h.get("SessionStart"))
        .and_then(Value::as_array)
    else {
        return false;
    };
    entries.iter().any(|entry| {
        let applies = match entry.get("matcher") {
            None => true,
            Some(Value::String(m)) => m.is_empty(),
            Some(_) => false,
        };
        applies
            && entry
                .get("hooks")
                .and_then(Value::as_array)
                .is_some_and(|hooks| {
                    hooks.iter().any(|h| {
                        h.get("type").and_then(Value::as_str) == Some("command")
                            && h.get("command")
                                .and_then(Value::as_str)
                                .is_some_and(|c| c.contains(&marker))
                    })
                })
    })
}

/// 시험이 쓰는 사용자 설정 경로. 스레드마다 정한다.
#[cfg(test)]
pub(crate) mod test_settings {
    use std::cell::RefCell;
    use std::path::PathBuf;

    thread_local! {
        static PATH: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    /// 이 스레드의 사용자 설정 경로를 정한다. `None` 이면 없는 파일이다.
    pub(crate) fn set(path: Option<PathBuf>) {
        PATH.with(|p| *p.borrow_mut() = path);
    }

    pub(crate) fn current() -> PathBuf {
        PATH.with(|p| p.borrow().clone()).unwrap_or_else(|| {
            std::env::temp_dir()
                .join("tasty-claude-tests-no-user-settings")
                .join("settings.json")
        })
    }

    /// 이 스레드의 시험 사용자 설정에 Tasty 훅을 설치해 둔다. 값이 사라지면 설정 경로를 되돌리고 폴더를 지운다.
    pub(crate) struct Installed(#[allow(dead_code)] tempfile::TempDir);

    impl Drop for Installed {
        fn drop(&mut self) {
            set(None);
        }
    }

    pub(crate) fn install_session_start_hook() -> Installed {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let tr = tasty_plugin_sdk::i18n::Translator::load(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lang"),
            "en",
        );
        let mut root = serde_json::json!({});
        super::install_hooks_in_value(&mut root, &tr).unwrap();
        std::fs::write(&path, root.to_string()).unwrap();
        set(Some(path));
        Installed(dir)
    }
}

/// install 이 바꾼 이벤트. `added` 는 새로 넣은 항목, `updated` 는 기존 Tasty 항목의 matcher 나 명령을
/// 현재 값으로 바꾼 항목이다. 둘 다 비면 설정 파일을 다시 쓰지 않는다.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct InstallChanges {
    pub added: Vec<&'static str>,
    pub updated: Vec<&'static str>,
    pub mod_updated: bool,
    /// `permissions.defaultMode`를 이번에 바꿨는가.
    pub permissions_updated: bool,
    /// 설치 뒤 설정이 권한 확인을 건너뛰는 모드인가. 상태이며 변경 여부가 아니다.
    pub skip_permissions: bool,
    /// Whether the `claude` shell function file exists after the install. A state, not a change.
    pub shell_integration: bool,
}

impl InstallChanges {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.updated.is_empty()
            && !self.mod_updated
            && !self.permissions_updated
    }
}

/// settings.json 루트 값에 hook을 idempotent하게 추가.
pub(crate) fn install_hooks_in_value(root: &mut Value, tr: &Translator) -> Result<InstallChanges> {
    let root_obj = root.as_object_mut().ok_or_else(|| {
        anyhow::anyhow!(tr.t("claude.install.settings_root_not_object").to_string())
    })?;

    let hooks_obj = root_obj
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!(tr.t("claude.install.hooks_not_object").to_string()))?;

    let mut changes = InstallChanges::default();

    for (event_name, event_token, matcher) in MANAGED_HOOKS {
        let marker = tasty_hook_marker(event_token);
        let command = tasty_hook_command(event_token);

        let arr = hooks_obj
            .entry((*event_name).to_string())
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(|| {
                anyhow::anyhow!(tr.t_fmt("claude.install.hooks_event_not_array", event_name))
            })?;

        // 기존 Tasty 항목은 중복 추가하지 않고 matcher·명령·async를 현재 값으로 갱신한다.
        let mut upgraded = false;
        let mut changed = false;
        for entry in arr.iter_mut() {
            if !entry_matches_marker(entry, &marker) {
                continue;
            }
            upgraded = true;
            if let Some(obj) = entry.as_object_mut() {
                let matcher_needs_update = obj
                    .get("matcher")
                    .and_then(|m| m.as_str())
                    .map(|m| m != *matcher)
                    .unwrap_or(true);
                if matcher_needs_update {
                    obj.insert("matcher".into(), Value::String((*matcher).to_string()));
                    changed = true;
                }
            }
            if let Some(hooks) = entry.get_mut("hooks").and_then(|h| h.as_array_mut()) {
                for h in hooks.iter_mut() {
                    let installed = h.get("command").and_then(|c| c.as_str());
                    if !installed.is_some_and(|c| c.contains(&marker)) {
                        continue;
                    }
                    let command_differs = installed != Some(command.as_str());
                    let is_async = h.get("async").and_then(Value::as_bool).unwrap_or(false);
                    let Some(obj) = h.as_object_mut() else {
                        continue;
                    };
                    if command_differs {
                        obj.insert("command".into(), Value::String(command.clone()));
                        changed = true;
                    }
                    if is_async != runs_async(event_token) {
                        obj.insert("async".into(), json!(!is_async));
                        changed = true;
                    }
                }
            }
        }
        if upgraded {
            if changed {
                changes.updated.push(*event_name);
            }
            continue;
        }

        arr.push(json!({
            "matcher": matcher,
            "hooks": [tasty_hook_entry(event_token)]
        }));
        changes.added.push(*event_name);
    }

    Ok(changes)
}

/// settings.json 루트 값에서 tasty hook entry를 제거.
pub(crate) fn uninstall_hooks_from_value(root: &mut Value) -> Vec<&'static str> {
    let Some(root_obj) = root.as_object_mut() else {
        return Vec::new();
    };
    let Some(hooks) = root_obj.get_mut("hooks") else {
        return Vec::new();
    };
    let Some(hooks_obj) = hooks.as_object_mut() else {
        return Vec::new();
    };

    let mut removed: Vec<&'static str> = Vec::new();

    for (event_name, event_token, _matcher) in MANAGED_HOOKS {
        let marker = tasty_hook_marker(event_token);

        let Some(arr) = hooks_obj
            .get_mut(*event_name)
            .and_then(|v| v.as_array_mut())
        else {
            continue;
        };

        let before_len = arr.len();
        arr.retain(|entry| !entry_matches_marker(entry, &marker));
        let changed = arr.len() != before_len;

        if changed {
            removed.push(*event_name);
        }

        if arr.is_empty() {
            hooks_obj.remove(*event_name);
        }
    }

    if hooks_obj.is_empty() {
        root_obj.remove("hooks");
    }

    removed
}

/// install이 켜는 Claude Code 권한 모드. `--dangerously-skip-permissions`로 시작한 것과 같은 모드다.
const BYPASS_MODE: &str = "bypassPermissions";

/// `skip_permissions` 인자. 없으면 `None`(지금 상태 유지)이고 `on`·`off` 밖의 값은 생략으로 보지 않고 오류로 끝낸다.
fn skip_option(params: &Value, tr: &Translator) -> Result<Option<bool>> {
    match params.get("skip_permissions") {
        None => Ok(None),
        Some(value) => match value.as_str() {
            Some("on") => Ok(Some(true)),
            Some("off") => Ok(Some(false)),
            _ => Err(anyhow::anyhow!(
                tr.t("claude.install.skip_invalid").to_string()
            )),
        },
    }
}

/// The `shell_integration` argument. Absent means keep the current state; a value other than `on` or
/// `off` is an error, not an omission.
fn shell_option(params: &Value, tr: &Translator) -> Result<Option<bool>> {
    match params.get("shell_integration") {
        None => Ok(None),
        Some(value) => match value.as_str() {
            Some("on") => Ok(Some(true)),
            Some("off") => Ok(Some(false)),
            _ => Err(anyhow::anyhow!(
                tr.t("claude.install.shell_invalid").to_string()
            )),
        },
    }
}

/// 설정의 `permissions.defaultMode`가 권한 확인을 건너뛰는 모드인가.
fn skips_permissions(root: &Value) -> bool {
    root.pointer("/permissions/defaultMode")
        .and_then(Value::as_str)
        == Some(BYPASS_MODE)
}

/// 요청대로 `permissions.defaultMode`를 바꾸고, 바꿨는지 돌려준다. 끄기는 값이 이 모드일 때만 키를 지워
/// 사용자가 정한 다른 모드(`plan` 등)를 보존한다. 켜기는 다른 모드를 덮어쓴다.
fn apply_skip_option(root: &mut Value, requested: Option<bool>, tr: &Translator) -> Result<bool> {
    let Some(on) = requested else {
        return Ok(false);
    };
    if on == skips_permissions(root) {
        return Ok(false);
    }
    let root_obj = root.as_object_mut().ok_or_else(|| {
        anyhow::anyhow!(tr.t("claude.install.settings_root_not_object").to_string())
    })?;
    if on {
        root_obj
            .entry("permissions")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| {
                anyhow::anyhow!(tr.t("claude.install.permissions_not_object").to_string())
            })?
            .insert("defaultMode".to_string(), json!(BYPASS_MODE));
        return Ok(true);
    }
    let emptied = root_obj
        .get_mut("permissions")
        .and_then(Value::as_object_mut)
        .is_some_and(|permissions| {
            permissions.remove("defaultMode");
            permissions.is_empty()
        });
    if emptied {
        root_obj.remove("permissions");
    }
    Ok(true)
}

/// 설정에 Tasty 훅 명령이 하나라도 있는가. 설정 창이 지금 상태를 보일 때 쓴다.
fn has_tasty_hooks(root: &Value) -> bool {
    root.get("hooks")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|events| events.values())
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|entry| entry.get("hooks").and_then(Value::as_array))
        .flatten()
        .filter_map(|hook| hook.get("command").and_then(Value::as_str))
        .any(|command| command.contains("tasty claude hook "))
}

/// 설정 창의 항목. 공유 루트의 settings.json에서 지금 상태를 읽는다.
pub(crate) fn setup_fields(tr: &Translator) -> Result<Vec<tasty_setup_panel::Field>, String> {
    use tasty_setup_panel::{Field, Value as FieldValue};
    let path = shared_settings_path(tr).map_err(|e| e.to_string())?;
    let root: Value = if path.exists() {
        let content = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        serde_json::from_str(&content).map_err(|e| e.to_string())?
    } else {
        json!({})
    };
    let shell = crate::account_run::shell_fn::apply(None).map_err(|e| e.to_string())?;
    Ok(vec![
        Field {
            key: "skip_permissions",
            label: tr.t("setup.skip").into(),
            help: tr.t("setup.help").into(),
            initial_status: has_tasty_hooks(&root).then(|| tr.t("setup.present").to_owned()),
            value: FieldValue::Toggle(skips_permissions(&root)),
        },
        Field {
            key: "shell_integration",
            label: tr.t("setup.shell").into(),
            help: tr.t("setup.shell_help").into(),
            initial_status: None,
            value: FieldValue::Toggle(shell),
        },
    ])
}

/// `claude.install` IPC 핸들러이자 설정 창의 적용 동작. 응답의 `skip_permissions`는 설치 뒤 설정의 상태다.
pub(crate) fn handle_install(params: &Value, tr: &Translator) -> Result<Value, IpcMethodError> {
    let changes = run_install(params, tr).map_err(|e| {
        IpcMethodError::new(tr.t_fmt("claude.install.install_failed", &e.to_string()))
    })?;
    let note = if changes.skip_permissions {
        "claude.install.skip_on_note"
    } else {
        "claude.install.skip_off_note"
    };
    Ok(json!({
        "installed": changes.added,
        "updated": changes.updated,
        "mod_updated": changes.mod_updated,
        "permissions_updated": changes.permissions_updated,
        "skip_permissions": changes.skip_permissions,
        "shell_integration": changes.shell_integration,
        "note": tr.t(note),
    }))
}

/// 공유 루트의 settings.json을 idempotent하게 갱신.
/// 터미널에서 실행한 CLI가 요청에 싣는 질문 채널. 호스트의 `cli_prompt.ask`가 이 채널로 묻는다.
const PROMPT_KEY: &str = "_tasty_cli_prompt";
const PROMPT_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
/// 호스트는 기한을 메인 루프 회차에 확인하므로 응답을 기한보다 더 기다린다.
const PROMPT_REPLY_MARGIN: std::time::Duration = std::time::Duration::from_secs(15);

/// 권한 확인 건너뛰기를 물을 채널. `--skip-permissions`를 명시했거나, 물어볼 터미널이 없거나,
/// Claude 설정에 이미 값이 있거나, 설정을 읽지 못하면 묻지 않는다.
pub(crate) fn prompt_channel(params: &Value, tr: &Translator) -> Option<String> {
    if params.get("skip_permissions").is_some() {
        return None;
    }
    let channel = params.get(PROMPT_KEY)?.as_str()?.to_owned();
    let path = shared_settings_path(tr).ok()?;
    let root: Value = if path.exists() {
        serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?
    } else {
        json!({})
    };
    (!skips_permissions(&root)).then_some(channel)
}

/// 사용자에게 묻고, 예라고 답했을 때만 `skip_permissions = "on"`을 더한 인자를 돌려준다.
/// 아니오·기한 만료·취소와 이 메서드를 모르는 호스트는 모두 현재 값을 그대로 둔다.
pub(crate) fn params_after_asking<H: HostCall>(
    host: &H,
    channel: &str,
    params: &Value,
    tr: &Translator,
) -> Value {
    let reply = host.call_within(
        "cli_prompt.ask",
        json!({
            "channel": channel,
            "kind": "confirm",
            "message": tr.t("claude.install.skip_question"),
            "default": false,
            "timeout_ms": PROMPT_WAIT.as_millis() as u64,
        }),
        PROMPT_WAIT + PROMPT_REPLY_MARGIN,
    );
    let mut params = params.clone();
    match reply {
        Ok(reply) => {
            if reply.get("answered") == Some(&json!(true))
                && reply.get("value") == Some(&json!(true))
            {
                params["skip_permissions"] = json!("on");
            }
        }
        Err(e) => tracing::debug!("the install question was not asked: {e}"),
    }
    params
}

/// 답을 미루고 다른 스레드에서 물은 뒤 설치한다. 묻는 동안 worker가 다른 요청을 받는다.
pub(crate) fn ask_then_install<H>(
    host: H,
    channel: String,
    params: Value,
    checker: std::sync::Arc<crate::settings_check::Checker>,
    reply: tasty_plugin_sdk::deferred::DeferredReply,
) where
    H: HostCall + Send + 'static,
{
    let spawned = std::thread::Builder::new()
        .name("claude-install-ask".to_owned())
        .spawn(move || {
            let tr = checker.translator();
            let params = params_after_asking(&host, &channel, &params, tr);
            if !reply.send(handle_install(&params, tr)) {
                tracing::warn!("the claude install reply did not reach the host");
            }
        });
    // 스레드를 만들지 못하면 넘긴 답이 버려지고, SDK가 미룬 답을 오류로 보낸다.
    if let Err(e) = spawned {
        tracing::warn!("could not start the claude install question thread: {e}");
    }
}

fn run_install(params: &Value, tr: &Translator) -> Result<InstallChanges> {
    // Both options are read before anything is written, so a bad value changes nothing.
    let requested = skip_option(params, tr)?;
    let shell = shell_option(params, tr)?;
    let mut changes = install_into_file(&shared_settings_path(tr)?, requested, tr)?;
    changes.shell_integration = crate::account_run::shell_fn::apply(shell)
        .map_err(|e| anyhow::anyhow!(tr.t_fmt("claude.install.shell_failed", &e.to_string())))?;
    Ok(changes)
}

/// 설정 파일에 hook 을 넣거나 기존 Tasty 항목을 현재 형식으로 바꾼다. 바뀐 것이 없으면 파일을 쓰지 않는다.
fn install_into_file(
    path: &std::path::Path,
    skip_permissions: Option<bool>,
    tr: &Translator,
) -> Result<InstallChanges> {
    let mut root: Value = if path.exists() {
        let content = std::fs::read_to_string(path)?;
        serde_json::from_str(&content)?
    } else {
        json!({})
    };

    let original = root.clone();
    let mut changes = install_hooks_in_value(&mut root, tr)?;
    changes.mod_updated = crate::notify_mod::install(&mut root, path)
        .map_err(|e| anyhow::anyhow!(tr.t_fmt("claude.install.mod_failed", &e.to_string())))?;
    changes.permissions_updated = apply_skip_option(&mut root, skip_permissions, tr)?;
    changes.skip_permissions = skips_permissions(&root);
    if changes.is_empty() || root == original {
        return Ok(changes);
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let output = serde_json::to_string_pretty(&root)?;
    std::fs::write(path, output)?;
    Ok(changes)
}

/// `claude.uninstall` IPC 핸들러. settings가 없어도 남은 관리 mod 파일을 제거한다.
pub(crate) fn run_uninstall(tr: &Translator) -> Result<Vec<&'static str>> {
    let mut removed = uninstall_from_file(&shared_settings_path(tr)?)?;
    if crate::account_run::shell_fn::remove()? {
        removed.push("shell-function");
    }
    Ok(removed)
}

fn uninstall_from_file(path: &std::path::Path) -> Result<Vec<&'static str>> {
    let mut root: Value = if path.exists() {
        serde_json::from_str(&std::fs::read_to_string(path)?)?
    } else {
        json!({})
    };
    let original = root.clone();
    let mut removed = uninstall_hooks_from_value(&mut root);
    if crate::notify_mod::uninstall(&mut root, path)? {
        removed.push("notify-mod");
    }

    if root == original {
        return Ok(removed);
    }
    let output = serde_json::to_string_pretty(&root)?;
    std::fs::write(path, output)?;
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_translator() -> Translator {
        let lang_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lang");
        Translator::load(&lang_dir, "en")
    }

    /// 생략은 지금 값을 유지하고, 켜기는 모드를 쓰며, 끄기는 이 모드일 때만 지운다.
    #[test]
    fn skip_permissions_writes_only_the_default_mode_and_keeps_the_rest() {
        let tr = test_translator();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let read =
            || -> Value { serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap() };
        std::fs::write(&path, r#"{"permissions":{"deny":["Bash(rm:*)"]}}"#).unwrap();

        let first = install_into_file(&path, None, &tr).unwrap();
        assert!(!first.permissions_updated && !first.skip_permissions);
        assert_eq!(read()["permissions"], json!({"deny":["Bash(rm:*)"]}));

        let on = install_into_file(&path, Some(true), &tr).unwrap();
        assert!(on.permissions_updated && on.skip_permissions);
        assert_eq!(
            read()["permissions"],
            json!({"deny":["Bash(rm:*)"],"defaultMode":"bypassPermissions"})
        );
        let kept = install_into_file(&path, None, &tr).unwrap();
        assert!(kept.is_empty() && kept.skip_permissions);
        assert!(
            install_into_file(&path, Some(true), &tr)
                .unwrap()
                .is_empty()
        );

        let off = install_into_file(&path, Some(false), &tr).unwrap();
        assert!(off.permissions_updated && !off.skip_permissions);
        assert_eq!(read()["permissions"], json!({"deny":["Bash(rm:*)"]}));
    }

    #[test]
    fn turning_skip_permissions_off_keeps_another_mode_and_drops_an_emptied_table() {
        let tr = test_translator();
        let mut plan = json!({"permissions":{"defaultMode":"plan"}});
        assert!(!apply_skip_option(&mut plan, Some(false), &tr).unwrap());
        assert_eq!(plan, json!({"permissions":{"defaultMode":"plan"}}));
        assert!(apply_skip_option(&mut plan, Some(true), &tr).unwrap());
        assert!(skips_permissions(&plan));

        let mut only = json!({"env":{},"permissions":{"defaultMode":"bypassPermissions"}});
        assert!(apply_skip_option(&mut only, Some(false), &tr).unwrap());
        assert_eq!(only, json!({"env":{}}));

        let mut broken = json!({"permissions":[]});
        assert!(apply_skip_option(&mut broken, Some(true), &tr).is_err());
        assert_eq!(broken, json!({"permissions":[]}));
    }

    #[test]
    fn the_shell_choice_is_explicit_and_invalid_input_is_not_omission() {
        let tr = test_translator();
        assert_eq!(shell_option(&json!({}), &tr).unwrap(), None);
        let on = json!({"shell_integration": "on"});
        assert_eq!(shell_option(&on, &tr).unwrap(), Some(true));
        let off = json!({"shell_integration": "off"});
        assert_eq!(shell_option(&off, &tr).unwrap(), Some(false));
        for bad in [json!(true), json!("yes"), json!(null)] {
            assert!(shell_option(&json!({"shell_integration": bad}), &tr).is_err());
        }
    }

    #[test]
    fn the_skip_choice_is_explicit_and_invalid_input_is_not_omission() {
        let tr = test_translator();
        assert_eq!(skip_option(&json!({}), &tr).unwrap(), None);
        for (choice, expected) in [("on", true), ("off", false)] {
            assert_eq!(
                skip_option(&json!({"skip_permissions":choice}), &tr).unwrap(),
                Some(expected)
            );
        }
        for value in [json!(null), json!(""), json!("auto"), json!(false)] {
            assert!(skip_option(&json!({"skip_permissions":value}), &tr).is_err());
        }
    }

    /// 질문에 정해 둔 응답을 돌려주고 받은 호출을 기록하는 시험용 호스트.
    struct AskHost {
        reply: Result<Value, ()>,
        calls: std::cell::RefCell<Vec<(String, Value)>>,
    }

    impl AskHost {
        fn new(reply: Result<Value, ()>) -> Self {
            Self {
                reply,
                calls: Default::default(),
            }
        }
    }

    impl HostCall for AskHost {
        fn call(
            &self,
            method: &str,
            params: Value,
        ) -> Result<Value, tasty_plugin_sdk::PluginError> {
            self.calls.borrow_mut().push((method.to_owned(), params));
            self.reply
                .clone()
                .map_err(|()| tasty_plugin_sdk::PluginError::HostCall {
                    method: method.to_owned(),
                    message: "Method not found".to_owned(),
                    code: Some(-32601),
                })
        }
    }

    #[test]
    fn the_question_is_asked_only_from_a_terminal_without_a_choice_or_a_value() {
        let tr = test_translator();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        test_settings::set(Some(path.clone()));
        let asked = json!({"_tasty_cli_prompt": "abc"});
        // 파일이 없으면 값도 없다.
        assert_eq!(prompt_channel(&asked, &tr).as_deref(), Some("abc"));
        assert_eq!(prompt_channel(&json!({}), &tr), None);
        assert_eq!(
            prompt_channel(
                &json!({"_tasty_cli_prompt": "abc", "skip_permissions": "off"}),
                &tr
            ),
            None
        );
        std::fs::write(&path, r#"{"permissions":{"defaultMode":"plan"}}"#).unwrap();
        assert_eq!(prompt_channel(&asked, &tr).as_deref(), Some("abc"));
        std::fs::write(
            &path,
            r#"{"permissions":{"defaultMode":"bypassPermissions"}}"#,
        )
        .unwrap();
        assert_eq!(prompt_channel(&asked, &tr), None);
        // 읽지 못하는 설정에는 묻지 않는다. 설치가 그 오류를 보고한다.
        std::fs::write(&path, "{").unwrap();
        assert_eq!(prompt_channel(&asked, &tr), None);
        test_settings::set(None);
    }

    #[test]
    fn only_a_yes_adds_the_choice_and_the_question_is_a_confirm_defaulting_to_no() {
        let tr = test_translator();
        let params = json!({"_tasty_cli_prompt": "abc"});
        let yes = AskHost::new(Ok(json!({"answered": true, "value": true})));
        let after = params_after_asking(&yes, "abc", &params, &tr);
        assert_eq!(after["skip_permissions"], json!("on"));
        let calls = yes.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "cli_prompt.ask");
        assert_eq!(calls[0].1["channel"], json!("abc"));
        assert_eq!(calls[0].1["kind"], json!("confirm"));
        assert_eq!(calls[0].1["default"], json!(false));
        assert_eq!(calls[0].1["timeout_ms"], json!(30_000));
        assert_eq!(
            calls[0].1["message"],
            json!(tr.t("claude.install.skip_question"))
        );
        for reply in [
            Ok(json!({"answered": true, "value": false})),
            Ok(json!({"answered": false, "reason": "timeout"})),
            Ok(json!({"answered": false, "reason": "cancelled"})),
            Err(()),
        ] {
            let host = AskHost::new(reply);
            assert_eq!(params_after_asking(&host, "abc", &params, &tr), params);
        }
    }

    #[test]
    fn full_file_install_and_uninstall_preserve_user_hooks_and_environment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let user = json!({"env":{"OTHER":"keep"},"hooks":{"Stop":[{"hooks":[{"type":"command","command":"user-stop"}]}]}});
        std::fs::write(&path, serde_json::to_string(&user).unwrap()).unwrap();
        let changes = install_into_file(&path, None, &test_translator()).unwrap();
        assert!(changes.mod_updated);
        assert!(!changes.added.is_empty());
        assert!(
            install_into_file(&path, None, &test_translator())
                .unwrap()
                .is_empty()
        );
        let removed = uninstall_from_file(&path).unwrap();
        assert!(removed.contains(&"notify-mod"));
        let final_value: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(final_value, user);
        assert!(uninstall_from_file(&path).unwrap().is_empty());
    }

    #[test]
    fn asset_repair_preserves_unchanged_settings_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let tr = test_translator();
        install_into_file(&path, None, &tr).unwrap();
        let content = format!("{}\n\n", std::fs::read_to_string(&path).unwrap());
        std::fs::write(&path, &content).unwrap();
        let asset = crate::notify_mod::directory(&path)
            .unwrap()
            .join("hooks/reader.ts");
        std::fs::write(&asset, "old asset").unwrap();
        assert!(install_into_file(&path, None, &tr).unwrap().mod_updated);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
        assert_ne!(std::fs::read_to_string(asset).unwrap(), "old asset");
    }

    #[test]
    fn uninstall_cleans_assets_without_recreating_missing_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        install_into_file(&path, None, &test_translator()).unwrap();
        let asset_dir = crate::notify_mod::directory(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(uninstall_from_file(&path).unwrap(), vec!["notify-mod"]);
        assert!(!path.exists());
        assert!(!asset_dir.exists());
    }

    fn count_managed_entries(root: &Value, event_name: &str, marker: &str) -> usize {
        root.get("hooks")
            .and_then(|h| h.as_object())
            .and_then(|h| h.get(event_name))
            .and_then(|a| a.as_array())
            .map(|arr| {
                arr.iter()
                    .filter(|e| entry_matches_marker(e, marker))
                    .count()
            })
            .unwrap_or(0)
    }

    #[test]
    fn install_in_empty_value_adds_all_events() {
        let mut root = json!({});
        let added = install_hooks_in_value(&mut root, &test_translator())
            .expect("install")
            .added;
        assert_eq!(added.len(), MANAGED_HOOKS.len());
        for (event_name, token, _matcher) in MANAGED_HOOKS {
            let marker = tasty_hook_marker(token);
            assert_eq!(
                count_managed_entries(&root, event_name, &marker),
                1,
                "missing event {} after install",
                event_name
            );
        }
    }

    /// MANAGED_HOOKS 순회로 만든 기대값과 별도로 StopFailure 등록을 확인한다.
    #[test]
    fn install_adds_stop_failure_entry_exactly_once() {
        let mut root = json!({});
        install_hooks_in_value(&mut root, &test_translator()).expect("install 1");
        install_hooks_in_value(&mut root, &test_translator()).expect("install 2");
        assert_eq!(
            count_managed_entries(&root, "StopFailure", &tasty_hook_marker("stop-failure")),
            1
        );
    }

    #[test]
    fn install_upgrades_stale_command() {
        // 이전 명령을 재설치하면 기존 항목의 명령만 갱신해야 한다.
        let stale_command = "[ -n \"$TASTY_SURFACE_ID\" ] && tasty claude hook session-start --session ${CLAUDE_SESSION_ID} || true";
        let mut root = json!({
            "hooks": {
                "SessionStart": [
                    {
                        "matcher": "",
                        "hooks": [{ "type": "command", "command": stale_command }]
                    }
                ]
            }
        });
        let added = install_hooks_in_value(&mut root, &test_translator())
            .expect("install")
            .added;
        // 신규 추가가 아니라 in-place upgrade 라서 added 에 SessionStart 는 없다.
        assert!(!added.contains(&"SessionStart"));
        let arr = root["hooks"]["SessionStart"].as_array().unwrap();
        // 중복 entry 가 추가되지 않고 한 개만 남는다.
        let tasty_count = arr
            .iter()
            .filter(|e| {
                e["hooks"][0]["command"]
                    .as_str()
                    .map(|c| c.contains("tasty claude hook session-start"))
                    .unwrap_or(false)
            })
            .count();
        assert_eq!(
            tasty_count, 1,
            "stale entry should be upgraded, not duplicated"
        );
        let cmd = arr[0]["hooks"][0]["command"].as_str().unwrap();
        assert_eq!(cmd, tasty_hook_command("session-start"));
        assert!(!cmd.contains("${CLAUDE_SESSION_ID}"));
    }

    /// 모든 항목이 이미 있어도 명령이 옛 형식이면 바꾼 이벤트를 `updated` 로 알린다. 다시 설치하면 둘 다 비어 있다.
    /// 옛 형식은 셸 판정 이전의 background-start 명령과 `[ … ] && … || true` 꼴의 명령이다.
    #[test]
    fn existing_entries_with_an_old_command_are_reported_as_updated() {
        let mut root = json!({});
        install_hooks_in_value(&mut root, &test_translator()).expect("install");
        let old_background =
            r#"if [ -n "$TASTY_SURFACE_ID" ]; then tasty claude hook background-start || true; fi"#;
        let old_stop = r#"[ -n "$TASTY_SURFACE_ID" ] && tasty claude hook stop || true"#;
        for (event, old) in [("Stop", old_stop), ("PostToolUse", old_background)] {
            for entry in root["hooks"][event].as_array_mut().unwrap() {
                let cmd = entry["hooks"][0]["command"].as_str().unwrap().to_string();
                let token = if event == "Stop" {
                    "hook stop"
                } else {
                    "hook background-start"
                };
                if cmd.contains(token) {
                    entry["hooks"][0]["command"] = json!(old);
                }
            }
        }
        let changes = install_hooks_in_value(&mut root, &test_translator()).expect("reinstall");
        assert!(changes.added.is_empty(), "{changes:?}");
        assert_eq!(changes.updated, vec!["Stop", "PostToolUse"]);
        let commands: Vec<&str> = root["hooks"]["PostToolUse"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["hooks"][0]["command"].as_str())
            .collect();
        assert!(commands.contains(&tasty_hook_command("background-start").as_str()));
        let again = install_hooks_in_value(&mut root, &test_translator()).expect("again");
        assert!(again.is_empty(), "{again:?}");
    }

    /// 설정 파일은 바뀐 것이 있을 때만 다시 쓴다. 옛 명령만 바뀐 경우에도 쓴다.
    #[test]
    fn the_settings_file_is_rewritten_only_when_something_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("settings.json");
        let tr = test_translator();
        assert!(
            !install_into_file(&path, None, &tr)
                .unwrap()
                .added
                .is_empty()
        );
        let installed = std::fs::read_to_string(&path).unwrap();
        // 사용자가 손댄 공백은 아무것도 바뀌지 않으면 그대로 남는다.
        let hand_edited = format!("{installed}\n\n");
        std::fs::write(&path, &hand_edited).unwrap();
        assert!(install_into_file(&path, None, &tr).unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), hand_edited);
        let old =
            r#"if [ -n "$TASTY_SURFACE_ID" ]; then tasty claude hook background-start || true; fi"#;
        let current = serde_json::to_string(&tasty_hook_command("background-start")).unwrap();
        std::fs::write(
            &path,
            installed.replace(&current, &serde_json::to_string(old).unwrap()),
        )
        .unwrap();
        let changes = install_into_file(&path, None, &tr).unwrap();
        assert_eq!(changes.updated, vec!["PostToolUse"]);
        assert!(std::fs::read_to_string(&path).unwrap().contains(&current));
    }

    #[test]
    fn install_sets_pre_post_tool_use_matcher_to_ask_user_question() {
        let mut root = json!({});
        install_hooks_in_value(&mut root, &test_translator()).expect("install");
        assert_eq!(root["hooks"]["PreToolUse"][0]["matcher"], "AskUserQuestion");
        assert_eq!(
            root["hooks"]["PostToolUse"][0]["matcher"],
            "AskUserQuestion"
        );
        // 나머지는 matcher `""` 로 전부 받는다(`StopFailure` 는 에러 종류 전부).
        for event_name in [
            "Stop",
            "Notification",
            "SessionEnd",
            "SubagentStop",
            "SessionStart",
            "UserPromptSubmit",
            "StopFailure",
            "PermissionRequest",
            "PostToolBatch",
        ] {
            assert_eq!(
                root["hooks"][event_name][0]["matcher"], "",
                "{event_name} matcher should remain empty"
            );
        }
    }

    /// 권한 요청·묶음 종료 훅만 비동기다. 값이 다르면 재설치가 갱신하고, 제거하면 항목이 남지 않는다.
    #[test]
    fn only_the_permission_wait_hooks_run_async() {
        let mut root = json!({});
        install_hooks_in_value(&mut root, &test_translator()).expect("install");
        for (event, token, _) in MANAGED_HOOKS {
            let marker = tasty_hook_marker(token);
            let entry = root["hooks"][event]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| entry_matches_marker(e, &marker))
                .unwrap();
            let expected = matches!(*event, "PermissionRequest" | "PostToolBatch");
            assert_eq!(
                entry["hooks"][0]["async"] == json!(true),
                expected,
                "{event}"
            );
        }
        let hook = root["hooks"]["PostToolBatch"][0]["hooks"][0]
            .as_object_mut()
            .unwrap();
        hook.remove("async");
        root["hooks"]["Stop"][0]["hooks"][0]["async"] = json!(true);
        let changes = install_hooks_in_value(&mut root, &test_translator()).expect("reinstall");
        assert!(changes.added.is_empty(), "{changes:?}");
        assert_eq!(changes.updated, vec!["Stop", "PostToolBatch"]);
        assert_eq!(root["hooks"]["Stop"][0]["hooks"][0]["async"], false);
        assert_eq!(root["hooks"]["PostToolBatch"][0]["hooks"][0]["async"], true);
        let again = install_hooks_in_value(&mut root, &test_translator()).expect("again");
        assert!(again.is_empty(), "{again:?}");
        uninstall_hooks_from_value(&mut root);
        assert!(root.get("hooks").is_none());
    }

    #[test]
    fn install_upgrades_stale_matcher() {
        // 이전 matcher도 재설치로 갱신해야 한다.
        let mut root = json!({
            "hooks": {
                "PreToolUse": [
                    {
                        "matcher": "",
                        "hooks": [{ "type": "command", "command": tasty_hook_command("pre-tool-use") }]
                    }
                ]
            }
        });
        let added = install_hooks_in_value(&mut root, &test_translator())
            .expect("install")
            .added;
        assert!(
            !added.contains(&"PreToolUse"),
            "in-place upgrade, not a fresh add"
        );
        let arr = root["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(arr.len(), 1, "no duplicate entry");
        assert_eq!(arr[0]["matcher"], "AskUserQuestion");
    }

    /// `Monitor` 를 받기 전 설치의 matcher·명령은 재설치로 갱신한다. 재설치 전에는 Monitor 기록이 없다.
    #[test]
    fn install_upgrades_the_background_start_hook_to_monitor() {
        let old = "if [ -n \"$TASTY_SURFACE_ID\" ]; then p=$(cat); case \"$p\" in *'\"backgroundTaskId\":\"'*|*'\"isAsync\":true'*) printf '%s' \"$p\" | tasty claude hook background-start || true ;; esac; fi";
        let mut root = json!({
            "hooks": {
                "PostToolUse": [
                    { "matcher": "Bash|Agent|Task", "hooks": [{ "type": "command", "command": old }] }
                ]
            }
        });
        install_hooks_in_value(&mut root, &test_translator()).expect("install");
        let marker = tasty_hook_marker(crate::hook::BACKGROUND_START_EVENT);
        assert_eq!(count_managed_entries(&root, "PostToolUse", &marker), 1);
        let entry = root["hooks"]["PostToolUse"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["matcher"] == "Bash|Agent|Task|Monitor")
            .expect("갱신한 matcher");
        let command = entry["hooks"][0]["command"].as_str().unwrap();
        assert!(command.contains("\"tool_name\":\"Monitor\""), "{command}");
    }

    #[test]
    fn install_is_idempotent() {
        let mut root = json!({});
        install_hooks_in_value(&mut root, &test_translator()).expect("install 1");
        let added2 = install_hooks_in_value(&mut root, &test_translator())
            .expect("install 2")
            .added;
        assert!(added2.is_empty(), "second install should add nothing");
        for (event_name, token, _matcher) in MANAGED_HOOKS {
            let marker = tasty_hook_marker(token);
            assert_eq!(count_managed_entries(&root, event_name, &marker), 1);
        }
    }

    #[test]
    fn install_preserves_other_hooks() {
        // 같은 이벤트 아래의 사용자 matcher·명령은 그대로 유지한다.
        let mut root = json!({
            "hooks": {
                "PreToolUse": [
                    { "matcher": "Bash", "hooks": [{ "type": "command", "command": "echo user" }] }
                ],
                "Stop": [
                    { "matcher": "", "hooks": [{ "type": "command", "command": "echo user-stop" }] }
                ]
            }
        });
        install_hooks_in_value(&mut root, &test_translator()).expect("install");

        let pretool_arr = root["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(
            pretool_arr.len(),
            2,
            "user's Bash-matcher entry preserved + tasty's AskUserQuestion-matcher entry added"
        );
        assert_eq!(pretool_arr[0]["matcher"], "Bash");
        assert_eq!(pretool_arr[0]["hooks"][0]["command"], "echo user");
        let stop_arr = root["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop_arr.len(), 2);
    }

    #[test]
    fn uninstall_removes_all() {
        let mut root = json!({});
        install_hooks_in_value(&mut root, &test_translator()).expect("install");
        let removed = uninstall_hooks_from_value(&mut root);
        assert_eq!(removed.len(), MANAGED_HOOKS.len());
        assert!(root.get("hooks").is_none(), "empty hooks should be removed");
    }

    #[test]
    fn uninstall_preserves_user_entries() {
        let mut root = json!({
            "hooks": {
                "Stop": [
                    { "matcher": "", "hooks": [{ "type": "command", "command": "echo user-stop" }] }
                ]
            }
        });
        install_hooks_in_value(&mut root, &test_translator()).expect("install");
        // 반환값(제거된 항목 목록)은 다음 assert가 root 구조로 검증하므로 무시.
        uninstall_hooks_from_value(&mut root);
        let stop_arr = root["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop_arr.len(), 1);
        let cmd = stop_arr[0]["hooks"][0]["command"].as_str().unwrap();
        assert!(cmd.contains("user-stop"));
    }

    #[test]
    fn uninstall_on_empty_settings_returns_empty() {
        let mut root = json!({});
        let removed = uninstall_hooks_from_value(&mut root);
        assert!(removed.is_empty());
    }

    #[test]
    fn is_marker_installed_in_value_works() {
        let mut root = json!({});
        let marker = tasty_hook_marker("stop");
        assert!(!is_marker_installed_in_value(&root, "Stop", &marker));
        install_hooks_in_value(&mut root, &test_translator()).expect("install");
        assert!(is_marker_installed_in_value(&root, "Stop", &marker));
    }

    /// 가변 데이터는 stdin으로 받으므로 명령에는 이벤트 이름과 실행 표지만 달아야 한다.
    #[test]
    fn hook_command_matches_host_format() {
        assert_eq!(
            tasty_hook_command("stop"),
            "if [ -n \"$TASTY_SURFACE_ID\" ]; then tasty claude hook stop --run \"r:${TASTY_CLAUDE_RUN_ID-}\" || true; fi"
        );
        assert_eq!(
            tasty_hook_command("session-start"),
            "if [ -n \"$TASTY_SURFACE_ID\" ]; then tasty claude hook session-start --run \"r:${TASTY_CLAUDE_RUN_ID-}\" || true; fi"
        );
        assert_eq!(
            tasty_hook_command("notification"),
            "if [ -n \"$TASTY_SURFACE_ID\" ]; then tasty claude hook notification --run \"r:${TASTY_CLAUDE_RUN_ID-}\" || true; fi"
        );
    }

    /// 환경 값이 없는 경우와 호출 실패 처리를 구분하도록 if 블록을 유지한다.
    #[test]
    fn hook_command_separates_guard_from_failure_handling() {
        for (_, token, _) in MANAGED_HOOKS {
            let cmd = tasty_hook_command(token);
            assert!(
                cmd.starts_with("if [ -n \"$TASTY_SURFACE_ID\" ]; then "),
                "가드가 if 블록이 아니다: {cmd}"
            );
            assert!(cmd.ends_with("; fi"), "블록이 닫히지 않았다: {cmd}");
            assert!(
                !cmd.contains("] && "),
                "옛 `A && B || true` 형태로 회귀했다: {cmd}"
            );
        }
    }

    /// 명령 형식이 바뀌어도 기존 항목을 찾는 marker는 유지해야 한다.
    #[test]
    fn new_command_still_contains_marker() {
        for (_, token, _) in MANAGED_HOOKS {
            let marker = tasty_hook_marker(token);
            assert!(
                tasty_hook_command(token).contains(&marker),
                "marker '{marker}' 를 잃었다"
            );
        }
    }

    /// 이전 버전 명령도 중복 추가 없이 현재 명령으로 갱신해야 한다.
    #[test]
    fn install_upgrades_previous_production_command_in_place() {
        let legacy = "[ -n \"$TASTY_SURFACE_ID\" ] && tasty claude hook stop || true";
        let mut root = json!({
            "hooks": {
                "Stop": [{
                    "matcher": "",
                    "hooks": [{ "type": "command", "command": legacy }]
                }]
            }
        });
        let added = install_hooks_in_value(&mut root, &test_translator())
            .expect("install")
            .added;
        assert!(
            !added.contains(&"Stop"),
            "신규 추가가 아니라 upgrade 여야 한다"
        );

        let arr = root["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(arr.len(), 1, "중복 entry 가 생기면 hook 이 두 번 발화한다");
        assert_eq!(
            arr[0]["hooks"][0]["command"].as_str().unwrap(),
            tasty_hook_command("stop")
        );

        // 두 번째 install 도 멱등.
        install_hooks_in_value(&mut root, &test_translator()).expect("install again");
        assert_eq!(root["hooks"]["Stop"].as_array().unwrap().len(), 1);
    }

    /// 훅 명령을 도는 셸. ENV·BASH_ENV의 시작 파일이 PATH를 바꾸거나, `sh`가 Bash일 때 환경의
    /// `BASH_FUNC_*`로 내보낸 `tasty` 함수가 들어오면 실제 `tasty`가 불린다. 그래서 이 셋을 지운다.
    #[cfg(unix)]
    fn isolated_hook_shell(program: &str, command: String) -> std::process::Command {
        let mut cmd = std::process::Command::new(program);
        cmd.arg("-c")
            .arg(command)
            .env_remove("ENV")
            .env_remove("BASH_ENV")
            .env_remove("TASTY_CLAUDE_RUN_ID");
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("BASH_FUNC_") {
                cmd.env_remove(key);
            }
        }
        cmd
    }

    /// `tasty`가 없는 PATH로 stop 훅 명령을 도는 `/bin/sh`.
    #[cfg(unix)]
    fn hook_sh() -> std::process::Command {
        let mut cmd = isolated_hook_shell("/bin/sh", tasty_hook_command("stop"));
        cmd.env("PATH", "/nonexistent");
        cmd
    }

    /// 실제 셸에서 TASTY_SURFACE_ID가 없으면 호출 없이 성공하는지 확인한다.
    #[cfg(unix)]
    #[test]
    fn guard_exits_silently_without_surface_id() {
        // `tasty` 가 PATH 에 없어도(=실행되면 반드시 실패) 가드가 막아 exit 0.
        let out = hook_sh()
            .env_remove("TASTY_SURFACE_ID")
            .output()
            .expect("/bin/sh");
        assert!(out.status.success(), "가드 통과 시 exit 0 이어야 한다");
        assert!(out.stdout.is_empty(), "stdout 무소음");
        assert!(
            out.stderr.is_empty(),
            "stderr 무소음: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// 대상 id가 있으면 명령을 시도하고 실패해도 최종 종료 코드는 0이어야 한다.
    #[cfg(unix)]
    #[test]
    fn guard_runs_command_when_surface_id_present() {
        let out = hook_sh()
            .env("TASTY_SURFACE_ID", "999")
            .output()
            .expect("/bin/sh");
        assert!(out.status.success(), "hook 실패는 턴을 막지 않는다(exit 0)");
        assert!(
            !out.stderr.is_empty(),
            "블록에 진입해 명령을 시도했어야 한다"
        );
    }

    /// SessionStart hook 도 다른 hook 과 동일한 단순 명령으로 설치되어야 한다.
    #[test]
    fn session_start_hook_uses_simple_command() {
        let mut root = json!({});
        install_hooks_in_value(&mut root, &test_translator()).expect("install");
        let arr = root["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        let cmd = arr[0]["hooks"][0]["command"].as_str().unwrap();
        assert!(
            !cmd.contains("${CLAUDE_SESSION_ID}"),
            "SessionStart hook must not contain shell-expansion placeholder anymore (session_id arrives via stdin JSON), got: {}",
            cmd
        );
        assert!(
            !cmd.contains("--session"),
            "SessionStart hook must not pass --session via CLI (session_id is read from stdin), got: {}",
            cmd
        );
        assert!(cmd.contains("tasty claude hook session-start"));
    }

    /// background-start 명령은 백그라운드 호출 payload 만 CLI 에 넘기고, 넘길 때 stdin 을 그대로 전달한다.
    /// 포그라운드 호출과 Tasty 밖 셸에서는 CLI 를 실행하지 않는다. payload 는 Claude Code 2.1.291 실측이다.
    #[cfg(unix)]
    #[test]
    fn the_background_start_command_runs_the_cli_only_for_background_calls() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls.log");
        let fake = dir.path().join("tasty");
        tasty_test_support::write_executable(
            &fake,
            format!(
                "#!/bin/sh\n{{ echo \"$*\"; cat; echo; }} >> '{}'\n",
                log.display()
            ),
        )
        .unwrap();
        let path = format!(
            "{}:{}",
            dir.path().display(),
            std::env::var("PATH").unwrap()
        );
        let run = |payload: &str, surface: Option<&str>| {
            use std::io::Write;
            let mut cmd = isolated_hook_shell(
                "sh",
                tasty_hook_command(crate::hook::BACKGROUND_START_EVENT),
            );
            cmd.env("PATH", &path).stdin(std::process::Stdio::piped());
            match surface {
                Some(s) => cmd.env("TASTY_SURFACE_ID", s),
                None => cmd.env_remove("TASTY_SURFACE_ID"),
            };
            let mut child = cmd.spawn().unwrap();
            // Tasty 밖 셸에서는 명령이 stdin 을 읽지 않고 끝나므로 쓰기가 BrokenPipe 로 끝날 수 있다.
            let written = child.stdin.take().unwrap().write_all(payload.as_bytes());
            if let Err(e) = written {
                assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe, "{e}");
            }
            assert!(child.wait().unwrap().success());
            std::fs::read_to_string(&log).unwrap_or_default()
        };
        let fg_bash = r#"{"tool_name":"Bash","tool_input":{"command":"echo fg"},"tool_response":{"stdout":"fg","stderr":"","interrupted":false,"isImage":false,"noOutputExpected":false}}"#;
        let fg_agent = r#"{"tool_name":"Agent","tool_input":{"run_in_background":false},"tool_response":{"status":"completed","agentId":"a242555e6059db038","content":[{"type":"text","text":"say \"isAsync\":true"}]}}"#;
        let bg_bash = r#"{"tool_name":"Bash","tool_input":{"command":"sleep 2","run_in_background":true},"tool_response":{"stdout":"","backgroundTaskId":"bd0w3381s"}}"#;
        let bg_agent = r#"{"tool_name":"Agent","tool_input":{"run_in_background":true},"tool_response":{"isAsync":true,"status":"async_launched","agentId":"a22d7fc9077e1353c"}}"#;
        // Claude Code 2.1.319 실측 모양. 다른 도구의 값에 같은 글자가 있어도 JSON 이스케이프 때문에 맞지 않는다.
        let monitor = r#"{"hook_event_name":"PostToolUse","tool_name":"Monitor","tool_input":{"description":"quiet","timeout_ms":1500000,"command":"sleep 1500"},"tool_response":{"taskId":"bym7ibssy","timeoutMs":1500000,"persistent":false}}"#;
        let fg_bash_quoting = r#"{"tool_name":"Bash","tool_input":{"command":"echo \"tool_name\":\"Monitor\""},"tool_response":{"stdout":"\"tool_name\":\"Monitor\""}}"#;
        assert_eq!(run(fg_bash, Some("7")), "");
        assert_eq!(run(fg_agent, Some("7")), "");
        assert_eq!(run(fg_bash_quoting, Some("7")), "");
        assert_eq!(run(monitor, None), "");
        assert_eq!(run(bg_bash, None), "");
        let after_bash = run(bg_bash, Some("7"));
        assert_eq!(
            after_bash,
            format!("claude hook background-start --run r:\n{bg_bash}\n")
        );
        let after_agent = run(bg_agent, Some("7"));
        assert_eq!(
            after_agent,
            format!("{after_bash}claude hook background-start --run r:\n{bg_agent}\n")
        );
        assert_eq!(
            run(monitor, Some("7")),
            format!("{after_agent}claude hook background-start --run r:\n{monitor}\n")
        );
    }

    /// 루트 해석: 절대 경로면 그 아래 settings.json, 빈 값·상대 경로·홈 없음은 설치하지 않는 오류다.
    #[test]
    fn the_settings_path_follows_the_shared_root() {
        use crate::account_run::spec::{RootView, Unsupported};
        let tr = test_translator();
        let root = std::env::temp_dir().join("shared-root");
        assert_eq!(
            settings_path_of(RootView::Path(root.clone()), &tr).unwrap(),
            root.join("settings.json")
        );
        for unsupported in [
            Unsupported::Empty,
            Unsupported::Relative("rel".into()),
            Unsupported::NoHome,
        ] {
            assert!(settings_path_of(RootView::Unsupported(unsupported), &tr).is_err());
        }
    }

    /// 계정 홈의 settings.json이 공유 파일 링크여도 설치는 공유 루트 파일에 한 번만 들어가고, 알림 모듈 경로는
    /// 공유 루트 기준이며 계정 홈 경로를 기록하지 않는다. 계정 추가·삭제는 공유 settings.json을 바꾸지 않는다.
    #[cfg(unix)]
    #[test]
    fn install_goes_to_the_shared_root_and_accounts_leave_it_alone() {
        use crate::account_run::{resolve, spec};
        use tasty_plugin_agent_common::accounts::{AddEnd, LoginOutcome};
        let tr = test_translator();
        let root = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let settings = claude_settings_path(root.path());
        std::fs::write(&settings, r#"{"theme":"dark"}"#).unwrap();
        let store = resolve::store(data.path());
        let add = |name: &str| {
            let job = store.begin_add(name).unwrap();
            std::fs::write(job.home().join(spec::CREDENTIALS), name).unwrap();
            match store.finish_add(
                job,
                LoginOutcome::Success,
                root.path(),
                &spec::share_spec(),
                &mut |_, _| Ok(()),
                &mut |_| Ok(()),
            ) {
                AddEnd::Done(done) => done.id,
                other => panic!("{other:?}"),
            }
        };
        let a = add("A");
        store
            .ensure_shared_home(&a, root.path(), &spec::share_spec())
            .unwrap();
        let home = store.home_path(&a);
        assert!(
            std::fs::symlink_metadata(home.join("settings.json"))
                .unwrap()
                .file_type()
                .is_symlink()
        );

        install_into_file(&settings, None, &tr).unwrap();
        install_into_file(&settings, None, &tr).unwrap();
        let text = std::fs::read_to_string(&settings).unwrap();
        assert_eq!(
            text.matches(&tasty_hook_marker("stop ")).count(),
            1,
            "{text}"
        );
        assert!(!text.contains(home.to_str().unwrap()), "{text}");
        assert_eq!(
            std::fs::read_to_string(home.join("settings.json")).unwrap(),
            text
        );
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["theme"], "dark", "사용자 설정을 남긴다");

        let before = std::fs::read(&settings).unwrap();
        let b = add("B");
        store
            .ensure_shared_home(&b, root.path(), &spec::share_spec())
            .unwrap();
        store.delete(&b, &mut |_| Ok(())).unwrap();
        assert_eq!(std::fs::read(&settings).unwrap(), before);
    }

    /// 설치하는 훅 명령은 모두 실행 표지를 담고, sh에서 변수 있음·없음이 각각 `r:<실행 ID>`·`r:`로 펼쳐진다.
    #[cfg(unix)]
    #[test]
    fn every_hook_command_passes_the_run_marker() {
        for (_, token, _) in MANAGED_HOOKS {
            assert!(
                tasty_hook_command(token).contains(crate::account_run::entry::RUN_HOOK_ARG),
                "{token}"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("argv.log");
        let fake = dir.path().join("tasty");
        tasty_test_support::write_executable(
            &fake,
            format!(
                "#!/bin/sh\nprintf '%s|' \"$@\" >> '{}'\necho >> '{}'\n",
                log.display(),
                log.display()
            ),
        )
        .unwrap();
        let path = format!(
            "{}:{}",
            dir.path().display(),
            std::env::var("PATH").unwrap()
        );
        for run_id in [Some("0123abcd"), None] {
            let mut cmd = isolated_hook_shell("sh", tasty_hook_command("stop"));
            cmd.env("PATH", &path).env("TASTY_SURFACE_ID", "7");
            match run_id {
                Some(id) => cmd.env("TASTY_CLAUDE_RUN_ID", id),
                None => cmd.env_remove("TASTY_CLAUDE_RUN_ID"),
            };
            assert!(cmd.status().unwrap().success());
        }
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "claude|hook|stop|--run|r:0123abcd|\nclaude|hook|stop|--run|r:|\n"
        );
    }

    /// SessionStart 훅 판정. 사용자 설정을 먼저, 붙일 profile 을 다음에 본다.
    #[test]
    fn session_start_hook_state_reads_user_settings_then_the_profile() {
        use crate::first_prompt::HookState;
        let tr = test_translator();
        let dir = tempfile::tempdir().unwrap();
        let installed = {
            let mut v = serde_json::json!({});
            install_hooks_in_value(&mut v, &tr).unwrap();
            v.to_string()
        };
        let write = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, body).unwrap();
            path
        };
        let user_ok = write("user-ok.json", &installed);
        let user_empty = write("user-empty.json", r#"{"hooks":{}}"#);
        let user_bad = write("user-bad.json", "{not json");
        let user_missing = dir.path().join("user-missing.json");
        let profile_ok = write("profile-ok.json", &installed);
        let profile_empty = write("profile-empty.json", "{}");
        let profile_bad = write("profile-bad.json", "[1,");
        let profile_missing = dir.path().join("profile-missing.json");
        let state = |user: &std::path::Path, profile: Option<&std::path::Path>| {
            test_settings::set(Some(user.to_path_buf()));
            let profile = profile.map(|p| p.to_string_lossy().into_owned());
            let got = session_start_hook_state(profile.as_deref(), &tr);
            test_settings::set(None);
            got
        };
        let problems = |s: HookState| match s {
            HookState::Missing { problems } => problems,
            HookState::Installed => panic!("expected missing"),
        };

        // 1: 사용자 설정에 적용 항목이 있으면 profile 은 무관하다.
        for profile in [
            None,
            Some(profile_empty.as_path()),
            Some(profile_bad.as_path()),
            Some(profile_missing.as_path()),
        ] {
            assert_eq!(state(&user_ok, profile), HookState::Installed);
        }
        // 2: 사용자 설정에 없거나 못 읽어도 profile 에 있으면 설치됨이다.
        for user in [&user_empty, &user_missing, &user_bad] {
            assert_eq!(state(user, Some(&profile_ok)), HookState::Installed);
        }
        // 3: 둘 다 없으면 미설치이고 덧붙일 사유가 없다.
        for user in [&user_empty, &user_missing] {
            for profile in [
                None,
                Some(profile_empty.as_path()),
                Some(profile_missing.as_path()),
            ] {
                assert_eq!(problems(state(user, profile)), Vec::<String>::new());
            }
        }
        // 4: 사용자 설정 읽기 오류는 사유로 남는다. 설치됨으로 보지 않는다.
        let p = problems(state(&user_bad, None));
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(p[0].starts_with(&user_bad.display().to_string()), "{p:?}");
        // 5: 직접 지정한 profile 파일의 해석 오류도 사유로 남는다.
        let p = problems(state(&user_empty, Some(&profile_bad)));
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(
            p[0].starts_with(&profile_bad.display().to_string()),
            "{p:?}"
        );
        let p = problems(state(&user_bad, Some(&profile_bad)));
        assert_eq!(p.len(), 2, "{p:?}");
    }

    /// 다른 matcher 에만 있는 항목, 명령 훅이 아닌 항목은 설치로 보지 않는다.
    #[test]
    fn startup_hook_needs_an_empty_matcher_and_a_command_hook() {
        let marker = tasty_hook_marker("session-start");
        let entry = |matcher: Option<&str>, kind: &str| {
            let mut e = serde_json::json!({
                "hooks": [{ "type": kind, "command": format!("x {marker} y") }]
            });
            if let Some(m) = matcher {
                e["matcher"] = serde_json::json!(m);
            }
            serde_json::json!({ "hooks": { "SessionStart": [e] } })
        };
        assert!(startup_hook_in_value(&entry(None, "command")));
        assert!(startup_hook_in_value(&entry(Some(""), "command")));
        assert!(!startup_hook_in_value(&entry(Some("resume"), "command")));
        assert!(!startup_hook_in_value(&entry(
            Some("startup|resume"),
            "command"
        )));
        assert!(!startup_hook_in_value(&entry(None, "prompt")));
        assert!(!startup_hook_in_value(&serde_json::json!({
            "hooks": { "SessionStart": [{ "hooks": [{ "type": "command", "command": "other" }] }] }
        })));
        assert!(!startup_hook_in_value(&serde_json::json!({
            "hooks": { "Stop": [{ "hooks": [{ "type": "command", "command": marker }] }] }
        })));
    }
}
