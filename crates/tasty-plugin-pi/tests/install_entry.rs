//! Runs the built plugin against a test host, the way Tasty starts it, with a fake `pi` script as
//! the only `pi` on the plugin's PATH. That PATH holds only folders the test made, so no other `pi`
//! can be found, and the fake calls the tools it needs by absolute path. The fake records what each call received and keeps a
//! registration file, so `pi.install` and `pi.uninstall` go through the real entry point, the real
//! process spawning and the real package directory without touching a real pi or the user's files.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(20);

/// Kills the plugin if a check fails before it exits on its own.
struct Plugin(Child);

impl Drop for Plugin {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let killed = self.0.kill();
            drop(killed);
            let reaped = self.0.wait();
            drop(reaped);
        }
    }
}

/// The test folder: the plugin data directory `data`, the fake pi in `bin`, its records in
/// `fake`, and a home folder.
struct Rig {
    dir: tempfile::TempDir,
}

/// A held fake pi is let go and waited for. Only if it still runs after the wait, and the process
/// list still shows that id as this test's fake pi, is it stopped by that id. When the list cannot
/// be read, no signal is sent and the cleanup fails: the test fails, or, if it is already failing,
/// the cleanup failure is written to stderr.
impl Drop for Rig {
    fn drop(&mut self) {
        let Ok(pid) = std::fs::read_to_string(self.fake("held")) else {
            return;
        };
        let problem = match pid.trim().parse::<u32>() {
            Err(e) => format!("the held record {pid:?} is not a process id: {e}"),
            Ok(pid) => {
                let markers = self.markers();
                let released = std::fs::write(self.fake("go"), "");
                let outcome = match wait_gone(pid, &markers, WAIT) {
                    Ok(true) => return,
                    Ok(false) => match stop(pid, &markers) {
                        Ok(()) => return,
                        Err(e) => e,
                    },
                    Err(e) => format!("no signal was sent: {e}"),
                };
                format!("the held fake pi {pid}, let go with {released:?}: {outcome}")
            }
        };
        let message = format!("the held fake pi was not cleaned up: {problem}");
        if std::thread::panicking() {
            eprintln!("{message}");
        } else {
            panic!("{message}");
        }
    }
}

/// One row of the process list.
struct Row {
    stat: String,
    args: String,
}

