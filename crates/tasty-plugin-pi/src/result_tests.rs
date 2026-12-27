//! 자식의 턴 결과를 지시한 대화로 돌려주는 경로를 spawn·tell·settled·result를 이어 본다. 중복과 유실의 경계를
//! 고정한다. 호스트 호출과 부모 로그 쓰기는 한 순서 기록(`test_log`)으로 비교한다.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use serde_json::{Value, json};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::{IpcMethodError, PluginError, i18n::Translator};

use crate::dispatch;
use crate::hook::Memory;
use crate::hook_tests::en;
use crate::notice::test_log;
use crate::result::{BODY_MAX, DIR};

const PARENT: u32 = 1;
const CHILD: u32 = 9;
const G: &str = "0123456789abcdef";
const RECEIVER: &str = "0123456789abcdef0123456789abcdef";
const THREAD: &str = "0190a1b2-0000-7000-8000-000000000001";
const ROUTE: &str = "pi-result-route";

/// meta를 기억하는 호스트. `fail`의 메서드(또는 `메서드 키`)는 거절하고, `time_out`의 메서드는 응답하지 않는다.
struct Host {
    meta: RefCell<BTreeMap<(u32, String), String>>,
    fail: RefCell<Vec<String>>,
    time_out: RefCell<Vec<String>>,
    parent_exists: Cell<bool>,
    /// 닫힌 surface와, 그 전에 성공할 meta 조회 수.
    closed: Cell<Option<(u32, u32)>>,
    codex_parent: RefCell<Value>,
}

impl Host {
    fn get(&self, surface: u32, key: &str) -> Option<String> {
        self.meta.borrow().get(&(surface, key.to_owned())).cloned()
    }

    fn put(&self, surface: u32, key: &str, value: &str) {
        self.meta
            .borrow_mut()
            .insert((surface, key.to_owned()), value.to_owned());
    }

    fn fail(&self, what: &str) {
        self.fail.borrow_mut().push(what.to_owned());
    }
}

impl HostCall for Host {
    fn call(&self, method: &str, p: Value) -> Result<Value, PluginError> {
        test_log::host_call(method, &p);
        let keyed = format!("{method} {}", p["key"].as_str().unwrap_or(""));
        if self.time_out.borrow().iter().any(|m| m == method) {
            return Err(PluginError::HostCallTimeout {
                method: method.to_owned(),
                timeout: std::time::Duration::from_secs(1),
            });
        }
        if self
            .fail
            .borrow()
            .iter()
            .any(|m| m == method || *m == keyed)
        {
            return Err(PluginError::HostCall {
                method: method.to_owned(),
                message: "busy".to_owned(),
                code: Some(-32000),
            });
        }
        let at = || {
            (
                p["surface_id"].as_u64().unwrap() as u32,
                p["key"].as_str().unwrap().to_owned(),
            )
        };
        if let Some((gone, reads_left)) = self.closed.get()
            && method == "surface.meta.get"
            && p["surface_id"] == gone
        {
            if reads_left == 0 {
                return Err(PluginError::HostCall {
                    method: method.to_owned(),
                    message: tasty_utils::target::unowned_target_message(
                        "surface",
                        u64::from(gone),
                        method,
                    ),
                    code: Some(-32602),
                });
            }
            self.closed.set(Some((gone, reads_left - 1)));
        }
        Ok(match method {
            "surface.meta.get" => json!({ "value": self.meta.borrow().get(&at()) }),
            "surface.meta.set" => {
                let value = p["value"].as_str().expect("a string value").to_owned();
                self.meta.borrow_mut().insert(at(), value);
                json!({})
            }
            "surface.meta.unset" => {
                self.meta.borrow_mut().remove(&at());
                json!({})
            }
            "surface.locate" => json!({ "exists": self.parent_exists.get() }),
            "terminal.spawn" => json!({ "child_surface_id": CHILD }),
            "terminal.children" => json!({ "children": [{ "index": 1, "surface_id": CHILD }] }),
            "codex.parent" => self.codex_parent.borrow().clone(),
            "hook.list" => json!([]),
            _ => json!({}),
        })
    }
}

/// 세대 G로 뜬 자식 하나와 세션 `p-1`인 부모 pi.
struct Rig {
    host: Host,
    memory: Memory,
    data: tempfile::TempDir,
    ord: Cell<i64>,
}

fn pi(session: &str) -> Value {
    json!({ "provider": "pi", "session_id": session })
}

fn codex() -> Value {
    json!({ "provider": "codex", "thread_id": THREAD })
}

