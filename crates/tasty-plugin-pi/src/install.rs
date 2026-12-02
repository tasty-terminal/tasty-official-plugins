//! pi 패키지로 Tasty 확장을 등록하고 해제한다. install은 확장 파일과 pi 매니페스트를 플러그인 데이터
//! 폴더 아래 패키지 폴더에 쓰고, pi 실행 파일에 `pi install`을 시킨 뒤 새 `pi list`로 저장된 상태를
//! 확인한다. uninstall은 `pi remove`로 등록을 해제하고 새 `pi list`로 확인한 뒤, 패키지 폴더의 자산을
//! 이름으로 지우고 폴더가 비면 폴더도 지운다.
//! pi 설정 파일은 Tasty가 열지 않는다. 등록 항목은 pi가 자기 명령으로 쓴다.
//! 검사와 실제 쓰기·지우기 사이의 짧은 틈에 같은 사용자 권한으로 폴더를 바꾸는 경쟁은 막지 않는다.
//! uninstall이 빠진 자산을 다시 쓰는 복구 쓰기도 그 틈의 경쟁은 막지 않는다.
//! 지우기 전에는 데이터 폴더와 패키지 폴더가 링크가 아니고 패키지 폴더가 검사 때의 그 폴더인지 다시 본다.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tasty_plugin_sdk::{DeferredReply, IpcMethodError, i18n::Translator};

use crate::ext::EXT_FILES;

/// 플러그인 데이터 폴더 아래 패키지 폴더 이름.
pub(crate) const PACKAGE_DIR: &str = "pi-package";
/// pi 매니페스트 파일 이름.
pub(crate) const MANIFEST_NAME: &str = "package.json";
/// pi 매니페스트. 진입점을 파일로 적어 pi가 폴더가 아닌 파일 경로로 확장을 싣게 한다.
pub(crate) const MANIFEST: &str =
    "{\"name\": \"tasty-pi\", \"private\": true, \"pi\": {\"extensions\": [\"./index.ts\"]}}\n";
/// 확장 진입점. 쓸 때는 마지막에 둔다.
pub(crate) const ENTRY: &str = "index.ts";
/// pi 호출 하나의 상한.
pub(crate) const PI_CALL_LIMIT: Duration = Duration::from_secs(30);
/// 오류 문구에 싣는 pi 출력 줄 수.
const OUTPUT_LINES: usize = 20;
/// 임시 이름이 기존 파일과 부딪힐 때 새 이름으로 다시 해 보는 횟수.
const TEMP_TRIES: usize = 8;

/// 호스트가 플러그인 프로세스에 넣는 값. pi와 그 확장에 넘기지 않는다.
pub(crate) const HOST_ENV: [&str; 9] = [
    "TASTY_PLUGIN_ID",
    "TASTY_PLUGIN_DIR",
    "TASTY_PLUGIN_DATA_DIR",
    "TASTY_PLUGIN_CONFIG_PATH",
    "TASTY_PLUGIN_LOG_PATH",
    "TASTY_HOST_IPC_PORT",
    "TASTY_PLUGIN_TOKEN",
    "TASTY_HOST_API_VERSION",
    "TASTY_PLUGIN_HANDLE_ENDPOINT",
];

/// pi 패키지 명령이 프로젝트 신뢰용 확장을 싣지 않게 하는 플래그.
pub(crate) const NO_APPROVE: &str = "--no-approve";

/// 경로 규칙을 고르는 플랫폼. 시험이 다른 플랫폼의 갈래를 볼 수 있게 값으로 받는다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Platform {
    Unix,
    Windows,
}

impl Platform {
    pub(crate) const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Unix
        }
    }

    const fn separator(self) -> char {
        match self {
            Self::Unix => '/',
            Self::Windows => '\\',
        }
    }
}

/// 자식 pi 환경에서 지울 이름과 넣을 값. 나머지는 플러그인 환경을 그대로 물려준다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChildEnv {
    pub(crate) remove: Vec<&'static str>,
    pub(crate) set: Vec<(&'static str, OsString)>,
}

/// 끝난 pi의 종료 상태.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Exit {
    Code(i32),
    Signal,
}

/// 실행 중인 pi 하나.
pub(crate) trait Running: Send {
    /// 끝났으면 종료 상태를 돌려준다. 기다리지 않는다.
    fn try_wait(&mut self) -> io::Result<Option<Exit>>;
    /// 끝내고 거둔다.
    fn kill(&mut self);
    /// 끝난 뒤 stdout·stderr 전체. 끝난 pi가 남긴 프로세스가 파이프를 열어 두어 `deadline`까지 다 모으지
    /// 못하면 `None`이다.
    fn output(self: Box<Self>, deadline: Instant) -> Option<(Vec<u8>, Vec<u8>)>;
}

/// 설치기가 밖과 닿는 자리. 시험은 이 trait의 가짜로 pi 실행과 쓰기 실패를 주입한다.
pub(crate) trait System: Send + Sync {
    /// 플러그인 프로세스 환경의 값.
    fn var(&self, key: &str) -> Option<OsString>;