/// The process list by `ps -A -ww`, by process id. It counts only when ps succeeds and the list holds
/// this test process itself, so a ps that cannot run, fails or prints something else is an error.
/// No exit code of ps is read as "no such process", since that differs between systems. `-ww`
/// keeps ps from cutting command lines to a terminal or `COLUMNS` width.
fn processes() -> Result<BTreeMap<u32, Row>, String> {
    let out = Command::new("ps")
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
            let row = Row {
                stat: stat.to_owned(),
                args: args.trim_start().to_owned(),
            };
            rows.insert(pid, row);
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

/// Whether `pid` is still this test's fake pi: the list has it, not as a zombie, and its command
/// line names this test's folder. Under any other row that id belongs to another process.
fn ours_running(pid: u32, markers: &[String]) -> Result<bool, String> {
    Ok(processes()?.get(&pid).is_some_and(|row| {
        !row.stat.starts_with('Z') && markers.iter().any(|m| row.args.contains(m.as_str()))
    }))
}

/// Waits up to `wait` for the fake pi `pid` to end: true when it ended, false when it still runs.
fn wait_gone(pid: u32, markers: &[String], wait: Duration) -> Result<bool, String> {
    let deadline = Instant::now() + wait;
    loop {
        if !ours_running(pid, markers)? {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Stops the fake pi `pid` by its id, but only right after the list shows it as this test's
/// fake pi, and checks that it ended.
fn stop(pid: u32, markers: &[String]) -> Result<(), String> {
    if !ours_running(pid, markers).map_err(|e| format!("no signal was sent: {e}"))? {
        return Ok(());
    }
    let killed = Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .output()
        .map_err(|e| format!("could not run kill: {e}"))?;
    let killed = format!(
        "{} {}",
        killed.status,
        String::from_utf8_lossy(&killed.stderr).trim()
    );
    match wait_gone(pid, markers, WAIT) {
        Ok(true) => Ok(()),
        Ok(false) => Err(format!(
            "kill -KILL {pid} gave {killed}, and it still runs after {WAIT:?}"
        )),
        Err(e) => Err(format!("kill -KILL {pid} gave {killed}, and then {e}")),
    }
}

impl Rig {
    fn new() -> Self {
        assert!(
            std::env::temp_dir().is_absolute(),
            "the temp dir must be absolute: {}",
            std::env::temp_dir().display()
        );
        let dir = tempfile::tempdir().unwrap();
        let rig = Self { dir };
        for sub in [
            "data",
            "bin",
            "fake",
            "home",
            "agent",
            "empty-bin",
            "plugin-tmp",
        ] {
            std::fs::create_dir(rig.root().join(sub)).unwrap();
        }
        rig.write_fake_pi();
        rig
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    /// The forms of this test's folder that a fake pi's command line can name.
    fn markers(&self) -> Vec<String> {
        let mut out = vec![self.root().to_string_lossy().into_owned()];
        if let Ok(real) = std::fs::canonicalize(self.root()) {
            let real = real.to_string_lossy().into_owned();
            if !out.contains(&real) {
                out.push(real);
            }
        }
        out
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

    fn agent(&self) -> PathBuf {
        self.root().join("agent")
    }

    fn fake(&self, name: &str) -> PathBuf {
        self.root().join("fake").join(name)
    }

    /// A pi that records its argv, cwd, whether its stdin is at end of input, and the Tasty, color
    /// and agent dir variables it got, answers install, list and remove in the 1.7.0 format, and
    /// holds install while `fake/hold` exists until `fake/go` appears. A held install writes its
    /// process id to `fake/held` and gives up after 60 seconds or once the `fake` folder is gone,
    /// so it does not outlive a test that never lets it go.
    fn write_fake_pi(&self) {
        let fake = self.root().join("fake");
        let fake = fake.to_str().unwrap();
        let script = format!(
            r#"#!/bin/sh
rec='{fake}/record'
state='{fake}/registered'
printf 'argv:' >> "$rec"
for a in "$@"; do printf ' [%s]' "$a" >> "$rec"; done
printf '\ncwd: %s\n' "$(pwd)" >> "$rec"
if IFS= read -r line; then printf 'stdin: open\n' >> "$rec"; else printf 'stdin: eof\n' >> "$rec"; fi
/usr/bin/env | LC_ALL=C /usr/bin/sort | while IFS= read -r kv; do
  case "$kv" in
  TASTY_*|NO_COLOR=*|FORCE_COLOR=*|PI_CODING_AGENT_DIR=*|PI_TEST_INHERITED=*) printf 'env: %s\n' "$kv" >> "$rec" ;;
  esac
done
case "$1" in
install)
  if [ -f '{fake}/hold' ]; then
    printf '%s\n' "$$" > '{fake}/held'
    end=$(( $(/bin/date +%s) + 60 ))
    while [ ! -f '{fake}/go' ]; do
      if [ ! -d '{fake}' ] || [ "$(/bin/date +%s)" -ge "$end" ]; then exit 3; fi
      /bin/sleep 0.02
    done
  fi
  printf '%s\n' "$2" > "$state"
  printf 'Installed %s\n' "$2"
  ;;
list)
  if [ -f "$state" ]; then
    p=$(/bin/cat "$state")
    printf 'User packages:\n  %s\n    %s\n' "$p" "$p"
  else
    printf 'No packages installed.\n'
  fi
  ;;
remove)
  if [ -f "$state" ] && [ "$(/bin/cat "$state")" = "$2" ]; then
    /bin/rm "$state"
    printf 'Removed %s\n' "$2"
  else
    printf 'No matching package found for %s\n' "$2" >&2
    exit 1
  fi
  ;;
esac
"#
        );
        let pi = self.root().join("bin").join("pi");
        std::fs::write(&pi, script).unwrap();
        std::fs::set_permissions(&pi, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The fake pi's records, one block per call.
    fn record(&self) -> String {
        std::fs::read_to_string(self.fake("record")).unwrap_or_default()
    }

    /// The record block of one call: an empty stdin, no host values but the locale, color off,
    /// the agent dir only when given, and the plugin's other variables passed on.
    fn call(&self, args: &[&str], agent: Option<&Path>) -> String {
        let mut out = String::from("argv:");
        for a in args {
            out.push_str(&format!(" [{a}]"));
        }
        out.push_str(&format!("\ncwd: {}\n", self.data().display()));
        out.push_str("stdin: eof\nenv: FORCE_COLOR=0\nenv: NO_COLOR=1\n");
        if let Some(dir) = agent {
            out.push_str(&format!("env: PI_CODING_AGENT_DIR={}\n", dir.display()));
        }
        out.push_str("env: PI_TEST_INHERITED=kept\nenv: TASTY_LOCALE=en\n");
        out
    }

    fn install_record(&self, agent: Option<&Path>) -> String {
        let p = self.package_text();
        self.call(&["install", &p, "--no-approve"], agent)
            + &self.call(&["list", "--no-approve"], agent)
    }

    fn uninstall_record(&self, agent: Option<&Path>) -> String {
        let p = self.package_text();
        self.call(&["remove", &p, "--no-approve"], agent)
            + &self.call(&["list", "--no-approve"], agent)
    }

    /// Starts the plugin with this folder's data dir, home and PATH. `agent_env` sets
    /// PI_CODING_AGENT_DIR in the plugin's environment.
    fn start(&self, listener: &TcpListener, with_pi: bool, agent_env: Option<&Path>) -> Connection {
        let port = listener.local_addr().expect("address").port();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tasty-plugin-pi"));
        for (key, _) in std::env::vars_os() {
            let name = key.to_string_lossy();
            if name.starts_with("TASTY_")
                || [
                    "PI_CODING_AGENT_DIR",
                    "HOME",
                    "USERPROFILE",
                    "PATH",
                    "NO_COLOR",
                    "FORCE_COLOR",
                ]
                .contains(&name.as_ref())
            {
                cmd.env_remove(key);
            }
        }
        let bin = if with_pi { "bin" } else { "empty-bin" };
        let path = self.root().join(bin);
        // The plugin sweeps stale prompt files in its temporary folder when it starts. Give it
        // a folder under this rig so it never touches the real one.
        let tmp = self.root().join("plugin-tmp");
        cmd.env("TASTY_PLUGIN_ID", "com.tasty.pi")
            .env("TASTY_HOST_IPC_PORT", port.to_string())
            .env("TASTY_PLUGIN_TOKEN", "test-token")
            .env("TASTY_HOST_API_VERSION", "1")
            .env("TASTY_PLUGIN_DIR", env!("CARGO_MANIFEST_DIR"))
            .env("TASTY_PLUGIN_DATA_DIR", self.data())
            .env("TASTY_LOCALE", "en")
            .env("HOME", self.root().join("home"))
            .env("USERPROFILE", self.root().join("home"))
            .env("PATH", path)
            .env("TMPDIR", &tmp)
            .env("TMP", &tmp)
            .env("TEMP", &tmp)
            .env("FORCE_COLOR", "1")
            .env("PI_TEST_INHERITED", "kept")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(dir) = agent_env {
            cmd.env("PI_CODING_AGENT_DIR", dir);
        }
        let mut child = cmd.spawn().expect("start the plugin");
        // Input the host leaves open on the plugin's stdin. pi must not get it.
        let mut input = child.stdin.take().expect("the plugin's stdin");
        input
            .write_all("host input\n".repeat(64).as_bytes())
            .expect("write to the plugin's stdin");
        child.stdin = Some(input);
        let plugin = Plugin(child);
        let mut stream = accept(listener);
        let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
        read_json(&mut reader);
        send(&mut stream, &json!({ "auth_ack": { "ok": true } }));
        let hello = read_json(&mut reader);
        assert_eq!(hello["event"]["kind"], "hello", "{hello}");
        Connection {
            plugin,
            stream,
            reader,
        }
    }

    /// The files `pi.install` writes: the manifest and every file under `src/ext/`, read from
    /// disk.
    fn expected_package(&self) -> BTreeMap<String, Vec<u8>> {
        let mut out = BTreeMap::from([(
            "package.json".to_owned(),
            b"{\"name\": \"tasty-pi\", \"private\": true, \"pi\": {\"extensions\": [\"./index.ts\"]}}\n"
                .to_vec(),
        )]);
        let ext = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("ext");
        for entry in std::fs::read_dir(ext).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            if name.contains(".test.") {
                continue;
            }
            out.insert(name, std::fs::read(entry.path()).unwrap());
        }
        assert!(out.contains_key("index.ts"), "{:?}", out.keys());
        out
    }
}

struct Connection {
    plugin: Plugin,
    stream: TcpStream,
    reader: BufReader<TcpStream>,
}

impl Connection {
    /// Sends one `ipc.invoke` and reads until its response. A host call from the plugin fails
    /// the test: package commands make none.
    fn invoke(&mut self, id: u64, method: &str, params: Value) -> Value {
        send(
            &mut self.stream,
            &json!({ "method": "ipc.invoke", "params": { "method": method, "params": params }, "id": id }),
        );
        self.response(id)
    }

    fn response(&mut self, id: u64) -> Value {
        loop {
            let message = read_json(&mut self.reader);
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                return message;
            }
            assert_ne!(
                message["event"]["kind"], "ipc_call",
                "unexpected host call {message}"
            );
            // The plugin's acks of the host's results use the ids the host gave them.
            assert!(
                message
                    .get("id")
                    .and_then(Value::as_u64)
                    .is_none_or(|other| other >= 10_000),
                "a response to another request: {message}"
            );
        }
    }

    fn shut_down(mut self) {
        send(
            &mut self.stream,
            &json!({ "method": "shutdown", "params": {}, "id": 999 }),
        );
        self.response(999);
        let deadline = Instant::now() + WAIT;
        while matches!(self.plugin.0.try_wait(), Ok(None)) {
            assert!(Instant::now() < deadline, "the plugin did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn accept(listener: &TcpListener) -> TcpStream {
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let deadline = Instant::now() + WAIT;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).expect("blocking stream");
                stream.set_read_timeout(Some(WAIT)).expect("read timeout");
                return stream;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "the plugin did not connect");
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => panic!("accept: {e}"),
        }
    }
}

fn read_json(reader: &mut BufReader<TcpStream>) -> Value {
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .expect("read a line from the plugin");
    assert!(n > 0, "the plugin closed the connection");
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line}"))
}

