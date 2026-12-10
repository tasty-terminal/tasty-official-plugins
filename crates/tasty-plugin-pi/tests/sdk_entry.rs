//! Runs the built plugin against a test host on a local socket, the way Tasty starts it: the
//! plugin authenticates, says hello, and an ipc.invoke of a declared method goes through
//! the SDK entry point into the plugin's dispatch, which calls the host and returns the
//! host's answer. No Tasty install or registration is needed.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(20);

/// Kills the plugin if a check fails before it exits on its own. The second field is the
/// temporary folder the plugin was given; it is removed when this value is dropped.
struct Plugin(Child, #[allow(dead_code)] tempfile::TempDir);

impl Drop for Plugin {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let killed = self.0.kill();
            drop(killed);
            let reaped = self.0.wait();
            drop(reaped);
        }
    }
}

fn start_plugin(port: u16) -> Plugin {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tasty-plugin-pi"));
    // Settings the test process inherited from a Tasty terminal must not reach the plugin.
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TASTY_") {
            cmd.env_remove(key);
        }
    }
    // The plugin sweeps stale prompt files in its temporary folder when it starts, and writes
    // prompt files there. Give it a folder of its own so it never touches the real one.
    let tmp = tempfile::tempdir().expect("temporary folder for the plugin");
    cmd.env("TASTY_PLUGIN_ID", "com.tasty.pi")
        .env("TASTY_HOST_IPC_PORT", port.to_string())
        .env("TASTY_PLUGIN_TOKEN", "test-token")
        .env("TASTY_HOST_API_VERSION", "1")
        .env("TASTY_PLUGIN_DIR", env!("CARGO_MANIFEST_DIR"))
        .env("TASTY_LOCALE", "en")
        .env("TMPDIR", tmp.path())
        .env("TMP", tmp.path())
        .env("TEMP", tmp.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Plugin(cmd.spawn().expect("start the plugin"), tmp)
}

fn accept(listener: &TcpListener) -> TcpStream {
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let deadline = Instant::now() + WAIT;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).expect("blocking stream");
                stream.set_read_timeout(Some(WAIT)).expect("read timeout");
                return stream;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "the plugin did not connect");
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => panic!("accept: {e}"),
        }
    }
}

fn read_json(reader: &mut BufReader<TcpStream>) -> Value {
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .expect("read a line from the plugin");
    assert!(n > 0, "the plugin closed the connection");
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line}"))
}

fn send(stream: &mut TcpStream, message: &Value) {
    writeln!(stream, "{message}").expect("write to the plugin");
    stream.flush().expect("flush");
}

/// Reads lines until the response to the request `id`, skipping the plugin's acks of the
/// host's own requests.
fn response(reader: &mut BufReader<TcpStream>, id: u64) -> Value {
    loop {
        let message = read_json(reader);
        if message.get("id").and_then(Value::as_u64) == Some(id) {
            return message;
        }
    }
}

