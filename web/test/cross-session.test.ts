// Two texts that arrive on the user side without the user having written them.
import assert from "node:assert/strict";
import test from "node:test";
import { crossSessionOf, droppenNoticeOf, receiptEventOf, sessionTargetOf, statusReceiptFacts, statusReceiptOf } from "../src/features/sessions/cross-session.js";

const ENVELOPE =
  '<cross-session-message from="uds:/tmp/droppen-ff.sock" from-name="droppen-ff" from-mode="prompting">';

test("a cross-session envelope yields the sender and the words", () => {
  const cross = crossSessionOf(`${ENVELOPE}\n\nThe cursor argument is agreed.\n</cross-session-message>`);
  assert.deepEqual(cross, { from: "droppen-ff", ref: "uds:/tmp/droppen-ff.sock", body: "The cursor argument is agreed.", status: null, subject: null });
});

test("the attributes may come in any order, and the name may be missing", () => {
  assert.equal(crossSessionOf('<cross-session-message from-name="a" from="x">\nhi')?.from, "a");
  const anonymous = crossSessionOf('<cross-session-message from="x">\nhi');
  assert.deepEqual(anonymous, { from: null, ref: "x", body: "hi", status: null, subject: null });
});

test("XML entities in from-name are unescaped once without double-decoding", () => {
  const escaped =
    '<cross-session-message from="acp/s1" from-name="agy: fix &quot;quotes&quot; &amp; &lt;tags&gt; &apos;s&apos;" hop="1">\n\nhello\n</cross-session-message>';
  assert.deepEqual(crossSessionOf(escaped), {
    from: "agy: fix \"quotes\" & <tags> 's'",
    ref: "acp/s1",
    body: "hello",
    status: null,
    subject: null,
  });

  const doubleEscaped =
    '<cross-session-message from="acp/s1" from-name="literal &amp;lt;entity&amp;gt;" hop="1">\n\nbody\n</cross-session-message>';
  assert.deepEqual(crossSessionOf(doubleEscaped), {
    from: "literal &lt;entity&gt;",
    ref: "acp/s1",
    body: "body",
    status: null,
    subject: null,
  });
});

test("the envelope's from names the session it came from; nothing else does", () => {
  assert.deepEqual(sessionTargetOf("claude/0f9a-41"), { source: "claude", id: "0f9a-41" });
  assert.deepEqual(sessionTargetOf("codex/t-1"), { source: "codex", id: "t-1" });
  assert.deepEqual(sessionTargetOf("acp/9711"), { source: "acp", id: "9711" });
  for (const other of ["droppen", "uds:/tmp/ff.sock", "claude/", "claude/a/b", "gemini/x", "claude/a b", "", null, undefined]) {
    assert.equal(sessionTargetOf(other), null, String(other));
  }
  // The name is the sender's own word, and its body too: neither names a session.
  const spoofed = crossSessionOf('<cross-session-message from="uds:/tmp/ff.sock" from-name="claude/0f9a">\n\nfrom="claude/0f9a"\n</cross-session-message>');
  assert.equal(sessionTargetOf(spoofed?.ref), null);
});

test("an ordinary message is not a cross-session one", () => {
  assert.equal(crossSessionOf("Use the rows from the last answer."), null);
  // A tag that is merely mentioned in the text stays part of the text.
  assert.equal(crossSessionOf("see <cross-session-message> for the shape"), null);
});

test("Droppen's own marker is taken off its notice", () => {
  assert.equal(
    droppenNoticeOf("[Droppen] This session switched from account a to b."),
    "This session switched from account a to b.",
  );
  assert.equal(droppenNoticeOf("[Droppen]"), null, "a bare marker is not a notice");
  assert.equal(droppenNoticeOf("A [Droppen] notice quoted mid-line."), null);
});

