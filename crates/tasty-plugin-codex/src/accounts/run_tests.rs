//! 계정으로 세션을 여는 경로의 시험: 새 실행(spawn)·respawn·reboot 줄, 저장 복원 줄, `session-open`.
//! 로그인은 가짜 `codex`로만 한다([`super::tests`]).

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tasty_plugin_agent_common::host_call::HostCall;

use super::share;
use super::tests::{add, fixture, hooked_config, tr};
use crate::delivery::testing::Fixture;
use crate::session::registry;

/// 호출을 기록하는 호스트. `terminal.children`은 `children`을 돌려준다.
#[derive(Default)]
struct Host {
    calls: RefCell<Vec<(String, Value)>>,
    children: RefCell<Vec<Value>>,
    respawned: RefCell<Option<u32>>,
}

impl HostCall for Host {
    fn call(&self, method: &str, params: Value) -> Result<Value, tasty_plugin_sdk::PluginError> {
        let toggle = params["storage_key"] == "auto_bypass";
        self.calls
            .borrow_mut()
            .push((method.to_string(), params.clone()));
        Ok(match method {
            "terminal.spawn" => json!({"child_surface_id": 40, "child_index": 1}),
            "terminal.respawn" => {
                let surface = self.respawned.borrow().unwrap_or(41);
                json!({"child_surface_id": surface, "child_index": params["child"]})
            }
            "terminal.children" => json!({"children": *self.children.borrow()}),
            "settings.get_plugin_setting" if toggle => json!({"value": null}),
            "settings.get_plugin_setting" => json!({"value": "inherit"}),
            _ => json!({}),
        })
    }
}

impl Host {
    fn count(&self, method: &str) -> usize {
        self.calls
            .borrow()
            .iter()
            .filter(|(m, _)| m == method)
            .count()
    }

    /// 터미널에 보낸 명령 줄.
    fn sent(&self) -> Vec<String> {
        self.calls
            .borrow()
            .iter()
            .filter(|(m, _)| m == "surface.send")
            .map(|(_, p)| p["text"].as_str().unwrap_or_default().to_string())
            .collect()
    }
}

/// A·B 두 계정(기본 B)과 그 저장소를 쓰는 전달 준비물.
struct TwoAccounts {
    acc: super::tests::Fixture,
    fx: Fixture,
    a: String,
    b: String,
}

fn two_accounts() -> TwoAccounts {
    let acc = fixture("ok", Some(&hooked_config()), Vec::new());
    let a = add(&acc.accounts, "a");
    let b = add(&acc.accounts, "b");
    acc.accounts
        .handle_set_default(&json!({"account": b}), &tr())
        .unwrap();
    let mut fx = Fixture::new();
    fx.accounts = Some(acc.accounts.clone());
    TwoAccounts { acc, fx, a, b }
}

fn spawn(t: &TwoAccounts, host: &Host, params: Value) -> Result<Value, String> {
    t.fx.with(|d| crate::handlers::handle_spawn(host, &params, &t.fx.tr, d))
        .map_err(|e| e.message)
}

fn respawn(t: &TwoAccounts, host: &Host) -> Result<Value, String> {
    let params = json!({"surface": 7, "child": 1});
    t.fx.with(|d| crate::handlers::handle_respawn(host, &params, &t.fx.tr, d))
        .map_err(|e| e.message)
}

/// 자식 surface의 현재 세대를 그 계정으로 기록한다.
fn record(t: &TwoAccounts, surface: u32, account: Option<&str>) -> registry::Session {
    registry::open_session_with(
        t.fx.root(),
        surface,
        None,
        Vec::new(),
        registry::Opening {
            account: account.map(str::to_string),
            ..registry::Opening::default()
        },
        &|_| false,
    )
    .unwrap_or_else(|_| panic!("open session"))
}

/// 새 실행은 인자가 없으면 기본 계정(B), 명시하면 그 계정으로 줄을 만든다.
#[test]
fn a_new_child_runs_with_the_default_account_or_the_one_named() {
    let t = two_accounts();
    for (account, want) in [
        (None, t.b.as_str()),
        (Some(t.a.as_str()), t.a.as_str()),
        (Some("system"), "system"),
    ] {
        let host = Host::default();
        let mut params = json!({"surface": 7, "workspace": "1"});
        if let Some(account) = account {
            params["account"] = json!(account);
        }
        spawn(&t, &host, params).unwrap();
        let sent = host.sent();
        assert_eq!(sent.len(), 1);
        assert!(
            sent[0].contains(&format!(" session --account '{want}'")),
            "{account:?}: {}",
            sent[0]
        );
    }
}

