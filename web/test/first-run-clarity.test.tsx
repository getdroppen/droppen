// Tests for first-run clarity across mobile DOM order + focus preservation,
// mobile-only plan strips + throttled check, upfront encrypted-copy & local-
// password notes, account deletion wording aligned with /privacy, Claude
// fallback gateway default model + stateless warning suppression, singular/
// plural phrasing, and localized permission approval cards & session headers.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { I18nextProvider } from "react-i18next";
import { renderToStaticMarkup } from "react-dom/server";
import { JsonFakeSocket as FakeSocket } from "./fake-socket.js";
import { propsOf, until } from "./live-dom.js";
import { bootLiveTest, flush, noopSocket } from "./live-harness.js";

const { container, first, openLocalMachine, mountTree, LOCAL, router, createRoot, QueryClient, QueryClientProvider, MachineProvider } = await bootLiveTest({
  act: true,
  resizeObserver: true,
  queryBody: true,
});
window.HTMLElement.prototype.scrollTo ??= () => undefined;

const { default: i18n } = await import("./i18n-all.js");
const { DevicesPanel } = await import("../src/features/cloud/devices.js");
const { GenesisScreen } = await import("../src/features/cloud/cloud-app.js");
const { FirstHostCard } = await import("../src/features/cloud/first-host.js");
const { AddComputer, CodeRoundView } = await import("../src/features/cloud/add-computer.js");
const { PlanStrips, limitText, CopyWindowLine } = await import("../src/features/cloud/plan.js");
const { deletionPoints } = await import("../src/features/cloud/account-settings.js");
const { setHubShell } = await import("../src/features/machines/shells.js");
const { setCurrentShell } = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { meStore } = await import("../src/lib/hub/me.js");
const { NewSessionView } = await import("../src/features/sessions/new-session-view.js");
const { ScheduleEditor } = await import("../src/features/schedule/editor/schedule-editor.js");
const { newForm } = await import("../src/features/schedule/editor/editor-model.js");
const { Composer } = await import("../src/features/sessions/composer.js");
const { createDraftStore } = await import("../src/features/sessions/stream-draft.js");
const { SessionDetail } = await import("../src/features/sessions/session-detail.js");
const { GlobalFeedProvider } = await import("../src/app/global-feed.js");
const { MODEL_FALLBACK } = await import("../src/features/sessions/composer-controls.js");
const { PermissionCardView } = await import("../src/features/sessions/permission-card.js");
const {
  alwaysAllowNote,
  permissionOptionLabel,
  permissionReasonText,
  selectedOptionName,
} = await import("../src/features/sessions/session-permissions.js");
const { ActivityChipView, StateCountChip, UnreadPill } = await import("../src/features/sessions/attention-badges.js");
const { SectionSignals } = await import("../src/features/settings/section-signals.js");
const { AcpTabView } = await import("../src/features/settings/agents/acp-tab.js");
const { formatClockSkewSpan } = await import("../src/lib/format.js");
type Transport = import("../src/lib/transport/types.js").Transport;
type SessionPermission = import("../src/features/sessions/session-permissions.js").SessionPermission;
type PlanView = import("../src/lib/hub/api.js").PlanView;
type FeedState = import("../src/features/sessions/session-feed-pool.js").FeedState;
type SessionSummary = import("../src/api/schema.js").components["schemas"]["SessionSummary"];
type Schedule = import("../src/api/schema.js").components["schemas"]["Schedule"];

const LANGS = ["en", "zh-CN", "zh-TW", "ja"] as const;
const GIB = 1024 ** 3;

function draw(node: React.ReactElement, lng: (typeof LANGS)[number] = "en"): string {
  void i18n.changeLanguage(lng);
  try {
    return renderToStaticMarkup(<I18nextProvider i18n={i18n}>{node}</I18nextProvider>);
  } finally {
    void i18n.changeLanguage("en");
  }
}

function makePlan(over: Partial<PlanView> = {}): PlanView {
  return {
    id: "free",
    status: "active",
    periodEndMs: null,
    gracePlan: null,
    graceUntilMs: null,
    entitlements: { "storage.retention_days": 7, "storage.bytes": 5 * GIB, "devices.max": 8, "hosts.max": 3 },
    usage: { storageBytes: 0, devices: 1, hosts: 1, machines: 1, transfer: null },
    ...over,
  };
}

/** Controllable `window.matchMedia` for testing 768px crossings in jsdom. */
function installMatchMedia(initialMobile: boolean) {
  let mobile = initialMobile;
  const listeners = new Map<string, Set<(e: MediaQueryListEvent) => void>>();
  const prev = window.matchMedia;
  const matchesQuery = (query: string) => {
    if (query.includes("max-width: 767px")) return mobile;
    if (query.includes("min-width: 768px")) return !mobile;
    return false;
  };
  window.matchMedia = ((query: string) => {
    const set = listeners.get(query) ?? new Set<(e: MediaQueryListEvent) => void>();
    listeners.set(query, set);
    return {
      get matches() {
        return matchesQuery(query);
      },
      media: query,
      onchange: null,
      addEventListener: (_type: string, cb: (e: MediaQueryListEvent) => void) => set.add(cb),
      removeEventListener: (_type: string, cb: (e: MediaQueryListEvent) => void) => set.delete(cb),
      addListener: (cb: (e: MediaQueryListEvent) => void) => set.add(cb),
      removeListener: (cb: (e: MediaQueryListEvent) => void) => set.delete(cb),
      dispatchEvent: () => true,
    } as unknown as MediaQueryList;
  }) as typeof window.matchMedia;

  return {
    async setMobile(next: boolean) {
      mobile = next;
      await React.act(async () => {
        for (const [query, set] of listeners) {
          const event = { matches: matchesQuery(query), media: query } as MediaQueryListEvent;
          for (const cb of set) cb(event);
        }
      });
    },
    restore() {
      window.matchMedia = prev;
    },
  };
}

interface Fiber {
  memoizedProps?: Record<string, unknown>;
  child?: Fiber | null;
  sibling?: Fiber | null;
}

function findInFiber(node: Fiber | null | undefined, predicate: (f: Fiber) => boolean): Fiber | null {
  if (!node) return null;
  if (predicate(node)) return node;
  return findInFiber(node.child, predicate) ?? findInFiber(node.sibling, predicate);
}

function findAllInFiber(node: Fiber | null | undefined, predicate: (f: Fiber) => boolean, out: Fiber[] = []): Fiber[] {
  if (!node) return out;
  if (predicate(node)) out.push(node);
  findAllInFiber(node.child, predicate, out);
  findAllInFiber(node.sibling, predicate, out);
  return out;
}

function rootFiberOf(root: { _internalRoot?: { current?: Fiber } }): Fiber | null {
  return root._internalRoot?.current ?? null;
}

// ------------------------------------------------------------ 1. Mobile DOM order, focus preservation, mobile-only strips, throttled check (M6, M7, L2)