impl Rig {
    fn new() -> Self {
        let data = tempfile::tempdir().unwrap();
        let host = Host {
            meta: RefCell::default(),
            fail: RefCell::default(),
            time_out: RefCell::default(),
            parent_exists: Cell::new(true),
            closed: Cell::new(None),
            codex_parent: RefCell::new(
                json!({ "receiver_id": RECEIVER, "terminal_parent": { "parent": PARENT } }),
            ),
        };
        host.put(CHILD, "pi-gen", G);
        host.put(CHILD, "pi-session-id", "c-1");
        host.put(PARENT, "pi-session-id", "p-1");
        test_log::take();
        Self {
            memory: Memory::with_data_dir(Some(data.path())),
            host,
            data,
            ord: Cell::new(0),
        }
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, IpcMethodError> {
        dispatch(method, &params, &self.host, &en(), &self.memory)
    }

    fn tell(&self, context: Option<Value>) -> Result<Value, IpcMethodError> {
        let mut p = json!({ "surface": CHILD, "message": "m" });
        match &context {
            // CLI는 Codex 호출자의 surface를 채우지 않는다.
            Some(c) if c["provider"] == "codex" => {}
            _ => p["caller_surface"] = json!(PARENT),
        }
        if let Some(c) = context {
            p["_tasty_context"] = c;
        }
        self.call("pi.tell", p)
    }

    fn settle_at(&self, ord: i64, extra: Value) -> Value {
        let mut p =
            json!({ "event": "settled", "surface": CHILD, "gen": G, "ord": ord, "aborted": false });
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        self.call("pi.hook", p).expect("settled")
    }

    fn settle(&self, extra: Value) -> Value {
        self.ord.set(self.ord.get() + 1);
        self.settle_at(self.ord.get(), extra)
    }

    fn answer(&self, text: &str) -> Value {
        self.settle(json!({ "final_answer": text }))
    }

    fn list(&self) -> Vec<Value> {
        self.call("pi.result", json!({})).expect("list")["results"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn read(&self, id: &str) -> Value {
        self.call("pi.result", json!({ "id": id })).expect("read")["result"].clone()
    }

    fn only(&self) -> Value {
        let list = self.list();
        assert_eq!(list.len(), 1, "{list:?}");
        self.read(list[0]["id"].as_str().unwrap())
    }
}

type Journal = Vec<(String, Value)>;

/// 부모 로그 줄 (받은 surface, 줄).
fn lines(journal: &Journal) -> Vec<(u64, String)> {
    journal
        .iter()
        .filter(|(m, _)| m == test_log::APPEND)
        .map(|(_, v)| {
            (
                v["caller_surface"].as_u64().unwrap(),
                v["line"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn of<'a>(journal: &'a Journal, method: &str) -> Vec<&'a Value> {
    journal
        .iter()
        .filter(|(m, _)| m == method)
        .map(|(_, p)| p)
        .collect()
}

fn position(journal: &Journal, method: &str) -> usize {
    journal
        .iter()
        .position(|(m, _)| m == method)
        .unwrap_or_else(|| panic!("{method} in {journal:?}"))
}

// ---- pi 부모 ----

#[test]
fn a_pi_parent_gets_one_line_whose_id_reads_the_stored_answer() {
    let rig = Rig::new();
    rig.tell(Some(pi("p-1"))).unwrap();
    test_log::take();
    assert_eq!(rig.answer("done\nwell")["host_call_failures"], 0);
    let journal = test_log::take();
    let result = rig.only();
    let id = result["id"].as_str().unwrap();
    assert_eq!(
        lines(&journal),
        [(
            u64::from(PARENT),
            format!(
                "[info] surface 9: turn result {id} (turn_ended) is stored. Read it with: tasty pi result {id}"
            )
        )]
    );
    for (key, value) in [
        ("body", json!("done\nwell")),
        ("body_truncated", json!(false)),
        ("provider", json!("pi")),
        ("status", json!("turn_ended")),
        ("parent_surface", json!(PARENT)),
        ("parent_session", json!("p-1")),
        ("child_surface", json!(CHILD)),
        ("child_session", json!("c-1")),
        ("notified", json!(true)),
        ("undelivered", Value::Null),
    ] {
        assert_eq!(result[key], value, "{key}");
    }
    // 결과 줄은 idle 상태 뒤, 턴 종료 발화 앞이다.
    let line = position(&journal, test_log::APPEND);
    assert!(position(&journal, "terminal.set_state") < line);
    assert!(line < position(&journal, "surface.fire_hook"));
    assert!(of(&journal, "codex.deliver").is_empty());
}

#[test]
fn the_same_report_again_makes_no_second_result_or_line() {
    let rig = Rig::new();
    rig.tell(Some(pi("p-1"))).unwrap();
    rig.answer("a");
    test_log::take();
    assert_eq!(
        rig.settle_at(1, json!({ "final_answer": "a" }))["ignored"],
        "stale_order"
    );
    assert!(lines(&test_log::take()).is_empty());
    assert_eq!(rig.list().len(), 1);
}

#[test]
fn a_failed_line_leaves_the_body_listed_as_not_announced() {
    let rig = Rig::new();
    rig.tell(Some(pi("p-1"))).unwrap();
    test_log::fail_next_append();
    assert_eq!(rig.answer("kept")["host_call_failures"], 1);
    let result = rig.only();
    assert_eq!(result["body"], "kept");
    assert_eq!(result["notified"], false);
    assert_eq!(result["undelivered"], Value::Null);
    // 실패해도 턴 종료는 알린다.
    assert_eq!(of(&test_log::take(), "surface.fire_hook").len(), 1);
}

#[test]
fn a_body_that_cannot_be_stored_writes_no_line() {
    let rig = Rig::new();
    rig.tell(Some(pi("p-1"))).unwrap();
    // 결과 폴더 자리에 파일이 있어 폴더를 만들 수 없다.
    std::fs::write(rig.data.path().join(DIR), "x").unwrap();
    test_log::take();
    assert_eq!(rig.answer("lost")["host_call_failures"], 1);
    let journal = test_log::take();
    assert!(lines(&journal).is_empty());
    assert_eq!(of(&journal, "surface.fire_hook").len(), 1);
}

#[test]
fn a_closed_parent_keeps_the_body_without_a_line() {
    let rig = Rig::new();
    rig.tell(Some(pi("p-1"))).unwrap();
    rig.host.parent_exists.set(false);
    test_log::take();
    assert_eq!(rig.answer("a")["host_call_failures"], 0);
    assert!(lines(&test_log::take()).is_empty());
    let result = rig.only();
    assert_eq!(result["undelivered"], "parent_gone");
    assert_eq!(result["body"], "a");
}

/// 부모 조회 실패는 부모 없음이 아니다. 줄을 쓰고 실패를 센다.
#[test]
fn a_failed_parent_lookup_still_writes_the_line() {
    let rig = Rig::new();
    rig.tell(Some(pi("p-1"))).unwrap();
    rig.host.fail("surface.locate");
    test_log::take();
    assert_eq!(rig.answer("a")["host_call_failures"], 1);
    assert_eq!(lines(&test_log::take()).len(), 1);
    assert_eq!(rig.only()["notified"], true);
}

/// 부모가 `/new`로 세션을 바꿨거나 지금 세션을 모르면 같은 surface에 알리되 지시한 세션을 적는다.
#[test]
fn a_changed_or_unknown_parent_session_is_named_in_the_line() {
    for now in [Some("p-2"), None] {
        let rig = Rig::new();
        rig.tell(Some(pi("p-1"))).unwrap();
        match now {
            Some(session) => rig.host.put(PARENT, "pi-session-id", session),
            None => rig.host.fail("surface.meta.get pi-session-id"),
        }
        test_log::take();
        rig.answer("a");
        let lines = lines(&test_log::take());
        assert_eq!(lines.len(), 1, "{now:?}");
        assert!(lines[0].1.contains("for pi session p-1,"), "{lines:?}");
        assert_eq!(rig.only()["parent_session"], "p-1");
    }
}

#[test]
fn a_failed_or_aborted_turn_returns_its_fixed_reason_and_an_empty_answer_has_no_body() {
    for (extra, status, body) in [
        (
            json!({ "turn_error": "Pi reached its output limit" }),
            "turn_failed",
            json!("Pi reached its output limit"),
        ),
        (
            json!({ "aborted": true, "final_answer": "partial" }),
            "turn_failed",
            json!("Pi turn was aborted"),
        ),
        (json!({ "final_answer": " \n" }), "turn_ended", Value::Null),
    ] {
        let rig = Rig::new();
        rig.tell(Some(pi("p-1"))).unwrap();
        rig.settle(extra.clone());
        let result = rig.only();
        assert_eq!(result["status"], status, "{extra}");
        assert_eq!(result["body"], body, "{extra}");
    }
    test_log::take();
}

/// 확장이 답도 실패도 보내지 않은 턴은 결과가 아니다.
#[test]
fn a_report_without_an_answer_or_error_makes_no_result() {
    let rig = Rig::new();
    rig.tell(Some(pi("p-1"))).unwrap();
    test_log::take();
    rig.settle(json!({}));
    let journal = test_log::take();
    assert!(lines(&journal).is_empty());
    assert!(
        of(&journal, "surface.meta.get")
            .iter()
            .all(|p| p["key"] != ROUTE)
    );
    assert!(rig.list().is_empty());
}

#[test]
fn without_a_route_of_this_generation_nothing_is_made_and_the_turn_end_is_unchanged() {
    let stale =
        json!({ "gen": "fedcba9876543210", "to": "surface", "parent": 1, "session": "p-1" });
    for route in [None, Some(stale.to_string()), Some("not json".to_owned())] {
        let rig = Rig::new();
        if let Some(route) = &route {
            rig.host.put(CHILD, ROUTE, route);
        }
        assert_eq!(rig.answer("a")["host_call_failures"], 0);
        let journal = test_log::take();
        assert!(lines(&journal).is_empty(), "{route:?}");
        let tail: Vec<&str> = journal
            .iter()
            .map(|(m, _)| m.as_str())
            .skip_while(|m| *m != "terminal.set_state")
            .collect();
        assert_eq!(
            tail,
            [
                "terminal.set_state",
                "surface.meta.get",
                "surface.fire_hook",
                "surface.completion",
                "agent.task_turn_report",
            ],
            "{route:?}"
        );
        assert!(rig.list().is_empty());
    }
}

/// 경로를 읽지 못하면 실패로 세고 턴 종료는 그대로 알린다.
#[test]
fn an_unreadable_route_is_counted_and_the_turn_still_ends() {
    let rig = Rig::new();
    rig.tell(Some(pi("p-1"))).unwrap();
    rig.host.fail("surface.meta.get pi-result-route");
    test_log::take();
    assert_eq!(rig.answer("a")["host_call_failures"], 1);
    assert_eq!(of(&test_log::take(), "surface.fire_hook").len(), 1);
}

/// 대화가 열린 채 끝난 턴의 결과는 settled에서 한 번만 나간다. 미뤄진 턴 종료 알림이 결과를 다시 만들지 않는다.
#[test]
fn a_turn_that_ends_under_an_open_dialog_returns_its_result_once() {
    let rig = Rig::new();
    rig.tell(Some(pi("p-1"))).unwrap();
    let report = |event: &str, ord: i64, running: bool| {
        rig.call(
            "pi.hook",
            json!({ "event": event, "surface": CHILD, "gen": G, "ord": ord, "running": running }),
        )
        .unwrap();
    };
    report("input-wait", 1, true);
    test_log::take();
    rig.settle_at(2, json!({ "final_answer": "a" }));
    let journal = test_log::take();
    assert_eq!(lines(&journal).len(), 1);
    assert!(of(&journal, "surface.fire_hook").is_empty(), "held");
    report("input-done", 3, false);
    let journal = test_log::take();
    assert!(lines(&journal).is_empty());
    assert_eq!(of(&journal, "surface.fire_hook").len(), 1);
    assert_eq!(rig.list().len(), 1);
}

#[test]
fn a_long_body_is_cut_at_a_character_boundary_and_marked() {
    let rig = Rig::new();
    rig.tell(Some(pi("p-1"))).unwrap();
    rig.answer(&"가".repeat(BODY_MAX));
    let result = rig.only();
    let body = result["body"].as_str().unwrap();
    assert!(body.len() <= BODY_MAX && body.len() > BODY_MAX - 3);
    assert_eq!(result["body_truncated"], true);
    rig.host.put(CHILD, ROUTE, "");
    rig.tell(Some(pi("p-1"))).unwrap();
    rig.answer(&"x".repeat(BODY_MAX));
    let exact = rig
        .list()
        .into_iter()
        .find(|r| r["body_bytes"] == BODY_MAX)
        .expect("a full body");
    assert_eq!(exact["body_truncated"], false);
    test_log::take();
}

// ---- 경로 바꾸기 ----

/// 새 지시가 그 자식의 다음 결과를 받을 곳을 정한다. 결과를 받지 않는 호출자의 tell은 이전 경로를 끊는다.
#[test]
fn each_tell_decides_who_gets_the_next_results() {
    let rig = Rig::new();
    rig.tell(Some(pi("p-1"))).unwrap();
    rig.answer("one");
    rig.tell(Some(codex())).unwrap();
    test_log::take();
    rig.answer("two");
    let journal = test_log::take();
    assert!(lines(&journal).is_empty());
    assert_eq!(of(&journal, "codex.deliver")[0]["body"], "two");
    for context in [None, Some(json!({ "provider": "claude" }))] {
        rig.tell(Some(pi("p-1"))).unwrap();
        rig.tell(context).unwrap();
        assert_eq!(rig.host.get(CHILD, ROUTE), None);
        test_log::take();
        rig.answer("three");
        let journal = test_log::take();
        assert!(lines(&journal).is_empty());
        assert!(of(&journal, "codex.deliver").is_empty());
    }
    assert_eq!(rig.list().len(), 1, "only the first answer was stored");
}

/// 이전 경로를 끊지 못하면 보내지 않는다. 메시지가 가지 않았다고 확정되면 경로를 되돌리고, 갔는지 모르면 새
/// 경로를 둔다.
#[test]
fn a_tell_that_fails_does_not_leave_results_with_the_wrong_conversation() {
    let rig = Rig::new();
    rig.tell(Some(pi("p-1"))).unwrap();
    let before = rig.host.get(CHILD, ROUTE);
    assert!(before.is_some());

    rig.host.fail("surface.meta.unset");
    test_log::take();
    rig.tell(None).expect_err("the old route stays");
    assert!(of(&test_log::take(), "terminal.tell").is_empty());
    rig.host.fail.borrow_mut().clear();

    rig.host.fail("terminal.tell");
    rig.tell(None).expect_err("refused");
    assert_eq!(rig.host.get(CHILD, ROUTE), before);
    rig.tell(Some(codex())).expect_err("refused");
    assert_eq!(rig.host.get(CHILD, ROUTE), before);
    rig.host.fail.borrow_mut().clear();

    rig.host.time_out.borrow_mut().push("terminal.tell".into());
    rig.tell(None).expect_err("unknown");
    assert_eq!(rig.host.get(CHILD, ROUTE), None);
    test_log::take();
}

/// 결과 줄은 받는 pi의 새 턴을 연다. 자식이 부모에게 tell해도 부모의 결과를 자식에게 보내지 않아야 두 대화가 서로를
/// 끝없이 깨우지 않는다. 자기 자신에게 보낸 tell도 같으며, 그때 이전 경로는 지워진다.
#[test]
fn a_tell_back_along_the_route_does_not_close_a_loop() {
    let rig = Rig::new();
    rig.host.put(PARENT, "pi-gen", G);
    rig.host.put(5, "pi-gen", G);
    let tell = |from: u32, to: u32| {
        rig.call(
            "pi.tell",
            json!({ "surface": to, "caller_surface": from, "message": "m", "_tasty_context": pi("s") }),
        )
        .unwrap();
    };
    tell(PARENT, CHILD);
    assert!(rig.host.get(CHILD, ROUTE).is_some());
    tell(CHILD, PARENT);
    assert_eq!(rig.host.get(PARENT, ROUTE), None, "child to parent");
    // 5 → CHILD → PARENT로 가는 사슬의 끝에서 5에게 돌아오지 않는다.
    tell(CHILD, 5);
    assert!(rig.host.get(5, ROUTE).is_some());
    tell(5, PARENT);
    assert_eq!(rig.host.get(PARENT, ROUTE), None, "through a grandchild");
    tell(CHILD, CHILD);
    assert_eq!(rig.host.get(CHILD, ROUTE), None, "to itself");
    // 낡은 세대의 경로는 사슬이 아니다.
    tell(PARENT, CHILD);
    rig.host.put(CHILD, "pi-gen", "fedcba9876543210");
    tell(CHILD, PARENT);
    assert!(rig.host.get(PARENT, ROUTE).is_some(), "a stale route");
    test_log::take();
}

/// Codex가 부리는 PARENT가 CHILD를 부리는 상태. CHILD(또는 CHILD가 부리는 5)가 PARENT에 tell하면 고리가 된다.
fn rig_under_codex() -> (Rig, String) {
    let rig = Rig::new();
    rig.host.put(PARENT, "pi-gen", G);
    rig.host.put(5, "pi-gen", G);
    let codex = json!({ "gen": G, "to": "codex", "receiver": RECEIVER }).to_string();
    rig.host.put(PARENT, ROUTE, &codex);
    rig.tell(Some(pi("p-1"))).unwrap();
    tell_from(&rig, CHILD, 5).unwrap();
    test_log::take();
    (rig, codex)
}

fn tell_from(rig: &Rig, from: u32, to: u32) -> Result<Value, IpcMethodError> {
    rig.call(
        "pi.tell",
        json!({ "surface": to, "caller_surface": from, "message": "m", "_tasty_context": pi("c-1") }),
    )
}

/// 고리가 되는 tell은 대상의 이전 수신처를 지운다. 이 지시로 시작한 턴의 답이 이전에 지시한 대화로 가지 않는다.
#[test]
fn a_tell_that_would_close_a_loop_stops_the_return_to_the_earlier_receiver() {
    for from in [CHILD, 5, PARENT] {
        let (rig, _) = rig_under_codex();
        tell_from(&rig, from, PARENT).unwrap();
        assert_eq!(rig.host.get(PARENT, ROUTE), None, "from s{from}");
        let journal = test_log::take();
        let unset = journal
            .iter()
            .position(|(m, p)| {
                m == "surface.meta.unset" && p["key"] == ROUTE && p["surface_id"] == PARENT
            })
            .expect("the route is removed");
        assert!(unset < position(&journal, "terminal.tell"), "from s{from}");
        rig.call(
            "pi.hook",
            json!({
                "event": "settled", "surface": PARENT, "gen": G, "ord": 1, "aborted": false,
                "final_answer": "secret",
            }),
        )
        .expect("settled");
        let journal = test_log::take();
        assert!(of(&journal, "codex.deliver").is_empty(), "from s{from}");
        assert!(lines(&journal).is_empty(), "from s{from}");
        assert!(!rig.data.path().join(DIR).exists(), "no result file");
    }
}

#[test]
fn a_refused_tell_that_would_close_a_loop_restores_the_earlier_receiver() {
    for from in [CHILD, 5, PARENT] {
        let (rig, codex) = rig_under_codex();
        rig.host.fail("terminal.tell");
        tell_from(&rig, from, PARENT).expect_err("refused");
        assert_eq!(of(&test_log::take(), "surface.meta.unset").len(), 1);
        assert_eq!(rig.host.get(PARENT, ROUTE), Some(codex), "from s{from}");
    }
}

#[test]
fn a_tell_that_would_close_a_loop_is_not_sent_when_the_route_cannot_be_removed() {
    let (rig, codex) = rig_under_codex();
    rig.host.fail("surface.meta.unset");
    tell_from(&rig, CHILD, PARENT).expect_err("the old route stays");
    assert!(of(&test_log::take(), "terminal.tell").is_empty());
    assert_eq!(rig.host.get(PARENT, ROUTE), Some(codex));
}

/// A(CHILD)의 결과를 받던 B(PARENT)가 닫혀도 A는 살아 있는 C에 지시할 수 있다. B를 읽는 두 조회 사이에 닫혀도 같다.
/// 다른 조회 실패는 여전히 보내지 않는다.
#[test]
fn a_route_to_a_closed_surface_ends_the_loop_check() {
    const C: u32 = 5;
    for reads_before_close in [0, 1] {
        let rig = Rig::new();
        rig.host.put(C, "pi-gen", G);
        rig.host.put(PARENT, "pi-gen", G);
        rig.host.put(
            PARENT,
            ROUTE,
            &json!({ "gen": G, "to": "surface", "parent": 7, "session": "s" }).to_string(),
        );
        rig.tell(Some(pi("p-1"))).unwrap();
        rig.host.closed.set(Some((PARENT, reads_before_close)));
        test_log::take();
        let tell = || {
            rig.call(
                "pi.tell",
                json!({ "surface": C, "caller_surface": CHILD, "message": "m", "_tasty_context": pi("c-1") }),
            )
        };
        tell().expect("the closed surface ends the chain");
        let stored: Value = serde_json::from_str(&rig.host.get(C, ROUTE).unwrap()).unwrap();
        assert_eq!(
            stored,
            json!({ "gen": G, "to": "surface", "parent": CHILD, "session": "c-1" })
        );
        assert_eq!(of(&test_log::take(), "terminal.tell").len(), 1);

        rig.host.closed.set(None);
        rig.host.fail("surface.meta.get pi-result-route");
        tell().expect_err("an unknown route is not a closed surface");
        assert!(of(&test_log::take(), "terminal.tell").is_empty());
    }
}

#[test]
fn a_target_without_a_generation_gets_the_message_and_no_route() {
    let rig = Rig::new();
    rig.host.meta.borrow_mut().remove(&(CHILD, "pi-gen".into()));
    rig.tell(Some(pi("p-1"))).unwrap();
    assert_eq!(rig.host.get(CHILD, ROUTE), None);
    assert_eq!(of(&test_log::take(), "terminal.tell").len(), 1);
}

/// 세션 id는 결과 줄에 그대로 실린다. 실을 수 없는 값은 호스트를 부르기 전에 거절한다.
#[test]
fn a_pi_session_id_that_cannot_go_into_a_line_is_refused_before_any_host_call() {
    let rig = Rig::new();
    for session in [
        json!("a.b"),
        json!("a\nb"),
        json!(""),
        json!(3),
        Value::Null,
    ] {
        for (method, mut p) in [
            ("pi.tell", json!({ "surface": CHILD, "message": "m" })),
            ("pi.spawn", json!({ "surface": PARENT, "workspace": "w" })),
        ] {
            p["_tasty_context"] = json!({ "provider": "pi", "session_id": session });
            let err = rig.call(method, p).expect_err("refused");
            assert_eq!(err.code, -32602, "{method} {session}");
        }
    }
    assert!(test_log::take().is_empty());
}

// ---- spawn ----

fn spawn_params(context: Value) -> Value {
    json!({ "workspace": "w", "_tasty_context": context })
}

#[test]
fn a_spawn_from_a_pi_conversation_writes_the_route_before_the_start_line() {
    let rig = Rig::new();
    let mut p = spawn_params(pi("p-1"));
    p["surface"] = json!(PARENT);
    rig.call("pi.spawn", p).unwrap();
    let journal = test_log::take();
    let route = journal
        .iter()
        .position(|(m, p)| m == "surface.meta.set" && p["key"] == ROUTE)
        .expect("a route");
    assert!(route < position(&journal, "surface.send"));
    let stored: Value = serde_json::from_str(&rig.host.get(CHILD, ROUTE).unwrap()).unwrap();
    let generation = rig.host.get(CHILD, "pi-gen").unwrap();
    assert_eq!(
        stored,
        json!({ "gen": generation, "to": "surface", "parent": PARENT, "session": "p-1" })
    );
    // 턴 종료·입력 대기·종료 줄도 그대로 받는다.
    assert_eq!(of(&journal, "hook.set").len(), 3);
}

#[test]
fn a_start_line_the_host_refused_leaves_no_route() {
    let rig = Rig::new();
    rig.host.fail("surface.send");
    let mut p = spawn_params(pi("p-1"));
    p["surface"] = json!(PARENT);
    rig.call("pi.spawn", p).expect_err("refused");
    assert_eq!(rig.host.get(CHILD, ROUTE), None);
    test_log::take();
}

#[test]
fn other_callers_and_workflow_parents_spawn_without_a_route() {
    for p in [
        json!({ "surface": PARENT, "workspace": "w" }),
        json!({ "surface": PARENT, "workspace": "w", "_tasty_context": { "provider": "claude" } }),
        json!({ "parent_external": "run:1", "workspace": "w", "_tasty_context": pi("p-1") }),
        json!({ "parent_external": "run:1", "workspace": "w", "_tasty_context": codex() }),
    ] {
        let rig = Rig::new();
        rig.call("pi.spawn", p.clone()).unwrap();
        assert_eq!(rig.host.get(CHILD, ROUTE), None, "{p}");
        assert!(of(&test_log::take(), "codex.parent").is_empty(), "{p}");
    }
}

/// 데이터 폴더가 없으면 pi 부모의 지시는 결과 없이 진행한다. Codex 경로에는 폴더가 필요 없다.
#[test]
fn without_a_data_directory_only_codex_gets_results() {
    let mut rig = Rig::new();
    rig.memory = Memory::with_data_dir(None);
    rig.tell(Some(pi("p-1"))).unwrap();
    assert_eq!(rig.host.get(CHILD, ROUTE), None);
    rig.tell(Some(codex())).unwrap();
    test_log::take();
    assert_eq!(rig.answer("a")["host_call_failures"], 0);
    assert_eq!(of(&test_log::take(), "codex.deliver").len(), 1);
    let err = rig.call("pi.result", json!({})).expect_err("no folder");
    assert!(err.message.contains("no data directory"), "{}", err.message);
}

// ---- Codex 부모 ----

#[test]
fn a_spawn_from_codex_uses_the_parent_codex_names_and_arms_no_hook() {
    for (terminal_parent, origin, sent, shown) in [
        (
            json!({ "parent": PARENT }),
            Value::Null,
            json!({ "workspace": "w", "parent": PARENT }),
            Value::Null,
        ),
        (
            json!({ "parent_external": "codex:t" }),
            json!(4),
            json!({ "workspace": "w", "parent_external": "codex:t", "origin_surface": 4 }),
            json!("codex:t"),
        ),
    ] {
        let rig = Rig::new();
        *rig.host.codex_parent.borrow_mut() = json!({
            "receiver_id": RECEIVER, "terminal_parent": terminal_parent, "origin_surface": origin,
        });
        let got = rig.call("pi.spawn", spawn_params(codex())).unwrap();
        assert_eq!(got["parent_external"], shown);
        let journal = test_log::take();
        assert_eq!(
            of(&journal, "codex.parent"),
            [&json!({ "_tasty_context": codex() })]
        );
        assert_eq!(of(&journal, "terminal.spawn"), [&sent]);
        assert!(of(&journal, "hook.set").is_empty());
        let stored: Value = serde_json::from_str(&rig.host.get(CHILD, ROUTE).unwrap()).unwrap();
        assert_eq!(
            (&stored["to"], &stored["receiver"]),
            (&json!("codex"), &json!(RECEIVER))
        );
    }
}

#[test]
fn a_codex_parent_that_does_not_fit_stops_before_a_child_or_message() {
    let rig = Rig::new();
    let mut other = spawn_params(codex());
    other["surface"] = json!(PARENT + 1);
    let err = rig.call("pi.spawn", other).expect_err("mismatch");
    assert_eq!(err.code, -32602);
    let err = rig
        .call(
            "pi.tell",
            json!({ "surface": 77, "message": "m", "_tasty_context": codex() }),
        )
        .expect_err("not a child");
    assert_eq!(err.code, -32602);
    for reply in [
        json!({}),
        json!({ "receiver_id": "short", "terminal_parent": { "parent": 1 } }),
        json!({ "receiver_id": RECEIVER, "terminal_parent": {} }),
        json!({ "receiver_id": RECEIVER, "terminal_parent": { "parent": 1, "parent_external": "x" } }),
    ] {
        *rig.host.codex_parent.borrow_mut() = reply.clone();
        rig.call("pi.spawn", spawn_params(codex()))
            .expect_err("malformed");
    }
    rig.host.fail("codex.parent");
    let err = rig
        .call("pi.spawn", spawn_params(codex()))
        .expect_err("no codex plugin");
    assert!(err.message.contains("Codex plugin"), "{}", err.message);
    let journal = test_log::take();
    assert!(of(&journal, "terminal.spawn").is_empty());
    assert!(of(&journal, "terminal.tell").is_empty());
    assert_eq!(rig.host.get(CHILD, ROUTE), None);
}

#[test]
fn a_codex_parent_gets_the_body_once_before_the_turn_end() {
    let rig = Rig::new();
    rig.tell(Some(codex())).unwrap();
    test_log::take();
    assert_eq!(rig.answer("a")["host_call_failures"], 0);
    let journal = test_log::take();
    assert_eq!(
        of(&journal, "codex.deliver"),
        [&json!({
            "receiver_id": RECEIVER,
            "completion_key": format!("pi:s{CHILD}:{G}:1"),
            "provider": "pi",
            "child_surface": CHILD,
            "child_session": "c-1",
            "status": "turn_ended",
            "body": "a",
            "body_truncated": false,
        })]
    );
    assert!(position(&journal, "codex.deliver") < position(&journal, "surface.fire_hook"));
    assert!(rig.list().is_empty());
}

#[test]
fn a_long_body_goes_to_codex_cut_and_marked() {
    let rig = Rig::new();
    rig.tell(Some(codex())).unwrap();
    test_log::take();
    let answer = "가".repeat(BODY_MAX);
    rig.answer(&answer);
    let journal = test_log::take();
    let sent = of(&journal, "codex.deliver")[0];
    let body = sent["body"].as_str().unwrap();
    assert_eq!(body.len(), BODY_MAX / 3 * 3);
    assert!(answer.starts_with(body));
    assert_eq!(sent["body_truncated"], true);
}

#[test]
fn a_failed_codex_delivery_is_kept_and_the_turn_still_ends() {
    let rig = Rig::new();
    rig.tell(Some(codex())).unwrap();
    rig.host.fail("codex.deliver");
    test_log::take();
    assert_eq!(rig.answer("a")["host_call_failures"], 1);
    let journal = test_log::take();
    assert_eq!(of(&journal, "codex.deliver").len(), 1, "no retry");
    assert_eq!(of(&journal, "surface.fire_hook").len(), 1);
    assert_eq!(of(&journal, "agent.task_turn_report").len(), 1);
    let result = rig.only();
    assert_eq!(result["undelivered"], "codex_deliver_failed");
    assert_eq!(result["body"], "a");
    assert_eq!(result["parent_surface"], Value::Null);
}

// ---- result ----

#[test]
fn result_refuses_a_malformed_or_unknown_id_and_lists_without_bodies() {
    let rig = Rig::new();
    for (id, text) in [("../x", "Not a result ID"), (G, "No stored result")] {
        let err = rig
            .call("pi.result", json!({ "id": id }))
            .expect_err("refused");
        assert_eq!(err.code, -32602);
        assert!(err.message.contains(text), "{}", err.message);
    }
    rig.tell(Some(pi("p-1"))).unwrap();
    rig.answer("four");
    let list = rig.list();
    assert_eq!(list[0].get("body"), None);
    assert_eq!(list[0]["body_bytes"], 4);
    test_log::take();
}

/// 모든 언어의 결과 줄이 결과 id와 읽는 명령을 싣고, 세션이 다른 줄은 지시한 세션도 싣는다.
#[test]
fn every_language_keeps_the_id_and_the_command_in_the_result_line() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("lang");
    for code in tasty_i18n::BUILTIN_CODES {
        let tr = Translator::load(&dir, code);
        for key in ["pi.notify.result", "pi.notify.result_for_session"] {
            let text = tr.t(key);
            for token in ["{target}", "{id}", "{status}", "tasty pi result {id}"] {
                assert!(text.contains(token), "{code} {key} {token}");
            }
        }
        assert!(tr.t("pi.notify.result_for_session").contains("{session}"));
    }
}