/// 해석에 실패하면 자식을 만들지 않는다(없는 ID, 읽을 수 없는 저장소).
#[test]
fn a_new_child_is_not_created_when_its_account_cannot_be_resolved() {
    let t = two_accounts();
    let host = Host::default();
    let missing = "0123456789abcdef0123456789abcdef";
    let err = spawn(
        &t,
        &host,
        json!({"surface": 7, "workspace": "1", "account": missing}),
    )
    .unwrap_err();
    assert!(err.contains("No Codex account"), "{err}");
    assert!(
        spawn(
            &t,
            &host,
            json!({"surface": 7, "workspace": "1", "account": "x"})
        )
        .is_err()
    );
    std::fs::write(
        t.acc.data.path().join("accounts").join("accounts.json"),
        "not json",
    )
    .unwrap();
    let err = spawn(&t, &host, json!({"surface": 7, "workspace": "1"})).unwrap_err();
    assert!(err.contains("account store"), "{err}");
    assert_eq!(host.count("terminal.spawn"), 0);
    assert_eq!(host.count("surface.send"), 0);
}

/// respawn은 기본 계정이 아니라 index로 찾은 자식의 세대 기록 계정으로 연다.
#[test]
fn a_respawn_keeps_the_account_recorded_for_the_child() {
    let t = two_accounts();
    record(&t, 41, Some(&t.a));
    let host = Host::default();
    host.children
        .borrow_mut()
        .push(json!({"surface_id": 41, "index": 1}));
    respawn(&t, &host).unwrap();
    let sent = host.sent();
    assert!(
        sent[0].contains(&format!(" session --account '{}'", t.a)),
        "{}",
        sent[0]
    );

    // 계정 필드가 없는 옛 기록은 System default다(기본 계정 B가 아니다).
    let t = two_accounts();
    record(&t, 41, None);
    let host = Host::default();
    host.children
        .borrow_mut()
        .push(json!({"surface_id": 41, "index": 1}));
    respawn(&t, &host).unwrap();
    assert!(
        host.sent()[0].contains(" session --account 'system'"),
        "{}",
        host.sent()[0]
    );
}

/// respawn의 계정을 정할 수 없으면 `terminal.respawn`을 부르지 않는다. 조회한 자식과 재시작한
/// 자식이 다르면 명령을 보내지 않는다.
#[test]
fn a_respawn_stops_before_restarting_when_the_account_is_unknown() {
    let t = two_accounts();
    record(&t, 41, Some(&t.a));
    t.acc
        .accounts
        .handle_delete(&json!({"account": t.a}), &tr())
        .unwrap();
    let host = Host::default();
    host.children
        .borrow_mut()
        .push(json!({"surface_id": 41, "index": 1}));
    assert!(respawn(&t, &host).is_err());
    assert_eq!(host.count("terminal.respawn"), 0);
    assert_eq!(host.count("terminal.children"), 1);

    // index에 맞는 자식이 없다.
    let host = Host::default();
    assert!(respawn(&t, &host).is_err());
    assert_eq!(host.count("terminal.respawn"), 0);

    // 조회 뒤 다른 자식이 재시작됐다.
    record(&t, 41, Some(&t.b));
    let host = Host::default();
    host.children
        .borrow_mut()
        .push(json!({"surface_id": 41, "index": 1}));
    *host.respawned.borrow_mut() = Some(42);
    let err = respawn(&t, &host).unwrap_err();
    assert!(err.contains("changed"), "{err}");
    assert_eq!(host.count("surface.send"), 0);
}

/// reboot 줄은 기록의 계정을 적는다.
#[test]
fn a_reboot_line_names_the_recorded_account() {
    let thread = "019f55e7-3dfa-7a00-8000-0123456789ab";
    let id = "0123456789abcdef0123456789abcdef";
    let line = crate::reboot::resume_command(thread, "", Some(id)).unwrap();
    assert!(
        line.contains(&format!(" session --account '{id}' --resume '{thread}'")),
        "{line}"
    );
    assert!(
        !crate::reboot::resume_command(thread, "", None)
            .unwrap()
            .contains("--account")
    );
}

