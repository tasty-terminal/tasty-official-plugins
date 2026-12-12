//! Tasty가 실행한 Codex 세션의 세대 등록부.
//!
//! surface에서 세션 helper가 시작될 때마다 새 세대(generation)를 발급한다. 세대 디렉터리에는 등록
//! 정보(`session.json`, 플러그인만 씀)와 helper 상태(`helper.json`, helper만 씀)가 있다.
//! `surfaces/<surface>.json`이 그 surface의 현재 세대를, `threads/<thread>.json`이 thread를
//! 실행 중인 세대를 가리킨다. 훅과 전달은 현재 세대만 신뢰한다.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::rpc::Endpoint;
use crate::store;

/// 턴 ID와 그 턴 프롬프트의 agent task 회차 표지.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct TurnAttempt {
    pub turn_id: String,
    pub attempt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct Session {
    pub generation: String,
    pub surface: u32,
    /// 이 세대 서버에서 마지막으로 시작된 thread.
    pub thread: Option<String>,
    /// helper가 받은 정책·모델 인자를 등록부에 보관한 값. 복원 명령에서 쓰는 방식은
    /// [`super::restore_line`]에 있다.
    pub tui_args: Vec<String>,
    #[serde(default)]
    pub native_args: Option<Vec<String>>,
    /// 이 세대의 계정(`AccountArg` 문자열, `system` 포함). None은 계정 필드 이전 기록이며
    /// System default로 본다. 복원·reboot·respawn은 기본 계정이 아니라 이 값을 쓴다.
    #[serde(default)]
    pub account: Option<String>,
    /// 이 세대가 실제로 쓰는 Codex 홈(등록 계정이면 그 계정 홈, System default면 helper가 보낸
    /// 홈 키). 계정 필드 이전 기록에는 없다.
    #[serde(default)]
    pub codex_home: Option<PathBuf>,
    /// 등록 때 helper 식별값. 세대가 끝났는지 판정할 때 쓴다([`super::claims`]). 옛 기록에는 없다.
    #[serde(default)]
    pub helper: Option<super::claims::HelperId>,
    /// 기록한 모델. SessionStart 훅 처리가 훅 입력의 `model`을, `session-bind`가 native relay가
    /// 전한 서버 응답의 모델을 기록한다. 없을 수 있다. 복원 명령에 보충하는지는
    /// [`super::restore_line`]이 정한다.
    #[serde(default)]
    pub model: Option<String>,
    /// 회차 표지가 있는 프롬프트의 턴. Stop이 자기 턴의 표지를 찾는다.
    #[serde(default)]
    pub turn_attempts: Vec<TurnAttempt>,
    /// helper가 서버에 넘길 listen URL.
    pub listen: String,
    /// loopback WebSocket의 capability token 파일.
    #[serde(default)]
    pub token_file: Option<PathBuf>,
    /// 플러그인이 등록 때 직접 만든 socket 디렉터리. 지금은 플러그인이 만들지 않으므로 새 기록은
    /// 값이 없고, 이전 판이 쓴 기록에만 있다. [`retire`]가 이 디렉터리를 지운다.
    #[serde(default)]
    pub socket_dir: Option<PathBuf>,
    /// 경로 길이 때문에 세대 디렉터리 밖에 두는 socket 디렉터리의 절대 경로. 플러그인은 경로만
    /// 정하고, 만들고 지우는 것은 세션 helper다([`super::helper::SocketDir`]).
    #[serde(default)]
    pub helper_socket_dir: Option<PathBuf>,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HelperPhase {
    Starting,
    Ready,
    Failed,
    Exited,
}

/// helper가 쓰는 실행 상태.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct HelperState {
    pub phase: HelperPhase,
    /// 준비된 서버의 실제 URL(포트 0으로 띄운 WebSocket은 실제 포트).
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    /// 서버가 `thread/resume`으로 다시 연 thread. 요청한 승인·sandbox·모델을 서버 응답으로
    /// 확인한 뒤에만 기록한다. 새 세션이거나 아직 확인 전이면 None이다.
    #[serde(default)]
    pub resumed: Option<String>,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Pointer {
    generation: String,
}

/// thread 색인 항목. `home`은 그 세대의 홈 키이며 옛 항목에는 없다.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ThreadEntry {
    generation: String,
    #[serde(default)]
    home: Option<PathBuf>,
}

