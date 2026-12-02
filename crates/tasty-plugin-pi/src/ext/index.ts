// pi extension: reports pi state to the Tasty surface it runs in through `tasty pi hook`.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { Instance } from "./report.ts";
import { HOOK_EVENTS, STDIN_KEYS, send, shutdown, slotOf } from "./report.ts";

export default function tastyReport(pi: ExtensionAPI): void {
  const slot = slotOf();
  if (!slot.on) return;
  const self: Instance = { closed: false, epoch: slot.releases };

  pi.on("session_start", (event, ctx) => {
    send(slot, self, HOOK_EVENTS.session_start, () => ({
      [STDIN_KEYS.session]: ctx.sessionManager.getSessionId(),
      [STDIN_KEYS.reason]: event.reason,
    }));
  });
  pi.on("agent_start", () => {
    send(slot, self, HOOK_EVENTS.agent_start, () => ({}));
  });
  pi.on("ui_prompt_start", () => {
    send(slot, self, HOOK_EVENTS.ui_prompt_start, () => ({}));
  });
  pi.on("ui_prompt_end", (_event, ctx) => {
    send(slot, self, HOOK_EVENTS.ui_prompt_end, () => ({ [STDIN_KEYS.running]: !ctx.isIdle() }));
  });
  pi.on("agent_settled", (event) => {
    send(slot, self, HOOK_EVENTS.agent_settled, () => ({ [STDIN_KEYS.aborted]: event.aborted }));
  });
  pi.on("session_shutdown", (event) => shutdown(slot, self, event.reason));
}
