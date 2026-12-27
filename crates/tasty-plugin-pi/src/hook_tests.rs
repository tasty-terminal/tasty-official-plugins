//! `pi.hook` 처리기를 meta·상태를 기억하는 엄격한 시험 호스트로 본다. 호스트 호출 전체(메서드와 인자)를
//! 단계마다 고정 목록과 비교하고, 응답·오류 전체와 주입한 실패의 소비를 단언한다. 부모 로그 줄은 이 처리기가
//! 쓰지 않으므로 여기서 다루지 않는다.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::{IpcMethodError, PluginError, i18n::Translator};
use tasty_utils::target::unowned_target_message;

use crate::hook::{Memory, handle_hook};

pub(crate) const S: u32 = 7;
pub(crate) const G: &str = "0123456789abcdef";
const OTHER_G: &str = "fedcba9876543210";
const SEQ_CAP: &str = "9223372036854775806";

/// 주입하는 호스트 실패. 시간 초과는 요청이 반영됐는지에 따라 둘로 나눈다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fault {
    /// 호스트가 거절했다(반영 안 됨).
    Refused,
    /// 닫힌 surface에 대한 GUI의 거절.
    Gone,
    /// 응답 시간 초과, 요청은 반영되지 않았다.
    TimeoutLost,
    /// 응답 시간 초과, 요청은 반영됐다.
    TimeoutApplied,
    /// 읽기가 저장값과 무관하게 성공 `value:null`을 돌려준다(저장소 읽기 실패가 값 없음으로 합쳐진 경우).
    NullRead,
    /// 읽기가 문자열이 아닌 숫자 값을 돌려준다.
    NumberRead,
}

/// 주입한 실패 하나: (메서드, meta 키, 종류, 소비됨).
type Injected = (String, Option<String>, Fault, bool);

/// meta 저장소와 surface 상태를 기억하는 호스트. 모르는 메서드는 시험을 실패시킨다. 호출 기록은 지우지
/// 않는다. 주입한 실패는 처음 맞는 호출이 한 번 소비하고, 소비되지 않은 주입이 남으면 끝에서 실패한다.
pub(crate) struct ModelHost {
    meta: RefCell<BTreeMap<(u32, String), String>>,
    states: RefCell<BTreeMap<u32, String>>,
    calls: RefCell<Vec<(String, Value)>>,
    faults: RefCell<Vec<Injected>>,
    next_call: Cell<u64>,
}

impl ModelHost {
    /// 대상 S의 세대가 G인 호스트.
    pub(crate) fn new() -> Self {
        let host = Self {
            meta: RefCell::default(),
            states: RefCell::default(),
            calls: RefCell::default(),
            faults: RefCell::default(),
            next_call: Cell::new(1),
        };
        host.put(S, "pi-gen", G);
        host
    }

    pub(crate) fn put(&self, surface: u32, key: &str, value: &str) {
        self.meta
            .borrow_mut()
            .insert((surface, key.to_owned()), value.to_owned());
    }

    fn remove(&self, surface: u32, key: &str) {
        self.meta.borrow_mut().remove(&(surface, key.to_owned()));
    }

    pub(crate) fn meta(&self, key: &str) -> Option<String> {
        self.meta_of(S, key)
    }

    fn meta_of(&self, surface: u32, key: &str) -> Option<String> {
        self.meta.borrow().get(&(surface, key.to_owned())).cloned()
    }

    pub(crate) fn state(&self) -> Option<String> {
        self.states.borrow().get(&S).cloned()
    }

    pub(crate) fn set_state_directly(&self, state: &str) {
        self.states.borrow_mut().insert(S, state.to_owned());
    }

    /// `method`(meta 호출이면 `key`까지 맞는) 다음 호출 하나에 실패를 주입한다.
    pub(crate) fn fault(&self, method: &str, key: Option<&str>, fault: Fault) {
        self.faults
            .borrow_mut()
            .push((method.to_owned(), key.map(str::to_owned), fault, false));
    }

    /// 소비되지 않은 주입을 꺼낸다.
    pub(crate) fn take_unconsumed(&self) -> Vec<(String, Option<String>, Fault)> {
        let mut faults = self.faults.borrow_mut();
        let out = faults
            .iter()
            .filter(|f| !f.3)
            .map(|f| (f.0.clone(), f.1.clone(), f.2))
            .collect();
        faults.retain(|f| f.3);
        out
    }

    pub(crate) fn calls(&self) -> Vec<(String, Value)> {
        self.calls.borrow().clone()
    }

    pub(crate) fn mark(&self) -> usize {
        self.calls.borrow().len()
    }

    pub(crate) fn calls_since(&self, mark: usize) -> Vec<(String, Value)> {
        self.calls.borrow()[mark..].to_vec()
    }

    fn take_fault(&self, method: &str, params: &Value) -> Option<Fault> {
        let mut faults = self.faults.borrow_mut();
        let key = params.get("key").and_then(Value::as_str);
        let hit = faults
            .iter_mut()
            .find(|f| !f.3 && f.0 == method && (f.1.is_none() || f.1.as_deref() == key))?;
        hit.3 = true;
        Some(hit.2)
    }
}

impl Drop for ModelHost {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let left = self.take_unconsumed();
            assert!(left.is_empty(), "unconsumed injections: {left:?}");
        }
    }
}

fn surface_of(params: &Value, key: &str) -> u32 {
    params[key]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or_else(|| panic!("{key} in {params}"))
}

impl HostCall for ModelHost {
    fn call(&self, method: &str, params: Value) -> Result<Value, PluginError> {
        let call_id = self.next_call.get();
        self.next_call.set(call_id + 1);
        self.calls
            .borrow_mut()
            .push((method.to_owned(), params.clone()));
        let fault = self.take_fault(method, &params);
        let refused = |message: String, code: i32| PluginError::HostCall {
            method: format!("call#{call_id}"),
            message,
            code: Some(code),
        };
        let fail = |fault: Fault| -> PluginError {
            match fault {
                Fault::Gone => refused(unowned_target_message("surface", S.into(), method), -32602),
                Fault::TimeoutLost | Fault::TimeoutApplied => PluginError::HostCallTimeout {
                    method: method.to_owned(),
                    timeout: std::time::Duration::from_secs(5),
                },
                _ => refused("store write failed".to_owned(), -32603),
            }
        };
        let applies = matches!(fault, None | Some(Fault::TimeoutApplied));
        match method {
            "surface.meta.get" => {
                let surface = surface_of(&params, "surface_id");
                let key = params["key"].as_str().expect("key");
                match fault {
                    Some(Fault::NullRead) => Ok(json!({ "value": null })),
                    Some(Fault::NumberRead) => Ok(json!({ "value": 12 })),
                    Some(f) => Err(fail(f)),
                    None => Ok(json!({ "value": self.meta_of(surface, key) })),
                }
            }
            "surface.meta.set" | "surface.meta.unset" => {
                let surface = surface_of(&params, "surface_id");
                let key = params["key"].as_str().expect("key");
                if applies {
                    if method == "surface.meta.set" {
                        let value = params["value"].as_str().expect("string value");
                        self.put(surface, key, value);
                    } else {
                        self.remove(surface, key);
                    }
                }
                fault.map_or(Ok(json!({})), |f| Err(fail(f)))
            }
            "terminal.set_state" => {
                let surface = surface_of(&params, "surface");
                let state = params["state"].as_str().expect("state");
                assert!(
                    ["idle", "active", "needs_input"].contains(&state),
                    "the host refuses state {state}"
                );
                if applies {
                    self.states.borrow_mut().insert(surface, state.to_owned());
                }
                fault.map_or(Ok(json!({ "surface_id": surface })), |f| Err(fail(f)))
            }
            "surface.fire_hook" => fault.map_or(Ok(json!({ "fired": 0 })), |f| Err(fail(f))),
            "surface.completion" => fault.map_or(Ok(json!({})), |f| Err(fail(f))),
            "agent.task_turn_report" => fault.map_or(Ok(json!({})), |f| Err(fail(f))),
            other => panic!("unexpected host call {other} {params}"),
        }
    }
}

pub(crate) fn en() -> Translator {
    Translator::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("lang"), "en")
}

type Call = (String, Value);

fn get(key: &str) -> Call {
    (
        "surface.meta.get".into(),
        json!({ "surface_id": S, "key": key }),
    )
}

fn set(key: &str, value: &str) -> Call {
    (
        "surface.meta.set".into(),
        json!({ "surface_id": S, "key": key, "value": value }),
    )
}

fn unset(key: &str) -> Call {
    (
        "surface.meta.unset".into(),
        json!({ "surface_id": S, "key": key }),
    )
}

fn state(value: &str) -> Call {
    (
        "terminal.set_state".into(),
        json!({ "surface": S, "state": value }),
    )
}

fn fire(event: &str) -> Call {
    (
        "surface.fire_hook".into(),
        json!({ "surface_id": S, "event": event }),
    )
}

fn completion(kind: &str) -> Call {
    (
        "surface.completion".into(),
        json!({ "surface_id": S, "kind": kind }),
    )
}

/// 판정 순서 3–6: 세대, 보고 순번, (대화 표지), (시작 표지), 순번 확정.
fn checks(ord: i64, dialog: bool, launch: bool) -> Vec<Call> {
    let mut out = vec![get("pi-gen"), get("pi-hook-ord")];
    if dialog {
        out.push(get("pi-dialog"));
    }
    if launch {
        out.push(get("pi-launch-prompt"));
    }
    out.push(set("pi-hook-ord", &format!("{G}:{ord}")));
    out
}

fn with(mut head: Vec<Call>, tail: Vec<Call>) -> Vec<Call> {
    head.extend(tail);
    head
}

fn ord_val(ord: i64) -> String {
    format!("{G}:{ord}")
}

