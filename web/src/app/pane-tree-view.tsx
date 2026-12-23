import { Component, createContext, memo, useCallback, useContext, useEffect, useMemo, useRef, useState, type ErrorInfo, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useRouterState } from "@tanstack/react-router";
import type { components } from "@/api/schema";
import { paneAttention } from "@/features/sessions/session-attention";
import { feedRow, useMachineFeedSelector, type GlobalFeedState } from "./global-feed";
import { PaneBadgeContext, PaneFrame, PaneSeatContext, usePaneSeat, type PaneSeat } from "./pane-seat";
import { PaneVisibilityProvider } from "@/lib/pane-visibility";
import { LazyViewScopeProvider } from "@/components/lazy-boundary";
import { CANVAS } from "@/components/panel";
import { cn } from "@/lib/cn";
import { useHomeMachine, useOpenMachines } from "@/lib/machines/context";
import { isOpen } from "@/lib/machines/registry";
import type { MachineKey } from "@/lib/machines/key";
import { hasLeaf, paneMachine, treeMachines, type LeafNode, type PaneContent, type PaneNode, type PaneTreeApi, type SplitNode } from "./pane-tree";

/**
 * Whether the tree a pane is in shows more than one device: then every pane
 * says which device it is on (`docs/local-aggregator.md` §6.5), not only the
 * ones off the home.
 */
const PaneTreeMixedContext = createContext(false);

export function usePaneTreeMixed(): boolean {
  return useContext(PaneTreeMixedContext);
}

type SessionSummary = components["schemas"]["SessionSummary"];

function SplitDivider({
  split,
  onResize,
}: {
  split: SplitNode;
  onResize: (splitId: string, ratio: number) => void;
}) {
  const direction = split.direction;
  const cleanupRef = useRef<(() => void) | null>(null);
  useEffect(() => () => cleanupRef.current?.(), []);
  return (
    <div
      onPointerDown={(e) => {
        e.preventDefault();
        const container = e.currentTarget.parentElement;
        if (!container) return;
        cleanupRef.current?.();
        const rect = container.getBoundingClientRect();
        const total = direction === "row" ? rect.width : rect.height;
        const origin = direction === "row" ? rect.left : rect.top;
        const target = e.currentTarget;
        try {
          target.setPointerCapture(e.pointerId);
        } catch {
          // synthetic or stale pointer: dragging still works via listeners
        }
        let rafId: number | null = null;
        let pendingRatio: number | null = null;
        const flush = () => {
          rafId = null;
          if (pendingRatio !== null) {
            const r = pendingRatio;
            pendingRatio = null;
            onResize(split.id, r);
          }
        };
        const onMove = (ev: PointerEvent) => {
          const pos = direction === "row" ? ev.clientX : ev.clientY;
          if (total <= 0) return;
          pendingRatio = (pos - origin) / total;
          if (rafId === null) rafId = requestAnimationFrame(flush);
        };
        const detach = () => {
          if (rafId !== null) {
            cancelAnimationFrame(rafId);
            rafId = null;
          }
          target.removeEventListener("pointermove", onMove);
          target.removeEventListener("pointerup", onEnd);
          target.removeEventListener("pointercancel", onEnd);
          target.removeEventListener("lostpointercapture", onEnd);
          if (cleanupRef.current === detach) cleanupRef.current = null;
        };
        let done = false;
        const onEnd = () => {
          if (done) return;
          done = true;
          const hadPending = rafId !== null;
          detach();
          if (hadPending) flush();
        };
        cleanupRef.current = detach;
        target.addEventListener("pointermove", onMove);
        target.addEventListener("pointerup", onEnd);
        target.addEventListener("pointercancel", onEnd);
        target.addEventListener("lostpointercapture", onEnd);
      }}
      // On desktop the gap between two floating canvases is the seam: a 1px
      // line seen only under the pointer, with a 7px band you can grab. A
      // phone's panes do not float, so there the line is always drawn.
      className={`relative z-10 shrink-0 before:absolute before:content-[''] hover:bg-fg/40 active:bg-fg max-md:bg-border ${
        direction === "row"
          ? "w-px cursor-col-resize before:inset-y-0 before:-right-[3px] before:-left-[3px]"
          : "h-px cursor-row-resize before:inset-x-0 before:-top-[3px] before:-bottom-[3px]"
      }`}
    />
  );
}

