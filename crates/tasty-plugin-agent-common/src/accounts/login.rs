//! 로그인 작업: 계정 추가와 재인증의 확정 순서, 작업 표지.
//!
//! 추가는 최종 경로 예약 방식이다. 새 ID의 홈 `<id>/`를 먼저 만들고 그 경로에서 로그인한다
//! (로그인 뒤 홈을 옮기지 않으므로 홈 경로에 묶인 자격 증명 항목을 옮기다 잃지 않는다).
//! 성공하면 (ii) 홈 잠금 아래 공유 링크 구성과 제품의 `prepare` → (iii) 저장소 잠금 아래 행 게시 →
//! `Done`이다. 목록은 행만 읽으므로 (iii) 전의 홈은 목록에 없다.
//!
//! 재인증은 `.staging/<job>/`에서 로그인하고, 성공한 뒤에만 인증 항목을 임시 이름으로 모두
//! 준비한 다음 교체한다. 준비가 하나라도 실패하면 기존 인증은 하나도 바뀌지 않는다.
//!
//! 작업마다 내용 파일 `.jobs/<job>.json`(자원 경로, 생성 단계. 비밀 없음)과 잠금 파일
//! `.jobs/<job>.lock`(작업 동안 잡음)을 둔다. 둘 다 저장소 잠금 아래에서 만들고 지우며,
//! 자원은 내용 파일을 쓴 뒤에만 만든다. 복구([`super::recover`])는 이 표지로 살아 있는 작업을 가린다.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::faults::Point;
use super::fsio::{self, Target, Written};
use super::model::{
    AccountId, AddError, Cleanup, DiscardError, FailReason, JobId, LoginOutcome, LoginState, Step,
    is_account_id, normalize_name,
};
use super::paths::{PathRejected, RejectWhy, checked_rel, home_local_path};
use super::share::{HomeKind, ShareReport, ShareSpec};
use super::store::{AccountStore, HomeLock, JOBS_DIR, NAMES_DIR, STAGING_DIR, StoreLock};

/// 작업 내용 파일 판.
const MARKER_VERSION: u32 = 1;

/// 로그인 자식의 식별값(비밀 없음). 해석은 제품의 `login_alive` 콜백 몫이다.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessMark {
    pub pid: u32,
    pub pgid: Option<u32>,
    /// Windows Job Object에 넣었는가.
    pub job: bool,
}

/// 로그인 자식 생성 단계. 자식이 있을 수 있는 작업은 디스크에 `Pending`이나 `Attached`로 적혀 있다.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum SpawnState {
    NotStarted,
    Pending,
    Attached { mark: ProcessMark },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum JobKind {
    Add,
    Reauth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Login,
    Preparing,
    Replacing,
}

/// 작업 내용 파일 형식. 경로는 저장소 뿌리 기준 이름만 적는다.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct JobRecord {
    pub(crate) version: u32,
    pub(crate) kind: JobKind,
    /// 계정 ID. 추가면 새 홈, 재인증이면 대상 계정이다.
    pub(crate) account: String,
    /// 이름 예약 파일 이름(추가만).
    pub(crate) name_file: Option<String>,
    /// `.staging/<job>`을 쓰는가(재인증만).
    pub(crate) staging: bool,
    pub(crate) spawn: SpawnState,
    pub(crate) phase: Phase,
    /// 재인증 임시 파일(계정 홈 기준 상대 경로). 옮기기 전에 적는다.
    pub(crate) reauth_temps: Vec<String>,
    /// 재인증 준비가 계정 홈에 새로 만들 상위 폴더(계정 홈 기준 상대 경로, 얕은 것부터). 만들기 전에
    /// 적는다. 복구는 비어 있는 것만 깊은 것부터 지운다.
    #[serde(default)]
    pub(crate) reauth_dirs: Vec<String>,
}

impl JobRecord {
    /// 작업 종류와 맞는 내용인가. 복구는 이것을 지난 표지만 자원 회수의 근거로 쓴다(형식만 맞는 손상
    /// 표지가 계정의 인증 파일 같은 다른 경로를 가리키지 못하게).
    ///
    /// 추가: 스테이징·임시 파일 없음, 단계 `Login`, 이름 예약은 SHA-256 16진 이름.
    /// 재인증: 스테이징 있음, 이름 예약 없음, 임시 파일은 모두 이 작업의 [`temp_rel`] 이름이고
    /// `Login` 단계에는 없다.
    pub(crate) fn consistent(&self, job_id: &JobId) -> bool {
        if !is_account_id(&self.account) {
            return false;
        }
        match self.kind {
            JobKind::Add => {
                !self.staging
                    && self.reauth_temps.is_empty()
                    && self.reauth_dirs.is_empty()
                    && self.phase == Phase::Login
                    && self.name_file.as_deref().is_some_and(is_name_file)
            }
            JobKind::Reauth => {
                let suffix = format!(".{job_id}.reauth-tmp");
                self.staging
                    && self.name_file.is_none()
                    && (self.phase != Phase::Login
                        || (self.reauth_temps.is_empty() && self.reauth_dirs.is_empty()))
                    && self.reauth_temps.iter().all(|temp| {
                        temp.strip_suffix(&suffix)
                            .is_some_and(|rel| checked_rel(rel).is_ok())
                    })
                    && self.reauth_dirs.iter().all(|dir| checked_rel(dir).is_ok())
            }
        }
    }
}