test("M6: my devices switches real DOM order at 768px without CSS order, preserving expanded state and focus across crossings", async (t) => {
  const mm = installMatchMedia(false);
  t.after(() => mm.restore());

  const host = { info: { id: "m-1", signKey: new Uint8Array(32), dhKey: new Uint8Array(32) }, host: true, admin: false, ranAi: true, status: { type: "active" as const } };
  const self = { info: { id: "d-0", signKey: new Uint8Array(32), dhKey: new Uint8Array(32) }, host: false, admin: true, ranAi: false, status: { type: "active" as const } };
  const devices = [self, host];
  const chain = {
    isV3: true,
    hosts: () => [host],
    allDevices: () => devices,
    admins: () => [self],
    acceptPolicy: () => ({ type: "admins" }),
    machineKeyEpochs: () => 0,
    latestMachineEpoch: () => null,
    device: (id: string) => devices.find((d) => d.info.id === id),
    currentRecoveryKey: true,
  };
  const meView = {
    account: "a-order",
    email: { address: "user@example.test" },
    plan: makePlan({ usage: { storageBytes: 512 * 1024, devices: 2, hosts: 1, machines: 1, transfer: null } }),
    machines: [{ id: "m-1", lastSeenMs: Date.now(), presence: { state: "online", since_ms: Date.now() }, copy: { streams: 2, bytes: 512 * 1024, lastWriteMs: Date.now() } }],
    devices: [{ id: "d-0", lastSeenMs: Date.now(), uaLabel: "iPhone · Safari" }],
  };
  const acct = {
    account: "a-order",
    deviceId: "d-0",
    isAdmin: true,
    standing: "active",
    chain,
    missingHostKeys: [],
    missingUserKey: null,
    rotationDue: false,
    reEnrollDue: () => new Set(),
    reEnrollWarnings: () => new Map(),
    heldBack: null,
    api: { me: async () => meView },
    session: { token: "t" },
    onChange: () => () => undefined,
  };
  const store = meStore(acct as never);
  store.plan = meView.plan;
  store.view = meView as never;
  const link = new Proxy({ presence: new Map() } as Record<string, unknown>, {
    get: (target, key) => (key in target ? target[key as string] : () => () => undefined),
  });
  const deviceSessions = constantStore({
    machine: "m-1",
    rows: [
      {
        id: "s-1",
        source: "claude" as const,
        title: "Review migration",
        cwd: "/repo",
        gitBranch: "main",
        repoKey: "/repo",
        filePath: "/tmp/s-1.jsonl",
        sizeBytes: 100,
        createdAt: "2026-12-27T10:00:00Z",
        updatedAt: "2026-12-27T10:01:00Z",
        attentionAt: "2026-12-27T10:01:00Z",
        unread: true,
        unreadCount: 1,
        status: "running" as const,
        activity: "working" as const,
        asking: true,
        scope: "owned" as const,
        resident: { phase: "working", queued: 0, background: 0, asking: true } as never,
      },
    ],
    fresh: "live" as const,
  });
  const shell = {
    kind: "hub",
    account: acct,
    focus: constantStore(null),
    lastShown: null,
    relays: null,
    machine: (key: string) => (key === "m-1" ? { sessions: deviceSessions } : null),
    machines: () => constantStore([{ key: "m-1", name: "Studio", state: "online", since: 0, canManage: true, live: "live" }]),
    copies: () => constantStore(new Map()),
  };
  setHubShell(shell as never);
  setCurrentShell(shell as never);
  t.after(() => {
    setHubShell(null);
    setCurrentShell(null);
  });

  const view = await mountTree(
    <I18nextProvider i18n={i18n}>
      <DevicesPanel account={acct as never} link={link as never} />
    </I18nextProvider>,
    { initialEntries: ["/"], queryOptions: { retry: false } },
  );
  t.after(() => view.root.unmount());

  const byTestId = (id: string) => container.querySelector(`[data-testid="${id}"]`) as HTMLElement | null;
  const precedes = (a: Element, b: Element) => Boolean(a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING);

  const usageDesktop = byTestId("usage-summary")!;
  const devicesDesktop = byTestId("devices-section")!;
  const needsDesktop = byTestId("needs-you-ledger")!;
  assert.ok(usageDesktop && devicesDesktop && needsDesktop);
  assert.ok(precedes(usageDesktop, devicesDesktop) && precedes(devicesDesktop, needsDesktop), "desktop DOM order: usage -> devices -> needs-you");
  assert.doesNotMatch(usageDesktop.className, /\border-/, "usage section uses DOM order, not CSS order");
  assert.doesNotMatch(devicesDesktop.className, /\border-/, "devices section uses DOM order, not CSS order");
  assert.doesNotMatch(needsDesktop.className, /\border-/, "needs-you ledger uses DOM order, not CSS order");

  // Expand "by device" and focus its button inside usage-summary before crossing 768px.
  const byDeviceBtn = byTestId("storage-by-device")!;
  assert.ok(byDeviceBtn);
  await React.act(async () => {
    byDeviceBtn.click();
    byDeviceBtn.focus();
  });
  assert.ok(byTestId("storage-machines"), "by-device list expanded");
  assert.equal(document.activeElement, byDeviceBtn, "focus starts on by-device button");

  // Cross to mobile (< 768px): DOM order must flip to needs-you -> devices -> usage,
  // with the exact same node still expanded and focused.
  await mm.setMobile(true);
  const usageMobile = byTestId("usage-summary")!;
  const devicesMobile = byTestId("devices-section")!;
  const needsMobile = byTestId("needs-you-ledger")!;
  assert.ok(precedes(needsMobile, devicesMobile) && precedes(devicesMobile, usageMobile), "mobile DOM order: needs-you -> devices -> usage");
  assert.strictEqual(usageMobile, usageDesktop, "usage section reused in place without remount");
  assert.ok(byTestId("storage-machines"), "expanded by-device state preserved across 768px");
  assert.strictEqual(document.activeElement, byDeviceBtn, "focus restored on moved section after crossing to mobile");

  // Cross back to desktop (>= 768px): DOM order returns and focus stays intact.
  await mm.setMobile(false);
  assert.ok(precedes(byTestId("usage-summary")!, byTestId("devices-section")!), "desktop DOM order restored");
  assert.strictEqual(document.activeElement, byDeviceBtn, "focus preserved crossing back to desktop");
});

test("M7 & L2: PlanStrips renders near-limit & transfer strips only on mobile and only says slowed when throttled", async (t) => {
  const mm = installMatchMedia(false);
  t.after(() => mm.restore());

  const now = Date.UTC(2026, 9, 17);
  const period = { periodStartMs: Date.UTC(2026, 9, 1), periodEndMs: Date.UTC(2026, 10, 1) };
  const nearStorageAndFullNotThrottled = makePlan({
    usage: {
      storageBytes: 4.6 * GIB,
      devices: 1,
      hosts: 1,
      machines: 1,
      transfer: { ...period, bytes: 10 * GIB, included: 10 * GIB, overageBytes: 0, throttled: false },
    },
  });
  const throttledPlan = makePlan({
    usage: {
      storageBytes: 0,
      devices: 1,
      hosts: 1,
      machines: 1,
      transfer: { ...period, bytes: 10 * GIB, included: 10 * GIB, overageBytes: 0, throttled: true },
    },
  });

  // Desktop: none of the 3 new strips render; desktop is unchanged.
  let setPlan: (p: PlanView) => void = () => undefined;
  function Harness() {
    const [p, setP] = React.useState(nearStorageAndFullNotThrottled);
    setPlan = setP;
    return (
      <I18nextProvider i18n={i18n}>
        <PlanStrips plan={p} machines={[]} now={now} />
      </I18nextProvider>
    );
  }
  const view = await mountTree(<Harness />, { initialEntries: ["/"], queryOptions: { retry: false } });
  t.after(() => view.root.unmount());

  assert.equal(container.querySelector('[data-testid="storage-high-strip"]'), null, "M7: storage-high-strip absent on desktop");
  assert.equal(container.querySelector('[data-testid="transfer-high-strip"]'), null, "M7: transfer-high-strip absent on desktop");
  assert.equal(container.querySelector('[data-testid="transfer-full-strip"]'), null, "M7: transfer-full-strip absent on desktop");

  // Mobile with bytes === included but throttled === false (L2): must NOT claim slowed.
  await mm.setMobile(true);
  assert.ok(container.querySelector('[data-testid="storage-high-strip"]'), "mobile shows storage-high-strip");
  assert.ok(container.querySelector('[data-testid="transfer-high-strip"]'), "mobile shows transfer-high-strip when not throttled");
  assert.equal(container.querySelector('[data-testid="transfer-full-strip"]'), null, "L2: must not say slowed when throttled is false");

  // Mobile with throttled === true: shows transfer-full-strip.
  await React.act(async () => setPlan(throttledPlan));
  assert.ok(container.querySelector('[data-testid="transfer-full-strip"]'), "L2: shows transfer-full-strip when throttled is true");

  // Desktop with throttled === true: still absent on desktop (UsagePanel shows it at the top).
  await mm.setMobile(false);
  assert.equal(container.querySelector('[data-testid="transfer-full-strip"]'), null, "M7: throttled strip absent on desktop");
});

