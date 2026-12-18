// A machine's offline copy (`lib/hub/mirror.ts`) against a store the test can
// see into: each stream's state is written together with the signed head it
// stands at, in one transaction; a copy read back is drawn at once and
// followed from its own position; what is not this account's, or no longer
// verifies, is never shown; and only the kept sessions stay on the device.
// A session not on the device is waited for while its copy keeps coming —
// with its progress said to whoever listens — and given up on once it stops
// moving, or at a cap.
import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import { type CopyEvents, type CopyFollow, type CopyName, type CopySource, HubCopySource } from "../src/lib/hub/copy-source.js";
import { decodeSignedHead, FMT_FEED_V1, FMT_INDEX_V1, FMT_STATUS_V1, fromHex, generateDeviceKeys, hex, indexStream, MemoryKeyStore, statusStream, streamId } from "../src/lib/e2e/index.js";
import { isStoredCopy, KEPT_OPENED, MachineMirror, metaKey, MIRROR_SCHEMA, mirrorSeal, SESSION_WAIT_CAP_MS, SESSION_WAIT_MS, streamRecordKey } from "../src/lib/hub/mirror.js";
import { copyWindow, type FeedCopy, type IndexState, StreamClient, type SubscriptionProgress } from "../src/lib/hub/streams.js";
import { offlineTransport, type OfflineOptions } from "../src/lib/transport/offline.js";
import { catchUp, FakeKv, FakeStreamLink, flush, makeMachine, type Machine, putCopy, readCopy, readOpened, StreamWriter, until } from "./stream-fixtures.js";

const offlineOpts: OfflineOptions = { user: "cloud:d-1", messages: { readOnly: "read-only copy", noCopy: "no copy", unavailable: "offline" }, machineOnline: () => false };

const row = (id: string, updatedAt: string) => ({ source: "claude", id, title: `t ${id}`, updatedAt, cwd: "/w" });

async function world(machine: Machine, kv: FakeKv, account = "a-1") {
  const link = new FakeStreamLink();
  const client = new StreamClient({ link, machineSignKey: machine.signPublic, epochs: machine.epochs, fetchPage: async () => new Uint8Array(), retryDelay: () => 0 });
  const mirror = new MachineMirror({
    account,
    machine: "m-1",
    source: HubCopySource.over({ mk: machine.mk, client }),
    transact: kv.transact,
    saveDelayMs: { small: 1, session: 1 },
    sessionWaitMs: 500,
  });
  return { link, client, mirror };
}

async function writers(machine: Machine) {
  const index = await StreamWriter.open(machine, await indexStream(machine.mk), FMT_INDEX_V1);
  const status = await StreamWriter.open(machine, await statusStream(machine.mk), FMT_STATUS_V1);
  return { index, status };
}

/** The `sub` frame the link last sent for `writer`'s stream. */
const subFor = (link: FakeStreamLink, writer: StreamWriter) => link.subs().filter((s) => hex(s.stream) === hex(writer.stream)).at(-1);

async function catchUpStream(link: FakeStreamLink, writer: StreamWriter, timeMs?: number) {
  await until(() => subFor(link, writer) !== undefined);
  const sub = subFor(link, writer)!;
  const records = writer.records.slice(sub.fromSeq);
  if (records.length) link.deliver({ type: "recs", ch: sub.ch, stream: writer.stream, records });
  link.deliver({ type: "head", ch: sub.ch, head: await writer.head(timeMs) });
  link.control({ t: "stream_synced", ch: sub.ch, stream: hex(writer.stream), next_seq: writer.seq, exists: true });
}

test("each copy is saved as one record — its state and the signed head it stands at — and read back instantly", async () => {
  const machine = await makeMachine();
  const kv = new FakeKv();
  const w = await writers(machine);
  await w.index.append({ upserts: [row("old", "2026-10-01T00:00:00.000Z"), row("new", "2026-10-14T00:00:00.000Z")], removed: [], asOf: 1 });
  await w.status.append({ asOf: 1, settings: { hostname: "mac" }, accounts: null, quota: null, cli: { claude: "2", codex: null } });

  const first = await world(machine, kv);
  await first.mirror.start();
  assert.equal(first.mirror.hasCopy, false, "nothing on a fresh device");
  await catchUpStream(first.link, w.index, 111_000);
  await catchUpStream(first.link, w.status, 112_000);
  await until(() => first.mirror.hasCopy && first.mirror.status?.state !== null);
  assert.deepEqual(first.mirror.rows()?.map((r) => r.id), ["new", "old"], "newest first");
  assert.equal(first.mirror.freshestMs, 111_000);

  const indexKey = streamRecordKey("a-1", "m-1", hex(w.index.stream));
  await until(() => kv.data.has(indexKey) && kv.data.has(streamRecordKey("a-1", "m-1", hex(w.status.stream))));
  const stored = kv.data.get(indexKey) as { v: number; owner: string; machine: string };
  assert.ok(isStoredCopy(stored), "sealed");
  assert.equal(stored.v, MIRROR_SCHEMA);
  assert.equal(stored.owner, "a-1");
  assert.deepEqual(Object.keys(stored).sort(), ["ct", "iv", "machine", "owner", "v"], "nothing else in the clear");
  const record = (await readCopy<IndexState>(kv, "a-1", "m-1", hex(w.index.stream), "index"))!;
  assert.equal(record.kind, "index");
  const head = decodeSignedHead(fromHex(record.head));
  assert.equal(head.head.nextSeq, 1, "the head is the position of exactly this state");
  assert.equal(hex(head.head.stream), hex(w.index.stream));
  assert.ok(record.state.rows["claude/new"]);
  const writes = kv.txs.filter((t) => t.puts.includes(indexKey));
  assert.ok(writes.length >= 1 && writes.every((t) => t.mode === "readwrite"), "written in a transaction of its own making");
  first.mirror.close();

  // A second load draws from the device before the hub says anything, and
  // asks the hub only for what came after the saved position.
  await w.index.append({ upserts: [row("newer", "2026-10-15T00:00:00.000Z")], removed: ["claude/old"], asOf: 2 });
  const second = await world(machine, kv);
  await second.mirror.start();
  assert.deepEqual(second.mirror.rows()?.map((r) => r.id), ["new", "old"]);
  assert.equal(second.mirror.freshestMs, 111_000, "as of the saved head's own time");
  assert.equal(second.mirror.status?.state?.settings?.hostname, "mac");
  await until(() => subFor(second.link, w.index) !== undefined);
  assert.equal(subFor(second.link, w.index)!.fromSeq, 1);
  await catchUpStream(second.link, w.index, 222_000);
  await until(() => second.mirror.rows()?.[0]?.id === "newer");
  assert.deepEqual(second.mirror.rows()?.map((r) => r.id), ["newer", "new"]);
  second.mirror.close();
});

