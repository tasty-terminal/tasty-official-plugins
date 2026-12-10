//! 시험용 장애 주입점. 일반 빌드에서는 아무것도 하지 않는다.
//!
//! 주입은 저장소 값마다 따로 둔다(같은 프로세스에서 시험이 병렬로 돈다).

/// 주입할 수 있는 자리.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Point {
    /// 메타데이터 임시 파일을 쓴 뒤·rename 전.
    MetaBeforeRename,
    /// 메타데이터 rename 뒤 디렉터리 동기화.
    MetaSync,
    /// 삭제의 결과 불명 뒤 동기화 재시도.
    MetaSyncRetry,
    /// 결과 불명 뒤 메타데이터 재독.
    MetaReread,
    /// `discard` 성공 뒤 홈 삭제.
    RemoveHome,
    /// 실패 회수가 홈 잠금을 잡은 뒤·`discard` 전(대기 자리).
    InReclaim,
}

#[cfg(test)]
pub(crate) use imp::Action;
pub(crate) use imp::Faults;

#[cfg(not(test))]
mod imp {
    use super::Point;

    pub(crate) struct Faults;

    impl Faults {
        pub(crate) fn new() -> Faults {
            Faults
        }

        #[inline]
        pub(crate) fn fail(&self, _point: Point) -> std::io::Result<()> {
            Ok(())
        }
    }
}

#[cfg(test)]
mod imp {
    use super::Point;
    use std::sync::Mutex;

    /// 주입할 동작.
    pub(crate) enum Action {
        /// 주입 오류를 돌려준다.
        Fail,
    }

    struct Rule {
        point: Point,
        /// 이만큼 지나친 뒤에 건다.
        skip: usize,
        /// 걸 횟수. `None`이면 계속.
        times: Option<usize>,
        action: Action,
    }

    #[derive(Default)]
    pub(crate) struct Faults {
        rules: Mutex<Vec<Rule>>,
    }

    enum Hit {
        None,
        Fail,
    }

    impl Faults {
        pub(crate) fn new() -> Faults {
            Faults::default()
        }

        /// `skip`번 지나친 뒤 `times`번 건다(`None`이면 계속).
        pub(crate) fn inject(
            &self,
            point: Point,
            skip: usize,
            times: Option<usize>,
            action: Action,
        ) {
            self.rules.lock().unwrap().push(Rule {
                point,
                skip,
                times,
                action,
            });
        }

        fn hit(&self, point: Point) -> Hit {
            let mut rules = self.rules.lock().unwrap();
            let Some(index) = rules.iter_mut().position(|rule| {
                if rule.point != point || rule.times == Some(0) {
                    return false;
                }
                if rule.skip > 0 {
                    rule.skip -= 1;
                    return false;
                }
                true
            }) else {
                return Hit::None;
            };
            let rule = &mut rules[index];
            if let Some(times) = rule.times.as_mut() {
                *times -= 1;
            }
            match rule.action {
                Action::Fail => Hit::Fail,
            }
        }

        pub(crate) fn fail(&self, point: Point) -> std::io::Result<()> {
            match self.hit(point) {
                Hit::Fail => Err(std::io::Error::other(format!(
                    "injected failure at {point:?}"
                ))),
                Hit::None => Ok(()),
            }
        }
    }
}
