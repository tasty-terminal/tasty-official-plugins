//! 계정 명령: 목록, 추가·재인증 로그인, 로그인 상태·취소, 기본 계정, 삭제.
//!
//! 로그인은 사용자가 브라우저 인증과 코드 붙여넣기를 해야 해서 터미널에서 한다. 플러그인이 새 워크스페이스
//! 터미널을 만들고 helper `login --job <ID>` 한 줄을 보낸다. helper는 내부 명령(`account-login-report`)으로
//! 로그인할 홈을 받고, 그 홈을 `CLAUDE_CONFIG_DIR`로 준 `claude auth login`을 자식으로 실행한 뒤 자식
//! pid와 종료 코드를 보고한다. 플러그인은 종료 코드 0이고 인증 파일이 생겼을 때만 성공으로 닫는다.
//!
//! 로그인 helper는 플러그인과 다른 프로세스라 플러그인이 재시작해도 남을 수 있다. 그래서 작업마다 보조
//! 기록(`<데이터>/claude-login-jobs/<작업 ID>.json`)에 로그인 터미널과 helper·자식 pid·시작 시각을 두고,
//! 공통 복구(`recover`)의 생존 판정이 그 기록을 읽는다. 재시작 전 작업은 핸들이 없어 복구로만 닫는다.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use tasty_plugin_agent_common::accounts::{
    AccountArg, AccountId, AccountStatus, AccountStore, AddEnd, AddError, AddJob, BeginError,
    Cleanup, DefaultAccount, DeferReason, DeleteError, DiscardError, JobId, JobResources,
    Liveness as JobLiveness, LoginFailure, LoginJobs, LoginKind, LoginOutcome, LoginState,
    ProcessMark, ReauthJob, ReauthStore, RecoverReport,
};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::{IpcMethodError, i18n::Translator};

use super::meta::{self, Liveness};
use super::resolve::{self, parse_account};
use super::spec::{self, Judged, RootView};

/// 보조 기록 폴더 이름. 플러그인 데이터 폴더 아래다.
const JOB_RECORDS: &str = "claude-login-jobs";
/// 취소가 로그인 helper 종료를 기다리는 상한.
const CANCEL_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// 진행 중 작업의 확정 핸들.
enum Handle {
    Add(AddJob),
    Reauth(ReauthJob),
}

impl Handle {
    /// 로그인할 홈(추가: 새 계정 홈, 재인증: 스테이징).
    fn login_home(&self) -> &Path {
        match self {
            Handle::Add(job) => job.home(),
            Handle::Reauth(job) => job.staging(),
        }
    }

    /// 로그인에 `CLAUDE_CONFIG_DIR`로 줄 폴더. macOS의 로그인은 폴더 경로에 묶여 옮길 수 없으므로 재인증도 계정
    /// 홈에서 한다. 끝내지 않은 로그인은 이전 로그인을 바꾸지 않는다.
    fn config_dir(&self) -> &Path {
        match self {
            Handle::Reauth(job) if cfg!(target_os = "macos") => job.home(),
            other => other.login_home(),
        }
    }
}

#[derive(Default)]
struct Inner {
    jobs: LoginJobs,
    handles: HashMap<JobId, Handle>,
    /// 재시작 전 작업 중 복구가 보류한 것.
    deferred: HashMap<JobId, DeferReason>,
    recovered: bool,
}

/// 계정 명령의 프로세스 상태.
#[derive(Default)]
pub(crate) struct Accounts {
    inner: Mutex<Inner>,
    /// 목록이나 작업 상태가 바뀔 때마다 오르는 세대 번호. 같은 프로세스의 소비자가 변화를 알아챈다.
    generation: AtomicU64,
    /// 공유 루트. 없으면 플러그인 환경에서 정한다(시험은 격리 루트를 준다).
    root: Option<PathBuf>,
}

static POISONED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 로그인 작업의 보조 기록.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct JobRecord {
    pub job: String,
    /// 로그인할 홈. 공통 복구가 생존 판정에 넘기는 자원 경로와 같다.
    pub resource: PathBuf,
    pub surface: Option<u32>,
    pub workspace: Option<u32>,
    pub helper_pid: Option<u32>,
    pub helper_start: Option<u64>,
    pub child_pid: Option<u32>,
    pub child_start: Option<u64>,
}

impl JobRecord {
    fn to_json(&self) -> Value {
        json!({
            "job": self.job,
            "resource": self.resource,
            "surface": self.surface,
            "workspace": self.workspace,
            "helper_pid": self.helper_pid,
            "helper_start": self.helper_start,
            "child_pid": self.child_pid,
            "child_start": self.child_start,
        })
    }