/// 보고 하나의 요청. `extra`의 키가 기본 키를 덮는다.
fn params(event: &str, ord: i64, extra: Value) -> Value {
    let mut p = json!({ "event": event, "surface": S, "gen": G, "ord": ord });
    for (k, v) in extra.as_object().expect("extra object") {
        p[k] = v.clone();
    }
    p
}

/// 한 시험의 호스트와 처리기 기억.
struct Rig {
    host: ModelHost,
    memory: Memory,
    tr: Translator,
}

impl Rig {
    fn new() -> Self {
        Self {
            host: ModelHost::new(),
            memory: Memory::default(),
            tr: en(),
        }
    }

    fn raw(&self, params: &Value) -> (Result<Value, IpcMethodError>, Vec<Call>) {
        let mark = self.host.mark();
        let got = handle_hook(&self.host, params, &self.tr, &self.memory);
        (got, self.host.calls_since(mark))
    }

    fn report(
        &self,
        event: &str,
        ord: i64,
        extra: Value,
    ) -> (Result<Value, IpcMethodError>, Vec<Call>) {
        self.raw(&params(event, ord, extra))
    }

    /// 성공해야 하는 보고. 응답과 그 보고의 호출을 돌려준다.
    fn ok(&self, event: &str, ord: i64, extra: Value) -> (Value, Vec<Call>) {
        let (got, calls) = self.report(event, ord, extra);
        (
            got.unwrap_or_else(|e| panic!("{event} {ord}: {} {calls:?}", e.message)),
            calls,
        )
    }

    /// 기억을 잃은 새 worker.
    fn restart(&mut self) {
        self.memory = Memory::default();
    }
}

fn resp(event: &str, failures: u64) -> Value {
    json!({ "event": event, "host_call_failures": failures })
}

fn ignored(reason: &str) -> Value {
    json!({ "ignored": reason, "host_call_failures": 0 })
}

// ---- 이벤트별 정상 경로 ----

#[test]
fn a_first_startup_without_a_launch_prompt_stores_the_session_and_writes_idle() {
    let rig = Rig::new();
    let (got, calls) = rig.ok(
        "session-start",
        1,
        json!({ "session": "sid-1", "reason": "startup" }),
    );
    assert_eq!(
        got,
        json!({ "event": "session-start", "session_stored": true, "host_call_failures": 0 })
    );
    assert_eq!(
        calls,
        with(
            checks(1, true, true),
            vec![set("pi-session-id", "sid-1"), state("idle")]
        )
    );
    assert_eq!(rig.host.meta("pi-session-id").as_deref(), Some("sid-1"));
    assert_eq!(rig.host.meta("pi-hook-ord"), Some(ord_val(1)));
    assert_eq!(rig.host.meta("pi-activity-seq"), None);
}

#[test]
fn a_turn_start_raises_the_activity_sequence_before_writing_active() {
    let rig = Rig::new();
    let (got, calls) = rig.ok("turn-start", 1, json!({}));
    assert_eq!(got, resp("turn-start", 0));
    assert_eq!(
        calls,
        with(
            checks(1, true, true),
            vec![
                get("pi-activity-seq"),
                set("pi-activity-seq", "1"),
                state("active")
            ]
        )
    );
    let (_, calls) = rig.ok("turn-start", 2, json!({}));
    assert_eq!(calls[calls.len() - 2], set("pi-activity-seq", "2"));
}

#[test]
fn an_input_wait_opens_the_dialog_and_fires_the_input_hook_and_the_attention_notice() {
    let rig = Rig::new();
    let (got, calls) = rig.ok("input-wait", 1, json!({}));
    assert_eq!(got, resp("input-wait", 0));
    assert_eq!(
        calls,
        with(
            checks(1, true, false),
            vec![
                set("pi-dialog", &format!("{G}:open")),
                state("needs_input"),
                fire("needs-input"),
                completion("needs_input"),
            ]
        )
    );
    assert_eq!(rig.host.state().as_deref(), Some("needs_input"));
    assert_eq!(rig.host.meta("pi-activity-seq"), None);
}

#[test]
fn an_input_done_without_an_open_dialog_writes_the_state_from_running() {
    for (running, want) in [
        (json!(false), "idle"),
        (json!("false"), "idle"),
        (json!(true), "active"),
        (json!("true"), "active"),
    ] {
        let rig = Rig::new();
        let (got, calls) = rig.ok("input-done", 1, json!({ "running": running }));
        assert_eq!(got, resp("input-done", 0), "{running}");
        assert_eq!(
            calls,
            with(checks(1, true, true), vec![state(want)]),
            "{running}"
        );
        assert_eq!(rig.host.meta("pi-activity-seq"), None, "{running}");
    }
}

#[test]
fn a_settled_turn_writes_idle_fires_the_idle_hook_and_the_completion_notice_either_way_of_aborted()
{
    for (aborted, flag) in [
        (json!(false), false),
        (json!("false"), false),
        (json!(true), true),
        (json!("true"), true),
    ] {
        let rig = Rig::new();
        let (got, calls) = rig.ok("settled", 1, json!({ "aborted": aborted }));
        assert_eq!(
            got,
            json!({ "event": "settled", "aborted": flag, "host_call_failures": 0 }),
            "{aborted}"
        );
        assert_eq!(
            calls,
            with(
                checks(1, true, false),
                vec![state("idle"), fire("pi-idle"), completion("completion")]
            ),
            "{aborted}"
        );
    }
}

#[test]
fn a_quit_writes_idle_clears_the_session_dialog_and_launch_marks_and_reports_the_turn_end() {
    let rig = Rig::new();
    rig.host.put(S, "pi-session-id", "sid-1");
    rig.host.put(S, "pi-dialog", &format!("{G}:open"));
    rig.host.put(S, "pi-launch-prompt", G);
    let (got, calls) = rig.ok("session-end", 1, json!({ "reason": "quit" }));
    assert_eq!(got, resp("session-end", 0));
    assert_eq!(
        calls,
        with(
            checks(1, false, false),
            vec![
                state("idle"),
                unset("pi-session-id"),
                unset("pi-dialog"),
                unset("pi-launch-prompt"),
                fire("pi-idle"),
                completion("completion"),
            ]
        )
    );
    for key in ["pi-session-id", "pi-dialog", "pi-launch-prompt"] {
        assert_eq!(rig.host.meta(key), None, "{key}");
    }
    assert_eq!(rig.host.state().as_deref(), Some("idle"));
}

#[test]
fn a_session_switch_with_no_open_dialog_only_consumes_the_order() {
    for reason in ["reload", "new", "resume", "fork"] {
        let rig = Rig::new();
        rig.host.put(S, "pi-session-id", "sid-1");
        let (got, calls) = rig.ok("session-end", 1, json!({ "reason": reason }));
        assert_eq!(got, ignored("session_switch"), "{reason}");
        assert_eq!(calls, checks(1, true, false), "{reason}");
        assert_eq!(rig.host.meta("pi-session-id").as_deref(), Some("sid-1"));
        assert_eq!(rig.host.state(), None, "{reason}");
    }
}

#[test]
fn the_fired_events_are_the_fixed_names_of_the_manifest_and_the_completion_group() {
    let events = crate::notify::HOOK_EVENTS;
    assert_eq!(events.idle, "pi-idle");
    assert_eq!(events.input, "needs-input");
    let rig = Rig::new();
    let (_, a) = rig.ok("input-wait", 1, json!({}));
    let (_, b) = rig.ok("input-done", 2, json!({ "running": false }));
    rig.ok("turn-start", 3, json!({}));
    let (_, c) = rig.ok("settled", 4, json!({ "aborted": false }));
    let fired: Vec<Value> = [a, b, c]
        .concat()
        .into_iter()
        .filter(|c| c.0 == "surface.fire_hook")
        .map(|c| c.1["event"].clone())
        .collect();
    assert_eq!(fired, vec![json!("needs-input"), json!("pi-idle")]);
}

#[test]
fn context_and_unknown_keys_do_not_change_the_calls() {
    let plain = Rig::new();
    let (a, calls_a) = plain.ok("settled", 1, json!({ "aborted": false }));
    let noisy = Rig::new();
    let (b, calls_b) = noisy.ok(
        "settled",
        1,
        json!({ "aborted": false, "_tasty_context": { "caller": 3 }, "extra": "x", "session": 5 }),
    );
    assert_eq!(a, b);
    assert_eq!(calls_a, calls_b);
}

// ---- 입력 검증 ----

fn refused(rig: &Rig, params: Value, message: &str) {
    let (got, calls) = rig.raw(&params);
    let err = got.expect_err("refused");
    assert_eq!(err.code, -32602, "{params}");
    assert_eq!(
        err.message,
        format!("invalid params: {message}"),
        "{params}"
    );
    assert!(calls.is_empty(), "{params}: {calls:?}");
}

#[test]
fn the_order_must_be_an_integer_from_one_to_the_i64_maximum() {
    let rig = Rig::new();
    let bad = |raw: Value| {
        let mut p = params("turn-start", 1, json!({}));
        p["ord"] = raw.clone();
        p
    };
    for raw in [
        json!(0),
        json!(-1),
        json!(9_223_372_036_854_775_808u64),
        json!(1.5),
        json!("3"),
        json!(true),
    ] {
        refused(
            &rig,
            bad(raw.clone()),
            &format!("Invalid 'ord' value: {raw}. Use an integer from 1 to 9223372036854775807."),
        );
    }
    let mut p = params("turn-start", 1, json!({}));
    p.as_object_mut().unwrap().remove("ord");
    refused(&rig, p, "Missing required 'ord' parameter");
    refused(&rig, bad(Value::Null), "Missing required 'ord' parameter");
    // 범위의 양 끝은 받는다.
    for ord in [1, i64::MAX] {
        let rig = Rig::new();
        let (got, calls) = rig.report("input-done", ord, json!({ "running": true }));
        assert_eq!(got.expect("accepted"), resp("input-done", 0));
        assert_eq!(calls[calls.len() - 2], set("pi-hook-ord", &ord_val(ord)));
    }
}

