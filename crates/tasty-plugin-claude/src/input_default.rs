//! `claude` 앱의 Shift+Enter 입력 기본값을 호스트에 요청한다.
//! `on_start` 첫머리에서 응답을 짧은 상한으로 기다려 부르고, 결과는 종류별로 로그에만 남긴다.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::PluginError;

const METHOD: &str = "settings.initialize_input_rule";

/// 입력 기본값 요청의 응답 상한이자 `on_start` 가 이 요청을 기다리는 채널 대기 예산.
///
/// 호스트 호출의 응답 상한은 송신을 마친 뒤부터 세고, 송신 전 잠금·쓰기와 시간 초과 뒤 정리는 들지 않는다.
/// 그래서 [`register_input_default_within_limit`] 은 요청을 보조 스레드에서 보내고, `on_start` 쪽 채널 대기를
/// 같은 예산의 남은 몫으로 따로 묶는다. 보조 스레드 생성과 경고 한 줄은 이 예산 밖이다.
/// 호스트 ping 주기(15초)와 헬스체크 상한(60초)보다 짧게 두어, 기다리는 동안 쌓인 호스트 요청이 재시작 경계에
/// 닿지 않게 한다. 시간 초과는 요청이 적용되지 않았다는 뜻이 아니다(호스트가 요청을 받아 처리했을 수 있다).
pub(crate) const INPUT_DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// 입력 기본값 요청의 결과 종류.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InputDefaultOutcome {
    /// `changed: true`. 호스트가 이 플러그인·앱의 초기화 기록이 없다고 보고 요청을 받았다. 초기화 끝 이벤트를 받는
    /// 호스트는 적용하기 전에 접수만 회신하고 적용·저장 결과를 보내지 않는다. 그 전 호스트는 적용·저장한 뒤 회신한다.
    /// 규칙은 `claude` 규칙이 없을 때만 들어가고 사용자가 둔 규칙은 그대로다.
    Initialized,
    /// `changed: false`. 같은 플러그인·앱의 초기화 기록이 호스트 설정에 이미 있어(접수 시점 또는 처리 시점) 아무것도
    /// 바꾸지 않는다.
    AlreadyInitialized,
    /// 성공 응답이지만 `changed`가 bool 이 아니다.
    UnrecognizedReply,
    /// 호스트가 오류를 돌려줬다. 초기화 단계 밖 호출 거절(`-32024`), 적용 거절, 그 전 호스트의 적용 뒤 저장 실패가
    /// 모두 오류로 올 수 있고 같은 코드를 쓸 수도 있으므로 종류를 단정하지 않고 코드와 원문 메시지를 그대로 둔다.
    HostError { code: Option<i32>, message: String },
    /// 상한 안에 응답이 없었다. 적용 여부를 확인하지 못했다.
    Unconfirmed,
    /// 응답을 받기 전에 호스트 연결이 닫혔다. 호출 줄이 나가지 않았을 수 있다.
    HostClosed,
    /// 요청을 보내지 못했다(직렬화·잠금·쓰기 실패). 호출 줄이 나가지 않았을 수 있다.
    SendFailed,
}

/// 입력 기본값을 [`INPUT_DEFAULT_TIMEOUT`] 상한으로 한 번 요청하고 결과 종류를 돌려준다.
/// 재시도하지 않는다. 어떤 실패든 로그 한 줄만 남기고 정상 반환한다.
pub(crate) fn register_input_default<H: HostCall>(host: &H) -> InputDefaultOutcome {
    let started = Instant::now();
    let result = host.call_within(
        METHOD,
        json!({ "app": "claude", "shift_enter_newline": true }),
        INPUT_DEFAULT_TIMEOUT,
    );
    let elapsed = started.elapsed();
    let outcome = classify(&result);
    log_outcome(&outcome, &result, elapsed);
    outcome
}

