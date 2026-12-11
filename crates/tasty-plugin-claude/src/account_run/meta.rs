//! 실행과 세션의 계정 메타(surface).
//!
//! 계정은 세션 ID가 아니라 실행에 결속한다. 같은 `claude` 프로세스 안의 `/clear`·`/resume`은 새 세션
//! ID로 SessionStart를 내지만 인증 홈은 그대로이기 때문이다.
//!
//! - [`ACCOUNT_META_KEY`]: 마지막 관리 실행의 계정. 새 관리 실행이 덮어쓰고 지우지 않는다.
//! - [`RUN_META_KEY`]: 현재 실행의 소유권(실행 ID·계정·pid).

use serde_json::{Value, json};
use tasty_plugin_agent_common::accounts::AccountArg;
use tasty_plugin_agent_common::host_call::HostCall;

pub(crate) const ACCOUNT_META_KEY: &str = "claude-account";
pub(crate) const RUN_META_KEY: &str = "claude-run";

/// 실행 소유권 기록.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunRecord {
    pub run_id: String,
    pub account: AccountArg,
    /// helper pid. Unix는 helper가 자신을 `claude`로 바꾸므로 곧 `claude` pid다.
    pub pid: u32,
    /// pid 재사용을 거르는 프로세스 시작 시각. 읽지 못하면 없다.
    pub pid_start: Option<u64>,
    pub ended: bool,
}

impl RunRecord {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "run_id": self.run_id,
            "account": self.account.as_arg(),
            "pid": self.pid,
            "pid_start": self.pid_start,
            "ended": self.ended,
        })
    }
}

fn meta_set<H: HostCall>(host: &H, surface_id: u32, key: &str, value: &Value) -> bool {
    match host.call(
        "surface.meta.set",
        json!({ "surface_id": surface_id, "key": key, "value": value.to_string() }),
    ) {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!("claude s{surface_id}: failed to record {key}: {e}");
            false
        }
    }
}

pub(crate) fn write_run<H: HostCall>(host: &H, surface_id: u32, record: &RunRecord) -> bool {
    meta_set(host, surface_id, RUN_META_KEY, &record.to_json())
}

pub(crate) fn write_last_account<H: HostCall>(host: &H, surface_id: u32, account: &AccountArg) {
    meta_set(
        host,
        surface_id,
        ACCOUNT_META_KEY,
        &json!({ "account": account.as_arg() }),
    );
}

/// 프로세스 생존 판정.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Liveness {
    Alive,
    Dead,
    /// 판정할 수 없다. 소유권을 함부로 넘기지 않도록 살아 있는 것으로 다룬다.
    Unknown,
}

/// pid와 기록한 시작 시각으로 그 프로세스가 아직 있는가를 본다.
pub(crate) fn alive(pid: u32, start: Option<u64>) -> Liveness {
    #[cfg(target_os = "linux")]
    {
        match (process_start(pid), start) {
            (None, _) => {
                if std::path::Path::new(&format!("/proc/{pid}")).exists() {
                    Liveness::Unknown
                } else {
                    Liveness::Dead
                }
            }
            (Some(now), Some(then)) if now != then => Liveness::Dead,
            (Some(_), _) => Liveness::Alive,
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let _ = start;
        let Some(pid) = i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        else {
            return Liveness::Unknown;
        };
        match rustix::process::test_kill_process(pid) {
            Ok(()) => Liveness::Alive,
            Err(rustix::io::Errno::SRCH) => Liveness::Dead,
            Err(_) => Liveness::Unknown,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, start);
        Liveness::Unknown
    }
}

/// 프로세스 시작 시각(Linux `/proc/<pid>/stat` 22번째 필드, 부팅 뒤 클록 틱). 다른 OS는 없다.
pub(crate) fn process_start(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // 두 번째 필드(실행 파일 이름)는 괄호 안에 공백을 담을 수 있어 마지막 `)` 뒤부터 센다.
        let rest = &stat[stat.rfind(')')? + 1..];
        rest.split_whitespace().nth(19)?.parse().ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}
