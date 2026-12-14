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
Object.defineProperty(HTMLCanvasElement.prototype, "getContext", { configurable: true, value: () => null });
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
  VOICE_PROVIDERS_ERROR_RETRY_MS,
  voiceProvidersRefetchInterval,
} = await import("../src/features/settings/voice/use-voice-providers.js");
const { hasAvailableVoiceProvider, voiceProviderNeedsKey } = await import("../src/features/settings/voice/voice-model.js");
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

const CUSTOM_NO_KEY: VoiceProviderInfo = {
  id: "custom",
  kind: "openai",
  label: "Self-hosted STT",
  baseUrl: "https://stt.example.com/v1",
  model: "whisper-large-v3",
  hasKey: false,
  createdAt: "2026-12-03T00:00:00Z",
  updatedAt: "2026-12-03T00:00:00Z",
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
  const state = {
    opened: 0,
    stopped: 0,
    take: null as null | ((samples: Float32Array, rate: number) => void),
  };
  replaceVoiceMicrophone({
    support: () => support,
    open: async (sink) => {
      state.opened++;
      state.take = sink.take;
      return {
        finish: async () => undefined,
        stop() {
          state.stopped++;
          state.take = null;
        },
      };
    },
  });
  return {
    state,
    speak(seconds: number) {
      const total = Math.round(48_000 * seconds);
      for (let at = 0; at < total; at += 2048) {
        const n = Math.min(2048, total - at);
        state.take?.(Float32Array.from({ length: n }, (_, i) => 0.3 * Math.sin((2 * Math.PI * 220 * (at + i)) / 48_000)), 48_000);
      }
    },
  };
}

