import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import i18next from "i18next";
import { initReactI18next } from "react-i18next";
import { renderToStaticMarkup } from "react-dom/server";
import {
  changeDelivery, createDeliveryStore, emptyDeliveryState, MAX_RETRY_BAG, nextDeliveryId, reconcileDeliveries,
  RETRY_BAG_MAX_ITEMS, visibleDeliveries, type DeliveryFrame, type DeliveryState,
} from "../src/features/sessions/delivery-preview.js";
import { DeliveryPreviews } from "../src/features/sessions/delivery-preview-view.js";

void i18next.use(initReactI18next).init({ lng: "en", resources: { en: { translation: {} } } });

const user = (text: string) => ({ role: "user" as const, kind: "text" as const, text });
test("display receipt IDs are distinct without requiring secure-context browser APIs", () => {
  const ids = Array.from({ length: 100 }, () => nextDeliveryId());
  assert.equal(new Set(ids).size, 100);
  assert.ok(ids.every((id) => id.startsWith("local:")));
});
const queued = (id: string, text: string, steered = false) => ({ id, text, steered });
const frame = (over: Partial<DeliveryFrame> = {}): DeliveryFrame => ({ items: [], startIndex: 10, totalItems: 10, queue: [], ...over });
type Receipt = NonNullable<DeliveryFrame["receipts"]>[number];
const receipt = (clientMessageId: string, qid: string, status: Receipt["status"]): Receipt =>
  ({ clientMessageId, qid, status, at: "2026-12-01T00:00:00.000Z" });
function start(state: DeliveryState, id: string, text: string): DeliveryState {
  return changeDelivery(state, { type: "start", entry: { id, text, sending: true, after: state.total } });
}

test("direct sends remain readable through HTTP acceptance and disappear only on their transcript echo", () => {
  let state = start(emptyDeliveryState(10), "local", "hello");
  assert.equal(visibleDeliveries(state, [])[0]?.sending, true);
  state = changeDelivery(state, { type: "accepted", id: "local" });
  state = reconcileDeliveries(state, frame());
  assert.equal(visibleDeliveries(state, [])[0]?.text, "hello");
  assert.equal(visibleDeliveries(state, [])[0]?.sending, false);
  state = reconcileDeliveries(state, frame({ items: [user("hello")], totalItems: 11 }));
  assert.deepEqual(visibleDeliveries(state, []), []);
});

test("a steered queue message remains visible when acknowledgement beats the transcript", () => {
  // Sent from another tab: its receipt names the row.
  const queue = [queued("q", "correction", true)];
  const receipts = [receipt("other", "q", "sent")];
  let state = reconcileDeliveries(emptyDeliveryState(10), frame({ queue, receipts }));
  assert.deepEqual(visibleDeliveries(state, queue), [], "the queue already shows it");
  state = reconcileDeliveries(state, frame({ receipts }));
  assert.equal(visibleDeliveries(state, [])[0]?.text, "correction");
  // Arbitrary activity is not proof that this user message has appeared.
  state = reconcileDeliveries(state, frame({ items: [{ ...user("correction"), role: "assistant" }], totalItems: 11, receipts }));
  assert.equal(visibleDeliveries(state, []).length, 1);
  state = reconcileDeliveries(state, frame({ items: [user("correction")], startIndex: 11, totalItems: 12, receipts }));
  assert.deepEqual(visibleDeliveries(state, []), []);
});

test("an automatically drained queue hands off the full local message without a duplicate preview", () => {
  const text = "🦑".repeat(210);
  const queue = [queued("q", "🦑".repeat(200))];
  let state = start(emptyDeliveryState(10), "local", text);
  state = reconcileDeliveries(state, frame({ queue }));
  assert.equal(state.entries.length, 1);
  assert.deepEqual(visibleDeliveries(state, queue), []);
  state = reconcileDeliveries(state, frame());
  assert.equal(visibleDeliveries(state, [])[0]?.text, text);
  state = reconcileDeliveries(state, frame({ items: [user(text)], totalItems: 11 }));
  assert.equal(state.entries.length, 0);
});

test("old identical text and tool results cannot consume a new preview", () => {
  let state = start(emptyDeliveryState(10), "new", "same");
  state = reconcileDeliveries(state, frame({ startIndex: 8, items: [user("same"), user("earlier"), { ...user("same"), kind: "tool_result" }], totalItems: 11 }));
  assert.equal(visibleDeliveries(state, []).length, 1);
});

test("two identical sends need two distinct echoes even across separate frames", () => {
  let state = start(start(emptyDeliveryState(10), "one", "same"), "two", "same");
  state = reconcileDeliveries(state, frame({ items: [user("same")], totalItems: 11 }));
  assert.deepEqual(visibleDeliveries(state, []).map((entry) => entry.id), ["two"]);
  state = reconcileDeliveries(state, frame({ items: [user("same")], totalItems: 11 }));
  assert.equal(visibleDeliveries(state, []).length, 1, "replayed frame cannot consume the second send");
  state = reconcileDeliveries(state, frame({ items: [user("same"), user("same")], totalItems: 12 }));
  assert.equal(visibleDeliveries(state, []).length, 0);
});

test("a transcript arriving before the old queue state never resurrects an acknowledged message", () => {
  const queue = [queued("q", "hello")];
  const receipts = [receipt("other", "q", "queued")];
  let state = reconcileDeliveries(emptyDeliveryState(10), frame({ queue, receipts }));
  assert.equal(state.entries.length, 1);
  const echo = frame({ queue, receipts, items: [user("hello")], totalItems: 11 });
  state = reconcileDeliveries(state, echo);
  state = reconcileDeliveries(state, echo);
  assert.deepEqual(visibleDeliveries(state, []), []);
  state = reconcileDeliveries(state, { ...echo, queue: [] });
  assert.equal(state.entries.length, 0);
});

test("removal clears the receipt, including a stale queue frame racing the delete response", () => {
  const queue = [queued("q", "withdraw me")];
  let state = reconcileDeliveries(emptyDeliveryState(10), frame({ queue, receipts: [receipt("other", "q", "queued")] }));
  assert.equal(state.entries.length, 1);
  state = changeDelivery(state, { type: "drop", queueId: "q" });
  state = reconcileDeliveries(state, frame({ queue }));
  state = reconcileDeliveries(state, frame());
  assert.deepEqual(visibleDeliveries(state, []), []);
});

