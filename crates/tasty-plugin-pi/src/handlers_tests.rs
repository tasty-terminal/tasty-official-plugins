//! 분기와 처리기가 호스트에 보내는 메서드·인자와 돌려주는 값을 기록형 호스트로 본다.

use std::cell::RefCell;

use serde_json::{Value, json};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::{IpcMethodError, PluginError, i18n::Translator};

use crate::dispatch;

/// 받은 호출을 기록하고 정해 둔 응답을 돌려주는 호스트.
pub(crate) struct Recorder {
    calls: RefCell<Vec<(String, Value)>>,
    reply: Result<Value, (String, Option<i32>)>,
}

impl Recorder {
    pub(crate) fn ok(reply: Value) -> Self {
        Self {
            calls: RefCell::new(Vec::new()),
            reply: Ok(reply),
        }
    }

    fn failing(message: &str, code: Option<i32>) -> Self {
        Self {
            calls: RefCell::new(Vec::new()),
            reply: Err((message.to_owned(), code)),
        }
    }

    pub(crate) fn calls(&self) -> Vec<(String, Value)> {
        self.calls.borrow().clone()
    }
}

impl HostCall for Recorder {
    fn call(&self, method: &str, params: Value) -> Result<Value, PluginError> {
        self.calls.borrow_mut().push((method.to_owned(), params));
        match &self.reply {
            Ok(v) => Ok(v.clone()),
            Err((message, code)) => Err(PluginError::HostCall {
                method: method.to_owned(),
                message: message.clone(),
                code: *code,
            }),
        }
    }
}

fn run(method: &str, params: Value, host: &Recorder) -> Result<Value, IpcMethodError> {
    dispatch(method, &params, host, &Translator::default())
}

/// 요청 하나를 넣고, 호스트 호출이 하나도 없이 invalid_params로 끝나는지 본다.
fn assert_refused_without_call(method: &str, params: Value) {
    let host = Recorder::ok(json!({}));
    let err = run(method, params.clone(), &host).expect_err("refused");
    assert_eq!(err.code, -32602, "{method} {params}: {}", err.message);
    assert!(
        host.calls().is_empty(),
        "{method} {params}: {:?}",
        host.calls()
    );
}

/// 고정 대응: 명령 이름, 그 명령의 IPC 메서드, 그 메서드가 부르는 호스트 메서드.
pub(crate) const COMMANDS: [(&str, &str, &str); 4] = [
    ("children", "pi.children", "terminal.children"),
    ("parent", "pi.parent_of", "terminal.parent"),
    ("state", "pi.state", "terminal.state"),
    ("kill", "pi.kill", "terminal.kill"),
];

#[test]
fn each_method_calls_its_host_method_once_and_returns_the_reply_unchanged() {
    for (_, method, host_method) in COMMANDS {
        let reply = json!({ "from": host_method, "nested": [1, 2] });
        let host = Recorder::ok(reply.clone());
        let got = run(method, json!({ "surface": 7, "child": 2 }), &host)
            .unwrap_or_else(|e| panic!("{method}: {}", e.message));
        assert_eq!(got, reply, "{method} returns the host reply as is");
        let calls = host.calls();
        assert_eq!(calls.len(), 1, "{method}: {calls:?}");
        assert_eq!(calls[0].0, host_method, "{method}");
    }
}

#[test]
fn the_target_goes_to_the_host_as_one_surface_key() {
    let cases = [
        (
            "pi.children",
            json!({ "surface": 7 }),
            json!({ "surface": 7 }),
        ),
        (
            "pi.parent_of",
            json!({ "surface": 7 }),
            json!({ "surface": 7 }),
        ),
        ("pi.state", json!({ "surface": 7 }), json!({ "surface": 7 })),
        (
            "pi.kill",
            json!({ "surface": 7, "child": 2 }),
            json!({ "surface": 7, "child": 2 }),
        ),
        (
            "pi.children",
            json!({ "surface_id": 7 }),
            json!({ "surface": 7 }),
        ),
        (
            "pi.children",
            json!({ "surface": 7, "surface_id": 7 }),
            json!({ "surface": 7 }),
        ),
        (
            "pi.parent_of",
            json!({ "surface_id": 7 }),
            json!({ "surface": 7 }),
        ),
        (
            "pi.parent_of",
            json!({ "surface": 7, "surface_id": 7 }),
            json!({ "surface": 7 }),
        ),
        (
            "pi.state",
            json!({ "surface_id": 7 }),
            json!({ "surface": 7 }),
        ),
        (
            "pi.state",
            json!({ "surface": 7, "surface_id": 7 }),
            json!({ "surface": 7 }),
        ),
        (
            "pi.kill",
            json!({ "surface_id": 7, "child": 2 }),
            json!({ "surface": 7, "child": 2 }),
        ),
        (
            "pi.kill",
            json!({ "surface": 7, "surface_id": 7, "child": 2 }),
            json!({ "surface": 7, "child": 2 }),
        ),
    ];
    for (method, params, sent) in cases {
        let host = Recorder::ok(json!({}));
        run(method, params.clone(), &host).unwrap_or_else(|e| panic!("{params}: {}", e.message));
        let calls = host.calls();
        assert_eq!(calls.len(), 1, "{method} {params}: {calls:?}");
        assert_eq!(calls[0].1, sent, "{method} {params}");
    }
}

