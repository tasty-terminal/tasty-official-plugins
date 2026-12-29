//! 실행 종류별 계정 고정과 실행 ID 훅 판정 시험.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tasty_plugin_agent_common::accounts::{AccountArg, AccountId, DefaultAccount};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::i18n::Translator;

use super::entry::{self, Caller, Entry};
use super::line::{self, ClaudeArgs, RunLine, Session};
use super::meta::{self, RunRecord};
use super::resolve::{self, Notices};
use super::spec::{self, RootView};

fn tr() -> Translator {
    Translator::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("lang"), "en")
}

const SURFACE: u32 = 7;
const S1: &str = "0e5cbdf4-32a1-4c4e-9f00-000000000001";
const S2: &str = "0e5cbdf4-32a1-4c4e-9f00-000000000002";

#[derive(Default)]
struct Inner {
    calls: Vec<(String, Value)>,
    meta: HashMap<(u32, String), String>,
    /// `terminal.children`이 돌려줄 (index, surface).
    children: Vec<(u32, u32)>,
    /// 재시작 절차에 넘어온 재개 줄.
    sequences: Vec<String>,
    /// 맡긴 재시작마다 안내 프롬프트를 보내는가.
    notices: Vec<bool>,
    /// `surface.list`의 surface와 `terminal.state`의 상태.
    states: Vec<(u32, &'static str)>,
    /// `attach.agent_target`이 surface별로 돌려줄 응답. 없으면 이 Tasty의 surface다.
    places: HashMap<u32, Value>,
    /// `attach.agent_call`의 응답. `Err`면 그 코드로 실패한다.
    agent_reply: Option<Result<Value, i32>>,
    /// `terminal.parent`가 surface별로 돌려줄 응답.
    parents: HashMap<u32, Value>,
}

/// 메타를 실제처럼 저장하고 호출을 기록하는 호스트. 재시작 절차는 돌리지 않고 줄만 남긴다.
#[derive(Clone, Default)]
struct RunHost(Arc<Mutex<Inner>>);

impl RunHost {
    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap()
    }

    fn set_meta(&self, surface: u32, key: &str, value: &str) {
        self.inner()
            .meta
            .insert((surface, key.to_owned()), value.to_owned());
    }

    fn meta(&self, surface: u32, key: &str) -> Option<String> {
        self.inner().meta.get(&(surface, key.to_owned())).cloned()
    }

    fn mark(&self) -> usize {
        self.inner().calls.len()
    }

    /// `from` 뒤의 호출 중 읽기(`surface.meta.get`)가 아닌 것.
    fn writes_since(&self, from: usize) -> Vec<(String, Value)> {
        self.inner().calls[from..]
            .iter()
            .filter(|(m, _)| m != "surface.meta.get")
            .cloned()
            .collect()
    }

    fn count(&self, method: &str) -> usize {
        self.inner()
            .calls
            .iter()
            .filter(|(m, _)| m == method)
            .count()
    }

