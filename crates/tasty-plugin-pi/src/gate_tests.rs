//! spawn·tell과 완료 훅을 함께 돌려 부모 로그의 줄 수와 순서를 본다. 호스트는 상태·meta·훅을 기억하고, 발화한
//! 훅의 명령을 모아 두었다가 [`Rig::drain`]이 notify-done으로 실행한다. 자식의 활동은 실제 hook 처리기
//! (`pi.hook`)에 보고를 넣어 만든다. 호스트 호출과 부모 로그 쓰기 시도는 `test_log` 한 기록에 남는다.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use serde_json::{Value, json};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::{IpcMethodError, PluginError, i18n::Translator};
use tasty_utils::target::unowned_target_message;

use crate::hook::{Memory, handle_hook};
use crate::notice::test_log;
use crate::notify::{ACTIVITY_SEQ_META_KEY, handle_notify_done, handle_tell};
use crate::start::{Fresh, handle_spawn};

const PARENT: u32 = 3;
const OTHER_PARENT: u32 = 4;
const CHILD: u32 = 5;
/// tell 전용 시험의 자식 세대.
const G: &str = "0123456789abcdef";
/// spawn이 만드는 세대.
const SPAWN_G: &str = "a1b2c3d4e5f60718";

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

/// 사라진 surface를 묻는 호출에 대한 답.
///
/// - GUI: 셸이 끝난 surface의 `terminal.*`·`surface.meta.*`를 공용 거절로 답한다. 정리 전부터 거절하는 것은 이
///   대역의 단순화다(실제 GUI는 열린 surface를 기준으로 가려 정리 뒤부터 거절한다).
/// - headless: `terminal.*`에는 엔진이 답하고, 정리된 surface의 `surface.meta.*`는 공용 거절로 답한다.
///
/// 실제 호스트와 이 대역이 두 모드에서 같게 재는 것은 정리된 surface의 `surface.meta.*` 거절이다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gone {
    Headless,
    Gui,
}

struct GateHost {
    states: RefCell<HashMap<u32, String>>,
    meta: RefCell<HashMap<(u32, String), String>>,
    hooks: RefCell<Vec<Hook>>,
    next_id: RefCell<u64>,
    queued: RefCell<Vec<String>>,
    alive: RefCell<HashSet<u32>>,
    /// 정리된(닫힌) surface. 셸 종료(`alive`)와 따로 센다.
    cleaned: RefCell<HashSet<u32>>,
    fail_unset: RefCell<bool>,
    trigger: RefCell<Option<Trigger>>,
    /// 화면 알림 요청 (surface, kind).
    completions: RefCell<Vec<(u32, String)>>,
    /// 마지막으로 보낸 실행 줄.
    sent: RefCell<Option<String>>,
    gone: Cell<Gone>,
    /// 다음 호출 번호. SDK는 거절된 호출을 `call#<번호>`로 표시한다.
    next_call: Cell<u64>,
    /// 다음 조회 한 번을 저장값과 무관하게 성공 null로 답할 meta 키.
    null_reads: RefCell<Vec<String>>,
}

impl Default for GateHost {
    fn default() -> Self {
        Self {
            states: RefCell::default(),
            meta: RefCell::default(),
            hooks: RefCell::default(),
            next_id: RefCell::default(),
            queued: RefCell::default(),
            alive: RefCell::default(),
            cleaned: RefCell::default(),
            fail_unset: RefCell::default(),
            trigger: RefCell::default(),
            completions: RefCell::default(),
            sent: RefCell::default(),
            gone: Cell::new(Gone::Headless),
            next_call: Cell::new(1),
            null_reads: RefCell::default(),
        }
    }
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

    /// 대상 정리: 셸이 끝난 surface가 닫혀 훅 목록과 meta가 비고 더는 살아 있지 않다.
    fn clean_up(&self, surface: u32) {
        self.hooks.borrow_mut().retain(|h| h.surface != surface);
        self.meta.borrow_mut().retain(|(s, _), _| *s != surface);
        self.alive.borrow_mut().remove(&surface);
        self.cleaned.borrow_mut().insert(surface);
    }

    /// 대상의 그 이벤트 훅을 발화한다. once 훅은 목록에서 빠지고 명령은 실행 대기열에 들어간다. 발화한 수를
    /// 돌려준다.
    fn fire(&self, surface: u32, event: &str) -> usize {
        let mut hooks = self.hooks.borrow_mut();
        let mut fired = 0;
        for h in hooks
            .iter()
            .filter(|h| h.surface == surface && h.event == event)
        {
            self.queued.borrow_mut().push(h.command.clone());
            fired += 1;
        }
        hooks.retain(|h| !(h.surface == surface && h.event == event));
        fired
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

    fn state(&self, surface: u32) -> Option<String> {
        self.states.borrow().get(&surface).cloned()
    }

    fn completions_of(&self, kind: &str) -> usize {
        self.completions
            .borrow()
            .iter()
            .filter(|c| c.1 == kind)
            .count()
    }

    fn answer(&self, call_id: u64, method: &str, p: &Value) -> Result<Value, PluginError> {
        let surface = |key: &str| p[key].as_u64().unwrap_or(0) as u32;
        let meta = matches!(
            method,
            "surface.meta.get" | "surface.meta.set" | "surface.meta.unset"
        );
        let target = match method {
            "terminal.state" | "terminal.tell" | "terminal.set_state" => Some(surface("surface")),
            _ if meta => Some(surface("surface_id")),
            _ => None,
        };
        let refused = |s: u32| match self.gone.get() {
            Gone::Gui => !self.alive.borrow().contains(&s),
            Gone::Headless => meta && self.cleaned.borrow().contains(&s),
        };
        if let Some(s) = target
            && s == CHILD
            && refused(s)
        {
            return Err(PluginError::HostCall {
                method: format!("call#{call_id}"),
                message: unowned_target_message("surface", s.into(), method),
                code: Some(-32602),
            });
        }
        Ok(match method {
            "terminal.state" => {
                let s = surface("surface");
                // 등록 자식의 기본 상태는 active다. 셸이 끝난 surface는 exited다.
                let state = if self.alive.borrow().contains(&s) {
                    self.state(s).unwrap_or_else(|| "active".to_owned())
                } else {
                    "exited".to_owned()
                };
                json!({ "state": state })
            }
            "terminal.tell" => {
                // 등록 자식에 입력을 보내면 호스트가 idle·needs_input을 지운다.
                let s = surface("surface");
                self.states.borrow_mut().remove(&s);
                json!({ "sent": true, "surface_id": s })
            }
            "terminal.set_state" => {
                let state = p["state"].as_str().unwrap();
                assert!(["idle", "active", "needs_input"].contains(&state), "{p}");
                self.states
                    .borrow_mut()
                    .insert(surface("surface"), state.to_owned());
                json!({ "surface_id": surface("surface") })
            }
            "surface.fire_hook" => {
                let fired = self.fire(surface("surface_id"), p["event"].as_str().unwrap());
                json!({ "fired": fired })
            }
            "surface.completion" => {
                self.completions.borrow_mut().push((
                    surface("surface_id"),
                    p["kind"].as_str().unwrap().to_owned(),
                ));
                json!({})
            }
            "surface.meta.get" => {
                let key = (surface("surface_id"), p["key"].as_str().unwrap().to_owned());
                let mut nulls = self.null_reads.borrow_mut();
                if let Some(at) = nulls.iter().position(|k| *k == key.1) {
                    nulls.remove(at);
                    json!({ "value": null })
                } else {
                    json!({ "value": self.meta.borrow().get(&key).cloned() })
                }
            }
            "surface.meta.set" => {
                let key = (surface("surface_id"), p["key"].as_str().unwrap().to_owned());
                let value = p["value"].as_str().unwrap().to_owned();
                self.meta.borrow_mut().insert(key, value);
                json!({})
            }
            "surface.meta.unset" => {
                let key = (surface("surface_id"), p["key"].as_str().unwrap().to_owned());
                self.meta.borrow_mut().remove(&key);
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
                        method: "call#0".to_owned(),
                        message: "busy".to_owned(),
                        code: None,
                    });
                }
                let id = p["hook_id"].as_u64().unwrap();
                self.hooks.borrow_mut().retain(|h| h.id != id);
                json!({})
            }
            "workspace.create" => {
                // 새 workspace의 첫 터미널. 셸만 있고 아직 활동이 없다.
                self.alive.borrow_mut().insert(CHILD);
                self.cleaned.borrow_mut().remove(&CHILD);
                json!({ "id": 1, "surface_id": CHILD })
            }
            "terminal.spawn" => {
                // 새 자식 터미널. 셸만 있고 아직 활동이 없다.
                self.alive.borrow_mut().insert(CHILD);
                self.cleaned.borrow_mut().remove(&CHILD);
                json!({ "child_surface_id": CHILD })
            }
            "surface.send" => {
                *self.sent.borrow_mut() = Some(p["text"].as_str().unwrap().to_owned());
                json!({})
            }
            "surface.locate" => {
                json!({ "exists": self.alive.borrow().contains(&surface("surface_id")) })
            }
            "session.issue" => json!({ "token": "tok" }),
            "terminal.children" => json!({ "children": [] }),
            "settings.get_plugin_setting" => json!({ "value": null }),
            other => panic!("the rig does not model {other} {p}"),
        })
    }
}

