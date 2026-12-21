/*
 * Synthetic visual audit fixture (`?fixture=setup-corners&part=`):
 * - `tools-list`: first-run guide Step 01 with ready + not-installed tool cards,
 *   quota bars, optional git row, and folded advanced accounts.
 * - `tools-expanded`: Step 01 with an expanded install confirm box (segmented
 *   method picker + command well + facts), a failed card tail block, and
 *   expanded advanced accounts.
 * - `tools-terminal`: Step 01 with an embedded `TaskTerminal` installing card
 *   and expanded `AdvancedAccounts` form.
 * - `where`: Step 02 radio cards + browser sign-in failed status box.
 * - `first`: Step 03 folder lists, segmented agent picker, prompt radio cards,
 *   and custom prompt textarea.
 * - `wrap`: Step 04 finishing-up rows and summary table.
 * - `first-run`: local first-run onboarding card (`features/link/first-run.tsx`).
 * - `login`: local password login page (`features/auth/login-view.tsx`).
 * - `local-setup`: local first-account setup page (`features/auth/setup-view.tsx`).
 * - `errors`: error boundary fallbacks (`RouteErrorFallback`, `StaleViewCard`,
 *   `ChunkErrorCard`, `PaneFailed`, `PluginBoundary`, `ReloadNotice`).
 * - `mobile-notices` (`&show=toast|downloads|both|dynamic`): a realistic view
 *   with transcript, ActivityBar (Stop), ServerQueueList (steer/drop),
 *   ComposerBox (Send), and bottom mobile nav, plus `SetupToasts` and/or
 *   `TransferList` to verify full bottom-dock elevation, stacking, dynamic
 *   growth, soft-keyboard clamping, and toast-dismiss fallback.
 *
 * 100% synthetic data only.
 */
import "@/index.css";
import {
  ArrowDownIcon,
  ChartBarIcon,
  ChatsCircleIcon,
  GearIcon,
  LightningIcon,
  TerminalWindowIcon,
  TreeViewIcon,
} from "@phosphor-icons/react";
import { QueryClient } from "@tanstack/react-query";
import { createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet, RouterProvider } from "@tanstack/react-router";
import type { PluginHost } from "@droppen/plugin-sdk";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { PaneFailed } from "@/app/pane-tree-view";
import { NAV_ITEM_CLASS } from "@/app/rail-item";
import { TransferList, type Transfer } from "@/components/blob-transfers";
import { BrandMark } from "@/components/brand-mark";
import { RouteErrorFallback } from "@/components/error-boundary";
import { ChunkErrorCard, StaleViewCard } from "@/components/lazy-boundary";
import type { Quota } from "@/features/accounts/use-accounts";
import { LoginView } from "@/features/auth/login-view";
import { SetupPage } from "@/features/auth/setup-view";
import { LinkFirstRun } from "@/features/link/first-run";
import { cloudKey } from "@/features/link/link-flow";
import { ActivityBar } from "@/features/sessions/activity-bar";
import { ComposerBox } from "@/features/sessions/composer-box";
import { FirstUnreadButton } from "@/features/sessions/first-unread-view";
import { ServerQueueList } from "@/features/sessions/server-queue";
import { SetupBarView } from "@/features/setup/bars";
import { EMPTY_FIRST_UI, LANDED } from "@/features/setup/first-model";
import { FirstStepView } from "@/features/setup/first-step";
import { ActionBar, GuideSheet, GuideTopBar, StepHeader, StepPage, StepRail } from "@/features/setup/frame";
import { emptyProgress } from "@/features/setup/model";
import { GuideScreen, STEP_HEADERS, stepAction } from "@/features/setup/welcome-view";
import { dismissSetupToast, SetupToasts, showSetupToast } from "@/features/setup/toast";
import { IDLE_STATUS, type ToolActs } from "@/features/setup/tool-card";
import { IDLE_CARD, IDLE_TOOLS_UI } from "@/features/setup/tools-model";
import { ToolsStepView } from "@/features/setup/tools-step";
import type { RecentFolder, SetupCommand, SetupProgress, SetupTool, StepId, ToolsReport } from "@/features/setup/types";
import type { GuideSignIn } from "@/features/setup/where-sign-in";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { authStatus } from "@/lib/auth";
import { LOCAL } from "@/lib/machines/key";
import { mq } from "@/lib/machines/query";
import { PluginBoundary } from "@/plugins/boundary";
import { ReloadNotice } from "@/plugins/reload-notice";
import { createClock } from "../fixtures/datasets/common";
import { createAuthStatus, createQuotaWindow } from "../fixtures/datasets/settings";
import { createDefaultMockState, createMockServer } from "../fixtures/mock-transport";
import { mountMockMachine, NO_ATTACHMENTS, noop, renderAuditApp } from "./harness";

