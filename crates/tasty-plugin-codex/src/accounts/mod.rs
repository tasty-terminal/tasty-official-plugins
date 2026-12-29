//! Codex 계정: 공통 계정 저장소(`tasty_plugin_agent_common::accounts`) 위의 Codex 명령.
//!
//! 저장소는 플러그인 데이터 폴더의 `accounts/`다. 계정 홈은 인증 저장분만 따로 갖고 나머지는
//! 공유 루트(처음 계정을 추가할 때의 System default 홈, [`share::fix_root`])를 가리키는 링크다.
//! 로그인은 플러그인 프로세스의 자식으로 공식 `codex login`을 그 홈(`CODEX_HOME`)에서 실행한다.

#[cfg(all(test, unix))]
mod run_tests;
pub(crate) mod share;
#[cfg(all(test, unix))]
pub(crate) mod tests;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tasty_plugin_agent_common::accounts::{
    AccountArg, AccountId, AccountStatus, AccountStore, AddEnd, BeginError, DefaultAccount,
    DeleteError, DiscardError, FailReason, JobId, JobResources, Liveness, LoginFailure, LoginJobs,
    LoginKind, LoginOutcome, LoginState, ProcessMark, ReauthStore, StoreError,
};
use tasty_plugin_sdk::{IpcMethodError, i18n::Translator};

/// 로그인 자식이 끝나기를 기다리는 최대 시간. 브라우저 인증을 마치지 않은 로그인은 이 뒤에 끝낸다.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const LOGIN_POLL: Duration = Duration::from_millis(100);
/// 취소 때 로그인 자식 그룹이 스스로 끝나기를 기다리는 시간.
const CANCEL_GRACE: Duration = Duration::from_secs(3);

/// `codex` 명령을 만드는 함수. 제품은 이 프로세스의 PATH로 찾은 실행 파일, 시험은 대역이다.
pub(crate) type CodexCommand = Arc<dyn Fn() -> std::io::Result<Command> + Send + Sync>;

/// 인증 저장 방식을 정하는 설정 키(`codex-rs/config/src/types.rs` `AuthCredentialsStoreMode`).
const STORE_MODE_KEY: &str = "cli_auth_credentials_store";

pub(crate) struct Accounts {
    pub(crate) store: AccountStore,
    pub(crate) data_dir: PathBuf,
    jobs: Mutex<LoginJobs>,
    /// 진행 중인 로그인 자식. 취소가 그룹을 끝낸다.
    running: Mutex<HashMap<String, Arc<Mutex<Child>>>>,
    /// 추가가 끝난 작업의 공유 판정.
    done: Mutex<HashMap<String, Value>>,
    /// 목록·기본·로그인 상태가 바뀔 때마다 올리는 번호.
    revision: AtomicU64,
    codex: CodexCommand,
    /// 관리자가 강제하는 설정 층(읽을 수 있는 파일만).
    managed: Vec<PathBuf>,
    login_timeout: Duration,
}

fn default_codex() -> CodexCommand {
    Arc::new(|| crate::session::codex_execution().map(|e| e.command()))
}

/// Unix 관리자 설정 층(`codex-rs/config/src/loader/mod.rs`의 `/etc/codex/requirements.toml`과
/// 같은 폴더의 `managed_config.toml`). Windows는 시스템 Codex 폴더의 같은 이름이다.
fn default_managed() -> Vec<PathBuf> {
    #[cfg(unix)]
    {
        vec![
            PathBuf::from("/etc/codex/requirements.toml"),
            PathBuf::from("/etc/codex/managed_config.toml"),
        ]
    }
    #[cfg(windows)]
    {
        std::env::var_os("ProgramData")
            .map(|base| {
                let dir = PathBuf::from(base).join("OpenAI").join("Codex");
                vec![
                    dir.join("requirements.toml"),
                    dir.join("managed_config.toml"),
                ]
            })
            .unwrap_or_default()
    }
}

impl Accounts {
    pub(crate) fn new(data_dir: &Path) -> Accounts {
        Accounts::with(data_dir, default_codex(), default_managed())
    }

    pub(crate) fn with(data_dir: &Path, codex: CodexCommand, managed: Vec<PathBuf>) -> Accounts {
        Accounts {
            store: AccountStore::new(data_dir.join("accounts")),
            data_dir: data_dir.to_path_buf(),
            jobs: Mutex::new(LoginJobs::new()),
            running: Mutex::new(HashMap::new()),
            done: Mutex::new(HashMap::new()),
            revision: AtomicU64::new(0),
            codex,
            managed,
            login_timeout: LOGIN_TIMEOUT,
        }
    }

