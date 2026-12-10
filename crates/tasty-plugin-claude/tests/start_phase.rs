//! Runs the built plugin against a test host on a local socket and checks the order of the
//! lines it writes while it starts. A host that takes the end-of-start event accepts
//! `settings.initialize_input_rule` from a plugin only before that event, and refuses it after
//! with -32024. So the plugin must send the call from on_start, before the event, once, and
//! must finish starting whatever the host answers. The real claude and codex commands are
//! never run: the plugin gets an empty PATH and its own home and temporary folders.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(20);
const INPUT_RULE: &str = "settings.initialize_input_rule";
/// Error code a host that takes the end-of-start event gives a call outside the start phase.
const OUTSIDE_START: i32 = -32024;
/// The end-of-start event must come well inside the plugin's own wait limit for this call
/// (`INPUT_DEFAULT_TIMEOUT`, 5 seconds) when the host answers at once.
const PROMPT: Duration = Duration::from_secs(2);
/// How long the host keeps listening after the end-of-start event for a late repeat of the call.
const WATCH: Duration = Duration::from_secs(3);

/// Kills the plugin if a check fails before it exits on its own. The second field is the
/// folder the plugin was given as its home and temporary folder; it is removed when this
/// value is dropped.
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
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tasty-plugin-claude"));
    // Settings the test process inherited from a Tasty terminal or an agent session must not
    // reach the plugin.
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("TASTY_") || name.starts_with("CLAUDE") || name.starts_with("CODEX") {
            cmd.env_remove(key);
        }
    }
    // The plugin sweeps stale prompt files in its temporary folder when it starts and may read
    // files under the home folder. Give it folders of its own so it never touches the real ones,
    // and a PATH with no claude or codex on it.
    let root = tempfile::tempdir().expect("temporary folder for the plugin");
    let dir = |name: &str| {
        let path = root.path().join(name);
        std::fs::create_dir(&path).expect("plugin folder");
        path
    };
    let (home, tmp, bin) = (dir("home"), dir("tmp"), dir("bin"));
    for key in ["ANTHROPIC_API_KEY", "OPENAI_API_KEY"] {
        cmd.env_remove(key);
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
        "APPDATA",
        "LOCALAPPDATA",
    ] {
        cmd.env(key, &home);
    }
    cmd.env("TASTY_PLUGIN_ID", "com.tasty.claude")
        .env("TASTY_HOST_IPC_PORT", port.to_string())
        .env("TASTY_PLUGIN_TOKEN", "test-token")
        .env("TASTY_HOST_API_VERSION", "1")
        .env("TASTY_PLUGIN_DIR", env!("CARGO_MANIFEST_DIR"))
        .env("TASTY_LOCALE", "en")
        .env("TMPDIR", &tmp)
        .env("TMP", &tmp)
        .env("TEMP", &tmp)
        .env("PATH", &bin)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Plugin(cmd.spawn().expect("start the plugin"), root)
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

/// Reads the plugin's lines on a thread of its own, so the host can wait for the next line
/// with a deadline without losing half a line to a read timeout.
fn lines(stream: &TcpStream) -> Receiver<Value> {
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let message =
                        serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line}"));
                    if tx.send(message).is_err() {
                        break;
                    }
                }
            }
        }
    });
    rx
}

/// The next line, or `None` when none came before `deadline`.
fn next_before(rx: &Receiver<Value>, deadline: Instant) -> Option<Value> {
    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(message) => Some(message),
        Err(RecvTimeoutError::Timeout) => None,
        Err(RecvTimeoutError::Disconnected) => panic!("the plugin closed the connection"),
    }
}

fn next(rx: &Receiver<Value>) -> Value {
    next_before(rx, Instant::now() + WAIT).expect("a line from the plugin")
}

fn send(stream: &mut TcpStream, message: &Value) {
    writeln!(stream, "{message}").expect("write to the plugin");
    stream.flush().expect("flush");
}

/// Answers one host call: the input default with `input_answer`, anything else (the start
/// threads' terminal queries) with "method not found", which the plugin logs and goes on.
fn answer(stream: &mut TcpStream, call: &Value, input_answer: &Result<Value, (i32, &str)>) {
    let event = &call["event"];
    let call_id = event["call_id"].as_u64().expect("call_id");
    let reply = if event["method"] == INPUT_RULE {
        input_answer.clone()
    } else {
        Err((-32601, "method not found"))
    };
    let params = match reply {
        Ok(result) => json!({ "call_id": call_id, "result": result }),
        Err((code, text)) => json!({ "call_id": call_id, "error": text, "error_code": code }),
    };
    send(
        stream,
        &json!({ "method": "ipc.result", "params": params, "id": call_id + 10_000 }),
    );
}

