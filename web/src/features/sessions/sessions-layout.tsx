import { useQueryClient } from "@tanstack/react-query";
import { SourceIcon } from "@/components/source-icon";
import { Outlet, useParams } from "@tanstack/react-router";
import { useVirtualizer } from "@tanstack/react-virtual";
import { RobotIcon, CaretRightIcon, FolderIcon, PushPinIcon, PlusIcon } from "@phosphor-icons/react";
import { memo, useCallback, useDeferredValue, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { errorText } from "@/api/errors";
import { safeLocalStorage } from "@/lib/storage";
import type { components } from "@/api/schema";
import { CapsLabel } from "@/components/ui/caps-label";
import { useArchiveNotice } from "@/features/sessions/use-archive-notice";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { LiveDot } from "@/components/live-dot";
import { NoticeBar, type NoticeSignal } from "@/components/notice";
import { Content, Panel, PanelHeader } from "@/components/panel";
import { useFeedFailed, useFeedSessions, useFeedSettings, useMachineFeedSelector, type GlobalFeedState } from "@/app/global-feed";
import { LinkFirstRun } from "@/features/link/first-run";
import { useNewSessionShortcut, useOpenNewSession } from "@/features/sessions/new-session-open";
import { RenameSessionDialog, type RenameTarget } from "@/features/sessions/rename-dialog";
import { useSessionPin } from "@/features/sessions/session-pin";
import { ActivityChipView, BackgroundCount, EdgeBar, EDGE_CLASS, UnreadPill } from "@/features/sessions/attention-badges";
import { activityBadge, hasBackgroundTasks, residentOf } from "@/features/sessions/session-activity";
import { attentionState, groupAttention, unreadCountOf, type AttentionRow } from "@/features/sessions/session-attention";
import {
  buildDeviceList,
  buildSessionList,
  childTally,
  matchesQuery,
  NO_PROJECT,
  rowKey,
  type SessionListRow,
} from "@/features/sessions/session-list-model";
import { ChildStatusMark, UnreadMark } from "@/features/sessions/subagent-marks";
import { copyNote, type DeviceChoice, DeviceFilterBar, deviceLabel, loadDeviceChoice, saveDeviceChoice } from "@/features/sessions/device-filter";
import { gatewayShell, gatewayShellStore } from "@/features/machines/shells";
import { useDeviceSessions, useShellDevices } from "@/features/machines/device-sessions";
import { type DeviceSessions, needsYou } from "@/features/machines/needs-you";
import { NeedsYouLedger } from "@/features/machines/needs-you-ledger";
import { basename, formatRelative } from "@/lib/format";
import { useCopy } from "@/lib/clipboard";
import { useTicker } from "@/lib/ticker";
import { cn } from "@/lib/cn";
import { useApi, useHomeMachine, useMachine } from "@/lib/machines/context";
import { LOCAL, type MachineKey } from "@/lib/machines/key";
import type { MachineInfo } from "@/lib/machines/runtime";
import { useStore } from "@/lib/machines/store";
import { useArchiveSession, usePrefs } from "@/lib/machines/queries";
import { mq } from "@/lib/machines/query";
import { readMachineItem, writeMachineItem } from "@/lib/machines/storage";
import { MachineLink, MachineView, useMachineNavigate, useSectionPath } from "@/app/machine-route";
import { SetupBars } from "@/features/setup/bars";

type SessionSummary = components["schemas"]["SessionSummary"];
type SessionChild = components["schemas"]["SessionChild"];

/**
 * A relative timestamp that keeps up with the clock.
 *
 * Its own component backed by the shared `useTicker(30_000)` clock, because the
 * row around it is memoized on purpose: the feed only replaces the summaries
 * that changed, and re-rendering every row twice a minute to move one word
 * would give that back. This span is the only thing that repaints.
 *
 * Without it the column froze at whatever it said when the feed last pushed, so
 * a quiet instance showed a list of `2m` an hour after the fact.
 */
function RelativeTime({ iso }: { iso: string | null }) {
  useTicker(30_000);
  return <>{formatRelative(iso)}</>;
}

/** Only sidebar rows show a separate task count when another activity takes the main chip. */
export function StatusBadge({ session, unread = 0, mixed = false }: { session: AttentionRow; unread?: number; mixed?: boolean }) {
  return (
    <>
      <ActivityChipView row={session} alongsideBackground={mixed} />
      {mixed && <BackgroundCount unit="tasks" count={residentOf(session)?.background ?? 0} />}
      <UnreadPill count={unread} />
    </>
  );
}

// Memoized: the feed only replaces the summaries that actually changed, so
// unchanged rows skip re-rendering entirely. Right-click / long-press menus are
// served by one shared `<ContextMenu>` at `SessionsPanel` level (`data-ctx-row`).
// Every row here is one this server owns, so nothing in it has to hedge about
// scope: external sessions are not listed at all (see `buildSessionList`).
export const SessionRow = memo(function SessionRow({
  session,
  dirLabel,
  nested,
  machine,
  device = null,
  readOnly = false,
  expandKey,
  isOpen = false,
  onToggleChildren,
  ctxRowKey,
  menuOpen = false,
}: {
  session: SessionSummary;
  /** Basename when flat, the row's own cwd under a repository heading. */
  dirLabel: string | null;
  /** Only ordinary rows inside a directory; pins stay at the top level. */
  nested: boolean;
  /** The device it is on (absent: the list's own). */
  machine?: MachineKey;
  /** Its device's name, in a list of several devices' (absent: this device's, or a list of one). */
  device?: string | null;
  /** Another device's, shown from its copy: nothing can be changed from here. */
  readOnly?: boolean;
  /** What its subagents' fold is remembered under (absent: not foldable here). */
  expandKey?: string;
  isOpen?: boolean;
  onToggleChildren?: (expandKey: string, remote: boolean) => void;
  /** Key used by the shared list-level context menu to identify this row. */
  ctxRowKey?: string;
  /** Whether the shared context menu is currently open for this row. */
  menuOpen?: boolean;
}) {
  const { t } = useTranslation();
  const children = session.children ?? [];
  const foldable = children.length > 0 && !!expandKey && !!onToggleChildren;
  const mixed = hasBackgroundTasks(session) && activityBadge(session).kind !== "background";
  return (
    <MachineLink
      to="/sessions/$source/$id"
      machine={machine}
      params={{ source: session.source, id: session.id }}
      data-ctx-row={ctxRowKey}
      data-popup-open={menuOpen ? "" : undefined}
      className={cn(
        "relative mx-2 mb-px block rounded-sm py-2 pr-2.5 pl-3 hover:bg-hover data-[popup-open]:bg-hover data-[popup-open]:ring-1 data-[popup-open]:ring-fg/40 data-[popup-open]:ring-inset",
        nested && "pl-8 before:pointer-events-none before:absolute before:inset-y-0 before:-bottom-px before:left-4 before:w-px before:bg-border",
      )}
      activeProps={{ className: "!bg-selected opacity-100" }}
    >
      {/* The strongest state, on the edge (clear of the row's corners): a
          long list can be scanned for colour before a word of it is read. */}
      <EdgeBar state={attentionState(session)} className="inset-y-1" />
      {/* The trunk its subagents hang off, from under its chevron down. */}
      {foldable && isOpen && <TreeLine x={treeLineX(nested, 1)} top="title" />}
      <div className={cn("flex items-center gap-1.5", mixed && "@container/session-title")}>
        {foldable && (
          <TreeChevron
            isOpen={isOpen}
            label={t(isOpen ? "hide {{n}} subagents" : "show {{n}} subagents", { n: childTally(children).total })}
            onToggle={() => onToggleChildren(expandKey, readOnly)}
          />
        )}
        {session.pinned && <span title={t("pinned session")} aria-label={t("pinned session")}><PushPinIcon className="size-3 shrink-0 text-fg" /></span>}
        <span className={cn(
          "flex-1 truncate text-[13px] leading-4.5 text-fg max-md:text-sm max-md:leading-5",
          mixed ? "min-w-[32px]" : "min-w-0",
          unreadCountOf(session) > 0 && "font-semibold",
        )}>
          {session.title}
        </span>
        <StatusBadge session={session} mixed={mixed} unread={unreadCountOf(session)} />
      </div>
      {/* Under a chevron, the meta line starts where the title does, which
          leaves the column below the chevron to the trunk. */}
      <div className={cn("mt-0.5 flex items-center gap-1.5", foldable && "pl-[18px]")}>
        {device && (
          <span data-row-device={machine} className="max-w-[45%] shrink-0 truncate font-mono text-2xs text-muted">
            {device}
          </span>
        )}
        <SourceIcon source={session.source} acpAgent={session.acpAgent} machine={machine} className="text-muted" />
        {dirLabel && <span className="truncate font-mono text-2xs text-faint">{dirLabel}</span>}
        {children.length > 0 && <SubagentCount list={children} isOpen={isOpen} />}
        <span className="ml-auto shrink-0 font-mono text-2xs text-faint">
          <RelativeTime iso={session.updatedAt} />
        </span>
      </div>
    </MachineLink>
  );
});

/**
 * What right-clicking (or long-pressing) a session row offers.
 *
 * The session id, always; and while its CLI runs, the name other agent
 * sessions message it by (`agentName`), which is the one to hand an agent —
 * the id is no address. On another device's row, shown from its copy, nothing
 * that changes the session, and no name: the copy's may be a CLI's long gone.
 */
export function SessionRowMenu({
  session,
  readOnly,
  pinPending,
  onPin,
  onRename,
  onArchive,
}: {
  session: SessionSummary;
  readOnly: boolean;
  pinPending: boolean;
  onPin: (session: SessionSummary) => void;
  onRename: (session: SessionSummary) => void;
  onArchive: (session: SessionSummary) => void;
}) {
  const { t } = useTranslation();
  const agentName = readOnly ? null : session.agentName;
  const { copy } = useCopy({ onError: (value) => emitSessionNotice(t("cannot copy · select it below"), "failed", value) });
  return (
    <ContextMenuContent>
      {!readOnly && <ContextMenuItem disabled={pinPending} onClick={() => onPin(session)}>{t(session.pinned ? "unpin session" : "pin session")}</ContextMenuItem>}
      {!readOnly && <ContextMenuItem onClick={() => onRename(session)}>{t("rename")}</ContextMenuItem>}
      <ContextMenuItem onClick={() => copy(session.id)}>{t("copy session id")}</ContextMenuItem>
      {agentName && <ContextMenuItem onClick={() => copy(agentName)}>{t("copy agent name")}</ContextMenuItem>}
      {!readOnly && <ContextMenuItem danger onClick={() => onArchive(session)}>{t("archive session")}</ContextMenuItem>}
    </ContextMenuContent>
  );
}

/** How far each level of the tree steps in: a row's chevron sits on the line its own children hang off. */
const TREE_STEP = 16;

/**
 * Where the line of tree level `level` runs (1: the line a session's own
 * subagents hang off), from the row's left edge. The first runs through the
 * centre of the session's chevron, which sits at the start of its title.
 */
function treeLineX(nested: boolean, level: number): number {
  return (nested ? 32 : 12) + 6 + (level - 1) * TREE_STEP;
}

/**
 * One stroke of the tree's connectors, in the strong rule colour so the tree
 * reads as one shape over the rows' own hairlines. A vertical stroke runs from
 * `top` to `bottom` — each a row's top or bottom edge, its middle, or (`title`)
 * the middle of a two-line session row's title — and reaches 1px past the
 * bottom, over the row's own border, so the line does not break between rows.
 * A horizontal stroke (`across`) is the elbow into a child.
 */
function TreeLine({
  x,
  top = "edge",
  bottom = "edge",
  across,
}: {
  x: number;
  top?: "edge" | "middle" | "title";
  bottom?: "edge" | "middle";
  across?: number;
}) {
  if (across !== undefined) {
    return <span aria-hidden="true" data-tree-line="elbow" className="pointer-events-none absolute top-1/2 h-px bg-border-strong" style={{ left: x, width: across }} />;
  }
  return (
    <span
      aria-hidden="true"
      data-tree-line=""
      className={cn(
        "pointer-events-none absolute w-px bg-border-strong",
        top === "edge" ? "top-0" : top === "middle" ? "top-1/2" : "top-[17px] max-md:top-[18px]",
        bottom === "edge" ? "-bottom-px" : "bottom-1/2",
      )}
      style={{ left: x }}
    />
  );
}

/**
 * A row's fold, in front of its title: the tree's own chevron.
 *
 * A button inside the row's link, so it keeps the click to itself; its hit
 * area reaches past the 12px glyph for a finger.
 */
function TreeChevron({ isOpen, label, onToggle }: { isOpen: boolean; label: string; onToggle: () => void }) {
  return (
    <button
      type="button"
      data-tree-toggle=""
      aria-expanded={isOpen}
      aria-label={label}
      title={label}
      onClick={(e) => {
        e.preventDefault();
        e.stopPropagation();
        onToggle();
      }}
      className="relative flex size-3 shrink-0 cursor-pointer items-center justify-center text-muted after:absolute after:-inset-2 hover:text-fg"
    >
      <CaretRightIcon className={cn("size-3 transition-transform", isOpen && "rotate-90")} />
    </button>
  );
}

/**
 * How many subagents a session has, on its meta line, and — folded — the
 * loudest of what they are doing: one of them running, asking or unread is
 * otherwise invisible from the list. Only says; the chevron folds.
 */
function SubagentCount({ list, isOpen }: { list: readonly SessionChild[]; isOpen: boolean }) {
  const { t } = useTranslation();
  const tally = useMemo(() => childTally(list), [list]);
  const label = t("{{n}} subagents", { n: tally.total });
  return (
    <span data-subagent-count="" title={label} aria-label={label} className="flex h-4 shrink-0 items-center gap-1 font-mono text-2xs text-muted tabular-nums">
      <RobotIcon className="size-3 shrink-0" />
      {tally.total}
      {!isOpen && tally.working > 0 && <LiveDot className="bg-ok" title={t("{{n}} subagents working", { n: tally.working })} />}
      {!isOpen && tally.waiting > 0 && (
        <span data-signal="warn" className="font-semibold text-warn-fg" title={t("{{n}} subagents asking you", { n: tally.waiting })}>?</span>
      )}
      {!isOpen && tally.unread > 0 && <UnreadMark title={t("{{n}} subagents unread", { n: tally.unread })} />}
    </span>
  );
}

/**
 * One subagent under its session: a single line on the tree, its connector
 * branching off its parent's line (`├`, or `└` for the last), with the lines
 * of the levels above running on past it wherever they still have a sibling
 * to reach.
 *
 * A Codex subagent is a thread of its own and opens as a session; a Claude one
 * lives in its session's directory and opens under it. Either way, its page
 * leads back here.
 */
export const SessionChildRow = memo(function SessionChildRow({
  child,
  root,
  depth,
  expandKey,
  isOpen,
  nested,
  onToggle,
  machine,
  remote,
  last,
  through,
}: {
  child: SessionChild;
  root: SessionSummary;
  depth: number;
  expandKey: string;
  isOpen: boolean;
  /** Its session sits under a directory heading. */
  nested: boolean;
  onToggle: (expandKey: string, remote: boolean) => void;
  machine?: MachineKey;
  /** Another device's (its fold is not written down). */
  remote: boolean;
  /** The last of its siblings. */
  last: boolean;
  /** Whether each level above it still runs on past it. */
  through: readonly boolean[];
}) {
  const { t } = useTranslation();
  const own = treeLineX(nested, depth);
  const link: { to: string; params: Record<string, string> } =
    child.kind === "thread"
      ? { to: "/sessions/$source/$id", params: { source: root.source, id: child.id } }
      : { to: "/sessions/$source/$id/agents/$agentId", params: { source: root.source, id: root.id, agentId: child.id } };
  return (
    <MachineLink
      {...link}
      machine={machine}
      data-subagent-row={child.kind}
      title={child.role ? `${child.name} · ${child.role}` : child.name}
      className={cn(
        "relative mx-2 mb-px flex h-6.75 items-center gap-1.5 rounded-sm pr-2.5 [-webkit-touch-callout:default] hover:bg-hover max-md:h-8.75",
        nested && "before:pointer-events-none before:absolute before:inset-y-0 before:-bottom-px before:left-4 before:w-px before:bg-border",
      )}
      style={{ paddingLeft: own + 10 }}
      activeOptions={{ exact: true }}
      activeProps={{ className: "!bg-selected" }}
    >
      {through.map((runs, level) => (runs ? <TreeLine key={level} x={treeLineX(nested, level + 1)} /> : null))}
      <TreeLine x={own} bottom={last ? "middle" : "edge"} />
      <TreeLine x={own} across={9} />
      {isOpen && child.children.length > 0 && <TreeLine x={treeLineX(nested, depth + 1)} top="middle" />}
      {child.children.length > 0 ? (
        <TreeChevron
          isOpen={isOpen}
          label={t(isOpen ? "hide {{n}} subagents" : "show {{n}} subagents", { n: child.children.length })}
          onToggle={() => onToggle(expandKey, remote)}
        />
      ) : (
        <span aria-hidden="true" className="size-3 shrink-0" />
      )}
      <ChildStatusMark status={child.status} />
      <span className={cn("min-w-0 flex-1 truncate text-xs text-fg max-md:font-sans max-md:text-[13px]", child.unread && "font-semibold")}>{child.name}</span>
      {child.role && <span className="max-w-[30%] shrink-0 truncate font-mono text-2xs text-faint">{child.role}</span>}
      {child.unread && <UnreadMark title={t("not read yet")} />}
      <span className="shrink-0 font-mono text-2xs text-faint">
        <RelativeTime iso={child.updatedAt} />
      </span>
    </MachineLink>
  );
}, (prev, next) =>
  prev.child === next.child &&
  prev.root === next.root &&
  prev.depth === next.depth &&
  prev.expandKey === next.expandKey &&
  prev.isOpen === next.isOpen &&
  prev.nested === next.nested &&
  prev.onToggle === next.onToggle &&
  prev.machine === next.machine &&
  prev.remote === next.remote &&
  prev.last === next.last &&
  prev.through.length === next.through.length &&
  prev.through.every((runs, i) => runs === next.through[i]),
);

/** A machine's unfolded sessions and subagents ([`expandKey`]); folded is the default. */
const EXPANDED_AGENTS = "sessions.expandedAgents";

/** How many unfolds are remembered: the oldest go first, and a fold forgotten is only folded again. */
const EXPANDED_LIMIT = 200;

/** Other devices' unfolds, in a list of several devices': for this page only, as [`remoteCollapsed`]. */
const remoteExpanded = new Set<string>();

function loadExpanded(machine: MachineKey): Set<string> {
  const out = new Set(remoteExpanded);
  try {
    const raw = readMachineItem(safeLocalStorage(), machine, EXPANDED_AGENTS);
    if (raw) for (const key of JSON.parse(raw) as string[]) out.add(key);
  } catch {
    // corrupted storage: start folded
  }
  return out;
}

/** The folded directories of a machine's list (`rh.sessions.collapsedDirs` on the local machine, as it always was). */
const COLLAPSED_DIRS = "sessions.collapsedDirs";

/**
 * Other devices' folded projects, in a list of several devices' (S1-7): for
 * this page only — their paths are not written down on this device.
 */
const remoteCollapsed = new Set<string>();

function loadCollapsedDirs(machine: MachineKey): Set<string> {
  const out = new Set(remoteCollapsed);
  try {
    const raw = readMachineItem(safeLocalStorage(), machine, COLLAPSED_DIRS);
    if (raw) for (const key of JSON.parse(raw) as string[]) out.add(key);
  } catch {
    // corrupted storage: start expanded
  }
  return out;
}

function GroupHeaderMenu({
  dir,
  list,
  device,
  onNewSessionHere,
  onArchiveFolder,
}: {
  dir: string;
  list: SessionSummary[];
  device: string | null;
  onNewSessionHere: (dir: string) => void;
  onArchiveFolder: (dir: string, sessions: SessionSummary[]) => void;
}) {
  const { t } = useTranslation();
  const realDir = dir !== NO_PROJECT;
  return (
    <ContextMenuContent>
      {realDir && !device && <ContextMenuItem onClick={() => onNewSessionHere(dir)}>{t("new session here")}</ContextMenuItem>}
      {!device && (
        <ContextMenuItem danger onClick={() => onArchiveFolder(dir, list)}>
          {t("archive all ({{n}})", { n: list.length })}
        </ContextMenuItem>
      )}
      {device && <ContextMenuItem disabled>{t("read-only here: this session is on another device")}</ContextMenuItem>}
    </ContextMenuContent>
  );
}

export const GroupHeader = memo(function GroupHeader({
  dir,
  collapseKey,
  list,
  isOpen,
  onToggle,
  device = null,
  ctxRowKey,
  menuOpen = false,
}: {
  dir: string;
  /** Still `owned:`-prefixed, so folds saved before the split went away survive. */
  collapseKey: string;
  list: SessionSummary[];
  isOpen: boolean;
  /** `remote`: another device's project (its fold is not written down). */
  onToggle: (collapseKey: string, remote: boolean) => void;
  /** Another device's project, in a list of several devices': its name (nothing can be done to it from here). */
  device?: string | null;
  /** Key used by the shared list-level context menu to identify this heading. */
  ctxRowKey?: string;
  /** Whether the shared context menu is currently open for this heading. */
  menuOpen?: boolean;
}) {
  const { t } = useTranslation();
  const realDir = dir !== NO_PROJECT;
  // Always shown, open or folded: the heading is where a long list is read
  // first, and a folded one is otherwise the only place this survives at all.
  const inside = groupAttention(list);
  const background = list.reduce((n, row) => hasBackgroundTasks(row) ? n + 1 : n, 0);
  return (
    <button
      type="button"
      onClick={() => onToggle(collapseKey, !!device)}
      aria-expanded={isOpen}
      data-ctx-row={ctxRowKey}
      data-popup-open={menuOpen ? "" : undefined}
      className="relative mx-2 mb-1 flex h-7 w-[calc(100%-1rem)] cursor-pointer items-center gap-1.5 rounded-sm bg-bg pr-2 pl-3 text-left hover:bg-card hover:shadow-[inset_0_0_0_1px_var(--color-border-strong)] data-[popup-open]:bg-card data-[popup-open]:shadow-[inset_0_0_0_1px_var(--color-border-strong)]"
    >
      {/* The heading's own edge: the strongest state inside while folded;
          open, its rows speak for themselves and the heading stays quiet. */}
      {!isOpen && EDGE_CLASS[inside.strongest] && (
        <span
          aria-hidden="true"
          data-edge={inside.strongest}
          className={cn("pointer-events-none absolute inset-y-1 left-0 w-[2px]", EDGE_CLASS[inside.strongest])}
        />
      )}
      <CaretRightIcon className={`size-3 shrink-0 text-faint transition-transform ${isOpen ? "rotate-90" : ""}`} />
      <FolderIcon weight="fill" className="size-3.5 shrink-0 text-faint" />
      <span data-label="" className="truncate text-xs font-semibold text-fg" title={dir}>{realDir ? basename(dir) : dir}</span>
      {device && <span data-group-device="" className="max-w-[40%] shrink-0 truncate font-mono text-2xs text-faint">{device}</span>}
      <span className="ml-auto flex shrink-0 items-center gap-1.5">
        {inside.asking > 0 && (
          <span
            data-activity="asking" data-signal="warn" className="inline-flex h-4 items-center rounded-sm bg-warn px-1 font-mono text-[10px] leading-none font-semibold tabular-nums text-on-signal"
            title={t("{{n}} asking you", { n: inside.asking })}
          >
            {inside.asking}
          </span>
        )}
        {inside.working > 0 && (
          <span
            data-activity="working" data-signal="ok" className="inline-flex h-4 items-center gap-1 rounded-sm px-1 font-mono text-[10px] leading-none tabular-nums text-ok shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--color-ok)_60%,transparent)]"
            title={t("{{n}} working", { n: inside.working })}
          >
            <LiveDot className="bg-ok" />
            {inside.working}
          </span>
        )}
        {background > 0 && <BackgroundCount unit="sessions" count={background} />}
        <UnreadPill count={inside.unread} />
        <span className="min-w-4 px-1 text-center font-mono text-2xs tabular-nums text-faint">{list.length}</span>
      </span>
    </button>
  );
}, (prev, next) =>
  prev.dir === next.dir &&
  prev.collapseKey === next.collapseKey &&
  prev.isOpen === next.isOpen &&
  prev.onToggle === next.onToggle &&
  prev.device === next.device &&
  prev.ctxRowKey === next.ctxRowKey &&
  prev.menuOpen === next.menuOpen &&
  prev.list.length === next.list.length &&
  prev.list.every((s, i) => s === next.list[i]),
);

function ctxKeyFromTarget(target: EventTarget | null): string | null {
  return target instanceof Element ? (target.closest<HTMLElement>("[data-ctx-row]")?.dataset.ctxRow ?? null) : null;
}

function findMenuRow(rows: readonly SessionListRow[], machine: MachineKey, key: string): SessionListRow | null {
  for (let i = 0; i < rows.length; i++) {
    const row = rows[i]!;
    if ((row.type === "session" || row.type === "header") && rowKey(row, machine) === key) return row;
  }
  return null;
}

function rowEstimateSize(row: SessionListRow | undefined): number {
  return row?.type === "session" ? 53 : row?.type === "child" ? 28 : 32;
}
export const SESSION_LIST_SCROLLER_CLASS = "min-h-0 flex-1 overflow-y-auto py-1 scroll-py-1";

const EMPTY_ROWS: SessionListRow[] = [];

/**
 * Virtualized sidebar list with a single shared `<ContextMenu>` root.
 *
 * Memoized apart from `SessionsPanel`'s filter input state `q` so urgent
 * keystrokes repaint `<Input>` without reconciling the virtualizer or rows,
 * while `deferredQ` updates this list smoothly.
 */
const SessionVirtualList = memo(function SessionVirtualList({
  rows,
  hasModel,
  isPending,
  isError,
  emptyText,
  machine,
  query,
  grouped,
  shown,
  unified,
  nameOf,
  toggleDir,
  toggleExpanded,
  pinPending,
  onPin,
  onRename,
  onArchive,
  onNewSessionHere,
  onArchiveFolder,
}: {
  rows: SessionListRow[];
  hasModel: boolean;
  isPending: boolean;
  isError: boolean;
  emptyText: string;
  machine: MachineKey;
  query: string;
  grouped: boolean;
  shown: DeviceChoice;
  unified: boolean;
  nameOf: (key: MachineKey) => string;
  toggleDir: (key: string, remote: boolean) => void;
  toggleExpanded: (key: string, remote: boolean) => void;
  pinPending: boolean;
  onPin: (session: SessionSummary) => void;
  onRename: (session: SessionSummary) => void;
  onArchive: (session: SessionSummary) => void;
  onNewSessionHere: (dir: string) => void;
  onArchiveFolder: (dir: string, list: SessionSummary[]) => void;
}) {
  const { t } = useTranslation();
  const listRef = useRef<HTMLDivElement>(null);
  const rowsRef = useRef(rows);
  const machineRef = useRef(machine);
  useLayoutEffect(() => {
    rowsRef.current = rows;
    machineRef.current = machine;
  }, [rows, machine]);

  // Keep key/size arrays referentially identical whenever a live delta updates
  // row payloads without changing key order, so `@tanstack/virtual-core`'s
  // `getMeasurementOptions` stays cached across both scrolls and in-place deltas.
  const stableOrderRef = useRef<{ keys: string[]; sizes: number[] }>({ keys: [], sizes: [] });
  const { keys: stableKeys, sizes: stableSizes } = useMemo(() => {
    const prev = stableOrderRef.current;
    let same = rows.length === prev.keys.length;
    if (same) {
      for (let i = 0; i < rows.length; i++) {
        if (rowKey(rows[i]!, machine) !== prev.keys[i] || rowEstimateSize(rows[i]) !== prev.sizes[i]) {
          same = false;
          break;
        }
      }
    }
    if (same) return prev;
    const keys = new Array<string>(rows.length);
    const sizes = new Array<number>(rows.length);
    for (let i = 0; i < rows.length; i++) {
      keys[i] = rowKey(rows[i]!, machine);
      sizes[i] = rowEstimateSize(rows[i]);
    }
    const next = { keys, sizes };
    stableOrderRef.current = next;
    return next;
  }, [rows, machine]);

  const [menuRowKey, setMenuRowKey] = useState<string | null>(null);
  const pendingMenuKeyRef = useRef<string | null>(null);
  const eventMenuKeysRef = useRef(new WeakMap<Event, string | null>());

  const activeMenuRow = menuRowKey !== null ? findMenuRow(rows, machine, menuRowKey) : null;
  const activeMenuOpen = activeMenuRow !== null;

  const handleContextMenuCapture = useCallback((e: React.MouseEvent<HTMLDivElement>) => {
    const key = ctxKeyFromTarget(e.target);
    eventMenuKeysRef.current.set(e.nativeEvent, key);
    pendingMenuKeyRef.current = key;
    if (!key) {
      // Non-menu areas (subagent links, list whitespace, spinner, notices):
      // stop propagation before Base UI's React trigger and document bubble
      // handler run so the browser's native context menu stays intact.
      e.stopPropagation();
      e.nativeEvent.stopPropagation();
    }
  }, []);

  const handleTouchStartCapture = useCallback((e: React.TouchEvent<HTMLDivElement>) => {
    const key = ctxKeyFromTarget(e.target);
    eventMenuKeysRef.current.set(e.nativeEvent, key);
    pendingMenuKeyRef.current = key;
  }, []);

  const handleMenuOpenChange = useCallback(
    (nextOpen: boolean, details: { event?: Event; cancel: () => void }) => {
      if (!nextOpen) {
        pendingMenuKeyRef.current = null;
        setMenuRowKey(null);
        return;
      }
      // Prefer the per-event key recorded at capture time (even when null) so a
      // delayed 500ms long-press timer on a non-menu area can never fall back to
      // a stale pendingMenuKeyRef written by another row's contextmenu.
      const ev = details.event;
      const key =
        ev && eventMenuKeysRef.current.has(ev)
          ? eventMenuKeysRef.current.get(ev)!
          : (ctxKeyFromTarget(ev?.target ?? null) ?? pendingMenuKeyRef.current);
      const target = key ? findMenuRow(rowsRef.current, machineRef.current, key) : null;
      if (key && target) {
        setMenuRowKey(key);
      } else {
        details.cancel();
        setMenuRowKey(null);
      }
    },
    [],
  );

  const getScrollElement = useCallback(() => listRef.current, []);
  const estimateSize = useCallback((i: number) => stableSizes[i] ?? 53, [stableSizes]);
  const getItemKey = useCallback((i: number) => stableKeys[i]!, [stableKeys]);
  const virtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement,
    estimateSize,
    overscan: 12,
    getItemKey,
  });

  const scrollMountedRef = useRef(false);
  useEffect(() => {
    if (!scrollMountedRef.current) {
      scrollMountedRef.current = true;
      return;
    }
    if (listRef.current) {
      listRef.current.scrollTop = 0;
      listRef.current.scrollTo?.(0, 0);
    }
    virtualizer.scrollToOffset(0);
  }, [query, shown, grouped, virtualizer]);

  const triggerDiv = useMemo(
    () => (
      <div
        ref={listRef}
        onContextMenuCapture={handleContextMenuCapture}
        onTouchStartCapture={handleTouchStartCapture}
        className={SESSION_LIST_SCROLLER_CLASS}
      />
    ),
    [handleContextMenuCapture, handleTouchStartCapture],
  );

  return (
    <ContextMenu open={activeMenuOpen} onOpenChange={handleMenuOpenChange}>
      <ContextMenuTrigger render={triggerDiv}>
        {isPending && <Spinner />}
        {isError && <div data-signal="failed" className="p-3 text-2xs text-danger">{t("failed to load sessions")}</div>}
        {hasModel && rows.length > 0 && (
          <div style={{ height: virtualizer.getTotalSize(), position: "relative" }}>
            {virtualizer.getVirtualItems().map((vi) => {
              const row = rows[vi.index]!;
              const key = String(vi.key);
              const isMenuTarget = activeMenuOpen && menuRowKey === key;
              return (
                <div
                  key={vi.key}
                  data-index={vi.index}
                  ref={virtualizer.measureElement}
                  style={{
                    position: "absolute",
                    top: 0,
                    left: 0,
                    width: "100%",
                    transform: `translateY(${vi.start}px)`,
                  }}
                >
                  {row.type === "header" ? (
                    <GroupHeader
                      dir={row.dir}
                      collapseKey={row.collapseKey}
                      list={row.list}
                      isOpen={row.isOpen}
                      onToggle={toggleDir}
                      device={row.machine && row.machine !== machine ? nameOf(row.machine) : null}
                      ctxRowKey={key}
                      menuOpen={isMenuTarget}
                    />
                  ) : row.type === "child" ? (
                    <SessionChildRow
                      child={row.child}
                      root={row.root}
                      depth={row.depth}
                      expandKey={row.expandKey}
                      isOpen={row.isOpen}
                      nested={grouped && shown !== "needs" && !row.root.pinned}
                      onToggle={toggleExpanded}
                      machine={row.machine}
                      remote={!!row.machine && row.machine !== machine}
                      last={row.last}
                      through={row.through}
                    />
                  ) : (
                    <SessionRow
                      session={row.session}
                      dirLabel={row.dirLabel}
                      nested={grouped && shown !== "needs" && !row.session.pinned}
                      machine={row.machine}
                      device={unified && row.machine && row.machine !== machine ? nameOf(row.machine) : null}
                      // Only this list's own device's rows can be changed from here
                      // (pin, rename, archive go to its server, `api`): any other
                      // device's row is read-only, whatever its runtime says.
                      readOnly={!!row.machine && row.machine !== machine}
                      expandKey={row.expandKey}
                      isOpen={row.isOpen}
                      onToggleChildren={toggleExpanded}
                      ctxRowKey={key}
                      menuOpen={isMenuTarget}
                    />
                  )}
                </div>
              );
            })}
          </div>
        )}
        {hasModel && rows.length === 0 && (
          <div className="p-3 text-2xs text-faint">{emptyText}</div>
        )}
      </ContextMenuTrigger>
      {activeMenuRow?.type === "session" ? (
        <SessionRowMenu
          session={activeMenuRow.session}
          readOnly={!!activeMenuRow.machine && activeMenuRow.machine !== machine}
          pinPending={pinPending}
          onPin={onPin}
          onRename={onRename}
          onArchive={onArchive}
        />
      ) : activeMenuRow?.type === "header" ? (
        <GroupHeaderMenu
          dir={activeMenuRow.dir}
          list={activeMenuRow.list}
          device={activeMenuRow.machine && activeMenuRow.machine !== machine ? nameOf(activeMenuRow.machine) : null}
          onNewSessionHere={onNewSessionHere}
          onArchiveFolder={onArchiveFolder}
        />
      ) : null}
    </ContextMenu>
  );
});

