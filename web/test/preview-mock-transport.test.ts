import assert from "node:assert/strict";
import test from "node:test";
import { FeedHub } from "../src/app/feed-hub.js";
import { createSessionFeedPool } from "../src/features/sessions/session-feed-pool.js";
import { createClock, FIXED_NOW_MS } from "../fixtures/datasets/common.js";
import { createDefaultMockState, createMockServer } from "../fixtures/mock-transport.js";

function flushMicrotasks(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

async function waitUntil(cond: () => boolean, label: string, timeoutMs = 5_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (!cond()) {
    if (Date.now() > deadline) throw new Error(`Timed out waiting for: ${label}`);
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
}

test("MockTransport serves OpenAPI routes, typed attachments, and rejects unknown sockets", async () => {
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

    // 2. Typed query parameters on /api/sessions, /api/sessions/.../search, /api/accounts/start
    const filteredSessions = await mock.transport.fetch(
      new Request("http://preview.invalid/api/sessions?source=claude&limit=2"),
    );
    assert.equal(filteredSessions.status, 200);
    const filteredData = (await filteredSessions.json()) as { sessions: { source: string }[] };
    assert.ok(filteredData.sessions.length > 0 && filteredData.sessions.length <= 2);
    assert.ok(filteredData.sessions.every((s) => s.source === "claude"));

    const startRes = await mock.transport.fetch(
      new Request("http://preview.invalid/api/accounts/start?provider=codex"),
    );
    assert.equal(startRes.status, 200);
    assert.equal(((await startRes.json()) as { accountId: string | null }).accountId, "acct-codex-main");

    // 3. Mux socket handshake + subscription snapshot + ping/pong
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

    // 4. Posting a message appends to the transcript and pushes delta + state + sessions:delta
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

    // 5. Search respects typed `q` and `limit`
    const searchRes = await mock.transport.fetch(
      new Request("http://preview.invalid/api/sessions/claude/sess-checkout-retry/search?q=edge%20case&limit=10"),
    );
    assert.equal(searchRes.status, 200);
    const search = (await searchRes.json()) as { total: number; matches: { index: number }[] };
    assert.equal(search.total, 1);
    assert.equal(search.matches[0]?.index, initialCount);

    // 6. Creating a new session emits sessions:delta and makes it readable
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

    // 7. Answering the pending ACP question clears asking state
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

    // 8. Multipart POST /api/uploads returns OpenAPI Attachment and serves via GET /api/fs/download
    const form = new FormData();
    form.append("file", new Blob(["synthetic image bytes"], { type: "image/png" }), "shot.png");
    const uploadRes = await mock.transport.fetch(
      new Request("http://preview.invalid/api/uploads", { method: "POST", body: form }),
    );
    assert.equal(uploadRes.status, 200);
    const uploaded = (await uploadRes.json()) as {
      isImage: boolean;
      name: string;
      path: string;
      sizeBytes: number;
    };
    assert.equal(uploaded.isImage, true);
    assert.equal(uploaded.name, "shot.png");
    assert.equal(uploaded.path, "/Users/alex/.droppen/uploads/shot.png");
    assert.equal(uploaded.sizeBytes, "synthetic image bytes".length);

    const downloadRes = await mock.transport.fetch(
      new Request(`http://preview.invalid/api/fs/download?path=${encodeURIComponent(uploaded.path)}&inline=true`),
    );
    assert.equal(downloadRes.status, 200);
    assert.equal(downloadRes.headers.get("content-type"), "image/png");
    assert.equal(downloadRes.headers.get("content-disposition"), "inline");
    assert.equal(await downloadRes.text(), "synthetic image bytes");

    // 9. Unknown socket URLs fail loudly instead of silently returning MockMuxSocket
    assert.throws(() => mock.transport.openSocket("/api/agg/ws"), /unsupported socket URL/);
    assert.throws(
      () => mock.transport.openSocket("/api/sessions/claude/sess-checkout-retry/ws"),
      /unsupported socket URL/,
    );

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

test("contract: real FeedHub and SessionFeedPool consume MockTransport frames end-to-end", async (t) => {
  const clock = createClock(FIXED_NOW_MS);
  const mock = createMockServer(createDefaultMockState(clock), { replyDelayMs: 0 });
  const receivedFrames: Record<string, unknown>[] = [];
  const sentClientFrames: Record<string, unknown>[] = [];
  let opened = false;
  let sawResync = false;

  const hub = new FeedHub({
    socketUrl: (path) => mock.transport.socketUrl(path),
    openSocket: (url) => {
      const sock = mock.transport.openSocket(url);
      const origSend = sock.send.bind(sock);
      sock.send = (data: string) => {
        try {
          sentClientFrames.push(JSON.parse(data) as Record<string, unknown>);
        } catch {
          // ignore non-JSON frames
        }
        origSend(data);
      };
      return sock;
    },
    noteFailure: () => undefined,
    inflate: null,
    compress: () => false,
    random: () => 0,
  });

  const pool = createSessionFeedPool(
    {
      openFeed: (target) => hub.open(target),
      socketUrl: async () => {
        throw new Error("should stay multiplexed on FeedHub");
      },
      openSocket: () => {
        throw new Error("should stay multiplexed on FeedHub");
      },
      noteFailure: () => undefined,
      fetchHistory: async () => ({ status: 500 }),
      fetchState: async () => null,
    },
    { cached: 8, idleSockets: 2, idleMs: 60_000 },
  );

  let releaseFeed: (() => void) | null = null;
  let unsubFeed: (() => void) | null = null;
  t.after(() => {
    unsubFeed?.();
    releaseFeed?.();
    for (const feed of pool.held()) feed.stop();
    hub.shutdown();
    mock.dispose();
  });

  hub.start({
    onFrame: (frame) => receivedFrames.push(frame),
    onOpen: () => {
      opened = true;
    },
    onClose: () => undefined,
  });

  // 1. FeedHub negotiates mux mode and receives settings + sessions:snapshot
  await waitUntil(
    () =>
      opened &&
      hub.mode === "mux" &&
      receivedFrames.some((f) => f.type === "settings") &&
      receivedFrames.some((f) => f.type === "sessions:snapshot"),
    "FeedHub mux handshake and initial frames",
  );
  const settingsFrame = receivedFrames.find((f) => f.type === "settings");
  assert.equal(settingsFrame?.hostname, "studio-mac");
  const snapshotFrame = receivedFrames.find((f) => f.type === "sessions:snapshot");
  const listedSessions = snapshotFrame?.sessions as { id: string }[];
  assert.ok(listedSessions.some((s) => s.id === "sess-checkout-retry"));

  // 2. Real SessionFeedPool receives snapshot through FeedHub
  const feed = pool.feed("claude", "sess-checkout-retry");
  unsubFeed = feed.subscribe(() => {
    if (feed.getView().isResyncing) sawResync = true;
  });
  releaseFeed = pool.acquire(feed, { current: true });

  await waitUntil(
    () => feed.getView().connection === "live" && feed.getView().data !== null,
    "SessionFeedPool live snapshot",
  );
  const beforeData = feed.getView().data!;
  const beforeLen = beforeData.items.length;
  assert.equal(beforeData.summary.id, "sess-checkout-retry");
  assert.ok(beforeLen > 0);
  assert.equal(beforeData.account?.label, "Work Pro");
  assert.ok(typeof beforeData.prefixFp === "string" && beforeData.prefixFp.length > 0);

  // 3. Posting a message updates SessionFeedPool via live delta + state frames and notifies FeedHub
  const sendRes = await mock.transport.fetch(
    new Request("http://preview.invalid/api/sessions/claude/sess-checkout-retry/message", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ text: "Verify contract test delta delivery" }),
    }),
  );
  assert.equal(sendRes.status, 200);

  await waitUntil(
    () => (feed.getView().data?.items.length ?? 0) === beforeLen + 1,
    "SessionFeedPool delta append",
  );
  assert.equal(feed.getView().data?.items.at(-1)?.text, "Verify contract test delta delivery");
  assert.ok(
    receivedFrames.some(
      (f) =>
        f.type === "sessions:delta" &&
        Array.isArray(f.upserts) &&
        f.upserts.some((u) => (u as { id?: string }).id === "sess-checkout-retry"),
    ),
    "FeedHub must receive sessions:delta after message post",
  );

  // 4. Draft frames delivered over FeedHub populate SessionFeedPool's DraftStore
  mock.pushSessionDraft("claude", "sess-checkout-retry", [{ index: 0, kind: "thinking", thinkingTokens: 88 }]);
  await waitUntil(() => feed.drafts.get().tokens === 88, "SessionFeedPool draft frame");
  assert.equal(feed.drafts.get().tokens, 88);

  mock.pushSessionDraft("claude", "sess-checkout-retry", []);
  await waitUntil(() => feed.drafts.get().tokens === null, "SessionFeedPool draft clear");

  // 5. Live delta delivery must never fall back to resync (otherwise resync could mask delta schema drift)
  assert.deepEqual(
    sentClientFrames.filter((f) => f.type === "resync"),
    [],
    "SessionFeedPool must not request resync during normal live delta delivery",
  );
  assert.equal(sawResync, false, "SessionFeedPool must never enter isResyncing during live delta delivery");
});

test("contract: drifted live delta field triggers resync so zero-resync contract catches it", async (t) => {
  const clock = createClock(FIXED_NOW_MS);
  const mock = createMockServer(createDefaultMockState(clock), { replyDelayMs: 0 });
  const sentClientFrames: Record<string, unknown>[] = [];
  let mutatedLiveDelta = false;

  const hub = new FeedHub({
    socketUrl: (path) => mock.transport.socketUrl(path),
    openSocket: (url) => {
      const sock = mock.transport.openSocket(url);
      const origSend = sock.send.bind(sock);
      sock.send = (data: string) => {
        try {
          sentClientFrames.push(JSON.parse(data) as Record<string, unknown>);
        } catch {
          // ignore non-JSON frames
        }
        origSend(data);
      };
      let handler: ((event: { data: unknown }) => void) | null = null;
      Object.defineProperty(sock, "onmessage", {
        configurable: true,
        get: () => handler,
        set: (fn: ((event: { data: unknown }) => void) | null) => {
          handler = fn
            ? (ev) => {
                if (!mutatedLiveDelta && typeof ev.data === "string") {
                  const parsed = JSON.parse(ev.data) as Record<string, unknown>;
                  if (parsed.type === "delta" && "items" in parsed) {
                    mutatedLiveDelta = true;
                    const { items, ...rest } = parsed;
                    fn({ data: JSON.stringify({ ...rest, entries: items }) });
                    return;
                  }
                }
                fn(ev);
              }
            : null;
        },
      });
      return sock;
    },
    noteFailure: () => undefined,
    inflate: null,
    compress: () => false,
    random: () => 0,
  });

  const pool = createSessionFeedPool(
    {
      openFeed: (target) => hub.open(target),
      socketUrl: async () => {
        throw new Error("should stay multiplexed on FeedHub");
      },
      openSocket: () => {
        throw new Error("should stay multiplexed on FeedHub");
      },
      noteFailure: () => undefined,
      fetchHistory: async () => ({ status: 500 }),
      fetchState: async () => null,
    },
    { cached: 8, idleSockets: 2, idleMs: 60_000 },
  );

  let releaseFeed: (() => void) | null = null;
  t.after(() => {
    releaseFeed?.();
    for (const feed of pool.held()) feed.stop();
    hub.shutdown();
    mock.dispose();
  });

  hub.start({
    onFrame: () => undefined,
    onOpen: () => undefined,
    onClose: () => undefined,
  });

  const feed = pool.feed("claude", "sess-checkout-retry");
  releaseFeed = pool.acquire(feed, { current: true });
  await waitUntil(
    () => feed.getView().connection === "live" && feed.getView().data !== null,
    "initial live snapshot",
  );

  const sendRes = await mock.transport.fetch(
    new Request("http://preview.invalid/api/sessions/claude/sess-checkout-retry/message", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ text: "Trigger drifted delta" }),
    }),
  );
  assert.equal(sendRes.status, 200);

  await waitUntil(
    () => mutatedLiveDelta && sentClientFrames.some((f) => f.type === "resync"),
    "resync emitted after drifted delta frame",
  );
  assert.ok(sentClientFrames.some((f) => f.type === "resync"));
});
