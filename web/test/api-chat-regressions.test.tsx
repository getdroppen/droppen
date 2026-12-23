// Targeted regressions for API chat remount survival, hidden-pane SSE idling,
// in-flight N+1 refetch deduplication, bottom safe-area clearance, and
// touch/keyboard access to sidebar chat delete/archive actions.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { bootLiveTest, noopSocket } from "./live-harness.js";
import { until } from "./live-dom.js";

const { container, createRoot, QueryClient, QueryClientProvider, router, MachineProvider, LOCAL, openLocalMachine } =
  await bootLiveTest({ act: true });
const { act, Profiler } = await import("react");
const { ApiChatViewInner } = await import("../src/features/chat/api-chat-view.js");
const { getApiChatDraft, resetApiChatStoreForTests, setApiChatDraft } = await import("../src/features/chat/api-chat-store.js");
const { ChatLayout } = await import("../src/features/chat/chat-layout.js");
const { ConfirmHost } = await import("../src/components/confirm-dialog.js");
const { GlobalFeedProvider } = await import("../src/app/global-feed.js");
const { PaneVisibilityProvider } = await import("../src/lib/pane-visibility.js");
const { PaneTreeView } = await import("../src/app/pane-tree-view.js");
const { paneTreeApi, reducePaneTree } = await import("../src/app/pane-tree.js");
type Transport = import("../src/lib/transport/index.js").Transport;
type PaneTreeState = import("../src/app/pane-tree.js").PaneTreeState;

const nativeTextareaValueSetter = Object.getOwnPropertyDescriptor(
  window.HTMLTextAreaElement.prototype,
  "value",
)!.set!;

function setTextareaValue(textarea: HTMLTextAreaElement, value: string): void {
  nativeTextareaValueSetter.call(textarea, value);
  textarea.dispatchEvent(new window.Event("input", { bubbles: true }));
}

async function createRouterShell(node: React.ReactNode, queryClient: InstanceType<typeof QueryClient>) {
  const rootRoute = router.createRootRoute({
    component: () => (
      <QueryClientProvider client={queryClient}>
        <MachineProvider machine={LOCAL}>{node}</MachineProvider>
      </QueryClientProvider>
    ),
  });
  const indexRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "/", component: () => null });
  const chatRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "/chat", component: () => null });
  const r = router.createRouter({
    routeTree: rootRoute.addChildren([indexRoute, chatRoute]),
    history: router.createMemoryHistory({ initialEntries: ["/"] }),
  });
  await r.load();
  return <router.RouterProvider router={r} />;
}

test("splitting and closing a pane remounts the main leaf view", async (t) => {
  let mounts = 0;
  let unmounts = 0;

  function MainProbe() {
    React.useEffect(() => {
      mounts++;
      return () => {
        unmounts++;
      };
    }, []);
    return <div data-testid="main-probe">main</div>;
  }

  function Harness({ stateRef }: { stateRef: { current: ReturnType<typeof paneTreeApi> | null } }) {
    const [state, dispatch] = React.useReducer(
      (s: PaneTreeState, a: Parameters<typeof reducePaneTree>[1]) => reducePaneTree(s, a, "main"),
      { root: { type: "leaf", id: "main", content: { kind: "main" } }, focusedId: "main" },
    );
    const api = paneTreeApi(state, dispatch);
    stateRef.current = api;
    return (
      <PaneTreeView
        api={api}
        renderLeaf={(leaf) => (leaf.content.kind === "main" ? <MainProbe /> : <div data-testid="side-leaf" />)}
      />
    );
  }

  const stateRef: { current: ReturnType<typeof paneTreeApi> | null } = { current: null };
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const host = container.appendChild(document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    resetApiChatStoreForTests();
    await act(async () => root.unmount());
    qc.clear();
    host.remove();
  });

  const app = await createRouterShell(<Harness stateRef={stateRef} />, qc);
  await act(async () => {
    root.render(app);
  });
  assert.equal(mounts, 1);
  assert.equal(unmounts, 0);

  await act(async () => {
    stateRef.current!.splitFocused("row");
  });
  assert.equal(mounts, 2, "splitting the main leaf remounts the main view");
  assert.equal(unmounts, 1);

  const sideId = stateRef.current!.focusedId;
  assert.notEqual(sideId, "main");
  await act(async () => {
    stateRef.current!.closePane(sideId);
  });
  assert.equal(mounts, 3, "closing the split remounts the main view again");
  assert.equal(unmounts, 2);
});

