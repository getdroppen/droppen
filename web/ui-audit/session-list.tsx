/*
 * The session sidebar grouped by directory, for the ordering audit: a loud
 * old project beside quiet recent ones. Headings must keep the start-time
 * order (`buildSessionList`) while their rows stream in and out; only the rows
 * inside a heading follow the feed's loudness order.
 *
 * The rows also carry every state the list draws: a pinned session working
 * with its subagents open, a question, a queue, background tasks alone and
 * beside work, unread counts, and the open session (`/sessions/claude/beta-2`)
 * as the current row.
 */
import "@/index.css";
import { useMemo } from "react";
import { NoticeBar } from "@/components/notice";
import { buildSessionList, compareSessions, expandKey, type SessionListRow } from "@/features/sessions/session-list-model";
import { GroupHeader, SessionChildRow, SessionRow } from "@/features/sessions/sessions-layout";
import { applyLanguage } from "@/i18n";
import { createClock } from "../fixtures/datasets/common";
import { createResident, createSessionSummary, type SessionSummary } from "../fixtures/datasets/sessions";
import { clearLocalStorageSafely, mountMockMachine, noop, renderAuditApp } from "./harness";

const clock = createClock();
const ago = (ms: number) => clock.isoOffset(-ms);
const HOUR = 3_600_000;
const MINUTE = 60_000;
const DAY = 24 * HOUR;

const row = (over: Partial<SessionSummary> & Pick<SessionSummary, "id" | "cwd" | "createdAt" | "updatedAt" | "title">): SessionSummary =>
  createSessionSummary(
    {
      source: "claude",
      accountId: null,
      filePath: `/root/${over.id}.jsonl`,
      gitBranch: null,
      repoKey: `${over.cwd}/.git`,
      resident: null,
      ...over,
    },
    clock,
  );

// alpha started two days ago and is loud right now; beta started two hours
// ago and is quiet; gamma started five hours ago and is second loudest. The
// old order (activity) is alpha, gamma, beta; the start-time order is beta,
// gamma, alpha.
const SESSIONS: SessionSummary[] = [
  row({ id: "alpha-1", cwd: "/Users/k/Projects/alpha", createdAt: ago(2 * DAY), updatedAt: ago(MINUTE), unread: true, unreadCount: 4, title: "Fix the flaky feed retry" }),
  row({ id: "alpha-2", cwd: "/Users/k/Projects/alpha", createdAt: ago(2 * DAY - HOUR), updatedAt: ago(4 * HOUR), title: "Rename the relay ticket" }),
  row({ id: "beta-1", cwd: "/Users/k/Projects/beta", createdAt: ago(2 * HOUR), updatedAt: ago(2 * HOUR), title: "Draft the migration note" }),
  row({ id: "beta-2", cwd: "/Users/k/Projects/beta", createdAt: ago(2 * HOUR - MINUTE), updatedAt: ago(6 * HOUR), title: "Check the quota edges" }),
  row({ id: "gamma-1", cwd: "/Users/k/Projects/gamma", createdAt: ago(5 * HOUR), updatedAt: ago(20 * MINUTE), unread: true, unreadCount: 2, title: "Why the sockets idle out" }),
  row({ id: "gamma-2", cwd: "/Users/k/Projects/gamma", createdAt: ago(5 * HOUR - MINUTE), updatedAt: ago(5 * HOUR), title: "Retry the relay probe" }),
  // The states, each started before its heading's newest so the heading order holds.
  row({
    id: "pin-1",
    cwd: "/Users/k/Projects/alpha",
    createdAt: ago(3 * DAY),
    updatedAt: ago(MINUTE),
    pinned: true,
    status: "running",
    activity: "working",
    resident: createResident({ phase: "working", turnStartedAt: ago(4 * MINUTE) }),
    title: "Sweep the stale relay leases",
    children: [
      { id: "sub-a", kind: "agent", name: "Scan the lease table", role: "explorer", status: "working", unread: false, updatedAt: ago(MINUTE), children: [] },
      { id: "sub-b", kind: "agent", name: "Draft the cleanup query", role: "planner", status: "done", unread: true, updatedAt: ago(3 * MINUTE), children: [] },
    ],
  }),
  row({
    id: "beta-3",
    cwd: "/Users/k/Projects/beta",
    createdAt: ago(3 * HOUR),
    updatedAt: ago(2 * MINUTE),
    status: "running",
    activity: "working",
    asking: true,
    resident: createResident({ phase: "working", asking: true }),
    title: "Pick the rollout window",
  }),
  row({
    id: "gamma-3",
    cwd: "/Users/k/Projects/gamma",
    createdAt: ago(6 * HOUR),
    updatedAt: ago(3 * MINUTE),
    status: "running",
    activity: "queued",
    resident: createResident({ background: 1, queued: 2, queuedMessages: [{ id: "q-1", text: "Then rerun the probe.", steered: false }, { id: "q-2", text: "And note the timings.", steered: false }] }),
    title: "Measure the reconnect delay",
  }),
  row({
    id: "gamma-4",
    cwd: "/Users/k/Projects/gamma",
    createdAt: ago(7 * HOUR),
    updatedAt: ago(8 * MINUTE),
    status: "running",
    activity: "working",
    unread: true,
    unreadCount: 12,
    resident: createResident({ phase: "working", background: 2, turnStartedAt: ago(9 * MINUTE) }),
    title: "Load-test the socket pool under a flaky uplink",
  }),
  row({
    id: "alpha-3",
    cwd: "/Users/k/Projects/alpha",
    createdAt: ago(3 * DAY),
    updatedAt: ago(30 * MINUTE),
    status: "waiting",
    activity: "background",
    resident: createResident({ background: 3 }),
    title: "Watch the nightly build",
  }),
];

