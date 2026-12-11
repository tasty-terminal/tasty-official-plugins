//! 터미널 안에서 실행되는 세션 helper(`tasty-plugin-codex session …`).
//!
//! helper는 그 터미널의 cwd·환경에서 전용 `codex app-server`를 자식 프로세스로 띄우고, 준비를
//! 확인한 뒤 TUI를 `--remote`로 붙인다. TUI가 끝나면 서버를 종료한다. 서버와 TUI의 생명주기를
//! 이 프로세스가 소유하므로 셸 백그라운드 작업이나 PID 문자열을 쓰지 않는다.
//!
//! 서버를 시작하지 못하면 실패로 끝낸다. embedded 서버로 내려가 결과를 받을 수 없는 세션을
//! 정상 실행처럼 보이게 하지 않는다.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use tasty_plugin_sdk::i18n::Translator;

use super::registry::{HelperPhase, HelperState, helper_file};
use crate::store;

/// 서버 준비를 기다리는 최대 시간.
const READY_TIMEOUT: Duration = Duration::from_secs(30);
const READY_POLL: Duration = Duration::from_millis(100);
/// TUI 종료와 받은 신호를 확인하는 간격.
const TUI_POLL: Duration = Duration::from_millis(50);
/// 소유 서버에서 thread를 다시 여는 연결·요청의 기한.
const RESUME_TIMEOUT: Duration = Duration::from_secs(30);
/// 훅 프로세스가 세대를 확인하는 환경변수.
pub(crate) const GEN_ENV: &str = "TASTY_CODEX_GEN";
/// TUI가 WebSocket token을 읽는 환경변수 이름.
const REMOTE_TOKEN_ENV: &str = "TASTY_CODEX_REMOTE_TOKEN";
/// TUI에만 보충하는 Codex의 Herdr 인식 환경변수([`supply_herdr_env`]).
const HERDR_ENV: &str = "HERDR_ENV";

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Args {
    /// helper 줄의 `--account`(`AccountArg` 문자열). 없으면 계정 기능 이전의 복원 줄이다.
    pub account: Option<String>,
    /// 셸 통합 함수가 감싼 실행(`terminal --tasty-shell`). 기본 계정으로 연다.
    pub shell: bool,
    pub resume: Option<String>,
    pub prompt_file: Option<PathBuf>,
    pub tui_args: Vec<String>,
    pub native: Option<super::native_args::NativeArgs>,
}

pub(crate) fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut out = Args::default();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--account" => {
                out.account = Some(account_value(it.next())?);
            }
            "--resume" => {
                let v = it.next().ok_or("missing value after --resume")?;
                if !crate::ids::is_uuid(v) {
                    return Err("--resume needs a thread UUID".into());
                }
                out.resume = Some(v.to_ascii_lowercase());
            }
            "--prompt-file" => {
                out.prompt_file = Some(PathBuf::from(
                    it.next().ok_or("missing value after --prompt-file")?,
                ));
            }
            "--" => {
                out.tui_args = it.by_ref().cloned().collect();
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    super::command::validate_tui_args(&out.tui_args)?;
    Ok(out)
}

/// `--account` 값. 계정 ID 형식이나 `system`만 받는다.
fn account_value(value: Option<&String>) -> Result<String, String> {
    let value = value.ok_or("missing value after --account")?;
    tasty_plugin_agent_common::accounts::AccountArg::parse(value)
        .map(|arg| arg.as_arg().to_string())
        .ok_or_else(|| "--account needs an account id or system".to_string())
}

/// 플러그인이 발급한 세대 등록.
#[derive(Debug)]
pub(crate) struct Opened {
    pub generation: String,
    pub state_dir: PathBuf,
    pub listen: String,
    pub token_file: Option<PathBuf>,
    /// helper가 만들 socket 디렉터리([`SocketDir`]). 세대 디렉터리 안에 socket을 두면 없다.
    pub socket_dir: Option<PathBuf>,
    /// 등록 계정 세대의 Codex 홈(절대 경로). System default 세대에는 없다.
    pub codex_home: Option<PathBuf>,
    /// 등록 계정 세대의 상태 DB 위치(공유 루트, 절대 경로).
    pub sqlite_home: Option<PathBuf>,
}

pub(crate) fn parse_opened(value: &Value) -> Result<Opened, String> {
    let generation = value["gen"]
        .as_str()
        .filter(|g| crate::ids::is_generation(g));
    let state_dir = value["state_dir"]
        .as_str()
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    let listen = value["listen"].as_str();
    // 없거나 null이면 만들 디렉터리가 없다. 값이 있으면 절대 경로여야 한다.
    let socket_dir = match &value["socket_dir"] {
        Value::Null => Some(None),
        other => other
            .as_str()
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .map(Some),
    };
    // 계정 홈은 없거나 절대 경로여야 한다. 다른 값이면 홈을 모른 채 실행하지 않는다.
    let absolute = |key: &str| match &value[key] {
        Value::Null => Some(None),
        other => other
            .as_str()
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .map(Some),
    };
    match (
        generation,
        state_dir,
        listen,
        socket_dir,
        absolute("codex_home"),
        absolute("sqlite_home"),
    ) {
        (
            Some(generation),
            Some(state_dir),
            Some(listen),
            Some(socket_dir),
            Some(codex_home),
            Some(sqlite_home),
        ) => Ok(Opened {
            generation: generation.into(),
            state_dir,
            listen: listen.into(),
            token_file: value["token_file"].as_str().map(PathBuf::from),
            socket_dir,
            codex_home,
            sqlite_home,
        }),
        _ => Err(format!("unexpected session-open response: {value}")),
    }
}

/// Probes and mutations share the terminal-owned instance. An explicit parent home takes
/// precedence over the CLI profile default, even when PATH finds a differently built CLI.
fn host_cli() -> Command {
    let mut cmd = Command::new(if cfg!(windows) { "tasty.exe" } else { "tasty" });
    if let Some(home) = std::env::var_os("TASTY_PARENT_HOME").filter(|h| !h.is_empty()) {
        cmd.env("TASTY_HOME", home);
    }
    cmd
}

/// 같은 인스턴스의 Tasty CLI로 세대를 발급받는다. 터미널이 알려 준 인스턴스 홈만 쓴다.
fn open_via_cli(surface: u32, args: &Args) -> Result<Opened, String> {
    let mut cmd = host_cli();
    cmd.args(["codex", "session-open", "--surface", &surface.to_string()]);
    if let Some(account) = &args.account {
        cmd.args(["--account", account]);
    } else if args.shell {
        cmd.arg("--account-default");
    }
    // System default 세대의 홈 키. 이 helper 환경에서 정한 값이다(공유 루트를 바꾸는 데 쓰지 않는다).
    if let Some(home) = crate::accounts::share::env_system_home() {
        cmd.arg("--system-home");
        cmd.arg(crate::accounts::share::home_key(&home));
    }
    if let Some(thread) = &args.resume {
        cmd.args(["--resume", thread]);
    }
    // 세대가 끝났는지 판정할 helper 식별값.
    let me = super::claims::self_id();
    cmd.args(["--helper-pid", &me.pid.to_string()]);
    if let Some(start) = me.start {
        cmd.args(["--helper-start", &start.to_string()]);
    }
    let tui = serde_json::to_string(&args.tui_args).map_err(|e| e.to_string())?;
    cmd.args(["--tui-args", &tui]);
    if let Some(native) = &args.native {
        cmd.args([
            "--native-args",
            &serde_json::to_string(&native.restore).map_err(|e| e.to_string())?,
        ]);
    }
    let out = cmd
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("tasty CLI: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "tasty codex session-open exited with {}",
            out.status
        ));
    }
    let value: Value =
        serde_json::from_slice(&out.stdout).map_err(|e| format!("session-open output: {e}"))?;
    parse_opened(&value)
}

fn write_state(state_dir: &Path, phase: HelperPhase, url: Option<String>, detail: Option<String>) {
    write_state_resumed(state_dir, phase, url, detail, None);
}

fn write_state_resumed(
    state_dir: &Path,
    phase: HelperPhase,
    url: Option<String>,
    detail: Option<String>,
    resumed: Option<String>,
) {
    let state = HelperState {
        phase,
        url,
        detail,
        resumed,
        updated_at_ms: store::now_ms(),
    };
    if let Err(e) = store::write_json(&helper_file(state_dir), &state) {
        tracing::warn!("codex session helper: state write failed: {e}");
    }
}

/// 정상 종료 요청 뒤 서버가 스스로 끝나기를 기다리는 시간.
const STOP_GRACE: Duration = Duration::from_secs(5);
/// 정리한 서버의 프로세스 그룹이 비기를 기다리는 시간과 확인 간격. 강제 종료 신호를 받은
/// 프로세스가 사라지기까지 잠깐 걸릴 수 있다.
#[cfg(unix)]
const GROUP_GONE_WAIT: Duration = Duration::from_millis(500);
#[cfg(unix)]
const GROUP_GONE_POLL: Duration = Duration::from_millis(10);

/// helper가 만든 socket 디렉터리. 플러그인이 경로를 정하고 helper가 서버를 띄우기 전에 만든다.
///
/// 서버 프로세스 그룹에 남은 프로세스가 없다고 확인됐을 때만 지운다([`SocketDir::settle`]).
/// 확인 없이 놓이면 디렉터리를 남긴다. 이미 있는 경로는 다른 실행의 것일 수 있어 만들기부터
/// 실패하고, 그 디렉터리는 건드리지 않는다.
pub(crate) struct SocketDir {
    path: PathBuf,
}

impl SocketDir {
    fn create(path: &Path) -> std::io::Result<Self> {
        store::private_dir_new(path)?;
        Ok(Self {
            path: path.to_path_buf(),
        })
    }

    /// 서버 수명이 끝난 뒤 부른다. `group_gone`은 [`OwnedServer::group_gone`]의 결과다.
    fn settle(self, group_gone: bool) {
        if !group_gone {
            tracing::warn!(
                "codex session helper: server processes may remain, socket dir kept: {}",
                self.path.display()
            );
            return;
        }
        if let Err(e) = std::fs::remove_dir_all(&self.path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("codex session helper: socket dir cleanup: {e}");
        }
    }
}

/// helper가 띄운 서버 프로세스. npm의 `codex`는 실제 서버를 다시 띄우는 래퍼이고 신호를 한 번만
/// 전달한다. 실제 서버는 첫 SIGTERM에 진행 중인 작업을 기다리며 종료하므로 래퍼만 끝내면 서버가
/// 고아로 남을 수 있다. Unix는 서버를 자기 프로세스 그룹으로 띄워 그룹 전체를 끝내고, Windows는
/// Job Object로 하위 프로세스까지 함께 끝낸다. 그룹을 나누므로 터미널의 Ctrl+C·hangup 신호는
/// 서버에 직접 가지 않는다. helper 자신은 [`main`]에서 그 신호를 기록만 하도록 바꿔 정리 도중
/// 끝나지 않는다. Linux는 helper가 강제 종료되면 서버 래퍼가 종료 신호를 받는다.
struct OwnedServer<'a> {
    child: Child,
    #[cfg(windows)]
    job: Option<tasty_reaper::JobObject>,
    /// 이 값이 놓일 때 [`OwnedServer::group_gone`]의 결과를 적을 자리. 없으면 확인하지 않는다.
    gone: Option<&'a mut bool>,
}