test("a copy that is not this account's, or whose head no longer verifies, is never shown", async () => {
  const machine = await makeMachine();
  const w = await writers(machine);
  await w.index.append({ upserts: [row("secret", "2026-10-14T00:00:00.000Z")], removed: [] });
  const head = await w.index.head(5_000);
  const forger = await generateDeviceKeys();
  const forgedHead = await w.index.head(5_000, undefined, forger.sign.privateKey);
  const state = { rows: { "claude/secret": row("secret", "2026-10-14T00:00:00.000Z") }, asOf: null };
  const record = (h: Uint8Array) => ({ kind: "index" as const, head: hex(h), state, freshestMs: 5_000, savedAt: 1 });

  // Another account's copy under this account's key: ignored.
  {
    const kv = new FakeKv();
    const theirs = await putCopy(kv, "a-2", "m-1", hex(w.index.stream), record(head));
    kv.data.set(streamRecordKey("a-1", "m-1", hex(w.index.stream)), kv.data.get(theirs));
    kv.data.delete(theirs);
    const { mirror, link } = await world(machine, kv);
    await mirror.start();
    assert.equal(mirror.hasCopy, false);
    assert.equal(subFor(link, w.index)?.fromSeq ?? (await until(() => subFor(link, w.index) !== undefined), subFor(link, w.index)!.fromSeq), 0);
    mirror.close();
  }
  // A head the machine did not sign: ignored, and the stream read from the start.
  {
    const kv = new FakeKv();
    await putCopy(kv, "a-1", "m-1", hex(w.index.stream), record(forgedHead));
    const { mirror, link } = await world(machine, kv);
    await mirror.start();
    assert.equal(mirror.hasCopy, false);
    await until(() => subFor(link, w.index) !== undefined);
    assert.equal(subFor(link, w.index)!.fromSeq, 0);
    mirror.close();
  }
  // Another account's copies on the device are swept when this account opens.
  {
    const kv = new FakeKv();
    await putCopy(kv, "a-2", "m-9", "ab", record(head));
    kv.data.set(metaKey("a-2", "m-9"), { v: MIRROR_SCHEMA, owner: "a-2", machine: "m-9", opened: [] });
    kv.data.set("feed:claude/x", { v: 1 });
    await putCopy(kv, "a-1", "m-1", hex(w.index.stream), record(head));
    const { mirror } = await world(machine, kv);
    await mirror.start();
    assert.equal(mirror.hasCopy, true, "this account's own copy is shown");
    assert.deepEqual([...kv.data.keys()].sort(), ["feed:claude/x", streamRecordKey("a-1", "m-1", hex(w.index.stream))].sort());
    mirror.close();
  }
});

test("sessions: the most recent few are kept warm, an opened one is followed and kept, and the rest are swept in the saving transaction", async () => {
  const machine = await makeMachine();
  const kv = new FakeKv();
  const w = await writers(machine);
  const ids = ["s1", "s2", "s3", "s4", "s5", "s6", "s7"];
  await w.index.append({ upserts: ids.map((id, i) => row(id, `2026-10-${String(10 + i).padStart(2, "0")}T00:00:00.000Z`)), removed: [] });
  const sessions = new Map<string, StreamWriter>();
  for (const id of ids) {
    const writer = await StreamWriter.open(machine, await streamId(machine.mk, "claude", id), FMT_FEED_V1);
    await writer.append({ fromIndex: 0, items: [{ kind: "user", text: `hello ${id}` }], endIndex: 1, fp: "f1", prefixFp: "p0" });
    sessions.set(id, writer);
  }
  // A stale copy of a session nobody keeps any more.
  const staleKey = streamRecordKey("a-1", "m-1", "00".repeat(32));
  await putCopy(kv, "a-1", "m-1", "00".repeat(32), { kind: "session", head: "", state: {}, freshestMs: 0, savedAt: 0 });

  const { mirror, link } = await world(machine, kv);
  await mirror.start();
  await catchUpStream(link, w.index);
  await until(() => mirror.hasCopy);
  // The five newest (s3…s7) are followed without anybody asking.
  const warm = ["s3", "s4", "s5", "s6", "s7"];
  await until(() => warm.every((id) => subFor(link, sessions.get(id)!) !== undefined));
  assert.equal(subFor(link, sessions.get("s1")!), undefined, "an old session nobody opened is not");
  for (const id of warm) await catchUpStream(link, sessions.get(id)!);
  await until(() => warm.every((id) => mirror.sessionNow("claude", id) !== null));

  // Opening s1 (offline or live) follows it and keeps it.
  mirror.touch("claude", "s1");
  await until(() => subFor(link, sessions.get("s1")!) !== undefined);
  await catchUpStream(link, sessions.get("s1")!);
  const s1Key = streamRecordKey("a-1", "m-1", hex(sessions.get("s1")!.stream));
  await until(() => kv.data.has(s1Key));
  const record = (await readCopy<FeedCopy>(kv, "a-1", "m-1", hex(sessions.get("s1")!.stream), "session"))!;
  assert.equal(record.kind, "session");
  assert.equal(record.source, "claude");
  assert.equal(record.id, "s1");
  assert.equal(decodeSignedHead(fromHex(record.head)).head.nextSeq, 1);
  assert.deepEqual(record.state.items, [{ kind: "user", text: "hello s1" }]);
  // The copy, the opened list and the sweep: one transaction.
  const tx = kv.txs.find((t) => t.puts.includes(s1Key))!;
  assert.ok(tx.puts.includes(metaKey("a-1", "m-1")), "the opened list rides in the same transaction");
  assert.ok(!kv.data.has(staleKey), "a copy nobody keeps is swept");
  assert.deepEqual((await readOpened(kv, "a-1", "m-1")).map((o) => o.id), ["s1"]);
  mirror.close();

  // Next load: an opened session's copy is there before the hub answers.
  const again = await world(machine, kv);
  await again.mirror.start();
  const copy = await again.mirror.session("claude", "s1", 0);
  assert.deepEqual(copy?.state.items, [{ kind: "user", text: "hello s1" }]);
  assert.equal(copy?.seq, 1);
  again.mirror.close();
});

test("a session with no copy on the device waits for the hub, and one the hub has not got answers null", async () => {
  const machine = await makeMachine();
  const kv = new FakeKv();
  const { mirror, link } = await world(machine, kv);
  await mirror.start();
  const writer = await StreamWriter.open(machine, await streamId(machine.mk, "codex", "c-1"), FMT_FEED_V1);
  await writer.append({ fromIndex: 0, items: [{ kind: "user", text: "fetched" }], endIndex: 1 });
  const asked = mirror.session("codex", "c-1");
  await until(() => subFor(link, writer) !== undefined);
  await catchUp(link, writer);
  const copy = await asked;
  assert.deepEqual(copy?.state.items, [{ kind: "user", text: "fetched" }]);

  const none = mirror.session("codex", "c-2");
  await until(() => link.subs().length >= 4);
  const sub = link.lastSub();
  link.control({ t: "stream_synced", ch: sub.ch, stream: hex(sub.stream), next_seq: 0, exists: false });
  assert.equal(await none, null);
  await flush(2);
  mirror.close();
});

