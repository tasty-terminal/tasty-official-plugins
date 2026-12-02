//! 설정 검사. 설치판은 가짜 실행 함수로 흉내 내고, 그룹 정리만 unix에서 실제 셸로 본다.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tasty_plugin_sdk::PluginError;

use super::*;

const MODE: &str = "default_permission_mode";
const CLAUDE: &str = "/opt/claude/bin/claude";
const VERSION: &str = "2.1.334 (Claude Code)";
const HELP: &str = "Usage: claude [options] [command] [prompt]\n\nOptions:\n  -d, --debug [filter]  \
                    Enable debug mode\n  --permission-mode <mode>  Permission mode to use for the \
                    session\n";
const ALLOWED: [&str; 7] = [
    "acceptEdits",
    "auto",
    "bypassPermissions",
    "manual",
    "dontAsk",
    "plan",
    "inherit",
];

fn tr() -> Translator {
    let lang_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lang");
    Translator::load(&lang_dir, "en")
}

/// 설치판이 값을 권한 모드 파싱 오류로 거절할 때의 stderr.
fn refusal(value: &str) -> String {
    format!(
        "error: option '--permission-mode <mode>' argument '{value}' is invalid. Allowed choices \
         are acceptEdits, auto, bypassPermissions, manual, dontAsk, plan.\n"
    )
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

/// 설정을 정해 둔 대로 답하고 받은 메서드를 기록한다. `Err`면 조회 오류다.
struct SettingsHost {
    value: Result<Option<Value>, ()>,
    methods: RefCell<Vec<String>>,
}

impl SettingsHost {
    fn new(value: Result<Option<Value>, ()>) -> Self {
        Self {
            value,
            methods: RefCell::default(),
        }
    }
}

impl HostCall for SettingsHost {
    fn call(&self, method: &str, params: Value) -> Result<Value, PluginError> {
        self.methods.borrow_mut().push(method.to_string());
        assert_eq!(params, json!({ "storage_key": MODE }));
        match &self.value {
            Err(()) => Err(PluginError::HostCall {
                method: method.to_string(),
                message: "settings store unavailable".into(),
                code: None,
            }),
            Ok(Some(v)) => Ok(json!({ "value": v })),
            Ok(None) => Ok(json!({ "value": null })),
        }
    }
}

/// 가짜 실행 결과.
#[derive(Clone, Debug)]
enum Answer {
    Exit(i32, String, String),
    Timeout,
    NotStarted,
    Isolation,
}

fn exit(rc: i32, stdout: &str, stderr: &str) -> Answer {
    Answer::Exit(rc, stdout.to_string(), stderr.to_string())
}

/// 대조값 실행의 기본 답.
fn control_refused() -> Answer {
    exit(1, "", &refusal(CONTROL_VALUE))
}

/// 가짜 설치판. 실행 명령과 정리 순서를 기록한다.
struct Fake {
    found: bool,
    answers: Vec<(Vec<String>, Answer)>,
    spawned: Rc<RefCell<Vec<ProbeCommand>>>,
    events: Rc<RefCell<Vec<String>>>,
    parent: tempfile::TempDir,
    made: RefCell<Option<PathBuf>>,
    fail_make: bool,
    fail_remove: bool,
    base: Instant,
    clock: Rc<Cell<Duration>>,
    /// 임시 폴더 지우기에 드는 가짜 시간.
    remove_cost: Duration,
}

impl Fake {
    fn new(answers: &[(&[&str], Answer)]) -> Self {
        Self {
            found: true,
            answers: answers
                .iter()
                .map(|(a, r)| (strings(a), r.clone()))
                .collect(),
            spawned: Rc::default(),
            events: Rc::default(),
            parent: tempfile::tempdir().unwrap(),
            made: RefCell::default(),
            fail_make: false,
            fail_remove: false,
            base: Instant::now(),
            clock: Rc::default(),
            remove_cost: Duration::ZERO,
        }
    }

    fn args(&self) -> Vec<Vec<String>> {
        self.spawned
            .borrow()
            .iter()
            .map(|c| c.args.clone())
            .collect()
    }

    fn default_answer(args: &[String]) -> Answer {
        match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["--version"] => exit(0, &format!("{VERSION}\n"), ""),
            ["--help"] => exit(0, HELP, ""),
            ["--permission-mode", CONTROL_VALUE, "--help"] => control_refused(),
            _ => exit(0, HELP, ""),
        }
    }
}

