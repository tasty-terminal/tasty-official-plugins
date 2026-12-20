use std::cell::RefCell;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tasty_plugin_agent_common::accounts::{AccountArg, AccountId};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::i18n::Translator;

use super::helper::{self, Args};
use super::line::{self, ClaudeArgs, LineError, PromptArg, RunLine, Session, SpawnEnv, TRIM_FLAG};
use super::resolve::{self, Fallback, Launcher, Notices};
use super::spec::{self, RootView, Unsupported};
use super::word::shell_word;

fn tr() -> Translator {
    Translator::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lang"),
        "en",
    )
}

const ID: &str = "0123456789abcdef0123456789abcdef";

fn os(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

/// 호출을 기록하고 메타 읽기에는 없음으로 답하는 호스트.
#[derive(Default)]
struct Host {
    calls: RefCell<Vec<(String, Value)>>,
}

impl Host {
    fn methods(&self) -> Vec<String> {
        self.calls.borrow().iter().map(|(m, _)| m.clone()).collect()
    }

    fn notifications(&self) -> Vec<String> {
        self.calls
            .borrow()
            .iter()
            .filter(|(m, _)| m == "notification.create")
            .map(|(_, p)| p["body"].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    fn meta_set(&self, key: &str) -> Option<Value> {
        self.calls
            .borrow()
            .iter()
            .rev()
            .find(|(m, p)| m == "surface.meta.set" && p["key"] == key)
            .map(|(_, p)| p["value"].clone())
    }
}

impl HostCall for Host {
    fn call(&self, method: &str, params: Value) -> Result<Value, tasty_plugin_sdk::PluginError> {
        self.calls.borrow_mut().push((method.to_owned(), params));
        Ok(match method {
            "surface.meta.get" => json!({ "value": null }),
            _ => json!({}),
        })
    }
}

// --- 단어 인용 ---

#[test]
fn shell_word_quotes_every_value_and_moves_quotes_and_backslashes_out() {
    assert_eq!(shell_word("").as_deref(), Some("''"));
    assert_eq!(shell_word("abc").as_deref(), Some("'abc'"));
    assert_eq!(shell_word("a b$c`d").as_deref(), Some("'a b$c`d'"));
    assert_eq!(shell_word("it's").as_deref(), Some("'it'\"'\"'s'"));
    assert_eq!(shell_word("a\\b").as_deref(), Some("'a'\"\\\\\"'b'"));
    assert_eq!(shell_word("'").as_deref(), Some("\"'\""));
    assert_eq!(shell_word("\\\\").as_deref(), Some("\"\\\\\"\"\\\\\""));
}

#[test]
fn shell_word_refuses_control_characters() {
    for value in [
        "a\nb", "a\rb", "a\tb", "a\0b", "a\u{1b}b", "a\u{7f}b", "a\u{85}b",
    ] {
        assert_eq!(shell_word(value), None, "{value:?}");
    }
}

// --- 실행 줄 ---

fn spawn_line() -> RunLine {
    RunLine {
        helper: "/opt/tasty plugins/tasty-plugin-claude".to_owned(),
        account: AccountArg::Id(AccountId::parse(ID).unwrap()),
        disable_1m_context: None,
        spawn: Some(SpawnEnv {
            surface_id: 7,
            agent_id: "claude_s7".to_owned(),
            token_file: Some("/tmp/tasty-claude-token-7-s.txt".to_owned()),
        }),
        prompt: Some(PromptArg {
            path: "/tmp/tasty-prompt-7-s.txt".to_owned(),
            trim_trailing_newlines: true,
        }),
        claude_args: ClaudeArgs {
            session: Some(Session::New("sid".to_owned())),
            settings: Some("/p/it's.json".to_owned()),
            permission_mode: Some("plan".to_owned()),
            options: crate::session_options::SessionOptions::parse(
                &json!({"model": "opus", "effort": "high"}),
                &tr(),
            )
            .unwrap(),
        }
        .to_vec(),
    }
}

#[test]
fn run_line_puts_the_helper_options_before_the_separator_and_claude_args_after() {
    let text = spawn_line().render().unwrap();
    assert_eq!(
        text,
        format!(
            "'/opt/tasty plugins/tasty-plugin-claude' 'run' '--account' '{ID}' '--surface' '7' \
             '--agent-id' 'claude_s7' '--token-file' '/tmp/tasty-claude-token-7-s.txt' \
             '--prompt-file' '/tmp/tasty-prompt-7-s.txt' '{TRIM_FLAG}' '--' '--session-id' 'sid' \
             '--settings' '/p/it'\"'\"'s.json' '--permission-mode' 'plan' '--model' 'opus' \
             '--effort' 'high'"
        )
    );
}

#[test]
fn run_line_for_the_system_default_has_no_spawn_or_prompt_words() {
    let line = RunLine {
        helper: "/h".to_owned(),
        account: AccountArg::SystemDefault,
        spawn: None,
        prompt: None,
        disable_1m_context: None,
        claude_args: ClaudeArgs {
            session: Some(Session::New("abc".to_owned())),
            ..ClaudeArgs::default()
        }
        .to_vec(),
    };
    assert_eq!(
        line.render().unwrap(),
        "'/h' 'run' '--account' 'system' '--' '--session-id' 'abc'"
    );
}

#[test]
fn run_line_names_the_option_of_a_value_it_cannot_quote() {
    let mut line = spawn_line();
    line.claude_args = ClaudeArgs {
        settings: Some("/p/a\nb.json".to_owned()),
        ..ClaudeArgs::default()
    }
    .to_vec();
    assert_eq!(
        line.render(),
        Err(LineError {
            what: "--settings".to_owned()
        })
    );
    let mut line = spawn_line();
    line.helper = "/h\r".to_owned();
    assert_eq!(line.render().unwrap_err().what, "helper");
}

#[test]
fn helper_program_uses_the_plugin_folder_and_falls_back_to_the_current_executable() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join(line::HELPER_NAME);
    std::fs::write(&exe, b"").unwrap();
    let never = || -> std::io::Result<PathBuf> { panic!("current_exe must not be read") };
    assert_eq!(
        line::helper_program_from(Some(dir.path().as_os_str().to_owned()), never),
        Ok(exe.to_string_lossy().into_owned())
    );
    let missing = tempfile::tempdir().unwrap();
    assert!(matches!(
        line::helper_program_from(Some(missing.path().as_os_str().to_owned()), never),
        Err(line::HelperPathError::Missing(_))
    ));
    assert!(matches!(
        line::helper_program_from(Some(OsString::from("rel/dir")), never),
        Err(line::HelperPathError::Relative(_))
    ));
    let fallback = missing.path().join(line::HELPER_NAME);
    let current = || Ok(fallback.clone());
    assert_eq!(
        line::helper_program_from(None, current).as_deref(),
        Ok(fallback.to_str().unwrap())
    );
    assert_eq!(
        line::helper_program_from(Some(OsString::new()), current).as_deref(),
        Ok(fallback.to_str().unwrap())
    );
}

#[test]
fn run_ids_are_32_lowercase_hex_and_differ() {
    let a = line::new_run_id().unwrap();
    let b = line::new_run_id().unwrap();
    assert!(line::is_run_id(&a) && line::is_run_id(&b));
    assert_ne!(a, b);
    assert!(!line::is_run_id(&a.to_uppercase()));
    assert!(!line::is_run_id(&a[1..]));
}

// --- helper 인자 ---

#[test]
fn helper_parse_reads_options_until_the_separator() {
    let args = helper::parse(&os(&[
        "--account",
        "system",
        "--surface",
        "3",
        "--agent-id",
        "claude_s3",
        "--token-file",
        "/t",
        "--prompt-file",
        "/p",
        TRIM_FLAG,
        "--",
        "--account",
        "x",
        "--",
    ]))
    .unwrap();
    assert_eq!(
        args,
        Args {
            account: "system".to_owned(),
            surface: Some(3),
            agent_id: Some("claude_s3".to_owned()),
            token_file: Some(PathBuf::from("/t")),
            prompt_file: Some(PathBuf::from("/p")),
            trim: true,
            disable_1m_context: None,
            claude: os(&["--account", "x", "--"]),
        }
    );
}

#[test]
fn helper_parse_refuses_missing_or_unknown_options() {
    assert!(helper::parse(&os(&["--", "x"])).is_err());
    assert!(helper::parse(&os(&["--account"])).is_err());
    assert!(helper::parse(&os(&["--account", "system", "--bogus"])).is_err());
    assert!(helper::parse(&os(&["--account", "system", "--surface", "x"])).is_err());
    assert!(helper::parse(&os(&["--account", "system", TRIM_FLAG])).is_err());
}

#[test]
fn helper_trims_only_trailing_newlines() {
    assert_eq!(helper::trim_trailing_newlines("a\n\n".to_owned()), "a");
    assert_eq!(helper::trim_trailing_newlines("a\r\n".to_owned()), "a\r");
    assert_eq!(
        helper::trim_trailing_newlines("\na b\n ".to_owned()),
        "\na b\n "
    );
    assert_eq!(helper::trim_trailing_newlines("\n".to_owned()), "");
}

#[test]
fn helper_finds_settings_values_before_the_prompt_separator() {
    assert_eq!(
        helper::settings_values(&os(&[
            "--session-id",
            "s",
            "--settings",
            "/a.json",
            "--settings={\"x\":1}",
            "--",
            "--settings",
            "/prompt",
        ])),
        vec!["/a.json".to_owned(), "{\"x\":1}".to_owned()]
    );
}

#[cfg(unix)]
#[test]
fn helper_prepare_consumes_the_files_and_builds_the_child_without_a_host_answer() {
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("tok.txt");
    let prompt = dir.path().join("p.txt");
    std::fs::write(&token, "secret\n").unwrap();
    std::fs::write(&prompt, "-x\n\n").unwrap();
    // `tasty`가 PATH에 없을 수 있는 시험 환경에서도 파일은 해석 전에 지워진다.
    let raw = os(&[
        "--account",
        "system",
        "--token-file",
        token.to_str().unwrap(),
        "--prompt-file",
        prompt.to_str().unwrap(),
        TRIM_FLAG,
        "--",
        "--session-id",
        "s",
    ]);
    let inputs = helper::Inputs {
        surface_env: None,
        parent_home: Some(dir.path().join("no-tasty-home").into_os_string()),
        config_dir: None,
        home: Some(dir.path().to_path_buf()),
        cwd: Ok(dir.path().to_path_buf()),
        pid: std::process::id(),
    };
    let _ = helper::prepare(&raw, inputs);
    assert!(!token.exists());
    assert!(!prompt.exists());
}

// --- 구성 폴더 ---

#[test]
fn root_resolution_follows_claude_config_dir_then_home() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    let home = dir.path().join("home");
    assert_eq!(
        spec::resolve_root(Some(config.clone().into_os_string()), Some(home.clone())),
        RootView::Path(config)
    );
    assert_eq!(
        spec::resolve_root(None, Some(home.clone())),
        RootView::Path(home.join(".claude"))
    );
    assert_eq!(
        spec::resolve_root(Some(OsString::new()), Some(home.clone())),
        RootView::Unsupported(Unsupported::Empty)
    );
    assert_eq!(
        spec::resolve_root(Some(OsString::from("rel")), None),
        RootView::Unsupported(Unsupported::Relative("rel".to_owned()))
    );
    assert_eq!(
        spec::resolve_root(None, None),
        RootView::Unsupported(Unsupported::NoHome)
    );
    for kind in [
        Unsupported::Empty,
        Unsupported::Relative(String::new()),
        Unsupported::NoHome,
    ] {
        let back = Unsupported::from_arg(kind.as_arg()).unwrap();
        assert_eq!(back.as_arg(), kind.as_arg());
    }
}

#[test]
fn same_root_compares_real_paths_and_falls_back_to_lexical_paths() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("root");
    std::fs::create_dir(&real).unwrap();
    assert!(spec::same_root(&real, &dir.path().join("x/../root")));
    assert!(spec::same_root(
        Path::new("/no/such/a/../b"),
        Path::new("/no/such/b")
    ));
    assert!(!spec::same_root(
        Path::new("/no/such/a"),
        Path::new("/no/such/b")
    ));
}

