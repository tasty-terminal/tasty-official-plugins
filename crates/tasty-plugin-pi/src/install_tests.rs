//! 설치기가 pi에 넘기는 실행 파일·인자·cwd·환경과 돌려주는 응답 전체, 시험 폴더의 파일 효과를 본다.
//! pi는 가짜 실행기가 대신하고, 파일 효과는 시험 폴더 전체의 스냅숏으로 비교한다.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use tasty_plugin_sdk::{IpcMethodError, i18n::Translator};

use crate::ext::EXT_FILES;
use crate::install::{
    ChildEnv, Exit, Installer, Listed, MANIFEST, Op, OsSystem, Platform, Reply, Running, System,
    find_pi, read_list,
};

/// 가짜 PATH의 유일한 폴더.
const FAKE_BIN: &str = "/fake/bin";

/// 가짜 PATH에서 찾는 pi. 제품처럼 폴더와 이름을 `Path::join`으로 잇는다(Windows에서는 `\`로 이어진다).
fn fake_pi() -> PathBuf {
    Path::new(FAKE_BIN).join("pi")
}

/// 가짜 pi 한 번의 동작.
enum Step {
    /// 바로 끝난다: 종료 코드, stdout, stderr.
    Exit(i32, String, String),
    /// 실행 파일을 열지 못한다.
    StartError(io::ErrorKind),
    /// 끝나지 않는다.
    Hang,
    /// 신호를 받을 때까지 끝나지 않고, 받으면 종료 코드 0과 이 stdout으로 끝난다.
    Gate(mpsc::Receiver<()>, String),
    /// 끝났는지 물으면 패닉한다.
    Panic,
    /// 이 종료 코드로 바로 끝나지만, 남긴 프로세스가 출력 파이프를 닫지 않는다.
    OpenPipes(i32),
    /// 실행될 때 이 일을 한 뒤 바로 끝난다: 할 일, 종료 코드, stdout, stderr.
    Act(Box<dyn FnOnce() + Send>, i32, String, String),
}

/// pi 실행 하나의 기록.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Call {
    exe: PathBuf,
    args: Vec<String>,
    cwd: PathBuf,
    env: ChildEnv,
}

struct Fake {
    vars: BTreeMap<&'static str, OsString>,
    platform: Platform,
    /// 실행할 수 있는 파일. `None`이면 실제 파일 시스템으로 본다.
    executables: Option<BTreeSet<PathBuf>>,
    steps: Mutex<VecDeque<Step>>,
    calls: Mutex<Vec<Call>>,
    killed: Arc<Mutex<usize>>,
    tokens: Mutex<VecDeque<String>>,
    /// 몇 번째 새 파일 만들기(1부터)를 만들기 전에 어떤 오류로 실패시킬지.
    fail_create: Option<(usize, io::ErrorKind)>,
    /// 첫 새 파일 만들기 직전에 할 일.
    before_write: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// 이번에 만든 새 파일.
    created: Mutex<Vec<PathBuf>>,
    /// 몇 번째 채우기(1부터)를 바이트 절반만 쓴 뒤 어떤 오류로 실패시킬지.
    fail_fill: Option<(usize, io::ErrorKind)>,
    fills: Mutex<usize>,
    /// 몇 번째 이름 바꾸기(1부터)를 어떤 오류로 실패시킬지.
    fail_rename: Option<(usize, io::ErrorKind)>,
    renames: Mutex<usize>,
    writes: Mutex<usize>,
    /// 몇 번째 파일 지우기(1부터)를 어떤 오류로 실패시킬지.
    fail_remove: Option<(usize, io::ErrorKind)>,
    /// 지우기를 실패시킬 때 그 직전에 할 일.
    on_fail_remove: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// 켜져 있으면 항목 조회가 모두 `PermissionDenied`로 실패한다.
    lookups_fail: Arc<std::sync::atomic::AtomicBool>,
    /// 실패시킨 항목 조회 수.
    failed_lookups: Mutex<usize>,
    removes: Mutex<usize>,
}

impl Fake {
    fn new(steps: Vec<Step>) -> Self {
        Self {
            vars: BTreeMap::from([("PATH", OsString::from(FAKE_BIN))]),
            platform: Platform::Unix,
            executables: Some(BTreeSet::from([fake_pi()])),
            steps: Mutex::new(steps.into()),
            calls: Mutex::new(Vec::new()),
            killed: Arc::new(Mutex::new(0)),
            tokens: Mutex::new(VecDeque::new()),
            fail_create: None,
            before_write: Mutex::new(None),
            created: Mutex::new(Vec::new()),
            fail_fill: None,
            fills: Mutex::new(0),
            fail_rename: None,
            renames: Mutex::new(0),
            writes: Mutex::new(0),
            fail_remove: None,
            on_fail_remove: Mutex::new(None),
            lookups_fail: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            failed_lookups: Mutex::new(0),
            removes: Mutex::new(0),
        }
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn killed(&self) -> usize {
        *self.killed.lock().unwrap()
    }

    fn steps_left(&self) -> usize {
        self.steps.lock().unwrap().len()
    }
}

struct FakeRunning {
    step: Step,
    killed: Arc<Mutex<usize>>,
}

impl Running for FakeRunning {
    fn try_wait(&mut self) -> io::Result<Option<Exit>> {
        match &self.step {
            Step::Exit(code, ..) => Ok(Some(Exit::Code(*code))),
            Step::Hang => Ok(None),
            Step::Gate(rx, _) => Ok(rx.try_recv().ok().map(|()| Exit::Code(0))),
            Step::Panic => panic!("the fake pi panics"),
            Step::OpenPipes(code) => Ok(Some(Exit::Code(*code))),
            Step::StartError(_) => unreachable!("a start error never runs"),
            Step::Act(..) => unreachable!("an act ends when it starts"),
        }
    }

    fn kill(&mut self) {
        *self.killed.lock().unwrap() += 1;
    }

    fn output(self: Box<Self>, deadline: Instant) -> Option<(Vec<u8>, Vec<u8>)> {
        match self.step {
            Step::Exit(_, out, err) => Some((out.into_bytes(), err.into_bytes())),
            Step::Gate(_, out) => Some((out.into_bytes(), Vec::new())),
            Step::OpenPipes(_) => {
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                None
            }
            _ => Some((Vec::new(), Vec::new())),
        }
    }
}

impl System for Fake {
    fn var(&self, key: &str) -> Option<OsString> {
        self.vars.get(key).cloned()
    }

    fn spawn(
        &self,
        exe: &Path,
        args: &[&str],
        cwd: &Path,
        env: &ChildEnv,
    ) -> io::Result<Box<dyn Running>> {
        self.calls.lock().unwrap().push(Call {
            exe: exe.to_owned(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            cwd: cwd.to_owned(),
            env: env.clone(),
        });
        let mut step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected pi call {args:?}"));
        if let Step::StartError(kind) = step {
            return Err(io::Error::from(kind));
        }
        if let Step::Act(act, code, out, err) = step {
            act();
            step = Step::Exit(code, out, err);
        }
        Ok(Box::new(FakeRunning {
            step,
            killed: Arc::clone(&self.killed),
        }))
    }

    fn platform(&self) -> Platform {
        self.platform
    }

    fn is_executable(&self, path: &Path) -> bool {
        match &self.executables {
            Some(set) => set.contains(path),
            None => OsSystem.is_executable(path),
        }
    }

    fn create_new(&self, path: &Path) -> io::Result<std::fs::File> {
        let act = self.before_write.lock().unwrap().take();
        if let Some(act) = act {
            act();
        }
        let n = count(&self.writes);
        if let Some((at, kind)) = self.fail_create
            && at == n
        {
            return Err(io::Error::from(kind));
        }
        let file = OsSystem.create_new(path)?;
        self.created.lock().unwrap().push(path.to_owned());
        Ok(file)
    }

    fn fill(&self, file: &mut std::fs::File, bytes: &[u8]) -> io::Result<()> {
        let n = count(&self.fills);
        match self.fail_fill {
            Some((at, kind)) if at == n => {
                OsSystem.fill(file, &bytes[..bytes.len() / 2])?;
                Err(io::Error::from(kind))
            }
            _ => OsSystem.fill(file, bytes),
        }
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let n = count(&self.renames);
        match self.fail_rename {
            Some((at, kind)) if at == n => Err(io::Error::from(kind)),
            _ => OsSystem.rename(from, to),
        }
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        let n = count(&self.removes);
        match self.fail_remove {
            Some((at, kind)) if at == n => {
                let act = self.on_fail_remove.lock().unwrap().take();
                if let Some(act) = act {
                    act();
                }
                Err(io::Error::from(kind))
            }
            _ => OsSystem.remove_file(path),
        }
    }

    fn symlink_metadata(&self, path: &Path) -> io::Result<std::fs::Metadata> {
        if self.lookups_fail.load(std::sync::atomic::Ordering::SeqCst) {
            count(&self.failed_lookups);
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        OsSystem.symlink_metadata(path)
    }

    fn token(&self) -> String {
        self.tokens
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| OsSystem.token())
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_millis(5)
    }
}

/// 횟수를 하나 올리고 올린 값(1부터)을 돌려준다.
fn count(counter: &Mutex<usize>) -> usize {
    let mut n = counter.lock().unwrap();
    *n += 1;
    *n
}

/// 시험 폴더 아래 항목 하나.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Node {
    Dir,
    File(Vec<u8>),
    Link(PathBuf),
}

/// 시험 폴더 전체: 상대 경로 → 종류·바이트·링크 대상. 링크는 따라가지 않는다.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Node> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Node>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path.strip_prefix(root).unwrap().to_owned();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.file_type().is_symlink() {
                out.insert(rel, Node::Link(std::fs::read_link(&path).unwrap()));
            } else if meta.is_dir() {
                out.insert(rel, Node::Dir);
                walk(root, &path, out);
            } else {
                out.insert(rel, Node::File(std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// 공용 임시 폴더 아래 이 시험의 폴더. 상대 TMPDIR이면 아무것도 만들기 전에 실패한다.
fn test_dir() -> tempfile::TempDir {
    assert!(
        std::env::temp_dir().is_absolute(),
        "the temp dir must be absolute: {}",
        std::env::temp_dir().display()
    );
    tempfile::tempdir().unwrap()
}

fn english() -> Translator {
    Translator::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("lang"), "en")
}

/// 쓰는 순서의 자산 이름: 매니페스트, 진입점이 아닌 확장 파일(목록 순서), 진입점.
fn write_order() -> Vec<&'static str> {
    let mut out = vec!["package.json"];
    out.extend(
        EXT_FILES
            .iter()
            .map(|(n, _)| *n)
            .filter(|n| *n != "index.ts"),
    );
    out.push("index.ts");
    out
}

/// 자산 이름 → 바이트.
fn asset_bytes(name: &str) -> Vec<u8> {
    if name == "package.json" {
        return MANIFEST.as_bytes().to_vec();
    }
    EXT_FILES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, text)| text.as_bytes().to_vec())
        .unwrap_or_else(|| panic!("no asset {name}"))
}

/// 호스트 값을 지우고 색을 끄는 자식 환경. 인자가 있으면 agent dir을 더한다.
fn expected_env(agent_dir: Option<&Path>) -> ChildEnv {
    let mut set = vec![
        ("NO_COLOR", OsString::from("1")),
        ("FORCE_COLOR", OsString::from("0")),
    ];
    if let Some(dir) = agent_dir {
        set.push(("PI_CODING_AGENT_DIR", dir.as_os_str().to_owned()));
    }
    ChildEnv {
        remove: vec![
            "TASTY_PLUGIN_ID",
            "TASTY_PLUGIN_DIR",
            "TASTY_PLUGIN_DATA_DIR",
            "TASTY_PLUGIN_CONFIG_PATH",
            "TASTY_PLUGIN_LOG_PATH",
            "TASTY_HOST_IPC_PORT",
            "TASTY_PLUGIN_TOKEN",
            "TASTY_HOST_API_VERSION",
            "TASTY_PLUGIN_HANDLE_ENDPOINT",
        ],
        set,
    }
}

/// `pi list`가 사용자 범위에 패키지 하나를 찍은 출력.
fn listed(package: &str) -> String {
    format!("User packages:\n  ../plugin-data/com.tasty.pi/pi-package\n    {package}\n")
}

fn install_ok(package: &str) -> Vec<Step> {
    vec![
        Step::Exit(0, format!("Installed {package}\n"), String::new()),
        Step::Exit(0, listed(package), String::new()),
    ]
}

/// 시험 폴더, 가짜 pi, 설치기. 데이터 폴더는 시험 폴더 아래 `data`(처음에는 없음)다.
struct Rig {
    dir: tempfile::TempDir,
    fake: Arc<Fake>,
    installer: Arc<Installer>,
}