struct FakeChild {
    answer: Answer,
    events: Rc<RefCell<Vec<String>>>,
    clock: Rc<Cell<Duration>>,
}

impl ProbeChild for FakeChild {
    fn wait(&mut self, _limit: Duration) -> bool {
        self.clock.set(self.clock.get() + Duration::from_millis(10));
        !matches!(self.answer, Answer::Timeout)
    }

    fn stop(&mut self) -> Option<i32> {
        self.events.borrow_mut().push("stop".into());
        match self.answer {
            Answer::Exit(rc, ..) => Some(rc),
            _ => None,
        }
    }

    fn output(&mut self) -> (String, String) {
        match &self.answer {
            Answer::Exit(_, out, err) => (out.clone(), err.clone()),
            _ => (String::new(), String::new()),
        }
    }
}

impl Installed for Fake {
    fn locate(&mut self) -> Result<PathBuf, String> {
        if self.found {
            Ok(PathBuf::from(CLAUDE))
        } else {
            Err("claude executable was not found in the execution PATH".into())
        }
    }

    fn make_dir(&mut self) -> std::io::Result<PathBuf> {
        if self.fail_make {
            return Err(std::io::Error::other("no space left"));
        }
        let dir = self.parent.path().join("probe");
        std::fs::create_dir(&dir)?;
        *self.made.borrow_mut() = Some(dir.clone());
        Ok(dir)
    }

    fn spawn(&mut self, command: &ProbeCommand) -> Result<Box<dyn ProbeChild>, SpawnError> {
        self.spawned.borrow_mut().push(command.clone());
        self.events
            .borrow_mut()
            .push(format!("spawn {}", command.args.join(" ")));
        let answer = self
            .answers
            .iter()
            .find(|(args, _)| *args == command.args)
            .map(|(_, a)| a.clone())
            .unwrap_or_else(|| Fake::default_answer(&command.args));
        match answer {
            Answer::NotStarted => Err(SpawnError::NotStarted("exec format error".into())),
            Answer::Isolation => Err(SpawnError::Isolation("job assignment failed".into())),
            answer => Ok(Box::new(FakeChild {
                answer,
                events: self.events.clone(),
                clock: self.clock.clone(),
            })),
        }
    }

    fn remove_dir(&mut self, dir: &Path) -> std::io::Result<()> {
        self.clock.set(self.clock.get() + self.remove_cost);
        self.events.borrow_mut().push("remove".into());
        if self.fail_remove {
            return Err(std::io::Error::other("busy"));
        }
        std::fs::remove_dir_all(dir)
    }

    fn now(&self) -> Instant {
        self.base + self.clock.get()
    }
}

fn limits(fake: &Fake) -> Limits {
    Limits {
        deadline: fake.base + Duration::from_secs(60),
        run: Duration::from_secs(10),
        reserve: Duration::from_secs(5),
    }
}

/// 저장값과 입력으로 검사한다. 설정 조회 외의 호스트 호출이 없는지도 본다.
fn run(stored: Result<Option<Value>, ()>, params: Value, fake: &mut Fake) -> Value {
    let host = SettingsHost::new(stored);
    let request = parse_request(&params, &tr()).unwrap();
    let limits = limits(fake);
    let out = check(&host, &request, fake, limits, &tr());
    assert!(
        host.methods
            .borrow()
            .iter()
            .all(|m| m == "settings.get_plugin_setting"),
        "{:?}",
        host.methods.borrow()
    );
    out
}

fn stored(value: Value) -> Result<Option<Value>, ()> {
    Ok(Some(value))
}

fn skip() -> Value {
    json!({ "skip_installed": true })
}

fn item(out: &Value) -> &Value {
    &out["items"][0]
}