test("failed requests clear local previews while an observed server queue remains authoritative", () => {
  let state = start(emptyDeliveryState(10), "one", "failed");
  state = changeDelivery(state, { type: "failed", id: "one" });
  assert.equal(state.entries.length, 0);
  state = start(state, "two", "accepted despite lost response");
  const queue = [queued("q", "accepted despite lost response")];
  state = reconcileDeliveries(state, frame({ queue }));
  state = changeDelivery(state, { type: "failed", id: "two" });
  assert.equal(state.entries.length, 1);
  assert.deepEqual(visibleDeliveries(state, queue), []);
});

test("queue previews match truncated Unicode text, not a different short prompt", () => {
  let state = reconcileDeliveries(emptyDeliveryState(10), frame({ queue: [queued("q", "🦑".repeat(200))], receipts: [receipt("a", "q", "queued")] }));
  assert.equal(state.entries.length, 1);
  state = reconcileDeliveries(state, frame({ items: [user("🦑".repeat(205))], totalItems: 11 }));
  assert.equal(state.entries.length, 0);
  state = reconcileDeliveries(emptyDeliveryState(10), frame({ queue: [queued("short", "yes")], receipts: [receipt("b", "short", "queued")] }));
  state = reconcileDeliveries(state, frame({ items: [user("yes please")], totalItems: 11 }));
  assert.equal(visibleDeliveries(state, []).length, 1);
});

test("preview text is escaped, wraps, and never offers a second send action", () => {
  const html = renderToStaticMarkup(<DeliveryPreviews messages={[{
    id: "one", text: "<script>unsafe</script>\nsecond line", after: 0, sending: false, attachments: 2,
  }]} />);
  assert.match(html, /&lt;script&gt;unsafe&lt;\/script&gt;/);
  assert.match(html, /whitespace-pre-wrap/);
  assert.match(html, /sent — waiting for transcript/);
  assert.match(html, /📎2/);
  assert.doesNotMatch(html, /<button/);
  assert.equal(renderToStaticMarkup(<DeliveryPreviews messages={[]} />), "");
});

test("a pending receipt survives view unmounts, is shared between panes, and is isolated from other sessions", () => {
  const store = createDeliveryStore(10);
  let changes = 0;
  const unsubscribe = store.subscribe(() => changes++);
  store.change({ type: "start", entry: { id: "a", text: "pending", after: 10, sending: true } });
  unsubscribe();
  assert.equal(store.idle(), false, "unmount must not discard a pending receipt");
  const remount = store.subscribe(() => changes++);
  assert.equal(visibleDeliveries(store.getSnapshot(), [])[0]?.text, "pending");
  assert.equal(createDeliveryStore(10).getSnapshot().entries.length, 0, "another session sees nothing");
  store.reconcile(frame({ items: [user("pending")], totalItems: 11 }));
  assert.equal(visibleDeliveries(store.getSnapshot(), []).length, 0);
  const before = changes;
  store.reconcile(frame({ items: [user("pending")], totalItems: 11 }));
  assert.equal(changes, before, "unchanged state does not notify other panes");
  remount();
  assert.equal(store.idle(), true);
});

// ------------------------------------- rows that leave the queue without a word

/** A message another session sent over the agent bus: no client named it, so no receipt follows it. */
const bus = (id: string, body: string) =>
  queued(id, `<cross-session-message from="claude/peer" from-name="worker" hop="1">\n\n${body}\n</cross-session-message>`);
const assistant = (text: string) => ({ ...user(text), role: "assistant" as const });
const shown = (state: DeliveryState) => visibleDeliveries(state, []).map((preview) => preview.text);

test("a queued message its sender withdrew over the agent bus leaves no preview behind", () => {
  const queue = [bus("b1", "Starting the migration now."), bus("b2", "Starting the migration now; step two.")];
  let state = reconcileDeliveries(emptyDeliveryState(10), frame({ queue }));
  assert.deepEqual(visibleDeliveries(state, queue), [], "the queue shows them while they wait");
  // `cancel_queued_message`: both rows leave the queue, and nothing else is said.
  state = reconcileDeliveries(state, frame());
  assert.deepEqual(shown(state), []);
  // Nor later, whatever the session goes on to do.
  state = reconcileDeliveries(state, frame({ items: [user("something else"), assistant("on it")], totalItems: 12 }));
  assert.deepEqual(shown(state), []);
  assert.equal(state.entries.length, 0, "nothing is kept waiting for an echo");
  assert.doesNotMatch(renderToStaticMarkup(<DeliveryPreviews messages={visibleDeliveries(state, [])} />), /waiting for transcript/);
});

test("a cancel from another tab's queue panel clears the row in this one too", () => {
  const queue = [queued("q", "sent from the other tab")];
  let state = reconcileDeliveries(emptyDeliveryState(10), frame({ queue, receipts: [receipt("other", "q", "queued")] }));
  assert.deepEqual(visibleDeliveries(state, queue), []);
  // The other tab's DELETE: the row goes, and its receipt says it never ran.
  state = reconcileDeliveries(state, frame({ queue, receipts: [receipt("other", "q", "failed")] }));
  state = reconcileDeliveries(state, frame({ receipts: [receipt("other", "q", "failed")] }));
  assert.deepEqual(shown(state), []);
  assert.equal(state.entries.length, 0);
});

test("this tab's own queue-panel cancel still clears its preview, through a stale queue frame", () => {
  const text = "withdraw me";
  let state = changeDelivery(emptyDeliveryState(10), { type: "start", entry: {
    id: "p", text, after: 10, sending: true, clientMessageId: "c", resend: { text } } });
  state = changeDelivery(state, { type: "accepted", id: "p", queueId: "q" });
  const queue = [queued("q", text)];
  state = reconcileDeliveries(state, frame({ queue, receipts: [receipt("c", "q", "queued")] }));
  state = changeDelivery(state, { type: "drop", queueId: "q" });
  state = reconcileDeliveries(state, frame({ queue, receipts: [receipt("c", "q", "failed")] }));
  assert.deepEqual(visibleDeliveries(state, queue), []);
  state = reconcileDeliveries(state, frame({ receipts: [receipt("c", "q", "failed")] }));
  assert.deepEqual(shown(state), []);
  assert.equal(state.entries.length, 0);
});

test("a bus message the session ran never sits waiting for the transcript", () => {
  const message = bus("b", "Please rerun the soak.");
  let state = reconcileDeliveries(emptyDeliveryState(10), frame({ queue: [message] }));
  // Taken by the agent: out of the queue a frame before its echo is written.
  state = reconcileDeliveries(state, frame());
  assert.deepEqual(shown(state), []);
  state = reconcileDeliveries(state, frame({ items: [user(message.text)], totalItems: 11 }));
  assert.deepEqual(shown(state), []);

  // The same, seen by a view that was away while it ran: back to a window of
  // the turn's last items, which no longer reaches its echo.
  state = reconcileDeliveries(emptyDeliveryState(10), frame({ queue: [message] }));
  const turn = Array.from({ length: 200 }, () => assistant("…"));
  state = reconcileDeliveries(state, frame({ items: turn, startIndex: 300, totalItems: 500 }));
  assert.deepEqual(shown(state), []);
  assert.equal(state.entries.length, 0);
});

