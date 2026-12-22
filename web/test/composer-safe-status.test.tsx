// Phone bottom safe-area account + quota status line tests.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, document, container } = installJsdom();
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { default: i18n } = await import("./i18n-all.js");
const {
  buildSafeStatusAriaLabel,
  buildSafeStatusModel,
  ComposerSafeStatus,
  ComposerSafeStatusView,
  MAX_SAFE_STATUS_WINDOWS,
  selectFittingSegmentKeys,
} = await import("../src/features/sessions/composer-safe-status.js");
const { SessionTrayStateProvider } = await import("../src/features/sessions/composer-tray.js");
const { Composer } = await import("../src/features/sessions/composer.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { createDraftStore } = await import("../src/features/sessions/stream-draft.js");

let mobileMatches = true;
const mediaListeners = new Set<() => void>();
Object.defineProperty(window, "matchMedia", {
  configurable: true,
  writable: true,
  value: (query: string) => ({
    matches: query.includes("max-width: 767px") ? mobileMatches : false,
    media: query,
    onchange: null,
    addEventListener: (_: string, fn: () => void) => mediaListeners.add(fn),
    removeEventListener: (_: string, fn: () => void) => mediaListeners.delete(fn),
    addListener: (fn: () => void) => mediaListeners.add(fn),
    removeListener: (fn: () => void) => mediaListeners.delete(fn),
    dispatchEvent: () => false,
  }),
});

function setMobile(next: boolean): void {
  mobileMatches = next;
  for (const fn of mediaListeners) fn();
}

const NOW = Date.UTC(2026, 11, 22, 12, 0, 0);
const isoAt = (deltaMs: number) => new Date(NOW + deltaMs).toISOString();

function win(
  label: string,
  remainingPercent: number,
  windowMinutes = 300,
  opts: { resetsAt?: string | null; updatedAt?: string | null } = {},
) {
  return {
    label,
    windowMinutes,
    usedPercent: Math.max(0, Math.min(100, 100 - remainingPercent)),
    remainingPercent,
    resetsAt: opts.resetsAt === undefined ? isoAt(2 * 3_600_000) : opts.resetsAt,
    updatedAt: opts.updatedAt ?? undefined,
  };
}

function makeQuota(overrides: Record<string, unknown> = {}) {
  return {
    source: "claude" as const,
    accountId: "acc-1",
    accounts: [],
    active: null,
    legacyCodex: null,
    legacyLocal: null,
    gaugeWindows: [win("5h", 62, 300), win("7d", 81, 10080)],
    isBlocked: false,
    gaugeDoubt: null,
    ...overrides,
  };
}

function makeDetail(overrides: Record<string, unknown> = {}) {
  return {
    summary: {
      id: "sess-1",
      source: "claude" as const,
      title: "Test",
      cwd: "/tmp/work",
      scope: "owned" as const,
      activity: "idle" as const,
      status: "idle" as const,
      updatedAt: isoAt(-60_000),
      sizeBytes: 100,
    },
    account: { id: "acc-1", label: "work" },
    claudeRoot: "managed" as const,
    cliChoice: { model: "model-alpha", effort: "high", permission: "auto", at: isoAt(-60_000) },
    items: [],
    startIndex: 0,
    totalItems: 0,
    omittedItems: 0,
    canSend: true,
    sendBlockReason: null,
    permissions: [],
    questions: [],
    receipts: [],
    contextTokens: null,
    contextWindow: 200_000,
    ...overrides,
  };
}

function makeAccountList(overrides: Record<string, unknown> = {}) {
  return {
    accounts: [
      {
        id: "acc-1",
        provider: "claude" as const,
        kind: "oauth_token" as const,
        label: "work",
        email: "secret@example.test",
        usageEnabled: true,
        rotation: true,
        rest: [],
      },
    ],
    defaultAccountId: "acc-1",
    defaultCodexAccountId: null,
    local: {
      claude: { state: "signed_in" as const, rest: [], isDefault: false },
      codex: { state: "signed_in" as const, rest: [], isDefault: true },
    },
    ...overrides,
  };
}

const tEn = (key: string, vars?: Record<string, string | number>) =>
  i18n.getFixedT("en")(key, vars) as string;

function installMachine(opts: {
  readOnly?: boolean;
  state?: "online" | "offline";
  accounts?: unknown;
  quota?: unknown;
} = {}) {
  registry.openMachine(
    LOCAL,
    {
      tunneled: false,
      fetch: async (input: RequestInfo | URL) => {
        const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
        const path = new URL(url, "http://device.test").pathname;
        if (path === "/api/accounts") return Response.json(opts.accounts ?? makeAccountList());
        if (path === "/api/stats/quota") return Response.json(opts.quota ?? { accounts: [], claude: null, codex: null });
        if (path === "/api/accounts/start") return Response.json({ methods: [] });
        if (path.endsWith("/checklist")) return Response.json(null);
        if (path === "/api/voice/providers") return Response.json({ providers: [], defaultProviderId: null });
        if (path.startsWith("/api/models")) return Response.json({ models: [], source: "cache" });
        return new Response(null, { status: 404 });
      },
      socketUrl: async (p: string) => p,
      openSocket: () => {
        throw new Error("no socket in unit test");
      },
    } as never,
    {
      info: constantStore({
        key: LOCAL,
        name: "Test",
        state: opts.state ?? "online",
        since: 0,
        canManage: true,
        live: "live",
        readOnly: opts.readOnly ?? false,
        path: { kind: "direct", rttMs: 1 },
      }),
      ensureLive: () => undefined,
      hold: () => () => {},
      dispose: () => undefined,
    } as never,
  );
}

installMachine();

type Root = ReturnType<typeof createRoot>;
let root: Root | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  setMobile(true);
  await i18n.changeLanguage("en");
  installMachine();
});

