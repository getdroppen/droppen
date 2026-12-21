// A question card's draft kept by request (`features/sessions/question-draft.ts`),
// the scan of every machine's keys it sweeps with (`lib/machines/storage.ts`
// `machineKeysNamed`), and the removal of the drafts kept by call before it.
//
// Pages are played by views of one store: either all reading the same one
// (`MemoryStorage`), or each reading its own copy until the browser catches it
// up (`Pages`), as a browser's pages do. The clock is a number passed in, and
// any call can be made to throw.
//
// A real DOM first, before the modules load: a module that listened for
// `storage` events would be listening to this window.
import assert from "node:assert/strict";
import test, { after } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window } = installJsdom();
after(() => (window as unknown as { close(): void }).close());

const {
  REQUEST_DRAFT_KEPT_MS,
  readRequestDraft,
  removeCallDrafts,
  removeRequestDraft,
  requestDraftKey,
  sweepRequestDrafts,
  writeRequestDraft,
} = await import("../src/features/sessions/question-draft.js");
const { EMPTY_DRAFT, togglePick, typeOther } = await import("../src/features/sessions/session-questions.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const { machineKeysNamed } = await import("../src/lib/machines/storage.js");
const { MemoryStorage } = await import("./storage.js");
type ListableStorage = import("../src/lib/machines/storage.js").ListableStorage;
type QuestionDraft = import("../src/features/sessions/session-questions.js").QuestionDraft;

const DAY = 24 * 60 * 60 * 1000;
/** The clock when a test starts: any fixed time. */
const T0 = Date.UTC(2026, 11, 1);
const session = { source: "claude", id: "s1" };
const green: QuestionDraft = { picked: { 0: [1] }, other: {} };
const blue: QuestionDraft = { picked: {}, other: { 0: "blue, please" } };
const KEY = requestDraftKey(LOCAL, session, "r1");

/** What a draft reads back as, written at `writtenAt`. */
const drawn = (draft: QuestionDraft, writtenAt: number) => ({ state: "draft", draft, writtenAt });

/** A stored value as a request's draft is written, by hand. */
const stored = (writtenAt: number, other: Record<string, string> = { 0: "typed" }) =>
  JSON.stringify({ version: 1, writtenAt, picked: {}, other });

/** A call's draft's key, as the builds before drafts were kept by request wrote it. */
const callDraftKey = (machine: string, of: { source: string; id: string }, toolUseId: string) =>
  `${machine === LOCAL ? "rh." : `rh.m/${encodeURIComponent(machine)}/`}question.${of.source}.${of.id}.${toolUseId}`;

/**
 * One browser's `localStorage` as its pages see it: each page reads its own
 * copy, and sees what another wrote only once the browser has caught it up
 * (`sync`). A write goes to the page's copy and to the browser's at once.
 */
class Pages {
  readonly truth = new Map<string, string>();

  page(): Page {
    return new Page(this.truth);
  }
}

class Page implements ListableStorage {
  private copy: Map<string, string>;

  constructor(private readonly truth: Map<string, string>) {
    this.copy = new Map(truth);
  }

  get length(): number {
    return this.copy.size;
  }

  key(index: number): string | null {
    return [...this.copy.keys()][index] ?? null;
  }

  getItem(key: string): string | null {
    return this.copy.get(key) ?? null;
  }

  setItem(key: string, value: string): void {
    this.copy.set(key, value);
    this.truth.set(key, value);
  }

  removeItem(key: string): void {
    this.copy.delete(key);
    this.truth.delete(key);
  }

  /** The browser catches this page up with every page's writes. */
  sync(): void {
    this.copy = new Map(this.truth);
  }
}

/** Which calls of a {@link faulty} storage throw. */
interface Faults {
  get?: (key: string) => boolean;
  set?: (key: string) => boolean;
  remove?: (key: string) => boolean;
  list?: boolean;
}

/** `storage`, with the calls `faults` names throwing, and every call kept in `calls` in order. */
function faulty(storage: ListableStorage, faults: Faults = {}): ListableStorage & { calls: string[] } {
  const calls: string[] = [];
  const fail = (what: string) => {
    throw new Error(`${what}: blocked`);
  };
  return {
    calls,
    get length() {
      calls.push("length");
      if (faults.list) fail("length");
      return storage.length;
    },
    key(index) {
      calls.push(`key ${index}`);
      if (faults.list) fail("key");
      return storage.key(index);
    },
    getItem(key) {
      calls.push(`get ${key}`);
      if (faults.get?.(key)) fail("getItem");
      return storage.getItem(key);
    },
    setItem(key, value) {
      calls.push(`set ${key}`);
      if (faults.set?.(key)) fail("setItem");
      storage.setItem(key, value);
    },
    removeItem(key) {
      calls.push(`remove ${key}`);
      if (faults.remove?.(key)) fail("removeItem");
      storage.removeItem(key);
    },
  };
}

test("a request's key names its machine, its session and its request, and meets no other's", () => {
  assert.equal(KEY, "rh.question-draft/claude/s1/r1");
  assert.equal(requestDraftKey("m-a", session, "r1"), "rh.m/m-a/question-draft/claude/s1/r1");
  assert.equal(requestDraftKey("m/b.c", session, "r1"), "rh.m/m%2Fb.c/question-draft/claude/s1/r1");
  const keys = [
    KEY,
    requestDraftKey(LOCAL, session, "r2"),
    requestDraftKey(LOCAL, { source: "claude", id: "s2" }, "r1"),
    requestDraftKey(LOCAL, { source: "codex", id: "s1" }, "r1"),
    requestDraftKey("m-a", session, "r1"),
    // A `/` inside a part does not make two requests' keys meet.
    requestDraftKey(LOCAL, { source: "claude", id: "a/b" }, "c"),
    requestDraftKey(LOCAL, { source: "claude", id: "a" }, "b/c"),
  ];
  assert.equal(new Set(keys).size, keys.length);
  // Nor a call's key from before.
  for (const key of keys) assert.ok(!key.startsWith("rh.question.") && !key.includes("/question."), key);
});

test("the keeping time is 7 days", () => {
  assert.equal(REQUEST_DRAFT_KEPT_MS, 7 * DAY);
});

test("a read tells a missing key, a draft and an unreadable one apart", () => {
  const storage = new MemoryStorage();
  assert.deepEqual(readRequestDraft(storage, KEY), { state: "none" });

  const draft = typeOther(togglePick(EMPTY_DRAFT, 0, 1, true), 1, "no cheese", false);
  writeRequestDraft(storage, KEY, draft, T0);
  assert.deepEqual(readRequestDraft(storage, KEY), drawn({ picked: { 0: [1] }, other: { 1: "no cheese" } }, T0));

  const unreadable = {
    "not JSON": "plain text",
    "JSON null": "null",
    "an array": "[]",
    "a newer version": JSON.stringify({ version: 2, writtenAt: T0, picked: {}, other: {} }),
    "no version": JSON.stringify({ writtenAt: T0, picked: {}, other: {} }),
    "no time": JSON.stringify({ version: 1, picked: {}, other: { 0: "x" } }),
    "a time that is not a number": JSON.stringify({ version: 1, writtenAt: "yesterday", picked: {}, other: {} }),
    "no picks": JSON.stringify({ version: 1, writtenAt: T0, other: {} }),
    "picks that are a list": JSON.stringify({ version: 1, writtenAt: T0, picked: [], other: {} }),
    "no text": JSON.stringify({ version: 1, writtenAt: T0, picked: {} }),
    "the call's draft from before": JSON.stringify({ version: 1, picked: { 0: [1] }, other: {} }),
  };
  for (const [what, value] of Object.entries(unreadable)) {
    storage.setItem(KEY, value);
    assert.deepEqual(readRequestDraft(storage, KEY), { state: "unreadable" }, what);
  }

  // Storage that throws is unreadable too, not empty.
  writeRequestDraft(storage, KEY, green, T0);
  const throwing = faulty(storage, { get: () => true });
  assert.deepEqual(readRequestDraft(throwing, KEY), { state: "unreadable" });

  // An entry that is no question's is skipped: the rest is still the draft.
  storage.setItem(KEY, JSON.stringify({ version: 1, writtenAt: T0, picked: { x: [1], 1: [-1], 2: [0] }, other: { 0: 2, 3: "kept" } }));
  assert.deepEqual(readRequestDraft(storage, KEY), drawn({ picked: { 2: [0] }, other: { 3: "kept" } }, T0));
});

test("a draft with nothing picked or typed removes its key rather than storing an empty one", () => {
  const storage = new MemoryStorage();
  writeRequestDraft(storage, KEY, EMPTY_DRAFT, T0);
  assert.deepEqual(storage.snapshot(), {}, "nothing written for an empty draft");

  writeRequestDraft(storage, KEY, blue, T0);
  assert.equal(storage.values.has(KEY), true);
  writeRequestDraft(storage, KEY, typeOther(EMPTY_DRAFT, 0, "", false), T0 + 1);
  assert.deepEqual(storage.snapshot(), {}, "emptied: the key is gone");
  assert.deepEqual(readRequestDraft(storage, KEY), { state: "none" });

  // Empty entries of a draft that is not empty are not stored.
  writeRequestDraft(storage, KEY, { picked: { 0: [], 1: [2] }, other: { 0: "", 1: "x" } }, T0);
  assert.deepEqual(JSON.parse(storage.getItem(KEY)!), { version: 1, writtenAt: T0, picked: { 1: [2] }, other: { 1: "x" } });
});

test("the last write wins, whichever page writes it", () => {
  // Pages reading one store.
  const shared = new MemoryStorage();
  const [a, b] = [shared, shared];
  writeRequestDraft(a, KEY, green, T0);
  writeRequestDraft(b, KEY, blue, T0 + 5);
  assert.deepEqual(readRequestDraft(a, KEY), drawn(blue, T0 + 5));
  writeRequestDraft(a, KEY, EMPTY_DRAFT, T0 + 9);
  assert.deepEqual(readRequestDraft(b, KEY), { state: "none" }, "emptied on one page is gone on every page");

  // Pages each reading their own copy.
  const browser = new Pages();
  const [pa, pb, pc] = [browser.page(), browser.page(), browser.page()];
  writeRequestDraft(pa, KEY, green, T0);
  assert.deepEqual(readRequestDraft(pb, KEY), { state: "none" }, "not caught up yet");
  writeRequestDraft(pb, KEY, blue, T0 + 5);
  assert.deepEqual(readRequestDraft(pa, KEY), drawn(green, T0), "its own copy until caught up");
  for (const page of [pa, pb, pc]) {
    page.sync();
    assert.deepEqual(readRequestDraft(page, KEY), drawn(blue, T0 + 5));
  }
});

test("a write that throws throws nothing, and leaves what was stored", () => {
  const storage = new MemoryStorage();
  writeRequestDraft(storage, KEY, green, T0);
  const blocked = faulty(storage, { set: () => true, remove: () => true });
  assert.doesNotThrow(() => writeRequestDraft(blocked, KEY, blue, T0 + 1));
  assert.doesNotThrow(() => writeRequestDraft(blocked, KEY, EMPTY_DRAFT, T0 + 1));
  assert.doesNotThrow(() => removeRequestDraft(blocked, KEY));
  assert.deepEqual(readRequestDraft(storage, KEY), drawn(green, T0));
});

test("removing a request's draft removes its key and no other", () => {
  const others = {
    [requestDraftKey(LOCAL, session, "r2")]: stored(T0),
    [requestDraftKey(LOCAL, { source: "claude", id: "s2" }, "r1")]: stored(T0),
    [requestDraftKey("m-a", session, "r1")]: stored(T0),
    [callDraftKey(LOCAL, session, "toolu_1")]: JSON.stringify({ version: 1, picked: {}, other: { 0: "the call's" } }),
    "rh.draft.claude.s1": '{"version":1,"text":"composer","revision":"r"}',
  };
  const storage = new MemoryStorage({ ...others, [KEY]: stored(T0) });
  removeRequestDraft(storage, KEY);
  assert.deepEqual(storage.snapshot(), new MemoryStorage(others).snapshot());

  // Whatever it holds.
  storage.setItem(KEY, "not JSON");
  removeRequestDraft(storage, KEY);
  assert.equal(storage.values.has(KEY), false);
});

test("the sweep removes a draft last written more than 7 days ago, and keeps the rest", () => {
  const at = (request: string) => requestDraftKey(LOCAL, session, request);
  const storage = new MemoryStorage({
    [at("long-gone")]: stored(T0 - 30 * DAY),
    [at("a-moment-past")]: stored(T0 - 1),
    [at("on-the-dot")]: stored(T0),
    [at("a-moment-short")]: stored(T0 + 1),
    [at("from-the-future")]: stored(T0 + 30 * DAY),
  });
  // 7 days after T0.
  sweepRequestDrafts(storage, T0 + REQUEST_DRAFT_KEPT_MS);
  assert.deepEqual(Object.keys(storage.snapshot()).sort(), [at("a-moment-short"), at("from-the-future"), at("on-the-dot")].sort());
});

test("the sweep leaves a draft it cannot read", () => {
  const at = (request: string) => requestDraftKey(LOCAL, session, request);
  const now = T0 + 30 * DAY;
  const unreadable = {
    [at("not-json")]: "plain text",
    [at("newer")]: JSON.stringify({ version: 2, writtenAt: T0, picked: {}, other: { 0: "x" } }),
    [at("no-time")]: JSON.stringify({ version: 1, picked: {}, other: { 0: "x" } }),
    [at("throws")]: stored(T0),
  };
  const memory = new MemoryStorage({ ...unreadable, [at("expired")]: stored(T0) });
  const storage = faulty(memory, { get: (key) => key === at("throws") });
  sweepRequestDrafts(storage, now);
  assert.deepEqual(memory.snapshot(), new MemoryStorage(unreadable).snapshot());
});

test("the sweep reaches every machine's request drafts, and no key that is not one", () => {
  const expired = stored(T0 - 30 * DAY);
  const drafts = [
    requestDraftKey(LOCAL, session, "r1"),
    requestDraftKey("m-a", session, "r1"),
    requestDraftKey("m/b.c", { source: "codex", id: "s9" }, "r7"),
  ];
  // Every other key holds a request draft's value, long expired: a sweep
  // that looked at it would take it.
  const untouched = Object.fromEntries(
    [
      // The call's drafts from before, local and another machine's.
      callDraftKey(LOCAL, session, "toolu_1"),
      callDraftKey("m-a", session, "toolu_1"),
      // A machine's other things, and this browser's own.
      "rh.draft.claude.s1",
      "rh.m/m-a/draft.claude.s1",
      "rh.hub.session",
      "rh.theme",
      // Near misses: a name that only starts alike, the prefix further in, no `rh.`, no name.
      "rh.question-drafts/claude/s1/r1",
      "rh.question-draft",
      "rh.draft.question-draft/claude/s1/r1",
      "rh.m/m-a/draft.question-draft/claude/s1/r1",
      "question-draft/claude/s1/r1",
      "rh.m/question-draft/claude/s1/r1",
      "other",
    ].map((key) => [key, expired]),
  );
  const storage = new MemoryStorage({ ...untouched, ...Object.fromEntries(drafts.map((key) => [key, expired])) });
  sweepRequestDrafts(storage, T0);
  assert.deepEqual(storage.snapshot(), new MemoryStorage(untouched).snapshot());
});

test("a scan for the request drafts and a scan for the call's drafts never meet", () => {
  const requests = [requestDraftKey(LOCAL, session, "r1"), requestDraftKey("m-a", session, "r1"), requestDraftKey("m/b.c", session, "r1")];
  const calls = [callDraftKey(LOCAL, session, "toolu_1"), callDraftKey("m-a", session, "toolu_1"), callDraftKey("m/b.c", session, "toolu_1")];
  const storage = new MemoryStorage(Object.fromEntries([...requests, ...calls, "rh.draft.claude.s1"].map((key) => [key, "x"])));
  assert.deepEqual(machineKeysNamed(storage, "question-draft/").sort(), [...requests].sort());
  assert.deepEqual(machineKeysNamed(storage, "question.").sort(), [...calls].sort());
});

test("the call's drafts from before go, on every machine and whatever they hold, and no other key", () => {
  const calls = {
    [callDraftKey(LOCAL, session, "toolu_1")]: JSON.stringify({ version: 1, picked: { 0: [1] }, other: {} }),
    [callDraftKey("m-a", session, "toolu_1")]: "not JSON",
    [callDraftKey("m/b.c", { source: "codex", id: "s9" }, "toolu_7")]: stored(T0),
    "rh.question.": "",
  };
  const untouched = {
    // Every request's draft, fresh or not, here or on another machine.
    [KEY]: stored(T0),
    [requestDraftKey("m-a", session, "r1")]: stored(T0 - 30 * DAY),
    [requestDraftKey("m/b.c", session, "r1")]: "not JSON",
    // A machine's other things, and this browser's own.
    "rh.draft.claude.s1": '{"version":1,"text":"composer","revision":"r"}',
    "rh.m/m-a/draft.claude.s1": "x",
    "rh.hub.session": "x",
    "rh.theme": "dark",
    // Near misses: a name that only starts alike, the prefix further in, a machine named like it, no `rh.`.
    "rh.questions.claude.s1.toolu_1": "x",
    "rh.question": "x",
    "rh.draft.question.claude.s1.toolu_1": "x",
    "rh.m/m-a/draft.question.claude.s1.toolu_1": "x",
    "rh.m/question./draft.claude.s1": "x",
    "question.claude.s1.toolu_1": "x",
    other: "x",
  };
  const storage = new MemoryStorage({ ...calls, ...untouched });
  removeCallDrafts(storage);
  assert.deepEqual(storage.snapshot(), new MemoryStorage(untouched).snapshot());
});

test("the call's drafts are all listed before one is removed, so none is stepped over", () => {
  // `MemoryStorage.key(index)` is live: a key removed shifts the next ones down.
  const entries: Record<string, string> = {};
  for (let i = 0; i < 12; i++) {
    entries[callDraftKey(LOCAL, session, `toolu_${i}`)] = "x";
    entries[requestDraftKey(LOCAL, session, `kept-${i}`)] = stored(T0);
  }
  const memory = new MemoryStorage(entries);
  const storage = faulty(memory);
  removeCallDrafts(storage);
  assert.deepEqual(
    Object.keys(memory.snapshot()).sort(),
    Object.keys(entries)
      .filter((key) => key.includes("/kept-"))
      .sort(),
  );
  const lastListed = storage.calls.findLastIndex((call) => call === "length" || call.startsWith("key "));
  const firstRemoved = storage.calls.findIndex((call) => call.startsWith("remove "));
  assert.ok(firstRemoved > lastListed, "every key listed first");
  assert.ok(!storage.calls.some((call) => call.startsWith("get ") || call.startsWith("set ")), "nothing read or written: removed whatever it holds");
});

test("removing the call's drafts with no storage, or storage that cannot list or remove, throws nothing", () => {
  assert.doesNotThrow(() => removeCallDrafts(null));
  const first = callDraftKey(LOCAL, session, "toolu_1");
  const second = callDraftKey(LOCAL, session, "toolu_2");
  const memory = new MemoryStorage({ [first]: "x", [second]: "x" });
  assert.doesNotThrow(() => removeCallDrafts(faulty(memory, { list: true })));
  assert.equal(memory.values.size, 2);
  // A removal that throws stops nothing after it.
  assert.doesNotThrow(() => removeCallDrafts(faulty(memory, { remove: (key) => key === first })));
  assert.deepEqual(Object.keys(memory.snapshot()), [first]);
});

test("the sweep lists every key before it removes one, so it steps over none", () => {
  // `MemoryStorage.key(index)` is live: a key removed shifts the next ones down.
  const entries: Record<string, string> = {};
  for (let i = 0; i < 12; i++) {
    entries[requestDraftKey(LOCAL, session, `gone-${i}`)] = stored(T0 - 30 * DAY);
    entries[requestDraftKey(LOCAL, session, `kept-${i}`)] = stored(T0);
  }
  const memory = new MemoryStorage(entries);
  const storage = faulty(memory);
  sweepRequestDrafts(storage, T0 + DAY);
  assert.deepEqual(
    Object.keys(memory.snapshot()).sort(),
    Object.keys(entries)
      .filter((key) => key.includes("/kept-"))
      .sort(),
  );
  const lastListed = storage.calls.findLastIndex((call) => call === "length" || call.startsWith("key "));
  const firstRemoved = storage.calls.findIndex((call) => call.startsWith("remove "));
  assert.ok(firstRemoved > lastListed, "every key listed first");
});

test("a sweep with no storage, or storage that cannot list, does nothing and throws nothing", () => {
  assert.doesNotThrow(() => sweepRequestDrafts(null, T0));
  const memory = new MemoryStorage({ [KEY]: stored(T0 - 30 * DAY) });
  assert.doesNotThrow(() => sweepRequestDrafts(faulty(memory, { list: true }), T0));
  assert.equal(memory.values.has(KEY), true);
  // A removal that throws stops nothing after it.
  const second = requestDraftKey(LOCAL, session, "r2");
  memory.setItem(second, stored(T0 - 30 * DAY));
  assert.doesNotThrow(() => sweepRequestDrafts(faulty(memory, { remove: (key) => key === KEY }), T0));
  assert.deepEqual(Object.keys(memory.snapshot()), [KEY]);
});

test("three pages sweeping at once remove the expired drafts once, and keep a fresh one", () => {
  const browser = new Pages();
  const [a, b, c] = [browser.page(), browser.page(), browser.page()];
  const old = requestDraftKey(LOCAL, session, "old");
  a.setItem(old, stored(T0 - 30 * DAY));
  writeRequestDraft(a, KEY, blue, T0);
  for (const page of [b, c]) page.sync();
  for (const page of [a, b, c]) assert.doesNotThrow(() => sweepRequestDrafts(page, T0 + DAY));
  assert.deepEqual([...browser.truth.keys()], [KEY]);
  assert.deepEqual(readRequestDraft(c, KEY), drawn(blue, T0));
});

test("known limitation: a page sweeping from an old copy can take a draft another page has just written again", () => {
  // There is no transaction between pages. A draft left 7 days, written
  // again by one page in the moment another page, not caught up, sweeps:
  // the sweep goes by what its own copy holds.
  const browser = new Pages();
  const [a, b] = [browser.page(), browser.page()];
  writeRequestDraft(a, KEY, green, T0);
  b.sync();
  writeRequestDraft(a, KEY, blue, T0 + 8 * DAY);
  sweepRequestDrafts(b, T0 + 8 * DAY);
  assert.equal(browser.truth.has(KEY), false, "taken");
  // Caught up, it keeps it.
  writeRequestDraft(a, KEY, blue, T0 + 8 * DAY);
  b.sync();
  sweepRequestDrafts(b, T0 + 8 * DAY);
  assert.deepEqual(readRequestDraft(b, KEY), drawn(blue, T0 + 8 * DAY));
});

test("a storage event changes nothing: no draft rewritten, none removed", () => {
  localStorage.clear();
  const second = requestDraftKey("m-a", session, "r2");
  writeRequestDraft(localStorage, KEY, green, T0);
  writeRequestDraft(localStorage, second, blue, T0 - 30 * DAY);
  const everything = () => Object.fromEntries(machineKeysNamed(localStorage, "").map((key) => [key, localStorage.getItem(key)]));
  const before = everything();
  assert.equal(Object.keys(before).length, 2);
  const writes: string[] = [];
  const { setItem, removeItem, clear } = Storage.prototype;
  Storage.prototype.setItem = function (key: string, value: string) {
    writes.push(`set ${key}`);
    setItem.call(this, key, value);
  };
  Storage.prototype.removeItem = function (key: string) {
    writes.push(`remove ${key}`);
    removeItem.call(this, key);
  };
  Storage.prototype.clear = function () {
    writes.push("clear");
    clear.call(this);
  };
  try {
    // Another page wrote, removed, emptied everything.
    const events = [
      { key: KEY, oldValue: localStorage.getItem(KEY), newValue: stored(T0 + 1, { 0: "theirs" }) },
      { key: second, oldValue: localStorage.getItem(second), newValue: null },
      { key: null, oldValue: null, newValue: null },
    ];
    for (const init of events) window.dispatchEvent(new window.StorageEvent("storage", { ...init, storageArea: localStorage }));
  } finally {
    Object.assign(Storage.prototype, { setItem, removeItem, clear });
  }
  assert.deepEqual(writes, []);
  assert.deepEqual(everything(), before);
  localStorage.clear();
});