const selectHomeRows = (state: GlobalFeedState) => state.sessions;

/**
 * Whether the list is several devices' as one (the local app whose gateway
 * shows other devices, S1-7), and those devices — this one first. On
 * droppen.app every device keeps its own list (its pages, `/m/<device>/…`).
 */
export function useUnifiedDevices(): { unified: boolean; devices: readonly MachineInfo[] } {
  const devices = useShellDevices();
  const gateway = useStore(gatewayShellStore());
  return { unified: gateway !== null && devices.length > 1, devices };
}

export type ArchiveCleanupFields = {
  cancelledScheduledTasks?: string[];
  terminatedChildren?: string[];
  survivingChildren?: string[];
  forceKilled?: string | string[] | null;
};

/** Summarize any scheduled tasks, force-stopped stuck processes, or child processes cleaned up on archive. */
export function formatArchiveCleanup(
  result: ArchiveCleanupFields | undefined,
  t: (key: string, opts?: Record<string, unknown>) => string,
): string | null {
  const parts: string[] = [];
  if (result?.cancelledScheduledTasks?.length) {
    parts.push(
      t("cancelled scheduled tasks: {{list}}", {
        list: result.cancelledScheduledTasks.join(", "),
      }),
    );
  }
  const forceKilledList = Array.isArray(result?.forceKilled)
    ? result.forceKilled.filter(Boolean)
    : result?.forceKilled
      ? [result.forceKilled]
      : [];
  if (forceKilledList.length) {
    parts.push(
      t("force-stopped stuck process: {{list}}", {
        list: forceKilledList.join("; "),
      }),
    );
  }
  if (result?.terminatedChildren?.length) {
    parts.push(
      t("stopped child processes: {{list}}", {
        list: result.terminatedChildren.join("; "),
      }),
    );
  }
  if (result?.survivingChildren?.length) {
    parts.push(
      t("child processes still running: {{list}}", {
        list: result.survivingChildren.join("; "),
      }),
    );
  }
  return parts.length > 0 ? t("archived ({{details}})", { details: parts.join(" · ") }) : null;
}