/** A source whose sessions the test moves by hand: each follow, its progress, and what it was told to say. */
class HandSource implements CopySource {
  readonly keyed = true;
  reachable = true;
  readonly follows: { name: CopyName; events: CopyEvents<unknown>; progress: SubscriptionProgress; listeners: Set<() => void>; closed: boolean; lanes: boolean[] }[] = [];
  ready() {
    return Promise.resolve();
  }
  onKeys() {
    return () => undefined;
  }
  async places(name: CopyName) {
    return [name.kind === "session" ? `session/${name.source}/${name.id}` : name.kind];
  }
  async resume() {
    return null;
  }
  follow<S>(name: CopyName, _places: readonly string[], _start: unknown, events: CopyEvents<S>): CopyFollow {
    const f = {
      name,
      events: events as CopyEvents<unknown>,
      progress: { phase: "catchingUp", pages: null, taken: 0 } as SubscriptionProgress,
      listeners: new Set<() => void>(),
      closed: false,
      lanes: [] as boolean[],
    };
    this.follows.push(f);
    return {
      close: () => {
        f.closed = true;
        f.listeners.clear();
      },
      setForeground: (on) => void f.lanes.push(on),
      get progress() {
        return f.progress;
      },
      onProgress: (fn) => {
        f.listeners.add(fn);
        return () => void f.listeners.delete(fn);
      },
    };
  }
  /** The open follow of session `id`. */
  session(id: string) {
    return this.follows.find((f) => f.name.kind === "session" && f.name.id === id && !f.closed);
  }
  /** Something arrived on `id`'s stream — said (as a frame says it), or not (a background tab has no frames). */
  move(id: string, said = true, pages: SubscriptionProgress["pages"] = null) {
    const f = this.session(id)!;
    f.progress = { ...f.progress, pages, taken: f.progress.taken + 1 };
    if (said) for (const fn of [...f.listeners]) fn();
  }
  close() {}
}

/** A mirror over a {@link HandSource}, in memory, started. */
async function handWorld() {
  const source = new HandSource();
  const mirror = new MachineMirror({ account: "a-1", machine: "m-1", source, persist: false, sweep: false, followSessions: false });
  await mirror.start();
  return { source, mirror };
}

/** Let the mirror's promises run (with `setTimeout` faked, `until` would never wake). */
const settle = async () => {
  for (let i = 0; i < 10; i++) await new Promise((resolve) => setImmediate(resolve));
};

test("a session's progress is its follow's, and who listens hears its follow start, move and stop", async () => {
  const { source, mirror } = await handWorld();
  assert.equal(mirror.sessionProgress("claude", "big"), null, "not followed: nothing to say");
  let heard = 0;
  let elsewhere = 0;
  const off = mirror.onSessionProgress("claude", "big", () => heard++);
  mirror.onSessionProgress("claude", "else", () => elsewhere++);
  const asked = mirror.session("claude", "big");
  await settle();
  assert.equal(heard, 1, "its follow started");
  assert.deepEqual(mirror.sessionProgress("claude", "big"), { phase: "catchingUp", pages: null, taken: 0 });
  source.move("big", true, { done: 3, total: 80 });
  assert.equal(heard, 2);
  assert.deepEqual(mirror.sessionProgress("claude", "big")?.pages, { done: 3, total: 80 });
  assert.equal(elsewhere, 0, "another session hears nothing of this one");
  // The copy is in: the wait is over at once.
  source.session("big")!.events.onState({ state: { started: true, startIndex: 0, endIndex: 1, items: [{ kind: "user", text: "hi" }], fp: null, prefixFp: null }, at: { mark: "m", seq: 1, timeMs: 1 }, reset: true, bodies: [], freshestMs: 1 });
  assert.deepEqual((await asked)?.state.items, [{ kind: "user", text: "hi" }]);
  // Nothing keeps it followed (neither warm nor opened here): let go of.
  mirror.setFollowSessions(true);
  assert.equal(heard, 3, "its follow stopped");
  assert.equal(mirror.sessionProgress("claude", "big"), null);
  off();
  mirror.setFollowSessions(false);
  mirror.close();
});

test("a session's pages are fetched in the foreground while a reader waits on its copy, and in the background once nobody does", async () => {
  const { source, mirror } = await handWorld();
  const asked = mirror.session("claude", "opened");
  await settle();
  assert.deepEqual(source.session("opened")!.lanes.at(-1), true, "being opened, with no copy here: ahead of the background");
  source.session("opened")!.events.onState({ state: arrivedCopy, at: { mark: "m", seq: 1, timeMs: 1 }, reset: true, bodies: [], freshestMs: 1 });
  await asked;
  assert.equal(source.session("opened")!.lanes.at(-1), false, "the copy is in: whatever it fetches next is background");
  // Followed on as one opened here, with its copy in: nobody waits on it, so it stays in the background.
  mirror.touch("claude", "opened");
  mirror.setFollowSessions(true);
  await settle();
  assert.equal(source.session("opened")!.lanes.at(-1), false);
  mirror.setFollowSessions(false);
  mirror.close();
});

const arrivedCopy = { started: true, startIndex: 0, endIndex: 1, items: [{ kind: "user", text: "hi" }], fp: null, prefixFp: null };

test("a session a view shows on the copy stays in the foreground after the reader's wait gives up, until its copy is in or the view leaves", async (t) => {
  const { source, mirror } = await handWorld();
  t.mock.timers.enable({ apis: ["setTimeout"] });
  mirror.setView({ onCopy: true, sessions: ["claude/big"] });
  let answered: unknown = "waiting";
  void mirror.session("claude", "big").then((copy) => (answered = copy));
  await settle();
  const big = source.session("big")!;
  assert.equal(big.lanes.at(-1), true);
  t.mock.timers.tick(SESSION_WAIT_MS);
  await settle();
  assert.equal(answered, null, "the reader gave up waiting: no copy, for now");
  assert.equal(big.lanes.at(-1), true, "the person is still looking at it: still ahead of the background");
  mirror.setFollowSessions(true);
  mirror.setFollowSessions(false);
  assert.equal(big.closed, false, "nor let go of under them");
  big.events.onState({ state: arrivedCopy, at: { mark: "m", seq: 1, timeMs: 1 }, reset: true, bodies: [], freshestMs: 1 });
  assert.equal(big.lanes.at(-1), false, "the copy is in: background from here on");

  // Another one open in view, then the view leaves: the machine goes live, or out of view.
  mirror.setView({ onCopy: true, sessions: ["claude/other"] });
  void mirror.session("claude", "other");
  await settle();
  t.mock.timers.tick(SESSION_WAIT_MS);
  await settle();
  assert.equal(source.session("other")!.lanes.at(-1), true);
  mirror.setView({ onCopy: false, sessions: [] });
  assert.equal(source.session("other")!.lanes.at(-1), false);
  mirror.close();
});

test("a machine in view on its copy fetches its index and status ahead of the background while it has none of them", async () => {
  const { source, mirror } = await handWorld();
  const index = source.follows.find((f) => f.name.kind === "index")!;
  const status = source.follows.find((f) => f.name.kind === "status")!;
  assert.deepEqual([index.lanes.at(-1), status.lanes.at(-1)], [false, false], "out of view: background");
  mirror.setView({ onCopy: true, sessions: [] });
  assert.deepEqual([index.lanes.at(-1), status.lanes.at(-1)], [true, true], "in view on its copy, with no list and no status");
  index.events.onState({ state: { rows: {}, asOf: 1 }, at: { mark: "m", seq: 1, timeMs: 1 }, reset: true, bodies: [], freshestMs: 1 });
  assert.deepEqual([index.lanes.at(-1), status.lanes.at(-1)], [false, true], "the list is in; the status is still owed");
  mirror.setView({ onCopy: false, sessions: [] });
  assert.equal(status.lanes.at(-1), false, "live, or out of view: background");
  mirror.close();
});