test("a sent message whose echo left the window while this view was away stops waiting", () => {
  const text = "run the tests";
  let state = changeDelivery(emptyDeliveryState(10), { type: "start", entry: {
    id: "p", text, after: 10, sending: true, clientMessageId: "c", resend: { text } } });
  state = changeDelivery(state, { type: "accepted", id: "p", queueId: "q" });
  state = reconcileDeliveries(state, frame({ queue: [queued("q", text)], receipts: [receipt("c", "q", "queued")] }));
  // Back after a long turn, now idle: the window is its last 200 items, and the
  // echo is older than all of them.
  const turn = Array.from({ length: 200 }, () => assistant("…"));
  state = reconcileDeliveries(state, frame({ items: turn, startIndex: 300, totalItems: 500, receipts: [receipt("c", "q", "sent")] }));
  assert.deepEqual(shown(state), []);
});

test("a composer send keeps its bubble until the transcript has it, beside a bus row that leaves none", () => {
  const mine = "fix the flaky test";
  let state = changeDelivery(emptyDeliveryState(10), { type: "start", entry: {
    id: "p", text: mine, after: 10, sending: true, clientMessageId: "c", resend: { text: mine } } });
  assert.equal(visibleDeliveries(state, [])[0]?.sending, true);
  state = changeDelivery(state, { type: "accepted", id: "p", queueId: "q" });
  const queue = [bus("b", "Starting the migration now."), queued("q", mine)];
  state = reconcileDeliveries(state, frame({ queue, receipts: [receipt("c", "q", "queued")] }));
  assert.deepEqual(visibleDeliveries(state, queue), [], "the queue shows both while they wait");
  // The bus row is withdrawn; this tab's message is handed to the agent.
  state = reconcileDeliveries(state, frame({ receipts: [receipt("c", "q", "sent")] }));
  assert.deepEqual(shown(state), [mine]);
  state = reconcileDeliveries(state, frame({ items: [assistant("thinking")], totalItems: 11, receipts: [receipt("c", "q", "sent")] }));
  assert.deepEqual(shown(state), [mine], "some of the turn is not its echo");
  state = reconcileDeliveries(state, frame({ items: [assistant("thinking"), user(mine)], totalItems: 12, receipts: [receipt("c", "q", "sent")] }));
  assert.deepEqual(shown(state), []);
});

test("createDeliveryStore tracks total internally without notifying listeners on idle deltas", () => {
  const store = createDeliveryStore(10);
  let notifications = 0;
  const unsub = store.subscribe(() => notifications++);
  const initialSnapshot = store.getSnapshot();

  // Streaming deltas advance totalItems while no send is pending: zero notifications,
  // same snapshot reference so useSyncExternalStore skips a second commit.
  for (let total = 11; total <= 25; total++) {
    store.reconcile(frame({ items: [assistant(`chunk ${total}`)], startIndex: 10, totalItems: total }));
  }
  assert.equal(notifications, 0, "idle deltas must not wake subscribers");
  assert.equal(store.getSnapshot(), initialSnapshot, "snapshot identity stays stable");
  assert.equal(store.total(), 25, "internal high-water mark still tracks totalItems");

  // A queue item adopted later inherits the advanced high-water mark.
  const q = [queued("q-late", "hello later")];
  store.reconcile(frame({ queue: q, receipts: [receipt("other", "q-late", "queued")], startIndex: 10, totalItems: 25 }));
  assert.equal(notifications, 1, "adopting a real preview notifies once");
  assert.equal(store.getSnapshot().entries[0]?.after, 25);

  // Unrelated deltas while a preview is waiting do not notify until the preview changes.
  const before = notifications;
  store.reconcile(frame({
    queue: q,
    receipts: [receipt("other", "q-late", "queued")],
    items: [assistant("still working")],
    startIndex: 25,
    totalItems: 26,
  }));
  assert.equal(notifications, before, "advancing total without changing entries/claimed does not notify");
  assert.equal(store.total(), 26);

  unsub();
});

test("truncated queue previews with or without trailing ellipsis match echoes, hand off locally, and avoid double ellipsis", () => {
  const full = "🧭".repeat(215);
  const oldClip = `${"🧭".repeat(199)}…`;
  const claudeClip = `${"🧭".repeat(200)}…`;

  // Adopted from an older server whose 200-codepoint preview embeds `…`:
  // renders a single ellipsis and matches the full transcript echo.
  let state = reconcileDeliveries(emptyDeliveryState(10), frame({
    queue: [queued("q-old", oldClip)],
    receipts: [receipt("c-old", "q-old", "queued")],
  }));
  state = reconcileDeliveries(state, frame({ receipts: [receipt("c-old", "q-old", "queued")] }));
  const rendered = renderToStaticMarkup(<DeliveryPreviews messages={visibleDeliveries(state, [])} />);
  assert.doesNotMatch(rendered, /……/, "must not double up trailing ellipsis");
  assert.match(rendered, /🧭…/, "keeps a single trailing ellipsis");
  state = reconcileDeliveries(state, frame({ items: [user(full)], totalItems: 11 }));
  assert.equal(state.entries.length, 0, "echo clears adopted ellipsis-terminated preview");

  // Local send matches both 199+`…` (old clip) and 200+`…` (claude clip_to) without duplicating.
  for (const clipped of [oldClip, claudeClip]) {
    let local = start(emptyDeliveryState(10), "loc", full);
    local = reconcileDeliveries(local, frame({ queue: [queued("q-loc", clipped)] }));
    assert.equal(local.entries.length, 1, "local send binds to clipped queue row");
    assert.equal(local.entries[0]?.queueId, "q-loc");
    local = reconcileDeliveries(local, frame({ items: [user(full)], totalItems: 11 }));
    assert.equal(local.entries.length, 0);
  }
});

