// #563, the second message: a session started with a dangerous mode keeps it.
//
// The server records the mode a session was started with in its own composer
// row, but this page's prefs cache predates that row — the new-session screen
// has just written the defaults, and a scheduled task's session was never on
// this page at all. Without asking, the composer would find no row, drop the
// dangerous transcript reading (correctly, see `composer-permission.test.tsx`)
// and send the safe CLI default on the next message. So a session composer
// missing its row refetches the document once; these tests drive that against a
// live DOM, with the server's answer carrying the row the cache lacks.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootLiveTest, noopSocket } from "./live-harness.js";

const { first, LOCAL, openLocalMachine, mountTree } = await bootLiveTest({ localStorage: true, skipI18n: true });
const { mq } = await import("../src/lib/machines/query.js");
const { useComposerChoice } = await import("../src/features/sessions/composer-controls.js");

type Source = "claude" | "codex";
type Doc = { defaults: Record<string, Record<string, string>>; sessions: Record<string, Record<string, string>> };
type Transport = import("../src/lib/transport/index.js").Transport;

/** What the composer shows (and so sends), read off the hook the composer uses. */
function Probe({ source, scope }: { source: Source; scope: string }) {
  const choice = useComposerChoice(source, scope, null, null);
  return (
    <output
      data-permission={choice.activePermission}
      data-model={choice.activeModel.id}
      data-effort={choice.activeEffort ?? ""}
    />
  );
}

/** A device whose composer-prefs answer is `server` (and optional per-session rows), counting the reads. */
function device(server: Doc, reads: string[], singleRows?: Record<string, Record<string, string>>): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/composer-prefs") {
        reads.push(url.pathname);
        return Response.json(server);
      }
      if (singleRows && url.pathname.startsWith("/api/composer-prefs/")) {
        const key = url.pathname.slice("/api/composer-prefs/".length);
        reads.push(url.pathname);
        return Response.json(singleRows[key] ?? {});
      }
      if (url.pathname === "/api/models") return Response.json({ models: [], source: "fallback" });
      return Response.json({ error: "not here" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: noopSocket,
  };
}

/** Mount a probe over `cached` (what this page last knew) and the server's answer. */
async function draw(
  source: Source,
  scope: string,
  cached: Doc,
  server: Doc,
  singleRows?: Record<string, Record<string, string>>,
) {
  const reads: string[] = [];
  openLocalMachine(device(server, reads, singleRows));
  const { root } = await mountTree(<Probe source={source} scope={scope} />, {
    withRouter: false,
    flushMs: 0,
    queryOptions: { retry: false, retryOnMount: false, gcTime: Infinity },
    seed: (q) => q.setQueryData(mq(LOCAL, "composer-prefs"), cached),
  });
  await until("the composer's permission", () => {
    const shown = first((node) => node.hasAttribute("data-permission"));
    return shown !== undefined;
  });
  return {
    shown: () => first((node) => node.hasAttribute("data-permission"))?.getAttribute("data-permission"),
    model: () => first((node) => node.hasAttribute("data-model"))?.getAttribute("data-model"),
    effort: () => first((node) => node.hasAttribute("data-effort"))?.getAttribute("data-effort"),
    reads,
    root,
  };
}

test("a session started in bypass asks for the row it has not seen, so the next message keeps bypass", async () => {
  // Exactly the state after a new-session pick and start: the pick refreshed
  // `defaults` (so the cache is not stale), the server recorded the session's
  // row, and this page has never read it.
  const cached: Doc = { defaults: { claude: { permission: "bypassPermissions" } }, sessions: {} };
  const server: Doc = {
    defaults: { claude: { permission: "bypassPermissions" } },
    sessions: { "claude/started-1": { permission: "bypassPermissions" } },
  };
  const page = await draw("claude", "started-1", cached, server);
  await until("the fetched row to replace the safe default", () => page.shown() === "bypassPermissions");
  assert.equal(page.shown(), "bypassPermissions");
  assert.ok(page.reads.length >= 1, "the missing row was asked for");
  page.root.unmount();
});

test("opening a session a scheduled task started fetches the mode it recorded", async () => {
  // The schedule runner creates the session and records its task's mode; this
  // page never saw it, and its cached document is old enough to hold a
  // different default.
  const cached: Doc = { defaults: { codex: { permission: "auto" } }, sessions: {} };
  const server: Doc = {
    defaults: { codex: { permission: "auto" } },
    sessions: { "codex/scheduled-1": { permission: "bypass-all" } },
  };
  const page = await draw("codex", "scheduled-1", cached, server);
  await until("the scheduled session's row", () => page.shown() === "bypass-all");
  assert.equal(page.shown(), "bypass-all");
  assert.ok(page.reads.length >= 1, "the scheduled session's row was asked for");
  page.root.unmount();
});

test("a session outside the 300-entry bulk snapshot fetches its own row via GET /api/composer-prefs/{source}/{id}", async () => {
  // The bulk snapshot omits `claude/older-301` (trimmed to newest 300), and
  // the source defaults point elsewhere (`haiku` / `low` / `plan`). Without
  // single-session lookup the composer would fall back to defaults and clobber
  // the server row on the next send.
  const bulk: Doc = {
    defaults: { claude: { model: "haiku", effort: "low", permission: "plan" } },
    sessions: {},
  };
  const singleRows = {
    "claude/older-301": {
      model: "opus",
      effort: "high",
      permission: "acceptEdits",
      updatedAt: "2026-01-01T00:00:00.000Z",
    },
  };
  const page = await draw("claude", "older-301", bulk, bulk, singleRows);
  await until("the single-session row to populate model/effort/permission", () => page.model() === "opus");
  assert.equal(page.model(), "opus", "must load the older session's stored model, not source default");
  assert.equal(page.effort(), "high", "must load the older session's stored effort, not source default");
  assert.equal(page.shown(), "acceptEdits", "must load the older session's stored permission");
  assert.ok(
    page.reads.includes("/api/composer-prefs/claude/older-301"),
    `expected per-session GET, got ${JSON.stringify(page.reads)}`,
  );
  page.root.unmount();
});
