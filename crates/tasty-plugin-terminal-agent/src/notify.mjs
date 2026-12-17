// One reader per parent terminal. Tasty stores byte offsets across log rotation
// in a companion .meta file. A new process starts at the current end of file.
import { constants } from "node:fs";
import { lstat, open } from "node:fs/promises";
import { isAbsolute, join } from "node:path";

const LIMIT = 1024 * 1024;
const BATCH = 16 * 1024;
const marker = "TASTY_TERMINAL_NOTIFY";
const headings = {
  en: ["Tasty child status notifications (status changes are not proof of task success; inspect the results):",
    "Tasty message queue notifications (messages are waiting in this surface's queue; read them with tasty read queue):"],
  ko: ["Tasty 자식 상태 알림 (상태 변화는 작업 성공의 증거가 아닙니다. 결과를 확인하세요):",
    "Tasty 메시지 큐 알림 (이 surface의 큐에 메시지가 기다리고 있습니다. tasty read queue로 읽으세요):"],
  ja: ["Tasty 子セッションの状態通知（状態の変化は作業成功の証拠ではありません。結果を確認してください）:",
    "Tasty メッセージキュー通知（この surface のキューにメッセージが届いています。tasty read queue で読んでください）:"],
  "zh-Hans": ["Tasty 子会话状态通知（状态变化不能证明任务成功；检查结果）：",
    "Tasty 消息队列通知（此 surface 的队列中有待读消息；用 tasty read queue 读取）："],
};

function notification(locale, text) {
  const [status, queue] = Object.hasOwn(headings, locale) ? headings[locale] : headings.en;
  const lines = text.slice(0, -1).split("\n");
  const count = lines.filter(line => line.startsWith("[queue] ")).length;
  return [count < lines.length && status, count && queue, text].filter(Boolean).join("\n");
}

async function read(path, limit) {
  let file;
  try {
    if (!constants.O_NOFOLLOW && !(await lstat(path)).isFile()) throw new Error("Not a regular file");
    file = await open(path, constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0));
    const stat = await file.stat();
    if (!stat.isFile() || stat.size > limit) throw new Error("Invalid notify file");
    // A concurrent append beyond this snapshot belongs to the next poll.
    const bytes = Buffer.alloc(stat.size);
    let offset = 0;
    while (offset < bytes.length) {
      const { bytesRead } = await file.read(bytes, offset, bytes.length - offset, offset);
      if (!bytesRead) throw new Error("Notify file changed");
      offset += bytesRead;
    }
    return bytes;
  } catch (error) {
    if (error.code !== "ENOENT") throw error;
  } finally {
    await file?.close();
  }
}

async function retention(path) {
  const meta = await read(path + ".meta", 4096);
  const base = Number(/^retention_start=(\d+)\s*$/m.exec(meta?.toString() ?? "")?.[1] ?? 0);
  if (!Number.isSafeInteger(base)) throw new Error("Invalid notify offset");
  return base;
}

async function snapshot(path) {
  const base = await retention(path);
  const bytes = await read(path, LIMIT);
  if (!bytes) return { base: 0, bytes: Buffer.alloc(0) };
  if (base !== await retention(path)) throw new Error("Notify log rotated");
  return { base, bytes };
}

// Only advance after the adapter accepts the message. A busy adapter can
// decline by returning false. Never overlap reads or in-flight submissions.
export async function watchNotifications(send, { env = process.env, interval = 500 } = {}) {
  const home = env.TASTY_PARENT_HOME?.trim();
  const surface = env.TASTY_SURFACE_ID;
  if (!home || !isAbsolute(home) || !/^\d+$/.test(surface)) return () => {};
  const path = join(home, "notify", surface + ".log");
  const outer = env[marker];
  if (outer === path) return () => {};
  env[marker] = path;
  let closed = false;
  let timer;
  let previous;
  let next;
  let sequence = 0;
  async function poll() {
    try {
      const current = await snapshot(path);
      if (closed) return;
      const { base, bytes } = current;
      if (!previous) {
        previous = current;
        next = base + bytes.length;
        return;
      }
      let offset = next - base;
      if (offset < 0 || offset > bytes.length || base < previous.base ||
          (base === previous.base && previous.bytes.length === bytes.length &&
           !previous.bytes.equals(bytes))) offset = 0;
      const tail = bytes.subarray(offset);
      let size = tail.subarray(0, BATCH).lastIndexOf(10) + 1;
      if (!size) size = tail.indexOf(10) + 1;
      if (size) {
        const content = notification(env.TASTY_LOCALE, tail.toString("utf8", 0, size));
        if (await send(content, sequence + 1) === false) return;
        sequence++;
      }
      next = base + offset + size;
      previous = current;
    } catch {
      // A partial rotation or a failed submission keeps the last accepted cursor.
    } finally {
      if (!closed) {
        timer = setTimeout(poll, interval);
        timer.unref?.();
      }
    }
  }
  await poll();
  return () => {
    if (closed) return;
    closed = true;
    clearTimeout(timer);
    if (env[marker] === path) {
      if (outer === undefined) delete env[marker];
      else env[marker] = outer;
    }
  };
}
