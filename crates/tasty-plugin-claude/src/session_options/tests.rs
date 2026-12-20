use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::*;
use crate::codex_return::Returns;
use crate::error_scan::ErrorScanner;

fn tr() -> Translator {
    Translator::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("lang"), "en")
}

#[derive(Default)]
struct Host {
    calls: Mutex<Vec<(String, Value)>>,
    meta: Mutex<HashMap<(u32, String), String>>,
    /// 자식 surface 번호를 이 값만큼 옮긴다. 시험마다 다르게 두면 프롬프트 파일 경로가 겹치지 않는다.
    child_offset: u32,
    /// 이 키의 `surface.meta.set` 을 거절한다.
    fail_meta_set: Option<&'static str>,
    /// `terminal.children` 이 돌려줄 idle 자식 수.
    idle_children: u32,
    /// 이 호스트로 띄운 실행의 프롬프트 파일이 들어갈 폴더.
    prompts: crate::prompt_files::test_dir::Scoped,
    /// `surface.send` 를 이 오류로 끝낸다.
    fail_send: Option<fn() -> tasty_plugin_sdk::PluginError>,
}

impl HostCall for Host {
    fn call(&self, method: &str, params: Value) -> Result<Value, tasty_plugin_sdk::PluginError> {
        let mut calls = self.calls.lock().unwrap();
        calls.push((method.into(), params.clone()));
        let surface = params["surface_id"].as_u64().unwrap_or(0) as u32;
        let key = params["key"].as_str().unwrap_or("").to_string();
        match method {
            "terminal.spawn" => Ok(
                json!({"child_surface_id": 100 + self.child_offset as usize + calls.iter().filter(|(m, _)| m == method).count(), "index": 0}),
            ),
            "surface.meta.set" if self.fail_meta_set == Some(key.as_str()) => {
                Err(tasty_plugin_sdk::PluginError::HostCall {
                    method: method.into(),
                    message: "meta write refused".into(),
                    code: None,
                })
            }
            "surface.meta.set" => {
                self.meta
                    .lock()
                    .unwrap()
                    .insert((surface, key), params["value"].as_str().unwrap().into());
                Ok(json!({}))
            }
            "surface.meta.unset" => {
                self.meta.lock().unwrap().remove(&(surface, key));
                Ok(json!({}))
            }
            "surface.meta.get" => {
                Ok(json!({"value": self.meta.lock().unwrap().get(&(surface, key))}))
            }
            "settings.get_plugin_setting" => Ok(json!({})),
            "session.issue" => Ok(json!({"token": "mock-token"})),
            "surface.send" if self.fail_send.is_some() => Err(self.fail_send.unwrap()()),
            "surface.send" | "hook.set" => Ok(json!({})),
            "terminal.children" => Ok(json!({"children": (0..self.idle_children)
                .map(|i| json!({"surface_id": 500 + i, "index": i, "state": "idle"}))
                .collect::<Vec<_>>()})),
            "hook.list" => Ok(json!([])),
            other => panic!("unexpected host call {other}: {params}"),
        }
    }
}

fn spawn(host: &Host, extra: Value) -> Result<Value, IpcMethodError> {
    let mut params = json!({"surface": 7, "workspace": "test"});
    params
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    crate::handlers::handle_spawn(
        &Arc::new(Mutex::new(ErrorScanner::new())),
        &Returns::new(None),
        host,
        &params,
        None,
        &tr(),
    )
}

#[test]
fn invalid_values_are_rejected_before_any_host_call_or_spawn() {
    let host = Host::default();
    let invalid = [
        Value::Null,
        json!(true),
        json!(7),
        json!([]),
        json!({}),
        json!(""),
        json!(" "),
        json!("--help"),
        json!("-m"),
        json!("opus --fallback-model sonnet"),
        json!("opus\nsonnet"),
        json!("a\0b"),
    ];
    for key in ["model", "effort"] {
        for value in &invalid {
            let mut extra = json!({});
            extra[key] = value.clone();
            let err = spawn(&host, extra).unwrap_err();
            assert!(err.message.contains(key), "{err:?}");
            assert!(
                host.calls.lock().unwrap().is_empty(),
                "side effect before rejecting {key}={value}"
            );
        }
    }
    assert!(spawn(&host, json!({"effort": "unlimited"})).is_err());
    assert!(host.calls.lock().unwrap().is_empty());
}

#[test]
fn aliases_full_ids_arns_and_documented_efforts_are_not_model_allowlisted() {
    for model in [
        "opus",
        "sonnet[1m]",
        "claude-opus-4-7",
        "arn:aws:bedrock:us-east-1:123456789012:inference-profile/us.anthropic.claude-opus-v1:0",
        "vendor/custom-deployment",
    ] {
        for effort in EFFORTS {
            let options =
                SessionOptions::parse(&json!({"model": model, "effort": effort}), &tr()).unwrap();
            assert_eq!(options.model.as_deref(), Some(model));
            assert_eq!(options.effort.as_deref(), Some(*effort));
        }
    }
}

#[test]
fn bad_context_and_auto_compact_options_are_rejected_before_spawn() {
    let host = Host::default();
    for (extra, key) in [
        (json!({"context_window": "1000000"}), "context_window"),
        (json!({"context_window": 123456}), "context_window"),
        (json!({"context_window": 0}), "context_window"),
        (json!({"context_window": 1000000}), "context_window"),
        (
            json!({"context_window": 1000000, "model": "haiku"}),
            "context_window",
        ),
        (
            json!({"context_window": 1000000, "model": "claude-opus-4-5[1m]"}),
            "context_window",
        ),
        (
            json!({"context_window": 200000, "model": "sonnet[1M]"}),
            "context_window",
        ),
        (json!({"auto_compact_tokens": null}), "auto_compact_tokens"),
        (json!({"auto_compact_tokens": -1}), "auto_compact_tokens"),
        (json!({"auto_compact_tokens": 0}), "auto_compact_tokens"),
        (json!({"auto_compact_tokens": 99999}), "auto_compact_tokens"),
        (
            json!({"auto_compact_tokens": 100000.5}),
            "auto_compact_tokens",
        ),
        (
            json!({"auto_compact_tokens": 9007199254740992u64}),
            "auto_compact_tokens",
        ),
        (
            json!({"auto_compact_tokens": "100000 --help"}),
            "auto_compact_tokens",
        ),
        (
            json!({"context_window": 200000, "auto_compact_tokens": 200001}),
            "auto_compact_tokens",
        ),
    ] {
        let err = spawn(&host, extra.clone()).unwrap_err();
        assert!(err.message.contains(key), "{extra}: {err:?}");
        assert!(host.calls.lock().unwrap().is_empty(), "{extra}");
    }
}

