/*
 * The app's floating layers, for their open state (`?fixture=overlays&part=`):
 * `menus` (a session's ⋯ menu, a row's ⋯ menu, a right-click menu and the
 * guide's "More"), `inputs` (the input rail with its card and its list, and
 * the header's list button: a popover, or a bottom sheet under a finger),
 * `search` (a session's search bar and its list of matches), `dialog` (the
 * shared dialog), `notices` (the guide's toast over the download list),
 * `screen-notices` (a screen's sync notices over its panes), `switcher` (the
 * cloud bar's device switch, three devices, the one in view not the main
 * one) and `security` (the security page, whose contents open as a sheet
 * below 1280px); `header` is a session's own view, its turn running for weeks
 * with two messages queued, the longest status its header's first row has to
 * fit beside the title and the header's buttons. The real components with
 * synthetic props; the check
 * (`scripts/ui-audit/checks/overlays.mjs`) opens each one. 100% synthetic data.
 */
import "@/index.css";
import { createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet, RouterProvider } from "@tanstack/react-router";
import { useRef } from "react";
import { useTranslation } from "react-i18next";
import { ScreensContext, type ScreensApi } from "@/app/screens";
import { TransferList, type Transfer } from "@/components/blob-transfers";
import { ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuTrigger } from "@/components/ui/context-menu";
import { Dialog, DialogContent, DialogDescription } from "@/components/ui/dialog";
import { RowMenu, type RowMenuItem } from "@/components/ui/row-menu";
import { Button } from "@/components/ui/button";
import { MachineSwitcher } from "@/features/cloud/cloud-bar";
import type { HubShell } from "@/features/cloud/hub-shell";
import SecurityPage from "@/features/landing/security/security";
import { ScreenSyncNotices } from "@/features/screens/screen-frames";
import type { SessionInput } from "@/features/sessions/input-index";
import { InputListButton, InputRail } from "@/features/sessions/input-rail";
import { SessionActionsMenu } from "@/features/sessions/session-actions-menu";
import { SessionDetail } from "@/features/sessions/session-detail";
import type { SearchMatch } from "@/features/sessions/session-search";
import { SessionSearchBar, type SessionSearch } from "@/features/sessions/session-search-view";
import type { InputRailView } from "@/features/sessions/use-input-rail";
import { IDLE_STATUS, ToolCard, type ToolActs } from "@/features/setup/tool-card";
import { IDLE_CARD } from "@/features/setup/tools-model";
import { SetupToasts, showSetupToast } from "@/features/setup/toast";
import type { SetupTool, ToolsReport } from "@/features/setup/types";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { setCurrentShell } from "@/lib/machines/registry";
import type { AppShell, MachineInfo } from "@/lib/machines/runtime";
import { constantStore } from "@/lib/machines/store";
import { createResident, createTranscriptItem } from "../fixtures/datasets/sessions";
import { sessionRecordKey } from "../fixtures/mock-transport";
import { clearLocalStorageSafely, mountMockMachine, noop, renderAuditApp } from "./harness";

const BASE_MS = Date.UTC(2026, 10, 15, 9, 0, 0);
const at = (minutes: number) => new Date(BASE_MS + minutes * 60_000).toISOString();

const ROW_ITEMS: RowMenuItem[] = [
  { id: "open-terminal", label: "open its terminal", blocked: "the device is offline, and this needs it online", onSelect: noop },
  { id: "rename-device", label: "rename device", blocked: null, onSelect: noop },
  { id: "resend-keys", label: "re-send keys", blocked: null, hint: "send this device every key again", onSelect: noop },
  { id: "remove-device", label: "remove", blocked: null, danger: true, onSelect: noop },
];

const ACTS: ToolActs = { ui: noop, run: noop, login: noop, loginWithKey: noop, stop: noop, dismiss: noop, rescan: noop, use: noop, installGit: noop, openAdvanced: noop };
const HOME = "/home/lin";
const SIGNED_OUT_TOOL: SetupTool = {
  id: "claude",
  found: { path: `${HOME}/.local/bin/claude`, via: "path", method: "native" },
  version: "2.1.0",
  minVersion: "2.0.0",
  supported: true,
  login: { state: "signed-out", method: null, plan: null, email: null, usable: false },
  shellKey: false,
  droppenAccounts: { total: 0, defaultLabel: null },
  ready: false,
  task: null,
};
const REPORT: ToolsReport = {
  pathRead: "ok",
  os: { platform: "linux", macos: null, arch: "x86_64" },
  helpers: { brew: false, node: null, git: "ready" },
  canInstall: true,
  tools: [SIGNED_OUT_TOOL],
};

