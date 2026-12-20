// Sends pi state reports to `tasty pi hook`, one CLI run at a time, in the order the
// handlers ran. State lives in one process-wide slot so that it survives /reload (a new
// module) and /new, /resume, /fork (a new factory call).
import { spawn } from "node:child_process";

export const GENERATION_ENV = "TASTY_PI_GEN";
const SURFACE_ENV = "TASTY_SURFACE_ID";
const PARENT_HOME_ENV = "TASTY_PARENT_HOME";

// pi event -> hook event. One entry per line: a crate test reads this block.
export const HOOK_EVENTS = {
  session_start: "session-start",
  agent_start: "turn-start",
  ui_prompt_start: "input-wait",
  ui_prompt_end: "input-done",
  agent_settled: "settled",
  session_shutdown: "session-end",
};

// Standard input keys. One entry per line: a crate test reads this block.
export const STDIN_KEYS = {
  session: "session_id",
  reason: "reason",
  aborted: "aborted",
  running: "running",
  taskPrompt: "task_prompt",
  finalAnswer: "final_answer",
  turnError: "turn_error",
};

export const REPORT_TIMEOUT_MS = 5_000;
export const QUIT_DEADLINE_MS = 10_000;

const SLOT_KEY = Symbol.for("tasty.pi.report");

type Outcome = "exitOk" | "exitFailures" | "spawnErrors" | "timeouts" | "discarded";

export interface Counts {
  exitOk: number;
  exitFailures: number;
  spawnErrors: number;
  timeouts: number;
  discarded: number;
  dropped: number;
  stdinErrors: number;
}

export interface ChildLike {
  pid?: number;
  stdin: {
    on(event: "error", listener: (error: Error) => void): unknown;
    end(chunk: string): unknown;
  } | null;
  on(event: "error", listener: (error: Error) => void): unknown;
  on(event: "close", listener: (code: number | null) => void): unknown;
  kill(signal?: string): boolean;
}

export type Env = Record<string, string | undefined>;
export type Spawner = (program: string, args: string[], env: Env) => ChildLike;

// One factory call. A closed instance never reports again. `epoch` is the slot's release
// count when the factory ran: copies of a runtime made before its owner shut down keep an
// older one.
export interface Instance {
  closed: boolean;
  epoch: number;
}

interface Job {
  args: string[];
  stdin: string;
  outcome: Outcome | undefined;
  child: ChildLike | undefined;
  stdinError: boolean;
}

export interface Slot {
  on: boolean;
  surface: string;
  gen: string;
  parentHome: string;
  nextOrd: number;
  tail: Promise<void>;
  open: boolean;
  jobs: Set<Job>;
  counts: Counts;
  owner: Instance | undefined;
  releases: number;
  spawner: Spawner;
  reportTimeoutMs: number;
  quitDeadlineMs: number;
}

export function isSurface(value: string | undefined): boolean {
  return value !== undefined && /^(0|[1-9][0-9]{0,9})$/.test(value) && Number(value) <= 4_294_967_295;
}

export function isGeneration(value: string | undefined): boolean {
  return value !== undefined && /^[0-9a-f]{16}$/.test(value);
}

function spawnCli(program: string, args: string[], env: Env): ChildLike {
  return spawn(program, args, { stdio: ["pipe", "ignore", "ignore"], env, windowsHide: true });
}

// The slot of this process. The first call reads the environment once and removes the
// generation variable, whatever its value, so that commands pi runs later do not see it.
export function slotOf(env: Env = process.env): Slot {
  const store = globalThis as unknown as Record<symbol, Slot | undefined>;
  const found = store[SLOT_KEY];
  if (found !== undefined) return found;
  const gen = env[GENERATION_ENV];
  delete env[GENERATION_ENV];
  const surface = env[SURFACE_ENV];
  const on = isSurface(surface) && isGeneration(gen);
  const slot: Slot = {
    on,
    surface: on ? String(surface) : "",
    gen: on ? String(gen) : "",
    parentHome: env[PARENT_HOME_ENV] ?? "",
    nextOrd: 1,
    tail: Promise.resolve(),
    open: true,
    jobs: new Set(),
    counts: {
      exitOk: 0,
      exitFailures: 0,
      spawnErrors: 0,
      timeouts: 0,
      discarded: 0,
      dropped: 0,
      stdinErrors: 0,
    },
    owner: undefined,
    releases: 0,
    spawner: spawnCli,
    reportTimeoutMs: REPORT_TIMEOUT_MS,
    quitDeadlineMs: QUIT_DEADLINE_MS,
  };
  store[SLOT_KEY] = slot;
  return slot;
}

export function hookArgs(slot: Slot, event: string, ord: number): string[] {
  return ["pi", "hook", event, "--surface", slot.surface, "--gen", slot.gen, "--ord", String(ord)];
}

// The part of a process-wide slot that the ownership rule reads: the report slot and the
// parent watcher slot each have one.
export interface Owned {
  on: boolean;
  owner: Instance | undefined;
  releases: number;
}

