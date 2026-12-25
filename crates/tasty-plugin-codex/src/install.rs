//! Scoped hook configuration installation; never guesses a remote daemon configuration.
use serde_json::{Value, json};
use tasty_plugin_sdk::{IpcMethodError, i18n::Translator};

static INSTALL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

const FULL_ACCESS: [(&str, &str); 2] = [
    ("sandbox_mode", "danger-full-access"),
    ("approval_policy", "never"),
];

fn skips_permissions(config: &toml::Value) -> bool {
    FULL_ACCESS
        .iter()
        .all(|&(key, value)| config.get(key).and_then(toml::Value::as_str) == Some(value))
}

fn apply_skip(config: &mut toml::Value, choice: Option<bool>) {
    let enabled = skips_permissions(config);
    let Some(table) = config.as_table_mut() else {
        return;
    };
    for (key, value) in FULL_ACCESS {
        match choice {
            Some(true) => {
                table.insert(key.into(), toml::Value::String(value.into()));
            }
            Some(false) if enabled => {
                table.remove(key);
            }
            _ => {}
        }
    }
}

pub(crate) fn install_question(params: &Value, tr: &Translator) -> Option<(String, String)> {
    if params.get("skip_permissions").is_some() {
        return None;
    }
    let channel = params.get("_tasty_cli_prompt")?.as_str()?;
    let path = selected_path(params, tr).ok()?;
    let config = read_config(&path, tr).ok()?;
    (!skips_permissions(&config)).then(|| {
        (
            channel.to_owned(),
            tr.t_fmt("setup.question", &path.display().to_string()),
        )
    })
}

pub(crate) fn ask_then_install(
    host: tasty_plugin_sdk::HostHandle,
    channel: String,
    question: String,
    mut params: Value,
    tr: std::sync::Arc<Translator>,
    reply: tasty_plugin_sdk::deferred::DeferredReply,
) {
    use tasty_plugin_agent_common::host_call::HostCall;
    let worker = std::thread::Builder::new().name("codex-install-ask".into());
    let spawned = worker.spawn(move || {
        let answer = host.call_within(
            "cli_prompt.ask",
            json!({
                "channel": channel,
                "kind": "confirm",
                "message": question,
                "default": false,
                "timeout_ms": 30_000,
            }),
            std::time::Duration::from_secs(45),
        );
        if answer.is_ok_and(|v| v["answered"] == true && v["value"] == true) {
            params["skip_permissions"] = json!("on");
        }
        if !reply.send(handle_install(&params, &tr)) {
            tracing::warn!("Codex install reply did not reach the host");
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("Could not start Codex install question thread: {e}");
    }
}

pub(crate) fn handle_install(params: &Value, tr: &Translator) -> Result<Value, IpcMethodError> {
    let _guard = INSTALL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let requested = shell_option(params)?;
    let skip = on_off_option(params, "skip_permissions")?;
    let path = selected_path(params, tr)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            IpcMethodError::new(tr.t_replace(
                "codex.install.mkdir_failed",
                "{detail}",
                &e.to_string(),
            ))
        })?;
    }
    let existing = read_config(&path, tr)?;
    let mut merged = merge_install(existing.clone());
    apply_skip(&mut merged, skip);
    if !hooks_installed_in(&merged) {
        return Err(IpcMethodError::new(tr.t("setup.invalid_hooks")));
    }
    if existing != merged {
        write_toml(&path, &merged, tr)?;
    }
    let shell = apply_shell_option(requested)
        .map_err(|e| IpcMethodError::new(tr.t_fmt("setup.partial", &e.to_string())))?;
    let trusted = codex_hooks_all_trusted_in(&merged, &path.to_string_lossy());
    let mut resp = json!({
        "installed": true,
        "skip_permissions": skips_permissions(&merged),
        "shell_integration":shell,
        "shell_scope":"tasty_home",
        "shell_activation":"not_verified",
        "path": path.to_string_lossy(),
        "trust_status": if trusted { "trusted" } else { "needs_review" },
    });
    if !trusted {
        resp["note"] = Value::String(
            "Review newly added or changed hooks in Codex using /hooks. Tasty does not bypass \
hook review; untrusted hooks do not run, so Tasty sessions cannot report their state or \
return results. This metadata is not runtime trust verification; installation does not \
approve hooks or prove that a remote daemon loaded this configuration."
                .into(),
        );
    }
    Ok(resp)
}