/** A session's ⋯ menu in a header row, a device row's ⋯ menu, a right-click menu, and the guide's "More". */
function MenusPart() {
  const { t } = useTranslation();
  return (
    <div data-fixture-root="" className="flex h-full min-h-0 flex-col gap-6 overflow-y-auto bg-bg p-4 text-fg">
      <div data-overlay-host="session-menu" className="flex h-8 min-w-0 items-center gap-2 border-b border-border pointer-coarse:h-11">
        <span className="min-w-0 flex-1 truncate text-[13px] font-semibold">Tidy the release checklist</span>
        <SessionActionsMenu onRename={noop} onArchive={noop} archiving={false} />
      </div>
      <div data-overlay-host="row-menu" className="flex min-w-0 items-center gap-2 border-b border-border pb-2">
        <span className="min-w-0 flex-1 truncate text-xs">Build node</span>
        <RowMenu id="fixture-device" items={ROW_ITEMS} />
      </div>
      <ContextMenu>
        <ContextMenuTrigger data-overlay-host="context-menu" className="flex h-16 items-center justify-center border border-border text-xs text-muted">
          {t("rename")}
        </ContextMenuTrigger>
        <ContextMenuContent>
          <ContextMenuItem onClick={noop}>{t("rename")}</ContextMenuItem>
          <ContextMenuItem onClick={noop}>{t("pin session")}</ContextMenuItem>
          <ContextMenuItem danger onClick={noop}>
            {t("archive session")}
          </ContextMenuItem>
        </ContextMenuContent>
      </ContextMenu>
      <div data-overlay-host="more-menu">
        <ToolCard
          id="claude"
          tool={SIGNED_OUT_TOOL}
          state="signedOut"
          ui={IDLE_CARD}
          report={REPORT}
          commands={[]}
          quota={null}
          primary
          online
          status={IDLE_STATUS}
          acts={ACTS}
          homeDir={HOME}
        />
      </div>
    </div>
  );
}

const PREVIEWS = [
  "Sort the fixture list by name and keep the empty one last.",
  "Run the parser cases again with the nested quotes added.",
  "Why does the second retry wait longer than the first one?\nKeep the answer short.",
  "Rename the helper to something that says what it returns.",
  "Add a test for the trailing newline case.",
  "Check the build on the slow runner and report the slowest step.",
];

function inputsOf(count: number): SessionInput[] {
  return Array.from({ length: count }, (_, i) => ({
    index: 4 + i * 6,
    at: at(i * 3),
    preview: PREVIEWS[i % PREVIEWS.length]!,
    more: false,
    images: i === 2 ? 1 : 0,
    files: 0,
  }));
}

/** A rail's view of a session with 14 inputs, the reader at the tenth; a finger gets the header's button and a sheet. */
function railView(): InputRailView {
  const coarse = matchMedia("(pointer: coarse)").matches;
  const inputs = inputsOf(14);
  return {
    list: { origin: "person", inputs, total: inputs.length + 6, truncated: true, windowOnly: false },
    counts: { person: inputs.length + 6, peer: 0 },
    origin: "person",
    switchable: false,
    setOrigin: noop,
    ready: true,
    windowOnly: false,
    railShown: !coarse,
    buttonShown: true,
    sheet: coarse,
    current: 9,
    jumping: null,
    failed: null,
    paging: null,
    jump: noop,
    cancel: noop,
    loadingEarlier: false,
    loadEarlier: noop,
    opened: noop,
  };
}

/** The input rail beside a column, with the header's list button above it. */
function InputsPart() {
  const rail = railView();
  return (
    <div data-fixture-root="" className="flex h-full min-h-0 flex-col bg-bg text-fg">
      <div data-overlay-host="input-list-button" className="flex h-8 min-w-0 shrink-0 items-center gap-2 border-b border-border pr-1.5 pl-4 pointer-coarse:h-11">
        <span className="min-w-0 flex-1 truncate text-[13px] font-semibold">Tidy the release checklist</span>
        <InputListButton rail={rail} />
      </div>
      <div className="flex min-h-0 flex-1">
        <InputRail rail={rail} />
        <div className="min-w-0 flex-1 p-4 text-xs text-muted">{PREVIEWS[0]}</div>
      </div>
    </div>
  );
}

