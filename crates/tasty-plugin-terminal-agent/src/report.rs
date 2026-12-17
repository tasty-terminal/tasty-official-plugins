use super::*;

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
        let state = match event {
            "session-start" | "restore" | "pending" => {
                let session = string(p, "session")?
                    .filter(|s| self.agent.valid(s))
                    .ok_or_else(|| Error::invalid_params("session"))?;
                if event == "restore" {
                    if ord != 1 {
                        return Err(Error::invalid_params("ord"));
                    }
                    self.set(h, id, "gen", generation)?;
                }
                let command = format!(
                    "env TASTY_BRIDGE_GEN=restore {}",
                    self.command(Some(session), true)?
                );
                self.set(h, id, "session-id", session)?;
                h.call(
                    "surface.meta.set",
                    json!({"surface_id":id,"key":"restore.command","value":command}),
                )?;
                if event == "pending" { "active" } else { "idle" }
            }
            "turn-start" => {
                let next = self.agent.seq(h, id) + 1;
                self.set(h, id, "activity-seq", &next.to_string())?;
                "active"
            }
            "input-wait" => "needs_input",
            "input-done" => "active",
            "settled" => "idle",
            "session-end" => {
                for key in [
                    self.key("session-id"),
                    self.key("gen"),
                    "restore.command".into(),
                ] {
                    h.call("surface.meta.unset", json!({"surface_id":id,"key":key}))?;
                }
                "idle"
            }
            _ => return Err(Error::invalid_params("event")),
        };
        self.set(h, id, "order", &format!("{generation}:{ord}"))?;
        h.call("terminal.set_state", json!({"surface":id,"state":state}))?;
        let signal = match event {
            "settled" => Some((self.agent.idle(), "completion")),
            "input-wait" => Some(("needs-input", "needs_input")),
            _ => None,
        };
        if let Some((event, kind)) = signal {
            h.call("surface.fire_hook", json!({"surface_id":id,"event":event}))?;
            h.call("surface.completion", json!({"surface_id":id,"kind":kind}))?;
        }
        Ok(json!({"event":event,"state":state}))
    }
}
