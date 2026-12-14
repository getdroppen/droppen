// Voice input microphone button availability across all three composers
// (session Composer, NewSessionRoute, and instant-chat ChatHome):
// - pure availability checks for empty, missing key, missing default, ok, and failed reads
// - button omitted (not greyed, no placeholder) when no default provider with a key is available
// - browser-unsupported greyed button + "This browser cannot record audio." preserved when a provider is available
// - live updates in an already-open composer when settings mutations add, change default, or delete providers
// - window focus triggers a refetch even within staleTime and updates button visibility
//
// `import * as React` because the test directory is outside tsconfig's `include`.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until, walk } from "./live-dom.js";
import { bootLiveTest, flush, noopSocket } from "./live-harness.js";

const { openLocalMachine, mountTree, LOCAL } = await bootLiveTest({ act: true, localStorage: true, visible: true });
const { focusManager } = await import("@tanstack/react-query");
const { GlobalFeedProvider } = await import("../src/app/global-feed.js");
const { ChatHome } = await import("../src/features/chat/chat-home.js");
const { Composer } = await import("../src/features/sessions/composer.js");
const { createDraftStore } = await import("../src/features/sessions/stream-draft.js");
const { NewSessionRoute } = await import("../src/features/sessions/new-session-view.js");
const {
  isVoiceProviderAvailable,
  useDeleteVoiceProvider,
  useSaveVoiceProvider,
  useSetDefaultVoiceProvider,
} = await import("../src/features/settings/voice/use-voice-providers.js");
const { hasAvailableVoiceProvider } = await import("../src/features/settings/voice/voice-model.js");
const { replaceVoiceMicrophone } = await import("../src/features/voice-input/microphone.js");

type Transport = import("../src/lib/transport/types.js").Transport;
type VoiceSupport = import("../src/features/voice-input/microphone.js").VoiceSupport;
type VoiceProviderInfo = import("../src/features/settings/voice/voice-model.js").VoiceProviderInfo;
type VoiceProviderList = import("../src/features/settings/voice/voice-model.js").VoiceProviderList;
type FeedState = import("../src/features/sessions/feed-store.js").FeedState;
type SessionSummary = import("../src/api/schema.js").components["schemas"]["SessionSummary"];

const OPENAI_WITH_KEY: VoiceProviderInfo = {
  id: "openai",
  kind: "openai",
  label: "OpenAI",
  baseUrl: "https://api.openai.com/v1",
  model: "gpt-transcribe",
  hasKey: true,
  createdAt: "2026-12-01T00:00:00Z",
  updatedAt: "2026-12-01T00:00:00Z",
};

const GEMINI_NO_KEY: VoiceProviderInfo = {
  id: "gemini",
  kind: "gemini",
  label: "Gemini",
  baseUrl: "https://generativelanguage.googleapis.com/v1beta",
  model: "gemini-transcribe-1",
  hasKey: false,
  createdAt: "2026-12-02T00:00:00Z",
  updatedAt: "2026-12-02T00:00:00Z",
};

const OK_LIST: VoiceProviderList = {
  defaultId: "openai",
  providers: [OPENAI_WITH_KEY],
};