const SNIPPETS = [
  "the retry waits 250 ms before the first attempt",
  "retry with a longer wait when the gateway times out",
  "added a jittered retry so webhook calls spread out",
  "the second retry doubles the wait, up to 15 s",
  "Read src/retry.ts",
  "retry tests pass: 4 of 4",
  "keep the retry count at three for now",
  "a retry storm after the outage is what this avoids",
];

function searchOf(inputRef: React.RefObject<HTMLInputElement | null>): SessionSearch {
  const ordered: SearchMatch[] = SNIPPETS.map((snippet, i) => {
    const start = snippet.indexOf("retry");
    return {
      field: i === 4 ? "tool" : "text",
      index: 120 - i * 9,
      kind: i === 4 ? "tool_use" : "text",
      role: i % 3 === 0 ? "user" : "assistant",
      snippet,
      ranges: start >= 0 ? [[start, start + 5]] : [],
      timestamp: at(60 - i * 4),
    };
  });
  return {
    open: true,
    openBar: noop,
    close: noop,
    inputRef,
    text: "retry",
    setText: noop,
    commitText: noop,
    searching: false,
    error: null,
    result: { query: "retry", terms: ["retry"], ordered, total: ordered.length, truncated: false, atTotal: 130 },
    position: 2,
    enter: noop,
    step: noop,
    jumpTo: noop,
    jumpToItem: noop,
    paging: null,
    itemPaging: null,
    cancelJump: noop,
    jumping: false,
    jumpFailed: false,
  };
}

/** A session's search bar over its column, with eight matches. */
function SearchPart() {
  const inputRef = useRef<HTMLInputElement>(null);
  return (
    <div data-fixture-root="" className="flex h-full min-h-0 flex-col bg-bg text-fg">
      <div className="flex h-8 shrink-0 items-center border-b border-border pl-4 text-[13px] font-semibold">Tidy the release checklist</div>
      <div data-overlay-host="search">
        <SessionSearchBar search={searchOf(inputRef)} />
      </div>
      <div className="min-h-0 flex-1 p-4 text-xs text-muted">{SNIPPETS[2]}</div>
    </div>
  );
}

/** The shared dialog, open. */
function DialogPart() {
  const { t } = useTranslation();
  return (
    <div data-fixture-root="" className="h-full bg-bg">
      <Dialog defaultOpen>
        <DialogContent title={t("rename session")} closeLabel={t("close")}>
          <DialogDescription className="text-xs text-muted">Tidy the release checklist</DialogDescription>
          <div className="mt-3 flex justify-end gap-2">
            <Button variant="secondary">{t("cancel")}</Button>
            <Button variant="primary">{t("save")}</Button>
          </div>
        </DialogContent>
      </Dialog>
    </div>
  );
}

const TRANSFERS: Transfer[] = [
  { id: 1, name: "release-notes-draft.md", received: 48_000, total: 120_000 },
  { id: 2, name: "bench-results.csv", received: 0, total: null, error: new Error("synthetic") },
];

/** The guide's toast over a column, and the download list in its corner. */
function NoticesPart() {
  return (
    <div data-fixture-root="" className="h-full bg-bg p-4 text-xs text-muted">
      {PREVIEWS[1]}
      <SetupToasts />
      <TransferList transfers={TRANSFERS} />
    </div>
  );
}

const SCREEN_ID = "fixture-screen";
/** A screen's state as its notices read it: replaced by another device's copy, and its other devices' panes dropped by an older device. */
const SCREENS = {
  conflictNoticeAt: () => BASE_MS,
  dismissConflictNotice: noop,
  machinesDropped: () => true,
  dismissMachinesDropped: noop,
  isScreenUnsaved: () => false,
  screenSaveError: () => null,
} as unknown as ScreensApi;

/** A screen's panes with both of its sync notices over them. */
function ScreenNoticesPart() {
  return (
    <div data-fixture-root="" className="relative h-full bg-bg p-4 text-xs text-muted">
      {PREVIEWS[3]}
      <ScreensContext.Provider value={SCREENS}>
        <ScreenSyncNotices id={SCREEN_ID} />
      </ScreensContext.Provider>
    </div>
  );
}