type QueuedMessage = components["schemas"]["QueuedMessage"];

const HOME = "/home/demo";
const OS = { platform: "linux", macos: null, arch: "x86_64" } as const;
const ACTS: ToolActs = {
  ui: noop,
  run: noop,
  login: noop,
  loginWithKey: noop,
  stop: noop,
  dismiss: noop,
  rescan: noop,
  use: noop,
  installGit: noop,
  openAdvanced: noop,
};

function makeTool(id: SetupTool["id"], over: Partial<SetupTool> = {}): SetupTool {
  return {
    id,
    found: { path: `${HOME}/.local/bin/${id}`, via: "path", method: "native" },
    version: "2.1.0",
    minVersion: "2.0.0",
    supported: true,
    login: { state: "signed-in", method: "oauth", plan: "Pro Plan", email: "demo@example.test", usable: true },
    shellKey: false,
    droppenAccounts: { total: 0, defaultLabel: null },
    ready: true,
    task: null,
    ...over,
  };
}

const COMMANDS: SetupCommand[] = [
  {
    tool: "claude",
    kind: "install",
    method: "native",
    command: "/bin/sh -c 'curl -fsSL https://example.test/install.sh | sh'",
    available: true,
    reason: null,
    recommended: true,
    docs: "https://example.test/docs/setup",
  },
  {
    tool: "claude",
    kind: "install",
    method: "brew",
    command: "brew install --cask tool-a",
    available: true,
    reason: null,
    recommended: false,
    docs: "https://example.test/docs/setup",
  },
  {
    tool: "codex",
    kind: "install",
    method: "native",
    command: "/bin/sh -c 'curl -fsSL https://example.test/install-b.sh | sh'",
    available: true,
    reason: null,
    recommended: true,
    docs: "https://example.test/docs/setup-b",
  },
  {
    tool: "codex",
    kind: "install",
    method: "npm",
    command: "npm install -g tool-b",
    available: true,
    reason: null,
    recommended: false,
    docs: "https://example.test/docs/setup-b",
  },
  {
    tool: "codex",
    kind: "install",
    method: "brew",
    command: "brew install --cask tool-b",
    available: false,
    reason: "no_brew",
    recommended: false,
    docs: "https://example.test/docs/setup-b",
  },
  {
    tool: "git",
    kind: "install",
    method: "apple",
    command: "xcode-select --install",
    available: false,
    reason: "not_macos",
    recommended: false,
    docs: "https://example.test/docs/git",
  },
];

function StepFrame({ step, progress, report, children }: { step: StepId; progress: SetupProgress; report: ToolsReport; children: React.ReactNode }) {
  const { t } = useTranslation();
  const header = STEP_HEADERS[step];
  const action = stepAction(step, progress, report, t, { next: noop, finish: noop });
  return (
    <div data-testid="guide" data-screen={step} className="flex h-full flex-col bg-bg text-fg">
      <GuideTopBar onLater={noop} online />
      <GuideSheet rail={<StepRail current={step} progress={progress} onGoto={noop} />}>
        <StepPage bar={<ActionBar step={step} onSkip={noop} onBack={noop} action={action} />}>
          <StepHeader kicker={t(header.kicker)} title={t(header.title)} body={header.body ? t(header.body) : undefined} />
          {children}
        </StepPage>
      </GuideSheet>
    </div>
  );
}