    #[cfg(all(test, unix))]
    pub(crate) fn set_login_timeout(&mut self, timeout: Duration) {
        self.login_timeout = timeout;
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    fn changed(&self) {
        self.revision.fetch_add(1, Ordering::SeqCst);
    }

    /// 시작 복구: 끝나지 않은 로그인 작업의 자원을 회수한다. 결과는 로그에만 남긴다.
    pub(crate) fn recover(&self) {
        match self.store.recover(&mut discard, &mut login_alive) {
            Ok(report) => {
                for path in &report.removed {
                    tracing::info!("codex accounts: recovered {}", path.display());
                }
                for (job, why) in &report.deferred {
                    tracing::info!("codex accounts: login job {job} kept ({why:?})");
                }
            }
            Err(e) => tracing::warn!("codex accounts: recovery: {e:?}"),
        }
    }
}

/// 자격 증명 정리. 이 플러그인은 인증을 파일 저장으로만 만든다(로그인 자식에 저장 방식을 명시하고
/// 성공 때 인증 파일이 홈에 있는지 확인한다). 그래서 OS 키 저장소에 남은 항목이 없고, 인증 파일은
/// 공통 저장소가 홈과 함께 지운다.
fn discard(_home: &Path) -> Result<(), DiscardError> {
    Ok(())
}

/// 로그인 자식이 살아 있는가. Linux는 `/proc`에서 그 작업의 홈을 `CODEX_HOME`으로 가진 프로세스를
/// 찾는다(식별값이 있으면 그 pid만 본다). 다른 OS는 판정하지 못한다.
fn login_alive(mark: Option<&ProcessMark>, res: &JobResources) -> Liveness {
    #[cfg(target_os = "linux")]
    {
        let homes: Vec<&Path> = [res.home.as_deref(), res.staging.as_deref()]
            .into_iter()
            .flatten()
            .collect();
        let matches = |pid: &str| -> Option<bool> {
            let env = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
            Some(env.split(|b| *b == 0).any(|var| {
                var.strip_prefix(b"CODEX_HOME=").is_some_and(|value| {
                    homes
                        .iter()
                        .any(|home| home.as_os_str().as_encoded_bytes() == value)
                })
            }))
        };
        match mark {
            Some(mark) => match std::fs::symlink_metadata(format!("/proc/{}", mark.pid)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Liveness::Gone,
                Err(_) => Liveness::Unknown,
                Ok(_) => match matches(&mark.pid.to_string()) {
                    Some(true) => Liveness::Alive,
                    Some(false) => Liveness::Gone,
                    None => Liveness::Unknown,
                },
            },
            None => {
                let Ok(entries) = std::fs::read_dir("/proc") else {
                    return Liveness::Unknown;
                };
                let found = entries.flatten().any(|entry| {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    name.bytes().all(|b| b.is_ascii_digit()) && matches(&name) == Some(true)
                });
                if found {
                    Liveness::Alive
                } else {
                    Liveness::Gone
                }
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (mark, res);
        Liveness::Unknown
    }
}

/// 계정 홈의 인증 파일로 상태를 정한다. `codex login status`는 그 홈의 저장분을 읽기만 하므로
/// (`codex-rs/cli/src/login.rs` `run_login_status`) 파일 저장에서는 이 판정과 같다.
fn status_of(_id: &AccountId, home: &Path) -> AccountStatus {
    match std::fs::symlink_metadata(home) {
        Ok(meta) if meta.is_dir() => {}
        _ => return AccountStatus::Unreadable,
    }
    match std::fs::symlink_metadata(home.join(share::AUTH_FILE)) {
        Ok(meta) if meta.is_file() => AccountStatus::Ready,
        Ok(_) => AccountStatus::Unreadable,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => AccountStatus::Expired,
        Err(_) => AccountStatus::Unreadable,
    }
}

fn status_name(status: AccountStatus) -> &'static str {
    match status {
        AccountStatus::Ready => "ready",
        AccountStatus::Expired => "expired",
        AccountStatus::Unreadable => "unreadable",
        AccountStatus::Unknown => "unknown",
    }
}

fn default_arg(default: &DefaultAccount) -> String {
    match default {
        DefaultAccount::SystemDefault => tasty_plugin_agent_common::accounts::SYSTEM_DEFAULT_ARG,
        DefaultAccount::Account(id) => id.as_str(),
    }
    .to_owned()
}

pub(crate) fn store_error(tr: &Translator, e: &StoreError) -> IpcMethodError {
    match e {
        StoreError::AccountMissing => {
            IpcMethodError::invalid_params(tr.t("codex.accounts.missing"))
        }
        other => IpcMethodError::new(crate::handlers::t_args(
            tr,
            "codex.accounts.store_failed",
            &[("{detail}", &format!("{other:?}"))],
        )),
    }
}

fn fail_code(reason: &FailReason) -> String {
    match reason {
        FailReason::Unsupported => "unsupported".into(),
        FailReason::LoginFailed(LoginFailure::Exited { code }) => match code {
            Some(code) => format!("login_exited:{code}"),
            None => "login_exited".into(),
        },
        FailReason::LoginFailed(LoginFailure::Timeout) => "login_timeout".into(),
        FailReason::LoginFailed(LoginFailure::SpawnFailed) => "login_spawn_failed".into(),
        FailReason::LoginFailed(LoginFailure::Unsupported) => "login_unsupported".into(),
        FailReason::NameDuplicate => "name_duplicate".into(),
        FailReason::AccountMissing => "account_missing".into(),
        FailReason::Io { step, .. } => format!("io:{step:?}"),
        FailReason::CleanupFailed { .. } => "cleanup_failed".into(),
        FailReason::PartialReplace { .. } => "partial_replace".into(),
        FailReason::PathRejected(_) => "path_rejected".into(),
        FailReason::OutcomeUnknown { .. } => "outcome_unknown".into(),
        FailReason::StoreCorrupt { .. } => "store_corrupt".into(),
        FailReason::Share(_) => "share_failed".into(),
    }
}

fn state_value(state: &LoginState) -> Value {
    match state {
        LoginState::SigningIn => json!({"state": "signing_in"}),
        LoginState::Cancelled => json!({"state": "cancelled"}),
        LoginState::Done => json!({"state": "done"}),
        LoginState::Failed(reason) => json!({"state": "failed", "reason": fail_code(reason)}),
    }
}

/// 공유 루트 `config.toml`과 관리자 층에서 인증 저장 방식을 판정한다. 파일 저장이고 관리자 층이
/// 다른 값을 강제하지 않을 때만 `Ok`.
fn store_mode_supported(root: &Path, managed: &[PathBuf]) -> bool {
    let mode_in = |path: &Path| -> Result<Option<String>, ()> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let value: toml::Value = toml::from_str(&text).map_err(|_| ())?;
                Ok(value
                    .get(STORE_MODE_KEY)
                    .map(|v| v.as_str().map(str::to_owned).ok_or(()))
                    .transpose()?)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(()),
        }
    };
    let file_or_absent = |mode: Result<Option<String>, ()>| {
        matches!(mode, Ok(None)) || matches!(mode, Ok(Some(m)) if m == "file")
    };
    file_or_absent(mode_in(&root.join(share::CONFIG_FILE)))
        && managed.iter().all(|path| file_or_absent(mode_in(path)))
}

