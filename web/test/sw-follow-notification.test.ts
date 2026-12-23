// A notification tapped while the app is open, against the app's own routes:
// which page each address in use leads to.
import assert from "node:assert/strict";
import test from "node:test";
import { bootLiveTest } from "./live-harness.js";

// Under Node the router runs as on a server, where it follows no navigation; under this name, as in a browser.
process.env.NODE_ENV = "test";
const { router } = await bootLiveTest({ act: true });
const { router: app } = await import("../src/app/router.js");
const { ARRIVE_EVENT, followNotification } = await import("../src/lib/sw-nav.js");

/** The page the app ends up on when `message` comes in while it shows `from`. */
async function after(message: unknown, from = "/sessions") {
  const routes = router.createRouter({
    routeTree: app.routeTree,
    history: router.createMemoryHistory({ initialEntries: [from] }),
  });
  const arrived: unknown[] = [];
  const onArrive = (e: Event) => arrived.push((e as CustomEvent).detail);
  window.addEventListener(ARRIVE_EVENT, onArrive);
  followNotification(routes, message);
  await new Promise((resolve) => setTimeout(resolve, 50));
  window.removeEventListener(ARRIVE_EVENT, onArrive);
  const location = routes.parseLocation(routes.history.location);
  const page = routes.matchRoutes(location).at(-1)!;
  return { route: page.routeId, params: { ...page.params }, search: page.search as unknown, hash: location.hash, arrived };
}
const nav = (url: string, from?: string) => after({ type: "nav", url }, from);

test("a task that waits for approval opens the scheduled tasks, from wherever the app is", async () => {
  const url = "/settings?section=scheduled%20tasks";
  const at = await nav(url);
  assert.equal(at.route, "/settings");
  assert.equal((at.search as { section?: string }).section, "scheduled tasks");
  assert.deepEqual(at.arrived, [url]);
});

test("the other addresses a notification is sent with lead to their pages", async () => {
  const session = await nav("/sessions/claude/3f0c1b9e-session");
  assert.equal(session.route, "/sessions/$source/$id");
  assert.deepEqual(session.params, { source: "claude", id: "3f0c1b9e-session" });
  assert.deepEqual(session.arrived, ["/sessions/claude/3f0c1b9e-session"]);

  const device = await nav("/m/d-kitchen/sessions/codex/s-1");
  assert.equal(device.route, "/m/$machine/sessions/$source/$id");
  assert.deepEqual(device.params, { machine: "d-kitchen", source: "codex", id: "s-1" });

  assert.equal((await nav("/", "/settings")).route, "/sessions/", "the front page is the session list");
  assert.equal((await nav("/settings")).route, "/settings");
});

test("escapes, a query and a fragment all arrive", async () => {
  const at = await nav("/m/d-kitchen/sessions/acp/a%20b%2Fc?view=diff#m-42");
  assert.equal(at.route, "/m/$machine/sessions/$source/$id");
  assert.deepEqual(at.params, { machine: "d-kitchen", source: "acp", id: "a b/c" });
  assert.equal(at.hash, "m-42");
});

test("a message that is no address on this origin moves nothing", async () => {
  const messages = [{ type: "nav", url: "https://elsewhere.example/x" }, { type: "nav", url: "//elsewhere.example" }, { type: "other", url: "/settings" }, null];
  for (const message of messages) {
    const at = await after(message);
    assert.equal(at.route, "/sessions/", JSON.stringify(message));
    assert.deepEqual(at.arrived, []);
  }
});