pub(crate) fn handle_uninstall(params: &Value, tr: &Translator) -> Result<Value, IpcMethodError> {
    let _guard = INSTALL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = selected_path(params, tr)?;
    if let Some(dir) = shell_integration_dir() {
        remove_shell_integration_in(&dir)
            .map_err(|error| IpcMethodError::new(format!("Codex terminal integration: {error}")))?;
    }
    if !path.exists() {
        return Ok(json!({ "uninstalled": true, "path": path.to_string_lossy(), "noop": true }));
    }
    let existing = read_config(&path, tr)?;
    let cleaned = remove_install(existing);
    write_toml(&path, &cleaned, tr)?;
    Ok(json!({ "uninstalled": true, "path": path.to_string_lossy() }))
}

use std::path::{Path, PathBuf};

pub(crate) const HOOK_MARKER: &str = "tasty codex hook";

/// 설정 테이블의 CamelCase, Tasty 명령의 kebab-case, 신뢰 기록의 snake_case 이름.
/// 승인 요청을 도구 이름으로 제한하지 않도록 matcher를 지정하지 않는다.
pub(crate) const HOOK_EVENTS: &[(&str, &str, &str)] = &[
    ("Stop", "stop", "stop"),
    ("UserPromptSubmit", "prompt-submit", "user_prompt_submit"),
    ("SessionStart", "session-start", "session_start"),
    ("SessionEnd", "session-end", "session_end"),
    (
        "PermissionRequest",
        "permission-request",
        "permission_request",
    ),
    ("PostToolUse", "post-tool-use", "post_tool_use"),
    ("Interrupt", "interrupt", "interrupt"),
];

/// CODEX_HOME, HOME, USERPROFILE 순으로 설정 경로를 선택한다.
pub(crate) fn config_toml_path_opt() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("CODEX_HOME").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(home).join("config.toml"));
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    Some(PathBuf::from(home).join(".codex").join("config.toml"))
}

pub(crate) fn codex_config_toml_path(tr: &Translator) -> Result<PathBuf, IpcMethodError> {
    config_toml_path_opt().ok_or_else(|| IpcMethodError::new(tr.t("codex.install.no_home")))
}

fn read_config(path: &Path, tr: &Translator) -> Result<toml::Value, IpcMethodError> {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).map_err(|error| {
            IpcMethodError::new(tr.t_replace(
                "codex.install.read_failed",
                "{detail}",
                &error.to_string(),
            ))
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(toml::Value::Table(toml::map::Map::new()))
        }
        Err(error) => Err(IpcMethodError::new(tr.t_replace(
            "codex.install.read_failed",
            "{detail}",
            &error.to_string(),
        ))),
    }
}
pub(crate) fn selected_path(params: &Value, tr: &Translator) -> Result<PathBuf, IpcMethodError> {
    let file = params.get("config_file").filter(|v| !v.is_null());
    let home = params.get("codex_home").filter(|v| !v.is_null());
    if file.is_some() && home.is_some() {
        return Err(IpcMethodError::invalid_params(
            tr.t("codex.install.path_conflict"),
        ));
    }
    let invalid = || IpcMethodError::invalid_params(tr.t("codex.install.home_absolute"));
    if let Some(raw) = file.or(home) {
        let path = raw
            .as_str()
            .map(Path::new)
            .filter(|p| p.is_absolute())
            .ok_or_else(invalid)?;
        return Ok(if file.is_some() {
            path.to_path_buf()
        } else {
            path.join("config.toml")
        });
    }
    let path = codex_config_toml_path(tr)?;
    if !path.is_absolute() {
        return Err(invalid());
    }
    Ok(path)
}