    fn from_json(value: &Value) -> Option<JobRecord> {
        let num = |key: &str| value.get(key).and_then(Value::as_u64);
        let small = |key: &str| num(key).and_then(|v| u32::try_from(v).ok());
        Some(JobRecord {
            job: value.get("job")?.as_str()?.to_owned(),
            resource: PathBuf::from(value.get("resource")?.as_str()?),
            surface: small("surface"),
            workspace: small("workspace"),
            helper_pid: small("helper_pid"),
            helper_start: num("helper_start"),
            child_pid: small("child_pid"),
            child_start: num("child_start"),
        })
    }
}

fn records_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(JOB_RECORDS)
}

fn record_path(data_dir: &Path, job: &JobId) -> PathBuf {
    records_dir(data_dir).join(format!("{}.json", job.as_str()))
}

/// 보조 기록을 쓴다(0600, 임시 파일 뒤 교체).
pub(crate) fn write_record(data_dir: &Path, record: &JobRecord) -> std::io::Result<()> {
    let dir = records_dir(data_dir);
    std::fs::create_dir_all(&dir)?;
    let job = JobId::parse(&record.job)
        .ok_or_else(|| std::io::Error::other("invalid job id in a login record"))?;
    let path = record_path(data_dir, &job);
    let tmp = dir.join(format!(".{}.tmp", job.as_str()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    std::io::Write::write_all(&mut file, record.to_json().to_string().as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, &path)
}

pub(crate) fn read_record(data_dir: &Path, job: &JobId) -> Option<JobRecord> {
    let raw = std::fs::read_to_string(record_path(data_dir, job)).ok()?;
    JobRecord::from_json(&serde_json::from_str(&raw).ok()?)
}

fn remove_record(data_dir: &Path, job: &JobId) {
    let path = record_path(data_dir, job);
    if let Err(e) = std::fs::remove_file(&path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("claude login record {} not removed: {e}", path.display());
    }
}

fn all_records(data_dir: &Path) -> Vec<JobRecord> {
    let Ok(entries) = std::fs::read_dir(records_dir(data_dir)) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".json"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|raw| serde_json::from_str::<Value>(&raw).ok())
        .filter_map(|v| JobRecord::from_json(&v))
        .collect()
}

fn same_path(a: &Path, b: &Path) -> bool {
    spec::same_root(a, b)
}

/// 공통 복구의 로그인 생존 판정. 받은 자원 경로로 보조 기록을 찾는다.
pub(crate) fn login_alive<H: HostCall>(
    host: &H,
    data_dir: &Path,
    mark: Option<&ProcessMark>,
    resources: &JobResources,
) -> JobLiveness {
    let resource = resources.home.as_deref().or(resources.staging.as_deref());
    let matching: Vec<JobRecord> = match resource {
        Some(path) => all_records(data_dir)
            .into_iter()
            .filter(|r| same_path(&r.resource, path))
            .collect(),
        None => Vec::new(),
    };
    let record = match matching.as_slice() {
        [one] => Some(one),
        [] => None,
        _ => return JobLiveness::Unknown,
    };
    match mark {
        Some(mark) => match record {
            Some(r) if r.child_pid == Some(mark.pid) && r.child_start.is_some() => {
                match meta::alive(mark.pid, r.child_start) {
                    Liveness::Alive => JobLiveness::Alive,
                    Liveness::Dead => JobLiveness::Gone,
                    Liveness::Unknown => JobLiveness::Unknown,
                }
            }
            // 시작 시각으로 확인할 수 없으면 pid가 없을 때만 끝났다고 본다(재사용된 pid를 살아 있다고
            // 오인하지 않고 자원도 지우지 않는다).
            _ => match meta::alive(mark.pid, None) {
                Liveness::Dead => JobLiveness::Gone,
                _ => JobLiveness::Unknown,
            },
        },
        None => {
            let Some(r) = record else {
                return JobLiveness::Unknown;
            };
            if let Some(pid) = r.helper_pid
                && meta::alive(pid, r.helper_start) == Liveness::Alive
            {
                return JobLiveness::Alive;
            }
            let Some(surface) = r.surface else {
                return JobLiveness::Unknown;
            };
            match surface_exists(host, surface) {
                Some(true) => JobLiveness::Alive,
                Some(false) => JobLiveness::Gone,
                None => JobLiveness::Unknown,
            }
        }
    }
}

fn surface_exists<H: HostCall>(host: &H, surface: u32) -> Option<bool> {
    host.call("surface.locate", json!({ "surface_id": surface }))
        .ok()?
        .get("exists")
        .and_then(Value::as_bool)
}

/// 계정 홈의 분리 인증 항목을 지운다. 링크는 링크만 지운다.
fn discard(home: &Path) -> Result<(), DiscardError> {
    for name in [spec::CREDENTIALS] {
        match std::fs::remove_file(home.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(DiscardError { kind: e.kind() }),
        }
    }
    #[cfg(target_os = "macos")]
    super::keychain::delete(home).map_err(|e| DiscardError { kind: e.kind() })?;
    Ok(())
}

fn status_word(status: &AccountStatus) -> &'static str {
    match status {
        AccountStatus::Ready => "ready",
        AccountStatus::Expired => "expired",
        AccountStatus::Unreadable => "unreadable",
        AccountStatus::Unknown => "unknown",
    }
}

