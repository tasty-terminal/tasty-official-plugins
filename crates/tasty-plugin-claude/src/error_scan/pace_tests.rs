//! 감시 회차 간격 시험. 가상 시계로 시작 복원과 감시 회차([`scan_round`])를 돌리고, 메서드별 호출 시각을 호스트처럼
//! 경계를 포함한 60초 창으로 센다. 실제로 쉬는 대신 가상 시계를 [`Pace::gap`] 만큼 민다.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tasty_plugin_agent_common::host_call::HostCall;

use super::*;
use crate::error_scan::idle::{At, Origin, Owner};
use crate::error_scan::{ErrorScanner, lock_scanner, scan_round};

const TEMPLATE: &str = "surface {0}: idle {1}s ({2})";
/// 호스트의 호출 몰림 창. 경계의 호출도 창에 든다.
const WINDOW: Duration = Duration::from_secs(60);
/// 호스트가 (플러그인, 메서드)마다 이상으로 기록하는 창당 호출 수.
const HOST_LIMIT: usize = 1000;
/// 몰림 회차가 든 창의 목표.
const SPIKE_LIMIT: usize = 800;
/// 시험마다 돌리는 가상 시간. 시작 직후 창과 그 뒤 정상 상태 창을 함께 본다.
const RUN: Duration = Duration::from_secs(150);
/// 첫 자식 surface id. 부모는 1·2 다.
const FIRST_CHILD: u32 = 101;

/// 가상 시계를 가진 호스트. 호출마다 그 시각을 남기고 정한 지연만큼 시계를 민다. 자식은 모두 살아 있고 `active` 다.
struct SimHost {
    clock: Cell<Instant>,
    /// 호출 하나가 걸리는 시간.
    delay: Duration,
    children: u32,
    /// 등록 경로 meta 가 없는 옛 자식(세션 meta 와 부모 관계로 되살린다).
    legacy: bool,
    /// 끄면 시험 준비 호출을 세지 않는다.
    recording: Cell<bool>,
    calls: RefCell<Vec<(String, Instant)>>,
}

impl SimHost {
    fn new(children: u32, delay: Duration) -> Self {
        Self {
            clock: Cell::new(Instant::now()),
            delay,
            children,
            legacy: false,
            recording: Cell::new(true),
            calls: RefCell::new(Vec::new()),
        }
    }

    fn now(&self) -> Instant {
        self.clock.get()
    }

    fn advance(&self, by: Duration) {
        self.clock.set(self.clock.get() + by);
    }

    fn child_ids(&self) -> impl Iterator<Item = u32> {
        FIRST_CHILD..FIRST_CHILD + self.children
    }

    /// 메서드별 호출 시각.
    fn times(&self) -> HashMap<String, Vec<Instant>> {
        let mut out: HashMap<String, Vec<Instant>> = HashMap::new();
        for (method, at) in self.calls.borrow().iter() {
            out.entry(method.clone()).or_default().push(*at);
        }
        out
    }
}

impl HostCall for SimHost {
    fn call(&self, method: &str, params: Value) -> Result<Value, tasty_plugin_sdk::PluginError> {
        if self.recording.get() {
            self.calls
                .borrow_mut()
                .push((method.to_string(), self.clock.get()));
            self.advance(self.delay);
        }
        let key = params
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or_default();
        Ok(match method {
            "surface.list" => {
                Value::Array(self.child_ids().map(|id| json!({ "id": id })).collect())
            }
            "surface.meta.get" if key == crate::retrack::SCAN_TARGET_META_KEY && !self.legacy => {
                json!({ "value": "child" })
            }
            "surface.meta.get" if key == "claude-session-id" => json!({ "value": "session" }),
            "surface.meta.get" => json!({ "value": null }),
            "terminal.parent" => json!({ "status": "attached" }),
            "surface.locate" => json!({ "exists": true }),
            "terminal.state" => json!({ "state": "active", "evidence": "test" }),
            "surface.read_since_scan_mark" => json!({ "text": "" }),
            "settings.get_plugin_setting" => json!({ "value": null }),
            _ => json!({}),
        })
    }
}

/// 회차 하나의 기록. 0번은 시작 복원이다.
struct Round {
    start: Instant,
    counts: HashMap<String, usize>,
    /// 회차를 시작할 때의 메서드 시계.
    clocks: HashMap<String, Instant>,
}

