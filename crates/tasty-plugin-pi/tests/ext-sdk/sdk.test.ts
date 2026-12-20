// The extension inside pi SDK sessions with the faux provider: pi hands the watcher's
// messages to the model, and the report runs a fake tasty CLI. TASTY_PI_SDK_DIR names the
// folder of the pi-coding-agent package. Every session uses a test folder for its agent
// dir, working dir and parent home, and in-memory settings and sessions.
import assert from "node:assert/strict";
import { appendFileSync, chmodSync, existsSync, lstatSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { isAbsolute, join } from "node:path";
import type { TestContext } from "node:test";
import { after, afterEach, before, test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import tastyReport from "../../src/ext/index.ts";
import { heading, queueHeading } from "../../src/ext/messages.ts";
import { MARKER_ENV } from "../../src/ext/watch.ts";
import type { WatchSlot } from "../../src/ext/watch.ts";
import { GEN, Gate, SURFACE, args, notice, pause, storedWatchSlot, testDir, useEnv, waitFor } from "../ext/support.ts";

// The pi modules are loaded from the folder at run time and are not typed here.
type Loose = any;

const FAKE = fileURLToPath(new URL("../ext/fake-tasty.mjs", import.meta.url));
const SETTINGS = { cacheWarming: "off", compaction: { enabled: false }, retry: { enabled: false } };

let pi: Loose;
let ai: Loose;
let typebox: Loose;
let root: { dir: string; remove: () => Promise<void> } | undefined;
let restoreRoot: (() => void) | undefined;
let outsideBefore: string[] = [];
// The session folders `host()` made, by the exact path `testDir` returned.
const sessions = new Set<string>();

// Names and sizes of what a run could write outside its session folders. The run's home and
// temp dir are folders of a root this file makes, so nothing outside that root is read.
function outside(): string[] {
  const list = (dir: string, depth: number): string[] => {
    if (!existsSync(dir)) return [];
    const found: string[] = [];
    for (const name of readdirSync(dir).sort()) {
      const path = join(dir, name);
      if (depth === 0) {
        found.push(path);
        continue;
      }
      const stat = lstatSync(path);
      found.push(`${path} ${stat.size} ${stat.mtimeMs}`);
      if (stat.isDirectory()) found.push(...list(path, depth - 1));
    }
    return found;
  };
  assert.ok(root);
  // Only the session folders `host()` made in the temp dir are left out.
  const temp = list(join(root.dir, "tmp"), 0).filter((path) => !sessions.has(path));
  return [...list(join(root.dir, "home"), 8), ...temp];
}

before(async () => {
  const dir = process.env.TASTY_PI_SDK_DIR;
  assert.ok(dir !== undefined && isAbsolute(dir), "TASTY_PI_SDK_DIR must name the folder of the pi-coding-agent package");
  assert.equal(JSON.parse(readFileSync(join(dir, "package.json"), "utf8")).version, "1.7.0");
  root = await testDir("tasty-pi-sdk-root-");
  for (const name of ["home", "tmp"]) mkdirSync(join(root.dir, name));
  restoreRoot = useEnv({ HOME: join(root.dir, "home"), TMPDIR: join(root.dir, "tmp") });
  assert.equal(homedir(), join(root.dir, "home"));
  assert.equal(tmpdir(), join(root.dir, "tmp"));
  const at = (...parts: string[]) => pathToFileURL(join(dir, ...parts)).href;
  pi = await import(at("dist", "index.js"));
  ai = await import(at("node_modules", "@earendil-works", "pi-ai", "dist", "index.js"));
  typebox = await import(at("node_modules", "typebox", "build", "index.mjs"));
  outsideBefore = outside();
});

after(async () => {
  const found = outside();
  restoreRoot?.();
  await root?.remove();
  assert.deepEqual(found, outsideBefore, "a run wrote outside its test folder");
});

const cleanups: (() => Promise<void> | void)[] = [];
afterEach(async () => {
  while (cleanups.length > 0) await cleanups.pop()?.();
});

// The text a model request ends with, and whether a request shows a heading anywhere.
interface Request {
  last: string;
  all: string;
}

function textOf(content: unknown): string {
  if (typeof content === "string") return content;
  return (content as { type: string; text?: string }[])
    .filter((block) => block.type === "text")
    .map((block) => block.text)
    .join("");
}

interface Host {
  dir: string;
  home: string;
  log: string;
  calls: string;
  runtime: Loose;
  faux: Loose;
  requests: Request[];
  settled: () => number;
  watch: () => WatchSlot;
}

interface HostOptions {
  mode?: string;
  // Turns the report on, with the fake tasty CLI alone on PATH.
  report?: boolean;
  vars?: Record<string, string | undefined>;
  extensions?: Loose[];
  tools?: Loose[];
  beforeBind?: (watch: WatchSlot) => void;
}

async function host(options: HostOptions = {}): Promise<Host> {
  const { dir, remove } = await testDir("tasty-pi-sdk-");
  sessions.add(dir);
  cleanups.push(remove);
  const home = join(dir, "home");
  const cwd = join(dir, "work");
  const agentDir = join(dir, "agent");
  const bin = join(dir, "bin");
  for (const path of [join(home, "notify"), cwd, agentDir, bin]) mkdirSync(path, { recursive: true });
  const log = join(home, "notify", `${SURFACE}.log`);
  writeFileSync(log, "");
  const wrapper = join(bin, "tasty");
  writeFileSync(wrapper, `#!/bin/sh\nexec '${process.execPath}' '${FAKE}' "$@"\n`);
  chmodSync(wrapper, 0o755);
  const calls = join(dir, "calls.log");
  cleanups.push(
    useEnv({
      TASTY_PI_GEN: undefined,
      TASTY_SURFACE_ID: SURFACE,
      TASTY_PARENT_HOME: home,
      TASTY_HOME: undefined,
      TASTY_LOCALE: undefined,
      TASTY_PI_NOTIFY_MOD: undefined,
      PI_OFFLINE: "1",
      FAKE_TASTY_LOG: calls,
      ...(options.report ? { TASTY_PI_GEN: GEN, PATH: bin } : {}),
      ...options.vars,
    }),
  );
  const faux = ai.fauxProvider({ provider: "faux", models: [{ id: "faux-1" }] });
  const factory = async (target: Loose) => {
    const modelRuntime = await pi.ModelRuntime.create({
      authPath: join(target.agentDir, "auth.json"),
      modelsPath: join(target.agentDir, "models.json"),
      allowModelNetwork: false,
      refreshOnCreate: false,
    });
    modelRuntime.registerNativeProvider(faux.provider);
    const services = await pi.createAgentSessionServices({
      cwd: target.cwd,
      agentDir: target.agentDir,
      modelRuntime,
      settingsManager: pi.SettingsManager.inMemory(SETTINGS),
      resourceLoaderOptions: {
        extensionFactories: [{ name: "tasty", factory: tastyReport }, ...(options.extensions ?? [])],
        noExtensions: true,
        noSkills: true,
        noPromptTemplates: true,
        noThemes: true,
        noContextFiles: true,
      },
    });
    const created = await pi.createAgentSessionFromServices({
      services,
      sessionManager: target.sessionManager,
      sessionStartEvent: target.sessionStartEvent,
      model: faux.getModel(),
      noTools: "builtin",
      customTools: options.tools ?? [],
    });
    return { ...created, services, diagnostics: services.diagnostics };
  };
  const runtime = await pi.createAgentSessionRuntime(factory, {
    cwd,
    agentDir,
    sessionManager: pi.SessionManager.inMemory(cwd),
  });
  assert.deepEqual(
    runtime.diagnostics.filter((d: Loose) => d.type === "error"),
    [],
  );
  let settled = 0;
  const listen = (session: Loose) =>
    session.subscribe((event: Loose) => {
      if (event.type === "agent_settled") settled += 1;
    });
  const mode = options.mode ?? "rpc";
  runtime.setRebindSession(async (session: Loose) => {
    listen(session);
    await session.bindExtensions({ mode });
  });
  const watch = (): WatchSlot => {
    const found = storedWatchSlot();
    assert.ok(found);
    return found;
  };
  watch().pollMs = 20;
  options.beforeBind?.(watch());
  listen(runtime.session);
  await runtime.session.bindExtensions({ mode });
  cleanups.push(() => runtime.dispose());
  return { dir, home, log, calls, runtime, faux, requests: [], settled: () => settled, watch };
}

// A faux reply that records the request it answers.
function reply(h: Host, content: Loose, stopReason?: string): Loose {
  return (context: Loose) => {
    const messages = context.messages as { role: string; content: unknown }[];
    const users = messages.filter((m) => m.role === "user");
    h.requests.push({
      last: textOf(users[users.length - 1]?.content ?? ""),
      all: messages.map((m) => (typeof m.content === "string" ? m.content : JSON.stringify(m.content))).join("\n"),
    });
    return ai.fauxAssistantMessage(content, stopReason === undefined ? {} : { stopReason });
  };
}

function notices(session: Loose): Loose[] {
  return session.sessionManager
    .getEntries()
    .filter((e: Loose) => e.type === "custom_message" && e.customType === "tasty-notify")
    .map((e: Loose) => ({ content: e.content, display: e.display, details: e.details }));
}

function entry(h: Host, seq: number, end: number, body: string, head?: string): unknown {
  const sent = notice(h.log, seq, end, body, head).message as { content: string; display: boolean; details: unknown };
  return { content: sent.content, display: sent.display, details: sent.details };
}

// A tool that runs until the test lets it end or the run is aborted.
function heldTool(): { tool: Loose; started: () => boolean; release: () => void } {
  let started = false;
  let release = () => {};
  const tool = {
    name: "probe",
    label: "probe",
    description: "Waits for the test.",
    parameters: typebox.Type.Object({}),
    execute: async (_id: string, _params: unknown, signal: AbortSignal | undefined) => {
      started = true;
      await new Promise<void>((resolve) => {
        release = resolve;
        signal?.addEventListener("abort", () => resolve());
      });
      return { content: [{ type: "text", text: "probed" }], details: undefined };
    },
  };
  return { tool, started: () => started, release: () => release() };
}

// The conversation without the system prompt entries pi adds.
function roles(session: Loose): string[] {
  return (session.messages as Loose[])
    .filter((m) => m.role !== "system")
    .map((m) => {
      if (m.role === "custom") return `custom:${m.customType}`;
      if (m.role === "assistant") {
        const call = m.content.find((c: Loose) => c.type === "toolCall");
        return call ? `assistant:${call.name}` : `assistant:${textOf(m.content)}`;
      }
      if (m.role === "user") return `user:${textOf(m.content)}`;
      return m.role;
    });
}

test("S1: a line for an idle parent starts one run whose request ends with the notification", async () => {
  const h = await host();
  await waitFor("arming", () => h.watch().armed);
  assert.equal(process.env[MARKER_ENV], h.log);
  h.faux.setResponses([reply(h, "seen")]);
  appendFileSync(h.log, "[info] surface 9: done\n");
  await waitFor("the run", () => h.settled() === 1);
  await pause(100);
  assert.equal(h.settled(), 1);
  assert.equal(h.faux.state.callCount, 1);
  assert.equal(h.requests[0].last, `${heading(undefined)}\n[info] surface 9: done\n`);
  assert.deepEqual(notices(h.runtime.session), [entry(h, 1, 23, "[info] surface 9: done\n")]);
});

test("S2: a line during a tool call waits until the run would stop and then goes in the same run", async () => {
  const held = heldTool();
  const h = await host({ tools: [held.tool] });
  await waitFor("arming", () => h.watch().armed);
  h.faux.setResponses([
    reply(h, ai.fauxToolCall("probe", {}), "toolUse"),
    reply(h, "after tool"),
    reply(h, "after notice"),
  ]);
  void h.runtime.session.prompt("go");
  await waitFor("the tool call", held.started);
  appendFileSync(h.log, "[info] surface 9: done\n");
  await waitFor("the delivery", () => h.watch().seq === 1);
  assert.equal(h.runtime.session.agent.hasQueuedMessages(), true);
  held.release();
  await waitFor("the run", () => h.settled() === 1);
  assert.equal(h.faux.state.callCount, 3);
  const head = heading(undefined);
  assert.equal(h.requests[1].all.includes(head), false);
  assert.equal(h.requests[1].last, "go");
  assert.equal(h.requests[2].last, `${head}\n[info] surface 9: done\n`);
  assert.deepEqual(roles(h.runtime.session), [
    "user:go",
    "assistant:probe",
    "toolResult",
    "assistant:after tool",
    "custom:tasty-notify",
    "assistant:after notice",
  ]);
  assert.deepEqual(notices(h.runtime.session), [entry(h, 1, 23, "[info] surface 9: done\n")]);
});

test("S3: lines delivered while agent_settled runs start their runs afterwards, in order", async () => {
  let hold: (() => Promise<void>) | undefined;
  const settledProbe = {
    name: "settled-probe",
    factory: (api: Loose) => {
      api.on("agent_settled", async () => {
        const wait = hold;
        hold = undefined;
        await wait?.();
      });
    },
  };
  const h = await host({ extensions: [settledProbe] });
  await waitFor("arming", () => h.watch().armed);
  h.faux.setResponses([reply(h, "first"), reply(h, "a"), reply(h, "b")]);
  hold = async () => {
    appendFileSync(h.log, "[info] a\n");
    await waitFor("delivery a", () => h.watch().seq === 1);
    appendFileSync(h.log, "[info] b\n");
    await waitFor("delivery b", () => h.watch().seq === 2);
    assert.equal(h.faux.state.callCount, 1);
  };
  void h.runtime.session.prompt("hello");
  await waitFor("three runs", () => h.settled() === 3);
  assert.equal(hold, undefined);
  assert.equal(h.faux.state.callCount, 3);
  const head = heading(undefined);
  assert.deepEqual(
    h.requests.map((r) => r.last),
    ["hello", `${head}\n[info] a\n`, `${head}\n[info] b\n`],
  );
  assert.deepEqual(notices(h.runtime.session), [entry(h, 1, 9, "[info] a\n"), entry(h, 2, 18, "[info] b\n")]);
});

test("S4: two batches one after the other are two messages numbered 1 and 2", async () => {
  const h = await host();
  await waitFor("arming", () => h.watch().armed);
  h.faux.setResponses([reply(h, "one"), reply(h, "two")]);
  appendFileSync(h.log, "[info] one\n");
  await waitFor("the first run", () => h.settled() === 1);
  appendFileSync(h.log, "[queue] surface 7: 1 queued message\n");
  await waitFor("the second run", () => h.settled() === 2);
  assert.deepEqual(notices(h.runtime.session), [
    entry(h, 1, 11, "[info] one\n"),
    entry(h, 2, 47, "[queue] surface 7: 1 queued message\n", queueHeading(undefined)),
  ]);
});

test("S5: a session bound in print mode gets nothing", async () => {
  const h = await host({ mode: "print" });
  await pause(100);
  assert.equal(h.watch().armed, false);
  assert.equal(h.watch().owner, undefined);
  assert.equal(MARKER_ENV in process.env, false);
  appendFileSync(h.log, "[info] a\n");
  await pause(200);
  assert.equal(h.faux.state.callCount, 0);
  assert.deepEqual(notices(h.runtime.session), []);
});

// A notification queued during a tool call when the session is replaced: once after an abort
// with the run idle, and once while the run goes on. Real pi loses the queued message in both:
// neither the new session's request nor its entries hold it.
for (const [name, abortFirst] of [
  ["after an abort", true],
  ["while the run goes on", false],
] as const) {
  test(`S6: a queued notification is lost when the session is replaced ${name}`, async (t: TestContext) => {
    const held = heldTool();
    const h = await host({ tools: [held.tool] });
    await waitFor("arming", () => h.watch().armed);
    h.faux.setResponses([reply(h, ai.fauxToolCall("probe", {}), "toolUse"), reply(h, "next")]);
    void h.runtime.session.prompt("go");
    await waitFor("the tool call", held.started);
    appendFileSync(h.log, "[info] surface 9: done\n");
    await waitFor("the delivery", () => h.watch().seq === 1);
    const old = h.runtime.session;
    const record: Record<string, unknown> = { queuedBeforeReplace: old.agent.hasQueuedMessages() };
    if (abortFirst) {
      await old.abort();
      await waitFor("idle", () => old.isIdle);
      record.queuedAfterAbort = old.agent.hasQueuedMessages();
    } else {
      record.idleBeforeReplace = old.isIdle;
    }
    await h.runtime.newSession();
    record.oldSessionNotices = notices(old).length;
    record.oldIdleAfterReplace = old.isIdle;
    const fresh = h.runtime.session;
    assert.notEqual(fresh, old);
    assert.equal(fresh.model.provider, "faux");
    assert.equal(fresh.extensionRunner.hasHandlers("session_start"), true);
    await waitFor("arming in the new session", () => h.watch().armed);
    record.queuedInNewSession = fresh.agent.hasQueuedMessages();
    record.newSessionNoticesAfterReplace = notices(fresh).length;
    const settled = h.settled();
    void fresh.prompt("next");
    await waitFor("the next run", () => h.settled() === settled + 1);
    await pause(100);
    record.requestsAfterReplace = h.requests.length - 1;
    record.nextRequestEndsWith = h.requests[h.requests.length - 1].last;
    record.nextRequestHasNotice = h.requests[h.requests.length - 1].all.includes(heading(undefined));
    record.newSessionNotices = notices(fresh).length;
    record.cursorNext = h.watch().cursor?.next;
    record.seq = h.watch().seq;
    t.diagnostic(`S6 record: ${JSON.stringify(record)}`);
    assert.deepEqual(record, {
      queuedBeforeReplace: true,
      ...(abortFirst ? { queuedAfterAbort: true } : { idleBeforeReplace: false }),
      oldSessionNotices: 0,
      oldIdleAfterReplace: true,
      queuedInNewSession: false,
      newSessionNoticesAfterReplace: 0,
      requestsAfterReplace: 1,
      nextRequestEndsWith: "next",
      nextRequestHasNotice: false,
      newSessionNotices: 0,
      cursorNext: 23,
      seq: 1,
    });
  });
}

interface CallRecord {
  phase: string;
  args: string[];
  stdin?: string;
  home: string | null;
}

test("S7: with a generation the report runs the fake CLI in order while the watcher delivers", async () => {
  let gate: Gate | undefined;
  const h = await host({
    report: true,
    beforeBind: (watch) => {
      watch.pollMs = 1;
      gate = new Gate(watch);
    },
  });
  const g = gate as Gate;
  assert.equal(g.started, 1);
  assert.equal(h.watch().armed, false);
  const first = h.runtime.session;
  h.faux.setResponses([reply(h, "hi"), reply(h, "a"), reply(h, "b"), reply(h, "follow-up answer")]);
  const prompt = "hi\n\n[tasty-task-attempt:ab12]";
  void first.prompt(prompt);
  await waitFor("the first run", () => h.settled() === 1);
  await g.step();
  assert.equal(h.watch().armed, true);
  appendFileSync(h.log, "[info] a\n");
  await g.step();
  await waitFor("the run for a", () => h.settled() === 2);
  await h.runtime.newSession();
  const second = h.runtime.session;
  assert.notEqual(second, first);
  assert.equal(second.extensionRunner.hasHandlers("agent_settled"), true);
  assert.equal(second.model.provider, "faux");
  await waitFor("the stopped run's read and the new run's read", () => g.waiting.length === 2);
  await g.step(0);
  appendFileSync(h.log, "[info] b\n");
  await g.step(0);
  await waitFor("the run for b", () => h.settled() === 3);
  const followUp = "follow-up\n\n[tasty-task-attempt:cd34]";
  await second.prompt(followUp);
  cleanups.pop();
  await h.runtime.dispose();
  const head = heading(undefined);
  assert.deepEqual(
    h.requests.map((r) => r.last),
    [prompt, `${head}\n[info] a\n`, `${head}\n[info] b\n`, followUp],
  );
  const lines = readFileSync(h.calls, "utf8")
    .split("\n")
    .filter((line) => line !== "")
    .map((line) => JSON.parse(line) as CallRecord)
    .filter((r) => r.phase === "end")
    .map((r) => ({ args: r.args, stdin: r.stdin, home: r.home }));
  const run = (event: string, ord: number, stdin: string) => ({ args: args(event, ord), stdin, home: h.home });
  assert.deepEqual(lines, [
    run("session-start", 1, JSON.stringify({ session_id: first.sessionId, reason: "startup" })),
    run("turn-start", 2, '{"task_prompt":"[tasty-task-attempt:ab12]"}'),
    run("settled", 3, '{"aborted":false,"final_answer":"hi"}'),
    run("turn-start", 4, '{"task_prompt":""}'),
    run("settled", 5, '{"aborted":false,"final_answer":"a"}'),
    run("session-end", 6, '{"reason":"new"}'),
    run("session-start", 7, JSON.stringify({ session_id: second.sessionId, reason: "new" })),
    run("turn-start", 8, '{"task_prompt":""}'),
    run("settled", 9, '{"aborted":false,"final_answer":"b"}'),
    run("turn-start", 10, '{"task_prompt":"[tasty-task-attempt:cd34]"}'),
    run("settled", 11, '{"aborted":false,"final_answer":"follow-up answer"}'),
    run("session-end", 12, '{"reason":"quit"}'),
  ]);
  assert.deepEqual(notices(first), [entry(h, 1, 9, "[info] a\n")]);
  assert.deepEqual(notices(second), [entry(h, 2, 18, "[info] b\n")]);
});