// --- 플러그인 쪽 해석 ---

#[test]
fn launcher_is_direct_without_a_data_folder_and_refuses_an_account_there() {
    let host = Host::default();
    assert_eq!(
        resolve::launcher(&host, Some(1), None, None, Fallback::Default, &tr()).unwrap(),
        Launcher::Direct
    );
    assert!(host.notifications().is_empty());
    assert!(resolve::launcher(&host, Some(1), None, Some(ID), Fallback::Default, &tr()).is_err());
    assert_eq!(host.notifications().len(), 1);
}

#[test]
fn launcher_uses_the_system_default_when_no_default_account_is_set() {
    let host = Host::default();
    let data = tempfile::tempdir().unwrap();
    match resolve::launcher(
        &host,
        Some(1),
        Some(data.path()),
        None,
        Fallback::Default,
        &tr(),
    )
    .unwrap()
    {
        Launcher::Helper { account, program } => {
            assert_eq!(account, AccountArg::SystemDefault);
            assert!(Path::new(&program).is_absolute());
        }
        other => panic!("{other:?}"),
    }
    assert!(host.notifications().is_empty());
}

#[test]
fn launcher_refuses_an_unknown_account_with_one_notification() {
    let host = Host::default();
    let data = tempfile::tempdir().unwrap();
    let err = resolve::launcher(
        &host,
        Some(4),
        Some(data.path()),
        Some(ID),
        Fallback::Default,
        &tr(),
    )
    .unwrap_err();
    assert!(err.message.contains(ID), "{}", err.message);
    assert_eq!(host.notifications(), vec![err.message.clone()]);
    let bad = resolve::launcher(
        &host,
        Some(4),
        Some(data.path()),
        Some("nope"),
        Fallback::Default,
        &tr(),
    )
    .unwrap_err();
    assert!(bad.message.contains("nope"));
    // 형식 오류는 인자 오류라 알림을 더하지 않는다.
    assert_eq!(host.notifications().len(), 1);
}

