/*
 * The grouped session sidebar fixture for directory group header contrast,
 * distinction from session rows, hover, and keyboard focus-visible audits.
 * Uses strictly synthetic paths, titles, and neutral agent identifiers.
 */
import "@/index.css";
import { useMemo, useState } from "react";
import { Input } from "@/components/ui/input";
import { buildSessionList, collapseKey, compareSessions, type SessionListRow } from "@/features/sessions/session-list-model";
import { GroupHeader, SESSION_LIST_SCROLLER_CLASS, SessionRow } from "@/features/sessions/sessions-layout";
import { applyLanguage } from "@/i18n";
import { createClock } from "../fixtures/datasets/common";
import { createResident, createSessionSummary, type SessionSummary } from "../fixtures/datasets/sessions";
import { clearLocalStorageSafely, mountMockMachine, noop, renderAuditApp } from "./harness";

const clock = createClock();
const ago = (ms: number) => clock.isoOffset(-ms);
const MINUTE = 60_000;
const HOUR = 3_600_000;
const DAY = 24 * HOUR;

const DIRS = {
  dataPipe: "/Users/alex/code/data-pipe",
  demoRepo: "/Users/alex/code/demo-repo",
  webApp: "/Users/alex/code/web-app",
  mobileKit: "/Users/alex/code/mobile-kit",
  opsTools: "/Users/alex/code/ops-tools",
} as const;

const row = (over: Partial<SessionSummary> & Pick<SessionSummary, "id" | "cwd" | "createdAt" | "updatedAt" | "title">): SessionSummary =>
  createSessionSummary(
    {
      source: "acp",
      acpAgent: "model-a",
      accountId: null,
      filePath: `/tmp/${over.id}.jsonl`,
      gitBranch: "main",
      repoKey: `${over.cwd}/.git`,
      resident: null,
      ...over,
    },
    clock,
  );

const SESSIONS: SessionSummary[] = [
  row({
    id: "sg-pin",
    cwd: DIRS.dataPipe,
    title: "Sweep stale worker leases",
    pinned: true,
    status: "running",
    activity: "working",
    resident: createResident({ phase: "working", turnStartedAt: ago(2 * MINUTE) }),
    createdAt: ago(2 * DAY),
    updatedAt: ago(MINUTE),
  }),
  row({
    id: "sg-dp-1",
    cwd: DIRS.dataPipe,
    title: "Backfill hourly partition metrics",
    status: "running",
    activity: "working",
    resident: createResident({ phase: "working", turnStartedAt: ago(4 * MINUTE) }),
    createdAt: ago(10 * MINUTE),
    updatedAt: ago(MINUTE),
  }),
  row({
    id: "sg-dp-2",
    cwd: DIRS.dataPipe,
    title: "Review parquet schema migration",
    unread: true,
    unreadCount: 3,
    createdAt: ago(25 * MINUTE),
    updatedAt: ago(3 * MINUTE),
  }),
  row({
    id: "sg-dp-3",
    cwd: DIRS.dataPipe,
    title: "Confirm batch retention policy",
    status: "running",
    activity: "working",
    asking: true,
    resident: createResident({ phase: "working", asking: true }),
    createdAt: ago(40 * MINUTE),
    updatedAt: ago(5 * MINUTE),
  }),
  row({
    id: "sg-dp-4",
    cwd: DIRS.dataPipe,
    title: "Add checksum checks for exports",
    unread: true,
    unreadCount: 1,
    createdAt: ago(HOUR),
    updatedAt: ago(14 * MINUTE),
  }),
  row({
    id: "sg-dp-5",
    cwd: DIRS.dataPipe,
    title: "Watch nightly ingest replay",
    status: "waiting",
    activity: "background",
    resident: createResident({ background: 2 }),
    createdAt: ago(2 * HOUR),
    updatedAt: ago(28 * MINUTE),
  }),
  row({
    id: "sg-dp-6",
    cwd: DIRS.dataPipe,
    title: "Trim duplicate transform fixtures",
    createdAt: ago(3 * HOUR),
    updatedAt: ago(2 * HOUR),
  }),
  row({
    id: "sg-dr-1",
    cwd: DIRS.demoRepo,
    title: "Run end-to-end smoke suite",
    status: "running",
    activity: "working",
    resident: createResident({ phase: "working", turnStartedAt: ago(MINUTE) }),
    createdAt: ago(HOUR),
    updatedAt: ago(MINUTE),
  }),
  row({
    id: "sg-dr-2",
    cwd: DIRS.demoRepo,
    title: "Update sample webhook handler",
    createdAt: ago(4 * HOUR),
    updatedAt: ago(3 * HOUR),
  }),
  row({
    id: "sg-dr-3",
    cwd: DIRS.demoRepo,
    title: "Refresh sandbox seed fixtures",
    createdAt: ago(5 * HOUR),
    updatedAt: ago(4 * HOUR),
  }),
  row({
    id: "sg-wa-1",
    cwd: DIRS.webApp,
    title: "Audit keyboard focus order",
    unread: true,
    unreadCount: 4,
    createdAt: ago(2 * HOUR),
    updatedAt: ago(12 * MINUTE),
  }),
  row({
    id: "sg-wa-2",
    cwd: DIRS.webApp,
    title: "Fix scroll position restore",
    createdAt: ago(6 * HOUR),
    updatedAt: ago(5 * HOUR),
  }),
  row({
    id: "sg-mk-1",
    cwd: DIRS.mobileKit,
    title: "Adjust touch hit area for sheet",
    createdAt: ago(4 * HOUR),
    updatedAt: ago(4 * HOUR),
  }),
  row({
    id: "sg-mk-2",
    cwd: DIRS.mobileKit,
    title: "Verify safe-area bottom inset",
    createdAt: ago(5 * HOUR),
    updatedAt: ago(5 * HOUR),
  }),
  row({
    id: "sg-mk-3",
    cwd: DIRS.mobileKit,
    title: "Compact list row line height",
    createdAt: ago(7 * HOUR),
    updatedAt: ago(7 * HOUR),
  }),
  row({
    id: "sg-mk-4",
    cwd: DIRS.mobileKit,
    title: "Drop unused icon sprites",
    createdAt: ago(9 * HOUR),
    updatedAt: ago(9 * HOUR),
  }),
  row({
    id: "sg-ot-1",
    cwd: DIRS.opsTools,
    title: "Rotate staging tls bundle",
    createdAt: ago(8 * HOUR),
    updatedAt: ago(8 * HOUR),
  }),
  row({
    id: "sg-ot-2",
    cwd: DIRS.opsTools,
    title: "Check nightly backup checksum",
    createdAt: ago(12 * HOUR),
    updatedAt: ago(12 * HOUR),
  }),
];