/// 저장 복원 줄은 두 갈래 모두 기록의 계정을 적는다. 기본 계정을 바꿔도 기록은 그대로다.
#[test]
fn both_restore_lines_name_the_recorded_account() {
    let t = two_accounts();
    let thread = "019f55e7-3dfa-7a00-8000-0123456789ab";
    let mut session = record(&t, 30, Some(&t.a));
    t.acc
        .accounts
        .handle_set_default(&json!({"account": "system"}), &tr())
        .unwrap();
    let line = crate::session::restore_line(&session, thread).unwrap();
    assert!(
        line.contains(&format!(" session --account '{}' --resume '{thread}'", t.a)),
        "{line}"
    );
    session.native_args = Some(vec!["-a".into(), "never".into()]);
    let line = crate::session::restore_line(&session, thread).unwrap();
    assert!(
        line.contains(&format!(" terminal --account '{}' resume '{thread}'", t.a)),
        "{line}"
    );
    // 계정 필드 이전 기록은 줄에 적지 않는다(복원하면 System default).
    session.account = None;
    assert!(
        !crate::session::restore_line(&session, thread)
            .unwrap()
            .contains("--account")
    );
}

fn open(
    accounts: &super::Accounts,
    root: &Path,
    host: &Host,
    params: Value,
) -> Result<Value, String> {
    crate::session::handle_open(host, Some(accounts), root, &params, &tr()).map_err(|e| e.message)
}

