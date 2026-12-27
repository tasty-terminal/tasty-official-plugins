//! pi 확장이 보내는 상태 보고(`tasty pi hook <event>`)를 처리한다.
//!
//! 판정 순서: 입력 검증 → 세대(`pi-gen`) → 보고 순번(`pi-hook-ord`) → 이 보고가 쓰는 표지 조회 → 보고 순번
//! 확정 → 이벤트별 호출. 순번을 확정하기 전에 끝나면 상태·순번·발화를 하나도 바꾸지 않는다. 확정한 뒤에는
//! `terminal.set_state` 실패만 오류로 돌려주고, 그 밖의 호출 실패는 `host_call_failures`로 센다.
//!
//! 처리기 기억: 같은 worker가 이미 아는 보고 순번 하한·대화 표지·시작 표지를 (surface, 세대)별로 둔다.
//! 호스트는 저장소 읽기 실패를 값 없음으로 답할 수 있어서, 같은 worker는 이 기억으로 아는 값을 뒤집지 않는다.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_agent_common::remote_results::PI_SESSION_META;
use tasty_plugin_agent_common::task_turn::{self, TurnReport};
use tasty_plugin_sdk::{IpcMethodError, PluginError, i18n::Translator};

use crate::handlers::{require_target_surface, t_args};
use crate::ids;
use crate::notify::{self, ACTIVITY_SEQ_META_KEY, SEQ_CAP};
use crate::result;
use crate::start::GENERATION_META_KEY;

/// 마지막으로 확정한 보고 순번. 값은 `"<세대>:<순번>"`이다.
pub(crate) const ORDER_META_KEY: &str = "pi-hook-ord";
/// 열린 확장 대화. 값은 `"<세대>:open"`(열림) 또는 `"<세대>:settled"`(열린 채 턴이 끝남)이다.
pub(crate) const DIALOG_META_KEY: &str = "pi-dialog";
/// pi 세션 id.
pub(crate) const SESSION_META_KEY: &str = PI_SESSION_META;
/// 처음 메시지를 주고 띄운 실행의 표지. 값은 그 실행의 세대다. 첫 턴이 시작되면 지운다.
pub(crate) const LAUNCH_PROMPT_META_KEY: &str = "pi-launch-prompt";

/// 세션 id로 저장하는 최대 바이트 수.
const SESSION_ID_MAX_BYTES: usize = 1024;

const SESSION_START_REASONS: [&str; 5] = ["startup", "reload", "new", "resume", "fork"];
const SESSION_END_REASONS: [&str; 5] = ["quit", "reload", "new", "resume", "fork"];

/// 확장이 보내는 이벤트.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    SessionStart,
    TurnStart,
    InputWait,
    InputDone,
    Settled,
    SessionEnd,
}

impl Event {
    const ALL: [(&'static str, Event); 6] = [
        ("session-start", Event::SessionStart),
        ("turn-start", Event::TurnStart),
        ("input-wait", Event::InputWait),
        ("input-done", Event::InputDone),
        ("settled", Event::Settled),
        ("session-end", Event::SessionEnd),
    ];

    fn parse(name: &str) -> Option<Self> {
        Self::ALL.iter().find(|(n, _)| *n == name).map(|(_, e)| *e)
    }

    fn name(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(_, e)| *e == self)
            .map_or("", |(n, _)| n)
    }
}

/// 확장이 보내는 이벤트 이름. 확장 소스 대조 시험이 읽는다.
#[cfg(test)]
pub(crate) fn event_names() -> impl Iterator<Item = &'static str> {
    Event::ALL.iter().map(|(name, _)| *name)
}

/// 이벤트마다 검사를 마친 입력.
enum Report<'a> {
    SessionStart {
        session: String,
        startup: bool,
    },
    TurnStart {
        task_prompt: Option<&'a str>,
    },
    InputWait,
    InputDone {
        running: bool,
    },
    Settled {
        aborted: bool,
        task_result: Option<TurnReport<'a>>,
    },
    SessionEnd {
        quit: bool,
    },
}