/// 이름 예약 파일 이름 형식(SHA-256 16진 소문자 64자)인가.
fn is_name_file(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// 작업 표지 핸들. 잠금 파일을 잡고 있다. 놓으면(프로세스가 죽은 것과 같다) 표지 파일은 남는다.
pub(crate) struct Marker {
    job_id: JobId,
    _lock: File,
}

/// 진행 중인 계정 추가. 확정과 정리가 쓰는 값은 시작 때 고정하고 읽기만 열어 둔다(호출자가 바꾼
/// ID·이름·홈으로 게시하거나 지우지 않게).
///
/// ```compile_fail
/// fn retarget(job: &mut tasty_plugin_agent_common::accounts::AddJob) {
///     job.home = std::path::PathBuf::from("/elsewhere");
/// }
/// ```
pub struct AddJob {
    job_id: JobId,
    /// 새 계정 ID.
    id: AccountId,
    /// 로그인할 계정 홈(최종 경로).
    home: PathBuf,
    /// 정규화한 표시 이름.
    name: String,
    key: String,
    name_file: String,
    marker: Marker,
}

impl AddJob {
    pub fn job_id(&self) -> &JobId {
        &self.job_id
    }

    /// 새 계정 ID.
    pub fn id(&self) -> &AccountId {
        &self.id
    }

    /// 로그인할 계정 홈(최종 경로).
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// 정규화한 표시 이름.
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// 진행 중인 재인증. [`AddJob`]과 같이 값은 읽기만 열어 둔다.
///
/// ```compile_fail
/// fn retarget(job: &mut tasty_plugin_agent_common::accounts::ReauthJob) {
///     job.staging = std::path::PathBuf::from("/elsewhere");
/// }
/// ```
pub struct ReauthJob {
    job_id: JobId,
    id: AccountId,
    home: PathBuf,
    /// 로그인할 스테이징 홈.
    staging: PathBuf,
    items: Vec<String>,
    marker: Marker,
}

impl ReauthJob {
    pub fn job_id(&self) -> &JobId {
        &self.job_id
    }

    pub fn id(&self) -> &AccountId {
        &self.id
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    /// 로그인할 스테이징 홈.
    pub fn staging(&self) -> &Path {
        &self.staging
    }
}

/// 재인증의 인증 저장 방식.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReauthStore {
    /// 파일 저장. `items`는 인증 저장분 항목(계정 홈 기준 상대 경로)이다.
    File { items: Vec<String> },
    /// OS 키 저장소. 이 확정 순서로는 지원하지 않는다.
    KeyStore,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BeginError {
    Add(AddError),
    Failed(FailReason),
}

/// 계정 추가 확정의 성공값. 로그인이 만든 항목과 공유 루트가 겹치면 `share`에 `Conflict`가 실린다
/// (그 항목은 그 계정 홈 고유로 남는다).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddDone {
    pub id: AccountId,
    pub share: ShareReport,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddEnd {
    Done(AddDone),
    Cancelled,
    Failed(FailReason),
}

impl AddEnd {
    pub fn state(&self) -> LoginState {
        match self {
            AddEnd::Done(_) => LoginState::Done,
            AddEnd::Cancelled => LoginState::Cancelled,
            AddEnd::Failed(reason) => LoginState::Failed(reason.clone()),
        }
    }
}

/// 제품 콜백의 오류에서 OS 오류 번호나 종류만 남긴다. 콜백이 만든 자유 문자열(CLI 출력 등)은
/// 실패값에 싣지 않는다.
fn os_error_only(err: &std::io::Error) -> std::io::Error {
    match err.raw_os_error() {
        Some(code) => std::io::Error::from_raw_os_error(code),
        None => std::io::Error::from(err.kind()),
    }
}

fn name_file_of(key: &str) -> String {
    Sha256::digest(key.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `rel`의 마지막 조각 뒤에 붙인 임시 이름.
fn temp_rel(rel: &str, job_id: &JobId) -> String {
    format!("{rel}.{job_id}.reauth-tmp")
}

impl AccountStore {
    pub(crate) fn marker_json(&self, job_id: &JobId) -> PathBuf {
        self.sub(JOBS_DIR).join(format!("{job_id}.json"))
    }

    pub(crate) fn marker_lock(&self, job_id: &JobId) -> PathBuf {
        self.sub(JOBS_DIR).join(format!("{job_id}.lock"))
    }

    pub(crate) fn name_path(&self, name_file: &str) -> PathBuf {
        self.sub(NAMES_DIR).join(name_file)
    }

    pub(crate) fn staging_path(&self, job_id: &JobId) -> PathBuf {
        self.sub(STAGING_DIR).join(job_id.as_str())
    }

    /// 작업 내용 파일을 원자적으로 쓴다. 결과 불명도 실패로 돌려준다.
    fn write_marker(&self, job_id: &JobId, record: &JobRecord) -> Result<(), FailReason> {
        let path = self.marker_json(job_id);
        let bytes = serde_json::to_vec(record).unwrap_or_default();
        match fsio::write_atomic(&self.faults, Target::Marker, &path, &bytes) {
            Written::Ok => Ok(()),
            Written::NotReplaced(e) => Err(FailReason::io(Step::WriteMarker, path, &e)),
            Written::Unknown(e) => Err(FailReason::io(Step::SyncDir, path, &e)),
        }
    }

    /// 작업 내용 파일을 읽는다. 없으면 `None`, 형식이 다르면 `InvalidData`.
    pub(crate) fn read_marker(&self, job_id: &JobId) -> std::io::Result<Option<JobRecord>> {
        let Some(bytes) = fsio::read_bounded(&self.marker_json(job_id))? else {
            return Ok(None);
        };
        let record: JobRecord = serde_json::from_slice(&bytes)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        if record.version != MARKER_VERSION {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "unknown marker version",
            ));
        }
        Ok(Some(record))
    }

    /// 표지를 만든다: 내용 파일 → 잠금 파일 잠금. 저장소 잠금 아래에서 부른다.
    fn create_marker(
        &self,
        _lock: &StoreLock,
        job_id: &JobId,
        record: &JobRecord,
    ) -> Result<Marker, FailReason> {
        let jobs = self.sub(JOBS_DIR);
        fsio::private_dir(&jobs).map_err(|e| FailReason::io(Step::CreateDir, &jobs, &e))?;
        let json = self.marker_json(job_id);
        if let Err(reason) = self.write_marker(job_id, record) {
            fsio::remove_quietly(&json);
            return Err(reason);
        }
        if self.faults.crash(Point::AfterMarkerWrite) {
            return Err(FailReason::crashed());
        }
        let lock_path = self.marker_lock(job_id);
        match self
            .faults
            .fail(Point::MarkerLock)
            .and_then(|()| fsio::lock_file(&lock_path))
        {
            Ok(file) => Ok(Marker {
                job_id: job_id.clone(),
                _lock: file,
            }),
            Err(e) => {
                fsio::remove_quietly(&json);
                fsio::remove_quietly(&lock_path);
                Err(FailReason::io(Step::Lock, lock_path, &e))
            }
        }
    }

    /// 표지를 푼다: 내용 파일 삭제 → 잠금 닫기 → 잠금 파일 삭제. 저장소 잠금 아래에서 부른다.
    fn release_marker(&self, _lock: &StoreLock, marker: Marker) {
        let json = self.marker_json(&marker.job_id);
        let lock_path = self.marker_lock(&marker.job_id);
        if let Err(e) = std::fs::remove_file(&json)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            // 내용 파일이 남으면 주인 없는 작업으로 두고 복구가 정리한다.
            tracing::warn!("accounts: could not remove {}: {e}", json.display());
            drop(marker);
            return;
        }
        if self.faults.crash(Point::ReleaseAfterJson) {
            drop(marker);
            return;
        }
        drop(marker);
        fsio::remove_quietly(&lock_path);
    }

    /// 표지 파일은 남기고 잠금만 닫는다(주인 없는 작업으로 둬 다음 복구가 다시 정리한다).
    fn abandon_marker(marker: Marker) {
        drop(marker);
    }

    /// 자기 이름 예약을 지운다. 내용이 자기 작업일 때만.
    fn remove_own_reservation(&self, name_file: &str, job_id: &JobId) -> std::io::Result<()> {
        let path = self.name_path(name_file);
        match fsio::read_bounded(&path)? {
            Some(bytes) if bytes == job_id.as_str().as_bytes() => {
                match std::fs::remove_file(&path) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(e),
                }
            }
            _ => Ok(()),
        }
    }

    /// 이름을 예약한다. 남은 예약의 작업 표지가 없으면 넘겨받는다.
    fn reserve_name(&self, name_file: &str, job_id: &JobId) -> Result<(), BeginError> {
        let names = self.sub(NAMES_DIR);
        fsio::private_dir(&names)
            .map_err(|e| BeginError::Failed(FailReason::io(Step::CreateDir, &names, &e)))?;
        let path = self.name_path(name_file);
        let io = |e: std::io::Error| BeginError::Failed(FailReason::io(Step::Reserve, &path, &e));
        self.faults.fail(Point::Reserve).map_err(io)?;
        if fsio::create_exclusive(&path, job_id.as_str().as_bytes()).map_err(io)? {
            return Ok(());
        }
        let owner = fsio::read_bounded(&path)
            .ok()
            .flatten()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .and_then(|s| JobId::parse(&s));
        let Some(owner) = owner else {
            return Err(BeginError::Add(AddError::NameDuplicate));
        };
        // 조회 오류를 표지 없음으로 읽으면 살아 있는 작업의 예약을 빼앗는다.
        let has_marker = fsio::present(&self.marker_json(&owner)).map_err(io)?
            || fsio::present(&self.marker_lock(&owner)).map_err(io)?;
        if has_marker {
            return Err(BeginError::Add(AddError::NameDuplicate));
        }
        // 주인이 끝났고 예약만 남았다(행 이름 검사는 이미 지났다).
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io(e)),
        }
        if fsio::create_exclusive(&path, job_id.as_str().as_bytes()).map_err(io)? {
            Ok(())
        } else {
            Err(BeginError::Add(AddError::NameDuplicate))
        }
    }

    /// 계정 추가를 시작한다. 새 ID의 홈을 만들어 돌려준다. 제품은 그 홈에서 로그인한다.
    pub fn begin_add(&self, name: &str) -> Result<AddJob, BeginError> {
        let (display, key) = normalize_name(name).map_err(BeginError::Add)?;
        let failed = |e: super::model::StoreError| BeginError::Failed(e.into());
        let lock = self.lock_store().map_err(failed)?;
        let meta = self.read_meta(&lock).map_err(failed)?;
        if meta.has_name_key(&key) {
            return Err(BeginError::Add(AddError::NameDuplicate));
        }
        let random =
            |e: std::io::Error| BeginError::Failed(FailReason::io(Step::Random, self.root(), &e));
        let job_id = JobId::generate().map_err(random)?;
        let mut id = AccountId::generate().map_err(random)?;
        while std::fs::symlink_metadata(self.home_path(&id)).is_ok() {
            id = AccountId::generate().map_err(random)?;
        }
        let name_file = name_file_of(&key);
        let record = JobRecord {
            version: MARKER_VERSION,
            kind: JobKind::Add,
            account: id.as_str().to_owned(),
            name_file: Some(name_file.clone()),
            staging: false,
            spawn: SpawnState::NotStarted,
            phase: Phase::Login,
            reauth_temps: Vec::new(),
            reauth_dirs: Vec::new(),
        };
        let marker = self
            .create_marker(&lock, &job_id, &record)
            .map_err(BeginError::Failed)?;
        if let Err(e) = self.reserve_name(&name_file, &job_id) {
            self.release_marker(&lock, marker);
            return Err(e);
        }
        let home = self.home_path(&id);
        if let Err(e) = self
            .faults
            .fail(Point::CreateHome)
            .and_then(|()| fsio::private_dir_new(&home))
        {
            if let Err(err) = self.remove_own_reservation(&name_file, &job_id) {
                tracing::warn!("accounts: could not remove a name reservation: {err}");
            }
            self.release_marker(&lock, marker);
            return Err(BeginError::Failed(FailReason::io(
                Step::CreateHome,
                home,
                &e,
            )));
        }
        drop(lock);
        Ok(AddJob {
            job_id,
            id,
            home,
            name: display,
            key,
            name_file,
            marker,
        })
    }

    /// 로그인 자식을 띄우기 전에 부른다. 실패하면 자식을 띄우지 않는다.
    pub fn mark_spawning(&self, job_id: &JobId) -> Result<(), FailReason> {
        self.set_spawn(job_id, SpawnState::Pending)
    }

    /// 로그인 자식을 띄우고 결속(Windows Job Object 등록 포함)까지 마친 뒤 부른다.
    pub fn attach_login_process(
        &self,
        job_id: &JobId,
        mark: ProcessMark,
    ) -> Result<(), FailReason> {
        self.set_spawn(job_id, SpawnState::Attached { mark })
    }

    fn set_spawn(&self, job_id: &JobId, spawn: SpawnState) -> Result<(), FailReason> {
        let lock = self.lock_store().map_err(FailReason::from)?;
        let path = self.marker_json(job_id);
        let old = match self.read_marker(job_id) {
            Ok(Some(record)) => record,
            Ok(None) => {
                return Err(FailReason::io(
                    Step::ReadMarker,
                    path,
                    &std::io::Error::from(std::io::ErrorKind::NotFound),
                ));
            }
            Err(e) => return Err(FailReason::io(Step::ReadMarker, path, &e)),
        };
        let mut next = old.clone();
        next.spawn = spawn;
        let result = self.write_marker(job_id, &next);
        if result.is_err() {
            // 교체됐을 수 있다. 이전 단계로 되돌려 자식 없는 작업이 `Pending`으로 남지 않게 한다.
            let _restored = self.write_marker(job_id, &old);
        }
        drop(lock);
        result
    }

    /// 계정 추가를 끝낸다. 제품은 로그인 자식이 끝난 뒤 부른다.
    ///
    /// 성공이면 (ii) 홈 잠금 아래 공유 링크 구성과 `prepare`(계정 홈 안의 링크가 아닌 경로에만 쓴다.
    /// [`home_local_path`]를 거친다) → (iii) 저장소 잠금 아래 이름 재검사와 행 게시 → `Done`.
    /// 취소·실패·(ii)/(iii) 실패면 `discard` 뒤 홈을 회수하고 예약을 푼다. 목록은 그대로다.
    pub fn finish_add(
        &self,
        job: AddJob,
        outcome: LoginOutcome,
        root: &Path,
        spec: &ShareSpec,
        prepare: &mut dyn FnMut(&Path, &ShareReport) -> std::io::Result<()>,
        discard: &mut dyn FnMut(&Path) -> Result<(), DiscardError>,
    ) -> AddEnd {
        match outcome {
            LoginOutcome::Success => {}
            LoginOutcome::Cancelled => return self.abort_add(job, AddEnd::Cancelled, discard),
            LoginOutcome::Failed(f) => {
                return self.abort_add(job, AddEnd::Failed(FailReason::LoginFailed(f)), discard);
            }
        }

        // (ii) 홈 준비. 링크 구성과 prepare를 한 홈 잠금 아래에서 한다.
        let share = {
            let guard = match self.lock_home(&job.id) {
                Ok(guard) => guard,
                Err(e) => {
                    let reason = FailReason::io(Step::Lock, &job.home, &e);
                    return self.abort_add(job, AddEnd::Failed(reason), discard);
                }
            };
            let ready = match self.share_locked(&guard, root, spec, HomeKind::New) {
                Ok(ready) => ready,
                Err(e) => {
                    drop(guard);
                    return self.abort_add(job, AddEnd::Failed(FailReason::Share(e)), discard);
                }
            };
            let _ = self.faults.fail(Point::BeforePrepare);
            if let Err(e) = prepare(&job.home, &ready.report) {
                drop(guard);
                let reason = FailReason::io(Step::Prepare, &job.home, &os_error_only(&e));
                return self.abort_add(job, AddEnd::Failed(reason), discard);
            }
            drop(guard);
            ready.report
        };

        // (iii) 행 게시.
        let lock = match self.lock_store() {
            Ok(lock) => lock,
            Err(e) => return self.abort_add(job, AddEnd::Failed(e.into()), discard),
        };
        let meta = match self.read_meta(&lock) {
            Ok(meta) => meta,
            Err(e) => return self.abort_add_locked(&lock, job, AddEnd::Failed(e.into()), discard),
        };
        // 시험이 경합을 겹쳐 둘 자리.
        let _ = self.faults.fail(Point::AfterMetaRead);
        if meta.has_name_key(&job.key) {
            return self.abort_add_locked(
                &lock,
                job,
                AddEnd::Failed(FailReason::NameDuplicate),
                discard,
            );
        }
        let mut next = meta;
        next.rows.push((job.id.clone(), job.name.clone()));
        let meta_path = self.meta_path();
        match self.write_meta(&lock, &next) {
            Written::Ok => {}
            Written::NotReplaced(e) => {
                let reason = FailReason::io(Step::WriteMeta, meta_path, &e);
                return self.abort_add_locked(&lock, job, AddEnd::Failed(reason), discard);
            }
            Written::Unknown(e) => match self.reread_meta(&lock) {
                Ok(meta) if meta.has(&job.id) => {}
                Ok(_) => {
                    let reason = FailReason::io(Step::SyncDir, meta_path, &e);
                    return self.abort_add_locked(&lock, job, AddEnd::Failed(reason), discard);
                }
                Err(_) => {
                    // 행이 있는지 모른다. 홈과 예약을 남기고 표지만 푼다. 다음 복구가 판정한다.
                    let home = job.home.clone();
                    self.release_marker(&lock, job.marker);
                    return AddEnd::Failed(FailReason::OutcomeUnknown { home });
                }
            },
        }
        if self.faults.crash(Point::AfterPublish) {
            return AddEnd::Failed(FailReason::crashed());
        }
        let done = AddEnd::Done(AddDone {
            id: job.id.clone(),
            share,
        });
        let removed = self
            .faults
            .fail(Point::ReserveRemove)
            .and_then(|()| self.remove_own_reservation(&job.name_file, &job.job_id));
        if let Err(e) = removed {
            // 행은 게시됐다. 표지를 남겨 다음 복구가 예약을 지우게 한다.
            tracing::warn!("accounts: could not remove a name reservation: {e}");
            Self::abandon_marker(job.marker);
            return done;
        }
        self.release_marker(&lock, job.marker);
        done
    }

    fn abort_add(
        &self,
        job: AddJob,
        end: AddEnd,
        discard: &mut dyn FnMut(&Path) -> Result<(), DiscardError>,
    ) -> AddEnd {
        match self.lock_store() {
            Ok(lock) => self.abort_add_locked(&lock, job, end, discard),
            Err(e) => {
                // 정리할 수 없다. 표지를 남겨 다음 복구가 회수하게 한다.
                Self::abandon_marker(job.marker);
                AddEnd::Failed(e.into())
            }
        }
    }

    /// 행이 게시되지 않은 새 홈을 회수하고 예약과 표지를 푼다. 저장소 잠금 → 홈 잠금 순서다.
    fn abort_add_locked(
        &self,
        lock: &StoreLock,
        job: AddJob,
        end: AddEnd,
        discard: &mut dyn FnMut(&Path) -> Result<(), DiscardError>,
    ) -> AddEnd {
        let cleanup = self.reclaim_home(&job.id, discard);
        if let Err(e) = self.remove_own_reservation(&job.name_file, &job.job_id) {
            tracing::warn!("accounts: could not remove a name reservation: {e}");
        }
        self.release_marker(lock, job.marker);
        match cleanup {
            Cleanup::Complete => end,
            Cleanup::Pending { reason, left } => {
                AddEnd::Failed(FailReason::CleanupFailed { reason, left })
            }
        }
    }

    /// 재인증을 시작한다. 제품은 돌려받은 스테이징 홈에서 로그인한다.
    pub fn begin_reauth(
        &self,
        id: &AccountId,
        store: &ReauthStore,
    ) -> Result<ReauthJob, FailReason> {
        let items = match store {
            ReauthStore::KeyStore => return Err(FailReason::Unsupported),
            ReauthStore::File { items } => items,
        };
        if items.is_empty() {
            return Err(FailReason::PathRejected(PathRejected::new(
                "",
                RejectWhy::NoItems,
            )));
        }
        for item in items {
            checked_rel(item).map_err(FailReason::PathRejected)?;
        }
        let lock = self.lock_store().map_err(FailReason::from)?;
        let meta = self.read_meta(&lock).map_err(FailReason::from)?;
        if !meta.has(id) {
            return Err(FailReason::AccountMissing);
        }
        let job_id =
            JobId::generate().map_err(|e| FailReason::io(Step::Random, self.root(), &e))?;
        let record = JobRecord {
            version: MARKER_VERSION,
            kind: JobKind::Reauth,
            account: id.as_str().to_owned(),
            name_file: None,
            staging: true,
            spawn: SpawnState::NotStarted,
            phase: Phase::Login,
            reauth_temps: Vec::new(),
            reauth_dirs: Vec::new(),
        };
        let marker = self.create_marker(&lock, &job_id, &record)?;
        let staging = self.staging_path(&job_id);
        let created = self
            .faults
            .fail(Point::CreateStaging)
            .and_then(|()| fsio::private_dir(&self.sub(STAGING_DIR)))
            .and_then(|()| fsio::private_dir_new(&staging));
        if let Err(e) = created {
            self.release_marker(&lock, marker);
            return Err(FailReason::io(Step::CreateStaging, staging, &e));
        }
        drop(lock);
        Ok(ReauthJob {
            job_id,
            id: id.clone(),
            home: self.home_path(id),
            staging,
            items: items.clone(),
            marker,
        })
    }

    /// 재인증을 끝낸다. 성공이면 인증 항목만 바꾸고, 그 밖의 결과는 기존 인증을 그대로 둔다.
    pub fn finish_reauth(&self, job: ReauthJob, outcome: LoginOutcome) -> LoginState {
        let end = match outcome {
            LoginOutcome::Success => None,
            LoginOutcome::Cancelled => Some(LoginState::Cancelled),
            LoginOutcome::Failed(f) => Some(LoginState::Failed(FailReason::LoginFailed(f))),
        };
        let lock = match self.lock_store() {
            Ok(lock) => lock,
            Err(e) => {
                Self::abandon_marker(job.marker);
                return LoginState::Failed(e.into());
            }
        };
        if let Some(end) = end {
            return self.end_reauth(&lock, job, end);
        }
        // 저장소 잠금 → 홈 잠금. 경로 검사부터 교체까지 공유 점검이 홈에 링크를 만들지 못하게 한다.
        let guard = match self.lock_home(&job.id) {
            Ok(guard) => guard,
            Err(e) => {
                let reason = FailReason::io(Step::Lock, &job.home, &e);
                return self.end_reauth(&lock, job, LoginState::Failed(reason));
            }
        };
        let replaced = self.replace_auth(&lock, &guard, &job);
        drop(guard);
        match replaced {
            Ok(state) => self.end_reauth(&lock, job, state),
            Err(Abort::Clean(reason)) => self.end_reauth(&lock, job, LoginState::Failed(reason)),
            Err(Abort::KeepMarker(reason)) => {
                self.remove_staging(&job.staging);
                Self::abandon_marker(job.marker);
                LoginState::Failed(reason)
            }
            Err(Abort::Crashed) => LoginState::Failed(FailReason::crashed()),
        }
    }

    fn remove_staging(&self, staging: &Path) {
        match std::fs::remove_dir_all(staging) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!("accounts: could not remove {}: {e}", staging.display()),
        }
    }

    fn end_reauth(&self, lock: &StoreLock, job: ReauthJob, state: LoginState) -> LoginState {
        self.remove_staging(&job.staging);
        self.release_marker(lock, job.marker);
        state
    }

    /// 재인증 확정: 행 확인 → 경로 검증 → 준비(임시 이름으로 모두 옮김) → 교체. 저장소 잠금과 그
    /// 계정의 홈 잠금 아래에서 부른다.
    fn replace_auth(
        &self,
        lock: &StoreLock,
        _home: &HomeLock,
        job: &ReauthJob,
    ) -> Result<LoginState, Abort> {
        let meta = self.read_meta(lock).map_err(|e| Abort::Clean(e.into()))?;
        if !meta.has(&job.id) {
            return Err(Abort::Clean(FailReason::AccountMissing));
        }
        // (b) 경로 검증. 교체 대상의 없는 상위 폴더도 여기서 정한다(홈 잠금 아래라 그대로다).
        let mut plan = Vec::with_capacity(job.items.len());
        let mut new_dirs: Vec<String> = Vec::new();
        for item in &job.items {
            let rejected =
                |why| Abort::Clean(FailReason::PathRejected(PathRejected::new(item, why)));
            let src = home_local_path(&job.staging, item)
                .map_err(|r| Abort::Clean(FailReason::PathRejected(r)))?;
            match std::fs::symlink_metadata(&src) {
                Ok(m) if m.is_file() && !fsio::is_link(&m) => {}
                Ok(_) => return Err(rejected(RejectWhy::NotFile { at: src })),
                Err(e) => {
                    return Err(rejected(RejectWhy::Io {
                        message: e.to_string(),
                        at: src,
                    }));
                }
            }
            let dst = home_local_path(&job.home, item)
                .map_err(|r| Abort::Clean(FailReason::PathRejected(r)))?;
            match std::fs::symlink_metadata(&dst) {
                Ok(m) if m.is_file() && !fsio::is_link(&m) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Ok(_) => return Err(rejected(RejectWhy::NotFile { at: dst })),
                Err(e) => {
                    return Err(rejected(RejectWhy::Io {
                        message: e.to_string(),
                        at: dst,
                    }));
                }
            }
            missing_parents(&job.home, item, &mut new_dirs).map_err(Abort::Clean)?;
            let tmp_rel = temp_rel(item, &job.job_id);
            let tmp = home_local_path(&job.home, &tmp_rel)
                .map_err(|r| Abort::Clean(FailReason::PathRejected(r)))?;
            plan.push((item.clone(), src, dst, tmp_rel, tmp));
        }
        // 시험이 공유 점검을 겹쳐 둘 자리.
        let _ = self.faults.fail(Point::AfterReauthCheck);

        // (c) 준비. 옮기기 전에 임시 파일과 새로 만들 상위 폴더 목록을 표지에 적는다(중단되면 복구가
        // 그 목록으로 회수한다).
        let mut record = self.read_job_record(&job.job_id)?;
        record.phase = Phase::Preparing;
        record.reauth_temps = plan.iter().map(|p| p.3.clone()).collect();
        record.reauth_dirs = new_dirs.clone();
        self.write_marker(&job.job_id, &record)
            .map_err(Abort::Clean)?;
        let mut prepared: Vec<PathBuf> = Vec::new();
        // 준비가 기존 홈에 새로 만든 상위 폴더. 교체 전 실패면 비어 있는 것만 되돌린다.
        let mut made_dirs: Vec<PathBuf> = Vec::new();
        for dir in new_dirs.iter().map(|rel| job.home.join(rel)) {
            match std::fs::create_dir(&dir) {
                Ok(()) => made_dirs.push(dir),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => {
                    remove_empty_dirs(&made_dirs);
                    return Err(Abort::Clean(FailReason::io(Step::PrepareTemp, dir, &e)));
                }
            }
        }
        for (_, src, _, _, tmp) in &plan {
            let moved = self.faults.fail(Point::PrepareItem).and_then(|()| {
                std::fs::rename(src, tmp)?;
                prepared.push(tmp.clone());
                // Windows의 FlushFileBuffers는 쓰기 권한이 있는 핸들이 필요하다. Unix는 읽기 전용
                // 핸들로도 동기화되므로 권한이 0400인 인증 파일도 그대로 연다.
                OpenOptions::new()
                    .read(true)
                    .write(cfg!(windows))
                    .open(tmp)?
                    .sync_all()
            });
            if let Err(e) = moved {
                let abort =
                    self.undo_prepare(&prepared, FailReason::io(Step::PrepareTemp, tmp, &e));
                remove_empty_dirs(&made_dirs);
                return Err(abort);
            }
            if self.faults.crash(Point::AfterPrepareItem) {
                return Err(Abort::Crashed);
            }
        }

        // (d) 교체.
        record.phase = Phase::Replacing;
        if let Err(reason) = self.write_marker(&job.job_id, &record) {
            let abort = self.undo_prepare(&prepared, reason);
            remove_empty_dirs(&made_dirs);
            return Err(abort);
        }
        for (index, (_, _, dst, _, tmp)) in plan.iter().enumerate() {
            let replaced = self
                .faults
                .fail(Point::ReplaceItem)
                .and_then(|()| std::fs::rename(tmp, dst));
            if replaced.is_err() {
                let replaced: Vec<String> = plan[..index].iter().map(|p| p.0.clone()).collect();
                let failed: Vec<String> = plan[index..].iter().map(|p| p.0.clone()).collect();
                let left: Vec<PathBuf> = plan[index..].iter().map(|p| p.4.clone()).collect();
                let reason = FailReason::PartialReplace { replaced, failed };
                let abort = self.undo_prepare(&left, reason);
                // 이미 바뀐 항목이 든 폴더는 비어 있지 않아 남는다.
                remove_empty_dirs(&made_dirs);
                return Err(abort);
            }
            if self.faults.crash(Point::AfterReplaceItem) {
                return Err(Abort::Crashed);
            }
        }
        let mut dirs: Vec<&Path> = plan.iter().filter_map(|p| p.2.parent()).collect();
        dirs.sort();
        dirs.dedup();
        for dir in dirs {
            if let Err(e) = fsio::sync_dir(dir) {
                return Ok(LoginState::Failed(FailReason::io(Step::SyncDir, dir, &e)));
            }
        }
        Ok(LoginState::Done)
    }

    fn read_job_record(&self, job_id: &JobId) -> Result<JobRecord, Abort> {
        let path = self.marker_json(job_id);
        match self.read_marker(job_id) {
            Ok(Some(record)) => Ok(record),
            Ok(None) => Err(Abort::Clean(FailReason::io(
                Step::ReadMarker,
                path,
                &std::io::Error::from(std::io::ErrorKind::NotFound),
            ))),
            Err(e) => Err(Abort::Clean(FailReason::io(Step::ReadMarker, path, &e))),
        }
    }

    /// 준비한 임시 파일을 지운다. 하나라도 남으면 표지를 남겨 복구가 다시 지우게 한다.
    fn undo_prepare(&self, temps: &[PathBuf], reason: FailReason) -> Abort {
        let mut left = Vec::new();
        for tmp in temps {
            let removed = self
                .faults
                .fail(Point::RemoveTemp)
                .and_then(|()| std::fs::remove_file(tmp));
            match removed {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    tracing::warn!("accounts: could not remove {}: {e}", tmp.display());
                    left.push(tmp.clone());
                }
            }
        }
        if left.is_empty() {
            Abort::Clean(reason)
        } else {
            Abort::KeepMarker(FailReason::CleanupFailed {
                reason: super::model::CleanupReason::RemoveTemp,
                left,
            })
        }
    }
}

