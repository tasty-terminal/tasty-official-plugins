//! 계정 명령 시험. 로그인은 가짜 `codex`(받은 `CODEX_HOME`·argv를 기록하는 셸 스크립트)로만 한다.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tasty_plugin_sdk::i18n::Translator;

use super::Accounts;

pub(crate) fn tr() -> Translator {
    Translator::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("lang"), "en")
}

/// 가짜 codex. `mode` 파일: ok(인증 파일을 쓰고 0), noauth(0만), fail(3), hang(끝나지 않음).
pub(crate) struct FakeCodex {
    pub dir: tempfile::TempDir,
}

impl FakeCodex {
    pub(crate) fn new(mode: &str) -> FakeCodex {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("codex");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nD='{d}'\nprintf '%s\\n' \"CODEX_HOME=$CODEX_HOME\" \"$@\" >> \"$D/calls\"\nprintf -- '--\\n' >> \"$D/calls\"\ncase \"$(cat \"$D/mode\")\" in\nok) printf '{{}}' > \"$CODEX_HOME/auth.json\"; exit 0;;\nnoauth) exit 0;;\nfail) exit 3;;\nhang) exec sleep 600;;\nesac\n",
                d = dir.path().display()
            ),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(dir.path().join("mode"), mode).unwrap();
        FakeCodex { dir }
    }

    pub(crate) fn command(&self) -> super::CodexCommand {
        let script = self.dir.path().join("codex");
        Arc::new(move || Ok(Command::new(&script)))
    }

    pub(crate) fn calls(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("calls")).unwrap_or_default()
    }
}

pub(crate) struct Fixture {
    pub data: tempfile::TempDir,
    pub root: PathBuf,
    pub codex: FakeCodex,
    pub accounts: Arc<Accounts>,
}

/// 공유 루트를 기록해 둔 데이터 폴더. `config`가 있으면 공유 루트 `config.toml`로 쓴다.
pub(crate) fn fixture(mode: &str, config: Option<&str>, managed: Vec<PathBuf>) -> Fixture {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("system-home");
    std::fs::create_dir_all(&root).unwrap();
    if let Some(config) = config {
        std::fs::write(root.join("config.toml"), config).unwrap();
    }
    std::fs::write(
        data.path().join("accounts-share-root.json"),
        json!({"root": root}).to_string(),
    )
    .unwrap();
    let codex = FakeCodex::new(mode);
    let mut accounts = Accounts::with(data.path(), codex.command(), managed);
    accounts.set_login_timeout(Duration::from_secs(20));
    Fixture {
        data,
        root,
        codex,
        accounts: Arc::new(accounts),
    }
}

/// Tasty 훅이 모두 든 설정.
pub(crate) fn hooked_config() -> String {
    let merged = crate::install::merge_install(toml::Value::Table(Default::default()));
    toml::to_string_pretty(&merged).unwrap()
}