#[test]
fn a_conflicting_or_malformed_target_is_refused_before_any_host_call() {
    for (_, method, _) in COMMANDS {
        for target in [
            json!({ "surface": 7, "surface_id": 8 }),
            json!({ "surface": 4_294_967_296_u64 }),
            json!({ "surface_id": 4_294_967_296_u64 }),
            json!({ "surface": -1 }),
            json!({ "surface": "7" }),
        ] {
            let mut params = target;
            params["child"] = json!(2);
            assert_refused_without_call(method, params);
        }
    }
}

#[test]
fn children_without_a_target_leaves_the_parent_to_the_host() {
    // 응답 객체를 그대로 돌려줘야 --format json 출력이 호스트와 같다. 배열만 꺼내면 안 된다.
    let reply = json!({ "children": [{ "index": 2, "surface_id": 9 }] });
    let host = Recorder::ok(reply.clone());
    let got = run("pi.children", json!({}), &host).expect("children");
    assert_eq!(got, reply, "the children reply is returned whole");
    assert_eq!(
        host.calls(),
        vec![("terminal.children".to_owned(), json!({}))]
    );
}

#[test]
fn kill_needs_a_child_index_that_fits_u32() {
    for params in [
        json!({ "surface": 7 }),
        json!({ "surface": 7, "child": null }),
        json!({ "surface": 7, "child": 4_294_967_296_u64 }),
        json!({ "surface": 7, "child": -1 }),
        json!({ "surface": 7, "child": "2" }),
    ] {
        assert_refused_without_call("pi.kill", params);
    }
}

#[test]
fn kill_without_a_target_sends_the_child_alone_once() {
    let reply = json!({ "killed_surface_id": 9, "child_index": 2 });
    let host = Recorder::ok(reply.clone());
    let got = run("pi.kill", json!({ "child": 2 }), &host).expect("kill");
    assert_eq!(got, reply);
    assert_eq!(
        host.calls(),
        vec![("terminal.kill".to_owned(), json!({ "child": 2 }))]
    );
}

#[test]
fn parent_and_state_need_a_target() {
    for method in ["pi.parent_of", "pi.state"] {
        assert_refused_without_call(method, json!({}));
        assert_refused_without_call(method, json!({ "surface": null }));
    }
}

#[test]
fn a_host_error_keeps_its_code_and_the_sdk_message() {
    for (_, method, host_method) in COMMANDS {
        let host = Recorder::failing("missing", Some(-32004));
        let err = run(method, json!({ "surface": 7, "child": 2 }), &host).expect_err("host error");
        assert_eq!(err.code, -32004, "{method}");
        assert_eq!(
            err.message,
            format!("host call '{host_method}' failed: missing"),
            "{method}"
        );

        let host = Recorder::failing("gone", None);
        let err = run(method, json!({ "surface": 7, "child": 2 }), &host).expect_err("host error");
        assert_eq!(err.code, -32000, "{method} without a host code");
    }
}

#[test]
fn methods_of_later_versions_are_not_found() {
    for method in [
        "pi.launch",
        "pi.spawn",
        "pi.tell",
        "pi.hook",
        "pi.install",
        "pi.uninstall",
        "pi.notify_done",
        "pi.parent",
        "pi.result",
        "terminal.children",
    ] {
        let host = Recorder::ok(json!({}));
        let err = run(method, json!({ "surface": 7, "child": 2 }), &host).expect_err(method);
        assert_eq!(err.code, -32601, "{method}");
        assert!(host.calls().is_empty(), "{method}");
    }
}
