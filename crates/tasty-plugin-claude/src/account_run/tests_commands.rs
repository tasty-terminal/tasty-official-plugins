use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tasty_plugin_agent_common::accounts::{JobResources, Liveness as JobLiveness, ProcessMark};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::i18n::Translator;

use super::commands::{self, Accounts, JobRecord};
use super::resolve;
use super::spec;
use tasty_plugin_agent_common::accounts::{AccountId, JobId};

/// macOS는 로그인이 Keychain에 있어 인증 파일로 판정하지 않는다. helper가 확인한 종료 코드만 본다.
const KEYCHAIN: bool = cfg!(target_os = "macos");

fn tr() -> Translator {
    Translator::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lang"),
        "en",
    )
}

#[derive(Default)]
struct Host {
    calls: RefCell<Vec<(String, Value)>>,
    /// `surface.locate`의 답. 없으면 오류다.
    exists: Cell<Option<bool>>,
}

impl Host {
    fn count(&self, method: &str) -> usize {
        self.calls
            .borrow()
            .iter()
            .filter(|(m, _)| m == method)
            .count()
    }

    fn sent(&self) -> Vec<String> {
        self.calls
            .borrow()
            .iter()
            .filter(|(m, _)| m == "surface.send")
            .map(|(_, p)| p["text"].as_str().unwrap().to_owned())
            .collect()
    }
}

impl HostCall for Host {
    fn call(&self, method: &str, params: Value) -> Result<Value, tasty_plugin_sdk::PluginError> {
        self.calls.borrow_mut().push((method.to_owned(), params));
        match method {
            "workspace.create" => Ok(json!({ "id": 50, "surface_id": 60 })),
            "surface.locate" => match self.exists.get() {
                Some(exists) => Ok(json!({ "exists": exists })),
                None => Err(tasty_plugin_sdk::PluginError::HostClosed),
            },
            _ => Ok(json!({})),
        }
    }
}

struct Env {
    data: tempfile::TempDir,
    root: tempfile::TempDir,
}

impl Env {
    fn new() -> Env {
        let env = Env {
            data: tempfile::tempdir().unwrap(),
            root: tempfile::tempdir().unwrap(),
        };
        std::fs::write(env.root.path().join("settings.json"), "{\"hooks\":{}}").unwrap();
        env
    }

    fn accounts(&self) -> Accounts {
        Accounts::with_root(self.root.path().to_path_buf())
    }

    fn data(&self) -> Option<&Path> {
        Some(self.data.path())
    }

    fn rows(&self, accounts: &Accounts, host: &Host) -> Vec<Value> {
        accounts.list(host, self.data(), &tr()).unwrap()["rows"]
            .as_array()
            .unwrap()
            .clone()
    }
}

impl Env {
    /// 로그인 helper의 보고를 흉내 낸다.
    fn report(
        &self,
        accounts: &Accounts,
        host: &Host,
        job: &str,
        event: &str,
        extra: Value,
    ) -> Value {
        let mut params = json!({ "job": job, "event": event });
        params
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        accounts.report(host, &params, self.data(), &tr()).unwrap()
    }

    /// 추가 로그인을 시작해 helper 시작·자식 보고까지 마친다. 로그인할 홈을 돌려준다.
    fn start_add(&self, accounts: &Accounts, host: &Host, name: &str) -> (String, PathBuf) {
        self.start_add_as(accounts, host, name, std::process::id())
    }

    /// `pid`를 helper와 로그인 자식의 pid로 보고한다.
    fn start_add_as(
        &self,
        accounts: &Accounts,
        host: &Host,
        name: &str,
        pid: u32,
    ) -> (String, PathBuf) {
        let out = accounts
            .begin_login(host, &json!({ "name": name }), false, self.data(), &tr())
            .unwrap();
        let job = out["job"].as_str().unwrap().to_owned();
        let home = self.report(accounts, host, &job, "start", json!({ "pid": pid }))["home"]
            .as_str()
            .map(PathBuf::from)
            .unwrap();
        self.report(accounts, host, &job, "child", json!({ "pid": pid }));
        (job, home)
    }