impl Accounts {
    /// `codex.accounts_list`.
    /// 계정 창 페이지의 요청. 계정 명령과 같은 처리를 쓴다.
    pub(crate) fn handle_page(
        self: &Arc<Self>,
        request: &tasty_account_picker::Request,
        tr: &Translator,
    ) -> Result<Value, IpcMethodError> {
        use tasty_account_picker::Request;
        match request {
            Request::List => self.handle_list(tr),
            Request::Select(id) => self.handle_set_default(&json!({ "account": id }), tr),
            Request::Add(name) => self.handle_login(&json!({ "name": name }), tr),
            Request::Reauth(id) => self.handle_login(&json!({ "account": id }), tr),
            // 이 페이지는 재시작 버튼을 보이지 않는다.
            Request::Restart => Err(IpcMethodError::not_found("accounts.restart")),
            Request::Status(job) => self.handle_login_status(&json!({ "job": job }), tr),
            Request::Cancel(job) => self.handle_login_cancel(&json!({ "job": job }), tr),
        }
    }

    pub(crate) fn handle_list(&self, tr: &Translator) -> Result<Value, IpcMethodError> {
        let list = self
            .store
            .list(Some(&status_of))
            .map_err(|e| store_error(tr, &e))?;
        let root = share::recorded_root(&self.data_dir).ok().flatten();
        let rows: Vec<Value> = list
            .rows
            .iter()
            .map(|row| {
                let home = self.store.home_path(&row.id);
                let mut value = json!({
                    "id": row.id.as_str(),
                    "name": row.name,
                    "status": status_name(row.status),
                });
                if let Some(root) = &root {
                    value["share"] = json!({
                        "required": share::required_read_only(root, &home).as_str(),
                        "issues": [],
                    });
                    value["hooks_trust"] = json!(share::hooks_trust(root, &home));
                }
                value
            })
            .collect();
        Ok(json!({
            "default": default_arg(&list.default),
            "rows": rows,
            "share_root": root,
            "revision": self.revision(),
        }))
    }