// ------------------------------------------------------------ 2. Upfront encrypted-copy disclosure (L3)

test("L3: GenesisScreen, FirstHostCard, and AddComputer state Droppen-started scope, that computer offline, and currently no switch in all 4 languages", () => {
  const acct = { account: "a-1", deviceId: "d-0", isAdmin: true, chain: { isV3: true, hosts: () => [] }, onChange: () => () => undefined };
  const link = new Proxy({ presence: new Map() } as Record<string, unknown>, {
    get: (target, key) => (key in target ? target[key as string] : () => () => undefined),
  });
  for (const lng of LANGS) {
    const genesis = draw(<GenesisScreen account={acct as never} onDone={() => {}} />, lng);
    const firstHost = draw(<FirstHostCard onGuide={() => {}} hints={{ userAgent: "Mozilla/5.0 (X11; Linux x86_64)" }} />, lng);
    const addGuide = draw(<AddComputer account={acct as never} link={link as never} origin="https://droppen.app" onDone={() => {}} />, lng);
    for (const [label, html] of [["genesis", genesis], ["firstHost", firstHost], ["addGuide", addGuide]] as const) {
      assert.match(html, /data-testid="offline-copy-note"/, `${lng} ${label} shows note`);
      assert.match(html, /href="[^"]*\/security#offline"[^>]*data-testid="offline-copy-learn-more"/, `${lng} ${label} links to /security#offline`);
      if (lng === "en") {
        assert.match(html, /recent sessions started through Droppen/);
        assert.match(html, /while that device is offline/);
        assert.match(html, /there is currently no switch to turn this off/);
      } else {
        assert.doesNotMatch(html, /there is currently no switch/, `${lng} ${label} translated`);
        assert.doesNotMatch(html, />Learn more</, `${lng} ${label} link translated`);
      }
    }
  }
});

// ------------------------------------------------------------ 3. Account deletion wording (L4)