    fn add(&self, accounts: &Accounts, host: &Host, name: &str) -> AccountId {
        let (job, home) = self.start_add(accounts, host, name);
        std::fs::write(home.join(spec::CREDENTIALS), name).unwrap();
        let end = self.report(accounts, host, &job, "end", json!({ "code": 0 }));
        assert_eq!(end["state"], "done", "{end}");
        let rows = self.rows(accounts, host);
        let row = rows.iter().find(|r| r["name"] == name).unwrap();
        AccountId::parse(row["id"].as_str().unwrap()).unwrap()
    }
}

fn state(accounts: &Accounts, host: &Host, env: &Env, job: &str) -> String {
    accounts
        .status(host, &json!({ "job": job }), env.data(), &tr())
        .unwrap()["state"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn adding_opens_a_login_terminal_and_lists_the_account_only_after_success() {
    let env = Env::new();
    let accounts = env.accounts();
    let host = Host::default();
    let (job, home) = env.start_add(&accounts, &host, "Work");
    assert_eq!(host.count("workspace.create"), 1);
    let sent = host.sent();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].ends_with(&format!(" 'login' '--job' '{job}'\r")),
        "{}",
        sent[0]
    );
    assert!(sent[0].starts_with('\''));
    assert_eq!(state(&accounts, &host, &env, &job), "signing_in");
    assert!(env.rows(&accounts, &host).is_empty());
    let record = commands::read_record(env.data.path(), &JobId::parse(&job).unwrap()).unwrap();
    assert_eq!(record.surface, Some(60));
    assert_eq!(record.workspace, Some(50));
    assert_eq!(record.helper_pid, Some(std::process::id()));
    assert_eq!(record.child_pid, Some(std::process::id()));
    assert_eq!(record.resource, home);

    std::fs::write(home.join(spec::CREDENTIALS), "c").unwrap();
    let end = env.report(&accounts, &host, &job, "end", json!({ "code": 0 }));
    assert_eq!(end["state"], "done");
    assert_eq!(end["message"], tr().t("claude.accounts.login_done"));
    let rows = env.rows(&accounts, &host);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "Work");
    assert_eq!(
        rows[0]["status"],
        if KEYCHAIN { "unknown" } else { "ready" }
    );
    assert_eq!(state(&accounts, &host, &env, &job), "done");
    assert!(commands::read_record(env.data.path(), &JobId::parse(&job).unwrap()).is_none());
    // 공유 설정은 링크다.
    assert_eq!(
        std::fs::canonicalize(home.join("settings.json")).unwrap(),
        std::fs::canonicalize(env.root.path().join("settings.json")).unwrap()
    );
}

#[test]
fn a_failed_login_or_one_without_credentials_adds_nothing() {
    let env = Env::new();
    let accounts = env.accounts();
    let host = Host::default();
    for (code, write) in [(0, false), (1, true), (1, false)] {
        if KEYCHAIN && code == 0 {
            continue;
        }
        let (job, home) = env.start_add(&accounts, &host, &format!("n{code}{write}"));
        if write {
            std::fs::write(home.join(spec::CREDENTIALS), "c").unwrap();
        }
        let end = env.report(&accounts, &host, &job, "end", json!({ "code": code }));
        assert_eq!(end["state"], "failed", "{code} {write}: {end}");
        assert!(!home.exists(), "{code} {write}");
    }
    // 시작하지 못한 로그인도 실패다.
    let (job, _) = env.start_add(&accounts, &host, "spawn");
    let end = env.report(
        &accounts,
        &host,
        &job,
        "end",
        json!({ "spawn_failed": true }),
    );
    assert_eq!(end["state"], "failed");
    assert!(env.rows(&accounts, &host).is_empty());
}

#[test]
fn cancelling_closes_the_terminal_and_discards_the_login() {
    let env = Env::new();
    let accounts = env.accounts();
    let host = Host::default();
    let (job, home) = env.start_add(&accounts, &host, "Gone");
    // helper pid는 이 시험 프로세스라 살아 있다. 기다림 상한을 피하려고 기록을 지운다.
    let mut record = commands::read_record(env.data.path(), &JobId::parse(&job).unwrap()).unwrap();
    record.helper_pid = None;
    record.child_pid = None;
    commands::write_record(env.data.path(), &record).unwrap();
    std::fs::write(home.join(spec::CREDENTIALS), "c").unwrap();
    let out = accounts
        .cancel(&host, &json!({ "job": job }), env.data(), &tr())
        .unwrap();
    assert_eq!(out["state"], "cancelled");
    assert_eq!(host.count("workspace.close"), 1);
    assert!(!home.exists());
    assert!(env.rows(&accounts, &host).is_empty());
    // 늦은 끝 보고는 결과를 바꾸지 않는다.
    let end = env.report(&accounts, &host, &job, "end", json!({ "code": 0 }));
    assert_eq!(end["state"], "cancelled");
    assert!(env.rows(&accounts, &host).is_empty());
    assert!(
        accounts
            .cancel(&host, &json!({ "job": job }), env.data(), &tr())
            .is_err()
    );
}