/// 몰림 회차에 더 부를 호출. 회차 번호와 첫 회차부터 지난 시간을 받아 (메서드, 수)를 돌려준다.
type Extra = dyn Fn(usize, Duration) -> Vec<(&'static str, usize)>;

/// 부모 `parents` 명이 자식마다 idle 체크를 건 상태로 시작 복원과 감시 회차를 `RUN` 동안 돈다. 회차 기록과 회차 뒤에
/// 쉰 시간을 돌려준다.
fn simulate(host: &SimHost, parents: u32, extra: &Extra) -> (Vec<Round>, Vec<Duration>) {
    let scanner = Mutex::new(ErrorScanner::new());
    let counting = CountingHost::new(host);
    let mut pace = Pace::default();
    let mut rounds = Vec::new();
    let mut gaps = Vec::new();
    let t0 = host.now();

    let start = host.now();
    let clocks = pace.clocks();
    crate::retrack::retrack(&counting, &scanner);
    crate::idle_check::restore_all(&scanner, &counting);
    spend(&counting, extra(0, Duration::ZERO));
    let counts = counting.take_counts();
    pace.record(start, &counts);
    rounds.push(Round {
        start,
        counts,
        clocks,
    });
    gaps.push(pace.gap(host.now()));

    // 체크 등록은 세지 않는다. 등록은 감시 루프 밖(훅·IPC 처리)에서 일어난다.
    host.recording.set(false);
    for child in host.child_ids() {
        for parent in 1..=parents {
            let owner = Owner::at(At {
                instant: host.now(),
                ms: 0,
            });
            let _ =
                lock_scanner(&scanner).idle_register(host, child, parent, Origin::Manual, owner);
        }
    }
    host.recording.set(true);

    while host.now() < t0 + RUN {
        host.advance(*gaps.last().expect("a gap after every round"));
        let start = host.now();
        let clocks = pace.clocks();
        scan_round(&scanner, &counting, TEMPLATE, start);
        spend(&counting, extra(rounds.len(), start - t0));
        let counts = counting.take_counts();
        pace.record(start, &counts);
        rounds.push(Round {
            start,
            counts,
            clocks,
        });
        gaps.push(pace.gap(host.now()));
    }
    (rounds, gaps)
}

fn spend(host: &CountingHost<'_, SimHost>, calls: Vec<(&'static str, usize)>) {
    for (method, n) in calls {
        for _ in 0..n {
            let _ = host.call(method, json!({}));
        }
    }
}

fn no_extra(_: usize, _: Duration) -> Vec<(&'static str, usize)> {
    Vec::new()
}

/// 경계를 포함한 60초 창에 든 `times` 의 최대 수.
fn window_max(times: &[Instant]) -> usize {
    (0..times.len())
        .map(|i| {
            times[i..]
                .iter()
                .take_while(|t| **t <= times[i] + WINDOW)
                .count()
        })
        .max()
        .unwrap_or(0)
}

/// 메서드별 창 최대.
fn window_maxima(host: &SimHost) -> HashMap<String, usize> {
    host.times()
        .into_iter()
        .map(|(method, times)| (method, window_max(&times)))
        .collect()
}

/// 모든 창이 간격 규칙의 상한 `600 + 10·d_m + c_m + c_{j−1}` 이하인지 본다. j..m 은 창 안에서 시작한 회차, `d_m` 은
/// 회차 m 을 시작할 때 남은 몫(0.1초 단위로 올림)이다.
fn assert_rule_bound(host: &SimHost, rounds: &[Round]) {
    for (method, times) in host.times() {
        for (i, &from) in times.iter().enumerate() {
            let to = from + WINDOW;
            let inside = times[i..].iter().take_while(|t| **t <= to).count();
            let started: Vec<usize> = (0..rounds.len())
                .filter(|&k| rounds[k].start >= from && rounds[k].start <= to)
                .collect();
            let calls = |k: usize| rounds[k].counts.get(&method).copied().unwrap_or(0);
            let (j, m) = match (started.first(), started.last()) {
                (Some(&j), Some(&m)) => (j, m),
                // 창 안에서 시작한 회차가 없으면 창의 호출은 모두 앞 회차 하나의 것이다.
                _ => continue,
            };
            let debt = rounds[m]
                .clocks
                .get(&method)
                .map(|clock| clock.saturating_duration_since(rounds[m].start))
                .unwrap_or_default();
            let debt_calls = usize::try_from(
                debt.as_millis()
                    .div_ceil(u128::from(60_000 / CALLS_PER_METHOD_PER_MINUTE)),
            )
            .expect("a small debt");
            let before = if j > 0 { calls(j - 1) } else { 0 };
            let bound = CALLS_PER_METHOD_PER_MINUTE as usize + debt_calls + calls(m) + before;
            assert!(
                inside <= bound,
                "{method}: {inside} calls in the window from {:?} exceed the rule bound {bound}",
                from - rounds[0].start
            );
        }
    }
}