async function render(node: React.ReactNode): Promise<void> {
  await act(async () => root?.unmount());
  root = createRoot(container);
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await act(async () => {
    root!.render(
      <QueryClientProvider client={qc}>
        <MachineProvider value={LOCAL}>
          <I18nextProvider i18n={i18n}>{node}</I18nextProvider>
        </MachineProvider>
      </QueryClientProvider>,
    );
  });
}

// ---------------------------------------------------------------------------
// 1. Session types (requirement 3)
// ---------------------------------------------------------------------------

test("claude managed account uses user-given label (never email) and neutral faint windows", () => {
  const model = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail() as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota() as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    NOW,
  );
  assert.ok(model);
  assert.equal(model.accountLabel, "work");
  assert.doesNotMatch(model.accountLabel, /example\.test/);
  assert.equal(model.accountSignal, undefined);
  assert.deepEqual(
    model.segments.map((s) => ({ text: s.text, signal: s.signal, tightest: s.tightest })),
    [
      { text: "5h 62%", signal: undefined, tightest: true },
      { text: "7d 81%", signal: undefined, tightest: false },
    ],
  );
});

test("claude local login matches header badge label (named local account, fallback local, and signed out)", () => {
  // Named local account entry
  const named = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({ account: undefined, claudeRoot: "local" }) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({ accountId: null }) as never,
      accountList: makeAccountList({
        accounts: [
          { id: "loc-1", provider: "claude", kind: "local", label: "my-local", usageEnabled: true, rotation: false, rest: [] },
        ],
      }) as never,
    },
    tEn,
    NOW,
  );
  assert.equal(named?.accountLabel, "my-local");
  assert.equal(named?.accountSignal, undefined);

  // Legacy local fallback
  const fallback = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({ account: undefined, claudeRoot: "local" }) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({ accountId: null }) as never,
      accountList: makeAccountList({ accounts: [] }) as never,
    },
    tEn,
    NOW,
  );
  assert.equal(fallback?.accountLabel, "local");

  // Signed-out local login
  const signedOut = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({ account: undefined, claudeRoot: "local" }) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: null,
      accountList: makeAccountList({
        accounts: [],
        local: { claude: { state: "signed_out", rest: [], isDefault: true } },
      }) as never,
    },
    tEn,
    NOW,
  );
  assert.equal(signedOut?.accountLabel, "local (not signed in)");
  assert.equal(signedOut?.accountSignal, "failed");
});

