import assert from "node:assert/strict";
import test from "node:test";
import {
  clearQuestionDraft,
  clearSentDraft,
  noteDraftSent,
  questionDraftKey,
  readQuestionDraft,
  writeQuestionDraft,
} from "../src/features/sessions/question-draft.js";
import { EMPTY_DRAFT, togglePick, typeOther } from "../src/features/sessions/session-questions.js";
import type { DraftStorage } from "../src/features/sessions/session-draft.js";
import { LOCAL } from "../src/lib/machines/key.js";
import { MemoryStorage } from "./storage.js";

const session = { source: "claude", id: "s1" };
const key = questionDraftKey(LOCAL, session, "toolu_1");

test("a card's draft is kept, and is its own per call and per session", () => {
  const storage = new MemoryStorage();
  const sibling = questionDraftKey(LOCAL, session, "toolu_2");
  const elsewhere = questionDraftKey(LOCAL, { source: "claude", id: "s2" }, "toolu_1");

  const draft = typeOther(togglePick(EMPTY_DRAFT, 0, 1, true), 1, "no cheese", false);
  writeQuestionDraft(storage, key, draft);
  writeQuestionDraft(storage, sibling, typeOther(EMPTY_DRAFT, 0, "other card", false));

  const back = readQuestionDraft(storage, key);
  assert.deepEqual(back.other, draft.other);
  assert.deepEqual(back.picked[0], [1]);
  // Empty per-question entries are not stored; they read back as none.
  assert.equal(back.picked[1], undefined);
  assert.deepEqual(readQuestionDraft(storage, sibling), { picked: {}, other: { 0: "other card" } });
  assert.deepEqual(readQuestionDraft(storage, elsewhere), EMPTY_DRAFT);
  // The same call on two machines does not meet either.
  assert.notEqual(questionDraftKey("m2", session, "toolu_1"), key);
});

test("a draft with nothing picked or typed removes its key instead of storing an empty one", () => {
  const storage = new MemoryStorage();
  writeQuestionDraft(storage, key, typeOther(EMPTY_DRAFT, 0, "typed", false));
  assert.equal(storage.values.has(key), true);

  writeQuestionDraft(storage, key, typeOther(EMPTY_DRAFT, 0, "", false));
  assert.equal(storage.values.has(key), false);
});

test("reading an unknown, malformed or foreign value is an empty draft", () => {
  const storage = new MemoryStorage({
    "plain": "plain text",
    "json": JSON.stringify({ picked: {} }),
    "wrong-version": JSON.stringify({ version: 2, picked: {}, other: {} }),
    "bad-index": JSON.stringify({ version: 1, picked: { x: [1] }, other: { 0: 2 } }),
  });
  for (const name of ["plain", "json", "wrong-version", "bad-index", "missing"]) {
    assert.deepEqual(readQuestionDraft(storage, name), EMPTY_DRAFT, name);
  }
});

test("clearing removes the key, and unavailable storage never throws", () => {
  const storage = new MemoryStorage();
  writeQuestionDraft(storage, key, typeOther(EMPTY_DRAFT, 0, "typed", false));
  clearQuestionDraft(storage, key);
  assert.equal(storage.values.has(key), false);

  const blocked: DraftStorage = {
    getItem: () => {
      throw new Error("blocked");
    },
    setItem: () => {
      throw new Error("blocked");
    },
    removeItem: () => {
      throw new Error("blocked");
    },
  };
  assert.deepEqual(readQuestionDraft(blocked, "k"), EMPTY_DRAFT);
  assert.doesNotThrow(() => writeQuestionDraft(blocked, "k", typeOther(EMPTY_DRAFT, 0, "x", false)));
  assert.doesNotThrow(() => clearQuestionDraft(blocked, "k"));
});

test("a draft is removed only by its own request: the same call asked again keeps the new request's", () => {
  const storage = new MemoryStorage();
  writeQuestionDraft(storage, key, typeOther(EMPTY_DRAFT, 0, "for the new one", false), "req-new");
  // The old request settled, or its card emptied: neither takes the new one's draft.
  clearQuestionDraft(storage, key, "req-old");
  writeQuestionDraft(storage, key, EMPTY_DRAFT, "req-old");
  assert.equal(storage.values.has(`${key}#req-new`), true);
  assert.deepEqual(readQuestionDraft(storage, key, "req-new").other, { 0: "for the new one" });
  assert.deepEqual(readQuestionDraft(storage, key, "req-old"), EMPTY_DRAFT, "nor is it read as the old one's");

  clearQuestionDraft(storage, key, "req-new");
  assert.equal(storage.values.has(`${key}#req-new`), false, "its own request's settling removes it");

  // One stored before drafts named their request is read as any request's, and so cleared by any.
  storage.setItem(key, JSON.stringify({ version: 1, picked: {}, other: { 0: "older" } }));
  clearQuestionDraft(storage, key, "req-old");
  assert.equal(storage.values.has(key), false);
});

