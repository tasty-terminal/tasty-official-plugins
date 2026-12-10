//! Codex 계정 홈의 공유 명세와 필수 공유 판정.
//!
//! 분리 항목과 파일 링크 허용 목록의 근거(설치 버전 소스의 파일·행)는
//! `docs/plugins/codex/index.md`의 "계정" 절 표에 있다. 이 파일의 목록을 바꾸면 그 표도 함께 고친다.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tasty_plugin_agent_common::accounts::{ShareReport, ShareSpec, ShareState, UnsharedReason};

/// 계정마다 둘 항목. 인증 저장분(`auth.json`과 그 쓰기 잠금 `auth.lock`)과, 그 홈의 인증으로 도는
/// 공유 app-server daemon의 상태 폴더다.
pub(crate) const SEPARATE: &[&str] = &[
    "auth.json",
    "auth.lock",
    "app-server-daemon",
    "app-server-control",
];

/// 쓰기가 링크를 보존하는 파일(제자리 쓰기·추가 쓰기, 또는 링크 대상을 풀어 쓰는 편집).
pub(crate) const FILE_LINKS: &[&str] = &[
    "config.toml",
    "AGENTS.md",
    "history.jsonl",
    "installation_id",
    "models_cache.json",
];

/// 공유 루트에 없으면 만들어 링크하는 폴더. 새 홈의 CLI가 먼저 만들어 계정 고유가 되지 않게 한다.
pub(crate) const ENSURE_DIRS: &[&str] = &["sessions", "archived_sessions", "skills"];

/// 재인증 때 바꾸는 항목.
pub(crate) const REAUTH_ITEMS: &[&str] = &["auth.json"];

/// 인증 파일 이름. 로그인 성공 판정과 상태 판정이 쓴다.
pub(crate) const AUTH_FILE: &str = "auth.json";

/// 필수 공유 항목. Tasty 훅이 들어 있다.
pub(crate) const CONFIG_FILE: &str = "config.toml";

pub(crate) fn spec() -> ShareSpec {
    let owned = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect();
    ShareSpec {
        separate: owned(SEPARATE),
        file_links: owned(FILE_LINKS),
        ensure_dirs: owned(ENSURE_DIRS),
    }
}

/// System default 홈 규칙(`CODEX_HOME`, 없으면 `HOME`/`USERPROFILE` 아래 `.codex`)으로 고른 경로.
/// 상대 `CODEX_HOME`은 `cwd` 기준으로 절대화한다. 세 값이 모두 없으면 `None`.
pub(crate) fn system_home(
    codex_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    userprofile: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let nonempty = |v: Option<&std::ffi::OsStr>| v.filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(path) = nonempty(codex_home) {
        return std::path::absolute(path).ok();
    }
    nonempty(home)
        .or_else(|| nonempty(userprofile))
        .and_then(|base| std::path::absolute(base.join(".codex")).ok())
}

/// 이 프로세스 환경의 System default 홈.
pub(crate) fn env_system_home() -> Option<PathBuf> {
    system_home(
        std::env::var_os("CODEX_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
        std::env::var_os("USERPROFILE").as_deref(),
    )
}

/// 홈 키: 정규화한 경로. 정규화하지 못하면 받은 절대 경로 그대로.
pub(crate) fn home_key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[derive(Serialize, Deserialize)]
struct RootRecord {
    root: PathBuf,
}

fn root_record(data_dir: &Path) -> PathBuf {
    data_dir.join("accounts-share-root.json")
}

/// 기록된 공유 루트.
pub(crate) fn recorded_root(data_dir: &Path) -> std::io::Result<Option<PathBuf>> {
    Ok(
        crate::store::read_json::<RootRecord>(&root_record(data_dir))?
            .map(|r| r.root)
            .filter(|root| root.is_absolute()),
    )
}

/// 기록된 공유 루트. 없으면 이 프로세스 환경의 System default 홈으로 정해 한 번만 기록한다.
pub(crate) fn fix_root(data_dir: &Path) -> std::io::Result<PathBuf> {
    if let Some(root) = recorded_root(data_dir)? {
        return Ok(root);
    }
    let root = env_system_home().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no CODEX_HOME, HOME or USERPROFILE",
        )
    })?;
    let path = root_record(data_dir);
    let text =
        serde_json::to_string(&RootRecord { root: root.clone() }).map_err(std::io::Error::other)?;
    // 경합하면 먼저 쓴 값이 이긴다.
    if !crate::store::create_claim(&path, &text)? {
        return recorded_root(data_dir)?.ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "share root record")
        });
    }
    Ok(root)
}

