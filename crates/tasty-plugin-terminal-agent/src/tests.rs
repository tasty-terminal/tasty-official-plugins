use super::*;
use std::{cell::RefCell, collections::HashMap};
#[cfg(unix)]
use std::{path::Path, process::Command};
use tasty_plugin_sdk::PluginError;

#[derive(Default)]
struct Host {
    meta: RefCell<HashMap<(u32, String), Value>>,
    calls: RefCell<Vec<(String, Value)>>,
}

impl HostCall for Host {
    fn call(&self, method: &str, p: Value) -> std::result::Result<Value, PluginError> {
        self.calls.borrow_mut().push((method.into(), p.clone()));
        let key = || {
            (
                p["surface_id"].as_u64().unwrap() as u32,
                p["key"].as_str().unwrap().to_owned(),
            )
        };
        Ok(match method {
            "workspace.create" => json!({"id":33,"surface_id":7}),
            "terminal.spawn" => json!({"child_surface_id":7}),
            "session.issue" => json!({"token":"example_token"}),
            "terminal.state" => json!({"surface_id":7,"state":"idle"}),
            "terminal.tell" => json!({"surface_id":7}),
            "surface.meta.get" => json!({"value":self.meta.borrow().get(&key())}),
            "surface.meta.set" => {
                self.meta.borrow_mut().insert(key(), p["value"].clone());
                json!({})
            }
            "surface.meta.unset" => {
                self.meta.borrow_mut().remove(&key());
                json!({})
            }
            "hook.list" => json!([]),
            "hook.set" => json!({"hook_id":1}),
            _ => json!({}),
        })
    }
}

