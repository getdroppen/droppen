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
  SAFE_STATUS_TICK_MS,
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

const isoAt = (deltaMs: number, baseMs: number = Date.now()) => new Date(baseMs + deltaMs).toISOString();

function win(
  label: string,
  remainingPercent: number,
  windowMinutes = 300,
  opts: { resetsAt?: string | null; updatedAt?: string | null; baseMs?: number } = {},
) {
  const baseMs = opts.baseMs ?? Date.now();
  return {
    label,
    windowMinutes,
    usedPercent: Math.max(0, Math.min(100, 100 - remainingPercent)),
    remainingPercent,
    resetsAt: opts.resetsAt === undefined ? isoAt(2 * 3_600_000, baseMs) : opts.resetsAt,
    updatedAt: opts.updatedAt ?? undefined,
  };
}

function makeQuota(overrides: Record<string, unknown> = {}, baseMs: number = Date.now()) {
  const gaugeWindows = (overrides.gaugeWindows as ReturnType<typeof win>[] | undefined) ?? [
    win("5h", 62, 300, { baseMs }),
    win("7d", 81, 10080, { baseMs }),
  ];
  const source = (overrides.source as "claude" | "codex" | "agy" | undefined) ?? "claude";
  const accountId = overrides.accountId === undefined ? "acc-1" : (overrides.accountId as string | null);
  return {
    source,
    accountId,
    accounts: [],
    active: {
      id: accountId ?? "loc-1",
      provider: source,
      kind: accountId ? ("oauth_token" as const) : ("local" as const),
      label: "work",
      usageEnabled: true,
      updatedAt: isoAt(-60_000, baseMs),
      source: "session" as const,
      windows: gaugeWindows,
    },
    legacyCodex: null,
    legacyLocal: null,
    gaugeWindows,
    isBlocked: false,
    gaugeDoubt: null,
    ...overrides,
  };
}

function makeDetail(overrides: Record<string, unknown> = {}, baseMs: number = Date.now()) {
  return {
    summary: {
      id: "sess-1",
      source: "claude" as const,
      title: "Test",
      cwd: "/tmp/work",
      scope: "owned" as const,
      activity: "idle" as const,
      status: "idle" as const,
      updatedAt: isoAt(-60_000, baseMs),
      sizeBytes: 100,
    },
    account: { id: "acc-1", label: "work" },
    claudeRoot: "managed" as const,
    cliChoice: { model: "model-alpha", effort: "high", permission: "auto", at: isoAt(-60_000, baseMs) },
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

async function render(node: React.ReactNode, qc?: InstanceType<typeof QueryClient>): Promise<void> {
  await act(async () => root?.unmount());
  root = createRoot(container);
  const client = qc ?? new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await act(async () => {
    root!.render(
      <QueryClientProvider client={client}>
        <MachineProvider value={LOCAL}>
          <I18nextProvider i18n={i18n}>{node}</I18nextProvider>
        </MachineProvider>
      </QueryClientProvider>,
    );
  });
}

// ---------------------------------------------------------------------------
// 1. Session types
// ---------------------------------------------------------------------------

test("claude managed account uses user-given label (never email) and neutral faint windows", () => {
  const now = Date.now();
  const model = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({}, now) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({}, now) as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    now,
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
  const now = Date.now();
  const named = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({ account: undefined, claudeRoot: "local" }, now) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({ accountId: null }, now) as never,
      accountList: makeAccountList({
        accounts: [
          { id: "loc-1", provider: "claude", kind: "local", label: "my-local", usageEnabled: true, rotation: false, rest: [] },
        ],
      }) as never,
    },
    tEn,
    now,
  );
  assert.equal(named?.accountLabel, "my-local");
  assert.equal(named?.accountSignal, undefined);

  const fallback = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({ account: undefined, claudeRoot: "local" }, now) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({ accountId: null }, now) as never,
      accountList: makeAccountList({ accounts: [] }) as never,
    },
    tEn,
    now,
  );
  assert.equal(fallback?.accountLabel, "local");

  const signedOut = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({ account: undefined, claudeRoot: "local" }, now) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: null,
      accountList: makeAccountList({
        accounts: [],
        local: { claude: { state: "signed_out", rest: [], isDefault: true } },
      }) as never,
    },
    tEn,
    now,
  );
  assert.equal(signedOut?.accountLabel, "local (not signed in)");
  assert.equal(signedOut?.accountSignal, "failed");
});