pub(crate) fn session_dir(root: &Path, generation: &str) -> PathBuf {
    root.join("sessions").join(generation)
}

pub(crate) fn helper_file(state_dir: &Path) -> PathBuf {
    state_dir.join("helper.json")
}

fn session_file(root: &Path, generation: &str) -> PathBuf {
    session_dir(root, generation).join("session.json")
}

fn surface_file(root: &Path, surface: u32) -> PathBuf {
    root.join("surfaces").join(format!("{surface}.json"))
}

fn thread_file(root: &Path, thread: &str) -> PathBuf {
    root.join("threads")
        .join(format!("{}.json", thread.to_ascii_lowercase()))
}

pub(super) fn indexed(root: &Path, thread: &str) -> std::io::Result<Option<String>> {
    Ok(store::read_json::<ThreadEntry>(&thread_file(root, thread))?.map(|entry| entry.generation))
}

pub(crate) fn read_session(root: &Path, generation: &str) -> std::io::Result<Option<Session>> {
    if !crate::ids::is_generation(generation) {
        return Ok(None);
    }
    store::read_json(&session_file(root, generation))
}

pub(crate) fn write_session(root: &Path, session: &Session) -> std::io::Result<()> {
    store::write_json(&session_file(root, &session.generation), session)
}

pub(crate) fn read_helper(root: &Path, generation: &str) -> std::io::Result<Option<HelperState>> {
    store::read_json(&helper_file(&session_dir(root, generation)))
}

pub(crate) fn current_gen(root: &Path, surface: u32) -> std::io::Result<Option<String>> {
    Ok(store::read_json::<Pointer>(&surface_file(root, surface))?.map(|p| p.generation))
}

/// surface의 현재 세대가 gen이면 그 등록을 돌려준다.
pub(crate) fn current_session(
    root: &Path,
    surface: u32,
    generation: &str,
) -> std::io::Result<Option<Session>> {
    if current_gen(root, surface)?.as_deref() != Some(generation) {
        return Ok(None);
    }
    Ok(read_session(root, generation)?.filter(|s| s.surface == surface))
}

/// thread를 실행 중인 현재 세대 등록. 다른 세대로 바뀌었거나 없으면 None이다.
#[cfg(test)]
pub(crate) fn thread_session(root: &Path, thread: &str) -> std::io::Result<Option<Session>> {
    thread_session_at(root, None, thread)
}

/// 홈 키 `home`에서 thread를 실행 중인 현재 세대. 색인 항목의 홈과 조회 홈이 모두 있으면 같을
/// 때만 돌려준다(다른 계정 홈의 같은 UUID는 다른 대화다). 어느 한쪽이 없으면(옛 항목, 홈을
/// 모르는 호출자) UUID만으로 찾는다.
pub(crate) fn thread_session_at(
    root: &Path,
    home: Option<&Path>,
    thread: &str,
) -> std::io::Result<Option<Session>> {
    let Some(pointer) = store::read_json::<ThreadEntry>(&thread_file(root, thread))? else {
        return Ok(None);
    };
    if let (Some(indexed), Some(home)) = (&pointer.home, home)
        && indexed != home
    {
        return Ok(None);
    }
    let Some(session) = read_session(root, &pointer.generation)? else {
        return Ok(None);
    };
    if session.generation != pointer.generation
        || matches!((&session.codex_home,home),(Some(a),Some(b)) if a!=b)
        || current_gen(root, session.surface)?.as_deref() != Some(pointer.generation.as_str())
    {
        return Ok(None);
    }
    Ok(Some(session))
}

/// thread 색인을 세대로 쓴다. 홈은 그 세대 기록의 `codex_home`이다.
pub(crate) fn bind_thread(root: &Path, thread: &str, generation: &str) -> std::io::Result<()> {
    let lock = super::claims::lock(root)?;
    bind_locked(&lock, root, thread, generation)
}

fn bind_locked(
    _lock: &super::claims::Lock,
    root: &Path,
    thread: &str,
    generation: &str,
) -> std::io::Result<()> {
    let Some(session) = read_session(root, generation)? else {
        return Err(std::io::Error::other("session disappeared before binding"));
    };
    if current_gen(root, session.surface)?.as_deref() != Some(generation)
        || super::claims::owner(root, thread)?.as_deref() != Some(generation)
    {
        return Err(std::io::Error::other("thread owner changed before binding"));
    }
    let home = session.codex_home;
    store::write_json(
        &thread_file(root, thread),
        &ThreadEntry {
            generation: generation.into(),
            home,
        },
    )
}

