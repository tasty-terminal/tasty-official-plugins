//! 재시작 복구: 남은 스테이징, 행이 없는 계정 홈, 주인 없는 이름 예약과 작업 표지를 회수한다.
//!
//! 언제 불러도 안전하다. 살아 있는 작업(표지 잠금이 잡혀 있음)의 자원은 남기고, 주인 없는 작업도
//! 로그인 자식이 살아 있을 수 있으면(`login_alive`가 `Alive`·`Unknown`) 남긴다. 메타데이터를 읽을 수
//! 없거나, 어느 작업의 자원 소유나 자식 생존을 판정할 수 없으면 이번 회수를 모두 보류한다.
//! 홈은 메타데이터에 행이 없을 때만 회수한다(표지에 적힌 홈이라도 행이 있으면 남긴다).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::faults::Point;
use super::fsio::{self, TryLock};
use super::login::{JobKind, JobRecord, Phase, ProcessMark, SpawnState};
use super::model::{AccountId, Cleanup, DiscardError, JobId, StoreError};
use super::paths::home_local_path;
use super::store::{AccountStore, HOME_LOCKS_DIR, JOBS_DIR, META_FILE, NAMES_DIR, STAGING_DIR};

/// 로그인 자식 생존 판정.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Liveness {
    Alive,
    Gone,
    Unknown,
}

/// 주인 없는 작업을 남긴 사유.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeferReason {
    Alive,
    Unknown,
    /// 자식 식별값이 기록되기 전(`Pending`)이라 판정하지 못했다.
    NoMark,
}

/// `login_alive` 콜백에 넘기는 작업 자원.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobResources {
    pub home: Option<PathBuf>,
    pub staging: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecoverReport {
    pub removed: Vec<PathBuf>,
    /// 지우지 못했거나 판정하지 못해 남긴 경로와 사유.
    pub failed: Vec<(PathBuf, String)>,
    pub deferred: Vec<(JobId, DeferReason)>,
    /// 재인증 교체 도중 중단된 계정과 남은 임시 파일. 인증 항목 일부만 바뀌었을 수 있다.
    pub partial_reauth: Vec<(AccountId, Vec<PathBuf>)>,
}

impl RecoverReport {
    fn fail(&mut self, path: &Path, why: impl Into<String>) {
        let why = why.into();
        tracing::warn!("accounts: recovery left {}: {why}", path.display());
        self.failed.push((path.to_path_buf(), why));
    }
}

/// 한 작업의 판정.
enum JobState {
    /// 살아 있거나 보호할 작업.
    Protected(JobRecord),
    /// 주인 없고 자식도 없다. 회수한다. 잠금 핸들을 쥐고 있다.
    Reclaim {
        record: JobRecord,
        lock: std::fs::File,
    },
}

/// 보호할 자원.
#[derive(Default)]
struct Protected {
    homes: BTreeSet<String>,
    staging: BTreeSet<String>,
    names: BTreeSet<String>,
}

impl Protected {
    fn add(&mut self, job: &JobId, record: &JobRecord) {
        self.homes.insert(record.account.clone());
        if record.staging {
            self.staging.insert(job.as_str().to_owned());
        }
        if let Some(name) = &record.name_file {
            self.names.insert(name.clone());
        }
    }
}

/// 관리 폴더(뿌리, `.jobs`·`.staging`·`.names`·`.home-locks`)의 이름 목록. 없으면 빈 목록이다.
/// 관리 폴더가 링크·정션이거나 폴더가 아니면 그 너머를 열거하지 않고 오류다(링크 너머의 사용자 파일을
/// 회수하지 않게).
fn file_names(dir: &Path) -> std::io::Result<Vec<String>> {
    match std::fs::symlink_metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
        Ok(m) if fsio::is_link(&m) || !m.is_dir() => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotADirectory,
                "a managed folder is a link or not a directory",
            ));
        }
        Ok(_) => {}
    }
    let mut names = Vec::new();
    match std::fs::read_dir(dir) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                if let Ok(name) = entry.file_name().into_string() {
                    names.push(name);
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    names.sort();
    Ok(names)
}

