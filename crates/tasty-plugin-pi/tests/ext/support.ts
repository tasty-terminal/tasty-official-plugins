// Helpers shared by the extension tests: fresh slots, a fake child process and spawner,
// a fake pi, a test folder, a gate for the watcher's reads, and waiting on a condition.
import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { isAbsolute, join } from "node:path";
import { heading } from "../../src/ext/messages.ts";
import type { ChildLike, Env, Slot } from "../../src/ext/report.ts";
import type { Snapshot, WatchSlot } from "../../src/ext/watch.ts";
import { snapshot } from "../../src/ext/watch.ts";

export const GEN = "0123456789abcdef";
export const SURFACE = "42";
const SLOT_KEY = Symbol.for("tasty.pi.report");
const WATCH_KEY = Symbol.for("tasty.pi.notify");
const ENV_NAMES = [
  "TASTY_PI_GEN",
  "TASTY_SURFACE_ID",
  "TASTY_PARENT_HOME",
  "TASTY_HOME",
  "PATH",
  "TASTY_LOCALE",
  "TASTY_PI_NOTIFY_MOD",
];

// Drops the report slot and the watcher slot. The watcher's timer stops and a read still
// under way can no longer change anything.
export function dropSlot(): void {
  const store = globalThis as unknown as Record<symbol, unknown>;
  delete store[SLOT_KEY];
  const watch = store[WATCH_KEY] as WatchSlot | undefined;
  if (watch !== undefined) {
    if (watch.timer !== undefined) clearTimeout(watch.timer);
    watch.timer = undefined;
    watch.run += 1;
    watch.owner = undefined;
  }
  delete store[WATCH_KEY];
}

export function storedWatchSlot(): WatchSlot | undefined {
  return (globalThis as unknown as Record<symbol, WatchSlot | undefined>)[WATCH_KEY];
}

// A folder of its own under the temp dir. The temp dir must be absolute before anything is
// made, and the returned function removes only this folder.
export async function testDir(prefix: string): Promise<{ dir: string; remove: () => Promise<void> }> {
  const base = tmpdir();
  assert.ok(isAbsolute(base), `the temp dir must be an absolute path: ${base}`);
  const dir = await mkdtemp(join(base, prefix));
  return { dir, remove: () => rm(dir, { recursive: true, force: true }) };
}

export function storedSlot(): Slot | undefined {
  return (globalThis as unknown as Record<symbol, Slot | undefined>)[SLOT_KEY];
}

// Sets the given variables in process.env (undefined removes one) and returns a function
// that puts back the earlier values and drops the slot.
export function useEnv(vars: Record<string, string | undefined>): () => void {
  const saved = new Map<string, string | undefined>();
  for (const name of new Set([...ENV_NAMES, ...Object.keys(vars)])) saved.set(name, process.env[name]);
  for (const [name, value] of Object.entries(vars)) {
    if (value === undefined) delete process.env[name];
    else process.env[name] = value;
  }
  dropSlot();
  return () => {
    for (const [name, value] of saved) {
      if (value === undefined) delete process.env[name];
      else process.env[name] = value;
    }
    dropSlot();
  };
}

export class FakeStdin extends EventEmitter {
  written: string[] = [];
  ended = 0;
  end(chunk: string): void {
    this.written.push(chunk);
    this.ended += 1;
  }
}

export class FakeChild extends EventEmitter {
  pid: number | undefined = 1;
  stdin = new FakeStdin();
  kills: string[] = [];
  closed = false;
  onKill: (() => void) | undefined = undefined;
  kill(signal?: string): boolean {
    this.kills.push(String(signal));
    this.onKill?.();
    return true;
  }
  close(code: number | null): void {
    this.closed = true;
    this.emit("close", code);
  }
}

export interface Call {
  program: string;
  args: string[];
  home: string | undefined;
  child: FakeChild;
}

// A spawner that records every call and an event log of spawn, kill and close. `behave`
// decides what each child does; by default it closes with 0 on the next turn.
export class FakeSpawner {
  calls: Call[] = [];
  log: string[] = [];
  running = 0;
  maxRunning = 0;
  behave: (child: FakeChild, call: Call) => void = (child) => {
    setImmediate(() => child.close(0));
  };

  spawner = (program: string, args: string[], env: Env): ChildLike => {
    const child = new FakeChild();
    const call: Call = { program, args, home: env.TASTY_HOME, child };
    const ord = args[args.indexOf("--ord") + 1];
    this.calls.push(call);
    this.running += 1;
    this.maxRunning = Math.max(this.maxRunning, this.running);
    this.log.push(`spawn:${ord}`);
    const kill = child.kill.bind(child);
    child.kill = (signal?: string): boolean => {
      this.log.push(`kill:${ord}`);
      return kill(signal);
    };
    child.on("close", () => {
      this.running -= 1;
      this.log.push(`close:${ord}`);
    });
    this.behave(child, call);
    return child;
  };

