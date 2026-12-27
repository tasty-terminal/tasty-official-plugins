//! tell과 notify-done이 호스트에 보내는 호출과 부모 로그 쓰기를 한 순서 목록으로 본다.

use serde_json::{Value, json};
use tasty_plugin_agent_common::completion_gate::{NoticeEvent, Tail};
use tasty_plugin_sdk::{IpcMethodError, i18n::Translator};

use crate::hook::Memory;
use crate::notice::test_log;
use crate::notify::{group_prefix, handle_notify_done, handle_tell};
use crate::start_tests::{Fail, ScriptHost};

fn en() -> Translator {
    Translator::load(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("lang"),
        "en",
    )
}

fn call(method: &str, params: Value) -> (String, Value) {
    (method.to_owned(), params)
}

fn tell(host: &ScriptHost, params: Value) -> Result<Value, IpcMethodError> {
    handle_tell(host, &params, &en(), &Memory::default())
}

fn notify_done(host: &ScriptHost, params: Value) -> Result<Value, IpcMethodError> {
    handle_notify_done(host, &params, &en())
}

/// 부모 `caller`, 대상 9인 그룹의 훅 명령.
fn command(caller: u32, kind: &str, event: &str, done_from: u64, arm: u64) -> String {
    format!(
        "{}{kind} --event {event} --done-from {done_from} --arm {arm}",
        group_prefix(caller, 9)
    )
}

/// 대상 9의 훅 하나(id 포함).
fn hook(id: u64, event: &str, command: String) -> Value {
    json!({ "surface_id": 9, "event": event, "command": command, "once": true, "id": id })
}

fn set(event: &str, command: String) -> (String, Value) {
    call(
        "hook.set",
        json!({ "surface_id": 9, "event": event, "command": command, "once": true }),
    )
}

/// 결과 경로 meta 호출.
fn route(method: &str) -> (String, Value) {
    call(method, json!({ "surface_id": 9, "key": "pi-result-route" }))
}

/// 호출 목록에서 첫 `hook.set`의 `--arm` 값.
fn arm_in(calls: &[(String, Value)]) -> u64 {
    crate::start_tests::arm_of(calls)
}

// ---- tell ----

/// 보내기 전의 대상 상태와 순번 7로 정한 문턱이 꼬리에 실린다. 진행 중·입력 대기 대상은 지금 턴의 끝도 세고
/// 턴 종료를 두 번 알린다.
#[test]
fn tell_with_a_caller_reads_the_threshold_first_then_sends_then_arms() {
    let cases: [(Result<Value, Fail>, &str, u64); 6] = [
        (Ok(json!({ "state": "idle" })), "idle", 8),
        (Ok(json!({ "state": "spawn" })), "idle", 8),
        (Ok(json!({ "state": "stale" })), "idle", 8),
        (Err(Fail::Refused("gone", None)), "idle", 8),
        (Ok(json!({ "state": "active" })), "idle-twice", 7),
        (Ok(json!({ "state": "needs_input" })), "idle-twice", 7),
    ];
    for (state, idle_event, done_from) in cases {
        let host = ScriptHost::default()
            .reply("surface.meta.get", json!({ "value": "7" }))
            .reply("terminal.tell", json!({ "sent": true, "surface": 9 }));
        let host = match state.clone() {
            Ok(v) => host.reply("terminal.state", v),
            Err(f) => host.fail("terminal.state", f),
        };
        let got = tell(
            &host,
            json!({ "surface": 9, "caller_surface": 1, "message": "go\non" }),
        )
        .expect("tell");
        assert_eq!(got, json!({ "sent": true, "surface": 9 }));
        let calls = host.calls();
        let arm = arm_in(&calls);
        assert_eq!(
            calls,
            vec![
                call("terminal.state", json!({ "surface": 9 })),
                call(
                    "surface.meta.get",
                    json!({ "surface_id": 9, "key": "pi-activity-seq" })
                ),
                route("surface.meta.get"),
                route("surface.meta.unset"),
                call("terminal.tell", json!({ "surface": 9, "text": "go\non" })),
                call("hook.list", json!({ "surface_id": 9 })),
                set("pi-idle", command(1, "tell", idle_event, done_from, arm)),
                set("needs-input", command(1, "tell", "input", done_from, arm)),
                set("process-exit", command(1, "tell", "exit", done_from, arm)),
            ],
            "{done_from} {idle_event}"
        );
    }
}

