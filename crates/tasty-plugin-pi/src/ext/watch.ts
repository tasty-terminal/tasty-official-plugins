// The parent watcher: reads the notify log Tasty writes for this surface and passes new
// lines to pi as follow-up messages. State lives in one process-wide slot, apart from the
// report slot, so that the cursor survives /reload (a new module) and /new, /resume,
// /fork (a new factory call).
import { constants } from "node:fs";
import { lstat, open } from "node:fs/promises";
import { sep } from "node:path";
import { notificationText } from "./messages.ts";
import type { NotifyCursor } from "./reader.ts";
import { MAX_READ, batch, position, retention } from "./reader.ts";
import type { Env, Instance } from "./report.ts";
import { claim, isSurface, release } from "./report.ts";

// Set while a watcher reads a log, to the path of that log. A pi started below it with the
// same log does not read it a second time.
export const MARKER_ENV = "TASTY_PI_NOTIFY_MOD";
const SURFACE_ENV = "TASTY_SURFACE_ID";
const PARENT_HOME_ENV = "TASTY_PARENT_HOME";
const LOCALE_ENV = "TASTY_LOCALE";

export const POLL_MS = 500;
// The meta file holds one short line; anything larger is not one Tasty wrote.
export const META_MAX = 4096;
export const CUSTOM_TYPE = "tasty-notify";

const SLOT_KEY = Symbol.for("tasty.pi.notify");
const ABSOLUTE = /^(\/|[A-Za-z]:[\\/])/;

// Bytes of the log and the retention total of the meta file, read without a lock.
export interface Snapshot {
  bytes: Uint8Array;
  base: number;
}

export interface Notification {
  customType: string;
  content: string;
  display: boolean;
  details: { seq: number; namespace: string; end: number };
}

export interface DeliveryOptions {
  deliverAs: "followUp";
  triggerTurn: boolean;
}

export type Sender = (message: Notification, options: DeliveryOptions) => void;

export interface WatchSlot {
  on: boolean;
  path: string;
  outerMarker: string | undefined;
  locale: string | undefined;
  cursor: NotifyCursor | undefined;
  // The last snapshot read to its end, to notice a same-length replacement.
  consumed: Snapshot | undefined;
  seq: number;
  owner: Instance | undefined;
  releases: number;
  sender: Sender | undefined;
  run: number;
  armed: boolean;
  timer: ReturnType<typeof setTimeout> | undefined;
  pollMs: number;
  snapshotter: (path: string) => Promise<Snapshot | undefined>;
}

// Drops `.` components and repeated separators; `..` stays, since folding it could name
// another file when a component before it is a link.
function tidy(path: string): string {
  const parts = path.split(sep).filter((part) => part !== "" && part !== ".");
  return `${path.startsWith(sep) ? sep : ""}${parts.join(sep)}`;
}

// The log Tasty writes for `surface` under the parent home, as the writer builds it from
// the trimmed home.
export function logPath(home: string, surface: string): string {
  return tidy(`${home.trim()}${sep}notify${sep}${surface}.log`);
}

// How a snapshot opens its files. `noFollow` is the flag that keeps an open from following
// a link in the last component; a runtime without it checks the path before opening.
export interface ReadOptions {
  noFollow: number | undefined;
}

function missing(error: unknown): boolean {
  return (error as { code?: unknown }).code === "ENOENT";
}

// Reads at most `limit` bytes of a regular file through one handle. A missing file is
// undefined; a link, another kind of file, or more than `limit` bytes is an error.
async function readBounded(path: string, limit: number, options: ReadOptions): Promise<Uint8Array | undefined> {
  if (options.noFollow === undefined) {
    let info;
    try {
      info = await lstat(path);
    } catch (error) {
      if (missing(error)) return undefined;
      throw error;
    }
    if (!info.isFile()) throw new Error("notify file bounds");
  }
  let handle;
  try {
    // Opening must neither follow a link in the last component nor wait on a FIFO.
    handle = await open(path, constants.O_RDONLY | (options.noFollow ?? 0) | (constants.O_NONBLOCK ?? 0));
  } catch (error) {
    if (missing(error)) return undefined;
    throw error;
  }
  try {
    const stat = await handle.stat();
    if (!stat.isFile() || stat.size > limit) throw new Error("notify file bounds");
    // The buffer starts one byte past the size the handle reports. A file that grows after the
    // check fills it, and then it widens to one byte past the limit so the growth is still read
    // to its end or refused.
    let buffer = new Uint8Array(stat.size + 1);
    let length = 0;
    for (;;) {
      if (length === buffer.length) {
        if (buffer.length > limit) break;
        const wider = new Uint8Array(limit + 1);
        wider.set(buffer);
        buffer = wider;
      }
      const { bytesRead } = await handle.read(buffer, length, buffer.length - length, null);
      if (bytesRead === 0) break;
      length += bytesRead;
    }
    if (length > limit) throw new Error("notify file bounds");
    // A snapshot is kept between polls, so it must not hold the widened buffer.
    return length + 1 === buffer.length ? buffer.subarray(0, length) : buffer.slice(0, length);
  } finally {
    await handle.close();
  }
}

async function metaBase(path: string, options: ReadOptions): Promise<number> {
  const bytes = await readBounded(`${path}.meta`, META_MAX, options);
  return bytes === undefined ? 0 : retention(new TextDecoder().decode(bytes));
}