// A status receipt as `agents/status.rs` renders one: the envelope's attributes,
// then one `<status-receipt>` element.
const RECEIPT_OPEN =
  '<cross-session-message from="droppen" from-name="Droppen" kind="status" event="turn_end" subject="claude/9f2c" subject-name="@leader" status="idle" since="2026-12-02T03:10:00.000Z" sent="2026-12-02T03:15:10.000Z" id="5b1e" depth="3" held="5m" busy-children="1">';

function receipt(body: string, open = RECEIPT_OPEN): string {
  return `${open}\n\n<status-receipt>\n${body}\n</status-receipt>\n</cross-session-message>`;
}

test("a status receipt is read from its body, every value unescaped", () => {
  const cross = crossSessionOf(
    receipt(
      [
        '<session ref="claude/9f2c" name="@leader &quot;one&quot;"/>',
        '<state event="turn_end" status="idle" for="5m" background="2"/>',
        '<held reason="hold_cap" for="5m" busy-children="1"/>',
        '<last-line truncated="true">1 &lt; 2 &amp;&amp; done</last-line>',
      ].join("\n"),
    ),
  );
  assert.equal(cross?.from, "Droppen");
  assert.deepEqual(cross?.status, {
    event: "turn_end",
    status: "idle",
    session: { ref: "claude/9f2c", name: '@leader "one"' },
    for: "5m",
    background: 2,
    held: { reason: "hold_cap", for: "5m", busyChildren: 1 },
    waiting: null,
    error: null,
    note: null,
    loopLimit: null,
    lastLine: { text: "1 < 2 && done", truncated: true },
  });
});

test("a wait, an error, a note and a loop limit each come from their own element", () => {
  const waiting = statusReceiptOf(
    '<status-receipt>\n<session ref="acp/w"/>\n<state event="waiting" status="waiting_permission" for="7m"/>\n<waiting-on kind="permission" request-id="perm-1">Bash: cargo publish</waiting-on>\n</status-receipt>',
  );
  assert.deepEqual(waiting?.waiting, { kind: "permission", requestId: "perm-1", text: "Bash: cargo publish" });
  assert.equal(waiting?.session.name, null);
  assert.equal(waiting?.lastLine, null);

  const error = statusReceiptOf(
    '<status-receipt>\n<session ref="claude/w"/>\n<state event="error" status="error" for="0s"/>\n<error kind="usage_limit">resets at 2:30am</error>\n<note>no other account has room</note>\n</status-receipt>',
  );
  assert.deepEqual(error?.error, { kind: "usage_limit", text: "resets at 2:30am" });
  assert.equal(error?.note, "no other account has room");
  const bare = statusReceiptOf(
    '<status-receipt>\n<session ref="claude/w"/>\n<state event="error" status="error" for="0s"/>\n<error kind="interrupted"/>\n</status-receipt>',
  );
  assert.deepEqual(bare?.error, { kind: "interrupted", text: null });

  const limited = statusReceiptOf(
    '<status-receipt>\n<session ref="claude/w"/>\n<state event="loop_limit" status="loop_limit" for="0s"/>\n<loop-limit max-depth="20" held-back="turn_end"/>\n</status-receipt>',
  );
  assert.deepEqual(limited?.loopLimit, { maxDepth: 20, heldBack: "turn_end" });
  const restored = statusReceiptOf(
    '<status-receipt>\n<session ref="claude/w"/>\n<state event="turn_end" status="idle" for="1m"/>\n<held reason="restored"/>\n</status-receipt>',
  );
  assert.deepEqual(restored?.held, { reason: "restored", for: null, busyChildren: null });
});