#[test]
fn each_tell_takes_a_new_arm() {
    let mut arms = Vec::new();
    for _ in 0..2 {
        let host = ScriptHost::default();
        tell(
            &host,
            json!({ "surface": 9, "caller_surface": 1, "message": "m" }),
        )
        .expect("tell");
        arms.push(arm_in(&host.calls()));
    }
    assert_ne!(arms[0], arms[1]);
}

/// 호출자 없는 tell은 이전 결과 경로를 끊고 보내기만 한다. 다른 provider의 호출 문맥은 호스트 인자에 들어가지
/// 않는다.
#[test]
fn tell_without_a_caller_only_sends_and_returns_the_reply_unchanged() {
    for params in [
        json!({ "surface": 9, "message": "m" }),
        json!({ "surface": 9, "surface_id": 9, "message": "m", "caller_surface": null }),
        json!({
            "surface": 9,
            "surface_id": 9,
            "message": "m",
            "_tasty_context": { "provider": "other", "thread_id": "0190a1b2-0000-7000-8000-000000000001" },
        }),
    ] {
        let reply = json!({ "sent": true, "nested": { "a": [1] } });
        let host = ScriptHost::default().reply("terminal.tell", reply.clone());
        assert_eq!(
            tell(&host, params.clone()).expect("tell"),
            reply,
            "{params}"
        );
        assert_eq!(
            host.calls(),
            vec![
                route("surface.meta.get"),
                route("surface.meta.unset"),
                call("terminal.tell", json!({ "surface": 9, "text": "m" })),
            ],
            "{params}"
        );
    }
}

/// 일반 터미널 형태(대상만 명시, 호출자는 자동 채움)는 그 호출자로 무장한다.
#[test]
fn tell_from_a_terminal_with_an_implicit_caller_arms_for_that_caller() {
    let host = ScriptHost::default();
    tell(
        &host,
        json!({
            "surface": 9,
            "surface_id": 9,
            "caller_surface": 1,
            "message": "m",
            "_tasty_context": { "implicit": ["caller_surface"] },
        }),
    )
    .expect("tell");
    let calls = host.calls();
    assert_eq!(
        calls[4],
        call("terminal.tell", json!({ "surface": 9, "text": "m" }))
    );
    let arm = arm_in(&calls);
    assert_eq!(calls[6], set("pi-idle", command(1, "tell", "idle", 1, arm)));
}

#[test]
fn tell_input_that_cannot_name_a_target_and_message_is_refused_before_any_host_call() {
    for params in [
        json!({ "surface": 9 }),
        json!({ "surface": 9, "message": null }),
        json!({ "surface": 9, "message": 5 }),
        json!({ "message": "m" }),
        json!({ "surface": 9, "surface_id": 8, "message": "m" }),
        json!({ "surface": 9, "message": "m", "caller_surface": -1 }),
        json!({ "surface": 9, "message": "m", "caller_surface": "1" }),
        json!({ "surface": 9, "message": "m", "caller_surface": 4_294_967_296_u64 }),
    ] {
        let host = ScriptHost::default();
        let err = tell(&host, params.clone()).expect_err("refused");
        assert_eq!(err.code, -32602, "{params}: {}", err.message);
        assert!(host.calls().is_empty(), "{params}");
    }
}

/// 보내기에 실패하면 무장하지 않고 이전 무장도 그대로 둔다.
#[test]
fn a_failed_tell_keeps_the_previous_arm() {
    let previous = vec![
        hook(1, "pi-idle", command(1, "spawn", "idle", 1, 3)),
        hook(2, "process-exit", command(1, "spawn", "exit", 1, 3)),
    ];
    let host = ScriptHost::default()
        .live_hooks(previous.clone())
        .fail("terminal.tell", Fail::Refused("not sent", Some(-32602)));
    let err = tell(
        &host,
        json!({ "surface": 9, "caller_surface": 1, "message": "m" }),
    )
    .expect_err("refused");
    assert_eq!(
        (err.code, err.message.as_str()),
        (-32602, "host call 'terminal.tell' failed: not sent")
    );
    let methods: Vec<String> = host.calls().into_iter().map(|c| c.0).collect();
    assert_eq!(
        methods,
        [
            "terminal.state",
            "surface.meta.get",
            "surface.meta.get",
            "surface.meta.unset",
            "terminal.tell",
            "surface.meta.unset",
        ]
    );
    assert_eq!(host.hooks(), previous);
}

