import assert from "node:assert/strict";
import test from "node:test";
import { createClock, FIXED_NOW_MS } from "../fixtures/datasets/common.js";
import { createDefaultMockState, createMockServer } from "../fixtures/mock-transport.js";

function flushMicrotasks(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

test("MockTransport serves OpenAPI routes, supports mutations, and emits typed WS frames", async () => {
  const clock = createClock(FIXED_NOW_MS);
  const mock = createMockServer(createDefaultMockState(clock), { replyDelayMs: 0 });
  try {
    assert.equal(mock.transport.tunneled, true);

    // 1. Auth + Settings + Prefs
    const authRes = await mock.transport.fetch(new Request("http://preview.invalid/api/auth/status"));
    assert.equal(authRes.status, 200);
    const auth = (await authRes.json()) as { authOff: boolean; authRequired: boolean; user: string };
    assert.equal(auth.authOff, true);
    assert.equal(auth.authRequired, false);
    assert.equal(auth.user, "alex");

    const putPrefs = await mock.transport.fetch(
      new Request("http://preview.invalid/api/prefs", {
        method: "PUT",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ ...mock.state.prefs, sessionGrouping: "flat" }),
      }),
    );
    assert.equal(putPrefs.status, 200);
    assert.equal(((await putPrefs.json()) as { sessionGrouping: string }).sessionGrouping, "flat");

    // 2. Mux socket handshake + subscription snapshot + ping/pong
    const frames: Record<string, unknown>[] = [];
    const wsUrl = await mock.transport.socketUrl("/api/events?v=2");
    const ws = mock.transport.openSocket(wsUrl);
    ws.onmessage = (ev) => {
      frames.push(JSON.parse(String(ev.data)) as Record<string, unknown>);
    };
    await flushMicrotasks();

    assert.equal(frames[0]?.type, "hello");
    assert.equal(frames[1]?.type, "settings");
    assert.equal(frames[2]?.type, "sessions:snapshot");
    const snapshotSessions = frames[2]?.sessions as { id: string }[];
    assert.ok(snapshotSessions.length >= 4);

    ws.send(JSON.stringify({ type: "ping" }));
    await flushMicrotasks();
    assert.equal(frames.at(-1)?.type, "pong");

    ws.send(
      JSON.stringify({
        type: "sub",
        feeds: [{ sub: 1, source: "claude", id: "sess-checkout-retry", limit: 200 }],
      }),
    );
    await flushMicrotasks();
    const snap = frames.find((f) => f.sub === 1 && f.type === "snapshot");
    assert.ok(snap, "expected snapshot frame on sub 1");
    const initialCount = (snap.items as unknown[]).length;
    assert.ok(initialCount > 0);

    // 3. Posting a message appends to the transcript and pushes delta + state + sessions:delta
    const sendRes = await mock.transport.fetch(
      new Request("http://preview.invalid/api/sessions/claude/sess-checkout-retry/message", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ text: "Check edge case when attempt is 0" }),
      }),
    );
    assert.equal(sendRes.status, 200);
    const delta = frames.find((f) => f.sub === 1 && f.type === "delta");
    assert.ok(delta, "expected delta frame after sending message");
    assert.equal(delta.fromIndex, initialCount);
    assert.equal(delta.totalItems, initialCount + 1);

    // 4. Search finds the newly posted message
    const searchRes = await mock.transport.fetch(
      new Request("http://preview.invalid/api/sessions/claude/sess-checkout-retry/search?q=edge%20case"),
    );
    assert.equal(searchRes.status, 200);
    const search = (await searchRes.json()) as { total: number; matches: { index: number }[] };
    assert.equal(search.total, 1);
    assert.equal(search.matches[0]?.index, initialCount);

    // 5. Creating a new session emits sessions:delta and makes it readable
    const createRes = await mock.transport.fetch(
      new Request("http://preview.invalid/api/sessions/new", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          source: "claude",
          cwd: "/Users/alex/code/shop-api",
          text: "Write a smoke test for retry policy",
        }),
      }),
    );
    assert.equal(createRes.status, 200);
    const created = (await createRes.json()) as { id: string };
    assert.ok(created.id.startsWith("sess-preview-"));
    assert.ok(mock.state.sessions.has(`claude/${created.id}`));

    // 6. Answering the pending ACP question clears asking state
    const answerRes = await mock.transport.fetch(
      new Request("http://preview.invalid/api/sessions/acp/sess-release-notes/questions/req-q-release-channel/answer", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ answers: { "Target channel": "Compact changelog" } }),
      }),
    );
    assert.equal(answerRes.status, 200);
    const releaseRecord = mock.state.sessions.get("acp/sess-release-notes");
    assert.equal(releaseRecord?.summary.asking, false);

    // 7. Blob upload & fetch stay inside MockTransport
    const uploadRes = await mock.transport.fetch(
      new Request("http://preview.invalid/api/uploads", {
        method: "POST",
        headers: { "content-type": "text/plain" },
        body: "synthetic attachment",
      }),
    );
    assert.equal(uploadRes.status, 200);
    const uploaded = (await uploadRes.json()) as { path: string };
    const fetchBlob = await mock.transport.fetch(new Request(`http://preview.invalid${uploaded.path}`));
    assert.equal(fetchBlob.status, 200);
    assert.equal(await fetchBlob.text(), "synthetic attachment");

    ws.close();
  } finally {
    mock.dispose();
  }
});

test("MockMuxSocket handles unknown session, reused sub id, and resync", async () => {
  const clock = createClock(FIXED_NOW_MS);
  const mock = createMockServer(createDefaultMockState(clock), { replyDelayMs: 0 });
  try {
    const frames: Record<string, unknown>[] = [];
    const ws = mock.transport.openSocket("/api/events?v=2");
    ws.onmessage = (ev) => {
      frames.push(JSON.parse(String(ev.data)) as Record<string, unknown>);
    };
    await flushMicrotasks();

    // Unknown session closes sub
    ws.send(JSON.stringify({ type: "sub", feeds: [{ sub: 1, source: "claude", id: "nope" }] }));
    await flushMicrotasks();
    assert.equal(frames.at(-1)?.type, "closed");
    assert.equal(frames.at(-1)?.sub, 1);

    // Reused sub id is refused with reason="reused"
    ws.send(JSON.stringify({ type: "sub", feeds: [{ sub: 1, source: "claude", id: "sess-checkout-retry" }] }));
    await flushMicrotasks();
    assert.equal(frames.at(-1)?.reason, "reused");

    // Valid sub followed by resync with mismatched fp emits reset
    ws.send(JSON.stringify({ type: "sub", feeds: [{ sub: 2, source: "claude", id: "sess-checkout-retry" }] }));
    await flushMicrotasks();
    ws.send(JSON.stringify({ type: "resync", sub: 2, since: 1, fp: "stale-fp" }));
    await flushMicrotasks();
    assert.equal(frames.at(-1)?.type, "reset");
    assert.equal(frames.at(-1)?.sub, 2);

    ws.close();
  } finally {
    mock.dispose();
  }
});