/// [`register_input_default`] 를 보조 스레드에서 부르고, 끝날 때까지 [`INPUT_DEFAULT_TIMEOUT`] 예산의 남은 몫만큼
/// 채널에서 기다린다.
///
/// 예산 안에 응답(성공 또는 호스트 오류)을 받았으면 요청 줄은 `on_start` 가 돌아오기 전에 나갔다. 송신 전에 끝나는
/// 실패(연결 닫힘·잠금·직렬화)는 줄 없이 돌아온다. 송신이나 응답이 예산을 넘기면 결과를 기다리지 않고 `None` 을
/// 돌려주고, 보조 스레드는 취소하지 않으므로 요청 줄이 `on_start` 반환 뒤에 나갈 수 있다. 초기화 끝 이벤트를 받는
/// 호스트는 그렇게 늦은 요청을 `-32024`로 거절한다. 그 요청의 결과는 보조 스레드가 끝날 때 로그에 남긴다.
pub(crate) fn register_input_default_within_limit<H>(host: H) -> Option<InputDefaultOutcome>
where
    H: HostCall + Send + 'static,
{
    wait_for_input_default(host, INPUT_DEFAULT_TIMEOUT)
}

fn wait_for_input_default<H>(host: H, limit: Duration) -> Option<InputDefaultOutcome>
where
    H: HostCall + Send + 'static,
{
    let started = Instant::now();
    let (done_tx, done_rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("claude-input-rule".into())
        .spawn(move || {
            // on_start 가 먼저 돌아갔으면 받는 쪽이 없다. 결과 로그는 이미 남겼다.
            let _ = done_tx.send(register_input_default(&host));
        });
    if let Err(error) = spawned {
        tracing::warn!("could not start the Claude input default request: {error}");
        return None;
    }
    // 스레드 생성에 쓴 시간을 뺀 남은 예산만큼만 기다린다. 생성이 예산을 넘겼으면 기다리지 않는다.
    match done_rx.recv_timeout(limit.saturating_sub(started.elapsed())) {
        Ok(outcome) => Some(outcome),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let elapsed = started.elapsed();
            tracing::warn!(
                "Claude input default did not finish within {limit:?}; start continues without it \
                 and its result is logged when the request ends (elapsed {elapsed:?})"
            );
            None
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            tracing::warn!("Claude input default request ended without a result");
            None
        }
    }
}

fn classify(result: &Result<Value, PluginError>) -> InputDefaultOutcome {
    match result {
        Ok(reply) => match reply.get("changed").and_then(Value::as_bool) {
            Some(true) => InputDefaultOutcome::Initialized,
            Some(false) => InputDefaultOutcome::AlreadyInitialized,
            None => InputDefaultOutcome::UnrecognizedReply,
        },
        Err(PluginError::HostCall { code, message, .. }) => InputDefaultOutcome::HostError {
            code: *code,
            message: message.clone(),
        },
        Err(PluginError::HostCallTimeout { .. }) => InputDefaultOutcome::Unconfirmed,
        Err(PluginError::HostClosed) => InputDefaultOutcome::HostClosed,
        Err(_) => InputDefaultOutcome::SendFailed,
    }
}

fn log_outcome(
    outcome: &InputDefaultOutcome,
    result: &Result<Value, PluginError>,
    elapsed: Duration,
) {
    match outcome {
        InputDefaultOutcome::Initialized => tracing::info!(
            "host accepted the Claude input default (changed: true); the Shift+Enter newline rule is \
             added only when no claude rule exists (elapsed {elapsed:?})"
        ),
        InputDefaultOutcome::AlreadyInitialized => tracing::info!(
            "host found the Claude input default already initialized; nothing changes (elapsed {elapsed:?})"
        ),
        InputDefaultOutcome::UnrecognizedReply => {
            let reply = result.as_ref().map(Value::to_string).unwrap_or_default();
            tracing::warn!(
                "unrecognized reply to Claude input default: {reply} (elapsed {elapsed:?})"
            )
        }
        InputDefaultOutcome::HostError { code, message } => {
            let code = code.map_or_else(|| "none".to_string(), |c| c.to_string());
            tracing::warn!(
                "host returned an error for Claude input default (code {code}): {message} \
                 (elapsed {elapsed:?})"
            )
        }
        InputDefaultOutcome::Unconfirmed => tracing::warn!(
            "no reply to Claude input default within {INPUT_DEFAULT_TIMEOUT:?}; could not confirm \
             whether it was applied (elapsed {elapsed:?})"
        ),
        InputDefaultOutcome::HostClosed => tracing::warn!(
            "host closed before confirming Claude input default (elapsed {elapsed:?})"
        ),
        InputDefaultOutcome::SendFailed => {
            let error = result
                .as_ref()
                .err()
                .map(ToString::to_string)
                .unwrap_or_default();
            tracing::warn!("could not send Claude input default: {error} (elapsed {elapsed:?})")
        }
    }
}

#[cfg(test)]
#[path = "input_default_tests.rs"]
mod tests;
