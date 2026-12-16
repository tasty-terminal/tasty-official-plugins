//! Claude 계정 홈의 공유 명세와 공유 루트 해석.
//!
//! 계정 홈은 인증 저장분만 따로 갖고 나머지는 공유 루트(System default 실행이 쓰는 Claude 구성 폴더)를
//! 가리키는 링크다. 분리 항목과 파일 링크 허용의 근거는 `docs/plugins/claude/index.md`의 "계정 전환" 절에
//! 있다.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use tasty_plugin_agent_common::accounts::{
    AccountId, AccountStatus, ShareReport, ShareSpec, ShareState, UnsharedReason,
};

/// 로그인이 쓰는 인증 파일(Linux·Windows). 구성 폴더(`CLAUDE_CONFIG_DIR`) 아래에 생긴다.
pub(crate) const CREDENTIALS: &str = ".credentials.json";
/// 계정 정보·사용자 범위 MCP·프로젝트 상태·전역 설정이 함께 든 파일. 계정 정보가 섞여 있어 나눈다.
pub(crate) const CLAUDE_JSON: &str = ".claude.json";
/// 프로젝트 폴더 안의 Claude Code 프로젝트 설정 폴더. 인증 설정 검사가 읽는다.
pub(crate) const PROJECT_SETTINGS_DIR: &str = ".claude";
/// [`CLAUDE_JSON`]의 이전 사본. 같은 내용이라 같이 나눈다.
pub(crate) const BACKUPS: &str = "backups";

/// 계정마다 둘 항목.
pub(crate) const SEPARATE: &[&str] = &[CREDENTIALS, CLAUDE_JSON, BACKUPS];
/// 파일 링크를 허용한 파일. CLI가 쓸 때 링크를 끊지 않는다고 확인한 파일만이다.
pub(crate) const FILE_LINKS: &[&str] = &["settings.json", "CLAUDE.md"];
/// 공유 루트에 없으면 빈 폴더로 만들어 링크할 폴더. 사용자 범위로 문서화된 폴더와 CLI가 실행 중 만드는
/// 폴더다. 목록 밖에서 계정 실행이 처음 만든 폴더는 그 계정 홈에 남는다.
pub(crate) const ENSURE_DIRS: &[&str] = &[
    "projects",
    "sessions",
    "plugins",
    "skills",
    "commands",
    "agents",
    "output-styles",
    "rules",
    "themes",
    "workflows",
    "agent-memory",
];
/// 정상 상태가 아니면 실행을 거절하는 항목. `projects`는 대화 기록(재개·transcript), `settings.json`은
/// Tasty 훅이다.
pub(crate) const REQUIRED: &[&str] = &["projects", "settings.json"];

pub(crate) fn share_spec() -> ShareSpec {
    let own = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect();
    ShareSpec {
        separate: own(SEPARATE),
        file_links: own(FILE_LINKS),
        ensure_dirs: own(ENSURE_DIRS),
    }
}

/// 구성 폴더 해석 결과.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RootView {
    Path(PathBuf),
    Unsupported(Unsupported),
}

/// 계정 실행이 받지 않는 구성 폴더 값.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unsupported {
    /// `CLAUDE_CONFIG_DIR`이 빈 값이다.
    Empty,
    /// `CLAUDE_CONFIG_DIR`이 상대 경로다.
    Relative(String),
    /// 홈 폴더를 알 수 없다.
    NoHome,
}

impl Unsupported {
    /// 계정 실행 CLI 인자(`--root-unsupported`)의 값.
    pub(crate) fn as_arg(&self) -> &'static str {
        match self {
            Unsupported::Empty => "empty",
            Unsupported::Relative(_) => "relative",
            Unsupported::NoHome => "no-home",
        }
    }

    pub(crate) fn from_arg(value: &str) -> Option<Unsupported> {
        match value {
            "empty" => Some(Unsupported::Empty),
            "relative" => Some(Unsupported::Relative(String::new())),
            "no-home" => Some(Unsupported::NoHome),
            _ => None,
        }
    }
}