/// thread 색인이 gen을 가리킬 때만 지운다. 이미 다른 세대가 이어받았으면 그대로 둔다.
pub(crate) fn unbind_thread(root: &Path, thread: &str, generation: &str) -> std::io::Result<()> {
    let _guard = super::claims::lock(root)?;
    let path = thread_file(root, thread);
    if store::read_json::<ThreadEntry>(&path)?.is_some_and(|p| p.generation == generation) {
        store::remove_file(&path)?;
    }
    Ok(())
}

/// unix socket 경로의 안전한 최대 길이(sun_path 104~108바이트보다 짧게 둔다).
#[cfg(unix)]
const SOCKET_PATH_MAX: usize = 100;

/// 등록 때 세대 기록에 함께 쓰는 값. 기록은 이 값까지 채운 뒤 surface 포인터로 게시한다.
#[derive(Debug, Default)]
pub(crate) struct Opening {
    pub native_args: Option<Vec<String>>,
    pub account: Option<String>,
    pub codex_home: Option<PathBuf>,
    pub helper: Option<super::claims::HelperId>,
}

/// 세대 등록 실패.
#[derive(Debug)]
pub(crate) enum OpenError {
    Io(std::io::Error),
    /// 재개할 thread를 다른 세대가 실행 중이다(끝났다고 증명되지 않음).
    Busy {
        surface: Option<u32>,
    },
}

impl From<std::io::Error> for OpenError {
    fn from(e: std::io::Error) -> Self {
        OpenError::Io(e)
    }
}

/// 새 세대를 등록한다. 세대 디렉터리와 listen 주소는 Tasty가 만든 것만 쓴다. 시험용이라 재개할
/// thread를 다른 세대가 쥐고 있으면 그 세대는 끝났다고 본다(reboot처럼 앞 helper가 끝난 경우).
/// 거절 경로는 [`open_session_with`]로 시험한다.
#[cfg(test)]
pub(crate) fn open_session(
    root: &Path,
    surface: u32,
    resume: Option<&str>,
    tui_args: Vec<String>,
) -> std::io::Result<Session> {
    open_session_with(root, surface, resume, tui_args, Opening::default(), &|_| {
        true
    })
    .map_err(|e| match e {
        OpenError::Io(e) => e,
        OpenError::Busy { .. } => std::io::Error::other("thread busy"),
    })
}

