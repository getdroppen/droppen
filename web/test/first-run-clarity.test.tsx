// Tests for first-run clarity across my devices mobile ordering, upfront
// encrypted-copy and local-password notes, account deletion wording, Claude
// fallback default model + warning dismissal, singular/plural formatting, and
// localized permission approval cards and status badges.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { I18nextProvider } from "react-i18next";
import { renderToStaticMarkup } from "react-dom/server";
import { propsOf, until } from "./live-dom.js";
import { bootLiveTest, flush, noopSocket } from "./live-harness.js";

const { first, openLocalMachine, mountTree, LOCAL } = await bootLiveTest({ queryBody: true });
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
const {
  MODEL_FALLBACK,
  useComposerChoice,
} = await import("../src/features/sessions/composer-controls.js");
const {
  isVerifiedFallbackModel,
  recordVerifiedFallbackModel,
} = await import("../src/features/sessions/model-continuity.js");
const { PermissionCardView } = await import("../src/features/sessions/permission-card.js");
const {
  alwaysAllowNote,
  permissionOptionLabel,
  permissionReasonText,
  selectedOptionName,
} = await import("../src/features/sessions/session-permissions.js");
const { ActivityChipView, StateCountChip, UnreadPill } = await import("../src/features/sessions/attention-badges.js");
const { activityChip } = await import("../src/features/sessions/session-attention.js");
const { formatClockSkewSpan } = await import("../src/lib/format.js");
const { createGlobalFeedStore, GlobalFeedContext } = await import("../src/app/global-feed.js");
type Transport = import("../src/lib/transport/index.js").Transport;
type SessionPermission = import("../src/features/sessions/session-permissions.js").SessionPermission;
type PlanView = import("../src/lib/hub/api.js").PlanView;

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

// ------------------------------------------------------------ 1. Mobile first-screen order & urgent notices

test("my devices puts needs-you first, devices second, plan & usage third on mobile while desktop stays unchanged", () => {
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
    api: { me: async () => ({}) },
    session: { token: "t" },
    onChange: () => () => undefined,
  };
  const store = meStore(acct as never);
  store.plan = makePlan();
  store.view = {
    account: "a-order",
    email: { address: "user@example.test" },
    plan: makePlan(),
    machines: [{ id: "m-1", lastSeenMs: Date.now(), presence: { state: "online", since_ms: Date.now() }, copy: null }],
    devices: [{ id: "d-0", lastSeenMs: Date.now(), uaLabel: "iPhone · Safari" }],
  } as never;
  const link = new Proxy({ presence: new Map() } as Record<string, unknown>, {
    get: (t, k) => (k in t ? t[k as string] : () => () => undefined),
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
  try {
    const html = draw(<DevicesPanel account={acct as never} link={link as never} />);
    // Desktop DOM order stays: usage-summary -> devices-section -> needs-you-ledger.
    const idxUsage = html.indexOf('data-testid="usage-summary"');
    const idxDevices = html.indexOf('data-testid="devices-section"');
    const idxNeeds = html.indexOf('data-testid="needs-you-ledger"');
    assert.ok(idxUsage > 0 && idxDevices > idxUsage && idxNeeds > idxDevices, `desktop DOM order unchanged: usage=${idxUsage} devices=${idxDevices} needs=${idxNeeds}`);
    // Mobile flex order puts needs-you (order-1) -> devices (order-2) -> plan & usage (order-3).
    assert.match(html, /data-testid="needs-you-ledger"[^>]*class="[^"]*max-md:order-1/);
    assert.match(html, /data-testid="devices-section"[^>]*class="[^"]*max-md:order-2/);
    assert.match(html, /data-testid="usage-summary"[^>]*class="[^"]*max-md:order-3/);
  } finally {
    setHubShell(null);
    setCurrentShell(null);
  }
});

test("PlanStrips keeps near-limit, over-limit, and downgrade notices at the top across all 4 languages", () => {
  const now = Date.UTC(2026, 9, 17);
  const period = { periodStartMs: Date.UTC(2026, 9, 1), periodEndMs: Date.UTC(2026, 10, 1) };
  const nearStorage = makePlan({ usage: { storageBytes: 4.6 * GIB, devices: 1, hosts: 1, machines: 1, transfer: null } });
  const nearTransfer = makePlan({
    usage: {
      storageBytes: 0,
      devices: 1,
      hosts: 1,
      machines: 1,
      transfer: { ...period, bytes: 9.2 * GIB, included: 10 * GIB, overageBytes: 0, throttled: false },
    },
  });
  const throttled = makePlan({
    usage: {
      storageBytes: 0,
      devices: 1,
      hosts: 1,
      machines: 1,
      transfer: { ...period, bytes: 10 * GIB, included: 10 * GIB, overageBytes: 0, throttled: true },
    },
  });
  assert.match(draw(<PlanStrips plan={nearStorage} machines={[]} now={now} />), /data-testid="storage-high-strip"/);
  assert.match(draw(<PlanStrips plan={nearTransfer} machines={[]} now={now} />), /data-testid="transfer-high-strip"/);
  assert.match(draw(<PlanStrips plan={throttled} machines={[]} now={now} />), /data-testid="transfer-full-strip"/);
  for (const lng of ["zh-CN", "zh-TW", "ja"] as const) {
    assert.doesNotMatch(draw(<PlanStrips plan={nearTransfer} machines={[]} now={now} />, lng), /Transfer this period/);
    assert.doesNotMatch(draw(<PlanStrips plan={throttled} machines={[]} now={now} />, lng), /Transfer this period/);
  }
});