impl Drop for OwnedServer<'_> {
    fn drop(&mut self) {
        if self.gone.is_some() {
            let gone = self.group_gone();
            if let Some(slot) = self.gone.as_deref_mut() {
                *slot = gone;
            }
        }
    }
}

impl<'a> OwnedServer<'a> {
    fn spawn(cmd: Command, gone: Option<&'a mut bool>) -> std::io::Result<Self> {
        #[cfg(unix)]
        let cmd = {
            let mut cmd = cmd;
            std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
            cmd
        };
        let child = tasty_reaper::spawn_bound_to_host(cmd)?;
        #[cfg(windows)]
        let job = match tasty_reaper::JobObject::new().and_then(|job| {
            job.assign_pid(child.id())?;
            Ok(job)
        }) {
            Ok(job) => Some(job),
            Err(e) => {
                tracing::warn!("codex session helper: server job object: {e}");
                None
            }
        };
        Ok(Self {
            child,
            #[cfg(windows)]
            job,
            gone,
        })
    }

    /// 서버의 프로세스 그룹에 남은 프로세스가 없는가. 서버는 자기 그룹의 대표로 뜨므로 그룹 id는
    /// 직접 자식의 pid다. 그 그룹에 신호 없이 검사만 보내 "그런 프로세스 없음"이 돌아올 때만
    /// 비었다고 본다. 직접 자식의 종료 상태는 근거가 아니다: 직접 자식이 래퍼면 실제 서버가 같은
    /// 그룹에 남아 있을 수 있다. 정리 직후에는 프로세스가 사라지는 중일 수 있어
    /// [`GROUP_GONE_WAIT`] 안에서 다시 본다. 그룹을 스스로 떠난 자손은 이 확인에 잡히지 않는다.
    #[cfg(unix)]
    fn group_gone(&self) -> bool {
        let group = rustix::process::Pid::from_child(&self.child);
        let deadline = Instant::now() + GROUP_GONE_WAIT;
        loop {
            if rustix::process::test_kill_process_group(group) == Err(rustix::io::Errno::SRCH) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(GROUP_GONE_POLL);
        }
    }

    /// socket 디렉터리는 Unix에서만 쓰므로 다른 OS에서는 확인하지 않는다.
    #[cfg(not(unix))]
    fn group_gone(&self) -> bool {
        false
    }

    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    /// 서버를 정리한다. 이미 끝났으면 상태만 회수한다.
    fn stop(&mut self) {
        #[cfg(windows)]
        if let Some(job) = &self.job
            && let Err(e) = job.terminate()
        {
            tracing::warn!("codex session helper: server job terminate: {e}");
        }
        if let Err(e) = tasty_reaper::terminate_process_group(&mut self.child, STOP_GRACE) {
            tracing::warn!("codex session helper: server stop: {e}");
        }
    }
}

/// 서버 준비 판정. Some(url)이면 준비됐다.
pub(crate) type ReadyProbe<'a> = Box<dyn FnMut(&Path) -> Option<String> + 'a>;

#[derive(Debug, PartialEq)]
pub(crate) enum LifecycleError {
    /// 서버를 시작하지 못했거나 준비 전에 끝났다. TUI는 시작하지 않았다.
    Server(String),
    /// TUI를 실행하지 못했다.
    Tui(String),
    /// 서버 준비 전에 Ctrl+C·hangup·종료 요청을 받았다. 서버를 정리했고 TUI는 시작하지 않았다.
    Interrupted,
    /// 준비된 서버에서 thread를 다시 열지 못했거나 요청한 정책이 적용되지 않았다. 서버를
    /// 정리했고 TUI는 시작하지 않았다.
    Resume(String),
}

/// 서버 준비 뒤 TUI 전에 마친 작업.
#[derive(Default)]
pub(crate) struct Prepared {
    /// 서버가 다시 연 thread.
    pub resumed: Option<String>,
    /// TUI가 끝날 때까지 그 thread를 구독하는 연결의 읽기 스레드. 서버가 끝나면 함께 끝난다.
    pub hold: Option<std::thread::JoinHandle<()>>,
    pub relay: Option<super::relay::Relay>,
}

/// socket 디렉터리가 없는 [`run_lifecycle_owning`].
#[cfg(all(test, unix))]
pub(crate) fn run_lifecycle_with(
    state_dir: &Path,
    server: Command,
    ready: ReadyProbe<'_>,
    ready_timeout: Duration,
    prepare: impl FnOnce(&str) -> Result<Prepared, String>,
    make_tui: impl FnOnce(&str) -> Command,
) -> Result<ExitStatus, LifecycleError> {
    run_lifecycle_owning(
        state_dir,
        None,
        server,
        ready,
        ready_timeout,
        prepare,
        make_tui,
    )
}

/// 준비 뒤 단계가 없는 [`run_lifecycle_with`].
#[cfg(all(test, unix))]
pub(crate) fn run_lifecycle(
    state_dir: &Path,
    server: Command,
    ready: ReadyProbe<'_>,
    ready_timeout: Duration,
    make_tui: impl FnOnce(&str) -> Command,
) -> Result<ExitStatus, LifecycleError> {
    run_lifecycle_with(
        state_dir,
        server,
        ready,
        ready_timeout,
        |_| Ok(Prepared::default()),
        make_tui,
    )
}

/// 서버 시작 → 준비 확인 → 준비 뒤 단계(`prepare`) → TUI 실행 → 서버 종료. TUI의 종료 상태를
/// 돌려준다. `prepare`가 실패하거나 그 사이 신호를 받으면 서버를 정리하고 `failed`를 기록한 뒤
/// TUI를 시작하지 않는다. `ready`는 `prepare`가 끝난 뒤 기록한다.
///
/// [`tasty_reaper::defer_termination_signals`]를 설치한 프로세스에서는 받은 신호를 단계별로
/// 처리한다. 준비 전에는 어떤 신호든 시작을 취소한다. TUI 실행 중에는 Ctrl+C를 TUI에 맡기고,
/// hangup·종료 요청은 TUI에 한 번 전달한 뒤 [`STOP_GRACE`] 안에 끝나지 않으면 강제로 끝낸다.
/// TUI가 끝난 뒤의 신호는 무시하고 서버 정리를 마친다.
///
/// `socket_dir`이 있으면 서버를 띄우기 전에 그 디렉터리를 만들고([`SocketDir`]), 어느 길로 끝나든
/// 서버 프로세스 그룹이 빈 것을 확인한 뒤에만 지운다. 만들지 못하면 서버를 시작하지 못한 것과
/// 같은 실패다.
pub(crate) fn run_lifecycle_owning(
    state_dir: &Path,
    socket_dir: Option<&Path>,
    server: Command,
    ready: ReadyProbe<'_>,
    ready_timeout: Duration,
    prepare: impl FnOnce(&str) -> Result<Prepared, String>,
    make_tui: impl FnOnce(&str) -> Command,
) -> Result<ExitStatus, LifecycleError> {
    write_state(state_dir, HelperPhase::Starting, None, None);
    let socket = match socket_dir.map(SocketDir::create).transpose() {
        Ok(socket) => socket,
        Err(e) => {
            let detail = format!("socket directory: {e}");
            write_state(state_dir, HelperPhase::Failed, None, Some(detail.clone()));
            return Err(LifecycleError::Server(detail));
        }
    };
    // 서버를 띄우지 못하면 그룹이 없다. 띄운 뒤에는 서버 값이 놓일 때 확인한 결과로 바뀐다.
    // Unix는 늘 확인한다: 그룹이 빈 것을 확인한 세대만 끝났다고 표시한다(thread claim 이전 근거).
    let mut group_gone = true;
    let result = serve(
        state_dir,
        server,
        ready,
        ready_timeout,
        prepare,
        make_tui,
        (cfg!(unix) || socket.is_some()).then_some(&mut group_gone),
    );
    if let Some(socket) = socket {
        socket.settle(group_gone);
    }
    if cfg!(unix) && group_gone {
        mark_server_gone(state_dir);
    }
    result
}

/// 서버 프로세스 그룹이 빈 것을 확인했다는 표지. 쓰지 못하면 그 세대는 끝났다고 증명되지 않는다.
fn mark_server_gone(state_dir: &Path) {
    let path = state_dir.join(super::claims::SERVER_GONE_FILE);
    if let Err(e) = std::fs::write(&path, b"") {
        tracing::warn!("codex session helper: {}: {e}", path.display());
    }
}

/// [`run_lifecycle_owning`]의 서버·TUI 수명. `group_gone`이 있으면 띄운 서버의 프로세스 그룹이
/// 비었는지를 끝날 때 거기에 적는다.
fn serve(
    state_dir: &Path,
    mut server: Command,
    mut ready: ReadyProbe<'_>,
    ready_timeout: Duration,
    prepare: impl FnOnce(&str) -> Result<Prepared, String>,
    make_tui: impl FnOnce(&str) -> Command,
    group_gone: Option<&mut bool>,
) -> Result<ExitStatus, LifecycleError> {
    let log_path = state_dir.join("server.log");
    let fail = |detail: String| {
        write_state(state_dir, HelperPhase::Failed, None, Some(detail.clone()));
        LifecycleError::Server(detail)
    };
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| fail(format!("server log: {e}")))?;
    let log_err = log
        .try_clone()
        .map_err(|e| fail(format!("server log: {e}")))?;
    server.stdin(Stdio::null()).stdout(log).stderr(log_err);
    let mut child = OwnedServer::spawn(server, group_gone)
        .map_err(|e| fail(format!("codex app-server could not start: {e}")))?;
    let deadline = Instant::now() + ready_timeout;
    let url = loop {
        if tasty_reaper::take_deferred_signals().any() {
            child.stop();
            write_state(
                state_dir,
                HelperPhase::Failed,
                None,
                Some("interrupted before the server was ready".into()),
            );
            return Err(LifecycleError::Interrupted);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                return Err(fail(format!(
                    "codex app-server exited before it was ready ({status})"
                )));
            }
            Ok(None) => {}
            Err(e) => {
                child.stop();
                return Err(fail(format!("codex app-server status: {e}")));
            }
        }
        if let Some(url) = ready(&log_path) {
            break url;
        }
        if Instant::now() >= deadline {
            child.stop();
            return Err(fail(format!(
                "codex app-server was not ready within {}s",
                ready_timeout.as_secs()
            )));
        }
        std::thread::sleep(READY_POLL);
    };
    let prepared = match prepare(&url) {
        Ok(p) => p,
        Err(detail) => {
            child.stop();
            write_state(state_dir, HelperPhase::Failed, None, Some(detail.clone()));
            tasty_reaper::take_deferred_signals();
            return Err(LifecycleError::Resume(detail));
        }
    };
    if tasty_reaper::take_deferred_signals().any() {
        child.stop();
        write_state(
            state_dir,
            HelperPhase::Failed,
            None,
            Some("interrupted before the server was ready".into()),
        );
        return Err(LifecycleError::Interrupted);
    }
    write_state_resumed(
        state_dir,
        HelperPhase::Ready,
        Some(url.clone()),
        None,
        prepared.resumed,
    );
    let tui_url = prepared
        .relay
        .as_ref()
        .map_or(url.as_str(), |relay| relay.url.as_str());
    let status = make_tui(tui_url).spawn().and_then(wait_tui);
    write_state(state_dir, HelperPhase::Exited, Some(url), None);
    child.stop();
    // 서버가 끝나 연결이 닫히면 읽기 스레드도 끝난다. 기다리지 않는다.
    drop(prepared.hold);
    // 정리 중에 받은 신호는 이미 처리를 마쳤으므로 버린다.
    tasty_reaper::take_deferred_signals();
    status.map_err(|e| LifecycleError::Tui(e.to_string()))
}