#[test]
fn the_event_the_target_and_the_fields_each_event_needs_are_checked_before_any_call() {
    let rig = Rig::new();
    let events = "Use session-start, turn-start, input-wait, input-done, settled or session-end.";
    let mut no_event = params("turn-start", 1, json!({}));
    no_event.as_object_mut().unwrap().remove("event");
    refused(&rig, no_event, "Missing required 'event' parameter");
    for raw in [json!("start"), json!("Settled"), json!(3)] {
        refused(
            &rig,
            params("turn-start", 1, json!({ "event": raw.clone() })),
            &format!("Invalid 'event' value: {raw}. {events}"),
        );
    }
    let mut no_surface = params("turn-start", 1, json!({}));
    no_surface.as_object_mut().unwrap().remove("surface");
    refused(
        &rig,
        no_surface,
        "Missing required 'surface' (or 'surface_id') parameter",
    );
    refused(
        &rig,
        params("turn-start", 1, json!({ "surface": 4_294_967_296u64 })),
        "Invalid 'surface' value: 4294967296. Use an unsigned integer that fits in 32 bits. Larger values are rejected to avoid selecting a different target.",
    );
    refused(
        &rig,
        params("turn-start", 1, json!({ "surface_id": 8 })),
        "'surface' and 'surface_id' select different targets (surface=7, surface_id=8). Specify one field, or use the same value in both.",
    );
    // session-start: 세션 id와 시작 이유.
    refused(
        &rig,
        params("session-start", 1, json!({ "reason": "startup" })),
        "Missing required 'session' parameter",
    );
    refused(
        &rig,
        params(
            "session-start",
            1,
            json!({ "reason": "startup", "session": null }),
        ),
        "Missing required 'session' parameter",
    );
    for raw in [json!(5), json!(true)] {
        refused(
            &rig,
            params(
                "session-start",
                1,
                json!({ "reason": "startup", "session": raw.clone() }),
            ),
            &format!("Invalid 'session' value: {raw}. Use a string."),
        );
    }
    refused(
        &rig,
        params("session-start", 1, json!({ "session": "s" })),
        "Missing required 'reason' parameter",
    );
    for raw in [json!("quit"), json!("Startup"), json!(1)] {
        refused(
            &rig,
            params(
                "session-start",
                1,
                json!({ "session": "s", "reason": raw.clone() }),
            ),
            &format!(
                "Invalid 'reason' value: {raw}. Use one of: startup, reload, new, resume, fork."
            ),
        );
    }
    for raw in [json!("startup"), json!("exit")] {
        refused(
            &rig,
            params("session-end", 1, json!({ "reason": raw.clone() })),
            &format!("Invalid 'reason' value: {raw}. Use one of: quit, reload, new, resume, fork."),
        );
    }
    refused(
        &rig,
        params("session-end", 1, json!({})),
        "Missing required 'reason' parameter",
    );
    // input-done·settled의 bool.
    for (event, key) in [("input-done", "running"), ("settled", "aborted")] {
        for raw in [json!("yes"), json!(1), json!("TRUE")] {
            refused(
                &rig,
                params(event, 1, json!({ key: raw.clone() })),
                &format!("Invalid '{key}' value: {raw}. Use true or false."),
            );
        }
        for extra in [json!({}), json!({ key: null })] {
            refused(
                &rig,
                params(event, 1, extra),
                &format!("Missing required '{key}' parameter"),
            );
        }
    }
    // 잘못된 세대와 잘못된 순번이 함께 오면 입력 오류다.
    refused(
        &rig,
        params("turn-start", 0, json!({ "gen": "x" })),
        "Invalid 'ord' value: 0. Use an integer from 1 to 9223372036854775807.",
    );
}

// ---- 세대 ----

#[test]
fn a_report_without_a_well_formed_generation_is_ignored_without_any_call() {
    let rig = Rig::new();
    let mut missing = params("settled", 1, json!({ "aborted": false }));
    missing.as_object_mut().unwrap().remove("gen");
    let mut cases = vec![missing];
    for raw in [
        json!("0123456789abcde"),
        json!("0123456789abcdef0"),
        json!("0123456789ABCDEF"),
        json!("0123456789abcdeg"),
        json!(1234),
        Value::Null,
    ] {
        cases.push(params(
            "settled",
            1,
            json!({ "aborted": false, "gen": raw }),
        ));
    }
    for p in cases {
        let (got, calls) = rig.raw(&p);
        assert_eq!(got.expect("ignored"), ignored("no_generation"), "{p}");
        assert!(calls.is_empty(), "{p}");
    }
}

#[test]
fn a_report_of_another_generation_stops_after_reading_the_generation() {
    for stored in [Some(OTHER_G), None, Some("12")] {
        let rig = Rig::new();
        match stored {
            Some(v) => rig.host.put(S, "pi-gen", v),
            None => rig.host.remove(S, "pi-gen"),
        }
        let (got, calls) = rig.report("settled", 1, json!({ "aborted": false }));
        assert_eq!(
            got.expect("ignored"),
            ignored("stale_generation"),
            "{stored:?}"
        );
        assert_eq!(calls, vec![get("pi-gen")], "{stored:?}");
        assert_eq!(rig.host.state(), None);
    }
    // 숫자로 저장된 세대(문자열이 아님)도 다른 세대다. 조회 한 번으로 끝난다.
    let rig = Rig::new();
    rig.host
        .fault("surface.meta.get", Some("pi-gen"), Fault::NumberRead);
    let (got, calls) = rig.report("settled", 1, json!({ "aborted": false }));
    assert_eq!(got.expect("ignored"), ignored("stale_generation"));
    assert_eq!(calls, vec![get("pi-gen")]);
    assert_eq!(rig.host.state(), None);
    assert!(rig.host.take_unconsumed().is_empty());
}

/// 닫힌 surface의 세대 조회는 호스트의 공용 거절이고(GUI·headless 공통), 늦은 보고는 그 거절을 그대로 돌려준다.
/// 대조: 열린 surface에 세대 키가 없으면(값 없음) 다른 세대로 끝난다.
#[test]
fn a_late_report_for_a_closed_surface_passes_the_refusal_and_a_missing_generation_ends_it() {
    let rig = Rig::new();
    rig.host
        .fault("surface.meta.get", Some("pi-gen"), Fault::Gone);
    let (got, calls) = rig.report("settled", 1, json!({ "aborted": false }));
    let err = got.expect_err("refusal passes through");
    assert_eq!(err.code, -32602);
    assert_eq!(
        err.message,
        format!(
            "host call 'call#1' failed: {}",
            unowned_target_message("surface", S.into(), "surface.meta.get")
        )
    );
    assert_eq!(calls, vec![get("pi-gen")]);
    assert_eq!(rig.host.state(), None);

    let rig = Rig::new();
    rig.host.remove(S, "pi-gen");
    let (got, calls) = rig.report("settled", 1, json!({ "aborted": false }));
    assert_eq!(
        got.expect("null is not an error"),
        ignored("stale_generation")
    );
    assert_eq!(calls, vec![get("pi-gen")]);
}

// ---- 보고 순번 ----

#[test]
fn a_report_not_above_the_stored_order_of_this_generation_is_ignored() {
    for ord in [5, 4] {
        let rig = Rig::new();
        rig.host.put(S, "pi-hook-ord", &ord_val(5));
        let (got, calls) = rig.report("settled", ord, json!({ "aborted": false }));
        assert_eq!(got.expect("ignored"), ignored("stale_order"), "{ord}");
        assert_eq!(calls, vec![get("pi-gen"), get("pi-hook-ord")], "{ord}");
    }
    let rig = Rig::new();
    rig.host.put(S, "pi-hook-ord", &ord_val(5));
    let (_, calls) = rig.ok("settled", 6, json!({ "aborted": false }));
    assert_eq!(calls[3], set("pi-hook-ord", &ord_val(6)));
    assert_eq!(rig.host.state().as_deref(), Some("idle"));

    let rig = Rig::new();
    rig.host.put(S, "pi-hook-ord", &ord_val(i64::MAX));
    let (got, _) = rig.report("settled", i64::MAX, json!({ "aborted": false }));
    assert_eq!(got.expect("ignored"), ignored("stale_order"));
}

#[test]
fn a_stored_order_of_another_generation_or_out_of_range_counts_as_none() {
    for stored in [
        format!("{OTHER_G}:9"),
        format!("{OTHER_G}:9223372036854775807"),
        G.to_owned(),
        format!("{G}:x"),
        format!("{G}:-1"),
        format!("{G}:0"),
        format!("{G}:9223372036854775808"),
        format!("{G}:18446744073709551615"),
    ] {
        let rig = Rig::new();
        rig.host.put(S, "pi-hook-ord", &stored);
        let (got, calls) = rig.report("settled", 1, json!({ "aborted": false }));
        assert_eq!(
            got.expect("applied"),
            json!({ "event": "settled", "aborted": false, "host_call_failures": 0 }),
            "{stored}"
        );
        assert_eq!(calls[3], set("pi-hook-ord", &ord_val(1)), "{stored}");
        assert_eq!(rig.host.meta("pi-hook-ord"), Some(ord_val(1)), "{stored}");
    }
}

#[test]
fn two_surfaces_with_the_same_generation_and_order_are_judged_apart() {
    let rig = Rig::new();
    rig.host.put(9, "pi-gen", G);
    rig.ok("settled", 3, json!({ "aborted": false }));
    let mut p = params("settled", 3, json!({ "aborted": false }));
    p["surface"] = json!(9);
    let (got, calls) = rig.raw(&p);
    assert_eq!(
        got.expect("applied"),
        json!({ "event": "settled", "aborted": false, "host_call_failures": 0 })
    );
    assert_eq!(
        calls[3],
        (
            "surface.meta.set".to_owned(),
            json!({ "surface_id": 9, "key": "pi-hook-ord", "value": ord_val(3) })
        )
    );
}

