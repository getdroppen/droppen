// Targeted regressions for composer typing smoothness (debounced drafts with
// guaranteed flush, CSS field-sizing + rAF-coalesced auto-grow, isolated draft
// state, IME/newline/paste/send flows) and API Chat / streaming Markdown
// performance (SSE throttling, final-frame completeness, block-memoized
// Markdown, and KaTeX caching).
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { installLiveDom } from "./live-dom.js";
import { MemoryStorage } from "./storage.js";

const container = installLiveDom({ act: true });
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");

const i18next = (await import("i18next")).default;
const { initReactI18next } = await import("react-i18next");
await i18next.use(initReactI18next).init({
  lng: "en",
  resources: {},
  keySeparator: false,
  nsSeparator: false,
  interpolation: { escapeValue: false },
});

const { act, Profiler } = await import("react");
const { createRoot } = await import("react-dom/client");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const router = await import("@tanstack/react-router");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const {
  flushSessionDraft,
  readSessionDraftSnapshot,
  scheduleSessionDraftWrite,
  sessionDraftKey,
  subscribeSessionDraft,
  writeSessionDraft,
} = await import("../src/features/sessions/session-draft.js");
const { autoGrowTextarea, cancelAutoGrowTextarea } = await import("../src/features/sessions/composer-controls.js");
const { Composer } = await import("../src/features/sessions/composer.js");
const { createDraftStore } = await import("../src/features/sessions/stream-draft.js");
const { ApiChatViewInner } = await import("../src/features/chat/api-chat-view.js");
const { splitMarkdownBlocks } = await import("../src/components/markdown-blocks.js");
const { installMath, Markdown, MathRendering } = await import("../src/components/markdown.js");
const mathKit = await import("../src/components/markdown-math.js");
installMath(mathKit);

type FeedState = import("../src/features/sessions/session-feed-pool.js").FeedState;
type SessionSummary = import("../src/api/schema.js").components["schemas"]["SessionSummary"];
type Transport = import("../src/lib/transport/types.js").Transport;

const nativeTextareaValueSetter = Object.getOwnPropertyDescriptor(
  window.HTMLTextAreaElement.prototype,
  "value",
)!.set!;

function setTextareaValue(textarea: HTMLTextAreaElement, value: string): void {
  nativeTextareaValueSetter.call(textarea, value);
  textarea.dispatchEvent(new window.Event("input", { bubbles: true }));
}

function makeFeedState(id: string): FeedState {
  const summary: SessionSummary = {
    source: "claude",
    id,
    title: "Composer perf session",
    cwd: "/home/demo/app",
    updatedAt: "2026-12-01T10:00:00Z",
    startedAt: "2026-12-01T09:00:00Z",
    lineCount: 2,
    sizeBytes: 256,
    scope: "owned",
    unread: false,
    unreadCount: 0,
    pinned: false,
    archived: false,
    activity: "idle",
    needsAttention: false,
    pendingPermissions: 0,
    pendingQuestions: 0,
    external: false,
    hasSubagents: false,
    subagents: [],
    resident: null,
  } as unknown as SessionSummary;
  return {
    items: [],
    startIndex: 0,
    endIndex: 0,
    totalItems: 0,
    hasMoreBefore: false,
    summary,
    canSend: true,
    sendBlockReason: null,
    injection: null,
    permissions: [],
    questions: [],
    receipts: [],
    cliChoice: { model: "sonnet", effort: "high", permission: "acceptEdits", at: "2026-12-01T09:30:00Z" },
    account: null,
    rotation: null,
    contextTokens: 1200,
    contextWindow: 200000,
    claudeRoot: "local",
    fromCopy: false,
    copyStale: false,
    isLive: true,
    isLoadingEarlier: false,
    isResyncing: false,
    historyError: null,
    syncState: "live",
  } as unknown as FeedState;
}

async function createMemoryRouterApp(node: React.ReactNode, queryClient: InstanceType<typeof QueryClient>) {
  const rootRoute = router.createRootRoute({
    component: () => (
      <QueryClientProvider client={queryClient}>
        <MachineProvider machine={LOCAL}>{node}</MachineProvider>
      </QueryClientProvider>
    ),
  });
  const indexRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "/", component: () => null });
  const chatRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "/chat", component: () => null });
  const settingsRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "/settings", component: () => null });
  const routeTree = rootRoute.addChildren([indexRoute, chatRoute, settingsRoute]);
  const r = router.createRouter({
    routeTree,
    history: router.createMemoryHistory({ initialEntries: ["/"] }),
  });
  await r.load();
  return <router.RouterProvider router={r} />;
}

/* ── 1. Debounced session draft writes + guaranteed lifecycle flush ──────── */