/** Merge cleanup fields across multiple archive responses (e.g. batch folder archive). */
export function mergeArchiveCleanups(results: Array<ArchiveCleanupFields | undefined>): ArchiveCleanupFields {
  const cancelledScheduledTasks: string[] = [];
  const terminatedChildren: string[] = [];
  const survivingChildren: string[] = [];
  const forceKilled: string[] = [];
  for (const r of results) {
    if (r?.cancelledScheduledTasks?.length) cancelledScheduledTasks.push(...r.cancelledScheduledTasks);
    if (r?.terminatedChildren?.length) terminatedChildren.push(...r.terminatedChildren);
    if (r?.survivingChildren?.length) survivingChildren.push(...r.survivingChildren);
    if (Array.isArray(r?.forceKilled)) {
      forceKilled.push(...r.forceKilled.filter(Boolean));
    } else if (r?.forceKilled) {
      forceKilled.push(r.forceKilled);
    }
  }
  return {
    cancelledScheduledTasks,
    terminatedChildren,
    survivingChildren,
    ...(forceKilled.length ? { forceKilled } : {}),
  };
}

/** Notify the mounted sessions sidebar strip of a session-level cleanup notice. */
export function emitSessionNotice(message: string, signal: NoticeSignal = "warn", copyValue?: string) {
  if (typeof window === "undefined") return;
  window.dispatchEvent(new CustomEvent("droppen:session-notice", { detail: { message, signal, copyValue } }));
}