/// [`Opening`]의 값까지 채운 세대 기록을 쓴 뒤, 재개할 thread가 있으면 그 UUID를 접수하고
/// (`ended`: 다른 소유 세대가 끝났는지), 접수한 뒤에만 surface 포인터와 thread 색인을 바꾼다.
/// 거절되면 새 세대 폴더를 지우고 기존 포인터·색인은 그대로다.
pub(crate) fn open_session_with(
    root: &Path,
    surface: u32,
    resume: Option<&str>,
    tui_args: Vec<String>,
    opening: Opening,
    ended: &dyn Fn(&str) -> bool,
) -> Result<Session, OpenError> {
    let generation = crate::ids::new_generation()?;
    let dir = session_dir(root, &generation);
    store::private_dir(&root.join("sessions"))?;
    store::private_dir_new(&dir)?;
    let (listen, token_file, helper_socket_dir) = listen_address(&dir, &generation)?;

    let session = Session {
        generation: generation.clone(),
        surface,
        thread: resume.map(str::to_ascii_lowercase),
        tui_args,
        native_args: opening.native_args,
        account: opening.account,
        codex_home: opening.codex_home,
        helper: opening.helper,
        model: None,
        turn_attempts: Vec::new(),
        listen,
        token_file,
        socket_dir: None,
        helper_socket_dir,
        created_at_ms: store::now_ms(),
    };
    write_session(root, &session)?;
    let publish = || -> Result<_, OpenError> {
        let lock = super::claims::lock(root)?;
        let previous = current_gen(root, surface)?;
        let mut paths = Vec::new();
        if let Some(thread) = &session.thread {
            paths.push(super::claims::claim_file(root, thread));
        }
        paths.push(surface_file(root, surface));
        if let Some(thread) = &session.thread {
            paths.push(thread_file(root, thread));
        }
        let saved = paths
            .iter()
            .map(|p| store::read_text(p))
            .collect::<std::io::Result<Vec<_>>>()?;
        let mut touched = 0;
        let result = (|| -> Result<(), OpenError> {
            if let Some(thread) = &session.thread {
                touched += 1;
                if let super::claims::Admit::Busy { surface } =
                    super::claims::admit_locked(&lock, root, thread, &generation, ended)?
                {
                    return Err(OpenError::Busy { surface });
                }
            }
            touched += 1;
            store::write_json(
                &surface_file(root, surface),
                &Pointer {
                    generation: generation.clone(),
                },
            )?;
            if let Some(thread) = &session.thread {
                touched += 1;
                bind_locked(&lock, root, thread, &generation)?;
            }
            Ok(())
        })();
        if let Err(OpenError::Io(_)) = &result {
            // rename 후 디렉터리 동기화에서 실패해도 방금 쓴 파일까지 되돌린다.
            for (path, old) in paths.iter().zip(saved).take(touched).rev() {
                let restored = match old {
                    Some(text) => store::replace_text(path, &text),
                    None => store::remove_file(path),
                };
                if let Err(error) = restored {
                    tracing::error!(?path, %error, "Codex registration rollback failed");
                }
            }
        }
        result?;
        Ok((lock, previous))
    };
    let (_guard, previous) = match publish() {
        Ok(pair) => pair,
        Err(error) => {
            if !super::claims::owns_any(root, &generation)
                && current_gen(root, surface).is_ok_and(|g| g.as_ref() != Some(&generation))
                && let Err(e) = std::fs::remove_dir_all(&dir)
            {
                tracing::warn!("codex session {generation}: registration cleanup: {e}");
            }
            return Err(error);
        }
    };
    if let Some(old) = previous.filter(|old| old != &generation) {
        retire(root, &old);
    }
    Ok(session)
}

/// 대체된 세대의 파일을 지운다. helper가 아직 준비·실행 상태라고 기록했다면 그 서버가
/// 남아 있을 수 있어 지우지 않는다. helper가 만든 socket 디렉터리가 남아 있는 세대도 같은 이유로
/// 지우지 않는다: helper는 서버가 끝난 것을 확인해야 그 디렉터리를 지운다. 세대 기록을 남겨야 그
/// 경로를 기록에서 찾을 수 있다.
fn retire(root: &Path, generation: &str) {
    if !helper_stopped(root, generation) {
        return;
    }
    // thread를 소유한 세대와 helper가 아직 있을 수 있는 세대는 남긴다(끝남 판정에 기록이 필요하다).
    if super::claims::owns_any(root, generation) || helper_may_live(root, generation) {
        return;
    }
    if helper_socket_dir_left(root, generation) {
        tracing::debug!("codex session {generation}: helper socket dir left, kept");
        return;
    }
    remove_socket_dir(root, generation);
    if let Err(e) = std::fs::remove_dir_all(session_dir(root, generation))
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("codex session {generation}: cleanup: {e}");
    }
}

/// 기록에 helper 식별값이 있고 그 helper가 없다고 확인되지 않았는가.
fn helper_may_live(root: &Path, generation: &str) -> bool {
    match read_session(root, generation) {
        Ok(Some(session)) => session
            .helper
            .is_some_and(|id| super::claims::liveness(&id) != super::claims::Liveness::Dead),
        Ok(None) => false,
        Err(_) => true,
    }
}

/// helper가 준비·실행 상태라고 기록하지 않았는가. 기록을 읽지 못하면 남아 있다고 본다.
fn helper_stopped(root: &Path, generation: &str) -> bool {
    match read_helper(root, generation) {
        Ok(Some(h)) if matches!(h.phase, HelperPhase::Starting | HelperPhase::Ready) => false,
        Ok(_) => true,
        Err(e) => {
            tracing::warn!("codex session {generation}: helper state unreadable, kept: {e}");
            false
        }
    }
}