test("codex bound and local login sessions render account label and quota", () => {
  const bound = buildSafeStatusModel(
    {
      source: "codex",
      detail: makeDetail({
        summary: { ...makeDetail().summary, source: "codex" },
        account: { id: "cx-1", label: "codex-work" },
        claudeRoot: undefined,
      }) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({ source: "codex", accountId: "cx-1", gaugeWindows: [win("5h", 75, 300)] }) as never,
      accountList: makeAccountList({
        accounts: [{ id: "cx-1", provider: "codex", kind: "oauth_token", label: "codex-work", usageEnabled: true, rotation: false, rest: [] }],
      }) as never,
    },
    tEn,
    NOW,
  );
  assert.equal(bound?.accountLabel, "codex-work");
  assert.deepEqual(bound?.segments.map((s) => s.text), ["5h 75%"]);

  const local = buildSafeStatusModel(
    {
      source: "codex",
      detail: makeDetail({
        summary: { ...makeDetail().summary, source: "codex" },
        account: undefined,
        claudeRoot: undefined,
      }) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({ source: "codex", accountId: null, gaugeWindows: [win("5h", 50, 300)] }) as never,
      accountList: makeAccountList({ accounts: [] }) as never,
    },
    tEn,
    NOW,
  );
  assert.equal(local?.accountLabel, "local");
  assert.deepEqual(local?.segments.map((s) => s.text), ["5h 50%"]);
});

test("agy bound and local login sessions render server-reported window labels verbatim", () => {
  const bound = buildSafeStatusModel(
    {
      source: "agy",
      detail: makeDetail({
        summary: { ...makeDetail().summary, source: "agy" },
        account: { id: "agy-1", label: "demo" },
        claudeRoot: undefined,
      }) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({
        source: "agy",
        accountId: "agy-1",
        gaugeWindows: [win("tier-a", 66, 300), win("tier-b", 90, 10080)],
      }) as never,
      accountList: makeAccountList({
        accounts: [{ id: "agy-1", provider: "agy", kind: "native_login", label: "demo", usageEnabled: true, rotation: true, rest: [] }],
      }) as never,
    },
    tEn,
    NOW,
  );
  assert.equal(bound?.accountLabel, "demo");
  assert.deepEqual(bound?.segments.map((s) => s.text), ["tier-a 66%", "tier-b 90%"]);

  const local = buildSafeStatusModel(
    {
      source: "agy",
      detail: makeDetail({
        summary: { ...makeDetail().summary, source: "agy" },
        account: undefined,
        claudeRoot: undefined,
      }) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: null,
      accountList: makeAccountList({
        accounts: [{ id: "agy-loc", provider: "agy", kind: "local", label: "local-agy", usageEnabled: true, rotation: false, rest: [] }],
      }) as never,
    },
    tEn,
    NOW,
  );
  assert.equal(local?.accountLabel, "local-agy");
  assert.deepEqual(local?.segments, []);
});

test("third-party gateway (kind: env) account shows only the account label with zero quota segments", () => {
  const model = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({ account: { id: "env-1", label: "proxy-gw" } }) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({ accountId: "env-1", gaugeWindows: [win("5h", 50, 300)] }) as never,
      accountList: makeAccountList({
        accounts: [{ id: "env-1", provider: "claude", kind: "env", label: "proxy-gw", usageEnabled: false, rotation: false, rest: [] }],
      }) as never,
    },
    tEn,
    NOW,
  );
  assert.ok(model);
  assert.equal(model.accountLabel, "proxy-gw");
  assert.deepEqual(model.segments, []);
});

test("ACP, read-only (info.readOnly / external scope), and loading sessions return null", () => {
  const acp = buildSafeStatusModel(
    {
      source: "acp",
      detail: makeDetail({ summary: { ...makeDetail().summary, source: "acp" } }) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: null,
      accountList: makeAccountList() as never,
    },
    tEn,
    NOW,
  );
  assert.equal(acp, null);

  const otherDevice = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail() as never,
      info: { readOnly: true },
      stateIn: true,
      quota: makeQuota() as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    NOW,
  );
  assert.equal(otherDevice, null);

  const external = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({ summary: { ...makeDetail().summary, scope: "external" } }) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota() as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    NOW,
  );
  assert.equal(external, null);

  const loading = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail() as never,
      info: { readOnly: false },
      stateIn: false,
      quota: makeQuota() as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    NOW,
  );
  assert.equal(loading, null);
});

test("full Composer never renders safe-area status on read-only otherDevice or external sessions", async () => {
  // 1. otherDevice read-only banner
  installMachine({ readOnly: true });
  await render(
    <Composer
      source="claude"
      id="sess-ro-1"
      detail={makeDetail() as never}
      drafts={createDraftStore()}
      subtasks={[]}
      onQueueChanged={() => undefined}
    />,
  );
  assert.ok(container.querySelector('[data-testid="composer-read-only"]'));
  assert.equal(container.querySelector("[data-composer-safe-status]"), null);

  // 2. external session read-only banner
  installMachine({ readOnly: false });
  await render(
    <Composer
      source="claude"
      id="sess-ro-2"
      detail={makeDetail({ summary: { ...makeDetail().summary, scope: "external" } }) as never}
      drafts={createDraftStore()}
      subtasks={[]}
      onQueueChanged={() => undefined}
    />,
  );
  assert.equal(container.querySelector("[data-composer-safe-status]"), null);
});