test("departed queue previews converge via leftQueueAt even if receipt stays queued or expires", () => {
  // Receipt stuck at "queued" (older server) clears after ECHO_GRACE_ITEMS items.
  const q1 = [queued("q-stuck", "pending check")];
  const r1 = [receipt("c-stuck", "q-stuck", "queued")];
  let state = reconcileDeliveries(emptyDeliveryState(10), frame({ queue: q1, receipts: r1 }));
  state = reconcileDeliveries(state, frame({ receipts: r1, totalItems: 10 }));
  assert.deepEqual(shown(state), ["pending check"], "visible right after leaving queue");
  state = reconcileDeliveries(state, frame({ items: [assistant("a1"), assistant("a2")], totalItems: 12, receipts: r1 }));
  assert.deepEqual(shown(state), ["pending check"], "still within ECHO_GRACE_ITEMS");
  state = reconcileDeliveries(state, frame({ items: [assistant("a1"), assistant("a2"), assistant("a3")], totalItems: 13, receipts: r1 }));
  assert.deepEqual(shown(state), [], "cleared once ECHO_GRACE_ITEMS reached");
  assert.equal(state.entries.length, 0);

  // Receipt missing (e.g. 2h expiry or server restart) clears once the transcript window moves past `leftQueueAt`.
  let expired = reconcileDeliveries(emptyDeliveryState(10), frame({
    queue: [queued("q-exp", "after restart")],
    receipts: [receipt("c-exp", "q-exp", "queued")],
  }));
  expired = reconcileDeliveries(expired, frame({ startIndex: 50, totalItems: 60, receipts: [] }));
  assert.deepEqual(shown(expired), ["after restart"], "kept on the departure frame so a late failed receipt is not lost");
  expired = reconcileDeliveries(expired, frame({ startIndex: 61, totalItems: 261, receipts: [] }));
  assert.deepEqual(shown(expired), []);
  assert.equal(expired.entries.length, 0);

  // An entry without a receipt that was previously observed in `frame.queue` also converges on departure.
  let noReceipt: DeliveryState = {
    entries: [{ id: "queue:q-nr", queueId: "q-nr", text: "adopted without receipt", after: 10, sending: false, seenInQueue: true }],
    claimed: [],
    total: 10,
  };
  noReceipt = reconcileDeliveries(noReceipt, frame({ totalItems: 10 }));
  assert.deepEqual(shown(noReceipt), ["adopted without receipt"]);
  noReceipt = reconcileDeliveries(noReceipt, frame({ items: [assistant("1"), assistant("2"), assistant("3")], totalItems: 13 }));
  assert.deepEqual(shown(noReceipt), []);
  assert.equal(noReceipt.entries.length, 0);
});

test("leftQueueAt fallback never clears still-queued, sending, or failed entries", () => {
  // 1. Entry still in `frame.queue` survives arbitrary transcript growth.
  const q = [queued("q-live", "waiting patiently")];
  const r = [receipt("c-live", "q-live", "queued")];
  let live = reconcileDeliveries(emptyDeliveryState(10), frame({ queue: q, receipts: r }));
  live = reconcileDeliveries(live, frame({ queue: q, receipts: r, startIndex: 100, totalItems: 200 }));
  assert.equal(live.entries.length, 1, "still-queued entry stays tracked");
  assert.equal(live.entries[0]?.leftQueueAt, undefined);

  // 2. Entry with `sending: true` is never cleared early.
  let sending = start(emptyDeliveryState(10), "s1", "still posting");
  sending = reconcileDeliveries(sending, frame({ startIndex: 100, totalItems: 200 }));
  assert.deepEqual(shown(sending), ["still posting"]);

  // 3. Failed entry with `resend` stays visible for user retry/dismiss even after leaving queue.
  let failed = changeDelivery(emptyDeliveryState(10), {
    type: "start",
    entry: { id: "f1", text: "retry me", after: 10, sending: true, clientMessageId: "c-fail", resend: { text: "retry me" } },
  });
  failed = changeDelivery(failed, { type: "accepted", id: "f1", queueId: "q-fail" });
  failed = reconcileDeliveries(failed, frame({ queue: [queued("q-fail", "retry me")], receipts: [receipt("c-fail", "q-fail", "queued")] }));
  failed = reconcileDeliveries(failed, frame({ receipts: [receipt("c-fail", "q-fail", "failed")], startIndex: 100, totalItems: 200 }));
  assert.deepEqual(shown(failed), ["retry me"], "failed entry stays for retry/dismiss");
  assert.equal(failed.entries[0]?.receipt, "failed");
});

test("window sliding past `after` while queued preserves a local send for a late failed receipt, yet still converges afterward", () => {
  const text = "local resend candidate";
  let state = changeDelivery(emptyDeliveryState(10), {
    type: "start",
    entry: { id: "loc", text, after: 10, sending: true, clientMessageId: "c-late-fail", resend: { text } },
  });
  state = changeDelivery(state, { type: "accepted", id: "loc", queueId: "q-late-fail" });
  const q = [queued("q-late-fail", text)];
  const rQueued = [receipt("c-late-fail", "q-late-fail", "queued")];
  // Message waits in queue while a long turn slides `startIndex` past `entry.after (10)`.
  state = reconcileDeliveries(state, frame({ queue: q, receipts: rQueued, startIndex: 60, totalItems: 260 }));
  assert.deepEqual(visibleDeliveries(state, q), []);

  // Leaves queue while receipt is still `"queued"` (failed receipt lands one tick later): must NOT evict immediately!
  const departed = reconcileDeliveries(state, frame({ queue: [], receipts: rQueued, startIndex: 60, totalItems: 260 }));
  assert.deepEqual(shown(departed), [text], "kept on departure frame despite startIndex > after");
  assert.equal(departed.entries[0]?.leftQueueAt, 260);

  // Branch A: late `"failed"` receipt arrives on the next frame -> retry card with `resend` is preserved!
  const failedState = reconcileDeliveries(departed, frame({
    queue: [],
    receipts: [receipt("c-late-fail", "q-late-fail", "failed")],
    startIndex: 60,
    totalItems: 260,
  }));
  assert.deepEqual(shown(failedState), [text]);
  assert.equal(failedState.entries[0]?.receipt, "failed");
  assert.deepEqual(failedState.entries[0]?.resend, { text });

  // Branch B: if no failed receipt has arrived yet, advancing ECHO_GRACE_ITEMS
  // removes the entry from `entries[]` and moves its `resend` payload into
  // bounded `retryBag` so a late `"failed"` receipt still restores the retry card.
  const byGrace = reconcileDeliveries(departed, frame({
    queue: [],
    receipts: rQueued,
    items: [assistant("1"), assistant("2"), assistant("3")],
    startIndex: 60,
    totalItems: 263,
  }));
  assert.deepEqual(shown(byGrace), [], "pending preview hides after ECHO_GRACE_ITEMS");
  assert.equal(byGrace.entries.length, 0, "entry leaves entries[] once moved to retryBag");
  assert.equal(byGrace.retryBag?.length, 1, "local resend payload moves into retryBag");
  assert.equal(byGrace.retryBag?.[0]?.clientMessageId, "c-late-fail");

  const lateFailedAfterGrace = reconcileDeliveries(byGrace, frame({
    queue: [],
    receipts: [receipt("c-late-fail", "q-late-fail", "failed")],
    startIndex: 60,
    totalItems: 263,
  }));
  assert.deepEqual(shown(lateFailedAfterGrace), [text], "late failed receipt restores the hidden retry card");
  assert.equal(lateFailedAfterGrace.entries[0]?.receipt, "failed");
  assert.deepEqual(lateFailedAfterGrace.entries[0]?.resend, { text });
  assert.equal(lateFailedAfterGrace.retryBag, undefined, "restored item leaves retryBag");

  // Once the server confirms `"sent"`, the item is retired from `retryBag` immediately.
  const sentAfterHidden = reconcileDeliveries(byGrace, frame({
    queue: [],
    receipts: [receipt("c-late-fail", "q-late-fail", "sent")],
    startIndex: 60,
    totalItems: 263,
  }));
  assert.equal(sentAfterHidden.entries.length, 0);
  assert.equal(sentAfterHidden.retryBag, undefined, "confirmed sent retires the retryBag payload");

  // Branch C: window sliding past `leftQueueAt` alone (delta 262 - 260 = 2 < ECHO_GRACE_ITEMS)
  // independently moves the entry to `retryBag` without relying on ECHO_GRACE_ITEMS.
  const byWindow = reconcileDeliveries(departed, frame({
    queue: [],
    receipts: rQueued,
    startIndex: 261,
    totalItems: 262,
  }));
  assert.deepEqual(shown(byWindow), [], "window sliding past leftQueueAt independently hides pending preview");
  assert.equal(byWindow.entries.length, 0);
  assert.equal(byWindow.retryBag?.length, 1);
});