/// 세대의 helper가 만드는 socket 디렉터리가 남아 있는가. 기록을 읽지 못하거나 있는지 확인하지
/// 못하면 남아 있다고 본다.
fn helper_socket_dir_left(root: &Path, generation: &str) -> bool {
    match read_session(root, generation) {
        Ok(Some(session)) => session
            .helper_socket_dir
            .is_some_and(|dir| dir.try_exists().unwrap_or(true)),
        Ok(None) => false,
        Err(e) => {
            tracing::warn!("codex session {generation}: session record unreadable, kept: {e}");
            true
        }
    }
}

/// 이전 판의 플러그인이 등록 때 직접 만든 socket 디렉터리를 지운다. helper가 만든 디렉터리는
/// 지우지 않는다.
fn remove_socket_dir(root: &Path, generation: &str) {
    if let Ok(Some(session)) = read_session(root, generation)
        && let Some(dir) = session.socket_dir
        && let Err(e) = std::fs::remove_dir_all(&dir)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("codex session {generation}: socket dir cleanup: {e}");
    }
}

#[cfg(unix)]
fn listen_address(
    dir: &Path,
    generation: &str,
) -> std::io::Result<(String, Option<PathBuf>, Option<PathBuf>)> {
    let in_dir = dir.join("s.sock");
    if in_dir.as_os_str().len() <= SOCKET_PATH_MAX {
        return Ok((format!("unix://{}", in_dir.display()), None, None));
    }
    // 데이터 경로가 길면 사용자 전용 런타임 폴더 아래 세대별 디렉터리를 쓴다. 여기서는 경로만
    // 정한다. 플러그인과 터미널의 helper가 같은 곳을 보도록 절대 경로로 정한다.
    let base = match std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        Some(base) => base,
        None => tasty_plugin_agent_common::prompt_file::resolve_dir(
            std::env::temp_dir(),
            std::env::current_dir,
        )
        .map_err(|refusal| {
            use tasty_plugin_agent_common::prompt_file::PathRefusal;
            std::io::Error::other(match refusal {
                PathRefusal::Unresolved { dir, error } => format!(
                    "socket directory {} is relative and the working directory is unreadable: {error}",
                    dir.display()
                ),
                PathRefusal::NotUtf8 { path } => {
                    format!("socket directory {} is not UTF-8", path.display())
                }
                PathRefusal::Control { path } => {
                    format!("socket directory {path:?} has a control character")
                }
            })
        })?,
    };
    let socket_dir = base.join(format!("tcx-{generation}"));
    let path = socket_dir.join("s.sock");
    if path.as_os_str().len() > SOCKET_PATH_MAX {
        return Err(std::io::Error::other(format!(
            "no socket path shorter than {SOCKET_PATH_MAX} bytes"
        )));
    }
    Ok((format!("unix://{}", path.display()), None, Some(socket_dir)))
}

/// Windows는 unix socket 대신 loopback WebSocket에 capability token을 요구한다. 포트는
/// 서버가 고르고 helper가 실제 포트를 기록한다.
#[cfg(not(unix))]
fn listen_address(
    dir: &Path,
    _gen: &str,
) -> std::io::Result<(String, Option<PathBuf>, Option<PathBuf>)> {
    let token_file = dir.join("token");
    let token = crate::ids::random_hex(32)?;
    if !store::create_claim(&token_file, &token)? {
        return Err(std::io::Error::other("token file already exists"));
    }
    Ok(("ws://127.0.0.1:0".into(), Some(token_file), None))
}

/// 준비된 helper의 서버 endpoint. 준비 전이거나 종료했으면 그 사유를 돌려준다.
pub(crate) fn ready_endpoint(root: &Path, session: &Session) -> Result<Endpoint, String> {
    let helper = match read_helper(root, &session.generation) {
        Ok(Some(h)) => h,
        Ok(None) => return Err("session helper has not started".into()),
        Err(e) => return Err(format!("session helper state unreadable: {e}")),
    };
    if helper.phase != HelperPhase::Ready {
        return Err(format!("session helper is {:?}", helper.phase).to_ascii_lowercase());
    }
    let url = helper.url.unwrap_or_else(|| session.listen.clone());
    parse_endpoint(&url, session.token_file.as_deref())
}