test("a session not on the device is waited for while it moves: still at 12 s while pages keep coming, given up 8 s after the last", async (t) => {
  const { source, mirror } = await handWorld();
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let answered: unknown = "waiting";
  void mirror.session("claude", "big").then((copy) => (answered = copy));
  await settle();
  assert.ok(source.session("big"), "asked of the source");
  // A page every half second, for twelve seconds: past the old 8 s give-up.
  for (let ms = 0; ms < 12_000; ms += 500) {
    source.move("big", true, { done: ms / 500, total: 250 });
    t.mock.timers.tick(500);
  }
  await settle();
  assert.equal(answered, "waiting", "still waiting at 12 s: pages keep coming");
  // Then nothing: given up 8 s after the last page (at 11.5 s), not before.
  t.mock.timers.tick(SESSION_WAIT_MS - 500 - 1);
  await settle();
  assert.equal(answered, "waiting");
  t.mock.timers.tick(1);
  await settle();
  assert.equal(answered, null, "8 s with nothing arriving: no copy, for now");
  mirror.close();
});

test("a background tab hears no progress, so the wait looks itself when its 8 s run out", async (t) => {
  const { source, mirror } = await handWorld();
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let answered: unknown = "waiting";
  void mirror.session("claude", "quiet").then((copy) => (answered = copy));
  await settle();
  t.mock.timers.tick(1_000);
  source.move("quiet", false);
  t.mock.timers.tick(SESSION_WAIT_MS - 1_000);
  await settle();
  assert.equal(answered, "waiting", "it moved in those 8 s, though nobody said so: it waits on");
  t.mock.timers.tick(SESSION_WAIT_MS);
  await settle();
  assert.equal(answered, null, "and gives up after 8 s more with nothing");
  mirror.close();
});

test("a stream that never stops moving is given up on at the cap all the same", async (t) => {
  const { source, mirror } = await handWorld();
  // Every clock the wait reads is the test's: its timers, the page's clock and the monotonic one (what is left of the cap is
  // reckoned on both clocks, and a timer set for it) — none moves but by the test, so the cap comes exactly when it is due.
  const now = Date.now();
  const monotonic = performance.now();
  t.mock.timers.enable({ apis: ["setTimeout", "Date"], now });
  t.mock.method(performance, "now", () => monotonic + (Date.now() - now));
  let answered: unknown = "waiting";
  void mirror.session("claude", "endless").then((copy) => (answered = copy));
  await settle();
  for (let ms = 0; ms < SESSION_WAIT_CAP_MS - 1_000; ms += 1_000) {
    source.move("endless");
    t.mock.timers.tick(1_000);
  }
  source.move("endless");
  t.mock.timers.tick(999);
  await settle();
  assert.equal(answered, "waiting", "a moment before the cap, still moving: still waiting");
  t.mock.timers.tick(1);
  await settle();
  assert.equal(answered, null, `at ${SESSION_WAIT_CAP_MS / 1000} s, moving or not: no copy, for now`);
  assert.ok(source.session("endless"), "still followed: the copy replaces the empty one once it is in");
  mirror.close();
});

test("a trimmed session copy keeps its window on the device: the next load still knows what is only on the machine", async () => {
  const machine = await makeMachine();
  const kv = new FakeKv();
  const first = await world(machine, kv);
  await first.mirror.start();
  const writer = await StreamWriter.open(machine, await streamId(machine.mk, "claude", "long"), FMT_FEED_V1);
  // What a fresh reader folds from a trimmed copy (here as records; the agent sends the window page first in a manifest).
  await writer.append({ fromIndex: 40, items: [], endIndex: 40, base: 40, before: "2026-10-01T08:00:00.000Z" });
  await writer.append({ fromIndex: 40, items: [{ kind: "user", text: "kept" }], endIndex: 41 });
  first.mirror.touch("claude", "long");
  const asked = first.mirror.session("claude", "long");
  await until(() => subFor(first.link, writer) !== undefined);
  await catchUp(first.link, writer);
  const copy = await asked;
  assert.deepEqual(copyWindow(copy?.state), { base: 40, before: "2026-10-01T08:00:00.000Z" });
  assert.deepEqual([copy?.state.startIndex, copy?.state.items.length], [40, 1]);
  await until(() => kv.data.has(streamRecordKey("a-1", "m-1", hex(writer.stream))));
  first.mirror.close();

  const again = await world(machine, kv);
  await again.mirror.start();
  const saved = await again.mirror.session("claude", "long", 0);
  assert.deepEqual(copyWindow(saved?.state), { base: 40, before: "2026-10-01T08:00:00.000Z" });
  again.mirror.close();
});

/** A session's copy as a follow hands it over: one item. */
const feedCopy = (text: string) => ({ started: true, startIndex: 0, endIndex: 1, items: [{ kind: "user", text }], fp: null, prefixFp: null }) as unknown as FeedCopy;
const markAt = (seq: number) => ({ mark: `m-${seq}`, seq, timeMs: seq });
/** The sessions followed now, by id. */
const followedSessions = (source: HandSource) => source.follows.filter((f) => f.name.kind === "session" && !f.closed).map((f) => (f.name as { id: string }).id).sort();

test("a session the hub had nothing of yet is asked for again when it is wanted again, not taken for missing for good", async () => {
  const { source, mirror } = await handWorld();
  const first = mirror.session("claude", "a", 2_000);
  await until(() => source.session("a") !== undefined);
  source.session("a")!.events.onSynced?.(false);
  assert.equal(await first, null, "nothing there yet");
  // Opened on this device, so its slot is kept; once the page leaves it, nothing follows it.
  mirror.touch("claude", "a");
  await until(() => source.session("a") === undefined, "let go of");
  // The machine has put it on the hub since: opened again, it is asked for again, and its copy comes.
  const again = mirror.session("claude", "a", 2_000);
  await until(() => source.session("a") !== undefined, "followed again", 2_000);
  source.session("a")!.events.onState({ state: feedCopy("there now"), at: markAt(1), reset: true, bodies: [], freshestMs: 1 });
  assert.deepEqual((await again)?.state.items, [{ kind: "user", text: "there now" }]);
  mirror.close();
});

test("warm sessions the page stopped wanting before their copies were read are not followed once the reads land; one a reader asks for is", async () => {
  const { source, mirror } = await handWorld();
  const index = source.follows.find((f) => f.name.kind === "index")!;
  const rows = { "claude/a": row("a", "2026-10-02T00:00:00.000Z"), "claude/b": row("b", "2026-10-01T00:00:00.000Z") };
  index.events.onState({ state: { rows, asOf: 1 }, at: markAt(1), reset: true, bodies: [], freshestMs: 1 });
  // In view, and switched away at once: the warm sessions' copies are still being read when the page lets them go.
  mirror.setFollowSessions(true);
  mirror.setFollowSessions(false);
  await settle();
  await flush(10);
  assert.deepEqual(followedSessions(source), [], "the switch away holds");
  // The same, with a reader asking for one of them meanwhile: that one is followed for the reader.
  mirror.setFollowSessions(true);
  const reading = mirror.session("claude", "b", 2_000);
  mirror.setFollowSessions(false);
  await until(() => source.session("b") !== undefined, "followed for its reader");
  await flush(10);
  assert.deepEqual(followedSessions(source), ["b"]);
  source.session("b")!.events.onSynced?.(false);
  assert.equal(await reading, null);
  // Wanted again: both are followed.
  mirror.setFollowSessions(true);
  await until(() => followedSessions(source).join() === "a,b", "followed again");
  mirror.close();
});

