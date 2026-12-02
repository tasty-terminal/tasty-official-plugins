//! pi를 새 터미널에 띄운다: 최상위 실행(launch)과 부모 아래 자식(spawn).
//!
//! 요청마다 세대와 세션 id를 새로 만든다. 세대는 surface meta `pi-gen`과 실행 줄의 `TASTY_PI_GEN`에
//! 같은 값으로 들어가고, 세션 id는 `pi --session-id`와 응답 `session_id`에 들어간다. 입력 검증과
//! 값 생성은 호스트 호출 전에 끝낸다. 처음 메시지가 있으면 세대 다음에 시작 표지 `pi-launch-prompt`를 적는다.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use tasty_plugin_agent_common::children::{join_indices, spawn_census};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_agent_common::params::forward;
use tasty_plugin_agent_common::prompt_file;
use tasty_plugin_sdk::{IpcMethodError, PluginError, i18n::Translator};

use crate::handlers::{host_call, optional_u32, require_target_surface, t_args};
use crate::hook;
use crate::ids;
use crate::line::{self, Token};
use crate::notify;

/// 프롬프트 파일 접두어. claude·codex 접두어와 서로 접두어 관계가 아니어서 정리가 남의 파일을 지우지 않는다.
pub(crate) const PROMPT_FILE_PREFIX: &str = "tasty-pi-prompt-";

/// 세대를 적는 surface meta 키. 이후 hook 처리기가 이 값으로 낡은 실행을 거른다.
pub(crate) const GENERATION_META_KEY: &str = "pi-gen";

/// 실행 줄이 세대를 넣는 환경 변수. pi 확장이 이 값을 읽어 보고에 싣는다.
pub(crate) const GENERATION_ENV: &str = "TASTY_PI_GEN";

/// launch에서 workspace를 생략했을 때의 이름. 매니페스트 기본값으로 두지 않는다.
const DEFAULT_WORKSPACE: &str = "pi";

/// 자식 세션에 주는 권한. 일반 권한 일곱 개와 세 에이전트 namespace 호출 권한이다.
pub(crate) const CHILD_PERMISSIONS: [&str; 10] = [
    "surface.read",
    "surface.write",
    "terminal.write",
    "terminal.read",
    "notification",
    "telemetry",
    "agent",
    "ipc.invoke:pi",
    "ipc.invoke:claude",
    "ipc.invoke:codex",
];

/// 요청마다 새로 정하는 값. 시험은 고정값을 넣어 호스트 인자 전체를 비교한다.
pub(crate) trait Fresh {
    fn generation(&self) -> std::io::Result<String>;
    fn session_id(&self) -> String;
    /// 프롬프트 파일을 둘 폴더. 상대 경로일 수 있다.
    fn prompt_dir(&self) -> PathBuf;
    /// 상대 폴더를 절대 경로로 바꿀 때 기준으로 삼는 이 프로세스의 작업 폴더.
    fn current_dir(&self) -> std::io::Result<PathBuf>;
}

/// 제품 경로의 값: OS 난수 세대, uuid v4 세션 id, 시스템 임시 폴더, 프로세스 작업 폴더.
pub(crate) struct OsFresh;

impl Fresh for OsFresh {
    fn generation(&self) -> std::io::Result<String> {
        ids::new_generation()
    }

    fn session_id(&self) -> String {
        ids::new_session_id()
    }

    fn prompt_dir(&self) -> PathBuf {
        std::env::temp_dir()
    }

    fn current_dir(&self) -> std::io::Result<PathBuf> {
        std::env::current_dir()
    }
}

/// 문자열이거나 없어야 하는 값. 다른 타입은 거절한다.
fn optional_string(
    params: &Value,
    key: &str,
    tr: &Translator,
) -> Result<Option<String>, IpcMethodError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(other) => Err(IpcMethodError::invalid_params(&t_args(
            tr,
            "pi.params.not_a_string",
            &[("{key}", key), ("{raw}", &other.to_string())],
        ))),
    }
}

