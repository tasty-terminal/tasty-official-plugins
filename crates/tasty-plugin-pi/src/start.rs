//! pi를 새 터미널에 띄운다: 최상위 실행(launch)과 부모 아래 자식(spawn).
//!
//! 요청마다 세대와 세션 id를 새로 만든다. 세대는 surface meta `pi-gen`과 실행 줄의 `TASTY_PI_GEN`에
//! 같은 값으로 들어가고, 세션 id는 `pi --session-id`와 응답 `session_id`에 들어간다. 입력 검증과
//! 값 생성은 호스트 호출 전에 끝낸다. 처음 메시지가 있으면 세대 다음에 시작 표지 `pi-launch-prompt`를 적는다.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use tasty_plugin_agent_common::children::{join_indices, spawn_census};
use tasty_plugin_agent_common::host_call::{HostCall, line_not_sent};
use tasty_plugin_agent_common::params::forward;
use tasty_plugin_agent_common::prompt_file::{self, PathRefusal, PromptFile};
use tasty_plugin_sdk::{IpcMethodError, i18n::Translator};

use crate::caller::{self, Caller, TerminalParent};
use crate::handlers::{
    host_call, optional_target_surface, optional_u32, require_target_surface, t_args,
};
use crate::hook;
use crate::ids;
use crate::line::{self, Token};
use crate::notify;
use crate::result::{self, To};

/// 프롬프트 파일 접두어. claude·codex 접두어와 서로 접두어 관계가 아니어서 정리가 남의 파일을 지우지 않는다.
pub(crate) const PROMPT_FILE_PREFIX: &str = "tasty-pi-prompt-";

/// 세대를 적는 surface meta 키. 이후 hook 처리기가 이 값으로 낡은 실행을 거른다.
pub(crate) const GENERATION_META_KEY: &str = "pi-gen";

/// 실행 줄이 세대를 넣는 환경 변수. pi 확장이 이 값을 읽어 보고에 싣는다.
pub(crate) const GENERATION_ENV: &str = "TASTY_PI_GEN";

/// Pi 확장이 현재 세션에만 적용하는 컨텍스트 한도.
pub(crate) const CONTEXT_WINDOW_FLAG: &str = "--tasty-context-window";
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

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

/// Pi가 이해하는 모델 인자만 만든다. 공유 설정이 필요한 값은 터미널 생성 전에 거절한다.
fn spawn_model_args(
    params: &Value,
    tr: &Translator,
) -> Result<Vec<(&'static str, String)>, IpcMethodError> {
    let mut args = Vec::new();
    if let Some(model) = optional_string(params, "model", tr)? {
        let trimmed = model.trim_start();
        // 셸 인용과 별도로 터미널 제어 문자와 Pi 플래그처럼 보이는 값을 거절한다.
        // Pi는 인자 파싱 전에 argv 전체에서 --offline도 찾는다.
        if trimmed.is_empty()
            || trimmed.starts_with(['-', '@'])
            || model.chars().any(char::is_control)
        {
            return Err(IpcMethodError::invalid_params(
                tr.t("pi.params.invalid_model"),
            ));
        }
        args.push(("--model", model));
    }
    if let Some(effort) = optional_string(params, "effort", tr)? {
        if !matches!(
            effort.as_str(),
            "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
        ) {
            return Err(IpcMethodError::invalid_params(
                tr.t("pi.params.invalid_effort"),
            ));
        }
        args.push(("--thinking", effort));
    }
    Ok(args)
}

fn optional_positive_integer(
    params: &Value,
    key: &str,
    tr: &Translator,
) -> Result<Option<u64>, IpcMethodError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_u64().filter(|&n| n > 0).map(Some).ok_or_else(|| {
            IpcMethodError::invalid_params(&tr.t_replace(
                "pi.params.not_a_positive_integer",
                "{key}",
                key,
            ))
        }),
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
            Some(text) => Some((text, prompt_dir(fresh).map_err(|r| path_refused(&r, tr))?)),
            None => None,
        };
        Ok(Self {
            generation,
            session_id,
            prompt,
        })
    }

    /// 이 실행의 프롬프트 파일을 만들고, 실행 줄에 넣을 경로와 함께 돌려준다. 이름의 실행 구분은 세대다.
    /// 쓰기 실패는 오류다. 빈 인자로 pi를 띄우면 빈 작업을 요청한 경우와 구별할 수 없다. 같은 경로에 파일이
    /// 있어도 덮어쓰지 않고 오류로 끝난다. 만든 뒤에는 TTL을 넘긴 이전 파일을 정리한다. 만들기 전에 정리하면
    /// 같은 경로의 낡은 파일을 이 요청이 지우고 다시 쓰게 된다.
    fn write_prompt(
        &self,
        surface: u32,
        tr: &Translator,
    ) -> Result<Option<(String, PromptFile)>, IpcMethodError> {
        let Some((text, dir)) = &self.prompt else {
            return Ok(None);
        };
        let path = prompt_file::path_for_run(dir, PROMPT_FILE_PREFIX, surface, &self.generation);
        let shown = prompt_file::shell_text(&path)
            .map_err(|r| path_refused(&r, tr))?
            .to_owned();
        let file = PromptFile::create(&path, text).map_err(|e| {
            IpcMethodError::new(t_args(
                tr,
                "pi.prompt.write_failed",
                &[("{path}", &shown), ("{error}", &e.to_string())],
            ))
        })?;
        prompt_file::sweep_stale(dir, PROMPT_FILE_PREFIX);
        Ok(Some((shown, file)))
    }
}