test("API chat draft survives unmount and remount per machine and chat id", async (t) => {
  const transport: Transport = {
    fetch: async (req: Request) => {
      const url = new URL(req.url, "http://device.test");
      if (url.pathname === "/api/prefs") return Response.json({ composerSend: "enter", transcriptStyle: "flat" });
      if (url.pathname === "/api/api-chats/chat-draft") {
        return Response.json({ id: "chat-draft", title: "Draft Chat", model: "Model A", messages: [] });
      }
      if (url.pathname === "/api/api-chats/chat-other") {
        return Response.json({ id: "chat-other", title: "Other Chat", model: "Model A", messages: [] });
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: noopSocket,
  };
  openLocalMachine(transport);

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const host = container.appendChild(document.createElement("div"));
  let root = createRoot(host);
  t.after(async () => {
    resetApiChatStoreForTests();
    await act(async () => root.unmount());
    qc.clear();
    host.remove();
  });

  const mountChat = async (id: string) => {
    const app = await createRouterShell(<ApiChatViewInner key={id} id={id} />, qc);
    await act(async () => {
      root.render(app);
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 80));
    });
  };

  await mountChat("chat-draft");
  const ta1 = host.querySelector<HTMLTextAreaElement>("textarea");
  assert.ok(ta1, "textarea rendered");
  await act(async () => {
    setTextareaValue(ta1, "Keep this draft across resize");
  });
  assert.equal(ta1.value, "Keep this draft across resize");

  // Unmount and remount the same chat.
  await act(async () => {
    root.unmount();
  });
  root = createRoot(host);
  await mountChat("chat-draft");

  const ta2 = host.querySelector<HTMLTextAreaElement>("textarea");
  assert.ok(ta2, "textarea rendered after remount");
  assert.equal(ta2.value, "Keep this draft across resize", "draft survives unmount and remount");

  // Another chat id must not inherit the draft.
  await mountChat("chat-other");
  const taOther = host.querySelector<HTMLTextAreaElement>("textarea");
  assert.ok(taOther, "other chat textarea rendered");
  assert.equal(taOther.value, "", "draft is isolated per chat id");

  // Another machine with the same chat id must not share the draft.
  assert.equal(getApiChatDraft(LOCAL, "chat-draft"), "Keep this draft across resize");
  assert.equal(getApiChatDraft("remote-machine" as typeof LOCAL, "chat-draft"), "", "draft is isolated per machine");
});

test("in-flight API chat stream is not aborted on unmount and reattaches on remount", async (t) => {
  const storedMessages: Array<{ role: "user" | "assistant"; content: string; at: string }> = [
    { role: "user", content: "Old question", at: "2026-12-01T09:00:00Z" },
    { role: "assistant", content: "Old answer", at: "2026-12-01T09:00:05Z" },
  ];
  let streamAborted = false;
  let postCalls = 0;
  let pushChunk: ((chunk: string) => void) | null = null;
  let finishStream: (() => void) | null = null;

  const transport: Transport = {
    fetch: async (req: Request) => {
      const url = new URL(req.url, "http://device.test");
      if (url.pathname === "/api/prefs") return Response.json({ composerSend: "enter", transcriptStyle: "flat" });
      if (url.pathname === "/api/api-chats/chat-stream" && req.method === "GET") {
        return Response.json({ id: "chat-stream", title: "Stream Chat", model: "Model A", messages: [...storedMessages] });
      }
      if (url.pathname === "/api/api-chats/chat-stream/message" && req.method === "POST") {
        postCalls++;
        const body = (await req.json()) as { text: string };
        storedMessages.push({ role: "user", content: body.text, at: "2026-12-01T10:00:00Z" });
        req.signal?.addEventListener("abort", () => {
          streamAborted = true;
        });
        const encoder = new TextEncoder();
        let full = "";
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            pushChunk = (text: string) => {
              full += text;
              controller.enqueue(encoder.encode(`data: ${JSON.stringify({ type: "delta", text })}\n\n`));
            };
            let closed = false;
            finishStream = () => {
              if (closed) return;
              closed = true;
              storedMessages.push({ role: "assistant", content: full, at: "2026-12-01T10:00:05Z" });
              controller.enqueue(encoder.encode(`data: ${JSON.stringify({ type: "done", content: full })}\n\n`));
              controller.close();
            };
            pushChunk("Part one ");
          },
        });
        return new Response(stream, { status: 200, headers: { "content-type": "text/event-stream" } });
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: noopSocket,
  };
  openLocalMachine(transport);

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const host = container.appendChild(document.createElement("div"));
  let root = createRoot(host);
  t.after(async () => {
    finishStream?.();
    resetApiChatStoreForTests();
    await act(async () => root.unmount());
    qc.clear();
    host.remove();
  });

  const mountView = async () => {
    const app = await createRouterShell(<ApiChatViewInner id="chat-stream" />, qc);
    await act(async () => {
      root.render(app);
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 80));
    });
  };

  await mountView();
  const ta = host.querySelector<HTMLTextAreaElement>("textarea")!;
  await act(async () => {
    setTextareaValue(ta, "Continue across remount");
  });
  await act(async () => {
    ta.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    await new Promise((r) => setTimeout(r, 40));
  });
  assert.match(host.textContent ?? "", /Part one/);

  // Unmount mid-stream (a pane split, or gone on a phone's width).
  await act(async () => {
    root.unmount();
  });
  assert.equal(streamAborted, false, "unmounting the view must not abort an active stream");

  // Deltas arriving while unmounted keep accumulating.
  pushChunk!("part two ");
  await new Promise((r) => setTimeout(r, 30));

  // Remount and verify the stream reattaches with accumulated text and receives subsequent chunks.
  root = createRoot(host);
  await mountView();
  assert.match(host.textContent ?? "", /Part one part two/, "remounted view shows accumulated stream text");
  assert.equal(postCalls, 1, "remounting during an active stream must not fire a second POST");

  await act(async () => {
    pushChunk!("part three.");
    finishStream!();
    await new Promise((r) => setTimeout(r, 80));
  });
  assert.match(host.textContent ?? "", /Part one part two part three\./, "remounted view receives final stream output");
  assert.equal(postCalls, 1, "completing the reattached stream keeps total POST count at 1");
});

