//! launch·spawn이 호스트에 보내는 호출 목록 전체와 돌려주는 응답 전체를 기록형 호스트로 본다.
//! 세대·세션 id·프롬프트 폴더는 고정값을 넣는다.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::{IpcMethodError, PluginError, i18n::Translator};

use crate::hook::Memory;
use crate::line::quote;
use crate::start::{Fresh, handle_launch, handle_spawn};

const GEN: &str = "0123456789abcdef";
const SID: &str = "6f1c2a8e-3b4d-4e5f-8a9b-0c1d2e3f4a5b";

/// 호스트 호출 실패의 종류. SDK 오류는 복제할 수 없어 호출마다 새로 만든다.
#[derive(Clone)]
pub(crate) enum Fail {
    /// 호스트가 거절했다(코드 포함).
    Refused(&'static str, Option<i32>),
    /// 응답 시간 초과.
    Timeout,
    /// 연결이 닫혔다.
    Closed,
    /// 호스트가 거절했다. SDK처럼 메서드 자리에 `call#<id>`가 든다.
    Rejected(u64, &'static str, i32),
    /// SDK가 줄을 쓰기 전에 돌려주는 잠금 실패.
    Poisoned,
}

impl Fail {
    fn error(&self, method: &str) -> PluginError {
        match self {
            Self::Refused(message, code) => PluginError::HostCall {
                method: method.to_owned(),
                message: (*message).to_owned(),
                code: *code,
            },
            Self::Timeout => PluginError::HostCallTimeout {
                method: method.to_owned(),
                timeout: std::time::Duration::from_secs(5),
            },
            Self::Closed => PluginError::HostClosed,
            Self::Poisoned => PluginError::LockPoisoned("host writer"),
            Self::Rejected(id, message, code) => PluginError::HostCall {
                method: format!("call#{id}"),
                message: (*message).to_owned(),
                code: Some(*code),
            },
        }
    }
}

/// 메서드마다 정한 응답을 돌려주고 받은 호출을 순서대로 기록하는 호스트. 정하지 않은 메서드는
/// `{}`로 답한다. 한 메서드에 응답을 여러 개 정하면 차례로 쓰고 마지막 것을 계속 쓴다.
///
/// `live_hooks`를 켜면 `hook.set`·`hook.unset`·`hook.list`를 실제 표처럼 처리한다(정한 응답이 있으면 그것이
/// 먼저다). `drop_on_send`는 `surface.send`에 답하기 직전에 그 이벤트의 훅이 발화해 목록에서 빠진 것을
/// 흉내 낸다. 모든 호출은 부모 로그 쓰기와 같은 순서 기록에도 남는다.
#[derive(Default)]
pub(crate) struct ScriptHost {
    calls: RefCell<Vec<(String, Value)>>,
    replies: RefCell<BTreeMap<String, VecDeque<Result<Value, Fail>>>>,
    hooks: RefCell<Option<Vec<Value>>>,
    next_hook_id: RefCell<u64>,
    drop_on_send: RefCell<Option<&'static str>>,
}

impl ScriptHost {
    pub(crate) fn reply(self, method: &str, value: Value) -> Self {
        self.push(method, Ok(value))
    }

    pub(crate) fn fail(self, method: &str, fail: Fail) -> Self {
        self.push(method, Err(fail))
    }

    fn push(self, method: &str, reply: Result<Value, Fail>) -> Self {
        self.replies
            .borrow_mut()
            .entry(method.to_owned())
            .or_default()
            .push_back(reply);
        self
    }

    pub(crate) fn calls(&self) -> Vec<(String, Value)> {
        self.calls.borrow().clone()
    }

    /// 훅 표를 켜고 처음 훅들을 넣는다. 새 훅 id는 100부터다.
    pub(crate) fn live_hooks(self, initial: Vec<Value>) -> Self {
        *self.hooks.borrow_mut() = Some(initial);
        *self.next_hook_id.borrow_mut() = 100;
        self
    }

    pub(crate) fn drop_on_send(self, event: &'static str) -> Self {
        *self.drop_on_send.borrow_mut() = Some(event);
        self
    }

    /// 지금 훅 표.
    pub(crate) fn hooks(&self) -> Vec<Value> {
        self.hooks.borrow().clone().unwrap_or_default()
    }

    /// `failing`이면 정한 실패를 돌려줄 호출이다. 그 호출은 훅 표를 바꾸지 않는다. 보내기 직전의 발화는 호출의
    /// 결과가 아니라 대상 쪽 사건이므로 그대로 흉내 낸다.
    fn live(&self, method: &str, params: &Value, failing: bool) -> Option<Value> {
        let mut hooks = self.hooks.borrow_mut();
        let hooks = hooks.as_mut()?;
        match method {
            "hook.set" | "hook.unset" if failing => None,
            "hook.set" => {
                let mut id = self.next_hook_id.borrow_mut();
                let mut hook = params.clone();
                hook["id"] = json!(*id);
                hooks.push(hook);
                *id += 1;
                Some(json!({ "id": *id - 1 }))
            }
            "hook.unset" => {
                hooks.retain(|h| h["id"] != params["hook_id"]);
                Some(json!({}))
            }
            "hook.list" => Some(Value::Array(
                hooks
                    .iter()
                    .filter(|h| h["surface_id"] == params["surface_id"])
                    .cloned()
                    .collect(),
            )),
            "surface.send" => {
                if let Some(event) = *self.drop_on_send.borrow() {
                    hooks.retain(|h| h["event"] != event);
                }
                None
            }
            _ => None,
        }
    }
}

impl HostCall for ScriptHost {
    fn call(&self, method: &str, params: Value) -> Result<Value, PluginError> {
        crate::notice::test_log::host_call(method, &params);
        self.calls
            .borrow_mut()
            .push((method.to_owned(), params.clone()));
        let scripted = {
            let mut replies = self.replies.borrow_mut();
            match replies.get_mut(method) {
                Some(queue) if queue.len() > 1 => queue.pop_front(),
                Some(queue) => queue.front().cloned(),
                None => None,
            }
        };
        let live = self.live(method, &params, matches!(scripted, Some(Err(_))));
        scripted
            .unwrap_or_else(|| Ok(live.unwrap_or_else(|| json!({}))))
            .map_err(|f| f.error(method))
    }
}

/// 고정 생성기. `generation`이 None이면 OS 난수 실패를 흉내 낸다. `cwd`가 None이면 작업 폴더를 읽지 못한다.
struct Fixed {
    generation: Option<&'static str>,
    dir: PathBuf,
    cwd: Option<PathBuf>,
}

impl Fixed {
    /// 절대 폴더. 작업 폴더를 읽으면 실패하므로 절대 폴더를 그대로 쓰는지도 함께 본다.
    fn in_dir(dir: &Path) -> Self {
        Self {
            generation: Some(GEN),
            dir: dir.to_owned(),
            cwd: None,
        }
    }
}

impl Fresh for Fixed {
    fn generation(&self) -> std::io::Result<String> {
        self.generation
            .map(str::to_owned)
            .ok_or_else(|| std::io::Error::other("no entropy"))
    }

    fn session_id(&self) -> String {
        SID.to_owned()
    }

    fn prompt_dir(&self) -> PathBuf {
        self.dir.clone()
    }

    fn current_dir(&self) -> std::io::Result<PathBuf> {
        self.cwd
            .clone()
            .ok_or_else(|| std::io::Error::other("no working folder"))
    }
}

/// 실제 영어 번역. 경고·오류 문구 전체를 비교한다.
fn en() -> Translator {
    Translator::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("lang"), "en")
}

fn call(method: &str, params: Value) -> (String, Value) {
    (method.to_owned(), params)
}

/// 고정 폴더 안에서 이 시험 프로세스가 고정 세대로 쓰는 프롬프트 파일 경로. 제품 함수와 따로 만든다.
fn prompt_path(dir: &Path, surface: u32) -> String {
    dir.join(format!(
        "tasty-pi-prompt-{}-{surface}-{GEN}.txt",
        std::process::id()
    ))
    .to_str()
    .expect("utf-8 temp dir")
    .to_owned()
}

fn launch_line(prompt: Option<&str>) -> String {
    match prompt {
        None => format!("( set +a; exec env TASTY_PI_GEN={GEN} pi --session-id {SID} )\r"),
        Some(path) => format!(
            "( set +a; unset __tasty_pi_prompt; __tasty_pi_prompt=\"$(cat -- {file} && printf .)\" && \
             {{ rm -f -- {file} || :; \
             exec env TASTY_PI_GEN={GEN} pi --session-id {SID} -- \"${{__tasty_pi_prompt%.}}\"; }} )\r",
            file = quote(path)
        ),
    }
}

/// spawn 줄. `token`이 None이면 발급 실패 형태다.
fn spawn_line(token: Option<&str>, prompt: Option<&str>) -> String {
    let token = match token {
        Some(k) => format!("TASTY_SESSION_TOKEN={k}"),
        None => "-u TASTY_SESSION_TOKEN".to_owned(),
    };
    let env = format!(
        "exec env {token} TASTY_SURFACE_ID=9 TASTY_AGENT_ID=pi_s9 TASTY_PI_GEN={GEN} \
         pi --session-id {SID}"
    );
    match prompt {
        None => format!("( set +a; {env} )\r"),
        Some(path) => format!(
            "( set +a; unset __tasty_pi_prompt; __tasty_pi_prompt=\"$(cat -- {file} && printf .)\" && \
             {{ rm -f -- {file} || :; {env} -- \"${{__tasty_pi_prompt%.}}\"; }} )\r",
            file = quote(path)
        ),
    }
}

fn permissions() -> Value {
    json!([
        "surface.read",
        "surface.write",
        "terminal.write",
        "terminal.read",
        "notification",
        "telemetry",
        "agent",
        "ipc.invoke:pi",
        "ipc.invoke:claude",
        "ipc.invoke:codex",
    ])
}

fn workspace_host() -> ScriptHost {
    ScriptHost::default().reply("workspace.create", json!({ "id": 3, "surface_id": 5 }))
}

fn launch(host: &ScriptHost, params: Value, fresh: &Fixed) -> Result<Value, IpcMethodError> {
    handle_launch(host, &params, &en(), fresh, &Memory::default())
}

fn spawn(host: &ScriptHost, params: Value, fresh: &Fixed) -> Result<Value, IpcMethodError> {
    handle_spawn(host, &params, &en(), fresh, &Memory::default())
}

// ---- launch ----

#[test]
fn launch_without_a_task_creates_marks_and_sends_in_this_order() {
    for params in [json!({}), json!({ "task": "" }), json!({ "task": null })] {
        let dir = tempfile::tempdir().unwrap();
        let host = workspace_host();
        let got = launch(&host, params.clone(), &Fixed::in_dir(dir.path())).expect("launch");
        assert_eq!(
            got,
            json!({ "workspace_id": 3, "workspace_name": "pi", "surface_id": 5, "session_id": SID }),
            "{params}"
        );
        assert_eq!(
            host.calls(),
            vec![
                call(
                    "workspace.create",
                    json!({ "type": "terminal", "name": "pi" })
                ),
                call(
                    "surface.meta.set",
                    json!({ "surface_id": 5, "key": "pi-gen", "value": GEN })
                ),
                call(
                    "surface.send",
                    json!({ "surface_id": 5, "text": launch_line(None) })
                ),
            ],
            "{params}"
        );
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            0,
            "an empty task writes no prompt file"
        );
    }
}

