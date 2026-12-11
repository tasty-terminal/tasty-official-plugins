//! 등록 계정 실행에서 저장 로그인보다 앞서는 인증을 막는다.
//!
//! Claude Code는 인증을 클라우드 제공자 전환 변수, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_API_KEY`,
//! `apiKeyHelper`, `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_PROFILE`로 지정한 프로필, 구성 폴더의 로그인
//! 순서로 고른다(공식 문서 "Authentication precedence"). 그래서 helper는 등록 계정 자식의 환경에서
//! [`AUTH_ENV`]를 빼고, 플러그인은 그 실행이 읽을 설정 파일에 `apiKeyHelper`나 `env`의 같은 변수가 있으면
//! 실행 전에 거절한다. 설정 파일은 고치지 않는다. System default 실행은 검사하지 않는다.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::spec;

/// 저장 로그인보다 앞서는 인증 환경 변수.
pub(crate) const AUTH_ENV: &[&str] = &[
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_PROFILE",
];

/// 설정의 인증 키.
const HELPER_KEY: &str = "apiKeyHelper";

/// 검사할 설정 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Source {
    File(PathBuf),
    /// `--settings`에 JSON 문자열로 넘긴 값.
    Inline(String),
}

impl Source {
    /// 알림에 쓸 이름. JSON 문자열은 값을 싣지 않는다.
    pub(crate) fn label(&self) -> String {
        match self {
            Source::File(path) => path.display().to_string(),
            Source::Inline(_) => "--settings <JSON>".to_owned(),
        }
    }
}

/// 검사 결과의 문제 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Finding {
    /// 인증 키가 있다. `keys`는 키 이름뿐이다(값은 싣지 않는다).
    Keys { source: String, keys: Vec<String> },
    /// 읽거나 해석하지 못했다.
    Unreadable { source: String, error: String },
}

/// 그 실행이 읽을 설정. 공유 루트 사용자 설정, `--settings` 값들, 작업 디렉터리와 그 git 저장소 뿌리의
/// 프로젝트 설정·로컬 설정, 관리 설정.
pub(crate) fn sources(root: &Path, settings: &[String], cwd: &Path) -> Vec<Source> {
    let mut out = vec![Source::File(crate::install::claude_settings_path(root))];
    out.extend(given(settings, cwd));
    let mut project_dirs = vec![cwd.to_path_buf()];
    if let Some(repo) = git_root(cwd)
        && repo != cwd
    {
        project_dirs.push(repo);
    }
    for dir in project_dirs {
        for name in ["settings.json", "settings.local.json"] {
            out.push(Source::File(
                dir.join(spec::PROJECT_SETTINGS_DIR).join(name),
            ));
        }
    }
    let managed = managed_dir();
    out.push(Source::File(managed.join("managed-settings.json")));
    if let Ok(entries) = std::fs::read_dir(managed.join("managed-settings.d")) {
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        files.sort();
        out.extend(files.into_iter().map(Source::File));
    }
    out
}

/// 관리 설정 폴더(공식 문서 "managed settings").
/// `--settings` 값들. JSON 문자열이거나 작업 디렉터리 기준 경로다.
pub(crate) fn given(settings: &[String], cwd: &Path) -> Vec<Source> {
    settings
        .iter()
        .map(|value| {
            if value.trim_start().starts_with('{') {
                Source::Inline(value.clone())
            } else {
                let path = Path::new(value);
                Source::File(if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    cwd.join(path)
                })
            }
        })
        .collect()
}

/// 설정을 JSON으로 읽는다. 없거나 읽지 못하면 `None`.
pub(crate) fn read(source: &Source) -> Option<Value> {
    let text = match source {
        Source::Inline(json) => json.clone(),
        Source::File(path) => std::fs::read_to_string(path).ok()?,
    };
    serde_json::from_str(&text).ok()
}

fn managed_dir() -> PathBuf {
    if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/ClaudeCode")
    } else if cfg!(windows) {
        PathBuf::from(r"C:\Program Files\ClaudeCode")
    } else {
        PathBuf::from("/etc/claude-code")
    }
}

/// `.git`이 있는 가장 가까운 상위 폴더.
fn git_root(cwd: &Path) -> Option<PathBuf> {
    cwd.ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf)
}

/// 설정들을 읽어 인증 키와 읽지 못한 파일을 찾는다. 없는 파일은 넘어간다.
pub(crate) fn scan(sources: &[Source]) -> Vec<Finding> {
    let mut out = Vec::new();
    for source in sources {
        let text = match source {
            Source::Inline(json) => json.clone(),
            Source::File(path) => match std::fs::read_to_string(path) {
                Ok(text) => text,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    out.push(Finding::Unreadable {
                        source: source.label(),
                        error: e.to_string(),
                    });
                    continue;
                }
            },
        };
        match serde_json::from_str::<Value>(&text) {
            Ok(value) => {
                let keys = auth_keys(&value);
                if !keys.is_empty() {
                    out.push(Finding::Keys {
                        source: source.label(),
                        keys,
                    });
                }
            }
            Err(e) => out.push(Finding::Unreadable {
                source: source.label(),
                error: e.to_string(),
            }),
        }
    }
    out
}

/// 설정 값의 인증 키 이름.
pub(crate) fn auth_keys(value: &Value) -> Vec<String> {
    let mut keys = Vec::new();
    if value.get(HELPER_KEY).is_some() {
        keys.push(HELPER_KEY.to_owned());
    }
    if let Some(env) = value.get("env").and_then(Value::as_object) {
        for name in AUTH_ENV {
            if env.contains_key(*name) {
                keys.push(format!("env.{name}"));
            }
        }
    }
    keys
}