test("the opened list's entries are kept sealed only for the sessions still on it", async () => {
  const source = new HandSource();
  const kv = new FakeKv();
  const seal = mirrorSeal(new MemoryKeyStore());
  const mirror = new MachineMirror({ account: "a-1", machine: "m-1", source, transact: kv.transact, seal, sweep: false, followSessions: false, saveDelayMs: { small: 1, session: 1 } });
  await mirror.start();
  for (let i = 0; i < KEPT_OPENED + 5; i++) {
    const id = `s-${i}`;
    mirror.touch("claude", id);
    const asked = mirror.session("claude", id, 2_000);
    await until(() => source.session(id) !== undefined);
    source.session(id)!.events.onState({ state: feedCopy(id), at: markAt(1), reset: true, bodies: [], freshestMs: 1 });
    await asked;
    await until(() => kv.data.has(streamRecordKey("a-1", "m-1", `session/claude/${id}`)), `${id} saved`);
  }
  await mirror.flush();
  const sealed = (mirror as unknown as { sealedOpened: Map<string, unknown> }).sealedOpened;
  assert.ok(sealed.size <= KEPT_OPENED, `${sealed.size} sealed entries kept for an opened list of at most ${KEPT_OPENED}`);
  mirror.close();
});

/**
 * A {@link HandSource} that names a session under its index entry's epoch
 * (`se`; absent: {@link unnamed}, the first by default), and only under an
 * epoch whose key it holds — keys come later with {@link addKey}. A naming
 * `hold` says is handed back only at {@link release} (named by the keys held
 * when it was asked, then a read of the device that takes a while).
 */
class EpochSource extends HandSource {
  readonly held = new Set<number>([0]);
  hold: (name: Extract<CopyName, { kind: "session" }>) => boolean = () => false;
  /** The epoch an entry without one is named under. */
  unnamed: () => number = () => 0;
  private readonly waiting: (() => void)[] = [];
  private readonly keyFns = new Set<() => void>();
  private readonly placed: string[] = [];
  override onKeys(fn: () => void) {
    this.keyFns.add(fn);
    return () => void this.keyFns.delete(fn);
  }
  override async places(name: CopyName) {
    if (name.kind !== "session") return [name.kind];
    const se = typeof name.se === "number" ? name.se : this.unnamed();
    const places = this.held.has(se) ? [`session/${name.source}/${name.id}@${se}`] : [];
    if (this.hold(name)) await new Promise<void>((resolve) => this.waiting.push(resolve));
    return places;
  }
  override follow<S>(name: CopyName, places: readonly string[], start: unknown, events: CopyEvents<S>): CopyFollow {
    this.placed.push(places[0] ?? "");
    return super.follow(name, places, start, events);
  }
  /** Where session `id` was followed, every follow so far. */
  followedAt(id: string) {
    return this.follows.flatMap((f, i) => (f.name.kind === "session" && f.name.id === id ? [this.placed[i]] : []));
  }
  release() {
    for (const go of this.waiting.splice(0)) go();
  }
  waits() {
    return this.waiting.length;
  }
  addKey(se: number) {
    this.held.add(se);
    for (const fn of [...this.keyFns]) fn();
  }
  /** The epochs session `id` was followed under, every follow so far. */
  followedUnder(id: string) {
    return this.follows.filter((f) => f.name.kind === "session" && f.name.id === id).map((f) => (f.name as { se?: unknown }).se ?? 0);
  }
}

async function epochWorld(opts: { now?: () => number; sessionWaitCapMs?: number } = {}) {
  const source = new EpochSource();
  const mirror = new MachineMirror({ account: "a-1", machine: "m-1", source, persist: false, sweep: false, followSessions: false, ...opts });
  await mirror.start();
  const index = source.follows.find((f) => f.name.kind === "index")!;
  let asOf = 0;
  /** The index, with session `a` named under epoch `se` (`undefined`: its entry names none). */
  const indexSays = (se: number | undefined) => {
    asOf++;
    index.events.onState({ state: { rows: { "claude/a": { ...row("a", "2026-10-02T00:00:00.000Z"), se } }, asOf }, at: markAt(asOf), reset: true, bodies: [], freshestMs: asOf });
  };
  return { source, mirror, indexSays };
}

test("a warm session renamed while followed, its new copy still being read when the page switches away, is not followed once that read lands", async () => {
  const { source, mirror, indexSays } = await epochWorld();
  source.held.add(1);
  indexSays(0);
  mirror.setFollowSessions(true);
  await until(() => followedSessions(source).join() === "a");
  // The machine moves it to epoch 1: the rename names it (the first naming), and the new slot's read is held up.
  let namings = 0;
  source.hold = (name) => name.se === 1 && ++namings === 2;
  indexSays(1);
  await until(() => source.waits() === 1, "the new slot's read is under way");
  assert.deepEqual(followedSessions(source), [], "the old follow is let go of");
  mirror.setFollowSessions(false);
  source.release();
  await settle();
  await flush(10);
  assert.deepEqual(followedSessions(source), [], "the switch away holds once the read lands");
  // Wanted again: followed under its new epoch.
  mirror.setFollowSessions(true);
  await until(() => followedSessions(source).join() === "a");
  assert.equal(source.followedUnder("a").at(-1), 1);
  mirror.close();
});

test("a session whose epoch changes while its copy is read is followed under the new epoch, never the old", async () => {
  const { source, mirror, indexSays } = await epochWorld();
  source.held.add(1);
  source.hold = (name) => name.se === 0;
  indexSays(0);
  mirror.setFollowSessions(true);
  await until(() => source.waits() === 1, "its copy is being read");
  source.hold = () => false;
  indexSays(1);
  source.release();
  await until(() => followedSessions(source).join() === "a", "followed");
  await settle();
  assert.deepEqual(source.followedUnder("a"), [1], "under the new epoch only");
  mirror.close();
});

test("a session renamed twice, the first rename's copy read last, is followed under the newest epoch", async () => {
  const { source, mirror, indexSays } = await epochWorld();
  source.held.add(1);
  source.held.add(2);
  indexSays(0);
  mirror.setFollowSessions(true);
  await until(() => followedSessions(source).join() === "a");
  // Moved to 1: the new slot's read is held; moved to 2 meanwhile, and that read goes first.
  let namings = 0;
  source.hold = (name) => name.se === 1 && ++namings === 2;
  indexSays(1);
  await until(() => source.waits() === 1);
  source.hold = () => false;
  indexSays(2);
  await settle();
  source.release();
  await until(() => source.followedUnder("a").at(-1) === 2, "followed under the newest");
  await settle();
  assert.deepEqual(followedSessions(source), ["a"]);
  assert.ok(!source.followedUnder("a").includes(1), "never under the one in between");
  mirror.close();
});

test("a session named under an epoch this device held no key for is followed once that key comes, the same epoch", async () => {
  const { source, mirror, indexSays } = await epochWorld();
  indexSays(1);
  mirror.setFollowSessions(true);
  await settle();
  assert.deepEqual(followedSessions(source), [], "no key for its epoch: no name to follow");
  source.addKey(1);
  await until(() => followedSessions(source).join() === "a", "followed once the key is in");
  assert.deepEqual(source.followedUnder("a"), [1]);
  mirror.close();
});