// The log and its retention total. A missing log is undefined. If the meta file changes
// while the log is read, the snapshot is refused and the next poll tries again.
export function snapshotWith(options: ReadOptions): (path: string) => Promise<Snapshot | undefined> {
  return async (path) => {
    const base = await metaBase(path, options);
    const bytes = await readBounded(path, MAX_READ, options);
    if (bytes === undefined) return undefined;
    if (base !== (await metaBase(path, options))) throw new Error("notify log changed");
    return { bytes, base };
  };
}

export const snapshot = snapshotWith({ noFollow: constants.O_NOFOLLOW });

// The watcher slot of this process. The first call reads the environment once.
export function watchSlotOf(env: Env = process.env): WatchSlot {
  const store = globalThis as unknown as Record<symbol, WatchSlot | undefined>;
  const found = store[SLOT_KEY];
  if (found !== undefined) return found;
  const surface = env[SURFACE_ENV];
  const home = (env[PARENT_HOME_ENV] ?? "").trim();
  const path = isSurface(surface) && ABSOLUTE.test(home) ? logPath(home, String(surface)) : "";
  const outerMarker = env[MARKER_ENV];
  const slot: WatchSlot = {
    on: path !== "" && (outerMarker === undefined || tidy(outerMarker) !== path),
    path,
    outerMarker,
    locale: env[LOCALE_ENV],
    cursor: undefined,
    consumed: undefined,
    seq: 0,
    owner: undefined,
    releases: 0,
    sender: undefined,
    run: 0,
    armed: false,
    timer: undefined,
    pollMs: POLL_MS,
    snapshotter: snapshot,
  };
  store[SLOT_KEY] = slot;
  return slot;
}

// Whether a result that `run` started may still change the slot.
function live(slot: WatchSlot, self: Instance, run: number): boolean {
  return !self.closed && slot.owner === self && slot.run === run;
}

// Handles session_start of one instance: in an interactive or RPC session the owner arms
// the watcher, sending through this instance's pi. Never throws.
export function startWatch(slot: WatchSlot, self: Instance, send: Sender, mode: () => unknown): void {
  let current: unknown;
  try {
    current = mode();
  } catch {
    return;
  }
  if (current !== "tui" && current !== "rpc") return;
  if (!claim(slot, self) || slot.armed) return;
  slot.sender = send;
  slot.run += 1;
  void arm(slot, self, slot.run);
}

async function arm(slot: WatchSlot, self: Instance, run: number): Promise<void> {
  if (slot.cursor === undefined) {
    let initial: Snapshot | undefined;
    try {
      initial = await slot.snapshotter(slot.path);
    } catch {
      // Arming at a later end of file would skip lines written while pi started.
      return;
    }
    if (!live(slot, self, run)) return;
    slot.cursor = {
      namespace: slot.path,
      next: initial === undefined ? 0 : initial.base + initial.bytes.length,
      retention: initial?.base ?? 0,
      missing: initial === undefined,
    };
    slot.consumed = initial;
  }
  if (!live(slot, self, run)) return;
  slot.armed = true;
  process.env[MARKER_ENV] = slot.path;
  schedule(slot, self, run);
}

function schedule(slot: WatchSlot, self: Instance, run: number): void {
  const timer = setTimeout(() => {
    void poll(slot, self, run);
  }, slot.pollMs);
  timer.unref();
  slot.timer = timer;
}

async function poll(slot: WatchSlot, self: Instance, run: number): Promise<void> {
  try {
    const current = await slot.snapshotter(slot.path);
    if (!live(slot, self, run)) return;
    deliver(slot, current);
  } catch {
    // A failed read or a refused send keeps the cursor; the next poll tries again.
  } finally {
    if (live(slot, self, run)) schedule(slot, self, run);
  }
}

// Sends the complete lines after the cursor as one message, then moves the cursor. If the
// sender throws, nothing moves.
function deliver(slot: WatchSlot, current: Snapshot | undefined): void {
  const cursor = slot.cursor as NotifyCursor;
  if (current === undefined) {
    slot.consumed = undefined;
    slot.cursor = { ...cursor, next: 0, retention: 0, missing: true };
    return;
  }
  const consumed = slot.consumed;
  const replaced =
    consumed !== undefined &&
    consumed.base === current.base &&
    consumed.bytes.length === current.bytes.length &&
    consumed.bytes.some((byte, i) => byte !== current.bytes[i]);
  const start = replaced ? 0 : position(cursor, current.base, current.bytes.length);
  const part = batch(current.bytes, start);
  const next = current.base + part.end;
  if (part.end > start) {
    const seq = slot.seq + 1;
    const send = slot.sender as Sender;
    send(
      {
        customType: CUSTOM_TYPE,
        content: notificationText(slot.locale, part.text),
        display: true,
        details: { seq, namespace: slot.path, end: next },
      },
      { deliverAs: "followUp", triggerTurn: true },
    );
    slot.seq = seq;
  }
  slot.cursor = { namespace: slot.path, next, retention: current.base, missing: false };
  slot.consumed = part.end === current.bytes.length ? current : undefined;
}

// Handles session_shutdown of one instance. Every instance closes; the owner stops polling,
// puts back the marker the process had before and gives the slot back. Never throws.
export function stopWatch(slot: WatchSlot, self: Instance): void {
  if (self.closed) return;
  self.closed = true;
  if (slot.owner !== self) return;
  slot.run += 1;
  if (slot.timer !== undefined) clearTimeout(slot.timer);
  slot.timer = undefined;
  slot.sender = undefined;
  slot.armed = false;
  if (process.env[MARKER_ENV] === slot.path) {
    if (slot.outerMarker === undefined) delete process.env[MARKER_ENV];
    else process.env[MARKER_ENV] = slot.outerMarker;
  }
  release(slot, self);
}