/// TUI가 끝나기를 기다린다. Ctrl+C는 같은 전경 그룹의 TUI가 직접 받으므로 helper는 무시한다.
/// hangup·종료 요청은 TUI(npm 래퍼면 래퍼가 실제 TUI에 전달한다)에 한 번 보내고, 기한 안에
/// 끝나지 않으면 강제로 끝낸다.
fn wait_tui(mut tui: Child) -> std::io::Result<ExitStatus> {
    let mut forwarded: Option<Instant> = None;
    loop {
        if let Some(status) = tui.try_wait()? {
            return Ok(status);
        }
        match forwarded {
            None => {
                if tasty_reaper::take_deferred_signals().forward_termination(&mut tui)? {
                    forwarded = Some(Instant::now());
                }
            }
            Some(at) if at.elapsed() >= STOP_GRACE => {
                if let Err(e) = tui.kill() {
                    tracing::warn!("codex session helper: tui kill: {e}");
                }
                return tui.wait();
            }
            Some(_) => {}
        }
        std::thread::sleep(TUI_POLL);
    }
}

#[cfg(unix)]
fn unix_ready(listen: &str) -> ReadyProbe<'_> {
    let path = listen.strip_prefix("unix://").map(PathBuf::from);
    Box::new(move |_log| {
        let path = path.as_ref()?;
        std::os::unix::net::UnixStream::connect(path)
            .ok()
            .map(|_| format!("unix://{}", path.display()))
    })
}

/// 서버 로그의 `listening on: ws://127.0.0.1:<port>` 줄에서 실제 포트를 읽는다.
pub(crate) fn listening_port(log: &str) -> Option<u16> {
    log.lines().find_map(|line| {
        let rest = line.split("listening on: ws://127.0.0.1:").nth(1)?;
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    })
}

fn ws_ready() -> ReadyProbe<'static> {
    Box::new(|log| {
        let text = std::fs::read_to_string(log).ok()?;
        let port = listening_port(&text)?;
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(500))
            .ok()
            .map(|_| format!("ws://127.0.0.1:{port}"))
    })
}

#[cfg(test)]
pub(crate) fn server_command(opened: &Opened) -> Command {
    server_command_with(opened, Command::new("codex"))
}

fn server_command_with(opened: &Opened, mut cmd: Command) -> Command {
    cmd.args(["app-server", "--listen", &opened.listen]);
    if let Some(token_file) = &opened.token_file {
        cmd.args(["--ws-auth", "capability-token", "--ws-token-file"]);
        cmd.arg(token_file);
    }
    cmd.env(GEN_ENV, &opened.generation);
    cmd
}

#[cfg(test)]
pub(crate) fn tui_command(
    url: &str,
    token: Option<&str>,
    args: &Args,
    prompt: Option<&str>,
) -> Command {
    tui_command_with(url, token, args, prompt, Command::new("codex"))
}

fn tui_command_with(
    url: &str,
    token: Option<&str>,
    args: &Args,
    prompt: Option<&str>,
    mut cmd: Command,
) -> Command {
    if args.resume.is_some() {
        cmd.arg("resume");
    }
    cmd.args(["--remote", url]);
    let settings = super::command::ResumeSettings::from_tui_args(&args.tui_args);
    let token = token.or_else(|| {
        (args.resume.is_none() && (settings.model.is_some() || settings.effort.is_some()))
            .then_some("")
    });
    if let Some(token) = token {
        cmd.args(["--remote-auth-token-env", REMOTE_TOKEN_ENV]);
        cmd.env(REMOTE_TOKEN_ENV, token);
    }
    cmd.args(["-c", "check_for_update_on_startup=false"]);
    if args.resume.is_some() {
        // 재개 TUI는 정책 재정의를 받지 않는다. 정책·모델은 prepare_resume이 서버에 적용했다.
        cmd.args(super::command::resume_tui_args(&args.tui_args));
    } else {
        cmd.args(&args.tui_args);
    }
    if let Some(thread) = &args.resume {
        cmd.arg(thread);
    }
    if let Some(p) = prompt.filter(|p| !p.is_empty()) {
        // `--` 뒤에 두어야 `-`로 시작하는 텍스트나 서브커맨드 이름도 프롬프트로 읽힌다.
        cmd.args(["--", p]);
    }
    cmd
}

fn translator() -> Translator {
    let lang_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("lang")))
        .unwrap_or_default();
    translator_from(&lang_dir, |name| std::env::var_os(name))
}

/// helper는 터미널 셸의 자식이라 plugin env(`TASTY_PLUGIN_ID` 등)를 받지 못해
/// `Translator::from_plugin_env`를 쓸 수 없다. 번역 층은 그 함수와 같게 맞춘다.
fn translator_from(lang_dir: &Path, env: impl Fn(&str) -> Option<OsString>) -> Translator {
    let locale = helper_locale(&env);
    // 터미널 셸의 값은 host의 TASTY_HOME 그대로라 상대 경로일 수 있다. helper의 cwd 기준으로
    // 해석하면 host가 아니라 작업 폴더의 파일을 읽으므로 값이 없는 것처럼 다룬다.
    let user_lang_dir = env("TASTY_PARENT_HOME")
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .map(|root| root.join("lang"));
    Translator::load_with_overrides(
        lang_dir,
        &locale,
        crate::PLUGIN_ID,
        user_lang_dir.as_deref(),
    )
}

/// host가 `general.language`에서 확정해 터미널 셸까지 물려준 언어. OS 로케일(`LANG`)은 설정과
/// 다를 수 있어 보지 않는다. 값이 없으면 SDK·host-plugin과 같이 `en`이다.
fn helper_locale(env: &impl Fn(&str) -> Option<OsString>) -> String {
    env("TASTY_LOCALE")
        .and_then(|code| code.into_string().ok())
        .filter(|code| !code.is_empty())
        .unwrap_or_else(|| "en".to_string())
}

/// `session` 모드의 진입점. 프로세스 종료 코드를 돌려준다.
pub(crate) fn main(args: &[String]) -> i32 {
    entry(args, false)
}

pub(crate) fn terminal_main(args: &[String]) -> i32 {
    entry(args, true)
}

fn entry(raw: &[String], native: bool) -> i32 {
    let tr = translator();
    let report = |key: &str, detail: &str| {
        tracing::error!("{}", tr.t_replace(key, "{detail}", detail));
    };
    let args = match entry_args(raw, native, &report) {
        Ok(a) => a,
        Err(code) => return code,
    };
    // 시작부터 설치해야 서버를 띄운 뒤 도착한 신호가 helper만 끝내고 서버를 남기지 않는다.
    if let Err(e) = tasty_reaper::defer_termination_signals() {
        tracing::warn!("codex session helper: terminal signals: {e}");
    }
    let Some(surface) = std::env::var("TASTY_SURFACE_ID")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
    else {
        report("codex.session.not_in_tasty", "TASTY_SURFACE_ID");
        return 2;
    };
    let prompt = match read_prompt(&args, &report) {
        Ok(prompt) => prompt,
        Err(code) => return code,
    };
    if let Err(code) = wait_for_host(&report) {
        return code;
    }
    let opened = match open_via_cli(surface, &args) {
        Ok(o) => o,
        Err(e) => {
            report("codex.session.open_failed", &e);
            return 1;
        }
    };
    let execution = match super::codex_execution() {
        Ok(execution) => execution,
        Err(e) => {
            write_state(
                &opened.state_dir,
                HelperPhase::Failed,
                None,
                Some(e.to_string()),
            );
            report("codex.session.server_failed", &e.to_string());
            return 1;
        }
    };
    let token = match &opened.token_file {
        Some(f) => match std::fs::read_to_string(f) {
            Ok(t) => Some(t.trim().to_string()),
            Err(e) => {
                report("codex.session.server_failed", &format!("token file: {e}"));
                return 1;
            }
        },
        None => None,
    };
    #[cfg(unix)]
    let probe = if opened.token_file.is_none() {
        unix_ready(&opened.listen)
    } else {
        ws_ready()
    };
    #[cfg(not(unix))]
    let probe = ws_ready();
    let relay_token = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
    let home = HomeEnv::of(&opened, std::env::var_os("CODEX_HOME").as_deref());
    let commands = SessionCommands {
        execution: &execution,
        opened: &opened,
        home: &home,
        args: &args,
        token: token.as_deref(),
        prompt: prompt.as_deref(),
    };
    let result = run_lifecycle_owning(
        &opened.state_dir,
        opened.socket_dir.as_deref(),
        commands.server(),
        probe,
        READY_TIMEOUT,
        |url| {
            if args.native.is_none() {
                let mut prepared = prepare_resume(url, opened.token_file.as_deref(), &args)?;
                let settings = super::command::ResumeSettings::from_tui_args(&args.tui_args);
                if args.resume.is_none() && (settings.model.is_some() || settings.effort.is_some())
                {
                    let endpoint =
                        super::registry::parse_endpoint(url, opened.token_file.as_deref())?;
                    let relay = super::relay::Relay::start(
                        endpoint,
                        settings,
                        std::sync::Arc::new(|_| Ok(())),
                    )
                    .map_err(|e| e.to_string())?;
                    *relay_token.lock().map_err(|_| "relay token poisoned")? =
                        Some(relay.token.clone());
                    prepared.relay = Some(relay);
                }
                return Ok(prepared);
            }
            let endpoint = super::registry::parse_endpoint(url, opened.token_file.as_deref())?;
            let generation = opened.generation.clone();
            let bind = std::sync::Arc::new(move |reply: &Value| {
                register_native_thread(surface, &generation, reply)
            });
            let relay = super::relay::Relay::start(
                endpoint,
                super::command::ResumeSettings::from_tui_args(&args.tui_args),
                bind,
            )
            .map_err(|e| e.to_string())?;
            *relay_token.lock().map_err(|_| "relay token poisoned")? = Some(relay.token.clone());
            Ok(Prepared {
                relay: Some(relay),
                ..Prepared::default()
            })
        },
        |url| commands.tui(url, &relay_token),
    );
    exit_code(result, &report)
}

