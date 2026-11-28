//! 턴 후보 재확인 깨우기를 OS 스레드 하나로 예약한다.
//!
//! 예약 요청은 채널로 보내고, 스케줄러 스레드가 가장 이른 시각 하나만 기억한다. 그 시각이
//! 되면 깨우기를 한 번 보내고 기억을 비운다. 더 늦은 예약은 이른 예약에 합쳐진다. 깨우기를
//! 받은 펌프가 남은 후보의 다음 시각을 다시 예약한다. 스케줄러 스레드는 프로세스에 하나이고
//! 예약 수와 관계없이 늘지 않는다. 깨우기는 공유 상태를 지우지 않으므로 옛 깨우기가 새 예약을
//! 취소하지 못한다. 원장 송신 재시도 타이머는 이 스케줄러를 쓰지 않는다.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::store;

/// 깨우기를 보내는 함수. 인자는 깨우기 순번이다(진단용).
pub(crate) type Fire = Box<dyn Fn(u64) + Send + 'static>;

#[derive(Default)]
pub(crate) struct TurnScheduler {
    tx: Mutex<Option<Sender<u64>>>,
    /// 지금까지 띄운 스케줄러 스레드 수와 살아 있는 수.
    started: AtomicUsize,
    alive: Arc<AtomicUsize>,
    poison_reported: AtomicBool,
}