    /// pi를 셸 없이 실행한다. stdin은 비우고 stdout·stderr를 받는다.
    fn spawn(
        &self,
        exe: &Path,
        args: &[&str],
        cwd: &Path,
        env: &ChildEnv,
    ) -> io::Result<Box<dyn Running>>;

    fn platform(&self) -> Platform {
        Platform::current()
    }

    /// 실행할 수 있는 일반 파일인지. 링크는 따라간 대상으로 본다.
    fn is_executable(&self, path: &Path) -> bool {
        os_is_executable(path)
    }

    /// 없는 이름에만 새 파일을 만든다. 이름이 이미 있으면 `AlreadyExists`이고 아무것도 만들지 않는다.
    fn create_new(&self, path: &Path) -> io::Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
    }

    /// 만든 파일에 바이트를 쓰고 디스크에 내린다.
    fn fill(&self, file: &mut std::fs::File, bytes: &[u8]) -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        std::fs::remove_file(path)
    }

    /// 링크를 따라가지 않고 항목을 조회한다.
    fn symlink_metadata(&self, path: &Path) -> io::Result<std::fs::Metadata> {
        std::fs::symlink_metadata(path)
    }

    /// 임시 파일 이름의 고유 부분.
    fn token(&self) -> String {
        uuid::Uuid::new_v4().simple().to_string()
    }

    /// pi가 끝났는지 다시 볼 때까지 쉬는 시간.
    fn poll_interval(&self) -> Duration {
        Duration::from_millis(20)
    }
}

#[cfg(unix)]
fn os_is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn os_is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

/// 실제 프로세스와 파일 시스템.
pub(crate) struct OsSystem;

impl System for OsSystem {
    fn var(&self, key: &str) -> Option<OsString> {
        std::env::var_os(key)
    }

    fn spawn(
        &self,
        exe: &Path,
        args: &[&str],
        cwd: &Path,
        env: &ChildEnv,
    ) -> io::Result<Box<dyn Running>> {
        let mut cmd = Command::new(exe);
        cmd.args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for key in &env.remove {
            cmd.env_remove(key);
        }
        for (key, value) in &env.set {
            cmd.env(key, value);
        }
        let mut child = cmd.spawn()?;
        // 파이프가 차서 pi가 멈추지 않게 끝날 때까지 따로 읽는다.
        let stdout = child.stdout.take().map(drain);
        let stderr = child.stderr.take().map(drain);
        Ok(Box::new(OsChild {
            child,
            stdout,
            stderr,
        }))
    }
}

/// 파이프를 끝까지 읽는 스레드를 띄운다. 다 읽으면 받은 바이트를 보낸다.
fn drain<R: Read + Send + 'static>(mut pipe: R) -> Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let read = pipe.read_to_end(&mut buf);
        drop(read);
        let sent = tx.send(buf);
        drop(sent);
    });
    rx
}

struct OsChild {
    child: Child,
    stdout: Option<Receiver<Vec<u8>>>,
    stderr: Option<Receiver<Vec<u8>>>,
}

impl Running for OsChild {
    fn try_wait(&mut self) -> io::Result<Option<Exit>> {
        Ok(self
            .child
            .try_wait()?
            .map(|status| status.code().map_or(Exit::Signal, Exit::Code)))
    }

    fn kill(&mut self) {
        let killed = self.child.kill();
        drop(killed);
        let reaped = self.child.wait();
        drop(reaped);
    }

    fn output(mut self: Box<Self>, deadline: Instant) -> Option<(Vec<u8>, Vec<u8>)> {
        // 읽기를 마치지 못한 스레드는 파이프가 닫힐 때까지 남고, 그 결과는 버린다.
        let take = |rx: Option<Receiver<Vec<u8>>>| {
            let Some(rx) = rx else {
                return Some(Vec::new());
            };
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(buf) => Some(buf),
                Err(RecvTimeoutError::Disconnected) => Some(Vec::new()),
                Err(RecvTimeoutError::Timeout) => None,
            }
        };
        let stdout = take(self.stdout.take())?;
        let stderr = take(self.stderr.take())?;
        Some((stdout, stderr))
    }
}

/// 미룬 답을 보낼 곳. SDK의 지연 응답과 시험의 기록기가 구현한다.
pub(crate) trait Reply: Send {
    fn send(self: Box<Self>, result: Result<Value, IpcMethodError>);
}

impl Reply for DeferredReply {
    fn send(self: Box<Self>, result: Result<Value, IpcMethodError>) {
        if !DeferredReply::send(*self, result) {
            tracing::warn!("the pi package reply did not reach the host");
        }
    }
}

/// 패키지 명령.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    Install,
    Uninstall,
}

/// 끝난 pi 호출 하나의 결과.
struct PiOutput {
    exit: Exit,
    stdout: String,
    stderr: String,
}