impl Rig {
    fn new(steps: Vec<Step>) -> Self {
        Self::with(Fake::new(steps), Duration::from_secs(30))
    }

    fn with(fake: Fake, limit: Duration) -> Self {
        let dir = test_dir();
        Self::in_dir(dir, fake, limit)
    }

    fn in_dir(dir: tempfile::TempDir, fake: Fake, limit: Duration) -> Self {
        let fake = Arc::new(fake);
        let installer = Arc::new(Installer::new(
            Some(dir.path().join("data")),
            english(),
            Arc::clone(&fake) as Arc<dyn System>,
            limit,
        ));
        Self {
            dir,
            fake,
            installer,
        }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn data(&self) -> PathBuf {
        self.root().join("data")
    }

    fn package(&self) -> PathBuf {
        self.data().join("pi-package")
    }

    fn package_text(&self) -> String {
        self.package().to_str().unwrap().to_owned()
    }

    /// 이미 있는 agent dir.
    fn agent(&self) -> PathBuf {
        let dir = self.root().join("agent");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn install(&self, params: Value) -> Result<Value, IpcMethodError> {
        self.installer.handle(Op::Install, &params, || None)
    }

    /// 빈 시험 폴더에 패키지 폴더와 자산 전부를 더한 스냅숏.
    fn with_package(&self, mut before: BTreeMap<PathBuf, Node>) -> BTreeMap<PathBuf, Node> {
        before.insert(PathBuf::from("data"), Node::Dir);
        before.insert(PathBuf::from("data/pi-package"), Node::Dir);
        for name in write_order() {
            before.insert(
                Path::new("data/pi-package").join(name),
                Node::File(asset_bytes(name)),
            );
        }
        before
    }

    fn install_calls(&self, agent: Option<&Path>) -> Vec<Call> {
        let env = expected_env(agent);
        vec![
            Call {
                exe: fake_pi(),
                args: vec![
                    "install".to_owned(),
                    self.package_text(),
                    "--no-approve".to_owned(),
                ],
                cwd: self.data(),
                env: env.clone(),
            },
            Call {
                exe: fake_pi(),
                args: vec!["list".to_owned(), "--no-approve".to_owned()],
                cwd: self.data(),
                env,
            },
        ]
    }

    fn install_reply(&self, agent: Option<&Path>, written: &[&str], stderr: &[&str]) -> Value {
        json!({
            "agent_dir": agent,
            "agent_dir_source": if agent.is_some() { "argument" } else { "pi" },
            "path": self.package_text(),
            "written": written,
            "pi_stderr": stderr,
        })
    }
}

fn err_parts(result: Result<Value, IpcMethodError>) -> (i32, String) {
    let e = result.expect_err("an error");
    (e.code, e.message)
}

/// 쓰기 핸들로 mtime을 과거로 옮긴다.
fn set_old_mtime(path: &Path, when: SystemTime) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(when)
        .unwrap();
}

fn mtime(path: &Path) -> SystemTime {
    std::fs::metadata(path).unwrap().modified().unwrap()
}

#[test]
fn without_a_usable_data_directory_nothing_runs_and_nothing_is_written() {
    let dir = test_dir();
    let before = snapshot(dir.path());
    let cases: Vec<(Option<PathBuf>, String)> = vec![
        (
            None,
            "The pi plugin has no data directory (the host did not set TASTY_PLUGIN_DATA_DIR), so the Tasty extension cannot be registered with pi or unregistered.".to_owned(),
        ),
        (
            Some(PathBuf::from("relative/data")),
            "The plugin data directory relative/data is not an absolute UTF-8 path.".to_owned(),
        ),
    ];
    #[cfg(unix)]
    let cases = {
        use std::os::unix::ffi::OsStrExt;
        let mut cases = cases;
        let bad = dir.path().join(std::ffi::OsStr::from_bytes(b"data-\xff"));
        let shown = bad.to_string_lossy().into_owned();
        cases.push((
            Some(bad),
            format!("The plugin data directory {shown} is not an absolute UTF-8 path."),
        ));
        cases
    };
    for (data_dir, message) in cases {
        let fake = Arc::new(Fake::new(Vec::new()));
        let installer = Arc::new(Installer::new(
            data_dir.clone(),
            english(),
            Arc::clone(&fake) as Arc<dyn System>,
            Duration::from_secs(30),
        ));
        let got = err_parts(installer.handle(Op::Install, &json!({}), || None));
        assert_eq!(got, (-32000, message), "{data_dir:?}");
        assert_eq!(fake.calls(), Vec::new(), "{data_dir:?}");
        assert_eq!(snapshot(dir.path()), before, "{data_dir:?}");
    }
}

#[test]
fn a_bad_agent_dir_argument_is_refused_before_anything_runs() {
    let rig = Rig::new(Vec::new());
    let file = rig.root().join("a-file");
    std::fs::write(&file, "x").unwrap();
    let missing = rig.root().join("missing");
    let before = snapshot(rig.root());
    for raw in [
        json!("relative/agent"),
        json!(7),
        json!(""),
        json!(missing.to_str().unwrap()),
        json!(file.to_str().unwrap()),
    ] {
        let got = err_parts(rig.install(json!({ "agent_dir": raw })));
        assert_eq!(
            got,
            (
                -32602,
                format!(
                    "invalid params: Invalid 'agent_dir' value: {raw}. Use the absolute path of an existing directory."
                )
            ),
            "{raw}"
        );
    }
    assert_eq!(rig.fake.calls(), Vec::new());
    assert_eq!(snapshot(rig.root()), before);
}

#[test]
fn install_runs_pi_install_then_pi_list_with_the_fixed_argv_cwd_and_environment() {
    // 인자가 있으면 그 값이 자식 환경에 들어간다.
    let rig = Rig::new(Vec::new());
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(install_ok(&rig.package_text()));
    let agent = rig.agent();
    let got = rig.install(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(got, rig.install_reply(Some(&agent), &write_order(), &[]));
    assert_eq!(rig.fake.calls(), rig.install_calls(Some(&agent)));

    // 인자가 없으면 agent dir을 넣지도 지우지도 않는다(플러그인 환경을 그대로 물려준다).
    let rig = Rig::new(Vec::new());
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(install_ok(&rig.package_text()));
    let got = rig.install(json!({})).unwrap();
    assert_eq!(got, rig.install_reply(None, &write_order(), &[]));
    let calls = rig.fake.calls();
    assert_eq!(calls, rig.install_calls(None));
    for call in calls {
        assert!(
            !call.env.remove.contains(&"PI_CODING_AGENT_DIR")
                && call
                    .env
                    .set
                    .iter()
                    .all(|(k, _)| *k != "PI_CODING_AGENT_DIR"),
            "{call:?}"
        );
    }
}

#[test]
fn a_first_install_writes_the_manifest_and_every_extension_file_with_the_entry_last() {
    let rig = Rig::new(Vec::new());
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(install_ok(&rig.package_text()));
    let before = snapshot(rig.root());
    assert!(!rig.data().exists(), "the data directory starts absent");
    let agent = rig.agent();
    let before = {
        let mut b = before;
        b.insert(PathBuf::from("agent"), Node::Dir);
        b
    };
    let got = rig.install(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(got, rig.install_reply(Some(&agent), &write_order(), &[]));
    assert_eq!(snapshot(rig.root()), rig.with_package(before));
    assert_eq!(write_order().first(), Some(&"package.json"));
    assert_eq!(write_order().last(), Some(&"index.ts"));
}

#[test]
fn a_second_install_with_the_same_bytes_writes_nothing_and_still_registers() {
    let rig = Rig::new(Vec::new());
    let p = rig.package_text();
    rig.fake.steps.lock().unwrap().extend(install_ok(&p));
    rig.fake.steps.lock().unwrap().extend(install_ok(&p));
    let agent = rig.agent();
    rig.install(json!({ "agent_dir": agent })).unwrap();
    let old = SystemTime::now() - Duration::from_secs(3600);
    for name in write_order() {
        set_old_mtime(&rig.package().join(name), old);
        assert_eq!(mtime(&rig.package().join(name)), old, "{name} moved back");
    }
    let before = snapshot(rig.root());
    let got = rig.install(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(got, rig.install_reply(Some(&agent), &[], &[]));
    for name in write_order() {
        assert_eq!(
            mtime(&rig.package().join(name)),
            old,
            "{name} not rewritten"
        );
    }
    assert_eq!(snapshot(rig.root()), before);
    let mut calls = rig.install_calls(Some(&agent));
    calls.extend(rig.install_calls(Some(&agent)));
    assert_eq!(
        rig.fake.calls(),
        calls,
        "pi runs again on the second install"
    );
}

#[test]
fn an_install_after_a_change_writes_only_the_changed_assets_and_keeps_unknown_files() {
    let rig = Rig::new(Vec::new());
    let p = rig.package_text();
    rig.fake.steps.lock().unwrap().extend(install_ok(&p));
    rig.fake.steps.lock().unwrap().extend(install_ok(&p));
    let agent = rig.agent();
    rig.install(json!({ "agent_dir": agent })).unwrap();
    let edited = write_order()[1];
    std::fs::write(rig.package().join(edited), "edited by the user").unwrap();
    std::fs::remove_file(rig.package().join("package.json")).unwrap();
    std::fs::write(rig.package().join("notes.txt"), "mine").unwrap();
    assert!(!rig.package().join("package.json").exists());
    let mut want = snapshot(rig.root());
    let got = rig.install(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(
        got,
        rig.install_reply(Some(&agent), &["package.json", edited], &[])
    );
    for name in ["package.json", edited] {
        want.insert(
            Path::new("data/pi-package").join(name),
            Node::File(asset_bytes(name)),
        );
    }
    assert_eq!(snapshot(rig.root()), want);
}

/// 거절하는 트리 하나: 만들고, 만든 것이 실제로 거절 대상인지 확인한 뒤 기대 문구를 돌려준다.
#[cfg(unix)]
type Refusal = fn(&Rig) -> String;

#[cfg(unix)]
fn refusing_trees() -> Vec<(&'static str, Refusal)> {
    use std::os::unix::fs::symlink;
    fn user_dir(rig: &Rig) -> PathBuf {
        let user = rig.root().join("user");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(user.join("keep.txt"), "user bytes").unwrap();
        user
    }
    fn is_link(path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
    }
    vec![
        ("package dir is a link", |rig| {
            std::fs::create_dir_all(rig.data()).unwrap();
            symlink(user_dir(rig), rig.package()).unwrap();
            assert!(is_link(&rig.package()));
            format!(
                "Refusing to use {}: it is a symbolic link.",
                rig.package().display()
            )
        }),
        ("package dir is a file", |rig| {
            std::fs::create_dir_all(rig.data()).unwrap();
            std::fs::write(rig.package(), "a file").unwrap();
            assert!(rig.package().is_file());
            format!(
                "Refusing to use {}: it is not a directory.",
                rig.package().display()
            )
        }),
        ("data dir is a link", |rig| {
            symlink(user_dir(rig), rig.data()).unwrap();
            assert!(is_link(&rig.data()));
            format!(
                "Refusing to use {}: it is a symbolic link.",
                rig.data().display()
            )
        }),
        ("an asset is a link", |rig| {
            std::fs::create_dir_all(rig.package()).unwrap();
            let target = user_dir(rig).join("keep.txt");
            symlink(target, rig.package().join("index.ts")).unwrap();
            assert!(is_link(&rig.package().join("index.ts")));
            format!(
                "Refusing to use {}: it is a symbolic link.",
                rig.package().join("index.ts").display()
            )
        }),
        ("an unknown name is a link", |rig| {
            std::fs::create_dir_all(rig.package()).unwrap();
            symlink(user_dir(rig), rig.package().join("mine")).unwrap();
            assert!(is_link(&rig.package().join("mine")));
            format!(
                "Refusing to use {}: it is a symbolic link.",
                rig.package().join("mine").display()
            )
        }),
        ("a link in a subfolder", |rig| {
            let sub = rig.package().join("sub").join("deeper");
            std::fs::create_dir_all(&sub).unwrap();
            symlink(user_dir(rig), sub.join("away")).unwrap();
            assert!(is_link(&sub.join("away")));
            format!(
                "Refusing to use {}: it is a symbolic link.",
                sub.join("away").display()
            )
        }),
        ("an asset name is a folder", |rig| {
            std::fs::create_dir_all(rig.package().join("index.ts")).unwrap();
            assert!(rig.package().join("index.ts").is_dir());
            format!(
                "Refusing to use {}: it is not a regular file.",
                rig.package().join("index.ts").display()
            )
        }),
    ]
}

#[cfg(unix)]
#[test]
fn install_refuses_links_and_unexpected_kinds_without_running_pi_or_writing() {
    for (case, build) in refusing_trees() {
        let rig = Rig::new(Vec::new());
        let agent = rig.agent();
        let message = build(&rig);
        let before = snapshot(rig.root());
        let got = err_parts(rig.install(json!({ "agent_dir": agent })));
        assert_eq!(got, (-32000, message), "{case}");
        assert_eq!(rig.fake.calls(), Vec::new(), "{case}");
        assert_eq!(snapshot(rig.root()), before, "{case}");
    }
}

/// 실제 실행의 임시 이름 조각은 부를 때마다 새 값이다. 다른 시험은 가짜 조각을 쓴다.
#[test]
fn the_real_temp_name_part_is_new_each_time() {
    let first = OsSystem.token();
    let second = OsSystem.token();
    assert_ne!(first, second);
    for part in [&first, &second] {
        assert_eq!(part.len(), 32, "{part}");
        assert!(part.chars().all(|c| c.is_ascii_hexdigit()), "{part}");
    }
}

#[test]
fn temp_names_are_new_each_call_and_a_user_file_with_that_name_is_left_alone() {
    let rig = Rig::new(Vec::new());
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(install_ok(&rig.package_text()));
    rig.fake
        .tokens
        .lock()
        .unwrap()
        .extend(["taken".to_owned(), "fresh".to_owned()]);
    std::fs::create_dir_all(rig.package()).unwrap();
    let user = rig.package().join(".package.json.tasty-tmp-taken");
    std::fs::write(&user, "a user file with the temp pattern").unwrap();
    let agent = rig.agent();
    let before = snapshot(rig.root());
    let got = rig.install(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(got, rig.install_reply(Some(&agent), &write_order(), &[]));
    // 이 호출의 임시 파일은 남지 않고, 같은 이름의 사용자 파일은 그대로다.
    assert_eq!(snapshot(rig.root()), rig.with_package(before.clone()));
    assert_eq!(
        rig.fake.tokens.lock().unwrap().len(),
        0,
        "both names were tried"
    );
    // uninstall은 그 이름을 자산으로 보지 않는다: 남기고 알린다.
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(uninstall_ok(&rig.package_text()));
    let got = rig.uninstall(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(
        got,
        rig.uninstall_reply(
            Some(&agent),
            true,
            &[],
            &delete_order(),
            &[".package.json.tasty-tmp-taken"],
            false,
            &[]
        )
    );
    assert_eq!(snapshot(rig.root()), before);
}

#[test]
fn a_failed_write_stops_before_pi_and_a_retry_writes_only_what_is_missing() {
    let dir = test_dir();
    let mut fake = Fake::new(Vec::new());
    fake.fail_create = Some((2, io::ErrorKind::PermissionDenied));
    let rig = Rig::in_dir(dir, fake, Duration::from_secs(30));
    let agent = rig.agent();
    let before = snapshot(rig.root());
    let second = write_order()[1];
    let got = err_parts(rig.install(json!({ "agent_dir": agent })));
    assert_eq!(
        got,
        (
            -32000,
            format!(
                "Could not write {}: {}",
                rig.package().join(second).display(),
                io::Error::from(io::ErrorKind::PermissionDenied)
            )
        )
    );
    assert_eq!(
        rig.fake.calls(),
        Vec::new(),
        "no pi before every file is in place"
    );
    let mut want = before.clone();
    want.insert(PathBuf::from("data"), Node::Dir);
    want.insert(PathBuf::from("data/pi-package"), Node::Dir);
    want.insert(
        PathBuf::from("data/pi-package/package.json"),
        Node::File(asset_bytes("package.json")),
    );
    assert_eq!(
        snapshot(rig.root()),
        want,
        "only the first asset, no temp file"
    );

    let Rig { dir, .. } = rig;
    let rig = Rig::in_dir(dir, Fake::new(Vec::new()), Duration::from_secs(30));
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(install_ok(&rig.package_text()));
    let got = rig.install(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(
        got,
        rig.install_reply(Some(&agent), &write_order()[1..], &[])
    );
    assert_eq!(snapshot(rig.root()), rig.with_package(before));
    assert_eq!(rig.fake.calls(), rig.install_calls(Some(&agent)));
}

#[test]
fn a_write_failing_after_the_temp_file_exists_removes_only_that_temp_file() {
    for failing in ["fill", "rename"] {
        let dir = test_dir();
        let mut fake = Fake::new(Vec::new());
        match failing {
            "fill" => fake.fail_fill = Some((2, io::ErrorKind::StorageFull)),
            _ => fake.fail_rename = Some((2, io::ErrorKind::PermissionDenied)),
        }
        let kind = fake.fail_fill.or(fake.fail_rename).unwrap().1;
        let rig = Rig::in_dir(dir, fake, Duration::from_secs(30));
        let agent = rig.agent();
        let second = write_order()[1];
        std::fs::create_dir_all(rig.package()).unwrap();
        // 다른 실행이 남긴 같은 꼴의 임시 파일과 사용자 파일은 이 호출의 것이 아니다.
        let stale = rig.package().join(format!(".{second}.tasty-tmp-stale"));
        std::fs::write(&stale, "left by another run").unwrap();
        std::fs::write(rig.package().join("notes.txt"), "mine").unwrap();
        let before = snapshot(rig.root());
        let got = err_parts(rig.install(json!({ "agent_dir": agent })));
        assert_eq!(
            got,
            (
                -32000,
                format!(
                    "Could not write {}: {}",
                    rig.package().join(second).display(),
                    io::Error::from(kind)
                )
            ),
            "{failing}"
        );
        let created = rig.fake.created.lock().unwrap().clone();
        assert_eq!(created.len(), 2, "{failing}: {created:?}");
        let mine = &created[1];
        assert_eq!(mine.parent(), Some(rig.package().as_path()), "{failing}");
        assert!(
            mine.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with(&format!(".{second}.tasty-tmp-")),
            "{failing}: {mine:?}"
        );
        assert_ne!(mine, &stale, "{failing}");
        assert_eq!(*rig.fake.fills.lock().unwrap(), 2, "{failing}");
        let renames = if failing == "fill" { 1 } else { 2 };
        assert_eq!(*rig.fake.renames.lock().unwrap(), renames, "{failing}");
        assert_eq!(rig.fake.calls(), Vec::new(), "{failing}: no pi");
        let mut want = before;
        want.insert(
            PathBuf::from("data/pi-package/package.json"),
            Node::File(asset_bytes("package.json")),
        );
        assert_eq!(
            snapshot(rig.root()),
            want,
            "{failing}: only this call's temp file is gone"
        );
    }
}

#[cfg(unix)]
#[test]
fn pi_is_found_once_on_absolute_path_entries_and_used_for_every_call() {
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::new(Vec::new());
    let bin = |name: &str| {
        let dir = rig.root().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    };
    let noexec = bin("noexec");
    std::fs::write(noexec.join("pi"), "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(noexec.join("pi"), std::fs::Permissions::from_mode(0o644)).unwrap();
    let folder = bin("folder");
    std::fs::create_dir_all(folder.join("pi")).unwrap();
    let good = bin("good");
    std::fs::write(good.join("pi"), "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(good.join("pi"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let later = bin("later");
    std::fs::write(later.join("pi"), "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(later.join("pi"), std::fs::Permissions::from_mode(0o755)).unwrap();
    // 상대 항목 `good`은 cwd 기준으로 찾지 않는다.
    let path = std::env::join_paths([
        PathBuf::new(),
        PathBuf::from("good"),
        noexec,
        folder,
        good.clone(),
        later,
    ])
    .unwrap();
    let mut fake = Fake::new(Vec::new());
    fake.vars.insert("PATH", path);
    fake.executables = None;
    assert_eq!(find_pi(&fake), Some(good.join("pi")));

    let Rig { dir, .. } = rig;
    let rig = Rig::in_dir(dir, fake, Duration::from_secs(30));
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(install_ok(&rig.package_text()));
    let agent = rig.agent();
    rig.install(json!({ "agent_dir": agent })).unwrap();
    let exes: Vec<PathBuf> = rig.fake.calls().into_iter().map(|c| c.exe).collect();
    assert_eq!(exes, vec![good.join("pi"), good.join("pi")]);
}

#[test]
fn on_windows_pathext_names_are_tried_in_order_on_absolute_entries() {
    let mut fake = Fake::new(Vec::new());
    fake.platform = Platform::Windows;
    fake.vars
        .insert("PATH", OsString::from(r"C:\tools;relative;;D:\pi"));
    fake.vars.insert("PATHEXT", OsString::from(".EXE;.CMD"));
    fake.executables = Some(BTreeSet::from([
        PathBuf::from("relative").join("pi.EXE"),
        PathBuf::from(r"D:\pi").join("pi.CMD"),
        PathBuf::from(r"D:\pi").join("pi.BAT"),
    ]));
    assert_eq!(find_pi(&fake), Some(PathBuf::from(r"D:\pi").join("pi.CMD")));
    // PATHEXT가 없으면 기본 확장자 목록을 쓴다.
    fake.vars.remove("PATHEXT");
    assert_eq!(find_pi(&fake), Some(PathBuf::from(r"D:\pi").join("pi.BAT")));
}

#[test]
fn without_pi_on_the_path_nothing_is_written() {
    let mut fake = Fake::new(Vec::new());
    fake.executables = Some(BTreeSet::new());
    let rig = Rig::with(fake, Duration::from_secs(30));
    let agent = rig.agent();
    let before = snapshot(rig.root());
    let got = err_parts(rig.install(json!({ "agent_dir": agent })));
    assert_eq!(
        got,
        (
            -32000,
            "pi was not found on the PATH of the Tasty plugin process. Install pi, or start Tasty with pi on its PATH.".to_owned()
        )
    );
    assert_eq!(rig.fake.calls(), Vec::new());
    assert_eq!(snapshot(rig.root()), before);
}

#[test]
fn a_pi_that_cannot_start_is_reported_and_the_written_package_stays() {
    let rig = Rig::new(vec![Step::StartError(io::ErrorKind::PermissionDenied)]);
    let agent = rig.agent();
    let before = snapshot(rig.root());
    let got = err_parts(rig.install(json!({ "agent_dir": agent })));
    assert_eq!(
        got,
        (
            -32000,
            format!(
                "Could not run {}: {}",
                fake_pi().display(),
                io::Error::from(io::ErrorKind::PermissionDenied)
            )
        )
    );
    assert_eq!(rig.fake.calls().len(), 1);
    assert_eq!(snapshot(rig.root()), rig.with_package(before));
}

#[test]
fn a_failing_pi_install_reports_its_exit_code_and_messages_and_skips_the_list() {
    let rig = Rig::new(Vec::new());
    let p = rig.package_text();
    rig.fake.steps.lock().unwrap().push_back(Step::Exit(
        1,
        String::new(),
        format!("Error: Path does not exist: {p}\n"),
    ));
    let agent = rig.agent();
    let before = snapshot(rig.root());
    let got = err_parts(rig.install(json!({ "agent_dir": agent })));
    assert_eq!(
        got,
        (
            -32000,
            format!(
                "pi install failed (exit code 1). pi printed:\nError: Path does not exist: {p}"
            )
        )
    );
    assert_eq!(
        rig.fake.calls(),
        rig.install_calls(Some(&agent))[..1].to_vec()
    );
    assert_eq!(
        snapshot(rig.root()),
        rig.with_package(before),
        "the package stays"
    );
}

#[test]
fn a_pi_call_past_the_limit_is_killed_no_sooner_than_the_limit() {
    let limit = Duration::from_millis(300);
    for (steps, command) in [
        (vec![Step::Hang], "pi install"),
        (
            vec![Step::Exit(0, String::new(), String::new()), Step::Hang],
            "pi list",
        ),
    ] {
        let rig = Rig::with(Fake::new(steps), limit);
        let agent = rig.agent();
        let started = Instant::now();
        let got = err_parts(rig.install(json!({ "agent_dir": agent })));
        let took = started.elapsed();
        assert_eq!(
            got,
            (
                -32000,
                format!(
                    "{command} did not finish within 0.3 seconds and was stopped. pi may already have changed its settings; run the same Tasty command again."
                )
            )
        );
        assert_eq!(rig.fake.killed(), 1, "{command}");
        assert!(took >= limit, "{command} gave up after {took:?}");
        assert!(
            took <= limit + Duration::from_secs(5),
            "{command} took {took:?}"
        );
    }
    let rig = Rig::with(Fake::new(Vec::new()), limit);
    let agent = rig.agent();
    let installed = rig.installed();
    rig.fake.steps.lock().unwrap().push_back(Step::Hang);
    let started = Instant::now();
    let got = err_parts(rig.uninstall(json!({ "agent_dir": agent })));
    let took = started.elapsed();
    assert_eq!(
        got,
        (
            -32000,
            "pi remove did not finish within 0.3 seconds and was stopped. pi may already have changed its settings; run the same Tasty command again.".to_owned()
        )
    );
    assert_eq!(rig.fake.killed(), 1, "pi remove");
    assert!(took >= limit, "pi remove gave up after {took:?}");
    assert!(
        took <= limit + Duration::from_secs(5),
        "pi remove took {took:?}"
    );
    assert_eq!(snapshot(rig.root()), installed, "nothing was deleted");
}

#[test]
fn output_held_open_after_pi_exits_stops_at_the_same_limit_and_frees_the_next_call() {
    let limit = Duration::from_millis(300);
    for (steps, command, exit) in [
        (vec![Step::OpenPipes(2)], "pi install", "exit code 2"),
        (
            vec![
                Step::Exit(0, String::new(), String::new()),
                Step::OpenPipes(0),
            ],
            "pi list",
            "exit code 0",
        ),
    ] {
        let rig = Rig::with(Fake::new(steps), limit);
        let agent = rig.agent();
        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        rig.installer
            .handle(Op::Install, &json!({ "agent_dir": agent }), || {
                ChanReply::boxed(&tx)
            })
            .unwrap();
        let answer = rx.recv_timeout(ANSWER).unwrap();
        let took = started.elapsed();
        assert_eq!(
            err_parts(answer),
            (
                -32000,
                format!(
                    "{command} exited ({exit}), but a process it started kept its output open for more than 0.3 seconds. That process was not stopped."
                )
            )
        );
        assert_eq!(rig.fake.killed(), 0, "{command}: nothing was stopped");
        assert!(took >= limit, "{command} gave up after {took:?}");
        assert!(
            took <= limit + Duration::from_secs(5),
            "{command} took {took:?}"
        );
        rig.fake
            .steps
            .lock()
            .unwrap()
            .extend(install_ok(&rig.package_text()));
        assert_eq!(
            rig.install(json!({ "agent_dir": agent })).unwrap(),
            rig.install_reply(Some(&agent), &[], &[]),
            "{command}: the next call is not refused as busy"
        );
        assert_eq!(rig.fake.steps_left(), 0, "{command}");
    }
}

/// 실제 프로세스가 끝날 때까지 기다린다.
#[cfg(unix)]
fn wait_exit(child: &mut Box<dyn Running>) -> Exit {
    let deadline = Instant::now() + ANSWER;
    loop {
        if let Some(exit) = child.try_wait().unwrap() {
            return exit;
        }
        assert!(Instant::now() < deadline, "the shell did not exit");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// 셸이 남긴 백그라운드 프로세스. 번호는 `pid_file`에 있고, 명령 줄에는 이 시험만의 표지 `marker`가
/// 들어 있다. 시험이 단언에서 멈춰도 정리한다. 신호는 프로세스 목록이 그 번호를 아직 이 시험의
/// 프로세스로 보여 줄 때만 보낸다. 목록을 읽지 못하면 신호 없이 정리 실패로 드러낸다.
#[cfg(unix)]
struct Leftover {
    pid_file: PathBuf,
    marker: String,
    stopped: bool,
}

#[cfg(unix)]
impl Leftover {
    /// 아직 이 시험의 프로세스면 끝내고 끝난 것을 확인한다. 이미 끝났으면 신호를 보내지 않는다.
    fn stop(&mut self) -> Result<(), String> {
        self.stopped = true;
        let pid = std::fs::read_to_string(&self.pid_file)
            .map_err(|e| format!("could not read {}: {e}", self.pid_file.display()))?;
        let pid: u32 = pid
            .trim()
            .parse()
            .map_err(|e| format!("{pid:?} is not a process id: {e}"))?;
        if !ours_running(pid, &self.marker).map_err(|e| format!("no signal was sent: {e}"))? {
            return Ok(());
        }
        let killed = std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .output()
            .map_err(|e| format!("could not run kill: {e}"))?;
        let killed = format!(
            "{} {}",
            killed.status,
            String::from_utf8_lossy(&killed.stderr).trim()
        );
        let deadline = Instant::now() + ANSWER;
        loop {
            match ours_running(pid, &self.marker) {
                Ok(false) => return Ok(()),
                Ok(true) if Instant::now() >= deadline => {
                    return Err(format!(
                        "kill -KILL {pid} gave {killed}, and it still runs after {ANSWER:?}"
                    ));
                }
                Ok(true) => std::thread::sleep(Duration::from_millis(5)),
                Err(e) => return Err(format!("kill -KILL {pid} gave {killed}, and then {e}")),
            }
        }
    }
}

#[cfg(unix)]
impl Drop for Leftover {
    fn drop(&mut self) {
        if self.stopped {
            return;
        }
        if let Err(e) = self.stop() {
            let message = format!("the background process was not cleaned up: {e}");
            // 이미 패닉 중이면 두 번째 패닉 대신 알리기만 한다.
            if std::thread::panicking() {
                eprintln!("{message}");
            } else {
                panic!("{message}");
            }
        }
    }
}

/// `ps -A -ww`로 읽은 프로세스 목록(번호 → (상태, 명령 줄)). ps가 성공하고 목록에 이 시험 프로세스 자신이
/// 있을 때만 목록으로 친다. 그래서 ps를 돌리지 못했거나 실패했거나 다른 것을 찍으면 오류다. 대상이
/// 없을 때의 ps 종료 코드는 시스템마다 달라 그것을 "없음"으로 읽지 않는다. `-ww`는 명령 줄이 터미널
/// 폭이나 `COLUMNS`에 맞춰 잘리지 않게 한다.
#[cfg(unix)]
fn processes() -> Result<BTreeMap<u32, (String, String)>, String> {
    let out = std::process::Command::new("ps")
        .args(["-A", "-ww", "-o", "pid=", "-o", "stat=", "-o", "args="])
        .output()
        .map_err(|e| format!("could not run ps: {e}"))?;
    let mut rows = BTreeMap::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let Some((pid, rest)) = line.trim_start().split_once(char::is_whitespace) else {
            continue;
        };
        let rest = rest.trim_start();
        let (stat, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        if let Ok(pid) = pid.parse() {
            rows.insert(pid, (stat.to_owned(), args.trim_start().to_owned()));
        }
    }
    if !out.status.success() || !rows.contains_key(&std::process::id()) {
        return Err(format!(
            "ps -A -ww did not list the processes: {}, {} rows, stderr {:?}",
            out.status,
            rows.len(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(rows)
}

/// `pid`가 아직 이 시험의 프로세스인지: 목록에 있고, 좀비가 아니고, 명령 줄에 `marker`가 있다. 다른
/// 행이면 그 번호는 다른 프로세스의 것이다.
#[cfg(unix)]
fn ours_running(pid: u32, marker: &str) -> Result<bool, String> {
    Ok(processes()?
        .get(&pid)
        .is_some_and(|(stat, args)| !stat.starts_with('Z') && args.contains(marker)))
}

#[cfg(unix)]
#[test]
fn collecting_the_output_of_a_real_process_stops_at_the_deadline() {
    let dir = test_dir();
    let env = crate::install::child_env(None);
    // 남길 sleep은 이 시험 폴더 이름을 딴 폴더의 링크로 띄워, 명령 줄에 그 이름이 실리게 한다.
    let token = format!(
        "bg-{}",
        dir.path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .trim_start_matches('.')
    );
    // 가짜 pi들처럼 시스템 도구는 절대 경로로 쓴다.
    let sleep = Path::new("/bin/sleep");
    assert!(
        sleep.is_file(),
        "this test runs /bin/sleep, which is not a file here"
    );
    std::fs::create_dir(dir.path().join(&token)).unwrap();
    std::os::unix::fs::symlink(sleep, dir.path().join(&token).join("sleep")).unwrap();
    let mut leftover = Leftover {
        pid_file: dir.path().join("bg.pid"),
        marker: format!("{token}/sleep"),
        stopped: false,
    };
    let script = format!("printf started; ./{token}/sleep 3 & printf %s $! > bg.pid; exit 0");
    let mut child = OsSystem
        .spawn(Path::new("/bin/sh"), &["-c", &script], dir.path(), &env)
        .unwrap();
    assert_eq!(wait_exit(&mut child), Exit::Code(0));
    let wait = Duration::from_millis(200);
    let started = Instant::now();
    let got = child.output(started + wait);
    let took = started.elapsed();
    // 단언보다 먼저, 아직 이 시험의 sleep이면 저장한 번호로 끝내고 끝난 것을 본다.
    if let Err(e) = leftover.stop() {
        panic!("the background sleep was not cleaned up: {e}");
    }
    assert_eq!(got, None, "the background sleep still holds the pipes");
    assert!(took >= wait, "gave up after {took:?}");
    assert!(took <= wait + Duration::from_secs(2), "took {took:?}");

    // 남긴 프로세스가 없으면 출력 전체를 받는다.
    let mut child = OsSystem
        .spawn(
            Path::new("/bin/sh"),
            &["-c", "printf out; printf err >&2"],
            dir.path(),
            &env,
        )
        .unwrap();
    assert_eq!(wait_exit(&mut child), Exit::Code(0));
    assert_eq!(
        child.output(Instant::now() + ANSWER),
        Some((b"out".to_vec(), b"err".to_vec()))
    );
}

/// 미룬 답을 채널로 넘기는 기록기. 답하지 않고 버려지면 그 사실을 넘긴다.
struct ChanReply {
    tx: mpsc::Sender<Result<Value, IpcMethodError>>,
    sent: bool,
}

impl ChanReply {
    fn boxed(tx: &mpsc::Sender<Result<Value, IpcMethodError>>) -> Option<Box<dyn Reply>> {
        Some(Box::new(Self {
            tx: tx.clone(),
            sent: false,
        }))
    }
}

impl Reply for ChanReply {
    fn send(mut self: Box<Self>, result: Result<Value, IpcMethodError>) {
        self.sent = true;
        self.tx.send(result).unwrap();
    }
}

impl Drop for ChanReply {
    fn drop(&mut self) {
        if !self.sent {
            let dropped = self
                .tx
                .send(Err(IpcMethodError::new("dropped without an answer")));
            drop(dropped);
        }
    }
}

const ANSWER: Duration = Duration::from_secs(10);

#[test]
fn a_deferred_install_answers_once_from_another_thread() {
    let rig = Rig::new(Vec::new());
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(install_ok(&rig.package_text()));
    let agent = rig.agent();
    let (tx, rx) = mpsc::channel();
    let returned = rig
        .installer
        .handle(Op::Install, &json!({ "agent_dir": agent }), || {
            ChanReply::boxed(&tx)
        });
    drop(tx);
    assert_eq!(
        returned.unwrap(),
        Value::Null,
        "the worker's value is not the answer"
    );
    let answer = rx.recv_timeout(ANSWER).unwrap();
    assert_eq!(
        answer.unwrap(),
        rig.install_reply(Some(&agent), &write_order(), &[])
    );
    assert_eq!(
        rx.recv_timeout(ANSWER).unwrap_err(),
        mpsc::RecvTimeoutError::Disconnected,
        "exactly one answer"
    );
}

#[test]
fn a_deferred_install_that_dies_answers_with_an_error_and_frees_the_next_call() {
    let rig = Rig::new(vec![Step::Panic]);
    let agent = rig.agent();
    let (tx, rx) = mpsc::channel();
    rig.installer
        .handle(Op::Install, &json!({ "agent_dir": agent }), || {
            ChanReply::boxed(&tx)
        })
        .unwrap();
    drop(tx);
    let answer = rx.recv_timeout(ANSWER).unwrap();
    assert_eq!(err_parts(answer).1, "dropped without an answer");
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(install_ok(&rig.package_text()));
    let got = rig.install(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(got, rig.install_reply(Some(&agent), &[], &[]));
}

#[test]
fn a_second_package_command_while_one_runs_is_refused_at_once() {
    let rig = Rig::new(Vec::new());
    let p = rig.package_text();
    let (go, gate) = mpsc::channel();
    {
        let mut steps = rig.fake.steps.lock().unwrap();
        steps.push_back(Step::Gate(gate, format!("Installed {p}\n")));
        steps.push_back(Step::Exit(0, listed(&p), String::new()));
    }
    let agent = rig.agent();
    let (tx, rx) = mpsc::channel();
    rig.installer
        .handle(Op::Install, &json!({ "agent_dir": agent }), || {
            ChanReply::boxed(&tx)
        })
        .unwrap();
    let deadline = Instant::now() + ANSWER;
    while rig.fake.calls().is_empty() {
        assert!(
            Instant::now() < deadline,
            "the first install did not start pi"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let started = Instant::now();
    let got = err_parts(rig.install(json!({ "agent_dir": agent })));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "refused without waiting"
    );
    assert_eq!(
        got,
        (
            -32000,
            "Another pi install or uninstall is still running. Try again when it finishes."
                .to_owned()
        )
    );
    let got = err_parts(rig.uninstall(json!({ "agent_dir": agent })));
    assert_eq!(
        got,
        (
            -32000,
            "Another pi install or uninstall is still running. Try again when it finishes."
                .to_owned()
        )
    );
    assert_eq!(rig.fake.calls().len(), 1, "the refused calls ran no pi");
    go.send(()).unwrap();
    let answer = rx.recv_timeout(ANSWER).unwrap();
    assert_eq!(
        answer.unwrap(),
        rig.install_reply(Some(&agent), &write_order(), &[])
    );
    rig.fake.steps.lock().unwrap().extend(install_ok(&p));
    assert_eq!(
        rig.install(json!({ "agent_dir": agent })).unwrap(),
        rig.install_reply(Some(&agent), &[], &[])
    );
    assert_eq!(rig.fake.steps_left(), 0);
}

#[test]
fn the_list_reading_takes_only_a_path_line_of_the_user_section() {
    let p = "/x/data/pi-package";
    let u = Platform::Unix;
    let cases: Vec<(String, Option<Listed>)> = vec![
        (listed(p), Some(Listed::Registered)),
        (
            format!("User packages:\n  ../a (filtered)\n    {p}\n"),
            Some(Listed::Registered),
        ),
        (
            "User packages:\n  ../a\n    /x/data/./sub/../pi-package/\n".to_owned(),
            Some(Listed::Registered),
        ),
        (
            "User packages:\n  ../a\n    ../data/pi-package\n".to_owned(),
            Some(Listed::Registered),
        ),
        (
            format!(
                "User packages:\n  npm:foo\n    /other\n\nProject packages:\n  ../p\n    {p}\n"
            ),
            Some(Listed::NotRegistered),
        ),
        (
            format!("User packages:\n  {p}\n    /x/elsewhere\n"),
            Some(Listed::NotRegistered),
        ),
        (
            format!("User packages:\n  {p}\n"),
            Some(Listed::NotRegistered),
        ),
        (
            "No packages installed.\n".to_owned(),
            Some(Listed::NotRegistered),
        ),
        (format!("    {p}\n"), None),
        (format!("User packages:\n    {p}\n"), None),
        (format!("Packages:\n  ../a\n    {p}\n"), None),
        (format!("User packages:\n  ../a\n   {p}\n"), None),
        ("Installed something\n".to_owned(), None),
    ];
    for (stdout, want) in cases {
        assert_eq!(read_list(&stdout, p, "/x/cwd", u), want, "{stdout}");
    }
    let w = Platform::Windows;
    assert_eq!(
        read_list(
            "User packages:\n  ..\\data\n    C:\\Data\\PI-Package\\\n",
            r"c:\data\pi-package",
            r"c:\base",
            w
        ),
        Some(Listed::Registered)
    );
    assert_eq!(
        read_list(
            "User packages:\n  x\n    ..\\data\\pi-package\n",
            r"C:\data\pi-package",
            r"c:\base",
            w
        ),
        Some(Listed::Registered)
    );
}

#[test]
fn install_trusts_only_a_list_it_can_read() {
    let ansi = |p: &str| {
        format!("\u{1b}[1mUser packages:\u{1b}[22m\n  ../src\n\u{1b}[2m    {p}\u{1b}[22m\n")
    };
    // 제어열은 떼고 읽는다.
    let rig = Rig::new(Vec::new());
    let p = rig.package_text();
    {
        let mut steps = rig.fake.steps.lock().unwrap();
        steps.push_back(Step::Exit(0, format!("Installed {p}\n"), String::new()));
        steps.push_back(Step::Exit(0, ansi(&p), String::new()));
    }
    let agent = rig.agent();
    assert_eq!(
        rig.install(json!({ "agent_dir": agent })).unwrap(),
        rig.install_reply(Some(&agent), &write_order(), &[])
    );

    let warning =
        "Warning (package command, global settings): Unexpected token / in JSON at position 4";
    for (list, want) in [
        (
            Step::Exit(1, String::new(), "Error: boom\n".to_owned()),
            "Could not read the package state from pi list (exit code 1). pi install printed:\nan install note\npi list printed:\n\nError: boom",
        ),
        (
            Step::Exit(
                0,
                "No packages installed.\n".to_owned(),
                format!("{warning}\n"),
            ),
            "",
        ),
        (
            Step::Exit(
                0,
                "User packages:\n  ../a\n  surprise\n   odd\n".to_owned(),
                String::new(),
            ),
            "Could not read the package state from pi list (exit code 0). pi install printed:\nan install note\npi list printed:\nUser packages:\n  ../a\n  surprise\n   odd\n",
        ),
    ] {
        let rig = Rig::new(Vec::new());
        let p = rig.package_text();
        {
            let mut steps = rig.fake.steps.lock().unwrap();
            steps.push_back(Step::Exit(
                0,
                format!("Installed {p}\n"),
                "an install note\n".to_owned(),
            ));
            steps.push_back(list);
        }
        let agent = rig.agent();
        let want = if want.is_empty() {
            format!(
                "Could not read the package state from pi list (exit code 0). pi install printed:\nan install note\npi list printed:\nNo packages installed.\n{warning}"
            )
        } else {
            want.to_owned()
        };
        assert_eq!(
            err_parts(rig.install(json!({ "agent_dir": agent }))),
            (-32000, want)
        );
        assert_eq!(rig.fake.calls(), rig.install_calls(Some(&agent)));
    }
}

#[test]
fn placeholder_text_in_pi_output_and_paths_is_shown_as_it_is() {
    // 앞 명령의 stderr와 list의 두 출력에 자리표시자 글자가 들어 있다.
    let install_note = "install says {stderr} and {list_stderr}\n";
    let list_out = "User packages:\n  {stderr}\n   {list_stdout} odd\n";
    let list_err = "list says {path} {exit} {command}\n";
    let rig = Rig::new(Vec::new());
    let p = rig.package_text();
    {
        let mut steps = rig.fake.steps.lock().unwrap();
        steps.push_back(Step::Exit(
            0,
            format!("Installed {p}\n"),
            install_note.to_owned(),
        ));
        steps.push_back(Step::Exit(0, list_out.to_owned(), list_err.to_owned()));
    }
    let agent = rig.agent();
    assert_eq!(
        err_parts(rig.install(json!({ "agent_dir": agent }))),
        (
            -32000,
            "Could not read the package state from pi list (exit code 0). pi install printed:\ninstall says {stderr} and {list_stderr}\npi list printed:\nUser packages:\n  {stderr}\n   {list_stdout} odd\nlist says {path} {exit} {command}".to_owned()
        )
    );

    // 등록이 보이지 않는 경우도 같다.
    let rig = Rig::new(Vec::new());
    let p = rig.package_text();
    {
        let mut steps = rig.fake.steps.lock().unwrap();
        steps.push_back(Step::Exit(
            0,
            format!("Installed {p}\n"),
            install_note.to_owned(),
        ));
        steps.push_back(Step::Exit(
            0,
            "No packages installed.\n".to_owned(),
            list_err.to_owned(),
        ));
    }
    let agent = rig.agent();
    assert_eq!(
        err_parts(rig.install(json!({ "agent_dir": agent }))),
        (
            -32000,
            format!(
                "pi install finished, but pi list does not show {p}, so the package is not registered. pi install printed:\ninstall says {{stderr}} and {{list_stderr}}\npi list printed:\nNo packages installed.\nlist says {{path}} {{exit}} {{command}}"
            )
        )
    );

    // 경로에 든 자리표시자 글자도 그대로 싣는다.
    let outer = test_dir();
    let dir = tempfile::Builder::new()
        .prefix("x{error}{path}")
        .tempdir_in(outer.path())
        .unwrap();
    let mut fake = Fake::new(Vec::new());
    fake.fail_create = Some((1, io::ErrorKind::PermissionDenied));
    let rig = Rig::in_dir(dir, fake, Duration::from_secs(30));
    let agent = rig.agent();
    let target = rig.package().join("package.json");
    assert!(target.to_str().unwrap().contains("{error}{path}"));
    assert_eq!(
        err_parts(rig.install(json!({ "agent_dir": agent }))),
        (
            -32000,
            format!(
                "Could not write {}: {}",
                target.display(),
                io::Error::from(io::ErrorKind::PermissionDenied)
            )
        )
    );
    drop(rig);
    drop(outer);
}

#[test]
fn fill_in_replaces_only_the_placeholders_of_the_template() {
    use crate::install::fill_in;
    assert_eq!(
        fill_in(
            "{a}-{b}-{a}{c}",
            &[("{a}", "{b}"), ("{b}", "{a}{c}"), ("{c}", "")]
        ),
        "{b}-{a}{c}-{b}"
    );
    assert_eq!(fill_in("no keys {x} é", &[("{a}", "1")]), "no keys {x} é");
    assert_eq!(fill_in("", &[("{a}", "1")]), "");
}

#[test]
fn an_install_that_pi_did_not_save_is_not_a_success() {
    let rig = Rig::new(Vec::new());
    let p = rig.package_text();
    let warning =
        "Warning (package command, global settings): Unexpected token / in JSON at position 4";
    {
        let mut steps = rig.fake.steps.lock().unwrap();
        steps.push_back(Step::Exit(
            0,
            format!("Installed {p}\n"),
            format!("{warning}\n"),
        ));
        steps.push_back(Step::Exit(
            0,
            "No packages installed.\n".to_owned(),
            "a list note\n".to_owned(),
        ));
    }
    let agent = rig.agent();
    assert_eq!(
        err_parts(rig.install(json!({ "agent_dir": agent }))),
        (
            -32000,
            format!(
                "pi install finished, but pi list does not show {p}, so the package is not registered. pi install printed:\n{warning}\npi list printed:\nNo packages installed.\na list note"
            )
        )
    );

    // 등록이 보이면 성공이고 install의 stderr 줄을 응답에 싣는다.
    let rig = Rig::new(Vec::new());
    let p = rig.package_text();
    {
        let mut steps = rig.fake.steps.lock().unwrap();
        steps.push_back(Step::Exit(
            0,
            format!("Installed {p}\n"),
            "Warning: a project resource was skipped\n".to_owned(),
        ));
        steps.push_back(Step::Exit(0, listed(&p), String::new()));
    }
    let agent = rig.agent();
    assert_eq!(
        rig.install(json!({ "agent_dir": agent })).unwrap(),
        rig.install_reply(
            Some(&agent),
            &write_order(),
            &["Warning: a project resource was skipped"]
        )
    );
}

/// 사용자 파일이 든 agent dir.
fn user_agent_dir(root: &Path) -> PathBuf {
    let agent = root.join("agent");
    for (rel, text) in [
        ("settings.json", "{\n    \"packages\": [\"npm:other\"]\n}\n"),
        ("auth.json", "{}"),
        ("extensions/my.ts", "export default () => {}"),
        ("extensions/index.ts", "export default () => {}"),
        ("sessions/x.jsonl", "{}\n"),
    ] {
        let path = agent.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    agent
}

#[test]
fn install_never_touches_the_agent_directory() {
    let rig = Rig::new(Vec::new());
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(install_ok(&rig.package_text()));
    let agent = user_agent_dir(rig.root());
    let before = snapshot(&agent);
    rig.install(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(snapshot(&agent), before);
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(uninstall_ok(&rig.package_text()));
    rig.uninstall(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(snapshot(&agent), before);
}

#[test]
fn the_route_sends_install_to_the_installer_and_other_methods_to_the_dispatch() {
    let rig = Rig::new(Vec::new());
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(install_ok(&rig.package_text()));
    let agent = rig.agent();
    let host = crate::handlers_tests::Recorder::ok(json!({}));
    let tr = english();
    let memory = crate::hook::Memory::default();
    let got = crate::route(
        "pi.install",
        &json!({ "agent_dir": agent }),
        &host,
        &tr,
        &memory,
        &rig.installer,
        || None,
    )
    .unwrap();
    assert_eq!(got, rig.install_reply(Some(&agent), &write_order(), &[]));
    assert_eq!(host.calls(), Vec::new(), "no host call");
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(uninstall_ok(&rig.package_text()));
    let got = crate::route(
        "pi.uninstall",
        &json!({ "agent_dir": agent }),
        &host,
        &tr,
        &memory,
        &rig.installer,
        || None,
    )
    .unwrap();
    assert_eq!(
        got,
        rig.uninstall_reply(Some(&agent), true, &[], &delete_order(), &[], true, &[])
    );
    assert_eq!(host.calls(), Vec::new(), "no host call");
    let mut calls = rig.install_calls(Some(&agent));
    calls.extend(rig.uninstall_calls(Some(&agent)));
    assert_eq!(rig.fake.calls(), calls);

    let hook = json!({ "event": "turn-start", "surface": 7, "gen": "0123456789abcdef", "ord": 1 });
    let got = crate::route(
        "pi.hook",
        &hook,
        &host,
        &tr,
        &memory,
        &rig.installer,
        || panic!("only package commands defer"),
    )
    .unwrap();
    assert_eq!(
        got,
        json!({ "ignored": "stale_generation", "host_call_failures": 0 })
    );
    assert_eq!(
        host.calls(),
        vec![(
            "surface.meta.get".to_owned(),
            json!({ "surface_id": 7, "key": "pi-gen" })
        )]
    );
    assert_eq!(rig.fake.calls().len(), 4, "the hook ran no pi");
}

/// 지우는 순서의 자산 이름: 쓰는 순서를 뒤집은 것(진입점 처음, 매니페스트 마지막).
fn delete_order() -> Vec<&'static str> {
    let mut out = write_order();
    out.reverse();
    out
}

fn uninstall_ok(package: &str) -> Vec<Step> {
    vec![
        Step::Exit(0, format!("Removed {package}\n"), String::new()),
        Step::Exit(0, "No packages installed.\n".to_owned(), String::new()),
    ]
}

/// 등록이 없다는 `pi remove`와 비어 있는 `pi list`.
fn uninstall_absent(package: &str) -> Vec<Step> {
    vec![
        Step::Exit(
            1,
            String::new(),
            format!("No matching package found for {package}\n"),
        ),
        Step::Exit(0, "No packages installed.\n".to_owned(), String::new()),
    ]
}

impl Rig {
    fn uninstall(&self, params: Value) -> Result<Value, IpcMethodError> {
        self.installer.handle(Op::Uninstall, &params, || None)
    }

    fn uninstall_calls(&self, agent: Option<&Path>) -> Vec<Call> {
        let mut calls = self.install_calls(agent);
        calls[0].args[0] = "remove".to_owned();
        calls
    }

    #[allow(clippy::too_many_arguments)]
    fn uninstall_reply(
        &self,
        agent: Option<&Path>,
        unregistered: bool,
        restored: &[&str],
        removed: &[&str],
        kept: &[&str],
        folder_removed: bool,
        stderr: &[&str],
    ) -> Value {
        json!({
            "agent_dir": agent,
            "agent_dir_source": if agent.is_some() { "argument" } else { "pi" },
            "path": self.package_text(),
            "unregistered": unregistered,
            "restored": restored,
            "removed": removed,
            "kept": kept,
            "folder_removed": folder_removed,
            "pi_stderr": stderr,
        })
    }

    /// 가짜 pi로 install을 마치고 그 뒤 스냅숏을 돌려준다.
    fn installed(&self) -> BTreeMap<PathBuf, Node> {
        self.fake
            .steps
            .lock()
            .unwrap()
            .extend(install_ok(&self.package_text()));
        let agent = self.agent();
        self.install(json!({ "agent_dir": agent })).unwrap();
        snapshot(self.root())
    }
}

/// 패키지 폴더의 자산만 뺀 스냅숏.
fn without_assets(mut snap: BTreeMap<PathBuf, Node>) -> BTreeMap<PathBuf, Node> {
    for name in write_order() {
        snap.remove(&Path::new("data/pi-package").join(name));
    }
    snap
}

#[test]
fn uninstall_runs_pi_remove_then_pi_list_and_deletes_the_entry_first() {
    let rig = Rig::new(Vec::new());
    let agent = rig.agent();
    let before = snapshot(rig.root());
    rig.installed();
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(uninstall_ok(&rig.package_text()));
    let got = rig.uninstall(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(
        got,
        rig.uninstall_reply(Some(&agent), true, &[], &delete_order(), &[], true, &[])
    );
    assert_eq!(delete_order().first(), Some(&"index.ts"));
    assert_eq!(delete_order().last(), Some(&"package.json"));
    // 데이터 폴더만 남는다.
    let mut want = before;
    want.insert(PathBuf::from("data"), Node::Dir);
    assert_eq!(snapshot(rig.root()), want);
    let mut calls = rig.install_calls(Some(&agent));
    calls.extend(rig.uninstall_calls(Some(&agent)));
    assert_eq!(rig.fake.calls(), calls);
}

#[test]
fn a_missing_registration_still_deletes_but_another_remove_failure_keeps_everything() {
    let rig = Rig::new(Vec::new());
    let agent = rig.agent();
    let installed = rig.installed();
    let p = rig.package_text();
    rig.fake.steps.lock().unwrap().extend(uninstall_absent(&p));
    let got = rig.uninstall(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(
        got,
        rig.uninstall_reply(
            Some(&agent),
            false,
            &[],
            &delete_order(),
            &[],
            true,
            &[&format!("No matching package found for {p}")]
        )
    );
    let mut want = without_assets(installed);
    want.remove(Path::new("data/pi-package"));
    assert_eq!(snapshot(rig.root()), want);

    let rig = Rig::new(Vec::new());
    let agent = rig.agent();
    let installed = rig.installed();
    let broken = "Warning (package command, global settings): Unexpected token / in JSON at position 4\nError: Unexpected token / in JSON at position 4";
    rig.fake
        .steps
        .lock()
        .unwrap()
        .push_back(Step::Exit(1, String::new(), format!("{broken}\n")));
    let got = err_parts(rig.uninstall(json!({ "agent_dir": agent })));
    assert_eq!(
        got,
        (
            -32000,
            format!("pi remove failed (exit code 1). pi printed:\n{broken}")
        )
    );
    assert_eq!(snapshot(rig.root()), installed);
    let mut calls = rig.install_calls(Some(&agent));
    calls.push(rig.uninstall_calls(Some(&agent)).remove(0));
    assert_eq!(rig.fake.calls(), calls, "no list after a failed remove");
}

#[cfg(unix)]
#[test]
fn uninstall_refuses_links_and_unexpected_kinds_before_pi_and_deletes_nothing() {
    for (case, build) in refusing_trees() {
        let rig = Rig::new(Vec::new());
        let agent = rig.agent();
        let message = build(&rig);
        let before = snapshot(rig.root());
        let got = err_parts(rig.uninstall(json!({ "agent_dir": agent })));
        assert_eq!(got, (-32000, message), "{case}");
        assert_eq!(rig.fake.calls(), Vec::new(), "{case}: no remove, no list");
        assert_eq!(snapshot(rig.root()), before, "{case}");
    }
}

#[test]
fn uninstall_deletes_nothing_while_pi_list_still_shows_the_package_or_cannot_be_read() {
    let warning =
        "Warning (package command, global settings): Unexpected token / in JSON at position 4";
    for still_listed in [true, false] {
        let rig = Rig::new(Vec::new());
        let agent = rig.agent();
        let installed = rig.installed();
        let p = rig.package_text();
        let list = if still_listed {
            Step::Exit(0, listed(&p), String::new())
        } else {
            Step::Exit(
                0,
                "No packages installed.\n".to_owned(),
                format!("{warning}\n"),
            )
        };
        {
            let mut steps = rig.fake.steps.lock().unwrap();
            steps.push_back(Step::Exit(
                0,
                format!("Removed {p}\n"),
                "a remove note\n".to_owned(),
            ));
            steps.push_back(list);
        }
        let got = err_parts(rig.uninstall(json!({ "agent_dir": agent })));
        let message = if still_listed {
            format!(
                "pi remove finished, but pi list still shows {p}, so nothing was deleted. pi remove printed:\na remove note"
            )
        } else {
            format!(
                "Could not read the package state from pi list (exit code 0). pi remove printed:\na remove note\npi list printed:\nNo packages installed.\n{warning}"
            )
        };
        assert_eq!(got, (-32000, message), "still listed: {still_listed}");
        assert_eq!(
            snapshot(rig.root()),
            installed,
            "still listed: {still_listed}"
        );
    }
}

#[test]
fn uninstall_fills_the_package_before_the_list_so_pi_can_see_its_path() {
    for case in ["one asset missing", "no package folder", "no data folder"] {
        let rig = Rig::new(Vec::new());
        let agent = rig.agent();
        let before = snapshot(rig.root());
        let restored: Vec<&str> = match case {
            "one asset missing" => {
                rig.installed();
                std::fs::remove_file(rig.package().join("index.ts")).unwrap();
                assert!(!rig.package().join("index.ts").exists());
                vec!["index.ts"]
            }
            "no package folder" => {
                std::fs::create_dir_all(rig.data()).unwrap();
                assert!(!rig.package().exists());
                write_order()
            }
            _ => {
                assert!(!rig.data().exists());
                write_order()
            }
        };
        let p = rig.package_text();
        let seen = Arc::new(Mutex::new(None));
        {
            let seen = Arc::clone(&seen);
            let package = rig.package();
            let mut steps = rig.fake.steps.lock().unwrap();
            steps.push_back(Step::Exit(0, format!("Removed {p}\n"), String::new()));
            steps.push_back(Step::Act(
                Box::new(move || {
                    let present: Vec<bool> = write_order()
                        .iter()
                        .map(|n| package.join(n).is_file())
                        .collect();
                    *seen.lock().unwrap() = Some(present);
                }),
                0,
                "No packages installed.\n".to_owned(),
                String::new(),
            ));
        }
        let got = rig.uninstall(json!({ "agent_dir": agent })).unwrap();
        assert_eq!(
            got,
            rig.uninstall_reply(
                Some(&agent),
                true,
                &restored,
                &delete_order(),
                &[],
                true,
                &[]
            ),
            "{case}"
        );
        assert_eq!(
            *seen.lock().unwrap(),
            Some(vec![true; write_order().len()]),
            "{case}: every asset was there when pi list ran"
        );
        let mut want = before;
        want.insert(PathBuf::from("data"), Node::Dir);
        assert_eq!(snapshot(rig.root()), want, "{case}");
    }
}

#[test]
fn a_package_folder_replaced_during_remove_is_left_alone() {
    let rig = Rig::new(Vec::new());
    let agent = rig.agent();
    rig.installed();
    let p = rig.package_text();
    let package = rig.package();
    let moved = rig.data().join("moved-away");
    {
        let package = package.clone();
        let moved = moved.clone();
        let mut steps = rig.fake.steps.lock().unwrap();
        steps.push_back(Step::Act(
            Box::new(move || {
                std::fs::rename(&package, &moved).unwrap();
                std::fs::create_dir(&package).unwrap();
                std::fs::write(package.join("index.ts"), "someone else's").unwrap();
            }),
            0,
            format!("Removed {p}\n"),
            String::new(),
        ));
        steps.push_back(Step::Exit(
            0,
            "No packages installed.\n".to_owned(),
            String::new(),
        ));
    }
    let got = err_parts(rig.uninstall(json!({ "agent_dir": agent })));
    assert_eq!(
        got,
        (
            -32000,
            format!(
                "The package directory {p} changed while pi was unregistering it, so nothing was deleted. The registration was removed."
            )
        )
    );
    assert!(moved.is_dir(), "the folder was replaced during remove");
    let mut want = BTreeMap::from([
        (PathBuf::from("data/pi-package"), Node::Dir),
        (
            PathBuf::from("data/pi-package/index.ts"),
            Node::File(b"someone else's".to_vec()),
        ),
    ]);
    for name in write_order() {
        want.insert(
            Path::new("data/moved-away").join(name),
            Node::File(asset_bytes(name)),
        );
    }
    want.insert(PathBuf::from("data/moved-away"), Node::Dir);
    want.insert(PathBuf::from("data"), Node::Dir);
    want.insert(PathBuf::from("agent"), Node::Dir);
    assert_eq!(snapshot(rig.root()), want);
}

#[test]
fn a_package_folder_replaced_before_the_restore_is_left_alone() {
    let rig = Rig::new(Vec::new());
    let agent = rig.agent();
    rig.installed();
    std::fs::remove_file(rig.package().join("index.ts")).unwrap();
    let p = rig.package_text();
    let package = rig.package();
    let moved = rig.data().join("moved-away");
    {
        let package = package.clone();
        let moved = moved.clone();
        *rig.fake.before_write.lock().unwrap() = Some(Box::new(move || {
            std::fs::rename(&package, &moved).unwrap();
            std::fs::create_dir(&package).unwrap();
            std::fs::write(package.join("report.ts"), "someone else's").unwrap();
        }));
    }
    rig.fake.steps.lock().unwrap().extend(uninstall_ok(&p));
    let got = err_parts(rig.uninstall(json!({ "agent_dir": agent })));
    assert_eq!(
        got,
        (
            -32000,
            format!(
                "The package directory {p} changed while pi was unregistering it, so nothing was deleted. The registration was removed."
            )
        )
    );
    assert!(
        rig.fake.before_write.lock().unwrap().is_none(),
        "the folder was replaced before the restore"
    );
    assert_eq!(
        rig.fake.calls()[2..].to_vec(),
        rig.uninstall_calls(Some(&agent)),
        "remove and list after the install"
    );
    let mut want = BTreeMap::from([
        (PathBuf::from("agent"), Node::Dir),
        (PathBuf::from("data"), Node::Dir),
        (PathBuf::from("data/pi-package"), Node::Dir),
        (
            PathBuf::from("data/pi-package/report.ts"),
            Node::File(b"someone else's".to_vec()),
        ),
        (
            PathBuf::from("data/pi-package/index.ts"),
            Node::File(asset_bytes("index.ts")),
        ),
        (PathBuf::from("data/moved-away"), Node::Dir),
    ]);
    for name in write_order() {
        if name != "index.ts" {
            want.insert(
                Path::new("data/moved-away").join(name),
                Node::File(asset_bytes(name)),
            );
        }
    }
    assert_eq!(snapshot(rig.root()), want);
}

#[cfg(unix)]
#[test]
fn a_data_folder_turned_into_a_link_during_remove_is_left_alone() {
    let rig = Rig::new(Vec::new());
    let agent = rig.agent();
    let installed = rig.installed();
    let p = rig.package_text();
    let data = rig.data();
    let moved = rig.root().join("data-moved");
    {
        let data = data.clone();
        let moved = moved.clone();
        let mut steps = rig.fake.steps.lock().unwrap();
        steps.push_back(Step::Act(
            Box::new(move || {
                std::fs::rename(&data, &moved).unwrap();
                std::os::unix::fs::symlink(&moved, &data).unwrap();
            }),
            0,
            format!("Removed {p}\n"),
            String::new(),
        ));
        steps.push_back(Step::Exit(
            0,
            "No packages installed.\n".to_owned(),
            String::new(),
        ));
    }
    let got = err_parts(rig.uninstall(json!({ "agent_dir": agent })));
    assert_eq!(
        got,
        (
            -32000,
            format!(
                "The package directory {p} changed while pi was unregistering it, so nothing was deleted. The registration was removed."
            )
        )
    );
    assert_eq!(
        rig.fake.calls()[2..].to_vec(),
        rig.uninstall_calls(Some(&agent)),
        "remove and list after the install"
    );
    let mut want: BTreeMap<PathBuf, Node> = installed
        .into_iter()
        .map(|(rel, node)| match rel.strip_prefix("data") {
            Ok(rest) => (Path::new("data-moved").join(rest), node),
            Err(_) => (rel, node),
        })
        .collect();
    want.insert(PathBuf::from("data-moved"), Node::Dir);
    want.insert(PathBuf::from("data"), Node::Link(moved));
    assert_eq!(snapshot(rig.root()), want);
}

#[test]
fn a_failed_delete_names_what_is_left_and_the_same_command_finishes_it() {
    let rig = Rig::new(Vec::new());
    let agent = rig.agent();
    let installed = rig.installed();
    let Rig { dir, .. } = rig;
    let mut fake = Fake::new(Vec::new());
    fake.fail_remove = Some((1, io::ErrorKind::PermissionDenied));
    let rig = Rig::in_dir(dir, fake, Duration::from_secs(30));
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(uninstall_ok(&rig.package_text()));
    let left: Vec<String> = write_order()
        .iter()
        .map(|n| rig.package().join(n).display().to_string())
        .collect();
    let got = err_parts(rig.uninstall(json!({ "agent_dir": agent })));
    assert_eq!(
        got,
        (
            -32000,
            format!(
                "The registration was removed, but {} could not be deleted: {}. Still present: {}. Run the same Tasty command again to finish.",
                rig.package().join("index.ts").display(),
                io::Error::from(io::ErrorKind::PermissionDenied),
                left.join(", ")
            )
        )
    );
    assert_eq!(*rig.fake.removes.lock().unwrap(), 1, "the failure happened");
    assert_eq!(snapshot(rig.root()), installed);

    let Rig { dir, .. } = rig;
    let rig = Rig::in_dir(dir, Fake::new(Vec::new()), Duration::from_secs(30));
    let p = rig.package_text();
    rig.fake.steps.lock().unwrap().extend(uninstall_absent(&p));
    let got = rig.uninstall(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(
        got,
        rig.uninstall_reply(
            Some(&agent),
            false,
            &[],
            &delete_order(),
            &[],
            true,
            &[&format!("No matching package found for {p}")]
        )
    );
    let mut want = without_assets(installed);
    want.remove(Path::new("data/pi-package"));
    assert_eq!(snapshot(rig.root()), want);
}

#[test]
fn a_delete_failing_after_one_file_is_gone_tells_left_from_unchecked_and_a_rerun_finishes() {
    for lose_lookup in [false, true] {
        let rig = Rig::new(Vec::new());
        let agent = rig.agent();
        let installed = rig.installed();
        let Rig { dir, .. } = rig;
        let mut fake = Fake::new(Vec::new());
        fake.fail_remove = Some((2, io::ErrorKind::PermissionDenied));
        let rig = Rig::in_dir(dir, fake, Duration::from_secs(30));
        let package = rig.package();
        if lose_lookup {
            // 지우기가 실패하는 순간부터 항목 조회가 실패한다.
            let fail = Arc::clone(&rig.fake.lookups_fail);
            *rig.fake.on_fail_remove.lock().unwrap() = Some(Box::new(move || {
                fail.store(true, std::sync::atomic::Ordering::SeqCst);
            }));
        }
        rig.fake
            .steps
            .lock()
            .unwrap()
            .extend(uninstall_ok(&rig.package_text()));
        let got = err_parts(rig.uninstall(json!({ "agent_dir": agent })));
        let failed_lookups = *rig.fake.failed_lookups.lock().unwrap();
        let want_failed = if lose_lookup { write_order().len() } else { 0 };
        assert_eq!(failed_lookups, want_failed, "lookup lost: {lose_lookup}");
        let failed = delete_order()[1];
        let rest: Vec<String> = write_order()
            .iter()
            .filter(|n| **n != "index.ts")
            .map(|n| package.join(n).display().to_string())
            .collect();
        // 빈 쪽 문장은 싣지 않는다.
        let parts = if lose_lookup {
            let mut all = rest.clone();
            all.push(package.join("index.ts").display().to_string());
            format!(" Could not check: {}.", all.join(", "))
        } else {
            format!(" Still present: {}.", rest.join(", "))
        };
        assert_eq!(
            got,
            (
                -32000,
                format!(
                    "The registration was removed, but {} could not be deleted: {}.{parts} Run the same Tasty command again to finish.",
                    package.join(failed).display(),
                    io::Error::from(io::ErrorKind::PermissionDenied),
                )
            ),
            "lookup lost: {lose_lookup}"
        );
        assert_eq!(*rig.fake.removes.lock().unwrap(), 2, "one file was deleted");
        let mut after = installed.clone();
        after.remove(Path::new("data/pi-package/index.ts"));
        assert_eq!(snapshot(rig.root()), after, "lookup lost: {lose_lookup}");

        let Rig { dir, .. } = rig;
        let rig = Rig::in_dir(dir, Fake::new(Vec::new()), Duration::from_secs(30));
        let p = rig.package_text();
        rig.fake.steps.lock().unwrap().extend(uninstall_absent(&p));
        let got = rig.uninstall(json!({ "agent_dir": agent })).unwrap();
        assert_eq!(
            got,
            rig.uninstall_reply(
                Some(&agent),
                false,
                &["index.ts"],
                &delete_order(),
                &[],
                true,
                &[&format!("No matching package found for {p}")]
            ),
            "lookup lost: {lose_lookup}"
        );
        let mut want = without_assets(installed);
        want.remove(Path::new("data/pi-package"));
        assert_eq!(snapshot(rig.root()), want, "lookup lost: {lose_lookup}");
    }
}

#[test]
fn a_delete_failure_with_no_file_left_names_no_list_and_a_rerun_finishes() {
    let rig = Rig::new(Vec::new());
    let agent = rig.agent();
    let installed = rig.installed();
    let Rig { dir, .. } = rig;
    let mut fake = Fake::new(Vec::new());
    let last = write_order().len();
    fake.fail_remove = Some((last, io::ErrorKind::PermissionDenied));
    let rig = Rig::in_dir(dir, fake, Duration::from_secs(30));
    let manifest = rig.package().join("package.json");
    {
        // 마지막 지우기가 오류를 내는 사이 그 파일이 없어진다.
        let manifest = manifest.clone();
        *rig.fake.on_fail_remove.lock().unwrap() =
            Some(Box::new(move || std::fs::remove_file(&manifest).unwrap()));
    }
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(uninstall_ok(&rig.package_text()));
    let got = err_parts(rig.uninstall(json!({ "agent_dir": agent })));
    assert_eq!(
        got,
        (
            -32000,
            format!(
                "The registration was removed, but {} could not be deleted: {}. Run the same Tasty command again to finish.",
                manifest.display(),
                io::Error::from(io::ErrorKind::PermissionDenied),
            )
        )
    );
    assert_eq!(
        *rig.fake.removes.lock().unwrap(),
        last,
        "every file was tried"
    );
    let mut after = without_assets(installed.clone());
    assert!(after.contains_key(Path::new("data/pi-package")));
    assert_eq!(snapshot(rig.root()), after, "only the empty folder is left");

    let Rig { dir, .. } = rig;
    let rig = Rig::in_dir(dir, Fake::new(Vec::new()), Duration::from_secs(30));
    let p = rig.package_text();
    rig.fake.steps.lock().unwrap().extend(uninstall_absent(&p));
    let got = rig.uninstall(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(
        got,
        rig.uninstall_reply(
            Some(&agent),
            false,
            &write_order(),
            &delete_order(),
            &[],
            true,
            &[&format!("No matching package found for {p}")]
        )
    );
    after.remove(Path::new("data/pi-package"));
    assert_eq!(snapshot(rig.root()), after);
}

/// 파일 시스템이 UTF-8이 아닌 이름을 거절할 때 내는 EILSEQ의 번호. 이 시험을 돌리는 시스템의 값만 둔다.
/// 범위는 CI·릴리스 대상인 Linux(x64·ARM64)와 macOS이고, unix 밖(Windows)에는 이 경우가 없다.
#[cfg(unix)]
const EILSEQ: Option<i32> = if cfg!(target_vendor = "apple") {
    Some(92)
} else if cfg!(any(target_os = "linux", target_os = "android")) {
    Some(84)
} else {
    None
};

#[test]
fn unknown_names_in_the_package_folder_are_kept_and_listed() {
    let rig = Rig::new(Vec::new());
    let agent = rig.agent();
    rig.installed();
    std::fs::write(rig.package().join("notes.txt"), "mine").unwrap();
    std::fs::create_dir_all(rig.package().join("sub")).unwrap();
    std::fs::write(rig.package().join("sub").join("x"), "mine too").unwrap();
    std::fs::write(rig.package().join(".index.ts.tasty-tmp-old"), "left over").unwrap();
    let mut kept: Vec<String> = [".index.ts.tasty-tmp-old", "notes.txt", "sub"]
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(b"bad-\xff");
        let odd = rig.package().join(name);
        match std::fs::write(&odd, "odd") {
            Ok(()) => {
                assert!(odd.is_file());
                kept.push("bad-\u{fffd}".to_owned());
            }
            // UTF-8이 아닌 이름을 받지 않는 파일 시스템(APFS 등)에서는 이 이름만 빼고 본다.
            Err(e) if EILSEQ.is_some() && e.raw_os_error() == EILSEQ => {
                let names = std::fs::read_dir(rig.package())
                    .and_then(|entries| {
                        entries
                            .map(|entry| entry.map(|entry| entry.file_name()))
                            .collect::<io::Result<Vec<_>>>()
                    })
                    .unwrap();
                assert!(
                    !names.iter().any(|n| n.as_bytes() == b"bad-\xff"),
                    "{e}: {names:?}"
                );
            }
            Err(e) => panic!("could not make the name bad-\\xff: {e}"),
        }
    }
    kept.sort();
    let before = snapshot(rig.root());
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(uninstall_ok(&rig.package_text()));
    let got = rig.uninstall(json!({ "agent_dir": agent })).unwrap();
    let kept: Vec<&str> = kept.iter().map(String::as_str).collect();
    assert_eq!(
        got,
        rig.uninstall_reply(Some(&agent), true, &[], &delete_order(), &kept, false, &[])
    );
    assert_eq!(snapshot(rig.root()), without_assets(before));
}

#[test]
fn an_edited_asset_is_deleted_by_name() {
    let rig = Rig::new(Vec::new());
    let agent = rig.agent();
    let before = snapshot(rig.root());
    rig.installed();
    std::fs::write(rig.package().join("index.ts"), "edited by the user").unwrap();
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(uninstall_ok(&rig.package_text()));
    let got = rig.uninstall(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(
        got,
        rig.uninstall_reply(Some(&agent), true, &[], &delete_order(), &[], true, &[])
    );
    let mut want = before;
    want.insert(PathBuf::from("data"), Node::Dir);
    assert_eq!(snapshot(rig.root()), want);
}

#[test]
fn without_pi_uninstall_changes_nothing() {
    let rig = Rig::new(Vec::new());
    let agent = rig.agent();
    rig.installed();
    let Rig { dir, .. } = rig;
    let mut fake = Fake::new(Vec::new());
    fake.executables = Some(BTreeSet::new());
    let rig = Rig::in_dir(dir, fake, Duration::from_secs(30));
    std::fs::remove_file(rig.package().join("index.ts")).unwrap();
    let before = snapshot(rig.root());
    let got = err_parts(rig.uninstall(json!({ "agent_dir": agent })));
    assert_eq!(
        got,
        (
            -32000,
            "pi was not found on the PATH of the Tasty plugin process. Install pi, or start Tasty with pi on its PATH.".to_owned()
        )
    );
    assert_eq!(rig.fake.calls(), Vec::new());
    assert_eq!(
        snapshot(rig.root()),
        before,
        "not even the missing asset is written"
    );
}

#[test]
fn uninstall_without_a_package_or_a_registration_ends_where_it_started() {
    let rig = Rig::new(Vec::new());
    let agent = rig.agent();
    let before = snapshot(rig.root());
    let p = rig.package_text();
    rig.fake.steps.lock().unwrap().extend(uninstall_absent(&p));
    let got = rig.uninstall(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(
        got,
        rig.uninstall_reply(
            Some(&agent),
            false,
            &write_order(),
            &delete_order(),
            &[],
            true,
            &[&format!("No matching package found for {p}")]
        )
    );
    let mut want = before;
    want.insert(PathBuf::from("data"), Node::Dir);
    assert_eq!(snapshot(rig.root()), want);
    assert_eq!(rig.fake.calls(), rig.uninstall_calls(Some(&agent)));
}

/// 사용자 확장·설정·세션·숨김 파일이 든 agent dir. 설정 파일 하나는 서식이 다르다.
fn full_agent_dir(root: &Path) -> PathBuf {
    let agent = root.join("agent");
    for (rel, text) in [
        (
            "settings.json",
            "{\"packages\":[\"npm:other\"],\"theme\":\"dark\"}",
        ),
        ("models.json", "{\n\t\"providers\": {}\n}\n"),
        ("keybindings.json", "[]\r\n"),
        ("auth.json", "{}"),
        ("extensions/single.ts", "export default () => {}"),
        ("extensions/index.ts", "export default () => {}"),
        ("extensions/folder/index.ts", "export default () => {}"),
        (
            "extensions/pkg/package.json",
            "{\"name\": \"mine\", \"pi\": {\"extensions\": [\"./main.ts\"]}}",
        ),
        ("extensions/pkg/main.ts", "export default () => {}"),
        ("sessions/x.jsonl", "{}\n"),
        (".hidden", "mine"),
    ] {
        let path = agent.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    agent
}

#[test]
fn install_and_uninstall_leave_every_file_of_the_agent_directory_as_it_was() {
    let rig = Rig::new(Vec::new());
    let agent = full_agent_dir(rig.root());
    let start = snapshot(&agent);
    assert_eq!(start.len(), 15, "the agent dir holds what this test made");
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(install_ok(&rig.package_text()));
    let got = rig.install(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(got, rig.install_reply(Some(&agent), &write_order(), &[]));
    assert_eq!(snapshot(&agent), start, "after install");
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(uninstall_ok(&rig.package_text()));
    let got = rig.uninstall(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(
        got,
        rig.uninstall_reply(Some(&agent), true, &[], &delete_order(), &[], true, &[])
    );
    assert_eq!(snapshot(&agent), start, "after uninstall");
}

#[test]
fn other_entries_of_the_data_directory_and_unknown_package_files_stay() {
    let rig = Rig::new(Vec::new());
    let agent = rig.agent();
    std::fs::create_dir_all(rig.data().join("other-dir")).unwrap();
    std::fs::write(rig.data().join("other-dir").join("x"), "mine").unwrap();
    std::fs::write(rig.data().join("other.txt"), "mine").unwrap();
    std::fs::create_dir_all(rig.package()).unwrap();
    std::fs::write(rig.package().join("notes.md"), "mine").unwrap();
    let start = snapshot(rig.root());
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(install_ok(&rig.package_text()));
    let got = rig.install(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(got, rig.install_reply(Some(&agent), &write_order(), &[]));
    assert_eq!(snapshot(rig.root()), rig.with_package(start.clone()));
    rig.fake
        .steps
        .lock()
        .unwrap()
        .extend(uninstall_ok(&rig.package_text()));
    let got = rig.uninstall(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(
        got,
        rig.uninstall_reply(
            Some(&agent),
            true,
            &[],
            &delete_order(),
            &["notes.md"],
            false,
            &[]
        )
    );
    assert_eq!(snapshot(rig.root()), start);
}

#[cfg(unix)]
#[test]
fn links_to_user_files_are_refused_by_install_and_uninstall_and_their_targets_stay() {
    let cases = [
        "package dir is a link",
        "an asset is a link",
        "an unknown name is a link",
    ];
    let trees: Vec<(&str, Refusal)> = refusing_trees()
        .into_iter()
        .filter(|(case, _)| cases.contains(case))
        .collect();
    assert_eq!(trees.len(), cases.len());
    for (case, build) in trees {
        let rig = Rig::new(Vec::new());
        let agent = rig.agent();
        let message = build(&rig);
        let target = rig.root().join("user").join("keep.txt");
        assert_eq!(std::fs::read(&target).unwrap(), b"user bytes", "{case}");
        let before = snapshot(rig.root());
        let got = err_parts(rig.install(json!({ "agent_dir": agent })));
        assert_eq!(got, (-32000, message.clone()), "{case}: install");
        let got = err_parts(rig.uninstall(json!({ "agent_dir": agent })));
        assert_eq!(got, (-32000, message), "{case}: uninstall");
        assert_eq!(rig.fake.calls(), Vec::new(), "{case}");
        assert_eq!(std::fs::read(&target).unwrap(), b"user bytes", "{case}");
        assert_eq!(snapshot(rig.root()), before, "{case}");
    }
}

#[test]
fn a_name_that_differs_from_a_package_file_only_in_case_is_refused_by_install_and_uninstall() {
    for (case, name, asset) in [
        ("a file beside no package", "INDEX.TS", "index.ts"),
        (
            "a folder beside the package",
            "Package.Json",
            "package.json",
        ),
    ] {
        let rig = Rig::new(Vec::new());
        let agent = rig.agent();
        let twin = rig.package().join(name);
        if case == "a folder beside the package" {
            // 설치된 파일을 먼저 지우므로, 대소문자를 가리지 않는 볼륨에서도 폴더가 따로 생긴다.
            rig.installed();
            std::fs::remove_file(rig.package().join(asset)).unwrap();
            std::fs::create_dir(&twin).unwrap();
            assert!(twin.is_dir(), "{case}");
        } else {
            std::fs::create_dir_all(rig.package()).unwrap();
            std::fs::write(&twin, "mine").unwrap();
            assert!(twin.is_file(), "{case}");
        }
        let calls = rig.fake.calls();
        let before = snapshot(rig.root());
        let message = format!(
            "Refusing to use {}: its name differs from the package file {asset} only in letter case.",
            twin.display()
        );
        let got = err_parts(rig.install(json!({ "agent_dir": agent })));
        assert_eq!(got, (-32000, message.clone()), "{case}: install");
        let got = err_parts(rig.uninstall(json!({ "agent_dir": agent })));
        assert_eq!(got, (-32000, message), "{case}: uninstall");
        assert_eq!(rig.fake.calls(), calls, "{case}: no pi call");
        assert_eq!(snapshot(rig.root()), before, "{case}");
        assert!(
            twin.is_dir() == (case == "a folder beside the package"),
            "{case}"
        );
        if case == "a folder beside the package" {
            for other in write_order().into_iter().filter(|n| *n != asset) {
                assert!(rig.package().join(other).is_file(), "{case}: {other}");
            }
        }
    }

    // 대소문자가 같은 이름이 아니면 남기는 이름이다.
    let rig = Rig::new(Vec::new());
    let agent = rig.agent();
    rig.installed();
    std::fs::write(rig.package().join("INDEX.TS.bak"), "mine").unwrap();
    let p = rig.package_text();
    rig.fake.steps.lock().unwrap().extend(uninstall_ok(&p));
    let got = rig.uninstall(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(
        got,
        rig.uninstall_reply(
            Some(&agent),
            true,
            &[],
            &delete_order(),
            &["INDEX.TS.bak"],
            false,
            &[]
        )
    );
}

#[test]
fn changes_between_commands_are_kept_and_each_command_ends_in_a_known_state() {
    let rig = Rig::new(Vec::new());
    let agent = rig.agent();
    let start = snapshot(rig.root());
    let p = rig.package_text();
    let mut calls = Vec::new();

    // 처음 install.
    rig.fake.steps.lock().unwrap().extend(install_ok(&p));
    let got = rig.install(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(got, rig.install_reply(Some(&agent), &write_order(), &[]));
    calls.extend(rig.install_calls(Some(&agent)));
    let installed = rig.with_package(start.clone());
    assert_eq!(snapshot(rig.root()), installed);

    // 사용자 파일을 더한 뒤 install: 쓰지 않고 pi는 다시 부른다.
    std::fs::write(rig.package().join("mine.txt"), "mine").unwrap();
    let mut with_user = installed.clone();
    with_user.insert(
        PathBuf::from("data/pi-package/mine.txt"),
        Node::File(b"mine".to_vec()),
    );
    rig.fake.steps.lock().unwrap().extend(install_ok(&p));
    let got = rig.install(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(got, rig.install_reply(Some(&agent), &[], &[]));
    calls.extend(rig.install_calls(Some(&agent)));
    assert_eq!(snapshot(rig.root()), with_user);

    // 자산 하나를 지운 뒤 install: 그 하나만 쓴다.
    let last_ext = write_order()[write_order().len() - 2];
    std::fs::remove_file(rig.package().join(last_ext)).unwrap();
    assert!(!rig.package().join(last_ext).exists());
    rig.fake.steps.lock().unwrap().extend(install_ok(&p));
    let got = rig.install(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(got, rig.install_reply(Some(&agent), &[last_ext], &[]));
    calls.extend(rig.install_calls(Some(&agent)));
    assert_eq!(snapshot(rig.root()), with_user);

    // 사용자가 pi remove로 등록을 먼저 지운 뒤 uninstall: 자산만 지우고 사용자 파일은 남긴다.
    rig.fake.steps.lock().unwrap().extend(uninstall_absent(&p));
    let got = rig.uninstall(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(
        got,
        rig.uninstall_reply(
            Some(&agent),
            false,
            &[],
            &delete_order(),
            &["mine.txt"],
            false,
            &[&format!("No matching package found for {p}")]
        )
    );
    calls.extend(rig.uninstall_calls(Some(&agent)));
    let mut leftover = without_assets(with_user);
    assert_eq!(snapshot(rig.root()), leftover);

    // 사용자 파일을 지운 뒤 uninstall: 채운 뒤 확인하고 지워 폴더까지 없앤다.
    std::fs::remove_file(rig.package().join("mine.txt")).unwrap();
    rig.fake.steps.lock().unwrap().extend(uninstall_absent(&p));
    let got = rig.uninstall(json!({ "agent_dir": agent })).unwrap();
    assert_eq!(
        got,
        rig.uninstall_reply(
            Some(&agent),
            false,
            &write_order(),
            &delete_order(),
            &[],
            true,
            &[&format!("No matching package found for {p}")]
        )
    );
    calls.extend(rig.uninstall_calls(Some(&agent)));
    leftover.remove(Path::new("data/pi-package/mine.txt"));
    leftover.remove(Path::new("data/pi-package"));
    assert_eq!(snapshot(rig.root()), leftover);
    assert_eq!(rig.fake.calls(), calls);
    assert_eq!(rig.fake.steps_left(), 0);
}