#[test]
fn account_run_for_the_system_default_records_the_run_and_returns_no_home() {
    let host = Host::default();
    let data = tempfile::tempdir().unwrap();
    let run_id = line::new_run_id().unwrap();
    let out = resolve::handle_account_run(
        &host,
        &json!({
            "surface": 9,
            "account": "system",
            "run_id": run_id,
            "pid": std::process::id(),
            "cwd": data.path(),
            "root": data.path().join("claude"),
        }),
        Some(data.path()),
        &Notices::default(),
        &tr(),
    )
    .unwrap();
    assert_eq!(out, json!({ "home": null }));
    let parsed = |key: &str| -> Value {
        serde_json::from_str(host.meta_set(key).unwrap().as_str().unwrap()).unwrap()
    };
    assert_eq!(
        parsed(super::meta::ACCOUNT_META_KEY),
        json!({ "account": "system" })
    );
    let run = parsed(super::meta::RUN_META_KEY);
    assert_eq!(run["run_id"], json!(run_id));
    assert_eq!(run["account"], json!("system"));
    assert_eq!(run["ended"], json!(false));
    assert!(host.notifications().is_empty());
}

#[test]
fn account_run_refuses_an_unknown_account_and_writes_no_meta() {
    let host = Host::default();
    let data = tempfile::tempdir().unwrap();
    let err = resolve::handle_account_run(
        &host,
        &json!({
            "surface": 9,
            "account": ID,
            "run_id": line::new_run_id().unwrap(),
            "pid": 1,
            "cwd": data.path(),
            "root": data.path().join("claude"),
        }),
        Some(data.path()),
        &Notices::default(),
        &tr(),
    )
    .unwrap_err();
    assert_eq!(host.notifications(), vec![err.message]);
    assert!(!host.methods().iter().any(|m| m == "surface.meta.set"));
}