pub(crate) fn parse_endpoint(url: &str, token_file: Option<&Path>) -> Result<Endpoint, String> {
    if let Some(path) = url.strip_prefix("unix://") {
        return Ok(Endpoint::Unix(PathBuf::from(path)));
    }
    if let Some(rest) = url.strip_prefix("ws://127.0.0.1:") {
        let port: u16 = rest
            .parse()
            .map_err(|_| format!("unexpected endpoint {url}"))?;
        let file = token_file.ok_or("websocket endpoint without a token file")?;
        let token = std::fs::read_to_string(file)
            .map_err(|e| format!("token file unreadable: {e}"))?
            .trim()
            .to_string();
        return Ok(Endpoint::Ws { port, token });
    }
    Err(format!("unexpected endpoint {url}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready(root: &Path, s: &Session) {
        store::write_json(
            &helper_file(&session_dir(root, &s.generation)),
            &HelperState {
                phase: HelperPhase::Ready,
                url: Some(s.listen.clone()),
                detail: None,
                resumed: None,
                updated_at_ms: 1,
            },
        )
        .unwrap();
    }

    #[test]
    fn an_index_write_failure_restores_the_previous_surface_and_owner() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let thread = "019f55e7-3dfa-7a00-8000-0123456789ab";
        let old = open_session(root, 7, Some(thread), vec![]).unwrap();
        let path = thread_file(root, thread);
        let result = open_session_with(root, 7, Some(thread), vec![], Opening::default(), &|_| {
            // The old index has already been snapshotted. Force rename to fail after publishing the surface.
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
            true
        });
        assert!(matches!(result, Err(OpenError::Io(_))));
        assert_eq!(
            current_gen(root, 7).unwrap().as_ref(),
            Some(&old.generation)
        );
        assert_eq!(
            super::super::claims::owner(root, thread).unwrap(),
            Some(old.generation)
        );
    }

    #[test]
    fn a_new_generation_replaces_the_surface_and_thread_routes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let thread = "01a12f74-dab9-7a00-8000-0123456789ab";
        let first = open_session(root, 7, Some(thread), vec!["-a".into(), "never".into()]).unwrap();
        assert_eq!(
            current_gen(root, 7).unwrap().as_deref(),
            Some(first.generation.as_str())
        );
        assert_eq!(
            thread_session(root, thread).unwrap().unwrap().generation,
            first.generation
        );
        assert!(
            current_session(root, 7, &first.generation)
                .unwrap()
                .is_some()
        );
        assert!(
            current_session(root, 8, &first.generation)
                .unwrap()
                .is_none()
        );

        let second = open_session(root, 7, Some(thread), vec![]).unwrap();
        assert_ne!(first.generation, second.generation);
        assert!(
            current_session(root, 7, &first.generation)
                .unwrap()
                .is_none(),
            "이전 세대는 무효"
        );
        assert_eq!(
            thread_session(root, thread).unwrap().unwrap().generation,
            second.generation
        );
        // 이전 helper가 시작 기록을 남기지 않았으므로 정리된다.
        assert!(!session_dir(root, &first.generation).exists());

        unbind_thread(root, thread, &first.generation).unwrap();
        assert!(
            thread_session(root, thread).unwrap().is_some(),
            "다른 세대 색인은 유지"
        );
        unbind_thread(root, thread, &second.generation).unwrap();
        assert!(thread_session(root, thread).unwrap().is_none());
    }

    #[test]
    fn a_running_previous_generation_is_not_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let first = open_session(root, 9, None, vec![]).unwrap();
        ready(root, &first);
        open_session(root, 9, None, vec![]).unwrap();
        assert!(session_dir(root, &first.generation).exists());
    }

    #[test]
    fn only_a_ready_helper_yields_an_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let s = open_session(root, 3, None, vec![]).unwrap();
        assert!(
            ready_endpoint(root, &s)
                .unwrap_err()
                .contains("not started")
        );
        store::write_json(
            &helper_file(&session_dir(root, &s.generation)),
            &HelperState {
                phase: HelperPhase::Exited,
                url: None,
                detail: None,
                resumed: None,
                updated_at_ms: 1,
            },
        )
        .unwrap();
        assert!(ready_endpoint(root, &s).unwrap_err().contains("exited"));
        ready(root, &s);
        assert!(ready_endpoint(root, &s).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_long_data_path_names_a_short_socket_dir_without_creating_it() {
        let dir = tempfile::tempdir().unwrap();
        let long = dir.path().join("x".repeat(90));
        let s = open_session(&long, 1, None, vec![]).unwrap();
        let path = s.listen.strip_prefix("unix://").unwrap();
        assert!(path.len() <= SOCKET_PATH_MAX, "{path}");
        let sock_dir = s
            .helper_socket_dir
            .clone()
            .expect("긴 데이터 경로는 별도 socket 디렉터리");
        assert!(sock_dir.is_absolute(), "{}", sock_dir.display());
        assert_eq!(Path::new(path), sock_dir.join("s.sock"));
        assert!(!sock_dir.exists(), "플러그인은 경로만 정한다");
        assert_eq!(s.socket_dir, None);
        assert_eq!(
            read_session(&long, &s.generation).unwrap().unwrap(),
            s,
            "기록에도 같은 경로"
        );
    }

    #[test]
    fn a_short_data_path_keeps_the_socket_in_the_generation_dir() {
        let dir = tempfile::tempdir().unwrap();
        let s = open_session(dir.path(), 1, None, vec![]).unwrap();
        assert_eq!(s.helper_socket_dir, None);
        assert_eq!(s.socket_dir, None);
    }

    /// 끝난 helper의 세대에 socket 디렉터리 기록을 넣는다.
    fn exited_with(root: &Path, mut s: Session, edit: impl FnOnce(&mut Session)) -> Session {
        edit(&mut s);
        write_session(root, &s).unwrap();
        store::write_json(
            &helper_file(&session_dir(root, &s.generation)),
            &HelperState {
                phase: HelperPhase::Exited,
                url: None,
                detail: None,
                resumed: None,
                updated_at_ms: 1,
            },
        )
        .unwrap();
        s
    }

    #[test]
    fn a_generation_whose_helper_socket_dir_is_left_keeps_its_record() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        let sock = dir.path().join("tcx-left");
        let first = open_session(&root, 4, None, vec![]).unwrap();
        let first = exited_with(&root, first, |s| s.helper_socket_dir = Some(sock.clone()));
        std::fs::create_dir(&sock).unwrap();
        std::fs::write(sock.join("s.sock"), "x").unwrap();

        open_session(&root, 4, None, vec![]).unwrap();
        assert!(sock.join("s.sock").exists(), "helper의 디렉터리는 그대로");
        assert_eq!(
            read_session(&root, &first.generation).unwrap(),
            Some(first),
            "세대 기록도 남는다"
        );
    }

    #[test]
    fn a_generation_whose_helper_socket_dir_is_gone_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        let sock = dir.path().join("tcx-gone");
        let first = open_session(&root, 4, None, vec![]).unwrap();
        let first = exited_with(&root, first, |s| s.helper_socket_dir = Some(sock.clone()));

        open_session(&root, 4, None, vec![]).unwrap();
        assert!(!session_dir(&root, &first.generation).exists());
    }

    #[test]
    fn a_record_from_before_helper_owned_socket_dirs_is_removed_with_its_dir() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        let sock = dir.path().join("tcx-old");
        let first = open_session(&root, 4, None, vec![]).unwrap();
        let first = exited_with(&root, first, |s| s.socket_dir = Some(sock.clone()));
        std::fs::create_dir(&sock).unwrap();
        std::fs::write(sock.join("s.sock"), "x").unwrap();
        // 이전 판의 기록에는 새 필드가 없다.
        let file = session_file(&root, &first.generation);
        let mut raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        raw.as_object_mut().unwrap().remove("helper_socket_dir");
        std::fs::write(&file, serde_json::to_vec(&raw).unwrap()).unwrap();
        assert_eq!(
            read_session(&root, &first.generation).unwrap(),
            Some(first.clone())
        );

        open_session(&root, 4, None, vec![]).unwrap();
        assert!(
            !sock.exists(),
            "플러그인이 만든 디렉터리는 플러그인이 지운다"
        );
        assert!(!session_dir(&root, &first.generation).exists());
    }

    #[test]
    fn endpoints_parse_only_tasty_forms() {
        assert_eq!(
            parse_endpoint("unix:///a/s.sock", None),
            Ok(Endpoint::Unix("/a/s.sock".into()))
        );
        assert!(parse_endpoint("ws://10.0.0.1:80", None).is_err());
        assert!(
            parse_endpoint("ws://127.0.0.1:80", None).is_err(),
            "token 파일 필수"
        );
    }
}