#[test]
fn extended_context_uses_the_variant_or_the_native_model() {
    for (model, cli_model) in [
        ("opus", "opus[1m]"),
        ("sonnet[1M]", "sonnet[1M]"),
        ("claude-sonnet-4-6", "claude-sonnet-4-6[1m]"),
        ("claude-opus-4-8", "claude-opus-4-8"),
        ("claude-haiku-5-5", "claude-haiku-5-5"),
    ] {
        let input =
            json!({"model": model, "context_window": 1000000, "auto_compact_tokens": 1000000});
        let options = SessionOptions::parse(&input, &tr()).unwrap();
        assert_eq!(options.json(), input);
        assert_eq!(options.disable_1m_context(), Some(false));
        assert_eq!(
            options.argv(),
            ["--model", cli_model, "--autocompact", "1000000"]
        );
    }
}

#[test]
fn standard_context_and_compaction_survive_spawn_and_both_restore_paths() {
    let host = Host::default();
    let dir = tempfile::tempdir().unwrap();
    let input = json!({"context_window": 200000, "auto_compact_tokens": 100000});
    let response = spawn(&host, input.clone()).unwrap();
    assert_eq!(response["requested_session_options"], input);
    let child = response["child_surface_id"].as_u64().unwrap() as u32;
    let session = bound_session(&host, child, &tr()).unwrap();
    let prefix = "CLAUDE_CODE_DISABLE_1M_CONTEXT=1 ";
    assert!(host.calls.lock().unwrap().iter().any(|(method, params)| {
        method == "surface.send"
            && params["text"].as_str().is_some_and(|line| {
                line.ends_with(&format!(
                    "{prefix}claude --session-id {session} --autocompact 100000\r"
                ))
            })
    }));
    let mut calls = vec![PlannedCall::MetaSet {
        surface_id: child,
        key: RESTORE_COMMAND_META_KEY,
        value: crate::reboot::resume_command_line(&session, None),
    }];
    let options =
        session_start(&mut calls, &host, child, Some(dir.path()), &session, &tr()).unwrap();
    let direct = format!("{prefix}claude -r {session} --autocompact 100000");
    assert!(matches!(&calls[0], PlannedCall::MetaSet {value, ..} if *value == direct));
    let reopened = load(&Host::default(), child, Some(dir.path()), &session, &tr()).unwrap();
    assert_eq!(reopened.json(), input);
    assert_eq!(
        crate::reboot::resume_with_options(&session, None, None, &reopened),
        format!("{direct}\r")
    );
    crate::session_start::restore_as_run(
        &mut calls,
        child,
        &session,
        None,
        Some(tasty_plugin_agent_common::accounts::AccountArg::SystemDefault),
        None,
        Some(&options),
    );
    assert!(
        matches!(&calls[0], PlannedCall::MetaSet {value, ..} if value.ends_with(&format!(
            "'--disable-1m-context' '1' '--' '-r' '{session}' '--autocompact' '100000'"
        )))
    );
}

#[test]
fn session_record_survives_lost_surface_metadata_and_default_clears_reused_surface() {
    let dir = tempfile::tempdir().unwrap();
    let host = Host::default();
    let first = SessionOptions::parse(&json!({"model": "opus", "effort": "max"}), &tr()).unwrap();
    first.record(&host, 101, "session-a").unwrap();
    store(Some(dir.path()), "session-a", &first);
    assert_eq!(
        load(&host, 999, Some(dir.path()), "session-a", &tr()).unwrap(),
        first
    );
    assert_eq!(
        load(&host, 999, Some(dir.path()), "session-b", &tr()).unwrap(),
        SessionOptions::default()
    );
    SessionOptions::default()
        .record(&host, 101, "session-new")
        .unwrap();
    assert_eq!(
        load(&host, 101, Some(dir.path()), "session-a", &tr()).unwrap(),
        first
    );
    assert!(record_path(Some(dir.path()), "../escape").is_none());
    std::fs::write(record_path(Some(dir.path()), "broken").unwrap(), "{broken").unwrap();
    assert!(load(&host, 999, Some(dir.path()), "broken", &tr()).is_err());
}

#[cfg(unix)]
fn assert_cli_session_owner(host: &Host, surface: u32, args: &mut Vec<String>) {
    assert_eq!(args.remove(0), "--session-id");
    let id = args.remove(0);
    tracing::info!("mock CLI launch: session_id={id}, argv={args:?}");
    assert_eq!(uuid::Uuid::parse_str(&id).unwrap().get_version_num(), 4);
    let meta: Value =
        serde_json::from_str(&host.meta.lock().unwrap()[&(surface, META_KEY.into())]).unwrap();
    assert_eq!(meta["session"], id);
    assert_eq!(meta["pending"], true);
}

/// `sh`가 Bash면 환경의 `BASH_FUNC_*`로 내보낸 함수를 들여온다. `claude` 함수가 들어오면 PATH 앞의 대역 대신
/// 그것이 불리므로, ENV·BASH_ENV와 함께 지운 셸을 만든다.
#[cfg(unix)]
fn isolated_sh(dir: &Path, command: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new("sh");
    cmd.arg("-c")
        .arg(command.trim_end_matches('\r'))
        .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
        .env_remove("ENV")
        .env_remove("BASH_ENV");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("BASH_FUNC_") {
            cmd.env_remove(key);
        }
    }
    cmd
}

#[cfg(unix)]
fn run_mock_child_commands(host: &Host, dir: &Path, commands: &[String]) -> Vec<Vec<String>> {
    let mut argv = Vec::new();
    for command in commands {
        // ENV·BASH_ENV가 가리키는 시작 파일이 PATH를 바꾸면 대역 대신 다른 CLI가 불린다.
        let output = isolated_sh(dir, command).output().unwrap();
        assert!(output.status.success(), "{:?}", output);
        let mut args = serde_json::from_slice::<Vec<String>>(&output.stdout).unwrap();
        assert_cli_session_owner(host, 101 + host.child_offset + argv.len() as u32, &mut args);
        argv.push(args);
    }
    argv
}

#[cfg(unix)]
fn assert_mock_rejection(executable: &Path, dir: &Path, command: &str, expected_argv: &[String]) {
    tasty_test_support::write_executable(
        executable,
        "#!/usr/bin/python3\nimport json,sys\nprint(json.dumps(sys.argv[1:]))\nsys.exit(42)\n",
    )
    .unwrap();
    let rejected = isolated_sh(dir, command).output().unwrap();
    assert_eq!(rejected.status.code(), Some(42));
    assert_eq!(
        serde_json::from_slice::<Vec<String>>(&rejected.stdout).unwrap()[2..],
        *expected_argv
    );
    tracing::info!("mock rejection: shell rc=42; one invocation, no fallback-model argument");
}