#[test]
fn account_run_refuses_bad_parameters_without_a_notification() {
    let host = Host::default();
    let data = tempfile::tempdir().unwrap();
    let good = json!({
        "account": "system",
        "run_id": line::new_run_id().unwrap(),
        "pid": 1,
        "cwd": data.path(),
        "root": data.path(),
    });
    for (key, value) in [
        ("run_id", json!("ABC")),
        ("pid", json!(-1)),
        ("cwd", json!("rel")),
        ("root", json!("rel")),
        ("account", json!("x")),
        ("settings_json", json!("{")),
    ] {
        let mut params = good.clone();
        params[key] = value;
        assert!(
            resolve::handle_account_run(
                &host,
                &params,
                Some(data.path()),
                &Notices::default(),
                &tr()
            )
            .is_err(),
            "{key}"
        );
    }
    let mut both = good.clone();
    both["root_unsupported"] = json!("empty");
    assert!(
        resolve::handle_account_run(&host, &both, Some(data.path()), &Notices::default(), &tr())
            .is_err()
    );
    assert!(host.notifications().is_empty());
}

#[test]
fn notices_fire_once_per_key() {
    let notices = Notices::default();
    assert!(notices.first("a"));
    assert!(!notices.first("a"));
    assert!(notices.first("b"));
}