test("codex bound and local login sessions render account label and quota", () => {
  const now = Date.now();
  const bound = buildSafeStatusModel(
    {
      source: "codex",
      detail: makeDetail(
        {
          summary: { ...makeDetail({}, now).summary, source: "codex" },
          account: { id: "cx-1", label: "codex-work" },
          claudeRoot: undefined,
        },
        now,
      ) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({ source: "codex", accountId: "cx-1", gaugeWindows: [win("5h", 75, 300, { baseMs: now })] }, now) as never,
      accountList: makeAccountList({
        accounts: [{ id: "cx-1", provider: "codex", kind: "oauth_token", label: "codex-work", usageEnabled: true, rotation: false, rest: [] }],
      }) as never,
    },
    tEn,
    now,
  );
  assert.equal(bound?.accountLabel, "codex-work");
  assert.deepEqual(bound?.segments.map((s) => s.text), ["5h 75%"]);

  const local = buildSafeStatusModel(
    {
      source: "codex",
      detail: makeDetail(
        {
          summary: { ...makeDetail({}, now).summary, source: "codex" },
          account: undefined,
          claudeRoot: undefined,
        },
        now,
      ) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({ source: "codex", accountId: null, gaugeWindows: [win("5h", 50, 300, { baseMs: now })] }, now) as never,
      accountList: makeAccountList({ accounts: [] }) as never,
    },
    tEn,
    now,
  );
  assert.equal(local?.accountLabel, "local");
  assert.deepEqual(local?.segments.map((s) => s.text), ["5h 50%"]);
});

test("agy bound and local login sessions render server-reported window labels verbatim", () => {
  const now = Date.now();
  const bound = buildSafeStatusModel(
    {
      source: "agy",
      detail: makeDetail(
        {
          summary: { ...makeDetail({}, now).summary, source: "agy" },
          account: { id: "agy-1", label: "demo" },
          claudeRoot: undefined,
        },
        now,
      ) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota(
        {
          source: "agy",
          accountId: "agy-1",
          gaugeWindows: [win("tier-a", 66, 300, { baseMs: now }), win("tier-b", 90, 10080, { baseMs: now })],
        },
        now,
      ) as never,
      accountList: makeAccountList({
        accounts: [{ id: "agy-1", provider: "agy", kind: "native_login", label: "demo", usageEnabled: true, rotation: true, rest: [] }],
      }) as never,
    },
    tEn,
    now,
  );
  assert.equal(bound?.accountLabel, "demo");
  assert.deepEqual(bound?.segments.map((s) => s.text), ["tier-a 66%", "tier-b 90%"]);

  const local = buildSafeStatusModel(
    {
      source: "agy",
      detail: makeDetail(
        {
          summary: { ...makeDetail({}, now).summary, source: "agy" },
          account: undefined,
          claudeRoot: undefined,
        },
        now,
      ) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: null,
      accountList: makeAccountList({
        accounts: [{ id: "agy-loc", provider: "agy", kind: "local", label: "local-agy", usageEnabled: true, rotation: false, rest: [] }],
      }) as never,
    },
    tEn,
    now,
  );
  assert.equal(local?.accountLabel, "local-agy");
  assert.deepEqual(local?.segments, []);
});

test("third-party gateway (kind: env) account shows only the account label with zero quota segments", () => {
  const now = Date.now();
  const model = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({ account: { id: "env-1", label: "proxy-gw" } }, now) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({ accountId: "env-1", gaugeWindows: [win("5h", 50, 300, { baseMs: now })] }, now) as never,
      accountList: makeAccountList({
        accounts: [{ id: "env-1", provider: "claude", kind: "env", label: "proxy-gw", usageEnabled: false, rotation: false, rest: [] }],
      }) as never,
    },
    tEn,
    now,
  );
  assert.ok(model);
  assert.equal(model.accountLabel, "proxy-gw");
  assert.deepEqual(model.segments, []);
});