/// 메서드별 창 최대가 `limit` 이하인지 본다. 실패하면 모든 메서드의 값을 보인다.
fn assert_all_at_most(label: &str, maxima: &HashMap<String, usize>, limit: usize) {
    let mut sorted: Vec<_> = maxima.iter().collect();
    sorted.sort();
    eprintln!("{label}: per-method window maxima {sorted:?}");
    assert!(
        maxima.values().all(|&n| n <= limit),
        "{label}: a method went over {limit} calls in 60s: {sorted:?}"
    );
}

/// 대상이 하나면 회차 간격은 지금처럼 0.8초다.
#[test]
fn one_child_keeps_the_round_gap() {
    let host = SimHost::new(1, Duration::ZERO);
    let (_, gaps) = simulate(&host, 1, &no_extra);
    assert!(gaps.iter().all(|&g| g == ROUND_GAP_MIN), "{gaps:?}");
    let maxima = window_maxima(&host);
    assert_eq!(maxima["surface.read_since_scan_mark"], 76);
    assert_eq!(maxima["terminal.state"], 76);
}

/// 대상 1·14·30개에서 메서드마다 60초 창의 호출이 목표 이하이고 간격 규칙의 상한 이하다. 호출 지연이 있어도 같다.
#[test]
fn children_stay_under_the_call_budget_per_minute() {
    for (children, target) in [(1, 76), (14, 602), (30, 630)] {
        for delay in [Duration::ZERO, Duration::from_millis(3)] {
            let host = SimHost::new(children, delay);
            let (rounds, _) = simulate(&host, 1, &no_extra);
            let maxima = window_maxima(&host);
            assert_all_at_most(
                &format!("{children} child(ren), delay {delay:?}"),
                &maxima,
                target,
            );
            assert!(maxima.values().all(|&n| n < HOST_LIMIT));
            assert_rule_bound(&host, &rounds);
        }
    }
}

/// 자식마다 부모가 두 명이어도 상태 조회가 목표 이하다.
#[test]
fn two_parents_per_child_stay_under_the_budget() {
    let host = SimHost::new(30, Duration::ZERO);
    let (rounds, _) = simulate(&host, 2, &no_extra);
    let maxima = window_maxima(&host);
    assert_all_at_most("30 children, 2 parents", &maxima, 630);
    assert_rule_bound(&host, &rounds);
}

/// 쉬는 시간은 어떤 입력에서도 0.8초 이상, 0.8초 + 5초 이하다. 지난 시계와 빈 회차에서도 패닉하지 않는다.
#[test]
fn the_round_gap_adds_at_most_five_seconds() {
    let t0 = Instant::now();
    let max = ROUND_GAP_MIN + ROUND_GAP_EXTRA_MAX;

    let mut pace = Pace::default();
    assert_eq!(pace.gap(t0), ROUND_GAP_MIN, "no round yet");
    pace.record(t0, &HashMap::new());
    assert_eq!(pace.gap(t0), ROUND_GAP_MIN, "an empty round");

    for calls in [1, 8, 9, 30, 58, 59, 1_000, usize::MAX] {
        let mut pace = Pace::default();
        pace.record(t0, &HashMap::from([("m".to_string(), calls)]));
        let gap = pace.gap(t0);
        assert!(
            (ROUND_GAP_MIN..=max).contains(&gap),
            "{calls} calls: {gap:?}"
        );
    }

    // 회차가 몫보다 오래 걸렸으면 시계는 이미 지났다.
    let mut pace = Pace::default();
    pace.record(t0, &HashMap::from([("m".to_string(), 10)]));
    assert_eq!(pace.gap(t0 + Duration::from_secs(10)), ROUND_GAP_MIN);
    assert_eq!(pace.clock("m"), None, "a past clock is dropped");

    // 30번이면 3초를 채우도록 쉰다.
    let mut pace = Pace::default();
    pace.record(t0, &HashMap::from([("m".to_string(), 30)]));
    assert_eq!(
        pace.gap(t0 + Duration::from_millis(500)),
        Duration::from_millis(2_500)
    );
}