// --- 공유 홈(실제 공통 저장소) ---

// 아래 도우미는 공유 링크를 만드는 unix 시험만 쓴다.

/// 로그인을 흉내 내 계정을 하나 만든다(계정 홈에 인증 파일을 쓰고 성공으로 닫는다).
#[cfg(unix)]
fn add_account(data: &Path, root: &Path, name: &str) -> AccountId {
    use tasty_plugin_agent_common::accounts::{AddEnd, LoginOutcome};
    let store = resolve::store(data);
    let job = store.begin_add(name).unwrap();
    std::fs::write(job.home().join(spec::CREDENTIALS), name).unwrap();
    match store.finish_add(
        job,
        LoginOutcome::Success,
        root,
        &spec::share_spec(),
        &mut |_, _| Ok(()),
        &mut |_| Ok(()),
    ) {
        AddEnd::Done(done) => done.id,
        other => panic!("{other:?}"),
    }
}

#[cfg(unix)]
fn run_params(account: &AccountId, root: &Path, cwd: &Path) -> Value {
    json!({
        "surface": 3,
        "account": account.as_str(),
        "run_id": line::new_run_id().unwrap(),
        "pid": std::process::id(),
        "cwd": cwd,
        "root": root,
    })
}

#[cfg(unix)]
struct Shared {
    data: tempfile::TempDir,
    root_dir: tempfile::TempDir,
}

#[cfg(unix)]
impl Shared {
    fn new() -> Shared {
        let shared = Shared {
            data: tempfile::tempdir().unwrap(),
            root_dir: tempfile::tempdir().unwrap(),
        };
        std::fs::write(shared.root().join("settings.json"), "{}").unwrap();
        std::fs::create_dir_all(shared.root().join("skills/x")).unwrap();
        shared
    }

    fn root(&self) -> &Path {
        self.root_dir.path()
    }

    fn run(&self, host: &Host, id: &AccountId) -> Result<PathBuf, String> {
        resolve::handle_account_run_in(
            host,
            &run_params(id, self.root(), self.root()),
            Some(self.data.path()),
            &RootView::Path(self.root().to_path_buf()),
            &Notices::default(),
            &tr(),
        )
        .map(|v| PathBuf::from(v["home"].as_str().unwrap()))
        .map_err(|e| e.message)
    }
}