test("only Droppen's own receipts are read as receipts, and an older one stays text", () => {
  const prose = "[status] claude/w (@w) finished its turn and is idle.\nlast message: done";
  const older = crossSessionOf(`${RECEIPT_OPEN}\n\n${prose}\n</cross-session-message>`);
  assert.deepEqual(older, { from: "Droppen", ref: "droppen", body: prose, status: null, subject: { ref: "claude/9f2c", name: "@leader" } });

  const body = '<session ref="claude/w"/>\n<state event="turn_end" status="idle" for="1m"/>';
  const peer = crossSessionOf(receipt(body, '<cross-session-message from="acp/s1" from-name="peer" kind="status" subject="claude/w" hop="1">'));
  assert.equal(peer?.status, null, "a session cannot send a receipt");
  assert.equal(peer?.subject, null, "nor name the session one is about");
  const unkinded = crossSessionOf(receipt(body, '<cross-session-message from="droppen" from-name="Droppen">'));
  assert.equal(unkinded?.status, null);
  assert.equal(statusReceiptOf("<status-receipt>\n<state event=\"turn_end\" status=\"idle\"/>\n</status-receipt>"), null, "no session, no receipt");
});

test("any receipt of Droppen's says its event, an older prose one included, and nothing else does", () => {
  assert.equal(receiptEventOf(`${RECEIPT_OPEN}\n\n[status] claude/w finished its turn and is idle.\n</cross-session-message>`), "turn_end");
  assert.equal(receiptEventOf('<cross-session-message from="droppen" kind="status">\n\nx\n</cross-session-message>'), "");
  assert.equal(receiptEventOf('<cross-session-message from="acp/s1" from-name="peer" kind="status" event="turn_end">\n\nx'), null);
  assert.equal(receiptEventOf('<cross-session-message from="droppen">\n\nx'), null);
  assert.equal(receiptEventOf("[status] not in an envelope"), null);
});

test("a text holding two receipts is shown as text rather than as only the first", () => {
  const one = '<session ref="claude/a"/>\n<state event="turn_end" status="idle" for="1m"/>';
  const two = '<session ref="claude/b"/>\n<state event="error" status="error" for="0s"/>';
  const merged = `${receipt(one)}\n${receipt(two)}`;
  const cross = crossSessionOf(merged);
  assert.equal(cross?.status, null);
  assert.ok(cross?.body.includes("claude/b"), "the whole text is kept for the fallback");
  assert.equal(statusReceiptOf(`<status-receipt>\n${one}\n</status-receipt>\n<status-receipt>\n${two}\n</status-receipt>`), null);
});

test("a receipt whose session wrote about the envelope is still read as a receipt", () => {
  const body = [
    '<session ref="claude/w" name="@w"/>',
    '<state event="turn_end" status="idle" for="1m"/>',
    '<last-line truncated="false">Fixed the cross-session-message parser; &lt;cross-session-message&gt; stays escaped</last-line>',
  ].join("\n");
  const cross = crossSessionOf(receipt(body));
  assert.equal(cross?.status?.lastLine?.text, "Fixed the cross-session-message parser; <cross-session-message> stays escaped");
});

test("a receipt reads as one line: who, state, how long, and what it waits on or stopped by", () => {
  const t = (key: string, values?: Record<string, string | number>) =>
    Object.entries(values ?? {}).reduce((text, [name, value]) => text.replace(`{{${name}}}`, String(value)), key);
  const held = statusReceiptOf(
    '<status-receipt>\n<session ref="claude/9f2c" name="@leader"/>\n<state event="turn_end" status="idle" for="5m" background="2"/>\n<held reason="hold_cap" for="5m" busy-children="1"/>\n</status-receipt>',
  );
  assert.ok(held);
  assert.deepEqual(statusReceiptFacts(held, t), ["@leader", "idle", "5m", "held 5m · 1 still at work", "2 background tasks"]);
  const error = statusReceiptOf(
    '<status-receipt>\n<session ref="claude/w"/>\n<state event="error" status="error" for="0s"/>\n<error kind="usage_limit">resets at 2:30am</error>\n</status-receipt>',
  );
  assert.ok(error);
  assert.deepEqual(statusReceiptFacts(error, t), ["claude/w", "error", "0s", "usage_limit: resets at 2:30am"]);
});
