// The window crossing the phone breakpoint (768px): a phone being turned, a
// desktop window made narrow. The routed view stays as it is, with what was
// typed into it, the screens and apps over it and their connections; only the
// panes beside it go, and come back as they were left.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import { register } from "node:module";
import test, { type TestContext } from "node:test";
import { until } from "./live-dom.js";
import { bootLiveTest, noopSocket } from "./live-harness.js";

// A terminal that says when it is put on the page and taken off it: a real one connects and hangs up then.
(globalThis as Record<string, unknown>).__testReact = React;
const terminals: string[] = [];
(globalThis as Record<string, unknown>).__testTerminals = terminals;
register(
  `data:text/javascript,${encodeURIComponent(
    `export async function resolve(specifier, context, next) {
      if (specifier === "@tanstack/router-core/isServer") {
        return { url: "data:text/javascript,export const isServer = false;", shortCircuit: true };
      }
      if (["xterm-pane", "xterm-pane.tsx", "xterm-pane.js"].includes(specifier.split("/").pop())) {
        return {
          url: "data:text/javascript," + encodeURIComponent(
            'const { createElement, useEffect } = globalThis.__testReact; const said = globalThis.__testTerminals; export function XtermPane({ id, visible }) { useEffect(() => { said.push("connected " + id); return () => said.push("gone " + id); }, [id]); return createElement("div", { "data-test-terminal": id, "data-visible": String(visible) }); }'
          ),
          shortCircuit: true,
        };
      }
      return next(specifier, context);
    }`,
  )}`,
);

const { container, createRoot, QueryClient, QueryClientProvider, router, LOCAL, openLocalMachine } = await bootLiveTest({
  act: true,
  localStorage: true,
  resizeObserver: true,
  visible: true,
});
window.scrollTo = () => undefined;

let desktop = true;
const heard = new Set<() => void>();
window.matchMedia = ((query: string) => ({
  get matches() {
    if (query === "(min-width: 768px)") return desktop;
    return query === "(max-width: 767px)" ? !desktop : false;
  },
  media: query,
  onchange: null,
  addEventListener: (_type: string, fn: () => void) => heard.add(fn),
  removeEventListener: (_type: string, fn: () => void) => heard.delete(fn),
  addListener: (fn: () => void) => heard.add(fn),
  removeListener: (fn: () => void) => heard.delete(fn),
  dispatchEvent: () => false,
})) as unknown as Window["matchMedia"];
const cross = (to: boolean) =>
  React.act(async () => {
    desktop = to;
    for (const listener of [...heard]) listener();
  });

const { RootLayout } = await import("../src/app/root-layout.js");
const { PaneUnreadPill, usePaneSeat } = await import("../src/app/pane-seat.js");
const { PaneTreeView, usePaneTreeMixed } = await import("../src/app/pane-tree-view.js");
const { resetUnsavedStateForTests } = await import("../src/lib/unsaved-state.js");
const { mq } = await import("../src/lib/machines/query.js");
const { machineFeedFor } = await import("../src/app/global-feed.js");
const { closeMachine, openMachine } = await import("../src/lib/machines/registry.js");
type PaneSeat = import("../src/app/pane-seat.js").PaneSeat;
type LeafNode = import("../src/app/pane-tree.js").LeafNode;
type PaneNode = import("../src/app/pane-tree.js").PaneNode;
type PaneTreeApi = import("../src/app/pane-tree.js").PaneTreeApi;

const APPS = [{ id: "app-1", type: "vscode", title: "Editor", createdAt: "2026-10-01T00:00:00Z" }];
const SCREENS = {
  listRevision: 1,
  screens: [
    {
      id: "scr-1",
      title: "Shells",
      emoji: "🧪",
      layout: { type: "leaf", id: "shell", content: { kind: "terminal", id: "term-1" } },
      revision: 1,
      createdAt: "2026-10-01T00:00:00Z",
      updatedAt: "2026-10-01T00:00:00Z",
    },
  ],
};
const TERMINALS = { terminals: [{ id: "term-1", title: "shell", cwd: "/work", shell: "/bin/zsh", createdAt: "2026-10-01T00:00:00Z" }] };
const transport = {
  fetch: async (input: RequestInfo | URL) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    if (url.includes("/api/apps")) return Response.json({ apps: APPS });
    if (url.includes("/api/screens")) return Response.json(SCREENS);
    if (url.includes("/api/terminals")) return Response.json(TERMINALS);
    if (url.includes("/api/prefs")) return Response.json({ fontSize: "default", language: "en" });
    if (url.includes("/api/plugins")) return Response.json({ plugins: [] });
    if (url.includes("/api/setup")) return Response.json({ tools: [] });
    return Response.json({});
  },
  socketUrl: async (path: string) => `ws://device.test${path}`,
  openSocket: () => noopSocket(),
};

/** What the routed view was told of its place, and how often it was built. */
let seat: PaneSeat | null = null;
let built = 0;
function Page() {
  seat = usePaneSeat();
  React.useEffect(() => void built++, []);
  return (
    <form>
      <input data-testid="field" />
    </form>
  );
}