pub(crate) fn wait_done(accounts: &Accounts, job: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let status = accounts
            .handle_login_status(&json!({"job": job}), &tr())
            .unwrap();
        if status["state"] != "signing_in" {
            return status;
        }
        assert!(Instant::now() < deadline, "login did not end: {status}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 이름으로 계정을 추가하고 ID를 돌려준다.
pub(crate) fn add(accounts: &Arc<Accounts>, name: &str) -> String {
    let job = accounts
        .handle_login(&json!({"name": name}), &tr())
        .unwrap();
    let done = wait_done(accounts, job["job_id"].as_str().unwrap());
    assert_eq!(done["state"], "done", "{done}");
    done["account"].as_str().unwrap().to_owned()
}

#[test]
fn an_add_logs_in_inside_the_new_home_and_lists_the_account_only_after_success() {
    let f = fixture("ok", Some(&hooked_config()), Vec::new());
    let before = f.accounts.handle_list(&tr()).unwrap();
    assert_eq!(before["rows"], json!([]));
    assert_eq!(before["default"], "system");
    let id = add(&f.accounts, "Work");
    let home = f.data.path().join("accounts").join(&id);
    let calls = f.codex.calls();
    assert!(
        calls.contains(&format!("CODEX_HOME={}\n", home.display())),
        "{calls}"
    );
    assert!(
        calls.contains("-c\ncli_auth_credentials_store=\"file\"\nlogin\n"),
        "{calls}"
    );
    let list = f.accounts.handle_list(&tr()).unwrap();
    assert_eq!(list["rows"][0]["id"], id.as_str());
    assert_eq!(list["rows"][0]["name"], "Work");
    assert_eq!(list["rows"][0]["status"], "ready");
    assert_eq!(list["rows"][0]["share"]["required"], "ok");
    // 훅 검토는 계정 홈 경로로 따로 기록된다.
    assert_eq!(list["rows"][0]["hooks_trust"], "needs_review");
    assert!(list["revision"].as_u64().unwrap() > before["revision"].as_u64().unwrap());
    // 공유 항목은 공유 루트를 가리키고 인증 파일은 홈 고유다.
    assert!(
        std::fs::symlink_metadata(home.join("config.toml"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        !std::fs::symlink_metadata(home.join("auth.json"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(!f.root.join("auth.json").exists());
}

#[test]
fn a_login_that_writes_no_credential_file_adds_nothing() {
    let f = fixture("noauth", Some(&hooked_config()), Vec::new());
    let job = f
        .accounts
        .handle_login(&json!({"name": "Work"}), &tr())
        .unwrap();
    let done = wait_done(&f.accounts, job["job_id"].as_str().unwrap());
    assert_eq!(done["state"], "failed");
    assert_eq!(done["reason"], "login_unsupported");
    assert_eq!(f.accounts.handle_list(&tr()).unwrap()["rows"], json!([]));
}

#[test]
fn a_failed_login_adds_nothing() {
    let f = fixture("fail", Some(&hooked_config()), Vec::new());
    let job = f
        .accounts
        .handle_login(&json!({"name": "Work"}), &tr())
        .unwrap();
    let done = wait_done(&f.accounts, job["job_id"].as_str().unwrap());
    assert_eq!(done["state"], "failed");
    assert_eq!(done["reason"], "login_exited:3");
    assert_eq!(f.accounts.handle_list(&tr()).unwrap()["rows"], json!([]));
}

#[test]
fn cancelling_a_login_ends_its_process_and_adds_nothing() {
    let f = fixture("hang", Some(&hooked_config()), Vec::new());
    let job = f
        .accounts
        .handle_login(&json!({"name": "Work"}), &tr())
        .unwrap();
    let job = job["job_id"].as_str().unwrap();
    f.accounts
        .handle_login_cancel(&json!({"job": job}), &tr())
        .unwrap();
    let done = wait_done(&f.accounts, job);
    assert_eq!(done["state"], "cancelled");
    assert_eq!(f.accounts.handle_list(&tr()).unwrap()["rows"], json!([]));
}

#[test]
fn a_reauth_signs_in_inside_the_staging_home() {
    let f = fixture("ok", Some(&hooked_config()), Vec::new());
    let id = add(&f.accounts, "Work");
    let job = f
        .accounts
        .handle_login(&json!({"account": id}), &tr())
        .unwrap();
    let job = job["job_id"].as_str().unwrap().to_owned();
    let done = wait_done(&f.accounts, &job);
    assert_eq!(done["state"], "done", "{done}");
    assert_eq!(done["kind"], "reauth");
    let staging = f.data.path().join("accounts").join(".staging").join(&job);
    assert!(
        f.codex
            .calls()
            .contains(&format!("CODEX_HOME={}\n", staging.display())),
        "{}",
        f.codex.calls()
    );
}

#[test]
fn a_non_file_credential_store_starts_no_login() {
    let f = fixture(
        "ok",
        Some(&format!(
            "cli_auth_credentials_store = \"keyring\"\n{}",
            hooked_config()
        )),
        Vec::new(),
    );
    assert!(
        f.accounts
            .handle_login(&json!({"name": "Work"}), &tr())
            .is_err()
    );
    assert_eq!(f.codex.calls(), "");

    let managed = tempfile::tempdir().unwrap();
    let requirements = managed.path().join("requirements.toml");
    std::fs::write(&requirements, "cli_auth_credentials_store = \"auto\"\n").unwrap();
    let f = fixture("ok", Some(&hooked_config()), vec![requirements]);
    assert!(
        f.accounts
            .handle_login(&json!({"name": "Work"}), &tr())
            .is_err()
    );
    assert_eq!(f.codex.calls(), "");
}

#[test]
fn the_default_account_cannot_be_deleted_and_others_can() {
    let f = fixture("ok", Some(&hooked_config()), Vec::new());
    let a = add(&f.accounts, "A");
    let b = add(&f.accounts, "B");
    f.accounts
        .handle_set_default(&json!({"account": a}), &tr())
        .unwrap();
    assert_eq!(
        f.accounts.handle_list(&tr()).unwrap()["default"],
        a.as_str()
    );
    let refused = f
        .accounts
        .handle_delete(&json!({"account": a}), &tr())
        .unwrap_err();
    assert!(
        format!("{refused:?}").contains("default account cannot be deleted"),
        "{refused:?}"
    );
    f.accounts
        .handle_delete(&json!({"account": b}), &tr())
        .unwrap();
    let list = f.accounts.handle_list(&tr()).unwrap();
    assert_eq!(list["rows"].as_array().unwrap().len(), 1);
    assert!(!f.data.path().join("accounts").join(&b).exists());
    assert!(
        f.accounts
            .handle_set_default(&json!({"account": b}), &tr())
            .is_err()
    );
    f.accounts
        .handle_set_default(&json!({"account": "system"}), &tr())
        .unwrap();
}

#[test]
fn the_required_share_reports_a_missing_config_and_missing_hooks() {
    let f = fixture("ok", None, Vec::new());
    let id = add(&f.accounts, "A");
    let list = f.accounts.handle_list(&tr()).unwrap();
    assert_eq!(list["rows"][0]["share"]["required"], "config_missing");
    std::fs::write(f.root.join("config.toml"), "model = \"x\"\n").unwrap();
    let home = f.data.path().join("accounts").join(&id);
    // 루트 설정이 생기기 전에 추가된 홈에는 링크가 없다.
    assert_eq!(
        super::share::required_read_only(&f.root, &home),
        super::share::Required::Unlinked
    );
    std::fs::write(home.join("config.toml"), "").unwrap();
    assert_eq!(
        super::share::required_read_only(&f.root, &home),
        super::share::Required::Conflict
    );
    std::fs::remove_file(home.join("config.toml")).unwrap();
    std::os::unix::fs::symlink(f.root.join("config.toml"), home.join("config.toml")).unwrap();
    assert_eq!(
        super::share::required_read_only(&f.root, &home),
        super::share::Required::HooksMissing
    );
    std::fs::write(f.root.join("config.toml"), hooked_config()).unwrap();
    assert_eq!(
        super::share::required_read_only(&f.root, &home),
        super::share::Required::Ok
    );
}

#[test]
fn an_add_reports_its_required_share_in_the_login_status() {
    let f = fixture("ok", Some("model = \"x\"\n"), Vec::new());
    let job = f
        .accounts
        .handle_login(&json!({"name": "A"}), &tr())
        .unwrap();
    let done = wait_done(&f.accounts, job["job_id"].as_str().unwrap());
    assert_eq!(done["state"], "done");
    assert_eq!(done["share"]["required"], "hooks_missing");
    let list = f.accounts.handle_list(&tr()).unwrap();
    assert_eq!(list["rows"][0]["share"]["required"], "hooks_missing");
}

#[test]
fn the_share_root_is_fixed_once_and_kept() {
    let data = tempfile::tempdir().unwrap();
    std::fs::write(
        data.path().join("accounts-share-root.json"),
        json!({"root": "/first"}).to_string(),
    )
    .unwrap();
    assert_eq!(
        super::share::fix_root(data.path()).unwrap(),
        PathBuf::from("/first")
    );
}

/// 오류 문구의 자리표시자는 값으로 채운다.
#[test]
fn an_unreadable_store_names_the_cause_in_the_message() {
    let f = fixture("ok", Some(&hooked_config()), Vec::new());
    std::fs::create_dir_all(f.data.path().join("accounts")).unwrap();
    std::fs::write(
        f.data.path().join("accounts").join("accounts.json"),
        "not json",
    )
    .unwrap();
    let err = f.accounts.handle_list(&tr()).unwrap_err();
    assert!(!err.message.contains("{detail}"), "{}", err.message);
    assert!(err.message.contains("Corrupt"), "{}", err.message);
}

/// 계정 창 페이지의 요청은 계정 명령과 같은 저장소에 닿고, 재시작은 없다.
#[test]
fn the_accounts_page_signs_in_cancels_and_selects_but_never_restarts() {
    use tasty_account_picker::Request;
    let f = fixture("ok", Some(&hooked_config()), Vec::new());
    let id = add(&f.accounts, "Work");
    std::fs::write(f.codex.dir.path().join("mode"), "hang").unwrap();
    let page = |request: Request| f.accounts.handle_page(&request, &tr());

    let started = page(Request::Add("New".into())).unwrap();
    let job = started["job_id"].as_str().unwrap().to_owned();
    let status = page(Request::Status(job.clone())).unwrap();
    assert_eq!(status["state"], "signing_in");
    page(Request::Cancel(job.clone())).unwrap();
    wait_done(&f.accounts, &job);
    let status = page(Request::Status(job)).unwrap();
    assert_eq!(status["state"], "cancelled");
    let list = page(Request::List).unwrap();
    assert_eq!(list["rows"].as_array().unwrap().len(), 1);
    assert_eq!(list["default"], "system");

    page(Request::Select(id.clone())).unwrap();
    assert_eq!(page(Request::List).unwrap()["default"], id.as_str());
    assert!(page(Request::Restart).is_err());
}