pub(crate) fn write_toml(
    path: &Path,
    value: &toml::Value,
    tr: &Translator,
) -> Result<(), IpcMethodError> {
    let text = toml::to_string_pretty(value).map_err(|e| {
        IpcMethodError::new(tr.t_replace("codex.install.encode_failed", "{detail}", &e.to_string()))
    })?;
    std::fs::write(path, text).map_err(|e| {
        IpcMethodError::new(tr.t_replace("codex.install.write_failed", "{detail}", &e.to_string()))
    })
}

pub(crate) fn hook_command(event_kebab: &str) -> String {
    // Tasty 세션 helper가 띄운 서버의 훅만 보고한다. 세대 값이 없으면 사용자가 직접 실행한
    // codex나 공유 daemon이므로 실행하지 않는다. 대상 인스턴스는 터미널이 알려 준
    // TASTY_PARENT_HOME으로 정한다. CLI 내부 응답은 버리고 Codex에는 {}를 보낸다.
    // stderr는 전달 오류를 확인할 수 있도록 유지한다. Windows 훅에는 PowerShell 문법을 쓴다.
    #[cfg(windows)]
    {
        format!(
            "if ($env:TASTY_CODEX_GEN -and $env:TASTY_SURFACE_ID) {{ $env:TASTY_HOME = $env:TASTY_PARENT_HOME; $input | tasty codex hook {event_kebab} --surface $env:TASTY_SURFACE_ID --gen $env:TASTY_CODEX_GEN > $null; '{{}}' }}"
        )
    }
    // Tasty CLI가 실패를 기록한 뒤에도 Codex 턴을 막지 않도록 성공으로 반환한다.
    #[cfg(not(windows))]
    {
        format!(
            "if [ -n \"$TASTY_CODEX_GEN\" ] && [ -n \"$TASTY_SURFACE_ID\" ]; then TASTY_HOME=\"$TASTY_PARENT_HOME\" tasty codex hook {event_kebab} --surface \"$TASTY_SURFACE_ID\" --gen \"$TASTY_CODEX_GEN\" > /dev/null || true; printf '{{}}\\n'; fi"
        )
    }
}

pub(crate) fn new_matcher_group(event_kebab: &str) -> toml::Value {
    let mut handler = toml::map::Map::new();
    handler.insert("type".into(), toml::Value::String("command".into()));
    handler.insert(
        "command".into(),
        toml::Value::String(hook_command(event_kebab)),
    );
    let mut group = toml::map::Map::new();
    group.insert(
        "hooks".into(),
        toml::Value::Array(vec![toml::Value::Table(handler)]),
    );
    toml::Value::Table(group)
}

/// Tasty 표식이 있는 훅 그룹인가.
pub(crate) fn matcher_group_has_marker(item: &toml::Value, marker: &str) -> bool {
    let Some(group) = item.as_table() else {
        return false;
    };
    let Some(hooks) = group.get("hooks").and_then(|v| v.as_array()) else {
        return false;
    };
    hooks.iter().any(|h| {
        h.as_table()
            .and_then(|t| t.get("command"))
            .and_then(|c| c.as_str())
            .map(|s| s.contains(marker))
            .unwrap_or(false)
    })
}

/// Remove only our handlers, retaining a mixed group's matcher and user metadata.
fn remove_managed_handlers(groups: &mut Vec<toml::Value>) {
    groups.retain_mut(|group| {
        let Some(handlers) = group.get_mut("hooks").and_then(toml::Value::as_array_mut) else {
            return true;
        };
        let before = handlers.len();
        handlers.retain(|handler| {
            !handler
                .get("command")
                .and_then(toml::Value::as_str)
                .is_some_and(|command| command.contains(HOOK_MARKER))
        });
        handlers.len() == before || !handlers.is_empty()
    });
}

