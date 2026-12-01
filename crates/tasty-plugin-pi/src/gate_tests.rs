//! spawn·tell과 완료 훅을 함께 돌려 부모 로그의 줄 수와 순서를 본다. 호스트는 상태·meta·훅을 기억하고, 발화한
//! 훅의 명령을 모아 두었다가 [`Rig::drain`]이 notify-done으로 실행한다. 자식의 활동은 hook 처리기가 할 일(활동
//! 순번 +1 뒤 상태 전이, 이벤트 발화)을 rig가 직접 흉내 낸다.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use serde_json::{Value, json};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::{PluginError, i18n::Translator};

use crate::notice::test_log;
use crate::notify::{ACTIVITY_SEQ_META_KEY, handle_notify_done, handle_tell};
use crate::start::{Fresh, handle_spawn};

const PARENT: u32 = 3;
const OTHER_PARENT: u32 = 4;
const CHILD: u32 = 5;

#[derive(Debug, Clone)]
struct Hook {
    id: u64,
    surface: u32,
    event: String,
    command: String,
}

/// 호출 하나가 일어날 때 이벤트를 발화시키는 장치. `n`번째 `method` 호출 직전(앞) 또는 직후(뒤)에 발화한다.
struct Trigger {
    method: &'static str,
    n: usize,
    after: bool,
    event: &'static str,
    seen: usize,
}

#[derive(Default)]
struct GateHost {
    states: RefCell<HashMap<u32, String>>,
    meta: RefCell<HashMap<(u32, String), String>>,
    hooks: RefCell<Vec<Hook>>,
    next_id: RefCell<u64>,
    queued: RefCell<Vec<String>>,
    alive: RefCell<HashSet<u32>>,
    fail_unset: RefCell<bool>,
    trigger: RefCell<Option<Trigger>>,
}

impl GateHost {
    /// 완료 그룹의 훅 (id, 이벤트, 명령). 같은 명령으로 다시 건 훅을 id로 구별한다.
    fn done_hooks(&self) -> Vec<(u64, String, String)> {
        self.hooks
            .borrow()
            .iter()
            .filter(|h| h.command.starts_with("tasty pi notify-done "))
            .map(|h| (h.id, h.event.clone(), h.command.clone()))
            .collect()
    }

    /// 완료 그룹의 훅 (id, 이벤트).
    fn done_ids(&self) -> Vec<(u64, String)> {
        self.done_hooks()
            .into_iter()
            .map(|(id, event, _)| (id, event))
            .collect()
    }

    /// 대상 정리: 셸이 끝난 surface가 닫혀 훅 목록이 비고 더는 살아 있지 않다.
    fn clean_up(&self, surface: u32) {
        self.hooks.borrow_mut().retain(|h| h.surface != surface);
        self.alive.borrow_mut().remove(&surface);
    }

    /// 대상의 그 이벤트 훅을 발화한다. once 훅은 목록에서 빠지고 명령은 실행 대기열에 들어간다.
    fn fire(&self, surface: u32, event: &str) {
        let mut hooks = self.hooks.borrow_mut();
        for h in hooks
            .iter()
            .filter(|h| h.surface == surface && h.event == event)
        {
            self.queued.borrow_mut().push(h.command.clone());
        }
        hooks.retain(|h| !(h.surface == surface && h.event == event));
    }

    fn check_trigger(&self, method: &str, after: bool) {
        let mut trigger = self.trigger.borrow_mut();
        let Some(t) = trigger.as_mut() else { return };
        if t.method != method {
            return;
        }
        if !after {
            t.seen += 1;
        }
        if t.seen == t.n && t.after == after {
            let event = t.event;
            *trigger = None;
            drop(trigger);
            self.fire(CHILD, event);
        }
    }

