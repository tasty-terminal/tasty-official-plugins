use super::*;
use tasty_plugin_agent_common::{
    completion_gate::Threshold,
    host_call::line_not_sent,
    prompt_file::{self, PromptFile},
};
use uuid::Uuid;

pub(super) const PREFIX: &str = "tasty-agent-prompt-";
fn quote(s: &str) -> String {
    shell_escape::unix::escape(s.into()).into_owned()
}

impl Runtime {
    // Restore has no dependency on the former surface, token or initial prompt.
    pub(super) fn command(&self, session: Option<&str>, resume: bool) -> Result<String> {
        let script = quote(
            prompt_file::shell_text(&self.script).map_err(|_| Error::new("invalid script path"))?,
        );
        // Interactive shell initialization can put an older Tasty ahead of the
        // host CLI. Resolve against the plugin process's PATH before spawning.
        let cli = std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join(format!("tasty{}", std::env::consts::EXE_SUFFIX)))
                .find(|path| path.is_file())
        });
        let cli = cli
            .as_deref()
            .and_then(|path| prompt_file::shell_text(path).ok())
            .unwrap_or("tasty");
        let program = match self.agent {
            Agent::Omp => format!(
                "omp -e {script} {} {}",
                if resume { "--resume" } else { "--session-id" },
                session.ok_or_else(|| Error::invalid_params("session"))?
            ),
            Agent::OpenCode => format!("node {script} {}", session.unwrap_or("new")),
        };
        Ok(format!("TASTY_BRIDGE_CLI={} {program}", quote(cli)))
    }

    pub(super) fn start(&self, h: &impl HostCall, p: &Value, parent: Option<u32>) -> Result<Value> {
        let name = self.agent.name();
        let workspace = string(p, "workspace")?;
        let prompt =
            string(p, if parent.is_some() { "prompt" } else { "task" })?.filter(|s| !s.is_empty());
        let resume = string(p, "session")?;
        if resume.is_some_and(|id| !self.agent.valid(id)) {
            return Err(Error::invalid_params("session"));
        }
        let session = resume
            .map(str::to_owned)
            .or_else(|| (self.agent == Agent::Omp).then(|| Uuid::new_v4().to_string()));
        let command = self.command(session.as_deref(), resume.is_some())?;
        let generation = Uuid::new_v4().to_string();
        let mut response = if let Some(parent) = parent {
            if workspace.is_none() {
                return Err(Error::invalid_params("workspace"));
            }
            for key in ["cwd", "role", "nickname"] {
                string(p, key)?;
            }
            if !p["pane"].is_null() {
                number(p, "pane")?;
            }
            let mut args = params::forward(p, &["workspace", "pane", "cwd", "role", "nickname"]);
            args.insert("parent".into(), json!(parent));
            h.call("terminal.spawn", Value::Object(args))?
        } else {
            let workspace = workspace.unwrap_or(name);
            let mut args = json!({"type":"terminal","name":workspace});
            if let Some(dir) = string(p, "directory")? {
                args["cwd"] = json!(dir);
            }
            let ws = h.call("workspace.create", args)?;
            json!({"workspace_id":ws["id"],"workspace_name":workspace,"surface_id":ws["surface_id"]})
        };
        let id = number(
            &response,
            if parent.is_some() {
                "child_surface_id"
            } else {
                "surface_id"
            },
        )?;
        let mut env = format!("TASTY_SURFACE_ID={id} TASTY_BRIDGE_GEN={generation}");
        self.set(h, id, "gen", &generation)?;
        let token = if parent.is_some() {
            let agent = format!("{name}_s{id}");
            let permissions = [
                "surface.read",
                "surface.write",
                "terminal.write",
                "terminal.read",
                "notification",
                "telemetry",
                "agent",
                "ipc.invoke:omp",
                "ipc.invoke:opencode",
                "ipc.invoke:pi",
                "ipc.invoke:claude",
                "ipc.invoke:codex",
            ];
            let issued = h.call(
                "session.issue",
                json!({"agent_id":agent,"permissions":permissions}),
            )?;
            let token = issued["token"]
                .as_str()
                .ok_or_else(|| Error::new("session.issue: missing token"))?;
            env.push_str(&format!(" TASTY_AGENT_ID={agent}"));
            Some(token.to_owned())
        } else {
            None
        };
        let file = if prompt.is_some() || token.is_some() {
            let path =
                prompt_file::path_for_run(self.script.parent().unwrap(), PREFIX, id, &generation);
            let context = json!({"prompt":prompt,"token":token});
            let file = PromptFile::create(&path, &context.to_string())
                .map_err(|e| Error::new(e.to_string()))?;
            let basename = path.file_name().unwrap().to_string_lossy();
            env.push_str(&format!(" TASTY_BRIDGE_CONTEXT={basename}"));
            Some(file)
        } else {
            None
        };
        let arm = parent.map(|caller| {
            self.agent.arm(
                h,
                caller,
                id,
                "spawn",
                Threshold::once(self.agent.seq(h, id) + 1),
            )
        });
        let line = format!("( exec env {env} {command} )\r");
        let sent = h.call("surface.send", json!({"surface_id":id,"text":line}));
        if sent.as_ref().is_err_and(line_not_sent) {
            if let Some(a) = arm {
                completion::reclaim(h, id, a);
            }
        } else if let Some(file) = file {
            file.hand_over();
        }
        sent?;
        response["session_id"] = json!(session);
        Ok(response)
    }
}
