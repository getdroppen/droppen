/*
 * The desktop canvas (`?fixture=canvas`, `&part=`): what a view draws on,
 * in the shell's own composition. A stub of the rail and the shell row
 * (`app/root-layout.tsx`) hold the real list panel (`Panel`) and canvas
 * (`Content`) of a routed view; `part=solo` is a page with no list (Files,
 * Stats); `part=split` is the real pane tree (`PaneTreeView`): the routed
 * view beside two panes, one of them working (its state frame) and one
 * focused (its corners). Each session body has the input rail with a wide
 * count at the canvas's left edge: `+99K` beside the list, centred on the
 * rail, and `+1M` and `+10K` in panes, from the rail's left edge (`flush`, as
 * `session-detail.tsx` draws a pane's).
 */
import { PaneTreeView } from "@/app/pane-tree-view";
import type { LeafNode, PaneNode, PaneTreeApi } from "@/app/pane-tree";
import { Content, Panel, PanelHeader } from "@/components/panel";
import type { SessionInput } from "@/features/sessions/input-index";
import { InputRail } from "@/features/sessions/input-rail";
import type { InputRailView } from "@/features/sessions/use-input-rail";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { clearLocalStorageSafely, mountMockMachine, noop, renderAuditApp } from "./harness";

const BASE_MS = Date.UTC(2026, 10, 15, 9, 0, 0);

const PROMPTS = [
  "Re-run the parser cases with the nested quotes added.",
  "Sort the fixture list by name and keep the empty one last.",
  "Check the build on the slow runner and report the slowest step.",
];

/** A rail whose list holds 24 inputs, `earlier` more before them not loaded: the ▲ count reads `capCount(earlier)` and more. */
function railView(earlier: number): InputRailView {
  const inputs: SessionInput[] = Array.from({ length: 24 }, (_, i) => ({
    index: 4 + i * 6,
    at: new Date(BASE_MS + i * 180_000).toISOString(),
    preview: PROMPTS[i % PROMPTS.length]!,
    more: false,
    images: 0,
    files: 0,
  }));
  return {
    list: { origin: "person", inputs, total: inputs.length + earlier, truncated: true, windowOnly: false },
    counts: { person: inputs.length + earlier, peer: 0 },
    origin: "person",
    switchable: false,
    setOrigin: noop,
    ready: true,
    windowOnly: false,
    railShown: true,
    buttonShown: true,
    sheet: false,
    current: 23,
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

/** A session's body: its header, then the rail beside the rows (as `session-detail.tsx` lays them out). */
function SessionBody({ title, earlier, flush = false }: { title: string; earlier: number; flush?: boolean }) {
  return (
    <div data-session-body="" className="flex min-h-0 min-w-0 flex-1 flex-col">
      <header className="flex h-8 shrink-0 items-center gap-2 border-b border-border px-3">
        <span className="min-w-0 flex-1 truncate text-xs font-semibold text-fg">{title}</span>
      </header>
      <div className="isolate flex min-h-0 flex-1">
        <InputRail rail={railView(earlier)} flush={flush} />
        <div className="flex min-h-0 min-w-0 flex-1 flex-col gap-3 overflow-hidden py-2.5">
          {PROMPTS.map((text) => (
            <div key={text} data-user-card="" className="mx-4 rounded-md border border-border bg-raised px-3.5 py-2.5 text-sm text-fg">
              {text}
            </div>
          ))}
          <p className="px-4 text-sm text-fg">The slowest step was the link of the test binary, 41 s of the 3 min run.</p>
        </div>
      </div>
    </div>
  );
}

/** A routed view with its list: the list panel on `app`, the canvas beside it. */
function RoutedView({ earlier }: { earlier: number }) {
  return (
    <>
      <Panel collapseKey="canvas-audit" className="max-md:hidden">
        <PanelHeader title="Sessions" />
        <div className="flex flex-col gap-px px-2">
          {PROMPTS.map((text) => (
            <div key={text} className="truncate rounded-sm px-3 py-2 text-xs text-muted hover:bg-hover">
              {text}
            </div>
          ))}
        </div>
      </Panel>
      <Content>
        <SessionBody title="Shard sweep" earlier={earlier} />
      </Content>
    </>
  );
}

/** A page with no list (Files, Stats): the canvas beside the rail. */
function SoloView() {
  return (
    <Content>
      <header className="flex h-8 shrink-0 items-center justify-between border-b border-border px-3">
        <span className="font-mono text-xs">Usage</span>
      </header>
      <p className="p-4 text-sm text-muted">Synthetic usage for the last 30 days.</p>
    </Content>
  );
}

const SPLIT: PaneNode = {
  type: "split",
  id: "split-outer",
  direction: "row",
  ratio: 0.55,
  children: [
    { type: "leaf", id: "pane-main", content: { kind: "main" } },
    {
      type: "split",
      id: "split-inner",
      direction: "column",
      ratio: 0.5,
      children: [
        // A working session of the mock machine: the pane draws its state frame.
        { type: "leaf", id: "pane-working", content: { kind: "session", source: "claude", id: "sess-design-tokens" } },
        { type: "leaf", id: "pane-focused", content: { kind: "picker" } },
      ],
    },
  ],
};

const SPLIT_API: PaneTreeApi = {
  root: SPLIT,
  hasSplit: true,
  focusedId: "pane-focused",
  setFocused: noop,
  splitFocused: noop,
  closePane: noop,
  setPaneContent: noop,
  resizeSplit: noop,
};

function renderLeaf(leaf: LeafNode) {
  if (leaf.content.kind === "main") return <RoutedView earlier={99_400} />;
  return leaf.id === "pane-working" ? (
    <SessionBody title="Audit dark-mode hairlines" earlier={1_000_050} flush />
  ) : (
    <SessionBody title="Checkout retry" earlier={10_200} flush />
  );
}

function renderLongLeaf(leaf: LeafNode) {
  if (leaf.content.kind === "main") return <RoutedView earlier={99_400} />;
  return leaf.id === "pane-working" ? (
    <SessionBody title="Audit dark-mode hairlines" earlier={100_400} flush />
  ) : (
    <SessionBody title="Checkout retry" earlier={999_400} flush />
  );
}

/** The shell row of `root-layout.tsx`: a rail, then the routed view (or the pane tree). */
function Shell({ children }: { children: React.ReactNode }) {
  return (
    <div data-fixture-root="" data-canvas-shell="" className="flex h-full min-h-0 min-w-0 flex-1 md:bg-app">
      <nav data-canvas-rail="" className="w-11 shrink-0 bg-app max-md:hidden" />
      <div className="relative flex min-h-0 min-w-0 flex-1 overflow-hidden">{children}</div>
    </div>
  );
}

export async function mountCanvas(query: URLSearchParams): Promise<void> {
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  clearLocalStorageSafely();
  mountMockMachine();
  const part = query.get("part") ?? "list";
  const page =
    part === "split-long" ? (
      <PaneTreeView api={SPLIT_API} renderLeaf={renderLongLeaf} />
    ) : part === "split" ? (
      <PaneTreeView api={SPLIT_API} renderLeaf={renderLeaf} />
    ) : part === "solo" ? (
      <SoloView />
    ) : part === "list-long" ? (
      <RoutedView earlier={100_400} />
    ) : (
      <RoutedView earlier={99_400} />
    );
  renderAuditApp(<Shell>{page}</Shell>, { globalFeed: true, icons: true });
}