/// [`entry`]가 전용 서버와 TUI에 넘기는 명령. 시험도 이 조립을 그대로 부른다.
struct SessionCommands<'a> {
    execution: &'a tasty_utils::execution::ExecutionContext,
    opened: &'a Opened,
    home: &'a HomeEnv,
    args: &'a Args,
    token: Option<&'a str>,
    prompt: Option<&'a str>,
}

impl SessionCommands<'_> {
    /// 전용 app-server. 환경은 helper 것을 물려주고 [`HomeEnv`]만 이 명령에 지정한다.
    fn server(&self) -> Command {
        let mut cmd = server_command_with(self.opened, self.execution.command());
        self.home.apply(&mut cmd);
        cmd
    }

    /// `terminal`(native)·`session` 두 갈래의 TUI. 두 갈래가 합쳐진 뒤 [`supply_herdr_env`]를 한
    /// 번 적용한다.
    fn tui(&self, url: &str, relay_token: &std::sync::Mutex<Option<String>>) -> Command {
        let mut cmd = match &self.args.native {
            Some(native) => {
                let mut cmd = self.execution.command();
                cmd.args(["--remote", url, "--remote-auth-token-env", REMOTE_TOKEN_ENV]);
                cmd.args(&native.tui);
                cmd
            }
            None => tui_command_with(
                url,
                self.token,
                self.args,
                self.prompt,
                self.execution.command(),
            ),
        };
        set_relay_auth(&mut cmd, relay_token);
        supply_herdr_env(&mut cmd);
        self.home.apply(&mut cmd);
        cmd
    }
}

/// 서버·TUI의 Codex 홈 환경. 프로세스 환경(`set_var`)은 바꾸지 않고 각 `Command`에만 준다.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct HomeEnv {
    pub codex_home: Option<PathBuf>,
    pub sqlite_home: Option<PathBuf>,
}

impl HomeEnv {
    /// 등록 계정이면 응답의 홈. System default는 상속 그대로이되, 상대 `CODEX_HOME`은 helper cwd
    /// 기준 절대 경로로 준다(도구 자식이 다른 cwd에서 부른 CLI도 같은 홈을 보게 한다).
    pub(crate) fn of(opened: &Opened, env_codex_home: Option<&std::ffi::OsStr>) -> HomeEnv {
        if let Some(home) = &opened.codex_home {
            return HomeEnv {
                codex_home: Some(home.clone()),
                sqlite_home: opened.sqlite_home.clone(),
            };
        }
        let relative = env_codex_home
            .filter(|v| !v.is_empty())
            .map(Path::new)
            .filter(|p| !p.is_absolute());
        HomeEnv {
            codex_home: relative.and_then(|p| std::path::absolute(p).ok()),
            sqlite_home: None,
        }
    }

    fn apply(&self, cmd: &mut Command) {
        if let Some(home) = &self.codex_home {
            cmd.env("CODEX_HOME", home);
        }
        if let Some(home) = &self.sqlite_home {
            cmd.env("CODEX_SQLITE_HOME", home);
        }
    }
}

/// [`SessionCommands::tui`]가 native 갈래에서 조립하는 TUI 인자. PATH에 `codex`가 있어야 한다.
#[cfg(test)]
pub(crate) fn native_tui_args(url: &str, native: super::native_args::NativeArgs) -> Vec<String> {
    let execution = tasty_utils::execution::ExecutionContext::capture("codex").expect("codex");
    let opened = Opened {
        generation: "0123456789abcdef".into(),
        state_dir: PathBuf::new(),
        listen: String::new(),
        token_file: None,
        socket_dir: None,
        codex_home: None,
        sqlite_home: None,
    };
    let args = Args {
        native: Some(native),
        ..Args::default()
    };
    let commands = SessionCommands {
        execution: &execution,
        opened: &opened,
        home: &HomeEnv::default(),
        args: &args,
        token: None,
        prompt: None,
    };
    commands
        .tui(url, &std::sync::Mutex::new(None))
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

/// Codex는 `HERDR_ENV=1`이면 네이티브 복사가 성공해도 OSC 52 터미널 전달을 함께 시도한다. 그래야
/// Tasty가 복사를 보고 토스트·원격 attach 전달을 한다. helper 환경에 이 변수가 없을 때만 TUI에
/// `1`을 준다. 정의된 값은 빈 값이나 UTF-8이 아닌 값도 상속으로 그대로 둔다.
fn supply_herdr_env(cmd: &mut Command) {
    if std::env::var_os(HERDR_ENV).is_none() {
        cmd.env(HERDR_ENV, "1");
    }
}

static RELAY_TOKEN_POISON_REPORTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn set_relay_auth(cmd: &mut Command, relay_token: &std::sync::Mutex<Option<String>>) {
    // prepare는 완성한 String을 Some으로 한 번 대입한다. 부분 토큰이나 여러 필드의
    // 중간 상태가 없으므로 저장된 값을 복구해 전달한다. 진단에는 토큰 값을 넣지 않는다.
    let token = tasty_utils::poison::recover_mutex(
        relay_token.lock(),
        "codex relay auth slot",
        &RELAY_TOKEN_POISON_REPORTED,
    );
    if let Some(token) = token.as_ref() {
        cmd.env(REMOTE_TOKEN_ENV, token);
    }
}

/// 진입점의 인자. 실행을 끝내야 하면 종료 코드를 돌려준다. 해석할 수 없는 native 인자는 Tasty
/// 세션 복원 없이 native Codex 로 넘긴다.
fn entry_args(raw: &[String], native: bool, report: &dyn Fn(&str, &str)) -> Result<Args, i32> {
    let parsed = if native {
        // helper 고유 옵션은 맨 앞에서만 읽는다. 플러그인이 쓴 복원 줄만 `--account`를, 셸 통합
        // 함수만 `--tasty-shell`을 둔다. 그 뒤는 모두 사용자 인자다(사용자가 친 `--account`도).
        let (account, shell, raw) = match raw {
            [flag, rest @ ..] if flag == "--tasty-shell" => (None, true, rest),
            [flag, value, rest @ ..] if flag == "--account" => match account_value(Some(value)) {
                Ok(account) => (Some(account), false, rest),
                Err(e) => {
                    report("codex.session.bad_args", &e);
                    return Err(2);
                }
            },
            _ => (None, false, raw),
        };
        match super::native_args::parse(raw) {
            Ok(Some(native)) => Ok(Args {
                account,
                shell,
                tui_args: native.policy.clone(),
                native: Some(native),
                ..Args::default()
            }),
            Ok(None) => return Err(native_passthrough(raw)),
            Err(error) => {
                tracing::warn!("{error}; running native Codex without Tasty session restoration");
                return Err(native_passthrough(raw));
            }
        }
    } else {
        parse_args(raw)
    };
    parsed.map_err(|e| {
        report("codex.session.bad_args", &e);
        2
    })
}

/// 프롬프트 파일을 읽고 지운다. 읽지 못하면 종료 코드를 돌려준다.
fn read_prompt(args: &Args, report: &dyn Fn(&str, &str)) -> Result<Option<String>, i32> {
    let Some(file) = &args.prompt_file else {
        return Ok(None);
    };
    let text = std::fs::read_to_string(file);
    if let Err(e) = std::fs::remove_file(file) {
        tracing::warn!("codex session helper: prompt file cleanup: {e}");
    }
    match text {
        Ok(t) => Ok(Some(t)),
        Err(e) => {
            report("codex.session.bad_args", &format!("prompt file: {e}"));
            Err(2)
        }
    }
}

/// Tasty IPC 가 준비될 때까지 기다린다. 취소됐거나 실패하면 종료 코드를 돌려준다.
fn wait_for_host(report: &dyn Fn(&str, &str)) -> Result<(), i32> {
    // Selected terminals are restored before boot starts the IPC listener. Only the read-only
    // readiness query is retried; session-open still runs once after a successful response.
    match super::readiness::wait(host_cli, READY_TIMEOUT, || {
        tasty_reaper::take_deferred_signals().any()
    }) {
        Ok(()) => Ok(()),
        Err(super::readiness::Error::Cancelled) => Err(130),
        Err(super::readiness::Error::Failed(detail)) => {
            report("codex.session.open_failed", &detail);
            Err(1)
        }
    }
}

/// 수명 주기 결과를 프로세스 종료 코드로 바꾼다.
fn exit_code(result: Result<ExitStatus, LifecycleError>, report: &dyn Fn(&str, &str)) -> i32 {
    match result {
        Ok(status) => status.code().unwrap_or(1),
        Err(LifecycleError::Server(detail)) => {
            report("codex.session.server_failed", &detail);
            1
        }
        Err(LifecycleError::Tui(detail)) => {
            report("codex.session.tui_failed", &detail);
            1
        }
        // 사용자가 취소했으므로 오류로 알리지 않는다. 128+SIGINT 관례를 따른다.
        Err(LifecycleError::Interrupted) => 130,
        Err(LifecycleError::Resume(detail)) => {
            report("codex.session.resume_failed", &detail);
            1
        }
    }
}

/// 재개할 thread가 있으면 소유 서버에서 요청한 정책·모델로 다시 열고 응답으로 확인한다. 그 연결은
/// TUI가 끝날 때까지 thread를 구독한다. TUI는 재개 때 정책 없이 `thread/resume`을 보내는데, 서버는
/// 구독자가 없는 idle thread에 다른 인자로 들어온 재개를 cold 재시작으로 처리해 helper가 적용한
/// 정책을 버린다. 구독자가 있으면 로드된 thread에 붙는다.
fn prepare_resume(url: &str, token_file: Option<&Path>, args: &Args) -> Result<Prepared, String> {
    let Some(thread) = &args.resume else {
        return Ok(Prepared::default());
    };
    let settings = super::command::ResumeSettings::from_tui_args(&args.tui_args);
    let endpoint = super::registry::parse_endpoint(url, token_file)?;
    let mut client = crate::rpc::Client::connect(&endpoint, RESUME_TIMEOUT)
        .map_err(|e| format!("connect to the owned server: {e}"))?;
    let reply = client
        .call("thread/resume", settings.params(thread))
        .map_err(|e| format!("thread/resume {thread}: {e}"))?;
    settings.verify(&reply)?;
    let hold = client
        .hold()
        .map_err(|e| format!("keep the thread subscribed: {e}"))?;
    Ok(Prepared {
        resumed: Some(thread.clone()),
        hold: Some(hold),
        relay: None,
    })
}

fn native_passthrough(args: &[String]) -> i32 {
    let result: std::io::Result<ExitStatus> = super::codex_execution().and_then(|execution| {
        let mut command = execution.command();
        command.args(args);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            Err(command.exec())
        }
        #[cfg(not(unix))]
        {
            command.status()
        }
    });
    match result {
        Ok(status) => status.code().unwrap_or(1),
        Err(error) => {
            tracing::error!("Codex launch failed: {error}");
            1
        }
    }
}