#[test]
fn launch_with_a_task_writes_the_prompt_file_before_marking_the_surface() {
    let dir = tempfile::tempdir().unwrap();
    let host = workspace_host();
    let got = launch(
        &host,
        json!({ "workspace": "w", "directory": "/d", "task": "do it\n" }),
        &Fixed::in_dir(dir.path()),
    )
    .expect("launch");
    assert_eq!(
        got,
        json!({ "workspace_id": 3, "workspace_name": "w", "surface_id": 5, "session_id": SID })
    );
    let path = prompt_path(dir.path(), 5);
    assert_eq!(
        host.calls(),
        vec![
            call(
                "workspace.create",
                json!({ "type": "terminal", "name": "w", "cwd": "/d" })
            ),
            call(
                "surface.meta.set",
                json!({ "surface_id": 5, "key": "pi-gen", "value": GEN })
            ),
            call(
                "surface.meta.set",
                json!({ "surface_id": 5, "key": "pi-launch-prompt", "value": GEN })
            ),
            call(
                "surface.send",
                json!({ "surface_id": 5, "text": launch_line(Some(&path)) })
            ),
        ]
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"do it\n");
}

#[test]
fn launch_without_a_surface_only_creates_the_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let host = ScriptHost::default().reply("workspace.create", json!({ "id": 3 }));
    let got = launch(&host, json!({ "task": "t" }), &Fixed::in_dir(dir.path())).expect("launch");
    assert_eq!(
        got,
        json!({ "workspace_id": 3, "workspace_name": "pi", "surface_id": null, "session_id": null })
    );
    assert_eq!(
        host.calls(),
        vec![call(
            "workspace.create",
            json!({ "type": "terminal", "name": "pi" })
        )]
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn a_failed_workspace_create_stops_launch() {
    let dir = tempfile::tempdir().unwrap();
    let host = ScriptHost::default().fail("workspace.create", Fail::Refused("boom", Some(-32004)));
    let err = launch(&host, json!({}), &Fixed::in_dir(dir.path())).expect_err("refused");
    assert_eq!(
        (err.code, err.message.as_str()),
        (-32004, "host call 'workspace.create' failed: boom")
    );
    let create = vec![call(
        "workspace.create",
        json!({ "type": "terminal", "name": "pi" }),
    )];
    assert_eq!(host.calls(), create);

    let host = ScriptHost::default().reply("workspace.create", json!({ "surface_id": 5 }));
    let err = launch(&host, json!({}), &Fixed::in_dir(dir.path())).expect_err("no id");
    assert_eq!(
        (err.code, err.message.as_str()),
        (
            -32000,
            "workspace.create response has no 'id': {\"surface_id\":5}"
        )
    );
    assert_eq!(host.calls(), create);
}

#[test]
fn a_failed_prompt_write_or_mark_sends_nothing_from_launch() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("missing");
    let host = workspace_host();
    let err =
        launch(&host, json!({ "task": "t" }), &Fixed::in_dir(&missing)).expect_err("write fails");
    let path = prompt_path(&missing, 5);
    assert_eq!(
        (err.code, err.message),
        (
            -32000,
            format!(
                "Could not write the prompt file {path}: {}",
                open_error(&path)
            )
        )
    );
    assert_eq!(
        host.calls(),
        vec![call(
            "workspace.create",
            json!({ "type": "terminal", "name": "pi" })
        )]
    );

    let host = workspace_host().fail("surface.meta.set", Fail::Refused("no meta", None));
    let err = launch(&host, json!({}), &Fixed::in_dir(root.path())).expect_err("meta fails");
    assert_eq!(
        (err.code, err.message.as_str()),
        (-32000, "host call 'surface.meta.set' failed: no meta")
    );
    assert_eq!(
        host.calls(),
        vec![
            call(
                "workspace.create",
                json!({ "type": "terminal", "name": "pi" })
            ),
            call(
                "surface.meta.set",
                json!({ "surface_id": 5, "key": "pi-gen", "value": GEN })
            ),
        ]
    );

    // 세대 다음의 시작 표지 쓰기가 거절되면 줄을 보내지 않는다. 표지 없이 줄이 가면 첫 작업 전에 idle이 보인다.
    let host = workspace_host()
        .reply("surface.meta.set", json!({}))
        .fail("surface.meta.set", Fail::Rejected(3, "no meta", -32603));
    let err = launch(&host, json!({ "task": "t" }), &Fixed::in_dir(root.path()))
        .expect_err("marker fails");
    assert_eq!(
        (err.code, err.message.as_str()),
        (-32603, "host call 'call#3' failed: no meta")
    );
    assert_eq!(
        host.calls(),
        vec![
            call(
                "workspace.create",
                json!({ "type": "terminal", "name": "pi" })
            ),
            call(
                "surface.meta.set",
                json!({ "surface_id": 5, "key": "pi-gen", "value": GEN })
            ),
            call(
                "surface.meta.set",
                json!({ "surface_id": 5, "key": "pi-launch-prompt", "value": GEN })
            ),
        ]
    );
}

/// 그 경로에 파일을 만들 때 OS가 내는 오류 문구.
fn open_error(path: &str) -> String {
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .expect_err("cannot create")
        .to_string()
}

#[test]
fn a_failed_send_is_an_error_from_launch_and_an_unknown_outcome_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let host = workspace_host().fail("surface.send", Fail::Refused("not sent", Some(-32602)));
    let err = launch(&host, json!({}), &Fixed::in_dir(dir.path())).expect_err("refused");
    assert_eq!(
        (err.code, err.message.as_str()),
        (-32602, "host call 'surface.send' failed: not sent")
    );
    assert_eq!(host.calls(), calls_without_a_prompt("launch", &host));

    for (fail, cause) in [
        (Fail::Timeout, "host call 'surface.send' timed out after 5s"),
        (Fail::Closed, "host closed connection"),
    ] {
        let host = workspace_host().fail("surface.send", fail);
        let err = launch(&host, json!({}), &Fixed::in_dir(dir.path())).expect_err("unknown");
        assert_eq!(
            (err.code, err.message),
            (
                -32000,
                format!(
                    "It is not known whether the start line reached surface 5: {cause}. \
                     pi may already be running there. Check that surface before trying again."
                )
            )
        );
        assert_eq!(
            host.calls(),
            calls_without_a_prompt("launch", &host),
            "no retry"
        );
    }
}