test("ACP, read-only (info.readOnly / external scope), and loading sessions return null", () => {
  const now = Date.now();
  const acp = buildSafeStatusModel(
    {
      source: "acp",
      detail: makeDetail({ summary: { ...makeDetail({}, now).summary, source: "acp" } }, now) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: null,
      accountList: makeAccountList() as never,
    },
    tEn,
    now,
  );
  assert.equal(acp, null);

  const otherDevice = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({}, now) as never,
      info: { readOnly: true },
      stateIn: true,
      quota: makeQuota({}, now) as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    now,
  );
  assert.equal(otherDevice, null);

  const external = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({ summary: { ...makeDetail({}, now).summary, scope: "external" } }, now) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({}, now) as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    now,
  );
  assert.equal(external, null);

  const loading = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({}, now) as never,
      info: { readOnly: false },
      stateIn: false,
      quota: makeQuota({}, now) as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    now,
  );
  assert.equal(loading, null);
});

test("full Composer never renders safe-area status on read-only otherDevice or external sessions", async () => {
  const now = Date.now();
  installMachine({ readOnly: true });
  await render(
    <Composer
      source="claude"
      id="sess-ro-1"
      detail={makeDetail({}, now) as never}
      drafts={createDraftStore()}
      subtasks={[]}
      onQueueChanged={() => undefined}
    />,
  );
  assert.ok(container.querySelector('[data-testid="composer-read-only"]'));
  assert.equal(container.querySelector("[data-composer-safe-status]"), null);

  installMachine({ readOnly: false });
  await render(
    <Composer
      source="claude"
      id="sess-ro-2"
      detail={makeDetail({ summary: { ...makeDetail({}, now).summary, scope: "external" } }, now) as never}
      drafts={createDraftStore()}
      subtasks={[]}
      onQueueChanged={() => undefined}
    />,
  );
  assert.equal(container.querySelector("[data-composer-safe-status]"), null);
});

test("offline device reuses cached quota snapshot with ~ in neutral faint and no reset time when healthy", () => {
  const now = Date.now();
  const model = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({}, now) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota(
        {
          active: {
            id: "acc-1",
            provider: "claude" as const,
            kind: "oauth_token" as const,
            label: "work",
            usageEnabled: true,
            updatedAt: isoAt(-35 * 60_000, now),
            source: "session" as const,
            windows: [win("5h", 62, 300, { resetsAt: isoAt(3_600_000, now), baseMs: now })],
          },
          gaugeWindows: [win("5h", 62, 300, { resetsAt: isoAt(3_600_000, now), baseMs: now })],
        },
        now,
      ) as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    now,
  );
  assert.ok(model);
  assert.equal(model.segments.length, 1);
  assert.equal(model.segments[0]?.text, "5h 62%~");
  assert.equal(model.segments[0]?.signal, undefined);
});

// ---------------------------------------------------------------------------
// 2. Colors, thresholds, blocked, stale, resting, locales, ordering
// ---------------------------------------------------------------------------

