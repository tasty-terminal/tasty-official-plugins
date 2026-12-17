use super::*;
use std::{cell::RefCell, collections::HashMap};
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
            assert!(rt.start(&h, &p, None).is_err());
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
            )
            .unwrap();
        assert_eq!(out["session_id"], session);
        let calls = h.calls.borrow();
        let (method, p) = calls.last().unwrap();
        assert_eq!(method, "surface.send");
        let line = p["text"].as_str().unwrap();
        assert!(!line.contains(body));
        assert!(!line.contains("example_token"));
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
fn session_binding_order_and_restore_are_per_run() {
    both(|rt, h, session| {
        let out = rt.start(&h, &json!({"directory":"/tmp"}), None).unwrap();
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