// ---- 생성 전 검증 ----

/// 두 진입점의 프롬프트 인자: (처리기, 기본 인자, 프롬프트 키).
fn entries() -> [(&'static str, Value, &'static str); 2] {
    [
        ("launch", json!({}), "task"),
        ("spawn", json!({ "surface": 1, "workspace": "w" }), "prompt"),
    ]
}

fn run_entry(
    entry: &str,
    host: &ScriptHost,
    params: Value,
    fresh: &Fixed,
) -> Result<Value, IpcMethodError> {
    match entry {
        "launch" => launch(host, params, fresh),
        _ => spawn(host, params, fresh),
    }
}

fn spawn_host() -> ScriptHost {
    ScriptHost::default().reply(
        "terminal.spawn",
        json!({ "child_surface_id": 9, "child_index": 2, "pane_id": 4, "workspace_id": 3 }),
    )
}

fn entry_host(entry: &str) -> ScriptHost {
    match entry {
        "launch" => workspace_host(),
        _ => spawn_host(),
    }
}

#[test]
fn a_prompt_pi_cannot_take_as_is_is_refused_before_any_host_call() {
    let dir = tempfile::tempdir().unwrap();
    for (entry, base, key) in entries() {
        for (value, reason) in [
            (json!("a\u{0}b"), "contains a NUL character"),
            (json!("@notes.md"), "starts with '@'"),
            (json!("--offline"), "is exactly '--offline'"),
            (json!(7), "Use a string"),
        ] {
            let mut params = base.clone();
            params[key] = value.clone();
            let host = entry_host(entry);
            let err =
                run_entry(entry, &host, params, &Fixed::in_dir(dir.path())).expect_err("refused");
            assert_eq!(err.code, -32602, "{entry} {value}: {}", err.message);
            assert!(
                err.message.contains(reason),
                "{entry} {value}: {}",
                err.message
            );
            assert!(host.calls().is_empty(), "{entry} {value}");
        }
        // 끝 줄바꿈이 붙은 값은 다른 문자열이므로 그대로 간다.
        let mut params = base.clone();
        params[key] = json!("--offline\n");
        let host = entry_host(entry);
        run_entry(entry, &host, params, &Fixed::in_dir(dir.path())).expect("allowed");
        let path = prompt_path(dir.path(), if entry == "launch" { 5 } else { 9 });
        assert_eq!(std::fs::read(&path).unwrap(), b"--offline\n", "{entry}");
    }
}

#[test]
fn a_failed_generation_stops_both_entries_before_any_host_call() {
    let dir = tempfile::tempdir().unwrap();
    for (entry, base, _) in entries() {
        let host = entry_host(entry);
        let fresh = Fixed {
            generation: None,
            dir: dir.path().to_owned(),
            cwd: None,
        };
        let err = run_entry(entry, &host, base, &fresh).expect_err("no generation");
        assert_eq!(
            (err.code, err.message.as_str()),
            (
                -32000,
                "Could not create a random generation value: no entropy"
            ),
            "{entry}"
        );
        assert!(host.calls().is_empty(), "{entry}");
    }
}

/// 폴더 경로가 UTF-8이 아니면 프롬프트가 있는 요청만 생성 전에 거절한다.
#[cfg(unix)]
#[test]
fn a_temp_dir_that_is_not_utf8_refuses_only_requests_with_a_prompt() {
    use std::os::unix::ffi::OsStrExt;
    let dir = PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/tasty-pi-\xff"));
    for (entry, base, key) in entries() {
        let mut params = base.clone();
        params[key] = json!("hello");
        let host = entry_host(entry);
        let err = run_entry(entry, &host, params, &Fixed::in_dir(&dir)).expect_err("refused");
        assert_eq!(err.code, -32000, "{entry}");
        assert!(
            err.message
                .starts_with("The temporary folder path is not valid UTF-8"),
            "{entry}: {}",
            err.message
        );
        assert!(host.calls().is_empty(), "{entry}");

        let host = entry_host(entry);
        run_entry(entry, &host, base, &Fixed::in_dir(&dir)).expect("no prompt, no path");
        assert!(!host.calls().is_empty(), "{entry}");
    }
}

/// 프롬프트가 있는 요청에서 그 요청이 보낼 줄을 꺼낸다.
fn sent_text(host: &ScriptHost) -> String {
    host.calls()
        .iter()
        .find(|c| c.0 == "surface.send")
        .and_then(|c| c.1["text"].as_str().map(str::to_owned))
        .expect("a surface.send call")
}

/// 진입점별 새 surface 번호.
fn surface_of(entry: &str) -> u32 {
    if entry == "launch" { 5 } else { 9 }
}

/// 프롬프트가 없을 때 두 진입점의 호출 목록 전체.
fn calls_without_a_prompt(entry: &str, host: &ScriptHost) -> Vec<(String, Value)> {
    match entry {
        "launch" => vec![
            call(
                "workspace.create",
                json!({ "type": "terminal", "name": "pi" }),
            ),
            call(
                "surface.meta.set",
                json!({ "surface_id": 5, "key": "pi-gen", "value": GEN }),
            ),
            call(
                "surface.send",
                json!({ "surface_id": 5, "text": launch_line(None) }),
            ),
        ],
        _ => spawn_calls(
            None,
            None,
            json!({ "parent": 1, "workspace": "w" }),
            arm_of(&host.calls()),
        ),
    }
}

fn full_entry_host(entry: &str) -> ScriptHost {
    entry_host(entry).reply("terminal.children", json!({ "children": [] }))
}

/// 터미널이 셸보다 먼저 바꾸는 제어 문자가 폴더 경로에 있으면 프롬프트가 있는 요청을 생성 전에 거절한다.
/// 호스트 호출이 없으므로 세션 발급도 줄 보내기도 없다. 프롬프트가 없으면 경로를 쓰지 않으므로 그대로 간다.
#[test]
fn a_temp_dir_with_a_terminal_control_character_is_refused_before_any_host_call() {
    let root = tempfile::tempdir().unwrap();
    for name in [
        "tab\tpart",
        "carriage\rreturn",
        "escape\u{1b}x",
        "delete\u{7f}x",
        "next\u{85}line",
    ] {
        let dir = root.path().join(name);
        for (entry, base, key) in entries() {
            let mut params = base.clone();
            params[key] = json!("hello");
            let host = entry_host(entry);
            let err = run_entry(entry, &host, params, &Fixed::in_dir(&dir)).expect_err("refused");
            assert_eq!(
                (err.code, err.message),
                (
                    -32000,
                    format!(
                        "The temporary folder path contains a control character such as a tab or \
                         carriage return. A terminal changes these before the shell reads them, so \
                         the prompt file cannot be passed to the shell: {}",
                        dir.to_str().unwrap().escape_debug()
                    )
                ),
                "{entry} {name:?}"
            );
            assert_eq!(host.calls(), vec![], "{entry} {name:?}");

            let host = full_entry_host(entry);
            run_entry(entry, &host, base.clone(), &Fixed::in_dir(&dir)).expect("no prompt");
            assert_eq!(
                host.calls(),
                calls_without_a_prompt(entry, &host),
                "{entry} {name:?}"
            );
        }
        assert!(!dir.exists(), "{name:?}: nothing was written");
    }
}

/// 줄 바꿈은 인용 안에서 그대로 가므로 거절하지 않는다.
#[cfg(unix)]
#[test]
fn a_temp_dir_with_a_line_feed_is_still_used() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("line\nfeed");
    std::fs::create_dir(&dir).unwrap();
    for (entry, base, key) in entries() {
        let mut params = base.clone();
        params[key] = json!("hello");
        let host = full_entry_host(entry);
        run_entry(entry, &host, params, &Fixed::in_dir(&dir)).expect("allowed");
        let path = prompt_path(&dir, surface_of(entry));
        assert_eq!(std::fs::read(&path).unwrap(), b"hello", "{entry}");
        assert!(sent_text(&host).contains(&quote(&path)), "{entry}");
    }
}

