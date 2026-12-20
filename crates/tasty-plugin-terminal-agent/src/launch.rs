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

impl Agent {
    pub(super) fn spawn_options(self, p: &Value) -> Result<serde_json::Map<String, Value>> {
        for (key, supported) in [
            ("context_window", self == Self::OpenCode),
            ("max_output_tokens", self == Self::OpenCode),
            ("auto_compact_tokens", self == Self::Omp),
            ("extended_context", self == Self::Omp),
        ] {
            if !supported && !p[key].is_null() {
                return Err(Error::invalid_params(&format!(
                    "{key} is unsupported by {} spawn",
                    self.name()
                )));
            }
        }

        let mut options = serde_json::Map::new();
        for key in ["model", "effort"] {
            if let Some(value) = string(p, key)? {
                if value.is_empty()
                    || value.trim() != value
                    || value.starts_with('-')
                    || value.chars().any(char::is_control)
                {
                    return Err(Error::invalid_params(key));
                }
                options.insert(key.into(), json!(value));
            }
        }
        if self == Self::OpenCode {
            if let Some(model) = options.get("model").and_then(Value::as_str)
                && (model.chars().any(char::is_whitespace)
                    || !model
                        .split_once('/')
                        .is_some_and(|(provider, id)| !provider.is_empty() && !id.is_empty()))
            {
                return Err(Error::invalid_params("model must be provider/model"));
            }
            if p.get("context_window").is_some() || p.get("max_output_tokens").is_some() {
                if !options.contains_key("model") {
                    return Err(Error::invalid_params(
                        "context_window and max_output_tokens require model",
                    ));
                }
                let tokens = |key: &str| {
                    p[key]
                        .as_u64()
                        .filter(|n| (1..=9_007_199_254_740_991).contains(n))
                        .ok_or_else(|| {
                            Error::invalid_params(&format!("{key} must be a positive safe integer"))
                        })
                };
                let context = tokens("context_window")?;
                let output = tokens("max_output_tokens")?;
                if output >= context {
                    return Err(Error::invalid_params(
                        "max_output_tokens must be less than context_window",
                    ));
                }
                options.insert("context_window".into(), json!(context));
                options.insert("max_output_tokens".into(), json!(output));
            }
            return Ok(options);
        }
        if let Some(effort) = options.get("effort").and_then(Value::as_str)
            && !matches!(
                effort,
                "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "auto"
            )
        {
            return Err(Error::invalid_params("effort: unknown OMP thinking level"));
        }
        if !p["auto_compact_tokens"].is_null() {
            let tokens = p["auto_compact_tokens"]
                .as_u64()
                .filter(|n| (1..=9_007_199_254_740_991).contains(n))
                .ok_or_else(|| {
                    Error::invalid_params("auto_compact_tokens must be a positive safe integer")
                })?;
            options.insert("auto_compact_tokens".into(), json!(tokens));
        }
        // Tasty's manifest booleans emit false even when the flag is absent.
        // A CLI string flag preserves the difference between omitted and false.
        let extended_context = match (
            p.get("extended_context").filter(|v| !v.is_null()),
            string(p, "extended_context_cli")?,
        ) {
            (None, None) => None,
            (None, Some("true")) => Some(true),
            (None, Some("false")) => Some(false),
            (Some(value), None) => Some(
                value
                    .as_bool()
                    .ok_or_else(|| Error::invalid_params("extended_context must be a boolean"))?,
            ),
            _ => {
                return Err(Error::invalid_params(
                    "extended_context: use one boolean value",
                ));
            }
        };
        if let Some(extended) = extended_context {
            options.insert("extended_context".into(), json!(extended));
        }
        Ok(options)
    }
}

impl Runtime {
    // Restore has no dependency on the former surface, token or initial prompt.
    pub(super) fn command(
        &self,
        session: Option<&str>,
        resume: bool,
        options: &serde_json::Map<String, Value>,
    ) -> Result<String> {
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
        let mut env = format!("TASTY_BRIDGE_CLI={}", quote(cli));
        let mut program = match self.agent {
            Agent::Omp => format!(
                "omp -e {script} {} {}",
                if resume { "--resume" } else { "--session-id" },
                session.ok_or_else(|| Error::invalid_params("session"))?
            ),
            Agent::OpenCode => format!("node {script} {}", session.unwrap_or("new")),
        };
        if !options.is_empty() {
            env.push_str(&format!(
                " TASTY_BRIDGE_OPTIONS={}",
                quote(&json!(options).to_string())
            ));
        }
        if self.agent == Agent::Omp {
            for (key, flag) in [("model", "--model"), ("effort", "--thinking")] {
                if let Some(value) = options.get(key).and_then(Value::as_str) {
                    program.push(' ');
                    program.push_str(&quote(&format!("{flag}={value}")));
                }
            }
            let mut overlay = serde_json::Map::new();
            if let Some(value) = options.get("extended_context") {
                overlay.insert("extendedContext".into(), value.clone());
            }
            if let Some(value) = options.get("auto_compact_tokens") {
                overlay.insert("compaction".into(), json!({"thresholdTokens":value}));
            }
            if !overlay.is_empty() {
                // Keep the overlay available for this run and recreate it on restore.
                let wrapper = concat!(
                    "overlay=$(mktemp \"${TMPDIR:-/tmp}/tasty-omp-config.XXXXXXXX\") || exit; ",
                    "trap 'rm -- \"$overlay\"' EXIT; ",
                    "trap 'exit 129' HUP; trap 'exit 143' TERM; ",
                    "printf '%s\\n' \"$1\" > \"$overlay\" || exit; shift; ",
                    "\"$@\" --config=\"$overlay\""
                );
                program = format!(
                    "sh -c {} tasty-omp {} {program}",
                    quote(wrapper),
                    quote(&json!(overlay).to_string()),
                );
            }
        }
        Ok(format!("{env} {program}"))
    }

    pub(super) fn start(
        &self,
        h: &impl HostCall,
        p: &Value,
        parent: Option<u32>,
        external: Option<&str>,
    ) -> Result<Value> {
        let name = self.agent.name();
        let workspace = string(p, "workspace")?;
        let child = parent.is_some() || external.is_some();
        let prompt = string(p, if child { "prompt" } else { "task" })?.filter(|s| !s.is_empty());
        let resume = string(p, "session")?;
        if resume.is_some_and(|id| !self.agent.valid(id)) {
            return Err(Error::invalid_params("session"));
        }
        let session = resume
            .map(str::to_owned)
            .or_else(|| (self.agent == Agent::Omp).then(|| Uuid::new_v4().to_string()));
        let options = if child {
            self.agent.spawn_options(p)?
        } else {
            serde_json::Map::new()
        };
        let command = self.command(session.as_deref(), resume.is_some(), &options)?;
        let generation = Uuid::new_v4().to_string();
        let mut response = if child {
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
            if let Some(parent) = parent {
                args.insert("parent".into(), json!(parent));
            }
            if let Some(key) = external {
                args.insert("parent_external".into(), json!(key));
            }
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
            if child {
                "child_surface_id"
            } else {
                "surface_id"
            },
        )?;
        let mut env = format!("TASTY_SURFACE_ID={id} TASTY_BRIDGE_GEN={generation}");
        self.set(h, id, "gen", &generation)?;
        let token = if child {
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
        if let Some(key) = external {
            response["parent_external"] = json!(key);
        }
        response["session_id"] = json!(session);
        Ok(response)
    }
}