#[test]
fn reauthentication_replaces_the_credentials_only_after_success() {
    if KEYCHAIN {
        // 인증 파일을 옮기지 않는다. 아래 `macos_reauthentication_logs_in_at_the_account_home`이 본다.
        return;
    }
    let env = Env::new();
    let accounts = env.accounts();
    let host = Host::default();
    let id = env.add(&accounts, &host, "A");
    let home = resolve::store(env.data.path()).home_path(&id);
    let credentials = home.join(spec::CREDENTIALS);
    let reauth = |code: i64, write: Option<&str>| {
        let out = accounts
            .begin_login(
                &host,
                &json!({ "account": id.as_str() }),
                true,
                env.data(),
                &tr(),
            )
            .unwrap();
        let job = out["job"].as_str().unwrap().to_owned();
        let staging = PathBuf::from(
            env.report(&accounts, &host, &job, "start", json!({ "pid": 1 }))["home"]
                .as_str()
                .unwrap(),
        );
        assert_ne!(staging, home);
        if let Some(text) = write {
            std::fs::write(staging.join(spec::CREDENTIALS), text).unwrap();
        }
        env.report(&accounts, &host, &job, "end", json!({ "code": code }))["state"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(reauth(1, Some("bad")), "failed");
    assert_eq!(std::fs::read_to_string(&credentials).unwrap(), "A");
    assert_eq!(reauth(0, None), "failed");
    assert_eq!(std::fs::read_to_string(&credentials).unwrap(), "A");
    assert_eq!(reauth(0, Some("new")), "done");
    assert_eq!(std::fs::read_to_string(&credentials).unwrap(), "new");
}

/// 로그인이 폴더 경로에 묶이므로 계정 홈에서 다시 로그인하고, 끝나면 빈 스테이징을 남기지 않는다.
#[cfg(target_os = "macos")]
#[test]
fn macos_reauthentication_logs_in_at_the_account_home() {
    let env = Env::new();
    let accounts = env.accounts();
    let host = Host::default();
    let id = env.add(&accounts, &host, "A");
    let home = resolve::store(env.data.path()).home_path(&id);
    for (code, expected) in [(1, "failed"), (0, "done")] {
        let params = json!({ "account": id.as_str() });
        let out = accounts
            .begin_login(&host, &params, true, env.data(), &tr())
            .unwrap();
        let job = out["job"].as_str().unwrap().to_owned();
        let record = commands::read_record(env.data.path(), &JobId::parse(&job).unwrap()).unwrap();
        let start = env.report(&accounts, &host, &job, "start", json!({ "pid": 1 }));
        assert_eq!(start["home"], json!(home));
        assert_ne!(record.resource, home);
        let end = env.report(&accounts, &host, &job, "end", json!({ "code": code }));
        assert_eq!(end["state"], expected);
        assert!(!record.resource.exists());
        assert!(home.is_dir());
        assert_eq!(env.rows(&accounts, &host).len(), 1);
    }
}

#[test]
fn the_default_account_cannot_be_deleted_and_others_can() {
    let env = Env::new();
    let accounts = env.accounts();
    let host = Host::default();
    let a = env.add(&accounts, &host, "A");
    let b = env.add(&accounts, &host, "B");
    accounts
        .set_default(&json!({ "account": a.as_str() }), env.data(), &tr())
        .unwrap();
    let err = accounts
        .delete(&host, &json!({ "account": a.as_str() }), env.data(), &tr())
        .unwrap_err();
    assert!(err.message.contains(a.as_str()));
    assert_eq!(env.rows(&accounts, &host).len(), 2);
    let list = accounts.list(&host, env.data(), &tr()).unwrap();
    assert_eq!(list["default"], a.as_str());

    let home_b = resolve::store(env.data.path()).home_path(&b);
    let before = std::fs::read(env.root.path().join("settings.json")).unwrap();
    accounts
        .delete(&host, &json!({ "account": b.as_str() }), env.data(), &tr())
        .unwrap();
    assert!(!home_b.exists());
    let rows = env.rows(&accounts, &host);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], a.as_str());
    // 공유 설정과 다른 계정의 인증은 그대로다.
    assert_eq!(
        std::fs::read(env.root.path().join("settings.json")).unwrap(),
        before
    );
    let home_a = resolve::store(env.data.path()).home_path(&a);
    assert_eq!(
        std::fs::read_to_string(home_a.join(spec::CREDENTIALS)).unwrap(),
        "A"
    );

    accounts
        .set_default(&json!({ "account": "system" }), env.data(), &tr())
        .unwrap();
    accounts
        .delete(&host, &json!({ "account": a.as_str() }), env.data(), &tr())
        .unwrap();
    assert!(env.rows(&accounts, &host).is_empty());
    assert!(
        accounts
            .set_default(&json!({ "account": a.as_str() }), env.data(), &tr())
            .is_err()
    );
    assert!(
        accounts
            .delete(&host, &json!({ "account": "system" }), env.data(), &tr())
            .is_err()
    );
}

