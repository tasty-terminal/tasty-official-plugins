//! 메타데이터 저장: 목록, 기본 선택, 삭제, 저장소 잠금과 홈 잠금.

use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::faults::{Faults, Point};
use super::fsio::{self, Target, Written};
use super::model::{
    AccountId, AccountList, AccountRow, AccountStatus, Cleanup, CleanupReason, CorruptRule,
    DefaultAccount, DeleteError, Deleted, DiscardError, SYSTEM_DEFAULT_ARG, Step, StoreError,
    normalize_name,
};

/// 목록의 상태를 채우는 제품 콜백(계정 ID, 계정 홈).
pub type StatusFn = dyn Fn(&AccountId, &Path) -> AccountStatus;

/// 메타데이터 파일 이름.
pub(crate) const META_FILE: &str = "accounts.json";
/// 저장소 잠금 파일 이름.
pub(crate) const STORE_LOCK: &str = ".lock";
pub(crate) const STAGING_DIR: &str = ".staging";
pub(crate) const NAMES_DIR: &str = ".names";
pub(crate) const JOBS_DIR: &str = ".jobs";
pub(crate) const HOME_LOCKS_DIR: &str = ".home-locks";
/// 계정 홈마다 링크에 쓴 공유 루트 기록(`<id>.json`). [`super::share`] 참조.
pub(crate) const SHARE_ROOTS_DIR: &str = ".share-roots";
/// 메타데이터 형식 판.
const META_VERSION: u32 = 1;

/// 계정 저장소. `<데이터>/accounts` 경로를 쥐고, 파일은 호출 때마다 다시 읽는다.
pub struct AccountStore {
    root: PathBuf,
    pub(crate) faults: Faults,
}

/// 저장소 잠금 가드. 놓으면 잠금이 풀린다.
pub(crate) struct StoreLock {
    _file: File,
}

/// 계정 홈 잠금 가드. 같은 홈의 링크 구성·회수를 직렬화한다.
pub struct HomeLock {
    _file: File,
    id: AccountId,
    home: PathBuf,
}

impl HomeLock {
    pub fn id(&self) -> &AccountId {
        &self.id
    }

    pub fn home(&self) -> &Path {
        &self.home
    }
}

/// 메타데이터 파일 형식.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MetaFile {
    version: u32,
    default: String,
    accounts: Vec<MetaRow>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MetaRow {
    id: String,
    name: String,
}

/// 무결성을 지난 메타데이터.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Meta {
    pub(crate) default: DefaultAccount,
    pub(crate) rows: Vec<(AccountId, String)>,
}

impl Meta {
    pub(crate) fn has(&self, id: &AccountId) -> bool {
        self.rows.iter().any(|(row, _)| row == id)
    }

    pub(crate) fn has_name_key(&self, key: &str) -> bool {
        self.rows.iter().any(|(_, name)| name.to_lowercase() == key)
    }

    fn to_bytes(&self) -> Vec<u8> {
        let file = MetaFile {
            version: META_VERSION,
            default: match &self.default {
                DefaultAccount::SystemDefault => SYSTEM_DEFAULT_ARG.to_owned(),
                DefaultAccount::Account(id) => id.as_str().to_owned(),
            },
            accounts: self
                .rows
                .iter()
                .map(|(id, name)| MetaRow {
                    id: id.as_str().to_owned(),
                    name: name.clone(),
                })
                .collect(),
        };
        // 문자열과 정수뿐인 값이라 직렬화는 실패하지 않는다.
        serde_json::to_vec_pretty(&file).unwrap_or_default()
    }
}

/// 파싱한 메타데이터의 무결성을 본다.
fn validate(file: MetaFile) -> Result<Meta, CorruptRule> {
    if file.version != META_VERSION {
        return Err(CorruptRule::Version);
    }
    let mut ids = HashSet::new();
    let mut keys = HashSet::new();
    let mut rows = Vec::with_capacity(file.accounts.len());
    for row in file.accounts {
        let id = AccountId::parse(&row.id).ok_or(CorruptRule::BadId)?;
        if !ids.insert(id.clone()) {
            return Err(CorruptRule::DuplicateId);
        }
        let (display, key) =
            normalize_name(&row.name).map_err(|_| CorruptRule::NameNotNormalized)?;
        if display != row.name {
            return Err(CorruptRule::NameNotNormalized);
        }
        if !keys.insert(key) {
            return Err(CorruptRule::DuplicateName);
        }
        rows.push((id, row.name));
    }
    let default = if file.default == SYSTEM_DEFAULT_ARG {
        DefaultAccount::SystemDefault
    } else {
        let id = AccountId::parse(&file.default).ok_or(CorruptRule::UnknownDefault)?;
        if !ids.contains(&id) {
            return Err(CorruptRule::UnknownDefault);
        }
        DefaultAccount::Account(id)
    };
    Ok(Meta { default, rows })
}