interface VoiceMockController {
  list: VoiceProviderList;
  mode: "ok" | "404" | "403" | "503" | "network";
  reads: number;
  transcribe?: () => Response;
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
      if (url.pathname === "/api/voice/transcribe" && request.method === "POST") {
        if (controller.transcribe) return controller.transcribe();
        return Response.json({ text: "hello from mic", providerId: controller.list.defaultId ?? "openai" });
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

test("availability predicate matches transcribe host/key rules, cold errors, cached refetch errors, and retry cadence", () => {
  assert.equal(hasAvailableVoiceProvider(null), false);
  assert.equal(hasAvailableVoiceProvider(undefined), false);
  assert.equal(hasAvailableVoiceProvider({ providers: [] }), false);
  // Provider exists, but defaultId is absent.
  assert.equal(hasAvailableVoiceProvider({ providers: [OPENAI_WITH_KEY] }), false);
  // defaultId points to a provider that does not exist.
  assert.equal(hasAvailableVoiceProvider({ defaultId: "missing", providers: [OPENAI_WITH_KEY] }), false);
  // Official hosts require a saved key (including mixed-case, explicit port, and trailing root dot).
  for (const baseUrl of [
    "https://api.openai.com/v1",
    "https://API.OpenAI.com.:443/v1",
    "https://openrouter.ai/api/v1",
    "https://generativelanguage.googleapis.com/v1beta",
    "https://api.fish.audio",
  ]) {
    assert.equal(voiceProviderNeedsKey(baseUrl), true, `${baseUrl} requires key`);
    assert.equal(
      hasAvailableVoiceProvider({
        defaultId: "hosted",
        providers: [{ ...OPENAI_WITH_KEY, id: "hosted", baseUrl, hasKey: false }],
      }),
      false,
      `${baseUrl} without key is unavailable`,
    );
  }
  // Unparseable or empty baseUrl fails closed.
  assert.equal(voiceProviderNeedsKey(""), true);
  assert.equal(voiceProviderNeedsKey("not a url"), true);
  // Custom / self-hosted endpoint does not require a key.
  assert.equal(voiceProviderNeedsKey(CUSTOM_NO_KEY.baseUrl), false);
  assert.equal(hasAvailableVoiceProvider({ defaultId: "custom", providers: [CUSTOM_NO_KEY] }), true);
  // Default official provider has no key, even though another non-default provider has a key.
  assert.equal(hasAvailableVoiceProvider({ defaultId: "gemini", providers: [OPENAI_WITH_KEY, GEMINI_NO_KEY] }), false);
  // Default provider exists and hasKey is true.
  assert.equal(hasAvailableVoiceProvider({ defaultId: "openai", providers: [OPENAI_WITH_KEY, GEMINI_NO_KEY] }), true);

  // Query states: pending, cold error, 404, 403, empty, cached ok (including background refetch error where isLoadingError=false).
  assert.equal(isVoiceProviderAvailable(undefined, false), false);
  assert.equal(isVoiceProviderAvailable(undefined, true), false);
  assert.equal(isVoiceProviderAvailable({ status: "unsupported" }, false), false);
  assert.equal(isVoiceProviderAvailable({ status: "forbidden", message: "forbidden" }, false), false);
  assert.equal(isVoiceProviderAvailable({ status: "ok", list: { providers: [] } }, false), false);
  assert.equal(isVoiceProviderAvailable({ status: "ok", list: OK_LIST }, false), true, "cached ok data stays available on transient refetch error");
  assert.equal(isVoiceProviderAvailable({ status: "ok", list: OK_LIST }, true), false, "explicit loading error counts as unavailable");

  // Low-frequency retry only on cold load error (never succeeded yet).
  assert.equal(voiceProvidersRefetchInterval({ status: "error", data: undefined }), VOICE_PROVIDERS_ERROR_RETRY_MS);
  assert.equal(voiceProvidersRefetchInterval({ status: "pending", data: undefined }), false);
  assert.equal(voiceProvidersRefetchInterval({ status: "success", data: { status: "ok", list: OK_LIST } }), false);
  assert.equal(voiceProvidersRefetchInterval({ status: "error", data: { status: "ok", list: OK_LIST } }), false);
});

test("custom self-hosted provider without key shows the button while the four official hosts without key hide it", async (t) => {
  setMicrophoneSupport("ok");

  // Custom host with hasKey: false -> button renders.
  const customController: VoiceMockController = { list: { defaultId: "custom", providers: [CUSTOM_NO_KEY] }, mode: "ok", reads: 0 };
  openLocalMachine(makeTransport(customController));
  const customPage = await mountTree(
    <Composer source="claude" id="sess-custom-nokey" detail={makeFeedState("sess-custom-nokey")} drafts={createDraftStore()} subtasks={[]} onQueueChanged={() => undefined} />,
  );
  try {
    await until("custom provider mic button", () => voiceButtons().length === 1);
    assert.equal(voiceButtons()[0]!.getAttribute("aria-disabled"), null);
  } finally {
    await React.act(async () => customPage.unmount());
  }

  // All four official hosts with hasKey: false -> button omitted.
  const officialHosts: readonly { id: string; kind: "openai" | "gemini" | "fish"; baseUrl: string }[] = [
    { id: "openai", kind: "openai", baseUrl: "https://api.openai.com/v1" },
    { id: "openrouter", kind: "openai", baseUrl: "https://openrouter.ai/api/v1" },
    { id: "gemini", kind: "gemini", baseUrl: "https://generativelanguage.googleapis.com/v1beta" },
    { id: "fish", kind: "fish", baseUrl: "https://api.fish.audio" },
  ];
  for (const host of officialHosts) {
    const controller: VoiceMockController = {
      list: {
        defaultId: host.id,
        providers: [{ ...OPENAI_WITH_KEY, id: host.id, kind: host.kind, baseUrl: host.baseUrl, hasKey: false }],
      },
      mode: "ok",
      reads: 0,
    };
    openLocalMachine(makeTransport(controller));
    const page = await mountTree(
      <Composer source="claude" id={`sess-nokey-${host.id}`} detail={makeFeedState(`sess-nokey-${host.id}`)} drafts={createDraftStore()} subtasks={[]} onQueueChanged={() => undefined} />,
    );
    t.after(async () => {
      await React.act(async () => page.unmount());
    });
    await until(`${host.id} read`, () => controller.reads >= 1);
    await React.act(async () => flush(40));
    assert.equal(voiceButtons().length, 0, `${host.id} (${host.baseUrl}) without key must hide mic button`);
    await React.act(async () => page.unmount());
  }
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

  // 6. Transient backend 503 on window focus after data was cached -> button stays visible.
  controller.mode = "503";
  const readsBeforeError = controller.reads;
  await React.act(async () => {
    focusManager.setFocused(false);
    focusManager.setFocused(true);
    await flush(30);
  });
  await until("failed focus refetch ran", () => controller.reads > readsBeforeError);
  await React.act(async () => flush(40));
  assert.equal(voiceButtons().length, 1, "transient refetch failure keeps cached availability");
});

test("transient focus refetch failure during recording does not cancel recording or hide the button", async (t) => {
  const mic = setMicrophoneSupport("ok");
  const controller: VoiceMockController = {
    list: OK_LIST,
    mode: "ok",
    reads: 0,
    transcribe: () => Response.json({ text: "still recorded", providerId: "openai" }),
  };
  openLocalMachine(makeTransport(controller));

  const page = await mountTree(
    <Composer source="claude" id="sess-rec-refetch" detail={makeFeedState("sess-rec-refetch")} drafts={createDraftStore()} subtasks={[]} onQueueChanged={() => undefined} />,
  );
  t.after(async () => {
    await React.act(async () => page.unmount());
  });

  await until("mic button ready", () => voiceButtons().length === 1);
  await React.act(async () => {
    (voiceButtons()[0] as HTMLElement).click();
    await flush(20);
  });
  await until("recording started", () => all().some((n) => n.getAttribute("data-voice-state") === "recording"));
  await React.act(async () => mic.speak(1));

  // Window regains focus and provider list refetch returns 503 -> recording continues uninterrupted.
  controller.mode = "503";
  const readsBeforeFocus = controller.reads;
  await React.act(async () => {
    focusManager.setFocused(false);
    focusManager.setFocused(true);
    await flush(30);
  });
  await until("focus refetch ran", () => controller.reads > readsBeforeFocus);
  await React.act(async () => flush(40));
  assert.equal(mic.state.stopped, 0, "microphone is not stopped by transient refetch failure");
  assert.equal(voiceButtons().length, 1, "button remains visible while recording");
  assert.ok(all().some((n) => n.getAttribute("data-voice-state") === "recording"), "modal stays recording");

  // Stopping still transcribes and inserts text.
  const stopBtn = all().find((n) => n.hasAttribute("data-voice-stop")) as HTMLElement | undefined;
  assert.ok(stopBtn, "stop button is present");
  await React.act(async () => {
    stopBtn.click();
    await flush(30);
  });
  await until("transcript inserted", () => {
    const ta = all().find((n) => n.nodeName === "TEXTAREA") as HTMLTextAreaElement | undefined;
    return ta?.value === "still recorded";
  });
  assert.equal(voiceButtons().length, 1, "cached provider remains available after recording finishes");
});