    /// `codex.accounts_resume_targets`: 그 surface 현재 세대의 계정과 고를 수 있는 계정(System
    /// default와 등록 계정 전부). 세대 기록이 없으면 `current`는 null이다. 계정 필드 이전 기록은
    /// System default다.
    pub(crate) fn handle_resume_targets(
        &self,
        root: Option<&Path>,
        params: &Value,
        tr: &Translator,
    ) -> Result<Value, IpcMethodError> {
        let surface = crate::handlers::require_target_surface(params, tr)?;
        let session = root.and_then(|root| {
            let generation = crate::session::registry::current_gen(root, surface).ok()??;
            crate::session::registry::read_session(root, &generation).ok()?
        });
        let current = session
            .as_ref()
            .map(|s| match recorded_arg(s.account.as_deref()) {
                Some(arg) => json!(arg.as_arg()),
                None => Value::Null,
            });
        let list = self.handle_list(tr)?;
        let mut choices = vec![json!({"account": AccountArg::SystemDefault.as_arg()})];
        if let Some(rows) = list["rows"].as_array() {
            choices.extend(rows.iter().map(
                |row| json!({"account": row["id"], "name": row["name"], "status": row["status"]}),
            ));
        }
        Ok(json!({
            "surface_id": surface,
            "thread": session.as_ref().and_then(|s| s.thread.clone()),
            "current": current.unwrap_or(Value::Null),
            "default": list["default"],
            "choices": choices,
            "revision": self.revision(),
        }))
    }

    /// `codex.accounts_set_default`.
    pub(crate) fn handle_set_default(
        &self,
        params: &Value,
        tr: &Translator,
    ) -> Result<Value, IpcMethodError> {
        let arg = parse_account(params, tr)?;
        let default = match arg {
            AccountArg::SystemDefault => DefaultAccount::SystemDefault,
            AccountArg::Id(id) => DefaultAccount::Account(id),
        };
        self.store
            .set_default(default)
            .map_err(|e| store_error(tr, &e))?;
        self.changed();
        Ok(json!({"default": params["account"], "revision": self.revision()}))
    }

    /// `codex.accounts_delete`. 기본 계정은 지우지 않는다.
    pub(crate) fn handle_delete(
        &self,
        params: &Value,
        tr: &Translator,
    ) -> Result<Value, IpcMethodError> {
        let id = match parse_account(params, tr)? {
            AccountArg::Id(id) => id,
            AccountArg::SystemDefault => {
                return Err(IpcMethodError::invalid_params(
                    tr.t("codex.accounts.system_not_deletable"),
                ));
            }
        };
        let deleted = self.store.delete(&id, &mut discard).map_err(|e| match e {
            DeleteError::DefaultBlocked => {
                IpcMethodError::invalid_params(tr.t("codex.accounts.default_blocked"))
            }
            DeleteError::Missing => IpcMethodError::invalid_params(tr.t("codex.accounts.missing")),
            DeleteError::OutcomeUnknown { home } => IpcMethodError::new(crate::handlers::t_args(
                tr,
                "codex.accounts.delete_unknown",
                &[("{path}", &home.to_string_lossy())],
            )),
            DeleteError::Store(e) => store_error(tr, &e),
        })?;
        self.changed();
        let cleanup = match deleted.cleanup {
            tasty_plugin_agent_common::accounts::Cleanup::Complete => "complete",
            tasty_plugin_agent_common::accounts::Cleanup::Pending { .. } => "pending",
        };
        Ok(json!({"deleted": id.as_str(), "cleanup": cleanup, "revision": self.revision()}))
    }

