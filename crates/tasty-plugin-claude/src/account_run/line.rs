//! 계정 실행 줄: `<helper> run --account <id|system> [...] -- <claude 인자>`.
//!
//! 줄은 셸 문법(환경 대입·명령 치환·`&&`·`;`)을 쓰지 않고 [`shell_word`]로 인용한 단어만 잇는다. 그래서
//! 셸이 POSIX 셸이든 fish든 helper가 같은 argv를 받는다(`tests_line`의 셸 시험). 줄에는 실행 ID·토큰·
//! 프롬프트를 넣지 않는다. 토큰과 프롬프트는 한 번 쓰는 파일로 넘기고, 실행 ID는 helper가 기동마다 만든다.

use std::ffi::OsString;
use std::path::PathBuf;

use tasty_plugin_agent_common::accounts::AccountArg;

use crate::session_options::SessionOptions;

pub(crate) use super::word::shell_word;

/// 설치 폴더 안의 플러그인 실행 파일 이름.
pub(crate) const HELPER_NAME: &str = if cfg!(windows) {
    "tasty-plugin-claude.exe"
} else {
    "tasty-plugin-claude"
};

/// helper 실행 파일 경로를 정하지 못한 사유. 이때는 줄을 만들지 않는다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HelperPathError {
    /// `TASTY_PLUGIN_DIR`이 절대 경로가 아니다.
    Relative(PathBuf),
    /// 설치 폴더에 실행 파일이 없다.
    Missing(PathBuf),
    /// 경로가 UTF-8이 아니어서 줄에 넣을 수 없다.
    NotUtf8(PathBuf),
    /// 현재 실행 파일 경로를 읽지 못했다.
    CurrentExe(String),
}

impl std::fmt::Display for HelperPathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HelperPathError::Relative(p) => write!(f, "not an absolute path: {}", p.display()),
            HelperPathError::Missing(p) => write!(f, "no executable at {}", p.display()),
            HelperPathError::NotUtf8(p) => write!(f, "not valid UTF-8: {}", p.display()),
            HelperPathError::CurrentExe(e) => write!(f, "current executable: {e}"),
        }
    }
}

/// helper로 실행할 플러그인 실행 파일. 호스트가 준 설치 폴더(`TASTY_PLUGIN_DIR`)의 실행 파일을 쓰고,
/// 그 값이 없을 때만(개발 실행) 현재 실행 파일을 쓴다.
pub(crate) fn helper_program() -> Result<String, HelperPathError> {
    helper_program_from(std::env::var_os("TASTY_PLUGIN_DIR"), std::env::current_exe)
}

/// [`helper_program`]의 판정. 상대 경로·없는 파일·UTF-8이 아닌 경로는 받지 않는다.
pub(crate) fn helper_program_from(
    plugin_dir: Option<OsString>,
    current_exe: impl FnOnce() -> std::io::Result<PathBuf>,
) -> Result<String, HelperPathError> {
    let path = match plugin_dir.filter(|d| !d.is_empty()) {
        Some(dir) => {
            let dir = PathBuf::from(dir);
            if !dir.is_absolute() {
                return Err(HelperPathError::Relative(dir));
            }
            let candidate = dir.join(HELPER_NAME);
            if !candidate.is_file() {
                return Err(HelperPathError::Missing(candidate));
            }
            candidate
        }
        None => {
            let exe = current_exe().map_err(|e| HelperPathError::CurrentExe(e.to_string()))?;
            if !exe.is_absolute() {
                return Err(HelperPathError::Relative(exe));
            }
            exe
        }
    };
    path.into_os_string()
        .into_string()
        .map_err(|p| HelperPathError::NotUtf8(PathBuf::from(p)))
}

/// spawn 자식의 Tasty 환경. 토큰은 줄에 넣지 않고 파일로 넘긴다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpawnEnv {
    pub surface_id: u32,
    pub agent_id: String,
    /// 세션 토큰을 담은 한 번 쓰는 파일. 토큰 발급에 실패했으면 없다.
    pub token_file: Option<String>,
}