/** The pinned session's subagents are listed open. */
const EXPANDED = new Set([expandKey("claude", "pin-1")]);

function SessionListFixture({ showArchiveNotice }: { showArchiveNotice: boolean }) {
  const rows = useMemo(
    () =>
      buildSessionList({
        sessions: [...SESSIONS].sort(compareSessions),
        source: "all",
        query: "",
        grouped: true,
        collapsedDirs: new Set<string>(),
        expanded: EXPANDED,
        homeDir: "/Users/k",
      }).rows,
    [],
  );
  const draw = (item: SessionListRow) =>
    item.type === "header" ? (
      <GroupHeader dir={item.dir} collapseKey={item.collapseKey} list={item.list} isOpen={item.isOpen} onToggle={noop} />
    ) : item.type === "session" ? (
      <SessionRow
        session={item.session}
        dirLabel={item.dirLabel}
        nested={!item.session.pinned}
        expandKey={item.expandKey}
        isOpen={item.isOpen}
        onToggleChildren={noop}
      />
    ) : (
      <SessionChildRow
        child={item.child}
        root={item.root}
        depth={item.depth}
        expandKey={item.expandKey}
        isOpen={item.isOpen}
        nested={!item.root.pinned}
        onToggle={noop}
        remote={false}
        last={item.last}
        through={item.through}
      />
    );
  return (
    <div data-fixture-root="" className="flex h-dvh w-full flex-col border-r border-border bg-bg md:w-76">
      <div className="flex h-8 shrink-0 items-center border-b border-border px-3">
        <span className="label-caps text-2xs text-muted">Sessions</span>
      </div>
      {showArchiveNotice && (
        <NoticeBar
          signal="warn"
          message="archived (cancelled scheduled tasks: c7a04183 (Every 3 minutes) · stopped child processes: pid 41208: sleep · child processes still running: pid 41219: node)"
          onDismiss={noop}
        />
      )}
      <div data-audit-row="sidebar" className="min-h-0 flex-1 overflow-y-auto">
        {rows.map((item) => (
          <div key={item.type === "header" ? item.collapseKey : item.type === "session" ? item.session.id : item.expandKey}>{draw(item)}</div>
        ))}
      </div>
    </div>
  );
}

/** Mount the grouped sidebar alone in the audit page. */
export async function mountSessionList(): Promise<void> {
  mountMockMachine(undefined, { holdSockets: true });
  clearLocalStorageSafely();
  await applyLanguage("en");

  const router = await import("@tanstack/react-router");
  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const showArchiveNotice = new URLSearchParams(location.search).get("notice") === "archive";
  const listRoute = router.createRoute({
    getParentRoute: () => rootRoute,
    path: "sessions",
    component: () => <SessionListFixture showArchiveNotice={showArchiveNotice} />,
  });
  // An open session: the list stays, with that session's row the current one.
  const detailRoute = router.createRoute({
    getParentRoute: () => rootRoute,
    path: "sessions/$source/$id",
    component: () => <SessionListFixture showArchiveNotice={showArchiveNotice} />,
  });
  const agentRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions/$source/$id/agents/$agentId", component: () => null });
  const routes = router.createRouter({
    routeTree: rootRoute.addChildren([listRoute, detailRoute, agentRoute]),
    history: router.createMemoryHistory({ initialEntries: ["/sessions/claude/beta-2"] }),
  });
  await routes.load();
  renderAuditApp(<router.RouterProvider router={routes} />);
}
