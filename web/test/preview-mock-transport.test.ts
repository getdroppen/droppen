import assert from "node:assert/strict";
import test from "node:test";
import i18next from "i18next";
import { ApiError, errorText } from "../src/api/errors.js";
import { FeedHub } from "../src/app/feed-hub.js";
import { createSessionFeedPool } from "../src/features/sessions/session-feed-pool.js";
import { isTerminalGoneFrame } from "../src/features/terminals/reconnect.js";
import { zhCN } from "../src/i18n/zh-CN.js";
import { createClock, FIXED_NOW_MS } from "../fixtures/datasets/common.js";
import {
  createDefaultMockState,
  createMockServer,
  MAX_USAGE_STATS_DAYS,
  OFFLINE_COPY_SEND_BLOCK_REASON,
  OFFLINE_NO_COPY_SEND_BLOCK_REASON,
  OFFLINE_UNAVAILABLE_HINT,
} from "../fixtures/mock-transport.js";
import { getScenario } from "../fixtures/scenarios/index.js";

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

test("MockTransport serves OpenAPI routes, typed attachments, and records non-crashing diagnostics for unknown sockets and frames", async () => {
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

    // 9. Unknown socket URLs and unrecognized mux frames record diagnostics and emit console.error (M4)
    const observedCounts: number[] = [];
    const unsubDiag = mock.onDiagnostics((items) => observedCounts.push(items.length));
    const loggedErrors: string[] = [];
    const origConsoleError = console.error;
    console.error = (...args: unknown[]) => {
      loggedErrors.push(args.map(String).join(" "));
    };

    try {
      let aggCloseCode: number | undefined;
      const aggWs = mock.transport.openSocket("/api/agg/ws");
      aggWs.onclose = (ev) => {
        aggCloseCode = ev.code;
      };
      let legacyClosed = false;
      const legacyWs = mock.transport.openSocket("/api/sessions/claude/sess-checkout-retry/ws");
      legacyWs.onclose = () => {
        legacyClosed = true;
      };
      ws.send(JSON.stringify({ type: "unsupported_future_op", value: 1 }));
      ws.send("{not valid json");
      await flushMicrotasks();

      assert.equal(aggCloseCode, 4404, "unsupported socket must close asynchronously with 4404");
      assert.equal(legacyClosed, true, "unsupported legacy session socket must close asynchronously");
      const diags = mock.diagnostics();
      assert.equal(diags.length, 4);
      assert.equal(diags[0]?.kind, "unsupported-socket");
      assert.equal(diags[0]?.detail, "/api/agg/ws");
      assert.equal(diags[1]?.kind, "unsupported-socket");
      assert.equal(diags[2]?.kind, "unknown-frame");
      assert.equal(diags[3]?.kind, "unknown-frame");
      assert.deepEqual(observedCounts, [1, 2, 3, 4]);
      assert.equal(loggedErrors.length, 4, "every diagnostic must call console.error");
      assert.ok(loggedErrors[0]?.includes("/api/agg/ws"));

      // L-r3-1: unregistered REST route records an `unhandled-route` diagnostic & logs console.error,
      // while a deliberate 404 from a registered route does NOT record any diagnostic.
      mock.clearDiagnostics();
      loggedErrors.length = 0;

      const intentional404 = await mock.transport.fetch(
        new Request("http://preview.invalid/api/sessions/claude/does-not-exist"),
      );
      assert.equal(intentional404.status, 404);
      assert.equal(mock.diagnostics().length, 0, "deliberate 404 on a registered route must not record a diagnostic");
      assert.equal(loggedErrors.length, 0, "deliberate 404 must not call console.error");

      const unmockedRes = await mock.transport.fetch(
        new Request("http://preview.invalid/api/unmocked-preview-gap"),
      );
      assert.equal(unmockedRes.status, 404);
      const unmockedBody = (await unmockedRes.json()) as { error: string };
      assert.equal(unmockedBody.error, "mock_not_found");
      assert.equal(mock.diagnostics().length, 1, "unregistered REST route must record 1 diagnostic");
      assert.equal(mock.diagnostics()[0]?.kind, "unhandled-route");
      assert.equal(mock.diagnostics()[0]?.detail, "GET /api/unmocked-preview-gap");
      assert.equal(loggedErrors.length, 1, "unregistered REST route must emit console.error");
      assert.ok(loggedErrors[0]?.includes("GET /api/unmocked-preview-gap"));
    } finally {
      console.error = origConsoleError;
    }

    mock.clearDiagnostics();
    assert.equal(mock.diagnostics().length, 0);
    unsubDiag();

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
  const rawServerFrames: Record<string, unknown>[] = [];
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
      let handler: ((event: { data: unknown }) => void) | null = null;
      Object.defineProperty(sock, "onmessage", {
        configurable: true,
        get: () => handler,
        set: (fn: ((event: { data: unknown }) => void) | null) => {
          handler = fn
            ? (ev) => {
                if (typeof ev.data === "string") {
                  try {
                    rawServerFrames.push(JSON.parse(ev.data) as Record<string, unknown>);
                  } catch {
                    // ignore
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
  // and include monotonic turn/v counters matching real stream-draft.ts frames
  mock.pushSessionDraft("claude", "sess-checkout-retry", [{ index: 0, kind: "thinking", thinkingTokens: 88 }]);
  await waitUntil(() => feed.drafts.get().tokens === 88, "SessionFeedPool draft frame");
  assert.equal(feed.drafts.get().tokens, 88);

  mock.pushSessionDraft("claude", "sess-checkout-retry", []);
  await waitUntil(() => feed.drafts.get().tokens === null, "SessionFeedPool draft clear");

  mock.pushSessionDraft("claude", "sess-checkout-retry", [{ index: 0, kind: "thinking", thinkingTokens: 120 }]);
  await waitUntil(() => feed.drafts.get().tokens === 120, "SessionFeedPool next-turn draft frame");

  const draftFrames = rawServerFrames.filter((f) => f.type === "draft");
  assert.equal(draftFrames.length, 3);
  assert.equal(draftFrames[0]?.turn, 1);
  assert.equal(draftFrames[0]?.v, 1);
  assert.equal(draftFrames[1]?.turn, 1);
  assert.equal(draftFrames[1]?.v, 2);
  assert.equal(draftFrames[2]?.turn, 2);
  assert.equal(draftFrames[2]?.v, 3);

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

test("PR 2 OpenAPI routes: queues, tasks, subagents, accounts, ACP, schedules, screens, terminals, SSE chat, and error injection", async () => {
  const clock = createClock(FIXED_NOW_MS);
  const mock = createMockServer(getScenario("session-approvals").createState(clock), { replyDelayMs: 0 });
  try {
    // 1. Steer & cancel queued messages
    const steerRes = await mock.transport.fetch(
      new Request("http://preview.invalid/api/sessions/claude/sess-approvals-live/queue/q-approve-1/steer", {
        method: "POST",
      }),
    );
    assert.equal(steerRes.status, 200);
    assert.equal(
      mock.state.sessions.get("claude/sess-approvals-live")?.summary.resident?.queuedMessages[0]?.steered,
      true,
    );

    const dropRes = await mock.transport.fetch(
      new Request("http://preview.invalid/api/sessions/claude/sess-approvals-live/queue/q-approve-2", {
        method: "DELETE",
      }),
    );
    assert.equal(dropRes.status, 200);
    assert.equal(mock.state.sessions.get("claude/sess-approvals-live")?.summary.resident?.queued, 1);

    // 2. Accounts POST (201), GET env, DELETE rest, limit-events
    const createAcct = await mock.transport.fetch(
      new Request("http://preview.invalid/api/accounts", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          label: "Preview Env",
          provider: "claude",
          kind: "env",
          env: "ANTHROPIC_BASE_URL=https://preview.example.test\nANTHROPIC_AUTH_TOKEN=test",
        }),
      }),
    );
    assert.equal(createAcct.status, 201);
    const createdAcct = (await createAcct.json()) as { id: string; envKeys?: string[] };
    assert.deepEqual(createdAcct.envKeys, ["ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN"]);

    const envRes = await mock.transport.fetch(
      new Request(`http://preview.invalid/api/accounts/${createdAcct.id}/env`),
    );
    assert.equal(envRes.status, 200);
    assert.ok(((await envRes.json()) as { env: string }).env.includes("preview.example.test"));

    // 3. ACP PUT, POST check, GET check, DELETE
    const putAcp = await mock.transport.fetch(
      new Request("http://preview.invalid/api/acp/agents/custom-acp", {
        method: "PUT",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ name: "Custom ACP", command: "custom-acp", args: ["--stdio"] }),
      }),
    );
    assert.equal(putAcp.status, 200);
    const checkAcp = await mock.transport.fetch(
      new Request("http://preview.invalid/api/acp/agents/custom-acp/check", { method: "POST" }),
    );
    assert.equal(checkAcp.status, 200);
    assert.equal(((await checkAcp.json()) as { state: string }).state, "ready");

    // 4. Instant Chat SSE stream + persistence
    const newChatRes = await mock.transport.fetch(
      new Request("http://preview.invalid/api/chats/new", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ backend: "api", model: "preview-balanced" }),
      }),
    );
    assert.equal(newChatRes.status, 200);
    const { id: chatId } = (await newChatRes.json()) as { id: string };
    const sseRes = await mock.transport.fetch(
      new Request(`http://preview.invalid/api/api-chats/${chatId}/message`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ text: "Verify SSE framing" }),
      }),
    );
    assert.equal(sseRes.status, 200);
    assert.ok((sseRes.headers.get("content-type") ?? "").includes("text/event-stream"));
    const sseBody = await sseRes.text();
    assert.ok(sseBody.includes('"type":"delta"'));
    assert.ok(sseBody.includes('"type":"done"'));
    const chatAfter = (await (
      await mock.transport.fetch(new Request(`http://preview.invalid/api/api-chats/${chatId}`))
    ).json()) as { messages: { role: string }[] };
    assert.equal(chatAfter.messages.length, 2);

    // 5. Scheduled tasks CRUD + stats ?days=7|30|90 + fs ~
    const createSched = await mock.transport.fetch(
      new Request("http://preview.invalid/api/scheduled-tasks", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          name: "Smoke cron",
          source: "claude",
          cwd: "/Users/alex/code/shop-api",
          expr: "0 10 * * *",
          prompt: "Run smoke checks",
        }),
      }),
    );
    assert.equal(createSched.status, 200);
    const sched = (await createSched.json()) as { id: string };
    assert.equal(
      (await mock.transport.fetch(new Request(`http://preview.invalid/api/scheduled-tasks/${sched.id}`, { method: "DELETE" }))).status,
      200,
    );

    const stats90 = (await (
      await mock.transport.fetch(new Request("http://preview.invalid/api/stats/usage?days=90"))
    ).json()) as { windowDays: number; daily: unknown[] };
    assert.equal(stats90.windowDays, 90);
    assert.equal(stats90.daily.length, 90);

    const statsCapped = (await (
      await mock.transport.fetch(new Request("http://preview.invalid/api/stats/usage?days=9999"))
    ).json()) as { windowDays: number; daily: unknown[] };
    assert.equal(statsCapped.windowDays, MAX_USAGE_STATS_DAYS);
    assert.equal(statsCapped.daily.length, MAX_USAGE_STATS_DAYS);

    const homeList = await mock.transport.fetch(new Request("http://preview.invalid/api/fs/list?path=~"));
    assert.equal(homeList.status, 200);

    // 6. Terminal WS replay + gone sentinel (`[terminal not found]`)
    const liveTerm = mock.transport.openSocket("/api/terminals/term-shop-api/ws");
    const liveOut: string[] = [];
    liveTerm.onmessage = (ev) => liveOut.push(String(ev.data));
    await flushMicrotasks();
    assert.ok(liveOut[0]?.includes("shop-api"));
    liveTerm.send(JSON.stringify({ type: "input", data: "ls" }));
    liveTerm.send(JSON.stringify({ type: "input", data: "\r" }));
    assert.ok(liveOut.some((chunk) => chunk.includes("README.md")));
    liveTerm.close();

    const goneTerm = mock.transport.openSocket("/api/terminals/does-not-exist/ws");
    const goneOut: string[] = [];
    goneTerm.onmessage = (ev) => goneOut.push(String(ev.data));
    await flushMicrotasks();
    assert.equal(isTerminalGoneFrame(goneOut[0] ?? ""), true);

    // 7. One-shot write error injection & offline-copy 503 gate
    let consumed = false;
    mock.injectNextWriteError("403-limited", () => {
      consumed = true;
    });
    const blocked = await mock.transport.fetch(
      new Request("http://preview.invalid/api/notify/test", { method: "POST" }),
    );
    assert.equal(blocked.status, 403);
    assert.equal(consumed, true);
    const nextOk = await mock.transport.fetch(
      new Request("http://preview.invalid/api/notify/test", { method: "POST" }),
    );
    assert.equal(nextOk.status, 200);

    mock.setConnectionMode("offline-copy");
    assert.equal(mock.driver.info.get().readOnly, undefined);
    assert.equal(mock.driver.info.get().live, "copy");
    assert.equal(mock.driver.info.get().state, "offline");
    assert.equal(mock.transport.current, "offline");
    const offlineWrite = await mock.transport.fetch(
      new Request("http://preview.invalid/api/notify/test", { method: "POST" }),
    );
    assert.equal(offlineWrite.status, 503);
    const offlineBody = (await offlineWrite.json()) as { error: string; message: string; hint: string };
    assert.equal(offlineBody.error, "machine_offline");
    assert.equal(offlineBody.hint, OFFLINE_UNAVAILABLE_HINT);
    assert.equal(errorText(new ApiError(offlineBody)), OFFLINE_UNAVAILABLE_HINT);
    mock.setConnectionMode("online");
    assert.equal(mock.driver.info.get().live, "live");
    assert.equal(mock.transport.current, "live");
  } finally {
    mock.dispose();
  }
});