impl Report<'_> {
    /// 대화 표지를 읽는 보고. quit과 startup이 아닌 시작은 표지와 무관하게 처리하므로 읽지 않는다.
    fn reads_dialog(&self) -> bool {
        match self {
            Self::SessionStart { startup, .. } => *startup,
            Self::SessionEnd { quit } => !*quit,
            _ => true,
        }
    }

    /// 시작 표지를 읽는 보고.
    fn reads_launch_prompt(&self) -> bool {
        matches!(
            self,
            Self::SessionStart { startup: true, .. }
                | Self::TurnStart { .. }
                | Self::InputDone { .. }
        )
    }
}

/// 대화 표지의 세 상태.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dialog {
    Closed,
    Open,
    /// 대화가 열린 채 턴이 끝났다. 턴 종료 알림을 대화가 닫힐 때로 미룬다.
    Settled,
}

impl Dialog {
    fn of_stored(value: Option<&str>, generation: &str) -> Self {
        match value.and_then(|v| v.split_once(':')) {
            Some((g, "open")) if g == generation => Self::Open,
            Some((g, "settled")) if g == generation => Self::Settled,
            _ => Self::Closed,
        }
    }
}

/// (surface, 세대) 하나에 대해 이 worker가 아는 값.
#[derive(Debug, Default, Clone)]
struct Known {
    /// 확정한(또는 확정됐을 수 있는) 가장 큰 보고 순번. 0은 없음이다.
    order: i64,
    dialog: Option<Dialog>,
    launch_prompt: Option<bool>,
}

/// 처리기 기억. 플러그인 인스턴스가 하나 갖고 요청마다 넘긴다. SDK는 같은 인스턴스를 worker 하나에서 차례로
/// 부르므로 잠금이 필요 없다.
#[derive(Debug, Default)]
pub(crate) struct Memory {
    known: RefCell<HashMap<(u32, String), Known>>,
    /// 결과 본문을 두는 폴더. 플러그인에 데이터 폴더가 없으면 없다.
    results: Option<PathBuf>,
}

impl Memory {
    /// 플러그인 데이터 폴더 아래에 결과를 두는 기억.
    pub(crate) fn with_data_dir(data_dir: Option<&Path>) -> Self {
        Self {
            known: RefCell::default(),
            results: data_dir.map(|d| d.join(result::DIR)),
        }
    }

    pub(crate) fn results(&self) -> Option<&Path> {
        self.results.as_deref()
    }

    fn get(&self, surface: u32, generation: &str) -> Known {
        self.known
            .borrow()
            .get(&(surface, generation.to_owned()))
            .cloned()
            .unwrap_or_default()
    }

    fn update(&self, surface: u32, generation: &str, f: impl FnOnce(&mut Known)) {
        let mut known = self.known.borrow_mut();
        // surface의 세대가 바뀌면 이전 세대의 기억은 더 쓰지 않는다.
        known.retain(|(s, g), _| *s != surface || g == generation);
        f(known.entry((surface, generation.to_owned())).or_default());
    }

    /// launch·spawn이 시작 표지를 썼다.
    pub(crate) fn launch_prompt_written(&self, surface: u32, generation: &str) {
        self.update(surface, generation, |k| k.launch_prompt = Some(true));
    }
}

fn missing(tr: &Translator, key: &str) -> IpcMethodError {
    IpcMethodError::invalid_params(&tr.t_replace("pi.params.missing", "{key}", key))
}

fn present<'a>(params: &'a Value, key: &str) -> Option<&'a Value> {
    params.get(key).filter(|v| !v.is_null())
}

fn require_event(params: &Value, tr: &Translator) -> Result<Event, IpcMethodError> {
    let raw = present(params, "event").ok_or_else(|| missing(tr, "event"))?;
    raw.as_str().and_then(Event::parse).ok_or_else(|| {
        IpcMethodError::invalid_params(&tr.t_replace(
            "pi.hook.bad_event",
            "{raw}",
            &raw.to_string(),
        ))
    })
}