function makeSampleQuota(): Quota {
  const now = Date.now();
  return {
    accounts: [],
    claude: {
      plan: "Pro Plan",
      updatedAt: new Date(now - 60_000).toISOString(),
      windows: [
        createQuotaWindow({ id: "5h", usedPercent: 34, resetsAt: new Date(now + 3 * 3_600_000).toISOString() }),
        createQuotaWindow({ id: "7d", usedPercent: 62, resetsAt: new Date(now + 4 * 86_400_000).toISOString() }),
      ],
    },
    codex: null,
  };
}

function ToolsListPart() {
  const report: ToolsReport = {
    pathRead: "ok",
    os: OS,
    helpers: { brew: false, node: "v22.12.0", git: "missing" },
    canInstall: true,
    tools: [
      makeTool("claude"),
      makeTool("codex", {
        found: null,
        version: null,
        login: { state: "unknown", method: null, plan: null, email: null, usable: null },
        ready: false,
      }),
    ],
  };
  const progress = { ...emptyProgress(), startedAt: "2026-11-15T09:00:00Z" };
  return (
    <StepFrame step="tools" progress={progress} report={report}>
      <ToolsStepView
        report={report}
        commands={COMMANDS}
        quota={makeSampleQuota()}
        homeDir={HOME}
        online
        ui={IDLE_TOOLS_UI}
        status={IDLE_STATUS}
        acts={ACTS}
        advanced={{ open: false, kind: "token", onOpen: noop, onKind: noop }}
      />
    </StepFrame>
  );
}

function ToolsExpandedPart() {
  const report: ToolsReport = {
    pathRead: "ok",
    os: OS,
    helpers: { brew: false, node: "v22.12.0", git: "ready" },
    canInstall: true,
    tools: [
      makeTool("claude", {
        found: null,
        version: null,
        login: { state: "unknown", method: null, plan: null, email: null, usable: null },
        ready: false,
        task: {
          kind: "install",
          method: "native",
          command: "/bin/sh -c 'curl -fsSL https://example.test/install.sh | sh'",
          running: false,
          failed: true,
          failure: "network",
          exitCode: 22,
          terminalId: null,
          startedAt: "2026-11-15T08:58:00Z",
          tail: ["curl: (22) The requested URL returned error: 503", "installer exited with status 22"],
        },
      }),
      makeTool("codex", {
        found: null,
        version: null,
        login: { state: "unknown", method: null, plan: null, email: null, usable: null },
        ready: false,
      }),
    ],
  };
  const progress = { ...emptyProgress(), startedAt: "2026-11-15T09:00:00Z" };
  return (
    <StepFrame step="tools" progress={progress} report={report}>
      <ToolsStepView
        report={report}
        commands={COMMANDS}
        quota={null}
        homeDir={HOME}
        online
        ui={{ ...IDLE_TOOLS_UI, codex: { ...IDLE_CARD, open: "confirm", kind: "install", method: "native" } }}
        status={IDLE_STATUS}
        acts={ACTS}
        advanced={{ open: true, kind: "env", onOpen: noop, onKind: noop }}
      />
    </StepFrame>
  );
}

function ToolsTerminalPart() {
  const report: ToolsReport = {
    pathRead: "ok",
    os: OS,
    helpers: { brew: false, node: "v22.12.0", git: "ready" },
    canInstall: true,
    tools: [
      makeTool("claude", {
        found: null,
        version: null,
        login: { state: "unknown", method: null, plan: null, email: null, usable: null },
        ready: false,
        task: {
          kind: "install",
          method: "native",
          command: "/bin/sh -c 'curl -fsSL https://example.test/install.sh | sh'",
          running: true,
          failed: false,
          failure: null,
          exitCode: null,
          terminalId: "term-setup-demo",
          startedAt: new Date(Date.now() - 18_000).toISOString(),
          tail: [],
        },
      }),
      makeTool("codex", {
        found: null,
        version: null,
        login: { state: "unknown", method: null, plan: null, email: null, usable: null },
        ready: false,
      }),
    ],
  };
  const progress = { ...emptyProgress(), startedAt: "2026-11-15T09:00:00Z" };
  return (
    <StepFrame step="tools" progress={progress} report={report}>
      <ToolsStepView
        report={report}
        commands={COMMANDS}
        quota={null}
        homeDir={HOME}
        online
        ui={IDLE_TOOLS_UI}
        status={IDLE_STATUS}
        acts={ACTS}
        advanced={{ open: true, kind: "env", onOpen: noop, onKind: noop }}
      />
    </StepFrame>
  );
}

