// Exercise the shipped extension with Pi 1.7.0 RPC and a loopback provider.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { once } from "node:events";
import { join } from "node:path";
import { createInterface } from "node:readline";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { testDir } from "../ext/support.ts";

const ENTRY = fileURLToPath(new URL("../../src/ext/index.ts", import.meta.url));

test("Pi uses the session window for requests and compaction", { timeout: 30_000 }, async (t) => {
  const sdk = process.env.TASTY_PI_SDK_DIR;
  assert.ok(sdk, "set TASTY_PI_SDK_DIR to the Pi 1.7.0 package");
  assert.equal(JSON.parse(readFileSync(join(sdk, "package.json"), "utf8")).version, "1.7.0");
  const { dir, remove } = await testDir("tasty-pi-context-");
  t.after(remove);
  const agent = join(dir, "agent");
  mkdirSync(agent);

  const budgets: number[] = [];
  const server = createServer(async (req, res) => {
    let input = "";
    for await (const part of req) input += part;
    const body = JSON.parse(input);
    budgets.push(body.max_tokens ?? body.max_completion_tokens);
    res.writeHead(200, { "content-type": "text/event-stream" });
    const response = { id: "chatcmpl-local", object: "chat.completion.chunk", created: 1, model: "check" };
    for (const event of [
      { choices: [{ index: 0, delta: { role: "assistant", content: "OK" }, finish_reason: null }] },
      {
        choices: [{ index: 0, delta: {}, finish_reason: "stop" }],
        usage: { prompt_tokens: 10000, completion_tokens: 1, total_tokens: 10001 },
      },
    ]) {
      res.write(`data: ${JSON.stringify({ ...response, ...event })}\n\n`);
    }
    res.end("data: [DONE]\n\n");
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => server.close());
  const address = server.address();
  assert.ok(address && typeof address !== "string");
  const settings = JSON.stringify({
    defaultThinkingLevel: "low",
    compaction: { reserveTokens: 16384, keepRecentTokens: 500 },
    cacheWarming: "off",
  });
  const models = JSON.stringify({
    providers: {
      local: {
        baseUrl: `http://127.0.0.1:${address.port}/v1`,
        api: "openai-completions",
        apiKey: "loopback-only",
        models: [{
          id: "check", name: "Check", reasoning: true, input: ["text"],
          cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
          contextWindow: 64000, maxTokens: 48000,
        }],
      },
    },
  });
  writeFileSync(join(agent, "settings.json"), settings);
  writeFileSync(join(agent, "models.json"), models);
  const probe = join(dir, "compaction.mjs");
  writeFileSync(probe, `export default function (pi) {
    pi.on("session_before_compact", (event) => {
      console.error("test compaction " + event.reason);
      return { cancel: true };
    });
  }`);

  async function rpc(flags: string[], turns = 0, checkReplacement = false) {
    const previousRequests = budgets.length;
    const child = spawn(process.execPath, [
      join(sdk!, "dist", "bundle", "cli.js"),
      "--mode", "rpc", "--offline", "--agent-dir", agent, "--no-extensions", "--no-mcp",
      ...flags,
    ], { cwd: dir, env: { PATH: process.env.PATH, LANG: process.env.LANG }, signal: t.signal });
    const closed = once(child, "close");
    let stderr = "";
    child.stderr.setEncoding("utf8").on("data", (chunk) => { stderr += chunk; });
    const lines = createInterface({ input: child.stdout });
    const messages = lines[Symbol.asyncIterator]();
    async function next(key: string, value: string) {
      for (;;) {
        const row = await messages.next();
        assert.ok(!row.done, stderr);
        const event = JSON.parse(row.value);
        if (event[key] === value) return event;
      }
    }
    function send(message: object) {
      child.stdin.write(JSON.stringify(message) + "\n");
    }
    async function state() {
      send({ id: "state", type: "get_state" });
      const event = await next("id", "state");
      assert.equal(event.success, true);
      return event.data;
    }
    try {
      let current;
      let replacement;
      let reopened;
      if (turns > 0) {
        current = await state();
        for (let i = 0; i < turns; i++) {
          send({ type: "prompt", message: "word ".repeat(2000) + i });
          await next("type", "agent_settled");
        }
        if (checkReplacement) {
          send({ id: "new", type: "new_session" });
          assert.equal((await next("id", "new")).success, true);
          replacement = await state();
          send({ id: "reopen", type: "switch_session", sessionPath: current.sessionFile });
          assert.equal((await next("id", "reopen")).success, true);
          reopened = await state();
        }
      }
      child.stdin.end();
      const [code] = await closed;
      return { code, current, replacement, reopened, stderr, budgets: budgets.slice(previousRequests) };
    } finally {
      lines.close();
      if (child.exitCode === null && child.signalCode === null) child.kill();
    }
  }

  const base = ["-e", ENTRY, "-e", probe, "--model", "local/check", "--thinking", "high"];
  const id = randomUUID();
  const context = ["--tasty-context-window", `${id}:24000`];
  const baseline = await rpc([...base, "--session-id", randomUUID()], 2);
  const limited = await rpc([...base, "--session-id", id, ...context], 2, true);
  const resumed = await rpc(["-e", ENTRY, "--session-id", id], 1);
  const missing = await rpc(["--session-id", id, ...context]);
  const tooLarge = await rpc([...base, "--session-id", id, "--tasty-context-window", `${id}:64001`]);

  assert.equal(baseline.code, 0, baseline.stderr);
  assert.equal(limited.code, 0, limited.stderr);
  assert.equal(resumed.code, 0, resumed.stderr);
  assert.equal(baseline.current.model.contextWindow, 64000);
  assert.equal(limited.current.model.contextWindow, 24000);
  assert.equal(limited.current.thinkingLevel, "high");
  assert.equal(limited.replacement.model.contextWindow, 64000);
  assert.equal(limited.reopened.model.contextWindow, 24000);
  assert.equal(resumed.current.model.contextWindow, 64000);
  assert.equal(resumed.current.thinkingLevel, "high");
  assert.equal(baseline.budgets[0], 48000);
  assert.equal(limited.budgets.length, 2);
  assert.ok(limited.budgets.every((n) => n > 0 && n < 24000), String(limited.budgets));
  assert.doesNotMatch(baseline.stderr, /test compaction threshold/);
  assert.match(limited.stderr, /test compaction threshold/);
  assert.equal(missing.code, 1);
  assert.match(missing.stderr, /Unknown option.*tasty-context-window/);
  assert.deepEqual(missing.budgets, []);
  assert.match(tooLarge.stderr, /exceeds the model limit of 64000/);
  assert.deepEqual(tooLarge.budgets, []);
  assert.equal(readFileSync(join(agent, "settings.json"), "utf8"), settings);
  assert.equal(readFileSync(join(agent, "models.json"), "utf8"), models);
  t.diagnostic(`First request output budget: ${baseline.budgets[0]} at 64000, ${limited.budgets[0]} at 24000.`);
});