/// 첫 프롬프트 파일. helper가 읽고 지운 뒤 `--` 뒤 위치 인자로 넘긴다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PromptArg {
    pub path: String,
    /// 끝 줄바꿈(`\n`)을 모두 지운다. spawn 갈래만 켠다(이전 줄의 명령 치환과 같은 값).
    pub trim_trailing_newlines: bool,
}

/// 줄에 넣을 수 없는 값.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LineError {
    /// 어느 값인가(옵션 이름).
    pub what: String,
}

/// 계정 실행 줄 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunLine {
    pub helper: String,
    pub account: AccountArg,
    pub spawn: Option<SpawnEnv>,
    pub prompt: Option<PromptArg>,
    pub disable_1m_context: Option<bool>,
    /// 자식 `claude`에 그대로 넘길 인자. 첫 프롬프트는 넣지 않는다.
    pub claude_args: Vec<String>,
}

impl RunLine {
    /// 끝 CR 없이 줄을 만든다. 제어 문자가 든 값이 있으면 줄을 만들지 않는다.
    pub(crate) fn render(&self) -> Result<String, LineError> {
        let mut words: Vec<String> = Vec::new();
        let mut push = |what: &str, value: &str| -> Result<(), LineError> {
            words.push(shell_word(value).ok_or_else(|| LineError {
                what: what.to_owned(),
            })?);
            Ok(())
        };
        push("helper", &self.helper)?;
        push("run", "run")?;
        push("--account", "--account")?;
        push("--account", self.account.as_arg())?;
        if let Some(spawn) = &self.spawn {
            push("--surface", "--surface")?;
            push("--surface", &spawn.surface_id.to_string())?;
            push("--agent-id", "--agent-id")?;
            push("--agent-id", &spawn.agent_id)?;
            if let Some(token) = &spawn.token_file {
                push("--token-file", "--token-file")?;
                push("--token-file", token)?;
            }
        }
        if let Some(prompt) = &self.prompt {
            push("--prompt-file", "--prompt-file")?;
            push("--prompt-file", &prompt.path)?;
            if prompt.trim_trailing_newlines {
                push(TRIM_FLAG, TRIM_FLAG)?;
            }
        }
        if let Some(disabled) = self.disable_1m_context {
            push(CONTEXT_FLAG, CONTEXT_FLAG)?;
            push(CONTEXT_FLAG, if disabled { "1" } else { "0" })?;
        }
        push("--", "--")?;
        for (i, arg) in self.claude_args.iter().enumerate() {
            // 오류 문구에는 값 대신 바로 앞 옵션 이름을 쓴다.
            let what = match i.checked_sub(1) {
                Some(prev) if !arg.starts_with('-') => self.claude_args[prev].as_str(),
                _ => arg.as_str(),
            };
            push(what, arg)?;
        }
        Ok(words.join(" "))
    }
}

/// spawn 갈래의 끝 줄바꿈 지우기 플래그.
pub(crate) const TRIM_FLAG: &str = "--prompt-trim-trailing-newlines";
pub(crate) const CONTEXT_FLAG: &str = "--disable-1m-context";

/// 자식 `claude`의 실행 인자. 세션은 새 세션(`--session-id`)이거나 재개(`-r`)다.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ClaudeArgs {
    pub session: Option<Session>,
    pub settings: Option<String>,
    pub permission_mode: Option<String>,
    pub options: SessionOptions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Session {
    New(String),
    Resume(String),
}

impl ClaudeArgs {
    pub(crate) fn to_vec(&self) -> Vec<String> {
        let mut out = Vec::new();
        match &self.session {
            Some(Session::New(id)) => out.extend(["--session-id".to_owned(), id.clone()]),
            Some(Session::Resume(id)) => out.extend(["-r".to_owned(), id.clone()]),
            None => {}
        }
        if let Some(path) = &self.settings {
            out.extend(["--settings".to_owned(), path.clone()]);
        }
        if let Some(mode) = &self.permission_mode {
            out.extend(["--permission-mode".to_owned(), mode.clone()]);
        }
        out.extend(self.options.argv());
        out
    }
}

/// 실행 ID(128비트 난수의 16진 32자). 비밀이 아니다.
pub(crate) fn new_run_id() -> std::io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// 실행 ID 형식인가.
pub(crate) fn is_run_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