#[test]
fn a_late_input_done_after_a_settled_turn_is_ignored_and_a_newer_one_applies() {
    let rig = Rig::new();
    rig.ok("settled", 3, json!({ "aborted": false }));
    assert_eq!(rig.host.state().as_deref(), Some("idle"));
    let (got, calls) = rig.report("input-done", 2, json!({ "running": true }));
    assert_eq!(got.expect("ignored"), ignored("stale_order"));
    assert_eq!(calls.len(), 2);
    assert_eq!(rig.host.state().as_deref(), Some("idle"));
    rig.ok("input-done", 4, json!({ "running": true }));
    assert_eq!(rig.host.state().as_deref(), Some("active"));
}

#[test]
fn a_refused_order_write_applies_nothing_and_a_refused_state_write_still_consumes_the_order() {
    let rig = Rig::new();
    rig.host.put(S, "pi-hook-ord", &ord_val(1));
    rig.host
        .fault("surface.meta.set", Some("pi-hook-ord"), Fault::Refused);
    let (got, calls) = rig.report("settled", 3, json!({ "aborted": false }));
    let err = got.expect_err("order write refused");
    assert_eq!(
        (err.code, err.message.as_str()),
        (-32603, "host call 'call#4' failed: store write failed")
    );
    assert_eq!(calls, checks(3, true, false));
    assert_eq!(rig.host.meta("pi-hook-ord"), Some(ord_val(1)));
    assert_eq!(rig.host.state(), None);
    assert!(rig.host.take_unconsumed().is_empty());
    // 저장 순번 1과 비교해 적용된다.
    rig.ok("input-done", 2, json!({ "running": true }));
    assert_eq!(rig.host.state().as_deref(), Some("active"));

    let rig = Rig::new();
    rig.host.fault("terminal.set_state", None, Fault::Refused);
    let (got, calls) = rig.report("turn-start", 3, json!({}));
    assert_eq!(got.expect_err("state write refused").code, -32603);
    assert_eq!(
        calls,
        with(
            checks(3, true, true),
            vec![
                get("pi-activity-seq"),
                set("pi-activity-seq", "1"),
                state("active")
            ]
        )
    );
    let (got, calls) = rig.report("turn-start", 3, json!({}));
    assert_eq!(got.expect("ignored"), ignored("stale_order"));
    assert_eq!(calls.len(), 2);
    assert_eq!(rig.host.meta("pi-activity-seq").as_deref(), Some("1"));
}

#[test]
fn the_worker_keeps_the_order_floor_through_a_null_read_and_an_unknown_write_result() {
    // (가) 같은 worker: 성공 null 조회에도 하한 3.
    let mut rig = Rig::new();
    rig.ok("turn-start", 3, json!({}));
    rig.host
        .fault("surface.meta.get", Some("pi-hook-ord"), Fault::NullRead);
    let (got, calls) = rig.report("input-done", 2, json!({ "running": true }));
    assert_eq!(got.expect("ignored"), ignored("stale_order"));
    assert_eq!(calls.len(), 2);
    // (나) 새 worker는 같은 입력을 적용한다(보장 밖).
    rig.restart();
    rig.host
        .fault("surface.meta.get", Some("pi-hook-ord"), Fault::NullRead);
    let (got, _) = rig.report("input-done", 2, json!({ "running": true }));
    assert_eq!(got.expect("applied"), resp("input-done", 0));

    // (다) 결과 불명 쓰기는 반영 여부와 무관하게 하한을 올린다.
    for fault in [Fault::TimeoutLost, Fault::TimeoutApplied] {
        for null in [false, true] {
            let rig = Rig::new();
            rig.host.put(S, "pi-hook-ord", &ord_val(1));
            rig.host
                .fault("surface.meta.set", Some("pi-hook-ord"), fault);
            let (got, calls) = rig.report("settled", 3, json!({ "aborted": false }));
            let err = got.expect_err("unknown result");
            assert_eq!(
                (err.code, err.message.as_str()),
                (-32000, "host call 'surface.meta.set' timed out after 5s")
            );
            assert_eq!(calls, checks(3, true, false));
            assert_eq!(rig.host.state(), None);
            let stored = if fault == Fault::TimeoutApplied { 3 } else { 1 };
            assert_eq!(rig.host.meta("pi-hook-ord"), Some(ord_val(stored)));
            if null {
                rig.host
                    .fault("surface.meta.get", Some("pi-hook-ord"), Fault::NullRead);
            }
            let (got, _) = rig.report("input-done", 2, json!({ "running": true }));
            assert_eq!(
                got.expect("ignored"),
                ignored("stale_order"),
                "{fault:?} {null}"
            );
            assert_eq!(rig.host.state(), None);
        }
    }
    // (라) 확정 거절은 하한을 올리지 않는다.
    let rig = Rig::new();
    rig.host.put(S, "pi-hook-ord", &ord_val(1));
    rig.host
        .fault("surface.meta.set", Some("pi-hook-ord"), Fault::Refused);
    rig.report("settled", 3, json!({ "aborted": false }))
        .0
        .expect_err("refused");
    rig.ok("input-done", 2, json!({ "running": true }));
    assert_eq!(rig.host.state().as_deref(), Some("active"));
    // (마) 새 worker는 저장값이 정한다.
    for (stored, applied) in [(3, false), (1, true)] {
        let rig = Rig::new();
        rig.host.put(S, "pi-hook-ord", &ord_val(stored));
        let (got, _) = rig.report("input-done", 2, json!({ "running": true }));
        let got = got.expect("answer");
        assert_eq!(got == ignored("stale_order"), !applied, "{stored}");
    }
}

#[test]
fn the_floor_survives_session_switches_and_is_kept_per_surface_and_generation() {
    let rig = Rig::new();
    let stale_after_null_read = |event: &str, ord: i64, extra: Value| {
        rig.host
            .fault("surface.meta.get", Some("pi-hook-ord"), Fault::NullRead);
        let (got, calls) = rig.report(event, ord, extra);
        assert_eq!(
            got.expect("ignored"),
            ignored("stale_order"),
            "{event} {ord}"
        );
        assert_eq!(
            calls,
            vec![get("pi-gen"), get("pi-hook-ord")],
            "{event} {ord}"
        );
    };
    let new_start = json!({ "session": "b", "reason": "new" });
    assert_eq!(
        rig.ok("session-end", 10, json!({ "reason": "new" })).0,
        ignored("session_switch")
    );
    stale_after_null_read("turn-start", 9, json!({}));
    rig.ok("session-start", 11, new_start.clone());
    stale_after_null_read("session-start", 11, new_start);
    assert_eq!(rig.host.meta("pi-activity-seq"), None);
    // quit 뒤 같은 세대의 더 큰 순번은 받는다.
    rig.ok("session-end", 12, json!({ "reason": "quit" }));
    let (got, _) = rig.ok("input-done", 13, json!({ "running": false }));
    assert_eq!(got, resp("input-done", 0));
    // 새 세대의 첫 순번은 이전 세대의 하한과 무관하다.
    rig.host.put(S, "pi-gen", OTHER_G);
    let p = params("turn-start", 1, json!({ "gen": OTHER_G }));
    let (got, calls) = rig.raw(&p);
    assert_eq!(got.expect("applied"), resp("turn-start", 0));
    assert_eq!(calls[4], set("pi-hook-ord", &format!("{OTHER_G}:1")));
    // 다른 세대와 큰 순번이면 세대 조회 한 번으로 끝난다.
    let (got, calls) = rig.report("turn-start", 1000, json!({}));
    assert_eq!(got.expect("ignored"), ignored("stale_generation"));
    assert_eq!(calls, vec![get("pi-gen")]);
}

// ---- 순번 확정 전 조회 ----

#[test]
fn a_failed_dialog_or_launch_read_returns_the_error_before_the_order_is_consumed() {
    let cases: [(&str, Value, &str); 6] = [
        ("turn-start", json!({}), "pi-dialog"),
        ("turn-start", json!({}), "pi-launch-prompt"),
        (
            "input-done",
            json!({ "running": false }),
            "pi-launch-prompt",
        ),
        ("input-wait", json!({}), "pi-dialog"),
        ("settled", json!({ "aborted": false }), "pi-dialog"),
        (
            "session-start",
            json!({ "session": "s", "reason": "startup" }),
            "pi-launch-prompt",
        ),
    ];
    for (event, extra, key) in cases {
        let rig = Rig::new();
        rig.host
            .fault("surface.meta.get", Some(key), Fault::Refused);
        let (got, calls) = rig.report(event, 1, extra.clone());
        let mut want = vec![get("pi-gen"), get("pi-hook-ord"), get("pi-dialog")];
        if key == "pi-launch-prompt" {
            want.push(get("pi-launch-prompt"));
        }
        let err = got.expect_err("read error");
        assert_eq!(
            (err.code, err.message.as_str()),
            (
                -32603,
                format!("host call 'call#{}' failed: store write failed", want.len()).as_str()
            ),
            "{event} {key}"
        );
        assert_eq!(calls, want, "{event} {key}");
        assert_eq!(rig.host.meta("pi-hook-ord"), None);
        assert_eq!(rig.host.state(), None);
        // 같은 순번을 다시 보내면 적용된다.
        rig.ok(event, 1, extra);
        assert_eq!(
            rig.host.meta("pi-hook-ord"),
            Some(ord_val(1)),
            "{event} {key}"
        );
    }
    // session-end{reload}도 대화 표지를 읽는다.
    let rig = Rig::new();
    rig.host
        .fault("surface.meta.get", Some("pi-dialog"), Fault::Refused);
    let (got, _) = rig.report("session-end", 1, json!({ "reason": "reload" }));
    assert!(got.is_err());
    assert_eq!(rig.host.meta("pi-hook-ord"), None);
}