test("scheduleSessionDraftWrite coalesces storage I/O, notifies peers without self-echo, and flushes on lifecycle events", async () => {
  const storage = new MemoryStorage();
  let setCalls = 0;
  let removeCalls = 0;
  const origSet = storage.setItem.bind(storage);
  const origRemove = storage.removeItem.bind(storage);
  storage.setItem = (k, v) => {
    setCalls++;
    origSet(k, v);
  };
  storage.removeItem = (k) => {
    removeCalls++;
    origRemove(k);
  };

  const key = sessionDraftKey({ machine: LOCAL, source: "claude", id: "debounce-1" });
  const sender = {};
  const selfSeen: string[] = [];
  const peerSeen: string[] = [];
  const unsubSelf = subscribeSessionDraft(key, (s) => selfSeen.push(s.text), sender);
  const unsubPeer = subscribeSessionDraft(key, (s) => peerSeen.push(s.text));

  try {
    // 10 rapid keystrokes produce 0 synchronous localStorage writes and 0 self-notifications.
    for (let i = 1; i <= 10; i++) {
      scheduleSessionDraftWrite(storage, key, "hello world".slice(0, i), undefined, { delayMs: 80, sender });
    }
    assert.equal(setCalls, 0, "debounced typing writes 0 times synchronously");
    assert.deepEqual(selfSeen, [], "sender does not receive its own draft notifications");
    assert.equal(peerSeen.length, 10, "peer subscriber still stays in sync in memory");
    assert.equal(readSessionDraftSnapshot(storage, key).text, "hello worl", "in-process read sees pending draft");

    // pagehide flushes synchronously before the debounce timer fires.
    window.dispatchEvent(new window.Event("pagehide"));
    assert.equal(setCalls, 1, "pagehide flushes pending draft synchronously once");
    assert.ok(storage.values.has(key), "persisted to storage on pagehide");

    // beforeunload flushes synchronously too.
    scheduleSessionDraftWrite(storage, key, "before reload", undefined, { delayMs: 200, sender });
    assert.equal(setCalls, 1);
    window.dispatchEvent(new window.Event("beforeunload"));
    assert.equal(setCalls, 2, "beforeunload flushes pending draft synchronously");
    assert.equal(readSessionDraftSnapshot(storage, key).text, "before reload");

    // visibilitychange -> hidden flushes synchronously.
    const origVis = Object.getOwnPropertyDescriptor(document, "visibilityState");
    let visState: DocumentVisibilityState = "hidden";
    Object.defineProperty(document, "visibilityState", { configurable: true, get: () => visState });
    try {
      scheduleSessionDraftWrite(storage, key, "tab backgrounded", undefined, { delayMs: 200, sender });
      document.dispatchEvent(new window.Event("visibilitychange"));
      assert.equal(setCalls, 3, "visibilitychange(hidden) flushes pending draft");
      assert.equal(readSessionDraftSnapshot(storage, key).text, "tab backgrounded");
    } finally {
      if (origVis) Object.defineProperty(document, "visibilityState", origVis);
    }

    // Immediate writeSessionDraft("") (on submit) cancels any pending debounced write so it never resurrects.
    scheduleSessionDraftWrite(storage, key, "about to send", undefined, { delayMs: 50, sender });
    writeSessionDraft(storage, key, "", [], { sender });
    assert.equal(removeCalls, 1, "clearing draft removes key immediately");
    await new Promise((r) => setTimeout(r, 90));
    assert.equal(storage.values.has(key), false, "cancelled debounce timer never resurrects cleared draft");
    assert.equal(readSessionDraftSnapshot(storage, key).text, "");
  } finally {
    flushSessionDraft(key);
    unsubSelf();
    unsubPeer();
  }
});

/* ── 2. autoGrowTextarea CSS field-sizing + rAF coalescing fallback ──────── */

test("autoGrowTextarea skips scrollHeight when CSS field-sizing is supported and coalesces to <=1 read/frame otherwise", () => {
  const ta = document.createElement("textarea");
  ta.dataset.fieldSizing = "content";
  container.appendChild(ta);

  let scrollHeightReads = 0;
  Object.defineProperty(ta, "scrollHeight", {
    configurable: true,
    get() {
      scrollHeightReads++;
      return 64;
    },
  });

  const origCSS = globalThis.CSS;
  const origRaf = globalThis.requestAnimationFrame;
  const origCancelRaf = globalThis.cancelAnimationFrame;

  try {
    // Path A: browser supports CSS `field-sizing: content` -> 0 JS reflows.
    (globalThis as unknown as { CSS: { supports: (p: string, v: string) => boolean } }).CSS = {
      supports: (prop, val) => prop === "field-sizing" && val === "content",
    };
    for (let i = 0; i < 20; i++) autoGrowTextarea(ta);
    assert.equal(scrollHeightReads, 0, "CSS field-sizing path reads scrollHeight 0 times");

    // Path B: browser without CSS `field-sizing` -> coalesced to at most 1 scrollHeight read per rAF.
    (globalThis as unknown as { CSS: { supports: () => boolean } }).CSS = {
      supports: () => false,
    };
    const queued: FrameRequestCallback[] = [];
    globalThis.requestAnimationFrame = (cb) => {
      queued.push(cb);
      return queued.length;
    };
    globalThis.cancelAnimationFrame = () => undefined;

    for (let i = 0; i < 20; i++) autoGrowTextarea(ta);
    assert.equal(queued.length, 1, "20 rapid calls schedule only 1 rAF");
    assert.equal(scrollHeightReads, 0, "no synchronous scrollHeight read before rAF");
    queued[0]!(16);
    assert.equal(scrollHeightReads, 1, "rAF performs exactly 1 scrollHeight measurement");
    assert.equal(ta.style.height, "66px");

    // Unmount cleanup cancels pending rAF without measuring.
    let cancelledId = -1;
    globalThis.cancelAnimationFrame = (id) => {
      cancelledId = id;
    };
    autoGrowTextarea(ta);
    cancelAutoGrowTextarea(ta);
    assert.equal(cancelledId, 2, "cancelAutoGrowTextarea cancels pending rAF");
  } finally {
    (globalThis as unknown as { CSS: typeof CSS }).CSS = origCSS;
    globalThis.requestAnimationFrame = origRaf;
    globalThis.cancelAnimationFrame = origCancelRaf;
    ta.remove();
  }
});

/* ── 3. Composer typing, newline, paste, IME, draft flush/restore, send ─── */

