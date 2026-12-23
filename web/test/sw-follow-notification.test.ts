// A notification tapped while the app is open, against the app's own routes:
// which page each address in use leads to.
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";

// Under Node the router runs as on a server, where it follows no navigation; under this name, as in a browser.
process.env.NODE_ENV = "test";
const { router, openLocalMachine, noopSocket } = await bootLiveTest({ act: true });
const { router: app } = await import("../src/app/router.js");
const { ARRIVE_EVENT, followNotification } = await import("../src/lib/sw-nav.js");

// Every page first asks the server whether it wants a login: this one does not.
openLocalMachine({
  fetch: async () => Response.json({ authRequired: false, user: null }),
  socketUrl: async (path) => path,
  openSocket: noopSocket,
});

/** The app on `from` as `message` comes in: the page it is on by now, and the arrivals it told of. */
function follow(message: unknown, from = "/sessions") {
  const routes = router.createRouter({
    routeTree: app.routeTree,
    history: router.createMemoryHistory({ initialEntries: [from] }),
  });
  const arrived: unknown[] = [];
  const onArrive = (e: Event) => arrived.push((e as CustomEvent).detail);
  window.addEventListener(ARRIVE_EVENT, onArrive);
  followNotification(routes, message);
  window.removeEventListener(ARRIVE_EVENT, onArrive);
  const page = () => {
    const location = routes.parseLocation(routes.history.location);
    const match = routes.matchRoutes(location).at(-1)!;
    return { route: match.routeId as string, params: { ...match.params }, search: match.search as Record<string, unknown>, hash: location.hash };
  };
  return { page, arrived };
}

/** Tap a notification for `url`, and wait for `route`'s page. */
async function tap(url: string, route: string, from?: string) {
  const { page, arrived } = follow({ type: "nav", url }, from);
  await until(`${url} on ${route}`, () => page().route === route);
  assert.deepEqual(arrived, [url]);
  return page();
}

test("a task that waits for approval opens the scheduled tasks, from wherever the app is", async () => {
  const at = await tap("/settings?section=scheduled%20tasks", "/settings");
  assert.equal(at.search.section, "scheduled tasks");
});

test("the other addresses a notification is sent with lead to their pages", async () => {
  const session = await tap("/sessions/claude/3f0c1b9e-session", "/sessions/$source/$id");
  assert.deepEqual(session.params, { source: "claude", id: "3f0c1b9e-session" });
  const device = await tap("/m/d-kitchen/sessions/codex/s-1", "/m/$machine/sessions/$source/$id");
  assert.deepEqual(device.params, { machine: "d-kitchen", source: "codex", id: "s-1" });
  await tap("/settings", "/settings");
  // The front page is the session list.
  await tap("/", "/sessions/", "/settings");
});

test("escapes, a query and a fragment all arrive", async () => {
  const at = await tap("/m/d-kitchen/sessions/acp/a%20b%2Fc?view=diff#m-42", "/m/$machine/sessions/$source/$id");
  assert.deepEqual(at.params, { machine: "d-kitchen", source: "acp", id: "a b/c" });
  assert.equal(at.hash, "m-42");
});

test("a message that is no address on this origin moves nothing", async () => {
  const messages = [{ type: "nav", url: "https://elsewhere.example/x" }, { type: "nav", url: "//elsewhere.example" }, { type: "other", url: "/settings" }, null];
  for (const message of messages) {
    const { page, arrived } = follow(message);
    await new Promise((resolve) => setTimeout(resolve, 20));
    assert.equal(page().route, "/sessions/", JSON.stringify(message));
    assert.deepEqual(arrived, []);
  }
});