/// 같은 부모·대상의 다른 종류 무장은 새 무장이 덮고, 다른 부모의 훅은 남는다.
#[test]
fn a_tell_replaces_only_its_own_caller_and_target_group() {
    let own = [
        hook(1, "pi-idle", command(1, "spawn", "idle", 1, 3)),
        hook(2, "needs-input", command(1, "spawn", "input", 1, 3)),
        hook(3, "process-exit", command(1, "spawn", "exit", 1, 3)),
    ];
    let other_parent = hook(4, "pi-idle", command(2, "tell", "idle", 1, 4));
    let mut initial = own.to_vec();
    initial.push(other_parent.clone());
    let host = ScriptHost::default().live_hooks(initial);
    tell(
        &host,
        json!({ "surface": 9, "caller_surface": 1, "message": "m" }),
    )
    .expect("tell");
    let calls = host.calls();
    let unset: Vec<&Value> = calls
        .iter()
        .filter(|c| c.0 == "hook.unset")
        .map(|c| &c.1["hook_id"])
        .collect();
    assert_eq!(unset, [&json!(1), &json!(2), &json!(3)]);
    let arm = arm_in(&calls);
    assert_eq!(
        host.hooks(),
        vec![
            other_parent,
            hook(100, "pi-idle", command(1, "tell", "idle", 1, arm)),
            hook(101, "needs-input", command(1, "tell", "input", 1, arm)),
            hook(102, "process-exit", command(1, "tell", "exit", 1, arm)),
        ]
    );
}

// ---- notify-done ----

fn done_params(kind: &str, event: &str, done_from: i64, arm: i64) -> Value {
    json!({
        "caller_surface": 1,
        "target_surface": 9,
        "command": kind,
        "event": event,
        "done_from": done_from,
        "arm": arm,
    })
}

#[test]
fn notify_done_without_a_valid_tail_or_command_is_refused_before_any_host_call() {
    let full = done_params("tell", "idle", 8, 5);
    let mut cases = Vec::new();
    for key in [
        "caller_surface",
        "target_surface",
        "command",
        "event",
        "done_from",
        "arm",
    ] {
        let mut p = full.clone();
        p.as_object_mut().unwrap().remove(key);
        cases.push(p);
    }
    for (key, value) in [
        ("command", json!("kill")),
        ("command", json!("")),
        ("event", json!("done")),
        ("event", json!(null)),
        ("done_from", json!(-1)),
        ("arm", json!(-1)),
        ("arm", json!("5")),
        ("caller_surface", json!(-1)),
    ] {
        let mut p = full.clone();
        p[key] = value;
        cases.push(p);
    }
    for params in cases {
        let host = ScriptHost::default();
        let err = notify_done(&host, params.clone()).expect_err("refused");
        assert_eq!(err.code, -32602, "{params}: {}", err.message);
        assert!(host.calls().is_empty(), "{params}");
    }
}

/// 다시 거는 훅 명령에 실릴 두 숫자는 CLI가 i64로 읽는다. 각 필드의 i64 최댓값은 받고, 그보다 1 큰 값은
/// 호스트 호출과 부모 로그 쓰기 없이 거절한다.
#[test]
fn notify_done_numbers_above_the_signed_64_bit_range_are_refused_before_any_host_call_or_write() {
    let max = i64::MAX as u64;
    for key in ["done_from", "arm"] {
        let mut params = done_params("tell", "input", 8, 5);
        params[key] = json!(max);
        let host = target("needs_input", 8, true, vec![]);
        let (got, journal) = run(&host, params);
        assert_eq!(got, json!({ "written": true }), "{key}");
        let (done_from, arm) = if key == "arm" { (8, max) } else { (max, 5) };
        assert_eq!(
            journal.last(),
            Some(&set(
                "needs-input",
                command(1, "tell", "input", done_from, arm)
            )),
            "{key}: the hook set again carries the largest value"
        );

        let mut params = done_params("tell", "input", 8, 5);
        params[key] = json!(max + 1);
        let host = target("needs_input", 8, true, vec![]);
        test_log::take();
        let err = notify_done(&host, params).expect_err("refused");
        assert_eq!(
            (err.code, err.message),
            (
                -32602,
                format!(
                    "invalid params: Invalid '{key}' value: 9223372036854775808. Use an integer \
                     no larger than 9223372036854775807, which the hook command can carry."
                )
            )
        );
        assert_eq!(test_log::take(), vec![], "{key}: no host call and no write");
    }
}

/// 판정마다 공통 앞부분(그룹 조회 → 상태 → 순번) 뒤의 호출과 부모 로그 줄을 한 목록에서 본다.
fn common() -> Vec<(String, Value)> {
    vec![
        call("hook.list", json!({ "surface_id": 9 })),
        call("terminal.state", json!({ "surface": 9 })),
        call(
            "surface.meta.get",
            json!({ "surface_id": 9, "key": "pi-activity-seq" }),
        ),
    ]
}