function makeFeedState(id: string): FeedState {
  const summary: SessionSummary = {
    source: "claude",
    id,
    title: "Voice availability session",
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

function setMicrophoneSupport(support: VoiceSupport = "ok") {
  replaceVoiceMicrophone({
    support: () => support,
    open: async () => ({ finish: async () => undefined, stop() {} }),
  });
}

interface VoiceMockController {
  list: VoiceProviderList;
  mode: "ok" | "404" | "403" | "503" | "network";
  reads: number;
}

function makeTransport(controller: VoiceMockController): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/voice/providers" && request.method === "GET") {
        controller.reads++;
        if (controller.mode === "network") throw new TypeError("network down");
        if (controller.mode === "404") return Response.json({ error: "not_found" }, { status: 404 });
        if (controller.mode === "403") return Response.json({ error: "primary_credential_required" }, { status: 403 });
        if (controller.mode === "503") return Response.json({ error: "unavailable" }, { status: 503 });
        return Response.json(controller.list);
      }
      if (url.pathname.startsWith("/api/voice/providers/") && request.method === "PUT") {
        const id = decodeURIComponent(url.pathname.slice("/api/voice/providers/".length));
        const body = (await request.json()) as { kind?: "openai" | "gemini" | "fish"; label?: string; baseUrl?: string; model?: string; apiKey?: string };
        const existing = controller.list.providers.find((p) => p.id === id);
        const saved: VoiceProviderInfo = {
          id,
          kind: body.kind ?? existing?.kind ?? "openai",
          label: body.label ?? existing?.label ?? "OpenAI",
          baseUrl: body.baseUrl ?? existing?.baseUrl ?? "https://api.openai.com/v1",
          model: body.model ?? existing?.model ?? "gpt-transcribe",
          hasKey: body.apiKey !== undefined ? body.apiKey.trim() !== "" : (existing?.hasKey ?? false),
          createdAt: existing?.createdAt ?? "2026-12-01T00:00:00Z",
          updatedAt: "2026-12-01T00:00:00Z",
        };
        const providers = existing
          ? controller.list.providers.map((p) => (p.id === id ? saved : p))
          : [...controller.list.providers, saved];
        const defaultId = controller.list.defaultId && providers.some((p) => p.id === controller.list.defaultId) ? controller.list.defaultId : saved.id;
        controller.list = { providers, defaultId };
        return Response.json(saved);
      }
      if (url.pathname.startsWith("/api/voice/providers/") && request.method === "DELETE") {
        const id = decodeURIComponent(url.pathname.slice("/api/voice/providers/".length));
        const providers = controller.list.providers.filter((p) => p.id !== id);
        const defaultId = controller.list.defaultId === id ? providers[0]?.id : controller.list.defaultId;
        controller.list = { providers, ...(defaultId ? { defaultId } : {}) };
        return Response.json({ accepted: true });
      }
      if (url.pathname === "/api/voice/default" && request.method === "PUT") {
        const body = (await request.json()) as { id: string };
        controller.list = { ...controller.list, defaultId: body.id };
        return Response.json(controller.list);
      }
      if (url.pathname === "/api/prefs") {
        return Response.json({ composerSend: "enter", sessionGrouping: "flat", transcriptStyle: "flat", fontSize: "default", language: "en" });
      }
      if (url.pathname === "/api/models") {
        return Response.json({ source: "cache", models: [{ id: "sonnet", label: "Claude Sonnet", efforts: ["low", "high"], defaultEffort: "high" }] });
      }
      if (url.pathname === "/api/composer-prefs") return Response.json({ defaults: {}, sessions: {} });
      if (url.pathname === "/api/accounts") return Response.json({ accounts: [], defaultAccountId: null, defaultCodexAccountId: null, local: null });
      if (url.pathname === "/api/quota" || url.pathname === "/api/stats/quota") return Response.json({ accounts: [], claude: null, codex: null });
      if (url.pathname === "/api/chat-provider") return Response.json({ baseUrl: "", hasKey: false, model: "" });
      if (url.pathname === "/api/sessions/recent-cwds") return Response.json({ cwds: ["/home/demo/app"] });
      if (url.pathname === "/api/acp/agents") return Response.json({ agents: [] });
      if (url.pathname.endsWith("/checklist")) return Response.json({ done: 0, total: 0, items: [] });
      if (url.pathname.endsWith("/tasks")) return Response.json({ tasks: [] });
      return Response.json({});
    },
    socketUrl: async (path) => path,
    openSocket: () => noopSocket(),
  };
}

const all = () => walk(document.body);
const voiceButtons = () => all().filter((n) => n.hasAttribute("data-voice-button"));
const voiceNotice = () => all().find((n) => n.hasAttribute("data-voice-notice"));
const sendButtons = () => all().filter((n) => n.nodeName === "BUTTON" && n.getAttribute("data-variant") === "primary");

test("availability predicate handles empty, missing key, missing default, valid default, and failed reads", () => {
  assert.equal(hasAvailableVoiceProvider(null), false);
  assert.equal(hasAvailableVoiceProvider(undefined), false);
  assert.equal(hasAvailableVoiceProvider({ providers: [] }), false);
  // Provider exists, but defaultId is absent.
  assert.equal(hasAvailableVoiceProvider({ providers: [OPENAI_WITH_KEY] }), false);
  // defaultId points to a provider that does not exist.
  assert.equal(hasAvailableVoiceProvider({ defaultId: "missing", providers: [OPENAI_WITH_KEY] }), false);
  // Default provider has no key, even though another non-default provider has a key.
  assert.equal(hasAvailableVoiceProvider({ defaultId: "gemini", providers: [OPENAI_WITH_KEY, GEMINI_NO_KEY] }), false);
  // Default provider exists and hasKey is true.
  assert.equal(hasAvailableVoiceProvider({ defaultId: "openai", providers: [OPENAI_WITH_KEY, GEMINI_NO_KEY] }), true);

  // Query states: pending, 404, 403, 5xx/network (both cold and stale-cached).
  assert.equal(isVoiceProviderAvailable(undefined, false), false);
  assert.equal(isVoiceProviderAvailable(undefined, true), false);
  assert.equal(isVoiceProviderAvailable({ status: "unsupported" }, false), false);
  assert.equal(isVoiceProviderAvailable({ status: "forbidden", message: "forbidden" }, false), false);
  assert.equal(isVoiceProviderAvailable({ status: "ok", list: { providers: [] } }, false), false);
  assert.equal(isVoiceProviderAvailable({ status: "ok", list: OK_LIST }, true), false, "failed refetch overrides stale cached data");
  assert.equal(isVoiceProviderAvailable({ status: "ok", list: OK_LIST }, false), true);
});

