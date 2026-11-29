// Turbo, Droppen's own permission mode for an ACP session, is never anybody's
// default. Picked on the new-session screen it is that screen's alone: held on
// the page, sent with the start, and never stored as the `acp` default every
// ACP agent's next session starts from. Picked in a session it is that
// session's, and the default does not move. And while the session's process
// has not yet restarted with or without the flag, the composer says so. Driven against a live DOM over a device that answers
// the composer's reads and records its writes.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { domTree, installLiveDom, until } from "./live-dom.js";
import { MemoryStorage } from "./storage.js";

const container = installLiveDom();
Object.defineProperty(globalThis, "localStorage", { value: new MemoryStorage(), configurable: true });
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");

const { createRoot } = await import("react-dom/client");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const { mq } = await import("../src/lib/machines/query.js");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { useComposerChoice } = await import("../src/features/sessions/composer-controls.js");

type Doc = { defaults: Record<string, Record<string, string>>; sessions: Record<string, Record<string, string>> };
type Transport = import("../src/lib/transport/index.js").Transport;
type Choice = ReturnType<typeof useComposerChoice>;
type CliChoice = { model: string | null; effort: string | null; permission: string | null; at: string | null };
type TurboLive = { on: boolean; wanted: boolean; unavailable: boolean; mode: string | null };

/** Antigravity's modes as the server lists them: its own, then Turbo, marked as dropping the guard rails. */
const AGY = {
  models: [],
  source: "cache",
  permissions: [
    { id: "default", label: "Default" },
    { id: "accept-edits", label: "Accept edits" },
    { id: "auto", label: "Auto" },
    { id: "plan", label: "Plan" },
    { id: "turbo", label: "Turbo", description: "Runs the agent with its own skip-all-permissions flag: every tool call, terminal commands included, goes ahead unasked", dangerous: true },
  ],
  defaultPermission: "default",
};