test("warn (<=30%) and failed (<=10%) color only the affected window and emit reset time as a separate item", () => {
  const now = Date.now();
  const warnModel = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({}, now) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota(
        {
          gaugeWindows: [
            win("5h", 25, 300, { resetsAt: isoAt(90 * 60_000, now), baseMs: now }),
            win("7d", 81, 10080, { resetsAt: isoAt(4 * 86_400_000, now), baseMs: now }),
          ],
        },
        now,
      ) as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    now,
  );
  assert.ok(warnModel);
  assert.equal(warnModel.segments.length, 3);
  assert.equal(warnModel.segments[0]?.text, "5h 25%");
  assert.equal(warnModel.segments[0]?.signal, "warn");
  assert.equal(warnModel.segments[0]?.tightest, true);
  assert.match(warnModel.segments[1]!.text, /^resets /);
  assert.equal(warnModel.segments[1]?.signal, "warn");
  assert.equal(warnModel.segments[1]?.isReset, true);
  assert.equal(warnModel.segments[2]?.text, "7d 81%");
  assert.equal(warnModel.segments[2]?.signal, undefined);

  const failModel = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({}, now) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota(
        {
          gaugeWindows: [
            win("5h", 8, 300, { resetsAt: isoAt(90 * 60_000, now), baseMs: now }),
            win("7d", 81, 10080, { baseMs: now }),
          ],
        },
        now,
      ) as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    now,
  );
  assert.ok(failModel);
  assert.equal(failModel.segments.length, 3);
  assert.equal(failModel.segments[0]?.text, "5h 8%");
  assert.equal(failModel.segments[0]?.signal, "failed");
  assert.match(failModel.segments[1]!.text, /^resets /);
  assert.equal(failModel.segments[1]?.signal, "failed");
  assert.equal(failModel.segments[1]?.isReset, true);
  assert.equal(failModel.segments[2]?.text, "7d 81%");
  assert.equal(failModel.segments[2]?.signal, undefined);
});

test("blocked account marks tightest window with ! and failed signal + reset item, or shows blocked! with no windows", () => {
  const now = Date.now();
  const withWindows = buildSafeStatusModel(
    {
      source: "codex",
      detail: makeDetail({ summary: { ...makeDetail({}, now).summary, source: "codex" } }, now) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota(
        {
          source: "codex",
          isBlocked: true,
          gaugeWindows: [win("5h", 0, 300, { baseMs: now }), win("7d", 55, 10080, { baseMs: now })],
        },
        now,
      ) as never,
      accountList: makeAccountList({
        accounts: [{ id: "acc-1", provider: "codex", kind: "oauth_token", label: "work", usageEnabled: true, rotation: false, rest: [] }],
      }) as never,
    },
    tEn,
    now,
  );
  assert.ok(withWindows);
  assert.equal(withWindows.segments[0]?.text, "5h 0%!");
  assert.equal(withWindows.segments[0]?.signal, "failed");
  assert.equal(withWindows.segments[1]?.isReset, true);
  assert.equal(withWindows.segments[1]?.signal, "failed");
  assert.equal(withWindows.segments[2]?.text, "7d 55%");
  assert.equal(withWindows.segments[2]?.signal, undefined);

  const emptyWindows = buildSafeStatusModel(
    {
      source: "codex",
      detail: makeDetail({ summary: { ...makeDetail({}, now).summary, source: "codex" } }, now) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota({ source: "codex", isBlocked: true, gaugeWindows: [] }, now) as never,
      accountList: makeAccountList({
        accounts: [{ id: "acc-1", provider: "codex", kind: "oauth_token", label: "work", usageEnabled: true, rotation: false, rest: [] }],
      }) as never,
    },
    tEn,
    now,
  );
  assert.ok(emptyWindows);
  assert.equal(emptyWindows.segments[0]?.text, "blocked!");
  assert.equal(emptyWindows.segments[0]?.signal, "failed");
});