  // argv and stdin of every call, in call order.
  sent(): { program: string; args: string[]; stdin: string[]; home: string | undefined }[] {
    return this.calls.map((c) => ({ program: c.program, args: c.args, stdin: c.child.stdin.written, home: c.home }));
  }
}

export function args(event: string, ord: number): string[] {
  return ["pi", "hook", event, "--surface", SURFACE, "--gen", GEN, "--ord", String(ord)];
}

export function outcomes(slot: Slot): number {
  const c = slot.counts;
  return c.exitOk + c.exitFailures + c.spawnErrors + c.timeouts + c.discarded;
}

// Waits until the queue has no more work queued after the current tail.
export async function drain(slot: Slot): Promise<void> {
  let tail: Promise<void>;
  do {
    tail = slot.tail;
    await tail;
  } while (tail !== slot.tail);
}

export async function waitFor(what: string, test: () => boolean, ms = 10_000): Promise<void> {
  const until = Date.now() + ms;
  while (!test()) {
    if (Date.now() > until) throw new Error(`timed out waiting for ${what}`);
    await new Promise((resolve) => setTimeout(resolve, 2));
  }
}

export function pause(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

type Handler = (event: unknown, ctx: unknown) => unknown;

export interface Sent {
  message: unknown;
  options: unknown;
}

// Records the handlers an extension factory registers and calls them like pi does, and
// every message sent through it. `refuse` makes sendMessage throw, as a pi runtime does
// after it was replaced.
export class FakePi {
  handlers = new Map<string, Handler[]>();
  sent: Sent[] = [];
  attempts = 0;
  refuse: Error | undefined = undefined;
  registerFlag(): void {}
  getFlag(): undefined {
    return undefined;
  }
  sendMessage(message: unknown, options: unknown): void {
    this.attempts += 1;
    if (this.refuse !== undefined) throw this.refuse;
    this.sent.push({ message: structuredClone(message), options: structuredClone(options) });
  }
  on(name: string, handler: Handler): () => void {
    const list = this.handlers.get(name) ?? [];
    list.push(handler);
    this.handlers.set(name, list);
    return () => {};
  }
  fire(name: string, event: Record<string, unknown> = {}, ctx: unknown = fakeCtx()): unknown[] {
    return (this.handlers.get(name) ?? []).map((handler) => handler({ type: name, ...event }, ctx));
  }
}

export interface CtxOptions {
  sessionId?: string;
  idle?: boolean;
  throwSession?: boolean;
  throwIdle?: boolean;
  mode?: string;
}

export function fakeCtx(options: CtxOptions = {}): unknown {
  return {
    ...(options.mode === undefined ? {} : { mode: options.mode }),
    sessionManager: {
      getSessionId(): string {
        if (options.throwSession) throw new Error("stale ctx");
        return options.sessionId ?? "session-1";
      },
    },
    isIdle(): boolean {
      if (options.throwIdle) throw new Error("stale ctx");
      return options.idle ?? true;
    },
  };
}

// Holds every read of the watcher until the test lets one go, so every change to the log
// falls between two known reads.
export class Gate {
  waiting: (() => void)[] = [];
  started = 0;
  finished = 0;
  constructor(slot: WatchSlot, read: (path: string) => Promise<Snapshot | undefined> = snapshot) {
    slot.snapshotter = async (path: string): Promise<Snapshot | undefined> => {
      this.started += 1;
      await new Promise<void>((resolve) => this.waiting.push(resolve));
      try {
        return await read(path);
      } finally {
        this.finished += 1;
      }
    };
  }

  // Lets the read at `index` of the waiting ones go and waits until the watcher has used it.
  async step(index = 0): Promise<void> {
    await waitFor("a waiting read", () => this.waiting.length > index, 5_000);
    const target = this.finished + 1;
    const [go] = this.waiting.splice(index, 1);
    go();
    await waitFor("the read to end", () => this.finished >= target, 5_000);
    await pause(5);
  }
}

// The message and options the watcher sends for `body`.
export function notice(namespace: string, seq: number, end: number, body: string, head = heading(undefined)): Sent {
  return {
    message: { customType: "tasty-notify", content: `${head}\n${body}`, display: true, details: { seq, namespace, end } },
    options: { deliverAs: "followUp", triggerTurn: true },
  };
}
