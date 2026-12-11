//! 실행과 세션의 계정 메타(surface).
//!
//! 계정은 세션 ID가 아니라 실행에 결속한다. 같은 `claude` 프로세스 안의 `/clear`·`/resume`은 새 세션
//! ID로 SessionStart를 내지만 인증 홈은 그대로이기 때문이다. 수명이 다른 셋을 둔다.
//!
//! - [`ACCOUNT_META_KEY`]: 마지막 관리 실행의 계정. 새 관리 실행이 덮어쓰고 지우지 않는다(respawn 승계).
//! - [`RUN_META_KEY`]: 현재 실행의 소유권. 끝나면 지우지 않고 `ended`로 둔다(늦은 훅을 가리는 근거).
//! - [`SESSION_ACCOUNT_META_KEY`]: 현재 세션의 계정. 세션 ID와 함께 쓰고 지운다(reboot 승계).

use serde_json::{Value, json};
use tasty_plugin_agent_common::accounts::AccountArg;
use tasty_plugin_agent_common::host_call::HostCall;

pub(crate) const ACCOUNT_META_KEY: &str = "claude-account";
pub(crate) const RUN_META_KEY: &str = "claude-run";
pub(crate) const SESSION_ACCOUNT_META_KEY: &str = "claude-session-account";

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

    pub(crate) fn from_json(value: &Value) -> Option<RunRecord> {
        Some(RunRecord {
            run_id: value.get("run_id")?.as_str()?.to_owned(),
            account: AccountArg::parse(value.get("account")?.as_str()?)?,
            pid: u32::try_from(value.get("pid")?.as_u64()?).ok()?,
            pid_start: value.get("pid_start").and_then(Value::as_u64),
            ended: value.get("ended").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    /// 아직 돌고 있는가. 끝난 기록이 아니고 생존 판정이 죽음을 확정하지 않으면 그렇다.
    pub(crate) fn live(&self) -> bool {
        !self.ended && alive(self.pid, self.pid_start) != Liveness::Dead
    }
}

fn meta_get<H: HostCall>(host: &H, surface_id: u32, key: &str) -> Option<String> {
    host.call(
        "surface.meta.get",
        json!({ "surface_id": surface_id, "key": key }),
    )
    .ok()
    .and_then(|r| r.get("value").and_then(Value::as_str).map(String::from))
    .filter(|s| !s.is_empty())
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

/// 실행 소유권을 읽는다. 없거나 형식이 다르면 `None`.
pub(crate) fn read_run<H: HostCall>(host: &H, surface_id: u32) -> Option<RunRecord> {
    let raw = meta_get(host, surface_id, RUN_META_KEY)?;
    serde_json::from_str::<Value>(&raw)
        .ok()
        .and_then(|v| RunRecord::from_json(&v))
}

pub(crate) fn write_run<H: HostCall>(host: &H, surface_id: u32, record: &RunRecord) -> bool {
    meta_set(host, surface_id, RUN_META_KEY, &record.to_json())
}

/// 소유 실행이 끝났다고 적는다. 지우지 않는다(같은 실행의 늦은 훅만 받는 근거).
pub(crate) fn mark_ended<H: HostCall>(host: &H, surface_id: u32, mut record: RunRecord) {
    if record.ended {
        return;
    }
    record.ended = true;
    write_run(host, surface_id, &record);
}

/// 메타에 적힌 계정 값. 형식이 다르면 `Err(원문)`이다(다른 계정으로 대체하지 않으려고 구분한다).
pub(crate) type Recorded = Result<AccountArg, String>;

fn account_of(raw: &str) -> Recorded {
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| v.get("account").and_then(Value::as_str).map(String::from))
        .and_then(|a| AccountArg::parse(&a))
        .ok_or_else(|| raw.to_owned())
}

/// 마지막 관리 실행의 계정.
pub(crate) fn read_last_account<H: HostCall>(host: &H, surface_id: u32) -> Option<Recorded> {
    meta_get(host, surface_id, ACCOUNT_META_KEY).map(|raw| account_of(&raw))
}

pub(crate) fn write_last_account<H: HostCall>(host: &H, surface_id: u32, account: &AccountArg) {
    meta_set(
        host,
        surface_id,
        ACCOUNT_META_KEY,
        &json!({ "account": account.as_arg() }),
    );
}

/// 그 세션과 함께 기록된 계정. 세션 ID가 다르면 기록 없음이다.
pub(crate) fn read_session_account<H: HostCall>(
    host: &H,
    surface_id: u32,
    session_id: &str,
) -> Option<Recorded> {
    let raw = meta_get(host, surface_id, SESSION_ACCOUNT_META_KEY)?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    if value.get("session_id").and_then(Value::as_str) != Some(session_id) {
        return None;
    }
    Some(account_of(&raw))
}

/// 세션 계정 메타의 값.
pub(crate) fn session_account_value(session_id: &str, account: &AccountArg) -> String {
    json!({ "session_id": session_id, "account": account.as_arg() }).to_string()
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
