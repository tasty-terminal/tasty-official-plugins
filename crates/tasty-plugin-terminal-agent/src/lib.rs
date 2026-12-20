//! Shared host protocol for interactive OMP and OpenCode terminals.
mod completion;
mod launch;
mod report;

use serde_json::{Value, json};
use std::path::PathBuf;
use tasty_plugin_agent_common::{host_call::HostCall, params};
use tasty_plugin_sdk::{
    IpcMethodCtx, IpcMethodError as Error, Plugin, PluginEnv, SurfaceCreateCtx, SurfaceResult,
    i18n::Translator,
};

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    Omp,
    OpenCode,
}

impl Agent {
    fn name(self) -> &'static str {
        match self {
            Self::Omp => "omp",
            Self::OpenCode => "opencode",
        }
    }
    fn valid(self, id: &str) -> bool {
        match self {
            Self::Omp => uuid::Uuid::parse_str(id).is_ok_and(|v| v.to_string() == id),
            Self::OpenCode => id.strip_prefix("ses_").is_some_and(|s| {
                (1..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
            }),
        }
    }
    pub fn run(self, id: &'static str, version: &'static str, source: &str) -> anyhow::Result<()> {
        let env = PluginEnv::load()?;
        let dir = env
            .data_dir
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("missing plugin data directory"))?;
        std::fs::create_dir_all(dir)?;
        let dir = dir.canonicalize()?;
        let script = dir.join(match self {
            Self::Omp => "omp.ts",
            Self::OpenCode => "opencode.mjs",
        });
        // The bridge travels inside the signed binary. Replace it atomically on upgrade.
        for (path, contents) in [
            (dir.join("bridge.mjs"), include_str!("bridge.mjs")),
            (dir.join("notify.mjs"), include_str!("notify.mjs")),
            (script.clone(), source),
        ]
        .into_iter()
        .chain((self == Self::OpenCode).then(|| {
            (
                dir.join("opencode-options.mjs"),
                include_str!("opencode-options.mjs"),
            )
        })) {
            if std::fs::read(&path).ok().as_deref() == Some(contents.as_bytes()) {
                continue;
            }
            let tmp = dir.join(uuid::Uuid::new_v4().to_string());
            let pending =
                tasty_plugin_agent_common::prompt_file::PromptFile::create(&tmp, contents)?;
            std::fs::rename(&tmp, &path)?;
            pending.hand_over();
        }
        tasty_plugin_agent_common::prompt_file::sweep_stale(&dir, launch::PREFIX);
        tasty_plugin_sdk::run(Runtime {
            agent: self,
            id,
            version,
            script,
            tr: Translator::from_plugin_env(&env),
        })
    }
}

struct Runtime {
    agent: Agent,
    id: &'static str,
    version: &'static str,
    script: PathBuf,
    tr: Translator,
}

impl Plugin for Runtime {
    fn id(&self) -> &str {
        self.id
    }
    fn version(&self) -> &str {
        self.version
    }
    fn create_surface(&mut self, _: SurfaceCreateCtx) -> SurfaceResult {
        SurfaceResult::default()
    }
    fn handle_ipc_method(&mut self, mut ctx: IpcMethodCtx) -> Result<Value> {
        if ctx.method == format!("{}.spawn", self.agent.name()) {
            let extra: &[&str] = match self.agent {
                Agent::Omp => &["extended_context"],
                Agent::OpenCode => &["max_output_tokens"],
            };
            tasty_plugin_agent_common::spawn::unpack_options(&mut ctx.params, extra)?;
        }
        self.dispatch(&ctx.host, &ctx.method, &ctx.params)
    }
}

fn string<'a>(p: &'a Value, k: &str) -> Result<Option<&'a str>> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.contains('\0') => Ok(Some(s)),
        _ => Err(Error::invalid_params(k)),
    }
}

fn number(p: &Value, k: &str) -> Result<u32> {
    params::u32_field(p, k).map_err(|_| Error::invalid_params(k))
}

impl Runtime {
    fn dispatch(&self, h: &impl HostCall, method: &str, p: &Value) -> Result<Value> {
        let name = self.agent.name();
        let op = method
            .strip_prefix(name)
            .and_then(|s| s.strip_prefix('.'))
            .ok_or_else(|| Error::not_found(method))?;
        let target = params::target_surface(p).map_err(|_| Error::invalid_params("surface"))?;
        if matches!(op, "children" | "kill") {
            let mut args = json!({});
            if let Some(id) = target {
                args["surface"] = json!(id);
            }
            if op == "kill" {
                args["child"] = json!(number(p, "child")?);
            }
            return Ok(h.call(&format!("terminal.{op}"), args)?);
        }
        if op == "launch" {
            return self.start(h, p, None, None);
        }
        if op == "notify_done" {
            return self.notify(h, p);
        }
        if op == "spawn" {
            let external = string(p, "parent_external")?;
            if let Some(key) = external {
                if !["task:", "run:"].iter().any(|prefix| {
                    key.strip_prefix(prefix)
                        .is_some_and(|suffix| !suffix.is_empty())
                }) {
                    return Err(Error::invalid_params("parent_external"));
                }
                if target.is_some() {
                    return Err(Error::invalid_params("surface, parent_external"));
                }
            } else if target.is_none() {
                return Err(Error::invalid_params("surface"));
            }
            return self.start(h, p, target, external);
        }
        let id = target.ok_or_else(|| Error::invalid_params("surface"))?;
        match op {
            "parent_of" => Ok(h.call("terminal.parent", json!({"surface":id}))?),
            "state" => {
                let mut out = h.call("terminal.state", json!({"surface":id}))?;
                if let Some(session) = self.meta(h, id, "session-id")? {
                    out["session_id"] = json!(session);
                }
                Ok(out)
            }
            "hook" => self.report(h, id, p),
            "tell" => self.tell(h, id, p),
            _ => Err(Error::not_found(method)),
        }
    }
}

#[cfg(test)]
mod tests;