test("L4: deletionPoints matches /privacy verbatim across all 4 languages without promising backup expiry days", () => {
  const expected: Record<(typeof LANGS)[number], RegExp[]> = {
    en: [/on our live systems/, /copies in database backups expire on our database provider's backup schedule\./],
    "zh-CN": [/在线系统/, /数据库备份中的副本按数据库服务商的备份周期过期。/],
    "zh-TW": [/線上系統/, /資料庫備份中的副本依資料庫服務商的備份週期過期。/],
    ja: [/稼働中のシステム/, /データベースのバックアップに残る写しは、データベース事業者のバックアップ周期に従って期限切れになります。/],
  };
  for (const lng of LANGS) {
    const t = i18n.getFixedT(lng);
    const firstPoint = deletionPoints(7, t)[0]!;
    assert.doesNotMatch(firstPoint, /Nobody can bring any of it back|谁都无法恢复|誰都無法復原|誰にも元に戻せません/);
    assert.doesNotMatch(firstPoint, /\b\d+\s*(days?|天|日)\b/i, `${lng}: must not promise specific backup expiry days`);
    for (const pattern of expected[lng]) {
      assert.match(firstPoint, pattern, `${lng} matches /privacy wording`);
    }
  }
});

// ------------------------------------------------------------ 5. Local page password notice on install commands

test("install command screens warn upfront about the separate local-page password in all 4 languages", () => {
  const code = { accountFingerprint: new Uint8Array(16).fill(3), secret: new Uint8Array(16).fill(7) };
  for (const lng of LANGS) {
    const linuxCard = draw(<FirstHostCard onGuide={() => {}} hints={{ userAgent: "Mozilla/5.0 (X11; Linux x86_64)" }} />, lng);
    const codeView = draw(
      <CodeRoundView
        state={{ kind: "waiting", code: code as never, deadline: Date.now() + 60_000 }}
        hubUrl="https://droppen.app"
        onNewCode={() => {}}
        onCancel={() => {}}
        now={Date.now()}
      />,
      lng,
    );
    for (const [label, html] of [["firstHost", linuxCard], ["codeRound", codeView]] as const) {
      assert.match(html, /data-testid="install-local-password-note"/, `${lng} ${label} shows local password hint`);
      if (lng !== "en") {
        assert.doesNotMatch(html, /separate from your Droppen account password/, `${lng} ${label} translated`);
      }
    }
  }
});

// ------------------------------------------------------------ 6. Singular / plural forms & terminology (L5)

test("L5: singular/plural counts and locale classifiers stay consistent across all 4 languages", () => {
  const enT = i18n.getFixedT("en");
  assert.match(limitText({ key: "devices.max", limit: 1, used: 1 }, enT), /\(1 device\)/);
  assert.match(limitText({ key: "devices.max", limit: 8, used: 8 }, enT), /\(8 devices\)/);
  assert.match(draw(<CopyWindowLine count={1} days={7} />), /1 earlier entry is on the device/);
  assert.match(draw(<CopyWindowLine count={5} days={7} />), /the 5 earlier entries are on the device/);
  assert.match(draw(<UnreadPill count={1} />), /title="1 unread message"/);
  assert.match(draw(<UnreadPill count={3} />), /title="3 unread messages"/);
  assert.match(draw(<StateCountChip kind="asking" count={1} />), /title="1 session is asking you"/);
  assert.match(draw(<StateCountChip kind="working" count={1} />), /title="1 session is working"/);
  assert.equal(formatClockSkewSpan(1000, enT).span, "1 second");
  assert.equal(formatClockSkewSpan(2000, enT).span, "2 seconds");

  // The three pre-existing main singular sites fixed under L5:
  assert.match(draw(<SectionSignals signal={{ danger: 0, warn: 1 }} />), /1 needs you/);
  assert.match(draw(<SectionSignals signal={{ danger: 0, warn: 2 }} />), /2 need you/);
  const oneAgent = {
    id: "acp-1",
    name: "Demo ACP",
    command: "demo-acp",
    args: [],
    envNames: [],
    lastCheck: null,
    sessionsCount: 0,
  };
  const acpActions = { onOpen: () => {}, onEdit: () => {}, onDelete: () => {}, onCheck: () => {}, checkingId: null };
  assert.match(draw(<AcpTabView agents={[oneAgent as never]} presets={[]} statusOf={() => ({ kind: "ok" } as never)} actions={acpActions as never} onAdd={() => {}} />), /1 agent</);
  assert.match(draw(<AcpTabView agents={[oneAgent as never, { ...oneAgent, id: "acp-2" } as never]} presets={[]} statusOf={() => ({ kind: "ok" } as never)} actions={acpActions as never} onAdd={() => {}} />), /2 agents</);

  const zhCN = i18n.getFixedT("zh-CN");
  assert.equal(zhCN("1 later input"), "更晚的 1 条输入");
  assert.equal(zhCN("1 item"), "1 条");
  assert.equal(zhCN("1 agent"), "1 个智能体");
  assert.equal(zhCN("1 notice — open {{name}} to read it", { name: "Demo" }), "1 条提醒 · 打开「Demo」查看");

  const zhTW = i18n.getFixedT("zh-TW");
  assert.equal(zhTW("1 item"), "1 筆");
  assert.equal(zhTW("1 background task running"), "1 個背景工作執行中");
  assert.equal(zhTW("1 later input"), "更晚的 1 則輸入");
  assert.equal(zhTW("1 agent"), "1 個代理");
  assert.equal(zhTW("1 notice — open {{name}} to read it", { name: "Demo" }), "1 則提醒 · 開啟「Demo」查看");

  const ja = i18n.getFixedT("ja");
  assert.equal(ja("1 background task running"), "バックグラウンドタスクが 1 件実行中");
  assert.equal(ja("1 agent"), "1 個のエージェント");
  assert.equal(ja("1 notice — open {{name}} to read it", { name: "Demo" }), "お知らせ 1 件 · 「Demo」を開いて確認");
});

// ------------------------------------------------------------ 7. Permission approval card, source gating, kind checks, and approval header (H3, M1, M8, L6 + Protective #1, #2, #7)

test("H3, L6, M1 & protective conditions #1/#2: source-gated permission translation, strict kind+name matching, and complete scope notes", () => {
  const claudePerm: SessionPermission = {
    requestId: "req-1",
    toolCallId: "tu-1",
    title: "Bash: rm -rf tmp",
    toolName: "Bash",
    reason: "This command requires approval",
    input: '{"command":"rm -rf tmp"}',
    options: [
      { id: "allow", name: "Allow", kind: "allow_once" },
      { id: "allow_always", name: "Always allow", kind: "allow_always" },
      { id: "deny", name: "Deny", kind: "reject_once" },
    ],
    state: "pending",
    selectedOptionId: null,
    answeredBy: null,
    answeredAt: null,
    createdAt: "2026-12-27T10:00:00Z",
  };
  const codexPerm: SessionPermission = {
    ...claudePerm,
    requestId: "req-2",
    toolName: "github/create_issue",
    reason: "Allow github to run create_issue",
    options: [
      { id: "allow", name: "Allow", kind: "allow_once" },
      { id: "allow_session", name: "Allow for this session", kind: "allow_always" },
      { id: "deny", name: "Deny", kind: "reject_once" },
    ],
  };

  // English H3 & L6 wording checks.
  const enClaude = draw(<PermissionCardView permission={claudePerm} source="claude" onSelect={() => {}} />, "en");
  assert.ok(
    enClaude.includes(
      "“Always allow” does what Claude Code suggests for this request: it saves a rule in this project&#x27;s .claude/settings.local.json, or, until this session ends, stops asking before file edits or opens the folder.",
    ),
    "H3: English Claude note lists all three suggestion classes",
  );
  const enCodex = draw(<PermissionCardView permission={codexPerm} source="codex" onSelect={() => {}} />, "en");
  assert.ok(
    enCodex.includes("applies only to this tool until this session ends and is not saved to Codex config."),
    "L6: English Codex note specifies single-tool scope",
  );

  for (const [lng, expectAllow, expectAlways, expectDeny, expectReason, expectClaudeNote, expectCodexToolScope] of [
    ["zh-CN", "允许", "总是允许", "拒绝", "此命令需要批准", /文件修改.*放开所在目录/, /只对这一个工具/],
    ["zh-TW", "允許", "一律允許", "拒絕", "此指令需要核准", /檔案修改.*開放所在目錄/, /只對這一個工具/],
    ["ja", "許可", "常に許可", "拒否", "このコマンドの実行には承認が必要です", /ファイル編集.*対象フォルダ/, /このツールにのみ/],
  ] as const) {
    const html = draw(<PermissionCardView permission={claudePerm} source="claude" onSelect={() => {}} />, lng);
    assert.ok(html.includes(`>${expectAllow}<`), `${lng} translates Claude Allow`);
    assert.ok(html.includes(`>${expectAlways}<`), `${lng} translates Claude Always allow`);
    assert.ok(html.includes(`>${expectDeny}<`), `${lng} translates Claude Deny`);
    assert.ok(html.includes(expectReason), `${lng} translates Claude reason`);
    assert.match(html, /data-permission-always-note=""[^>]*>[^<]*\.claude\/settings\.local\.json/, `${lng} H3 mentions settings.local.json`);
    assert.match(html, expectClaudeNote, `${lng} H3 mentions file edits and folder scope`);

    const codexHtml = draw(<PermissionCardView permission={codexPerm} source="codex" onSelect={() => {}} />, lng);
    assert.ok(!codexHtml.includes("Allow github to run create_issue"), `${lng} translates Codex MCP reason`);
    assert.match(codexHtml, expectCodexToolScope, `${lng} L6 specifies single-tool scope`);

    // M1: external ACP/agy source sending identical id/kind/name is NEVER translated or given Claude's note.
    for (const otherSource of ["acp", "agy", undefined] as const) {
      const otherHtml = draw(<PermissionCardView permission={claudePerm} source={otherSource} onSelect={() => {}} />, lng);
      assert.ok(otherHtml.includes(">Allow<"), `${lng} (${String(otherSource)}) leaves Allow verbatim`);
      assert.ok(otherHtml.includes(">Always allow<"), `${lng} (${String(otherSource)}) leaves Always allow verbatim`);
      assert.ok(otherHtml.includes(">Deny<"), `${lng} (${String(otherSource)}) leaves Deny verbatim`);
      assert.ok(otherHtml.includes("This command requires approval"), `${lng} (${String(otherSource)}) leaves reason verbatim`);
      assert.doesNotMatch(otherHtml, /data-permission-always-note/, `${lng} (${String(otherSource)}) never renders Claude note`);
    }
  }

  // Protective condition #1: mismatched option `kind` MUST NOT translate Allow or Deny.
  const mismatchedKindPerm: SessionPermission = {
    ...claudePerm,
    options: [
      { id: "allow", name: "Allow", kind: "reject_once" },
      { id: "deny", name: "Deny", kind: "allow_once" },
    ],
  };
  const mismatchedHtml = draw(<PermissionCardView permission={mismatchedKindPerm} source="claude" onSelect={() => {}} />, "ja");
  assert.ok(mismatchedHtml.includes(">Allow<"), "protective #1: Allow with wrong kind stays verbatim");
  assert.ok(mismatchedHtml.includes(">Deny<"), "protective #1: Deny with wrong kind stays verbatim");
  assert.ok(!mismatchedHtml.includes(">許可<") && !mismatchedHtml.includes(">拒否<"), "protective #1: no mistranslation");

  // Protective condition #2: alwaysAllowNote MUST check kind + name, not just id `allow_always`.
  const wrongKindAlways: SessionPermission = {
    ...claudePerm,
    options: [{ id: "allow_always", name: "Always allow", kind: "reject_once" }],
  };
  const wrongNameAlways: SessionPermission = {
    ...claudePerm,
    options: [{ id: "allow_always", name: "Approve in sandbox", kind: "allow_always" }],
  };
  assert.doesNotMatch(draw(<PermissionCardView permission={wrongKindAlways} source="claude" onSelect={() => {}} />, "ja"), /data-permission-always-note/, "protective #2: wrong kind suppresses note");
  assert.doesNotMatch(draw(<PermissionCardView permission={wrongNameAlways} source="claude" onSelect={() => {}} />, "ja"), /data-permission-always-note/, "protective #2: custom name suppresses note");

  // Settled option helper respects source.
  const jaT = i18n.getFixedT("ja");
  assert.equal(selectedOptionName({ ...claudePerm, state: "resolved", selectedOptionId: "allow_always" }, jaT, "claude"), "常に許可");
  assert.equal(selectedOptionName({ ...claudePerm, state: "resolved", selectedOptionId: "allow_always" }, jaT, "acp"), "Always allow");
  assert.equal(permissionOptionLabel({ id: "allow", name: "Allow", kind: "allow_once" }, jaT, "claude"), "許可");
  assert.equal(permissionReasonText({ reason: "This command requires approval", toolName: "Bash" }, jaT, "acp"), "This command requires approval");
  assert.equal(alwaysAllowNote(claudePerm.options, jaT, "acp"), null);
});

test("M8 & protective condition #7: SessionDetail top bar shows needs approval while list-level chip uses unified waiting wording", async (t) => {
  // List-level ActivityChipView uses unified wording across locales.
  const askingRow = { status: "running" as const, activity: "working" as const, asking: true };
  const listExpect: Record<(typeof LANGS)[number], { chip: string; tip: string }> = {
    en: { chip: ">asking you<", tip: 'title="the agent is waiting for you"' },
    "zh-CN": { chip: ">等你回应<", tip: 'title="agent 在等你回应"' },
    "zh-TW": { chip: ">等你回應<", tip: 'title="agent 在等你回應"' },
    ja: { chip: ">返答待ち<", tip: 'title="エージェントが返答を待っています"' },
  };
  for (const lng of LANGS) {
    const html = draw(<ActivityChipView row={askingRow} />, lng);
    assert.ok(html.includes(listExpect[lng].chip), `${lng} list chip says ${listExpect[lng].chip}`);
    assert.ok(html.includes(listExpect[lng].tip), `${lng} list tooltip says ${listExpect[lng].tip}`);
    assert.doesNotMatch(html, /在问你|在問你|質問中/, `${lng} list chip dropped question-only wording`);
  }

  // Protective condition #7: mount REAL SessionDetail with a pending permission and no pending question;
  // removing `approvalPending` from `session-detail.tsx` makes this test FAIL.
  const sockets: FakeSocket[] = [];
  const summary: SessionSummary = {
    source: "claude",
    id: "sess-approve-7",
    title: "Approval header check",
    cwd: "/home/demo/app",
    filePath: "/x.jsonl",
    gitBranch: "main",
    repoKey: null,
    createdAt: "2026-12-27T09:00:00Z",
    updatedAt: "2026-12-27T10:00:00Z",
    sizeBytes: 100,
    scope: "owned",
    status: "waiting",
    activity: "working",
    asking: true,
    attentionAt: "2026-12-27T10:00:00Z",
    unread: false,
    unreadCount: 0,
    resident: { phase: "working", asking: true, queued: 0, background: 0 } as never,
    claudeRoot: "managed",
  };
  const transport: Transport = {
    fetch: async (request: Request) => {
      const path = new URL(request.url).pathname;
      if (path === "/api/prefs") return Response.json({ composerSend: "enter", sessionGrouping: "flat", transcriptStyle: "flat", fontSize: "default", language: "en" });
      if (path === "/api/composer-prefs") return Response.json({ defaults: {}, sessions: {} });
      if (path === "/api/models") return Response.json({ models: MODEL_FALLBACK.claude, source: "fallback" });
      if (path === "/api/accounts") return Response.json({ accounts: [], defaultAccountId: null, defaultCodexAccountId: null });
      if (path === "/api/stats/quota") return Response.json({ accounts: [], claude: null, codex: null });
      if (path === "/api/acp/agents") return Response.json({ agents: [] });
      if (path === "/api/sessions") return Response.json({ sessions: [summary], total: 1 });
      if (path.endsWith("/read")) return Response.json({ ok: true });
      return Response.json({ error: "not found" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: (url) => {
      const sock = new FakeSocket(url);
      sockets.push(sock);
      return sock;
    },
  };
  openLocalMachine(transport);
  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const detailRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions/$source/$id", component: SessionDetail });
  const listRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions", component: () => null });
  const routes = router.createRouter({
    routeTree: rootRoute.addChildren([detailRoute, listRoute]),
    history: router.createMemoryHistory({ initialEntries: ["/sessions/claude/sess-approve-7"] }),
  });
  await routes.load();
  const mountNode = document.createElement("div");
  container.appendChild(mountNode);
  const page = createRoot(mountNode as never);
  await React.act(async () => {
    page.render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <MachineProvider machine={LOCAL}>
          <I18nextProvider i18n={i18n}>
            <GlobalFeedProvider>
              <router.RouterProvider router={routes} />
            </GlobalFeedProvider>
          </I18nextProvider>
        </MachineProvider>
      </QueryClientProvider>,
    );
  });
  t.after(() => {
    page.unmount();
    mountNode.remove();
  });

  await until("events socket opened", () => sockets.some((s) => s.url.startsWith("/api/events")));
  const hub = sockets.find((s) => s.url.startsWith("/api/events"))!;
  await React.act(async () => hub.open());
  await until("session subscribed", () => hub.sent.some((m) => m.type === "sub"));
  const sub = (hub.sent.find((m) => m.type === "sub")!.feeds as { sub: number }[])[0]!.sub;
  await React.act(async () => {
    hub.frame({ type: "hello" });
    hub.frame({
      sub,
      type: "snapshot",
      sig: "live:1",
      startIndex: 0,
      endIndex: 0,
      totalItems: 0,
      items: [],
      fp: "fp1",
      prefixFp: "fp0",
      summary,
      canSend: true,
      sendBlockReason: null,
      cliChoice: null,
      injection: null,
      contextTokens: null,
      contextWindow: null,
      claudeRoot: "managed",
      account: null,
      rotation: null,
      receipts: [],
      questions: [],
      permissions: [
        {
          requestId: "req-7",
          toolCallId: "tu-7",
          title: "Bash: ls",
          toolName: "Bash",
          reason: "This command requires approval",
          input: '{"command":"ls"}',
          options: [
            { id: "allow", kind: "allow_once", name: "Allow" },
            { id: "allow_always", kind: "allow_always", name: "Always allow" },
            { id: "deny", kind: "reject_once", name: "Deny" },
          ],
          state: "pending",
          selectedOptionId: null,
          answeredBy: null,
          answeredAt: null,
          createdAt: "2026-12-27T10:00:00Z",
        },
      ],
    });
  });

  await until("SessionDetail header renders needs approval chip", () => {
    const chip = container.querySelector('[data-activity="asking"]');
    return chip?.textContent?.trim() === "needs approval";
  });
  const headerChip = container.querySelector('[data-activity="asking"]')!;
  assert.equal(headerChip.textContent?.trim(), "needs approval");
  assert.equal(headerChip.getAttribute("title"), "waiting for your approval");
});

// ------------------------------------------------------------ 4. Gateway fallback model: H1, H2, M2, M3, M4, M5, L1, L7 + Protective #3, #4, #5

const GATEWAY_A = "11111111-1111-4111-8111-111111111111";
const GATEWAY_B = "33333333-3333-4333-8333-333333333333";
const LISTED_ID = "22222222-2222-4222-8222-222222222222";
const FALLBACK_LIST = { models: MODEL_FALLBACK.claude, source: "fallback" };
const PROMOTED_ALIAS_LIST = {
  models: [MODEL_FALLBACK.claude[1]!, MODEL_FALLBACK.claude[0]!, MODEL_FALLBACK.claude[2]!, MODEL_FALLBACK.claude[3]!],
  source: "fallback",
};
const CACHE_LIST = {
  models: [
    { id: "claude-opus-5-6", label: "claude-opus-5-6", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "medium" },
    { id: "claude-sonnet-5", label: "claude-sonnet-5", efforts: ["low", "medium", "high", "xhigh"], defaultEffort: "medium" },
  ],
  source: "cache",
};

function makeAccount(id: string, label: string, kind: "env" | "oauth_token" = "env") {
  return {
    id,
    label,
    kind,
    provider: "claude" as const,
    usageEnabled: false,
    rotation: false,
    rest: [],
    createdAt: "2026-10-01T00:00:00Z",
    updatedAt: "2026-10-01T00:00:00Z",
  };
}

interface Sent {
  method: string;
  path: string;
  body: Record<string, unknown> | null;
}

function makeGatewayDevice(
  sent: Sent[],
  accounts: ReturnType<typeof makeAccount>[],
  modelMap: Record<string, { models: unknown[]; source: string }>,
  defaultStartId: string,
  initialPrefs: { defaults: Record<string, { model?: string; effort?: string }>; sessions: Record<string, { model?: string; effort?: string }> } = {
    defaults: {},
    sessions: {},
  },
): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      const body = request.method === "GET" ? null : ((await request.json().catch(() => null)) as Record<string, unknown> | null);
      sent.push({ method: request.method, path: url.pathname, body });
      if (url.pathname === "/api/accounts") {
        return Response.json({ accounts, defaultAccountId: defaultStartId, defaultCodexAccountId: null });
      }
      if (url.pathname === "/api/accounts/start") {
        return Response.json({ accountId: defaultStartId, reason: "default", model: null, placed: true });
      }
      if (url.pathname === "/api/models") {
        const key = url.searchParams.get("accountId") ?? "__local__";
        return Response.json(modelMap[key] ?? FALLBACK_LIST);
      }
      if (url.pathname === "/api/composer-prefs") return Response.json(initialPrefs);
      if (url.pathname.startsWith("/api/composer-prefs/") && request.method === "PUT") {
        const parts = url.pathname.split("/");
        const src = parts[3] ?? "claude";
        const sid = parts[4];
        const stamped = { ...(body as object), updatedAt: new Date().toISOString() };
        const nextDefaults = { ...initialPrefs.defaults, [src]: { ...initialPrefs.defaults[src], ...stamped } };
        const nextSessions = sid
          ? { ...initialPrefs.sessions, [`${src}/${sid}`]: { ...initialPrefs.sessions[`${src}/${sid}`], ...stamped } }
          : initialPrefs.sessions;
        initialPrefs = { defaults: nextDefaults, sessions: nextSessions };
        return Response.json(initialPrefs);
      }
      if (url.pathname.startsWith("/api/composer-prefs/")) {
        return Response.json(initialPrefs.sessions[url.pathname.split("/").slice(3).join("/")] ?? {});
      }
      if (url.pathname === "/api/prefs") return Response.json({ composerSend: "enter" });
      if (url.pathname === "/api/stats/quota") return Response.json({ accounts: [], claude: null, codex: null });
      if (url.pathname === "/api/sessions/recent-cwds") return Response.json({ cwds: ["/home/demo/app"] });
      if (url.pathname === "/api/sessions/gone-cwds") return Response.json({ gone: [] });
      if (url.pathname === "/api/acp/agents") return Response.json({ agents: [] });
      if (url.pathname === "/api/sessions/new" && request.method === "POST") return Response.json({ id: "sess-own-default" });
      if (url.pathname.endsWith("/message") && request.method === "POST") return Response.json({});
      if (url.pathname === "/api/schedules" && request.method === "POST") return Response.json({ id: "sched-1" });
      return Response.json({ error: "not found" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: noopSocket,
  };
}

const modelTrigger = () => first((n) => n.nodeName === "BUTTON" && n.getAttribute("aria-label") === "model");
const accountChip = () => first((n) => n.nodeName === "BUTTON" && n.getAttribute("aria-label") === "account");
const fallbackHint = () => first((n) => n.hasAttribute("data-model-fallback-hint"));
const changeNotice = () => first((n) => n.hasAttribute("data-model-change"));
const sendButton = () => first((n) => n.nodeName === "BUTTON" && n.getAttribute("data-variant") === "primary");

function pickAccountViaFiber(accountId: string | null) {
  const chip = accountChip();
  assert.ok(chip, "account picker trigger exists");
  const key = Object.keys(chip).find((k) => k.startsWith("__reactFiber$"));
  assert.ok(key, "rendered by React");
  let fiber = (chip as unknown as Record<string, { type?: { name?: string }; return?: unknown; memoizedProps?: Record<string, unknown> }>)[key];
  while (fiber && fiber.type?.name !== "AccountPicker") fiber = fiber.return as typeof fiber;
  assert.ok(fiber, "AccountPicker fiber found");
  const onSelect = fiber.memoizedProps?.onSelect as ((id: string | null) => void) | undefined;
  assert.ok(onSelect, "onSelect prop present");
  onSelect(accountId);
}

function makeSessionDetail(over: Partial<FeedState> = {}): FeedState {
  const summary: SessionSummary = {
    source: "claude",
    id: "sess-1",
    title: "Gateway session",
    cwd: "/home/demo/app",
    filePath: "/x.jsonl",
    gitBranch: "main",
    repoKey: null,
    createdAt: "2026-12-27T09:00:00Z",
    updatedAt: "2026-12-27T10:00:00Z",
    sizeBytes: 100,
    scope: "owned",
    status: "idle",
    activity: "idle",
    attentionAt: null,
    unread: false,
    unreadCount: 0,
    resident: null,
    claudeRoot: "managed",
  };
  return {
    summary,
    items: [],
    startIndex: 0,
    totalItems: 0,
    hasMoreBefore: false,
    hasMoreAfter: false,
    prefixFp: "fp0",
    startFp: "fp0",
    canSend: true,
    sendBlockReason: null,
    cliChoice: { model: "glm-5", effort: "medium", permission: "acceptEdits", at: "2026-12-27T10:00:00Z" },
    injection: null,
    contextTokens: null,
    contextWindow: null,
    claudeRoot: "managed",
    account: { id: GATEWAY_A, label: "Gateway A" },
    rotation: null,
    receipts: [],
    questions: [],
    permissions: [],
    ...over,
  } as FeedState;
}

test("H1, H2, M2 & protective conditions #3/#4/#5: real Composer suppresses fallback hint only on genuine current-account matching reply and never offers own default on running sessions", async (t) => {
  localStorage.clear();
  const sent: Sent[] = [];
  openLocalMachine(
    makeGatewayDevice(
      sent,
      [makeAccount(GATEWAY_A, "Gateway A"), makeAccount(GATEWAY_B, "Gateway B")],
      { [GATEWAY_A]: FALLBACK_LIST, [GATEWAY_B]: FALLBACK_LIST },
      GATEWAY_A,
    ),
  );

  let setDetail: (next: FeedState) => void = () => undefined;
  const drafts = createDraftStore();
  function SessionHarness() {
    const [detail, set] = React.useState<FeedState>(() =>
      makeSessionDetail({
        items: [
          // H1 / protective #3: Claude Code synthetic API error (`isError: false`, `synthetic: true`)
          {
            role: "assistant",
            kind: "text",
            text: "API Error: 401 unauthorized",
            detail: null,
            isError: false,
            synthetic: true,
            model: "<synthetic>",
            meta: null,
            question: null,
            timestamp: "2026-12-27T10:00:01Z",
            toolName: null,
            truncated: false,
          } as never,
          // Also an explicit isError assistant item carrying a model id.
          {
            role: "assistant",
            kind: "text",
            text: "Request failed",
            detail: null,
            isError: true,
            synthetic: false,
            model: "glm-5",
            meta: null,
            question: null,
            timestamp: "2026-12-27T10:00:02Z",
            toolName: null,
            truncated: false,
          } as never,
        ],
        totalItems: 2,
      }),
    );
    setDetail = set;
    return (
      <Composer
        source="claude"
        id="sess-1"
        detail={detail}
        drafts={drafts}
        subtasks={[]}
        onQueueChanged={() => undefined}
      />
    );
  }

  const view = await mountTree(<SessionHarness />, {
    initialEntries: ["/sessions/claude/sess-1"],
    queryOptions: { retry: false },
  });
  t.after(() => view.root.unmount());

  // H1 & protective #3: synthetic & error replies MUST NOT hide the yellow fallback hint.
  await until("Composer resolves glm-5 with fallback hint visible", () => Boolean(modelTrigger()?.textContent?.includes("glm-5")) && !!fallbackHint());
  assert.ok(fallbackHint(), "H1: synthetic/error replies keep yellow fallback warning visible");

  // H2: running session MUST NOT offer "Claude Code's own default" in the model picker options.
  const modelSelectFiber = findInFiber(
    rootFiberOf(view.root as never),
    (f) => Array.isArray(f.memoizedProps?.options) && (f.memoizedProps.options as { value: string }[]).some((o) => o.value === "glm-5"),
  );
  assert.ok(modelSelectFiber, "located Composer model picker options");
  const optionValues = (modelSelectFiber!.memoizedProps!.options as { value: string }[]).map((o) => o.value);
  assert.equal(optionValues.includes(""), false, "H2: running session must not offer Claude Code's own default");

  // Protective #4: genuine assistant reply matching active model hides the yellow warning.
  const realReplyA = {
    role: "assistant",
    kind: "text",
    text: "All tests pass.",
    detail: null,
    isError: false,
    synthetic: false,
    model: "glm-5",
    meta: null,
    question: null,
    timestamp: "2026-12-27T10:01:00Z",
    toolName: null,
    truncated: false,
  } as never;
  await React.act(async () => {
    setDetail(makeSessionDetail({ items: [realReplyA], totalItems: 1 }));
  });
  await until("yellow fallback warning clears after real reply on matching model", () => !fallbackHint());

  // M2: picking a different model (`opus`) re-shows the yellow warning (real reply was glm-5, not opus).
  const onPickModel = modelSelectFiber!.memoizedProps!.onChange as (id: string) => void;
  await React.act(async () => onPickModel("opus"));
  await until("yellow fallback warning returns when picking unverified opus", () => Boolean(modelTrigger()?.textContent?.includes("opus")) && !!fallbackHint());

  // Switch back to glm-5 -> matches Account A's real reply -> warning clears again.
  await React.act(async () => onPickModel("glm-5"));
  await until("yellow fallback warning clears again for verified glm-5", () => Boolean(modelTrigger()?.textContent?.includes("glm-5")) && !fallbackHint());

  // M2 & protective #5: switching session from Account A to Account B re-shows warning immediately
  // even though Account A already had a real reply with glm-5!
  await React.act(async () => {
    setDetail(
      makeSessionDetail({
        account: { id: GATEWAY_B, label: "Gateway B" },
        items: [realReplyA],
        totalItems: 1,
      }),
    );
  });
  await until("M2: switching to Account B re-shows fallback warning before B replies", () => !!fallbackHint());

  // Once Account B produces a new real reply with glm-5, warning hides again.
  const realReplyB = {
    ...realReplyA,
    text: "Reply from Gateway B",
    timestamp: "2026-12-27T10:02:00Z",
  };
  await React.act(async () => {
    setDetail(
      makeSessionDetail({
        account: { id: GATEWAY_B, label: "Gateway B" },
        items: [realReplyA, realReplyB],
        totalItems: 2,
      }),
    );
  });
  await until("M2: new real reply under Account B clears warning", () => !fallbackHint());
});

test("L1: session started with Claude Code's own default omits model on follow-up before CLI reports a model even when defaults.claude.model is opus", async (t) => {
  localStorage.clear();
  const sent: Sent[] = [];
  openLocalMachine(
    makeGatewayDevice(
      sent,
      [makeAccount(GATEWAY_A, "Gateway A")],
      { [GATEWAY_A]: FALLBACK_LIST },
      GATEWAY_A,
      { defaults: { claude: { model: "opus" } }, sessions: {} },
    ),
  );

  // 1. User opens NewSessionView (defaults has stale `opus`), explicitly picks "Claude Code's own default", and sends.
  let createdId: string | null = null;
  const newView = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "start on own default" }} onCreated={(_s, id) => { createdId = id; }} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => newView.root.unmount());

  await until("initial stale opus shown", () => modelTrigger()?.textContent.trim() === "opus (latest)");
  const newModelSelect = findInFiber(
    rootFiberOf(newView.root as never),
    (f) => typeof f.memoizedProps?.onChange === "function" && Array.isArray(f.memoizedProps?.options) && (f.memoizedProps.options as { value: string }[]).some((o) => o.value === ""),
  );
  assert.ok(newModelSelect, "NewSessionView offers Claude Code's own default");
  await React.act(async () => (newModelSelect!.memoizedProps!.onChange as (id: string) => void)(""));
  await until("switched to own default", () => modelTrigger()?.textContent.trim() === "Claude Code's own default");

  propsOf(sendButton()!).onClick!();
  await until("session created", () => sent.some((s) => s.path === "/api/sessions/new"));
  const startBody = sent.find((s) => s.path === "/api/sessions/new")!.body!;
  assert.equal("model" in startBody, false, "start omits model");
  newView.root.unmount();
  await flush();

  // 2. Immediately open Composer for `sess-own-default` BEFORE CLI has reported any model (`cliChoice: null`).
  // Sending a follow-up message MUST omit `model` (must NOT send stale `opus` or `fable`).
  const drafts = createDraftStore();
  const detail = makeSessionDetail({
    summary: { ...makeSessionDetail().summary, id: "sess-own-default" },
    cliChoice: null,
    items: [],
  });
  const compView = await mountTree(
    <Composer source="claude" id="sess-own-default" detail={detail} drafts={drafts} subtasks={[]} onQueueChanged={() => undefined} />,
    { initialEntries: ["/sessions/claude/sess-own-default"], queryOptions: { retry: false } },
  );
  t.after(() => compView.root.unmount());

  await until("Composer keeps Claude Code's own default while awaiting first model", () => modelTrigger()?.textContent.trim() === "Claude Code's own default");
  const textarea = container.querySelector("textarea") as HTMLTextAreaElement;
  assert.ok(textarea);
  const inputFiber = findInFiber(rootFiberOf(compView.root as never), (f) => typeof f.memoizedProps?.onChange === "function" && f.memoizedProps?.value !== undefined && typeof f.memoizedProps?.onKeyDown === "function");
  await React.act(async () => {
    (inputFiber!.memoizedProps!.onChange as (e: { target: { value: string } }) => void)({ target: { value: "follow up before model" } });
  });
  await until("send enabled", () => {
    const btn = container.querySelector('button[aria-label="send"]') as HTMLButtonElement | null;
    return btn !== null && !btn.disabled;
  });
  await React.act(async () => {
    (container.querySelector('button[aria-label="send"]') as HTMLButtonElement).click();
  });
  await until("follow-up message posted", () => sent.some((s) => s.path === "/api/sessions/claude/sess-own-default/message"));
  const followUpBody = sent.find((s) => s.path === "/api/sessions/claude/sess-own-default/message")!.body!;
  assert.equal("model" in followUpBody, false, "L1: follow-up before CLI reports model must not send stale opus or fable");
});