/// 상대 임시 폴더는 이 프로세스의 작업 폴더 기준 절대 경로로 한 번 정한다. 파일을 쓴 경로와 줄의 경로가 같고,
/// 작업 폴더가 다른 셸에서도 같은 파일을 읽는다.
#[test]
fn a_relative_temp_dir_becomes_one_absolute_path_for_the_file_and_the_line() {
    let base = tempfile::tempdir().unwrap();
    std::fs::create_dir(base.path().join("rel-tmp")).unwrap();
    let fresh = Fixed {
        generation: Some(GEN),
        dir: PathBuf::from("rel-tmp"),
        cwd: Some(base.path().to_owned()),
    };
    for (entry, base_params, key) in entries() {
        let mut params = base_params.clone();
        params[key] = json!("hello\n");
        let host = full_entry_host(entry);
        run_entry(entry, &host, params, &fresh).expect("started");
        let path = prompt_path(&base.path().join("rel-tmp"), surface_of(entry));
        assert!(Path::new(&path).is_absolute(), "{entry}: {path}");
        let want = match entry {
            "launch" => launch_line(Some(&path)),
            _ => spawn_line(None, Some(&path)),
        };
        let text = sent_text(&host);
        assert_eq!(text, want, "{entry}");
        assert_eq!(std::fs::read(&path).unwrap(), b"hello\n", "{entry}");

        #[cfg(unix)]
        {
            use crate::line::tests::shell::{args, run, shells};
            let elsewhere = tempfile::tempdir().unwrap();
            let cd = format!("cd {}", quote(elsewhere.path().to_str().unwrap()));
            for shell in shells() {
                // 줄은 읽은 파일을 지우므로 실행마다 다시 둔다.
                std::fs::write(&path, b"hello\n").unwrap();
                let got = run(shell, &cd, &text).stand_in(shell);
                assert_eq!(got.args, args(&[b"--", b"hello\n"]), "{entry} {shell}");
                assert!(!Path::new(&path).exists(), "{entry} {shell}");
            }
        }
    }

    // 작업 폴더를 읽지 못하면 생성 전에 멈춘다.
    let fresh = Fixed {
        generation: Some(GEN),
        dir: PathBuf::from("rel-tmp"),
        cwd: None,
    };
    for (entry, base_params, key) in entries() {
        let mut params = base_params.clone();
        params[key] = json!("hello");
        let host = entry_host(entry);
        let err = run_entry(entry, &host, params, &fresh).expect_err("no working folder");
        assert_eq!(
            (err.code, err.message.as_str()),
            (
                -32000,
                "Could not make the temporary folder rel-tmp an absolute path: no working folder"
            ),
            "{entry}"
        );
        assert_eq!(host.calls(), vec![], "{entry}");
    }
}

// ---- spawn ----

/// spawn이 이번 무장에 쓴 `--arm` 값. 첫 `hook.set` 명령에서 읽는다.
pub(crate) fn arm_of(calls: &[(String, Value)]) -> u64 {
    let command = calls
        .iter()
        .find(|c| c.0 == "hook.set")
        .and_then(|c| c.1["command"].as_str())
        .expect("a hook.set call");
    command
        .rsplit_once(" --arm ")
        .and_then(|(_, n)| n.parse().ok())
        .expect("--arm value")
}

/// 부모 1, 자식 9의 spawn 완료 훅 하나(문턱 1).
pub(crate) fn spawn_hook(event: &str, tail_event: &str, arm: u64) -> Value {
    spawn_hook_from(event, tail_event, 1, arm)
}

fn spawn_hook_from(event: &str, tail_event: &str, done_from: u64, arm: u64) -> Value {
    json!({
        "surface_id": 9,
        "event": event,
        "command": format!(
            "tasty pi notify-done --caller-surface 1 --target-surface 9 --command spawn \
             --event {tail_event} --done-from {done_from} --arm {arm}"
        ),
        "once": true,
    })
}

/// 새 자식 spawn의 호출 목록 전체(프롬프트가 없으면 11회, 있으면 시작 표지를 더해 12회). 무장은 줄을 보내기 전이다. 새 surface의 순번은 없으므로 문턱은 1이다.
fn spawn_calls(
    token: Option<&str>,
    prompt: Option<&str>,
    spawn_params: Value,
    arm: u64,
) -> Vec<(String, Value)> {
    spawn_calls_from(token, prompt, spawn_params, arm, 1)
}

/// 문턱 `done_from`으로 무장한 spawn의 호출 목록 전체.
fn spawn_calls_from(
    token: Option<&str>,
    prompt: Option<&str>,
    spawn_params: Value,
    arm: u64,
    done_from: u64,
) -> Vec<(String, Value)> {
    vec![
        call("terminal.spawn", spawn_params),
        call(
            "surface.meta.set",
            json!({ "surface_id": 9, "key": "pi-gen", "value": GEN }),
        ),
    ]
    .into_iter()
    .chain(prompt.map(|_| {
        call(
            "surface.meta.set",
            json!({ "surface_id": 9, "key": "pi-launch-prompt", "value": GEN }),
        )
    }))
    .chain([
        call(
            "session.issue",
            json!({ "agent_id": "pi_s9", "permissions": permissions() }),
        ),
        call(
            "surface.meta.get",
            json!({ "surface_id": 9, "key": "pi-activity-seq" }),
        ),
        call("hook.list", json!({ "surface_id": 9 })),
        call(
            "hook.set",
            spawn_hook_from("pi-idle", "idle", done_from, arm),
        ),
        call(
            "hook.set",
            spawn_hook_from("needs-input", "input", done_from, arm),
        ),
        call(
            "hook.set",
            spawn_hook_from("process-exit", "exit", done_from, arm),
        ),
        call(
            "surface.send",
            json!({ "surface_id": 9, "text": spawn_line(token, prompt) }),
        ),
        call("terminal.children", json!({ "surface": 1 })),
        call(
            "settings.get_plugin_setting",
            json!({ "storage_key": "spawn_child_warn_threshold" }),
        ),
    ])
    .collect()
}

#[test]
fn spawn_creates_marks_issues_sends_and_counts_in_this_order() {
    let dir = tempfile::tempdir().unwrap();
    let reply = json!({
        "child_surface_id": 9,
        "child_index": 2,
        "pane_id": 4,
        "workspace_id": 3,
        "extra": { "nested": [1, 2] },
    });
    let host = ScriptHost::default()
        .reply("terminal.spawn", reply.clone())
        .reply("session.issue", json!({ "token": "tok-1" }))
        .reply("terminal.children", json!({ "children": [] }))
        .reply("settings.get_plugin_setting", json!({ "value": null }));
    let got = spawn(
        &host,
        json!({
            "surface": 1,
            "workspace": "w",
            "pane": 2,
            "cwd": "/c",
            "role": "r",
            "nickname": "n",
            "prompt": "hi\n",
        }),
        &Fixed::in_dir(dir.path()),
    )
    .expect("spawn");
    let mut want = reply;
    want["session_id"] = json!(SID);
    assert_eq!(got, want);
    let path = prompt_path(dir.path(), 9);
    assert_eq!(
        host.calls(),
        spawn_calls(
            Some("tok-1"),
            Some(&path),
            json!({ "parent": 1, "workspace": "w", "pane": 2, "cwd": "/c", "role": "r", "nickname": "n" }),
            arm_of(&host.calls()),
        )
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"hi\n");
}

/// spawn은 무장 직전에 읽은 활동 순번 + 1을 문턱으로 쓴다. 순번 7이면 세 훅 모두 8이다.
#[test]
fn spawn_arms_from_the_activity_seq_it_reads_plus_one() {
    let dir = tempfile::tempdir().unwrap();
    for (seq, done_from) in [(json!({ "value": "7" }), 8), (json!({ "value": null }), 1)] {
        let host = spawn_host()
            .reply("surface.meta.get", seq.clone())
            .reply("terminal.children", json!({ "children": [] }));
        spawn(
            &host,
            json!({ "surface": 1, "workspace": "w" }),
            &Fixed::in_dir(dir.path()),
        )
        .expect("spawn");
        assert_eq!(
            host.calls(),
            spawn_calls_from(
                None,
                None,
                json!({ "parent": 1, "workspace": "w" }),
                arm_of(&host.calls()),
                done_from
            ),
            "{seq}"
        );
    }
}

#[test]
fn spawn_without_a_token_clears_the_inherited_one_and_still_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    for issue in [
        Err(Fail::Refused("denied", Some(-32001))),
        Ok(json!({})),
        Ok(json!({ "token": 5 })),
    ] {
        let host = spawn_host().reply("terminal.children", json!({ "children": [] }));
        let host = match issue.clone() {
            Ok(v) => host.reply("session.issue", v),
            Err(f) => host.fail("session.issue", f),
        };
        let got = spawn(
            &host,
            json!({ "surface_id": 1, "workspace": "w" }),
            &Fixed::in_dir(dir.path()),
        )
        .expect("spawn");
        assert_eq!(
            got,
            json!({
                "child_surface_id": 9,
                "child_index": 2,
                "pane_id": 4,
                "workspace_id": 3,
                "session_id": SID,
            })
        );
        assert_eq!(
            host.calls(),
            spawn_calls(
                None,
                None,
                json!({ "parent": 1, "workspace": "w" }),
                arm_of(&host.calls())
            )
        );
    }
}