    /// `codex.accounts_login_status`.
    pub(crate) fn handle_login_status(
        &self,
        params: &Value,
        tr: &Translator,
    ) -> Result<Value, IpcMethodError> {
        let job = parse_job(params, tr)?;
        let jobs = self.jobs.lock().map_err(|_| poisoned())?;
        let entry = jobs
            .get(&job)
            .ok_or_else(|| IpcMethodError::invalid_params(tr.t("codex.accounts.no_job")))?;
        let mut value = state_value(&entry.state);
        value["job_id"] = json!(job.as_str());
        value["cancel_requested"] = json!(entry.cancel_requested);
        match &entry.kind {
            LoginKind::Add { name } => {
                value["kind"] = json!("add");
                value["name"] = json!(name);
            }
            LoginKind::Reauth { id } => {
                value["kind"] = json!("reauth");
                value["account"] = json!(id.as_str());
            }
        }
        drop(jobs);
        if let Some(done) = self.done.lock().map_err(|_| poisoned())?.get(job.as_str()) {
            for (k, v) in done.as_object().into_iter().flatten() {
                value[k.as_str()] = v.clone();
            }
        }
        Ok(value)
    }

    /// `codex.accounts_login_cancel`.
    pub(crate) fn handle_login_cancel(
        &self,
        params: &Value,
        tr: &Translator,
    ) -> Result<Value, IpcMethodError> {
        let job = parse_job(params, tr)?;
        self.jobs
            .lock()
            .map_err(|_| poisoned())?
            .request_cancel(&job)
            .map_err(|_| IpcMethodError::invalid_params(tr.t("codex.accounts.no_job")))?;
        let child = self
            .running
            .lock()
            .map_err(|_| poisoned())?
            .get(job.as_str())
            .cloned();
        if let Some(child) = child
            && let Ok(mut child) = child.lock()
            && let Err(e) = tasty_reaper::terminate_process_group(&mut child, CANCEL_GRACE)
        {
            tracing::warn!("codex accounts: cancel login {job}: {e}");
        }
        Ok(json!({"job_id": job.as_str(), "cancel_requested": true}))
    }

    /// `codex.accounts_login`: `name`이면 추가, `account`면 재인증.
    pub(crate) fn handle_login(
        self: &Arc<Self>,
        params: &Value,
        tr: &Translator,
    ) -> Result<Value, IpcMethodError> {
        let name = params.get("name").and_then(Value::as_str);
        let account = params.get("account").and_then(Value::as_str);
        let root = share::fix_root(&self.data_dir).map_err(|e| {
            IpcMethodError::new(crate::handlers::t_args(
                tr,
                "codex.accounts.no_share_root",
                &[("{detail}", &e.to_string())],
            ))
        })?;
        if !store_mode_supported(&root, &self.managed) {
            return Err(IpcMethodError::new(
                tr.t("codex.accounts.store_unsupported"),
            ));
        }
        let begin_failed = |reason: &FailReason| {
            IpcMethodError::new(crate::handlers::t_args(
                tr,
                "codex.accounts.login_failed",
                &[("{reason}", &fail_code(reason))],
            ))
        };
        let (job_id, kind, target, pending) = match (name, account) {
            (Some(name), None) => {
                let job = self.store.begin_add(name).map_err(|e| match e {
                    BeginError::Add(tasty_plugin_agent_common::accounts::AddError::NameEmpty) => {
                        IpcMethodError::invalid_params(tr.t("codex.accounts.name_empty"))
                    }
                    BeginError::Add(_) => {
                        IpcMethodError::invalid_params(tr.t("codex.accounts.name_duplicate"))
                    }
                    BeginError::Failed(reason) => begin_failed(&reason),
                })?;
                let kind = LoginKind::Add {
                    name: job.name().to_owned(),
                };
                (
                    job.job_id().clone(),
                    kind,
                    job.home().to_path_buf(),
                    Pending::Add(job),
                )
            }
            (None, Some(account)) => {
                let id = match AccountArg::parse(account) {
                    Some(AccountArg::Id(id)) => id,
                    _ => {
                        return Err(IpcMethodError::invalid_params(
                            tr.t("codex.accounts.missing"),
                        ));
                    }
                };
                let items = share::REAUTH_ITEMS
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect();
                let job = self
                    .store
                    .begin_reauth(&id, &ReauthStore::File { items })
                    .map_err(|reason| match reason {
                        FailReason::AccountMissing => {
                            IpcMethodError::invalid_params(tr.t("codex.accounts.missing"))
                        }
                        other => begin_failed(&other),
                    })?;
                (
                    job.job_id().clone(),
                    LoginKind::Reauth { id },
                    job.staging().to_path_buf(),
                    Pending::Reauth(job),
                )
            }
            _ => {
                return Err(IpcMethodError::invalid_params(
                    tr.t("codex.accounts.login_params"),
                ));
            }
        };
        self.jobs
            .lock()
            .map_err(|_| poisoned())?
            .start(job_id.clone(), kind)
            .map_err(|e| IpcMethodError::new(format!("{e:?}")))?;
        self.changed();
        let child = self
            .store
            .mark_spawning(&job_id)
            .map_err(|_| LoginFailure::SpawnFailed)
            .and_then(|()| self.spawn_login(&job_id, &target));
        match child {
            Ok(child) => {
                let child = Arc::new(Mutex::new(child));
                self.running
                    .lock()
                    .map_err(|_| poisoned())?
                    .insert(job_id.as_str().to_owned(), child.clone());
                let this = self.clone();
                let job = job_id.clone();
                let spawned = std::thread::Builder::new()
                    .name("codex-account-login".into())
                    .spawn(move || this.wait_login(job, child, target, root, pending));
                if let Err(e) = spawned {
                    tracing::warn!("codex accounts: login waiter: {e}");
                }
            }
            Err(failure) => {
                self.finish(&job_id, LoginOutcome::Failed(failure), &root, pending);
            }
        }
        Ok(json!({"job_id": job_id.as_str()}))
    }