test("retryBag never steals a same-text echo from a later send, and failed retry cards never consume user echoes", () => {
  const sameText = "deploy staging now";

  // Helper: put send A into `retryBag` after leaving queue past grace.
  const makeHiddenA = () => {
    let s = changeDelivery(emptyDeliveryState(10), {
      type: "start",
      entry: { id: "a", text: sameText, after: 10, sending: true, clientMessageId: "c-a", resend: { text: sameText, images: ["img-a.png"] } },
    });
    s = changeDelivery(s, { type: "accepted", id: "a", queueId: "q-a" });
    s = reconcileDeliveries(s, frame({ queue: [queued("q-a", sameText)], receipts: [receipt("c-a", "q-a", "queued")], startIndex: 10, totalItems: 10 }));
    s = reconcileDeliveries(s, frame({ queue: [], receipts: [receipt("c-a", "q-a", "queued")], startIndex: 10, totalItems: 10 }));
    s = reconcileDeliveries(s, frame({
      queue: [],
      receipts: [receipt("c-a", "q-a", "queued")],
      items: [assistant("1"), assistant("2"), assistant("3")],
      startIndex: 10,
      totalItems: 13,
    }));
    assert.equal(s.entries.length, 0);
    assert.equal(s.retryBag?.length, 1);
    return s;
  };

  // Variant 1: A in retryBag + same-text B succeeds with one user echo + A fails in the SAME frame.
  let sameFrame = makeHiddenA();
  sameFrame = changeDelivery(sameFrame, {
    type: "start",
    entry: { id: "b", text: sameText, after: 13, sending: true, clientMessageId: "c-b", resend: { text: sameText } },
  });
  sameFrame = changeDelivery(sameFrame, { type: "accepted", id: "b", queueId: "q-b" });
  sameFrame = reconcileDeliveries(sameFrame, frame({
    items: [user(sameText)],
    startIndex: 13,
    totalItems: 14,
    receipts: [receipt("c-a", "q-a", "failed"), receipt("c-b", "q-b", "sent")],
  }));
  assert.equal(sameFrame.entries.length, 1, "B consumed the echo and cleared; only failed A remains");
  assert.equal(sameFrame.entries[0]?.clientMessageId, "c-a");
  assert.equal(sameFrame.entries[0]?.receipt, "failed");
  assert.deepEqual(sameFrame.entries[0]?.resend, { text: sameText, images: ["img-a.png"] });
  assert.equal(sameFrame.retryBag, undefined);

  // Variant 2: A in retryBag + B consumes echo on frame N + A's failed receipt arrives on frame N+1.
  let nextFrame = makeHiddenA();
  nextFrame = changeDelivery(nextFrame, {
    type: "start",
    entry: { id: "b", text: sameText, after: 13, sending: true, clientMessageId: "c-b", resend: { text: sameText } },
  });
  nextFrame = changeDelivery(nextFrame, { type: "accepted", id: "b", queueId: "q-b" });
  nextFrame = reconcileDeliveries(nextFrame, frame({
    items: [user(sameText)],
    startIndex: 13,
    totalItems: 14,
    receipts: [receipt("c-b", "q-b", "sent")],
  }));
  assert.equal(nextFrame.entries.length, 0, "B consumed its own echo without interference from retryBag A");
  assert.equal(nextFrame.retryBag?.length, 1, "A stays in retryBag awaiting terminal receipt");
  nextFrame = reconcileDeliveries(nextFrame, frame({
    items: [user(sameText)],
    startIndex: 13,
    totalItems: 14,
    receipts: [receipt("c-a", "q-a", "failed")],
  }));
  assert.equal(nextFrame.entries.length, 1);
  assert.equal(nextFrame.entries[0]?.clientMessageId, "c-a");
  assert.equal(nextFrame.entries[0]?.receipt, "failed");
  assert.deepEqual(nextFrame.entries[0]?.resend, { text: sameText, images: ["img-a.png"] });

  // Variant 3: an already-visible failed retry card is NEVER swallowed by a same-text user echo
  // (e.g. a backend wrote Record::User before prompt() failed, or the user re-sent identical text).
  const afterEcho = reconcileDeliveries(nextFrame, frame({
    items: [user(sameText)],
    startIndex: 14,
    totalItems: 15,
    receipts: [receipt("c-a", "q-a", "failed")],
  }));
  assert.equal(afterEcho.entries.length, 1, "failed retry card must not consume transcript echo");
  assert.equal(afterEcho.entries[0]?.receipt, "failed");
  assert.deepEqual(afterEcho.entries[0]?.resend, { text: sameText, images: ["img-a.png"] });
});