function WherePart() {
  const report: ToolsReport = {
    pathRead: "ok",
    os: OS,
    helpers: { brew: false, node: null, git: "ready" },
    canInstall: true,
    tools: [makeTool("claude")],
  };
  const progress: SetupProgress = {
    ...emptyProgress(),
    startedAt: "2026-11-15T09:00:00Z",
    steps: { tools: "done", where: "pending", first: "pending", wrap: "pending" },
  };
  const signIn: GuideSignIn = {
    state: { kind: "failed", failure: "unreachable", message: "connect ETIMEDOUT 198.51.100.10:443" },
    start: noop,
    reopen: noop,
    cancel: noop,
  };
  return (
    <GuideScreen
      screen="where"
      progress={progress}
      tools={report}
      online
      signIn={signIn}
      onLater={noop}
      action={{ label: "Only on this device for now", onClick: noop, primary: true }}
    />
  );
}

function FirstPart() {
  const clock = createClock();
  const report: ToolsReport = {
    pathRead: "ok",
    os: OS,
    helpers: { brew: false, node: null, git: "ready" },
    canInstall: true,
    tools: [makeTool("claude"), makeTool("codex")],
  };
  const project = `${HOME}/workspace/shop-api`;
  const recent: RecentFolder[] = [
    { path: project, name: "shop-api", tools: ["claude"], lastUsed: clock.daysAgo(1), sessions: 4 },
    { path: `${HOME}/workspace/docs-site`, name: "docs-site", tools: ["codex"], lastUsed: clock.daysAgo(3), sessions: 2 },
  ];
  const progress: SetupProgress = {
    ...emptyProgress(),
    startedAt: "2026-11-15T09:00:00Z",
    steps: { tools: "done", where: "done", first: "pending", wrap: "pending" },
    where: { choice: "local" },
  };
  return (
    <StepFrame step="first" progress={progress} report={report}>
      <FirstStepView
        report={report}
        ui={{ ...EMPTY_FIRST_UI, cwd: project, agent: "claude", prompt: "own", own: "Summarize the module layout." }}
        onUi={noop}
        recent={recent}
        onPractice={noop}
        practice={{ state: "idle", path: null }}
        homeDir={HOME}
        onGoto={noop}
      />
    </StepFrame>
  );
}

function WrapPart() {
  const report: ToolsReport = {
    pathRead: "ok",
    os: OS,
    helpers: { brew: false, node: null, git: "ready" },
    canInstall: true,
    tools: [makeTool("claude"), makeTool("codex")],
  };
  const progress: SetupProgress = {
    ...emptyProgress(),
    startedAt: "2026-11-15T09:00:00Z",
    steps: { tools: "done", where: "done", first: "done", wrap: "pending" },
    where: { choice: "local" },
    first: { cwd: `${HOME}/workspace/shop-api`, agent: "claude", prompt: "Summarize the module layout." },
  };
  return (
    <GuideScreen
      screen="wrap"
      progress={progress}
      tools={report}
      online
      onLater={noop}
      action={{ label: "Finish and open my first session", onClick: noop, primary: true }}
    />
  );
}

function Thrower(): never {
  throw new Error("Unexpected null response while hydrating plugin state.");
}

const FAKE_HOST = { pluginId: "demo.metrics" } as unknown as PluginHost;

function ErrorsPart() {
  const err = new Error("Chunk fetch timed out after 15000ms.");
  return (
    <div data-fixture-root="" className="flex h-full min-h-0 flex-col gap-4 overflow-y-auto bg-bg p-4 text-fg">
      <div className="mx-auto flex w-full max-w-2xl flex-col gap-4">
        <div data-error-sample="route">
          <RouteErrorFallback error={err} info={{ componentStack: "" }} reset={noop} />
        </div>
        <div data-error-sample="stale">
          <StaleViewCard onReload={noop} />
        </div>
        <div data-error-sample="chunk">
          <ChunkErrorCard onRetry={noop} onReload={noop} />
        </div>
        <div data-error-sample="pane">
          <PaneFailed error={err} onReset={noop} onClose={noop} onReload={noop} />
        </div>
        <div data-error-sample="plugin" className="border-t border-border pt-2">
          <PluginBoundary host={FAKE_HOST} name="Metrics">
            <Thrower />
          </PluginBoundary>
        </div>
        <div data-error-sample="reload-notice" className="flex flex-col items-center gap-3 pb-4">
          <ReloadNotice />
          <div className="w-full max-w-xl border border-border">
            <SetupBarView bar={{ kind: "resume", left: 2 }} onOpen={noop} onDismiss={noop} />
          </div>
        </div>
      </div>
    </div>
  );
}