#[test]
fn a_quit_and_a_non_startup_start_do_not_read_the_dialog_mark() {
    for (event, extra) in [
        ("session-end", json!({ "reason": "quit" })),
        (
            "session-start",
            json!({ "session": "s", "reason": "resume" }),
        ),
    ] {
        let rig = Rig::new();
        rig.host
            .fault("surface.meta.get", Some("pi-dialog"), Fault::Refused);
        rig.host
            .fault("surface.meta.get", Some("pi-launch-prompt"), Fault::Refused);
        let (got, calls) = rig.ok(event, 1, extra);
        assert_eq!(got["host_call_failures"], json!(0), "{event}");
        assert!(!calls.contains(&get("pi-dialog")), "{event}");
        assert_eq!(rig.host.take_unconsumed().len(), 2, "{event}");
    }
}

#[test]
fn a_null_read_does_not_overturn_marks_this_worker_knows_but_a_new_worker_cannot_tell() {
    // (다) 같은 worker: spawn이 시작 표지를 쓴 뒤 시작 표지 조회가 성공 null.
    let rig = Rig::new();
    rig.host.put(S, "pi-launch-prompt", G);
    rig.memory.launch_prompt_written(S, G);
    rig.host.fault(
        "surface.meta.get",
        Some("pi-launch-prompt"),
        Fault::NullRead,
    );
    let (_, calls) = rig.ok(
        "session-start",
        1,
        json!({ "session": "s", "reason": "startup" }),
    );
    assert!(
        !calls.iter().any(|c| c.0 == "terminal.set_state"),
        "{calls:?}"
    );
    // (라) 새 worker는 null을 표지 없음으로 읽는다(보장 밖).
    let mut rig2 = Rig::new();
    rig2.host.put(S, "pi-launch-prompt", G);
    rig2.restart();
    rig2.host.fault(
        "surface.meta.get",
        Some("pi-launch-prompt"),
        Fault::NullRead,
    );
    let (_, calls) = rig2.ok(
        "session-start",
        1,
        json!({ "session": "s", "reason": "startup" }),
    );
    assert_eq!(calls.last(), Some(&state("idle")));

    // (다) 같은 worker: 대화를 연 뒤 대화 표지 조회가 성공 null이면 대기를 유지한다.
    let rig = Rig::new();
    rig.ok("input-wait", 1, json!({}));
    rig.host
        .fault("surface.meta.get", Some("pi-dialog"), Fault::NullRead);
    let (_, calls) = rig.ok("settled", 2, json!({ "aborted": false }));
    assert_eq!(
        calls,
        with(
            checks(2, true, false),
            vec![
                set("pi-dialog", &format!("{G}:settled")),
                state("needs_input")
            ]
        )
    );
    // (라) 새 worker는 이른 완료를 낸다(보장 밖).
    let mut rig = rig;
    rig.restart();
    rig.host.put(S, "pi-dialog", &format!("{G}:open"));
    rig.host
        .fault("surface.meta.get", Some("pi-dialog"), Fault::NullRead);
    let (_, calls) = rig.ok("settled", 3, json!({ "aborted": false }));
    assert!(calls.contains(&fire("pi-idle")));
}

// ---- 시작 표지 ----

fn startup(rig: &Rig, ord: i64) -> Vec<Call> {
    rig.ok(
        "session-start",
        ord,
        json!({ "session": "s", "reason": "startup" }),
    )
    .1
}

#[test]
fn the_first_startup_report_writes_idle_only_without_a_marker_of_this_generation() {
    // (가) 표지가 이 세대면 상태를 쓰지 않고 표지를 둔다.
    let rig = Rig::new();
    rig.host.put(S, "pi-launch-prompt", G);
    let calls = startup(&rig, 1);
    assert_eq!(
        calls,
        with(checks(1, true, true), vec![set("pi-session-id", "s")])
    );
    assert_eq!(rig.host.meta("pi-launch-prompt").as_deref(), Some(G));
    // (나)(다) 표지가 없거나 다른 세대면 idle 하나. 발화·완료·활동 없음.
    for marker in [None, Some(OTHER_G)] {
        let rig = Rig::new();
        if let Some(m) = marker {
            rig.host.put(S, "pi-launch-prompt", m);
        }
        let calls = startup(&rig, 1);
        assert_eq!(
            calls,
            with(
                checks(1, true, true),
                vec![set("pi-session-id", "s"), state("idle")]
            ),
            "{marker:?}"
        );
        assert_eq!(rig.host.meta("pi-activity-seq"), None);
    }
    // 처음 받는 보고면 순번이 1이 아니어도 첫 보고다(앞선 보고가 전달되지 않은 경우).
    let rig = Rig::new();
    let calls = startup(&rig, 8);
    assert_eq!(
        calls,
        with(
            checks(8, true, true),
            vec![set("pi-session-id", "s"), state("idle")]
        )
    );
    // (라) 앞선 보고가 있으면 표지와 무관하게 상태를 쓰지 않는다.
    let rig = Rig::new();
    rig.ok("input-wait", 1, json!({}));
    let calls = startup(&rig, 2);
    assert!(!calls.iter().any(|c| c.0 == "terminal.set_state"));
    assert_eq!(rig.host.state().as_deref(), Some("needs_input"));
    // (마) startup이 아니면 표지를 읽지 않고 상태를 쓰지 않는다.
    for reason in ["reload", "new", "resume", "fork"] {
        let rig = Rig::new();
        let (_, calls) = rig.ok(
            "session-start",
            1,
            json!({ "session": "s", "reason": reason }),
        );
        assert_eq!(
            calls,
            with(checks(1, false, false), vec![set("pi-session-id", "s")]),
            "{reason}"
        );
    }
}

#[test]
fn the_first_turn_consumes_the_marker_and_until_then_a_closed_dialog_reads_as_active() {
    // (바) 첫 turn-start가 표지를 지운다.
    let rig = Rig::new();
    rig.host.put(S, "pi-launch-prompt", G);
    let (_, calls) = rig.ok("turn-start", 1, json!({}));
    assert_eq!(
        calls,
        with(
            checks(1, true, true),
            vec![
                get("pi-activity-seq"),
                set("pi-activity-seq", "1"),
                state("active"),
                unset("pi-launch-prompt"),
            ]
        )
    );
    assert_eq!(rig.host.meta("pi-launch-prompt"), None);
    // 삭제가 실패해도 같은 worker는 소비된 것으로 본다.
    let rig = Rig::new();
    rig.host.put(S, "pi-launch-prompt", G);
    rig.memory.launch_prompt_written(S, G);
    rig.host.fault(
        "surface.meta.unset",
        Some("pi-launch-prompt"),
        Fault::Refused,
    );
    let (got, _) = rig.ok("turn-start", 1, json!({}));
    assert_eq!(got, resp("turn-start", 1));
    assert_eq!(rig.host.meta("pi-launch-prompt").as_deref(), Some(G));
    rig.ok("settled", 2, json!({ "aborted": false }));
    let (_, calls) = rig.ok("input-done", 3, json!({ "running": false }));
    assert_eq!(calls.last(), Some(&state("idle")));

    // (사) 프롬프트 있는 자식의 input-wait → input-done{false} → startup: 끝까지 active.
    let rig = Rig::new();
    rig.host.put(S, "pi-launch-prompt", G);
    rig.ok("input-wait", 1, json!({}));
    let (_, calls) = rig.ok("input-done", 2, json!({ "running": false }));
    assert_eq!(calls.last(), Some(&state("active")));
    let calls = startup(&rig, 3);
    assert!(!calls.iter().any(|c| c.0 == "terminal.set_state"));
    assert_eq!(rig.host.state().as_deref(), Some("active"));
    // (아) 프롬프트 없는 자식의 turn-start → startup: active.
    let rig = Rig::new();
    rig.ok("turn-start", 1, json!({}));
    let calls = startup(&rig, 2);
    assert!(!calls.iter().any(|c| c.0 == "terminal.set_state"));
    assert_eq!(rig.host.state().as_deref(), Some("active"));
    // (자) 표지가 남은 동안의 닫힘은 active, 첫 턴 뒤에는 idle.
    let rig = Rig::new();
    rig.host.put(S, "pi-launch-prompt", G);
    let (_, calls) = rig.ok("input-done", 1, json!({ "running": false }));
    assert_eq!(calls.last(), Some(&state("active")));
    rig.ok("turn-start", 2, json!({}));
    rig.ok("settled", 3, json!({ "aborted": false }));
    let (_, calls) = rig.ok("input-done", 4, json!({ "running": false }));
    assert_eq!(calls.last(), Some(&state("idle")));
    // (차) 첫 턴 없이 quit하면 표지를 지운다.
    let rig = Rig::new();
    rig.host.put(S, "pi-launch-prompt", G);
    let (_, calls) = rig.ok("session-end", 1, json!({ "reason": "quit" }));
    assert!(calls.contains(&unset("pi-launch-prompt")));
    assert_eq!(rig.host.meta("pi-launch-prompt"), None);
}

// ---- 활동 순번 ----

#[test]
fn the_next_activity_sequence_starts_at_one_and_saturates_at_the_cap() {
    for (stored, next) in [
        (None, "1"),
        (Some("7"), "8"),
        (Some(" 7 "), "8"),
        (Some("abc"), "1"),
        (Some("-1"), "1"),
        (Some("9223372036854775805"), SEQ_CAP),
        (Some(SEQ_CAP), SEQ_CAP),
        (Some("9223372036854775807"), SEQ_CAP),
        (Some("18446744073709551615"), SEQ_CAP),
    ] {
        let rig = Rig::new();
        if let Some(v) = stored {
            rig.host.put(S, "pi-activity-seq", v);
        }
        let (got, calls) = rig.ok("turn-start", 1, json!({}));
        assert_eq!(got, resp("turn-start", 0), "{stored:?}");
        assert_eq!(
            calls,
            with(
                checks(1, true, true),
                vec![
                    get("pi-activity-seq"),
                    set("pi-activity-seq", next),
                    state("active")
                ]
            ),
            "{stored:?}"
        );
    }
}