fn append(line: &str) -> (String, Value) {
    call(
        test_log::APPEND,
        json!({ "caller_surface": 1, "line": line }),
    )
}

/// 대상 9의 상태·순번·생존을 정한 호스트. 훅 표는 `hooks`로 시작한다.
fn target(state: &str, seq: u64, alive: bool, hooks: Vec<Value>) -> ScriptHost {
    ScriptHost::default()
        .live_hooks(hooks)
        .reply("terminal.state", json!({ "state": state }))
        .reply("surface.meta.get", json!({ "value": seq.to_string() }))
        .reply("surface.locate", json!({ "exists": alive }))
}

fn run(host: &ScriptHost, params: Value) -> (Value, Vec<(String, Value)>) {
    test_log::take();
    let got = notify_done(host, params).expect("notify-done");
    (got, test_log::take())
}

#[test]
fn a_reached_turn_end_writes_one_info_line_once() {
    let arm = 1_001;
    let rest = vec![
        hook(1, "needs-input", command(1, "tell", "input", 8, arm)),
        hook(2, "process-exit", command(1, "tell", "exit", 8, arm)),
    ];
    let host = target("idle", 8, true, rest.clone());
    let params = done_params("tell", "idle", 8, arm as i64);
    let (got, journal) = run(&host, params.clone());
    assert_eq!(got, json!({ "written": true }));
    let mut want = common();
    want.push(append("[info] surface 9 finished its turn (via tell)"));
    assert_eq!(journal, want);
    assert_eq!(host.hooks(), rest, "the rest of the arm stays");

    // 같은 명령이 곧바로 다시 실행돼도 줄을 쓰지 않는다.
    let (got, journal) = run(&host, params);
    assert_eq!(got, json!({ "written": false }));
    assert_eq!(journal, common());
}

#[test]
fn a_turn_end_without_new_activity_or_an_input_that_no_longer_waits_writes_nothing_and_rearms() {
    // 순번이 문턱 아래인 idle.
    let arm = 1_002;
    let host = target("idle", 7, true, vec![]);
    let (got, journal) = run(&host, done_params("spawn", "idle", 8, arm as i64));
    assert_eq!(got, json!({ "written": false }));
    let mut want = common();
    want.extend([
        call("surface.locate", json!({ "surface_id": 9 })),
        call("hook.list", json!({ "surface_id": 9 })),
        set("pi-idle", command(1, "spawn", "idle", 8, arm)),
    ]);
    assert_eq!(journal, want);

    // 처리 시점에 입력 대기가 아닌 input. 자기 이벤트 훅이 남아 있으면 다시 걸지 않는다.
    let arm = 1_003;
    let host = target(
        "active",
        9,
        true,
        vec![hook(1, "needs-input", command(1, "tell", "input", 8, arm))],
    );
    let (got, journal) = run(&host, done_params("tell", "input", 8, arm as i64));
    assert_eq!(got, json!({ "written": false }));
    let mut want = common();
    want.extend([
        call("surface.locate", json!({ "surface_id": 9 })),
        call("hook.list", json!({ "surface_id": 9 })),
    ]);
    assert_eq!(journal, want);
}

/// 입력 대기는 warning 한 줄을 쓴 뒤 자기 훅을 다시 건다. 쓰기가 실패해도 다시 건다.
#[test]
fn an_input_wait_writes_a_warning_before_rearming_even_when_the_write_fails() {
    let arm = 1_004;
    let mut after = common();
    after.extend([
        call("surface.locate", json!({ "surface_id": 9 })),
        call("hook.list", json!({ "surface_id": 9 })),
        set("needs-input", command(1, "tell", "input", 8, arm)),
    ]);

    let host = target("needs_input", 8, true, vec![]);
    let (got, journal) = run(&host, done_params("tell", "input", 8, arm as i64));
    assert_eq!(got, json!({ "written": true }));
    let mut want = after.clone();
    want.insert(
        3,
        append("[warning] surface 9 is waiting for input (via tell)"),
    );
    assert_eq!(journal, want);

    let host = target("needs_input", 8, true, vec![]);
    test_log::take();
    test_log::fail_next_append();
    let got = notify_done(&host, done_params("tell", "input", 8, arm as i64)).expect("ok");
    assert_eq!(got, json!({ "written": false }));
    // 쓰기를 시도해 실패했다(건너뛴 것이 아니다). 실패한 시도의 인자와 위치를 보고, 성공한 줄은 없다.
    let journal = test_log::take();
    let mut want = after.clone();
    want.insert(
        3,
        (
            test_log::APPEND_FAILED.to_owned(),
            json!({
                "caller_surface": 1,
                "line": "[warning] surface 9 is waiting for input (via tell)",
            }),
        ),
    );
    assert_eq!(journal, want);
    assert!(journal.iter().all(|(m, _)| m != test_log::APPEND));
}