/// Tasty 훅을 교체하고 사용자 훅과 다른 설정은 보존한다.
pub(crate) fn merge_install(mut value: toml::Value) -> toml::Value {
    let Some(table) = value.as_table_mut() else {
        return value;
    };
    let hooks_table = table
        .entry("hooks".to_string())
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
    let Some(hooks) = hooks_table.as_table_mut() else {
        return value;
    };
    for (event_key, kebab, _trust_snake) in HOOK_EVENTS {
        let event_array = hooks
            .entry((*event_key).to_string())
            .or_insert_with(|| toml::Value::Array(Vec::new()));
        let Some(arr) = event_array.as_array_mut() else {
            continue;
        };
        // 기존 Tasty 훅을 제거한 뒤 새 항목을 넣는다.
        remove_managed_handlers(arr);
        arr.push(new_matcher_group(kebab));
    }
    value
}

/// 설치하는 모든 이벤트에 Tasty 훅 그룹이 있는가. 신뢰 여부는 보지 않는다.
pub(crate) fn hooks_installed_in(value: &toml::Value) -> bool {
    let Some(hooks) = value.get("hooks").and_then(toml::Value::as_table) else {
        return false;
    };
    HOOK_EVENTS.iter().all(|(event_key, _, _)| {
        hooks
            .get(*event_key)
            .and_then(toml::Value::as_array)
            .is_some_and(|groups| {
                groups
                    .iter()
                    .any(|group| matcher_group_has_marker(group, HOOK_MARKER))
            })
    })
}

/// 설치한 이벤트의 신뢰 기록에 비어 있지 않은 sha256: 해시가 있는지 확인한다.
/// 현재 명령과 해시를 비교하지 않으므로 실제 실행 중인 Codex의 신뢰 여부는 보장하지 않는다.
pub(crate) fn codex_hooks_all_trusted_in(value: &toml::Value, source_path: &str) -> bool {
    let Some(state_table) = value
        .get("hooks")
        .and_then(|v| v.get("state"))
        .and_then(|v| v.as_table())
    else {
        return false;
    };
    for (_, _, trust_snake) in HOOK_EVENTS {
        let key = format!("{source_path}:{trust_snake}:0:0");
        let trusted = state_table
            .get(&key)
            .and_then(|v| v.as_table())
            .and_then(|t| t.get("trusted_hash"))
            .and_then(|h| h.as_str())
            .map(|s| s.starts_with("sha256:") && s.len() > "sha256:".len())
            .unwrap_or(false);
        if !trusted {
            return false;
        }
    }
    true
}

pub(crate) fn remove_install(mut value: toml::Value) -> toml::Value {
    let Some(table) = value.as_table_mut() else {
        return value;
    };
    let Some(hooks_table) = table.get_mut("hooks").and_then(|v| v.as_table_mut()) else {
        return value;
    };
    // Tasty 핸들러만 제거한다. 사용자 핸들러와 그룹 메타데이터는 남긴다.
    let event_keys: Vec<String> = hooks_table.keys().cloned().collect();
    for key in event_keys {
        if let Some(arr) = hooks_table.get_mut(&key).and_then(|v| v.as_array_mut()) {
            remove_managed_handlers(arr);
        }
    }
    // 빈 array 가 된 event 키 정리.
    hooks_table.retain(|_, v| !v.as_array().map(|a| a.is_empty()).unwrap_or(false));
    // [hooks] 가 텅 비면 제거.
    if hooks_table.is_empty() {
        table.remove("hooks");
    }
    value
}

/// Tasty 셸 통합 디렉터리. 본체 bash·zsh 프롬프트가 이 디렉터리의 `*.sh`를 모두 읽는다.
fn shell_integration_dir() -> Option<PathBuf> {
    tasty_utils::path::tasty_home().map(|home| home.join("shell-integrations"))
}

/// 다른 플러그인의 스크립트와 겹치지 않도록 플러그인 ID를 파일 이름으로 쓴다.
const SHELL_INTEGRATION_FILE: &str = "com.tasty.codex.sh";

/// 플러그인 ID 규칙 이전의 이름. 남아 있으면 같은 스크립트가 두 번 읽히므로 설치·제거 때 지운다.
const LEGACY_SHELL_INTEGRATION_FILE: &str = "codex.sh";

fn shell_option(params: &Value) -> Result<Option<bool>, IpcMethodError> {
    on_off_option(params, "shell_integration")
}