test("a reader of a session renamed twice while its copies are read gets the newest epoch's copy, followed under it and nothing older", async () => {
  const { source, mirror, indexSays } = await epochWorld();
  source.held.add(1);
  source.held.add(2);
  source.hold = (name) => name.se === 0;
  indexSays(0);
  const read = mirror.session("claude", "a", 2_000);
  await until(() => source.waits() === 1, "its copy is being read");
  // Moved to 1 meanwhile: the new copy's read is held up too…
  source.hold = (name) => name.se === 1;
  indexSays(1);
  source.release();
  await settle();
  source.release();
  await until(() => source.waits() === 1, "the new copy is being read");
  // …and the session moved to 2 while it is read.
  source.hold = () => false;
  indexSays(2);
  source.release();
  await until(() => source.session("a") !== undefined, "followed for its reader");
  source.session("a")!.events.onState({ state: feedCopy("under 2"), at: markAt(1), reset: true, bodies: [], freshestMs: 1 });
  assert.deepEqual((await read)?.state.items, [{ kind: "user", text: "under 2" }]);
  assert.deepEqual(source.followedUnder("a"), [2], "never under an epoch it had left");
  mirror.close();
});

test("a reader waiting on a session's copy when the session is renamed waits on the new copy", async () => {
  const { source, mirror, indexSays } = await epochWorld();
  source.held.add(1);
  indexSays(0);
  const read = mirror.session("claude", "a", 30_000);
  await until(() => source.session("a") !== undefined, "followed for its reader");
  indexSays(1);
  await until(() => source.followedUnder("a").join() === "0,1", "followed under the new epoch for the same reader");
  source.session("a")!.events.onState({ state: feedCopy("under 1"), at: markAt(1), reset: true, bodies: [], freshestMs: 1 });
  assert.deepEqual((await read)?.state.items, [{ kind: "user", text: "under 1" }]);
  mirror.close();
});

/** `mirror.session` for session `a`, its answer kept as it comes (`"waiting"` till then). */
function reader(mirror: MachineMirror) {
  const asked = { answer: "waiting" as unknown };
  void mirror.session("claude", "a", 30_000).then((copy) => (asked.answer = copy));
  return asked;
}

test("a reader whose wait has nearly run out when the session is renamed goes on with the new copy, followed, and answers at its cap", async (t) => {
  // The page's clock, moved on to just short of the reader's cap when the test says.
  let ahead = 0;
  const { source, mirror, indexSays } = await epochWorld({ now: () => Date.now() + ahead });
  t.after(() => mirror.close());
  source.held.add(1);
  indexSays(0);
  const asked = reader(mirror);
  await until(() => source.session("a") !== undefined, "followed for its reader");
  ahead = SESSION_WAIT_CAP_MS - 500;
  indexSays(1);
  await until(() => source.followedUnder("a").join() === "0,1", "the new copy followed for the same reader");
  assert.equal(asked.answer, "waiting", "before its cap: still waiting");
  await until(() => asked.answer !== "waiting", "answered once its cap comes", 2_000);
  assert.equal(asked.answer, null, "nothing came in what was left of it");
});

test("a reader whose session's new copy is still being read when its cap comes answers then", async (t) => {
  // The page's clock, moved on to just short of the reader's cap when the test says.
  let ahead = 0;
  const { source, mirror, indexSays } = await epochWorld({ now: () => Date.now() + ahead });
  t.after(() => mirror.close());
  source.held.add(1);
  indexSays(0);
  const asked = reader(mirror);
  await until(() => source.session("a") !== undefined, "followed for its reader");
  // Renamed (the rename's naming goes), the new copy's read held up.
  let namings = 0;
  source.hold = (name) => name.se === 1 && ++namings === 2;
  ahead = SESSION_WAIT_CAP_MS - 1_500;
  indexSays(1);
  await until(() => source.waits() === 1, "the new copy is being read");
  await flush(200);
  assert.equal(asked.answer, "waiting", "before its cap: still waiting");
  // The page's clock is set back meanwhile: the cap comes when it was to all the same.
  ahead -= 10_000;
  await until(() => asked.answer !== "waiting", "answered once its cap comes, the read still under way", 3_000);
  assert.equal(asked.answer, null);
  source.release();
  await settle();
  assert.equal(asked.answer, null, "and the read landing after it changes nothing");
});

test("a reader woken by the copy of an epoch its session is being renamed from answers at its cap with nothing, not that copy", async (t) => {
  // The page's clock, moved on to just short of the reader's cap when the test says.
  let ahead = 0;
  const { source, mirror, indexSays } = await epochWorld({ now: () => Date.now() + ahead });
  t.after(() => mirror.close());
  source.held.add(1);
  indexSays(0);
  const asked = reader(mirror);
  await until(() => source.session("a") !== undefined, "followed for its reader");
  // Renamed, the rename held up: the old copy is still the one followed, and its first state comes now.
  source.hold = (name) => name.se === 1;
  ahead = SESSION_WAIT_CAP_MS - 1_500;
  indexSays(1);
  await until(() => source.waits() === 1, "the rename is under way");
  source.session("a")!.events.onState({ state: feedCopy("under 0"), at: markAt(1), reset: true, bodies: [], freshestMs: 1 });
  await flush(200);
  assert.equal(asked.answer, "waiting", "before its cap: still waiting, not answered with that copy");
  // The page's clock is set back meanwhile: the cap comes when it was to all the same.
  ahead -= 10_000;
  await until(() => asked.answer !== "waiting", "answered once its cap comes, the rename still under way", 3_000);
  assert.equal(asked.answer, null, "not the copy of the epoch it is renamed from");
  source.hold = () => false;
  source.release();
  await settle();
  assert.equal(asked.answer, null, "and the rename landing after it changes nothing");
});

test("a reader whose session is being renamed, the page's clock set back before the copy of the epoch it is renamed from wakes it, answers by its cap all the same", async (t) => {
  // The page's clock, set back when the test says; the reader's cap short.
  let back = 0;
  const { source, mirror, indexSays } = await epochWorld({ now: () => Date.now() - back, sessionWaitCapMs: 1_500 });
  t.after(() => mirror.close());
  source.held.add(1);
  indexSays(0);
  const began = Date.now();
  const asked = reader(mirror);
  await until(() => source.session("a") !== undefined, "followed for its reader");
  // Renamed, the rename held up; the page's clock set back; then the old copy's first state wakes the reader.
  source.hold = (name) => name.se === 1;
  indexSays(1);
  await until(() => source.waits() === 1, "the rename is under way");
  await flush(200);
  assert.equal(asked.answer, "waiting", "before its cap: still waiting");
  back = 10_000;
  source.session("a")!.events.onState({ state: feedCopy("under 0"), at: markAt(1), reset: true, bodies: [], freshestMs: 1 });
  await settle();
  assert.equal(asked.answer, "waiting", "woken by that copy, before its cap: still waiting");
  await until(() => asked.answer !== "waiting", "answered by its cap", 3_000);
  assert.equal(asked.answer, null, "not the copy of the epoch it is renamed from");
  assert.ok(Date.now() - began < 2_500, `answered ${Date.now() - began} ms after it asked, its cap 1500 ms`);
  source.hold = () => false;
  source.release();
  await settle();
});