test("completed streaming reply keeps the same DOM node after persisted N+2 refetch", async (t) => {
  const storedMessages: Array<{ role: "user" | "assistant"; content: string; at: string }> = [
    { role: "user", content: "History Q", at: "2026-12-01T09:00:00Z" },
    { role: "assistant", content: "History A", at: "2026-12-01T09:00:05Z" },
  ];
  let finishStream: (() => void) | null = null;

  const transport: Transport = {
    fetch: async (req: Request) => {
      const url = new URL(req.url, "http://device.test");
      if (url.pathname === "/api/prefs") return Response.json({ composerSend: "enter", transcriptStyle: "flat" });
      if (url.pathname === "/api/api-chats/chat-dom" && req.method === "GET") {
        return Response.json({ id: "chat-dom", title: "DOM Stability Chat", model: "Model A", messages: [...storedMessages] });
      }
      if (url.pathname === "/api/api-chats/chat-dom/message" && req.method === "POST") {
        const body = (await req.json()) as { text: string };
        storedMessages.push({ role: "user", content: body.text, at: "2026-12-01T10:00:00Z" });
        const encoder = new TextEncoder();
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            controller.enqueue(encoder.encode(`data: ${JSON.stringify({ type: "delta", text: "Streaming reply body" })}\n\n`));
            let closed = false;
            finishStream = () => {
              if (closed) return;
              closed = true;
              storedMessages.push({ role: "assistant", content: "Streaming reply body — done.", at: "2026-12-01T10:00:05Z" });
              controller.enqueue(encoder.encode(`data: ${JSON.stringify({ type: "delta", text: " — done." })}\n\n`));
              controller.enqueue(encoder.encode(`data: ${JSON.stringify({ type: "done" })}\n\n`));
              controller.close();
            };
          },
        });
        return new Response(stream, { status: 200, headers: { "content-type": "text/event-stream" } });
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: noopSocket,
  };
  openLocalMachine(transport);

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const host = container.appendChild(document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    finishStream?.();
    resetApiChatStoreForTests();
    await act(async () => root.unmount());
    qc.clear();
    host.remove();
  });

  const app = await createRouterShell(<ApiChatViewInner id="chat-dom" />, qc);
  await act(async () => {
    root.render(app);
  });
  await act(async () => {
    await new Promise((r) => setTimeout(r, 80));
  });

  const historyEl = [...host.querySelectorAll("div.mb-3")].find((el) => (el.textContent ?? "").includes("History A"));
  assert.ok(historyEl, "historical message node mounted");

  const ta = host.querySelector<HTMLTextAreaElement>("textarea")!;
  await act(async () => {
    setTextareaValue(ta, "Check DOM stability");
  });
  await act(async () => {
    ta.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    await new Promise((r) => setTimeout(r, 40));
  });

  const streamingReplyEl = [...host.querySelectorAll("div.mb-3")].find((el) =>
    (el.textContent ?? "").includes("Streaming reply body"),
  );
  assert.ok(streamingReplyEl, "streaming reply wrapper mounted");

  await act(async () => {
    finishStream!();
    await new Promise((r) => setTimeout(r, 80));
  });

  const persistedReplyEl = [...host.querySelectorAll("div.mb-3")].find((el) =>
    (el.textContent ?? "").includes("Streaming reply body — done."),
  );
  assert.ok(persistedReplyEl, "persisted reply wrapper present");
  assert.equal(streamingReplyEl.isConnected, true, "streaming reply DOM node must stay connected after persistence");
  assert.equal(persistedReplyEl, streamingReplyEl, "persisted reply must reuse the exact same DOM node without remounting");
  assert.equal(historyEl.isConnected, true, "historical message DOM node stays intact");
});