export function SessionsLayout() {
  const machine = useMachine();
  const home = useHomeMachine();
  const { unified, devices } = useUnifiedDevices();
  // On phones only one column fits: list, or the open session (the home's or another machine's route).
  const { source: openSource, id: openId } = useParams({ strict: false }) as { source?: string; id?: string };
  // A session about to be started is a session view too.
  const starting = useSectionPath() === "/sessions/new";
  const detailOpen = (!!openSource && !!openId) || starting;
  // Several devices' list is the home's — its prefs, its folds, its feed —
  // whichever device's session is open beside it.
  return (
    <>
      <MachineView machine={unified ? home : machine}>
        <SessionsPanel detailOpen={detailOpen} unified={unified} devices={devices} />
      </MachineView>
      <Content className={detailOpen ? "" : "max-md:hidden"}>
        <Outlet />
      </Content>
    </>
  );
}

function SessionsPanel({ detailOpen, unified, devices }: { detailOpen: boolean; unified: boolean; devices: readonly MachineInfo[] }) {
  const api = useApi();
  const machine = useMachine();
  const { t, i18n } = useTranslation();
  const [q, setQ] = useState("");
  const deferredQ = useDeferredValue(q);
  const navigate = useMachineNavigate();

  // Failures used to go to `window.alert`, a modal the user has to dismiss
  // before they can look at anything — including the row that failed. A strip
  // under the header says the same thing without taking the app away.
  const [notice, setNoticeState] = useState<{ message: string; signal: NoticeSignal; copyValue?: string } | null>(null);
  const setNotice = useCallback((message: string | null, signal: NoticeSignal = "failed", copyValue?: string) => {
    setNoticeState(message ? { message, signal, copyValue } : null);
  }, []);
  useEffect(() => {
    const onNotice = (e: Event) => {
      const detail = (e as CustomEvent<{ message?: string; signal?: NoticeSignal; copyValue?: string }>).detail;
      if (detail?.message) setNotice(detail.message, detail.signal ?? "warn", detail.copyValue);
    };
    window.addEventListener("droppen:session-notice", onNotice);
    return () => window.removeEventListener("droppen:session-notice", onNotice);
  }, [setNotice]);
  const pin = useSessionPin((err) => setNotice(t("pin failed: {{msg}}", { msg: errorText(err) })));

  const queryClient = useQueryClient();
  const archiveSession = useArchiveSession<SessionSummary>({
    onSuccess: (result, { meta: s }) => {
      const cleanup = formatArchiveCleanup(result, t);
      if (cleanup) setNotice(cleanup, "warn");
      // The global feed pushes the list change; just leave a dead detail view.
      if (location.pathname.includes(s.id)) void navigate({ to: "/sessions" });
    },
    onError: (err) => setNotice(t("archive failed: {{msg}}", { msg: errorText(err) })),
  });
  const { agreed } = useArchiveNotice();
  const archive = async (s: SessionSummary) => {
    if (await agreed([s], undefined, { title: s.title ?? t("archive session"), confirmLabel: t("archive"), danger: true })) archiveSession.mutate({ source: s.source, id: s.id, meta: s });
  };

  const [renameTarget, setRenameTarget] = useState<RenameTarget | null>(null);
  // Stable so memoized rows don't re-render on every keystroke in the filter.
  const openRename = useCallback(
    (session: SessionSummary) =>
      setRenameTarget({ source: session.source, id: session.id, title: session.title }),
    [],
  );

  const archiveFolder = useCallback(async (dir: string, list: SessionSummary[]) => {
    if (!(await agreed(list, t('Archive all {{n}} sessions under "{{dir}}"?', { n: list.length, dir: basename(dir) }), { title: t("archive all ({{n}})", { n: list.length }), confirmLabel: t("archive"), danger: true }))) return;
    const results = await Promise.allSettled(
      list.map((s) =>
        api
          .POST("/api/sessions/{source}/{id}/archive", {
            params: { path: { source: s.source, id: s.id } },
          })
          .then((res) => {
            if (res.error) throw new Error(res.error.error);
            return res.data;
          }),
      ),
    );
    const failed = results.filter((r) => r.status === "rejected").length;
    if (results.some((r) => r.status === "fulfilled")) {
      void queryClient.invalidateQueries({ queryKey: mq(machine, "composer-prefs") });
      for (let i = 0; i < list.length; i++) {
        if (results[i]?.status === "fulfilled") {
          const s = list[i]!;
          void queryClient.invalidateQueries({ queryKey: mq(machine, "composer-prefs-session", s.source, s.id) });
        }
      }
    }
    const merged = mergeArchiveCleanups(
      results.flatMap((r) => (r.status === "fulfilled" ? [r.value] : [])),
    );
    const cleanup = formatArchiveCleanup(merged, t);
    if (failed) {
      const failText = t("{{failed}}/{{total}} sessions failed to archive", { failed, total: list.length });
      setNotice(cleanup ? `${failText} · ${cleanup}` : failText, "failed");
    } else if (cleanup) {
      setNotice(cleanup, "warn");
    }
  }, [agreed, api, t]);

  const handleArchiveFolder = useCallback(
    (dir: string, list: SessionSummary[]) => {
      void archiveFolder(dir, list);
    },
    [archiveFolder],
  );

  // On this list's device: the empty session view, in the content column.
  const startNewSession = useOpenNewSession();
  const newSessionKeys = useNewSessionShortcut();
  const openNewSession = useCallback(
    (cwd: string | null) => startNewSession({ machine, ...(cwd ? { cwd } : {}) }),
    [startNewSession, machine],
  );

  const { data: prefs } = usePrefs();
  const grouped = prefs?.sessionGrouping === "directory";

  // Folding state lives here so the flattened row model can honor it. The keys
  // are the model's to shape; this only stores what it is handed.
  const [collapsedDirs, setCollapsedDirs] = useState<Set<string>>(() => loadCollapsedDirs(machine));
  const toggleDir = useCallback((key: string, remote: boolean) => {
    setCollapsedDirs((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      if (remote) {
        // Another device's: kept for this page only.
        if (next.has(key)) remoteCollapsed.add(key);
        else remoteCollapsed.delete(key);
        return next;
      }
      try {
        writeMachineItem(safeLocalStorage(), machine, COLLAPSED_DIRS, JSON.stringify([...next].filter((k) => !remoteCollapsed.has(k))));
      } catch {
        // storage full/blocked: state still works for this session
      }
      return next;
    });
  }, [machine]);

  const [expanded, setExpanded] = useState<Set<string>>(() => loadExpanded(machine));
  const toggleExpanded = useCallback((key: string, remote: boolean) => {
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      if (remote) {
        if (next.has(key)) remoteExpanded.add(key);
        else remoteExpanded.delete(key);
        return next;
      }
      try {
        const own = [...next].filter((k) => !remoteExpanded.has(k)).slice(-EXPANDED_LIMIT);
        writeMachineItem(safeLocalStorage(), machine, EXPANDED_AGENTS, JSON.stringify(own));
      } catch {
        // storage full/blocked: state still works for this session
      }
      return next;
    });
  }, [machine]);

  // The global feed streams both scopes — that is the server's one-stream
  // design, not something this view asks for — and the model drops the external
  // half. The detail route still wants those rows.
  const allSessions = useFeedSessions();
  const failed = useFeedFailed();
  const settings = useFeedSettings();
  const homeDir = settings?.homeDir ?? "";

  // Several devices (S1-7): this one's rows from its feed, the others' from
  // their copies; what needs you across all of them; which to show. Reuse
  // `allSessions` directly instead of subscribing to the same store twice.
  const live = useMemo<DeviceSessions>(() => ({ machine, rows: allSessions, from: "live", asOf: null }), [machine, allSessions]);
  const lists = useDeviceSessions(unified ? live : null, unified);
  const needs = useMemo(() => needsYou(unified ? lists : []), [unified, lists]);
  const [choice, setChoiceState] = useState<DeviceChoice>(loadDeviceChoice);
  const setChoice = useCallback((next: DeviceChoice) => {
    setChoiceState(next);
    saveDeviceChoice(next);
  }, []);
  // A choice that is not there (any more) shows every device.
  const shown: DeviceChoice =
    choice === "needs" ? (needs.entries.length > 0 ? "needs" : "all") : choice === "all" || devices.some((d) => d.key === choice) ? choice : "all";
  const infoOf = useMemo(() => new Map(devices.map((d) => [d.key, d])), [devices]);
  const nameOf = useCallback((key: MachineKey) => (infoOf.has(key) ? deviceLabel(infoOf.get(key)!, t) : key), [infoOf, t]);
  const singleModel = useMemo(
    () =>
      unified || allSessions === null
        ? null
        : buildSessionList({
            sessions: allSessions,
            source: "all",
            query: deferredQ,
            grouped,
            collapsedDirs,
            expanded,
            homeDir,
          }),
    [unified, allSessions, deferredQ, grouped, collapsedDirs, expanded, homeDir],
  );
  const deviceModel = useMemo(() => {
    if (!unified) return null;
    if (shown === "needs") {
      const needle = deferredQ.trim().toLowerCase();
      const rows: SessionListRow[] = needs.entries
        .filter((e) => matchesQuery(e.row, needle))
        .map((e) => ({ type: "session", session: e.row, dirLabel: e.row.cwd ? basename(e.row.cwd) : null, machine: e.ref.machine }));
      return { rows, ownedShown: rows.length, ownedTotal: rows.length };
    }
    const homeDirOf = (key: MachineKey) =>
      key === machine ? homeDir : (gatewayShell()?.machine(key)?.mirror.status?.state?.settings?.homeDir as string | undefined) ?? "";
    return buildDeviceList({
      lists: lists.map((l) => ({ machine: l.machine, rows: l.rows, homeDir: homeDirOf(l.machine) })),
      home: machine,
      device: shown,
      query: deferredQ,
      grouped,
      collapsedDirs,
      expanded,
    });
  }, [unified, shown, needs, lists, deferredQ, grouped, collapsedDirs, expanded, machine, homeDir]);
  const model = unified ? deviceModel : singleModel;
  const shownInfo = shown !== "all" && shown !== "needs" && shown !== LOCAL ? infoOf.get(shown) : undefined;
  // Loading until a try to connect has failed: a ticket, an upgrade and the server's `hello` all take a moment.
  const isPending = model === null && !failed;
  const isError = model === null && failed;
  const rows: SessionListRow[] = model?.rows ?? EMPTY_ROWS;
  // "Yet" only when nothing narrows the list: a filter or a device pick that
  // matches nothing is not an empty device.
  const emptyText = deferredQ.trim() || (unified && shown !== "all") ? t("no sessions match") : t("no sessions yet");

  return (
    <>
      <Panel collapseKey="sessions" className={detailOpen ? "max-md:hidden" : ""}>
        <PanelHeader
          title={t("Sessions")}
          extra={
            <span className="flex items-center gap-1.5">
              <span className="font-mono text-2xs text-faint">
                {model ? `${model.ownedShown}/${model.ownedTotal}` : "…"}
              </span>
              <button
                type="button"
                title={`${t("new session")} (${newSessionKeys})`}
                aria-label={t("new session")}
                onClick={() => openNewSession(null)}
                className="flex size-5 items-center justify-center rounded-sm text-muted hover:bg-hover hover:text-fg"
              >
                <PlusIcon className="size-3.5" />
              </button>
            </span>
          }
        />
        {notice && <NoticeBar role={notice.copyValue ? "status" : undefined} signal={notice.signal} message={notice.message} copyValue={notice.copyValue} onDismiss={() => setNotice(null)} />}
        {/* The Droppen app's first-run guide: unfinished, or never started with no AI tool ready. */}
        <SetupBars />
        {/* On a phone the list is the page: the first-run card leads it (local page only). */}
        <LinkFirstRun className="m-2 mb-0 md:hidden" />
        <div className="flex shrink-0 flex-col gap-1.5 p-2">
          <Input placeholder={t("filter title / path…")} value={q} onChange={(e) => setQ(e.target.value)} />
          {unified && <DeviceFilterBar value={shown} onChange={setChoice} devices={devices} needs={needs.entries.length} />}
          {shownInfo && (
            <p data-testid="device-filter-note" className="flex min-w-0 items-center gap-1.5 font-mono text-2xs text-faint">
              {copyNote(shownInfo, t, i18n.language) && (
                <span data-signal={shownInfo.state === "offline" ? "offline" : undefined} className={shownInfo.state === "offline" ? "shrink-0 text-danger" : "shrink-0"}>
                  {copyNote(shownInfo, t, i18n.language)}
                </span>
              )}
              <span className="truncate">{t("read-only here: these sessions are on another device")}</span>
            </p>
          )}
        </div>
        <SessionVirtualList
          rows={rows}
          hasModel={model !== null}
          isPending={isPending}
          isError={isError}
          emptyText={emptyText}
          machine={machine}
          query={deferredQ}
          grouped={grouped}
          shown={shown}
          unified={unified}
          nameOf={nameOf}
          toggleDir={toggleDir}
          toggleExpanded={toggleExpanded}
          pinPending={pin.isPending}
          onPin={pin.mutate}
          onRename={openRename}
          onArchive={(session) => void archive(session)}
          onNewSessionHere={openNewSession}
          onArchiveFolder={handleArchiveFolder}
        />
      </Panel>
      <RenameSessionDialog target={renameTarget} onOpenChange={(o) => !o && setRenameTarget(null)} />
    </>
  );
}

