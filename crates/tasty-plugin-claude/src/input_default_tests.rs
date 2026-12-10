use std::cell::RefCell;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::PluginError;

use super::*;

type Answer = Box<dyn Fn(&str) -> Result<Value, PluginError>>;

/// 받은 (메서드, 인자, 상한)을 기록하고 정해 둔 답을 낸다. 상한 없는 `call`로 오면 상한을 `None`으로 남긴다.
struct RecordingHost {
    answer: Answer,
    calls: RefCell<Vec<(String, Value, Option<Duration>)>>,
}

impl RecordingHost {
    fn new(answer: impl Fn(&str) -> Result<Value, PluginError> + 'static) -> Self {
        Self {
            answer: Box::new(answer),
            calls: RefCell::default(),
        }
    }

    fn ok(reply: Value) -> Self {
        Self::new(move |_| Ok(reply.clone()))
    }

    fn calls(&self) -> Vec<(String, Value, Option<Duration>)> {
        self.calls.borrow().clone()
    }
}

impl HostCall for RecordingHost {
    fn call(&self, method: &str, params: Value) -> Result<Value, PluginError> {
        self.calls
            .borrow_mut()
            .push((method.to_string(), params, None));
        (self.answer)(method)
    }

    fn call_within(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, PluginError> {
        self.calls
            .borrow_mut()
            .push((method.to_string(), params, Some(timeout)));
        (self.answer)(method)
    }
}

fn host_error(code: Option<i32>, message: &str) -> impl Fn(&str) -> Result<Value, PluginError> {
    let message = message.to_string();
    move |method| {
        Err(PluginError::HostCall {
            method: method.to_string(),
            message: message.clone(),
            code,
        })
    }
}

#[test]
fn input_default_is_requested_once_with_its_own_timeout() {
    let host = RecordingHost::ok(json!({ "changed": true }));
    register_input_default(&host);
    assert_eq!(
        host.calls(),
        vec![(
            "settings.initialize_input_rule".to_string(),
            json!({ "app": "claude", "shift_enter_newline": true }),
            Some(INPUT_DEFAULT_TIMEOUT),
        )]
    );
    assert_eq!(INPUT_DEFAULT_TIMEOUT, Duration::from_secs(5));
}

#[test]
fn successful_replies_are_classified_by_changed() {
    let cases = [
        (json!({ "changed": true }), InputDefaultOutcome::Initialized),
        (
            json!({ "changed": false }),
            InputDefaultOutcome::AlreadyInitialized,
        ),
        (json!({}), InputDefaultOutcome::UnrecognizedReply),
        (
            json!({ "changed": "yes" }),
            InputDefaultOutcome::UnrecognizedReply,
        ),
    ];
    for (reply, expected) in cases {
        let host = RecordingHost::ok(reply.clone());
        assert_eq!(register_input_default(&host), expected, "reply {reply}");
        assert_eq!(host.calls().len(), 1);
    }
}

#[test]
fn host_errors_keep_their_code_and_message() {
    let saved_failure = "settings applied for this run but not saved: disk full";
    let cases = [
        (Some(-32024), "not allowed outside on_start"),
        (Some(-32603), saved_failure),
        (Some(-32601), "method not found"),
        (None, "no code"),
    ];
    for (code, message) in cases {
        let host = RecordingHost::new(host_error(code, message));
        assert_eq!(
            register_input_default(&host),
            InputDefaultOutcome::HostError {
                code,
                message: message.to_string(),
            }
        );
        assert_eq!(host.calls().len(), 1, "no retry for {code:?}");
    }
}

#[test]
fn a_late_or_lost_host_is_logged_without_panicking() {
    let timeout = RecordingHost::new(|method| {
        Err(PluginError::HostCallTimeout {
            method: method.to_string(),
            timeout: INPUT_DEFAULT_TIMEOUT,
        })
    });
    assert_eq!(
        register_input_default(&timeout),
        InputDefaultOutcome::Unconfirmed
    );
    assert_eq!(timeout.calls().len(), 1);

    let closed = RecordingHost::new(|_| Err(PluginError::HostClosed));
    assert_eq!(
        register_input_default(&closed),
        InputDefaultOutcome::HostClosed
    );
    assert_eq!(closed.calls().len(), 1);
}

#[test]
fn send_failures_are_logged_without_panicking() {
    let io = RecordingHost::new(|_| {
        Err(PluginError::Io(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "broken pipe",
        )))
    });
    assert_eq!(register_input_default(&io), InputDefaultOutcome::SendFailed);

    let poisoned = RecordingHost::new(|_| Err(PluginError::LockPoisoned("host writer")));
    assert_eq!(
        register_input_default(&poisoned),
        InputDefaultOutcome::SendFailed
    );
    assert_eq!(poisoned.calls().len(), 1);
}

/// [`StuckHost`] 가 받은 상한 기록. 보조 스레드와 시험이 함께 본다.
type Limits = Arc<Mutex<Vec<Option<Duration>>>>;

/// 받은 상한을 기록하고, 풀어 줄 때까지(최대 `hold`) 답을 미룬다. 보조 스레드로 건너가므로 공유 상태를 쓴다.
struct StuckHost {
    hold: Duration,
    release: Mutex<mpsc::Receiver<()>>,
    limits: Limits,
}

impl StuckHost {
    fn new(hold: Duration) -> (Self, mpsc::Sender<()>, Limits) {
        let (release_tx, release_rx) = mpsc::channel();
        let limits = Limits::default();
        let host = Self {
            hold,
            release: Mutex::new(release_rx),
            limits: limits.clone(),
        };
        (host, release_tx, limits)
    }

    fn answer(&self, limit: Option<Duration>) -> Result<Value, PluginError> {
        self.limits.lock().unwrap().push(limit);
        let _ = self.release.lock().unwrap().recv_timeout(self.hold);
        Ok(json!({ "changed": true }))
    }
}

impl HostCall for StuckHost {
    fn call(&self, _method: &str, _params: Value) -> Result<Value, PluginError> {
        self.answer(None)
    }

    fn call_within(
        &self,
        _method: &str,
        _params: Value,
        timeout: Duration,
    ) -> Result<Value, PluginError> {
        self.answer(Some(timeout))
    }
}

#[test]
fn on_start_gets_the_outcome_when_the_host_answers_in_time() {
    let (host, release, limits) = StuckHost::new(Duration::ZERO);
    drop(release);
    assert_eq!(
        register_input_default_within_limit(host),
        Some(InputDefaultOutcome::Initialized)
    );
    assert_eq!(*limits.lock().unwrap(), vec![Some(INPUT_DEFAULT_TIMEOUT)]);
}

#[test]
fn on_start_stops_waiting_at_the_limit_when_the_host_is_stuck() {
    let (host, release, limits) = StuckHost::new(Duration::from_secs(3));
    let started = Instant::now();
    let outcome = wait_for_input_default(host, Duration::from_millis(100));
    let waited = started.elapsed();
    let _ = release.send(());
    assert_eq!(outcome, None);
    assert!(
        waited < Duration::from_secs(2),
        "on_start waited {waited:?} for a stuck host"
    );
    // 요청은 보조 스레드에서 한 번 나갔다.
    let deadline = Instant::now() + Duration::from_secs(2);
    while limits.lock().unwrap().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(*limits.lock().unwrap(), vec![Some(INPUT_DEFAULT_TIMEOUT)]);
}