test("hidden API chat pauses SSE renders and scroll geometry reads until visible again", async (t) => {
  const storedMessages = Array.from({ length: 10 }, (_, i) => ({
    role: (i % 2 === 0 ? "user" : "assistant") as "user" | "assistant",
    content: `History message ${i}`,
    at: "2026-12-01T09:00:00Z",
  }));
  let pushChunk: ((text: string) => void) | null = null;
  let finishStream: (() => void) | null = null;

  const transport: Transport = {
    fetch: async (req: Request) => {
      const url = new URL(req.url, "http://device.test");
      if (url.pathname === "/api/prefs") return Response.json({ composerSend: "enter", transcriptStyle: "flat" });
      if (url.pathname === "/api/api-chats/chat-hidden" && req.method === "GET") {
        return Response.json({ id: "chat-hidden", title: "Hidden Chat", model: "Model A", messages: [...storedMessages] });
      }
      if (url.pathname === "/api/api-chats/chat-hidden/message" && req.method === "POST") {
        const body = (await req.json()) as { text: string };
        storedMessages.push({ role: "user", content: body.text, at: "2026-12-01T10:00:00Z" });
        const encoder = new TextEncoder();
        let full = "";
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            pushChunk = (text: string) => {
              full += text;
              controller.enqueue(encoder.encode(`data: ${JSON.stringify({ type: "delta", text })}\n\n`));
            };
            let closed = false;
            finishStream = () => {
              if (closed) return;
              closed = true;
              storedMessages.push({ role: "assistant", content: full, at: "2026-12-01T10:00:10Z" });
              controller.enqueue(encoder.encode(`data: ${JSON.stringify({ type: "done", content: full })}\n\n`));
              controller.close();
            };
            pushChunk("Initial ");
          },
        });
        return new Response(stream, { status: 200, headers: { "content-type": "text/event-stream" } });
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: noopSocket,
  };
  openLocalMachine(transport);

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const host = container.appendChild(document.createElement("div"));
  const root = createRoot(host);
  let setVisibleFn: ((v: boolean) => void) | null = null;
  let commits = 0;

  function Wrapper() {
    const [visible, setVisible] = React.useState(true);
    setVisibleFn = setVisible;
    return (
      <PaneVisibilityProvider visible={visible}>
        <Profiler id="hidden-chat" onRender={() => { commits++; }}>
          <ApiChatViewInner id="chat-hidden" />
        </Profiler>
      </PaneVisibilityProvider>
    );
  }

  t.after(async () => {
    finishStream?.();
    resetApiChatStoreForTests();
    await act(async () => root.unmount());
    qc.clear();
    host.remove();
  });

  const app = await createRouterShell(<Wrapper />, qc);
  await act(async () => {
    root.render(app);
  });
  await act(async () => {
    await new Promise((r) => setTimeout(r, 80));
  });

  const scroller = host.querySelector<HTMLDivElement>(".overflow-y-auto")!;
  assert.ok(scroller, "scroll container present");
  let scrollHeightReads = 0;
  Object.defineProperty(scroller, "scrollHeight", {
    configurable: true,
    get() {
      scrollHeightReads++;
      return 600;
    },
  });

  const ta = host.querySelector<HTMLTextAreaElement>("textarea")!;
  await act(async () => {
    setTextareaValue(ta, "Stream while hidden");
  });
  await act(async () => {
    ta.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    await new Promise((r) => setTimeout(r, 40));
  });
  assert.match(host.textContent ?? "", /Initial/);

  // Hide the pane.
  await act(async () => {
    setVisibleFn!(false);
  });
  const commitsWhileHiddenStart = commits;
  const scrollReadsWhileHiddenStart = scrollHeightReads;

  // Send many SSE chunks spanning multiple 50ms throttle windows while hidden.
  for (let i = 0; i < 6; i++) {
    pushChunk!(`chunk-${i} `);
    await act(async () => {
      await new Promise((r) => setTimeout(r, 25));
    });
  }

  assert.equal(
    commits - commitsWhileHiddenStart,
    0,
    "hidden pane must perform 0 React commits while SSE chunks arrive",
  );
  assert.equal(
    scrollHeightReads - scrollReadsWhileHiddenStart,
    0,
    "hidden pane must not read scrollHeight while hidden",
  );

  // Reveal the pane: accumulated chunks publish in one catch-up pass and scroll updates.
  const commitsBeforeReveal = commits;
  await act(async () => {
    setVisibleFn!(true);
    await new Promise((r) => setTimeout(r, 20));
  });
  assert.match(host.textContent ?? "", /Initial chunk-0 chunk-1 chunk-2 chunk-3 chunk-4 chunk-5/);
  assert.ok(
    commits - commitsBeforeReveal <= 2,
    `revealing the pane should flush accumulated stream in a single catch-up (got ${commits - commitsBeforeReveal} commits)`,
  );
  assert.equal(scroller.scrollTop, 600, "revealing the pane restores scroll-to-bottom intent");

  // If the user scrolls up before hiding, revealing must preserve their scrolled-up position.
  scroller.scrollTop = 120;
  await act(async () => {
    scroller.dispatchEvent(new window.Event("scroll", { bubbles: true }));
  });
  await act(async () => {
    setVisibleFn!(false);
  });
  pushChunk!("scrolled-up-chunk ");
  await act(async () => {
    await new Promise((r) => setTimeout(r, 70));
  });
  await act(async () => {
    setVisibleFn!(true);
    await new Promise((r) => setTimeout(r, 20));
  });
  assert.match(host.textContent ?? "", /scrolled-up-chunk/);
  assert.equal(scroller.scrollTop, 120, "revealing a scrolled-up pane does not jump to the bottom");

  await act(async () => {
    finishStream!();
    await new Promise((r) => setTimeout(r, 60));
  });
});