fn blocker_codes(out: &Value) -> Vec<String> {
    out["save_blockers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["code"].as_str().unwrap().to_string())
        .collect()
}

fn diagnostic_codes(out: &Value) -> Vec<String> {
    out["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["code"].as_str().unwrap().to_string())
        .collect()
}

/// (ok, complete, runnable, save_allowed).
fn verdict(out: &Value) -> (bool, bool, bool, bool) {
    let flag = |k: &str| out[k].as_bool().unwrap();
    (
        flag("ok"),
        flag("complete"),
        flag("runnable"),
        flag("save_allowed"),
    )
}

/// 설치판을 건너뛴 저장값 검사의 응답 전체.
#[test]
fn stored_values_without_the_installed_check() {
    let mut fake = Fake::new(&[]);
    let out = run(Ok(None), skip(), &mut fake);
    assert_eq!(
        out,
        json!({
            "format": "draft-1",
            "mode": "stored",
            "ok": true,
            "complete": true,
            "runnable": true,
            "installed_check": "skipped",
            "save_allowed": true,
            "save_blockers": [],
            "effective_flags": "",
            "diagnostics": [],
            "claude": null,
            "items": [{
                "key": MODE, "source": "stored", "value": null, "status": "ok",
                "installed": "not_applicable", "blocking": false, "origin": null,
                "effective_flags": "", "allowed": ALLOWED, "detail": "",
            }],
        })
    );
    assert!(fake.spawned.borrow().is_empty());

    for unset in [json!(""), json!("inherit")] {
        let out = run(stored(unset.clone()), skip(), &mut fake);
        assert_eq!(item(&out)["status"], "ok");
        assert_eq!(item(&out)["value"], unset);
        assert_eq!(out["effective_flags"], "");
    }

    let out = run(stored(json!("plan")), skip(), &mut fake);
    assert_eq!(item(&out)["installed"], "skipped");
    assert_eq!(item(&out)["effective_flags"], "--permission-mode plan");
    assert_eq!(out["effective_flags"], "--permission-mode plan");
    assert_eq!(verdict(&out), (true, true, true, true));

    let out = run(stored(json!("yolo")), skip(), &mut fake);
    assert_eq!(
        out,
        json!({
            "format": "draft-1",
            "mode": "stored",
            "ok": false,
            "complete": true,
            "runnable": false,
            "installed_check": "skipped",
            "save_allowed": false,
            "save_blockers": [{
                "code": "invalid", "key": MODE,
                "detail": tr().t("claude.settings_check.invalid").replace("{key}", MODE),
            }],
            "effective_flags": null,
            "diagnostics": [],
            "claude": null,
            "items": [{
                "key": MODE, "source": "stored", "value": "yolo", "status": "invalid",
                "installed": "not_applicable", "blocking": true, "origin": null,
                "effective_flags": "", "allowed": ALLOWED,
                "detail": tr().t("claude.settings_check.invalid").replace("{key}", MODE),
            }],
        })
    );

    let out = run(stored(json!(5)), skip(), &mut fake);
    assert_eq!(
        (&item(&out)["status"], &item(&out)["value"]),
        (&json!("invalid"), &json!(5))
    );

    let out = run(Err(()), skip(), &mut fake);
    assert_eq!(item(&out)["status"], "unreadable");
    assert!(
        item(&out)["detail"]
            .as_str()
            .unwrap()
            .contains("settings store unavailable"),
        "{out}"
    );
    assert_eq!(verdict(&out), (false, false, false, false));
    assert_eq!(blocker_codes(&out), ["unreadable"]);
}

/// 설치판 대조는 판 번호, 옵션 줄, 대조값, 저장값 순서로 실행하고 결과 전체를 싣는다.
#[test]
fn an_accepted_value_runs_the_four_probes_in_order() {
    let mut fake = Fake::new(&[]);
    let out = run(stored(json!("plan")), json!({}), &mut fake);
    assert_eq!(
        fake.args(),
        [
            strings(&["--version"]),
            strings(&["--help"]),
            strings(&["--permission-mode", CONTROL_VALUE, "--help"]),
            strings(&["--permission-mode", "plan", "--help"]),
        ]
    );
    let accepted = tr()
        .t("claude.settings_check.accepted")
        .replace("{path}", CLAUDE);
    assert_eq!(
        out,
        json!({
            "format": "draft-1",
            "mode": "stored",
            "ok": true,
            "complete": true,
            "runnable": true,
            "installed_check": "done",
            "save_allowed": true,
            "save_blockers": [],
            "effective_flags": "--permission-mode plan",
            "diagnostics": [],
            "claude": { "path": CLAUDE, "version": VERSION, "resolved_in": "plugin_process" },
            "items": [{
                "key": MODE, "source": "stored", "value": "plan", "status": "ok",
                "installed": "accepted", "blocking": false, "origin": null,
                "effective_flags": "--permission-mode plan", "allowed": ALLOWED,
                "detail": accepted,
            }],
        })
    );
    // 판 번호만 읽고 값을 대조하지 않는다.
    for value in [Ok(None), stored(json!("yolo")), Err(())] {
        let mut fake = Fake::new(&[]);
        let out = run(value, json!({}), &mut fake);
        assert_eq!(fake.args(), [strings(&["--version"])]);
        assert_eq!(item(&out)["installed"], "not_applicable");
    }
}

/// 설치판 거절은 저장값 모드와 이 키를 바꾸는 제안에서는 저장을 막고, 이 키가 없는 제안에서는
/// 막지 않는다. 어느 쪽이든 지금 저장값으로는 실행할 수 없다.
#[test]
fn an_installed_rejection_blocks_only_the_change_that_brings_it() {
    let refused = || {
        Fake::new(&[(
            &["--permission-mode", "plan", "--help"],
            exit(1, "", &refusal("plan")),
        )])
    };
    let line = refusal("plan").trim().to_string();

    let out = run(stored(json!("plan")), json!({}), &mut refused());
    assert_eq!(item(&out)["installed"], "rejected_value");
    assert_eq!(
        (&item(&out)["blocking"], &item(&out)["origin"]),
        (&json!(true), &Value::Null)
    );
    assert_eq!(item(&out)["effective_flags"], "");
    assert_eq!(out["effective_flags"], Value::Null);
    assert_eq!(verdict(&out), (false, true, false, false));
    assert_eq!(
        out["save_blockers"],
        json!([{ "code": "rejected_by_installed", "key": MODE, "detail": line }])
    );
    assert!(
        item(&out)["detail"]
            .as_str()
            .unwrap()
            .contains(&format!("({CLAUDE}) rejected it: {line}")),
        "{out}"
    );

    let out = run(
        Ok(None),
        json!({ "proposed": { MODE: "plan" } }),
        &mut refused(),
    );
    assert_eq!(
        (&item(&out)["source"], &item(&out)["origin"]),
        (&json!("proposed"), &json!("introduced"))
    );
    assert_eq!(blocker_codes(&out), ["rejected_by_installed"]);
    assert_eq!(verdict(&out), (false, true, false, false));

    for proposed in [json!({}), json!({ "unrelated": 1 }), json!("{}")] {
        let out = run(
            stored(json!("plan")),
            json!({ "proposed": proposed }),
            &mut refused(),
        );
        assert_eq!(out["mode"], "proposed");
        assert_eq!(
            (
                &item(&out)["source"],
                &item(&out)["blocking"],
                &item(&out)["origin"]
            ),
            (&json!("stored"), &json!(true), &json!("pre_existing"))
        );
        assert!(blocker_codes(&out).is_empty(), "{out}");
        assert_eq!(verdict(&out), (false, true, false, true));
    }
}

/// 제안값은 저장 뒤의 상태로 판정하고, 이번 변경이 만든 오류와 확인 실패만 저장을 막는다.
#[test]
fn proposals_are_judged_on_the_state_after_saving() {
    let proposed = |v: Value| json!({ "proposed": v, "skip_installed": true });
    let mut fake = Fake::new(&[]);

    let out = run(
        stored(json!("yolo")),
        proposed(json!({ MODE: "plan" })),
        &mut fake,
    );
    assert_eq!(
        (&item(&out)["status"], &item(&out)["value"]),
        (&json!("ok"), &json!("plan"))
    );
    assert_eq!(verdict(&out), (true, true, true, true));

    let out = run(Ok(None), proposed(json!({ MODE: "yolo" })), &mut fake);
    assert_eq!(
        (&item(&out)["status"], &item(&out)["origin"]),
        (&json!("invalid"), &json!("introduced"))
    );
    assert_eq!(blocker_codes(&out), ["invalid"]);

    let out = run(stored(json!("yolo")), proposed(json!({})), &mut fake);
    assert_eq!(item(&out)["origin"], "pre_existing");
    assert!(blocker_codes(&out).is_empty());
    assert_eq!(verdict(&out), (false, true, false, true));

    // 제안이 이 키를 다루지 않으면 조회 실패가 저장을 막지 않는다.
    let out = run(Err(()), proposed(json!({ "unrelated": true })), &mut fake);
    assert_eq!(item(&out)["status"], "unreadable");
    assert!(blocker_codes(&out).is_empty());
    assert_eq!(verdict(&out), (false, true, false, true));

    // 제안이 null이면 미설정을 제안한 것이다.
    let out = run(
        stored(json!("yolo")),
        proposed(json!({ MODE: null })),
        &mut fake,
    );
    assert_eq!(
        (&item(&out)["status"], &item(&out)["source"]),
        (&json!("ok"), &json!("proposed"))
    );

    for bad in [json!(5), json!("not json"), json!("[1]")] {
        let err = parse_request(&json!({ "proposed": bad }), &tr()).unwrap_err();
        assert_eq!(err.code, -32602);
    }
    assert!(fake.spawned.borrow().is_empty());
}

/// 옵션 줄이 없는 도움말은 옵션 부재를 확인한 것이라 확인 실패가 아니다.
#[test]
fn help_without_the_option_rejects_the_flag() {
    let fake = || {
        Fake::new(&[(
            &["--help"],
            exit(0, "Usage: claude [options]\n  --permission-modes  x\n", ""),
        )])
    };
    let mut probe = fake();
    let out = run(stored(json!("plan")), json!({}), &mut probe);
    assert_eq!(
        probe.args(),
        [strings(&["--version"]), strings(&["--help"])]
    );
    assert_eq!(item(&out)["installed"], "rejected_flag");
    let detail = tr()
        .t("claude.settings_check.no_option")
        .replace("{path}", CLAUDE)
        .replace("{flag}", "--permission-mode");
    assert_eq!(item(&out)["detail"], detail);
    assert_eq!(
        out["save_blockers"],
        json!([{ "code": "rejected_by_installed", "key": MODE, "detail": detail }])
    );
    assert_eq!(verdict(&out), (false, true, false, false));

    let out = run(
        stored(json!("plan")),
        json!({ "proposed": { MODE: "plan" } }),
        &mut fake(),
    );
    assert_eq!(item(&out)["origin"], "introduced");
    assert_eq!(blocker_codes(&out), ["rejected_by_installed"]);

    let out = run(
        stored(json!("plan")),
        json!({ "proposed": {} }),
        &mut fake(),
    );
    assert_eq!(item(&out)["origin"], "pre_existing");
    assert!(blocker_codes(&out).is_empty());
    assert_eq!(verdict(&out), (false, true, false, true));
}

/// 대조를 끝내지 못하면 확인 실패이고 저장을 막는다. 앞 단계가 실패하면 뒤 단계는 실행하지 않는다.
#[test]
fn every_unfinished_probe_leaves_the_value_unchecked() {
    let help = &["--help"][..];
    let control = &["--permission-mode", CONTROL_VALUE, "--help"][..];
    let value = &["--permission-mode", "plan", "--help"][..];
    for (args, answer, runs, diagnostics) in [
        (help, Answer::Timeout, 2, vec![]),
        (help, exit(2, "", "error: unknown\n"), 2, vec![]),
        (help, Answer::NotStarted, 2, vec![]),
        (help, Answer::Isolation, 2, vec!["isolation_failed"]),
        (control, exit(0, HELP, ""), 3, vec![]),
        (control, exit(1, "", "error: something else\n"), 3, vec![]),
        (control, Answer::Timeout, 3, vec![]),
        (control, Answer::Isolation, 3, vec!["isolation_failed"]),
        (value, Answer::Timeout, 4, vec![]),
        (value, Answer::NotStarted, 4, vec![]),
        (value, exit(1, "", &refusal("other")), 4, vec![]),
        (value, exit(3, "", "error: crashed\n"), 4, vec![]),
    ] {
        let mut fake = Fake::new(&[(args, answer.clone())]);
        let out = run(stored(json!("plan")), json!({}), &mut fake);
        let what = format!("{args:?} {answer:?}");
        assert_eq!(fake.args().len(), runs, "{what}");
        assert_eq!(item(&out)["installed"], "unchecked", "{what}");
        assert_eq!(diagnostic_codes(&out), diagnostics, "{what}");
        let mut blockers = vec!["installed_unchecked".to_string()];
        blockers.extend(diagnostics.iter().map(|d| d.to_string()));
        assert_eq!(blocker_codes(&out), blockers, "{what}");
        assert_eq!(verdict(&out), (false, false, true, false), "{what}");
        assert_eq!(out["effective_flags"], "--permission-mode plan", "{what}");
    }

    let mut fake = Fake::new(&[(control, exit(0, HELP, ""))]);
    let out = run(stored(json!("plan")), json!({}), &mut fake);
    let detail = item(&out)["detail"].as_str().unwrap().to_string();
    assert!(detail.contains(CONTROL_VALUE), "{detail}");
    assert!(detail.contains("rc 0"), "{detail}");
}

/// 판 번호·탐색·격리의 실패는 진단으로 남고 저장을 막는다. 정리 실패만은 막지 않는다.
#[test]
fn diagnostics_block_saving_except_a_failed_cleanup() {
    let version = &["--version"][..];
    for (answer, code) in [
        (Answer::NotStarted, "version_failed"),
        (Answer::Isolation, "isolation_failed"),
        (exit(0, "Claude Code\n", ""), "version_failed"),
        (exit(1, "", "error: no\n"), "version_failed"),
    ] {
        let mut fake = Fake::new(&[(version, answer.clone())]);
        let out = run(Ok(None), json!({}), &mut fake);
        assert_eq!(diagnostic_codes(&out), [code], "{answer:?}");
        assert_eq!(blocker_codes(&out), [code], "{answer:?}");
        assert_eq!(out["claude"]["version"], Value::Null);
        assert_eq!(verdict(&out), (false, false, true, false), "{answer:?}");
    }

    let mut fake = Fake::new(&[]);
    fake.found = false;
    let out = run(stored(json!("plan")), json!({}), &mut fake);
    assert!(fake.spawned.borrow().is_empty());
    assert_eq!(out["claude"], Value::Null);
    assert_eq!(item(&out)["installed"], "unchecked");
    assert_eq!(diagnostic_codes(&out), ["claude_not_found"]);
    assert_eq!(
        blocker_codes(&out),
        ["installed_unchecked", "claude_not_found"]
    );

    let mut fake = Fake::new(&[]);
    fake.fail_make = true;
    let out = run(stored(json!("plan")), json!({}), &mut fake);
    assert!(fake.spawned.borrow().is_empty());
    assert_eq!(diagnostic_codes(&out), ["isolation_failed"]);

    let mut fake = Fake::new(&[]);
    fake.fail_remove = true;
    let out = run(stored(json!("plan")), json!({}), &mut fake);
    let root = fake.made.borrow().clone().unwrap();
    assert_eq!(diagnostic_codes(&out), ["cleanup_failed"]);
    assert!(
        out["diagnostics"][0]["detail"]
            .as_str()
            .unwrap()
            .contains(&root.display().to_string())
    );
    assert!(blocker_codes(&out).is_empty());
    assert_eq!(verdict(&out), (true, true, true, true));

    // 마지막 정리가 기한을 넘기면 얻은 결과를 버린다.
    let mut fake = Fake::new(&[]);
    fake.remove_cost = Duration::from_secs(61);
    let out = run(stored(json!("plan")), json!({}), &mut fake);
    assert_eq!(item(&out)["installed"], "unchecked");
    assert_eq!(out["claude"]["version"], Value::Null);
    assert_eq!(diagnostic_codes(&out), ["deadline_exceeded"]);
    assert_eq!(verdict(&out), (false, false, true, false));
}

/// 실행마다 같은 격리 폴더·환경·지울 변수로 띄우고, 자식을 정리한 뒤 폴더를 지운다.
#[test]
fn every_run_is_isolated_and_cleaned_before_the_folder_is_removed() {
    let mut fake = Fake::new(&[]);
    run(stored(json!("plan")), json!({}), &mut fake);
    let root = fake.made.borrow().clone().unwrap();
    let mut keys = vec![
        "CLAUDE_CONFIG_DIR",
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
    ];
    if cfg!(windows) {
        keys.push("USERPROFILE");
    }
    for command in fake.spawned.borrow().iter() {
        assert_eq!(command.cwd, root);
        let got: Vec<&str> = command.envs.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(got, keys);
        assert!(command.envs.iter().all(|(_, v)| v.starts_with(&root)));
        assert_eq!(
            command.remove,
            strings(&[
                "TASTY_PLUGIN_ID",
                "TASTY_PLUGIN_DIR",
                "TASTY_PLUGIN_DATA_DIR",
                "TASTY_PLUGIN_CONFIG_PATH",
                "TASTY_PLUGIN_LOG_PATH",
                "TASTY_HOST_IPC_PORT",
                "TASTY_PLUGIN_TOKEN",
                "TASTY_HOST_API_VERSION",
                "TASTY_PLUGIN_HANDLE_ENDPOINT",
            ])
        );
    }
    assert!(!root.exists());
    assert_eq!(
        *fake.events.borrow(),
        [
            "spawn --version",
            "stop",
            "spawn --help",
            "stop",
            &format!("spawn --permission-mode {CONTROL_VALUE} --help"),
            "stop",
            "spawn --permission-mode plan --help",
            "stop",
            "remove",
        ]
    );
}

/// 파싱 오류 줄은 그 옵션과 그 값이 함께 든 rc 1 줄만 인정한다.
#[test]
fn only_the_parse_error_for_the_value_counts_as_a_rejection() {
    let ran = |rc: Option<i32>, stderr: &str| Ran::Exited {
        rc,
        stdout: String::new(),
        stderr: stderr.to_string(),
    };
    assert_eq!(
        classify("plan", &ran(Some(1), &refusal("plan"))),
        InstalledResult::RejectedValue(refusal("plan").trim().to_string())
    );
    assert_eq!(
        classify("plan", &ran(Some(0), "")),
        InstalledResult::Accepted
    );
    // 값 이름이 없는 꼴도 같은 옵션이다.
    let bare = "error: option '--permission-mode' argument 'plan' is invalid.";
    assert_eq!(
        classify("plan", &ran(Some(1), bare)),
        InstalledResult::RejectedValue(bare.to_string())
    );
    for (rc, stderr) in [
        (Some(1), refusal("auto")),
        (Some(2), refusal("plan")),
        (None, refusal("plan")),
        (
            Some(1),
            "error: option '--model <model>' argument 'plan' is invalid.".to_string(),
        ),
        (
            Some(1),
            "error: option '--permission-modes <mode>' argument 'plan' is invalid.".to_string(),
        ),
        (
            Some(1),
            "error: option '--permission-mode-x' argument 'plan' is invalid.".to_string(),
        ),
    ] {
        assert!(
            matches!(
                classify("plan", &ran(rc, &stderr)),
                InstalledResult::Unchecked(_)
            ),
            "{rc:?} {stderr}"
        );
    }
    assert!(help_lists_option(HELP));
    assert!(help_lists_option("  -p, --permission-mode <mode>  x\n"));
    assert!(!help_lists_option(
        "  --model <model>  also see --permission-mode\n"
    ));
    assert!(!help_lists_option("  --permission-modes  x\n"));
    assert_eq!(version_line(VERSION), Some(VERSION.to_string()));
    assert_eq!(version_line("Claude Code\n"), None);
}

/// 실제 실행 명령은 호스트 IPC 변수를 지우고 격리 변수를 덮어쓴다.
#[cfg(unix)]
#[test]
fn the_real_command_drops_the_host_ipc_variables() {
    let dir = tempfile::tempdir().unwrap();
    let execution = tasty_utils::execution::ExecutionContext::capture("sh").expect("sh on PATH");
    let command = ProbeCommand {
        args: strings(&["-c", "true"]),
        envs: isolated_envs(dir.path()),
        remove: HOST_ENV.iter().map(|k| k.to_string()).collect(),
        cwd: dir.path().to_path_buf(),
    };
    let cmd = super::real::command_for(&execution, &command).unwrap();
    let envs: Vec<(String, Option<String>)> = cmd
        .get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.map(|v| v.to_string_lossy().into_owned()),
            )
        })
        .collect();
    for key in HOST_ENV {
        assert!(envs.contains(&(key.to_string(), None)), "{key}: {envs:?}");
    }
    for (key, value) in &command.envs {
        assert!(
            envs.contains(&(key.clone(), Some(value.to_string_lossy().into_owned()))),
            "{key}: {envs:?}"
        );
        assert!(value.is_dir(), "{}", value.display());
    }
}