#[test]
fn names_are_checked_before_a_terminal_opens() {
    let env = Env::new();
    let accounts = env.accounts();
    let host = Host::default();
    env.add(&accounts, &host, "Same");
    let before = host.count("workspace.create");
    for name in ["", "  ", "same", " SAME "] {
        assert!(
            accounts
                .begin_login(&host, &json!({ "name": name }), false, env.data(), &tr())
                .is_err(),
            "{name:?}"
        );
    }
    assert_eq!(host.count("workspace.create"), before);
    assert!(accounts.list(&host, None, &tr()).is_err());
}

/// 재시작 뒤: 앞 프로세스의 작업은 보류되고, helper가 살아 있는 동안 자원을 지우지 않으며, 끝난 뒤에야
/// 회수한다. 재시작 뒤 온 끝 보고는 게시하지 않는다.
#[cfg(unix)]
#[test]
fn a_login_from_before_a_restart_is_deferred_and_reclaimed_after_its_helper_ends() {
    let env = Env::new();
    let host = Host::default();
    let before = env.accounts();
    let mut login = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let (job, home) = env.start_add_as(&before, &host, "Old", login.id());
    std::fs::write(home.join(spec::CREDENTIALS), "c").unwrap();
    drop(before);

    let after = env.accounts();
    host.exists.set(Some(true));
    assert_eq!(state(&after, &host, &env, &job), "deferred");
    assert!(home.exists());
    let end = env.report(&after, &host, &job, "end", json!({ "code": 0 }));
    assert_eq!(end["state"], "abandoned");
    assert!(env.rows(&after, &host).is_empty());
    assert!(home.exists(), "the helper is still alive");

    // helper와 로그인 자식이 끝났다.
    login.kill().unwrap();
    login.wait().unwrap();
    let job_id = JobId::parse(&job).unwrap();
    host.exists.set(Some(false));
    assert!(
        after
            .status(&host, &json!({ "job": job }), env.data(), &tr())
            .is_err()
    );
    assert!(!home.exists());
    assert!(env.rows(&after, &host).is_empty());
    assert!(commands::read_record(env.data.path(), &job_id).is_none());
}

#[test]
fn cancelling_a_deferred_login_reclaims_it_once_the_terminal_is_gone() {
    let env = Env::new();
    let host = Host::default();
    let before = env.accounts();
    let out = before
        .begin_login(&host, &json!({ "name": "Pend" }), false, env.data(), &tr())
        .unwrap();
    let job = out["job"].as_str().unwrap().to_owned();
    drop(before);
    let after = env.accounts();
    // 로그인 터미널이 있다: helper가 아직 보고하지 않았을 뿐일 수 있어 보류한다.
    host.exists.set(Some(true));
    assert_eq!(state(&after, &host, &env, &job), "deferred");
    // 조회 실패도 보류다.
    host.exists.set(None);
    assert_eq!(state(&after, &host, &env, &job), "deferred");
    // 취소가 터미널을 닫으면 회수된다.
    host.exists.set(Some(false));
    let out = after
        .cancel(&host, &json!({ "job": job }), env.data(), &tr())
        .unwrap();
    assert_eq!(out["state"], "cancelled", "{out}");
    assert!(out.get("warning").is_none(), "{out}");
    assert!(host.count("workspace.close") >= 1);
    assert!(env.rows(&after, &host).is_empty());
}

