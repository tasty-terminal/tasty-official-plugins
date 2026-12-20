// The pi extension factory: event mapping, runtime replacement and duplicate copies.
// A new query string loads index.ts as a new module. A /reload loads a copy of every
// extension module, like pi does when it loads an extension without a module cache.
import assert from "node:assert/strict";
import { appendFileSync, copyFileSync, mkdirSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { afterEach, test } from "node:test";
import type { Slot } from "../../src/ext/report.ts";
import type { WatchSlot } from "../../src/ext/watch.ts";
import { MARKER_ENV } from "../../src/ext/watch.ts";
import {
  FakePi,
  FakeSpawner,
  GEN,
  Gate,
  SURFACE,
  args,
  drain,
  fakeCtx,
  notice,
  pause,
  storedSlot,
  storedWatchSlot,
  testDir,
  useEnv,
  waitFor,
} from "./support.ts";

type Factory = (pi: FakePi) => void;

let restore: (() => void) | undefined;
let removeDir: (() => Promise<void>) | undefined;
const removeCopies: (() => Promise<void>)[] = [];
afterEach(async () => {
  restore?.();
  restore = undefined;
  await removeDir?.();
  removeDir = undefined;
  while (removeCopies.length > 0) await removeCopies.pop()?.();
});

let copies = 0;
async function load(): Promise<Factory> {
  copies += 1;
  const module = await import(`../../src/ext/index.ts?copy=${copies}`);
  return module.default as Factory;
}

const SOURCE = new URL("../../src/ext/", import.meta.url);

// Loads the factory from a new copy of every module in src/ext, so no module state of an
// earlier load is shared.
async function loadFresh(): Promise<Factory> {
  const { dir, remove } = await testDir("tasty-pi-copy-");
  removeCopies.push(remove);
  for (const name of readdirSync(SOURCE)) {
    if (name.endsWith(".ts")) copyFileSync(new URL(name, SOURCE), join(dir, name));
  }
  const module = await import(pathToFileURL(join(dir, "index.ts")).href);
  return module.default as Factory;
}

const EVENTS = ["session_start", "before_agent_start", "agent_start", "agent_end", "ui_prompt_start", "ui_prompt_end", "agent_settled", "session_shutdown"];

function start(vars: Record<string, string | undefined> = {}): void {
  restore = useEnv({ TASTY_PI_GEN: GEN, TASTY_SURFACE_ID: SURFACE, TASTY_PARENT_HOME: "/parent", ...vars });
}

// Calls the factory with a new fake pi and points the slot at the spawner.
function runtime(factory: Factory, spawner: FakeSpawner): FakePi {
  const pi = new FakePi();
  factory(pi);
  const slot = storedSlot();
  if (slot !== undefined) slot.spawner = spawner.spawner;
  return pi;
}

function slot(): Slot {
  const found = storedSlot();
  assert.ok(found);
  return found;
}

test("the factory reads the environment once and removes the generation variable", async () => {
  start();
  const factory = await load();
  const spawner = new FakeSpawner();
  runtime(factory, spawner);
  assert.equal("TASTY_PI_GEN" in process.env, false);
  assert.equal(process.env.TASTY_SURFACE_ID, SURFACE);
  assert.equal(process.env.TASTY_PARENT_HOME, "/parent");
  process.env.TASTY_PI_GEN = "fedcba9876543210";
  const again = runtime(factory, spawner);
  assert.equal(process.env.TASTY_PI_GEN, "fedcba9876543210");
  assert.equal(slot().gen, GEN);
  again.fire("agent_start");
  await drain(slot());
  assert.deepEqual(spawner.sent().map((c) => c.args), [args("turn-start", 1)]);
});

test("with reporting off no event runs a CLI", async () => {
  start({ TASTY_SURFACE_ID: "01" });
  const factory = await load();
  const spawner = new FakeSpawner();
  const pi = runtime(factory, spawner);
  assert.equal("TASTY_PI_GEN" in process.env, false);
  assert.equal(slot().on, false);
  for (const name of EVENTS) {
    pi.fire(name, { reason: "quit", aborted: false });
  }
  await drain(slot());
  assert.equal(spawner.calls.length, 0);
  assert.equal(slot().nextOrd, 1);
});

test("each pi event sends its hook event with the exact argv and standard input", async () => {
  start({ TASTY_HOME: "/own-home" });
  const factory = await load();
  const spawner = new FakeSpawner();
  let pi = runtime(factory, spawner);
  assert.deepEqual([...pi.handlers.keys()].sort(), [...EVENTS].sort());
  for (const name of EVENTS) assert.equal(pi.handlers.get(name)?.length, 1, name);

  const want: [string, string][] = [];
  for (const reason of ["startup", "reload", "new", "resume", "fork"]) {
    pi.fire("session_start", { reason }, fakeCtx({ sessionId: `id-${reason}` }));
    want.push(["session-start", `{"session_id":"id-${reason}","reason":"${reason}"}`]);
  }
  pi.fire("session_start", { reason: "startup" }, fakeCtx({ sessionId: 'quote " and \\ and é' }));
  want.push(["session-start", '{"session_id":"quote \\" and \\\\ and é","reason":"startup"}']);
  pi.fire("agent_start");
  want.push(["turn-start", "{}"]);
  pi.fire("ui_prompt_start", { reason: "ui_prompt", kind: "confirm" });
  want.push(["input-wait", "{}"]);
  pi.fire("ui_prompt_end", { reason: "ui_prompt", kind: "confirm" }, fakeCtx({ idle: true }));
  want.push(["input-done", '{"running":false}']);
  pi.fire("ui_prompt_end", { reason: "ui_prompt", kind: "confirm" }, fakeCtx({ idle: false }));
  want.push(["input-done", '{"running":true}']);
  pi.fire("agent_settled", { aborted: false });
  want.push(["settled", '{"aborted":false}']);
  pi.fire("agent_settled", { aborted: true });
  want.push(["settled", '{"aborted":true}']);
  for (const reason of ["reload", "new", "resume", "fork", "quit"]) {
    if (reason !== "reload") {
      pi.fire("agent_start");
      want.push(["turn-start", "{}"]);
    }
    const [result] = pi.fire("session_shutdown", { reason });
    if (reason === "quit") await result;
    else assert.equal(result, undefined, reason);
    want.push(["session-end", `{"reason":"${reason}"}`]);
    pi = runtime(factory, spawner);
  }
  await drain(slot());
  assert.deepEqual(
    spawner.sent(),
    want.map(([event, stdin], i) => ({ program: "tasty", args: args(event, i + 1), stdin: [stdin], home: "/parent" })),
  );
  assert.equal(slot().counts.exitOk, want.length);
});

test("pi events outside the table send nothing", async () => {
  start();
  const factory = await load();
  const spawner = new FakeSpawner();
  const pi = runtime(factory, spawner);
  for (const name of [
    "input",
    "turn_start",
    "turn_end",
    "session_before_compact",
    "session_compact",
    "session_compact_failed",
    "session_tree",
  ]) {
    assert.deepEqual(pi.fire(name), [], name);
  }
  await drain(slot());
  assert.equal(spawner.calls.length, 0);
  assert.equal(slot().nextOrd, 1);
});

test("task reports keep only the prompt marker and the settled answer or safe failure", async () => {
  start();
  const spawner = new FakeSpawner();
  const pi = runtime(await load(), spawner);
  const begin = (prompt: string) => {
    pi.fire("before_agent_start", { messageType: "user", prompt });
    pi.fire("agent_start");
  };
  const fail = (stopReason: string) => pi.fire("agent_end", { messages: [
    { role: "assistant", stopReason, errorMessage: "provider secret", content: [{ type: "text", text: "partial" }] },
  ] });
  begin("private instructions [tasty-task-attempt:old] [tasty-task-attempt:ab12]");
  fail("error");
  pi.fire("agent_start"); // Pi retries the model call inside the same run.
  pi.fire("agent_end", { messages: [
    { role: "assistant", stopReason: "toolUse", content: [{ type: "text", text: "intermediate" }] },
    { role: "toolResult", content: [{ type: "text", text: "tool output" }] },
    { role: "assistant", stopReason: "stop", content: [
      { type: "thinking", thinking: "private reasoning" },
      { type: "text", text: "final\n" },
      { type: "text", text: "answer" },
    ] },
  ] });
  pi.fire("agent_settled", { aborted: false });

  begin("other private user input");
  fail("error");
  pi.fire("agent_settled", { aborted: false });

  await drain(slot());
  const want = [
    ["turn-start", { task_prompt: "[tasty-task-attempt:ab12]" }],
    ["turn-start", {}],
    ["settled", { aborted: false, final_answer: "final\nanswer" }],
    ["turn-start", { task_prompt: "" }],
    ["settled", { aborted: false, turn_error: "Pi turn failed to produce a final response" }],
  ] as const;
  assert.deepEqual(spawner.sent(), want.map(([event, payload], i) => ({
    program: "tasty", args: args(event, i + 1), stdin: [JSON.stringify(payload)], home: "/parent",
  })));
});

test("a context that throws drops only that report and keeps the order", async () => {
  start();
  const factory = await load();
  const spawner = new FakeSpawner();
  const pi = runtime(factory, spawner);
  assert.doesNotThrow(() => pi.fire("session_start", { reason: "startup" }, fakeCtx({ throwSession: true })));
  assert.doesNotThrow(() => pi.fire("ui_prompt_end", {}, fakeCtx({ throwIdle: true })));
  pi.fire("agent_start");
  await drain(slot());
  assert.equal(slot().counts.dropped, 2);
  assert.deepEqual(spawner.sent().map((c) => c.args), [args("turn-start", 1)]);
});

test("after /reload the new module keeps the generation and the order", async () => {
  start();
  const spawner = new FakeSpawner();
  const old = runtime(await load(), spawner);
  old.fire("session_start", { reason: "startup" });
  old.fire("agent_start");
  old.fire("session_shutdown", { reason: "reload" });
  const fresh = runtime(await load(), spawner);
  fresh.fire("session_start", { reason: "reload" });
  await drain(slot());
  assert.deepEqual(
    spawner.sent().map((c) => c.args),
    [args("session-start", 1), args("turn-start", 2), args("session-end", 3), args("session-start", 4)],
  );
});

test("after /new the same factory keeps the generation and the order", async () => {
  start();
  const spawner = new FakeSpawner();
  const factory = await load();
  const old = runtime(factory, spawner);
  old.fire("session_start", { reason: "startup" });
  old.fire("session_shutdown", { reason: "new" });
  const fresh = runtime(factory, spawner);
  fresh.fire("session_start", { reason: "new" });
  await drain(slot());
  assert.deepEqual(
    spawner.sent().map((c) => c.args),
    [args("session-start", 1), args("session-end", 2), args("session-start", 3)],
  );
});

test("reports queued before a replacement still go after it", async () => {
  start();
  const spawner = new FakeSpawner();
  const held: (() => void)[] = [];
  spawner.behave = (child) => held.push(() => child.close(0));
  const factory = await load();
  const old = runtime(factory, spawner);
  old.fire("agent_start");
  old.fire("agent_settled", { aborted: false });
  old.fire("session_shutdown", { reason: "new" });
  const fresh = runtime(factory, spawner);
  fresh.fire("session_start", { reason: "new" });
  assert.equal(spawner.calls.length <= 1, true);
  while (spawner.calls.length < 4 || held.length > 0) {
    await new Promise((resolve) => setTimeout(resolve, 1));
    held.shift()?.();
  }
  await drain(slot());
  assert.deepEqual(
    spawner.sent().map((c) => c.args),
    [args("turn-start", 1), args("settled", 2), args("session-end", 3), args("session-start", 4)],
  );
});

test("callbacks of a runtime after its shutdown send nothing and take no order", async () => {
  start();
  const spawner = new FakeSpawner();
  const factory = await load();
  const old = runtime(factory, spawner);
  old.fire("session_start", { reason: "startup" });
  old.fire("session_shutdown", { reason: "new" });
  old.fire("ui_prompt_end", {}, fakeCtx({ idle: false }));
  old.fire("agent_settled", { aborted: true });
  old.fire("session_shutdown", { reason: "new" });
  const fresh = runtime(factory, spawner);
  old.fire("ui_prompt_start");
  fresh.fire("session_start", { reason: "new" });
  old.fire("agent_start");
  await drain(slot());
  assert.deepEqual(
    spawner.sent().map((c) => c.args),
    [args("session-start", 1), args("session-end", 2), args("session-start", 3)],
  );
});

test("UI reports of a new runtime before its session_start are sent", async () => {
  start();
  const spawner = new FakeSpawner();
  const factory = await load();
  const old = runtime(factory, spawner);
  old.fire("agent_start");
  old.fire("session_shutdown", { reason: "resume" });
  const fresh = runtime(factory, spawner);
  fresh.fire("ui_prompt_start");
  fresh.fire("ui_prompt_end", {}, fakeCtx({ idle: true }));
  fresh.fire("session_start", { reason: "resume" });
  await drain(slot());
  assert.deepEqual(spawner.sent().map((c) => [c.args, c.stdin]), [
    [args("turn-start", 1), ["{}"]],
    [args("session-end", 2), ['{"reason":"resume"}']],
    [args("input-wait", 3), ["{}"]],
    [args("input-done", 4), ['{"running":false}']],
    [args("session-start", 5), ['{"session_id":"session-1","reason":"resume"}']],
  ]);
});

test("a second copy in the same runtime stays silent", async () => {
  start();
  const spawner = new FakeSpawner();
  const first = runtime(await load(), spawner);
  const second = runtime(await load(), spawner);
  for (const pi of [first, second]) pi.fire("session_start", { reason: "startup" });
  for (const pi of [second, first]) pi.fire("agent_start");
  for (const pi of [first, second]) pi.fire("agent_settled", { aborted: false });
  for (const pi of [first, second]) pi.fire("session_shutdown", { reason: "reload" });
  await drain(slot());
  assert.deepEqual(
    spawner.sent().map((c) => c.args),
    [args("session-start", 1), args("turn-start", 2), args("settled", 3), args("session-end", 4)],
  );
  assert.equal(slot().owner, undefined);
});

test("after the owner shuts down, the first handler of the next runtime takes over", async () => {
  start();
  const spawner = new FakeSpawner();
  const a = await load();
  const b = await load();
  const oldA = runtime(a, spawner);
  const oldB = runtime(b, spawner);
  oldA.fire("session_start", { reason: "startup" });
  oldB.fire("session_start", { reason: "startup" });
  oldA.fire("session_shutdown", { reason: "new" });
  oldB.fire("session_shutdown", { reason: "new" });
  const newA = runtime(a, spawner);
  const newB = runtime(b, spawner);
  newB.fire("ui_prompt_start");
  newA.fire("ui_prompt_start");
  newA.fire("session_start", { reason: "new" });
  newB.fire("session_start", { reason: "new" });
  oldB.fire("agent_settled", { aborted: false });
  oldA.fire("agent_settled", { aborted: false });
  await drain(slot());
  assert.deepEqual(
    spawner.sent().map((c) => c.args),
    [args("session-start", 1), args("session-end", 2), args("input-wait", 3), args("session-start", 4)],
  );
});

test("a /reload that leaves out the owning copy goes on with the other copy", async () => {
  start();
  const spawner = new FakeSpawner();
  const owner = runtime(await load(), spawner);
  const other = runtime(await load(), spawner);
  owner.fire("session_start", { reason: "startup" });
  other.fire("session_start", { reason: "startup" });
  owner.fire("session_shutdown", { reason: "reload" });
  other.fire("session_shutdown", { reason: "reload" });
  const kept = runtime(await load(), spawner);
  kept.fire("ui_prompt_start");
  kept.fire("session_start", { reason: "reload" });
  other.fire("agent_start");
  owner.fire("agent_start");
  await drain(slot());
  assert.deepEqual(
    spawner.sent().map((c) => c.args),
    [args("session-start", 1), args("session-end", 2), args("input-wait", 3), args("session-start", 4)],
  );
});

test("a copy whose handlers never run does not keep the final copy from reporting", async () => {
  start();
  const spawner = new FakeSpawner();
  runtime(await load(), spawner);
  const final = runtime(await load(), spawner);
  final.fire("session_start", { reason: "startup" });
  final.fire("agent_start");
  await drain(slot());
  assert.deepEqual(spawner.sent().map((c) => c.args), [args("session-start", 1), args("turn-start", 2)]);
  assert.equal(slot().gen, GEN);
});

test("a quit that is the first handler of a runtime sends session-end once", async () => {
  start();
  const spawner = new FakeSpawner();
  const pi = runtime(await load(), spawner);
  const [wait] = pi.fire("session_shutdown", { reason: "quit" });
  assert.ok(wait instanceof Promise);
  await wait;
  pi.fire("session_shutdown", { reason: "quit" });
  pi.fire("agent_settled", { aborted: false });
  await drain(slot());
  assert.deepEqual(spawner.sent(), [
    { program: "tasty", args: args("session-end", 1), stdin: ['{"reason":"quit"}'], home: "/parent" },
  ]);
  assert.equal(slot().owner, undefined);
});

test("a shutdown of a copy that does not own the slot sends nothing while the owner is open", async () => {
  start();
  const spawner = new FakeSpawner();
  const owner = runtime(await load(), spawner);
  const other = runtime(await load(), spawner);
  owner.fire("session_start", { reason: "startup" });
  const [silent] = other.fire("session_shutdown", { reason: "quit" });
  assert.equal(silent, undefined);
  await drain(slot());
  assert.deepEqual(spawner.sent().map((c) => c.args), [args("session-start", 1)]);
  const [wait] = owner.fire("session_shutdown", { reason: "quit" });
  await wait;
  assert.deepEqual(spawner.sent().map((c) => c.args), [args("session-start", 1), args("session-end", 2)]);
});

test("two copies whose first handler is a quit send one session-end", async () => {
  start();
  const spawner = new FakeSpawner();
  const first = runtime(await load(), spawner);
  const second = runtime(await load(), spawner);
  const [wait] = first.fire("session_shutdown", { reason: "quit" });
  const [silent] = second.fire("session_shutdown", { reason: "quit" });
  assert.equal(silent, undefined);
  await wait;
  await drain(slot());
  assert.deepEqual(spawner.sent().map((c) => [c.args, c.stdin]), [[args("session-end", 1), ['{"reason":"quit"}']]]);
});

test("after /new a quit that is the first handler of the new runtime sends session-end", async () => {
  start();
  const spawner = new FakeSpawner();
  const a = await load();
  const b = await load();
  const oldA = runtime(a, spawner);
  const oldB = runtime(b, spawner);
  oldA.fire("session_start", { reason: "startup" });
  oldB.fire("session_start", { reason: "startup" });
  oldA.fire("session_shutdown", { reason: "new" });
  oldB.fire("session_shutdown", { reason: "new" });
  const newA = runtime(a, spawner);
  const newB = runtime(b, spawner);
  const [wait] = newA.fire("session_shutdown", { reason: "quit" });
  const [silent] = newB.fire("session_shutdown", { reason: "quit" });
  assert.equal(silent, undefined);
  await wait;
  await drain(slot());
  assert.deepEqual(spawner.sent().map((c) => [c.args, c.stdin]), [
    [args("session-start", 1), ['{"session_id":"session-1","reason":"startup"}']],
    [args("session-end", 2), ['{"reason":"new"}']],
    [args("session-end", 3), ['{"reason":"quit"}']],
  ]);
});

test("a copy that gets a UI event after the owner gave the slot back stays silent", async () => {
  start();
  const spawner = new FakeSpawner();
  const a = await load();
  const b = await load();
  const owner = runtime(a, spawner);
  const other = runtime(b, spawner);
  owner.fire("session_start", { reason: "startup" });
  other.fire("session_start", { reason: "startup" });
  owner.fire("session_shutdown", { reason: "new" });
  other.fire("ui_prompt_start", { reason: "ui_prompt", kind: "confirm" });
  other.fire("ui_prompt_end", { reason: "ui_prompt", kind: "confirm" }, fakeCtx({ idle: true }));
  other.fire("agent_settled", { aborted: false });
  const [silent] = other.fire("session_shutdown", { reason: "new" });
  assert.equal(silent, undefined);
  const nextOwner = runtime(a, spawner);
  const nextOther = runtime(b, spawner);
  nextOwner.fire("session_start", { reason: "new" }, fakeCtx({ sessionId: "session-2" }));
  nextOther.fire("session_start", { reason: "new" }, fakeCtx({ sessionId: "session-2" }));
  await drain(slot());
  assert.deepEqual(spawner.sent(), [
    { program: "tasty", args: args("session-start", 1), stdin: ['{"session_id":"session-1","reason":"startup"}'], home: "/parent" },
    { program: "tasty", args: args("session-end", 2), stdin: ['{"reason":"new"}'], home: "/parent" },
    { program: "tasty", args: args("session-start", 3), stdin: ['{"session_id":"session-2","reason":"new"}'], home: "/parent" },
  ]);
});

test("on quit a copy that gets a UI event after the owner gave the slot back stays silent", async () => {
  start();
  const spawner = new FakeSpawner();
  const owner = runtime(await load(), spawner);
  const other = runtime(await load(), spawner);
  owner.fire("session_start", { reason: "startup" });
  other.fire("session_start", { reason: "startup" });
  const [wait] = owner.fire("session_shutdown", { reason: "quit" });
  assert.ok(wait instanceof Promise);
  other.fire("ui_prompt_start", { reason: "ui_prompt", kind: "confirm" });
  const [silent] = other.fire("session_shutdown", { reason: "quit" });
  assert.equal(silent, undefined);
  await wait;
  await drain(slot());
  assert.deepEqual(spawner.sent(), [
    { program: "tasty", args: args("session-start", 1), stdin: ['{"session_id":"session-1","reason":"startup"}'], home: "/parent" },
    { program: "tasty", args: args("session-end", 2), stdin: ['{"reason":"quit"}'], home: "/parent" },
  ]);
  assert.equal(slot().owner, undefined);
});

// --- the parent watcher through the factory ---

interface Watched {
  log: string;
  watch: () => WatchSlot;
  gate: () => Gate;
}

// A parent home in a test folder with an empty notify log. The watcher slot is made by the
// first factory call; `gate` holds its reads from then on.
async function watched(vars: Record<string, string | undefined> = {}): Promise<Watched> {
  const { dir, remove } = await testDir("tasty-pi-index-");
  removeDir = remove;
  const home = join(dir, "home");
  mkdirSync(join(home, "notify"), { recursive: true });
  const log = join(home, "notify", `${SURFACE}.log`);
  writeFileSync(log, "");
  start({ TASTY_PARENT_HOME: home, TASTY_LOCALE: undefined, TASTY_PI_NOTIFY_MOD: undefined, ...vars });
  let gate: Gate | undefined;
  const watch = (): WatchSlot => {
    const found = storedWatchSlot();
    assert.ok(found);
    return found;
  };
  return {
    log,
    watch,
    gate: () => {
      if (gate === undefined) {
        watch().pollMs = 1;
        gate = new Gate(watch());
      }
      return gate;
    },
  };
}

const TUI = fakeCtx({ mode: "tui" });

test("with the report off the watcher still passes notifications on two handlers", async () => {
  const w = await watched({ TASTY_PI_GEN: undefined });
  const spawner = new FakeSpawner();
  const pi = runtime(await load(), spawner);
  assert.equal(slot().on, false);
  assert.deepEqual([...pi.handlers.keys()].sort(), ["session_shutdown", "session_start"]);
  for (const name of ["session_start", "session_shutdown"]) assert.equal(pi.handlers.get(name)?.length, 1, name);
  const gate = w.gate();
  pi.fire("session_start", { reason: "startup" }, TUI);
  await gate.step();
  assert.equal(process.env[MARKER_ENV], w.log);
  appendFileSync(w.log, "[info] surface 9: done\n");
  await gate.step();
  assert.deepEqual(pi.sent, [notice(w.log, 1, 23, "[info] surface 9: done\n")]);
  const [result] = pi.fire("session_shutdown", { reason: "quit" });
  await result;
  assert.equal(MARKER_ENV in process.env, false);
  assert.equal(w.watch().timer, undefined);
  await drain(slot());
  assert.equal(spawner.calls.length, 0);
});

test("with the watcher off the report sends what it sent before", async () => {
  const w = await watched();
  process.env[MARKER_ENV] = w.log;
  const spawner = new FakeSpawner();
  const pi = runtime(await load(), spawner);
  assert.equal(w.watch().on, false);
  assert.deepEqual([...pi.handlers.keys()].sort(), [...EVENTS].sort());
  pi.fire("session_start", { reason: "startup" }, TUI);
  pi.fire("agent_start");
  const [result] = pi.fire("session_shutdown", { reason: "quit" });
  assert.ok(result instanceof Promise);
  await result;
  await drain(slot());
  const home = join(w.log, "..", "..");
  assert.deepEqual(spawner.sent(), [
    { program: "tasty", args: args("session-start", 1), stdin: ['{"session_id":"session-1","reason":"startup"}'], home },
    { program: "tasty", args: args("turn-start", 2), stdin: ["{}"], home },
    { program: "tasty", args: args("session-end", 3), stdin: ['{"reason":"quit"}'], home },
  ]);
  assert.equal(w.watch().owner, undefined);
  assert.equal(w.watch().releases, 0);
  assert.equal(process.env[MARKER_ENV], w.log);
  assert.equal(pi.attempts, 0);
});

for (const [kind, reuse] of [["/reload", false], ["/new", true]] as const) {
  test(`after ${kind} the next runtime goes on from the same cursor and the old one sends nothing`, async () => {
    const w = await watched();
    const spawner = new FakeSpawner();
    const factory = await load();
    const old = runtime(factory, spawner);
    const gate = w.gate();
    old.fire("session_start", { reason: "startup" }, TUI);
    await gate.step();
    appendFileSync(w.log, "[info] one\n");
    await gate.step();
    old.fire("session_shutdown", { reason: kind.slice(1) });
    assert.equal(MARKER_ENV in process.env, false);
    assert.equal(w.watch().owner, undefined);
    await gate.step();
    appendFileSync(w.log, "[info] two\n");
    const fresh = runtime(reuse ? factory : await loadFresh(), spawner);
    fresh.fire("session_start", { reason: kind.slice(1) }, TUI);
    assert.equal(process.env[MARKER_ENV], w.log);
    await gate.step();
    assert.deepEqual(old.sent, [notice(w.log, 1, 11, "[info] one\n")]);
    assert.deepEqual(fresh.sent, [notice(w.log, 2, 22, "[info] two\n")]);
    assert.equal(old.attempts, 1);
  });
}

test("the report slot and the watcher slot keep their own owners and release counts", async () => {
  const w = await watched();
  const spawner = new FakeSpawner();
  const pi = runtime(await load(), spawner);
  pi.fire("session_start", { reason: "startup" }, fakeCtx({ mode: "print" }));
  assert.notEqual(slot().owner, undefined);
  assert.equal(w.watch().owner, undefined);
  const [result] = pi.fire("session_shutdown", { reason: "quit" });
  await result;
  assert.equal(slot().releases, 1);
  assert.equal(w.watch().releases, 0);
  const second = runtime(await load(), spawner);
  const gate = w.gate();
  second.fire("session_start", { reason: "startup" }, TUI);
  await gate.step();
  assert.equal(slot().releases, 1);
  assert.notEqual(w.watch().owner, undefined);
  assert.equal(w.watch().armed, true);
});

test("a first read held back keeps the report order and quit still returns the report wait", async () => {
  const w = await watched();
  const spawner = new FakeSpawner();
  const pi = runtime(await load(), spawner);
  const gate = w.gate();
  const gated = w.watch().snapshotter;
  const ordAtRead: number[] = [];
  w.watch().snapshotter = (path) => {
    ordAtRead.push(slot().nextOrd);
    return gated(path);
  };
  pi.fire("session_start", { reason: "startup" }, TUI);
  assert.deepEqual(ordAtRead, [2]);
  assert.equal(slot().nextOrd, 2);
  assert.equal(gate.started, 1);
  pi.fire("agent_start");
  pi.fire("agent_settled", { aborted: false });
  const [result] = pi.fire("session_shutdown", { reason: "quit" });
  assert.ok(result instanceof Promise);
  await result;
  assert.ok(spawner.log.includes("close:4"));
  await gate.step();
  assert.equal(w.watch().armed, false);
  assert.equal(MARKER_ENV in process.env, false);
  appendFileSync(w.log, "[info] late\n");
  await pause(20);
  assert.equal(gate.started, 1);
  assert.equal(pi.attempts, 0);
  await drain(slot());
  assert.deepEqual(spawner.sent().map((c) => [c.args, c.stdin]), [
    [args("session-start", 1), ['{"session_id":"session-1","reason":"startup"}']],
    [args("turn-start", 2), ["{}"]],
    [args("settled", 3), ['{"aborted":false}']],
    [args("session-end", 4), ['{"reason":"quit"}']],
  ]);
});

test("after quit the watcher sends nothing and its timer is gone", async () => {
  const w = await watched();
  const spawner = new FakeSpawner();
  const pi = runtime(await load(), spawner);
  const gate = w.gate();
  pi.fire("session_start", { reason: "startup" }, TUI);
  await gate.step();
  await waitFor("the next read", () => gate.waiting.length === 1);
  const [result] = pi.fire("session_shutdown", { reason: "quit" });
  assert.equal(w.watch().timer, undefined);
  appendFileSync(w.log, "[info] after quit\n");
  await gate.step();
  await result;
  await pause(20);
  assert.equal(gate.waiting.length, 0);
  assert.equal(pi.attempts, 0);
});

test("a copy whose handlers never run does not keep the final copy from watching", async () => {
  const w = await watched();
  const spawner = new FakeSpawner();
  const silent = runtime(await load(), spawner);
  const final = runtime(await load(), spawner);
  const gate = w.gate();
  final.fire("session_start", { reason: "startup" }, TUI);
  await gate.step();
  appendFileSync(w.log, "[info] a\n");
  await gate.step();
  assert.deepEqual(final.sent, [notice(w.log, 1, 9, "[info] a\n")]);
  assert.equal(silent.attempts, 0);
});

test("a /reload that leaves out the owning copy goes on watching with the other copy", async () => {
  const w = await watched();
  const spawner = new FakeSpawner();
  const owner = runtime(await load(), spawner);
  const other = runtime(await load(), spawner);
  const gate = w.gate();
  owner.fire("session_start", { reason: "startup" }, TUI);
  other.fire("session_start", { reason: "startup" }, TUI);
  await gate.step();
  appendFileSync(w.log, "[info] one\n");
  await gate.step();
  owner.fire("session_shutdown", { reason: "reload" });
  other.fire("session_shutdown", { reason: "reload" });
  await gate.step();
  appendFileSync(w.log, "[info] two\n");
  const kept = runtime(await load(), spawner);
  kept.fire("session_start", { reason: "reload" }, TUI);
  await gate.step();
  assert.deepEqual(owner.sent, [notice(w.log, 1, 11, "[info] one\n")]);
  assert.deepEqual(kept.sent, [notice(w.log, 2, 22, "[info] two\n")]);
  assert.equal(other.attempts, 0);
});