test("offline device reuses the cached quota snapshot and stale ~ marker", () => {
  const model = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail() as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({ gaugeDoubt: "stale", gaugeWindows: [win("5h", 62, 300, { resetsAt: null })] }) as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    NOW,
  );
  assert.ok(model);
  assert.equal(model.segments[0]?.text, "5h 62%~");
  assert.equal(model.segments[0]?.signal, "warn");
});

// ---------------------------------------------------------------------------
// 2. Colors, thresholds, blocked, stale, resting, locales (requirement 2)
// ---------------------------------------------------------------------------

test("warn (<=30%) and failed (<=10%) color only the affected window and append reset time", () => {
  const warnModel = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail() as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({
        gaugeWindows: [
          win("5h", 25, 300, { resetsAt: isoAt(90 * 60_000) }),
          win("7d", 81, 10080, { resetsAt: isoAt(4 * 86_400_000) }),
        ],
      }) as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    NOW,
  );
  assert.ok(warnModel);
  assert.equal(warnModel.segments[0]?.signal, "warn");
  assert.match(warnModel.segments[0]!.text, /^5h 25% · resets /);
  assert.equal(warnModel.segments[1]?.signal, undefined);
  assert.equal(warnModel.segments[1]?.text, "7d 81%");

  const failModel = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail() as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({
        gaugeWindows: [
          win("5h", 8, 300, { resetsAt: isoAt(90 * 60_000) }),
          win("7d", 81, 10080),
        ],
      }) as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    NOW,
  );
  assert.ok(failModel);
  assert.equal(failModel.segments[0]?.signal, "failed");
  assert.match(failModel.segments[0]!.text, /^5h 8% · resets /);
  assert.equal(failModel.segments[1]?.signal, undefined);
});

test("blocked account marks tightest window with ! and failed signal, or shows blocked! with no windows", () => {
  const withWindows = buildSafeStatusModel(
    {
      source: "codex",
      detail: makeDetail({ summary: { ...makeDetail().summary, source: "codex" } }) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({
        source: "codex",
        isBlocked: true,
        gaugeWindows: [win("5h", 0, 300), win("7d", 55, 10080)],
      }) as never,
      accountList: makeAccountList({
        accounts: [{ id: "acc-1", provider: "codex", kind: "oauth_token", label: "work", usageEnabled: true, rotation: false, rest: [] }],
      }) as never,
    },
    tEn,
    NOW,
  );
  assert.ok(withWindows);
  assert.equal(withWindows.segments[0]?.signal, "failed");
  assert.match(withWindows.segments[0]!.text, /^5h 0%! · resets /);
  assert.equal(withWindows.segments[1]?.signal, undefined);
  assert.equal(withWindows.segments[1]?.text, "7d 55%");

  const emptyWindows = buildSafeStatusModel(
    {
      source: "codex",
      detail: makeDetail({ summary: { ...makeDetail().summary, source: "codex" } }) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({ source: "codex", isBlocked: true, gaugeWindows: [] }) as never,
      accountList: makeAccountList({
        accounts: [{ id: "acc-1", provider: "codex", kind: "oauth_token", label: "work", usageEnabled: true, rotation: false, rest: [] }],
      }) as never,
    },
    tEn,
    NOW,
  );
  assert.ok(emptyWindows);
  assert.equal(emptyWindows.segments[0]?.text, "blocked!");
  assert.equal(emptyWindows.segments[0]?.signal, "failed");
});

test("stale reading (~) marks warn and includes reset time when present", () => {
  const model = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail() as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({
        gaugeDoubt: "stale",
        gaugeWindows: [win("5h", 62, 300, { resetsAt: isoAt(3_600_000) })],
      }) as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    NOW,
  );
  assert.ok(model);
  assert.equal(model.segments[0]?.signal, "warn");
  assert.match(model.segments[0]!.text, /^5h 62%~ · resets /);
});