/// pi의 처음 메시지로 넘길 값. 빈 문자열은 없음으로 본다.
///
/// 원문에 세 가지를 거절한다. 실행 줄은 원문 바이트를 바꾸지 않으므로 검사한 값과 pi가 받는 값이 같다.
/// - NUL: 명령줄 인자로 표현할 수 없다.
/// - `@`로 시작: pi는 `--` 뒤에서도 이런 인자를 파일 참조로 읽는다.
/// - 정확히 `--offline`: pi는 인자 해석 전에 argv 전체에서 이 값을 찾아 오프라인 기동을 켠다.
fn prompt_text(
    params: &Value,
    key: &str,
    tr: &Translator,
) -> Result<Option<String>, IpcMethodError> {
    let Some(text) = optional_string(params, key, tr)?.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let refuse = |reason: &str| {
        Err(IpcMethodError::invalid_params(
            &tr.t_replace(reason, "{key}", key),
        ))
    };
    if text.contains('\0') {
        return refuse("pi.prompt.nul");
    }
    if text.starts_with('@') {
        return refuse("pi.prompt.file_reference");
    }
    if text == "--offline" {
        return refuse("pi.prompt.offline");
    }
    Ok(Some(text))
}

/// 호스트 호출 전에 정하는 실행 값.
struct Plan {
    generation: String,
    session_id: String,
    /// 프롬프트가 있을 때만: (본문, 절대 경로로 정하고 UTF-8과 제어 문자를 확인한 폴더).
    prompt: Option<(String, PathBuf)>,
}

impl Plan {
    fn new<F: Fresh>(
        fresh: &F,
        prompt: Option<String>,
        tr: &Translator,
    ) -> Result<Self, IpcMethodError> {
        let generation = fresh.generation().map_err(|e| {
            IpcMethodError::new(tr.t_replace(
                "pi.start.generation_failed",
                "{error}",
                &e.to_string(),
            ))
        })?;
        let session_id = fresh.session_id();
        let prompt = match prompt {
            Some(text) => {
                let dir = absolute_dir(fresh, tr)?;
                let shown = utf8_path(&dir, tr)?;
                refuse_terminal_controls(shown, tr)?;
                Some((text, dir))
            }
            None => None,
        };
        Ok(Self {
            generation,
            session_id,
            prompt,
        })
    }

    /// 프롬프트 파일을 쓰고 그 경로를 돌려준다. 쓰기 실패는 오류다. 빈 인자로 pi를 띄우면 빈 작업을
    /// 요청한 경우와 구별할 수 없다.
    fn write_prompt(
        &self,
        surface: u32,
        tr: &Translator,
    ) -> Result<Option<String>, IpcMethodError> {
        let Some((text, dir)) = &self.prompt else {
            return Ok(None);
        };
        prompt_file::sweep_stale(dir, PROMPT_FILE_PREFIX);
        let path = prompt_file::path_for(dir, PROMPT_FILE_PREFIX, surface);
        let shown = utf8_path(&path, tr)?.to_owned();
        prompt_file::write(&path, text).map_err(|e| {
            IpcMethodError::new(t_args(
                tr,
                "pi.prompt.write_failed",
                &[("{path}", &shown), ("{error}", &e.to_string())],
            ))
        })?;
        Ok(Some(shown))
    }
}

/// 프롬프트 폴더를 이 프로세스 기준의 절대 경로로 한 번 정한다. 파일을 쓰는 경로와 셸에 넘기는 경로가 이
/// 값 하나에서 나온다. 상대 경로를 그대로 넘기면 작업 폴더가 다른 새 터미널의 셸이 다른 파일을 찾는다.
fn absolute_dir<F: Fresh>(fresh: &F, tr: &Translator) -> Result<PathBuf, IpcMethodError> {
    let dir = fresh.prompt_dir();
    if dir.is_absolute() {
        return Ok(dir);
    }
    fresh.current_dir().map(|cwd| cwd.join(&dir)).map_err(|e| {
        IpcMethodError::new(t_args(
            tr,
            "pi.prompt.temp_dir_unresolved",
            &[
                ("{path}", &dir.to_string_lossy()),
                ("{error}", &e.to_string()),
            ],
        ))
    })
}

