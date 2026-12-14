// Stale lazy-view builds, no-store stale classification, unsaved-state registry,
// reload-loop guard, and compatibility-mode stale detection.
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";
import { build, type Plugin, type Rollup } from "vite";
import {
  canAutoNavigateOnStale,
  classifyChunkLoadError,
  extractEntryScriptFromHtml,
  extractFailedAssetUrl,
  markFrontendVersionDrifted,
  recordStaleAutoNavigation,
  resetStaleChunkStateForTests,
  STALE_NAV_STORAGE_KEY,
} from "../src/lib/stale-chunk.js";
import {
  clearRecentDirtyUnmounts,
  getUnsavedStateReasons,
  hasUnsavedState,
  noteDirtyUnmount,
  RECENT_DIRTY_UNMOUNT_MS,
  registerUnsavedState,
  resetUnsavedStateForTests,
} from "../src/lib/unsaved-state.js";
import { COMPAT_LOAD_FAILED, COMPAT_LOAD_STALE, enterCompatMode } from "../src/lib/e2e/compat.js";
import { MemoryStorage } from "./storage.js";

const webRoot = resolve(import.meta.dirname, "..");

function rootLayoutTagPlugin(tag: string | null): Plugin {
  return {
    name: "test-root-layout-ab-tag",
    enforce: "pre",
    transform(code, id) {
      if (!tag) return null;
      if (!id.split("?")[0]!.endsWith("/src/app/root-layout.tsx")) return null;
      return {
        code: `${code}\nexport const __AB_BUILD_MARKER__ = ${JSON.stringify(tag)};\nconsole.debug(__AB_BUILD_MARKER__);\n`,
        map: null,
      };
    },
  };
}

interface RealBuildSummary {
  chunks: Rollup.OutputChunk[];
  entry: Rollup.OutputChunk;
  vendor: Rollup.OutputChunk;
  settings: Rollup.OutputChunk;
  terminals: Rollup.OutputChunk;
  precache: string[];
}

async function runRealAppBuild(tag: string | null): Promise<RealBuildSummary> {
  const outDir = mkdtempSync(join(tmpdir(), "droppen-ab-build-"));
  try {
    const result = (await build({
      root: webRoot,
      configFile: resolve(webRoot, "vite.config.ts"),
      logLevel: "silent",
      plugins: tag ? [rootLayoutTagPlugin(tag)] : [],
      build: { outDir, emptyOutDir: true },
    })) as Rollup.RollupOutput;
    const chunks = result.output.filter((item): item is Rollup.OutputChunk => item.type === "chunk");
    const entry = chunks.find((c) => c.isEntry && c.name === "index");
    const vendor = chunks.find((c) => c.name === "vendor");
    const settings = chunks.find((c) => c.moduleIds.some((id) => id.endsWith("/src/features/settings/settings-view.tsx")));
    const terminals = chunks.find((c) => c.moduleIds.some((id) => id.endsWith("/src/features/terminals/terminals-view.tsx")));
    assert.ok(entry, "entry chunk must exist");
    assert.ok(vendor, "vendor chunk must exist");
    assert.ok(settings, "settings-view chunk must exist");
    assert.ok(terminals, "terminals-view chunk must exist");

    const sw = readFileSync(join(outDir, "sw.js"), "utf8");
    const precacheMatch = /^const PRECACHE = (\[[^\n]*\]);$/m.exec(sw);
    assert.ok(precacheMatch, "sw.js must contain PRECACHE list");
    const precache = JSON.parse(precacheMatch[1]!) as string[];

    return { chunks, entry, vendor, settings, terminals, precache };
  } finally {
    rmSync(outDir, { recursive: true, force: true });
  }
}