fn on_off_option(params: &Value, key: &str) -> Result<Option<bool>, IpcMethodError> {
    match params.get(key) {
        None => Ok(None),
        Some(value) => match value.as_str() {
            Some("on") => Ok(Some(true)),
            Some("off") => Ok(Some(false)),
            _ => Err(IpcMethodError::invalid_params(&format!(
                "{key} must be on or off"
            ))),
        },
    }
}

const SCRIPT_HEADER: &str = "# Generated by tasty codex install.";

/// Only files generated by Tasty may be replaced or removed. Never follow a
/// user-supplied symlink into a different shell configuration.
fn managed(path: &Path) -> std::io::Result<bool> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    Ok(meta.is_file() && std::fs::read(path)?.starts_with(SCRIPT_HEADER.as_bytes()))
}

fn apply_shell_option(requested: Option<bool>) -> std::io::Result<bool> {
    let dir =
        shell_integration_dir().ok_or_else(|| std::io::Error::other("Tasty home unavailable"))?;
    match requested {
        Some(true) => {
            install_shell_integration_in(&dir, &crate::session::command::helper_program()?)?
        }
        Some(false) => remove_shell_integration_in(&dir)?,
        None => {}
    }
    Ok(managed(&dir.join(SHELL_INTEGRATION_FILE))?
        || managed(&dir.join(LEGACY_SHELL_INTEGRATION_FILE))?)
}

fn install_shell_integration_in(dir: &Path, program: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(SHELL_INTEGRATION_FILE);
    if path.try_exists()? && !managed(&path)? {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "unmanaged Codex shell integration",
        ));
    }
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut temp, shell_script(&path, program).as_bytes())?;
    temp.persist(&path).map_err(|e| e.error)?;
    remove_if_present(&dir.join(LEGACY_SHELL_INTEGRATION_FILE))
}

/// 셸 통합 스크립트. 대화형 실행은 `--tasty-shell` 표지와 함께 helper로 감싼다. helper는 이 표지가
/// 있으면 기본 계정으로 세션을 연다.
fn shell_script(path: &Path, program: &str) -> String {
    format!(
        r#"# Generated by tasty codex install. Only sourced in Tasty terminals.
if ! typeset -f codex > /dev/null && ! alias codex >/dev/null 2>&1; then
function codex {{
    if [ -t 0 ] && [ -z "${{CODEX_THREAD_ID:-}}" ] && [ -n "${{TASTY_SURFACE_ID:-}}" ] && [ -f {marker} ] && [ -x {program} ]; then
        {program} terminal --tasty-shell "$@"
    else
        command codex "$@"
    fi
}}
fi
"#,
        program = crate::session::command::sh_quote(program),
        marker = crate::session::command::sh_quote(&path.to_string_lossy())
    )
}

/// 플러그인 시작 때: 사용자가 설치한 스크립트가 있고 지금 판이 만들 내용과 다르면 다시 쓴다.
/// 스크립트가 없으면 만들지 않는다(설치는 사용자 몫).
pub(crate) fn refresh_shell_integration() {
    let (Some(dir), Ok(program)) = (
        shell_integration_dir(),
        crate::session::command::helper_program(),
    ) else {
        return;
    };
    if let Err(e) = refresh_shell_integration_in(&dir, &program) {
        tracing::warn!(
            "codex shell integration {}: refresh failed: {e}",
            dir.join(SHELL_INTEGRATION_FILE).display()
        );
    }
}

fn refresh_shell_integration_in(dir: &Path, program: &str) -> std::io::Result<bool> {
    let path = dir.join(SHELL_INTEGRATION_FILE);
    if !managed(&path)? {
        return Ok(false);
    }
    let current = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if current == shell_script(&path, program) {
        return Ok(false);
    }
    install_shell_integration_in(dir, program)?;
    Ok(true)
}

fn remove_shell_integration_in(dir: &Path) -> std::io::Result<()> {
    remove_if_present(&dir.join(SHELL_INTEGRATION_FILE))?;
    remove_if_present(&dir.join(LEGACY_SHELL_INTEGRATION_FILE))
}