test("contract: live triggers, progress frames, fromCopy, and version drift consume cleanly with zero resync", async (t) => {
  const clock = createClock(FIXED_NOW_MS);
  const state = getScenario("session-errors").createState(clock);
  state.versionDriftTo = "0.2.154+preview";
  const mock = createMockServer(state, { replyDelayMs: 0 });
  const receivedFrames: Record<string, unknown>[] = [];
  const sentClientFrames: Record<string, unknown>[] = [];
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
          // ignore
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
    { cached: 8, idleSockets: 4, idleMs: 60_000 },
  );

  const cleanups: Array<() => void> = [];
  t.after(() => {
    for (const fn of cleanups) fn();
    for (const feed of pool.held()) feed.stop();
    hub.shutdown();
    mock.dispose();
  });

  hub.start({
    onFrame: (frame) => receivedFrames.push(frame),
    onOpen: () => undefined,
    onClose: () => undefined,
  });

  // 1. Live session + all interactive triggers (stream, permission, question, queue, rotation) with ZERO resync
  const liveFeed = pool.feed("claude", "sess-cli-error");
  cleanups.push(
    liveFeed.subscribe(() => {
      if (liveFeed.getView().isResyncing) sawResync = true;
    }),
  );
  cleanups.push(pool.acquire(liveFeed, { current: true }));
  await waitUntil(() => liveFeed.getView().data !== null, "sess-cli-error initial snapshot");

  const startItems = liveFeed.getView().data!.items.length;
  assert.equal(mock.triggerStreamingReply("claude", "sess-cli-error"), true);
  await waitUntil(
    () => (liveFeed.getView().data?.items.length ?? 0) === startItems + 4,
    "triggerStreamingReply delta items (user + tool_use + tool_result + assistant)",
  );

  assert.ok(mock.triggerPermissionPrompt("claude", "sess-cli-error", "claude"));
  await waitUntil(
    () => (liveFeed.getView().data?.permissions?.length ?? 0) === 1,
    "triggerPermissionPrompt state frame",
  );

  assert.ok(mock.triggerQuestionPrompt("claude", "sess-cli-error"));
  await waitUntil(
    () => (liveFeed.getView().data?.questions?.length ?? 0) === 1,
    "triggerQuestionPrompt delta + state frames",
  );

  assert.equal(mock.triggerQueuedMessage("claude", "sess-cli-error"), true);
  await waitUntil(
    () => (liveFeed.getView().data?.summary.resident?.queued ?? 0) === 1,
    "triggerQueuedMessage state frame",
  );

  assert.equal(mock.triggerQuotaRotation("claude", "sess-cli-error"), true);
  await waitUntil(
    () => liveFeed.getView().data?.rotation?.outcome === "switched",
    "triggerQuotaRotation state frame",
  );

  // 2. Progress frame (`sess-opening`) populates feed opening state
  const openingFeed = pool.feed("claude", "sess-opening");
  cleanups.push(pool.acquire(openingFeed, { current: false }));
  await waitUntil(
    () => openingFeed.getView().opening?.stage === "copy" && openingFeed.getView().opening?.done === 3,
    "SessionOpening progress frame",
  );

  // 3. Offline read-only copy (`sess-offline-copy`) sets fromCopy=true
  const copyFeed = pool.feed("claude", "sess-offline-copy");
  cleanups.push(pool.acquire(copyFeed, { current: false }));
  await waitUntil(
    () => copyFeed.getView().data?.fromCopy === true,
    "offline copy snapshot fromCopy=true",
  );

  // 4. Version drift emits second settings frame with updated serverVersion
  await waitUntil(
    () => receivedFrames.some((f) => f.type === "settings" && f.serverVersion === "0.2.154+preview"),
    "VersionBanner drift settings frame",
  );

  // 5. Assert ZERO resync frames across the entire multi-trigger run
  assert.deepEqual(
    sentClientFrames.filter((f) => f.type === "resync"),
    [],
    "PR 2 triggers and WS frames must never fall back to resync",
  );
  assert.equal(sawResync, false, "SessionFeedPool must never enter isResyncing");
});