/// `pi list` 한 번의 판정과 출력.
struct ListRead {
    state: Option<Listed>,
    out: PiOutput,
}

/// `pi list`로 읽은 등록 상태.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Listed {
    Registered,
    NotRegistered,
}

/// 패키지 명령을 처리한다. 한 번에 하나만 처리한다.
pub(crate) struct Installer {
    data_dir: Option<PathBuf>,
    tr: Translator,
    sys: Arc<dyn System>,
    limit: Duration,
    busy: AtomicBool,
}

impl Default for Installer {
    fn default() -> Self {
        Self::new(
            None,
            Translator::default(),
            Arc::new(OsSystem),
            PI_CALL_LIMIT,
        )
    }
}

/// 처리가 끝나면 진행 표시를 푼다. 처리가 패닉으로 끝나도 푼다.
struct BusyGuard(Arc<Installer>);

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::Release);
    }
}

impl Installer {
    pub(crate) fn new(
        data_dir: Option<PathBuf>,
        tr: Translator,
        sys: Arc<dyn System>,
        limit: Duration,
    ) -> Self {
        Self {
            data_dir,
            tr,
            sys,
            limit,
            busy: AtomicBool::new(false),
        }
    }

    /// 패키지 명령 하나를 받는다. 진행 중인 명령이 있으면 바로 거절한다. 답을 미룰 수 있으면 다른
    /// 스레드에서 처리하고 미룬 답으로 보낸다(이때 돌려주는 값은 쓰이지 않는다). 미룰 수 없으면 여기서
    /// 처리한다.
    pub(crate) fn handle(
        self: &Arc<Self>,
        op: Op,
        params: &Value,
        defer: impl FnOnce() -> Option<Box<dyn Reply>>,
    ) -> Result<Value, IpcMethodError> {
        if self.busy.swap(true, Ordering::AcqRel) {
            return Err(IpcMethodError::new(self.tr.t("pi.install.busy")));
        }
        let guard = BusyGuard(Arc::clone(self));
        let Some(reply) = defer() else {
            let result = self.run(op, params);
            drop(guard);
            return result;
        };
        let me = Arc::clone(self);
        let params = params.clone();
        let spawned = std::thread::Builder::new()
            .name("pi-package".to_owned())
            .spawn(move || {
                let result = me.run(op, &params);
                drop(guard);
                reply.send(result);
            });
        // 스레드를 만들지 못하면 넘긴 값이 버려지며 진행 표시가 풀리고, SDK가 미룬 답을 오류로 보낸다.
        if let Err(e) = spawned {
            tracing::warn!("could not start the pi package thread: {e}");
        }
        Ok(Value::Null)
    }

    fn run(&self, op: Op, params: &Value) -> Result<Value, IpcMethodError> {
        match op {
            Op::Install => self.install(params),
            Op::Uninstall => self.uninstall(params),
        }
    }

    fn install(&self, params: &Value) -> Result<Value, IpcMethodError> {
        let (data_dir, package) = self.package_paths()?;
        let agent_dir = self.agent_dir(params)?;
        let exe = self.find_pi()?;
        self.scan(&data_dir, &package.dir)?;
        let written = self.write_assets(&package.dir, Fill::Differing)?;
        let env = child_env(agent_dir.as_deref());
        let installed = self.run_pi(
            &exe,
            &["install", package.text.as_str(), NO_APPROVE],
            &data_dir,
            &env,
        )?;
        if installed.exit != Exit::Code(0) {
            return Err(self.pi_failed("pi install", &installed));
        }
        let listed = self.list(&exe, &data_dir, &env, &package.text)?;
        match listed.state {
            Some(Listed::Registered) => {}
            Some(Listed::NotRegistered) => {
                return Err(self.list_error(
                    "pi.install.not_registered",
                    "pi install",
                    &installed,
                    &listed.out,
                    &package.text,
                ));
            }
            None => {
                return Err(self.list_error(
                    "pi.install.verify_failed",
                    "pi install",
                    &installed,
                    &listed.out,
                    &package.text,
                ));
            }
        }
        Ok(json!({
            "agent_dir": agent_dir,
            "agent_dir_source": if agent_dir.is_some() { "argument" } else { "pi" },
            "path": package.text,
            "written": written,
            "pi_stderr": lines(&installed.stderr),
        }))
    }