fn send(stream: &mut TcpStream, message: &Value) {
    writeln!(stream, "{message}").expect("write to the plugin");
    stream.flush().expect("flush");
}

/// Every entry under `dir`: relative path → file bytes, or `None` for a folder.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path.strip_prefix(root).unwrap().to_owned();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            assert!(!meta.file_type().is_symlink(), "a link at {rel:?}");
            if meta.is_dir() {
                out.insert(rel, None);
                walk(root, &path, out);
            } else {
                out.insert(rel, Some(std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

/// The extension file names in the order of the list in `src/ext.rs`.
fn ext_order() -> Vec<String> {
    let source = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("ext.rs"),
    )
    .unwrap();
    source
        .lines()
        .filter_map(|line| {
            let rest = line.trim_start().strip_prefix("(\"")?;
            let (name, tail) = rest.split_once('"')?;
            tail.contains("include_str!").then(|| name.to_owned())
        })
        .collect()
}

/// The `written` list of a first install: the manifest, the extension files other than the entry
/// in their listed order, then the entry.
fn first_written(package: &BTreeMap<String, Vec<u8>>) -> Vec<String> {
    let order = ext_order();
    let mut listed = order.clone();
    listed.sort();
    let on_disk: Vec<String> = package
        .keys()
        .filter(|n| *n != "package.json")
        .cloned()
        .collect();
    assert_eq!(listed, on_disk, "the list names every file under src/ext");
    let mut out = vec!["package.json".to_owned()];
    out.extend(order.into_iter().filter(|n| n != "index.ts"));
    out.push("index.ts".to_owned());
    out
}

/// Checks the response's `written` against the files and returns it with `written` removed.
fn split_written(mut result: Value, package: &BTreeMap<String, Vec<u8>>) -> Value {
    let written: Vec<String> = serde_json::from_value(result["written"].take()).unwrap();
    assert_eq!(written, first_written(package), "every file once, in order");
    result.as_object_mut().unwrap().remove("written");
    result
}

#[test]
fn install_with_an_agent_dir_writes_the_package_and_passes_the_dir_to_pi() {
    let rig = Rig::new();
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let mut conn = rig.start(&listener, true, None);
    let agent = rig.agent();
    let answer = conn.invoke(1, "pi.install", json!({ "agent_dir": agent }));
    assert!(answer.get("error").is_none_or(Value::is_null), "{answer}");
    let package = rig.expected_package();
    assert_eq!(
        split_written(answer["result"].clone(), &package),
        json!({
            "agent_dir": agent,
            "agent_dir_source": "argument",
            "path": rig.package_text(),
            "pi_stderr": [],
        })
    );
    let on_disk: BTreeMap<String, Vec<u8>> = snapshot(&rig.package())
        .into_iter()
        .map(|(rel, bytes)| (rel.to_str().unwrap().to_owned(), bytes.expect("a file")))
        .collect();
    assert_eq!(on_disk, package);
    assert_eq!(rig.record(), rig.install_record(Some(&agent)));

    // uninstall from the same plugin puts the data folder back as it was.
    let answer = conn.invoke(2, "pi.uninstall", json!({ "agent_dir": agent }));
    // Deleted in the reverse of the write order: the entry first, the manifest last.
    let mut removed = first_written(&package);
    removed.reverse();
    assert_eq!(
        answer["result"],
        json!({
            "agent_dir": agent,
            "agent_dir_source": "argument",
            "path": rig.package_text(),
            "unregistered": true,
            "restored": [],
            "removed": removed,
            "kept": [],
            "folder_removed": true,
            "pi_stderr": [],
        }),
        "{answer}"
    );
    assert_eq!(snapshot(&rig.data()), BTreeMap::new());
    assert_eq!(
        rig.record(),
        rig.install_record(Some(&agent)) + &rig.uninstall_record(Some(&agent))
    );
    assert!(!rig.fake("registered").exists(), "pi forgot the package");
    conn.shut_down();
}

#[test]
fn without_an_argument_pi_gets_the_agent_dir_of_the_plugin_environment_unchanged() {
    for agent_env in [true, false] {
        let rig = Rig::new();
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let from_env = rig.root().join("a");
        let mut conn = rig.start(&listener, true, agent_env.then_some(from_env.as_path()));
        let answer = conn.invoke(1, "pi.install", json!({}));
        let package = rig.expected_package();
        assert_eq!(
            split_written(answer["result"].clone(), &package),
            json!({
                "agent_dir": null,
                "agent_dir_source": "pi",
                "path": rig.package_text(),
                "pi_stderr": [],
            }),
            "{answer}"
        );
        let agent = agent_env.then_some(from_env.as_path());
        assert_eq!(
            rig.record(),
            rig.install_record(agent),
            "env set: {agent_env}"
        );
        conn.shut_down();
    }
}

#[test]
fn without_pi_on_the_path_install_fails_and_writes_nothing() {
    let rig = Rig::new();
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let mut conn = rig.start(&listener, false, None);
    let before = snapshot(rig.root());
    let answer = conn.invoke(1, "pi.install", json!({ "agent_dir": rig.agent() }));
    assert_eq!(answer["error_code"], -32000, "{answer}");
    assert_eq!(
        answer["error"],
        "pi was not found on the PATH of the Tasty plugin process. Install pi, or start Tasty with pi on its PATH.",
        "{answer}"
    );
    assert_eq!(snapshot(rig.root()), before);
    assert!(!rig.package().exists());
    conn.shut_down();
}

#[test]
fn a_held_install_lets_a_hook_answer_and_refuses_a_second_install() {
    let rig = Rig::new();
    std::fs::write(rig.fake("hold"), "").unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let mut conn = rig.start(&listener, true, None);
    let agent = rig.agent();
    send(
        &mut conn.stream,
        &json!({ "method": "ipc.invoke", "params": { "method": "pi.install", "params": { "agent_dir": agent } }, "id": 1 }),
    );
    let deadline = Instant::now() + WAIT;
    while !rig.fake("held").exists() {
        assert!(
            Instant::now() < deadline,
            "the fake pi did not start install"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // A state report is answered while pi install waits.
    send(
        &mut conn.stream,
        &json!({ "method": "ipc.invoke", "params": { "method": "pi.hook", "params": { "event": "turn-start", "surface": 7, "gen": "0123456789abcdef", "ord": 1 } }, "id": 2 }),
    );
    let hook = loop {
        let message = read_json(&mut conn.reader);
        assert_ne!(
            message.get("id").and_then(Value::as_u64),
            Some(1),
            "{message}"
        );
        if message.get("id").and_then(Value::as_u64) == Some(2) {
            break message;
        }
        let event = &message["event"];
        if event["kind"] != "ipc_call" {
            continue;
        }
        assert_eq!(event["method"], "surface.meta.get", "{message}");
        assert_eq!(
            event["params"],
            json!({ "surface_id": 7, "key": "pi-gen" }),
            "{message}"
        );
        let call_id = event["call_id"].as_u64().unwrap();
        send(
            &mut conn.stream,
            &json!({ "method": "ipc.result", "params": { "call_id": call_id, "result": { "value": "fedcba9876543210" } }, "id": 10_000 + call_id }),
        );
    };
    assert_eq!(
        hook["result"],
        json!({ "ignored": "stale_generation", "host_call_failures": 0 }),
        "{hook}"
    );
    assert!(!rig.fake("go").exists(), "pi install is still held");

    // A second package command is refused at once.
    let busy = conn.invoke(3, "pi.install", json!({ "agent_dir": agent }));
    assert_eq!(busy["error_code"], -32000, "{busy}");
    assert_eq!(
        busy["error"],
        "Another pi install or uninstall is still running. Try again when it finishes.",
        "{busy}"
    );

    std::fs::write(rig.fake("go"), "").unwrap();
    let answer = conn.response(1);
    let pid: u32 = std::fs::read_to_string(rig.fake("held"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    match wait_gone(pid, &rig.markers(), WAIT) {
        Ok(true) => {}
        Ok(false) => panic!("the released pi install {pid} still runs after {WAIT:?}"),
        Err(e) => panic!("could not see whether the released pi install {pid} ended: {e}"),
    }
    // It has ended, so the folder's cleanup must not wait for or stop a later process that gets
    // the same id.
    std::fs::remove_file(rig.fake("held")).unwrap();
    let package = rig.expected_package();
    assert_eq!(
        split_written(answer["result"].clone(), &package),
        json!({
            "agent_dir": agent,
            "agent_dir_source": "argument",
            "path": rig.package_text(),
            "pi_stderr": [],
        }),
        "{answer}"
    );
    assert_eq!(rig.record(), rig.install_record(Some(&agent)));
    conn.shut_down();
}