impl HostCall for GateHost {
    fn call(&self, method: &str, p: Value) -> Result<Value, PluginError> {
        test_log::host_call(method, &p);
        let call_id = self.next_call.get();
        self.next_call.set(call_id + 1);
        self.check_trigger(method, false);
        let reply = self.answer(call_id, method, &p);
        self.check_trigger(method, true);
        reply
    }
}

/// notify-done 인자의 선언 타입. 매니페스트에서 읽는다.
fn declared_types() -> HashMap<String, (String, String)> {
    let manifest: toml::Table = include_str!("../tasty-plugin.toml").parse().unwrap();
    manifest["contributes"]["cli"][0]["arg_groups"]["notify_done_args"]["flags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["flag"].as_str().unwrap().to_owned(),
                (
                    f["name"].as_str().unwrap().to_owned(),
                    f["type"].as_str().unwrap().to_owned(),
                ),
            )
        })
        .collect()
}

/// 명령 문자열을 notify-done 요청 인자로 바꾼다. CLI처럼 선언 타입대로 읽고(u32는 u32, i64는 i64), 읽지 못하면
/// CLI가 거절하므로 시험이 실패한다.
fn params_of(command: &str) -> Value {
    let types = declared_types();
    let mut words = command
        .strip_prefix("tasty pi notify-done ")
        .expect("notify-done command")
        .split_whitespace();
    let mut params = serde_json::Map::new();
    while let (Some(flag), Some(value)) = (words.next(), words.next()) {
        let (name, kind) = types
            .get(flag)
            .unwrap_or_else(|| panic!("undeclared flag {flag} in {command}"));
        let value = match kind.as_str() {
            "u32" => json!(value.parse::<u32>().expect("u32")),
            "i64" => json!(value.parse::<i64>().expect("i64")),
            "string" => json!(value),
            other => panic!("type {other}"),
        };
        params.insert(name.clone(), value);
    }
    Value::Object(params)
}

struct Fixed(PathBuf);

impl Fresh for Fixed {
    fn generation(&self) -> std::io::Result<String> {
        Ok(SPAWN_G.to_owned())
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
    memory: Memory,
    /// 자식이 보고에 싣는 세대.
    generation: RefCell<String>,
    /// 마지막으로 보낸 보고 순번. rig가 스스로 올린다.
    ord: Cell<i64>,
}

impl Rig {
    /// 살아 있는 자식 surface 하나. 세대·상태·순번이 없다.
    fn empty() -> Self {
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
            memory: Memory::default(),
            generation: RefCell::new(G.to_owned()),
            ord: Cell::new(0),
        }
    }

    /// 처음 메시지 없이 띄워 시작 보고로 idle이 된 자식(세대 G, 활동 0).
    fn idle() -> Self {
        let rig = Self::empty();
        rig.host
            .meta
            .borrow_mut()
            .insert((CHILD, "pi-gen".to_owned()), G.to_owned());
        rig.session_start("startup");
        assert_eq!(rig.state().as_deref(), Some("idle"));
        test_log::take();
        rig
    }

    fn state(&self) -> Option<String> {
        self.host.state(CHILD)
    }

    fn meta(&self, key: &str) -> Option<String> {
        self.host
            .meta
            .borrow()
            .get(&(CHILD, key.to_owned()))
            .cloned()
    }

    fn seq(&self) -> Option<String> {
        self.meta(ACTIVITY_SEQ_META_KEY)
    }

    /// 순번 `ord`, 세대 `generation`의 보고 하나.
    fn send(
        &self,
        event: &str,
        ord: i64,
        generation: &str,
        extra: Value,
    ) -> Result<Value, IpcMethodError> {
        let mut params = json!({ "event": event, "surface": CHILD, "gen": generation, "ord": ord });
        for (k, v) in extra.as_object().unwrap() {
            params[k] = v.clone();
        }
        handle_hook(&self.host, &params, &self.tr, &self.memory)
    }

    /// 다음 순번으로 이 자식의 보고를 보낸다.
    fn report(&self, event: &str, extra: Value) -> Value {
        let ord = self.ord.get() + 1;
        self.ord.set(ord);
        self.report_at(event, ord, extra)
    }

    /// 정한 순번으로 보낸다.
    fn report_at(&self, event: &str, ord: i64, extra: Value) -> Value {
        let generation = self.generation.borrow().clone();
        self.send(event, ord, &generation, extra)
            .unwrap_or_else(|e| panic!("{event} {ord}: {}", e.message))
    }

    fn session_start(&self, reason: &str) -> Value {
        self.report(
            "session-start",
            json!({ "session": "s-1", "reason": reason }),
        )
    }

    fn session_end(&self, reason: &str) -> Value {
        self.report("session-end", json!({ "reason": reason }))
    }

    /// 새 활동(턴 시작).
    fn activity(&self) {
        assert_eq!(self.report("turn-start", json!({}))["event"], "turn-start");
    }

    /// 턴 종료(`agent_settled`).
    fn end_turn(&self) {
        assert_eq!(
            self.report("settled", json!({ "aborted": false }))["event"],
            "settled"
        );
    }

    /// 확장 대화가 열렸다.
    fn wait_input(&self) {
        assert_eq!(self.report("input-wait", json!({}))["event"], "input-wait");
    }

    /// 확장 대화가 닫혔다. `running`은 그때 pi가 아직 일하는지다.
    fn close_input(&self, running: bool) {
        assert_eq!(
            self.report("input-done", json!({ "running": running }))["event"],
            "input-done"
        );
    }

    /// 터미널 셸이 끝났다. 호스트가 `process-exit`을 발화한다.
    fn exit(&self) {
        self.host.alive.borrow_mut().remove(&CHILD);
        self.host.fire(CHILD, "process-exit");
    }

    fn turn(&self) {
        self.activity();
        self.end_turn();
    }

