// Loaded beside either adapter in the plugin data directory. Only a generated
// basename crosses the terminal, never a prompt or an issued child token.
import { spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { readFileSync, unlinkSync } from "node:fs";

export function connect(agent) {
  const { TASTY_SURFACE_ID: surface, TASTY_BRIDGE_CLI: cli, TASTY_BRIDGE_GEN: launch,
    TASTY_BRIDGE_CONTEXT: file, TASTY_BRIDGE_OPTIONS: options } = process.env;
  delete process.env.TASTY_BRIDGE_CLI;
  delete process.env.TASTY_BRIDGE_GEN;
  delete process.env.TASTY_BRIDGE_CONTEXT;
  delete process.env.TASTY_BRIDGE_OPTIONS;
  if (!surface || !launch || !cli) throw new Error("Missing Tasty launch context");
  const restore = launch === "restore";
  const generation = restore ? randomUUID() : launch;
  let prompt;
  if (!restore && file) {
    if (!/^tasty-agent-prompt-\d+-\d+-[a-f0-9-]+\.txt$/.test(file) ||
        !file.endsWith(`-${surface}-${generation}.txt`)) {
      throw new Error("Invalid Tasty launch file");
    }
    const path = new URL(file, import.meta.url);
    const context = JSON.parse(readFileSync(path, "utf8"));
    unlinkSync(path);
    if (context.token) process.env.TASTY_SESSION_TOKEN = context.token;
    prompt = context.prompt;
  }

  let order = 0;
  function report(event, session, fields = {}) {
    const args = [agent, "hook", event, "--surface", surface, "--gen", generation,
      "--ord", String(++order)];
    const result = spawnSync(cli, args, {
      input: JSON.stringify({ session, spawn_options: ["session-start", "pending", "restore"].includes(event) ? options : undefined, ...fields }),
      stdio: ["pipe", "ignore", "ignore"],
      timeout: 5000,
    });
    if (result.status !== 0) {
      throw new Error(`tasty ${agent} hook ${event} failed`);
    }
  }
  return { prompt, report, options: options ? JSON.parse(options) : {},
    start: restore ? "restore" : prompt ? "pending" : "session-start" };
}