test("all three composers hide the microphone button when unavailable and show it when available", async (t) => {
  setMicrophoneSupport("ok");
  const surfaces: readonly { name: string; render: () => React.ReactNode }[] = [
    {
      name: "session composer",
      render: () => <Composer source="claude" id="sess-voice-1" detail={makeFeedState("sess-voice-1")} drafts={createDraftStore()} subtasks={[]} onQueueChanged={() => undefined} />,
    },
    {
      name: "new session composer",
      render: () => (
        <GlobalFeedProvider machine={LOCAL}>
          <NewSessionRoute />
        </GlobalFeedProvider>
      ),
    },
    {
      name: "instant chat composer",
      render: () => <ChatHome />,
    },
  ];

  const unavailableCases: readonly { label: string; mode: VoiceMockController["mode"]; list: VoiceProviderList }[] = [
    { label: "empty list", mode: "ok", list: { providers: [] } },
    { label: "default without key", mode: "ok", list: { defaultId: "gemini", providers: [OPENAI_WITH_KEY, GEMINI_NO_KEY] } },
    { label: "missing default", mode: "ok", list: { defaultId: "missing", providers: [OPENAI_WITH_KEY] } },
    { label: "404 unsupported", mode: "404", list: OK_LIST },
    { label: "503 server error", mode: "503", list: OK_LIST },
    { label: "network failure", mode: "network", list: OK_LIST },
  ];

  for (const surface of surfaces) {
    for (const scenario of unavailableCases) {
      const controller: VoiceMockController = { list: scenario.list, mode: scenario.mode, reads: 0 };
      openLocalMachine(makeTransport(controller));
      const page = await mountTree(surface.render());
      try {
        await until(`${surface.name} (${scenario.label}) read`, () => controller.reads >= 1);
        await React.act(async () => flush(40));
        assert.equal(voiceButtons().length, 0, `${surface.name} must not render mic button for ${scenario.label}`);
        assert.equal(voiceNotice(), undefined, `${surface.name} must not render voice notice for ${scenario.label}`);
        assert.ok(sendButtons().length >= 1, `${surface.name} keeps send button rendered for ${scenario.label}`);
      } finally {
        await React.act(async () => page.unmount());
      }
    }

    // Configured default with key: button renders.
    const okController: VoiceMockController = { list: OK_LIST, mode: "ok", reads: 0 };
    openLocalMachine(makeTransport(okController));
    const page = await mountTree(surface.render());
    t.after(async () => {
      await React.act(async () => page.unmount());
    });
    await until(`${surface.name} mic button`, () => voiceButtons().length === 1);
    assert.equal(voiceButtons()[0]!.getAttribute("aria-disabled"), null, `${surface.name} mic button is enabled`);
    await React.act(async () => page.unmount());
  }
});