#[test]
fn spawn_input_that_cannot_name_a_parent_and_workspace_is_refused_before_any_host_call() {
    let dir = tempfile::tempdir().unwrap();
    for params in [
        json!({}),
        json!({ "workspace": "w" }),
        json!({ "surface": null, "workspace": "w" }),
        json!({ "surface": 1 }),
        json!({ "surface": 1, "workspace": null }),
        json!({ "surface": 1, "workspace": 5 }),
        json!({ "surface": 1, "surface_id": 2, "workspace": "w" }),
        json!({ "surface": 4_294_967_296_u64, "workspace": "w" }),
        json!({ "surface": -1, "workspace": "w" }),
        json!({ "surface": "1", "workspace": "w" }),
        json!({ "surface": 1, "parent_external": "run:r", "workspace": "w" }),
        json!({ "surface_id": 1, "parent_external": "task:t", "workspace": "w" }),
        json!({ "parent_external": "run:", "workspace": "w" }),
        json!({ "parent_external": "attach:o3", "workspace": "w" }),
        json!({ "parent_external": 7, "workspace": "w" }),
    ] {
        let host = spawn_host();
        let err = spawn(&host, params.clone(), &Fixed::in_dir(dir.path())).expect_err("refused");
        assert_eq!(err.code, -32602, "{params}: {}", err.message);
        assert!(host.calls().is_empty(), "{params}");
    }
}

#[test]
fn spawn_uses_the_workflow_parent_without_registering_surface_notifications() {
    for parent in ["run:w-1-000007", "task:t-000007"] {
        let dir = tempfile::tempdir().unwrap();
        let host = spawn_host();
        let out = spawn(
            &host,
            json!({ "parent_external": parent, "workspace": "w", "prompt": "first task turn" }),
            &Fixed::in_dir(dir.path()),
        )
        .expect("external spawn");
        assert_eq!(out["parent_external"], parent);
        assert_eq!(out["child_surface_id"], 9);
        assert_eq!(out["session_id"], SID);
        let calls = host.calls();
        assert_eq!(
            calls[0],
            call(
                "terminal.spawn",
                json!({
                    "parent_external": parent, "workspace": "w",
                })
            )
        );
        assert_eq!(calls[2].1["key"], "pi-launch-prompt");
        assert_eq!(
            calls
                .iter()
                .map(|(method, _)| method.as_str())
                .collect::<Vec<_>>(),
            [
                "terminal.spawn",
                "surface.meta.set",
                "surface.meta.set",
                "session.issue",
                "surface.send"
            ],
        );
        assert!(
            !calls[4].1["text"]
                .as_str()
                .unwrap()
                .contains("first task turn")
        );
    }
}

#[test]
fn spawn_passes_model_effort_and_context_window_only_to_pi() {
    let dir = tempfile::tempdir().unwrap();
    for (options, args) in [
        (
            json!({ "model": "openai/gpt-5.4" }),
            " --model openai/gpt-5.4",
        ),
        (json!({ "effort": "off" }), " --thinking off"),
        (
            json!({ "model": "openai/gpt-5.4:low", "effort": "high" }),
            " --model 'openai/gpt-5.4:low' --thinking high",
        ),
        (
            json!({ "context_window": 24_000 }),
            &format!(" --tasty-context-window '{SID}:24000'"),
        ),
        (
            json!({
                "model": null, "effort": null, "context_window": null, "auto_compact_tokens": null
            }),
            "",
        ),
    ] {
        let host = spawn_host().reply("terminal.children", json!({ "children": [] }));
        let mut params = json!({ "surface": 1, "workspace": "w", "prompt": "hi" });
        params
            .as_object_mut()
            .unwrap()
            .extend(options.as_object().unwrap().clone());
        spawn(&host, params, &Fixed::in_dir(dir.path())).expect("spawn");
        let calls = host.calls();
        assert_eq!(
            calls.first(),
            Some(&call(
                "terminal.spawn",
                json!({ "parent": 1, "workspace": "w" })
            )),
            "{options}",
        );
        let expected = spawn_line(None, Some(&prompt_path(dir.path(), 9))).replace(
            &format!(" --session-id {SID} -- "),
            &format!(" --session-id {SID}{args} -- "),
        );
        assert!(
            calls.contains(&call(
                "surface.send",
                json!({ "surface_id": 9, "text": expected })
            )),
            "{options}: {calls:?}",
        );
        std::fs::remove_file(prompt_path(dir.path(), 9)).unwrap();
    }
}

#[test]
fn invalid_and_unsupported_model_options_are_refused_before_any_host_call() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        ("model", json!(42), "Use a string."),
        ("model", json!(""), "non-empty"),
        ("model", json!("   "), "non-empty"),
        ("model", json!("--offline"), "leading"),
        ("model", json!("  --session"), "leading"),
        ("model", json!("@file"), "leading"),
        ("model", json!("some\0model"), "control characters"),
        ("model", json!("some\rmodel"), "control characters"),
        ("model", json!("some\nmodel"), "control characters"),
        ("model", json!("some\u{1b}model"), "control characters"),
        ("effort", json!(true), "Use a string."),
        ("effort", json!(""), "use off"),
        ("effort", json!("high --no-session"), "use off"),
        ("context_window", json!(0), "positive integer"),
        ("context_window", json!(1.5), "positive integer"),
        (
            "context_window",
            json!(9_007_199_254_740_992_u64),
            "9007199254740991",
        ),
        ("auto_compact_tokens", json!(-1), "positive integer"),
        ("auto_compact_tokens", json!("1000"), "positive integer"),
        (
            "auto_compact_tokens",
            json!(64_000),
            "compaction.reserveTokens",
        ),
    ];
    for (key, value, reason) in cases {
        let mut params = json!({ "surface": 1, "workspace": "w", "prompt": "p" });
        params[key] = value.clone();
        let host = spawn_host();
        let err = spawn(&host, params, &Fixed::in_dir(dir.path())).expect_err("refused");
        assert_eq!(err.code, -32602, "{key} {value}");
        assert!(
            err.message.contains(key) && err.message.contains(reason),
            "{err:?}"
        );
        assert!(host.calls().is_empty(), "{key} {value}");
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// 호스트로 넘기는 선택 인자는 선언 타입(pane u32, 나머지 문자열)대로 생성 전에 확인한다.
#[test]
fn spawn_options_are_checked_against_their_declared_types_before_any_host_call() {
    let dir = tempfile::tempdir().unwrap();
    for pane in [json!(0), json!(u32::MAX)] {
        let host = spawn_host().reply("terminal.children", json!({ "children": [] }));
        spawn(
            &host,
            json!({ "surface": 1, "workspace": "w", "pane": pane }),
            &Fixed::in_dir(dir.path()),
        )
        .expect("in range");
        assert_eq!(
            host.calls(),
            spawn_calls(
                None,
                None,
                json!({ "parent": 1, "workspace": "w", "pane": pane }),
                arm_of(&host.calls())
            ),
            "{pane}"
        );
    }

    let number = |raw: &str| {
        format!(
            "invalid params: Invalid 'pane' value: {raw}. Use an unsigned integer that fits in 32 bits. Larger \
             values are rejected to avoid selecting a different target."
        )
    };
    let string = |key: &str, raw: &str| {
        format!("invalid params: Invalid '{key}' value: {raw}. Use a string.")
    };
    let cases = [
        ("pane", json!(u64::from(u32::MAX) + 1), number("4294967296")),
        ("pane", json!(-1), number("-1")),
        ("pane", json!("2"), number("\"2\"")),
        ("pane", json!(1.5), number("1.5")),
        ("pane", json!(true), number("true")),
        ("cwd", json!(5), string("cwd", "5")),
        ("role", json!(["r"]), string("role", "[\"r\"]")),
        (
            "nickname",
            json!({ "n": 1 }),
            string("nickname", "{\"n\":1}"),
        ),
    ];
    for (key, value, message) in cases {
        let mut params = json!({ "surface": 1, "workspace": "w", "prompt": "p" });
        params[key] = value.clone();
        let host = spawn_host();
        let err = spawn(&host, params, &Fixed::in_dir(dir.path())).expect_err("refused");
        assert_eq!((err.code, err.message), (-32602, message), "{key} {value}");
        assert_eq!(host.calls(), vec![], "{key} {value}");
    }
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "no prompt file"
    );
}

#[test]
fn a_spawn_reply_without_a_child_surface_stops_there() {
    let dir = tempfile::tempdir().unwrap();
    let create = vec![call(
        "terminal.spawn",
        json!({ "parent": 1, "workspace": "w" }),
    )];
    for reply in [
        json!({ "pane_id": 4 }),
        json!({ "child_surface_id": 4_294_967_296_u64 }),
    ] {
        let host = ScriptHost::default().reply("terminal.spawn", reply.clone());
        let err = spawn(
            &host,
            json!({ "surface": 1, "workspace": "w" }),
            &Fixed::in_dir(dir.path()),
        )
        .expect_err("no child");
        assert_eq!(
            (err.code, err.message),
            (
                -32000,
                format!("terminal.spawn response has no 'child_surface_id': {reply}")
            )
        );
        assert_eq!(host.calls(), create, "{reply}");
    }

    // 호스트가 만들기를 거절하면 그 오류의 코드와 본문을 그대로 돌려주고 더 진행하지 않는다.
    let host = ScriptHost::default().fail(
        "terminal.spawn",
        Fail::Refused("no workspace", Some(-32004)),
    );
    let err = spawn(
        &host,
        json!({ "surface": 1, "workspace": "w", "prompt": "p" }),
        &Fixed::in_dir(dir.path()),
    )
    .expect_err("refused");
    assert_eq!(
        (err.code, err.message.as_str()),
        (-32004, "host call 'terminal.spawn' failed: no workspace")
    );
    assert_eq!(host.calls(), create);
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "no prompt file"
    );
}