/// 대상 30개에서 몰림 회차가 든 창도 간격 규칙의 상한 이하이고 800 이하다. 시작 복원은 실제 경로로 돌린다(옛 자식,
/// 첫 회차의 선언 meta 읽기 포함). 나머지 몰림은 그 회차에 같은 메서드 호출을 더한다. 간격 규칙은 메서드별 수만 보므로
/// 어느 경로가 불렀는지와 무관하다.
#[test]
fn spike_rounds_stay_under_the_budget() {
    // (a) 옛 자식 30개의 시작 복원과 빈 선언 캐시의 첫 회차.
    let mut host = SimHost::new(30, Duration::ZERO);
    host.legacy = true;
    let (rounds, _) = simulate(&host, 1, &no_extra);
    assert_eq!(rounds[0].counts["surface.meta.get"], 150);
    assert_eq!(rounds[1].counts["surface.meta.get"], 60);
    assert_all_at_most(
        "restore of 30 legacy children",
        &window_maxima(&host),
        SPIKE_LIMIT,
    );
    assert_rule_bound(&host, &rounds);

    let scenarios: [(&str, &Extra); 3] = [
        // (b) 되살린 대기의 정지 판정이 첫 회차에 겹친다: 대상마다 대기 meta 읽기와 상태 조회가 하나씩 더 나간다.
        ("stall checks on the first round", &|round, _| {
            if round == 1 {
                vec![("surface.meta.get", 30), ("terminal.state", 30)]
            } else {
                Vec::new()
            }
        }),
        // (c) 한 회차에 대상마다 오류·정지·선언 만료 훅이 모두 난다.
        ("every hook on one round", &|round, _| {
            if round == 3 {
                vec![("surface.fire_hook", 90)]
            } else {
                Vec::new()
            }
        }),
        // (d) 부모 둘의 로그 쓰기가 30초마다 실패한다: 체크마다 meta 쓰기 2번에 다시 쓰기가 더해진다.
        ("failed deliveries every 30 seconds", &{
            let last = Cell::new(None::<u64>);
            move |_: usize, elapsed: Duration| -> Vec<(&'static str, usize)> {
                let slot = elapsed.as_secs() / 30;
                if last.get() == Some(slot) {
                    return Vec::new();
                }
                last.set(Some(slot));
                vec![("surface.meta.set", 150)]
            }
        }),
    ];
    for (label, extra) in scenarios {
        let host = SimHost::new(30, Duration::ZERO);
        let (rounds, _) = simulate(&host, 1, extra);
        assert_all_at_most(label, &window_maxima(&host), SPIKE_LIMIT);
        assert_rule_bound(&host, &rounds);
    }
}

/// 한 회차에 많이 부른 몫은 늘림 상한 안에서 다음 회차들을 늦추고, 다 갚으면 간격이 0.8초로 돌아온다.
#[test]
fn a_debt_is_paid_over_the_next_rounds() {
    let host = SimHost::new(1, Duration::ZERO);
    // 3번 회차에서 200번(20초 몫)을 부른다.
    let (_, gaps) = simulate(&host, 1, &|round, _| {
        if round == 3 {
            vec![("surface.fire_hook", 200)]
        } else {
            Vec::new()
        }
    });
    let max = ROUND_GAP_MIN + ROUND_GAP_EXTRA_MAX;
    assert_eq!(&gaps[..3], &[ROUND_GAP_MIN; 3]);
    assert_eq!(
        &gaps[3..8],
        &[max, max, max, Duration::from_millis(2_600), ROUND_GAP_MIN]
    );
    assert!(gaps[8..].iter().all(|&g| g == ROUND_GAP_MIN), "{gaps:?}");
}
