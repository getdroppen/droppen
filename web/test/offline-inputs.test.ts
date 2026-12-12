// A session's inputs while the machine is away, and what the rail makes of a
// server that cannot list them.
//
// The first half drives the offline transport's `GET …/inputs`
// (`lib/transport/offline-inputs.ts`): the machine's own answer over the items
// the copy holds, in the feed's numbering for a copy that starts past item 0,
// paged with `before`, refused where the machine refuses, nothing for a
// session with no copy, and never a write. The second half is how a failed
// request is read (`inputsFailureOf`): the rail falls back to the window for
// all of them, and asks the first two again only of the server's next run;
// the route's own 404 for a session not there (yet) is not one of them.
import assert from "node:assert/strict";
import test from "node:test";
import type { components } from "../src/api/schema.js";
import { answerInputs } from "../src/features/sessions/input-index.js";
import { inputsFailureOf } from "../src/features/sessions/inputs-failure.js";
import type { MirrorChange, SessionCopy } from "../src/lib/hub/mirror.js";
import type { FeedCopy } from "../src/lib/hub/streams.js";
import { inputsQueryOf } from "../src/lib/transport/offline-inputs.js";
import { type OfflineOptions, type OfflineSource, offlineFetch, offlineTransport } from "../src/lib/transport/offline.js";

type TranscriptItem = components["schemas"]["TranscriptItem"];
type SessionSummary = components["schemas"]["SessionSummary"];

const stamp = (n: number) => new Date(Date.UTC(2026, 9, 1, 10, n)).toISOString();
const item = (role: "user" | "assistant", text: string, n: number, extra: Partial<TranscriptItem> = {}): TranscriptItem =>
  ({ role, kind: "text", text, detail: null, meta: null, toolName: null, timestamp: stamp(n), isError: false, question: null, ...extra }) as TranscriptItem;
const peer = (n: number) => item("user", `<cross-session-message from="acp/lead" from-name="Lead">\n\nStep ${n}\n</cross-session-message>`, n);
const receipt = (n: number) =>
  item("user", `<cross-session-message from="droppen" kind="status" event="turn_end">\n\n<status-receipt></status-receipt>\n</cross-session-message>`, n);

const summary = (id: string) =>
  ({ source: "claude", id, title: id, cwd: "/w", updatedAt: stamp(59), activity: "idle", status: "idle", scope: "owned", unreadCount: 0, attentionAt: null }) as unknown as SessionSummary;

class Source implements OfflineSource {
  list = [summary("a"), summary("bare")];
  copies = new Map<string, SessionCopy>();
  sessionCalls = 0;
  whenLoaded = async () => undefined;
  status = null;
  rows() {
    return this.list;
  }
  row(source: string, id: string) {
    return this.list.find((r) => r.source === source && r.id === id);
  }
  async session(source: string, id: string) {
    this.sessionCalls += 1;
    return this.copies.get(`${source}/${id}`) ?? null;
  }
  sessionNow(source: string, id: string) {
    return this.copies.get(`${source}/${id}`) ?? null;
  }
  sessionProgress() {
    return null;
  }
  onSessionProgress() {
    return () => undefined;
  }
  touch() {}
  onChange(_fn: (c: MirrorChange) => void) {
    return () => undefined;
  }
}

const opts: OfflineOptions = { user: "cloud:d-1", messages: { readOnly: "ro", noCopy: "none", unavailable: "the machine is offline" }, machineOnline: () => false };

async function call(source: OfflineSource | null, path: string, init?: RequestInit) {
  const res = source ? await offlineTransport(source, opts).fetch(new Request(`http://page${path}`, init)) : await offlineFetch(null, opts, new Request(`http://page${path}`, init));
  return { status: res.status, body: (await res.json()) as Record<string, any> };
}

/** A copy of session `a` holding `items` from `startIndex` on, at version 7. */
function withCopy(source: Source, items: TranscriptItem[], startIndex = 0): FeedCopy {
  const state: FeedCopy = { started: true, startIndex, endIndex: startIndex + items.length, items, fp: "f", prefixFp: "p" };
  source.copies.set("claude/a", { source: "claude", id: "a", seq: 7, freshestMs: 1, state });
  return state;
}

/** Prompts and answers, with another session's message and a receipt in between. */
function transcript(): TranscriptItem[] {
  const items: TranscriptItem[] = [];
  for (let n = 0; n < 12; n++) {
    items.push(item("user", `prompt ${n}`, 4 * n), item("assistant", `answer ${n}`, 4 * n + 1));
    if (n % 3 === 0) items.push(peer(4 * n + 2));
    if (n % 4 === 0) items.push(receipt(4 * n + 3));
  }
  return items;
}

/* ── the offline copy's answer ──────────────────────────────────────────── */