test("M3 & M5: promoted alias stays first on fallback gateway; switching from auto own-default to listed account emits no model-changed notice", async (t) => {
  // M3: promoted alias list `[opus, fable, sonnet, haiku]` must NOT be replaced by "Claude Code's own default".
  localStorage.clear();
  const sent1: Sent[] = [];
  openLocalMachine(
    makeGatewayDevice(sent1, [makeAccount(GATEWAY_A, "Gateway A")], { [GATEWAY_A]: PROMOTED_ALIAS_LIST }, GATEWAY_A),
  );
  const view1 = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "promoted alias" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => view1.root.unmount());
  await until("M3: keeps promoted opus (latest) first", () => modelTrigger()?.textContent.trim() === "opus (latest)");
  propsOf(sendButton()!).onClick!();
  await until("M3: sent with opus", () => sent1.some((s) => s.path === "/api/sessions/new"));
  assert.equal(sent1.find((s) => s.path === "/api/sessions/new")!.body!.model, "opus");
  view1.root.unmount();
  await flush();

  // M5: starting on solo/default fallback gateway (auto "Claude Code's own default", user never picked)
  // and switching to a listed account MUST NOT show a "Model changed from Claude Code's own default..." notice.
  localStorage.clear();
  const sent2: Sent[] = [];
  openLocalMachine(
    makeGatewayDevice(
      sent2,
      [makeAccount(GATEWAY_A, "Gateway A"), makeAccount(LISTED_ID, "Listed Pro", "oauth_token")],
      { [GATEWAY_A]: FALLBACK_LIST, [LISTED_ID]: CACHE_LIST },
      GATEWAY_A,
    ),
  );
  const view2 = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "switch off gateway" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => view2.root.unmount());
  await until("M5: starts on Claude Code's own default", () => modelTrigger()?.textContent.trim() === "Claude Code's own default");
  assert.equal(changeNotice(), undefined);

  // Switch account to Listed Pro via the account picker.
  await React.act(async () => pickAccountViaFiber(LISTED_ID));

  await until("M5: switches to listed model", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  await flush();
  assert.equal(changeNotice(), undefined, "M5: switching from auto own-default to listed account must not show model-changed notice");
});