test("A/B app builds rename lazy route views while keeping boot PRECACHE on-demand-free and Phosphor lib in vendor", async () => {
  const buildA = await runRealAppBuild(null);
  const buildB = await runRealAppBuild("release-B-one-line-change");

  assert.notEqual(buildA.entry.fileName, buildB.entry.fileName, "entry chunk must rename on app change");
  assert.notEqual(buildA.settings.fileName, buildB.settings.fileName, "settings-view chunk must rename between A and B");
  assert.notEqual(buildA.terminals.fileName, buildB.terminals.fileName, "terminals-view chunk must rename between A and B");

  const filesInB = new Set(buildB.chunks.map((c) => c.fileName));
  assert.equal(filesInB.has(buildA.settings.fileName), false, "Build A's settings-view chunk must be absent in Build B");
  assert.equal(filesInB.has(buildA.terminals.fileName), false, "Build A's terminals-view chunk must be absent in Build B");

  // Boot PRECACHE must not pull in lazy on-demand views or xterm.
  for (const [label, b] of [
    ["buildA", buildA],
    ["buildB", buildB],
  ] as const) {
    assert.equal(b.precache.includes(`/${b.settings.fileName}`), false, `${label} PRECACHE must not include settings-view`);
    assert.equal(b.precache.includes(`/${b.terminals.fileName}`), false, `${label} PRECACHE must not include terminals-view`);
    assert.equal(
      b.precache.some((f) => /xterm|settings-view|terminals-view|stats-view|updates-view/.test(f)),
      false,
      `${label} PRECACHE must not contain on-demand chunks: ${b.precache.join(", ")}`,
    );
  }

  // Phosphor IconBase (`dist/lib/`) lives in `vendor` and keeps `vendor`'s hash stable across app changes.
  assert.equal(buildA.vendor.fileName, buildB.vendor.fileName, "vendor hash must remain stable across app-only changes");
  const vendorHasPhosphorLib = Object.keys(buildA.vendor.modules).some((id) =>
    id.includes("/node_modules/@phosphor-icons/react/dist/lib/"),
  );
  assert.equal(vendorHasPhosphorLib, true, "vendor chunk must contain @phosphor-icons/react/dist/lib/");
});

test("extractFailedAssetUrl and extractEntryScriptFromHtml parse Chromium, Firefox, CSS, and HTML shells", () => {
  assert.equal(
    extractFailedAssetUrl(new TypeError("Failed to fetch dynamically imported module: http://localhost/assets/settings-view-ABC123.js")),
    "/assets/settings-view-ABC123.js",
  );
  assert.equal(
    extractFailedAssetUrl(new TypeError("error loading dynamically imported module: /assets/terminals-view-XYZ.js")),
    "/assets/terminals-view-XYZ.js",
  );
  assert.equal(
    extractFailedAssetUrl(new Error("Unable to preload CSS for /assets/vendor-xterm-6GBZ9nXN.css")),
    "/assets/vendor-xterm-6GBZ9nXN.css",
  );
  assert.equal(extractFailedAssetUrl(new TypeError("Importing a module script failed.")), null);
  assert.equal(
    extractFailedAssetUrl(new TypeError("Failed to fetch dynamically imported module: https://evil.example/assets/x.js")),
    null,
  );
  assert.equal(
    extractEntryScriptFromHtml('<!doctype html><head><script type="module" crossorigin src="/assets/index-NEW123.js"></script></head>'),
    "/assets/index-NEW123.js",
  );
  assert.equal(
    extractEntryScriptFromHtml('<script src="/assets/index-ALT456.js" type="module"></script>'),
    "/assets/index-ALT456.js",
  );
});