test("stale reading (~) stays faint with no reset time when healthy, and colors only when also low", () => {
  const now = Date.now();
  const staleHealthy = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({}, now) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota(
        {
          active: {
            id: "acc-1",
            provider: "claude" as const,
            kind: "oauth_token" as const,
            label: "work",
            usageEnabled: true,
            updatedAt: isoAt(-35 * 60_000, now),
            source: "session" as const,
            windows: [
              win("5h", 62, 300, { resetsAt: isoAt(3_600_000, now), baseMs: now }),
              win("7d", 81, 10080, { resetsAt: isoAt(72 * 3_600_000, now), baseMs: now }),
            ],
          },
          gaugeWindows: [
            win("5h", 62, 300, { resetsAt: isoAt(3_600_000, now), baseMs: now }),
            win("7d", 81, 10080, { resetsAt: isoAt(72 * 3_600_000, now), baseMs: now }),
          ],
        },
        now,
      ) as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    now,
  );
  assert.ok(staleHealthy);
  assert.deepEqual(
    staleHealthy.segments.map((s) => ({ text: s.text, signal: s.signal, isReset: s.isReset })),
    [
      { text: "5h 62%~", signal: undefined, isReset: undefined },
      { text: "7d 81%~", signal: undefined, isReset: undefined },
    ],
  );

  const staleLow = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({}, now) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota(
        {
          active: {
            id: "acc-1",
            provider: "claude" as const,
            kind: "oauth_token" as const,
            label: "work",
            usageEnabled: true,
            updatedAt: isoAt(-35 * 60_000, now),
            source: "session" as const,
            windows: [
              win("5h", 18, 300, { resetsAt: isoAt(3_600_000, now), baseMs: now }),
              win("7d", 81, 10080, { baseMs: now }),
            ],
          },
          gaugeWindows: [
            win("5h", 18, 300, { resetsAt: isoAt(3_600_000, now), baseMs: now }),
            win("7d", 81, 10080, { baseMs: now }),
          ],
        },
        now,
      ) as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    now,
  );
  assert.ok(staleLow);
  assert.equal(staleLow.segments[0]?.text, "5h 18%~");
  assert.equal(staleLow.segments[0]?.signal, "warn");
  assert.equal(staleLow.segments[1]?.isReset, true);
  assert.equal(staleLow.segments[1]?.signal, "warn");
  assert.equal(staleLow.segments[2]?.text, "7d 81%~");
  assert.equal(staleLow.segments[2]?.signal, undefined);
});

test("resting account shows existing resting and recovery text across en, zh-CN, zh-TW, ja", () => {
  const now = Date.now();
  const restEntry = {
    scope: "all",
    class: "session" as const,
    untilAt: isoAt(90 * 60_000, now),
    reason: "5h limit reached",
    observedAt: isoAt(-60_000, now),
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
        detail: makeDetail({}, now) as never,
        info: { readOnly: false },
        stateIn: true,
        quota: makeQuota({}, now) as never,
        accountList: accountList as never,
      },
      t,
      now,
    );
    assert.ok(model, lang);
    assert.equal(model.segments.length, 1, lang);
    assert.equal(model.segments[0]?.signal, "warn", lang);
    assert.match(model.segments[0]!.text, expectedRest, lang);
  }
});

test("reset time translations match across zh-CN, zh-TW, and ja", () => {
  const now = Date.now();
  for (const [lang, expected] of [
    ["zh-CN", /^.+ 重置$/],
    ["zh-TW", /^.+ 重置$/],
    ["ja", /^.+ にリセット$/],
  ] as const) {
    const t = (key: string, vars?: Record<string, string | number>) => i18n.getFixedT(lang)(key, vars) as string;
    const model = buildSafeStatusModel(
      {
        source: "claude",
        detail: makeDetail({}, now) as never,
        info: { readOnly: false },
        stateIn: true,
        quota: makeQuota({ gaugeWindows: [win("5h", 8, 300, { resetsAt: isoAt(3_600_000, now), baseMs: now })] }, now) as never,
        accountList: makeAccountList() as never,
      },
      t,
      now,
    );
    assert.ok(model, lang);
    assert.equal(model.segments[0]?.text, "5h 8%", lang);
    assert.match(model.segments[1]!.text, expected, lang);
  }
});

// ---------------------------------------------------------------------------
// 3. Tightest-first ordering & 3-window cap
// ---------------------------------------------------------------------------