fn is_call(message: &Value) -> bool {
    message["event"]["kind"] == "ipc_call"
}

fn is_input_rule_call(message: &Value) -> bool {
    is_call(message) && message["event"]["method"] == INPUT_RULE
}

/// What the host saw while the plugin started.
struct Start {
    /// Input default calls before the end-of-start event.
    calls_before_end: usize,
    /// Time from the answer to the input default call to the end-of-start event.
    end_after_answer: Duration,
    /// Input default calls in [`WATCH`] after the end-of-start event and up to the shutdown reply.
    calls_after_end: usize,
}

/// Starts the plugin, answers the input default call with `input_answer`, watches the lines
/// until the end-of-start event and for [`WATCH`] after it, then shuts the plugin down and
/// waits for it to exit.
fn run_start(input_answer: Result<Value, (i32, &str)>) -> Start {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let port = listener.local_addr().expect("address").port();
    let mut plugin = start_plugin(port);
    let mut stream = accept(&listener);
    let rx = lines(&stream);

    let auth = next(&rx);
    assert_eq!(auth["plugin_id"], "com.tasty.claude", "{auth}");
    assert_eq!(auth["token"], "test-token", "{auth}");
    send(&mut stream, &json!({ "auth_ack": { "ok": true } }));

    let hello = next(&rx);
    assert_eq!(hello["event"]["kind"], "hello", "{hello}");
    assert_eq!(hello["event"]["plugin_id"], "com.tasty.claude", "{hello}");
    assert_eq!(
        hello["event"]["version"],
        env!("CARGO_PKG_VERSION"),
        "{hello}"
    );
    let capabilities = hello["event"]["capabilities"]
        .as_array()
        .unwrap_or_else(|| panic!("hello without capabilities: {hello}"));
    assert!(
        capabilities.iter().any(|c| c == "start_finished"),
        "hello does not promise the end-of-start event: {hello}"
    );

    let mut calls_before_end = 0;
    let mut answered_at = None;
    loop {
        let message = next(&rx);
        if message["event"]["kind"] == "start_finished" {
            break;
        }
        if is_call(&message) {
            if is_input_rule_call(&message) {
                assert_eq!(
                    message["event"]["params"],
                    json!({ "app": "claude", "shift_enter_newline": true }),
                    "{message}"
                );
                calls_before_end += 1;
                answer(&mut stream, &message, &input_answer);
                answered_at = Some(Instant::now());
            } else {
                answer(&mut stream, &message, &input_answer);
            }
        }
    }
    let end_after_answer = answered_at.map_or(Duration::MAX, |at| at.elapsed());

    let mut calls_after_end = 0;
    let watch_until = Instant::now() + WATCH;
    while let Some(message) = next_before(&rx, watch_until) {
        if is_call(&message) {
            calls_after_end += usize::from(is_input_rule_call(&message));
            answer(&mut stream, &message, &input_answer);
        }
    }

    send(
        &mut stream,
        &json!({ "method": "shutdown", "params": {}, "id": 1 }),
    );
    loop {
        let message = next(&rx);
        if message.get("id").and_then(Value::as_u64) == Some(1) {
            assert!(message.get("error").is_none_or(Value::is_null), "{message}");
            break;
        }
        if is_call(&message) {
            calls_after_end += usize::from(is_input_rule_call(&message));
            answer(&mut stream, &message, &input_answer);
        }
    }
    let deadline = Instant::now() + WAIT;
    while matches!(plugin.0.try_wait(), Ok(None)) {
        assert!(
            Instant::now() < deadline,
            "the plugin did not exit after shutdown"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    Start {
        calls_before_end,
        end_after_answer,
        calls_after_end,
    }
}

#[test]
fn the_input_default_is_sent_once_inside_on_start_and_start_ends_soon_after_the_answer() {
    let start = run_start(Ok(json!({ "changed": true })));
    assert_eq!(
        start.calls_before_end, 1,
        "input default calls before the end"
    );
    assert!(
        start.end_after_answer < PROMPT,
        "end-of-start event {:?} after the answer",
        start.end_after_answer
    );
    assert_eq!(
        start.calls_after_end, 0,
        "input default calls after the end"
    );
}

#[test]
fn a_refused_input_default_still_ends_start_and_is_not_sent_again() {
    let start = run_start(Err((OUTSIDE_START, "not allowed outside on_start")));
    assert_eq!(
        start.calls_before_end, 1,
        "input default calls before the end"
    );
    assert!(
        start.end_after_answer < PROMPT,
        "end-of-start event {:?} after the answer",
        start.end_after_answer
    );
    assert_eq!(
        start.calls_after_end, 0,
        "input default calls after the end"
    );
}