/// Exercise the real spawn handler, then run its shell command against an isolated mock CLI.
/// No user CLI, settings, provider or app server is involved.
#[cfg(unix)]
#[test]
fn isolated_mock_cli_receives_independent_child_argv_profiles_and_omission() {
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_writer(std::io::stderr)
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let dir = tempfile::tempdir().unwrap();
    let executable = dir.path().join("claude");
    tasty_test_support::write_executable(
        &executable,
        "#!/usr/bin/python3\nimport json,sys\nprint(json.dumps(sys.argv[1:]))\n",
    )
    .unwrap();
    let profile = dir.path().join("profile'$(false)`false`\".json");
    let profile_text = r#"{"model":"profile-model","effortLevel":"low","permissions":{"allow":["Read"]},"hooks":{}}"#;
    std::fs::write(&profile, profile_text).unwrap();
    let host = Host::default();
    host.meta
        .lock()
        .unwrap()
        .insert((7, META_KEY.into()), "parent-unchanged".into());
    host.meta
        .lock()
        .unwrap()
        .insert((8, META_KEY.into()), "sibling-unchanged".into());
    let model = "arn:aws:bedrock:region:123:profile/vendor'$(false);`false`";
    let a = spawn(&host, json!({"model": model, "effort": "high", "profile_file": profile, "permission_mode": "plan", "prompt": "literal $HOME ; `false` 'quoted'"})).unwrap();
    let b = spawn(&host, json!({"model": "sonnet[1m]", "effort": "medium"})).unwrap();
    let c = spawn(&host, json!({})).unwrap();
    assert_eq!(a["requested_session_options"]["model"], model);
    assert_eq!(b["requested_session_options"]["effort"], "medium");
    assert_eq!(c["requested_session_options"], json!({}));
    let commands: Vec<_> = host
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, _)| m == "surface.send")
        .map(|(_, p)| p["text"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(commands.len(), 3);
    let argv = run_mock_child_commands(&host, dir.path(), &commands);
    assert_eq!(
        argv[0],
        vec![
            "--model",
            model,
            "--effort",
            "high",
            "--settings",
            profile.to_str().unwrap(),
            "--permission-mode",
            "plan",
            "--",
            "literal $HOME ; `false` 'quoted'"
        ]
    );
    assert_eq!(argv[1], vec!["--model", "sonnet[1m]", "--effort", "medium"]);
    assert!(argv[2].is_empty());
    assert_eq!(std::fs::read_to_string(&profile).unwrap(), profile_text);
    let meta = host.meta.lock().unwrap();
    assert_eq!(meta[&(7, META_KEY.into())], "parent-unchanged");
    assert_eq!(meta[&(8, META_KEY.into())], "sibling-unchanged");
    assert_mock_rejection(&executable, dir.path(), &commands[1], &argv[1]);
    tracing::info!(
        "mock_cli child argv: {}",
        serde_json::to_string(&argv).unwrap()
    );
}

/// A prompt that starts with `-` stays one positional argument after `--`, every flag stays before it,
/// and the shell drops the trailing newline the way it does for any prompt.
#[cfg(unix)]
#[test]
fn dash_and_newline_prompts_reach_the_mock_cli_after_the_separator() {
    let dir = tempfile::tempdir().unwrap();
    let executable = dir.path().join("claude");
    tasty_test_support::write_executable(
        &executable,
        "#!/usr/bin/python3\nimport json,sys\nprint(json.dumps(sys.argv[1:]))\n",
    )
    .unwrap();
    let host = Host {
        child_offset: 1000,
        ..Host::default()
    };
    let prompts = ["-x", "--task x", "mcp\n", "hi\n"];
    for prompt in prompts {
        spawn(&host, json!({"prompt": prompt, "permission_mode": "plan"})).unwrap();
    }
    let commands: Vec<_> = host
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, _)| m == "surface.send")
        .map(|(_, p)| p["text"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(commands.len(), prompts.len());
    let argv = run_mock_child_commands(&host, dir.path(), &commands);
    for (args, expected) in argv.iter().zip(["-x", "--task x", "mcp", "hi"]) {
        assert_eq!(args, &vec!["--permission-mode", "plan", "--", expected]);
    }
}

/// 이 시험 사용자 설정에는 SessionStart 훅이 없다(시험 기본값). 그래서 위 시험의 짧은 한 단어도 위치 인자다.
/// 훅이 있으면 짧은 한 단어는 실행 줄에 넣지 않고 세션 시작 뒤 보낸다. 공백 있는 프롬프트는 그대로 위치 인자다.
#[cfg(unix)]
#[test]
fn short_words_reach_the_mock_cli_without_a_positional_prompt_when_the_hook_is_installed() {
    let _hook = crate::install::test_settings::install_session_start_hook();
    let dir = tempfile::tempdir().unwrap();
    let executable = dir.path().join("claude");
    tasty_test_support::write_executable(
        &executable,
        "#!/usr/bin/python3\nimport json,sys\nprint(json.dumps(sys.argv[1:]))\n",
    )
    .unwrap();
    let host = Host {
        child_offset: 1100,
        ..Host::default()
    };
    let prompts = ["-x", "--task x", "mcp\n", "hi\n"];
    for prompt in prompts {
        let out = spawn(&host, json!({"prompt": prompt, "permission_mode": "plan"})).unwrap();
        assert!(out.get("warning").is_none(), "{out}");
    }
    let commands: Vec<_> = host
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, _)| m == "surface.send")
        .map(|(_, p)| p["text"].as_str().unwrap().to_string())
        .collect();
    let argv = run_mock_child_commands(&host, dir.path(), &commands);
    assert_eq!(argv[0], vec!["--permission-mode", "plan"]);
    assert_eq!(argv[1], vec!["--permission-mode", "plan", "--", "--task x"]);
    assert_eq!(argv[2], vec!["--permission-mode", "plan"]);
    assert_eq!(argv[3], vec!["--permission-mode", "plan"]);
    let meta = host.meta.lock().unwrap();
    for (child, text) in [
        (1201, Some("-x")),
        (1202, None),
        (1203, Some("mcp")),
        (1204, Some("hi")),
    ] {
        let record = meta.get(&(child, crate::first_prompt::FIRST_PROMPT_META_KEY.into()));
        assert_eq!(
            record.map(|r| serde_json::from_str::<Value>(r).unwrap()["text"].clone()),
            text.map(|t| json!(t)),
            "child {child}"
        );
    }
}