    fn notifications(&self) -> Vec<String> {
        self.inner()
            .calls
            .iter()
            .filter(|(m, _)| m == "notification.create")
            .map(|(_, p)| p["body"].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    fn sent(&self) -> Vec<String> {
        self.inner()
            .calls
            .iter()
            .filter(|(m, _)| m == "surface.send")
            .map(|(_, p)| p["text"].as_str().unwrap_or_default().to_owned())
            .collect()
    }
}

impl HostCall for RunHost {
    fn call(&self, method: &str, params: Value) -> Result<Value, tasty_plugin_sdk::PluginError> {
        let mut inner = self.inner();
        inner.calls.push((method.to_owned(), params.clone()));
        let surface = params["surface_id"].as_u64().unwrap_or(0) as u32;
        let key = params["key"].as_str().unwrap_or("").to_owned();
        if method == "attach.agent_call"
            && let Some(Err(code)) = &inner.agent_reply
        {
            return Err(tasty_plugin_sdk::PluginError::HostCall {
                method: method.to_owned(),
                message: "method not declared".to_owned(),
                code: Some(*code),
            });
        }
        Ok(match method {
            "attach.agent_target" => inner
                .places
                .get(&surface)
                .cloned()
                .unwrap_or_else(|| json!({ "remote": false })),
            "attach.agent_call" => match &inner.agent_reply {
                Some(Ok(reply)) => reply.clone(),
                _ => json!({}),
            },
            "terminal.parent" => {
                let of = params["surface"].as_u64().unwrap_or(0) as u32;
                inner.parents.get(&of).cloned().unwrap_or_else(|| json!({}))
            }
            "surface.meta.get" => json!({ "value": inner.meta.get(&(surface, key)) }),
            "surface.meta.set" => {
                let value = params["value"].as_str().unwrap_or("").to_owned();
                inner.meta.insert((surface, key), value);
                json!({})
            }
            "surface.meta.unset" => {
                inner.meta.remove(&(surface, key));
                json!({})
            }
            "terminal.spawn" | "terminal.respawn" => {
                json!({ "child_surface_id": 100, "index": 0 })
            }
            "terminal.children" => json!({ "children": inner
                .children
                .iter()
                .map(|(i, s)| json!({ "index": i, "surface_id": s, "state": "idle" }))
                .collect::<Vec<_>>() }),
            "workspace.create" => json!({ "id": 1, "surface_id": 50 }),
            "session.issue" => json!({ "token": "mock-token" }),
            "surface.foreground_process" => json!({ "name": "claude", "pid": 9 }),
            "hook.list" => json!([]),
            "surface.list" => json!(
                inner
                    .states
                    .iter()
                    .map(|(id, _)| json!({ "id": id }))
                    .collect::<Vec<_>>()
            ),
            "terminal.state" => {
                let of = params["surface"].as_u64().unwrap_or(0) as u32;
                let found = inner.states.iter().find(|(id, _)| *id == of);
                json!({ "state": found.map(|(_, state)| *state) })
            }
            _ => json!({}),
        })
    }
}

impl crate::reboot::RebootHost for RunHost {
    fn run_sequence(&self, sequence: crate::reboot::Sequence) {
        let mut inner = self.inner();
        inner.sequences.push(sequence.command().to_owned());
        inner.notices.push(sequence.sends_notice());
    }
}

/// 공통 저장소에 로그인을 끝낸 계정을 넣는다.
fn add_account(data: &Path, root: &Path, name: &str) -> AccountId {
    use tasty_plugin_agent_common::accounts::{AddEnd, LoginOutcome};
    let store = resolve::store(data);
    let job = store.begin_add(name).unwrap();
    std::fs::write(job.home().join(spec::CREDENTIALS), name).unwrap();
    match store.finish_add(
        job,
        LoginOutcome::Success,
        root,
        &spec::share_spec(),
        &mut |_, _| Ok(()),
        &mut |_| Ok(()),
    ) {
        AddEnd::Done(done) => done.id,
        other => panic!("{other:?}"),
    }
}

/// 계정 A·B가 있고 기본은 B다.
struct Rig {
    data: tempfile::TempDir,
    root: tempfile::TempDir,
    a: AccountId,
    b: AccountId,
    host: RunHost,
}

impl Rig {
    fn new() -> Rig {
        let data = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("settings.json"), "{}").unwrap();
        let a = add_account(data.path(), root.path(), "Work A");
        let b = add_account(data.path(), root.path(), "Home B");
        resolve::store(data.path())
            .set_default(DefaultAccount::Account(b.clone()))
            .unwrap();
        Rig {
            data,
            root,
            a,
            b,
            host: RunHost::default(),
        }
    }

    fn data(&self) -> Option<&Path> {
        Some(self.data.path())
    }

    /// 이 surface를 살아 있는 관리 실행이 가진 상태로 둔다.
    fn own(&self, run_id: &str, account: &AccountArg) -> RunRecord {
        let pid = std::process::id();
        let record = RunRecord {
            run_id: run_id.to_owned(),
            account: account.clone(),
            pid,
            pid_start: meta::process_start(pid),
            ended: false,
        };
        meta::write_run(&self.host, SURFACE, &record);
        meta::write_last_account(&self.host, SURFACE, account);
        record
    }

    fn run(&self) -> Option<RunRecord> {
        meta::read_run(&self.host, SURFACE)
    }

    fn hook(&self, event: &str, session: Option<&str>, run: Option<&str>, extra: Value) -> Value {
        let mut params = json!({ "event": event, "surface": SURFACE });
        if let Some(session) = session {
            params["session"] = json!(session);
        }
        if let Some(run) = run {
            params["run"] = json!(run);
        }
        params
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let returns_dir = tempfile::tempdir().unwrap();
        crate::hook::handle_claude_hook(
            &Mutex::new(crate::state::ClaudeState::default()),
            &Arc::new(Mutex::new(crate::error_scan::ErrorScanner::new())),
            &Mutex::new(crate::auto_resume::ResumeTable::default()),
            &Mutex::new(crate::stop_pairing::StopPairing::default()),
            &crate::codex_return::Returns::new(Some(returns_dir.path())),
            &self.host,
            &params,
            self.data(),
            &tr(),
        )
        .unwrap()
    }

    fn session_account(&self) -> Option<Value> {
        self.host
            .meta(SURFACE, meta::SESSION_ACCOUNT_META_KEY)
            .map(|v| serde_json::from_str(&v).unwrap())
    }

    fn restore(&self) -> Option<String> {
        self.host
            .meta(SURFACE, crate::hook::RESTORE_COMMAND_META_KEY)
    }

    fn reboot(&self, extra: Value) -> Result<String, String> {
        let mut params = json!({ "surface": SURFACE });
        params
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        crate::reboot::prepare_reboot(&self.host, SURFACE, &params, self.data(), &tr())
            .map(|p| p.command().to_owned())
            .map_err(|e| e.message)
    }
}

/// helper로 세션을 재개하는 복원 줄.
fn resume_line(account: &AccountArg, session: &str) -> String {
    RunLine {
        helper: line::helper_program().unwrap(),
        account: account.clone(),
        spawn: None,
        prompt: None,
        disable_1m_context: None,
        claude_args: ClaudeArgs {
            session: Some(Session::Resume(session.to_owned())),
            ..ClaudeArgs::default()
        }
        .to_vec(),
    }
    .render()
    .unwrap()
}

fn id(account: &AccountId) -> AccountArg {
    AccountArg::Id(account.clone())
}

fn dead_pid() -> u32 {
    let mut child = std::process::Command::new(if cfg!(windows) { "cmd" } else { "true" })
        .args(if cfg!(windows) {
            &["/C", "exit"][..]
        } else {
            &[][..]
        })
        .spawn()
        .unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

// --- 입구 판정 ---

#[test]
fn the_run_argument_tells_the_caller() {
    assert_eq!(Caller::of(&json!({})), Caller::OldHook);
    assert_eq!(Caller::of(&json!({ "run": "r:" })), Caller::Direct);
    assert_eq!(
        Caller::of(&json!({ "run": "r:ab12" })),
        Caller::Managed("ab12".to_owned())
    );
    assert_eq!(Caller::of(&json!({ "run": "ab12" })), Caller::OldHook);
}

#[test]
fn the_entry_takes_only_the_run_that_owns_the_surface() {
    let record = |run_id: &str, ended: bool| RunRecord {
        run_id: run_id.to_owned(),
        account: AccountArg::SystemDefault,
        pid: 1,
        pid_start: None,
        ended,
    };
    let live = |r: &RunRecord| !r.ended;
    let dead = |_: &RunRecord| false;
    let managed = |id: &str| Caller::Managed(id.to_owned());
    let accept = |owner: Option<RunRecord>| Entry::Accept { owner };
    let dropped = |e: &Entry| matches!(e, Entry::Drop { .. });

    // 관리 실행: 실행 ID가 같을 때만, 끝난 기록이어도 받는다.
    let owner = record("aa", false);
    assert_eq!(
        entry::decide(&managed("aa"), Some(owner.clone()), live),
        (accept(Some(owner)), None)
    );
    let tomb = record("aa", true);
    assert_eq!(
        entry::decide(&managed("aa"), Some(tomb.clone()), live),
        (accept(Some(tomb)), None)
    );
    assert!(dropped(
        &entry::decide(&managed("bb"), Some(record("aa", false)), live).0
    ));
    assert!(dropped(
        &entry::decide(&managed("bb"), Some(record("aa", true)), live).0
    ));
    assert!(dropped(&entry::decide(&managed("bb"), None, live).0));

    // 직접 실행: 소유 실행이 살아 있으면 버리고, 죽었으면 받고 끝남으로 적는다.
    assert!(dropped(
        &entry::decide(&Caller::Direct, Some(record("aa", false)), live).0
    ));
    assert_eq!(
        entry::decide(&Caller::Direct, Some(record("aa", false)), dead),
        (accept(None), Some(record("aa", false)))
    );
    assert_eq!(
        entry::decide(&Caller::Direct, Some(record("aa", true)), live),
        (accept(None), None)
    );
    assert_eq!(
        entry::decide(&Caller::Direct, None, live),
        (accept(None), None)
    );

    // 구형 훅: 살아 있는 소유 실행의 훅으로 본다.
    assert_eq!(
        entry::decide(&Caller::OldHook, Some(record("aa", false)), live),
        (accept(Some(record("aa", false))), None)
    );
    assert_eq!(
        entry::decide(&Caller::OldHook, Some(record("aa", false)), dead),
        (accept(None), Some(record("aa", false)))
    );
    assert_eq!(
        entry::decide(&Caller::OldHook, None, live),
        (accept(None), None)
    );
}

/// (iii)(vi)(viii)(xii) 앞 실행의 늦은 훅은 새 실행의 상태·복원 값·소유 기록을 바꾸지 않는다.
#[test]
fn a_late_hook_of_an_earlier_run_changes_nothing() {
    let rig = Rig::new();
    let b_run = line::new_run_id().unwrap();
    let a_run = line::new_run_id().unwrap();
    rig.own(&b_run, &id(&rig.b));
    rig.hook(
        "session-start",
        Some(S1),
        Some(&format!("r:{b_run}")),
        json!({ "source": "resume" }),
    );
    let restore = rig.restore();
    let owner = rig.run();
    assert_eq!(restore.as_deref(), Some(&resume_line(&id(&rig.b), S1)[..]));

    for (event, extra) in [
        ("stop", json!({})),
        ("prompt-submit", json!({})),
        ("session-end", json!({ "reason": "prompt_input_exit" })),
        ("session-start", json!({ "source": "resume" })),
    ] {
        let from = rig.host.mark();
        let resp = rig.hook(event, Some(S1), Some(&format!("r:{a_run}")), extra);
        assert_eq!(resp["ignored"], "other_run", "{event}");
        assert_eq!(rig.host.writes_since(from), vec![], "{event}");
    }
    assert_eq!(rig.restore(), restore);
    assert_eq!(rig.run(), owner);
    assert_eq!(
        rig.host.meta(SURFACE, "claude-session-id").as_deref(),
        Some(S1)
    );

    // B가 정상 종료해 묘비가 된 뒤에도 A의 늦은 훅·게이트 호출은 버린다.
    rig.hook(
        "session-end",
        Some(S1),
        Some(&format!("r:{b_run}")),
        json!({ "reason": "prompt_input_exit" }),
    );
    assert!(rig.run().unwrap().ended);
    let from = rig.host.mark();
    let resp = rig.hook("stop", Some(S1), Some(&format!("r:{a_run}")), json!({}));
    assert_eq!(resp["ignored"], "other_run");
    assert!(entry::drops_gate_call(
        &rig.host,
        &json!({ "surface": SURFACE, "run": format!("r:{a_run}") })
    ));
    assert_eq!(rig.host.writes_since(from), vec![]);
    // 같은 실행의 늦은 Stop은 묘비의 실행 ID와 같아 받는다(xiii).
    let resp = rig.hook("stop", Some(S1), Some(&format!("r:{b_run}")), json!({}));
    assert!(resp.get("ignored").is_none(), "{resp}");
    assert!(!entry::drops_gate_call(
        &rig.host,
        &json!({ "surface": SURFACE, "run": format!("r:{b_run}") })
    ));
}

/// (vii)(iv)(i) 같은 실행 안의 /clear는 계정을 잇고, 실행이 끝나면 소유 기록은 묘비로 남는다.
#[test]
fn an_owned_run_keeps_its_account_through_clear_and_ends_as_a_tombstone() {
    let rig = Rig::new();
    let run = line::new_run_id().unwrap();
    let r = format!("r:{run}");
    rig.own(&run, &id(&rig.a));

    rig.hook(
        "session-start",
        Some(S1),
        Some(&r),
        json!({ "source": "startup" }),
    );
    assert_eq!(
        rig.session_account(),
        Some(json!({ "session_id": S1, "account": rig.a.as_str() }))
    );
    assert_eq!(rig.restore(), Some(resume_line(&id(&rig.a), S1)));

    rig.hook(
        "session-end",
        Some(S1),
        Some(&r),
        json!({ "reason": "clear" }),
    );
    assert!(!rig.run().unwrap().ended, "clear는 같은 프로세스가 잇는다");
    rig.hook(
        "session-start",
        Some(S2),
        Some(&r),
        json!({ "source": "clear" }),
    );
    assert_eq!(rig.restore(), Some(resume_line(&id(&rig.a), S2)));
    // 압축도 같은 계정의 복원 줄을 쓴다.
    rig.hook(
        "session-start",
        Some(S2),
        Some(&r),
        json!({ "source": "compact" }),
    );
    assert_eq!(rig.restore(), Some(resume_line(&id(&rig.a), S2)));

    rig.hook(
        "session-end",
        Some(S2),
        Some(&r),
        json!({ "reason": "prompt_input_exit" }),
    );
    let tomb = rig.run().expect("소유 기록은 지우지 않는다");
    assert!(tomb.ended);
    assert_eq!(tomb.run_id, run);
    assert_eq!(rig.session_account(), None);
    assert_eq!(rig.restore(), None);
    assert_eq!(
        meta::read_last_account(&rig.host, SURFACE),
        Some(Ok(id(&rig.a)))
    );
}

/// (ix)(ii) 관리 실행이 끝난 뒤 같은 surface에서 직접 실행한 claude는 System default로 복원·재개하고,
/// 인자 없는 respawn은 마지막 관리 실행의 계정을 잇는다.
#[test]
fn a_direct_claude_after_a_managed_run_resumes_as_the_system_default() {
    let _prompts = crate::prompt_files::test_dir::scoped();
    let rig = Rig::new();
    let run = line::new_run_id().unwrap();
    let mut record = rig.own(&run, &id(&rig.a));
    // 강제 종료: 소유 실행의 pid가 죽었다.
    record.pid = dead_pid();
    record.pid_start = None;
    meta::write_run(&rig.host, SURFACE, &record);
    if !cfg!(unix) {
        // 종료 여부를 확인할 수 없는 플랫폼에서는 명시적인 종료 보고까지 소유권을 유지한다.
        rig.hook(
            "session-start",
            Some(S1),
            Some("r:"),
            json!({"source":"startup"}),
        );
        assert!(!rig.run().unwrap().ended);
        assert_eq!(rig.session_account(), None);
        meta::mark_ended(&rig.host, SURFACE, record);
    }

    rig.hook(
        "session-start",
        Some(S1),
        Some("r:"),
        json!({ "source": "startup" }),
    );
    assert!(rig.run().unwrap().ended, "죽은 소유 실행은 끝남으로 적는다");
    assert_eq!(
        rig.session_account(),
        Some(json!({ "session_id": S1, "account": "system" }))
    );
    assert_eq!(
        rig.restore().as_deref(),
        Some(&crate::reboot::resume_command_line(S1, None)[..])
    );
    let command = rig.reboot(json!({})).unwrap();
    assert_eq!(
        command,
        format!("{}\r", resume_line(&AccountArg::SystemDefault, S1))
    );

    // respawn: 자식 surface의 마지막 관리 실행 계정(A)을 잇는다.
    rig.host.inner().children = vec![(0, SURFACE)];
    respawn(&rig, json!({})).unwrap();
    let sent = rig.host.sent();
    assert!(
        sent.last()
            .unwrap()
            .contains(&format!("'--account' '{}'", rig.a)),
        "{sent:?}"
    );
}

/// (x) 구형 훅은 살아 있는 소유 실행의 훅으로 받고, account-run은 재설치 알림을 프로세스당 한 번 낸다.
#[test]
fn an_old_hook_counts_as_the_owned_run_and_account_run_asks_once_to_reinstall() {
    let rig = Rig::new();
    let run = line::new_run_id().unwrap();
    rig.own(&run, &id(&rig.a));
    rig.hook(
        "session-start",
        Some(S1),
        None,
        json!({ "source": "startup" }),
    );
    assert_eq!(rig.restore(), Some(resume_line(&id(&rig.a), S1)));

    let root = tempfile::tempdir().unwrap();
    let old = crate::install::tasty_guarded_command("tasty claude hook stop");
    std::fs::write(
        root.path().join("settings.json"),
        json!({ "hooks": { "Stop": [{ "matcher": "", "hooks": [{ "type": "command", "command": old }] }] } })
            .to_string(),
    )
    .unwrap();
    let notices = Notices::default();
    let run_system = || {
        resolve::handle_account_run_in(
            &rig.host,
            &json!({
                "surface": SURFACE,
                "account": "system",
                "run_id": line::new_run_id().unwrap(),
                "pid": std::process::id(),
                "cwd": root.path(),
                "root": root.path(),
            }),
            rig.data(),
            &RootView::Path(root.path().to_path_buf()),
            &notices,
            &tr(),
        )
        .unwrap()
    };
    run_system();
    run_system();
    let text = tr().t("claude.accounts.old_hooks").to_owned();
    assert_eq!(
        rig.host
            .notifications()
            .iter()
            .filter(|n| **n == text)
            .count(),
        1
    );
    // 새 훅만 있으면 알리지 않는다.
    let new_hooks = Notices::default();
    let current = crate::install::tasty_guarded_command(&format!(
        "tasty claude hook stop {}",
        entry::RUN_HOOK_ARG
    ));
    std::fs::write(
        root.path().join("settings.json"),
        json!({ "hooks": { "Stop": [{ "matcher": "", "hooks": [{ "type": "command", "command": current }] }] } })
            .to_string(),
    )
    .unwrap();
    let before = rig.host.notifications().len();
    resolve::handle_account_run_in(
        &rig.host,
        &json!({
            "surface": SURFACE,
            "account": "system",
            "run_id": line::new_run_id().unwrap(),
            "pid": std::process::id(),
            "cwd": root.path(),
            "root": root.path(),
        }),
        rig.data(),
        &RootView::Path(root.path().to_path_buf()),
        &new_hooks,
        &tr(),
    )
    .unwrap();
    assert_eq!(rig.host.notifications().len(), before);
}

/// (v)(xiv) 소유 기록이 없는 surface는 지금 동작 그대로다. 세션 계정만 System default로 더 적는다.
#[test]
fn a_surface_without_a_run_record_works_as_before() {
    let rig = Rig::new();
    rig.hook(
        "session-start",
        Some(S1),
        Some("r:"),
        json!({ "source": "startup" }),
    );
    assert_eq!(
        rig.restore().as_deref(),
        Some(&crate::reboot::resume_command_line(S1, None)[..])
    );
    assert_eq!(
        rig.session_account(),
        Some(json!({ "session_id": S1, "account": "system" }))
    );
    assert_eq!(rig.run(), None);
    // 기록 없는 surface의 관리 실행 훅은 메타 유실이므로 버린다.
    let resp = rig.hook("stop", Some(S1), Some("r:0123"), json!({}));
    assert_eq!(resp["ignored"], "other_run");
    rig.hook(
        "session-end",
        Some(S1),
        Some("r:"),
        json!({ "reason": "logout" }),
    );
    assert_eq!(rig.restore(), None);
    assert_eq!(rig.session_account(), None);
    assert_eq!(rig.run(), None);
}

// --- reboot·respawn·spawn·launch 계정 ---

/// V-a1·V-a2·V-a2b: reboot은 그 세션의 계정으로 재개한다. 기본 계정을 바꿔도 같고, 기록이 다른 세션이면 System
/// default, 지운 계정이면 다른 계정으로 대체하지 않고 거절한다.
#[test]
fn reboot_resumes_with_the_account_the_session_ran_with() {
    let rig = Rig::new();
    rig.host.set_meta(SURFACE, "claude-session-id", S1);
    rig.host.set_meta(
        SURFACE,
        meta::SESSION_ACCOUNT_META_KEY,
        &meta::session_account_value(S1, &id(&rig.a)),
    );
    // 기본은 B지만 세션 계정 A로 재개한다.
    assert_eq!(
        rig.reboot(json!({})).unwrap(),
        format!("{}\r", resume_line(&id(&rig.a), S1))
    );
    // 명시 재개.
    assert_eq!(
        rig.reboot(json!({ "account": rig.b.as_str() })).unwrap(),
        format!("{}\r", resume_line(&id(&rig.b), S1))
    );
    assert_eq!(
        rig.reboot(json!({ "account": "system" })).unwrap(),
        format!("{}\r", resume_line(&AccountArg::SystemDefault, S1))
    );
    // 다른 세션과 함께 기록된 계정은 이 세션의 것이 아니다. 기본 B가 아니라 System default.
    rig.host.set_meta(
        SURFACE,
        meta::SESSION_ACCOUNT_META_KEY,
        &meta::session_account_value(S2, &id(&rig.a)),
    );
    assert_eq!(
        rig.reboot(json!({})).unwrap(),
        format!("{}\r", resume_line(&AccountArg::SystemDefault, S1))
    );
    // 지운 계정: 알림 1건과 오류, 다른 계정으로 띄우지 않는다.
    resolve::store(rig.data.path())
        .delete(&rig.a, &mut |_| Ok(()))
        .unwrap();
    rig.host.set_meta(
        SURFACE,
        meta::SESSION_ACCOUNT_META_KEY,
        &meta::session_account_value(S1, &id(&rig.a)),
    );
    let before = rig.host.notifications().len();
    let err = rig.reboot(json!({})).unwrap_err();
    assert!(err.contains(rig.a.as_str()), "{err}");
    assert_eq!(rig.host.notifications().len(), before + 1);
    assert_eq!(rig.host.count("surface.send"), 0);
}

fn respawn(rig: &Rig, extra: Value) -> Result<Value, String> {
    let mut params = json!({ "surface": 3, "child_index": 0 });
    params
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    crate::handlers::handle_respawn(
        &Arc::new(Mutex::new(crate::error_scan::ErrorScanner::new())),
        &crate::codex_return::Returns::new(None),
        &rig.host,
        &params,
        rig.data(),
        &tr(),
    )
    .map_err(|e| e.message)
}

fn spawn(rig: &Rig, extra: Value) -> Result<Value, String> {
    let mut params = json!({ "surface": 3, "workspace": "test" });
    params
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    crate::handlers::handle_spawn(
        &Arc::new(Mutex::new(crate::error_scan::ErrorScanner::new())),
        &crate::codex_return::Returns::new(None),
        &rig.host,
        &params,
        rig.data(),
        &tr(),
    )
    .map_err(|e| e.message)
}

/// spawn·launch: 인자 없으면 기본 계정, 명시하면 그 계정. 없는 계정은 자식을 만들지 않는다.
#[test]
fn spawn_and_launch_use_the_given_or_the_default_account() {
    let _prompts = crate::prompt_files::test_dir::scoped();
    let rig = Rig::new();
    let has = |text: &str, account: &str| text.contains(&format!("'--account' '{account}'"));

    spawn(&rig, json!({})).unwrap();
    assert!(has(rig.host.sent().last().unwrap(), rig.b.as_str()));
    spawn(&rig, json!({ "account": rig.a.as_str() })).unwrap();
    assert!(has(rig.host.sent().last().unwrap(), rig.a.as_str()));
    spawn(&rig, json!({ "account": "system" })).unwrap();
    assert!(has(rig.host.sent().last().unwrap(), "system"));

    let spawns = rig.host.count("terminal.spawn");
    let missing = "a".repeat(32);
    let err = spawn(&rig, json!({ "account": missing })).unwrap_err();
    assert!(err.contains(&missing), "{err}");
    assert_eq!(rig.host.count("terminal.spawn"), spawns);

    crate::handlers::handle_launch(
        &Arc::new(Mutex::new(crate::error_scan::ErrorScanner::new())),
        &rig.host,
        &json!({ "account": rig.a.as_str() }),
        rig.data(),
        &tr(),
    )
    .unwrap();
    assert!(has(rig.host.sent().last().unwrap(), rig.a.as_str()));
    let creates = rig.host.count("workspace.create");
    assert!(
        crate::handlers::handle_launch(
            &Arc::new(Mutex::new(crate::error_scan::ErrorScanner::new())),
            &rig.host,
            &json!({ "account": missing }),
            rig.data(),
            &tr(),
        )
        .is_err()
    );
    assert_eq!(rig.host.count("workspace.create"), creates);
}

/// 인자 없는 respawn은 자식의 마지막 관리 실행 계정, 기록이 없으면 System default, 명시하면 그 계정이다.
#[test]
fn respawn_keeps_the_last_managed_account_of_the_child() {
    let _prompts = crate::prompt_files::test_dir::scoped();
    let rig = Rig::new();
    rig.host.inner().children = vec![(0, 100)];
    let has = |text: &str, account: &str| text.contains(&format!("'--account' '{account}'"));

    respawn(&rig, json!({})).unwrap();
    assert!(has(rig.host.sent().last().unwrap(), "system"));

    meta::write_last_account(&rig.host, 100, &id(&rig.a));
    respawn(&rig, json!({})).unwrap();
    assert!(has(rig.host.sent().last().unwrap(), rig.a.as_str()));

    respawn(&rig, json!({ "account": rig.b.as_str() })).unwrap();
    assert!(has(rig.host.sent().last().unwrap(), rig.b.as_str()));
}

/// child-profile은 자식 세션의 계정을 잇고 새 프로필을 helper 줄의 `--settings`로 넘긴다. 계정을 정하지 못하면
/// 부모 완료 알림을 등록하지 않는다.
#[test]
fn child_profile_keeps_the_child_session_account() {
    let rig = Rig::new();
    let child = 100;
    rig.host.inner().children = vec![(0, child)];
    rig.host.set_meta(child, "claude-session-id", S1);
    rig.host.set_meta(
        child,
        meta::SESSION_ACCOUNT_META_KEY,
        &meta::session_account_value(S1, &id(&rig.a)),
    );
    let profile = rig.data.path().join("profile.json");
    std::fs::write(&profile, "{}").unwrap();
    let inflight = Arc::new(Mutex::new(HashSet::new()));
    let params = json!({ "surface": 3, "child_index": 0, "profile_file": profile });
    let hooks_before = rig.host.count("hook.set");
    crate::handlers::handle_child_profile(&inflight, &rig.host, &params, rig.data(), &tr())
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while rig.host.inner().sequences.is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let command = rig.host.inner().sequences.last().cloned().unwrap();
    assert!(
        command.contains(&format!("'--account' '{}'", rig.a)),
        "{command}"
    );
    assert!(
        command.contains(&format!(
            "'--settings' {}",
            line::shell_word(profile.to_str().unwrap()).unwrap()
        )),
        "{command}"
    );
    let registered = rig.host.count("hook.set") - hooks_before;
    assert!(registered > 0);

    // 지운 계정: 알림 1건, 재개 0, 부모 알림 등록 0.
    while inflight.lock().unwrap().contains(&child) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    resolve::store(rig.data.path())
        .delete(&rig.a, &mut |_| Ok(()))
        .unwrap();
    let sequences = rig.host.inner().sequences.len();
    let hooks = rig.host.count("hook.set");
    let notes = rig.host.notifications().len();
    assert!(
        crate::handlers::handle_child_profile(&inflight, &rig.host, &params, rig.data(), &tr())
            .is_err()
    );
    assert_eq!(rig.host.notifications().len(), notes + 1);
    assert_eq!(rig.host.count("hook.set"), hooks);
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(rig.host.inner().sequences.len(), sequences);
}

/// 재개 대상: 지금 세션의 계정과 고를 수 있는 계정. 지운 계정이면 `missing`이다.
#[test]
fn resume_targets_show_the_session_account_and_the_choices() {
    let rig = Rig::new();
    rig.host.set_meta(SURFACE, "claude-session-id", S1);
    rig.host.set_meta(
        SURFACE,
        meta::SESSION_ACCOUNT_META_KEY,
        &meta::session_account_value(S1, &id(&rig.a)),
    );
    let out = super::resume::targets(&rig.host, &json!({ "surface": SURFACE }), rig.data(), &tr())
        .unwrap();
    assert_eq!(
        out["current"],
        json!({ "account": rig.a.as_str(), "name": "Work A" })
    );
    let choices: Vec<&str> = out["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["account"].as_str().unwrap())
        .collect();
    assert_eq!(choices.len(), 3);
    assert_eq!(choices[0], "system");
    assert!(choices.contains(&rig.a.as_str()) && choices.contains(&rig.b.as_str()));

    resolve::store(rig.data.path())
        .delete(&rig.a, &mut |_| Ok(()))
        .unwrap();
    let out = super::resume::targets(&rig.host, &json!({ "surface": SURFACE }), rig.data(), &tr())
        .unwrap();
    assert_eq!(out["current"]["missing"], true);
    assert!(
        super::resume::require_account(&json!({ "surface": SURFACE }), &tr()).is_err(),
        "명시 재개는 계정을 받아야 한다"
    );
}

// --- 전경 판정(Windows helper) ---

#[test]
fn the_owned_helper_in_the_foreground_counts_as_claude() {
    assert!(entry::is_helper_name("tasty-plugin-claude"));
    assert!(entry::is_helper_name("TASTY-PLUGIN-CLAUDE.EXE"));
    assert!(!entry::is_helper_name("claude"));
    let record = RunRecord {
        run_id: "aa".into(),
        account: AccountArg::SystemDefault,
        pid: 42,
        pid_start: None,
        ended: false,
    };
    assert!(entry::owns_pid(&record, 42, |_| true));
    assert!(!entry::owns_pid(&record, 43, |_| true));
    assert!(!entry::owns_pid(&record, 42, |_| false));

    let rig = Rig::new();
    let pid = std::process::id();
    rig.own("aa", &AccountArg::SystemDefault);
    assert!(entry::owned_helper_foreground(
        &rig.host,
        SURFACE,
        "tasty-plugin-claude.exe",
        Some(u64::from(pid))
    ));
    assert!(!entry::owned_helper_foreground(
        &rig.host,
        SURFACE,
        "tasty-plugin-claude.exe",
        Some(u64::from(pid) + 1)
    ));
    assert!(!entry::owned_helper_foreground(
        &rig.host,
        SURFACE,
        "tasty-plugin-claude.exe",
        None
    ));
    // 끝난 소유 기록은 전경 helper를 Claude로 보지 않는다.
    meta::mark_ended(&rig.host, SURFACE, rig.run().unwrap());
    assert!(!entry::owned_helper_foreground(
        &rig.host,
        SURFACE,
        "tasty-plugin-claude.exe",
        Some(u64::from(pid))
    ));

    // reboot 복귀·안내문 직전 비교: 직접 실행 claude에서 소유 helper로 바뀐 전경도 돌아온 것이다.
    assert!(crate::reboot::returned("claude", "claude", || false));
    assert!(crate::reboot::returned(
        "claude",
        "tasty-plugin-claude.exe",
        || true
    ));
    assert!(!crate::reboot::returned(
        "claude",
        "tasty-plugin-claude.exe",
        || false
    ));
}

/// 자동 재개: 소유 helper가 전경이면 취소하지 않는다. 소유가 아니면 지금처럼 취소한다.
#[test]
fn auto_resume_keeps_a_pending_resume_under_the_owned_helper() {
    use crate::auto_resume::{DueFacts, Settings, Verdict, judge};
    let mut facts = DueFacts {
        settings: Settings {
            enabled: true,
            ..Settings::default()
        },
        attempts: 0,
        state: Some("idle".into()),
        foreground_name: Some("tasty-plugin-claude.exe".into()),
        foreground_pid: Some(42),
        expected_pid: Some(42),
        owned_helper: true,
        typing: false,
        key_idle: None,
        since_input_window: std::time::Duration::from_secs(12),
    };
    assert_eq!(judge(&facts), Verdict::Send);
    facts.owned_helper = false;
    assert_eq!(
        judge(&facts),
        Verdict::Cancel("claude is not in the foreground")
    );
}

/// 훅·게이트 명령이 실행 표지를 담는다(xi)(xv).
#[test]
fn gate_commands_pass_the_run_marker() {
    assert!(crate::gate::gate_hook_argv("g").contains(entry::RUN_HOOK_ARG));
}

/// 실제 공유 루트를 쓰는 등록 계정 실행도 같은 소유 기록을 남긴다(account-run).
#[test]
fn account_run_records_the_run_that_owns_the_surface() {
    let rig = Rig::new();
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("settings.json"), "{}").unwrap();
    let run_id = line::new_run_id().unwrap();
    let account = add_account(rig.data.path(), root.path(), "Root C");
    let out = resolve::handle_account_run_in(
        &rig.host,
        &json!({
            "surface": SURFACE,
            "account": account.as_str(),
            "run_id": run_id,
            "pid": std::process::id(),
            "cwd": root.path(),
            "root": root.path(),
        }),
        rig.data(),
        &RootView::Path(root.path().to_path_buf()),
        &Notices::default(),
        &tr(),
    )
    .unwrap();
    assert!(PathBuf::from(out["home"].as_str().unwrap()).is_absolute());
    let record = rig.run().unwrap();
    assert_eq!(record.run_id, run_id);
    assert_eq!(record.account, id(&account));
    assert!(!record.ended);
    assert_eq!(
        meta::read_last_account(&rig.host, SURFACE),
        Some(Ok(id(&account)))
    );
}

// --- 원격 서버의 계정 ---

/// 서버에 온 원격 출처 호출의 인자. 대상 자식이 있으면 `attach_target_surface`로 싣는다.
fn origin_params(target: Option<u32>, extra: Value) -> Value {
    let mut params = json!({
        "parent_external": "attach:o3",
        "attach_context": "ctx",
        "workspace": "5",
        "pane": 6,
    });
    if let Some(target) = target {
        params["attach_target_surface"] = json!(target);
    }
    params
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    params
}

fn serve_spawn(rig: &Rig, account: Option<&str>) -> Result<Value, String> {
    let params = origin_params(None, json!({ "prompt": "p" }));
    let origin = tasty_plugin_agent_common::remote_attach::AttachOrigin::of(&params).unwrap();
    crate::remote::serve_spawn(
        &Arc::new(Mutex::new(crate::error_scan::ErrorScanner::new())),
        &crate::codex_return::Returns::new(None),
        &rig.host,
        &params,
        &origin,
        account,
        rig.data(),
        &tr(),
    )
    .map_err(|e| e.message)
}

/// 서버: 원격 spawn은 고른 계정, 없으면 서버의 기본 계정으로 띄운다. 서버에 없는 계정이면 자식을 만들지 않는다.
/// `claude.spawn_account`는 원격 출처 호출만 받는다.
#[test]
fn the_server_spawns_with_the_given_or_its_default_account() {
    let _prompts = crate::prompt_files::test_dir::scoped();
    let rig = Rig::new();
    let has = |text: &str, account: &str| text.contains(&format!("'--account' '{account}'"));

    serve_spawn(&rig, None).unwrap();
    assert!(has(rig.host.sent().last().unwrap(), rig.b.as_str()));
    serve_spawn(&rig, Some(rig.a.as_str())).unwrap();
    assert!(has(rig.host.sent().last().unwrap(), rig.a.as_str()));
    serve_spawn(&rig, Some("system")).unwrap();
    assert!(has(rig.host.sent().last().unwrap(), "system"));

    let spawns = rig.host.count("terminal.spawn");
    let missing = "a".repeat(32);
    let err = serve_spawn(&rig, Some(&missing)).unwrap_err();
    assert!(err.contains(&missing), "{err}");
    assert_eq!(rig.host.count("terminal.spawn"), spawns);

    // 기본 계정이 없으면 System default다.
    resolve::store(rig.data.path())
        .set_default(DefaultAccount::SystemDefault)
        .unwrap();
    serve_spawn(&rig, None).unwrap();
    assert!(has(rig.host.sent().last().unwrap(), "system"));

    assert!(super::remote::require_origin(&json!({ "account": "system" }), &tr()).is_err());
    assert!(super::remote::require_origin(&origin_params(None, json!({})), &tr()).is_ok());
}

/// 원격 자식(15)과 일반 mirror(16). 둘 다 실행 위치는 12다.
fn remote_rig() -> Rig {
    let rig = Rig::new();
    {
        let mut inner = rig.host.inner();
        inner.places.insert(
            15,
            json!({ "remote": true, "capable": true, "anchor_surface_id": 12, "child": true }),
        );
        inner.places.insert(
            16,
            json!({ "remote": true, "capable": true, "anchor_surface_id": 12, "child": false }),
        );
        inner.agent_reply = Some(Ok(json!({
            "call_id": 3,
            "result": { "host": "srv", "current": { "account": "system" }, "choices": [] },
        })));
    }
    rig
}

fn agent_calls(rig: &Rig) -> Vec<Value> {
    rig.host
        .inner()
        .calls
        .iter()
        .filter(|(m, _)| m == "attach.agent_call")
        .map(|(_, p)| p.clone())
        .collect()
}

fn resume_with(rig: &Rig, params: Value) -> Result<Value, String> {
    super::resume::resume_with(
        &Arc::new(Mutex::new(HashSet::new())),
        &rig.host,
        &params,
        rig.data(),
        &tr(),
    )
    .map_err(|e| e.message)
}

/// client: 원격 자식은 서버의 그 surface로 묻고 재개한다. 일반 mirror는 서버 목록과 `current: unknown`만 주고
/// 재개는 거절한다. 이 Tasty의 계정과 재시작 절차는 쓰지 않는다.
#[test]
fn remote_surfaces_ask_the_server_for_accounts() {
    let rig = remote_rig();

    let out =
        super::resume::targets(&rig.host, &json!({ "surface": 15 }), rig.data(), &tr()).unwrap();
    assert_eq!(out["surface_id"], json!(15));
    assert_eq!(out["remote"], json!(true));
    assert_eq!(out["host"], json!("srv"));
    let call = agent_calls(&rig).pop().unwrap();
    assert_eq!(call["method"], json!(super::remote::RESUME_TARGETS));
    assert_eq!(call["anchor_surface_id"], json!(12));
    assert_eq!(call["target_surface_id"], json!(15));
    assert_eq!(rig.host.count("attach.agent_commit"), 1);

    let out =
        super::resume::targets(&rig.host, &json!({ "surface": 16 }), rig.data(), &tr()).unwrap();
    assert_eq!(out["current"], json!("unknown"));
    assert_eq!(out["host"], json!("srv"));
    let call = agent_calls(&rig).pop().unwrap();
    assert_eq!(call["method"], json!(super::remote::LIST));
    assert!(call.get("target_surface_id").is_none(), "{call}");

    let out = resume_with(&rig, json!({ "surface": 15, "account": rig.a.as_str() })).unwrap();
    assert_eq!(out["remote"], json!(true));
    let call = agent_calls(&rig).pop().unwrap();
    assert_eq!(call["method"], json!(super::remote::RESUME_WITH));
    assert_eq!(call["target_surface_id"], json!(15));
    assert_eq!(call["params"]["account"], json!(rig.a.as_str()));

    let calls = agent_calls(&rig).len();
    assert!(resume_with(&rig, json!({ "surface": 16, "account": "system" })).is_err());
    assert_eq!(agent_calls(&rig).len(), calls);

    let accounts = super::commands::Accounts::with_root(rig.root.path().to_path_buf());
    let out = super::resume::list(
        &accounts,
        &rig.host,
        &json!({ "remote_surface": 16 }),
        rig.data(),
        &tr(),
    )
    .unwrap();
    assert_eq!(out["remote"], json!(true));
    assert_eq!(
        agent_calls(&rig).pop().unwrap()["method"],
        json!(super::remote::LIST)
    );

    assert!(rig.host.inner().sequences.is_empty());
    assert_eq!(rig.host.count("surface.send"), 0);
}

/// client: 계정 메서드를 선언하지 않은 구판 서버는 실행 없이 거절하고 알림 1건을 낸다.
#[test]
fn an_old_server_refuses_the_account_methods_with_one_notice() {
    let rig = remote_rig();
    rig.host.inner().agent_reply = Some(Err(-32601));
    let before = rig.host.notifications().len();
    let err = resume_with(&rig, json!({ "surface": 15, "account": "system" })).unwrap_err();
    assert_eq!(rig.host.notifications().len(), before + 1);
    assert_eq!(rig.host.notifications().last().unwrap(), &err);
    assert_eq!(rig.host.count("attach.agent_commit"), 0);
    assert!(rig.host.inner().sequences.is_empty());
}

/// 서버: 원격 출처 호출은 host가 확인한 그 출처의 자식만 대상으로 한다. 지금 계정과 서버 이름을 돌려준다.
#[test]
fn the_server_answers_only_for_the_child_of_the_origin() {
    let rig = Rig::new();
    rig.host.set_meta(SURFACE, "claude-session-id", S1);
    rig.host.set_meta(
        SURFACE,
        meta::SESSION_ACCOUNT_META_KEY,
        &json!({ "session_id": S1, "account": rig.a.as_str() }).to_string(),
    );
    rig.host
        .inner()
        .parents
        .insert(SURFACE, json!({ "parent_external": "attach:o3" }));

    let out = super::resume::targets(
        &rig.host,
        &origin_params(Some(SURFACE), json!({})),
        rig.data(),
        &tr(),
    )
    .unwrap();
    assert_eq!(out["current"]["account"], json!(rig.a.as_str()));
    assert!(out.get("host").is_some(), "{out}");

    // 다른 출처의 자식이면 거절하고 재시작하지 않는다.
    rig.host
        .inner()
        .parents
        .insert(SURFACE, json!({ "parent_external": "attach:other" }));
    assert!(
        super::resume::targets(
            &rig.host,
            &origin_params(Some(SURFACE), json!({})),
            rig.data(),
            &tr(),
        )
        .is_err()
    );
    assert!(
        resume_with(
            &rig,
            origin_params(Some(SURFACE), json!({ "account": "system" }))
        )
        .is_err()
    );
    assert!(rig.host.inner().sequences.is_empty());
}

/// 직접 친 `claude`도 대화 기록 경로가 계정 홈 아래면 그 계정으로 기록하고 복원한다.
#[test]
fn a_directly_typed_claude_keeps_the_account_of_its_config_folder() {
    let rig = Rig::new();
    let path = resolve::store(rig.data.path())
        .home_path(&rig.b)
        .join("projects/x/s-1.jsonl");
    rig.hook(
        "session-start",
        Some("s-1"),
        Some("r:"),
        json!({ "transcript_path": path }),
    );
    let account = AccountArg::Id(rig.b.clone());
    assert_eq!(rig.session_account().unwrap()["account"], rig.b.as_str());
    assert_eq!(rig.restore().unwrap(), resume_line(&account, "s-1"));
    let shared = rig.root.path().join("projects/x/s-2.jsonl");
    rig.hook(
        "session-start",
        Some("s-2"),
        Some("r:"),
        json!({ "transcript_path": shared }),
    );
    assert_eq!(rig.session_account().unwrap()["account"], "system");
    assert_eq!(rig.restore().unwrap(), "claude -r s-2");

    // 공유 루트에서 도는 세션은 복원 전에 기본 계정이 바뀌어도 System default로 돌아와야 한다.
    let root = RootView::Path(rig.root.path().to_path_buf());
    let extra = json!({ "transcript_path": shared });
    let direct = crate::session_start::direct_account(&extra, rig.data(), &root);
    assert_eq!(direct, Some(AccountArg::SystemDefault));
    let mut calls = vec![crate::hook::HostCall::MetaSet {
        surface_id: SURFACE,
        key: crate::hook::RESTORE_COMMAND_META_KEY,
        value: "claude -r s-2".into(),
    }];
    crate::session_start::restore_as_run(&mut calls, SURFACE, "s-2", None, direct, None, None);
    let line = resume_line(&AccountArg::SystemDefault, "s-2");
    assert!(
        matches!(&calls[0], crate::hook::HostCall::MetaSet { value, .. } if *value == line),
        "{calls:?}"
    );
}

/// 기다리는 세션만 기본 계정으로 재개하고, 작업 중인 세션과 이미 기본 계정인 세션은 두어야 한다.
#[test]
fn restart_all_resumes_idle_sessions_of_other_accounts_without_a_notice() {
    let rig = Rig::new();
    let (a, b) = (AccountArg::Id(rig.a.clone()), AccountArg::Id(rig.b.clone()));
    rig.host.inner().states = vec![
        (1, "idle"),
        (2, "active"),
        (3, "idle"),
        (4, "idle"),
        (5, "idle"),
    ];
    for (surface, account) in [(1, Some(&a)), (2, Some(&a)), (3, Some(&b)), (4, None)] {
        let session = format!("s-{surface}");
        let mut inner = rig.host.inner();
        if let Some(account) = account {
            inner.meta.insert(
                (surface, meta::SESSION_ACCOUNT_META_KEY.to_owned()),
                meta::session_account_value(&session, account),
            );
        }
        inner
            .meta
            .insert((surface, "claude-session-id".to_owned()), session);
    }
    let inflight = Arc::default();
    let out = super::restart_all::restart_all(&inflight, &rig.host, rig.data(), &tr()).unwrap();
    assert_eq!(out["restarted"], json!([1, 4]), "{out}");
    assert_eq!(out["busy"], json!([2]), "{out}");
    assert_eq!(out["failed"], json!([]), "{out}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while rig.host.inner().sequences.len() < 2 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut inner = rig.host.inner();
    inner.sequences.sort();
    let line = |session: &str| format!("{}\r", resume_line(&b, session));
    assert_eq!(inner.sequences, [line("s-1"), line("s-4")]);
    assert_eq!(inner.notices, [false, false]);
}

/// 폴더가 달라도 이메일이 같으면 알리지 않고, 이메일이 다르거나 사용자가 정한 폴더면 그 이메일로 알린다.
#[test]
fn a_session_is_compared_with_the_default_account_by_email() {
    use super::mismatch::{self, Places};
    let rig = Rig::new();
    let store = resolve::store(rig.data.path());
    let login = |dir: &Path, email: &str| {
        let text = json!({ "oauthAccount": { "emailAddress": email } }).to_string();
        std::fs::write(dir.join(spec::CLAUDE_JSON), text).unwrap();
    };
    let elsewhere = tempfile::tempdir().unwrap();
    let places = Places {
        root: rig.root.path().to_path_buf(),
        root_json: elsewhere.path().join("root.json"),
    };
    let start = |dir: &Path| {
        let path = dir.join("projects/w/s-1.jsonl");
        let extra = json!({ "transcript_path": path });
        rig.hook("session-start", Some("s-1"), Some("r:"), extra);
        rig.host
            .inner()
            .meta
            .insert((SURFACE, "claude-session-id".to_owned()), "s-1".to_owned());
        mismatch::check(&rig.host, SURFACE, rig.data.path(), &places)
            .map(|m| (m.running, m.default))
    };
    let (a, b) = (store.home_path(&rig.a), store.home_path(&rig.b));
    assert_eq!(start(&a), None, "이메일을 모르면 알리지 않는다");
    login(&a, "Me@x.io");
    login(&b, "me@x.io");
    assert_eq!(start(&a), None);
    login(&a, "work@x.io");
    let pair = |running: &str| Some((running.to_owned(), "me@x.io".to_owned()));
    assert_eq!(start(&a), pair("work@x.io"));
    assert_eq!(start(&b), None);
    login(elsewhere.path(), "mine@x.io");
    assert_eq!(start(elsewhere.path()), pair("mine@x.io"));
}

/// 계정 창 페이지의 요청은 계정 명령과 같은 저장소에 닿는다.
#[test]
fn the_accounts_page_signs_in_cancels_selects_and_restarts() {
    use tasty_account_picker::Request;
    let rig = Rig::new();
    let accounts = super::commands::Accounts::with_root(rig.root.path().to_path_buf());
    let synced = std::cell::Cell::new(0);
    let page = |request: Request| {
        let sync = |_: &Path| synced.set(synced.get() + 1);
        super::page::request(
            &request,
            &accounts,
            &Arc::default(),
            &rig.host,
            rig.data(),
            sync,
            &tr(),
        )
        .unwrap()
    };
    let rows = || page(Request::List)["rows"].as_array().unwrap().len();
    let before = rows();

    let job = page(Request::Add("New".into()))["job"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(rig.host.count("workspace.create"), 1);
    assert_eq!(page(Request::Status(job.clone()))["state"], "signing_in");
    page(Request::Cancel(job.clone()));
    assert_eq!(page(Request::Status(job))["state"], "cancelled");
    assert_eq!(rows(), before);

    assert_eq!(page(Request::List)["default"], rig.b.as_str());
    assert_eq!(synced.get(), 0);
    page(Request::Select(rig.a.as_str().to_owned()));
    assert_eq!(page(Request::List)["default"], rig.a.as_str());
    assert_eq!(synced.get(), 1);

    let restarted = page(Request::Restart);
    assert!(restarted["message"].as_str().is_some_and(|m| !m.is_empty()));
}
