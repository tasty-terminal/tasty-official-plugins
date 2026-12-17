use super::*;
use tasty_plugin_agent_common::completion_gate::{
    self as gate, Decision, Group, HookEvents, Tail, Threshold,
};
use tasty_utils::notify::{NoticeType, append_notice};

impl Agent {
    pub(super) fn idle(self) -> &'static str {
        match self {
            Self::Omp => "omp-idle",
            Self::OpenCode => "opencode-idle",
        }
    }
    fn sequence(self) -> &'static str {
        match self {
            Self::Omp => "omp-activity-seq",
            Self::OpenCode => "opencode-activity-seq",
        }
    }
    pub(super) fn seq(self, h: &impl HostCall, id: u32) -> u64 {
        gate::activity_seq(h, id, self.sequence()).min(i64::MAX as u64 - 1)
    }
    fn group<'a>(self, target: u32, prefix: &'a str, kind: &'a str) -> Group<'a> {
        Group {
            target,
            prefix,
            kind,
            events: HookEvents {
                idle: self.idle(),
                input: "needs-input",
                exit: "process-exit",
            },
            seq_key: self.sequence(),
            agent: self.name(),
        }
    }
    fn prefix(self, caller: u32, target: u32) -> String {
        format!(
            "tasty {} notify-done --caller-surface {caller} --target-surface {target} --command ",
            self.name()
        )
    }
    pub(super) fn arm(
        self,
        h: &impl HostCall,
        caller: u32,
        target: u32,
        kind: &str,
        threshold: Threshold,
    ) -> (String, u64) {
        let prefix = self.prefix(caller, target);
        let arm = gate::arm(h, &self.group(target, &prefix, kind), threshold, true);
        (prefix, arm)
    }
}

pub(super) fn reclaim(h: &impl HostCall, id: u32, (prefix, arm): (String, u64)) {
    if let Ok(Value::Array(hooks)) = h.call("hook.list", json!({"surface_id":id})) {
        for hook in gate::arm_members(&hooks, &prefix, arm) {
            let _ = h.call("hook.unset", json!({"hook_id":hook}));
        }
    }
}

impl Runtime {
    pub(super) fn tell(&self, h: &impl HostCall, id: u32, p: &Value) -> Result<Value> {
        let message = string(p, "message")?.ok_or_else(|| Error::invalid_params("message"))?;
        let caller = p
            .get("caller_surface")
            .filter(|v| !v.is_null())
            .map(|_| number(p, "caller_surface"))
            .transpose()?;
        if self.meta(h, id, "session-id")?.is_none() {
            return Err(Error::invalid_params("surface"));
        }
        let state = gate::target_state(h, id);
        if matches!(state.as_deref(), Some("exited" | "stale")) {
            return Err(Error::invalid_params("surface"));
        }
        let threshold = gate::threshold(state.as_deref(), self.agent.seq(h, id), false);
        let out = h.call("terminal.tell", json!({"surface":id,"text":message}))?;
        // A self-addressed tell must not wake the sender again on its own idle event.
        if let Some(parent) = caller.filter(|parent| *parent != id) {
            self.agent.arm(h, parent, id, "tell", threshold);
        }
        Ok(out)
    }

    pub(super) fn notify(&self, h: &impl HostCall, p: &Value) -> Result<Value> {
        let caller = number(p, "caller_surface")?;
        let id = number(p, "target_surface")?;
        let Some(kind @ ("spawn" | "tell")) = string(p, "command")? else {
            return Err(Error::invalid_params("command"));
        };
        let tail = Tail::of_params(p)
            .filter(|t| t.done_from <= i64::MAX as u64 && t.arm <= i64::MAX as u64)
            .ok_or_else(|| Error::invalid_params("event, done_from, arm"))?;
        let _serial = gate::serialize();
        let prefix = self.agent.prefix(caller, id);
        let group = self.agent.group(id, &prefix, kind);
        let verdict = gate::evaluate(h, &group, tail, false, || {}).verdict;
        let notice = match verdict.decision {
            Decision::Done => Some(("agent.notify.turn_ended", NoticeType::Info)),
            Decision::NeedsInput => Some(("agent.notify.needs_input", NoticeType::Warning)),
            Decision::Exited => Some(("agent.notify.exited", NoticeType::Error)),
            Decision::Skip => None,
        };
        let written = notice.is_some_and(|(key, level)| {
            let line = self
                .tr
                .t(key)
                .replace("{target}", &id.to_string())
                .replace("{kind}", kind);
            append_notice(caller, level, &line).is_ok()
        });
        gate::finish(h, &group, tail, verdict);
        Ok(json!({"written":written}))
    }
}
