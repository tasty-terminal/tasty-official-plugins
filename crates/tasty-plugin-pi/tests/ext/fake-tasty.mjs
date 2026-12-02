// A stand-in for the tasty CLI. It appends one JSON line when it starts and one when it
// ends to the file in FAKE_TASTY_LOG. FAKE_TASTY_PLAN maps an order number to what the run
// does: ok, exit1, exit2, slow:<ms>, hang, nostdin-0, nostdin-1, reply-ignored,
// reply-failures.
import { appendFileSync, readFileSync } from "node:fs";

const log = process.env.FAKE_TASTY_LOG;
if (!log) process.exit(97);
const args = process.argv.slice(2);
const ord = args[args.indexOf("--ord") + 1];
const plan = JSON.parse(process.env.FAKE_TASTY_PLAN ?? "{}");
const mode = plan[ord] ?? "ok";
const home = process.env.TASTY_HOME ?? null;

function write(record) {
  appendFileSync(log, `${JSON.stringify(record)}\n`);
}

// Earlier runs of this log whose process is still alive.
function aliveBefore() {
  let text = "";
  try {
    text = readFileSync(log, "utf8");
  } catch {
    return [];
  }
  return text
    .split("\n")
    .filter((line) => line !== "")
    .map((line) => JSON.parse(line))
    .filter((r) => r.phase === "start")
    .map((r) => r.pid)
    .filter((pid) => {
      try {
        process.kill(pid, 0);
        return true;
      } catch {
        return false;
      }
    });
}

write({ phase: "start", args, home, pid: process.pid, alive: aliveBefore() });

if (mode === "nostdin-0") process.exit(0);
if (mode === "nostdin-1") process.exit(1);
if (mode === "hang") {
  setInterval(() => {}, 1_000);
} else {
  let stdin = "";
  process.stdin.setEncoding("utf8");
  for await (const chunk of process.stdin) stdin += chunk;
  if (mode.startsWith("slow:")) await new Promise((resolve) => setTimeout(resolve, Number(mode.slice(5))));
  write({ phase: "end", args, stdin, home });
  if (mode === "reply-ignored") process.stdout.write('{"ignored":"stale_order","host_call_failures":0}\n');
  if (mode === "reply-failures") process.stdout.write('{"event":"settled","host_call_failures":2}\n');
  process.exitCode = mode === "exit1" ? 1 : mode === "exit2" ? 2 : 0;
}