    fn uninstall(&self, params: &Value) -> Result<Value, IpcMethodError> {
        let (data_dir, package) = self.package_paths()?;
        let agent_dir = self.agent_dir(params)?;
        let exe = self.find_pi()?;
        let scan = self.scan(&data_dir, &package.dir)?;
        // `pi list`는 있는 경로만 찍으므로 확인 전에 빠진 자산을 채운다. 고친 자산은 그대로 둔다.
        let restored = self.write_assets(&package.dir, Fill::Missing)?;
        // 지우기 직전에 같은 경로가 아직 처음 본 폴더인지 본다. 검사 때 폴더가 없었으면 채우기가 만든 폴더다.
        let identity = match scan.identity {
            Some(identity) => identity,
            None => same_file::Handle::from_path(&package.dir)
                .map_err(|e| self.io_error("pi.install.inspect_failed", &package.dir, &e))?,
        };
        let env = child_env(agent_dir.as_deref());
        let removed_out = self.run_pi(
            &exe,
            &["remove", package.text.as_str(), NO_APPROVE],
            &data_dir,
            &env,
        )?;
        let unregistered = match removed_out.exit {
            Exit::Code(0) => true,
            Exit::Code(1)
                if removed_out
                    .stderr
                    .starts_with(&format!("No matching package found for {}", package.text)) =>
            {
                false
            }
            _ => return Err(self.pi_failed("pi remove", &removed_out)),
        };
        let listed = self.list(&exe, &data_dir, &env, &package.text)?;
        match listed.state {
            Some(Listed::NotRegistered) => {}
            Some(Listed::Registered) => {
                return Err(self.message(
                    "pi.install.not_unregistered",
                    &[
                        ("{path}", &package.text),
                        ("{stderr}", &head(&removed_out.stderr)),
                    ],
                ));
            }
            None => {
                return Err(self.list_error(
                    "pi.install.verify_failed",
                    "pi remove",
                    &removed_out,
                    &listed.out,
                    &package.text,
                ));
            }
        }
        // 데이터 폴더가 링크로 바뀌면 패키지 폴더 경로가 같은 폴더로 풀려도 링크를 거쳐 지우게 되므로 둘 다 본다.
        let plain_dir = |p: &Path| {
            std::fs::symlink_metadata(p).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
        };
        let same = plain_dir(&data_dir)
            && plain_dir(&package.dir)
            && same_file::Handle::from_path(&package.dir).is_ok_and(|h| h == identity);
        if !same {
            return Err(self.refuse("pi.install.target_changed", &package.dir));
        }
        // 열어 둔 핸들이 폴더 지우기를 막지 않게 먼저 닫는다.
        drop(identity);
        let (removed, folder_removed) = self.delete_assets(&package.dir)?;
        Ok(json!({
            "agent_dir": agent_dir,
            "agent_dir_source": if agent_dir.is_some() { "argument" } else { "pi" },
            "path": package.text,
            "unregistered": unregistered,
            "restored": restored,
            "removed": removed,
            "kept": scan.kept,
            "folder_removed": folder_removed,
            "pi_stderr": lines(&removed_out.stderr),
        }))
    }

    /// 자산을 이름으로 지운다: 진입점 먼저, 매니페스트 마지막. 폴더가 비면 폴더도 지운다.
    fn delete_assets(&self, package: &Path) -> Result<(Vec<&'static str>, bool), IpcMethodError> {
        let mut order = assets_in_write_order();
        order.reverse();
        let mut removed = Vec::new();
        for (name, _) in order {
            let path = package.join(name);
            let result = match std::fs::symlink_metadata(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Ok(meta) if meta.is_file() => self.sys.remove_file(&path),
                Ok(_) => Err(io::Error::from(io::ErrorKind::InvalidInput)),
                Err(e) => Err(e),
            };
            if let Err(e) = result {
                return Err(self.cleanup_failed(package, &path, &e));
            }
            removed.push(name);
        }
        let empty = std::fs::read_dir(package)
            .map_err(|e| self.cleanup_failed(package, package, &e))?
            .next()
            .is_none();
        if empty {
            std::fs::remove_dir(package).map_err(|e| self.cleanup_failed(package, package, &e))?;
        }
        Ok((removed, empty))
    }

    /// 지우기 실패. 남은 자산과, 조회가 실패해 남았는지 모르는 자산을 따로 적는다. 빈 쪽은 문장째 뺀다.
    fn cleanup_failed(&self, package: &Path, path: &Path, e: &io::Error) -> IpcMethodError {
        let mut left = Vec::new();
        let mut unknown = Vec::new();
        for (name, _) in assets_in_write_order() {
            let asset = package.join(name);
            match self.sys.symlink_metadata(&asset) {
                Ok(_) => left.push(asset.to_string_lossy().into_owned()),
                Err(lookup) if lookup.kind() == io::ErrorKind::NotFound => {}
                Err(_) => unknown.push(asset.to_string_lossy().into_owned()),
            }
        }
        let part = |key: &str, list: &[String]| {
            if list.is_empty() {
                String::new()
            } else {
                fill_in(self.tr.t(key), &[("{list}", &list.join(", "))])
            }
        };
        self.message(
            "pi.install.cleanup_failed",
            &[
                ("{path}", &path.to_string_lossy()),
                ("{error}", &e.to_string()),
                ("{left}", &part("pi.install.cleanup_left", &left)),
                ("{unknown}", &part("pi.install.cleanup_unchecked", &unknown)),
            ],
        )
    }