/// 프롬프트 폴더를 이 프로세스 기준의 절대 경로로 한 번 정하고 실행 줄에 넣을 수 있는지 확인한다. 파일을 쓰는
/// 경로와 셸에 넘기는 경로가 이 값 하나에서 나온다. 규칙은 공용 [`prompt_file::resolve_dir`]에 있다.
fn prompt_dir<F: Fresh>(fresh: &F) -> Result<PathBuf, PathRefusal> {
    prompt_file::resolve_dir(fresh.prompt_dir(), || fresh.current_dir())
}

/// 폴더나 경로를 쓸 수 없는 이유를 이 플러그인의 문구로 바꾼다.
fn path_refused(refusal: &PathRefusal, tr: &Translator) -> IpcMethodError {
    IpcMethodError::new(match refusal {
        PathRefusal::Unresolved { dir, error } => t_args(
            tr,
            "pi.prompt.temp_dir_unresolved",
            &[
                ("{path}", &dir.to_string_lossy()),
                ("{error}", &error.to_string()),
            ],
        ),
        PathRefusal::Control { path } => tr.t_replace(
            "pi.prompt.temp_dir_control",
            "{path}",
            &path.escape_debug().to_string(),
        ),
        PathRefusal::NotUtf8 { path } => tr.t_replace(
            "pi.prompt.temp_dir_not_utf8",
            "{path}",
            &path.to_string_lossy(),
        ),
    })
}

/// 폴더에서 TTL을 넘긴 pi 프롬프트 파일을 지운다.
pub(crate) fn sweep_prompts_in(dir: &Path) {
    prompt_file::sweep_stale(dir, PROMPT_FILE_PREFIX);
}

/// 플러그인 시작 때 한 번 부른다. 셸이 읽지 못한 채 남은 파일이 다음 실행을 기다리지 않고 정리된다.
/// 폴더는 프롬프트 파일을 쓸 때와 같은 방법으로 정하고, 정하지 못해도 기동을 막지 않는다.
pub(crate) fn sweep_prompts_at_start<F: Fresh>(fresh: &F) {
    match prompt_dir(fresh) {
        Ok(dir) => sweep_prompts_in(&dir),
        Err(refusal) => tracing::debug!("prompt tempfile sweep at start skipped: {refusal:?}"),
    }
}

/// 보낸 결과에 따라 이 실행의 프롬프트 파일을 정한다. 줄이 가지 않았다고 확정되면 읽을 셸이 없으므로 바로
/// 지운다. 줄이 갔거나 갔는지 모르면 셸이 읽고 지우도록 둔다.
fn settle_prompt(prompt: Option<(String, PromptFile)>, sent: &Result<(), SendFailure>) {
    let Some((_, file)) = prompt else {
        return;
    };
    match sent {
        Err(SendFailure::Refused(_)) => drop(file),
        _ => file.hand_over(),
    }
}