test("orders tightest window first (followed by its reset item), preserves original order for rest, and caps at 3 windows", () => {
  const now = Date.now();
  const model = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({}, now) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota(
        {
          gaugeWindows: [
            win("w1", 90, 300, { baseMs: now }),
            win("w2", 80, 1440, { baseMs: now }),
            win("w3", 70, 10080, { baseMs: now }),
            win("w4", 7, 10080, { resetsAt: isoAt(50 * 3_600_000, now), baseMs: now }),
          ],
        },
        now,
      ) as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    now,
  );
  assert.ok(model);
  assert.equal(model.windows.length, MAX_SAFE_STATUS_WINDOWS);
  assert.deepEqual(
    model.windows.map((w) => w.label),
    ["w4", "w1", "w2"],
  );
  assert.equal(model.segments[0]?.text, "w4 7%");
  assert.equal(model.segments[0]?.tightest, true);
  assert.equal(model.segments[0]?.signal, "failed");
  assert.equal(model.segments[1]?.isReset, true);
  assert.equal(model.segments[1]?.signal, "failed");
  assert.equal(model.segments[2]?.text, "w1 90%");
  assert.equal(model.segments[3]?.text, "w2 80%");
});

// ---------------------------------------------------------------------------
// 4. DOM structure, accessibility, read-only, viewport gating, live tick
// ---------------------------------------------------------------------------

test("rendered DOM uses CSS flex-wrap clipping, has no live regions/focusables/titles, and reads reset time for alerted windows", async () => {
  const now = Date.now();
  const model = buildSafeStatusModel(
    {
      source: "claude",
      detail: makeDetail({}, now) as never,
      info: { readOnly: false },
      stateIn: true,
      quota: makeQuota(
        {
          gaugeWindows: [
            win("7d", 81, 10080, { baseMs: now }),
            win("5h", 8, 300, { resetsAt: isoAt(3_600_000, now), baseMs: now }),
          ],
        },
        now,
      ) as never,
      accountList: makeAccountList() as never,
    },
    tEn,
    now,
  )!;

  await render(<ComposerSafeStatusView model={model} now={now} />);

  const rootEl = container.querySelector<HTMLElement>("[data-composer-safe-status]");
  assert.ok(rootEl);
  assert.ok(rootEl.classList.contains("safe-status"));

  const lineEl = rootEl.querySelector<HTMLElement>("[data-safe-status-line]");
  assert.ok(lineEl);
  assert.match(lineEl.className, /\bflex-wrap\b/);
  assert.match(lineEl.className, /\boverflow-hidden\b/);
  assert.match(lineEl.className, /\bh-4\b/);

  // No live region or status/alert role anywhere inside
  assert.equal(rootEl.querySelector('[role="status"], [role="alert"], [aria-live]'), null);
  assert.equal(rootEl.getAttribute("role"), null);
  assert.equal(rootEl.getAttribute("aria-live"), null);

  // No focusable elements or tooltips
  assert.equal(rootEl.querySelector("button, a, input, select, textarea, [tabindex], [title]"), null);
  assert.equal(rootEl.getAttribute("title"), null);

  // Tightest window first, then its separate reset item, then healthy 7d
  const segs = [...rootEl.querySelectorAll<HTMLElement>("[data-safe-status-segment]")];
  assert.equal(segs.length, 3);
  assert.equal(segs[0]?.getAttribute("data-signal"), "failed");
  assert.equal(segs[0]?.hasAttribute("data-safe-status-tightest"), true);
  assert.equal(segs[0]?.textContent, " · 5h 8%");
  assert.equal(segs[1]?.getAttribute("data-signal"), "failed");
  assert.equal(segs[1]?.hasAttribute("data-safe-status-reset"), true);
  assert.match(segs[1]!.textContent ?? "", /^ · resets /);
  assert.equal(segs[2]?.getAttribute("data-signal"), null);
  assert.equal(segs[2]?.textContent, " · 7d 81%");

  // Screen-reader text announces reset time after the alerted window and keeps healthy window concise
  const srText = rootEl.querySelector("[data-safe-status-sr]")?.textContent ?? "";
  assert.equal(srText, buildSafeStatusAriaLabel(model, tEn, now));
  assert.match(srText, /^account work, subscription quota: 5h: 8% left, resets .+, 7d: 81% left$/);
});