test("contract: offline-copy models offline.ts without readOnly, delivers sendBlockReason with zero resync, and returns 503 hint", async (t) => {
  const clock = createClock(FIXED_NOW_MS);
  const mock = createMockServer(getScenario("error-offline").createState(clock), { replyDelayMs: 0 });
  const sentClientFrames: Record<string, unknown>[] = [];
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
          // ignore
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

  const cleanups: Array<() => void> = [];
  t.after(() => {
    for (const fn of cleanups) fn();
    for (const feed of pool.held()) feed.stop();
    hub.shutdown();
    mock.dispose();
  });

  // MachineInfo must never set `readOnly: true` (that flag means local gateway viewing another device),
  // and `canManage` follows real `isAdmin` semantics rather than flipping to `false` when offline.
  assert.equal(mock.driver.info.get().readOnly, undefined);
  assert.equal(mock.driver.info.get().canManage, true);
  assert.equal(mock.driver.info.get().state, "offline");
  assert.equal(mock.driver.info.get().live, "copy");
  assert.equal(mock.transport.current, "offline");

  // Limited/non-admin viewer keeps `canManage: false` across online and offline modes.
  const limitedMock = createMockServer(getScenario("error-offline").createState(clock), {
    replyDelayMs: 0,
    canManage: false,
  });
  t.after(() => limitedMock.dispose());
  assert.equal(limitedMock.driver.info.get().canManage, false);
  limitedMock.setConnectionMode("online");
  assert.equal(limitedMock.driver.info.get().canManage, false);

  hub.start({
    onFrame: () => undefined,
    onOpen: () => undefined,
    onClose: () => undefined,
  });

  const feed = pool.feed("claude", "sess-offline-copy");
  cleanups.push(
    feed.subscribe(() => {
      if (feed.getView().isResyncing) sawResync = true;
    }),
  );
  cleanups.push(pool.acquire(feed, { current: true }));

  await waitUntil(() => feed.getView().data !== null, "offline-copy initial snapshot");
  const snapData = feed.getView().data!;
  assert.equal(snapData.fromCopy, true);
  assert.equal(snapData.canSend, false);
  assert.equal(snapData.sendBlockReason, OFFLINE_COPY_SEND_BLOCK_REASON);
  assert.equal(snapData.cliChoice, null);
  assert.equal(snapData.account, null);
  assert.equal(snapData.summary.activity, "idle");

  // Also test live online -> offline-copy state transition on an active session
  const activeFeed = pool.feed("claude", "sess-cli-error");
  cleanups.push(
    activeFeed.subscribe(() => {
      if (activeFeed.getView().isResyncing) sawResync = true;
    }),
  );
  cleanups.push(pool.acquire(activeFeed, { current: false }));
  await waitUntil(() => activeFeed.getView().data !== null, "sess-cli-error snapshot in offline-copy");
  assert.equal(activeFeed.getView().data?.fromCopy, true);
  assert.equal(activeFeed.getView().data?.canSend, false);
  assert.equal(activeFeed.getView().data?.sendBlockReason, OFFLINE_COPY_SEND_BLOCK_REASON);

  // Toggle back to online, then back to offline-copy via live state frames
  const modeChanges: string[] = [];
  cleanups.push(mock.transport.onMode((m) => modeChanges.push(m)));
  mock.setConnectionMode("online");
  await waitUntil(() => activeFeed.getView().data?.canSend === true, "sess-cli-error restored online");
  assert.equal(mock.transport.current, "live");

  mock.setConnectionMode("offline-copy");
  await waitUntil(
    () =>
      activeFeed.getView().data?.fromCopy === true &&
      activeFeed.getView().data?.canSend === false &&
      activeFeed.getView().data?.sendBlockReason === OFFLINE_COPY_SEND_BLOCK_REASON,
    "sess-cli-error live offline-copy state frame",
  );
  assert.deepEqual(modeChanges, ["live", "offline"]);

  // Writes while offline return 503 with matching error/message/hint
  const writeRes = await mock.transport.fetch(
    new Request("http://preview.invalid/api/sessions/claude/sess-offline-copy/message", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ text: "blocked offline" }),
    }),
  );
  assert.equal(writeRes.status, 503);
  const body = (await writeRes.json()) as { error: string; message: string; hint: string };
  assert.equal(body.error, "machine_offline");
  assert.equal(body.hint, OFFLINE_UNAVAILABLE_HINT);
  assert.equal(errorText(new ApiError(body)), OFFLINE_UNAVAILABLE_HINT);

  // sess-no-copy carries the exact real `noCopy` offline string
  const noCopyRes = await mock.transport.fetch(
    new Request("http://preview.invalid/api/sessions/codex/sess-no-copy"),
  );
  assert.equal(noCopyRes.status, 200);
  const noCopyBody = (await noCopyRes.json()) as {
    fromCopy?: boolean;
    canSend: boolean;
    sendBlockReason: string | null;
  };
  assert.equal(noCopyBody.fromCopy, true);
  assert.equal(noCopyBody.canSend, false);
  assert.equal(noCopyBody.sendBlockReason, OFFLINE_NO_COPY_SEND_BLOCK_REASON);

  // Zero resyncs across offline snapshot + live online/offline state frames
  assert.deepEqual(
    sentClientFrames.filter((f) => f.type === "resync"),
    [],
    "offline-copy snapshot and state frames must never trigger resync",
  );
  assert.equal(sawResync, false, "SessionFeedPool must never enter isResyncing during offline transitions");
});