/// 등록 계정 세대: 응답에 그 계정 홈과 공유 루트가 있고, 기록에 계정과 홈이 있다.
#[test]
fn an_account_session_opens_with_the_home_of_its_account() {
    let acc = fixture("ok", Some(&hooked_config()), Vec::new());
    let a = add(&acc.accounts, "a");
    let state = tempfile::tempdir().unwrap();
    let host = Host::default();
    let opened = open(
        &acc.accounts,
        state.path(),
        &host,
        json!({"surface": 9, "account": a, "system_home": "/elsewhere/.codex"}),
    )
    .unwrap();
    let id = tasty_plugin_agent_common::accounts::AccountId::parse(&a).unwrap();
    let home = share::home_key(&acc.accounts.store.home_path(&id));
    assert_eq!(opened["codex_home"], json!(home));
    assert_eq!(opened["sqlite_home"], json!(share::home_key(&acc.root)));
    let generation = registry::current_gen(state.path(), 9).unwrap().unwrap();
    let session = registry::read_session(state.path(), &generation)
        .unwrap()
        .unwrap();
    assert_eq!(session.account.as_deref(), Some(a.as_str()));
    assert_eq!(session.codex_home, Some(home.clone()));
    assert!(
        std::fs::symlink_metadata(home.join("config.toml"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(host.count("notification.create"), 0);
}

/// 계정 없는 줄(계정 기능 이전의 복원)은 System default: 홈을 주지 않고 helper의 홈 키를 기록한다.
#[test]
fn a_line_without_an_account_opens_with_the_shell_home() {
    let acc = fixture("ok", Some(&hooked_config()), Vec::new());
    let b = add(&acc.accounts, "b");
    acc.accounts
        .handle_set_default(&json!({"account": b}), &tr())
        .unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = Host::default();
    let opened = open(
        &acc.accounts,
        state.path(),
        &host,
        json!({"surface": 9, "system_home": "/shell/.codex"}),
    )
    .unwrap();
    assert!(opened.get("codex_home").is_none(), "{opened}");
    assert!(opened.get("sqlite_home").is_none(), "{opened}");
    let generation = registry::current_gen(state.path(), 9).unwrap().unwrap();
    let session = registry::read_session(state.path(), &generation)
        .unwrap()
        .unwrap();
    assert_eq!(session.account.as_deref(), Some("system"));
    assert_eq!(session.codex_home, Some(PathBuf::from("/shell/.codex")));
    assert!(
        open(
            &acc.accounts,
            state.path(),
            &host,
            json!({"surface": 9, "system_home": "relative"})
        )
        .is_err()
    );
}

/// 계정 홈을 열 수 없으면 알림 1건과 오류이고, 세대를 등록하지 않는다.
#[test]
fn a_session_that_cannot_use_its_account_is_refused_with_one_notice() {
    let acc = fixture("ok", Some(&hooked_config()), Vec::new());
    let state = tempfile::tempdir().unwrap();
    let host = Host::default();
    let err = open(
        &acc.accounts,
        state.path(),
        &host,
        json!({"surface": 9, "account": "0123456789abcdef0123456789abcdef"}),
    )
    .unwrap_err();
    assert!(err.contains("No Codex account"), "{err}");
    assert_eq!(host.count("notification.create"), 1);
    assert_eq!(registry::current_gen(state.path(), 9).unwrap(), None);
    let notice = &host.calls.borrow()[0].1;
    assert_eq!(notice["surface_id"], json!(9));

    // 공유 설정에 Tasty 훅이 없다(uninstall 뒤).
    let acc = fixture("ok", Some("model = \"x\"\n"), Vec::new());
    let a = add(&acc.accounts, "a");
    let host = Host::default();
    let err = open(
        &acc.accounts,
        state.path(),
        &host,
        json!({"surface": 9, "account": a}),
    )
    .unwrap_err();
    assert!(err.contains("hooks_missing"), "{err}");
    assert!(err.contains(&acc.root.display().to_string()), "{err}");
    assert_eq!(host.count("notification.create"), 1);
    assert_eq!(registry::current_gen(state.path(), 9).unwrap(), None);
}

/// helper가 보낸 System default 홈은 계정 홈의 링크 대상을 바꾸지 않는다(공유 루트는 기록된 값).
#[test]
fn the_shell_home_of_a_helper_never_moves_the_shared_root() {
    let acc = fixture("ok", Some(&hooked_config()), Vec::new());
    let a = add(&acc.accounts, "a");
    let id = tasty_plugin_agent_common::accounts::AccountId::parse(&a).unwrap();
    let link = acc.accounts.store.home_path(&id).join("config.toml");
    let before = std::fs::read_link(&link).unwrap();
    let state = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    for system_home in [other.path(), acc.root.as_path()] {
        open(
            &acc.accounts,
            state.path(),
            &Host::default(),
            json!({"surface": 9, "account": a, "system_home": system_home}),
        )
        .unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), before);
    }
}

/// 셸 통합 함수가 감싼 실행(셸 표지)은 기본 계정으로 연다. 기본을 읽지 못하면 알림 1건과 오류다.
#[test]
fn a_shell_run_opens_with_the_default_account() {
    let acc = fixture("ok", Some(&hooked_config()), Vec::new());
    let b = add(&acc.accounts, "b");
    acc.accounts
        .handle_set_default(&json!({"account": b}), &tr())
        .unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = Host::default();
    let opened = open(
        &acc.accounts,
        state.path(),
        &host,
        json!({"surface": 9, "account_default": true, "system_home": "/shell/.codex"}),
    )
    .unwrap();
    let id = tasty_plugin_agent_common::accounts::AccountId::parse(&b).unwrap();
    assert_eq!(
        opened["codex_home"],
        json!(share::home_key(&acc.accounts.store.home_path(&id)))
    );
    let generation = registry::current_gen(state.path(), 9).unwrap().unwrap();
    let session = registry::read_session(state.path(), &generation)
        .unwrap()
        .unwrap();
    assert_eq!(session.account.as_deref(), Some(b.as_str()));

    // 기본이 System default면 셸 홈 그대로다.
    acc.accounts
        .handle_set_default(&json!({"account": "system"}), &tr())
        .unwrap();
    let opened = open(
        &acc.accounts,
        state.path(),
        &host,
        json!({"surface": 9, "account_default": true}),
    )
    .unwrap();
    assert!(opened.get("codex_home").is_none(), "{opened}");

    std::fs::write(
        acc.data.path().join("accounts").join("accounts.json"),
        "not json",
    )
    .unwrap();
    let before = registry::current_gen(state.path(), 9).unwrap();
    assert!(
        open(
            &acc.accounts,
            state.path(),
            &host,
            json!({"surface": 9, "account_default": true}),
        )
        .is_err()
    );
    assert_eq!(host.count("notification.create"), 1);
    assert_eq!(registry::current_gen(state.path(), 9).unwrap(), before);
}

/// 재개 대상: 현재 = 그 surface 현재 세대의 계정(계정 필드 이전 기록은 system), 선택지 = system +
/// 등록 계정 전부. 세대가 없으면 current는 null이다.
#[test]
fn resume_targets_name_the_current_account_and_every_choice() {
    let t = two_accounts();
    let accounts = t.fx.accounts.as_deref().unwrap();
    let targets = |surface: u32| {
        accounts
            .handle_resume_targets(Some(t.fx.root()), &json!({"surface": surface}), &t.fx.tr)
            .unwrap()
    };
    assert_eq!(targets(9)["current"], Value::Null);
    record(&t, 9, Some(&t.a));
    let got = targets(9);
    assert_eq!(got["current"], json!(t.a));
    assert_eq!(got["default"], json!(t.b));
    let choices: Vec<&str> = got["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["account"].as_str().unwrap())
        .collect();
    assert_eq!(choices.len(), 3, "{choices:?}");
    assert_eq!(choices[0], "system");
    assert!(choices.contains(&t.a.as_str()) && choices.contains(&t.b.as_str()));
    record(&t, 10, None);
    assert_eq!(targets(10)["current"], json!("system"));
}

/// 다른 계정으로 재개: 계정을 빼면 기본 계정으로 대신하지 않고 거절, 없는 ID도 거절, system과 있는
/// ID는 그대로.
#[test]
fn resume_with_needs_an_existing_account_named() {
    let t = two_accounts();
    let accounts = t.fx.accounts.as_deref();
    let choice = |params: Value| crate::reboot::resume_choice(accounts, &params, &t.fx.tr);
    assert!(choice(json!({"surface": 9})).is_err());
    assert!(choice(json!({"surface": 9, "account": null})).is_err());
    assert!(choice(json!({"surface": 9, "account": "acc-0000000000000000"})).is_err());
    assert_eq!(
        choice(json!({"surface": 9, "account": "system"}))
            .unwrap()
            .as_arg(),
        "system"
    );
    assert_eq!(
        choice(json!({"surface": 9, "account": t.a}))
            .unwrap()
            .as_arg(),
        t.a
    );
}

/// 같은 thread를 실행 중인 다른 세대가 있으면 새 세대 등록을 거절하고, 새 폴더를 지우며 기존
/// surface 포인터와 thread 색인을 바꾸지 않는다. 소유 세대가 끝났으면 넘겨받는다.
#[test]
fn a_running_thread_is_not_opened_by_a_second_session() {
    let t = two_accounts();
    let root = t.fx.root();
    let thread = "019f55e7-3dfa-7a00-8000-0123456789ab";
    let first = registry::open_session_with(
        root,
        11,
        Some(thread),
        Vec::new(),
        registry::Opening::default(),
        &|_| false,
    )
    .unwrap_or_else(|_| panic!("first"));
    let before_twelve = registry::current_gen(root, 12).unwrap();
    let sessions = std::fs::read_dir(root.join("sessions")).unwrap().count();
    match registry::open_session_with(
        root,
        12,
        Some(thread),
        Vec::new(),
        registry::Opening::default(),
        &|_| false,
    ) {
        Err(registry::OpenError::Busy { surface }) => assert_eq!(surface, Some(11)),
        Err(registry::OpenError::Io(e)) => panic!("io: {e}"),
        Ok(_) => panic!("second session admitted"),
    }
    assert_eq!(registry::current_gen(root, 12).unwrap(), before_twelve);
    assert_eq!(
        std::fs::read_dir(root.join("sessions")).unwrap().count(),
        sessions
    );
    assert_eq!(
        crate::session::claims::owner(root, thread)
            .unwrap()
            .as_deref(),
        Some(first.generation.as_str())
    );
    let second = registry::open_session_with(
        root,
        12,
        Some(thread),
        Vec::new(),
        registry::Opening::default(),
        &|owner| owner == first.generation,
    )
    .unwrap_or_else(|_| panic!("takeover"));
    assert_eq!(
        crate::session::claims::owner(root, thread)
            .unwrap()
            .as_deref(),
        Some(second.generation.as_str())
    );
}

/// 원격 부모가 보낸 spawn(서버 쪽): 계정은 이 서버의 저장소로 정한다. 명시가 없으면 이 서버의 기본
/// 계정, 명시하면 그 계정, 없는 ID면 자식을 만들기 전에 거절한다.
#[test]
fn a_remote_spawn_takes_the_account_from_the_server_store() {
    let t = two_accounts();
    let origin = |account: Option<&str>| {
        let mut p = json!({
            "parent_external": "attach:o3",
            "attach_context": "opaque",
            "workspace": "2",
            "return_route": "0123456789abcdef0123456789abcdef",
        });
        if let Some(account) = account {
            p["account"] = json!(account);
        }
        p
    };
    for (account, want) in [
        (None, t.b.as_str()),
        (Some(t.a.as_str()), t.a.as_str()),
        (Some("system"), "system"),
    ] {
        let host = Host::default();
        spawn(&t, &host, origin(account)).unwrap();
        let sent = host.sent();
        assert_eq!(sent.len(), 1, "{account:?}");
        assert!(
            sent[0].contains(&format!(" session --account '{want}'")),
            "{account:?}: {}",
            sent[0]
        );
    }
    let host = Host::default();
    // 형식은 맞고 행은 없는 ID.
    let last = if t.a.ends_with('0') { '1' } else { '0' };
    let missing = format!("{}{last}", &t.a[..t.a.len() - 1]);
    assert_ne!(missing, t.b);
    assert!(spawn(&t, &host, origin(Some(&missing))).is_err());
    assert_eq!(host.count("terminal.spawn"), 0);
}
