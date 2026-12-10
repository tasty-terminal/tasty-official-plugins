//! 공유 홈 구성: 계정 홈의 공유 항목을 공유 루트의 같은 항목을 가리키는 링크로 맞춘다.
//!
//! - 폴더는 폴더 링크(Unix 심볼릭 링크, Windows 정션)가 기본이다.
//! - 파일은 호출자가 `file_links`로 허용한 이름만 링크한다(CLI가 임시 파일 + rename으로 쓰면
//!   파일 링크가 일반 파일로 바뀌어 공유가 끊기므로, 그 근거는 제품이 가진다). Windows에서 파일 링크
//!   권한이 없으면 공유하지 않고 보고한다. 복제는 하지 않는다.
//! - 링크 자리에 실제 파일·폴더가 있으면 지우거나 덮거나 병합하지 않고 `Conflict`로 보고한다.
//! - `separate`(계정마다 둘 인증 항목) 자리에 링크가 있으면 인증이 공유 루트에 섞이므로
//!   `Err(ShareError::Blocked)`다. 제품은 `ShareReady`를 받은 뒤에만 계정 실행을 시작한다.
//!
//! 공유 루트는 인자다. 어느 환경 값이 이기는지는 제품이 정한다. 홈마다 링크에 쓴 공유 루트를
//! 저장소의 `.share-roots/<id>.json`에 적어 둔다(링크를 만들기 전에). 파일 링크를 허용한 이름도 함께
//! 적는다. 파일 링크 허용을 거둔 뒤 그 이름 자리의 링크가 이 기능이 만든 것(허용한 적이 있는 이름이고,
//! 지금이나 이전 공유 루트의 같은 이름을 가리킴)인지 가리는 근거다.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::faults::Point;
use super::fsio::{self, Target, Written};
use super::model::AccountId;
use super::paths::{PathRejected, checked_name};
use super::store::{AccountStore, HomeLock, SHARE_ROOTS_DIR};