test("browser cannot record: greyed button and message stay intact when a provider is available, hidden when none is", async (t) => {
  setMicrophoneSupport("unsupported");

  // Without provider: not rendered at all, even though browser cannot record.
  const emptyController: VoiceMockController = { list: { providers: [] }, mode: "ok", reads: 0 };
  openLocalMachine(makeTransport(emptyController));
  const emptyPage = await mountTree(
    <Composer source="claude" id="sess-unsup-empty" detail={makeFeedState("sess-unsup-empty")} drafts={createDraftStore()} subtasks={[]} onQueueChanged={() => undefined} />,
  );
  try {
    await until("empty provider read", () => emptyController.reads >= 1);
    await React.act(async () => flush(40));
    assert.equal(voiceButtons().length, 0, "no mic button when no provider is configured");
  } finally {
    await React.act(async () => emptyPage.unmount());
  }

  // With available provider: greyed button with "This browser cannot record audio." preserved.
  const okController: VoiceMockController = { list: OK_LIST, mode: "ok", reads: 0 };
  openLocalMachine(makeTransport(okController));
  const okPage = await mountTree(
    <Composer source="claude" id="sess-unsup-ok" detail={makeFeedState("sess-unsup-ok")} drafts={createDraftStore()} subtasks={[]} onQueueChanged={() => undefined} />,
  );
  t.after(async () => {
    await React.act(async () => okPage.unmount());
  });
  await until("unsupported mic button", () => voiceButtons().length === 1);
  const btn = voiceButtons()[0] as HTMLElement;
  assert.equal(btn.getAttribute("aria-disabled"), "true");
  assert.ok(btn.className.split(/\s+/).includes("opacity-40"), "greyed");
  await React.act(async () => {
    btn.click();
    await flush(20);
  });
  assert.equal(voiceNotice()?.getAttribute("data-voice-notice"), "unsupported");
  assert.match(voiceNotice()?.textContent ?? "", /This browser cannot record audio\./);
});

test("settings mutations and window focus update an already-open composer without page reload", async (t) => {
  setMicrophoneSupport("ok");
  const controller: VoiceMockController = { list: { providers: [] }, mode: "ok", reads: 0 };
  openLocalMachine(makeTransport(controller));

  let actions: {
    save: ReturnType<typeof useSaveVoiceProvider>;
    remove: ReturnType<typeof useDeleteVoiceProvider>;
    setDefault: ReturnType<typeof useSetDefaultVoiceProvider>;
  } | null = null;

  function SettingsBridge() {
    const save = useSaveVoiceProvider();
    const remove = useDeleteVoiceProvider();
    const setDefault = useSetDefaultVoiceProvider();
    actions = { save, remove, setDefault };
    return null;
  }

  const page = await mountTree(
    <>
      <SettingsBridge />
      <Composer source="claude" id="sess-live" detail={makeFeedState("sess-live")} drafts={createDraftStore()} subtasks={[]} onQueueChanged={() => undefined} />
    </>,
  );
  t.after(async () => {
    await React.act(async () => page.unmount());
  });

  await until("initial empty read", () => controller.reads >= 1);
  await React.act(async () => flush(40));
  assert.equal(voiceButtons().length, 0, "starts hidden with no providers");

  // 1. Add a provider with a key -> button appears automatically.
  await React.act(async () => {
    await actions!.save.mutateAsync({
      id: "openai",
      create: true,
      body: { kind: "openai", label: "OpenAI", baseUrl: "https://api.openai.com/v1", model: "gpt-transcribe", apiKey: "fake-voice-test-key" },
    });
  });
  await until("button appears after add", () => voiceButtons().length === 1);

  // 2. Add a second provider without a key and make it the default -> button disappears.
  await React.act(async () => {
    await actions!.save.mutateAsync({
      id: "gemini",
      create: true,
      body: { kind: "gemini", label: "Gemini", baseUrl: "https://generativelanguage.googleapis.com/v1beta", model: "gemini-transcribe-1" },
    });
    await actions!.setDefault.mutateAsync("gemini");
  });
  await until("button hides when default lacks key", () => voiceButtons().length === 0);

  // 3. Switch default back to openai (with key) -> button reappears.
  await React.act(async () => {
    await actions!.setDefault.mutateAsync("openai");
  });
  await until("button reappears when default has key", () => voiceButtons().length === 1);

  // 4. Delete openai (default falls back to gemini which has no key) -> button disappears.
  await React.act(async () => {
    await actions!.remove.mutateAsync("openai");
  });
  await until("button hides after deleting keyed default", () => voiceButtons().length === 0);

  // 5. External change + window focus refetch (even inside 60s staleTime) -> button reappears.
  controller.list = OK_LIST;
  const readsBeforeFocus = controller.reads;
  await React.act(async () => {
    focusManager.setFocused(false);
    focusManager.setFocused(true);
    await flush(30);
  });
  await until("refetch on window focus", () => controller.reads > readsBeforeFocus && voiceButtons().length === 1);

  // 6. Backend becomes unreachable on next window focus -> button disappears cleanly.
  controller.mode = "503";
  const readsBeforeError = controller.reads;
  await React.act(async () => {
    focusManager.setFocused(false);
    focusManager.setFocused(true);
    await flush(30);
  });
  await until("button hides after failed focus refetch", () => controller.reads > readsBeforeError && voiceButtons().length === 0);
});