test("classifyChunkLoadError distinguishes stale (404, 200 text/html, SW 502) from offline and transient errors", async () => {
  resetStaleChunkStateForTests();
  const chromeErr = new TypeError("Failed to fetch dynamically imported module: http://localhost/assets/settings-view-OLD.js");
  const seenCalls: Array<{ input: RequestInfo | URL; init?: RequestInit }> = [];

  const stubFetch = (res: Response | Error): typeof fetch =>
    (async (input: RequestInfo | URL, init?: RequestInit) => {
      seenCalls.push({ input, init });
      if (res instanceof Error) throw res;
      return res;
    }) as typeof fetch;

  // 404 => stale (local server restart / upgraded build)
  assert.equal(
    await classifyChunkLoadError(chromeErr, {
      onLine: () => true,
      fetchImpl: stubFetch(new Response("Not Found", { status: 404 })),
    }),
    "stale",
  );
  assert.equal(seenCalls.at(-1)?.init?.cache, "no-store", "probe must use cache: no-store");

  // 200 text/html => stale (cloud SPA fallback)
  assert.equal(
    await classifyChunkLoadError(chromeErr, {
      onLine: () => true,
      fetchImpl: stubFetch(new Response("<!doctype html>", { status: 200, headers: { "content-type": "text/html; charset=utf-8" } })),
    }),
    "stale",
  );

  // SW integrity 502 => stale (old SW rejecting SPA HTML under listed path)
  assert.equal(
    await classifyChunkLoadError(chromeErr, {
      onLine: () => true,
      fetchImpl: stubFetch(
        new Response("/assets/settings-view-OLD.js: its bytes are not the ones this build lists (sha256); not served\n", {
          status: 502,
          statusText: "Integrity check failed",
          headers: { "content-type": "text/plain; charset=utf-8" },
        }),
      ),
    }),
    "stale",
  );

  // Asset probe returns 404 / 200 HTML / SW 502, but `/` already serves this page's
  // current entry script => treat as server/network error (not stale), so the page
  // shows Retry + Reload instead of triggering a second auto-navigation.
  const currentBuildDoc = {
    querySelectorAll: () => [{ getAttribute: () => "/assets/index-BBB.js" }],
  } as unknown as Document;
  const sameBuildFetch = (assetRes: Response): typeof fetch =>
    (async (input: RequestInfo | URL, init?: RequestInit) => {
      seenCalls.push({ input, init });
      if (String(input) === "/") {
        return new Response('<script type="module" src="/assets/index-BBB.js"></script>', {
          status: 200,
          headers: { "content-type": "text/html; charset=utf-8" },
        });
      }
      return assetRes;
    }) as typeof fetch;

  assert.equal(
    await classifyChunkLoadError(chromeErr, {
      onLine: () => true,
      doc: currentBuildDoc,
      fetchImpl: sameBuildFetch(new Response("Not Found", { status: 404 })),
    }),
    "network",
    "404 asset on the server's current build must classify as network, not stale",
  );
  assert.equal(seenCalls.at(-1)?.input, "/", "asset probe must verify `/` shell entry script");
  assert.equal(seenCalls.at(-1)?.init?.cache, "no-store", "shell verification probe must use cache: no-store");
  assert.equal(
    await classifyChunkLoadError(chromeErr, {
      onLine: () => true,
      doc: currentBuildDoc,
      fetchImpl: sameBuildFetch(
        new Response("<!doctype html>", { status: 200, headers: { "content-type": "text/html; charset=utf-8" } }),
      ),
    }),
    "network",
    "200 text/html asset fallback on the server's current build must classify as network, not stale",
  );
  assert.equal(
    await classifyChunkLoadError(chromeErr, {
      onLine: () => true,
      doc: currentBuildDoc,
      fetchImpl: sameBuildFetch(
        new Response("/assets/settings-view-OLD.js: its bytes are not the ones this build lists (sha256); not served\n", {
          status: 502,
          statusText: "Integrity check failed",
        }),
      ),
    }),
    "network",
    "SW 502 refusal when server already serves the current entry must classify as network, not stale",
  );

  // Contrast: when `/` names a newer entry script, 404 asset still classifies as stale.
  const olderBuildDoc = {
    querySelectorAll: () => [{ getAttribute: () => "/assets/index-AAA.js" }],
  } as unknown as Document;
  assert.equal(
    await classifyChunkLoadError(chromeErr, {
      onLine: () => true,
      doc: olderBuildDoc,
      fetchImpl: sameBuildFetch(new Response("Not Found", { status: 404 })),
    }),
    "stale",
    "404 asset when `/` serves a different entry script must classify as stale",
  );

  // Non-SW 502 / 503 => network (retryable server trouble)
  assert.equal(
    await classifyChunkLoadError(chromeErr, {
      onLine: () => true,
      fetchImpl: stubFetch(new Response("Bad Gateway", { status: 502, statusText: "Bad Gateway" })),
    }),
    "network",
  );
  assert.equal(
    await classifyChunkLoadError(chromeErr, {
      onLine: () => true,
      fetchImpl: stubFetch(new Response("Service Unavailable", { status: 503 })),
    }),
    "network",
  );

  // Fetch throws (connection dropped) => network
  assert.equal(
    await classifyChunkLoadError(chromeErr, {
      onLine: () => true,
      fetchImpl: stubFetch(new TypeError("Failed to fetch")),
    }),
    "network",
  );

  // Offline => network (no fetch even needed)
  const beforeOffline = seenCalls.length;
  assert.equal(
    await classifyChunkLoadError(chromeErr, {
      onLine: () => false,
      fetchImpl: stubFetch(new Response("Not Found", { status: 404 })),
    }),
    "network",
  );
  assert.equal(seenCalls.length, beforeOffline, "offline check short-circuits before probing");

  // WebKit opaque error: compares shell entry script hash with cache: no-store
  const webkitErr = new TypeError("Importing a module script failed.");
  const fakeDoc = {
    querySelectorAll: () => [{ getAttribute: () => "/assets/index-AAA.js" }],
  } as unknown as Document;

  assert.equal(
    await classifyChunkLoadError(webkitErr, {
      onLine: () => true,
      doc: fakeDoc,
      fetchImpl: stubFetch(new Response('<script type="module" src="/assets/index-BBB.js"></script>', { status: 200, headers: { "content-type": "text/html" } })),
    }),
    "stale",
  );
  assert.equal(
    await classifyChunkLoadError(webkitErr, {
      onLine: () => true,
      doc: fakeDoc,
      fetchImpl: stubFetch(new Response('<script type="module" src="/assets/index-AAA.js"></script>', { status: 200, headers: { "content-type": "text/html" } })),
    }),
    "network",
  );
  markFrontendVersionDrifted();
  // Matching shell entry script is authoritative: even if a service worker
  // soft-updated earlier in this page's lifetime, a transient failure on the
  // server's current build must classify as network, never stale.
  assert.equal(
    await classifyChunkLoadError(webkitErr, {
      onLine: () => true,
      doc: fakeDoc,
      fetchImpl: stubFetch(new Response('<script type="module" src="/assets/index-AAA.js"></script>', { status: 200, headers: { "content-type": "text/html" } })),
    }),
    "network",
    "matching entry script must override frontendVersionDrifted",
  );
  // Drift flag only serves as fallback when the shell entry script cannot be read.
  assert.equal(
    await classifyChunkLoadError(webkitErr, {
      onLine: () => true,
      doc: fakeDoc,
      fetchImpl: stubFetch(new Response("<!doctype html><html></html>", { status: 200, headers: { "content-type": "text/html" } })),
    }),
    "stale",
    "drift flag falls back to stale only when entry script cannot be read",
  );
  // If probing `/` itself fails, never classify as stale even when drift flag is set.
  assert.equal(
    await classifyChunkLoadError(webkitErr, {
      onLine: () => true,
      doc: fakeDoc,
      fetchImpl: stubFetch(new Response("Service Unavailable", { status: 503 })),
    }),
    "network",
    "failed shell probe must classify as network even when drift flag is set",
  );
  resetStaleChunkStateForTests();
});

