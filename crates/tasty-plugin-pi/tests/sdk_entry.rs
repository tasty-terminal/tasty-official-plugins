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

/// Kills the plugin if a check fails before it exits on its own.
struct Plugin(Child);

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
    cmd.env("TASTY_PLUGIN_ID", "com.tasty.pi")
        .env("TASTY_HOST_IPC_PORT", port.to_string())
        .env("TASTY_PLUGIN_TOKEN", "test-token")
        .env("TASTY_HOST_API_VERSION", "1")
        .env("TASTY_PLUGIN_DIR", env!("CARGO_MANIFEST_DIR"))
        .env("TASTY_LOCALE", "en")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Plugin(cmd.spawn().expect("start the plugin"))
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