/// 공유 구성 명세. 이름은 모두 경로 구성 요소 하나다.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShareSpec {
    /// 계정마다 둘 항목(인증 저장분). 링크하지 않는다.
    pub separate: Vec<String>,
    /// 파일 링크를 명시로 허용한 파일 이름.
    pub file_links: Vec<String>,
    /// 공유 루트에 없으면 만들어서 링크할 폴더 이름.
    pub ensure_dirs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnsharedReason {
    /// 파일인데 파일 링크가 허용되지 않았다.
    FileNotAllowed,
    /// 파일 링크를 만들 권한이 없다(Windows).
    LinkPrivilege,
    /// 대소문자만 다른 `separate` 이름이 있다.
    SeparateAlias { separate: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShareState {
    /// 새로 링크했다.
    Linked,
    /// 새 홈에서 로그인이 만든 폴더를 공유 루트로 옮기고 링크했다.
    Adopted,
    /// 이미 기대 대상을 가리킨다.
    Ok,
    /// 다른 대상을 가리키던 링크를 고쳤다.
    Repaired,
    /// 링크를 고치지 못했다. `old_target`은 이전 대상이다.
    RepairFailed {
        old_target: PathBuf,
        error: String,
    },
    /// 링크 자리에 실제 파일·폴더가 있다. 건드리지 않았다.
    Conflict,
    /// 파일 링크가 허용되지 않은 이름이라, 이 기능이 만든 링크(이 홈에 파일 링크 허용이 기록된 이름이고,
    /// 지금이나 기록된 이전 공유 루트의 그 파일을 가리킴)를 지웠다. 공유 루트의 파일은 그대로다.
    Unlinked,
    /// 분리 항목 자리에 링크가 있다. 건드리지 않았고 실행이 막힌다.
    SeparateLinked {
        target: PathBuf,
    },
    /// 공유 루트에 없는 항목을 가리키는 링크. 지우지 않았다.
    Orphan {
        target: PathBuf,
    },
    Unshared {
        reason: UnsharedReason,
    },
    /// 링크를 만들지 못했다.
    Failed {
        error: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareItem {
    pub name: String,
    pub state: ShareState,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShareReport {
    pub items: Vec<ShareItem>,
}

impl ShareReport {
    pub fn state_of(&self, name: &str) -> Option<&ShareState> {
        self.items
            .iter()
            .find(|item| item.name == name)
            .map(|item| &item.state)
    }

    fn push(&mut self, name: &str, state: ShareState) {
        self.items.push(ShareItem {
            name: name.to_owned(),
            state,
        });
    }
}

/// 실행을 허가하는 공유 구성 결과.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareReady {
    pub report: ShareReport,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShareError {
    /// 분리 항목 자리에 링크가 있다. 계정 실행을 거절한다.
    Blocked {
        report: ShareReport,
    },
    /// 계정 홈이 없다. 홈을 만들지 않았다.
    HomeMissing,
    /// 홈과 공유 루트가 같거나 한쪽이 다른 쪽 안에 있다.
    SelfReference,
    Rejected(PathRejected),
    Io {
        path: PathBuf,
        message: String,
    },
}

impl ShareError {
    fn io(path: &Path, err: &std::io::Error) -> ShareError {
        ShareError::Io {
            path: path.to_path_buf(),
            message: err.to_string(),
        }
    }
}

/// 새 홈(추가 확정)인가, 이미 있는 계정인가. 로그인이 만든 폴더를 공유 루트로 옮기는 것은
/// 새 홈에서만 한다.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HomeKind {
    New,
    Existing,
}

/// 있는 가장 가까운 상위까지 정규화하고 나머지 구성 요소를 붙인다(아직 없는 경로도 비교할 수 있게).
fn canonical_lenient(path: &Path) -> std::io::Result<PathBuf> {
    let mut rest = Vec::new();
    let mut cursor = path;
    loop {
        match cursor.canonicalize() {
            Ok(mut canon) => {
                for part in rest.iter().rev() {
                    canon.push(part);
                }
                return Ok(canon);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let (Some(parent), Some(name)) = (cursor.parent(), cursor.file_name()) else {
                    return Err(e);
                };
                rest.push(name.to_os_string());
                cursor = parent;
            }
            Err(e) => return Err(e),
        }
    }
}

/// 링크가 가리키는 대상.
fn link_target(path: &Path) -> std::io::Result<PathBuf> {
    std::fs::read_link(path)
}

/// 두 링크 대상이 같은가.
fn same_target(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        fn plain(p: &Path) -> String {
            let s = p.to_string_lossy();
            let s = s
                .strip_prefix(r"\\?\")
                .or_else(|| s.strip_prefix(r"\??\"))
                .unwrap_or(&s);
            s.trim_end_matches('\\').to_lowercase()
        }
        plain(a) == plain(b)
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

/// 폴더 링크를 만든다.
fn make_dir_link(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        junction::create(target, link)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _unused = (target, link);
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
    }
}

/// 파일 링크를 만든다. 권한이 없으면 `Ok(false)`.
fn make_file_link(target: &Path, link: &Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).map(|()| true)
    }
    #[cfg(windows)]
    {
        // ERROR_PRIVILEGE_NOT_HELD: 개발자 모드나 관리자 권한이 없다.
        const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
        match std::os::windows::fs::symlink_file(target, link) {
            Ok(()) => Ok(true),
            Err(e) if e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) => Ok(false),
            Err(e) => Err(e),
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _unused = (target, link);
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
    }
}

fn make_link(target: &Path, link: &Path, dir: bool) -> std::io::Result<bool> {
    if dir {
        make_dir_link(target, link).map(|()| true)
    } else {
        make_file_link(target, link)
    }
}

/// 새 홈에서 로그인이 만든 폴더를 공유 루트의 같은 이름으로 옮긴다. 공유 루트에 그 이름이 먼저
/// 생겼으면 옮기지 않고 `Ok(false)`다.
///
/// rename은 빈 폴더를 덮는다(Unix, 그리고 `FileRenameInfoEx`를 쓰는 Windows). 그래서 먼저 공유 루트에
/// 빈 폴더를 배타적으로 만들고(이미 있으면 남의 것이다) 자기가 만든 그 폴더만 덮는다. 그 사이 누가 그
/// 폴더에 쓰면 비어 있지 않아 rename이 실패하고, 그 폴더는 남긴다.
fn adopt_dir(local: &Path, shared: &Path) -> std::io::Result<bool> {
    match std::fs::create_dir(shared) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => return Err(e),
    }
    match std::fs::rename(local, shared) {
        Ok(()) => Ok(true),
        Err(e) => {
            // 비어 있을 때만 지워진다. 그 사이 누가 쓴 내용은 남는다.
            let _ = std::fs::remove_dir(shared);
            Err(e)
        }
    }
}

/// 파일 링크가 허용되지 않은 파일 항목. 이전에 허용돼 만들어진 링크(이 홈에 파일 링크 허용이 기록된
/// 이름이고, 지금 공유 루트나 기록된 이전 공유 루트의 그 파일을 가리킴)는 지워 허용 목록을 기존 홈에도
/// 적용한다. 허용한 적이 없는 이름의 링크, 다른 곳을 가리키는 링크, 실제 파일은 이 기능이 만든 링크가
/// 아니므로 건드리지 않고 `Unshared(FileNotAllowed)`다.
fn unshare_file(
    local: &Path,
    name: &str,
    record: &ShareRecord,
    local_meta: Option<&std::fs::Metadata>,
) -> ShareState {
    let not_allowed = ShareState::Unshared {
        reason: UnsharedReason::FileNotAllowed,
    };
    if !local_meta.is_some_and(fsio::is_link) || !record.file_links.iter().any(|f| f == name) {
        return not_allowed;
    }
    let target = match link_target(local) {
        Ok(target) => target,
        Err(e) => {
            return ShareState::Failed {
                error: e.to_string(),
            };
        }
    };
    if !record
        .roots
        .iter()
        .any(|root| same_target(&target, &root.join(name)))
    {
        return not_allowed;
    }
    // 대상이 파일이므로 파일 링크다.
    match std::fs::remove_file(local) {
        Ok(()) => ShareState::Unlinked,
        Err(e) => ShareState::Failed {
            error: e.to_string(),
        },
    }
}

/// 공유 루트 기록 형식.
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ShareRoots {
    roots: Vec<String>,
    /// 이 홈에 파일 링크를 허용한 적이 있는 이름.
    #[serde(default)]
    file_links: Vec<String>,
}

/// 이 홈의 공유 기록: 링크에 쓴 공유 루트와 파일 링크를 허용한 적이 있는 이름.
struct ShareRecord {
    roots: Vec<PathBuf>,
    file_links: Vec<String>,
}

impl AccountStore {
    fn share_roots_path(&self, id: &AccountId) -> PathBuf {
        self.sub(SHARE_ROOTS_DIR).join(format!("{id}.json"))
    }

    /// 이 홈의 공유 기록에 `root`와 파일 링크를 허용한 이름 `file_links`를 더하고 기록 전부(이번 값
    /// 포함)를 돌려준다. 홈 잠금 아래에서 링크를 만들기 전에 부른다. 기록을 읽을 수 없으면(손상) 빈
    /// 기록에서 다시 시작한다(이전 링크를 사용자 것으로 보고 남기는 쪽이다). UTF-8이 아닌 루트는 적지
    /// 않는다.
    fn note_share(
        &self,
        id: &AccountId,
        root: &Path,
        file_links: &[String],
    ) -> std::io::Result<ShareRecord> {
        let path = self.share_roots_path(id);
        let mut known: ShareRoots = match fsio::read_bounded(&path) {
            Ok(Some(bytes)) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Ok(None) => ShareRoots::default(),
            Err(e) => return Err(e),
        };
        let mut changed = false;
        if let Some(current) = root.to_str()
            && !known.roots.iter().any(|k| same_target(Path::new(k), root))
        {
            known.roots.push(current.to_owned());
            changed = true;
        }
        for name in file_links {
            if !known.file_links.contains(name) {
                known.file_links.push(name.clone());
                changed = true;
            }
        }
        if changed {
            fsio::private_dir(&self.sub(SHARE_ROOTS_DIR))?;
            let bytes = serde_json::to_vec(&known).map_err(std::io::Error::other)?;
            match fsio::write_atomic(&self.faults, Target::ShareRoots, &path, &bytes) {
                Written::Ok => {}
                Written::NotReplaced(e) | Written::Unknown(e) => return Err(e),
            }
        }
        let mut roots: Vec<PathBuf> = known.roots.into_iter().map(PathBuf::from).collect();
        if root.to_str().is_none() {
            roots.push(root.to_path_buf());
        }
        Ok(ShareRecord {
            roots,
            file_links: known.file_links,
        })
    }

    /// 지운 계정 홈의 공유 루트 기록을 지운다. 홈 잠금 아래에서 부른다.
    pub(crate) fn forget_share_roots(&self, id: &AccountId) {
        fsio::remove_quietly(&self.share_roots_path(id));
    }

    /// 계정 홈의 공유 링크를 점검·수리한다. 홈 잠금 아래에서 한다.
    ///
    /// `Ok(ShareReady)`일 때만 계정 실행을 시작한다. 홈이 없으면 만들지 않고 `HomeMissing`이다.
    pub fn ensure_shared_home(
        &self,
        id: &AccountId,
        root: &Path,
        spec: &ShareSpec,
    ) -> Result<ShareReady, ShareError> {
        let guard = self
            .lock_home(id)
            .map_err(|e| ShareError::io(&self.home_path(id), &e))?;
        let result = self.share_locked(&guard, root, spec, HomeKind::Existing);
        drop(guard);
        result
    }

    /// 홈 잠금을 쥔 채 공유 링크를 맞춘다. 공개 [`Self::ensure_shared_home`]을 내부에서 부르지 않는다
    /// (같은 프로세스라도 따로 연 잠금 핸들끼리 서로 막는다).
    pub(crate) fn share_locked(
        &self,
        guard: &HomeLock,
        root: &Path,
        spec: &ShareSpec,
        kind: HomeKind,
    ) -> Result<ShareReady, ShareError> {
        let home = guard.home();
        if !fsio::is_real_dir(home) {
            return Err(ShareError::HomeMissing);
        }
        let _ = self.faults.fail(Point::InShare);
        for name in spec
            .separate
            .iter()
            .chain(&spec.file_links)
            .chain(&spec.ensure_dirs)
        {
            checked_name(name).map_err(ShareError::Rejected)?;
        }
        let root = std::path::absolute(root).map_err(|e| ShareError::io(root, &e))?;
        let canon_root = canonical_lenient(&root).map_err(|e| ShareError::io(&root, &e))?;
        let canon_home = home.canonicalize().map_err(|e| ShareError::io(home, &e))?;
        if canon_root.starts_with(&canon_home) || canon_home.starts_with(&canon_root) {
            return Err(ShareError::SelfReference);
        }
        let record = self
            .note_share(guard.id(), &root, &spec.file_links)
            .map_err(|e| ShareError::io(&self.share_roots_path(guard.id()), &e))?;
        if !root.exists() {
            std::fs::create_dir_all(&root).map_err(|e| ShareError::io(&root, &e))?;
        }

        let mut names = BTreeSet::new();
        let mut report = ShareReport::default();
        let entries = std::fs::read_dir(&root).map_err(|e| ShareError::io(&root, &e))?;
        for entry in entries {
            let entry = entry.map_err(|e| ShareError::io(&root, &e))?;
            match entry.file_name().into_string() {
                Ok(name) => {
                    names.insert(name);
                }
                Err(raw) => report.push(
                    &raw.to_string_lossy(),
                    ShareState::Failed {
                        error: "name is not valid UTF-8".to_owned(),
                    },
                ),
            }
        }
        names.extend(spec.ensure_dirs.iter().cloned());

        for name in &names {
            if spec.separate.contains(name) {
                continue;
            }
            if let Some(separate) = spec
                .separate
                .iter()
                .find(|s| s.to_lowercase() == name.to_lowercase())
            {
                report.push(
                    name,
                    ShareState::Unshared {
                        reason: UnsharedReason::SeparateAlias {
                            separate: separate.clone(),
                        },
                    },
                );
                continue;
            }
            let state = self.share_item(home, &root, &record, name, spec, kind);
            report.push(name, state);
        }

        // 공유 루트에 없는 항목을 가리키는 링크.
        if let Ok(entries) = std::fs::read_dir(home) {
            for entry in entries.flatten() {
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                if names.contains(&name) || spec.separate.contains(&name) {
                    continue;
                }
                let path = entry.path();
                if std::fs::symlink_metadata(&path).is_ok_and(|m| fsio::is_link(&m)) {
                    let target = link_target(&path).unwrap_or_default();
                    report.push(&name, ShareState::Orphan { target });
                }
            }
        }

        // 모든 링크를 만든 뒤 실제 파일시스템으로 분리 항목을 다시 본다. 대소문자를 구분하지 않는
        // 볼륨에서는 다른 철자로 만들어진 링크도 여기서 보인다.
        let mut blocked = false;
        for separate in &spec.separate {
            self.faults.note(|| format!("check-separate:{separate}"));
            let path = home.join(separate);
            if let Ok(m) = std::fs::symlink_metadata(&path)
                && fsio::is_link(&m)
            {
                let target = link_target(&path).unwrap_or_default();
                report.push(separate, ShareState::SeparateLinked { target });
                blocked = true;
            }
        }
        if blocked {
            Err(ShareError::Blocked { report })
        } else {
            Ok(ShareReady { report })
        }
    }

    /// 공유 항목 하나를 맞춘다.
    fn share_item(
        &self,
        home: &Path,
        root: &Path,
        record: &ShareRecord,
        name: &str,
        spec: &ShareSpec,
        kind: HomeKind,
    ) -> ShareState {
        let shared = root.join(name);
        let local = home.join(name);
        let local_meta = match std::fs::symlink_metadata(&local) {
            Ok(m) => Some(m),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return ShareState::Failed {
                    error: e.to_string(),
                };
            }
        };
        let root_exists = std::fs::symlink_metadata(&shared).is_ok();
        if !root_exists {
            // ensure_dirs 이름이다. 새 홈에서 로그인이 만든 실제 폴더면 공유 루트로 옮긴다.
            match &local_meta {
                Some(m) if !fsio::is_link(m) && m.is_dir() && kind == HomeKind::New => {
                    let _ = self.faults.fail(Point::BeforeAdopt);
                    return match adopt_dir(&local, &shared) {
                        Ok(true) => match make_dir_link(&shared, &local) {
                            Ok(()) => {
                                self.faults.note(|| format!("link:{name}"));
                                ShareState::Adopted
                            }
                            Err(e) => ShareState::Failed {
                                error: e.to_string(),
                            },
                        },
                        Ok(false) | Err(_) => ShareState::Conflict,
                    };
                }
                Some(m) if !fsio::is_link(m) => return ShareState::Conflict,
                _ => {
                    if let Err(e) = std::fs::create_dir(&shared) {
                        return ShareState::Failed {
                            error: e.to_string(),
                        };
                    }
                }
            }
        }
        // 공유 루트 쪽이 링크면 따라가서 종류를 정한다.
        let is_dir = match std::fs::metadata(&shared) {
            Ok(m) => m.is_dir(),
            Err(e) => {
                return ShareState::Failed {
                    error: e.to_string(),
                };
            }
        };
        if !is_dir && !spec.file_links.iter().any(|f| f == name) {
            return unshare_file(&local, name, record, local_meta.as_ref());
        }
        match local_meta {
            None => match make_link(&shared, &local, is_dir) {
                Ok(true) => {
                    self.faults.note(|| format!("link:{name}"));
                    ShareState::Linked
                }
                Ok(false) => ShareState::Unshared {
                    reason: UnsharedReason::LinkPrivilege,
                },
                Err(e) => ShareState::Failed {
                    error: e.to_string(),
                },
            },
            Some(m) if fsio::is_link(&m) => {
                let old = match link_target(&local) {
                    Ok(old) => old,
                    Err(e) => {
                        return ShareState::Failed {
                            error: e.to_string(),
                        };
                    }
                };
                if same_target(&old, &shared) {
                    return ShareState::Ok;
                }
                self.repair_link(home, name, &shared, &local, old, is_dir)
            }
            Some(_) => ShareState::Conflict,
        }
    }

    /// 다른 대상을 가리키는 링크를 고친다. 대상 내용은 건드리지 않는다.
    fn repair_link(
        &self,
        home: &Path,
        name: &str,
        shared: &Path,
        local: &Path,
        old: PathBuf,
        is_dir: bool,
    ) -> ShareState {
        #[cfg(unix)]
        {
            let _ = is_dir;
            // 같은 폴더의 임시 이름에 새 링크를 만들고 rename으로 덮는다. 링크가 사라지는 순간이 없다.
            let suffix = match super::model::random_hex(8) {
                Ok(s) => s,
                Err(e) => {
                    return ShareState::RepairFailed {
                        old_target: old,
                        error: e.to_string(),
                    };
                }
            };
            let tmp = home.join(format!(".{name}.{suffix}.link-tmp"));
            let created = self
                .faults
                .fail(Point::RepairCreate)
                .and_then(|()| std::os::unix::fs::symlink(shared, &tmp));
            if let Err(e) = created {
                return ShareState::RepairFailed {
                    old_target: old,
                    error: e.to_string(),
                };
            }
            match std::fs::rename(&tmp, local) {
                Ok(()) => ShareState::Repaired,
                Err(e) => {
                    fsio::remove_quietly(&tmp);
                    ShareState::RepairFailed {
                        old_target: old,
                        error: e.to_string(),
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = (home, name);
            // 정션·파일 링크는 rename으로 덮을 수 없다. 지우고 만들며, 실패하면 이전 대상으로 되돌린다.
            let removed = if is_dir {
                std::fs::remove_dir(local)
            } else {
                std::fs::remove_file(local)
            };
            if let Err(e) = removed {
                return ShareState::RepairFailed {
                    old_target: old,
                    error: e.to_string(),
                };
            }
            let created = self
                .faults
                .fail(Point::RepairCreate)
                .and_then(|()| make_link(shared, local, is_dir));
            match created {
                Ok(true) => ShareState::Repaired,
                Ok(false) => {
                    let _restored = make_link(&old, local, is_dir);
                    ShareState::Unshared {
                        reason: UnsharedReason::LinkPrivilege,
                    }
                }
                Err(e) => {
                    let error = match make_link(&old, local, is_dir) {
                        Ok(_) => e.to_string(),
                        Err(restore) => format!("{e}; restoring the old link failed: {restore}"),
                    };
                    ShareState::RepairFailed {
                        old_target: old,
                        error,
                    }
                }
            }
        }
    }
}