/// `item`의 상위 폴더 중 `home`에 없는 것을 얕은 것부터 `dirs`에 더한다(이미 있으면 건너뛴다).
/// 있는 구성 요소는 [`home_local_path`]가 링크가 아님을 이미 확인했다.
fn missing_parents(home: &Path, item: &str, dirs: &mut Vec<String>) -> Result<(), FailReason> {
    let segments: Vec<&str> = item.split('/').collect();
    for depth in 1..segments.len() {
        let rel = segments[..depth].join("/");
        let path = home.join(&rel);
        let present = fsio::present(&path).map_err(|e| {
            FailReason::PathRejected(PathRejected::new(
                item,
                RejectWhy::Io {
                    message: e.to_string(),
                    at: path.clone(),
                },
            ))
        })?;
        if !present && !dirs.contains(&rel) {
            dirs.push(rel);
        }
    }
    Ok(())
}

/// 준비가 만든 폴더를 깊은 것부터 지운다. 비어 있지 않은 폴더는 남긴다.
fn remove_empty_dirs(made: &[PathBuf]) {
    for dir in made.iter().rev() {
        match std::fs::remove_dir(dir) {
            Ok(()) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(e) => tracing::warn!("accounts: could not remove {}: {e}", dir.display()),
        }
    }
}

/// 재인증 확정의 중단.
enum Abort {
    /// 스테이징을 지우고 표지를 푼다.
    Clean(FailReason),
    /// 지우지 못한 임시 파일이 있다. 표지를 남긴다.
    KeepMarker(FailReason),
    /// 시험의 중단 주입.
    Crashed,
}