// ------------------------------------------------------------ 2. Upfront encrypted-copy disclosure

test("GenesisScreen, FirstHostCard, and AddComputer explain encrypted Hub copies upfront and link to /security#offline in all 4 languages", () => {
  const acct = { account: "a-1", deviceId: "d-0", isAdmin: true, chain: { isV3: true, hosts: () => [] }, onChange: () => () => undefined };
  const link = new Proxy({ presence: new Map() } as Record<string, unknown>, {
    get: (t, k) => (k in t ? t[k as string] : () => () => undefined),
  });
  for (const lng of LANGS) {
    const genesis = draw(<GenesisScreen account={acct as never} onDone={() => {}} />, lng);
    const firstHost = draw(<FirstHostCard onGuide={() => {}} hints={{ userAgent: "Mozilla/5.0 (X11; Linux x86_64)" }} />, lng);
    const addGuide = draw(<AddComputer account={acct as never} link={link as never} origin="https://droppen.app" onDone={() => {}} />, lng);
    for (const [label, html] of [["genesis", genesis], ["firstHost", firstHost], ["addGuide", addGuide]] as const) {
      assert.match(html, /data-testid="offline-copy-note"/, `${lng} ${label} shows note`);
      assert.match(html, /href="[^"]*\/security#offline"[^>]*data-testid="offline-copy-learn-more"/, `${lng} ${label} links to /security#offline`);
      if (lng !== "en") {
        assert.doesNotMatch(html, /there is no switch to turn this off/, `${lng} ${label} translated`);
        assert.doesNotMatch(html, />Learn more</, `${lng} ${label} link translated`);
      }
    }
  }
});

// ------------------------------------------------------------ 3. Account deletion wording