test("the same call asked again: an old request's card writing on keeps off the new request's draft, and settling takes only its own", () => {
  const storage = new MemoryStorage();
  const fresh = typeOther(EMPTY_DRAFT, 0, "written for the new request", false);
  writeQuestionDraft(storage, key, fresh, "req-new");
  // A pane that has not had the new record yet edits the old request on.
  writeQuestionDraft(storage, key, typeOther(EMPTY_DRAFT, 0, "still on the old one", false), "req-old");
  assert.deepEqual(readQuestionDraft(storage, key, "req-new").other, fresh.other, "the new request's draft is untouched");
  assert.deepEqual(readQuestionDraft(storage, key, "req-old").other, { 0: "still on the old one" });
  clearQuestionDraft(storage, key, "req-old");
  assert.deepEqual(readQuestionDraft(storage, key, "req-new").other, fresh.other, "and survives the old request settling");
  assert.deepEqual(readQuestionDraft(storage, key, "req-old"), EMPTY_DRAFT);
});

test("a draft stored on the call's key before requests had their own is still read, and moves to its request's when written", () => {
  const named = new MemoryStorage({ [key]: JSON.stringify({ version: 1, requestId: "req-1", picked: {}, other: { 0: "kept" } }) });
  assert.deepEqual(readQuestionDraft(named, key, "req-1").other, { 0: "kept" });
  assert.deepEqual(readQuestionDraft(named, key, "req-2"), EMPTY_DRAFT, "another request's");
  writeQuestionDraft(named, key, typeOther(EMPTY_DRAFT, 0, "kept, and more", false), "req-1");
  assert.equal(named.values.has(key), false, "moved off the call's key");
  assert.deepEqual(readQuestionDraft(named, key, "req-1").other, { 0: "kept, and more" });

  const unnamed = new MemoryStorage({ [key]: JSON.stringify({ version: 1, picked: { 0: [1] }, other: {} }) });
  assert.deepEqual(readQuestionDraft(unnamed, key, "req-9").picked, { 0: [1] }, "one naming no request is any request's");
});

/** Storage that is full: nothing new can be written, what is there stays. */
class FullStorage extends MemoryStorage {
  override setItem(): void {
    throw new DOMException("quota exceeded", "QuotaExceededError");
  }
}

test("a draft on the call's key that cannot be moved (storage full) stays where it was, and is read back", () => {
  const storage = new FullStorage({ [key]: JSON.stringify({ version: 1, requestId: "req-1", picked: {}, other: { 0: "kept" } }) });
  writeQuestionDraft(storage, key, typeOther(EMPTY_DRAFT, 0, "kept, and more", false), "req-1");
  assert.deepEqual(readQuestionDraft(storage, key, "req-1").other, { 0: "kept" }, "drawn again, the draft as it was last stored");
});

test("a draft on the call's key whose owner cannot be read is not removed for another request's", () => {
  const stored = JSON.stringify({ version: 1, requestId: "req-1", picked: {}, other: { 0: "kept" } });
  let unreadable = 1;
  const storage = new MemoryStorage({ [key]: stored });
  const flaky: DraftStorage = {
    getItem: (name) => {
      if (name === key && unreadable-- > 0) throw new DOMException("busy", "InvalidStateError");
      return storage.getItem(name);
    },
    setItem: (name, value) => storage.setItem(name, value),
    removeItem: (name) => storage.removeItem(name),
  };
  writeQuestionDraft(flaky, key, typeOther(EMPTY_DRAFT, 0, "for the new request", false), "req-2");
  assert.equal(storage.values.get(key), stored, "the call's key is kept");
  assert.deepEqual(readQuestionDraft(storage, key, "req-1").other, { 0: "kept" });
});

test("a settled request's draft is cleared only as a decision went with it, per request, with its note", () => {
  const storage = new MemoryStorage();
  writeQuestionDraft(storage, key, typeOther(EMPTY_DRAFT, 0, "Green", false), "req-1");
  clearSentDraft(storage, key, "req-1");
  assert.deepEqual(readQuestionDraft(storage, key, "req-1").other, { 0: "Green" }, "nothing went with it: kept");
  noteDraftSent(storage, key, "req-1");
  writeQuestionDraft(storage, key, typeOther(EMPTY_DRAFT, 0, "Blue", false), "req-1");
  clearSentDraft(storage, key, "req-1");
  assert.deepEqual(readQuestionDraft(storage, key, "req-1").other, { 0: "Blue" }, "written since it went: kept");
  noteDraftSent(storage, key, "req-1");
  clearSentDraft(storage, key, "req-2");
  assert.deepEqual(readQuestionDraft(storage, key, "req-1").other, { 0: "Blue" }, "another request settled: not this one's");
  clearSentDraft(storage, key, "req-1");
  assert.deepEqual(readQuestionDraft(storage, key, "req-1"), EMPTY_DRAFT, "as it went: cleared");
  assert.equal([...storage.values.keys()].some((name) => name.startsWith(key)), false, "and its note with it");
  const blocked: DraftStorage = {
    getItem: () => {
      throw new Error("blocked");
    },
    setItem: () => {
      throw new Error("blocked");
    },
    removeItem: () => {
      throw new Error("blocked");
    },
  };
  assert.doesNotThrow(() => noteDraftSent(blocked, key, "req-1"));
  assert.doesNotThrow(() => clearSentDraft(blocked, key, "req-1"));
});