    fn tell_from(&self, caller: u32) {
        let params = json!({ "surface": CHILD, "message": "go", "caller_surface": caller });
        handle_tell(&self.host, &params, &self.tr, &self.memory).expect("tell");
    }

    fn tell(&self) {
        self.tell_from(PARENT);
    }

    /// 실제 spawn. 실행 줄의 `TASTY_PI_GEN`과 meta `pi-gen`을 각각 꺼내 서로, 그리고 형식과 대조한 뒤 그 값을
    /// 이후 보고의 세대로 쓴다. 새 세대라 보고 순번은 처음부터다.
    fn spawn(&self, prompt: Option<&str>) {
        let mut params = json!({ "surface": PARENT, "workspace": "1" });
        if let Some(p) = prompt {
            params["prompt"] = json!(p);
        }
        handle_spawn(
            &self.host,
            &params,
            &self.tr,
            &Fixed(self.dir.path().to_owned()),
            &self.memory,
        )
        .expect("spawn");
        let line = self.host.sent.borrow().clone().expect("a start line");
        let from_line = line
            .split_whitespace()
            .find_map(|w| w.strip_prefix("TASTY_PI_GEN="))
            .expect("TASTY_PI_GEN in the line")
            .trim_matches('\'')
            .to_owned();
        let from_meta = self.meta("pi-gen").expect("pi-gen");
        assert_eq!(from_line, from_meta);
        assert!(
            from_meta.len() == 16
                && from_meta
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
            "{from_meta}"
        );
        *self.generation.borrow_mut() = from_meta;
        self.ord.set(0);
        // spawn은 부모 로그에 쓰지 않는다. 성공한 쓰기도 실패한 시도도 없어야 한다.
        let journal = test_log::take();
        let writes: Vec<&(String, Value)> = journal
            .iter()
            .filter(|(m, _)| m == test_log::APPEND || m == test_log::APPEND_FAILED)
            .collect();
        assert!(
            writes.is_empty(),
            "spawn wrote to the parent log: {writes:?}"
        );
        assert!(
            journal.iter().any(|(m, _)| m == "terminal.spawn"),
            "the spawn calls are in the same record: {journal:?}"
        );
    }

    fn take_queued(&self) -> Vec<String> {
        self.host.queued.borrow_mut().drain(..).collect()
    }

    /// 대기열의 명령을 차례로 실행하고 부모 로그 줄 (부모, 줄)을 돌려준다. 앞서 읽지 않은 줄도 버리지 않고 함께
    /// 돌려준다. 쓰기 실패 시도가 있으면 시험이 실패한다(그런 시험은 기록을 직접 본다).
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

    /// 지금 걸린 이 부모의 완료 훅 (이벤트, 꼬리 event, done_from).
    fn tails(&self) -> Vec<(String, String, i64)> {
        self.host
            .done_hooks()
            .into_iter()
            .map(|(_, event, command)| {
                let p = params_of(&command);
                (
                    event,
                    p["event"].as_str().unwrap().to_owned(),
                    p["done_from"].as_i64().unwrap(),
                )
            })
            .collect()
    }

    /// 지금 걸린 턴 종료 훅 하나의 (이벤트, 꼬리 event, done_from). 다시 건 훅은 새 id라 목록 끝에 온다.
    fn idle_hook(&self) -> (String, String, i64) {
        let idle: Vec<_> = self
            .tails()
            .into_iter()
            .filter(|t| t.0 == "pi-idle")
            .collect();
        assert_eq!(idle.len(), 1, "{idle:?}");
        idle[0].clone()
    }
}