/** The feed row for a pane's session, or undefined for any other content. */
function usePaneSessionRow(content: PaneContent): SessionSummary | undefined {
  // A pane's session is on the pane's machine: the one its content names,
  // else the home's (docs/local-aggregator.md §6.5) — read from that
  // machine's list, which the pane's content keeps running.
  const machine = paneMachine(content, useHomeMachine());
  const source = content.kind === "session" ? content.source : null;
  const id = content.kind === "session" ? content.id : null;
  // The row object itself: the feed keeps a row's identity until that row is
  // upserted, so this wakes the frame for its own session's changes only.
  const select = useCallback(
    (state: GlobalFeedState) => (source && id ? feedRow(state, { machine, source, id }) : undefined),
    [machine, source, id],
  );
  return useMachineFeedSelector(machine, select);
}

const PaneLeaf = memo(function PaneLeaf({
  leaf,
  focused,
  hasSplit,
  onFocus,
  onResetLeaf,
  onCloseLeaf,
  renderLeaf,
  active,
  alone,
}: {
  leaf: LeafNode;
  focused: boolean;
  hasSplit: boolean;
  onFocus: (id: string) => void;
  onResetLeaf: (id: string) => void;
  onCloseLeaf: (id: string) => void;
  renderLeaf: (leaf: LeafNode) => React.ReactNode;
  active: boolean;
  /** No pane beside others, but all there is: its content has no seat, and nothing is drawn around it. */
  alone: boolean;
}) {
  // Being read needs all three: this tree is showing, this pane has the focus
  // (an unsplit one always does), and so does every pane it is nested in.
  const parent = usePaneSeat();
  const attentive = active && (!hasSplit || focused) && (parent?.attentive ?? true);
  const [atBottom, setAtBottom] = useState(true);
  const seat = useMemo<PaneSeat>(() => ({ attentive, reportAtBottom: setAtBottom }), [attentive]);
  const row = usePaneSessionRow(leaf.content);
  const pane = useMemo(() => paneAttention({ row, focused: attentive, atBottom }), [row, attentive, atBottom]);
  // The content is built once per leaf, not once per frame update: the frame
  // re-renders whenever its session's row moves, and the transcript inside it
  // must not re-render with it.
  const content = useMemo(() => renderLeaf(leaf), [renderLeaf, leaf]);
  const handleFocus = useCallback(() => onFocus(leaf.id), [onFocus, leaf.id]);
  const handleReset = useCallback(() => onResetLeaf(leaf.id), [onResetLeaf, leaf.id]);
  const handleClose = useCallback(() => onCloseLeaf(leaf.id), [onCloseLeaf, leaf.id]);
  return (
    <div
      onPointerDownCapture={alone ? undefined : handleFocus}
      onFocusCapture={alone ? undefined : handleFocus}
      data-pane-id={alone ? undefined : leaf.id}
      className={cn("flex min-h-0 min-w-0 flex-1", !alone && "relative overflow-hidden")}
    >
      <PaneSeatContext.Provider value={alone ? parent : seat}>
        <PaneBadgeContext.Provider value={!alone && pane.unread > 0 ? pane : null}>
          {leaf.content.kind === "main" ? (
            // The routed view is the router's: its own boundary resets as the
            // address moves (`RoutedViewBoundary`, around the outlet alone, so
            // the screens and apps layered over it stay).
            content
          ) : (
            // A pane of its own floats as a canvas of its own (the routed
            // view's floats inside it, beside its list).
            <div data-canvas="" className={cn("flex min-h-0 min-w-0 flex-1 md:m-2", CANVAS)}>
              <LazyViewScopeProvider scope="pane">
                <PaneErrorBoundary
                  resetKey={leaf.content}
                  onReset={handleReset}
                  onClose={handleClose}
                >
                  {content}
                </PaneErrorBoundary>
              </LazyViewScopeProvider>
            </div>
          )}
        </PaneBadgeContext.Provider>
      </PaneSeatContext.Provider>
      {/* On the pane's square cell, in the gap around its canvas: the canvas's
          rounded corner never cuts the frame or the focus corners. */}
      {!alone && <PaneFrame state={pane.state} focused={focused} />}
    </div>
  );
});

