//! 설정 검사. 설치판은 가짜 실행 함수로 흉내 내고, 그룹 정리만 unix에서 실제 셸로 본다.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use tasty_plugin_sdk::PluginError;

use super::*;

const APPROVAL: &str = "default_approval_policy";
const SANDBOX: &str = "default_sandbox_mode";
const TOGGLE: &str = "auto_bypass";
const BYPASS: &str = "--dangerously-bypass-approvals-and-sandbox";
const CODEX: &str = "/opt/codex/bin/codex";

fn tr() -> Translator {
    let lang_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lang");
    Translator::load(&lang_dir, "en")
}

/// 설정을 정해 둔 대로 답하고 받은 메서드를 기록한다. 값이 None이면 조회 오류다.
#[derive(Default)]
struct SettingsHost {
    values: HashMap<&'static str, Option<Value>>,
    methods: RefCell<Vec<String>>,
    /// 조회가 쓰는 가짜 시간. 상한보다 길면 상한까지 기다리다 실패한다.
    delays: HashMap<&'static str, Duration>,
    clock: Rc<Cell<Duration>>,
}

impl SettingsHost {
    fn with(pairs: &[(&'static str, Option<Value>)]) -> Self {
        Self {
            values: pairs.iter().cloned().collect(),
            ..Self::default()
        }
    }
}

impl HostCall for SettingsHost {
    fn call_within(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, PluginError> {
        let key = params["storage_key"].as_str().unwrap_or("");
        let delay = self.delays.get(key).copied().unwrap_or_default();
        if delay >= timeout {
            self.methods.borrow_mut().push(method.to_string());
            self.clock.set(self.clock.get() + timeout);
            return Err(PluginError::HostCall {
                method: method.to_string(),
                message: "no response".into(),
                code: None,
            });
        }
        self.clock.set(self.clock.get() + delay);
        self.call(method, params)
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, PluginError> {
        self.methods.borrow_mut().push(method.to_string());
        let key = params["storage_key"].as_str().unwrap_or("");
        match self.values.get(key) {
            Some(None) => Err(PluginError::HostCall {
                method: method.to_string(),
                message: "settings store unavailable".into(),
                code: None,
            }),
            Some(Some(v)) => Ok(json!({ "value": v })),
            None => Ok(json!({ "value": null })),
        }
    }
}

/// 가짜 실행 결과.
#[derive(Clone)]
enum Answer {
    Exit(i32, &'static str, &'static str),
    Timeout,
    NotStarted,
    Isolation,
}

/// 가짜 설치판. 실행 인자·환경과 정리 순서를 기록한다.
struct Fake {
    found: bool,
    answers: Vec<(Vec<&'static str>, Answer)>,
    spawned: Rc<RefCell<Vec<ProbeCommand>>>,
    events: Rc<RefCell<Vec<String>>>,
    parent: tempfile::TempDir,
    made: RefCell<Option<PathBuf>>,
    fail_make: bool,
    fail_remove: bool,
    base: Instant,
    clock: Rc<Cell<Duration>>,
    /// 실행마다 흐르는 가짜 시간.
    step: Duration,
    /// 기동·임시 폴더 지우기에 드는 가짜 시간.
    spawn_cost: Duration,
    remove_cost: Duration,
    /// 이 인자로 기동할 때만 더 드는 가짜 시간.
    slow_spawn: Option<(Vec<&'static str>, Duration)>,
    /// 자식 대기에 준 상한.
    waits: Rc<RefCell<Vec<Duration>>>,
}

impl Fake {
    fn new(answers: &[(&[&'static str], Answer)]) -> Self {
        Self {
            found: true,
            answers: answers
                .iter()
                .map(|(a, r)| (a.to_vec(), r.clone()))
                .collect(),
            spawned: Rc::default(),
            events: Rc::default(),
            parent: tempfile::tempdir().unwrap(),
            made: RefCell::default(),
            fail_make: false,
            fail_remove: false,
            base: Instant::now(),
            clock: Rc::default(),
            step: Duration::from_millis(10),
            spawn_cost: Duration::ZERO,
            remove_cost: Duration::ZERO,
            slow_spawn: None,
            waits: Rc::default(),
        }
    }

    fn args(&self) -> Vec<Vec<String>> {
        self.spawned
            .borrow()
            .iter()
            .map(|c| c.args.clone())
            .collect()
    }
}

struct FakeChild {
    answer: Answer,
    events: Rc<RefCell<Vec<String>>>,
    clock: Rc<Cell<Duration>>,
    step: Duration,
    waits: Rc<RefCell<Vec<Duration>>>,
}

impl ProbeChild for FakeChild {
    fn wait(&mut self, limit: Duration) -> bool {
        self.waits.borrow_mut().push(limit);
        self.clock.set(self.clock.get() + self.step);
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
        match self.answer {
            Answer::Exit(_, out, err) => (out.to_string(), err.to_string()),
            _ => (String::new(), String::new()),
        }
    }
}

impl Installed for Fake {
    fn locate(&mut self) -> Result<PathBuf, String> {
        if self.found {
            Ok(PathBuf::from(CODEX))
        } else {
            Err("codex executable was not found in the execution PATH".into())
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
        self.clock.set(self.clock.get() + self.spawn_cost);
        if let Some((args, cost)) = &self.slow_spawn
            && *args == command.args
        {
            self.clock.set(self.clock.get() + *cost);
        }
        self.spawned.borrow_mut().push(command.clone());
        self.events
            .borrow_mut()
            .push(format!("spawn {}", command.args.join(" ")));
        let answer = self
            .answers
            .iter()
            .find(|(args, _)| *args == command.args)
            .map(|(_, a)| a.clone())
            .unwrap_or(if command.args == ["--version"] {
                Answer::Exit(0, "codex-cli 0.167.1\n", "")
            } else {
                Answer::Exit(0, "", "")
            });
        match answer {
            Answer::NotStarted => Err(SpawnError::NotStarted("exec format error".into())),
            Answer::Isolation => Err(SpawnError::Isolation("job assignment failed".into())),
            answer => Ok(Box::new(FakeChild {
                answer,
                events: self.events.clone(),
                clock: self.clock.clone(),
                step: self.step,
                waits: self.waits.clone(),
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

/// 저장값과 입력으로 검사한다.
fn run(stored: &[(&'static str, Option<Value>)], params: Value, fake: &mut Fake) -> Value {
    let host = SettingsHost::with(stored);
    run_with(&host, params, fake)
}

fn run_with(host: &SettingsHost, params: Value, fake: &mut Fake) -> Value {
    assert!(Rc::ptr_eq(&host.clock, &fake.clock) || host.delays.is_empty());
    let request = parse_request(&params, &tr()).unwrap();
    let limits = limits(fake);
    let out = check(host, &request, fake, limits, &tr());
    assert!(
        host.methods
            .borrow()
            .iter()
            .all(|m| m == "settings.get_plugin_setting")
    );
    out
}

fn skip() -> Value {
    json!({ "check_installed": false })
}

fn item<'a>(out: &'a Value, key: &str) -> &'a Value {
    out["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["key"] == key)
        .unwrap_or_else(|| panic!("no item {key}: {out}"))
}

fn blocker_codes(out: &Value) -> Vec<(String, Value)> {
    out["save_blockers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| (b["code"].as_str().unwrap().to_string(), b["key"].clone()))
        .collect()
}

/// S1: 설치판을 건너뛴 저장값 검사의 응답 전체.
#[test]
fn stored_values_without_the_installed_check() {
    let mut fake = Fake::new(&[]);
    let out = run(&[], skip(), &mut fake);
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
            "codex": null,
            "items": [
                {
                    "key": APPROVAL, "source": "stored", "value": null, "status": "ok",
                    "installed": "not_applicable", "blocking": false, "origin": null,
                    "effective_flags": "", "allowed": ["on-request", "never", "inherit"],
                    "detail": "",
                },
                {
                    "key": SANDBOX, "source": "stored", "value": null, "status": "ok",
                    "installed": "not_applicable", "blocking": false, "origin": null,
                    "effective_flags": "",
                    "allowed": ["read-only", "workspace-write", "danger-full-access", "inherit"],
                    "detail": "",
                },
                {
                    "key": TOGGLE, "source": "stored", "value": null, "status": "ok",
                    "installed": "not_applicable", "blocking": false, "origin": null,
                    "effective_flags": "", "allowed": [true, false], "detail": "",
                },
            ],
        })
    );
    assert!(fake.spawned.borrow().is_empty());

    let out = run(&[(APPROVAL, Some(json!("never")))], skip(), &mut fake);
    let approval = item(&out, APPROVAL);
    assert_eq!(approval["status"], "ok");
    assert_eq!(approval["installed"], "skipped");
    assert_eq!(approval["effective_flags"], "-a never");
    assert_eq!(out["effective_flags"], "-a never");
    assert_eq!(
        (&out["ok"], &out["complete"], &out["save_allowed"]),
        (&json!(true), &json!(true), &json!(true))
    );

    let out = run(&[(APPROVAL, Some(json!("untrusted")))], skip(), &mut fake);
    let approval = item(&out, APPROVAL);
    assert_eq!(
        (
            &approval["status"],
            &approval["blocking"],
            &approval["value"]
        ),
        (&json!("invalid"), &json!(true), &json!("untrusted"))
    );
    assert_eq!(approval["installed"], "not_applicable");
    assert!(
        approval["detail"]
            .as_str()
            .unwrap()
            .contains("pick another value first"),
        "{approval}"
    );
    assert_eq!(
        (&out["runnable"], &out["effective_flags"], &out["ok"]),
        (&json!(false), &Value::Null, &json!(false))
    );
    assert_eq!(out["save_allowed"], false);
    assert_eq!(
        blocker_codes(&out),
        [("invalid".to_string(), json!(APPROVAL))]
    );

    let out = run(&[(APPROVAL, Some(json!(true)))], skip(), &mut fake);
    assert_eq!(item(&out, APPROVAL)["status"], "invalid");
    assert_eq!(item(&out, APPROVAL)["value"], true);

    let out = run(&[(APPROVAL, None)], skip(), &mut fake);
    let approval = item(&out, APPROVAL);
    assert_eq!(
        (
            &approval["status"],
            &approval["blocking"],
            &approval["value"]
        ),
        (&json!("unreadable"), &json!(true), &Value::Null)
    );
    assert!(
        approval["detail"]
            .as_str()
            .unwrap()
            .contains("settings store unavailable")
    );
    assert_eq!(
        (
            &out["runnable"],
            &out["effective_flags"],
            &out["save_allowed"]
        ),
        (&json!(false), &Value::Null, &json!(false))
    );
    assert_eq!(
        blocker_codes(&out),
        [("unreadable".to_string(), json!(APPROVAL))]
    );
}

/// S2: 설치판 대조의 분류와 실행 인자.
#[test]
fn installed_codex_results_are_classified_from_rc_and_the_matching_line() {
    let mut fake = Fake::new(&[(&["--version"], Answer::Exit(0, "codex-cli 0.167.1\n", ""))]);
    let out = run(&[(APPROVAL, Some(json!("never")))], json!({}), &mut fake);
    assert_eq!(
        fake.args(),
        [vec!["--version"], vec!["-a", "never", "--help"]]
            .map(|a| a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    );
    assert_eq!(item(&out, APPROVAL)["installed"], "accepted");
    assert_eq!(
        out["codex"],
        json!({ "path": CODEX, "version": "codex-cli 0.167.1", "resolved_in": "plugin_process" })
    );
    assert_eq!(
        (&out["ok"], &out["complete"], &out["save_allowed"]),
        (&json!(true), &json!(true), &json!(true))
    );
    assert_eq!(out["installed_check"], "done");

    let stderr = "WARNING: proceeding, even though we could not update PATH: denied\n\
                  error: invalid value 'never' for '--ask-for-approval <APPROVAL_POLICY>'\n";
    let mut fake = Fake::new(&[(&["-a", "never", "--help"], Answer::Exit(2, "", stderr))]);
    let out = run(&[(APPROVAL, Some(json!("never")))], json!({}), &mut fake);
    let approval = item(&out, APPROVAL);
    assert_eq!(
        (&approval["installed"], &approval["blocking"]),
        (&json!("rejected_value"), &json!(true))
    );
    let detail = approval["detail"].as_str().unwrap();
    assert!(
        detail.contains("error: invalid value 'never' for '--ask-for-approval"),
        "{detail}"
    );
    assert!(!detail.contains("WARNING"), "{detail}");
    assert_eq!(
        (&out["ok"], &out["runnable"], &out["save_allowed"]),
        (&json!(false), &json!(false), &json!(false))
    );
    assert_eq!(
        blocker_codes(&out),
        [("rejected_by_installed".to_string(), json!(APPROVAL))]
    );

    let unknown = "error: unexpected argument '--dangerously-bypass-approvals-and-sandbox' found\n";
    let mut fake = Fake::new(&[(&[BYPASS, "--help"], Answer::Exit(2, "", unknown))]);
    let out = run(&[(TOGGLE, Some(json!(true)))], json!({}), &mut fake);
    assert_eq!(item(&out, TOGGLE)["installed"], "rejected_flag");

    // 같은 값이라도 다른 옵션의 진단이면 이 플래그의 거절로 보지 않는다.
    for (args, stored, stderr) in [
        (
            ["-a", "never", "--help"],
            (APPROVAL, "never"),
            "error: invalid value 'never' for '--profile <PROFILE>'\n",
        ),
        (
            ["-s", "read-only", "--help"],
            (SANDBOX, "read-only"),
            "error: invalid value 'read-only' for '--ask-for-approval <APPROVAL_POLICY>'\n",
        ),
        (
            ["-a", "never", "--help"],
            (APPROVAL, "never"),
            "error: invalid value 'never' for '--ask-for-approval-extra <X>'\n",
        ),
    ] {
        let mut fake = Fake::new(&[(&args[..], Answer::Exit(2, "", stderr))]);
        let out = run(&[(stored.0, Some(json!(stored.1)))], json!({}), &mut fake);
        assert_eq!(item(&out, stored.0)["installed"], "unchecked", "{out}");
        assert_eq!(
            blocker_codes(&out),
            [("installed_unchecked".to_string(), json!(stored.0))]
        );
    }

    for answer in [
        Answer::Exit(2, "", "error: something else\n"),
        Answer::Exit(1, "", "boom\n"),
        Answer::Timeout,
        Answer::NotStarted,
    ] {
        let mut fake = Fake::new(&[(&["-s", "read-only", "--help"], answer)]);
        let out = run(&[(SANDBOX, Some(json!("read-only")))], json!({}), &mut fake);
        assert_eq!(item(&out, SANDBOX)["installed"], "unchecked", "{out}");
        assert_eq!(
            (&out["complete"], &out["ok"], &out["save_allowed"]),
            (&json!(false), &json!(false), &json!(false))
        );
        assert_eq!(
            blocker_codes(&out),
            [("installed_unchecked".to_string(), json!(SANDBOX))]
        );
    }

    // 확인할 항목이 없어도 실행 파일과 판 번호는 확인한다.
    let mut fake = Fake::new(&[]);
    fake.found = false;
    let out = run(&[], json!({}), &mut fake);
    assert_eq!(out["codex"], Value::Null);
    assert_eq!(out["diagnostics"][0]["code"], "codex_not_found");
    assert_eq!(
        (&out["complete"], &out["save_allowed"]),
        (&json!(false), &json!(false))
    );
    assert_eq!(
        blocker_codes(&out),
        [("codex_not_found".to_string(), Value::Null)]
    );

    let mut fake = Fake::new(&[(&["--version"], Answer::Exit(1, "", "boom\n"))]);
    let out = run(&[], json!({}), &mut fake);
    assert_eq!(out["diagnostics"][0]["code"], "version_failed");
    assert_eq!(out["save_allowed"], false);

    // rc 0이어도 판 번호가 없으면 확인하지 못한 것이다.
    for stdout in [
        "",
        "\n  \n",
        "codex-cli\n",
        "wrapper: 0 errors\n",
        "codex-cli 167\n",
        "built 2026-12-02\n",
        "codex-cli .1.2\n",
        "wrapper: 1.2broken\n",
        "codex-cli 0.167.not-a-version\n",
    ] {
        let mut fake = Fake::new(&[(&["--version"], Answer::Exit(0, stdout, ""))]);
        let out = run(&[], json!({}), &mut fake);
        assert_eq!(
            out["diagnostics"][0]["code"], "version_failed",
            "{stdout:?}"
        );
        assert_eq!(out["codex"]["version"], Value::Null, "{stdout:?}");
        assert_eq!(
            (&out["complete"], &out["ok"], &out["save_allowed"]),
            (&json!(false), &json!(false), &json!(false))
        );
        assert_eq!(
            blocker_codes(&out),
            [("version_failed".to_string(), Value::Null)]
        );
    }

    let mut fake = Fake::new(&[]);
    run(&[], json!({}), &mut fake);
    assert_eq!(fake.args(), [vec!["--version".to_string()]]);

    // 호출 전체 기한에 닿으면 남은 대조를 건너뛰되 정리는 한다.
    let mut fake = Fake::new(&[]);
    fake.step = Duration::from_secs(56);
    let out = run(&[(APPROVAL, Some(json!("never")))], json!({}), &mut fake);
    assert_eq!(item(&out, APPROVAL)["installed"], "unchecked");
    assert_eq!(out["diagnostics"][0]["code"], "deadline_exceeded");
    assert_eq!(*fake.events.borrow(), ["spawn --version", "stop", "remove"]);
}

/// S3: 실행 환경 격리와 정리 순서. 설정 조회 외 호스트 호출은 없다(`run`이 확인한다).
#[test]
fn every_run_is_isolated_and_cleaned_before_the_folder_is_removed() {
    let mut fake = Fake::new(&[
        (
            &["-a", "never", "--help"],
            Answer::Exit(2, "", "error: x\n"),
        ),
        (&["-s", "read-only", "--help"], Answer::Timeout),
    ]);
    run(
        &[
            (APPROVAL, Some(json!("never"))),
            (SANDBOX, Some(json!("read-only"))),
        ],
        json!({}),
        &mut fake,
    );
    let root = fake.made.borrow().clone().unwrap();
    for command in fake.spawned.borrow().iter() {
        assert_eq!(command.cwd, root);
        let keys: Vec<&str> = command.envs.iter().map(|(k, _)| k.as_str()).collect();
        for key in [
            "CODEX_HOME",
            "HOME",
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
        ] {
            assert!(keys.contains(&key), "{key}: {keys:?}");
        }
        assert!(command.envs.iter().all(|(_, v)| v.starts_with(&root)));
    }
    assert!(!root.exists());
    assert_eq!(
        *fake.events.borrow(),
        [
            "spawn --version",
            "stop",
            "spawn -a never --help",
            "stop",
            "spawn -s read-only --help",
            "stop",
            "remove",
        ]
    );

    let mut fake = Fake::new(&[(&["-a", "never", "--help"], Answer::Isolation)]);
    let out = run(&[(APPROVAL, Some(json!("never")))], json!({}), &mut fake);
    assert_eq!(item(&out, APPROVAL)["installed"], "unchecked");
    assert_eq!(out["diagnostics"][0]["code"], "isolation_failed");
    assert_eq!(out["complete"], false);

    let mut fake = Fake::new(&[]);
    fake.fail_make = true;
    let out = run(&[(APPROVAL, Some(json!("never")))], json!({}), &mut fake);
    assert_eq!(out["diagnostics"][0]["code"], "isolation_failed");
    assert!(fake.spawned.borrow().is_empty());

    // 지우기 실패는 경로를 알리지만 확인하지 못한 것이 아니다.
    let mut fake = Fake::new(&[]);
    fake.fail_remove = true;
    let out = run(&[], json!({}), &mut fake);
    let root = fake.made.borrow().clone().unwrap();
    assert_eq!(out["diagnostics"][0]["code"], "cleanup_failed");
    assert!(
        out["diagnostics"][0]["detail"]
            .as_str()
            .unwrap()
            .contains(&root.display().to_string())
    );
    assert_eq!(
        (&out["complete"], &out["save_allowed"]),
        (&json!(true), &json!(true))
    );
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

/// S3: 직접 자식이 먼저 끝나도, 시간 초과로 끊어도 같은 그룹의 하위 프로세스까지 끝낸다.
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
}

/// 출력을 먼저 닫고 나중에 끝나는 래퍼도 그 종료 코드로 분류한다.
#[cfg(unix)]
#[test]
fn a_wrapper_that_closes_its_output_before_exiting_keeps_its_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    for (script, rc) in [
        ("exec >/dev/null 2>&1; sleep 0.5; exit 0", 0),
        ("exec >/dev/null 2>&1; sleep 0.5; exit 3", 3),
    ] {
        let mut child = super::real::spawn_shell(script, dir.path());
        assert!(child.wait(Duration::from_secs(5)), "{script}");
        assert_eq!(child.stop(), Some(rc), "{script}");
        let ran = Ran::Exited {
            rc: Some(rc),
            stdout: String::new(),
            stderr: String::new(),
        };
        let accepted = classify(&["-a".into(), "never".into(), "--help".into()], &ran);
        assert_eq!(accepted == InstalledResult::Accepted, rc == 0, "{script}");
    }
}

/// 직접 자식의 종료는 회수하지 않고 본다. 그룹 신호를 보낼 때까지 좀비가 그 PID와 그룹 ID를
/// 붙잡고, 회수는 정리가 하며 그때 실제 종료 코드를 얻는다.
#[cfg(unix)]
#[test]
fn the_direct_child_is_left_unreaped_until_the_group_is_stopped() {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
    // 끝났지만 아직 회수하지 않은 자식이면 true, 회수됐으면(ECHILD) false.
    let unreaped = |pid: Pid| {
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        matches!(waitid(WaitId::Pid(pid), options), Ok(Some(_)))
    };
    let dir = tempfile::tempdir().unwrap();
    let mut child = super::real::spawn_shell("exit 4", dir.path());
    let pid = child
        .pid()
        .and_then(|id| Pid::from_raw(i32::try_from(id).ok()?))
        .unwrap();
    assert!(child.wait(Duration::from_secs(5)));
    assert!(unreaped(pid), "wait reaped the direct child");
    assert_eq!(child.stop(), Some(4));
    assert!(!unreaped(pid), "stop left the direct child unreaped");
}

/// S4: 제안값은 저장값과 합친 뒤의 상태로 판정하고, 이번 변경이 만든 오류만 저장을 막는다.
#[test]
fn proposals_are_judged_on_the_state_after_saving() {
    let proposed = |v: Value| json!({ "proposed": v, "check_installed": false });
    let mut fake = Fake::new(&[]);
    let never = (APPROVAL, Some(json!("never")));

    let out = run(
        std::slice::from_ref(&never),
        proposed(json!({ APPROVAL: "untrusted" })),
        &mut fake,
    );
    let approval = item(&out, APPROVAL);
    assert_eq!(out["mode"], "proposed");
    assert_eq!(
        (
            &approval["source"],
            &approval["status"],
            &approval["origin"]
        ),
        (&json!("proposed"), &json!("invalid"), &json!("introduced"))
    );
    assert_eq!(approval["blocking"], true);
    assert_eq!(out["save_allowed"], false);
    // 본체 CLI 가 보내는 문자열 꼴도 같다.
    let text = json!({ "proposed": "{\"default_approval_policy\":\"untrusted\"}", "check_installed": false });
    assert_eq!(run(std::slice::from_ref(&never), text, &mut fake), out);

    let out = run(
        std::slice::from_ref(&never),
        proposed(json!({ TOGGLE: true })),
        &mut fake,
    );
    assert_eq!(
        (&item(&out, TOGGLE)["status"], &item(&out, TOGGLE)["origin"]),
        (&json!("conflict"), &json!("introduced"))
    );
    assert_eq!(out["save_allowed"], false);

    let out = run(
        &[],
        proposed(json!({ APPROVAL: "inherit", TOGGLE: true })),
        &mut fake,
    );
    assert!(
        out["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["status"] == "ok")
    );
    assert_eq!(out["effective_flags"], BYPASS);
    assert_eq!(out["save_allowed"], true);

    let broken = [
        (APPROVAL, Some(json!("untrusted"))),
        (SANDBOX, Some(json!("bogus"))),
    ];
    let out = run(&broken, proposed(json!({ APPROVAL: "inherit" })), &mut fake);
    assert_eq!(item(&out, APPROVAL)["status"], "ok");
    assert_eq!(
        (
            &item(&out, SANDBOX)["status"],
            &item(&out, SANDBOX)["origin"]
        ),
        (&json!("invalid"), &json!("pre_existing"))
    );
    assert_eq!(
        (&out["runnable"], &out["save_allowed"]),
        (&json!(false), &json!(true))
    );
    let out = run(&broken, proposed(json!({ APPROVAL: "yolo" })), &mut fake);
    assert_eq!(out["save_allowed"], false);

    let on = (TOGGLE, Some(json!(true)));
    let out = run(
        &[never.clone(), on.clone()],
        proposed(json!({ SANDBOX: "read-only" })),
        &mut fake,
    );
    assert_eq!(item(&out, SANDBOX)["origin"], "introduced");
    assert_eq!(out["save_allowed"], false);
    let out = run(
        &[never.clone(), on.clone()],
        proposed(json!({ APPROVAL: "inherit" })),
        &mut fake,
    );
    assert_eq!(out["save_allowed"], true);
    let out = run(
        &[
            never.clone(),
            (SANDBOX, Some(json!("read-only"))),
            on.clone(),
        ],
        proposed(json!({ APPROVAL: "inherit" })),
        &mut fake,
    );
    assert_eq!(
        (
            &item(&out, SANDBOX)["status"],
            &item(&out, SANDBOX)["origin"]
        ),
        (&json!("conflict"), &json!("pre_existing"))
    );
    assert_eq!(out["save_allowed"], true);

    // 영향 키를 읽지 못하면 판정 보류가 아니라 저장 불가다.
    let out = run(
        &[(APPROVAL, None)],
        proposed(json!({ TOGGLE: true })),
        &mut fake,
    );
    assert_eq!(out["save_allowed"], false);
    assert_eq!(
        blocker_codes(&out),
        [("unreadable".to_string(), json!(APPROVAL))]
    );
    let out = run(
        &[(APPROVAL, None)],
        proposed(json!({ SANDBOX: "read-only" })),
        &mut fake,
    );
    assert_eq!(item(&out, APPROVAL)["origin"], "pre_existing");
    assert_eq!(out["save_allowed"], true);

    let out = run(&[], proposed(json!({ "unknown_key": 1 })), &mut fake);
    assert_eq!(out["items"].as_array().unwrap().len(), 3);
    assert!(
        out["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["source"] == "stored")
    );

    for bad in [json!("x"), json!("[1]"), json!(3)] {
        let err = parse_request(&json!({ "proposed": bad }), &tr()).unwrap_err();
        assert!(err.message.starts_with("invalid params:"), "{bad}");
    }
    assert!(
        parse_request(&json!({ "skip_installed": false }), &tr())
            .unwrap()
            .check_installed
    );
    assert!(
        !parse_request(&json!({ "skip_installed": true }), &tr())
            .unwrap()
            .check_installed
    );
}

/// S4: 설치판 거절도 이번 변경이 만든 것이면 저장을 막고, 이미 있던 것이면 막지 않는다.
#[test]
fn an_installed_rejection_blocks_only_the_change_that_brings_it() {
    let never = "error: invalid value 'never' for '--ask-for-approval <APPROVAL_POLICY>'\n";
    let read_only = "error: invalid value 'read-only' for '--sandbox <SANDBOX_MODE>'\n";
    let mut fake = Fake::new(&[(&["-a", "never", "--help"], Answer::Exit(2, "", never))]);
    let out = run(&[], json!({ "proposed": { APPROVAL: "never" } }), &mut fake);
    assert_eq!(
        (
            &item(&out, APPROVAL)["installed"],
            &item(&out, APPROVAL)["origin"]
        ),
        (&json!("rejected_value"), &json!("introduced"))
    );
    assert_eq!(out["save_allowed"], false);

    let mut fake = Fake::new(&[(
        &["-s", "read-only", "--help"],
        Answer::Exit(2, "", read_only),
    )]);
    let out = run(
        &[
            (APPROVAL, Some(json!("untrusted"))),
            (SANDBOX, Some(json!("read-only"))),
        ],
        json!({ "proposed": { APPROVAL: "inherit" } }),
        &mut fake,
    );
    assert_eq!(
        (
            &item(&out, SANDBOX)["installed"],
            &item(&out, SANDBOX)["origin"]
        ),
        (&json!("rejected_value"), &json!("pre_existing"))
    );
    assert_eq!(out["save_allowed"], true);
}

/// S5: CLI 행은 JSON 출력이고 인자는 문자열 `proposed`와 bool `skip_installed`다.
#[test]
fn the_cli_row_prints_json_and_takes_proposed_and_skip_installed() {
    let manifest: toml::Value =
        toml::from_str(include_str!("../tasty-plugin.toml")).expect("manifest");
    let cli = &manifest["contributes"]["cli"][0];
    let row = cli["subcommands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"].as_str() == Some("settings-check"))
        .expect("settings-check row");
    assert_eq!(row["ipc_method"].as_str(), Some("codex.settings_check"));
    assert_eq!(row["args"].as_str(), Some("settings_check_args"));
    assert!(row.get("output").is_none());
    let flags = cli["arg_groups"]["settings_check_args"]["flags"]
        .as_array()
        .unwrap();
    let kinds: Vec<(&str, &str)> = flags
        .iter()
        .map(|f| (f["name"].as_str().unwrap(), f["type"].as_str().unwrap()))
        .collect();
    assert_eq!(kinds, [("proposed", "string"), ("skip_installed", "bool")]);
}

/// 설정 조회가 응답 없이 기한을 다 쓰면 남은 키를 읽지 않고 설치판도 실행하지 않는다.
#[test]
fn a_settings_read_that_uses_up_the_deadline_ends_the_check() {
    for params in [json!({}), skip()] {
        let mut fake = Fake::new(&[]);
        let mut host = SettingsHost::with(&[(APPROVAL, Some(json!("never")))]);
        host.clock = fake.clock.clone();
        host.delays.insert(APPROVAL, Duration::from_secs(3600));
        let out = run_with(&host, params.clone(), &mut fake);
        assert_eq!(host.methods.borrow().len(), 1, "{out}");
        assert!(fake.args().is_empty(), "{out}");
        assert!(fake.made.borrow().is_none(), "{out}");
        assert_eq!(out["complete"], false, "{params}: {out}");
        assert_eq!(out["ok"], false);
        assert_eq!(out["save_allowed"], false);
        let codes: Vec<&str> = out["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["code"].as_str().unwrap())
            .collect();
        assert_eq!(codes, ["deadline_exceeded"], "{out}");
        assert!(
            blocker_codes(&out).contains(&("deadline_exceeded".into(), Value::Null)),
            "{out}"
        );
    }
}

/// 조회가 기한 직전까지 걸리면 정리 몫을 남기려고 설치판을 찾지도 실행하지도 않는다.
#[test]
fn slow_settings_reads_leave_no_time_for_the_installed_check() {
    let mut fake = Fake::new(&[]);
    let mut host = SettingsHost::with(&[(APPROVAL, Some(json!("never")))]);
    host.clock = fake.clock.clone();
    for key in [APPROVAL, SANDBOX, TOGGLE] {
        host.delays
            .insert(key, Duration::from_secs(18) + Duration::from_millis(700));
    }
    let out = run_with(&host, json!({}), &mut fake);
    assert_eq!(host.methods.borrow().len(), 3, "{out}");
    assert!(fake.args().is_empty(), "{out}");
    assert!(fake.made.borrow().is_none(), "{out}");
    assert_eq!(item(&out, APPROVAL)["installed"], "unchecked", "{out}");
    assert_eq!(out["complete"], false);
    assert_eq!(out["save_allowed"], false);
    assert!(
        blocker_codes(&out).contains(&("deadline_exceeded".into(), Value::Null)),
        "{out}"
    );
}

/// 제안의 영향을 받는 키를 읽지 못하면 완전한 검사가 아니다. 무관한 키의 조회 실패는 예외다.
#[test]
fn an_unreadable_key_the_proposal_affects_leaves_the_check_incomplete() {
    // (읽지 못한 키, 제안, 영향 여부)
    let cases = [
        (APPROVAL, json!({ TOGGLE: true }), true),
        (TOGGLE, json!({ APPROVAL: "never" }), true),
        (APPROVAL, json!({ SANDBOX: "read-only" }), false),
    ];
    for (broken, proposed, affected) in cases {
        let mut fake = Fake::new(&[]);
        let out = run(
            &[(broken, None)],
            json!({ "proposed": proposed, "skip_installed": true }),
            &mut fake,
        );
        assert_eq!(out["complete"], !affected, "{broken} {proposed}: {out}");
        assert_eq!(
            blocker_codes(&out).contains(&("unreadable".into(), json!(broken))),
            affected,
            "{broken} {proposed}: {out}"
        );
    }
    let mut fake = Fake::new(&[]);
    let out = run(&[(APPROVAL, None)], skip(), &mut fake);
    assert_eq!(out["complete"], false, "{out}");
}

/// 설치판 거절을 막지 않기로 바꾸면 항목 차단과 두 모드의 저장 판단이 같이 바뀐다.
#[test]
fn the_rejection_switch_moves_item_blocking_and_saving_together() {
    let line = "error: invalid value 'never' for '--ask-for-approval <APPROVAL_POLICY>'";
    let stderr = "error: invalid value 'never' for '--ask-for-approval <APPROVAL_POLICY>'\n";
    let stored = [(APPROVAL, Some(json!("never")))];
    for params in [json!({}), json!({ "proposed": { APPROVAL: "never" } })] {
        for blocks in [true, false] {
            let mut fake = Fake::new(&[(&["-a", "never", "--help"], Answer::Exit(2, "", stderr))]);
            let host = SettingsHost::with(&stored);
            let request = parse_request(&params, &tr()).unwrap();
            let limits = limits(&fake);
            let out = check_with(&host, &request, &mut fake, limits, &tr(), blocks);
            let approval = item(&out, APPROVAL);
            assert_eq!(approval["installed"], "rejected_value", "{out}");
            assert_eq!(approval["blocking"], blocks, "{params}: {out}");
            assert_eq!(out["runnable"], !blocks, "{params}: {out}");
            assert_eq!(out["save_allowed"], !blocks, "{params}: {out}");
            assert_eq!(out["ok"], false, "{out}");
            let blockers = out["save_blockers"].as_array().unwrap();
            if blocks {
                assert_eq!(
                    blockers.as_slice(),
                    [json!({ "code": "rejected_by_installed", "key": APPROVAL, "detail": line })],
                    "{params}: {out}"
                );
                assert_ne!(approval["detail"], line, "{out}");
            } else {
                assert!(blockers.is_empty(), "{params}: {out}");
            }
        }
    }
}

/// 토글에 bool이 아닌 값이 있으면 선택지 복구 안내가 아니라 기대 타입을 알린다.
#[test]
fn a_toggle_of_the_wrong_type_names_the_expected_type() {
    let lang_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lang");
    for lang in ["en", "ko", "ja", "zh-Hans"] {
        let tr = Translator::load(&lang_dir, lang);
        let toggle = tr.t("codex.settings_check.invalid_toggle").to_string();
        assert_ne!(toggle, "codex.settings_check.invalid_toggle", "{lang}");
        let choice = tr.t_replace("codex.settings_check.invalid", "{key}", TOGGLE);
        for stored in [json!("true"), json!(1)] {
            let host = SettingsHost::with(&[(TOGGLE, Some(stored.clone()))]);
            let request = parse_request(&skip(), &tr).unwrap();
            let mut fake = Fake::new(&[]);
            let limits = limits(&fake);
            let out = check(&host, &request, &mut fake, limits, &tr);
            let item = item(&out, TOGGLE);
            assert_eq!(item["status"], "invalid", "{out}");
            let detail = item["detail"].as_str().unwrap();
            assert_ne!(detail, choice, "{lang}");
            assert!(detail.contains("bool"), "{lang}: {detail}");
            assert!(detail.contains(&stored.to_string()), "{lang}: {detail}");
            assert!(detail.contains(TOGGLE), "{lang}: {detail}");
        }
    }
}

/// 기동이 느리면 대기에는 기동 뒤 다시 잰 남은 시간만 주고, 남은 시간이 없으면 기다리지 않는다.
#[test]
fn a_slow_start_leaves_only_the_time_left_for_the_wait() {
    let mut fake = Fake::new(&[]);
    fake.spawn_cost = Duration::from_secs(50);
    let out = run(&[(APPROVAL, Some(json!("never")))], json!({}), &mut fake);
    // 기동 뒤 남은 시간은 60 - 50 - 정리 몫 5 = 5초라 실행 상한 10초보다 짧다.
    assert_eq!(
        fake.waits.borrow().first(),
        Some(&Duration::from_secs(5)),
        "{out}"
    );
    // 둘째 기동 뒤에는 남은 시간이 없어 기다리지 않고 정리한다.
    assert_eq!(fake.waits.borrow().len(), 1, "{out}");
    assert_eq!(fake.args().len(), 2, "{out}");
    let events = fake.events.borrow().clone();
    assert_eq!(
        events.iter().filter(|e| *e == "stop").count(),
        2,
        "{events:?}"
    );
    assert_eq!(
        events.last().map(String::as_str),
        Some("remove"),
        "{events:?}"
    );
    assert_eq!(item(&out, APPROVAL)["installed"], "unchecked", "{out}");
    assert_eq!(out["complete"], false);
    assert_eq!(out["save_allowed"], false);
    assert!(
        blocker_codes(&out).contains(&("deadline_exceeded".into(), Value::Null)),
        "{out}"
    );
}

/// 마지막 정리가 기한을 넘기면 얻은 결과를 쓰지 않고 실패로 돌려준다.
#[test]
fn cleanup_past_the_deadline_discards_the_results() {
    for stored in [vec![], vec![(APPROVAL, Some(json!("never")))]] {
        let mut fake = Fake::new(&[]);
        fake.remove_cost = Duration::from_secs(61);
        let out = run(&stored, json!({}), &mut fake);
        assert_eq!(
            fake.events.borrow().last().map(String::as_str),
            Some("remove")
        );
        assert_eq!(out["codex"]["version"], Value::Null, "{out}");
        assert_eq!(out["complete"], false, "{out}");
        assert_eq!(out["ok"], false);
        assert_eq!(out["save_allowed"], false);
        assert!(
            blocker_codes(&out).contains(&("deadline_exceeded".into(), Value::Null)),
            "{out}"
        );
        if !stored.is_empty() {
            assert_eq!(item(&out, APPROVAL)["installed"], "unchecked", "{out}");
        }
    }
    // 대조: 기한 안에 끝난 같은 검사는 결과를 쓴다.
    let mut fake = Fake::new(&[]);
    let out = run(&[(APPROVAL, Some(json!("never")))], json!({}), &mut fake);
    assert_eq!(item(&out, APPROVAL)["installed"], "accepted", "{out}");
    assert_eq!(out["complete"], true, "{out}");
}

/// 판 번호와 앞선 거절을 얻은 뒤 다음 기동이 기한을 넘기면, 단계가 이미 기한 진단을 만들었어도
/// 얻은 결과를 모두 버린다.
#[test]
fn a_start_past_the_deadline_discards_the_results_already_obtained() {
    let never = "error: invalid value 'never' for '--ask-for-approval <APPROVAL_POLICY>'\n";
    let stored = [
        (APPROVAL, Some(json!("never"))),
        (SANDBOX, Some(json!("read-only"))),
    ];
    let answers: &[(&[&'static str], Answer)] =
        &[(&["-a", "never", "--help"], Answer::Exit(2, "", never))];

    // 대조: 기한 안이면 판 번호와 거절이 응답에 남는다.
    let mut fake = Fake::new(answers);
    let out = run(&stored, json!({}), &mut fake);
    assert_eq!(out["codex"]["version"], "codex-cli 0.167.1", "{out}");
    assert_eq!(item(&out, APPROVAL)["installed"], "rejected_value", "{out}");
    assert_eq!(out["runnable"], false, "{out}");

    let mut fake = Fake::new(answers);
    fake.slow_spawn = Some((vec!["-s", "read-only", "--help"], Duration::from_secs(60)));
    let out = run(&stored, json!({}), &mut fake);
    assert_eq!(
        fake.args().len(),
        3,
        "the version and approval runs finish first: {out}"
    );
    assert_eq!(
        fake.events.borrow().last().map(String::as_str),
        Some("remove")
    );
    assert_eq!(out["codex"]["version"], Value::Null, "{out}");
    assert_eq!(item(&out, APPROVAL)["installed"], "unchecked", "{out}");
    assert_eq!(item(&out, SANDBOX)["installed"], "unchecked", "{out}");
    assert_eq!(out["runnable"], true, "{out}");
    assert_eq!(
        (&out["complete"], &out["ok"], &out["save_allowed"]),
        (&json!(false), &json!(false), &json!(false))
    );
    let codes = blocker_codes(&out);
    assert!(
        !codes.iter().any(|(c, _)| c == "rejected_by_installed"),
        "{out}"
    );
    let deadline = out["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["code"] == "deadline_exceeded")
        .count();
    assert_eq!(deadline, 1, "{out}");
}

/// 판 번호는 낱말 전체가 `숫자.숫자[.숫자…][-prerelease][+build]` 꼴이어야 한다. 숫자로
/// 시작하기만 하는 낱말이나 숫자만 든 다른 문장은 판 번호가 아니다.
#[test]
fn a_version_needs_a_dotted_number() {
    for (stdout, line) in [
        ("codex-cli 0.167.1\n", Some("codex-cli 0.167.1")),
        (
            "warning: x\ncodex-cli v0.168.0-alpha.2\n",
            Some("codex-cli v0.168.0-alpha.2"),
        ),
        ("1.2\n", Some("1.2")),
        ("codex-cli 1.2.3+build.5\n", Some("codex-cli 1.2.3+build.5")),
        (
            "codex-cli 1.2.3-rc.1+abc\n",
            Some("codex-cli 1.2.3-rc.1+abc"),
        ),
        ("wrapper: 1.2broken\n", None),
        ("codex-cli 0.167.not-a-version\n", None),
        ("codex-cli 1.2.\n", None),
        ("codex-cli 1.2-\n", None),
        ("codex-cli 1.2+\n", None),
        ("codex-cli 1.2-rc..1\n", None),
        ("wrapper: 0 errors\n", None),
        ("codex-cli 167\n", None),
        ("codex-cli 1.\n", None),
        ("codex-cli .1.2\n", None),
        ("built 2026-12-02\n", None),
    ] {
        assert_eq!(version_line(stdout).as_deref(), line, "{stdout:?}");
    }
}