fn remove_any(path: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.is_dir() && !fsio::is_link(&meta) {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

impl AccountStore {
    /// 복구한다. 메타데이터를 읽을 수 없으면 아무것도 지우지 않고 오류다.
    ///
    /// `discard`는 홈을 지우기 전에 부르는 제품의 자격 증명 정리(멱등)이고, `login_alive`는 주인 없는
    /// 작업의 로그인 자식이 살아 있는지 판정한다(식별값이 없으면 `None`).
    pub fn recover(
        &self,
        discard: &mut dyn FnMut(&Path) -> Result<(), DiscardError>,
        login_alive: &mut dyn FnMut(Option<&ProcessMark>, &JobResources) -> Liveness,
    ) -> Result<RecoverReport, StoreError> {
        let mut report = RecoverReport::default();
        // 실제 부재만 빈 저장소다. 끊어진 링크·조회 오류는 아래 잠금이 뿌리를 검사해 거절한다.
        match fsio::present(self.root()) {
            Ok(false) => return Ok(report),
            Ok(true) => {}
            Err(e) => {
                return Err(StoreError::io(
                    super::model::Step::CreateDir,
                    self.root(),
                    &e,
                ));
            }
        }
        let lock = self.lock_store()?;
        let meta = self.read_meta(&lock)?;

        // 작업 표지: .json·.lock 줄기의 합집합.
        let jobs_dir = self.sub(JOBS_DIR);
        let entries = file_names(&jobs_dir)
            .map_err(|e| StoreError::io(super::model::Step::ReadMarker, &jobs_dir, &e))?;
        let mut stems = BTreeSet::new();
        for name in &entries {
            if let Some(stem) = name
                .strip_suffix(".json")
                .or_else(|| name.strip_suffix(".lock"))
            {
                stems.insert(stem.to_owned());
            } else if name.starts_with('.') && name.ends_with(".tmp") {
                let path = jobs_dir.join(name);
                match std::fs::remove_file(&path) {
                    Ok(()) => report.removed.push(path),
                    Err(e) => report.fail(&path, e.to_string()),
                }
            }
        }
        let mut hold_all = false;
        let mut protected = Protected::default();
        let mut reclaim = Vec::new();
        for stem in stems {
            let Some(job) = JobId::parse(&stem) else {
                report.fail(&jobs_dir.join(&stem), "not a job id, left untouched");
                continue;
            };
            let json = self.marker_json(&job);
            let lock_path = self.marker_lock(&job);
            let (has_json, has_lock) = match (fsio::present(&json), fsio::present(&lock_path)) {
                (Ok(json_present), Ok(lock_present)) => (json_present, lock_present),
                (Err(e), _) | (_, Err(e)) => {
                    report.fail(
                        &json,
                        format!("cannot tell whether the job marker exists: {e}"),
                    );
                    hold_all = true;
                    continue;
                }
            };
            if !has_lock {
                // 내용 파일만 있다: 생성 중 잠금 전에 끝났다. 자원도 자식도 없다.
                match std::fs::remove_file(&json) {
                    Ok(()) => report.removed.push(json),
                    Err(e) => report.fail(&json, e.to_string()),
                }
                continue;
            }
            let held = match fsio::try_lock_existing(&lock_path) {
                TryLock::Locked(file) => Some(file),
                TryLock::Busy => None,
                TryLock::Error(e) => {
                    report.fail(
                        &lock_path,
                        format!("cannot tell whether the job is alive: {e}"),
                    );
                    hold_all = true;
                    continue;
                }
            };
            if !has_json {
                if held.is_some() {
                    // 잠금 파일만 있다: 해제 중 끝났다.
                    drop(held);
                    match std::fs::remove_file(&lock_path) {
                        Ok(()) => report.removed.push(lock_path),
                        Err(e) => report.fail(&lock_path, e.to_string()),
                    }
                } else {
                    report.fail(&json, "a live job has no content file");
                    hold_all = true;
                }
                continue;
            }
            let record = match self.read_marker(&job) {
                Ok(Some(record)) => record,
                Ok(None) | Err(_) => {
                    report.fail(&json, "cannot read the job content; recovery held");
                    hold_all = true;
                    continue;
                }
            };
            if !record.consistent(&job) {
                report.fail(&json, "job content is inconsistent; recovery held");
                hold_all = true;
                continue;
            }
            let state = match held {
                None => JobState::Protected(record),
                Some(file) => {
                    let resources = JobResources {
                        home: (record.kind == JobKind::Add)
                            .then(|| self.root().join(&record.account)),
                        staging: record.staging.then(|| self.staging_path(&job)),
                    };
                    let verdict = match &record.spawn {
                        SpawnState::NotStarted => None,
                        SpawnState::Pending => Some((login_alive(None, &resources), true)),
                        SpawnState::Attached { mark } => {
                            Some((login_alive(Some(mark), &resources), false))
                        }
                    };
                    match verdict {
                        None | Some((Liveness::Gone, _)) => {
                            JobState::Reclaim { record, lock: file }
                        }
                        Some((Liveness::Alive, _)) => {
                            report.deferred.push((job.clone(), DeferReason::Alive));
                            JobState::Protected(record)
                        }
                        Some((Liveness::Unknown, no_mark)) => {
                            let reason = if no_mark {
                                DeferReason::NoMark
                            } else {
                                DeferReason::Unknown
                            };
                            report.deferred.push((job.clone(), reason));
                            JobState::Protected(record)
                        }
                    }
                }
            };
            match state {
                JobState::Protected(record) => protected.add(&job, &record),
                JobState::Reclaim { record, lock } => reclaim.push((job, record, lock)),
            }
        }
        if hold_all {
            return Ok(report);
        }

        // 주인 없는 작업의 자원.
        for (job, record, lock) in reclaim {
            let mut keep_marker = false;
            let home = self.root().join(&record.account);
            let mut present = Vec::new();
            for rel in &record.reauth_temps {
                let path = match home_local_path(&home, rel) {
                    Ok(path) => path,
                    Err(r) => {
                        report.fail(
                            &home.join(rel),
                            format!("temporary file path rejected: {:?}", r.why),
                        );
                        keep_marker = true;
                        continue;
                    }
                };
                match std::fs::symlink_metadata(&path) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Ok(m) if m.is_file() && !fsio::is_link(&m) => {
                        present.push(path.clone());
                        let removed = self
                            .faults
                            .fail(Point::RemoveTemp)
                            .and_then(|()| std::fs::remove_file(&path));
                        match removed {
                            Ok(()) => report.removed.push(path),
                            Err(e) => {
                                report.fail(&path, e.to_string());
                                keep_marker = true;
                            }
                        }
                    }
                    Ok(_) => {
                        report.fail(
                            &path,
                            "temporary file is not a regular file; left untouched",
                        );
                        keep_marker = true;
                    }
                    Err(e) => {
                        report.fail(&path, e.to_string());
                        keep_marker = true;
                    }
                }
            }
            // 준비가 만든 상위 폴더. 비어 있는 실제 폴더만 깊은 것부터 지운다(교체된 항목이 든 폴더와
            // 그 뒤에 무언가 생긴 폴더는 남는다).
            if !keep_marker {
                for rel in record.reauth_dirs.iter().rev() {
                    let path = match home_local_path(&home, rel) {
                        Ok(path) => path,
                        Err(r) => {
                            report.fail(
                                &home.join(rel),
                                format!("folder path rejected: {:?}", r.why),
                            );
                            keep_marker = true;
                            continue;
                        }
                    };
                    if !fsio::is_real_dir(&path) {
                        continue;
                    }
                    match std::fs::remove_dir(&path) {
                        Ok(()) => report.removed.push(path),
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::NotFound
                                    | std::io::ErrorKind::DirectoryNotEmpty
                            ) => {}
                        Err(e) => {
                            report.fail(&path, e.to_string());
                            keep_marker = true;
                        }
                    }
                }
            }
            if record.phase == Phase::Replacing
                && let Some(id) = AccountId::parse(&record.account)
            {
                report.partial_reauth.push((id, present));
            }
            if let Some(name) = &record.name_file {
                let path = self.name_path(name);
                let ours = fsio::read_bounded(&path)
                    .ok()
                    .flatten()
                    .is_some_and(|bytes| bytes == job.as_str().as_bytes());
                if ours {
                    match std::fs::remove_file(&path) {
                        Ok(()) => report.removed.push(path),
                        Err(e) => {
                            report.fail(&path, e.to_string());
                            keep_marker = true;
                        }
                    }
                }
            }
            // `.staging`이 링크면 그 너머를 지우지 않는다(아래 일반 회수가 보고한다).
            if record.staging && fsio::is_real_dir(&self.sub(STAGING_DIR)) {
                let path = self.staging_path(&job);
                match std::fs::remove_dir_all(&path) {
                    Ok(()) => report.removed.push(path),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => report.fail(&path, e.to_string()),
                }
            }
            if keep_marker {
                // 표지만이 이 자원의 근거다. 남겨 두고 다음 복구가 다시 지운다.
                drop(lock);
                continue;
            }
            let json = self.marker_json(&job);
            match std::fs::remove_file(&json) {
                Ok(()) => report.removed.push(json),
                Err(e) => {
                    report.fail(&json, e.to_string());
                    drop(lock);
                    continue;
                }
            }
            drop(lock);
            let lock_path = self.marker_lock(&job);
            match std::fs::remove_file(&lock_path) {
                Ok(()) => report.removed.push(lock_path),
                Err(e) => report.fail(&lock_path, e.to_string()),
            }
        }

        // 일반 회수: 스테이징.
        let staging_dir = self.sub(STAGING_DIR);
        match file_names(&staging_dir) {
            Ok(names) => {
                for name in names {
                    if protected.staging.contains(&name) {
                        continue;
                    }
                    let path = staging_dir.join(&name);
                    match remove_any(&path) {
                        Ok(()) => report.removed.push(path),
                        Err(e) => report.fail(&path, e.to_string()),
                    }
                }
            }
            Err(e) => report.fail(&staging_dir, e.to_string()),
        }

        // 일반 회수: 행이 없는 계정 홈. 행 제거가 디스크에 남은 뒤에만 지운다.
        let mut candidates = Vec::new();
        match file_names(self.root()) {
            Ok(names) => {
                for name in names {
                    if name.starts_with('.') {
                        if name.ends_with(".tmp") {
                            let path = self.root().join(&name);
                            match std::fs::remove_file(&path) {
                                Ok(()) => report.removed.push(path),
                                Err(e) => report.fail(&path, e.to_string()),
                            }
                        }
                        continue;
                    }
                    if name == META_FILE {
                        continue;
                    }
                    let Some(id) = AccountId::parse(&name) else {
                        report.fail(
                            &self.root().join(&name),
                            "not an account id, left untouched",
                        );
                        continue;
                    };
                    if meta.has(&id) || protected.homes.contains(&name) {
                        continue;
                    }
                    candidates.push(id);
                }
            }
            Err(e) => report.fail(self.root(), e.to_string()),
        }
        if !candidates.is_empty() {
            let synced = self
                .faults
                .fail(Point::RecoverSync)
                .and_then(|()| fsio::sync_dir(self.root()));
            match synced {
                Err(e) => {
                    for id in &candidates {
                        report.fail(&self.home_path(id), format!("directory sync failed: {e}"));
                    }
                }
                Ok(()) => {
                    for id in &candidates {
                        self.recover_home(id, discard, &mut report);
                    }
                }
            }
        }

        // 일반 회수: 이름 예약.
        let names_dir = self.sub(NAMES_DIR);
        match file_names(&names_dir) {
            Ok(names) => {
                for name in names {
                    if protected.names.contains(&name) {
                        continue;
                    }
                    let path = names_dir.join(&name);
                    match std::fs::remove_file(&path) {
                        Ok(()) => report.removed.push(path),
                        Err(e) => report.fail(&path, e.to_string()),
                    }
                }
            }
            Err(e) => report.fail(&names_dir, e.to_string()),
        }

        // 홈 잠금 파일: 행·홈·보호 작업이 없고 아무도 잡지 않은 것만.
        let locks_dir = self.sub(HOME_LOCKS_DIR);
        match file_names(&locks_dir) {
            Ok(names) => {
                for name in names {
                    let Some(id) = name.strip_suffix(".lock").and_then(AccountId::parse) else {
                        continue;
                    };
                    if meta.has(&id)
                        || protected.homes.contains(id.as_str())
                        || std::fs::symlink_metadata(self.home_path(&id)).is_ok()
                    {
                        continue;
                    }
                    let path = locks_dir.join(&name);
                    if let TryLock::Locked(file) = fsio::try_lock_existing(&path) {
                        let removed = std::fs::remove_file(&path);
                        drop(file);
                        match removed {
                            Ok(()) => report.removed.push(path),
                            Err(e) => report.fail(&path, e.to_string()),
                        }
                    }
                }
            }
            Err(e) => report.fail(&locks_dir, e.to_string()),
        }
        drop(lock);
        Ok(report)
    }

    /// 행이 없는 홈 하나를 회수한다. 홈 잠금을 잡지 못하면 건너뛴다.
    fn recover_home(
        &self,
        id: &AccountId,
        discard: &mut dyn FnMut(&Path) -> Result<(), DiscardError>,
        report: &mut RecoverReport,
    ) {
        let home = self.home_path(id);
        let lock_path = self.sub(HOME_LOCKS_DIR).join(format!("{id}.lock"));
        let has_lock = match fsio::present(&lock_path) {
            Ok(has_lock) => has_lock,
            Err(e) => {
                report.fail(&home, e.to_string());
                return;
            }
        };
        if has_lock {
            match fsio::try_lock_existing(&lock_path) {
                TryLock::Locked(file) => drop(file),
                TryLock::Busy => {
                    report.fail(&home, "home is in use");
                    return;
                }
                TryLock::Error(e) => {
                    report.fail(&home, e.to_string());
                    return;
                }
            }
        }
        let guard = match self.lock_home(id) {
            Ok(guard) => guard,
            Err(e) => {
                report.fail(&home, e.to_string());
                return;
            }
        };
        match self.reclaim_locked(&guard, discard) {
            Cleanup::Complete => report.removed.push(home),
            Cleanup::Pending { reason, .. } => report.fail(&home, format!("{reason:?}")),
        }
        drop(guard);
    }
}