fn remove_if_present(path: &Path) -> std::io::Result<()> {
    if !managed(path)? {
        return Ok(());
    }
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod path_tests {
    use super::*;
    #[test]
    fn malformed_explicit_context_never_falls_back_to_default_config() {
        let tr = Translator::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("lang"), "en");
        for params in [
            json!({"codex_home":42}),
            json!({"config_file":false}),
            json!({"codex_home":"relative"}),
        ] {
            assert!(selected_path(&params, &tr).is_err());
        }
        // 이유: 경로 문자열만 비교하며 이 위치에 파일이나 디렉터리를 만들지 않는다.
        let dir = std::env::temp_dir();
        assert_eq!(
            selected_path(&json!({"codex_home":dir,"config_file":null}), &tr).unwrap(),
            dir.join("config.toml")
        );
    }

    #[test]
    fn shell_integration_uses_the_plugin_id_name_and_retires_the_legacy_file() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("shell-integrations");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(LEGACY_SHELL_INTEGRATION_FILE), SCRIPT_HEADER).unwrap();
        std::fs::write(dir.join("other.sh"), "other").unwrap();

        install_shell_integration_in(&dir, "/bin/helper").unwrap();
        let script = std::fs::read_to_string(dir.join(SHELL_INTEGRATION_FILE)).unwrap();
        assert!(
            script.contains("if ! typeset -f codex"),
            "user function guard: {script}"
        );
        assert!(script.contains(&format!(
            "[ -f '{}' ]",
            dir.join(SHELL_INTEGRATION_FILE).display()
        )));
        assert!(
            !dir.join(LEGACY_SHELL_INTEGRATION_FILE).exists(),
            "no double sourcing"
        );
        // HERDR_ENV는 helper가 TUI에만 준다. 셸 통합은 사용자 셸에 export하지 않는다.
        assert!(
            !script.contains("HERDR_ENV"),
            "no shell-wide export: {script}"
        );

        // 재설치는 같은 파일 하나를 같은 내용으로 덮어쓴다.
        install_shell_integration_in(&dir, "/bin/helper").unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join(SHELL_INTEGRATION_FILE)).unwrap(),
            script
        );
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, [SHELL_INTEGRATION_FILE, "other.sh"]);

        std::fs::write(dir.join(LEGACY_SHELL_INTEGRATION_FILE), SCRIPT_HEADER).unwrap();
        remove_shell_integration_in(&dir).unwrap();
        assert!(!dir.join(SHELL_INTEGRATION_FILE).exists());
        assert!(!dir.join(LEGACY_SHELL_INTEGRATION_FILE).exists());
        assert!(dir.join("other.sh").exists(), "other plugins' scripts stay");
        remove_shell_integration_in(&dir).unwrap();
    }

    /// 셸 함수는 대화형 실행을 `--tasty-shell` 표지와 함께 helper로 부른다.
    #[test]
    fn the_shell_function_marks_its_runs() {
        let home = tempfile::tempdir().unwrap();
        install_shell_integration_in(home.path(), "/bin/helper").unwrap();
        let script = std::fs::read_to_string(home.path().join(SHELL_INTEGRATION_FILE)).unwrap();
        assert!(
            script.contains("'/bin/helper' terminal --tasty-shell \"$@\""),
            "{script}"
        );
        assert!(script.contains("command codex \"$@\""), "{script}");
    }

    /// 시작 갱신: 옛 스크립트는 새 내용으로 바뀌고, 없는 스크립트는 만들지 않는다.
    #[test]
    fn a_start_refreshes_only_an_installed_script() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("shell-integrations");
        assert!(!refresh_shell_integration_in(&dir, "/bin/helper").unwrap());
        assert!(!dir.exists());
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(SHELL_INTEGRATION_FILE);
        std::fs::write(
            &path,
            "# Generated by tasty codex install.\n'/bin/helper' terminal \"$@\"\n",
        )
        .unwrap();
        assert!(refresh_shell_integration_in(&dir, "/bin/helper").unwrap());
        let script = std::fs::read_to_string(&path).unwrap();
        assert_eq!(script, shell_script(&path, "/bin/helper"));
        assert!(!refresh_shell_integration_in(&dir, "/bin/helper").unwrap());
    }
}