/// 실행 줄을 보낸다. 줄이 가지 않았다고 확정하는 오류(공용 [`line_not_sent`])만 거절로 돌려준다. 응답 시간
/// 초과나 연결 종료는 호스트가 이미 줄을 받았을 수 있으므로 결과 미확정 오류로 돌려준다.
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
        Err(e) if line_not_sent(&e) => Err(SendFailure::Refused(e.into())),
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
    /// 줄은 가지 않았다. 호스트가 거절했거나 보내기 전에 실패했다.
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

    // 아래에서 줄을 보내기 전에 실패하면 이 값이 놓이면서 프롬프트 파일이 지워진다.
    let prompt = plan.write_prompt(surface, tr)?;
    set_generation(host, surface, &plan.generation)?;
    set_launch_prompt(host, memory, surface, &plan)?;
    let text = line::render(
        Token::Inherit,
        &[(GENERATION_ENV, &plan.generation)],
        &plan.session_id,
        &[],
        prompt.as_ref().map(|(path, _)| path.as_str()),
    );
    let sent = send_line(host, surface, text, tr);
    settle_prompt(prompt, &sent);
    sent.map_err(SendFailure::into_error)?;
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
    let external = match params.get("parent_external") {
        None | Some(Value::Null) => None,
        Some(Value::String(key))
            if ["run:", "task:"]
                .iter()
                .any(|prefix| key.strip_prefix(prefix).is_some_and(|id| !id.is_empty())) =>
        {
            Some(key)
        }
        Some(_) => {
            return Err(IpcMethodError::invalid_params(
                tr.t("pi.params.parent_external_invalid"),
            ));
        }
    };
    // Workflow가 외부 부모로 띄우는 자식은 호출자 문맥과 무관하다.
    let caller = match external {
        Some(_) => None,
        None => caller::read(params, tr)?,
    };
    let codex_context = match &caller {
        Some(Caller::Codex { context }) => Some(context),
        _ => None,
    };
    let parent = if external.is_some() {
        if optional_target_surface(params, tr)?.is_some() {
            return Err(IpcMethodError::invalid_params(
                tr.t("pi.params.parent_conflict"),
            ));
        }
        None
    } else if codex_context.is_some() {
        // 부모는 입력 검증이 끝난 뒤 `codex.parent`로 정한다.
        optional_target_surface(params, tr)?
    } else {
        Some(require_target_surface(params, tr)?)
    };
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
    let mut model_args = spawn_model_args(params, tr)?;
    let context_window = optional_positive_integer(params, "context_window", tr)?;
    if context_window.is_some_and(|n| n > MAX_SAFE_INTEGER) {
        return Err(IpcMethodError::invalid_params(
            tr.t("pi.params.context_window_out_of_range"),
        ));
    }
    if optional_positive_integer(params, "auto_compact_tokens", tr)?.is_some() {
        return Err(IpcMethodError::invalid_params(
            tr.t("pi.params.auto_compact_tokens_unsupported"),
        ));
    }
    let prompt = prompt_text(params, "prompt", tr)?;
    let plan = Plan::new(fresh, prompt, tr)?;
    if let Some(window) = context_window {
        model_args.push((CONTEXT_WINDOW_FLAG, format!("{}:{window}", plan.session_id)));
    }

    let codex = codex_context
        .map(|context| caller::codex_spawn_parent(host, context, params, tr))
        .transpose()?;
    // Codex 부모는 결과로 턴 종료를 알게 되므로 완료 훅을 걸지 않는다. 자식 수는 물리 부모로만 센다.
    let (parent, notified) = match &codex {
        Some(codex) => match codex.parent {
            TerminalParent::Surface(id) => (Some(id), None),
            TerminalParent::External(_) => (None, None),
        },
        None => (parent, parent),
    };
    let to = match (&codex, caller, parent) {
        (Some(codex), _, _) => Some(To::Codex {
            receiver: codex.receiver.clone(),
        }),
        (None, Some(Caller::Pi { session }), Some(parent))
            if result::can_store(memory.results()) =>
        {
            Some(To::Surface { parent, session })
        }
        _ => None,
    };

    let mut sp = forward(params, &["workspace", "pane", "cwd", "role", "nickname"]);
    if let Some(codex) = &codex {
        codex.insert_spawn(&mut sp);
    } else if let Some(parent) = parent {
        sp.insert("parent".into(), json!(parent));
    } else if let Some(key) = external {
        sp.insert("parent_external".into(), json!(key));
    }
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
    if let Some(to) = &to {
        result::bind_spawn(host, child, &plan.generation, to)?;
    }
    // 파일을 준비한 뒤에 발급한다. 쓰기에 실패하면 쓸 곳 없는 세션을 만들지 않는다.
    let prompt = plan.write_prompt(child, tr)?;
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
        &model_args,
        prompt.as_ref().map(|(path, _)| path.as_str()),
    );
    // 무장은 줄을 보내기 전에 한다. 줄이 간 순간부터 셸이 끝날 수 있고, 호스트는 훅을 걸기 전의 사건을 다시
    // 내지 않는다. 호스트가 보내기를 거절했을 때만 이번 무장을 치운다. 결과를 모르면 이미 뜬 pi가 알릴 길을
    // 남겨 둔다.
    let registration = notified.map(|parent| notify::arm_spawn(host, parent, child));
    let sent = send_line(host, child, text, tr);
    settle_prompt(prompt, &sent);
    match sent {
        Ok(()) => {}
        Err(SendFailure::Refused(e)) => {
            if let Some((prefix, arm)) = registration {
                notify::reclaim(host, child, &prefix, arm);
            }
            if to.is_some() {
                result::unbind_spawn(host, child);
            }
            return Err(e);
        }
        Err(SendFailure::Undetermined(e)) => return Err(e),
    }

    // 경고 기준을 넘어도 spawn은 성공으로 돌려준다.
    let mut out = resp;
    if let Some(obj) = out.as_object_mut() {
        obj.insert("session_id".into(), json!(plan.session_id));
        if let Some(key) = external {
            obj.insert("parent_external".into(), json!(key));
        }
        if let Some(TerminalParent::External(key)) = codex.as_ref().map(|c| &c.parent) {
            obj.insert("parent_external".into(), json!(key));
        }
        if let Some(warning) = parent.and_then(|parent| spawn_warning(host, parent, tr)) {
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