/// 공유 루트에 아직 없는 사용자 범위 폴더도 계정 실행이 처음 만들면 공유 루트에 생긴다. 목록은 문서
/// ("계정 전환"의 공유 표)와 같게 직접 적는다(명세 상수를 그대로 돌면 항목이 빠져도 알 수 없다).
#[cfg(unix)]
#[test]
fn a_user_folder_first_made_by_an_account_lands_in_the_root() {
    let shared = Shared {
        data: tempfile::tempdir().unwrap(),
        root_dir: tempfile::tempdir().unwrap(),
    };
    std::fs::write(shared.root().join("settings.json"), "{}").unwrap();
    let a = add_account(shared.data.path(), shared.root(), "A");
    let host = Host::default();
    let home = shared.run(&host, &a).unwrap();
    for name in [
        "projects",
        "sessions",
        "plugins",
        "skills",
        "commands",
        "agents",
        "output-styles",
        "rules",
        "themes",
        "workflows",
        "agent-memory",
    ] {
        std::fs::write(home.join(name).join("first"), name)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(shared.root().join(name).join("first").is_file(), "{name}");
    }
}

#[cfg(unix)]
#[test]
fn accounts_share_the_root_and_keep_their_own_credentials() {
    let shared = Shared::new();
    let a = add_account(shared.data.path(), shared.root(), "A");
    let b = add_account(shared.data.path(), shared.root(), "B");
    let host = Host::default();
    let home_a = shared.run(&host, &a).unwrap();
    assert!(home_a.join("skills/x").is_dir());
    // A 실행 중에 더한 스킬을 B가 본다.
    std::fs::create_dir_all(home_a.join("skills/y")).unwrap();
    let home_b = shared.run(&host, &b).unwrap();
    assert_ne!(home_a, home_b);
    assert!(home_b.join("skills/y").is_dir());
    assert!(shared.root().join("skills/y").is_dir());
    // 공유 루트에 없던 폴더를 계정 홈에서 처음 만들어도 실제 파일은 공유 루트에 생긴다.
    for name in spec::ENSURE_DIRS {
        let first = home_a.join(name).join("made-in-a");
        std::fs::write(&first, name).unwrap();
        assert!(
            shared.root().join(name).join("made-in-a").is_file(),
            "{name}"
        );
        assert!(home_b.join(name).join("made-in-a").is_file(), "{name}");
    }
    // 설정 파일은 공유, 인증 파일은 계정마다 따로다.
    assert_eq!(
        std::fs::canonicalize(home_a.join("settings.json")).unwrap(),
        std::fs::canonicalize(shared.root().join("settings.json")).unwrap()
    );
    for (home, name) in [(&home_a, "A"), (&home_b, "B")] {
        let credentials = home.join(spec::CREDENTIALS);
        assert!(
            !std::fs::symlink_metadata(&credentials)
                .unwrap()
                .is_symlink()
        );
        assert_eq!(std::fs::read_to_string(&credentials).unwrap(), name);
    }
    assert!(
        host.notifications().is_empty(),
        "{:?}",
        host.notifications()
    );
}

#[cfg(unix)]
#[test]
fn a_separate_item_linked_to_the_root_blocks_the_run_with_one_notification() {
    let shared = Shared::new();
    let a = add_account(shared.data.path(), shared.root(), "A");
    let home = resolve::store(shared.data.path()).home_path(&a);
    std::fs::write(shared.root().join(spec::CLAUDE_JSON), "{}").unwrap();
    let _ = std::fs::remove_file(home.join(spec::CLAUDE_JSON));
    std::os::unix::fs::symlink(
        shared.root().join(spec::CLAUDE_JSON),
        home.join(spec::CLAUDE_JSON),
    )
    .unwrap();
    let host = Host::default();
    let err = shared.run(&host, &a).unwrap_err();
    assert!(err.contains(spec::CLAUDE_JSON), "{err}");
    assert_eq!(host.notifications(), vec![err]);
    assert!(!host.methods().iter().any(|m| m == "surface.meta.set"));
}