test("retryBag exits claimed watermarks, enforces item/size bounds, and allows store idle cleanup on unmount", () => {
  // 1. Moving an unconfirmed send into retryBag lets old `claimed` indices prune normally.
  let state = changeDelivery(emptyDeliveryState(10), {
    type: "start",
    entry: { id: "a", text: "first", after: 10, sending: true, clientMessageId: "c-a", resend: { text: "first" } },
  });
  state = changeDelivery(state, { type: "accepted", id: "a", queueId: "q-a" });
  state = reconcileDeliveries(state, frame({ queue: [queued("q-a", "first")], receipts: [receipt("c-a", "q-a", "queued")], startIndex: 10, totalItems: 10 }));
  // Another send echoes at index 10 while A is still queued -> claimed holds [10].
  state = start(state, "other", "other msg");
  state = reconcileDeliveries(state, frame({
    queue: [queued("q-a", "first")],
    receipts: [receipt("c-a", "q-a", "queued")],
    items: [user("other msg")],
    startIndex: 10,
    totalItems: 11,
  }));
  assert.deepEqual(state.claimed, [10], "claimed pinned while A is still in entries[]");
  // A leaves queue and passes grace -> moves to retryBag; entries[] is now empty, so claimed prunes!
  state = reconcileDeliveries(state, frame({ queue: [], receipts: [receipt("c-a", "q-a", "queued")], startIndex: 11, totalItems: 11 }));
  state = reconcileDeliveries(state, frame({
    queue: [],
    receipts: [receipt("c-a", "q-a", "queued")],
    items: [assistant("1"), assistant("2"), assistant("3")],
    startIndex: 11,
    totalItems: 14,
  }));
  assert.equal(state.entries.length, 0);
  assert.equal(state.retryBag?.length, 1);
  assert.deepEqual(state.claimed, [], "retryBag must not pin claimed watermark");

  // 2. Watermark expiry: once `totalItems - leftQueueAt >= RETRY_BAG_MAX_ITEMS`, item is auto-evicted.
  const expired = reconcileDeliveries(state, frame({
    queue: [],
    receipts: [],
    startIndex: 11 + RETRY_BAG_MAX_ITEMS,
    totalItems: 11 + RETRY_BAG_MAX_ITEMS,
  }));
  assert.equal(expired.retryBag, undefined, "stale retryBag entry expires after RETRY_BAG_MAX_ITEMS");

  // 3. FIFO cap: pushing more than MAX_RETRY_BAG entries drops the oldest payloads.
  let capped = emptyDeliveryState(100);
  for (let i = 0; i < MAX_RETRY_BAG + 5; i++) {
    const cid = `c-cap-${i}`;
    const qid = `q-cap-${i}`;
    capped = changeDelivery(capped, {
      type: "start",
      entry: { id: `loc-${i}`, text: `msg-${i}`, after: 100, sending: true, clientMessageId: cid, resend: { text: `msg-${i}` } },
    });
    capped = changeDelivery(capped, { type: "accepted", id: `loc-${i}`, queueId: qid });
    capped = reconcileDeliveries(capped, frame({ queue: [queued(qid, `msg-${i}`)], receipts: [receipt(cid, qid, "queued")], startIndex: 100, totalItems: 100 }));
    capped = reconcileDeliveries(capped, frame({ queue: [], receipts: [receipt(cid, qid, "queued")], startIndex: 100, totalItems: 100 }));
    capped = reconcileDeliveries(capped, frame({
      queue: [],
      receipts: [receipt(cid, qid, "queued")],
      startIndex: 101,
      totalItems: 101,
    }));
  }
  assert.equal(capped.retryBag?.length, MAX_RETRY_BAG, "retryBag is bounded by MAX_RETRY_BAG");
  assert.equal(capped.retryBag?.[0]?.clientMessageId, "c-cap-5", "oldest entries evicted FIFO");
  assert.equal(capped.retryBag?.[MAX_RETRY_BAG - 1]?.clientMessageId, `c-cap-${MAX_RETRY_BAG + 4}`);

  // 4. Unmount / session switch cleanup: `store.idle()` ignores retryBag once listeners unmount,
  //    while a mounted store still wakes on a late failed receipt for a retryBag item.
  const store = createDeliveryStore(10);
  let notifications = 0;
  const unsub = store.subscribe(() => notifications++);
  store.change({
    type: "start",
    entry: { id: "u1", text: "pending payload", after: 10, sending: true, clientMessageId: "c-u1", resend: { text: "pending payload", files: ["/tmp/a.txt"] } },
  });
  store.change({ type: "accepted", id: "u1", queueId: "q-u1" });
  store.reconcile(frame({ queue: [queued("q-u1", "pending payload")], receipts: [receipt("c-u1", "q-u1", "queued")], startIndex: 10, totalItems: 10 }));
  store.reconcile(frame({ queue: [], receipts: [receipt("c-u1", "q-u1", "queued")], startIndex: 10, totalItems: 10 }));
  store.reconcile(frame({ queue: [], receipts: [receipt("c-u1", "q-u1", "queued")], startIndex: 11, totalItems: 13 }));
  assert.equal(store.getSnapshot().entries.length, 0);
  assert.equal(store.getSnapshot().retryBag?.length, 1);
  assert.equal(store.idle(), false, "mounted listener keeps store active");

  // While mounted, a late failed receipt still reconciles and wakes subscribers.
  const beforeFail = notifications;
  store.reconcile(frame({ queue: [], receipts: [receipt("c-u1", "q-u1", "failed")], startIndex: 11, totalItems: 13 }));
  assert.equal(notifications, beforeFail + 1);
  assert.equal(store.getSnapshot().entries[0]?.receipt, "failed");

  // Put another item into retryBag and unmount: idle() becomes true immediately so module Map can drop it.
  store.change({ type: "dismiss", id: "u1" });
  store.change({
    type: "start",
    entry: { id: "u2", text: "second payload", after: 13, sending: true, clientMessageId: "c-u2", resend: { text: "second payload" } },
  });
  store.change({ type: "accepted", id: "u2", queueId: "q-u2" });
  store.reconcile(frame({ queue: [queued("q-u2", "second payload")], receipts: [receipt("c-u2", "q-u2", "queued")], startIndex: 13, totalItems: 13 }));
  store.reconcile(frame({ queue: [], receipts: [receipt("c-u2", "q-u2", "queued")], startIndex: 13, totalItems: 13 }));
  store.reconcile(frame({ queue: [], receipts: [receipt("c-u2", "q-u2", "queued")], startIndex: 14, totalItems: 16 }));
  assert.equal(store.getSnapshot().entries.length, 0);
  assert.equal(store.getSnapshot().retryBag?.length, 1);
  unsub();
  assert.equal(store.idle(), true, "unmounted store with empty entries is idle even with retryBag items");
});