#[test]
fn a_failed_sequence_read_skips_the_write_and_a_failed_write_is_counted() {
    let rig = Rig::new();
    rig.host.put(S, "pi-activity-seq", "4");
    rig.host
        .fault("surface.meta.get", Some("pi-activity-seq"), Fault::Refused);
    let (got, calls) = rig.ok("turn-start", 1, json!({}));
    assert_eq!(got, resp("turn-start", 1));
    assert_eq!(
        calls,
        with(
            checks(1, true, true),
            vec![get("pi-activity-seq"), state("active")]
        )
    );
    assert_eq!(rig.host.meta("pi-activity-seq").as_deref(), Some("4"));

    let rig = Rig::new();
    rig.host
        .fault("surface.meta.set", Some("pi-activity-seq"), Fault::Refused);
    let (got, calls) = rig.ok("turn-start", 1, json!({}));
    assert_eq!(got, resp("turn-start", 1));
    assert_eq!(calls.last(), Some(&state("active")));
}

/// 상한 근처 활동 순번에서 spawn·tell이 거는 훅 명령의 정확한 문턱.
#[test]
fn spawn_and_tell_arm_with_a_threshold_cut_at_the_cap() {
    use crate::start_tests::ScriptHost;
    for stored in ["9223372036854775807", "18446744073709551615"] {
        let host = ScriptHost::default()
            .reply("surface.meta.get", json!({ "value": stored }))
            .live_hooks(vec![]);
        crate::notify::arm_spawn(&host, 1, S);
        let hooks = host.hooks();
        assert_eq!(
            hooks,
            cap_hooks("spawn", "idle", "9223372036854775807", arm_in(&hooks)),
            "spawn {stored}"
        );
        for (st, want) in [
            ("idle", "9223372036854775807"),
            ("active", SEQ_CAP),
            ("needs_input", SEQ_CAP),
        ] {
            let host = ScriptHost::default()
                .reply("surface.meta.get", json!({ "value": stored }))
                .reply("terminal.state", json!({ "state": st }))
                .reply("terminal.tell", json!({ "sent": true, "surface_id": S }))
                .live_hooks(vec![]);
            crate::notify::handle_tell(
                &host,
                &json!({ "surface": S, "message": "m", "caller_surface": 1 }),
                &en(),
                &Memory::default(),
            )
            .expect("tell");
            let hooks = host.hooks();
            let idle = if st == "idle" { "idle" } else { "idle-twice" };
            assert_eq!(
                hooks,
                cap_hooks("tell", idle, want, arm_in(&hooks)),
                "tell {st} {stored}"
            );
        }
    }
}

/// 부모 1이 대상 S에 건 완료 훅 셋 전체(호스트 이벤트, 명령, once, 훅 id).
fn cap_hooks(command: &str, idle: &str, done_from: &str, arm: u64) -> Vec<Value> {
    [
        ("pi-idle", idle),
        ("needs-input", "input"),
        ("process-exit", "exit"),
    ]
    .iter()
    .zip(100..)
    .map(|((event, tail), id)| {
        json!({
            "surface_id": S,
            "event": event,
            "command": format!(
                "tasty pi notify-done --caller-surface 1 --target-surface {S} --command {command} \
                 --event {tail} --done-from {done_from} --arm {arm}"
            ),
            "once": true,
            "id": id,
        })
    })
    .collect()
}

/// 첫 훅 명령의 무장 id. 셋이 같은 값을 쓰는지는 [`cap_hooks`]와의 비교가 본다.
fn arm_in(hooks: &[Value]) -> u64 {
    let command = hooks[0]["command"].as_str().expect("command");
    command
        .rsplit_once("--arm ")
        .and_then(|(_, a)| a.parse().ok())
        .expect("--arm")
}

// ---- 효과 호출 실패 ----

#[test]
fn a_state_write_failure_is_returned_and_stops_the_report() {
    let rig = Rig::new();
    rig.host.fault("terminal.set_state", None, Fault::Refused);
    let (got, calls) = rig.report("settled", 1, json!({ "aborted": false }));
    let err = got.expect_err("refused");
    assert_eq!(
        (err.code, err.message.as_str()),
        (-32603, "host call 'call#5' failed: store write failed")
    );
    assert_eq!(calls, with(checks(1, true, false), vec![state("idle")]));
}

#[test]
fn other_failures_are_counted_and_the_remaining_calls_still_happen() {
    let rig = Rig::new();
    rig.host.fault("surface.fire_hook", None, Fault::Refused);
    rig.host
        .fault("surface.completion", None, Fault::TimeoutLost);
    let (got, calls) = rig.ok("settled", 1, json!({ "aborted": true }));
    assert_eq!(
        got,
        json!({ "event": "settled", "aborted": true, "host_call_failures": 2 })
    );
    assert_eq!(
        calls,
        with(
            checks(1, true, false),
            vec![state("idle"), fire("pi-idle"), completion("completion")]
        )
    );

    let rig = Rig::new();
    for key in ["pi-session-id", "pi-dialog", "pi-launch-prompt"] {
        rig.host
            .fault("surface.meta.unset", Some(key), Fault::Refused);
    }
    let (got, calls) = rig.ok("session-end", 1, json!({ "reason": "quit" }));
    assert_eq!(got, resp("session-end", 3));
    assert_eq!(calls.len(), 9);
    assert_eq!(calls[8], completion("completion"));

    let rig = Rig::new();
    rig.host
        .fault("surface.meta.get", Some("pi-gen"), Fault::Refused);
    let (got, calls) = rig.report("turn-start", 1, json!({}));
    let err = got.expect_err("refused");
    assert_eq!(
        (err.code, err.message.as_str()),
        (-32603, "host call 'call#1' failed: store write failed")
    );
    assert_eq!(calls, vec![get("pi-gen")]);
    let rig = Rig::new();
    rig.host
        .fault("surface.meta.get", Some("pi-hook-ord"), Fault::Refused);
    let (got, calls) = rig.report("turn-start", 1, json!({}));
    let err = got.expect_err("refused");
    assert_eq!(
        (err.code, err.message.as_str()),
        (-32603, "host call 'call#2' failed: store write failed")
    );
    assert_eq!(calls, vec![get("pi-gen"), get("pi-hook-ord")]);
}

#[test]
fn dialog_mark_failures_keep_the_wait_and_report_the_turn_end_once_on_close() {
    let open = format!("{G}:open");
    let settled = format!("{G}:settled");
    // (가) open 쓰기 실패 뒤 같은 worker의 settled: 대기 유지, 발화 0.
    let rig = Rig::new();
    rig.host
        .fault("surface.meta.set", Some("pi-dialog"), Fault::Refused);
    let (got, _) = rig.ok("input-wait", 1, json!({}));
    assert_eq!(got, resp("input-wait", 1));
    let (_, calls) = rig.ok("settled", 2, json!({ "aborted": false }));
    assert_eq!(calls.last(), Some(&state("needs_input")));
    assert!(!calls.contains(&fire("pi-idle")));

    // (나) settled 표지 쓰기 거절: 저장값 open, 대기 유지. 닫힘에서 완료 1회.
    // (다) 반영 뒤 응답 유실: 저장값 settled. 닫힘에서 완료 1회(두 번이 아님).
    for fault in [Fault::Refused, Fault::TimeoutApplied] {
        let rig = Rig::new();
        rig.ok("input-wait", 1, json!({}));
        rig.host.fault("surface.meta.set", Some("pi-dialog"), fault);
        let (got, calls) = rig.ok("settled", 2, json!({ "aborted": false }));
        assert_eq!(
            got,
            json!({ "event": "settled", "aborted": false, "host_call_failures": 1 }),
            "{fault:?}"
        );
        assert_eq!(
            calls,
            with(
                checks(2, true, false),
                vec![set("pi-dialog", &settled), state("needs_input")]
            )
        );
        let stored = if fault == Fault::Refused {
            &open
        } else {
            &settled
        };
        assert_eq!(rig.host.meta("pi-dialog").as_ref(), Some(stored));
        let (_, calls) = rig.ok("input-done", 3, json!({ "running": false }));
        assert_eq!(
            calls,
            with(
                checks(3, true, true),
                vec![
                    unset("pi-dialog"),
                    state("idle"),
                    fire("pi-idle"),
                    completion("completion")
                ]
            )
        );
        let (_, calls) = rig.ok("input-done", 4, json!({ "running": false }));
        assert!(!calls.contains(&fire("pi-idle")), "{fault:?}");
    }

    // (라) 이미 settled인 대화의 두 번째 턴 끝: 표지 쓰기 0, needs_input 1. 닫힘에서 1회.
    let rig = Rig::new();
    rig.host.put(S, "pi-dialog", &settled);
    rig.ok("turn-start", 1, json!({}));
    let (_, calls) = rig.ok("settled", 2, json!({ "aborted": false }));
    assert_eq!(
        calls,
        with(checks(2, true, false), vec![state("needs_input")])
    );
    let (_, calls) = rig.ok("input-done", 3, json!({ "running": false }));
    assert_eq!(calls.iter().filter(|c| **c == fire("pi-idle")).count(), 1);

    // (마) 표지 삭제 뒤 idle 거절: 오류, 순번 소비, 발화 0. 다음 시작은 상태를 쓰지 않는다(보장 밖).
    let rig = Rig::new();
    rig.host.put(S, "pi-dialog", &settled);
    rig.host.fault("terminal.set_state", None, Fault::Refused);
    let (got, calls) = rig.report("input-done", 1, json!({ "running": false }));
    assert!(got.is_err());
    assert_eq!(
        calls,
        with(
            checks(1, true, true),
            vec![unset("pi-dialog"), state("idle")]
        )
    );
    assert_eq!(rig.host.meta("pi-hook-ord"), Some(ord_val(1)));
    let (_, calls) = rig.ok(
        "session-start",
        2,
        json!({ "session": "s", "reason": "resume" }),
    );
    assert!(!calls.iter().any(|c| c.0 == "terminal.set_state"));

    // (바) 표지 삭제 실패 뒤 같은 worker의 turn-start는 active, 새 worker는 needs_input.
    let mut rig = Rig::new();
    rig.ok("input-wait", 1, json!({}));
    rig.host
        .fault("surface.meta.unset", Some("pi-dialog"), Fault::Refused);
    let (got, _) = rig.ok("input-done", 2, json!({ "running": true }));
    assert_eq!(got, resp("input-done", 1));
    let (_, calls) = rig.ok("turn-start", 3, json!({}));
    assert_eq!(calls[calls.len() - 1], state("active"));
    rig.restart();
    let (_, calls) = rig.ok("turn-start", 4, json!({}));
    assert_eq!(calls[calls.len() - 1], state("needs_input"));
}