/// 부모 환경에 호스트 IPC 토큰이 있어도 실제로 띄운 검사 자식은 그 변수를 보지 못한다. 시험
/// 프로세스의 환경을 바꾸지 않도록 이 시험 실행 파일을 토큰을 넣은 환경으로 다시 띄워 그 안에서
/// 본다. 같은 환경에서 지우지 않고 띄운 `sh`는 토큰을 보는 것이 대조다.
#[cfg(unix)]
#[test]
fn a_real_probe_child_does_not_see_the_host_token() {
    const CHILD_MARK: &str = "TASTY_CLAUDE_SETTINGS_CHECK_TOKEN_CHILD";
    const TOKEN: &str = "parent-token";
    const SHOW: &str = "printf '%s' \"${TASTY_PLUGIN_TOKEN-unset}\"";
    if std::env::var_os(CHILD_MARK).is_some() {
        let plain = std::process::Command::new("sh")
            .args(["-c", SHOW])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&plain.stdout), TOKEN);
        let dir = tempfile::tempdir().unwrap();
        let mut child = super::real::spawn_shell(&format!("{SHOW} > seen"), dir.path());
        assert!(child.wait(Duration::from_secs(5)));
        assert_eq!(child.stop(), Some(0));
        let seen = std::fs::read_to_string(dir.path().join("seen")).unwrap();
        assert_eq!(seen, "unset");
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "settings_check::tests::a_real_probe_child_does_not_see_the_host_token",
            "--test-threads=1",
        ])
        .env(CHILD_MARK, "1")
        .env("TASTY_PLUGIN_TOKEN", TOKEN)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("1 passed"), "{stdout}");
}