#[cfg(unix)]
#[test]
fn settings_that_replace_the_login_block_a_registered_account_only() {
    let shared = Shared::new();
    let a = add_account(shared.data.path(), shared.root(), "A");
    for body in [
        r#"{"apiKeyHelper": "/bin/key"}"#,
        r#"{"env": {"ANTHROPIC_API_KEY": "k"}}"#,
        "{ not json",
    ] {
        std::fs::write(shared.root().join("settings.json"), body).unwrap();
        let host = Host::default();
        let err = shared.run(&host, &a).unwrap_err();
        assert!(err.contains("settings.json"), "{body}: {err}");
        assert_eq!(host.notifications().len(), 1, "{body}");
        // System default는 같은 설정이어도 막지 않는다.
        let host = Host::default();
        let system = resolve::handle_account_run_in(
            &host,
            &json!({
                "account": "system",
                "run_id": line::new_run_id().unwrap(),
                "pid": 1,
                "cwd": shared.root(),
                "root": shared.root(),
            }),
            Some(shared.data.path()),
            &RootView::Path(shared.root().to_path_buf()),
            &Notices::default(),
            &tr(),
        );
        assert!(system.is_ok(), "{body}");
        assert!(host.notifications().is_empty());
    }
}

#[cfg(unix)]
#[test]
fn a_registered_account_refuses_an_unreadable_login_another_root_or_no_data_folder() {
    let shared = Shared::new();
    let a = add_account(shared.data.path(), shared.root(), "A");
    let other = tempfile::tempdir().unwrap();
    // 터미널이 다른 Claude 폴더를 본다.
    let host = Host::default();
    let err = resolve::handle_account_run_in(
        &host,
        &run_params(&a, other.path(), shared.root()),
        Some(shared.data.path()),
        &RootView::Path(shared.root().to_path_buf()),
        &Notices::default(),
        &tr(),
    )
    .unwrap_err();
    assert!(err.message.contains(&other.path().display().to_string()));
    assert_eq!(host.notifications().len(), 1);
    // 데이터 폴더가 없다.
    let host = Host::default();
    assert!(
        resolve::handle_account_run_in(
            &host,
            &run_params(&a, shared.root(), shared.root()),
            None,
            &RootView::Path(shared.root().to_path_buf()),
            &Notices::default(),
            &tr(),
        )
        .is_err()
    );
    assert_eq!(host.notifications().len(), 1);
    // 인증 파일이 없다.
    let home = resolve::store(shared.data.path()).home_path(&a);
    std::fs::remove_file(home.join(spec::CREDENTIALS)).unwrap();
    let host = Host::default();
    if cfg!(target_os = "macos") {
        // Keychain을 쓰는 macOS에서는 파일이 없어도 인증 상태를 단정할 수 없다.
        assert_eq!(shared.run(&host, &a).unwrap(), home);
        assert!(host.notifications().is_empty());
    } else {
        let err = shared.run(&host, &a).unwrap_err();
        assert!(err.contains("account-reauth"), "{err}");
        assert_eq!(host.notifications(), vec![err]);
    }
}

#[cfg(unix)]
#[test]
fn an_unsupported_root_refuses_a_registered_account_but_not_the_system_default() {
    let shared = Shared::new();
    let id = add_account(shared.data.path(), shared.root(), "A");
    let mut params = run_params(&id, shared.root(), shared.root());
    params.as_object_mut().unwrap().remove("root");
    params["root_unsupported"] = json!("relative");
    let host = Host::default();
    assert!(
        resolve::handle_account_run_in(
            &host,
            &params,
            Some(shared.data.path()),
            &RootView::Path(shared.root().to_path_buf()),
            &Notices::default(),
            &tr(),
        )
        .is_err()
    );
    params["account"] = json!("system");
    assert!(
        resolve::handle_account_run_in(
            &host,
            &params,
            Some(shared.data.path()),
            &RootView::Path(shared.root().to_path_buf()),
            &Notices::default(),
            &tr(),
        )
        .is_ok()
    );
}