// ---- 대화 경계 ----

#[test]
fn a_turn_inside_an_open_dialog_keeps_waiting_and_reports_its_end_when_the_dialog_closes() {
    let settled = format!("{G}:settled");
    // (가) input-wait → turn-start: needs_input 한 번, 활동 +1.
    let rig = Rig::new();
    rig.ok("input-wait", 1, json!({}));
    let (_, calls) = rig.ok("turn-start", 2, json!({}));
    assert_eq!(
        calls,
        with(
            checks(2, true, true),
            vec![
                get("pi-activity-seq"),
                set("pi-activity-seq", "1"),
                state("needs_input")
            ]
        )
    );
    // (나) turn-start → input-wait → settled: settled 표지, needs_input, 발화 0.
    let base = || {
        let rig = Rig::new();
        rig.ok("turn-start", 1, json!({}));
        rig.ok("input-wait", 2, json!({}));
        let (_, calls) = rig.ok("settled", 3, json!({ "aborted": false }));
        assert!(!calls.contains(&fire("pi-idle")));
        assert!(!calls.contains(&completion("completion")));
        assert_eq!(rig.host.meta("pi-dialog").as_ref(), Some(&settled));
        assert_eq!(rig.host.state().as_deref(), Some("needs_input"));
        rig
    };
    // (다) 이어 닫힘{false}: idle, 발화 1·완료 1.
    let rig = base();
    let (_, calls) = rig.ok("input-done", 4, json!({ "running": false }));
    assert_eq!(
        &calls[calls.len() - 4..],
        &[
            unset("pi-dialog"),
            state("idle"),
            fire("pi-idle"),
            completion("completion")
        ]
    );
    // (라) 닫힘{true}: active, 발화 0. 다음 턴의 끝에서 1회.
    let rig = base();
    let (_, calls) = rig.ok("input-done", 4, json!({ "running": true }));
    assert_eq!(
        &calls[calls.len() - 2..],
        &[unset("pi-dialog"), state("active")]
    );
    rig.ok("turn-start", 5, json!({}));
    let (_, calls) = rig.ok("settled", 6, json!({ "aborted": false }));
    assert_eq!(calls.iter().filter(|c| **c == fire("pi-idle")).count(), 1);
    assert_eq!(rig.host.meta("pi-activity-seq").as_deref(), Some("2"));
    // (마) 대화가 열린 채 다음 턴: 표지 유지, needs_input, 닫힘{true}는 발화 0, 이어 settled 발화 1.
    let rig = base();
    let (_, calls) = rig.ok("turn-start", 4, json!({}));
    assert_eq!(calls.last(), Some(&state("needs_input")));
    assert_eq!(rig.host.meta("pi-dialog").as_ref(), Some(&settled));
    let (_, calls) = rig.ok("input-done", 5, json!({ "running": true }));
    assert!(!calls.contains(&fire("pi-idle")));
    let (_, calls) = rig.ok("settled", 6, json!({ "aborted": false }));
    assert!(calls.contains(&fire("pi-idle")));
    // (바) 두 번째 턴도 대화 중에 끝남: 닫힘에서 한 번에 1회, 활동 +2.
    let rig = base();
    rig.ok("turn-start", 4, json!({}));
    rig.ok("settled", 5, json!({ "aborted": false }));
    let (_, calls) = rig.ok("input-done", 6, json!({ "running": false }));
    assert_eq!(calls.iter().filter(|c| **c == fire("pi-idle")).count(), 1);
    assert_eq!(
        calls
            .iter()
            .filter(|c| **c == completion("completion"))
            .count(),
        1
    );
    assert_eq!(rig.host.meta("pi-activity-seq").as_deref(), Some("2"));
    // (사) 다른 세대의 표지는 닫힘이다.
    let rig = Rig::new();
    rig.host.put(S, "pi-dialog", &format!("{OTHER_G}:open"));
    let (_, calls) = rig.ok("settled", 1, json!({ "aborted": false }));
    assert!(calls.contains(&fire("pi-idle")));
    // (아) quit이 대화 표지를 지운다.
    let rig = base();
    rig.ok("session-end", 4, json!({ "reason": "quit" }));
    assert_eq!(rig.host.meta("pi-dialog"), None);
}

#[test]
fn a_new_dialog_over_a_held_turn_end_keeps_the_held_mark() {
    let rig = Rig::new();
    rig.ok("input-wait", 1, json!({}));
    rig.ok("settled", 3, json!({ "aborted": false }));
    let (got, _) = rig.report("input-done", 2, json!({ "running": false }));
    assert_eq!(got.expect("ignored"), ignored("stale_order"));
    // 답하는 tell이 호스트 대기 표지를 지운다.
    rig.host.set_state_directly("active");
    let (_, calls) = rig.ok("input-wait", 4, json!({}));
    assert_eq!(
        calls,
        with(
            checks(4, true, false),
            vec![
                state("needs_input"),
                fire("needs-input"),
                completion("needs_input")
            ]
        )
    );
    assert_eq!(rig.host.meta("pi-dialog"), Some(format!("{G}:settled")));
    let (got, calls) = rig.report("input-wait", 4, json!({}));
    assert_eq!(got.expect("ignored"), ignored("stale_order"));
    assert_eq!(calls.len(), 2);
    let (_, calls) = rig.ok("input-done", 5, json!({ "running": false }));
    assert_eq!(calls.iter().filter(|c| **c == fire("pi-idle")).count(), 1);
    assert_eq!(
        calls
            .iter()
            .filter(|c| **c == completion("completion"))
            .count(),
        1
    );
    assert_eq!(rig.host.meta("pi-activity-seq"), None);
}

#[test]
fn a_running_close_without_a_next_turn_leaves_the_held_end_undelivered_until_a_settled_comes() {
    let held = || {
        let rig = Rig::new();
        rig.host.put(S, "pi-dialog", &format!("{G}:settled"));
        let (_, calls) = rig.ok("input-done", 1, json!({ "running": true }));
        assert!(!calls.contains(&fire("pi-idle")));
        assert_eq!(rig.host.state().as_deref(), Some("active"));
        rig
    };
    // (가) 정상 다음 턴.
    let rig = held();
    rig.ok("turn-start", 2, json!({}));
    let (_, calls) = rig.ok("settled", 3, json!({ "aborted": false }));
    assert!(calls.contains(&fire("pi-idle")));
    // (나) 다음 보고 없음: active로 남고 발화 0(보류 완료 미전달).
    let rig = held();
    assert_eq!(rig.host.state().as_deref(), Some("active"));
    // (다) 확장이 보내는 aborted settled 한 번으로 전달된다.
    let rig = held();
    let (_, calls) = rig.ok("settled", 2, json!({ "aborted": true }));
    assert_eq!(
        &calls[calls.len() - 2..],
        &[fire("pi-idle"), completion("completion")]
    );
}

#[test]
fn a_session_switch_clears_a_dialog_the_old_runtime_left_open() {
    let open = format!("{G}:open");
    let settled = format!("{G}:settled");
    for reason in ["reload", "new", "resume", "fork"] {
        // (가) 열림: 삭제, idle, 발화 0.
        let rig = Rig::new();
        rig.host.put(S, "pi-session-id", "sid-1");
        rig.host.put(S, "pi-dialog", &open);
        let (got, calls) = rig.ok("session-end", 1, json!({ "reason": reason }));
        assert_eq!(got, resp("session-end", 0));
        assert_eq!(
            calls,
            with(
                checks(1, true, false),
                vec![unset("pi-dialog"), state("idle")]
            )
        );
        assert_eq!(rig.host.meta("pi-session-id").as_deref(), Some("sid-1"));
        // 이어 같은 세대의 새 런타임: active → idle, 발화 1, 대기·보류 없음.
        rig.ok(
            "session-start",
            2,
            json!({ "session": "sid-2", "reason": reason }),
        );
        rig.ok("turn-start", 3, json!({}));
        assert_eq!(rig.host.state().as_deref(), Some("active"));
        let (_, calls) = rig.ok("settled", 4, json!({ "aborted": false }));
        assert!(calls.contains(&fire("pi-idle")), "{reason}");
        assert_eq!(rig.host.state().as_deref(), Some("idle"));
        // (나) 열린 채 턴 끝남: 삭제, idle, 발화 1·완료 1.
        let rig = Rig::new();
        rig.host.put(S, "pi-dialog", &settled);
        let (got, calls) = rig.ok("session-end", 1, json!({ "reason": reason }));
        assert_eq!(got, resp("session-end", 0));
        assert_eq!(
            calls,
            with(
                checks(1, true, false),
                vec![
                    unset("pi-dialog"),
                    state("idle"),
                    fire("pi-idle"),
                    completion("completion")
                ]
            )
        );
        // 삭제 거절: 표지가 남고 실패 1.
        for d in [&open, &settled] {
            let rig = Rig::new();
            rig.host.put(S, "pi-dialog", d);
            rig.host
                .fault("surface.meta.unset", Some("pi-dialog"), Fault::Refused);
            let (got, _) = rig.ok("session-end", 1, json!({ "reason": reason }));
            assert_eq!(got, resp("session-end", 1));
            assert_eq!(rig.host.meta("pi-dialog").as_ref(), Some(d));
        }
    }
}

// ---- 세션 id ----