// Whether this instance may act for the slot now. When no instance owns the slot, the first
// open instance whose handler runs takes it, if it was made after the last release: copies
// of a runtime whose owner has shut down never take the slot back. A closed instance never
// does.
export function claim(slot: Owned, self: Instance): boolean {
  if (!slot.on || self.closed) return false;
  if (slot.owner === undefined && self.epoch === slot.releases) slot.owner = self;
  return slot.owner === self;
}

// Gives the slot back if this instance owns it, and counts the release. Returns whether it
// did.
export function release(slot: Owned, self: Instance): boolean {
  if (slot.owner !== self) return false;
  slot.owner = undefined;
  slot.releases += 1;
  return true;
}

// Queues one report. `fields` builds the standard input object; if it throws, the report
// is dropped before it takes an order number. Never throws.
export function send(slot: Slot, self: Instance, event: string, fields: () => Record<string, unknown>): void {
  if (!claim(slot, self)) return;
  let stdin: string;
  try {
    stdin = JSON.stringify(fields());
  } catch {
    slot.counts.dropped += 1;
    return;
  }
  if (slot.nextOrd > Number.MAX_SAFE_INTEGER) {
    slot.counts.dropped += 1;
    return;
  }
  const ord = slot.nextOrd;
  slot.nextOrd += 1;
  enqueue(slot, hookArgs(slot, event, ord), stdin);
}

// Handles session_shutdown of one instance. Every instance closes; only the owner queues
// session-end and then gives the slot back. Shutdown can take the slot like any other
// handler, so a runtime whose first handler is session_shutdown still reports its end.
// For quit the owner returns a promise that settles when the queue is empty or at the
// quit deadline, whichever comes first.
export function shutdown(slot: Slot, self: Instance, reason: string): Promise<void> | undefined {
  if (self.closed) return undefined;
  const owner = claim(slot, self);
  if (owner) send(slot, self, HOOK_EVENTS.session_shutdown, () => ({ [STDIN_KEYS.reason]: reason }));
  self.closed = true;
  if (owner) release(slot, self);
  return owner && reason === "quit" ? quitWait(slot) : undefined;
}

function quitWait(slot: Slot): Promise<void> {
  const drained = slot.tail;
  return new Promise((resolve) => {
    const timer = setTimeout(() => {
      closeGate(slot);
      resolve();
    }, slot.quitDeadlineMs);
    void drained.then(() => {
      clearTimeout(timer);
      resolve();
    });
  });
}

// After the quit deadline no report starts a CLI run. A running one is killed and counted
// as a timeout once; one that has not started is discarded.
function closeGate(slot: Slot): void {
  slot.open = false;
  for (const job of [...slot.jobs]) {
    if (job.child === undefined) settle(slot, job, "discarded");
    else expire(slot, job);
  }
}

function enqueue(slot: Slot, args: string[], stdin: string): void {
  const job: Job = { args, stdin, outcome: undefined, child: undefined, stdinError: false };
  if (!slot.open) {
    settle(slot, job, "discarded");
    return;
  }
  slot.jobs.add(job);
  slot.tail = slot.tail.then(() => runOnce(slot, job));
}

// Each report gets exactly one outcome, the first one known.
function settle(slot: Slot, job: Job, outcome: Outcome): boolean {
  if (job.outcome !== undefined) return false;
  job.outcome = outcome;
  slot.counts[outcome] += 1;
  return true;
}

function expire(slot: Slot, job: Job): void {
  if (!settle(slot, job, "timeouts")) return;
  try {
    job.child?.kill("SIGKILL");
  } catch {
    // The close event still decides when the next run may start.
  }
}

function markStdinError(slot: Slot, job: Job): void {
  if (job.stdinError) return;
  job.stdinError = true;
  slot.counts.stdinErrors += 1;
}

function childEnv(slot: Slot): Env {
  return { ...process.env, TASTY_HOME: slot.parentHome };
}

// Runs one report and resolves once its process has closed, so that at most one CLI runs at
// a time. Never rejects.
function runOnce(slot: Slot, job: Job): Promise<void> {
  return new Promise((resolve) => {
    if (job.outcome !== undefined) {
      slot.jobs.delete(job);
      resolve();
      return;
    }
    let timer: ReturnType<typeof setTimeout> | undefined;
    let finished = false;
    const finish = (): void => {
      if (finished) return;
      finished = true;
      if (timer !== undefined) clearTimeout(timer);
      slot.jobs.delete(job);
      resolve();
    };
    let child: ChildLike;
    try {
      child = slot.spawner("tasty", job.args, childEnv(slot));
    } catch {
      settle(slot, job, "spawnErrors");
      finish();
      return;
    }
    job.child = child;
    child.on("error", () => {
      settle(slot, job, "spawnErrors");
      if (child.pid === undefined) finish();
    });
    child.on("close", (code) => {
      settle(slot, job, code === 0 ? "exitOk" : "exitFailures");
      finish();
    });
    timer = setTimeout(() => expire(slot, job), slot.reportTimeoutMs);
    const input = child.stdin;
    if (input !== null) {
      input.on("error", () => markStdinError(slot, job));
      try {
        input.end(job.stdin);
      } catch {
        markStdinError(slot, job);
      }
    }
  });
}
