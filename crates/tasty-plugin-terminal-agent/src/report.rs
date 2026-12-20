use super::*;
use tasty_plugin_agent_common::task_turn::{self, TurnReport};

impl Runtime {
    fn key(&self, k: &str) -> String {
        format!("{}-{k}", self.agent.name())
    }
    pub(super) fn meta(&self, h: &impl HostCall, id: u32, k: &str) -> Result<Option<String>> {
        let v = h.call(
            "surface.meta.get",
            json!({"surface_id":id,"key":self.key(k)}),
        )?;
        Ok(v["value"].as_str().map(str::to_owned))
    }
    pub(super) fn set(&self, h: &impl HostCall, id: u32, k: &str, v: &str) -> Result<()> {
        h.call(
            "surface.meta.set",
            json!({"surface_id":id,"key":self.key(k),"value":v}),
        )?;
        Ok(())
    }

    pub(super) fn report(&self, h: &impl HostCall, id: u32, p: &Value) -> Result<Value> {
        let generation = string(p, "gen")?
            .filter(|s| uuid::Uuid::parse_str(s).is_ok())
            .ok_or_else(|| Error::invalid_params("gen"))?;
        let ord = number(p, "ord")?;
        let event = string(p, "event")?.ok_or_else(|| Error::invalid_params("event"))?;
        let current = self.meta(h, id, "gen")?;
        if event != "restore" && current.as_deref() != Some(generation) {
            return Ok(json!({"ignored":"generation"}));
        }
        let order = self.meta(h, id, "order")?;
        let last = order
            .as_deref()
            .and_then(|s| s.split_once(':'))
            .filter(|(g, _)| *g == generation)
            .and_then(|(_, n)| n.parse::<u32>().ok())
            .unwrap_or(0);
        if ord <= last {
            return Ok(json!({"ignored":"order"}));
        }
        let prompt = p["prompt"].as_str();
        let answer = p["final_answer"].as_str();
        let failure = p["turn_error"].as_str();
        let task_fields = ["prompt", "final_answer", "turn_error"];
        for key in task_fields {
            if !p[key].is_null() && !p[key].is_string() {
                return Err(Error::invalid_params(key));
            }
        }
        if prompt.is_some()
            || answer.is_some()
            || failure.is_some()
            || matches!(event, "turn-prompt" | "turn-rejected" | "turn-failed")
        {
            let session = string(p, "session")?.ok_or_else(|| Error::invalid_params("session"))?;
            if self.meta(h, id, "session-id")?.as_deref() != Some(session) {
                return Ok(json!({"ignored":"session"}));
            }
        }
        // A rejected launch prompt must not end a different turn already in flight.
        if event == "turn-rejected" && self.meta(h, id, "task-turn")?.as_deref() == Some(generation)
        {
            return Ok(json!({"ignored":"active turn"}));
        }
        let state = match event {
            "turn-prompt" if prompt.is_some() && answer.is_none() && failure.is_none() => None,
            "turn-rejected" if prompt.is_some() && failure.is_some() && answer.is_none() => {
                Some("idle")
            }
            "turn-failed" if failure.is_some() && prompt.is_none() && answer.is_none() => None,
            "session-start" | "restore" | "pending" => {
                let session = string(p, "session")?
                    .filter(|s| self.agent.valid(s))
                    .ok_or_else(|| Error::invalid_params("session"))?;
                let options = match string(p, "spawn_options")? {
                    Some(raw) => {
                        let value: Value = serde_json::from_str(raw)
                            .map_err(|_| Error::invalid_params("spawn_options"))?;
                        if !value.is_object() {
                            return Err(Error::invalid_params("spawn_options"));
                        }
                        self.agent.spawn_options(&value)?
                    }
                    None => serde_json::Map::new(),
                };
                if event == "restore" {
                    if ord != 1 {
                        return Err(Error::invalid_params("ord"));
                    }
                    self.set(h, id, "gen", generation)?;
                }
                let command = format!(
                    "env TASTY_BRIDGE_GEN=restore {}",
                    self.command(Some(session), true, &options)?
                );
                self.set(h, id, "session-id", session)?;
                h.call(
                    "surface.meta.set",
                    json!({"surface_id":id,"key":"restore.command","value":command}),
                )?;
                self.set(h, id, "task-turn", "")?;
                Some(if event == "pending" { "active" } else { "idle" })
            }
            "turn-start" => {
                let next = self.agent.seq(h, id) + 1;
                self.set(h, id, "activity-seq", &next.to_string())?;
                Some("active")
            }
            "input-wait" => Some("needs_input"),
            "input-done" => Some("active"),
            "settled" => Some("idle"),
            "session-end" => {
                for key in [
                    self.key("session-id"),
                    self.key("gen"),
                    self.key("task-turn"),
                    "restore.command".into(),
                ] {
                    h.call("surface.meta.unset", json!({"surface_id":id,"key":key}))?;
                }
                Some("idle")
            }
            _ => return Err(Error::invalid_params("event")),
        };
        self.set(h, id, "order", &format!("{generation}:{ord}"))?;
        if let Some(state) = state {
            h.call("terminal.set_state", json!({"surface":id,"state":state}))?;
        }
        let signal = match event {
            "settled" => Some((self.agent.idle(), "completion")),
            "input-wait" => Some(("needs-input", "needs_input")),
            _ => None,
        };
        if let Some((event, kind)) = signal {
            h.call("surface.fire_hook", json!({"surface_id":id,"event":event}))?;
            h.call("surface.completion", json!({"surface_id":id,"kind":kind}))?;
        }
        let name = self.agent.name();
        match event {
            "turn-start" | "turn-prompt" => {
                if let Some(prompt) = prompt {
                    let turn = if task_turn::attempt_marker(prompt).is_some() {
                        generation
                    } else {
                        ""
                    };
                    self.set(h, id, "task-turn", turn)?;
                    task_turn::send(
                        h,
                        name,
                        id,
                        &TurnReport::Started {
                            prompt: Some(prompt),
                        },
                    );
                }
            }
            "turn-rejected" => {
                if let (Some(prompt), Some(error)) = (prompt, failure)
                    && task_turn::attempt_marker(prompt).is_some()
                {
                    // The host requires a matching prompt before accepting an error.
                    task_turn::send(
                        h,
                        name,
                        id,
                        &TurnReport::Started {
                            prompt: Some(prompt),
                        },
                    );
                    task_turn::send(h, name, id, &TurnReport::Failed { error });
                }
            }
            "settled" | "turn-failed"
                if (answer.is_some() || failure.is_some())
                    && self.meta(h, id, "task-turn")?.as_deref() == Some(generation) =>
            {
                self.set(h, id, "task-turn", "")?;
                let report = match failure {
                    Some(error) => TurnReport::Failed { error },
                    None => TurnReport::Ended {
                        final_answer: answer.filter(|s| !s.trim().is_empty()),
                    },
                };
                task_turn::send(h, name, id, &report);
            }
            _ => {}
        }
        Ok(json!({"event":event,"state":state}))
    }
}