/** A device whose composer-prefs document is `doc`, recording every write with its body. */
function device(doc: Doc, writes: { path: string; body: Record<string, string> }[], reads: string[] = []): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      reads.push(`${request.method} ${url.pathname}`);
      if (request.method === "PUT" && url.pathname.startsWith("/api/composer-prefs")) {
        const body = (await request.json()) as Record<string, string>;
        writes.push({ path: url.pathname, body });
        // As the server keeps it: Turbo never becomes the default.
        const { permission, ...rest } = body;
        const forDefault = permission === "turbo" ? rest : body;
        doc.defaults.acp = { ...doc.defaults.acp, ...forDefault };
        const session = url.pathname.split("/").slice(3).join("/");
        if (session.includes("/")) doc.sessions[session] = { ...doc.sessions[session], ...body };
        return Response.json(doc);
      }
      if (url.pathname === "/api/composer-prefs") return Response.json(doc);
      if (url.pathname === "/api/models") return Response.json(AGY);
      return Response.json({ error: "not here" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: () => ({ readyState: 0, binaryType: "blob", send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
  };
}

let latest: Choice | null = null;

/** The composer's choice for `scope` (none: the new-session screen), on display. */
function Probe({ scope, cliChoice, liveTurbo }: { scope?: string; cliChoice?: CliChoice | null; liveTurbo?: TurboLive | null }) {
  const choice = useComposerChoice("acp", scope, cliChoice ?? null, null, null, "agy", liveTurbo ?? null);
  latest = choice;
  return (
    <output
      data-permission={choice.activePermission}
      data-still-on={String(choice.turboStillOn)}
      data-pending={String(choice.turboPending)}
      data-unavailable={String(choice.turboUnavailable)}
    />
  );
}

async function draw(doc: Doc, scope?: string, cliChoice?: CliChoice | null, liveTurbo?: TurboLive | null) {
  const writes: { path: string; body: Record<string, string> }[] = [];
  const reads: string[] = [];
  registry.setShell("local", LOCAL);
  registry.openMachine(LOCAL, device(doc, writes, reads), {
    info: constantStore({ key: LOCAL, name: "studio", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, retryOnMount: false, gcTime: Infinity } } });
  client.setQueryData(mq(LOCAL, "composer-prefs"), structuredClone(doc));
  const root = createRoot(container as never);
  root.render(
    <QueryClientProvider client={client}>
      <MachineProvider machine={LOCAL}>
        <Probe scope={scope} cliChoice={cliChoice} liveTurbo={liveTurbo} />
      </MachineProvider>
    </QueryClientProvider>,
  );
  const output = () => domTree(container).first((node) => node.hasAttribute("data-permission"));
  await until("the agent's modes", () => (output()?.getAttribute("data-permission") ?? "") !== "");
  return {
    shown: () => output()?.getAttribute("data-permission"),
    stillOn: () => output()?.getAttribute("data-still-on"),
    pending: () => output()?.getAttribute("data-pending"),
    unavailable: () => output()?.getAttribute("data-unavailable"),
    reads,
    cachedDefault: () => client.getQueryData<Doc>(mq(LOCAL, "composer-prefs"))?.defaults.acp?.permission,
    writes,
    root,
  };
}

test("Turbo picked on the new-session screen is that screen's, never the default every ACP agent starts from", async () => {
  const page = await draw({ defaults: { acp: { permission: "auto" } }, sessions: {} });
  assert.equal(page.shown(), "auto", "the latest pick that is not Turbo");
  latest!.setPermission("turbo");
  await until("Turbo on this screen", () => page.shown() === "turbo");
  assert.deepEqual(page.writes, [], "nothing stored: it is the next session's alone");
  assert.equal(page.cachedDefault(), "auto", "the default is untouched");

  latest!.setPermission("plan");
  await until("Plan", () => page.shown() === "plan");
  await until("the pick stored", () => page.writes.length === 1);
  assert.deepEqual(page.writes[0], { path: "/api/composer-prefs/acp", body: { permission: "plan" } });
  page.root.unmount();
});

test("Turbo picked in a session is that session's, and the default does not move, not even for a moment", async () => {
  const page = await draw({ defaults: { acp: { permission: "auto" } }, sessions: {} }, "S");
  assert.equal(page.shown(), "default", "an existing session never starts from the latest pick");
  latest!.setPermission("turbo");
  await until("Turbo in the session", () => page.shown() === "turbo");
  assert.equal(page.cachedDefault(), "auto", "the optimistic write leaves the default alone");
  await until("the pick stored", () => page.writes.length === 1);
  assert.deepEqual(page.writes[0], { path: "/api/composer-prefs/acp/S", body: { permission: "turbo" } });
  page.root.unmount();
});

test("a session whose process has not yet taken a switch says so, either way", async () => {
  const at = "2026-11-28T10:00:00.000Z";
  const left: Doc = { defaults: {}, sessions: { "acp/S": { permission: "default", updatedAt: at } } };
  const still = await draw(left, "S", { model: null, effort: null, permission: "turbo", at });
  assert.equal(still.shown(), "default", "what is sent is the pick");
  assert.equal(still.stillOn(), "true", "but Turbo is said to be on");
  still.root.unmount();

  const off = await draw(left, "S", { model: null, effort: null, permission: "auto", at });
  assert.equal(off.stillOn(), "false");
  off.root.unmount();

  const picked: Doc = { defaults: {}, sessions: { "acp/S": { permission: "turbo", updatedAt: at } } };
  const on = await draw(picked, "S", { model: null, effort: null, permission: "turbo", at });
  assert.equal(on.shown(), "turbo");
  assert.equal(on.stillOn(), "false", "picked, it is simply on");
  assert.equal(on.pending(), "false");
  on.root.unmount();

  const waiting = await draw(picked, "S", { model: null, effort: null, permission: "default", at });
  assert.equal(waiting.shown(), "turbo");
  assert.equal(waiting.pending(), "true", "picked, and applied after the current turn");
  waiting.root.unmount();
});

test("the process's own word wins over the transcript's: a long session still says Turbo, and a failed one says so", async () => {
  const at = "2026-11-28T10:00:00.000Z";
  // The stored pick is gone (evicted) and the transcript's tail no longer
  // holds a config record; the process still runs with the flag.
  const nothing: Doc = { defaults: {}, sessions: {} };
  const long = await draw(nothing, "S", null, { on: true, wanted: true, unavailable: false, mode: "auto" });
  assert.equal(long.stillOn(), "true", "drawn in Turbo's danger though the pick reads as the default");
  long.root.unmount();

  // The process left Turbo though the transcript still says it is in it.
  const picked: Doc = { defaults: {}, sessions: { "acp/S": { permission: "default", updatedAt: at } } };
  const left = await draw(picked, "S", { model: null, effort: null, permission: "turbo", at }, { on: false, wanted: false, unavailable: false, mode: "default" });
  assert.equal(left.stillOn(), "false");
  left.root.unmount();

  // The flag would not run: said, and the stored pick, which the server put
  // back, is asked for again.
  const stale: Doc = { defaults: {}, sessions: { "acp/S": { permission: "turbo", updatedAt: at } } };
  const failed = await draw(stale, "S", null, { on: false, wanted: false, unavailable: true, mode: "default" });
  assert.equal(failed.unavailable(), "true");
  assert.equal(failed.pending(), "false", "not \"applies after the current turn\"");
  await until("the stored pick asked for again", () => failed.reads.filter((read) => read === "GET /api/composer-prefs").length >= 1);
  failed.root.unmount();
});