test("resting account shows existing resting and recovery text across en, zh-CN, zh-TW, ja", () => {
  const restEntry = {
    scope: "all",
    class: "session" as const,
    untilAt: isoAt(90 * 60_000),
    reason: "5h limit reached",
    observedAt: isoAt(-60_000),
    sessionId: "sess-1",
    source: "claude:result",
  };
  const accountList = makeAccountList({
    accounts: [{ id: "acc-1", provider: "claude", kind: "oauth_token", label: "work", usageEnabled: true, rotation: true, rest: [restEntry] }],
  });

  for (const [lang, expectedRest] of [
    ["en", /^resting · resumes /],
    ["zh-CN", /^休息中 · .+ 恢复$/],
    ["zh-TW", /^休息中 · .+ 恢復$/],
    ["ja", /^休止中 · .+ に復帰$/],
  ] as const) {
    const t = (key: string, vars?: Record<string, string | number>) => i18n.getFixedT(lang)(key, vars) as string;
    const model = buildSafeStatusModel(
      {
        source: "claude",
        detail: makeDetail() as never,
        info: { readOnly: false },
        stateIn: true,
        quota: makeQuota() as never,
        accountList: accountList as never,
      },
      t,
      NOW,
    );
    assert.ok(model, lang);
    assert.equal(model.segments.length, 1, lang);
    assert.equal(model.segments[0]?.signal, "warn", lang);
    assert.match(model.segments[0]!.text, expectedRest, lang);
  }
});

test("reset time translations match across zh-CN, zh-TW, and ja", () => {
  for (const [lang, expected] of [
    ["zh-CN", /^5h 8% · .+ 重置$/],
    ["zh-TW", /^5h 8% · .+ 重置$/],
    ["ja", /^5h 8% · .+ にリセット$/],
  ] as const) {
    const t = (key: string, vars?: Record<string, string | number>) => i18n.getFixedT(lang)(key, vars) as string;
    const model = buildSafeStatusModel(
      {
        source: "claude",
        detail: makeDetail() as never,
        info: { readOnly: false },
        stateIn: true,
        quota: makeQuota({ gaugeWindows: [win("5h", 8, 300, { resetsAt: isoAt(3_600_000) })] }) as never,
        accountList: makeAccountList() as never,
      },
      t,
      NOW,
    );
    assert.ok(model, lang);
    assert.match(model.segments[0]!.text, expected, lang);
  }
});

// ---------------------------------------------------------------------------
// 3. Overflow & cap (requirement 4)
// ---------------------------------------------------------------------------

test("caps at 3 windows and always keeps the tightest window even when it is 4th", () => {
  const model = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail() as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({
        gaugeWindows: [
          win("w1", 90, 300),
          win("w2", 80, 1440),
          win("w3", 70, 10080),
          win("w4", 7, 10080),
        ],
      }) as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    NOW,
  );
  assert.ok(model);
  assert.equal(model.segments.length, MAX_SAFE_STATUS_WINDOWS);
  assert.ok(model.segments.some((s) => s.text.startsWith("w4 7%") && s.tightest));
});

test("selectFittingSegmentKeys truncates account first, drops non-tightest whole items, and always keeps tightest", () => {
  const segments = [
    { key: "weekly", width: 80, tightest: false },
    { key: "extra", width: 120, tightest: false },
    { key: "5h", width: 140, tightest: true },
  ];
  // Plenty of space when account shrinks to 48px: 48 + 18+80 + 18+120 + 18+140 = 442
  assert.deepEqual(
    selectFittingSegmentKeys({ availableWidth: 450, accountWidth: 260, separatorWidth: 18, segments }),
    ["weekly", "extra", "5h"],
  );
  // 340px: drops "extra" (rightmost non-tightest), keeps "weekly" + tightest "5h" (48 + 98 + 158 = 304 <= 340)
  assert.deepEqual(
    selectFittingSegmentKeys({ availableWidth: 340, accountWidth: 260, separatorWidth: 18, segments }),
    ["weekly", "5h"],
  );
  // 220px: drops both non-tightest items, ALWAYS keeps tightest "5h"
  assert.deepEqual(
    selectFittingSegmentKeys({ availableWidth: 220, accountWidth: 260, separatorWidth: 18, segments }),
    ["5h"],
  );
});

// ---------------------------------------------------------------------------
// 4. DOM structure, accessibility, read-only, viewport gating (reqs 5, 6, 7)
// ---------------------------------------------------------------------------