/// spawn 이 자식 surface 에 한 호출(meta 쓰기·지우기·명령)의 (호출, 키) 목록.
fn child_calls(host: &Host, child: u32) -> Vec<(String, Value)> {
    host.calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, p)| {
            (m.starts_with("surface.meta.set") || m == "surface.meta.unset" || m == "surface.send")
                && p["surface_id"] == child
        })
        .cloned()
        .collect()
}

fn position(calls: &[(String, Value)], method: &str, key: &str) -> usize {
    calls
        .iter()
        .position(|(m, p)| m == method && (key.is_empty() || p["key"] == key))
        .unwrap_or_else(|| panic!("{method} {key} missing: {calls:?}"))
}

/// 짧은 한 단어 spawn. 세션 옵션 → 첫 프롬프트 기록 → 표지 → 명령 순서이고, 명령에는 같은 세션 id 만 있다.
#[test]
fn spawn_records_a_short_word_for_the_session_start_before_sending_the_command() {
    let _hook = crate::install::test_settings::install_session_start_hook();
    for (offset, prompt, text) in [
        (1200, "-x", "-x"),
        (1210, "mcp", "mcp"),
        (1220, "MCP", "MCP"),
        (1230, "code", "code"),
        (1240, "mcp\n", "mcp"),
    ] {
        let host = Host {
            child_offset: offset,
            ..Host::default()
        };
        let out = spawn(&host, json!({"prompt": prompt, "model": "opus"})).unwrap();
        assert!(out.get("warning").is_none(), "{out}");
        let child = 101 + offset;
        let calls = child_calls(&host, child);
        let options = position(&calls, "surface.meta.set", META_KEY);
        let record = position(
            &calls,
            "surface.meta.set",
            crate::first_prompt::FIRST_PROMPT_META_KEY,
        );
        let mark = position(
            &calls,
            "surface.meta.set",
            crate::session_start::LAUNCH_PROMPT_META_KEY,
        );
        let send = position(&calls, "surface.send", "");
        assert!(
            options < record && record < mark && mark < send,
            "{calls:?}"
        );
        let session: Value =
            serde_json::from_str(calls[options].1["value"].as_str().unwrap()).unwrap();
        let session = session["session"].as_str().unwrap().to_string();
        let record: Value =
            serde_json::from_str(calls[record].1["value"].as_str().unwrap()).unwrap();
        assert_eq!(
            record,
            json!({"session": session, "state": "pending", "text": text})
        );
        assert_eq!(
            calls[send].1["text"],
            format!(
                "TASTY_SURFACE_ID={child} TASTY_AGENT_ID=claude_s{child} TASTY_SESSION_TOKEN=mock-token claude --session-id {session} --model opus\r"
            ),
            "{prompt:?}"
        );
    }
}

/// 첫 프롬프트 기록을 쓰지 못하면 claude 를 띄우지 않는다. 대조: 같은 호스트에서 기록이 되면 명령 1건.
#[test]
fn spawn_does_not_start_claude_when_the_first_prompt_record_fails() {
    let _hook = crate::install::test_settings::install_session_start_hook();
    let host = Host {
        child_offset: 1300,
        fail_meta_set: Some(crate::first_prompt::FIRST_PROMPT_META_KEY),
        ..Host::default()
    };
    let err = spawn(&host, json!({"prompt": "mcp"})).unwrap_err();
    assert!(err.message.contains("meta write refused"), "{err:?}");
    assert!(
        child_calls(&host, 1401)
            .iter()
            .all(|(m, _)| m != "surface.send")
    );
    // 위치 인자 프롬프트는 첫 프롬프트 기록을 쓰지 않으므로 같은 호스트에서도 뜬다.
    spawn(&host, json!({"prompt": "fix the bug"})).unwrap();
    assert_eq!(
        child_calls(&host, 1402)
            .iter()
            .filter(|(m, _)| m == "surface.send")
            .count(),
        1
    );
    let host = Host {
        child_offset: 1310,
        ..Host::default()
    };
    spawn(&host, json!({"prompt": "mcp"})).unwrap();
    assert_eq!(
        child_calls(&host, 1411)
            .iter()
            .filter(|(m, _)| m == "surface.send")
            .count(),
        1
    );
}

/// 표지만 쓰지 못하면 지금처럼 경고 로그만 남기고 명령을 보낸다. 첫 프롬프트 기록은 남는다.
#[test]
fn spawn_still_starts_claude_when_only_the_prompt_mark_fails() {
    let _hook = crate::install::test_settings::install_session_start_hook();
    let host = Host {
        child_offset: 1400,
        fail_meta_set: Some(crate::session_start::LAUNCH_PROMPT_META_KEY),
        ..Host::default()
    };
    let out = spawn(&host, json!({"prompt": "mcp"})).unwrap();
    assert!(out.get("warning").is_none(), "{out}");
    let calls = child_calls(&host, 1501);
    assert_eq!(calls.iter().filter(|(m, _)| m == "surface.send").count(), 1);
    assert!(
        host.meta
            .lock()
            .unwrap()
            .contains_key(&(1501, crate::first_prompt::FIRST_PROMPT_META_KEY.into()))
    );
}

/// 훅이 없으면 짧은 한 단어도 위치 인자로 보내고 응답 경고에 이유를 싣는다. 공백 있는 프롬프트에는 새 경고가 없다.
#[test]
fn spawn_without_the_session_start_hook_keeps_the_word_positional_and_warns() {
    let host = Host {
        child_offset: 1500,
        ..Host::default()
    };
    let out = spawn(&host, json!({"prompt": "mcp"})).unwrap();
    let warning = out["warning"].as_str().unwrap();
    assert!(warning.contains("tasty claude install"), "{warning}");
    let calls = child_calls(&host, 1601);
    assert!(
        calls
            .iter()
            .all(|(_, p)| p["key"] != crate::first_prompt::FIRST_PROMPT_META_KEY),
        "{calls:?}"
    );
    assert!(
        calls[position(&calls, "surface.send", "")].1["text"]
            .as_str()
            .unwrap()
            .contains("-- \"$(cat -- "),
        "{calls:?}"
    );
    let out = spawn(&host, json!({"prompt": "fix the bug"})).unwrap();
    assert!(out.get("warning").is_none(), "{out}");
}