/** What a pane shows instead of content that failed to draw. */
export function PaneFailed({
  error,
  onReset,
  onClose,
  onReload = () => location.reload(),
}: {
  error: unknown;
  onReset: (() => void) | null;
  onClose: (() => void) | null;
  onReload?: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div data-pane-failed="" role="alert" className="flex min-h-0 min-w-0 flex-1 flex-col items-center justify-center p-4">
      <div
        data-signal="failed"
        className="relative flex w-full max-w-md flex-col gap-3 overflow-hidden rounded-md border border-border-card bg-card p-4 text-left shadow-card"
      >
        <span aria-hidden="true" className="pointer-events-none absolute inset-y-1.5 left-0 w-0.5 bg-danger" />
        <div className="font-mono text-xs font-medium text-danger">{t("this pane could not be drawn")}</div>
        <div className="font-mono text-2xs break-words text-muted">{error instanceof Error ? error.message : String(error)}</div>
        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            data-variant="primary"
            onClick={onReload}
            className="inline-flex h-7 items-center justify-center rounded-sm bg-fg px-3 text-xs font-medium text-bg hover:bg-fg/85"
          >
            {t("reload")}
          </button>
          {onReset && (
            <button
              type="button"
              onClick={onReset}
              className="inline-flex h-7 items-center justify-center rounded-sm border border-border-strong bg-bg px-3 text-xs font-medium text-fg hover:bg-hover"
            >
              {t("pick new content")}
            </button>
          )}
          {onClose && (
            <button
              type="button"
              onClick={onClose}
              className="inline-flex h-7 items-center justify-center rounded-sm border border-border-strong bg-bg px-3 text-xs font-medium text-muted hover:bg-hover hover:text-fg"
            >
              {t("close pane")}
            </button>
          )}
        </div>
      </div>
    </div>
  );
}

/** The state of a {@link PaneErrorBoundary}: the error it caught, and under which reset key. */
interface BoundaryState {
  error: unknown;
  failed: boolean;
  of: unknown;
  seen: boolean;
}

/**
 * One view's content, kept from taking the page down with it: whatever it
 * throws while drawing stays in its place, which offers to pick something
 * else or close (where there is something to do). Given a new `resetKey` — a
 * pane's new content, the routed view's new address — it tries again.
 */
export class PaneErrorBoundary extends Component<
  { resetKey: unknown; onReset: (() => void) | null; onClose: (() => void) | null; children: ReactNode },
  BoundaryState
> {
  override state: BoundaryState = { error: null, failed: false, of: undefined, seen: false };

  static getDerivedStateFromError(error: unknown) {
    return { error, failed: true };
  }

  static getDerivedStateFromProps(props: { resetKey: unknown }, state: BoundaryState) {
    if (state.seen && Object.is(state.of, props.resetKey)) return null;
    // Something new to show: draw it afresh.
    return { error: null, failed: false, of: props.resetKey, seen: true };
  }

  override componentDidCatch(error: unknown, info: ErrorInfo): void {
    console.error("pane:", error, info.componentStack);
  }

  override render(): ReactNode {
    if (this.state.failed) return <PaneFailed error={this.state.error} onReset={this.props.onReset} onClose={this.props.onClose} />;
    return this.props.children;
  }
}

/**
 * The routed view's boundary: an error in one page stays in the routed view
 * — the screens and apps layered over it keep drawing — and the next address
 * (a link, the rail, Back) draws afresh.
 */
export function RoutedViewBoundary({ children }: { children: ReactNode }) {
  const href = useRouterState({ select: (s) => s.location.href });
  return (
    <PaneErrorBoundary resetKey={href} onReset={null} onClose={null}>
      {children}
    </PaneErrorBoundary>
  );
}