fn state_json(state: &LoginState) -> Value {
    match state {
        LoginState::SigningIn => json!({ "state": "signing_in" }),
        LoginState::Cancelled => json!({ "state": "cancelled" }),
        LoginState::Done => json!({ "state": "done" }),
        LoginState::Failed(reason) => json!({ "state": "failed", "reason": format!("{reason:?}") }),
    }
}

fn defer_word(reason: DeferReason) -> &'static str {
    match reason {
        DeferReason::Alive => "alive",
        DeferReason::Unknown => "unknown",
        DeferReason::NoMark => "no_mark",
    }
}

fn job_param(params: &Value, tr: &Translator) -> Result<JobId, IpcMethodError> {
    let raw = params.get("job").and_then(Value::as_str).unwrap_or("");
    JobId::parse(raw).ok_or_else(|| {
        IpcMethodError::invalid_params(&tr.t_fmt("claude.accounts.unknown_job", raw))
    })
}

fn require_data<'a>(
    data_dir: Option<&'a Path>,
    tr: &Translator,
) -> Result<&'a Path, IpcMethodError> {
    data_dir.ok_or_else(|| IpcMethodError::new(tr.t("claude.accounts.no_data")))
}

fn account_id_param(params: &Value, tr: &Translator) -> Result<AccountId, IpcMethodError> {
    match parse_account(
        params.get("account").and_then(Value::as_str).unwrap_or(""),
        tr,
    )? {
        AccountArg::Id(id) => Ok(id),
        AccountArg::SystemDefault => Err(IpcMethodError::invalid_params(
            tr.t("claude.accounts.system_not_registered"),
        )),
    }
}

impl Accounts {
    /// 공유 루트를 정해 둔 상태. 시험이 실제 Claude 폴더를 건드리지 않게 쓴다.
    #[cfg(test)]
    pub(crate) fn with_root(root: PathBuf) -> Accounts {
        Accounts {
            root: Some(root),
            ..Accounts::default()
        }
    }