    /// 플러그인 데이터 폴더와 그 아래 패키지 폴더.
    fn package_paths(&self) -> Result<(PathBuf, PackagePath), IpcMethodError> {
        let Some(data_dir) = &self.data_dir else {
            return Err(IpcMethodError::new(self.tr.t("pi.install.no_data_dir")));
        };
        let bad = || {
            IpcMethodError::new(self.tr.t_replace(
                "pi.install.bad_data_dir",
                "{path}",
                &data_dir.to_string_lossy(),
            ))
        };
        if !data_dir.is_absolute() || data_dir.to_str().is_none() {
            return Err(bad());
        }
        let dir = data_dir.join(PACKAGE_DIR);
        let text = dir.to_str().ok_or_else(bad)?;
        let text = tasty_utils::path::strip_verbatim_prefix(text);
        Ok((data_dir.clone(), PackagePath { dir, text }))
    }

    /// 인자 `agent_dir`. 없으면 pi가 정한다. 있으면 이미 있는 폴더의 절대 경로여야 한다.
    fn agent_dir(&self, params: &Value) -> Result<Option<String>, IpcMethodError> {
        match params.get("agent_dir") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(dir))
                if Path::new(dir).is_absolute()
                    && std::fs::metadata(dir).is_ok_and(|m| m.is_dir()) =>
            {
                Ok(Some(dir.clone()))
            }
            Some(other) => Err(IpcMethodError::invalid_params(&self.tr.t_replace(
                "pi.install.bad_agent_dir",
                "{raw}",
                &other.to_string(),
            ))),
        }
    }

    fn find_pi(&self) -> Result<PathBuf, IpcMethodError> {
        find_pi(self.sys.as_ref())
            .ok_or_else(|| IpcMethodError::new(self.tr.t("pi.install.pi_not_found")))
    }

    /// 쓰기 전 검사. 플러그인 데이터 폴더와 패키지 폴더는 링크가 아닌 폴더이거나 없어야 하고, 패키지 폴더
    /// 아래 어디에도 링크가 없어야 한다. 자산 이름은 있으면 일반 파일이어야 하고, 패키지 폴더 바로 아래에
    /// 자산 이름과 ASCII 대소문자만 다른 항목이 없어야 한다. 패키지 폴더 바로 아래의
    /// 자산이 아닌 이름과, 패키지 폴더가 있으면 훑기 전에 연 그 폴더의 식별을 돌려준다.
    fn scan(&self, data_dir: &Path, package: &Path) -> Result<Scan, IpcMethodError> {
        let mut kept = Vec::new();
        let mut identity = None;
        if self.dir_or_absent(data_dir)? && self.dir_or_absent(package)? {
            identity = Some(
                same_file::Handle::from_path(package)
                    .map_err(|e| self.io_error("pi.install.inspect_failed", package, &e))?,
            );
            self.walk(package, Some(&mut kept))?;
        }
        kept.sort();
        Ok(Scan { kept, identity })
    }

    /// 링크가 아닌 폴더면 `true`, 진짜로 없으면 `false`. 링크·다른 종류·조회 실패는 거절이다.
    fn dir_or_absent(&self, path: &Path) -> Result<bool, IpcMethodError> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => Err(self.refuse("pi.install.link", path)),
            Ok(meta) if meta.is_dir() => Ok(true),
            Ok(_) => Err(self.refuse("pi.install.not_a_directory", path)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(self.io_error("pi.install.inspect_failed", path, &e)),
        }
    }

    /// `kept`는 패키지 폴더 바로 아래를 훑을 때만 있다.
    fn walk(&self, dir: &Path, mut kept: Option<&mut Vec<String>>) -> Result<(), IpcMethodError> {
        let entries = std::fs::read_dir(dir)
            .map_err(|e| self.io_error("pi.install.inspect_failed", dir, &e))?;
        for entry in entries {
            let entry = entry.map_err(|e| self.io_error("pi.install.inspect_failed", dir, &e))?;
            let path = entry.path();
            let kind = entry
                .file_type()
                .map_err(|e| self.io_error("pi.install.inspect_failed", &path, &e))?;
            if kind.is_symlink() {
                return Err(self.refuse("pi.install.link", &path));
            }
            if let Some(kept) = kept.as_deref_mut() {
                let name = entry.file_name();
                // 대소문자를 가리지 않는 파일 시스템에서는 이 항목이 자산 경로로 열릴 수 있다.
                if let Some(asset) = case_twin(&name) {
                    return Err(self.message(
                        "pi.install.case_collision",
                        &[("{path}", &path.to_string_lossy()), ("{name}", asset)],
                    ));
                }
                if !is_asset(&name) {
                    kept.push(name.to_string_lossy().into_owned());
                } else if !kind.is_file() {
                    return Err(self.refuse("pi.install.unexpected_kind", &path));
                }
            }
            if kind.is_dir() {
                self.walk(&path, None)?;
            }
        }
        Ok(())
    }

    /// 자산을 쓰고 이번에 쓴 이름을 쓴 순서로 돌려준다. 바이트가 같은 자산은 건너뛰고, `Fill::Missing`이면
    /// 이미 있는 자산도 건너뛴다.
    fn write_assets(
        &self,
        package: &Path,
        fill: Fill,
    ) -> Result<Vec<&'static str>, IpcMethodError> {
        std::fs::create_dir_all(package)
            .map_err(|e| self.io_error("pi.install.write_failed", package, &e))?;
        let mut written = Vec::new();
        for (name, bytes) in assets_in_write_order() {
            let target = package.join(name);
            let keep = match fill {
                Fill::Differing => {
                    std::fs::read(&target).is_ok_and(|on_disk| on_disk == bytes.as_bytes())
                }
                Fill::Missing => std::fs::symlink_metadata(&target).is_ok(),
            };
            if keep {
                continue;
            }
            self.replace(package, name, &target, bytes.as_bytes())?;
            written.push(name);
        }
        Ok(written)
    }

    /// 같은 폴더의 새 임시 이름에 쓰고 이름 바꾸기로 덮는다. 실패하면 이 호출이 만든 임시 파일만 지운다.
    fn replace(
        &self,
        package: &Path,
        name: &str,
        target: &Path,
        bytes: &[u8],
    ) -> Result<(), IpcMethodError> {
        let mut last = io::Error::from(io::ErrorKind::AlreadyExists);
        for _ in 0..TEMP_TRIES {
            let temp = package.join(format!(".{name}.tasty-tmp-{}", self.sys.token()));
            let mut file = match self.sys.create_new(&temp) {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    last = e;
                    continue;
                }
                Err(e) => return Err(self.io_error("pi.install.write_failed", target, &e)),
            };
            let filled = self.sys.fill(&mut file, bytes);
            drop(file);
            // 여기부터는 이 호출이 만든 임시 파일이 있다. 실패하면 그 파일만 지운다.
            return filled
                .and_then(|()| self.sys.rename(&temp, target))
                .map_err(|e| {
                    let removed = self.sys.remove_file(&temp);
                    drop(removed);
                    self.io_error("pi.install.write_failed", target, &e)
                });
        }
        Err(self.io_error("pi.install.write_failed", target, &last))
    }

    /// pi를 한 번 실행하고 끝나기와 출력 수집을 같은 상한까지 기다린다. pi가 상한까지 끝나지 않으면
    /// 끝낸다.
    fn run_pi(
        &self,
        exe: &Path,
        args: &[&str],
        cwd: &Path,
        env: &ChildEnv,
    ) -> Result<PiOutput, IpcMethodError> {
        let command = format!("pi {}", args.first().copied().unwrap_or_default());
        let start_failed = |e: &io::Error| self.io_error("pi.install.pi_start_failed", exe, e);
        let mut child = self
            .sys
            .spawn(exe, args, cwd, env)
            .map_err(|e| start_failed(&e))?;
        let timeout = || {
            self.message(
                "pi.install.pi_timeout",
                &[
                    ("{command}", &command),
                    ("{seconds}", &self.limit.as_secs_f64().to_string()),
                ],
            )
        };
        let started = Instant::now();
        let deadline = started + self.limit;
        loop {
            match child.try_wait() {
                Ok(Some(exit)) => {
                    // pi는 끝났지만 그것이 시작한 프로세스가 출력을 열어 둔 채 남았다. 그 프로세스는 끝내지 않는다.
                    let Some((stdout, stderr)) = child.output(deadline) else {
                        return Err(self.message(
                            "pi.install.pi_output_open",
                            &[
                                ("{command}", &command),
                                ("{exit}", &self.exit_text(exit)),
                                ("{seconds}", &self.limit.as_secs_f64().to_string()),
                            ],
                        ));
                    };
                    return Ok(PiOutput {
                        exit,
                        stdout: strip_ansi(&String::from_utf8_lossy(&stdout)),
                        stderr: strip_ansi(&String::from_utf8_lossy(&stderr)),
                    });
                }
                Ok(None) => {}
                Err(e) => {
                    child.kill();
                    return Err(start_failed(&e));
                }
            }
            if started.elapsed() >= self.limit {
                child.kill();
                return Err(timeout());
            }
            std::thread::sleep(self.sys.poll_interval());
        }
    }

    /// 새 `pi list`로 저장된 등록 상태를 읽어 출력과 함께 돌려준다. 출력을 알아보지 못하면 상태가 없다.
    fn list(
        &self,
        exe: &Path,
        cwd: &Path,
        env: &ChildEnv,
        package: &str,
    ) -> Result<ListRead, IpcMethodError> {
        let out = self.run_pi(exe, &["list", NO_APPROVE], cwd, env)?;
        let warned = out
            .stderr
            .lines()
            .any(|l| l.starts_with("Warning (package command,"));
        let cwd = cwd.to_string_lossy();
        let state = (out.exit == Exit::Code(0) && !warned)
            .then(|| read_list(&out.stdout, package, &cwd, self.sys.platform()))
            .flatten();
        Ok(ListRead { state, out })
    }

    /// 앞 명령의 stderr와 `pi list`의 출력 앞부분을 함께 싣는 오류.
    fn list_error(
        &self,
        key: &str,
        command: &str,
        before: &PiOutput,
        listed: &PiOutput,
        path: &str,
    ) -> IpcMethodError {
        self.message(
            key,
            &[
                ("{path}", path),
                ("{command}", command),
                ("{exit}", &self.exit_text(listed.exit)),
                ("{list_stdout}", &head(&listed.stdout)),
                ("{list_stderr}", &head(&listed.stderr)),
                ("{stderr}", &head(&before.stderr)),
            ],
        )
    }

    fn pi_failed(&self, command: &str, out: &PiOutput) -> IpcMethodError {
        self.message(
            "pi.install.pi_failed",
            &[
                ("{command}", command),
                ("{exit}", &self.exit_text(out.exit)),
                ("{stderr}", &head(&out.stderr)),
            ],
        )
    }

    fn exit_text(&self, exit: Exit) -> String {
        match exit {
            Exit::Code(code) => {
                self.tr
                    .t_replace("pi.install.exit_code", "{code}", &code.to_string())
            }
            Exit::Signal => self.tr.t("pi.install.exit_signal").to_owned(),
        }
    }

    fn refuse(&self, key: &str, path: &Path) -> IpcMethodError {
        IpcMethodError::new(self.tr.t_replace(key, "{path}", &path.to_string_lossy()))
    }

    fn io_error(&self, key: &str, path: &Path, e: &io::Error) -> IpcMethodError {
        self.message(
            key,
            &[
                ("{path}", &path.to_string_lossy()),
                ("{error}", &e.to_string()),
            ],
        )
    }

    /// 문구 `key`의 자리표시자를 값으로 채운 오류.
    fn message(&self, key: &str, values: &[(&str, &str)]) -> IpcMethodError {
        IpcMethodError::new(fill_in(self.tr.t(key), values))
    }
}