const SWITCHER_MACHINES: readonly MachineInfo[] = [
  { key: "studio-mac", name: "studio-mac", state: "online", since: 0, canManage: true, live: "copy" },
  { key: "macbook-air", name: "macbook-air", state: "online", since: 0, canManage: true, live: "live" },
  { key: "build-box", name: "build-box", state: "offline", since: 0, canManage: true, live: "copy", copyAsOf: BASE_MS },
];
const switcherMachines = constantStore(SWITCHER_MACHINES);
/** What the switcher reads of droppen.app's shell: the account's devices, the main one, and the account (its hints). */
const SWITCHER_SHELL = {
  kind: "hub" as const,
  home: "studio-mac",
  account: { account: "fixture-account", isAdmin: true },
  machines: () => switcherMachines,
  runtime: () => {
    throw new Error("the switcher fixture opens no device");
  },
  machine: () => null,
  setMain: noop,
};

/** The cloud bar's device switch on the device in view (not the main one), under a router of its own: it navigates. */
async function mountSwitcher(): Promise<void> {
  mountMockMachine();
  setCurrentShell(SWITCHER_SHELL as unknown as AppShell);
  const rootRoute = createRootRoute({
    component: () => (
      <div data-fixture-root="" className="h-full bg-bg p-4 text-fg">
        <div data-overlay-host="switcher" className="flex h-8 items-center gap-2 border-b border-border font-mono text-2xs">
          macbook-air
          <MachineSwitcher shell={SWITCHER_SHELL as unknown as HubShell} current="macbook-air" />
        </div>
      </div>
    ),
  });
  const router = createRouter({ routeTree: rootRoute, history: createMemoryHistory({ initialEntries: ["/"] }) });
  await router.load();
  renderAuditApp(<RouterProvider router={router} />, { icons: true });
}

/** The shared mock's working session, its turn 33 days 23 hours old with two messages queued behind it. */
const WORKING_ID = "sess-design-tokens";

async function mountWorkingSession(): Promise<void> {
  clearLocalStorageSafely();
  mountMockMachine((state, clock) => {
    const record = state.sessions.get(sessionRecordKey("claude", WORKING_ID));
    if (!record) return;
    const turnStartedAt = clock.isoOffset(-((33 * 24 + 23) * 3_600_000 + 5 * 60_000));
    record.summary = { ...record.summary, resident: createResident({ phase: "working", queued: 2, turnStartedAt }) };
    // Enough of the person's inputs for the header's list button.
    record.items = [...record.items, ...PREVIEWS.slice(0, 3).map((text, i) => createTranscriptItem({ role: "user", text, timestamp: clock.minutesAgo(3 - i) }))];
  });
  const rootRoute = createRootRoute({ component: () => <Outlet /> });
  const detailRoute = createRoute({ getParentRoute: () => rootRoute, path: "sessions/$source/$id", component: SessionDetail });
  const listRoute = createRoute({ getParentRoute: () => rootRoute, path: "sessions", component: () => null });
  const router = createRouter({
    routeTree: rootRoute.addChildren([detailRoute, listRoute]),
    history: createMemoryHistory({ initialEntries: [`/sessions/claude/${WORKING_ID}`] }),
  });
  await router.load();
  renderAuditApp(
    <div data-fixture-root="" data-session-view="" className="flex h-full min-h-0 min-w-0 flex-col">
      <RouterProvider router={router} />
    </div>,
    { globalFeed: true, icons: true },
  );
}

export async function mountOverlays(query: URLSearchParams): Promise<void> {
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  const part = query.get("part") ?? "menus";
  if (part === "header") return mountWorkingSession();
  if (part === "switcher") return mountSwitcher();
  mountMockMachine();
  if (part === "notices") showSetupToast("The release checklist is ready to review.", undefined, 3_600_000);
  const page =
    part === "inputs" ? (
      <InputsPart />
    ) : part === "search" ? (
      <SearchPart />
    ) : part === "dialog" ? (
      <DialogPart />
    ) : part === "notices" ? (
      <NoticesPart />
    ) : part === "screen-notices" ? (
      <ScreenNoticesPart />
    ) : part === "security" ? (
      <div data-fixture-root="" className="h-full">
        <SecurityPage />
      </div>
    ) : (
      <MenusPart />
    );
  renderAuditApp(page, { icons: true });
}