/// 필수 공유 항목(`config.toml`과 그 안의 Tasty 훅) 판정.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Required {
    Ok,
    /// 공유 루트에 `config.toml`이 없다.
    ConfigMissing,
    /// 공유 루트 `config.toml`에 Tasty 훅이 다 있지 않다.
    HooksMissing,
    /// 파일 링크를 만들 권한이 없다(Windows).
    LinkPrivilege,
    /// 계정 홈의 `config.toml` 자리에 실제 파일이 있다.
    Conflict,
    /// 계정 홈의 `config.toml`이 공유 루트를 가리키지 않는다.
    Unlinked,
}

impl Required {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Required::Ok => "ok",
            Required::ConfigMissing => "config_missing",
            Required::HooksMissing => "hooks_missing",
            Required::LinkPrivilege => "link_privilege",
            Required::Conflict => "conflict",
            Required::Unlinked => "unlinked",
        }
    }
}

/// 공유 루트 `config.toml`을 읽어 Tasty 훅이 있는지 본다.
fn root_config(root: &Path) -> Result<toml::Value, Required> {
    let path = root.join(CONFIG_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).map_err(|_| Required::HooksMissing),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(Required::ConfigMissing),
        Err(_) => Err(Required::HooksMissing),
    }
}

fn root_hooks(root: &Path) -> Required {
    match root_config(root) {
        Ok(value) if crate::install::hooks_installed_in(&value) => Required::Ok,
        Ok(_) => Required::HooksMissing,
        Err(r) => r,
    }
}

/// 공유 구성 결과(`ensure_shared_home`의 보고)로 판정한다.
pub(crate) fn required_from_report(root: &Path, report: &ShareReport) -> Required {
    if !root.join(CONFIG_FILE).exists() {
        return Required::ConfigMissing;
    }
    match report.state_of(CONFIG_FILE) {
        Some(ShareState::Linked | ShareState::Ok | ShareState::Repaired) => root_hooks(root),
        Some(ShareState::Unshared {
            reason: UnsharedReason::LinkPrivilege,
        }) => Required::LinkPrivilege,
        Some(ShareState::Conflict) => Required::Conflict,
        _ => Required::Unlinked,
    }
}

/// 고치지 않고 읽기만 해서 판정한다(목록 표시용).
pub(crate) fn required_read_only(root: &Path, home: &Path) -> Required {
    if !root.join(CONFIG_FILE).exists() {
        return Required::ConfigMissing;
    }
    let link = home.join(CONFIG_FILE);
    match std::fs::symlink_metadata(&link) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let target = std::fs::read_link(&link).unwrap_or_default();
            if home_key(&target) == home_key(&root.join(CONFIG_FILE)) {
                root_hooks(root)
            } else {
                Required::Unlinked
            }
        }
        Ok(_) => Required::Conflict,
        Err(_) => Required::Unlinked,
    }
}

/// 계정 홈 경로로 본 Tasty 훅의 신뢰 기록. Codex는 훅 신뢰 키에 `<계정 홈>/config.toml`을 쓰므로
/// System default 홈에서 한 검토는 계정 세션에 적용되지 않는다.
pub(crate) fn hooks_trust(root: &Path, home: &Path) -> &'static str {
    let source = home_key(home).join(CONFIG_FILE);
    match root_config(root) {
        Ok(value)
            if crate::install::codex_hooks_all_trusted_in(&value, &source.to_string_lossy()) =>
        {
            "trusted"
        }
        _ => "needs_review",
    }
}

/// 보고의 문제 항목(성공 상태가 아닌 것).
pub(crate) fn issues(report: &ShareReport) -> Vec<Value> {
    report
        .items
        .iter()
        .filter(|item| {
            !matches!(
                item.state,
                ShareState::Linked | ShareState::Adopted | ShareState::Ok | ShareState::Repaired
            )
        })
        .map(|item| json!({"item": item.name, "state": state_name(&item.state)}))
        .collect()
}

pub(crate) fn state_name(state: &ShareState) -> &'static str {
    match state {
        ShareState::Linked => "linked",
        ShareState::Adopted => "adopted",
        ShareState::Ok => "ok",
        ShareState::Repaired => "repaired",
        ShareState::RepairFailed { .. } => "repair_failed",
        ShareState::Conflict => "conflict",
        ShareState::Unlinked => "unlinked",
        ShareState::SeparateLinked { .. } => "separate_linked",
        ShareState::Orphan { .. } => "orphan",
        ShareState::Unshared { .. } => "unshared",
        ShareState::Failed { .. } => "failed",
    }
}