#[test]
fn a_declared_method_goes_through_the_sdk_entry_to_the_host() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let port = listener.local_addr().expect("address").port();
    let mut plugin = start_plugin(port);
    let mut stream = accept(&listener);
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));

    let auth = read_json(&mut reader);
    assert_eq!(auth["plugin_id"], "com.tasty.pi", "{auth}");
    assert_eq!(auth["token"], "test-token", "{auth}");
    send(&mut stream, &json!({ "auth_ack": { "ok": true } }));

    let hello = read_json(&mut reader);
    assert_eq!(hello["event"]["kind"], "hello", "{hello}");
    assert_eq!(hello["event"]["plugin_id"], "com.tasty.pi", "{hello}");
    assert_eq!(
        hello["event"]["version"],
        env!("CARGO_PKG_VERSION"),
        "{hello}"
    );
    // pi calls nothing from on_start, so the SDK's end-of-start event comes right after hello,
    // before the plugin takes any request.
    let started = read_json(&mut reader);
    assert_eq!(started["event"]["kind"], "start_finished", "{started}");

    send(
        &mut stream,
        &json!({
            "method": "ipc.invoke",
            "params": { "method": "pi.state", "params": { "surface": 7, "surface_id": 7 } },
            "id": 1,
        }),
    );
    let call = read_json(&mut reader);
    let event = &call["event"];
    assert_eq!(event["kind"], "ipc_call", "{call}");
    assert_eq!(event["method"], "terminal.state", "{call}");
    assert_eq!(event["params"], json!({ "surface": 7 }), "{call}");
    let call_id = event["call_id"].as_u64().expect("call_id");

    let state = json!({ "surface_id": 7, "state": "idle" });
    send(
        &mut stream,
        &json!({
            "method": "ipc.result",
            "params": { "call_id": call_id, "result": state },
            "id": 2,
        }),
    );
    let answer = response(&mut reader, 1);
    assert_eq!(answer["result"], state, "{answer}");
    assert!(answer.get("error").is_none_or(Value::is_null), "{answer}");

    send(
        &mut stream,
        &json!({ "method": "shutdown", "params": {}, "id": 3 }),
    );
    response(&mut reader, 3);
    let deadline = Instant::now() + WAIT;
    while matches!(plugin.0.try_wait(), Ok(None)) {
        assert!(
            Instant::now() < deadline,
            "the plugin did not exit after shutdown"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Starts the plugin and finishes the handshake.
fn connect(listener: &TcpListener) -> (Plugin, TcpStream, BufReader<TcpStream>) {
    let port = listener.local_addr().expect("address").port();
    let plugin = start_plugin(port);
    let mut stream = accept(listener);
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    read_json(&mut reader);
    send(&mut stream, &json!({ "auth_ack": { "ok": true } }));
    let hello = read_json(&mut reader);
    assert_eq!(hello["event"]["kind"], "hello", "{hello}");
    (plugin, stream, reader)
}

/// One expected host call: method, params, and the answer (a result, or an error code and text).
type Step = (&'static str, Value, Result<Value, (i32, &'static str)>);

/// Sends one `ipc.invoke` and answers the plugin's host calls from `script` in order, checking
/// each call's method and params. Returns the response to the request.
fn invoke(
    stream: &mut TcpStream,
    reader: &mut BufReader<TcpStream>,
    id: u64,
    method: &str,
    params: Value,
    script: &[Step],
) -> Value {
    invoke_noting_refusals(stream, reader, id, method, params, script).0
}

/// Like [`invoke`], and also returns the method and call id of each host call this host refused,
/// as the host saw them on the socket.
fn invoke_noting_refusals(
    stream: &mut TcpStream,
    reader: &mut BufReader<TcpStream>,
    id: u64,
    method: &str,
    params: Value,
    script: &[Step],
) -> (Value, Vec<(String, u64)>) {
    let mut refused = Vec::new();
    send(
        stream,
        &json!({ "method": "ipc.invoke", "params": { "method": method, "params": params }, "id": id }),
    );
    let mut next = 0;
    loop {
        let message = read_json(reader);
        if message.get("id").and_then(Value::as_u64) == Some(id) {
            assert_eq!(
                next,
                script.len(),
                "host calls answered before the response"
            );
            return (message, refused);
        }
        let event = &message["event"];
        if event["kind"] != "ipc_call" {
            continue;
        }
        let (want_method, want_params, answer) = script
            .get(next)
            .unwrap_or_else(|| panic!("unexpected host call {message}"));
        next += 1;
        assert_eq!(event["method"], *want_method, "{message}");
        assert_eq!(event["params"], *want_params, "{message}");
        let call_id = event["call_id"].as_u64().expect("call_id");
        let result = match answer {
            Ok(v) => json!({ "call_id": call_id, "result": v }),
            Err((code, text)) => {
                refused.push(((*want_method).to_owned(), call_id));
                json!({ "call_id": call_id, "error": text, "error_code": code })
            }
        };
        send(
            stream,
            &json!({ "method": "ipc.result", "params": result, "id": 10_000 + call_id }),
        );
    }
}

const GEN: &str = "0123456789abcdef";

fn get(key: &str, value: Value) -> Step {
    (
        "surface.meta.get",
        json!({ "surface_id": 7, "key": key }),
        Ok(json!({ "value": value })),
    )
}

fn turn_start(ord: i64) -> Value {
    json!({ "event": "turn-start", "surface": 7, "gen": GEN, "ord": ord })
}

/// A full turn-start whose order write and activity raise succeed; `state` answers the state write.
fn full_turn(ord: i64, state: Result<Value, (i32, &'static str)>) -> Vec<Step> {
    vec![
        get("pi-gen", json!(GEN)),
        get("pi-hook-ord", Value::Null),
        get("pi-dialog", Value::Null),
        get("pi-launch-prompt", Value::Null),
        (
            "surface.meta.set",
            json!({ "surface_id": 7, "key": "pi-hook-ord", "value": format!("{GEN}:{ord}") }),
            Ok(json!({})),
        ),
        get("pi-activity-seq", Value::Null),
        (
            "surface.meta.set",
            json!({ "surface_id": 7, "key": "pi-activity-seq", "value": "1" }),
            Ok(json!({})),
        ),
        (
            "terminal.set_state",
            json!({ "surface": 7, "state": "active" }),
            state,
        ),
    ]
}

fn shut_down(plugin: &mut Plugin, stream: &mut TcpStream, reader: &mut BufReader<TcpStream>) {
    send(
        stream,
        &json!({ "method": "shutdown", "params": {}, "id": 999 }),
    );
    response(reader, 999);
    let deadline = Instant::now() + WAIT;
    while matches!(plugin.0.try_wait(), Ok(None)) {
        assert!(Instant::now() < deadline, "the plugin did not exit");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The hook handler's memory lives as long as the plugin: after a report consumed its order and
/// only the state write failed, the same plugin ignores that order and a smaller one even when
/// the store answers the order read with no value. A new plugin cannot tell and applies it.
#[test]
fn the_hook_memory_lasts_across_requests_of_one_plugin_process() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let (mut plugin, mut stream, mut reader) = connect(&listener);
    let (answer, refused) = invoke_noting_refusals(
        &mut stream,
        &mut reader,
        1,
        "pi.hook",
        turn_start(3),
        &full_turn(3, Err((-32603, "store write failed"))),
    );
    assert_eq!(answer["error_code"], -32603, "{answer}");
    // The SDK names a refused call by its call id; the rest of the text is the host's message.
    // The id is the one the host refused on the socket, not one read back from the reply.
    let [(refused_method, call)] = refused.as_slice() else {
        panic!("one refused host call: {refused:?}");
    };
    assert_eq!(refused_method, "terminal.set_state");
    assert_eq!(
        answer["error"],
        format!("host call 'call#{call}' failed: store write failed"),
        "{answer}"
    );
    for (id, ord) in [(2, 3), (3, 2)] {
        let answer = invoke(
            &mut stream,
            &mut reader,
            id,
            "pi.hook",
            turn_start(ord),
            &[get("pi-gen", json!(GEN)), get("pi-hook-ord", Value::Null)],
        );
        assert_eq!(
            answer["result"],
            json!({ "ignored": "stale_order", "host_call_failures": 0 }),
            "{answer}"
        );
    }
    shut_down(&mut plugin, &mut stream, &mut reader);

    let (mut plugin, mut stream, mut reader) = connect(&listener);
    let answer = invoke(
        &mut stream,
        &mut reader,
        1,
        "pi.hook",
        turn_start(2),
        &full_turn(2, Ok(json!({}))),
    );
    assert_eq!(
        answer["result"],
        json!({ "event": "turn-start", "host_call_failures": 0 }),
        "{answer}"
    );
    shut_down(&mut plugin, &mut stream, &mut reader);
}