/// 줄 바꿈(LF)이 아닌 제어 문자가 든 경로를 거절한다. 실행 줄은 터미널 입력으로 들어가므로 셸이 읽기 전에
/// 줄 편집기가 탭·CR 같은 문자를 바꾼다. 그러면 셸이 다른 파일을 찾는다. LF는 인용 안에서 그대로 간다.
fn refuse_terminal_controls(path: &str, tr: &Translator) -> Result<(), IpcMethodError> {
    if path.chars().any(|c| c.is_control() && c != '\n') {
        return Err(IpcMethodError::new(tr.t_replace(
            "pi.prompt.temp_dir_control",
            "{path}",
            &path.escape_debug().to_string(),
        )));
    }
    Ok(())
}

/// 경로를 문자열로 읽는다. 손실 변환하면 셸이 다른 파일을 읽으므로 UTF-8이 아니면 거절한다.
fn utf8_path<'a>(path: &'a Path, tr: &Translator) -> Result<&'a str, IpcMethodError> {
    path.to_str().ok_or_else(|| {
        IpcMethodError::new(tr.t_replace(
            "pi.prompt.temp_dir_not_utf8",
            "{path}",
            &path.to_string_lossy(),
        ))
    })
}

/// 실행 줄을 보낸다. 호스트가 거절한 오류만 보내지 않았다고 확정한다. 응답 시간 초과나 연결 종료는
/// 호스트가 이미 줄을 받았을 수 있으므로 결과 미확정 오류로 돌려준다.
pub(crate) fn send_line<H: HostCall>(
    host: &H,
    surface: u32,
    text: String,
    tr: &Translator,
) -> Result<(), SendFailure> {
    match host.call(
        "surface.send",
        json!({ "surface_id": surface, "text": text }),
    ) {
        Ok(_) => Ok(()),
        Err(e @ PluginError::HostCall { .. }) => Err(SendFailure::Refused(e.into())),
        Err(e) => Err(SendFailure::Undetermined(IpcMethodError::new(t_args(
            tr,
            "pi.start.send_undetermined",
            &[
                ("{surface}", &surface.to_string()),
                ("{error}", &e.to_string()),
            ],
        )))),
    }
}

/// 실행 줄 보내기의 실패 종류.
pub(crate) enum SendFailure {
    /// 호스트가 거절했다. 줄은 가지 않았다.
    Refused(IpcMethodError),
    /// 줄이 갔는지 알 수 없다.
    Undetermined(IpcMethodError),
}

impl SendFailure {
    pub(crate) fn into_error(self) -> IpcMethodError {
        match self {
            Self::Refused(e) | Self::Undetermined(e) => e,
        }
    }
}

/// 처음 메시지가 있으면 시작 표지를 적는다. 표지가 있는 동안 hook 처리기는 첫 턴 전의 시작·대화 닫힘을 idle로
/// 보지 않는다. 쓰지 못하면 오류다. 표지 없이 줄을 보내면 메시지를 처리하기 전에 idle이 보인다.
fn set_launch_prompt<H: HostCall>(
    host: &H,
    memory: &hook::Memory,
    surface: u32,
    plan: &Plan,
) -> Result<(), IpcMethodError> {
    if plan.prompt.is_none() {
        return Ok(());
    }
    host_call(
        host,
        "surface.meta.set",
        json!({ "surface_id": surface, "key": hook::LAUNCH_PROMPT_META_KEY, "value": plan.generation }),
    )?;
    memory.launch_prompt_written(surface, &plan.generation);
    Ok(())
}