/// 문구의 자리표시자를 한 번 훑으며 값으로 바꾼다. 끼워 넣은 값은 다시 훑지 않으므로, pi 출력이나
/// 경로에 든 `{stderr}` 같은 글자는 그대로 남는다.
pub(crate) fn fill_in(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    'scan: while !rest.is_empty() {
        for (key, value) in values {
            if let Some(after) = rest.strip_prefix(key) {
                out.push_str(value);
                rest = after;
                continue 'scan;
            }
        }
        let mut chars = rest.chars();
        if let Some(c) = chars.next() {
            out.push(c);
        }
        rest = chars.as_str();
    }
    out
}

/// 자산 쓰기의 범위.
#[derive(Clone, Copy)]
enum Fill {
    /// 없거나 바이트가 다른 자산을 쓴다(install).
    Differing,
    /// 없는 자산만 쓴다(uninstall 전 채우기).
    Missing,
}

/// 사전 검사 결과: 패키지 폴더 바로 아래의 자산이 아닌 이름(표시 이름, 바이트 순서)과, 패키지 폴더가
/// 있었으면 검사 때 연 그 폴더.
struct Scan {
    kept: Vec<String>,
    identity: Option<same_file::Handle>,
}

/// 패키지 폴더의 경로와 응답·pi 인자에 쓰는 문자열.
struct PackagePath {
    dir: PathBuf,
    text: String,
}