/// 순서 기록에서 부모 로그 줄만 꺼낸다. 실패한 쓰기 시도가 섞여 있으면 시험이 실패한다.
fn lines() -> Vec<(u64, String)> {
    let journal = test_log::take();
    assert!(
        journal.iter().all(|(m, _)| m != test_log::APPEND_FAILED),
        "{journal:?}"
    );
    journal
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
const SPAWN_WAIT: &str = "[warning] surface 5 is waiting for input (via spawn)";
const TELL_DONE: &str = "[info] surface 5 finished its turn (via tell)";
const TELL_WAIT: &str = "[warning] surface 5 is waiting for input (via tell)";
const TELL_EXIT: &str = "[error] surface 5 exited (via tell)";
const MAX: i64 = i64::MAX;
const SEQ_CAP: i64 = i64::MAX - 1;

fn idle_tail(done_from: i64) -> (String, String, i64) {
    ("pi-idle".to_owned(), "idle".to_owned(), done_from)
}

fn twice_tail(done_from: i64) -> (String, String, i64) {
    ("pi-idle".to_owned(), "idle-twice".to_owned(), done_from)
}

fn rest_tails(done_from: i64) -> [(String, String, i64); 2] {
    [
        ("needs-input".to_owned(), "input".to_owned(), done_from),
        ("process-exit".to_owned(), "exit".to_owned(), done_from),
    ]
}

// ---- spawn·tell 완료 알림 시나리오(실제 처리기로) ----

#[test]
fn spawn_notices_its_first_turn_once_and_an_exit_after_the_hook_is_set() {
    let rig = Rig::empty();
    rig.spawn(Some("go"));
    assert_eq!(rig.host.done_hooks().len(), 3);
    rig.session_start("startup");
    assert_eq!(rig.state(), None, "the first message is not handled yet");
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
    let rig = Rig::idle();
    rig.tell();
    // 새 활동 없이 턴 종료가 다시 와도 줄이 없고 같은 무장이 남는다. 다시 건 턴 종료 훅은 새 id다.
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

/// 입력 대기 → 답하는 tell → 대화 닫힘 → 턴 종료가 각각 한 줄이다. 답하는 tell 자체는 줄을 쓰지 않는다. 답하는
/// tell은 호스트 대기 표지만 지우고 대화 표지는 그대로라, 닫힘 보고가 와야 턴 종료를 알린다.
#[test]
fn an_input_wait_then_the_answer_then_the_turn_end_each_write_one_line_in_order() {
    for close_first in [true, false] {
        let rig = Rig::idle();
        rig.tell();
        rig.activity();
        rig.wait_input();
        assert_eq!(rig.drain(), [TELL_WAIT]);
        rig.tell();
        assert!(lines().is_empty(), "the answering tell writes nothing");
        assert!(rig.drain().is_empty(), "nothing fired yet");
        assert_eq!(rig.meta("pi-dialog"), Some(format!("{G}:open")));
        if close_first {
            rig.close_input(true);
            assert!(rig.drain().is_empty());
            rig.end_turn();
        } else {
            rig.end_turn();
            assert!(rig.drain().is_empty(), "held while the dialog is open");
            assert_eq!(rig.host.completions_of("completion"), 0);
            rig.close_input(false);
        }
        assert_eq!(rig.drain(), [TELL_DONE], "close first {close_first}");
        assert_eq!(rig.host.completions_of("completion"), 1);
        // 답하는 tell은 대기 중에 보내 두 번 알린다. 다음 턴의 끝도 한 줄이다.
        rig.turn();
        assert_eq!(rig.drain(), [TELL_DONE], "close first {close_first}");
        rig.turn();
        assert!(rig.drain().is_empty());
    }
}

/// 대조군: 대화가 열린 채 턴이 끝나고 닫힘이 오지 않으면 턴 종료 훅이 발화하지 않는다.
#[test]
fn a_turn_ending_inside_an_open_dialog_fires_no_turn_end_until_it_closes() {
    let rig = Rig::idle();
    rig.tell();
    rig.activity();
    rig.wait_input();
    assert_eq!(rig.drain(), [TELL_WAIT]);
    rig.end_turn();
    assert!(rig.take_queued().is_empty(), "no turn end hook fired");
    assert_eq!(rig.host.completions_of("completion"), 0);
    assert_eq!(rig.state().as_deref(), Some("needs_input"));
    assert!(lines().is_empty());
}

#[test]
fn the_same_turn_end_command_run_twice_writes_one_line() {
    let rig = Rig::idle();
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
    let rig = Rig::idle();
    rig.tell();
    rig.turn();
    let late = rig.take_queued();
    rig.tell();
    let armed = rig.host.done_hooks();
    rig.host.queued.borrow_mut().extend(late);
    assert!(rig.drain().is_empty());
    assert_eq!(rig.host.done_hooks(), armed);
}

/// 진행 중이거나 입력을 기다리는 대상에 보낸 tell은 지금 턴과 다음 턴의 끝을 모두 알린다. 진행 중은 실제
/// 턴 시작으로, 입력 대기는 같은 세대의 대화 열림으로 만든다. 대화가 열린 경우 닫힘의 두 순서를 모두 본다.
#[test]
fn a_tell_to_a_running_or_waiting_target_notices_this_turn_and_the_next() {
    for (case, waiting, close_first) in [
        ("active", false, false),
        ("needs_input, close then settle", true, true),
        ("needs_input, settle then close", true, false),
    ] {
        let rig = Rig::idle();
        rig.activity();
        if waiting {
            rig.wait_input();
            assert_eq!(rig.state().as_deref(), Some("needs_input"));
        }
        rig.tell();
        assert_eq!(rig.tails()[0], twice_tail(1), "{case}");
        if waiting {
            assert_eq!(rig.meta("pi-dialog"), Some(format!("{G}:open")), "{case}");
            if close_first {
                rig.close_input(true);
                rig.end_turn();
            } else {
                rig.end_turn();
                assert!(rig.take_queued().is_empty(), "{case}: held");
                rig.close_input(false);
            }
        } else {
            rig.end_turn();
        }
        assert_eq!(rig.drain(), [TELL_DONE], "{case}");
        rig.turn();
        assert_eq!(rig.drain(), [TELL_DONE], "{case}");
        rig.turn();
        assert!(rig.drain().is_empty(), "{case}");
    }
}

/// 사라진 대상: GUI는 조회를 거절하고 헤드리스는 exited로 답한다. 어느 쪽이든 종료 한 줄이고 훅이 남지 않는다.
/// 정리가 끝난 surface의 늦은 보고는 세대 조회 한 번으로 끝나고 아무 효과도 없다. 정리 뒤 늦은 보고는 GUI·
/// headless 모두 세대 조회 거절을 그대로 돌려준다.
#[test]
fn a_gone_target_is_not_rearmed_and_loses_its_hooks() {
    for gone in [Gone::Headless, Gone::Gui] {
        let rig = Rig::idle();
        rig.host.gone.set(gone);
        rig.tell();
        rig.activity();
        rig.exit();
        assert_eq!(rig.drain(), [TELL_EXIT], "{gone:?}");
        assert!(rig.host.done_hooks().is_empty(), "{gone:?}");
        rig.host.clean_up(CHILD);
        let state = rig.state();
        let completions = rig.host.completions.borrow().len();
        test_log::take();
        let call_id = rig.host.next_call.get();
        let late = rig.send("settled", rig.ord.get() + 1, G, json!({ "aborted": false }));
        let err = late.expect_err("refused");
        assert_eq!(
            (err.code, err.message),
            (
                -32602,
                format!(
                    "host call 'call#{call_id}' failed: {}",
                    unowned_target_message("surface", CHILD.into(), "surface.meta.get")
                )
            ),
            "{gone:?}"
        );
        assert_eq!(
            test_log::take(),
            [(
                "surface.meta.get".to_owned(),
                json!({ "surface_id": CHILD, "key": "pi-gen" })
            )],
            "{gone:?}"
        );
        assert_eq!(rig.state(), state, "{gone:?}");
        assert_eq!(rig.host.completions.borrow().len(), completions);
        assert!(rig.take_queued().is_empty(), "{gone:?}");
    }
}

/// 헤드리스에서 셸이 끝났지만 정리 전이라 meta가 남은 surface의 늦은 턴 종료는 같은 세대로 적용된다. 발화할
/// 훅이 없어 부모 줄은 없다(현재 동작 기록).
#[test]
fn a_late_turn_end_before_the_cleanup_still_applies_to_the_closed_shell() {
    let rig = Rig::idle();
    rig.tell();
    rig.activity();
    rig.exit();
    assert_eq!(rig.drain(), [TELL_EXIT]);
    let got = rig.report("settled", json!({ "aborted": false }));
    assert_eq!(
        got,
        json!({ "event": "settled", "aborted": false, "host_call_failures": 0 })
    );
    assert_eq!(rig.state().as_deref(), Some("idle"));
    assert_eq!(rig.host.completions_of("completion"), 1);
    assert!(rig.take_queued().is_empty(), "no hook is left to fire");
    assert!(lines().is_empty());
}

#[test]
fn two_parents_telling_one_child_each_get_their_own_line() {
    let rig = Rig::idle();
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
        let rig = Rig::idle();
        rig.tell();
        let old = rig.host.done_hooks();
        assert_eq!(old[2].1, "process-exit");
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
        assert_eq!(
            *rig.host.queued.borrow(),
            [old[2].2.clone()],
            "the fired command is the old arm's exit command"
        );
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
    let rig = Rig::idle();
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
    let rig = Rig::idle();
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
        let rig = Rig::idle();
        rig.tell();
        let old = arm_of(&rig.host.done_hooks()[0].2);
        // 둘째 tell도 한 번 알리는 무장이 되도록 자식을 idle로 둔다(입력을 받기 전).
        rig.host
            .states
            .borrow_mut()
            .insert(CHILD, "idle".to_owned());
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
            let rig = Rig::idle();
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

/// idle 자식에 보낸 tell(문턱 1, 한 번)의 턴이 끝나 idle이 발화했지만, 처리 전에 다음 턴이 입력 대기에 이르렀다.
/// 늦은 idle은 줄 없이 같은 무장의 idle을 다시 걸고, input은 warning 한 줄이다. 대화가 닫히고 그 턴이 끝나면 한
/// 줄, 그다음 턴은 줄이 없다.
#[test]
fn a_late_turn_end_behind_an_input_wait_keeps_the_next_turn_end() {
    let rig = Rig::idle();
    rig.tell();
    assert_eq!(rig.tails()[0], idle_tail(1), "the first threshold");
    rig.turn();
    rig.activity();
    rig.wait_input();
    assert_eq!(rig.drain(), [TELL_WAIT]);
    assert!(
        rig.host.done_hooks().iter().any(|h| h.1 == "pi-idle"),
        "the turn end hook is set again"
    );
    rig.close_input(true);
    rig.end_turn();
    assert_eq!(rig.drain(), [TELL_DONE]);
    rig.turn();
    assert!(rig.drain().is_empty());
}

/// 같은 무장의 input과 idle이 모두 발화한 뒤 늦게 처리되면, 처리 시점에 이미 idle이므로 input은 줄이 없고
/// idle은 한 줄이다. 대화를 닫지 않으면 idle이 발화하지 않아 input만 warning 한 줄이다.
#[test]
fn a_late_input_run_after_the_turn_ended_writes_nothing() {
    let rig = Rig::idle();
    rig.tell();
    rig.activity();
    rig.wait_input();
    rig.close_input(true);
    rig.end_turn();
    let queued = rig.take_queued();
    assert_eq!(queued.len(), 2, "input then idle");
    assert_eq!(rig.run(&queued[0]), json!({ "written": false }));
    assert!(lines().is_empty(), "the late input writes nothing");
    rig.host.queued.borrow_mut().push(queued[1].clone());
    assert_eq!(rig.drain(), [TELL_DONE]);

    let rig = Rig::idle();
    rig.tell();
    rig.activity();
    rig.wait_input();
    rig.end_turn();
    assert_eq!(rig.drain(), [TELL_WAIT], "no close: the turn end is held");
}

/// 두 번 알리는 무장의 첫 완료에서 쓰기가 실패하면 `written:false`이고 다음 턴 종료 훅을 건다. 쓰기를 시도해
/// 실패했음을 기록에서 본다. 같은 원래 명령을 곧바로 다시 처리하면 쓰기도 재등록도 하지 않는다.
#[test]
fn a_failed_write_on_the_first_end_of_a_twice_arm_is_not_retried() {
    let rig = Rig::idle();
    rig.activity();
    rig.tell();
    rig.end_turn();
    let queued = rig.take_queued();
    assert_eq!(queued.len(), 1);
    test_log::take();
    test_log::fail_next_append();
    assert_eq!(rig.run(&queued[0]), json!({ "written": false }));
    let journal = test_log::take();
    let attempts: Vec<&(String, Value)> = journal
        .iter()
        .filter(|(m, _)| m == test_log::APPEND || m == test_log::APPEND_FAILED)
        .collect();
    assert_eq!(
        attempts,
        [&(
            test_log::APPEND_FAILED.to_owned(),
            json!({ "caller_surface": PARENT, "line": TELL_DONE })
        )]
    );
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
    assert_eq!(rig.run(&queued[0]), json!({ "written": false }));
    let journal = test_log::take();
    assert!(
        journal
            .iter()
            .all(|(m, _)| m != test_log::APPEND && m != test_log::APPEND_FAILED),
        "no write attempt"
    );
    assert_eq!(rig.host.done_hooks(), before, "nothing set again");
}

// ---- 세대·보고 순번 ----

/// spawn 뒤 다른 세대의 보고는 상태·순번·발화를 바꾸지 않는다. 같은 세대의 턴은 한 줄이다.
#[test]
fn reports_of_another_generation_change_nothing() {
    let rig = Rig::empty();
    rig.spawn(Some("go"));
    for (event, extra) in [
        ("turn-start", json!({})),
        ("settled", json!({ "aborted": false })),
    ] {
        let got = rig.send(event, 50, G, extra).expect("answer");
        assert_eq!(
            got,
            json!({ "ignored": "stale_generation", "host_call_failures": 0 })
        );
    }
    assert_eq!((rig.state(), rig.seq()), (None, None));
    assert!(rig.drain().is_empty());
    rig.turn();
    assert_eq!(rig.drain(), [SPAWN_DONE]);
}

/// 세대가 바뀐 뒤 옛 세대의 큰 순번은 버리고, 새 세대의 첫 순번 1은 적용한다.
#[test]
fn a_new_generation_starts_its_own_order_and_the_old_one_is_ignored() {
    let rig = Rig::idle();
    rig.report("turn-start", json!({}));
    rig.spawn(Some("go"));
    let old = rig.send("settled", 99, G, json!({ "aborted": false }));
    assert_eq!(old.expect("answer")["ignored"], "stale_generation");
    assert_eq!(
        rig.report_at("turn-start", 1, json!({}))["event"],
        "turn-start"
    );
}

/// 같은 세대의 런타임 교체(`/reload`·`/new`·`/resume`·`/fork`)는 순번을 이어 간다.
#[test]
fn a_session_switch_keeps_the_order_space() {
    for reason in ["reload", "new", "resume", "fork"] {
        let rig = Rig::idle();
        rig.tell();
        assert_eq!(
            rig.session_end(reason),
            json!({ "ignored": "session_switch", "host_call_failures": 0 })
        );
        rig.session_start(reason);
        rig.turn();
        assert_eq!(rig.drain(), [TELL_DONE], "{reason}");
    }
}

/// 저장한 순번이 i64 최댓값이면 같은 순번은 버린다. 하나 큰 값은 입력 검증에서 호출 없이 거절한다.
#[test]
fn the_order_at_the_i64_maximum() {
    let rig = Rig::idle();
    rig.report_at("turn-start", MAX, json!({}));
    let again = rig.send("turn-start", MAX, G, json!({})).expect("answer");
    assert_eq!(again["ignored"], "stale_order");
    test_log::take();
    let mut params = json!({ "event": "turn-start", "surface": CHILD, "gen": G });
    params["ord"] = json!(9_223_372_036_854_775_808u64);
    let err = handle_hook(&rig.host, &params, &rig.tr, &rig.memory).expect_err("refused");
    assert_eq!(err.code, -32602);
    assert!(test_log::take().is_empty(), "no host call");
    assert_eq!(rig.seq().as_deref(), Some("1"));
}

/// 같은 순번의 턴 시작 두 번은 활동 +1이고, 다른 순번 두 번(재시도) 뒤 턴 종료 한 번은 활동 +2·한 줄이다.
#[test]
fn a_repeated_report_counts_once_and_retries_count_each() {
    let rig = Rig::idle();
    rig.tell();
    rig.report_at("turn-start", 5, json!({}));
    let again = rig.send("turn-start", 5, G, json!({})).expect("answer");
    assert_eq!(again["ignored"], "stale_order");
    assert_eq!(rig.seq().as_deref(), Some("1"));
    rig.report_at("turn-start", 6, json!({}));
    rig.report_at("settled", 7, json!({ "aborted": false }));
    assert_eq!(rig.seq().as_deref(), Some("2"));
    assert_eq!(rig.drain(), [TELL_DONE]);
    // 같은 순번의 턴 종료 두 번은 한 줄이다.
    rig.report_at("turn-start", 8, json!({}));
    rig.report_at("settled", 9, json!({ "aborted": false }));
    let again = rig
        .send("settled", 9, G, json!({ "aborted": false }))
        .expect("answer");
    assert_eq!(again["ignored"], "stale_order");
    assert!(rig.drain().is_empty(), "the once arm already stopped");
}

/// 한 번 알리는 무장은 첫 완료에서 멈춰 다음 턴 종료에 실행할 훅이 없다. 두 번 알리는 무장은 다시 건 훅이 실제로
/// 실행되어 새 활동이 없으면 건너뛴다(순번 문턱이 막는다).
#[test]
fn a_once_arm_stops_and_a_twice_arm_skips_a_turn_end_without_new_activity() {
    let rig = Rig::idle();
    rig.tell();
    rig.turn();
    assert_eq!(rig.drain(), [TELL_DONE]);
    rig.end_turn();
    assert!(rig.take_queued().is_empty(), "no idle hook left");
    assert!(!rig.host.done_hooks().iter().any(|h| h.1 == "pi-idle"));

    let rig = Rig::idle();
    rig.activity();
    rig.tell();
    rig.end_turn();
    assert_eq!(rig.drain(), [TELL_DONE]);
    rig.end_turn();
    let queued = rig.take_queued();
    assert_eq!(queued.len(), 1, "the re-armed hook runs");
    assert_eq!(params_of(&queued[0])["done_from"], json!(2));
    assert_eq!(rig.run(&queued[0]), json!({ "written": false }));
    assert!(lines().is_empty());
}

/// 새 spawn에서 `input-wait(1) → settled(3) → input-done(2)`만 전달되면 늦은 닫힘은 버려지고 needs_input으로
/// 남는다. 입력 명령을 언제 실행해도 warning 한 줄, info 0줄이다. 정상 순서는 warning 뒤 info 한 줄이다.
#[test]
fn a_late_close_cannot_undo_a_held_turn_end_and_the_child_stays_waiting() {
    let rig = Rig::empty();
    rig.spawn(Some("go"));
    rig.report_at("input-wait", 1, json!({}));
    assert_eq!(rig.meta("pi-dialog"), Some(format!("{SPAWN_G}:open")));
    assert_eq!(rig.host.queued.borrow().len(), 1);
    rig.report_at("settled", 3, json!({ "aborted": false }));
    assert_eq!(rig.meta("pi-dialog"), Some(format!("{SPAWN_G}:settled")));
    assert_eq!(rig.host.queued.borrow().len(), 1, "no new command");
    let late = rig
        .send("input-done", 2, SPAWN_G, json!({ "running": false }))
        .expect("answer");
    assert_eq!(late["ignored"], "stale_order");
    assert_eq!(rig.state().as_deref(), Some("needs_input"));
    assert_eq!(rig.drain(), [SPAWN_WAIT]);

    let rig = Rig::empty();
    rig.spawn(Some("go"));
    rig.activity();
    rig.wait_input();
    assert_eq!(rig.drain(), [SPAWN_WAIT]);
    rig.close_input(true);
    rig.end_turn();
    assert_eq!(rig.drain(), [SPAWN_DONE]);
}

/// 턴 종료가 턴 시작보다 먼저 오면 늦은 시작은 버려진다. 한 번 알리는 무장(문턱 1)은 줄이 없고, 진행 중에 보낸
/// tell의 두 번 알리는 무장(문턱 0)은 한 줄이다.
#[test]
fn a_turn_end_before_its_start_depends_on_the_arm() {
    let rig = Rig::idle();
    rig.tell();
    assert_eq!(rig.tails()[0], idle_tail(1));
    rig.report_at("settled", 2, json!({ "aborted": false }));
    let late = rig.send("turn-start", 1, G, json!({})).expect("answer");
    assert_eq!(late["ignored"], "stale_order");
    assert!(rig.drain().is_empty());
    assert_eq!(rig.state().as_deref(), Some("idle"));

    let rig = Rig::empty();
    rig.spawn(Some("go"));
    rig.tell();
    assert_eq!(rig.tails().last().cloned(), Some(rest_tails(0)[1].clone()));
    assert!(rig.tails().contains(&twice_tail(0)));
    rig.report_at("settled", 2, json!({ "aborted": false }));
    let late = rig
        .send("turn-start", 1, SPAWN_G, json!({}))
        .expect("answer");
    assert_eq!(late["ignored"], "stale_order");
    assert_eq!(rig.drain(), [TELL_DONE]);
}

#[test]
fn an_aborted_turn_end_writes_the_same_line() {
    let rig = Rig::idle();
    rig.tell();
    rig.activity();
    let got = rig.report("settled", json!({ "aborted": true }));
    assert_eq!(got["aborted"], json!(true));
    assert_eq!(rig.drain(), [TELL_DONE]);
}

// ---- 종료 ----

/// 턴 도중 quit 뒤 PTY 종료. idle 명령을 surface가 사라지기 전에 실행하면 info 한 줄 뒤 error 한 줄이다. 두 명령이
/// 쌓인 채 대상이 먼저 사라지면 idle은 건너뛰고 error 한 줄이다.
#[test]
fn a_quit_during_a_turn_then_the_shell_exit() {
    let rig = Rig::idle();
    rig.tell();
    rig.activity();
    rig.session_end("quit");
    assert_eq!(rig.state().as_deref(), Some("idle"));
    assert_eq!(rig.host.completions_of("completion"), 1);
    assert_eq!(rig.drain(), [TELL_DONE]);
    rig.exit();
    assert_eq!(rig.drain(), [TELL_EXIT]);

    let rig = Rig::idle();
    rig.tell();
    rig.activity();
    rig.session_end("quit");
    rig.exit();
    rig.host.clean_up(CHILD);
    assert_eq!(rig.host.queued.borrow().len(), 2);
    assert_eq!(rig.drain(), [TELL_EXIT]);
}

/// 중단된 턴 종료 뒤 quit: 턴 종료 한 줄, quit의 idle은 다시 건 훅이 실행되어 새 활동이 없으니 건너뛴다. 이어
/// 종료 한 줄.
#[test]
fn an_aborted_turn_then_quit_then_exit_reports_the_turn_once() {
    let rig = Rig::idle();
    rig.activity();
    rig.tell();
    rig.report("settled", json!({ "aborted": true }));
    assert_eq!(rig.drain(), [TELL_DONE]);
    rig.session_end("quit");
    let queued = rig.take_queued();
    assert_eq!(queued.len(), 1, "the re-armed turn end hook ran");
    assert_eq!(rig.run(&queued[0]), json!({ "written": false }));
    assert!(lines().is_empty());
    rig.exit();
    assert_eq!(rig.drain(), [TELL_EXIT]);
    assert_eq!(rig.host.completions_of("completion"), 2, "settled and quit");
}

/// 턴 없이 quit. 줄 수와 다음 문턱은 tell 전 상태와 순번이 정한 무장에 따른다.
#[test]
fn a_quit_without_a_turn_follows_the_arm_made_before_it() {
    // (1) 처음 메시지 없는 시작이 쓴 idle에서 tell: 한 번(문턱 1), 줄 0, 다시 건 문턱 1.
    let rig = Rig::idle();
    rig.tell();
    assert_eq!(rig.tails()[0], idle_tail(1));
    rig.session_end("quit");
    assert!(rig.drain().is_empty());
    assert_eq!(rig.idle_hook().2, 1);
    // (2) 처음 메시지가 있는 시작: 상태는 active 그대로. 두 번(문턱 0), 줄 1, 다음 문턱 1.
    let rig = Rig::empty();
    rig.spawn(Some("go"));
    rig.session_start("startup");
    rig.take_queued();
    rig.tell();
    assert!(rig.tails().contains(&twice_tail(0)));
    rig.session_end("quit");
    assert_eq!(rig.drain(), [TELL_DONE]);
    assert_eq!(rig.idle_hook().2, 1);
    // (3) 턴 밖의 대화로 needs_input에서 tell: 두 번(문턱 0), 줄 1, 다음 문턱 1.
    let rig = Rig::idle();
    rig.wait_input();
    rig.tell();
    assert_eq!(rig.tails()[0], twice_tail(0));
    rig.session_end("quit");
    assert_eq!(rig.drain(), [TELL_DONE]);
    assert_eq!(rig.idle_hook().2, 1);
    // (4) 첫 턴 시작 직후 active에서 tell: 두 번(문턱 1), 줄 1, 다음 문턱 2.
    let rig = Rig::idle();
    rig.activity();
    rig.tell();
    assert_eq!(rig.tails()[0], twice_tail(1));
    rig.session_end("quit");
    assert_eq!(rig.drain(), [TELL_DONE]);
    assert_eq!(rig.idle_hook().2, 2);
    // 최초 spawn 무장(한 번, 문턱 1)에서 턴 없이 quit: 줄 0.
    let rig = Rig::empty();
    rig.spawn(None);
    assert_eq!(rig.tails()[0], idle_tail(1));
    rig.session_start("startup");
    rig.session_end("quit");
    assert!(rig.drain().is_empty());
}

/// 세션 교체: 닫힌 대화면 줄 0·같은 무장, 열린 대화면 줄 0(idle만), 열린 채 끝난 턴이 있으면 줄 1이고 그 idle
/// 훅은 소진된다.
#[test]
fn a_session_switch_reports_only_a_turn_end_it_was_holding() {
    let rig = Rig::idle();
    rig.tell();
    let armed = rig.host.done_hooks();
    rig.session_end("new");
    rig.session_start("new");
    assert!(rig.drain().is_empty());
    assert_eq!(rig.host.done_hooks(), armed);

    let rig = Rig::idle();
    rig.tell();
    rig.wait_input();
    assert_eq!(rig.drain(), [TELL_WAIT]);
    rig.session_end("new");
    assert_eq!(rig.state().as_deref(), Some("idle"));
    assert!(rig.drain().is_empty());

    let rig = Rig::idle();
    rig.tell();
    rig.activity();
    rig.wait_input();
    rig.end_turn();
    assert_eq!(rig.drain(), [TELL_WAIT]);
    rig.session_end("new");
    assert_eq!(rig.drain(), [TELL_DONE]);
    assert!(!rig.host.done_hooks().iter().any(|h| h.1 == "pi-idle"));
    rig.session_start("new");
    rig.turn();
    assert!(rig.drain().is_empty());
}

// ---- 시작 상태 ----

/// 처음 메시지 없는 spawn은 시작 보고가 idle을 써서 tell이 한 번(문턱 1)이고, 처음 메시지가 있는 spawn은 상태가
/// active로 남아 두 번(문턱 0)이다.
#[test]
fn the_start_report_sets_the_tell_arm_by_the_first_message() {
    let rig = Rig::empty();
    rig.spawn(None);
    rig.session_start("startup");
    assert_eq!(rig.state().as_deref(), Some("idle"));
    rig.tell();
    assert!(rig.tails().contains(&idle_tail(1)));

    let rig = Rig::empty();
    rig.spawn(Some("go"));
    rig.session_start("startup");
    assert_eq!(
        rig.state(),
        None,
        "nothing written, the registry default stays"
    );
    assert_eq!(rig.meta("pi-launch-prompt").as_deref(), Some(SPAWN_G));
    rig.tell();
    assert!(rig.tails().contains(&twice_tail(0)));
    rig.activity();
    assert_eq!(
        rig.meta("pi-launch-prompt"),
        None,
        "the first turn consumed it"
    );
}

// ---- 대화 경계 ----

/// 대화가 열린 동안 needs_input이고 warning 한 줄, info 0줄. 닫힌 뒤 info 한 줄. 실행 중 닫힘이면 발화 없이 다음
/// 턴 끝에서 한 줄.
#[test]
fn a_turn_inside_a_dialog_is_reported_when_the_dialog_closes() {
    let rig = Rig::idle();
    rig.tell();
    rig.activity();
    rig.wait_input();
    assert_eq!(rig.drain(), [TELL_WAIT]);
    rig.end_turn();
    assert_eq!(rig.state().as_deref(), Some("needs_input"));
    assert!(rig.drain().is_empty());
    rig.close_input(false);
    assert_eq!(rig.drain(), [TELL_DONE]);

    let rig = Rig::idle();
    rig.tell();
    rig.activity();
    rig.wait_input();
    assert_eq!(rig.drain(), [TELL_WAIT]);
    rig.end_turn();
    rig.close_input(true);
    assert!(rig.drain().is_empty());
    assert_eq!(rig.state().as_deref(), Some("active"));
    rig.turn();
    assert_eq!(rig.drain(), [TELL_DONE]);
}

/// 대화 중 tell의 답과 닫힘, 턴 종료를 단계마다 본다.
#[test]
fn an_answer_during_a_wait_then_the_close_then_the_turn_end() {
    let rig = Rig::idle();
    rig.tell();
    rig.activity();
    rig.wait_input();
    assert_eq!(rig.drain(), [TELL_WAIT]);
    rig.tell();
    assert!(lines().is_empty());
    rig.close_input(true);
    assert!(rig.drain().is_empty());
    rig.end_turn();
    assert_eq!(rig.drain(), [TELL_DONE]);
}

// ---- 활동 순번 상한 ----

/// 상한 근처에서 만든 훅 명령은 CLI 타입대로 읽히고 정확한 문턱을 싣는다. 상한에 닿은 뒤 새 턴은 줄이 없다.
#[test]
fn hook_commands_near_the_activity_cap_stay_parsable_with_exact_thresholds() {
    let rig = Rig::idle();
    rig.host.meta.borrow_mut().insert(
        (CHILD, ACTIVITY_SEQ_META_KEY.to_owned()),
        (SEQ_CAP - 1).to_string(),
    );
    rig.turn();
    assert_eq!(rig.seq(), Some(SEQ_CAP.to_string()));
    // idle에서 tell: 한 번, 문턱 i64 최댓값.
    rig.tell();
    assert_eq!(rig.tails()[0], idle_tail(MAX));
    rig.turn();
    assert_eq!(rig.seq(), Some(SEQ_CAP.to_string()));
    let queued = rig.take_queued();
    assert_eq!(queued.len(), 1);
    assert_eq!(rig.run(&queued[0]), json!({ "written": false }));
    assert!(lines().is_empty());
    assert_eq!(
        rig.idle_hook(),
        idle_tail(MAX),
        "set again at the same threshold"
    );

    // active에서 tell: 두 번, 문턱 SEQ_CAP. 첫 완료 한 줄 뒤 다시 건 문턱은 i64 최댓값이다.
    let rig = Rig::idle();
    rig.host.meta.borrow_mut().insert(
        (CHILD, ACTIVITY_SEQ_META_KEY.to_owned()),
        (SEQ_CAP - 1).to_string(),
    );
    rig.activity();
    rig.tell();
    assert_eq!(rig.tails()[0], twice_tail(SEQ_CAP));
    rig.end_turn();
    assert_eq!(rig.drain(), [TELL_DONE]);
    assert_eq!(rig.idle_hook(), idle_tail(MAX));
    rig.turn();
    assert!(rig.drain().is_empty(), "the cap is used up");

    // spawn 무장: 외부에서 넣은 더 큰 값도 상한으로 잘라 문턱은 i64 최댓값이다.
    let rig = Rig::empty();
    rig.host.meta.borrow_mut().insert(
        (CHILD, ACTIVITY_SEQ_META_KEY.to_owned()),
        u64::MAX.to_string(),
    );
    rig.spawn(Some("go"));
    let mut want = vec![idle_tail(MAX)];
    want.extend(rest_tails(MAX));
    assert_eq!(rig.tails(), want);
}

/// 처음 메시지를 받은 자식의 첫 턴 시작이 늦게 와 버려진 채, 열린 채 끝난 턴의 대화가 닫힌다. 아직 첫 턴
/// 전이므로 상태는 active이고, 닫힘은 턴 종료 훅도 화면 완료도 부모 줄도 내지 않는다.
#[test]
fn closing_a_held_dialog_before_the_first_turn_reports_no_turn_end() {
    let rig = Rig::empty();
    rig.spawn(Some("go"));
    rig.report_at(
        "session-start",
        1,
        json!({ "session": "s-1", "reason": "startup" }),
    );
    rig.tell();
    assert!(rig.tails().contains(&twice_tail(0)));
    rig.report_at("input-wait", 3, json!({}));
    assert_eq!(rig.drain(), [TELL_WAIT]);
    rig.report_at("settled", 4, json!({ "aborted": false }));
    let late = rig
        .send("turn-start", 2, SPAWN_G, json!({}))
        .expect("answer");
    assert_eq!(late["ignored"], "stale_order");
    assert_eq!(rig.seq(), None);
    assert_eq!(rig.meta("pi-launch-prompt").as_deref(), Some(SPAWN_G));
    test_log::take();
    let got = rig.report_at("input-done", 5, json!({ "running": false }));
    assert_eq!(
        got,
        json!({ "event": "input-done", "host_call_failures": 0 })
    );
    let journal = test_log::take();
    let methods: Vec<(&str, Value)> = journal
        .iter()
        .map(|(m, p)| (m.as_str(), p.clone()))
        .collect();
    assert_eq!(
        methods,
        [
            (
                "surface.meta.get",
                json!({ "surface_id": CHILD, "key": "pi-gen" })
            ),
            (
                "surface.meta.get",
                json!({ "surface_id": CHILD, "key": "pi-hook-ord" })
            ),
            (
                "surface.meta.get",
                json!({ "surface_id": CHILD, "key": "pi-dialog" })
            ),
            (
                "surface.meta.get",
                json!({ "surface_id": CHILD, "key": "pi-launch-prompt" })
            ),
            (
                "surface.meta.set",
                json!({ "surface_id": CHILD, "key": "pi-hook-ord", "value": format!("{SPAWN_G}:5") })
            ),
            (
                "surface.meta.unset",
                json!({ "surface_id": CHILD, "key": "pi-dialog" })
            ),
            (
                "terminal.set_state",
                json!({ "surface": CHILD, "state": "active" })
            ),
        ]
    );
    assert_eq!(rig.state().as_deref(), Some("active"));
    assert!(rig.take_queued().is_empty(), "no turn end hook fired");
    assert_eq!(rig.host.completions_of("completion"), 0);
    assert!(lines().is_empty());
}

/// 실제 진입점은 프로세스 임시 폴더에 프롬프트 파일을 쓰고, 쓰기 전에 그 폴더의 오래된 프롬프트 파일을
/// 지운다. 그래서 진입점 시험은 이 시험 바이너리를 자식 프로세스로 다시 띄워 전용 임시 폴더에서 돌린다.
/// 전용 폴더의 이름에는 작은따옴표를 넣는다(셸 인용이 필요한 유효한 경로). 바깥 폴더에는 다른 프로세스의
/// 오래된 프롬프트 파일을 두고, 시험 뒤에도 그 파일이 남는지와 전용 폴더에 남은 파일이 없는지 본다.
/// 전용 폴더는 [`DEDICATED_TEMP_DIR`]로도 넘겨, 자식이 요청 전에 실제 임시 폴더와 비교하게 한다.
#[test]
fn the_entry_point_keeps_the_launch_mark_of_spawn_and_launch_for_the_start_report() {
    let outer = tempfile::tempdir().unwrap();
    let foreign = outer.path().join(format!(
        "{}987654-999.txt",
        crate::start::PROMPT_FILE_PREFIX
    ));
    std::fs::write(&foreign, "someone else's prompt").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&foreign)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
        .unwrap();
    let own = outer.path().join("it's a dir");
    std::fs::create_dir(&own).unwrap();
    let inner = "gate_tests::entry_point_launch_mark_in_a_dedicated_temp_dir";
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            inner,
            "--exact",
            "--ignored",
            "--test-threads=1",
            "--nocapture",
        ])
        .env("TMPDIR", &own)
        .env("TMP", &own)
        .env("TEMP", &own)
        .env(DEDICATED_TEMP_DIR, &own)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // 자식이 전용 폴더를 확인하고 두 요청을 모두 마쳤다.
    assert!(stdout.contains(ENTRY_REQUESTS_DONE), "{stdout}");
    assert!(
        foreign.exists(),
        "another process's stale prompt was removed"
    );
    let left: Vec<_> = std::fs::read_dir(&own).unwrap().collect();
    assert!(left.is_empty(), "left in the dedicated temp dir: {left:?}");
}