test("contract: offline sendBlockReason, noCopy, and 503 hint follow i18next language changes live", async (t) => {
  if (!i18next.isInitialized) {
    await i18next.init({
      resources: {},
      lng: "en",
      fallbackLng: false,
      keySeparator: false,
      nsSeparator: false,
      interpolation: { escapeValue: false },
    });
  }
  const prevLang = i18next.language;
  i18next.addResourceBundle("zh-CN", "translation", zhCN, true, true);

  const clock = createClock(FIXED_NOW_MS);
  const mock = createMockServer(getScenario("error-offline").createState(clock), { replyDelayMs: 0 });
  const hub = new FeedHub({
    socketUrl: (path) => mock.transport.socketUrl(path),
    openSocket: (url) => mock.transport.openSocket(url),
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

  const cleanups: Array<() => void> = [];
  t.after(async () => {
    for (const fn of cleanups) fn();
    for (const feed of pool.held()) feed.stop();
    hub.shutdown();
    mock.dispose();
    await i18next.changeLanguage(prevLang || "en");
  });

  await i18next.changeLanguage("en");
  hub.start({ onFrame: () => undefined, onOpen: () => undefined, onClose: () => undefined });
  const offlineFeed = pool.feed("claude", "sess-offline-copy");
  const noCopyFeed = pool.feed("codex", "sess-no-copy");
  cleanups.push(pool.acquire(offlineFeed, { current: true }));
  cleanups.push(pool.acquire(noCopyFeed, { current: false }));

  await waitUntil(
    () => offlineFeed.getView().data !== null && noCopyFeed.getView().data !== null,
    "en offline snapshots",
  );
  assert.equal(offlineFeed.getView().data?.sendBlockReason, OFFLINE_COPY_SEND_BLOCK_REASON);
  assert.equal(noCopyFeed.getView().data?.sendBlockReason, OFFLINE_NO_COPY_SEND_BLOCK_REASON);

  // Switch live to zh-CN: frames re-emit localized offline copy & noCopy reasons
  await i18next.changeLanguage("zh-CN");
  await waitUntil(
    () =>
      offlineFeed.getView().data?.sendBlockReason === zhCN[OFFLINE_COPY_SEND_BLOCK_REASON] &&
      noCopyFeed.getView().data?.sendBlockReason === zhCN[OFFLINE_NO_COPY_SEND_BLOCK_REASON],
    "zh-CN live state frames",
  );

  // REST detail & 503 offline writes also return localized zh-CN text
  const noCopyRes = await mock.transport.fetch(
    new Request("http://preview.invalid/api/sessions/codex/sess-no-copy"),
  );
  const noCopyJson = (await noCopyRes.json()) as { sendBlockReason: string };
  assert.equal(noCopyJson.sendBlockReason, zhCN[OFFLINE_NO_COPY_SEND_BLOCK_REASON]);

  const writeRes = await mock.transport.fetch(
    new Request("http://preview.invalid/api/sessions/claude/sess-offline-copy/message", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ text: "blocked offline zh" }),
    }),
  );
  assert.equal(writeRes.status, 503);
  const writeBody = (await writeRes.json()) as { error: string; message: string; hint: string };
  assert.equal(writeBody.hint, zhCN[OFFLINE_UNAVAILABLE_HINT]);
  assert.equal(errorText(new ApiError(writeBody)), zhCN[OFFLINE_UNAVAILABLE_HINT]);
});