/// 보고 순번. JSON 정수 `1..=i64::MAX`만 받는다.
fn require_order(params: &Value, tr: &Translator) -> Result<i64, IpcMethodError> {
    let raw = present(params, "ord").ok_or_else(|| missing(tr, "ord"))?;
    raw.as_i64().filter(|n| *n >= 1).ok_or_else(|| {
        IpcMethodError::invalid_params(&tr.t_replace("pi.hook.bad_ord", "{raw}", &raw.to_string()))
    })
}

/// JSON bool, 또는 플래그로 준 정확한 문자열 `"true"`·`"false"`.
fn require_bool(params: &Value, key: &str, tr: &Translator) -> Result<bool, IpcMethodError> {
    let raw = present(params, key).ok_or_else(|| missing(tr, key))?;
    match raw {
        Value::Bool(b) => Ok(*b),
        Value::String(s) if s == "true" => Ok(true),
        Value::String(s) if s == "false" => Ok(false),
        other => Err(IpcMethodError::invalid_params(&t_args(
            tr,
            "pi.hook.bad_bool",
            &[("{key}", key), ("{raw}", &other.to_string())],
        ))),
    }
}

fn require_reason<'a>(
    params: &'a Value,
    allowed: &[&str],
    tr: &Translator,
) -> Result<&'a str, IpcMethodError> {
    let raw = present(params, "reason").ok_or_else(|| missing(tr, "reason"))?;
    raw.as_str().filter(|r| allowed.contains(r)).ok_or_else(|| {
        IpcMethodError::invalid_params(&t_args(
            tr,
            "pi.hook.bad_reason",
            &[
                ("{raw}", &raw.to_string()),
                ("{allowed}", &allowed.join(", ")),
            ],
        ))
    })
}

fn require_string(params: &Value, key: &str, tr: &Translator) -> Result<String, IpcMethodError> {
    match present(params, key) {
        None => Err(missing(tr, key)),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(other) => Err(IpcMethodError::invalid_params(&t_args(
            tr,
            "pi.params.not_a_string",
            &[("{key}", key), ("{raw}", &other.to_string())],
        ))),
    }
}

fn task_field<'a>(
    params: &'a Value,
    key: &str,
    tr: &Translator,
) -> Result<Option<&'a str>, IpcMethodError> {
    present(params, key)
        .map(|value| {
            value.as_str().ok_or_else(|| {
                IpcMethodError::invalid_params(&tr.t_replace(
                    "pi.hook.bad_task_field",
                    "{key}",
                    key,
                ))
            })
        })
        .transpose()
}

fn read_input<'a>(
    event: Event,
    params: &'a Value,
    tr: &Translator,
) -> Result<Report<'a>, IpcMethodError> {
    Ok(match event {
        Event::SessionStart => {
            let session = require_string(params, "session", tr)?;
            let reason = require_reason(params, &SESSION_START_REASONS, tr)?;
            Report::SessionStart {
                session,
                startup: reason == "startup",
            }
        }
        Event::TurnStart => Report::TurnStart {
            task_prompt: task_field(params, "task_prompt", tr)?,
        },
        Event::InputWait => Report::InputWait,
        Event::InputDone => Report::InputDone {
            running: require_bool(params, "running", tr)?,
        },
        Event::Settled => {
            let aborted = require_bool(params, "aborted", tr)?;
            let answer = task_field(params, "final_answer", tr)?;
            let error = task_field(params, "turn_error", tr)?;
            let task_result = match (answer, error) {
                (None, None) => None,
                _ if aborted => Some(TurnReport::Failed {
                    error: "Pi turn was aborted",
                }),
                (_, Some(error)) => Some(TurnReport::Failed { error }),
                (Some(answer), None) => Some(TurnReport::Ended {
                    final_answer: (!answer.trim().is_empty()).then_some(answer),
                }),
            };
            Report::Settled {
                aborted,
                task_result,
            }
        }
        Event::SessionEnd => Report::SessionEnd {
            quit: require_reason(params, &SESSION_END_REASONS, tr)? == "quit",
        },
    })
}