test("mid-stream refetch containing the persisted user turn does not duplicate the question", async (t) => {
  const storedMessages: Array<{ role: "user" | "assistant"; content: string; at: string }> = [
    { role: "user", content: "Previous Q", at: "2026-12-01T09:00:00Z" },
    { role: "assistant", content: "Previous A", at: "2026-12-01T09:00:05Z" },
  ];
  let finishStream: (() => void) | null = null;

  const transport: Transport = {
    fetch: async (req: Request) => {
      const url = new URL(req.url, "http://device.test");
      if (url.pathname === "/api/prefs") return Response.json({ composerSend: "enter", transcriptStyle: "flat" });
      if (url.pathname === "/api/api-chats/chat-dedup" && req.method === "GET") {
        return Response.json({ id: "chat-dedup", title: "Dedup Chat", model: "Model A", messages: [...storedMessages] });
      }
      if (url.pathname === "/api/api-chats/chat-dedup/message" && req.method === "POST") {
        const body = (await req.json()) as { text: string };
        // Server writes the user turn immediately before streaming the reply (N -> N+1).
        storedMessages.push({ role: "user", content: body.text, at: "2026-12-01T10:00:00Z" });
        const encoder = new TextEncoder();
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            controller.enqueue(encoder.encode(`data: ${JSON.stringify({ type: "delta", text: "Halfway reply..." })}\n\n`));
            let closed = false;
            finishStream = () => {
              if (closed) return;
              closed = true;
              storedMessages.push({ role: "assistant", content: "Halfway reply... finished.", at: "2026-12-01T10:00:05Z" });
              controller.enqueue(encoder.encode(`data: ${JSON.stringify({ type: "delta", text: " finished." })}\n\n`));
              controller.enqueue(encoder.encode(`data: ${JSON.stringify({ type: "done" })}\n\n`));
              controller.close();
            };
          },
        });
        return new Response(stream, { status: 200, headers: { "content-type": "text/event-stream" } });
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: noopSocket,
  };
  openLocalMachine(transport);

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const host = container.appendChild(document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    finishStream?.();
    resetApiChatStoreForTests();
    await act(async () => root.unmount());
    qc.clear();
    host.remove();
  });

  const app = await createRouterShell(<ApiChatViewInner id="chat-dedup" />, qc);
  await act(async () => {
    root.render(app);
  });
  await act(async () => {
    await new Promise((r) => setTimeout(r, 80));
  });

  const prompt = "UNIQUE_PROMPT_MARKER_991";
  const ta = host.querySelector<HTMLTextAreaElement>("textarea")!;
  await act(async () => {
    setTextareaValue(ta, prompt);
  });
  await act(async () => {
    ta.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    await new Promise((r) => setTimeout(r, 40));
  });

  // Simulate returning to foreground after >5s: React Query refetches GET /api/api-chats/{id} and gets N+1 messages.
  await act(async () => {
    await qc.refetchQueries({ queryKey: ["m", LOCAL, "api-chat", "chat-dedup"] });
    await new Promise((r) => setTimeout(r, 40));
  });

  const matches = (host.textContent ?? "").split(prompt).length - 1;
  assert.equal(matches, 1, `user prompt must render once after N+1 refetch (rendered ${matches} times)`);
  assert.match(host.textContent ?? "", /Halfway reply\.\.\./, "streaming reply remains visible after N+1 refetch");

  // Finish the stream and confirm persisted pair renders cleanly once each.
  await act(async () => {
    finishStream!();
    await new Promise((r) => setTimeout(r, 60));
  });
  assert.equal((host.textContent ?? "").split(prompt).length - 1, 1);
  assert.equal((host.textContent ?? "").split("Halfway reply... finished.").length - 1, 1);
});