/// 설정 안 됨이면 `<home>/.claude`, 비어 있지 않은 절대 경로면 그 값, 빈 값·상대 경로는 지원하지 않는다.
/// helper와 플러그인이 같은 함수를 쓴다.
pub(crate) fn resolve_root(config_dir: Option<OsString>, home: Option<PathBuf>) -> RootView {
    match config_dir {
        Some(value) if value.is_empty() => RootView::Unsupported(Unsupported::Empty),
        Some(value) => {
            let path = PathBuf::from(&value);
            if path.is_absolute() {
                RootView::Path(path)
            } else {
                RootView::Unsupported(Unsupported::Relative(value.to_string_lossy().into_owned()))
            }
        }
        None => match home {
            Some(home) => RootView::Path(home.join(".claude")),
            None => RootView::Unsupported(Unsupported::NoHome),
        },
    }
}

/// 이 프로세스 환경의 구성 폴더. 터미널 환경에 넣은 계정 홈([`super::shell_env`])은 공유 루트로 보지 않는다.
pub(crate) fn root_from_env() -> RootView {
    resolve_root(
        super::shell_env::base_config_dir_from_env(),
        directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf()),
    )
}

/// 두 경로가 같은 폴더인가. 둘 다 있으면 실제 경로로, 아니면 글자로 비교한다.
pub(crate) fn same_root(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => normalize(a) == normalize(b),
    }
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// 목록의 계정 상태. 인증 파일이 있고 읽을 수 있으면 `Ready`, 없거나 읽지 못하면 `Unreadable`.
/// macOS는 인증이 Keychain에 있을 수 있어 파일로 판정하지 않는다(`Unknown`). 로그인·네트워크 없이
/// 되살릴 수 없는 만료를 판정할 수단이 없어 `Expired`는 내지 않는다.
pub(crate) fn status(_id: &AccountId, home: &Path) -> AccountStatus {
    if cfg!(target_os = "macos") {
        return AccountStatus::Unknown;
    }
    let path = home.join(CREDENTIALS);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() && std::fs::File::open(&path).is_ok() => AccountStatus::Ready,
        _ => AccountStatus::Unreadable,
    }
}

/// 공유 보고서의 판정.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Judged {
    /// 실행한다. `warn`은 알릴 항목(이름, 상태)이다.
    Run { warn: Vec<(String, String)> },
    /// 필수 항목이 정상 상태가 아니다.
    Refuse { item: String, state: String },
}

/// 필수 항목([`REQUIRED`])은 링크·채택·정상·수리 중 하나여야 한다. 공유 루트에 없는 `settings.json`은
/// 보고서에 없고 공유할 것이 없으므로 통과다. 그 밖 항목의 실패·충돌·고아·권한 부족은 알리고 실행한다.
/// 설계상 공유하지 않는 항목(허용하지 않은 파일, 분리 이름과 대소문자만 다른 이름, 허용을 거둔 링크)은
/// 판정에 넣지 않는다.
pub(crate) fn judge(report: &ShareReport) -> Judged {
    let mut warn = Vec::new();
    for item in &report.items {
        let healthy = matches!(
            item.state,
            ShareState::Linked | ShareState::Adopted | ShareState::Ok | ShareState::Repaired
        );
        if healthy {
            continue;
        }
        if REQUIRED.contains(&item.name.as_str()) {
            return Judged::Refuse {
                item: item.name.clone(),
                state: state_label(&item.state),
            };
        }
        let noticed = match &item.state {
            ShareState::Unshared {
                reason: UnsharedReason::LinkPrivilege,
            } => true,
            ShareState::Unshared { .. } | ShareState::Unlinked => false,
            _ => true,
        };
        if noticed {
            warn.push((item.name.clone(), state_label(&item.state)));
        }
    }
    Judged::Run { warn }
}

/// 상태의 짧은 이름. 경로는 넣지 않는다.
pub(crate) fn state_label(state: &ShareState) -> String {
    match state {
        ShareState::Linked => "linked",
        ShareState::Adopted => "adopted",
        ShareState::Ok => "ok",
        ShareState::Repaired => "repaired",
        ShareState::RepairFailed { .. } => "repair-failed",
        ShareState::Conflict => "conflict",
        ShareState::Unlinked => "unlinked",
        ShareState::SeparateLinked { .. } => "separate-linked",
        ShareState::Orphan { .. } => "orphan",
        ShareState::Unshared {
            reason: UnsharedReason::FileNotAllowed,
        } => "file-not-allowed",
        ShareState::Unshared {
            reason: UnsharedReason::LinkPrivilege,
        } => "link-privilege",
        ShareState::Unshared {
            reason: UnsharedReason::SeparateAlias { .. },
        } => "separate-alias",
        ShareState::Failed { .. } => "failed",
    }
    .to_owned()
}