/**
 * 「需要你 · 所有设备」 where no session is open yet, when the list holds
 * several devices (S1-7): asking first, then unread, then working — one row
 * opens that session on its device.
 */
function DevicesLedger({ devices }: { devices: readonly MachineInfo[] }) {
  const { t } = useTranslation();
  const home = useHomeMachine();
  const navigate = useMachineNavigate();
  const rows = useMachineFeedSelector(home, selectHomeRows);
  const live = useMemo<DeviceSessions>(() => ({ machine: home, rows, from: "live", asOf: null }), [home, rows]);
  const lists = useDeviceSessions(live);
  const needs = useMemo(() => needsYou(lists), [lists]);
  const names = useMemo(() => new Map(devices.map((d) => [d.key, deviceLabel(d, t)])), [devices, t]);
  return (
    <NeedsYouLedger
      needs={needs}
      nameOf={(key) => names.get(key) ?? key}
      readOnly={(key) => key !== home}
      onOpen={(entry) => void navigate({ to: "/sessions/$source/$id", machine: entry.ref.machine, params: { source: entry.ref.source, id: entry.ref.id } })}
      className="w-full max-w-4xl"
    />
  );
}

export function SessionsIndex() {
  const { t } = useTranslation();
  const { unified, devices } = useUnifiedDevices();
  const openNewSession = useOpenNewSession();
  const newSessionCta = (
    <button
      type="button"
      onClick={() => openNewSession()}
      className="mt-2 inline-flex h-8 w-fit items-center gap-1.5 border border-border-strong bg-bg px-3 font-mono text-2xs font-medium text-fg hover:bg-hover"
    >
      <PlusIcon className="size-3.5" />
      {t("new session")}
    </button>
  );
  if (unified) {
    return (
      <div data-testid="sessions-index-ledger" className="flex min-h-0 flex-1 flex-col items-center overflow-y-auto">
        <DevicesLedger devices={devices} />
        <div className="flex max-w-xs flex-col gap-2 p-6">
          <CapsLabel>{t("select a session")}</CapsLabel>
          <p className="text-[28px] leading-[1.05] font-semibold tracking-[-0.03em] text-fg">{t("pick one on the left, or start a new one.")}</p>
          {newSessionCta}
        </div>
      </div>
    );
  }
  return (
    <div className="flex flex-1 items-center justify-center p-6">
      <div className="flex max-w-xs flex-col gap-2">
        <CapsLabel>{t("select a session")}</CapsLabel>
        <p className="text-[28px] leading-[1.05] font-semibold tracking-[-0.03em] text-fg">{t("pick one on the left, or start a new one.")}</p>
        {newSessionCta}
        {/* A device never signed in to Droppen: 「登录 Droppen」 front and centre (local page only). */}
        <LinkFirstRun className="mt-6" />
      </div>
    </div>
  );
}