impl TurnScheduler {
    /// `at_ms`(UNIX ms)에 깨우기를 예약한다. 스레드가 없으면 `fire`로 하나 띄운다.
    pub(crate) fn arm(&self, at_ms: u64, fire: impl FnOnce() -> Fire) -> Result<(), String> {
        let mut tx = tasty_utils::poison::recover_mutex(
            self.tx.lock(),
            "codex turn scheduler",
            &self.poison_reported,
        );
        if let Some(sender) = tx.as_ref()
            && sender.send(at_ms).is_ok()
        {
            return Ok(());
        }
        // 처음이거나 스레드가 끝났다.
        let (sender, receiver) = mpsc::channel::<u64>();
        let fire = fire();
        let alive = self.alive.clone();
        // 띄우기 전에 센다. 스레드가 끝날 때 뺀다.
        self.alive.fetch_add(1, Ordering::SeqCst);
        let spawned = std::thread::Builder::new()
            .name("codex-turn-scheduler".into())
            .spawn(move || {
                run(receiver, fire);
                alive.fetch_sub(1, Ordering::SeqCst);
            });
        if let Err(e) = spawned {
            self.alive.fetch_sub(1, Ordering::SeqCst);
            return Err(e.to_string());
        }
        self.started.fetch_add(1, Ordering::SeqCst);
        sender.send(at_ms).map_err(|e| e.to_string())?;
        *tx = Some(sender);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn started(&self) -> usize {
        self.started.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn alive(&self) -> usize {
        self.alive.load(Ordering::SeqCst)
    }
}

/// 가장 이른 예약 하나를 기다렸다가 깨우기를 보낸다. 모든 송신자가 사라지면 끝난다.
fn run(receiver: mpsc::Receiver<u64>, fire: Fire) {
    let mut next: Option<u64> = None;
    let mut seq = 0u64;
    loop {
        let received = match next {
            None => receiver.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(at) => {
                let now = store::now_ms();
                if now >= at {
                    next = None;
                    seq += 1;
                    fire(seq);
                    continue;
                }
                receiver.recv_timeout(Duration::from_millis(at - now))
            }
        };
        match received {
            Ok(at) => next = Some(next.map_or(at, |n| n.min(at))),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorder() -> (Arc<Mutex<Vec<u64>>>, impl FnOnce() -> Fire + Clone) {
        let fired = Arc::new(Mutex::new(Vec::new()));
        let f = fired.clone();
        let make = move || -> Fire {
            Box::new(move |_seq| {
                f.lock().unwrap().push(store::now_ms());
            })
        };
        (fired, make)
    }

    fn wait_until(pred: impl Fn() -> bool) {
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while !pred() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// 긴 예약 뒤 더 이른 예약을 거듭해도 스레드는 하나다. 깨운 뒤 다시 예약해도 같은 스레드를
    /// 쓴다. 먼 미래 예약 묶음은 시험 중 깨우지 않으므로 두 깨우기는 각각 뒤에 보낸 지난 예약의
    /// 처리다. 깨우기 시각과 합치기는 `earlier_arms_coalesce_into_one_wake_at_the_earliest_time`이 본다.
    #[test]
    fn earlier_rearms_keep_one_thread() {
        let s = TurnScheduler::default();
        let (fired, make) = recorder();
        let far = store::now_ms() + 3_600_000;
        s.arm(far + 60_000, make.clone()).unwrap();
        for k in 1..=6u64 {
            s.arm(far + 400 - k * 50, make.clone()).unwrap();
        }
        assert_eq!((s.started(), s.alive()), (1, 1));
        s.arm(0, make.clone()).unwrap();
        wait_until(|| !fired.lock().unwrap().is_empty());
        assert_eq!(fired.lock().unwrap().len(), 1);
        assert_eq!((s.started(), s.alive()), (1, 1));
        s.arm(0, make.clone()).unwrap();
        wait_until(|| fired.lock().unwrap().len() == 2);
        assert_eq!(fired.lock().unwrap().len(), 2);
        assert_eq!((s.started(), s.alive()), (1, 1));
    }

    /// 병합 시험이 공유 시계와 깨우기 콜백에서 받는 사건. 한 채널로 받아 순서를 지킨다.
    #[derive(Debug, PartialEq)]
    enum Event {
        /// 스케줄러 스레드가 읽은 시각.
        Read(u64),
        /// 깨우기 콜백. 값은 지금까지 부른 횟수다.
        Fire(u64),
        /// 스케줄러 스레드가 끝났다(패닉 포함).
        Ended,
    }

    /// 스레드가 끝날 때(패닉 포함) `Ended`를 보낸다.
    struct EndNotice(mpsc::Sender<Event>);

    impl Drop for EndNotice {
        fn drop(&mut self) {
            let _ = self.0.send(Event::Ended);
        }
    }

    /// 시험 전체 마감 안에서 사건을 하나 받는다. 마감이 지나면 그 단계 이름으로 실패한다.
    fn next_event(
        events: &mpsc::Receiver<Event>,
        deadline: std::time::Instant,
        stage: &str,
    ) -> Event {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        events
            .recv_timeout(left)
            .unwrap_or_else(|e| panic!("{stage}: 마감 안에 사건이 없다: {e}"))
    }

    /// `at` 읽기 사건까지 받는다. 그 앞의 다른 시각 읽기는 시계를 옮기기 전의 읽기라 건너뛰고, 그 앞에
    /// 깨우기나 종료가 오면 실패한다.
    fn until_read(
        events: &mpsc::Receiver<Event>,
        deadline: std::time::Instant,
        stage: &str,
        at: u64,
    ) {
        loop {
            match next_event(events, deadline, stage) {
                Event::Read(t) if t == at => return,
                Event::Read(_) => {}
                other => panic!("{stage}: 시각 {at} 읽기 전에 {other:?}"),
            }
        }
    }

    /// 늦은 예약은 이른 깨우기 하나로 합쳐지고, 가장 이른 시각 전에는 깨우지 않는다. 합쳐진 옛
    /// 예약은 그 시각이 지나도 따로 깨우지 않는다. `run`을 공유 시계 위에서 직접 돌리고, 단계는 시계
    /// 값이 아니라 스케줄러가 보낸 읽기·깨우기 사건의 순서로 판정한다(`run`의 대기는 실제 시간이라
    /// 시계를 옮겨도 이미 시작한 대기는 줄지 않는다). 시각은 벽시계와 먼 합성 값에서 시작해 공유
    /// 시계를 보지 않는 스케줄러가 벽시계로 통과하지 못하게 한다. 콜백은 단계의 허용 횟수를 넘으면
    /// 바로 패닉해 스케줄러를 끝내므로 끝없이 깨우는 결함도 마감 안에 실패로 드러난다.
    #[test]
    fn earlier_arms_coalesce_into_one_wake_at_the_earliest_time() {
        const T0: u64 = 1_000_000;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let (events_tx, events) = mpsc::channel::<Event>();
        let reads = events_tx.clone();
        let clock = store::test_clock::Shared::new(T0, move |t| {
            let _ = reads.send(Event::Read(t));
        });
        let allowed = Arc::new(AtomicUsize::new(0));
        let fire: Fire = {
            let allowed = allowed.clone();
            let calls = AtomicUsize::new(0);
            let fires = events_tx.clone();
            Box::new(move |_seq| {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                let _ = fires.send(Event::Fire(n as u64));
                let max = allowed.load(Ordering::SeqCst);
                assert!(n <= max, "깨우기 {n}회는 허용 {max}회를 넘는다");
            })
        };
        // 최솟값(T0+100) 뒤에 더 늦은 값이 와서 최솟값·마지막 값·최댓값이 서로 다르다.
        let (tx, rx) = mpsc::channel::<u64>();
        for d in [60_000, 350, 300, 250, 200, 100, 150] {
            tx.send(T0 + d).unwrap();
        }
        let thread = {
            let clock = clock.clone();
            let end = EndNotice(events_tx);
            std::thread::spawn(move || {
                let _end = end;
                let _clock = clock.attach();
                run(rx, fire);
            })
        };

        // 1. 첫 예약은 recv로 받고 나머지 여섯과 마지막 수신 뒤에 한 번씩 읽으니 T0 일곱 번째 읽기가
        //    일괄 수신 완료다.
        for _ in 0..7 {
            match next_event(&events, deadline, "일괄 수신") {
                Event::Read(T0) => {}
                other => panic!("일괄 수신: T0 읽기 대신 {other:?}"),
            }
        }
        // 2. 가장 이른 시각 1ms 전에는 깨우지 않고 다시 읽는다.
        clock.set(T0 + 99);
        until_read(&events, deadline, "기한 1ms 전", T0 + 99);
        match next_event(&events, deadline, "기한 1ms 전") {
            Event::Read(_) => {}
            other => panic!("기한 1ms 전: 다음 읽기 대신 {other:?}"),
        }
        // 3. 가장 이른 시각에 한 번 깨운다.
        allowed.store(1, Ordering::SeqCst);
        clock.set(T0 + 100);
        until_read(&events, deadline, "가장 이른 시각", T0 + 100);
        assert_eq!(
            next_event(&events, deadline, "가장 이른 시각"),
            Event::Fire(1),
            "가장 이른 시각에 바로 깨운다"
        );
        // 4. 합쳐진 옛 예약의 가장 늦은 시각이 지나도 따로 깨우지 않는다. 새 예약 기한 전이다.
        clock.set(T0 + 60_001);
        tx.send(T0 + 60_002).unwrap();
        until_read(&events, deadline, "옛 예약 뒤", T0 + 60_001);
        match next_event(&events, deadline, "옛 예약 뒤") {
            Event::Read(_) => {}
            other => panic!("옛 예약 뒤: 다음 읽기 대신 {other:?}"),
        }
        // 5. 새 예약 기한에 두 번째로 깨운다.
        allowed.store(2, Ordering::SeqCst);
        clock.set(T0 + 60_002);
        until_read(&events, deadline, "새 예약", T0 + 60_002);
        assert_eq!(
            next_event(&events, deadline, "새 예약"),
            Event::Fire(2),
            "새 예약 기한에 바로 깨운다"
        );
        // 6. 송신자가 사라지면 끝난다. 종료 통지를 받은 뒤에만 join하고, 패닉 종료는 실패다.
        drop(tx);
        loop {
            match next_event(&events, deadline, "종료") {
                Event::Ended => break,
                Event::Read(_) => {}
                other => panic!("종료: 종료 전에 {other:?}"),
            }
        }
        assert!(thread.join().is_ok(), "스케줄러 스레드가 정상으로 끝난다");
    }

    /// 이미 지난 시각의 예약은 바로 깨우고, 더 늦은 예약이 와도 이른 예약을 늦추지 않는다.
    #[test]
    fn a_later_arm_does_not_delay_an_earlier_one() {
        let s = TurnScheduler::default();
        let (fired, make) = recorder();
        let now = store::now_ms();
        s.arm(now + 30, make.clone()).unwrap();
        s.arm(now + 60_000, make.clone()).unwrap();
        wait_until(|| !fired.lock().unwrap().is_empty());
        assert!(fired.lock().unwrap()[0] < now + 30_000);
        s.arm(0, make.clone()).unwrap();
        wait_until(|| fired.lock().unwrap().len() == 2);
        assert_eq!(fired.lock().unwrap().len(), 2);
        assert_eq!(s.started(), 1);
    }

    /// 스케줄러가 사라지면 스레드도 끝난다.
    #[test]
    fn the_thread_ends_with_the_scheduler() {
        let s = TurnScheduler::default();
        let (_fired, make) = recorder();
        s.arm(store::now_ms() + 60_000, make).unwrap();
        let alive = s.alive.clone();
        wait_until(|| alive.load(Ordering::SeqCst) == 1);
        drop(s);
        wait_until(|| alive.load(Ordering::SeqCst) == 0);
        assert_eq!(alive.load(Ordering::SeqCst), 0);
    }
}
