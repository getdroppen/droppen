import assert from "node:assert/strict";
import test from "node:test";
import { createClock, FIXED_NOW_MS } from "../fixtures/datasets/common.js";
import { createMockServer } from "../fixtures/mock-transport.js";
import {
  DEFAULT_SCENARIO_ID,
  getScenario,
  isScenarioId,
  PREVIEW_SCENARIOS,
} from "../fixtures/scenarios/index.js";
import { isPreviewToggleShortcut } from "../preview/preview-bar.js";
import { installPreviewStorage, PreviewStorageIsolationError } from "../preview/storage-isolation.js";
import {
  buildPreviewUrl,
  parsePreviewUrl,
  resolveInitialRoute,
  sanitizePreviewRoute,
} from "../preview/url-state.js";

test("every registered preview scenario builds a working mock server", async () => {
  const clock = createClock(FIXED_NOW_MS);
  assert.ok(PREVIEW_SCENARIOS.length >= 5);
  assert.ok(isScenarioId(DEFAULT_SCENARIO_ID));
  assert.equal(isScenarioId("nonexistent-scenario"), false);

  for (const scenario of PREVIEW_SCENARIOS) {
    const mock = createMockServer(scenario.createState(clock), { replyDelayMs: 0 });
    try {
      for (const path of ["/api/auth/status", "/api/settings", "/api/prefs", "/api/sessions", "/api/accounts"]) {
        const res = await mock.transport.fetch(new Request(`http://preview.invalid${path}`));
        assert.equal(res.status, 200, `${scenario.id} failed ${path}`);
      }
      if (scenario.id === "empty-fresh") {
        assert.equal(mock.state.sessions.size, 0);
      } else {
        assert.ok(mock.state.sessions.size > 0, `${scenario.id} should have synthetic sessions`);
      }
    } finally {
      mock.dispose();
    }
  }

  // Unknown id falls back to default scenario
  assert.equal(getScenario("unknown").id, DEFAULT_SCENARIO_ID);
});

test("URL parsing, route resolution, sanitization, and share link round-trip", () => {
  const parsed = parsePreviewUrl(
    "http://127.0.0.1:5181/?scenario=settings-accounts&theme=dark&lang=zh-CN&chrome=0",
  );
  assert.equal(parsed.scenario, "settings-accounts");
  assert.equal(parsed.theme, "dark");
  assert.equal(parsed.lang, "zh-CN");
  assert.equal(parsed.chrome, false);

  // Entry paths resolve to scenario defaultRoute
  assert.equal(
    resolveInitialRoute({ pathname: "/", search: "?scenario=settings-accounts&theme=dark" }, parsed),
    "/settings?section=accounts",
  );
  assert.equal(
    resolveInitialRoute(
      { pathname: "/preview/index.html", search: "?scenario=empty-fresh" },
      parsePreviewUrl("http://x/?scenario=empty-fresh"),
    ),
    "/sessions",
  );

  // Explicit route overrides scenario defaultRoute, while unsafe external routes are ignored
  const withRoute = parsePreviewUrl(
    "http://127.0.0.1:5181/?scenario=workspace-default&route=%2Ffiles%3Fpath%3D%2FUsers%2Falex",
  );
  assert.equal(resolveInitialRoute({ pathname: "/", search: "" }, withRoute), "/files?path=/Users/alex");

  assert.equal(sanitizePreviewRoute("//evil.example/phish"), null);
  assert.equal(sanitizePreviewRoute("/\\evil.example/phish"), null);
  assert.equal(sanitizePreviewRoute("https://evil.example"), null);
  assert.equal(sanitizePreviewRoute("/sessions/new"), "/sessions/new");

  // Non-entry path strips preview-only params while keeping real app search params
  const deep = parsePreviewUrl("http://127.0.0.1:5181/settings?section=accounts&tab=claude&theme=dark&chrome=0");
  assert.equal(
    resolveInitialRoute({ pathname: "/settings", search: "?section=accounts&tab=claude&theme=dark&chrome=0" }, deep),
    "/settings?section=accounts&tab=claude",
  );

  // Share link round-trips cleanly
  const share = buildPreviewUrl({
    origin: "http://127.0.0.1:5181",
    scenario: "workspace-default",
    route: "/sessions/codex/sess-search-index",
    theme: "dark",
    lang: "ja",
    chrome: false,
  });
  const reparsed = parsePreviewUrl(share);
  assert.equal(reparsed.scenario, "workspace-default");
  assert.equal(reparsed.route, "/sessions/codex/sess-search-index");
  assert.equal(reparsed.theme, "dark");
  assert.equal(reparsed.lang, "ja");
  assert.equal(reparsed.chrome, false);
});

test("storage isolation keeps preview state off outer host storage, supports selective reset, and fails closed", () => {
  const outerLocal = new Map<string, string>([["rh.auth.token", "real-token"]]);
  const fakeWindow = {
    localStorage: {
      getItem: (k: string) => outerLocal.get(k) ?? null,
      setItem: (k: string, v: string) => outerLocal.set(k, v),
    },
    sessionStorage: {},
    indexedDB: {
      open: () => {
        throw new Error("must not open real IndexedDB");
      },
    },
  };

  const handle = installPreviewStorage(fakeWindow as unknown as typeof globalThis);
  assert.equal((fakeWindow as { indexedDB?: unknown }).indexedDB, undefined);
  assert.equal(handle.local.getItem("rh.auth.token"), null);

  handle.local.setItem("rh.theme", "dark");
  handle.local.setItem("rh.lang", "zh-CN");
  handle.local.setItem("rh.draft.claude.s1", "unsent draft");
  handle.session.setItem("rh.cloud.connection-log", "log");

  // Outer storage untouched
  assert.equal(outerLocal.get("rh.auth.token"), "real-token");
  assert.equal(outerLocal.has("rh.draft.claude.s1"), false);

  // Reset drops scenario drafts while keeping preserved preferences
  handle.reset(["rh.theme", "rh.lang"]);
  assert.equal(handle.local.getItem("rh.theme"), "dark");
  assert.equal(handle.local.getItem("rh.lang"), "zh-CN");
  assert.equal(handle.local.getItem("rh.draft.claude.s1"), null);
  assert.equal(handle.session.length, 0);

  // Fail-closed: non-configurable storage property must throw instead of falling back
  const lockedWindow = {};
  Object.defineProperty(lockedWindow, "localStorage", {
    configurable: false,
    writable: false,
    value: { getItem: () => "real-secret" },
  });
  assert.throws(
    () => installPreviewStorage(lockedWindow as unknown as typeof globalThis),
    (err: unknown) => err instanceof PreviewStorageIsolationError && err.property === "localStorage",
  );
});

test("Alt+P shortcut matches physical KeyP across layouts including macOS Option+P", () => {
  assert.equal(
    isPreviewToggleShortcut({ altKey: true, ctrlKey: false, metaKey: false, code: "KeyP" }),
    true,
  );
  assert.equal(
    isPreviewToggleShortcut({ altKey: true, ctrlKey: true, metaKey: false, code: "KeyP" }),
    false,
  );
  assert.equal(
    isPreviewToggleShortcut({ altKey: true, ctrlKey: false, metaKey: true, code: "KeyP" }),
    false,
  );
  assert.equal(
    isPreviewToggleShortcut({ altKey: false, ctrlKey: false, metaKey: false, code: "KeyP" }),
    false,
  );
  assert.equal(
    isPreviewToggleShortcut({ altKey: true, ctrlKey: false, metaKey: false, code: "KeyO" }),
    false,
  );
});