/// 자산 이름: 매니페스트와 확장 파일.
fn is_asset(name: &std::ffi::OsStr) -> bool {
    name == MANIFEST_NAME || EXT_FILES.iter().any(|(n, _)| name == *n)
}

/// 자산 이름과 ASCII 대소문자만 다른 이름이면 그 자산 이름.
fn case_twin(name: &std::ffi::OsStr) -> Option<&'static str> {
    let name = name.to_str()?;
    assets_in_write_order()
        .into_iter()
        .map(|(asset, _)| asset)
        .find(|asset| name != *asset && name.eq_ignore_ascii_case(asset))
}

/// 쓰는 순서의 자산: 매니페스트, 진입점이 아닌 확장 파일, 진입점.
pub(crate) fn assets_in_write_order() -> Vec<(&'static str, &'static str)> {
    let mut out = vec![(MANIFEST_NAME, MANIFEST)];
    out.extend(EXT_FILES.iter().copied().filter(|(n, _)| *n != ENTRY));
    out.extend(EXT_FILES.iter().copied().filter(|(n, _)| *n == ENTRY));
    out
}

/// 자식 pi 환경: 호스트 값을 지우고 색을 끄며, 인자가 있을 때만 agent dir을 넣는다.
pub(crate) fn child_env(agent_dir: Option<&str>) -> ChildEnv {
    let mut set = vec![
        ("NO_COLOR", OsString::from("1")),
        ("FORCE_COLOR", OsString::from("0")),
    ];
    if let Some(dir) = agent_dir {
        set.push(("PI_CODING_AGENT_DIR", OsString::from(dir)));
    }
    ChildEnv {
        remove: HOST_ENV.to_vec(),
        set,
    }
}