const PaneTreeNode = memo(function PaneTreeNode({
  node,
  focusedId,
  hasSplit,
  onFocus,
  onResetLeaf,
  onCloseLeaf,
  onResize,
  renderLeaf,
  active,
  alone,
}: {
  node: PaneNode;
  focusedId: string;
  hasSplit: boolean;
  onFocus: (id: string) => void;
  onResetLeaf: (id: string) => void;
  onCloseLeaf: (id: string) => void;
  onResize: (splitId: string, ratio: number) => void;
  renderLeaf: (leaf: LeafNode) => React.ReactNode;
  active: boolean;
  alone: string | undefined;
}) {
  if (node.type === "leaf") {
    return (
      <PaneLeaf
        leaf={node}
        focused={hasSplit && focusedId === node.id}
        hasSplit={hasSplit}
        onFocus={onFocus}
        onResetLeaf={onResetLeaf}
        onCloseLeaf={onCloseLeaf}
        renderLeaf={renderLeaf}
        active={active}
        alone={alone === node.id}
      />
    );
  }
  // What stands alone has its split's whole room, and keeps its place among the children.
  const [first, second] = node.children.map((child) => alone === undefined || hasLeaf(child, alone));
  const pct = first && second ? node.ratio * 100 : 100;
  return (
    <div className={`relative flex min-h-0 min-w-0 flex-1 ${node.direction === "column" ? "flex-col" : ""}`}>
      {first && (
        <div className="flex min-h-0 min-w-0 overflow-hidden" style={{ flex: `1 1 ${pct}%` }}>
          <PaneTreeNode
            node={node.children[0]}
            focusedId={focusedId}
            hasSplit={hasSplit}
            onFocus={onFocus}
            onResetLeaf={onResetLeaf}
            onCloseLeaf={onCloseLeaf}
            onResize={onResize}
            renderLeaf={renderLeaf}
            active={active}
            alone={alone}
          />
        </div>
      )}
      {first && second && <SplitDivider split={node} onResize={onResize} />}
      {second && (
        <div className="flex min-h-0 min-w-0 overflow-hidden" style={{ flex: `1 1 ${first ? 100 - pct : 100}%` }}>
          <PaneTreeNode
            node={node.children[1]}
            focusedId={focusedId}
            hasSplit={hasSplit}
            onFocus={onFocus}
            onResetLeaf={onResetLeaf}
            onCloseLeaf={onCloseLeaf}
            onResize={onResize}
            renderLeaf={renderLeaf}
            active={active}
            alone={alone}
          />
        </div>
      )}
    </div>
  );
});

/**
 * Renders a pane tree; the caller decides what a leaf's content looks like.
 *
 * `active` is false for a tree that is mounted but not on screen — a screen
 * kept alive behind another route — so nothing in it counts as being read,
 * and hidden panes pause timers and websocket-driven renders until shown again.
 *
 * `alone` names the one leaf to draw, as if there were no tree around it. It
 * keeps its place there all the same, so nothing in it starts over when the
 * others come and go.
 */
export function PaneTreeView({
  api,
  renderLeaf,
  active = true,
  alone,
  mainMachine,
}: {
  api: PaneTreeApi;
  renderLeaf: (leaf: LeafNode) => React.ReactNode;
  active?: boolean;
  alone?: string;
  /** The device the `main` leaf (the routed view) is about; the home's by default. */
  mainMachine?: MachineKey;
}) {
  const home = useHomeMachine();
  // Devices the page has: a pane of one it does not have says so itself, and
  // does not make every other pane name its device.
  const open = useOpenMachines();
  const mixed = useMemo(
    () => [...treeMachines(api.root, home, mainMachine ?? home)].filter((machine) => isOpen(machine)).length > 1,
    // `open`: re-counted as devices come and go.
    [api.root, home, mainMachine, open],
  );
  const apiRef = useRef(api);
  apiRef.current = api;
  const onFocus = useCallback((id: string) => apiRef.current.setFocused(id), []);
  const onResetLeaf = useCallback((id: string) => apiRef.current.setPaneContent(id, { kind: "picker" }), []);
  const onCloseLeaf = useCallback((id: string) => apiRef.current.closePane(id), []);
  const onResize = useCallback((splitId: string, ratio: number) => apiRef.current.resizeSplit(splitId, ratio), []);
  return (
    <PaneVisibilityProvider visible={active}>
      <PaneTreeMixedContext.Provider value={mixed && alone === undefined}>
        <PaneTreeNode
          node={api.root}
          focusedId={api.focusedId}
          hasSplit={api.hasSplit}
          onFocus={onFocus}
          onResetLeaf={onResetLeaf}
          onCloseLeaf={onCloseLeaf}
          onResize={onResize}
          renderLeaf={renderLeaf}
          active={active}
          alone={alone}
        />
      </PaneTreeMixedContext.Provider>
    </PaneVisibilityProvider>
  );
}