/// 새 surface에 세대를 적는다.
fn set_generation<H: HostCall>(
    host: &H,
    surface: u32,
    generation: &str,
) -> Result<(), IpcMethodError> {
    host_call(
        host,
        "surface.meta.set",
        json!({ "surface_id": surface, "key": GENERATION_META_KEY, "value": generation }),
    )
    .map(|_| ())
}

/// 새 workspace의 터미널에 pi를 띄운다. 사람이 쓰는 최상위 실행이라 세션 토큰과 agent id를 붙이지 않는다.
pub(crate) fn handle_launch<H: HostCall, F: Fresh>(
    host: &H,
    params: &Value,
    tr: &Translator,
    fresh: &F,
    memory: &hook::Memory,
) -> Result<Value, IpcMethodError> {
    let workspace_name =
        optional_string(params, "workspace", tr)?.unwrap_or_else(|| DEFAULT_WORKSPACE.to_owned());
    let directory = optional_string(params, "directory", tr)?;
    let task = prompt_text(params, "task", tr)?;
    let plan = Plan::new(fresh, task, tr)?;

    // cwd는 PTY의 시작 경로로 넘기므로 셸에 cd를 보내지 않는다.
    let mut ws_params = Map::new();
    ws_params.insert("type".into(), json!("terminal"));
    ws_params.insert("name".into(), json!(workspace_name));
    if let Some(dir) = directory {
        ws_params.insert("cwd".into(), json!(dir));
    }
    let ws = host_call(host, "workspace.create", Value::Object(ws_params))?;
    let workspace_id = ws.get("id").and_then(Value::as_u64).ok_or_else(|| {
        IpcMethodError::new(tr.t_replace(
            "pi.launch.workspace_create_missing_id",
            "{resp}",
            &ws.to_string(),
        ))
    })?;
    let Some(surface) = ws
        .get("surface_id")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
    else {
        return Ok(json!({
            "workspace_id": workspace_id,
            "workspace_name": workspace_name,
            "surface_id": null,
            "session_id": null,
        }));
    };

    let prompt_path = plan.write_prompt(surface, tr)?;
    set_generation(host, surface, &plan.generation)?;
    set_launch_prompt(host, memory, surface, &plan)?;
    let text = line::render(
        Token::Inherit,
        &[(GENERATION_ENV, &plan.generation)],
        &plan.session_id,
        prompt_path.as_deref(),
    );
    send_line(host, surface, text, tr).map_err(SendFailure::into_error)?;
    Ok(json!({
        "workspace_id": workspace_id,
        "workspace_name": workspace_name,
        "surface_id": surface,
        "session_id": plan.session_id,
    }))
}

/// 자식 pi의 세션 토큰을 발급한다. 실패하면 토큰 없이 띄우도록 None을 돌려준다.
fn issue_session_token<H: HostCall>(host: &H, agent_id: &str) -> Option<String> {
    let resp = match host.call(
        "session.issue",
        json!({ "agent_id": agent_id, "permissions": CHILD_PERMISSIONS }),
    ) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("session.issue failed for child {agent_id}: {e}");
            return None;
        }
    };
    let token = resp.get("token").and_then(Value::as_str).map(String::from);
    if token.is_none() {
        tracing::warn!("session.issue returned no 'token' field for child {agent_id}");
    }
    token
}