    fn root(&self) -> RootView {
        match &self.root {
            Some(root) => RootView::Path(root.clone()),
            None => spec::root_from_env(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        tasty_utils::poison::recover_mutex(self.inner.lock(), "claude accounts", &POISONED)
    }

    fn bump(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// 재시작 전 작업을 복구한다. 처음 부를 때와 보류 작업이 남았을 때만 실제로 돈다.
    pub(crate) fn recover<H: HostCall>(&self, host: &H, data_dir: &Path) -> Option<RecoverReport> {
        let mut inner = self.lock();
        if inner.recovered && inner.deferred.is_empty() {
            return None;
        }
        let report = self.recover_locked(&mut inner, host, data_dir);
        inner.recovered = true;
        report
    }

    fn recover_locked<H: HostCall>(
        &self,
        inner: &mut Inner,
        host: &H,
        data_dir: &Path,
    ) -> Option<RecoverReport> {
        let store = resolve::store(data_dir);
        let report = store
            .recover(&mut |home| discard(home), &mut |mark, res| {
                login_alive(host, data_dir, mark, res)
            })
            .inspect_err(|e| tracing::warn!("claude accounts: recovery failed: {e:?}"))
            .ok()?;
        // 이 프로세스가 연 작업은 복구가 보호한다. 보류는 재시작 전 작업만 남긴다.
        inner.deferred = report
            .deferred
            .iter()
            .filter(|(job, _)| !inner.handles.contains_key(job))
            .cloned()
            .collect();
        // 회수된 작업(보류도 아니고 이 프로세스의 것도 아님)의 보조 기록을 지운다.
        for record in all_records(data_dir) {
            if let Some(job) = JobId::parse(&record.job)
                && !inner.handles.contains_key(&job)
                && !inner.deferred.contains_key(&job)
                && !record.resource.exists()
            {
                remove_record(data_dir, &job);
            }
        }
        self.bump();
        Some(report)
    }

    /// `claude.accounts_list`.
    pub(crate) fn list<H: HostCall>(
        &self,
        host: &H,
        data_dir: Option<&Path>,
        tr: &Translator,
    ) -> Result<Value, IpcMethodError> {
        let data_dir = require_data(data_dir, tr)?;
        self.recover(host, data_dir);
        let list = resolve::store(data_dir)
            .list(Some(&spec::status))
            .map_err(|e| {
                IpcMethodError::new(tr.t_fmt("claude.accounts.list_failed", &format!("{e:?}")))
            })?;
        let default = match &list.default {
            DefaultAccount::SystemDefault => AccountArg::SystemDefault,
            DefaultAccount::Account(id) => AccountArg::Id(id.clone()),
        };
        let rows: Vec<Value> = list
            .rows
            .iter()
            .map(|r| {
                json!({
                    "id": r.id.as_str(),
                    "name": r.name,
                    "status": status_word(&r.status),
                    "default": list.default == DefaultAccount::Account(r.id.clone()),
                })
            })
            .collect();
        Ok(json!({
            "default": default.as_arg(),
            "rows": rows,
            "generation": self.generation(),
        }))
    }

    /// `claude.accounts_set_default`.
    pub(crate) fn set_default(
        &self,
        params: &Value,
        data_dir: Option<&Path>,
        tr: &Translator,
    ) -> Result<Value, IpcMethodError> {
        let data_dir = require_data(data_dir, tr)?;
        let account = parse_account(
            params.get("account").and_then(Value::as_str).unwrap_or(""),
            tr,
        )?;
        let default = match &account {
            AccountArg::SystemDefault => DefaultAccount::SystemDefault,
            AccountArg::Id(id) => DefaultAccount::Account(id.clone()),
        };
        resolve::store(data_dir)
            .set_default(default)
            .map_err(|e| match e {
                tasty_plugin_agent_common::accounts::StoreError::AccountMissing => {
                    IpcMethodError::invalid_params(
                        &tr.t_fmt("claude.accounts.not_registered", account.as_arg()),
                    )
                }
                other => IpcMethodError::new(
                    tr.t_fmt("claude.accounts.store_write_failed", &format!("{other:?}")),
                ),
            })?;
        Ok(json!({ "default": account.as_arg(), "generation": self.bump() }))
    }

    /// `claude.accounts_delete`. 기본 계정은 지우지 않는다.
    pub(crate) fn delete<H: HostCall>(
        &self,
        host: &H,
        params: &Value,
        data_dir: Option<&Path>,
        tr: &Translator,
    ) -> Result<Value, IpcMethodError> {
        let data_dir = require_data(data_dir, tr)?;
        let id = account_id_param(params, tr)?;
        self.recover(host, data_dir);
        let deleted = resolve::store(data_dir)
            .delete(&id, &mut |home| discard(home))
            .map_err(|e| match e {
                DeleteError::DefaultBlocked => IpcMethodError::invalid_params(
                    &tr.t_fmt("claude.accounts.default_blocked", id.as_str()),
                ),
                DeleteError::Missing => IpcMethodError::invalid_params(
                    &tr.t_fmt("claude.accounts.not_registered", id.as_str()),
                ),
                DeleteError::OutcomeUnknown { home } => IpcMethodError::new(tr.t_fmt(
                    "claude.accounts.delete_unknown",
                    &home.display().to_string(),
                )),
                DeleteError::Store(e) => IpcMethodError::new(
                    tr.t_fmt("claude.accounts.store_write_failed", &format!("{e:?}")),
                ),
            })?;
        let generation = self.bump();
        Ok(match deleted.cleanup {
            Cleanup::Complete => json!({ "deleted": id.as_str(), "generation": generation }),
            Cleanup::Pending { left, .. } => json!({
                "deleted": id.as_str(),
                "generation": generation,
                "warning": tr.t_fmt(
                    "claude.accounts.delete_left",
                    &left.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "),
                ),
            }),
        })
    }

    /// `claude.accounts_add`·`claude.accounts_reauth`: 작업을 열고 로그인 터미널을 만든다.
    pub(crate) fn begin_login<H: HostCall>(
        &self,
        host: &H,
        params: &Value,
        reauth: bool,
        data_dir: Option<&Path>,
        tr: &Translator,
    ) -> Result<Value, IpcMethodError> {
        let data_dir = require_data(data_dir, tr)?;
        let program = super::line::helper_program().map_err(|e| {
            IpcMethodError::new(tr.t_fmt("claude.accounts.helper_unavailable", &e.to_string()))
        })?;
        if !matches!(self.root(), RootView::Path(_)) {
            return Err(IpcMethodError::new(
                tr.t("claude.accounts.login_root_unsupported"),
            ));
        }
        self.recover(host, data_dir);
        let store = resolve::store(data_dir);
        let (handle, kind) = if reauth {
            let id = account_id_param(params, tr)?;
            let job = store
                .begin_reauth(
                    &id,
                    &ReauthStore::File {
                        items: vec![spec::CREDENTIALS.to_owned()],
                    },
                )
                .map_err(|e| {
                    IpcMethodError::new(tr.t_fmt("claude.accounts.begin_failed", &format!("{e:?}")))
                })?;
            (Handle::Reauth(job), LoginKind::Reauth { id })
        } else {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let job = store.begin_add(name).map_err(|e| match e {
                BeginError::Add(AddError::NameEmpty) => {
                    IpcMethodError::invalid_params(tr.t("claude.accounts.name_empty"))
                }
                BeginError::Add(AddError::NameDuplicate) => IpcMethodError::invalid_params(
                    &tr.t_fmt("claude.accounts.name_duplicate", name),
                ),
                BeginError::Failed(reason) => IpcMethodError::new(
                    tr.t_fmt("claude.accounts.begin_failed", &format!("{reason:?}")),
                ),
            })?;
            let name = job.name().to_owned();
            (Handle::Add(job), LoginKind::Add { name })
        };
        let job_id = match &handle {
            Handle::Add(job) => job.job_id().clone(),
            Handle::Reauth(job) => job.job_id().clone(),
        };
        let mut record = JobRecord {
            job: job_id.as_str().to_owned(),
            resource: handle.login_home().to_path_buf(),
            ..JobRecord::default()
        };
        let mut inner = self.lock();
        if let Err(e) = inner.jobs.start(job_id.clone(), kind) {
            drop(inner);
            finish_handle(&store, handle, LoginOutcome::Cancelled, &self.root());
            return Err(IpcMethodError::new(
                tr.t_fmt("claude.accounts.begin_failed", &format!("{e:?}")),
            ));
        }
        let created = host
            .call(
                "workspace.create",
                json!({ "type": "terminal", "name": tr.t("claude.accounts.login_workspace") }),
            )
            .map_err(|e| e.to_string())
            .and_then(|resp| {
                let ws = resp.get("id").and_then(Value::as_u64);
                let sid = resp.get("surface_id").and_then(Value::as_u64);
                match (ws, sid) {
                    (Some(ws), Some(sid)) => Ok((ws as u32, sid as u32)),
                    _ => Err(resp.to_string()),
                }
            });
        let line = super::line::shell_word(&program)
            .zip(super::line::shell_word(job_id.as_str()))
            .map(|(p, j)| format!("{p} 'login' '--job' {j}\r"));
        let started = created.and_then(|(ws, sid)| {
            record.workspace = Some(ws);
            record.surface = Some(sid);
            write_record(data_dir, &record).map_err(|e| e.to_string())?;
            store.mark_spawning(&job_id).map_err(|e| format!("{e:?}"))?;
            let line = line.ok_or_else(|| "helper path".to_owned())?;
            host.call("surface.send", json!({ "surface_id": sid, "text": line }))
                .map_err(|e| e.to_string())?;
            Ok((ws, sid))
        });
        match started {
            Ok((ws, sid)) => {
                inner.handles.insert(job_id.clone(), handle);
                drop(inner);
                self.bump();
                Ok(json!({
                    "job": job_id.as_str(),
                    "workspace_id": ws,
                    "surface_id": sid,
                    "state": "signing_in",
                }))
            }
            Err(e) => {
                let _ = inner.jobs.finish(
                    &job_id,
                    LoginState::Failed(
                        tasty_plugin_agent_common::accounts::FailReason::LoginFailed(
                            LoginFailure::SpawnFailed,
                        ),
                    ),
                );
                drop(inner);
                if let Some(ws) = record.workspace {
                    close_workspace(host, ws);
                }
                finish_handle(
                    &store,
                    handle,
                    LoginOutcome::Failed(LoginFailure::SpawnFailed),
                    &self.root(),
                );
                remove_record(data_dir, &job_id);
                Err(IpcMethodError::new(
                    tr.t_fmt("claude.accounts.terminal_failed", &e),
                ))
            }
        }
    }

    /// `claude.accounts_login_status`.
    pub(crate) fn status<H: HostCall>(
        &self,
        host: &H,
        params: &Value,
        data_dir: Option<&Path>,
        tr: &Translator,
    ) -> Result<Value, IpcMethodError> {
        let data_dir = require_data(data_dir, tr)?;
        let job = job_param(params, tr)?;
        self.settle_dead_helper(&job, data_dir);
        self.recover(host, data_dir);
        let inner = self.lock();
        if let Some(found) = inner.jobs.get(&job) {
            let mut out = state_json(&found.state);
            out["job"] = json!(job.as_str());
            out["cancel_requested"] = json!(found.cancel_requested);
            out["generation"] = json!(self.generation());
            return Ok(out);
        }
        if let Some(reason) = inner.deferred.get(&job) {
            return Ok(json!({
                "job": job.as_str(),
                "state": "deferred",
                "reason": defer_word(*reason),
                "generation": self.generation(),
            }));
        }
        Err(IpcMethodError::invalid_params(
            &tr.t_fmt("claude.accounts.unknown_job", job.as_str()),
        ))
    }

    /// helper가 끝을 보고하지 못하고 사라진 작업(터미널에서 Ctrl+C 등)을 실패로 닫는다.
    fn settle_dead_helper(&self, job: &JobId, data_dir: &Path) {
        let Some(record) = read_record(data_dir, job) else {
            return;
        };
        let Some(pid) = record.helper_pid else {
            return;
        };
        if meta::alive(pid, record.helper_start) != Liveness::Dead {
            return;
        }
        if let Some(child) = record.child_pid
            && meta::alive(child, record.child_start) != Liveness::Dead
        {
            return;
        }
        let mut inner = self.lock();
        let Some(handle) = inner.handles.remove(job) else {
            return;
        };
        let outcome = if inner.jobs.get(job).is_some_and(|j| j.cancel_requested) {
            LoginOutcome::Cancelled
        } else {
            LoginOutcome::Failed(LoginFailure::Exited { code: None })
        };
        let state = finish_handle(&resolve::store(data_dir), handle, outcome, &self.root());
        let _ = inner.jobs.finish(job, state);
        drop(inner);
        remove_record(data_dir, job);
        self.bump();
    }

    /// `claude.accounts_login_cancel`.
    pub(crate) fn cancel<H: HostCall>(
        &self,
        host: &H,
        params: &Value,
        data_dir: Option<&Path>,
        tr: &Translator,
    ) -> Result<Value, IpcMethodError> {
        let data_dir = require_data(data_dir, tr)?;
        let job = job_param(params, tr)?;
        let record = read_record(data_dir, &job);
        let mut inner = self.lock();
        if inner.handles.contains_key(&job) {
            inner.jobs.request_cancel(&job).map_err(|_| {
                IpcMethodError::invalid_params(
                    &tr.t_fmt("claude.accounts.job_finished", job.as_str()),
                )
            })?;
            drop(inner);
            stop_login(host, record.as_ref());
            let mut inner = self.lock();
            let state = match inner.handles.remove(&job) {
                Some(handle) => {
                    let state = finish_handle(
                        &resolve::store(data_dir),
                        handle,
                        LoginOutcome::Cancelled,
                        &self.root(),
                    );
                    let _ = inner.jobs.finish(&job, state.clone());
                    state
                }
                // 기다리는 동안 helper가 끝을 보고했다.
                None => inner
                    .jobs
                    .get(&job)
                    .map(|j| j.state.clone())
                    .unwrap_or(LoginState::Cancelled),
            };
            drop(inner);
            remove_record(data_dir, &job);
            self.bump();
            let mut out = state_json(&state);
            out["job"] = json!(job.as_str());
            return Ok(out);
        }
        if inner.jobs.get(&job).is_some() {
            return Err(IpcMethodError::invalid_params(
                &tr.t_fmt("claude.accounts.job_finished", job.as_str()),
            ));
        }
        if !inner.deferred.contains_key(&job) {
            return Err(IpcMethodError::invalid_params(
                &tr.t_fmt("claude.accounts.unknown_job", job.as_str()),
            ));
        }
        // 재시작 전 작업: 로그인 터미널을 닫고 helper가 끝나면 복구로 회수한다.
        drop(inner);
        stop_login(host, record.as_ref());
        let mut inner = self.lock();
        let report = self.recover_locked(&mut inner, host, data_dir);
        drop(inner);
        Ok(deferred_cancel_result(
            &job,
            record.as_ref(),
            report.as_ref(),
            data_dir,
            self,
            tr,
        ))
    }

    /// `claude.accounts_login_report`: 로그인 helper의 시작·자식·끝 보고.
    pub(crate) fn report<H: HostCall>(
        &self,
        host: &H,
        params: &Value,
        data_dir: Option<&Path>,
        tr: &Translator,
    ) -> Result<Value, IpcMethodError> {
        let data_dir = require_data(data_dir, tr)?;
        let job = job_param(params, tr)?;
        let event = params.get("event").and_then(Value::as_str).unwrap_or("");
        let pid = params
            .get("pid")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok());
        let mut inner = self.lock();
        let Some(handle) = inner.handles.get(&job) else {
            // 재시작 전 작업이거나 이미 닫힌 작업이다. 결과를 반영하지 않고 복구로 회수한다.
            let known = inner.jobs.get(&job).map(|j| j.state.clone());
            if event == "end" && known.is_none() {
                drop(inner);
                let mut inner = self.lock();
                self.recover_locked(&mut inner, host, data_dir);
                return Ok(json!({
                    "state": "abandoned",
                    "message": tr.t("claude.accounts.login_restarted"),
                }));
            }
            return match known {
                Some(state) => Ok(json!({
                    "state": state_json(&state)["state"],
                    "message": tr.t("claude.accounts.login_cancelled"),
                })),
                None => Err(IpcMethodError::invalid_params(
                    &tr.t_fmt("claude.accounts.login_restarted_start", job.as_str()),
                )),
            };
        };
        let mut record = read_record(data_dir, &job).unwrap_or_else(|| JobRecord {
            job: job.as_str().to_owned(),
            resource: handle.login_home().to_path_buf(),
            ..JobRecord::default()
        });
        match event {
            "start" => {
                let pid = pid.ok_or_else(|| {
                    IpcMethodError::invalid_params(&tr.t_fmt("claude.accounts.bad_param", "pid"))
                })?;
                record.helper_pid = Some(pid);
                record.helper_start = meta::process_start(pid);
                write_record(data_dir, &record).map_err(|e| {
                    IpcMethodError::new(tr.t_fmt("claude.accounts.begin_failed", &e.to_string()))
                })?;
                Ok(json!({ "home": handle.config_dir() }))
            }
            "child" => {
                let pid = pid.ok_or_else(|| {
                    IpcMethodError::invalid_params(&tr.t_fmt("claude.accounts.bad_param", "pid"))
                })?;
                record.child_pid = Some(pid);
                record.child_start = meta::process_start(pid);
                // 공통 표지에 pid를 쓰기 전에 보조 기록을 먼저 쓴다.
                write_record(data_dir, &record).map_err(|e| {
                    IpcMethodError::new(tr.t_fmt("claude.accounts.begin_failed", &e.to_string()))
                })?;
                resolve::store(data_dir)
                    .attach_login_process(
                        &job,
                        ProcessMark {
                            pid,
                            pgid: None,
                            job: false,
                        },
                    )
                    .map_err(|e| {
                        IpcMethodError::new(
                            tr.t_fmt("claude.accounts.begin_failed", &format!("{e:?}")),
                        )
                    })?;
                Ok(json!({}))
            }
            "end" => {
                // helper는 종료 코드를 32비트 부호 없는 값으로 보낸다(음수 코드도 하이픈 없이).
                let code = params
                    .get("code")
                    .and_then(Value::as_u64)
                    .and_then(|c| u32::try_from(c).ok())
                    .map(|c| c as i32);
                let spawn_failed = params
                    .get("spawn_failed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let home = handle.login_home().to_path_buf();
                let outcome = if inner.jobs.get(&job).is_some_and(|j| j.cancel_requested) {
                    LoginOutcome::Cancelled
                } else {
                    login_outcome(code, spawn_failed, &home)
                };
                let handle = inner.handles.remove(&job).expect("checked above");
                let state = finish_handle(&resolve::store(data_dir), handle, outcome, &self.root());
                let _ = inner.jobs.finish(&job, state.clone());
                drop(inner);
                remove_record(data_dir, &job);
                self.bump();
                let message = match &state {
                    LoginState::Done => tr.t("claude.accounts.login_done").to_owned(),
                    LoginState::Cancelled => tr.t("claude.accounts.login_cancelled").to_owned(),
                    LoginState::Failed(reason) => {
                        tr.t_fmt("claude.accounts.login_failed", &format!("{reason:?}"))
                    }
                    LoginState::SigningIn => String::new(),
                };
                let mut out = state_json(&state);
                out["message"] = json!(message);
                Ok(out)
            }
            other => Err(IpcMethodError::invalid_params(
                &tr.t_fmt("claude.accounts.bad_param", other),
            )),
        }
    }
}

/// 종료 코드와 인증 파일로 로그인 결과를 정한다. 종료 코드 0이어도 인증 파일이 없으면 실패다. macOS는 파일이
/// 없으므로 helper가 로그인 여부를 확인해 종료 코드에 담는다.
pub(crate) fn login_outcome(code: Option<i32>, spawn_failed: bool, home: &Path) -> LoginOutcome {
    if spawn_failed {
        return LoginOutcome::Failed(LoginFailure::SpawnFailed);
    }
    match code {
        Some(0) if cfg!(target_os = "macos") || home.join(spec::CREDENTIALS).is_file() => {
            LoginOutcome::Success
        }
        code => LoginOutcome::Failed(LoginFailure::Exited { code }),
    }
}

/// 핸들을 결과로 닫는다. 추가는 필수 공유 항목 판정(R8)을 준비 단계로 둔다.
fn finish_handle(
    store: &AccountStore,
    handle: Handle,
    outcome: LoginOutcome,
    root: &RootView,
) -> LoginState {
    match handle {
        Handle::Add(job) => {
            let root = match root {
                RootView::Path(path) => path.clone(),
                RootView::Unsupported(_) => {
                    return store
                        .finish_add(
                            job,
                            LoginOutcome::Failed(LoginFailure::Unsupported),
                            Path::new("/"),
                            &spec::share_spec(),
                            &mut |_, _| Ok(()),
                            &mut |home| discard(home),
                        )
                        .state();
                }
            };
            let end = store.finish_add(
                job,
                outcome,
                &root,
                &spec::share_spec(),
                &mut |_, report| match spec::judge(report) {
                    Judged::Run { .. } => Ok(()),
                    Judged::Refuse { item, state } => Err(std::io::Error::other(format!(
                        "{item} must be shared ({state})"
                    ))),
                },
                &mut |home| discard(home),
            );
            if let AddEnd::Done(done) = &end {
                tracing::info!("claude account {} added", done.id);
            }
            end.state()
        }
        // 계정 홈에서 로그인했으므로 옮길 파일이 없다. 빈 스테이징과 표지만 치운다.
        Handle::Reauth(job)
            if cfg!(target_os = "macos") && matches!(outcome, LoginOutcome::Success) =>
        {
            match store.finish_reauth(job, LoginOutcome::Cancelled) {
                LoginState::Cancelled => LoginState::Done,
                other => other,
            }
        }
        Handle::Reauth(job) => store.finish_reauth(job, outcome),
    }
}

/// 로그인 터미널을 닫고 helper 종료를 상한 있게 기다린다.
fn stop_login<H: HostCall>(host: &H, record: Option<&JobRecord>) {
    let Some(record) = record else {
        return;
    };
    if let Some(ws) = record.workspace {
        close_workspace(host, ws);
    }
    let deadline = std::time::Instant::now() + CANCEL_WAIT;
    for (pid, start) in [
        (record.helper_pid, record.helper_start),
        (record.child_pid, record.child_start),
    ] {
        let Some(pid) = pid else { continue };
        while meta::alive(pid, start) == Liveness::Alive && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

fn close_workspace<H: HostCall>(host: &H, workspace: u32) {
    if let Err(e) = host.call("workspace.close", json!({ "id": workspace })) {
        tracing::warn!("claude login workspace {workspace} not closed: {e}");
    }
}

/// 재시작 전 작업 취소의 결과를 작업 단위로 읽는다.
fn deferred_cancel_result(
    job: &JobId,
    record: Option<&JobRecord>,
    report: Option<&RecoverReport>,
    data_dir: &Path,
    accounts: &Accounts,
    tr: &Translator,
) -> Value {
    let generation = accounts.generation();
    if let Some(reason) = accounts.lock().deferred.get(job) {
        return json!({
            "job": job.as_str(),
            "state": "deferred",
            "reason": defer_word(*reason),
            "generation": generation,
        });
    }
    let resource = record.map(|r| r.resource.clone());
    let failed: Vec<String> = report
        .map(|r| {
            r.failed
                .iter()
                .filter(|(path, _)| {
                    resource.as_ref().is_some_and(|res| path.starts_with(res))
                        || path.to_string_lossy().contains(job.as_str())
                })
                .map(|(path, why)| format!("{} ({why})", path.display()))
                .collect()
        })
        .unwrap_or_default();
    let left = resource.filter(|res| res.exists());
    let mut parts = failed;
    if let Some(res) = left {
        parts.push(res.display().to_string());
    }
    if parts.is_empty() {
        remove_record(data_dir, job);
        json!({ "job": job.as_str(), "state": "cancelled", "generation": generation })
    } else {
        json!({
            "job": job.as_str(),
            "state": "cancelled",
            "generation": generation,
            "warning": tr.t_fmt("claude.accounts.cancel_left", &parts.join(", ")),
        })
    }
}