test("a literal 200th-char ellipsis never lets a 199-char twin steal queue binding or transcript echo", () => {
  const prefix199 = "k".repeat(199);
  const msg199 = prefix199; // 199 chars
  const msg200Other = `${prefix199}X`; // 200 chars, 200th char is 'X'
  const msg200Ellipsis = `${prefix199}…`; // 200 chars, literal 200th char is '…'
  const msg201Long = `${prefix199}XY`; // 201 chars (>200: eligible for legacy clip fallback)

  // 1. Two-candidate queue binding: exact 200-char match wins over 199-char twin.
  let bindState = start(emptyDeliveryState(10), "loc-other", msg201Long);
  bindState = start(bindState, "loc-ellipsis", msg200Ellipsis);
  bindState = reconcileDeliveries(bindState, frame({ queue: [queued("q-ellipsis", msg200Ellipsis)] }));
  assert.equal(bindState.entries.find((e) => e.id === "loc-ellipsis")?.queueId, "q-ellipsis");
  assert.equal(bindState.entries.find((e) => e.id === "loc-other")?.queueId, undefined, "199-char twin must not steal exact ellipsis queue row");

  // 2. Single-candidate queue binding boundary (199 / 200 / 201 chars):
  //    only >200-char local sends may match a 199+`…` queue preview via fallback.
  for (const exactOrShort of [msg199, msg200Other]) {
    let singleBind = start(emptyDeliveryState(10), "loc-single", exactOrShort);
    singleBind = reconcileDeliveries(singleBind, frame({ queue: [queued("q-a", msg200Ellipsis)] }));
    assert.equal(singleBind.entries[0]?.queueId, undefined, `len ${Array.from(exactOrShort).length} must not bind to 199+ellipsis queue row`);
  }
  let longSingleBind = start(emptyDeliveryState(10), "loc-201", msg201Long);
  longSingleBind = reconcileDeliveries(longSingleBind, frame({ queue: [queued("q-clip", msg200Ellipsis)] }));
  assert.equal(longSingleBind.entries[0]?.queueId, "q-clip", "201-char local send binds to legacy 199+ellipsis preview");

  // 3. Single-candidate echo matching boundary (199 / 200 / 201 chars):
  //    adopted 200-char literal-`…` row must NOT be cleared by a 199-char or 200-char non-matching echo.
  for (const nonLongEcho of [msg199, msg200Other]) {
    let singleEcho = reconcileDeliveries(emptyDeliveryState(10), frame({
      queue: [queued("q-e", msg200Ellipsis)],
      receipts: [receipt("c-e", "q-e", "queued")],
    }));
    singleEcho = reconcileDeliveries(singleEcho, frame({
      queue: [],
      items: [user(nonLongEcho)],
      totalItems: 11,
      receipts: [receipt("c-e", "q-e", "queued")],
    }));
    assert.deepEqual(shown(singleEcho), [msg200Ellipsis], `len ${Array.from(nonLongEcho).length} echo must not clear 200-char literal-ellipsis preview`);
  }
  // A 201-char echo (>200) still clears a legacy clipped 199+`…` preview when no exact competitor exists.
  let longEcho = reconcileDeliveries(emptyDeliveryState(10), frame({
    queue: [queued("q-clip-echo", msg200Ellipsis)],
    receipts: [receipt("c-clip-echo", "q-clip-echo", "queued")],
  }));
  longEcho = reconcileDeliveries(longEcho, frame({
    queue: [],
    items: [user(msg201Long)],
    totalItems: 11,
    receipts: [receipt("c-clip-echo", "q-clip-echo", "queued")],
  }));
  assert.deepEqual(shown(longEcho), [], "201-char echo clears legacy clipped preview");

  // 4. Two-candidate echo matching: exact match claims first even when literal-`…` is earlier in entries.
  let echoState = reconcileDeliveries(emptyDeliveryState(10), frame({
    queue: [queued("q-e", msg200Ellipsis)],
    receipts: [receipt("c-e", "q-e", "queued")],
  }));
  echoState = changeDelivery(echoState, {
    type: "start",
    entry: { id: "loc-o", text: msg201Long, after: 10, sending: false },
  });
  echoState = reconcileDeliveries(echoState, frame({
    queue: [],
    items: [user(msg201Long)],
    totalItems: 11,
    receipts: [receipt("c-e", "q-e", "queued")],
  }));
  assert.deepEqual(shown(echoState), [msg200Ellipsis], "otherMsg claimed its own exact echo; literal-ellipsis entry remains waiting");

  // 5. Delayed authoritative receipt with different `clientMessageId` overrides a guessed `queueId`.
  let guessed = changeDelivery(emptyDeliveryState(10), {
    type: "start",
    entry: { id: "loc-c", text: msg201Long, after: 10, sending: true, clientMessageId: "c-mine", resend: { text: msg201Long } },
  });
  // Before receipts arrive, fallback provisionally binds to `q-other` (199+`…`).
  guessed = reconcileDeliveries(guessed, frame({ queue: [queued("q-other", msg200Ellipsis)] }));
  assert.equal(guessed.entries[0]?.queueId, "q-other");
  // Authoritative receipts arrive: `q-other` belongs to `c-other`, while `c-mine` is `q-mine`.
  guessed = reconcileDeliveries(guessed, frame({
    queue: [queued("q-other", msg200Ellipsis), queued("q-mine", Array.from(msg201Long).slice(0, 200).join(""))],
    receipts: [receipt("c-other", "q-other", "queued"), receipt("c-mine", "q-mine", "queued")],
  }));
  assert.equal(guessed.entries.find((e) => e.clientMessageId === "c-mine")?.queueId, "q-mine", "authoritative receipt corrects guessed queueId");
  assert.ok(guessed.entries.some((e) => e.id === "queue:q-other"), "released queue row is adopted under its own receipt");
});