    /// 공식 `codex login`을 그 홈에서 띄우고 식별값을 기록한다.
    fn spawn_login(&self, job: &JobId, home: &Path) -> Result<Child, LoginFailure> {
        let mut cmd = (self.codex)().map_err(|_| LoginFailure::SpawnFailed)?;
        cmd.args(["-c", &format!("{STORE_MODE_KEY}=\"file\""), "login"]);
        cmd.env("CODEX_HOME", home);
        for var in [
            "CODEX_API_KEY",
            "OPENAI_API_KEY",
            "CODEX_SQLITE_HOME",
            "CODEX_THREAD_ID",
        ] {
            cmd.env_remove(var);
        }
        let log_dir = self.data_dir.join("account-logins");
        crate::store::private_dir(&log_dir).map_err(|_| LoginFailure::SpawnFailed)?;
        let log = private_file(&log_dir.join(format!("{job}.log")))
            .map_err(|_| LoginFailure::SpawnFailed)?;
        let log_err = log.try_clone().map_err(|_| LoginFailure::SpawnFailed)?;
        cmd.stdin(Stdio::null()).stdout(log).stderr(log_err);
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        let mut child =
            tasty_reaper::spawn_bound_to_host(cmd).map_err(|_| LoginFailure::SpawnFailed)?;
        #[cfg(windows)]
        let job_bound = tasty_reaper::JobObject::new_detached()
            .and_then(|object| object.assign_pid(child.id()))
            .is_ok();
        #[cfg(not(windows))]
        let job_bound = false;
        let mark = ProcessMark {
            pid: child.id(),
            pgid: cfg!(unix).then_some(child.id()),
            job: job_bound,
        };
        if self.store.attach_login_process(job, mark).is_err() {
            if let Err(e) = tasty_reaper::terminate_process_group(&mut child, CANCEL_GRACE) {
                tracing::warn!("codex accounts: login {job}: {e}");
            }
            return Err(LoginFailure::SpawnFailed);
        }
        Ok(child)
    }