/// 세션 id 저장 조건: 1바이트 이상 1024바이트 이하이고 U+0000–U+001F·U+007F가 없다.
fn storable_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= SESSION_ID_MAX_BYTES
        && !id.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}')
}

/// 저장한 보고 순번. 다른 세대·형식 밖·범위 밖은 0이다.
fn stored_order(value: Option<&str>, generation: &str) -> i64 {
    match value.and_then(|v| v.split_once(':')) {
        Some((g, n)) if g == generation => n.parse::<i64>().ok().filter(|n| *n >= 1).unwrap_or(0),
        _ => 0,
    }
}

/// 활동 순번의 다음 값. 읽을 수 없는 값은 0으로 보고, `SEQ_CAP`에서 멈춘다.
fn next_activity_seq(value: Option<&str>, surface: u32) -> i64 {
    let current = value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0);
    if current >= SEQ_CAP as u64 {
        tracing::warn!("pi activity sequence of surface {surface} reached its cap {SEQ_CAP}");
        SEQ_CAP
    } else {
        current as i64 + 1
    }
}

fn meta_get<H: HostCall>(host: &H, surface: u32, key: &str) -> Result<Option<String>, PluginError> {
    host.call(
        "surface.meta.get",
        json!({ "surface_id": surface, "key": key }),
    )
    .map(|v| v.get("value").and_then(Value::as_str).map(str::to_owned))
}

/// 순번을 확정한 뒤의 호출. `set_state`만 실패를 돌려주고 나머지는 센다.
struct Effects<'a, H> {
    host: &'a H,
    surface: u32,
    failures: u64,
}

impl<H: HostCall> Effects<'_, H> {
    fn soft(&mut self, method: &str, params: Value) -> bool {
        match self.host.call(method, params) {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!("pi hook {method} on surface {} failed: {e}", self.surface);
                self.failures += 1;
                false
            }
        }
    }

    fn set_meta(&mut self, key: &str, value: &str) -> bool {
        let p = json!({ "surface_id": self.surface, "key": key, "value": value });
        self.soft("surface.meta.set", p)
    }

    fn unset_meta(&mut self, key: &str) -> bool {
        let p = json!({ "surface_id": self.surface, "key": key });
        self.soft("surface.meta.unset", p)
    }

    fn set_state(&mut self, state: &str) -> Result<(), IpcMethodError> {
        self.host
            .call(
                "terminal.set_state",
                json!({ "surface": self.surface, "state": state }),
            )
            .map(|_| ())
            .map_err(IpcMethodError::from)
    }

    fn fire(&mut self, event: &str) {
        let p = json!({ "surface_id": self.surface, "event": event });
        self.soft("surface.fire_hook", p);
    }

    fn completion(&mut self, kind: &str) {
        let p = json!({ "surface_id": self.surface, "kind": kind });
        self.soft("surface.completion", p);
    }

    /// 턴 종료: idle 발화와 화면 완료 알림.
    fn turn_ended(&mut self) {
        self.fire(notify::HOOK_EVENTS.idle);
        self.completion("completion");
    }
}

fn ignored(reason: &str) -> Value {
    json!({ "ignored": reason, "host_call_failures": 0 })
}