test("queued echoed tombstones and early-echoed local sends recover retry cards on failed receipts while respecting dismiss/drop", () => {
  const sameText = "run release check";

  // 1. Three-frame same-text A+B with distinct attachments (`a.png` / `b.png`):
  //    Frame 1: A leaves queue with `failed`, B remains queued -> only A retry card shown.
  //    Frame 2: A's user text arrives while B is still `queued` -> A keeps retry card, B becomes echoed tombstone with no duplicate preview.
  //    Frame 3: B leaves queue with `failed` -> both A and B retry cards are visible with intact ids and attachments.
  let ab = changeDelivery(emptyDeliveryState(10), {
    type: "start",
    entry: { id: "a", text: sameText, after: 10, sending: true, clientMessageId: "c-a", attachments: 1, resend: { text: sameText, images: ["a.png"] } },
  });
  ab = changeDelivery(ab, { type: "accepted", id: "a", queueId: "q-a" });
  ab = changeDelivery(ab, {
    type: "start",
    entry: { id: "b", text: sameText, after: 10, sending: true, clientMessageId: "c-b", attachments: 1, resend: { text: sameText, images: ["b.png"] } },
  });
  ab = changeDelivery(ab, { type: "accepted", id: "b", queueId: "q-b" });
  ab = reconcileDeliveries(ab, frame({
    queue: [queued("q-a", sameText), queued("q-b", sameText)],
    receipts: [receipt("c-a", "q-a", "queued"), receipt("c-b", "q-b", "queued")],
    startIndex: 10,
    totalItems: 10,
  }));

  // Frame 1: A fails and leaves queue; B remains queued.
  const qB = [queued("q-b", sameText)];
  ab = reconcileDeliveries(ab, frame({
    queue: qB,
    receipts: [receipt("c-a", "q-a", "failed"), receipt("c-b", "q-b", "queued")],
    startIndex: 10,
    totalItems: 10,
  }));
  const vis1 = visibleDeliveries(ab, qB);
  assert.deepEqual(vis1.map((e) => e.id), ["a"], "Frame 1 shows only A retry card");

  // Frame 2: A's user line appears while B is still queued.
  ab = reconcileDeliveries(ab, frame({
    queue: qB,
    items: [user(sameText)],
    receipts: [receipt("c-a", "q-a", "failed"), receipt("c-b", "q-b", "queued")],
    startIndex: 10,
    totalItems: 11,
  }));
  const vis2 = visibleDeliveries(ab, qB);
  assert.deepEqual(vis2.map((e) => e.id), ["a"], "Frame 2 keeps A retry card with zero duplicate preview for B");
  assert.equal(ab.entries.find((e) => e.id === "b")?.echoed, true, "B holds queued echoed tombstone");

  // Frame 3: B leaves queue and receives authoritative `failed`.
  ab = reconcileDeliveries(ab, frame({
    queue: [],
    items: [user(sameText)],
    receipts: [receipt("c-a", "q-a", "failed"), receipt("c-b", "q-b", "failed")],
    startIndex: 10,
    totalItems: 11,
  }));
  const vis3 = visibleDeliveries(ab, []);
  assert.deepEqual(vis3.map((e) => e.id), ["a", "b"], "Frame 3 shows both A and B retry cards");
  assert.deepEqual(vis3.find((e) => e.id === "a")?.resend, { text: sameText, images: ["a.png"] });
  assert.deepEqual(vis3.find((e) => e.id === "b")?.resend, { text: sameText, images: ["b.png"] });
  assert.equal(vis3.find((e) => e.id === "a")?.clientMessageId, "c-a");
  assert.equal(vis3.find((e) => e.id === "b")?.clientMessageId, "c-b");

  // 2. Single entry echoed BEFORE `failed`: hides immediately with 0 duplicate preview and stashes into retryBag,
  //    then restores full retry card (id + attachments) on late `failed`.
  let single = changeDelivery(emptyDeliveryState(20), {
    type: "start",
    entry: { id: "s1", text: sameText, after: 20, sending: true, clientMessageId: "c-s1", attachments: 1, resend: { text: sameText, images: ["s1.png"] } },
  });
  single = changeDelivery(single, { type: "accepted", id: "s1", queueId: "q-s1" });
  single = reconcileDeliveries(single, frame({
    queue: [queued("q-s1", sameText)],
    receipts: [receipt("c-s1", "q-s1", "queued")],
    startIndex: 20,
    totalItems: 20,
  }));
  // Frame 1: leaves queue and echoes while receipt is still `"queued"`.
  const echoedQueued = reconcileDeliveries(single, frame({
    queue: [],
    items: [user(sameText)],
    receipts: [receipt("c-s1", "q-s1", "queued")],
    startIndex: 20,
    totalItems: 21,
  }));
  assert.deepEqual(visibleDeliveries(echoedQueued, []), [], "echo hides preview immediately");
  assert.equal(echoedQueued.entries.length, 0);
  assert.equal(echoedQueued.retryBag?.length, 1, "unconfirmed echoed send stashes into retryBag");
  assert.equal(echoedQueued.retryBag?.[0]?.clientMessageId, "c-s1");

  // Frame 2a: late `failed` restores retry card with intact id and attachments.
  const recovered = reconcileDeliveries(echoedQueued, frame({
    queue: [],
    items: [user(sameText)],
    receipts: [receipt("c-s1", "q-s1", "failed")],
    startIndex: 20,
    totalItems: 21,
  }));
  const visRecovered = visibleDeliveries(recovered, []);
  assert.deepEqual(visRecovered.map((e) => e.id), ["s1"]);
  assert.equal(visRecovered[0]?.receipt, "failed");
  assert.equal(visRecovered[0]?.attachments, 1);
  assert.deepEqual(visRecovered[0]?.resend, { text: sameText, images: ["s1.png"] });
  assert.equal(recovered.retryBag, undefined);

  // 3. Control: late `sent` retires the stashed retryBag entry and leaves visibleDeliveries empty.
  const confirmed = reconcileDeliveries(echoedQueued, frame({
    queue: [],
    items: [user(sameText)],
    receipts: [receipt("c-s1", "q-s1", "sent")],
    startIndex: 20,
    totalItems: 21,
  }));
  assert.equal(confirmed.retryBag, undefined, "sent receipt retires retryBag entry");
  assert.deepEqual(visibleDeliveries(confirmed, []), []);

  // 4. Explicit dismiss / drop protection: never stashes into retryBag and never revives on later `failed`.
  let dismissed = changeDelivery(recovered, { type: "dismiss", id: "s1" });
  dismissed = reconcileDeliveries(dismissed, frame({
    queue: [],
    items: [user(sameText)],
    receipts: [receipt("c-s1", "q-s1", "failed")],
    startIndex: 20,
    totalItems: 21,
  }));
  assert.equal(dismissed.entries.length, 0, "dismissed retry card is never revived by failed receipt");
  assert.equal(dismissed.retryBag, undefined);

  let dropped = changeDelivery(single, { type: "drop", queueId: "q-s1" });
  // Even if an echo arrives while the dropped row is still in an older queue frame, it must not revive on `failed`.
  dropped = reconcileDeliveries(dropped, frame({
    queue: [queued("q-s1", sameText)],
    items: [user(sameText)],
    receipts: [receipt("c-s1", "q-s1", "queued")],
    startIndex: 20,
    totalItems: 21,
  }));
  dropped = reconcileDeliveries(dropped, frame({
    queue: [],
    items: [user(sameText)],
    receipts: [receipt("c-s1", "q-s1", "failed")],
    startIndex: 20,
    totalItems: 21,
  }));
  assert.equal(dropped.entries.length, 0, "dropped entry is never revived by failed receipt");
  assert.equal(dropped.retryBag, undefined, "dropped entry never enters retryBag");
});