test("M4 & L7: ScheduleEditor keeps display and saved model identical across account switch and uses Claude Code's own default when reopening", async (t) => {
  localStorage.clear();
  const sent: Sent[] = [];
  openLocalMachine(
    makeGatewayDevice(
      sent,
      [makeAccount(GATEWAY_A, "Gateway A"), makeAccount(LISTED_ID, "Listed Pro", "oauth_token")],
      { [GATEWAY_A]: FALLBACK_LIST, [LISTED_ID]: CACHE_LIST },
      GATEWAY_A,
    ),
  );

  // M4: new task picks "Claude Code's own default" on fallback gateway, then switches to Listed Pro (no own-default option).
  const editor = await mountTree(
    <ScheduleEditor
      title="New scheduled task"
      initial={{ form: { ...newForm({ source: "claude", acpAgent: null }), prompt: "nightly check" }, cwd: "/home/demo/app" }}
      opened={null}
      replaces={null}
      support={{ kind: "full", canNameAccount: true, canTargetSession: true, canRunAcp: true }}
      clockDiff={0}
      onLeave={() => {}}
      onReload={() => {}}
      onReplace={() => {}}
    />,
    { initialEntries: ["/settings"], queryOptions: { retry: false } },
  );
  t.after(() => editor.root.unmount());

  await until("starts on Claude Code's own default", () => modelTrigger()?.textContent.trim() === "Claude Code's own default");
  assert.equal(fallbackHint(), undefined, "no fallback warning when Claude Code's own default is active");
  // Explicitly pick "" ("Claude Code's own default") to set `picks.model = ""`.
  const schedModelSelect = findInFiber(
    rootFiberOf(editor.root as never),
    (f) => typeof f.memoizedProps?.onChange === "function" && Array.isArray(f.memoizedProps?.options) && (f.memoizedProps.options as { value: string }[]).some((o) => o.value === ""),
  );
  assert.ok(schedModelSelect);
  await React.act(async () => (schedModelSelect!.memoizedProps!.onChange as (id: string) => void)(""));

  // Switch schedule account to Listed Pro (does not offer "").
  await React.act(async () => pickAccountViaFiber(LISTED_ID));

  await until("M4: ScheduleEditor switches display to claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  propsOf(sendButton()!).onClick!();
  await until("M4: schedule saved", () => sent.some((s) => s.path === "/api/schedules" && s.method === "POST"));
  const saved = sent.find((s) => s.path === "/api/schedules" && s.method === "POST")!.body as { action?: { model?: string | null } };
  assert.equal(saved.action?.model, "claude-opus-5-6", "M4: saved model matches displayed claude-opus-5-6 (not null)");
  editor.root.unmount();
  await flush();

  // L7: reopening a saved Claude schedule with `model: null` uses "Claude Code's own default" (not "CLI default").
  const openedSchedule = {
    id: "sched-reopen",
    name: "Nightly",
    trigger: { cron: "0 9 * * *" },
    missed: "skip",
    overlap: "skip",
    state: "active",
    expiresAt: null,
    maxRuns: null,
    notifyOnFailure: null,
    action: {
      kind: "startSession",
      source: "claude",
      cwd: "/home/demo/app",
      prompt: "nightly check",
      model: null,
      effort: null,
      permission: "acceptEdits",
      account: GATEWAY_A,
    },
  } as unknown as Schedule;
  const reopened = await mountTree(
    <ScheduleEditor
      title="Edit scheduled task"
      initial={{
        form: {
          ...newForm({ source: "claude", acpAgent: null }),
          prompt: "nightly check",
          account: GATEWAY_A,
        },
        cwd: "/home/demo/app",
      }}
      opened={openedSchedule}
      replaces={null}
      support={{ kind: "full", canNameAccount: true, canTargetSession: true, canRunAcp: true }}
      clockDiff={0}
      onLeave={() => {}}
      onReload={() => {}}
      onReplace={() => {}}
    />,
    { initialEntries: ["/settings"], queryOptions: { retry: false } },
  );
  t.after(() => reopened.root.unmount());

  await until("L7: reopened Claude task uses Claude Code's own default", () => modelTrigger()?.textContent.trim() === "Claude Code's own default");
  assert.notEqual(modelTrigger()?.textContent.trim(), "CLI default");
});