/// 부모 아래에 자식 터미널을 만들고 pi를 띄운다.
pub(crate) fn handle_spawn<H: HostCall, F: Fresh>(
    host: &H,
    params: &Value,
    tr: &Translator,
    fresh: &F,
    memory: &hook::Memory,
) -> Result<Value, IpcMethodError> {
    let parent = require_target_surface(params, tr)?;
    if optional_string(params, "workspace", tr)?.is_none() {
        return Err(IpcMethodError::invalid_params(&tr.t_replace(
            "pi.params.missing",
            "{key}",
            "workspace",
        )));
    }
    // 호스트로 넘기는 선택 인자도 선언 타입대로 먼저 확인한다. 범위를 넘는 pane을 호스트가 받게 두지 않는다.
    optional_u32(params, "pane", tr)?;
    for key in ["cwd", "role", "nickname"] {
        optional_string(params, key, tr)?;
    }
    let prompt = prompt_text(params, "prompt", tr)?;
    let plan = Plan::new(fresh, prompt, tr)?;

    let mut sp = forward(params, &["workspace", "pane", "cwd", "role", "nickname"]);
    sp.insert("parent".into(), json!(parent));
    let resp = host_call(host, "terminal.spawn", Value::Object(sp))?;
    let child = resp
        .get("child_surface_id")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| {
            IpcMethodError::new(tr.t_replace(
                "pi.spawn.missing_child_surface_id",
                "{resp}",
                &resp.to_string(),
            ))
        })?;

    // 세대는 줄을 보내기 전에 적는다. 자식이 보내는 첫 알림이 meta 없이 도착하지 않게 한다.
    set_generation(host, child, &plan.generation)?;
    set_launch_prompt(host, memory, child, &plan)?;
    // 파일을 준비한 뒤에 발급한다. 쓰기에 실패하면 쓸 곳 없는 세션을 만들지 않는다.
    let prompt_path = plan.write_prompt(child, tr)?;
    let agent_id = format!("pi_s{child}");
    let token = issue_session_token(host, &agent_id);
    let child_text = child.to_string();
    let text = line::render(
        token.as_deref().map_or(Token::Clear, Token::Set),
        &[
            ("TASTY_SURFACE_ID", &child_text),
            ("TASTY_AGENT_ID", &agent_id),
            (GENERATION_ENV, &plan.generation),
        ],
        &plan.session_id,
        prompt_path.as_deref(),
    );
    // 무장은 줄을 보내기 전에 한다. 줄이 간 순간부터 셸이 끝날 수 있고, 호스트는 훅을 걸기 전의 사건을 다시
    // 내지 않는다. 호스트가 보내기를 거절했을 때만 이번 무장을 치운다. 결과를 모르면 이미 뜬 pi가 알릴 길을
    // 남겨 둔다.
    let (prefix, arm) = notify::arm_spawn(host, parent, child);
    match send_line(host, child, text, tr) {
        Ok(()) => {}
        Err(SendFailure::Refused(e)) => {
            notify::reclaim(host, child, &prefix, arm);
            return Err(e);
        }
        Err(SendFailure::Undetermined(e)) => return Err(e),
    }

    // 경고 기준을 넘어도 spawn은 성공으로 돌려준다.
    let mut out = resp;
    if let Some(obj) = out.as_object_mut() {
        obj.insert("session_id".into(), json!(plan.session_id));
        if let Some(warning) = spawn_warning(host, parent, tr) {
            obj.insert("warning".into(), json!(warning));
        }
    }
    Ok(out)
}

/// 자식 수가 기준을 넘으면 경고 문구를 만든다. 자식 목록 조회에 실패하면 경고를 생략한다.
fn spawn_warning<H: HostCall>(host: &H, parent: u32, tr: &Translator) -> Option<String> {
    let c = spawn_census(host, parent)?;
    if (c.total as f64) <= c.threshold {
        return None;
    }
    let mut msg = t_args(
        tr,
        "pi.spawn_warning.total",
        &[
            ("{total}", &c.total.to_string()),
            ("{threshold}", &c.threshold.to_string()),
        ],
    );
    if !c.idle.is_empty() {
        msg.push_str(&tr.t_replace("pi.spawn_warning.idle", "{indices}", &join_indices(&c.idle)));
    }
    if !c.stale.is_empty() {
        msg.push_str(&tr.t_replace(
            "pi.spawn_warning.stale",
            "{indices}",
            &join_indices(&c.stale),
        ));
    }
    Some(msg)
}
