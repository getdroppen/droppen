// What is kept of the decisions on their way to a device, and of what became
// of them, is bounded: what goes to make room must never let a second
// decision go with nothing reconciled, and one kind of card (permissions,
// questions) must not push out the other's.
import assert from "node:assert/strict";
import test from "node:test";

const flight = await import("../src/features/sessions/decision-flight.js");
type DecisionTarget = import("../src/features/sessions/decision-flight.js").DecisionTarget;
type DecisionKind = import("../src/features/sessions/decision-flight.js").DecisionKind;

let sessions = 0;
/** A session of its own for each test: what is kept is kept for the page, not the test. */
function session(): (kind: DecisionKind, n: number | string) => DecisionTarget {
  const id = `s-${++sessions}`;
  return (kind, n) => ({ machine: "local", kind, source: "claude", id, requestId: `${kind}-${n}` });
}

/** A decision on `target` made and settled (failed): kept as one in doubt that may be made again. */
function decideAndFail(target: DecisionTarget) {
  assert.equal(flight.takeDecision(target), true);
  flight.releaseDecision(target);
}

/** As many later decisions of `kind`, each made and settled, as there is room for and then some. */
function crowd(target: (kind: DecisionKind, n: number) => DecisionTarget, kind: DecisionKind) {
  for (let n = 1; n <= 70; n++) decideAndFail(target(kind, n));
}

const unreadable = { look: async (): Promise<null> => Promise.reject(new Error("unreachable")), open: () => true };

test("a request shut until known is never let go to make room: 70 later decisions of each kind leave it shut, and only a look goes", async () => {
  const target = session();
  const shut = target("permission", 0);
  decideAndFail(shut);
  await flight.lookAgain(shut, unreadable).catch(() => undefined);
  assert.equal(flight.takeDecision(shut), false, "shut until known");
  crowd(target, "permission");
  crowd(target, "question");
  assert.equal(flight.takeDecision(shut), false, "still shut: nothing has reconciled it");
  assert.equal(flight.takeDecision(shut, true), true, "a look may go");
  flight.releaseDecision(shut);
});

test("a request a decision is on its way for is never let go to make room: listed decided meanwhile and then open again, it was taken back", async () => {
  const target = session();
  const out = target("question", 0);
  assert.equal(flight.takeDecision(out), true);
  // The session's state lists it decided while the decision is out: perhaps a moment the device takes back.
  flight.noteRecord(out, false);
  crowd(target, "question");
  // Given up on: the device lists it decided.
  await flight.lookAgain(out, { look: async () => ({ open: false }), open: (record) => record.open }).catch(() => undefined);
  flight.releaseDecision(out);
  assert.equal(flight.takeDecision(out), false, "shut as listed decided");
  // The session's state lists it open again: taken back, so it may be decided again.
  flight.noteRecord(out, true);
  assert.equal(flight.takeDecision(out), true, "taken back, by what the session's state said while it was out");
  flight.releaseDecision(out);
});

test("one kind's decisions make room among their own: a question listed decided is not pushed out by permissions, and is by questions", () => {
  const target = session();
  const kept = target("question", 0);
  decideAndFail(kept);
  flight.noteRefused(kept);
  flight.noteRecord(kept, false);
  assert.equal(flight.takeDecision(kept), false, "shut as listed decided");
  crowd(target, "permission");
  assert.equal(flight.takeDecision(kept), false, "permissions make room among their own");
  crowd(target, "question");
  // Listed decided by the session's state, its record stands for it: let go, nothing is decided again unless it lists it open.
  assert.equal(flight.takeDecision(kept), true, "its own kind's later decisions push it out");
  flight.releaseDecision(kept);
});