#[test]
fn an_exit_writes_an_error_line_and_a_gone_target_loses_its_hooks() {
    let arm = 1_005;
    let host = target("exited", 3, true, vec![]);
    let (got, journal) = run(&host, done_params("spawn", "exit", 1, arm as i64));
    assert_eq!(got, json!({ "written": true }));
    let mut want = common();
    want.extend([
        append("[error] surface 9 exited (via spawn)"),
        call("surface.locate", json!({ "surface_id": 9 })),
        call("hook.list", json!({ "surface_id": 9 })),
        set("process-exit", command(1, "spawn", "exit", 1, arm)),
    ]);
    assert_eq!(journal, want);

    // 대상이 사라졌으면 다시 걸지 않고 자기 무장의 남은 훅을 지운다.
    let arm = 1_006;
    let other_parent = hook(7, "pi-idle", command(2, "tell", "idle", 1, 99));
    let host = target(
        "exited",
        3,
        false,
        vec![
            hook(5, "pi-idle", command(1, "spawn", "idle", 1, arm)),
            other_parent.clone(),
        ],
    );
    let (got, journal) = run(&host, done_params("spawn", "exit", 1, arm as i64));
    assert_eq!(got, json!({ "written": true }));
    let mut want = common();
    want.extend([
        append("[error] surface 9 exited (via spawn)"),
        call("surface.locate", json!({ "surface_id": 9 })),
        call("hook.list", json!({ "surface_id": 9 })),
        call("hook.unset", json!({ "hook_id": 5 })),
    ]);
    assert_eq!(journal, want);
    assert_eq!(host.hooks(), vec![other_parent]);
}

/// 그룹에 다른 무장이 있으면 늦은 명령은 줄을 쓰지 않고 자기 무장만 치운다.
#[test]
fn a_late_command_of_a_replaced_arm_writes_nothing_and_retires_its_own_hooks() {
    let (old, new) = (1_007, 1_008);
    let newer = hook(10, "pi-idle", command(1, "tell", "idle", 9, new));
    let host = target(
        "idle",
        9,
        true,
        vec![
            hook(4, "process-exit", command(1, "spawn", "exit", 1, old)),
            newer.clone(),
        ],
    );
    let (got, journal) = run(&host, done_params("spawn", "idle", 1, old as i64));
    assert_eq!(got, json!({ "written": false }));
    let mut want = common();
    want.extend([
        call("hook.list", json!({ "surface_id": 9 })),
        call("hook.unset", json!({ "hook_id": 4 })),
    ]);
    assert_eq!(journal, want);
    assert_eq!(host.hooks(), vec![newer]);
}

/// 두 번 알리는 무장의 첫 완료는 한 줄을 쓰고, 그때 순번 다음부터 세는 턴 종료 훅을 같은 무장으로 건다.
#[test]
fn the_first_end_of_a_twice_arm_writes_a_line_and_arms_the_next_turn_end() {
    let arm = 1_009;
    let host = target("idle", 8, true, vec![]);
    let (got, journal) = run(&host, done_params("tell", "idle-twice", 7, arm as i64));
    assert_eq!(got, json!({ "written": true }));
    let mut want = common();
    want.extend([
        append("[info] surface 9 finished its turn (via tell)"),
        call("surface.locate", json!({ "surface_id": 9 })),
        call("hook.list", json!({ "surface_id": 9 })),
        set("pi-idle", command(1, "tell", "idle", 9, arm)),
    ]);
    assert_eq!(journal, want);
    let tail = Tail::of_params(&done_params("tell", "idle", 9, arm as i64)).expect("tail");
    assert_eq!(
        (tail.event, tail.twice, tail.done_from),
        (NoticeEvent::Idle, false, 9)
    );
}

/// 쓰이지 않은 실패 주입은 기록을 꺼낼 때 시험을 실패시킨다. 주입을 조용히 지우면 쓰기를 건너뛴 시험도 통과한다.
#[test]
#[should_panic(expected = "an injected write failure was never used")]
fn an_unused_write_failure_injection_fails_the_test() {
    test_log::take();
    test_log::fail_next_append();
    test_log::take();
}