impl AccountStore {
    /// `<데이터>/accounts` 경로로 저장소를 만든다. 파일은 아직 건드리지 않는다.
    pub fn new(root: impl Into<PathBuf>) -> AccountStore {
        AccountStore {
            root: root.into(),
            faults: Faults::new(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 계정 홈 경로. 형식을 지난 ID로만 만든다.
    pub fn home_path(&self, id: &AccountId) -> PathBuf {
        self.root.join(id.as_str())
    }

    pub(crate) fn meta_path(&self) -> PathBuf {
        self.root.join(META_FILE)
    }

    pub(crate) fn sub(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// 뿌리 폴더를 준비하고 저장소 잠금을 잡는다.
    pub(crate) fn lock_store(&self) -> Result<StoreLock, StoreError> {
        fsio::private_root(&self.root)
            .map_err(|e| StoreError::io(Step::CreateDir, &self.root, &e))?;
        let path = self.root.join(STORE_LOCK);
        let file = fsio::lock_file(&path).map_err(|e| StoreError::io(Step::Lock, &path, &e))?;
        Ok(StoreLock { _file: file })
    }

    /// 계정 홈 잠금을 잡는다. 잠금 파일은 홈을 지워도 남긴다(대기자가 연 파일을 지우면 두 쪽이
    /// 다른 파일을 잠글 수 있어서다). 잡은 쪽은 홈이 실제로 있는지 다시 봐야 한다.
    pub fn lock_home(&self, id: &AccountId) -> std::io::Result<HomeLock> {
        fsio::private_root(&self.root)?;
        let dir = self.sub(HOME_LOCKS_DIR);
        fsio::private_dir(&dir)?;
        let file = fsio::lock_file(&dir.join(format!("{}.lock", id.as_str())))?;
        Ok(HomeLock {
            _file: file,
            id: id.clone(),
            home: self.home_path(id),
        })
    }

    /// 메타데이터를 읽는다. 없으면 빈 목록 + System default. 잠금 아래에서 부른다.
    pub(crate) fn read_meta(&self, _lock: &StoreLock) -> Result<Meta, StoreError> {
        self.read_meta_unlocked()
    }

    fn read_meta_unlocked(&self) -> Result<Meta, StoreError> {
        let path = self.meta_path();
        let bytes = match fsio::read_bounded(&path) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                return Ok(Meta {
                    default: DefaultAccount::SystemDefault,
                    rows: Vec::new(),
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::FileTooLarge => {
                return Err(StoreError::Corrupt {
                    rule: CorruptRule::TooLarge,
                });
            }
            Err(e) => return Err(StoreError::io(Step::ReadMeta, &path, &e)),
        };
        let file: MetaFile = serde_json::from_slice(&bytes).map_err(|_| StoreError::Corrupt {
            rule: CorruptRule::Format,
        })?;
        validate(file).map_err(|rule| StoreError::Corrupt { rule })
    }

    /// 결과 불명 뒤 재독. 시험은 여기에 실패를 주입한다.
    pub(crate) fn reread_meta(&self, lock: &StoreLock) -> Result<Meta, StoreError> {
        self.faults
            .fail(Point::MetaReread)
            .map_err(|e| StoreError::io(Step::ReadMeta, self.meta_path(), &e))?;
        self.read_meta(lock)
    }

    /// 메타데이터를 원자적으로 바꾼다. 잠금 아래에서 부른다.
    pub(crate) fn write_meta(&self, _lock: &StoreLock, meta: &Meta) -> Written {
        fsio::write_atomic(
            &self.faults,
            Target::Meta,
            &self.meta_path(),
            &meta.to_bytes(),
        )
    }

    /// 목록 `{default, rows}`. 상태는 `status`가 채우고, 없으면 `Unknown`이다.
    pub fn list(&self, status: Option<&StatusFn>) -> Result<AccountList, StoreError> {
        let lock = self.lock_store()?;
        let meta = self.read_meta(&lock)?;
        drop(lock);
        let rows = meta
            .rows
            .into_iter()
            .map(|(id, name)| {
                let status = status
                    .map(|f| f(&id, &self.home_path(&id)))
                    .unwrap_or(AccountStatus::Unknown);
                AccountRow { id, name, status }
            })
            .collect();
        Ok(AccountList {
            default: meta.default,
            rows,
        })
    }

    /// 기본 계정을 바꾼다. 없는 ID면 `AccountMissing`, 교체 결과를 모르면 `WriteUnknown`
    /// (호출자는 목록을 다시 읽어 확인한다).
    pub fn set_default(&self, default: DefaultAccount) -> Result<(), StoreError> {
        let lock = self.lock_store()?;
        let mut meta = self.read_meta(&lock)?;
        if let DefaultAccount::Account(id) = &default
            && !meta.has(id)
        {
            return Err(StoreError::AccountMissing);
        }
        meta.default = default;
        match self.write_meta(&lock, &meta) {
            Written::Ok => Ok(()),
            Written::NotReplaced(e) => Err(StoreError::NotReplaced {
                path: self.meta_path(),
                message: e.to_string(),
            }),
            Written::Unknown(e) => Err(StoreError::WriteUnknown {
                path: self.meta_path(),
                message: e.to_string(),
            }),
        }
    }

    /// 계정을 지운다. 기본 계정이면 `DefaultBlocked`, 없으면 `Missing`.
    ///
    /// 행 제거가 디스크에 남은 것을 확인한 뒤에만 홈을 지운다. 홈은 홈 잠금 아래에서
    /// `discard`(제품의 자격 증명 정리, 멱등) 성공 뒤에만 지운다. 정리가 실패해도 행은 지워졌으므로
    /// 오류가 아니라 `Cleanup::Pending`이다. 공유 루트는 링크를 따라가지 않으므로 건드리지 않는다.
    pub fn delete(
        &self,
        id: &AccountId,
        discard: &mut dyn FnMut(&Path) -> Result<(), DiscardError>,
    ) -> Result<Deleted, DeleteError> {
        let lock = self.lock_store().map_err(DeleteError::Store)?;
        let meta = self.read_meta(&lock).map_err(DeleteError::Store)?;
        if !meta.has(id) {
            return Err(DeleteError::Missing);
        }
        if meta.default == DefaultAccount::Account(id.clone()) {
            return Err(DeleteError::DefaultBlocked);
        }
        let mut next = meta;
        next.rows.retain(|(row, _)| row != id);
        let home = self.home_path(id);
        match self.write_meta(&lock, &next) {
            Written::Ok => {}
            Written::NotReplaced(e) => {
                return Err(DeleteError::Store(StoreError::NotReplaced {
                    path: self.meta_path(),
                    message: e.to_string(),
                }));
            }
            Written::Unknown(_) => {
                let synced = self
                    .faults
                    .fail(Point::MetaSyncRetry)
                    .and_then(|()| fsio::sync_dir(&self.root));
                let gone =
                    synced.is_ok() && matches!(self.reread_meta(&lock), Ok(meta) if !meta.has(id));
                if !gone {
                    return Err(DeleteError::OutcomeUnknown { home });
                }
            }
        }
        let cleanup = self.reclaim_home(id, discard);
        drop(lock);
        Ok(Deleted { cleanup })
    }

    /// 행이 없는(또는 막 지운) 계정의 홈을 회수한다. 저장소 잠금 아래에서 부른다.
    /// 홈 잠금 → 실제 폴더 확인 → `discard` → 삭제 순서다.
    pub(crate) fn reclaim_home(
        &self,
        id: &AccountId,
        discard: &mut dyn FnMut(&Path) -> Result<(), DiscardError>,
    ) -> Cleanup {
        let home = self.home_path(id);
        let guard = match self.lock_home(id) {
            Ok(guard) => guard,
            Err(e) => {
                tracing::warn!("accounts: could not lock {}: {e}", home.display());
                return Cleanup::Pending {
                    reason: CleanupReason::RemoveDir,
                    left: vec![home],
                };
            }
        };
        let cleanup = self.reclaim_locked(&guard, discard);
        drop(guard);
        cleanup
    }

    /// 홈 잠금을 쥔 채 홈을 회수한다.
    pub(crate) fn reclaim_locked(
        &self,
        guard: &HomeLock,
        discard: &mut dyn FnMut(&Path) -> Result<(), DiscardError>,
    ) -> Cleanup {
        let home = guard.home().to_path_buf();
        // 시험이 회수 도중에 다른 호출을 걸어 둘 자리.
        let _ = self.faults.fail(Point::InReclaim);
        match std::fs::symlink_metadata(&home) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.forget_share_roots(guard.id());
                return Cleanup::Complete;
            }
            Ok(m) if !fsio::is_link(&m) && m.is_dir() => {}
            Ok(_) => {
                tracing::warn!(
                    "accounts: {} is not a directory; left in place",
                    home.display()
                );
                return Cleanup::Pending {
                    reason: CleanupReason::RemoveDir,
                    left: vec![home],
                };
            }
            Err(e) => {
                tracing::warn!("accounts: could not inspect {}: {e}", home.display());
                return Cleanup::Pending {
                    reason: CleanupReason::RemoveDir,
                    left: vec![home],
                };
            }
        }
        if let Err(e) = discard(&home) {
            tracing::warn!(
                "accounts: credential cleanup for {} failed: {:?}",
                home.display(),
                e.kind
            );
            return Cleanup::Pending {
                reason: CleanupReason::Discard,
                left: vec![home],
            };
        }
        let removed = self
            .faults
            .fail(Point::RemoveHome)
            .and_then(|()| std::fs::remove_dir_all(&home));
        match removed {
            Ok(()) => {
                self.forget_share_roots(guard.id());
                Cleanup::Complete
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.forget_share_roots(guard.id());
                Cleanup::Complete
            }
            Err(e) => {
                tracing::warn!("accounts: could not remove {}: {e}", home.display());
                Cleanup::Pending {
                    reason: CleanupReason::RemoveDir,
                    left: vec![home],
                }
            }
        }
    }
}