test("a session being renamed tells nothing of the epoch it is renamed from — not read, not held, not sent on an open offline channel — and its new epoch's copy goes through once it comes", async (t) => {
  const { source, mirror, indexSays } = await epochWorld();
  t.after(() => mirror.close());
  source.held.add(1);
  indexSays(0);
  mirror.setFollowSessions(true);
  // A page reading the session from the copy, on the offline feed socket.
  const socket = offlineTransport(mirror, offlineOpts).openSocket("/api/events?v=2&z=1");
  t.after(() => socket.close());
  const frames: Record<string, any>[] = [];
  socket.onmessage = (e) => frames.push(JSON.parse(e.data as string));
  const said = (from = 0) => frames.slice(from).filter((f) => f.sub === 1).flatMap((f) => ((f.items ?? []) as { text?: string }[]).map((i) => i.text));
  await until(() => frames.some((f) => f.type === "hello"), "the socket is open");
  socket.send(JSON.stringify({ type: "sub", feeds: [{ sub: 1, source: "claude", id: "a", limit: 100 }] }));
  await until(() => source.session("a") !== undefined, "followed");
  source.session("a")!.events.onState({ state: feedCopy("under 0"), at: markAt(1), reset: true, bodies: [], freshestMs: 1 });
  await until(() => said().includes("under 0"), "the channel shows epoch 0's copy");
  // Moved to epoch 1, the rename held up: the old follow's next state comes now.
  source.hold = (name) => name.se === 1;
  indexSays(1);
  await until(() => source.waits() === 1, "the rename is under way");
  const before = frames.length;
  source.session("a")!.events.onState({ state: feedCopy("under 0, later"), at: markAt(2), reset: true, bodies: [], freshestMs: 2 });
  await settle();
  assert.equal(mirror.sessionNow("claude", "a"), null, "not read");
  assert.equal(await mirror.sessionHeld("claude", "a"), null, "nor held");
  assert.deepEqual(said(before), [], "nor sent on the channel");
  // The rename lands: the new epoch's copy goes through.
  source.hold = () => false;
  source.release();
  await until(() => source.followedUnder("a").at(-1) === 1 && source.session("a") !== undefined, "followed under epoch 1");
  source.session("a")!.events.onState({ state: feedCopy("under 1"), at: markAt(1), reset: true, bodies: [], freshestMs: 1 });
  await until(() => said(before).includes("under 1"), "the channel shows epoch 1's copy");
  assert.ok(!said(before).includes("under 0, later"));
  assert.deepEqual(mirror.sessionNow("claude", "a")?.state.items, [{ kind: "user", text: "under 1" }]);
});

/** A page reading session `a` from the copy on the offline feed socket (sub 1): the frames sent it, and the item texts of those for sub 1 (`from` on). */
async function offlineFeed(t: TestContext, mirror: MachineMirror) {
  const socket = offlineTransport(mirror, offlineOpts).openSocket("/api/events?v=2&z=1");
  t.after(() => socket.close());
  const frames: Record<string, any>[] = [];
  socket.onmessage = (e) => frames.push(JSON.parse(e.data as string));
  const said = (from = 0) => frames.slice(from).filter((f) => f.sub === 1).flatMap((f) => ((f.items ?? []) as { text?: string }[]).map((i) => i.text));
  await until(() => frames.some((f) => f.type === "hello"), "the socket is open");
  socket.send(JSON.stringify({ type: "sub", feeds: [{ sub: 1, source: "claude", id: "a", limit: 100 }] }));
  return { socket, frames, said };
}

test("a session named again for two keys in a row, the first naming answered last, stays its session's: what its follow brings next is read, held and sent on an open offline channel", async (t) => {
  const { source, mirror, indexSays } = await epochWorld();
  t.after(() => mirror.close());
  indexSays(0);
  mirror.setFollowSessions(true);
  const { said } = await offlineFeed(t, mirror);
  await until(() => source.session("a") !== undefined, "followed");
  source.session("a")!.events.onState({ state: feedCopy("first"), at: markAt(1), reset: true, bodies: [], freshestMs: 1 });
  await until(() => said().includes("first"), "the channel shows it");
  // Keys for other epochs come twice; only the naming the first sets off is held up, so the second's is answered first.
  let namings = 0;
  source.hold = (name) => name.id === "a" && ++namings === 1;
  source.addKey(1);
  await until(() => source.waits() === 1, "the first naming is under way");
  source.addKey(2);
  await settle();
  source.release();
  await settle();
  assert.deepEqual(source.followedUnder("a"), [0], "the same name all along: one follow");
  source.session("a")!.events.onState({ state: feedCopy("next"), at: markAt(2), reset: true, bodies: [], freshestMs: 2 });
  await settle();
  assert.deepEqual(mirror.sessionNow("claude", "a")?.state.items, [{ kind: "user", text: "next" }], "read");
  assert.deepEqual((await mirror.sessionHeld("claude", "a"))?.state.items, [{ kind: "user", text: "next" }], "held");
  await until(() => said().includes("next"), "sent on the channel", 2_000);
});

/** The last frame sent sub 1 that carries its window (not a `state` one). */
const lastWindow = (frames: Record<string, any>[], from = 0) => frames.slice(from).filter((f) => f.sub === 1 && f.type !== "state").at(-1);
const texts = (frame: Record<string, any> | undefined) => ((frame?.items ?? []) as { text?: string }[]).map((i) => i.text);

test("a session being named again under the same name keeps its window on an open offline channel through a resync meanwhile: sent again once the name is found the same", async (t) => {
  const { source, mirror, indexSays } = await epochWorld();
  t.after(() => mirror.close());
  indexSays(0);
  mirror.setFollowSessions(true);
  const { socket, frames, said } = await offlineFeed(t, mirror);
  await until(() => source.session("a") !== undefined, "followed");
  source.session("a")!.events.onState({ state: feedCopy("shown"), at: markAt(1), reset: true, bodies: [], freshestMs: 1 });
  await until(() => said().includes("shown"), "the channel shows it");
  // A key for another epoch: named again, that naming held up — and the page asks for its window again meanwhile, nothing new having come.
  source.hold = (name) => name.id === "a";
  source.addKey(1);
  await until(() => source.waits() === 1, "the naming is under way");
  socket.send(JSON.stringify({ type: "resync", sub: 1 }));
  await settle();
  source.hold = () => false;
  source.release();
  await settle();
  const last = lastWindow(frames);
  assert.equal(last?.type, "reset");
  assert.deepEqual(texts(last), ["shown"], "the window it had");
  assert.equal(last?.endIndex, 1);
});

test("a session moved to another epoch and back before that rename is answered keeps its window on an open offline channel through a resync meanwhile", async (t) => {
  const { source, mirror, indexSays } = await epochWorld();
  t.after(() => mirror.close());
  source.held.add(1);
  indexSays(0);
  mirror.setFollowSessions(true);
  const { socket, frames, said } = await offlineFeed(t, mirror);
  await until(() => source.session("a") !== undefined, "followed");
  source.session("a")!.events.onState({ state: feedCopy("shown"), at: markAt(1), reset: true, bodies: [], freshestMs: 1 });
  await until(() => said().includes("shown"), "the channel shows it");
  // Moved to epoch 1, that rename held up, the window asked for again meanwhile — and moved back.
  source.hold = (name) => name.se === 1;
  indexSays(1);
  await until(() => source.waits() === 1, "the rename is under way");
  socket.send(JSON.stringify({ type: "resync", sub: 1 }));
  await settle();
  indexSays(0);
  await settle();
  const last = lastWindow(frames);
  assert.equal(last?.type, "reset");
  assert.deepEqual(texts(last), ["shown"], "the window it had, as soon as it is named as the session is again");
  assert.equal(last?.endIndex, 1);
  // The rename to epoch 1 is answered after all: an old answer, nothing changes.
  const before = frames.length;
  source.hold = () => false;
  source.release();
  await settle();
  assert.deepEqual(source.followedUnder("a"), [0], "never followed under epoch 1");
  assert.equal(lastWindow(frames, before), undefined, "nothing more sent");
  assert.deepEqual(mirror.sessionNow("claude", "a")?.state.items, [{ kind: "user", text: "shown" }]);
});