/// 세션 옵션 meta 에 남긴 세션 id.
fn session_of(calls: &[(String, Value)]) -> String {
    let options: Value = serde_json::from_str(
        calls[position(calls, "surface.meta.set", META_KEY)].1["value"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    options["session"].as_str().unwrap().to_string()
}

/// 보낸 실행 명령 하나.
fn sent_text(calls: &[(String, Value)]) -> String {
    calls[position(calls, "surface.send", "")].1["text"]
        .as_str()
        .unwrap()
        .to_string()
}

/// respawn 실행 명령에서 위치 인자 앞까지.
fn respawn_head(surface: u32, session: &str) -> String {
    format!(
        "TASTY_SURFACE_ID={surface} TASTY_AGENT_ID=claude_s{surface} TASTY_SESSION_TOKEN=mock-token claude --session-id {session}"
    )
}

/// 그 실행의 프롬프트 파일 하나를 읽어 `--` 뒤 위치 인자로 넘기고 읽은 뒤 지우는 줄이며 CR 로 끝난다.
/// 파일에는 받은 프롬프트를 그대로 쓴다.
fn assert_positional(
    host: &Host,
    text: &str,
    head: &str,
    surface: u32,
    session: &str,
    prompt: &str,
) {
    let path = tasty_plugin_agent_common::prompt_file::path_for_run(
        host.prompts.path(),
        "tasty-prompt-",
        surface,
        session,
    );
    let file = crate::session_options::posix_single_quote(path.to_str().unwrap());
    assert_eq!(
        text,
        format!(
            "touch -c -- {file} 2>/dev/null || true; cat -- {file} >/dev/null && \
             {head} -- \"$(cat -- {file} && rm -f -- {file} >/dev/null)\"\r"
        ),
        "{prompt:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        prompt,
        "{prompt:?}"
    );
}

/// respawn 이 쓰는 실행 함수도 같은 결정을 쓴다.
#[test]
fn respawn_start_uses_the_same_first_prompt_decision() {
    let thirty_two = "a".repeat(32);
    let thirty_three = "a".repeat(33);
    let cases: [(&str, Option<&str>); 5] = [
        ("mcp", Some("mcp")),
        ("!mcp", None),
        (thirty_two.as_str(), Some(thirty_two.as_str())),
        (thirty_three.as_str(), None),
        ("mcp\n", Some("mcp")),
    ];
    let hook = crate::install::test_settings::install_session_start_hook();
    for (i, (prompt, sent_later)) in cases.iter().enumerate() {
        let surface = 1900 + i as u32;
        let host = Host::default();
        let warning = crate::handlers::start_claude_in_surface(
            &host,
            surface,
            Some(prompt),
            None,
            None,
            crate::account_run::resolve::Launcher::Direct,
            &tr(),
        );
        assert_eq!(warning, None, "{prompt:?}");
        let calls = child_calls(&host, surface);
        let session = session_of(&calls);
        let text = sent_text(&calls);
        let record = host
            .meta
            .lock()
            .unwrap()
            .get(&(surface, crate::first_prompt::FIRST_PROMPT_META_KEY.into()))
            .map(|r| serde_json::from_str::<Value>(r).unwrap());
        assert_eq!(
            record,
            sent_later.map(|t| json!({"session": session, "state": "pending", "text": t})),
            "{prompt:?}"
        );
        let head = respawn_head(surface, &session);
        match sent_later {
            Some(_) => assert_eq!(text, format!("{head}\r"), "{prompt:?}"),
            None => assert_positional(&host, &text, &head, surface, &session, prompt),
        }
    }
    drop(hook);
    // 훅이 없으면 짧은 한 단어도 위치 인자로 보내고 경고가 있다.
    let host = Host::default();
    let warning = crate::handlers::start_claude_in_surface(
        &host,
        1910,
        Some("mcp"),
        None,
        None,
        crate::account_run::resolve::Launcher::Direct,
        &tr(),
    );
    assert_eq!(
        warning.as_deref(),
        Some(tr().t("claude.first_prompt.hooks_missing"))
    );
    assert!(
        !host
            .meta
            .lock()
            .unwrap()
            .contains_key(&(1910, crate::first_prompt::FIRST_PROMPT_META_KEY.into()))
    );
    let calls = child_calls(&host, 1910);
    let session = session_of(&calls);
    assert_positional(
        &host,
        &sent_text(&calls),
        &respawn_head(1910, &session),
        1910,
        &session,
        "mcp",
    );
    // 첫 프롬프트 기록을 쓰지 못하면 명령을 보내지 않고 경고를 돌려준다.
    let _hook = crate::install::test_settings::install_session_start_hook();
    let host = Host {
        fail_meta_set: Some(crate::first_prompt::FIRST_PROMPT_META_KEY),
        ..Host::default()
    };
    let warning = crate::handlers::start_claude_in_surface(
        &host,
        1911,
        Some("mcp"),
        None,
        None,
        crate::account_run::resolve::Launcher::Direct,
        &tr(),
    );
    assert!(warning.is_some_and(|w| w.contains("meta write refused")));
    assert!(
        child_calls(&host, 1911)
            .iter()
            .all(|(m, _)| m != "surface.send")
    );
}

/// POSIX shells need the brackets quoted; Git Bash on Windows reads the same rule.
const MODEL_ARG: &str = "'provider/model[1m]'";

/// Linux·macOS keep the double-quoted path; Git Bash on Windows leaves plain characters bare.
const SETTINGS_ARG: &str = if cfg!(windows) {
    "/profile.json"
} else {
    "\"/profile.json\""
};

#[cfg(not(windows))]
#[test]
fn settings_path_keeps_the_posix_double_quote_escapes() {
    assert_eq!(
        quote_path(r#"/home/user name/a\b"c$d`e.json"#),
        r#""/home/user name/a\\b\"c\$d\`e.json""#
    );
}

#[cfg(windows)]
#[test]
fn settings_path_uses_git_bash_single_quotes() {
    assert_eq!(
        quote_path(r"C:\Users\user name\profiles\reviewer.json"),
        r"'C:\Users\user name\profiles\reviewer.json'"
    );
    assert_eq!(
        quote_path(r"\\localhost\D$\x\r.json"),
        r"'\\localhost\D$\x\r.json'"
    );
}

/// Git Bash reads the Windows command lines, so backslashes, UNC prefixes, `$`, backquotes and
/// double quotes must stay literal; `'` and `!` leave the quotes.
#[test]
fn git_bash_quoting_keeps_windows_paths_literal() {
    let cases = [
        (
            r"C:\Users\user name\p\reviewer.json",
            r"'C:\Users\user name\p\reviewer.json'",
        ),
        (r"\\localhost\D$\x\r.json", r"'\\localhost\D$\x\r.json'"),
        (r"C:\a$HOME\r.json", r"'C:\a$HOME\r.json'"),
        (r"C:\a`id`\r.json", r"'C:\a`id`\r.json'"),
        (r"C:\a!b\r.json", r"'C:\a'\!'b\r.json'"),
        (r"C:\it's\r.json", r"'C:\it'\''s\r.json'"),
        (r#"C:\a"b\r.json"#, r#"'C:\a"b\r.json'"#),
        (r"C:\dir\", r"'C:\dir\'"),
        ("provider/model[1m]", "'provider/model[1m]'"),
        ("a&b", "'a&b'"),
        ("a;b", "'a;b'"),
        ("ultracode", "ultracode"),
    ];
    for (value, quoted) in cases {
        assert_eq!(posix_single_quote(value), quoted, "{value}");
    }
}

/// The quoted word must come back unchanged from an interactive-style bash with history
/// expansion on. Skipped where bash is missing.
#[cfg(unix)]
#[test]
fn git_bash_quoting_round_trips_through_bash() {
    let values = [
        r"C:\Users\user name\p\reviewer.json",
        r"\\localhost\D$\x\r.json",
        r"C:\a$HOME`id`\r.json",
        r"C:\a!b\r.json",
        r"C:\it's\r.json",
        r#"C:\a"b\r.json"#,
        r"C:\dir\",
        "provider/model[1m]",
        "a&b;c|d<e>f*",
    ];
    let script = values
        .iter()
        .map(|v| format!("printf '%s\\0' {}", posix_single_quote(v)))
        .collect::<Vec<_>>()
        .join("\n");
    let output = match std::process::Command::new("bash")
        .args([
            "--norc",
            "--noprofile",
            "-c",
            &format!("set -H -o history\n{script}"),
        ])
        .output()
    {
        Ok(output) => output,
        Err(e) => {
            tracing::warn!("bash unavailable, round trip not checked: {e}");
            return;
        }
    };
    assert!(output.status.success(), "{output:?}");
    let words: Vec<&str> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .split_terminator('\0')
        .collect();
    assert_eq!(words, values);
}

#[test]
fn hook_restore_and_reboot_preserve_options_and_settings_without_permission_persistence() {
    let dir = tempfile::tempdir().unwrap();
    let options = SessionOptions::parse(
        &json!({"model":"provider/model[1m]", "effort":"ultracode"}),
        &tr(),
    )
    .unwrap();
    store(Some(dir.path()), "sess-a", &options);
    let host = Host::default();
    let mut calls = vec![PlannedCall::MetaSet {
        surface_id: 999,
        key: RESTORE_COMMAND_META_KEY,
        value: crate::reboot::resume_command_line("sess-a", Some("/profile.json")),
    }];
    session_start(&mut calls, &host, 999, Some(dir.path()), "sess-a", &tr());
    let PlannedCall::MetaSet { value, .. } = &calls[0] else {
        panic!("restore command was not refreshed: {:?}", calls[0]);
    };
    assert_eq!(
        value,
        &format!(
            "claude -r sess-a --settings {SETTINGS_ARG} --model {MODEL_ARG} --effort ultracode"
        )
    );
    assert!(matches!(&calls[1], PlannedCall::MetaSet {key, value, ..}
        if *key == META_KEY && value == &bound_json("sess-a", false, &options).to_string()));
    let reboot =
        crate::reboot::resume_with_options("sess-a", Some("/profile.json"), Some("plan"), &options);
    assert_eq!(
        reboot,
        format!(
            "claude -r sess-a --settings {SETTINGS_ARG} --permission-mode plan --model {MODEL_ARG} --effort ultracode\r"
        )
    );
    std::fs::write(record_path(Some(dir.path()), "sess-a").unwrap(), "bad JSON").unwrap();
    session_start(&mut calls, &host, 999, Some(dir.path()), "sess-a", &tr());
    assert!(!calls.iter().any(
        |call| matches!(call, PlannedCall::MetaSet { key, .. } if *key == RESTORE_COMMAND_META_KEY)
    ));
}

#[test]
fn registered_profile_is_not_edited_by_explicit_model_and_effort() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("profile.json");
    let body = r#"{"model":"profile-model","effortLevel":"low","env":{"KEEP":"yes"}}"#;
    std::fs::write(&source, body).unwrap();
    crate::profile::register(Some(dir.path()), "worker", &source).unwrap();
    let params = json!({"profile": "worker", "model": "opus", "effort": "high"});
    let file = crate::handlers::resolve_profile_file_param(Some(dir.path()), &params, &tr())
        .unwrap()
        .unwrap();
    let options = SessionOptions::parse(&params, &tr()).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&std::fs::read_to_string(&file).unwrap()).unwrap(),
        serde_json::from_str::<Value>(body).unwrap()
    );
    let command = format!("claude --settings {}{}", quote_path(&file), options.flags());
    assert!(command.ends_with(" --model opus --effort high"));
    assert_eq!(std::fs::read_to_string(&source).unwrap(), body);
}

#[test]
fn r1_old_metadata_migrates_only_with_session_ownership_or_a_matching_durable_record() {
    let dir = tempfile::tempdir().unwrap();
    let host = Host::default();
    let a = SessionOptions::parse(&json!({"model":"opus", "effort":"high"}), &tr()).unwrap();
    let b = SessionOptions::parse(&json!({"model":"sonnet"}), &tr()).unwrap();
    host.meta
        .lock()
        .unwrap()
        .insert((42, META_KEY.into()), a.json().to_string());
    // Unknown ownership cannot justify binding an old explicit model to an arbitrary session.
    assert!(load(&host, 42, Some(dir.path()), "session-a", &tr()).is_err());
    assert!(!record_path(Some(dir.path()), "session-a").unwrap().exists());
    store(Some(dir.path()), "session-b", &b);
    assert_eq!(
        load(&host, 42, Some(dir.path()), "session-b", &tr()).unwrap(),
        b
    );
    host.meta.lock().unwrap().insert(
        (42, crate::stop_pairing::SETTINGS_SESSION_META_KEY.into()),
        "session-a".into(),
    );
    assert_eq!(
        load(&host, 42, Some(dir.path()), "session-a", &tr()).unwrap(),
        a
    );
    assert_eq!(
        load(&host, 42, Some(dir.path()), "new-session", &tr()).unwrap(),
        SessionOptions::default()
    );
    let mut calls = Vec::new();
    session_start(&mut calls, &host, 42, Some(dir.path()), "session-a", &tr());
    assert!(matches!(&calls[0], PlannedCall::MetaSet { value, .. }
        if serde_json::from_str::<Value>(value).unwrap()["session"] == "session-a"));
}

#[test]
fn r1_missing_records_are_distinct_from_host_read_failures_corruption_and_io_errors() {
    struct FailedHost;
    impl HostCall for FailedHost {
        fn call(&self, _: &str, _: Value) -> Result<Value, tasty_plugin_sdk::PluginError> {
            Err(tasty_plugin_sdk::PluginError::HostClosed)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let host = Host::default();
    assert_eq!(
        load(&host, 42, Some(dir.path()), "absent", &tr()).unwrap(),
        SessionOptions::default()
    );
    assert!(load(&FailedHost, 42, Some(dir.path()), "absent", &tr()).is_err());
    let path = record_path(Some(dir.path()), "unreadable").unwrap();
    std::fs::create_dir_all(&path).unwrap(); // EISDIR on read, even under privileged test users.
    assert!(load(&host, 42, Some(dir.path()), "unreadable", &tr()).is_err());
    for corrupt in [
        "bad JSON",
        "null",
        r#"{"schema":99}"#,
        r#"{"schema":2,"session":"a","pending":false,"options":null}"#,
    ] {
        host.meta
            .lock()
            .unwrap()
            .insert((42, META_KEY.into()), corrupt.into());
        assert!(
            load(&host, 42, Some(dir.path()), "absent", &tr()).is_err(),
            "{corrupt}"
        );
    }
}

#[test]
fn r1_malformed_meta_reply_is_not_a_successful_omitted_option() {
    struct MalformedHost(Value);
    impl HostCall for MalformedHost {
        fn call(&self, _: &str, _: Value) -> Result<Value, tasty_plugin_sdk::PluginError> {
            Ok(self.0.clone())
        }
    }
    for reply in [json!({}), json!({"value": 42}), json!({"value": false})] {
        let host = MalformedHost(reply);
        assert!(load(&host, 42, None, "session-a", &tr()).is_err());
        assert!(stale_start(&host, 42, "session-a", &tr()).is_err());
    }
    assert_eq!(
        load(
            &MalformedHost(json!({"value": null})),
            42,
            None,
            "session-a",
            &tr()
        )
        .unwrap(),
        SessionOptions::default()
    );
}

/// spawn은 자식 세션을 한 번 발급하고, 받은 토큰을 그 자식의 Claude 실행 줄에 붙인다.
#[test]
fn spawn_issues_the_child_session_with_the_agent_namespaces() {
    let host = Host::default();
    let out = spawn(&host, json!({})).unwrap();
    let child = out["child_surface_id"].as_u64().unwrap();
    let calls = host.calls.lock().unwrap().clone();
    let issued: Vec<_> = calls
        .iter()
        .filter(|(m, _)| m == "session.issue")
        .map(|(_, p)| p.clone())
        .collect();
    assert_eq!(
        issued,
        vec![json!({
            "agent_id": format!("claude_s{child}"),
            "permissions": [
                "surface.read",
                "surface.write",
                "terminal.write",
                "terminal.read",
                "notification",
                "telemetry",
                "agent",
                "ipc.invoke:claude",
                "ipc.invoke:codex",
                "ipc.invoke:pi",
            ],
        })]
    );
    let lines: Vec<_> = calls
        .iter()
        .filter(|(m, p)| m == "surface.send" && p["surface_id"] == json!(child))
        .map(|(_, p)| p["text"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("TASTY_SESSION_TOKEN=mock-token "),
        "{}",
        lines[0]
    );
}

/// 로컬 spawn 의 자식 수 경고와 첫 프롬프트 경고가 둘 다 이 순서로 남는다.
#[test]
fn spawn_keeps_the_child_count_warning_and_the_first_prompt_warning() {
    let host = Host {
        child_offset: 1700,
        idle_children: 7,
        ..Host::default()
    };
    let out = spawn(&host, json!({"prompt": "mcp"})).unwrap();
    let warning = out["warning"].as_str().unwrap();
    let (census, first) = warning.rsplit_once('\n').unwrap();
    assert!(census.contains("Idle children"), "{warning}");
    assert_eq!(
        first,
        tr().t("claude.first_prompt.hooks_missing"),
        "{warning}"
    );
}

fn sends(host: &Host) -> usize {
    let calls = host.calls.lock().unwrap();
    calls.iter().filter(|(m, _)| m == "surface.send").count()
}

/// 줄이 가지 않았다고 확정된 실행의 프롬프트 파일은 바로 지운다. 줄이 갔거나 갔는지 알 수 없는 실행의 파일은
/// 읽을 셸의 몫으로 남긴다.
#[test]
fn the_prompt_file_is_removed_only_when_the_line_certainly_did_not_go() {
    use tasty_plugin_sdk::PluginError;
    type Fail = fn() -> PluginError;
    let cases: [(Option<Fail>, bool); 5] = [
        (None, true),
        (
            Some(|| PluginError::HostCall {
                method: "surface.send".into(),
                message: "no such surface".into(),
                code: None,
            }),
            false,
        ),
        (Some(|| PluginError::LockPoisoned("host writer")), false),
        (Some(|| PluginError::HostClosed), true),
        (
            Some(|| PluginError::HostCallTimeout {
                method: "surface.send".into(),
                timeout: std::time::Duration::from_secs(1),
            }),
            true,
        ),
    ];
    for (i, (fail_send, kept)) in cases.into_iter().enumerate() {
        let host = Host {
            child_offset: 2100 + 10 * i as u32,
            fail_send,
            ..Host::default()
        };
        let out = spawn(&host, json!({"prompt": "fix the bug"}));
        assert_eq!(out.is_ok(), fail_send.is_none(), "case {i}: {out:?}");
        assert_eq!(sends(&host), 1, "case {i}");
        let files = host.prompts.files();
        assert_eq!(files.len(), usize::from(kept), "case {i}: {files:?}");
        if kept {
            assert_eq!(
                std::fs::read_to_string(&files[0]).unwrap(),
                "fix the bug",
                "case {i}"
            );
        }
    }
}

/// 프롬프트 파일을 쓰지 못하거나 그 경로를 줄에 그대로 넣을 수 없으면 실행 줄을 보내지 않고 spawn 이
/// 오류로 끝난다. 세션 토큰도 발급하지 않고, 뜨지 않을 세션을 자식 surface 에 적지도 않는다. 적어 두면 그
/// 터미널에서 사람이 직접 띄운 Claude 의 SessionStart 가 옛 실행의 것으로 버려진다.
#[test]
fn spawn_sends_no_line_when_the_prompt_file_cannot_be_prepared() {
    let base = tempfile::tempdir().unwrap();
    #[allow(unused_mut)]
    let mut dirs = vec![
        (
            base.path().join("missing"),
            "claude.prompt_file.write_failed",
        ),
        (base.path().join("a\tb"), "claude.prompt_file.path_control"),
    ];
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        dirs.push((
            base.path().join(std::ffi::OsStr::from_bytes(b"\xff")),
            "claude.prompt_file.path_not_utf8",
        ));
    }
    for (i, (dir, key)) in dirs.into_iter().enumerate() {
        let host = Host {
            child_offset: 2200 + 10 * i as u32,
            ..Host::default()
        };
        let _dir = crate::prompt_files::test_dir::scoped_at(dir);
        let err = spawn(&host, json!({"prompt": "fix the bug"})).unwrap_err();
        // 문구의 앞부분(첫 자리 표시 앞)이 그 키의 것이다.
        let lead = tr().t(key).split("{}").next().unwrap().to_string();
        assert!(err.message.starts_with(&lead), "{key}: {}", err.message);
        assert_eq!(sends(&host), 0, "{key}");
        let calls = host.calls.lock().unwrap();
        assert!(calls.iter().all(|(m, _)| m != "session.issue"), "{key}");
        assert!(
            calls
                .iter()
                .all(|(m, p)| m != "surface.meta.set" || p["key"] != META_KEY),
            "{key}"
        );
        let meta = host.meta.lock().unwrap();
        assert!(meta.keys().all(|(_, k)| k != META_KEY), "{key}: {meta:?}");
    }
    assert_eq!(std::fs::read_dir(base.path()).unwrap().count(), 0);
    // 대조: 같은 요청이 쓸 수 있는 폴더에서는 줄을 한 번 보내고 그 실행의 세션을 자식에 적는다.
    let host = Host {
        child_offset: 2290,
        ..Host::default()
    };
    spawn(&host, json!({"prompt": "fix the bug"})).unwrap();
    assert_eq!(sends(&host), 1);
    let meta = host.meta.lock().unwrap();
    assert_eq!(meta.keys().filter(|(_, k)| k == META_KEY).count(), 1);
}

/// 프롬프트 파일을 쓴 뒤 세션 기록이 거절되면 줄을 보내지 않고, 써 둔 파일도 남기지 않는다.
#[test]
fn a_refused_session_record_leaves_no_prompt_file_and_sends_no_line() {
    let host = Host {
        child_offset: 2400,
        fail_meta_set: Some(META_KEY),
        ..Host::default()
    };
    spawn(&host, json!({"prompt": "fix the bug"})).unwrap_err();
    assert_eq!(sends(&host), 0);
    assert_eq!(host.prompts.files(), Vec::<std::path::PathBuf>::new());
    // 대조: 기록이 되면 같은 요청이 파일 하나를 남기고 줄을 보낸다.
    let host = Host {
        child_offset: 2410,
        ..Host::default()
    };
    spawn(&host, json!({"prompt": "fix the bug"})).unwrap();
    assert_eq!(sends(&host), 1);
    assert_eq!(host.prompts.files().len(), 1);
}

/// respawn 이 쓰는 실행 함수는 프롬프트 파일을 쓰지 못하면 줄을 보내지 않고 그 이유를 경고로 돌려준다.
#[test]
fn respawn_start_turns_a_prompt_file_failure_into_a_warning_without_sending() {
    let base = tempfile::tempdir().unwrap();
    let host = Host::default();
    let _dir = crate::prompt_files::test_dir::scoped_at(base.path().join("missing"));
    let warning = crate::handlers::start_claude_in_surface(
        &host,
        2300,
        Some("fix the bug"),
        None,
        None,
        crate::account_run::resolve::Launcher::Direct,
        &tr(),
    );
    let lead = tr()
        .t("claude.prompt_file.write_failed")
        .split("{}")
        .next()
        .unwrap()
        .to_string();
    assert!(
        warning.as_deref().is_some_and(|w| w.starts_with(&lead)),
        "{warning:?}"
    );
    assert_eq!(sends(&host), 0);
}

/// 계정 helper 줄: 토큰과 프롬프트는 줄에 넣지 않고 파일로 넘기며, 옵션은 `--` 뒤 claude 인자다.
#[test]
fn a_helper_start_sends_the_helper_line_and_hands_the_token_and_prompt_over_as_files() {
    use crate::account_run::resolve::Launcher;
    use tasty_plugin_agent_common::accounts::AccountArg;

    let host = Host::default();
    let surface = 1950;
    let options = SessionOptions::parse(
        &json!({"model": "opus", "context_window": 1000000, "auto_compact_tokens": 500000}),
        &tr(),
    )
    .unwrap();
    crate::handlers::start_claude_with_options(
        &host,
        surface,
        Some("fix the 'bug'\n"),
        None,
        Some("plan"),
        &options,
        Launcher::Helper {
            program: "/opt/t/tasty-plugin-claude".into(),
            account: AccountArg::SystemDefault,
        },
        &tr(),
    )
    .unwrap();
    let calls = child_calls(&host, surface);
    let session = session_of(&calls);
    let text = sent_text(&calls);
    assert!(!text.contains("mock-token"), "{text}");
    let files = host.prompts.files();
    assert_eq!(files.len(), 2, "{files:?}");
    let pick = |prefix: &str| {
        files
            .iter()
            .find(|f| f.file_name().unwrap().to_string_lossy().starts_with(prefix))
            .unwrap()
            .clone()
    };
    let prompt = pick(crate::prompt_files::PREFIX);
    let token = pick(crate::prompt_files::TOKEN_PREFIX);
    assert_eq!(std::fs::read_to_string(&prompt).unwrap(), "fix the 'bug'\n");
    assert_eq!(std::fs::read_to_string(&token).unwrap(), "mock-token");
    assert_eq!(
        text,
        format!(
            "'/opt/t/tasty-plugin-claude' 'run' '--account' 'system' '--surface' '{surface}' \
             '--agent-id' 'claude_s{surface}' '--token-file' {} '--prompt-file' {} \
             '--prompt-trim-trailing-newlines' '--disable-1m-context' '0' '--' '--session-id' '{session}' \
             '--permission-mode' 'plan' '--model' 'opus[1m]' '--autocompact' '500000'\r",
            crate::account_run::line::shell_word(token.to_str().unwrap()).unwrap(),
            crate::account_run::line::shell_word(prompt.to_str().unwrap()).unwrap()
        )
    );
}

/// 줄에 넣을 수 없는 값이 있으면 기록과 파일을 남기지 않고 오류다.
#[test]
fn a_helper_start_with_a_value_it_cannot_quote_records_nothing() {
    use crate::account_run::resolve::Launcher;
    use tasty_plugin_agent_common::accounts::AccountArg;

    let host = Host::default();
    let err = crate::handlers::start_claude_with_options(
        &host,
        1951,
        Some("a long prompt with words"),
        Some("/p/a\nb.json"),
        None,
        &SessionOptions::default(),
        Launcher::Helper {
            program: "/opt/t/tasty-plugin-claude".into(),
            account: AccountArg::SystemDefault,
        },
        &tr(),
    )
    .unwrap_err();
    assert!(err.message.contains("--settings"), "{}", err.message);
    assert!(host.calls.lock().unwrap().is_empty());
    assert!(host.prompts.files().is_empty());
}