test("Composer isolates typing renders, avoids per-keystroke storage I/O, supports newline/paste/IME, flushes on unmount, and clears on send", async (t) => {
  localStorage.clear();
  const postedMessages: Array<{ text: string; files?: string[] }> = [];
  let uploadedCount = 0;

  const transport: Transport = {
    fetch: async (req: Request) => {
      const url = new URL(req.url, "http://device.test");
      if (url.pathname === "/api/prefs") {
        return Response.json({ composerSend: "enter", transcriptStyle: "flat", math: "rendered", diagrams: "rendered" });
      }
      if (url.pathname === "/api/composer-prefs") {
        return Response.json({ defaults: {}, sessions: {} });
      }
      if (url.pathname.startsWith("/api/composer-prefs/")) {
        return Response.json({});
      }
      if (url.pathname === "/api/models") {
        return Response.json({
          source: "cache",
          models: [{ id: "sonnet", label: "Claude Sonnet", efforts: ["low", "high"], defaultEffort: "high" }],
        });
      }
      if (url.pathname === "/api/accounts") {
        return Response.json({ accounts: [], local: null });
      }
      if (url.pathname === "/api/quota") {
        return Response.json({ accounts: [], claude: null, codex: null });
      }
      if (url.pathname.endsWith("/checklist")) {
        return Response.json({ done: 0, total: 0, items: [] });
      }
      if (url.pathname.endsWith("/tasks")) {
        return Response.json({ tasks: [] });
      }
      if (url.pathname === "/api/uploads") {
        uploadedCount++;
        return Response.json({ path: `/uploads/u-${uploadedCount}/note.txt`, name: "note.txt", isImage: false });
      }
      if (url.pathname.endsWith("/message")) {
        const body = (await req.json()) as { text: string; files?: string[] };
        postedMessages.push(body);
        return Response.json({ ok: true, qid: "q-1" });
      }
      return Response.json({});
    },
    socketUrl: async (p: string) => p,
    openSocket: () => ({ readyState: 0, binaryType: "blob", send() {}, close() {}, onopen: null, onmessage: null, onclose: null }) as unknown as WebSocket,
  };

  registry.setShell("local", LOCAL);
  registry.openMachine(LOCAL, transport, {
    info: constantStore({ key: LOCAL, name: "local", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const drafts = createDraftStore();
  const detail = makeFeedState("comp-1");
  let composerReads = 0;
  Object.defineProperty(detail, "contextTokens", {
    enumerable: true,
    configurable: true,
    get() {
      composerReads++;
      return 1200;
    },
  });
  const draftKey = sessionDraftKey({ machine: LOCAL, source: "claude", id: "comp-1" });

  const host = container.appendChild(document.createElement("div"));
  let root = createRoot(host);

  t.after(async () => {
    flushSessionDraft();
    await act(async () => root.unmount());
    qc.clear();
    host.remove();
    localStorage.clear();
  });

  const renderComposer = async () => {
    const app = await createMemoryRouterApp(
      <Composer
        source="claude"
        id="comp-1"
        detail={detail}
        drafts={drafts}
        subtasks={[]}
        onQueueChanged={() => undefined}
      />,
      qc,
    );
    await act(async () => {
      root.render(app);
      await new Promise((r) => setTimeout(r, 40));
    });
  };

  await renderComposer();
  // Let initial React Query fetches settle before measuring typing isolation.
  await act(async () => {
    await new Promise((r) => setTimeout(r, 80));
  });
  const textarea = host.querySelector<HTMLTextAreaElement>("textarea")!;
  assert.ok(textarea, "Composer textarea is mounted");
  assert.equal(textarea.dataset.fieldSizing, undefined, "ComposerBox uses rAF-coalesced auto-grow for pixel-exact overflow parity");

  // Instrument Storage.prototype getItem/setItem during typing (jsdom's
  // localStorage is a Storage Proxy where own-property assignment writes a key).
  const storageProto = window.Storage.prototype;
  const origGet = storageProto.getItem;
  const origSet = storageProto.setItem;
  let lsGets = 0;
  let lsSets = 0;
  storageProto.getItem = function (k: string) {
    if (this === localStorage) lsGets++;
    return origGet.call(this, k);
  };
  storageProto.setItem = function (k: string, v: string) {
    if (this === localStorage) lsSets++;
    return origSet.call(this, k, v);
  };

  const readsBeforeTyping = composerReads;
  try {
    for (let i = 1; i <= 12; i++) {
      await act(async () => {
        setTextareaValue(textarea, "fast typing!".slice(0, i));
      });
    }
    assert.equal(lsSets, 0, "12 rapid keystrokes perform 0 synchronous localStorage.setItem calls");
    assert.equal(lsGets, 0, "12 rapid keystrokes perform 0 synchronous localStorage.getItem calls");
    assert.equal(textarea.value, "fast typing!");
    assert.equal(composerReads, readsBeforeTyping, "typing re-renders only ComposerDraftBox (0 outer Composer renders)");
  } finally {
    storageProto.getItem = origGet;
    storageProto.setItem = origSet;
  }

  // Shift+Enter inserts newline (does not submit).
  const shiftEnter = new window.KeyboardEvent("keydown", { key: "Enter", shiftKey: true, bubbles: true, cancelable: true });
  await act(async () => {
    textarea.dispatchEvent(shiftEnter);
  });
  assert.equal(shiftEnter.defaultPrevented, false, "Shift+Enter does not submit");
  assert.equal(postedMessages.length, 0);

  // IME Chinese composition: Enter while composing does NOT submit; compositionend commits value.
  await act(async () => {
    textarea.dispatchEvent(new window.CompositionEvent("compositionstart", { bubbles: true }));
    setTextareaValue(textarea, "fast typing!\nni hao");
    const imeEnter = new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true });
    Object.defineProperty(imeEnter, "isComposing", { value: true });
    textarea.dispatchEvent(imeEnter);
    assert.equal(postedMessages.length, 0, "Enter during IME composition never submits");
    nativeTextareaValueSetter.call(textarea, "fast typing!\n你好世界");
    textarea.dispatchEvent(new window.CompositionEvent("compositionend", { bubbles: true, data: "你好世界" }));
  });
  assert.equal(textarea.value, "fast typing!\n你好世界");

  // Unmount (session switch) flushes the pending draft synchronously to localStorage before unmount completes.
  await act(async () => {
    root.unmount();
  });
  assert.equal(readSessionDraftSnapshot(localStorage, draftKey).text, "fast typing!\n你好世界", "switching away flushes pending IME draft immediately");

  // Remount restores the flushed draft verbatim.
  root = createRoot(host);
  await renderComposer();
  const restoredTextarea = host.querySelector<HTMLTextAreaElement>("textarea")!;
  assert.equal(restoredTextarea.value, "fast typing!\n你好世界", "remounting session restores draft verbatim");

  // Paste file attachment into textarea -> uploads and attaches.
  const pasteFile = new window.File(["hello"], "note.txt", { type: "text/plain" });
  const pasteEv = new window.Event("paste", { bubbles: true, cancelable: true });
  Object.defineProperty(pasteEv, "clipboardData", { value: { files: [pasteFile] } });
  await act(async () => {
    restoredTextarea.dispatchEvent(pasteEv);
    await new Promise((r) => setTimeout(r, 40));
  });
  assert.equal(uploadedCount, 1, "pasting a file uploads attachment");

  // Enter submits message, clears textarea and localStorage draft immediately, and does not resurrect after debounce window.
  await act(async () => {
    restoredTextarea.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    await new Promise((r) => setTimeout(r, 40));
  });
  assert.equal(postedMessages.length, 1, "Enter submits message");
  assert.equal(postedMessages[0]!.text, "fast typing!\n你好世界");
  assert.deepEqual(postedMessages[0]!.files, ["/uploads/u-1/note.txt"]);
  assert.equal(restoredTextarea.value, "", "textarea clears after send");
  assert.equal(localStorage.getItem(draftKey), null, "draft key removed synchronously on send");
  await new Promise((r) => setTimeout(r, 340));
  assert.equal(localStorage.getItem(draftKey), null, "debounced timer never resurrects cleared draft");
});

/* ── 4. Streaming Markdown block splitting + structural parity + DOM stability ─ */

test("splitMarkdownBlocks preserves code fences, tables, loose lists, blockquotes, math, and reference links", async (t) => {
  const doc = [
    "# Release Summary",
    "",
    "Here is a paragraph with inline math $E = mc^2$ and `echo $PATH`.",
    "",
    "```ts",
    "export function sum(xs: number[]) {",
    "",
    "  return xs.reduce((a, b) => a + b, 0);",
    "}",
    "```",
    "",
    "| Metric | Before | After |",
    "| --- | ---: | ---: |",
    "| INP | 48 ms | 8 ms |",
    "| TBT | 310 ms | 12 ms |",
    "",
    "1. First item",
    "",
    "   Continuation paragraph inside first item.",
    "",
    "2. Second item",
    "",
    "> Quote line one",
    ">",
    "> Quote line two",
    "",
    "$$",
    "\\sum_{i=1}^{n} i = \\frac{n(n+1)}{2}",
    "$$",
    "",
    "Final conclusion paragraph.",
  ].join("\n");

  const blocks = splitMarkdownBlocks(doc);
  assert.ok(blocks.length >= 7, `expected >=7 top-level blocks, got ${blocks.length}`);
  assert.ok(blocks.some((b) => b.includes("```ts") && b.includes("return xs.reduce")), "fenced code block with blank line stays intact");
  assert.ok(blocks.some((b) => b.includes("1. First item") && b.includes("2. Second item")), "loose list stays in one block");
  assert.ok(blocks.some((b) => b.includes("> Quote line one") && b.includes("> Quote line two")), "multi-paragraph quote stays intact");
  assert.ok(blocks.some((b) => b.includes("$$") && b.includes("\\frac{n(n+1)}{2}")), "display math stays intact");

  // Reference link document falls back to single block so cross-block links resolve.
  const refDoc = "See [the guide][g] below.\n\n[g]: https://example.com/guide";
  assert.deepEqual(splitMarkdownBlocks(refDoc), [refDoc], "reference-style links stay in a single block");

  // Streaming Markdown produces identical DOM structure (no wrapper divs) to single-pass Markdown,
  // and keeps earlier completed DOM nodes stable as new chunks stream in.
  const hostA = container.appendChild(document.createElement("div"));
  const hostB = container.appendChild(document.createElement("div"));
  const rootA = createRoot(hostA);
  const rootB = createRoot(hostB);
  t.after(async () => {
    await act(async () => {
      rootA.unmount();
      rootB.unmount();
    });
    hostA.remove();
    hostB.remove();
  });

  // Render first prefix while streaming, capture DOM node references for heading & code block.
  const prefix = blocks.slice(0, 4).join("\n\n") + "\n\nStreaming tail start";
  await act(async () => {
    rootA.render(
      <MathRendering.Provider value>
        <Markdown text={prefix} streaming />
      </MathRendering.Provider>,
    );
  });
  const firstHeading = hostA.querySelector("h1");
  const firstCodePre = hostA.querySelector("pre");
  const firstTable = hostA.querySelector("table");
  assert.ok(firstHeading && firstCodePre && firstTable, "heading, code block, and table mounted");

  // Advance streaming text all the way to full document: earlier blocks keep exact DOM identity.
  await act(async () => {
    rootA.render(
      <MathRendering.Provider value>
        <Markdown text={doc} streaming />
      </MathRendering.Provider>,
    );
    rootB.render(
      <MathRendering.Provider value>
        <Markdown text={doc} />
      </MathRendering.Provider>,
    );
  });
  assert.equal(hostA.querySelector("h1"), firstHeading, "completed heading block DOM node is preserved across streaming chunks");
  assert.equal(hostA.querySelector("pre"), firstCodePre, "completed code block DOM node is preserved across streaming chunks");
  assert.equal(hostA.querySelector("table"), firstTable, "completed table block DOM node is preserved across streaming chunks");
  const normalizeInterTag = (html: string) => html.replace(/>\s+</g, "><");
  assert.equal(
    normalizeInterTag(hostA.innerHTML),
    normalizeInterTag(hostB.innerHTML),
    "streaming Markdown produces identical DOM structure and content to single-pass Markdown",
  );
});

/* ── 5. ApiChatViewInner SSE throttling, final frame, and input isolation ── */

test("ApiChatViewInner throttles rapid SSE deltas, renders complete final content, and isolates typing", async (t) => {
  const fullReply = [
    "## Benchmark Report",
    "",
    "```ts",
    "const speed = 10;",
    "```",
    "",
    "| Item | Status |",
    "| --- | --- |",
    "| Code | ok |",
    "| Table | ok |",
    "",
    "- First point",
    "- Second point",
    "",
    "FINAL_STREAM_TAIL_MARKER",
  ].join("\n");

  const storedMessages: Array<{ role: "user" | "assistant"; content: string; at: string }> = [
    { role: "user", content: "Existing question", at: "2026-12-01T09:00:00Z" },
    { role: "assistant", content: "Existing answer", at: "2026-12-01T09:00:05Z" },
  ];

  // Split fullReply into 40 rapid SSE chunks.
  const chunks: string[] = [];
  const step = Math.max(1, Math.ceil(fullReply.length / 40));
  for (let i = 0; i < fullReply.length; i += step) {
    chunks.push(fullReply.slice(i, i + step));
  }

  let releaseFinalFetch: (() => void) | null = null;
  const transport: Transport = {
    fetch: async (req: Request) => {
      const url = new URL(req.url, "http://device.test");
      if (url.pathname === "/api/prefs") {
        return Response.json({ composerSend: "enter", transcriptStyle: "flat", math: "rendered", diagrams: "rendered" });
      }
      if (url.pathname === "/api/api-chats/chat-1" && req.method === "GET") {
        if (releaseFinalFetch) {
          await new Promise<void>((resolve) => {
            const done = releaseFinalFetch!;
            releaseFinalFetch = () => {
              done();
              resolve();
            };
          });
        }
        return Response.json({ id: "chat-1", title: "Perf Chat", model: "claude-sonnet", messages: [...storedMessages] });
      }
      if (url.pathname === "/api/api-chats/chat-1/message" && req.method === "POST") {
        const body = (await req.json()) as { text: string };
        storedMessages.push({ role: "user", content: body.text, at: "2026-12-01T10:00:00Z" });
        const encoder = new TextEncoder();
        const stream = new ReadableStream<Uint8Array>({
          async start(controller) {
            for (const c of chunks) {
              controller.enqueue(encoder.encode(`data: ${JSON.stringify({ type: "delta", text: c })}\n\n`));
              await new Promise((r) => setTimeout(r, 2));
            }
            storedMessages.push({ role: "assistant", content: fullReply, at: "2026-12-01T10:00:02Z" });
            releaseFinalFetch = () => undefined;
            controller.enqueue(encoder.encode(`data: ${JSON.stringify({ type: "done" })}\n\n`));
            controller.close();
          },
        });
        return new Response(stream, { status: 200, headers: { "content-type": "text/event-stream" } });
      }
      return Response.json({});
    },
    socketUrl: async (p: string) => p,
    openSocket: () => ({ readyState: 0, binaryType: "blob", send() {}, close() {}, onopen: null, onmessage: null, onclose: null }) as unknown as WebSocket,
  };

  registry.setShell("local", LOCAL);
  registry.openMachine(LOCAL, transport, {
    info: constantStore({ key: LOCAL, name: "local", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const host = container.appendChild(document.createElement("div"));
  const root = createRoot(host);
  let viewCommits = 0;

  t.after(async () => {
    releaseFinalFetch?.();
    await act(async () => root.unmount());
    qc.clear();
    host.remove();
  });

  const chatApp = await createMemoryRouterApp(
    <Profiler id="api-chat" onRender={() => { viewCommits++; }}>
      <ApiChatViewInner id="chat-1" />
    </Profiler>,
    qc,
  );
  await act(async () => {
    root.render(chatApp);
  });
  await act(async () => {
    await new Promise((r) => setTimeout(r, 80));
  });

  const textarea = host.querySelector<HTMLTextAreaElement>("textarea");
  assert.ok(textarea, `ApiChatView textarea mounted (got: ${host.innerHTML.slice(0, 300)})`);
  assert.equal(textarea.dataset.fieldSizing, "content", "ApiChatView textarea opts into CSS field-sizing");

  // Typing into ApiChatInput preserves historical message DOM and stays isolated.
  const existingAssistantP = [...host.querySelectorAll("p")].find((p) => p.textContent === "Existing answer");
  assert.ok(existingAssistantP);
  await act(async () => {
    setTextareaValue(textarea, "Run benchmark");
  });
  assert.equal(
    [...host.querySelectorAll("p")].find((p) => p.textContent === "Existing answer"),
    existingAssistantP,
    "typing does not remount historical chat messages",
  );

  // Send message and stream 40 rapid SSE chunks.
  const commitsBeforeStream = viewCommits;
  await act(async () => {
    textarea.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    await new Promise((r) => setTimeout(r, 260));
  });
  assert.equal(textarea.value, "", "ApiChatView clears textarea on submit");

  // Even BEFORE query invalidation completes, the final flushed streaming frame must show 100% of the content.
  assert.match(host.textContent ?? "", /FINAL_STREAM_TAIL_MARKER/, "final streaming chunk is flushed immediately on stream end");
  assert.ok(host.querySelector("pre code"), "code block rendered");
  assert.ok(host.querySelector("table"), "GFM table rendered");
  assert.equal(host.querySelectorAll("ul li").length, 2, "bullet list rendered");

  const streamCommits = viewCommits - commitsBeforeStream;
  assert.ok(streamCommits < chunks.length / 2, `40 SSE chunks should coalesce via 50ms throttle (got ${streamCommits} commits)`);

  // Release the post-stream query invalidation fetch and confirm final persisted message is intact.
  await act(async () => {
    releaseFinalFetch?.();
    await new Promise((r) => setTimeout(r, 60));
  });
  assert.match(host.textContent ?? "", /FINAL_STREAM_TAIL_MARKER/, "persisted final reply stays complete");
});

/* ── 6. Streaming vs single-pass Markdown parity corpus (HIGH-1 + LOW-1) ─── */

test("streaming Markdown matches single-pass Markdown innerHTML across tricky CommonMark/GFM/math corpus", async (t) => {
  const corpus: Array<{ name: string; md: string }> = [
    {
      name: "heading immediately followed by loose ordered list",
      md: "## Steps\n1. Do X\n\n2. Do Y\n\n3. Do Z",
    },
    {
      name: "paragraph immediately followed by loose unordered list",
      md: "Changes:\n- first item\n\n- second item\n\n- third item",
    },
    {
      name: "nested list with blank lines after heading",
      md: "### Plan\n1. Outer one\n   - Sub A\n\n   - Sub B\n\n2. Outer two\n   1. Deep one\n\n   2. Deep two",
    },
    {
      name: "paragraph immediately followed by blockquotes",
      md: "Intro:\n> Quote line 1\n>\n> Quote line 2\n\n> Separate quote",
    },
    {
      name: "deeply indented backticks inside fenced code block do not close fence",
      md: "```text\nline\n        ```\n\nstill code\n```",
    },
    {
      name: "tilde fence containing backtick fence and blank lines",
      md: "~~~md\n```ts\nconst a = 1;\n\nconst b = 2;\n```\n~~~",
    },
    {
      name: "table, display math ($$ and \\[\\]), inline math, and loose list combined",
      md: [
        "Summary:",
        "1. First formula $a^2 + b^2 = c^2$",
        "",
        "2. Second step",
        "",
        "| Col A | Col B |",
        "| --- | ---: |",
        "| 1 | 2 |",
        "",
        "$$",
        "\\int_0^1 x^2\\,dx = \\frac{1}{3}",
        "$$",
        "",
        "\\[",
        "\\sum_{k=1}^n k = \\frac{n(n+1)}{2}",
        "\\]",
      ].join("\n"),
    },
    {
      name: "type-1 HTML block (<pre>) containing blank lines",
      md: "<pre>\nline 1\n\nline 2\n</pre>\n\nParagraph after pre.",
    },
    {
      name: "type-1 HTML block (<script>/<style>) containing blank lines",
      md: "<style>\n.a { color: red; }\n\n.b { color: blue; }\n</style>\n\nParagraph after style.",
    },
    {
      name: "type-3 HTML block (processing instruction <?...?>) containing blank lines",
      md: "<?php\n$a = 1;\n\n$b = 2;\n?>\n\nParagraph after PI.",
    },
    {
      name: "type-4 HTML block (declaration <!X...>) containing blank lines",
      md: "<!DOCTYPE html\n\nPUBLIC \"-//W3C//DTD HTML 4.01//EN\">\n\nParagraph after declaration.",
    },
    {
      name: "type-5 HTML block (CDATA <![CDATA[...]]>) containing blank lines",
      md: "<![CDATA[\nfirst\n\nsecond\n]]>\n\nParagraph after CDATA.",
    },
    {
      name: "same-line $$ display math spanning a blank line (unclosed flow math)",
      md: "$$x = 1\n\n+ 2$$\n\nAfter display math.",
    },
    {
      name: "same-line $$ display math spanning a blank line with standalone closing $$",
      md: "$$x = 1\n\n+ 2\n$$\n\nAfter display math.",
    },
    {
      name: "3-space indented fence with 4-to-6-space indented closing-looking lines inside",
      md: "   ```text\nline\n    ```\n\n      ```\n\nstill inside fence\n   ```",
    },
    {
      name: "reference link definition inside blockquote referenced from another block",
      md: "> [g]: https://example.com\n\nVisit [Guide][g] now.",
    },
    {
      name: "reference link definition with escaped closing bracket in label",
      md: "[x\\]y]: https://example.com\n\nVisit [Escaped][x\\]y] now.",
    },
  ];

  const hostStream = container.appendChild(document.createElement("div"));
  const hostSingle = container.appendChild(document.createElement("div"));
  const rootStream = createRoot(hostStream);
  const rootSingle = createRoot(hostSingle);
  t.after(async () => {
    await act(async () => {
      rootStream.unmount();
      rootSingle.unmount();
    });
    hostStream.remove();
    hostSingle.remove();
  });

  const normalize = (html: string) => html.replace(/>\s+</g, "><");
  for (const sample of corpus) {
    await act(async () => {
      rootStream.render(
        <MathRendering.Provider value>
          <Markdown text={sample.md} streaming />
        </MathRendering.Provider>,
      );
      rootSingle.render(
        <MathRendering.Provider value>
          <Markdown text={sample.md} />
        </MathRendering.Provider>,
      );
    });
    assert.equal(
      normalize(hostStream.innerHTML),
      normalize(hostSingle.innerHTML),
      `streaming vs single-pass mismatch for: ${sample.name}`,
    );
  }
});

/* ── 7. KaTeX cache returns isolated HAST clones & CRLF math parity ──────── */

test("KaTeX cache deep-clones HAST nodes so mutating one render never pollutes cached renders", () => {
  const transform = mathKit.rehypeTypeset({ copyTitle: "Copy TeX" });
  const makeTree = () => ({
    type: "root" as const,
    children: [
      {
        type: "element" as const,
        tagName: "span",
        properties: { className: ["math", "math-inline"] },
        children: [{ type: "text" as const, value: "x^2 + 1" }],
      },
    ],
  });
  const first = makeTree();
  transform(first as never);
  const firstChild = first.children[0]!.children[0] as { properties?: Record<string, unknown> };
  assert.ok(firstChild && typeof firstChild === "object");
  // Simulate a downstream rehype plugin mutating a returned child node in place.
  firstChild.properties = { ...(firstChild.properties ?? {}), dataMutated: "corrupted" };

  const second = makeTree();
  transform(second as never);
  const secondChild = second.children[0]!.children[0] as { properties?: Record<string, unknown> };
  assert.notEqual(secondChild, firstChild, "cached HAST nodes must be distinct cloned objects");
  assert.equal(secondChild.properties?.dataMutated, undefined, "in-place mutation must not leak into cached renders");

  // CRLF paragraph boundary parity with `/\n[ \t>]*\n/` (LOW-4): `\\r` is not treated as blank-line whitespace.
  assert.equal(mathKit.prepareMath("Price $5\r\n\r\nand $10"), "Price \\$5\r\n\r\nand $10");
});

/* ── 8. Composer retries queued upload auto-send once send.isPending clears ─ */

test("Composer retries sendQueued after upload finishes while a previous message send is still pending (MEDIUM-1)", async (t) => {
  localStorage.clear();
  const posted: Array<{ text: string; files?: string[] }> = [];
  let releaseFirstSend: (() => void) | null = null;
  let releaseUpload: (() => void) | null = null;

  const transport: Transport = {
    fetch: async (req: Request) => {
      const url = new URL(req.url, "http://device.test");
      if (url.pathname === "/api/prefs") {
        return Response.json({ composerSend: "enter", transcriptStyle: "flat", math: "rendered", diagrams: "rendered" });
      }
      if (url.pathname === "/api/composer-prefs" || url.pathname.startsWith("/api/composer-prefs/")) {
        return Response.json({ defaults: {}, sessions: {} });
      }
      if (url.pathname === "/api/models") {
        return Response.json({ source: "cache", models: [{ id: "sonnet", label: "Claude Sonnet", efforts: ["high"], defaultEffort: "high" }] });
      }
      if (url.pathname === "/api/accounts" || url.pathname === "/api/quota") {
        return Response.json({ accounts: [], claude: null, codex: null, local: null });
      }
      if (url.pathname.endsWith("/checklist")) return Response.json({ done: 0, total: 0, items: [] });
      if (url.pathname.endsWith("/tasks")) return Response.json({ tasks: [] });
      if (url.pathname === "/api/uploads") {
        await new Promise<void>((resolve) => {
          releaseUpload = resolve;
        });
        return Response.json({ path: "/uploads/retry-1/spec.txt", name: "spec.txt", isImage: false });
      }
      if (url.pathname.endsWith("/message")) {
        const body = (await req.json()) as { text: string; files?: string[] };
        posted.push(body);
        if (posted.length === 1) {
          await new Promise<void>((resolve) => {
            releaseFirstSend = resolve;
          });
        }
        return Response.json({ ok: true, qid: `q-${posted.length}` });
      }
      return Response.json({});
    },
    socketUrl: async (p: string) => p,
    openSocket: () => ({ readyState: 0, binaryType: "blob", send() {}, close() {}, onopen: null, onmessage: null, onclose: null }) as unknown as WebSocket,
  };

  registry.setShell("local", LOCAL);
  registry.openMachine(LOCAL, transport, {
    info: constantStore({ key: LOCAL, name: "local", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const drafts = createDraftStore();
  const host = container.appendChild(document.createElement("div"));
  const root = createRoot(host);

  t.after(async () => {
    releaseUpload?.();
    releaseFirstSend?.();
    flushSessionDraft();
    await act(async () => root.unmount());
    qc.clear();
    host.remove();
    localStorage.clear();
  });

  let setCanSendOuter!: (next: boolean) => void;
  function Harness() {
    const [canSend, setCanSend] = React.useState(false);
    setCanSendOuter = setCanSend;
    const detail = React.useMemo(() => ({ ...makeFeedState("upload-retry-1"), canSend }) as FeedState, [canSend]);
    return (
      <Composer
        source="claude"
        id="upload-retry-1"
        detail={detail}
        drafts={drafts}
        subtasks={[]}
        onQueueChanged={() => undefined}
      />
    );
  }

  const app = await createMemoryRouterApp(<Harness />, qc);
  await act(async () => {
    root.render(app);
    await new Promise((r) => setTimeout(r, 40));
  });

  // 1. Session busy (canSend=false): submit Message A so it queues locally.
  const textarea = host.querySelector<HTMLTextAreaElement>("textarea")!;
  await act(async () => {
    setTextareaValue(textarea, "Message A");
    textarea.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  });
  assert.equal(posted.length, 0, "Message A is queued while session is busy");

  // 2. Attach file + type Message B + press Enter while upload is still in flight -> sendQueued=true.
  const pasteFile = new window.File(["spec"], "spec.txt", { type: "text/plain" });
  const pasteEv = new window.Event("paste", { bubbles: true, cancelable: true });
  Object.defineProperty(pasteEv, "clipboardData", { value: { files: [pasteFile] } });
  await act(async () => {
    textarea.dispatchEvent(pasteEv);
    setTextareaValue(textarea, "Message B with file");
    textarea.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    await new Promise((r) => setTimeout(r, 20));
  });
  assert.ok(releaseUpload, "upload is in flight");
  assert.equal(textarea.value, "Message B with file", "Message B waits for upload");

  // 3. Session becomes idle -> queue starts sending Message A (send.isPending=true).
  await act(async () => {
    setCanSendOuter(true);
    await new Promise((r) => setTimeout(r, 30));
  });
  assert.equal(posted.length, 1, "Message A started sending");
  assert.equal(posted[0]!.text, "Message A");
  assert.ok(releaseFirstSend, "Message A send is still pending");

  // 4. Upload finishes while Message A is STILL sending (send.isPending === true).
  await act(async () => {
    releaseUpload!();
    await new Promise((r) => setTimeout(r, 30));
  });
  assert.equal(posted.length, 1, "Message B waits while Message A is pending");

  // 5. Message A finishes -> send.isPending becomes false -> Composer MUST automatically retry and send Message B!
  await act(async () => {
    releaseFirstSend!();
    await new Promise((r) => setTimeout(r, 60));
  });
  assert.equal(posted.length, 2, "Message B is automatically sent once send.isPending clears");
  assert.equal(posted[1]!.text, "Message B with file");
  assert.deepEqual(posted[1]!.files, ["/uploads/retry-1/spec.txt"]);
  assert.equal(textarea.value, "", "textarea clears after Message B sends");
});

/* ── 9. Split-pane dual-Composer in-memory draft sync (LOW-6) ────────────── */

test("two mounted Composers for the same session stay in sync immediately during debounced typing", async (t) => {
  localStorage.clear();
  const transport: Transport = {
    fetch: async (req: Request) => {
      const url = new URL(req.url, "http://device.test");
      if (url.pathname === "/api/prefs") {
        return Response.json({ composerSend: "enter", transcriptStyle: "flat", math: "rendered", diagrams: "rendered" });
      }
      if (url.pathname === "/api/composer-prefs" || url.pathname.startsWith("/api/composer-prefs/")) {
        return Response.json({ defaults: {}, sessions: {} });
      }
      if (url.pathname === "/api/models") {
        return Response.json({ source: "cache", models: [{ id: "sonnet", label: "Claude Sonnet", efforts: ["high"], defaultEffort: "high" }] });
      }
      if (url.pathname === "/api/accounts" || url.pathname === "/api/quota") {
        return Response.json({ accounts: [], claude: null, codex: null, local: null });
      }
      if (url.pathname.endsWith("/checklist")) return Response.json({ done: 0, total: 0, items: [] });
      if (url.pathname.endsWith("/tasks")) return Response.json({ tasks: [] });
      return Response.json({});
    },
    socketUrl: async (p: string) => p,
    openSocket: () => ({ readyState: 0, binaryType: "blob", send() {}, close() {}, onopen: null, onmessage: null, onclose: null }) as unknown as WebSocket,
  };

  registry.setShell("local", LOCAL);
  registry.openMachine(LOCAL, transport, {
    info: constantStore({ key: LOCAL, name: "local", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const drafts = createDraftStore();
  const detail = makeFeedState("split-sync-1");
  const host = container.appendChild(document.createElement("div"));
  const root = createRoot(host);

  t.after(async () => {
    flushSessionDraft();
    await act(async () => root.unmount());
    qc.clear();
    host.remove();
    localStorage.clear();
  });

  const app = await createMemoryRouterApp(
    <>
      <div data-pane="left">
        <Composer source="claude" id="split-sync-1" detail={detail} drafts={drafts} subtasks={[]} onQueueChanged={() => undefined} />
      </div>
      <div data-pane="right">
        <Composer source="claude" id="split-sync-1" detail={detail} drafts={drafts} subtasks={[]} onQueueChanged={() => undefined} />
      </div>
    </>,
    qc,
  );
  await act(async () => {
    root.render(app);
    await new Promise((r) => setTimeout(r, 60));
  });

  const leftTa = host.querySelector<HTMLTextAreaElement>('[data-pane="left"] textarea')!;
  const rightTa = host.querySelector<HTMLTextAreaElement>('[data-pane="right"] textarea')!;
  assert.ok(leftTa && rightTa, "both split-pane Composers mounted");

  await act(async () => {
    setTextareaValue(leftTa, "typed in left pane");
  });
  assert.equal(rightTa.value, "typed in left pane", "right pane mirrors left pane immediately before debounce flush");

  await act(async () => {
    setTextareaValue(rightTa, "edited in right pane");
  });
  assert.equal(leftTa.value, "edited in right pane", "left pane mirrors right pane immediately without echo loop");
});