#[test]
fn login_liveness_reads_the_record_of_the_same_resource() {
    let env = Env::new();
    let host = Host::default();
    let resource = env.data.path().join("accounts/home-x");
    let record = JobRecord {
        job: "0123456789abcdef0123456789abcdef".into(),
        resource: resource.clone(),
        surface: Some(7),
        child_pid: Some(std::process::id()),
        child_start: super::meta::process_start(std::process::id()),
        ..JobRecord::default()
    };
    commands::write_record(env.data.path(), &record).unwrap();
    let res = JobResources {
        home: Some(resource.clone()),
        staging: None,
    };
    let mark = |pid| ProcessMark {
        pid,
        pgid: None,
        job: false,
    };
    let alive = |m: Option<&ProcessMark>, r: &JobResources| {
        commands::login_alive(&host, env.data.path(), m, r)
    };
    #[cfg(target_os = "linux")]
    {
        assert_eq!(
            alive(Some(&mark(std::process::id())), &res),
            JobLiveness::Alive
        );
        // 같은 pid라도 시작 시각이 다르면 다른 프로세스다.
        let mut other = record.clone();
        other.child_start = other.child_start.map(|s| s + 1);
        commands::write_record(env.data.path(), &other).unwrap();
        assert_eq!(
            alive(Some(&mark(std::process::id())), &res),
            JobLiveness::Gone
        );
    }
    // 기록에 없는 pid: 살아 있으면 판정하지 않는다, 없으면 끝났다.
    assert_eq!(alive(Some(&mark(1)), &res), JobLiveness::Unknown);
    assert_eq!(
        alive(Some(&mark(dead_pid())), &res),
        if cfg!(unix) {
            JobLiveness::Gone
        } else {
            JobLiveness::Unknown
        }
    );
    // 표지에 pid가 없으면 로그인 터미널로 본다.
    host.exists.set(Some(true));
    assert_eq!(alive(None, &res), JobLiveness::Alive);
    host.exists.set(Some(false));
    assert_eq!(alive(None, &res), JobLiveness::Gone);
    host.exists.set(None);
    assert_eq!(alive(None, &res), JobLiveness::Unknown);
    // 기록이 없는 자원은 판정하지 않는다.
    let elsewhere = JobResources {
        home: Some(env.data.path().join("accounts/other")),
        staging: None,
    };
    host.exists.set(Some(false));
    assert_eq!(alive(None, &elsewhere), JobLiveness::Unknown);
}

#[test]
fn a_zero_exit_counts_only_with_a_credentials_file() {
    use tasty_plugin_agent_common::accounts::{LoginFailure, LoginOutcome};
    let dir = tempfile::tempdir().unwrap();
    if !KEYCHAIN {
        assert_eq!(
            commands::login_outcome(Some(0), false, dir.path()),
            LoginOutcome::Failed(LoginFailure::Exited { code: Some(0) })
        );
    }
    std::fs::write(dir.path().join(spec::CREDENTIALS), "c").unwrap();
    assert_eq!(
        commands::login_outcome(Some(0), false, dir.path()),
        LoginOutcome::Success
    );
    assert_eq!(
        commands::login_outcome(Some(2), false, dir.path()),
        LoginOutcome::Failed(LoginFailure::Exited { code: Some(2) })
    );
    assert_eq!(
        commands::login_outcome(None, true, dir.path()),
        LoginOutcome::Failed(LoginFailure::SpawnFailed)
    );
}

/// 끝난 프로세스의 pid.
fn dead_pid() -> u32 {
    let mut child = std::process::Command::new(if cfg!(windows) { "cmd" } else { "true" })
        .args(if cfg!(windows) {
            &["/c", "exit"][..]
        } else {
            &[][..]
        })
        .spawn()
        .unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}
