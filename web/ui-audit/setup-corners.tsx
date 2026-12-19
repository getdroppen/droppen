/*
 * Synthetic visual audit fixture (`?fixture=setup-corners&part=`):
 * - `tools-list`: first-run guide Step 01 with ready + not-installed tool cards,
 *   quota bars, optional git row, and folded advanced accounts.
 * - `tools-expanded`: Step 01 with an expanded install confirm box (segmented
 *   method picker + command well + facts), a failed card tail block, and
 *   expanded advanced accounts.
 * - `where`: Step 02 radio cards + browser sign-in failed status box.
 * - `first`: Step 03 folder lists, segmented agent picker, prompt radio cards,
 *   and custom prompt textarea.
 * - `login`: local password login page (`features/auth/login-view.tsx`).
 * - `local-setup`: local first-account setup page (`features/auth/setup-view.tsx`).
 * - `errors`: error boundary fallbacks (`RouteErrorFallback`, `StaleViewCard`,
 *   `ChunkErrorCard`, `PaneFailed`, `PluginBoundary`, `ReloadNotice`).
 * - `mobile-notices` (`&show=toast|downloads|both`): a realistic 390px view
 *   with a transcript, ComposerBox (with Send button) and bottom mobile nav,
 *   plus `SetupToasts` and/or `TransferList` to verify elevation and stacking.
 *
 * 100% synthetic data only.
 */
import "@/index.css";
import {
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
import { useTranslation } from "react-i18next";
import { PaneFailed } from "@/app/pane-tree-view";
import { NAV_ITEM_CLASS } from "@/app/rail-item";
import { TransferList, type Transfer } from "@/components/blob-transfers";
import { BrandMark } from "@/components/brand-mark";
import { RouteErrorFallback } from "@/components/error-boundary";
import { ChunkErrorCard, StaleViewCard } from "@/components/lazy-boundary";
import type { Quota } from "@/features/accounts/use-accounts";
import { LoginView } from "@/features/auth/login-view";
import { SetupPage } from "@/features/auth/setup-view";
import { ComposerBox } from "@/features/sessions/composer-box";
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

const SAMPLE_QUOTA: Quota = {
  accounts: [],
  claude: {
    plan: "Pro Plan",
    updatedAt: "2026-11-15T09:00:00Z",
    windows: [
      createQuotaWindow({ id: "5h", usedPercent: 34, resetsAt: "2026-11-15T12:00:00Z" }),
      createQuotaWindow({ id: "7d", usedPercent: 62, resetsAt: "2026-11-20T09:00:00Z" }),
    ],
  },
  codex: null,
};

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
        quota={SAMPLE_QUOTA}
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

const MOBILE_NAV = [
  { label: "Sessions", icon: ChatsCircleIcon, active: true },
  { label: "Instant Chat", icon: LightningIcon, active: false },
  { label: "Terminals", icon: TerminalWindowIcon, active: false },
  { label: "Files", icon: TreeViewIcon, active: false },
  { label: "usage dashboard", icon: ChartBarIcon, active: false },
  { label: "Settings", icon: GearIcon, active: false },
] as const;

function MobileNoticesPart({ show }: { show: "toast" | "downloads" | "both" }) {
  const { t } = useTranslation();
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
          <div className="pb-safe shrink-0 border-t border-border bg-panel">
            <div className="px-3 pt-2 pb-3 max-md:px-2 max-md:pb-2">
              <ComposerBox
                tray={
                  <div className="flex h-8 items-center gap-2 px-2.5 font-mono text-2xs text-muted">
                    <span>Studio Workstation</span>
                    <span className="text-faint">~/workspace/shop-api</span>
                  </div>
                }
                attachments={NO_ATTACHMENTS}
                allowVoice={false}
                text="Summarize the test setup and list the key entry points."
                onText={noop}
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
        </div>
      </div>
      <SetupToasts />
      {(show === "downloads" || show === "both") && <TransferList transfers={MOBILE_TRANSFERS} />}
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

  if (part === "mobile-notices") {
    mountMockMachine();
    const show = (query.get("show") as "toast" | "downloads" | "both" | null) ?? "both";
    dismissSetupToast();
    if (show === "toast" || show === "both") {
      showSetupToast(LANDED, undefined, 3_600_000);
    }
    renderAuditApp(<MobileNoticesPart show={show} />, { queryClient: client, icons: true });
    return;
  }

  dismissSetupToast();
  const page =
    part === "tools-expanded" ? (
      <ToolsExpandedPart />
    ) : part === "where" ? (
      <WherePart />
    ) : part === "first" ? (
      <FirstPart />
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