#[test]
fn a_failed_mark_or_prompt_write_issues_no_session_and_sends_nothing() {
    let root = tempfile::tempdir().unwrap();
    let host = spawn_host().fail("surface.meta.set", Fail::Refused("no meta", None));
    let err = spawn(
        &host,
        json!({ "surface": 1, "workspace": "w", "prompt": "p" }),
        &Fixed::in_dir(root.path()),
    )
    .expect_err("meta fails");
    assert_eq!(
        (err.code, err.message.as_str()),
        (-32000, "host call 'surface.meta.set' failed: no meta")
    );
    let before_issue = vec![
        call("terminal.spawn", json!({ "parent": 1, "workspace": "w" })),
        call(
            "surface.meta.set",
            json!({ "surface_id": 9, "key": "pi-gen", "value": GEN }),
        ),
    ];
    assert_eq!(host.calls(), before_issue);

    let missing = root.path().join("missing");
    let host = spawn_host();
    let err = spawn(
        &host,
        json!({ "surface": 1, "workspace": "w", "prompt": "p" }),
        &Fixed::in_dir(&missing),
    )
    .expect_err("write fails");
    let path = prompt_path(&missing, 9);
    assert_eq!(
        (err.code, err.message),
        (
            -32000,
            format!(
                "Could not write the prompt file {path}: {}",
                open_error(&path)
            )
        )
    );
    // 세대와 시작 표지를 모두 쓴 뒤 파일 쓰기에서 멈춘다.
    let marked = [
        before_issue.clone(),
        vec![call(
            "surface.meta.set",
            json!({ "surface_id": 9, "key": "pi-launch-prompt", "value": GEN }),
        )],
    ]
    .concat();
    assert_eq!(host.calls(), marked);

    // 시작 표지 쓰기만 거절되면 세션도 줄도 없다.
    let host = spawn_host()
        .reply("surface.meta.set", json!({}))
        .fail("surface.meta.set", Fail::Rejected(3, "no meta", -32603));
    let err = spawn(
        &host,
        json!({ "surface": 1, "workspace": "w", "prompt": "p" }),
        &Fixed::in_dir(root.path()),
    )
    .expect_err("marker fails");
    assert_eq!(
        (err.code, err.message.as_str()),
        (-32603, "host call 'call#3' failed: no meta")
    );
    assert_eq!(host.calls(), marked);
}

/// launch·spawn이 시작 표지를 쓰면 같은 처리기 기억이 그것을 안다. 저장소 읽기가 값 없음으로 답해도 첫 시작
/// 보고는 idle을 쓰지 않는다. 처음 메시지가 없으면 표지가 없어 idle을 쓴다.
#[test]
fn a_marker_written_by_launch_or_spawn_is_known_to_the_hook_handler_of_the_same_worker() {
    use crate::hook_tests::{G, ModelHost, S};
    let root = tempfile::tempdir().unwrap();
    let gen_fixed = Fixed {
        generation: Some(G),
        ..Fixed::in_dir(root.path())
    };
    for (entry, with_prompt) in [
        ("launch", true),
        ("launch", false),
        ("spawn", true),
        ("spawn", false),
    ] {
        let memory = Memory::default();
        let surface = surface_of(entry);
        let host = match entry {
            "launch" => workspace_host(),
            _ => full_entry_host(entry),
        };
        let params = match (entry, with_prompt) {
            ("launch", true) => json!({ "task": "t" }),
            ("launch", false) => json!({}),
            (_, true) => json!({ "surface": 1, "workspace": "w", "prompt": "p" }),
            _ => json!({ "surface": 1, "workspace": "w" }),
        };
        let got = match entry {
            "launch" => handle_launch(&host, &params, &en(), &gen_fixed, &memory),
            _ => handle_spawn(&host, &params, &en(), &gen_fixed, &memory),
        };
        got.unwrap_or_else(|e| panic!("{entry}: {}", e.message));
        // 같은 기억을 쓰는 hook 처리기. 시험 호스트의 surface 번호를 이 진입점의 새 surface로 맞춘다.
        let model = ModelHost::new();
        model.put(surface, "pi-gen", G);
        let report = json!({
            "event": "session-start", "surface": surface, "gen": G, "ord": 1,
            "session": "s", "reason": "startup",
        });
        crate::hook::handle_hook(&model, &report, &en(), &memory).expect("hook");
        let wrote_state = model.calls().iter().any(|c| c.0 == "terminal.set_state");
        assert_eq!(wrote_state, !with_prompt, "{entry} {with_prompt}");
        assert_ne!(surface, S);
    }
}

#[test]
fn a_failed_spawn_send_is_an_error_and_an_unknown_outcome_says_so() {
    let dir = tempfile::tempdir().unwrap();
    // 거절이면 보낸 뒤 이번 무장의 훅을 찾는 조회가 하나 더 있다(이 호스트에는 훅이 없다).
    let send_and_before = |host: &ScriptHost, refused: bool| {
        let calls = host.calls();
        let mut want = spawn_calls(
            None,
            None,
            json!({ "parent": 1, "workspace": "w" }),
            arm_of(&calls),
        );
        want.truncate(9);
        if refused {
            want.push(call("hook.list", json!({ "surface_id": 9 })));
        }
        assert_eq!(calls, want);
    };
    let host = spawn_host().fail("surface.send", Fail::Refused("not sent", Some(-32602)));
    let err = spawn(
        &host,
        json!({ "surface": 1, "workspace": "w" }),
        &Fixed::in_dir(dir.path()),
    )
    .expect_err("refused");
    assert_eq!(
        (err.code, err.message.as_str()),
        (-32602, "host call 'surface.send' failed: not sent")
    );
    send_and_before(&host, true);

    let host = spawn_host().fail("surface.send", Fail::Timeout);
    let err = spawn(
        &host,
        json!({ "surface": 1, "workspace": "w" }),
        &Fixed::in_dir(dir.path()),
    )
    .expect_err("unknown");
    assert_eq!(
        (err.code, err.message.as_str()),
        (
            -32000,
            "It is not known whether the start line reached surface 9: host call 'surface.send' \
             timed out after 5s. pi may already be running there. Check that surface before \
             trying again."
        )
    );
    send_and_before(&host, false);
}

/// 자식 수 경고. 설정을 읽지 못하거나 값이 없으면 기준 6을 쓴다. 목록을 읽지 못하면 설정도 읽지 않는다.
#[test]
fn the_spawn_warning_follows_the_child_count_and_their_states() {
    let dir = tempfile::tempdir().unwrap();
    let children = |n: usize| {
        let states = [
            json!({ "state": "idle" }),
            json!({ "state": "idle" }),
            json!({ "state": "stale", "confidence": "confirmed" }),
            json!({ "state": "stale", "confidence": "heuristic" }),
        ];
        let list: Vec<Value> = (0..n)
            .map(|i| {
                let mut c = states
                    .get(i)
                    .cloned()
                    .unwrap_or(json!({ "state": "active" }));
                c["index"] = json!(i);
                c
            })
            .collect();
        json!({ "children": list })
    };
    let warning = "7 child instances are currently spawned under this parent (warning \
                   threshold: 6). Consider checking for leaked children. Idle children at index \
                   [0, 1] have already finished their work. Consider reusing them instead of \
                   spawning a new one. The latest foreground lookup found a shell for children at \
                   index [2], but they never reported completion. Check their current state before \
                   reusing them.";
    let cases: [(usize, Result<Value, Fail>, Option<&str>); 6] = [
        (6, Ok(json!({ "value": 6.0 })), None),
        (7, Ok(json!({ "value": 6.0 })), Some(warning)),
        (7, Ok(json!({ "value": null })), Some(warning)),
        (7, Err(Fail::Refused("no setting", None)), Some(warning)),
        (7, Ok(json!({ "value": 10 })), None),
        (6, Err(Fail::Timeout), None),
    ];
    for (n, setting, want) in cases {
        let host = spawn_host().reply("terminal.children", children(n));
        let host = match setting.clone() {
            Ok(v) => host.reply("settings.get_plugin_setting", v),
            Err(f) => host.fail("settings.get_plugin_setting", f),
        };
        let got = spawn(
            &host,
            json!({ "surface": 1, "workspace": "w" }),
            &Fixed::in_dir(dir.path()),
        )
        .expect("spawn");
        assert_eq!(got.get("warning").and_then(Value::as_str), want, "{n}");
        assert_eq!(
            host.calls(),
            spawn_calls(
                None,
                None,
                json!({ "parent": 1, "workspace": "w" }),
                arm_of(&host.calls())
            ),
            "{n}"
        );
    }

    // 목록 조회 실패: 설정을 읽지 않고 경고도 없다.
    let host = spawn_host().fail("terminal.children", Fail::Refused("gone", None));
    let got = spawn(
        &host,
        json!({ "surface": 1, "workspace": "w" }),
        &Fixed::in_dir(dir.path()),
    )
    .expect("spawn");
    assert_eq!(got.get("warning"), None);
    let mut want = spawn_calls(
        None,
        None,
        json!({ "parent": 1, "workspace": "w" }),
        arm_of(&host.calls()),
    );
    want.truncate(10);
    assert_eq!(host.calls(), want);
}

