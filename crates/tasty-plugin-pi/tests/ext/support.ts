// Helpers shared by the extension tests: a fresh slot, a fake child process and spawner,
// a fake pi, and waiting on a condition.
import { EventEmitter } from "node:events";
import type { ChildLike, Env, Slot } from "../../src/ext/report.ts";

export const GEN = "0123456789abcdef";
export const SURFACE = "42";
const SLOT_KEY = Symbol.for("tasty.pi.report");
const ENV_NAMES = ["TASTY_PI_GEN", "TASTY_SURFACE_ID", "TASTY_PARENT_HOME", "TASTY_HOME", "PATH"];

export function dropSlot(): void {
  delete (globalThis as unknown as Record<symbol, unknown>)[SLOT_KEY];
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

// Records the handlers an extension factory registers and calls them like pi does.
export class FakePi {
  handlers = new Map<string, Handler[]>();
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
}

export function fakeCtx(options: CtxOptions = {}): unknown {
  return {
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