test("classifyChunkLoadError aborts hung asset and shell probes after ~5s and classifies as network", async () => {
  resetStaleChunkStateForTests();
  const chromeErr = new TypeError("Failed to fetch dynamically imported module: http://localhost/assets/settings-view-OLD.js");
  const webkitErr = new TypeError("Importing a module script failed.");
  const fakeDoc = {
    querySelectorAll: () => [{ getAttribute: () => "/assets/index-AAA.js" }],
  } as unknown as Document;

  const hangingFetch: typeof fetch = ((_input: RequestInfo | URL, init?: RequestInit) =>
    new Promise<Response>((_resolve, reject) => {
      const sig = init?.signal;
      if (!sig) return;
      if (sig.aborted) {
        reject(sig.reason ?? new DOMException("aborted", "TimeoutError"));
        return;
      }
      sig.addEventListener("abort", () => reject(sig.reason ?? new DOMException("aborted", "TimeoutError")), { once: true });
    })) as typeof fetch;

  const asset404ThenHungShell: typeof fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input) !== "/") return Promise.resolve(new Response("Not Found", { status: 404 }));
    return hangingFetch(input, init);
  }) as typeof fetch;

  const withGuard = <T,>(p: Promise<T>, label: string): Promise<T> =>
    Promise.race([
      p,
      new Promise<T>((_res, rej) => setTimeout(() => rej(new Error(`${label} exceeded 7.5s timeout guard`)), 7500)),
    ]);

  // Run all three hung probe paths in parallel so the test finishes in ~5s total.
  markFrontendVersionDrifted();
  const t0 = Date.now();
  const [hungAsset, hungShell, hungShellAfter404] = await Promise.all([
    withGuard(classifyChunkLoadError(chromeErr, { onLine: () => true, doc: fakeDoc, fetchImpl: hangingFetch }), "asset probe"),
    withGuard(classifyChunkLoadError(webkitErr, { onLine: () => true, doc: fakeDoc, fetchImpl: hangingFetch }), "shell probe"),
    withGuard(
      classifyChunkLoadError(chromeErr, { onLine: () => true, doc: fakeDoc, fetchImpl: asset404ThenHungShell }),
      "shell probe after 404",
    ),
  ]);
  const elapsed = Date.now() - t0;
  resetStaleChunkStateForTests();

  assert.equal(hungAsset, "network", "hung asset probe must time out to network");
  assert.equal(hungShell, "network", "hung shell probe must time out to network even when drift flag is set");
  assert.equal(hungShellAfter404, "network", "hung shell verification after 404 must time out to network");
  assert.ok(elapsed >= 4500 && elapsed < 7500, `expected ~5s probe timeout, observed ${elapsed}ms`);
});