test("API chat input footer clears the bottom safe area with pb-safe", async (t) => {
  const transport: Transport = {
    fetch: async (req: Request) => {
      const url = new URL(req.url, "http://device.test");
      if (url.pathname === "/api/prefs") return Response.json({ composerSend: "enter", transcriptStyle: "flat" });
      if (url.pathname === "/api/api-chats/chat-safe") {
        return Response.json({ id: "chat-safe", title: "Safe Chat", model: "Model A", messages: [] });
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: noopSocket,
  };
  openLocalMachine(transport);

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const host = container.appendChild(document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    resetApiChatStoreForTests();
    await act(async () => root.unmount());
    qc.clear();
    host.remove();
  });

  const app = await createRouterShell(<ApiChatViewInner id="chat-safe" />, qc);
  await act(async () => {
    root.render(app);
  });
  await act(async () => {
    await new Promise((r) => setTimeout(r, 80));
  });

  const textarea = host.querySelector<HTMLTextAreaElement>("textarea");
  assert.ok(textarea, "textarea mounted");
  const footer = textarea.closest(".border-t");
  assert.ok(footer, "input footer container exists");
  assert.ok(
    footer.className.split(/\s+/).includes("pb-safe"),
    `API chat input footer must include pb-safe (got "${footer.className}")`,
  );
});

test("ChatLayout delete/archive buttons meet touch/keyboard rules, confirm API delete, and disable cleanly while pending", async (t) => {
  let deleteCalls = 0;
  let archiveCalls = 0;
  let releaseDelete: (() => void) | null = null;

  const transport: Transport = {
    fetch: async (req: Request) => {
      const url = new URL(req.url, "http://device.test");
      if (req.method === "GET" && url.pathname === "/api/chats") {
        return Response.json({
          chats: [
            { kind: "api", id: "api-1", title: "Release Q&A", model: "Model A", updatedAt: "2026-12-01T10:00:00Z" },
            { kind: "claude", id: "cli-1", title: "Quick note", model: null, updatedAt: "2026-12-01T09:00:00Z" },
          ],
        });
      }
      if (req.method === "DELETE" && url.pathname === "/api/api-chats/api-1") {
        deleteCalls++;
        await new Promise<void>((resolve) => {
          releaseDelete = resolve;
        });
        return Response.json({ ok: true });
      }
      if (req.method === "POST" && url.pathname === "/api/sessions/claude/cli-1/archive") {
        archiveCalls++;
        return Response.json({ ok: true });
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: noopSocket,
  };
  openLocalMachine(transport);

  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const chatRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "chat", component: ChatLayout });
  const indexRoute = router.createRoute({ getParentRoute: () => chatRoute, path: "/", component: () => null });
  const routes = router.createRouter({
    routeTree: rootRoute.addChildren([chatRoute.addChildren([indexRoute])]),
    history: router.createMemoryHistory({ initialEntries: ["/chat"] }),
  });
  await routes.load();

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const host = container.appendChild(document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    releaseDelete?.();
    resetApiChatStoreForTests();
    await act(async () => root.unmount());
    qc.clear();
    host.remove();
  });

  await act(async () => {
    root.render(
      <QueryClientProvider client={qc}>
        <MachineProvider machine={LOCAL}>
          <GlobalFeedProvider>
            <router.RouterProvider router={routes} />
            <ConfirmHost />
          </GlobalFeedProvider>
        </MachineProvider>
      </QueryClientProvider>,
    );
  });
  await act(async () => {
    await new Promise((r) => setTimeout(r, 80));
  });

  await until("delete button rendered", () => !!host.querySelector('button[title="delete chat"]'));
  const delBtn = host.querySelector<HTMLButtonElement>('button[title="delete chat"]')!;
  const archiveBtn = host.querySelector<HTMLButtonElement>('button[title="archive chat"]')!;
  const rowLink = host.querySelector<HTMLAnchorElement>('a[href="/chat/api/api-1"]')!;
  assert.ok(delBtn && archiveBtn && rowLink, "delete button, archive button, and row link exist");

  const linkClasses = rowLink.className.split(/\s+/);
  assert.ok(
    linkClasses.includes("pointer-coarse:pr-11") && linkClasses.includes("max-md:pr-11"),
    `row link must reserve width for 36px touch button (got "${rowLink.className}")`,
  );

  for (const btn of [delBtn, archiveBtn]) {
    const classes = btn.className.split(/\s+/);
    assert.ok(!classes.includes("hidden"), `button must not use display:none (hidden) so keyboard focus can reach it (got "${btn.className}")`);
    assert.ok(
      classes.includes("pointer-coarse:opacity-100") && classes.includes("max-md:opacity-100"),
      `button must stay visible on touch/mobile (got "${btn.className}")`,
    );
    assert.ok(
      classes.includes("pointer-coarse:size-9") && classes.includes("max-md:size-9"),
      `touch button must be 36px (size-9) per UI spec (got "${btn.className}")`,
    );
    assert.ok(
      classes.includes("group-focus-within:opacity-100") && classes.includes("focus-visible:opacity-100"),
      `button must appear on keyboard focus (got "${btn.className}")`,
    );
    assert.ok(
      !classes.includes("disabled:opacity-40"),
      `unscoped disabled:opacity-40 must not reveal hidden desktop buttons while pending (got "${btn.className}")`,
    );
    assert.ok(
      classes.includes("disabled:cursor-wait"),
      `disabled button uses cursor-wait feedback (got "${btn.className}")`,
    );
  }

  // Clicking delete on an API chat opens confirmation; cancelling sends 0 DELETE requests.
  setApiChatDraft(LOCAL, "api-1", "draft to clear");
  await act(async () => {
    delBtn.click();
    await new Promise((r) => setTimeout(r, 30));
  });
  assert.equal(deleteCalls, 0, "clicking delete on an API chat must wait for confirmation before sending DELETE");
  assert.match(document.body.textContent ?? "", /Delete "Release Q&A"\? This cannot be undone\./);
  const cancelBtn = [...document.body.querySelectorAll<HTMLButtonElement>("button")].find(
    (b) => b.textContent?.trim() === "cancel",
  );
  assert.ok(cancelBtn, "confirm dialog renders cancel button");
  await act(async () => {
    cancelBtn.click();
    await new Promise((r) => setTimeout(r, 30));
  });
  assert.equal(deleteCalls, 0, "cancelling confirmation must not send DELETE");
  assert.equal(getApiChatDraft(LOCAL, "api-1"), "draft to clear", "cancelling keeps the stored draft");

  // Confirming delete sends 1 DELETE, disables the button while in flight, and clears draft on success.
  await act(async () => {
    delBtn.click();
    await new Promise((r) => setTimeout(r, 30));
  });
  const confirmDelBtn = document.body.querySelector<HTMLButtonElement>('button[data-variant="danger"]');
  assert.ok(confirmDelBtn, "confirm dialog renders danger delete button");
  await act(async () => {
    confirmDelBtn.click();
    await new Promise((r) => setTimeout(r, 30));
  });
  assert.equal(deleteCalls, 1, "confirming sends exactly 1 DELETE");
  assert.equal(delBtn.disabled, true, "delete button is disabled while removal is pending");
  await act(async () => {
    delBtn.click();
    await new Promise((r) => setTimeout(r, 20));
  });
  assert.equal(deleteCalls, 1, "clicking again while pending does not fire a duplicate delete request");

  await act(async () => {
    releaseDelete?.();
    await new Promise((r) => setTimeout(r, 40));
  });
  assert.equal(getApiChatDraft(LOCAL, "api-1"), "", "deleting an API chat clears its stored draft");

  // Archiving a CLI chat proceeds immediately without confirmation.
  await act(async () => {
    archiveBtn.click();
    await new Promise((r) => setTimeout(r, 40));
  });
  assert.equal(archiveCalls, 1, "archiving a CLI chat proceeds without confirmation dialog");
});