const MOBILE_TRANSFERS: Transfer[] = [
  { id: 1, name: "build-trace-2026.tar.gz", received: 4_800_000, total: 12_000_000 },
  { id: 2, name: "snapshot-export.csv", received: 0, total: null, error: new Error("the device could not be reached") },
];

const DYNAMIC_TRANSFERS: Transfer[] = [
  { id: 1, name: "build-trace-2026.tar.gz", received: 4_800_000, total: 12_000_000 },
  { id: 2, name: "release-bundle-arm64.zip", received: 18_400_000, total: 24_000_000 },
  { id: 3, name: "coverage-report-full.json", received: 920_000, total: 1_200_000 },
  { id: 4, name: "snapshot-export.csv", received: 0, total: null, error: new Error("the device could not be reached") },
];

const QUEUED_MESSAGES: QueuedMessage[] = [
  { id: "q-1", text: "Run the regression checks after the refactor finishes.", steered: false, clientMessageId: "cm-1" },
  { id: "q-2", text: "Verify mobile layout heights across themes.", steered: false, clientMessageId: "cm-2" },
];

const LONG_TOAST =
  "Press Send when you're ready. Model, effort and permission are in the row below, and queued follow-up messages stay visible right above the composer.";

const MOBILE_NAV = [
  { label: "Sessions", icon: ChatsCircleIcon, active: true },
  { label: "Instant Chat", icon: LightningIcon, active: false },
  { label: "Terminals", icon: TerminalWindowIcon, active: false },
  { label: "Files", icon: TreeViewIcon, active: false },
  { label: "usage dashboard", icon: ChartBarIcon, active: false },
  { label: "Settings", icon: GearIcon, active: false },
] as const;