test("contract: Reconn holds sockets disconnected for reconnectHoldMs so reconnecting state is observable, then resumes with zero resync", async (t) => {
  const clock = createClock(FIXED_NOW_MS);
  const mock = createMockServer(createDefaultMockState(clock), {
    replyDelayMs: 0,
    reconnectHoldMs: 140,
  });
  const sentClientFrames: Record<string, unknown>[] = [];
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
          // ignore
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

  const cleanups: Array<() => void> = [];
  t.after(() => {
    for (const fn of cleanups) fn();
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
  cleanups.push(
    feed.subscribe(() => {
      if (feed.getView().isResyncing) sawResync = true;
    }),
  );
  cleanups.push(pool.acquire(feed, { current: true }));
  await waitUntil(() => feed.getView().connection === "live" && feed.getView().data !== null, "initial live feed");

  mock.setConnectionMode("reconnecting");
  await waitUntil(() => feed.getView().connection === "reconnecting", "feed enters reconnecting");
  assert.equal(mock.driver.info.get().live, "connecting");

  // Still visibly reconnecting midway through the hold window (not instantaneously reconnected)
  await new Promise((resolve) => setTimeout(resolve, 60));
  assert.equal(feed.getView().connection, "reconnecting");
  assert.equal(mock.getConnectionMode(), "reconnecting");

  // Once reconnectHoldMs elapses, FeedHub resumes cleanly with zero resync
  await waitUntil(() => feed.getView().connection === "live" && mock.getConnectionMode() === "online", "feed resumes live");
  assert.equal(mock.driver.info.get().live, "live");
  assert.deepEqual(
    sentClientFrames.filter((f) => f.type === "resync"),
    [],
    "reconnect hold recovery must resume without resync",
  );
  assert.equal(sawResync, false);
});

test("MockTransport enforces real startAccountFor rules and rejects non-UTF-8 claude chat attachments", async () => {
  const clock = createClock(FIXED_NOW_MS);
  const state = createDefaultMockState(clock);
  state.accounts = {
    accounts: state.accounts.accounts,
    defaultAccountId: null,
    defaultCodexAccountId: null,
    defaultAgyAccountId: null,
  };
  const mock = createMockServer(state, { replyDelayMs: 0 });
  try {
    // Automatic rotation picks the first free pool account (`auto`)
    const chosenRes = await mock.transport.fetch(
      new Request("http://preview.invalid/api/accounts/start?provider=claude"),
    );
    assert.equal(chosenRes.status, 200);
    const chosen = (await chosenRes.json()) as { accountId: string | null; reason: string };
    assert.equal(chosen.accountId, "acct-claude-work");
    assert.equal(chosen.reason, "auto");

    // Adding a duplicate local login for the same provider returns 409 duplicate_account
    const localCreate = await mock.transport.fetch(
      new Request("http://preview.invalid/api/accounts", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ label: "Local login", provider: "claude", kind: "local" }),
      }),
    );
    assert.equal(localCreate.status, 201);
    const dupLocal = await mock.transport.fetch(
      new Request("http://preview.invalid/api/accounts", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ label: "Another local", provider: "claude", kind: "local" }),
      }),
    );
    assert.equal(dupLocal.status, 409);
    assert.deepEqual(await dupLocal.json(), { error: "duplicate_account", existingLabel: "Local login" });

    // Non-UTF-8 uploaded attachment is rejected by claude chat start with 400
    const binForm = new FormData();
    binForm.append(
      "file",
      new Blob([new Uint8Array([0xff, 0xfe, 0x00])], { type: "application/octet-stream" }),
      "binary.bin",
    );
    const upRes = await mock.transport.fetch(
      new Request("http://preview.invalid/api/uploads", { method: "POST", body: binForm }),
    );
    assert.equal(upRes.status, 200);
    const uploaded = (await upRes.json()) as { path: string };

    const refusedRes = await mock.transport.fetch(
      new Request("http://preview.invalid/api/chats/new", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ backend: "claude", text: "take this", files: [uploaded.path] }),
      }),
    );
    assert.equal(refusedRes.status, 400);
    const refused = (await refusedRes.json()) as { error: string };
    assert.equal(refused.error, "binary.bin is not a UTF-8 text file a claude chat can take");
  } finally {
    mock.dispose();
  }
});

