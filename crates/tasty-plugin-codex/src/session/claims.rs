//! thread UUID의 배타 접수(claim). 한 UUID는 실행 중인 세대 하나만 연다.
//!
//! `threads/<uuid>.claim` = 소유 세대. 접수·해제는 `threads/.lock`(OS 파일 잠금) 아래에서 읽은 소유를
//! 다시 확인한 뒤 바꾼다. 다른 세대가 소유하면 그 세대가 끝났다고 증명될 때만 넘겨받는다
//! ([`generation_ended`]). 연결 실패·helper 상태 `Exited`·기록 없음은 증명이 아니다.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::registry;
use crate::rpc::{Endpoint, Presence};
use crate::store;

/// helper가 서버 프로세스 그룹이 빈 것을 확인한 뒤 세대 폴더에 남기는 표지.
pub(crate) const SERVER_GONE_FILE: &str = "server-gone";

/// 소유 서버 조회의 연결 상한.
pub(super) const PRESENCE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Claim {
    generation: String,
}

/// helper 프로세스 식별값. `start`는 Linux `/proc/<pid>/stat`의 시작 시각(pid 재사용 구분).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct HelperId {
    pub pid: u32,
    #[serde(default)]
    pub start: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Liveness {
    // Unix가 아닌 곳은 helper 생존을 판정하지 못해 늘 Unknown이다.
    #[cfg_attr(not(unix), allow(dead_code))]
    Alive,
    Dead,
    Unknown,
}

/// 접수 결과.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Admit {
    Admitted,
    /// 다른 세대가 소유하고 끝났다고 증명되지 않았다. 소유 세대의 surface(알 수 있으면).
    Busy {
        surface: Option<u32>,
    },
}

pub(crate) fn is_opening(root: &Path, thread: &str) -> bool {
    super::reservation::opening(root, thread)
}

fn threads_dir(root: &Path) -> PathBuf {
    root.join("threads")
}

pub(super) fn claim_file(root: &Path, thread: &str) -> PathBuf {
    threads_dir(root).join(format!("{}.claim", thread.to_ascii_lowercase()))
}

/// `threads/.lock`. 값이 놓이면 파일이 닫히며 잠금이 풀린다.
pub(crate) struct Lock {
    _file: std::fs::File,
}

pub(crate) fn lock(root: &Path) -> std::io::Result<Lock> {
    let dir = threads_dir(root);
    store::private_dir(&dir)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(".lock"))?;
    file.lock()?;
    Ok(Lock { _file: file })
}

/// claim의 소유 세대.
pub(crate) fn owner(root: &Path, thread: &str) -> std::io::Result<Option<String>> {
    Ok(store::read_json::<Claim>(&claim_file(root, thread))?.map(|c| c.generation))
}

pub(super) fn write_claim(root: &Path, thread: &str, generation: &str) -> std::io::Result<()> {
    store::write_json(
        &claim_file(root, thread),
        &Claim {
            generation: generation.to_string(),
        },
    )
}

/// 잠금 아래에서 `thread`를 `generation`으로 접수한다. `ended(소유 세대)`가 참일 때만 넘겨받는다.
pub(crate) fn admit_locked(
    _lock: &Lock,
    root: &Path,
    thread: &str,
    generation: &str,
    ended: &dyn Fn(&str) -> bool,
) -> std::io::Result<Admit> {
    match owner(root, thread)? {
        Some(owner) if owner == generation => Ok(Admit::Admitted),
        Some(owner) if !ended(&owner) => Ok(Admit::Busy {
            surface: registry::read_session(root, &owner)
                .ok()
                .flatten()
                .map(|s| s.surface),
        }),
        current => {
            if current.is_none()
                && let Some(indexed) = registry::indexed(root, thread)?
                && indexed != generation
                && !ended(&indexed)
            {
                let surface = registry::read_session(root, &indexed)?.map(|s| s.surface);
                return Ok(Admit::Busy { surface });
            }
            if let Some(surface) = super::legacy::conflict(root, thread, generation)? {
                return Ok(Admit::Busy {
                    surface: Some(surface),
                });
            }
            write_claim(root, thread, generation)?;
            Ok(Admit::Admitted)
        }
    }
}

/// 잠금을 잡고 접수한다.
pub(crate) fn admit(
    root: &Path,
    thread: &str,
    generation: &str,
    ended: &dyn Fn(&str) -> bool,
) -> std::io::Result<Admit> {
    let lock = lock(root)?;
    admit_locked(&lock, root, thread, generation, ended)
}

/// 소유가 `generation`일 때만 claim을 지운다. 지웠으면 참.
pub(crate) fn release(root: &Path, thread: &str, generation: &str) -> std::io::Result<bool> {
    let guard = lock(root)?;
    if super::reservation::opening(root, thread) {
        return Ok(false);
    }
    release_locked(&guard, root, thread, generation)
}