/// 바깥 시험이 자식에게 넘기는 전용 임시 폴더.
const DEDICATED_TEMP_DIR: &str = "TASTY_PI_TEST_DEDICATED_TEMP_DIR";

/// 자식이 두 요청을 모두 마쳤다는 표식.
const ENTRY_REQUESTS_DONE: &str = "entry point requests done: pi.spawn pi.launch";

/// 실제 진입점으로 처음 메시지와 함께 띄운 자식. 첫 시작 보고에서 시작 표지 조회가 성공 null이어도 같은
/// 플러그인 기억이 표지를 알아 idle을 쓰지 않는다. spawn과 launch를 각각 본다. 바깥 시험이 전용 임시
/// 폴더를 준 자식 프로세스에서만 돈다. 진입점은 임시 폴더의 오래된 프롬프트 파일을 지우므로, 전용 폴더
/// 값이 없으면(직접 `--ignored`로 실행) 요청 없이 끝나고, 값이 실제 임시 폴더와 다르면 요청 전에 실패한다.
#[test]
#[ignore = "run in a dedicated temp dir by the entry point test above"]
fn entry_point_launch_mark_in_a_dedicated_temp_dir() {
    let Some(expected) = std::env::var_os(DEDICATED_TEMP_DIR) else {
        println!("no dedicated temp dir was given; no request is sent");
        return;
    };
    let dir = std::env::temp_dir();
    assert_eq!(
        dir.as_path(),
        std::path::Path::new(&expected),
        "the temp dir is not the dedicated one"
    );
    let prompts = || -> Vec<PathBuf> {
        std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(crate::start::PROMPT_FILE_PREFIX))
            })
            .collect()
    };
    for (method, params) in [
        (
            "pi.spawn",
            json!({ "surface": PARENT, "workspace": "1", "prompt": "go" }),
        ),
        ("pi.launch", json!({ "task": "go" })),
    ] {
        let rig = Rig::empty();
        crate::dispatch(method, &params, &rig.host, &rig.tr, &rig.memory).expect(method);
        // 처리기가 쓴 파일은 전용 폴더의 프롬프트 파일 하나다.
        let written = prompts();
        let [prompt_file] = written.as_slice() else {
            panic!("{method}: one prompt file: {written:?}");
        };
        assert_eq!(
            std::fs::read_to_string(prompt_file).unwrap(),
            "go",
            "{method}"
        );
        let generation = rig.meta("pi-gen").expect("pi-gen");
        assert_eq!(
            rig.meta("pi-launch-prompt").as_deref(),
            Some(generation.as_str()),
            "{method}"
        );
        rig.host
            .null_reads
            .borrow_mut()
            .push("pi-launch-prompt".to_owned());
        test_log::take();
        let report = json!({
            "event": "session-start", "surface": CHILD, "gen": generation, "ord": 1,
            "session": "s-1", "reason": "startup",
        });
        let got =
            crate::dispatch("pi.hook", &report, &rig.host, &rig.tr, &rig.memory).expect("hook");
        assert_eq!(
            got,
            json!({ "event": "session-start", "session_stored": true, "host_call_failures": 0 }),
            "{method}"
        );
        assert!(
            rig.host.null_reads.borrow().is_empty(),
            "{method}: the null read was used"
        );
        let journal = test_log::take();
        assert!(
            !journal.iter().any(|(m, _)| m == "terminal.set_state"),
            "{method}: {journal:?}"
        );
        assert_eq!(rig.state(), None, "{method}");
        std::fs::remove_file(prompt_file)
            .unwrap_or_else(|e| panic!("{method}: {}: {e}", prompt_file.display()));
    }
    println!("{ENTRY_REQUESTS_DONE}");
}