const INITIAL_COLLAPSED = new Set([
  collapseKey(DIRS.demoRepo),
  collapseKey(DIRS.webApp),
  collapseKey(DIRS.mobileKit),
  collapseKey(DIRS.opsTools),
]);

type ExpandMode = "default" | "all" | "except-last";

function initialCollapsed(expand: ExpandMode): Set<string> {
  if (expand === "all") return new Set();
  if (expand === "except-last") return new Set([collapseKey(DIRS.opsTools)]);
  return new Set(INITIAL_COLLAPSED);
}

function SidebarGroupsFixture({ includePins, expand }: { includePins: boolean; expand: ExpandMode }) {
  const [collapsedDirs, setCollapsedDirs] = useState<Set<string>>(() => initialCollapsed(expand));
  const toggleDir = (key: string) => {
    setCollapsedDirs((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };
  const rows = useMemo(
    () =>
      buildSessionList({
        sessions: (includePins ? SESSIONS : SESSIONS.filter((s) => !s.pinned)).slice().sort(compareSessions),
        source: "all",
        query: "",
        grouped: true,
        collapsedDirs,
        homeDir: "/Users/alex",
      }).rows,
    [collapsedDirs, includePins],
  );
  const draw = (item: SessionListRow) =>
    item.type === "header" ? (
      <GroupHeader dir={item.dir} collapseKey={item.collapseKey} list={item.list} isOpen={item.isOpen} onToggle={toggleDir} />
    ) : item.type === "session" ? (
      <SessionRow
        session={item.session}
        dirLabel={item.dirLabel}
        nested={!item.session.pinned}
        expandKey={item.expandKey}
        isOpen={item.isOpen}
        onToggleChildren={noop}
      />
    ) : null;
  return (
    <div data-fixture-root="" className="flex h-full w-full flex-col bg-app md:w-76">
      <div className="flex h-8 shrink-0 items-center justify-between px-2.5">
        <span className="truncate text-xs font-semibold text-fg">Sessions</span>
        <span className="font-mono text-2xs text-faint">18/18</span>
      </div>
      <div className="shrink-0 p-2">
        <Input placeholder="filter title / path…" value="" onChange={noop} />
      </div>
      <div data-audit-row="sidebar-groups" className={SESSION_LIST_SCROLLER_CLASS}>
        {rows.map((item) => (
          <div key={item.type === "header" ? item.collapseKey : item.type === "session" ? item.session.id : item.expandKey}>{draw(item)}</div>
        ))}
      </div>
    </div>
  );
}

/** Mount the grouped sidebar fixture with expanded and collapsed directory headers. */
export async function mountSidebarGroups(): Promise<void> {
  mountMockMachine(undefined, { holdSockets: true });
  clearLocalStorageSafely();
  await applyLanguage("en");

  const params = new URLSearchParams(location.search);
  const includePins = params.get("pins") !== "0";
  const expandParam = params.get("expand");
  const expand: ExpandMode = expandParam === "all" || expandParam === "except-last" ? expandParam : "default";
  const page = () => <SidebarGroupsFixture includePins={includePins} expand={expand} />;
  const router = await import("@tanstack/react-router");
  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const listRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions", component: page });
  const detailRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions/$source/$id", component: page });
  const routes = router.createRouter({
    routeTree: rootRoute.addChildren([listRoute, detailRoute]),
    history: router.createMemoryHistory({ initialEntries: ["/sessions/acp/sg-dp-2"] }),
  });
  await routes.load();
  renderAuditApp(<router.RouterProvider router={routes} />);
}