/// 셸이 남긴 하위 프로세스가 아직 있는지 본다. 끝난 뒤 init 이 회수할 때까지 잠시 기다린다.
#[cfg(unix)]
fn still_running(pid: &str) -> bool {
    for _ in 0..100 {
        let alive = std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        if !alive {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// 직접 자식이 먼저 끝나도, 시간 초과로 끊어도 같은 그룹의 하위 프로세스까지 끝낸다.
#[cfg(unix)]
#[test]
fn the_whole_process_group_is_ended_after_every_run() {
    let dir = tempfile::tempdir().unwrap();
    for (script, finishes) in [
        ("sleep 30 >/dev/null 2>&1 & echo $! > pid; exit 0", true),
        ("sleep 30 & echo $! > pid; sleep 30", false),
    ] {
        let mut child = super::real::spawn_shell(script, dir.path());
        assert_eq!(
            child.wait(Duration::from_millis(1500)),
            finishes,
            "{script}"
        );
        child.stop();
        let pid = std::fs::read_to_string(dir.path().join("pid")).unwrap();
        assert!(!still_running(pid.trim()), "{script}");
    }
    let mut child = super::real::spawn_shell("exit 4", dir.path());
    assert!(child.pid().is_some());
    assert!(child.wait(Duration::from_secs(5)));
    assert_eq!(child.stop(), Some(4));
}

/// 지연 응답 시험용 설정 원본. 스레드로 옮길 수 있다.
#[derive(Clone)]
struct SendHost(Value);

impl HostCall for SendHost {
    fn call(&self, method: &str, _params: Value) -> Result<Value, PluginError> {
        assert_eq!(method, "settings.get_plugin_setting");
        Ok(json!({ "value": self.0 }))
    }
}

/// 받은 답을 넘기는 가짜 미룬 답.
struct SentReply(std::sync::mpsc::Sender<Result<Value, IpcMethodError>>);

impl Reply for SentReply {
    fn send(self: Box<Self>, result: Result<Value, IpcMethodError>) {
        self.0.send(result).unwrap();
    }
}

fn make_fake() -> MakeInstalled {
    Box::new(|| Box::new(Fake::new(&[])) as Box<dyn Installed>)
}

/// 답을 미룰 수 있으면 바로 돌아오고 같은 응답을 미룬 답으로 보낸다. 미룰 수 없으면 그 자리에서 답한다.
#[test]
fn a_deferred_check_answers_with_the_same_response() {
    let checker = Arc::new(Checker::new(tr()));
    let host = SendHost(json!("plan"));
    let direct = handle_with(&checker, &host, &json!({}), || None, make_fake()).unwrap();
    assert_eq!(item(&direct)["installed"], "accepted");

    let (tx, rx) = std::sync::mpsc::channel();
    let early = handle_with(
        &checker,
        &host,
        &json!({}),
        || Some(Box::new(SentReply(tx)) as Box<dyn Reply>),
        make_fake(),
    )
    .unwrap();
    assert_eq!(early, Value::Null);
    let deferred = rx.recv_timeout(Duration::from_secs(30)).unwrap().unwrap();
    assert_eq!(deferred, direct);

    // 입력 오류는 미루지 않고 바로 돌려준다.
    let err = handle_with(
        &checker,
        &host,
        &json!({ "proposed": 1 }),
        || panic!("an input error is not deferred"),
        make_fake(),
    )
    .unwrap_err();
    assert_eq!(err.code, -32602);

    let main = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs"),
    )
    .unwrap();
    let at = main
        .find("\"claude.settings_check\" =>")
        .expect("dispatch arm");
    let arm = &main[at..at + 400];
    assert!(arm.contains("settings_check::handle("), "{arm}");
    assert!(arm.contains("ctx.defer()"), "{arm}");
}