async function mount(t: TestContext, { wide, at = "/sessions" }: { wide: boolean; at?: string }) {
  desktop = wide;
  built = 0;
  terminals.length = 0;
  resetUnsavedStateForTests();
  window.history.replaceState(null, "", at);
  openLocalMachine(transport as never);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  client.setQueryData(mq(LOCAL, "apps"), APPS);
  client.setQueryData(mq(LOCAL, "screens"), SCREENS);
  const root = router.createRootRoute({ component: () => <RootLayout /> });
  const routes = router.createRouter({
    routeTree: root.addChildren([
      router.createRoute({ getParentRoute: () => root, path: "/sessions", component: Page }),
      router.createRoute({ getParentRoute: () => root, path: "/apps/$id", component: () => null }),
      router.createRoute({ getParentRoute: () => root, path: "/screens/$id", component: () => null }),
    ]),
    history: router.createMemoryHistory({ initialEntries: [at] }),
  });
  await routes.load();
  const host = container.appendChild(document.createElement("div"));
  const app = createRoot(host);
  await React.act(async () => {
    app.render(
      <QueryClientProvider client={client}>
        <router.RouterProvider router={routes} />
      </QueryClientProvider>,
    );
  });
  t.after(async () => {
    await React.act(async () => app.unmount());
    host.remove();
    client.clear();
    resetUnsavedStateForTests();
  });
  return { host, go: (to: string) => React.act(async () => void (await routes.navigate({ to }))) };
}

const field = (host: Element) => host.querySelector<HTMLInputElement>('[data-testid="field"]');
/** The panes on the page, the focused one marked. */
const panes = (host: Element) =>
  [...host.querySelectorAll<HTMLElement>("[data-pane-id]")].map((pane) => pane.dataset.paneId + (pane.querySelector(":scope > [data-pane-focus]") ? "*" : ""));
const press = (target: Element) =>
  React.act(async () => {
    target.dispatchEvent(new window.Event("pointerdown", { bubbles: true }));
  });
const split = (target: Element, stacked = false) =>
  React.act(async () => {
    const mac = /Mac/.test(navigator.platform || navigator.userAgent);
    target.dispatchEvent(new KeyboardEvent("keydown", { key: "d", code: "KeyD", bubbles: true, cancelable: true, shiftKey: stacked, metaKey: mac, ctrlKey: !mac }));
  });

for (const wide of [true, false]) {
  test(`${wide ? "a window made narrow" : "a phone turned"} and back: the view is the same one, with what was typed and the focus`, async (t) => {
    const { host } = await mount(t, { wide });
    const input = field(host)!;
    input.value = "half a thought";
    input.focus();
    for (const to of [!wide, wide, !wide]) {
      await cross(to);
      assert.equal(field(host) === input, true, "the very same field");
      assert.equal(document.activeElement === input, true);
      assert.equal(input.value, "half a thought");
      assert.equal(built, 1);
      assert.deepEqual(panes(host), to ? ["main"] : [], "a phone has no panes");
    }
  });
}

test("with panes beside it: they go on a phone and are back as they were left, and the view stays", async (t) => {
  const { host } = await mount(t, { wide: true });
  // Two splits deep: [[the view | a pane] over a pane].
  await split(field(host)!, true);
  const under = panes(host).find((id) => !id.startsWith("main"))!.replace("*", "");
  await press(field(host)!);
  await split(field(host)!);
  const three = panes(host);
  assert.equal(three.length, 3);
  assert.ok(three.includes(`${under}`) || three.includes(`${under}*`));
  const beside = three.find((id) => id.replace("*", "") !== under && !id.startsWith("main"))!.replace("*", "");
  await press(host.querySelector(`[data-pane-id="${under}"]`)!);
  assert.deepEqual(panes(host), ["main", beside, `${under}*`]);
  assert.equal(seat?.attentive, false, "beside the focused one");
  const input = field(host)!;
  input.value = "half a thought";
  built = 0;

  await cross(false);
  assert.equal(field(host) === input, true, "the very same field");
  assert.equal(input.value, "half a thought");
  assert.deepEqual(panes(host), []);
  assert.equal(host.querySelector("[data-pane-focus], [data-pane-state]"), null, "nothing is drawn around it");
  assert.equal(host.querySelector(".cursor-col-resize, .cursor-row-resize"), null, "nor a line to pull");
  assert.equal(seat, null, "alone, it is being looked at");
  const around = [...host.querySelectorAll<HTMLElement>('[style*="flex:"]')].filter((el) => el.contains(input)).map((el) => el.parentElement!.children.length);
  assert.deepEqual(around, [1, 1], "by itself in both splits");
  // Touched and typed in there, it is still the other pane that has the focus afterwards.
  await press(input);
  await React.act(async () => {
    input.blur();
    input.focus();
  });

  await cross(true);
  assert.equal(field(host) === input, true);
  assert.equal(input.value, "half a thought");
  assert.equal(built, 0);
  assert.deepEqual(panes(host), ["main", beside, `${under}*`], "as they were left");
  assert.equal(seat?.attentive, false);
});