/// 다른 부모가 같은 자식에 걸어 둔 훅. 회수가 건드리면 안 된다.
fn other_parent_hook() -> Value {
    json!({
        "surface_id": 9,
        "event": "pi-idle",
        "command": "tasty pi notify-done --caller-surface 2 --target-surface 9 --command tell \
                    --event idle --done-from 1 --arm 77",
        "once": true,
        "id": 50,
    })
}

/// 호스트가 보내기를 거절하면 이번 무장의 남은 훅만 지운다. 보내기 전에 종료 훅이 이미 발화했으면 남은 둘만
/// 지운다.
#[test]
fn a_refused_spawn_send_reclaims_only_the_hooks_left_in_this_arm() {
    let dir = tempfile::tempdir().unwrap();
    for (fired, left) in [
        (None, vec![100, 101, 102]),
        (Some("process-exit"), vec![100, 101]),
    ] {
        let host = spawn_host()
            .live_hooks(vec![other_parent_hook()])
            .fail("surface.send", Fail::Refused("not sent", Some(-32602)));
        let host = match fired {
            Some(event) => host.drop_on_send(event),
            None => host,
        };
        let err = spawn(
            &host,
            json!({ "surface": 1, "workspace": "w" }),
            &Fixed::in_dir(dir.path()),
        )
        .expect_err("refused");
        assert_eq!(
            (err.code, err.message.as_str()),
            (-32602, "host call 'surface.send' failed: not sent")
        );
        let calls = host.calls();
        let mut want = spawn_calls(
            None,
            None,
            json!({ "parent": 1, "workspace": "w" }),
            arm_of(&calls),
        );
        want.truncate(9);
        want.push(call("hook.list", json!({ "surface_id": 9 })));
        for id in &left {
            want.push(call("hook.unset", json!({ "hook_id": id })));
        }
        assert_eq!(calls, want, "{fired:?}");
        assert_eq!(host.hooks(), vec![other_parent_hook()], "{fired:?}");
    }
}

/// 같은 부모·대상의 다른 무장(tell) 훅. 무장할 때 해제가 실패해 남았다.
fn same_group_other_arm_hook() -> Value {
    json!({
        "surface_id": 9,
        "event": "pi-idle",
        "command": "tasty pi notify-done --caller-surface 1 --target-surface 9 --command tell \
                    --event idle --done-from 1 --arm 77",
        "once": true,
        "id": 51,
    })
}

/// 무장 때 이전 무장 해제가 실패해 같은 부모·대상의 다른 무장이 남은 채 보내기가 거절되면, 회수는 이번 무장의
/// 훅만 지우고 그 다른 무장은 남긴다. 실패한 해제는 훅 표를 바꾸지 않는다.
#[test]
fn a_refused_spawn_send_keeps_another_arm_of_the_same_parent_and_target() {
    let dir = tempfile::tempdir().unwrap();
    let host = spawn_host()
        .live_hooks(vec![other_parent_hook(), same_group_other_arm_hook()])
        .fail("hook.unset", Fail::Refused("busy", None))
        .reply("hook.unset", json!({}))
        .fail("surface.send", Fail::Refused("not sent", Some(-32602)));
    let err = spawn(
        &host,
        json!({ "surface": 1, "workspace": "w" }),
        &Fixed::in_dir(dir.path()),
    )
    .expect_err("refused");
    assert_eq!(
        (err.code, err.message.as_str()),
        (-32602, "host call 'surface.send' failed: not sent")
    );
    let calls = host.calls();
    let mut want = spawn_calls(
        None,
        None,
        json!({ "parent": 1, "workspace": "w" }),
        arm_of(&calls),
    );
    want.truncate(9);
    want.insert(5, call("hook.unset", json!({ "hook_id": 51 })));
    want.push(call("hook.list", json!({ "surface_id": 9 })));
    for id in [100, 101, 102] {
        want.push(call("hook.unset", json!({ "hook_id": id })));
    }
    assert_eq!(calls, want);
    assert_eq!(
        host.hooks(),
        vec![other_parent_hook(), same_group_other_arm_hook()]
    );
}

