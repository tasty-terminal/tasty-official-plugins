// Loaded only by Tasty's omp -e. Keep the launch context out of nested agents.
import { watchNotifications } from "./notify.mjs";
import { connect } from "./bridge.mjs";
import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";

export default function tasty(omp: ExtensionAPI) {
  const { report, prompt, start } = connect("omp");
  let first = true;
  let stop = () => {};
  omp.on("session_start", async (_, ctx) => {
    if (first) {
      stop = await watchNotifications((content: string, seq: number) => {
        omp.sendMessage(
          { customType: "tasty-notify", content, display: true, details: { seq } },
          { deliverAs: "followUp", triggerTurn: true },
        );
      });
    }
    report(first ? start : "session-start", ctx.sessionManager.getSessionId());
    if (!first) return;
    first = false;
    // Let the extension startup callbacks return before beginning the turn.
    if (prompt) setTimeout(() => {
      void omp.sendUserMessage(prompt).catch(err => ctx.ui.notify(String(err), "error"));
    }, 0);
  });
  omp.on("session_switch", (_, ctx) => report("session-start", ctx.sessionManager.getSessionId()));
  omp.on("agent_start", () => report("turn-start"));
  omp.on("tool_execution_start", event => {
    if (event.toolName === "ask") report("input-wait");
  });
  omp.on("tool_execution_end", event => {
    if (event.toolName === "ask") report("input-done");
  });
  omp.on("agent_end", () => report("settled"));
  omp.on("session_shutdown", () => {
    stop();
    report("session-end");
  });
}