fn both(mut run: impl FnMut(Runtime, Host, &str)) {
    for (agent, id, session) in [
        (
            Agent::Omp,
            "com.tasty.omp",
            "32416e99-4941-48f4-82a0-1a356e4ed964",
        ),
        (
            Agent::OpenCode,
            "com.tasty.opencode",
            "ses_d7cb50542ffeQ0TyrfV4Azo19Z",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime {
            agent,
            id,
            version: "test",
            script: dir.path().join("script's name"),
            tr: Translator::default(),
        };
        run(rt, Host::default(), session)
    }
}

#[test]
fn rejects_bad_targets_and_session_injection_before_host_calls() {
    both(|rt, h, _| {
        for p in [
            json!({"session":"ses_x; uname"}),
            json!({"session":"../session"}),
            json!({"task":"x\0y"}),
        ] {
            assert!(rt.start(&h, &p, None, None).is_err());
        }
        assert!(
            rt.dispatch(
                &h,
                &format!("{}.state", rt.agent.name()),
                &json!({"surface":1,"surface_id":2})
            )
            .is_err()
        );
        assert!(h.calls.borrow().is_empty());
    });
}

#[test]
fn spawn_arms_before_input_and_keeps_prompt_out_of_shell_history() {
    both(|rt, h, session| {
        let body = "--hello\n$(false) ' ;\n";
        let out = rt
            .start(
                &h,
                &json!({"workspace":"33","session":session,"prompt":body}),
                Some(8),
                None,
            )
            .unwrap();
        assert_eq!(out["session_id"], session);
        let calls = h.calls.borrow();
        let (method, p) = calls.last().unwrap();
        assert_eq!(method, "surface.send");
        let line = p["text"].as_str().unwrap();
        assert!(!line.contains(body));
        assert!(!line.contains("example_token"));
        assert!(!line.contains("TASTY_BRIDGE_OPTIONS"));
        assert!(line.contains(session));
        assert!(line.ends_with('\r'));
        assert_eq!(calls.iter().filter(|(m, _)| m == "hook.set").count(), 3);
        let path = std::fs::read_dir(rt.script.parent().unwrap())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let context: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(context["prompt"], body);
        assert_eq!(context["token"], "example_token");
    })
}

#[test]
fn spawn_rejects_unsupported_or_malformed_options_before_creating_a_surface() {
    both(|rt, h, _| {
        let mut cases = vec![
            (json!({"model":"--config=/tmp/other"}), "model"),
            (json!({"model":"model\rnext command"}), "model"),
            (json!({"effort":7}), "effort"),
            (json!({"effort":"--help"}), "effort"),
            (json!({"context_window":16000}), "context_window"),
        ];
        cases.extend(if rt.agent == Agent::Omp {
            vec![
                (json!({"auto_compact_tokens":0}), "auto_compact_tokens"),
                (json!({"auto_compact_tokens":1.5}), "auto_compact_tokens"),
                (json!({"auto_compact_tokens":"500"}), "auto_compact_tokens"),
                (
                    json!({"auto_compact_tokens":9007199254740992_u64}),
                    "auto_compact_tokens",
                ),
                (json!({"extended_context":"false"}), "extended_context"),
                (json!({"extended_context_cli":"yes"}), "extended_context"),
                (json!({"effort":"very-high"}), "effort"),
            ]
        } else {
            vec![
                (json!({"model":"model-without-provider"}), "provider/model"),
                (json!({"extended_context":false}), "extended_context"),
                (json!({"auto_compact_tokens":500}), "auto_compact_tokens"),
            ]
        });
        for (mut p, field) in cases {
            p["workspace"] = json!("33");
            p["surface"] = json!(8);
            let err = rt
                .dispatch(&h, &format!("{}.spawn", rt.agent.name()), &p)
                .unwrap_err();
            assert_eq!(err.code, -32602);
            assert!(err.message.contains(field), "{}", err.message);
        }
        assert!(h.calls.borrow().is_empty());
    });
}

/// Writes an executable file. Use this, not `fs::write` and a chmod, for a file that the test
/// runs by its path.
///
/// A child process writes the file. If this process had it open for writing, a child that
/// another test thread starts at that moment would hold a copy of the descriptor until its
/// own exec, and running the file in that time fails with ETXTBSY ("Text file busy").
#[cfg(unix)]
fn write_executable(path: &Path, body: impl AsRef<[u8]>) -> std::io::Result<()> {
    use std::io::{Error, Write};
    use std::process::Stdio;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut child = Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()?;
    // The temporary drops the pipe, so that cat sees the end of the body.
    let sent = child
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(body.as_ref());
    let status = child.wait()?;
    if !status.success() {
        return Err(Error::other(format!("write {}: {status}", path.display())));
    }
    sent
}

// Runs the built command lines with sh and stand-in executables.
#[cfg(unix)]
#[test]
fn spawn_and_successive_restores_forward_options_without_shell_expansion() {
    both(|rt, h, session| {
        let dir = rt.script.parent().unwrap();
        let model = "provider/model'$(false);";
        let mut params = json!({"workspace":"33","model":model,"effort":"high"});
        if rt.agent == Agent::Omp {
            params["extended_context_cli"] = json!("false");
            params["auto_compact_tokens"] = json!(34567);
        }
        for name in ["omp", "node"] {
            let path = dir.join(name);
            write_executable(
                &path,
                concat!(
                    "#!/bin/sh\n",
                    "printf '%s\\n' \"$TASTY_BRIDGE_OPTIONS\"\n",
                    "for arg do\n",
                    "  printf '%s\\n' \"$arg\"\n",
                    "  case $arg in --config=*) cat \"${arg#--config=}\" ;; esac\n",
                    "done\n",
                ),
            )
            .unwrap();
        }
        let run = |line: &str| {
            let mut paths = vec![dir.to_path_buf()];
            paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
            let out = Command::new("sh")
                .args(["-c", line.trim_end_matches('\r')])
                .env("PATH", std::env::join_paths(paths).unwrap())
                .env("TMPDIR", dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{:?}", out);
            String::from_utf8(out.stdout).unwrap()
        };
        let options = |output: &str| {
            let raw = output.lines().next().unwrap();
            let options: Value = serde_json::from_str(raw).unwrap();
            assert_eq!(options["model"], model);
            assert_eq!(options["effort"], "high");
            if rt.agent == Agent::Omp {
                assert_eq!(options["extended_context"], false);
                assert_eq!(options["auto_compact_tokens"], 34567);
                let args: Vec<_> = output.lines().collect();
                assert!(args.contains(&format!("--model={model}").as_str()));
                assert!(args.contains(&"--thinking=high"));
                let overlay: Value = serde_json::from_str(args.last().unwrap()).unwrap();
                assert_eq!(
                    overlay,
                    json!({"extendedContext":false,"compaction":{"thresholdTokens":34567}})
                );
                let path = args
                    .iter()
                    .find_map(|arg| arg.strip_prefix("--config="))
                    .unwrap();
                assert!(!std::path::Path::new(path).exists());
            }
            raw.to_owned()
        };

        rt.start(&h, &params, Some(8), None).unwrap();
        let initial = run(h.calls.borrow().last().unwrap().1["text"].as_str().unwrap());
        let generation = rt.meta(&h, 7, "gen").unwrap().unwrap();
        let mut output = initial;
        for (host, event, generation) in [
            (h, "session-start", generation),
            (Host::default(), "restore", uuid::Uuid::new_v4().to_string()),
        ] {
            let spawn_options = options(&output);
            rt.report(
                &host,
                7,
                &json!({"event":event,"gen":generation,"ord":1,"session":session,"spawn_options":spawn_options}),
            )
            .unwrap();
            let cmd = host.meta.borrow()[&(7, "restore.command".into())]
                .as_str()
                .unwrap()
                .to_owned();
            output = run(&cmd);
            assert_eq!(options(&output), spawn_options);
            assert!(output.lines().any(|arg| arg == session));
        }
    });
}

#[test]
fn session_binding_order_and_restore_are_per_run() {
    both(|rt, h, session| {
        let out = rt
            .start(&h, &json!({"directory":"/tmp"}), None, None)
            .unwrap();
        assert_eq!(out["workspace_id"], 33);
        let generation = rt.meta(&h, 7, "gen").unwrap().unwrap();
        let send = |event: &str, ord: u32, g: &str| {
            rt.report(
                &h,
                7,
                &json!({"event":event,"ord":ord,"gen":g,"session":session}),
            )
            .unwrap()
        };
        assert_eq!(send("pending", 1, &generation)["state"], "active");
        let cmd = h.meta.borrow()[&(7, "restore.command".into())]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(cmd.ends_with(session));
        assert!(!cmd.contains("PROMPT") && !cmd.contains("TOKEN") && !cmd.contains(&generation));
        assert_eq!(send("turn-start", 2, &generation)["state"], "active");
        assert_eq!(send("input-wait", 3, &generation)["state"], "needs_input");
        assert_eq!(send("input-done", 4, &generation)["state"], "active");
        assert_eq!(send("settled", 5, &generation)["state"], "idle");
        assert_eq!(send("settled", 5, &generation)["ignored"], "order");
        assert_eq!(
            h.calls
                .borrow()
                .iter()
                .filter(|(m, p)| m == "surface.fire_hook" && p["event"] == rt.agent.idle())
                .count(),
            1
        );
        let restored = uuid::Uuid::new_v4().to_string();
        assert_eq!(send("restore", 1, &restored)["state"], "idle");
        assert_eq!(send("session-end", 6, &generation)["ignored"], "generation");
        assert_eq!(
            rt.tell(&h, 7, &json!({"message":"hello","caller_surface":8}))
                .unwrap()["surface_id"],
            7
        );
        send("session-end", 2, &restored);
        assert!(rt.tell(&h, 7, &json!({"message":"hello"})).is_err());
    });
}

#[test]
fn a_self_addressed_tell_sends_input_without_arming_a_feedback_loop() {
    both(|rt, h, session| {
        rt.set(&h, 7, "session-id", session).unwrap();
        rt.tell(&h, 7, &json!({"message":"hello","caller_surface":7}))
            .unwrap();
        let calls = h.calls.borrow();
        assert!(calls.iter().any(|(m, _)| m == "terminal.tell"));
        assert!(calls.iter().all(|(m, _)| m != "hook.set"));
    });
}

#[test]
fn external_spawns_keep_the_child_context_without_arming_parent_hooks() {
    both(|rt, h, _| {
        let method = format!("{}.spawn", rt.agent.name());
        for p in [
            json!({"workspace":"33"}),
            json!({"workspace":"33","parent_external":"run:"}),
            json!({"workspace":"33","parent_external":"attach:o3"}),
            json!({"workspace":"33","parent_external":"task:t1","surface_id":8}),
        ] {
            assert!(rt.dispatch(&h, &method, &p).is_err());
        }
        assert!(h.calls.borrow().is_empty());

        for key in ["run:w-1-000007", "task:t1"] {
            let out = rt
                .dispatch(
                    &h,
                    &method,
                    &json!({"workspace":"33","parent_external":key,"prompt":"first instruction","model":"local/worker"}),
                )
                .unwrap();
            assert_eq!(out["child_surface_id"], 7);
            assert_eq!(out["parent_external"], key);
        }
        let calls = h.calls.borrow();
        let lines: Vec<_> = calls.iter().filter(|(m, _)| m == "surface.send").collect();
        assert_eq!(lines.len(), 2);
        for (_, params) in lines {
            assert!(params["text"].as_str().unwrap().contains("local/worker"));
        }
        let spawns: Vec<_> = calls
            .iter()
            .filter(|(m, _)| m == "terminal.spawn")
            .map(|(_, p)| p.clone())
            .collect();
        assert_eq!(
            spawns,
            [
                json!({"workspace":"33","parent_external":"run:w-1-000007"}),
                json!({"workspace":"33","parent_external":"task:t1"}),
            ]
        );
        assert_eq!(
            calls.iter().filter(|(m, _)| m == "session.issue").count(),
            2
        );
        assert!(!calls.iter().any(|(m, _)| m == "hook.set"));

        let paths = std::fs::read_dir(rt.script.parent().unwrap()).unwrap();
        for path in paths {
            let body: Value =
                serde_json::from_slice(&std::fs::read(path.unwrap().path()).unwrap()).unwrap();
            assert_eq!(body["prompt"], "first instruction");
            assert_eq!(body["token"], "example_token");
        }
    });
}

#[test]
fn workflow_reports_require_the_current_session_and_a_marked_start() {
    both(|rt, h, session| {
        let generation = uuid::Uuid::new_v4().to_string();
        rt.set(&h, 7, "gen", &generation).unwrap();
        let send = |event: &str, ord: u32, fields: Value| {
            let mut p = json!({"event":event,"ord":ord,"gen":generation,"session":session});
            p.as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            rt.report(&h, 7, &p).unwrap()
        };
        send("pending", 1, json!({}));
        send("settled", 2, json!({"final_answer":"old answer"}));
        send("turn-start", 3, json!({"prompt":"ordinary input"}));
        send("settled", 4, json!({"final_answer":"ordinary answer"}));
        let marked = json!({"prompt":"private instruction\n[tasty-task-attempt:one]"});
        send("turn-start", 5, marked.clone());
        let out = send(
            "settled",
            6,
            json!({"session":"different session","final_answer":"wrong session"}),
        );
        assert_eq!(out["ignored"], "session");
        let answer = json!({"final_answer":"real answer"});
        assert_eq!(send("settled", 6, answer.clone())["state"], "idle");
        assert_eq!(send("settled", 6, answer)["ignored"], "order");
        send(
            "settled",
            7,
            json!({"final_answer":"another unpaired answer"}),
        );
        send("turn-start", 8, json!({}));
        send(
            "turn-prompt",
            9,
            json!({"prompt":"[tasty-task-attempt:two]"}),
        );
        // An intermediate OMP settle still fires its existing display hooks.
        send("settled", 10, json!({}));
        send("turn-start", 11, json!({}));
        send("settled", 12, json!({"turn_error":"provider failed"}));
        send("turn-prompt", 13, marked);
        let restore = uuid::Uuid::new_v4().to_string();
        send("session-start", 14, json!({"session": session}));
        let late = rt.report(&h, 7, &json!({
            "event":"settled","ord":15,"gen":restore,"session":session,"final_answer":"wrong generation",
        })).unwrap();
        assert_eq!(late["ignored"], "generation");
        send(
            "settled",
            15,
            json!({"final_answer":"ended after a rebind"}),
        );

        let calls = h.calls.borrow();
        let reports: Vec<_> = calls
            .iter()
            .filter(|(m, _)| m == "agent.task_turn_report")
            .map(|(_, p)| p)
            .collect();
        assert_eq!(reports.len(), 6);
        for report in &reports {
            assert_eq!(report["provider"], rt.agent.name());
            assert_eq!(report["surface_id"], 7);
            assert!(report.get("prompt").is_none());
        }
        assert_eq!(reports[0]["prompt_seen"], true);
        assert!(reports[0]["attempt_marker"].is_null());
        assert_eq!(reports[1]["attempt_marker"], "one");
        assert_eq!(reports[2]["final_answer"], "real answer");
        assert_eq!(reports[3]["attempt_marker"], "two");
        assert_eq!(reports[4]["error"], "provider failed");
        assert!(reports[4].get("final_answer").is_none());
        assert_eq!(reports[5]["attempt_marker"], "one");
        assert_eq!(
            calls
                .iter()
                .filter(|(m, p)| m == "surface.fire_hook" && p["event"] == rt.agent.idle())
                .count(),
            7,
        );
    });
}

#[test]
fn opencode_needs_both_limits_and_a_model_for_its_server() {
    let agent = Agent::OpenCode;
    let valid = json!({"model":"local/demo","context_window":128000,"max_output_tokens":8192});
    assert_eq!(
        agent.spawn_options(&valid).unwrap(),
        *valid.as_object().unwrap()
    );
    for input in [
        json!({"model":"local/demo","context_window":128000}),
        json!({"model":"local/demo","max_output_tokens":8192}),
        json!({"model":"local/demo","context_window":8000,"max_output_tokens":8000}),
        json!({"model":"local/demo","context_window":1.5,"max_output_tokens":1}),
    ] {
        assert!(agent.spawn_options(&input).is_err());
    }
}
