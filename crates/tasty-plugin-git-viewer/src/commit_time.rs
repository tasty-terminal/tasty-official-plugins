//! 커밋 시각을 보는 쪽 시간대의 문자열로 만든다.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use tasty_git_core::LogEntry;

/// 날짜와 분, 시간대 약어(예: `2026-11-18 09:30 KST`).
const PATTERN: &str = "%Y-%m-%d %H:%M %Z";

/// 이 컴퓨터의 시간대. 알아낼 수 없으면 UTC처럼 동작하는 값이다.
/// OS 시간대가 바뀌면 따라가도록 결과를 보관하지 않고 그릴 때마다 다시 얻는다(jiff가 5분 캐시한다).
pub(crate) fn local_zone() -> TimeZone {
    TimeZone::system()
}

/// 커밋 행에 보일 시각. 보일 시각이 없으면 빈 문자열이다.
///
/// `unix_secs`는 절대 시각이므로 `offset_minutes`(커밋 당시 UTC 오프셋)를 더하지 않는다.
/// 표시 범위를 벗어난 `unix_secs`는 비워 둔다. 서버가 만든 `time`은 그런 값을 다른 시각으로
/// 눌러 담으므로 대신 쓰지 않는다. `time`만 보내는 이전 서버의 문자열은 UTC다.
pub(crate) fn commit_time_text(entry: &LogEntry, zone: &TimeZone) -> String {
    match entry.unix_secs {
        Some(secs) => Timestamp::from_second(secs)
            .map(|at| {
                at.to_zoned_datetime(zone.clone())
                    .strftime(PATTERN)
                    .to_string()
            })
            .unwrap_or_default(),
        None if entry.time.is_empty() => String::new(),
        None => format!("{} UTC", entry.time),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// UTC 2026-11-18 00:30.
    const AT: i64 = 1_794_961_800;

    fn entry(unix_secs: Option<i64>, offset_minutes: Option<i32>, time: &str) -> LogEntry {
        LogEntry {
            unix_secs,
            offset_minutes,
            oid_short: "0123abc".to_string(),
            summary: String::new(),
            author: String::new(),
            time: time.to_string(),
            refs: Vec::new(),
        }
    }

    fn seoul() -> TimeZone {
        TimeZone::get("Asia/Seoul").expect("Asia/Seoul 시간대")
    }

    /// 같은 커밋이 보는 쪽 시간대에 따라 다르게 보이고, 커밋 당시 오프셋은 결과를 바꾸지 않는다.
    #[test]
    fn absolute_time_follows_the_viewer_zone_only() {
        for offset in [Some(540), Some(-300), None] {
            let e = entry(Some(AT), offset, "2026-11-18 00:30");
            assert_eq!(
                commit_time_text(&e, &TimeZone::UTC),
                "2026-11-18 00:30 UTC",
                "{offset:?}"
            );
            assert_eq!(
                commit_time_text(&e, &seoul()),
                "2026-11-18 09:30 KST",
                "{offset:?}"
            );
        }
    }

    /// 0초와 그 이전도 시각이다. 서버가 0초로 눌러 만든 `time`을 쓰지 않는다.
    #[test]
    fn epoch_and_earlier_are_converted() {
        let before = entry(Some(-60), Some(0), "1970-01-01 00:00");
        assert_eq!(
            commit_time_text(&before, &TimeZone::UTC),
            "1969-12-31 23:59 UTC"
        );
        assert_eq!(commit_time_text(&before, &seoul()), "1970-01-01 08:59 KST");
        let zero = entry(Some(0), Some(0), "1970-01-01 00:00");
        assert_eq!(
            commit_time_text(&zero, &TimeZone::UTC),
            "1970-01-01 00:00 UTC"
        );
    }

    /// 이전 서버의 문자열은 보는 쪽 시간대와 관계없이 UTC로 표시한다.
    #[test]
    fn old_server_text_is_marked_utc() {
        let old = entry(None, None, "2026-11-18 00:30");
        assert_eq!(commit_time_text(&old, &seoul()), "2026-11-18 00:30 UTC");
        assert_eq!(commit_time_text(&entry(None, None, ""), &seoul()), "");
    }

    /// 표시 범위를 벗어난 값은 `time`이 있어도 비워 둔다.
    #[test]
    fn unrepresentable_time_is_blank() {
        for secs in [i64::MIN, i64::MAX] {
            let e = entry(Some(secs), Some(540), "1970-01-01 00:00");
            assert_eq!(commit_time_text(&e, &seoul()), "", "{secs}");
        }
    }
}