/// `pi.hook` 처리기.
pub(crate) fn handle_hook<H: HostCall>(
    host: &H,
    params: &Value,
    tr: &Translator,
    memory: &Memory,
) -> Result<Value, IpcMethodError> {
    // 1. 입력 검증. 호스트 호출 전에 끝낸다.
    let event = require_event(params, tr)?;
    let surface = require_target_surface(params, tr)?;
    let order = require_order(params, tr)?;
    let input = read_input(event, params, tr)?;

    // 2. 세대 형식.
    let Some(generation) = params
        .get("gen")
        .and_then(Value::as_str)
        .filter(|g| ids::is_generation(g))
    else {
        return Ok(ignored("no_generation"));
    };

    // 3. 지금 이 surface의 세대인지.
    let current = meta_get(host, surface, GENERATION_META_KEY).map_err(IpcMethodError::from)?;
    if current.as_deref() != Some(generation) {
        return Ok(ignored("stale_generation"));
    }

    // 4. 보고 순번. 저장값과 기억 중 큰 값보다 커야 한다.
    let known = memory.get(surface, generation);
    let stored = meta_get(host, surface, ORDER_META_KEY).map_err(IpcMethodError::from)?;
    let floor = stored_order(stored.as_deref(), generation).max(known.order);
    // 저장소에서 읽어 확인한 같은 세대의 순번도 하한으로 남긴다. 뒤 요청의 조회가 성공 null이어도 낮아지지 않는다.
    if floor > known.order {
        memory.update(surface, generation, |k| k.order = k.order.max(floor));
    }
    if order <= floor {
        return Ok(ignored("stale_order"));
    }

    // 5. 이 보고가 쓰는 표지. 조회 오류는 순번을 확정하기 전에 오류로 끝낸다.
    // 기억이 없을 때 저장소에서 값을 읽었으면 그 값을 기억에 채운다. 성공 null은 읽기 실패와 구별되지 않으므로
    // 채우지 않는다. 기억이 있으면 기억이 앞선다(쓰기 거절·응답 유실 뒤 처리기가 정한 값).
    let dialog = if input.reads_dialog() {
        let stored = meta_get(host, surface, DIALOG_META_KEY).map_err(IpcMethodError::from)?;
        match (known.dialog, stored.as_deref()) {
            (Some(d), _) => d,
            (None, Some(value)) => {
                let d = Dialog::of_stored(Some(value), generation);
                memory.update(surface, generation, |k| k.dialog = Some(d));
                d
            }
            (None, None) => Dialog::Closed,
        }
    } else {
        Dialog::Closed
    };
    let launch_prompt = if input.reads_launch_prompt() {
        let stored =
            meta_get(host, surface, LAUNCH_PROMPT_META_KEY).map_err(IpcMethodError::from)?;
        match (known.launch_prompt, stored.as_deref()) {
            (Some(p), _) => p,
            (None, Some(value)) => {
                let p = value == generation;
                memory.update(surface, generation, |k| k.launch_prompt = Some(p));
                p
            }
            (None, None) => false,
        }
    } else {
        false
    };

    // 6. 순번 확정. 쓰였을 수 있으면(응답 없음) 하한은 올리고, 거절이면 그대로 둔다.
    let written = host.call(
        "surface.meta.set",
        json!({
            "surface_id": surface,
            "key": ORDER_META_KEY,
            "value": format!("{generation}:{order}"),
        }),
    );
    match written {
        Ok(_) => memory.update(surface, generation, |k| k.order = order),
        Err(e) => {
            if !matches!(e, PluginError::HostCall { .. }) {
                memory.update(surface, generation, |k| k.order = order);
            }
            return Err(e.into());
        }
    }

    // 7. 이벤트별 호출.
    let mut fx = Effects {
        host,
        surface,
        failures: 0,
    };
    let set_dialog = |d: Dialog| memory.update(surface, generation, |k| k.dialog = Some(d));
    let mut out = json!({ "event": event.name() });
    match input {
        Report::SessionStart { session, startup } => {
            let stored = if storable_session_id(&session) {
                fx.set_meta(SESSION_META_KEY, &session)
            } else {
                fx.unset_meta(SESSION_META_KEY);
                false
            };
            out["session_stored"] = json!(stored);
            // 그 세대의 첫 보고일 때만 시작 상태를 정한다. 앞선 보고가 이미 상태를 정했다.
            if startup && floor == 0 && !launch_prompt {
                fx.set_state("idle")?;
            }
        }
        Report::TurnStart { task_prompt } => {
            match meta_get(host, surface, ACTIVITY_SEQ_META_KEY) {
                Ok(value) => {
                    let next = next_activity_seq(value.as_deref(), surface);
                    fx.set_meta(ACTIVITY_SEQ_META_KEY, &next.to_string());
                }
                Err(e) => {
                    tracing::warn!(
                        "pi hook could not read the activity sequence of {surface}: {e}"
                    );
                    fx.failures += 1;
                }
            }
            let state = fx.set_state(if dialog == Dialog::Closed {
                "active"
            } else {
                "needs_input"
            });
            if state.is_ok() && launch_prompt {
                memory.update(surface, generation, |k| k.launch_prompt = Some(false));
                fx.unset_meta(LAUNCH_PROMPT_META_KEY);
            }
            if let Some(prompt) = task_prompt {
                task_turn::send(
                    host,
                    "pi",
                    surface,
                    &TurnReport::Started {
                        prompt: Some(prompt),
                    },
                );
            }
            state?;
        }
        Report::InputWait => {
            if dialog == Dialog::Settled {
                set_dialog(Dialog::Settled);
            } else {
                set_dialog(Dialog::Open);
                fx.set_meta(DIALOG_META_KEY, &format!("{generation}:open"));
            }
            fx.set_state("needs_input")?;
            fx.fire(notify::HOOK_EVENTS.input);
            fx.completion("needs_input");
        }
        Report::InputDone { running } => {
            if dialog != Dialog::Closed {
                set_dialog(Dialog::Closed);
                fx.unset_meta(DIALOG_META_KEY);
            }
            // 첫 턴 전(같은 세대의 시작 표지가 남음)이면 보류된 턴 종료가 있어도 active만 쓴다.
            match (dialog, running || launch_prompt) {
                (Dialog::Settled, false) => {
                    fx.set_state("idle")?;
                    fx.turn_ended();
                }
                (_, true) => fx.set_state("active")?,
                (_, false) => fx.set_state("idle")?,
            }
        }
        Report::Settled {
            aborted,
            task_result,
        } => {
            out["aborted"] = json!(aborted);
            let state = match dialog {
                Dialog::Open => {
                    set_dialog(Dialog::Settled);
                    fx.set_meta(DIALOG_META_KEY, &format!("{generation}:settled"));
                    fx.set_state("needs_input")
                }
                Dialog::Settled => {
                    set_dialog(Dialog::Settled);
                    fx.set_state("needs_input")
                }
                Dialog::Closed => fx.set_state("idle"),
            };
            // 결과 줄은 턴 종료 줄보다 먼저 쓴다. 대화가 열려 턴 종료 알림을 미루는 턴의 결과도 여기서 전한다.
            if let Some(report) = &task_result {
                let turn = result::Turn {
                    child: surface,
                    generation,
                    order,
                    report,
                };
                fx.failures += result::deliver(host, memory.results(), &turn, tr);
            }
            if dialog == Dialog::Closed && state.is_ok() {
                fx.turn_ended();
            }
            // Give the surface its usual completion before the task can close it.
            if let Some(report) = task_result {
                task_turn::send(host, "pi", surface, &report);
            }
            state?;
        }
        Report::SessionEnd { quit: true } => {
            fx.set_state("idle")?;
            memory.update(surface, generation, |k| {
                k.dialog = Some(Dialog::Closed);
                k.launch_prompt = Some(false);
            });
            fx.unset_meta(SESSION_META_KEY);
            fx.unset_meta(DIALOG_META_KEY);
            fx.unset_meta(LAUNCH_PROMPT_META_KEY);
            fx.turn_ended();
        }
        Report::SessionEnd { quit: false } => match dialog {
            Dialog::Closed => return Ok(ignored("session_switch")),
            Dialog::Open | Dialog::Settled => {
                set_dialog(Dialog::Closed);
                fx.unset_meta(DIALOG_META_KEY);
                fx.set_state("idle")?;
                if dialog == Dialog::Settled {
                    fx.turn_ended();
                }
            }
        },
    }
    out["host_call_failures"] = json!(fx.failures);
    Ok(out)
}