test("unsaved-state registry tracks all sources, treats throwing/indeterminate predicates as unsaved, and honors dirty-unmount grace window", () => {
  resetUnsavedStateForTests();
  assert.equal(hasUnsavedState(), false);

  const offSplit = registerUnsavedState("split-panes");
  const offDraft = registerUnsavedState("chat-home-draft");
  const offVoice = registerUnsavedState("voice-recording");
  assert.equal(hasUnsavedState(), true);
  assert.deepEqual(getUnsavedStateReasons().sort(), ["chat-home-draft", "split-panes", "voice-recording"]);

  offSplit();
  offDraft();
  offVoice();
  assert.equal(hasUnsavedState(), false);

  // Predicate throwing or returning non-boolean must be treated as unsaved.
  const offThrowing = registerUnsavedState("screen-layout-unsaved", () => {
    throw new Error("boom");
  });
  assert.equal(hasUnsavedState(), true);
  assert.deepEqual(getUnsavedStateReasons(), ["unknown"]);
  offThrowing();

  const offIndeterminate = registerUnsavedState("upload", () => undefined as unknown as boolean);
  assert.equal(hasUnsavedState(), true);
  assert.deepEqual(getUnsavedStateReasons(), ["unknown"]);
  offIndeterminate();
  assert.equal(hasUnsavedState(), false);

  // Dirty unmount grace window protects immediate stale navigation and expires cleanly.
  noteDirtyUnmount("api-chat-draft", 1_000);
  assert.equal(hasUnsavedState(), false);
  assert.equal(hasUnsavedState({ includeRecentUnmount: true, now: 1_500 }), true);
  assert.equal(hasUnsavedState({ includeRecentUnmount: true, now: 1_000 + RECENT_DIRTY_UNMOUNT_MS + 1 }), false);

  noteDirtyUnmount("session-draft", 5_000);
  clearRecentDirtyUnmounts();
  assert.equal(hasUnsavedState({ includeRecentUnmount: true, now: 5_100 }), false);
});

test("reload-loop guard permits one auto-navigation per (build, target) and fails safe when storage throws", () => {
  resetStaleChunkStateForTests();
  const storage = new MemoryStorage() as unknown as Storage;

  assert.equal(canAutoNavigateOnStale("/assets/index-A.js", "/settings", storage), true);
  assert.equal(recordStaleAutoNavigation("/assets/index-A.js", "/settings", storage), true);
  assert.ok(storage.getItem(STALE_NAV_STORAGE_KEY));

  // Same build + same target is blocked to prevent a reload loop.
  assert.equal(canAutoNavigateOnStale("/assets/index-A.js", "/settings", storage), false);
  // New build or different target is allowed.
  assert.equal(canAutoNavigateOnStale("/assets/index-B.js", "/settings", storage), true);
  assert.equal(canAutoNavigateOnStale("/assets/index-A.js", "/terminals", storage), true);

  // Storage unavailable / throwing => fail-safe false (show card, never risk looping).
  assert.equal(canAutoNavigateOnStale("/assets/index-A.js", "/settings", null), false);
  const brokenStorage = {
    getItem: () => {
      throw new Error("SecurityError");
    },
    setItem: () => {
      throw new Error("QuotaExceededError");
    },
  } as unknown as Storage;
  assert.equal(canAutoNavigateOnStale("/assets/index-C.js", "/settings", brokenStorage), false);
  assert.equal(recordStaleAutoNavigation("/assets/index-C.js", "/settings", brokenStorage), false);
  resetStaleChunkStateForTests();
});

test("enterCompatMode classifies stale vs network soft25519 load failures", async () => {
  const boom = new TypeError("Failed to fetch dynamically imported module: http://localhost/assets/soft25519-OLD.js");
  await assert.rejects(
    enterCompatMode(["Ed25519"], {
      load: () => Promise.reject(boom),
      classifyError: async () => "stale",
    }),
    (err: unknown) => err instanceof Error && err.message === COMPAT_LOAD_STALE,
  );
  await assert.rejects(
    enterCompatMode(["Ed25519"], {
      load: () => Promise.reject(boom),
      classifyError: async () => "network",
    }),
    (err: unknown) => err instanceof Error && err.message === COMPAT_LOAD_FAILED,
  );
});