test("what a session's follow brings while it is named again under the same name is sent once the name is found the same: the latest of it, once", async (t) => {
  const { source, mirror, indexSays } = await epochWorld();
  t.after(() => mirror.close());
  indexSays(0);
  mirror.setFollowSessions(true);
  const { frames, said } = await offlineFeed(t, mirror);
  await until(() => source.session("a") !== undefined, "followed");
  const follow = source.session("a")!;
  follow.events.onState({ state: feedCopy("shown"), at: markAt(1), reset: true, bodies: [], freshestMs: 1 });
  await until(() => said().includes("shown"), "the channel shows it");
  source.hold = (name) => name.id === "a";
  source.addKey(1);
  await until(() => source.waits() === 1, "the naming is under way");
  const before = frames.length;
  follow.events.onState({ state: feedCopy("one"), at: markAt(2), reset: true, bodies: [], freshestMs: 2 });
  follow.events.onState({ state: feedCopy("two"), at: markAt(3), reset: true, bodies: [], freshestMs: 3 });
  await settle();
  assert.deepEqual(said(before), [], "nothing sent while it is named again");
  source.hold = () => false;
  source.release();
  await settle();
  const sent = frames.slice(before).filter((f) => f.sub === 1 && f.type !== "state");
  assert.equal(sent.length, 1, "one frame");
  assert.equal(sent[0].type, "reset");
  assert.deepEqual(texts(sent[0]), ["two"], "the latest only");
  assert.equal(sent[0].endIndex, 1);
});

test("a session whose name the stream layer keeps refusing is named so once per entry and keys: its reader answers at once, nothing is left unhandled, and the sessions after it are renamed all the same", async (t) => {
  const { source, mirror } = await epochWorld();
  t.after(() => mirror.close());
  const rejections: unknown[] = [];
  const unhandled = (reason: unknown) => void rejections.push(reason);
  process.on("unhandledRejection", unhandled);
  t.after(() => void process.off("unhandledRejection", unhandled));
  source.held.add(1);
  // Session `bad`'s name is refused every time (as a stream id past its limit is) — bounded here, should it be asked on and on.
  let refused = 0;
  const places = source.places.bind(source);
  source.places = async (name) => {
    if (name.kind === "session" && name.id === "bad") {
      if (++refused > 50) return [];
      throw new RangeError("the stream name is too long");
    }
    return places(name);
  };
  const index = source.follows.find((f) => f.name.kind === "index")!;
  let asOf = 0;
  /** The index: `bad` under epoch 0 (listed first), and `a` under `se`. */
  const indexSays = (se: number) => {
    asOf++;
    const rows = { "claude/bad": { ...row("bad", "2026-10-03T00:00:00.000Z"), se: 0 }, "claude/a": { ...row("a", "2026-10-02T00:00:00.000Z"), se } };
    index.events.onState({ state: { rows, asOf }, at: markAt(asOf), reset: true, bodies: [], freshestMs: asOf });
  };
  indexSays(0);
  assert.equal(await mirror.session("claude", "bad", 30_000), null, "its first naming refused: no copy");
  mirror.setFollowSessions(true);
  await until(() => source.session("a") !== undefined, "the other session followed");
  // Keys come: every session is named again, `bad` first — and a reader asks for it meanwhile.
  const before = refused;
  source.addKey(2);
  const asked = Date.now();
  assert.equal(await mirror.session("claude", "bad", 30_000), null, "nothing, at once");
  assert.ok(Date.now() - asked < 1_000, `answered in ${Date.now() - asked} ms`);
  // The other session moves to epoch 1: renamed past `bad`.
  indexSays(1);
  await until(() => source.followedUnder("a").at(-1) === 1, "the other session followed under its new epoch");
  await settle();
  assert.equal(refused - before, 1, "bad's name asked for once for the keys that came, its reader's rename and the index's after it included");
  // The index moves on, again and again, with nothing of `bad`'s changed: its name is not asked for again.
  for (const se of [2, 1, 1]) {
    indexSays(se);
    await settle();
  }
  await until(() => source.followedUnder("a").join().endsWith("1,2,1"), "the other session renamed to epoch 2 and back");
  assert.equal(refused - before, 1, "nor for index updates that change nothing of it");
  assert.deepEqual(rejections, [], "no rename left a rejection unhandled");
});

test("a session being named again is asked for once for the same entry and keys, however many renames are set off while that naming is under way", async (t) => {
  const { source, mirror, indexSays } = await epochWorld();
  t.after(() => mirror.close());
  indexSays(0);
  mirror.setFollowSessions(true);
  await until(() => source.session("a") !== undefined, "followed");
  // Every naming of `a` from here on counted, and held up.
  let asked = 0;
  source.hold = (name) => name.id === "a" && ++asked > 0;
  source.addKey(1);
  await until(() => source.waits() === 1, "named again for the key that came");
  // The index moves on meanwhile, again and again, with nothing of `a`'s changed.
  for (let i = 0; i < 3; i++) {
    indexSays(0);
    await settle();
  }
  assert.equal(asked, 1, "the naming under way is the one asked for");
  source.hold = () => false;
  source.release();
  await settle();
  assert.deepEqual(source.followedUnder("a"), [0], "the same name: the same follow");
  source.session("a")!.events.onState({ state: feedCopy("named"), at: markAt(1), reset: true, bodies: [], freshestMs: 1 });
  assert.deepEqual(mirror.sessionNow("claude", "a")?.state.items, [{ kind: "user", text: "named" }], "current again");
});

test("a session whose entry names no epoch, named while an older key came, is followed under the name that key gives it", async () => {
  const { source, mirror, indexSays } = await epochWorld();
  // Named by the lowest epoch held: only 1 at first.
  source.held.delete(0);
  source.held.add(1);
  source.unnamed = () => Math.min(...source.held);
  source.hold = (name) => name.se === undefined;
  indexSays(undefined);
  mirror.setFollowSessions(true);
  await until(() => source.waits() === 1, "its copy is being read, named under 1");
  source.hold = () => false;
  source.addKey(0);
  source.release();
  await until(() => source.session("a") !== undefined, "followed");
  await settle();
  assert.deepEqual(source.followedAt("a"), ["session/claude/a@0"], "under the first epoch's name only");
  mirror.close();
});

test("a session whose copy was read while keys for another epoch came, its name the same, is followed all the same", async () => {
  const { source, mirror, indexSays } = await epochWorld();
  source.hold = (name) => name.se === 0;
  indexSays(0);
  mirror.setFollowSessions(true);
  await until(() => source.waits() === 1, "its copy is being read");
  source.hold = () => false;
  source.addKey(1);
  source.release();
  await until(() => source.session("a") !== undefined, "followed");
  await settle();
  assert.deepEqual(source.followedAt("a"), ["session/claude/a@0"]);
  mirror.close();
});
