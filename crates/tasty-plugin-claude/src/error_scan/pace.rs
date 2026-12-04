//! 감시 회차의 간격.
//!
//! 호스트는 플러그인의 호출을 메서드별로 세어 1분 안에 많이 부르면 이상으로 기록한다. 감시 회차는 대상마다 같은
//! 메서드를 부르므로 대상이 많으면 회차 하나의 호출이 늘어난다. 그래서 회차마다 실제로 부른 수를 메서드별로 세고
//! ([`CountingHost`]), 메서드마다 가상 시계를 그 수만큼 민다([`Pace::record`]). 다음 회차는 모든 시계가 따라잡을
//! 때까지 기다린다([`Pace::gap`]). 쉬는 시간은 [`ROUND_GAP_MIN`] 이상이고, 늘려도 [`ROUND_GAP_EXTRA_MAX`] 까지다.
//! 그 상한 때문에 다 기다리지 못한 몫은 시계에 남아 다음 회차들을 늦춘다.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::Value;
use tasty_plugin_agent_common::host_call::HostCall;

/// 회차 사이에 쉬는 가장 짧은 시간. 한 회차의 IPC 처리 시간은 별도로 걸린다.
pub(crate) const ROUND_GAP_MIN: Duration = Duration::from_millis(800);

/// 감시 루프가 한 메서드를 1분에 부르는 수의 목표. 회차 간격은 이 수에 맞춰 늘어난다.
pub(crate) const CALLS_PER_METHOD_PER_MINUTE: u32 = 600;

/// 쉬는 시간을 [`ROUND_GAP_MIN`] 보다 늘리는 상한.
pub(crate) const ROUND_GAP_EXTRA_MAX: Duration = Duration::from_secs(5);

/// 호출 하나가 메서드 시계를 미는 시간.
const CALL_SHARE: Duration = Duration::from_millis(60_000 / CALLS_PER_METHOD_PER_MINUTE as u64);

/// 메서드별 가상 시계. 시계가 지금보다 앞이면 그 메서드는 예산을 앞당겨 썼다.
#[derive(Debug, Default)]
pub(crate) struct Pace {
    clocks: HashMap<String, Instant>,
}

impl Pace {
    /// `start` 에 시작한 회차가 메서드별로 부른 수를 시계에 더한다.
    pub(crate) fn record(&mut self, start: Instant, counts: &HashMap<String, usize>) {
        for (method, &calls) in counts {
            if calls == 0 {
                continue;
            }
            let share = CALL_SHARE.saturating_mul(u32::try_from(calls).unwrap_or(u32::MAX));
            let clock = self.clocks.entry(method.clone()).or_insert(start);
            let from = (*clock).max(start);
            // 시계 표현 범위를 넘는 몫은 그 범위 끝에서 멈춘다. 쉬는 시간은 어차피 상한까지다.
            *clock = from.checked_add(share).unwrap_or(from);
        }
    }

    /// `round_end` 에 끝난 회차 뒤에 쉴 시간. 지난 시계는 지운다.
    pub(crate) fn gap(&mut self, round_end: Instant) -> Duration {
        self.clocks.retain(|_, clock| *clock > round_end);
        let ahead = self
            .clocks
            .values()
            .map(|clock| clock.saturating_duration_since(round_end))
            .max()
            .unwrap_or_default();
        ahead.clamp(ROUND_GAP_MIN, ROUND_GAP_MIN + ROUND_GAP_EXTRA_MAX)
    }

    /// 메서드 시계. 시험이 남은 몫을 확인한다.
    #[cfg(test)]
    pub(crate) fn clock(&self, method: &str) -> Option<Instant> {
        self.clocks.get(method).copied()
    }

    /// 모든 메서드 시계. 시험이 회차를 시작할 때 남은 몫을 기록한다.
    #[cfg(test)]
    pub(crate) fn clocks(&self) -> HashMap<String, Instant> {
        self.clocks.clone()
    }
}

/// 안쪽 호스트로 넘기면서 메서드별 호출 수를 센다. 감시 스레드 하나에서만 쓴다.
pub(crate) struct CountingHost<'a, H: HostCall> {
    inner: &'a H,
    counts: RefCell<HashMap<String, usize>>,
}

impl<'a, H: HostCall> CountingHost<'a, H> {
    pub(crate) fn new(inner: &'a H) -> Self {
        Self {
            inner,
            counts: RefCell::new(HashMap::new()),
        }
    }

    /// 지금까지 센 수를 꺼내고 0 부터 다시 센다.
    pub(crate) fn take_counts(&self) -> HashMap<String, usize> {
        std::mem::take(&mut *self.counts.borrow_mut())
    }

    fn count(&self, method: &str) {
        *self
            .counts
            .borrow_mut()
            .entry(method.to_string())
            .or_default() += 1;
    }
}

impl<H: HostCall> HostCall for CountingHost<'_, H> {
    fn call(&self, method: &str, params: Value) -> Result<Value, tasty_plugin_sdk::PluginError> {
        self.count(method);
        self.inner.call(method, params)
    }

    fn call_within(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, tasty_plugin_sdk::PluginError> {
        self.count(method);
        self.inner.call_within(method, params, timeout)
    }
}

#[cfg(test)]
#[path = "pace_tests.rs"]
mod tests;