    fn answer(&self, method: &str, p: &Value) -> Result<Value, PluginError> {
        let surface = |key: &str| p[key].as_u64().unwrap_or(0) as u32;
        Ok(match method {
            "terminal.state" => {
                json!({ "state": self.states.borrow().get(&surface("surface")).cloned() })
            }
            "terminal.tell" => json!({ "sent": true }),
            "surface.meta.get" => {
                let key = (surface("surface_id"), p["key"].as_str().unwrap().to_owned());
                json!({ "value": self.meta.borrow().get(&key).cloned() })
            }
            "surface.meta.set" => {
                let key = (surface("surface_id"), p["key"].as_str().unwrap().to_owned());
                let value = p["value"].as_str().unwrap().to_owned();
                self.meta.borrow_mut().insert(key, value);
                json!({})
            }
            "hook.set" => {
                let mut id = self.next_id.borrow_mut();
                *id += 1;
                assert_eq!(p["once"], json!(true), "completion hooks are once");
                self.hooks.borrow_mut().push(Hook {
                    id: *id,
                    surface: surface("surface_id"),
                    event: p["event"].as_str().unwrap().into(),
                    command: p["command"].as_str().unwrap().into(),
                });
                json!({ "id": *id })
            }
            "hook.list" => {
                let s = surface("surface_id");
                Value::Array(
                    self.hooks
                        .borrow()
                        .iter()
                        .filter(|h| h.surface == s)
                        .map(|h| json!({ "id": h.id, "event": h.event, "command": h.command }))
                        .collect(),
                )
            }
            "hook.unset" => {
                if *self.fail_unset.borrow() {
                    return Err(PluginError::HostCall {
                        method: method.to_owned(),
                        message: "busy".to_owned(),
                        code: None,
                    });
                }
                let id = p["hook_id"].as_u64().unwrap();
                self.hooks.borrow_mut().retain(|h| h.id != id);
                json!({})
            }
            "terminal.spawn" => {
                // 새 자식 터미널. 셸만 있고 아직 활동이 없다.
                self.alive.borrow_mut().insert(CHILD);
                json!({ "child_surface_id": CHILD })
            }
            "surface.locate" => {
                json!({ "exists": self.alive.borrow().contains(&surface("surface_id")) })
            }
            "session.issue" => json!({ "token": "tok" }),
            _ => json!({}),
        })
    }
}

impl HostCall for GateHost {
    fn call(&self, method: &str, p: Value) -> Result<Value, PluginError> {
        self.check_trigger(method, false);
        let reply = self.answer(method, &p);
        self.check_trigger(method, true);
        reply
    }
}

/// 명령 문자열을 notify-done 요청 인자로 바꾼다. CLI가 하는 일과 같다.
fn params_of(command: &str) -> Value {
    let mut words = command
        .strip_prefix("tasty pi notify-done ")
        .expect("notify-done command")
        .split_whitespace();
    let mut params = serde_json::Map::new();
    while let (Some(flag), Some(value)) = (words.next(), words.next()) {
        let name = flag.trim_start_matches("--").replace('-', "_");
        let value = value
            .parse::<u64>()
            .map_or_else(|_| json!(value), |n| json!(n));
        params.insert(name, value);
    }
    Value::Object(params)
}

struct Fixed(PathBuf);

impl Fresh for Fixed {
    fn generation(&self) -> std::io::Result<String> {
        Ok("0123456789abcdef".to_owned())
    }

    fn session_id(&self) -> String {
        "6f1c2a8e-3b4d-4e5f-8a9b-0c1d2e3f4a5b".to_owned()
    }

    fn prompt_dir(&self) -> PathBuf {
        self.0.clone()
    }

    fn current_dir(&self) -> std::io::Result<PathBuf> {
        Err(std::io::Error::other("the rig uses an absolute folder"))
    }
}

struct Rig {
    host: GateHost,
    tr: Translator,
    dir: tempfile::TempDir,
}