fn register_native_thread(surface: u32, generation: &str, reply: &Value) -> Result<(), String> {
    let thread = reply["thread"]["id"]
        .as_str()
        .filter(|id| crate::ids::is_uuid(id))
        .ok_or("server returned no thread UUID")?;
    let payload = serde_json::json!({"session_id":thread,"model":reply["model"]});
    let mut cmd = host_cli();
    cmd.args([
        "codex",
        "session-bind",
        "--surface",
        &surface.to_string(),
        "--gen",
        generation,
    ]);
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| e.to_string())?;
    let written = if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        stdin.write_all(payload.to_string().as_bytes())
    } else {
        Err(std::io::Error::other("registration stdin unavailable"))
    };
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    written.map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("Tasty session registration failed: {}", out.status));
    }
    let result: Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
    if result.get("ignored").is_some() || result["host_call_failures"].as_u64() != Some(0) {
        return Err(format!(
            "Tasty did not register the selected conversation: {result}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poisoned_relay_token_still_reaches_the_native_tui_environment() {
        let relay_token = std::sync::Mutex::new(Some("fixture-capability".to_owned()));
        let poisoned = std::panic::catch_unwind(|| {
            let _held = relay_token.lock().unwrap();
            panic!("poison auth slot");
        });
        assert!(poisoned.is_err());
        assert!(relay_token.is_poisoned());
        let mut cmd = Command::new("unused-test-command");
        set_relay_auth(&mut cmd, &relay_token);
        assert!(cmd.get_envs().any(|(k, v)| k == REMOTE_TOKEN_ENV
            && v.is_some_and(|v| v == "fixture-capability")), "auth environment must survive poison");
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn env_of<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        }
    }

    #[test]
    fn helper_language_follows_the_setting_not_the_shell() {
        for (setting, shell, expected) in [
            ("en", "ko_KR.UTF-8", "en"),
            ("ja", "en_US.UTF-8", "ja"),
            ("ko", "ja_JP.UTF-8", "ko"),
            // 하이픈이 든 내장 코드도 값을 바꾸지 않고 번역기까지 전달한다.
            ("zh-Hans", "en_US.UTF-8", "zh-Hans"),
        ] {
            let vars = [("TASTY_LOCALE", setting), ("LANG", shell)];
            assert_eq!(helper_locale(&env_of(&vars)), expected, "{vars:?}");
        }
    }

    #[test]
    fn without_a_setting_the_helper_uses_english_whatever_the_shell_says() {
        for shell in [
            "ko_KR.UTF-8",
            "ja_JP.UTF-8",
            "zh_CN.UTF-8",
            "zh_TW.UTF-8",
            "zh_HK.UTF-8",
            "zh-Hant",
        ] {
            let unset = [("LANG", shell)];
            assert_eq!(helper_locale(&env_of(&unset)), "en", "{unset:?}");
            let blank = [("TASTY_LOCALE", ""), ("LANG", shell)];
            assert_eq!(helper_locale(&env_of(&blank)), "en", "{blank:?}");
        }
    }

    /// 설치본 카탈로그. 값은 어느 파일에서 왔는지만 구별한다.
    fn lang_fixture(root: &Path) -> PathBuf {
        let lang = root.join("installed");
        std::fs::create_dir_all(&lang).unwrap();
        for code in ["en", "ko", "ja", "zh-Hans"] {
            std::fs::write(
                lang.join(format!("{code}.toml")),
                format!("[codex.session]\nbad_args = \"installed {code}\"\n"),
            )
            .unwrap();
        }
        lang
    }

    #[test]
    fn the_translator_reads_the_catalog_of_the_setting() {
        const KEY: &str = "codex.session.bad_args";
        let dir = tempfile::tempdir().unwrap();
        let lang = lang_fixture(dir.path());
        for (setting, shell, expected) in [
            ("en", "ko_KR.UTF-8", "installed en"),
            ("ja", "en_US.UTF-8", "installed ja"),
            ("zh-Hans", "en_US.UTF-8", "installed zh-Hans"),
        ] {
            let vars = [("TASTY_LOCALE", setting), ("LANG", shell)];
            assert_eq!(
                translator_from(&lang, env_of(&vars)).t(KEY),
                expected,
                "{vars:?}"
            );
        }
        let unset = [("LANG", "zh_TW.UTF-8")];
        assert_eq!(
            translator_from(&lang, env_of(&unset)).t(KEY),
            "installed en"
        );
    }

    /// cwd는 프로세스 전역이므로 시험 실행 파일을 그 폴더에서 다시 띄워 확인한다.
    #[test]
    fn a_relative_parent_home_never_reads_files_under_the_working_directory() {
        const NAME: &str = "session::helper::tests::a_relative_parent_home_never_reads_files_under_the_working_directory";
        const CHILD_ENV: &str = "TASTY_TEST_HELPER_RELATIVE_HOME_LANG";
        const KEY: &str = "codex.session.bad_args";
        let plugin_id = crate::PLUGIN_ID;
        let rel = format!("rel/lang/plugins/{plugin_id}/ja.toml");
        let blank = format!("lang/plugins/{plugin_id}/ja.toml");
        if let Some(lang) = std::env::var_os(CHILD_ENV) {
            for (home, file) in [("rel", &rel), ("", &blank)] {
                assert!(Path::new(file).is_file(), "{file}가 cwd 아래에 있어야 한다");
                let vars = [("TASTY_LOCALE", "ja"), ("TASTY_PARENT_HOME", home)];
                assert_eq!(
                    translator_from(Path::new(&lang), env_of(&vars)).t(KEY),
                    "installed ja",
                    "{vars:?}"
                );
            }
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let lang = lang_fixture(dir.path());
        let cwd = dir.path().join("cwd");
        for file in [&rel, &blank] {
            let file = cwd.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "[codex.session]\nbad_args = \"from cwd\"\n").unwrap();
        }
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME])
            .current_dir(&cwd)
            .env(CHILD_ENV, &lang)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{stdout}");
        assert!(
            stdout.contains("1 passed"),
            "자식이 시험을 실행하지 않았다: {stdout}"
        );
    }

    /// 내장 언어의 사용자 override와 언어팩의 플러그인 번역을 `from_plugin_env`처럼 읽는다.
    #[test]
    fn the_translator_applies_the_user_files_of_the_parent_home() {
        const KEY: &str = "codex.session.bad_args";
        let dir = tempfile::tempdir().unwrap();
        let lang = lang_fixture(dir.path());
        let home = dir.path().join("home");
        let plugin_id = crate::PLUGIN_ID;
        let builtin = home.join(format!("lang/plugins/{plugin_id}/ja.toml"));
        let pack = home.join(format!("lang/fr/plugins/{plugin_id}.toml"));
        for (file, value) in [(&builtin, "user ja"), (&pack, "pack fr")] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, format!("[codex.session]\nbad_args = \"{value}\"\n")).unwrap();
        }
        let home = home.to_str().unwrap();
        for (setting, expected) in [("ja", "user ja"), ("fr", "pack fr"), ("ko", "installed ko")] {
            let vars = [("TASTY_LOCALE", setting), ("TASTY_PARENT_HOME", home)];
            assert_eq!(
                translator_from(&lang, env_of(&vars)).t(KEY),
                expected,
                "{vars:?}"
            );
        }
        let no_home = [("TASTY_LOCALE", "ja")];
        assert_eq!(
            translator_from(&lang, env_of(&no_home)).t(KEY),
            "installed ja",
            "부모 홈이 없으면 사용자 파일을 읽지 않는다"
        );
    }

    #[test]
    fn arguments_accept_only_a_thread_a_prompt_file_and_policy() {
        let a = parse_args(&s(&[
            "--resume",
            "01A12F74-DAB9-7A00-8000-0123456789AB",
            "--prompt-file",
            "/tmp/p",
            "--",
            "-a",
            "never",
        ]))
        .unwrap();
        assert_eq!(
            a.resume.as_deref(),
            Some("01a12f74-dab9-7a00-8000-0123456789ab")
        );
        assert_eq!(a.tui_args, s(&["-a", "never"]));
        assert!(parse_args(&s(&["--resume", "x"])).is_err());
        assert!(parse_args(&s(&["--", "-c", "x"])).is_err());
        assert!(parse_args(&s(&["--surface", "1"])).is_err());
    }

    #[test]
    fn the_tui_attaches_to_the_owned_endpoint_with_the_policy_and_thread() {
        let args = parse_args(&s(&[
            "--resume",
            "01a12f74-dab9-7a00-8000-0123456789ab",
            "--",
            "-a",
            "never",
            "-s",
            "read-only",
        ]))
        .unwrap();
        let cmd = tui_command("unix:///x/s.sock", None, &args, Some("go"));
        let argv: Vec<_> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            argv,
            s(&[
                "resume",
                "--remote",
                "unix:///x/s.sock",
                "-c",
                "check_for_update_on_startup=false",
                "01a12f74-dab9-7a00-8000-0123456789ab",
                "--",
                "go"
            ]),
            "재개 TUI에는 정책 재정의를 넘기지 않는다(0.154 remote resume이 거부한다)"
        );
        let fresh = parse_args(&s(&["--", "-a", "never", "-s", "read-only"])).unwrap();
        let argv: Vec<_> = tui_command("unix:///x/s.sock", None, &fresh, None)
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(
            argv.ends_with(&s(&["-a", "never", "-s", "read-only"])),
            "새 세션은 정책을 TUI 인자로 적용한다: {argv:?}"
        );
        assert!(
            !argv.iter().any(|a| a.contains("bypass-hook-trust")),
            "훅 검토를 우회하지 않는다"
        );
        let ws = tui_command("ws://127.0.0.1:5", Some("t"), &Args::default(), None);
        let argv: Vec<_> = ws
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(
            argv.windows(2)
                .any(|w| w == ["--remote-auth-token-env", REMOTE_TOKEN_ENV])
        );
        assert!(
            !argv.iter().any(|a| a == "t"),
            "token은 인자로 넘기지 않는다"
        );
    }

    fn argv_of(cmd: &Command) -> Vec<String> {
        cmd.get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    /// 새 세션 프롬프트는 `--` 바로 뒤의 마지막 인자다. 근거: codex-cli 0.167.1에서 `--` 없이
    /// 넘긴 `-x`·`--task x`는 파싱 거절, `--help`는 도움말, `doctor`·`resume`은 서브커맨드로
    /// 읽혔고, `--` 뒤에서는 모두 프롬프트로 파싱됐다. 모델·effort가 있는
    /// argv도 같다.
    #[test]
    fn a_new_tui_passes_the_prompt_after_the_separator() {
        let fixed = s(&[
            "--remote",
            "ws://127.0.0.1:1",
            "-c",
            "check_for_update_on_startup=false",
        ]);
        let args = parse_args(&[]).unwrap();
        for prompt in [
            "-x", "--task x", "--help", "doctor", "resume", "--", "fix\n",
        ] {
            let argv = argv_of(&tui_command("ws://127.0.0.1:1", None, &args, Some(prompt)));
            let mut want = fixed.clone();
            want.extend(s(&["--", prompt]));
            assert_eq!(argv, want, "prompt {prompt:?}");
        }
        assert_eq!(
            argv_of(&tui_command("ws://127.0.0.1:1", None, &args, Some(""))),
            fixed,
            "빈 프롬프트에는 구분자도 붙지 않는다"
        );

        let policy = parse_args(&s(&["--", "-a", "never"])).unwrap();
        let mut want = fixed.clone();
        want.extend(s(&["-a", "never", "--", "-x"]));
        assert_eq!(
            argv_of(&tui_command("ws://127.0.0.1:1", None, &policy, Some("-x"))),
            want,
            "정책 인자는 구분자 앞에 온다"
        );

        let model = parse_args(&s(&[
            "--",
            "-a",
            "never",
            "-m",
            "gpt-5.1-codex",
            "-c",
            "model_reasoning_effort=high",
        ]))
        .unwrap();
        assert_eq!(
            argv_of(&tui_command("ws://127.0.0.1:1", None, &model, Some("-x"))),
            s(&[
                "--remote",
                "ws://127.0.0.1:1",
                "--remote-auth-token-env",
                REMOTE_TOKEN_ENV,
                "-c",
                "check_for_update_on_startup=false",
                "-a",
                "never",
                "-m",
                "gpt-5.1-codex",
                "-c",
                "model_reasoning_effort=high",
                "--",
                "-x"
            ]),
            "토큰 옵션·모델·effort도 구분자 앞에 온다"
        );
    }

    /// 프롬프트 파일의 원문이 바이트 그대로 `--` 뒤의 마지막 인자가 된다.
    #[test]
    fn the_prompt_file_text_reaches_the_tui_argv_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("prompt");
        let text = "-x doctor\n둘째 줄\n";
        // 읽는 쪽이 지우는 것을 보는 시험이라 쓴 값은 파일을 넘기고 놓는다.
        tasty_plugin_agent_common::prompt_file::PromptFile::create(&file, text)
            .unwrap()
            .hand_over();
        let args = parse_args(&s(&["--prompt-file", file.to_str().unwrap()])).unwrap();
        let prompt = read_prompt(&args, &|_, _| {}).unwrap();
        assert_eq!(prompt.as_deref(), Some(text));
        assert!(!file.exists(), "읽은 프롬프트 파일은 지운다");
        let argv = argv_of(&tui_command(
            "ws://127.0.0.1:1",
            None,
            &args,
            prompt.as_deref(),
        ));
        assert_eq!(argv.last().unwrap().as_bytes(), text.as_bytes());
        assert_eq!(argv[argv.len() - 2], "--");
    }

    /// 정책 인자가 없으면 새 세션 TUI 인자는 접속과 업데이트 확인 끄기뿐이다.
    #[test]
    fn a_new_tui_without_a_policy_gets_only_the_fixed_arguments() {
        let args = parse_args(&[]).unwrap();
        let argv: Vec<_> = tui_command("ws://127.0.0.1:1", None, &args, None)
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            argv,
            s(&[
                "--remote",
                "ws://127.0.0.1:1",
                "-c",
                "check_for_update_on_startup=false"
            ])
        );
    }

    /// 새 세션 TUI 인자 전체: 접속·업데이트 확인 끄기 뒤에 명시한 승인 정책만 붙는다.
    #[test]
    fn a_new_tui_gets_the_explicit_approval_after_the_fixed_arguments() {
        for value in ["on-request", "never"] {
            let args = parse_args(&s(&["--", "-a", value])).unwrap();
            let argv: Vec<_> = tui_command("ws://127.0.0.1:1", None, &args, None)
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                argv,
                s(&[
                    "--remote",
                    "ws://127.0.0.1:1",
                    "-c",
                    "check_for_update_on_startup=false",
                    "-a",
                    value
                ])
            );
        }
    }

    #[test]
    fn the_server_carries_the_generation_and_websocket_auth() {
        let opened = Opened {
            generation: "0123456789abcdef".into(),
            state_dir: "/x".into(),
            listen: "ws://127.0.0.1:0".into(),
            token_file: Some("/x/token".into()),
            socket_dir: None,
            codex_home: None,
            sqlite_home: None,
        };
        let cmd = server_command(&opened);
        let argv: Vec<_> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            argv,
            s(&[
                "app-server",
                "--listen",
                "ws://127.0.0.1:0",
                "--ws-auth",
                "capability-token",
                "--ws-token-file",
                "/x/token"
            ])
        );
        assert!(
            cmd.get_envs()
                .any(|(k, v)| k == GEN_ENV && v == Some(std::ffi::OsStr::new("0123456789abcdef")))
        );
    }

    /// 시험 실행 파일을 다시 띄운 자식이 운영 조립([`SessionCommands`])과 [`native_passthrough`]로
    /// 가짜 `codex`를 실행하고, 부모가 각 실행이 받은 `HERDR_ENV`를 바이트로 비교한다. 환경은 부모가
    /// 자식 `Command`에만 정하므로 프로세스 전역 환경을 바꾸지 않는다. 가짜 `codex`는 마지막 인자를
    /// 이름으로 `HERDR_ENV`와 관계없는 변수 하나를 함께 기록한다.
    #[cfg(unix)]
    #[test]
    fn only_the_tui_gets_herdr_env_and_only_when_it_is_unset() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        use std::os::unix::fs::PermissionsExt;
        const NAME: &str =
            "session::helper::tests::only_the_tui_gets_herdr_env_and_only_when_it_is_unset";
        const CHILD_ENV: &str = "TASTY_TEST_HERDR_CHILD";
        const PEER: &str = "TASTY_TEST_HERDR_PEER";
        if let Some(dir) = std::env::var_os(CHILD_ENV) {
            let dir = PathBuf::from(dir);
            let execution = tasty_utils::execution::ExecutionContext::capture("codex").unwrap();
            let opened = Opened {
                generation: "0123456789abcdef".into(),
                state_dir: dir.clone(),
                listen: "server".into(),
                token_file: None,
                socket_dir: None,
                codex_home: None,
                sqlite_home: None,
            };
            let native = Args {
                native: super::super::native_args::parse(&s(&["tui-native"])).unwrap(),
                ..Args::default()
            };
            assert!(native.native.is_some());
            let session = Args::default();
            let relay_token = std::sync::Mutex::new(None);
            let home = HomeEnv::default();
            let [native, session] = [&native, &session].map(|args| SessionCommands {
                execution: &execution,
                opened: &opened,
                home: &home,
                args,
                token: None,
                prompt: Some("tui-session"),
            });
            for mut cmd in [
                session.server(),
                native.tui("unix:///x/s.sock", &relay_token),
                session.tui("unix:///x/s.sock", &relay_token),
            ] {
                let status = cmd.status().unwrap();
                assert!(status.success(), "{cmd:?}: {status}");
            }
            // Unix는 exec로 이 프로세스를 대체한다. 돌아오면 실행하지 못한 것이다.
            let code = native_passthrough(&s(&["passthrough"]));
            panic!("passthrough returned {code}");
        }
        let cases: [Option<&[u8]>; 6] = [
            None,
            Some(b"1"),
            Some(b"0"),
            Some(b""),
            Some(b"yes"),
            Some(b"\xff"),
        ];
        for value in cases {
            let dir = tempfile::tempdir().unwrap();
            let bin = dir.path().join("bin");
            std::fs::create_dir(&bin).unwrap();
            let codex = bin.join("codex");
            let out = dir.path().join("out");
            std::fs::create_dir(&out).unwrap();
            std::fs::write(
                &codex,
                format!(
                    "#!/bin/sh\nfor last; do :; done\nf={out}/\"$last\"\n\
                     if [ -n \"${{HERDR_ENV+x}}\" ]; then printf 'set:%s' \"$HERDR_ENV\" > \"$f.herdr\"; \
                     else printf unset > \"$f.herdr\"; fi\n\
                     printf '%s' \"${{{PEER}-unset}}\" > \"$f.peer\"\n",
                    out = super::super::command::sh_quote(&out.to_string_lossy()),
                ),
            )
            .unwrap();
            std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
            let mut path = std::ffi::OsString::from(&bin);
            path.push(":");
            path.push(std::env::var_os("PATH").unwrap_or_default());
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", NAME])
                .env(CHILD_ENV, dir.path())
                .env(PEER, "peer")
                .env("PATH", path);
            match value {
                Some(v) => child.env(HERDR_ENV, std::ffi::OsStr::from_bytes(v)),
                None => child.env_remove(HERDR_ENV),
            };
            let output = child.output().unwrap();
            assert!(output.status.success(), "{value:?}: {output:?}");
            let supplied = match value {
                Some(v) => [b"set:".as_slice(), v].concat(),
                None => b"set:1".to_vec(),
            };
            let inherited = match value {
                Some(v) => [b"set:".as_slice(), v].concat(),
                None => b"unset".to_vec(),
            };
            for (name, expected) in [
                ("tui-native", &supplied),
                ("tui-session", &supplied),
                ("server", &inherited),
                ("passthrough", &inherited),
            ] {
                let herdr = std::fs::read(out.join(format!("{name}.herdr")))
                    .unwrap_or_else(|e| panic!("{value:?} {name}: {e}: {output:?}"));
                assert_eq!(
                    OsString::from_vec(herdr),
                    OsString::from_vec(expected.clone()),
                    "{value:?} {name}"
                );
                let peer = std::fs::read(out.join(format!("{name}.peer"))).unwrap();
                assert_eq!(peer, b"peer", "{value:?} {name}: 관계없는 변수도 그대로");
            }
        }
    }

    #[test]
    fn the_listening_port_is_read_from_the_observed_banner() {
        let log = "codex app-server (WebSockets)\n  listening on: ws://127.0.0.1:44949\n  readyz: http://127.0.0.1:44949/readyz\n";
        assert_eq!(listening_port(log), Some(44949));
        assert_eq!(listening_port("nothing"), None);
    }

    #[test]
    fn a_session_open_response_must_name_an_absolute_private_state() {
        // 절대 경로 형식은 OS마다 다르다(Windows 는 드라이브가 필요하다).
        let dir = tempfile::tempdir().unwrap();
        let abs = dir.path().to_string_lossy();
        let ok =
            serde_json::json!({"gen":"0123456789abcdef","state_dir":abs,"listen":"unix:///a/s"});
        assert!(parse_opened(&ok).is_ok());
        let rel = serde_json::json!({"gen":"0123456789abcdef","state_dir":"a","listen":"x"});
        assert!(parse_opened(&rel).is_err());
        let generation = serde_json::json!({"gen":"../x","state_dir":abs,"listen":"x"});
        assert!(parse_opened(&generation).is_err());
    }

    #[test]
    fn a_session_open_response_names_the_socket_dir_only_as_an_absolute_path() {
        let dir = tempfile::tempdir().unwrap();
        let abs = dir.path().to_string_lossy();
        let with = |socket_dir: Value| {
            serde_json::json!({
                "gen": "0123456789abcdef", "state_dir": abs, "listen": "unix:///a/s",
                "socket_dir": socket_dir,
            })
        };
        assert_eq!(
            parse_opened(&with(Value::from(&*abs))).unwrap().socket_dir,
            Some(dir.path().to_path_buf())
        );
        assert_eq!(parse_opened(&with(Value::Null)).unwrap().socket_dir, None);
        let absent =
            serde_json::json!({"gen":"0123456789abcdef","state_dir":abs,"listen":"unix:///a/s"});
        assert_eq!(parse_opened(&absent).unwrap().socket_dir, None);
        assert!(parse_opened(&with(Value::from("tcx-relative"))).is_err());
        assert!(parse_opened(&with(Value::from(7))).is_err());
    }

    #[cfg(unix)]
    fn phase(dir: &Path) -> HelperPhase {
        store::read_json::<HelperState>(&helper_file(dir))
            .unwrap()
            .unwrap()
            .phase
    }

    #[cfg(unix)]
    #[test]
    fn the_server_lives_exactly_as_long_as_the_tui() {
        let dir = tempfile::tempdir().unwrap();
        let mut server = Command::new("sleep");
        server.arg("30");
        let marker = dir.path().join("tui-saw-ready");
        let state = dir.path().to_path_buf();
        let status = run_lifecycle(
            dir.path(),
            server,
            Box::new(|_| Some("unix:///owned".into())),
            Duration::from_secs(5),
            |url| {
                assert_eq!(url, "unix:///owned");
                assert_eq!(phase(&state), HelperPhase::Ready);
                std::fs::write(&marker, "1").unwrap();
                let mut tui = Command::new("sh");
                tui.args(["-c", "exit 3"]);
                tui
            },
        )
        .unwrap();
        assert_eq!(status.code(), Some(3), "TUI 종료 코드를 그대로 돌려준다");
        assert!(marker.exists());
        assert_eq!(phase(dir.path()), HelperPhase::Exited);
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_dir_is_private_while_the_server_runs_and_removed_after_its_group_is_gone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("tcx-owned");
        // 래퍼가 실제 서버를 같은 그룹의 자식으로 띄운 꼴.
        let mut server = Command::new("sh");
        server.args(["-c", "sleep 30 & wait"]);
        let seen = sock.clone();
        let status = run_lifecycle_owning(
            dir.path(),
            Some(&sock),
            server,
            Box::new(|_| Some("unix:///owned".into())),
            Duration::from_secs(5),
            |_| Ok(Prepared::default()),
            move |_| {
                let mode = std::fs::metadata(&seen).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o700);
                std::fs::write(seen.join("s.sock"), "x").unwrap();
                let mut tui = Command::new("sh");
                tui.args(["-c", "exit 0"]);
                tui
            },
        )
        .unwrap();
        assert!(status.success());
        assert!(!sock.exists(), "그룹이 비면 안의 파일과 함께 지운다");
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_dir_is_removed_when_the_server_fails_to_start() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("tcx-failed");
        let mut server = Command::new("sh");
        server.args(["-c", "exit 4"]);
        let err = run_lifecycle_owning(
            dir.path(),
            Some(&sock),
            server,
            Box::new(|_| None),
            Duration::from_secs(5),
            |_| Ok(Prepared::default()),
            |_| unreachable!("TUI must not start"),
        )
        .unwrap_err();
        assert!(matches!(err, LifecycleError::Server(_)), "{err:?}");
        assert_eq!(phase(dir.path()), HelperPhase::Failed);
        assert!(!sock.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_dir_stays_while_the_server_group_still_has_a_process() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("tcx-kept");
        let pid_file = dir.path().join("left.pid");
        // 직접 자식은 같은 그룹에 자손을 남기고 바로 끝난다.
        let mut server = Command::new("sh");
        server.args(["-c", "sleep 20 & echo $! > \"$0\""]);
        server.arg(&pid_file);
        let err = run_lifecycle_owning(
            dir.path(),
            Some(&sock),
            server,
            Box::new(|_| None),
            Duration::from_secs(5),
            |_| Ok(Prepared::default()),
            |_| unreachable!("TUI must not start"),
        )
        .unwrap_err();
        let left = std::fs::read_to_string(&pid_file).unwrap();
        let kept = sock.is_dir();
        let killed = Command::new("kill").arg(left.trim()).status().unwrap();
        assert!(matches!(err, LifecycleError::Server(_)), "{err:?}");
        assert!(killed.success(), "남은 자손이 살아 있었다");
        assert!(kept, "직접 자식이 끝났어도 그룹에 프로세스가 있으면 남긴다");
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_dir_that_already_exists_is_neither_used_nor_removed() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("tcx-theirs");
        std::fs::create_dir(&sock).unwrap();
        std::fs::write(sock.join("theirs"), "x").unwrap();
        let started = dir.path().join("server-started");
        let mut server = Command::new("sh");
        server.args(["-c", "echo 1 > \"$0\""]);
        server.arg(&started);
        let err = run_lifecycle_owning(
            dir.path(),
            Some(&sock),
            server,
            Box::new(|_| Some("unix:///owned".into())),
            Duration::from_secs(5),
            |_| Ok(Prepared::default()),
            |_| unreachable!("TUI must not start"),
        )
        .unwrap_err();
        assert!(
            matches!(&err, LifecycleError::Server(d) if d.starts_with("socket directory: ")),
            "{err:?}"
        );
        assert_eq!(phase(dir.path()), HelperPhase::Failed);
        assert!(!started.exists(), "서버를 띄우지 않는다");
        assert!(sock.join("theirs").exists(), "남의 디렉터리는 그대로");
    }

    #[cfg(unix)]
    #[test]
    fn a_server_that_never_gets_ready_fails_without_starting_the_tui() {
        let dir = tempfile::tempdir().unwrap();
        let mut server = Command::new("sh");
        server.args(["-c", "echo boom >&2; exit 4"]);
        let err = run_lifecycle(
            dir.path(),
            server,
            Box::new(|_| None),
            Duration::from_secs(5),
            |_| panic!("준비되지 않은 서버에 TUI를 붙이면 안 된다"),
        )
        .unwrap_err();
        assert!(
            matches!(err, LifecycleError::Server(ref d) if d.contains("exited")),
            "{err:?}"
        );
        assert_eq!(phase(dir.path()), HelperPhase::Failed);
        assert!(
            std::fs::read_to_string(dir.path().join("server.log"))
                .unwrap()
                .contains("boom")
        );

        let mut slow = Command::new("sleep");
        slow.arg("30");
        let started = Instant::now();
        let err = run_lifecycle(
            dir.path(),
            slow,
            Box::new(|_| None),
            Duration::from_millis(300),
            |_| panic!("시간 초과 뒤에도 TUI를 시작하면 안 된다"),
        )
        .unwrap_err();
        assert!(
            matches!(err, LifecycleError::Server(ref d) if d.contains("not ready")),
            "{err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "소유한 서버를 정리하고 돌아온다"
        );
    }

    /// 재개 준비(정책 적용)가 실패하면 서버를 정리하고 `failed`를 남기며 TUI를 띄우지 않는다.
    #[cfg(unix)]
    #[test]
    fn a_failed_resume_cleans_up_the_server_without_starting_the_tui() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("server.pid");
        let mut server = Command::new("sh");
        server.args(["-c", "echo $$ > \"$0\"; exec sleep 30"]);
        server.arg(&pid_file);
        let written = pid_file.clone();
        let err = run_lifecycle_with(
            dir.path(),
            server,
            // 서버가 pid를 기록한 뒤에 준비된 것으로 본다.
            Box::new(move |_| {
                std::fs::read_to_string(&written)
                    .ok()
                    .filter(|p| p.ends_with('\n'))
                    .map(|_| "unix:///owned".into())
            }),
            Duration::from_secs(5),
            |_| Err("the server kept approval policy on-request, requested never".into()),
            |_| panic!("재개를 확인하지 못했는데 TUI를 시작하면 안 된다"),
        )
        .unwrap_err();
        assert!(
            matches!(err, LifecycleError::Resume(ref d) if d.contains("approval policy")),
            "{err:?}"
        );
        let state = store::read_json::<HelperState>(&helper_file(dir.path()))
            .unwrap()
            .unwrap();
        assert_eq!(state.phase, HelperPhase::Failed);
        assert!(state.detail.unwrap_or_default().contains("approval policy"));
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        assert!(
            !Path::new(&format!("/proc/{}", pid.trim())).exists(),
            "소유 서버가 남으면 안 된다"
        );
    }

    /// 재개를 확인한 thread는 `ready`와 함께 기록되고, TUI가 끝나면 `exited`가 된다.
    #[cfg(unix)]
    #[test]
    fn a_confirmed_resume_is_recorded_with_ready() {
        let dir = tempfile::tempdir().unwrap();
        let mut server = Command::new("sleep");
        server.arg("30");
        let state_dir = dir.path().to_path_buf();
        let status = run_lifecycle_with(
            dir.path(),
            server,
            Box::new(|_| Some("unix:///owned".into())),
            Duration::from_secs(5),
            |url| {
                assert_eq!(url, "unix:///owned");
                assert_eq!(
                    phase(&state_dir),
                    HelperPhase::Starting,
                    "준비 확인 전에는 ready가 아니다"
                );
                Ok(Prepared {
                    resumed: Some("019f55e7-3dfa-7a00-8000-0123456789ab".into()),
                    hold: None,
                    relay: None,
                })
            },
            |_| {
                let state = store::read_json::<HelperState>(&helper_file(&state_dir))
                    .unwrap()
                    .unwrap();
                assert_eq!(state.phase, HelperPhase::Ready);
                assert_eq!(
                    state.resumed.as_deref(),
                    Some("019f55e7-3dfa-7a00-8000-0123456789ab")
                );
                let mut tui = Command::new("sh");
                tui.args(["-c", "exit 0"]);
                tui
            },
        )
        .unwrap();
        assert_eq!(status.code(), Some(0));
        assert_eq!(phase(dir.path()), HelperPhase::Exited);
    }

    /// npm `codex`처럼 실제 서버를 자식으로 띄우고 신호를 전달하는 래퍼를 흉내 낸다. 정리 뒤
    /// 실제 서버 역할의 손자 프로세스도 남지 않아야 한다.
    #[cfg(target_os = "linux")]
    #[test]
    fn stopping_a_wrapper_also_ends_the_server_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("inner.pid");
        let mut server = Command::new("sh");
        server.args([
            "-c",
            "trap 'kill -TERM $c; wait $c; exit 0' TERM; sleep 300 & c=$!; echo $c > \"$1\"; wait $c",
            "wrapper",
        ]);
        server.arg(&pid_file);
        let pid_probe = pid_file.clone();
        run_lifecycle(
            dir.path(),
            server,
            Box::new(move |_| {
                std::fs::read_to_string(&pid_probe)
                    .ok()
                    .filter(|p| p.ends_with('\n'))
                    .map(|_| "unix:///owned".into())
            }),
            Duration::from_secs(5),
            |_| {
                let mut tui = Command::new("sh");
                tui.args(["-c", "exit 0"]);
                tui
            },
        )
        .unwrap();
        let inner = std::fs::read_to_string(&pid_file).unwrap();
        let proc_dir = std::path::PathBuf::from(format!("/proc/{}", inner.trim()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while proc_dir.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !proc_dir.exists(),
            "래퍼가 띄운 서버 {} 가 남았다",
            inner.trim()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_codex_binary_is_a_server_failure() {
        let dir = tempfile::tempdir().unwrap();
        let server = Command::new(dir.path().join("no-such-codex"));
        let err = run_lifecycle(
            dir.path(),
            server,
            Box::new(|_| None),
            Duration::from_secs(1),
            |_| panic!("no tui"),
        )
        .unwrap_err();
        assert!(matches!(err, LifecycleError::Server(_)));
        assert_eq!(phase(dir.path()), HelperPhase::Failed);
    }

    /// 실제 codex app-server를 helper와 같은 명령으로 띄우고, 플러그인의 RPC 클라이언트가 소유
    /// 전송로(unix 소켓, token을 요구하는 loopback WebSocket)로 대기열에 참조를 넣는지 확인한다.
    /// 모델 호출은 하지 않는다. 사용자 설정을 건드리지 않도록 격리된 CODEX_HOME을 받는다.
    #[cfg(unix)]
    #[test]
    #[ignore = "실제 codex CLI가 필요하다. TASTY_CODEX_REAL_HOME에 격리된 CODEX_HOME을 준다"]
    fn the_real_app_server_accepts_a_reference_over_owned_transports() {
        use crate::rpc::{Client, Endpoint, RpcError, queue_add, thread_loaded};
        let home = std::env::var_os("TASTY_CODEX_REAL_HOME").expect("TASTY_CODEX_REAL_HOME");
        let dir = tempfile::tempdir().unwrap();
        let mut checked = 0;
        for websocket in [false, true] {
            let token = crate::ids::random_hex(32).unwrap();
            let token_file = dir.path().join(format!("token-{websocket}"));
            std::fs::write(&token_file, &token).unwrap();
            let opened = Opened {
                generation: "0123456789abcdef".into(),
                state_dir: dir.path().into(),
                listen: if websocket {
                    "ws://127.0.0.1:0".into()
                } else {
                    format!("unix://{}/s.sock", dir.path().display())
                },
                token_file: websocket.then(|| token_file.clone()),
                socket_dir: None,
                codex_home: None,
                sqlite_home: None,
            };
            let log_path = dir.path().join(format!("server-{websocket}.log"));
            let log = std::fs::File::create(&log_path).unwrap();
            let mut cmd = server_command(&opened);
            cmd.env("CODEX_HOME", &home)
                .stdin(Stdio::null())
                .stdout(log.try_clone().unwrap())
                .stderr(log);
            let mut server = OwnedServer::spawn(cmd, None).unwrap();
            let mut probe = if websocket {
                ws_ready()
            } else {
                unix_ready(&opened.listen)
            };
            let deadline = Instant::now() + Duration::from_secs(30);
            let url = loop {
                if let Some(url) = probe(&log_path) {
                    break url;
                }
                assert!(
                    Instant::now() < deadline,
                    "not ready: {}",
                    std::fs::read_to_string(&log_path).unwrap()
                );
                std::thread::sleep(READY_POLL);
            };
            let endpoint =
                super::super::registry::parse_endpoint(&url, opened.token_file.as_deref()).unwrap();
            if let Endpoint::Ws { port, .. } = &endpoint {
                let wrong = Endpoint::Ws {
                    port: *port,
                    token: "0".repeat(64),
                };
                assert!(
                    matches!(
                        Client::connect(&wrong, Duration::from_secs(5)),
                        Err(RpcError::NotSent(_))
                    ),
                    "틀린 token은 연결되지 않아야 한다"
                );
            }
            let mut client = Client::connect(&endpoint, Duration::from_secs(10)).unwrap();
            let started = client
                .call("thread/start", serde_json::json!({ "cwd": dir.path() }))
                .unwrap();
            let thread = started["thread"]["id"].as_str().unwrap().to_string();
            assert!(thread_loaded(&mut client, &thread).unwrap());
            let text =
                crate::delivery::send::reference_text("codex", "turn_ended", &"a".repeat(32));
            let submission = queue_add(&mut client, &thread, &text, "tasty-real-probe").unwrap();
            assert!(submission.is_some(), "대기열 수락 ID가 있어야 한다");
            client.close();
            server.stop();
            tracing::info!("PASS {url}: thread {thread}, submission {submission:?}");
            checked += 1;
        }
        assert_eq!(checked, 2);
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "helper_signal_tests.rs"]
mod signal_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "helper_resume_tests.rs"]
mod resume_tests;

#[cfg(test)]
mod account_tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "0123456789abcdef0123456789abcdef";
    const THREAD: &str = "019f55e7-3dfa-7a00-8000-0123456789ab";

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|a| a.to_string()).collect()
    }

    fn opened(codex_home: Option<&str>, sqlite_home: Option<&str>) -> Opened {
        Opened {
            generation: "0123456789abcdef".into(),
            state_dir: "/x".into(),
            listen: "ws://127.0.0.1:0".into(),
            token_file: None,
            socket_dir: None,
            codex_home: codex_home.map(PathBuf::from),
            sqlite_home: sqlite_home.map(PathBuf::from),
        }
    }

    fn env_of(cmd: &Command, key: &str) -> Option<Option<OsString>> {
        cmd.get_envs()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.map(|v| v.to_os_string()))
    }

    #[test]
    fn the_session_line_takes_an_account_id_or_system() {
        assert_eq!(
            parse_args(&s(&["--account", ID, "--resume", THREAD]))
                .unwrap()
                .account
                .as_deref(),
            Some(ID)
        );
        assert_eq!(
            parse_args(&s(&["--account", "system"]))
                .unwrap()
                .account
                .as_deref(),
            Some("system")
        );
        assert_eq!(parse_args(&[]).unwrap().account, None);
        for bad in [
            &["--account"][..],
            &["--account", "Bob"],
            &["--account", ""],
        ] {
            assert!(parse_args(&s(bad)).is_err(), "{bad:?}");
        }
    }

    /// `terminal` 갈래는 맨 앞의 `--account`만 helper 옵션으로 읽는다.
    #[test]
    fn the_terminal_line_reads_the_account_only_in_front() {
        let quiet = |_: &str, _: &str| {};
        let args = entry_args(&s(&["--account", ID, "resume", THREAD]), true, &quiet).unwrap();
        assert_eq!(args.account.as_deref(), Some(ID));
        assert!(args.native.is_some());
        let args = entry_args(&s(&["resume", THREAD]), true, &quiet).unwrap();
        assert_eq!(args.account, None);
        assert_eq!(
            entry_args(&s(&["--account", "Bob", "resume", THREAD]), true, &quiet).unwrap_err(),
            2
        );
    }

    /// 셸 표지 뒤의 `--account`는 사용자 인자다. helper 옵션으로 읽지 않는다.
    #[test]
    fn the_shell_marker_leaves_every_later_argument_to_codex() {
        let quiet = |_: &str, _: &str| {};
        let args = entry_args(&s(&["--tasty-shell", "resume", THREAD]), true, &quiet).unwrap();
        assert!(args.shell);
        assert_eq!(args.account, None);
        // 셸 표지 뒤의 값은 helper 옵션 해석을 거치지 않고 native 인자 해석으로 간다.
        let args = entry_args(
            &s(&["--tasty-shell", "-m", "gpt-x", "resume", THREAD]),
            true,
            &quiet,
        )
        .unwrap();
        assert!(args.shell);
        assert_eq!(args.account, None);
        assert!(
            !entry_args(&s(&["resume", THREAD]), true, &quiet)
                .unwrap()
                .shell
        );
    }

    #[test]
    fn an_account_home_in_the_open_response_must_be_absolute() {
        let base =
            json!({"gen": "0123456789abcdef", "state_dir": "/s", "listen": "unix:///s/a.sock"});
        let mut ok = base.clone();
        ok["codex_home"] = json!("/h/a");
        ok["sqlite_home"] = json!("/h/root");
        let parsed = parse_opened(&ok).unwrap();
        assert_eq!(parsed.codex_home, Some(PathBuf::from("/h/a")));
        assert_eq!(parsed.sqlite_home, Some(PathBuf::from("/h/root")));
        assert_eq!(parse_opened(&base).unwrap().codex_home, None);
        for (key, value) in [("codex_home", json!("rel")), ("sqlite_home", json!(3))] {
            let mut bad = ok.clone();
            bad[key] = value;
            assert!(parse_opened(&bad).is_err(), "{bad}");
        }
    }

    /// 두 계정의 명령이 서로 다른 홈을 받고, 프로세스 환경은 바뀌지 않는다.
    #[test]
    fn each_account_command_gets_its_own_home_and_the_process_env_stays() {
        let before = std::env::var_os("CODEX_HOME");
        let a = HomeEnv::of(&opened(Some("/h/a"), Some("/h/root")), None);
        let b = HomeEnv::of(&opened(Some("/h/b"), Some("/h/root")), None);
        for (home, want) in [(&a, "/h/a"), (&b, "/h/b")] {
            for mut cmd in [
                server_command(&opened(None, None)),
                Command::new("codex-tui"),
            ] {
                home.apply(&mut cmd);
                assert_eq!(env_of(&cmd, "CODEX_HOME"), Some(Some(want.into())));
                assert_eq!(
                    env_of(&cmd, "CODEX_SQLITE_HOME"),
                    Some(Some("/h/root".into()))
                );
            }
        }
        assert_eq!(std::env::var_os("CODEX_HOME"), before);
    }

    /// System default는 셸 값을 물려준다. 상대 `CODEX_HOME`만 절대 경로로 준다.
    #[test]
    fn a_system_session_inherits_the_shell_home_except_a_relative_one() {
        let system = opened(None, None);
        assert_eq!(HomeEnv::of(&system, None), HomeEnv::default());
        assert_eq!(
            HomeEnv::of(&system, Some(std::ffi::OsStr::new("/abs/.codex"))),
            HomeEnv::default()
        );
        let relative = HomeEnv::of(&system, Some(std::ffi::OsStr::new("rel/.codex")));
        assert_eq!(
            relative.codex_home,
            Some(std::env::current_dir().unwrap().join("rel/.codex"))
        );
        assert_eq!(relative.sqlite_home, None);
        let mut cmd = Command::new("codex");
        HomeEnv::default().apply(&mut cmd);
        assert_eq!(cmd.get_envs().count(), 0);
    }
}