test("unbound managed session reads 'no account' directly in all 4 locales without wrapping 'account ...'", () => {
  const now = Date.now();
  for (const [lang, expected] of [
    ["en", "no account"],
    ["zh-CN", "无账号"],
    ["zh-TW", "無帳號"],
    ["ja", "アカウントなし"],
  ] as const) {
    const t = (key: string, vars?: Record<string, string | number>) => i18n.getFixedT(lang)(key, vars) as string;
    const model = buildSafeStatusModel(
      {
        source: "claude",
        detail: makeDetail({ account: undefined, claudeRoot: "managed" }, now) as never,
        info: { readOnly: false },
        stateIn: true,
        quota: makeQuota({}, now) as never,
        accountList: makeAccountList() as never,
      },
      t,
      now,
    );
    assert.ok(model, lang);
    assert.equal(buildSafeStatusAriaLabel(model, t, now), expected, lang);
  }
});

test("shared ticker automatically clears expired rests, removes past-reset windows, and marks aged readings stale while idle", async (t) => {
  const startMs = Date.now();
  t.mock.timers.enable({ apis: ["Date", "setInterval"], now: startMs });

  const accountList = makeAccountList({
    accounts: [
      {
        id: "acc-1",
        provider: "claude",
        kind: "oauth_token",
        label: "work",
        usageEnabled: true,
        rotation: true,
        rest: [
          {
            scope: "all",
            class: "session",
            untilAt: isoAt(20_000, startMs),
            reason: "5h limit reached",
            observedAt: isoAt(-60_000, startMs),
            sessionId: "sess-1",
            source: "claude:result",
          },
        ],
      },
    ],
  });

  const activeQuota = {
    id: "acc-1",
    provider: "claude" as const,
    kind: "oauth_token" as const,
    label: "work",
    usageEnabled: true,
    updatedAt: isoAt(-9.5 * 60_000, startMs),
    source: "session" as const,
    windows: [
      win("5h", 8, 300, { resetsAt: isoAt(50_000, startMs), updatedAt: isoAt(-9.5 * 60_000, startMs), baseMs: startMs }),
      win("7d", 81, 10080, { resetsAt: isoAt(72 * 3_600_000, startMs), updatedAt: isoAt(-9.5 * 60_000, startMs), baseMs: startMs }),
    ],
  };

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  qc.setQueryData(["m", LOCAL, "accounts"], accountList);

  const snapshot = {
    source: "claude" as const,
    info: { key: LOCAL, name: "Test", state: "online" as const, since: 0, canManage: true, live: "live" as const },
    detail: makeDetail({}, startMs),
    checklist: null,
    quota: makeQuota(
      {
        active: activeQuota,
        gaugeWindows: activeQuota.windows,
        gaugeDoubt: null,
      },
      startMs,
    ),
    loading: false,
    stateIn: true,
  };

  await render(<ComposerSafeStatus snapshot={snapshot as never} />, qc);

  // T=0s: account is resting (expires at +20s)
  const initial = container.querySelector("[data-safe-status-line]")?.textContent ?? "";
  assert.match(initial, /resting/);

  // T=+30s: rest expired -> disappears; 5h still active (resets at +50s); reading crossed 10m -> `~` appears automatically
  await act(async () => {
    t.mock.timers.tick(SAFE_STATUS_TICK_MS);
  });
  const afterRest = container.querySelector("[data-safe-status-line]")?.textContent ?? "";
  assert.doesNotMatch(afterRest, /resting/);
  assert.match(afterRest, /5h 8%~/);
  assert.match(afterRest, /7d 81%~/);

  // T=+60s: 5h window reset passed -> 5h disappears on its own, leaving only 7d 81%~
  await act(async () => {
    t.mock.timers.tick(SAFE_STATUS_TICK_MS);
  });
  const afterReset = container.querySelector("[data-safe-status-line]")?.textContent ?? "";
  assert.doesNotMatch(afterReset, /5h 8%/);
  assert.match(afterReset, /7d 81%~/);
});