test("deletionPoints matches privacy page across all 4 languages without promising a specific backup expiry day count", () => {
  for (const lng of LANGS) {
    void i18n.changeLanguage(lng);
    const t = i18n.getFixedT(lng);
    const first = deletionPoints(7, t)[0]!;
    assert.doesNotMatch(first, /Nobody can bring any of it back|谁都无法恢复|誰都無法復原|誰にも元に戻せません/);
    assert.doesNotMatch(first, /\b\d+\s*(days?|天|日)\b/i, `${lng}: must not promise specific backup expiry days`);
    if (lng === "en") {
      assert.match(first, /Neither you nor we can restore it as a working account/);
      assert.match(first, /database backups expire/);
    } else {
      assert.doesNotMatch(first, /Neither you nor we/, `${lng}: translated`);
    }
  }
  void i18n.changeLanguage("en");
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

// ------------------------------------------------------------ 6. Singular / plural forms

test("singular and plural counts render grammatically in English and cleanly in zh-CN, zh-TW, and ja", () => {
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

  for (const lng of ["zh-CN", "zh-TW", "ja"] as const) {
    const t = i18n.getFixedT(lng);
    assert.notEqual(t("1 device"), "1 device", `${lng} translates 1 device`);
    assert.notEqual(t("1 needs you"), "1 needs you", `${lng} translates 1 needs you`);
    assert.notEqual(t("1 message queued"), "1 message queued", `${lng} translates 1 message queued`);
    assert.notEqual(t("1 unread message"), "1 unread message", `${lng} translates 1 unread message`);
  }
});

// ------------------------------------------------------------ 7. Permission approval card & badge localization

test("permission approval card translates known Droppen options & reasons, preserves unknown ACP strings verbatim, explains always-allow scope, and uses approval badge", () => {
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
  const customAcpPerm: SessionPermission = {
    ...claudePerm,
    requestId: "req-3",
    toolName: "shell",
    reason: "Custom agent policy check",
    options: [
      { id: "sandbox_once", name: "Run in sandbox", kind: "allow_once" },
      { id: "always_custom", name: "Remember workspace rule", kind: "allow_always" },
    ],
  };

  for (const [lng, expectAllow, expectAlways, expectDeny, expectReason, expectBadge] of [
    ["zh-CN", "允许", "总是允许", "拒绝", "此命令需要批准", "待批准"],
    ["zh-TW", "允許", "一律允許", "拒絕", "此指令需要核准", "待核准"],
    ["ja", "許可", "常に許可", "拒否", "このコマンドの実行には承認が必要です", "承認待ち"],
  ] as const) {
    const html = draw(<PermissionCardView permission={claudePerm} onSelect={() => {}} />, lng);
    assert.ok(html.includes(`>${expectAllow}<`), `${lng} translates Allow`);
    assert.ok(html.includes(`>${expectAlways}<`), `${lng} translates Always allow`);
    assert.ok(html.includes(`>${expectDeny}<`), `${lng} translates Deny`);
    assert.ok(html.includes(expectReason), `${lng} translates known reason`);
    assert.match(html, /data-permission-always-note=""[^>]*>[^<]*\.claude\/settings\.local\.json/, `${lng} explains Claude always-allow scope`);

    const codexHtml = draw(<PermissionCardView permission={codexPerm} onSelect={() => {}} />, lng);
    assert.ok(!codexHtml.includes("Allow github to run create_issue"), `${lng} translates Codex MCP reason`);
    assert.match(codexHtml, /data-permission-always-note=""/, `${lng} explains Codex session-only scope`);

    const acpHtml = draw(<PermissionCardView permission={customAcpPerm} onSelect={() => {}} />, lng);
    assert.ok(acpHtml.includes(">Run in sandbox<"), `${lng} keeps unknown ACP option verbatim`);
    assert.ok(acpHtml.includes(">Remember workspace rule<"), `${lng} keeps unknown ACP always option verbatim`);
    assert.ok(acpHtml.includes("Custom agent policy check"), `${lng} keeps unknown reason verbatim`);
    assert.doesNotMatch(acpHtml, /data-permission-always-note/, `${lng} does not guess scope for unknown ACP option`);

    const badgeHtml = draw(
      <ActivityChipView row={{ status: "running", activity: "working", asking: true }} approvalPending />,
      lng,
    );
    assert.ok(badgeHtml.includes(expectBadge), `${lng} approval badge says ${expectBadge}`);
    assert.doesNotMatch(badgeHtml, /在问你|在問你|質問中/, `${lng} approval badge does not say asking you`);
  }

  // Helpers preserve settled option translation and unknown fallback.
  const jaT = i18n.getFixedT("ja");
  assert.equal(permissionOptionLabel({ id: "allow", name: "Allow", kind: "allow_once" }, jaT), "許可");
  assert.equal(permissionOptionLabel({ id: "allow", name: "Allow in container", kind: "allow_once" }, jaT), "Allow in container");
  assert.equal(selectedOptionName({ ...claudePerm, state: "resolved", selectedOptionId: "allow_always" }, jaT), "常に許可");
  assert.equal(permissionReasonText({ reason: "Unseen reason from CLI", toolName: "Bash" }, jaT), "Unseen reason from CLI");
  assert.equal(alwaysAllowNote([{ id: "other", name: "Custom", kind: "allow_always" }], jaT), null);
  assert.equal(activityChip({ status: "running", asking: true }, 0, { approvalPending: true })?.label, "needs approval");
});

// ------------------------------------------------------------ 4. Fallback default model, real model after creation, warning dismissal, schedule editor

const GATEWAY_ID = "11111111-1111-4111-8111-111111111111";
const ENV_NAMED_ID = "22222222-2222-4222-8222-222222222222";
const FALLBACK_LIST = { models: MODEL_FALLBACK.claude, source: "fallback" };
const NAMED_LIST = {
  models: [
    { id: "glm-5", label: "glm-5", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "medium" },
    ...MODEL_FALLBACK.claude,
  ],
  source: "account_env",
};

function makeAccount(id: string, label: string) {
  return {
    id,
    label,
    kind: "env" as const,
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
      if (url.pathname === "/api/composer-prefs") {
        return Response.json(initialPrefs);
      }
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
      if (url.pathname === "/api/sessions/new" && request.method === "POST") return Response.json({ id: "sess-1" });
      if (url.pathname === "/api/schedules" && request.method === "POST") return Response.json({ id: "sched-1" });
      return Response.json({ error: "not found" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: noopSocket,
  };
}

const modelTrigger = () => first((n) => n.nodeName === "BUTTON" && n.getAttribute("aria-label") === "model");
const fallbackHint = () => first((n) => n.hasAttribute("data-model-fallback-hint"));
const sendButton = () => first((n) => n.nodeName === "BUTTON" && n.getAttribute("data-variant") === "primary");

test("fallback gateway: user-picked model and listed account stay unchanged; ScheduleEditor defaults to Claude Code's own default (null model)", async (t) => {
  // 1. User previously picked `opus` on a fallback gateway -> stays `opus (latest)`.
  localStorage.clear();
  const sent1: Sent[] = [];
  openLocalMachine(
    makeGatewayDevice(
      sent1,
      [makeAccount(GATEWAY_ID, "my gateway")],
      { [GATEWAY_ID]: FALLBACK_LIST },
      GATEWAY_ID,
      { defaults: { claude: { model: "opus" } }, sessions: {} },
    ),
  );
  const view1 = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "with user pick" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => view1.root.unmount());
  await until("keeps user-picked opus", () => modelTrigger()?.textContent.trim() === "opus (latest)");
  view1.root.unmount();
  await flush();

  // 2. Account that publishes its own model list (`account_env`) -> unchanged (`glm-5`), no fallback hint.
  localStorage.clear();
  const sent2: Sent[] = [];
  openLocalMachine(
    makeGatewayDevice(sent2, [makeAccount(ENV_NAMED_ID, "named gateway")], { [ENV_NAMED_ID]: NAMED_LIST }, ENV_NAMED_ID),
  );
  const view2 = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "with named list" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => view2.root.unmount());
  await until("named gateway shows glm-5", () => modelTrigger()?.textContent.trim() === "glm-5");
  assert.equal(fallbackHint(), undefined, "no fallback warning when account publishes a model list");
  view2.root.unmount();
  await flush();

  // 3. ScheduleEditor on solo fallback gateway -> defaults to Claude Code's own default and saves model: null.
  localStorage.clear();
  const sent3: Sent[] = [];
  openLocalMachine(
    makeGatewayDevice(sent3, [makeAccount(GATEWAY_ID, "my gateway")], { [GATEWAY_ID]: FALLBACK_LIST }, GATEWAY_ID),
  );
  const view3 = await mountTree(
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
  t.after(() => view3.root.unmount());
  await until("schedule editor defaults to Claude Code's own default", () => modelTrigger()?.textContent.trim() === "Claude Code's own default");
  assert.ok(fallbackHint(), "fallback warning shown before first successful reply");
  propsOf(sendButton()!).onClick!();
  await until("schedule saved", () => sent3.some((s) => s.path === "/api/schedules" && s.method === "POST"));
  const saved = sent3.find((s) => s.path === "/api/schedules" && s.method === "POST")!.body as { action?: { model?: string | null } };
  assert.equal(saved.action?.model ?? null, null, "schedule omits model when using Claude Code's own default");
  view3.root.unmount();
  await flush();
});

test("fallback gateway: after a session is created and replies, UI shows the real model in use and hides the yellow fallback warning for that model", async (t) => {
  localStorage.clear();
  const sent: Sent[] = [];
  openLocalMachine(
    makeGatewayDevice(sent, [makeAccount(GATEWAY_ID, "my gateway")], { [GATEWAY_ID]: FALLBACK_LIST }, GATEWAY_ID),
  );

  // Verify the session hook resolves to the actual running model (`cliChoice.model`) once the session starts,
  // and that recording a successful reply clears `modelsAreFallback` for that model while keeping it for untested models.
  let latest: ReturnType<typeof useComposerChoice> | null = null;
  function Probe({ cliModel }: { cliModel: string | null }) {
    latest = useComposerChoice(
      "claude",
      "sess-1",
      cliModel ? { model: cliModel, effort: "medium", at: "2026-12-27T10:00:00Z" } : null,
      GATEWAY_ID,
      undefined,
      null,
      null,
      null,
      true,
    );
    return null;
  }

  const view = await mountTree(<Probe cliModel="gateway-glm-5" />, {
    initialEntries: ["/sessions/claude/sess-1"],
    queryOptions: { retry: false },
  });
  t.after(() => view.root.unmount());

  await until("shows actual running model from cliChoice", () => latest?.activeModel.id === "gateway-glm-5");
  assert.equal(latest!.modelsAreFallback, true, "yellow warning visible before first successful reply");

  // Simulate first successful reply on this model + account.
  recordVerifiedFallbackModel(LOCAL, "claude", GATEWAY_ID, "gateway-glm-5");
  await until("yellow warning clears after successful reply", () => latest?.modelsAreFallback === false);
  assert.equal(isVerifiedFallbackModel(LOCAL, "claude", GATEWAY_ID, "gateway-glm-5"), true);
  assert.equal(isVerifiedFallbackModel(LOCAL, "claude", GATEWAY_ID, "untested-model"), false);

  // Switching to an untested model re-shows the yellow warning.
  latest!.pickModel("opus");
  await until("yellow warning reappears for unverified model", () => latest?.activeModel.id === "opus" && latest?.modelsAreFallback === true);
});