test("MockTransport accepts valid binary PDFs and rejects spoofed .pdf attachments on claude chat start", async () => {
  const clock = createClock(FIXED_NOW_MS);
  const mock = createMockServer(createDefaultMockState(clock), { replyDelayMs: 0 });
  try {
    // Valid PDF beginning with %PDF- magic plus arbitrary binary stream bytes
    const validPdfBytes = new Uint8Array([
      0x25, 0x50, 0x44, 0x46, 0x2d, 0x31, 0x2e, 0x37, 0x0a, 0xff, 0xfe, 0x00, 0x80,
    ]);
    const validForm = new FormData();
    validForm.append("file", new Blob([validPdfBytes], { type: "application/pdf" }), "spec.pdf");
    const validUp = await mock.transport.fetch(
      new Request("http://preview.invalid/api/uploads", { method: "POST", body: validForm }),
    );
    assert.equal(validUp.status, 200);
    const validUploaded = (await validUp.json()) as { path: string };

    const acceptedRes = await mock.transport.fetch(
      new Request("http://preview.invalid/api/chats/new", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ backend: "claude", text: "summarize pdf", files: [validUploaded.path] }),
      }),
    );
    assert.equal(acceptedRes.status, 200);
    const accepted = (await acceptedRes.json()) as { id: string; kind: string };
    assert.equal(accepted.kind, "claude");
    assert.ok(accepted.id.startsWith("chat-claude-preview-"));

    // Binary file disguised with .pdf extension (no %PDF- header) is rejected with 400
    const spoofedBinForm = new FormData();
    spoofedBinForm.append(
      "file",
      new Blob([new Uint8Array([0xff, 0xfe, 0x00, 0x01, 0x02])], { type: "application/pdf" }),
      "fake.pdf",
    );
    const spoofedBinUp = await mock.transport.fetch(
      new Request("http://preview.invalid/api/uploads", { method: "POST", body: spoofedBinForm }),
    );
    assert.equal(spoofedBinUp.status, 200);
    const spoofedBin = (await spoofedBinUp.json()) as { path: string };

    const refusedBinRes = await mock.transport.fetch(
      new Request("http://preview.invalid/api/chats/new", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ backend: "claude", text: "read fake pdf", files: [spoofedBin.path] }),
      }),
    );
    assert.equal(refusedBinRes.status, 400);
    const refusedBin = (await refusedBinRes.json()) as { error: string };
    assert.equal(refusedBin.error, "fake.pdf is not a valid PDF document");

    // Plain text file disguised with .pdf extension (no %PDF- header) is also rejected with 400
    const spoofedTxtForm = new FormData();
    spoofedTxtForm.append("file", new Blob(["not actually a pdf"], { type: "application/pdf" }), "notes.PDF");
    const spoofedTxtUp = await mock.transport.fetch(
      new Request("http://preview.invalid/api/uploads", { method: "POST", body: spoofedTxtForm }),
    );
    assert.equal(spoofedTxtUp.status, 200);
    const spoofedTxt = (await spoofedTxtUp.json()) as { path: string };

    const refusedTxtRes = await mock.transport.fetch(
      new Request("http://preview.invalid/api/chats/new", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ backend: "claude", text: "read notes pdf", files: [spoofedTxt.path] }),
      }),
    );
    assert.equal(refusedTxtRes.status, 400);
    const refusedTxt = (await refusedTxtRes.json()) as { error: string };
    assert.equal(refusedTxt.error, "notes.PDF is not a valid PDF document");
  } finally {
    mock.dispose();
  }
});