test("reading-only updatedAt (windows without updatedAt) gains ~ and screen-reader stale label after crossing stale threshold on tick", async (t) => {
  const startMs = Date.now();
  t.mock.timers.enable({ apis: ["Date", "setInterval"], now: startMs });
  await i18n.changeLanguage("zh-CN");

  const windows = [
    win("5h", 62, 300, { resetsAt: isoAt(3_600_000, startMs), baseMs: startMs }),
    win("7d", 81, 10080, { resetsAt: isoAt(72 * 3_600_000, startMs), baseMs: startMs }),
  ];
  assert.equal(windows[0]?.updatedAt, undefined);
  assert.equal(windows[1]?.updatedAt, undefined);

  const activeQuota = {
    id: "acc-1",
    provider: "claude" as const,
    kind: "oauth_token" as const,
    label: "work",
    usageEnabled: true,
    updatedAt: isoAt(-9.5 * 60_000, startMs),
    source: "session" as const,
    windows,
  };

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  qc.setQueryData(["m", LOCAL, "accounts"], makeAccountList());

  const snapshot = {
    source: "claude" as const,
    info: { key: LOCAL, name: "Test", state: "online" as const, since: 0, canManage: true, live: "live" as const },
    detail: makeDetail({}, startMs),
    checklist: null,
    quota: makeQuota(
      {
        active: activeQuota,
        gaugeWindows: windows,
        gaugeDoubt: null,
      },
      startMs,
    ),
    loading: false,
    stateIn: true,
  };

  await render(<ComposerSafeStatus snapshot={snapshot as never} />, qc);

  // T=0s (9.5m old, fresh): no `~`, no "数据较旧" in SR text
  const beforeSegs = [...container.querySelectorAll<HTMLElement>("[data-safe-status-segment]")];
  assert.deepEqual(
    beforeSegs.map((el) => el.textContent),
    [" · 5h 62%", " · 7d 81%"],
  );
  const beforeSr = container.querySelector("[data-safe-status-sr]")?.textContent ?? "";
  assert.doesNotMatch(beforeSr, /数据较旧/);

  // T=+30s (10m old, stale): `~` appears on screen (neutral faint) and SR announces "数据较旧" despite frozen gaugeDoubt: null
  await act(async () => {
    t.mock.timers.tick(SAFE_STATUS_TICK_MS);
  });
  const afterSegs = [...container.querySelectorAll<HTMLElement>("[data-safe-status-segment]")];
  assert.deepEqual(
    afterSegs.map((el) => ({ text: el.textContent, signal: el.getAttribute("data-signal") })),
    [
      { text: " · 5h 62%~", signal: null },
      { text: " · 7d 81%~", signal: null },
    ],
  );
  const afterSr = container.querySelector("[data-safe-status-sr]")?.textContent ?? "";
  assert.match(afterSr, /数据较旧/);
});

test("ComposerSafeStatus mounts only on mobile viewport (<768px) and stays absent on desktop", async () => {
  const now = Date.now();
  const snapshot = {
    source: "claude" as const,
    info: { key: LOCAL, name: "Test", state: "online" as const, since: 0, canManage: true, live: "live" as const },
    detail: makeDetail({}, now),
    checklist: null,
    quota: makeQuota({}, now),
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
  const now = Date.now();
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
                updatedAt: isoAt(-60_000, now),
                source: "session",
                windows: [win("5h", 62, 300, { baseMs: now }), win("7d", 81, 10080, { baseMs: now })],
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
    <SessionTrayStateProvider source="claude" id="sess-1" detail={makeDetail({}, now) as never} toolTick={0} stateIn>
      <div />
    </SessionTrayStateProvider>,
  );
  await act(async () => void (await new Promise((r) => setTimeout(r, 30))));

  assert.equal(quotaHits, 1, "reuses the single quota query from SessionTrayStateProvider");
  assert.equal(accountHits, 1, "reuses the cached accounts query");
  const line = container.querySelector("[data-safe-status-line]")?.textContent ?? "";
  assert.match(line, /work/);
  assert.match(line, /5h 62%/);
  assert.match(line, /7d 81%/);
});