test("rendered DOM has no live regions, no focusable elements, no title attributes, and reuses quotaGaugesAriaLabel", async () => {
  const model = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail() as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({
        gaugeWindows: [
          win("5h", 8, 300, { resetsAt: isoAt(3_600_000) }),
          win("7d", 81, 10080),
        ],
      }) as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    NOW,
  )!;

  await render(<ComposerSafeStatusView model={model} />);

  const rootEl = container.querySelector<HTMLElement>("[data-composer-safe-status]");
  assert.ok(rootEl);
  assert.ok(rootEl.classList.contains("safe-status"));

  // No live region or status/alert role anywhere inside
  assert.equal(rootEl.querySelector('[role="status"], [role="alert"], [aria-live]'), null);
  assert.equal(rootEl.getAttribute("role"), null);
  assert.equal(rootEl.getAttribute("aria-live"), null);

  // No focusable elements or tooltips
  assert.equal(rootEl.querySelector("button, a, input, select, textarea, [tabindex], [title]"), null);
  assert.equal(rootEl.getAttribute("title"), null);

  // Signal attribute only on alerted segment, not on healthy segment
  const segs = [...rootEl.querySelectorAll<HTMLElement>("[data-safe-status-segment]")];
  assert.equal(segs.length, 2);
  assert.equal(segs[0]?.getAttribute("data-signal"), "failed");
  assert.equal(segs[1]?.getAttribute("data-signal"), null);

  // Screen-reader text reuses quotaGaugesAriaLabel wording
  const srText = rootEl.querySelector("[data-safe-status-sr]")?.textContent ?? "";
  assert.equal(srText, buildSafeStatusAriaLabel(model, model.segments, tEn));
  assert.match(srText, /account work/);
  assert.match(srText, /subscription quota: 5h: 8% left, 7d: 81% left/);
});

test("ComposerSafeStatus mounts only on mobile viewport (<768px) and stays absent on desktop", async () => {
  const snapshot = {
    source: "claude" as const,
    info: { key: LOCAL, name: "Test", state: "online" as const, since: 0, canManage: true, live: "live" as const },
    detail: makeDetail(),
    checklist: null,
    quota: makeQuota(),
    loading: false,
    stateIn: true,
  };

  setMobile(false);
  await render(<ComposerSafeStatus snapshot={snapshot as never} />);
  assert.equal(container.querySelector("[data-composer-safe-status]"), null);

  setMobile(true);
  await render(<ComposerSafeStatus snapshot={snapshot as never} />);
  assert.ok(container.querySelector("[data-composer-safe-status]"));
});

test("SessionTrayStateProvider mounts ComposerSafeStatus on mobile without extra quota/account fetches", async () => {
  let quotaHits = 0;
  let accountHits = 0;
  registry.openMachine(
    LOCAL,
    {
      tunneled: false,
      fetch: async (input: RequestInfo | URL) => {
        const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
        const path = new URL(url, "http://device.test").pathname;
        if (path === "/api/stats/quota") {
          quotaHits += 1;
          return Response.json({
            accounts: [
              {
                id: "acc-1",
                provider: "claude",
                kind: "oauth_token",
                label: "work",
                usageEnabled: true,
                updatedAt: isoAt(-60_000),
                source: "session",
                windows: [win("5h", 62, 300), win("7d", 81, 10080)],
              },
            ],
            claude: null,
            codex: null,
          });
        }
        if (path === "/api/accounts") {
          accountHits += 1;
          return Response.json(makeAccountList());
        }
        if (path === "/api/accounts/start") return Response.json({ methods: [] });
        if (path.endsWith("/checklist")) return Response.json(null);
        return new Response(null, { status: 404 });
      },
      socketUrl: async (p: string) => p,
      openSocket: () => {
        throw new Error("no socket in unit test");
      },
    } as never,
    {
      info: constantStore({ key: LOCAL, name: "Test", state: "online", since: 0, canManage: true, live: "live" }),
      ensureLive: () => undefined,
      hold: () => () => {},
      dispose: () => undefined,
    } as never,
  );

  setMobile(true);
  await render(
    <SessionTrayStateProvider source="claude" id="sess-1" detail={makeDetail() as never} toolTick={0} stateIn>
      <div />
    </SessionTrayStateProvider>,
  );
  await act(async () => void (await new Promise((r) => setTimeout(r, 30))));

  assert.equal(quotaHits, 1, "reuses the single quota query from SessionTrayStateProvider");
  assert.equal(accountHits, 1, "reuses the cached accounts query");
  const visual = container.querySelector("[data-safe-status-visual]")?.textContent ?? "";
  assert.match(visual, /work/);
  assert.match(visual, /5h 62%/);
  assert.match(visual, /7d 81%/);
});