function MobileNoticesPart({
  show,
  hasDock = true,
  hasBand = true,
}: {
  show: "toast" | "downloads" | "both" | "dynamic";
  hasDock?: boolean;
  hasBand?: boolean;
}) {
  const { t } = useTranslation();
  const dynamic = show === "dynamic";
  const [draft, setDraft] = useState(
    dynamic
      ? "Summarize the test setup and list the key entry points.\nAlso inspect how the bottom dock grows when activity and queued rows appear.\nKeep every action button unobstructed."
      : "Summarize the test setup and list the key entry points.",
  );
  const transfers = dynamic ? DYNAMIC_TRANSFERS : MOBILE_TRANSFERS;
  const showTransfers = show === "downloads" || show === "both" || dynamic;

  return (
    <div data-fixture-root="" className="flex h-full min-h-0 flex-col bg-bg text-fg">
      <div className="flex min-h-0 min-w-0 flex-1 flex-col md:flex-row">
        <nav
          aria-label="Primary"
          className="pb-safe flex shrink-0 items-center border-border bg-app max-[480px]:px-[8px] max-md:order-last max-md:min-h-12 max-md:w-full max-md:flex-row max-md:border-t min-[480px]:max-md:px-3 md:relative md:w-11 md:flex-col"
        >
          <span className="flex items-center justify-center max-[480px]:mr-[4px] max-[480px]:size-[28px] min-[480px]:max-md:mr-3 min-[480px]:max-md:size-8 max-md:shrink-0 md:mb-2 md:h-8 md:w-full">
            <BrandMark size={20} title="Droppen" />
          </span>
          <div className="flex min-w-0 gap-1 max-[480px]:gap-0 max-md:flex-1 max-md:flex-row max-md:justify-evenly md:min-h-0 md:flex-1 md:flex-col md:items-center">
            {MOBILE_NAV.map(({ label, icon: Icon, active }) => (
              <button
                key={label}
                type="button"
                aria-label={t(label)}
                className={active ? `${NAV_ITEM_CLASS} bg-selected text-fg` : NAV_ITEM_CLASS}
              >
                <Icon className="size-4" />
              </button>
            ))}
          </div>
        </nav>
        <div className="flex min-h-0 min-w-0 flex-1 flex-col">
          <header className="flex h-11 shrink-0 items-center border-b border-border px-3 text-[13px] font-semibold">
            Workspace architecture notes
          </header>
          <div className="min-h-0 flex-1 overflow-y-auto px-4 py-3 text-xs leading-5 text-muted">
            <div className="rounded-md border border-border bg-raised px-3.5 py-2.5 text-fg">
              Explain this project: what it does and how to run it.
            </div>
            <p className="mt-3">
              The repository separates shared protocol types from the runtime services. Run the workspace checks before opening a pull request.
            </p>
          </div>
          {hasDock && hasBand && (
            <div data-composer-band="" className="relative flex h-8 shrink-0 items-center border-t border-border bg-bg px-3">
              <FirstUnreadButton
                view={{ kind: "ready", target: { index: 0, count: 3 } }}
                onJump={noop}
                onCancel={noop}
                className="mx-auto max-w-[calc(100%-5rem)]"
              />
              <button
                type="button"
                data-testid="jump-to-newest"
                aria-label={t("jump to the newest messages")}
                title={t("jump to the newest messages")}
                onClick={noop}
                className="ml-auto flex h-6 min-w-6 shrink-0 items-center justify-center gap-1 rounded-sm border border-border-strong bg-bg px-1.5 text-muted hover:bg-hover hover:text-fg"
              >
                <ArrowDownIcon className="size-4 shrink-0" />
                <span className="pr-0.5 font-mono text-2xs text-accent">3</span>
              </button>
            </div>
          )}
          {hasDock && (
            <div data-testid="composer-bottom-dock" className="pb-safe shrink-0 border-t border-border bg-panel">
              <ActivityBar
                banner={{ kind: "working", queued: QUEUED_MESSAGES.length }}
                subtask={null}
                progress={{ startedAtMs: Date.now() - 42_000, lastActivityMs: Date.now() - 2_000, items: 4 }}
                stopping={false}
                onStop={noop}
              />
              <ServerQueueList
                source="claude"
                messages={QUEUED_MESSAGES}
                pendingId={null}
                restartId={null}
                notice={null}
                onSteer={noop}
                onDrop={noop}
              />
              <div className="px-3 pt-2 pb-3 max-md:px-2 max-md:pb-2">
                <ComposerBox
                  tray={
                    <div className="flex min-h-8 flex-wrap items-center gap-x-2 gap-y-1 px-2.5 py-1 font-mono text-2xs text-muted">
                      <span>Studio Workstation</span>
                      <span className="text-faint">~/workspace/shop-api</span>
                      {dynamic && <span className="text-faint">feat/layout · 32 ms</span>}
                    </div>
                  }
                  attachments={NO_ATTACHMENTS}
                  allowVoice={false}
                  text={draft}
                  onText={setDraft}
                  placeholder="Write a message"
                  onSubmit={noop}
                  chips={
                    <span className="inline-flex h-7.5 items-center rounded-sm px-2 font-mono text-2xs text-muted">
                      Model A · High
                    </span>
                  }
                  send={{ disabled: false, label: t("send"), busy: false }}
                />
              </div>
            </div>
          )}
        </div>
      </div>
      <SetupToasts />
      {showTransfers && <TransferList transfers={transfers} />}
    </div>
  );
}

async function mountLogin(): Promise<void> {
  mountMockMachine();
  const rootRoute = createRootRoute({ component: () => <Outlet /> });
  const loginRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: "/login",
    validateSearch: (search: Record<string, unknown>) => ({ next: typeof search.next === "string" ? search.next : undefined }),
    component: LoginView,
  });
  const router = createRouter({
    routeTree: rootRoute.addChildren([loginRoute]),
    history: createMemoryHistory({ initialEntries: ["/login"] }),
  });
  await router.load();
  renderAuditApp(
    <div data-fixture-root="" className="h-full bg-bg text-fg">
      <RouterProvider router={router} />
    </div>,
    { icons: true },
  );
}