test("an app and a screen over it stay connected", async (t) => {
  const { host, go } = await mount(t, { wide: true, at: "/apps/app-1" });
  await until("the app", () => host.querySelector("iframe") !== null);
  const app = host.querySelector("iframe");
  await go("/screens/scr-1");
  await until("the terminal", () => host.querySelector("[data-test-terminal]") !== null);
  const terminal = host.querySelector("[data-test-terminal]");
  for (const to of [false, true, false]) {
    await cross(to);
    assert.equal(host.querySelector("iframe") === app, true, "a frame put in again loads again");
    assert.equal(host.querySelector("[data-test-terminal]") === terminal, true);
    assert.equal(terminal?.getAttribute("data-visible"), "true");
  }
  assert.deepEqual(terminals, ["connected term-1"]);
});

test("one pane of a tree drawn alone: wherever it is, in its own place, with no seat and no word of the others", async (t) => {
  const seen: Record<string, { seat: PaneSeat | null; mixed: boolean }> = {};
  let mounts: string[] = [];
  function Leaf({ id }: { id: string }) {
    seen[id] = { seat: usePaneSeat(), mixed: usePaneTreeMixed() };
    React.useEffect(() => void mounts.push(id), [id]);
    return (
      <>
        <PaneUnreadPill />
        <input data-leaf={id} />
      </>
    );
  }
  // Each a session with something unread, one of them on another device.
  const leaf = (id: string, machine?: string): LeafNode => ({ type: "leaf", id, content: { kind: "session", source: "claude", id, machine } });
  const tree = (...children: [PaneNode, PaneNode]): PaneNode => ({ type: "split", id: `split-${JSON.stringify(children).length}`, direction: "row", ratio: 0.3, children });
  const nothing = () => undefined;
  const api = (root: PaneNode) => ({ root, hasSplit: true, focusedId: "a", setFocused: (id: string) => focused.push(id), setPaneContent: nothing, closePane: nothing, resizeSplit: nothing, splitFocused: nothing }) as unknown as PaneTreeApi;
  const focused: string[] = [];
  const root = api(tree(leaf("a"), tree(leaf("b"), leaf("c", "m-other"))));
  openLocalMachine(transport as never);
  openMachine("m-other", transport as never);
  for (const [machine, ids] of [[LOCAL, ["a", "b"]], ["m-other", ["c"]]] as const) {
    machineFeedFor(machine).store.publish({ sessions: ids.map((id) => ({ source: "claude", id, unread: 3, state: "idle" })) as never });
  }
  const host = container.appendChild(document.createElement("div"));
  const app = createRoot(host);
  const client = new QueryClient();
  const draw = (alone?: string) =>
    React.act(async () =>
      app.render(
        <QueryClientProvider client={client}>
          <PaneTreeView api={root} alone={alone} renderLeaf={({ id }) => <Leaf id={id} />} />
        </QueryClientProvider>,
      ),
    );
  t.after(async () => {
    await React.act(async () => app.unmount());
    host.remove();
    closeMachine("m-other");
  });
  /** What tells a pane from the others: its frame, its unread count, its corners cut. */
  const marks = () => host.querySelectorAll("[data-pane-id], [data-pane-focus], [data-pane-state], [data-unread], .overflow-hidden.relative").length;
  const leaves = () => [...host.querySelectorAll<HTMLElement>("[data-leaf]")].map((el) => el.dataset.leaf);
  for (const alone of ["a", "b", "c"]) {
    await draw();
    assert.deepEqual(leaves(), ["a", "b", "c"]);
    assert.deepEqual([...host.querySelectorAll<HTMLElement>("[data-pane-id]")].map((el) => [el.dataset.paneId, el.querySelector("[data-pane-state]")?.getAttribute("data-pane-state")]), [["a", undefined], ["b", "unread"], ["c", "unread"]]);
    assert.equal(seen[alone]!.mixed, true, "two devices");
    const own = host.querySelector(`[data-leaf="${alone}"]`);
    mounts = [];
    await draw(alone);
    assert.deepEqual(leaves(), [alone]);
    assert.equal(host.querySelector(`[data-leaf="${alone}"]`) === own, true, `${alone} is the one it was`);
    assert.deepEqual(seen[alone], { seat: null, mixed: false });
    assert.equal(marks(), 0, "nothing around it");
    focused.length = 0;
    await press(own!);
    await React.act(async () => (own as HTMLElement).focus());
    await React.act(async () => (own as HTMLElement).blur());
    assert.deepEqual(focused, [], "and touching it is no choice among panes");
    await draw();
    assert.equal(host.querySelector(`[data-leaf="${alone}"]`) === own, true);
    assert.deepEqual(mounts.includes(alone), false);
    assert.equal(seen[alone]!.seat?.attentive, alone === "a");
  }
});