pub(super) fn release_locked(
    _guard: &Lock,
    root: &Path,
    thread: &str,
    generation: &str,
) -> std::io::Result<bool> {
    if owner(root, thread)?.as_deref() != Some(generation) {
        return Ok(false);
    }
    store::remove_file(&claim_file(root, thread))?;
    Ok(true)
}

/// `generation`이 소유한 claim이 하나라도 있는가. 읽지 못하면 있다고 본다(지우지 않는 쪽).
pub(crate) fn owns_any(root: &Path, generation: &str) -> bool {
    let entries = match std::fs::read_dir(threads_dir(root)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    for entry in entries {
        let Ok(entry) = entry else { return true };
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("claim") {
            continue;
        }
        match store::read_json::<Claim>(&path) {
            Ok(Some(claim)) if claim.generation == generation => return true,
            Ok(_) => {}
            Err(_) => return true,
        }
    }
    false
}

/// 시작할 때 종료가 확인된 소유만 회수한다. 응답 없는 서버나 아직 여는 중인 대화는 남긴다.
pub(crate) fn recover(root: &Path) -> std::io::Result<()> {
    let _guard = lock(root)?;
    for entry in std::fs::read_dir(threads_dir(root))? {
        let path = entry?.path();
        let Some(thread) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !crate::ids::is_uuid(thread) {
            continue;
        }
        if path.extension().is_some_and(|e| e == "json")
            && owner(root, thread)?.is_none()
            && let Some(generation) = registry::indexed(root, thread)?
            && crate::ids::is_generation(&generation)
            && registry::read_session(root, &generation)?.is_some()
            && !generation_ended(root, &generation, thread, &server_presence)
        {
            write_claim(root, thread, &generation)?;
        }
        if path != claim_file(root, thread) {
            continue;
        }
        match owner(root, thread) {
            Ok(Some(generation)) if crate::ids::is_generation(&generation) => {
                if generation_ended(root, &generation, thread, &server_presence) {
                    store::remove_file(&path)?;
                } else if !registry::session_dir(root, &generation).is_dir() {
                    tracing::warn!(?path, "missing Codex claim owner");
                }
            }
            _ => tracing::warn!(?path, "unreadable Codex claim"),
        }
    }
    super::legacy::recover(root)
}

/// 이 프로세스의 helper 식별값.
pub(crate) fn self_id() -> HelperId {
    let pid = std::process::id();
    HelperId {
        pid,
        start: proc_start(pid),
    }
}

/// Linux `/proc/<pid>/stat`의 22번째 값(시작 시각). 다른 OS는 None.
pub(crate) fn proc_start(pid: u32) -> Option<u64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat_start(&text)
}

/// stat 줄에서 시작 시각. 실행 이름(괄호 안)에 공백이 있어도 마지막 `)` 뒤부터 센다.
fn stat_start(text: &str) -> Option<u64> {
    let rest = &text[text.rfind(')')? + 1..];
    rest.split_whitespace().nth(19)?.parse().ok()
}