    fn wait_login(
        &self,
        job: JobId,
        child: Arc<Mutex<Child>>,
        target: PathBuf,
        root: PathBuf,
        pending: Pending,
    ) {
        let deadline = Instant::now() + self.login_timeout;
        let exit = loop {
            let status = match child.lock() {
                Ok(mut child) => {
                    let status = child.try_wait();
                    if matches!(status, Ok(None)) && Instant::now() >= deadline {
                        if let Err(e) =
                            tasty_reaper::terminate_process_group(&mut child, CANCEL_GRACE)
                        {
                            tracing::warn!("codex accounts: login {job} timeout: {e}");
                        }
                        break Err(LoginFailure::Timeout);
                    }
                    status
                }
                Err(_) => break Err(LoginFailure::SpawnFailed),
            };
            match status {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => std::thread::sleep(LOGIN_POLL),
                Err(_) => break Err(LoginFailure::SpawnFailed),
            }
        };
        if let Ok(mut running) = self.running.lock() {
            running.remove(job.as_str());
        }
        let cancelled = self
            .jobs
            .lock()
            .ok()
            .and_then(|jobs| jobs.get(&job).map(|j| j.cancel_requested))
            .unwrap_or(false);
        let outcome = match exit {
            _ if cancelled => LoginOutcome::Cancelled,
            Err(failure) => LoginOutcome::Failed(failure),
            Ok(status) if status.success() => {
                // 파일 저장 방식을 명시했어도 관리자 층이 다른 방식을 강제하면 인증 파일이 없다.
                if target.join(share::AUTH_FILE).is_file() {
                    LoginOutcome::Success
                } else {
                    LoginOutcome::Failed(LoginFailure::Unsupported)
                }
            }
            Ok(status) => LoginOutcome::Failed(LoginFailure::Exited {
                code: status.code(),
            }),
        };
        let log = self
            .data_dir
            .join("account-logins")
            .join(format!("{job}.log"));
        if let Err(e) = std::fs::remove_file(&log)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("codex accounts: login log cleanup: {e}");
        }
        self.finish(&job, outcome, &root, pending);
    }

    fn finish(&self, job: &JobId, outcome: LoginOutcome, root: &Path, pending: Pending) {
        let state = match pending {
            Pending::Add(add) => {
                let end = self.store.finish_add(
                    add,
                    outcome,
                    root,
                    &share::spec(),
                    &mut |_, _| Ok(()),
                    &mut discard,
                );
                if let AddEnd::Done(done) = &end {
                    let home = self.store.home_path(&done.id);
                    let required = share::required_from_report(root, &done.share);
                    let info = json!({
                        "account": done.id.as_str(),
                        "share": {
                            "required": required.as_str(),
                            "issues": share::issues(&done.share),
                        },
                        "hooks_trust": share::hooks_trust(root, &home),
                    });
                    if let Ok(mut map) = self.done.lock() {
                        map.insert(job.as_str().to_owned(), info);
                    }
                }
                end.state()
            }
            Pending::Reauth(reauth) => self.store.finish_reauth(reauth, outcome),
        };
        if let Ok(mut jobs) = self.jobs.lock()
            && let Err(e) = jobs.finish(job, state)
        {
            tracing::warn!("codex accounts: login {job} finish: {e:?}");
        }
        self.changed();
    }
}

enum Pending {
    Add(tasty_plugin_agent_common::accounts::AddJob),
    Reauth(tasty_plugin_agent_common::accounts::ReauthJob),
}

fn private_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

fn poisoned() -> IpcMethodError {
    IpcMethodError::new("codex accounts state lock poisoned")
}

/// `account` 값(`system` 또는 계정 ID).
pub(crate) fn parse_account(params: &Value, tr: &Translator) -> Result<AccountArg, IpcMethodError> {
    params
        .get("account")
        .and_then(Value::as_str)
        .and_then(AccountArg::parse)
        .ok_or_else(|| IpcMethodError::invalid_params(tr.t("codex.accounts.bad_account")))
}

fn parse_job(params: &Value, tr: &Translator) -> Result<JobId, IpcMethodError> {
    params
        .get("job")
        .or_else(|| params.get("job_id"))
        .and_then(Value::as_str)
        .and_then(JobId::parse)
        .ok_or_else(|| IpcMethodError::invalid_params(tr.t("codex.accounts.no_job")))
}

/// 새 실행(launch·spawn)의 계정. 명시 값이 있으면 그 계정(행이 있어야 한다), 없으면 기본 계정이다.
/// 저장소를 읽지 못하면 다른 계정으로 대체하지 않고 오류다. 첫 상태 변경 호출 전에 부른다.
pub(crate) fn resolve_new(
    accounts: Option<&Accounts>,
    params: &Value,
    tr: &Translator,
) -> Result<AccountArg, IpcMethodError> {
    let explicit = match params.get("account").filter(|v| !v.is_null()) {
        Some(_) => Some(parse_account(params, tr)?),
        None => None,
    };
    let Some(accounts) = accounts else {
        return match explicit {
            None | Some(AccountArg::SystemDefault) => Ok(AccountArg::SystemDefault),
            Some(AccountArg::Id(_)) => Err(IpcMethodError::new(tr.t("codex.state.no_data_dir"))),
        };
    };
    let list = accounts.store.list(None).map_err(|e| store_error(tr, &e))?;
    match explicit {
        Some(AccountArg::Id(id)) => {
            if list.rows.iter().any(|row| row.id == id) {
                Ok(AccountArg::Id(id))
            } else {
                Err(IpcMethodError::invalid_params(
                    tr.t("codex.accounts.missing"),
                ))
            }
        }
        Some(AccountArg::SystemDefault) => Ok(AccountArg::SystemDefault),
        None => Ok(match list.default {
            DefaultAccount::SystemDefault => AccountArg::SystemDefault,
            DefaultAccount::Account(id) => AccountArg::Id(id),
        }),
    }
}