impl Rig {
    fn new() -> Self {
        let host = GateHost::default();
        host.alive.borrow_mut().insert(CHILD);
        test_log::take();
        Self {
            host,
            tr: Translator::load(
                &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("lang"),
                "en",
            ),
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn set_state(&self, state: &str) {
        self.host
            .states
            .borrow_mut()
            .insert(CHILD, state.to_owned());
    }

    /// 새 활동(턴 시작): 순번 +1 뒤 active.
    fn activity(&self) {
        let key = (CHILD, ACTIVITY_SEQ_META_KEY.to_owned());
        let mut meta = self.host.meta.borrow_mut();
        let seq: u64 = meta.get(&key).map_or(0, |v| v.parse().unwrap());
        meta.insert(key, (seq + 1).to_string());
        drop(meta);
        self.set_state("active");
    }

    /// 턴 종료: idle로 바꾸고 `pi-idle`을 발화한다. 순번은 올리지 않는다.
    fn end_turn(&self) {
        self.set_state("idle");
        self.host.fire(CHILD, "pi-idle");
    }

    fn wait_input(&self) {
        self.set_state("needs_input");
        self.host.fire(CHILD, "needs-input");
    }

    /// 터미널 셸이 끝났다. 호스트가 `process-exit`을 발화한다.
    fn exit(&self) {
        self.set_state("exited");
        self.host.alive.borrow_mut().remove(&CHILD);
        self.host.fire(CHILD, "process-exit");
    }

    fn turn(&self) {
        self.activity();
        self.end_turn();
    }

    fn tell_from(&self, caller: u32) {
        let params = json!({ "surface": CHILD, "message": "go", "caller_surface": caller });
        handle_tell(&self.host, &params, &self.tr).expect("tell");
    }

    fn tell(&self) {
        self.tell_from(PARENT);
    }

    fn spawn(&self) {
        let params = json!({ "surface": PARENT, "workspace": "1", "prompt": "go" });
        handle_spawn(
            &self.host,
            &params,
            &self.tr,
            &Fixed(self.dir.path().to_owned()),
            &crate::hook::Memory::default(),
        )
        .expect("spawn");
    }

    fn take_queued(&self) -> Vec<String> {
        self.host.queued.borrow_mut().drain(..).collect()
    }

    /// 대기열의 명령을 차례로 실행하고 부모 로그 줄 (부모, 줄)을 돌려준다. 앞서 읽지 않은 줄(예: tell이 쓴 줄)도
    /// 버리지 않고 함께 돌려준다.
    fn drain_from(&self) -> Vec<(u64, String)> {
        let queued = self.take_queued();
        for command in &queued {
            handle_notify_done(&self.host, &params_of(command), &self.tr).expect("notify-done");
        }
        lines()
    }

    /// 대기열을 실행하고 이 부모(PARENT)의 줄만 돌려준다.
    fn drain(&self) -> Vec<String> {
        self.drain_from()
            .into_iter()
            .map(|(caller, line)| {
                assert_eq!(caller, u64::from(PARENT), "{line}");
                line
            })
            .collect()
    }

    /// 명령 하나를 실행하고 응답을 돌려준다.
    fn run(&self, command: &str) -> Value {
        handle_notify_done(&self.host, &params_of(command), &self.tr).expect("notify-done")
    }
}

/// 순서 기록에서 부모 로그 줄만 꺼낸다.
fn lines() -> Vec<(u64, String)> {
    test_log::take()
        .into_iter()
        .filter(|(m, _)| m == test_log::APPEND)
        .map(|(_, v)| {
            (
                v["caller_surface"].as_u64().unwrap(),
                v["line"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn arm_of(command: &str) -> u64 {
    params_of(command)["arm"].as_u64().unwrap()
}

const SPAWN_DONE: &str = "[info] surface 5 finished its turn (via spawn)";
const TELL_DONE: &str = "[info] surface 5 finished its turn (via tell)";
const TELL_WAIT: &str = "[warning] surface 5 is waiting for input (via tell)";
const TELL_EXIT: &str = "[error] surface 5 exited (via tell)";

#[test]
fn spawn_notices_its_first_turn_once_and_an_exit_after_the_hook_is_set() {
    let rig = Rig::new();
    rig.spawn();
    assert_eq!(rig.host.done_hooks().len(), 3);
    rig.turn();
    assert_eq!(rig.drain(), [SPAWN_DONE]);
    rig.turn();
    assert!(rig.drain().is_empty(), "a turn the child opens on its own");
    rig.exit();
    assert_eq!(rig.drain(), ["[error] surface 5 exited (via spawn)"]);
    assert!(
        rig.host.done_hooks().is_empty(),
        "a gone target keeps no hooks"
    );
}

#[test]
fn one_finished_turn_line_per_tell() {
    let rig = Rig::new();
    rig.set_state("idle");
    rig.tell();
    // 새 활동 없이 idle이 다시 발화해도 줄이 없고 같은 무장이 남는다. 다시 건 턴 종료 훅은 새 id다.
    let armed = rig.host.done_hooks();
    rig.end_turn();
    assert!(rig.drain().is_empty());
    let (pi_idle, rest): (Vec<_>, Vec<_>) = rig
        .host
        .done_hooks()
        .into_iter()
        .partition(|h| h.1 == "pi-idle");
    assert_eq!(rest, armed[1..], "the input and exit hooks stay");
    assert_eq!(
        pi_idle,
        [(4, armed[0].1.clone(), armed[0].2.clone())],
        "the same turn end command is set again"
    );
    rig.turn();
    assert_eq!(rig.drain(), [TELL_DONE]);
    rig.turn();
    assert!(rig.drain().is_empty());
}

/// 입력 대기 → 답하는 tell → 턴 종료가 각각 한 줄이다. 답하는 tell 자체는 줄을 쓰지 않는다.
#[test]
fn an_input_wait_then_the_answer_then_the_turn_end_each_write_one_line_in_order() {
    let rig = Rig::new();
    rig.tell();
    rig.activity();
    rig.wait_input();
    assert_eq!(rig.drain(), [TELL_WAIT]);
    rig.tell();
    assert!(lines().is_empty(), "the answering tell writes nothing");
    assert!(rig.drain().is_empty(), "nothing fired yet");
    rig.end_turn();
    assert_eq!(rig.drain(), [TELL_DONE]);
}

#[test]
fn the_same_turn_end_command_run_twice_writes_one_line() {
    let rig = Rig::new();
    rig.tell();
    rig.turn();
    let queued = rig.take_queued();
    assert_eq!(queued.len(), 1);
    rig.host
        .queued
        .borrow_mut()
        .extend([queued[0].clone(), queued[0].clone()]);
    assert_eq!(rig.drain(), [TELL_DONE]);
}

/// 새 tell이 다시 무장한 뒤 늦게 실행된 이전 무장의 명령은 줄을 쓰지 않고 새 무장을 건드리지 않는다.
#[test]
fn a_late_command_of_a_replaced_arm_writes_nothing() {
    let rig = Rig::new();
    rig.tell();
    rig.turn();
    let late = rig.take_queued();
    rig.tell();
    let armed = rig.host.done_hooks();
    rig.host.queued.borrow_mut().extend(late);
    assert!(rig.drain().is_empty());
    assert_eq!(rig.host.done_hooks(), armed);
}

/// 진행 중이거나 입력을 기다리는 대상에 보낸 tell은 지금 턴과 다음 턴의 끝을 모두 알린다.
#[test]
fn a_tell_to_a_running_or_waiting_target_notices_this_turn_and_the_next() {
    for state in ["active", "needs_input"] {
        let rig = Rig::new();
        rig.activity();
        rig.set_state(state);
        rig.tell();
        rig.end_turn();
        assert_eq!(rig.drain(), [TELL_DONE], "{state}");
        rig.turn();
        assert_eq!(rig.drain(), [TELL_DONE], "{state}");
        rig.turn();
        assert!(rig.drain().is_empty(), "{state}");
    }
}

#[test]
fn a_gone_target_is_not_rearmed_and_loses_its_hooks() {
    let rig = Rig::new();
    rig.tell();
    rig.activity();
    rig.exit();
    assert_eq!(rig.drain(), [TELL_EXIT]);
    assert!(rig.host.done_hooks().is_empty());
}

#[test]
fn two_parents_telling_one_child_each_get_their_own_line() {
    let rig = Rig::new();
    rig.tell_from(PARENT);
    rig.tell_from(OTHER_PARENT);
    assert_eq!(rig.host.done_hooks().len(), 6);
    rig.turn();
    let mut got = rig.drain_from();
    got.sort();
    assert_eq!(
        got,
        [
            (u64::from(PARENT), TELL_DONE.to_owned()),
            (u64::from(OTHER_PARENT), TELL_DONE.to_owned()),
        ]
    );
}

/// tell 교체 중 PTY 종료. 첫 tell은 훅 1~3, 둘째 tell은 4~6을 건다. (가) 이전 exit 훅 해제 전: 그 명령은 새 무장이
/// 보이면 줄 없이 끝나고, 대상 정리로 훅과 surface가 없어진 뒤면 한 줄이고 아무것도 다시 걸지 않는다. (나) 이전
/// exit 해제 뒤 새 exit 설정 전: 발화할 훅이 없어 줄이 없다. (다) 새 exit 설정 뒤 정리 전: 한 줄이고 대상이 아직
/// 있으므로 같은 무장의 exit 훅을 새 id로 다시 건다. 구간마다 부모 줄과 남은 훅 id 전체를 본다.
#[test]
fn an_exit_during_a_tell_replacement_depends_on_which_exit_hook_is_set() {
    let new_arm = || {
        vec![
            (4, "pi-idle".to_owned()),
            (5, "needs-input".to_owned()),
            (6, "process-exit".to_owned()),
        ]
    };
    // (가) arm은 hook.list 뒤에 이전 훅을 해제한다. 첫 hook.list 직후에 발화시킨다.
    for cleanup in [false, true] {
        let rig = Rig::new();
        rig.tell();
        *rig.host.trigger.borrow_mut() = Some(Trigger {
            method: "hook.list",
            n: 1,
            after: true,
            event: "process-exit",
            seen: 0,
        });
        rig.tell();
        assert!(
            rig.host.trigger.borrow().is_none(),
            "the exit was injected during the tell"
        );
        assert_eq!(rig.host.done_ids(), new_arm(), "cleanup {cleanup}");
        assert_eq!(rig.host.queued.borrow().len(), 1, "the old exit command");
        if cleanup {
            rig.host.clean_up(CHILD);
            assert_eq!(rig.drain(), [TELL_EXIT]);
            assert_eq!(rig.host.done_ids(), vec![], "nothing set again");
        } else {
            assert!(rig.drain().is_empty());
            assert_eq!(rig.host.done_ids(), new_arm());
        }
    }

    // (나) 이전 훅 셋을 해제한 뒤, 새 훅을 걸기 전.
    let rig = Rig::new();
    rig.tell();
    *rig.host.trigger.borrow_mut() = Some(Trigger {
        method: "hook.unset",
        n: 3,
        after: true,
        event: "process-exit",
        seen: 0,
    });
    rig.tell();
    assert!(
        rig.host.trigger.borrow().is_none(),
        "the exit was injected during the tell"
    );
    assert!(rig.host.queued.borrow().is_empty(), "no exit hook to fire");
    assert!(rig.drain().is_empty());
    assert_eq!(rig.host.done_ids(), new_arm());

    // (다) 새 exit 훅(세 번째 hook.set)을 건 뒤.
    let rig = Rig::new();
    rig.tell();
    *rig.host.trigger.borrow_mut() = Some(Trigger {
        method: "hook.set",
        n: 3,
        after: true,
        event: "process-exit",
        seen: 0,
    });
    rig.tell();
    assert!(
        rig.host.trigger.borrow().is_none(),
        "the exit was injected during the tell"
    );
    assert_eq!(
        rig.host.done_ids(),
        vec![(4, "pi-idle".to_owned()), (5, "needs-input".to_owned())]
    );
    assert_eq!(rig.drain(), [TELL_EXIT]);
    assert_eq!(
        rig.host.done_ids(),
        vec![
            (4, "pi-idle".to_owned()),
            (5, "needs-input".to_owned()),
            (7, "process-exit".to_owned()),
        ]
    );
}

/// 이전 무장 해제가 실패해 두 무장이 함께 남으면 먼저 처리된 명령의 무장이 물러난다. 새 무장의 명령이 먼저면
/// 새 무장이 사라진다(공용 판정의 현재 동작 기록).
#[test]
fn when_two_arms_coexist_the_first_command_processed_retires_its_own_arm() {
    for new_first in [false, true] {
        let rig = Rig::new();
        rig.tell();
        let old = arm_of(&rig.host.done_hooks()[0].2);
        *rig.host.fail_unset.borrow_mut() = true;
        rig.tell();
        *rig.host.fail_unset.borrow_mut() = false;
        let arms: HashSet<u64> = rig.host.done_hooks().iter().map(|h| arm_of(&h.2)).collect();
        assert_eq!(arms.len(), 2);
        let new = *arms.iter().find(|a| **a != old).unwrap();
        rig.turn();
        let mut queued = rig.take_queued();
        assert_eq!(queued.len(), 2);
        queued.sort_by_key(|c| (arm_of(c) == new) != new_first);
        rig.host.queued.borrow_mut().extend(queued);
        assert_eq!(rig.drain(), [TELL_DONE], "new first: {new_first}");
        let survivor = if new_first { old } else { new };
        let left: Vec<(String, u64)> = rig
            .host
            .done_hooks()
            .iter()
            .map(|h| (h.1.clone(), arm_of(&h.2)))
            .collect();
        assert_eq!(
            left,
            [
                ("needs-input".to_owned(), survivor),
                ("process-exit".to_owned(), survivor),
            ],
            "new first: {new_first}"
        );
    }
}

/// 두 무장의 exit 명령을 한 PTY 종료가 함께 꺼낸 뒤 대상 정리로 훅이 비면 두 줄이다. 정리 전이면 먼저 처리된
/// 쪽이 물러나 한 줄이다.
#[test]
fn two_exit_commands_from_one_exit_write_two_lines_only_after_cleanup() {
    for (cleanup, want) in [(true, 2), (false, 1)] {
        for reverse in [false, true] {
            let rig = Rig::new();
            rig.tell();
            *rig.host.fail_unset.borrow_mut() = true;
            rig.tell();
            *rig.host.fail_unset.borrow_mut() = false;
            rig.exit();
            let mut queued = rig.take_queued();
            assert_eq!(queued.len(), 2);
            if reverse {
                queued.reverse();
            }
            if cleanup {
                rig.host.clean_up(CHILD);
            }
            rig.host.queued.borrow_mut().extend(queued);
            assert_eq!(
                rig.drain(),
                vec![TELL_EXIT; want],
                "cleanup {cleanup} reverse {reverse}"
            );
        }
    }
}

/// tell 뒤 턴이 끝나 idle이 발화했지만, 처리 전에 다음 턴이 입력 대기에 이르렀다. 늦은 idle은 줄 없이 같은
/// 무장의 idle을 다시 걸고, input은 warning 한 줄이다. 다음 실제 턴 종료에 한 줄, 그다음 턴은 줄이 없다.
#[test]
fn a_late_turn_end_behind_an_input_wait_keeps_the_next_turn_end() {
    let rig = Rig::new();
    rig.tell();
    rig.turn();
    rig.activity();
    rig.wait_input();
    assert_eq!(rig.drain(), [TELL_WAIT]);
    assert!(
        rig.host.done_hooks().iter().any(|h| h.1 == "pi-idle"),
        "the turn end hook is set again"
    );
    rig.end_turn();
    assert_eq!(rig.drain(), [TELL_DONE]);
    rig.turn();
    assert!(rig.drain().is_empty());
}

/// 같은 무장의 input과 idle이 모두 발화한 뒤 늦게 처리되면, 처리 시점에 이미 idle이므로 input은 줄이 없고
/// idle은 한 줄이다.
#[test]
fn a_late_input_run_after_the_turn_ended_writes_nothing() {
    let rig = Rig::new();
    rig.tell();
    rig.activity();
    rig.wait_input();
    rig.end_turn();
    assert_eq!(rig.drain(), [TELL_DONE]);
}

/// 두 번 알리는 무장의 첫 완료에서 쓰기가 실패하면 `written:false`이고 다음 턴 종료 훅을 건다. 같은 원래 명령을
/// 곧바로 다시 처리하면 쓰기도 재등록도 하지 않는다.
#[test]
fn a_failed_write_on_the_first_end_of_a_twice_arm_is_not_retried() {
    let rig = Rig::new();
    rig.activity();
    rig.tell();
    rig.end_turn();
    let queued = rig.take_queued();
    assert_eq!(queued.len(), 1);
    test_log::take();
    test_log::fail_next_append();
    assert_eq!(rig.run(&queued[0]), json!({ "written": false }));
    assert!(lines().is_empty());
    let idle: Vec<String> = rig
        .host
        .done_hooks()
        .into_iter()
        .filter(|h| h.1 == "pi-idle")
        .map(|h| h.2)
        .collect();
    assert_eq!(idle.len(), 1);
    let next = params_of(&idle[0]);
    assert_eq!(
        (next["event"].clone(), next["done_from"].clone()),
        (json!("idle"), json!(2))
    );
    assert_eq!(next["arm"], params_of(&queued[0])["arm"]);

    let before = rig.host.done_hooks();
    test_log::take();
    assert_eq!(rig.run(&queued[0]), json!({ "written": false }));
    assert!(lines().is_empty(), "no write");
    assert_eq!(rig.host.done_hooks(), before, "nothing set again");
}
