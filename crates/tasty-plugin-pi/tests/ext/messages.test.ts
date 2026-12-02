// The headings of the parent watcher in each built-in language and the text of one
// notification. One heading assertion per language and line: a plugin-guards test reads them.
import assert from "node:assert/strict";
import { test } from "node:test";
import { QUEUE_TAG, heading, headingFor, isQueueLine, notificationText, queueHeading } from "../../src/ext/messages.ts";

const EN = "Tasty child status notifications (status changes are not proof of task success; inspect the results):";
const EN_QUEUE =
  "Tasty message queue notifications (messages are waiting in this surface's queue; read them with tasty read queue):";

test("the status heading has four translations", () => {
  assert.equal(heading("en"), EN);
  assert.equal(heading("ko"), "Tasty 자식 상태 알림 (상태 변화는 작업 성공의 증거가 아닙니다. 결과를 확인하세요):");
  assert.equal(heading("ja"), "Tasty 子セッションの状態通知（状態の変化は作業成功の証拠ではありません。結果を確認してください）:");
  assert.equal(heading("zh-Hans"), "Tasty 子会话状态通知（状态变化不能证明任务成功；检查结果）：");
});

test("the queue heading has four translations", () => {
  assert.equal(queueHeading("en"), EN_QUEUE);
  assert.equal(queueHeading("ko"), "Tasty 메시지 큐 알림 (이 surface의 큐에 메시지가 기다리고 있습니다. tasty read queue로 읽으세요):");
  assert.equal(queueHeading("ja"), "Tasty メッセージキュー通知（この surface のキューにメッセージが届いています。tasty read queue で読んでください）:");
  assert.equal(queueHeading("zh-Hans"), "Tasty 消息队列通知（此 surface 的队列中有待读消息；用 tasty read queue 读取）：");
});

test("an unknown, missing or inherited language name takes English", () => {
  for (const locale of [undefined, "", "unknown", "EN", "zh", "constructor", "toString", "__proto__", "hasOwnProperty"]) {
    assert.equal(heading(locale), EN, String(locale));
    assert.equal(queueHeading(locale), EN_QUEUE, String(locale));
  }
});

test("queue lines take the queue heading and state lines the status heading", () => {
  assert.equal(QUEUE_TAG, "[queue] ");
  assert.equal(notificationText("en", "[queue] surface 7: 1 queued message\n"), `${EN_QUEUE}\n[queue] surface 7: 1 queued message\n`);
  assert.equal(notificationText("en", "[info] surface 9: state changed\n"), `${EN}\n[info] surface 9: state changed\n`);
  const ko = "[info] surface 9: state changed\n";
  assert.equal(notificationText("ko", ko), `${heading("ko")}\n${ko}`);
  const mixed = "[info] surface 9: state changed\n[queue] surface 7: 2 queued messages\n[error] surface 9: x\n";
  assert.equal(notificationText("ja", mixed), `${heading("ja")}\n${queueHeading("ja")}\n${mixed}`);
});

test("unknown tags, untagged lines and look-alikes keep the status heading", () => {
  for (const line of ["[foo] x\n", "child one\n", "[Queue] x\n", "[queue]x\n", " [queue] x\n", "x [queue] y\n", "[warning] x\n"]) {
    assert.equal(notificationText("en", line), `${EN}\n${line}`, line);
    assert.equal(isQueueLine(line.replace(/\n$/, "")), false, line);
  }
});

test("CRLF, empty lines and a missing final newline", () => {
  assert.equal(notificationText("en", "[queue] surface 7: 1\r\n"), `${EN_QUEUE}\n[queue] surface 7: 1\r\n`);
  for (const body of ["[queue] x\n\n", "\n[queue] x\n", "[queue] x\r\n\r\n"]) {
    assert.equal(notificationText("en", body), `${EN}\n${EN_QUEUE}\n${body}`, JSON.stringify(body));
  }
  assert.equal(notificationText("en", "[queue] x"), `${EN_QUEUE}\n[queue] x`);
  assert.equal(headingFor("en", "[info] a\n[queue] b"), `${EN}\n${EN_QUEUE}`);
});

test("the text carries no delivery marker", () => {
  const text = notificationText("en", "[info] surface 9: done\n");
  assert.equal(text, `${EN}\n[info] surface 9: done\n`);
  assert.equal(text.includes("[[tasty-notify"), false);
});