async function mountFirstRun(client: QueryClient): Promise<void> {
  mountMockMachine();
  try {
    localStorage.clear();
  } catch {
    // ignore
  }
  client.setQueryData(cloudKey(LOCAL), {
    state: "none",
    localAuth: true,
    canManage: true,
    hubWeb: "https://example.test",
    account: null,
    owner: null,
    machine: { hostname: "demo-workstation", fingerprint: "ABCD-EFGH-IJKL-MNOP" },
  });
  const rootRoute = createRootRoute({
    component: () => (
      <div data-fixture-root="" className="flex h-full items-start justify-center bg-bg p-6 text-fg">
        <div className="w-full max-w-md">
          <LinkFirstRun />
        </div>
      </div>
    ),
  });
  const settingsRoute = createRoute({ getParentRoute: () => rootRoute, path: "/settings", component: () => null });
  const router = createRouter({
    routeTree: rootRoute.addChildren([settingsRoute]),
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });
  await router.load();
  renderAuditApp(<RouterProvider router={router} />, { queryClient: client, icons: true });
}

export async function mountSetupCorners(query: URLSearchParams): Promise<void> {
  const part = query.get("part") ?? "tools-list";
  const lang = (query.get("lang") as LanguagePref | null) ?? "en";
  await applyLanguage(lang);

  if (part === "login") {
    await mountLogin();
    return;
  }

  const clock = createClock();
  const mockState = createDefaultMockState(clock);
  mockState.authStatus = createAuthStatus({
    authRequired: true,
    setupRequired: true,
    authOff: false,
    user: part === "local-setup" ? null : "droppen-app",
    desktopApp: part !== "local-setup",
    platform: "linux",
    droppenPath: "/opt/droppen/droppen",
    droppenEnv: [],
  });
  const server = createMockServer(mockState, { replyDelayMs: 0 });
  const realFetch = globalThis.fetch.bind(globalThis);
  globalThis.fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(input instanceof Request ? input.url : String(input), location.href);
    if (url.pathname.startsWith("/api/")) {
      return server.transport.fetch(input instanceof Request ? input : new Request(url, init));
    }
    return realFetch(input, init);
  };
  await authStatus();

  const client = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } });
  client.setQueryData(mq(LOCAL, "prefs"), {
    sessionGrouping: "flat",
    transcriptStyle: "flat",
    fontSize: "default",
    language: lang,
    composerSend: "enter",
  });

  if (part === "first-run") {
    await mountFirstRun(client);
    return;
  }

  if (part === "mobile-notices") {
    mountMockMachine();
    const show = (query.get("show") as "toast" | "downloads" | "both" | "dynamic" | null) ?? "both";
    const hasDock = query.get("dock") !== "0";
    const hasBand = query.get("band") !== "0";
    dismissSetupToast();
    if (show === "toast" || show === "both") {
      showSetupToast(LANDED, undefined, 3_600_000);
    } else if (show === "dynamic") {
      showSetupToast(LONG_TOAST, undefined, 3_600_000);
    }
    renderAuditApp(<MobileNoticesPart show={show} hasDock={hasDock} hasBand={hasBand} />, { queryClient: client, icons: true });
    return;
  }

  dismissSetupToast();
  if (part === "tools-terminal") {
    mountMockMachine();
  }
  const page =
    part === "tools-expanded" ? (
      <ToolsExpandedPart />
    ) : part === "tools-terminal" ? (
      <ToolsTerminalPart />
    ) : part === "where" ? (
      <WherePart />
    ) : part === "first" ? (
      <FirstPart />
    ) : part === "wrap" ? (
      <WrapPart />
    ) : part === "local-setup" ? (
      <SetupPage owner={false} />
    ) : part === "errors" ? (
      <ErrorsPart />
    ) : (
      <ToolsListPart />
    );

  renderAuditApp(
    <div data-fixture-root="" className="h-full">
      {page}
    </div>,
    { queryClient: client, icons: true },
  );
}