fn resume(rig: &Rig, ord: i64, session: &str) -> (Value, Vec<Call>) {
    rig.ok(
        "session-start",
        ord,
        json!({ "session": session, "reason": "resume" }),
    )
}

#[test]
fn a_session_id_is_stored_as_is_within_1024_bytes_without_c0_controls_or_delete() {
    let long_ascii = "a".repeat(1024);
    let long_e = "é".repeat(512);
    let ascii_129 = "b".repeat(129);
    for id in [
        "6f1c2a8e-3b4d-4e5f-8a9b-0c1d2e3f4a5b",
        "a.b",
        ascii_129.as_str(),
        long_ascii.as_str(),
        long_e.as_str(),
        "it's",
        "$HOME",
        "a b",
        " ",
        "a\u{0085}b",
    ] {
        let rig = Rig::new();
        let (got, calls) = resume(&rig, 1, id);
        assert_eq!(
            got,
            json!({ "event": "session-start", "session_stored": true, "host_call_failures": 0 }),
            "{id:?}"
        );
        assert_eq!(
            calls,
            with(checks(1, false, false), vec![set("pi-session-id", id)]),
            "{id:?}"
        );
    }
    let over_ascii = "a".repeat(1025);
    let over_e = format!("{}a", "é".repeat(512));
    for id in [
        over_ascii.as_str(),
        over_e.as_str(),
        "",
        "a\tb",
        "a\rb",
        "a\nb",
        "a\u{7f}b",
        "a\u{0}b",
        "a\u{1f}b",
    ] {
        let rig = Rig::new();
        rig.host.put(S, "pi-session-id", "old");
        let (got, calls) = resume(&rig, 1, id);
        assert_eq!(
            got,
            json!({ "event": "session-start", "session_stored": false, "host_call_failures": 0 }),
            "{id:?}"
        );
        assert_eq!(
            calls,
            with(checks(1, false, false), vec![unset("pi-session-id")]),
            "{id:?}"
        );
        assert_eq!(rig.host.meta("pi-session-id"), None);
    }
}

#[test]
fn a_resumed_session_replaces_the_stored_id_or_reports_why_it_could_not() {
    let stored_false =
        |f| json!({ "event": "session-start", "session_stored": false, "host_call_failures": f });
    let begin = || {
        let rig = Rig::new();
        rig.ok(
            "session-start",
            1,
            json!({ "session": "A", "reason": "startup" }),
        );
        rig.ok("session-end", 2, json!({ "reason": "resume" }));
        rig
    };
    // (가) 쓰기 성공.
    let rig = begin();
    let (got, _) = resume(&rig, 3, "B");
    assert_eq!(got["session_stored"], json!(true));
    assert_eq!(rig.host.meta("pi-session-id").as_deref(), Some("B"));
    // (나) 확정 거절과 결과 불명.
    for (fault, left) in [
        (Fault::Refused, "A"),
        (Fault::TimeoutLost, "A"),
        (Fault::TimeoutApplied, "B"),
    ] {
        let rig = begin();
        rig.host
            .fault("surface.meta.set", Some("pi-session-id"), fault);
        let (got, _) = resume(&rig, 3, "B");
        assert_eq!(got, stored_false(1), "{fault:?}");
        assert_eq!(
            rig.host.meta("pi-session-id").as_deref(),
            Some(left),
            "{fault:?}"
        );
    }
    // (다) 조건 밖 B, unset 성공.
    let rig = begin();
    let (got, _) = resume(&rig, 3, "");
    assert_eq!(got, stored_false(0));
    assert_eq!(rig.host.meta("pi-session-id"), None);
    // (라) 조건 밖 B, unset 실패: 반영 여부에 따라 A 또는 없음.
    for (fault, left) in [
        (Fault::Refused, Some("A")),
        (Fault::TimeoutLost, Some("A")),
        (Fault::TimeoutApplied, None),
    ] {
        let rig = begin();
        rig.host
            .fault("surface.meta.unset", Some("pi-session-id"), fault);
        let (got, _) = resume(&rig, 3, "a\nb");
        assert_eq!(got, stored_false(1), "{fault:?}");
        assert_eq!(rig.host.meta("pi-session-id").as_deref(), left, "{fault:?}");
    }
}

// ---- 저장소에서 읽은 값의 기억 ----

/// 새 worker가 저장소에서 읽은 같은 세대의 순번은 하한으로 남는다. 다음 요청의 순번 조회가 성공 null이어도
/// 더 낮은 순번을 받지 않는다.
#[test]
fn an_order_read_from_the_store_stays_the_floor_through_a_later_null_read() {
    let mut rig = Rig::new();
    rig.ok("turn-start", 5, json!({}));
    rig.restart();
    let (got, calls) = rig.report("input-done", 4, json!({ "running": false }));
    assert_eq!(got.expect("ignored"), ignored("stale_order"));
    assert_eq!(calls, vec![get("pi-gen"), get("pi-hook-ord")]);
    rig.host
        .fault("surface.meta.get", Some("pi-hook-ord"), Fault::NullRead);
    let (got, calls) = rig.report("input-done", 3, json!({ "running": false }));
    assert_eq!(got.expect("ignored"), ignored("stale_order"));
    assert_eq!(calls, vec![get("pi-gen"), get("pi-hook-ord")]);
    assert_eq!(rig.host.meta("pi-hook-ord"), Some(ord_val(5)));
    assert_eq!(rig.host.state().as_deref(), Some("active"));
    assert!(rig.host.take_unconsumed().is_empty());
}

/// 새 worker가 저장소에서 읽은 열린 대화는 기억에 남는다. 다음 턴 종료에서 대화 표지 조회가 성공 null이어도
/// 대기를 유지하고 완료를 알리지 않는다.
#[test]
fn a_dialog_mark_read_from_the_store_is_kept_through_a_later_null_read() {
    let mut rig = Rig::new();
    rig.ok("input-wait", 1, json!({}));
    rig.restart();
    let (_, calls) = rig.ok("turn-start", 2, json!({}));
    assert_eq!(
        calls,
        with(
            checks(2, true, true),
            vec![
                get("pi-activity-seq"),
                set("pi-activity-seq", "1"),
                state("needs_input")
            ]
        )
    );
    rig.host
        .fault("surface.meta.get", Some("pi-dialog"), Fault::NullRead);
    let (got, calls) = rig.ok("settled", 3, json!({ "aborted": false }));
    assert_eq!(
        got,
        json!({ "event": "settled", "aborted": false, "host_call_failures": 0 })
    );
    assert_eq!(
        calls,
        with(
            checks(3, true, false),
            vec![
                set("pi-dialog", &format!("{G}:settled")),
                state("needs_input")
            ]
        )
    );
    assert_eq!(rig.host.state().as_deref(), Some("needs_input"));
    assert!(rig.host.take_unconsumed().is_empty());
}

/// 새 worker의 첫 시작 보고가 저장소에서 읽은 시작 표지는 기억에 남는다. 첫 턴 전 대화 닫힘에서 시작 표지
/// 조회가 성공 null이어도 idle을 쓰지 않는다.
#[test]
fn a_launch_mark_read_from_the_store_is_kept_through_a_later_null_read() {
    let rig = Rig::new();
    rig.host.put(S, "pi-launch-prompt", G);
    let (_, calls) = rig.ok(
        "session-start",
        1,
        json!({ "session": "s", "reason": "startup" }),
    );
    assert_eq!(
        calls,
        with(checks(1, true, true), vec![set("pi-session-id", "s")])
    );
    rig.host.fault(
        "surface.meta.get",
        Some("pi-launch-prompt"),
        Fault::NullRead,
    );
    let (got, calls) = rig.ok("input-done", 2, json!({ "running": false }));
    assert_eq!(got, resp("input-done", 0));
    assert_eq!(calls, with(checks(2, true, true), vec![state("active")]));
    assert_eq!(rig.host.state().as_deref(), Some("active"));
    assert!(rig.host.take_unconsumed().is_empty());
}

/// 시작 표지가 남은 자식(첫 턴 시작이 늦게 와 버려짐)이 열린 채 끝난 턴의 대화를 닫으면 active만 쓰고 턴 종료를
/// 알리지 않는다.
#[test]
fn closing_a_held_dialog_before_the_first_turn_writes_active_and_reports_nothing() {
    let rig = Rig::new();
    // 이 사건열 전체에서 부모 로그 쓰기 시도(성공·실패 모두)를 센다.
    crate::notice::test_log::take();
    rig.host.put(S, "pi-launch-prompt", G);
    rig.memory.launch_prompt_written(S, G);
    rig.ok(
        "session-start",
        1,
        json!({ "session": "s", "reason": "startup" }),
    );
    rig.ok("input-wait", 3, json!({}));
    rig.ok("settled", 4, json!({ "aborted": false }));
    assert_eq!(rig.host.meta("pi-dialog"), Some(format!("{G}:settled")));
    let (got, calls) = rig.report("turn-start", 2, json!({}));
    assert_eq!(got.expect("ignored"), ignored("stale_order"));
    assert_eq!(calls, vec![get("pi-gen"), get("pi-hook-ord")]);
    let (got, calls) = rig.ok("input-done", 5, json!({ "running": false }));
    assert_eq!(got, resp("input-done", 0));
    assert_eq!(
        calls,
        with(
            checks(5, true, true),
            vec![unset("pi-dialog"), state("active")]
        )
    );
    assert_eq!(rig.host.state().as_deref(), Some("active"));
    assert_eq!(rig.host.meta("pi-launch-prompt").as_deref(), Some(G));
    assert_eq!(rig.host.meta("pi-dialog"), None);
    let writes: Vec<_> = crate::notice::test_log::take()
        .into_iter()
        .filter(|(m, _)| {
            m == crate::notice::test_log::APPEND || m == crate::notice::test_log::APPEND_FAILED
        })
        .collect();
    assert!(writes.is_empty(), "parent log writes: {writes:?}");
}