/// helper가 아직 살아 있는가. 판정할 수 없으면 `Unknown`.
pub(crate) fn liveness(id: &HelperId) -> Liveness {
    #[cfg(target_os = "linux")]
    {
        match std::fs::read_to_string(format!("/proc/{}/stat", id.pid)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Liveness::Dead,
            Err(_) => Liveness::Unknown,
            Ok(text) => match (id.start, stat_start(&text)) {
                (Some(want), Some(got)) if want != got => Liveness::Dead,
                (_, Some(_)) => Liveness::Alive,
                _ => Liveness::Unknown,
            },
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let Some(pid) = i32::try_from(id.pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        else {
            return Liveness::Unknown;
        };
        match rustix::process::test_kill_process(pid) {
            Err(rustix::io::Errno::SRCH) => Liveness::Dead,
            Ok(()) | Err(rustix::io::Errno::PERM) => Liveness::Alive,
            Err(_) => Liveness::Unknown,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = id;
        Liveness::Unknown
    }
}

/// 세대의 소유 서버에 thread가 로드돼 있는지. 연결하지 못하면 `Unknown`.
pub(crate) fn server_presence(endpoint: &Endpoint, thread: &str) -> Presence {
    match crate::rpc::Client::connect(endpoint, PRESENCE_TIMEOUT) {
        Ok(mut client) => {
            let presence = crate::rpc::thread_presence(&mut client, thread);
            client.close();
            presence
        }
        Err(_) => Presence::Unknown,
    }
}

/// 세대가 끝났다고 증명되는가(R-live). 다음 중 하나일 때만 참이다.
/// - helper가 서버 그룹이 빈 것을 확인한 표지([`SERVER_GONE_FILE`])가 있다.
/// - helper 식별값이 있고 helper가 없으며, helper가 상태를 한 번도 쓰지 않았다(서버를 띄우기 전).
/// - 소유 서버에 연결해 `thread`가 끝까지 없음을 확인했다.
/// - 식별값 없는 옛 기록: 서버를 띄운 뒤의 상태이고 기록된 socket 폴더가 없다. socket 폴더를
///   기록하지 않은 더 옛 기록은 listen 주소의 unix socket 경로가 없다.
pub(crate) fn generation_ended(
    root: &Path,
    generation: &str,
    thread: &str,
    presence: &dyn Fn(&Endpoint, &str) -> Presence,
) -> bool {
    let Ok(Some(session)) = registry::read_session(root, generation) else {
        return false;
    };
    let dir = registry::session_dir(root, generation);
    if dir.join(SERVER_GONE_FILE).exists() {
        return true;
    }
    let state = registry::read_helper(root, generation);
    if let Some(id) = &session.helper
        && liveness(id) == Liveness::Dead
        && matches!(state, Ok(None))
    {
        return true;
    }
    if id_less_socket_gone(&session, &state) {
        return true;
    }
    if super::reservation::opening(root, thread) {
        return false;
    }
    match registry::ready_endpoint(root, &session) {
        Ok(endpoint) => presence(&endpoint, thread) == Presence::Absent,
        Err(_) => false,
    }
}

fn id_less_socket_gone(
    session: &registry::Session,
    state: &std::io::Result<Option<registry::HelperState>>,
) -> bool {
    use registry::HelperPhase;
    cfg!(unix)
        && session.helper.is_none()
        && matches!(state, Ok(Some(h)) if !matches!(h.phase, HelperPhase::Starting))
        && match &session.helper_socket_dir {
            Some(dir) => matches!(dir.try_exists(), Ok(false)),
            None => listen_socket_gone(&session.listen),
        }
}

/// socket 폴더를 기록하기 전의 옛 기록은 listen 주소의 unix socket 경로로 판정한다. 경로가
/// 없으면(가리키는 곳이 사라진 심볼릭 링크 포함) 그 서버에는 더 연결할 수 없다. unix 주소가
/// 아니거나 경로를 확인하지 못하면 끝났다고 보지 않는다.
fn listen_socket_gone(listen: &str) -> bool {
    listen
        .strip_prefix("unix://")
        .is_some_and(|path| matches!(Path::new(path).try_exists(), Ok(false)))
}

/// 제품의 끝남 판정(실제 서버 조회).
pub(crate) fn ended_with_server(root: &Path, thread: &str) -> impl Fn(&str) -> bool + use<> {
    let root = root.to_path_buf();
    let thread = thread.to_string();
    move |generation: &str| generation_ended(&root, generation, &thread, &server_presence)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_start_time_is_read_after_the_last_parenthesis() {
        let fields: Vec<String> = (3..=22).map(|n| n.to_string()).collect();
        let line = format!("42 (a ) b) {}", fields.join(" "));
        assert_eq!(stat_start(&line), Some(22));
    }

    #[test]
    fn this_process_is_alive_and_a_reused_pid_is_not() {
        let me = self_id();
        if cfg!(unix) {
            assert_eq!(liveness(&me), Liveness::Alive);
        }
        if let Some(start) = me.start {
            let other = HelperId {
                pid: me.pid,
                start: Some(start + 1),
            };
            assert_eq!(liveness(&other), Liveness::Dead);
        }
    }

    #[test]
    fn a_claim_moves_only_when_its_owner_is_proven_ended() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let thread = "019f55e7-3dfa-7a00-8000-0123456789ab";
        let (a, b) = ("0000000000000001", "0000000000000002");
        assert_eq!(admit(root, thread, a, &|_| false).unwrap(), Admit::Admitted);
        assert_eq!(admit(root, thread, a, &|_| false).unwrap(), Admit::Admitted);
        assert_eq!(
            admit(root, thread, b, &|_| false).unwrap(),
            Admit::Busy { surface: None }
        );
        assert_eq!(owner(root, thread).unwrap().as_deref(), Some(a));
        assert!(owns_any(root, a));
        assert!(
            !release(root, thread, b).unwrap(),
            "only the owner releases"
        );
        assert_eq!(
            admit(root, thread, b, &|g| g == a).unwrap(),
            Admit::Admitted
        );
        assert_eq!(owner(root, thread).unwrap().as_deref(), Some(b));
        assert!(!owns_any(root, a));
        assert!(release(root, thread, b).unwrap());
        assert_eq!(owner(root, thread).unwrap(), None);
    }
}