/// 세대 기록의 계정 문자열(없으면 계정 기능 이전 기록 = System default).
pub(crate) fn recorded_arg(recorded: Option<&str>) -> Option<AccountArg> {
    match recorded {
        None => Some(AccountArg::SystemDefault),
        Some(raw) => AccountArg::parse(raw),
    }
}

/// 기존 세션(respawn·reboot)의 기록 계정이 아직 있는지 본다. System default는 늘 있다.
pub(crate) fn check_recorded(
    accounts: Option<&Accounts>,
    recorded: Option<&str>,
    tr: &Translator,
) -> Result<AccountArg, IpcMethodError> {
    let arg = recorded_arg(recorded)
        .ok_or_else(|| IpcMethodError::invalid_params(tr.t("codex.accounts.bad_account")))?;
    if let AccountArg::Id(id) = &arg {
        let accounts =
            accounts.ok_or_else(|| IpcMethodError::new(tr.t("codex.state.no_data_dir")))?;
        let list = accounts.store.list(None).map_err(|e| store_error(tr, &e))?;
        if !list.rows.iter().any(|row| &row.id == id) {
            return Err(IpcMethodError::invalid_params(
                tr.t("codex.accounts.missing"),
            ));
        }
    }
    Ok(arg)
}

/// 등록 계정 세대가 helper에 넘기는 홈.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunHome {
    /// 그 계정 홈의 홈 키([`share::home_key`]). 서버·TUI의 `CODEX_HOME`이다.
    pub codex_home: PathBuf,
    /// 공유 루트. 계정 홈에는 상태 DB가 없으므로 서버·TUI의 `CODEX_SQLITE_HOME`으로 준다.
    pub sqlite_home: PathBuf,
}

impl Accounts {
    /// 기본 계정. 저장소를 읽지 못하면 사용자에게 보일 사유다.
    pub(crate) fn default_account(&self, tr: &Translator) -> Result<AccountArg, String> {
        let list = self
            .store
            .list(None)
            .map_err(|e| store_error(tr, &e).message)?;
        Ok(match list.default {
            DefaultAccount::SystemDefault => AccountArg::SystemDefault,
            DefaultAccount::Account(id) => AccountArg::Id(id),
        })
    }

    /// 등록 계정 세션을 열기 전 점검: 계정 행이 있고, 기록된 공유 루트로 홈을 구성하고
    /// (`ensure_shared_home`), 필수 공유 항목이 갖춰져야 한다. 실패하면 사용자에게 보일 사유다.
    pub(crate) fn prepare_run(&self, id: &AccountId, tr: &Translator) -> Result<RunHome, String> {
        let list = self
            .store
            .list(None)
            .map_err(|e| store_error(tr, &e).message)?;
        if !list.rows.iter().any(|row| &row.id == id) {
            return Err(tr.t("codex.accounts.missing").to_string());
        }
        let root = match share::recorded_root(&self.data_dir) {
            Ok(Some(root)) => root,
            Ok(None) => {
                return Err(tr.t_replace("codex.accounts.no_share_root", "{detail}", "-"));
            }
            Err(e) => {
                return Err(tr.t_replace(
                    "codex.accounts.no_share_root",
                    "{detail}",
                    &e.to_string(),
                ));
            }
        };
        let ready = self
            .store
            .ensure_shared_home(id, &root, &share::spec())
            .map_err(|e| {
                tr.t_replace("codex.accounts.share_failed", "{detail}", &share_error(&e))
            })?;
        match share::required_from_report(&root, &ready.report) {
            share::Required::Ok => Ok(RunHome {
                codex_home: share::home_key(&self.store.home_path(id)),
                sqlite_home: share::home_key(&root),
            }),
            other => Err(crate::handlers::t_args(
                tr,
                "codex.accounts.required_failed",
                &[
                    ("{reason}", other.as_str()),
                    ("{root}", &root.to_string_lossy()),
                ],
            )),
        }
    }
}

fn share_error(e: &tasty_plugin_agent_common::accounts::ShareError) -> String {
    use tasty_plugin_agent_common::accounts::ShareError;
    match e {
        ShareError::Blocked { report } => {
            let names: Vec<String> = share::issues(report)
                .iter()
                .filter_map(|v| v.get("item").and_then(Value::as_str).map(str::to_string))
                .collect();
            format!("blocked: {}", names.join(", "))
        }
        ShareError::HomeMissing => "home_missing".into(),
        ShareError::SelfReference => "self_reference".into(),
        ShareError::Rejected(r) => format!("rejected: {r:?}"),
        ShareError::Io { path, message } => format!("{}: {message}", path.display()),
    }
}