test("offline: the inputs are the machine's answer over what the copy holds, in the feed's numbering", async () => {
  const source = new Source();
  const copy = withCopy(source, transcript(), 2000);
  const got = await call(source, "/api/sessions/claude/a/inputs");
  assert.equal(got.status, 200);
  assert.deepEqual(got.body, answerInputs(copy.items, 2000, "offline:7", copy.endIndex, {}), "the port's answer, from where the copy starts");
  assert.deepEqual(got.body.counts, { person: 12, peer: 4 }, "the receipts are nobody's");
  assert.equal(got.body.origin, "person");
  assert.equal(got.body.totalItems, copy.endIndex);
  assert.equal(got.body.inputs[0].index, 2000, "absolute indices");
  assert.equal(got.body.inputs.at(-1).preview, "prompt 11");

  const peers = await call(source, "/api/sessions/claude/a/inputs?origin=peer");
  assert.deepEqual(peers.body.inputs.map((i: { preview: string; fromName: string }) => `${i.preview} (${i.fromName})`), [
    "Step 2 (Lead)",
    "Step 14 (Lead)",
    "Step 26 (Lead)",
    "Step 38 (Lead)",
  ]);
});

test("offline: paged back with before and limit, as the machine pages", async () => {
  const source = new Source();
  withCopy(source, transcript(), 0);
  const newest = await call(source, "/api/sessions/claude/a/inputs?limit=5");
  assert.equal(newest.body.inputs.length, 5);
  assert.equal(newest.body.truncated, true);
  const before = newest.body.inputs[0].index;
  const earlier = await call(source, `/api/sessions/claude/a/inputs?limit=100&before=${before}`);
  assert.equal(earlier.body.inputs.length, 7);
  assert.equal(earlier.body.truncated, false);
  assert.ok(earlier.body.inputs.every((i: { index: number }) => i.index < before));
});

test("offline: refused where the machine refuses, a session it has no row for is not found, and one with no copy lists nothing", async () => {
  const source = new Source();
  withCopy(source, transcript());
  assert.deepEqual(await call(source, "/api/sessions/claude/a/inputs?origin=everyone"), { status: 400, body: { error: "origin must be person or peer" } });
  assert.equal((await call(source, "/api/sessions/claude/a/inputs?before=-1")).status, 400);
  assert.equal((await call(source, "/api/sessions/claude/a/inputs?limit=1.5")).status, 400);
  assert.equal((await call(source, "/api/sessions/claude/a/inputs?before=4294967296")).status, 400, "past u32");
  assert.deepEqual(await call(source, "/api/sessions/claude/nope/inputs"), { status: 404, body: { error: "session not found" } });
  const bare = await call(source, "/api/sessions/claude/bare/inputs");
  assert.equal(bare.status, 200);
  assert.deepEqual([bare.body.counts, bare.body.inputs, bare.body.truncated], [{ person: 0, peer: 0 }, [], false]);
});

test("offline: asking for the inputs writes nothing, and a write beside it is still the machine's", async () => {
  const source = new Source();
  withCopy(source, transcript());
  const calls = source.sessionCalls;
  await call(source, "/api/sessions/claude/a/inputs");
  assert.equal(source.sessionCalls, calls + 1, "one read of the copy");
  assert.equal((await call(source, "/api/sessions/claude/a/inputs", { method: "POST" })).status, 503, "only a GET is answered");
});

test("the query as the machine reads it", () => {
  assert.deepEqual(inputsQueryOf(new URLSearchParams("")), { origin: null, before: null, limit: null });
  assert.deepEqual(inputsQueryOf(new URLSearchParams("origin=peer&before=12&limit=0")), { origin: "peer", before: 12, limit: 0 });
  assert.ok("error" in inputsQueryOf(new URLSearchParams("before=abc")));
  assert.ok("error" in inputsQueryOf(new URLSearchParams("limit=-3")));
});

/* ── a server that cannot list them ─────────────────────────────────────── */

test("a page with no offline copy to answer from says 503, which the rail reads as offline: asked again later", async () => {
  const none = await call(null, "/api/sessions/claude/a/inputs");
  assert.equal(none.status, 503);
  assert.equal(inputsFailureOf(none.status, none.body), "offline");
});

test("an older server (404), an agent that does not offer the route (403 not_offered) and a refused query (400) are never asked again", () => {
  assert.equal(inputsFailureOf(404, { error: "not found" }), "absent", "an older server's unknown /api route");
  assert.equal(inputsFailureOf(404, undefined), "absent", "whatever else an older server answers");
  assert.equal(inputsFailureOf(403, { error: "not_offered", message: "the device you reach does not offer that to other devices" }), "absent");
  assert.equal(inputsFailureOf(400, { error: "origin must be person or peer" }), "absent");
});

test("the route's own 404, a session whose transcript is not there (yet), says nothing of the server: asked again later", async () => {
  assert.equal(inputsFailureOf(404, { error: "session not found" }), "error");
  // The offline transport answers a session it has no row for the same way.
  const got = await call(new Source(), "/api/sessions/claude/nope/inputs");
  assert.equal(inputsFailureOf(got.status, got.body), "error");
});

test("anything else is a failure to try again later: another 403, a 5xx, no answer at all", () => {
  assert.equal(inputsFailureOf(403, { error: "forbidden" }), "error");
  assert.equal(inputsFailureOf(500, { error: "listing inputs failed" }), "error");
  assert.equal(inputsFailureOf(502, "bad gateway"), "error");
  assert.equal(inputsFailureOf(null, undefined), "error");
});