/// 보내기 결과를 모르면 무장을 남긴다. 이미 뜬 pi가 끝을 알릴 수 있어야 한다. 다시 보내지도 않는다.
#[test]
fn an_unknown_spawn_send_outcome_keeps_the_arm() {
    let dir = tempfile::tempdir().unwrap();
    for (fail, cause) in [
        (Fail::Timeout, "host call 'surface.send' timed out after 5s"),
        (Fail::Closed, "host closed connection"),
    ] {
        let host = spawn_host()
            .live_hooks(vec![other_parent_hook()])
            .fail("surface.send", fail);
        let err = spawn(
            &host,
            json!({ "surface": 1, "workspace": "w" }),
            &Fixed::in_dir(dir.path()),
        )
        .expect_err("unknown");
        assert_eq!(
            (err.code, err.message),
            (
                -32000,
                format!(
                    "It is not known whether the start line reached surface 9: {cause}. pi may \
                     already be running there. Check that surface before trying again."
                )
            )
        );
        let calls = host.calls();
        let arm = arm_of(&calls);
        let mut want = spawn_calls(None, None, json!({ "parent": 1, "workspace": "w" }), arm);
        want.truncate(9);
        assert_eq!(calls, want);
        let mut kept = vec![other_parent_hook()];
        for (id, (event, tail)) in [
            ("pi-idle", "idle"),
            ("needs-input", "input"),
            ("process-exit", "exit"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut hook = spawn_hook(event, tail, arm);
            hook["id"] = json!(100 + id);
            kept.push(hook);
        }
        assert_eq!(host.hooks(), kept);
    }
}

/// 처리기가 새로 만든 프롬프트 파일은 소유자만 읽고 쓸 수 있다(umask 022에서도 일반 쓰기와 구별된다). 만든 뒤의
/// 정리는 오래된 pi 파일만 지우고, 같은 폴더의 Claude·Codex 파일과 아직 새 pi 파일은 남긴다.
///
/// 같은 경로에 파일이 이미 있으면(`taken`) 요청은 쓰기 오류로 끝난다. 있던 파일의 내용과 권한은 그대로이고
/// 실행 줄을 보내지 않으며, 그 파일이 오래됐어도 이 요청이 정리로 먼저 지우지 않는다.
#[cfg(unix)]
#[test]
fn the_handler_writes_owner_only_prompt_files_and_sweeps_only_old_pi_files() {
    use std::os::unix::fs::PermissionsExt;
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    let age = |path: &Path| {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    };
    // taken: 같은 경로에 파일이 없음 / 새 파일이 있음 / 오래된 파일이 있음.
    for ((entry, base, key), taken) in entries()
        .into_iter()
        .flat_map(|e| [(e.clone(), None), (e.clone(), Some(false)), (e, Some(true))])
    {
        let dir = tempfile::tempdir().unwrap();
        let put = |name: &str, aged: bool| {
            let path = dir.path().join(name);
            std::fs::write(&path, "x").unwrap();
            if aged {
                age(&path);
            }
        };
        put("tasty-pi-prompt-1-2.txt", true);
        put("tasty-pi-prompt-1-3.txt", false);
        put("tasty-prompt-1-2.txt", true);
        put("tasty-codex-prompt-1-2.txt", true);
        let path = prompt_path(dir.path(), surface_of(entry));
        if let Some(aged) = taken {
            std::fs::write(&path, "left over").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            if aged {
                age(Path::new(&path));
            }
        } else {
            assert!(!Path::new(&path).exists(), "{entry}");
        }
        let mut params = base.clone();
        params[key] = json!("hello");
        let host = full_entry_host(entry);
        let outcome = run_entry(entry, &host, params, &Fixed::in_dir(dir.path()));
        let sends = host
            .calls()
            .iter()
            .filter(|c| c.0 == "surface.send")
            .count();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let own_name = Path::new(&path)
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let mut want = vec![
            "tasty-codex-prompt-1-2.txt".to_owned(),
            "tasty-pi-prompt-1-3.txt".to_owned(),
            "tasty-prompt-1-2.txt".to_owned(),
            own_name,
        ];
        if taken.is_some() {
            let err = outcome.expect_err("the path is taken");
            assert!(
                err.message
                    .starts_with(&format!("Could not write the prompt file {path}: ")),
                "{entry} taken {taken:?}: {}",
                err.message
            );
            assert_eq!(sends, 0, "{entry} taken {taken:?}");
            assert_eq!(mode, 0o644, "{entry} taken {taken:?}");
            assert_eq!(
                std::fs::read(&path).unwrap(),
                b"left over",
                "{entry} taken {taken:?}"
            );
            // 만들지 못한 요청은 정리에 닿지 않는다.
            want.push("tasty-pi-prompt-1-2.txt".to_owned());
        } else {
            outcome.expect("started");
            assert_eq!(sends, 1, "{entry}: 대조");
            assert_eq!(mode, 0o600, "{entry}");
            assert_eq!(std::fs::read(&path).unwrap(), b"hello", "{entry}");
        }
        let mut names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        want.sort();
        assert_eq!(names, want, "{entry} taken {taken:?}");
    }
}

/// 실행 줄이 가지 않은 실행의 프롬프트 파일은 바로 지운다: 파일을 쓴 뒤 줄을 보내기 전에 실패했거나, 호스트가
/// 줄을 거절했거나, SDK가 쓰기 전에 실패한 경우다. 줄이 갔거나 갔는지 알 수 없으면 셸이 읽고 지울 몫으로 남긴다.
#[test]
fn the_prompt_file_is_removed_only_when_the_line_certainly_did_not_go() {
    let cases: [(Option<Fail>, bool); 6] = [
        (None, true),
        (Some(Fail::Refused("not sent", Some(-32602))), false),
        (Some(Fail::Rejected(4, "gone", -32000)), false),
        (Some(Fail::Poisoned), false),
        (Some(Fail::Timeout), true),
        (Some(Fail::Closed), true),
    ];
    for (entry, base, key) in entries() {
        for (fail, kept) in cases.clone() {
            let dir = tempfile::tempdir().unwrap();
            let mut params = base.clone();
            params[key] = json!("hello");
            let mut host = full_entry_host(entry);
            if let Some(fail) = fail.clone() {
                host = host.fail("surface.send", fail);
            }
            let outcome = run_entry(entry, &host, params, &Fixed::in_dir(dir.path()));
            assert_eq!(outcome.is_ok(), fail.is_none(), "{entry} kept {kept}");
            assert!(
                sent_text(&host).contains("cat -- "),
                "{entry}: 줄을 보내려 했다"
            );
            let path = prompt_path(dir.path(), surface_of(entry));
            assert_eq!(Path::new(&path).exists(), kept, "{entry} kept {kept}");
            if !kept {
                assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "{entry}");
            }
        }
    }
    // launch는 파일을 쓴 뒤 세대를 적는다. 그 호출이 실패하면 줄을 보내지 않고 파일도 남기지 않는다.
    let dir = tempfile::tempdir().unwrap();
    let host = workspace_host().fail("surface.meta.set", Fail::Refused("no meta", None));
    launch(
        &host,
        json!({ "task": "hello" }),
        &Fixed::in_dir(dir.path()),
    )
    .expect_err("meta fails");
    assert!(host.calls().iter().all(|c| c.0 != "surface.send"));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// 잠금 실패는 줄을 쓰기 전에 돌아오므로 거절로 돌려준다(결과 미확정 문구가 아니다).
#[test]
fn a_poisoned_lock_on_send_is_reported_as_not_sent() {
    let dir = tempfile::tempdir().unwrap();
    let host = workspace_host().fail("surface.send", Fail::Poisoned);
    let err = launch(&host, json!({}), &Fixed::in_dir(dir.path())).expect_err("not sent");
    assert_eq!(err.message, "mutex poisoned: host writer");
}

/// 시작 정리는 TTL을 넘긴 pi 프롬프트 파일만 지운다. 폴더는 프롬프트를 쓸 때와 같은 방법으로 정한다.
#[test]
fn the_start_sweep_removes_only_stale_pi_prompt_files() {
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    let base = tempfile::tempdir().unwrap();
    let dir = base.path().join("rel-tmp");
    std::fs::create_dir(&dir).unwrap();
    for (name, aged) in [
        ("tasty-pi-prompt-1-2-00.txt", true),
        ("tasty-pi-prompt-1-3-00.txt", false),
        ("tasty-prompt-1-2-00.txt", true),
    ] {
        let path = dir.join(name);
        std::fs::write(&path, "x").unwrap();
        if aged {
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
    }
    let names = || {
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };

    // 폴더를 정하지 못하면 아무것도 지우지 않고 지나간다.
    crate::start::sweep_prompts_at_start(&Fixed {
        generation: Some(GEN),
        dir: PathBuf::from("rel-tmp"),
        cwd: None,
    });
    assert_eq!(names().len(), 3);

    crate::start::sweep_prompts_at_start(&Fixed {
        generation: Some(GEN),
        dir: PathBuf::from("rel-tmp"),
        cwd: Some(base.path().to_owned()),
    });
    assert_eq!(
        names(),
        ["tasty-pi-prompt-1-3-00.txt", "tasty-prompt-1-2-00.txt"]
    );
}

// ---- 제품 진입점 ----

/// 줄에서 `name=` 다음 값을 꺼낸다.
fn env_value<'a>(line: &'a str, name: &str) -> &'a str {
    let start = line.find(&format!("{name}=")).expect(name) + name.len() + 1;
    line[start..].split(' ').next().expect(name)
}

fn session_of(line: &str) -> &str {
    let start = line.find("--session-id ").expect("session id") + "--session-id ".len();
    line[start..].split(' ').next().expect("session id")
}

/// 16자리 소문자 hex.
fn is_generation(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// 소문자 하이픈 형식의 UUID v4(버전 4, 변형 10xx).
fn is_uuid_v4(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.iter().map(|p| p.len()).eq([8, 4, 4, 4, 12])
        && parts
            .iter()
            .all(|p| p.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        && parts[2].starts_with('4')
        && parts[3].starts_with(['8', '9', 'a', 'b'])
}

#[test]
fn the_format_checks_refuse_near_misses() {
    assert!(is_generation("0123456789abcdef"));
    for bad in [
        "0123456789ABCDEF",
        "0123456789abcde",
        "0123456789abcdefa",
        "0123456789abcdeg",
    ] {
        assert!(!is_generation(bad), "{bad}");
    }
    assert!(is_uuid_v4("6f1c2a8e-3b4d-4e5f-8a9b-0c1d2e3f4a5b"));
    for bad in [
        "6f1c2a8e3b4d4e5f8a9b0c1d2e3f4a5b",
        "6F1C2A8E-3B4D-4E5F-8A9B-0C1D2E3F4A5B",
        "6f1c2a8e-3b4d-1e5f-8a9b-0c1d2e3f4a5b",
        "6f1c2a8e-3b4d-4e5f-ca9b-0c1d2e3f4a5b",
        "6f1c2a8e-3b4d-4e5f-8a9b-0c1d2e3f4a5",
    ] {
        assert!(!is_uuid_v4(bad), "{bad}");
    }
}

/// 실제 생성기를 쓰는 분기 진입점은 요청마다 새 세대와 세션 id를 만들고, 한 요청 안의 meta·줄·응답이
/// 같은 값을 쓴다.
#[test]
fn each_request_through_dispatch_gets_its_own_generation_and_session_id() {
    for (method, params) in [
        ("pi.launch", json!({})),
        ("pi.spawn", json!({ "surface": 1, "workspace": "w" })),
    ] {
        let mut seen = Vec::new();
        for _ in 0..2 {
            let host = match method {
                "pi.launch" => workspace_host(),
                _ => spawn_host(),
            };
            let got = crate::dispatch(
                method,
                &params,
                &host,
                &Translator::default(),
                &Memory::default(),
            )
            .unwrap_or_else(|e| panic!("{method}: {}", e.message));
            let calls = host.calls();
            let meta = calls
                .iter()
                .find(|c| c.0 == "surface.meta.set")
                .expect("meta");
            let text = calls
                .iter()
                .find(|c| c.0 == "surface.send")
                .and_then(|c| c.1["text"].as_str().map(str::to_owned))
                .expect("send");
            let generation = meta.1["value"].as_str().expect("value").to_owned();
            assert_eq!(env_value(&text, "TASTY_PI_GEN"), generation, "{method}");
            assert!(is_generation(&generation), "{method}: {generation}");
            assert!(is_uuid_v4(session_of(&text)), "{method}: {text}");
            assert_eq!(
                got["session_id"].as_str(),
                Some(session_of(&text)),
                "{method}"
            );
            seen.push((generation, session_of(&text).to_owned()));
        }
        assert_ne!(seen[0].0, seen[1].0, "{method}: generation");
        assert_ne!(seen[0].1, seen[1].1, "{method}: session id");
    }
}