/// 플러그인 프로세스의 PATH에서 pi 실행 파일을 찾는다. 빈 항목과 상대 경로 항목은 건너뛴다.
/// Windows는 PATHEXT의 확장자를 차례로 붙인다.
pub(crate) fn find_pi(sys: &dyn System) -> Option<PathBuf> {
    let platform = sys.platform();
    let path = sys.var("PATH")?;
    let dirs: Vec<PathBuf> = if platform == Platform::current() {
        std::env::split_paths(&path).collect()
    } else {
        let sep = match platform {
            Platform::Unix => ':',
            Platform::Windows => ';',
        };
        path.to_string_lossy()
            .split(sep)
            .map(PathBuf::from)
            .collect()
    };
    let names: Vec<String> = match platform {
        Platform::Unix => vec!["pi".to_owned()],
        Platform::Windows => sys
            .var("PATHEXT")
            .map(|e| e.to_string_lossy().into_owned())
            .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".to_owned())
            .split(';')
            .filter(|e| !e.is_empty())
            .map(|e| format!("pi{e}"))
            .collect(),
    };
    dirs.iter()
        .filter(|d| is_absolute(&d.to_string_lossy(), platform))
        .flat_map(|d| names.iter().map(move |n| d.join(n)))
        .find(|candidate| sys.is_executable(candidate))
}

fn is_absolute(path: &str, platform: Platform) -> bool {
    match platform {
        Platform::Unix => path.starts_with('/'),
        Platform::Windows => {
            let b = path.as_bytes();
            path.starts_with(r"\\")
                || (b.len() >= 3
                    && b[0].is_ascii_alphabetic()
                    && b[1] == b':'
                    && (b[2] == b'\\' || b[2] == b'/'))
        }
    }
}

/// pi의 경로 비교 키: `base` 기준 절대 경로로 풀고 `.`·`..`를 정리한다. Windows는 소문자로 본다.
/// 링크는 풀지 않는다.
pub(crate) fn comparison_key(path: &str, base: &str, platform: Platform) -> String {
    let sep = platform.separator();
    let unify = |s: &str| match platform {
        Platform::Unix => s.to_owned(),
        Platform::Windows => s.replace('/', "\\"),
    };
    let full = if is_absolute(path, platform) {
        unify(path)
    } else {
        format!("{}{sep}{}", unify(base), unify(path))
    };
    let (prefix, rest) = match platform {
        Platform::Unix => ("/".to_owned(), full.trim_start_matches('/').to_owned()),
        Platform::Windows if full.starts_with(r"\\") => {
            (r"\\".to_owned(), full.trim_start_matches('\\').to_owned())
        }
        Platform::Windows => match (full.get(..2), full.get(2..)) {
            (Some(drive), Some(rest)) => (format!("{drive}\\"), rest.to_owned()),
            _ => (String::new(), full.clone()),
        },
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split(sep) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let key = format!("{prefix}{}", parts.join(&sep.to_string()));
    match platform {
        Platform::Unix => key,
        Platform::Windows => key.to_lowercase(),
    }
}

/// `pi list` 출력에서 `package`가 사용자 범위에 등록됐는지 읽는다. 알아보지 못하는 줄이 있으면 `None`.
/// 상대 경로 줄은 pi의 cwd `base` 기준으로 푼다.
pub(crate) fn read_list(
    stdout: &str,
    package: &str,
    base: &str,
    platform: Platform,
) -> Option<Listed> {
    #[derive(PartialEq)]
    enum Section {
        None,
        User,
        Project,
    }
    let target = comparison_key(package, base, platform);
    let mut section = Section::None;
    let mut entry = false;
    let mut found = false;
    for line in stdout.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let body = line.trim_start_matches(' ');
        let indent = line.len() - body.len();
        match (indent, line) {
            (_, "") | (0, "No packages installed.") => {}
            (0, "User packages:") => {
                section = Section::User;
                entry = false;
            }
            (0, "Project packages:") => {
                section = Section::Project;
                entry = false;
            }
            (2, _) if section != Section::None => entry = true,
            (4, _) if entry => {
                if section == Section::User && comparison_key(body, base, platform) == target {
                    found = true;
                }
            }
            _ => return None,
        }
    }
    Some(if found {
        Listed::Registered
    } else {
        Listed::NotRegistered
    })
}

/// 터미널 제어열(ESC로 시작하는 CSI)을 뗀다.
pub(crate) fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        if chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&c) {
                    break;
                }
            }
        }
    }
    out
}

/// 비지 않은 줄 목록.
fn lines(text: &str) -> Vec<&str> {
    text.lines().filter(|l| !l.is_empty()).collect()
}

/// 오류 문구에 싣는 앞부분.
fn head(text: &str) -> String {
    lines(text)
        .into_iter()
        .take(OUTPUT_LINES)
        .collect::<Vec<_>>()
        .join("\n")
}