#[test]
fn shell_choice_is_explicit_and_invalid_input_is_not_omission() {
    assert_eq!(shell_option(&json!({})).unwrap(), None);
    for (choice, expected) in [("on", true), ("off", false)] {
        assert_eq!(
            shell_option(&json!({"shell_integration":choice})).unwrap(),
            Some(expected)
        );
    }
    for value in [json!(null), json!(""), json!("auto"), json!(false)] {
        assert!(shell_option(&json!({"shell_integration":value})).is_err());
    }
}

#[test]
fn unrelated_scripts_are_not_updated_or_removed() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let current = dir.join(SHELL_INTEGRATION_FILE);
    let legacy = dir.join(LEGACY_SHELL_INTEGRATION_FILE);
    std::fs::write(&current, "my code").unwrap();
    std::fs::write(&legacy, "my old code").unwrap();
    assert!(!refresh_shell_integration_in(dir, "helper").unwrap());
    assert!(install_shell_integration_in(dir, "helper").is_err());
    remove_shell_integration_in(dir).unwrap();
    assert_eq!(std::fs::read_to_string(&current).unwrap(), "my code");
    assert_eq!(std::fs::read_to_string(&legacy).unwrap(), "my old code");
}

pub(crate) fn setup_fields(
    path: &Path,
    tr: &Translator,
) -> Result<Vec<tasty_setup_panel::Field>, String> {
    use tasty_setup_panel::{Field, Value};
    let config = read_config(path, tr).map_err(|e| e.message)?;
    let status = hooks_installed_in(&config).then(|| tr.t("setup.present").to_owned());
    let current = apply_shell_option(None).map_err(|e| e.to_string())?;
    Ok(vec![
        Field {
            key: "config_file",
            label: tr.t("setup.file").into(),
            help: String::new(),
            initial_status: status,
            value: Value::Text(
                path.to_str()
                    .ok_or_else(|| tr.t("codex.install.home_absolute").to_owned())?
                    .to_owned(),
            ),
        },
        Field {
            key: "skip_permissions",
            label: tr.t("setup.skip").into(),
            help: tr.t("setup.skip_help").into(),
            initial_status: None,
            value: Value::Toggle(skips_permissions(&config)),
        },
        Field {
            key: "shell_integration",
            label: tr.t("setup.shell").into(),
            help: tr.t("setup.help").into(),
            initial_status: None,
            value: Value::Toggle(current),
        },
    ])
}

#[test]
fn permission_choice_preserves_partial_and_unrelated_settings() {
    let mut config: toml::Value =
        toml::from_str("approval_policy = 'never'\nmodel = 'custom'").unwrap();
    let original = config.clone();
    for choice in [None, Some(false)] {
        apply_skip(&mut config, choice);
        assert_eq!(config, original);
    }
    apply_skip(&mut config, Some(true));
    assert!(skips_permissions(&config));
    apply_skip(&mut config, None);
    assert!(skips_permissions(&config));
    apply_skip(&mut config, Some(false));
    assert_eq!(
        config,
        toml::from_str::<toml::Value>("model = 'custom'").unwrap()
    );
}

#[test]
fn install_question_respects_target_config_and_explicit_choices() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    let tr = Translator::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("lang"), "en");
    let mut params = json!({"config_file": path});
    assert!(install_question(&params, &tr).is_none());
    params["_tasty_cli_prompt"] = json!("channel");
    assert!(
        install_question(&params, &tr)
            .unwrap()
            .1
            .contains(path.to_str().unwrap())
    );
    params["skip_permissions"] = json!("off");
    assert!(install_question(&params, &tr).is_none());
    params.as_object_mut().unwrap().remove("skip_permissions");
    std::fs::write(
        &path,
        "approval_policy='never'\nsandbox_mode='danger-full-access'",
    )
    .unwrap();
    assert!(install_question(&params, &tr).is_none());
}