test("deleting an API chat mid-stream aborts the in-flight request and clears busy state", async (t) => {
  let streamAborted = false;
  let closeStream: (() => void) | null = null;
  let chatDeleted = false;

  const transport: Transport = {
    fetch: async (req: Request) => {
      const url = new URL(req.url, "http://device.test");
      if (url.pathname === "/api/prefs") return Response.json({ composerSend: "enter", transcriptStyle: "flat" });
      if (req.method === "GET" && url.pathname === "/api/chats") {
        return Response.json({
          chats: chatDeleted
            ? []
            : [{ kind: "api", id: "api-live", title: "Live Stream", model: "Model A", updatedAt: "2026-12-01T10:00:00Z" }],
        });
      }
      if (req.method === "GET" && url.pathname === "/api/api-chats/api-live") {
        return Response.json({ id: "api-live", title: "Live Stream", model: "Model A", messages: [] });
      }
      if (req.method === "POST" && url.pathname === "/api/api-chats/api-live/message") {
        req.signal?.addEventListener("abort", () => {
          streamAborted = true;
        });
        const encoder = new TextEncoder();
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            controller.enqueue(encoder.encode(`data: ${JSON.stringify({ type: "delta", text: "Still streaming..." })}\n\n`));
            let closed = false;
            closeStream = () => {
              if (closed) return;
              closed = true;
              try {
                controller.close();
              } catch {
                // already cancelled
              }
            };
          },
        });
        return new Response(stream, { status: 200, headers: { "content-type": "text/event-stream" } });
      }
      if (req.method === "DELETE" && url.pathname === "/api/api-chats/api-live") {
        chatDeleted = true;
        return Response.json({ ok: true });
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: noopSocket,
  };
  openLocalMachine(transport);

  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const chatRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "chat", component: ChatLayout });
  const indexRoute = router.createRoute({ getParentRoute: () => chatRoute, path: "/", component: () => null });
  const apiChatRoute = router.createRoute({
    getParentRoute: () => chatRoute,
    path: "api/$id",
    component: () => <ApiChatViewInner id="api-live" />,
  });
  const routes = router.createRouter({
    routeTree: rootRoute.addChildren([chatRoute.addChildren([indexRoute, apiChatRoute])]),
    history: router.createMemoryHistory({ initialEntries: ["/chat/api/api-live"] }),
  });
  await routes.load();

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const host = container.appendChild(document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    closeStream?.();
    resetApiChatStoreForTests();
    await act(async () => root.unmount());
    qc.clear();
    host.remove();
  });

  await act(async () => {
    root.render(
      <QueryClientProvider client={qc}>
        <MachineProvider machine={LOCAL}>
          <GlobalFeedProvider>
            <router.RouterProvider router={routes} />
            <ConfirmHost />
          </GlobalFeedProvider>
        </MachineProvider>
      </QueryClientProvider>,
    );
  });
  await act(async () => {
    await new Promise((r) => setTimeout(r, 80));
  });

  const ta = host.querySelector<HTMLTextAreaElement>("textarea")!;
  assert.ok(ta, "API chat textarea mounted");
  await act(async () => {
    setTextareaValue(ta, "Stream before delete");
  });
  await act(async () => {
    ta.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    await new Promise((r) => setTimeout(r, 40));
  });
  assert.equal(streamAborted, false, "stream is active before delete");
  assert.ok(host.querySelector(".animate-spin"), "busy spinner is shown while streaming");

  const delBtn = host.querySelector<HTMLButtonElement>('button[title="delete chat"]')!;
  await act(async () => {
    delBtn.click();
    await new Promise((r) => setTimeout(r, 30));
  });
  const confirmDelBtn = document.body.querySelector<HTMLButtonElement>('button[data-variant="danger"]')!;
  assert.ok(confirmDelBtn, "confirm danger button shown");
  await act(async () => {
    confirmDelBtn.click();
    await new Promise((r) => setTimeout(r, 60));
  });

  assert.equal(streamAborted, true, "deleting a streaming API chat aborts req.signal");
  assert.equal(host.querySelector(".animate-spin"), null, "busy spinner clears once the deleted chat stream aborts");
});
